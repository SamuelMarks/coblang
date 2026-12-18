//! Milestone M8 control-flow and `SET` / `EVALUATE` / `PERFORM` semantic desugaring helpers.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use coblang_common::{
    ByteOffset, DataItemId, DigitCount, LevelNumber, ProcedureId, ScaleFactor, SourceSpan,
};
use coblang_diag::{Diagnostic, DiagnosticCode};
use coblang_hir::{
    BinaryEndianness, Comp6Mode, DataCategory, ExceptionCheckMask, HirBinOp, HirCondition,
    HirConstValue, HirDataItem, HirDecimalSign, HirEnvTargetKind, HirExpr, HirFigurative,
    HirFlowExitKind, HirLoopKind, HirLoopTest, HirPlace, HirRelOp, HirRounding, HirStmt,
    HirStorageSection, HirTruthValue, HirType, JustifiedSpec, Signedness, TruncationPolicy,
};
use coblang_syntax::ast::{
    DataRef, DataRefModifier, EvaluateObject, EvaluateSubject, EvaluateWhenBranch, Expr,
    NegationMode, PerformControl, PerformTestPosition, PerformVaryingClause, QualifiedName,
    Sentence, SetAction, StepDirection, Stmt, SubscriptItem, TruthValue,
};

use crate::lower_hir::{
    UnitLowerCtx, apply_polarity, expand_condition_ref, is_condition_symbol_silent,
    lower_condition, lower_expr_with_cat, resolve_place,
};
use crate::symbols::ResolvedSymbol;
use crate::typecheck::{EditedTargetPolicy, validate_arith_category, validate_set_action};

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

