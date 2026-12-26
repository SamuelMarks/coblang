//! Cohesive `merge_and_io_lowering` submodule for `lower_m16`.

use super::{GivingRecordSlice, SortSessionCtx};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_storage_ptr, eval_expr_as_i64, finish_ok, keep_ok, keep_unit,
};
use crate::lower_m10::store_i64_to_place;
use crate::lower_m14::{
    ConnectorSsaHandles, PostIoHandlers, SingleFileCloseReq, SingleFileOpenReq,
    emit_connector_handles, emit_post_io_dispatch, emit_single_file_close, emit_single_file_open,
    encode_decl_mask, eval_rel_key_i64, prog_has_runtime_location_tracking, simple_item_place,
    sync_connector_registers,
};
use crate::ops::{CobolLoopOp, CobolYieldOp, RtDispatchTarget};
use coblang_common::{DataItemId, Result, SourceSpan};
use coblang_hir::{
    HirCloseDisposition, HirExpr, HirFileConnector, HirFileRetrySpec, HirOpenMode, HirOpenOption,
    HirRecordFormat, HirSortTransferFile,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Value};

/// Opens all `GIVING` files, fans out every sorted record from `coblang_rt_sort_return` to each file, and closes them.
///
/// # Arguments
///
/// * `session` - Shared `SD` connector, `SORT-RETURN` register, and statement span.
/// * `giving_files` - Target `GIVING` files.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_single_file_open`, `emit_connector_handles` or a downstream fallible operation fails.
pub(super) fn emit_giving_fanout<'ctx, 'b, 'e: 'b>(
    session: &SortSessionCtx<'_>,
    giving_files: &[HirSortTransferFile],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    for gf in giving_files {
        let open_req = SingleFileOpenReq {
            fc_id: gf.file,
            mode: HirOpenMode::Output,
            option: HirOpenOption::Standard,
            retry: HirFileRetrySpec::None,
            decls: &gf.decls,
            span: session.span,
        };
        let _ignored = keep_ok(
            emit_single_file_open(&open_req, block, prog_ctx, state, loc),
            prog_ctx.fallback_val,
            state,
        );
    }

    let bulk_out_fc = match giving_files {
        [gf] if !prog_has_runtime_location_tracking(prog_ctx.prog, state)
            && encode_decl_mask(&gf.decls) == 0 =>
        {
            prog_ctx
                .prog
                .files
                .get(gf.file.as_u32() as usize)
                .filter(|fc| {
                    fc.depending_on_item.is_none()
                        && fc.relative_key_item.is_none()
                        && fc.linage.is_none()
                })
        }
        _ => None,
    };

    if let Some(out_fc) = bulk_out_fc {
        emit_bulk_giving_drain(session, out_fc, block, prog_ctx, state, loc);
    } else {
        emit_giving_fanout_record_loop(session, giving_files, block, prog_ctx, state, loc);
    }

    for gf in giving_files {
        let close_req = SingleFileCloseReq {
            fc_id: gf.file,
            disp: HirCloseDisposition::Standard,
            decls: &gf.decls,
            span: session.span,
        };
        let _ignored = keep_ok(
            emit_single_file_close(&close_req, block, prog_ctx, state, loc),
            prog_ctx.fallback_val,
            state,
        );
    }
    finish_ok((), state)
}

