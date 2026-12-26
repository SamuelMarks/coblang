//! Cohesive `set_desugar` submodule for `m8_flow`.

use super::build_parent_place_with_subscripts;
use super::evaluate_desugar::lower_set_to_value_action;
use crate::lower_hir::{UnitLowerCtx, lower_expr_with_cat, resolve_place};
use crate::symbols::ResolvedSymbol;
use coblang_common::SourceSpan;
use coblang_diag::{Diagnostic, DiagnosticCode};
use coblang_hir::{
    DataCategory, HirBinOp, HirCondition, HirConstValue, HirDecimalSign, HirEnvTargetKind, HirExpr,
    HirFigurative, HirRelOp, HirRounding, HirStmt, HirTruthValue, HirType,
};
use coblang_syntax::ast::{DataRef, DataRefModifier, Expr, SetAction, StepDirection, TruthValue};

/// Validates and lowers scalar/index `SET <target>... TO <val>` assignments.
///
/// # Arguments
///
/// * `targets` - Target AST data references.
/// * `val_hir` - Lowered RHS expression.
/// * `val_cat` - Data category of `val_hir`.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn emit_scalar_set_targets(
    targets: &[DataRef],
    val_hir: &HirExpr,
    val_cat: DataCategory,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let bad_fig_rhs = matches!(
        val_hir,
        HirExpr::Const {
            value: HirConstValue::Figurative(fig),
            ..
        } if *fig != HirFigurative::Zero
    );
    let non_int_const_rhs = matches!(
        val_hir,
        HirExpr::Const {
            value: HirConstValue::Bytes(_)
                | HirConstValue::NationalBytes(_)
                | HirConstValue::Utf8Bytes(_),
            ..
        }
    ) || matches!(
        val_hir,
        HirExpr::Const {
            value: HirConstValue::Decimal { scale, .. },
            ..
        } if scale.get() != 0
    );
    for target in targets {
        if let Some(dst_pl) = resolve_place(target, ctx) {
            let dst_cat = dst_pl.effective_ty.category();
            let bad_idx_rhs = dst_cat == DataCategory::Index
                && (non_int_const_rhs
                    || !matches!(
                        val_cat,
                        DataCategory::Index | DataCategory::Numeric | DataCategory::Alphanumeric
                    ));
            let valid_dst = matches!(
                dst_cat,
                DataCategory::Index | DataCategory::Numeric | DataCategory::BooleanBit
            ) || (dst_cat == DataCategory::Alphanumeric
                && val_cat == DataCategory::Index);
            if bad_fig_rhs || !valid_dst || bad_idx_rhs {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    String::from("invalid `SET` statement operand/target category"),
                ));
            } else if dst_cat == DataCategory::Index
                && let Some(&max_occ) = ctx.layout.indexed_by_max.get(&dst_pl.item)
                && let Some(const_int) = extract_set_index_const_int(val_hir, ctx.interner)
                && (const_int < 1 || const_int > i128::from(max_occ))
            {
                let idx_lbl = ctx
                    .interner
                    .resolve_original(target.name.base)
                    .unwrap_or("index");
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0004Truncate,
                    coblang_diag::WarningGroup::Obsolete,
                    Some(span),
                    format!("SET {idx_lbl} TO {const_int} is out of bounds"),
                ));
            }
            if dst_cat == DataCategory::Numeric {
                let trace_s = crate::m13_exceptions::unit_may_trace_stmts(ctx);
                if trace_s {
                    out.push(crate::m13_exceptions::make_trace_stmt_hook("SET", span));
                    out.push(crate::m13_exceptions::make_trace_auto_guard(false, span));
                }
                out.push(HirStmt::Move {
                    src: val_hir.clone(),
                    dst: dst_pl,
                    span,
                });
                if trace_s {
                    out.push(crate::m13_exceptions::make_trace_auto_guard(true, span));
                }
            } else {
                out.push(HirStmt::AssignArith {
                    targets: vec![(dst_pl, HirRounding::Truncate)],
                    expr: val_hir.clone(),
                    on_size_error: Vec::new(),
                    not_on_size_error: Vec::new(),
                    span,
                });
            }
        }
    }
}

/// Extracts a compile-time integer constant from `expr` for static `SET <index> TO <const>` range checks.
///
/// # Arguments
///
/// * `expr` - Lowered [`HirExpr`] right-hand side.
/// * `interner` - [`coblang_diag::SymbolInterner`] resolving digit strings.
#[must_use]
pub(super) fn extract_set_index_const_int(
    expr: &HirExpr,
    interner: &coblang_diag::SymbolInterner,
) -> Option<i128> {
    let HirExpr::Const { value, .. } = expr else {
        return None;
    };
    match value {
        HirConstValue::Decimal { text, sign, .. } => {
            let raw = interner.resolve_original(*text).unwrap_or("").trim();
            let is_neg = raw.starts_with('-') || (*sign == HirDecimalSign::Negative);
            let mag = raw.trim_start_matches(['+', '-']).parse::<i128>().ok()?;
            Some(if is_neg { -mag } else { mag })
        }
        _ => Some(0),
    }
}

