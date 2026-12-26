//! Milestone M8 control-flow and `SET` / `EVALUATE` / `PERFORM` semantic desugaring helpers.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Submodule `evaluate_desugar` of `m8_flow`.
mod evaluate_desugar;
/// Submodule `perform_and_next` of `m8_flow`.
mod perform_and_next;
/// Submodule `set_desugar` of `m8_flow`.
mod set_desugar;

use crate::lower_hir::{UnitLowerCtx, lower_condition, lower_expr_with_cat};
use crate::symbols::ResolvedSymbol;
use crate::typecheck::validate_set_action;
use coblang_common::{
    ByteOffset, DataItemId, DigitCount, LevelNumber, ProcedureId, ScaleFactor, SourceSpan,
};
use coblang_diag::{Diagnostic, DiagnosticCode};
use coblang_hir::{
    BinaryEndianness, ExceptionCheckMask, HirCondition, HirConstValue, HirDataItem, HirDecimalSign,
    HirExpr, HirFlowExitKind, HirLoopKind, HirLoopTest, HirPlace, HirStmt, HirStorageSection,
    HirTruthValue, HirType, JustifiedSpec, Signedness, TruncationPolicy,
};
use coblang_syntax::ast::{
    DataRef, DataRefModifier, EvaluateSubject, EvaluateWhenBranch, Expr, NegationMode,
    PerformControl, QualifiedName, Sentence, SetAction, Stmt, SubscriptItem,
};

use self::evaluate_desugar::build_when_tuple_condition;
use self::perform_and_next::{
    check_unreachable_in_sentences, emit_perform_times_loop, emit_perform_until_const_warnings,
    emit_perform_varying, evaluate_branch_when_span, map_test_pos, prepare_evaluate_subject,
    stmt_contains_next_sentence,
};
use self::set_desugar::{
    eval_const_dec_cmp, is_const_false_hir_cond, is_const_true_hir_cond, lower_single_set_action,
    rel_op_diag_label,
};

/// Returns `true` if any statement inside `stmts` (stopping at nested sentence boundaries, which cannot occur)
/// contains an explicit `NEXT SENTENCE` transfer.
///
/// # Arguments
///
/// * `stmts` - AST statement slice of a period-terminated `Sentence`.
#[must_use]
pub(crate) fn stmts_contain_next_sentence(stmts: &[Stmt]) -> bool {
    stmts.iter().any(stmt_contains_next_sentence)
}

/// Lowers a slice of AST [`Sentence`]s, wrapping sentences that use `NEXT SENTENCE` in [`HirStmt::Sentence`].
///
/// # Arguments
///
/// * `sentences` - AST sentence slice.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_sentence_list(
    sentences: &[Sentence],
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<HirStmt> {
    check_unreachable_in_sentences(sentences, ctx);
    let mut out = Vec::new();
    for sent in sentences {
        if stmts_contain_next_sentence(&sent.statements) {
            let mut body = Vec::new();
            crate::m13_exceptions::lower_stmt_slice_with_trace_cont(
                &sent.statements,
                &mut body,
                ctx,
            );
            out.push(HirStmt::Sentence {
                body,
                span: sent.span,
            });
        } else {
            crate::m13_exceptions::lower_stmt_slice_with_trace_cont(
                &sent.statements,
                &mut out,
                ctx,
            );
        }
    }
    out
}

