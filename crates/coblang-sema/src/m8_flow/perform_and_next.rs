//! Cohesive `perform_and_next` submodule for `m8_flow`.

use super::evaluate_desugar::snapshot_bool_subject;
use super::set_desugar::{is_const_false_hir_cond, is_const_true_hir_cond};
use super::{
    LoweredEvalSubject, LoweredVaryingTier, VaryingResetOrder, alloc_i64_counter_place,
    alloc_temp_place, const_int_expr, emit_const_numlit_cond_warnings, stmts_contain_next_sentence,
};
use crate::lower_hir::{
    UnitLowerCtx, expand_condition_ref, is_condition_symbol_silent, lower_condition,
    lower_expr_with_cat, resolve_place,
};
use crate::typecheck::{EditedTargetPolicy, validate_arith_category};
use coblang_common::{DigitCount, ScaleFactor, SourceSpan};
use coblang_diag::{Diagnostic, DiagnosticCode};
use coblang_hir::{
    Comp6Mode, DataCategory, HirBinOp, HirCondition, HirExpr, HirLoopKind, HirLoopTest, HirRelOp,
    HirRounding, HirStmt, HirTruthValue, HirType, JustifiedSpec, Signedness,
};
use coblang_syntax::ast::{
    EvaluateObject, EvaluateSubject, EvaluateWhenBranch, Expr, PerformTestPosition,
    PerformVaryingClause, Sentence, Stmt,
};

/// Recursively checks a single AST [`Stmt`] for any reachable `Stmt::NextSentence`.
///
/// # Arguments
///
/// * `stmt` - AST statement to inspect.
#[must_use]
pub(super) fn stmt_contains_next_sentence(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::NextSentence { .. } => true,
        Stmt::If {
            then_body,
            else_body,
            ..
        } => stmts_contain_next_sentence(then_body) || stmts_contain_next_sentence(else_body),
        Stmt::PerformInline { body, .. } => stmts_contain_next_sentence(body),
        Stmt::Evaluate {
            branches,
            when_other,
            ..
        } => {
            branches
                .iter()
                .any(|b| stmts_contain_next_sentence(&b.body))
                || stmts_contain_next_sentence(when_other)
        }
        Stmt::Search {
            at_end, when_arms, ..
        } => {
            stmts_contain_next_sentence(at_end)
                || when_arms
                    .iter()
                    .any(|(_, b)| stmts_contain_next_sentence(b))
        }
        Stmt::Add { size_error, .. }
        | Stmt::Subtract { size_error, .. }
        | Stmt::Multiply { size_error, .. }
        | Stmt::Divide { size_error, .. }
        | Stmt::Compute { size_error, .. } => {
            stmts_contain_next_sentence(&size_error.on_size_error)
                || stmts_contain_next_sentence(&size_error.not_on_size_error)
        }
        Stmt::Accept { handlers, .. }
        | Stmt::Call { handlers, .. }
        | Stmt::Delete { handlers, .. }
        | Stmt::Display { handlers, .. }
        | Stmt::JsonGenerate { handlers, .. }
        | Stmt::JsonParse { handlers, .. }
        | Stmt::Read { handlers, .. }
        | Stmt::Return { handlers, .. }
        | Stmt::Rewrite { handlers, .. }
        | Stmt::Start { handlers, .. }
        | Stmt::StringVerb { handlers, .. }
        | Stmt::Unstring { handlers, .. }
        | Stmt::Write { handlers, .. }
        | Stmt::XmlGenerate { handlers, .. }
        | Stmt::XmlParse { handlers, .. } => {
            stmts_contain_next_sentence(&handlers.on_event)
                || stmts_contain_next_sentence(&handlers.not_on_event)
        }
        _ => false,
    }
}

/// Emits `-Wunreachable` (`WarningGroup::Unreachable`) on statements following an unconditional
///
/// control transfer (`GO TO`, `GOBACK`, `STOP RUN`, `EXIT PROGRAM/SECTION/PARAGRAPH`) within a
/// paragraph or section sentence list, exempting plain `CONTINUE` (`syn_misc/0023`).
///
/// # Arguments
///
/// * `sentences` - Consecutive sentences inside one paragraph or section header block.
/// * `ctx` - Unit lowering context.
pub(super) fn check_unreachable_in_sentences(sentences: &[Sentence], ctx: &mut UnitLowerCtx<'_>) {
    let mut unreachable = false;
    let mut warned = false;
    for sent in sentences {
        for stmt in &sent.statements {
            if matches!(stmt, Stmt::Entry { .. }) {
                unreachable = false;
                warned = false;
                continue;
            }
            if unreachable
                && !warned
                && let Some(verb_lbl) = unreachable_stmt_verb_label(stmt)
            {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    coblang_diag::WarningGroup::Unreachable,
                    Some(stmt.span()),
                    format!("unreachable statement '{verb_lbl}'"),
                ));
                warned = true;
            }
            if is_unconditional_transfer_stmt(stmt) {
                unreachable = true;
                warned = false;
            }
        }
    }
}

