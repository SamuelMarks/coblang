//! Cohesive `oo_lowering_ext` submodule for `m20_xml_json_oo`.

use super::XmlGenParts;
use super::json_sema::resolve_markup_place;
use crate::lower_hir::UnitLowerCtx;
use crate::symbols::ResolvedSymbol;
use coblang_common::{DataItemId, LevelNumber, SourceSpan, SymbolId};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DpcInDataMode, SymbolInterner, WarningGroup,
};
use coblang_hir::{HirDataItem, HirDecimalCommaMode, HirType, HirXmlNodeType, JustifiedSpec};
use coblang_syntax::ast::{
    DataRef, DecimalPointKind, Expr, JsonBoolClause, MarkupNameTarget, MarkupSuppressCond,
    MarkupSuppressSubject, XmlAttrPresence,
};
use std::collections::BTreeSet;

/// Resolves `CONVERTING ... FROM BOOLEAN` clauses for `JSON PARSE`.
///
/// # Arguments
///
/// * `clauses` - Parsed [`JsonBoolClause`] list.
/// * `root_item` - Optional enclosing record [`DataItemId`].
/// * `ctx` - Unit lowering context.
pub(super) fn lower_json_parse_bools(
    clauses: &[JsonBoolClause],
    root_item: Option<DataItemId>,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<(DataItemId, String, String)> {
    let mut out = Vec::new();
    for c in clauses {
        if let Some(pl) = resolve_markup_place(&c.target, root_item, ctx) {
            let (t_lit, def_f_lit) = resolve_bool_truth_lit(c.cond_sym, ctx);
            let f_lit = c
                .false_sym
                .map_or(def_f_lit, |fs| sym_orig(fs, ctx.interner));
            out.push((pl.item, t_lit, f_lit));
        }
    }
    out
}

/// Resolves `(true_literal, false_literal)` from an optional level-`88` condition or literal symbol.
///
/// # Arguments
///
/// * `cond_sym` - Optional level-`88` condition name or truth literal [`SymbolId`].
/// * `ctx` - Unit lowering context.
pub(super) fn resolve_bool_truth_lit(
    cond_sym: Option<SymbolId>,
    ctx: &UnitLowerCtx<'_>,
) -> (String, String) {
    if let Some(sym) = cond_sym {
        let resolved_c88 = ctx
            .symtab
            .resolve_symbol_silent(ctx.scope, sym, &[])
            .and_then(|rs| match rs {
                ResolvedSymbol::Condition88(idx) => ctx.layout.conditions_88.get(idx),
                _ => None,
            });
        if let Some(c88) = resolved_c88 {
            let t = c88
                .ranges
                .first()
                .map_or_else(String::new, |(lo, _)| const_to_text(lo, ctx.interner));
            let f = c88
                .false_value
                .as_ref()
                .map_or_else(|| String::from("0"), |fv| const_to_text(fv, ctx.interner));
            return (t, f);
        }
        return (sym_orig(sym, ctx.interner), String::from("0"));
    }
    (String::from("1"), String::from("0"))
}

/// Renders a [`coblang_hir::HirConstValue`] into a plain string for boolean truth matching.
///
/// # Arguments
///
/// * `val` - HIR constant value.
/// * `interner` - Symbol interner.
pub(super) fn const_to_text(val: &coblang_hir::HirConstValue, interner: &SymbolInterner) -> String {
    match val {
        coblang_hir::HirConstValue::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
        coblang_hir::HirConstValue::Decimal { text, .. } => sym_orig(*text, interner),
        coblang_hir::HirConstValue::Figurative(coblang_hir::HirFigurative::Zero) => {
            String::from("0")
        }
        coblang_hir::HirConstValue::Figurative(coblang_hir::HirFigurative::Space) => {
            String::from(" ")
        }
        _ => String::from("1"),
    }
}

/// Computes the effective [`HirDecimalCommaMode`] at `stmt_span` (`$SET DPC-IN-DATA` overrides `dialect.dpc_in_data`).
///
/// # Arguments
///
/// * `stmt_span` - Statement source span.
/// * `for_xml` - `true` for `XML GENERATE`, `false` for `JSON GENERATE`.
/// * `ctx` - Unit lowering context.
pub(super) fn active_dpc_mode(
    stmt_span: SourceSpan,
    for_xml: bool,
    ctx: &UnitLowerCtx<'_>,
) -> HirDecimalCommaMode {
    if ctx.decimal_point != DecimalPointKind::Comma {
        return HirDecimalCommaMode::Period;
    }
    let mut mode: DpcInDataMode = ctx.dialect.dpc_in_data;
    for rec in ctx.dpc_directives {
        if rec.span.file_id == stmt_span.file_id && rec.span.start <= stmt_span.start {
            mode = rec.mode;
        }
    }
    let applies = if for_xml {
        mode.applies_to_xml()
    } else {
        mode.applies_to_json()
    };
    if applies {
        HirDecimalCommaMode::Comma
    } else {
        HirDecimalCommaMode::Period
    }
}

/// Resolves original spelling of `sym` in `interner`.
///
/// # Arguments
///
/// * `sym` - Interned [`SymbolId`].
/// * `interner` - Symbol interner.
pub(super) fn sym_orig(sym: SymbolId, interner: &SymbolInterner) -> String {
    interner.resolve_original(sym).unwrap_or("").to_owned()
}

/// Resolves canonical uppercase spelling of `sym` in `interner`.
///
/// # Arguments
///
/// * `sym` - Interned [`SymbolId`].
/// * `interner` - Symbol interner.
pub(super) fn sym_canon(sym: SymbolId, interner: &SymbolInterner) -> String {
    interner.resolve_canonical(sym).unwrap_or("").to_owned()
}

/// Validates ISO/GnuCOBOL semantic constraints on `XML GENERATE`.
///
/// # Arguments
///
/// * `parts` - Borrowed [`XmlGenParts`].
/// * `dst_opt` - Resolved receiving buffer place, if any.
/// * `src_opt` - Resolved input record place, if any.
/// * `cnt_opt` - Resolved `COUNT IN` place, if any.
/// * `type_overrides` - Resolved `(DataItemId, HirXmlNodeType)` list.
/// * `ctx` - Unit lowering context.
pub(super) fn validate_xml_generate_semantics(
    parts: &XmlGenParts<'_>,
    dst_opt: Option<&coblang_hir::HirPlace>,
    src_opt: Option<&coblang_hir::HirPlace>,
    cnt_opt: Option<&coblang_hir::HirPlace>,
    type_overrides: &[(DataItemId, HirXmlNodeType)],
    ctx: &mut UnitLowerCtx<'_>,
) {
    dst_opt
        .and_then(|p| ctx.layout.items.get(p.item.as_u32() as usize))
        .into_iter()
        .for_each(|dst_item| {
            if !matches!(
                dst_item.ty,
                HirType::Alphanumeric { .. }
                    | HirType::National { .. }
                    | HirType::Utf8 { .. }
                    | HirType::Utf8Chars { .. }
                    | HirType::Group { .. }
            ) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(parts.destination.span),
                    String::from("`XML GENERATE` receiving item must be alphanumeric or national"),
                ));
            }
            if matches!(
                dst_item.ty,
                HirType::Alphanumeric {
                    justified: JustifiedSpec::Right,
                    ..
                } | HirType::National {
                    justified: JustifiedSpec::Right,
                    ..
                }
            ) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(parts.destination.span),
                    String::from("`XML GENERATE` receiving item may not be `JUSTIFIED RIGHT`"),
                ));
            }
            if !parts.destination.subscripts.is_empty() {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(parts.destination.span),
                    String::from("`XML GENERATE` receiving item may not be subscripted"),
                ));
            }
            if parts.destination.refmod.is_some() {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(parts.destination.span),
                    String::from("`XML GENERATE` receiving item may not be reference modified"),
                ));
            }
        });

    if let Some(cnt_ref) = parts.count_in {
        cnt_opt
            .and_then(|p| ctx.layout.items.get(p.item.as_u32() as usize))
            .into_iter()
            .for_each(|cnt_item| match cnt_item.ty {
                HirType::ZonedDecimal { scale, .. }
                | HirType::PackedDecimal { scale, .. }
                | HirType::BinaryInt { scale, .. } => {
                    if scale.get() < 0 {
                        ctx.sink.emit(Diagnostic::error(
                            DiagnosticCode::E0008TypeMismatch,
                            Some(cnt_ref.span),
                            String::from("`COUNT IN` item may not have `P` scaling in `PICTURE`"),
                        ));
                    } else if scale.get() > 0 {
                        ctx.sink.emit(Diagnostic::error(
                            DiagnosticCode::E0008TypeMismatch,
                            Some(cnt_ref.span),
                            String::from("`COUNT IN` item must be an integer"),
                        ));
                    }
                }
                _ => {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(cnt_ref.span),
                        String::from("`COUNT IN` item must be an integer"),
                    ));
                }
            });
    }

    validate_xml_namespace_clauses(parts, ctx);
    let src_root = src_opt.map(|p| p.item);
    if let Some((src_id, src_item)) = src_opt.and_then(|p| {
        ctx.layout
            .items
            .get(p.item.as_u32() as usize)
            .map(|it| (p.item, it.clone()))
    }) {
        validate_xml_source_record(parts, src_id, &src_item, type_overrides, ctx);
    }
    validate_xml_subclauses(parts, src_root, ctx);
}

