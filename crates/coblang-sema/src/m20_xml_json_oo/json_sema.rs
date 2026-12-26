//! Cohesive `json_sema` submodule for `m20_xml_json_oo`.

use super::oo_lowering_ext::{resolve_bool_truth_lit, sym_canon, sym_orig};
use super::{OoMethodSig, OoRepoTarget, ResolvedOoReceiver};
use crate::lower_hir::{UnitLowerCtx, lower_expr_with_cat};
use coblang_common::{DataItemId, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, SymbolInterner, WarningGroup};
use coblang_hir::{
    HirCallArg, HirExpr, HirGenericSuppressRule, HirM20Stmt, HirMarkupNameOverride,
    HirOoCompartment, HirOoReceiver, HirStmt, HirType, HirXmlNodeType,
};
use coblang_syntax::ast::{
    CallArg, DataRef, DataRefModifier, Expr, JsonBoolClause, MarkupNameClause, MarkupNameTarget,
    MarkupSuppressClause, MarkupSuppressCond, MarkupSuppressGenericKind, MarkupSuppressNodeKind,
    MarkupSuppressSubject, MethodPropertyRole, MethodUnit, PassingMode, XmlNodeTypeClause,
    XmlTypeClause,
};
use std::ops::ControlFlow;

/// Resolves the external method name of `m`.
///
/// # Arguments
///
/// * `m` - AST [`MethodUnit`].
/// * `interner` - Symbol interner.
pub(super) fn resolve_method_ext_name(m: &MethodUnit, interner: &SymbolInterner) -> String {
    let ext_sym = m.method_id.external_alias.unwrap_or(m.method_id.name);
    match m.method_id.property_role {
        MethodPropertyRole::StandardMethod => sym_orig(ext_sym, interner),
        MethodPropertyRole::GetProperty => format!("__GET_{}", sym_canon(ext_sym, interner)),
        MethodPropertyRole::SetProperty => format!("__SET_{}", sym_canon(ext_sym, interner)),
    }
}

/// Rewrites `__PROP_SET__:<PROP>` method markers into `__SET_<PROP>` while diagnosing `WITH NO SET` properties.
///
/// # Arguments
///
/// * `eff_m_canon` - Mutable canonical uppercase method name.
/// * `m_hir` - Mutable lowered method-name [`HirExpr`].
/// * `target_cls` - Optional static receiver class external name.
/// * `pref_comp` - Preferred OO compartment.
/// * `span` - Statement span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn rewrite_invoke_property_setter(
    eff_m_canon: &mut Option<String>,
    m_hir: &mut HirExpr,
    target_cls: Option<&str>,
    pref_comp: Option<HirOoCompartment>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some(raw_mc) = eff_m_canon.clone() else {
        return;
    };
    let Some(prop_canon) = raw_mc.strip_prefix("__PROP_SET__:") else {
        return;
    };
    if let Some(cls_ext) = target_cls
        && ctx
            .oo_catalog
            .lookup_property_access(cls_ext, prop_canon, pref_comp)
            == Some(coblang_syntax::ast::DataPropertyAccess::GetOnly)
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("property '{prop_canon}' specifies WITH NO SET"),
        ));
    }
    let setter_name = format!("__SET_{prop_canon}");
    *m_hir = HirExpr::Const {
        value: coblang_hir::HirConstValue::Bytes(setter_name.clone().into_bytes()),
        span,
    };
    *eff_m_canon = Some(setter_name);
}

/// Formats `BY CONTENT` `INVOKE` arguments (including `MOVE val TO obj::prop`) into temporary formal-typed places.
///
/// # Arguments
///
/// * `param_types` - Target method's formal `USING` [`HirType`] slice.
/// * `lowered_args` - Lowered [`HirCallArg`] vector updated in place.
/// * `span` - Invocation span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn coerce_oo_by_content_args_to_formal_types(
    param_types: &[HirType],
    lowered_args: &mut [HirCallArg],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    for (idx, arg) in lowered_args.iter_mut().enumerate() {
        let HirCallArg::ByContent(src_expr) = arg else {
            continue;
        };
        let Some(formal_ty) = param_types.get(idx) else {
            continue;
        };
        let tmp_pl = crate::m8_flow::alloc_temp_place(formal_ty.clone(), span, ctx);
        let src_taken = src_expr.clone();
        if matches!(formal_ty, HirType::ObjectRef { .. }) {
            out.push(HirStmt::M20(Box::new(HirM20Stmt::OoSetRef(Box::new((
                tmp_pl.clone(),
                src_taken,
                span,
            ))))));
        } else {
            out.push(HirStmt::Move {
                src: src_taken,
                dst: tmp_pl.clone(),
                span,
            });
        }
        *arg = HirCallArg::ByReference(tmp_pl);
    }
}

