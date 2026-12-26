//! Cohesive `profiling_and_trace` submodule for `lower_m13`.

use super::{RtHookCtx, RtOpCallSpec};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, finish_ok, keep_unit,
};
use crate::ops::{CobolStopRunOp, RtDispatchTarget, llvm_ptr_type};
use coblang_common::Result;
use coblang_hir::HirDebugContents;
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::block::BlockLike;
use melior::ir::{Block, Location, Region, RegionLike};

/// Emits a multiplexed `0x1xx` runtime control call via `RtDispatchTarget::M13DebugPrepare`.
///
/// # Arguments
///
/// * `op` - Multiplexed `RtOpCallSpec` carrying opcode, line, slices, and register operands.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if constant slice or runtime call emission fails.
pub(super) fn emit_m13_rt_op_call<'ctx, 'b, 'e: 'b>(
    op: &RtOpCallSpec<'_>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let [s1, s2, s3] = op.regs;
    let null_p = append_val(
        block,
        llvm::zero(llvm_ptr_type(state.ctx), loc),
        prog_ctx.fallback_val,
    );
    let zero_64 = emit_i64(0, block, prog_ctx, state, loc);
    let line_v = emit_i32(op.line_num, block, prog_ctx, state, loc);
    let op_v = emit_i32(op.op_code, block, prog_ctx, state, loc);
    let s1_v = emit_i64(s1, block, prog_ctx, state, loc);
    let s2_v = emit_i64(s2, block, prog_ctx, state, loc);
    let s3_v = emit_i64(s3, block, prog_ctx, state, loc);
    let (np, nl) = emit_const_slice(op.name_str.as_bytes(), block, prog_ctx, state, loc);
    let (cp, cl) = emit_const_slice(op.cont_str.as_bytes(), block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M13DebugPrepare,
        &[
            null_p, zero_64, line_v, np, nl, op_v, s1_v, s2_v, s3_v, cp, cl,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Extracts the original case of a quoted `ENTRY "name"` / `ENTRY 'name'` literal on `span`'s line, if present.
///
/// # Arguments
///
/// * `state` - Module lowering state holding `source_map`.
/// * `span` - `ENTRY` statement source span.
/// * `payload` - Tab-separated `sec\tpar\tentry` payload string.
#[must_use]
pub(super) fn preserve_quoted_entry_prof_payload(
    state: &ModuleLowerState<'_, '_>,
    span: coblang_common::SourceSpan,
    payload: &str,
) -> String {
    let line_txt = state
        .source_map
        .resolve_span(span)
        .ok()
        .and_then(|sl| {
            state
                .source_map
                .get_file(span.file_id)
                .ok()
                .and_then(|file| {
                    file.content()
                        .lines()
                        .nth(sl.line.get().saturating_sub(1) as usize)
                })
        })
        .unwrap_or("");
    let code = line_txt.get(6..).unwrap_or(line_txt).trim_start();
    let up = code.to_ascii_uppercase();
    if let Some(pos) = up.find("ENTRY") {
        let after = code.get(pos + 5..).unwrap_or("").trim_start();
        for q in ['"', '\''] {
            if let Some(rest_q) = after.strip_prefix(q)
                && let Some((lit, _)) = rest_q.split_once(q)
            {
                let mut parts = payload.splitn(3, '\t');
                let sec = parts.next().unwrap_or("");
                let par = parts.next().unwrap_or("");
                return format!("{sec}\t{par}\t{lit}");
            }
        }
    }
    String::from(payload)
}

/// Preserves quoted `ENTRY` literal case inside `payload` when `kind_id == 1`.
///
/// # Arguments
///
/// * `kind_id` - Profiling node kind code (`1` = `ENTRY`).
/// * `state` - Module lowering state.
/// * `span` - Hook source span.
/// * `payload` - Tab-separated profiling payload.
#[must_use]
pub(super) fn resolve_prof_entry_payload(
    kind_id: i64,
    state: &ModuleLowerState<'_, '_>,
    span: coblang_common::SourceSpan,
    payload: &str,
) -> String {
    if kind_id == 1 {
        preserve_quoted_entry_prof_payload(state, span, payload)
    } else {
        String::from(payload)
    }
}

/// Lowers `PROF:REG:<kind>`, `PROF:ENTER:<kind>`, `PROF:LEAVE:<kind>:<auto_flush>`, and `PROF:FLUSH`.
///
/// # Arguments
///
/// * `prof_rest` - Subcommand suffix following `"PROF:"`.
/// * `hook` - Resolved `RtHookCtx` holding payload, span, and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if profiling runtime call emission fails.
pub(super) fn lower_m13_prof_hook<'ctx, 'b, 'e: 'b>(
    prof_rest: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let mod_orig = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("prog");
    let mod_and_file = format!("{mod_orig}\t{}", hook.file_base);
    let line_num = hook.line_num;
    if prof_rest == "FLUSH" {
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x105,
                line_num,
                name_str: &mod_and_file,
                regs: [1, 0, 0],
                cont_str: "",
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    if prof_rest == "ALT_FT" {
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x103,
                line_num,
                name_str: &mod_and_file,
                regs: [0, 9, 0],
                cont_str: "",
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    if let Some(kind_s) = prof_rest.strip_prefix("REG:")
        && let Ok(kind_id) = kind_s.parse::<i64>()
    {
        let eff_payload =
            resolve_prof_entry_payload(kind_id, state, hook.spec.span, &hook.spec.name_text);
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x102,
                line_num,
                name_str: &mod_and_file,
                regs: [i64::from(line_num), kind_id, 0],
                cont_str: &eff_payload,
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    lower_m13_prof_enter_or_leave(prof_rest, &mod_and_file, hook, block, prog_ctx, state)
}

/// Lowers `PROF:ENTER:<kind>[:ALT]` (`0x103`) and `PROF:LEAVE:<kind>:<auto_flush>` (`0x104`).
///
/// # Arguments
///
/// * `prof_rest` - Subcommand suffix following `"PROF:"`.
/// * `mod_and_file` - Tab-joined `"<module>\t<file>"` identifier.
/// * `hook` - Resolved `RtHookCtx` holding payload, span, and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if profiling runtime call emission fails.
pub(super) fn lower_m13_prof_enter_or_leave<'ctx, 'b, 'e: 'b>(
    prof_rest: &str,
    mod_and_file: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let line_num = hook.line_num;
    let payload = hook.spec.name_text.as_str();
    if let Some(rest_e) = prof_rest.strip_prefix("ENTER:") {
        let (kind_s, alt_tag) = rest_e.split_once(':').unwrap_or((rest_e, ""));
        if let Ok(kind_id) = kind_s.parse::<i64>() {
            let decl_arg = if kind_id == 4 { i64::from(line_num) } else { 0 };
            let alt_flag = i64::from(alt_tag == "ALT");
            let eff_payload = resolve_prof_entry_payload(kind_id, state, hook.spec.span, payload);
            return emit_m13_rt_op_call(
                &RtOpCallSpec {
                    op_code: 0x103,
                    line_num,
                    name_str: mod_and_file,
                    regs: [decl_arg, kind_id, alt_flag],
                    cont_str: &eff_payload,
                },
                block,
                prog_ctx,
                state,
                hook.loc,
            );
        }
    }
    if let Some(rest_l) = prof_rest.strip_prefix("LEAVE:") {
        let (kind_s, flush_s) = rest_l.split_once(':').unwrap_or((rest_l, "0"));
        if let (Ok(kind_id), Ok(auto_fl)) = (kind_s.parse::<i64>(), flush_s.parse::<i64>()) {
            let decl_arg = if kind_id == 4 { i64::from(line_num) } else { 0 };
            return emit_m13_rt_op_call(
                &RtOpCallSpec {
                    op_code: 0x104,
                    line_num,
                    name_str: mod_and_file,
                    regs: [decl_arg, kind_id, auto_fl],
                    cont_str: payload,
                },
                block,
                prog_ctx,
                state,
                hook.loc,
            );
        }
    }
    finish_ok((), state)
}

/// Scans `state.source_map` up to `span.start` for `$SET TRACE` / `$SET NOTRACE` directives,
/// returning `Some(false)` when `$SET NOTRACE` is active.
///
/// # Arguments
///
/// * `state` - Module lowering state holding `source_map`.
/// * `span` - Statement [`coblang_common::SourceSpan`].
#[must_use]
pub(super) fn eval_source_set_trace_override(
    state: &ModuleLowerState<'_, '_>,
    span: coblang_common::SourceSpan,
) -> Option<bool> {
    let src = state
        .source_map
        .get_file(span.file_id)
        .map_or("", coblang_diag::SourceFile::content);
    let end = (span.start.as_u32() as usize).min(src.len());
    let prefix = src.get(..end).unwrap_or(src);
    let mut state_opt = None;
    for line in prefix.lines() {
        let trimmed = line.get(6..).unwrap_or(line).trim_start();
        let rest_opt = trimmed
            .strip_prefix("$SET ")
            .or_else(|| trimmed.strip_prefix("$set "))
            .or_else(|| trimmed.strip_prefix("$Set "));
        if let Some(rest) = rest_opt {
            for tok in rest.split_whitespace() {
                let up = tok.trim_matches('.').to_ascii_uppercase();
                if up == "NOTRACE" {
                    state_opt = Some(false);
                } else if up == "TRACE" {
                    state_opt = Some(true);
                }
            }
        }
    }
    state_opt
}

/// Lowers `TRACE:TOGGLE:<mode>` (`0=RESET`, `1=READY`, `2=ENV_INIT`), `TRACE:EV:<kind>`,
/// and `TRACE:CONT:<emit_stmt>` (`READY TRACE`, `RESET TRACE`, `CONTINUE`).
///
/// # Arguments
///
/// * `trace_rest` - Subcommand suffix following `"TRACE:"`.
/// * `hook` - Resolved `RtHookCtx` holding traced label, span, and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if trace runtime call emission fails.
pub(super) fn lower_m13_trace_hook<'ctx, 'b, 'e: 'b>(
    trace_rest: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let span = hook.spec.span;
    let trace_sub = if let Some(rest) = trace_rest.strip_prefix("SET_") {
        if eval_source_set_trace_override(state, span) != Some(true) {
            return Ok(());
        }
        rest
    } else {
        if eval_source_set_trace_override(state, span) == Some(false) {
            return Ok(());
        }
        trace_rest
    };
    let mod_orig = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("prog");
    let file_and_mod = format!("{}\t{mod_orig}", hook.file_base);
    if trace_sub == "MOD_ENTRY_DECL" {
        state.last_emitted_stmt_trace = None;
        let decl_line = resolve_end_declaratives_line(state, span, hook.line_num);
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x107,
                line_num: decl_line,
                name_str: &file_and_mod,
                regs: [0, 0, 0],
                cont_str: &hook.spec.name_text,
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    if let Some(stmt_flag_s) = trace_sub.strip_prefix("CONT:") {
        state.last_emitted_stmt_trace = None;
        return lower_m13_trace_cont_hook(
            stmt_flag_s == "1",
            &file_and_mod,
            hook,
            block,
            prog_ctx,
            state,
        );
    }
    lower_m13_trace_event_or_toggle(trace_sub, &file_and_mod, hook, block, prog_ctx, state)
}

/// Lowers `TRACE:TOGGLE:<mode>` (`0x106`), `TRACE:EV_CUR:<kind>` (`0x107`), and `TRACE:EV:<kind>`.
///
/// # Arguments
///
/// * `trace_sub` - Directive-resolved trace subcommand string.
/// * `file_and_mod` - Tab-joined `"<file>\t<module>"` string.
/// * `hook` - Resolved `RtHookCtx` holding traced label, span, and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if trace runtime call emission fails.
pub(super) fn lower_m13_trace_event_or_toggle<'ctx, 'b, 'e: 'b>(
    trace_sub: &str,
    file_and_mod: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let item_name = hook.spec.name_text.as_str();
    if let Some(mode_s) = trace_sub.strip_prefix("TOGGLE:")
        && let Ok(mode_id) = mode_s.parse::<i64>()
    {
        state.last_emitted_stmt_trace = None;
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x106,
                line_num: hook.line_num,
                name_str: file_and_mod,
                regs: [mode_id, 0, 0],
                cont_str: item_name,
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    if let Some(kind_s) = trace_sub.strip_prefix("EV_CUR:")
        && let Ok(kind_id) = kind_s.parse::<i64>()
    {
        state.last_emitted_stmt_trace = None;
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x107,
                line_num: 0,
                name_str: file_and_mod,
                regs: [kind_id, 0, 0],
                cont_str: item_name,
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    if let Some(kind_s) = trace_sub.strip_prefix("EV:")
        && let Ok(kind_id) = kind_s.parse::<i64>()
    {
        return lower_m13_trace_ev_hook(kind_id, file_and_mod, hook, block, prog_ctx, state);
    }
    finish_ok((), state)
}

/// Emits an `EV:<kind_id>` trace hook event with consecutive duplicate statement deduplication.
///
/// # Arguments
///
/// * `kind_id` - Trace event kind (`0`=entry, `1`=section, `2`=paragraph, `3`=statement).
/// * `file_and_mod` - Tab-joined `"<file>\t<module>"` string.
/// * `hook` - Resolved `RtHookCtx` holding traced construct name, span, and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if MLIR emission fails.
pub(super) fn lower_m13_trace_ev_hook<'ctx, 'b, 'e: 'b>(
    kind_id: i64,
    file_and_mod: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let item_name = hook.spec.name_text.as_str();
    let span = hook.spec.span;
    let line_num = hook.line_num;
    let w1_opt = if kind_id == 3 && matches!(item_name, "COMPUTE" | "MOVE") {
        let (w1, _) = extract_span_first_two_words(state, span);
        matches!(
            w1.as_str(),
            "ADD" | "SUBTRACT" | "MULTIPLY" | "DIVIDE" | "SET"
        )
        .then_some(w1)
    } else {
        None
    };
    let eff_item = w1_opt.as_deref().unwrap_or(item_name);
    let eff_line = if kind_id == 3 && item_name == "AT END" && span.len.as_u32() > 0 {
        resolve_at_end_clause_line(state, span, line_num)
    } else {
        line_num
    };
    if kind_id == 3 {
        let key = (span.file_id, eff_line, String::from(eff_item));
        if state.last_emitted_stmt_trace.as_ref() == Some(&key) {
            return finish_ok((), state);
        }
        state.last_emitted_stmt_trace = Some(key);
    } else {
        state.last_emitted_stmt_trace = None;
    }
    emit_m13_rt_op_call(
        &RtOpCallSpec {
            op_code: 0x107,
            line_num: eff_line,
            name_str: file_and_mod,
            regs: [kind_id, 0, 0],
            cont_str: eff_item,
        },
        block,
        prog_ctx,
        state,
        hook.loc,
    )
}

/// Scans forward from `span.start` in `state.source_map` for `END DECLARATIVES`, returning its 1-based line.
///
/// # Arguments
///
/// * `state` - Module lowering state holding `source_map`.
/// * `span` - Anchor [`coblang_common::SourceSpan`] inside `DECLARATIVES`.
/// * `fallback_line` - Fallback 1-based line number if `END DECLARATIVES` is absent.
#[must_use]
pub(super) fn resolve_end_declaratives_line(
    state: &ModuleLowerState<'_, '_>,
    span: coblang_common::SourceSpan,
    fallback_line: i32,
) -> i32 {
    let src = state
        .source_map
        .get_file(span.file_id)
        .map_or("", coblang_diag::SourceFile::content);
    let start = (span.start.as_u32() as usize).min(src.len());
    let tail_up = src.get(start..).unwrap_or("").to_ascii_uppercase();
    let mut scan_off = 0_usize;
    while let Some(rel) = tail_up.get(scan_off..).and_then(|s| s.find("END")) {
        let end_idx = scan_off + rel;
        let after_end = tail_up.get(end_idx + 3..).unwrap_or("");
        let trimmed = after_end.trim_start_matches([' ', '\t', '\r', '\n']);
        if after_end.len() != trimmed.len() && trimmed.starts_with("DECLARATIVES") {
            let abs = start + end_idx;
            let prefix = src.get(..abs).unwrap_or("");
            let line_1based = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
            return i32::try_from(line_1based).unwrap_or(fallback_line);
        }
        scan_off = end_idx + 3;
    }
    fallback_line
}

/// Finds the 1-based line number of the `AT END` (or bare `END`) header inside `span`.
///
/// # Arguments
///
/// * `state` - Module lowering state holding `source_map`.
/// * `span` - Prefix [`coblang_common::SourceSpan`] of `SEARCH ... AT END` up to the first `AT END` statement.
/// * `fallback_line` - Default 1-based line number when `span` cannot be resolved in `source_map`.
#[must_use]
pub(super) fn resolve_at_end_clause_line(
    state: &ModuleLowerState<'_, '_>,
    span: coblang_common::SourceSpan,
    fallback_line: i32,
) -> i32 {
    let src = state
        .source_map
        .get_file(span.file_id)
        .map_or("", coblang_diag::SourceFile::content);
    let start = (span.start.as_u32() as usize).min(src.len());
    let end = start
        .saturating_add(span.len.as_u32() as usize)
        .min(src.len());
    let window = src.get(start..end).unwrap_or("");
    let up = window.to_ascii_uppercase();
    let rel_off = up.rfind("AT").or_else(|| up.rfind("END"));
    let Some(rel) = rel_off else {
        return fallback_line;
    };
    let abs = start.saturating_add(rel);
    let prefix = src.get(..abs).unwrap_or("");
    let line_1based = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    i32::try_from(line_1based).unwrap_or(fallback_line)
}

/// Lowers `TRACE:CONT:<emit_stmt>` (`READY TRACE`, `RESET TRACE`, `CONTINUE`).
///
/// # Arguments
///
/// * `emit_stmt` - Whether `-ftraceall` statement trace lines are also emitted.
/// * `file_and_mod` - Tab-separated `file_base` and `mod_orig`.
/// * `hook` - Resolved `RtHookCtx` holding statement span and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `emit_m13_rt_op_call` fails.
pub(super) fn lower_m13_trace_cont_hook<'ctx, 'b, 'e: 'b>(
    emit_stmt: bool,
    file_and_mod: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let (w1, w2) = extract_span_first_two_words(state, hook.spec.span);
    let toggle_opt = if w1 == "READY" && w2 == "TRACE" {
        Some((1_i64, "READY TRACE"))
    } else if w1 == "RESET" && w2 == "TRACE" {
        Some((0_i64, "RESET TRACE"))
    } else {
        None
    };
    if let Some((mode_id, label)) = toggle_opt {
        if emit_stmt {
            keep_unit(
                emit_m13_rt_op_call(
                    &RtOpCallSpec {
                        op_code: 0x107,
                        line_num: hook.line_num,
                        name_str: file_and_mod,
                        regs: [3, 0, 0],
                        cont_str: label,
                    },
                    block,
                    prog_ctx,
                    state,
                    hook.loc,
                ),
                state,
            );
        }
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x106,
                line_num: hook.line_num,
                name_str: file_and_mod,
                regs: [mode_id, 0, 0],
                cont_str: "",
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    if w1 == "CONTINUE" && emit_stmt {
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x107,
                line_num: hook.line_num,
                name_str: file_and_mod,
                regs: [3, 0, 0],
                cont_str: "CONTINUE",
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    finish_ok((), state)
}

/// Extracts the first two uppercase ASCII words starting at `span` inside `state.source_map`.
///
/// # Arguments
///
/// * `state` - Module lowering state holding `source_map`.
/// * `span` - Statement [`coblang_common::SourceSpan`].
#[must_use]
pub(super) fn extract_span_first_two_words(
    state: &ModuleLowerState<'_, '_>,
    span: coblang_common::SourceSpan,
) -> (String, String) {
    let content = state
        .source_map
        .get_file(span.file_id)
        .map_or("", coblang_diag::SourceFile::content);
    let start = span.start.as_u32() as usize;
    let tail = content.get(start..).unwrap_or("");
    let mut words = tail
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        .filter(|s| !s.is_empty());
    let w1 = words.next().unwrap_or("").to_ascii_uppercase();
    let w2 = words.next().unwrap_or("").to_ascii_uppercase();
    (w1, w2)
}

/// Lowers `DUMP:{ENTER,LOC,VAR,LEAVE}` (`0x109..=0x10C`) and delegates `MEM:*` (`0x10D..=0x10E`).
///
/// # Arguments
///
/// * `rt_cmd` - Full `DUMP:*` or `MEM:*` command string.
/// * `hook` - Resolved `RtHookCtx` holding originating statement and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if static dump registration or runtime call emission fails.
pub(super) fn lower_m13_dump_or_mem_hook<'ctx, 'b, 'e: 'b>(
    rt_cmd: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let mod_orig = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("prog");
    if rt_cmd.starts_with("MEM:") {
        return lower_m13_mem_hook(rt_cmd, mod_orig, hook, block, prog_ctx, state);
    }
    let mod_and_file = format!("{mod_orig}\t{}", hook.file_base);
    if let Some(flag_s) = rt_cmd.strip_prefix("DUMP:ENTER:") {
        let dump_on = i64::from(flag_s == "1");
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x109,
                line_num: hook.line_num,
                name_str: &mod_and_file,
                regs: [dump_on, 0, 0],
                cont_str: &hook.spec.name_text,
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    if rt_cmd == "DUMP:LOC" {
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x10A,
                line_num: hook.line_num,
                name_str: &mod_and_file,
                regs: [0, 0, 0],
                cont_str: &hook.spec.name_text,
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    if rt_cmd == "DUMP:LEAVE" {
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x10C,
                line_num: hook.line_num,
                name_str: &mod_and_file,
                regs: [0, 0, 0],
                cont_str: "",
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    lower_m13_dump_var_hook(rt_cmd, hook, block, prog_ctx, state)
}

/// Lowers `DUMP:VAR:<s1>:<s2>:<s3>` (`0x10B`) `-fdump` variable registration hooks.
///
/// # Arguments
///
/// * `rt_cmd` - Candidate `DUMP:VAR:*` command string.
/// * `hook` - Resolved `RtHookCtx` holding variable display name, place, and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if static dump place registration fails.
pub(super) fn lower_m13_dump_var_hook<'ctx, 'b, 'e: 'b>(
    rt_cmd: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = hook.loc;
    if let Some(meta) = rt_cmd.strip_prefix("DUMP:VAR:")
        && let HirDebugContents::PlaceValue(pl) = &hook.spec.contents
    {
        let mut parts = meta.splitn(3, ':');
        let s1 = parts
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(1);
        let s2 = parts
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(1);
        let s3 = parts
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        let (v_ptr, v_len) = crate::lower_from_hir::lower_place_static_dump_registration(
            pl, block, prog_ctx, state,
        )?;
        let null_p = append_val(
            block,
            llvm::zero(llvm_ptr_type(state.ctx), loc),
            prog_ctx.fallback_val,
        );
        let zero_64 = emit_i64(0, block, prog_ctx, state, loc);
        let line_v = emit_i32(hook.line_num, block, prog_ctx, state, loc);
        let op_v = emit_i32(0x10B, block, prog_ctx, state, loc);
        let s1_v = emit_i64(s1, block, prog_ctx, state, loc);
        let s2_v = emit_i64(s2, block, prog_ctx, state, loc);
        let s3_v = emit_i64(s3, block, prog_ctx, state, loc);
        let (np, nl) =
            emit_const_slice(hook.spec.name_text.as_bytes(), block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M13DebugPrepare,
            &[
                null_p, zero_64, line_v, np, nl, op_v, s1_v, s2_v, s3_v, v_ptr, v_len,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Lowers `MEM:INIT` (`0x10D`) and `MEM:CHECK` (`0x10E`) `-fmemory-check` canary hooks.
///
/// # Arguments
///
/// * `rt_cmd` - `"MEM:INIT"` or `"MEM:CHECK"`.
/// * `mod_orig` - Original-case `PROGRAM-ID`.
/// * `hook` - Resolved `RtHookCtx` holding target storage place and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if place resolution or runtime call emission fails.
pub(super) fn lower_m13_mem_hook<'ctx, 'b, 'e: 'b>(
    rt_cmd: &str,
    mod_orig: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = hook.loc;
    if rt_cmd == "MEM:INIT"
        && let HirDebugContents::PlaceValue(pl) = &hook.spec.contents
    {
        let v = crate::lower_from_hir::lower_place_view_allow_null_ok(pl, block, prog_ctx, state);
        let null_p = append_val(
            block,
            llvm::zero(llvm_ptr_type(state.ctx), loc),
            prog_ctx.fallback_val,
        );
        let zero_64 = emit_i64(0, block, prog_ctx, state, loc);
        let line_v = emit_i32(hook.line_num, block, prog_ctx, state, loc);
        let op_v = emit_i32(0x10D, block, prog_ctx, state, loc);
        let mod_item = format!("{mod_orig}\t{}", hook.spec.name_text);
        let (np, nl) = emit_const_slice(mod_item.as_bytes(), block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M13DebugPrepare,
            &[
                null_p, zero_64, line_v, np, nl, op_v, zero_64, zero_64, zero_64, v.ptr, v.len_i64,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok(());
    }
    if rt_cmd == "MEM:CHECK" {
        let raw = state.ctx.raw();
        let null_p = append_val(
            block,
            llvm::zero(llvm_ptr_type(state.ctx), loc),
            prog_ctx.fallback_val,
        );
        let zero_64 = emit_i64(0, block, prog_ctx, state, loc);
        let line_v = emit_i32(hook.line_num, block, prog_ctx, state, loc);
        let op_v = emit_i32(0x10E, block, prog_ctx, state, loc);
        let (np, nl) = emit_const_slice(hook.file_base.as_bytes(), block, prog_ctx, state, loc);
        let (cp, cl) = emit_const_slice(b"", block, prog_ctx, state, loc);
        let rc = emit_rt_call(
            RtDispatchTarget::M13DebugPrepare,
            &[
                null_p, zero_64, line_v, np, nl, op_v, zero_64, zero_64, zero_64, cp, cl,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
        let neg_two = emit_i32(-2, block, prog_ctx, state, loc);
        let is_corrupt = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Eq, rc, neg_two, loc),
            prog_ctx.fallback_val,
        );
        let err_reg = Region::new();
        let err_blk = err_reg.append_block(Block::new(&[]));
        let one_32 = emit_i32(1, &err_blk, prog_ctx, state, loc);
        let stop_op = crate::ops::unwrap_built_op(
            CobolStopRunOp { status: one_32 }.build(state.ctx, loc),
            loc,
        );
        let _ignored = err_blk.append_operation(stop_op);
        let _ignored = err_blk.append_operation(scf::r#yield(&[], loc));

        let ok_reg = Region::new();
        let ok_blk = ok_reg.append_block(Block::new(&[]));
        let _ignored = ok_blk.append_operation(scf::r#yield(&[], loc));
        let _ignored = block.append_operation(scf::r#if(is_corrupt, &[], err_reg, ok_reg, loc));
    }
    finish_ok((), state)
}