/// Returns `true` when `item` is ignored by `XML GENERATE` (unnamed `FILLER`, `REDEFINES`, `66`, `Pointer`, `Bit`, `ObjectRef`).
///
/// # Arguments
///
/// * `item` - Candidate [`HirDataItem`].
pub(super) fn is_xml_ignored_item(item: &HirDataItem) -> bool {
    item.name.is_none()
        || item.redefines.is_some()
        || item.level == LevelNumber::Renames66
        || matches!(
            item.ty,
            HirType::Pointer
                | HirType::ProgramPointer
                | HirType::Bit { .. }
                | HirType::ObjectRef { .. }
        )
}

/// Validates the `FROM` record tree, `WITH ATTRIBUTES`, and `OCCURS` warnings on `XML GENERATE`.
///
/// # Arguments
///
/// * `parts` - Borrowed [`XmlGenParts`].
/// * `src_id` - Resolved `FROM` [`DataItemId`].
/// * `src_item` - Resolved `FROM` [`HirDataItem`].
/// * `type_overrides` - Resolved `TYPE OF` pairs.
/// * `ctx` - Unit lowering context.
pub(super) fn validate_xml_source_record(
    parts: &XmlGenParts<'_>,
    src_id: DataItemId,
    src_item: &HirDataItem,
    type_overrides: &[(DataItemId, HirXmlNodeType)],
    ctx: &mut UnitLowerCtx<'_>,
) {
    if parts.source.refmod.is_some() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(parts.source.span),
            String::from("`XML GENERATE` input record may not be reference modified"),
        ));
    }
    if src_item.level == LevelNumber::Renames66 {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(parts.source.span),
            String::from("`XML GENERATE` input record may not have `RENAMES` clause"),
        ));
        return;
    }

    let base_dims = src_item.dimensions.len();
    let mut has_occurs = base_dims > 0;
    let mut non_ignored_count = 0_usize;
    let mut seen_names = BTreeSet::new();
    let mut has_dup_name = false;
    collect_xml_tree_stats(
        src_id,
        base_dims,
        &ctx.layout.items,
        &mut non_ignored_count,
        &mut has_occurs,
        &mut seen_names,
        &mut has_dup_name,
    );

    if matches!(src_item.ty, HirType::Group { .. }) && non_ignored_count == 0 {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(parts.source.span),
            String::from("all children of `XML GENERATE` input record are ignored"),
        ));
    } else if has_dup_name {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(parts.source.span),
            String::from("`XML GENERATE` input record has subrecords with non-unique names"),
        ));
    }

    if has_occurs {
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Unfinished,
            Some(parts.end_span),
            String::from("`OCCURS` items in `XML GENERATE`"),
        ));
    }

    if parts.attributes == XmlAttrPresence::WithAttributes
        && matches!(src_item.ty, HirType::Group { .. })
    {
        let any_attr_child = src_item.children.iter().any(|&cid| {
            ctx.layout
                .items
                .get(cid.as_u32() as usize)
                .is_some_and(|ch| {
                    !is_xml_ignored_item(ch)
                        && !matches!(ch.ty, HirType::Group { .. })
                        && ch.dimensions.len() == base_dims
                        && !type_overrides
                            .iter()
                            .any(|&(tid, nt)| tid == cid && nt != HirXmlNodeType::Attribute)
                })
        });
        if !any_attr_child {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Unfinished,
                Some(parts.end_span),
                String::from("`WITH ATTRIBUTES` specified, but no attributes can be generated"),
            ));
        }
    }
}