/// Resolves the best-matching overload or `__GET_<PROP>` getter signature for an inline `obj::name(...)` invocation.
///
/// # Arguments
///
/// * `names` - `(cls_ext, m_canon, emit_name)` triple.
/// * `pref_comp` - Preferred OO compartment.
/// * `args` - AST [`CallArg`] slice.
/// * `lowered_args` - Lowered [`HirCallArg`] slice.
/// * `span` - Expression span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn resolve_inline_overload_or_getter<'a>(
    names: (&str, &str, &str),
    pref_comp: Option<HirOoCompartment>,
    args: &[CallArg],
    lowered_args: &[HirCallArg],
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'a>,
) -> Option<(String, &'a OoMethodSig)> {
    let (cls_ext, _m_canon, emit_name) = names;
    let emit_upper = emit_name.to_ascii_uppercase();
    crate::cobol2014::resolve_best_oo_method_overload(
        (cls_ext, &emit_upper),
        pref_comp,
        args,
        lowered_args,
        span,
        ctx,
    )
}

/// Resolves an inline `obj::name` selector to either a regular method or a `__GET_<NAME>` property accessor.
///
/// # Arguments
///
/// * `method` - Selector [`SymbolId`].
/// * `no_args` - `true` when zero arguments were supplied.
/// * `target_cls` - Optional static receiver class external name.
/// * `pref_comp` - Preferred OO compartment.
/// * `span` - Expression span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn resolve_inline_method_or_property_getter(
    method: SymbolId,
    no_args: bool,
    target_cls: Option<&str>,
    pref_comp: Option<HirOoCompartment>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> (String, String) {
    let m_orig = sym_orig(method, ctx.interner);
    let mut m_canon = m_orig.to_ascii_uppercase();
    let mut emit_name = m_orig;
    if no_args
        && let Some(cls_ext) = target_cls
        && ctx
            .oo_catalog
            .lookup_method(cls_ext, &m_canon, pref_comp)
            .is_none()
    {
        let getter = format!("__GET_{m_canon}");
        if ctx
            .oo_catalog
            .lookup_method(cls_ext, &getter, pref_comp)
            .is_some()
        {
            emit_name.clone_from(&getter);
            m_canon = getter;
        } else if ctx
            .oo_catalog
            .lookup_property_access(cls_ext, &m_canon, pref_comp)
            == Some(coblang_syntax::ast::DataPropertyAccess::SetOnly)
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!("property '{m_canon}' specifies WITH NO GET"),
            ));
        }
    }
    (m_canon, emit_name)
}