/// Allocates an unnamed compiler-internal `WORKING-STORAGE` temporary item and returns its [`HirPlace`].
///
/// # Arguments
///
/// * `ty` - Resolved [`HirType`] for the temporary item.
/// * `span` - Originating statement span.
/// * `ctx` - Unit lowering context.
#[must_use]
pub(crate) fn alloc_temp_place(
    ty: HirType,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirPlace {
    let id = DataItemId::new(u32::try_from(ctx.layout.items.len()).unwrap_or(0));
    let total_byte_size = ty.static_byte_size().max(1);
    ctx.layout.items.push(HirDataItem {
        id,
        scope: ctx.scope,
        name: None,
        level: LevelNumber::Independent77,
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty: ty.clone(),
        byte_offset: ByteOffset::ZERO,
        total_byte_size,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span,
    });
    HirPlace {
        item: id,
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: ty,
        check_mask: ExceptionCheckMask::NONE,
        span,
    }
}

/// Synthesizes an 8-byte native signed integer temporary [`HirPlace`] in `WORKING-STORAGE`.
///
/// # Arguments
///
/// * `span` - Originating statement span.
/// * `ctx` - Unit lowering context.
#[must_use]
pub(crate) fn alloc_i64_counter_place(span: SourceSpan, ctx: &mut UnitLowerCtx<'_>) -> HirPlace {
    let digits = DigitCount::try_new(18).unwrap_or(DigitCount::ONE);
    alloc_temp_place(
        HirType::BinaryInt {
            byte_width: 8,
            digits,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        span,
        ctx,
    )
}

/// Builds a decimal integer constant [`HirExpr`] (`"0"` or `"1"`).
///
/// # Arguments
///
/// * `key` - Pre-interned integer key (`"0"` or `"1"`).
/// * `span` - Source span.
/// * `ctx` - Unit lowering context.
#[must_use]
pub(crate) fn const_int_expr(
    key: &'static str,
    span: SourceSpan,
    ctx: &UnitLowerCtx<'_>,
) -> HirExpr {
    HirExpr::Const {
        value: HirConstValue::Decimal {
            text: ctx.builtins_get(key),
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span,
    }
}

/// Lowers `PERFORM` (`Once`, `Times`, `Until`, and `Varying ... After ...`) around `core_body`.
///
/// # Arguments
/// Lowers an inline `PERFORM ... END-PERFORM` statement, evaluating `UNTIL` before `body` so
/// constant-`UNTIL` warnings precede body diagnostics and `TEST BEFORE UNTIL TRUE` downgrades `body`.
///
/// # Arguments
///
/// * `control` - AST [`PerformControl`] specification.
/// * `body` - Inline loop body statements.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn emit_perform_inline_with_dead_check(
    control: &PerformControl,
    body: &[Stmt],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if let PerformControl::Until {
        test_pos,
        condition,
    } = control
    {
        let trace_s = crate::m13_exceptions::unit_may_trace_stmts(ctx);
        let test_before = map_test_pos(*test_pos);
        let cond_span = crate::m13_exceptions::condition_span(condition);
        let until = lower_condition(condition, ctx);
        if !matches!(
            condition,
            coblang_syntax::ast::Condition::BooleanConst { .. }
        ) {
            emit_perform_until_const_warnings(&until, test_before, cond_span, ctx);
        }
        let is_dead_body =
            test_before == HirLoopTest::Before && is_const_true_hir_cond(&until, ctx.interner);
        let mut core_body = Vec::new();
        if is_dead_body {
            crate::lower_hir::run_in_dead_branch(ctx, |c| {
                crate::lower_hir::lower_stmt_slice(body, &mut core_body, c);
            });
        } else {
            crate::lower_hir::lower_stmt_slice(body, &mut core_body, ctx);
        }
        if trace_s {
            out.push(crate::m13_exceptions::make_trace_stmt_hook("PERFORM", span));
            if test_before == HirLoopTest::Before {
                out.push(crate::m13_exceptions::make_trace_stmt_hook(
                    "UNTIL", cond_span,
                ));
            }
            out.push(crate::m13_exceptions::make_trace_auto_guard(false, span));
        }
        let mut body_stmts = if trace_s {
            let mut wrapped = vec![crate::m13_exceptions::make_trace_auto_guard(true, span)];
            wrapped.extend(core_body);
            wrapped.push(crate::m13_exceptions::make_trace_auto_guard(false, span));
            wrapped
        } else {
            core_body
        };
        let mut cycle_step = Vec::new();
        if trace_s {
            if test_before == HirLoopTest::Before {
                cycle_step.push(crate::m13_exceptions::make_trace_stmt_hook(
                    "UNTIL", cond_span,
                ));
            } else {
                body_stmts.push(crate::m13_exceptions::make_trace_stmt_hook(
                    "UNTIL", cond_span,
                ));
            }
        }
        out.push(HirStmt::Loop {
            kind: HirLoopKind::UserPerform,
            test_before,
            until,
            body: body_stmts,
            cycle_step,
            span,
        });
        if trace_s {
            out.push(crate::m13_exceptions::make_trace_auto_guard(true, span));
        }
        return;
    }
    let mut b = Vec::new();
    crate::lower_hir::lower_stmt_slice(body, &mut b, ctx);
    emit_perform_control_loop(control, b, span, out, ctx);
}

/// Lowers out-of-line and counted/varying `PERFORM` loop structures into [`HirStmt::Loop`].
///
/// # Arguments
/// * `control` - Parsed `PERFORM` iteration control specification.
/// * `core_body` - Lowered loop body statements.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn emit_perform_control_loop(
    control: &PerformControl,
    core_body: Vec<HirStmt>,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let trace_s = crate::m13_exceptions::unit_may_trace_stmts(ctx);
    let wrap_loop_body = |body: Vec<HirStmt>| -> Vec<HirStmt> {
        if !trace_s {
            return body;
        }
        let is_out_of_line =
            body.len() == 1 && matches!(body.first(), Some(HirStmt::PerformRange { .. }));
        if is_out_of_line {
            return body;
        }
        let mut wrapped = vec![crate::m13_exceptions::make_trace_auto_guard(true, span)];
        wrapped.extend(body);
        wrapped.push(crate::m13_exceptions::make_trace_auto_guard(false, span));
        wrapped
    };

    match control {
        PerformControl::Once => {
            out.extend(core_body);
        }
        PerformControl::Times(count_ast) => {
            emit_perform_times_loop(
                count_ast,
                wrap_loop_body(core_body),
                trace_s,
                span,
                out,
                ctx,
            );
        }
        PerformControl::Until {
            test_pos,
            condition,
        } => {
            let test_before = map_test_pos(*test_pos);
            let cond_span = crate::m13_exceptions::condition_span(condition);
            let until = lower_condition(condition, ctx);
            if !matches!(
                condition,
                coblang_syntax::ast::Condition::BooleanConst { .. }
            ) {
                emit_perform_until_const_warnings(&until, test_before, cond_span, ctx);
            }
            if trace_s {
                out.push(crate::m13_exceptions::make_trace_stmt_hook("PERFORM", span));
                if test_before == HirLoopTest::Before {
                    out.push(crate::m13_exceptions::make_trace_stmt_hook(
                        "UNTIL", cond_span,
                    ));
                }
                out.push(crate::m13_exceptions::make_trace_auto_guard(false, span));
            }
            let mut body_stmts = wrap_loop_body(core_body);
            let mut cycle_step = Vec::new();
            if trace_s {
                if test_before == HirLoopTest::Before {
                    cycle_step.push(crate::m13_exceptions::make_trace_stmt_hook(
                        "UNTIL", cond_span,
                    ));
                } else {
                    body_stmts.push(crate::m13_exceptions::make_trace_stmt_hook(
                        "UNTIL", cond_span,
                    ));
                }
            }
            out.push(HirStmt::Loop {
                kind: HirLoopKind::UserPerform,
                test_before,
                until,
                body: body_stmts,
                cycle_step,
                span,
            });
            if trace_s {
                out.push(crate::m13_exceptions::make_trace_auto_guard(true, span));
            }
        }
        PerformControl::Varying { test_pos, clauses } => {
            if trace_s {
                out.push(crate::m13_exceptions::make_trace_stmt_hook("PERFORM", span));
                out.push(crate::m13_exceptions::make_trace_auto_guard(false, span));
            }
            emit_perform_varying(
                *test_pos,
                clauses,
                wrap_loop_body(core_body),
                span,
                out,
                ctx,
            );
            if trace_s {
                out.push(crate::m13_exceptions::make_trace_auto_guard(true, span));
            }
        }
    }
}

/// Resolved counter, initial expression, step expression, and termination condition for one `VARYING`/`AFTER` tier.
struct LoweredVaryingTier {
    /// Validated counter place.
    counter: HirPlace,
    /// Initial `FROM` expression.
    from_expr: HirExpr,
    /// Step `BY` expression.
    by_expr: HirExpr,
    /// `UNTIL` termination condition.
    until: HirCondition,
}

/// Era-specific reset/step sequence for `PERFORM VARYING ... AFTER` tiers (`TEST BEFORE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VaryingResetOrder {
    /// Pre-COBOL-85 (`COBOL-60`..=`COBOL-74`): reset immediate inner `AFTER` variable to `FROM` *before* stepping `cur`.
    PreCobol85ResetBeforeStep,
    /// ANSI X3.23-1985+ (`COBOL-85`..=`COBOL-2023`): step `cur` *before* resetting inner `AFTER` variables.
    Iso85StepBeforeReset,
}