/// Recursively inspects `parent_id`'s children for non-ignored count, `OCCURS`, and duplicate names.
///
/// # Arguments
///
/// * `parent_id` - Enclosing group [`DataItemId`].
/// * `parent_dims` - Outer `OCCURS` dimension depth at `parent_id`.
/// * `items` - Program [`HirDataItem`] slice.
/// * `non_ignored` - Counter of non-ignored descendants.
/// * `has_occurs` - Set to `true` when any non-ignored descendant adds an `OCCURS` dimension.
/// * `seen_names` - Visited canonical field symbols.
/// * `has_dup_name` - Set to `true` when a duplicate symbol is encountered.
pub(super) fn collect_xml_tree_stats(
    parent_id: DataItemId,
    parent_dims: usize,
    items: &[HirDataItem],
    non_ignored: &mut usize,
    has_occurs: &mut bool,
    seen_names: &mut BTreeSet<SymbolId>,
    has_dup_name: &mut bool,
) {
    let Some(parent) = items.get(parent_id.as_u32() as usize) else {
        return;
    };
    for ch_id_and_item in parent
        .children
        .iter()
        .filter_map(|&cid| items.get(cid.as_u32() as usize).map(|ch| (cid, ch)))
    {
        let (cid, ch) = ch_id_and_item;
        let Some(sym) = ch.name else {
            continue;
        };
        if is_xml_ignored_item(ch) {
            continue;
        }
        *non_ignored += 1;
        if ch.dimensions.len() > parent_dims {
            *has_occurs = true;
        }
        if !seen_names.insert(sym) {
            *has_dup_name = true;
        }
        collect_xml_tree_stats(
            cid,
            ch.dimensions.len(),
            items,
            non_ignored,
            has_occurs,
            seen_names,
            has_dup_name,
        );
    }
}

