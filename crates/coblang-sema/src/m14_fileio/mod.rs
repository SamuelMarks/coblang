//! Semantic validation, connector layout resolution, `DECLARATIVES` matching, and HIR lowering
//! for COBOL File I/O (`M14`), `INDEXED` ISAM (`M15`), and `SORT`/`MERGE` (`M16`).

/// Submodule `declarative_routing` of `m14_fileio`.
mod declarative_routing;
/// Submodule `indexed_keys` of `m14_fileio`.
mod indexed_keys;
/// Submodule `lower_io_verbs` of `m14_fileio`.
mod lower_io_verbs;
/// Submodule `lower_sort_merge` of `m14_fileio`.
mod lower_sort_merge;
/// Submodule `select_fd_bind` of `m14_fileio`.
mod select_fd_bind;

use crate::layout::SolvedDataLayout;
use crate::lower_hir::{UnitLowerCtx, lower_event_handlers, lower_expr_with_cat, resolve_place};
use crate::symbols::{ResolvedSymbol, SymbolTable};
use coblang_common::{
    DataItemId, Dialect, FileConnectorId, ProgramUnitId, ScopeId, SourceSpan, SymbolId,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DialectConfig, ExplicitSyntaxRelaxation, SymbolInterner,
    WarningGroup,
};
use coblang_hir::{
    HirAlphabetTable, HirAltKeySpec, HirCloseDisposition, HirConnectorKind, HirDeletePhysicalEntry,
    HirFileAccessMode, HirFileCloseEntry, HirFileCloseStmt, HirFileDeclSet,
    HirFileDeletePhysicalStmt, HirFileDeleteStmt, HirFileLockMode, HirFileOpenEntry,
    HirFileOpenStmt, HirFileOrganization, HirFileReadStmt, HirFileRewriteStmt, HirFileStartStmt,
    HirFileUnlockStmt, HirFileWriteStmt, HirInlineClausePresence, HirKeySegment, HirMergeFileStmt,
    HirOpenMode, HirOpenOption, HirPrintAdvancingMode, HirReadLockPolicy, HirReadMode,
    HirReleaseStmt, HirReturnStmt, HirRewriteLockPolicy, HirSeqReadDir, HirSortDuplicates,
    HirSortFileStmt, HirSortTransferFile, HirStartMode, HirStartRelation, HirStmt,
    HirWriteAdvancing, HirWriteHandlerKind,
};
use coblang_syntax::ast::{
    BoundSide, CloseDispositionSpec, DataDivision, DataRef, DeleteKind, EnvironmentDivision,
    EventHandlers, Expr, FileRetryPhrase, KeyOrder, OpenMode, OpenOptionSpec, QualifiedName,
    ReadDirection, ReadLockSpec, RelOp, RewriteLockSpec, StartPositionSpec, TruthValue,
    WriteHandlerKind, WriteTargetMode,
};

#[cfg(test)]
use self::declarative_routing::resolve_and_validate_record_depending;
#[cfg(test)]
use self::indexed_keys::{
    end_token_span, validate_primary_status_path, validate_select_entry_rules,
};
pub use self::lower_io_verbs::{
    build_unit_declarative_rules, collect_connector_referenced_items,
    remap_inherited_file_connector,
};
#[cfg(test)]
use self::lower_io_verbs::{connector_to_decl_key, rebase_record_subtree, resolve_linage_clause};
use self::lower_io_verbs::{
    find_connector, find_connector_mut, lower_file_retry_phrase, resolve_decl_set_from_slices,
    resolve_random_read_key,
};
use self::lower_sort_merge::{
    build_from_moves, build_into_moves, lookup_sort_return_item, lower_stmt_slice_to_vec,
    lower_write_advancing, match_indexed_key_slot, match_split_key_alias, resolve_file_sym,
    resolve_sd_file_sym, resolve_sd_file_sym_with_spans, resolve_sort_input, resolve_sort_keys,
    resolve_sort_output, resolve_stmt_collation, resolve_write_target,
    validate_file_mode_from_clause,
};
#[cfg(test)]
use self::lower_sort_merge::{lookup_sort_return_in_symtab, match_indexed_key_slot_in_slices};
pub use self::select_fd_bind::{resolve_unit_file_connectors, synthesize_implicit_file_vars};

/// Shared environment arguments for resolving `FILE-CONTROL` and `FD`/`SD` entries.
#[derive(Debug)]
pub struct FileResolveEnv<'a> {
    /// Owning compilation unit handle.
    pub unit_id: ProgramUnitId,
    /// Active lexical scope.
    pub scope: ScopeId,
    /// Solved Data Division layout.
    pub layout: &'a SolvedDataLayout,
    /// Active dialect configuration.
    pub dialect: &'a DialectConfig,
    /// Declared `SPECIAL-NAMES` alphabets.
    pub alphabets: &'a [HirAlphabetTable],
    /// Optional `PROGRAM COLLATING SEQUENCE` index.
    pub prog_collating_seq: Option<usize>,
    /// Shared symbol table.
    pub symtab: &'a SymbolTable,
    /// Shared symbol interner.
    pub interner: &'a SymbolInterner,
}