/// Prepared `EVALUATE` selection subject (either boolean truth value or comparable expression).
enum LoweredEvalSubject {
    /// Constant `EVALUATE TRUE` or `EVALUATE FALSE`.
    ConstBool(HirTruthValue),
    /// Runtime boolean condition stored in a 1-byte `0`/`1` flag place.
    RuntimeBool(HirPlace),
    /// Value expression (snapshotted into a temporary place if computed).
    Value(HirExpr),
}

/// Desugars multi-subject `EVALUATE ... ALSO ... WHEN ... THRU ... WHEN OTHER` into nested [`HirStmt::If`].
///
/// # Arguments
///
/// * `subjects` - AST selection subjects.
/// * `branches` - AST `WHEN` branches.
/// * `when_other` - AST `WHEN OTHER` fallback statements.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_evaluate_stmt(
    subjects: &[EvaluateSubject],
    branches: &[EvaluateWhenBranch],
    when_other: &[Stmt],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let trace_s = crate::m13_exceptions::unit_may_trace_stmts(ctx);
    if trace_s {
        out.push(crate::m13_exceptions::make_trace_stmt_hook(
            "EVALUATE", span,
        ));
        out.push(crate::m13_exceptions::make_trace_auto_guard(false, span));
    }

    let mut lowered_subjects = Vec::with_capacity(subjects.len());
    for subj in subjects {
        lowered_subjects.push(prepare_evaluate_subject(subj, span, out, ctx));
    }

    let mut lowered_branches = Vec::with_capacity(branches.len());
    let mut prior_branch_always_true = false;
    for branch in branches {
        let mut branch_cond: Option<HirCondition> = None;
        let mut all_tuples_false = true;
        let mut any_tuple_true = false;
        for tuple in &branch.alternatives {
            let tup_cond = build_when_tuple_condition(&lowered_subjects, tuple, span, ctx);
            if !is_const_false_hir_cond(&tup_cond, ctx.interner) {
                all_tuples_false = false;
            }
            if is_const_true_hir_cond(&tup_cond, ctx.interner) {
                any_tuple_true = true;
            }
            branch_cond = Some(match branch_cond {
                None => tup_cond,
                Some(prev) => HirCondition::Or(Box::new(prev), Box::new(tup_cond)),
            });
        }
        let branch_is_dead = prior_branch_always_true || all_tuples_false;
        if any_tuple_true {
            prior_branch_always_true = true;
        }
        let mut then_body = Vec::new();
        if trace_s {
            then_body.push(crate::m13_exceptions::make_trace_auto_guard(true, span));
        }
        if branch_is_dead {
            crate::lower_hir::run_in_dead_branch(ctx, |c| {
                crate::m13_exceptions::lower_stmt_slice_with_trace_cont(
                    &branch.body,
                    &mut then_body,
                    c,
                );
            });
        } else {
            crate::m13_exceptions::lower_stmt_slice_with_trace_cont(
                &branch.body,
                &mut then_body,
                ctx,
            );
        }
        if trace_s {
            then_body.push(crate::m13_exceptions::make_trace_auto_guard(false, span));
        }
        let cond = branch_cond.unwrap_or(HirCondition::BoolConst(HirTruthValue::False));
        let w_span = evaluate_branch_when_span(branch, span);
        lowered_branches.push((cond, then_body, w_span));
    }

    let mut fallback = Vec::new();
    if trace_s && !when_other.is_empty() {
        fallback.push(crate::m13_exceptions::make_trace_auto_guard(true, span));
    }
    if prior_branch_always_true {
        crate::lower_hir::run_in_dead_branch(ctx, |c| {
            crate::m13_exceptions::lower_stmt_slice_with_trace_cont(when_other, &mut fallback, c);
        });
    } else {
        crate::m13_exceptions::lower_stmt_slice_with_trace_cont(when_other, &mut fallback, ctx);
    }
    if trace_s && !when_other.is_empty() {
        fallback.push(crate::m13_exceptions::make_trace_auto_guard(false, span));
    }

    for (cond, then_body, w_span) in lowered_branches.into_iter().rev() {
        let if_stmt = HirStmt::If {
            cond,
            then_body,
            else_body: fallback,
            span: w_span,
        };
        fallback = if trace_s {
            vec![
                crate::m13_exceptions::make_trace_stmt_hook("WHEN", w_span),
                if_stmt,
            ]
        } else {
            vec![if_stmt]
        };
    }

    out.extend(fallback);
    if trace_s {
        out.push(crate::m13_exceptions::make_trace_auto_guard(true, span));
    }
}