/// Recursively checks a single AST [`Stmt`] for any reachable `Stmt::NextSentence`.
///
/// # Arguments
///
/// * `stmt` - AST statement to inspect.
#[must_use]
fn stmt_contains_next_sentence(stmt: &Stmt) -> bool {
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

/// Emits `-Wunreachable` (`WarningGroup::Unreachable`) on statements following an unconditional
///
/// control transfer (`GO TO`, `GOBACK`, `STOP RUN`, `EXIT PROGRAM/SECTION/PARAGRAPH`) within a
/// paragraph or section sentence list, exempting plain `CONTINUE` (`syn_misc/0023`).
///
/// # Arguments
///
/// * `sentences` - Consecutive sentences inside one paragraph or section header block.
/// * `ctx` - Unit lowering context.
fn check_unreachable_in_sentences(sentences: &[Sentence], ctx: &mut UnitLowerCtx<'_>) {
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
const fn is_unconditional_transfer_stmt(stmt: &Stmt) -> bool {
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
const fn unreachable_stmt_verb_label(stmt: &Stmt) -> Option<&'static str> {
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

/// Emits constant-condition warnings (`PERFORM FOREVER` / `NEVER` / `ONCE`) for `PERFORM UNTIL`.
///
/// # Arguments
///
/// * `until` - Lowered loop termination [`HirCondition`].
/// * `test_before` - Loop test timing (`Before` vs `After`).
/// * `cond_span` - Source span of the `UNTIL` condition.
/// * `ctx` - Unit lowering context.
fn emit_perform_until_const_warnings(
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
fn emit_perform_times_loop(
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
const fn map_test_pos(pos: PerformTestPosition) -> HirLoopTest {
    match pos {
        PerformTestPosition::Before => HirLoopTest::Before,
        PerformTestPosition::After => HirLoopTest::After,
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
fn emit_perform_varying(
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
fn build_varying_before_tier(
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
fn build_varying_after_tier(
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
fn make_counter_init_stmt(tier: &LoweredVaryingTier, span: SourceSpan) -> HirStmt {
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
fn make_counter_step_stmt(tier: &LoweredVaryingTier, span: SourceSpan) -> HirStmt {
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

/// Prepared `EVALUATE` selection subject (either boolean truth value or comparable expression).
enum LoweredEvalSubject {
    /// Constant `EVALUATE TRUE` or `EVALUATE FALSE`.
    ConstBool(HirTruthValue),
    /// Runtime boolean condition stored in a 1-byte `0`/`1` flag place.
    RuntimeBool(HirPlace),
    /// Value expression (snapshotted into a temporary place if computed).
    Value(HirExpr),
}

/// Extracts the primary [`SourceSpan`] of the last stacked `WHEN` alternative in `branch`.
///
/// # Arguments
///
/// * `branch` - AST `WHEN` branch.
/// * `fallback` - Enclosing `EVALUATE` span used for `WHEN ANY`.
#[must_use]
fn evaluate_branch_when_span(branch: &EvaluateWhenBranch, fallback: SourceSpan) -> SourceSpan {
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

/// Evaluates and snapshots a single `EVALUATE` selection subject.
///
/// # Arguments
///
/// * `subj` - AST selection subject.
/// * `span` - Enclosing `EVALUATE` span.
/// * `out` - Pre-`IF` setup statement accumulator.
/// * `ctx` - Unit lowering context.
fn prepare_evaluate_subject(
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

/// Snapshots a boolean `EVALUATE` subject into `ConstBool` or a 1-byte `0`/`1` flag place.
///
/// # Arguments
///
/// * `hc` - Lowered boolean condition.
/// * `span` - Enclosing `EVALUATE` span.
/// * `out` - Pre-`IF` setup statement accumulator.
/// * `ctx` - Unit lowering context.
fn snapshot_bool_subject(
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
fn build_when_tuple_condition(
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

/// Builds the comparison condition between a single `LoweredEvalSubject` and `EvaluateObject`.
///
/// # Arguments
///
/// * `subj` - Prepared selection subject.
/// * `obj` - AST `WHEN` object.
/// * `span` - Enclosing `EVALUATE` span.
/// * `ctx` - Unit lowering context.
fn match_subject_against_object(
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
fn build_evaluate_range_comparison(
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
fn match_runtime_bool_subject(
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

/// Lowers `SetAction::ToValue` (`SET idx/ptr/ADDRESS OF/obj TO value`).
///
/// # Arguments
///
/// * `targets` - Target [`DataRef`] slice.
/// * `value` - Right-hand [`Expr`].
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_set_to_value_action(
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
fn try_lower_cobol2014_fn_ptr_set(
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
fn try_lower_cobol2014_dyntbl_cap_set(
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
fn emit_oo_set_ref_targets(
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
fn try_lower_set_factory_class_rhs(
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
fn lower_set_fh_reg_address(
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
fn emit_scalar_set_targets(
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
fn extract_set_index_const_int(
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
fn lower_single_set_action(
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
fn lower_set_step_index(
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
fn lower_set_condition_88(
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

/// Evaluates whether `cond` is a compile-time constant `FALSE` expression (for `-Wadditional` `PERFORM FOREVER`).
///
/// # Arguments
///
/// * `cond` - Lowered [`HirCondition`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
#[must_use]
fn is_const_false_hir_cond(cond: &HirCondition, interner: &coblang_diag::SymbolInterner) -> bool {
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
fn is_const_true_hir_cond(cond: &HirCondition, interner: &coblang_diag::SymbolInterner) -> bool {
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
fn eval_const_dec_cmp(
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
fn parse_const_dec_expr(expr: &HirExpr, interner: &coblang_diag::SymbolInterner) -> Option<i128> {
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

/// Maps [`HirRelOp`] to the human-readable operator phrase used in `-Wconstant-numlit-expression`.
///
/// # Arguments
///
/// * `op` - Relational operator.
#[must_use]
const fn rel_op_diag_label(op: HirRelOp) -> &'static str {
    match op {
        HirRelOp::Eq => "EQUALS",
        HirRelOp::Ne => "NOT EQUALS",
        HirRelOp::Lt => "LESS THAN",
        HirRelOp::Le => "LESS OR EQUAL",
        HirRelOp::Gt => "GREATER THAN",
        HirRelOp::Ge => "GREATER OR EQUAL",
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