/// Parsed divisions and unit scope passed to [`synthesize_implicit_file_vars`].
#[derive(Debug, Clone, Copy)]
pub struct ImplicitFileVarUnit<'a> {
    /// Parsed `ENVIRONMENT DIVISION`.
    pub env_div: &'a EnvironmentDivision,
    /// Parsed `DATA DIVISION`.
    pub data_div: &'a DataDivision,
    /// Optional `PROCEDURE DIVISION` header span (`cobc` location for implicit defines).
    pub proc_div_span: Option<SourceSpan>,
    /// Unit lexical [`ScopeId`].
    pub scope: ScopeId,
}

/// Resolved primary and alternate key metadata for an `INDEXED` (or unbound) connector.
struct ResolvedIndexedKeys {
    /// Optional split-key symbol name for the primary `RECORD KEY`.
    primary_split_name: Option<SymbolId>,
    /// Primary `RECORD KEY` [`DataItemId`]s.
    primary_key_items: Vec<DataItemId>,
    /// Primary `RECORD KEY` byte-offset/length [`HirKeySegment`]s.
    primary_key_segments: Vec<HirKeySegment>,
    /// Resolved `ALTERNATE RECORD KEY` specifications.
    alternate_keys: Vec<HirAltKeySpec>,
}

/// Computes the 5-slot [`HirFileDeclSet`] matching `fc_id` in `ctx.declaratives`.
///
/// # Arguments
///
/// * `fc_id` - Target [`FileConnectorId`].
/// * `ctx` - Active unit lowering context.
pub(crate) fn resolve_decl_set_for_file(
    fc_id: FileConnectorId,
    ctx: &UnitLowerCtx<'_>,
) -> HirFileDeclSet {
    resolve_decl_set_from_slices(fc_id, ctx.files, ctx.declaratives)
}

/// Lowers `OPEN` into [`HirStmt::FileOpen`].
///
/// # Arguments
///
/// * `entries` - `(OpenMode, file_sym)` pairs.
/// * `options` - Per-entry [`OpenOptionSpec`]s.
/// * `retries` - Per-entry [`FileRetryPhrase`]s.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_open_stmt(
    entries: &[(OpenMode, SymbolId)],
    options: &[OpenOptionSpec],
    retries: &[FileRetryPhrase],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let mut hir_entries = Vec::with_capacity(entries.len());
    for (idx, &(mode, fsym)) in entries.iter().enumerate() {
        let retry = lower_file_retry_phrase(retries.get(idx), ctx);
        let Some(fc_id) = resolve_file_sym(fsym, span, ctx) else {
            continue;
        };
        let opt = options
            .get(idx)
            .copied()
            .unwrap_or(OpenOptionSpec::Standard);
        match opt {
            OpenOptionSpec::Reversed => {
                let errs_before = ctx.sink.error_count();
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0002Obsolete,
                    WarningGroup::Obsolete,
                    Some(span),
                    String::from("OPEN REVERSED is obsolete in GnuCOBOL"),
                ));
                if ctx.sink.error_count() == errs_before {
                    ctx.sink.emit(Diagnostic::warning(
                        DiagnosticCode::W0006GeneralWarning,
                        WarningGroup::Unfinished,
                        Some(span),
                        String::from("OPEN REVERSED is not implemented"),
                    ));
                }
            }
            OpenOptionSpec::WithNoRewind => {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Unfinished,
                    Some(span),
                    String::from("OPEN WITH NO REWIND is not implemented"),
                ));
            }
            _ => {}
        }
        hir_entries.push(HirFileOpenEntry {
            file: fc_id,
            mode: match mode {
                OpenMode::Input => HirOpenMode::Input,
                OpenMode::Output => HirOpenMode::Output,
                OpenMode::Io => HirOpenMode::Io,
                OpenMode::Extend => HirOpenMode::Extend,
            },
            option: match opt {
                OpenOptionSpec::Standard => HirOpenOption::Standard,
                OpenOptionSpec::WithNoRewind => HirOpenOption::WithNoRewind,
                OpenOptionSpec::Reversed => HirOpenOption::Reversed,
                OpenOptionSpec::WithLock => HirOpenOption::WithLock,
                OpenOptionSpec::SharingAllOther => HirOpenOption::SharingAllOther,
                OpenOptionSpec::SharingNoOther => HirOpenOption::SharingNoOther,
                OpenOptionSpec::SharingReadOnly => HirOpenOption::SharingReadOnly,
            },
            retry,
            decls: resolve_decl_set_for_file(fc_id, ctx),
        });
    }
    if !hir_entries.is_empty() {
        out.push(HirStmt::FileOpen(Box::new(HirFileOpenStmt {
            entries: hir_entries,
            span,
        })));
    }
}

