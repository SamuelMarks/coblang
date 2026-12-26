//! Cohesive `cancel_and_chain` submodule for `lower_m11`.

use super::arg_marshaling::{
    build_fd_x91_bridge_common, combine_meta_len_and_hi, is_group_place,
    pack_explicit_attr_hi_bits, parse_decimal_const_mantissa, prog_uses_big_endian_binary,
};
use super::pointers_and_alloc::{any_len_global_sym, collect_prog_any_length_item_ids};
use super::{
    ByValCopyMode, FdX91BridgeCommon, emit_entry_seed_alloca, emit_ptr_to_i64,
    place_has_dynamic_odo,
};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_spec_slice, emit_storage_ptr, eval_expr_as_i64, eval_expr_as_i64_ok,
    finish_ok, keep_ok, keep_unit, lower_intrinsic_as_move_source, lower_place_view_allow_null_ok,
    lower_place_view_ok, lower_stmt_ok,
};
use crate::ops::{CobolSetReturnCodeOp, RtDispatchTarget, llvm_ptr_type};
use coblang_common::{ByteLength, ByteOffset, DigitCount, Result, ScaleFactor, SourceSpan};
use coblang_hir::{
    BinaryEndianness, DataCategory, HirCallArg, HirCallReturning, HirCallSpec, HirConstValue,
    HirExpr, HirFigurative, HirPlace, HirType, Signedness, TruncationPolicy,
};
use coblang_rt_core::field_ops::RuntimeMoveSourceKind;
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::{IntegerAttribute, TypeAttribute};
use melior::ir::block::BlockLike;
use melior::ir::r#type::{IntegerType, Type};
use melior::ir::{Block, Location, Region, RegionLike, Value};

/// Emits the `80`-byte `ILP32` `CobFile` + `CobX91FileBridge` stack descriptor.
///
/// # Arguments
///
/// * `common` - Pre-built `FdX91BridgeCommon` handles.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_fd_x91_bridge_ilp32<'ctx, 'b, 'e: 'b>(
    common: &FdX91BridgeCommon<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let bridge_ptr = emit_entry_seed_alloca(10, i64_ty, prog_ctx, state, loc);
    let (org_code, acc_code, opt_word) = common.mode_codes;
    let flags32: u64 = org_code | (acc_code << 8);
    let words64_for_32 = [
        emit_ptr_to_i64(common.sel_ptr, block, prog_ctx, state, loc),
        emit_ptr_to_i64(common.status_ptr, block, prog_ctx, state, loc),
        emit_ptr_to_i64(common.assign_fld_ptr, block, prog_ctx, state, loc),
        emit_ptr_to_i64(common.rec_fld_ptr, block, prog_ctx, state, loc),
        common.z64,
        common.rec_bounds.0,
        common.rec_bounds.1,
        emit_i64(-1, block, prog_ctx, state, loc),
        emit_i64(flags32.cast_signed(), block, prog_ctx, state, loc),
        emit_i64(opt_word.cast_signed(), block, prog_ctx, state, loc),
        emit_i64(0x4252_4447, block, prog_ctx, state, loc),
        emit_i64(0x5839_3146, block, prog_ctx, state, loc),
        emit_i64(common.is_line_seq, block, prog_ctx, state, loc),
        common.z64,
        emit_ptr_to_i64(common.spec_slice.0, block, prog_ctx, state, loc),
        common.spec_slice.1,
        emit_ptr_to_i64(common.dyn_assign.0, block, prog_ctx, state, loc),
        common.dyn_assign.1,
        emit_ptr_to_i64(common.status_ptr, block, prog_ctx, state, loc),
        common.z64,
    ];
    for (idx, w64) in words64_for_32.into_iter().enumerate() {
        let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
        let w32 = append_val(
            block,
            arith::trunci(w64, i32_ty, loc),
            prog_ctx.fallback_val,
        );
        let slot = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, bridge_ptr, &[idx_v], i32_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            w32,
            slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    let bridge_bytes = emit_i64(80, block, prog_ctx, state, loc);
    let alpha_ty = HirType::Alphanumeric {
        byte_len: 80,
        justified: coblang_hir::JustifiedSpec::Left,
    };
    let hi = pack_explicit_attr_hi_bits(&alpha_ty, true, 0, ByValCopyMode::DirectWord);
    let mw = combine_meta_len_and_hi(bridge_bytes, hi, block, prog_ctx, state, loc);
    (emit_ptr_to_i64(bridge_ptr, block, prog_ctx, state, loc), mw)
}

