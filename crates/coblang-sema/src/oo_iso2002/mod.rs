//! ISO/IEC 1989:2002 Object-Oriented COBOL generics, properties, interface conformance, and subtyping.

/// Submodule `class_hierarchy` of `oo_iso2002`.
mod class_hierarchy;
/// Submodule `invoke_and_interfaces` of `oo_iso2002`.
mod invoke_and_interfaces;

use crate::lower_hir::UnitLowerCtx;
use crate::m20_xml_json_oo::OoRepoTarget;
use coblang_common::{DataItemId, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode};
use coblang_hir::{HirConstValue, HirExpr, HirFigurative, HirM20Expr, HirOoCompartment, HirType};
use coblang_syntax::ast::{
    ClassUnit, DataEntry, InterfaceUnit, ObjectRefModifiers, ObjectRefPolymorphism,
    ObjectRefTargetCompartment,
};
use std::collections::{BTreeMap, BTreeSet};

pub use self::class_hierarchy::preprocess_oo_compilation_group;
use self::invoke_and_interfaces::sym_canon;
pub use self::invoke_and_interfaces::{is_oo_subtype, validate_class_implements_conformance};

/// Static compile-time type summary of an `OBJECT REFERENCE` expression or formal parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OoRefStaticType {
    /// Resolved uppercase external class or interface name (`None` for universal `OBJECT REFERENCE`).
    pub class_ext: Option<String>,
    /// Compartment (`Object` vs `FactoryOf`) and polymorphism (`Polymorphic` vs `ExactOnly`) modifiers.
    pub modifiers: ObjectRefModifiers,
    /// `true` when the expression is the figurative constant `NULL` / `NULLS`.
    pub is_null: bool,
}

/// Collected templates and type definitions used during generic OO monomorphization.
struct GenericExpansionTables {
    /// Generic `CLASS-ID ... USING` templates keyed by canonical uppercase name.
    generic_classes: BTreeMap<String, ClassUnit>,
    /// Generic `INTERFACE-ID ... USING` templates keyed by canonical uppercase name.
    generic_interfaces: BTreeMap<String, InterfaceUnit>,
    /// Global `01`/`77` `IS TYPEDEF` entry slices keyed by canonical uppercase name.
    typedefs: BTreeMap<String, Vec<DataEntry>>,
    /// Known concrete class canonical names (`internal -> external_sym`).
    known_classes: BTreeMap<String, SymbolId>,
    /// Known concrete interface canonical names (`internal -> external_sym`).
    known_interfaces: BTreeMap<String, SymbolId>,
    /// Monomorphized unit keys already emitted.
    instantiated: BTreeSet<String>,
}

/// Resolves the [`OoRefStaticType`] of a [`DataItemId`] declared with `USAGE OBJECT REFERENCE`.
///
/// # Arguments
///
/// * `item_id` - Data item identifier.
/// * `ctx` - Unit lowering context.
#[must_use]
pub(crate) fn resolve_item_oo_ref_type(
    item_id: DataItemId,
    ctx: &UnitLowerCtx<'_>,
) -> Option<OoRefStaticType> {
    ctx.layout
        .items
        .get(item_id.as_u32() as usize)
        .and_then(|it| {
            let HirType::ObjectRef { class_sym } = it.ty else {
                return None;
            };
            let modifiers = ctx
                .layout
                .obj_ref_modifiers
                .get(&item_id)
                .copied()
                .unwrap_or_default();
            let class_ext = class_sym.and_then(|cs| resolve_class_sym_ext(cs, ctx));
            Some(OoRefStaticType {
                class_ext,
                modifiers,
                is_null: false,
            })
        })
}

/// Resolves an internal `OBJECT REFERENCE` class/interface [`SymbolId`] to its external uppercase name.
///
/// # Arguments
///
/// * `csym` - Class/interface symbol (`ACTIVE-CLASS` or `REPOSITORY` identifier).
/// * `ctx` - Unit lowering context.
#[must_use]
pub(crate) fn resolve_class_sym_ext(csym: SymbolId, ctx: &UnitLowerCtx<'_>) -> Option<String> {
    let canon = sym_canon(csym, ctx.interner);
    if canon == "ACTIVE-CLASS" {
        return ctx
            .oo_method
            .map(|m| m.external_class_name.to_ascii_uppercase());
    }
    match ctx.oo_repo.by_internal.get(&canon) {
        Some(OoRepoTarget::Class(ext) | OoRepoTarget::Interface(ext)) => {
            Some(ext.to_ascii_uppercase())
        }
        Some(OoRepoTarget::WrongFunction(_)) => None,
        None => Some(canon),
    }
}

