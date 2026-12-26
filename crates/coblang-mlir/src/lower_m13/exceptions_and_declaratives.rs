//! Cohesive `exceptions_and_declaratives` submodule for `lower_m13`.

use super::profiling_and_trace::{
    emit_m13_rt_op_call, lower_m13_dump_or_mem_hook, lower_m13_prof_hook, lower_m13_trace_hook,
};
use super::{DeclChainSpec, RtHookCtx, RtOpCallSpec, emit_rule_ec_match};
use crate::cfg_perform::PERFORM_STACK_STORAGE_BYTES;
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_storage_ptr, eval_expr_as_i64_ok, finish_ok, keep_ok, keep_unit,
};
use crate::ops::{
    CobolGotoOp, CobolPerformRangeOp, CobolStopRunOp, RtDispatchTarget, llvm_ptr_type,
};
use coblang_common::Result;
use coblang_hir::{HirDebugContents, HirDebugTraceStmt, HirEcDeclarativeRule};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

/// Loads `resume_slot` outside `scf.if` so `GOBACK` propagation, fatal `CobolStopRunOp`, and
/// `RESUME AT proc-name` `CobolGotoOp` execute directly in the enclosing paragraph or entry block.
///
/// # Arguments
///
/// * `resume_slot` - Stack slot storing post-declarative `RESUME` disposition.
/// * `zero_32` - Constant `0_i32` SSA value in `block`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_post_check_resume_dispatch<'ctx, 'b, 'e: 'b>(
    resume_slot: Value<'ctx, 'b>,
    zero_32: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let resume_val = append_val(
        block,
        llvm::load(raw, resume_slot, i32_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    keep_unit(
        crate::lower_cobol2014::emit_raising_goback_if_propagated(
            resume_val, block, prog_ctx, state, loc,
        ),
        state,
    );
    let neg_one_32 = emit_i32(-1, block, prog_ctx, state, loc);
    let is_fatal = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, resume_val, neg_one_32, loc),
        prog_ctx.fallback_val,
    );
    let fat_then = Region::new();
    let fat_blk = fat_then.append_block(Block::new(&[]));
    let one_exit = emit_i32(1, &fat_blk, prog_ctx, state, loc);
    let stop_op = crate::ops::unwrap_built_op(
        CobolStopRunOp { status: one_exit }.build(state.ctx, loc),
        loc,
    );
    let _ignored = fat_blk.append_operation(stop_op);
    let _ignored = fat_blk.append_operation(scf::r#yield(&[], loc));
    let fat_else = Region::new();
    let fat_skip = fat_else.append_block(Block::new(&[]));
    let _ignored = fat_skip.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(is_fatal, &[], fat_then, fat_else, loc));

    // If `resume_val >= 1` (`RESUME AT proc-name`), jump via `CobolGotoOp`!
    let normal_count = prog_ctx.prog.fallthrough_limit_pid.map_or_else(
        || u32::try_from(prog_ctx.prog.procedures.len()).unwrap_or(0),
        coblang_common::ProcedureId::as_u32,
    );
    if normal_count > 0 {
        let is_goto = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Sgt, resume_val, zero_32, loc),
            prog_ctx.fallback_val,
        );
        let goto_then = Region::new();
        let goto_blk = goto_then.append_block(Block::new(&[]));
        let all_targets: Vec<i32> = (0..normal_count)
            .map(|p| i32::try_from(p).unwrap_or(0))
            .collect();
        let goto_op = crate::ops::unwrap_built_op(
            CobolGotoOp {
                targets: &all_targets,
                alter_slot_sym: "",
                selector: Some(resume_val),
            }
            .build(state.ctx, loc),
            loc,
        );
        let _ignored = goto_blk.append_operation(goto_op);
        let _ignored = goto_blk.append_operation(scf::r#yield(&[], loc));
        let goto_else = Region::new();
        let goto_skip = goto_else.append_block(Block::new(&[]));
        let _ignored = goto_skip.append_operation(scf::r#yield(&[], loc));
        let _ignored = block.append_operation(scf::r#if(is_goto, &[], goto_then, goto_else, loc));
    }
}

/// Recursively emits prioritized `scf.if` dispatch across `chain.rules[idx..]`, falling back to
/// `coblang_rt_m13_check_fatal_unhandled` when no rule matches or declarative re-entrancy is active.
///
/// # Arguments
///
/// * `idx` - Current candidate rule index.
/// * `chain` - Shared `DeclChainSpec` holding candidate rules, `ec_id`, and `resume_slot`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if rule matching or unhandled fallback emission fails.
pub(super) fn emit_declarative_rule_chain<'ctx, 'b, 'v: 'b, 'e: 'b>(
    idx: usize,
    chain: &DeclChainSpec<'_, 'ctx, 'v>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let Some(rule) = chain.rules.get(idx) else {
        if let Some(ref rspec) = prog_ctx.cobol2014.raising_spec {
            return crate::lower_cobol2014::emit_raising_unhandled_fallback(
                rspec,
                chain.ec_id,
                chain.resume_slot,
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        let raw = state.ctx.raw();
        let zero_32 = emit_i32(0, block, prog_ctx, state, loc);
        let should_abort = emit_rt_call(
            RtDispatchTarget::M13CheckFatalUnhandled,
            &[chain.ec_id, zero_32],
            block,
            prog_ctx,
            state,
            loc,
        );
        let abort_cond = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Ne, should_abort, zero_32, loc),
            prog_ctx.fallback_val,
        );
        let neg_one = emit_i32(-1, block, prog_ctx, state, loc);
        let sel_v = append_val(
            block,
            arith::select(abort_cond, neg_one, zero_32, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            sel_v,
            chain.resume_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        return Ok(());
    };

    let matched = keep_ok(
        emit_rule_ec_match(rule, chain.ec_id, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let m_then = Region::new();
    let m_blk = m_then.append_block(Block::new(&[]));
    emit_matched_declarative_body(rule, chain, &m_blk, prog_ctx, state, loc);

    let m_else = Region::new();
    let next_rule_blk = m_else.append_block(Block::new(&[]));
    keep_unit(
        emit_declarative_rule_chain(idx + 1, chain, &next_rule_blk, prog_ctx, state, loc),
        state,
    );
    let _ignored = next_rule_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(matched, &[], m_then, m_else, loc));
    finish_ok((), state)
}

/// Emits the re-entrancy guard, declarative `CobolPerformRangeOp`, and `M13FinishDecl` disposition
/// store inside the matched `scf.if` branch for `rule`.
///
/// # Arguments
///
/// * `rule` - Matched `HirEcDeclarativeRule`.
/// * `chain` - Shared `DeclChainSpec` holding candidate rules, `ec_id`, and `resume_slot`.
/// * `m_blk` - Matched `then` block inside the rule-selection `scf.if`.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_matched_declarative_body<'ctx, 'b, 'v: 'b, 'e: 'b>(
    rule: &HirEcDeclarativeRule,
    chain: &DeclChainSpec<'_, 'ctx, 'v>,
    m_blk: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let entered = emit_rt_call(
        RtDispatchTarget::M13EnterDecl,
        &[],
        m_blk,
        prog_ctx,
        state,
        loc,
    );
    let one_32 = emit_i32(1, m_blk, prog_ctx, state, loc);
    let can_enter = append_val(
        m_blk,
        arith::cmpi(raw, CmpiPredicate::Eq, entered, one_32, loc),
        prog_ctx.fallback_val,
    );

    let enter_then = Region::new();
    let enter_blk = enter_then.append_block(Block::new(&[]));
    let target_prog_opt = if rule.target.owner_unit == prog_ctx.prog.id {
        None
    } else {
        state
            .program_symbols
            .get(&rule.target.owner_unit)
            .map(|(c, _)| c.clone())
    };
    let pfm_op = crate::ops::unwrap_built_op(
        CobolPerformRangeOp {
            start_proc: rule.target.proc_start.as_u32(),
            end_proc: rule.target.proc_end.as_u32(),
        }
        .build_with_target_prog(target_prog_opt.as_deref(), state.ctx, loc),
        loc,
    );
    let _ignored = enter_blk.append_operation(pfm_op);

    let fin_64 = emit_rt_call(
        RtDispatchTarget::M13FinishDecl,
        &[chain.ec_id],
        &enter_blk,
        prog_ctx,
        state,
        loc,
    );
    let fin_32 = append_val(
        &enter_blk,
        arith::trunci(fin_64, i32_ty, loc),
        prog_ctx.fallback_val,
    );
    let _ignored = enter_blk.append_operation(llvm::store(
        raw,
        fin_32,
        chain.resume_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let _ignored = enter_blk.append_operation(scf::r#yield(&[], loc));

    let enter_else = Region::new();
    let reentrant_blk = enter_else.append_block(Block::new(&[]));
    // Re-entrant exception inside declarative: check fatal unhandled directly.
    keep_unit(
        emit_declarative_rule_chain(
            chain.rules.len(),
            chain,
            &reentrant_blk,
            prog_ctx,
            state,
            loc,
        ),
        state,
    );
    let _ignored = reentrant_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = m_blk.append_operation(scf::r#if(can_enter, &[], enter_then, enter_else, loc));
    let _ignored = m_blk.append_operation(scf::r#yield(&[], loc));
}

/// Evaluates `DEBUG-ITEM` line, name, subscripts, and `DEBUG-CONTENTS`, emitting `M13DebugPrepare`
/// and returning its `i32` firing flag.
///
/// # Arguments
///
/// * `spec` - Debug trace statement payload.
/// * `dbg_buf` - `(dbg_ptr, dbg_len)` SSA pointer and byte length for `DEBUG-ITEM`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_debug_prepare_call<'ctx, 'b, 'e: 'b>(
    spec: &HirDebugTraceStmt,
    dbg_buf: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let (dbg_ptr, dbg_len) = dbg_buf;
    let (gnu_gate, raw_line_txt) = spec
        .line_text
        .strip_prefix("G:")
        .map_or((false, spec.line_text.as_str()), |rest| (true, rest));
    let line_num = if raw_line_txt.trim().is_empty() {
        state
            .source_map
            .resolve_span(spec.span)
            .map_or(0, |sl| i32::try_from(sl.line.get()).unwrap_or(0))
    } else {
        raw_line_txt.trim().parse::<i32>().unwrap_or(0)
    };
    let line_v = emit_i32(line_num, block, prog_ctx, state, loc);
    let (np, nl) = emit_const_slice(spec.name_text.as_bytes(), block, prog_ctx, state, loc);

    let raw_sub_cnt = i32::try_from(spec.subscripts.len().min(3)).unwrap_or(0);
    let allow_null_place = matches!(spec.contents, HirDebugContents::PlaceValue(_));
    let mut packed_sub_cnt = raw_sub_cnt;
    if gnu_gate {
        packed_sub_cnt |= 0x10;
    }
    if allow_null_place {
        packed_sub_cnt |= 0x20;
    }
    let sub_cnt = emit_i32(packed_sub_cnt, block, prog_ctx, state, loc);
    let s1 = if let Some(e) = spec.subscripts.first() {
        eval_expr_as_i64_ok(e, block, prog_ctx, state)
    } else {
        emit_i64(0, block, prog_ctx, state, loc)
    };
    let s2 = if let Some(e) = spec.subscripts.get(1) {
        eval_expr_as_i64_ok(e, block, prog_ctx, state)
    } else {
        emit_i64(0, block, prog_ctx, state, loc)
    };
    let s3 = if let Some(e) = spec.subscripts.get(2) {
        eval_expr_as_i64_ok(e, block, prog_ctx, state)
    } else {
        emit_i64(0, block, prog_ctx, state, loc)
    };

    let (cp, cl) = match &spec.contents {
        HirDebugContents::Spaces => emit_const_slice(b"", block, prog_ctx, state, loc),
        HirDebugContents::StaticText(txt) => {
            emit_const_slice(txt.as_bytes(), block, prog_ctx, state, loc)
        }
        HirDebugContents::PlaceValue(pl) => {
            let v =
                crate::lower_from_hir::lower_place_view_allow_null_ok(pl, block, prog_ctx, state);
            (v.ptr, v.len_i64)
        }
    };

    emit_rt_call(
        RtDispatchTarget::M13DebugPrepare,
        &[
            dbg_ptr, dbg_len, line_v, np, nl, sub_cnt, s1, s2, s3, cp, cl,
        ],
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Emits the conditional `scf.if` invoking the `USE FOR DEBUGGING` declarative section when
/// `should_fire == 1`.
///
/// # Arguments
///
/// * `spec` - Debug trace statement payload holding the target `spec.section` range.
/// * `should_fire` - Return code SSA value from `M13DebugPrepare`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_debug_section_dispatch<'ctx, 'b, 'e: 'b>(
    spec: &HirDebugTraceStmt,
    should_fire: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let one_32 = emit_i32(1, block, prog_ctx, state, loc);
    let cond = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, should_fire, one_32, loc),
        prog_ctx.fallback_val,
    );

    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    let pfm_op = crate::ops::unwrap_built_op(
        CobolPerformRangeOp {
            start_proc: spec.section.proc_start.as_u32(),
            end_proc: spec.section.proc_end.as_u32(),
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = then_blk.append_operation(pfm_op);
    let zero_32 = emit_i32(0, &then_blk, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M13FinishDecl,
        &[zero_32],
        &then_blk,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(cond, &[], then_reg, else_reg, loc));
}

/// Lowers `__M13_RT__:*` runtime control-flow, trace, and profiling hooks carried in `HirDebugTraceStmt`.
///
/// # Arguments
///
/// * `rt_cmd` - Command suffix following `"__M13_RT__:"`.
/// * `spec` - Originating `HirDebugTraceStmt`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
pub(super) fn lower_m13_rt_control_hook<'ctx, 'b, 'e: 'b>(
    rt_cmd: &str,
    spec: &HirDebugTraceStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let (file_base, mut line_num) = keep_ok(
        resolve_span_file_and_line(spec.span, state),
        (String::new(), 0),
        state,
    );
    if spec.name_text == "PROCEDURE DIVISION" {
        let total_lines = state
            .source_map
            .get_file(spec.span.file_id)
            .map_or(line_num, |file| {
                i32::try_from(file.line_count()).unwrap_or(line_num)
            });
        if line_num < total_lines {
            line_num = line_num.saturating_add(1);
        }
    }

    if rt_cmd == "IMP_GOBACK" {
        return emit_fatal_leaving_call(
            &file_base,
            line_num,
            &spec.name_text,
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    if let Some(verb_str) = rt_cmd.strip_prefix("SYNC_IO:") {
        return lower_m13_sync_io_hook(verb_str, spec, line_num, block, prog_ctx, state, loc);
    }
    let hook = RtHookCtx {
        spec,
        file_base: &file_base,
        line_num,
        loc,
    };
    if let Some(rest) = rt_cmd.strip_prefix("NOTE_EC:") {
        return lower_m13_note_ec_hook(rest, &hook, block, prog_ctx, state);
    }
    if let Some(prof_rest) = rt_cmd.strip_prefix("PROF:") {
        return lower_m13_prof_hook(prof_rest, &hook, block, prog_ctx, state);
    }
    if let Some(trace_rest) = rt_cmd.strip_prefix("TRACE:") {
        return lower_m13_trace_hook(trace_rest, &hook, block, prog_ctx, state);
    }
    if rt_cmd.starts_with("DUMP:") || rt_cmd.starts_with("MEM:") {
        return lower_m13_dump_or_mem_hook(rt_cmd, &hook, block, prog_ctx, state);
    }
    if let Some(pid_str) = rt_cmd.strip_prefix("SEC_EXIT:")
        && let Ok(sec_end_u32) = pid_str.parse::<u32>()
        && !prog_ctx.prog.procedures.is_empty()
    {
        return lower_m13_sec_exit_hook(sec_end_u32, &hook, block, prog_ctx, state);
    }
    finish_ok((), state)
}

/// Lowers `SYNC_IO:<verb>` (`0x108`) post-I/O `FILE STATUS` to `LAST EXCEPTION` synchronization.
///
/// # Arguments
///
/// * `verb_str` - Canonical COBOL I/O verb name.
/// * `spec` - Originating [`HirDebugTraceStmt`].
/// * `line_num` - 1-based source line number.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_place_view_allow_null`, `emit_rt_call` or a downstream fallible operation fails.
pub(super) fn lower_m13_sync_io_hook<'ctx, 'b, 'e: 'b>(
    verb_str: &str,
    spec: &HirDebugTraceStmt,
    line_num: i32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let HirDebugContents::PlaceValue(ref st_pl) = spec.contents else {
        return Ok(());
    };
    let pv = crate::lower_from_hir::lower_place_view_allow_null_ok(st_pl, block, prog_ctx, state);
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let b0_i8 = append_val(
        block,
        llvm::load(raw, pv.ptr, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let one_32 = emit_i32(1, block, prog_ctx, state, loc);
    let p1 = append_val(
        block,
        llvm::get_element_ptr_dynamic(raw, pv.ptr, &[one_32], i8_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let b1_i8 = append_val(
        block,
        llvm::load(raw, p1, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let s1_v = append_val(
        block,
        arith::extui(b0_i8, i64_ty, loc),
        prog_ctx.fallback_val,
    );
    let s2_v = append_val(
        block,
        arith::extui(b1_i8, i64_ty, loc),
        prog_ctx.fallback_val,
    );
    let (proc_lbl, file_name) = spec
        .name_text
        .split_once('\t')
        .unwrap_or(("", spec.name_text.as_str()));
    let mod_orig = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("prog");
    let loc_payload = if proc_lbl.is_empty() {
        format!("{mod_orig}; ; {line_num}\t{verb_str}")
    } else {
        format!("{mod_orig}; {proc_lbl}; {line_num}\t{verb_str}")
    };
    let null_p = append_val(block, llvm::zero(ptr_ty, loc), prog_ctx.fallback_val);
    let zero_64 = emit_i64(0, block, prog_ctx, state, loc);
    let line_v = emit_i32(line_num, block, prog_ctx, state, loc);
    let op_v = emit_i32(0x108, block, prog_ctx, state, loc);
    let (np, nl) = emit_const_slice(file_name.as_bytes(), block, prog_ctx, state, loc);
    let (cp, cl) = emit_const_slice(loc_payload.as_bytes(), block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M13DebugPrepare,
        &[
            null_p, zero_64, line_v, np, nl, op_v, s1_v, s2_v, zero_64, cp, cl,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Lowers `NOTE_EC:<ec_id>:<verb>` (`0x101`) inline arithmetic `EC-SIZE-*` recording.
///
/// # Arguments
///
/// * `rest` - Suffix following `"NOTE_EC:"`.
/// * `hook` - Resolved `RtHookCtx` holding originating statement and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `emit_m13_rt_op_call` fails.
pub(super) fn lower_m13_note_ec_hook<'ctx, 'b, 'e: 'b>(
    rest: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let (ec_str, verb_str) = rest.split_once(':').unwrap_or((rest, "COMPUTE"));
    if let Ok(ec_id) = ec_str.parse::<i64>() {
        let mod_orig = state
            .interner
            .resolve_original(prog_ctx.prog.name)
            .unwrap_or("prog");
        let line_num = hook.line_num;
        let loc_payload = if hook.spec.name_text.is_empty() {
            format!("{mod_orig}; ; {line_num}\t{verb_str}")
        } else {
            format!(
                "{mod_orig}; {}; {line_num}\t{verb_str}",
                hook.spec.name_text
            )
        };
        keep_unit(
            emit_m13_rt_op_call(
                &RtOpCallSpec {
                    op_code: 0x101,
                    line_num,
                    name_str: hook.file_base,
                    regs: [ec_id, 0, 0],
                    cont_str: &loc_payload,
                },
                block,
                prog_ctx,
                state,
                hook.loc,
            ),
            state,
        );
    }
    finish_ok((), state)
}

/// Resolves `(file_basename, line_number)` from `span` via `state.source_map`.
///
/// # Arguments
///
/// * `span` - Target [`coblang_common::SourceSpan`].
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `span` cannot be resolved in `state.source_map`.
pub(super) fn resolve_span_file_and_line(
    span: coblang_common::SourceSpan,
    state: &ModuleLowerState<'_, '_>,
) -> Result<(String, i32)> {
    let (file_path, raw_line) =
        crate::lower_from_hir::resolve_span_or_unknown(span, state.source_map);
    let file_base = std::path::Path::new(&file_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&file_path)
        .to_owned();
    let line_num = i32::try_from(raw_line).unwrap_or(0);
    finish_ok((file_base, line_num), state)
}

/// Lowers `SEC_EXIT:<sec_end_u32>` (`-fsection-exit-check`) guard verification before `EXIT SECTION`.
///
/// # Arguments
///
/// * `sec_end_u32` - Inclusive end `ProcedureId` of the enclosing section.
/// * `hook` - Resolved `RtHookCtx` holding section name and diagnostic source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if storage pointer or fatal diagnostic emission fails.
pub(super) fn lower_m13_sec_exit_hook<'ctx, 'b, 'e: 'b>(
    sec_end_u32: u32,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = hook.loc;
    let raw = state.ctx.raw();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let target_pid = i32::try_from(sec_end_u32).unwrap_or(0);
    let target_v = emit_i32(target_pid, block, prog_ctx, state, loc);
    let zero_32 = emit_i32(0, block, prog_ctx, state, loc);
    let is_armed = match prog_ctx.prog.perform_style {
        coblang_hir::HirPerformStyle::IsoStack => {
            let stk_sym = format!("__cobol_pfm_stk_{}", prog_ctx.canon_sym);
            let base = emit_storage_ptr(
                &stk_sym,
                0,
                PERFORM_STACK_STORAGE_BYTES,
                block,
                prog_ctx,
                state,
                loc,
            );
            let sp = append_val(
                block,
                llvm::load(raw, base, i32_ty, loc, llvm::LoadStoreOptions::new()),
                prog_ctx.fallback_val,
            );
            let has_frame = append_val(
                block,
                arith::cmpi(raw, CmpiPredicate::Sgt, sp, zero_32, loc),
                prog_ctx.fallback_val,
            );
            let safe_sp = append_val(block, arith::maxsi(sp, zero_32, loc), prog_ctx.fallback_val);
            let top_ptr = append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, base, &[safe_sp], i32_ty, ptr_ty, loc),
                prog_ctx.fallback_val,
            );
            let top_val = append_val(
                block,
                llvm::load(raw, top_ptr, i32_ty, loc, llvm::LoadStoreOptions::new()),
                prog_ctx.fallback_val,
            );
            let eq_target = append_val(
                block,
                arith::cmpi(raw, CmpiPredicate::Eq, top_val, target_v, loc),
                prog_ctx.fallback_val,
            );
            append_val(
                block,
                arith::andi(has_frame, eq_target, loc),
                prog_ctx.fallback_val,
            )
        }
        coblang_hir::HirPerformStyle::OsVsContinuation => {
            let n = u32::try_from(prog_ctx.prog.procedures.len())
                .unwrap_or(1)
                .max(1);
            let slots_sym = format!("__cobol_pfm_slots_{}", prog_ctx.canon_sym);
            let base = emit_storage_ptr(
                &slots_sym,
                0,
                n.saturating_mul(4),
                block,
                prog_ctx,
                state,
                loc,
            );
            let slot_ptr = append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, base, &[target_v], i32_ty, ptr_ty, loc),
                prog_ctx.fallback_val,
            );
            let cnt = append_val(
                block,
                llvm::load(raw, slot_ptr, i32_ty, loc, llvm::LoadStoreOptions::new()),
                prog_ctx.fallback_val,
            );
            append_val(
                block,
                arith::cmpi(raw, CmpiPredicate::Sgt, cnt, zero_32, loc),
                prog_ctx.fallback_val,
            )
        }
    };

    emit_sec_exit_guard_if(is_armed, hook, block, prog_ctx, state);
    finish_ok((), state)
}

/// Emits the `scf.if` section-exit check firing `emit_fatal_leaving_call` when `is_armed` is false.
///
/// # Arguments
///
/// * `is_armed` - `i1` predicate indicating an active `PERFORM` frame covers the section.
/// * `hook` - Resolved `RtHookCtx` holding section name and diagnostic source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
pub(super) fn emit_sec_exit_guard_if<'ctx, 'b, 'e: 'b>(
    is_armed: Value<'ctx, 'b>,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) {
    let loc = hook.loc;
    let ok_reg = Region::new();
    let ok_blk = ok_reg.append_block(Block::new(&[]));
    let _ignored = ok_blk.append_operation(scf::r#yield(&[], loc));

    let err_reg = Region::new();
    let err_blk = err_reg.append_block(Block::new(&[]));
    keep_unit(
        emit_fatal_leaving_call(
            hook.file_base,
            hook.line_num,
            &hook.spec.name_text,
            &err_blk,
            prog_ctx,
            state,
            loc,
        ),
        state,
    );
    let _ignored = err_blk.append_operation(scf::r#yield(&[], loc));

    let _ignored = block.append_operation(scf::r#if(is_armed, &[], ok_reg, err_reg, loc));
}

/// Emits a fatal `libcob: <file>:<line>: error: code execution leaving <target>` call followed by `stop_run(1)`.
///
/// # Arguments
///
/// * `file_base` - Source file basename.
/// * `line_num` - 1-based source line number.
/// * `target_name` - Section name or `"PROCEDURE DIVISION"`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
pub(super) fn emit_fatal_leaving_call<'ctx, 'b, 'e: 'b>(
    file_base: &str,
    line_num: i32,
    target_name: &str,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let null_p = append_val(
        block,
        llvm::zero(llvm_ptr_type(state.ctx), loc),
        prog_ctx.fallback_val,
    );
    let zero_64 = emit_i64(0, block, prog_ctx, state, loc);
    let line_v = emit_i32(line_num, block, prog_ctx, state, loc);
    let (fp, fl) = emit_const_slice(file_base.as_bytes(), block, prog_ctx, state, loc);
    let (tp, tl) = emit_const_slice(target_name.as_bytes(), block, prog_ctx, state, loc);
    let op_v = emit_i32(0x100, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M13DebugPrepare,
        &[
            null_p, zero_64, line_v, fp, fl, op_v, zero_64, zero_64, zero_64, tp, tl,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    let one_32 = emit_i32(1, block, prog_ctx, state, loc);
    let stop_op =
        crate::ops::unwrap_built_op(CobolStopRunOp { status: one_32 }.build(state.ctx, loc), loc);
    let _ignored = block.append_operation(stop_op);
    finish_ok((), state)
}
