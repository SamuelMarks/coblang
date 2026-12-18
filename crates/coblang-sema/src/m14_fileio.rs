//! Semantic validation, connector layout resolution, `DECLARATIVES` matching, and HIR lowering
//! for COBOL File I/O (`M14`), `INDEXED` ISAM (`M15`), and `SORT`/`MERGE` (`M16`).

use std::collections::{BTreeMap, BTreeSet};

use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, ExpansionId, FileConnectorId, FileId, LevelNumber,
    ProcedureId, ProgramUnitId, ScaleFactor, ScopeId, SourceSpan, SymbolId,
};
use coblang_diag::{
    AssignClauseDefault, Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig,
    ExplicitSyntaxRelaxation, FeatureDisposition, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    DataCategory, DynamicOdoPresence, HirAdvancingSide, HirAlphabetTable, HirAltKeySpec,
    HirAltKeySuppression, HirAssignSpec, HirCloseDisposition, HirConnectorKind,
    HirConnectorSharing, HirConstValue, HirDataItem, HirDeclRef, HirDeclarativeFileKey,
    HirDeclarativeRule, HirDeclarativeTrigger, HirDeletePhysicalEntry, HirDuplicateKeyPolicy,
    HirExpr, HirFileAccessMode, HirFileCloseEntry, HirFileCloseStmt, HirFileConnector,
    HirFileDeclSet, HirFileDeletePhysicalStmt, HirFileDeleteStmt, HirFileLockMode,
    HirFileOpenEntry, HirFileOpenStmt, HirFileOptionality, HirFileOrganization, HirFileReadStmt,
    HirFileRetrySpec, HirFileRewriteStmt, HirFileSharingMode, HirFileStartStmt, HirFileUnlockStmt,
    HirFileWriteStmt, HirGlobalFlag, HirInlineClausePresence, HirKeySegment, HirLinageClause,
    HirLinageParam, HirMergeFileStmt, HirOpenMode, HirOpenOption, HirPlace, HirPrintAdvancingMode,
    HirReadLockPolicy, HirReadMode, HirRecordFormat, HirReleaseStmt, HirReturnStmt,
    HirRewriteLockPolicy, HirSeqReadDir, HirSortDirection, HirSortDuplicates, HirSortFileStmt,
    HirSortInput, HirSortKeyDesc, HirSortOutput, HirSortTransferFile, HirStartMode,
    HirStartRelation, HirStmt, HirStorageSection, HirType, HirWriteAdvancing, HirWriteHandlerKind,
};
use coblang_syntax::ast::{
    AccessMode, AltKeySuppression, AssignClauseFlavor, AssignModifier, AssignTarget, BoundSide,
    CloseDispositionSpec, CorrespondingMode, DataDivision, DataRef, DataRefModifier,
    DeclarativeSection, DeleteKind, DuplicatePolicy, EnvironmentDivision, EventHandlers, Expr,
    ExternalLinkage, FdOrSd, FdSdEntry, FileControlEntry, FileOrganization, FileRetryPhrase,
    GlobalVisibility, KeyOrder, LinageSpec, LockModeSpec, OpenMode, OpenOptionSpec, QualifiedName,
    ReadDirection, ReadLockSpec, RecordSizeClause, RelOp, RewriteLockSpec, SameAreaKind,
    SelectOptionality, SharingModeSpec, StartPositionSpec, Stmt, TruthValue, UseClause, ValueAtom,
    WriteHandlerKind, WriteTargetMode,
};

use crate::layout::SolvedDataLayout;
use crate::lower_hir::{
    UnitLowerCtx, lower_event_handlers, lower_expr_with_cat, lower_move_stmt, lower_stmt_slice,
    resolve_place, simple_place_for_item,
};
use crate::m8_flow::{const_int_expr, resolve_perform_proc_bounds};
use crate::symbols::{ResolvedSymbol, SymbolCandidate, SymbolTable};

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

/// Synthesizes implicit `WORKING-STORAGE` variables for undeclared dynamic `ASSIGN` and `VALUE OF FILE-ID` targets.
///
/// # Arguments
///
/// * `unit` - [`ImplicitFileVarUnit`] containing parsed `ENVIRONMENT`/`DATA` divisions, optional `PROCEDURE` span, and unit scope.
/// * `dialect` - Active [`DialectConfig`].
/// * `items` - Mutable [`HirDataItem`] arena.
/// * `symtab` - Mutable [`SymbolTable`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn synthesize_implicit_file_vars(
    unit: ImplicitFileVarUnit<'_>,
    dialect: &DialectConfig,
    items: &mut Vec<HirDataItem>,
    symtab: &mut SymbolTable,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let ImplicitFileVarUnit {
        env_div,
        data_div,
        proc_div_span,
        scope,
    } = unit;
    let imp_disp = dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::ImplicitAssignDynamicVar)
        .copied()
        .unwrap_or(FeatureDisposition::Warning);
    let allow_implicit = !matches!(
        imp_disp,
        FeatureDisposition::Error | FeatureDisposition::Unconformable
    );

    for sel in &env_div.input_output.file_control {
        for (idx, tgt) in sel.assign_targets.iter().enumerate() {
            let AssignTarget::Name { sym, modifier } = tgt else {
                continue;
            };
            let flavor = sel
                .syntax_meta
                .assign_meta
                .get(idx)
                .map_or(AssignClauseFlavor::Standard, |m| m.flavor);
            if flavor == AssignClauseFlavor::DiskFrom {
                continue;
            }
            let orig = interner.resolve_original(*sym).unwrap_or("");
            let is_implicit_cand = *modifier == AssignModifier::Dynamic
                || (matches!(modifier, AssignModifier::Unspecified | AssignModifier::Disk)
                    && dialect.assign_clause == AssignClauseDefault::Dynamic
                    && !orig.starts_with("S-")
                    && !orig.starts_with("s-")
                    && strip_external_assign_prefix(orig).is_none());
            if is_implicit_cand
                && allow_implicit
                && symtab.resolve_symbol_silent(scope, *sym, &[]).is_none()
            {
                let warn_sp = proc_div_span.unwrap_or(sel.span);
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::ImplicitDefine,
                    Some(warn_sp),
                    format!("variable '{orig}' will be implicitly defined"),
                ));
                push_implicit_assign_item(*sym, orig, scope, items, symtab);
            }
        }
        if dialect.base_dialect == Dialect::MicroFocus
            && allow_implicit
            && let Some([rk_sym]) = sel.relative_key.as_deref()
            && symtab.resolve_symbol_silent(scope, *rk_sym, &[]).is_none()
        {
            push_implicit_relative_key_item(*rk_sym, scope, items, symtab);
        }
    }

    for fd in &data_div.file_section {
        for &(opt_var, vo_sp) in &fd.syntax_meta.value_of_clauses {
            emit_pre85_or_obsolete_file_clause("VALUE OF", vo_sp, dialect, sink);
            if let Some(var_sym) = opt_var
                && symtab.resolve_symbol_silent(scope, var_sym, &[]).is_none()
            {
                let orig = interner.resolve_original(var_sym).unwrap_or("file-id");
                let warn_sp = proc_div_span.unwrap_or(vo_sp);
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::ImplicitDefine,
                    Some(warn_sp),
                    format!("variable '{orig}' will be implicitly defined"),
                ));
                push_implicit_assign_item(var_sym, orig, scope, items, symtab);
            }
        }
    }
}

/// Appends a synthesized 256-byte `WORKING-STORAGE` [`HirDataItem`] (marked with `ByteLength::ZERO` span) to `items` and `symtab`.
///
/// # Arguments
///
/// * `sym` - Variable symbol.
/// * `orig` - Initial text value (padded with spaces to 256 bytes).
/// * `scope` - Owning lexical [`ScopeId`].
/// * `items` - Mutable [`HirDataItem`] arena.
/// * `symtab` - Mutable [`SymbolTable`].
fn push_implicit_assign_item(
    sym: SymbolId,
    orig: &str,
    scope: ScopeId,
    items: &mut Vec<HirDataItem>,
    symtab: &mut SymbolTable,
) {
    let synth_span = SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let byte_len = 256_u32;
    let mut init_bytes = vec![b' '; byte_len as usize];
    for (dst, &src) in init_bytes.iter_mut().zip(orig.as_bytes()) {
        *dst = src;
    }
    let next_off = items
        .iter()
        .filter(|it| it.parent.is_none() && it.section == HirStorageSection::WorkingStorage)
        .map(|it| it.byte_offset.as_u32().saturating_add(it.total_byte_size))
        .max()
        .unwrap_or(0);
    let new_id = DataItemId::new(u32::try_from(items.len()).unwrap_or(0));
    items.push(HirDataItem {
        id: new_id,
        scope,
        name: Some(sym),
        level: LevelNumber::Independent77,
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty: HirType::Alphanumeric {
            byte_len,
            justified: coblang_hir::JustifiedSpec::Left,
        },
        byte_offset: ByteOffset::new(next_off),
        total_byte_size: byte_len,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: Some(HirConstValue::Bytes(init_bytes)),
        span: synth_span,
    });
    symtab.insert_symbol(
        scope,
        sym,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(new_id),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
}

/// Appends a synthesized 9-digit integer `WORKING-STORAGE` [`HirDataItem`] (`PIC 9(9) VALUE 1`) for an undeclared
/// Micro Focus `RELATIVE KEY` (`run_file/0106`).
///
/// # Arguments
///
/// * `sym` - Relative key variable symbol.
/// * `scope` - Owning lexical [`ScopeId`].
/// * `items` - Mutable [`HirDataItem`] arena.
/// * `symtab` - Mutable [`SymbolTable`].
fn push_implicit_relative_key_item(
    sym: SymbolId,
    scope: ScopeId,
    items: &mut Vec<HirDataItem>,
    symtab: &mut SymbolTable,
) {
    let synth_span = SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let next_off = items
        .iter()
        .filter(|it| it.parent.is_none() && it.section == HirStorageSection::WorkingStorage)
        .map(|it| it.byte_offset.as_u32().saturating_add(it.total_byte_size))
        .max()
        .unwrap_or(0);
    let new_id = DataItemId::new(u32::try_from(items.len()).unwrap_or(0));
    let digits = coblang_common::DigitCount::try_new(9).unwrap_or(coblang_common::DigitCount::ONE);
    items.push(HirDataItem {
        id: new_id,
        scope,
        name: Some(sym),
        level: LevelNumber::Independent77,
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty: HirType::ZonedDecimal {
            digits,
            scale: ScaleFactor::ZERO,
            sign: coblang_hir::NumericSignSpec::Unsigned,
            blank_zero: coblang_hir::BlankZeroSpec::RetainZero,
        },
        byte_offset: ByteOffset::new(next_off),
        total_byte_size: 9,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: Some(HirConstValue::Bytes(b"000000001".to_vec())),
        span: synth_span,
    });
    symtab.insert_symbol(
        scope,
        sym,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(new_id),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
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

    for &(obs_lbl, obs_sp) in &env_div.input_output.io_control.obsolete_clauses {
        emit_pre85_or_obsolete_file_clause(obs_lbl, obs_sp, fenv.dialect, sink);
    }

    let mut seen_fds = BTreeSet::new();
    for fd in &data_div.file_section {
        let lbl = fenv
            .interner
            .resolve_original(fd.file_name)
            .unwrap_or("file");
        if lbl == "__MISSING_FD" {
            continue;
        }
        if !seen_fds.insert(fd.file_name) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(fd.span),
                format!("duplicate file description for FILE {lbl}"),
            ));
        }
        emit_fd_obsolete_clause_warnings(fd, fenv.dialect, sink);
        if fd.kind == FdOrSd::Fd
            && fd.label_records_span.is_none()
            && fd.reports.is_empty()
            && fenv.dialect.is_strict_standard_cobol()
            && !fenv.dialect.is_cobc_flavor()
            && fenv.dialect.base_dialect.is_pre_cobol85()
        {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(fd.span),
                format!(
                    "FD `{lbl}` requires a `LABEL RECORDS` clause in {}",
                    fenv.dialect.base_dialect.display_label()
                ),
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

/// Emits dialect-gated obsolete warnings for `LABEL RECORDS` and `DATA RECORDS` clauses on an `FD` entry.
///
/// # Arguments
///
/// * `fd` - Parsed [`FdSdEntry`].
/// * `dialect` - Active [`DialectConfig`].
/// * `sink` - [`DiagnosticSink`] receiving obsolete warnings.
fn emit_fd_obsolete_clause_warnings(
    fd: &FdSdEntry,
    dialect: &DialectConfig,
    sink: &mut DiagnosticSink,
) {
    if dialect.is_cobc_flavor() && dialect.base_dialect == Dialect::Cobol2002 {
        return;
    }
    let default_disp = if matches!(
        dialect.base_dialect,
        Dialect::Gnu
            | Dialect::Default
            | Dialect::Cobol85
            | Dialect::MicroFocus
            | Dialect::Acu
            | Dialect::XOpen
    ) {
        FeatureDisposition::Obsolete
    } else {
        FeatureDisposition::Ok
    };
    let dialect_lbl = dialect.base_dialect.display_label();
    if let Some(sp) = fd.label_records_span {
        let disp = dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::LabelRecordsClause)
            .copied()
            .unwrap_or(default_disp);
        if disp == FeatureDisposition::Obsolete {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0002Obsolete,
                WarningGroup::Obsolete,
                Some(sp),
                format!("LABEL RECORDS is obsolete in {dialect_lbl}"),
            ));
        } else if matches!(
            disp,
            FeatureDisposition::Unconformable | FeatureDisposition::Error
        ) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(sp),
                format!("LABEL RECORDS does not conform to {dialect_lbl}"),
            ));
        }
    }
    if let Some(sp) = fd.data_records_span {
        let disp = dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::DataRecordsClause)
            .copied()
            .unwrap_or(default_disp);
        if disp == FeatureDisposition::Obsolete {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0002Obsolete,
                WarningGroup::Obsolete,
                Some(sp),
                format!("DATA RECORDS is obsolete in {dialect_lbl}"),
            ));
        } else if matches!(
            disp,
            FeatureDisposition::Unconformable | FeatureDisposition::Error
        ) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(sp),
                format!("DATA RECORDS does not conform to {dialect_lbl}"),
            ));
        }
    }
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
                        } else if fenv.dialect.is_strict_standard_cobol()
                            && item.section != HirStorageSection::WorkingStorage
                        {
                            sink.emit(Diagnostic::error(
                                DiagnosticCode::E0007InvalidLayout,
                                Some(sp),
                                String::from(
                                    "`APPLY COMMIT` data item must reside in `WORKING-STORAGE SECTION`",
                                ),
                            ));
                        }
                    });
            }
            _ => {}
        }
    }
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
    let is_missing_sel =
        fenv.interner.resolve_original(sel.file_name).ok() == Some("__MISSING_FILE");
    let is_dup_select = if is_missing_sel {
        false
    } else {
        validate_select_entry_rules(sel, kind, ast_fd, seen_selects, fenv, sink)
    };
    let (fc_id, records, max_rec_from_01) = if is_missing_sel {
        (FileConnectorId::new(fallback_idx), Vec::new(), 0)
    } else {
        resolve_select_fd_binding(sel, is_dup_select, fallback_idx, fenv, sink)
    };

    let sharing = emit_select_meta_and_sharing_diags(sel, ast_fd, fc_id, fenv, sink);
    let (assign, is_printer_assign) = resolve_assign_spec(sel, fenv, sink);
    let has_reports = ast_fd.is_some_and(|fd| !fd.reports.is_empty());
    let (organization, record_format, min_record_bytes, max_record_bytes, depending_on_item) =
        resolve_connector_framing_and_org(sel, ast_fd, &records, max_rec_from_01, fenv, sink);
    emit_fd_recording_and_org_diags(sel, ast_fd, fc_id, organization, fenv, sink);

    let (status_item, secondary_status_item) = if data_div.span.is_some() {
        resolve_status_items(sel, fenv, sink)
    } else {
        (None, None)
    };
    let relative_key_item = resolve_and_validate_relative_key(sel, fc_id, fenv, sink)
        .or_else(|| resolve_and_validate_actual_key(sel, fc_id, fenv, sink));

    let keys = resolve_connector_indexed_keys(sel, ast_fd, fc_id, &records, fenv, sink);
    validate_indexed_key_bounds_and_collation(
        sel,
        organization,
        ast_fd
            .and_then(|fd| fd.record_size.as_ref())
            .map(|_| min_record_bytes),
        &keys,
        fenv,
        sink,
    );
    let linage = ast_fd
        .and_then(|fd| fd.linage.as_ref())
        .and_then(|lin| resolve_linage_clause(fc_id, lin, fenv, sink));

    let (print_mode, file_format_override) = resolve_connector_print_and_format(
        is_printer_assign || linage.is_some() || has_reports,
        fenv,
    );
    let padding_byte = resolve_padding_byte(sel.padding_char, fenv.interner);
    let collating_alphabet =
        resolve_collation_index(sel.collating_sequence, kind, organization, fenv);
    let primary_collating_override =
        resolve_key_collation_override(keys.primary_split_name, &keys.primary_key_items, sel, fenv);

    let (lock_mode, sharing_mode) = map_lock_and_sharing_modes(sel);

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
        primary_split_name: keys.primary_split_name,
        primary_key_items: keys.primary_key_items,
        primary_key_segments: keys.primary_key_segments,
        alternate_keys: keys.alternate_keys,
        lock_mode,
        lock_batch_hint: sel.lock_batch_hint,
        sharing_mode,
        padding_byte,
        print_mode,
        linage,
        collating_alphabet,
        primary_collating_override,
        file_format_override,
        span: sel.span,
    }
}

