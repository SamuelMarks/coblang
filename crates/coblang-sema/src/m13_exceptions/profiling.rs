//! Cohesive `profiling` submodule for `m13_exceptions`.

use super::arith_and_bounds_ec::{dec_const_sym, stmt_primary_span};
use super::debug_and_trace::{is_any_synth_entry_para, make_rt_hook_stmt};
use super::profiling_ext::{maybe_push_io_sync, prepend_and_sync_handler};
use super::{
    ArithEcScratchPool, Iso2023TruncAssignReq, ProfBlockCtx, UnitDebugFeatureFlags,
    UnitDebugInstrumentationPlan,
};
use crate::lower_hir::UnitLowerCtx;
use coblang_common::{FileConnectorId, ProcedureId, ProgramUnitId, ScaleFactor, SourceSpan};
use coblang_hir::{
    ExceptionCheckMask, HirConstValue, HirDebugContents, HirDebugTraceStmt, HirDecimalSign,
    HirDeclRef, HirExpr, HirParagraph, HirPlace, HirRelOp, HirReturnMode, HirRounding, HirStmt,
    HirType, TruncationPolicy,
};
use coblang_pp::TurnCheckingState;
use coblang_rt_core::exceptions::ExceptionCode;
use std::collections::BTreeMap;

/// Extracts a literal `CALL` target name or `"(dynamic)"` for `-fprof`.
///
/// # Arguments
///
/// * `callee` - `CALL` target [`HirExpr`].
#[must_use]
pub(super) fn extract_call_prof_name(callee: &HirExpr) -> String {
    if let HirExpr::Const {
        value: HirConstValue::Bytes(bytes),
        ..
    } = callee
    {
        String::from_utf8_lossy(bytes).trim().to_owned()
    } else {
        String::from("(dynamic)")
    }
}

/// Wraps `Call`, `AltEntry`, `Jump`, `FlowExit`, and `Return` statements inside `stmts` with `-fprof` hooks.
///
/// # Arguments
///
/// * `stmts` - Input [`HirStmt`] block.
/// * `bctx` - Enclosing [`ProfBlockCtx`].
pub(super) fn instrument_prof_stmt_block(
    stmts: Vec<HirStmt>,
    bctx: &ProfBlockCtx<'_>,
) -> Vec<HirStmt> {
    let sec_name = bctx.sec_name;
    let par_name = bctx.par_name;
    let mut out = Vec::with_capacity(stmts.len());
    for stmt in stmts {
        match stmt {
            HirStmt::Sentence { body, span } => {
                out.push(HirStmt::Sentence {
                    body: instrument_prof_stmt_block(body, bctx),
                    span,
                });
            }
            HirStmt::If {
                cond,
                then_body,
                else_body,
                span,
            } => {
                out.push(HirStmt::If {
                    cond,
                    then_body: instrument_prof_stmt_block(then_body, bctx),
                    else_body: instrument_prof_stmt_block(else_body, bctx),
                    span,
                });
            }
            HirStmt::Loop {
                kind,
                test_before,
                until,
                body,
                cycle_step,
                span,
            } => {
                out.push(HirStmt::Loop {
                    kind,
                    test_before,
                    until,
                    body: instrument_prof_stmt_block(body, bctx),
                    cycle_step: instrument_prof_stmt_block(cycle_step, bctx),
                    span,
                });
            }
            HirStmt::AltEntry(spec) => {
                let ent_span = spec.span;
                let ent_str = bctx
                    .plan
                    .alt_entry_names
                    .get(&spec.entry_name)
                    .cloned()
                    .unwrap_or_default();
                out.push(HirStmt::AltEntry(spec));
                out.extend(bctx.reg_stmts.iter().cloned());
                out.push(make_rt_hook_stmt(
                    String::from("PROF:ENTER:0:ALT"),
                    String::from("\t\t"),
                    bctx.unit_decl_span,
                ));
                out.push(make_rt_hook_stmt(
                    String::from("PROF:ENTER:3:ALT"),
                    format!("{sec_name}\t{par_name}\t"),
                    bctx.par_span,
                ));
                out.push(make_rt_hook_stmt(
                    String::from("PROF:ENTER:1:ALT"),
                    format!("{sec_name}\t{par_name}\t{ent_str}"),
                    ent_span,
                ));
            }
            HirStmt::Call(mut spec) => {
                let c_span = spec.span;
                let callee_name = extract_call_prof_name(&spec.callee);
                spec.on_exception = instrument_prof_stmt_block(spec.on_exception, bctx);
                spec.not_on_exception = instrument_prof_stmt_block(spec.not_on_exception, bctx);
                out.push(HirStmt::Call(spec));
                let payload = format!("{sec_name}\t{par_name}\t{callee_name}");
                out.push(make_rt_hook_stmt(
                    String::from("PROF:ENTER:4"),
                    payload.clone(),
                    c_span,
                ));
                out.push(make_rt_hook_stmt(
                    String::from("PROF:LEAVE:4:0"),
                    payload,
                    c_span,
                ));
            }
            other => instrument_prof_exit_or_other_stmt(other, bctx, &mut out),
        }
    }
    out
}

