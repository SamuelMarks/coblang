//! Cohesive `connector_handles` submodule for `lower_m14`.

use super::file_verbs::{emit_connector_handles_for_verb, eval_write_advancing};
use super::sort_merge_ops::{
    encode_close_disp, encode_inline_flags, encode_open_mode, encode_open_option, encode_read_lock,
    eval_linage_operands,
};
use super::{
    ConnectorSsaHandles, PostIoHandlers, ReadModeOperands, SYNC_LINAGE, SYNC_REC_LEN, SYNC_REL_KEY,
    SingleFileCloseReq, SingleFileOpenReq, emit_dynamic_assign_slice, emit_null_ptr,
    emit_post_io_dispatch, encode_decl_mask, eval_active_write_len, eval_rel_key_i64,
    sync_connector_registers,
};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_i32, emit_i64, emit_rt_call, finish_ok,
    keep_ok, keep_unit, lower_place_view_ok, lower_stmt_ok,
};
use crate::ops::RtDispatchTarget;
use coblang_common::{Result, SourceSpan};
use coblang_hir::{
    HirFileCloseStmt, HirFileConnector, HirFileDeclSet, HirFileDeletePhysicalStmt,
    HirFileDeleteStmt, HirFileOpenStmt, HirFileReadStmt, HirFileRewriteStmt, HirFileWriteStmt,
    HirInlineClausePresence, HirReadMode, HirRewriteLockPolicy, HirSeqReadDir, HirStmt,
    HirWriteHandlerKind,
};
use coblang_rt_core::fileio_wire::{POST_IO_CONTINUE, POST_IO_FIRE_INVALID_KEY};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, scf};
use melior::ir::block::BlockLike;
use melior::ir::{Block, Location, Region, RegionLike, Value};

impl<'a> PostIoHandlers<'a> {
    /// Builds a `PostIoHandlers` carrying only `decls` and empty inline handler slices.
    ///
    /// # Arguments
    ///
    /// * `decls` - Candidate 5-slot `HirFileDeclSet`.
    pub(crate) const fn decls_only(decls: &'a HirFileDeclSet) -> Self {
        Self {
            into_moves: &[],
            on_stmts: &[],
            not_on_stmts: &[],
            decls,
        }
    }

    /// Builds a `PostIoHandlers` with inline `ON` / `NOT ON` branches and `decls` (without `INTO` moves).
    ///
    /// # Arguments
    ///
    /// * `on_stmts` - Inline `ON` exception/event statements.
    /// * `not_on_stmts` - Inline `NOT ON` exception/event statements.
    /// * `decls` - Candidate 5-slot `HirFileDeclSet`.
    pub(crate) const fn on_and_decls(
        on_stmts: &'a [HirStmt],
        not_on_stmts: &'a [HirStmt],
        decls: &'a HirFileDeclSet,
    ) -> Self {
        Self {
            into_moves: &[],
            on_stmts,
            not_on_stmts,
            decls,
        }
    }
}

/// Lowers `HirStmt::FileOpen` (`OPEN {INPUT | OUTPUT | I-O | EXTEND} file ...`).
///
/// # Arguments
///
/// * `stmt` - Resolved [`HirFileOpenStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if place or declarative lowering fails.
pub(crate) fn lower_file_open<'ctx, 'b, 'e: 'b>(
    stmt: &HirFileOpenStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(stmt.span);
    for entry in &stmt.entries {
        let req = SingleFileOpenReq {
            fc_id: entry.file,
            mode: entry.mode,
            option: entry.option,
            retry: entry.retry,
            decls: &entry.decls,
            span: stmt.span,
        };
        let _ignored = keep_ok(
            emit_single_file_open(&req, block, prog_ctx, state, loc),
            prog_ctx.fallback_val,
            state,
        );
    }
    finish_ok((), state)
}

