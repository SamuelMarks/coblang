//! Cohesive `sort_session_lowering` submodule for `lower_m16`.

use super::merge_and_io_lowering::{
    emit_bulk_pump_or_drain_postcheck, emit_giving_fanout, eval_sort_return_i64,
    sync_sort_return_if_nonzero,
};
use super::{SortBeginPlanSpec, SortSessionCtx};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, finish_ok, keep_ok, keep_unit,
};
use crate::lower_m10::store_i64_to_place;
use crate::lower_m14::{
    ABI_INLINE_HAS_ON, PostIoHandlers, SingleFileCloseReq, SingleFileOpenReq,
    emit_connector_handles, emit_eq_i32, emit_null_ptr, emit_post_io_dispatch,
    emit_single_file_close, emit_single_file_open, encode_decl_mask,
    prog_has_runtime_location_tracking, simple_item_place, sync_connector_registers,
};
use crate::ops::{CobolLoopOp, CobolPerformRangeOp, CobolYieldOp, RtDispatchTarget};
use crate::storage_init::make_runtime_field_spec;
use coblang_common::{Result, SourceSpan};
use coblang_hir::{
    HirCloseDisposition, HirFileConnector, HirFileRetrySpec, HirOpenMode, HirOpenOption,
    HirSortOutput, HirSortTransferFile,
};
use coblang_rt_core::{
    desc_codec::{DecodedTableSortPlan, RuntimeTableSortKey, encode_table_sort_plan},
    fileio_wire::POST_IO_CONTINUE,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, scf};
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike};

/// Serializes the `SD` sort/merge plan, calls `coblang_rt_sort_begin`, and initializes `SORT-RETURN`.
///
/// # Arguments
///
/// * `session` - Shared `SD` connector, `SORT-RETURN` register, and statement span.
/// * `plan_spec` - Multi-key, collating alphabet, and mode-flag configuration.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_const_slice`, `emit_rt_call` or a downstream fallible operation fails.
pub(super) fn emit_sort_or_merge_begin<'ctx, 'b, 'e: 'b>(
    session: &SortSessionCtx<'_>,
    plan_spec: &SortBeginPlanSpec<'_>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let collating_ranks = plan_spec
        .collating_alphabet
        .and_then(|idx| prog_ctx.prog.alphabets.get(idx))
        .map(|alpha| {
            let mut arr = [0_u8; 256];
            for (i, slot) in arr.iter_mut().enumerate() {
                *slot = alpha.ranks.get(i).copied().unwrap_or(0);
            }
            arr
        });
    let rt_keys: Vec<RuntimeTableSortKey> = plan_spec
        .keys
        .iter()
        .map(|k| RuntimeTableSortKey {
            direction: k.direction,
            rel_offset: k.offset,
            byte_len: k.length,
            spec: make_runtime_field_spec(k.ty.clone(), prog_ctx.prog.formatting),
        })
        .collect();
    let plan = DecodedTableSortPlan {
        stride: session.sd_fc.max_record_bytes.max(1),
        collating_ranks,
        keys: rt_keys,
    };
    let plan_bytes = encode_table_sort_plan(&plan);
    let (plan_ptr, plan_len) = emit_const_slice(&plan_bytes, block, prog_ctx, state, loc);
    let min_v = emit_i64(
        i64::from(session.sd_fc.min_record_bytes.max(1)),
        block,
        prog_ctx,
        state,
        loc,
    );
    let max_v = emit_i64(
        i64::from(
            session
                .sd_fc
                .max_record_bytes
                .max(session.sd_fc.min_record_bytes)
                .max(1),
        ),
        block,
        prog_ctx,
        state,
        loc,
    );
    let flags_v = emit_i32(plan_spec.flags, block, prog_ctx, state, loc);
    let init_rc = emit_rt_call(
        RtDispatchTarget::SortBegin,
        &[plan_ptr, plan_len, min_v, max_v, flags_v],
        block,
        prog_ctx,
        state,
        loc,
    );

    if let Some(sr_pl) = session
        .sort_return_item
        .and_then(|sr_id| simple_item_place(sr_id, prog_ctx, session.span))
    {
        let i64_ty = IntegerType::new(state.ctx.raw(), 64).into();
        let rc64 = append_val(
            block,
            arith::extsi(init_rc, i64_ty, loc),
            prog_ctx.fallback_val,
        );
        keep_unit(
            store_i64_to_place(rc64, &sr_pl, block, prog_ctx, state, loc),
            state,
        );
    }
    finish_ok((), state)
}