/// Maps `SELECT` `LOCK MODE` and `SHARING` AST specifications into HIR enums.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
fn map_lock_and_sharing_modes(
    sel: &FileControlEntry,
) -> (HirFileLockMode, Option<HirFileSharingMode>) {
    let lock_mode = match sel.lock_mode {
        None => HirFileLockMode::Default,
        Some(LockModeSpec::Manual) => HirFileLockMode::Manual,
        Some(LockModeSpec::Automatic) => HirFileLockMode::Automatic,
        Some(LockModeSpec::Exclusive) => HirFileLockMode::Exclusive,
    };
    let sharing_mode = sel.sharing_mode.map(|s| match s {
        SharingModeSpec::AllOther => HirFileSharingMode::AllOther,
        SharingModeSpec::NoOther => HirFileSharingMode::NoOther,
        SharingModeSpec::ReadOnly => HirFileSharingMode::ReadOnly,
    });
    (lock_mode, sharing_mode)
}

/// Emits unimplemented/obsolete `SELECT` clause diagnostics, resolves sharing, and validates `EXTERNAL` `PASSWORD` items.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `ast_fd` - Matching AST `FD`/`SD` entry, if present.
/// * `fc_id` - Assigned [`FileConnectorId`].
/// * `fenv` - Shared file resolution lookup context.
/// * `sink` - Diagnostic sink.
fn emit_select_meta_and_sharing_diags(
    sel: &FileControlEntry,
    ast_fd: Option<&FdSdEntry>,
    fc_id: FileConnectorId,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> HirConnectorSharing {
    for &(unimp_lbl, unimp_sp) in &sel.syntax_meta.unimplemented_clauses {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Unfinished,
            Some(unimp_sp),
            format!("{unimp_lbl} is not implemented"),
        ));
    }
    for &(_, pw_sp) in &sel.syntax_meta.password_clauses {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Unfinished,
            Some(pw_sp),
            String::from("PASSWORD clause is not implemented"),
        ));
    }
    for &(obs_lbl, obs_sp) in &sel.syntax_meta.obsolete_clauses {
        emit_select_era_or_obsolete_clause(obs_lbl, obs_sp, fenv.dialect, sink);
    }

    let sharing = resolve_connector_sharing(sel.file_name, fc_id, ast_fd, fenv);
    if matches!(sharing, HirConnectorSharing::External { .. }) {
        let f_orig = fenv
            .interner
            .resolve_original(sel.file_name)
            .unwrap_or("file");
        for &(pw_sym, pw_sp) in &sel.syntax_meta.password_clauses {
            if let Some(ResolvedSymbol::DataItem(did)) =
                fenv.symtab.resolve_symbol_silent(fenv.scope, pw_sym, &[])
                && fenv
                    .layout
                    .items
                    .get(did.as_u32() as usize)
                    .is_some_and(|it| {
                        !matches!(it.section, HirStorageSection::ExternalWorkingStorage { .. })
                    })
            {
                let pw_orig = fenv.interner.resolve_original(pw_sym).unwrap_or("PASSWORD");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(pw_sp),
                    format!(
                        "PASSWORD '{pw_orig}' for EXTERNAL file '{f_orig}' must have EXTERNAL attribute"
                    ),
                ));
            }
        }
    }
    sharing
}

/// Resolves record framing, effective [`HirFileOrganization`], delimiter rules, and `REPORT IS` framing overrides.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `ast_fd` - Matching AST `FD`/`SD` entry, if present.
/// * `records` - `01` record [`DataItemId`]s owned by the connector.
/// * `max_rec_from_01` - Maximum `01` record byte size.
/// * `fenv` - Shared file resolution lookup context.
/// * `sink` - Diagnostic sink.
fn resolve_connector_framing_and_org(
    sel: &FileControlEntry,
    ast_fd: Option<&FdSdEntry>,
    records: &[DataItemId],
    max_rec_from_01: u32,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> (
    HirFileOrganization,
    HirRecordFormat,
    u32,
    u32,
    Option<DataItemId>,
) {
    let has_reports = ast_fd.is_some_and(|fd| !fd.reports.is_empty());
    let is_pure_report_fd = has_reports && records.is_empty();
    let (mut record_format, mut min_record_bytes, mut max_record_bytes, depending_on_item) =
        resolve_record_framing(ast_fd, records, max_rec_from_01, sel.span, fenv, sink);
    let mut organization = if is_pure_report_fd {
        HirFileOrganization::LineSequential
    } else if sel.syntax_meta.organization_span.is_none()
        && sel.syntax_meta.actual_key.is_some()
        && matches!(sel.access_mode, AccessMode::Random | AccessMode::Dynamic)
    {
        HirFileOrganization::Relative
    } else {
        map_organization(sel.organization)
    };
    validate_record_delimiters(sel, ast_fd, &mut organization, record_format, fenv, sink);
    if is_pure_report_fd || (has_reports && organization == HirFileOrganization::LineSequential) {
        record_format = HirRecordFormat::Varying;
        min_record_bytes = 0;
        max_record_bytes = max_record_bytes.max(4096);
    }
    (
        organization,
        record_format,
        min_record_bytes,
        max_record_bytes,
        depending_on_item,
    )
}

/// Emits `RECORDING MODE`, unsupported `ORGANIZATION INDEXED`, `CODE-SET`, and `NATIONAL COLLATING` diagnostics.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `ast_fd` - Matching AST `FD`/`SD` entry, if present.
/// * `fc_id` - Assigned [`FileConnectorId`].
/// * `organization` - Effective [`HirFileOrganization`].
/// * `fenv` - Shared file resolution lookup context.
/// * `sink` - Diagnostic sink.
fn emit_fd_recording_and_org_diags(
    sel: &FileControlEntry,
    ast_fd: Option<&FdSdEntry>,
    fc_id: FileConnectorId,
    organization: HirFileOrganization,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    if let Some((rm_sym, rm_sp)) = ast_fd.and_then(|fd| fd.syntax_meta.recording_mode)
        && matches!(fenv.interner.resolve_canonical(rm_sym), Ok("U" | "S"))
        && organization != HirFileOrganization::Sequential
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(rm_sp),
            String::from("RECORDING MODE U or S can only be used with RECORD SEQUENTIAL files"),
        ));
    }

    if organization == HirFileOrganization::Indexed
        && fenv
            .dialect
            .driver_flags
            .contains(coblang_diag::DriverDialectFlag::ExplicitWarnUnsupported)
        && !fenv
            .dialect
            .driver_flags
            .contains(coblang_diag::DriverDialectFlag::HasCallfh)
    {
        let file_lbl = fenv
            .interner
            .resolve_original(sel.file_name)
            .unwrap_or("file");
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::DialectExtension,
            Some(ast_fd.map_or(sel.span, |fd| fd.span)),
            format!("runtime is not configured to support ORGANIZATION INDEXED; FD {file_lbl}"),
        ));
    }

    validate_fd_code_set(ast_fd, fc_id, sel.file_name, fenv, sink);
    for &nat_sp in &sel.syntax_meta.national_collating_spans {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0002Obsolete,
            WarningGroup::Obsolete,
            Some(nat_sp),
            String::from("NATIONAL COLLATING SEQUENCE is not implemented"),
        ));
    }
}

/// Resolves primary and alternate `RECORD KEY` items for `sel` unless relaxed syntax omits the `FD`.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `ast_fd` - Matching AST `FD`/`SD` entry, if present.
/// * `fc_id` - Assigned [`FileConnectorId`].
/// * `records` - `01` record [`DataItemId`]s owned by the connector.
/// * `fenv` - Shared file resolution lookup context.
/// * `sink` - Diagnostic sink.
fn resolve_connector_indexed_keys(
    sel: &FileControlEntry,
    ast_fd: Option<&FdSdEntry>,
    fc_id: FileConnectorId,
    records: &[DataItemId],
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> ResolvedIndexedKeys {
    let skip_relaxed_unbound_keys = ast_fd.is_none()
        && fenv.dialect.explicit_relax_syntax == ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let (primary_split_name, primary_key_items, primary_key_segments) = if skip_relaxed_unbound_keys
    {
        (None, Vec::new(), Vec::new())
    } else {
        resolve_primary_key(sel, fc_id, records, fenv, sink)
    };
    let alternate_keys = if skip_relaxed_unbound_keys {
        Vec::new()
    } else {
        resolve_alternate_keys(sel, fc_id, records, fenv, sink)
    };
    ResolvedIndexedKeys {
        primary_split_name,
        primary_key_items,
        primary_key_segments,
        alternate_keys,
    }
}

/// Resolves [`HirPrintAdvancingMode`] and [`coblang_hir::HirFileFormatOverride`] for a connector.
///
/// # Arguments
///
/// * `needs_line_advancing` - `true` when `ASSIGN` targeted `PRINTER`, or `FD` declared `LINAGE` or `REPORT IS`.
/// * `fenv` - Shared file resolution lookup context.
const fn resolve_connector_print_and_format(
    needs_line_advancing: bool,
    fenv: &FileResolveEnv<'_>,
) -> (HirPrintAdvancingMode, coblang_hir::HirFileFormatOverride) {
    let print_mode = if needs_line_advancing {
        HirPrintAdvancingMode::LineAdvancing
    } else {
        HirPrintAdvancingMode::RawBinary
    };
    let file_format_override = match fenv.dialect.file_format_profile {
        coblang_diag::FileFormatProfile::MicroFocus => {
            coblang_hir::HirFileFormatOverride::MicroFocus
        }
        coblang_diag::FileFormatProfile::GcIsam => coblang_hir::HirFileFormatOverride::GcIsam,
        coblang_diag::FileFormatProfile::DefaultDialect => {
            if matches!(fenv.dialect.base_dialect, Dialect::Cobol74) {
                coblang_hir::HirFileFormatOverride::Cobol74
            } else {
                coblang_hir::HirFileFormatOverride::DefaultDialect
            }
        }
    };
    (print_mode, file_format_override)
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
        if !is_dup_select
            && fenv.dialect.explicit_relax_syntax == ExplicitSyntaxRelaxation::ExplicitlyRelaxed
        {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::DialectExtension,
                Some(sel.span),
                format!("missing file description for FILE {lbl}"),
            ));
        } else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sel.span),
                format!("missing file description for FILE {lbl}"),
            ));
        }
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
    let start = end.saturating_sub(1);
    let clamped = if start < span.start.as_u32() {
        span.start.as_u32()
    } else {
        start
    };
    SourceSpan::new(
        span.file_id,
        ByteOffset::new(clamped),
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
    let is_actual_key_mass_storage =
        sel.syntax_meta.organization_span.is_none() && sel.syntax_meta.actual_key.is_some();
    if matches!(
        sel.organization,
        FileOrganization::Sequential | FileOrganization::LineSequential
    ) && !is_actual_key_mass_storage
        && matches!(sel.access_mode, AccessMode::Random | AccessMode::Dynamic)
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
    while let Some((pid, parent)) = items
        .get(cur_id.as_u32() as usize)
        .and_then(|cur| cur.parent)
        .and_then(|pid| items.get(pid.as_u32() as usize).map(|p| (pid, p)))
    {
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
        items.get(id.as_u32() as usize).into_iter().for_each(|it| {
            stack.extend_from_slice(&it.children);
        });
        if items
            .get(id.as_u32() as usize)
            .is_some_and(|it| it.dimensions.iter().any(|d| d.depending_on.is_some()))
        {
            return true;
        }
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
    fenv.layout
        .items
        .get(st_id.as_u32() as usize)
        .map(|status_item_def| {
            if matches!(status_item_def.section, HirStorageSection::FileSection(_)) {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(span),
                    format!(
                        "FILE STATUS '{lbl}' must be in WORKING-STORAGE, LOCAL-STORAGE or LINKAGE"
                    ),
                ));
            }
            if is_variably_located_after_odo(st_id, &fenv.layout.items) {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(span),
                    format!(
                        "FILE STATUS '{lbl}' may not be located after an OCCURS DEPENDING field"
                    ),
                ));
            }
            validate_status_item_type(status_item_def, lbl, span, sink);
            st_id
        })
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
        .get(&coblang_diag::FeatureRuleKey::VsamStatus)
        .copied()
        .unwrap_or_else(|| match fenv.dialect.base_dialect {
            Dialect::Ibm => FeatureDisposition::Ignore,
            d if d.is_standard_cobol() => FeatureDisposition::Unconformable,
            _ => FeatureDisposition::Warning,
        });
    let end_sp = end_token_span(sel.span);
    let sp = sel.syntax_meta.secondary_status_span.unwrap_or(end_sp);
    match disp {
        FeatureDisposition::Ok | FeatureDisposition::Ignore => {}
        FeatureDisposition::Error | FeatureDisposition::Unconformable => {
            let std_lbl = if fenv.dialect.base_dialect.is_standard_cobol() {
                fenv.dialect.base_dialect.display_label()
            } else {
                "active COBOL standard"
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
        if let Some(tail) = upper
            .rfind(marker)
            .and_then(|pos| raw.get(pos + marker.len()..))
            .filter(|t| !t.is_empty())
        {
            return Some(tail);
        }
    }
    for prefix in ["AS-", "S-"] {
        if let Some(tail) = upper
            .starts_with(prefix)
            .then(|| raw.get(prefix.len()..))
            .flatten()
            .filter(|t| !t.is_empty())
        {
            return Some(tail);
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
    strip_external_assign_prefix(orig).map_or_else(
        || String::from(orig),
        |stripped| {
            if fenv.dialect.base_dialect != Dialect::Ibm {
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Unfinished,
                    Some(span),
                    format!("ASSIGN {orig} interpreted as '{stripped}'"),
                ));
            }
            String::from(stripped)
        },
    )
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
    rule_key: coblang_diag::FeatureRuleKey,
    msg: &str,
    span: SourceSpan,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    let Some(&disp) = fenv.dialect.feature_rules.get(&rule_key) else {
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
            let meta = sel.syntax_meta.assign_meta.first().copied();
            let diag_sp = meta.map_or(sel.span, |m| m.diag_span);
            if meta.is_some_and(|m| m.flavor == AssignClauseFlavor::DiskFrom) {
                if let Some(did) = resolve_path_item(&[*sym], diag_sp, fenv, sink) {
                    let is_synth = fenv
                        .layout
                        .items
                        .get(did.as_u32() as usize)
                        .is_some_and(|it| it.span.len == ByteLength::ZERO);
                    if !is_synth {
                        return (HirAssignSpec::DynamicItem(did), is_printer);
                    }
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0004UndefinedSymbol,
                        Some(diag_sp),
                        format!("'{orig}' is not defined"),
                    ));
                }
                return (HirAssignSpec::EnvOrLiteral(String::from(orig)), is_printer);
            }
            match modifier {
                AssignModifier::External => {
                    let ext = resolve_external_assign_name(orig, sel.span, fenv, sink);
                    (HirAssignSpec::ExternalEnv(ext), false)
                }
                AssignModifier::Dynamic => {
                    resolve_explicit_dynamic_assign(*sym, orig, diag_sp, fenv, sink)
                }
                AssignModifier::Printer | AssignModifier::Unspecified | AssignModifier::Disk => {
                    resolve_default_modifier_assign(
                        *sym,
                        orig,
                        is_printer,
                        (sel.span, diag_sp),
                        fenv,
                        sink,
                    )
                }
            }
        }
    }
}