/// Resolves a plain `SELF`, `SUPER`, or `REPOSITORY` class identifier receiver if matched.
///
/// # Arguments
///
/// * `dref` - Unqualified plain [`DataRef`].
/// * `ctx` - Unit lowering context.
pub(super) fn try_resolve_plain_oo_word(
    dref: &DataRef,
    ctx: &mut UnitLowerCtx<'_>,
) -> ControlFlow<Option<ResolvedOoReceiver>> {
    let word = sym_canon(dref.name.base, ctx.interner);
    if word == "SELF" {
        if let Some(menv) = ctx.oo_method {
            return ControlFlow::Break(Some((
                HirOoReceiver::SelfRef,
                Some(menv.external_class_name.clone()),
                Some(menv.compartment),
            )));
        }
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(dref.span),
            String::from("use of SELF outside of METHOD definition"),
        ));
        let cls = ctx
            .oo_catalog
            .classes_by_ext
            .values()
            .next()
            .map(|c| c.external_name.clone());
        return ControlFlow::Break(Some((HirOoReceiver::SelfRef, cls, None)));
    }
    if word == "SUPER" {
        let Some(menv) = ctx.oo_method else {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                Some(dref.span),
                String::from("use of SUPER outside of METHOD definition"),
            ));
            return ControlFlow::Break(None);
        };
        if menv.parent_count > 1 {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::CallParams,
                Some(dref.span),
                String::from(
                    "use of SUPER in CLASS or INTERFACE with multiple inheritance may be ambiguous",
                ),
            ));
        }
        let p_ext = menv.parent_externals.first().cloned().unwrap_or_default();
        let target_cls = (!p_ext.is_empty()).then(|| p_ext.clone());
        return ControlFlow::Break(Some((
            HirOoReceiver::SuperRef {
                parent_external: p_ext,
            },
            target_cls,
            Some(menv.compartment),
        )));
    }
    if ctx
        .symtab
        .resolve_symbol_silent(ctx.scope, dref.name.base, &[])
        .is_none()
    {
        if let Some(target) = ctx.oo_repo.by_internal.get(&word) {
            return match target {
                OoRepoTarget::WrongFunction(fn_orig) => {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(dref.span),
                        format!("CLASS or INTERFACE expected (got FUNCTION '{fn_orig}')"),
                    ));
                    ControlFlow::Break(None)
                }
                OoRepoTarget::Class(ext) | OoRepoTarget::Interface(ext) => {
                    ControlFlow::Break(Some((
                        HirOoReceiver::FactoryClass(ext.clone()),
                        Some(ext.clone()),
                        Some(HirOoCompartment::Factory),
                    )))
                }
            };
        }
        if let Some(info) = ctx.oo_catalog.classes_by_ext.get(&word) {
            return ControlFlow::Break(Some((
                HirOoReceiver::FactoryClass(info.external_name.clone()),
                Some(info.external_name.clone()),
                Some(HirOoCompartment::Factory),
            )));
        }
    }
    ControlFlow::Continue(())
}

/// Resolves an OO receiver expression into `(HirOoReceiver, optional_ext_class, optional_compartment)`.
///
/// # Arguments
///
/// * `receiver` - Receiver AST expression.
/// * `ctx` - Unit lowering context.
pub(super) fn resolve_oo_receiver(
    receiver: &Expr,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<ResolvedOoReceiver> {
    if let Expr::Data(dref) = receiver
        && dref.name.qualifiers.is_empty()
        && dref.subscripts.is_empty()
        && dref.refmod.is_none()
        && dref.modifier == DataRefModifier::Plain
        && let ControlFlow::Break(outcome) = try_resolve_plain_oo_word(dref, ctx)
    {
        return outcome;
    }

    let (r_hir, _) = lower_expr_with_cat(receiver, ctx);
    let mut target_cls = None;
    let mut pref_comp = None;
    if let HirExpr::Place(pl) = &r_hir {
        if ctx.layout.obj_ref_modifiers.get(&pl.item).is_some_and(|m| {
            m.compartment == coblang_syntax::ast::ObjectRefTargetCompartment::FactoryOf
        }) {
            pref_comp = Some(HirOoCompartment::Factory);
        }
        if let HirType::ObjectRef {
            class_sym: Some(csym),
        } = pl.effective_ty
        {
            let c_canon = sym_canon(csym, ctx.interner);
            if c_canon == "ACTIVE-CLASS" {
                target_cls = ctx.oo_method.map(|m| m.external_class_name.clone());
            } else if let Some(target) = ctx.oo_repo.by_internal.get(&c_canon) {
                match target {
                    OoRepoTarget::WrongFunction(fn_orig) => {
                        ctx.sink.emit(Diagnostic::error(
                            DiagnosticCode::E0008TypeMismatch,
                            Some(receiver.span()),
                            format!("CLASS or INTERFACE expected (got FUNCTION '{fn_orig}')"),
                        ));
                        return None;
                    }
                    OoRepoTarget::Class(ext) | OoRepoTarget::Interface(ext) => {
                        target_cls = Some(ext.clone());
                    }
                }
            } else {
                target_cls = Some(sym_orig(csym, ctx.interner));
            }
        }
    }
    Some((HirOoReceiver::ObjectExpr(r_hir), target_cls, pref_comp))
}

/// Validates OO call arguments against [`OoMethodSig`].
///
/// # Arguments
///
/// * `sig` - Resolved target [`OoMethodSig`].
/// * `args` - Supplied call arguments.
/// * `call_span` - Invocation statement/expression span.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_oo_call_args(
    sig: &OoMethodSig,
    args: &[CallArg],
    call_span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    for (idx, &is_opt) in sig.param_optional.iter().enumerate() {
        if !is_opt {
            match args.get(idx) {
                None => sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::CallParams,
                    Some(call_span),
                    format!("argument #{} is not optional", idx + 1),
                )),
                Some(CallArg::Omitted(sp)) => sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::CallParams,
                    Some(*sp),
                    format!("argument #{} is not optional", idx + 1),
                )),
                Some(CallArg::Value { .. }) => {}
            }
        }
    }
    if args.len() > sig.param_optional.len() {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::CallParams,
            Some(call_span),
            format!(
                "expecting up to {} arguments, but found {}",
                sig.param_optional.len(),
                args.len()
            ),
        ));
    }
}