/// Lowers `CLOSE` into [`HirStmt::FileClose`].
///
/// # Arguments
///
/// * `files` - Target file symbols.
/// * `dispositions` - Per-file [`CloseDispositionSpec`]s.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_close_stmt(
    files: &[SymbolId],
    dispositions: &[CloseDispositionSpec],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let mut entries = Vec::with_capacity(files.len());
    for (idx, &fsym) in files.iter().enumerate() {
        let Some(fc_id) = resolve_file_sym(fsym, span, ctx) else {
            continue;
        };
        let disp = dispositions
            .get(idx)
            .copied()
            .unwrap_or(CloseDispositionSpec::Standard);
        entries.push(HirFileCloseEntry {
            file: fc_id,
            disposition: match disp {
                CloseDispositionSpec::Standard => HirCloseDisposition::Standard,
                CloseDispositionSpec::WithLock => HirCloseDisposition::WithLock,
                CloseDispositionSpec::WithNoRewind => HirCloseDisposition::WithNoRewind,
                CloseDispositionSpec::ReelUnit => HirCloseDisposition::ReelUnit,
                CloseDispositionSpec::ReelUnitForRemoval => HirCloseDisposition::ReelUnitForRemoval,
            },
            decls: resolve_decl_set_for_file(fc_id, ctx),
        });
    }
    if !entries.is_empty() {
        out.push(HirStmt::FileClose(Box::new(HirFileCloseStmt {
            entries,
            span,
        })));
    }
}

/// Borrowed AST parts of a `READ` statement.
pub(crate) struct ReadStmtParts<'a> {
    /// File connector symbol.
    pub(crate) file: SymbolId,
    /// Parsed direction modifier.
    pub(crate) direction: ReadDirection,
    /// Optional `INTO` destination.
    pub(crate) into: Option<&'a DataRef>,
    /// Optional `KEY IS` data reference.
    pub(crate) key: Option<&'a DataRef>,
    /// Record lock modifier.
    pub(crate) lock_mode: ReadLockSpec,
    /// Optional lock-contention `RETRY` phrase.
    pub(crate) retry: Option<&'a FileRetryPhrase>,
    /// Conditional handlers.
    pub(crate) handlers: &'a EventHandlers,
    /// Statement span.
    pub(crate) span: SourceSpan,
}

/// Lowers `READ` into [`HirStmt::FileRead`].
///
/// # Arguments
///
/// * `parts` - Borrowed `READ` AST parts.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_read_stmt(
    parts: &ReadStmtParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let retry = lower_file_retry_phrase(parts.retry, ctx);
    let Some(fc_id) = resolve_file_sym(parts.file, parts.span, ctx) else {
        if let Some(k_ref) = parts.key {
            let _ignored = resolve_place(k_ref, ctx);
        }
        if let Some(i_ref) = parts.into {
            let _ignored = resolve_place(i_ref, ctx);
        }
        let _ignored = lower_event_handlers(parts.handlers, ctx);
        return;
    };
    let acc_mode =
        find_connector(ctx.files, fc_id).map_or(HirFileAccessMode::Sequential, |f| f.access_mode);

    let mode = match parts.direction {
        ReadDirection::Previous => HirReadMode::Sequential {
            direction: HirSeqReadDir::Previous,
        },
        ReadDirection::ExplicitNext => HirReadMode::Sequential {
            direction: HirSeqReadDir::Next,
        },
        ReadDirection::NextOrDefault => match acc_mode {
            HirFileAccessMode::Sequential => HirReadMode::Sequential {
                direction: HirSeqReadDir::Next,
            },
            HirFileAccessMode::Random | HirFileAccessMode::Dynamic => {
                resolve_random_read_key(fc_id, parts.key, ctx)
            }
        },
        ReadDirection::Random => resolve_random_read_key(fc_id, parts.key, ctx),
    };

    let into_moves = build_into_moves(fc_id, parts.into, parts.span, ctx);
    let inline_presence = if parts.handlers.on_event.is_empty() {
        HirInlineClausePresence::Absent
    } else {
        HirInlineClausePresence::Present
    };
    let (on_condition, not_on_condition) = lower_event_handlers(parts.handlers, ctx);
    let decls = resolve_decl_set_for_file(fc_id, ctx);

    let is_multi_lock = ctx.multi_record_lock_files.contains(&parts.file);
    let is_auto_lock =
        find_connector(ctx.files, fc_id).is_some_and(|f| f.lock_mode == HirFileLockMode::Automatic);
    out.push(HirStmt::FileRead(Box::new(HirFileReadStmt {
        file: fc_id,
        mode,
        lock_policy: match parts.lock_mode {
            ReadLockSpec::Default if is_multi_lock && is_auto_lock => {
                HirReadLockPolicy::WithKeptLock
            }
            ReadLockSpec::Default => HirReadLockPolicy::Default,
            ReadLockSpec::WithLock if is_multi_lock => HirReadLockPolicy::WithKeptLock,
            ReadLockSpec::WithLock => HirReadLockPolicy::WithLock,
            ReadLockSpec::WithKeptLock => HirReadLockPolicy::WithKeptLock,
            ReadLockSpec::WithNoLock => HirReadLockPolicy::WithNoLock,
            ReadLockSpec::IgnoreLock => HirReadLockPolicy::IgnoreLock,
            ReadLockSpec::AdvancingOnLock => HirReadLockPolicy::AdvancingOnLock,
        },
        retry,
        into_moves,
        inline_presence,
        on_condition,
        not_on_condition,
        decls,
        span: parts.span,
    })));
}

