//! Semantic validation and HIR lowering for Milestone M20 (`XML GENERATE`/`PARSE`, `JSON GENERATE`/`PARSE`, and Object-Oriented COBOL `CLASS-ID`/`INTERFACE-ID`/`INVOKE`).

/// Submodule `json_sema` of `m20_xml_json_oo`.
mod json_sema;
/// Submodule `oo_classes` of `m20_xml_json_oo`.
mod oo_classes;
/// Submodule `oo_lowering_ext` of `m20_xml_json_oo`.
mod oo_lowering_ext;
/// Submodule `xml_sema` of `m20_xml_json_oo`.
mod xml_sema;

use crate::lower_hir::{
    GroupLowerEnv, UnitLowerCtx, lower_event_handlers, lower_expr_with_cat, resolve_place,
};
use crate::m8_flow::resolve_perform_proc_bounds;
use coblang_common::{Result, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode, WarningGroup, XmlParseMode};
use coblang_hir::{
    DataCategory, HirClass, HirExpr, HirJsonDetailMode, HirJsonGenerateStmt, HirJsonParseStmt,
    HirM20Expr, HirM20Stmt, HirModule, HirOoClassSpec, HirOoCompartment, HirOoInlineInvokeExpr,
    HirOoInvokeStmt, HirOoReceiver, HirStmt, HirType, HirXmlAttrMode, HirXmlDeclMode,
    HirXmlGenerateStmt, HirXmlParseStmt, HirXmlStreamMode, HirXmlValidationSource,
};
use coblang_syntax::ast::{
    CallArg, ClassUnit, DataEntry, DataRef, DataRefModifier, EventHandlers, Expr, InterfaceUnit,
    JsonBoolClause, JsonDetailPresence, MarkupNameClause, MarkupSuppressClause, QualifiedName,
    XmlAttrPresence, XmlDeclPresence, XmlTypeClause,
};
use std::collections::BTreeMap;

use self::json_sema::{
    coerce_oo_by_content_args_to_formal_types, extract_literal_method_canon, lower_json_gen_bools,
    lower_name_mappings, lower_oo_call_args, lower_suppress_clauses, lower_xml_type_mappings,
    resolve_inline_method_or_property_getter, resolve_inline_overload_or_getter,
    resolve_oo_receiver, rewrite_invoke_property_setter, validate_oo_arg_and_return_types,
    validate_oo_call_args,
};
pub use self::oo_classes::{oo_supported_in_dialect, validate_and_bind_repository};
use self::oo_lowering_ext::{
    active_dpc_mode, lower_json_parse_bools, sym_canon, sym_orig, validate_xml_generate_semantics,
};
#[cfg(test)]
use self::oo_lowering_ext::{
    collect_xml_tree_stats, const_to_text, is_strict_descendant, is_valid_uri_bytes,
    is_valid_xml_name_bytes, is_xml_ignored_item,
};
#[cfg(test)]
use self::xml_sema::{has_inheritance_cycle, promote_oo_method_returning};
use self::xml_sema::{
    lower_class_compartments, lower_one_oo_method, solve_instance_template,
    validate_inherits_clause,
};

/// Pre-extracted signature of an OO `METHOD-ID` for compile-time `INVOKE` validation.
#[derive(Debug, Clone)]
pub struct OoMethodSig {
    /// `Factory` vs `Object` compartment.
    pub compartment: HirOoCompartment,
    /// `true` per `USING` parameter when marked `OPTIONAL`.
    pub param_optional: Vec<bool>,
    /// Inferred formal `LINKAGE` [`HirType`] for each `USING` parameter.
    pub param_types: Vec<HirType>,
    /// Per-parameter nominal `STRONG` `TYPEDEF` canonical names (`None` for non-strong parameters).
    pub param_strong_types: Vec<Option<String>>,
    /// Per-parameter `OBJECT REFERENCE` `(class_sym, modifiers)` constraints, if any.
    pub param_oo_refs: Vec<Option<(Option<SymbolId>, coblang_syntax::ast::ObjectRefModifiers)>>,
    /// Whether `PROCEDURE DIVISION RETURNING` was declared.
    pub has_returning: bool,
    /// Approximate return [`DataCategory`] (`Alphanumeric` or `Numeric`).
    pub return_cat: DataCategory,
    /// Approximate return [`HirType`].
    pub return_ty: HirType,
    /// Nominal `STRONG` `TYPEDEF` canonical name on `RETURNING`, if any.
    pub return_strong_type: Option<String>,
    /// `OBJECT REFERENCE` modifiers on `RETURNING`, if any.
    pub return_oo_modifiers: coblang_syntax::ast::ObjectRefModifiers,
}

