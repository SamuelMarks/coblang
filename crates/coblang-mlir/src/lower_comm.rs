//! HIR-to-`cobol` MLIR lowering for the ANSI Communications Module.

#![forbid(unsafe_code)]

use coblang_common::Result;
use coblang_hir::{
    HirCommCd, HirCommDirection, HirCommEndpointMode, HirCommInitialMode, HirCommReceiveUnit,
    HirCommSendIndicator, HirCommStmt, HirCommToggleAction,
};
use coblang_rt_core::comm::{
    CommCdDirKind, CommEndpointKind, CommReceiveUnitKind, CommReceiveWireMeta, CommSendIndWireMode,
    CommSendPayloadPresence, CommSendWireMeta, CommToggleKind, CommToggleWireMeta,
};
use melior::dialect::arith;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location};

use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_i32, emit_i64, emit_rt_call,
    emit_size_error_branch, eval_expr_as_i64_ok, finish_ok, keep_ok, keep_unit,
    lower_place_view_ok,
};
use crate::lower_m10::lower_char_operand_slices;
use crate::lower_m14::{emit_eq_i32, emit_null_ptr};
use crate::ops::RtDispatchTarget;

/// Maps [`HirCommDirection`] to runtime [`CommCdDirKind`].
///
/// # Arguments
///
/// * `dir` - HIR `CD` direction.
#[must_use]
const fn map_rt_cd_dir(dir: HirCommDirection) -> CommCdDirKind {
    match dir {
        HirCommDirection::Input => CommCdDirKind::Input,
        HirCommDirection::Output => CommCdDirKind::Output,
        HirCommDirection::Io => CommCdDirKind::Io,
    }
}