/// Resolves an unqualified, `DISK`, or `PRINTER` `ASSIGN TO <name>` target under active `assign-clause` dialect rules.
///
/// # Arguments
///
/// * `sym` - Target variable or external-name symbol.
/// * `orig` - Original spelling of `sym`.
/// * `is_printer` - Whether `AssignModifier::Printer` was specified.
/// * `spans` - `(select_span, assign_diag_span)` pair.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn resolve_default_modifier_assign(
    sym: SymbolId,
    orig: &str,
    is_printer: bool,
    spans: (SourceSpan, SourceSpan),
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> (HirAssignSpec, bool) {
    let (sel_span, diag_sp) = spans;
    match fenv.symtab.resolve_symbol_silent(fenv.scope, sym, &[]) {
        Some(ResolvedSymbol::DataItem(did))
            if matches!(
                fenv.dialect.assign_clause,
                AssignClauseDefault::Dynamic | AssignClauseDefault::MicroFocus
            ) =>
        {
            let is_synth = fenv
                .layout
                .items
                .get(did.as_u32() as usize)
                .is_some_and(|it| it.span.len == ByteLength::ZERO);
            if is_synth {
                (
                    HirAssignSpec::Literal(format!("\x00UNSET_IMPLICIT:{orig}")),
                    is_printer,
                )
            } else {
                emit_assign_feature_rule(
                    coblang_diag::FeatureRuleKey::AssignVariable,
                    "ASSIGN variable used",
                    diag_sp,
                    fenv,
                    sink,
                );
                (HirAssignSpec::DynamicItem(did), is_printer)
            }
        }
        Some(ResolvedSymbol::Constant(HirConstValue::Bytes(bytes)))
            if matches!(
                fenv.dialect.assign_clause,
                AssignClauseDefault::Dynamic | AssignClauseDefault::MicroFocus
            ) =>
        {
            (
                HirAssignSpec::Literal(String::from_utf8_lossy(&bytes).into_owned()),
                is_printer,
            )
        }
        _ if fenv.dialect.assign_clause == AssignClauseDefault::External => {
            let ext = resolve_external_assign_name(orig, sel_span, fenv, sink);
            (HirAssignSpec::ExternalEnv(ext), is_printer)
        }
        _ if fenv.dialect.assign_clause == AssignClauseDefault::Dynamic
            && !orig.starts_with("S-")
            && !orig.starts_with("s-")
            && strip_external_assign_prefix(orig).is_none() =>
        {
            (
                HirAssignSpec::Literal(format!("\x00UNSET_IMPLICIT:{orig}")),
                is_printer,
            )
        }
        _ => {
            let ext = resolve_external_assign_name(orig, sel_span, fenv, sink);
            (HirAssignSpec::EnvOrLiteral(ext), is_printer)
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
    let existing_did = fenv
        .symtab
        .resolve_symbol_silent(fenv.scope, sym, &[])
        .and_then(|_| resolve_path_item(&[sym], span, fenv, sink));
    if let Some(did) = existing_did {
        let is_synth = fenv
            .layout
            .items
            .get(did.as_u32() as usize)
            .is_some_and(|it| it.span.len == ByteLength::ZERO);
        if is_synth {
            return (
                HirAssignSpec::Literal(format!("\x00UNSET_IMPLICIT:{orig}")),
                false,
            );
        }
        return (HirAssignSpec::DynamicItem(did), false);
    }
    let disp = fenv
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::ImplicitAssignDynamicVar)
        .copied()
        .unwrap_or(FeatureDisposition::Warning);
    match disp {
        FeatureDisposition::Error | FeatureDisposition::Unconformable => {
            let _ignored = resolve_path_item(&[sym], span, fenv, sink);
            (HirAssignSpec::EnvOrLiteral(String::from(orig)), false)
        }
        FeatureDisposition::Warning
        | FeatureDisposition::Archaic
        | FeatureDisposition::Obsolete
        | FeatureDisposition::Ok
        | FeatureDisposition::Ignore => (
            HirAssignSpec::Literal(format!("\x00UNSET_IMPLICIT:{orig}")),
            false,
        ),
    }
}

/// Validates `RECORD DELIMITER` clauses against file organization and fixed-length record rules (`syn_file/0028`).
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `ast_fd` - Optional matching `FD`/`SD` entry.
/// * `organization` - Mutable [`HirFileOrganization`] (upgraded to `LineSequential` on valid `LINE-SEQUENTIAL` delimiter).
/// * `record_format` - Resolved [`HirRecordFormat`].
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn validate_record_delimiters(
    sel: &FileControlEntry,
    ast_fd: Option<&FdSdEntry>,
    organization: &mut HirFileOrganization,
    record_format: HirRecordFormat,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    let mut had_valid_delim = false;
    let file_lbl = fenv
        .interner
        .resolve_original(sel.file_name)
        .unwrap_or("file");
    for &(rd_sym, rd_sp, preceded_org) in &sel.syntax_meta.record_delimiters {
        let canon = fenv.interner.resolve_canonical(rd_sym).unwrap_or("");
        let orig = fenv.interner.resolve_original(rd_sym).unwrap_or(canon);
        match canon {
            "LINE-SEQUENTIAL" => {
                if matches!(
                    *organization,
                    HirFileOrganization::Sequential | HirFileOrganization::LineSequential
                ) {
                    *organization = HirFileOrganization::LineSequential;
                    had_valid_delim = true;
                } else if preceded_org {
                    let org_sp = sel.syntax_meta.organization_span.unwrap_or(rd_sp);
                    let org_lbl = organization_diag_label(sel.organization);
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(org_sp),
                        format!("ORGANIZATION {org_lbl} is incompatible with RECORD DELIMITER"),
                    ));
                    *organization = HirFileOrganization::LineSequential;
                    had_valid_delim = true;
                } else {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(rd_sp),
                        String::from(
                            "RECORD DELIMITER LINE-SEQUENTIAL only allowed with (LINE) SEQUENTIAL files",
                        ),
                    ));
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(sel.span),
                        format!("RECORD clause is invalid for file '{file_lbl}' (file type)"),
                    ));
                }
            }
            "BINARY-SEQUENTIAL" => {
                if *organization == HirFileOrganization::Sequential {
                    had_valid_delim = true;
                } else {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(rd_sp),
                        String::from(
                            "RECORD DELIMITER BINARY-SEQUENTIAL only allowed with SEQUENTIAL files",
                        ),
                    ));
                }
            }
            "STANDARD-1" => {
                if *organization == HirFileOrganization::Sequential {
                    sink.emit(Diagnostic::warning(
                        DiagnosticCode::W0006GeneralWarning,
                        WarningGroup::Others,
                        Some(rd_sp),
                        String::from("RECORD DELIMITER STANDARD-1 ignored"),
                    ));
                    had_valid_delim = true;
                } else {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(rd_sp),
                        String::from(
                            "RECORD DELIMITER STANDARD-1 only allowed with SEQUENTIAL files",
                        ),
                    ));
                }
            }
            _ => {
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Others,
                    Some(rd_sp),
                    format!("RECORD DELIMITER {orig} not recognized; will be ignored"),
                ));
                if *organization == HirFileOrganization::Sequential {
                    had_valid_delim = true;
                }
            }
        }
    }
    if had_valid_delim
        && record_format == HirRecordFormat::Fixed
        && let Some(fd) = ast_fd
    {
        emit_assign_feature_rule(
            coblang_diag::FeatureRuleKey::RecordDelimWithFixedRecs,
            "RECORD DELIMITER clause on file with fixed-length records used",
            fd.span,
            fenv,
            sink,
        );
    }
}

/// Builds a `(HirRecordFormat, min, max, None)` framing tuple from `[lo, hi]` and `has_odo_01`.
///
/// # Arguments
///
/// * `lo` - Minimum record byte length.
/// * `hi` - Maximum record byte length.
/// * `has_odo_01` - Whether any `01` record contains an `OCCURS DEPENDING ON` table.
const fn record_framing_tuple(
    lo: u32,
    hi: u32,
    has_odo_01: bool,
) -> (HirRecordFormat, u32, u32, Option<DataItemId>) {
    let fmt = if lo < hi || has_odo_01 {
        HirRecordFormat::Varying
    } else {
        HirRecordFormat::Fixed
    };
    (fmt, lo, hi, None)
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
    for it in records
        .iter()
        .filter_map(|&rid| fenv.layout.items.get(rid.as_u32() as usize))
    {
        min_01 = min_01.min(it.total_byte_size.max(1));
        if let Some((odo_min, _)) = compute_record_odo_min_bytes(it, &fenv.layout.items) {
            has_odo_01 = true;
            min_odo_01 = min_odo_01.min(odo_min.max(1));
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
    match ast_fd.and_then(|fd| fd.record_size.as_ref().map(|rs| (fd, rs))) {
        Some((
            fd,
            RecordSizeClause::Varying {
                min_bytes,
                max_bytes,
                depending_on,
            },
        )) => resolve_varying_record_clause(
            fd,
            (*min_bytes, *max_bytes, depending_on.as_deref()),
            (eff_min_01, eff_max_01, has_odo_01),
            records,
            rspan,
            fenv,
            sink,
        ),
        Some((
            fd,
            RecordSizeClause::Contains {
                min_bytes,
                max_bytes: Some(hi_decl),
            },
        )) => {
            if *min_bytes >= *hi_decl {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(rspan),
                    String::from("RECORD clause invalid"),
                ));
            } else {
                validate_record_size_against_01_records(
                    fd,
                    Some(*min_bytes),
                    Some(*hi_decl),
                    records,
                    fenv,
                    sink,
                );
            }
            let lo = (*min_bytes).max(1);
            let hi = (*hi_decl).max(lo).max(eff_max_01);
            record_framing_tuple(lo, hi, has_odo_01)
        }
        Some((
            fd,
            RecordSizeClause::Contains {
                min_bytes,
                max_bytes: None,
            },
        )) => {
            if *min_bytes > 0 {
                validate_record_size_against_01_records(
                    fd,
                    None,
                    Some(*min_bytes),
                    records,
                    fenv,
                    sink,
                );
            }
            let hi = (*min_bytes).max(eff_max_01);
            record_framing_tuple(eff_min_01, hi, has_odo_01)
        }
        None => record_framing_tuple(eff_min_01, eff_max_01, has_odo_01),
    }
}

/// Validates and resolves a `RECORD IS VARYING` clause on an `FD`/`SD`.
///
/// # Arguments
///
/// * `fd` - Enclosing `FD`/`SD` AST entry.
/// * `clause` - `(min_bytes, max_bytes, depending_on)` tuple.
/// * `implied` - `(eff_min_01, eff_max_01, has_odo_01)` tuple.
/// * `records` - Associated `01` record [`DataItemId`]s.
/// * `rspan` - `RECORD` clause source span.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn resolve_varying_record_clause(
    fd: &FdSdEntry,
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
            WarningGroup::Additional,
            Some(rspan),
            String::from("RECORD VARYING specified without limits, but implied limits are equal"),
        ));
    }
    if let Some(cd_sp) = fd.syntax_meta.contains_depending_span {
        emit_assign_feature_rule(
            coblang_diag::FeatureRuleKey::RecordContainsDependingClause,
            "RECORD CONTAINS DEPENDING used",
            cd_sp,
            fenv,
            sink,
        );
    }
    let dep_sp = fd
        .syntax_meta
        .depending_on_span
        .unwrap_or_else(|| end_token_span(rspan));
    let dep_id =
        depending_on.and_then(|p| resolve_and_validate_record_depending(p, dep_sp, fenv, sink));
    validate_record_size_against_01_records(fd, min_bytes, max_bytes, records, fenv, sink);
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
    fenv.layout
        .items
        .get(did.as_u32() as usize)
        .into_iter()
        .for_each(|dit| {
            let dlbl = dit
                .name
                .and_then(|s| fenv.interner.resolve_original(s).ok())
                .unwrap_or("item");
            if matches!(dit.section, HirStorageSection::FileSection(_)) {
                let msg = format!(
                    "RECORD DEPENDING item '{dlbl}' should be defined in WORKING-STORAGE, LOCAL-STORAGE or LINKAGE SECTION"
                );
                if fenv.dialect.explicit_relax_syntax == ExplicitSyntaxRelaxation::ExplicitlyRelaxed
                {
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
            } else if dit.ty.category() != DataCategory::Numeric || !is_integer_numeric_type(&dit.ty)
            {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    format!("RECORD DEPENDING item '{dlbl}' must be an unsigned integer"),
                ));
            }
        });
    Some(did)
}

/// Validates explicit `RECORD` minimum/maximum character limits against each `01` record entry (`0015`).
///
/// # Arguments
///
/// * `fd` - Enclosing `FD`/`SD` AST entry.
/// * `min_req` - Optional explicit minimum record length.
/// * `max_req` - Optional explicit maximum record length.
/// * `records` - `01` record [`DataItemId`]s.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn validate_record_size_against_01_records(
    fd: &FdSdEntry,
    min_req: Option<u32>,
    max_req: Option<u32>,
    records: &[DataItemId],
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    let file_lbl = fenv
        .interner
        .resolve_original(fd.file_name)
        .unwrap_or("file");
    let strict_std = matches!(
        fenv.dialect.base_dialect,
        Dialect::Cobol85 | Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023
    ) && fenv.dialect.explicit_relax_syntax
        != ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    for it in records
        .iter()
        .filter_map(|&rid| fenv.layout.items.get(rid.as_u32() as usize))
    {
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
        if let Some(min_total) = items.get(cid.as_u32() as usize).and_then(|child| {
            stack.extend_from_slice(&child.children);
            child
                .dimensions
                .last()
                .filter(|d| d.depending_on.is_some())
                .map(|dim| {
                    let min_tail = dim.min.saturating_mul(dim.element_byte_stride);
                    record_relative_offset(child, items).saturating_add(min_tail)
                })
        }) {
            return Some((min_total, rec_item.total_byte_size));
        }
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
    while let Some(parent_it) = cur.parent.and_then(|pid| items.get(pid.as_u32() as usize)) {
        cur = parent_it;
    }
    item.byte_offset
        .as_u32()
        .saturating_sub(cur.byte_offset.as_u32())
}

/// Validates the `CODE-SET` clause (and optional `FOR` items) on an `FD` entry against defined `SPECIAL-NAMES` alphabets.
///
/// # Arguments
///
/// * `ast_fd` - Optional `FD`/`SD` AST entry.
/// * `fc_id` - Owning [`FileConnectorId`].
/// * `file_sym` - Owning file symbol.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn validate_fd_code_set(
    ast_fd: Option<&FdSdEntry>,
    fc_id: FileConnectorId,
    file_sym: SymbolId,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    let Some(fd) = ast_fd else {
        return;
    };
    let Some(cs_sym) = fd.code_set else {
        return;
    };
    let cs_sp = fd.syntax_meta.code_set_span.unwrap_or(fd.span);
    if let Some(alpha) = fenv.alphabets.iter().find(|a| a.name == cs_sym) {
        let is_identity = alpha
            .ranks
            .iter()
            .enumerate()
            .all(|(i, &r)| usize::from(r) == i);
        if !is_identity {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Unfinished,
                Some(cs_sp),
                String::from(
                    "handling of CODE-SET is unfinished; implementation is likely to be changed",
                ),
            ));
        }
        validate_code_set_for_items(fd, fc_id, file_sym, cs_sp, fenv, sink);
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
            Some(cs_sp),
            format!("'{lbl}' cannot be used here"),
        ));
    } else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(cs_sp),
            format!("'{lbl}' is not defined"),
        ));
    }
    sink.emit(Diagnostic::error(
        DiagnosticCode::E0008TypeMismatch,
        Some(cs_sp),
        format!("'{lbl}' is not an alphabet-name"),
    ));
}

/// Validates `CODE-SET ... FOR item1, item2, ...` targets against record ownership (`syn_file/0021..0022`).
///
/// # Arguments
///
/// * `fd` - Enclosing `FD` entry.
/// * `fc_id` - Owning [`FileConnectorId`].
/// * `file_sym` - Owning file symbol.
/// * `cs_sp` - `CODE-SET` clause span.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn validate_code_set_for_items(
    fd: &FdSdEntry,
    fc_id: FileConnectorId,
    file_sym: SymbolId,
    cs_sp: SourceSpan,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    let file_lbl = fenv.interner.resolve_original(file_sym).unwrap_or("file");
    let mut first_rec_root: Option<(DataItemId, String)> = None;
    for (path, item_sp) in &fd.syntax_meta.code_set_for_items {
        let Some(item) = resolve_path_item(path, *item_sp, fenv, sink)
            .and_then(|did| fenv.layout.items.get(did.as_u32() as usize))
        else {
            continue;
        };
        let item_lbl = item
            .name
            .and_then(|s| fenv.interner.resolve_original(s).ok())
            .unwrap_or("item");
        if item.level == LevelNumber::Hierarchy(1) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(cs_sp),
                format!("FOR item '{item_lbl}' is a record"),
            ));
        }
        if item.section != HirStorageSection::FileSection(fc_id) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(cs_sp),
                format!(
                    "FOR item '{item_lbl}' is not in a record associated with 'FILE {file_lbl}'"
                ),
            ));
            continue;
        }
        let mut root = item;
        while let Some(p) = root
            .parent
            .and_then(|pid| fenv.layout.items.get(pid.as_u32() as usize))
        {
            root = p;
        }
        let root_lbl = root
            .name
            .and_then(|s| fenv.interner.resolve_original(s).ok())
            .unwrap_or("record");
        if let Some((first_id, ref first_lbl)) = first_rec_root {
            if root.id != first_id {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(cs_sp),
                    format!("FOR item '{item_lbl}' is in different record to '{first_lbl}'"),
                ));
            }
        } else {
            first_rec_root = Some((root.id, String::from(root_lbl)));
        }
    }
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
    let end_sp = end_token_span(sel.span);
    let sp = sel.syntax_meta.secondary_status_span.unwrap_or(end_sp);
    let kid = resolve_path_item(rk_path, sp, fenv, sink)?;
    fenv.layout
        .items
        .get(kid.as_u32() as usize)
        .into_iter()
        .for_each(|kit| {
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
                    format!(
                        "RELATIVE KEY {key_lbl} cannot be in file record belonging to {file_lbl}"
                    ),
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
        });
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
/// * `_records` - `01` record [`DataItemId`]s owned by this `FD`.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn resolve_primary_key(
    sel: &FileControlEntry,
    fc_id: FileConnectorId,
    _records: &[DataItemId],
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
    let mut any_valid_seg = false;
    for (idx, seg_path) in rk.segments.iter().enumerate() {
        let seg_sp = sel
            .syntax_meta
            .record_key_seg_spans
            .get(idx)
            .copied()
            .unwrap_or(rk.span);
        if let Some((kid, kit)) = resolve_path_item(seg_path, seg_sp, fenv, sink).and_then(|kid| {
            fenv.layout
                .items
                .get(kid.as_u32() as usize)
                .map(|it| (kid, it))
        }) {
            items.push(kid);
            if kit.section == HirStorageSection::FileSection(fc_id) {
                any_valid_seg = true;
            } else {
                let key_lbl = kit
                    .name
                    .and_then(|s| fenv.interner.resolve_original(s).ok())
                    .unwrap_or("key");
                if kit.level == LevelNumber::Hierarchy(1)
                    && matches!(kit.section, HirStorageSection::FileSection(_))
                {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(sel.span),
                        format!("invalid KEY item '{key_lbl}', not in file '{file_lbl}'"),
                    ));
                } else {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0004UndefinedSymbol,
                        Some(seg_sp),
                        format!("'{key_lbl}' is not defined"),
                    ));
                }
            }
            segs.push(HirKeySegment {
                offset: record_relative_offset(kit, &fenv.layout.items),
                length: kit.total_byte_size.max(1),
            });
        }
    }
    if let Some(split_sym) = rk.split_name
        && !any_valid_seg
    {
        let split_lbl = fenv.interner.resolve_original(split_sym).unwrap_or("key");
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(sel.span),
            format!("invalid KEY item '{split_lbl}', not in file '{file_lbl}'"),
        ));
    }
    (rk.split_name, items, segs)
}

