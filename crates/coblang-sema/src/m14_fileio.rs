//! Semantic validation, connector layout resolution, `DECLARATIVES` matching, and HIR lowering
//! for COBOL File I/O (`M14`), `INDEXED` ISAM (`M15`), and `SORT`/`MERGE` (`M16`).

use std::collections::{BTreeMap, BTreeSet};

use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, FileConnectorId, LevelNumber, ProcedureId,
    ProgramUnitId, ScaleFactor, ScopeId, SourceSpan, SymbolId,
};
use coblang_diag::{
    AssignClauseDefault, Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig,
    ExplicitSyntaxRelaxation, FeatureDisposition, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    DataCategory, DynamicOdoPresence, HirAdvancingSide, HirAlphabetTable, HirAltKeySpec,
    HirAltKeySuppression, HirAssignSpec, HirCloseDisposition, HirConnectorKind,
    HirConnectorSharing, HirDataItem, HirDeclRef, HirDeclarativeFileKey, HirDeclarativeRule,
    HirDeclarativeTrigger, HirDeletePhysicalEntry, HirDuplicateKeyPolicy, HirExpr,
    HirFileAccessMode, HirFileCloseEntry, HirFileCloseStmt, HirFileConnector, HirFileDeclSet,
    HirFileDeletePhysicalStmt, HirFileDeleteStmt, HirFileLockMode, HirFileOpenEntry,
    HirFileOpenStmt, HirFileOptionality, HirFileOrganization, HirFileReadStmt, HirFileRewriteStmt,
    HirFileSharingMode, HirFileStartStmt, HirFileUnlockStmt, HirFileWriteStmt, HirGlobalFlag,
    HirInlineClausePresence, HirKeySegment, HirLinageClause, HirLinageParam, HirMergeFileStmt,
    HirOpenMode, HirOpenOption, HirPlace, HirPrintAdvancingMode, HirReadLockPolicy, HirReadMode,
    HirRecordFormat, HirReleaseStmt, HirReturnStmt, HirSeqReadDir, HirSortDirection,
    HirSortDuplicates, HirSortFileStmt, HirSortInput, HirSortKeyDesc, HirSortOutput,
    HirSortTransferFile, HirStartMode, HirStartRelation, HirStmt, HirStorageSection, HirType,
    HirWriteAdvancing, HirWriteHandlerKind,
};
use coblang_syntax::ast::{
    AccessMode, AltKeySuppression, AssignModifier, AssignTarget, BoundSide, CloseDispositionSpec,
    CorrespondingMode, DataDivision, DataRef, DataRefModifier, DeclarativeSection, DeleteKind,
    DuplicatePolicy, EnvironmentDivision, EventHandlers, Expr, ExternalLinkage, FdOrSd, FdSdEntry,
    FileControlEntry, FileOrganization, GlobalVisibility, KeyOrder, LinageSpec, LockModeSpec,
    OpenMode, OpenOptionSpec, QualifiedName, ReadDirection, ReadLockSpec, RecordSizeClause, RelOp,
    SameAreaKind, SelectOptionality, SharingModeSpec, StartPositionSpec, Stmt, TruthValue,
    UseClause, ValueAtom, WriteHandlerKind, WriteTargetMode,
};

use crate::layout::SolvedDataLayout;
use crate::lower_hir::{
    UnitLowerCtx, lower_event_handlers, lower_expr_with_cat, lower_move_stmt, lower_stmt_slice,
    resolve_place, simple_place_for_item,
};
use crate::m8_flow::{const_int_expr, resolve_perform_proc_bounds};
use crate::symbols::{ResolvedSymbol, SymbolTable};

/// Shared environment arguments for resolving `FILE-CONTROL` and `FD`/`SD` entries.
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

/// Validates all `SELECT` + `FD`/`SD` declarations and resolves [`HirFileConnector`]s for `unit_id`.
///
/// # Arguments
///
/// * `env_div` - Parsed `ENVIRONMENT DIVISION`.
/// * `data_div` - Parsed `DATA DIVISION`.
/// * `fenv` - Shared file resolution lookup context.
/// * `items_mut` - Mutable program data-item arena (updated for `SAME RECORD AREA` aliasing).
/// * `sink` - Diagnostic sink.
pub fn resolve_unit_file_connectors(
    env_div: &EnvironmentDivision,
    data_div: &DataDivision,
    fenv: &FileResolveEnv<'_>,
    items_mut: &mut [HirDataItem],
    sink: &mut DiagnosticSink,
) -> Vec<HirFileConnector> {
    let mut connectors = fenv.layout.inherited_files.clone();
    let mut seen_selects = BTreeSet::new();
    let eff_prog_col = fenv.prog_collating_seq.or_else(|| {
        let sym = env_div.configuration.program_collating_sequence?;
        if fenv.interner.resolve_canonical(sym).unwrap_or("") == "EBCDIC" {
            Some(usize::MAX - 1)
        } else {
            None
        }
    });
    let eff_fenv = FileResolveEnv {
        prog_collating_seq: eff_prog_col,
        ..*fenv
    };

    for sel in &env_div.input_output.file_control {
        let fallback_idx = u32::try_from(connectors.len()).unwrap_or(0);
        let fc = resolve_single_connector(
            sel,
            data_div,
            fallback_idx,
            &mut seen_selects,
            &eff_fenv,
            sink,
        );
        connectors.push(fc);
    }

    let mut seen_fds = BTreeSet::new();
    for fd in &data_div.file_section {
        let lbl = fenv
            .interner
            .resolve_original(fd.file_name)
            .unwrap_or("file");
        if !seen_fds.insert(fd.file_name) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(fd.span),
                format!("duplicate file description for FILE {lbl}"),
            ));
        }
        if !seen_selects.contains(&fd.file_name) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                Some(fd.span),
                format!("'{lbl}' is not defined"),
            ));
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(fd.span),
                format!("'{lbl}' is not a file name"),
            ));
        }
    }

    apply_same_record_areas(
        &env_div.input_output.io_control.same_areas,
        &mut connectors,
        items_mut,
    );
    connectors.sort_by_key(|fc| fc.id.as_u32());
    validate_apply_commit_clauses(
        &env_div.input_output.io_control.apply_commit_targets,
        &connectors,
        fenv,
        sink,
    );
    connectors
}

/// Validates `I-O-CONTROL` `APPLY COMMIT [ON] target...` entries against resolved files and data items.
///
/// # Arguments
///
/// * `targets` - Parsed `(SymbolId, SourceSpan)` targets from `APPLY COMMIT`.
/// * `connectors` - Resolved [`HirFileConnector`]s in the unit.
/// * `fenv` - Shared file resolution environment.
/// * `sink` - Diagnostic sink.
fn validate_apply_commit_clauses(
    targets: &[(SymbolId, SourceSpan)],
    connectors: &[HirFileConnector],
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    let mut seen = BTreeSet::new();
    for &(sym, sp) in targets {
        if !seen.insert(sym) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sp),
                String::from("duplicate `APPLY COMMIT` target"),
            ));
            continue;
        }
        let Some(resolved) =
            fenv.symtab
                .resolve_symbol(fenv.scope, sym, &[], sp, fenv.interner, sink)
        else {
            continue;
        };
        match resolved {
            ResolvedSymbol::File(fid) => {
                if connectors
                    .get(fid.as_u32() as usize)
                    .is_some_and(|fc| fc.kind == HirConnectorKind::Sd)
                {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(sp),
                        String::from("`APPLY COMMIT` invalid for `SORT` (`SD`) file"),
                    ));
                }
            }
            ResolvedSymbol::DataItem(did) => {
                fenv.layout
                    .items
                    .get(did.as_u32() as usize)
                    .into_iter()
                    .for_each(|item| {
                        let lbl = fenv.interner.resolve_original(sym).unwrap_or("item");
                        sink.emit(Diagnostic::warning(
                            DiagnosticCode::W0006GeneralWarning,
                            WarningGroup::Unfinished,
                            Some(item.span),
                            format!("`APPLY COMMIT` on data item `{lbl}` is ignored"),
                        ));
                        if item.redefines.is_some() {
                            sink.emit(Diagnostic::error(
                                DiagnosticCode::E0007InvalidLayout,
                                Some(sp),
                                String::from("`REDEFINES` field not allowed in `APPLY COMMIT`"),
                            ));
                        } else if item.level != LevelNumber::Hierarchy(1)
                            && item.level != LevelNumber::Independent77
                        {
                            sink.emit(Diagnostic::error(
                                DiagnosticCode::E0007InvalidLayout,
                                Some(sp),
                                String::from("`APPLY COMMIT` data item must be level `01` or `77`"),
                            ));
                        }
                    });
            }
            _ => {}
        }
    }
}

/// Resolves a single `SELECT` entry alongside its matching `FD`/`SD` entry.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `data_div` - AST `DATA DIVISION`.
/// * `fallback_idx` - Fallback connector index when `FD`/`SD` is missing.
/// * `seen_selects` - Duplicate `SELECT` tracker.
/// * `fenv` - Shared file resolution lookup context.
/// * `sink` - Diagnostic sink.
fn resolve_single_connector(
    sel: &FileControlEntry,
    data_div: &DataDivision,
    fallback_idx: u32,
    seen_selects: &mut BTreeSet<SymbolId>,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> HirFileConnector {
    let ast_fd = data_div
        .file_section
        .iter()
        .find(|fd| fd.file_name == sel.file_name);
    let kind = match ast_fd.map(|f| f.kind) {
        Some(FdOrSd::Sd) => HirConnectorKind::Sd,
        Some(FdOrSd::Fd) | None => HirConnectorKind::Fd,
    };
    let is_dup_select = validate_select_entry_rules(sel, kind, ast_fd, seen_selects, fenv, sink);
    let (fc_id, records, max_rec_from_01) =
        resolve_select_fd_binding(sel, is_dup_select, fallback_idx, fenv, sink);

    let sharing = resolve_connector_sharing(sel.file_name, fc_id, ast_fd, fenv);
    let (assign, is_printer_assign) = resolve_assign_spec(sel, fenv, sink);
    let has_reports = ast_fd.is_some_and(|fd| !fd.reports.is_empty());
    let is_pure_report_fd = has_reports && records.is_empty();
    let (mut record_format, mut min_record_bytes, mut max_record_bytes, depending_on_item) =
        resolve_record_framing(ast_fd, &records, max_rec_from_01, sel.span, fenv, sink);
    let organization = if is_pure_report_fd {
        HirFileOrganization::LineSequential
    } else {
        map_organization(sel.organization)
    };
    if is_pure_report_fd || (has_reports && organization == HirFileOrganization::LineSequential) {
        record_format = HirRecordFormat::Varying;
        min_record_bytes = 0;
        max_record_bytes = max_record_bytes.max(4096);
    }

    validate_fd_code_set(ast_fd, fenv, sink);
    let (status_item, secondary_status_item) = resolve_status_items(sel, fenv, sink);
    let relative_key_item = resolve_and_validate_relative_key(sel, fc_id, fenv, sink);

    let (primary_split_name, primary_key_items, primary_key_segments) =
        resolve_primary_key(sel, fc_id, &records, fenv, sink);
    let alternate_keys = resolve_alternate_keys(sel, fc_id, &records, fenv, sink);
    validate_indexed_key_bounds_and_collation(
        sel,
        organization,
        min_record_bytes,
        &primary_key_items,
        &primary_key_segments,
        &alternate_keys,
        fenv,
        sink,
    );
    let linage = ast_fd
        .and_then(|fd| fd.linage.as_ref())
        .and_then(|lin| resolve_linage_clause(fc_id, lin, fenv, sink));

    let print_mode = if is_printer_assign || linage.is_some() || has_reports {
        HirPrintAdvancingMode::LineAdvancing
    } else {
        HirPrintAdvancingMode::RawBinary
    };
    let padding_byte = resolve_padding_byte(sel.padding_char, fenv.interner);
    let collating_alphabet =
        resolve_collation_index(sel.collating_sequence, kind, organization, fenv);

    HirFileConnector {
        id: fc_id,
        name: sel.file_name,
        kind,
        sharing,
        record_area_group: fc_id,
        organization,
        access_mode: map_access_mode(sel.access_mode),
        optionality: match sel.optionality {
            SelectOptionality::Required => HirFileOptionality::Required,
            SelectOptionality::Optional => HirFileOptionality::Optional,
        },
        assign,
        record_format,
        min_record_bytes,
        max_record_bytes,
        depending_on_item,
        records,
        status_item,
        secondary_status_item,
        relative_key_item,
        primary_split_name,
        primary_key_items,
        primary_key_segments,
        alternate_keys,
        lock_mode: match sel.lock_mode {
            None => HirFileLockMode::Default,
            Some(LockModeSpec::Manual) => HirFileLockMode::Manual,
            Some(LockModeSpec::Automatic) => HirFileLockMode::Automatic,
            Some(LockModeSpec::Exclusive) => HirFileLockMode::Exclusive,
        },
        sharing_mode: sel.sharing_mode.map(|s| match s {
            SharingModeSpec::AllOther => HirFileSharingMode::AllOther,
            SharingModeSpec::NoOther => HirFileSharingMode::NoOther,
            SharingModeSpec::ReadOnly => HirFileSharingMode::ReadOnly,
        }),
        padding_byte,
        print_mode,
        linage,
        collating_alphabet,
        span: sel.span,
    }
}

/// Resolves the `FILE SECTION` `FD`/`SD` layout binding for a `SELECT` clause, or emits `E0007`.
///
/// # Arguments
///
/// * `sel` - `SELECT` file-control AST entry.
/// * `is_dup_select` - Whether `sel` was already flagged as a duplicate `SELECT`.
/// * `fallback_idx` - Fallback [`FileConnectorId`] index when `FD`/`SD` is absent.
/// * `fenv` - File resolution lookup context.
/// * `sink` - Diagnostic sink.
fn resolve_select_fd_binding(
    sel: &FileControlEntry,
    is_dup_select: bool,
    fallback_idx: u32,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> (FileConnectorId, Vec<DataItemId>, u32) {
    let fd_binding = (!is_dup_select)
        .then(|| {
            fenv.layout
                .fd_bindings
                .iter()
                .find(|(fname, ..)| *fname == sel.file_name)
        })
        .flatten();
    if let Some((_, id, recs, max_b, _)) = fd_binding {
        (*id, recs.clone(), *max_b)
    } else {
        let lbl = fenv
            .interner
            .resolve_original(sel.file_name)
            .unwrap_or("file");
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(sel.span),
            format!("missing file description for FILE {lbl}"),
        ));
        (FileConnectorId::new(fallback_idx), Vec::new(), 0)
    }
}