/// Validates `NAMESPACE` and `NAMESPACE-PREFIX` expressions on `XML GENERATE`.
///
/// # Arguments
///
/// * `parts` - Borrowed [`XmlGenParts`].
/// * `ctx` - Unit lowering context.
pub(super) fn validate_xml_namespace_clauses(parts: &XmlGenParts<'_>, ctx: &mut UnitLowerCtx<'_>) {
    for (expr_opt, is_prefix) in [(parts.namespace, false), (parts.namespace_prefix, true)] {
        let Some(expr) = expr_opt else {
            continue;
        };
        let label = if is_prefix {
            "NAMESPACE-PREFIX"
        } else {
            "NAMESPACE"
        };
        match expr {
            Expr::Literal { atom, span } => match atom {
                coblang_syntax::ast::ValueAtom::Figurative(_) => {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(parts.end_span),
                        format!("`{label}` may not be a figurative constant"),
                    ));
                }
                coblang_syntax::ast::ValueAtom::String { bytes, .. } => {
                    let valid = if is_prefix {
                        is_valid_xml_name_bytes(bytes, false)
                    } else {
                        is_valid_uri_bytes(bytes)
                    };
                    if !valid {
                        ctx.sink.emit(Diagnostic::error(
                            DiagnosticCode::E0008TypeMismatch,
                            Some(*span),
                            format!("`{label}` literal is not valid"),
                        ));
                    }
                }
                _ => {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(*span),
                        format!("`{label}` must be alphanumeric or national"),
                    ));
                }
            },
            Expr::Data(dref) => {
                let resolved_ty = ctx
                    .symtab
                    .resolve_symbol_silent(ctx.scope, dref.name.base, &dref.name.qualifiers)
                    .and_then(|sym| match sym {
                        ResolvedSymbol::DataItem(did) => {
                            ctx.layout.items.get(did.as_u32() as usize)
                        }
                        _ => None,
                    });
                if let Some(it) = resolved_ty
                    && !matches!(
                        it.ty,
                        HirType::Alphanumeric { .. }
                            | HirType::National { .. }
                            | HirType::Utf8 { .. }
                            | HirType::Utf8Chars { .. }
                            | HirType::Group { .. }
                    )
                {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(dref.span),
                        format!("`{label}` must be alphanumeric or national"),
                    ));
                }
            }
            _ => {}
        }
    }
}

