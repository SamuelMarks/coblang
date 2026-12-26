//! Cohesive `evaluate_desugar` submodule for `m8_flow`.

use super::set_desugar::emit_scalar_set_targets;
use super::{
    LoweredEvalSubject, NormalizedWhenObject, alloc_temp_place, const_int_expr,
    emit_const_numlit_cond_warnings,
};
use crate::lower_hir::{
    UnitLowerCtx, apply_polarity, expand_condition_ref, is_condition_symbol_silent,
    lower_condition, lower_expr_with_cat, resolve_place,
};
use crate::symbols::ResolvedSymbol;
use coblang_common::{DigitCount, ScaleFactor, SourceSpan};
use coblang_diag::{Diagnostic, DiagnosticCode};
use coblang_hir::{
    BinaryEndianness, DataCategory, HirCondition, HirConstValue, HirExpr, HirFigurative, HirPlace,
    HirRelOp, HirRounding, HirStmt, HirTruthValue, HirType, Signedness, TruncationPolicy,
};
use coblang_syntax::ast::{DataRef, DataRefModifier, EvaluateObject, Expr, NegationMode};

/// Snapshots a boolean `EVALUATE` subject into `ConstBool` or a 1-byte `0`/`1` flag place.
///
/// # Arguments
///
/// * `hc` - Lowered boolean condition.
/// * `span` - Enclosing `EVALUATE` span.
/// * `out` - Pre-`IF` setup statement accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn snapshot_bool_subject(
    hc: HirCondition,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) -> LoweredEvalSubject {
    if let HirCondition::BoolConst(tv) = hc {
        return LoweredEvalSubject::ConstBool(tv);
    }
    let d1 = DigitCount::ONE;
    let flag_pl = alloc_temp_place(
        HirType::BinaryInt {
            byte_width: 1,
            digits: d1,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        span,
        ctx,
    );
    let zero = const_int_expr("0", span, ctx);
    let one = const_int_expr("1", span, ctx);
    out.push(HirStmt::If {
        cond: hc,
        then_body: vec![HirStmt::AssignArith {
            targets: vec![(flag_pl.clone(), HirRounding::Truncate)],
            expr: one,
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span,
        }],
        else_body: vec![HirStmt::AssignArith {
            targets: vec![(flag_pl.clone(), HirRounding::Truncate)],
            expr: zero,
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span,
        }],
        span,
    });
    LoweredEvalSubject::RuntimeBool(flag_pl)
}

/// Builds the conjunction across all `(subject_j, object_j)` columns of one `WHEN` tuple.
///
/// # Arguments
///
/// * `subjects` - Prepared selection subjects.
/// * `tuple` - `WHEN` object tuple.
/// * `span` - Enclosing `EVALUATE` span.
/// * `ctx` - Unit lowering context.
pub(super) fn build_when_tuple_condition(
    subjects: &[LoweredEvalSubject],
    tuple: &[EvaluateObject],
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirCondition {
    let mut acc: Option<HirCondition> = None;
    for (subj, obj) in subjects.iter().zip(tuple) {
        let col_cond = match_subject_against_object(subj, obj, span, ctx);
        acc = Some(match acc {
            None => col_cond,
            Some(prev) => HirCondition::And(Box::new(prev), Box::new(col_cond)),
        });
    }
    acc.unwrap_or(HirCondition::BoolConst(HirTruthValue::True))
}

/// Builds the comparison condition between a single `LoweredEvalSubject` and `EvaluateObject`.
///
/// # Arguments
///
/// * `subj` - Prepared selection subject.
/// * `obj` - AST `WHEN` object.
/// * `span` - Enclosing `EVALUATE` span.
/// * `ctx` - Unit lowering context.
pub(super) fn match_subject_against_object(
    subj: &LoweredEvalSubject,
    obj: &EvaluateObject,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirCondition {
    let norm_obj = match obj {
        EvaluateObject::Any => NormalizedWhenObject::Any,
        EvaluateObject::Condition(c) => {
            crate::typecheck::validate_condition_diagnostics_with_folding(
                c,
                (ctx.scope, ctx.symtab),
                &ctx.layout.items,
                &ctx.layout.conditions_88,
                ctx.dialect.constant_folding,
                ctx.interner,
                ctx.sink,
            );
            let oc = lower_condition(c, ctx);
            if !matches!(c, coblang_syntax::ast::Condition::BooleanConst { .. }) {
                emit_const_numlit_cond_warnings(&oc, crate::m13_exceptions::condition_span(c), ctx);
            }
            NormalizedWhenObject::Condition(Box::new(oc))
        }
        EvaluateObject::Range {
            negated,
            low: Expr::Data(dref),
            high: None,
        } if is_condition_symbol_silent(dref, ctx) => {
            let c88 = expand_condition_ref(dref, ctx);
            NormalizedWhenObject::Condition(Box::new(apply_polarity(c88, *negated)))
        }
        EvaluateObject::Range { negated, low, high } => NormalizedWhenObject::Range {
            negated: *negated,
            low,
            high: high.as_ref(),
        },
    };

    match norm_obj {
        NormalizedWhenObject::Any => HirCondition::BoolConst(HirTruthValue::True),
        NormalizedWhenObject::Condition(oc) => match subj {
            LoweredEvalSubject::ConstBool(tv) => match tv {
                HirTruthValue::True => *oc,
                HirTruthValue::False => HirCondition::Not(oc),
            },
            LoweredEvalSubject::Value(_) => *oc,
            LoweredEvalSubject::RuntimeBool(flag_pl) => {
                match_runtime_bool_subject(flag_pl, *oc, span, ctx)
            }
        },
        NormalizedWhenObject::Range { negated, low, high } => match subj {
            LoweredEvalSubject::Value(subj_expr) => {
                build_evaluate_range_comparison(subj_expr, negated, low, high, ctx)
            }
            LoweredEvalSubject::ConstBool(_) | LoweredEvalSubject::RuntimeBool(_) => {
                let _ignored = lower_expr_with_cat(low, ctx);
                if let Some(hi_ast) = high {
                    let _ignored = lower_expr_with_cat(hi_ast, ctx);
                }
                HirCondition::BoolConst(HirTruthValue::False)
            }
        },
    }
}

/// Lowers and validates an `EVALUATE` value-subject vs `WHEN [NOT] low [THRU high]` range comparison.
///
/// # Arguments
///
/// * `subj_expr` - Lowered subject [`HirExpr`].
/// * `negated` - `WHEN NOT` negation mode.
/// * `low` - Lower bound (or single equality) AST [`Expr`].
/// * `high` - Optional `THRU` upper bound AST [`Expr`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn build_evaluate_range_comparison(
    subj_expr: &HirExpr,
    negated: NegationMode,
    low: &Expr,
    high: Option<&Expr>,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirCondition {
    let subj_strong = crate::typecheck::resolve_hir_expr_strong_type(
        subj_expr,
        &ctx.layout.items,
        ctx.udf_sigs,
        ctx.interner,
    );
    let (lo_h, _) = lower_expr_with_cat(low, ctx);
    let lo_strong = crate::typecheck::resolve_hir_expr_strong_type(
        &lo_h,
        &ctx.layout.items,
        ctx.udf_sigs,
        ctx.interner,
    );
    crate::typecheck::validate_strong_typedef_pair(
        subj_strong.as_deref(),
        lo_strong.as_deref(),
        "EVALUATE",
        low.span(),
        ctx.sink,
    );
    let base_cmp = if let Some(hi_ast) = high {
        let (upper_hir, _) = lower_expr_with_cat(hi_ast, ctx);
        let hi_strong = crate::typecheck::resolve_hir_expr_strong_type(
            &upper_hir,
            &ctx.layout.items,
            ctx.udf_sigs,
            ctx.interner,
        );
        crate::typecheck::validate_strong_typedef_pair(
            subj_strong.as_deref(),
            hi_strong.as_deref(),
            "EVALUATE",
            hi_ast.span(),
            ctx.sink,
        );
        let (ge_lhs, ge_rhs) = crate::lower_hir::normalize_bit_relation_operands(
            subj_expr,
            lo_h,
            low.span(),
            ctx.interner,
        );
        let (le_lhs, le_rhs) = crate::lower_hir::normalize_bit_relation_operands(
            subj_expr,
            upper_hir,
            hi_ast.span(),
            ctx.interner,
        );
        HirCondition::And(
            Box::new(HirCondition::Compare {
                op: HirRelOp::Ge,
                lhs: ge_lhs,
                rhs: ge_rhs,
            }),
            Box::new(HirCondition::Compare {
                op: HirRelOp::Le,
                lhs: le_lhs,
                rhs: le_rhs,
            }),
        )
    } else {
        let (eq_lhs, eq_rhs) = crate::lower_hir::normalize_bit_relation_operands(
            subj_expr,
            lo_h,
            low.span(),
            ctx.interner,
        );
        HirCondition::Compare {
            op: HirRelOp::Eq,
            lhs: eq_lhs,
            rhs: eq_rhs,
        }
    };
    let full_cmp = apply_polarity(base_cmp, negated);
    emit_const_numlit_cond_warnings(&full_cmp, low.span(), ctx);
    full_cmp
}

/// Builds a boolean biconditional comparison between a materialized `0`/`1` `flag_pl` subject and `oc`.
///
/// # Arguments
///
/// * `flag_pl` - Materialized boolean subject place (`1` = true, `0` = false).
/// * `oc` - Lowered `WHEN` condition object.
/// * `span` - Enclosing `EVALUATE` span.
/// * `ctx` - Unit lowering context.
pub(super) fn match_runtime_bool_subject(
    flag_pl: &HirPlace,
    oc: HirCondition,
    span: SourceSpan,
    ctx: &UnitLowerCtx<'_>,
) -> HirCondition {
    let is_one = HirCondition::Compare {
        op: HirRelOp::Eq,
        lhs: HirExpr::Place(flag_pl.clone()),
        rhs: const_int_expr("1", span, ctx),
    };
    let is_zero = HirCondition::Compare {
        op: HirRelOp::Eq,
        lhs: HirExpr::Place(flag_pl.clone()),
        rhs: const_int_expr("0", span, ctx),
    };
    match oc {
        HirCondition::BoolConst(HirTruthValue::True) => is_one,
        HirCondition::BoolConst(HirTruthValue::False) => is_zero,
        other => HirCondition::Or(
            Box::new(HirCondition::And(Box::new(is_one), Box::new(other.clone()))),
            Box::new(HirCondition::And(
                Box::new(is_zero),
                Box::new(HirCondition::Not(Box::new(other))),
            )),
        ),
    }
}

/// Lowers `SetAction::ToValue` (`SET idx/ptr/ADDRESS OF/obj TO value`).
///
/// # Arguments
///
/// * `targets` - Target [`DataRef`] slice.
/// * `value` - Right-hand [`Expr`].
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_set_to_value_action(
    targets: &[DataRef],
    value: &Expr,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if let Expr::Data(dref) = value
        && dref.modifier == DataRefModifier::AddressOf
        && dref.subscripts.is_empty()
        && dref.refmod.is_none()
        && let canon = ctx.interner.resolve_canonical(dref.name.base).unwrap_or("")
        && matches!(canon, "FH--FCD" | "FH--KEYDEF")
    {
        lower_set_fh_reg_address(targets, dref, canon == "FH--KEYDEF", span, out, ctx);
        return;
    }
    if let Expr::Data(dref) = value
        && is_condition_symbol_silent(dref, ctx)
    {
        let lbl = ctx
            .interner
            .resolve_original(dref.name.base)
            .unwrap_or("condition");
        let msg = if dref.modifier == DataRefModifier::AddressOf {
            format!("condition-name not allowed here: '{lbl}'")
        } else {
            String::from("an integer, INDEX, or a POINTER is expected here")
        };
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dref.span),
            msg,
        ));
        return;
    }
    if let Some(factory_expr) = try_lower_set_factory_class_rhs(value, span, ctx) {
        emit_oo_set_ref_targets(targets, &factory_expr, span, out, ctx);
        return;
    }
    if try_lower_cobol2014_fn_ptr_set(targets, value, span, out, ctx) {
        return;
    }
    let (val_hir, val_cat) = lower_expr_with_cat(value, ctx);
    if try_lower_cobol2014_dyntbl_cap_set(targets, &val_hir, val_cat, span, out, ctx) {
        return;
    }
    let any_obj_target = targets.iter().any(|t| {
        t.modifier != DataRefModifier::AddressOf
            && ctx
                .symtab
                .resolve_symbol_silent(ctx.scope, t.name.base, &t.name.qualifiers)
                .and_then(|s| match s {
                    ResolvedSymbol::DataItem(id) => ctx.layout.items.get(id.as_u32() as usize),
                    _ => None,
                })
                .is_some_and(|it| matches!(it.ty, HirType::ObjectRef { .. }))
    });
    if val_cat == DataCategory::ObjectReference || any_obj_target {
        emit_oo_set_ref_targets(targets, &val_hir, span, out, ctx);
        return;
    }
    let is_ptr_rhs = val_cat == DataCategory::Pointer
        || matches!(
            val_hir,
            HirExpr::AddressOf(_)
                | HirExpr::Const {
                    value: HirConstValue::Figurative(HirFigurative::Null),
                    ..
                }
        );
    let any_ptr_target = targets.iter().any(|t| {
        t.modifier == DataRefModifier::AddressOf
            || ctx
                .symtab
                .resolve_symbol_silent(ctx.scope, t.name.base, &t.name.qualifiers)
                .and_then(|s| match s {
                    ResolvedSymbol::DataItem(id) => ctx.layout.items.get(id.as_u32() as usize),
                    _ => None,
                })
                .is_some_and(|it| matches!(it.ty, HirType::Pointer | HirType::ProgramPointer))
    });
    if is_ptr_rhs || any_ptr_target {
        crate::m11_pointers::lower_set_pointer_to_value(targets, val_hir, span, out, ctx);
        return;
    }
    emit_scalar_set_targets(targets, &val_hir, val_cat, span, out, ctx);
}