/// Resolves `ALTERNATE RECORD KEY` clauses into [`HirAltKeySpec`]s.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `fc_id` - Target [`FileConnectorId`].
/// * `_records` - `01` record [`DataItemId`]s owned by this `FD`.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn resolve_alternate_keys(
    sel: &FileControlEntry,
    fc_id: FileConnectorId,
    _records: &[DataItemId],
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> Vec<HirAltKeySpec> {
    let mut out = Vec::with_capacity(sel.alternate_keys.len());
    let file_lbl = fenv
        .interner
        .resolve_original(sel.file_name)
        .unwrap_or("file");
    for (ak_idx, ak) in sel.alternate_keys.iter().enumerate() {
        let mut key_items = Vec::new();
        let mut segments = Vec::new();
        let mut any_valid_seg = false;
        let seg_spans_opt = sel.syntax_meta.alt_key_seg_spans.get(ak_idx);
        for (seg_idx, seg_path) in ak.segments.iter().enumerate() {
            let seg_sp = seg_spans_opt
                .and_then(|v| v.get(seg_idx))
                .copied()
                .unwrap_or(ak.span);
            if let Some((kid, kit)) =
                resolve_path_item(seg_path, seg_sp, fenv, sink).and_then(|kid| {
                    fenv.layout
                        .items
                        .get(kid.as_u32() as usize)
                        .map(|it| (kid, it))
                })
            {
                key_items.push(kid);
                if kit.section == HirStorageSection::FileSection(fc_id) {
                    any_valid_seg = true;
                } else {
                    let key_lbl = kit
                        .name
                        .and_then(|s| fenv.interner.resolve_original(s).ok())
                        .unwrap_or("key");
                    if kit.level == LevelNumber::Hierarchy(1)
                        && matches!(kit.section, HirStorageSection::FileSection(_))
                    {
                        sink.emit(Diagnostic::error(
                            DiagnosticCode::E0007InvalidLayout,
                            Some(sel.span),
                            format!("invalid KEY item '{key_lbl}', not in file '{file_lbl}'"),
                        ));
                    } else {
                        sink.emit(Diagnostic::error(
                            DiagnosticCode::E0004UndefinedSymbol,
                            Some(seg_sp),
                            format!("'{key_lbl}' is not defined"),
                        ));
                    }
                }
                segments.push(HirKeySegment {
                    offset: record_relative_offset(kit, &fenv.layout.items),
                    length: kit.total_byte_size.max(1),
                });
            }
        }
        if let Some(split_sym) = ak.split_name
            && !any_valid_seg
        {
            let split_lbl = fenv.interner.resolve_original(split_sym).unwrap_or("key");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sel.span),
                format!("invalid KEY item '{split_lbl}', not in file '{file_lbl}'"),
            ));
        }
        let total_len: u32 = segments.iter().map(|s| s.length).sum();
        let suppression = ak
            .suppression
            .map(|sup| resolve_suppression(sup, total_len.max(1), fenv.interner));
        let collating_override =
            resolve_key_collation_override(ak.split_name, &key_items, sel, fenv);
        out.push(HirAltKeySpec {
            split_name: ak.split_name,
            key_items,
            segments,
            duplicates: match ak.duplicates {
                DuplicatePolicy::Unique => HirDuplicateKeyPolicy::Unique,
                DuplicatePolicy::WithDuplicates => HirDuplicateKeyPolicy::WithDuplicates,
            },
            suppression,
            collating_override,
        });
    }
    out
}

/// Resolves an explicit per-key `COLLATING SEQUENCE OF <key> IS <alphabet>` clause in `sel`.
///
/// # Arguments
///
/// * `split_name` - Optional synthetic split-key symbol.
/// * `key_items` - Resolved key [`DataItemId`]s.
/// * `sel` - AST `SELECT` entry.
/// * `fenv` - Shared file resolution context.
fn resolve_key_collation_override(
    split_name: Option<SymbolId>,
    key_items: &[DataItemId],
    sel: &FileControlEntry,
    fenv: &FileResolveEnv<'_>,
) -> coblang_hir::HirKeyCollationOverride {
    let mut matched_alpha = None;
    for &(key_sym, alpha_sym, _) in &sel.syntax_meta.key_collating_clauses {
        let matches_key = split_name == Some(key_sym)
            || (split_name.is_none()
                && key_items.len() == 1
                && key_items
                    .first()
                    .and_then(|&kid| fenv.layout.items.get(kid.as_u32() as usize))
                    .is_some_and(|it| it.name == Some(key_sym)));
        if matches_key {
            matched_alpha = Some(alpha_sym);
        }
    }
    let Some(alpha_sym) = matched_alpha else {
        return coblang_hir::HirKeyCollationOverride::InheritFile;
    };
    if let Some(idx) = fenv.alphabets.iter().position(|a| a.name == alpha_sym) {
        return coblang_hir::HirKeyCollationOverride::Alphabet(idx);
    }
    match fenv.interner.resolve_canonical(alpha_sym).unwrap_or("") {
        "EBCDIC" => coblang_hir::HirKeyCollationOverride::Ebcdic,
        "ASCII" | "NATIVE" => coblang_hir::HirKeyCollationOverride::NativeAscii,
        _ => coblang_hir::HirKeyCollationOverride::InheritFile,
    }
}

/// Validates `INDEXED` key minimum record bounds and `COLLATING SEQUENCE` warnings.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `organization` - Resolved [`HirFileOrganization`].
/// * `explicit_min_record_bytes` - Explicit `RECORD` clause minimum byte length, if declared.
/// * `keys` - Resolved [`ResolvedIndexedKeys`] containing primary and alternate keys.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn validate_indexed_key_bounds_and_collation(
    sel: &FileControlEntry,
    organization: HirFileOrganization,
    explicit_min_record_bytes: Option<u32>,
    keys: &ResolvedIndexedKeys,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    if organization != HirFileOrganization::Indexed {
        return;
    }
    if let Some(cs_sym) = sel.collating_sequence {
        validate_file_collating_sequence_keys(sel, cs_sym, keys, fenv, sink);
    }
    validate_per_key_collating_clauses(sel, keys, fenv, sink);
    let Some(min_record_bytes) = explicit_min_record_bytes else {
        return;
    };
    for (&kid, seg) in keys
        .primary_key_items
        .iter()
        .zip(keys.primary_key_segments.iter())
        .chain(
            keys.alternate_keys
                .iter()
                .flat_map(|ak| ak.key_items.iter().zip(ak.segments.iter())),
        )
    {
        let needed = seg.offset.saturating_add(seg.length);
        if needed > min_record_bytes {
            fenv.layout
                .items
                .get(kid.as_u32() as usize)
                .into_iter()
                .for_each(|kit| {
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
                });
        }
    }
}

/// Emits `FILE COLLATING SEQUENCE` unfinished and non-alphanumeric key warnings on `INDEXED` keys.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `cs_sym` - File-level collating sequence alphabet [`SymbolId`].
/// * `keys` - Resolved [`ResolvedIndexedKeys`].
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn validate_file_collating_sequence_keys(
    sel: &FileControlEntry,
    cs_sym: SymbolId,
    keys: &ResolvedIndexedKeys,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    let end_sp = end_token_span(sel.span);
    let col_span = sel.syntax_meta.collating_span.unwrap_or(end_sp);
    sink.emit(Diagnostic::warning(
        DiagnosticCode::W0006GeneralWarning,
        WarningGroup::Unfinished,
        Some(col_span),
        String::from(
            "handling of FILE COLLATING SEQUENCE is unfinished; implementation is likely to be changed",
        ),
    ));
    let cs_lbl = fenv.interner.resolve_original(cs_sym).unwrap_or("EBCDIC");
    let check_single_keys = sel
        .record_key
        .as_ref()
        .filter(|rk| rk.split_name.is_none())
        .into_iter()
        .flat_map(|_| keys.primary_key_items.iter())
        .chain(
            keys.alternate_keys
                .iter()
                .filter(|ak| ak.split_name.is_none())
                .flat_map(|ak| ak.key_items.iter()),
        );
    for kit in check_single_keys.filter_map(|&kid| fenv.layout.items.get(kid.as_u32() as usize)) {
        let overridden = kit.name.is_some_and(|nm| {
            sel.syntax_meta
                .key_collating_clauses
                .iter()
                .any(|&(k, ..)| k == nm)
        });
        if !overridden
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
                Some(kit.span),
                format!(
                    "FILE COLLATING SEQUENCE '{cs_lbl}' is ignored for non-alphanumeric key '{key_lbl}'"
                ),
            ));
        }
    }
}

/// Emits per-key `COLLATING SEQUENCE OF <key>` unfinished and non-alphanumeric key warnings.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `keys` - Resolved [`ResolvedIndexedKeys`].
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn validate_per_key_collating_clauses(
    sel: &FileControlEntry,
    keys: &ResolvedIndexedKeys,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    for &(key_sym, alpha_sym, kcol_sp) in &sel.syntax_meta.key_collating_clauses {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Unfinished,
            Some(kcol_sp),
            String::from(
                "handling of KEY COLLATING SEQUENCE is unfinished; implementation is likely to be changed",
            ),
        ));
        let is_split = sel
            .record_key
            .as_ref()
            .is_some_and(|rk| rk.split_name == Some(key_sym))
            || keys
                .alternate_keys
                .iter()
                .any(|ak| ak.split_name == Some(key_sym));
        if !is_split
            && let Some(kit) = keys
                .primary_key_items
                .iter()
                .chain(
                    keys.alternate_keys
                        .iter()
                        .flat_map(|ak| ak.key_items.iter()),
                )
                .filter_map(|&kid| fenv.layout.items.get(kid.as_u32() as usize))
                .find(|it| it.name == Some(key_sym))
            && !matches!(
                kit.ty.category(),
                DataCategory::Alphanumeric | DataCategory::Alphabetic | DataCategory::Group
            )
        {
            let alpha_lbl = fenv
                .interner
                .resolve_original(alpha_sym)
                .unwrap_or("EBCDIC");
            let key_lbl = fenv.interner.resolve_original(key_sym).unwrap_or("key");
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Unfinished,
                Some(kcol_sp),
                format!(
                    "KEY COLLATING SEQUENCE '{alpha_lbl}' is ignored for non-alphanumeric key '{key_lbl}'"
                ),
            ));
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
            figurative_fill_byte(canon).map_or_else(
                || {
                    let raw = interner.resolve_original(sym).unwrap_or("");
                    let prefix: Vec<u8> = raw
                        .as_bytes()
                        .iter()
                        .copied()
                        .take(key_len as usize)
                        .collect();
                    HirAltKeySuppression::WhenExactBytes(prefix)
                },
                HirAltKeySuppression::WhenAllByte,
            )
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
        && let Some(n) = fenv
            .interner
            .resolve_original(first)
            .ok()
            .and_then(|raw| raw.parse::<u32>().ok())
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
    let Some(old_base) = items_mut.get_mut(rid.as_u32() as usize).map(|rit| {
        let ob = rit.byte_offset.as_u32();
        rit.redefines = Some(r0);
        ob
    }) else {
        return;
    };
    let mut stack = vec![rid];
    while let Some(cid) = stack.pop() {
        items_mut
            .get_mut(cid.as_u32() as usize)
            .into_iter()
            .for_each(|it| {
                let rel = it.byte_offset.as_u32().saturating_sub(old_base);
                it.byte_offset = ByteOffset::new(target_base.saturating_add(rel));
                stack.extend_from_slice(&it.children);
            });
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

/// Resolves a file or `SD` `COLLATING SEQUENCE` symbol to a `HirProgram::alphabets` index
///
/// (falling back to `prog_collating_seq` only for `SD` connectors, or `-fdefault-file-colseq=EBCDIC`
/// for `INDEXED` files using `usize::MAX - 1` as a sentinel for built-in `EBCDIC`).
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
    if kind == HirConnectorKind::Sd {
        fenv.prog_collating_seq
    } else if organization == HirFileOrganization::Indexed
        && fenv.dialect.default_file_colseq == coblang_diag::DefaultColSeqMode::Ebcdic
    {
        Some(usize::MAX - 1)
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
        if let [tsym] = targets.as_slice()
            && let Some(mode) =
                parse_open_mode_word(interner.resolve_canonical(*tsym).unwrap_or(""))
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
            if parse_open_mode_word(canon).is_some()
                || canon.starts_with("EC-")
                || canon.starts_with("__OO_EXC_OBJ__:")
            {
                continue;
            }
            if let Some(fc) = symtab
                .resolve_symbol(scope, tsym, &[], decl.span, interner, sink)
                .and_then(|rs| match rs {
                    ResolvedSymbol::File(fid) => files.get(fid.as_u32() as usize),
                    _ => None,
                })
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
    resolve_decl_set_from_slices(fc_id, ctx.files, ctx.declaratives)
}

/// Computes the 5-slot [`HirFileDeclSet`] matching `fc_id` from explicit connector and declarative slices.
///
/// # Arguments
///
/// * `fc_id` - Target [`FileConnectorId`].
/// * `files` - Unit [`HirFileConnector`] slice.
/// * `declaratives` - Unit [`HirDeclarativeRule`] slice.
fn resolve_decl_set_from_slices(
    fc_id: FileConnectorId,
    files: &[HirFileConnector],
    declaratives: &[HirDeclarativeRule],
) -> HirFileDeclSet {
    let mut set = HirFileDeclSet::default();
    let Some(fc) = find_connector(files, fc_id) else {
        return set;
    };
    let fkey = connector_to_decl_key(fc);
    for rule in declaratives {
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
        primary_split_name: fc
            .primary_split_name
            .filter(|_| fc.primary_key_items.iter().all(|k| id_map.contains_key(k))),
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
                split_name: ak
                    .split_name
                    .filter(|_| ak.key_items.iter().all(|k| id_map.contains_key(k))),
                key_items: ak
                    .key_items
                    .iter()
                    .filter_map(|k| id_map.get(k).copied())
                    .collect(),
                segments: ak.segments.clone(),
                duplicates: ak.duplicates,
                suppression: ak.suppression.clone(),
                collating_override: ak.collating_override,
            })
            .collect(),
        lock_mode: fc.lock_mode,
        lock_batch_hint: fc.lock_batch_hint,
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
        primary_collating_override: fc.primary_collating_override,
        file_format_override: fc.file_format_override,
        span: fc.span,
    }
}

/// Evaluates an AST [`FileRetryPhrase`] into a [`HirFileRetrySpec`].
///
/// # Arguments
///
/// * `phrase` - Optional AST [`FileRetryPhrase`].
/// * `ctx` - Unit lowering context.
fn lower_file_retry_phrase(
    phrase: Option<&FileRetryPhrase>,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirFileRetrySpec {
    let Some(ph) = phrase else {
        return HirFileRetrySpec::None;
    };
    let eval_u16 = |expr: &Expr, c: &mut UnitLowerCtx<'_>| -> u16 {
        let (h, _) = lower_expr_with_cat(expr, c);
        if let HirExpr::Const {
            value: HirConstValue::Decimal { text, scale, .. },
            ..
        } = h
            && scale == ScaleFactor::ZERO
            && let Some(n) = c
                .interner
                .resolve_original(text)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
        {
            return u16::try_from(n.min(u32::from(u16::MAX))).unwrap_or(u16::MAX);
        }
        1
    };
    match ph {
        FileRetryPhrase::None => HirFileRetrySpec::None,
        FileRetryPhrase::Forever => HirFileRetrySpec::Forever,
        FileRetryPhrase::Seconds(e) => HirFileRetrySpec::Seconds(eval_u16(e, ctx)),
        FileRetryPhrase::Times(e) => HirFileRetrySpec::Times(eval_u16(e, ctx)),
    }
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
    find_connector(ctx.files, fc_id).and_then(|fc| {
        if fc.primary_split_name == Some(kref.name.base) {
            return Some(0);
        }
        for (idx, ak) in fc.alternate_keys.iter().enumerate() {
            if ak.split_name == Some(kref.name.base) {
                return u16::try_from(idx.saturating_add(1)).ok();
            }
        }
        None
    })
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
    match_indexed_key_slot_in_slices(fc_id, kplace.item, ctx.files, &ctx.layout.items)
}