/// Returns `true` when `stmt` unconditionally transfers control out of sequential fallthrough.
///
/// # Arguments
///
/// * `stmt` - Inspected AST [`Stmt`].
#[must_use]
pub(super) const fn is_unconditional_transfer_stmt(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::GoTo {
            depending_on: None, ..
        }
        | Stmt::GoToEntry {
            depending_on: None, ..
        }
        | Stmt::Goback { .. }
        | Stmt::Stop {
            kind: coblang_syntax::ast::StopKind::Run(_),
            ..
        } => true,
        Stmt::Exit { kind, .. } => !matches!(kind, coblang_syntax::ast::ExitKind::PlainEndpoint),
        _ => false,
    }
}

/// Returns the display verb label for `-Wunreachable`, or `None` for plain `CONTINUE` (`after_seconds: None`).
///
/// # Arguments
///
/// * `stmt` - Unreachable AST [`Stmt`].
#[must_use]
pub(super) const fn unreachable_stmt_verb_label(stmt: &Stmt) -> Option<&'static str> {
    match stmt {
        Stmt::Continue {
            after_seconds: None,
            ..
        } => None,
        Stmt::Continue {
            after_seconds: Some(_),
            ..
        } => Some("CONTINUE AFTER"),
        Stmt::Display { .. } => Some("DISPLAY"),
        Stmt::Move { .. } => Some("MOVE"),
        Stmt::Compute { .. } => Some("COMPUTE"),
        Stmt::Add { .. } => Some("ADD"),
        Stmt::Subtract { .. } => Some("SUBTRACT"),
        Stmt::Multiply { .. } => Some("MULTIPLY"),
        Stmt::Divide { .. } => Some("DIVIDE"),
        Stmt::Call { .. } => Some("CALL"),
        Stmt::PerformInline { .. } | Stmt::PerformOutofLine { .. } => Some("PERFORM"),
        Stmt::If { .. } => Some("IF"),
        Stmt::Evaluate { .. } => Some("EVALUATE"),
        Stmt::Set { .. } => Some("SET"),
        Stmt::GoTo { .. } | Stmt::GoToEntry { .. } => Some("GO TO"),
        Stmt::Stop { .. } => Some("STOP"),
        Stmt::Goback { .. } => Some("GOBACK"),
        Stmt::Exit { .. } => Some("EXIT"),
        _ => Some("STATEMENT"),
    }
}

/// Emits constant-condition warnings (`PERFORM FOREVER` / `NEVER` / `ONCE`) for `PERFORM UNTIL`.
///
/// # Arguments
///
/// * `until` - Lowered loop termination [`HirCondition`].
/// * `test_before` - Loop test timing (`Before` vs `After`).
/// * `cond_span` - Source span of the `UNTIL` condition.
/// * `ctx` - Unit lowering context.
pub(super) fn emit_perform_until_const_warnings(
    until: &HirCondition,
    test_before: HirLoopTest,
    cond_span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    emit_const_numlit_cond_warnings(until, cond_span, ctx);
    if is_const_false_hir_cond(until, ctx.interner) {
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            coblang_diag::WarningGroup::Additional,
            Some(cond_span),
            String::from("PERFORM FOREVER since UNTIL is always FALSE"),
        ));
    } else if is_const_true_hir_cond(until, ctx.interner) {
        let msg = if test_before == HirLoopTest::Before {
            "PERFORM NEVER since UNTIL is always TRUE"
        } else {
            "PERFORM ONCE since UNTIL is always TRUE"
        };
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            coblang_diag::WarningGroup::Additional,
            Some(cond_span),
            String::from(msg),
        ));
    }
}