/// Borrowed AST parts of a `WRITE` statement.
pub(crate) struct WriteStmtParts<'a> {
    /// Record or file reference.
    pub(crate) record: &'a DataRef,
    /// Record-name vs `WRITE FILE file-name` mode.
    pub(crate) target_mode: WriteTargetMode,
    /// Optional `FROM` source expression.
    pub(crate) from: Option<&'a Expr>,
    /// Optional `(Before|After, expr)` advancing specification.
    pub(crate) advancing: Option<&'a (BoundSide, Expr)>,
    /// Conditional handler flavor.
    pub(crate) handler_kind: WriteHandlerKind,
    /// Conditional handlers.
    pub(crate) handlers: &'a EventHandlers,
    /// Statement span.
    pub(crate) span: SourceSpan,
}

/// Lowers `WRITE` into [`HirStmt::FileWrite`].
///
/// # Arguments
///
/// * `parts` - Borrowed `WRITE` AST parts.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_write_stmt(
    parts: &WriteStmtParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some((fc_id, rec_place, rec_dref_opt)) = resolve_write_target(
        parts.record,
        parts.target_mode,
        Some("WRITE"),
        parts.span,
        ctx,
    ) else {
        if let Some(fexpr) = parts.from {
            let _ignored = lower_expr_with_cat(fexpr, ctx);
        }
        let _ignored = lower_event_handlers(parts.handlers, ctx);
        return;
    };

    if parts.target_mode == WriteTargetMode::FileName {
        validate_file_mode_from_clause("WRITE", parts.from, &rec_place, parts.span, ctx);
    }
    let pre_from_moves =
        build_from_moves(parts.from, rec_dref_opt, fc_id, &rec_place, parts.span, ctx);

    let advancing = if let Some((side, adv_expr)) = parts.advancing {
        let _ignored = find_connector_mut(ctx.files, fc_id)
            .map(|fc| fc.print_mode = HirPrintAdvancingMode::LineAdvancing);
        lower_write_advancing(*side, adv_expr, ctx)
    } else {
        HirWriteAdvancing::Default
    };

    let handler_kind = match parts.handler_kind {
        WriteHandlerKind::None => HirWriteHandlerKind::None,
        WriteHandlerKind::EndOfPage => HirWriteHandlerKind::EndOfPage,
        WriteHandlerKind::InvalidKey => HirWriteHandlerKind::InvalidKey,
    };
    let (on_event, not_on_event) = lower_event_handlers(parts.handlers, ctx);
    let decls = resolve_decl_set_for_file(fc_id, ctx);

    out.push(HirStmt::FileWrite(Box::new(HirFileWriteStmt {
        file: fc_id,
        record_place: rec_place,
        pre_from_moves,
        advancing,
        handler_kind,
        on_event,
        not_on_event,
        decls,
        span: parts.span,
    })));
}

/// Borrowed AST parts of a `REWRITE` statement.
pub(crate) struct RewriteStmtParts<'a> {
    /// Record or file reference.
    pub(crate) record: &'a DataRef,
    /// Record-name vs `REWRITE FILE file-name` mode.
    pub(crate) target_mode: WriteTargetMode,
    /// Optional `FROM` source expression.
    pub(crate) from: Option<&'a Expr>,
    /// Record lock modifier (`WITH NO LOCK` / `WITH LOCK`).
    pub(crate) lock_mode: RewriteLockSpec,
    /// Optional lock-contention `RETRY` phrase.
    pub(crate) retry: Option<&'a FileRetryPhrase>,
    /// `INVALID KEY` handlers.
    pub(crate) handlers: &'a EventHandlers,
    /// Statement span.
    pub(crate) span: SourceSpan,
}