/// Wraps `Jump`, `FlowExit`, and `Return` statements with `-fprof` leave/flush hooks or forwards plain statements unchanged.
///
/// # Arguments
///
/// * `stmt` - Non-branch/non-call [`HirStmt`].
/// * `bctx` - Enclosing [`ProfBlockCtx`].
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn instrument_prof_exit_or_other_stmt(
    stmt: HirStmt,
    bctx: &ProfBlockCtx<'_>,
    out: &mut Vec<HirStmt>,
) {
    let sec_name = bctx.sec_name;
    let par_name = bctx.par_name;
    match stmt {
        HirStmt::Jump {
            targets,
            depending_on,
            span,
        } => {
            out.push(make_rt_hook_stmt(
                String::from("PROF:LEAVE:3:0"),
                format!("{sec_name}\t{par_name}\t"),
                span,
            ));
            out.push(HirStmt::Jump {
                targets,
                depending_on,
                span,
            });
        }
        HirStmt::FlowExit { kind, span } => {
            if matches!(
                kind,
                coblang_hir::HirFlowExitKind::ExitParagraph
                    | coblang_hir::HirFlowExitKind::ExitSection
            ) {
                out.push(make_rt_hook_stmt(
                    String::from("PROF:LEAVE:3:0"),
                    format!("{sec_name}\t{par_name}\t"),
                    span,
                ));
            }
            out.push(HirStmt::FlowExit { kind, span });
        }
        HirStmt::Return { mode, code, span } => {
            if mode == HirReturnMode::StopRun {
                out.push(make_rt_hook_stmt(
                    String::from("PROF:FLUSH"),
                    String::new(),
                    span,
                ));
            } else {
                out.push(make_rt_hook_stmt(
                    String::from("PROF:LEAVE:0:1"),
                    String::from("\t\t"),
                    span,
                ));
            }
            out.push(HirStmt::Return { mode, code, span });
        }
        other => out.push(other),
    }
}

/// Returns `true` if any statement in `entry_stmts` or `procedures[..normal_proc_cnt]` carries a `TRACE:SET_CONT:0` hook.
///
/// # Arguments
///
/// * `entry_stmts` - Unit entry statements.
/// * `procedures` - Unit procedures.
/// * `normal_proc_cnt` - Exclusive upper bound of non-declarative procedures.
#[must_use]
pub(super) fn unit_has_set_trace_cont(
    entry_stmts: &[HirStmt],
    procedures: &[HirParagraph],
    normal_proc_cnt: u32,
) -> bool {
    block_has_set_trace_cont(entry_stmts)
        || procedures
            .iter()
            .take(normal_proc_cnt as usize)
            .any(|p| block_has_set_trace_cont(&p.statements))
}

/// Recursively checks `stmts` for a `TRACE:SET_CONT:0` [`HirStmt::DebugTrace`] hook.
///
/// # Arguments
///
/// * `stmts` - Statement slice to inspect.
#[must_use]
pub(super) fn block_has_set_trace_cont(stmts: &[HirStmt]) -> bool {
    stmts.iter().any(|st| match st {
        HirStmt::DebugTrace(dt) => dt.line_text == "__M13_RT__:TRACE:SET_CONT:0",
        HirStmt::Sentence { body, .. } | HirStmt::Loop { body, .. } => {
            block_has_set_trace_cont(body)
        }
        HirStmt::If {
            then_body,
            else_body,
            ..
        } => block_has_set_trace_cont(then_body) || block_has_set_trace_cont(else_body),
        _ => false,
    })
}