/// Lowers one validated [`SetAction`] into [`HirStmt`]s (or `HighLevelOp("SET")` for M20 object refs).
///
/// # Arguments
///
/// * `act` - Single `SET` sub-operation.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_single_set_action(
    act: &SetAction,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match act {
        SetAction::ConditionState { targets, state } => {
            for target in targets {
                lower_set_condition_88(target, *state, span, out, ctx);
            }
        }
        SetAction::SwitchState { switch_name, state } => {
            if let Some(sw) = ctx
                .switches
                .iter()
                .find(|s| s.mnemonic == Some(*switch_name))
            {
                let h_state = match state {
                    TruthValue::True => HirTruthValue::True,
                    TruthValue::False => HirTruthValue::False,
                };
                out.push(HirStmt::SetSwitch {
                    switch_index: sw.index,
                    state: h_state,
                    span,
                });
            } else {
                let _ignored = ctx.symtab.resolve_symbol(
                    ctx.scope,
                    *switch_name,
                    &[],
                    span,
                    ctx.interner,
                    ctx.sink,
                );
                let kw = match state {
                    TruthValue::True => "ON",
                    TruthValue::False => "OFF",
                };
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0003Syntax,
                    Some(span),
                    format!("syntax error, unexpected {kw}"),
                ));
            }
        }
        SetAction::ToEntry { targets, entry } => {
            crate::m11_pointers::lower_set_to_entry(targets, entry, span, out, ctx);
        }
        SetAction::ToValue { targets, value } => {
            lower_set_to_value_action(targets, value, span, out, ctx);
        }
        SetAction::StepIndex {
            targets,
            direction,
            amount,
        } => {
            lower_set_step_index(targets, *direction, amount, span, out, ctx);
        }
        SetAction::LastExceptionOff => {
            out.push(HirStmt::SetLastExceptionOff { span });
        }
        SetAction::Environment { name, value } => {
            let (n_expr, _) = lower_expr_with_cat(name, ctx);
            let (v_expr, _) = lower_expr_with_cat(value, ctx);
            out.push(HirStmt::DisplayEnv {
                operands: vec![n_expr],
                target: HirEnvTargetKind::EnvironmentName,
                span,
            });
            out.push(HirStmt::DisplayEnv {
                operands: vec![v_expr],
                target: HirEnvTargetKind::EnvironmentValue,
                span,
            });
        }
        SetAction::ScreenAttributes { target, toggles } => {
            let screen_cat = ctx.screen_catalog.clone();
            crate::m19_screen::lower_m19_set_screen_attributes(
                target,
                toggles,
                span,
                &screen_cat,
                out,
                ctx,
            );
        }
        SetAction::SetLocale { category, source } => {
            crate::m09a_verbs::lower_set_locale_action(*category, source, span, out, ctx);
        }
        SetAction::FromLocale { targets, category } => {
            crate::m09a_verbs::lower_from_locale_action(targets, *category, span, out, ctx);
        }
    }
}