/// Emits the `128`-byte `LP64` `CobFile` + `CobX91FileBridge` stack descriptor.
///
/// # Arguments
///
/// * `common` - Pre-built `FdX91BridgeCommon` handles.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_fd_x91_bridge_lp64<'ctx, 'b, 'e: 'b>(
    common: &FdX91BridgeCommon<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let (org_code, acc_code, opt_word) = common.mode_codes;
    let fd_and_flags: u64 = 0xFFFF_FFFF_u64 | (org_code << 32) | (acc_code << 40);
    let bridge_ptr = emit_entry_seed_alloca(16, i64_ty, prog_ctx, state, loc);
    let magic = emit_i64(
        0x5839_3146_4252_4447_u64.cast_signed(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let is_ls = emit_i64(common.is_line_seq, block, prog_ctx, state, loc);
    let words = [
        emit_ptr_to_i64(common.sel_ptr, block, prog_ctx, state, loc),
        emit_ptr_to_i64(common.status_ptr, block, prog_ctx, state, loc),
        emit_ptr_to_i64(common.assign_fld_ptr, block, prog_ctx, state, loc),
        emit_ptr_to_i64(common.rec_fld_ptr, block, prog_ctx, state, loc),
        common.z64,
        common.rec_bounds.0,
        common.rec_bounds.1,
        emit_i64(fd_and_flags.cast_signed(), block, prog_ctx, state, loc),
        emit_i64(opt_word.cast_signed(), block, prog_ctx, state, loc),
        magic,
        is_ls,
        emit_ptr_to_i64(common.spec_slice.0, block, prog_ctx, state, loc),
        common.spec_slice.1,
        emit_ptr_to_i64(common.dyn_assign.0, block, prog_ctx, state, loc),
        common.dyn_assign.1,
        emit_ptr_to_i64(common.status_ptr, block, prog_ctx, state, loc),
    ];
    for (idx, w) in words.into_iter().enumerate() {
        let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
        let slot = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, bridge_ptr, &[idx_v], i64_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            w,
            slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    let bridge_bytes = emit_i64(128, block, prog_ctx, state, loc);
    let alpha_ty = HirType::Alphanumeric {
        byte_len: 128,
        justified: coblang_hir::JustifiedSpec::Left,
    };
    let hi = pack_explicit_attr_hi_bits(&alpha_ty, true, 0, ByValCopyMode::DirectWord);
    let mw = combine_meta_len_and_hi(bridge_bytes, hi, block, prog_ctx, state, loc);
    (emit_ptr_to_i64(bridge_ptr, block, prog_ctx, state, loc), mw)
}

/// Materializes a target-ABI `CobFile` + `CobX91FileBridge` (`80` bytes on `ILP32`, `128` bytes on `LP64`)
///
/// descriptor on stack so `CALL ... USING file-name` satisfies both C `cob_file *` routines
/// (`0030_call_using_file_name`) and `X"91"` functions `46`–`49` (`0083`, `0084`).
///
/// # Arguments
///
/// * `fid_idx` - File-connector index in `prog_ctx.prog.files`.
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if dynamic `ASSIGN` slice lowering fails.
pub(super) fn lower_fd_x91_bridge_arg<'ctx, 'b, 'e: 'b>(
    fid_idx: usize,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let Some(fc) = prog_ctx.prog.files.get(fid_idx) else {
        let z = emit_i64(0, block, prog_ctx, state, loc);
        return Ok((z, z));
    };
    let common = build_fd_x91_bridge_common(fc, span, block, prog_ctx, state, loc);
    if state.pointer_width == coblang_common::PointerByteWidth::Bytes4 {
        return Ok(emit_fd_x91_bridge_ilp32(
            &common, block, prog_ctx, state, loc,
        ));
    }
    finish_ok(
        emit_fd_x91_bridge_lp64(&common, block, prog_ctx, state, loc),
        state,
    )
}

/// Resolves the dynamic `ANY LENGTH` byte size when `pl` is an unsubscripted `ANY LENGTH` formal
/// parameter, or returns `default_len` otherwise.
///
/// # Arguments
///
/// * `pl` - Inspected [`HirPlace`].
/// * `default_len` - Static/ODO length SSA value.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if resolving the `ANY LENGTH` global storage pointer fails.
pub(crate) fn effective_place_call_len<'ctx, 'b, 'e: 'b>(
    pl: &HirPlace,
    default_len: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    if !pl.subscripts.is_empty() || pl.refmod.is_some() {
        return Ok(default_len);
    }
    let item_u32 = pl.item.as_u32();
    if !collect_prog_any_length_item_ids(prog_ctx.prog).contains(&item_u32) {
        return Ok(default_len);
    }
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let gsym = any_len_global_sym(prog_ctx.prog.id.as_u32(), item_u32);
    let gptr = emit_storage_ptr(&gsym, 0, 8, block, prog_ctx, state, loc);
    finish_ok(
        append_val(
            block,
            llvm::load(raw, gptr, i64_ty, loc, llvm::LoadStoreOptions::new()),
            prog_ctx.fallback_val,
        ),
        state,
    )
}

/// Lowers a single [`HirCallArg`] into `(ptr_word_i64, meta_word_i64)`.
///
/// # Arguments
///
/// * `arg` - Single [`HirCallArg`].
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if argument expression, place view, or temporary buffer lowering fails.
pub(crate) fn lower_single_call_arg<'ctx, 'b, 'e: 'b>(
    arg: &HirCallArg,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    match arg {
        HirCallArg::Omitted => {
            let z = emit_i64(0, block, prog_ctx, state, loc);
            Ok((z, z))
        }
        HirCallArg::ByReference(pl) => {
            let v = lower_place_view_allow_null_ok(pl, block, prog_ctx, state);
            let eff_len = keep_ok(
                effective_place_call_len(pl, v.len_i64, block, prog_ctx, state, loc),
                prog_ctx.fallback_val,
                state,
            );
            let pw = emit_ptr_to_i64(v.ptr, block, prog_ctx, state, loc);
            let hi = pack_explicit_attr_hi_bits(
                &v.spec.desc.ty,
                is_group_place(pl, prog_ctx),
                0,
                ByValCopyMode::DirectWord,
            );
            let mw = combine_meta_len_and_hi(eff_len, hi, block, prog_ctx, state, loc);
            finish_ok((pw, mw), state)
        }
        HirCallArg::ByContent(expr) => lower_by_content_call_arg(expr, block, prog_ctx, state, loc),
        HirCallArg::ByValue(expr) => lower_by_value_call_arg(expr, block, prog_ctx, state, loc),
    }
}

/// Allocates an `(len + 1)`-byte temporary stack buffer and copies `src_slice` with a trailing NUL byte.
///
/// # Arguments
///
/// * `src_slice` - Source `(ptr, len_i64)` byte slice.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn alloc_and_copy_by_content_nul_slice<'ctx, 'b, 'e: 'b>(
    src_slice: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let one64 = emit_i64(1, block, prog_ctx, state, loc);
    let alloc_len = append_val(
        block,
        arith::addi(src_slice.1, one64, loc),
        prog_ctx.fallback_val,
    );
    let tmp = append_val(
        block,
        llvm::alloca(
            raw,
            alloc_len,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
        ),
        prog_ctx.fallback_val,
    );
    keep_unit(
        emit_memcpy_with_trailing_nul(tmp, src_slice.0, src_slice.1, block, prog_ctx, state, loc),
        state,
    );
    tmp
}

/// Returns `true` when `name` resolves to a string-producing legacy `HirExpr::CallFunction` intrinsic.
///
/// # Arguments
///
/// * `name` - Canonical intrinsic symbol id.
/// * `state` - Module lowering state.
pub(super) fn is_by_content_str_intrinsic(
    name: coblang_common::SymbolId,
    state: &ModuleLowerState<'_, '_>,
) -> bool {
    state.interner.resolve_canonical(name).is_ok_and(|fn_name| {
        matches!(
            fn_name,
            "TRIM"
                | "UPPER-CASE"
                | "LOWER-CASE"
                | "REVERSE"
                | "CHAR"
                | "CONCAT"
                | "CONCATENATE"
                | "SUBSTITUTE"
                | "SUBSTITUTE-CASE"
                | "WHEN-COMPILED"
                | "CURRENT-DATE"
                | "MODULE-NAME"
                | "MODULE-ID"
                | "MODULE-CALLER-ID"
                | "MODULE-SOURCE"
                | "MODULE-PATH"
                | "MODULE-FORMATTED-DATE"
                | "EXCEPTION-FILE"
                | "EXCEPTION-LOCATION"
                | "EXCEPTION-STATEMENT"
                | "EXCEPTION-STATUS"
                | "LOCALE-DATE"
                | "LOCALE-TIME"
        )
    })
}

/// Lowers a `BY CONTENT` byte-string literal or synthetic `__COBLANG_FD_ARG__` file-connector bridge.
///
/// # Arguments
///
/// * `raw_b` - Raw literal bytes.
/// * `span` - Literal source span.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `FD` bridge lowering fails.
pub(super) fn lower_by_content_bytes_const_arg<'ctx, 'b, 'e: 'b>(
    raw_b: &[u8],
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    if let Some(tail) = raw_b.strip_prefix(b"__COBLANG_FD_ARG__\0")
        && let Ok(le4) = <[u8; 4]>::try_from(tail)
    {
        let fid_idx = u32::from_le_bytes(le4) as usize;
        return lower_fd_x91_bridge_arg(fid_idx, span, block, prog_ctx, state, loc);
    }
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let mut nul_b = Vec::with_capacity(raw_b.len() + 1);
    nul_b.extend_from_slice(raw_b);
    nul_b.push(0);
    let (c_ptr, c_len) = emit_const_slice(&nul_b, block, prog_ctx, state, loc);
    let tmp = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            c_len,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
        ),
        prog_ctx.fallback_val,
    );
    keep_unit(
        emit_raw_memcpy(tmp, c_ptr, c_len, block, prog_ctx, state, loc),
        state,
    );
    let logical_len = emit_i64(
        i64::try_from(raw_b.len()).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let alpha_ty = HirType::Alphanumeric {
        byte_len: u32::try_from(raw_b.len().max(1)).unwrap_or(1),
        justified: coblang_hir::JustifiedSpec::Left,
    };
    let hi = pack_explicit_attr_hi_bits(&alpha_ty, false, 3 | 4, ByValCopyMode::DirectWord);
    let mw = combine_meta_len_and_hi(logical_len, hi, block, prog_ctx, state, loc);
    Ok((emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw))
}