/// Validates `NAME OF`, `TYPE OF`, and `SUPPRESS` clauses on `XML GENERATE`.
///
/// # Arguments
///
/// * `parts` - Borrowed [`XmlGenParts`].
/// * `src_root` - Optional `FROM` record [`DataItemId`].
/// * `ctx` - Unit lowering context.
pub(super) fn validate_xml_subclauses(
    parts: &XmlGenParts<'_>,
    src_root: Option<DataItemId>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    for c in parts.name_mappings {
        check_no_refmod_or_sub(&c.target, "NAME OF", ctx.sink);
        if let MarkupNameTarget::Literal(sym) = c.override_name
            && !is_valid_xml_name_bytes(sym_orig(sym, ctx.interner).as_bytes(), true)
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(c.span),
                String::from("`NAME OF` literal must be a valid XML name"),
            ));
        }
        if let Some((root, did, _, ignored)) =
            src_root.and_then(|r| lookup_markup_item_with_data(&c.target, r, ctx))
        {
            if did != root && !is_strict_descendant(did, root, &ctx.layout.items) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(c.target.span),
                    String::from("`NAME OF` item must be the input record or a child of it"),
                ));
            } else if did != root && ignored {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(c.target.span),
                    String::from("`NAME OF` item may not be an ignored item"),
                ));
            }
        }
    }

    for c in parts.type_mappings {
        check_no_refmod_or_sub(&c.target, "TYPE OF", ctx.sink);
        if let Some((root, did, item_ty, ignored)) =
            src_root.and_then(|r| lookup_markup_item_with_data(&c.target, r, ctx))
        {
            if matches!(item_ty, HirType::Group { .. }) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(c.target.span),
                    String::from("`TYPE OF` item must be elementary"),
                ));
            }
            if !is_strict_descendant(did, root, &ctx.layout.items) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(c.target.span),
                    String::from("`TYPE OF` item must be a child of the input record"),
                ));
            } else if ignored {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(c.target.span),
                    String::from("`TYPE OF` item may not be an ignored item"),
                ));
            }
        }
    }

    for c in parts.suppress_clauses {
        let MarkupSuppressSubject::Field(dref) = &c.subject else {
            continue;
        };
        if sym_canon(dref.name.base, ctx.interner) == "ZZ-INVALID-MARKUP-SRC" {
            continue;
        }
        check_no_refmod_or_sub(dref, "SUPPRESS", ctx.sink);
        let Some((root, did, item_ty, ignored)) =
            src_root.and_then(|r| lookup_markup_item_with_data(dref, r, ctx))
        else {
            continue;
        };
        if !c.conditions.is_empty() && matches!(item_ty, HirType::Group { .. }) {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(dref.span),
                String::from("`SUPPRESS ... WHEN` item must be elementary"),
            ));
        }
        if !is_strict_descendant(did, root, &ctx.layout.items) {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(dref.span),
                String::from("`SUPPRESS` item must be a child of the input record"),
            ));
        } else if ignored {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(dref.span),
                String::from("`SUPPRESS` item may not be an ignored item"),
            ));
        }
        validate_suppress_when_type(&item_ty, &c.conditions, dref.span, ctx.sink);
    }
}

/// Validates `SUPPRESS ... WHEN` condition compatibility with `ty`.
///
/// # Arguments
///
/// * `ty` - Target item [`HirType`].
/// * `conds` - `WHEN` figurative conditions.
/// * `span` - Diagnostic span.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_suppress_when_type(
    ty: &HirType,
    conds: &[MarkupSuppressCond],
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let is_display_or_nat = matches!(
        ty,
        HirType::Alphabetic { .. }
            | HirType::Alphanumeric { .. }
            | HirType::AlphanumericEdited { .. }
            | HirType::ZonedDecimal { .. }
            | HirType::NumericEdited { .. }
            | HirType::National { .. }
            | HirType::NationalEdited { .. }
            | HirType::Utf8 { .. }
            | HirType::Utf8Chars { .. }
            | HirType::Group { .. }
    );
    if conds.contains(&MarkupSuppressCond::Space) && !is_display_or_nat {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("`SUPPRESS WHEN SPACES` item must be `USAGE DISPLAY` or `NATIONAL`"),
        ));
    }
    if conds.contains(&MarkupSuppressCond::LowValue)
        || conds.contains(&MarkupSuppressCond::HighValue)
    {
        if !is_display_or_nat {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                String::from(
                    "`SUPPRESS WHEN LOW/HIGH-VALUE` item must be `USAGE DISPLAY` or `NATIONAL`",
                ),
            ));
        }
        let non_integer_scale = match ty {
            HirType::ZonedDecimal { scale, .. }
            | HirType::PackedDecimal { scale, .. }
            | HirType::BinaryInt { scale, .. } => scale.get() != 0,
            HirType::FloatBinary { .. } | HirType::FloatDecimal { .. } => true,
            _ => false,
        };
        if non_integer_scale {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                String::from("`SUPPRESS WHEN LOW/HIGH-VALUE` numeric item must be an integer"),
            ));
        }
    }
}