/// Instruments `entry_stmts` and `procedures` with `-ftrace` / `-ftraceall` / `$SET TRACE` runtime trace events.
///
/// # Arguments
///
/// * `entry_stmts` - Mutable pre-paragraph statement vector.
/// * `procedures` - Mutable unit procedure slice.
/// * `normal_proc_cnt` - Number of non-declarative procedures.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `hook_prefix` - `"TRACE:"` for unconditional CLI trace or `"TRACE:SET_"` for `$SET TRACE` candidates.
pub(super) fn apply_trace_instrumentation(
    entry_stmts: &mut Vec<HirStmt>,
    procedures: &mut [HirParagraph],
    normal_proc_cnt: u32,
    plan: &UnitDebugInstrumentationPlan,
    hook_prefix: &str,
) {
    let first_body_span = entry_stmts
        .iter()
        .find(|s| is_user_entry_stmt(s))
        .map(stmt_primary_span)
        .or_else(|| {
            procedures
                .iter()
                .take(normal_proc_cnt as usize)
                .next()
                .map(|p| p.span)
        })
        .unwrap_or(plan.unit_decl_span);
    let orig_entry = std::mem::take(entry_stmts);
    let mut new_entry = vec![make_rt_hook_stmt(
        format!("{hook_prefix}TOGGLE:2"),
        String::new(),
        plan.unit_decl_span,
    )];
    if let Some(decl_sp) = plan.decl_anchor_span {
        new_entry.push(make_rt_hook_stmt(
            format!("{hook_prefix}MOD_ENTRY_DECL"),
            plan.unit_orig_name.clone(),
            decl_sp,
        ));
    } else {
        new_entry.push(make_rt_hook_stmt(
            format!("{hook_prefix}EV:0"),
            plan.unit_orig_name.clone(),
            first_body_span,
        ));
    }
    new_entry.extend(instrument_trace_stmt_block(orig_entry, plan, hook_prefix));
    *entry_stmts = new_entry;

    for para in procedures.iter_mut().take(normal_proc_cnt as usize) {
        let p_orig = plan
            .proc_orig_names
            .get(&para.id)
            .cloned()
            .unwrap_or_default();
        let orig_body = std::mem::take(&mut para.statements);
        let mut p_body = Vec::new();
        if !is_any_synth_entry_para(&p_orig) {
            let kind_id = if para.kind == coblang_hir::HirProcKind::SectionHeader {
                1
            } else {
                2
            };
            p_body.push(make_rt_hook_stmt(
                format!("{hook_prefix}EV:{kind_id}"),
                p_orig,
                para.span,
            ));
        }
        p_body.extend(instrument_trace_stmt_block(orig_body, plan, hook_prefix));
        para.statements = p_body;
    }
}

/// Resolves `(trace_procs, trace_stmts)` for the active unit from CLI `-ftrace`/`-ftraceall`
/// and `$SET TRACE` / `$SET NOTRACE` directives.
///
/// # Arguments
///
/// * `ctx` - Active [`UnitLowerCtx`].
/// * `unit_span_opt` - Optional unit span used to bound scoped `$SET` directives.
#[must_use]
pub(super) fn resolve_unit_trace_modes(
    ctx: &UnitLowerCtx<'_>,
    unit_span_opt: Option<SourceSpan>,
) -> (bool, bool) {
    let mut trace_stmts = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::Traceall)
        == Some(&coblang_diag::FeatureDisposition::Ok);
    let mut trace_procs = trace_stmts
        || ctx
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::Trace)
            == Some(&coblang_diag::FeatureDisposition::Ok)
        || ctx
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::SetTrace)
            == Some(&coblang_diag::FeatureDisposition::Ok);
    if ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::SetNotrace)
        == Some(&coblang_diag::FeatureDisposition::Ok)
    {
        trace_procs = false;
        trace_stmts = false;
    }
    for rec in ctx.turn_directives {
        if let Some(us) = unit_span_opt
            && (rec.span.file_id != us.file_id
                || rec.span.start.as_u32() > us.start.as_u32().saturating_add(us.len.as_u32()))
        {
            continue;
        }
        for nm in &rec.exception_names {
            let up = nm.trim().to_ascii_uppercase();
            if matches!(up.as_str(), "TRACE" | "COB-TRACE") {
                match rec.state {
                    TurnCheckingState::Disabled => {
                        trace_procs = false;
                        trace_stmts = false;
                    }
                    TurnCheckingState::Enabled | TurnCheckingState::EnabledWithLocation => {
                        trace_procs = true;
                    }
                }
            } else if up == "NOTRACE" {
                trace_procs = false;
                trace_stmts = false;
            }
        }
    }
    (trace_procs, trace_stmts)
}

/// Returns `true` when `-ftrace` or `-ftraceall` procedure/statement tracing is enabled.
///
/// # Arguments
///
/// * `ctx` - Active [`UnitLowerCtx`].
#[must_use]
pub(super) fn unit_may_trace_procs(ctx: &UnitLowerCtx<'_>) -> bool {
    resolve_unit_trace_modes(ctx, None).0
}

