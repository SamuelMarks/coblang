//! Cohesive `pow10_math` submodule for `fast_decimal`.

use super::bcd_comp3::emit_load_plain_zoned_limb;
use super::outlined_helpers::emit_call_outlined_decimal_helper;
use super::policy_and_plan::{
    coerce_signed_width, emit_apply_packed_sign_nibble, emit_pow10_const,
};
use super::{
    BcdPairLoadSpec, FastNumericWidth, LeadNibbleMode, OutlinedDecimalHelperKey,
    PackedBcdUnpackSpec, PackedSignRule, PlainZonedWindowSpec,
};
use crate::lower_from_hir::{ModuleLowerState, ProgramLowerCtx, append_val, emit_i64};
use crate::ops::llvm_ptr_type;
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm};
use melior::ir::attribute::{DenseI32ArrayAttribute, IntegerAttribute};
use melior::ir::operation::OperationBuilder;
use melior::ir::r#type::IntegerType;
use melior::ir::{Attribute, Block, Identifier, Location, Type, Value};

/// Reduces big-endian decimal limbs `(value, digit_span)` in `O(log2 D)` parallel pairwise rounds
/// so LLVM's SLP vectorizer lowers wide `COMP-3` and `ZonedDecimal` unpacks into SIMD multiply-add trees.
///
/// # Arguments
///
/// * `limbs` - Non-empty most-significant-first `(limb_val, decimal_digits)` slice.
/// * `out_w` - Target [`FastNumericWidth`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_decimal_radix_tree_reduce<'ctx, 'b, 'e: 'b>(
    mut limbs: Vec<(Value<'ctx, 'b>, u8)>,
    out_w: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    while limbs.len() > 1 {
        let mut next_round = Vec::with_capacity(limbs.len().div_ceil(2));
        let (pairs, rem) = limbs.as_chunks::<2>();
        for &[(hi_v, hi_d), (lo_v, lo_d)] in pairs {
            let scale_f = emit_pow10_const(lo_d, out_w, block, prog_ctx, state, loc);
            let scaled = append_val(
                block,
                arith::muli(hi_v, scale_f, loc),
                prog_ctx.fallback_val,
            );
            let merged = append_val(block, arith::addi(scaled, lo_v, loc), prog_ctx.fallback_val);
            next_round.push((merged, hi_d.saturating_add(lo_d)));
        }
        next_round.extend_from_slice(rem);
        limbs = next_round;
    }
    limbs.first().map_or(prog_ctx.fallback_val, |&(val, _)| val)
}

/// Unpacks an unsigned `COMP-6` (no trailing sign nibble) byte array into an integer at `out_w`.
///
/// # Arguments
///
/// * `spec` - Source pointer and BCD byte/digit layout.
/// * `out_w` - Target `FastNumericWidth`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_unpack_comp6_unsigned<'ctx, 'b, 'e: 'b>(
    spec: &PackedBcdUnpackSpec<'ctx, 'b>,
    out_w: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let n_bytes = usize::from(spec.byte_len.get());
    let d_cnt = spec.digits.get();
    let first_mode = if (d_cnt & 1) == 1 {
        LeadNibbleMode::MaskHighNibble
    } else {
        LeadNibbleMode::KeepBothNibbles
    };
    let mut limbs = Vec::with_capacity(n_bytes);
    let first_p = emit_load_and_decode_bcd_pair(
        &BcdPairLoadSpec {
            ptr: spec.ptr,
            idx: 0,
            mode: first_mode,
            out_w,
        },
        block,
        prog_ctx,
        state,
        loc,
    );
    limbs.push((first_p, if (d_cnt & 1) == 1 { 1 } else { 2 }));
    for idx in 1..n_bytes {
        let p = emit_load_and_decode_bcd_pair(
            &BcdPairLoadSpec {
                ptr: spec.ptr,
                idx,
                mode: LeadNibbleMode::KeepBothNibbles,
                out_w,
            },
            block,
            prog_ctx,
            state,
            loc,
        );
        limbs.push((p, 2));
    }
    emit_decimal_radix_tree_reduce(limbs, out_w, block, prog_ctx, state, loc)
}