/// Lowers `REWRITE` into [`HirStmt::FileRewrite`].
///
/// # Arguments
///
/// * `parts` - Borrowed `REWRITE` AST parts.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_rewrite_stmt(
    parts: &RewriteStmtParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let record = parts.record;
    let target_mode = parts.target_mode;
    let from = parts.from;
    let handlers = parts.handlers;
    let span = parts.span;
    let retry = lower_file_retry_phrase(parts.retry, ctx);
    let Some((fc_id, rec_place, rec_dref_opt)) =
        resolve_write_target(record, target_mode, Some("REWRITE"), span, ctx)
    else {
        if let Some(fexpr) = from {
            let _ignored = lower_expr_with_cat(fexpr, ctx);
        }
        let _ignored = lower_event_handlers(handlers, ctx);
        return;
    };

    let strict_ls_rewrite = target_mode == WriteTargetMode::FileName
        || (matches!(
            ctx.dialect.base_dialect,
            Dialect::Cobol85 | Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023
        ) && ctx.dialect.explicit_relax_syntax != ExplicitSyntaxRelaxation::ExplicitlyRelaxed);
    if strict_ls_rewrite
        && find_connector(ctx.files, fc_id)
            .is_some_and(|fc| fc.organization == HirFileOrganization::LineSequential)
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            String::from("REWRITE not allowed on LINE SEQUENTIAL files"),
        ));
    }
    if target_mode == WriteTargetMode::FileName {
        validate_file_mode_from_clause("REWRITE", from, &rec_place, span, ctx);
    }

    let pre_from_moves = build_from_moves(from, rec_dref_opt, fc_id, &rec_place, span, ctx);
    let inline_presence = if handlers.on_event.is_empty() {
        HirInlineClausePresence::Absent
    } else {
        HirInlineClausePresence::Present
    };
    let (on_invalid_key, not_on_invalid_key) = lower_event_handlers(handlers, ctx);
    let decls = resolve_decl_set_for_file(fc_id, ctx);

    out.push(HirStmt::FileRewrite(Box::new(HirFileRewriteStmt {
        file: fc_id,
        record_place: rec_place,
        pre_from_moves,
        lock_policy: match parts.lock_mode {
            RewriteLockSpec::Default => HirRewriteLockPolicy::Default,
            RewriteLockSpec::WithNoLock => HirRewriteLockPolicy::WithNoLock,
            RewriteLockSpec::WithKeptLock => HirRewriteLockPolicy::WithKeptLock,
        },
        retry,
        inline_presence,
        on_invalid_key,
        not_on_invalid_key,
        decls,
        span,
    })));
}

/// Lowers `DELETE` (`Record` vs `DELETE FILE`) into [`HirStmt::FileDelete`] or [`HirStmt::FileDeletePhysical`].
///
/// # Arguments
///
/// * `files` - Target file symbols.
/// * `kind` - `Record` vs `PhysicalFile`.
/// * `handlers` - `INVALID KEY` / `ON EXCEPTION` handlers.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_delete_stmt(
    files: &[SymbolId],
    kind: DeleteKind,
    handlers: &EventHandlers,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let inline_presence = if handlers.on_event.is_empty() {
        HirInlineClausePresence::Absent
    } else {
        HirInlineClausePresence::Present
    };
    let (on_ev, not_on_ev) = lower_event_handlers(handlers, ctx);

    match kind {
        DeleteKind::Record => {
            let _ignored = files.first().map(|&fsym| {
                let Some(fc_id) = resolve_file_sym(fsym, span, ctx) else {
                    return;
                };
                if let Some(org) = find_connector(ctx.files, fc_id)
                    .filter(|fc| !ctx.report_catalog.report_file_syms.contains(&fc.name))
                    .map(|fc| fc.organization)
                {
                    match org {
                        HirFileOrganization::LineSequential => {
                            ctx.sink.emit(Diagnostic::error(
                                DiagnosticCode::E0007InvalidLayout,
                                Some(span),
                                String::from("DELETE not allowed on LINE SEQUENTIAL files"),
                            ));
                        }
                        HirFileOrganization::Sequential => {
                            ctx.sink.emit(Diagnostic::error(
                                DiagnosticCode::E0007InvalidLayout,
                                Some(span),
                                String::from("DELETE not allowed on SEQUENTIAL files"),
                            ));
                        }
                        HirFileOrganization::Relative | HirFileOrganization::Indexed => {}
                    }
                }
                let decls = resolve_decl_set_for_file(fc_id, ctx);
                out.push(HirStmt::FileDelete(Box::new(HirFileDeleteStmt {
                    file: fc_id,
                    inline_presence,
                    on_invalid_key: on_ev,
                    not_on_invalid_key: not_on_ev,
                    decls,
                    span,
                })));
            });
        }
        DeleteKind::PhysicalFile => {
            let mut entries = Vec::with_capacity(files.len());
            for &fsym in files {
                if let Some(fc_id) = resolve_file_sym(fsym, span, ctx) {
                    entries.push(HirDeletePhysicalEntry {
                        file: fc_id,
                        decls: resolve_decl_set_for_file(fc_id, ctx),
                    });
                }
            }
            if !entries.is_empty() {
                out.push(HirStmt::FileDeletePhysical(Box::new(
                    HirFileDeletePhysicalStmt {
                        entries,
                        inline_presence,
                        on_exception: on_ev,
                        not_on_exception: not_on_ev,
                        span,
                    },
                )));
            }
        }
    }
}