/// Intercepts `SET fp TO FUNCTION proto` when `value` is a bare function identifier rather than a data item.
///
/// # Arguments
///
/// * `targets` - Target [`DataRef`] slice.
/// * `value` - Right-hand [`Expr`].
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn try_lower_cobol2014_fn_ptr_set(
    targets: &[DataRef],
    value: &Expr,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) -> bool {
    let any_fp = targets.iter().any(|t| {
        t.modifier == DataRefModifier::Plain
            && matches!(
                ctx.symtab
                    .resolve_symbol_silent(ctx.scope, t.name.base, &t.name.qualifiers),
                Some(ResolvedSymbol::DataItem(id)) if ctx.layout.fn_ptr_items.contains(&id)
            )
    });
    let is_bare_fn_rhs = match value {
        Expr::Data(dref) => {
            dref.name.qualifiers.is_empty()
                && dref.subscripts.is_empty()
                && ctx
                    .symtab
                    .resolve_symbol_silent(ctx.scope, dref.name.base, &[])
                    .is_none()
        }
        Expr::FunctionCall {
            args, refmod: None, ..
        } => args.is_empty(),
        _ => false,
    };
    if any_fp && is_bare_fn_rhs {
        crate::m11_pointers::lower_set_to_entry(targets, value, span, out, ctx);
        return true;
    }
    false
}

