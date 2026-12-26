//! Cohesive `indexed_keys` submodule for `m14_fileio`.

use super::FileResolveEnv;
use super::lower_io_verbs::resolve_path_item;
use crate::symbols::ResolvedSymbol;
use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, FileConnectorId, LevelNumber, ScaleFactor,
    SourceSpan, SymbolId,
};
use coblang_diag::{
    AssignClauseDefault, Diagnostic, DiagnosticCode, DiagnosticSink, ExplicitSyntaxRelaxation,
    FeatureDisposition, WarningGroup,
};
use coblang_hir::{
    HirAssignSpec, HirConnectorKind, HirConnectorSharing, HirConstValue, HirDataItem,
    HirFileOrganization, HirRecordFormat, HirStorageSection, HirType,
};
use coblang_syntax::ast::{
    AccessMode, AssignClauseFlavor, AssignModifier, AssignTarget, ExternalLinkage, FdSdEntry,
    FileControlEntry, FileOrganization,
};
use std::collections::BTreeSet;

/// Resolves the `FILE SECTION` `FD`/`SD` layout binding for a `SELECT` clause, or emits `E0007`.
///
/// # Arguments
///
/// * `sel` - `SELECT` file-control AST entry.
/// * `is_dup_select` - Whether `sel` was already flagged as a duplicate `SELECT`.
/// * `fallback_idx` - Fallback [`FileConnectorId`] index when `FD`/`SD` is absent.
/// * `fenv` - File resolution lookup context.
/// * `sink` - Diagnostic sink.
pub(super) fn resolve_select_fd_binding(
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
pub(super) const fn end_token_span(span: SourceSpan) -> SourceSpan {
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
pub(super) const fn organization_diag_label(org: FileOrganization) -> &'static str {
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
pub(super) fn validate_select_entry_rules(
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
pub(super) fn is_variably_located_after_odo(item_id: DataItemId, items: &[HirDataItem]) -> bool {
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
pub(super) fn subtree_has_odo(root_id: DataItemId, items: &[HirDataItem]) -> bool {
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
pub(super) fn resolve_status_items(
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
pub(super) fn validate_primary_status_path(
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
pub(super) fn validate_status_item_type(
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
pub(super) fn emit_vsam_status_diagnostic(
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
pub(super) fn resolve_connector_sharing(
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
pub(super) fn strip_external_assign_prefix(raw: &str) -> Option<&str> {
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
pub(super) fn resolve_external_assign_name(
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
pub(super) fn emit_assign_feature_rule(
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
pub(super) fn resolve_assign_spec(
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
pub(super) fn resolve_default_modifier_assign(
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
pub(super) fn resolve_explicit_dynamic_assign(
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
pub(super) fn validate_record_delimiters(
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