/// Borrowed AST parts of a `START` statement.
pub(crate) struct StartStmtParts<'a> {
    /// Target file symbol.
    pub(crate) file: SymbolId,
    /// Optional `(RelOp, DataRef)` key relation.
    pub(crate) key_rel: Option<&'a (RelOp, DataRef)>,
    /// `KeyRelation`, `First`, or `Last`.
    pub(crate) position: StartPositionSpec,
    /// Optional `WITH SIZE/LENGTH` expression.
    pub(crate) key_length: Option<&'a Expr>,
    /// `INVALID KEY` handlers.
    pub(crate) handlers: &'a EventHandlers,
    /// Statement span.
    pub(crate) span: SourceSpan,
}

/// Lowers `START` into [`HirStmt::FileStart`].
///
/// # Arguments
///
/// * `parts` - Borrowed `START` AST parts.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_start_stmt(
    parts: &StartStmtParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some(fc_id) = resolve_file_sym(parts.file, parts.span, ctx) else {
        if let Some(kl) = parts.key_length {
            let _ignored = lower_expr_with_cat(kl, ctx);
        }
        let _ignored = lower_event_handlers(parts.handlers, ctx);
        return;
    };
    if find_connector(ctx.files, fc_id).is_some_and(|fc| {
        !ctx.report_catalog.report_file_syms.contains(&fc.name)
            && matches!(
                fc.organization,
                HirFileOrganization::Sequential | HirFileOrganization::LineSequential
            )
    }) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(parts.span),
            String::from("START not allowed on SEQUENTIAL files"),
        ));
    }

    let mode = match parts.position {
        StartPositionSpec::First => HirStartMode::First,
        StartPositionSpec::Last => HirStartMode::Last,
        StartPositionSpec::KeyRelation => {
            let klen_hir = parts.key_length.map(|e| lower_expr_with_cat(e, ctx).0);
            if let Some((op, kref)) = parts.key_rel {
                let relation = match op {
                    RelOp::Eq => HirStartRelation::Equal,
                    RelOp::Gt => HirStartRelation::Greater,
                    RelOp::Ge => HirStartRelation::GreaterOrEqual,
                    RelOp::Lt => HirStartRelation::Less,
                    RelOp::Le => HirStartRelation::LessOrEqual,
                    RelOp::Ne => {
                        ctx.sink.emit(Diagnostic::error(
                            DiagnosticCode::E0008TypeMismatch,
                            Some(parts.span),
                            String::from("`START ... KEY` does not allow `NOT EQUAL` relation"),
                        ));
                        HirStartRelation::Equal
                    }
                };
                let (key_index, kplace) = match_split_key_alias(fc_id, kref, ctx).map_or_else(
                    || {
                        let kp = resolve_place(kref, ctx);
                        let ki = kp
                            .as_ref()
                            .map_or(0, |pl| match_indexed_key_slot(fc_id, pl, ctx));
                        (ki, kp)
                    },
                    |split_slot| (split_slot, None),
                );
                HirStartMode::Relation {
                    relation,
                    key_index,
                    key_place: kplace.map(Box::new),
                    key_length: klen_hir.map(Box::new),
                }
            } else {
                HirStartMode::Relation {
                    relation: HirStartRelation::Equal,
                    key_index: 0,
                    key_place: None,
                    key_length: klen_hir.map(Box::new),
                }
            }
        }
    };

    let inline_presence = if parts.handlers.on_event.is_empty() {
        HirInlineClausePresence::Absent
    } else {
        HirInlineClausePresence::Present
    };
    let (on_invalid_key, not_on_invalid_key) = lower_event_handlers(parts.handlers, ctx);
    let decls = resolve_decl_set_for_file(fc_id, ctx);

    out.push(HirStmt::FileStart(Box::new(HirFileStartStmt {
        file: fc_id,
        mode,
        inline_presence,
        on_invalid_key,
        not_on_invalid_key,
        decls,
        span: parts.span,
    })));
}

/// Lowers `UNLOCK` into [`HirStmt::FileUnlock`].
///
/// # Arguments
///
/// * `file` - Target file symbol.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_unlock_stmt(
    file: SymbolId,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some(fc_id) = resolve_file_sym(file, span, ctx) else {
        return;
    };
    let decls = resolve_decl_set_for_file(fc_id, ctx);
    out.push(HirStmt::FileUnlock(Box::new(HirFileUnlockStmt {
        file: fc_id,
        decls,
        span,
    })));
}