/// Intercepts `SET cap-name TO integer-expr` when any target in `targets` is an `OCCURS DYNAMIC` `CAPACITY` item.
///
/// # Arguments
///
/// * `targets` - Target [`DataRef`] slice.
/// * `val_hir` - Lowered right-hand [`HirExpr`].
/// * `val_cat` - Right-hand [`DataCategory`].
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn try_lower_cobol2014_dyntbl_cap_set(
    targets: &[DataRef],
    val_hir: &HirExpr,
    val_cat: DataCategory,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) -> bool {
    let any_cap = targets.iter().any(|t| {
        t.modifier == DataRefModifier::Plain
            && matches!(
                ctx.symtab
                    .resolve_symbol_silent(ctx.scope, t.name.base, &t.name.qualifiers),
                Some(ResolvedSymbol::DataItem(id)) if ctx.layout.dyntbl_by_cap_item.contains_key(&id)
            )
    });
    if !any_cap {
        return false;
    }
    for t in targets {
        if let Some(ResolvedSymbol::DataItem(id)) =
            ctx.symtab
                .resolve_symbol_silent(ctx.scope, t.name.base, &t.name.qualifiers)
            && let Some(&table_item) = ctx.layout.dyntbl_by_cap_item.get(&id)
        {
            out.push(HirStmt::M20(Box::new(
                coblang_hir::HirM20Stmt::DynTableResize(Box::new(
                    coblang_hir::HirDynTableResizeStmt {
                        table_item,
                        mode: coblang_hir::HirDynTableResizeMode::Absolute,
                        operand: val_hir.clone(),
                        span,
                    },
                )),
            )));
        } else {
            emit_scalar_set_targets(core::slice::from_ref(t), val_hir, val_cat, span, out, ctx);
        }
    }
    true
}