/// Returns a 1-byte [`SourceSpan`] positioned at the trailing byte of `span`.
///
/// # Arguments
///
/// * `span` - Multi-token clause or statement span.
#[must_use]
const fn end_token_span(span: SourceSpan) -> SourceSpan {
    let end = span.end_saturating().as_u32();
    let start = if end > span.start.as_u32() {
        end - 1
    } else {
        span.start.as_u32()
    };
    SourceSpan::new(
        span.file_id,
        ByteOffset::new(start),
        ByteLength::new(1),
        span.expansion_id,
    )
}

/// Formats an AST [`FileOrganization`] label for diagnostic messages.
///
/// # Arguments
///
/// * `org` - Parsed [`FileOrganization`].
#[must_use]
const fn organization_diag_label(org: FileOrganization) -> &'static str {
    match org {
        FileOrganization::Sequential => "SEQUENTIAL",
        FileOrganization::LineSequential => "LINE SEQUENTIAL",
        FileOrganization::Relative => "RELATIVE",
        FileOrganization::Indexed => "INDEXED",
    }
}

/// Emits semantic diagnostics for duplicate `SELECT`, duplicate `ORGANIZATION`, missing `ASSIGN`, or mismatched keys/access.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `kind` - `FD` vs `SD` classification.
/// * `ast_fd` - Optional matching `FD`/`SD` entry.
/// * `seen_selects` - Set of previously seen `SELECT` file symbols.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn validate_select_entry_rules(
    sel: &FileControlEntry,
    kind: HirConnectorKind,
    ast_fd: Option<&FdSdEntry>,
    seen_selects: &mut BTreeSet<SymbolId>,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> bool {
    let is_dup = !seen_selects.insert(sel.file_name);
    let lbl = fenv
        .interner
        .resolve_original(sel.file_name)
        .unwrap_or("file");
    if is_dup {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(sel.span),
            format!("duplicate `SELECT` clause for file `{lbl}`"),
        ));
    }
    if sel.organization_clause_count > 1 {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(sel.span),
            String::from("duplicate `ORGANIZATION` clause in `SELECT` entry"),
        ));
    }
    if sel.assign_targets.is_empty() && kind == HirConnectorKind::Fd {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(sel.span),
            String::from("`SELECT` entry requires an `ASSIGN TO` clause"),
        ));
    }
    if matches!(
        sel.organization,
        FileOrganization::Sequential | FileOrganization::LineSequential
    ) && matches!(sel.access_mode, AccessMode::Random | AccessMode::Dynamic)
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(sel.span),
            format!("ORGANIZATION clause is invalid for file '{lbl}'"),
        ));
    }
    let org_lbl = organization_diag_label(sel.organization);
    let has_fd_binding = fenv
        .layout
        .fd_bindings
        .iter()
        .any(|&(fs, ..)| fs == sel.file_name);
    if sel.organization != FileOrganization::Relative
        && sel.relative_key.is_some()
        && (ast_fd.is_some() || !has_fd_binding)
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(end_token_span(sel.span)),
            format!("cannot use RELATIVE KEY clause on {org_lbl} files"),
        ));
    }
    if sel.organization != FileOrganization::Indexed
        && (sel.record_key.is_some() || !sel.alternate_keys.is_empty())
    {
        let rk_sp = sel
            .record_key
            .as_ref()
            .map_or_else(|| end_token_span(sel.span), |rk| rk.span);
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(rk_sp),
            format!("cannot use RECORD KEY clause on {org_lbl} files"),
        ));
    }
    let has_lock_fallback_key = sel.lock_mode.is_some()
        && ast_fd.is_some_and(|fd| {
            fd.records
                .iter()
                .any(|r| r.level != LevelNumber::Hierarchy(1))
        });
    if sel.organization == FileOrganization::Indexed
        && sel.record_key.is_none()
        && sel.relative_key.is_none()
        && !has_lock_fallback_key
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(sel.span),
            String::from("`ORGANIZATION IS INDEXED` requires a `RECORD KEY` clause"),
        ));
    }
    if sel.organization == FileOrganization::Relative
        && matches!(sel.access_mode, AccessMode::Random | AccessMode::Dynamic)
        && sel.relative_key.is_none()
        && sel.record_key.is_none()
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(sel.span),
            String::from("`RELATIVE` file with `RANDOM`/`DYNAMIC` access requires `RELATIVE KEY`"),
        ));
    }
    is_dup
}

/// Checks whether `item_id` is variably located following a preceding `OCCURS DEPENDING ON` sibling.
///
/// # Arguments
///
/// * `item_id` - Candidate [`DataItemId`].
/// * `items` - Solved data-item arena.
#[must_use]
fn is_variably_located_after_odo(item_id: DataItemId, items: &[HirDataItem]) -> bool {
    let mut cur_id = item_id;
    while let Some(cur) = items.get(cur_id.as_u32() as usize) {
        let Some(pid) = cur.parent else {
            break;
        };
        let Some(parent) = items.get(pid.as_u32() as usize) else {
            break;
        };
        for &sib_id in &parent.children {
            if sib_id == cur_id {
                break;
            }
            if subtree_has_odo(sib_id, items) {
                return true;
            }
        }
        cur_id = pid;
    }
    false
}

/// Returns `true` when `root_id` or any descendant carries an `OCCURS DEPENDING ON` dimension.
///
/// # Arguments
///
/// * `root_id` - Root [`DataItemId`] to inspect.
/// * `items` - Solved data-item arena.
#[must_use]
fn subtree_has_odo(root_id: DataItemId, items: &[HirDataItem]) -> bool {
    let mut stack = vec![root_id];
    while let Some(id) = stack.pop() {
        let Some(it) = items.get(id.as_u32() as usize) else {
            continue;
        };
        if it.dimensions.iter().any(|d| d.depending_on.is_some()) {
            return true;
        }
        stack.extend_from_slice(&it.children);
    }
    false
}

/// Resolves and validates `FILE STATUS` (storage section, ODO placement, category, usage, and 2-char length)
/// plus optional VSAM secondary status items.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn resolve_status_items(
    sel: &FileControlEntry,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> (Option<DataItemId>, Option<DataItemId>) {
    let st_span = end_token_span(sel.span);
    let status_item = sel
        .file_status
        .as_ref()
        .and_then(|p| validate_primary_status_path(p, st_span, fenv, sink));
    let secondary_status_item = sel.secondary_status.as_ref().and_then(|p| {
        emit_vsam_status_diagnostic(sel, fenv, sink);
        resolve_path_item(p, st_span, fenv, sink)
    });
    (status_item, secondary_status_item)
}

/// Resolves and validates a primary `FILE STATUS` symbol path.
///
/// # Arguments
///
/// * `path` - Qualified symbol path from `FILE STATUS IS`.
/// * `span` - `SELECT` span for diagnostics.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn validate_primary_status_path(
    path: &[SymbolId],
    span: SourceSpan,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> Option<DataItemId> {
    let (&base, quals) = path.split_first()?;
    let lbl = fenv.interner.resolve_original(base).unwrap_or("status");
    let resolved =
        fenv.symtab
            .resolve_symbol(fenv.scope, base, quals, span, fenv.interner, sink)?;
    let st_id = match resolved {
        ResolvedSymbol::DataItem(id) => id,
        ResolvedSymbol::Constant(_) => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!("FILE STATUS '{lbl}' is not a field"),
            ));
            return None;
        }
        _ => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!("FILE STATUS '{lbl}' must be an alphanumeric or numeric field"),
            ));
            return None;
        }
    };
    let status_item_def = fenv.layout.items.get(st_id.as_u32() as usize)?;
    if matches!(status_item_def.section, HirStorageSection::FileSection(_)) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("FILE STATUS '{lbl}' must be in WORKING-STORAGE, LOCAL-STORAGE or LINKAGE"),
        ));
    }
    if is_variably_located_after_odo(st_id, &fenv.layout.items) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("FILE STATUS '{lbl}' may not be located after an OCCURS DEPENDING field"),
        ));
    }
    validate_status_item_type(status_item_def, lbl, span, sink);
    Some(st_id)
}

/// Validates the [`HirType`] and 2-character requirement of a `FILE STATUS` data item.
///
/// # Arguments
///
/// * `st_it` - Resolved [`HirDataItem`].
/// * `lbl` - Original identifier spelling.
/// * `span` - Diagnostic span.
/// * `sink` - Diagnostic sink.
fn validate_status_item_type(
    st_it: &HirDataItem,
    lbl: &str,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    match &st_it.ty {
        HirType::Alphanumeric { byte_len, .. }
        | HirType::Alphabetic { byte_len, .. }
        | HirType::Group {
            static_byte_len: byte_len,
            ..
        } => {
            if *byte_len != 2 {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    format!("FILE STATUS '{lbl}' must be 2 characters long"),
                ));
            }
        }
        HirType::ZonedDecimal { digits, scale, .. } => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Unfinished,
                Some(span),
                format!(
                    "FILE STATUS '{lbl}' is a numeric field, but I-O status codes are not numeric in general"
                ),
            ));
            if *scale != ScaleFactor::ZERO {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    format!("FILE STATUS '{lbl}' may not be a decimal or have a PIC with a P"),
                ));
            } else if digits.get() != 2 {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    format!("FILE STATUS '{lbl}' must be 2 characters long"),
                ));
            }
        }
        HirType::BinaryInt { .. }
        | HirType::PackedDecimal { .. }
        | HirType::FloatBinary { .. }
        | HirType::FloatDecimal { .. } => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Unfinished,
                Some(span),
                format!(
                    "FILE STATUS '{lbl}' is a numeric field, but I-O status codes are not numeric in general"
                ),
            ));
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!("FILE STATUS '{lbl}' must be USAGE DISPLAY"),
            ));
        }
        _ => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!("FILE STATUS '{lbl}' must be an alphanumeric or numeric field"),
            ));
        }
    }
}

/// Emits dialect-governed warning or error for secondary VSAM status (`FILE STATUS s1 s2`).
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn emit_vsam_status_diagnostic(
    sel: &FileControlEntry,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    let disp = fenv
        .dialect
        .feature_rules
        .get("vsam-status")
        .copied()
        .unwrap_or(match fenv.dialect.base_dialect {
            Dialect::Ibm => FeatureDisposition::Ignore,
            Dialect::Cobol85 | Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023 => {
                FeatureDisposition::Unconformable
            }
            _ => FeatureDisposition::Warning,
        });
    let sp = end_token_span(sel.span);
    match disp {
        FeatureDisposition::Ok | FeatureDisposition::Ignore => {}
        FeatureDisposition::Error | FeatureDisposition::Unconformable => {
            let std_lbl = match fenv.dialect.base_dialect {
                Dialect::Cobol85 => "COBOL 85",
                Dialect::Cobol2002 => "COBOL 2002",
                Dialect::Cobol2014 => "COBOL 2014",
                Dialect::Cobol2023 => "COBOL 2023",
                _ => "active COBOL standard",
            };
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sp),
                format!("VSAM status does not conform to {std_lbl}"),
            ));
        }
        FeatureDisposition::Warning
        | FeatureDisposition::Archaic
        | FeatureDisposition::Obsolete => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0002Obsolete,
                WarningGroup::Obsolete,
                Some(sp),
                String::from("VSAM status ignored"),
            ));
        }
    }
}

/// Resolves [`HirConnectorSharing`] (`UnitOwned` vs `External`) for an `FD`/`SD`.
///
/// # Arguments
///
/// * `file_name` - Internal file symbol.
/// * `fc_id` - Assigned local [`FileConnectorId`].
/// * `ast_fd` - Optional matching [`FdSdEntry`].
/// * `fenv` - Shared file resolution context.
fn resolve_connector_sharing(
    file_name: SymbolId,
    fc_id: FileConnectorId,
    ast_fd: Option<&FdSdEntry>,
    fenv: &FileResolveEnv<'_>,
) -> HirConnectorSharing {
    if let Some(ExternalLinkage::External(ext_opt)) = ast_fd.map(|fd| &fd.external) {
        let ext_sym = ext_opt.unwrap_or(file_name);
        let ext_name = fenv
            .interner
            .resolve_original(ext_sym)
            .unwrap_or("EXTERNAL_FILE")
            .to_ascii_uppercase();
        HirConnectorSharing::External {
            external_name: ext_name,
        }
    } else {
        HirConnectorSharing::UnitOwned {
            owner_unit: fenv.unit_id,
            owner_fc: fc_id,
        }
    }
}

/// Strips IBM OS/VS external `ASSIGN` device/organization prefixes (`S-`, `AS-`, `*-S-`, `*-AS-`).
///
/// # Arguments
///
/// * `raw` - Original external `ASSIGN` identifier.
#[must_use]
fn strip_external_assign_prefix(raw: &str) -> Option<&str> {
    let upper = raw.to_ascii_uppercase();
    for marker in ["-AS-", "-S-"] {
        if let Some(pos) = upper.rfind(marker) {
            let tail = raw.get(pos + marker.len()..)?;
            if !tail.is_empty() {
                return Some(tail);
            }
        }
    }
    for prefix in ["AS-", "S-"] {
        if upper.starts_with(prefix) {
            let tail = raw.get(prefix.len()..)?;
            if !tail.is_empty() {
                return Some(tail);
            }
        }
    }
    None
}

/// Resolves an external `ASSIGN` symbol, stripping IBM `DA-S-` / `AS-` prefixes and warning when non-IBM.
///
/// # Arguments
///
/// * `orig` - Original unquoted `ASSIGN` name.
/// * `span` - `SELECT` span for diagnostics.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn resolve_external_assign_name(
    orig: &str,
    span: SourceSpan,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> String {
    if let Some(stripped) = strip_external_assign_prefix(orig) {
        if fenv.dialect.base_dialect != Dialect::Ibm {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Unfinished,
                Some(span),
                format!("ASSIGN {orig} interpreted as '{stripped}'"),
            ));
        }
        String::from(stripped)
    } else {
        String::from(orig)
    }
}