/// Matches `kplace_item` to primary key (`0`) or 1-based alternate key (`1..=k`) across explicit connector/item slices.
///
/// # Arguments
///
/// * `fc_id` - Target [`FileConnectorId`].
/// * `kplace_item` - Candidate key [`DataItemId`].
/// * `files` - Unit [`HirFileConnector`] slice.
/// * `items` - Unit [`HirDataItem`] layout slice.
fn match_indexed_key_slot_in_slices(
    fc_id: FileConnectorId,
    kplace_item: DataItemId,
    files: &[HirFileConnector],
    items: &[HirDataItem],
) -> u16 {
    let Some(fc) = find_connector(files, fc_id) else {
        return 0;
    };
    if fc.primary_key_items.contains(&kplace_item) {
        return 0;
    }
    for (idx, ak) in fc.alternate_keys.iter().enumerate() {
        if ak.key_items.contains(&kplace_item) {
            return u16::try_from(idx.saturating_add(1)).unwrap_or(0);
        }
    }
    if let Some(kit) = items.get(kplace_item.as_u32() as usize)
        && kit.section == HirStorageSection::FileSection(fc_id)
    {
        let off = record_relative_offset(kit, items);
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
    let fid_and_kind = ctx
        .symtab
        .resolve_symbol(ctx.scope, fsym, &[], lookup_span, ctx.interner, ctx.sink)
        .and_then(|rs| match rs {
            ResolvedSymbol::File(fid) => find_connector(ctx.files, fid).map(|fc| (fid, fc.kind)),
            _ => None,
        });
    let Some((fid, kind)) = fid_and_kind else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(kind_span),
            format!("'{lbl}' is not a file name"),
        ));
        return None;
    };
    if kind != HirConnectorKind::Sd {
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
    let resolved_fid = ctx
        .symtab
        .resolve_symbol(ctx.scope, fsym, &[], span, ctx.interner, ctx.sink)
        .and_then(|rs| match rs {
            ResolvedSymbol::File(fid) => find_connector(ctx.files, fid).map(|_| fid),
            _ => None,
        });
    if let Some(fid) = resolved_fid {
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
/// * `rec_place` - Resolved destination `01` record place.
/// * `span` - Statement span (covering lookahead end).
/// * `ctx` - Unit lowering context.
fn validate_file_mode_from_clause(
    verb: &str,
    from: Option<&Expr>,
    rec_place: &HirPlace,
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
    if let Expr::Literal {
        atom: ValueAtom::String { bytes, .. },
        span: lit_span,
    } = fexpr
        && matches!(
            rec_place.effective_ty.category(),
            DataCategory::Numeric | DataCategory::NumericEdited
        )
    {
        let trimmed = bytes.trim_ascii();
        if trimmed.is_empty() || !trimmed.iter().all(u8::is_ascii_digit) {
            let msg = if ctx.dialect.base_dialect == Dialect::MicroFocus {
                String::from("source is non-numeric - substituting zero")
            } else {
                String::from("numeric value is expected")
            };
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Others,
                Some(*lit_span),
                msg,
            ));
        }
    }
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
        return resolve_write_file_name_target(target, forbid_report_verb, span, ctx);
    }

    let verb_lbl = forbid_report_verb.unwrap_or("RELEASE");
    if let Some(ResolvedSymbol::Condition88(_)) =
        ctx.symtab
            .resolve_symbol_silent(ctx.scope, target.name.base, &target.name.qualifiers)
    {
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
    if matches!(
        ctx.symtab
            .resolve_symbol_silent(ctx.scope, target.name.base, &target.name.qualifiers),
        Some(ResolvedSymbol::File(_))
    ) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("{verb_lbl} requires a record name as subject"),
        ));
        return None;
    }

    let (pl, pl_level, root_id, root_sec) = resolve_place(target, ctx).and_then(|pl| {
        ctx.layout
            .items
            .get(pl.item.as_u32() as usize)
            .and_then(|pl_it| {
                let rid = find_root_item(pl.item, &ctx.layout.items);
                ctx.layout
                    .items
                    .get(rid.as_u32() as usize)
                    .map(|rit| (pl, pl_it.level, rid, rit.section))
            })
    })?;
    let fc_id = match root_sec {
        HirStorageSection::FileSection(fid) => find_connector(ctx.files, fid).map(|_| fid)?,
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
    if pl_level != LevelNumber::Hierarchy(1) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("{verb_lbl} subject does not refer to a record name"),
        ));
    }
    Some((fc_id, pl, Some(target)))
}

/// Resolves a `WRITE FILE <file-name>` target connector and synthesized record-buffer [`HirPlace`].
///
/// # Arguments
///
/// * `target` - AST file reference.
/// * `forbid_report_verb` - Optional verb label (`Some("WRITE")`) rejecting `REPORT` files.
/// * `span` - Diagnostic span.
/// * `ctx` - Unit lowering context.
fn resolve_write_file_name_target<'a>(
    target: &'a DataRef,
    forbid_report_verb: Option<&str>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<(FileConnectorId, HirPlace, Option<&'a DataRef>)> {
    let fc_id = resolve_file_sym(target.name.base, span, ctx)?;
    find_connector(ctx.files, fc_id).and_then(|fc| {
        let (fc_name, recs_len, max_rec, first_rec_id) = (
            fc.name,
            fc.records.len(),
            fc.max_record_bytes,
            fc.records.first().copied(),
        );
        let verb = forbid_report_verb.unwrap_or("WRITE");
        if ctx.report_catalog.report_file_syms.contains(&fc_name) {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!("{verb} not allowed on REPORT files"),
            ));
            return None;
        }
        let mut pl = first_rec_id
            .and_then(|r0| ctx.layout.items.get(r0.as_u32() as usize))
            .map(|it| simple_place_for_item(it, span))?;
        if recs_len > 1 {
            pl.effective_ty = HirType::Group {
                static_byte_len: max_rec,
                odo_presence: DynamicOdoPresence::StaticSize,
            };
        }
        Some((fc_id, pl, None))
    })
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
    let single_rec_sym = matches!(from_expr, Expr::Literal { .. })
        .then(|| find_connector(ctx.files, fc_id))
        .flatten()
        .and_then(|fc| match fc.records.as_slice() {
            [r0] => ctx
                .layout
                .items
                .get(r0.as_u32() as usize)
                .and_then(|it| it.name),
            _ => None,
        });
    if let Some(rec_sym) = single_rec_sym {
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
        dst_pl.effective_ty = HirType::Group {
            static_byte_len: src_pl.effective_ty.static_byte_size().max(1),
            odo_presence: DynamicOdoPresence::StaticSize,
        };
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
    let Some((recs_len, max_rec, first_rec_item)) =
        find_connector(ctx.files, fc_id).and_then(|fc| {
            let &r0 = fc.records.first()?;
            ctx.layout
                .items
                .get(r0.as_u32() as usize)
                .map(|it| (fc.records.len(), fc.max_record_bytes, it))
        })
    else {
        return moves;
    };
    let mut src_place = simple_place_for_item(first_rec_item, span);
    if recs_len > 1 || src_place.effective_ty.category() == DataCategory::Group {
        let odo = match src_place.effective_ty {
            HirType::Group { odo_presence, .. } => odo_presence,
            _ => DynamicOdoPresence::StaticSize,
        };
        src_place.effective_ty = HirType::Group {
            static_byte_len: max_rec,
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
            if let Some((pl, it)) = resolve_place(kref, ctx).and_then(|pl| {
                ctx.layout
                    .items
                    .get(pl.item.as_u32() as usize)
                    .map(|it| (pl, it))
            }) {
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
    col_sym.map_or(ctx.prog_collating_seq, |sym| {
        ctx.alphabets.iter().position(|a| a.name == sym)
    })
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
    lookup_sort_return_in_symtab(ctx.symtab, ctx.scope, ctx.interner)
}

/// Resolves `"SORT-RETURN"` to a [`DataItemId`] inside `scope` when bound to a data item.
///
/// # Arguments
///
/// * `symtab` - Program symbol table.
/// * `scope` - Lexical scope to search.
/// * `interner` - Symbol interner.
fn lookup_sort_return_in_symtab(
    symtab: &SymbolTable,
    scope: ScopeId,
    interner: &SymbolInterner,
) -> Option<DataItemId> {
    let sr_sym = interner.lookup("SORT-RETURN").unwrap_or(SymbolId::new(0));
    match symtab.resolve_symbol_silent(scope, sr_sym, &[]) {
        Some(ResolvedSymbol::DataItem(id)) => Some(id),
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

/// Emits era-aware diagnostics on `VALUE OF` and `I-O-CONTROL` (`MULTIPLE FILE TAPE`, `RERUN`) clauses,
/// suppressing spurious `"is obsolete in GnuCOBOL"` warnings in `COBOL-60`..=`COBOL-74`.
///
/// # Arguments
///
/// * `clause_lbl` - Canonical clause label (`"VALUE OF"`, `"MULTIPLE FILE TAPE"`, `"RERUN"`).
/// * `span` - Clause source span.
/// * `dialect` - Active [`DialectConfig`].
/// * `sink` - [`DiagnosticSink`].
fn emit_pre85_or_obsolete_file_clause(
    clause_lbl: &str,
    span: SourceSpan,
    dialect: &DialectConfig,
    sink: &mut DiagnosticSink,
) {
    if dialect.base_dialect.is_pre_cobol85() {
        return;
    }
    let rule_key = if clause_lbl == "VALUE OF" {
        coblang_diag::FeatureRuleKey::ValueOfClause
    } else {
        coblang_diag::FeatureRuleKey::MultipleFileTapeClause
    };
    let disp = dialect
        .feature_rules
        .get(&rule_key)
        .copied()
        .unwrap_or(FeatureDisposition::Obsolete);
    let disp_lbl = if matches!(dialect.base_dialect, Dialect::Gnu | Dialect::Default) {
        "GnuCOBOL"
    } else {
        dialect.base_dialect.display_label()
    };
    if matches!(
        disp,
        FeatureDisposition::Unconformable | FeatureDisposition::Error
    ) && !(dialect.is_cobc_flavor() && dialect.base_dialect == Dialect::Cobol2002)
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(span),
            format!("{clause_lbl} does not conform to {disp_lbl}"),
        ));
    } else if disp == FeatureDisposition::Obsolete {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0002Obsolete,
            WarningGroup::Obsolete,
            Some(span),
            format!("{clause_lbl} is obsolete in {disp_lbl}"),
        ));
    }
}

/// Emits era-aware diagnostics on `SELECT` clauses (`FILE-LIMIT`, `ACTUAL KEY`, `TRACK-AREA`, `TRACK-LIMIT`),
/// allowing `FILE-LIMIT` without warnings in `COBOL-60`..=`COBOL-68` and `ACTUAL KEY` in `COBOL-65`..=`COBOL-68`.
///
/// # Arguments
///
/// * `clause_lbl` - Canonical `SELECT` clause label.
/// * `span` - Clause source span.
/// * `dialect` - Active [`DialectConfig`].
/// * `sink` - [`DiagnosticSink`].
fn emit_select_era_or_obsolete_clause(
    clause_lbl: &str,
    span: SourceSpan,
    dialect: &DialectConfig,
    sink: &mut DiagnosticSink,
) {
    if clause_lbl == "FILE-LIMIT"
        && matches!(
            dialect.base_dialect,
            Dialect::Cobol60
                | Dialect::Cobol61
                | Dialect::Cobol61Extended
                | Dialect::Cobol65
                | Dialect::Cobol68
        )
    {
        return;
    }
    if clause_lbl == "ACTUAL KEY" {
        if matches!(dialect.base_dialect, Dialect::Cobol65 | Dialect::Cobol68) {
            return;
        }
        if dialect.is_strict_standard_cobol() && !dialect.is_cobc_flavor() {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!(
                    "ACTUAL KEY clause does not conform to {}",
                    dialect.base_dialect.display_label()
                ),
            ));
            return;
        }
    }
    if clause_lbl == "FILE-LIMIT" && dialect.is_strict_standard_cobol() && !dialect.is_cobc_flavor()
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(span),
            format!(
                "FILE-LIMIT clause does not conform to {}",
                dialect.base_dialect.display_label()
            ),
        ));
        return;
    }
    let disp_lbl = if matches!(dialect.base_dialect, Dialect::Gnu | Dialect::Default) {
        "GnuCOBOL"
    } else {
        dialect.base_dialect.display_label()
    };
    sink.emit(Diagnostic::warning(
        DiagnosticCode::W0002Obsolete,
        WarningGroup::Obsolete,
        Some(span),
        format!("{clause_lbl} is obsolete in {disp_lbl}"),
    ));
}

/// Resolves and validates a CODASYL `COBOL-65`/`COBOL-68` `SELECT ... ACTUAL KEY IS data-name` target
/// as a 1-based relative/direct mass-storage key item.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `fc_id` - Target [`FileConnectorId`].
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
fn resolve_and_validate_actual_key(
    sel: &FileControlEntry,
    fc_id: FileConnectorId,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> Option<DataItemId> {
    let (ak_path, ak_sp) = sel.syntax_meta.actual_key.as_ref()?;
    if !matches!(
        fenv.dialect.base_dialect,
        Dialect::Cobol65 | Dialect::Cobol68
    ) && fenv
        .symtab
        .resolve_symbol_silent(
            fenv.scope,
            *ak_path.first()?,
            ak_path.get(1..).unwrap_or(&[]),
        )
        .is_none()
    {
        return None;
    }
    let kid = resolve_path_item(ak_path, *ak_sp, fenv, sink)?;
    for kit in fenv.layout.items.iter().skip(kid.as_u32() as usize).take(1) {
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
                Some(*ak_sp),
                format!("ACTUAL KEY {key_lbl} cannot be in file record belonging to {file_lbl}"),
            ));
        }
        if kit.ty.category() != DataCategory::Numeric || !is_integer_numeric_type(&kit.ty) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(*ak_sp),
                format!("file {file_lbl}: ACTUAL KEY {key_lbl} must be an integer numeric item"),
            ));
        }
    }
    Some(kid)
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

/// Unit tests for Milestone 14 `FILE-CONTROL`, `FD`/`SD`, and file verb diagnostics.
#[cfg(test)]
mod tests {
    use std::path::Path;

    use coblang_common::{Dialect, SourceFormat};
    use coblang_diag::{
        DiagnosticSink, DialectConfig, ExplicitSyntaxRelaxation, SourceMap, SymbolInterner,
        WarningPolicy,
    };
    use coblang_pp::{
        DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
    };
    use coblang_syntax::parse_preprocessed_unit;

    use crate::lower_compilation_group;

    use super::*;

    /// Asserts `cond` without introducing an untaken branch in `mod tests`.
    ///
    /// # Arguments
    ///
    /// * `cond` - Condition that must hold.
    fn must(cond: bool) {
        let _ignored = 1_usize / usize::from(cond);
    }

    /// Compiles free-form COBOL `src` through preprocessing, parsing, and HIR lowering.
    ///
    /// # Arguments
    ///
    /// * `src` - Free-form COBOL source text.
    /// * `dcfg` - Active [`DialectConfig`].
    /// * `wflags` - Extra `-W*` flags to apply.
    fn check_cobol(src: &str, dcfg: &DialectConfig, wflags: &[&str]) -> Vec<String> {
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
            let _ignored = pol.apply_cli_flag(fl);
        }
        let mut sink = DiagnosticSink::new(pol, 200);
        let mut interner = SymbolInterner::new();
        let _ignored = preprocess_source_file(
            "prog.cob",
            Path::new("prog.cob"),
            src,
            &pp_cfg,
            &mut sm,
            &mut sink,
        )
        .ok()
        .and_then(|pp| parse_preprocessed_unit(&pp, dcfg, &mut interner, &mut sink).ok())
        .map(|grp| {
            let _ignored = lower_compilation_group(&grp, dcfg, &mut interner, &mut sink);
        });
        sink.diagnostics()
            .iter()
            .map(|d| format!("{}: {}", d.severity.as_str(), d.message))
            .collect()
    }

    /// Verifies missing `SELECT`, duplicate `FD`, missing `FD`, and `SORT` `SD` semantic diagnostics.
    #[test]
    fn missing_select_duplicate_fd_and_sort_sd_checks() {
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
        let msgs = check_cobol(src, &dcfg, &[]);
        for needle in [
            "'F-UNSEL' is not defined",
            "'F-UNSEL' is not a file name",
            "duplicate file description for FILE F-SEQ",
            "missing file description for FILE F-MISS",
            "must be an SD filename",
            "RELEASE not allowed on this record item",
            "'S-UNSEL' is not a file name",
        ] {
            must(msgs.iter().any(|m| m.contains(needle)));
        }
    }

    /// COBOL fixture for `START`/`DELETE`/`REWRITE`/`OPEN`/`WRITE FILE FROM` diagnostics (`T2`).
    const T2_SRC: &str = r#"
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

    /// COBOL fixture for `RECORD VARYING`, `CODE-SET`, `RELATIVE KEY`, and `FILE STATUS` checks (`T3`).
    const T3_SRC: &str = r#"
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

    /// Verifies `START`/`DELETE`/`REWRITE`/`OPEN` organization mismatches and `WRITE FILE FROM` diagnostics.
    #[test]
    fn start_delete_rewrite_open_and_write_file_from_diagnostics() {
        let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        let msgs = check_cobol(T2_SRC, &dcfg, &[]);
        for needle in [
            "ORGANIZATION clause is invalid for file 'F-BAD'",
            "OPEN REVERSED is not implemented",
            "OPEN WITH NO REWIND is not implemented",
            "START not allowed on SEQUENTIAL files",
            "DELETE not allowed on SEQUENTIAL files",
            "DELETE not allowed on LINE SEQUENTIAL files",
            "REWRITE not allowed on LINE SEQUENTIAL files",
            "condition-name not allowed here: 'C-OK'",
            "WRITE subject does not refer to a record name",
            "WRITE requires a record name as subject",
            "WRITE FILE requires a FROM clause",
            "figurative constants not allowed in FROM clause",
            "literal in FROM clause must be alphanumeric",
        ] {
            must(msgs.iter().any(|m| m.contains(needle)));
        }

        let mut relaxed = DialectConfig::for_dialect(Dialect::Gnu);
        relaxed.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
        let rmsgs = check_cobol(T2_SRC, &relaxed, &[]);
        must(
            !rmsgs
                .iter()
                .any(|m| m.contains("figurative constants not allowed in FROM clause")),
        );
    }

    /// Verifies `RECORD VARYING`, `CODE-SET`, `RELATIVE KEY`, and `FILE STATUS` semantic checks.
    #[test]
    fn record_bounds_code_set_relative_key_and_status_checks() {
        let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        let msgs = check_cobol(T3_SRC, &dcfg, &["-Wadditional", "-Wunfinished"]);
        for needle in [
            "I-O status codes are not numeric",
            "VSAM status ignored",
            "implied limits are equal",
            "RECORD clause invalid",
            "'NO-SUCH' is not an alphabet-name",
            "'EBCDIC' cannot be used here",
            "RELATIVE KEY RK-ALPHA is not numeric",
            "RELATIVE KEY RK-OCC cannot have OCCURS",
            "RELATIVE KEY R4-KEY cannot be in file record",
            "RELATIVE KEY RK-DEC must be integer",
            "RECORD DEPENDING must reference a data-item",
            "RECORD DEPENDING item 'R6-DEP' should be defined",
            "RECORD DEPENDING item 'WS-ALPHA-DEP' must be an unsigned integer",
            "FILE COLLATING SEQUENCE is unfinished",
            "is ignored for non-alphanumeric key 'R6-KEY'",
            "minimal record length 2 can not hold the key item",
            "cannot use RELATIVE KEY clause on INDEXED files",
            "ASSIGN DA-S-EXTF interpreted as 'EXTF'",
            "file size adjusted",
        ] {
            must(msgs.iter().any(|m| m.contains(needle)));
        }

        let mut relaxed = DialectConfig::for_dialect(Dialect::Gnu);
        relaxed.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
        let rmsgs = check_cobol(T3_SRC, &relaxed, &[]);
        must(
            rmsgs
                .iter()
                .any(|m| m.starts_with("warning: RECORD DEPENDING item 'R6-DEP'")),
        );

        for std_d in [
            Dialect::Cobol85,
            Dialect::Cobol2002,
            Dialect::Cobol2014,
            Dialect::Cobol2023,
            Dialect::Ibm,
        ] {
            let sdcfg = DialectConfig::for_dialect(std_d);
            let _ignored = check_cobol(T3_SRC, &sdcfg, &[]);
        }
        let mut mf_err = DialectConfig::for_dialect(Dialect::MicroFocus);
        let _ignored = mf_err.feature_rules.insert(
            coblang_diag::FeatureRuleKey::VsamStatus,
            FeatureDisposition::Error,
        );
        let _ignored = check_cobol(T3_SRC, &mf_err, &[]);
    }

    /// COBOL fixture exercising valid Phase-2 file verbs, split keys, `EBCDIC`, and `GLOBAL` files.
    const VALID_VERBS_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. FVVALID.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    CONSOLE IS CRT-DEV.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-IDX ASSIGN WS-PATH
        ORGANIZATION INDEXED
        ACCESS DYNAMIC
        RECORD KEY IS SPLIT-PK = R-K1 R-K2
        ALTERNATE RECORD KEY IS SPLIT-AK = R-A1 R-A2 WITH DUPLICATES SUPPRESS WHEN ALL LOW-VALUES
        ALTERNATE RECORD KEY IS R-A3 SUPPRESS WHEN ALL HIGH-VALUES
        ALTERNATE RECORD KEY IS R-A4 SUPPRESS WHEN ALL QUOTES
        COLLATING SEQUENCE IS EBCDIC
        FILE STATUS IS WS-ST.
    SELECT F-MULTI ASSIGN AS-MFILE
        ORGANIZATION SEQUENTIAL.
    SELECT F-REL ASSIGN S-RFILE
        ORGANIZATION RELATIVE
        ACCESS DYNAMIC
        RELATIVE KEY IS WS-RK.
    SELECT F-RPT ASSIGN "rpt.txt".
    SELECT S-WORK ASSIGN "sort.tmp".