/// Emits a `PERFORM <count> TIMES` counted loop into `out`.
///
/// # Arguments
///
/// * `count_ast` - AST repetition count expression.
/// * `wrapped_body` - Lowered loop body statements.
/// * `trace_s` - Whether `-ftraceall` statement tracing is active.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn emit_perform_times_loop(
    count_ast: &Expr,
    wrapped_body: Vec<HirStmt>,
    trace_s: bool,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let (count_expr, cat) = lower_expr_with_cat(count_ast, ctx);
    validate_arith_category(
        cat,
        EditedTargetPolicy::StrictNumeric,
        count_ast.span(),
        ctx.sink,
    );
    if trace_s {
        out.push(crate::m13_exceptions::make_trace_stmt_hook("PERFORM", span));
        out.push(crate::m13_exceptions::make_trace_auto_guard(false, span));
    }
    let cnt_place = alloc_i64_counter_place(span, ctx);
    out.push(HirStmt::AssignArith {
        targets: vec![(cnt_place.clone(), HirRounding::Truncate)],
        expr: count_expr,
        on_size_error: Vec::new(),
        not_on_size_error: Vec::new(),
        span,
    });
    let zero = const_int_expr("0", span, ctx);
    let one = const_int_expr("1", span, ctx);
    let dec_step = HirStmt::AssignArith {
        targets: vec![(cnt_place.clone(), HirRounding::Truncate)],
        expr: HirExpr::Binary {
            op: HirBinOp::Sub,
            lhs: Box::new(HirExpr::Place(cnt_place.clone())),
            rhs: Box::new(one),
            span,
        },
        on_size_error: Vec::new(),
        not_on_size_error: Vec::new(),
        span,
    };
    out.push(HirStmt::Loop {
        kind: HirLoopKind::UserPerform,
        test_before: HirLoopTest::Before,
        until: HirCondition::Compare {
            op: HirRelOp::Le,
            lhs: HirExpr::Place(cnt_place),
            rhs: zero,
        },
        body: wrapped_body,
        cycle_step: vec![dec_step],
        span,
    });
    if trace_s {
        out.push(crate::m13_exceptions::make_trace_auto_guard(true, span));
    }
}

/// Maps AST [`PerformTestPosition`] to [`HirLoopTest`].
///
/// # Arguments
///
/// * `pos` - AST `Before` or `After` test position.
#[must_use]
pub(super) const fn map_test_pos(pos: PerformTestPosition) -> HirLoopTest {
    match pos {
        PerformTestPosition::Before => HirLoopTest::Before,
        PerformTestPosition::After => HirLoopTest::After,
    }
}

/// Lowers 1..N `PERFORM VARYING ... AFTER ...` tiers per ANS X3.23-1974 / X3.23-1985 Figures 1 (`Before`) & 2 (`After`).
///
/// # Arguments
///
/// * `test_pos` - `Before` vs `After` loop test mode.
/// * `clauses` - Ordered `VARYING` + `AFTER` clauses.
/// * `core_body` - User loop body statements.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn emit_perform_varying(
    test_pos: PerformTestPosition,
    clauses: &[PerformVaryingClause],
    core_body: Vec<HirStmt>,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let mut tiers = Vec::with_capacity(clauses.len());
    for vc in clauses {
        let (from_expr, _) = lower_expr_with_cat(&vc.from, ctx);
        let (by_expr, _) = lower_expr_with_cat(&vc.by, ctx);
        let until = lower_condition(&vc.until, ctx);
        if let Some(counter) = resolve_place(&vc.counter, ctx) {
            tiers.push(LoweredVaryingTier {
                counter,
                from_expr,
                by_expr,
                until,
            });
        }
    }

    let Some((first, rest)) = tiers.split_first() else {
        out.extend(core_body);
        return;
    };
    let reset_order = if ctx.dialect.base_dialect.is_pre_cobol85() {
        VaryingResetOrder::PreCobol85ResetBeforeStep
    } else {
        VaryingResetOrder::Iso85StepBeforeReset
    };

    match test_pos {
        PerformTestPosition::Before => {
            // Initialize ALL counters v_1..v_k in order up front.
            for tier in &tiers {
                out.push(make_counter_init_stmt(tier, span));
            }
            out.push(build_varying_before_tier(
                first,
                rest,
                HirLoopKind::UserPerform,
                reset_order,
                core_body,
                span,
            ));
        }
        PerformTestPosition::After => {
            // ANSI-85 Figure 2 (`TEST AFTER`): initialize v_1 up front; each outer tier initializes v_{i+1} at top.
            out.push(make_counter_init_stmt(first, span));
            out.push(build_varying_after_tier(
                first,
                rest,
                HirLoopKind::UserPerform,
                core_body,
                span,
            ));
        }
    }
}