/// Emits `-fassign-*` feature disposition diagnostics when configured via CLI or `.conf`.
///
/// # Arguments
///
/// * `rule_key` - `.conf` feature key (`"assign-variable"`, `"assign-ext-dyn"`, etc.).
/// * `msg` - Diagnostic message.
/// * `span` - Diagnostic span.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn emit_assign_feature_rule(
    rule_key: &str,
    msg: &str,
    span: SourceSpan,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    let Some(&disp) = fenv.dialect.feature_rules.get(rule_key) else {
        return;
    };
    match disp {
        FeatureDisposition::Ok | FeatureDisposition::Ignore => {}
        FeatureDisposition::Error | FeatureDisposition::Unconformable => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                String::from(msg),
            ));
        }
        FeatureDisposition::Warning
        | FeatureDisposition::Archaic
        | FeatureDisposition::Obsolete => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Unfinished,
                Some(span),
                String::from(msg),
            ));
        }
    }
}

/// Resolves the `ASSIGN TO` target list into [`HirAssignSpec`] plus a printer hint flag.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn resolve_assign_spec(
    sel: &FileControlEntry,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> (HirAssignSpec, bool) {
    let Some(first) = sel.assign_targets.first() else {
        let fallback = fenv
            .interner
            .resolve_original(sel.file_name)
            .unwrap_or("SORTWORK");
        return (HirAssignSpec::EnvOrLiteral(String::from(fallback)), false);
    };
    match first {
        AssignTarget::Literal(sym) => {
            let txt = fenv.interner.resolve_original(*sym).unwrap_or("");
            (HirAssignSpec::Literal(String::from(txt)), false)
        }
        AssignTarget::Device(sym) => {
            let canon = fenv.interner.resolve_canonical(*sym).unwrap_or("");
            match canon {
                "KEYBOARD" | "STDIN" => (HirAssignSpec::KeyboardDevice, false),
                "DISPLAY" | "STDOUT" => (HirAssignSpec::DisplayDevice, true),
                "SYSERR" | "STDERR" => (HirAssignSpec::Literal(String::from(":CE:")), true),
                _ => {
                    let fallback = fenv
                        .interner
                        .resolve_original(sel.file_name)
                        .unwrap_or("SORTWORK");
                    (
                        HirAssignSpec::EnvOrLiteral(String::from(fallback)),
                        canon == "PRINTER",
                    )
                }
            }
        }
        AssignTarget::Name { sym, modifier } => {
            let is_printer = *modifier == AssignModifier::Printer;
            let orig = fenv.interner.resolve_original(*sym).unwrap_or("");
            match modifier {
                AssignModifier::External => {
                    emit_assign_feature_rule(
                        "assign-ext-dyn",
                        "ASSIGN EXTERNAL/DYNAMIC used",
                        sel.span,
                        fenv,
                        sink,
                    );
                    let ext = resolve_external_assign_name(orig, sel.span, fenv, sink);
                    (HirAssignSpec::ExternalEnv(ext), false)
                }
                AssignModifier::Dynamic => {
                    resolve_explicit_dynamic_assign(*sym, orig, sel.span, fenv, sink)
                }
                AssignModifier::Printer | AssignModifier::Unspecified | AssignModifier::Disk => {
                    if matches!(
                        fenv.dialect.assign_clause,
                        AssignClauseDefault::Dynamic | AssignClauseDefault::MicroFocus
                    ) && let Some(ResolvedSymbol::DataItem(did)) =
                        fenv.symtab.resolve_symbol_silent(fenv.scope, *sym, &[])
                    {
                        emit_assign_feature_rule(
                            "assign-variable",
                            "ASSIGN variable used",
                            sel.span,
                            fenv,
                            sink,
                        );
                        (HirAssignSpec::DynamicItem(did), is_printer)
                    } else if fenv.dialect.assign_clause == AssignClauseDefault::External {
                        let ext = resolve_external_assign_name(orig, sel.span, fenv, sink);
                        (HirAssignSpec::ExternalEnv(ext), is_printer)
                    } else {
                        let ext = resolve_external_assign_name(orig, sel.span, fenv, sink);
                        (HirAssignSpec::EnvOrLiteral(ext), is_printer)
                    }
                }
            }
        }
    }
}

/// Resolves an explicit `ASSIGN TO DYNAMIC <sym>` clause, honoring `implicit-assign-dynamic-var`.
///
/// # Arguments
///
/// * `sym` - Target variable symbol.
/// * `orig` - Original spelling of `sym`.
/// * `span` - Enclosing `SELECT` clause span.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn resolve_explicit_dynamic_assign(
    sym: SymbolId,
    orig: &str,
    span: SourceSpan,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> (HirAssignSpec, bool) {
    emit_assign_feature_rule(
        "assign-ext-dyn",
        "ASSIGN EXTERNAL/DYNAMIC used",
        span,
        fenv,
        sink,
    );
    if fenv
        .symtab
        .resolve_symbol_silent(fenv.scope, sym, &[])
        .is_some()
        && let Some(did) = resolve_path_item(&[sym], span, fenv, sink)
    {
        return (HirAssignSpec::DynamicItem(did), false);
    }
    let disp = fenv
        .dialect
        .feature_rules
        .get("implicit-assign-dynamic-var")
        .copied()
        .unwrap_or(FeatureDisposition::Warning);
    match disp {
        FeatureDisposition::Error | FeatureDisposition::Unconformable => {
            let _ = resolve_path_item(&[sym], span, fenv, sink);
            (HirAssignSpec::EnvOrLiteral(String::from(orig)), false)
        }
        FeatureDisposition::Warning
        | FeatureDisposition::Archaic
        | FeatureDisposition::Obsolete => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::DialectExtension,
                Some(end_token_span(span)),
                format!("variable '{orig}' will be implicitly defined"),
            ));
            (
                HirAssignSpec::Literal(format!("\x00UNSET_IMPLICIT:{orig}")),
                false,
            )
        }
        FeatureDisposition::Ok | FeatureDisposition::Ignore => (
            HirAssignSpec::Literal(format!("\x00UNSET_IMPLICIT:{orig}")),
            false,
        ),
    }
}

/// Computes `(record_format, min_bytes, max_bytes, depending_on)` for an `FD`/`SD`.
///
/// # Arguments
///
/// * `ast_fd` - Optional AST `FD`/`SD` entry.
/// * `records` - Associated `01` record `DataItemId`s.
/// * `max_from_01` - Maximum static byte size across `01` records.
/// * `span` - Diagnostic span.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn resolve_record_framing(
    ast_fd: Option<&FdSdEntry>,
    records: &[DataItemId],
    max_from_01: u32,
    span: SourceSpan,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> (HirRecordFormat, u32, u32, Option<DataItemId>) {
    let mut min_01 = u32::MAX;
    let mut has_odo_01 = false;
    let mut min_odo_01 = u32::MAX;
    for &rid in records {
        if let Some(it) = fenv.layout.items.get(rid.as_u32() as usize) {
            min_01 = min_01.min(it.total_byte_size.max(1));
            if let Some((odo_min, _)) = compute_record_odo_min_bytes(it, &fenv.layout.items) {
                has_odo_01 = true;
                min_odo_01 = min_odo_01.min(odo_min.max(1));
            }
        }
    }
    let eff_max_01 = max_from_01.max(1);
    let eff_min_01 = if has_odo_01 {
        min_odo_01.min(min_01).min(eff_max_01)
    } else if min_01 == u32::MAX {
        eff_max_01
    } else {
        min_01
    };

    let rspan = ast_fd.and_then(|fd| fd.record_clause_span).unwrap_or(span);
    match ast_fd.and_then(|fd| fd.record_size.as_ref()) {
        Some(RecordSizeClause::Varying {
            min_bytes,
            max_bytes,
            depending_on,
        }) => resolve_varying_record_clause(
            ast_fd,
            (*min_bytes, *max_bytes, depending_on.as_deref()),
            (eff_min_01, eff_max_01, has_odo_01),
            records,
            rspan,
            fenv,
            sink,
        ),
        Some(RecordSizeClause::Contains {
            min_bytes,
            max_bytes: Some(hi_decl),
        }) => {
            if *min_bytes >= *hi_decl {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(rspan),
                    String::from("RECORD clause invalid"),
                ));
            } else {
                validate_record_size_against_01_records(
                    ast_fd,
                    Some(*min_bytes),
                    Some(*hi_decl),
                    records,
                    fenv,
                    sink,
                );
            }
            let lo = (*min_bytes).max(1);
            let hi = (*hi_decl).max(lo).max(eff_max_01);
            let fmt = if lo < hi || has_odo_01 {
                HirRecordFormat::Varying
            } else {
                HirRecordFormat::Fixed
            };
            (fmt, lo, hi, None)
        }
        Some(RecordSizeClause::Contains {
            min_bytes,
            max_bytes: None,
        }) => {
            if *min_bytes > 0 {
                validate_record_size_against_01_records(
                    ast_fd,
                    None,
                    Some(*min_bytes),
                    records,
                    fenv,
                    sink,
                );
            }
            let hi = (*min_bytes).max(eff_max_01);
            let fmt = if eff_min_01 < hi || has_odo_01 {
                HirRecordFormat::Varying
            } else {
                HirRecordFormat::Fixed
            };
            let lo = if fmt == HirRecordFormat::Varying {
                eff_min_01
            } else {
                hi
            };
            (fmt, lo, hi, None)
        }
        None => {
            let fmt = if eff_min_01 < eff_max_01 || has_odo_01 {
                HirRecordFormat::Varying
            } else {
                HirRecordFormat::Fixed
            };
            (fmt, eff_min_01, eff_max_01, None)
        }
    }
}

/// Validates and resolves a `RECORD IS VARYING` clause on an `FD`/`SD`.
///
/// # Arguments
///
/// * `ast_fd` - Optional `FD`/`SD` AST entry.
/// * `clause` - `(min_bytes, max_bytes, depending_on)` tuple.
/// * `implied` - `(eff_min_01, eff_max_01, has_odo_01)` tuple.
/// * `records` - Associated `01` record [`DataItemId`]s.
/// * `rspan` - `RECORD` clause source span.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn resolve_varying_record_clause(
    ast_fd: Option<&FdSdEntry>,
    clause: (Option<u32>, Option<u32>, Option<&[SymbolId]>),
    implied: (u32, u32, bool),
    records: &[DataItemId],
    rspan: SourceSpan,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> (HirRecordFormat, u32, u32, Option<DataItemId>) {
    let (min_bytes, max_bytes, depending_on) = clause;
    let (eff_min_01, eff_max_01, has_odo_01) = implied;
    if let (Some(lo_d), Some(hi_d)) = (min_bytes, max_bytes)
        && lo_d >= hi_d
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(rspan),
            String::from("RECORD clause invalid"),
        ));
    } else if min_bytes.is_none()
        && max_bytes.is_none()
        && depending_on.is_none()
        && !records.is_empty()
        && eff_min_01 == eff_max_01
        && !has_odo_01
    {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::DialectExtension,
            Some(rspan),
            String::from("RECORD VARYING specified without limits, but implied limits are equal"),
        ));
    }
    let dep_id = depending_on
        .and_then(|p| resolve_and_validate_record_depending(p, end_token_span(rspan), fenv, sink));
    validate_record_size_against_01_records(ast_fd, min_bytes, max_bytes, records, fenv, sink);
    let lo = min_bytes.unwrap_or(eff_min_01).max(1);
    let hi = max_bytes.unwrap_or(eff_max_01).max(lo).max(eff_max_01);
    (HirRecordFormat::Varying, lo, hi, dep_id)
}

/// Resolves and validates `RECORD IS VARYING ... DEPENDING ON item` (`0016`).
///
/// # Arguments
///
/// * `path` - Qualified identifier path of the `DEPENDING ON` item.
/// * `span` - Span of the `DEPENDING ON` token.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn resolve_and_validate_record_depending(
    path: &[SymbolId],
    span: SourceSpan,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> Option<DataItemId> {
    let (&base, quals) = path.split_first()?;
    let resolved =
        fenv.symtab
            .resolve_symbol(fenv.scope, base, quals, span, fenv.interner, sink)?;
    let ResolvedSymbol::DataItem(did) = resolved else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("RECORD DEPENDING must reference a data-item"),
        ));
        return None;
    };
    if let Some(dit) = fenv.layout.items.get(did.as_u32() as usize) {
        let dlbl = dit
            .name
            .and_then(|s| fenv.interner.resolve_original(s).ok())
            .unwrap_or("item");
        if matches!(dit.section, HirStorageSection::FileSection(_)) {
            let msg = format!(
                "RECORD DEPENDING item '{dlbl}' should be defined in WORKING-STORAGE, LOCAL-STORAGE or LINKAGE SECTION"
            );
            if fenv.dialect.explicit_relax_syntax == ExplicitSyntaxRelaxation::ExplicitlyRelaxed {
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Unfinished,
                    Some(span),
                    msg,
                ));
            } else {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(span),
                    msg,
                ));
            }
        } else if dit.ty.category() != DataCategory::Numeric || !is_integer_numeric_type(&dit.ty) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!("RECORD DEPENDING item '{dlbl}' must be an unsigned integer"),
            ));
        }
    }
    Some(did)
}

/// Validates explicit `RECORD` minimum/maximum character limits against each `01` record entry (`0015`).
///
/// # Arguments
///
/// * `ast_fd` - Optional `FD`/`SD` AST entry.
/// * `min_req` - Optional explicit minimum record length.
/// * `max_req` - Optional explicit maximum record length.
/// * `records` - `01` record [`DataItemId`]s.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn validate_record_size_against_01_records(
    ast_fd: Option<&FdSdEntry>,
    min_req: Option<u32>,
    max_req: Option<u32>,
    records: &[DataItemId],
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    let Some(fd) = ast_fd else {
        return;
    };
    let file_lbl = fenv
        .interner
        .resolve_original(fd.file_name)
        .unwrap_or("file");
    let strict_std = matches!(
        fenv.dialect.base_dialect,
        Dialect::Cobol85 | Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023
    ) && fenv.dialect.explicit_relax_syntax
        != ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    for &rid in records {
        let Some(it) = fenv.layout.items.get(rid.as_u32() as usize) else {
            continue;
        };
        let rec_lbl = it
            .name
            .and_then(|s| fenv.interner.resolve_original(s).ok())
            .unwrap_or("FILLER");
        let rec_min = compute_record_odo_min_bytes(it, &fenv.layout.items)
            .map_or(it.total_byte_size, |(m, _)| m);
        if let Some(lo) = min_req
            && rec_min < lo
        {
            let msg = format!(
                "size of record '{rec_lbl}' ({rec_min}) smaller than minimum of file '{file_lbl}' ({lo})"
            );
            emit_record_bound_mismatch(strict_std, it.span, msg, sink);
        }
        if let Some(hi) = max_req
            && it.total_byte_size > hi
        {
            let msg = format!(
                "size of record '{rec_lbl}' ({}) larger than maximum of file '{file_lbl}' ({hi})",
                it.total_byte_size
            );
            emit_record_bound_mismatch(strict_std, it.span, msg, sink);
        }
    }
}