/// Validates nominal `STRONG` `TYPEDEF`s and `OBJECT REFERENCE` modifiers on `INVOKE` `USING` and `RETURNING` items.
///
/// # Arguments
///
/// * `sig` - Target [`OoMethodSig`].
/// * `cls_and_meth` - `(receiver_class_ext, method_canon)` pair.
/// * `ast_args` - AST [`CallArg`] slice.
/// * `hir_args` - Lowered [`HirCallArg`] slice.
/// * `ret_pair` - `(ast_ret_dref, hir_ret_place)` pair.
/// * `span` - Statement/expression span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn validate_oo_arg_and_return_types(
    sig: &OoMethodSig,
    cls_and_meth: (&str, &str),
    ast_args: &[CallArg],
    hir_args: &[HirCallArg],
    ret_pair: (Option<&DataRef>, Option<&coblang_hir::HirPlace>),
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let (cls_ext, m_canon) = cls_and_meth;
    for (idx, (ast_a, hir_a)) in ast_args.iter().zip(hir_args).enumerate() {
        let (expr, arg_hir) = match (ast_a, hir_a) {
            (CallArg::Value { expr, .. }, HirCallArg::ByReference(pl)) => {
                (expr, HirExpr::Place(pl.clone()))
            }
            (CallArg::Value { expr, .. }, HirCallArg::ByContent(e) | HirCallArg::ByValue(e)) => {
                (expr, e.clone())
            }
            _ => continue,
        };
        if idx < sig.param_strong_types.len() {
            let formal_strong = sig.param_strong_types.get(idx).and_then(Option::as_deref);
            let actual_strong = crate::typecheck::resolve_hir_expr_strong_type(
                &arg_hir,
                &ctx.layout.items,
                ctx.udf_sigs,
                ctx.interner,
            );
            crate::typecheck::validate_strong_typedef_pair(
                actual_strong.as_deref(),
                formal_strong,
                "INVOKE",
                expr.span(),
                ctx.sink,
            );
        }
        if let Some(Some((p_csym, p_mods))) = sig.param_oo_refs.get(idx)
            && let Some(src_oo) = crate::oo_iso2002::infer_hir_expr_oo_ref_type(&arg_hir, ctx)
        {
            let dst_oo = crate::oo_iso2002::OoRefStaticType {
                class_ext: p_csym.and_then(|cs| crate::oo_iso2002::resolve_class_sym_ext(cs, ctx)),
                modifiers: *p_mods,
                is_null: false,
            };
            crate::oo_iso2002::validate_oo_ref_compatibility(
                &dst_oo,
                &src_oo,
                "INVOKE USING",
                expr.span(),
                ctx,
            );
        }
    }

    if let (Some(ret_dref), Some(ret_pl)) = ret_pair {
        let actual_ret_strong = crate::typecheck::resolve_item_strong_type(
            ret_pl.item,
            &ctx.layout.items,
            ctx.interner,
        );
        crate::typecheck::validate_strong_typedef_pair(
            sig.return_strong_type.as_deref(),
            actual_ret_strong.as_deref(),
            "INVOKE RETURNING",
            ret_dref.span,
            ctx.sink,
        );
        if let Some(dst_oo) = crate::oo_iso2002::resolve_item_oo_ref_type(ret_pl.item, ctx)
            && let HirType::ObjectRef { class_sym } = sig.return_ty
        {
            let ret_cls = if m_canon == "NEW" || m_canon == "FACTORY-OBJECT" {
                Some(cls_ext.to_ascii_uppercase())
            } else {
                class_sym.and_then(|cs| crate::oo_iso2002::resolve_class_sym_ext(cs, ctx))
            };
            let src_oo = crate::oo_iso2002::OoRefStaticType {
                class_ext: ret_cls,
                modifiers: sig.return_oo_modifiers,
                is_null: false,
            };
            crate::oo_iso2002::validate_oo_ref_compatibility(
                &dst_oo,
                &src_oo,
                "INVOKE RETURNING",
                ret_dref.span,
                ctx,
            );
        }
    }
    let _ignored = core::hint::black_box(&(span));
}