/// Validates `OBJECT REFERENCE` modifiers/subtyping and emits [`coblang_hir::HirM20Stmt::OoSetRef`] for each target in `targets`.
///
/// # Arguments
///
/// * `targets` - Destination `OBJECT REFERENCE` [`DataRef`] slice.
/// * `src_hir` - Lowered source [`HirExpr`].
/// * `span` - Enclosing `SET` statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn emit_oo_set_ref_targets(
    targets: &[DataRef],
    src_hir: &HirExpr,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let src_oo = crate::oo_iso2002::infer_hir_expr_oo_ref_type(src_hir, ctx);
    for t in targets {
        if let Some(dst_pl) = resolve_place(t, ctx) {
            if let (Some(dst_oo), Some(s_oo)) = (
                crate::oo_iso2002::resolve_item_oo_ref_type(dst_pl.item, ctx),
                src_oo.as_ref(),
            ) {
                crate::oo_iso2002::validate_oo_ref_compatibility(&dst_oo, s_oo, "SET", t.span, ctx);
            }
            out.push(HirStmt::M20(Box::new(coblang_hir::HirM20Stmt::OoSetRef(
                Box::new((dst_pl, src_hir.clone(), span)),
            ))));
        }
    }
}

/// Lowers `SET fac-ref TO ClassName` when `value` names a `REPOSITORY` `CLASS` into a `"FACTORY-OBJECT"` inline invoke.
///
/// # Arguments
///
/// * `value` - Right-hand AST [`Expr`].
/// * `span` - Enclosing `SET` statement span.
/// * `ctx` - Unit lowering context.
pub(super) fn try_lower_set_factory_class_rhs(
    value: &Expr,
    span: SourceSpan,
    ctx: &UnitLowerCtx<'_>,
) -> Option<HirExpr> {
    let Expr::Data(dref) = value else {
        return None;
    };
    if !dref.name.qualifiers.is_empty()
        || !dref.subscripts.is_empty()
        || dref.refmod.is_some()
        || dref.modifier != DataRefModifier::Plain
        || ctx
            .symtab
            .resolve_symbol_silent(ctx.scope, dref.name.base, &[])
            .is_some()
    {
        return None;
    }
    let canon = ctx.interner.resolve_canonical(dref.name.base).unwrap_or("");
    let cls_ext = match ctx.oo_repo.by_internal.get(canon) {
        Some(crate::m20_xml_json_oo::OoRepoTarget::Class(ext)) => ext.clone(),
        _ => return None,
    };
    Some(HirExpr::M20(Box::new(
        coblang_hir::HirM20Expr::OoInlineInvoke(Box::new(coblang_hir::HirOoInlineInvokeExpr {
            receiver: coblang_hir::HirOoReceiver::FactoryClass(cls_ext),
            method_name: HirExpr::Const {
                value: HirConstValue::Bytes(b"FACTORY-OBJECT".to_vec()),
                span,
            },
            args: Vec::new(),
            return_ty: HirType::ObjectRef {
                class_sym: Some(dref.name.base),
            },
            span,
        })),
    )))
}