/// Emits either an error (under strict ISO standards) or a warning pair (`msg` + `"file size adjusted"`).
///
/// # Arguments
///
/// * `strict_std` - Whether strict standard enforcement is active.
/// * `span` - `01` record span.
/// * `msg` - Primary size mismatch message.
/// * `sink` - Diagnostic sink.
fn emit_record_bound_mismatch(
    strict_std: bool,
    span: SourceSpan,
    msg: String,
    sink: &mut DiagnosticSink,
) {
    if strict_std {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            msg,
        ));
    } else {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Unfinished,
            Some(span),
            msg,
        ));
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Unfinished,
            Some(span),
            String::from("file size adjusted"),
        ));
    }
}

/// Computes `Some((min_bytes, max_bytes))` when a `01` record contains a subordinate `OCCURS DEPENDING ON`.
///
/// # Arguments
///
/// * `rec_item` - Root `01` [`HirDataItem`].
/// * `items` - Program data-item arena.
fn compute_record_odo_min_bytes(
    rec_item: &HirDataItem,
    items: &[HirDataItem],
) -> Option<(u32, u32)> {
    let mut stack = rec_item.children.clone();
    while let Some(cid) = stack.pop() {
        let Some(child) = items.get(cid.as_u32() as usize) else {
            continue;
        };
        if let Some(dim) = child.dimensions.last()
            && dim.depending_on.is_some()
        {
            let min_tail = dim.min.saturating_mul(dim.element_byte_stride);
            let min_total = record_relative_offset(child, items).saturating_add(min_tail);
            return Some((min_total, rec_item.total_byte_size));
        }
        stack.extend_from_slice(&child.children);
    }
    None
}

/// Computes the 0-based byte offset of `item` relative to its enclosing level-`01` record root.
///
/// # Arguments
///
/// * `item` - Resolved key segment [`HirDataItem`].
/// * `items` - Program data-item arena.
fn record_relative_offset(item: &HirDataItem, items: &[HirDataItem]) -> u32 {
    let mut cur = item;
    while let Some(pid) = cur.parent {
        let Some(parent_it) = items.get(pid.as_u32() as usize) else {
            break;
        };
        cur = parent_it;
    }
    item.byte_offset
        .as_u32()
        .saturating_sub(cur.byte_offset.as_u32())
}

/// Validates the `CODE-SET` clause on an `FD` entry against defined `SPECIAL-NAMES` alphabets.
///
/// # Arguments
///
/// * `ast_fd` - Optional `FD`/`SD` AST entry.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn validate_fd_code_set(
    ast_fd: Option<&FdSdEntry>,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    let Some(fd) = ast_fd else {
        return;
    };
    let Some(cs_sym) = fd.code_set else {
        return;
    };
    if fenv.alphabets.iter().any(|a| a.name == cs_sym) {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Unfinished,
            Some(fd.span),
            String::from(
                "handling of CODE-SET is unfinished; implementation is likely to be changed",
            ),
        ));
        return;
    }
    let lbl = fenv.interner.resolve_original(cs_sym).unwrap_or("alphabet");
    let canon = fenv.interner.resolve_canonical(cs_sym).unwrap_or("");
    if matches!(
        canon,
        "ASCII" | "EBCDIC" | "NATIVE" | "STANDARD-1" | "STANDARD-2"
    ) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            Some(fd.span),
            format!("'{lbl}' cannot be used here"),
        ));
    } else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(fd.span),
            format!("'{lbl}' is not defined"),
        ));
    }
    sink.emit(Diagnostic::error(
        DiagnosticCode::E0008TypeMismatch,
        Some(fd.span),
        format!("'{lbl}' is not an alphabet-name"),
    ));
}

/// Resolves and validates a `RELATIVE KEY` clause target item.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `fc_id` - Target [`FileConnectorId`].
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn resolve_and_validate_relative_key(
    sel: &FileControlEntry,
    fc_id: FileConnectorId,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> Option<DataItemId> {
    let rk_path = sel.relative_key.as_ref()?;
    let sp = end_token_span(sel.span);
    let kid = resolve_path_item(rk_path, sp, fenv, sink)?;
    if let Some(kit) = fenv.layout.items.get(kid.as_u32() as usize) {
        let file_lbl = fenv
            .interner
            .resolve_original(sel.file_name)
            .unwrap_or("file");
        let key_lbl = kit
            .name
            .and_then(|s| fenv.interner.resolve_original(s).ok())
            .unwrap_or("key");
        if kit.section == HirStorageSection::FileSection(fc_id) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sp),
                format!("RELATIVE KEY {key_lbl} cannot be in file record belonging to {file_lbl}"),
            ));
        }
        if !kit.dimensions.is_empty() {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sp),
                format!("file {file_lbl}: RELATIVE KEY {key_lbl} cannot have OCCURS"),
            ));
        }
        if kit.ty.category() != DataCategory::Numeric {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(sp),
                format!("file {file_lbl}: RELATIVE KEY {key_lbl} is not numeric"),
            ));
        } else if !is_integer_numeric_type(&kit.ty) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(sp),
                format!("file {file_lbl}: RELATIVE KEY {key_lbl} must be integer"),
            ));
        }
    }
    Some(kid)
}

/// Checks whether a numeric [`HirType`] represents an exact integer (`scale == 0`).
///
/// # Arguments
///
/// * `ty` - Resolved [`HirType`].
#[must_use]
fn is_integer_numeric_type(ty: &HirType) -> bool {
    match ty {
        HirType::ZonedDecimal { scale, .. }
        | HirType::PackedDecimal { scale, .. }
        | HirType::BinaryInt { scale, .. } => *scale == ScaleFactor::ZERO,
        _ => false,
    }
}

/// Resolves primary `RECORD KEY` items and byte segments within the `FD` record area.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `fc_id` - Target [`FileConnectorId`].
/// * `records` - `01` record [`DataItemId`]s owned by this `FD`.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn resolve_primary_key(
    sel: &FileControlEntry,
    fc_id: FileConnectorId,
    records: &[DataItemId],
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> (Option<SymbolId>, Vec<DataItemId>, Vec<HirKeySegment>) {
    let mut items = Vec::new();
    let mut segs = Vec::new();
    let Some(rk) = &sel.record_key else {
        return (None, items, segs);
    };
    let file_lbl = fenv
        .interner
        .resolve_original(sel.file_name)
        .unwrap_or("file");
    for seg_path in &rk.segments {
        if let Some(kid) = resolve_path_item(seg_path, rk.span, fenv, sink) {
            items.push(kid);
            if let Some(kit) = fenv.layout.items.get(kid.as_u32() as usize) {
                if kit.section != HirStorageSection::FileSection(fc_id) && !records.contains(&kid) {
                    let key_lbl = kit
                        .name
                        .and_then(|s| fenv.interner.resolve_original(s).ok())
                        .unwrap_or("key");
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(rk.span),
                        format!("invalid KEY item '{key_lbl}', not in file '{file_lbl}'"),
                    ));
                }
                segs.push(HirKeySegment {
                    offset: record_relative_offset(kit, &fenv.layout.items),
                    length: kit.total_byte_size.max(1),
                });
            }
        }
    }
    (rk.split_name, items, segs)
}

/// Resolves `ALTERNATE RECORD KEY` clauses into [`HirAltKeySpec`]s.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `fc_id` - Target [`FileConnectorId`].
/// * `records` - `01` record [`DataItemId`]s owned by this `FD`.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn resolve_alternate_keys(
    sel: &FileControlEntry,
    fc_id: FileConnectorId,
    records: &[DataItemId],
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> Vec<HirAltKeySpec> {
    let mut out = Vec::with_capacity(sel.alternate_keys.len());
    let file_lbl = fenv
        .interner
        .resolve_original(sel.file_name)
        .unwrap_or("file");
    for ak in &sel.alternate_keys {
        let mut key_items = Vec::new();
        let mut segments = Vec::new();
        for seg_path in &ak.segments {
            if let Some(kid) = resolve_path_item(seg_path, ak.span, fenv, sink) {
                key_items.push(kid);
                if let Some(kit) = fenv.layout.items.get(kid.as_u32() as usize) {
                    if kit.section != HirStorageSection::FileSection(fc_id)
                        && !records.contains(&kid)
                    {
                        let key_lbl = kit
                            .name
                            .and_then(|s| fenv.interner.resolve_original(s).ok())
                            .unwrap_or("key");
                        sink.emit(Diagnostic::error(
                            DiagnosticCode::E0007InvalidLayout,
                            Some(ak.span),
                            format!("invalid KEY item '{key_lbl}', not in file '{file_lbl}'"),
                        ));
                    }
                    segments.push(HirKeySegment {
                        offset: record_relative_offset(kit, &fenv.layout.items),
                        length: kit.total_byte_size.max(1),
                    });
                }
            }
        }
        let total_len: u32 = segments.iter().map(|s| s.length).sum();
        let suppression = ak
            .suppression
            .map(|sup| resolve_suppression(sup, total_len.max(1), fenv.interner));
        out.push(HirAltKeySpec {
            split_name: ak.split_name,
            key_items,
            segments,
            duplicates: match ak.duplicates {
                DuplicatePolicy::Unique => HirDuplicateKeyPolicy::Unique,
                DuplicatePolicy::WithDuplicates => HirDuplicateKeyPolicy::WithDuplicates,
            },
            suppression,
        });
    }
    out
}

/// Validates `INDEXED` key minimum record bounds and `COLLATING SEQUENCE` warnings.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `organization` - Resolved [`HirFileOrganization`].
/// * `min_record_bytes` - Minimum record byte length.
/// * `primary_key_items` - Primary key [`DataItemId`]s.
/// * `primary_key_segments` - Primary key [`HirKeySegment`]s.
/// * `alternate_keys` - Resolved [`HirAltKeySpec`]s.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
#[allow(clippy::too_many_arguments)]
fn validate_indexed_key_bounds_and_collation(
    sel: &FileControlEntry,
    organization: HirFileOrganization,
    min_record_bytes: u32,
    primary_key_items: &[DataItemId],
    primary_key_segments: &[HirKeySegment],
    alternate_keys: &[HirAltKeySpec],
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    if organization != HirFileOrganization::Indexed {
        return;
    }
    if let Some(cs_sym) = sel.collating_sequence {
        let col_span = end_token_span(sel.span);
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Unfinished,
            Some(col_span),
            String::from(
                "handling of FILE COLLATING SEQUENCE is unfinished; implementation is likely to be changed",
            ),
        ));
        let cs_lbl = fenv.interner.resolve_original(cs_sym).unwrap_or("EBCDIC");
        for &kid in primary_key_items
            .iter()
            .chain(alternate_keys.iter().flat_map(|ak| ak.key_items.iter()))
        {
            if let Some(kit) = fenv.layout.items.get(kid.as_u32() as usize)
                && !matches!(
                    kit.ty.category(),
                    DataCategory::Alphanumeric | DataCategory::Alphabetic | DataCategory::Group
                )
            {
                let key_lbl = kit
                    .name
                    .and_then(|s| fenv.interner.resolve_original(s).ok())
                    .unwrap_or("key");
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Unfinished,
                    Some(col_span),
                    format!("KEY '{key_lbl}' ignored in COLLATING SEQUENCE '{cs_lbl}'"),
                ));
            }
        }
    }
    if min_record_bytes == 0 {
        return;
    }
    for (&kid, seg) in primary_key_items.iter().zip(primary_key_segments.iter()) {
        let needed = seg.offset.saturating_add(seg.length);
        if needed > min_record_bytes
            && let Some(kit) = fenv.layout.items.get(kid.as_u32() as usize)
        {
            let key_lbl = kit
                .name
                .and_then(|s| fenv.interner.resolve_original(s).ok())
                .unwrap_or("key");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(kit.span),
                format!(
                    "minimal record length {min_record_bytes} can not hold the key item '{key_lbl}'; needs to be at least {needed}"
                ),
            ));
        }
    }
    for ak in alternate_keys {
        for (&kid, seg) in ak.key_items.iter().zip(ak.segments.iter()) {
            let needed = seg.offset.saturating_add(seg.length);
            if needed > min_record_bytes
                && let Some(kit) = fenv.layout.items.get(kid.as_u32() as usize)
            {
                let key_lbl = kit
                    .name
                    .and_then(|s| fenv.interner.resolve_original(s).ok())
                    .unwrap_or("key");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(kit.span),
                    format!(
                        "minimal record length {min_record_bytes} can not hold the key item '{key_lbl}'; needs to be at least {needed}"
                    ),
                ));
            }
        }
    }
}

/// Resolves `SUPPRESS WHEN [ALL] lit` into [`HirAltKeySuppression`].
///
/// # Arguments
///
/// * `sup` - AST suppression clause.
/// * `key_len` - Total byte length of the alternate key.
/// * `interner` - Symbol interner.
fn resolve_suppression(
    sup: AltKeySuppression,
    key_len: u32,
    interner: &SymbolInterner,
) -> HirAltKeySuppression {
    match sup {
        AltKeySuppression::WhenAll(sym) => {
            let b = resolve_single_figurative_or_char(sym, interner);
            HirAltKeySuppression::WhenAllByte(b)
        }
        AltKeySuppression::WhenLiteral(sym) => {
            let canon = interner.resolve_canonical(sym).unwrap_or("");
            if let Some(fig_b) = figurative_fill_byte(canon) {
                HirAltKeySuppression::WhenAllByte(fig_b)
            } else {
                let raw = interner.resolve_original(sym).unwrap_or("");
                let mut padded = vec![b' '; key_len as usize];
                for (dst, &src) in padded.iter_mut().zip(raw.as_bytes()) {
                    *dst = src;
                }
                HirAltKeySuppression::WhenExactBytes(padded)
            }
        }
    }
}