/// Instruments `stmts` with `Entry:` (`AltEntry`), `Exit:` (`GOBACK`/`EXIT PROGRAM`), and `-ftraceall` verb events.
///
/// # Arguments
///
/// * `stmts` - Input [`HirStmt`] block.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `hook_prefix` - `"TRACE:"` or `"TRACE:SET_"`.
pub(super) fn instrument_trace_stmt_block(
    stmts: Vec<HirStmt>,
    plan: &UnitDebugInstrumentationPlan,
    hook_prefix: &str,
) -> Vec<HirStmt> {
    let mut auto_emit = plan
        .feature_flags
        .contains(UnitDebugFeatureFlags::TRACE_STMTS);
    instrument_trace_stmt_block_inner(stmts, plan, hook_prefix, &mut auto_emit)
}

/// Recursively instruments `stmts` for `-ftrace` / `-ftraceall`, honoring `TRACE:AUTO:{0|1}` guards.
///
/// # Arguments
///
/// * `stmts` - Input [`HirStmt`] block.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `hook_prefix` - `"TRACE:"` or `"TRACE:SET_"`.
/// * `auto_emit` - Mutable auto-trace state toggled by `TRACE:AUTO:{0|1}` markers.
pub(super) fn instrument_trace_stmt_block_inner(
    stmts: Vec<HirStmt>,
    plan: &UnitDebugInstrumentationPlan,
    hook_prefix: &str,
    auto_emit: &mut bool,
) -> Vec<HirStmt> {
    let mut out = Vec::with_capacity(stmts.len() * 2);
    for stmt in stmts {
        if let HirStmt::DebugTrace(ref dt) = stmt {
            if dt.line_text == "__M13_RT__:TRACE:AUTO:0" {
                *auto_emit = false;
                continue;
            }
            if dt.line_text == "__M13_RT__:TRACE:AUTO:1" {
                *auto_emit = plan
                    .feature_flags
                    .contains(UnitDebugFeatureFlags::TRACE_STMTS);
                continue;
            }
        }
        match stmt {
            HirStmt::Sentence { body, span } => {
                out.push(HirStmt::Sentence {
                    body: instrument_trace_stmt_block_inner(body, plan, hook_prefix, auto_emit),
                    span,
                });
            }
            HirStmt::If {
                cond,
                then_body,
                else_body,
                span,
            } => {
                maybe_push_auto_trace_verb(plan, *auto_emit, hook_prefix, "IF", span, &mut out);
                let mut then_auto = *auto_emit;
                let mut else_auto = *auto_emit;
                out.push(HirStmt::If {
                    cond,
                    then_body: instrument_trace_stmt_block_inner(
                        then_body,
                        plan,
                        hook_prefix,
                        &mut then_auto,
                    ),
                    else_body: instrument_trace_stmt_block_inner(
                        else_body,
                        plan,
                        hook_prefix,
                        &mut else_auto,
                    ),
                    span,
                });
            }
            HirStmt::Loop {
                kind,
                test_before,
                until,
                body,
                cycle_step,
                span,
            } => {
                let mut body_auto = *auto_emit;
                let mut step_auto = *auto_emit;
                out.push(HirStmt::Loop {
                    kind,
                    test_before,
                    until,
                    body: instrument_trace_stmt_block_inner(
                        body,
                        plan,
                        hook_prefix,
                        &mut body_auto,
                    ),
                    cycle_step: instrument_trace_stmt_block_inner(
                        cycle_step,
                        plan,
                        hook_prefix,
                        &mut step_auto,
                    ),
                    span,
                });
            }
            other => {
                instrument_trace_handler_or_leaf_stmt(
                    other,
                    plan,
                    hook_prefix,
                    *auto_emit,
                    &mut out,
                );
            }
        }
    }
    out
}

/// Instruments two paired handler blocks (`on_size_error`/`not_on_size_error` or `on_exception`/`not_on_exception`) under fresh `TRACE_STMTS` auto-emit flags.
///
/// # Arguments
///
/// * `first` - Primary event handler [`HirStmt`] block.
/// * `second` - Negated event handler [`HirStmt`] block.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `hook_prefix` - `"TRACE:"` or `"TRACE:SET_"`.
pub(super) fn instrument_trace_handler_pair(
    first: Vec<HirStmt>,
    second: Vec<HirStmt>,
    plan: &UnitDebugInstrumentationPlan,
    hook_prefix: &str,
) -> (Vec<HirStmt>, Vec<HirStmt>) {
    let trace_stmts = plan
        .feature_flags
        .contains(UnitDebugFeatureFlags::TRACE_STMTS);
    let mut first_auto = trace_stmts;
    let mut second_auto = trace_stmts;
    (
        instrument_trace_stmt_block_inner(first, plan, hook_prefix, &mut first_auto),
        instrument_trace_stmt_block_inner(second, plan, hook_prefix, &mut second_auto),
    )
}

