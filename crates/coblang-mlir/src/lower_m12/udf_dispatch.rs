//! Cohesive `udf_dispatch` submodule for `lower_m12`.

use super::UdfOrFnPtrCallee;
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_decimal_expr, emit_i32,
    emit_i64, emit_rt_call, emit_spec_slice, finish_ok, keep_ok, keep_unit,
    lower_move_source_args_ok, lower_place_view_ok,
};
use crate::lower_m11::{emit_ptr_to_i64, lower_single_call_arg};
use crate::ops::{
    CallDispatchKind, CobolCallOp, CobolGetReturnCodeOp, CobolSetReturnCodeOp, ExceptionBranches,
    RtDispatchTarget, llvm_ptr_type,
};
use crate::storage_init::make_runtime_field_spec;
use coblang_common::Result;
use coblang_hir::{
    DataCategory, HirCallArg, HirExpr, HirExtIntrinsic, HirM12Arg, HirM12Callee,
    HirM12FunctionCall, HirType, Signedness,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::llvm;
use melior::ir::attribute::TypeAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Type, Value};

/// Allocates and zero/space-initializes the `RETURNING` buffer for a UDF invocation.
///
/// # Arguments
///
/// * `call` - Enclosing `HirM12FunctionCall`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn alloc_and_init_udf_return_buf<'ctx, 'b, 'e: 'b>(
    call: &HirM12FunctionCall,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();

    let ret_bytes_u32 = call
        .return_ty
        .static_byte_size_for_target(state.pointer_width)
        .max(1);
    let ret_len_v = emit_i64(i64::from(ret_bytes_u32), block, prog_ctx, state, loc);
    let ret_buf = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            ret_len_v,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let init_byte: u8 = if matches!(
        call.return_ty,
        HirType::BinaryInt { .. }
            | HirType::FloatBinary { .. }
            | HirType::FloatDecimal { .. }
            | HirType::Index
    ) {
        0
    } else if call.return_ty.category() == DataCategory::Numeric {
        b'0'
    } else {
        b' '
    };
    let init_vec = vec![init_byte; usize::try_from(ret_bytes_u32).unwrap_or(1)];
    let (init_p, init_l) = emit_const_slice(&init_vec, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::RawCopy,
        &[ret_buf, init_p, init_l],
        block,
        prog_ctx,
        state,
        loc,
    );
    (ret_buf, ret_len_v)
}