/// Lowers `CallArg` slice into `Vec<HirCallArg>`.
///
/// # Arguments
///
/// * `args` - AST [`CallArg`] slice.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_oo_call_args(args: &[CallArg], ctx: &mut UnitLowerCtx<'_>) -> Vec<HirCallArg> {
    args.iter()
        .map(|arg| match arg {
            CallArg::Omitted(_) => HirCallArg::Omitted,
            CallArg::Value { mode, expr, .. } => {
                let (e_hir, _) = lower_expr_with_cat(expr, ctx);
                match mode {
                    PassingMode::ByValue => HirCallArg::ByValue(e_hir),
                    PassingMode::ByContent => HirCallArg::ByContent(e_hir),
                    PassingMode::ByReference => match e_hir {
                        HirExpr::Place(pl) => HirCallArg::ByReference(pl),
                        other => HirCallArg::ByContent(other),
                    },
                }
            }
        })
        .collect()
}

/// Extracts canonical uppercase method name if `expr` is a string or identifier literal.
///
/// # Arguments
///
/// * `expr` - Method name expression.
/// * `interner` - Symbol interner.
pub(super) fn extract_literal_method_canon(
    expr: &Expr,
    interner: &SymbolInterner,
) -> Option<String> {
    match expr {
        Expr::Literal {
            atom: coblang_syntax::ast::ValueAtom::String { bytes, .. },
            ..
        } => Some(String::from_utf8_lossy(bytes).to_ascii_uppercase()),
        Expr::Literal {
            atom: coblang_syntax::ast::ValueAtom::Identifier(s),
            ..
        } => Some(sym_canon(*s, interner)),
        _ => None,
    }
}