/// Instruments arithmetic, `CALL`, `Return`, and leaf [`HirStmt`] variants for `-ftrace` / `-ftraceall`.
///
/// # Arguments
///
/// * `stmt` - Non-control-flow [`HirStmt`].
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `hook_prefix` - `"TRACE:"` or `"TRACE:SET_"`.
/// * `auto_emit` - Current auto-trace enablement state.
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn instrument_trace_handler_or_leaf_stmt(
    stmt: HirStmt,
    plan: &UnitDebugInstrumentationPlan,
    hook_prefix: &str,
    auto_emit: bool,
    out: &mut Vec<HirStmt>,
) {
    match stmt {
        HirStmt::AltEntry(spec) => {
            let ent_orig = plan
                .alt_entry_names
                .get(&spec.entry_name)
                .cloned()
                .unwrap_or_default();
            let ent_cmd = if plan
                .feature_flags
                .contains(UnitDebugFeatureFlags::TRACE_STMTS)
            {
                format!("{hook_prefix}EV:0")
            } else {
                format!("{hook_prefix}EV_CUR:0")
            };
            let ent_sp = spec.span;
            out.push(HirStmt::AltEntry(spec));
            out.push(make_rt_hook_stmt(ent_cmd, ent_orig, ent_sp));
        }
        HirStmt::AssignArith {
            targets,
            expr,
            on_size_error,
            not_on_size_error,
            span,
        } => {
            maybe_push_auto_trace_verb(plan, auto_emit, hook_prefix, "COMPUTE", span, out);
            let (on_size_error, not_on_size_error) =
                instrument_trace_handler_pair(on_size_error, not_on_size_error, plan, hook_prefix);
            out.push(HirStmt::AssignArith {
                targets,
                expr,
                on_size_error,
                not_on_size_error,
                span,
            });
        }
        HirStmt::DivideRemainder(mut spec) => {
            maybe_push_auto_trace_verb(plan, auto_emit, hook_prefix, "COMPUTE", spec.span, out);
            let (se, nse) = instrument_trace_handler_pair(
                spec.on_size_error,
                spec.not_on_size_error,
                plan,
                hook_prefix,
            );
            spec.on_size_error = se;
            spec.not_on_size_error = nse;
            out.push(HirStmt::DivideRemainder(spec));
        }
        HirStmt::Call(mut spec) => {
            maybe_push_auto_trace_verb(plan, auto_emit, hook_prefix, "CALL", spec.span, out);
            let (ex, nex) = instrument_trace_handler_pair(
                spec.on_exception,
                spec.not_on_exception,
                plan,
                hook_prefix,
            );
            spec.on_exception = ex;
            spec.not_on_exception = nex;
            out.push(HirStmt::Call(spec));
        }
        HirStmt::Return { mode, code, span } => {
            maybe_push_auto_trace_verb(
                plan,
                auto_emit,
                hook_prefix,
                return_mode_trace_label(mode),
                span,
                out,
            );
            if matches!(mode, HirReturnMode::Goback | HirReturnMode::ExitProgram) {
                out.push(make_rt_hook_stmt(
                    format!("{hook_prefix}EV_CUR:4"),
                    plan.unit_orig_name.clone(),
                    span,
                ));
            }
            out.push(HirStmt::Return { mode, code, span });
        }
        other => {
            if let Some(vname) = trace_verb_label(&other) {
                maybe_push_auto_trace_verb(
                    plan,
                    auto_emit,
                    hook_prefix,
                    vname,
                    stmt_primary_span(&other),
                    out,
                );
            }
            out.push(other);
        }
    }
}

/// Appends an `{hook_prefix}EV:3` verb hook when statement-level auto-tracing is active.
///
/// # Arguments
///
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `auto_emit` - Whether automatic statement tracing is currently unmasked.
/// * `hook_prefix` - `"TRACE:"` or `"TRACE:SET_"`.
/// * `verb` - Canonical `GnuCOBOL` verb label.
/// * `span` - Statement source span.
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn maybe_push_auto_trace_verb(
    plan: &UnitDebugInstrumentationPlan,
    auto_emit: bool,
    hook_prefix: &str,
    verb: &str,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
) {
    if plan
        .feature_flags
        .contains(UnitDebugFeatureFlags::TRACE_STMTS)
        && auto_emit
    {
        out.push(make_rt_hook_stmt(
            format!("{hook_prefix}EV:3"),
            String::from(verb),
            span,
        ));
    }
}

/// Maps a [`HirReturnMode`] to its `GnuCOBOL` `-ftraceall` verb label.
///
/// # Arguments
///
/// * `mode` - Return statement mode.
#[must_use]
pub(super) const fn return_mode_trace_label(mode: HirReturnMode) -> &'static str {
    match mode {
        HirReturnMode::StopRun => "STOP RUN",
        HirReturnMode::Goback => "GOBACK",
        HirReturnMode::ExitProgram => "EXIT PROGRAM",
    }
}