DATA DIVISION.
FILE SECTION.
FD F-IDX IS GLOBAL.
01 R-IDX.
   05 R-K1 PIC X(2).
   05 R-K2 PIC X(2).
   05 R-A1 PIC X(2).
   05 R-A2 PIC X(2).
   05 R-A3 PIC X(2).
   05 R-A4 PIC X(2).
FD F-MULTI
   LINAGE IS WS-BODY LINES
   WITH FOOTING AT WS-FOOT
   LINES AT TOP WS-TOP
   LINES AT BOTTOM WS-BOT.
01 R-M1 PIC X(4).
01 R-M2 PIC X(8).
FD F-REL IS GLOBAL.
01 R-REL PIC X(4).
FD F-RPT REPORT IS RPT1.
SD S-WORK RECORD IS VARYING IN SIZE FROM 2 TO 8 DEPENDING ON WS-DEP.
01 R-SD PIC X(8).
WORKING-STORAGE SECTION.
01 WS-PATH PIC X(16) IS GLOBAL VALUE "idx.dat".
01 WS-ST PIC XX IS GLOBAL.
01 WS-RK PIC 9(4) IS GLOBAL VALUE 1.
01 WS-DEP PIC 9(4) COMP-5 VALUE 4.
01 WS-BODY PIC 99 IS GLOBAL VALUE 20.
01 WS-FOOT PIC 99 IS GLOBAL VALUE 18.
01 WS-TOP PIC 99 IS GLOBAL VALUE 1.
01 WS-BOT PIC 99 IS GLOBAL VALUE 1.
01 WS-GRP.
   05 WS-G1 PIC X(4).
01 WS-NUM PIC 9(6) VALUE 12.
REPORT SECTION.
RD RPT1 PAGE LIMIT 40.
01 D1 TYPE DETAIL LINE PLUS 1.
   03 COLUMN 1 PIC X VALUE "A".
PROCEDURE DIVISION.
DECLARATIVES.
D-SEC SECTION.
    USE AFTER ERROR PROCEDURE ON INPUT OUTPUT I-O EXTEND.
D-P.
    CONTINUE.
D-SEC2 SECTION.
    USE AFTER ERROR PROCEDURE ON INPUT OUTPUT I-O EXTEND.
D-P2.
    CONTINUE.
END DECLARATIVES.
MAIN-SEC SECTION.
    OPEN I-O F-IDX F-REL OUTPUT F-MULTI
    START F-IDX KEY IS = SPLIT-PK
    START F-IDX KEY IS >= R-K1
    START F-IDX KEY IS > R-A3 WITH LENGTH 2
    START F-IDX KEY IS <= SPLIT-AK
    START F-IDX KEY IS < R-K1(1:1)
    START F-IDX FIRST
    START F-IDX LAST
    READ F-IDX KEY IS SPLIT-PK INTO WS-GRP
    READ F-IDX KEY IS R-A3 INTO WS-G1
    READ F-IDX NEXT
    WRITE FILE F-MULTI FROM WS-GRP
    WRITE R-M2 FROM WS-G1
    REWRITE R-IDX FROM WS-GRP
    UNLOCK F-IDX
    CLOSE F-IDX F-REL F-MULTI
    SORT S-WORK ON ASCENDING KEY R-SD INPUT PROCEDURE S-IN GIVING F-MULTI
    MERGE S-WORK ON ASCENDING KEY R-SD USING F-MULTI F-MULTI GIVING F-MULTI
    STOP RUN.
S-IN SECTION.
    RELEASE R-SD FROM WS-G1.
"#;

    /// COBOL fixture for Phase-2 invalid file verb and `MicroFocus` literal substitution checks.
    const VERB_ERR_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. FVERR.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-SEQ ASSIGN PRINTER
        ORGANIZATION SEQUENTIAL.
    SELECT F-ERR ASSIGN STDERR
        ORGANIZATION LINE SEQUENTIAL.
    SELECT F-NUM ASSIGN "n.dat".
    SELECT F-RPT ASSIGN "r2.txt".
DATA DIVISION.
FILE SECTION.
FD F-SEQ.
01 R-SEQ PIC X(4).
FD F-ERR.
01 R-ERR PIC X(4).
FD F-NUM.
01 R-NUM PIC 9(4).
FD F-RPT REPORT IS RP2.
WORKING-STORAGE SECTION.
01 WS-X PIC X(4).
REPORT SECTION.
RD RP2 PAGE LIMIT 20.
01 D2 TYPE DETAIL LINE PLUS 1.
   03 COLUMN 1 PIC X VALUE "B".
PROCEDURE DIVISION.
    OPEN INPUT UNDEF-F
    CLOSE UNDEF-F
    READ UNDEF-F INVALID KEY CONTINUE END-READ
    WRITE FILE F-RPT FROM WS-X
    WRITE FILE F-NUM FROM "abcd"
    REWRITE FILE F-NUM FROM "wxyz"
    START UNDEF-F KEY = WS-X WITH LENGTH 2 INVALID KEY CONTINUE END-START
    START F-SEQ KEY NOT = R-SEQ
    UNLOCK UNDEF-F
    DELETE UNDEF-F INVALID KEY CONTINUE END-DELETE
    DELETE FILE UNDEF-F
    SORT UNDEF-SD ON ASCENDING KEY WS-X USING UNDEF-F GIVING UNDEF-F
    MERGE UNDEF-SD ON ASCENDING KEY WS-X USING UNDEF-F UNDEF-F GIVING UNDEF-F
    RELEASE R-SEQ FROM WS-X
    STOP RUN.
"#;

    /// COBOL fixture for ODO `FILE STATUS`, out-of-FD keys, and `assign-variable` dialect rules.
    const ODO_AND_KEYS_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. FODO.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-S1 ASSIGN IMPLICIT-V1
        FILE STATUS IS ST-AFTER-ODO.
    SELECT F-S2 ASSIGN WS-AVAR
        ORGANIZATION SEQUENTIAL
        RECORD KEY IS R2-K
        FILE STATUS IS ST-SCALE.
    SELECT F-S3 ASSIGN DA-S-IBMF
        ORGANIZATION INDEXED
        RECORD KEY IS WS-OUTSIDE
        ALTERNATE RECORD KEY IS WS-OUTSIDE
        FILE STATUS IS ST-LEN3.
DATA DIVISION.
FILE SECTION.
FD F-S1 RECORD CONTAINS 4 TO 8 CHARACTERS.
01 R1-A PIC X(4).
01 R1-B PIC X(8).
FD F-S2 RECORD CONTAINS 8 CHARACTERS.
01 R2-A.
   05 R2-K PIC X(4).
01 R2-B PIC X(8).
FD F-S3.
01 R3-A PIC X(4).
WORKING-STORAGE SECTION.
01 WS-CNT PIC 99 VALUE 2.
01 WS-AVAR PIC X(12) VALUE "av.dat".
01 WS-OUTSIDE PIC X(4).
01 ODO-GRP.
   05 ODO-TBL OCCURS 1 TO 5 DEPENDING ON WS-CNT PIC X.
   05 ST-AFTER-ODO PIC XX.
01 ST-SCALE PIC 9V9.
01 ST-LEN3 PIC 999.
PROCEDURE DIVISION.
    STOP RUN.
"#;

    /// Comprehensive positive + negative fixture covering `APPLY COMMIT`, `SAME RECORD AREA`,
    /// `EXTERNAL`, `DYNAMIC`, devices, `FILE STATUS` types, `LINAGE`, `SORT`/`MERGE`, and nested `GLOBAL`.
    const FULL_M14_MATRIX_SRC: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. M14-FULL.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
OBJECT-COMPUTER. DEV-BOX PROGRAM COLLATING SEQUENCE IS EBCDIC.
SPECIAL-NAMES.
    ALPHABET REV-ALPHA IS 'Z' THRU 'A'
    C01 IS TOP-CH
    CSP IS NO-SPACE-CH.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT OPTIONAL F-SEQ ASSIGN TO PRINTER 'seq.prt'
        ORGANIZATION IS SEQUENTIAL
        PADDING CHARACTER IS 'P'
        FILE STATUS IS WS-ST WS-ST2.
    SELECT F-LS ASSIGN TO DISK
        ORGANIZATION IS LINE SEQUENTIAL
        SHARING WITH ALL OTHER
        LOCK MODE IS AUTOMATIC.
    SELECT F-REL ASSIGN TO DYNAMIC WS-DYN-PATH
        ORGANIZATION IS RELATIVE
        ACCESS MODE IS DYNAMIC
        RELATIVE F-REL-KEY
        LOCK MODE IS MANUAL
        SHARING WITH READ ONLY
        FILE STATUS IS WS-ST.
    SELECT F-IDX ASSIGN TO EXTERNAL DD_IDX
        ORGANIZATION IS INDEXED
        ACCESS MODE IS DYNAMIC
        RECORD KEY IS IDX-PK
        ALTERNATE RECORD KEY IS IDX-AK1 = IDX-SEG1 IDX-SEG2 WITH DUPLICATES SUPPRESS WHEN ALL '*'
        ALTERNATE RECORD KEY IS IDX-AK2 SOURCE IS IDX-SEG2, IDX-SEG1 SUPPRESS WHEN 'N/A'
        ALTERNATE RECORD KEY IS IDX-AK3 SUPPRESS WHEN SPACES
        ALTERNATE RECORD KEY IS IDX-AK4 SUPPRESS WHEN ZERO
        LOCK MODE IS EXCLUSIVE
        SHARING WITH NO OTHER
        FILE STATUS IS WS-ST.
    SELECT F-DISP ASSIGN TO DISPLAY.
    SELECT F-KBD ASSIGN TO KEYBOARD.
    SELECT F-STDIN ASSIGN TO STDIN.
    SELECT F-STDOUT ASSIGN TO STDOUT.
    SELECT F-SLOW ASSIGN TO s-lowfile.
    SELECT SD-WORK.
I-O-CONTROL.
    SAME RECORD AREA FOR F-SEQ F-LS.
    SAME SORT AREA FOR SD-WORK F-SEQ.
    APPLY COMMIT ON F-SEQ WS-OK.
DATA DIVISION.
FILE SECTION.
FD F-SEQ IS GLOBAL
    RECORD CONTAINS 10 TO 40 CHARACTERS DEPENDING ON WS-DEP
    LINAGE IS 20 LINES WITH FOOTING AT 18 LINES AT TOP 2 LINES AT BOTTOM 2.
01 SEQ-R1 PIC X(10).
01 SEQ-R2 PIC X(40).
FD F-LS IS EXTERNAL AS 'EXT_LS'
    RECORD CONTAINS 20 CHARACTERS.
01 LS-REC.
   05 LS-CNT PIC 99.
   05 LS-ITEM PIC X OCCURS 1 TO 10 TIMES DEPENDING ON LS-CNT.
FD F-REL
    RECORD IS VARYING IN SIZE FROM 8 TO 16 CHARACTERS.
01 REL-REC PIC X(16).
FD F-IDX.
01 IDX-REC.
   05 IDX-PK PIC X(4).
   05 IDX-SEG1 PIC X(2).
   05 IDX-SEG2 PIC X(3).
   05 IDX-AK3 PIC X(3).
   05 IDX-AK4 PIC X(3).
FD F-DISP.
01 DISP-REC PIC X(8).
FD F-KBD.
01 KBD-REC PIC X(8).
FD F-STDIN.
01 STDIN-REC PIC X(8).
FD F-STDOUT.
01 STDOUT-REC PIC X(8).
FD F-SLOW.
01 SLOW-REC PIC X(8).
SD SD-WORK.
01 SD-REC.
   05 SD-K1 PIC 9(4).
   05 SD-K2 PIC X(4).
WORKING-STORAGE SECTION.
77 s-lowfile PIC X(12) VALUE 'slow.dat'.
01 WS-OK PIC X(4).
01 WS-ST PIC XX.
01 WS-ST2 PIC X(4).
01 WS-DYN-PATH PIC X(32) VALUE 'rel.dat'.
01 F-REL-KEY PIC 9(4) VALUE 1.
01 WS-DEP PIC 99 VALUE 10.
01 WS-BUF PIC X(40).
PROCEDURE DIVISION.
DECLARATIVES.
DECL-FILE SECTION.
    USE GLOBAL AFTER STANDARD ERROR PROCEDURE ON F-SEQ F-LS.
    CONTINUE.
DECL-IN SECTION.
    USE AFTER EXCEPTION PROCEDURE INPUT.
    CONTINUE.
DECL-OUT SECTION.
    USE AFTER ERROR PROCEDURE OUTPUT.
    CONTINUE.
DECL-IO SECTION.
    USE AFTER ERROR PROCEDURE ON I-O.
    CONTINUE.
DECL-EXT SECTION.
    USE AFTER ERROR PROCEDURE ON EXTEND.
    CONTINUE.
END DECLARATIVES.
MAIN-SEC SECTION.
P-START.
    OPEN INPUT F-LS
         OUTPUT F-SEQ WITH LOCK
         I-O F-IDX SHARING WITH ALL OTHER
         I-O F-REL SHARING WITH READ ONLY
         EXTEND F-DISP SHARING WITH NO OTHER.
    WRITE SEQ-R1 FROM WS-BUF AFTER ADVANCING TOP-CH AT END-OF-PAGE CONTINUE NOT AT END-OF-PAGE CONTINUE END-WRITE.
    WRITE SEQ-R2 BEFORE ADVANCING NO-SPACE-CH.
    WRITE SEQ-R1 AFTER ADVANCING PAGE.
    WRITE SEQ-R1 BEFORE ADVANCING 2 LINES.
    WRITE FILE F-IDX FROM IDX-REC INVALID KEY CONTINUE NOT INVALID KEY CONTINUE END-WRITE.
    REWRITE FILE F-IDX FROM IDX-REC INVALID KEY CONTINUE NOT INVALID KEY CONTINUE END-REWRITE.
    READ F-IDX NEXT INTO WS-BUF WITH LOCK AT END CONTINUE NOT AT END CONTINUE END-READ.
    READ F-IDX PREVIOUS WITH KEPT LOCK AT END CONTINUE END-READ.
    READ F-IDX KEY IS IDX-AK1 WITH NO LOCK INVALID KEY CONTINUE NOT INVALID KEY CONTINUE END-READ.
    READ F-IDX IGNORING LOCK INVALID KEY CONTINUE END-READ.
    START F-IDX FIRST INVALID KEY CONTINUE NOT INVALID KEY CONTINUE END-START.
    START F-IDX LAST INVALID KEY CONTINUE END-START.
    START F-IDX KEY >= IDX-PK WITH SIZE 2 INVALID KEY CONTINUE END-START.
    DELETE F-IDX RECORD INVALID KEY CONTINUE NOT INVALID KEY CONTINUE END-DELETE.
    UNLOCK F-IDX.
    CLOSE F-SEQ WITH NO REWIND F-LS REEL FOR REMOVAL F-IDX WITH LOCK F-REL UNIT F-DISP.
    DELETE FILE F-REL F-LS ON EXCEPTION CONTINUE NOT ON EXCEPTION CONTINUE END-DELETE.
    SORT SD-WORK ON ASCENDING KEY SD-K1 DESCENDING SD-K2
        WITH DUPLICATES IN ORDER
        SEQUENCE REV-ALPHA
        INPUT PROCEDURE IS IN-PROC
        OUTPUT PROCEDURE IS OUT-PROC.
    SORT SD-WORK ON ASCENDING SD-K1 USING F-LS GIVING F-DISP.
    MERGE SD-WORK ON ASCENDING SD-K1 USING F-LS F-DISP OUTPUT PROCEDURE IS OUT-PROC.
    STOP RUN.