/// Lowers a `BY CONTENT ADDRESS OF place` call argument into `(temp_ptr_word, meta_word)`.
///
/// # Arguments
///
/// * `place` - Target `HirPlace` of `ADDRESS OF`.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn lower_by_content_address_of_arg<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let v = lower_place_view_allow_null_ok(place, block, prog_ctx, state);
    let one64 = emit_i64(1, block, prog_ctx, state, loc);
    let ptr_bytes = emit_i64(
        i64::from(state.pointer_width.as_u32()),
        block,
        prog_ctx,
        state,
        loc,
    );
    let tmp = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            one64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(ptr_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let _ignored = block.append_operation(llvm::store(
        raw,
        v.ptr,
        tmp,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let hi = pack_explicit_attr_hi_bits(&HirType::Pointer, false, 1 | 4, ByValCopyMode::DirectWord);
    let mw = combine_meta_len_and_hi(ptr_bytes, hi, block, prog_ctx, state, loc);
    (emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw)
}

/// Lowers a numeric or arithmetic `BY CONTENT` expression into a 4-byte binary temporary slot.
///
/// # Arguments
///
/// * `expr` - Numeric or arithmetic `HirExpr`.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if integer expression evaluation fails.
pub(super) fn lower_by_content_numeric_expr_arg<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let use_be = prog_uses_big_endian_binary(prog_ctx) && !state.target_endianness.is_big_endian();
    let (val32, is_unsigned_len) = if let HirExpr::Const {
        value: HirConstValue::Decimal { text, .. },
        ..
    } = expr
    {
        let (mant, _, _) = parse_decimal_const_mantissa(*text, state);
        let [b0, b1, b2, b3, ..] = mant.to_le_bytes();
        let raw32 = i32::from_le_bytes([b0, b1, b2, b3]);
        let encoded = if use_be { raw32.swap_bytes() } else { raw32 };
        (emit_i32(encoded, block, prog_ctx, state, loc), false)
    } else {
        let val64 = eval_expr_as_i64(expr, block, prog_ctx, state)?;
        let v32 = append_val(
            block,
            arith::trunci(val64, i32_ty, loc),
            prog_ctx.fallback_val,
        );
        let encoded = if use_be {
            append_val(
                block,
                llvm::intr_bswap(v32, i32_ty, loc),
                prog_ctx.fallback_val,
            )
        } else {
            v32
        };
        (
            encoded,
            matches!(expr, HirExpr::LengthOf(pl) if place_has_dynamic_odo(pl.item, &prog_ctx.prog.data_items)),
        )
    };
    let four64 = emit_i64(4, block, prog_ctx, state, loc);
    let tmp = emit_entry_seed_alloca(4, i8_ty, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        raw,
        val32,
        tmp,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let lit_ty = HirType::BinaryInt {
        byte_width: 4,
        digits: DigitCount::try_new(9).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: if is_unsigned_len {
            Signedness::Unsigned
        } else {
            Signedness::Signed
        },
        endian: if use_be {
            BinaryEndianness::BigEndian
        } else {
            BinaryEndianness::Native
        },
        trunc: TruncationPolicy::TruncateToPic,
    };
    let hi = pack_explicit_attr_hi_bits(&lit_ty, false, 1 | 4, ByValCopyMode::DirectWord);
    let mw = combine_meta_len_and_hi(four64, hi, block, prog_ctx, state, loc);
    finish_ok(
        (emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw),
        state,
    )
}

/// Lowers a `BY CONTENT` `HirPlace` call argument into `(temp_buf_ptr_word, meta_word)`.
///
/// # Arguments
///
/// * `pl` - Source `HirPlace`.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn lower_by_content_place_arg<'ctx, 'b, 'e: 'b>(
    pl: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let v = lower_place_view_ok(pl, block, prog_ctx, state);
    let eff_len = keep_ok(
        effective_place_call_len(pl, v.len_i64, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let tmp = alloc_and_copy_by_content_nul_slice((v.ptr, eff_len), block, prog_ctx, state, loc);
    let hi = pack_explicit_attr_hi_bits(
        &v.spec.desc.ty,
        is_group_place(pl, prog_ctx),
        3,
        ByValCopyMode::DirectWord,
    );
    let mw = combine_meta_len_and_hi(eff_len, hi, block, prog_ctx, state, loc);
    (emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw)
}

/// Lowers a `BY CONTENT` call argument expression into `(temp_buf_ptr_word, byte_len)`.
///
/// # Arguments
///
/// * `expr` - `BY CONTENT` `HirExpr`.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `FD` bridge or numeric expression lowering fails.
pub(super) fn lower_by_content_call_arg<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let fb = prog_ctx.fallback_val;
    let fb5 = (fb, fb, fb, fb, fb);
    match expr {
        HirExpr::Place(pl) => Ok(lower_by_content_place_arg(pl, block, prog_ctx, state, loc)),
        HirExpr::Const {
            value: HirConstValue::Bytes(raw_b),
            span,
        } => lower_by_content_bytes_const_arg(raw_b, *span, block, prog_ctx, state, loc),
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Null),
            ..
        } => {
            let z = emit_i64(0, block, prog_ctx, state, loc);
            Ok((z, z))
        }
        HirExpr::CallFunction {
            name,
            args,
            span: fn_sp,
        } if is_by_content_str_intrinsic(*name, state) => {
            let (_, ptr, len_i64, _, _) = keep_ok(
                lower_intrinsic_as_move_source(*name, args, *fn_sp, block, prog_ctx, state, loc),
                fb5,
                state,
            );
            let tmp =
                alloc_and_copy_by_content_nul_slice((ptr, len_i64), block, prog_ctx, state, loc);
            let alpha_ty = HirType::Alphanumeric {
                byte_len: 1,
                justified: coblang_hir::JustifiedSpec::Left,
            };
            let hi = pack_explicit_attr_hi_bits(&alpha_ty, false, 3, ByValCopyMode::DirectWord);
            let mw = combine_meta_len_and_hi(len_i64, hi, block, prog_ctx, state, loc);
            Ok((emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw))
        }
        HirExpr::M12Call(c)
            if !matches!(
                c.return_ty.category(),
                DataCategory::Numeric | DataCategory::Index
            ) =>
        {
            let (_, ptr, len_i64, _, _) = keep_ok(
                crate::lower_m12::lower_m12_call_move_source(c, block, prog_ctx, state, loc),
                fb5,
                state,
            );
            let tmp =
                alloc_and_copy_by_content_nul_slice((ptr, len_i64), block, prog_ctx, state, loc);
            let hi = pack_explicit_attr_hi_bits(&c.return_ty, false, 0, ByValCopyMode::DirectWord);
            let mw = combine_meta_len_and_hi(len_i64, hi, block, prog_ctx, state, loc);
            Ok((emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw))
        }
        HirExpr::AddressOf(place) => Ok(lower_by_content_address_of_arg(
            place, block, prog_ctx, state, loc,
        )),
        other => lower_by_content_numeric_expr_arg(other, block, prog_ctx, state, loc),
    }
}