/// Resolves `LINAGE` AST parameters and attaches the per-FD `LINAGE-COUNTER` register.
///
/// # Arguments
///
/// * `fc_id` - Target [`FileConnectorId`].
/// * `lin` - AST [`LinageSpec`].
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn resolve_linage_clause(
    fc_id: FileConnectorId,
    lin: &LinageSpec,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> Option<HirLinageClause> {
    let counter_item = fenv
        .layout
        .fd_linage_counters
        .iter()
        .find_map(|&(fid, cid)| (fid == fc_id).then_some(cid))?;
    let body = resolve_linage_param(&lin.body_lines, lin.span, fenv, sink)
        .unwrap_or(HirLinageParam::Static(60));
    let footing = lin
        .footing_at
        .as_ref()
        .and_then(|p| resolve_linage_param(p, lin.span, fenv, sink));
    let top = lin
        .lines_at_top
        .as_ref()
        .and_then(|p| resolve_linage_param(p, lin.span, fenv, sink));
    let bottom = lin
        .lines_at_bottom
        .as_ref()
        .and_then(|p| resolve_linage_param(p, lin.span, fenv, sink));
    Some(HirLinageClause {
        body,
        footing,
        top,
        bottom,
        counter_item,
    })
}

/// Resolves a `LINAGE` parameter (`Vec<SymbolId>`) as an integer literal or `DataItemId`.
///
/// # Arguments
///
/// * `syms` - Parsed integer token or qualified data-item path.
/// * `span` - Clause span.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn resolve_linage_param(
    syms: &[SymbolId],
    span: SourceSpan,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> Option<HirLinageParam> {
    let &first = syms.first()?;
    if syms.len() == 1
        && let Ok(raw) = fenv.interner.resolve_original(first)
        && let Ok(n) = raw.parse::<u32>()
    {
        return Some(HirLinageParam::Static(n));
    }
    resolve_path_item(syms, span, fenv, sink).map(HirLinageParam::Dynamic)
}

/// Links `01` records of files sharing a `SAME RECORD AREA` clause onto the canonical group root,
/// rebasing their `byte_offset`s onto `r0.byte_offset` so all member records occupy identical bytes.
///
/// # Arguments
///
/// * `same_areas` - AST `SAME [RECORD] AREA` clauses.
/// * `connectors` - Resolved unit [`HirFileConnector`]s.
/// * `items_mut` - Mutable program data-item arena.
fn apply_same_record_areas(
    same_areas: &[coblang_syntax::ast::SameAreaClause],
    connectors: &mut [HirFileConnector],
    items_mut: &mut [HirDataItem],
) {
    for clause in same_areas {
        if clause.kind != SameAreaKind::RecordArea {
            continue;
        }
        let mut member_ids = Vec::new();
        for &fsym in &clause.files {
            if let Some(fid) = connectors.iter().find(|fc| fc.name == fsym).map(|fc| fc.id) {
                member_ids.push(fid);
            }
        }
        let Some(&canon_id) = member_ids.iter().min() else {
            continue;
        };
        let canon_rec0 = connectors
            .iter()
            .find(|fc| fc.id == canon_id)
            .and_then(|fc| fc.records.first().copied());
        let target_base = canon_rec0
            .and_then(|r0| items_mut.get(r0.as_u32() as usize))
            .map_or(0, |it| it.byte_offset.as_u32());
        for fc in connectors.iter_mut() {
            if member_ids.contains(&fc.id) {
                fc.record_area_group = canon_id;
                if let Some(r0) = canon_rec0 {
                    for &rid in &fc.records {
                        if rid != r0 {
                            rebase_record_subtree(rid, r0, target_base, items_mut);
                        }
                    }
                }
            }
        }
    }
}

/// Sets `rid.redefines = Some(r0)` and shifts `rid` plus all descendant items to start at `target_base`.
///
/// # Arguments
///
/// * `rid` - Aliased `01` record [`DataItemId`].
/// * `r0` - Canonical `01` record [`DataItemId`].
/// * `target_base` - Byte offset of `r0`.
/// * `items_mut` - Mutable program data-item arena.
fn rebase_record_subtree(
    rid: DataItemId,
    r0: DataItemId,
    target_base: u32,
    items_mut: &mut [HirDataItem],
) {
    let old_base = match items_mut.get_mut(rid.as_u32() as usize) {
        Some(rit) => {
            let ob = rit.byte_offset.as_u32();
            rit.redefines = Some(r0);
            ob
        }
        None => return,
    };
    let mut stack = vec![rid];
    while let Some(cid) = stack.pop() {
        let Some(it) = items_mut.get_mut(cid.as_u32() as usize) else {
            continue;
        };
        let rel = it.byte_offset.as_u32().saturating_sub(old_base);
        it.byte_offset = ByteOffset::new(target_base.saturating_add(rel));
        stack.extend_from_slice(&it.children);
    }
}

/// Resolves a `Vec<SymbolId>` qualified path to a [`DataItemId`].
///
/// # Arguments
///
/// * `path` - Leaf + ancestor qualifier symbols.
/// * `span` - Diagnostic span.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn resolve_path_item(
    path: &[SymbolId],
    span: SourceSpan,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> Option<DataItemId> {
    let (&base, quals) = path.split_first()?;
    match fenv
        .symtab
        .resolve_symbol(fenv.scope, base, quals, span, fenv.interner, sink)?
    {
        ResolvedSymbol::DataItem(id) => Some(id),
        _ => None,
    }
}

/// Resolves an optional `COLLATING SEQUENCE` symbol to its index in `alphabets` (falling back to `prog_collating_seq` only for `SD` connectors).
/// Resolves a file or `SD` `COLLATING SEQUENCE` symbol to a `HirProgram::alphabets` index
/// (using `usize::MAX - 1` as a sentinel for built-in `EBCDIC`).
///
/// # Arguments
///
/// * `col_sym` - Optional explicit alphabet symbol.
/// * `kind` - Connector kind (`Fd` vs `Sd`).
/// * `organization` - Resolved [`HirFileOrganization`].
/// * `fenv` - Shared file resolution context.
fn resolve_collation_index(
    col_sym: Option<SymbolId>,
    kind: HirConnectorKind,
    organization: HirFileOrganization,
    fenv: &FileResolveEnv<'_>,
) -> Option<usize> {
    if let Some(sym) = col_sym {
        if let Some(idx) = fenv.alphabets.iter().position(|a| a.name == sym) {
            return Some(idx);
        }
        return if fenv.interner.resolve_canonical(sym).unwrap_or("") == "EBCDIC" {
            Some(usize::MAX - 1)
        } else {
            None
        };
    }
    if kind == HirConnectorKind::Sd || organization == HirFileOrganization::Indexed {
        fenv.prog_collating_seq
    } else {
        None
    }
}

/// Resolves `PADDING CHARACTER IS ...` to a single fill byte (`b' '` by default).
///
/// # Arguments
///
/// * `pad_sym` - Optional padding literal/figurative symbol.
/// * `interner` - Symbol interner.
fn resolve_padding_byte(pad_sym: Option<SymbolId>, interner: &SymbolInterner) -> u8 {
    pad_sym.map_or(b' ', |sym| resolve_single_figurative_or_char(sym, interner))
}

/// Resolves a figurative constant or 1-char literal symbol to its single ASCII byte.
///
/// # Arguments
///
/// * `sym` - Literal or figurative symbol.
/// * `interner` - Symbol interner.
fn resolve_single_figurative_or_char(sym: SymbolId, interner: &SymbolInterner) -> u8 {
    let canon = interner.resolve_canonical(sym).unwrap_or("");
    if let Some(b) = figurative_fill_byte(canon) {
        return b;
    }
    interner
        .resolve_original(sym)
        .ok()
        .and_then(|s| s.bytes().next())
        .unwrap_or(b' ')
}

/// Maps COBOL figurative constant canonical names to their single-byte ASCII value.
///
/// # Arguments
///
/// * `canon` - Uppercase canonical symbol string.
fn figurative_fill_byte(canon: &str) -> Option<u8> {
    match canon {
        "SPACE" | "SPACES" => Some(b' '),
        "ZERO" | "ZEROS" | "ZEROES" => Some(b'0'),
        "LOW-VALUE" | "LOW-VALUES" => Some(0x00),
        "HIGH-VALUE" | "HIGH-VALUES" => Some(0xFF),
        "QUOTE" | "QUOTES" => Some(b'"'),
        _ => None,
    }
}

/// Maps AST [`FileOrganization`] to [`HirFileOrganization`].
///
/// # Arguments
///
/// * `org` - AST organization.
const fn map_organization(org: FileOrganization) -> HirFileOrganization {
    match org {
        FileOrganization::Sequential => HirFileOrganization::Sequential,
        FileOrganization::LineSequential => HirFileOrganization::LineSequential,
        FileOrganization::Relative => HirFileOrganization::Relative,
        FileOrganization::Indexed => HirFileOrganization::Indexed,
    }
}

/// Maps AST [`AccessMode`] to [`HirFileAccessMode`].
///
/// # Arguments
///
/// * `acc` - AST access mode.
const fn map_access_mode(acc: AccessMode) -> HirFileAccessMode {
    match acc {
        AccessMode::Sequential => HirFileAccessMode::Sequential,
        AccessMode::Random => HirFileAccessMode::Random,
        AccessMode::Dynamic => HirFileAccessMode::Dynamic,
    }
}

/// Builds active [`HirDeclarativeRule`]s for a unit (local rules followed by inherited `GLOBAL` rules).
///
/// # Arguments
///
/// * `declaratives` - AST `DECLARATIVES` sections of the unit.
/// * `first_decl_pid` - Starting `ProcedureId` of the first declarative section.
/// * `inherited_rules` - `USE GLOBAL` rules inherited from enclosing programs.
/// * `files` - Resolved unit [`HirFileConnector`]s.
/// * `env_args` - `(unit_id, scope, symtab, interner, sink)`.
pub fn build_unit_declarative_rules(
    declaratives: &[DeclarativeSection],
    first_decl_pid: u32,
    inherited_rules: &[HirDeclarativeRule],
    files: &[HirFileConnector],
    env_args: (
        ProgramUnitId,
        ScopeId,
        &SymbolTable,
        &SymbolInterner,
        &mut DiagnosticSink,
    ),
) -> Vec<HirDeclarativeRule> {
    let (unit_id, scope, symtab, interner, sink) = env_args;
    let mut rules = Vec::new();
    let mut pid = first_decl_pid;

    for decl in declaratives {
        let para_cnt = u32::try_from(decl.paragraphs.len()).unwrap_or(0);
        let target = HirDeclRef {
            owner_unit: unit_id,
            proc_start: ProcedureId::new(pid),
            proc_end: ProcedureId::new(pid.saturating_add(para_cnt)),
        };
        pid = pid.saturating_add(1).saturating_add(para_cnt);

        let UseClause::AfterException { global, targets } = &decl.use_clause else {
            continue;
        };
        let visibility = match global {
            GlobalVisibility::Local => HirGlobalFlag::Local,
            GlobalVisibility::Global => HirGlobalFlag::Global,
        };
        if targets.len() == 1
            && let Some(&tsym) = targets.first()
            && let Some(mode) = parse_open_mode_word(interner.resolve_canonical(tsym).unwrap_or(""))
        {
            rules.push(HirDeclarativeRule {
                target,
                visibility,
                trigger: HirDeclarativeTrigger::OpenMode(mode),
            });
            continue;
        }

        let mut fkeys = Vec::new();
        for &tsym in targets {
            let canon = interner.resolve_canonical(tsym).unwrap_or("");
            if parse_open_mode_word(canon).is_some() || canon.starts_with("EC-") {
                continue;
            }
            if let Some(ResolvedSymbol::File(fid)) =
                symtab.resolve_symbol(scope, tsym, &[], decl.span, interner, sink)
                && let Some(fc) = files.get(fid.as_u32() as usize)
            {
                fkeys.push(connector_to_decl_key(fc));
            }
        }
        if !fkeys.is_empty() {
            rules.push(HirDeclarativeRule {
                target,
                visibility,
                trigger: HirDeclarativeTrigger::Files(fkeys),
            });
        }
    }

    for inh in inherited_rules {
        if inh.visibility == HirGlobalFlag::Global {
            rules.push(inh.clone());
        }
    }
    rules
}

/// Maps `"INPUT"`, `"OUTPUT"`, `"I-O"`, `"EXTEND"` to [`HirOpenMode`].
///
/// # Arguments
///
/// * `word` - Uppercase canonical word.
fn parse_open_mode_word(word: &str) -> Option<HirOpenMode> {
    match word {
        "INPUT" => Some(HirOpenMode::Input),
        "OUTPUT" => Some(HirOpenMode::Output),
        "I-O" => Some(HirOpenMode::Io),
        "EXTEND" => Some(HirOpenMode::Extend),
        _ => None,
    }
}

/// Converts a [`HirFileConnector`]'s sharing identity into [`HirDeclarativeFileKey`].
///
/// # Arguments
///
/// * `fc` - Target file connector.
fn connector_to_decl_key(fc: &HirFileConnector) -> HirDeclarativeFileKey {
    match &fc.sharing {
        HirConnectorSharing::UnitOwned {
            owner_unit,
            owner_fc,
        } => HirDeclarativeFileKey::UnitOwned(*owner_unit, *owner_fc),
        HirConnectorSharing::External { external_name } => {
            HirDeclarativeFileKey::External(external_name.clone())
        }
    }
}

/// Looks up a [`HirFileConnector`] by its [`FileConnectorId`].
///
/// # Arguments
///
/// * `files` - Unit file connector slice.
/// * `fc_id` - Target [`FileConnectorId`].
#[must_use]
fn find_connector(files: &[HirFileConnector], fc_id: FileConnectorId) -> Option<&HirFileConnector> {
    files.iter().find(|fc| fc.id == fc_id)
}

/// Looks up a mutable [`HirFileConnector`] by its [`FileConnectorId`].
///
/// # Arguments
///
/// * `files` - Mutable unit file connector slice.
/// * `fc_id` - Target [`FileConnectorId`].
fn find_connector_mut(
    files: &mut [HirFileConnector],
    fc_id: FileConnectorId,
) -> Option<&mut HirFileConnector> {
    files.iter_mut().find(|fc| fc.id == fc_id)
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
    let mut set = HirFileDeclSet::default();
    let Some(fc) = find_connector(ctx.files, fc_id) else {
        return set;
    };
    let fkey = connector_to_decl_key(fc);
    for rule in ctx.declaratives {
        match &rule.trigger {
            HirDeclarativeTrigger::Files(keys) => {
                if set.on_file.is_none() && keys.contains(&fkey) {
                    set.on_file = Some(rule.target);
                }
            }
            HirDeclarativeTrigger::OpenMode(HirOpenMode::Input) => {
                if set.on_input.is_none() {
                    set.on_input = Some(rule.target);
                }
            }
            HirDeclarativeTrigger::OpenMode(HirOpenMode::Output) => {
                if set.on_output.is_none() {
                    set.on_output = Some(rule.target);
                }
            }
            HirDeclarativeTrigger::OpenMode(HirOpenMode::Io) => {
                if set.on_io.is_none() {
                    set.on_io = Some(rule.target);
                }
            }
            HirDeclarativeTrigger::OpenMode(HirOpenMode::Extend) => {
                if set.on_extend.is_none() {
                    set.on_extend = Some(rule.target);
                }
            }
        }
    }
    set
}

/// Collects all `DataItemId`s referenced by a `GLOBAL` [`HirFileConnector`] so nested programs inherit their storage.
///
/// # Arguments
///
/// * `fc` - Parent `GLOBAL` [`HirFileConnector`].
#[must_use]
pub fn collect_connector_referenced_items(fc: &HirFileConnector) -> Vec<DataItemId> {
    let mut ids = fc.records.clone();
    if let HirAssignSpec::DynamicItem(id) = fc.assign {
        ids.push(id);
    }
    if let Some(id) = fc.depending_on_item {
        ids.push(id);
    }
    if let Some(id) = fc.status_item {
        ids.push(id);
    }
    if let Some(id) = fc.secondary_status_item {
        ids.push(id);
    }
    if let Some(id) = fc.relative_key_item {
        ids.push(id);
    }
    ids.extend_from_slice(&fc.primary_key_items);
    for ak in &fc.alternate_keys {
        ids.extend_from_slice(&ak.key_items);
    }
    if let Some(lin) = &fc.linage {
        ids.push(lin.counter_item);
        for param in [Some(lin.body), lin.footing, lin.top, lin.bottom]
            .into_iter()
            .flatten()
        {
            if let HirLinageParam::Dynamic(id) = param {
                ids.push(id);
            }
        }
    }
    ids
}

/// Remaps all `DataItemId`s inside a parent `GLOBAL` [`HirFileConnector`] for a nested child program.
///
/// # Arguments
///
/// * `fc` - Parent `GLOBAL` [`HirFileConnector`].
/// * `new_id` - Child [`FileConnectorId`].
/// * `id_map` - Parent-to-child [`DataItemId`] mapping.
#[must_use]
pub fn remap_inherited_file_connector(
    fc: &HirFileConnector,
    new_id: FileConnectorId,
    id_map: &BTreeMap<DataItemId, DataItemId>,
) -> HirFileConnector {
    let map_opt = |opt: Option<DataItemId>| opt.and_then(|d| id_map.get(&d).copied());
    let map_lin = |p: HirLinageParam| match p {
        HirLinageParam::Static(n) => HirLinageParam::Static(n),
        HirLinageParam::Dynamic(d) => id_map
            .get(&d)
            .copied()
            .map_or(HirLinageParam::Static(1), HirLinageParam::Dynamic),
    };
    HirFileConnector {
        id: new_id,
        name: fc.name,
        kind: fc.kind,
        sharing: fc.sharing.clone(),
        record_area_group: new_id,
        organization: fc.organization,
        access_mode: fc.access_mode,
        optionality: fc.optionality,
        assign: match &fc.assign {
            HirAssignSpec::DynamicItem(d) => id_map.get(d).copied().map_or(
                HirAssignSpec::Literal(String::new()),
                HirAssignSpec::DynamicItem,
            ),
            other => other.clone(),
        },
        record_format: fc.record_format,
        min_record_bytes: fc.min_record_bytes,
        max_record_bytes: fc.max_record_bytes,
        depending_on_item: map_opt(fc.depending_on_item),
        records: fc
            .records
            .iter()
            .filter_map(|r| id_map.get(r).copied())
            .collect(),
        status_item: map_opt(fc.status_item),
        secondary_status_item: map_opt(fc.secondary_status_item),
        relative_key_item: map_opt(fc.relative_key_item),
        primary_split_name: fc.primary_split_name,
        primary_key_items: fc
            .primary_key_items
            .iter()
            .filter_map(|k| id_map.get(k).copied())
            .collect(),
        primary_key_segments: fc.primary_key_segments.clone(),
        alternate_keys: fc
            .alternate_keys
            .iter()
            .map(|ak| HirAltKeySpec {
                split_name: ak.split_name,
                key_items: ak
                    .key_items
                    .iter()
                    .filter_map(|k| id_map.get(k).copied())
                    .collect(),
                segments: ak.segments.clone(),
                duplicates: ak.duplicates,
                suppression: ak.suppression.clone(),
            })
            .collect(),
        lock_mode: fc.lock_mode,
        sharing_mode: fc.sharing_mode,
        padding_byte: fc.padding_byte,
        print_mode: fc.print_mode,
        linage: fc.linage.and_then(|l| {
            let cnt = id_map.get(&l.counter_item).copied()?;
            Some(HirLinageClause {
                body: map_lin(l.body),
                footing: l.footing.map(map_lin),
                top: l.top.map(map_lin),
                bottom: l.bottom.map(map_lin),
                counter_item: cnt,
            })
        }),
        collating_alphabet: fc.collating_alphabet,
        span: fc.span,
    }
}

/// Lowers `OPEN` into [`HirStmt::FileOpen`].
///
/// # Arguments
///
/// * `entries` - `(OpenMode, file_sym)` pairs.
/// * `options` - Per-entry [`OpenOptionSpec`]s.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_open_stmt(
    entries: &[(OpenMode, SymbolId)],
    options: &[OpenOptionSpec],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let mut hir_entries = Vec::with_capacity(entries.len());
    for (idx, &(mode, fsym)) in entries.iter().enumerate() {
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
    let Some(fc_id) = resolve_file_sym(parts.file, parts.span, ctx) else {
        let _ = lower_event_handlers(parts.handlers, ctx);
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

    out.push(HirStmt::FileRead(Box::new(HirFileReadStmt {
        file: fc_id,
        mode,
        lock_policy: match parts.lock_mode {
            ReadLockSpec::Default => HirReadLockPolicy::Default,
            ReadLockSpec::WithLock => HirReadLockPolicy::WithLock,
            ReadLockSpec::WithKeptLock => HirReadLockPolicy::WithKeptLock,
            ReadLockSpec::WithNoLock => HirReadLockPolicy::WithNoLock,
            ReadLockSpec::IgnoreLock => HirReadLockPolicy::IgnoreLock,
        },
        into_moves,
        inline_presence,
        on_condition,
        not_on_condition,
        decls,
        span: parts.span,
    })));
}

/// Resolves `KEY IS ...` (or default primary/relative key `0`) for a random `READ`.
///
/// # Arguments
///
/// * `fc_id` - Target [`FileConnectorId`].
/// * `key_ref` - Optional `KEY IS` data reference.
/// * `ctx` - Unit lowering context.
fn resolve_random_read_key(
    fc_id: FileConnectorId,
    key_ref: Option<&DataRef>,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirReadMode {
    let Some(kref) = key_ref else {
        return HirReadMode::Random {
            key_index: 0,
            key_place: None,
        };
    };
    if let Some(split_slot) = match_split_key_alias(fc_id, kref, ctx) {
        return HirReadMode::Random {
            key_index: split_slot,
            key_place: None,
        };
    }
    let kplace = resolve_place(kref, ctx);
    let key_index = kplace
        .as_ref()
        .map_or(0, |pl| match_indexed_key_slot(fc_id, pl, ctx));
    HirReadMode::Random {
        key_index,
        key_place: kplace,
    }
}

/// Checks if `kref` names a synthetic split-key alias (`0` for primary, `1..` for alternate).
///
/// # Arguments
///
/// * `fc_id` - Target [`FileConnectorId`].
/// * `kref` - Candidate `KEY IS` data reference.
/// * `ctx` - Unit lowering context.
fn match_split_key_alias(
    fc_id: FileConnectorId,
    kref: &DataRef,
    ctx: &UnitLowerCtx<'_>,
) -> Option<u16> {
    if !kref.subscripts.is_empty() || kref.refmod.is_some() {
        return None;
    }
    let fc = find_connector(ctx.files, fc_id)?;
    if fc.primary_split_name == Some(kref.name.base) {
        return Some(0);
    }
    for (idx, ak) in fc.alternate_keys.iter().enumerate() {
        if ak.split_name == Some(kref.name.base) {
            return u16::try_from(idx.saturating_add(1)).ok();
        }
    }
    None
}

/// Matches a key [`HirPlace`] to primary key (`0`) or 1-based alternate key (`1..=k`) by item ID or byte offset.
///
/// # Arguments
///
/// * `fc_id` - Target [`FileConnectorId`].
/// * `kplace` - Resolved key [`HirPlace`].
/// * `ctx` - Unit lowering context.
fn match_indexed_key_slot(
    fc_id: FileConnectorId,
    kplace: &HirPlace,
    ctx: &UnitLowerCtx<'_>,
) -> u16 {
    let Some(fc) = find_connector(ctx.files, fc_id) else {
        return 0;
    };
    if fc.primary_key_items.contains(&kplace.item) {
        return 0;
    }
    for (idx, ak) in fc.alternate_keys.iter().enumerate() {
        if ak.key_items.contains(&kplace.item) {
            return u16::try_from(idx.saturating_add(1)).unwrap_or(0);
        }
    }
    if let Some(kit) = ctx.layout.items.get(kplace.item.as_u32() as usize)
        && kit.section == HirStorageSection::FileSection(fc_id)
    {
        let off = record_relative_offset(kit, &ctx.layout.items);
        if fc
            .primary_key_segments
            .first()
            .is_some_and(|s| s.offset == off)
        {
            return 0;
        }
        for (idx, ak) in fc.alternate_keys.iter().enumerate() {
            if ak.segments.first().is_some_and(|s| s.offset == off) {
                return u16::try_from(idx.saturating_add(1)).unwrap_or(0);
            }
        }
    }
    0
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
            let _ = lower_expr_with_cat(fexpr, ctx);
        }
        let _ = lower_event_handlers(parts.handlers, ctx);
        return;
    };

    if parts.target_mode == WriteTargetMode::FileName {
        validate_file_mode_from_clause("WRITE", parts.from, parts.span, ctx);
    }
    let pre_from_moves =
        build_from_moves(parts.from, rec_dref_opt, fc_id, &rec_place, parts.span, ctx);

    let advancing = if let Some((side, adv_expr)) = parts.advancing {
        if let Some(fc) = find_connector_mut(ctx.files, fc_id) {
            fc.print_mode = HirPrintAdvancingMode::LineAdvancing;
        }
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

/// Resolves `{BEFORE|AFTER} ADVANCING ...` into [`HirWriteAdvancing`], including `PAGE` and `SPECIAL-NAMES` mnemonics.
///
/// # Arguments
///
/// * `side` - `Before` vs `After`.
/// * `adv_expr` - Parsed advancing expression.
/// * `ctx` - Unit lowering context.
fn lower_write_advancing(
    side: BoundSide,
    adv_expr: &Expr,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirWriteAdvancing {
    let hir_side = match side {
        BoundSide::Before => HirAdvancingSide::Before,
        BoundSide::After => HirAdvancingSide::After,
    };
    if let Expr::Data(dref) = adv_expr
        && dref.name.qualifiers.is_empty()
        && dref.subscripts.is_empty()
        && dref.refmod.is_none()
    {
        let word = ctx.interner.resolve_canonical(dref.name.base).unwrap_or("");
        if word == "PAGE" {
            return HirWriteAdvancing::Page { side: hir_side };
        }
        if let Some(dev) = ctx.device_map.iter().find(|d| d.mnemonic == dref.name.base) {
            let sys = ctx
                .interner
                .resolve_canonical(dev.system_device)
                .unwrap_or("");
            if sys == "CSP" {
                return HirWriteAdvancing::Lines {
                    side: hir_side,
                    count: const_int_expr("0", adv_expr.span(), ctx),
                };
            }
            return HirWriteAdvancing::Page { side: hir_side };
        }
    }
    let (cnt_hir, _) = lower_expr_with_cat(adv_expr, ctx);
    HirWriteAdvancing::Lines {
        side: hir_side,
        count: cnt_hir,
    }
}

/// Lowers `REWRITE` into [`HirStmt::FileRewrite`].
///
/// # Arguments
///
/// * `record` - Record or file reference.
/// * `target_mode` - Record-name vs `REWRITE FILE file-name` mode.
/// * `from` - Optional `FROM` source expression.
/// * `handlers` - `INVALID KEY` handlers.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_rewrite_stmt(
    record: &DataRef,
    target_mode: WriteTargetMode,
    from: Option<&Expr>,
    handlers: &EventHandlers,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some((fc_id, rec_place, rec_dref_opt)) =
        resolve_write_target(record, target_mode, Some("REWRITE"), span, ctx)
    else {
        if let Some(fexpr) = from {
            let _ = lower_expr_with_cat(fexpr, ctx);
        }
        let _ = lower_event_handlers(handlers, ctx);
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
        validate_file_mode_from_clause("REWRITE", from, span, ctx);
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
            let Some(&fsym) = files.first() else {
                return;
            };
            let Some(fc_id) = resolve_file_sym(fsym, span, ctx) else {
                return;
            };
            if let Some(fc) = find_connector(ctx.files, fc_id)
                && !ctx.report_catalog.report_file_syms.contains(&fc.name)
            {
                match fc.organization {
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
            let _ = lower_expr_with_cat(kl, ctx);
        }
        let _ = lower_event_handlers(parts.handlers, ctx);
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
                let (key_index, kplace) =
                    if let Some(split_slot) = match_split_key_alias(fc_id, kref, ctx) {
                        (split_slot, None)
                    } else {
                        let kp = resolve_place(kref, ctx);
                        let ki = kp
                            .as_ref()
                            .map_or(0, |pl| match_indexed_key_slot(fc_id, pl, ctx));
                        (ki, kp)
                    };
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
            let _ = lower_expr_with_cat(fexpr, ctx);
        }
        return;
    };
    let Some(fc) = find_connector(ctx.files, sd_id) else {
        return;
    };
    if fc.kind != HirConnectorKind::Sd {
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
        let _ = lower_stmt_slice_to_vec(&handlers.on_event, ctx);
        let _ = lower_stmt_slice_to_vec(&handlers.not_on_event, ctx);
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

/// Resolves an `SD` file symbol to its [`FileConnectorId`], rejecting `FD` connectors.
///
/// # Arguments
///
/// * `fsym` - `SD` file connector symbol.
/// * `span` - Diagnostic span.
/// * `ctx` - Unit lowering context.
fn resolve_sd_file_sym(
    fsym: SymbolId,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<FileConnectorId> {
    resolve_sd_file_sym_with_spans(fsym, span, span, ctx)
}

/// Resolves an `SD` file symbol using `lookup_span` for symbol lookup and `kind_span` for connector-kind errors.
///
/// # Arguments
///
/// * `fsym` - `SD` file connector symbol.
/// * `lookup_span` - Span used when reporting undefined symbol diagnostics.
/// * `kind_span` - Span used when reporting non-file / non-`SD` diagnostics.
/// * `ctx` - Unit lowering context.
fn resolve_sd_file_sym_with_spans(
    fsym: SymbolId,
    lookup_span: SourceSpan,
    kind_span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<FileConnectorId> {
    let lbl = ctx.interner.resolve_original(fsym).unwrap_or("file");
    let Some(ResolvedSymbol::File(fid)) =
        ctx.symtab
            .resolve_symbol(ctx.scope, fsym, &[], lookup_span, ctx.interner, ctx.sink)
    else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(kind_span),
            format!("'{lbl}' is not a file name"),
        ));
        return None;
    };
    let Some(fc) = find_connector(ctx.files, fid) else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(kind_span),
            format!("'{lbl}' is not a file name"),
        ));
        return None;
    };
    if fc.kind != HirConnectorKind::Sd {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(kind_span),
            String::from("must be an SD filename"),
        ));
        return None;
    }
    Some(fid)
}