/// Loads byte `spec.idx` from `spec.ptr` and decodes its BCD digit nibble pair into `spec.out_w`.
///
/// # Arguments
///
/// * `spec` - Base pointer, byte offset, nibble mode, and target `FastNumericWidth`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_load_and_decode_bcd_pair<'ctx, 'b, 'e: 'b>(
    spec: &BcdPairLoadSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let out_ty: Type<'ctx> = IntegerType::new(raw, spec.out_w.bit_width()).into();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let b_ptr = if spec.idx == 0 {
        spec.ptr
    } else {
        let off = emit_i64(
            i64::try_from(spec.idx).unwrap_or(0),
            block,
            prog_ctx,
            state,
            loc,
        );
        append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, spec.ptr, &[off], i8_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        )
    };
    let b = append_val(
        block,
        llvm::load(raw, b_ptr, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let c15_i8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 0x0F).into(), loc),
        prog_ctx.fallback_val,
    );
    match spec.mode {
        LeadNibbleMode::MaskHighNibble => {
            let lo = append_val(block, arith::andi(b, c15_i8, loc), prog_ctx.fallback_val);
            append_val(block, arith::extui(lo, out_ty, loc), prog_ctx.fallback_val)
        }
        LeadNibbleMode::KeepBothNibbles => {
            let c4_i8 = append_val(
                block,
                arith::constant(raw, IntegerAttribute::new(i8_ty, 4).into(), loc),
                prog_ctx.fallback_val,
            );
            let c10_i8 = append_val(
                block,
                arith::constant(raw, IntegerAttribute::new(i8_ty, 10).into(), loc),
                prog_ctx.fallback_val,
            );
            let hi = append_val(block, arith::shrui(b, c4_i8, loc), prog_ctx.fallback_val);
            let lo = append_val(block, arith::andi(b, c15_i8, loc), prog_ctx.fallback_val);
            let hi10 = append_val(block, arith::muli(hi, c10_i8, loc), prog_ctx.fallback_val);
            let pair8 = append_val(block, arith::addi(hi10, lo, loc), prog_ctx.fallback_val);
            append_val(
                block,
                arith::extui(pair8, out_ty, loc),
                prog_ctx.fallback_val,
            )
        }
    }
}

/// Loads byte `idx` from `ptr` as an `i8` SSA value.
///
/// # Arguments
///
/// * `ptr` - Base pointer (`!llvm.ptr`).
/// * `idx` - Zero-based byte offset.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_load_packed_byte<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    idx: usize,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let b_ptr = if idx == 0 {
        ptr
    } else {
        let off = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
        append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, ptr, &[off], i8_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        )
    };
    append_val(
        block,
        llvm::load(raw, b_ptr, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    )
}

/// Emits BCD (`COMP-3` / `PACKED-DECIMAL` / `COMP-6`) unpacking into a signed `i64` or `i128` SSA integer,
/// outlining `19..=37`-digit unpacks into a deduplicated module-private helper under `FastDecimalLoweringPolicy`.
///
/// # Arguments
///
/// * `spec` - Source pointer and BCD layout parameters.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_unpack_comp3_to_int<'ctx, 'b, 'e: 'b>(
    spec: &PackedBcdUnpackSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, FastNumericWidth) {
    let d_cnt = spec.digits.get();
    let out_w = if d_cnt <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    };
    if state.decimal_policy.should_outline_codec_digits(d_cnt) {
        let key = OutlinedDecimalHelperKey::UnpackPackedBcd {
            byte_len: spec.byte_len,
            digits: spec.digits,
            sign_rule: spec.sign_rule,
        };
        let out_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), out_w.bit_width()).into();
        let res = emit_call_outlined_decimal_helper(
            key,
            &[spec.ptr],
            &[out_ty],
            block,
            prog_ctx,
            state,
            loc,
        );
        let val = res.first().copied().unwrap_or(prog_ctx.fallback_val);
        return (val, out_w);
    }
    emit_unpack_comp3_to_int_inline(spec, block, prog_ctx, state, loc)
}