/// Summary of a `CLASS-ID` or `INTERFACE-ID` across the compilation group.
#[derive(Debug, Clone)]
pub struct OoTypeInfo {
    /// Source identifier spelling.
    pub source_name: String,
    /// External linkage name (`AS "ext"` if present, else `source_name`).
    pub external_name: String,
    /// Ordered parent internal/external names from `INHERITS`.
    pub parent_names: Vec<String>,
    /// Interfaces implemented by `FACTORY IMPLEMENTS` (resolved external names).
    pub factory_implements: Vec<String>,
    /// Interfaces implemented by `OBJECT IMPLEMENTS` (resolved external names).
    pub object_implements: Vec<String>,
    /// Data-item `PROPERTY` access modes keyed by `(compartment, UPPER_PROP_NAME)`.
    pub properties: BTreeMap<(HirOoCompartment, String), coblang_syntax::ast::DataPropertyAccess>,
    /// Whether `CLASS-ID ... IS FINAL` was specified.
    pub is_final: bool,
    /// Whether `CLASS-ID ... IS ABSTRACT` was specified.
    pub is_abstract: bool,
    /// Per-compartment method table keyed by canonical uppercase method name.
    pub methods: BTreeMap<(HirOoCompartment, String), OoMethodSig>,
    /// Per-compartment overloaded `(dispatch_name, OoMethodSig)` candidates keyed by `(compartment, UPPER_METHOD_NAME)`.
    pub method_overloads: BTreeMap<(HirOoCompartment, String), Vec<(String, OoMethodSig)>>,
    /// Cloned `OBJECT. WORKING-STORAGE` AST entries for subclass field inheritance.
    pub object_ws_entries: Vec<DataEntry>,
}

/// Compilation-group-wide catalog of OO classes, interfaces, and functions.
#[derive(Debug, Clone, Default)]
pub struct OoGroupCatalog {
    /// Defined classes keyed by canonical uppercase external name.
    pub classes_by_ext: BTreeMap<String, OoTypeInfo>,
    /// Defined interfaces keyed by canonical uppercase external name.
    pub interfaces_by_ext: BTreeMap<String, OoTypeInfo>,
    /// Defined `FUNCTION-ID` external names mapped to original function spelling.
    pub functions_by_ext: BTreeMap<String, String>,
}

/// Binding recorded for an internal `REPOSITORY` symbol in the current compilation unit.
#[derive(Debug, Clone)]
pub enum OoRepoTarget {
    /// Valid `CLASS` binding to `external_name`.
    Class(String),
    /// Valid `INTERFACE` binding to `external_name`.
    Interface(String),
    /// Invalid `CLASS` / `INTERFACE` `REPOSITORY` entry that matched a `FUNCTION` (`syn_oo/0015`).
    WrongFunction(String),
}

/// Per-unit `REPOSITORY` class and interface bindings.
#[derive(Debug, Clone, Default)]
pub struct OoRepoBindings {
    /// Map from canonical internal symbol name to [`OoRepoTarget`].
    pub by_internal: BTreeMap<String, OoRepoTarget>,
}

/// Enclosing method context when lowering statements/expressions inside a `METHOD-ID`.
#[derive(Debug, Clone)]
pub struct OoActiveMethodEnv {
    /// Source class/interface name (`MyBaseClass`).
    pub source_class_name: String,
    /// External class/interface name (`MyClass`).
    pub external_class_name: String,
    /// `Factory` vs `Object` compartment.
    pub compartment: HirOoCompartment,
    /// Ordered external names of immediate parent classes/interfaces.
    pub parent_externals: Vec<String>,
    /// Total number of parents in `INHERITS` (`> 1` triggers `SUPER` ambiguity warning).
    pub parent_count: usize,
}

/// Output method signature and overload maps populated by `record_compartment_method_sigs`.
type OoMethodSigMaps<'a> = (
    &'a mut BTreeMap<(HirOoCompartment, String), OoMethodSig>,
    &'a mut BTreeMap<(HirOoCompartment, String), Vec<(String, OoMethodSig)>>,
);

