//! Cohesive `declarative_routing` submodule for `m14_fileio`.

use super::indexed_keys::{emit_assign_feature_rule, end_token_span};
use super::lower_io_verbs::{
    resolve_path_item, resolve_suppression, validate_file_collating_sequence_keys,
    validate_per_key_collating_clauses,
};
use super::{FileResolveEnv, ResolvedIndexedKeys};
use crate::symbols::ResolvedSymbol;
use coblang_common::{
    DataItemId, Dialect, FileConnectorId, LevelNumber, ScaleFactor, SourceSpan, SymbolId,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, ExplicitSyntaxRelaxation, WarningGroup,
};
use coblang_hir::{
    DataCategory, HirAltKeySpec, HirDataItem, HirDuplicateKeyPolicy, HirFileOrganization,
    HirKeySegment, HirRecordFormat, HirStorageSection, HirType,
};
use coblang_syntax::ast::{DuplicatePolicy, FdSdEntry, FileControlEntry, RecordSizeClause};

/// Builds a `(HirRecordFormat, min, max, None)` framing tuple from `[lo, hi]` and `has_odo_01`.
///
/// # Arguments
///
/// * `lo` - Minimum record byte length.
/// * `hi` - Maximum record byte length.
/// * `has_odo_01` - Whether any `01` record contains an `OCCURS DEPENDING ON` table.
pub(super) const fn record_framing_tuple(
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
pub(super) fn resolve_record_framing(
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
pub(super) fn resolve_varying_record_clause(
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
pub(super) fn resolve_and_validate_record_depending(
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
pub(super) fn validate_record_size_against_01_records(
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
pub(super) fn emit_record_bound_mismatch(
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
pub(super) fn compute_record_odo_min_bytes(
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
pub(super) fn record_relative_offset(item: &HirDataItem, items: &[HirDataItem]) -> u32 {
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
pub(super) fn validate_fd_code_set(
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
pub(super) fn validate_code_set_for_items(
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
pub(super) fn resolve_and_validate_relative_key(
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
pub(super) fn is_integer_numeric_type(ty: &HirType) -> bool {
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
pub(super) fn resolve_primary_key(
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
pub(super) fn resolve_alternate_keys(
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
pub(super) fn resolve_key_collation_override(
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
pub(super) fn validate_indexed_key_bounds_and_collation(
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