/// Resolves a file symbol to its [`FileConnectorId`].
///
/// # Arguments
///
/// * `fsym` - File connector symbol.
/// * `span` - Diagnostic span.
/// * `ctx` - Unit lowering context.
fn resolve_file_sym(
    fsym: SymbolId,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<FileConnectorId> {
    let lbl = ctx.interner.resolve_original(fsym).unwrap_or("file");
    if let Some(ResolvedSymbol::File(fid)) =
        ctx.symtab
            .resolve_symbol(ctx.scope, fsym, &[], span, ctx.interner, ctx.sink)
        && find_connector(ctx.files, fid).is_some()
    {
        Some(fid)
    } else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("'{lbl}' is not a file name"),
        ));
        None
    }
}

/// Validates the `FROM` clause of `WRITE FILE f` / `REWRITE FILE f` (`0023` & `0034`).
///
/// # Arguments
///
/// * `verb` - `"WRITE"` or `"REWRITE"`.
/// * `from` - Optional `FROM` source expression.
/// * `span` - Statement span (covering lookahead end).
/// * `ctx` - Unit lowering context.
fn validate_file_mode_from_clause(
    verb: &str,
    from: Option<&Expr>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some(fexpr) = from else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("{verb} FILE requires a FROM clause"),
        ));
        return;
    };
    if ctx.dialect.explicit_relax_syntax == ExplicitSyntaxRelaxation::ExplicitlyRelaxed
        || ctx.dialect.base_dialect == Dialect::MicroFocus
    {
        return;
    }
    match fexpr {
        Expr::Literal {
            atom: ValueAtom::Figurative(_),
            ..
        } => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(end_token_span(span)),
                String::from("figurative constants not allowed in FROM clause"),
            ));
        }
        Expr::Literal {
            atom: ValueAtom::Integer(_) | ValueAtom::Decimal { .. } | ValueAtom::Float(_),
            span: lit_span,
        } => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(*lit_span),
                String::from(
                    "literal in FROM clause must be alphanumeric, utf-8, national or boolean",
                ),
            ));
        }
        _ => {}
    }
}