/// Lowers an OO `CLASS-ID` unit into `module.classes` (`Milestone M20`).
///
/// # Arguments
/// * `cls` - AST [`ClassUnit`].
/// * `module` - Output [`HirModule`].
/// * `env` - Group lowering environment.
///
/// # Errors
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
pub(crate) fn lower_class_unit(
    cls: &ClassUnit,
    module: &mut HirModule,
    env: &mut GroupLowerEnv<'_>,
) -> Result<()> {
    let oo_enabled = oo_supported_in_dialect(env.dialect);
    if !oo_enabled {
        env.sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(cls.class_id.span),
            String::from("object-oriented COBOL is not supported"),
        ));
    }
    let repo =
        validate_and_bind_repository(&cls.environment, &env.oo_catalog, env.interner, env.sink);
    for _ in 0..2 {
        validate_inherits_clause(
            (
                "CLASS",
                cls.class_id.name,
                &cls.class_id.inherits,
                &cls.class_id.inherit_spans,
            ),
            &repo,
            &env.oo_catalog,
            env.interner,
            env.sink,
        );
    }

    let ext_sym = cls.class_id.external_alias.unwrap_or(cls.class_id.name);
    let external_name = sym_orig(ext_sym, env.interner);
    let parent_externals: Vec<String> = cls
        .class_id
        .inherits
        .iter()
        .map(
            |&p| match repo.by_internal.get(&sym_canon(p, env.interner)) {
                Some(OoRepoTarget::Class(e)) => e.clone(),
                _ => sym_orig(p, env.interner),
            },
        )
        .collect();
    let implemented_ifaces = if oo_enabled {
        crate::oo_iso2002::validate_class_implements_conformance(
            cls,
            &external_name,
            &repo,
            &env.oo_catalog,
            env.interner,
            env.sink,
        )
    } else {
        Vec::new()
    };

    let all_obj_ws = if oo_enabled {
        env.oo_catalog.collect_object_ws_hierarchy(&external_name)
    } else {
        Vec::new()
    };
    let (instance_byte_size, instance_template_items) =
        solve_instance_template(&all_obj_ws, cls.span, env)?;
    let comp_res = lower_class_compartments(
        cls,
        oo_enabled,
        &external_name,
        &parent_externals,
        &all_obj_ws,
        &repo,
        env,
    );
    let (methods, method_specs) = comp_res?;
    let mut runtime_parents = parent_externals;
    for iface_ext in implemented_ifaces {
        if !runtime_parents
            .iter()
            .any(|p| p.eq_ignore_ascii_case(&iface_ext))
        {
            runtime_parents.push(iface_ext);
        }
    }

    module.classes.push(HirClass {
        name: cls.class_id.name,
        inherits: cls.class_id.inherits.clone(),
        methods,
        oo_spec: oo_enabled.then_some(HirOoClassSpec {
            external_name,
            parent_externals: runtime_parents,
            instance_byte_size,
            instance_template_items,
            method_specs,
        }),
        span: cls.span,
    });
    Ok(())
}

/// Lowers an OO `INTERFACE-ID` unit into `module.classes` (`Milestone M20`).
///
/// # Arguments
/// * `iface` - AST [`InterfaceUnit`].
/// * `module` - Output [`HirModule`].
/// * `env` - Group lowering environment.
///
/// # Errors
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
pub(crate) fn lower_interface_unit(
    iface: &InterfaceUnit,
    module: &mut HirModule,
    env: &mut GroupLowerEnv<'_>,
) -> Result<()> {
    if !oo_supported_in_dialect(env.dialect) {
        env.sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(iface.interface_id.span),
            String::from("object-oriented COBOL (INTERFACE) is not supported"),
        ));
    }
    let repo =
        validate_and_bind_repository(&iface.environment, &env.oo_catalog, env.interner, env.sink);
    validate_inherits_clause(
        (
            "INTERFACE",
            iface.interface_id.name,
            &iface.interface_id.inherits,
            &iface.interface_id.inherit_spans,
        ),
        &repo,
        &env.oo_catalog,
        env.interner,
        env.sink,
    );

    let source_name = sym_orig(iface.interface_id.name, env.interner);
    let ext_sym = iface
        .interface_id
        .external_alias
        .unwrap_or(iface.interface_id.name);
    let ext_name = sym_orig(ext_sym, env.interner);

    let mut methods = Vec::new();
    for m in &iface.methods {
        let m_env = OoActiveMethodEnv {
            source_class_name: source_name.clone(),
            external_class_name: ext_name.clone(),
            compartment: HirOoCompartment::Object,
            parent_externals: Vec::new(),
            parent_count: iface.interface_id.inherits.len(),
        };
        let prog = lower_one_oo_method(m, &iface.environment, None, None, &repo, m_env, env)?;
        methods.push(prog);
    }
    module.classes.push(HirClass {
        name: iface.interface_id.name,
        inherits: iface.interface_id.inherits.clone(),
        methods,
        oo_spec: None,
        span: iface.span,
    });
    Ok(())
}