/// Emits the per-record `CobolLoopOp(READ -> SortRelease)` fallback loop when bulk `USING` pumping is ineligible.
///
/// # Arguments
///
/// * `fc` - Input file connector.
/// * `tf` - `USING` transfer file + declaratives.
/// * `session` - Shared `SD` connector, `SORT-RETURN` register, and statement span.
/// * `pump_blk` - Block inside the `opened_ok` `scf.if` region.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns `CoblangError` if `build_using_cond_region`, `emit_connector_handles` or a downstream fallible operation fails.
pub(super) fn emit_using_pump_record_loop<'ctx, 'b, 'e: 'b>(
    fc: &HirFileConnector,
    tf: &HirSortTransferFile,
    session: &SortSessionCtx<'_>,
    pump_blk: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let cond_region = keep_ok(
        build_using_cond_region(fc, tf, session.span, prog_ctx, state, loc),
        Region::new(),
        state,
    );

    let body_region = Region::new();
    let body_blk = body_region.append_block(Block::new(&[]));
    let bh = emit_connector_handles(fc, session.span, &body_blk, prog_ctx, state, loc);
    let actual_len = emit_rt_call(
        RtDispatchTarget::FileLastRecLen,
        &[],
        &body_blk,
        prog_ctx,
        state,
        loc,
    );
    let sr = keep_ok(
        eval_sort_return_i64(
            session.sort_return_item,
            session.span,
            &body_blk,
            prog_ctx,
            state,
            loc,
        ),
        prog_ctx.fallback_val,
        state,
    );
    let rel_rc = emit_rt_call(
        RtDispatchTarget::SortRelease,
        &[bh.rec_ptr, actual_len, sr],
        &body_blk,
        prog_ctx,
        state,
        loc,
    );
    keep_unit(
        sync_sort_return_if_nonzero(
            rel_rc,
            session.sort_return_item,
            session.span,
            &body_blk,
            prog_ctx,
            state,
            loc,
        ),
        state,
    );
    let _ignored = body_blk.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp { value: None }.build(state.ctx, loc),
        loc,
    ));

    let step_region = Region::new();
    let step_blk = step_region.append_block(Block::new(&[]));
    let _ignored = step_blk.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp { value: None }.build(state.ctx, loc),
        loc,
    ));

    let loop_op = crate::ops::unwrap_built_op(
        CobolLoopOp {
            loop_kind: "after_tier",
            test_pos: "before",
            cond_region,
            body_region,
            step_region,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = pump_blk.append_operation(loop_op);
    finish_ok((), state)
}

/// Emits `M13DebugSetSuppress(mode)` when `WITH DEBUGGING MODE` is active on the enclosing program.
///
/// # Arguments
///
/// * `mode` - NIST `DB` procedure suppression mode (`3` = `"SORT INPUT"`, `4` = `"SORT OUTPUT"`, `5` = `"MERGE OUTPUT"`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
pub(super) fn emit_sort_debug_suppress_if_active<'ctx, 'b, 'e: 'b>(
    mode: i32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    if state
        .m13_units
        .get(&prog_ctx.prog.id)
        .is_some_and(|u| u.debugging_mode == coblang_hir::HirDebugCompileMode::WithDebuggingMode)
    {
        let mode_v = emit_i32(mode, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M13DebugSetSuppress,
            &[mode_v],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
}

/// Emits the bulk C-ABI `SortPumpUsingConnector` fast path and its fatal/return postcheck for one `USING` file.
///
/// # Arguments
///
/// * `fc` - Eligible `USING` input file connector.
/// * `session` - Shared `SD` connector, `SORT-RETURN` register, and statement span.
/// * `pump_blk` - Block inside the `opened_ok` `scf.if` region.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
pub(super) fn emit_bulk_using_pump<'ctx, 'b, 'e: 'b>(
    fc: &HirFileConnector,
    session: &SortSessionCtx<'_>,
    pump_blk: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let bh = emit_connector_handles(fc, session.span, pump_blk, prog_ctx, state, loc);
    let sr = keep_ok(
        eval_sort_return_i64(
            session.sort_return_item,
            session.span,
            pump_blk,
            prog_ctx,
            state,
            loc,
        ),
        prog_ctx.fallback_val,
        state,
    );
    let pump_rc = emit_rt_call(
        RtDispatchTarget::SortPumpUsingConnector,
        &[
            bh.spec_ptr,
            bh.spec_len,
            bh.rec_ptr,
            bh.rec_max_len,
            bh.status_ptr,
            sr,
        ],
        pump_blk,
        prog_ctx,
        state,
        loc,
    );
    keep_unit(
        emit_bulk_pump_or_drain_postcheck(pump_rc, &bh, session, pump_blk, prog_ctx, state, loc),
        state,
    );
}

/// Emits `OPEN INPUT -> CobolLoopOp(READ -> SortRelease) -> CLOSE` for one `USING` file.
///
/// # Arguments
///
/// * `tf` - `USING` transfer file + declaratives.
/// * `session` - Shared `SD` connector, `SORT-RETURN` register, and statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_single_file_open`, `emit_connector_handles` or a downstream fallible operation fails.
pub(super) fn emit_using_pump<'ctx, 'b, 'e: 'b>(
    tf: &HirSortTransferFile,
    session: &SortSessionCtx<'_>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let open_req = SingleFileOpenReq {
        fc_id: tf.file,
        mode: HirOpenMode::Input,
        option: HirOpenOption::SortUsing,
        retry: HirFileRetrySpec::None,
        decls: &tf.decls,
        span: session.span,
    };
    let open_rc = keep_ok(
        emit_single_file_open(&open_req, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let opened_ok = emit_eq_i32(open_rc, POST_IO_CONTINUE, block, prog_ctx, state, loc);

    let pump_then = Region::new();
    let pump_blk = pump_then.append_block(Block::new(&[]));
    if let Some(fc) = prog_ctx.prog.files.get(tf.file.as_u32() as usize) {
        let can_bulk_pump = !prog_has_runtime_location_tracking(prog_ctx.prog, state)
            && encode_decl_mask(&tf.decls) == 0
            && fc.depending_on_item.is_none()
            && fc.relative_key_item.is_none();
        if can_bulk_pump {
            emit_bulk_using_pump(fc, session, &pump_blk, prog_ctx, state, loc);
        } else {
            keep_unit(
                emit_using_pump_record_loop(fc, tf, session, &pump_blk, prog_ctx, state, loc),
                state,
            );
        }

        let close_req = SingleFileCloseReq {
            fc_id: tf.file,
            disp: HirCloseDisposition::Standard,
            decls: &tf.decls,
            span: session.span,
        };
        let _ignored = keep_ok(
            emit_single_file_close(&close_req, &pump_blk, prog_ctx, state, loc),
            prog_ctx.fallback_val,
            state,
        );
    }
    let _ignored = pump_blk.append_operation(scf::r#yield(&[], loc));

    let pump_else = Region::new();
    let pump_else_blk = pump_else.append_block(Block::new(&[]));
    let _ignored = pump_else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(opened_ok, &[], pump_then, pump_else, loc));
    finish_ok((), state)
}

/// Builds the `READ NEXT` condition region for [`emit_using_pump`].
///
/// # Arguments
///
/// * `fc` - Input file connector.
/// * `tf` - Transfer file spec.
/// * `span` - Statement span.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_connector_handles`, `emit_rt_call` or a downstream fallible operation fails.
pub(super) fn build_using_cond_region<'ctx>(
    fc: &HirFileConnector,
    tf: &HirSortTransferFile,
    span: SourceSpan,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, '_>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Region<'ctx>> {
    let cond_region = Region::new();
    let cond_blk = cond_region.append_block(Block::new(&[]));
    let h = emit_connector_handles(fc, span, &cond_blk, prog_ctx, state, loc);
    let null_ptr = emit_null_ptr(&cond_blk, prog_ctx, state, loc);
    let z0 = emit_i32(0, &cond_blk, prog_ctx, state, loc);
    let z64 = emit_i64(0, &cond_blk, prog_ctx, state, loc);
    let inl_on = emit_i32(ABI_INLINE_HAS_ON, &cond_blk, prog_ctx, state, loc);
    let dmask = emit_i32(encode_decl_mask(&tf.decls), &cond_blk, prog_ctx, state, loc);

    let read_rc = emit_rt_call(
        RtDispatchTarget::FileRead,
        &[
            h.spec_ptr,
            h.spec_len,
            h.rec_ptr,
            h.rec_max_len,
            z0,
            z0,
            null_ptr,
            z64,
            z64,
            z0,
            inl_on,
            h.status_ptr,
            dmask,
        ],
        &cond_blk,
        prog_ctx,
        state,
        loc,
    );
    keep_unit(
        sync_connector_registers(fc, 0x03, span, &cond_blk, prog_ctx, state, loc),
        state,
    );
    keep_unit(
        emit_post_io_dispatch(
            read_rc,
            (h.spec_ptr, h.spec_len),
            &PostIoHandlers::decls_only(&tf.decls),
            &cond_blk,
            prog_ctx,
            state,
            loc,
        ),
        state,
    );
    let cont_v = emit_i32(POST_IO_CONTINUE, &cond_blk, prog_ctx, state, loc);
    let is_done = append_val(
        &cond_blk,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, read_rc, cont_v, loc),
        prog_ctx.fallback_val,
    );
    let _ignored = cond_blk.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp {
            value: Some(is_done),
        }
        .build(state.ctx, loc),
        loc,
    ));
    finish_ok(cond_region, state)
}

/// Finalizes input (`coblang_rt_sort_finish_input`), runs `GIVING` or `OUTPUT PROCEDURE`, and ends the session.
///
/// # Arguments
///
/// * `session` - Shared `SD` connector, `SORT-RETURN` register, and statement span.
/// * `output` - `GIVING` files or `OUTPUT PROCEDURE`.
/// * `out_dbg_mode` - NIST `DB` entry mode (`4` = `"SORT OUTPUT"`, `5` = `"MERGE OUTPUT"`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns `CoblangError` if `eval_sort_return_i64`, `emit_rt_call` or a downstream fallible operation fails.
pub(super) fn emit_finish_and_output_phase<'ctx, 'b, 'e: 'b>(
    session: &SortSessionCtx<'_>,
    output: &HirSortOutput,
    out_dbg_mode: i32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let sr = keep_ok(
        eval_sort_return_i64(
            session.sort_return_item,
            session.span,
            block,
            prog_ctx,
            state,
            loc,
        ),
        prog_ctx.fallback_val,
        state,
    );
    let fin_rc = emit_rt_call(
        RtDispatchTarget::SortFinishInput,
        &[sr],
        block,
        prog_ctx,
        state,
        loc,
    );
    keep_unit(
        sync_sort_return_if_nonzero(
            fin_rc,
            session.sort_return_item,
            session.span,
            block,
            prog_ctx,
            state,
            loc,
        ),
        state,
    );

    let fin_ok = emit_eq_i32(fin_rc, 0, block, prog_ctx, state, loc);
    let out_then = Region::new();
    let out_blk = out_then.append_block(Block::new(&[]));

    match output {
        HirSortOutput::Procedure { start, end } => {
            emit_sort_debug_suppress_if_active(out_dbg_mode, &out_blk, prog_ctx, state, loc);
            let op = crate::ops::unwrap_built_op(
                CobolPerformRangeOp {
                    start_proc: start.as_u32(),
                    end_proc: end.as_u32(),
                }
                .build(state.ctx, loc),
                loc,
            );
            let _ignored = out_blk.append_operation(op);
        }
        HirSortOutput::Giving(files) => {
            keep_unit(
                emit_giving_fanout(session, files, &out_blk, prog_ctx, state, loc),
                state,
            );
        }
    }
    let _ignored = out_blk.append_operation(scf::r#yield(&[], loc));

    let out_else = Region::new();
    let out_else_blk = out_else.append_block(Block::new(&[]));
    let _ignored = out_else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(fin_ok, &[], out_then, out_else, loc));

    let end_rc = emit_rt_call(RtDispatchTarget::SortEnd, &[], block, prog_ctx, state, loc);
    sync_sort_return_if_nonzero(
        end_rc,
        session.sort_return_item,
        session.span,
        block,
        prog_ctx,
        state,
        loc,
    )
}