/// Maps a non-`Return` executable [`HirStmt`] to its `GnuCOBOL` `-ftraceall` verb label.
///
/// # Arguments
///
/// * `stmt` - Inspected [`HirStmt`].
#[must_use]
pub(super) const fn trace_verb_label(stmt: &HirStmt) -> Option<&'static str> {
    match stmt {
        HirStmt::Move { .. } => Some("MOVE"),
        HirStmt::AssignArith { .. } | HirStmt::DivideRemainder(_) => Some("COMPUTE"),
        HirStmt::Display { .. } | HirStmt::DisplayGuarded { .. } | HirStmt::DisplayEnv { .. } => {
            Some("DISPLAY")
        }
        HirStmt::Accept(_) => Some("ACCEPT"),
        HirStmt::PerformRange { .. } => Some("PERFORM"),
        HirStmt::Jump { .. } => Some("GO TO"),
        HirStmt::Call(_) => Some("CALL"),
        HirStmt::Cancel { .. } => Some("CANCEL"),
        HirStmt::Initialize { .. } => Some("INITIALIZE"),
        HirStmt::StringVerb(_) => Some("STRING"),
        HirStmt::Unstring(_) => Some("UNSTRING"),
        HirStmt::Inspect(_) => Some("INSPECT"),
        HirStmt::SetPointer(_) | HirStmt::SetSwitch { .. } => Some("SET"),
        HirStmt::FlowExit { .. } => Some("EXIT"),
        _ => None,
    }
}

/// Returns `true` when `stmt` represents an executable user statement rather than a
/// compiler-synthesized `SetTurn` or `__M13_RT__:*` runtime setup hook.
///
/// # Arguments
///
/// * `stmt` - Candidate [`HirStmt`].
#[must_use]
pub(super) fn is_user_entry_stmt(stmt: &HirStmt) -> bool {
    match stmt {
        HirStmt::SetTurn(_) => false,
        HirStmt::DebugTrace(d) => !d.line_text.starts_with("__M13_RT__:"),
        _ => true,
    }
}

/// Returns the non-negative high-order integer digit capacity (`0..=18`) of a fixed-point PIC target.
///
/// # Arguments
///
/// * `ty` - Target [`HirType`].
#[must_use]
pub(super) fn target_fixed_int_digits(ty: &HirType) -> Option<usize> {
    match ty {
        HirType::ZonedDecimal { digits, scale, .. }
        | HirType::PackedDecimal { digits, scale, .. }
        | HirType::BinaryInt {
            digits,
            scale,
            trunc: TruncationPolicy::TruncateToPic,
            ..
        } => {
            let k = i32::from(digits.get()) - i32::from(scale.get());
            usize::try_from(k).ok().filter(|&v| v <= 18)
        }
        _ => None,
    }
}

/// Returns `true` if `expr` references a `COMP-1` / `COMP-2` / `FLOAT-*` floating-point place.
///
/// # Arguments
///
/// * `expr` - Lowered [`HirExpr`].
#[must_use]
pub(super) fn expr_uses_float_place(expr: &HirExpr) -> bool {
    match expr {
        HirExpr::Place(pl) => matches!(
            pl.effective_ty,
            HirType::FloatBinary { .. } | HirType::FloatDecimal { .. }
        ),
        HirExpr::Binary { lhs, rhs, .. } => {
            expr_uses_float_place(lhs) || expr_uses_float_place(rhs)
        }
        HirExpr::Neg(inner) => expr_uses_float_place(inner),
        _ => false,
    }
}