/// Emits unrolled inline BCD (`COMP-3` / `PACKED-DECIMAL` / `COMP-6`) unpacking into a signed `i64` or `i128` SSA integer.
///
/// # Arguments
///
/// * `spec` - Source pointer and BCD layout parameters.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_unpack_comp3_to_int_inline<'ctx, 'b, 'e: 'b>(
    spec: &PackedBcdUnpackSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, FastNumericWidth) {
    let raw = state.ctx.raw();
    let n_bytes = usize::from(spec.byte_len.get());
    let d_cnt = spec.digits.get();
    let out_w = if d_cnt <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    };
    if spec.sign_rule == PackedSignRule::UnsignedComp6NoSignNibble {
        let acc = emit_unpack_comp6_unsigned(spec, out_w, block, prog_ctx, state, loc);
        return (acc, out_w);
    }

    let out_ty: Type<'ctx> = IntegerType::new(raw, out_w.bit_width()).into();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let mut limbs = Vec::with_capacity(n_bytes);
    for idx in 0..n_bytes.saturating_sub(1) {
        let mode = if idx == 0 && (d_cnt & 1) == 0 {
            LeadNibbleMode::MaskHighNibble
        } else {
            LeadNibbleMode::KeepBothNibbles
        };
        let p = emit_load_and_decode_bcd_pair(
            &BcdPairLoadSpec {
                ptr: spec.ptr,
                idx,
                mode,
                out_w,
            },
            block,
            prog_ctx,
            state,
            loc,
        );
        limbs.push((p, 2));
    }
    let last_b = emit_load_packed_byte(
        spec.ptr,
        n_bytes.saturating_sub(1),
        block,
        prog_ctx,
        state,
        loc,
    );
    let c4_i8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 4).into(), loc),
        prog_ctx.fallback_val,
    );
    let last_hi8 = append_val(
        block,
        arith::shrui(last_b, c4_i8, loc),
        prog_ctx.fallback_val,
    );
    let last_d = append_val(
        block,
        arith::extui(last_hi8, out_ty, loc),
        prog_ctx.fallback_val,
    );
    limbs.push((last_d, 1));
    let mag = emit_decimal_radix_tree_reduce(limbs, out_w, block, prog_ctx, state, loc);
    if !spec.sign_rule.is_signed() {
        return (mag, out_w);
    }
    let signed_res = emit_apply_packed_sign_nibble(last_b, mag, out_w, block, prog_ctx, state, loc);
    (signed_res, out_w)
}

/// Emits a 1D integer vector splat `arith.constant dense<val> : vector<lanes x i{bits}>`.
///
/// # Arguments
///
/// * `val` - Signed integer splat value.
/// * `geom` - `(lanes, bits)` SIMD lane count (`2`, `4`, `8`, or `16`) and scalar lane bit width (`8`, `16`, `32`, or `64`).
/// * `vec_ty` - Parsed MLIR vector `Type`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_vec_splat_const<'ctx, 'b, 'e: 'b>(
    val: i64,
    geom: (u8, u8),
    vec_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let (lanes, bits) = geom;
    let raw = state.ctx.raw();
    let spec = format!("dense<{val}> : vector<{lanes}xi{bits}>");
    let fallback_attr: Attribute<'ctx> =
        IntegerAttribute::new(IntegerType::new(raw, 64).into(), 0).into();
    let attr = Attribute::parse(raw, &spec).unwrap_or(fallback_attr);
    let op = crate::ops::unwrap_built_op(
        OperationBuilder::new("arith.constant", loc)
            .add_attributes(&[(Identifier::new(raw, "value"), attr)])
            .add_results(&[vec_ty])
            .build(),
        loc,
    );
    append_val(block, op, prog_ctx.fallback_val)
}

/// Emits `llvm.shufflevector %vec, %vec [mask]` producing `out_vec_ty`.
///
/// # Arguments
///
/// * `vec` - Source 1D SIMD vector SSA value.
/// * `mask` - Lane selection indices.
/// * `out_vec_ty` - Resulting 1D SIMD vector [`Type`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_vec_self_shuffle<'ctx, 'b, 'e: 'b>(
    vec: Value<'ctx, 'b>,
    mask: &[i32],
    out_vec_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let mask_attr: Attribute<'ctx> = DenseI32ArrayAttribute::new(raw, mask).into();
    let op = crate::ops::unwrap_built_op(
        OperationBuilder::new("llvm.shufflevector", loc)
            .add_operands(&[vec, vec])
            .add_attributes(&[(Identifier::new(raw, "mask"), mask_attr)])
            .add_results(&[out_vec_ty])
            .build(),
        loc,
    );
    append_val(block, op, prog_ctx.fallback_val)
}

