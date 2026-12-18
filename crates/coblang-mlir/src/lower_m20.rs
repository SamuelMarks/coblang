//! Milestone M20 (`XML GENERATE`/`PARSE`, `JSON GENERATE`/`PARSE`, `XML-*`/`JSON-*` special registers,
//! and Object-Oriented COBOL `CLASS-ID` / `INVOKE` / inline `::`) HIR-to-`cobol` MLIR lowering.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;

use coblang_common::{DataItemId, DigitCount, LevelNumber, Result, ScaleFactor, SourceSpan};
use coblang_diag::SymbolInterner;
use coblang_dynload::{SymbolMangleStyle, mangle_program_symbol};
use coblang_hir::{
    BinaryEndianness, HirCallArg, HirClass, HirConstValue, HirDataItem, HirDecimalCommaMode,
    HirExpr, HirFigurative, HirGenericSuppressRule, HirJsonDetailMode, HirJsonGenerateStmt,
    HirJsonParseStmt, HirM12Arg, HirM12Callee, HirM12FunctionCall, HirM20Expr, HirM20Stmt,
    HirMarkupNameOverride, HirOoClassSpec, HirOoCompartment, HirOoInlineInvokeExpr,
    HirOoInvokeStmt, HirOoReceiver, HirPlace, HirProgram, HirRelOp, HirStmt, HirStorageSection,
    HirType, HirXmlAttrMode, HirXmlDeclMode, HirXmlGenerateStmt, HirXmlNodeType, HirXmlParseStmt,
    HirXmlStreamMode, HirXmlValidationSource, JustifiedSpec, Signedness, TruncationPolicy,
};
use coblang_intrinsics::IntrinsicId;
use coblang_rt_core::{
    TrimDirection, desc_codec::encode_field_spec, field_ops::RuntimeMoveSourceKind,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::IntegerAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

use crate::lower_from_hir::{
    LoweredPlaceView, ModuleLowerState, ProgramLowerCtx, RefModBaseView, append_val,
    append_val_pair, emit_const_slice, emit_i32, emit_i64, emit_rt_call, emit_spec_slice,
    emit_storage_ptr, eval_expr_as_i64, eval_expr_as_i64_ok, finish_ok, keep_ok, keep_unit,
    lower_move_source_args_ok, lower_place_refmod, lower_place_view, lower_place_view_ok,
    lower_stmt_ok,
};
use crate::lower_m14::emit_null_ptr;
use crate::ops::{
    CobolLoopOp, CobolPerformRangeOp, CobolStorageOp, CobolTrimOp, CobolYieldOp, RtDispatchTarget,
    StorageKind,
};
use crate::storage_init::{RootInitStrategy, build_program_storage_plan, make_runtime_field_spec};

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

/// Resolves canonical M20 special register names to `coblang_rt_m20_reg_*` IDs (`0..=10`).
///
/// # Arguments
///
/// * `canon_name` - Uppercase canonical special register name.
fn m20_special_reg_id(canon_name: &str) -> Option<i32> {
    match canon_name {
        "XML-CODE" => Some(0),
        "XML-INFORMATION" => Some(1),
        "XML-EVENT" => Some(2),
        "XML-TEXT" => Some(3),
        "XML-NTEXT" => Some(4),
        "XML-NAMESPACE" => Some(5),
        "XML-NNAMESPACE" => Some(6),
        "XML-NAMESPACE-PREFIX" => Some(7),
        "XML-NNAMESPACE-PREFIX" => Some(8),
        "JSON-CODE" => Some(9),
        "JSON-STATUS" => Some(10),
        "EXCEPTION-OBJECT" => Some(11),
        "MCS-STATUS" => Some(12),
        _ => None,
    }
}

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

/// Constructs an 8-byte signed native `BinaryInt` [`HirType`].
fn i64_binary_hir_type() -> HirType {
    HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    }
}

/// Dispatches [`HirStmt::M20`] statements into `cobol` MLIR operations.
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