/// Normalized `WHEN` selection object with `WHEN [NOT] cond-88` promoted to `Condition`.
enum NormalizedWhenObject<'a> {
    /// `WHEN ANY` wildcard.
    Any,
    /// Boolean condition (`TRUE`, `FALSE`, relational/class/sign, or level-`88` condition-name).
    Condition(Box<HirCondition>),
    /// Value or `low THRU high` range comparison.
    Range {
        /// Optional `NOT` prefix.
        negated: NegationMode,
        /// Lower bound (or exact value) expression.
        low: &'a Expr,
        /// Optional `THRU` upper bound expression.
        high: Option<&'a Expr>,
    },
}

/// Lowers all sub-operations of a `SET` statement (`88` `TRUE`/`FALSE`, switches, and `INDEX` arithmetic).
///
/// # Arguments
///
/// * `actions` - AST `SET` sub-operations.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_set_actions(
    actions: &[SetAction],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    for act in actions {
        let is_repo_proto_entry = match act {
            SetAction::ToEntry { entry: rhs, .. } | SetAction::ToValue { value: rhs, .. } => {
                match rhs {
                    Expr::Data(dref) => {
                        dref.modifier == DataRefModifier::Plain
                            && dref.name.qualifiers.is_empty()
                            && dref.subscripts.is_empty()
                            && dref.refmod.is_none()
                            && (ctx.repo_scope.program_imports.contains_key(&dref.name.base)
                                || ctx.repo_scope.udf_imports.contains_key(&dref.name.base)
                                || ctx
                                    .interner
                                    .resolve_canonical(dref.name.base)
                                    .is_ok_and(|c| ctx.udf_sigs.contains_key(c)))
                            && ctx
                                .symtab
                                .resolve_symbol_silent(ctx.scope, dref.name.base, &[])
                                .is_none()
                    }
                    Expr::FunctionCall {
                        args, refmod: None, ..
                    } => args.is_empty(),
                    _ => false,
                }
            }
            _ => false,
        };
        let is_dyntbl_step = matches!(
            act,
            SetAction::StepIndex { targets, .. } if targets.iter().any(|t| {
                t.subscripts.is_empty()
                    && matches!(
                        ctx.symtab.resolve_symbol_silent(ctx.scope, t.name.base, &t.name.qualifiers),
                        Some(ResolvedSymbol::DataItem(id))
                            if ctx.layout.dyntbl_by_table_item.contains_key(&id)
                                || ctx.layout.dyntbl_by_cap_item.contains_key(&id)
                    )
            })
        );
        if !is_repo_proto_entry && !is_dyntbl_step {
            validate_set_action(
                act,
                ctx.scope,
                &ctx.layout.items,
                ctx.symtab,
                ctx.interner,
                ctx.sink,
            );
        }
        lower_single_set_action(act, span, out, ctx);
    }
}