/// Emits `llvm.extractelement %vec[%lane_idx : i32] -> elem_ty`.
///
/// # Arguments
///
/// * `vec` - Source 1D SIMD vector SSA value.
/// * `lane_idx` - Zero-based lane ordinal.
/// * `elem_ty` - Extracted scalar element [`Type`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_vec_extract_lane<'ctx, 'b, 'e: 'b>(
    vec: Value<'ctx, 'b>,
    lane_idx: i32,
    elem_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let idx_v = append_val(
        block,
        arith::constant(
            raw,
            IntegerAttribute::new(i32_ty, i64::from(lane_idx)).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let op = crate::ops::unwrap_built_op(
        OperationBuilder::new("llvm.extractelement", loc)
            .add_operands(&[vec, idx_v])
            .add_results(&[elem_ty])
            .build(),
        loc,
    );
    append_val(block, op, prog_ctx.fallback_val)
}

/// Loads `8` plain zoned digit bytes (`ptr + byte_off`) as `vector<8xi8>` and reduces them via
/// SIMD pairwise `10*hi+lo` -> `100*hi+lo` -> `10000*hi+lo` dot-products into `out_w`.
///
/// # Arguments
///
/// * `ptr` - Base storage pointer (`!llvm.ptr`).
/// * `byte_off` - Zero-based starting byte offset.
/// * `out_w` - Target [`FastNumericWidth`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_unpack_zoned_8_simd<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    byte_off: usize,
    out_w: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let out_ty: Type<'ctx> = IntegerType::new(raw, out_w.bit_width()).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let v8i8 = Type::parse(raw, "vector<8xi8>").unwrap_or(i64_ty);

    let load_ptr = if byte_off == 0 {
        ptr
    } else {
        let off = emit_i64(
            i64::try_from(byte_off).unwrap_or(0),
            block,
            prog_ctx,
            state,
            loc,
        );
        append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, ptr, &[off], i8_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        )
    };
    let opts = llvm::LoadStoreOptions::new().align(Some(IntegerAttribute::new(i64_ty, 1)));
    let raw_vec = append_val(
        block,
        llvm::load(raw, load_ptr, v8i8, loc, opts),
        prog_ctx.fallback_val,
    );
    let mask_0f = emit_vec_splat_const(0x0F, (8, 8), v8i8, block, prog_ctx, state, loc);
    let splat_10 = emit_vec_splat_const(10, (8, 8), v8i8, block, prog_ctx, state, loc);
    let nib_vec = append_val(
        block,
        arith::andi(raw_vec, mask_0f, loc),
        prog_ctx.fallback_val,
    );
    let ge10 = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Uge, nib_vec, splat_10, loc),
        prog_ctx.fallback_val,
    );
    let sub10 = append_val(
        block,
        arith::subi(nib_vec, splat_10, loc),
        prog_ctx.fallback_val,
    );
    let dig8 = append_val(
        block,
        arith::select(ge10, sub10, nib_vec, loc),
        prog_ctx.fallback_val,
    );
    let total_32 = reduce_digit_vec8_to_u32(dig8, block, prog_ctx, state, loc);
    append_val(
        block,
        arith::extui(total_32, out_ty, loc),
        prog_ctx.fallback_val,
    )
}