/// Infers the [`OoRefStaticType`] of a lowered source expression (`NULL`, `SELF`, data item, or inline `INVOKE`).
///
/// # Arguments
///
/// * `hir_expr` - Lowered [`HirExpr`].
/// * `ctx` - Unit lowering context.
#[must_use]
pub(crate) fn infer_hir_expr_oo_ref_type(
    hir_expr: &HirExpr,
    ctx: &UnitLowerCtx<'_>,
) -> Option<OoRefStaticType> {
    match hir_expr {
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Null),
            ..
        } => Some(OoRefStaticType {
            class_ext: None,
            modifiers: ObjectRefModifiers::default(),
            is_null: true,
        }),
        HirExpr::Place(pl) => resolve_item_oo_ref_type(pl.item, ctx),
        HirExpr::M20(m20) => match m20.as_ref() {
            HirM20Expr::OoSelf { .. } => {
                let menv = ctx.oo_method?;
                let comp = match menv.compartment {
                    HirOoCompartment::Object => ObjectRefTargetCompartment::Object,
                    HirOoCompartment::Factory => ObjectRefTargetCompartment::FactoryOf,
                };
                let is_final = ctx
                    .oo_catalog
                    .classes_by_ext
                    .get(&menv.external_class_name.to_ascii_uppercase())
                    .is_some_and(|c| c.is_final);
                Some(OoRefStaticType {
                    class_ext: Some(menv.external_class_name.to_ascii_uppercase()),
                    modifiers: ObjectRefModifiers {
                        compartment: comp,
                        polymorphism: if is_final {
                            ObjectRefPolymorphism::ExactOnly
                        } else {
                            ObjectRefPolymorphism::Polymorphic
                        },
                        explicit_only_span: None,
                    },
                    is_null: false,
                })
            }
            HirM20Expr::OoInlineInvoke(inv) => {
                let HirType::ObjectRef { class_sym } = inv.return_ty else {
                    return None;
                };
                let class_ext = class_sym.and_then(|cs| resolve_class_sym_ext(cs, ctx));
                let modifiers = if matches!(
                    &inv.method_name,
                    HirExpr::Const {
                        value: HirConstValue::Bytes(b),
                        ..
                    } if b.eq_ignore_ascii_case(b"NEW")
                ) {
                    ObjectRefModifiers {
                        compartment: ObjectRefTargetCompartment::Object,
                        polymorphism: ObjectRefPolymorphism::ExactOnly,
                        explicit_only_span: None,
                    }
                } else if matches!(
                    &inv.method_name,
                    HirExpr::Const {
                        value: HirConstValue::Bytes(b),
                        ..
                    } if b.eq_ignore_ascii_case(b"FACTORY-OBJECT")
                ) {
                    ObjectRefModifiers {
                        compartment: ObjectRefTargetCompartment::FactoryOf,
                        polymorphism: ObjectRefPolymorphism::ExactOnly,
                        explicit_only_span: None,
                    }
                } else {
                    ObjectRefModifiers::default()
                };
                Some(OoRefStaticType {
                    class_ext,
                    modifiers,
                    is_null: false,
                })
            }
            HirM20Expr::Bit(_) => None,
        },
        _ => None,
    }
}

/// Validates ISO-2002 `OBJECT REFERENCE` assignment compatibility (`FACTORY OF`, `ONLY`, and class/interface subtyping).
///
/// # Arguments
///
/// * `dst` - Destination [`OoRefStaticType`].
/// * `src` - Source [`OoRefStaticType`].
/// * `context_label` - Diagnostic context (`"SET"`, `"INVOKE RETURNING"`, `"INVOKE USING"`).
/// * `span` - Offending statement/argument span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(crate) fn validate_oo_ref_compatibility(
    dst: &OoRefStaticType,
    src: &OoRefStaticType,
    context_label: &str,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if dst.modifiers.polymorphism == ObjectRefPolymorphism::ExactOnly
        && let Some(ref d_cls) = dst.class_ext
        && ctx.oo_catalog.interfaces_by_ext.contains_key(d_cls)
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(dst.modifiers.explicit_only_span.unwrap_or(span)),
            format!("OBJECT REFERENCE ONLY cannot specify INTERFACE '{d_cls}'"),
        ));
        return;
    }
    if src.is_null {
        return;
    }
    let dst_is_universal =
        dst.class_ext.is_none() && dst.modifiers.compartment == ObjectRefTargetCompartment::Object;
    if dst_is_universal && src.modifiers.compartment == ObjectRefTargetCompartment::Object {
        return;
    }
    if dst.modifiers.compartment != src.modifiers.compartment {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!(
                "incompatible OBJECT REFERENCE compartments in {context_label} (FACTORY OF vs OBJECT)"
            ),
        ));
        return;
    }
    let Some(ref d_cls) = dst.class_ext else {
        return;
    };
    let Some(ref s_cls) = src.class_ext else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!(
                "cannot assign untyped universal OBJECT REFERENCE to typed '{d_cls}' in {context_label}"
            ),
        ));
        return;
    };
    if dst.modifiers.polymorphism == ObjectRefPolymorphism::ExactOnly {
        if src.modifiers.polymorphism != ObjectRefPolymorphism::ExactOnly || s_cls != d_cls {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!(
                    "OBJECT REFERENCE ONLY '{d_cls}' requires exact class '{d_cls}' in {context_label} (got '{s_cls}')"
                ),
            ));
        }
        return;
    }
    let known_d = ctx.oo_catalog.classes_by_ext.contains_key(d_cls)
        || ctx.oo_catalog.interfaces_by_ext.contains_key(d_cls);
    let known_s = ctx.oo_catalog.classes_by_ext.contains_key(s_cls)
        || ctx.oo_catalog.interfaces_by_ext.contains_key(s_cls);
    if known_d && known_s && !is_oo_subtype(s_cls, d_cls, dst.modifiers.compartment, ctx.oo_catalog)
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!(
                "incompatible OBJECT REFERENCE types in {context_label}: '{s_cls}' does not conform to '{d_cls}'"
            ),
        ));
    }
}
