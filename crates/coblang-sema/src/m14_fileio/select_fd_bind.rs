//! Cohesive `select_fd_bind` submodule for `m14_fileio`.

use super::declarative_routing::{
    resolve_alternate_keys, resolve_and_validate_relative_key, resolve_key_collation_override,
    resolve_primary_key, resolve_record_framing, validate_fd_code_set,
    validate_indexed_key_bounds_and_collation,
};
use super::indexed_keys::{
    resolve_assign_spec, resolve_connector_sharing, resolve_select_fd_binding,
    resolve_status_items, strip_external_assign_prefix, validate_record_delimiters,
    validate_select_entry_rules,
};
use super::lower_io_verbs::{
    apply_same_record_areas, map_access_mode, map_organization, resolve_collation_index,
    resolve_linage_clause, resolve_padding_byte,
};
use super::lower_sort_merge::{
    emit_pre85_or_obsolete_file_clause, emit_select_era_or_obsolete_clause,
    resolve_and_validate_actual_key,
};
use super::{FileResolveEnv, ImplicitFileVarUnit, ResolvedIndexedKeys};
use crate::symbols::{ResolvedSymbol, SymbolCandidate, SymbolTable};
use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, ExpansionId, FileConnectorId, FileId, LevelNumber,
    ScaleFactor, ScopeId, SourceSpan, SymbolId,
};
use coblang_diag::{
    AssignClauseDefault, Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig,
    ExplicitSyntaxRelaxation, FeatureDisposition, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    HirConnectorKind, HirConnectorSharing, HirConstValue, HirDataItem, HirFileConnector,
    HirFileLockMode, HirFileOptionality, HirFileOrganization, HirFileSharingMode,
    HirPrintAdvancingMode, HirRecordFormat, HirStorageSection, HirType,
};
use coblang_syntax::ast::{
    AccessMode, AssignClauseFlavor, AssignModifier, AssignTarget, DataDivision,
    EnvironmentDivision, FdOrSd, FdSdEntry, FileControlEntry, GlobalVisibility, LockModeSpec,
    SelectOptionality, SharingModeSpec,
};
use std::collections::BTreeSet;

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
pub(super) fn push_implicit_assign_item(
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
pub(super) fn push_implicit_relative_key_item(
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
pub(super) fn emit_fd_obsolete_clause_warnings(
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
pub(super) fn validate_apply_commit_clauses(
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
pub(super) fn resolve_single_connector(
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
pub(super) fn map_lock_and_sharing_modes(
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
pub(super) fn emit_select_meta_and_sharing_diags(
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
pub(super) fn resolve_connector_framing_and_org(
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
pub(super) fn emit_fd_recording_and_org_diags(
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
pub(super) fn resolve_connector_indexed_keys(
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
pub(super) const fn resolve_connector_print_and_format(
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