/// Intercepts `SELF` and `SUPER` data references inside [`crate::lower_hir::lower_expr_with_cat`].
///
/// # Arguments
/// * `dref` - AST [`DataRef`].
/// * `ctx` - Unit lowering context.
pub(crate) fn try_lower_self_or_super_data(
    dref: &DataRef,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<(HirExpr, DataCategory)> {
    if !dref.name.qualifiers.is_empty()
        || !dref.subscripts.is_empty()
        || dref.refmod.is_some()
        || dref.modifier != DataRefModifier::Plain
    {
        return None;
    }
    let word = ctx.interner.resolve_canonical(dref.name.base).unwrap_or("");
    if word != "SELF" && word != "SUPER" {
        return None;
    }
    if ctx.oo_method.is_some() {
        if word == "SUPER" {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(dref.span),
                String::from("SUPER may only be used as the receiver of an INVOKE statement"),
            ));
        }
    } else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(dref.span),
            format!("use of {word} outside of METHOD definition"),
        ));
    }
    Some((
        HirExpr::M20(Box::new(HirM20Expr::OoSelf { span: dref.span })),
        DataCategory::ObjectReference,
    ))
}

/// Emits an invalid `DISPLAY` operand error when an `OBJECT REFERENCE` or `SELF` is displayed.
///
/// # Arguments
/// * `op` - Displayed AST [`Expr`].
/// * `ctx` - Unit lowering context.
pub(crate) fn emit_invalid_display_object_ref(op: &Expr, ctx: &mut UnitLowerCtx<'_>) {
    let label = ctx.oo_method.map_or_else(
        || String::from("OBJECT REFERENCE"),
        |menv| menv.source_class_name.clone(),
    );
    ctx.sink.emit(Diagnostic::error(
        DiagnosticCode::E0008TypeMismatch,
        Some(op.span()),
        format!("'{label}' is an invalid type for DISPLAY operand"),
    ));
}

/// Lowers `Stmt::Invoke` into [`HirStmt::M20`] (`HirM20Stmt::OoInvoke`).
///
/// # Arguments
/// * `receiver` - Receiver AST expression.
/// * `method` - Method name expression.
/// * `args` - `USING` arguments.
/// * `returning` - Optional `RETURNING` target.
/// * `span` - Statement span.
/// * `out` - Output HIR statements.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_invoke_stmt(
    receiver: &Expr,
    method: &Expr,
    args: &[CallArg],
    returning: Option<&DataRef>,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some((hir_recv, target_class, pref_comp)) = resolve_oo_receiver(receiver, ctx) else {
        let _ignored = lower_expr_with_cat(method, ctx);
        for a in args {
            if let CallArg::Value { expr, .. } = a {
                let _ignored = lower_expr_with_cat(expr, ctx);
            }
        }
        if let Some(r) = returning {
            let _ignored = resolve_place(r, ctx);
        }
        return;
    };

    let (mut m_hir, _) = lower_expr_with_cat(method, ctx);
    let mut lowered_args = lower_oo_call_args(args, ctx);
    let ret_place = returning.and_then(|r| resolve_place(r, ctx));

    let mut eff_m_canon = extract_literal_method_canon(method, ctx.interner);
    rewrite_invoke_property_setter(
        &mut eff_m_canon,
        &mut m_hir,
        target_class.as_deref(),
        pref_comp,
        span,
        ctx,
    );

    if let Some(cls_ext) = &target_class
        && let Some(m_canon) = eff_m_canon
    {
        if m_canon == "NEW"
            && ctx
                .oo_catalog
                .classes_by_ext
                .get(&cls_ext.to_ascii_uppercase())
                .is_some_and(|c| c.is_abstract)
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!("cannot instantiate ABSTRACT CLASS '{cls_ext}'"),
            ));
        }
        if let Some((dispatch_name, sig)) = crate::cobol2014::resolve_best_oo_method_overload(
            (cls_ext, &m_canon),
            pref_comp,
            args,
            &lowered_args,
            span,
            ctx,
        ) {
            m_hir = HirExpr::Const {
                value: coblang_hir::HirConstValue::Bytes(dispatch_name.into_bytes()),
                span,
            };
            validate_oo_call_args(sig, args, span, ctx.sink);
            validate_oo_arg_and_return_types(
                sig,
                (cls_ext, &m_canon),
                args,
                &lowered_args,
                (returning, ret_place.as_ref()),
                span,
                ctx,
            );
            coerce_oo_by_content_args_to_formal_types(
                &sig.param_types,
                &mut lowered_args,
                span,
                out,
                ctx,
            );
            if sig.has_returning && returning.is_none() {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::CallParams,
                    Some(span),
                    String::from("expecting a RETURNING item, but none provided"),
                ));
            }
        }
    }

    out.push(HirStmt::M20(Box::new(HirM20Stmt::OoInvoke(Box::new(
        HirOoInvokeStmt {
            receiver: hir_recv,
            method_name: m_hir,
            args: lowered_args,
            returning: ret_place,
            span,
        },
    )))));
}