/// Stores a `(ptr_word, meta_word)` `i64` pair into `arr_ptr[base_slot ..= base_slot + 1]`.
///
/// # Arguments
///
/// * `arr_ptr` - Base `!llvm.ptr` of the `i64` argument word array.
/// * `base_slot` - Even word index for the argument pair.
/// * `words` - `(ptr_word, meta_word)` `i64` SSA pair.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn store_udf_arg_pair<'ctx, 'b, 'e: 'b>(
    arr_ptr: Value<'ctx, 'b>,
    base_slot: i64,
    words: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let p_idx = emit_i64(base_slot, block, prog_ctx, state, loc);
    let m_idx = emit_i64(base_slot + 1, block, prog_ctx, state, loc);
    let p_slot = append_val(
        block,
        llvm::get_element_ptr_dynamic(raw, arr_ptr, &[p_idx], i64_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let m_slot = append_val(
        block,
        llvm::get_element_ptr_dynamic(raw, arr_ptr, &[m_idx], i64_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let _ignored = block.append_operation(llvm::store(
        raw,
        words.0,
        p_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let _ignored = block.append_operation(llvm::store(
        raw,
        words.1,
        m_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
}

/// Marshals a non-place `HirExpr` UDF argument into a temporary buffer typed as `formal_ty`.
///
/// # Arguments
///
/// * `expr` - Non-place argument `HirExpr`.
/// * `formal_ty` - Declared formal parameter `HirType`.
/// * `formal_fmt` - Callee program formatting specification.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn marshal_typed_udf_expr_arg<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    formal_ty: HirType,
    formal_fmt: coblang_hir::HirProgramFormatting,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let f_bytes = i64::from(
        formal_ty
            .static_byte_size_for_target(state.pointer_width)
            .max(1),
    );
    let f_len_v = emit_i64(f_bytes, block, prog_ctx, state, loc);
    let tmp_buf = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            f_len_v,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let dst_spec = make_runtime_field_spec(formal_ty, formal_fmt);
    let (dsp, dsl) = emit_spec_slice(&dst_spec, block, prog_ctx, state, loc);
    if matches!(expr, HirExpr::Binary { .. } | HirExpr::Neg(_)) {
        let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
        keep_unit(emit_decimal_expr(expr, block, prog_ctx, state), state);
        let z0 = emit_i32(0, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::DecStore,
            &[tmp_buf, f_len_v, dsp, dsl, z0, z0, z0],
            block,
            prog_ctx,
            state,
            loc,
        );
    } else {
        let (sk, sp, sl, ssp, ssl) = lower_move_source_args_ok(expr, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::MoveDesc,
            &[sk, sp, sl, ssp, ssl, tmp_buf, f_len_v, dsp, dsl],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    (
        emit_ptr_to_i64(tmp_buf, block, prog_ctx, state, loc),
        f_len_v,
    )
}

/// Marshals one `HirM12Arg` for a UDF call into `(ptr_word_i64, meta_word_i64)`.
///
/// # Arguments
///
/// * `m12_arg` - User argument at the current slot.
/// * `formal_ty_opt` - Optional `(formal_ty, formal_fmt)` prototype descriptor.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn marshal_single_udf_arg<'ctx, 'b, 'e: 'b>(
    m12_arg: &HirM12Arg,
    formal_ty_opt: Option<(HirType, coblang_hir::HirProgramFormatting)>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    if let (HirM12Arg::Expr(e), Some((formal_ty, formal_fmt))) = (m12_arg, formal_ty_opt)
        && !matches!(e, HirExpr::Place(_))
    {
        marshal_typed_udf_expr_arg(e, formal_ty, formal_fmt, block, prog_ctx, state, loc)
    } else {
        let call_arg = match m12_arg {
            HirM12Arg::RawStoragePlace(pl) | HirM12Arg::Expr(HirExpr::Place(pl)) => {
                HirCallArg::ByReference(pl.clone())
            }
            HirM12Arg::Expr(e) => HirCallArg::ByContent(e.clone()),
            HirM12Arg::Omitted
            | HirM12Arg::Keyword(_)
            | HirM12Arg::AlgebraicProbe(_)
            | HirM12Arg::OdoLengthProbe { .. }
            | HirM12Arg::TableSlice(_) => HirCallArg::Omitted,
        };
        keep_ok(
            lower_single_call_arg(&call_arg, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        )
    }
}

/// Allocates the UDF call argument array and marshals slot `0` (`RETURNING`) plus slots `1..=k`.
///
/// # Arguments
///
/// * `callee` - Narrowed `UdfOrFnPtrCallee`.
/// * `call` - Enclosing `HirM12FunctionCall`.
/// * `ret_slice` - Pre-allocated `(ret_buf, ret_len_v)` `RETURNING` buffer pair.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn marshal_udf_call_args<'ctx, 'b, 'e: 'b>(
    callee: UdfOrFnPtrCallee<'_>,
    call: &HirM12FunctionCall,
    ret_slice: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let total_argc = 1_usize.saturating_add(call.args.len());
    let slots_v = emit_i64(
        i64::try_from(total_argc.saturating_mul(2)).unwrap_or(2),
        block,
        prog_ctx,
        state,
        loc,
    );
    let arr_ptr = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            slots_v,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );

    let ret_ptr_word = emit_ptr_to_i64(ret_slice.0, block, prog_ctx, state, loc);
    store_udf_arg_pair(
        arr_ptr,
        0,
        (ret_ptr_word, ret_slice.1),
        block,
        prog_ctx,
        state,
        loc,
    );

    let formal_info = callee.proto_or_udf_external().and_then(|external_name| {
        let ext_orig = state.interner.resolve_original(external_name).unwrap_or("");
        let udf_key = format!("__UDF_{}", ext_orig.trim().to_ascii_uppercase());
        state.udf_param_types.get(&udf_key).cloned()
    });

    let _ignored = emit_rt_call(
        RtDispatchTarget::M13RecFrameBegin,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );

    for (idx, m12_arg) in call.args.iter().enumerate() {
        let formal_ty_opt = formal_info
            .as_ref()
            .and_then(|(tys, fmt)| tys.get(idx).and_then(Clone::clone).map(|t| (t, *fmt)));
        let words = marshal_single_udf_arg(m12_arg, formal_ty_opt, block, prog_ctx, state, loc);
        let base_slot = i64::try_from((idx + 1).saturating_mul(2)).unwrap_or(2);
        store_udf_arg_pair(arr_ptr, base_slot, words, block, prog_ctx, state, loc);
    }
    arr_ptr
}

/// Emits a dynamic or pointer-based `RtDispatchTarget::CallInvoke` call preserving `RETURN-CODE`.
///
/// # Arguments
///
/// * `caller_cstr` - NUL-terminated caller name pointer.
/// * `target_slice` - `(target_ptr, target_len_or_neg1)` callee target pair.
/// * `frame_args` - `(argc_v, arr_ptr)` frame descriptor pair.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_udf_call_invoke_rt<'ctx, 'b, 'e: 'b>(
    caller_cstr: Value<'ctx, 'b>,
    target_slice: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    frame_args: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let one_64 = emit_i64(1, block, prog_ctx, state, loc);
    let rc_slot = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            one_64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i32_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let zero_32 = emit_i32(0, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        raw,
        zero_32,
        rc_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let preserve_rc_flags = emit_i32(2, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::CallInvoke,
        &[
            caller_cstr,
            target_slice.0,
            target_slice.1,
            preserve_rc_flags,
            frame_args.0,
            frame_args.1,
            rc_slot,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
}

/// Emits direct in-module `CobolCallOp` or dynamic `CallInvoke` dispatch for a named UDF.
///
/// # Arguments
///
/// * `external_name` - External `FUNCTION-ID` name symbol.
/// * `caller_cstr` - NUL-terminated caller name pointer.
/// * `frame_args` - `(argc_v, arr_ptr)` frame descriptor pair.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn dispatch_direct_udf_callee<'ctx, 'b, 'e: 'b>(
    external_name: coblang_common::SymbolId,
    caller_cstr: Value<'ctx, 'b>,
    frame_args: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let ext_orig = state.interner.resolve_original(external_name).unwrap_or("");
    let ext_upper = ext_orig.to_ascii_uppercase();
    let udf_prog_key = format!("__UDF_{ext_upper}");
    let mut target_nul = Vec::with_capacity(ext_orig.len() + 1);
    target_nul.extend_from_slice(ext_orig.as_bytes());
    target_nul.push(0);
    let (target_cstr, _) = emit_const_slice(&target_nul, block, prog_ctx, state, loc);
    if let Some(canon_sym) = state.in_module_programs.get(&udf_prog_key).cloned() {
        let saved_rc = emit_rt_call(
            RtDispatchTarget::PushCallFrame,
            &[caller_cstr, target_cstr, frame_args.0, frame_args.1],
            block,
            prog_ctx,
            state,
            loc,
        );
        let call_op = crate::ops::unwrap_built_op(
            CobolCallOp {
                dispatch: CallDispatchKind::StaticSymbol,
                callee: &canon_sym,
                args: &[],
                exception_branches: ExceptionBranches::None,
            }
            .build(state.ctx, loc),
            loc,
        );
        let _ignored = block.append_operation(call_op);
        let one_32 = emit_i32(1, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::PopCallFrame,
            &[saved_rc, one_32],
            block,
            prog_ctx,
            state,
            loc,
        );
    } else {
        let ext_slice = emit_const_slice(ext_orig.as_bytes(), block, prog_ctx, state, loc);
        emit_udf_call_invoke_rt(
            caller_cstr,
            ext_slice,
            frame_args,
            block,
            prog_ctx,
            state,
            loc,
        );
    }
}

/// Dispatches `callee` (`UserDefined` or `FunctionPointer`) while preserving `RETURN-CODE`.
///
/// # Arguments
///
/// * `callee` - Direct or `FUNCTION-POINTER` UDF callee.
/// * `total_argc` - Total call-frame slots (`1 + call.args.len()`).
/// * `arr_ptr` - Marshalled `i64` word array pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn dispatch_udf_callee<'ctx, 'b, 'e: 'b>(
    callee: UdfOrFnPtrCallee<'_>,
    total_argc: usize,
    arr_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let caller_orig = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("MAIN");
    let mut caller_nul = Vec::with_capacity(caller_orig.len() + 1);
    caller_nul.extend_from_slice(caller_orig.as_bytes());
    caller_nul.push(0);
    let (caller_cstr, _) = emit_const_slice(&caller_nul, block, prog_ctx, state, loc);

    let saved_mod_rc = {
        let get_op = crate::ops::unwrap_built_op(CobolGetReturnCodeOp.build(state.ctx, loc), loc);
        append_val(block, get_op, prog_ctx.fallback_val)
    };
    let argc_v = emit_i64(
        i64::try_from(total_argc).unwrap_or(1),
        block,
        prog_ctx,
        state,
        loc,
    );

    match callee {
        UdfOrFnPtrCallee::FunctionPointer { ptr_place, .. } => {
            let fp_view = lower_place_view_ok(ptr_place, block, prog_ctx, state);
            let code_ptr = append_val(
                block,
                llvm::load(
                    state.ctx.raw(),
                    fp_view.ptr,
                    llvm_ptr_type(state.ctx),
                    loc,
                    llvm::LoadStoreOptions::new(),
                ),
                prog_ctx.fallback_val,
            );
            let neg1_64 = emit_i64(-1, block, prog_ctx, state, loc);
            emit_udf_call_invoke_rt(
                caller_cstr,
                (code_ptr, neg1_64),
                (argc_v, arr_ptr),
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        UdfOrFnPtrCallee::UserDefined(external_name) => {
            dispatch_direct_udf_callee(
                external_name,
                caller_cstr,
                (argc_v, arr_ptr),
                block,
                prog_ctx,
                state,
                loc,
            );
        }
    }

    let restore_op = crate::ops::unwrap_built_op(
        CobolSetReturnCodeOp { code: saved_mod_rc }.build(state.ctx, loc),
        loc,
    );
    let _ignored = block.append_operation(restore_op);
}

/// Resolves the active byte length of a UDF `RETURNING` value after dynamic ODO or `ANY LENGTH` return.
///
/// # Arguments
///
/// * `call` - Enclosing `HirM12FunctionCall`.
/// * `ret_len_v` - Static `RETURNING` buffer byte length.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn resolve_udf_final_ret_len<'ctx, 'b, 'e: 'b>(
    call: &HirM12FunctionCall,
    ret_len_v: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    if matches!(
        call.return_ty,
        HirType::Group {
            odo_presence: coblang_hir::DynamicOdoPresence::HasDynamicOdo,
            ..
        }
    ) || call
        .return_ty
        .static_byte_size_for_target(state.pointer_width)
        == 0
    {
        let raw = state.ctx.raw();
        let ptr_ty = llvm_ptr_type(state.ctx);
        let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
        let one_64 = emit_i64(1, block, prog_ctx, state, loc);
        let dyn_len_slot = append_val(
            prog_ctx.entry_block,
            llvm::alloca(
                raw,
                one_64,
                ptr_ty,
                loc,
                llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
            ),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            ret_len_v,
            dyn_len_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let sel_take_len = emit_i64(-10, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::GetCallParam,
            &[sel_take_len, dyn_len_slot],
            block,
            prog_ctx,
            state,
            loc,
        );
        append_val(
            block,
            llvm::load(
                raw,
                dyn_len_slot,
                i64_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            ret_len_v,
        )
    } else {
        ret_len_v
    }
}

/// Invokes a compiled User-Defined Function (`__UDF_<EXT_UPPER>`), passing the `RETURNING` buffer
/// at call-frame slot `0` and user arguments at slots `1..=k`, and returns `(ret_ptr, ret_len_i64)`.
///
/// # Arguments
///
/// * `callee` - Direct `HirM12Callee::UserDefined` or indirect `HirM12Callee::FunctionPointer` callee.
/// * `call` - Enclosing `HirM12FunctionCall`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if argument marshalling or callee place resolution fails.
pub(super) fn eval_udf_call_raw<'ctx, 'b, 'e: 'b>(
    callee: UdfOrFnPtrCallee<'_>,
    call: &HirM12FunctionCall,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let (ret_buf, ret_len_v) = alloc_and_init_udf_return_buf(call, block, prog_ctx, state, loc);
    let arr_ptr = marshal_udf_call_args(
        callee,
        call,
        (ret_buf, ret_len_v),
        block,
        prog_ctx,
        state,
        loc,
    );
    let total_argc = 1_usize.saturating_add(call.args.len());
    dispatch_udf_callee(callee, total_argc, arr_ptr, block, prog_ctx, state, loc);

    let _ignored = emit_rt_call(
        RtDispatchTarget::M13RecFrameRestore,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );
    let final_ret_len_v = resolve_udf_final_ret_len(call, ret_len_v, block, prog_ctx, state, loc);
    _ = CmpiPredicate::Eq;

    finish_ok((ret_buf, final_ret_len_v), state)
}

/// Pushes a native `i64` SSA integer onto `rt.decimal_stack_mut()` using an 8-byte native binary descriptor.
///
/// # Arguments
///
/// * `val_i64` - Signed 64-bit integer SSA value.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_spec_slice`, `emit_rt_call` or a downstream fallible operation fails.
pub(super) fn push_i64_onto_decimal_stack<'ctx, 'b, 'e: 'b>(
    val_i64: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let one_64 = emit_i64(1, block, prog_ctx, state, loc);
    let slot = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            one_64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let _ignored = block.append_operation(llvm::store(
        raw,
        val_i64,
        slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let i64_hir_ty = HirType::BinaryInt {
        byte_width: 8,
        digits: coblang_common::DigitCount::try_new(18).unwrap_or(coblang_common::DigitCount::ONE),
        scale: coblang_common::ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: coblang_hir::BinaryEndianness::Native,
        trunc: coblang_hir::TruncationPolicy::FullBinaryRange,
    };
    let spec = make_runtime_field_spec(i64_hir_ty, prog_ctx.prog.formatting);
    let (sp, sl) = emit_spec_slice(&spec, block, prog_ctx, state, loc);
    let eight = emit_i64(8, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecPushField,
        &[slot, eight, sp, sl],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Calls `coblang_rt_m12_format_display_dec` to pop the top decimal and return `(ptr, len_i64)`.
///
/// # Arguments
///
/// * `mode` - Formatting mode (`0` = canonical `MOVE` ASCII, `1` = `DISPLAY` format).
/// * `abi_code` - Intrinsic ABI code (`0` for UDFs).
/// * `ret_ty` - Declared return [`HirType`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>))` when validation, decoding, or execution fails.
pub(super) fn emit_format_top_decimal<'ctx, 'b, 'e: 'b>(
    mode: i32,
    abi_code: i32,
    ret_ty: &HirType,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let (digits, scale, signed) = match *ret_ty {
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            ..
        } => (
            i32::from(digits.get()),
            i32::from(scale.get()),
            i32::from(sign != coblang_hir::NumericSignSpec::Unsigned),
        ),
        _ => (0, 0, 1),
    };
    let mode_v = emit_i32(mode, block, prog_ctx, state, loc);
    let code_v = emit_i32(abi_code, block, prog_ctx, state, loc);
    let dig_v = emit_i32(digits, block, prog_ctx, state, loc);
    let scl_v = emit_i32(scale, block, prog_ctx, state, loc);
    let sgn_v = emit_i32(signed, block, prog_ctx, state, loc);
    let comma_v = emit_i32(
        i32::from(prog_ctx.prog.formatting.decimal_char == b','),
        block,
        prog_ctx,
        state,
        loc,
    );
    let (out_ptr_slot, out_len_slot) = alloc_ptr_len_slots(prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M12FormatDisplayDec,
        &[
            mode_v,
            code_v,
            dig_v,
            scl_v,
            sgn_v,
            comma_v,
            out_ptr_slot,
            out_len_slot,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let p = append_val(
        block,
        llvm::load(
            raw,
            out_ptr_slot,
            ptr_ty,
            loc,
            llvm::LoadStoreOptions::new(),
        ),
        prog_ctx.fallback_val,
    );
    let l = append_val(
        block,
        llvm::load(
            raw,
            out_len_slot,
            i64_ty,
            loc,
            llvm::LoadStoreOptions::new(),
        ),
        prog_ctx.fallback_val,
    );
    finish_ok((p, l), state)
}

/// Allocates `(out_ptr_slot, out_len_slot)` in `prog_ctx.entry_block`.
///
/// # Arguments
///
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn alloc_ptr_len_slots<'ctx, 'e>(
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'e>, Value<'ctx, 'e>) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let one_64 = emit_i64(1, prog_ctx.entry_block, prog_ctx, state, loc);
    let p_slot = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            one_64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(ptr_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let l_slot = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            one_64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );
    (p_slot, l_slot)
}

/// Loads `(ptr, len_i64)` from `(out_ptr_slot, out_len_slot)` allocated by `alloc_ptr_len_slots`.
///
/// # Arguments
///
/// * `slots` - `(out_ptr_slot, out_len_slot)` stack slot pointers.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn load_ptr_len_slots<'ctx, 'b, 'v: 'b, 'e: 'b>(
    slots: (Value<'ctx, 'v>, Value<'ctx, 'v>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let p = append_val(
        block,
        llvm::load(raw, slots.0, ptr_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let l = append_val(
        block,
        llvm::load(raw, slots.1, i64_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    (p, l)
}

/// Maps `HirM12Callee` to its positive (`1..=116`) or negative (`-1..-5`) C-ABI integer code.
///
/// # Arguments
///
/// * `callee` - Target [`HirM12Callee`].
#[must_use]
pub(super) const fn intrinsic_abi_code(callee: &HirM12Callee) -> i32 {
    match callee {
        HirM12Callee::Intrinsic { abi_code } => *abi_code as i32,
        HirM12Callee::ExtIntrinsic(HirExtIntrinsic::ContentLength) => -1,
        HirM12Callee::ExtIntrinsic(HirExtIntrinsic::NumericDecimalPoint) => -2,
        HirM12Callee::ExtIntrinsic(HirExtIntrinsic::NumericThousandsSeparator) => -3,
        HirM12Callee::ExtIntrinsic(HirExtIntrinsic::MonetaryDecimalPoint) => -4,
        HirM12Callee::ExtIntrinsic(HirExtIntrinsic::MonetaryThousandsSeparator)
        | HirM12Callee::UserDefined { .. }
        | HirM12Callee::FunctionPointer { .. } => -5,
    }
}

/// Returns `true` when `expr` evaluates to a numeric value for intrinsic argument staging.
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
#[must_use]
pub(super) fn is_numeric_m12_expr(expr: &HirExpr) -> bool {
    matches!(
        expr,
        HirExpr::Neg(_)
            | HirExpr::Binary { .. }
            | HirExpr::LengthOf(_)
            | HirExpr::Const {
                value: coblang_hir::HirConstValue::Decimal { .. }
                    | coblang_hir::HirConstValue::Float(_)
                    | coblang_hir::HirConstValue::Figurative(coblang_hir::HirFigurative::Zero),
                ..
            }
    ) || matches!(
        expr,
        HirExpr::Place(pl)
            if matches!(pl.effective_ty.category(), DataCategory::Numeric | DataCategory::Index)
    ) || matches!(
        expr,
        HirExpr::M12Call(c)
            if matches!(c.return_ty.category(), DataCategory::Numeric | DataCategory::Index)
    ) || matches!(
        expr,
        HirExpr::M20(m)
            if matches!(
                m.as_ref(),
                coblang_hir::HirM20Expr::OoInlineInvoke(inv)
                    if matches!(inv.return_ty.category(), DataCategory::Numeric | DataCategory::Index)
            )
    )
}

/// Maps storage-backed `HirType` to the `cat_code` expected by `coblang_rt_m12_push_bytes_arg`.
///
/// # Arguments
///
/// * `ty` - Element [`HirType`].
#[must_use]
pub(super) fn bytes_cat_code(ty: &HirType) -> i32 {
    match ty {
        HirType::National { .. } | HirType::NationalEdited { .. } => 4,
        HirType::Utf8Chars { max_chars, .. } => {
            if let Ok(mc) = i32::try_from(*max_chars)
                && mc > 0
            {
                -mc
            } else {
                2
            }
        }
        HirType::Utf8 { .. } => 2,
        _ => 0,
    }
}

/// Infers `bytes_cat_code` for an arbitrary byte-producing `HirExpr`.
///
/// # Arguments
///
/// * `expr` - Byte-producing [`HirExpr`].
#[must_use]
pub(super) fn expr_bytes_cat_code(expr: &HirExpr) -> i32 {
    match expr {
        HirExpr::Place(pl) => bytes_cat_code(&pl.effective_ty),
        HirExpr::M12Call(c) => match c.return_ty {
            HirType::National { .. } | HirType::NationalEdited { .. } => 1,
            HirType::Utf8 { .. } | HirType::Utf8Chars { .. } => 2,
            _ => 0,
        },
        HirExpr::Const {
            value: coblang_hir::HirConstValue::NationalBytes(_),
            ..
        } => 1,
        _ => 0,
    }
}