/// Reduces an 8-lane decimal digit `vector<8xi8>` (`0..=9` per lane) into a big-endian `i32` (`0..=99_999_999`).
///
/// # Arguments
///
/// * `dig8` - `vector<8xi8>` digit vector (`d0..d7`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn reduce_digit_vec8_to_u32<'ctx, 'b, 'e: 'b>(
    dig8: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let v8i16 = Type::parse(raw, "vector<8xi16>").unwrap_or(i64_ty);
    let v4i16 = Type::parse(raw, "vector<4xi16>").unwrap_or(i64_ty);
    let v4i32 = Type::parse(raw, "vector<4xi32>").unwrap_or(i64_ty);
    let v2i32 = Type::parse(raw, "vector<2xi32>").unwrap_or(i64_ty);

    let w16 = append_val(block, arith::extui(dig8, v8i16, loc), prog_ctx.fallback_val);
    let ev16 = emit_vec_self_shuffle(w16, &[0, 2, 4, 6], v4i16, block, prog_ctx, state, loc);
    let od16 = emit_vec_self_shuffle(w16, &[1, 3, 5, 7], v4i16, block, prog_ctx, state, loc);
    let c10_16 = emit_vec_splat_const(10, (4, 16), v4i16, block, prog_ctx, state, loc);
    let ev16_mul = append_val(block, arith::muli(ev16, c10_16, loc), prog_ctx.fallback_val);
    let p4 = append_val(
        block,
        arith::addi(ev16_mul, od16, loc),
        prog_ctx.fallback_val,
    );

    let w32 = append_val(block, arith::extui(p4, v4i32, loc), prog_ctx.fallback_val);
    let ev32 = emit_vec_self_shuffle(w32, &[0, 2], v2i32, block, prog_ctx, state, loc);
    let od32 = emit_vec_self_shuffle(w32, &[1, 3], v2i32, block, prog_ctx, state, loc);
    let c100_32 = emit_vec_splat_const(100, (2, 32), v2i32, block, prog_ctx, state, loc);
    let ev32_mul = append_val(
        block,
        arith::muli(ev32, c100_32, loc),
        prog_ctx.fallback_val,
    );
    let p2 = append_val(
        block,
        arith::addi(ev32_mul, od32, loc),
        prog_ctx.fallback_val,
    );

    let hi32 = emit_vec_extract_lane(p2, 0, i32_ty, block, prog_ctx, state, loc);
    let lo32 = emit_vec_extract_lane(p2, 1, i32_ty, block, prog_ctx, state, loc);
    let c10000_32 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i32_ty, 10_000).into(), loc),
        prog_ctx.fallback_val,
    );
    let hi_scaled = append_val(
        block,
        arith::muli(hi32, c10000_32, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::addi(hi_scaled, lo32, loc),
        prog_ctx.fallback_val,
    )
}

/// Loads `16` zoned bytes from `ptr + byte_off` as `vector<16xi8>` and clamps each lane to `0..=9`.
///
/// # Arguments
///
/// * `ptr` - Base storage pointer (`!llvm.ptr`).
/// * `byte_off` - Zero-based starting byte offset.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_load_clamped_zoned_16_vec<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    byte_off: usize,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let v16i8 = Type::parse(raw, "vector<16xi8>").unwrap_or(i64_ty);
    let load_ptr = if byte_off == 0 {
        ptr
    } else {
        let off = emit_i64(
            i64::try_from(byte_off).unwrap_or(0),
            block,
            prog_ctx,
            state,
            loc,
        );
        append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, ptr, &[off], i8_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        )
    };
    let opts = llvm::LoadStoreOptions::new().align(Some(IntegerAttribute::new(i64_ty, 1)));
    let raw_vec = append_val(
        block,
        llvm::load(raw, load_ptr, v16i8, loc, opts),
        prog_ctx.fallback_val,
    );
    let mask_0f = emit_vec_splat_const(0x0F, (16, 8), v16i8, block, prog_ctx, state, loc);
    let splat_10 = emit_vec_splat_const(10, (16, 8), v16i8, block, prog_ctx, state, loc);
    let nib_vec = append_val(
        block,
        arith::andi(raw_vec, mask_0f, loc),
        prog_ctx.fallback_val,
    );
    let ge10 = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Uge, nib_vec, splat_10, loc),
        prog_ctx.fallback_val,
    );
    let sub10 = append_val(
        block,
        arith::subi(nib_vec, splat_10, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::select(ge10, sub10, nib_vec, loc),
        prog_ctx.fallback_val,
    )
}