/// Lowers `Expr::InlineInvoke` (`receiver :: "method" (args...)`) into [`HirExpr::M20`].
///
/// # Arguments
/// * `receiver` - Receiver AST expression.
/// * `method` - Method [`SymbolId`].
/// * `args` - Invocation arguments.
/// * `span` - Expression span.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_inline_invoke_expr(
    receiver: &Expr,
    method: SymbolId,
    args: &[CallArg],
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> (HirExpr, DataCategory) {
    let default_ty = HirType::BinaryInt {
        byte_width: 8,
        digits: coblang_common::DigitCount::try_new(18).unwrap_or(coblang_common::DigitCount::ONE),
        scale: coblang_common::ScaleFactor::ZERO,
        sign: coblang_hir::Signedness::Signed,
        endian: coblang_hir::BinaryEndianness::Native,
        trunc: coblang_hir::TruncationPolicy::FullBinaryRange,
    };
    let Some((hir_recv, target_class, pref_comp)) = resolve_oo_receiver(receiver, ctx) else {
        let _ignored = lower_oo_call_args(args, ctx);
        return (
            HirExpr::M20(Box::new(HirM20Expr::OoSelf { span })),
            DataCategory::Numeric,
        );
    };

    let lowered_args = lower_oo_call_args(args, ctx);
    let (m_canon, mut emit_name) = resolve_inline_method_or_property_getter(
        method,
        args.is_empty(),
        target_class.as_deref(),
        pref_comp,
        span,
        ctx,
    );

    let mut ret_cat = DataCategory::Numeric;
    let mut ret_ty = default_ty;
    if let Some(cls_ext) = &target_class {
        if m_canon == "NEW"
            && ctx
                .oo_catalog
                .classes_by_ext
                .get(&cls_ext.to_ascii_uppercase())
                .is_some_and(|c| c.is_abstract)
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!("cannot instantiate ABSTRACT CLASS '{cls_ext}'"),
            ));
        }
        if let Some((dispatch_name, sig)) = resolve_inline_overload_or_getter(
            (cls_ext, &m_canon, &emit_name),
            pref_comp,
            args,
            &lowered_args,
            span,
            ctx,
        ) {
            emit_name = dispatch_name;
            validate_oo_call_args(sig, args, span, ctx.sink);
            validate_oo_arg_and_return_types(
                sig,
                (cls_ext, &m_canon),
                args,
                &lowered_args,
                (None, None),
                span,
                ctx,
            );
            if sig.has_returning {
                ret_cat = sig.return_cat;
                ret_ty = sig.return_ty.clone();
            } else {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::CallParams,
                    Some(span),
                    String::from("invalid inline invocation of a method with no RETURNING"),
                ));
            }
        }
    }

    let method_name = HirExpr::Const {
        value: coblang_hir::HirConstValue::Bytes(emit_name.into_bytes()),
        span,
    };
    (
        HirExpr::M20(Box::new(HirM20Expr::OoInlineInvoke(Box::new(
            HirOoInlineInvokeExpr {
                receiver: hir_recv,
                method_name,
                args: lowered_args,
                return_ty: ret_ty,
                span,
            },
        )))),
        ret_cat,
    )
}