/// Builds recursive `TEST BEFORE` nested [`HirStmt::Loop`] for `(cur, rest)`.
///
/// # Arguments
///
/// * `cur` - Current `VARYING` or `AFTER` tier.
/// * `rest` - Remaining inner `AFTER` tiers.
/// * `kind` - `UserPerform` for outermost tier, `InternalAfterTier` for inner tiers.
/// * `reset_order` - Pre-COBOL-85 vs ANSI-85+ inner counter reset ordering.
/// * `core_body` - Innermost user statements.
/// * `span` - Statement span.
#[must_use]
pub(super) fn build_varying_before_tier(
    cur: &LoweredVaryingTier,
    rest: &[LoweredVaryingTier],
    kind: HirLoopKind,
    reset_order: VaryingResetOrder,
    core_body: Vec<HirStmt>,
    span: SourceSpan,
) -> HirStmt {
    let mut cycle_step = Vec::with_capacity(rest.len() + 1);
    match reset_order {
        VaryingResetOrder::PreCobol85ResetBeforeStep => {
            if let Some(immediate_inner) = rest.first() {
                cycle_step.push(make_counter_init_stmt(immediate_inner, span));
            }
            cycle_step.push(make_counter_step_stmt(cur, span));
        }
        VaryingResetOrder::Iso85StepBeforeReset => {
            cycle_step.push(make_counter_step_stmt(cur, span));
            for inner in rest {
                cycle_step.push(make_counter_init_stmt(inner, span));
            }
        }
    }
    let body = if let Some((next_tier, tail)) = rest.split_first() {
        vec![build_varying_before_tier(
            next_tier,
            tail,
            HirLoopKind::InternalAfterTier,
            reset_order,
            core_body,
            span,
        )]
    } else {
        core_body
    };
    HirStmt::Loop {
        kind,
        test_before: HirLoopTest::Before,
        until: cur.until.clone(),
        body,
        cycle_step,
        span,
    }
}

/// Builds recursive `TEST AFTER` nested [`HirStmt::Loop`] for `(cur, rest)`.
///
/// # Arguments
///
/// * `cur` - Current `VARYING` or `AFTER` tier.
/// * `rest` - Remaining inner `AFTER` tiers.
/// * `kind` - `UserPerform` for outermost tier, `InternalAfterTier` for inner tiers.
/// * `core_body` - Innermost user statements.
/// * `span` - Statement span.
#[must_use]
pub(super) fn build_varying_after_tier(
    cur: &LoweredVaryingTier,
    rest: &[LoweredVaryingTier],
    kind: HirLoopKind,
    core_body: Vec<HirStmt>,
    span: SourceSpan,
) -> HirStmt {
    let cycle_step = vec![make_counter_step_stmt(cur, span)];
    let body = if let Some((next_tier, tail)) = rest.split_first() {
        vec![
            make_counter_init_stmt(next_tier, span),
            build_varying_after_tier(
                next_tier,
                tail,
                HirLoopKind::InternalAfterTier,
                core_body,
                span,
            ),
        ]
    } else {
        core_body
    };
    HirStmt::Loop {
        kind,
        test_before: HirLoopTest::After,
        until: cur.until.clone(),
        body,
        cycle_step,
        span,
    }
}

/// Creates `counter = from_expr` initialization [`HirStmt`] for a `VARYING` tier.
///
/// # Arguments
///
/// * `tier` - Lowered varying tier.
/// * `span` - Statement span.
#[must_use]
pub(super) fn make_counter_init_stmt(tier: &LoweredVaryingTier, span: SourceSpan) -> HirStmt {
    HirStmt::AssignArith {
        targets: vec![(tier.counter.clone(), HirRounding::Truncate)],
        expr: tier.from_expr.clone(),
        on_size_error: Vec::new(),
        not_on_size_error: Vec::new(),
        span,
    }
}