/// Borrowed AST parts of a `SORT` file statement (`Milestone M16`).
pub(crate) struct SortFileParts<'a> {
    /// `SD` file symbol.
    pub(crate) sd_file: SymbolId,
    /// `(KeyOrder, Vec<DataRef>)` key clauses.
    pub(crate) keys: &'a [(KeyOrder, Vec<DataRef>)],
    /// `WITH DUPLICATES IN ORDER`.
    pub(crate) duplicates_in_order: TruthValue,
    /// Optional `COLLATING SEQUENCE` symbol.
    pub(crate) collating_sequence: Option<SymbolId>,
    /// `USING` files.
    pub(crate) using_files: &'a [SymbolId],
    /// Optional `INPUT PROCEDURE`.
    pub(crate) input_proc: Option<&'a (QualifiedName, Option<QualifiedName>)>,
    /// `GIVING` files.
    pub(crate) giving_files: &'a [SymbolId],
    /// Optional `OUTPUT PROCEDURE`.
    pub(crate) output_proc: Option<&'a (QualifiedName, Option<QualifiedName>)>,
    /// Statement span.
    pub(crate) span: SourceSpan,
}

/// Lowers `SORT` into [`HirStmt::SortFile`].
///
/// # Arguments
///
/// * `parts` - Borrowed `SORT` AST parts.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_sort_file_stmt(
    parts: &SortFileParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some(sd_id) = resolve_sd_file_sym(parts.sd_file, parts.span, ctx) else {
        return;
    };
    let has_key_fields = parts.keys.iter().any(|(_, krefs)| !krefs.is_empty());
    if !has_key_fields {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(parts.span),
            String::from("file `SORT` requires `KEY` data-name"),
        ));
    }
    if parts.using_files.is_empty() && parts.input_proc.is_none() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(parts.span),
            String::from("file `SORT` requires `USING` or `INPUT PROCEDURE`"),
        ));
    }
    if parts.giving_files.is_empty() && parts.output_proc.is_none() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(parts.span),
            String::from("file `SORT` requires `GIVING` or `OUTPUT PROCEDURE`"),
        ));
    }
    let keys = resolve_sort_keys(parts.keys, ctx);
    let collating_alphabet = resolve_stmt_collation(parts.collating_sequence, ctx);
    let Some(input) = resolve_sort_input(parts.using_files, parts.input_proc, parts.span, ctx)
    else {
        return;
    };
    let Some(output) = resolve_sort_output(parts.giving_files, parts.output_proc, parts.span, ctx)
    else {
        return;
    };
    let sort_return_item = lookup_sort_return_item(ctx);

    out.push(HirStmt::SortFile(Box::new(HirSortFileStmt {
        sd_file: sd_id,
        keys,
        duplicates: match parts.duplicates_in_order {
            TruthValue::True => HirSortDuplicates::InOrder,
            TruthValue::False => HirSortDuplicates::Arbitrary,
        },
        collating_alphabet,
        input,
        output,
        sort_return_item,
        span: parts.span,
    })));
}

/// Borrowed AST parts of a `MERGE` statement (`Milestone M16`).
pub(crate) struct MergeFileParts<'a> {
    /// `SD` file symbol.
    pub(crate) sd_file: SymbolId,
    /// `(KeyOrder, Vec<DataRef>)` key clauses.
    pub(crate) keys: &'a [(KeyOrder, Vec<DataRef>)],
    /// Optional `COLLATING SEQUENCE` symbol.
    pub(crate) collating_sequence: Option<SymbolId>,
    /// `USING` files.
    pub(crate) using_files: &'a [SymbolId],
    /// `GIVING` files.
    pub(crate) giving_files: &'a [SymbolId],
    /// Optional `OUTPUT PROCEDURE`.
    pub(crate) output_proc: Option<&'a (QualifiedName, Option<QualifiedName>)>,
    /// Statement span.
    pub(crate) span: SourceSpan,
}

/// Lowers `MERGE` into [`HirStmt::MergeFile`].
///
/// # Arguments
///
/// * `parts` - Borrowed `MERGE` AST parts.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_merge_file_stmt(
    parts: &MergeFileParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some(sd_id) = resolve_sd_file_sym(parts.sd_file, parts.span, ctx) else {
        return;
    };
    let keys = resolve_sort_keys(parts.keys, ctx);
    let collating_alphabet = resolve_stmt_collation(parts.collating_sequence, ctx);
    let mut using_files = Vec::with_capacity(parts.using_files.len());
    for &fsym in parts.using_files {
        if let Some(fid) = resolve_file_sym(fsym, parts.span, ctx) {
            using_files.push(HirSortTransferFile {
                file: fid,
                decls: resolve_decl_set_for_file(fid, ctx),
            });
        }
    }
    let Some(output) = resolve_sort_output(parts.giving_files, parts.output_proc, parts.span, ctx)
    else {
        return;
    };
    let sort_return_item = lookup_sort_return_item(ctx);

    out.push(HirStmt::MergeFile(Box::new(HirMergeFileStmt {
        sd_file: sd_id,
        keys,
        collating_alphabet,
        using_files,
        output,
        sort_return_item,
        span: parts.span,
    })));
}

