//! Milestone M20 (`XML GENERATE`/`PARSE`, `JSON GENERATE`/`PARSE`, `XML-*`/`JSON-*` special registers,
//! and Object-Oriented COBOL `CLASS-ID` / `INVOKE` / inline `::`) HIR-to-`cobol` MLIR lowering.

#![forbid(unsafe_code)]

/// Submodule `json_lowering` of `lower_m20`.
mod json_lowering;
/// Submodule `oo_lowering` of `lower_m20`.
mod oo_lowering;
/// Submodule `xml_lowering` of `lower_m20`.
mod xml_lowering;

use crate::lower_from_hir::{
    LoweredPlaceView, ModuleLowerState, ProgramLowerCtx, RefModBaseView, append_val,
    append_val_pair, emit_const_slice, emit_i32, emit_i64, emit_rt_call, emit_spec_slice,
    emit_storage_ptr, eval_expr_as_i64_ok, finish_ok, keep_ok, keep_unit,
    lower_move_source_args_ok, lower_place_refmod, lower_place_view_ok,
};
use crate::ops::{CobolStorageOp, CobolTrimOp, RtDispatchTarget, StorageKind};
use crate::storage_init::make_runtime_field_spec;
use coblang_common::Result;
use coblang_diag::SymbolInterner;
use coblang_dynload::{SymbolMangleStyle, mangle_program_symbol};
use coblang_hir::{
    HirClass, HirExpr, HirM12Arg, HirM12Callee, HirM12FunctionCall, HirM20Expr, HirM20Stmt,
    HirOoClassSpec, HirOoCompartment, HirOoInlineInvokeExpr, HirPlace, HirRelOp, HirStorageSection,
    HirType,
};
use coblang_intrinsics::IntrinsicId;
use coblang_rt_core::{TrimDirection, field_ops::RuntimeMoveSourceKind};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::IntegerAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

use self::json_lowering::eval_byte_slice_expr;
#[cfg(test)]
use self::json_lowering::{collect_odo_ids_rec, encode_schema_node};
use self::oo_lowering::{
    compute_oo_template_bytes, emit_oo_invoke_common, eval_obj_or_null_i64, is_obj_ref_expr,
    lower_oo_bind_self_storage, lower_oo_invoke_stmt,
};
use self::xml_lowering::{
    i64_binary_hir_type, lower_json_gen_stmt, lower_json_parse_stmt, lower_xml_gen_stmt,
    lower_xml_parse_stmt, m20_special_reg_id,
};

/// Guard global ensuring OO class & method registration executes once per module.
const OO_REG_GUARD_SYM: &str = "__coblang_m20_oo_guard";

/// Five-tuple `(kind_i32, data_ptr, data_len, spec_ptr, spec_len)` returned by move-source lowering.
pub(crate) type LoweredMoveSourceArgs<'ctx, 'b> = (
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
);