/// Lowers a `BY VALUE` [`HirPlace`] call argument into `(word_i64, meta_word_i64)`.
///
/// # Arguments
///
/// * `expr` - Enclosing `HirExpr::Place`.
/// * `pl` - Referenced [`HirPlace`].
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>))` when validation, decoding, or execution fails.
pub(super) fn lower_by_value_place_arg<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    pl: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let v = lower_place_view_ok(pl, block, prog_ctx, state);
    if matches!(v.spec.desc.ty, HirType::Pointer | HirType::ProgramPointer) {
        let p_val = append_val(
            block,
            llvm::load(raw, v.ptr, ptr_ty, loc, llvm::LoadStoreOptions::new()),
            prog_ctx.fallback_val,
        );
        let ptr_bytes = emit_i64(
            i64::from(state.pointer_width.as_u8()),
            block,
            prog_ctx,
            state,
            loc,
        );
        let hi = pack_explicit_attr_hi_bits(&v.spec.desc.ty, false, 2, ByValCopyMode::DirectWord);
        let mw = combine_meta_len_and_hi(ptr_bytes, hi, block, prog_ctx, state, loc);
        return Ok((emit_ptr_to_i64(p_val, block, prog_ctx, state, loc), mw));
    }
    if v.spec.desc.ty == HirType::Index {
        let n64 = eval_expr_as_i64_ok(expr, block, prog_ctx, state);
        let pw_u8 = state.pointer_width.as_u8();
        let val_ty = HirType::BinaryInt {
            byte_width: pw_u8,
            digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        };
        let ptr_bytes = emit_i64(i64::from(pw_u8), block, prog_ctx, state, loc);
        let hi = pack_explicit_attr_hi_bits(&val_ty, false, 2, ByValCopyMode::DirectWord);
        let mw = combine_meta_len_and_hi(ptr_bytes, hi, block, prog_ctx, state, loc);
        return Ok((n64, mw));
    }
    if let HirType::BinaryInt {
        digits,
        scale,
        sign,
        endian,
        trunc,
        byte_width,
    } = v.spec.desc.ty
    {
        let n64 = eval_expr_as_i64_ok(expr, block, prog_ctx, state);
        let val_ty = HirType::BinaryInt {
            byte_width,
            digits,
            scale,
            sign,
            endian,
            trunc,
        };
        let hi = pack_explicit_attr_hi_bits(&val_ty, false, 2, ByValCopyMode::DirectWord);
        let mw = combine_meta_len_and_hi(v.len_i64, hi, block, prog_ctx, state, loc);
        return Ok((n64, mw));
    }
    let eff_len = keep_ok(
        effective_place_call_len(pl, v.len_i64, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let tmp = append_val(
        block,
        llvm::alloca(
            raw,
            eff_len,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
        ),
        prog_ctx.fallback_val,
    );
    keep_unit(
        emit_raw_memcpy(tmp, v.ptr, eff_len, block, prog_ctx, state, loc),
        state,
    );
    let hi = pack_explicit_attr_hi_bits(
        &v.spec.desc.ty,
        is_group_place(pl, prog_ctx),
        2,
        ByValCopyMode::CopyBufferPtr,
    );
    let mw = combine_meta_len_and_hi(eff_len, hi, block, prog_ctx, state, loc);
    finish_ok(
        (emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw),
        state,
    )
}

/// Lowers a `BY VALUE` call argument expression into `(word_i64, byte_width_i64)`.
///
/// # Arguments
///
/// * `expr` - `BY VALUE` [`HirExpr`].
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>))` when validation, decoding, or execution fails.
pub(super) fn lower_by_value_call_arg<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    match expr {
        HirExpr::AddressOf(place) => {
            let v = lower_place_view_allow_null_ok(place, block, prog_ctx, state);
            let ptr_bytes = emit_i64(
                i64::from(state.pointer_width.as_u8()),
                block,
                prog_ctx,
                state,
                loc,
            );
            let hi = pack_explicit_attr_hi_bits(
                &HirType::Pointer,
                false,
                2 | 4,
                ByValCopyMode::DirectWord,
            );
            let mw = combine_meta_len_and_hi(ptr_bytes, hi, block, prog_ctx, state, loc);
            Ok((emit_ptr_to_i64(v.ptr, block, prog_ctx, state, loc), mw))
        }
        HirExpr::Place(pl) => lower_by_value_place_arg(expr, pl, block, prog_ctx, state, loc),
        HirExpr::Const {
            value: HirConstValue::Decimal { text, scale, .. },
            ..
        } => {
            let n64 = eval_expr_as_i64_ok(expr, block, prog_ctx, state);
            let (_, digits_u8, is_neg) = parse_decimal_const_mantissa(*text, state);
            let disp_ty = HirType::ZonedDecimal {
                digits: DigitCount::try_new(digits_u8).unwrap_or(DigitCount::ONE),
                scale: *scale,
                sign: if is_neg {
                    coblang_hir::NumericSignSpec::EmbeddedTrailing
                } else {
                    coblang_hir::NumericSignSpec::Unsigned
                },
                blank_zero: coblang_hir::BlankZeroSpec::RetainZero,
            };
            let four = emit_i64(4, block, prog_ctx, state, loc);
            let hi = pack_explicit_attr_hi_bits(&disp_ty, false, 2 | 4, ByValCopyMode::DirectWord);
            let mw = combine_meta_len_and_hi(four, hi, block, prog_ctx, state, loc);
            Ok((n64, mw))
        }
        HirExpr::LengthOf(pl) if !place_has_dynamic_odo(pl.item, &prog_ctx.prog.data_items) => {
            let n64 = eval_expr_as_i64_ok(expr, block, prog_ctx, state);
            let static_bytes = prog_ctx
                .storage
                .items
                .get(pl.item.as_u32() as usize)
                .and_then(Option::as_ref)
                .map_or(1_u32, |it| it.elem_byte_len.max(1));
            let mag_len = u8::try_from(static_bytes.to_string().len().clamp(1, 38)).unwrap_or(9);
            let disp_ty = HirType::ZonedDecimal {
                digits: DigitCount::try_new(mag_len).unwrap_or(DigitCount::ONE),
                scale: ScaleFactor::ZERO,
                sign: coblang_hir::NumericSignSpec::Unsigned,
                blank_zero: coblang_hir::BlankZeroSpec::RetainZero,
            };
            let four = emit_i64(4, block, prog_ctx, state, loc);
            let hi = pack_explicit_attr_hi_bits(&disp_ty, false, 2 | 4, ByValCopyMode::DirectWord);
            let mw = combine_meta_len_and_hi(four, hi, block, prog_ctx, state, loc);
            Ok((n64, mw))
        }
        other => {
            let n64 = eval_expr_as_i64_ok(other, block, prog_ctx, state);
            let val_ty = HirType::BinaryInt {
                byte_width: 4,
                digits: DigitCount::try_new(9).unwrap_or(DigitCount::ONE),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                endian: if prog_uses_big_endian_binary(prog_ctx) {
                    BinaryEndianness::BigEndian
                } else {
                    BinaryEndianness::Native
                },
                trunc: TruncationPolicy::TruncateToPic,
            };
            let four = emit_i64(4, block, prog_ctx, state, loc);
            let hi = pack_explicit_attr_hi_bits(&val_ty, false, 2, ByValCopyMode::DirectWord);
            let mw = combine_meta_len_and_hi(four, hi, block, prog_ctx, state, loc);
            finish_ok((n64, mw), state)
        }
    }
}

