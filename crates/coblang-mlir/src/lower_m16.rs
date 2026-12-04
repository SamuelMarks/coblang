//! Milestone M16 (`SORT`, `MERGE`, `RELEASE`, `RETURN`, and `SORT-RETURN`) HIR-to-`cobol` MLIR lowering.

#![forbid(unsafe_code)]

use coblang_common::{DataItemId, Result, SourceSpan};
use coblang_hir::{
    HirCloseDisposition, HirExpr, HirFileConnector, HirMergeFileStmt, HirOpenMode, HirOpenOption,
    HirRecordFormat, HirReleaseStmt, HirReturnStmt, HirSortDuplicates, HirSortFileStmt,
    HirSortInput, HirSortKeyDesc, HirSortOutput, HirSortTransferFile,
};
use coblang_rt_core::{
    desc_codec::{DecodedTableSortPlan, RuntimeTableSortKey, encode_table_sort_plan},
    fileio_wire::POST_IO_CONTINUE,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Value};

use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_storage_ptr, eval_expr_as_i64, lower_place_view, lower_stmt,
};
use crate::lower_m10::store_i64_to_place;
use crate::lower_m14::{
    ABI_INLINE_HAS_ON, emit_connector_handles, emit_eq_i32, emit_null_ptr, emit_post_io_dispatch,
    emit_single_file_close, emit_single_file_open, encode_decl_mask, eval_active_write_len,
    eval_rel_key_i64, prog_has_runtime_location_tracking, simple_item_place,
    sync_connector_registers,
};
use crate::ops::{CobolLoopOp, CobolPerformRangeOp, CobolYieldOp, RtDispatchTarget};
use crate::storage_init::make_runtime_field_spec;

/// Bit flag on `coblang_rt_sort_begin`: `MERGE` session (`1 << 0`).
const ABI_SORT_FLAG_MERGE: i32 = 1 << 0;
/// Bit flag on `coblang_rt_sort_begin`: `WITH DUPLICATES IN ORDER` (`1 << 1`).
const ABI_SORT_FLAG_DUPLICATES: i32 = 1 << 1;