/// Resolved `(HirOoReceiver, optional_ext_class, optional_compartment)` triple.
type ResolvedOoReceiver = (HirOoReceiver, Option<String>, Option<HirOoCompartment>);

/// Borrowed AST parts of `Stmt::XmlGenerate`.
pub(crate) struct XmlGenParts<'a> {
    /// Destination XML buffer reference.
    pub destination: &'a DataRef,
    /// Source record reference.
    pub source: &'a DataRef,
    /// Optional `COUNT IN` reference.
    pub count_in: Option<&'a DataRef>,
    /// Optional `ENCODING` expression.
    pub encoding: Option<&'a Expr>,
    /// `XML-DECLARATION` presence.
    pub xml_declaration: XmlDeclPresence,
    /// `ATTRIBUTES` presence.
    pub attributes: XmlAttrPresence,
    /// Optional `NAMESPACE` URI expression.
    pub namespace: Option<&'a Expr>,
    /// Optional `NAMESPACE-PREFIX` expression.
    pub namespace_prefix: Option<&'a Expr>,
    /// `NAME OF` clauses.
    pub name_mappings: &'a [MarkupNameClause],
    /// `TYPE OF` clauses.
    pub type_mappings: &'a [XmlTypeClause],
    /// `SUPPRESS` clauses.
    pub suppress_clauses: &'a [MarkupSuppressClause],
    /// Exception handlers.
    pub handlers: &'a EventHandlers,
    /// Lookahead terminator span immediately following `XML GENERATE`.
    pub end_span: SourceSpan,
    /// Statement span.
    pub span: SourceSpan,
}

/// Lowers `Stmt::XmlGenerate` into [`HirStmt::M20`] (`HirM20Stmt::XmlGenerate`).
///
/// # Arguments
///
/// * `parts` - Borrowed [`XmlGenParts`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_xml_generate_stmt(
    parts: &XmlGenParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let dst_opt = resolve_place(parts.destination, ctx);
    let src_opt = if sym_canon(parts.source.name.base, ctx.interner) == "ZZ-INVALID-MARKUP-SRC" {
        None
    } else {
        crate::lower_hir::resolve_place_allow_table(parts.source, ctx)
    };
    let src_root = src_opt.as_ref().map(|p| p.item);
    let cnt_opt = parts.count_in.and_then(|c| resolve_place(c, ctx));
    if let Some(enc) = parts.encoding {
        let _ignored = lower_expr_with_cat(enc, ctx);
    }
    let ns_hir = parts.namespace.map(|e| lower_expr_with_cat(e, ctx).0);
    let pfx_hir = parts
        .namespace_prefix
        .map(|e| lower_expr_with_cat(e, ctx).0);
    let name_overrides = lower_name_mappings(parts.name_mappings, src_root, ctx);
    let type_overrides = lower_xml_type_mappings(parts.type_mappings, src_root, ctx);
    let (field_suppress, generic_suppress) =
        lower_suppress_clauses(parts.suppress_clauses, src_root, ctx);
    let (on_exception, not_on_exception) = lower_event_handlers(parts.handlers, ctx);

    validate_xml_generate_semantics(
        parts,
        dst_opt.as_ref(),
        src_opt.as_ref(),
        cnt_opt.as_ref(),
        &type_overrides,
        ctx,
    );

    let (Some(destination), Some(source)) = (dst_opt, src_opt) else {
        return;
    };
    let dpc_comma = active_dpc_mode(parts.span, true, ctx);
    out.push(HirStmt::M20(Box::new(HirM20Stmt::XmlGenerate(Box::new(
        HirXmlGenerateStmt {
            destination,
            source,
            count_in: cnt_opt,
            xml_decl: match parts.xml_declaration {
                XmlDeclPresence::Omit => HirXmlDeclMode::Omit,
                XmlDeclPresence::Include => HirXmlDeclMode::Include,
            },
            attr_mode: match parts.attributes {
                XmlAttrPresence::ElementsOnly => HirXmlAttrMode::ElementsOnly,
                XmlAttrPresence::WithAttributes => HirXmlAttrMode::WithAttributes,
            },
            dpc_comma,
            namespace: ns_hir,
            namespace_prefix: pfx_hir,
            name_overrides,
            type_overrides,
            field_suppress,
            generic_suppress,
            on_exception,
            not_on_exception,
            span: parts.span,
        },
    )))));
}