/// Lowers `SET target ... UP BY / DOWN BY amount` for index items and pointers.
///
/// # Arguments
///
/// * `targets` - Target index/pointer `DataRef`s.
/// * `direction` - `UP BY` or `DOWN BY` step direction.
/// * `amount` - Step delta expression.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_set_step_index(
    targets: &[DataRef],
    direction: StepDirection,
    amount: &Expr,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let (amt_hir, _) = lower_expr_with_cat(amount, ctx);
    let op = match direction {
        StepDirection::Up => HirBinOp::Add,
        StepDirection::Down => HirBinOp::Sub,
    };
    for target in targets {
        if target.modifier == DataRefModifier::AddressOf {
            crate::m11_pointers::lower_set_pointer_step(
                target,
                direction,
                amt_hir.clone(),
                span,
                out,
                ctx,
            );
            continue;
        }
        if target.subscripts.is_empty()
            && target.refmod.is_none()
            && let Some(ResolvedSymbol::DataItem(raw_id)) = ctx.symtab.resolve_symbol_silent(
                ctx.scope,
                target.name.base,
                &target.name.qualifiers,
            )
            && (ctx.layout.dyntbl_by_table_item.contains_key(&raw_id)
                || ctx.layout.dyntbl_by_cap_item.contains_key(&raw_id))
        {
            let table_item = ctx
                .layout
                .dyntbl_by_cap_item
                .get(&raw_id)
                .copied()
                .unwrap_or(raw_id);
            let mode = match direction {
                StepDirection::Up => coblang_hir::HirDynTableResizeMode::StepUp,
                StepDirection::Down => coblang_hir::HirDynTableResizeMode::StepDown,
            };
            out.push(HirStmt::M20(Box::new(
                coblang_hir::HirM20Stmt::DynTableResize(Box::new(
                    coblang_hir::HirDynTableResizeStmt {
                        table_item,
                        mode,
                        operand: amt_hir.clone(),
                        span,
                    },
                )),
            )));
            continue;
        }
        if let Some(dst_pl) = resolve_place(target, ctx) {
            if matches!(
                dst_pl.effective_ty,
                HirType::Pointer | HirType::ProgramPointer
            ) {
                crate::m11_pointers::lower_set_pointer_step(
                    target,
                    direction,
                    amt_hir.clone(),
                    span,
                    out,
                    ctx,
                );
                continue;
            }
            let expr = HirExpr::Binary {
                op,
                lhs: Box::new(HirExpr::Place(dst_pl.clone())),
                rhs: Box::new(amt_hir.clone()),
                span,
            };
            out.push(HirStmt::AssignArith {
                targets: vec![(dst_pl, HirRounding::Truncate)],
                expr,
                on_size_error: Vec::new(),
                not_on_size_error: Vec::new(),
                span,
            });
        }
    }
}

/// Lowers `SET cond-88 TO TRUE / FALSE` into a [`HirStmt::Move`] onto the parent conditional variable.
///
/// # Arguments
///
/// * `target` - Condition-88 `DataRef` (potentially carrying subscripts!).
/// * `state` - Desired `TRUE` or `FALSE` state.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_set_condition_88(
    target: &DataRef,
    state: TruthValue,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some(c88) = ctx
        .symtab
        .resolve_symbol(
            ctx.scope,
            target.name.base,
            &target.name.qualifiers,
            target.span,
            ctx.interner,
            ctx.sink,
        )
        .and_then(|res| match res {
            ResolvedSymbol::Condition88(idx) => ctx.layout.conditions_88.get(idx).cloned(),
            _ => None,
        })
    else {
        return;
    };
    let chosen_opt = match state {
        TruthValue::True => c88.ranges.first().map(|(lo, _)| lo.clone()),
        TruthValue::False => c88.false_value,
    };
    let Some(chosen_val) = chosen_opt else {
        return;
    };
    let dst_place = build_parent_place_with_subscripts(c88.parent_item, target, ctx);
    let val_incompatible = match dst_place.effective_ty.category() {
        DataCategory::Numeric => match &chosen_val {
            HirConstValue::Decimal { .. }
            | HirConstValue::Float(_)
            | HirConstValue::Figurative(HirFigurative::Zero) => false,
            HirConstValue::Bytes(_)
            | HirConstValue::NationalBytes(_)
            | HirConstValue::Utf8Bytes(_)
            | HirConstValue::Figurative(_) => true,
        },
        DataCategory::Alphabetic
        | DataCategory::Alphanumeric
        | DataCategory::AlphanumericEdited => {
            matches!(
                chosen_val,
                HirConstValue::Decimal { .. } | HirConstValue::Float(_)
            )
        }
        _ => false,
    };
    if val_incompatible {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from(
                "invalid `SET` statement: condition-name value conflicts with parent type",
            ),
        ));
        return;
    }
    crate::typecheck::validate_set_88_truncation(
        &chosen_val,
        &dst_place.effective_ty,
        ctx.interner,
        span,
        ctx.sink,
    );
    let trace_s = crate::m13_exceptions::unit_may_trace_stmts(ctx);
    if trace_s {
        out.push(crate::m13_exceptions::make_trace_stmt_hook("SET", span));
        out.push(crate::m13_exceptions::make_trace_auto_guard(false, span));
    }
    out.push(HirStmt::Move {
        src: HirExpr::Const {
            value: chosen_val,
            span,
        },
        dst: dst_place,
        span,
    });
    if trace_s {
        out.push(crate::m13_exceptions::make_trace_auto_guard(true, span));
    }
}