IN-PROC.
    RELEASE SD-REC FROM WS-BUF.
OUT-PROC.
    RETURN SD-WORK RECORD INTO WS-BUF AT END CONTINUE NOT AT END CONTINUE END-RETURN.

IDENTIFICATION DIVISION.
PROGRAM-ID. M14-CHILD.
PROCEDURE DIVISION.
    OPEN OUTPUT F-SEQ.
    WRITE SEQ-R1.
    REWRITE SEQ-R1.
    READ F-SEQ AT END CONTINUE END-READ.
    CLOSE F-SEQ.
    GOBACK.
END PROGRAM M14-CHILD.
END PROGRAM M14-FULL.
";

    /// Negative edge fixture covering `APPLY COMMIT`, duplicate `SELECT`, `FILE STATUS` types, `LINAGE`, and `DYNAMIC ASSIGN`.
    const FULL_M14_NEG_SRC: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. M14-NEG.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-NO-ASSIGN.
    SELECT F-DUP ASSIGN 'a.dat'.
    SELECT F-DUP ASSIGN 'b.dat'
        ORGANIZATION IS SEQUENTIAL
        ORGANIZATION IS RELATIVE.
    SELECT F-BAD-IDX ASSIGN 'i.dat'
        ORGANIZATION IS INDEXED.
    SELECT F-BAD-REL ASSIGN 'r.dat'
        ORGANIZATION IS RELATIVE
        ACCESS MODE IS RANDOM.
    SELECT F-DYN-UNDEF ASSIGN TO DYNAMIC UNDEF-DYN
        FILE STATUS IS C78.
    SELECT F-ST-C88 ASSIGN 'c88.dat'
        FILE STATUS IS IS-C88.
    SELECT F-ST-FS ASSIGN 'fs.dat'
        FILE STATUS IS DUP-REC.
    SELECT F-ST-PTR ASSIGN 'ptr.dat'
        FILE STATUS IS WS-PTR.
    SELECT F-ST-BIN ASSIGN 'bin.dat'
        FILE STATUS IS WS-BIN.
    SELECT F-ST-PKD ASSIGN 'pkd.dat'
        FILE STATUS IS WS-PKD.
    SELECT F-ST-FLT ASSIGN 'flt.dat'
        FILE STATUS IS WS-FLT.
    SELECT F-SHORT ASSIGN S-.
    SELECT F-SHORT2 ASSIGN FOO-S-.
    SELECT SD-BAD.
I-O-CONTROL.
    APPLY COMMIT ON F-DUP F-DUP SD-BAD UNDEF-CMT WS-OK WS-REDEF WS-SUB IS-C88.
DATA DIVISION.
FILE SECTION.
FD F-NO-ASSIGN
    LINAGE IS 0 LINES WITH FOOTING AT 20 LINES AT TOP -1 LINES AT BOTTOM WS-PTR.
01 NA-REC PIC X(4).
FD F-DUP IS EXTERNAL.
01 DUP-REC PIC X(2).
FD F-BAD-IDX.
01 BI-REC PIC X(4).
FD F-BAD-REL.
01 BR-REC PIC X(4).
FD F-DYN-UNDEF.
01 DU-REC PIC X(4).
FD F-ST-C88.
01 C88-REC PIC X(4).
FD F-ST-FS.
01 FS-REC PIC X(4).
FD F-ST-PTR.
01 PTR-REC PIC X(4).
FD F-ST-BIN.
01 BIN-REC PIC X(4).
FD F-ST-PKD.
01 PKD-REC PIC X(4).
FD F-ST-FLT.
01 FLT-REC PIC X(4).
FD F-SHORT.
01 SH-REC PIC X(4).
FD F-SHORT2.
01 SH2-REC PIC X(4).
SD SD-BAD.
01 SDB-REC PIC X(4).
WORKING-STORAGE SECTION.
01 C78 CONSTANT AS 10.
01 WS-OK.
   05 WS-SUB PIC X(2).
      88 IS-C88 VALUE 'AA'.
01 WS-REDEF REDEFINES WS-OK PIC X(2).
01 WS-PTR USAGE POINTER.
01 WS-BIN PIC 99 COMP-5.
01 WS-PKD PIC 99 COMP-3.
01 WS-FLT USAGE COMP-1.
PROCEDURE DIVISION.
    SORT SD-BAD USING F-DUP GIVING F-DUP.
    SORT SD-BAD ON ASCENDING KEY SDB-REC GIVING F-DUP.
    SORT SD-BAD ON ASCENDING KEY SDB-REC USING F-DUP.
    MERGE SD-BAD ON ASCENDING KEY SDB-REC USING F-DUP GIVING F-DUP.
    MERGE SD-BAD ON ASCENDING KEY SDB-REC USING F-DUP F-DUP.
    STOP RUN.
";

    /// Exercises Phase-2 file verbs (`OPEN`, `CLOSE`, `READ`, `WRITE`, `REWRITE`, `DELETE`, `START`,
    ///
    /// `UNLOCK`, `SORT`, `MERGE`, `RELEASE`), split keys, `EBCDIC` collation, `GLOBAL` connector
    /// remapping, ODO `FILE STATUS` checks, `REPORT` file verb rejection, and `MicroFocus` / `IBM` rules.
    #[test]
    fn phase2_file_verbs_split_keys_global_remap_and_dialect_rules() {
        let d_gnu = DialectConfig::for_dialect(Dialect::Gnu);
        let resolver = InMemoryCopybookResolver::new();
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: &d_gnu,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &resolver,
        };
        let mut sm = SourceMap::new();
        let mut interner = SymbolInterner::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
        let hir_opt = preprocess_source_file(
            "fvv.cob",
            Path::new("fvv.cob"),
            VALID_VERBS_SRC,
            &pp_cfg,
            &mut sm,
            &mut sink,
        )
        .ok()
        .and_then(|pp| parse_preprocessed_unit(&pp, &d_gnu, &mut interner, &mut sink).ok())
        .and_then(|grp| lower_compilation_group(&grp, &d_gnu, &mut interner, &mut sink).ok());
        must(hir_opt.is_some());
        let _ignored = hir_opt.map(|hir| {
            for p0 in &hir.0.programs {
                for fc in &p0.files {
                    let refs = collect_connector_referenced_items(fc);
                    let mut full_map = BTreeMap::new();
                    for &id in &refs {
                        let _ignored = full_map.insert(id, id);
                    }
                    let _ignored = remap_inherited_file_connector(fc, fc.id, &full_map);
                    let _ignored = remap_inherited_file_connector(fc, fc.id, &BTreeMap::new());
                }
            }
        });

        let pos_msgs = check_cobol(
            FULL_M14_MATRIX_SRC,
            &DialectConfig::for_dialect(Dialect::Default),
            &[],
        );
        must(!pos_msgs.iter().any(|m| m.starts_with("error:")));

        for disp in [
            FeatureDisposition::Error,
            FeatureDisposition::Warning,
            FeatureDisposition::Ok,
        ] {
            let mut neg_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
            let _ignored = neg_cfg
                .feature_rules
                .insert(coblang_diag::FeatureRuleKey::AssignExtDyn, disp);
            let _ignored = neg_cfg
                .feature_rules
                .insert(coblang_diag::FeatureRuleKey::ImplicitAssignDynamicVar, disp);
            let neg_msgs = check_cobol(FULL_M14_NEG_SRC, &neg_cfg, &["-Wall"]);
            must(!neg_msgs.is_empty());
        }

        let d_mf = DialectConfig::for_dialect(Dialect::MicroFocus);
        let mf_msgs = check_cobol(VERB_ERR_SRC, &d_mf, &[]);
        must(mf_msgs.iter().any(|m| m.contains("substituting zero")));
        must(
            mf_msgs
                .iter()
                .any(|m| m.contains("not allowed on REPORT files")),
        );

        for disp in [
            FeatureDisposition::Error,
            FeatureDisposition::Unconformable,
            FeatureDisposition::Warning,
            FeatureDisposition::Archaic,
            FeatureDisposition::Obsolete,
            FeatureDisposition::Ok,
        ] {
            let mut dc = DialectConfig::for_dialect(Dialect::Ibm);
            dc.assign_clause = AssignClauseDefault::External;
            let _ignored = dc
                .feature_rules
                .insert(coblang_diag::FeatureRuleKey::AssignVariable, disp);
            let _ignored = dc
                .feature_rules
                .insert(coblang_diag::FeatureRuleKey::ImplicitAssignDynamicVar, disp);
            let _ignored = check_cobol(ODO_AND_KEYS_SRC, &dc, &["-Wall"]);
        }
        let mut dc_dyn = DialectConfig::for_dialect(Dialect::Gnu);
        dc_dyn.assign_clause = AssignClauseDefault::Dynamic;
        let _ignored = dc_dyn.feature_rules.insert(
            coblang_diag::FeatureRuleKey::AssignVariable,
            FeatureDisposition::Warning,
        );
        let _ignored = dc_dyn.feature_rules.insert(
            coblang_diag::FeatureRuleKey::ImplicitAssignDynamicVar,
            FeatureDisposition::Warning,
        );
        let dyn_msgs = check_cobol(ODO_AND_KEYS_SRC, &dc_dyn, &["-Wall"]);
        must(dyn_msgs.iter().any(|m| m.contains("ASSIGN variable used")));
    }

    /// COBOL fixture covering remaining semantic edge branches across `FILE-CONTROL`, `FD`/`SD`,
    /// `DECLARATIVES`, `SAME RECORD AREA`, `LINAGE`, `READ`/`WRITE`/`START`, and `SORT`/`MERGE`.
    const EDGE_BRANCHES_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. M14EDGES.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-NOFD-RK ASSIGN "a" ORGANIZATION SEQUENTIAL RELATIVE KEY WS-RK.
    SELECT F-SEQ-AK ASSIGN "b" ORGANIZATION SEQUENTIAL ALTERNATE RECORD KEY R-SAK.
    SELECT F-IDX-LK ASSIGN "c" ORGANIZATION INDEXED LOCK MODE IS MANUAL.
    SELECT F-REL-RK ASSIGN "d" ORGANIZATION RELATIVE ACCESS RANDOM RECORD KEY R-RRK.
    SELECT F-ST-NEST ASSIGN "e" FILE STATUS IS ST-NESTED.
    SELECT F-ST-ODO2 ASSIGN "e2" FILE STATUS IS ST-AFTER-ODO2.
    SELECT F-AS-DYN ASSIGN AS-DYNFILE.
    SELECT F-RC-ODO1 ASSIGN "f1".
    SELECT F-RC-ZERO ASSIGN "f2".
    SELECT F-RC-ODO2 ASSIGN "f3".
    SELECT F-NORC-ODO ASSIGN "f4".
    SELECT F-RV-MAX ASSIGN "f5".
    SELECT F-RV-DEP ASSIGN "f6".
    SELECT F-RV-EMPTY ASSIGN "f7".
    SELECT F-RV-DIFF ASSIGN "f8".
    SELECT F-RV-ODO ASSIGN "f9".
    SELECT F-RV-DEC ASSIGN "f10".
    SELECT F-RV-FLT ASSIGN "f11".
    SELECT F-IDX-UAK ASSIGN "ia"
        ORGANIZATION INDEXED
        ACCESS DYNAMIC
        RECORD KEY IS R-IA-PK
        ALTERNATE RECORD KEY IS UNDEF-ALT-KEY
        ALTERNATE RECORD KEY IS R-IA-AK
        COLLATING SEQUENCE IS UNKNOWN-ALPHA.
    SELECT F-QUAL-LIN ASSIGN "ql".
    SELECT F-NUM2 ASSIGN "n2".
    SELECT F-LOW-S ASSIGN s-low.
    SELECT F-SRA-E1 ASSIGN "se1".
    SELECT F-SRA-E2 ASSIGN "se2".
    SELECT F-RPT ASSIGN "rp".
I-O-CONTROL.
    SAME RECORD AREA FOR UNDEF-SRA1 UNDEF-SRA2.
    SAME RECORD AREA FOR F-RV-EMPTY F-RC-ZERO.
    SAME RECORD AREA FOR F-SRA-E1 F-SRA-E2.
    APPLY COMMIT ON WS-C77.
DATA DIVISION.
FILE SECTION.
FD F-SEQ-AK.
01 R-SAK PIC X(4).
FD F-IDX-LK.
01 R-ILK.
   05 R-ILK-S PIC X(4).
FD F-REL-RK.
01 R-RRK PIC X(4).
FD F-ST-NEST.
01 R-STN PIC X(4).
FD F-ST-ODO2.
01 R-STO2 PIC X(4).
FD F-AS-DYN.
01 R-ASD PIC X(4).
FD F-RC-ODO1 RECORD CONTAINS 4 TO 4 CHARACTERS.
01 R-O1.
   05 R-O1-T OCCURS 1 TO 4 DEPENDING ON WS-CNT PIC X.
FD F-RC-ZERO RECORD CONTAINS 0 CHARACTERS.
01 R-Z PIC X(4).
FD F-RC-ODO2 RECORD CONTAINS 4 CHARACTERS.
01 R-O2.
   05 R-O2-T OCCURS 4 TO 4 DEPENDING ON WS-CNT PIC X.
FD F-NORC-ODO.
01 R-O3.
   05 R-O3-T OCCURS 4 TO 4 DEPENDING ON WS-CNT PIC X.
FD F-RV-MAX RECORD IS VARYING TO 8.
01 R-VM PIC X(4).
FD F-RV-DEP RECORD IS VARYING DEPENDING ON WS-CNT.
01 R-VD PIC X(4).
FD F-RV-EMPTY RECORD IS VARYING.
FD F-RV-DIFF RECORD IS VARYING.
01 R-VD1 PIC X(4).
01 R-VD2 PIC X(8).
FD F-RV-ODO RECORD IS VARYING.
01 R-VO.
   05 R-VO-T OCCURS 4 TO 4 DEPENDING ON WS-CNT PIC X.
FD F-RV-DEC RECORD IS VARYING FROM 2 TO 8 DEPENDING ON WS-DEC.
01 R-VDEC PIC X(8).
FD F-RV-FLT RECORD IS VARYING FROM 2 TO 8 DEPENDING ON WS-FLT.
01 R-VFLT PIC X(8).
FD F-IDX-UAK.
01 R-IA1.
   05 R-IA-PK PIC X(2).
   05 R-IA-AK PIC X(2).
   05 R-IA-SUB OCCURS 2 PIC X(2).
01 R-IA2.
   05 R2-PK-ALIAS PIC X(2).
   05 R2-AK-ALIAS PIC X(2).
   05 R2-OTHER PIC X(4).
FD F-QUAL-LIN LINAGE IS L-BODY OF WS-LIN-GRP LINES.
01 R-QL PIC X(4).
FD F-NUM2.
01 R-NUM2 PIC 9(4).
FD F-LOW-S.
01 R-LOW-S PIC X(4).
FD F-SRA-E1 RECORD IS VARYING.
FD F-SRA-E2 RECORD IS VARYING.
FD F-RPT REPORT IS RP1.
FD F-NO-SEL.
01 R-NO-SEL PIC X(4).
WORKING-STORAGE SECTION.
77 WS-C77 PIC X(2).
01 WS-RK PIC 99 VALUE 1.
01 WS-CNT PIC 99 VALUE 2.
01 WS-DEC PIC 9V9.
01 WS-FLT USAGE COMP-1.
01 WS-X PIC X(8).
01 WS-LIN-GRP.
   05 L-BODY PIC 99 VALUE 20.
01 ADV-GRP.
   05 ADV-TBL OCCURS 2 PIC 99.
01 OUTER-G.
   05 FIXED-SIB PIC X(2).
   05 INNER-G.
      10 ST-NESTED PIC XX.
01 ODO-G2.
   05 ODO-T2 OCCURS 1 TO 3 DEPENDING ON WS-CNT PIC X.
   05 ST-AFTER-ODO2 PIC XX.
REPORT SECTION.
RD RP1.
01 RG1 TYPE DETAIL LINE 1 COLUMN 1 PIC X VALUE "A".
PROCEDURE DIVISION.
DECLARATIVES.
D-BAD SECTION.
    USE AFTER ERROR PROCEDURE ON WS-X UNDEF-DECL-T.
    CONTINUE.
D-F1 SECTION.
    USE AFTER ERROR PROCEDURE ON F-RC-ZERO.
    CONTINUE.
D-F2 SECTION.
    USE AFTER ERROR PROCEDURE ON F-RC-ZERO.
    CONTINUE.
D-F3 SECTION.
    USE AFTER ERROR PROCEDURE ON F-NUM2.
    CONTINUE.
D-I1 SECTION.
    USE AFTER ERROR PROCEDURE ON INPUT.
    CONTINUE.
D-I2 SECTION.
    USE AFTER ERROR PROCEDURE ON INPUT.
    CONTINUE.
D-O1 SECTION.
    USE AFTER ERROR PROCEDURE ON OUTPUT.
    CONTINUE.
D-O2 SECTION.
    USE AFTER ERROR PROCEDURE ON OUTPUT.
    CONTINUE.
D-IO1 SECTION.
    USE AFTER ERROR PROCEDURE ON I-O.
    CONTINUE.
D-IO2 SECTION.
    USE AFTER ERROR PROCEDURE ON I-O.
    CONTINUE.
D-EX1 SECTION.
    USE AFTER ERROR PROCEDURE ON EXTEND.
    CONTINUE.
D-EX2 SECTION.
    USE AFTER ERROR PROCEDURE ON EXTEND.
    CONTINUE.