/// Loads `16` plain zoned digit bytes (`ptr + byte_off`) as `vector<16xi8>` (`v128.load` on WASM `simd128`)
/// and reduces all 16 digits in parallel SIMD lanes into `out_w`.
///
/// # Arguments
///
/// * `ptr` - Base storage pointer (`!llvm.ptr`).
/// * `byte_off` - Zero-based starting byte offset.
/// * `out_w` - Target [`FastNumericWidth`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_unpack_zoned_16_simd<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    byte_off: usize,
    out_w: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let v16i16 = Type::parse(raw, "vector<16xi16>").unwrap_or(i64_ty);
    let v8i16 = Type::parse(raw, "vector<8xi16>").unwrap_or(i64_ty);
    let v8i32 = Type::parse(raw, "vector<8xi32>").unwrap_or(i64_ty);
    let v4i32 = Type::parse(raw, "vector<4xi32>").unwrap_or(i64_ty);
    let v4i64 = Type::parse(raw, "vector<4xi64>").unwrap_or(i64_ty);
    let v2i64 = Type::parse(raw, "vector<2xi64>").unwrap_or(i64_ty);

    let dig16 = emit_load_clamped_zoned_16_vec(ptr, byte_off, block, prog_ctx, state, loc);

    let w16 = append_val(
        block,
        arith::extui(dig16, v16i16, loc),
        prog_ctx.fallback_val,
    );
    let ev16 = emit_vec_self_shuffle(
        w16,
        &[0, 2, 4, 6, 8, 10, 12, 14],
        v8i16,
        block,
        prog_ctx,
        state,
        loc,
    );
    let od16 = emit_vec_self_shuffle(
        w16,
        &[1, 3, 5, 7, 9, 11, 13, 15],
        v8i16,
        block,
        prog_ctx,
        state,
        loc,
    );
    let c10_16 = emit_vec_splat_const(10, (8, 16), v8i16, block, prog_ctx, state, loc);
    let p8 = append_val(
        block,
        arith::addi(
            append_val(block, arith::muli(ev16, c10_16, loc), prog_ctx.fallback_val),
            od16,
            loc,
        ),
        prog_ctx.fallback_val,
    );

    let w32 = append_val(block, arith::extui(p8, v8i32, loc), prog_ctx.fallback_val);
    let ev32 = emit_vec_self_shuffle(w32, &[0, 2, 4, 6], v4i32, block, prog_ctx, state, loc);
    let od32 = emit_vec_self_shuffle(w32, &[1, 3, 5, 7], v4i32, block, prog_ctx, state, loc);
    let c100_32 = emit_vec_splat_const(100, (4, 32), v4i32, block, prog_ctx, state, loc);
    let p4 = append_val(
        block,
        arith::addi(
            append_val(
                block,
                arith::muli(ev32, c100_32, loc),
                prog_ctx.fallback_val,
            ),
            od32,
            loc,
        ),
        prog_ctx.fallback_val,
    );

    let w64 = append_val(block, arith::extui(p4, v4i64, loc), prog_ctx.fallback_val);
    let ev64 = emit_vec_self_shuffle(w64, &[0, 2], v2i64, block, prog_ctx, state, loc);
    let od64 = emit_vec_self_shuffle(w64, &[1, 3], v2i64, block, prog_ctx, state, loc);
    let c10000_64 = emit_vec_splat_const(10_000, (2, 64), v2i64, block, prog_ctx, state, loc);
    let p2 = append_val(
        block,
        arith::addi(
            append_val(
                block,
                arith::muli(ev64, c10000_64, loc),
                prog_ctx.fallback_val,
            ),
            od64,
            loc,
        ),
        prog_ctx.fallback_val,
    );

    let hi64 = emit_vec_extract_lane(p2, 0, i64_ty, block, prog_ctx, state, loc);
    let lo64 = emit_vec_extract_lane(p2, 1, i64_ty, block, prog_ctx, state, loc);
    let c1e8 = emit_i64(100_000_000, block, prog_ctx, state, loc);
    let hi_scaled = append_val(block, arith::muli(hi64, c1e8, loc), prog_ctx.fallback_val);
    let total_64 = append_val(
        block,
        arith::addi(hi_scaled, lo64, loc),
        prog_ctx.fallback_val,
    );
    coerce_signed_width(
        total_64,
        FastNumericWidth::Bits64,
        out_w,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Appends plain zoned digit limbs from `window.ptr[window.start_off .. window.start_off + window.count]` into `limbs`.
///
/// Uses 16-byte (`vector<16xi8>`) and 8-byte (`vector<8xi8>`) SIMD blocks whenever `window.count >= 8`.
///
/// # Arguments
///
/// * `window` - Base pointer, contiguous plain-digit byte window, and target `FastNumericWidth`.
/// * `limbs` - Mutable `(limb_val, digit_span)` accumulator list.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn append_plain_zoned_limbs_simd<'ctx, 'b, 'e: 'b>(
    window: &PlainZonedWindowSpec<'ctx, 'b>,
    limbs: &mut Vec<(Value<'ctx, 'b>, u8)>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let mut cur_off = window.start_off;
    let mut rem = window.count;
    while rem >= 16 {
        let v16 = emit_unpack_zoned_16_simd(
            window.ptr,
            cur_off,
            window.out_w,
            block,
            prog_ctx,
            state,
            loc,
        );
        limbs.push((v16, 16));
        cur_off += 16;
        rem -= 16;
    }
    if rem >= 8 {
        let v8 = emit_unpack_zoned_8_simd(
            window.ptr,
            cur_off,
            window.out_w,
            block,
            prog_ctx,
            state,
            loc,
        );
        limbs.push((v8, 8));
        cur_off += 8;
        rem -= 8;
    }
    for idx in 0..rem {
        let limb = emit_load_plain_zoned_limb(
            window.ptr,
            cur_off + idx,
            window.out_w,
            block,
            prog_ctx,
            state,
            loc,
        );
        limbs.push((limb, 1));
    }
}