///Lowers `HirStmt::SortFile` (`SORT sd ON ... {USING | INPUT PROCEDURE} {GIVING | OUTPUT PROCEDURE}`).
///
/// # Arguments
///
/// * `stmt` - Resolved [`HirSortFileStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on MLIR build failure.
pub(crate) fn lower_sort_file<'ctx, 'b, 'e: 'b>(
    stmt: &HirSortFileStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc(stmt.span)?;
    let Some(sd_fc) = prog_ctx.prog.files.get(stmt.sd_file.as_u32() as usize) else {
        return Ok(());
    };
    let flags = match stmt.duplicates {
        HirSortDuplicates::Arbitrary => 0,
        HirSortDuplicates::InOrder => ABI_SORT_FLAG_DUPLICATES,
    };
    emit_sort_or_merge_begin(
        sd_fc,
        &stmt.keys,
        stmt.collating_alphabet,
        flags,
        stmt.sort_return_item,
        stmt.span,
        block,
        prog_ctx,
        state,
        loc,
    )?;

    match &stmt.input {
        HirSortInput::Procedure { start, end } => {
            if state.m13_units.get(&prog_ctx.prog.id).is_some_and(|u| {
                u.debugging_mode == coblang_hir::HirDebugCompileMode::WithDebuggingMode
            }) {
                let mode_v = emit_i32(3, block, prog_ctx, state, loc);
                let _ = emit_rt_call(
                    RtDispatchTarget::M13DebugSetSuppress,
                    &[mode_v],
                    block,
                    prog_ctx,
                    state,
                    loc,
                )?;
            }
            let op = CobolPerformRangeOp {
                start_proc: start.as_u32(),
                end_proc: end.as_u32(),
            }
            .build(state.ctx, loc)?;
            let _ = block.append_operation(op);
        }
        HirSortInput::Using(files) => {
            for tf in files {
                emit_using_pump(
                    tf,
                    stmt.sort_return_item,
                    stmt.span,
                    block,
                    prog_ctx,
                    state,
                    loc,
                )?;
            }
        }
    }

    emit_finish_and_output_phase(
        sd_fc,
        &stmt.output,
        stmt.sort_return_item,
        4,
        stmt.span,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Lowers `HirStmt::MergeFile` (`MERGE sd ON ... USING f1 f2 ... {GIVING | OUTPUT PROCEDURE}`).
///
/// # Arguments
///
/// * `stmt` - Resolved [`HirMergeFileStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on MLIR build failure.
pub(crate) fn lower_merge_file<'ctx, 'b, 'e: 'b>(
    stmt: &HirMergeFileStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc(stmt.span)?;
    let Some(sd_fc) = prog_ctx.prog.files.get(stmt.sd_file.as_u32() as usize) else {
        return Ok(());
    };
    emit_sort_or_merge_begin(
        sd_fc,
        &stmt.keys,
        stmt.collating_alphabet,
        ABI_SORT_FLAG_MERGE | ABI_SORT_FLAG_DUPLICATES,
        stmt.sort_return_item,
        stmt.span,
        block,
        prog_ctx,
        state,
        loc,
    )?;

    for tf in &stmt.using_files {
        let _ = emit_rt_call(
            RtDispatchTarget::SortBeginMergeStream,
            &[],
            block,
            prog_ctx,
            state,
            loc,
        )?;
        emit_using_pump(
            tf,
            stmt.sort_return_item,
            stmt.span,
            block,
            prog_ctx,
            state,
            loc,
        )?;
    }

    emit_finish_and_output_phase(
        sd_fc,
        &stmt.output,
        stmt.sort_return_item,
        5,
        stmt.span,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Lowers `HirStmt::ReleaseRecord` (`RELEASE sd-rec [FROM src]`).
///
/// # Arguments
///
/// * `stmt` - Resolved [`HirReleaseStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on MLIR build failure.
pub(crate) fn lower_release_record<'ctx, 'b, 'e: 'b>(
    stmt: &HirReleaseStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    for mv in &stmt.pre_from_moves {
        lower_stmt(mv, block, prog_ctx, state)?;
    }
    let loc = state.loc(stmt.span)?;
    let Some(sd_fc) = prog_ctx.prog.files.get(stmt.sd_file.as_u32() as usize) else {
        return Ok(());
    };
    let rec_pv = lower_place_view(&stmt.record_place, block, prog_ctx, state)?;
    let rec_len = eval_active_write_len(sd_fc, rec_pv.len_i64, stmt.span, block, prog_ctx, state)?;
    let sr_val = eval_sort_return_i64(
        stmt.sort_return_item,
        stmt.span,
        block,
        prog_ctx,
        state,
        loc,
    )?;
    let rc = emit_rt_call(
        RtDispatchTarget::SortRelease,
        &[rec_pv.ptr, rec_len, sr_val],
        block,
        prog_ctx,
        state,
        loc,
    )?;
    sync_sort_return_if_nonzero(
        rc,
        stmt.sort_return_item,
        stmt.span,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Lowers `HirStmt::ReturnRecord` (`RETURN sd-file RECORD [INTO dst] AT END ...`).
///
/// # Arguments
///
/// * `stmt` - Resolved [`HirReturnStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on MLIR build failure.
pub(crate) fn lower_return_record<'ctx, 'b, 'e: 'b>(
    stmt: &HirReturnStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc(stmt.span)?;
    let Some(sd_fc) = prog_ctx.prog.files.get(stmt.sd_file.as_u32() as usize) else {
        return Ok(());
    };
    let sd_h = emit_connector_handles(sd_fc, stmt.span, block, prog_ctx, state, loc)?;
    let pad_v = emit_i32(i32::from(sd_fc.padding_byte), block, prog_ctx, state, loc);
    let sr_val = eval_sort_return_i64(
        stmt.sort_return_item,
        stmt.span,
        block,
        prog_ctx,
        state,
        loc,
    )?;

    let ret_len = emit_rt_call(
        RtDispatchTarget::SortReturn,
        &[sd_h.rec_ptr, sd_h.rec_max_len, pad_v, sr_val],
        block,
        prog_ctx,
        state,
        loc,
    )?;

    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let is_record = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Sge, ret_len, z64, loc),
        prog_ctx.fallback_val,
    );

    let ok_reg = Region::new();
    let ok_blk = ok_reg.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    if let Some(dep_pl) = sd_fc
        .depending_on_item
        .and_then(|dep_id| simple_item_place(dep_id, prog_ctx, stmt.span))
    {
        store_i64_to_place(ret_len, &dep_pl, &ok_blk, prog_ctx, state, loc)?;
    }
    for mv in &stmt.into_moves {
        lower_stmt(mv, &ok_blk, prog_ctx, state)?;
    }
    for st in &stmt.not_at_end {
        lower_stmt(st, &ok_blk, prog_ctx, state)?;
    }
    let _ = ok_blk.append_operation(scf::r#yield(&[], loc));

    let end_reg = Region::new();
    let end_blk = end_reg.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    let neg_two = emit_i64(-2, &end_blk, prog_ctx, state, loc);
    let is_aborted = append_val(
        &end_blk,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, ret_len, neg_two, loc),
        prog_ctx.fallback_val,
    );
    if let Some(sr_pl) = stmt
        .sort_return_item
        .and_then(|sr_id| simple_item_place(sr_id, prog_ctx, stmt.span))
    {
        let ab_then = Region::new();
        let ab_blk = ab_then.append_block(Block::new(&[]));
        let c16 = emit_i64(16, &ab_blk, prog_ctx, state, loc);
        store_i64_to_place(c16, &sr_pl, &ab_blk, prog_ctx, state, loc)?;
        let _ = ab_blk.append_operation(scf::r#yield(&[], loc));
        let ab_else = Region::new();
        let ab_else_blk = ab_else.append_block(Block::new(&[]));
        let _ = ab_else_blk.append_operation(scf::r#yield(&[], loc));
        let _ = end_blk.append_operation(scf::r#if(is_aborted, &[], ab_then, ab_else, loc));
    }
    for st in &stmt.at_end {
        lower_stmt(st, &end_blk, prog_ctx, state)?;
    }
    let _ = end_blk.append_operation(scf::r#yield(&[], loc));

    state.last_emitted_stmt_trace = None;
    let _ = block.append_operation(scf::r#if(is_record, &[], ok_reg, end_reg, loc));
    Ok(())
}

/// Serializes the `SD` sort/merge plan, calls `coblang_rt_sort_begin`, and initializes `SORT-RETURN`.
///
/// # Arguments
///
/// * `sd_fc` - `SD` file connector.
/// * `keys` - Multi-key specifications.
/// * `collating_alphabet` - Optional alphabet index.
/// * `flags` - `ABI_SORT_FLAG_*` bitmask.
/// * `sort_return_item` - Optional `SORT-RETURN` item ID.
/// * `span` - Statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
#[expect(
    clippy::too_many_arguments,
    reason = "Shared session initializer for both `SORT` and `MERGE`."
)]
fn emit_sort_or_merge_begin<'ctx, 'b, 'e: 'b>(
    sd_fc: &HirFileConnector,
    keys: &[HirSortKeyDesc],
    collating_alphabet: Option<usize>,
    flags: i32,
    sort_return_item: Option<DataItemId>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let collating_ranks = collating_alphabet
        .and_then(|idx| prog_ctx.prog.alphabets.get(idx))
        .map(|alpha| {
            let mut arr = [0_u8; 256];
            for (i, slot) in arr.iter_mut().enumerate() {
                *slot = alpha.ranks.get(i).copied().unwrap_or(0);
            }
            arr
        });
    let rt_keys: Vec<RuntimeTableSortKey> = keys
        .iter()
        .map(|k| RuntimeTableSortKey {
            direction: k.direction,
            rel_offset: k.offset,
            byte_len: k.length,
            spec: make_runtime_field_spec(k.ty.clone(), prog_ctx.prog.formatting),
        })
        .collect();
    let plan = DecodedTableSortPlan {
        stride: sd_fc.max_record_bytes.max(1),
        collating_ranks,
        keys: rt_keys,
    };
    let plan_bytes = encode_table_sort_plan(&plan);
    let (plan_ptr, plan_len) = emit_const_slice(&plan_bytes, block, prog_ctx, state, loc)?;
    let min_v = emit_i64(
        i64::from(sd_fc.min_record_bytes.max(1)),
        block,
        prog_ctx,
        state,
        loc,
    );
    let max_v = emit_i64(
        i64::from(sd_fc.max_record_bytes.max(sd_fc.min_record_bytes).max(1)),
        block,
        prog_ctx,
        state,
        loc,
    );
    let flags_v = emit_i32(flags, block, prog_ctx, state, loc);
    let init_rc = emit_rt_call(
        RtDispatchTarget::SortBegin,
        &[plan_ptr, plan_len, min_v, max_v, flags_v],
        block,
        prog_ctx,
        state,
        loc,
    )?;

    if let Some(sr_pl) = sort_return_item.and_then(|sr_id| simple_item_place(sr_id, prog_ctx, span))
    {
        let i64_ty = IntegerType::new(state.ctx.raw(), 64).into();
        let rc64 = append_val(
            block,
            arith::extsi(init_rc, i64_ty, loc),
            prog_ctx.fallback_val,
        );
        store_i64_to_place(rc64, &sr_pl, block, prog_ctx, state, loc)?;
    }
    Ok(())
}

/// Emits the per-record `CobolLoopOp(READ -> SortRelease)` fallback loop when bulk `USING` pumping is ineligible.
///
/// # Arguments
///
/// * `fc` - Input file connector.
/// * `tf` - `USING` transfer file + declaratives.
/// * `sort_return_item` - Optional `SORT-RETURN` item ID.
/// * `span` - Statement span.
/// * `pump_blk` - Block inside the `opened_ok` `scf.if` region.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
#[expect(
    clippy::too_many_arguments,
    reason = "Per-record USING loop emitter forwarding connector, declarative, and lowering contexts."
)]
fn emit_using_pump_record_loop<'ctx, 'b, 'e: 'b>(
    fc: &HirFileConnector,
    tf: &HirSortTransferFile,
    sort_return_item: Option<DataItemId>,
    span: SourceSpan,
    pump_blk: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let cond_region = build_using_cond_region(fc, tf, span, prog_ctx, state, loc)?;

    let body_region = Region::new();
    let body_blk = body_region.append_block(Block::new(&[]));
    let bh = emit_connector_handles(fc, span, &body_blk, prog_ctx, state, loc)?;
    let actual_len = emit_rt_call(
        RtDispatchTarget::FileLastRecLen,
        &[],
        &body_blk,
        prog_ctx,
        state,
        loc,
    )?;
    let sr = eval_sort_return_i64(sort_return_item, span, &body_blk, prog_ctx, state, loc)?;
    let rel_rc = emit_rt_call(
        RtDispatchTarget::SortRelease,
        &[bh.rec_ptr, actual_len, sr],
        &body_blk,
        prog_ctx,
        state,
        loc,
    )?;
    sync_sort_return_if_nonzero(
        rel_rc,
        sort_return_item,
        span,
        &body_blk,
        prog_ctx,
        state,
        loc,
    )?;
    let _ = body_blk.append_operation(CobolYieldOp { value: None }.build(state.ctx, loc)?);

    let step_region = Region::new();
    let step_blk = step_region.append_block(Block::new(&[]));
    let _ = step_blk.append_operation(CobolYieldOp { value: None }.build(state.ctx, loc)?);

    let loop_op = CobolLoopOp {
        loop_kind: "after_tier",
        test_pos: "before",
        cond_region,
        body_region,
        step_region,
    }
    .build(state.ctx, loc)?;
    let _ = pump_blk.append_operation(loop_op);
    Ok(())
}

/// Emits `OPEN INPUT -> CobolLoopOp(READ -> SortRelease) -> CLOSE` for one `USING` file.
///
/// # Arguments
///
/// * `tf` - `USING` transfer file + declaratives.
/// * `sort_return_item` - Optional `SORT-RETURN` item ID.
/// * `span` - Statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
fn emit_using_pump<'ctx, 'b, 'e: 'b>(
    tf: &HirSortTransferFile,
    sort_return_item: Option<DataItemId>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let open_rc = emit_single_file_open(
        tf.file,
        HirOpenMode::Input,
        HirOpenOption::SortUsing,
        &tf.decls,
        span,
        block,
        prog_ctx,
        state,
        loc,
    )?;
    let opened_ok = emit_eq_i32(open_rc, POST_IO_CONTINUE, block, prog_ctx, state, loc);

    let pump_then = Region::new();
    let pump_blk = pump_then.append_block(Block::new(&[]));
    if let Some(fc) = prog_ctx.prog.files.get(tf.file.as_u32() as usize) {
        let can_bulk_pump = !prog_has_runtime_location_tracking(prog_ctx.prog, state)
            && encode_decl_mask(&tf.decls) == 0
            && fc.depending_on_item.is_none()
            && fc.relative_key_item.is_none();
        if can_bulk_pump {
            let bh = emit_connector_handles(fc, span, &pump_blk, prog_ctx, state, loc)?;
            let sr = eval_sort_return_i64(sort_return_item, span, &pump_blk, prog_ctx, state, loc)?;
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
                &pump_blk,
                prog_ctx,
                state,
                loc,
            )?;
            emit_bulk_pump_or_drain_postcheck(
                pump_rc,
                bh.spec_ptr,
                bh.spec_len,
                sort_return_item,
                span,
                &pump_blk,
                prog_ctx,
                state,
                loc,
            )?;
        } else {
            emit_using_pump_record_loop(
                fc,
                tf,
                sort_return_item,
                span,
                &pump_blk,
                prog_ctx,
                state,
                loc,
            )?;
        }

        let _ = emit_single_file_close(
            tf.file,
            HirCloseDisposition::Standard,
            &tf.decls,
            span,
            &pump_blk,
            prog_ctx,
            state,
            loc,
        )?;
    }
    let _ = pump_blk.append_operation(scf::r#yield(&[], loc));

    let pump_else = Region::new();
    let pump_else_blk = pump_else.append_block(Block::new(&[]));
    let _ = pump_else_blk.append_operation(scf::r#yield(&[], loc));
    let _ = block.append_operation(scf::r#if(opened_ok, &[], pump_then, pump_else, loc));
    Ok(())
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
fn build_using_cond_region<'ctx>(
    fc: &HirFileConnector,
    tf: &HirSortTransferFile,
    span: SourceSpan,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, '_>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Region<'ctx>> {
    let cond_region = Region::new();
    let cond_blk = cond_region.append_block(Block::new(&[]));
    let h = emit_connector_handles(fc, span, &cond_blk, prog_ctx, state, loc)?;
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
    )?;
    sync_connector_registers(fc, 0x03, span, &cond_blk, prog_ctx, state, loc)?;
    emit_post_io_dispatch(
        read_rc,
        (h.spec_ptr, h.spec_len),
        (&[], &[], &[]),
        &tf.decls,
        &cond_blk,
        prog_ctx,
        state,
        loc,
    )?;
    let cont_v = emit_i32(POST_IO_CONTINUE, &cond_blk, prog_ctx, state, loc);
    let is_done = append_val(
        &cond_blk,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, read_rc, cont_v, loc),
        prog_ctx.fallback_val,
    );
    let _ = cond_blk.append_operation(
        CobolYieldOp {
            value: Some(is_done),
        }
        .build(state.ctx, loc)?,
    );
    Ok(cond_region)
}

/// Finalizes input (`coblang_rt_sort_finish_input`), runs `GIVING` or `OUTPUT PROCEDURE`, and ends the session.
///
/// # Arguments
///
/// * `sd_fc` - `SD` file connector.
/// * `output` - `GIVING` files or `OUTPUT PROCEDURE`.
/// * `sort_return_item` - Optional `SORT-RETURN` item ID.
/// * `out_dbg_mode` - NIST `DB` entry mode (`4` = `"SORT OUTPUT"`, `5` = `"MERGE OUTPUT"`).
/// * `span` - Statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
#[expect(
    clippy::too_many_arguments,
    reason = "Shared output + teardown phase for both `SORT` and `MERGE`."
)]
fn emit_finish_and_output_phase<'ctx, 'b, 'e: 'b>(
    sd_fc: &HirFileConnector,
    output: &HirSortOutput,
    sort_return_item: Option<DataItemId>,
    out_dbg_mode: i32,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let sr = eval_sort_return_i64(sort_return_item, span, block, prog_ctx, state, loc)?;
    let fin_rc = emit_rt_call(
        RtDispatchTarget::SortFinishInput,
        &[sr],
        block,
        prog_ctx,
        state,
        loc,
    )?;
    sync_sort_return_if_nonzero(fin_rc, sort_return_item, span, block, prog_ctx, state, loc)?;

    let fin_ok = emit_eq_i32(fin_rc, 0, block, prog_ctx, state, loc);
    let out_then = Region::new();
    let out_blk = out_then.append_block(Block::new(&[]));

    match output {
        HirSortOutput::Procedure { start, end } => {
            if state.m13_units.get(&prog_ctx.prog.id).is_some_and(|u| {
                u.debugging_mode == coblang_hir::HirDebugCompileMode::WithDebuggingMode
            }) {
                let mode_v = emit_i32(out_dbg_mode, &out_blk, prog_ctx, state, loc);
                let _ = emit_rt_call(
                    RtDispatchTarget::M13DebugSetSuppress,
                    &[mode_v],
                    &out_blk,
                    prog_ctx,
                    state,
                    loc,
                )?;
            }
            let op = CobolPerformRangeOp {
                start_proc: start.as_u32(),
                end_proc: end.as_u32(),
            }
            .build(state.ctx, loc)?;
            let _ = out_blk.append_operation(op);
        }
        HirSortOutput::Giving(files) => {
            emit_giving_fanout(
                sd_fc,
                files,
                sort_return_item,
                span,
                &out_blk,
                prog_ctx,
                state,
                loc,
            )?;
        }
    }
    let _ = out_blk.append_operation(scf::r#yield(&[], loc));

    let out_else = Region::new();
    let out_else_blk = out_else.append_block(Block::new(&[]));
    let _ = out_else_blk.append_operation(scf::r#yield(&[], loc));
    let _ = block.append_operation(scf::r#if(fin_ok, &[], out_then, out_else, loc));

    let end_rc = emit_rt_call(RtDispatchTarget::SortEnd, &[], block, prog_ctx, state, loc)?;
    sync_sort_return_if_nonzero(end_rc, sort_return_item, span, block, prog_ctx, state, loc)
}

/// Opens all `GIVING` files, fans out every sorted record from `coblang_rt_sort_return` to each file, and closes them.
///
/// # Arguments
///
/// * `sd_fc` - `SD` file connector.
/// * `giving_files` - Target `GIVING` files.
/// * `sort_return_item` - Optional `SORT-RETURN` item ID.
/// * `span` - Statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
#[expect(
    clippy::too_many_arguments,
    reason = "Multi-file GIVING fanout emitter."
)]
#[expect(
    clippy::too_many_lines,
    reason = "Complete multi-file SORT/MERGE GIVING fanout loop with NIST DB debug traces."
)]
fn emit_giving_fanout<'ctx, 'b, 'e: 'b>(
    sd_fc: &HirFileConnector,
    giving_files: &[HirSortTransferFile],
    sort_return_item: Option<DataItemId>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    for gf in giving_files {
        let _ = emit_single_file_open(
            gf.file,
            HirOpenMode::Output,
            HirOpenOption::Standard,
            &gf.decls,
            span,
            block,
            prog_ctx,
            state,
            loc,
        )?;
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
        let sd_h = emit_connector_handles(sd_fc, span, block, prog_ctx, state, loc)?;
        let gh = emit_connector_handles(out_fc, span, block, prog_ctx, state, loc)?;
        let sd_pad = emit_i32(i32::from(sd_fc.padding_byte), block, prog_ctx, state, loc);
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
        let sr = eval_sort_return_i64(sort_return_item, span, block, prog_ctx, state, loc)?;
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
        )?;
        emit_bulk_pump_or_drain_postcheck(
            drain_rc,
            gh.spec_ptr,
            gh.spec_len,
            sort_return_item,
            span,
            block,
            prog_ctx,
            state,
            loc,
        )?;
    } else {
        let i64_ty = IntegerType::new(state.ctx.raw(), 64).into();
        let cond_region = Region::new();
        let cond_blk = cond_region.append_block(Block::new(&[]));
        let sd_h = emit_connector_handles(sd_fc, span, &cond_blk, prog_ctx, state, loc)?;
        let pad_v = emit_i32(
            i32::from(sd_fc.padding_byte),
            &cond_blk,
            prog_ctx,
            state,
            loc,
        );
        let sr = eval_sort_return_i64(sort_return_item, span, &cond_blk, prog_ctx, state, loc)?;
        let ret_len = emit_rt_call(
            RtDispatchTarget::SortReturn,
            &[sd_h.rec_ptr, sd_h.rec_max_len, pad_v, sr],
            &cond_blk,
            prog_ctx,
            state,
            loc,
        )?;
        let scratch_ptr = emit_storage_ptr(
            &prog_ctx.idx_scratch_sym,
            0,
            8,
            &cond_blk,
            prog_ctx,
            state,
            loc,
        )?;
        let _ = cond_blk.append_operation(llvm::store(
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
        let _ = cond_blk.append_operation(
            CobolYieldOp {
                value: Some(is_done),
            }
            .build(state.ctx, loc)?,
        );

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
        )?;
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
        let body_sd_handles = emit_connector_handles(sd_fc, span, &body_blk, prog_ctx, state, loc)?;

        for gf in giving_files {
            let Some(out_fc) = prog_ctx.prog.files.get(gf.file.as_u32() as usize) else {
                continue;
            };
            emit_single_giving_write(
                out_fc,
                gf,
                body_sd_handles.rec_ptr,
                cur_len,
                span,
                &body_blk,
                prog_ctx,
                state,
                loc,
            )?;
        }
        let _ = body_blk.append_operation(CobolYieldOp { value: None }.build(state.ctx, loc)?);

        let step_region = Region::new();
        let step_blk = step_region.append_block(Block::new(&[]));
        let _ = step_blk.append_operation(CobolYieldOp { value: None }.build(state.ctx, loc)?);

        let loop_op = CobolLoopOp {
            loop_kind: "after_tier",
            test_pos: "before",
            cond_region,
            body_region,
            step_region,
        }
        .build(state.ctx, loc)?;
        let _ = block.append_operation(loop_op);
    }

    for gf in giving_files {
        let _ = emit_single_file_close(
            gf.file,
            HirCloseDisposition::Standard,
            &gf.decls,
            span,
            block,
            prog_ctx,
            state,
            loc,
        )?;
    }
    Ok(())
}

/// Copies a sorted record into `out_fc`'s record buffer and emits `FileWrite` for one `GIVING` target.
///
/// # Arguments
///
/// * `out_fc` - Output `GIVING` file connector.
/// * `gf` - Transfer file spec.
/// * `sd_rec_ptr` - `SD` record buffer pointer.
/// * `cur_len` - Actual returned record length SSA `i64`.
/// * `span` - Statement span.
/// * `body_blk` - Loop body block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
#[expect(
    clippy::too_many_arguments,
    reason = "Single GIVING file write emitter."
)]
#[expect(
    clippy::too_many_lines,
    reason = "Complete GIVING record copy, FileWrite, and NIST DB output trace."
)]
fn emit_single_giving_write<'ctx, 'b, 'e: 'b>(
    out_fc: &HirFileConnector,
    gf: &HirSortTransferFile,
    sd_rec_ptr: Value<'ctx, 'b>,
    cur_len: Value<'ctx, 'b>,
    span: SourceSpan,
    body_blk: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let gh = emit_connector_handles(out_fc, span, body_blk, prog_ctx, state, loc)?;
    let max_u32 = out_fc.max_record_bytes.max(1);
    let min_u32 = out_fc.min_record_bytes.max(1);
    let max_val = emit_i64(i64::from(max_u32), body_blk, prog_ctx, state, loc);
    let min_val = emit_i64(i64::from(min_u32), body_blk, prog_ctx, state, loc);

    let write_len = match out_fc.record_format {
        HirRecordFormat::Fixed => max_val,
        HirRecordFormat::Varying => {
            let lo = append_val(
                body_blk,
                arith::maxsi(cur_len, min_val, loc),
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
        .and_then(|dep_id| simple_item_place(dep_id, prog_ctx, span))
    {
        store_i64_to_place(write_len, &dep_pl, body_blk, prog_ctx, state, loc)?;
    }

    let copy_n = append_val(
        body_blk,
        arith::minsi(cur_len, max_val, loc),
        prog_ctx.fallback_val,
    );
    let _ = emit_rt_call(
        RtDispatchTarget::RawCopy,
        &[gh.rec_ptr, sd_rec_ptr, copy_n],
        body_blk,
        prog_ctx,
        state,
        loc,
    )?;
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
            gh.rec_ptr,
            &[copy_n],
            i8_ty,
            crate::ops::llvm_ptr_type(state.ctx),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let pad_bytes = vec![out_fc.padding_byte; max_u32 as usize];
    let (pad_ptr, _) = emit_const_slice(&pad_bytes, body_blk, prog_ctx, state, loc)?;
    let _ = emit_rt_call(
        RtDispatchTarget::RawCopy,
        &[tail_ptr, pad_ptr, tail_len],
        body_blk,
        prog_ctx,
        state,
        loc,
    )?;

    let rel_key_in = eval_rel_key_i64(out_fc, span, body_blk, prog_ctx, state, loc)?;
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
    )?;
    sync_connector_registers(out_fc, 0x06, span, body_blk, prog_ctx, state, loc)?;
    emit_post_io_dispatch(
        w_rc,
        (gh.spec_ptr, gh.spec_len),
        (&[], &[], &[]),
        &gf.decls,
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
fn eval_sort_return_i64<'ctx, 'b, 'e: 'b>(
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
        Ok(emit_i64(0, block, prog_ctx, state, loc))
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
fn sync_sort_return_if_nonzero<'ctx, 'b, 'e: 'b>(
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
    store_i64_to_place(c16, &sr_pl, &then_blk, prog_ctx, state, loc)?;
    let _ = then_blk.append_operation(scf::r#yield(&[], loc));
    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    let _ = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ = block.append_operation(scf::r#if(failed, &[], then_reg, else_reg, loc));
    Ok(())
}

/// Checks the `i32` return code from [`RtDispatchTarget::SortPumpUsingConnector`] or
/// [`RtDispatchTarget::SortDrainGivingConnector`], invoking [`RtDispatchTarget::FileFatalAbort`]
/// when `rc == -1` and synchronizing `SORT-RETURN` when `rc != 0`.
///
/// # Arguments
///
/// * `rc` - Returned `i32` status (`0` ok, `16` sort abort, `-1` fatal file error).
/// * `spec_ptr` - Connector `FileConnectorWireSpec` pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `sr_opt` - Optional `SORT-RETURN` `DataItemId`.
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
#[expect(
    clippy::too_many_arguments,
    reason = "Shared fatal-abort and SORT-RETURN postcheck for bulk USING/GIVING C-ABI calls."
)]
fn emit_bulk_pump_or_drain_postcheck<'ctx, 'b, 'e: 'b>(
    rc: Value<'ctx, 'b>,
    spec_ptr: Value<'ctx, 'b>,
    spec_len: Value<'ctx, 'b>,
    sr_opt: Option<DataItemId>,
    span: SourceSpan,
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
    let _ = emit_rt_call(
        RtDispatchTarget::FileFatalAbort,
        &[spec_ptr, spec_len],
        &fatal_blk,
        prog_ctx,
        state,
        loc,
    )?;
    let _ = fatal_blk.append_operation(scf::r#yield(&[], loc));

    let cont_reg = Region::new();
    let cont_blk = cont_reg.append_block(Block::new(&[]));
    sync_sort_return_if_nonzero(rc, sr_opt, span, &cont_blk, prog_ctx, state, loc)?;
    let _ = cont_blk.append_operation(scf::r#yield(&[], loc));

    let _ = block.append_operation(scf::r#if(is_fatal, &[], fatal_reg, cont_reg, loc));
    Ok(())
}

/// Unit tests for Milestone 16 `SORT` / `MERGE` MLIR lowering edge paths.
#[cfg(test)]
mod tests {
    use std::path::Path;

    use coblang_common::{Dialect, FileConnectorId, OptimizationLevel, SourceFormat};
    use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
    use coblang_hir::{HirSortInput, HirSortOutput, HirStmt};
    use coblang_pp::{
        DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
    };
    use coblang_sema::lower_compilation_group;
    use coblang_syntax::parse_preprocessed_unit;

    use crate::{
        CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_hir_to_cobol_mlir,
    };

    /// Asserts `cond` without introducing an untaken branch in `mod tests`.
    ///
    /// # Arguments
    ///
    /// * `cond` - Condition that must hold.
    fn must(cond: bool) {
        let _ = 1_usize / usize::from(cond);
    }

    /// Exercises `SORT-RETURN`, `USE FOR DEBUGGING ON` file hooks, and invalid `FileConnectorId` guards.
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "End-to-end SORT/MERGE lowering test covering debugging hooks, SORT-RETURN, and synthetic guards."
    )]
    fn m16_sort_return_debug_hooks_and_missing_fc_guards() {
        let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. M16T.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. X86 WITH DEBUGGING MODE.
SPECIAL-NAMES.
    ALPHABET REV-A IS "Z" THRU "A".
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-IN1 ASSIGN "in1.dat".
    SELECT F-IN2 ASSIGN "in2.dat".
    SELECT F-OUT ASSIGN "out.dat".
    SELECT S-WK ASSIGN "wk.tmp".
DATA DIVISION.
FILE SECTION.
FD F-IN1.
01 R-IN1 PIC X(8).
FD F-IN2.
01 R-IN2 PIC X(8).
FD F-OUT RECORD IS VARYING IN SIZE FROM 4 TO 8 DEPENDING ON WS-DEP.
01 R-OUT PIC X(8).
SD S-WK RECORD IS VARYING IN SIZE FROM 4 TO 8 DEPENDING ON WS-DEP.
01 R-WK PIC X(8).
WORKING-STORAGE SECTION.
01 WS-BUF PIC X(8).
01 WS-DEP PIC 9(4) COMP-5 VALUE 8.
PROCEDURE DIVISION.
DECLARATIVES.
DBG-S SECTION.
    USE FOR DEBUGGING ON F-IN1 F-OUT.
DBG-P.
    CONTINUE.
END DECLARATIVES.
MAIN-S SECTION.
    MOVE 0 TO SORT-RETURN
    SORT S-WK ON ASCENDING KEY R-WK WITH DUPLICATES IN ORDER COLLATING SEQUENCE IS REV-A
        USING F-IN1 GIVING F-OUT
    SORT S-WK ON DESCENDING KEY R-WK
        INPUT PROCEDURE S-IN-PROC
        OUTPUT PROCEDURE S-OUT-PROC
    MERGE S-WK ON ASCENDING KEY R-WK
        USING F-IN1 F-IN2 GIVING F-OUT
    MERGE S-WK ON ASCENDING KEY R-WK
        USING F-IN1 F-IN2 OUTPUT PROCEDURE S-OUT-PROC
    STOP RUN.
S-IN-PROC SECTION.
    RELEASE R-WK FROM WS-BUF.
S-OUT-PROC SECTION.
    RETURN S-WK INTO WS-BUF
        AT END CONTINUE
        NOT AT END CONTINUE
    END-RETURN.
END PROGRAM M16T.

IDENTIFICATION DIVISION.
PROGRAM-ID. M16NODBG.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-IN1 ASSIGN "in1.dat".
    SELECT F-IN2 ASSIGN "in2.dat".
    SELECT F-OUT ASSIGN "out.dat".
    SELECT F-DEC-IN ASSIGN "din.dat".
    SELECT F-DEC-OUT ASSIGN "dout.dat".
    SELECT F-VAR ASSIGN "var.dat".
    SELECT F-REL ASSIGN "rel.dat"
        ORGANIZATION IS RELATIVE
        ACCESS MODE IS SEQUENTIAL
        RELATIVE KEY IS WS-RKEY.
    SELECT S-WK ASSIGN "wk.tmp".
DATA DIVISION.
FILE SECTION.
FD F-IN1.
01 R-IN1 PIC X(8).
FD F-IN2.
01 R-IN2 PIC X(8).
FD F-OUT.
01 R-OUT PIC X(8).
FD F-DEC-IN.
01 R-DEC-IN PIC X(8).
FD F-DEC-OUT.
01 R-DEC-OUT PIC X(8).
FD F-VAR
    RECORD IS VARYING IN SIZE FROM 2 TO 8 CHARACTERS DEPENDING ON WS-VLEN.
01 R-VAR PIC X(8).
FD F-REL.
01 R-REL PIC X(8).
SD S-WK.
01 R-WK PIC X(8).
WORKING-STORAGE SECTION.
01 WS-BUF PIC X(8).
01 WS-VLEN PIC 99 VALUE 8.
01 WS-RKEY PIC 99 VALUE 1.
PROCEDURE DIVISION.
DECLARATIVES.
D-SEC SECTION.
    USE AFTER EXCEPTION PROCEDURE ON F-DEC-IN F-DEC-OUT.
D-PARA.
    CONTINUE.
END DECLARATIVES.
MAIN-SEC SECTION.
    SORT S-WK ON ASCENDING KEY R-WK USING F-IN1 GIVING F-OUT
    SORT S-WK ON ASCENDING KEY R-WK USING F-DEC-IN GIVING F-DEC-OUT
    SORT S-WK ON ASCENDING KEY R-WK USING F-VAR GIVING F-REL
    SORT S-WK ON ASCENDING KEY R-WK USING F-IN1 GIVING F-VAR
    SORT S-WK ON ASCENDING KEY R-WK INPUT PROCEDURE S-IN OUTPUT PROCEDURE S-OUT
    MERGE S-WK ON ASCENDING KEY R-WK USING F-IN1 F-IN2 GIVING F-OUT
    STOP RUN.
S-IN.
    RELEASE R-WK.
S-OUT.
    RETURN S-WK AT END CONTINUE END-RETURN.
END PROGRAM M16NODBG.
"#;
        let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        let resolver = InMemoryCopybookResolver::new();
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: &dcfg,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &resolver,
        };
        let mut sm = SourceMap::new();
        let mut interner = SymbolInterner::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
        let hir_opt = preprocess_source_file(
            "m16t.cob",
            Path::new("m16t.cob"),
            src,
            &pp_cfg,
            &mut sm,
            &mut sink,
        )
        .ok()
        .and_then(|pp| parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink).ok())
        .and_then(|grp| lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink).ok());
        must(hir_opt.is_some());
        let _ = hir_opt.map(|mut hir| {
            let ctx = CobolMlirContext::new();
            let cob_opt = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner).ok();
            must(cob_opt.is_some());
            let _ = cob_opt.map(|cob_mod| {
                must(
                    lower_cobol_to_llvm_mlir(
                        &ctx,
                        &cob_mod,
                        OptimizationLevel::O0,
                        MainEntryMode::EmitMain,
                    )
                    .is_ok(),
                );
            });

            let bad_fc = FileConnectorId::new(999);
            let mut hir_no_sr = hir.clone();
            hir_no_sr.0.programs.iter_mut().for_each(|p0| {
                p0.entry_statements
                    .iter_mut()
                    .chain(p0.procedures.iter_mut().flat_map(|pr| &mut pr.statements))
                    .for_each(|stmt| match stmt {
                        HirStmt::SortFile(s) => s.sort_return_item = None,
                        HirStmt::MergeFile(m) => m.sort_return_item = None,
                        HirStmt::ReleaseRecord(r) => r.sort_return_item = None,
                        HirStmt::ReturnRecord(rt) => rt.sort_return_item = None,
                        _ => {}
                    });
            });
            must(lower_hir_to_cobol_mlir(&ctx, &hir_no_sr, &sm, &interner).is_ok());

            let mut hir_bad_tf = hir.clone();
            hir_bad_tf.0.programs.iter_mut().for_each(|p0| {
                p0.entry_statements
                    .iter_mut()
                    .chain(p0.procedures.iter_mut().flat_map(|pr| &mut pr.statements))
                    .for_each(|stmt| {
                        if let HirStmt::SortFile(s) = stmt {
                            if let HirSortInput::Using(u) = &mut s.input {
                                for tf in u {
                                    tf.file = bad_fc;
                                }
                            }
                            if let HirSortOutput::Giving(g) = &mut s.output {
                                for gf in g {
                                    gf.file = bad_fc;
                                }
                            }
                        }
                    });
            });
            must(lower_hir_to_cobol_mlir(&ctx, &hir_bad_tf, &sm, &interner).is_ok());

            hir.0.programs.iter_mut().for_each(|p0| {
                p0.entry_statements
                    .iter_mut()
                    .chain(p0.procedures.iter_mut().flat_map(|pr| &mut pr.statements))
                    .for_each(|stmt| match stmt {
                        HirStmt::SortFile(s) => s.sd_file = bad_fc,
                        HirStmt::MergeFile(m) => m.sd_file = bad_fc,
                        HirStmt::ReleaseRecord(r) => r.sd_file = bad_fc,
                        HirStmt::ReturnRecord(rt) => rt.sd_file = bad_fc,
                        _ => {}
                    });
            });
            must(lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner).is_ok());
        });
    }
}