/// Lowers a [`HirCommStmt`] into `cobol.rt_dispatch` runtime calls and `RECEIVE` branches.
///
/// # Arguments
///
/// * `stmt` - Resolved Communications Module HIR statement.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if place or expression lowering fails.
pub(crate) fn lower_comm_stmt<'ctx, 'b, 'e: 'b>(
    stmt: &HirCommStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    match stmt {
        HirCommStmt::EnableDisable {
            action,
            mode,
            cd,
            cd_place,
            key,
            span,
        } => {
            let loc = state.loc_or_unknown(*span);
            lower_comm_toggle(
                (*action, *mode),
                (*cd, cd_place),
                key.as_ref(),
                block,
                prog_ctx,
                state,
                loc,
            )
        }
        HirCommStmt::Send {
            cd,
            cd_place,
            from,
            indicator,
            advancing_lines,
            span,
        } => {
            let loc = state.loc_or_unknown(*span);
            if let Some(adv_e) = advancing_lines {
                let _ignored = eval_expr_as_i64_ok(adv_e, block, prog_ctx, state);
            }
            lower_comm_send(
                (*cd, cd_place),
                (from.as_ref(), indicator),
                block,
                prog_ctx,
                state,
                loc,
            )
        }
        HirCommStmt::Receive {
            cd,
            cd_place,
            unit,
            into,
            no_data,
            with_data,
            span,
        } => {
            let loc = state.loc_or_unknown(*span);
            lower_comm_receive(
                (*cd, cd_place, *unit),
                into,
                (no_data, with_data),
                block,
                prog_ctx,
                state,
                loc,
            )
        }
        HirCommStmt::Purge { cd, cd_place, span } => {
            let loc = state.loc_or_unknown(*span);
            let cd_pv = lower_place_view_ok(cd_place, block, prog_ctx, state);
            let packed = i64::from(cd.direction.to_abi_code() & 0xF)
                | (i64::from(cd.dest_occurs.max(1)) << 32);
            let meta_v = emit_i64(packed, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::CommPurge,
                &[meta_v, cd_pv.ptr, cd_pv.len_i64],
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok(())
        }
        HirCommStmt::AcceptCount { cd, cd_place, span } => {
            let loc = state.loc_or_unknown(*span);
            let cd_pv = lower_place_view_ok(cd_place, block, prog_ctx, state);
            let init_v = emit_i32(cd.initial.to_abi_code(), block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::CommCount,
                &[init_v, cd_pv.ptr, cd_pv.len_i64],
                block,
                prog_ctx,
                state,
                loc,
            );
            finish_ok((), state)
        }
    }
}

/// Lowers `HirCommStmt::EnableDisable` to `@coblang_rt_comm_toggle`.
///
/// # Arguments
///
/// * `toggle` - `(action, mode)` pair.
/// * `cd_spec` - `(cd, cd_place)` descriptor and buffer place.
/// * `key` - Optional `[WITH] KEY` expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if place or key operand lowering fails.
fn lower_comm_toggle<'ctx, 'b, 'e: 'b>(
    toggle: (HirCommToggleAction, HirCommEndpointMode),
    cd_spec: (HirCommCd, &coblang_hir::HirPlace),
    key: Option<&coblang_hir::HirExpr>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (action, mode) = toggle;
    let (cd, cd_place) = cd_spec;
    let cd_pv = lower_place_view_ok(cd_place, block, prog_ctx, state);
    let (key_ptr, key_len) = if let Some(ke) = key {
        let (kp, kl, _, _) = keep_ok(
            lower_char_operand_slices(ke, block, prog_ctx, state, loc),
            (
                prog_ctx.fallback_val,
                prog_ctx.fallback_val,
                prog_ctx.fallback_val,
                prog_ctx.fallback_val,
            ),
            state,
        );
        (kp, kl)
    } else {
        (
            emit_null_ptr(block, prog_ctx, state, loc),
            emit_i64(0, block, prog_ctx, state, loc),
        )
    };
    let wire = CommToggleWireMeta {
        action: match action {
            HirCommToggleAction::Enable => CommToggleKind::Enable,
            HirCommToggleAction::Disable => CommToggleKind::Disable,
        },
        endpoint: match mode {
            HirCommEndpointMode::InputQueue => CommEndpointKind::InputQueue,
            HirCommEndpointMode::InputTerminal => CommEndpointKind::InputTerminal,
            HirCommEndpointMode::IoTerminal => CommEndpointKind::IoTerminal,
            HirCommEndpointMode::OutputDestination => CommEndpointKind::OutputDestination,
        },
        cd_dir: map_rt_cd_dir(cd.direction),
        dest_occurs: cd.dest_occurs.max(1),
    };
    let meta_v = emit_i64(wire.encode(), block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::CommToggle,
        &[meta_v, cd_pv.ptr, cd_pv.len_i64, key_ptr, key_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Lowers `HirCommStmt::Send` to `@coblang_rt_comm_send`.
///
/// # Arguments
///
/// * `cd_spec` - `(cd, cd_place)` descriptor and buffer place.
/// * `payload_spec` - `(from, indicator)` pair.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if place or payload lowering fails.
fn lower_comm_send<'ctx, 'b, 'e: 'b>(
    cd_spec: (HirCommCd, &coblang_hir::HirPlace),
    payload_spec: (Option<&coblang_hir::HirExpr>, &HirCommSendIndicator),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (cd, cd_place) = cd_spec;
    let (from, indicator) = payload_spec;
    let cd_pv = lower_place_view_ok(cd_place, block, prog_ctx, state);
    let (payload, from_ptr, from_len) = if let Some(fe) = from {
        let (fp, fl, _, _) = keep_ok(
            lower_char_operand_slices(fe, block, prog_ctx, state, loc),
            (
                prog_ctx.fallback_val,
                prog_ctx.fallback_val,
                prog_ctx.fallback_val,
                prog_ctx.fallback_val,
            ),
            state,
        );
        (CommSendPayloadPresence::Present, fp, fl)
    } else {
        (
            CommSendPayloadPresence::Omitted,
            emit_null_ptr(block, prog_ctx, state, loc),
            emit_i64(0, block, prog_ctx, state, loc),
        )
    };
    let (ind_mode, ind_val) = match indicator {
        HirCommSendIndicator::None => (
            CommSendIndWireMode::StaticCode,
            emit_i32(0, block, prog_ctx, state, loc),
        ),
        HirCommSendIndicator::Esi => (
            CommSendIndWireMode::StaticCode,
            emit_i32(1, block, prog_ctx, state, loc),
        ),
        HirCommSendIndicator::Emi => (
            CommSendIndWireMode::StaticCode,
            emit_i32(2, block, prog_ctx, state, loc),
        ),
        HirCommSendIndicator::Egi => (
            CommSendIndWireMode::StaticCode,
            emit_i32(3, block, prog_ctx, state, loc),
        ),
        HirCommSendIndicator::Dynamic(de) => {
            let v64 = eval_expr_as_i64_ok(de, block, prog_ctx, state);
            let i32_ty = IntegerType::new(state.ctx.raw(), 32).into();
            let v32 = append_val(
                block,
                arith::trunci(v64, i32_ty, loc),
                prog_ctx.fallback_val,
            );
            (CommSendIndWireMode::DynamicVal, v32)
        }
    };
    let wire = CommSendWireMeta {
        cd_dir: map_rt_cd_dir(cd.direction),
        payload,
        ind_mode,
        dest_occurs: cd.dest_occurs.max(1),
    };
    let meta_v = emit_i64(wire.encode(), block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::CommSend,
        &[
            meta_v,
            cd_pv.ptr,
            cd_pv.len_i64,
            from_ptr,
            from_len,
            ind_val,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Lowers `HirCommStmt::Receive` to `@coblang_rt_comm_receive` + `WITH DATA` / `NO DATA` branches.
///
/// # Arguments
///
/// * `recv_spec` - `(cd, cd_place, unit)` tuple.
/// * `into` - Target receiving place (`INTO identifier`).
/// * `branches` - `(no_data, with_data)` statement slices.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if place or branch statement lowering fails.
fn lower_comm_receive<'ctx, 'b, 'e: 'b>(
    recv_spec: (HirCommCd, &coblang_hir::HirPlace, HirCommReceiveUnit),
    into: &coblang_hir::HirPlace,
    branches: (&[coblang_hir::HirStmt], &[coblang_hir::HirStmt]),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (cd, cd_place, unit) = recv_spec;
    let cd_pv = lower_place_view_ok(cd_place, block, prog_ctx, state);
    let into_pv = lower_place_view_ok(into, block, prog_ctx, state);
    let wire = CommReceiveWireMeta {
        cd_dir: map_rt_cd_dir(cd.direction),
        is_initial: matches!(cd.initial, HirCommInitialMode::Initial),
        unit: match unit {
            HirCommReceiveUnit::Message => CommReceiveUnitKind::Message,
            HirCommReceiveUnit::Segment => CommReceiveUnitKind::Segment,
        },
    };
    let meta_v = emit_i64(wire.encode(), block, prog_ctx, state, loc);
    let rc = emit_rt_call(
        RtDispatchTarget::CommReceive,
        &[
            meta_v,
            cd_pv.ptr,
            cd_pv.len_i64,
            into_pv.ptr,
            into_pv.len_i64,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    let (no_data, with_data) = branches;
    if !with_data.is_empty() {
        let got_data = emit_eq_i32(rc, 1, block, prog_ctx, state, loc);
        state.last_emitted_stmt_trace = None;
        keep_unit(
            emit_size_error_branch(got_data, with_data, &[], loc, block, prog_ctx, state),
            state,
        );
        state.last_emitted_stmt_trace = None;
    }
    if !no_data.is_empty() {
        let empty_q = emit_eq_i32(rc, 2, block, prog_ctx, state, loc);
        state.last_emitted_stmt_trace = None;
        keep_unit(
            emit_size_error_branch(empty_q, no_data, &[], loc, block, prog_ctx, state),
            state,
        );
        state.last_emitted_stmt_trace = None;
    }
    finish_ok((), state)
}