/// Lowers `SET <targets> TO ADDRESS OF {FH--FCD | FH--KEYDEF} [OF <file>]` (`$SET FCDREG`).
///
/// # Arguments
///
/// * `targets` - Target pointer or `ADDRESS OF` [`DataRef`] slice.
/// * `dref` - Right-hand `FH--FCD` / `FH--KEYDEF` [`DataRef`].
/// * `is_keydef` - `true` for `FH--KEYDEF`, `false` for `FH--FCD`.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_set_fh_reg_address(
    targets: &[DataRef],
    dref: &DataRef,
    is_keydef: bool,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let fc_opt = if let Some(&qsym) = dref.name.qualifiers.first() {
        ctx.symtab
            .resolve_symbol(ctx.scope, qsym, &[], dref.span, ctx.interner, ctx.sink)
            .and_then(|rs| match rs {
                ResolvedSymbol::File(fid) => Some(fid),
                _ => None,
            })
    } else if ctx.files.len() == 1 {
        ctx.files.first().map(|fc| fc.id)
    } else {
        None
    };
    let Some(fc_id) = fc_opt else {
        let lbl = ctx
            .interner
            .resolve_original(dref.name.base)
            .unwrap_or("FH--FCD");
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(dref.span),
            format!("`{lbl}` is not defined"),
        ));
        return;
    };
    let ptr_val = if is_keydef {
        coblang_hir::HirPointerValue::FileFhKeydef(fc_id)
    } else {
        coblang_hir::HirPointerValue::FileFhFcd(fc_id)
    };
    let mut resolved = Vec::with_capacity(targets.len());
    for t in targets {
        if let Some(pt) = crate::m11_pointers::resolve_pointer_set_target(t, ctx) {
            resolved.push(pt);
        }
    }
    if !resolved.is_empty() {
        out.push(HirStmt::SetPointer(Box::new(
            coblang_hir::HirSetPointerSpec {
                targets: resolved,
                value: ptr_val,
                span,
            },
        )));
    }
}