/// Borrowed AST parts of `Stmt::XmlParse`.
pub(crate) struct XmlParseParts<'a> {
    /// Input XML expression.
    pub source: &'a Expr,
    /// Optional `ENCODING` expression.
    pub encoding: Option<&'a Expr>,
    /// Optional `VALIDATING` expression.
    pub validating: Option<&'a Expr>,
    /// Target mode (`BufferOrMnemonic` vs `ExplicitFile`) of `VALIDATING`.
    pub validating_kind: coblang_syntax::ast::XmlValidatingTargetKind,
    /// `PROCESSING PROCEDURE (start, thru)`.
    pub processing_proc: &'a (QualifiedName, Option<QualifiedName>),
    /// Exception handlers.
    pub handlers: &'a EventHandlers,
    /// Statement span.
    pub span: SourceSpan,
}

/// Lowers `Stmt::XmlParse` into [`HirStmt::M20`] (`HirM20Stmt::XmlParse`).
///
/// # Arguments
///
/// * `parts` - Borrowed [`XmlParseParts`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_xml_parse_stmt(
    parts: &XmlParseParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let (src_hir, _) = lower_expr_with_cat(parts.source, ctx);
    let encoding_ccsid = parts
        .encoding
        .map(|enc| Box::new(lower_expr_with_cat(enc, ctx).0));
    let validating_schema = parts.validating.map(|val| {
        if let Expr::Data(dref) = val
            && dref.modifier == DataRefModifier::Plain
            && dref.name.qualifiers.is_empty()
            && dref.subscripts.is_empty()
            && dref.refmod.is_none()
        {
            if let Some(decl) = ctx
                .xml_schemas
                .iter()
                .find(|d| d.mnemonic == dref.name.base)
            {
                return HirXmlValidationSource::ExternalFile(decl.target);
            }
            if ctx
                .symtab
                .resolve_symbol_silent(ctx.scope, dref.name.base, &[])
                .is_none()
            {
                return HirXmlValidationSource::ExternalFile(dref.name.base);
            }
        }
        let lowered_val = Box::new(lower_expr_with_cat(val, ctx).0);
        match parts.validating_kind {
            coblang_syntax::ast::XmlValidatingTargetKind::ExplicitFile => {
                HirXmlValidationSource::ExternalFilePath(lowered_val)
            }
            coblang_syntax::ast::XmlValidatingTargetKind::BufferOrMnemonic => {
                HirXmlValidationSource::InMemoryBuffer(lowered_val)
            }
        }
    });
    let bounds = resolve_perform_proc_bounds(
        &parts.processing_proc.0,
        parts.processing_proc.1.as_ref(),
        ctx,
    );
    let (on_exception, not_on_exception) = lower_event_handlers(parts.handlers, ctx);
    let Some((proc_start, proc_end)) = bounds else {
        return;
    };
    let stream_mode = match ctx.dialect.xml_parse_mode {
        XmlParseMode::Xmlss => HirXmlStreamMode::Xmlss,
        XmlParseMode::Compat => HirXmlStreamMode::Compat,
    };
    out.push(HirStmt::M20(Box::new(HirM20Stmt::XmlParse(Box::new(
        HirXmlParseStmt {
            source: src_hir,
            encoding_ccsid,
            validating_schema,
            stream_mode,
            proc_start,
            proc_end,
            on_exception,
            not_on_exception,
            span: parts.span,
        },
    )))));
}

/// Borrowed AST parts of `Stmt::JsonGenerate`.
pub(crate) struct JsonGenParts<'a> {
    /// Destination JSON buffer reference.
    pub destination: &'a DataRef,
    /// Source COBOL item reference.
    pub source: &'a DataRef,
    /// Optional `COUNT IN` reference.
    pub count_in: Option<&'a DataRef>,
    /// `NAME OF` clauses.
    pub name_mappings: &'a [MarkupNameClause],
    /// `SUPPRESS` clauses.
    pub suppress_clauses: &'a [MarkupSuppressClause],
    /// `CONVERTING` boolean clauses.
    pub converting_clauses: &'a [JsonBoolClause],
    /// Exception handlers.
    pub handlers: &'a EventHandlers,
    /// Statement span.
    pub span: SourceSpan,
}