/// Lowers `HirM20Stmt::XmlGenerate`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirXmlGenerateStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR emission fails.
fn lower_xml_gen_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirXmlGenerateStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let dst_view = lower_place_view_ok(&spec.destination, block, prog_ctx, state);
    let src_view = lower_place_view(&spec.source, block, prog_ctx, state)?;

    let (ns_ptr, ns_len) = keep_ok(
        eval_opt_slice_expr(spec.namespace.as_ref(), block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let (pfx_ptr, pfx_len) = keep_ok(
        eval_opt_slice_expr(spec.namespace_prefix.as_ref(), block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::M20SetNs,
        &[ns_ptr, ns_len, pfx_ptr, pfx_len],
        block,
        prog_ctx,
        state,
        loc,
    );

    keep_unit(
        emit_optional_count_staging(spec.count_in.as_ref(), block, prog_ctx, state, loc),
        state,
    );
    keep_unit(
        emit_subtree_odo_pushes(spec.source.item, block, prog_ctx, state, loc),
        state,
    );

    let plan_bytes = encode_xml_gen_plan(spec, prog_ctx.prog, state.interner);
    let (plan_ptr, plan_len) = emit_const_slice(&plan_bytes, block, prog_ctx, state, loc);
    let exc = emit_rt_call(
        RtDispatchTarget::M20XmlGen,
        &[
            dst_view.ptr,
            dst_view.len_i64,
            src_view.ptr,
            plan_ptr,
            plan_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    emit_m20_exception_branch(
        exc,
        &spec.on_exception,
        &spec.not_on_exception,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Lowers `HirM20Stmt::JsonGenerate`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirJsonGenerateStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR emission fails.
fn lower_json_gen_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirJsonGenerateStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let dst_view = lower_place_view_ok(&spec.destination, block, prog_ctx, state);
    let src_view = lower_place_view_ok(&spec.source, block, prog_ctx, state);

    keep_unit(
        emit_optional_count_staging(spec.count_in.as_ref(), block, prog_ctx, state, loc),
        state,
    );
    keep_unit(
        emit_subtree_odo_pushes(spec.source.item, block, prog_ctx, state, loc),
        state,
    );

    let plan_bytes = encode_json_gen_plan(spec, prog_ctx.prog, state.interner);
    let (plan_ptr, plan_len) = emit_const_slice(&plan_bytes, block, prog_ctx, state, loc);
    let exc = emit_rt_call(
        RtDispatchTarget::M20JsonGen,
        &[
            dst_view.ptr,
            dst_view.len_i64,
            src_view.ptr,
            plan_ptr,
            plan_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    emit_m20_exception_branch(
        exc,
        &spec.on_exception,
        &spec.not_on_exception,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Lowers `HirM20Stmt::JsonParse`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirJsonParseStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR emission fails.
fn lower_json_parse_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirJsonParseStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let (src_ptr, src_len) = keep_ok(
        eval_byte_slice_expr(&spec.source, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let dst_view = lower_place_view_ok(&spec.destination, block, prog_ctx, state);
    keep_unit(
        emit_subtree_odo_pushes(spec.destination.item, block, prog_ctx, state, loc),
        state,
    );

    let plan_bytes = encode_json_parse_plan(spec, prog_ctx.prog, state.interner);
    let (plan_ptr, plan_len) = emit_const_slice(&plan_bytes, block, prog_ctx, state, loc);
    let exc = emit_rt_call(
        RtDispatchTarget::M20JsonParse,
        &[src_ptr, src_len, dst_view.ptr, plan_ptr, plan_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    emit_m20_exception_branch(
        exc,
        &spec.on_exception,
        &spec.not_on_exception,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Builds the loop condition `Region` polling `M20XmlParseNext` for `XML PARSE`.
///
/// # Arguments
///
/// * `sid` - Active XML parser session ID SSA value.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn build_xml_parse_cond_region<'ctx, 'b, 'e: 'b>(
    sid: Value<'ctx, 'b>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Region<'ctx> {
    let cond_region = Region::new();
    let cond_blk = cond_region.append_block(Block::new(&[]));
    let ready = emit_rt_call(
        RtDispatchTarget::M20XmlParseNext,
        &[sid],
        &cond_blk,
        prog_ctx,
        state,
        loc,
    );
    let zero_32 = emit_i32(0, &cond_blk, prog_ctx, state, loc);
    let done_cmp = append_val(
        &cond_blk,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, ready, zero_32, loc),
        prog_ctx.fallback_val,
    );
    let _ignored = cond_blk.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp {
            value: Some(done_cmp),
        }
        .build(state.ctx, loc),
        loc,
    ));
    cond_region
}

/// Lowers `HirM20Stmt::XmlParse` with streaming push-parser continuation (`END-OF-INPUT` + `XML-CODE = 1`).
///
/// # Arguments
///
/// * `spec` - Lowered [`HirXmlParseStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR emission fails.
fn lower_xml_parse_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirXmlParseStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let (fname, line_no) = keep_ok(
        resolve_file_and_line(spec.span, state),
        (String::new(), 0),
        state,
    );
    let (f_ptr, f_len) = emit_const_slice(fname.as_bytes(), block, prog_ctx, state, loc);
    let line_val = emit_i32(line_no, block, prog_ctx, state, loc);
    let mode_val = emit_i32(
        match spec.stream_mode {
            HirXmlStreamMode::Xmlss => 0,
            HirXmlStreamMode::Compat => 1,
        },
        block,
        prog_ctx,
        state,
        loc,
    );
    let sid = emit_rt_call(
        RtDispatchTarget::M20XmlParseBegin,
        &[f_ptr, f_len, line_val, mode_val],
        block,
        prog_ctx,
        state,
        loc,
    );
    if spec.encoding_ccsid.is_some() || spec.validating_schema.is_some() {
        keep_unit(
            emit_xml_parse_validated_config(spec, sid, block, prog_ctx, state, loc),
            state,
        );
    }
    let (init_ptr, init_len) = keep_ok(
        eval_byte_slice_expr(&spec.source, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::M20XmlParseFeed,
        &[sid, init_ptr, init_len],
        block,
        prog_ctx,
        state,
        loc,
    );

    let cond_region = build_xml_parse_cond_region(sid, prog_ctx, state, loc);

    let body_region = keep_ok(
        build_xml_parse_body_region(spec, sid, prog_ctx, state, loc),
        Region::new(),
        state,
    );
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

    let exc = emit_rt_call(
        RtDispatchTarget::M20XmlParseEnd,
        &[sid],
        block,
        prog_ctx,
        state,
        loc,
    );
    emit_m20_exception_branch(
        exc,
        &spec.on_exception,
        &spec.not_on_exception,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Builds the loop body region performing `PROCESSING PROCEDURE` and feeding continuation chunks.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirXmlParseStmt`].
/// * `sid` - Active XML parser session handle SSA value.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
fn build_xml_parse_body_region<'ctx, 'b, 'e: 'b>(
    spec: &HirXmlParseStmt,
    sid: Value<'ctx, 'b>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Region<'ctx>> {
    let body_region = Region::new();
    let body_blk = body_region.append_block(Block::new(&[]));
    let pr_op = crate::ops::unwrap_built_op(
        CobolPerformRangeOp {
            start_proc: spec.proc_start.as_u32(),
            end_proc: spec.proc_end.as_u32(),
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = body_blk.append_operation(pr_op);
    let post = emit_rt_call(
        RtDispatchTarget::M20XmlParseAfter,
        &[sid],
        &body_blk,
        prog_ctx,
        state,
        loc,
    );
    let two_32 = emit_i32(2, &body_blk, prog_ctx, state, loc);
    let need_more = append_val(
        &body_blk,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, post, two_32, loc),
        prog_ctx.fallback_val,
    );
    let feed_then = Region::new();
    let feed_blk = feed_then.append_block(Block::new(&[]));
    let (next_ptr, next_len) = keep_ok(
        eval_byte_slice_expr(&spec.source, &feed_blk, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::M20XmlParseFeed,
        &[sid, next_ptr, next_len],
        &feed_blk,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = feed_blk.append_operation(scf::r#yield(&[], loc));
    let feed_else = Region::new();
    let else_blk = feed_else.append_block(Block::new(&[]));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = body_blk.append_operation(scf::r#if(need_more, &[], feed_then, feed_else, loc));
    let _ignored = body_blk.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp { value: None }.build(state.ctx, loc),
        loc,
    ));
    finish_ok(body_region, state)
}

/// Emits `@coblang_rt_xml_parse_validated` configuring `WITH ENCODING` and `VALIDATING WITH` on `sid`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirXmlParseStmt`].
/// * `sid` - Active XML parser session handle SSA value.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if operand evaluation or dispatch emission fails.
fn emit_xml_parse_validated_config<'ctx, 'b, 'e: 'b>(
    spec: &HirXmlParseStmt,
    sid: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let ccsid_i32 = if let Some(enc) = &spec.encoding_ccsid {
        let v64 = eval_expr_as_i64_ok(enc, block, prog_ctx, state);
        let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
        append_val(
            block,
            arith::trunci(v64, i32_ty, loc),
            prog_ctx.fallback_val,
        )
    } else {
        emit_i32(0, block, prog_ctx, state, loc)
    };
    let (kind_i32, sch_ptr, sch_len) = match &spec.validating_schema {
        None => (
            emit_i32(0, block, prog_ctx, state, loc),
            emit_null_ptr(block, prog_ctx, state, loc),
            emit_i64(0, block, prog_ctx, state, loc),
        ),
        Some(HirXmlValidationSource::InMemoryBuffer(expr)) => {
            let (p, l) = keep_ok(
                eval_byte_slice_expr(expr, block, prog_ctx, state, loc),
                (prog_ctx.fallback_val, prog_ctx.fallback_val),
                state,
            );
            (emit_i32(1, block, prog_ctx, state, loc), p, l)
        }
        Some(HirXmlValidationSource::ExternalFile(sym)) => {
            let raw = state.interner.resolve_original(*sym).unwrap_or("");
            let (p, l) = emit_const_slice(raw.as_bytes(), block, prog_ctx, state, loc);
            (emit_i32(2, block, prog_ctx, state, loc), p, l)
        }
        Some(HirXmlValidationSource::ExternalFilePath(expr)) => {
            let (p, l) = keep_ok(
                eval_byte_slice_expr(expr, block, prog_ctx, state, loc),
                (prog_ctx.fallback_val, prog_ctx.fallback_val),
                state,
            );
            (emit_i32(2, block, prog_ctx, state, loc), p, l)
        }
    };
    let _ignored = emit_rt_call(
        RtDispatchTarget::M20XmlParseValidated,
        &[sid, ccsid_i32, kind_i32, sch_ptr, sch_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Resolves `(display_filename, 1-based_line)` from `span` for runtime XML warnings.
///
/// # Arguments
///
/// * `span` - Statement source span.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `span` cannot be resolved in `state.source_map`.
fn resolve_file_and_line(
    span: SourceSpan,
    state: &ModuleLowerState<'_, '_>,
) -> Result<(String, i32)> {
    let (file_path, raw_line) =
        crate::lower_from_hir::resolve_span_or_unknown(span, state.source_map);
    let fname = std::path::Path::new(&file_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&file_path)
        .to_owned();
    let line = i32::try_from(raw_line).unwrap_or(1);
    finish_ok((fname, line), state)
}

/// Emits `scf.if (exc != 0)` for `ON EXCEPTION` / `NOT ON EXCEPTION` handlers.
///
/// # Arguments
///
/// * `exc_i32` - Runtime exception status (`0` = success).
/// * `on_exc` - `ON EXCEPTION` handler statements.
/// * `not_on_exc` - `NOT ON EXCEPTION` handler statements.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if lowering handler statements fails.
fn emit_m20_exception_branch<'ctx, 'b, 'e: 'b>(
    exc_i32: Value<'ctx, 'b>,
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
    let zero_32 = emit_i32(0, block, prog_ctx, state, loc);
    let is_exc = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, exc_i32, zero_32, loc),
        prog_ctx.fallback_val,
    );
    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    for st in on_exc {
        lower_stmt_ok(st, &then_blk, prog_ctx, state);
    }
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    for st in not_on_exc {
        lower_stmt_ok(st, &else_blk, prog_ctx, state);
    }
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    state.last_emitted_stmt_trace = None;
    let _ignored = block.append_operation(scf::r#if(is_exc, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}

/// Evaluates an expression as `(ptr, byte_len_i64)` in memory.
///
/// # Arguments
///
/// * `expr` - HIR expression to materialize as a byte slice.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if expression lowering fails.
fn eval_byte_slice_expr<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    match expr {
        HirExpr::Place(pl) => {
            let pv = lower_place_view_ok(pl, block, prog_ctx, state);
            Ok((pv.ptr, pv.len_i64))
        }
        HirExpr::Const {
            value: HirConstValue::Bytes(b),
            ..
        } => Ok(emit_const_slice(b, block, prog_ctx, state, loc)),
        other => {
            let (_, ptr, len, _, _) = lower_move_source_args_ok(other, block, prog_ctx, state, loc);
            finish_ok((ptr, len), state)
        }
    }
}

/// Evaluates an `Option<&HirExpr>` into `(ptr, len)` where `None` yields `(null, -1)`.
///
/// # Arguments
///
/// * `opt` - Optional HIR expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if expression lowering fails.
fn eval_opt_slice_expr<'ctx, 'b, 'e: 'b>(
    opt: Option<&HirExpr>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    if let Some(e) = opt {
        eval_byte_slice_expr(e, block, prog_ctx, state, loc)
    } else {
        let null_p = emit_null_ptr(block, prog_ctx, state, loc);
        let neg1 = emit_i64(-1, block, prog_ctx, state, loc);
        finish_ok((null_p, neg1), state)
    }
}

/// Stages optional `COUNT IN` target via `M20SetCountDst`.
///
/// # Arguments
///
/// * `count_in` - Optional `COUNT IN` target place.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if place or runtime call emission fails.
fn emit_optional_count_staging<'ctx, 'b, 'e: 'b>(
    count_in: Option<&HirPlace>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if let Some(cnt_pl) = count_in {
        let cv = lower_place_view_ok(cnt_pl, block, prog_ctx, state);
        let (sp_ptr, sp_len) = emit_spec_slice(&cv.spec, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M20SetCountDst,
            &[cv.ptr, cv.len_i64, sp_ptr, sp_len],
            block,
            prog_ctx,
            state,
            loc,
        );
    } else {
        let null_p = emit_null_ptr(block, prog_ctx, state, loc);
        let z = emit_i64(0, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M20SetCountDst,
            &[null_p, z, null_p, z],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Evaluates and pushes all dynamic ODO counts referenced under `root_item` via `M20PushOdo`.
///
/// # Arguments
///
/// * `root_item` - Root group/record [`DataItemId`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if evaluating an ODO count expression fails.
fn emit_subtree_odo_pushes<'ctx, 'b, 'e: 'b>(
    root_item: DataItemId,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let mut odo_ids = BTreeSet::new();
    collect_odo_ids_rec(root_item, prog_ctx.prog, &mut odo_ids);
    for oid in odo_ids {
        let Some(odo_item) = prog_ctx.prog.data_items.get(oid.as_u32() as usize) else {
            continue;
        };
        let odo_pl = HirPlace {
            item: oid,
            subscripts: Vec::new(),
            refmod: None,
            static_offset: odo_item.byte_offset,
            effective_ty: odo_item.ty.clone(),
            check_mask: coblang_hir::ExceptionCheckMask::NONE,
            span: odo_item.span,
        };
        let cnt_val = eval_expr_as_i64_ok(&HirExpr::Place(odo_pl), block, prog_ctx, state);
        let id_i32 = emit_i32(
            i32::try_from(oid.as_u32()).unwrap_or(0),
            block,
            prog_ctx,
            state,
            loc,
        );
        let _ignored = emit_rt_call(
            RtDispatchTarget::M20PushOdo,
            &[id_i32, cnt_val],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Collects `DataItemId`s referenced by dynamic `OCCURS DEPENDING ON` dimensions under `item_id`.
///
/// # Arguments
///
/// * `item_id` - Subtree root [`DataItemId`].
/// * `prog` - Enclosing [`HirProgram`].
/// * `out` - Output set of ODO target item IDs.
fn collect_odo_ids_rec(item_id: DataItemId, prog: &HirProgram, out: &mut BTreeSet<DataItemId>) {
    let Some(item) = prog.data_items.get(item_id.as_u32() as usize) else {
        return;
    };
    for dim in &item.dimensions {
        if let Some(dep) = dim.depending_on {
            let _ignored = out.insert(dep);
        }
    }
    for child in &prog.data_items {
        if child.parent == Some(item_id) {
            collect_odo_ids_rec(child.id, prog, out);
        }
    }
}

/// Encodes binary plan for `XML GENERATE`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirXmlGenerateStmt`].
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner for original field names.
fn encode_xml_gen_plan(
    spec: &HirXmlGenerateStmt,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut flags = 0_u8;
    if spec.xml_decl == HirXmlDeclMode::Include {
        flags |= 1;
    }
    if spec.attr_mode == HirXmlAttrMode::WithAttributes {
        flags |= 2;
    }
    if spec.dpc_comma == HirDecimalCommaMode::Comma {
        flags |= 4;
    }
    out.push(flags);
    let src_total = prog
        .data_items
        .get(spec.source.item.as_u32() as usize)
        .map_or(1, |i| i.total_byte_size.max(1));
    push_u32(&mut out, src_total);
    encode_common_gen_rules(
        &spec.name_overrides,
        &spec.field_suppress,
        &spec.generic_suppress,
        &mut out,
    );
    push_u32(
        &mut out,
        u32::try_from(spec.type_overrides.len()).unwrap_or(0),
    );
    for &(fid, nt) in &spec.type_overrides {
        push_u32(&mut out, fid.as_u32());
        out.push(match nt {
            HirXmlNodeType::Attribute => 0,
            HirXmlNodeType::Element => 1,
            HirXmlNodeType::Content => 2,
        });
    }
    encode_schema_node(spec.source.item, 0, 0, true, prog, interner, &mut out);
    out
}

/// Encodes binary plan for `JSON GENERATE`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirJsonGenerateStmt`].
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner for original field names.
fn encode_json_gen_plan(
    spec: &HirJsonGenerateStmt,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(u8::from(spec.dpc_comma == HirDecimalCommaMode::Comma));
    let src_total = prog
        .data_items
        .get(spec.source.item.as_u32() as usize)
        .map_or(1, |i| i.total_byte_size.max(1));
    push_u32(&mut out, src_total);
    encode_common_gen_rules(
        &spec.name_overrides,
        &spec.field_suppress,
        &spec.generic_suppress,
        &mut out,
    );
    push_u32(&mut out, u32::try_from(spec.bool_fields.len()).unwrap_or(0));
    for (fid, lit) in &spec.bool_fields {
        push_u32(&mut out, fid.as_u32());
        push_str16(&mut out, lit);
    }
    encode_schema_node(spec.source.item, 0, 0, true, prog, interner, &mut out);
    out
}

/// Encodes binary plan for `JSON PARSE`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirJsonParseStmt`].
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner for original field names.
fn encode_json_parse_plan(
    spec: &HirJsonParseStmt,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(u8::from(spec.detail == HirJsonDetailMode::WithDetail));
    let dst_total = prog
        .data_items
        .get(spec.destination.item.as_u32() as usize)
        .map_or(1, |i| i.total_byte_size.max(1));
    push_u32(&mut out, dst_total);

    push_u32(
        &mut out,
        u32::try_from(spec.name_overrides.len()).unwrap_or(0),
    );
    for (fid, ov) in &spec.name_overrides {
        push_str16(&mut out, &item_orig_name(*fid, prog, interner));
        match ov {
            HirMarkupNameOverride::Omitted => {
                out.push(0);
                push_str16(&mut out, "");
            }
            HirMarkupNameOverride::Rename(s) => {
                out.push(1);
                push_str16(&mut out, s);
            }
        }
    }
    push_u32(
        &mut out,
        u32::try_from(spec.suppressed_fields.len()).unwrap_or(0),
    );
    for &fid in &spec.suppressed_fields {
        push_str16(&mut out, &item_orig_name(fid, prog, interner));
    }
    push_u32(&mut out, u32::try_from(spec.bool_fields.len()).unwrap_or(0));
    for (fid, t_lit, f_lit) in &spec.bool_fields {
        push_str16(&mut out, &item_orig_name(*fid, prog, interner));
        push_str16(&mut out, t_lit);
        push_str16(&mut out, f_lit);
    }
    encode_schema_node(spec.destination.item, 0, 0, true, prog, interner, &mut out);
    out
}

/// Encodes shared `(name_overrides, field_suppress, generic_suppress)` sections.
///
/// # Arguments
///
/// * `name_overrides` - Per-field rename or `OMITTED` tag rules.
/// * `field_suppress` - Per-field conditional suppression masks.
/// * `generic_suppress` - Category-wide generic `SUPPRESS` rules.
/// * `out` - Output binary plan buffer.
fn encode_common_gen_rules(
    name_overrides: &[(DataItemId, HirMarkupNameOverride)],
    field_suppress: &[(DataItemId, u8)],
    generic_suppress: &[HirGenericSuppressRule],
    out: &mut Vec<u8>,
) {
    push_u32(out, u32::try_from(name_overrides.len()).unwrap_or(0));
    for (fid, ov) in name_overrides {
        push_u32(out, fid.as_u32());
        match ov {
            HirMarkupNameOverride::Omitted => {
                out.push(0);
                push_str16(out, "");
            }
            HirMarkupNameOverride::Rename(s) => {
                out.push(1);
                push_str16(out, s);
            }
        }
    }
    push_u32(out, u32::try_from(field_suppress.len()).unwrap_or(0));
    for &(fid, mask) in field_suppress {
        push_u32(out, fid.as_u32());
        out.push(mask);
    }
    push_u32(out, u32::try_from(generic_suppress.len()).unwrap_or(0));
    for g in generic_suppress {
        out.push(g.category_code);
        out.push(g.placement_code);
        out.push(g.cond_mask);
    }
}

/// Encodes a recursive `SchemaNode` for `item_id` into `out`.
///
/// # Arguments
///
/// * `item_id` - Current [`DataItemId`].
/// * `parent_abs_off` - Enclosing parent item's absolute byte offset.
/// * `parent_dims_len` - Number of `OCCURS` dimensions inherited from ancestors.
/// * `is_root` - `true` when `item_id` is the root operand of `XML`/`JSON`.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
/// * `out` - Output binary plan buffer.
fn encode_schema_node(
    item_id: DataItemId,
    parent_abs_off: u32,
    parent_dims_len: usize,
    is_root: bool,
    prog: &HirProgram,
    interner: &SymbolInterner,
    out: &mut Vec<u8>,
) {
    let Some(item) = prog.data_items.get(item_id.as_u32() as usize) else {
        return;
    };
    let name = item_orig_name(item_id, prog, interner);
    let abs_off = item.byte_offset.as_u32();
    let rel_off = if is_root {
        0
    } else {
        abs_off.saturating_sub(parent_abs_off)
    };
    let cur_dims_len = item.dimensions.len();
    let own_dim = if !is_root && cur_dims_len > parent_dims_len {
        item.dimensions.last()
    } else {
        None
    };
    let (max_occurs, odo_i32, elem_len) = own_dim.map_or_else(
        || (0_u32, -1_i32, item.total_byte_size.max(1)),
        |d| {
            let dep_i32 = d
                .depending_on
                .and_then(|oid| i32::try_from(oid.as_u32()).ok())
                .unwrap_or(-1);
            (d.max, dep_i32, d.element_byte_stride.max(1))
        },
    );

    push_u32(out, item_id.as_u32());
    push_str16(out, &name);
    push_u32(out, rel_off);
    push_u32(out, elem_len);
    push_u32(out, max_occurs);
    out.extend_from_slice(&odo_i32.to_le_bytes());

    let children: Vec<&HirDataItem> = prog
        .data_items
        .iter()
        .filter(|ch| {
            ch.parent == Some(item_id)
                && ch.redefines.is_none()
                && !matches!(
                    ch.level,
                    LevelNumber::Renames66 | LevelNumber::Condition88 | LevelNumber::Constant78
                )
        })
        .collect();

    if matches!(item.ty, HirType::Group { .. }) && !children.is_empty() {
        out.push(1);
        push_u32(out, u32::try_from(children.len()).unwrap_or(0));
        for ch in children {
            encode_schema_node(ch.id, abs_off, cur_dims_len, false, prog, interner, out);
        }
    } else {
        out.push(0);
        let cat_tag = classify_leaf_cat_tag(&item.ty);
        out.push(cat_tag);
        let spec = make_runtime_field_spec(item.ty.clone(), prog.formatting);
        let spec_bytes = encode_field_spec(&spec);
        push_u32(out, u32::try_from(spec_bytes.len()).unwrap_or(0));
        out.extend_from_slice(&spec_bytes);
    }
}

/// Maps elementary [`HirType`] to schema `cat_tag` (`0` = `Alpha`, `1` = `AlphaRight`, `2` = `Numeric`, `3` = `NumericEdited`).
///
/// # Arguments
///
/// * `ty` - Elementary [`HirType`] to classify.
const fn classify_leaf_cat_tag(ty: &HirType) -> u8 {
    match ty {
        HirType::Alphanumeric {
            justified: JustifiedSpec::Right,
            ..
        }
        | HirType::Alphabetic {
            justified: JustifiedSpec::Right,
            ..
        } => 1,
        HirType::ZonedDecimal { .. }
        | HirType::PackedDecimal { .. }
        | HirType::BinaryInt { .. }
        | HirType::FloatBinary { .. }
        | HirType::FloatDecimal { .. }
        | HirType::Index => 2,
        HirType::NumericEdited { .. } => 3,
        _ => 0,
    }
}

/// Resolves original field name (`"FILLER"` when unnamed).
///
/// # Arguments
///
/// * `item_id` - Target [`DataItemId`].
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
fn item_orig_name(item_id: DataItemId, prog: &HirProgram, interner: &SymbolInterner) -> String {
    prog.data_items
        .get(item_id.as_u32() as usize)
        .and_then(|i| i.name)
        .and_then(|s| interner.resolve_original(s).ok())
        .filter(|s| !s.is_empty())
        .unwrap_or("FILLER")
        .to_owned()
}

/// Appends little-endian `u32`.
///
/// # Arguments
///
/// * `out` - Output byte buffer.
/// * `v` - `u32` value to append.
fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// Appends `u16`-length-prefixed UTF-8 string.
///
/// # Arguments
///
/// * `out` - Output byte buffer.
/// * `s` - UTF-8 string slice to append.
fn push_str16(out: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    let len = u16::try_from(bytes.len()).unwrap_or(u16::MAX);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend(bytes.iter().copied().take(usize::from(len)));
}

/// Binds an `OBJECT` method's synthesized `BasedStorage` `01 __OO_INSTANCE_SELF` root to `M20OoSelfDataPtr`.
///
/// # Arguments
///
/// * `based_root` - Synthesized `BASED` root [`DataItemId`].
/// * `span` - Method span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if emitting `M20OoSelfDataPtr` fails.
fn lower_oo_bind_self_storage<'ctx, 'b, 'e: 'b>(
    based_root: DataItemId,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let Some(root_entry) = prog_ctx
        .storage
        .items
        .get(based_root.as_u32() as usize)
        .and_then(Option::as_ref)
        .and_then(|iloc| {
            prog_ctx
                .storage
                .roots
                .iter()
                .find(|r| r.root_id == iloc.root_id)
        })
    else {
        return Ok(());
    };
    let self_ptr = emit_rt_call(
        RtDispatchTarget::M20OoSelfDataPtr,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );
    let slot_ptr = emit_storage_ptr(&root_entry.sym_name, 0, 8, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        self_ptr,
        slot_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    finish_ok((), state)
}

/// Lowers `HirM20Stmt::OoInvoke`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirOoInvokeStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if lowering the OO invocation fails.
fn lower_oo_invoke_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirOoInvokeStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let ret_pair = spec.returning.as_ref().map(|rpl| {
        let rv = lower_place_view_ok(rpl, block, prog_ctx, state);
        (rv.ptr, rv.len_i64)
    });
    emit_oo_invoke_common(
        (&spec.receiver, &spec.method_name, &spec.args),
        ret_pair,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Shared OO invocation emitter for both `INVOKE` statements and inline `::` expressions.
///
/// # Arguments
///
/// * `call_target` - `(receiver, method_name, args)` invocation triple.
/// * `ret_pair` - Optional `(ret_ptr, ret_len)` return buffer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if argument or dispatch emission fails.
fn emit_oo_invoke_common<'ctx, 'b, 'e: 'b>(
    call_target: (&HirOoReceiver, &HirExpr, &[HirCallArg]),
    ret_pair: Option<(Value<'ctx, 'b>, Value<'ctx, 'b>)>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (receiver, method_name, args) = call_target;
    let (ret_ptr, ret_len) = ret_pair.unwrap_or_else(|| {
        (
            emit_null_ptr(block, prog_ctx, state, loc),
            emit_i64(0, block, prog_ctx, state, loc),
        )
    });
    let _ignored = emit_rt_call(
        RtDispatchTarget::M20OoBeginInvoke,
        &<[_; 2]>::from((ret_ptr, ret_len)),
        block,
        prog_ctx,
        state,
        loc,
    );

    for arg in args {
        keep_unit(emit_one_oo_arg(arg, block, prog_ctx, state, loc), state);
    }

    let (recv_kind, recv_handle, cls_bytes) = match receiver {
        HirOoReceiver::FactoryClass(ext) => (
            0_i32,
            emit_i64(0, block, prog_ctx, state, loc),
            ext.as_bytes(),
        ),
        HirOoReceiver::SelfRef => {
            let h = emit_rt_call(
                RtDispatchTarget::M20OoSelfHandle,
                &[],
                block,
                prog_ctx,
                state,
                loc,
            );
            (1_i32, h, &[][..])
        }
        HirOoReceiver::SuperRef { parent_external } => {
            let h = emit_rt_call(
                RtDispatchTarget::M20OoSelfHandle,
                &[],
                block,
                prog_ctx,
                state,
                loc,
            );
            (2_i32, h, parent_external.as_bytes())
        }
        HirOoReceiver::ObjectExpr(e) => {
            let h = keep_ok(
                eval_object_handle_expr(e, block, prog_ctx, state, loc),
                prog_ctx.fallback_val,
                state,
            );
            (1_i32, h, &[][..])
        }
    };
    let rk_val = emit_i32(recv_kind, block, prog_ctx, state, loc);
    let (c_ptr, c_len) = emit_const_slice(cls_bytes, block, prog_ctx, state, loc);
    let (m_ptr, m_len) = keep_ok(
        eval_byte_slice_expr(method_name, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::M20OoInvoke,
        &[rk_val, recv_handle, c_ptr, c_len, m_ptr, m_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Evaluates an 8-byte `OBJECT REFERENCE` expression to an `i64` handle.
///
/// # Arguments
///
/// * `expr` - Object handle expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if expression lowering fails.
fn eval_object_handle_expr<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    match expr {
        HirExpr::Place(pl) => {
            let pv = lower_place_view_ok(pl, block, prog_ctx, state);
            let i64_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 64).into();
            if state.pointer_width == coblang_common::PointerByteWidth::Bytes4 {
                let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
                let loaded32 = append_val(
                    block,
                    llvm::load(
                        state.ctx.raw(),
                        pv.ptr,
                        i32_ty,
                        loc,
                        llvm::LoadStoreOptions::new(),
                    ),
                    prog_ctx.fallback_val,
                );
                return Ok(append_val(
                    block,
                    arith::extui(loaded32, i64_ty, loc),
                    prog_ctx.fallback_val,
                ));
            }
            Ok(append_val(
                block,
                llvm::load(
                    state.ctx.raw(),
                    pv.ptr,
                    i64_ty,
                    loc,
                    llvm::LoadStoreOptions::new(),
                ),
                prog_ctx.fallback_val,
            ))
        }
        HirExpr::M20(m) => match m.as_ref() {
            HirM20Expr::OoSelf { .. } => Ok(emit_rt_call(
                RtDispatchTarget::M20OoSelfHandle,
                &[],
                block,
                prog_ctx,
                state,
                loc,
            )),
            HirM20Expr::OoInlineInvoke(inv) => {
                let (buf_ptr, _, _) = keep_ok(
                    eval_inline_invoke_to_buf(inv, block, prog_ctx, state, loc),
                    (prog_ctx.fallback_val, prog_ctx.fallback_val, HirType::Index),
                    state,
                );
                let i64_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 64).into();
                if state.pointer_width == coblang_common::PointerByteWidth::Bytes4 {
                    let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
                    let loaded32 = append_val(
                        block,
                        llvm::load(
                            state.ctx.raw(),
                            buf_ptr,
                            i32_ty,
                            loc,
                            llvm::LoadStoreOptions::new(),
                        ),
                        prog_ctx.fallback_val,
                    );
                    return Ok(append_val(
                        block,
                        arith::extui(loaded32, i64_ty, loc),
                        prog_ctx.fallback_val,
                    ));
                }
                Ok(append_val(
                    block,
                    llvm::load(
                        state.ctx.raw(),
                        buf_ptr,
                        i64_ty,
                        loc,
                        llvm::LoadStoreOptions::new(),
                    ),
                    prog_ctx.fallback_val,
                ))
            }
            HirM20Expr::Bit(_) => finish_ok(emit_i64(0, block, prog_ctx, state, loc), state),
        },
        other => eval_expr_as_i64(other, block, prog_ctx, state),
    }
}

/// Pushes one [`HirCallArg`] via `M20OoPushArg`.
///
/// # Arguments
///
/// * `arg` - Call argument specification.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if materializing or pushing the argument fails.
fn emit_one_oo_arg<'ctx, 'b, 'e: 'b>(
    arg: &HirCallArg,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    match arg {
        HirCallArg::Omitted => {
            let null_p = emit_null_ptr(block, prog_ctx, state, loc);
            let z = emit_i64(0, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::M20OoPushArg,
                &[null_p, z],
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        HirCallArg::ByReference(pl) => {
            let pv = lower_place_view_ok(pl, block, prog_ctx, state);
            let _ignored = emit_rt_call(
                RtDispatchTarget::M20OoPushArg,
                &[pv.ptr, pv.len_i64],
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        HirCallArg::ByContent(e) | HirCallArg::ByValue(e) => {
            let (ptr, len) = keep_ok(
                materialize_temp_arg_copy(e, block, prog_ctx, state, loc),
                (prog_ctx.fallback_val, prog_ctx.fallback_val),
                state,
            );
            let _ignored = emit_rt_call(
                RtDispatchTarget::M20OoPushArg,
                &<[_; 2]>::from((ptr, len)),
                block,
                prog_ctx,
                state,
                loc,
            );
        }
    }
    finish_ok((), state)
}

/// Copies a `BY CONTENT` / `BY VALUE` argument expression into a dedicated module scratch slot.
///
/// # Arguments
///
/// * `expr` - Argument expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if scratch allocation or evaluation fails.
fn materialize_temp_arg_copy<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    if let HirExpr::Place(pl) = expr {
        let pv = lower_place_view_ok(pl, block, prog_ctx, state);
        let sz = pl
            .effective_ty
            .static_byte_size_for_target(state.pointer_width)
            .max(1);
        let sym = state.alloc_m20_scratch_global(sz, loc);
        let dst_ptr = emit_storage_ptr(&sym, 0, sz, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::RawCopy,
            &[dst_ptr, pv.ptr, pv.len_i64],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok((dst_ptr, pv.len_i64));
    }
    if let HirExpr::Const {
        value: HirConstValue::Bytes(b),
        ..
    } = expr
    {
        let sz = u32::try_from(b.len().max(1)).unwrap_or(u32::MAX);
        let sym = state.alloc_m20_scratch_global(sz, loc);
        let dst_ptr = emit_storage_ptr(&sym, 0, sz, block, prog_ctx, state, loc);
        let (src_ptr, src_len) = emit_const_slice(b, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::RawCopy,
            &[dst_ptr, src_ptr, src_len],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok((dst_ptr, src_len));
    }
    let val = eval_expr_as_i64_ok(expr, block, prog_ctx, state);
    let sym = state.alloc_m20_scratch_global(8, loc);
    let dst_ptr = emit_storage_ptr(&sym, 0, 8, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        val,
        dst_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let eight = emit_i64(8, block, prog_ctx, state, loc);
    finish_ok((dst_ptr, eight), state)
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

/// Computes initial `VALUE` bytes for an OO class's `instance_template_items`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirOoClassSpec`].
/// * `span` - Class definition span.
/// * `source_map` - Source map.
/// * `interner` - Symbol interner.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if building the storage template plan fails.
fn compute_oo_template_bytes(
    spec: &HirOoClassSpec,
    span: SourceSpan,
    source_map: &coblang_diag::SourceMap,
    interner: &SymbolInterner,
) -> Result<Vec<u8>> {
    let size = usize::try_from(spec.instance_byte_size.max(8)).unwrap_or(8);
    if spec.instance_template_items.is_empty() {
        return Ok(vec![0_u8; size]);
    }
    let dummy_prog = HirProgram {
        id: coblang_common::ProgramUnitId::new(0),
        scope: coblang_common::ScopeId::new(0),
        name: coblang_common::SymbolId::new(0),
        formatting: coblang_hir::HirProgramFormatting::default(),
        arithmetic_mode: coblang_hir::HirArithmeticMode::Native,
        perform_style: coblang_hir::HirPerformStyle::IsoStack,
        segment_limit: 50,
        odo_slide: coblang_hir::HirOdoSlideMode::FixedOffsets,
        recursivity: coblang_hir::HirRecursivity::NonRecursive,
        initial_state: coblang_hir::HirInitialState::RetainStorage,
        alphabets: Vec::new(),
        collating_sequence: None,
        custom_classes: Vec::new(),
        switches: Vec::new(),
        files: Vec::new(),
        data_items: spec.instance_template_items.clone(),
        table_init_values: std::collections::BTreeMap::new(),
        pic_l_depending: std::collections::BTreeMap::new(),
        conditions_88: Vec::new(),
        reports: Vec::new(),
        comm_cds: Vec::new(),
        report_plans: Vec::new(),
        screen_plans: Vec::new(),
        screen_special_regs: coblang_hir::HirScreenSpecialRegs::default(),
        using_params: Vec::new(),
        returning_item: None,
        entry_statements: Vec::new(),
        procedures: Vec::new(),
        fallthrough_limit_pid: None,
        declaratives: Vec::new(),
        nested: Vec::new(),
        span,
    };
    let plan = build_program_storage_plan(&dummy_prog, "__oo_tmpl", source_map, interner)?;
    for root in plan.roots {
        let is_tmpl = dummy_prog
            .data_items
            .get(root.root_id.as_u32() as usize)
            .is_some_and(|it| {
                it.section == HirStorageSection::WorkingStorage
                    && it.name.and_then(|s| interner.resolve_canonical(s).ok())
                        == Some("__OO_INSTANCE_TEMPLATE")
            });
        if is_tmpl {
            match root.init {
                RootInitStrategy::StaticImage(mut bytes) => {
                    bytes.resize(size.max(bytes.len()), b' ');
                    return Ok(bytes);
                }
                RootInitStrategy::UniformFillBss {
                    byte_size,
                    fill_byte,
                } => {
                    let mut bytes = vec![fill_byte; byte_size as usize];
                    bytes.resize(size.max(bytes.len()), b' ');
                    return Ok(bytes);
                }
                RootInitStrategy::DeferredBss { .. } => {}
            }
        }
    }
    Ok(vec![b' '; size])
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

/// Returns `true` when `e` produces an 8-byte `OBJECT REFERENCE` handle.
///
/// # Arguments
///
/// * `e` - Candidate HIR expression.
fn is_obj_ref_expr(e: &HirExpr) -> bool {
    match e {
        HirExpr::Place(pl) => matches!(pl.effective_ty, HirType::ObjectRef { .. }),
        HirExpr::M20(m) => match m.as_ref() {
            HirM20Expr::OoSelf { .. } => true,
            HirM20Expr::OoInlineInvoke(inv) => matches!(inv.return_ty, HirType::ObjectRef { .. }),
            HirM20Expr::Bit(_) => false,
        },
        _ => false,
    }
}

/// Evaluates an `OBJECT REFERENCE` or `NULL` operand to an `i64` handle (`0` for `NULL`).
///
/// # Arguments
///
/// * `e` - Object reference or `NULL` expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if handle evaluation fails.
fn eval_obj_or_null_i64<'ctx, 'b, 'e: 'b>(
    e: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    if matches!(
        e,
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Null | HirFigurative::Zero),
            ..
        }
    ) {
        return finish_ok(emit_i64(0, block, prog_ctx, state, loc), state);
    }
    eval_object_handle_expr(e, block, prog_ctx, state, loc)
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

/// Unit tests for Milestone 20 `XML`, `JSON`, OO COBOL, and intrinsic MLIR lowering paths.
#[cfg(test)]
mod tests {
    use std::path::Path;

    use coblang_common::{DataItemId, Dialect, OptimizationLevel, SourceFormat, SymbolId};
    use coblang_diag::{
        DiagnosticSink, DialectConfig, DpcInDataMode, FeatureDisposition, SourceMap,
        SymbolInterner, WarningPolicy, XmlParseMode,
    };
    use coblang_hir::{
        HirExpr, HirM12Arg, HirM12Callee, HirM12FunctionCall, HirStmt, ResolvedHirModule,
    };
    use coblang_intrinsics::IntrinsicId;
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

    /// Compiles `src` under `dcfg` and lowers through `lower_cobol_to_llvm_mlir`.
    ///
    /// # Arguments
    ///
    /// * `src` - Free-format COBOL source text.
    /// * `dcfg` - Active [`DialectConfig`].
    fn lower_src(
        src: &str,
        dcfg: &DialectConfig,
    ) -> Option<(ResolvedHirModule, SourceMap, SymbolInterner)> {
        let resolver = InMemoryCopybookResolver::new();
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: dcfg,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &resolver,
        };
        let mut sm = SourceMap::new();
        let mut interner = SymbolInterner::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
        let ctx = CobolMlirContext::new();
        preprocess_source_file(
            "m20m.cob",
            Path::new("m20m.cob"),
            src,
            &pp_cfg,
            &mut sm,
            &mut sink,
        )
        .ok()
        .and_then(|pp| parse_preprocessed_unit(&pp, dcfg, &mut interner, &mut sink).ok())
        .and_then(|grp| lower_compilation_group(&grp, dcfg, &mut interner, &mut sink).ok())
        .and_then(|hir| {
            lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)
                .ok()
                .and_then(|cm| {
                    lower_cobol_to_llvm_mlir(
                        &ctx,
                        &cm,
                        OptimizationLevel::O0,
                        MainEntryMode::EmitMain,
                    )
                    .ok()
                })
                .map(|_| (hir, sm, interner))
        })
    }

    /// COBOL source fixture exercising OO classes, intrinsics, `XML`/`JSON` verbs, and XML registers.
    const M20_TEST_SRC: &str = r#"
IDENTIFICATION DIVISION.
CLASS-ID. NOWSCLS.
OBJECT.
PROCEDURE DIVISION.
END OBJECT.
END CLASS NOWSCLS.

IDENTIFICATION DIVISION.
CLASS-ID. EMPTYCLS.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS EMPTYCLS.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 NOINIT PIC X(8).
PROCEDURE DIVISION.
METHOD-ID. EM1.
DATA DIVISION.
LINKAGE SECTION.
01 P1 PIC X(4).
01 P2 PIC X(4).
01 RN PIC 9(4) COMP-5.
PROCEDURE DIVISION USING BY VALUE P1 BY REFERENCE OPTIONAL P2 RETURNING RN.
    MOVE 5 TO RN
    GOBACK.
END METHOD EM1.
METHOD-ID. OBJM.
DATA DIVISION.
LINKAGE SECTION.
01 P1 PIC X(4).
01 ROBJ USAGE OBJECT REFERENCE EMPTYCLS.
PROCEDURE DIVISION USING P1 RETURNING ROBJ.
    GOBACK.
END METHOD OBJM.
END OBJECT.
END CLASS EMPTYCLS.

IDENTIFICATION DIVISION.
CLASS-ID. BIGCLS.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 BIGIV PIC X(16) VALUE "0123456789ABCDEF".
PROCEDURE DIVISION.
END OBJECT.
END CLASS BIGCLS.

IDENTIFICATION DIVISION.
CLASS-ID. HUGECLS.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 HUGEIV.
   05 HUGEARR OCCURS 1000 TIMES PIC X(100).
PROCEDURE DIVISION.
END OBJECT.
END CLASS HUGECLS.

IDENTIFICATION DIVISION.
CLASS-ID. SUBCLS INHERITS EMPTYCLS.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS EMPTYCLS
    CLASS SUBCLS.
FACTORY.
PROCEDURE DIVISION.
METHOD-ID. FM1.
PROCEDURE DIVISION.
    GOBACK.
END METHOD FM1.
END FACTORY.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 IV PIC X(4) VALUE "INIT".
PROCEDURE DIVISION.
METHOD-ID. OM1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 H2 USAGE OBJECT REFERENCE EMPTYCLS.
01 X PIC X(4) VALUE "ABCD".
01 N PIC 9(4) COMP-5 VALUE 0.
PROCEDURE DIVISION.
    IF SELF = H2
        CONTINUE
    END-IF
    IF H2::"OBJM"() = H2
        CONTINUE
    END-IF
    IF H2 = NULL
        CONTINUE
    END-IF
    IF NULL = H2
        CONTINUE
    END-IF
    IF H2 NOT = SELF
        CONTINUE
    END-IF
    IF H2 < SELF
        CONTINUE
    END-IF
    IF H2 <= SELF
        CONTINUE
    END-IF
    IF H2 > SELF
        CONTINUE
    END-IF
    IF H2 >= SELF
        CONTINUE
    END-IF
    INVOKE SELF "EM1" USING BY VALUE X BY REFERENCE X RETURNING N
    INVOKE SUPER "EM1" USING BY VALUE "ABCD" BY REFERENCE OMITTED RETURNING N
    INVOKE SUPER "EM1" USING BY VALUE X BY REFERENCE X RETURNING N
    MOVE H2::"EM1"(BY VALUE X, X) TO N
    COMPUTE N = H2::"EM1"(BY VALUE X, X) + 1
    GOBACK.
END METHOD OM1.
END OBJECT.
END CLASS SUBCLS.

IDENTIFICATION DIVISION.
PROGRAM-ID. M20DRV.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    DECIMAL-POINT IS COMMA.
REPOSITORY.
    CLASS NOWSCLS
    CLASS EMPTYCLS
    CLASS BIGCLS
    CLASS HUGECLS
    CLASS SUBCLS
    FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 H1 USAGE OBJECT REFERENCE SUBCLS.
01 DOC PIC X(256).
01 CNT PIC 9(4) COMP-5 VALUE 0.
01 N PIC 9(8) COMP-5 VALUE 0.
01 F-DEC PIC 99V99 VALUE 0.
01 ODO-N PIC 99 VALUE 2.
01 ODO-G.
   05 ODO-IT OCCURS 1 TO 3 DEPENDING ON ODO-N PIC X(2).
01 REC.
   05 F-RJ PIC X(4) JUSTIFIED RIGHT VALUE "  HI".
   05 F-RED REDEFINES F-RJ PIC X(4).
   05 F-IDX USAGE INDEX.
   05 F-ED PIC 99,99.
   05 F-B PIC X VALUE "T".
      88 IS-B VALUE "T" WHEN SET TO FALSE IS "F".
   05 F-STBL OCCURS 2 PIC X(2).
   05 F-EMPTYG.
      10 FILLER PIC X(2).
   05 F-CONTENT PIC X(4) VALUE "CNT1".
   05 F-ELEM PIC X(4) VALUE "ELM1".
   66 F-REN RENAMES F-RJ.
PROCEDURE DIVISION.
MAIN-P.
    INVOKE SUBCLS "NEW" RETURNING H1
    INVOKE H1 "OM1"
    COMPUTE N = FUNCTION LENGTH(REC) + FUNCTION BYTE-LENGTH("ABCD") + FUNCTION LENGTH(ODO-G)
    COMPUTE N = FUNCTION NUMVAL("12") + FUNCTION NUMVAL-C("34")
    MOVE FUNCTION TRIM(F-RJ LEADING) TO F-ELEM
    MOVE FUNCTION TRIM(F-RJ TRAILING) TO F-ELEM
    MOVE FUNCTION TRIM("  A  ") TO F-ELEM
    MOVE FUNCTION UPPER-CASE("ab") TO F-ELEM
    DISPLAY FUNCTION HEX-OF(F-RJ) FUNCTION HEX-OF("AB") FUNCTION TRIM(F-RJ)
    XML GENERATE DOC FROM REC
        WITH XML-DECLARATION
        WITH ATTRIBUTES
        NAMESPACE IS FUNCTION TRIM(F-RJ)
        NAMESPACE-PREFIX IS "p"
        NAME OF F-EMPTYG IS OMITTED
        TYPE OF F-CONTENT IS CONTENT
        TYPE OF F-ELEM IS ELEMENT
        SUPPRESS EVERY NUMERIC ATTRIBUTE WHEN ZERO
        SUPPRESS EVERY NONNUMERIC CONTENT WHEN SPACE
        ON EXCEPTION CONTINUE
        NOT ON EXCEPTION CONTINUE
    END-XML
    XML GENERATE DOC FROM REC
        ON EXCEPTION CONTINUE
    END-XML
    XML GENERATE DOC FROM REC
        NOT ON EXCEPTION CONTINUE
    END-XML
    XML GENERATE DOC FROM REC
    XML GENERATE DOC FROM ODO-G
    XML GENERATE DOC FROM REC
        NAME OF F-ELEM IS "el"
        TYPE OF F-RJ IS ATTRIBUTE
        SUPPRESS F-ELEM WHEN SPACE
    END-XML
    JSON GENERATE DOC FROM REC
        COUNT IN CNT
        NAME OF F-EMPTYG IS OMITTED
        CONVERTING F-B TO JSON BOOLEAN USING IS-B
        ON EXCEPTION CONTINUE
        NOT ON EXCEPTION CONTINUE
    END-JSON
    JSON GENERATE DOC FROM REC
    JSON PARSE DOC INTO REC
        WITH DETAIL
        NAME OF F-EMPTYG IS OMITTED
        NAME OF F-ELEM IS "el"
        SUPPRESS F-ELEM
        CONVERTING F-B FROM JSON BOOLEAN USING IS-B
        ON EXCEPTION CONTINUE
        NOT ON EXCEPTION CONTINUE
    END-JSON
    JSON PARSE DOC INTO REC
    XML PARSE DOC PROCESSING PROCEDURE XP-P
        ON EXCEPTION CONTINUE
        NOT ON EXCEPTION CONTINUE
    END-XML
    XML PARSE DOC PROCESSING PROCEDURE XP-P
    STOP RUN.
XP-P.
    DISPLAY XML-CODE XML-INFORMATION XML-EVENT XML-TEXT(1:2)
            XML-NTEXT XML-NAMESPACE XML-NNAMESPACE
            XML-NAMESPACE-PREFIX XML-NNAMESPACE-PREFIX
            JSON-CODE JSON-STATUS RETURN-CODE.
"#;

    /// Injects synthetic `HirDataItem`s and M20 edge-case statements into `drv`.
    ///
    /// # Arguments
    ///
    /// * `drv` - Mutable driver [`coblang_hir::HirProgram`].
    /// * `unknown_sym` - Interned fallback symbol.
    fn inject_synthetic_m20_stmts(drv: &mut coblang_hir::HirProgram, unknown_sym: SymbolId) {
        let first_ws_root = drv
            .data_items
            .iter()
            .find(|di| {
                di.section == coblang_hir::HirStorageSection::WorkingStorage && di.parent.is_none()
            })
            .map_or(DataItemId::new(0), |i| i.id);

        let empty_grp_id = DataItemId::new(u32::try_from(drv.data_items.len()).unwrap_or(0));
        let rec_grp_id = drv
            .data_items
            .iter()
            .find(|di| {
                di.level == coblang_common::LevelNumber::Hierarchy(1) && di.children.len() > 2
            })
            .map_or(first_ws_root, |di| di.id);
        drv.data_items
            .iter()
            .find(|di| matches!(di.ty, coblang_hir::HirType::Group { .. }))
            .cloned()
            .into_iter()
            .for_each(|mut eg_item| {
                eg_item.id = empty_grp_id;
                eg_item.name = Some(unknown_sym);
                eg_item.level = coblang_common::LevelNumber::Hierarchy(5);
                eg_item.parent = Some(rec_grp_id);
                eg_item.children.clear();
                drv.data_items.push(eg_item);
            });
        drv.data_items
            .get_mut(rec_grp_id.as_u32() as usize)
            .into_iter()
            .for_each(|rec_grp| {
                rec_grp.children.push(empty_grp_id);
            });

        append_synthetic_m20_tail(drv, first_ws_root, unknown_sym);
    }

    /// Appends synthetic `OoSetRef`, `OoInvoke`, and `Display` statements to `drv`.
    ///
    /// # Arguments
    ///
    /// * `drv` - Mutable driver [`coblang_hir::HirProgram`].
    /// * `first_ws_root` - Root `WORKING-STORAGE` [`DataItemId`].
    /// * `unknown_sym` - Interned fallback symbol.
    fn append_synthetic_m20_tail(
        drv: &mut coblang_hir::HirProgram,
        first_ws_root: DataItemId,
        unknown_sym: SymbolId,
    ) {
        let sp = drv.span;
        let first_pl = coblang_hir::HirPlace {
            item: first_ws_root,
            subscripts: Vec::new(),
            refmod: None,
            static_offset: coblang_common::ByteOffset::new(0),
            effective_ty: drv
                .data_items
                .get(first_ws_root.as_u32() as usize)
                .map_or(coblang_hir::HirType::Pointer, |i| i.ty.clone()),
            check_mask: coblang_hir::ExceptionCheckMask::NONE,
            span: sp,
        };
        let lit_e = HirExpr::Const {
            value: coblang_hir::HirConstValue::Bytes(b"12".to_vec()),
            span: sp,
        };
        let zero_obj_e = HirExpr::Const {
            value: coblang_hir::HirConstValue::Figurative(coblang_hir::HirFigurative::Zero),
            span: sp,
        };

        drv.entry_statements
            .push(HirStmt::M20(Box::new(coblang_hir::HirM20Stmt::OoSetRef(
                Box::new((
                    first_pl.clone(),
                    HirExpr::M20(Box::new(coblang_hir::HirM20Expr::OoSelf { span: sp })),
                    sp,
                )),
            ))));
        drv.entry_statements
            .push(HirStmt::M20(Box::new(coblang_hir::HirM20Stmt::OoSetRef(
                Box::new((
                    first_pl.clone(),
                    HirExpr::Const {
                        value: coblang_hir::HirConstValue::Figurative(
                            coblang_hir::HirFigurative::Null,
                        ),
                        span: sp,
                    },
                    sp,
                )),
            ))));

        drv.entry_statements
            .push(HirStmt::M20(Box::new(coblang_hir::HirM20Stmt::OoInvoke(
                Box::new(coblang_hir::HirOoInvokeStmt {
                    receiver: coblang_hir::HirOoReceiver::ObjectExpr(zero_obj_e),
                    method_name: lit_e,
                    args: Vec::new(),
                    returning: None,
                    span: sp,
                }),
            ))));

        drv.entry_statements.insert(
            0,
            HirStmt::Display {
                operands: vec![
                    HirExpr::M20(Box::new(coblang_hir::HirM20Expr::OoSelf { span: sp })),
                    HirExpr::M12Call(Box::new(HirM12FunctionCall {
                        callee: HirM12Callee::Intrinsic {
                            abi_code: IntrinsicId::Trim.to_abi_code(),
                        },
                        args: vec![
                            HirM12Arg::RawStoragePlace(first_pl.clone()),
                            HirM12Arg::Keyword(unknown_sym),
                        ],
                        return_ty: first_pl.effective_ty.clone(),
                        refmod: None,
                        location_sym: unknown_sym,
                        span: sp,
                    })),
                    HirExpr::M12Call(Box::new(HirM12FunctionCall {
                        callee: HirM12Callee::Intrinsic {
                            abi_code: IntrinsicId::HexOf.to_abi_code(),
                        },
                        args: vec![HirM12Arg::RawStoragePlace(first_pl.clone())],
                        return_ty: first_pl.effective_ty,
                        refmod: None,
                        location_sym: unknown_sym,
                        span: sp,
                    })),
                ],
                device: coblang_hir::HirDisplayDevice::Stdout,
                advancing: coblang_hir::HirAdvancing::NoAdvancing,
                span: sp,
            },
        );
    }

    /// Prepends synthetic `AssignArith` statements for `OoSelf` and `CallFunction` intrinsics.
    ///
    /// # Arguments
    ///
    /// * `drv` - Mutable driver [`coblang_hir::HirProgram`].
    /// * `interner` - Mutable [`SymbolInterner`] with intrinsic names.
    fn inject_synthetic_arith_exprs(
        drv: &mut coblang_hir::HirProgram,
        interner: &mut SymbolInterner,
    ) {
        let sp = drv.span;
        let sym_len = interner.intern("LENGTH").unwrap_or(SymbolId::new(0));
        let sym_plain_num = interner.intern("NUMVAL").unwrap_or(SymbolId::new(0));
        let sym_curr_num = interner.intern("NUMVAL-C").unwrap_or(SymbolId::new(0));
        let sym_bytelen = interner.intern("BYTE-LENGTH").unwrap_or(SymbolId::new(0));
        let first_ws_root = drv
            .data_items
            .iter()
            .find(|di| {
                di.section == coblang_hir::HirStorageSection::WorkingStorage && di.parent.is_none()
            })
            .map_or(DataItemId::new(0), |i| i.id);
        let first_pl = coblang_hir::HirPlace {
            item: first_ws_root,
            subscripts: Vec::new(),
            refmod: None,
            static_offset: coblang_common::ByteOffset::new(0),
            effective_ty: drv
                .data_items
                .get(first_ws_root.as_u32() as usize)
                .map_or(coblang_hir::HirType::Pointer, |i| i.ty.clone()),
            check_mask: coblang_hir::ExceptionCheckMask::NONE,
            span: sp,
        };
        let lit_e = HirExpr::Const {
            value: coblang_hir::HirConstValue::Bytes(b"12".to_vec()),
            span: sp,
        };
        let fallback_target = (first_pl.clone(), coblang_hir::HirRounding::Truncate);
        let num_target_pl = drv
            .procedures
            .iter()
            .flat_map(|pr| &pr.statements)
            .find_map(|st| match st {
                HirStmt::AssignArith { targets, .. } => targets.first().cloned(),
                _ => None,
            })
            .unwrap_or(fallback_target);
        for expr in [
            HirExpr::M20(Box::new(coblang_hir::HirM20Expr::OoSelf { span: sp })),
            HirExpr::CallFunction {
                name: sym_len,
                args: vec![HirExpr::Place(first_pl)],
                span: sp,
            },
            HirExpr::CallFunction {
                name: sym_bytelen,
                args: vec![lit_e.clone()],
                span: sp,
            },
            HirExpr::CallFunction {
                name: sym_plain_num,
                args: vec![lit_e.clone()],
                span: sp,
            },
            HirExpr::CallFunction {
                name: sym_curr_num,
                args: vec![lit_e],
                span: sp,
            },
        ] {
            drv.entry_statements.insert(
                0,
                HirStmt::AssignArith {
                    expr,
                    targets: vec![num_target_pl.clone()],
                    on_size_error: Vec::new(),
                    not_on_size_error: Vec::new(),
                    span: sp,
                },
            );
        }
    }

    /// Appends a nameless `SpecialRegister` data item and prepends a `DISPLAY` referencing it.
    ///
    /// # Arguments
    ///
    /// * `drv` - Mutable driver `HirProgram`.
    /// * `fpl` - Template `HirPlace`.
    /// * `sp` - Statement `SourceSpan`.
    fn inject_nameless_special_reg_display(
        drv: &mut coblang_hir::HirProgram,
        fpl: &coblang_hir::HirPlace,
        sp: coblang_common::SourceSpan,
    ) {
        let sr_id = DataItemId::new(u32::try_from(drv.data_items.len()).unwrap_or(0));
        drv.data_items
            .first()
            .cloned()
            .into_iter()
            .for_each(|mut sr| {
                sr.id = sr_id;
                sr.name = None;
                sr.section = coblang_hir::HirStorageSection::SpecialRegister;
                drv.data_items.push(sr);
            });
        drv.entry_statements.insert(
            0,
            HirStmt::Display {
                operands: vec![HirExpr::Place(coblang_hir::HirPlace {
                    item: sr_id,
                    ..fpl.clone()
                })],
                device: coblang_hir::HirDisplayDevice::Stdout,
                advancing: coblang_hir::HirAdvancing::NoAdvancing,
                span: sp,
            },
        );
    }

    /// Constructs a synthetic `HirM20Stmt` guard test variant (`0..4`).
    ///
    /// # Arguments
    ///
    /// * `kind` - Variant selector (`0..4`).
    /// * `fpl` - Template `HirPlace`.
    /// * `bad_did` - Out-of-bounds `DataItemId`.
    /// * `odo_grp_id` - Group `DataItemId` owning an ODO subordinate.
    /// * `sub_id` - Dimensioned subordinate `DataItemId`.
    /// * `sp` - Statement `SourceSpan`.
    fn build_synthetic_m20_guard_stmt(
        kind: u8,
        fpl: &coblang_hir::HirPlace,
        bad_did: DataItemId,
        odo_grp_id: DataItemId,
        sub_id: DataItemId,
        sp: coblang_common::SourceSpan,
    ) -> coblang_hir::HirM20Stmt {
        match kind {
            0 => coblang_hir::HirM20Stmt::XmlGenerate(Box::new(coblang_hir::HirXmlGenerateStmt {
                destination: fpl.clone(),
                source: coblang_hir::HirPlace {
                    item: bad_did,
                    ..fpl.clone()
                },
                count_in: None,
                xml_decl: coblang_hir::HirXmlDeclMode::Omit,
                attr_mode: coblang_hir::HirXmlAttrMode::ElementsOnly,
                dpc_comma: coblang_hir::HirDecimalCommaMode::Period,
                namespace: None,
                namespace_prefix: None,
                name_overrides: Vec::new(),
                type_overrides: Vec::new(),
                field_suppress: Vec::new(),
                generic_suppress: Vec::new(),
                on_exception: Vec::new(),
                not_on_exception: Vec::new(),
                span: sp,
            })),
            1 => {
                coblang_hir::HirM20Stmt::JsonGenerate(Box::new(coblang_hir::HirJsonGenerateStmt {
                    destination: fpl.clone(),
                    source: coblang_hir::HirPlace {
                        item: odo_grp_id,
                        ..fpl.clone()
                    },
                    count_in: None,
                    dpc_comma: coblang_hir::HirDecimalCommaMode::Period,
                    name_overrides: Vec::new(),
                    field_suppress: Vec::new(),
                    generic_suppress: Vec::new(),
                    bool_fields: Vec::new(),
                    on_exception: Vec::new(),
                    not_on_exception: Vec::new(),
                    span: sp,
                }))
            }
            2 => coblang_hir::HirM20Stmt::OoBindSelfStorage {
                based_root: bad_did,
                span: sp,
            },
            _ => coblang_hir::HirM20Stmt::OoBindSelfStorage {
                based_root: sub_id,
                span: sp,
            },
        }
    }

    /// Exercises synthetic/invalid M20 statement guards (`XmlGenerate`, `JsonGenerate`, `OoBindSelfStorage`).
    ///
    /// # Arguments
    ///
    /// * `ctx` - Active [`CobolMlirContext`].
    /// * `hir` - Base [`ResolvedHirModule`].
    /// * `sm` - Active [`SourceMap`].
    /// * `interner` - Active [`SymbolInterner`].
    fn exercise_synthetic_m20_stmt_guards(
        ctx: &CobolMlirContext,
        hir: &ResolvedHirModule,
        sm: &SourceMap,
        interner: &SymbolInterner,
    ) {
        let bad_did = DataItemId::new(9999);
        for kind in 0..5_u8 {
            let mut h_st = hir.clone();
            h_st.0.programs.last_mut().into_iter().for_each(|drv| {
                let sp = drv.span;
                let first_ws_root = drv
                    .data_items
                    .iter()
                    .find(|di| {
                        di.section == coblang_hir::HirStorageSection::WorkingStorage
                            && di.parent.is_none()
                    })
                    .map_or(DataItemId::new(0), |i| i.id);
                let sub_id = drv
                    .data_items
                    .iter()
                    .rev()
                    .find(|i| !i.dimensions.is_empty())
                    .map_or(first_ws_root, |i| i.id);
                let odo_grp_id = drv
                    .data_items
                    .get(sub_id.as_u32() as usize)
                    .and_then(|di| di.parent)
                    .unwrap_or(sub_id);
                if kind == 1 {
                    drv.data_items
                        .get_mut(sub_id.as_u32() as usize)
                        .and_then(|di| di.dimensions.first_mut())
                        .into_iter()
                        .for_each(|d0| d0.depending_on = Some(bad_did));
                }
                let fpl = coblang_hir::HirPlace {
                    item: first_ws_root,
                    subscripts: Vec::new(),
                    refmod: None,
                    static_offset: coblang_common::ByteOffset::new(0),
                    effective_ty: coblang_hir::HirType::Alphanumeric {
                        byte_len: 16,
                        justified: coblang_hir::JustifiedSpec::Left,
                    },
                    check_mask: coblang_hir::ExceptionCheckMask::NONE,
                    span: sp,
                };
                if kind == 4 {
                    inject_nameless_special_reg_display(drv, &fpl, sp);
                    return;
                }
                let extra =
                    build_synthetic_m20_guard_stmt(kind, &fpl, bad_did, odo_grp_id, sub_id, sp);
                drv.entry_statements
                    .insert(0, HirStmt::M20(Box::new(extra)));
            });
            let _ignored = lower_hir_to_cobol_mlir(ctx, &h_st, sm, interner);
        }
    }

    /// Builds a synthetic `HirExpr::M12Call` with a 4-byte alphanumeric return type.
    ///
    /// # Arguments
    ///
    /// * `callee` - Target `HirM12Callee`.
    /// * `args` - Call arguments.
    /// * `unknown_sym` - Interned location symbol.
    /// * `d_sp` - Expression `SourceSpan`.
    fn make_test_m12_call_expr(
        callee: HirM12Callee,
        args: Vec<HirM12Arg>,
        unknown_sym: SymbolId,
        d_sp: coblang_common::SourceSpan,
    ) -> HirExpr {
        HirExpr::M12Call(Box::new(HirM12FunctionCall {
            callee,
            args,
            return_ty: coblang_hir::HirType::Alphanumeric {
                byte_len: 4,
                justified: coblang_hir::JustifiedSpec::Left,
            },
            refmod: None,
            location_sym: unknown_sym,
            span: d_sp,
        }))
    }

    /// Builds synthetic arithmetic `CallFunction` and `M12Call` expressions taking fallback paths.
    ///
    /// # Arguments
    ///
    /// * `d_sp` - Expression `SourceSpan`.
    /// * `unknown_sym` - Interned non-intrinsic symbol.
    fn build_non_m20_arith_fallbacks(
        d_sp: coblang_common::SourceSpan,
        unknown_sym: SymbolId,
    ) -> [HirExpr; 6] {
        let lit_fb = HirExpr::Const {
            value: coblang_hir::HirConstValue::Bytes(b"12".to_vec()),
            span: d_sp,
        };
        [
            HirExpr::CallFunction {
                name: unknown_sym,
                args: Vec::new(),
                span: d_sp,
            },
            HirExpr::CallFunction {
                name: unknown_sym,
                args: vec![lit_fb],
                span: d_sp,
            },
            make_test_m12_call_expr(
                HirM12Callee::UserDefined {
                    external_name: unknown_sym,
                },
                Vec::new(),
                unknown_sym,
                d_sp,
            ),
            make_test_m12_call_expr(
                HirM12Callee::Intrinsic { abi_code: 9999 },
                Vec::new(),
                unknown_sym,
                d_sp,
            ),
            make_test_m12_call_expr(
                HirM12Callee::Intrinsic {
                    abi_code: IntrinsicId::Length.to_abi_code(),
                },
                Vec::new(),
                unknown_sym,
                d_sp,
            ),
            make_test_m12_call_expr(
                HirM12Callee::Intrinsic {
                    abi_code: IntrinsicId::Length.to_abi_code(),
                },
                vec![HirM12Arg::Omitted],
                unknown_sym,
                d_sp,
            ),
        ]
    }

    /// Builds synthetic display/move-source `M12Call` expressions taking `None`/`false` fallback paths.
    ///
    /// # Arguments
    ///
    /// * `d_sp` - Expression `SourceSpan`.
    /// * `unknown_sym` - Interned non-intrinsic symbol.
    fn build_non_m20_display_fallbacks(
        d_sp: coblang_common::SourceSpan,
        unknown_sym: SymbolId,
    ) -> [HirExpr; 5] {
        [
            make_test_m12_call_expr(
                HirM12Callee::UserDefined {
                    external_name: unknown_sym,
                },
                Vec::new(),
                unknown_sym,
                d_sp,
            ),
            make_test_m12_call_expr(
                HirM12Callee::Intrinsic {
                    abi_code: IntrinsicId::Trim.to_abi_code(),
                },
                Vec::new(),
                unknown_sym,
                d_sp,
            ),
            make_test_m12_call_expr(
                HirM12Callee::Intrinsic {
                    abi_code: IntrinsicId::Trim.to_abi_code(),
                },
                vec![HirM12Arg::Omitted],
                unknown_sym,
                d_sp,
            ),
            make_test_m12_call_expr(
                HirM12Callee::Intrinsic {
                    abi_code: IntrinsicId::HexOf.to_abi_code(),
                },
                Vec::new(),
                unknown_sym,
                d_sp,
            ),
            make_test_m12_call_expr(
                HirM12Callee::Intrinsic {
                    abi_code: IntrinsicId::HexOf.to_abi_code(),
                },
                vec![HirM12Arg::Omitted],
                unknown_sym,
                d_sp,
            ),
        ]
    }

    /// Exercises non-M20 `CallFunction` / `M12Call` `false`/`None` fallback arms.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Active [`CobolMlirContext`].
    /// * `hir` - Base [`ResolvedHirModule`].
    /// * `sm` - Active [`SourceMap`].
    /// * `interner` - Active [`SymbolInterner`].
    /// * `unknown_sym` - Interned non-intrinsic symbol.
    fn exercise_non_m20_call_fallbacks(
        ctx: &CobolMlirContext,
        hir: &ResolvedHirModule,
        sm: &SourceMap,
        interner: &SymbolInterner,
        unknown_sym: SymbolId,
    ) {
        let d_sp = hir.0.programs.last().map_or(
            coblang_common::SourceSpan::new(
                coblang_common::FileId::new(0),
                coblang_common::ByteOffset::new(0),
                coblang_common::ByteLength::new(0),
                coblang_common::ExpansionId::ROOT,
            ),
            |p| p.span,
        );
        let cases = build_non_m20_arith_fallbacks(d_sp, unknown_sym)
            .into_iter()
            .map(|e| (true, e))
            .chain(
                build_non_m20_display_fallbacks(d_sp, unknown_sym)
                    .into_iter()
                    .map(|e| (false, e)),
            );
        for (is_arith, expr_bad) in cases {
            let mut h_bad = hir.clone();
            h_bad.0.programs.last_mut().into_iter().for_each(|drv| {
                let sp = drv.span;
                let (dec_item, dec_ty) = drv
                    .data_items
                    .iter()
                    .find(|di| {
                        matches!(
                            di.ty,
                            coblang_hir::HirType::ZonedDecimal { scale, .. }
                                if scale != coblang_common::ScaleFactor::ZERO
                        )
                    })
                    .map_or((DataItemId::new(0), coblang_hir::HirType::Pointer), |di| {
                        (di.id, di.ty.clone())
                    });
                let fpl = coblang_hir::HirPlace {
                    item: dec_item,
                    subscripts: Vec::new(),
                    refmod: None,
                    static_offset: coblang_common::ByteOffset::new(0),
                    effective_ty: dec_ty,
                    check_mask: coblang_hir::ExceptionCheckMask::NONE,
                    span: sp,
                };
                let st = if is_arith {
                    HirStmt::AssignArith {
                        expr: expr_bad.clone(),
                        targets: vec![(fpl, coblang_hir::HirRounding::Truncate)],
                        on_size_error: Vec::new(),
                        not_on_size_error: Vec::new(),
                        span: sp,
                    }
                } else {
                    drv.entry_statements.insert(
                        0,
                        HirStmt::DisplayEnv {
                            operands: vec![expr_bad.clone()],
                            target: coblang_hir::HirEnvTargetKind::EnvironmentName,
                            span: sp,
                        },
                    );
                    HirStmt::Display {
                        operands: vec![expr_bad.clone()],
                        device: coblang_hir::HirDisplayDevice::Stdout,
                        advancing: coblang_hir::HirAdvancing::NoAdvancing,
                        span: sp,
                    }
                };
                drv.entry_statements.insert(0, st);
            });
            let _ignored = lower_hir_to_cobol_mlir(ctx, &h_bad, sm, interner);
        }
    }

    /// Appends synthetic OO class variations and exercises `compute_oo_template_bytes` size boundaries.
    ///
    /// # Arguments
    ///
    /// * `classes` - Mutable module `HirClass` list.
    /// * `sm` - Active `SourceMap`.
    /// * `ext_interner` - Active `SymbolInterner`.
    fn exercise_synthetic_oo_class_templates(
        classes: &mut Vec<coblang_hir::HirClass>,
        sm: &SourceMap,
        ext_interner: &SymbolInterner,
    ) {
        classes
            .first()
            .cloned()
            .into_iter()
            .for_each(|mut c_empty| {
                c_empty.oo_spec = None;
                c_empty.methods.clear();
                classes.push(c_empty);
            });
        classes
            .iter()
            .find(|c| {
                c.oo_spec
                    .as_ref()
                    .is_some_and(|s| s.instance_byte_size == 16)
            })
            .cloned()
            .into_iter()
            .for_each(|mut c_oversized_img| {
                c_oversized_img.oo_spec.iter_mut().for_each(|sp_mut| {
                    sp_mut.instance_byte_size = 8;
                    must(
                        super::compute_oo_template_bytes(
                            sp_mut,
                            c_oversized_img.span,
                            sm,
                            ext_interner,
                        )
                        .is_ok(),
                    );
                    sp_mut.instance_byte_size = 70_000;
                    for it in &mut sp_mut.instance_template_items {
                        it.total_byte_size = 70_000;
                        it.ty = coblang_hir::HirType::Alphanumeric {
                            byte_len: 70_000,
                            justified: coblang_hir::JustifiedSpec::Left,
                        };
                    }
                    must(
                        super::compute_oo_template_bytes(
                            sp_mut,
                            c_oversized_img.span,
                            sm,
                            ext_interner,
                        )
                        .is_ok(),
                    );
                });
            });
        classes
            .iter()
            .find(|c| {
                c.oo_spec
                    .as_ref()
                    .is_some_and(|s| !s.instance_template_items.is_empty())
            })
            .cloned()
            .into_iter()
            .for_each(|mut c_nonws| {
                c_nonws.methods.clear();
                c_nonws.oo_spec.iter_mut().for_each(|sp_mut| {
                    sp_mut.method_specs.clear();
                    for it in &mut sp_mut.instance_template_items {
                        it.section = coblang_hir::HirStorageSection::LocalStorage;
                    }
                });
                classes.push(c_nonws);
            });
    }

    /// Injects synthetic schema probes, M20 statements, and arithmetic intrinsics into the last driver program.
    ///
    /// # Arguments
    ///
    /// * `programs` - Mutable module `HirProgram` slice.
    /// * `unknown_sym` - Interned fallback symbol.
    /// * `ext_interner` - Mutable `SymbolInterner`.
    fn prepare_driver_program_for_m20_edges(
        programs: &mut [coblang_hir::HirProgram],
        unknown_sym: SymbolId,
        ext_interner: &mut SymbolInterner,
    ) {
        programs.last_mut().into_iter().for_each(|drv| {
            super::collect_odo_ids_rec(
                DataItemId::new(9999),
                drv,
                &mut std::collections::BTreeSet::new(),
            );
            super::encode_schema_node(
                DataItemId::new(9999),
                0,
                0,
                true,
                drv,
                ext_interner,
                &mut Vec::new(),
            );
            inject_synthetic_m20_stmts(drv, unknown_sym);
            drv.data_items
                .iter()
                .find(|di| matches!(di.ty, coblang_hir::HirType::Group { .. }))
                .cloned()
                .into_iter()
                .for_each(|mut empty_grp| {
                    let empty_id =
                        DataItemId::new(u32::try_from(drv.data_items.len()).unwrap_or(0));
                    empty_grp.id = empty_id;
                    empty_grp.parent = None;
                    drv.data_items.push(empty_grp);
                    super::encode_schema_node(
                        empty_id,
                        0,
                        0,
                        true,
                        drv,
                        ext_interner,
                        &mut Vec::new(),
                    );
                });
            inject_synthetic_arith_exprs(drv, ext_interner);
        });
    }

    /// Exercises all XML special registers, `TRIM`/`HEX-OF`/`LENGTH`/`BYTE-LENGTH`/`NUMVAL`/`NUMVAL-C`,
    /// `XML`/`JSON` option permutations, OO comparisons, and `HirExpr::CallFunction` / `M12Call` fallbacks.
    #[test]
    fn m20_mlir_registers_intrinsics_markup_and_oo_branches() {
        let mut dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        let _ignored = dcfg.feature_rules.insert(
            coblang_diag::FeatureRuleKey::OoCobol,
            FeatureDisposition::Ok,
        );
        dcfg.xml_parse_mode = XmlParseMode::Compat;
        dcfg.dpc_in_data = DpcInDataMode::All;
        must(
            lower_src(
                "IDENTIFICATION DIVISION.\nPROGRAM-ID. NOOO.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
                &dcfg,
            )
            .is_some(),
        );
        let mut dcfg_xmlss = DialectConfig::for_dialect(Dialect::Gnu);
        let _ignored = dcfg_xmlss.feature_rules.insert(
            coblang_diag::FeatureRuleKey::OoCobol,
            FeatureDisposition::Ok,
        );
        let period_src = M20_TEST_SRC
            .replace("DECIMAL-POINT IS COMMA.", "")
            .replace("PIC 99,99.", "PIC 99.99.");
        must(lower_src(&period_src, &dcfg_xmlss).is_some());

        let out = lower_src(M20_TEST_SRC, &dcfg);
        must(out.is_some());

        let _ignored = out.map(|(mut hir, sm, interner)| {
            let mut ext_interner = interner;
            let unknown_sym = ext_interner.intern("UNKNOWNFN").unwrap_or(SymbolId::new(0));
            exercise_synthetic_oo_class_templates(&mut hir.0.classes, &sm, &ext_interner);
            prepare_driver_program_for_m20_edges(
                &mut hir.0.programs,
                unknown_sym,
                &mut ext_interner,
            );

            let ctx = CobolMlirContext::new();
            let cob_opt = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &ext_interner).ok();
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
            let mut hir_w32 = hir.clone();
            hir_w32.0.pointer_width = coblang_common::PointerByteWidth::Bytes4;
            must(lower_hir_to_cobol_mlir(&ctx, &hir_w32, &sm, &ext_interner).is_ok());
            exercise_synthetic_m20_stmt_guards(&ctx, &hir, &sm, &ext_interner);
            exercise_non_m20_call_fallbacks(&ctx, &hir, &sm, &ext_interner, unknown_sym);
            exercise_m20_split_intrinsics_and_oo_edges(&ctx, &hir, &sm, &ext_interner);
            exercise_m20_oo_template_and_deferred_errors(&ctx, &hir, &sm, &mut ext_interner);
        });
    }

    /// Exercises `EXCEPTION-OBJECT`/`MCS-STATUS`, `LENGTH`/`BYTE-LENGTH` on UTF-8/National, `Bit` M20 arms, `BY CONTENT`, and `Bytes4` inline invoke handles.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Active [`CobolMlirContext`].
    /// * `hir` - Base lowered [`ResolvedHirModule`].
    /// * `sm` - Active [`SourceMap`].
    /// * `interner` - Active [`SymbolInterner`].
    fn exercise_m20_split_intrinsics_and_oo_edges(
        ctx: &CobolMlirContext,
        hir: &ResolvedHirModule,
        sm: &SourceMap,
        interner: &SymbolInterner,
    ) {
        must(super::m20_special_reg_id("EXCEPTION-OBJECT") == Some(11));
        must(super::m20_special_reg_id("MCS-STATUS") == Some(12));
        let mut h_ext = hir.clone();
        for drv in h_ext.0.programs.iter_mut().rev().take(1) {
            let sp = drv.span;
            let zero_e = HirExpr::Const {
                value: coblang_hir::HirConstValue::Figurative(coblang_hir::HirFigurative::Zero),
                span: sp,
            };
            let base_pl = coblang_hir::HirPlace {
                item: DataItemId::new(0),
                subscripts: Vec::new(),
                refmod: None,
                static_offset: coblang_common::ByteOffset::ZERO,
                effective_ty: coblang_hir::HirType::Alphanumeric {
                    byte_len: 4,
                    justified: coblang_hir::JustifiedSpec::Left,
                },
                check_mask: coblang_hir::ExceptionCheckMask::NONE,
                span: sp,
            };
            let u8_ty = coblang_hir::HirType::Utf8Chars {
                max_chars: 4,
                byte_len: 16,
            };
            let u8_pl = coblang_hir::HirPlace {
                effective_ty: u8_ty.clone(),
                ..base_pl.clone()
            };
            let u8_rm_pl = coblang_hir::HirPlace {
                refmod: Some(coblang_hir::HirRefMod {
                    offset: Box::new(zero_e.clone()),
                    length: None,
                }),
                effective_ty: u8_ty,
                ..base_pl.clone()
            };
            let nat_pl = coblang_hir::HirPlace {
                effective_ty: coblang_hir::HirType::National {
                    char_len: 2,
                    justified: coblang_hir::JustifiedSpec::Left,
                },
                ..base_pl.clone()
            };
            for (id, pl) in [
                (IntrinsicId::Length, u8_pl.clone()),
                (IntrinsicId::Length, u8_rm_pl),
                (IntrinsicId::Length, nat_pl),
                (IntrinsicId::Length, base_pl.clone()),
                (IntrinsicId::ByteLength, u8_pl),
            ] {
                let call_e = HirExpr::M12Call(Box::new(HirM12FunctionCall {
                    callee: HirM12Callee::Intrinsic {
                        abi_code: id.to_abi_code(),
                    },
                    args: vec![HirM12Arg::RawStoragePlace(pl)],
                    refmod: None,
                    return_ty: coblang_hir::HirType::Alphanumeric {
                        byte_len: 4,
                        justified: coblang_hir::JustifiedSpec::Left,
                    },
                    location_sym: SymbolId::new(0),
                    span: sp,
                }));
                drv.entry_statements.insert(
                    0,
                    HirStmt::AssignArith {
                        expr: call_e,
                        targets: vec![(base_pl.clone(), coblang_hir::HirRounding::Truncate)],
                        on_size_error: Vec::new(),
                        not_on_size_error: Vec::new(),
                        span: sp,
                    },
                );
            }
            inject_m20_bit_and_oo_edges(drv, &base_pl, &zero_e);
        }
        must(lower_hir_to_cobol_mlir(ctx, &h_ext, sm, interner).is_ok());
        h_ext.0.pointer_width = coblang_common::PointerByteWidth::Bytes4;
        must(lower_hir_to_cobol_mlir(ctx, &h_ext, sm, interner).is_ok());
    }

    /// Appends `HirM20Expr::Bit`, `OoInlineInvoke` `ObjectRef`, `BY CONTENT`, and `TxControl` statements to `drv`.
    ///
    /// # Arguments
    ///
    /// * `drv` - Mutable driver [`coblang_hir::HirProgram`].
    /// * `base_pl` - Reusable Working-Storage [`coblang_hir::HirPlace`].
    /// * `zero_e` - Zero [`HirExpr`].
    fn inject_m20_bit_and_oo_edges(
        drv: &mut coblang_hir::HirProgram,
        base_pl: &coblang_hir::HirPlace,
        zero_e: &HirExpr,
    ) {
        let sp = drv.span;
        let bit_e = HirExpr::M20(Box::new(coblang_hir::HirM20Expr::Bit(Box::new(
            coblang_hir::HirBitExpr::Literal {
                bits: vec![b'1'],
                span: sp,
            },
        ))));
        let self_e = HirExpr::M20(Box::new(coblang_hir::HirM20Expr::OoSelf { span: sp }));
        let inline_obj = HirExpr::M20(Box::new(coblang_hir::HirM20Expr::OoInlineInvoke(Box::new(
            coblang_hir::HirOoInlineInvokeExpr {
                receiver: coblang_hir::HirOoReceiver::ObjectExpr(bit_e.clone()),
                method_name: HirExpr::Const {
                    value: coblang_hir::HirConstValue::Bytes(b"EM1".to_vec()),
                    span: sp,
                },
                args: vec![
                    coblang_hir::HirCallArg::ByContent(HirExpr::Place(base_pl.clone())),
                    coblang_hir::HirCallArg::ByContent(HirExpr::Const {
                        value: coblang_hir::HirConstValue::Bytes(b"AB".to_vec()),
                        span: sp,
                    }),
                    coblang_hir::HirCallArg::ByValue(zero_e.clone()),
                ],
                return_ty: coblang_hir::HirType::ObjectRef { class_sym: None },
                span: sp,
            },
        ))));
        drv.entry_statements.insert(
            0,
            HirStmt::Display {
                operands: vec![bit_e.clone()],
                device: coblang_hir::HirDisplayDevice::Stdout,
                advancing: coblang_hir::HirAdvancing::NoAdvancing,
                span: sp,
            },
        );
        drv.entry_statements.insert(
            0,
            HirStmt::AssignArith {
                expr: bit_e.clone(),
                targets: vec![(base_pl.clone(), coblang_hir::HirRounding::Truncate)],
                on_size_error: Vec::new(),
                not_on_size_error: Vec::new(),
                span: sp,
            },
        );
        drv.entry_statements.insert(
            0,
            HirStmt::If {
                cond: coblang_hir::HirCondition::Compare {
                    op: coblang_hir::HirRelOp::Eq,
                    lhs: bit_e,
                    rhs: inline_obj.clone(),
                },
                then_body: vec![HirStmt::M20(Box::new(coblang_hir::HirM20Stmt::OoSetRef(
                    Box::new((base_pl.clone(), inline_obj, sp)),
                )))],
                else_body: vec![
                    HirStmt::M20(Box::new(coblang_hir::HirM20Stmt::OoSetRef(Box::new((
                        base_pl.clone(),
                        self_e.clone(),
                        sp,
                    ))))),
                    HirStmt::If {
                        cond: coblang_hir::HirCondition::Compare {
                            op: coblang_hir::HirRelOp::Ne,
                            lhs: self_e,
                            rhs: zero_e.clone(),
                        },
                        then_body: Vec::new(),
                        else_body: Vec::new(),
                        span: sp,
                    },
                ],
                span: sp,
            },
        );
        for kind in [
            coblang_hir::HirTxControlKind::Commit,
            coblang_hir::HirTxControlKind::Rollback,
        ] {
            drv.entry_statements.insert(
                0,
                HirStmt::M20(Box::new(coblang_hir::HirM20Stmt::TxControl(
                    coblang_hir::HirTxControlStmt { kind, span: sp },
                ))),
            );
        }
    }

    /// Exercises OO template `VALUE` encoding errors and deferred-error propagation in `--lib`.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Active [`CobolMlirContext`].
    /// * `hir` - Base lowered [`ResolvedHirModule`].
    /// * `sm` - Active [`SourceMap`].
    /// * `interner` - Mutable [`SymbolInterner`].
    fn exercise_m20_oo_template_and_deferred_errors(
        ctx: &CobolMlirContext,
        hir: &ResolvedHirModule,
        sm: &SourceMap,
        interner: &mut SymbolInterner,
    ) {
        let bad_flt = interner.intern("NOT_A_FLOAT").unwrap_or(SymbolId::new(0));
        let mut bad_oo = hir.clone();
        for cls in &mut bad_oo.0.classes {
            cls.oo_spec.iter_mut().for_each(|sp_mut| {
                for it in sp_mut.instance_template_items.iter_mut().take(1) {
                    it.section = coblang_hir::HirStorageSection::WorkingStorage;
                    it.ty = coblang_hir::HirType::ZonedDecimal {
                        digits: coblang_common::DigitCount::ONE,
                        scale: coblang_common::ScaleFactor::ZERO,
                        sign: coblang_hir::NumericSignSpec::Unsigned,
                        blank_zero: coblang_hir::BlankZeroSpec::RetainZero,
                    };
                    it.initial_value = Some(coblang_hir::HirConstValue::Float(bad_flt));
                }
            });
        }
        must(lower_hir_to_cobol_mlir(ctx, &bad_oo, sm, interner).is_err());

        let mut bad_pl_hir = hir.clone();
        for drv in bad_pl_hir.0.programs.iter_mut().rev().take(1) {
            let sp = drv.span;
            let unresolved = coblang_hir::HirPlace {
                item: DataItemId::new(99_999),
                subscripts: Vec::new(),
                refmod: None,
                static_offset: coblang_common::ByteOffset::ZERO,
                effective_ty: coblang_hir::HirType::Alphanumeric {
                    byte_len: 1,
                    justified: coblang_hir::JustifiedSpec::Left,
                },
                check_mask: coblang_hir::ExceptionCheckMask::NONE,
                span: sp,
            };
            drv.entry_statements.insert(
                0,
                HirStmt::Display {
                    operands: vec![HirExpr::Place(unresolved)],
                    device: coblang_hir::HirDisplayDevice::Stdout,
                    advancing: coblang_hir::HirAdvancing::NoAdvancing,
                    span: sp,
                },
            );
        }
        must(lower_hir_to_cobol_mlir(ctx, &bad_pl_hir, sm, interner).is_err());
    }
}