/// Creates `counter = counter + by_expr` augmentation [`HirStmt`] for a `VARYING` tier.
///
/// # Arguments
///
/// * `tier` - Lowered varying tier.
/// * `span` - Statement span.
#[must_use]
pub(super) fn make_counter_step_stmt(tier: &LoweredVaryingTier, span: SourceSpan) -> HirStmt {
    let dst = tier.counter.clone();
    let next_expr = HirExpr::Binary {
        op: HirBinOp::Add,
        lhs: Box::new(HirExpr::Place(dst.clone())),
        rhs: Box::new(tier.by_expr.clone()),
        span,
    };
    HirStmt::AssignArith {
        targets: vec![(dst, HirRounding::Truncate)],
        expr: next_expr,
        on_size_error: Vec::new(),
        not_on_size_error: Vec::new(),
        span,
    }
}

/// Extracts the primary [`SourceSpan`] of the last stacked `WHEN` alternative in `branch`.
///
/// # Arguments
///
/// * `branch` - AST `WHEN` branch.
/// * `fallback` - Enclosing `EVALUATE` span used for `WHEN ANY`.
#[must_use]
pub(super) fn evaluate_branch_when_span(
    branch: &EvaluateWhenBranch,
    fallback: SourceSpan,
) -> SourceSpan {
    branch
        .alternatives
        .last()
        .and_then(|tup| tup.first())
        .map_or(fallback, |obj| match obj {
            EvaluateObject::Any => fallback,
            EvaluateObject::Range { low, .. } => low.span(),
            EvaluateObject::Condition(c) => crate::m13_exceptions::condition_span(c),
        })
}

/// Evaluates and snapshots a single `EVALUATE` selection subject.
///
/// # Arguments
///
/// * `subj` - AST selection subject.
/// * `span` - Enclosing `EVALUATE` span.
/// * `out` - Pre-`IF` setup statement accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn prepare_evaluate_subject(
    subj: &EvaluateSubject,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) -> LoweredEvalSubject {
    match subj {
        EvaluateSubject::Condition(c) => {
            crate::typecheck::validate_condition_diagnostics_with_folding(
                c,
                (ctx.scope, ctx.symtab),
                &ctx.layout.items,
                &ctx.layout.conditions_88,
                ctx.dialect.constant_folding,
                ctx.interner,
                ctx.sink,
            );
            let hc = lower_condition(c, ctx);
            if !matches!(c, coblang_syntax::ast::Condition::BooleanConst { .. }) {
                emit_const_numlit_cond_warnings(&hc, crate::m13_exceptions::condition_span(c), ctx);
            }
            let folded = if is_const_true_hir_cond(&hc, ctx.interner) {
                HirCondition::BoolConst(HirTruthValue::True)
            } else if is_const_false_hir_cond(&hc, ctx.interner) {
                HirCondition::BoolConst(HirTruthValue::False)
            } else {
                hc
            };
            snapshot_bool_subject(folded, span, out, ctx)
        }
        EvaluateSubject::Expr(Expr::Data(dref)) if is_condition_symbol_silent(dref, ctx) => {
            let hc = expand_condition_ref(dref, ctx);
            snapshot_bool_subject(hc, span, out, ctx)
        }
        EvaluateSubject::Expr(expr) => {
            let (h_expr, cat) = lower_expr_with_cat(expr, ctx);
            if matches!(
                h_expr,
                HirExpr::Binary { .. }
                    | HirExpr::Neg(_)
                    | HirExpr::CallFunction { .. }
                    | HirExpr::M12Call(_)
            ) {
                let tmp_ty = if cat == DataCategory::Numeric {
                    let d38 = DigitCount::try_new(38).unwrap_or(DigitCount::ONE);
                    let s18 = ScaleFactor::try_new(18).unwrap_or(ScaleFactor::ZERO);
                    HirType::PackedDecimal {
                        digits: d38,
                        scale: s18,
                        sign: Signedness::Signed,
                        unsigned_comp6: Comp6Mode::StandardComp3,
                    }
                } else {
                    HirType::Alphanumeric {
                        byte_len: 256,
                        justified: JustifiedSpec::Left,
                    }
                };
                let tmp = alloc_temp_place(tmp_ty, span, ctx);
                if cat == DataCategory::Numeric {
                    out.push(HirStmt::AssignArith {
                        targets: vec![(tmp.clone(), HirRounding::Truncate)],
                        expr: h_expr,
                        on_size_error: Vec::new(),
                        not_on_size_error: Vec::new(),
                        span,
                    });
                } else {
                    out.push(HirStmt::Move {
                        src: h_expr,
                        dst: tmp.clone(),
                        span,
                    });
                }
                LoweredEvalSubject::Value(HirExpr::Place(tmp))
            } else {
                LoweredEvalSubject::Value(h_expr)
            }
        }
    }
}
