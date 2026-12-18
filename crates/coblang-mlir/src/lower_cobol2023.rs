//! MLIR lowering for ISO-2023 `ASYNC`, MCS, and `APPLY COMMIT`.

#![forbid(unsafe_code)]

use coblang_common::{Result, SourceSpan};
use coblang_hir::{
    HirAsyncBinding, HirAsyncCallStmt, HirAsyncPerformStmt, HirAsyncWaitStmt, HirCallReturning,
    HirCallSpec, HirMcsConvAction, HirMcsReceiveStmt, HirMcsSendStmt, HirMcsWaitMode, HirPlace,
    HirStmt, HirTxControlKind, HirTxControlStmt, HirTxEnrollScopeStmt,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::TypeAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_spec_slice, emit_storage_ptr, eval_expr_as_i64_ok, finish_ok, keep_ok,
    keep_unit, lower_move_source_args_ok, lower_place_view_ok, lower_stmt_ok,
};
use crate::lower_m11::{
    InModuleCallResolution, lower_dynamic_call_target, resolve_in_module_callee,
};
use crate::lower_m14::emit_null_ptr;
use crate::ops::{RtDispatchTarget, llvm_ptr_type};

/// Lowers [`HirTxEnrollScopeStmt`] (`I-O-CONTROL. APPLY COMMIT ON ...`) at program entry.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirTxEnrollScopeStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR operation emission fails.
pub(crate) fn lower_tx_enroll_scope_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirTxEnrollScopeStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let _ignored = emit_rt_call(
        RtDispatchTarget::TxBeginApplyScope,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );
    for (fname, st_opt) in &spec.file_entries {
        let (np, nl) = emit_const_slice(fname.as_bytes(), block, prog_ctx, state, loc);
        let st_ptr = if let Some(st_pl) = st_opt {
            lower_place_view_ok(st_pl, block, prog_ctx, state).ptr
        } else {
            emit_null_ptr(block, prog_ctx, state, loc)
        };
        let _ignored = emit_rt_call(
            RtDispatchTarget::TxEnrollFile,
            &[np, nl, st_ptr],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    for ws_pl in &spec.ws_items {
        let view = lower_place_view_ok(ws_pl, block, prog_ctx, state);
        let _ignored = emit_rt_call(
            RtDispatchTarget::TxEnrollWs,
            &[view.ptr, view.len_i64],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Lowers [`HirTxControlStmt`] (`COMMIT` or `ROLLBACK`).
///
/// # Arguments
///
/// * `spec` - Lowered [`HirTxControlStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if runtime call emission fails.
pub(crate) fn lower_tx_control_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirTxControlStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let sym: &[u8] = match spec.kind {
        HirTxControlKind::Commit => b"CBL_OC_COMMIT",
        HirTxControlKind::Rollback => b"CBL_OC_ROLLBACK",
    };
    let call_spec = HirCallSpec {
        callee: coblang_hir::HirExpr::Const {
            value: coblang_hir::HirConstValue::Bytes(sym.to_vec()),
            span: spec.span,
        },
        args: Vec::new(),
        returning: HirCallReturning::Omitted,
        on_exception: Vec::new(),
        not_on_exception: Vec::new(),
        span: spec.span,
    };
    crate::lower_m11::lower_m11_call_stmt(&call_spec, block, prog_ctx, state)
}

/// Allocates a unique `@__cobol_async_task_<canon_sym>_<idx>` helper symbol and queues `task_stmts` for emission.
///
/// # Arguments
///
/// * `task_stmts` - Statements executed inside the spawned helper body.
/// * `span` - Originating statement span.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
fn enqueue_async_task_helper(
    task_stmts: Vec<HirStmt>,
    span: SourceSpan,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    state: &mut ModuleLowerState<'_, '_>,
) -> String {
    let id = state.next_async_task_id;
    state.next_async_task_id = state.next_async_task_id.saturating_add(1);
    let sym = format!("__cobol_proc_{}_async{id}", prog_ctx.canon_sym);
    state
        .pending_async_helpers
        .push((sym.clone(), task_stmts, span));
    format!("__func_addr:{sym}")
}

/// Stores a 64-bit `ASYNC-HANDLE` token into `binding` when `HirAsyncBinding::Handle(pl)` is specified.
///
/// # Arguments
///
/// * `handle_i64` - Spawned 64-bit handle SSA value.
/// * `binding` - Handle destination or `Detached`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `place` lowering fails.
fn store_async_handle_binding<'ctx, 'b, 'e: 'b>(
    handle_i64: Value<'ctx, 'b>,
    binding: &HirAsyncBinding,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if let HirAsyncBinding::Handle(pl) = binding {
        let view = lower_place_view_ok(pl, block, prog_ctx, state);
        let raw = state.ctx.raw();
        let val_to_store = if prog_ctx.pointer_width == coblang_common::PointerByteWidth::Bytes4 {
            let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
            append_val(
                block,
                arith::trunci(handle_i64, i32_ty, loc),
                prog_ctx.fallback_val,
            )
        } else {
            handle_i64
        };
        let _ignored = block.append_operation(llvm::store(
            raw,
            val_to_store,
            view.ptr,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    finish_ok((), state)
}

/// Lowers [`HirAsyncPerformStmt`] (`PERFORM ... ASYNC [IN handle | DETACH]`).
///
/// # Arguments
///
/// * `spec` - Lowered [`HirAsyncPerformStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if helper queueing or dispatch emission fails.
pub(crate) fn lower_async_perform_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirAsyncPerformStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let helper_sym = enqueue_async_task_helper(spec.body.clone(), spec.span, prog_ctx, state);
    let fn_ptr = emit_storage_ptr(&helper_sym, 0, 1, block, prog_ctx, state, loc);
    let det_v = emit_i32(
        i32::from(matches!(spec.binding, HirAsyncBinding::Detached)),
        block,
        prog_ctx,
        state,
        loc,
    );
    let h_val = emit_rt_call(
        RtDispatchTarget::AsyncSpawnFn,
        &[fn_ptr, det_v],
        block,
        prog_ctx,
        state,
        loc,
    );
    store_async_handle_binding(h_val, &spec.binding, block, prog_ctx, state, loc)
}

/// Lowers [`HirAsyncCallStmt`] (`CALL ... ASYNC [IN handle | DETACH]`).
///
/// # Arguments
///
/// * `spec` - Lowered [`HirAsyncCallStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if callee probing or helper emission fails.
pub(crate) fn lower_async_call_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirAsyncCallStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let mut inner_call = (*spec.call).clone();
    let on_exc = core::mem::take(&mut inner_call.on_exception);
    let not_on_exc = core::mem::take(&mut inner_call.not_on_exception);
    let helper_sym = enqueue_async_task_helper(
        vec![HirStmt::Call(Box::new(inner_call))],
        spec.span,
        prog_ctx,
        state,
    );
    let fn_ptr = emit_storage_ptr(&helper_sym, 0, 1, block, prog_ctx, state, loc);
    let det_v = emit_i32(
        i32::from(matches!(spec.binding, HirAsyncBinding::Detached)),
        block,
        prog_ctx,
        state,
        loc,
    );

    let has_on_exc = !on_exc.is_empty();
    let ext_only = match resolve_in_module_callee(&spec.call.callee, has_on_exc, prog_ctx, state) {
        InModuleCallResolution::StaticVisible(_, _) => {
            let h_val = emit_rt_call(
                RtDispatchTarget::AsyncSpawnFn,
                &[fn_ptr, det_v],
                block,
                prog_ctx,
                state,
                loc,
            );
            keep_unit(
                store_async_handle_binding(h_val, &spec.binding, block, prog_ctx, state, loc),
                state,
            );
            for st in &not_on_exc {
                lower_stmt_ok(st, block, prog_ctx, state);
            }
            return finish_ok((), state);
        }
        InModuleCallResolution::HiddenContained => 4_i32,
        InModuleCallResolution::DynamicDispatch => 0_i32,
    };

    emit_probed_dynamic_async_call(
        spec,
        (fn_ptr, det_v, i32::from(has_on_exc) | ext_only),
        (&on_exc, &not_on_exc),
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Probes a dynamic `CALL ... ASYNC` callee synchronously on the launching thread before spawning `fn_ptr`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirAsyncCallStmt`].
/// * `spawn_args` - `(fn_ptr, detached_i32, probe_flags_i32)`.
/// * `handlers` - `(on_exception, not_on_exception)` statement slices.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if target or branch lowering fails.
fn emit_probed_dynamic_async_call<'ctx, 'b, 'e: 'b>(
    spec: &HirAsyncCallStmt,
    spawn_args: (Value<'ctx, 'b>, Value<'ctx, 'b>, i32),
    handlers: (&[HirStmt], &[HirStmt]),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (fn_ptr, det_v, flags_raw) = spawn_args;
    let (on_exc, not_on_exc) = handlers;
    let caller_orig = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("MAIN");
    let mut caller_nul = caller_orig.as_bytes().to_vec();
    caller_nul.push(0);
    let (caller_cstr, _) = emit_const_slice(&caller_nul, block, prog_ctx, state, loc);
    let (target_ptr, mode_i64) = keep_ok(
        lower_dynamic_call_target(&spec.call.callee, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let flags_v = emit_i32(flags_raw, block, prog_ctx, state, loc);
    if prog_ctx.has_ec_tracking {
        crate::lower_m13::emit_arm_stmt_location("CALL", spec.span, block, prog_ctx, state, loc);
    }
    let resolved_ptr = emit_rt_call(
        RtDispatchTarget::AsyncProbeCallee,
        &[caller_cstr, target_ptr, mode_i64, flags_v],
        block,
        prog_ctx,
        state,
        loc,
    );
    let raw = state.ctx.raw();
    let addr_i64 = crate::lower_m11::emit_ptr_to_i64(resolved_ptr, block, prog_ctx, state, loc);
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let is_missing = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, addr_i64, z64, loc),
        prog_ctx.fallback_val,
    );
    let err_reg = Region::new();
    let err_blk = err_reg.append_block(Block::new(&[]));
    for st in on_exc {
        lower_stmt_ok(st, &err_blk, prog_ctx, state);
    }
    let _ignored = err_blk.append_operation(scf::r#yield(&[], loc));

    let ok_reg = Region::new();
    let ok_blk = ok_reg.append_block(Block::new(&[]));
    let h_val = emit_rt_call(
        RtDispatchTarget::AsyncSpawnFn,
        &[fn_ptr, det_v],
        &ok_blk,
        prog_ctx,
        state,
        loc,
    );
    keep_unit(
        store_async_handle_binding(h_val, &spec.binding, &ok_blk, prog_ctx, state, loc),
        state,
    );
    for st in not_on_exc {
        lower_stmt_ok(st, &ok_blk, prog_ctx, state);
    }
    let _ignored = ok_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(is_missing, &[], err_reg, ok_reg, loc));
    finish_ok((), state)
}

/// Lowers [`HirAsyncWaitStmt`] (`WAIT FOR handle-1 ...`).
///
/// # Arguments
///
/// * `spec` - Lowered [`HirAsyncWaitStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if handle array or result lowering fails.
pub(crate) fn lower_async_wait_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirAsyncWaitStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let cnt = spec.handles.len().max(1);
    let cnt_v = emit_i64(i64::try_from(cnt).unwrap_or(1), block, prog_ctx, state, loc);
    let arr_ptr = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            cnt_v,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let one64 = emit_i64(1, block, prog_ctx, state, loc);
    let out_slot = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            one64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );
    keep_unit(
        populate_wait_handle_array(&spec.handles, arr_ptr, block, prog_ctx, state, loc),
        state,
    );
    if prog_ctx.has_ec_tracking {
        crate::lower_m13::emit_arm_stmt_location("WAIT", spec.span, block, prog_ctx, state, loc);
    }
    let real_cnt = emit_i64(
        i64::try_from(spec.handles.len()).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let has_on_exc = emit_i32(
        i32::from(!spec.on_exception.is_empty()),
        block,
        prog_ctx,
        state,
        loc,
    );
    let rc = emit_rt_call(
        RtDispatchTarget::AsyncWait,
        &[arr_ptr, real_cnt, has_on_exc, out_slot],
        block,
        prog_ctx,
        state,
        loc,
    );
    let completed = append_val(
        block,
        llvm::load(raw, out_slot, i64_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    if let Some(cnt_pl) = &spec.count_into {
        keep_unit(
            store_i64_into_place(completed, cnt_pl, block, prog_ctx, state, loc),
            state,
        );
    }
    if let Some(comp_pl) = &spec.completed_into {
        keep_unit(
            store_i64_into_place(completed, comp_pl, block, prog_ctx, state, loc),
            state,
        );
    }
    emit_exception_branch(
        rc,
        &spec.on_exception,
        &spec.not_on_exception,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Loads each `USAGE ASYNC-HANDLE` token from `handles` into `arr_ptr[0..handles.len()]`.
///
/// # Arguments
///
/// * `handles` - Handle places awaited by `WAIT FOR`.
/// * `arr_ptr` - Stack `alloca` array of `i64` handle tokens.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if any handle place view fails to lower.
fn populate_wait_handle_array<'ctx, 'b, 'e: 'b>(
    handles: &[HirPlace],
    arr_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    for (idx, h_pl) in handles.iter().enumerate() {
        let hv = lower_place_view_ok(h_pl, block, prog_ctx, state);
        let tok_i64 = if prog_ctx.pointer_width == coblang_common::PointerByteWidth::Bytes4 {
            let v32 = append_val(
                block,
                llvm::load(raw, hv.ptr, i32_ty, loc, llvm::LoadStoreOptions::new()),
                prog_ctx.fallback_val,
            );
            append_val(block, arith::extui(v32, i64_ty, loc), prog_ctx.fallback_val)
        } else {
            append_val(
                block,
                llvm::load(raw, hv.ptr, i64_ty, loc, llvm::LoadStoreOptions::new()),
                prog_ctx.fallback_val,
            )
        };
        let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
        let slot_ptr = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, arr_ptr, &[idx_v], i64_ty, ptr_ty, loc),
            arr_ptr,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            tok_i64,
            slot_ptr,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    finish_ok((), state)
}

/// Stores an `i64` integer result into an arbitrary COBOL numeric/character [`HirPlace`] via `M20::push_i64_to_decimal_stack` + `DecStore`.
///
/// # Arguments
///
/// * `val_i64` - 64-bit integer SSA value.
/// * `dst` - Receiving COBOL [`HirPlace`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if decimal stack store emission fails.
fn store_i64_into_place<'ctx, 'b, 'e: 'b>(
    val_i64: Value<'ctx, 'b>,
    dst: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let view = lower_place_view_ok(dst, block, prog_ctx, state);
    let (sp_ptr, sp_len) = emit_spec_slice(&view.spec, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
    keep_unit(
        crate::lower_m20::push_i64_to_decimal_stack(val_i64, block, prog_ctx, state, loc),
        state,
    );
    let z0 = emit_i32(0, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecStore,
        &[view.ptr, view.len_i64, sp_ptr, sp_len, z0, z0, z0],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Encodes `(conv_action, has_on_exception)` flags for `coblang_rt_mcs_send` and `coblang_rt_mcs_receive`.
///
/// # Arguments
///
/// * `action` - Conversation lifecycle disposition.
/// * `has_on_exc` - Whether an inline `ON EXCEPTION` handler is attached.
const fn encode_mcs_flags(action: HirMcsConvAction, has_on_exc: bool) -> i32 {
    let act_bits = match action {
        HirMcsConvAction::None => 0,
        HirMcsConvAction::Keeping => 1,
        HirMcsConvAction::Ending => 2,
    };
    act_bits | if has_on_exc { 0x10 } else { 0 }
}

/// Lowers an optional conversation handle [`HirPlace`] into `(conv_ptr, conv_len, spec_ptr, spec_len)`.
///
/// # Arguments
///
/// * `conv_opt` - Optional conversation handle place.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if place or spec slice lowering fails.
fn lower_optional_conv_args<'ctx, 'b, 'e: 'b>(
    conv_opt: Option<&HirPlace>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
)> {
    if let Some(pl) = conv_opt {
        let cv = lower_place_view_ok(pl, block, prog_ctx, state);
        let (sp, sl) = emit_spec_slice(&cv.spec, block, prog_ctx, state, loc);
        Ok((cv.ptr, cv.len_i64, sp, sl))
    } else {
        let np = emit_null_ptr(block, prog_ctx, state, loc);
        let z = emit_i64(0, block, prog_ctx, state, loc);
        finish_ok((np, z, np, z), state)
    }
}

/// Lowers [`HirMcsSendStmt`] (`SEND TO ... FROM ...`).
///
/// # Arguments
///
/// * `spec` - Lowered [`HirMcsSendStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if operand or handler lowering fails.
pub(crate) fn lower_mcs_send_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirMcsSendStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let (tag_ptr, tag_len) = if let Some(dst_e) = &spec.destination {
        let (_, p, l, _, _) = lower_move_source_args_ok(dst_e, block, prog_ctx, state, loc);
        (p, l)
    } else {
        (
            emit_null_ptr(block, prog_ctx, state, loc),
            emit_i64(0, block, prog_ctx, state, loc),
        )
    };
    let (_, msg_ptr, msg_len, _, _) =
        lower_move_source_args_ok(&spec.source, block, prog_ctx, state, loc);
    let (conv_ptr, conv_len, cs_ptr, cs_len) = keep_ok(
        lower_optional_conv_args(spec.conversation.as_ref(), block, prog_ctx, state, loc),
        (
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
        ),
        state,
    );
    if let HirMcsWaitMode::WaitSeconds(sec_e) = &spec.wait_mode {
        let _ignored = eval_expr_as_i64_ok(sec_e, block, prog_ctx, state);
    }
    if prog_ctx.has_ec_tracking {
        crate::lower_m13::emit_arm_stmt_location("SEND", spec.span, block, prog_ctx, state, loc);
    }
    let flags_v = emit_i32(
        encode_mcs_flags(spec.conv_action, !spec.on_exception.is_empty()),
        block,
        prog_ctx,
        state,
        loc,
    );
    let rc = emit_rt_call(
        RtDispatchTarget::McsSend,
        &[
            tag_ptr, tag_len, msg_ptr, msg_len, conv_ptr, conv_len, cs_ptr, cs_len, flags_v,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    emit_exception_branch(
        rc,
        &spec.on_exception,
        &spec.not_on_exception,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Lowers [`HirMcsReceiveStmt`] (`RECEIVE [FROM ...] INTO ...`).
///
/// # Arguments
///
/// * `spec` - Lowered [`HirMcsReceiveStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if operand or handler lowering fails.
pub(crate) fn lower_mcs_receive_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirMcsReceiveStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let (tag_ptr, tag_len) = if let Some(src_e) = &spec.source {
        let (_, p, l, _, _) = lower_move_source_args_ok(src_e, block, prog_ctx, state, loc);
        (p, l)
    } else {
        (
            emit_null_ptr(block, prog_ctx, state, loc),
            emit_i64(0, block, prog_ctx, state, loc),
        )
    };
    let dst_view = lower_place_view_ok(&spec.destination, block, prog_ctx, state);
    let (ds_ptr, ds_len) = emit_spec_slice(&dst_view.spec, block, prog_ctx, state, loc);
    let (conv_ptr, conv_len, cs_ptr, cs_len) = keep_ok(
        lower_optional_conv_args(spec.conversation.as_ref(), block, prog_ctx, state, loc),
        (
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
        ),
        state,
    );
    let wait_ms = match &spec.wait_mode {
        HirMcsWaitMode::NoWait => emit_i64(-1, block, prog_ctx, state, loc),
        HirMcsWaitMode::WaitDefault => emit_i64(0, block, prog_ctx, state, loc),
        HirMcsWaitMode::WaitSeconds(sec_e) => {
            let secs = eval_expr_as_i64_ok(sec_e, block, prog_ctx, state);
            let thousand = emit_i64(1000, block, prog_ctx, state, loc);
            append_val(
                block,
                arith::muli(secs, thousand, loc),
                prog_ctx.fallback_val,
            )
        }
    };
    if prog_ctx.has_ec_tracking {
        crate::lower_m13::emit_arm_stmt_location("RECEIVE", spec.span, block, prog_ctx, state, loc);
    }
    let flags_v = emit_i32(
        encode_mcs_flags(spec.conv_action, !spec.on_exception.is_empty()),
        block,
        prog_ctx,
        state,
        loc,
    );
    let rc = emit_rt_call(
        RtDispatchTarget::McsReceive,
        &[
            tag_ptr,
            tag_len,
            dst_view.ptr,
            dst_view.len_i64,
            ds_ptr,
            ds_len,
            conv_ptr,
            conv_len,
            cs_ptr,
            cs_len,
            wait_ms,
            flags_v,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    emit_exception_branch(
        rc,
        &spec.on_exception,
        &spec.not_on_exception,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Emits `scf.if (rc < 0) { on_exception } else { not_on_exception }` when either handler block is non-empty.
///
/// # Arguments
///
/// * `rc` - `i32` status returned by the runtime call (`< 0` on exception).
/// * `on_exc` - `ON EXCEPTION` statements.
/// * `not_on_exc` - `NOT ON EXCEPTION` statements.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if handler statement lowering fails.
fn emit_exception_branch<'ctx, 'b, 'e: 'b>(
    rc: Value<'ctx, 'b>,
    on_exc: &[HirStmt],
    not_on_exc: &[HirStmt],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if on_exc.is_empty() && not_on_exc.is_empty() {
        return Ok(());
    }
    let raw = state.ctx.raw();
    let z32 = emit_i32(0, block, prog_ctx, state, loc);
    let is_err = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, rc, z32, loc),
        prog_ctx.fallback_val,
    );
    let err_reg = Region::new();
    let err_blk = err_reg.append_block(Block::new(&[]));
    for st in on_exc {
        lower_stmt_ok(st, &err_blk, prog_ctx, state);
    }
    let _ignored = err_blk.append_operation(scf::r#yield(&[], loc));

    let ok_reg = Region::new();
    let ok_blk = ok_reg.append_block(Block::new(&[]));
    for st in not_on_exc {
        lower_stmt_ok(st, &ok_blk, prog_ctx, state);
    }
    let _ignored = ok_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(is_err, &[], err_reg, ok_reg, loc));
    finish_ok((), state)
}