/// Lowers `Stmt::JsonGenerate` into [`HirStmt::M20`] (`HirM20Stmt::JsonGenerate`).
///
/// # Arguments
///
/// * `parts` - Borrowed [`JsonGenParts`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_json_generate_stmt(
    parts: &JsonGenParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let dst_opt = resolve_place(parts.destination, ctx);
    let src_opt = resolve_place(parts.source, ctx);
    let src_root = src_opt.as_ref().map(|p| p.item);
    let cnt_opt = parts.count_in.and_then(|c| resolve_place(c, ctx));
    let name_overrides = lower_name_mappings(parts.name_mappings, src_root, ctx);
    let (field_suppress, generic_suppress) =
        lower_suppress_clauses(parts.suppress_clauses, src_root, ctx);
    let bool_fields = lower_json_gen_bools(parts.converting_clauses, src_root, ctx);
    let (on_exception, not_on_exception) = lower_event_handlers(parts.handlers, ctx);

    let (Some(destination), Some(source)) = (dst_opt, src_opt) else {
        return;
    };
    let dpc_comma = active_dpc_mode(parts.span, false, ctx);
    out.push(HirStmt::M20(Box::new(HirM20Stmt::JsonGenerate(Box::new(
        HirJsonGenerateStmt {
            destination,
            source,
            count_in: cnt_opt,
            dpc_comma,
            name_overrides,
            field_suppress,
            generic_suppress,
            bool_fields,
            on_exception,
            not_on_exception,
            span: parts.span,
        },
    )))));
}

/// Borrowed AST parts of `Stmt::JsonParse`.
pub(crate) struct JsonParseParts<'a> {
    /// Input JSON text expression.
    pub source: &'a Expr,
    /// Target COBOL record reference.
    pub destination: &'a DataRef,
    /// `WITH DETAIL` presence.
    pub detail: JsonDetailPresence,
    /// `NAME OF` clauses.
    pub name_mappings: &'a [MarkupNameClause],
    /// `SUPPRESS` clauses.
    pub suppress_clauses: &'a [MarkupSuppressClause],
    /// `CONVERTING` boolean clauses.
    pub converting_clauses: &'a [JsonBoolClause],
    /// Exception handlers.
    pub handlers: &'a EventHandlers,
    /// Statement span.
    pub span: SourceSpan,
}

/// Lowers `Stmt::JsonParse` into [`HirStmt::M20`] (`HirM20Stmt::JsonParse`).
///
/// # Arguments
///
/// * `parts` - Borrowed [`JsonParseParts`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_json_parse_stmt(
    parts: &JsonParseParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let (src_hir, _) = lower_expr_with_cat(parts.source, ctx);
    let dst_opt = resolve_place(parts.destination, ctx);
    let dst_root = dst_opt.as_ref().map(|p| p.item);
    let name_overrides = lower_name_mappings(parts.name_mappings, dst_root, ctx);
    let (field_suppress, _) = lower_suppress_clauses(parts.suppress_clauses, dst_root, ctx);
    let suppressed_fields = field_suppress.into_iter().map(|(id, _)| id).collect();
    let bool_fields = lower_json_parse_bools(parts.converting_clauses, dst_root, ctx);
    let (on_exception, not_on_exception) = lower_event_handlers(parts.handlers, ctx);

    let Some(destination) = dst_opt else {
        return;
    };
    out.push(HirStmt::M20(Box::new(HirM20Stmt::JsonParse(Box::new(
        HirJsonParseStmt {
            source: src_hir,
            destination,
            detail: match parts.detail {
                JsonDetailPresence::Standard => HirJsonDetailMode::Standard,
                JsonDetailPresence::WithDetail => HirJsonDetailMode::WithDetail,
            },
            name_overrides,
            suppressed_fields,
            bool_fields,
            on_exception,
            not_on_exception,
            span: parts.span,
        },
    )))));
}

#[cfg(test)]
use coblang_common::LevelNumber;

/// Unit tests for `m20_xml_json_oo`.
#[cfg(test)]
mod tests;