/// Emits errors when `dref` carries subscripts or reference modification.
///
/// # Arguments
///
/// * `dref` - Subclause [`DataRef`].
/// * `clause` - Clause label (`NAME OF`, `TYPE OF`, `SUPPRESS`).
/// * `sink` - Diagnostic sink.
pub(super) fn check_no_refmod_or_sub(dref: &DataRef, clause: &str, sink: &mut DiagnosticSink) {
    if !dref.subscripts.is_empty() {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dref.span),
            format!("`{clause}` item may not be subscripted"),
        ));
    }
    if dref.refmod.is_some() {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dref.span),
            format!("`{clause}` item may not be reference modified"),
        ));
    }
}

/// Silently resolves `dref` (qualifying under `root` when unqualified) to `(root, did, ty, is_ignored)`.
///
/// # Arguments
///
/// * `dref` - Subclause [`DataRef`].
/// * `root` - Enclosing input record [`DataItemId`].
/// * `ctx` - Unit lowering context.
pub(super) fn lookup_markup_item_with_data(
    dref: &DataRef,
    root: DataItemId,
    ctx: &UnitLowerCtx<'_>,
) -> Option<(DataItemId, DataItemId, HirType, bool)> {
    let by_root = dref
        .name
        .qualifiers
        .is_empty()
        .then(|| ctx.layout.items.get(root.as_u32() as usize))
        .flatten()
        .and_then(|i| i.name)
        .and_then(|root_sym| {
            ctx.symtab
                .resolve_symbol_silent(ctx.scope, dref.name.base, &[root_sym])
        });
    let sym = by_root.or_else(|| {
        ctx.symtab
            .resolve_symbol_silent(ctx.scope, dref.name.base, &dref.name.qualifiers)
    })?;
    let ResolvedSymbol::DataItem(did) = sym else {
        return None;
    };
    ctx.layout
        .items
        .get(did.as_u32() as usize)
        .map(|it| (root, did, it.ty.clone(), is_xml_ignored_item(it)))
}

/// Returns `true` when `child` is a strict descendant of `ancestor` in `items`.
///
/// # Arguments
///
/// * `child` - Candidate descendant [`DataItemId`].
/// * `ancestor` - Candidate ancestor [`DataItemId`].
/// * `items` - Program [`HirDataItem`] slice.
pub(super) fn is_strict_descendant(
    child: DataItemId,
    ancestor: DataItemId,
    items: &[HirDataItem],
) -> bool {
    let mut cur = items.get(child.as_u32() as usize).and_then(|i| i.parent);
    while let Some(pid) = cur {
        if pid == ancestor {
            return true;
        }
        cur = items.get(pid.as_u32() as usize).and_then(|i| i.parent);
    }
    false
}

/// Returns `true` when `bytes` forms a valid URI literal for `NAMESPACE`.
///
/// # Arguments
///
/// * `bytes` - Raw literal bytes.
pub(super) fn is_valid_uri_bytes(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes
            .iter()
            .all(|&b| b > 0x20 && !matches!(b, b'<' | b'>' | b'"'))
}

/// Returns `true` when `bytes` forms a valid XML Name (`allow_colon = true`) or `NCName` (`false`).
///
/// # Arguments
///
/// * `bytes` - Raw literal bytes.
/// * `allow_colon` - Whether `':'` is permitted.
pub(super) fn is_valid_xml_name_bytes(bytes: &[u8], allow_colon: bool) -> bool {
    let Some((&first, rest)) = bytes.split_first() else {
        return false;
    };
    let start_ok = first.is_ascii_alphabetic()
        || first == b'_'
        || (allow_colon && first == b':')
        || first >= 0x80;
    start_ok
        && rest.iter().all(|&b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'_' | b'-' | b'.')
                || (allow_colon && b == b':')
                || b >= 0x80
        })
}