/// Evaluates whether `cond` is a compile-time constant `FALSE` expression (for `-Wadditional` `PERFORM FOREVER`).
///
/// # Arguments
///
/// * `cond` - Lowered [`HirCondition`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
#[must_use]
pub(super) fn is_const_false_hir_cond(
    cond: &HirCondition,
    interner: &coblang_diag::SymbolInterner,
) -> bool {
    match cond {
        HirCondition::BoolConst(HirTruthValue::False) => true,
        HirCondition::Not(inner) => is_const_true_hir_cond(inner, interner),
        HirCondition::And(lhs, rhs) => {
            is_const_false_hir_cond(lhs, interner) || is_const_false_hir_cond(rhs, interner)
        }
        HirCondition::Xor(lhs, rhs) => {
            (is_const_false_hir_cond(lhs, interner) && is_const_false_hir_cond(rhs, interner))
                || (is_const_true_hir_cond(lhs, interner) && is_const_true_hir_cond(rhs, interner))
        }
        HirCondition::Or(lhs, rhs) => {
            is_const_false_hir_cond(lhs, interner) && is_const_false_hir_cond(rhs, interner)
        }
        HirCondition::Compare { op, lhs, rhs } => {
            eval_const_dec_cmp(*op, lhs, rhs, interner) == Some(false)
        }
        _ => false,
    }
}

/// Evaluates whether `cond` is a compile-time constant `TRUE` expression.
///
/// # Arguments
///
/// * `cond` - Lowered [`HirCondition`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
#[must_use]
pub(super) fn is_const_true_hir_cond(
    cond: &HirCondition,
    interner: &coblang_diag::SymbolInterner,
) -> bool {
    match cond {
        HirCondition::BoolConst(HirTruthValue::True) => true,
        HirCondition::Not(inner) => is_const_false_hir_cond(inner, interner),
        HirCondition::And(lhs, rhs) => {
            is_const_true_hir_cond(lhs, interner) && is_const_true_hir_cond(rhs, interner)
        }
        HirCondition::Xor(lhs, rhs) => {
            (is_const_true_hir_cond(lhs, interner) && is_const_false_hir_cond(rhs, interner))
                || (is_const_false_hir_cond(lhs, interner) && is_const_true_hir_cond(rhs, interner))
        }
        HirCondition::Or(lhs, rhs) => {
            is_const_true_hir_cond(lhs, interner) || is_const_true_hir_cond(rhs, interner)
        }
        HirCondition::Compare { op, lhs, rhs } => {
            eval_const_dec_cmp(*op, lhs, rhs, interner) == Some(true)
        }
        _ => false,
    }
}

/// Evaluates a relational comparison between two decimal literal constants if both are compile-time constants.
///
/// # Arguments
///
/// * `op` - Relational operator.
/// * `lhs` - Left [`HirExpr`].
/// * `rhs` - Right [`HirExpr`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
#[must_use]
pub(super) fn eval_const_dec_cmp(
    op: HirRelOp,
    lhs: &HirExpr,
    rhs: &HirExpr,
    interner: &coblang_diag::SymbolInterner,
) -> Option<bool> {
    let lv = parse_const_dec_expr(lhs, interner)?;
    let rv = parse_const_dec_expr(rhs, interner)?;
    Some(match op {
        HirRelOp::Eq => lv == rv,
        HirRelOp::Ne => lv != rv,
        HirRelOp::Lt => lv < rv,
        HirRelOp::Le => lv <= rv,
        HirRelOp::Gt => lv > rv,
        HirRelOp::Ge => lv >= rv,
    })
}

/// Parses a compile-time integer/decimal [`HirExpr::Const`] into a scaled `(i128, u8)` value normalized to scale 18.
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
#[must_use]
pub(super) fn parse_const_dec_expr(
    expr: &HirExpr,
    interner: &coblang_diag::SymbolInterner,
) -> Option<i128> {
    let HirExpr::Const {
        value: HirConstValue::Decimal { text, scale, sign },
        ..
    } = expr
    else {
        return None;
    };
    let raw = interner.resolve_original(*text).unwrap_or("").trim();
    let is_neg = raw.starts_with('-') || (*sign == HirDecimalSign::Negative);
    let digits_only: String = raw
        .trim_start_matches(['+', '-'])
        .chars()
        .filter(char::is_ascii_digit)
        .collect();
    let mag: i128 = digits_only.parse().ok()?;
    let sc = u32::from(scale.get().max(0).cast_unsigned());
    if sc > 18 {
        return None;
    }
    let factor = 10_i128.pow(18 - sc);
    let scaled = mag.checked_mul(factor)?;
    Some(if is_neg { -scaled } else { scaled })
}

/// Maps [`HirRelOp`] to the human-readable operator phrase used in `-Wconstant-numlit-expression`.
///
/// # Arguments
///
/// * `op` - Relational operator.
#[must_use]
pub(super) const fn rel_op_diag_label(op: HirRelOp) -> &'static str {
    match op {
        HirRelOp::Eq => "EQUALS",
        HirRelOp::Ne => "NOT EQUALS",
        HirRelOp::Lt => "LESS THAN",
        HirRelOp::Le => "LESS OR EQUAL",
        HirRelOp::Gt => "GREATER THAN",
        HirRelOp::Ge => "GREATER OR EQUAL",
    }
}