/// Emits an ISO 2023 fixed-point `AssignArith` pair that records `EC-SIZE-TRUNCATION` when high-order digits are lost.
///
/// # Arguments
///
/// * `req` - [`Iso2023TruncAssignReq`] specifying targets, wide scratch place, expression, and `±10^k` threshold symbols.
/// * `proc_lbl` - Enclosing paragraph/section label for `EXCEPTION-LOCATION`.
/// * `pool` - Unit [`ArithEcScratchPool`].
/// * `span` - Statement source span.
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn emit_iso2023_truncation_assign(
    req: Iso2023TruncAssignReq,
    proc_lbl: &str,
    pool: &ArithEcScratchPool,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
) {
    let Iso2023TruncAssignReq {
        targets,
        t_wide,
        expr,
        pos_sym,
        neg_sym,
    } = req;
    let dummy_decl = HirDeclRef {
        owner_unit: ProgramUnitId::new(0),
        proc_start: ProcedureId::new(0),
        proc_end: ProcedureId::new(0),
    };
    let pos_lim = dec_const_sym(pos_sym, span);
    let neg_lim = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: neg_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::Negative,
        },
        span,
    };
    let ec_id = ExceptionCode::EcSizeTruncation.to_abi_id();
    let first_rnd = targets.first().map_or(HirRounding::Truncate, |(_, r)| *r);
    let trunc_chk = HirStmt::If {
        cond: coblang_hir::HirCondition::Or(
            Box::new(coblang_hir::HirCondition::Compare {
                op: HirRelOp::Ge,
                lhs: HirExpr::Place(t_wide.clone()),
                rhs: pos_lim,
            }),
            Box::new(coblang_hir::HirCondition::Compare {
                op: HirRelOp::Le,
                lhs: HirExpr::Place(t_wide.clone()),
                rhs: neg_lim,
            }),
        ),
        then_body: vec![
            HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
                section: dummy_decl,
                line_text: format!("__M13_RT__:NOTE_EC:{ec_id}:COMPUTE"),
                name_text: String::from(proc_lbl),
                subscripts: Vec::new(),
                contents: HirDebugContents::Spaces,
                span,
            })),
            HirStmt::CheckException(coblang_hir::HirCheckExceptionStmt {
                location_sym: pool.loc_sym,
                statement_sym: pool.sym_compute,
                span,
            }),
        ],
        else_body: Vec::new(),
        span,
    };
    out.push(HirStmt::AssignArith {
        targets: vec![(t_wide.clone(), first_rnd)],
        expr,
        on_size_error: Vec::new(),
        not_on_size_error: vec![trunc_chk],
        span,
    });
    out.push(HirStmt::AssignArith {
        targets,
        expr: HirExpr::Place(t_wide),
        on_size_error: Vec::new(),
        not_on_size_error: Vec::new(),
        span,
    });
}

/// Collects `Cobol2023` file connectors with declared `FILE STATUS` items so non-`"00"` I/O statuses
/// also populate `LAST EXCEPTION` (`FUNCTION EXCEPTION-STATUS` / `EXCEPTION-STATEMENT` / `EXCEPTION-FILE`).
///
/// # Arguments
///
/// * `ctx` - Active [`UnitLowerCtx`].
/// * `out` - Destination `FileConnectorId -> (file_name, status_place)` map.
pub(super) fn collect_iso2023_io_status_hooks(
    ctx: &UnitLowerCtx<'_>,
    out: &mut BTreeMap<FileConnectorId, (String, HirPlace)>,
) {
    for fc in ctx.files.iter() {
        if let Some((st_id, st_item)) = fc.status_item.and_then(|id| {
            ctx.layout
                .items
                .get(id.as_u32() as usize)
                .map(|it| (id, it))
        }) {
            let fname = ctx
                .interner
                .resolve_canonical(fc.name)
                .unwrap_or("FILE")
                .to_owned();
            let st_pl = HirPlace {
                item: st_id,
                static_offset: st_item.byte_offset,
                subscripts: Vec::new(),
                refmod: None,
                effective_ty: st_item.ty.clone(),
                check_mask: ExceptionCheckMask::NONE,
                span: fc.span,
            };
            out.insert(fc.id, (fname, st_pl));
        }
    }
}

/// Injects `SYNC_IO` status-inspection hooks after file I/O statements on `Cobol2023` units.
///
/// # Arguments
///
/// * `entry_stmts` - Mutable pre-paragraph statement vector.
/// * `procedures` - Mutable unit procedure slice.
/// * `normal_proc_cnt` - Number of non-declarative procedures.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
pub(super) fn apply_iso2023_io_status_sync(
    entry_stmts: &mut Vec<HirStmt>,
    procedures: &mut [HirParagraph],
    normal_proc_cnt: u32,
    plan: &UnitDebugInstrumentationPlan,
) {
    *entry_stmts = sync_iso2023_io_stmt_block(std::mem::take(entry_stmts), "", plan);
    let mut cur_sec: Option<String> = None;
    for para in procedures.iter_mut().take(normal_proc_cnt as usize) {
        let p_orig = plan
            .proc_orig_names
            .get(&para.id)
            .cloned()
            .unwrap_or_default();
        let proc_lbl = if para.kind == coblang_hir::HirProcKind::SectionHeader {
            cur_sec = Some(p_orig.clone());
            p_orig
        } else if let Some(ref s) = cur_sec {
            format!("{p_orig} OF {s}")
        } else {
            p_orig
        };
        para.statements =
            sync_iso2023_io_stmt_block(std::mem::take(&mut para.statements), &proc_lbl, plan);
    }
}