/// Emits one `OPEN` operation + `LINAGE-COUNTER` sync + post-I/O dispatch, returning the ABI `rc` (`i32`).
///
/// # Arguments
///
/// * `req` - Single-connector `OPEN` request descriptor.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on MLIR build failure.
pub(crate) fn emit_single_file_open<'ctx, 'b, 'e: 'b>(
    req: &SingleFileOpenReq<'_>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let Some(fc) = prog_ctx.prog.files.get(req.fc_id.as_u32() as usize) else {
        return Ok(emit_i32(POST_IO_CONTINUE, block, prog_ctx, state, loc));
    };
    let h = emit_connector_handles_for_verb("OPEN", fc, req.span, block, prog_ctx, state, loc);
    let (dyn_ptr, dyn_len) = keep_ok(
        emit_dynamic_assign_slice(fc, req.span, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let (lin_body, lin_foot, lin_top, lin_bot) = keep_ok(
        eval_linage_operands(fc, req.span, block, prog_ctx, state, loc),
        (
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
        ),
        state,
    );

    let mode_v = emit_i32(encode_open_mode(req.mode), block, prog_ctx, state, loc);
    let opt_v = emit_i32(
        encode_open_option(req.option) | req.retry.encode_abi_bits(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let dmask_v = emit_i32(encode_decl_mask(req.decls), block, prog_ctx, state, loc);

    let rc = emit_rt_call(
        RtDispatchTarget::FileOpen,
        &[
            h.spec_ptr,
            h.spec_len,
            dyn_ptr,
            dyn_len,
            mode_v,
            opt_v,
            lin_body,
            lin_foot,
            lin_top,
            lin_bot,
            h.status_ptr,
            dmask_v,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );

    keep_unit(
        sync_connector_registers(fc, SYNC_LINAGE, req.span, block, prog_ctx, state, loc),
        state,
    );
    keep_unit(
        emit_post_io_dispatch(
            rc,
            (h.spec_ptr, h.spec_len),
            &PostIoHandlers::decls_only(req.decls),
            block,
            prog_ctx,
            state,
            loc,
        ),
        state,
    );
    finish_ok(rc, state)
}

/// Lowers `HirStmt::FileClose` (`CLOSE file ...`).
///
/// # Arguments
///
/// * `stmt` - Resolved [`HirFileCloseStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if handle or declarative lowering fails.
pub(crate) fn lower_file_close<'ctx, 'b, 'e: 'b>(
    stmt: &HirFileCloseStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(stmt.span);
    for entry in &stmt.entries {
        let req = SingleFileCloseReq {
            fc_id: entry.file,
            disp: entry.disposition,
            decls: &entry.decls,
            span: stmt.span,
        };
        let _ignored = keep_ok(
            emit_single_file_close(&req, block, prog_ctx, state, loc),
            prog_ctx.fallback_val,
            state,
        );
    }
    finish_ok((), state)
}

/// Emits one `CLOSE` operation + post-I/O dispatch, returning the ABI `rc` (`i32`).
///
/// # Arguments
///
/// * `req` - Single-connector `CLOSE` request descriptor.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on MLIR build failure.
pub(crate) fn emit_single_file_close<'ctx, 'b, 'e: 'b>(
    req: &SingleFileCloseReq<'_>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let Some(fc) = prog_ctx.prog.files.get(req.fc_id.as_u32() as usize) else {
        return Ok(emit_i32(POST_IO_CONTINUE, block, prog_ctx, state, loc));
    };
    let h = emit_connector_handles_for_verb("CLOSE", fc, req.span, block, prog_ctx, state, loc);
    let disp_v = emit_i32(encode_close_disp(req.disp), block, prog_ctx, state, loc);
    let dmask_v = emit_i32(encode_decl_mask(req.decls), block, prog_ctx, state, loc);
    let rc = emit_rt_call(
        RtDispatchTarget::FileClose,
        &[h.spec_ptr, h.spec_len, disp_v, h.status_ptr, dmask_v],
        block,
        prog_ctx,
        state,
        loc,
    );
    keep_unit(
        emit_post_io_dispatch(
            rc,
            (h.spec_ptr, h.spec_len),
            &PostIoHandlers::decls_only(req.decls),
            block,
            prog_ctx,
            state,
            loc,
        ),
        state,
    );
    finish_ok(rc, state)
}

/// Resolves [`HirReadMode`] into ABI `(read_kind, key_idx, key_ptr, key_len)` operands.
///
/// # Arguments
///
/// * `mode` - HIR read access mode (`Sequential` or `Random`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
pub(super) fn eval_read_mode_operands<'ctx, 'b, 'e: 'b>(
    mode: &HirReadMode,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> ReadModeOperands<'ctx, 'b> {
    let null_ptr = emit_null_ptr(block, prog_ctx, state, loc);
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    match mode {
        HirReadMode::Sequential {
            direction: HirSeqReadDir::Next,
        } => ReadModeOperands {
            read_kind: 0_i32,
            key_idx: 0_i32,
            key_ptr: null_ptr,
            key_len: z64,
        },
        HirReadMode::Sequential {
            direction: HirSeqReadDir::Previous,
        } => ReadModeOperands {
            read_kind: 1_i32,
            key_idx: 0_i32,
            key_ptr: null_ptr,
            key_len: z64,
        },
        HirReadMode::Random {
            key_index,
            key_place,
        } => {
            let k_idx = i32::from(*key_index);
            let (key_ptr, key_len) = key_place.as_ref().map_or((null_ptr, z64), |kp| {
                let pv = lower_place_view_ok(kp, block, prog_ctx, state);
                (pv.ptr, pv.len_i64)
            });
            ReadModeOperands {
                read_kind: 2_i32,
                key_idx: k_idx,
                key_ptr,
                key_len,
            }
        }
    }
}

/// Lowers `HirStmt::FileRead` (`READ file [NEXT | PREVIOUS] [INTO dst] [KEY IS key] ...`).
///
/// # Arguments
///
/// * `stmt` - Resolved [`HirFileReadStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if place or handler lowering fails.
pub(crate) fn lower_file_read<'ctx, 'b, 'e: 'b>(
    stmt: &HirFileReadStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(stmt.span);
    let Some(fc) = prog_ctx.prog.files.get(stmt.file.as_u32() as usize) else {
        return finish_ok((), state);
    };
    let h = emit_connector_handles_for_verb("READ", fc, stmt.span, block, prog_ctx, state, loc);
    let rm = eval_read_mode_operands(&stmt.mode, block, prog_ctx, state, loc);

    let rel_key_in = keep_ok(
        eval_rel_key_i64(fc, stmt.span, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let rk_v = emit_i32(rm.read_kind, block, prog_ctx, state, loc);
    let ki_v = emit_i32(rm.key_idx, block, prog_ctx, state, loc);
    let lk_v = emit_i32(
        encode_read_lock(stmt.lock_policy) | stmt.retry.encode_abi_bits(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let inl_v = emit_i32(
        encode_inline_flags(stmt.inline_presence, !stmt.not_on_condition.is_empty()),
        block,
        prog_ctx,
        state,
        loc,
    );
    let dmask_v = emit_i32(encode_decl_mask(&stmt.decls), block, prog_ctx, state, loc);

    let rc = emit_rt_call(
        RtDispatchTarget::FileRead,
        &[
            h.spec_ptr,
            h.spec_len,
            h.rec_ptr,
            h.rec_max_len,
            rk_v,
            ki_v,
            rm.key_ptr,
            rm.key_len,
            rel_key_in,
            lk_v,
            inl_v,
            h.status_ptr,
            dmask_v,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );

    keep_unit(
        sync_connector_registers(
            fc,
            SYNC_REC_LEN | SYNC_REL_KEY,
            stmt.span,
            block,
            prog_ctx,
            state,
            loc,
        ),
        state,
    );
    let handlers = PostIoHandlers {
        into_moves: &stmt.into_moves,
        on_stmts: &stmt.on_condition,
        not_on_stmts: &stmt.not_on_condition,
        decls: &stmt.decls,
    };
    emit_post_io_dispatch(
        rc,
        (h.spec_ptr, h.spec_len),
        &handlers,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Lowers `HirStmt::FileWrite` (`WRITE record [FROM src] [ADVANCING ...] ...`).
///
/// # Arguments
///
/// * `stmt` - Resolved [`HirFileWriteStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if move, place, or handler lowering fails.
pub(crate) fn lower_file_write<'ctx, 'b, 'e: 'b>(
    stmt: &HirFileWriteStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    for mv in &stmt.pre_from_moves {
        lower_stmt_ok(mv, block, prog_ctx, state);
    }
    let loc = state.loc_or_unknown(stmt.span);
    let Some(fc) = prog_ctx.prog.files.get(stmt.file.as_u32() as usize) else {
        return finish_ok((), state);
    };
    let h = emit_connector_handles_for_verb("WRITE", fc, stmt.span, block, prog_ctx, state, loc);
    emit_optional_linage_setup(fc, &h, stmt.span, block, prog_ctx, state, loc);
    let rec_pv = lower_place_view_ok(&stmt.record_place, block, prog_ctx, state);
    let write_len = keep_ok(
        eval_active_write_len(fc, rec_pv.len_i64, stmt.span, block, prog_ctx, state),
        prog_ctx.fallback_val,
        state,
    );
    let (adv_kind, adv_cnt) = keep_ok(
        eval_write_advancing(&stmt.advancing, block, prog_ctx, state, loc),
        (0, prog_ctx.fallback_val),
        state,
    );

    let rel_key_in = keep_ok(
        eval_rel_key_i64(fc, stmt.span, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let ak_v = emit_i32(adv_kind, block, prog_ctx, state, loc);
    let hk_v = emit_i32(
        match stmt.handler_kind {
            HirWriteHandlerKind::None => 0,
            HirWriteHandlerKind::EndOfPage => 1,
            HirWriteHandlerKind::InvalidKey => 2,
        },
        block,
        prog_ctx,
        state,
        loc,
    );
    let has_on = if stmt.on_event.is_empty() {
        HirInlineClausePresence::Absent
    } else {
        HirInlineClausePresence::Present
    };
    let inl_v = emit_i32(
        encode_inline_flags(has_on, !stmt.not_on_event.is_empty()),
        block,
        prog_ctx,
        state,
        loc,
    );
    let dmask_v = emit_i32(encode_decl_mask(&stmt.decls), block, prog_ctx, state, loc);

    let rc = emit_rt_call(
        RtDispatchTarget::FileWrite,
        &[
            h.spec_ptr,
            h.spec_len,
            rec_pv.ptr,
            write_len,
            ak_v,
            adv_cnt,
            rel_key_in,
            hk_v,
            inl_v,
            h.status_ptr,
            dmask_v,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );

    keep_unit(
        sync_connector_registers(
            fc,
            SYNC_REL_KEY | SYNC_LINAGE,
            stmt.span,
            block,
            prog_ctx,
            state,
            loc,
        ),
        state,
    );
    emit_post_io_dispatch(
        rc,
        (h.spec_ptr, h.spec_len),
        &PostIoHandlers::on_and_decls(&stmt.on_event, &stmt.not_on_event, &stmt.decls),
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Configures `FileSetLinage` prior to `WRITE` when `fc` declares a `LINAGE` clause.
///
/// # Arguments
///
/// * `fc` - Resolved file connector.
/// * `h` - Connector SSA handles.
/// * `span` - Statement source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_optional_linage_setup<'ctx, 'b, 'e: 'b>(
    fc: &HirFileConnector,
    h: &ConnectorSsaHandles<'ctx, 'b>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    if fc.linage.is_some() {
        let fb = prog_ctx.fallback_val;
        let (lb, lf, lt, lbot) = keep_ok(
            eval_linage_operands(fc, span, block, prog_ctx, state, loc),
            (fb, fb, fb, fb),
            state,
        );
        let _ignored = emit_rt_call(
            RtDispatchTarget::FileSetLinage,
            &[h.spec_ptr, h.spec_len, lb, lf, lt, lbot],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
}

/// Lowers `HirStmt::FileRewrite` (`REWRITE record [FROM src] ...`).
///
/// # Arguments
///
/// * `stmt` - Resolved [`HirFileRewriteStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if move, place, or handler lowering fails.
pub(crate) fn lower_file_rewrite<'ctx, 'b, 'e: 'b>(
    stmt: &HirFileRewriteStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    for mv in &stmt.pre_from_moves {
        lower_stmt_ok(mv, block, prog_ctx, state);
    }
    let loc = state.loc_or_unknown(stmt.span);
    let Some(fc) = prog_ctx.prog.files.get(stmt.file.as_u32() as usize) else {
        return finish_ok((), state);
    };
    let h = emit_connector_handles_for_verb("REWRITE", fc, stmt.span, block, prog_ctx, state, loc);
    let rec_pv = lower_place_view_ok(&stmt.record_place, block, prog_ctx, state);
    let write_len = keep_ok(
        eval_active_write_len(fc, rec_pv.len_i64, stmt.span, block, prog_ctx, state),
        prog_ctx.fallback_val,
        state,
    );
    let rel_key_in = keep_ok(
        eval_rel_key_i64(fc, stmt.span, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let rw_lock_bits = match stmt.lock_policy {
        HirRewriteLockPolicy::Default => 0,
        HirRewriteLockPolicy::WithNoLock => 4,
        HirRewriteLockPolicy::WithKeptLock => 8,
    };
    let inl_v = emit_i32(
        encode_inline_flags(stmt.inline_presence, !stmt.not_on_invalid_key.is_empty())
            | rw_lock_bits
            | stmt.retry.encode_abi_bits(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let dmask_v = emit_i32(encode_decl_mask(&stmt.decls), block, prog_ctx, state, loc);

    let rc = emit_rt_call(
        RtDispatchTarget::FileRewrite,
        &[
            h.spec_ptr,
            h.spec_len,
            rec_pv.ptr,
            write_len,
            rel_key_in,
            inl_v,
            h.status_ptr,
            dmask_v,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );

    emit_post_io_dispatch(
        rc,
        (h.spec_ptr, h.spec_len),
        &PostIoHandlers::on_and_decls(&stmt.on_invalid_key, &stmt.not_on_invalid_key, &stmt.decls),
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Lowers `HirStmt::FileDelete` (`DELETE file [RECORD] ...`).
///
/// # Arguments
///
/// * `stmt` - Resolved [`HirFileDeleteStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if place or handler lowering fails.
pub(crate) fn lower_file_delete<'ctx, 'b, 'e: 'b>(
    stmt: &HirFileDeleteStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(stmt.span);
    let Some(fc) = prog_ctx.prog.files.get(stmt.file.as_u32() as usize) else {
        return finish_ok((), state);
    };
    let h = emit_connector_handles_for_verb("DELETE", fc, stmt.span, block, prog_ctx, state, loc);
    let rel_key_in = keep_ok(
        eval_rel_key_i64(fc, stmt.span, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let inl_v = emit_i32(
        encode_inline_flags(stmt.inline_presence, !stmt.not_on_invalid_key.is_empty()),
        block,
        prog_ctx,
        state,
        loc,
    );
    let dmask_v = emit_i32(encode_decl_mask(&stmt.decls), block, prog_ctx, state, loc);

    let rc = emit_rt_call(
        RtDispatchTarget::FileDelete,
        &[
            h.spec_ptr,
            h.spec_len,
            h.rec_ptr,
            h.rec_max_len,
            rel_key_in,
            inl_v,
            h.status_ptr,
            dmask_v,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );

    emit_post_io_dispatch(
        rc,
        (h.spec_ptr, h.spec_len),
        &PostIoHandlers::on_and_decls(&stmt.on_invalid_key, &stmt.not_on_invalid_key, &stmt.decls),
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Lowers `HirStmt::FileDeletePhysical` (`DELETE FILE f1 f2 ...`).
///
/// # Arguments
///
/// * `stmt` - Resolved [`HirFileDeletePhysicalStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if place or handler lowering fails.
pub(crate) fn lower_file_delete_physical<'ctx, 'b, 'e: 'b>(
    stmt: &HirFileDeletePhysicalStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(stmt.span);
    let inl_flags = encode_inline_flags(stmt.inline_presence, !stmt.not_on_exception.is_empty());
    let inl_v = emit_i32(inl_flags, block, prog_ctx, state, loc);

    let mut any_failed = emit_i32(0, block, prog_ctx, state, loc);
    let one_i32 = emit_i32(1, block, prog_ctx, state, loc);
    let fk_code = emit_i32(POST_IO_FIRE_INVALID_KEY, block, prog_ctx, state, loc);

    for entry in &stmt.entries {
        let Some(fc) = prog_ctx.prog.files.get(entry.file.as_u32() as usize) else {
            continue;
        };
        let h = emit_connector_handles_for_verb(
            "DELETE FILE",
            fc,
            stmt.span,
            block,
            prog_ctx,
            state,
            loc,
        );
        let (dyn_ptr, dyn_len) = keep_ok(
            emit_dynamic_assign_slice(fc, stmt.span, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        );
        let dmask_v = emit_i32(encode_decl_mask(&entry.decls), block, prog_ctx, state, loc);

        let rc = emit_rt_call(
            RtDispatchTarget::FileDeletePhysical,
            &[
                h.spec_ptr,
                h.spec_len,
                dyn_ptr,
                dyn_len,
                inl_v,
                h.status_ptr,
                dmask_v,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
        let is_exc = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, rc, fk_code, loc),
            prog_ctx.fallback_val,
        );
        any_failed = append_val(
            block,
            arith::select(is_exc, one_i32, any_failed, loc),
            prog_ctx.fallback_val,
        );
        keep_unit(
            emit_post_io_dispatch(
                rc,
                (h.spec_ptr, h.spec_len),
                &PostIoHandlers::decls_only(&entry.decls),
                block,
                prog_ctx,
                state,
                loc,
            ),
            state,
        );
    }

    if !stmt.on_exception.is_empty() || !stmt.not_on_exception.is_empty() {
        let z0 = emit_i32(0, block, prog_ctx, state, loc);
        let cond = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, any_failed, z0, loc),
            prog_ctx.fallback_val,
        );
        let then_reg = Region::new();
        let then_blk = then_reg.append_block(Block::new(&[]));
        state.last_emitted_stmt_trace = None;
        for st in &stmt.on_exception {
            lower_stmt_ok(st, &then_blk, prog_ctx, state);
        }
        let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

        let else_reg = Region::new();
        let else_blk = else_reg.append_block(Block::new(&[]));
        state.last_emitted_stmt_trace = None;
        for st in &stmt.not_on_exception {
            lower_stmt_ok(st, &else_blk, prog_ctx, state);
        }
        let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));

        state.last_emitted_stmt_trace = None;
        let _ignored = block.append_operation(scf::r#if(cond, &[], then_reg, else_reg, loc));
    }
    finish_ok((), state)
}
