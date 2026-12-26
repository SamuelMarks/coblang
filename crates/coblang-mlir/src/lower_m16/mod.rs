//! Milestone M16 (`SORT`, `MERGE`, `RELEASE`, `RETURN`, and `SORT-RETURN`) HIR-to-`cobol` MLIR lowering.

#![forbid(unsafe_code)]

/// Submodule `merge_and_io_lowering` of `lower_m16`.
mod merge_and_io_lowering;
/// Submodule `sort_session_lowering` of `lower_m16`.
mod sort_session_lowering;

use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_i32, emit_i64, emit_rt_call, finish_ok,
    keep_ok, keep_unit, lower_place_view_ok, lower_stmt_ok,
};
use crate::lower_m10::store_i64_to_place;
use crate::lower_m14::{emit_connector_handles, eval_active_write_len, simple_item_place};
use crate::ops::{CobolPerformRangeOp, RtDispatchTarget};
use coblang_common::{DataItemId, Result, SourceSpan};
use coblang_hir::{
    HirFileConnector, HirMergeFileStmt, HirReleaseStmt, HirReturnStmt, HirSortDuplicates,
    HirSortFileStmt, HirSortInput, HirSortKeyDesc,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, scf};
use melior::ir::block::BlockLike;
use melior::ir::{Block, Region, RegionLike, Value};

use self::merge_and_io_lowering::{eval_sort_return_i64, sync_sort_return_if_nonzero};
use self::sort_session_lowering::{
    emit_finish_and_output_phase, emit_sort_debug_suppress_if_active, emit_sort_or_merge_begin,
    emit_using_pump,
};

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

/// Unit tests for `lower_m16`.
#[cfg(test)]
mod tests;