/// Intercepts M20 `XML-*` and `JSON-*` special registers inside `lower_place_view`.
///
/// # Arguments
/// * `place` - Candidate [`HirPlace`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
/// Returns [`coblang_common::CoblangError`] if runtime dispatch or `RefMod` lowering fails.
pub(crate) fn try_lower_m20_special_reg_view<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Option<LoweredPlaceView<'ctx, 'b>>> {
    let Some(item) = prog_ctx.prog.data_items.get(place.item.as_u32() as usize) else {
        return Ok(None);
    };
    if item.section != HirStorageSection::SpecialRegister {
        return Ok(None);
    }
    let Some(canon) = item
        .name
        .and_then(|s| state.interner.resolve_canonical(s).ok())
    else {
        return Ok(None);
    };
    let Some(reg_id) = m20_special_reg_id(canon) else {
        return Ok(None);
    };

    let rid_val = emit_i32(reg_id, block, prog_ctx, state, loc);
    let base_ptr = emit_rt_call(
        RtDispatchTarget::M20RegPtr,
        &[rid_val],
        block,
        prog_ctx,
        state,
        loc,
    );
    let base_len = emit_rt_call(
        RtDispatchTarget::M20RegLen,
        &[rid_val],
        block,
        prog_ctx,
        state,
        loc,
    );
    let (ptr, len_i64) = place.refmod.as_ref().map_or((base_ptr, base_len), |rm| {
        let base_view = RefModBaseView {
            ptr: base_ptr,
            byte_len: base_len,
        };
        keep_ok(
            lower_place_refmod(place, rm, &base_view, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        )
    });
    let spec = make_runtime_field_spec(place.effective_ty.clone(), prog_ctx.prog.formatting);
    finish_ok(
        Some(LoweredPlaceView {
            ptr,
            len_i64,
            spec,
            root_id: None,
        }),
        state,
    )
}

/// Lowers `FUNCTION LENGTH` / `BYTE-LENGTH` / `NUMVAL` / `NUMVAL-C` onto `DecimalEvalStack` when encountered as `CallFunction`.
///
/// # Arguments
/// * `fname` - Canonical uppercase function name.
/// * `args` - Call argument expressions.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
/// Returns [`coblang_common::CoblangError`] if operand lowering fails.
pub(crate) fn try_emit_m20_intrinsic_decimal<'ctx, 'b, 'e: 'b>(
    fname: &str,
    args: &[HirExpr],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<bool> {
    let Some(first) = args.first() else {
        return Ok(false);
    };
    match fname {
        "LENGTH" | "BYTE-LENGTH" => {
            let len_i64 = match first {
                HirExpr::Place(pl) => lower_place_view_ok(pl, block, prog_ctx, state).len_i64,
                other => lower_move_source_args_ok(other, block, prog_ctx, state, loc).2,
            };
            keep_unit(
                push_i64_to_decimal_stack(len_i64, block, prog_ctx, state, loc),
                state,
            );
            Ok(true)
        }
        "NUMVAL" | "NUMVAL-C" => {
            let (ptr, len_i64) = keep_ok(
                eval_byte_slice_expr(first, block, prog_ctx, state, loc),
                (prog_ctx.fallback_val, prog_ctx.fallback_val),
                state,
            );
            let mode = emit_i32(i32::from(fname == "NUMVAL-C"), block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::M20DecPushNumval,
                &[ptr, len_i64, mode],
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok(true)
        }
        _ => finish_ok(false, state),
    }
}

/// Lowers [`HirM12FunctionCall`] (`LENGTH`, `BYTE-LENGTH`, `NUMVAL`, `NUMVAL-C`) onto `DecimalEvalStack`.
///
/// # Arguments
///
/// * `call` - Lowered [`HirM12FunctionCall`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if argument view or decimal push emission fails.
pub(crate) fn try_emit_m12_call_decimal<'ctx, 'b, 'e: 'b>(
    call: &HirM12FunctionCall,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<bool> {
    let HirM12Callee::Intrinsic { abi_code } = call.callee else {
        return Ok(false);
    };
    let Ok(id) = IntrinsicId::from_abi_code(abi_code) else {
        return Ok(false);
    };
    let Some(first) = call.args.first() else {
        return Ok(false);
    };
    if call.args.len() > 1 {
        return Ok(false);
    }
    match id {
        IntrinsicId::Length | IntrinsicId::ByteLength => {
            let len_i64 = match first {
                HirM12Arg::RawStoragePlace(pl) => {
                    if id == IntrinsicId::Length {
                        match pl.effective_ty {
                            HirType::Utf8Chars { max_chars, .. } if pl.refmod.is_none() => {
                                emit_i64(i64::from(max_chars), block, prog_ctx, state, loc)
                            }
                            HirType::Utf8 { .. } | HirType::Utf8Chars { .. } => {
                                return Ok(false);
                            }
                            HirType::National { .. } | HirType::NationalEdited { .. } => {
                                let bl = crate::lower_from_hir::lower_place_view_allow_null_ok(
                                    pl, block, prog_ctx, state,
                                )
                                .len_i64;
                                let two = emit_i64(2, block, prog_ctx, state, loc);
                                append_val(block, arith::divui(bl, two, loc), prog_ctx.fallback_val)
                            }
                            _ => {
                                crate::lower_from_hir::lower_place_view_allow_null_ok(
                                    pl, block, prog_ctx, state,
                                )
                                .len_i64
                            }
                        }
                    } else {
                        crate::lower_from_hir::lower_place_view_allow_null_ok(
                            pl, block, prog_ctx, state,
                        )
                        .len_i64
                    }
                }
                HirM12Arg::Expr(HirExpr::LengthOf(pl)) => {
                    crate::lower_from_hir::lower_place_view_allow_null_ok(
                        pl, block, prog_ctx, state,
                    )
                    .len_i64
                }
                HirM12Arg::Expr(e) => lower_move_source_args_ok(e, block, prog_ctx, state, loc).2,
                HirM12Arg::OdoLengthProbe {
                    base_bytes,
                    odo_place,
                    elem_stride,
                } => {
                    let odo_v = eval_expr_as_i64_ok(
                        &HirExpr::Place(odo_place.clone()),
                        block,
                        prog_ctx,
                        state,
                    );
                    let stride_v = emit_i64(i64::from(*elem_stride), block, prog_ctx, state, loc);
                    let base_v = emit_i64(i64::from(*base_bytes), block, prog_ctx, state, loc);
                    let prod = append_val(
                        block,
                        arith::muli(odo_v, stride_v, loc),
                        prog_ctx.fallback_val,
                    );
                    append_val(block, arith::addi(base_v, prod, loc), prog_ctx.fallback_val)
                }
                _ => return Ok(false),
            };
            keep_unit(
                push_i64_to_decimal_stack(len_i64, block, prog_ctx, state, loc),
                state,
            );
            Ok(true)
        }
        _ => finish_ok(false, state),
    }
}

/// Lowers [`HirM12FunctionCall`] (`TRIM`) inside `lower_move_source_args` / `DISPLAY`.
///
/// # Arguments
///
/// * `call` - Lowered [`HirM12FunctionCall`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `cobol.trim` emission fails.
pub(crate) fn try_lower_m12_call_move_source<'ctx, 'b, 'e: 'b>(
    call: &HirM12FunctionCall,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Option<LoweredMoveSourceArgs<'ctx, 'b>>> {
    let HirM12Callee::Intrinsic { abi_code } = call.callee else {
        return Ok(None);
    };
    let Ok(IntrinsicId::Trim) = IntrinsicId::from_abi_code(abi_code) else {
        return Ok(None);
    };
    let Some(first) = call.args.first() else {
        return Ok(None);
    };
    let (s_ptr, s_len) = match first {
        HirM12Arg::Expr(e) => keep_ok(
            eval_byte_slice_expr(e, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        ),
        HirM12Arg::RawStoragePlace(pl) => {
            let pv = lower_place_view_ok(pl, block, prog_ctx, state);
            (pv.ptr, pv.len_i64)
        }
        _ => return Ok(None),
    };
    let dir = match call.args.get(1) {
        Some(HirM12Arg::Keyword(sym)) => {
            match state.interner.resolve_canonical(*sym).unwrap_or("BOTH") {
                "LEADING" => TrimDirection::Leading,
                "TRAILING" => TrimDirection::Trailing,
                _ => TrimDirection::Both,
            }
        }
        _ => TrimDirection::Both,
    };
    let trim_op = crate::ops::unwrap_built_op(
        CobolTrimOp {
            src_ptr: s_ptr,
            src_len: s_len,
            direction: dir,
        }
        .build(state.ctx, loc),
        loc,
    );
    let (t_ptr, t_len) = append_val_pair(block, trim_op, prog_ctx.fallback_val);
    let (empty_ptr, zero_i64) = emit_const_slice(&[], block, prog_ctx, state, loc);
    let k = emit_i32(
        RuntimeMoveSourceKind::AlphanumericLiteral.to_abi_code(),
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok(Some((k, t_ptr, t_len, empty_ptr, zero_i64)), state)
}

/// Emits `DISPLAY` staging for `HirM12FunctionCall` (`HEX-OF` or `TRIM`), returning `true` if handled.
///
/// # Arguments
///
/// * `call` - Lowered [`HirM12FunctionCall`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if staging runtime calls fail.
pub(crate) fn try_emit_m12_display_hex_or_trim<'ctx, 'b, 'e: 'b>(
    call: &HirM12FunctionCall,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<bool> {
    if let HirM12Callee::Intrinsic { abi_code } = call.callee
        && matches!(IntrinsicId::from_abi_code(abi_code), Ok(IntrinsicId::HexOf))
        && let Some(first) = call.args.first()
    {
        let (p, l) = match first {
            HirM12Arg::RawStoragePlace(pl) => {
                let pv = lower_place_view_ok(pl, block, prog_ctx, state);
                (pv.ptr, pv.len_i64)
            }
            HirM12Arg::Expr(e) => keep_ok(
                eval_byte_slice_expr(e, block, prog_ctx, state, loc),
                (prog_ctx.fallback_val, prog_ctx.fallback_val),
                state,
            ),
            _ => return Ok(false),
        };
        let _ignored = emit_rt_call(
            RtDispatchTarget::DispPushHex,
            &<[_; 2]>::from((p, l)),
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok(true);
    }
    if let Some((_, p, l, _, _)) = keep_ok(
        try_lower_m12_call_move_source(call, block, prog_ctx, state, loc),
        None,
        state,
    ) {
        let _ignored = emit_rt_call(
            RtDispatchTarget::DispPushRaw,
            &[p, l],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok(true);
    }
    finish_ok(false, state)
}

/// Pushes an `i64` SSA integer onto `DecimalEvalStack` via `@__coblang_idx_scratch`.
///
/// # Arguments
///
/// * `val_i64` - `i64` SSA value to push.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if emitting `DecPushField` fails.
pub(crate) fn push_i64_to_decimal_stack<'ctx, 'b, 'e: 'b>(
    val_i64: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let scratch_ptr =
        emit_storage_ptr(&prog_ctx.idx_scratch_sym, 0, 8, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        val_i64,
        scratch_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let spec = make_runtime_field_spec(i64_binary_hir_type(), prog_ctx.prog.formatting);
    let (sp_ptr, sp_len) = emit_spec_slice(&spec, block, prog_ctx, state, loc);
    let eight = emit_i64(8, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecPushField,
        &[scratch_ptr, eight, sp_ptr, sp_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Dispatches `HirStmt::M20` statements into `cobol` MLIR operations.
///
/// # Arguments
/// * `stmt` - Lowered [`HirM20Stmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
/// Returns [`coblang_common::CoblangError`] if MLIR emission fails.
pub(crate) fn lower_m20_stmt<'ctx, 'b, 'e: 'b>(
    stmt: &HirM20Stmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    match stmt {
        HirM20Stmt::XmlGenerate(spec) => lower_xml_gen_stmt(spec, block, prog_ctx, state),
        HirM20Stmt::XmlParse(spec) => lower_xml_parse_stmt(spec, block, prog_ctx, state),
        HirM20Stmt::JsonGenerate(spec) => lower_json_gen_stmt(spec, block, prog_ctx, state),
        HirM20Stmt::JsonParse(spec) => lower_json_parse_stmt(spec, block, prog_ctx, state),
        HirM20Stmt::OoInvoke(spec) => lower_oo_invoke_stmt(spec, block, prog_ctx, state),
        HirM20Stmt::OoBindSelfStorage { based_root, span } => {
            lower_oo_bind_self_storage(*based_root, *span, block, prog_ctx, state)
        }
        HirM20Stmt::OoSetRef(b) => {
            let (dst, src, span) = b.as_ref();
            let loc = state.loc_or_unknown(*span);
            let dv = lower_place_view_ok(dst, block, prog_ctx, state);
            let hv = keep_ok(
                eval_obj_or_null_i64(src, block, prog_ctx, state, loc),
                prog_ctx.fallback_val,
                state,
            );
            let _ignored = block.append_operation(llvm::store(
                state.ctx.raw(),
                hv,
                dv.ptr,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
            Ok(())
        }
        HirM20Stmt::DynTableInit(spec) => {
            crate::lower_cobol2014::lower_dyntbl_init_stmt(spec, block, prog_ctx, state)
        }
        HirM20Stmt::DynTableResize(spec) => {
            crate::lower_cobol2014::lower_dyntbl_resize_stmt(spec, block, prog_ctx, state)
        }
        HirM20Stmt::UnitRaisingContract(_) => finish_ok((), state),
        HirM20Stmt::TxEnrollScope(spec) => {
            crate::lower_cobol2023::lower_tx_enroll_scope_stmt(spec, block, prog_ctx, state)
        }
        HirM20Stmt::TxControl(spec) => {
            crate::lower_cobol2023::lower_tx_control_stmt(spec, block, prog_ctx, state)
        }
        HirM20Stmt::McsSend(spec) => {
            crate::lower_cobol2023::lower_mcs_send_stmt(spec, block, prog_ctx, state)
        }
        HirM20Stmt::McsReceive(spec) => {
            crate::lower_cobol2023::lower_mcs_receive_stmt(spec, block, prog_ctx, state)
        }
        HirM20Stmt::AsyncCall(spec) => {
            crate::lower_cobol2023::lower_async_call_stmt(spec, block, prog_ctx, state)
        }
        HirM20Stmt::AsyncPerform(spec) => {
            crate::lower_cobol2023::lower_async_perform_stmt(spec, block, prog_ctx, state)
        }
        HirM20Stmt::AsyncWait(spec) => {
            crate::lower_cobol2023::lower_async_wait_stmt(spec, block, prog_ctx, state)
        }
    }
}

/// Evaluates [`HirOoInlineInvokeExpr`] into a dedicated static return buffer `(ptr, len_i64, HirType)`.
///
/// # Arguments
///
/// * `inv` - Inline `::` invocation expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if scratch allocation or invocation fails.
pub(crate) fn eval_inline_invoke_to_buf<'ctx, 'b, 'e: 'b>(
    inv: &HirOoInlineInvokeExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>, HirType)> {
    let exact_sz = inv
        .return_ty
        .static_byte_size_for_target(state.pointer_width)
        .max(1);
    let alloc_sz = exact_sz.max(8);
    let sym = state.alloc_m20_scratch_global(alloc_sz, loc);
    let buf_ptr = emit_storage_ptr(&sym, 0, alloc_sz, block, prog_ctx, state, loc);
    let ret_len = emit_i64(i64::from(exact_sz), block, prog_ctx, state, loc);
    keep_unit(
        emit_oo_invoke_common(
            (&inv.receiver, &inv.method_name, &inv.args),
            Some((buf_ptr, ret_len)),
            block,
            prog_ctx,
            state,
            loc,
        ),
        state,
    );
    finish_ok((buf_ptr, ret_len, inv.return_ty.clone()), state)
}

/// Lowers [`HirM20Expr`] inside `lower_move_source_args`.
///
/// # Arguments
///
/// * `mexpr` - Lowered [`HirM20Expr`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if expression evaluation fails.
pub(crate) fn lower_m20_move_source<'ctx, 'b, 'e: 'b>(
    mexpr: &HirM20Expr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<LoweredMoveSourceArgs<'ctx, 'b>> {
    let (ptr, len_i64, ty) = match mexpr {
        HirM20Expr::OoSelf { .. } => {
            let h = emit_rt_call(
                RtDispatchTarget::M20OoSelfHandle,
                &[],
                block,
                prog_ctx,
                state,
                loc,
            );
            let ptr_sz = state.pointer_width.as_u32();
            let sym = state.alloc_m20_scratch_global(8, loc);
            let bp = emit_storage_ptr(&sym, 0, 8, block, prog_ctx, state, loc);
            let _ignored = block.append_operation(llvm::store(
                state.ctx.raw(),
                h,
                bp,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
            let len_v = emit_i64(i64::from(ptr_sz), block, prog_ctx, state, loc);
            (bp, len_v, HirType::ObjectRef { class_sym: None })
        }
        HirM20Expr::OoInlineInvoke(inv) => keep_ok(
            eval_inline_invoke_to_buf(inv, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val, HirType::Index),
            state,
        ),
        HirM20Expr::Bit(bit_expr) => keep_ok(
            crate::lower_bit::eval_bit_expr_to_packed_buf(
                bit_expr,
                bit_expr.bit_len(),
                block,
                prog_ctx,
                state,
                loc,
            ),
            (prog_ctx.fallback_val, prog_ctx.fallback_val, HirType::Index),
            state,
        ),
    };
    let spec = make_runtime_field_spec(ty, prog_ctx.prog.formatting);
    let (sp_ptr, sp_len) = emit_spec_slice(&spec, block, prog_ctx, state, loc);
    let kind = emit_i32(
        RuntimeMoveSourceKind::Field.to_abi_code(),
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((kind, ptr, len_i64, sp_ptr, sp_len), state)
}

/// Lowers [`HirM20Expr`] onto `DecimalEvalStack` inside `emit_decimal_expr`.
///
/// # Arguments
///
/// * `mexpr` - Lowered [`HirM20Expr`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if expression evaluation fails.
pub(crate) fn emit_m20_decimal_expr<'ctx, 'b, 'e: 'b>(
    mexpr: &HirM20Expr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    match mexpr {
        HirM20Expr::OoSelf { .. } => {
            let h = emit_rt_call(
                RtDispatchTarget::M20OoSelfHandle,
                &[],
                block,
                prog_ctx,
                state,
                loc,
            );
            push_i64_to_decimal_stack(h, block, prog_ctx, state, loc)
        }
        HirM20Expr::OoInlineInvoke(inv) => {
            let (ptr, len_i64, ty) = keep_ok(
                eval_inline_invoke_to_buf(inv, block, prog_ctx, state, loc),
                (prog_ctx.fallback_val, prog_ctx.fallback_val, HirType::Index),
                state,
            );
            let spec = make_runtime_field_spec(ty, prog_ctx.prog.formatting);
            let (sp_ptr, sp_len) = emit_spec_slice(&spec, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::DecPushField,
                &[ptr, len_i64, sp_ptr, sp_len],
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok(())
        }
        HirM20Expr::Bit(bit_expr) => {
            let (ptr, len_i64, ty) = keep_ok(
                crate::lower_bit::eval_bit_expr_to_packed_buf(
                    bit_expr,
                    bit_expr.bit_len(),
                    block,
                    prog_ctx,
                    state,
                    loc,
                ),
                (prog_ctx.fallback_val, prog_ctx.fallback_val, HirType::Index),
                state,
            );
            let spec = make_runtime_field_spec(ty, prog_ctx.prog.formatting);
            let (sp_ptr, sp_len) = emit_spec_slice(&spec, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::DecPushField,
                &[ptr, len_i64, sp_ptr, sp_len],
                block,
                prog_ctx,
                state,
                loc,
            );
            finish_ok((), state)
        }
    }
}

/// Lowers [`HirM20Expr`] inside `emit_display_operand`.
///
/// # Arguments
///
/// * `mexpr` - Lowered [`HirM20Expr`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if expression evaluation fails.
pub(crate) fn emit_m20_display_operand<'ctx, 'b, 'e: 'b>(
    mexpr: &HirM20Expr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (_, ptr, len_i64, sp_ptr, sp_len) = keep_ok(
        lower_m20_move_source(mexpr, block, prog_ctx, state, loc),
        (
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
        ),
        state,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::DispPushField,
        &[ptr, len_i64, sp_ptr, sp_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Prepared registration entry for one OO class and its compiled method logical names.
pub(crate) struct PreparedOoClassReg {
    /// Class runtime metadata.
    pub spec: HirOoClassSpec,
    /// Initial instance template bytes.
    pub init_bytes: Vec<u8>,
    /// `(compartment_code, method_name, logical_entry_name)` triples.
    pub methods: Vec<(i32, String, String)>,
}

/// Prepares `PreparedOoClassReg` records and logical method names for all `HirClass` units in `classes`.
///
/// # Arguments
///
/// * `classes` - Lowered [`HirClass`] units in the compilation group.
/// * `source_map` - Source map for diagnostics.
/// * `interner` - Symbol interner.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if computing initial template bytes fails.
pub(crate) fn prepare_oo_class_registrations(
    classes: &[HirClass],
    source_map: &coblang_diag::SourceMap,
    interner: &SymbolInterner,
) -> Result<Vec<PreparedOoClassReg>> {
    let mut out = Vec::with_capacity(classes.len());
    for (cls_idx, cls) in classes.iter().enumerate() {
        let Some(spec) = &cls.oo_spec else {
            continue;
        };
        let init_bytes = compute_oo_template_bytes(spec, cls.span, source_map, interner)?;
        let mut methods = Vec::with_capacity(spec.method_specs.len());
        for ms in &spec.method_specs {
            let comp = match ms.compartment {
                HirOoCompartment::Factory => 0,
                HirOoCompartment::Object => 1,
            };
            let logical = format!("__OO_M_{cls_idx}_{}", ms.method_index);
            let canon = mangle_program_symbol(&logical, SymbolMangleStyle::CobolCanonical);
            let addr_sym = format!("__func_addr:{canon}");
            methods.push((comp, ms.method_name.clone(), addr_sym));
        }
        out.push(PreparedOoClassReg {
            spec: spec.clone(),
            init_bytes,
            methods,
        });
    }
    Ok(out)
}

/// Lowers `OBJECT REFERENCE` / `SELF` / `NULL` relational comparisons (`lhs <op> rhs`) into `i1`.
///
/// # Arguments
///
/// * `op` - Relational operator.
/// * `lhs` - Left operand expression.
/// * `rhs` - Right operand expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if handle evaluation fails.
pub(crate) fn try_lower_object_ref_compare<'ctx, 'b, 'e: 'b>(
    op: HirRelOp,
    lhs: &HirExpr,
    rhs: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Option<Value<'ctx, 'b>>> {
    if !is_obj_ref_expr(lhs) && !is_obj_ref_expr(rhs) {
        return Ok(None);
    }
    let lv = keep_ok(
        eval_obj_or_null_i64(lhs, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let rv = keep_ok(
        eval_obj_or_null_i64(rhs, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let pred = match op {
        HirRelOp::Eq => CmpiPredicate::Eq,
        HirRelOp::Ne => CmpiPredicate::Ne,
        HirRelOp::Lt => CmpiPredicate::Slt,
        HirRelOp::Le => CmpiPredicate::Sle,
        HirRelOp::Gt => CmpiPredicate::Sgt,
        HirRelOp::Ge => CmpiPredicate::Sge,
    };
    finish_ok(
        Some(append_val(
            block,
            arith::cmpi(state.ctx.raw(), pred, lv, rv, loc),
            prog_ctx.fallback_val,
        )),
        state,
    )
}

/// Emits the `@__coblang_m20_oo_guard` global when `oo_regs` is non-empty.
///
/// # Arguments
///
/// * `oo_regs` - Prepared OO class registration descriptors.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `cobol.storage` op creation fails.
pub(crate) fn emit_oo_guard_global(
    oo_regs: &[PreparedOoClassReg],
    state: &ModuleLowerState<'_, '_>,
) -> Result<()> {
    _ = oo_regs;
    let op = crate::ops::unwrap_built_op(
        CobolStorageOp {
            sym_name: OO_REG_GUARD_SYM,
            storage_kind: StorageKind::Working,
            byte_size: 1,
            alignment: 1,
            init_bytes: &[0],
        }
        .build(state.ctx, state.ctx.unknown_location()),
        state.ctx.unknown_location(),
    );
    let _ignored = state.module.body().append_operation(op);
    finish_ok((), state)
}

/// Emits one-time startup registration of all OO classes and methods at `ProgramEntry`.
///
/// # Arguments
///
/// * `oo_regs` - Prepared OO class registration descriptors.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if emitting registration calls fails.
pub(crate) fn emit_m20_oo_startup<'ctx, 'b, 'e: 'b>(
    oo_regs: &[PreparedOoClassReg],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if oo_regs.is_empty() {
        return Ok(());
    }
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let g_ptr = emit_storage_ptr(OO_REG_GUARD_SYM, 0, 1, block, prog_ctx, state, loc);
    let flag = append_val(
        block,
        llvm::load(raw, g_ptr, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let zero_8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    let need_init = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, flag, zero_8, loc),
        prog_ctx.fallback_val,
    );

    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    let one_8 = append_val(
        &then_blk,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 1).into(), loc),
        prog_ctx.fallback_val,
    );
    let _ignored = then_blk.append_operation(llvm::store(
        raw,
        one_8,
        g_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));

    for reg in oo_regs {
        let (c_ptr, c_len) = emit_const_slice(
            reg.spec.external_name.as_bytes(),
            &then_blk,
            prog_ctx,
            state,
            loc,
        );
        let parents_joined = reg.spec.parent_externals.join("\0");
        let (p_ptr, p_len) =
            emit_const_slice(parents_joined.as_bytes(), &then_blk, prog_ctx, state, loc);
        let (i_ptr, i_len) = emit_const_slice(&reg.init_bytes, &then_blk, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M20OoRegClass,
            &[c_ptr, c_len, p_ptr, p_len, i_ptr, i_len],
            &then_blk,
            prog_ctx,
            state,
            loc,
        );
        for (comp, mname, addr_sym) in &reg.methods {
            let fn_ptr = emit_storage_ptr(addr_sym, 0, 1, &then_blk, prog_ctx, state, loc);
            let comp_v = emit_i32(*comp, &then_blk, prog_ctx, state, loc);
            let (m_ptr, m_len) =
                emit_const_slice(mname.as_bytes(), &then_blk, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::M20OoRegMethod,
                &[c_ptr, c_len, comp_v, m_ptr, m_len, fn_ptr],
                &then_blk,
                prog_ctx,
                state,
                loc,
            );
        }
    }
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));
    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(need_init, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}

/// Unit tests for `lower_m20`.
#[cfg(test)]
mod tests;