/// Resolves a `WRITE` / `REWRITE` / `RELEASE` target (`01` record or `WRITE FILE file-name`) to `(FileConnectorId, HirPlace, Option<&DataRef>)`.
///
/// # Arguments
///
/// * `target` - AST record or file reference.
/// * `mode` - `RecordName` vs `FileName`.
/// * `forbid_report_verb` - Verb label (`Some("WRITE")` or `Some("REWRITE")`) that forbids `REPORT` files, or `None` for `RELEASE`.
/// * `span` - Diagnostic span.
/// * `ctx` - Unit lowering context.
fn resolve_write_target<'a>(
    target: &'a DataRef,
    mode: WriteTargetMode,
    forbid_report_verb: Option<&str>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<(FileConnectorId, HirPlace, Option<&'a DataRef>)> {
    if mode == WriteTargetMode::FileName {
        let fc_id = resolve_file_sym(target.name.base, span, ctx)?;
        let fc = find_connector(ctx.files, fc_id)?;
        if let Some(verb) = forbid_report_verb
            && ctx.report_catalog.report_file_syms.contains(&fc.name)
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!("{verb} not allowed on REPORT files"),
            ));
            return None;
        }
        let &first_rec_id = fc.records.first()?;
        let first_rec_item = ctx.layout.items.get(first_rec_id.as_u32() as usize)?;
        let mut pl = simple_place_for_item(first_rec_item, span);
        if fc.records.len() > 1 {
            pl.effective_ty = HirType::Group {
                static_byte_len: fc.max_record_bytes,
                odo_presence: DynamicOdoPresence::StaticSize,
            };
        }
        return Some((fc_id, pl, None));
    }

    let verb_lbl = forbid_report_verb.unwrap_or("RELEASE");
    match ctx
        .symtab
        .resolve_symbol_silent(ctx.scope, target.name.base, &target.name.qualifiers)
    {
        Some(ResolvedSymbol::Condition88(_)) => {
            let lbl = ctx
                .interner
                .resolve_original(target.name.base)
                .unwrap_or("item");
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!("condition-name not allowed here: '{lbl}'"),
            ));
            return None;
        }
        Some(ResolvedSymbol::File(fid)) => {
            if find_connector(ctx.files, fid).is_some() {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    format!("{verb_lbl} requires a record name as subject"),
                ));
            }
            return None;
        }
        _ => {}
    }

    let pl = resolve_place(target, ctx)?;
    let pl_item = ctx.layout.items.get(pl.item.as_u32() as usize)?;
    let root_id = find_root_item(pl.item, &ctx.layout.items);
    let root_item = ctx.layout.items.get(root_id.as_u32() as usize)?;
    let fc_id = match root_item.section {
        HirStorageSection::FileSection(fid) => {
            find_connector(ctx.files, fid)?;
            fid
        }
        HirStorageSection::InheritedGlobal { .. } => ctx
            .files
            .iter()
            .find_map(|f| f.records.contains(&root_id).then_some(f.id))?,
        _ => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!("{verb_lbl} subject does not refer to a record name"),
            ));
            return None;
        }
    };
    if let Some(verb) = forbid_report_verb
        && find_connector(ctx.files, fc_id)
            .is_some_and(|fc| ctx.report_catalog.report_file_syms.contains(&fc.name))
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("{verb} not allowed on REPORT files"),
        ));
        return None;
    }
    if pl_item.level != LevelNumber::Hierarchy(1) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("{verb_lbl} subject does not refer to a record name"),
        ));
    }
    Some((fc_id, pl, Some(target)))
}

/// Walks `parent` links to find the root `01`/`77` [`DataItemId`].
///
/// # Arguments
///
/// * `id` - Starting [`DataItemId`].
/// * `items` - Program data-item arena.
fn find_root_item(mut id: DataItemId, items: &[HirDataItem]) -> DataItemId {
    while let Some(parent) = items.get(id.as_u32() as usize).and_then(|it| it.parent) {
        id = parent;
    }
    id
}