/// Emits the single-file bulk C-ABI `SortDrainGivingConnector` fast path and its fatal/return postcheck.
///
/// # Arguments
///
/// * `session` - Shared `SD` connector, `SORT-RETURN` register, and statement span.
/// * `out_fc` - Single eligible `GIVING` output file connector.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
pub(super) fn emit_bulk_giving_drain<'ctx, 'b, 'e: 'b>(
    session: &SortSessionCtx<'_>,
    out_fc: &HirFileConnector,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let sd_h = emit_connector_handles(session.sd_fc, session.span, block, prog_ctx, state, loc);
    let gh = emit_connector_handles(out_fc, session.span, block, prog_ctx, state, loc);
    let sd_pad = emit_i32(
        i32::from(session.sd_fc.padding_byte),
        block,
        prog_ctx,
        state,
        loc,
    );
    let fd_min = emit_i64(
        i64::from(out_fc.min_record_bytes.max(1)),
        block,
        prog_ctx,
        state,
        loc,
    );
    let is_var = emit_i32(
        i32::from(out_fc.record_format == HirRecordFormat::Varying),
        block,
        prog_ctx,
        state,
        loc,
    );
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
    let drain_rc = emit_rt_call(
        RtDispatchTarget::SortDrainGivingConnector,
        &[
            gh.spec_ptr,
            gh.spec_len,
            sd_h.rec_ptr,
            sd_h.rec_max_len,
            sd_pad,
            gh.rec_ptr,
            fd_min,
            gh.rec_max_len,
            is_var,
            gh.status_ptr,
            sr,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    keep_unit(
        emit_bulk_pump_or_drain_postcheck(drain_rc, &gh, session, block, prog_ctx, state, loc),
        state,
    );
}

/// Builds the `SortReturn` loop-condition region for `emit_giving_fanout_record_loop`, staging `ret_len` into `idx_scratch_sym`.
///
/// # Arguments
///
/// * `session` - Shared `SD` connector, `SORT-RETURN` register, and statement span.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
pub(super) fn build_giving_cond_region<'ctx>(
    session: &SortSessionCtx<'_>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, '_>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Region<'ctx> {
    let cond_region = Region::new();
    let cond_blk = cond_region.append_block(Block::new(&[]));
    let sd_h = emit_connector_handles(session.sd_fc, session.span, &cond_blk, prog_ctx, state, loc);
    let pad_v = emit_i32(
        i32::from(session.sd_fc.padding_byte),
        &cond_blk,
        prog_ctx,
        state,
        loc,
    );
    let sr = keep_ok(
        eval_sort_return_i64(
            session.sort_return_item,
            session.span,
            &cond_blk,
            prog_ctx,
            state,
            loc,
        ),
        prog_ctx.fallback_val,
        state,
    );
    let ret_len = emit_rt_call(
        RtDispatchTarget::SortReturn,
        &[sd_h.rec_ptr, sd_h.rec_max_len, pad_v, sr],
        &cond_blk,
        prog_ctx,
        state,
        loc,
    );
    let scratch_ptr = emit_storage_ptr(
        &prog_ctx.idx_scratch_sym,
        0,
        8,
        &cond_blk,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = cond_blk.append_operation(llvm::store(
        state.ctx.raw(),
        ret_len,
        scratch_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let z64 = emit_i64(0, &cond_blk, prog_ctx, state, loc);
    let is_done = append_val(
        &cond_blk,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Slt, ret_len, z64, loc),
        prog_ctx.fallback_val,
    );
    let _ignored = cond_blk.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp {
            value: Some(is_done),
        }
        .build(state.ctx, loc),
        loc,
    ));
    cond_region
}

/// Emits the per-record `CobolLoopOp(SortReturn -> FileWrite...)` fanout loop across `giving_files`.
///
/// # Arguments
///
/// * `session` - Shared `SD` connector, `SORT-RETURN` register, and statement span.
/// * `giving_files` - Target `GIVING` files.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
pub(super) fn emit_giving_fanout_record_loop<'ctx, 'b, 'e: 'b>(
    session: &SortSessionCtx<'_>,
    giving_files: &[HirSortTransferFile],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let i64_ty = IntegerType::new(state.ctx.raw(), 64).into();
    let cond_region = build_giving_cond_region(session, prog_ctx, state, loc);

    let body_region = Region::new();
    let body_blk = body_region.append_block(Block::new(&[]));
    let b_scratch = emit_storage_ptr(
        &prog_ctx.idx_scratch_sym,
        0,
        8,
        &body_blk,
        prog_ctx,
        state,
        loc,
    );
    let cur_len = append_val(
        &body_blk,
        llvm::load(
            state.ctx.raw(),
            b_scratch,
            i64_ty,
            loc,
            llvm::LoadStoreOptions::new(),
        ),
        prog_ctx.fallback_val,
    );
    let body_sd_handles =
        emit_connector_handles(session.sd_fc, session.span, &body_blk, prog_ctx, state, loc);
    let rec_slice = GivingRecordSlice {
        sd_rec_ptr: body_sd_handles.rec_ptr,
        cur_len,
        span: session.span,
    };

    for gf in giving_files {
        let Some(out_fc) = prog_ctx.prog.files.get(gf.file.as_u32() as usize) else {
            continue;
        };
        keep_unit(
            emit_single_giving_write(out_fc, gf, &rec_slice, &body_blk, prog_ctx, state, loc),
            state,
        );
    }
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
    let _ignored = block.append_operation(loop_op);
}

/// Copies and pads a returned `SD` record into `dst_rec_ptr`, updates `DEPENDING ON`, and returns `write_len`.
///
/// # Arguments
///
/// * `out_fc` - Output `GIVING` file connector.
/// * `dst_rec_ptr` - Destination `FD` record buffer pointer.
/// * `src` - Source `SD` record pointer, byte length, and statement span.
/// * `body_blk` - Loop body block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
pub(super) fn copy_and_pad_giving_record<'ctx, 'b, 'e: 'b>(
    out_fc: &HirFileConnector,
    dst_rec_ptr: Value<'ctx, 'b>,
    src: &GivingRecordSlice<'ctx, 'b>,
    body_blk: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let max_u32 = out_fc.max_record_bytes.max(1);
    let min_u32 = out_fc.min_record_bytes.max(1);
    let max_val = emit_i64(i64::from(max_u32), body_blk, prog_ctx, state, loc);
    let min_val = emit_i64(i64::from(min_u32), body_blk, prog_ctx, state, loc);

    let write_len = match out_fc.record_format {
        HirRecordFormat::Fixed => max_val,
        HirRecordFormat::Varying => {
            let lo = append_val(
                body_blk,
                arith::maxsi(src.cur_len, min_val, loc),
                prog_ctx.fallback_val,
            );
            append_val(
                body_blk,
                arith::minsi(lo, max_val, loc),
                prog_ctx.fallback_val,
            )
        }
    };
    if let Some(dep_pl) = out_fc
        .depending_on_item
        .and_then(|dep_id| simple_item_place(dep_id, prog_ctx, src.span))
    {
        keep_unit(
            store_i64_to_place(write_len, &dep_pl, body_blk, prog_ctx, state, loc),
            state,
        );
    }

    let copy_n = append_val(
        body_blk,
        arith::minsi(src.cur_len, max_val, loc),
        prog_ctx.fallback_val,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::RawCopy,
        &[dst_rec_ptr, src.sd_rec_ptr, copy_n],
        body_blk,
        prog_ctx,
        state,
        loc,
    );
    let tail_len = append_val(
        body_blk,
        arith::subi(max_val, copy_n, loc),
        prog_ctx.fallback_val,
    );
    let i8_ty = IntegerType::new(state.ctx.raw(), 8).into();
    let tail_ptr = append_val(
        body_blk,
        llvm::get_element_ptr_dynamic(
            state.ctx.raw(),
            dst_rec_ptr,
            &[copy_n],
            i8_ty,
            crate::ops::llvm_ptr_type(state.ctx),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let pad_bytes = vec![out_fc.padding_byte; max_u32 as usize];
    let (pad_ptr, _) = emit_const_slice(&pad_bytes, body_blk, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::RawCopy,
        &[tail_ptr, pad_ptr, tail_len],
        body_blk,
        prog_ctx,
        state,
        loc,
    );
    write_len
}

/// Copies a sorted record into `out_fc`'s record buffer and emits `FileWrite` for one `GIVING` target.
///
/// # Arguments
///
/// * `out_fc` - Output `GIVING` file connector.
/// * `gf` - Transfer file spec.
/// * `src` - Source `SD` record pointer, byte length, and statement span.
/// * `body_blk` - Loop body block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_connector_handles`, `store_i64_to_place` or a downstream fallible operation fails.
pub(super) fn emit_single_giving_write<'ctx, 'b, 'e: 'b>(
    out_fc: &HirFileConnector,
    gf: &HirSortTransferFile,
    src: &GivingRecordSlice<'ctx, 'b>,
    body_blk: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let gh = emit_connector_handles(out_fc, src.span, body_blk, prog_ctx, state, loc);
    let write_len =
        copy_and_pad_giving_record(out_fc, gh.rec_ptr, src, body_blk, prog_ctx, state, loc);

    let rel_key_in = keep_ok(
        eval_rel_key_i64(out_fc, src.span, body_blk, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let z0 = emit_i32(0, body_blk, prog_ctx, state, loc);
    let z64_b = emit_i64(0, body_blk, prog_ctx, state, loc);
    let dmask = emit_i32(encode_decl_mask(&gf.decls), body_blk, prog_ctx, state, loc);
    let w_rc = emit_rt_call(
        RtDispatchTarget::FileWrite,
        &[
            gh.spec_ptr,
            gh.spec_len,
            gh.rec_ptr,
            write_len,
            z0,
            z64_b,
            rel_key_in,
            z0,
            z0,
            gh.status_ptr,
            dmask,
        ],
        body_blk,
        prog_ctx,
        state,
        loc,
    );
    keep_unit(
        sync_connector_registers(out_fc, 0x06, src.span, body_blk, prog_ctx, state, loc),
        state,
    );
    emit_post_io_dispatch(
        w_rc,
        (gh.spec_ptr, gh.spec_len),
        &PostIoHandlers::decls_only(&gf.decls),
        body_blk,
        prog_ctx,
        state,
        loc,
    )
}

/// Evaluates `SORT-RETURN` as an `i64` (`0` when undeclared).
///
/// # Arguments
///
/// * `sr_opt` - Optional `SORT-RETURN` `DataItemId`.
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
pub(super) fn eval_sort_return_i64<'ctx, 'b, 'e: 'b>(
    sr_opt: Option<DataItemId>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    if let Some(sr_pl) = sr_opt.and_then(|sr_id| simple_item_place(sr_id, prog_ctx, span)) {
        eval_expr_as_i64(&HirExpr::Place(sr_pl), block, prog_ctx, state)
    } else {
        finish_ok(emit_i64(0, block, prog_ctx, state, loc), state)
    }
}

/// Stores `16` into `SORT-RETURN` whenever `rc != 0`.
///
/// # Arguments
///
/// * `rc` - `i32` status returned by `coblang_rt_sort_*`.
/// * `sr_opt` - Optional `SORT-RETURN` `DataItemId`.
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns `CoblangError` if `store_i64_to_place` or a downstream fallible operation fails.
pub(super) fn sync_sort_return_if_nonzero<'ctx, 'b, 'e: 'b>(
    rc: Value<'ctx, 'b>,
    sr_opt: Option<DataItemId>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let Some(sr_pl) = sr_opt.and_then(|sr_id| simple_item_place(sr_id, prog_ctx, span)) else {
        return Ok(());
    };
    let z0 = emit_i32(0, block, prog_ctx, state, loc);
    let failed = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, rc, z0, loc),
        prog_ctx.fallback_val,
    );
    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    let c16 = emit_i64(16, &then_blk, prog_ctx, state, loc);
    keep_unit(
        store_i64_to_place(c16, &sr_pl, &then_blk, prog_ctx, state, loc),
        state,
    );
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));
    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(failed, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}

/// Checks the `i32` return code from bulk `SORT` pump or drain connector helpers.
///
/// Invokes [`RtDispatchTarget::FileFatalAbort`] when `rc == -1` and synchronizes `SORT-RETURN`
/// when `rc != 0` after [`RtDispatchTarget::SortPumpUsingConnector`] or
/// [`RtDispatchTarget::SortDrainGivingConnector`].
///
/// # Arguments
///
/// * `rc` - Returned `i32` status (`0` ok, `16` sort abort, `-1` fatal file error).
/// * `handles` - Resolved `ConnectorSsaHandles` carrying `(spec_ptr, spec_len)`.
/// * `session` - Shared `SD` connector, `SORT-RETURN` register, and statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call`, `sync_sort_return_if_nonzero` or a downstream fallible operation fails.
pub(super) fn emit_bulk_pump_or_drain_postcheck<'ctx, 'b, 'e: 'b>(
    rc: Value<'ctx, 'b>,
    handles: &ConnectorSsaHandles<'ctx, 'b>,
    session: &SortSessionCtx<'_>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let neg_one = emit_i32(-1, block, prog_ctx, state, loc);
    let is_fatal = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, rc, neg_one, loc),
        prog_ctx.fallback_val,
    );
    let fatal_reg = Region::new();
    let fatal_blk = fatal_reg.append_block(Block::new(&[]));
    let _ignored = emit_rt_call(
        RtDispatchTarget::FileFatalAbort,
        &[handles.spec_ptr, handles.spec_len],
        &fatal_blk,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = fatal_blk.append_operation(scf::r#yield(&[], loc));

    let cont_reg = Region::new();
    let cont_blk = cont_reg.append_block(Block::new(&[]));
    keep_unit(
        sync_sort_return_if_nonzero(
            rc,
            session.sort_return_item,
            session.span,
            &cont_blk,
            prog_ctx,
            state,
            loc,
        ),
        state,
    );
    let _ignored = cont_blk.append_operation(scf::r#yield(&[], loc));

    let _ignored = block.append_operation(scf::r#if(is_fatal, &[], fatal_reg, cont_reg, loc));
    finish_ok((), state)
}
