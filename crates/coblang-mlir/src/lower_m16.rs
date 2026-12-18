//! Milestone M16 (`SORT`, `MERGE`, `RELEASE`, `RETURN`, and `SORT-RETURN`) HIR-to-`cobol` MLIR lowering.

#![forbid(unsafe_code)]

use coblang_common::{DataItemId, Result, SourceSpan};
use coblang_hir::{
    HirCloseDisposition, HirExpr, HirFileConnector, HirFileRetrySpec, HirMergeFileStmt,
    HirOpenMode, HirOpenOption, HirRecordFormat, HirReleaseStmt, HirReturnStmt, HirSortDuplicates,
    HirSortFileStmt, HirSortInput, HirSortKeyDesc, HirSortOutput, HirSortTransferFile,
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
    emit_rt_call, emit_storage_ptr, eval_expr_as_i64, finish_ok, keep_ok, keep_unit,
    lower_place_view_ok, lower_stmt_ok,
};
use crate::lower_m10::store_i64_to_place;
use crate::lower_m14::{
    ABI_INLINE_HAS_ON, ConnectorSsaHandles, PostIoHandlers, SingleFileCloseReq, SingleFileOpenReq,
    emit_connector_handles, emit_eq_i32, emit_null_ptr, emit_post_io_dispatch,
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

/// Shared `SD` connector, `SORT-RETURN` register, and statement span for a `SORT` or `MERGE` verb.
struct SortSessionCtx<'a> {
    /// Resolved `SD` sort-merge file connector.
    sd_fc: &'a HirFileConnector,
    /// Optional `SORT-RETURN` special register `DataItemId`.
    sort_return_item: Option<DataItemId>,
    /// Enclosing `SORT` or `MERGE` statement `SourceSpan`.
    span: SourceSpan,
}

/// Multi-key, collation, and mode-flag configuration for `coblang_rt_sort_begin`.
struct SortBeginPlanSpec<'a> {
    /// Multi-key sort/merge specifications.
    keys: &'a [HirSortKeyDesc],
    /// Optional collating sequence alphabet index.
    collating_alphabet: Option<usize>,
    /// `ABI_SORT_FLAG_*` bitmask (`MERGE` and/or `DUPLICATES`).
    flags: i32,
}

/// Source `SD` record buffer pointer, returned byte length, and statement span for `GIVING` writes.
struct GivingRecordSlice<'ctx, 'b> {
    /// `SD` record area base pointer.
    sd_rec_ptr: Value<'ctx, 'b>,
    /// Returned `SD` record byte length (`i64`).
    cur_len: Value<'ctx, 'b>,
    /// Enclosing `SORT` or `MERGE` statement `SourceSpan`.
    span: SourceSpan,
}