/// Builds pre-write `MOVE src TO record` statements for `WRITE/REWRITE/RELEASE ... FROM src`.
///
/// # Arguments
///
/// * `from` - Optional `FROM` source expression.
/// * `rec_dref_opt` - Original `01` record `DataRef` (`None` when `WRITE FILE file-name` was used).
/// * `fc_id` - Owning [`FileConnectorId`].
/// * `rec_place` - Resolved destination `01` record place.
/// * `span` - Statement span.
/// * `ctx` - Unit lowering context.
fn build_from_moves(
    from: Option<&Expr>,
    rec_dref_opt: Option<&DataRef>,
    fc_id: FileConnectorId,
    rec_place: &HirPlace,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<HirStmt> {
    let mut moves = Vec::new();
    let Some(from_expr) = from else {
        return moves;
    };
    if let Some(rec_dref) = rec_dref_opt {
        lower_move_stmt(
            CorrespondingMode::Standard,
            from_expr,
            std::slice::from_ref(rec_dref),
            span,
            &mut moves,
            ctx,
        );
        return moves;
    }
    if matches!(from_expr, Expr::Literal { .. })
        && let Some(fc) = find_connector(ctx.files, fc_id)
        && fc.records.len() == 1
        && let Some(&r0) = fc.records.first()
        && let Some(rec_sym) = ctx
            .layout
            .items
            .get(r0.as_u32() as usize)
            .and_then(|it| it.name)
    {
        let synth_dref = DataRef {
            name: QualifiedName {
                base: rec_sym,
                qualifiers: Vec::new(),
                span,
            },
            subscripts: Vec::new(),
            refmod: None,
            modifier: DataRefModifier::Plain,
            span,
        };
        lower_move_stmt(
            CorrespondingMode::Standard,
            from_expr,
            std::slice::from_ref(&synth_dref),
            span,
            &mut moves,
            ctx,
        );
        return moves;
    }
    let (src_hir, _) = lower_expr_with_cat(from_expr, ctx);
    let mut dst_pl = rec_place.clone();
    if let HirExpr::Place(src_pl) = &src_hir {
        let src_sz = src_pl.effective_ty.static_byte_size();
        if src_sz > 0 {
            dst_pl.effective_ty = HirType::Group {
                static_byte_len: src_sz,
                odo_presence: DynamicOdoPresence::StaticSize,
            };
        }
    }
    moves.push(HirStmt::Move {
        src: src_hir,
        dst: dst_pl,
        span,
    });
    moves
}

/// Builds post-read `MOVE fd_record TO dst` statements for `READ/RETURN ... INTO dst`.
///
/// # Arguments
///
/// * `fc_id` - Source [`FileConnectorId`].
/// * `into_opt` - Optional `INTO` destination `DataRef`.
/// * `span` - Statement span.
/// * `ctx` - Unit lowering context.
fn build_into_moves(
    fc_id: FileConnectorId,
    into_opt: Option<&DataRef>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<HirStmt> {
    let mut moves = Vec::new();
    let Some(dst_ref) = into_opt else {
        return moves;
    };
    let Some(dst_place) = resolve_place(dst_ref, ctx) else {
        return moves;
    };
    let Some(fc) = find_connector(ctx.files, fc_id) else {
        return moves;
    };
    let Some(&first_rec_id) = fc.records.first() else {
        return moves;
    };
    let Some(first_rec_item) = ctx.layout.items.get(first_rec_id.as_u32() as usize) else {
        return moves;
    };
    let mut src_place = simple_place_for_item(first_rec_item, span);
    if fc.records.len() > 1 || src_place.effective_ty.category() == DataCategory::Group {
        let odo = match src_place.effective_ty {
            HirType::Group { odo_presence, .. } => odo_presence,
            _ => DynamicOdoPresence::StaticSize,
        };
        src_place.effective_ty = HirType::Group {
            static_byte_len: fc.max_record_bytes,
            odo_presence: odo,
        };
    }
    moves.push(HirStmt::Move {
        src: HirExpr::Place(src_place),
        dst: dst_place,
        span,
    });
    moves
}

/// Resolves `SORT`/`MERGE` `ASCENDING`/`DESCENDING KEY` fields into [`HirSortKeyDesc`]s.
///
/// # Arguments
///
/// * `keys` - AST key clauses.
/// * `ctx` - Unit lowering context.
fn resolve_sort_keys(
    keys: &[(KeyOrder, Vec<DataRef>)],
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<HirSortKeyDesc> {
    let mut out = Vec::new();
    for (order, krefs) in keys {
        let direction = match order {
            KeyOrder::Ascending => HirSortDirection::Ascending,
            KeyOrder::Descending => HirSortDirection::Descending,
        };
        for kref in krefs {
            if let Some(pl) = resolve_place(kref, ctx)
                && let Some(it) = ctx.layout.items.get(pl.item.as_u32() as usize)
            {
                out.push(HirSortKeyDesc {
                    direction,
                    offset: record_relative_offset(it, &ctx.layout.items),
                    length: pl.effective_ty.static_byte_size().max(1),
                    ty: pl.effective_ty,
                });
            }
        }
    }
    out
}

/// Resolves statement-level `[COLLATING] SEQUENCE` (falling back to `PROGRAM COLLATING SEQUENCE`).
///
/// # Arguments
///
/// * `col_sym` - Optional explicit alphabet symbol.
/// * `ctx` - Unit lowering context.
fn resolve_stmt_collation(col_sym: Option<SymbolId>, ctx: &UnitLowerCtx<'_>) -> Option<usize> {
    if let Some(sym) = col_sym {
        ctx.alphabets.iter().position(|a| a.name == sym)
    } else {
        ctx.prog_collating_seq
    }
}

/// Resolves `SORT` `USING` files or `INPUT PROCEDURE` into [`HirSortInput`].
///
/// # Arguments
///
/// * `using_files` - `USING` file symbols.
/// * `input_proc` - Optional `(start, thru)` procedure range.
/// * `span` - Statement span.
/// * `ctx` - Unit lowering context.
fn resolve_sort_input(
    using_files: &[SymbolId],
    input_proc: Option<&(QualifiedName, Option<QualifiedName>)>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirSortInput> {
    if let Some((start_qn, thru_opt)) = input_proc {
        let (start, end) = resolve_perform_proc_bounds(start_qn, thru_opt.as_ref(), ctx)?;
        Some(HirSortInput::Procedure { start, end })
    } else {
        let mut files = Vec::with_capacity(using_files.len());
        for &fsym in using_files {
            if let Some(fid) = resolve_file_sym(fsym, span, ctx) {
                files.push(HirSortTransferFile {
                    file: fid,
                    decls: resolve_decl_set_for_file(fid, ctx),
                });
            }
        }
        Some(HirSortInput::Using(files))
    }
}

/// Resolves `SORT`/`MERGE` `GIVING` files or `OUTPUT PROCEDURE` into [`HirSortOutput`].
///
/// # Arguments
///
/// * `giving_files` - `GIVING` file symbols.
/// * `output_proc` - Optional `(start, thru)` procedure range.
/// * `span` - Statement span.
/// * `ctx` - Unit lowering context.
fn resolve_sort_output(
    giving_files: &[SymbolId],
    output_proc: Option<&(QualifiedName, Option<QualifiedName>)>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirSortOutput> {
    if let Some((start_qn, thru_opt)) = output_proc {
        let (start, end) = resolve_perform_proc_bounds(start_qn, thru_opt.as_ref(), ctx)?;
        Some(HirSortOutput::Procedure { start, end })
    } else {
        let mut files = Vec::with_capacity(giving_files.len());
        for &fsym in giving_files {
            if let Some(fid) = resolve_file_sym(fsym, span, ctx) {
                files.push(HirSortTransferFile {
                    file: fid,
                    decls: resolve_decl_set_for_file(fid, ctx),
                });
            }
        }
        Some(HirSortOutput::Giving(files))
    }
}

/// Looks up the synthesized `SORT-RETURN` special-register [`DataItemId`] in `ctx.scope`.
///
/// # Arguments
///
/// * `ctx` - Unit lowering context.
fn lookup_sort_return_item(ctx: &UnitLowerCtx<'_>) -> Option<DataItemId> {
    let sr_sym = ctx.builtins_get("SORT-RETURN");
    match ctx.symtab.resolve_symbol_silent(ctx.scope, sr_sym, &[])? {
        ResolvedSymbol::DataItem(id) => Some(id),
        _ => None,
    }
}

/// Helper lowering a statement slice into a newly allocated `Vec<HirStmt>`.
///
/// # Arguments
///
/// * `stmts` - AST statements.
/// * `ctx` - Unit lowering context.
fn lower_stmt_slice_to_vec(stmts: &[Stmt], ctx: &mut UnitLowerCtx<'_>) -> Vec<HirStmt> {
    let mut v = Vec::new();
    lower_stmt_slice(stmts, &mut v, ctx);
    v
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use coblang_common::{Dialect, Result, SourceFormat};
    use coblang_diag::{
        DiagnosticSink, DialectConfig, ExplicitSyntaxRelaxation, SourceMap, SymbolInterner,
        WarningPolicy,
    };
    use coblang_pp::{
        DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
    };
    use coblang_syntax::parse_preprocessed_unit;

    use crate::lower_compilation_group;

    /// Compiles free-form COBOL `src` through preprocessing, parsing, and HIR lowering.
    ///
    /// # Arguments
    ///
    /// * `src` - Free-form COBOL source text.
    /// * `dcfg` - Active [`DialectConfig`].
    /// * `wflags` - Extra `-W*` flags to apply.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] on limit failure.
    fn check_cobol(src: &str, dcfg: &DialectConfig, wflags: &[&str]) -> Result<Vec<String>> {
        let mem = InMemoryCopybookResolver::new();
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: dcfg,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &mem,
        };
        let mut sm = SourceMap::new();
        let mut pol = WarningPolicy::new();
        for &fl in wflags {
            pol.apply_cli_flag(fl)?;
        }
        let mut sink = DiagnosticSink::new(pol, 100);
        let mut interner = SymbolInterner::new();
        let pp = preprocess_source_file(
            "prog.cob",
            Path::new("prog.cob"),
            src,
            &pp_cfg,
            &mut sm,
            &mut sink,
        )?;
        let grp = parse_preprocessed_unit(&pp, dcfg, &mut interner, &mut sink)?;
        let _ = lower_compilation_group(&grp, dcfg, &mut interner, &mut sink);
        Ok(sink
            .diagnostics()
            .iter()
            .map(|d| format!("{}: {}", d.severity.as_str(), d.message))
            .collect())
    }

    #[test]
    fn missing_select_duplicate_fd_and_sort_sd_checks() -> Result<()> {
        let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. T1.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-SEQ ASSIGN "seq.dat" LINE SEQUENTIAL.
    SELECT F-SRT ASSIGN "srt.dat".
    SELECT F-MISS ASSIGN "miss.dat".
DATA DIVISION.
FILE SECTION.
FD F-UNSEL.
01 R-UNSEL PIC X(4).
SD S-UNSEL.
01 R-SUNSEL PIC X(4).
FD F-SEQ.
01 R-SEQ PIC X(4).
FD F-SEQ.
01 R-SEQ2 PIC X(4).
SD F-SRT.
01 R-SRT PIC X(4).
PROCEDURE DIVISION.
    WRITE R-UNSEL.
    RELEASE S-UNSEL.
    SORT F-SEQ DESCENDING KEY R-SEQ USING F-SRT GIVING F-SRT.
    RETURN R-SRT AT END CONTINUE.
    RELEASE R-SEQ.
    RETURN F-SEQ AT END CONTINUE.
    RELEASE R-SUNSEL.
    RETURN S-UNSEL AT END CONTINUE.
    STOP RUN.
"#;
        let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        let msgs = check_cobol(src, &dcfg, &[])?;
        assert!(msgs.iter().any(|m| m.contains("'F-UNSEL' is not defined")));
        assert!(
            msgs.iter()
                .any(|m| m.contains("'F-UNSEL' is not a file name"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("duplicate file description for FILE F-SEQ"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("missing file description for FILE F-MISS"))
        );
        assert!(msgs.iter().any(|m| m.contains("must be an SD filename")));
        assert!(
            msgs.iter()
                .any(|m| m.contains("RELEASE not allowed on this record item"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("'S-UNSEL' is not a file name"))
        );
        Ok(())
    }

    #[test]
    fn start_delete_rewrite_open_and_write_file_from_diagnostics() -> Result<()> {
        let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. T2.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-SEQ ASSIGN "a.dat" ORGANIZATION SEQUENTIAL.
    SELECT F-LS ASSIGN "b.dat" ORGANIZATION LINE SEQUENTIAL.
    SELECT F-BAD ASSIGN "c.dat" ORGANIZATION SEQUENTIAL ACCESS RANDOM.
DATA DIVISION.
FILE SECTION.
FD F-SEQ.
01 R-SEQ.
   05 R-SUB PIC X(2).
FD F-LS.
01 R-LS PIC 9(4).
FD F-BAD.
01 R-BAD PIC X(2).
WORKING-STORAGE SECTION.
01 WS-X PIC X(2).
   88 C-OK VALUE "AA".
PROCEDURE DIVISION.
    OPEN INPUT F-SEQ REVERSED.
    OPEN OUTPUT F-SEQ WITH NO REWIND.
    START F-SEQ.
    DELETE F-SEQ.
    DELETE F-LS.
    REWRITE R-LS.
    REWRITE FILE F-LS FROM "1234".
    WRITE C-OK.
    WRITE WS-X.
    WRITE R-SUB.
    WRITE F-SEQ.
    WRITE FILE R-SEQ.
    WRITE FILE F-LS.
    WRITE FILE F-LS FROM ZERO.
    WRITE FILE F-LS FROM 0.
    WRITE FILE F-LS FROM "AB".
    STOP RUN.
"#;
        let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        let msgs = check_cobol(src, &dcfg, &[])?;
        assert!(
            msgs.iter()
                .any(|m| m.contains("ORGANIZATION clause is invalid for file 'F-BAD'"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("OPEN REVERSED is not implemented"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("OPEN WITH NO REWIND is not implemented"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("START not allowed on SEQUENTIAL files"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("DELETE not allowed on SEQUENTIAL files"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("DELETE not allowed on LINE SEQUENTIAL files"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("REWRITE not allowed on LINE SEQUENTIAL files"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("condition-name not allowed here: 'C-OK'"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("WRITE subject does not refer to a record name"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("WRITE requires a record name as subject"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("WRITE FILE requires a FROM clause"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("figurative constants not allowed in FROM clause")),
            "got: {msgs:?}"
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("literal in FROM clause must be alphanumeric"))
        );

        let mut relaxed = DialectConfig::for_dialect(Dialect::Gnu);
        relaxed.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
        let rmsgs = check_cobol(src, &relaxed, &[])?;
        assert!(
            !rmsgs
                .iter()
                .any(|m| m.contains("figurative constants not allowed in FROM clause"))
        );
        Ok(())
    }

    #[test]
    fn record_bounds_code_set_relative_key_and_status_checks() -> Result<()> {
        let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. T3.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    ALPHABET A-ASC IS ASCII.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN "f1" FILE STATUS FS-NUM FS-VSAM.
    SELECT F2 ASSIGN "f2" ORGANIZATION RELATIVE ACCESS RANDOM RELATIVE KEY RK-ALPHA.
    SELECT F3 ASSIGN "f3" ORGANIZATION RELATIVE ACCESS RANDOM RELATIVE KEY RK-OCC.
    SELECT F4 ASSIGN "f4" ORGANIZATION RELATIVE ACCESS RANDOM RELATIVE KEY R4-KEY.
    SELECT F5 ASSIGN "f5" ORGANIZATION RELATIVE ACCESS RANDOM RELATIVE KEY RK-DEC.
    SELECT F6 ASSIGN "f6" ORGANIZATION INDEXED RECORD KEY R6-KEY COLLATING SEQUENCE A-ASC.
    SELECT F7 ASSIGN "f7" ORGANIZATION INDEXED RELATIVE KEY RK-INT.
    SELECT F8 ASSIGN DA-S-EXTF.
DATA DIVISION.
FILE SECTION.
FD F1 RECORD VARYING CODE-SET A-ASC.
01 R1-A PIC X(4).
01 R1-B PIC 9(4).
FD F2 RECORD VARYING 5 TO 5 CODE-SET NO-SUCH.
01 R2 PIC X(5).
FD F3 RECORD CONTAINS 4 TO 4 CODE-SET EBCDIC.
01 R3 PIC X(4).
FD F4 RECORD CONTAINS 2 TO 3.
01 R4-KEY PIC 9(4).
FD F5 RECORD VARYING FROM 2 TO 8 DEPENDING ON F1.
01 R5 PIC X(1).
FD F6 RECORD VARYING FROM 2 TO 8 DEPENDING ON R6-DEP.
01 R6-REC.
   05 R6-DEP PIC 9(2).
   05 R6-KEY PIC 9(4) COMP.
FD F7 RECORD VARYING FROM 2 TO 8 DEPENDING ON WS-ALPHA-DEP.
01 R7-REC.
   05 R7-A PIC X(4).
FD F8 RECORD CONTAINS 3.
01 R8 PIC X(5).
WORKING-STORAGE SECTION.
01 FS-NUM PIC 99.
01 FS-VSAM PIC X(6).
01 RK-ALPHA PIC XX.
01 RK-TBL.
   05 RK-OCC OCCURS 2 PIC 99.
01 RK-DEC PIC 9V9.
01 RK-INT PIC 99.
01 WS-ALPHA-DEP PIC XX.
PROCEDURE DIVISION.
    STOP RUN.
"#;
        let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        let msgs = check_cobol(src, &dcfg, &["-Wadditional"])?;
        assert!(
            msgs.iter()
                .any(|m| m.contains("I-O status codes are not numeric"))
        );
        assert!(msgs.iter().any(|m| m.contains("VSAM status ignored")));
        assert!(msgs.iter().any(|m| m.contains("implied limits are equal")));
        assert!(msgs.iter().any(|m| m.contains("RECORD clause invalid")));
        assert!(
            msgs.iter()
                .any(|m| m.contains("'NO-SUCH' is not an alphabet-name"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("'EBCDIC' cannot be used here"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("RELATIVE KEY RK-ALPHA is not numeric"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("RELATIVE KEY RK-OCC cannot have OCCURS"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("RELATIVE KEY R4-KEY cannot be in file record"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("RELATIVE KEY RK-DEC must be integer"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("RECORD DEPENDING must reference a data-item"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("RECORD DEPENDING item 'R6-DEP' should be defined"))
        );
        assert!(msgs.iter().any(|m| {
            m.contains("RECORD DEPENDING item 'WS-ALPHA-DEP' must be an unsigned integer")
        }));
        assert!(
            msgs.iter()
                .any(|m| m.contains("FILE COLLATING SEQUENCE is unfinished"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("KEY 'R6-KEY' ignored in COLLATING SEQUENCE"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("minimal record length 2 can not hold the key item"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("cannot use RELATIVE KEY clause on INDEXED files"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("ASSIGN DA-S-EXTF interpreted as 'EXTF'"))
        );
        assert!(msgs.iter().any(|m| m.contains("file size adjusted")));

        let mut relaxed = DialectConfig::for_dialect(Dialect::Gnu);
        relaxed.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
        let rmsgs = check_cobol(src, &relaxed, &[])?;
        assert!(
            rmsgs
                .iter()
                .any(|m| m.starts_with("warning: RECORD DEPENDING item 'R6-DEP'"))
        );

        for std_d in [
            Dialect::Cobol85,
            Dialect::Cobol2002,
            Dialect::Cobol2014,
            Dialect::Cobol2023,
        ] {
            let sdcfg = DialectConfig::for_dialect(std_d);
            let smsgs = check_cobol(src, &sdcfg, &[])?;
            assert!(
                smsgs
                    .iter()
                    .any(|m| m.contains("VSAM status does not conform to COBOL"))
            );
        }
        Ok(())
    }
}