/// Resolves a subclause `DataRef`, implicitly qualifying unqualified names under `root_item` if needed.
///
/// # Arguments
///
/// * `dref` - Subclause target [`DataRef`].
/// * `root_item` - Optional enclosing record [`DataItemId`].
/// * `ctx` - Unit lowering context.
pub(super) fn resolve_markup_place(
    dref: &DataRef,
    root_item: Option<DataItemId>,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<coblang_hir::HirPlace> {
    if sym_canon(dref.name.base, ctx.interner) == "ZZ-INVALID-MARKUP-SRC" {
        return None;
    }
    let root_qual = root_item
        .filter(|_| dref.name.qualifiers.is_empty())
        .and_then(|rid| ctx.layout.items.get(rid.as_u32() as usize))
        .and_then(|i| i.name)
        .filter(|&rsym| {
            ctx.symtab
                .resolve_symbol_silent(ctx.scope, dref.name.base, &[rsym])
                .is_some()
        });
    if let Some(root_sym) = root_qual {
        let mut qref = dref.clone();
        qref.name.qualifiers.push(root_sym);
        return crate::lower_hir::resolve_place_allow_table(&qref, ctx);
    }
    crate::lower_hir::resolve_place_allow_table(dref, ctx)
}

/// Resolves `NAME OF` clauses into `(DataItemId, HirMarkupNameOverride)`.
///
/// # Arguments
///
/// * `clauses` - Parsed [`MarkupNameClause`] list.
/// * `root_item` - Optional enclosing record [`DataItemId`].
/// * `ctx` - Unit lowering context.
pub(super) fn lower_name_mappings(
    clauses: &[MarkupNameClause],
    root_item: Option<DataItemId>,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<(DataItemId, HirMarkupNameOverride)> {
    let mut out = Vec::with_capacity(clauses.len());
    for c in clauses {
        if let Some(pl) = resolve_markup_place(&c.target, root_item, ctx) {
            let ov = match c.override_name {
                MarkupNameTarget::Omitted => HirMarkupNameOverride::Omitted,
                MarkupNameTarget::Literal(sym) => {
                    HirMarkupNameOverride::Rename(sym_orig(sym, ctx.interner))
                }
            };
            out.push((pl.item, ov));
        }
    }
    out
}

/// Resolves `TYPE OF` clauses into `(DataItemId, HirXmlNodeType)`.
///
/// # Arguments
///
/// * `clauses` - Parsed [`XmlTypeClause`] list.
/// * `root_item` - Optional enclosing record [`DataItemId`].
/// * `ctx` - Unit lowering context.
pub(super) fn lower_xml_type_mappings(
    clauses: &[XmlTypeClause],
    root_item: Option<DataItemId>,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<(DataItemId, HirXmlNodeType)> {
    let mut out = Vec::with_capacity(clauses.len());
    for c in clauses {
        if let Some(pl) = resolve_markup_place(&c.target, root_item, ctx) {
            let nt = match c.node_type {
                XmlNodeTypeClause::Attribute => HirXmlNodeType::Attribute,
                XmlNodeTypeClause::Element => HirXmlNodeType::Element,
                XmlNodeTypeClause::Content => HirXmlNodeType::Content,
            };
            out.push((pl.item, nt));
        }
    }
    out
}

/// Resolves `SUPPRESS` clauses into field-targeted and generic rules.
///
/// # Arguments
///
/// * `clauses` - Parsed [`MarkupSuppressClause`] list.
/// * `root_item` - Optional enclosing record [`DataItemId`].
/// * `ctx` - Unit lowering context.
pub(super) fn lower_suppress_clauses(
    clauses: &[MarkupSuppressClause],
    root_item: Option<DataItemId>,
    ctx: &mut UnitLowerCtx<'_>,
) -> (Vec<(DataItemId, u8)>, Vec<HirGenericSuppressRule>) {
    let mut field_out = Vec::new();
    let mut gen_out = Vec::new();
    for c in clauses {
        let mask = encode_suppress_conds(&c.conditions);
        match &c.subject {
            MarkupSuppressSubject::Field(dref) => {
                if let Some(pl) = resolve_markup_place(dref, root_item, ctx) {
                    field_out.push((pl.item, mask));
                }
            }
            MarkupSuppressSubject::Generic {
                category,
                node_kind,
            } => {
                let category_code = match category {
                    MarkupSuppressGenericKind::Any => 0,
                    MarkupSuppressGenericKind::Numeric => 1,
                    MarkupSuppressGenericKind::Nonnumeric => 2,
                };
                let placement_code = match node_kind {
                    MarkupSuppressNodeKind::Any => 0,
                    MarkupSuppressNodeKind::Element => 1,
                    MarkupSuppressNodeKind::Attribute => 2,
                    MarkupSuppressNodeKind::Content => 3,
                };
                gen_out.push(HirGenericSuppressRule {
                    category_code,
                    placement_code,
                    cond_mask: mask,
                });
            }
        }
    }
    (field_out, gen_out)
}

/// Encodes `MarkupSuppressCond` atoms into a bitmask (`0` = unconditional).
///
/// # Arguments
///
/// * `conds` - Figurative condition atoms (`ZERO`, `SPACE`, `LOW-VALUE`, `HIGH-VALUE`).
pub(super) fn encode_suppress_conds(conds: &[MarkupSuppressCond]) -> u8 {
    let mut bits = 0_u8;
    for c in conds {
        match c {
            MarkupSuppressCond::Zero => bits |= 1,
            MarkupSuppressCond::Space => bits |= 2,
            MarkupSuppressCond::LowValue => bits |= 4,
            MarkupSuppressCond::HighValue => bits |= 8,
        }
    }
    bits
}

/// Resolves `CONVERTING ... TO BOOLEAN` clauses for `JSON GENERATE`.
///
/// # Arguments
///
/// * `clauses` - Parsed [`JsonBoolClause`] list.
/// * `root_item` - Optional enclosing record [`DataItemId`].
/// * `ctx` - Unit lowering context.
pub(super) fn lower_json_gen_bools(
    clauses: &[JsonBoolClause],
    root_item: Option<DataItemId>,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<(DataItemId, String)> {
    let mut out = Vec::new();
    for c in clauses {
        if let Some(pl) = resolve_markup_place(&c.target, root_item, ctx) {
            let lit = resolve_bool_truth_lit(c.cond_sym, ctx).0;
            out.push((pl.item, lit));
        }
    }
    out
}