/// Emits `CobolMoveOp` (`RawBytesCopyPad`) copying `len` raw bytes from `src` to `dst`.
///
/// # Arguments
///
/// * `dst` - Destination `!llvm.ptr`.
/// * `src` - Source `!llvm.ptr`.
/// * `len` - Byte length `i64`.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call` or a downstream fallible operation fails.
pub(super) fn emit_raw_memcpy<'ctx, 'b, 'e: 'b>(
    dst: Value<'ctx, 'b>,
    src: Value<'ctx, 'b>,
    len: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let _ignored = emit_rt_call(
        RtDispatchTarget::RawCopy,
        &[dst, src, len],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Copies `len` bytes from `src` to `dst` and writes a trailing `0_u8` NUL byte at `dst[len]`.
///
/// # Arguments
///
/// * `dst` - Destination `!llvm.ptr` of capacity `>= len + 1`.
/// * `src` - Source `!llvm.ptr`.
/// * `len` - Byte count `i64`.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_raw_memcpy` or a downstream fallible operation fails.
pub(super) fn emit_memcpy_with_trailing_nul<'ctx, 'b, 'e: 'b>(
    dst: Value<'ctx, 'b>,
    src: Value<'ctx, 'b>,
    len: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    keep_unit(
        emit_raw_memcpy(dst, src, len, block, prog_ctx, state, loc),
        state,
    );
    let end_p = append_val(
        block,
        llvm::get_element_ptr_dynamic(raw, dst, &[len], i8_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let z8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    let _ignored = block.append_operation(llvm::store(
        raw,
        z8,
        end_p,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    finish_ok((), state)
}

/// Stores `callee_rc` (`i32`) into `dst` when `returning` is [`HirCallReturning::Place`].
///
/// # Arguments
///
/// * `returning` - `CALL RETURNING` disposition.
/// * `callee_rc` - Returned `i32` SSA value.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `build`, `lower_place_view` or a downstream fallible operation fails.
pub(super) fn store_call_returning<'ctx, 'b, 'e: 'b>(
    returning: &HirCallReturning,
    callee_rc: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let dst = match returning {
        HirCallReturning::Omitted => return Ok(()),
        HirCallReturning::ImplicitReturnCode => {
            let set_op = crate::ops::unwrap_built_op(
                CobolSetReturnCodeOp { code: callee_rc }.build(state.ctx, loc),
                loc,
            );
            let _ignored = block.append_operation(set_op);
            return Ok(());
        }
        HirCallReturning::Place(dst) => dst,
    };
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let dst_view = lower_place_view_ok(dst, block, prog_ctx, state);
    let (dst_sp_p, dst_sp_l) = if matches!(
        dst_view.spec.desc.ty,
        HirType::Pointer | HirType::ProgramPointer
    ) {
        let null_p = append_val(block, llvm::zero(ptr_ty, loc), prog_ctx.fallback_val);
        let z64 = emit_i64(0, block, prog_ctx, state, loc);
        (null_p, z64)
    } else {
        emit_spec_slice(&dst_view.spec, block, prog_ctx, state, loc)
    };
    let five64 = emit_i64(5, block, prog_ctx, state, loc);
    let pkt_ptr = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            five64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let dst_ptr_word = emit_ptr_to_i64(dst_view.ptr, block, prog_ctx, state, loc);
    let spec_ptr_word = emit_ptr_to_i64(dst_sp_p, block, prog_ctx, state, loc);
    let rc_i64 = append_val(
        block,
        arith::extsi(callee_rc, i64_ty, loc),
        prog_ctx.fallback_val,
    );
    for (idx, word) in [
        dst_ptr_word,
        dst_view.len_i64,
        spec_ptr_word,
        dst_sp_l,
        rc_i64,
    ]
    .into_iter()
    .enumerate()
    {
        let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
        let slot = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, pkt_ptr, &[idx_v], i64_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            word,
            slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    let sel_apply = emit_i64(-3, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::GetCallParam,
        &[sel_apply, pkt_ptr],
        block,
        prog_ctx,
        state,
        loc,
    );
    _ = (
        ByteLength::ZERO,
        ByteOffset::ZERO,
        RuntimeMoveSourceKind::Field,
    );
    finish_ok((), state)
}

/// Emits post-`CallInvoke` `RETURNING` writeback and `ON EXCEPTION` / `NOT ON EXCEPTION` regions.
///
/// # Arguments
///
/// * `spec` - [`HirCallSpec`].
/// * `status` - `i32` status from `coblang_rt_call_invoke` (`0` = ok, `< 0` = exception).
/// * `callee_rc` - `i32` return value loaded from `rc_slot`.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_stmt`, `store_call_returning` or a downstream fallible operation fails.
pub(super) fn emit_post_call_branches<'ctx, 'b, 'e: 'b>(
    spec: &HirCallSpec,
    status: Value<'ctx, 'b>,
    callee_rc: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if spec.on_exception.is_empty() && spec.not_on_exception.is_empty() {
        return store_call_returning(&spec.returning, callee_rc, block, prog_ctx, state, loc);
    }
    let z32 = emit_i32(0, block, prog_ctx, state, loc);
    let is_exc = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, status, z32, loc),
        prog_ctx.fallback_val,
    );
    let exc_reg = Region::new();
    let exc_blk = exc_reg.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    for st in &spec.on_exception {
        lower_stmt_ok(st, &exc_blk, prog_ctx, state);
    }
    let _ignored = exc_blk.append_operation(scf::r#yield(&[], loc));

    let ok_reg = Region::new();
    let ok_blk = ok_reg.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    keep_unit(
        store_call_returning(&spec.returning, callee_rc, &ok_blk, prog_ctx, state, loc),
        state,
    );
    for st in &spec.not_on_exception {
        lower_stmt_ok(st, &ok_blk, prog_ctx, state);
    }
    let _ignored = ok_blk.append_operation(scf::r#yield(&[], loc));

    state.last_emitted_stmt_trace = None;
    let _ignored = block.append_operation(scf::r#if(is_exc, &[], exc_reg, ok_reg, loc));
    finish_ok((), state)
}