/// Emits unrolled / `simd128`-vectorized inline unsigned ASCII `ZonedDecimal` (`PIC 9(1..37)`) unpacking (`(b & 0x0F) % 10`).
///
/// # Arguments
///
/// * `ptr` - Source storage pointer (`!llvm.ptr`).
/// * `byte_len` - Number of ASCII digit bytes (`1..=37`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_unpack_unsigned_zoned_ascii<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    byte_len: u8,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, FastNumericWidth) {
    let out_w = if byte_len <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    };
    if state.decimal_policy.should_outline_codec_digits(byte_len) {
        let key = OutlinedDecimalHelperKey::UnpackUnsignedAsciiZoned { byte_len };
        let out_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), out_w.bit_width()).into();
        let res =
            emit_call_outlined_decimal_helper(key, &[ptr], &[out_ty], block, prog_ctx, state, loc);
        let val = res.first().copied().unwrap_or(prog_ctx.fallback_val);
        return (val, out_w);
    }
    emit_unpack_unsigned_zoned_ascii_inline(ptr, byte_len, block, prog_ctx, state, loc)
}

/// Emits inline `simd128`-vectorized unsigned ASCII `ZonedDecimal` (`PIC 9(1..37)`) unpacking (`(b & 0x0F) % 10`).
///
/// # Arguments
///
/// * `ptr` - Source storage pointer (`!llvm.ptr`).
/// * `byte_len` - Number of ASCII digit bytes (`1..=37`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_unpack_unsigned_zoned_ascii_inline<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    byte_len: u8,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, FastNumericWidth) {
    let out_w = if byte_len <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    };
    let mut limbs = Vec::with_capacity(usize::from(byte_len));
    append_plain_zoned_limbs_simd(
        &PlainZonedWindowSpec {
            ptr,
            start_off: 0,
            count: usize::from(byte_len),
            out_w,
        },
        &mut limbs,
        block,
        prog_ctx,
        state,
        loc,
    );
    let acc = emit_decimal_radix_tree_reduce(limbs, out_w, block, prog_ctx, state, loc);
    (acc, out_w)
}