/// Constructs the [`HirPlace`] for a level-`88`'s parent item, inheriting any subscripts written on `cond_ref`.
///
/// # Arguments
///
/// * `parent_id` - Parent conditional variable [`DataItemId`].
/// * `cond_ref` - Level-`88` reference (possibly subscripted).
/// * `ctx` - Unit lowering context.
#[must_use]
pub(crate) fn build_parent_place_with_subscripts(
    parent_id: DataItemId,
    cond_ref: &DataRef,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirPlace {
    ctx.referenced_items.insert(parent_id);
    let (byte_offset, dimensions, ty) = ctx.layout.items.get(parent_id.as_u32() as usize).map_or(
        (
            ByteOffset::new(0),
            Vec::new(),
            HirType::Alphanumeric {
                byte_len: 1,
                justified: JustifiedSpec::Left,
            },
        ),
        |it| (it.byte_offset, it.dimensions.clone(), it.ty.clone()),
    );
    let subscripts = cond_ref
        .subscripts
        .iter()
        .enumerate()
        .map(|(i, sub)| {
            let stride = dimensions.get(i).map_or(1, |d| d.element_byte_stride);
            let expr = match sub {
                SubscriptItem::Expr(e) => lower_expr_with_cat(e, ctx).0,
                SubscriptItem::AllWildcard(sp) => const_int_expr("1", *sp, ctx),
            };
            (expr, stride)
        })
        .collect();
    HirPlace {
        item: parent_id,
        static_offset: byte_offset,
        subscripts,
        refmod: None,
        effective_ty: ty,
        check_mask: ExceptionCheckMask::NONE,
        span: cond_ref.span,
    }
}

/// Emits `-Wconstant-numlit-expression` (`WarningGroup::StrictTyping`) diagnostics for constant
/// numeric-literal relational comparisons inside `cond`.
///
/// # Arguments
///
/// * `cond` - Lowered [`HirCondition`].
/// * `span` - Condition source span.
/// * `ctx` - Shared unit lowering context.
pub(crate) fn emit_const_numlit_cond_warnings(
    cond: &HirCondition,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match cond {
        HirCondition::Not(inner) => emit_const_numlit_cond_warnings(inner, span, ctx),
        HirCondition::And(lhs, rhs) | HirCondition::Xor(lhs, rhs) | HirCondition::Or(lhs, rhs) => {
            emit_const_numlit_cond_warnings(lhs, span, ctx);
            emit_const_numlit_cond_warnings(rhs, span, ctx);
        }
        HirCondition::Compare { op, lhs, rhs } => {
            if let (
                HirExpr::Const {
                    value: HirConstValue::Decimal { text: lt, .. },
                    ..
                },
                HirExpr::Const {
                    value: HirConstValue::Decimal { text: rt, .. },
                    ..
                },
                Some(res),
            ) = (lhs, rhs, eval_const_dec_cmp(*op, lhs, rhs, ctx.interner))
            {
                let l_raw = ctx.interner.resolve_original(*lt).unwrap_or("");
                let r_raw = ctx.interner.resolve_original(*rt).unwrap_or("");
                let op_lbl = rel_op_diag_label(*op);
                let tf_lbl = if res { "TRUE" } else { "FALSE" };
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    coblang_diag::WarningGroup::ConstantNumlitExpression,
                    Some(span),
                    format!(
                        "expression '{}' {op_lbl} '{}' is always {tf_lbl}",
                        l_raw.trim(),
                        r_raw.trim()
                    ),
                ));
            }
        }
        _ => {}
    }
}