/// Lowers `HirStmt::SortFile` (`SORT sd ON ... {USING | INPUT PROCEDURE} {GIVING | OUTPUT PROCEDURE}`).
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
    let loc = state.loc_or_unknown(stmt.span);
    let Some(sd_fc) = prog_ctx.prog.files.get(stmt.sd_file.as_u32() as usize) else {
        return finish_ok((), state);
    };
    let flags = match stmt.duplicates {
        HirSortDuplicates::Arbitrary => 0,
        HirSortDuplicates::InOrder => ABI_SORT_FLAG_DUPLICATES,
    };
    let session = SortSessionCtx {
        sd_fc,
        sort_return_item: stmt.sort_return_item,
        span: stmt.span,
    };
    let plan_spec = SortBeginPlanSpec {
        keys: &stmt.keys,
        collating_alphabet: stmt.collating_alphabet,
        flags,
    };
    keep_unit(
        emit_sort_or_merge_begin(&session, &plan_spec, block, prog_ctx, state, loc),
        state,
    );

    match &stmt.input {
        HirSortInput::Procedure { start, end } => {
            emit_sort_debug_suppress_if_active(3, block, prog_ctx, state, loc);
            let op = crate::ops::unwrap_built_op(
                CobolPerformRangeOp {
                    start_proc: start.as_u32(),
                    end_proc: end.as_u32(),
                }
                .build(state.ctx, loc),
                loc,
            );
            let _ignored = block.append_operation(op);
        }
        HirSortInput::Using(files) => {
            for tf in files {
                keep_unit(
                    emit_using_pump(tf, &session, block, prog_ctx, state, loc),
                    state,
                );
            }
        }
    }

    emit_finish_and_output_phase(&session, &stmt.output, 4, block, prog_ctx, state, loc)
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
    let loc = state.loc_or_unknown(stmt.span);
    let Some(sd_fc) = prog_ctx.prog.files.get(stmt.sd_file.as_u32() as usize) else {
        return finish_ok((), state);
    };
    let session = SortSessionCtx {
        sd_fc,
        sort_return_item: stmt.sort_return_item,
        span: stmt.span,
    };
    let plan_spec = SortBeginPlanSpec {
        keys: &stmt.keys,
        collating_alphabet: stmt.collating_alphabet,
        flags: ABI_SORT_FLAG_MERGE | ABI_SORT_FLAG_DUPLICATES,
    };
    keep_unit(
        emit_sort_or_merge_begin(&session, &plan_spec, block, prog_ctx, state, loc),
        state,
    );

    for tf in &stmt.using_files {
        let _ignored = emit_rt_call(
            RtDispatchTarget::SortBeginMergeStream,
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
        keep_unit(
            emit_using_pump(tf, &session, block, prog_ctx, state, loc),
            state,
        );
    }

    emit_finish_and_output_phase(&session, &stmt.output, 5, block, prog_ctx, state, loc)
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
        lower_stmt_ok(mv, block, prog_ctx, state);
    }
    let loc = state.loc_or_unknown(stmt.span);
    let Some(sd_fc) = prog_ctx.prog.files.get(stmt.sd_file.as_u32() as usize) else {
        return finish_ok((), state);
    };
    let rec_pv = lower_place_view_ok(&stmt.record_place, block, prog_ctx, state);
    let rec_len = keep_ok(
        eval_active_write_len(sd_fc, rec_pv.len_i64, stmt.span, block, prog_ctx, state),
        prog_ctx.fallback_val,
        state,
    );
    let sr_val = keep_ok(
        eval_sort_return_i64(
            stmt.sort_return_item,
            stmt.span,
            block,
            prog_ctx,
            state,
            loc,
        ),
        prog_ctx.fallback_val,
        state,
    );
    let rc = emit_rt_call(
        RtDispatchTarget::SortRelease,
        &[rec_pv.ptr, rec_len, sr_val],
        block,
        prog_ctx,
        state,
        loc,
    );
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
    let loc = state.loc_or_unknown(stmt.span);
    let Some(sd_fc) = prog_ctx.prog.files.get(stmt.sd_file.as_u32() as usize) else {
        return Ok(());
    };
    let sd_h = emit_connector_handles(sd_fc, stmt.span, block, prog_ctx, state, loc);
    let pad_v = emit_i32(i32::from(sd_fc.padding_byte), block, prog_ctx, state, loc);
    let sr_val = keep_ok(
        eval_sort_return_i64(
            stmt.sort_return_item,
            stmt.span,
            block,
            prog_ctx,
            state,
            loc,
        ),
        prog_ctx.fallback_val,
        state,
    );

    let ret_len = emit_rt_call(
        RtDispatchTarget::SortReturn,
        &[sd_h.rec_ptr, sd_h.rec_max_len, pad_v, sr_val],
        block,
        prog_ctx,
        state,
        loc,
    );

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
        keep_unit(
            store_i64_to_place(ret_len, &dep_pl, &ok_blk, prog_ctx, state, loc),
            state,
        );
    }
    for mv in &stmt.into_moves {
        lower_stmt_ok(mv, &ok_blk, prog_ctx, state);
    }
    for st in &stmt.not_at_end {
        lower_stmt_ok(st, &ok_blk, prog_ctx, state);
    }
    let _ignored = ok_blk.append_operation(scf::r#yield(&[], loc));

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
        keep_unit(
            store_i64_to_place(c16, &sr_pl, &ab_blk, prog_ctx, state, loc),
            state,
        );
        let _ignored = ab_blk.append_operation(scf::r#yield(&[], loc));
        let ab_else = Region::new();
        let ab_else_blk = ab_else.append_block(Block::new(&[]));
        let _ignored = ab_else_blk.append_operation(scf::r#yield(&[], loc));
        let _ignored = end_blk.append_operation(scf::r#if(is_aborted, &[], ab_then, ab_else, loc));
    }
    for st in &stmt.at_end {
        lower_stmt_ok(st, &end_blk, prog_ctx, state);
    }
    let _ignored = end_blk.append_operation(scf::r#yield(&[], loc));

    state.last_emitted_stmt_trace = None;
    let _ignored = block.append_operation(scf::r#if(is_record, &[], ok_reg, end_reg, loc));
    finish_ok((), state)
}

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
fn emit_sort_or_merge_begin<'ctx, 'b, 'e: 'b>(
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
fn emit_using_pump_record_loop<'ctx, 'b, 'e: 'b>(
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
fn emit_sort_debug_suppress_if_active<'ctx, 'b, 'e: 'b>(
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
fn emit_bulk_using_pump<'ctx, 'b, 'e: 'b>(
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
fn emit_using_pump<'ctx, 'b, 'e: 'b>(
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
fn emit_finish_and_output_phase<'ctx, 'b, 'e: 'b>(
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
fn emit_giving_fanout<'ctx, 'b, 'e: 'b>(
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
fn emit_bulk_giving_drain<'ctx, 'b, 'e: 'b>(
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
fn build_giving_cond_region<'ctx>(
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
fn emit_giving_fanout_record_loop<'ctx, 'b, 'e: 'b>(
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
fn copy_and_pad_giving_record<'ctx, 'b, 'e: 'b>(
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
fn emit_single_giving_write<'ctx, 'b, 'e: 'b>(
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
fn emit_bulk_pump_or_drain_postcheck<'ctx, 'b, 'e: 'b>(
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

/// Unit tests for Milestone 16 `SORT` / `MERGE` MLIR lowering edge paths.
#[cfg(test)]
mod tests {
    use std::path::Path;

    use coblang_common::{Dialect, FileConnectorId, OptimizationLevel, SourceFormat};
    use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
    use coblang_hir::{HirSortInput, HirSortOutput, HirStmt, ResolvedHirModule};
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
        let _ignored = 1_usize / usize::from(cond);
    }

    /// Multi-program COBOL fixture covering `SORT`, `MERGE`, `SORT-RETURN`, and `USE FOR DEBUGGING ON`.
    const M16_TEST_SRC: &str = r#"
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

    /// Preprocesses, parses, and lowers `M16_TEST_SRC` to HIR under the GNU dialect.
    fn compile_m16_fixture() -> Option<(ResolvedHirModule, SourceMap, SymbolInterner)> {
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
        preprocess_source_file(
            "m16t.cob",
            Path::new("m16t.cob"),
            M16_TEST_SRC,
            &pp_cfg,
            &mut sm,
            &mut sink,
        )
        .ok()
        .and_then(|pp| parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink).ok())
        .and_then(|grp| lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink).ok())
        .map(|hir| (hir, sm, interner))
    }

    /// Exercises `SORT-RETURN` presence/absence, `USE FOR DEBUGGING ON` file hooks, and LLVM MLIR lowering.
    #[test]
    fn m16_sort_return_and_debug_hooks_lowering() {
        let compiled = compile_m16_fixture();
        must(compiled.is_some());
        let _ignored = compiled.map(|(mut hir, sm, interner)| {
            let ctx = CobolMlirContext::new();
            let cob_opt = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner).ok();
            must(cob_opt.is_some());
            let _ignored = cob_opt.map(|cob_mod| {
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

            hir.0.programs.iter_mut().for_each(|p0| {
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
            must(lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner).is_ok());
        });
    }

    /// Exercises missing `FileConnectorId` defensive guards across `SORT`, `MERGE`, `RELEASE`, and `RETURN`.
    #[test]
    fn m16_missing_file_connector_guards() {
        let compiled = compile_m16_fixture();
        must(compiled.is_some());
        let _ignored = compiled.map(|(mut hir, sm, interner)| {
            let ctx = CobolMlirContext::new();
            let bad_fc = FileConnectorId::new(999);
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