/// Lowers `RELEASE sd-rec [FROM src]` into [`HirStmt::ReleaseRecord`].
///
/// # Arguments
///
/// * `record` - `SD` record reference.
/// * `from` - Optional `FROM` source expression.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_release_stmt(
    record: &DataRef,
    from: Option<&Expr>,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some((sd_id, rec_place, rec_dref_opt)) =
        resolve_write_target(record, WriteTargetMode::RecordName, None, span, ctx)
    else {
        if let Some(fexpr) = from {
            let _ignored = lower_expr_with_cat(fexpr, ctx);
        }
        return;
    };
    if find_connector(ctx.files, sd_id).is_some_and(|fc| fc.kind != HirConnectorKind::Sd) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            String::from("RELEASE not allowed on this record item"),
        ));
    }
    let pre_from_moves = build_from_moves(from, rec_dref_opt, sd_id, &rec_place, span, ctx);
    let sort_return_item = lookup_sort_return_item(ctx);
    out.push(HirStmt::ReleaseRecord(Box::new(HirReleaseStmt {
        sd_file: sd_id,
        record_place: rec_place,
        pre_from_moves,
        sort_return_item,
        span,
    })));
}

/// Lowers `RETURN sd-file RECORD [INTO dst] AT END ...` into [`HirStmt::ReturnRecord`].
///
/// # Arguments
///
/// * `sd_file` - `SD` file symbol.
/// * `into` - Optional `INTO` destination reference.
/// * `handlers` - `AT END` / `NOT AT END` handlers.
/// * `header_end_span` - Lookahead span after `RETURN sd-file [RECORD] [INTO dst]`.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_return_stmt(
    sd_file: SymbolId,
    into: Option<&DataRef>,
    handlers: &EventHandlers,
    header_end_span: SourceSpan,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some(sd_id) = resolve_sd_file_sym_with_spans(sd_file, span, header_end_span, ctx) else {
        let _ignored = lower_stmt_slice_to_vec(&handlers.on_event, ctx);
        let _ignored = lower_stmt_slice_to_vec(&handlers.not_on_event, ctx);
        return;
    };
    let into_moves = build_into_moves(sd_id, into, span, ctx);
    let (at_end, not_at_end) = lower_event_handlers(handlers, ctx);
    let sort_return_item = lookup_sort_return_item(ctx);
    out.push(HirStmt::ReturnRecord(Box::new(HirReturnStmt {
        sd_file: sd_id,
        into_moves,
        at_end,
        not_at_end,
        sort_return_item,
        span,
    })));
}

/// Validates and lowers CODASYL `COBOL-61`..=`COBOL-68` `SEEK file-name [RECORD]`.
///
/// # Arguments
///
/// * `file` - Target file connector symbol.
/// * `span` - Statement span.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_seek_stmt(file: SymbolId, span: SourceSpan, ctx: &mut UnitLowerCtx<'_>) {
    if ctx.interner.resolve_original(file).ok() == Some("__MISSING_SEEK") {
        return;
    }
    let Some(resolved) =
        ctx.symtab
            .resolve_symbol(ctx.scope, file, &[], span, ctx.interner, ctx.sink)
    else {
        return;
    };
    let ResolvedSymbol::File(fc_id) = resolved else {
        let lbl = ctx.interner.resolve_original(file).unwrap_or("file");
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("`SEEK` target `{lbl}` is not a file connector"),
        ));
        return;
    };
    let _ignored = find_connector(ctx.files, fc_id).map(|fc| {
        if fc.kind == HirConnectorKind::Sd {
            let lbl = ctx.interner.resolve_original(file).unwrap_or("file");
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!("`SEEK` cannot be used on sort-merge (`SD`) file `{lbl}`"),
            ));
        } else if let Some(rk_id) = fc.relative_key_item {
            ctx.referenced_items.insert(rk_id);
        }
    });
}

#[cfg(test)]
use coblang_common::{ByteLength, ByteOffset, ExpansionId, FileId, ProcedureId};
#[cfg(test)]
use coblang_diag::{AssignClauseDefault, FeatureDisposition};
#[cfg(test)]
use coblang_hir::{
    HirDeclRef, HirDeclarativeRule, HirDeclarativeTrigger, HirFileConnector, HirGlobalFlag,
};
#[cfg(test)]
use coblang_syntax::ast::{
    AccessMode, AssignTarget, FileControlEntry, FileOrganization, LinageSpec, SelectOptionality,
};

/// Unit tests for `m14_fileio`.
#[cfg(test)]
mod tests;