/// Extracts the enclosing `SECTION` [`coblang_common::SymbolId`] from `ctx.active_proc_label` when present.
///
/// # Arguments
///
/// * `ctx` - Unit lowering context.
#[must_use]
pub(crate) fn current_section_symbol(
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<coblang_common::SymbolId> {
    if ctx.active_proc_label.is_empty() {
        return None;
    }
    let sec_name = ctx
        .active_proc_label
        .rsplit_once(" OF ")
        .map_or(ctx.active_proc_label.as_str(), |(_, sec)| sec);
    ctx.interner.intern(sec_name).ok()
}

/// Resolves an out-of-line `PERFORM` `(start_proc, end_proc)` pair, expanding `SECTION` targets to `section_end`.
///
/// # Arguments
///
/// * `start` - Start procedure name.
/// * `thru` - Optional `THRU` procedure name.
/// * `ctx` - Unit lowering context.
#[must_use]
pub(crate) fn resolve_perform_proc_bounds(
    start: &QualifiedName,
    thru: Option<&QualifiedName>,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<(ProcedureId, ProcedureId)> {
    let cur_sec = current_section_symbol(ctx);
    let start_p = ctx.symtab.resolve_procedure_in_section(
        crate::symbols::SectionProcedureLookup {
            scope: ctx.scope,
            name: start.base,
            section_qual: start.qualifiers.first().copied(),
            current_section: cur_sec,
            emit_goto_warnings: false,
            span: start.span,
        },
        ctx.interner,
        ctx.sink,
    )?;
    crate::m13_exceptions::validate_declarative_proc_ref(
        ctx.decl_region,
        crate::m13_exceptions::ProcRefTransferKind::Perform,
        start_p,
        start.base,
        ctx.normal_proc_cnt,
        start.span,
        ctx,
    );
    let raw_end = if let Some(t) = thru {
        let ep = ctx.symtab.resolve_procedure_in_section(
            crate::symbols::SectionProcedureLookup {
                scope: ctx.scope,
                name: t.base,
                section_qual: t.qualifiers.first().copied(),
                current_section: cur_sec,
                emit_goto_warnings: false,
                span: t.span,
            },
            ctx.interner,
            ctx.sink,
        )?;
        crate::m13_exceptions::validate_declarative_proc_ref(
            ctx.decl_region,
            crate::m13_exceptions::ProcRefTransferKind::Perform,
            ep,
            t.base,
            ctx.normal_proc_cnt,
            t.span,
            ctx,
        );
        ep
    } else {
        start_p
    };
    let expanded_end = ctx
        .section_ends
        .get(raw_end.as_u32() as usize)
        .copied()
        .unwrap_or(raw_end);
    Some((start_p, expanded_end))
}

/// Resolves `ALTER` `(from_proc, to_proc)` pairs into [`ProcedureId`] tuples.
///
/// # Arguments
///
/// * `pairs` - AST `(from_proc, to_proc)` pairs.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_alter_stmt(
    pairs: &[(QualifiedName, QualifiedName)],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let alter_disp = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::AlterStatement)
        .copied()
        .unwrap_or(
            if matches!(
                ctx.dialect.base_dialect,
                coblang_common::Dialect::Gnu
                    | coblang_common::Dialect::Default
                    | coblang_common::Dialect::Cobol85
                    | coblang_common::Dialect::MicroFocus
                    | coblang_common::Dialect::Acu
                    | coblang_common::Dialect::XOpen
            ) {
                coblang_diag::FeatureDisposition::Obsolete
            } else {
                coblang_diag::FeatureDisposition::Ok
            },
        );
    if alter_disp == coblang_diag::FeatureDisposition::Obsolete {
        let lbl = ctx.dialect.base_dialect.display_label();
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0002Obsolete,
            coblang_diag::WarningGroup::Obsolete,
            Some(span),
            format!("ALTER is obsolete in {lbl}"),
        ));
    } else if matches!(
        alter_disp,
        coblang_diag::FeatureDisposition::Unconformable | coblang_diag::FeatureDisposition::Error
    ) {
        let lbl = ctx.dialect.base_dialect.display_label();
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(span),
            format!("ALTER statement does not conform to {lbl}"),
        ));
    }
    let cur_sec = current_section_symbol(ctx);
    let mut resolved = Vec::with_capacity(pairs.len());
    for (p1, p2) in pairs {
        let r1 = ctx.symtab.resolve_procedure_in_section(
            crate::symbols::SectionProcedureLookup {
                scope: ctx.scope,
                name: p1.base,
                section_qual: p1.qualifiers.first().copied(),
                current_section: cur_sec,
                emit_goto_warnings: false,
                span: p1.span,
            },
            ctx.interner,
            ctx.sink,
        );
        let r2 = ctx.symtab.resolve_procedure_in_section(
            crate::symbols::SectionProcedureLookup {
                scope: ctx.scope,
                name: p2.base,
                section_qual: p2.qualifiers.first().copied(),
                current_section: cur_sec,
                emit_goto_warnings: false,
                span: p2.span,
            },
            ctx.interner,
            ctx.sink,
        );
        if let (Some(id1), Some(id2)) = (r1, r2) {
            crate::m13_exceptions::validate_declarative_proc_ref(
                ctx.decl_region,
                crate::m13_exceptions::ProcRefTransferKind::GoToOrAlter,
                id1,
                p1.base,
                ctx.normal_proc_cnt,
                p1.span,
                ctx,
            );
            crate::m13_exceptions::validate_declarative_proc_ref(
                ctx.decl_region,
                crate::m13_exceptions::ProcRefTransferKind::GoToOrAlter,
                id2,
                p2.base,
                ctx.normal_proc_cnt,
                p2.span,
                ctx,
            );
            resolved.push((id1, id2));
        }
    }
    out.push(HirStmt::Alter {
        pairs: resolved,
        span,
    });
}

/// Maps non-return `EXIT` variants (`Paragraph`, `Section`, `PerformBreak`, `PerformCycle`) to [`HirStmt::FlowExit`].
///
/// # Arguments
///
/// * `kind` - [`HirFlowExitKind`] variant.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
pub(crate) fn emit_flow_exit(kind: HirFlowExitKind, span: SourceSpan, out: &mut Vec<HirStmt>) {
    out.push(HirStmt::FlowExit { kind, span });
}