/// Divides unsigned 128-bit `num` by `10^exp` (`0 <= exp <= 38`) using chained base-`2^32`
///
/// 64-bit constant-divisor short-division stages (`<= 10^9`), returning `(quotient, remainder)`
/// with zero 128-bit software `__udivti3` / `__umodti3` helper calls.
///
/// # Arguments
///
/// * `num` - Unsigned 128-bit dividend (`0..=u128::MAX`).
/// * `exp` - Compile-time power-of-10 exponent (`0..=38`).
#[must_use]
pub const fn udiv_rem_u128_by_pow10_split64(num: u128, exp: u8) -> (u128, u128) {
    if exp == 0 {
        return (num, 0);
    }
    let mut hi = (num >> 64) as u64;
    let mut lo = (num & 0xFFFF_FFFF_FFFF_FFFF) as u64;
    let mut rem_exp = exp;
    while rem_exp > 0 {
        let step = if rem_exp > 9 { 9 } else { rem_exp };
        rem_exp -= step;
        let mut d = 1_u64;
        let mut k = 0_u8;
        while k < step {
            d *= 10;
            k += 1;
        }
        let q_hi = hi / d;
        let r_hi = hi % d;
        let mid = (r_hi << 32) | (lo >> 32);
        let q_mid = mid / d;
        let r_mid = mid % d;
        let bot = (r_mid << 32) | (lo & 0xFFFF_FFFF);
        let q_bot = bot / d;
        hi = q_hi;
        lo = (q_mid << 32) | q_bot;
    }
    let q = ((hi as u128) << 64) | (lo as u128);
    let mut p10 = 1_u128;
    let mut idx = 0_u8;
    while idx < exp {
        p10 = p10.wrapping_mul(10);
        idx += 1;
    }
    let r = num.wrapping_sub(q.wrapping_mul(p10));
    (q, r)
}

/// Performs one base-`2^32` 64-bit short-division stage dividing `(hi_64, lo_64)` by `10^step` (`1 <= step <= 9`).
///
/// # Arguments
///
/// * `limbs` - `(hi_64, lo_64)` unsigned 64-bit halves.
/// * `step` - Current decimal exponent step (`1..=9`).
/// * `consts` - `(c32_64, mask_lo32)` shift/mask constants.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_split64_div_pow10_step<'ctx, 'b, 'e: 'b>(
    limbs: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    step: u8,
    consts: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (hi_64, lo_64) = limbs;
    let (c32_64, mask_lo32) = consts;
    let pow_step = 10_u64.pow(u32::from(step));
    let divisor_val = emit_i64(
        i64::try_from(pow_step).unwrap_or(1),
        block,
        prog_ctx,
        state,
        loc,
    );
    let q_hi = append_val(
        block,
        arith::divui(hi_64, divisor_val, loc),
        prog_ctx.fallback_val,
    );
    let r_hi = append_val(
        block,
        arith::remui(hi_64, divisor_val, loc),
        prog_ctx.fallback_val,
    );
    let r_hi_sh = append_val(block, arith::shli(r_hi, c32_64, loc), prog_ctx.fallback_val);
    let lo_hi32 = append_val(
        block,
        arith::shrui(lo_64, c32_64, loc),
        prog_ctx.fallback_val,
    );
    let mid = append_val(
        block,
        arith::ori(r_hi_sh, lo_hi32, loc),
        prog_ctx.fallback_val,
    );
    let q_mid = append_val(
        block,
        arith::divui(mid, divisor_val, loc),
        prog_ctx.fallback_val,
    );
    let r_mid = append_val(
        block,
        arith::remui(mid, divisor_val, loc),
        prog_ctx.fallback_val,
    );
    let r_mid_sh = append_val(
        block,
        arith::shli(r_mid, c32_64, loc),
        prog_ctx.fallback_val,
    );
    let lo_lo32 = append_val(
        block,
        arith::andi(lo_64, mask_lo32, loc),
        prog_ctx.fallback_val,
    );
    let bot = append_val(
        block,
        arith::ori(r_mid_sh, lo_lo32, loc),
        prog_ctx.fallback_val,
    );
    let q_bot = append_val(
        block,
        arith::divui(bot, divisor_val, loc),
        prog_ctx.fallback_val,
    );
    let q_mid_sh = append_val(
        block,
        arith::shli(q_mid, c32_64, loc),
        prog_ctx.fallback_val,
    );
    let next_lo = append_val(
        block,
        arith::ori(q_mid_sh, q_bot, loc),
        prog_ctx.fallback_val,
    );
    (q_hi, next_lo)
}