END DECLARATIVES.
MAIN-S SECTION.
    OPEN INPUT F-NO-SEL REVERSED
    OPEN INPUT F-RC-ZERO REVERSED
    START F-NO-SEL KEY = R-NO-SEL
    DELETE F-NO-SEL
    DELETE F-RPT
    START F-IDX-UAK KEY = R-IA-SUB(1)
    START F-IDX-UAK KEY = WS-X
    START F-IDX-UAK KEY = R2-PK-ALIAS
    START F-IDX-UAK KEY = R2-AK-ALIAS
    START F-IDX-UAK KEY = R2-OTHER
    START UNDEF-F KEY = WS-X
    WRITE R-Z AFTER ADVANCING L-BODY OF WS-LIN-GRP LINES
    WRITE R-Z AFTER ADVANCING ADV-TBL(1) LINES
    WRITE R-Z AFTER ADVANCING WS-X(1:1) LINES
    WRITE R-Z AFTER ADVANCING WS-CNT LINES
    WRITE FILE F-RV-DIFF FROM "ABCD"
    WRITE FILE F-NUM2 FROM "   "
    REWRITE UNDEF-REC FROM WS-X
    READ F-RC-ZERO INTO UNDEF-INTO-DST
    READ F-RV-EMPTY INTO WS-X
    READ F-RV-DIFF INTO WS-X
    STOP RUN.
END PROGRAM M14EDGES.

IDENTIFICATION DIVISION.
PROGRAM-ID. M14SRSHADOW.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-E1 ASSIGN "e1.dat".
    SELECT S-EDGE ASSIGN "se.tmp".
DATA DIVISION.
FILE SECTION.
FD F-E1.
01 R-E1 PIC X(4).
SD S-EDGE.
01 R-EDGE PIC X(4).
WORKING-STORAGE SECTION.
01 SORT-RETURN CONSTANT AS 0.
01 WS-E PIC X(4).
PROCEDURE DIVISION.
    SORT S-EDGE ON ASCENDING KEY UNDEF-SKEY INPUT PROCEDURE NO-SUCH-IN GIVING F-E1
    SORT S-EDGE ON ASCENDING KEY R-EDGE USING F-E1 OUTPUT PROCEDURE NO-SUCH-OUT
    SORT S-EDGE ON ASCENDING KEY R-EDGE USING UNDEF-SF GIVING UNDEF-SF
    MERGE S-EDGE ON ASCENDING KEY R-EDGE USING UNDEF-SF UNDEF-SF OUTPUT PROCEDURE NO-SUCH-OUT
    MERGE S-EDGE ON ASCENDING KEY R-EDGE USING F-E1 F-E1 GIVING F-E1
    RELEASE R-EDGE FROM WS-E
    RELEASE UNDEF-REC FROM WS-E
    STOP RUN.
END PROGRAM M14SRSHADOW.

IDENTIFICATION DIVISION.
PROGRAM-ID. M14SRFILE.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT SORT-RETURN ASSIGN "sr.dat".
    SELECT S-SR ASSIGN "ssr.tmp".
DATA DIVISION.
FILE SECTION.
FD SORT-RETURN.
01 R-SR PIC X(4).
SD S-SR.
01 R-SSR PIC X(4).
PROCEDURE DIVISION.
    SORT S-SR ON ASCENDING KEY R-SSR USING SORT-RETURN GIVING SORT-RETURN
    STOP RUN.
END PROGRAM M14SRFILE.
"#;

    /// Exercises remaining edge branches, zero-width spans, AST `AssignTarget::Device` variants,
    /// `-Werror` obsolete promotion, and `SORT-RETURN` constant shadowing.
    #[test]
    fn m14_remaining_edge_branches_and_ast_device_guards() {
        let zsp = SourceSpan::new(
            FileId::new(1),
            ByteOffset::new(5),
            ByteLength::new(0),
            ExpansionId::ROOT,
        );
        must(end_token_span(zsp).start == ByteOffset::new(5));
        rebase_record_subtree(DataItemId::new(9999), DataItemId::new(0), 0, &mut []);
        must(
            resolve_decl_set_from_slices(FileConnectorId::new(999), &[], &[])
                .on_file
                .is_none(),
        );
        must(
            match_indexed_key_slot_in_slices(
                FileConnectorId::new(999),
                DataItemId::new(0),
                &[],
                &[],
            ) == 0,
        );

        let mut d_gnu = DialectConfig::for_dialect(Dialect::Gnu);
        let _ignored = check_cobol(EDGE_BRANCHES_SRC, &d_gnu, &["-Wall"]);
        let _ignored = check_cobol(EDGE_BRANCHES_SRC, &d_gnu, &["-Wall", "-Werror"]);
        d_gnu.assign_clause = AssignClauseDefault::Dynamic;
        let _ignored = check_cobol(EDGE_BRANCHES_SRC, &d_gnu, &["-Wall"]);

        let mut d_mf_strict = DialectConfig::for_dialect(Dialect::MicroFocus);
        d_mf_strict.explicit_relax_syntax = ExplicitSyntaxRelaxation::DefaultStandard;
        let _ignored = check_cobol(EDGE_BRANCHES_SRC, &d_mf_strict, &[]);
        exercise_ast_device_targets();
    }

    /// Exercises `AssignTarget::Device` (`SYSERR`, `PRINTER`, `TAPE`) and `match_indexed_key_slot_in_slices`.
    fn exercise_ast_device_targets() {
        let dev_src = r"
IDENTIFICATION DIVISION.
CLASS-ID. DUMC.
END CLASS DUMC.

IDENTIFICATION DIVISION.
PROGRAM-ID. DEVAST.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO DISPLAY.
    SELECT F2 ASSIGN TO DISPLAY.
    SELECT F3 ASSIGN TO DISPLAY.
DATA DIVISION.
FILE SECTION.
FD F1.
01 R1 PIC X(4).
FD F2.
01 R2 PIC X(4).
FD F3.
01 R3 PIC X(4).
PROCEDURE DIVISION.
    STOP RUN.
";
        let dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
        let mem = InMemoryCopybookResolver::new();
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: &dcfg,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &mem,
        };
        let mut sm = SourceMap::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
        let mut interner = SymbolInterner::new();
        let s_syserr = interner.intern("SYSERR").unwrap_or(SymbolId::new(0));
        let s_printer = interner.intern("PRINTER").unwrap_or(SymbolId::new(0));
        let s_tape = interner.intern("TAPE").unwrap_or(SymbolId::new(0));
        let grp_opt = preprocess_source_file(
            "dev.cob",
            Path::new("dev.cob"),
            dev_src,
            &pp_cfg,
            &mut sm,
            &mut sink,
        )
        .ok()
        .and_then(|pp| parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink).ok());
        must(grp_opt.is_some());
        let _ignored = grp_opt.map(|mut grp| {
            grp.units.iter_mut().for_each(|u| {
                if let coblang_syntax::ast::CompilationUnit::Program(p) = u {
                    for (idx, dev_sym) in [(0_usize, s_syserr), (1, s_printer), (2, s_tape)] {
                        let _ignored =
                            p.environment
                                .input_output
                                .file_control
                                .get_mut(idx)
                                .map(|fc| {
                                    fc.assign_targets = vec![AssignTarget::Device(dev_sym)];
                                });
                    }
                }
            });
            let hir_res = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink).ok();
            must(hir_res.is_some());
            let _ignored = hir_res
                .into_iter()
                .flat_map(|h| h.0.programs)
                .flat_map(|p| p.files)
                .next()
                .map(exercise_decl_set_slice_lookup);
        });

        exercise_remaining_m14_sema_edges();
    }

    /// Exercises `match_indexed_key_slot_in_slices` and `resolve_decl_set_from_slices` on `fc0`.
    ///
    /// # Arguments
    ///
    /// * `fc0` - Resolved [`HirFileConnector`] fixture.
    fn exercise_decl_set_slice_lookup(fc0: HirFileConnector) {
        must(
            match_indexed_key_slot_in_slices(
                fc0.id,
                DataItemId::new(9999),
                core::slice::from_ref(&fc0),
                &[],
            ) == 0,
        );
        let fkey = connector_to_decl_key(&fc0);
        let dref = HirDeclRef {
            owner_unit: ProgramUnitId::new(0),
            proc_start: ProcedureId::new(0),
            proc_end: ProcedureId::new(0),
        };
        let rules = vec![
            HirDeclarativeRule {
                target: dref,
                visibility: HirGlobalFlag::Local,
                trigger: HirDeclarativeTrigger::Files(Vec::new()),
            },
            HirDeclarativeRule {
                target: dref,
                visibility: HirGlobalFlag::Local,
                trigger: HirDeclarativeTrigger::Files(vec![fkey.clone()]),
            },
            HirDeclarativeRule {
                target: dref,
                visibility: HirGlobalFlag::Local,
                trigger: HirDeclarativeTrigger::Files(vec![fkey]),
            },
        ];
        let dset = resolve_decl_set_from_slices(fc0.id, &[fc0], &rules);
        must(dset.on_file.is_some());
    }

    /// Multi-connector diagnostic fixture exercising `APPLY COMMIT`, `STATUS`, `RECORD KEY`, and `WRITE`/`REWRITE` edges.
    const EDGE_REMAINING_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. EDG2.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
OBJECT-COMPUTER.
    DEV-M PROGRAM COLLATING SEQUENCE IS UNDEF-ALPHA.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-SD ASSIGN "sd.dat"
        ORGANIZATION SEQUENTIAL
        RELATIVE KEY IS WS-RK.
    SELECT F-ST3 ASSIGN "st3.dat"
        FILE STATUS IS WS-ST3 F-SD.
    SELECT F-UPK ASSIGN "upk.dat"
        ORGANIZATION INDEXED
        RECORD KEY IS UNDEF-PK.
    SELECT F-WPK ASSIGN "wpk.dat"
        ORGANIZATION INDEXED
        RECORD KEY IS WS-ST3.
    SELECT F-MREC ASSIGN "mrec.dat"
        ORGANIZATION SEQUENTIAL.
    SELECT F-GRP ASSIGN "grp.dat"
        ORGANIZATION SEQUENTIAL.
    SELECT F-LS ASSIGN "ls.dat"
        ORGANIZATION LINE SEQUENTIAL.
    SELECT F-NOREC ASSIGN "norec.dat".
    SELECT F-GLOB ASSIGN "glob.dat".
    SELECT F-RPT ASSIGN "rpt.dat".
I-O-CONTROL.
    APPLY COMMIT ON F-SD.
DATA DIVISION.
FILE SECTION.
SD F-SD.
01 R-SD PIC X(4).
FD F-ST3.
01 R-ST3 PIC X(4).
FD F-UPK.
01 R-UPK PIC X(4).
FD F-WPK.
01 R-WPK PIC X(4).
FD F-MREC.
01 R-M1 PIC X(4).
01 R-M2 PIC X(8).
FD F-GRP.
01 R-GRP.
   05 R-GF PIC X(4).
FD F-LS.
01 R-LS PIC X(4).
FD F-NOREC.
FD F-GLOB IS GLOBAL.
01 R-GLOB PIC X(4).
FD F-RPT REPORT IS RP1.
01 R-RPTD PIC X(4).
WORKING-STORAGE SECTION.
01 WS-RK PIC 9(4) VALUE 1.
01 WS-ST3 PIC XXX.
01 WS-BUF PIC X(8).
01 WS-GLOB PIC X(4) IS GLOBAL.
01 WS-SR PIC X.
   88 SORT-RETURN VALUE "A".
REPORT SECTION.
RD RP1 PAGE LIMIT 40.
01 RG-D TYPE DETAIL.
   03 LINE 1 COLUMN 1 PIC X VALUE "A".
PROCEDURE DIVISION.
DECLARATIVES.
D-DBG SECTION.
    USE FOR DEBUGGING ON ALL PROCEDURES.
D-DBG-P.
    CONTINUE.
D-MIX SECTION.
    USE AFTER ERROR PROCEDURE ON F-MREC INPUT EC-I-O.
D-MIX-P.
    CONTINUE.
END DECLARATIVES.
MAIN-P.
    READ F-ST3 INTO WS-BUF
    READ F-MREC INTO WS-BUF
    READ F-GRP INTO WS-BUF
    WRITE FILE F-NOREC FROM WS-BUF
    WRITE FILE F-MREC FROM WS-BUF
    WRITE FILE F-RPT FROM WS-BUF
    WRITE R-RPTD
    REWRITE R-RPTD
    WRITE WS-BUF
    REWRITE UNDEF-REC
    REWRITE R-LS
    SORT F-SD ON ASCENDING KEY R-SD USING F-MREC GIVING F-GRP
    STOP RUN.
IDENTIFICATION DIVISION.
PROGRAM-ID. SUBEDG.
PROCEDURE DIVISION.
    WRITE R-GLOB
    WRITE WS-GLOB
    STOP RUN.
END PROGRAM SUBEDG.
END PROGRAM EDG2.
"#;

    /// Exercises remaining edge diagnostics and helper fallbacks across `m14_fileio`.
    fn exercise_remaining_m14_sema_edges() {
        let edge_src = EDGE_REMAINING_SRC;
        let d2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
        must(!check_cobol(edge_src, &d2023, &[]).is_empty());
        let mut d_rel = DialectConfig::for_dialect(Dialect::Cobol2023);
        d_rel.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
        must(!check_cobol(edge_src, &d_rel, &[]).is_empty());
        let d_mf = DialectConfig::for_dialect(Dialect::MicroFocus);
        must(!check_cobol(edge_src, &d_mf, &[]).is_empty());
        exercise_synthetic_m14_helpers(&d2023);
    }

    /// Exercises `SORT-RETURN` shadowing and synthetic `validate_select_entry_rules` / `resolve_linage_clause` guards.
    ///
    /// # Arguments
    ///
    /// * `d2023` - ISO 2023 [`DialectConfig`].
    fn exercise_synthetic_m14_helpers(d2023: &DialectConfig) {
        let sp = SourceSpan::new(
            FileId::new(0),
            ByteOffset::new(0),
            ByteLength::new(0),
            ExpansionId::ROOT,
        );
        let lin_spec = LinageSpec {
            body_lines: vec![SymbolId::new(0)],
            footing_at: None,
            lines_at_top: None,
            lines_at_bottom: None,
            span: sp,
        };
        let sr_shadow_src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. SRSHAD.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-SD ASSIGN "s.tmp".
DATA DIVISION.
FILE SECTION.
SD F-SD.
01 R-SD PIC X(4).
WORKING-STORAGE SECTION.
01 WS-SR PIC X.
   88 SORT-RETURN VALUE "A".
PROCEDURE DIVISION.
    RELEASE R-SD
    STOP RUN.
"#;
        must(check_cobol(sr_shadow_src, d2023, &[]).is_empty());

        let mut bound_layout = SolvedDataLayout::default();
        bound_layout.fd_bindings =
            vec![(SymbolId::new(0), FileConnectorId::new(0), Vec::new(), 0, sp)];
        let d_gnu = DialectConfig::for_dialect(Dialect::Gnu);
        let symtab = SymbolTable::default();
        let interner = SymbolInterner::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 10);
        let fenv = FileResolveEnv {
            unit_id: ProgramUnitId::new(0),
            scope: ScopeId::new(0),
            layout: &bound_layout,
            dialect: &d_gnu,
            alphabets: &[],
            prog_collating_seq: None,
            symtab: &symtab,
            interner: &interner,
        };
        let sel_syn = FileControlEntry {
            file_name: SymbolId::new(0),
            optionality: SelectOptionality::Required,
            assign_targets: vec![AssignTarget::Literal(SymbolId::new(0))],
            organization: FileOrganization::Sequential,
            access_mode: AccessMode::Sequential,
            record_key: None,
            alternate_keys: Vec::new(),
            relative_key: Some(vec![SymbolId::new(0)]),
            file_status: None,
            secondary_status: None,
            lock_mode: None,
            lock_batch_hint: coblang_common::FileLockBatchHint::None,
            sharing_mode: None,
            padding_char: None,
            collating_sequence: None,
            organization_clause_count: 1,
            syntax_meta: coblang_syntax::ast::SelectSyntaxMeta::default(),
            span: sp,
        };
        let _ignored = validate_select_entry_rules(
            &sel_syn,
            HirConnectorKind::Fd,
            None,
            &mut BTreeSet::new(),
            &fenv,
            &mut sink,
        );
        must(
            resolve_linage_clause(FileConnectorId::new(99), &lin_spec, &fenv, &mut sink).is_none(),
        );
        must(lookup_sort_return_in_symtab(&symtab, ScopeId::new(0), &interner).is_none());
        exercise_synthetic_m14_path_guards(&sel_syn, &fenv, sp, &mut sink);
    }

    /// Exercises empty/unresolved path guards and `ACTUAL KEY` mass-storage `SELECT` rules.
    ///
    /// # Arguments
    ///
    /// * `base_sel` - Template [`FileControlEntry`].
    /// * `fenv` - Shared [`FileResolveEnv`].
    /// * `sp` - Synthetic [`SourceSpan`].
    /// * `sink` - Mutable [`DiagnosticSink`].
    fn exercise_synthetic_m14_path_guards(
        base_sel: &FileControlEntry,
        fenv: &FileResolveEnv<'_>,
        sp: SourceSpan,
        sink: &mut DiagnosticSink,
    ) {
        must(validate_primary_status_path(&[], sp, fenv, sink).is_none());
        must(validate_primary_status_path(&[SymbolId::new(0)], sp, fenv, sink).is_none());
        must(resolve_and_validate_record_depending(&[], sp, fenv, sink).is_none());
        must(resolve_and_validate_record_depending(&[SymbolId::new(0)], sp, fenv, sink).is_none());
        let mut ak_sel = base_sel.clone();
        ak_sel.access_mode = AccessMode::Random;
        ak_sel.syntax_meta.organization_span = None;
        ak_sel.syntax_meta.actual_key = Some((vec![SymbolId::new(0)], sp));
        let _ignored = validate_select_entry_rules(
            &ak_sel,
            HirConnectorKind::Fd,
            None,
            &mut BTreeSet::new(),
            fenv,
            sink,
        );
    }
}