/// Recursively walks `stmts` and appends `SYNC_IO` hooks after `File*` statements referencing `iso2023_io_status_hooks`.
///
/// # Arguments
///
/// * `stmts` - Input [`HirStmt`] block.
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
pub(super) fn sync_iso2023_io_stmt_block(
    stmts: Vec<HirStmt>,
    proc_lbl: &str,
    plan: &UnitDebugInstrumentationPlan,
) -> Vec<HirStmt> {
    let mut out = Vec::with_capacity(stmts.len());
    for st in stmts {
        match st {
            HirStmt::Sentence { body, span } => out.push(HirStmt::Sentence {
                body: sync_iso2023_io_stmt_block(body, proc_lbl, plan),
                span,
            }),
            HirStmt::If {
                cond,
                then_body,
                else_body,
                span,
            } => out.push(HirStmt::If {
                cond,
                then_body: sync_iso2023_io_stmt_block(then_body, proc_lbl, plan),
                else_body: sync_iso2023_io_stmt_block(else_body, proc_lbl, plan),
                span,
            }),
            HirStmt::Loop {
                kind,
                test_before,
                until,
                body,
                cycle_step,
                span,
            } => out.push(HirStmt::Loop {
                kind,
                test_before,
                until,
                body: sync_iso2023_io_stmt_block(body, proc_lbl, plan),
                cycle_step: sync_iso2023_io_stmt_block(cycle_step, proc_lbl, plan),
                span,
            }),
            HirStmt::FileOpen(s) => {
                let fcs: Vec<FileConnectorId> = s.entries.iter().map(|e| e.file).collect();
                let sp = s.span;
                out.push(HirStmt::FileOpen(s));
                for fc in fcs {
                    maybe_push_io_sync(fc, "OPEN", proc_lbl, sp, plan, &mut out);
                }
            }
            HirStmt::FileClose(s) => {
                let fcs: Vec<FileConnectorId> = s.entries.iter().map(|e| e.file).collect();
                let sp = s.span;
                out.push(HirStmt::FileClose(s));
                for fc in fcs {
                    maybe_push_io_sync(fc, "CLOSE", proc_lbl, sp, plan, &mut out);
                }
            }
            HirStmt::FileRead(mut s) => {
                let fc = s.file;
                let sp = s.span;
                prepend_and_sync_handler(&mut s.on_condition, fc, "READ", proc_lbl, sp, plan);
                s.not_on_condition = sync_iso2023_io_stmt_block(s.not_on_condition, proc_lbl, plan);
                out.push(HirStmt::FileRead(s));
                maybe_push_io_sync(fc, "READ", proc_lbl, sp, plan, &mut out);
            }
            HirStmt::FileWrite(mut s) => {
                let fc = s.file;
                let sp = s.span;
                prepend_and_sync_handler(&mut s.on_event, fc, "WRITE", proc_lbl, sp, plan);
                s.not_on_event = sync_iso2023_io_stmt_block(s.not_on_event, proc_lbl, plan);
                out.push(HirStmt::FileWrite(s));
                maybe_push_io_sync(fc, "WRITE", proc_lbl, sp, plan, &mut out);
            }
            HirStmt::FileRewrite(mut s) => {
                let fc = s.file;
                let sp = s.span;
                prepend_and_sync_handler(&mut s.on_invalid_key, fc, "REWRITE", proc_lbl, sp, plan);
                s.not_on_invalid_key =
                    sync_iso2023_io_stmt_block(s.not_on_invalid_key, proc_lbl, plan);
                out.push(HirStmt::FileRewrite(s));
                maybe_push_io_sync(fc, "REWRITE", proc_lbl, sp, plan, &mut out);
            }
            HirStmt::FileDelete(mut s) => {
                let fc = s.file;
                let sp = s.span;
                prepend_and_sync_handler(&mut s.on_invalid_key, fc, "DELETE", proc_lbl, sp, plan);
                s.not_on_invalid_key =
                    sync_iso2023_io_stmt_block(s.not_on_invalid_key, proc_lbl, plan);
                out.push(HirStmt::FileDelete(s));
                maybe_push_io_sync(fc, "DELETE", proc_lbl, sp, plan, &mut out);
            }
            HirStmt::FileStart(mut s) => {
                let fc = s.file;
                let sp = s.span;
                prepend_and_sync_handler(&mut s.on_invalid_key, fc, "START", proc_lbl, sp, plan);
                s.not_on_invalid_key =
                    sync_iso2023_io_stmt_block(s.not_on_invalid_key, proc_lbl, plan);
                out.push(HirStmt::FileStart(s));
                maybe_push_io_sync(fc, "START", proc_lbl, sp, plan, &mut out);
            }
            other => out.push(other),
        }
    }
    out
}
