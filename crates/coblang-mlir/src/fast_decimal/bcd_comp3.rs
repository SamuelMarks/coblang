//! Cohesive `bcd_comp3` submodule for `fast_decimal`.

use super::outlined_helpers::emit_call_outlined_decimal_helper;
use super::policy_and_plan::emit_pow10_const;
use super::pow10_math::{
    append_plain_zoned_limbs_simd, emit_decimal_radix_tree_reduce, emit_split64_div_pow10_step,
};
use super::{
    Comp3PackSpec, FastNumericWidth, OutlinedDecimalHelperKey, OverpunchLimbDecodeSpec,
    PackedSignRule, PlainZonedWindowSpec, ZonedDisplayUnpackSpec, emit_uint256_const,
};
use crate::lower_from_hir::{ModuleLowerState, ProgramLowerCtx, append_val, emit_i64};
use crate::ops::llvm_ptr_type;
use coblang_decimal::{OverpunchDialect, Uint256};
use coblang_hir::NumericSignSpec;
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm};
use melior::ir::attribute::IntegerAttribute;
use melior::ir::block::BlockLike;
use melior::ir::operation::OperationBuilder;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Type, Value};

/// Emits `(num_128 / 10^exp, num_128 % 10^exp)` for unsigned `i128` `num_128` (`1 <= exp <= 38`)
///
/// using chained 64-bit constant-divisor short-division stages so WebAssembly lowers every step
/// to native `i64` magic-multiply arithmetic with zero `__udivti3` / `__umodti3` libcalls.
///
/// # Arguments
///
/// * `num_128` - Unsigned `i128` dividend SSA value.
/// * `exp` - Compile-time power-of-10 exponent (`1..=38`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_udiv_rem_u128_by_pow10<'ctx, 'b, 'e: 'b>(
    num_128: Value<'ctx, 'b>,
    exp: u8,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let i128_ty: Type<'ctx> = IntegerType::new(raw, 128).into();
    let c64_128 = emit_uint256_const(
        Uint256::from_u64(64),
        FastNumericWidth::Bits128,
        block,
        prog_ctx,
        state,
        loc,
    );
    let hi_shifted = append_val(
        block,
        arith::shrui(num_128, c64_128, loc),
        prog_ctx.fallback_val,
    );
    let mut hi_64 = append_val(
        block,
        arith::trunci(hi_shifted, i64_ty, loc),
        prog_ctx.fallback_val,
    );
    let mut lo_64 = append_val(
        block,
        arith::trunci(num_128, i64_ty, loc),
        prog_ctx.fallback_val,
    );
    let consts = (
        emit_i64(32, block, prog_ctx, state, loc),
        emit_i64(0xFFFF_FFFF, block, prog_ctx, state, loc),
    );

    let mut rem_exp = exp;
    while rem_exp > 0 {
        let step = rem_exp.min(9);
        rem_exp -= step;
        (hi_64, lo_64) =
            emit_split64_div_pow10_step((hi_64, lo_64), step, consts, block, prog_ctx, state, loc);
    }

    let hi_128 = append_val(
        block,
        arith::extui(hi_64, i128_ty, loc),
        prog_ctx.fallback_val,
    );
    let lo_128 = append_val(
        block,
        arith::extui(lo_64, i128_ty, loc),
        prog_ctx.fallback_val,
    );
    let hi_pos = append_val(
        block,
        arith::shli(hi_128, c64_128, loc),
        prog_ctx.fallback_val,
    );
    let q_128 = append_val(
        block,
        arith::ori(hi_pos, lo_128, loc),
        prog_ctx.fallback_val,
    );
    let den_128 = emit_pow10_const(exp, FastNumericWidth::Bits128, block, prog_ctx, state, loc);
    let prod_128 = append_val(
        block,
        arith::muli(q_128, den_128, loc),
        prog_ctx.fallback_val,
    );
    let r_128 = append_val(
        block,
        arith::subi(num_128, prod_128, loc),
        prog_ctx.fallback_val,
    );
    (q_128, r_128)
}

/// Extracts `digits` (`1..=37`) decimal `i8` nibbles (`0..=9`, ordered most-significant to least-significant)
///
/// from unsigned `mag_val`, splitting into 18-digit `u64` chunks so LLVM lowers `/ 10` and `% 10` via 64-bit magic multiplies.
///
/// # Arguments
///
/// * `mag_val` - Unsigned magnitude (`0 <= mag_val < 10^digits`) at `mag_width` (`Bits64` or `Bits128`).
/// * `mag_width` - Width of `mag_val`.
/// * `digits` - Number of decimal digits to extract (`1..=37`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_extract_decimal_digits_i8<'ctx, 'b, 'e: 'b>(
    mag_val: Value<'ctx, 'b>,
    mag_width: FastNumericWidth,
    digits: u8,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let c10_64 = emit_i64(10, block, prog_ctx, state, loc);
    let mut rev_digits = Vec::with_capacity(usize::from(digits));
    let mut cur = mag_val;
    let mut rem_count = digits;

    while rem_count > 0 {
        let chunk_len = rem_count.min(18);
        let mut chunk_64 = if rem_count <= 18 {
            rem_count = 0;
            if mag_width == FastNumericWidth::Bits64 {
                cur
            } else {
                append_val(
                    block,
                    arith::trunci(cur, i64_ty, loc),
                    prog_ctx.fallback_val,
                )
            }
        } else {
            rem_count -= 18;
            let (q_next, lo) = emit_udiv_rem_u128_by_pow10(cur, 18, block, prog_ctx, state, loc);
            cur = q_next;
            append_val(block, arith::trunci(lo, i64_ty, loc), prog_ctx.fallback_val)
        };
        for idx in 0..chunk_len {
            let d64 = append_val(
                block,
                arith::remui(chunk_64, c10_64, loc),
                prog_ctx.fallback_val,
            );
            if idx + 1 < chunk_len {
                chunk_64 = append_val(
                    block,
                    arith::divui(chunk_64, c10_64, loc),
                    prog_ctx.fallback_val,
                );
            }
            let d8 = append_val(block, arith::trunci(d64, i8_ty, loc), prog_ctx.fallback_val);
            rev_digits.push(d8);
        }
    }
    rev_digits.reverse();
    rev_digits
}

/// Stores a slice of `i8` SSA byte values to `dst_ptr`, coalescing `16`-byte (`vector<16xi8>`)
/// and `8`-byte (`vector<8xi8>`) runs into single unaligned SIMD stores (`v128.store` on WASM `simd128`).
///
/// # Arguments
///
/// * `bytes` - Ordered `i8` SSA byte values to write starting at `dst_ptr`.
/// * `dst_ptr` - Base destination pointer (`!llvm.ptr`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_store_bytes_simd<'ctx, 'b, 'e: 'b>(
    bytes: &[Value<'ctx, 'b>],
    dst_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let mut cur_off = 0_usize;

    let store_vec_chunk = |chunk: &[Value<'ctx, 'b>], off_bytes: usize, vec_spec: &str| {
        let vec_ty = Type::parse(raw, vec_spec).unwrap_or(i64_ty);
        let undef_op = crate::ops::unwrap_built_op(
            OperationBuilder::new("llvm.mlir.undef", loc)
                .add_results(&[vec_ty])
                .build(),
            loc,
        );
        let mut acc_vec = append_val(block, undef_op, prog_ctx.fallback_val);
        for (lane, &b_val) in chunk.iter().enumerate() {
            let idx_v = append_val(
                block,
                arith::constant(
                    raw,
                    IntegerAttribute::new(i32_ty, i64::try_from(lane).unwrap_or(0)).into(),
                    loc,
                ),
                prog_ctx.fallback_val,
            );
            let ins_op = crate::ops::unwrap_built_op(
                OperationBuilder::new("llvm.insertelement", loc)
                    .add_operands(&[acc_vec, b_val, idx_v])
                    .add_results(&[vec_ty])
                    .build(),
                loc,
            );
            acc_vec = append_val(block, ins_op, prog_ctx.fallback_val);
        }
        let c_ptr = if off_bytes == 0 {
            dst_ptr
        } else {
            let off_v = emit_i64(
                i64::try_from(off_bytes).unwrap_or(0),
                block,
                prog_ctx,
                state,
                loc,
            );
            append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, dst_ptr, &[off_v], i8_ty, ptr_ty, loc),
                prog_ctx.fallback_val,
            )
        };
        let opts = llvm::LoadStoreOptions::new().align(Some(IntegerAttribute::new(i64_ty, 1)));
        let _ignored = block.append_operation(llvm::store(raw, acc_vec, c_ptr, loc, opts));
    };

    while let Some(chunk16) = bytes.get(cur_off..cur_off + 16) {
        store_vec_chunk(chunk16, cur_off, "vector<16xi8>");
        cur_off += 16;
    }
    if let Some(chunk8) = bytes.get(cur_off..cur_off + 8) {
        store_vec_chunk(chunk8, cur_off, "vector<8xi8>");
        cur_off += 8;
    }
    for (rel_idx, &b_val) in bytes.get(cur_off..).unwrap_or(&[]).iter().enumerate() {
        let byte_idx = cur_off + rel_idx;
        let b_ptr = if byte_idx == 0 {
            dst_ptr
        } else {
            let off = emit_i64(
                i64::try_from(byte_idx).unwrap_or(0),
                block,
                prog_ctx,
                state,
                loc,
            );
            append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, dst_ptr, &[off], i8_ty, ptr_ty, loc),
                prog_ctx.fallback_val,
            )
        };
        let _ignored = block.append_operation(llvm::store(
            raw,
            b_val,
            b_ptr,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
}

/// Packs `digits` `i8` nibbles + `is_neg` into `COMP-3` / `PACKED-DECIMAL` / `COMP-6` destination bytes at `spec.dst_ptr`.
///
/// # Arguments
///
/// * `spec` - Extracted nibbles, sign flag, BCD sign rule, and destination pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_pack_nibbles_to_comp3<'ctx, 'b, 'e: 'b>(
    spec: &Comp3PackSpec<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let z8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    let c4_8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 4).into(), loc),
        prog_ctx.fallback_val,
    );

    let mut all_nibbles = Vec::with_capacity(spec.nibbles_msb.len() + 2);
    match spec.sign_rule {
        PackedSignRule::UnsignedComp6NoSignNibble => {
            if (spec.nibbles_msb.len() & 1) == 1 {
                all_nibbles.push(z8);
            }
            all_nibbles.extend_from_slice(spec.nibbles_msb);
        }
        PackedSignRule::UnsignedStandardF => {
            if (spec.nibbles_msb.len() & 1) == 0 {
                all_nibbles.push(z8);
            }
            all_nibbles.extend_from_slice(spec.nibbles_msb);
            let f_nib = append_val(
                block,
                arith::constant(raw, IntegerAttribute::new(i8_ty, 0x0F).into(), loc),
                prog_ctx.fallback_val,
            );
            all_nibbles.push(f_nib);
        }
        PackedSignRule::SignedStandard => {
            if (spec.nibbles_msb.len() & 1) == 0 {
                all_nibbles.push(z8);
            }
            all_nibbles.extend_from_slice(spec.nibbles_msb);
            let c_nib = append_val(
                block,
                arith::constant(raw, IntegerAttribute::new(i8_ty, 0x0C).into(), loc),
                prog_ctx.fallback_val,
            );
            let d_nib = append_val(
                block,
                arith::constant(raw, IntegerAttribute::new(i8_ty, 0x0D).into(), loc),
                prog_ctx.fallback_val,
            );
            let s_nib = append_val(
                block,
                arith::select(spec.is_neg, d_nib, c_nib, loc),
                prog_ctx.fallback_val,
            );
            all_nibbles.push(s_nib);
        }
    }

    let pairs = all_nibbles.as_chunks::<2>().0;
    let mut packed_bytes = Vec::with_capacity(pairs.len());
    for &[hi, lo] in pairs {
        let hi_sh = append_val(block, arith::shli(hi, c4_8, loc), prog_ctx.fallback_val);
        let packed_b = append_val(block, arith::ori(hi_sh, lo, loc), prog_ctx.fallback_val);
        packed_bytes.push(packed_b);
    }
    emit_store_bytes_simd(&packed_bytes, spec.dst_ptr, block, prog_ctx, state, loc);
}

/// Packs `digits` `i8` nibbles (`0..=9`) as ASCII `'0'..'9'` bytes into `dst_ptr`.
///
/// # Arguments
///
/// * `nibbles_msb` - Extracted `0..=9` `i8` nibbles from most-significant to least-significant.
/// * `dst_ptr` - Destination storage pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_pack_nibbles_to_unsigned_zoned_ascii<'ctx, 'b, 'e: 'b>(
    nibbles_msb: &[Value<'ctx, 'b>],
    dst_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let zero_asc = append_val(
        block,
        arith::constant(
            raw,
            IntegerAttribute::new(i8_ty, i64::from(b'0')).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let asc_bytes: Vec<Value<'ctx, 'b>> = nibbles_msb
        .iter()
        .map(|&nib| {
            append_val(
                block,
                arith::addi(nib, zero_asc, loc),
                prog_ctx.fallback_val,
            )
        })
        .collect();
    emit_store_bytes_simd(&asc_bytes, dst_ptr, block, prog_ctx, state, loc);
}

/// Loads one byte at `ptr + byte_idx`.
///
/// # Arguments
///
/// * `ptr` - Base storage pointer (`!llvm.ptr`).
/// * `byte_idx` - Zero-based byte offset.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_load_byte_at<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    byte_idx: usize,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let b_ptr = if byte_idx == 0 {
        ptr
    } else {
        let off = emit_i64(
            i64::try_from(byte_idx).unwrap_or(0),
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
    append_val(
        block,
        llvm::load(raw, b_ptr, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    )
}

/// Clamps the low nibble (`b & 0x0F`) of `b` into `0..=9` (`nib >= 10 ? nib - 10 : nib`).
///
/// # Arguments
///
/// * `b` - Raw `i8` byte.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_clamp_low_nibble_i8<'ctx, 'b, 'e: 'b>(
    b: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let c15_i8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 0x0F).into(), loc),
        prog_ctx.fallback_val,
    );
    let c10_i8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 10).into(), loc),
        prog_ctx.fallback_val,
    );
    let nib = append_val(block, arith::andi(b, c15_i8, loc), prog_ctx.fallback_val);
    let ge10 = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Uge, nib, c10_i8, loc),
        prog_ctx.fallback_val,
    );
    let sub10 = append_val(block, arith::subi(nib, c10_i8, loc), prog_ctx.fallback_val);
    append_val(
        block,
        arith::select(ge10, sub10, nib, loc),
        prog_ctx.fallback_val,
    )
}

/// Loads a plain ASCII (`'0'..'9'`/`' '`) or EBCDIC (`0xF0..0xF9`/`0x40`) digit byte at `ptr + byte_idx` and zero-extends to `out_w`.
///
/// # Arguments
///
/// * `ptr` - Base storage pointer (`!llvm.ptr`).
/// * `byte_idx` - Zero-based byte offset.
/// * `out_w` - Target [`FastNumericWidth`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_load_plain_zoned_limb<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    byte_idx: usize,
    out_w: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let out_ty: Type<'ctx> = IntegerType::new(raw, out_w.bit_width()).into();
    let b = emit_load_byte_at(ptr, byte_idx, block, prog_ctx, state, loc);
    let dig8 = emit_clamp_low_nibble_i8(b, block, prog_ctx, state, loc);
    append_val(
        block,
        arith::extui(dig8, out_ty, loc),
        prog_ctx.fallback_val,
    )
}

/// Branchlessly decodes an EBCDIC (`0xC0..0xC9`, `0xD0..0xD9`, `0xB0..0xB9`, `0xF0..0xF9`) overpunch byte.
///
/// # Arguments
///
/// * `b` - Loaded `i8` byte.
/// * `base_nib` - Clamped `0..=9` low nibble (`i8`).
/// * `out_ty` - Target integer SSA type.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_decode_ebcdic_overpunch<'ctx, 'b, 'e: 'b>(
    b: Value<'ctx, 'b>,
    base_nib: Value<'ctx, 'b>,
    out_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let mask_f0 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, -16).into(), loc),
        prog_ctx.fallback_val,
    );
    let ebcdic_neg_std = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, -48).into(), loc),
        prog_ctx.fallback_val,
    );
    let ebcdic_neg_alt = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, -80).into(), loc),
        prog_ctx.fallback_val,
    );
    let hi_zone = append_val(block, arith::andi(b, mask_f0, loc), prog_ctx.fallback_val);
    let match_std = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, hi_zone, ebcdic_neg_std, loc),
        prog_ctx.fallback_val,
    );
    let match_alt = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, hi_zone, ebcdic_neg_alt, loc),
        prog_ctx.fallback_val,
    );
    let is_neg = append_val(
        block,
        arith::ori(match_std, match_alt, loc),
        prog_ctx.fallback_val,
    );
    let limb = append_val(
        block,
        arith::extui(base_nib, out_ty, loc),
        prog_ctx.fallback_val,
    );
    (limb, is_neg)
}

/// Branchlessly decodes an ASCII (`'0'..'9'`, `'p'..'y'`, `'{'`/`'A'..'I'`, `'}'`/`'J'..'R'`) overpunch byte.
///
/// # Arguments
///
/// * `b` - Loaded `i8` byte.
/// * `base_nib` - Clamped `0..=9` low nibble (`i8`).
/// * `out_ty` - Target integer SSA type.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_decode_ascii_overpunch<'ctx, 'b, 'e: 'b>(
    b: Value<'ctx, 'b>,
    base_nib: Value<'ctx, 'b>,
    out_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i8_const = |byte_val: u8| -> Value<'ctx, 'b> {
        append_val(
            block,
            arith::constant(
                raw,
                IntegerAttribute::new(i8_ty, i64::from(byte_val)).into(),
                loc,
            ),
            prog_ctx.fallback_val,
        )
    };
    let ch_j = i8_const(b'J');
    let ch_p = i8_const(b'p');
    let open_curly = i8_const(b'{');
    let close_curly = i8_const(b'}');
    let c0_i8 = i8_const(0);
    let c1_i8 = i8_const(1);
    let c8_i8 = i8_const(8);
    let c9_i8 = i8_const(9);

    let sub_j = append_val(block, arith::subi(b, ch_j, loc), prog_ctx.fallback_val);
    let in_jr = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Ule, sub_j, c8_i8, loc),
        prog_ctx.fallback_val,
    );
    let jr_dig = append_val(block, arith::addi(sub_j, c1_i8, loc), prog_ctx.fallback_val);

    let sub_p = append_val(block, arith::subi(b, ch_p, loc), prog_ctx.fallback_val);
    let in_py = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Ule, sub_p, c9_i8, loc),
        prog_ctx.fallback_val,
    );
    let hit_open = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, b, open_curly, loc),
        prog_ctx.fallback_val,
    );
    let hit_close = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, b, close_curly, loc),
        prog_ctx.fallback_val,
    );
    let any_curly = append_val(
        block,
        arith::ori(hit_open, hit_close, loc),
        prog_ctx.fallback_val,
    );

    let d1 = append_val(
        block,
        arith::select(in_jr, jr_dig, base_nib, loc),
        prog_ctx.fallback_val,
    );
    let dig8 = append_val(
        block,
        arith::select(any_curly, c0_i8, d1, loc),
        prog_ctx.fallback_val,
    );
    let neg_jp = append_val(block, arith::ori(in_jr, in_py, loc), prog_ctx.fallback_val);
    let is_neg = append_val(
        block,
        arith::ori(neg_jp, hit_close, loc),
        prog_ctx.fallback_val,
    );
    let limb = append_val(
        block,
        arith::extui(dig8, out_ty, loc),
        prog_ctx.fallback_val,
    );
    (limb, is_neg)
}

/// Branchlessly decodes an ASCII or EBCDIC overpunch byte at `spec.ptr + spec.byte_idx` into `(digit_limb, raw_is_neg)`.
///
/// # Arguments
///
/// * `spec` - Base pointer, byte offset, overpunch dialect, and target `FastNumericWidth`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_decode_overpunch_limb<'ctx, 'b, 'e: 'b>(
    spec: &OverpunchLimbDecodeSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let out_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), spec.out_w.bit_width()).into();
    let b = emit_load_byte_at(spec.ptr, spec.byte_idx, block, prog_ctx, state, loc);
    let base_nib = emit_clamp_low_nibble_i8(b, block, prog_ctx, state, loc);
    if spec.dialect == OverpunchDialect::EbcdicIbm {
        emit_decode_ebcdic_overpunch(b, base_nib, out_ty, block, prog_ctx, state, loc)
    } else {
        emit_decode_ascii_overpunch(b, base_nib, out_ty, block, prog_ctx, state, loc)
    }
}

/// Decodes a `SIGN IS SEPARATE` sign byte (`'-'` `0x2D` ASCII or `0x60` EBCDIC) into an `i1` negative flag.
///
/// # Arguments
///
/// * `ptr` - Base storage pointer (`!llvm.ptr`).
/// * `sign_idx` - Zero-based byte offset of the separate sign character.
/// * `dialect` - Active [`OverpunchDialect`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_decode_separate_sign_bit<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    sign_idx: usize,
    dialect: OverpunchDialect,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let (_, minus_u8) = dialect.separate_sign_bytes();
    let sign_b = emit_load_byte_at(ptr, sign_idx, block, prog_ctx, state, loc);
    let minus_c = append_val(
        block,
        arith::constant(
            raw,
            IntegerAttribute::new(i8_ty, i64::from(minus_u8)).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, sign_b, minus_c, loc),
        prog_ctx.fallback_val,
    )
}

/// Unpacks a signed or EBCDIC `USAGE DISPLAY` (`ZonedDisplay`) field into `(signed_val, raw_is_neg, out_w)`.
///
/// # Arguments
///
/// * `spec` - Source storage pointer and zoned layout parameters.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_unpack_zoned_display<'ctx, 'b, 'e: 'b>(
    spec: &ZonedDisplayUnpackSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>, FastNumericWidth) {
    let out_w = if spec.digits.get() <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    };
    if state
        .decimal_policy
        .should_outline_codec_digits(spec.digits.get())
    {
        let raw = state.ctx.raw();
        let out_ty: Type<'ctx> = IntegerType::new(raw, out_w.bit_width()).into();
        let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
        let key = OutlinedDecimalHelperKey::UnpackZonedDisplay {
            digits: spec.digits,
            sign: spec.sign,
            dialect: spec.dialect,
        };
        let res = emit_call_outlined_decimal_helper(
            key,
            &[spec.ptr],
            &[out_ty, i1_ty],
            block,
            prog_ctx,
            state,
            loc,
        );
        let val = res.first().copied().unwrap_or(prog_ctx.fallback_val);
        let neg = res.get(1).copied().unwrap_or(prog_ctx.fallback_val);
        return (val, neg, out_w);
    }
    emit_unpack_zoned_display_inline(spec, block, prog_ctx, state, loc)
}

/// Appends plain-digit zoned limbs for `spec.ptr[start_off .. start_off + count]` into `limbs`.
///
/// # Arguments
///
/// * `spec` - Source pointer and zoned layout parameters.
/// * `window_meta` - `(start_off, count, out_w)` plain-digit window and output width.
/// * `limbs` - Mutable `(limb_val, digit_span)` accumulator list.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn append_zoned_plain_slice<'ctx, 'b, 'e: 'b>(
    spec: &ZonedDisplayUnpackSpec<'ctx, 'b>,
    window_meta: (usize, usize, FastNumericWidth),
    limbs: &mut Vec<(Value<'ctx, 'b>, u8)>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (start_off, count, out_w) = window_meta;
    append_plain_zoned_limbs_simd(
        &PlainZonedWindowSpec {
            ptr: spec.ptr,
            start_off,
            count,
            out_w,
        },
        limbs,
        block,
        prog_ctx,
        state,
        loc,
    );
}

/// Decodes one overpunch digit byte at `spec.ptr + byte_idx` into `(digit_limb, raw_is_neg)`.
///
/// # Arguments
///
/// * `spec` - Source pointer and zoned layout parameters.
/// * `meta` - `(byte_idx, out_w)` sign-bearing byte offset and output width.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn decode_zoned_overpunch_at<'ctx, 'b, 'e: 'b>(
    spec: &ZonedDisplayUnpackSpec<'ctx, 'b>,
    meta: (usize, FastNumericWidth),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (byte_idx, out_w) = meta;
    emit_decode_overpunch_limb(
        &OverpunchLimbDecodeSpec {
            ptr: spec.ptr,
            byte_idx,
            dialect: spec.dialect,
            out_w,
        },
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Decodes digit limbs and any embedded overpunch sign bit for an inline `ZonedDisplay` unpack.
///
/// # Arguments
///
/// * `spec` - Source storage pointer and zoned layout parameters.
/// * `out_w` - Target `FastNumericWidth`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn collect_zoned_display_limbs<'ctx, 'b, 'e: 'b>(
    spec: &ZonedDisplayUnpackSpec<'ctx, 'b>,
    out_w: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Vec<(Value<'ctx, 'b>, u8)>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let d_cnt = usize::from(spec.digits.get());
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let mut raw_is_neg = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    let digit_base = usize::from(spec.sign == NumericSignSpec::SeparateLeading);
    let mut limbs = Vec::with_capacity(d_cnt);
    match spec.sign {
        NumericSignSpec::EmbeddedLeading => {
            let (dig, neg) =
                decode_zoned_overpunch_at(spec, (digit_base, out_w), block, prog_ctx, state, loc);
            raw_is_neg = neg;
            limbs.push((dig, 1));
            append_zoned_plain_slice(
                spec,
                (digit_base + 1, d_cnt.saturating_sub(1), out_w),
                &mut limbs,
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        NumericSignSpec::EmbeddedTrailing => {
            append_zoned_plain_slice(
                spec,
                (digit_base, d_cnt.saturating_sub(1), out_w),
                &mut limbs,
                block,
                prog_ctx,
                state,
                loc,
            );
            let (dig, neg) = decode_zoned_overpunch_at(
                spec,
                (digit_base + (d_cnt - 1), out_w),
                block,
                prog_ctx,
                state,
                loc,
            );
            raw_is_neg = neg;
            limbs.push((dig, 1));
        }
        NumericSignSpec::Unsigned
        | NumericSignSpec::SeparateLeading
        | NumericSignSpec::SeparateTrailing => {
            append_zoned_plain_slice(
                spec,
                (digit_base, d_cnt, out_w),
                &mut limbs,
                block,
                prog_ctx,
                state,
                loc,
            );
        }
    }
    (limbs, raw_is_neg)
}

/// Emits inline `USAGE DISPLAY` (`ZonedDisplay`) unpacking into `(signed_val, raw_is_neg, out_w)`.
///
/// # Arguments
///
/// * `spec` - Source storage pointer and zoned layout parameters.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_unpack_zoned_display_inline<'ctx, 'b, 'e: 'b>(
    spec: &ZonedDisplayUnpackSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>, FastNumericWidth) {
    let d_cnt = usize::from(spec.digits.get());
    let out_w = if d_cnt <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    };
    let (limbs, mut raw_is_neg) =
        collect_zoned_display_limbs(spec, out_w, block, prog_ctx, state, loc);
    if matches!(
        spec.sign,
        NumericSignSpec::SeparateLeading | NumericSignSpec::SeparateTrailing
    ) {
        let sign_idx = if spec.sign == NumericSignSpec::SeparateLeading {
            0
        } else {
            d_cnt
        };
        raw_is_neg = emit_decode_separate_sign_bit(
            spec.ptr,
            sign_idx,
            spec.dialect,
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    let mag = emit_decimal_radix_tree_reduce(limbs, out_w, block, prog_ctx, state, loc);
    let signed_val =
        emit_branchless_xor_sub_negate(mag, raw_is_neg, out_w, block, prog_ctx, state, loc);
    (signed_val, raw_is_neg, out_w)
}

/// Negates `mag` when `is_neg` (`i1`) is `1` via branchless `(mag ^ sign_mask) - sign_mask`.
///
/// # Arguments
///
/// * `mag` - Unsigned magnitude SSA value.
/// * `is_neg` - `i1` negative sign indicator.
/// * `width` - Integer width of `mag`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_branchless_xor_sub_negate<'ctx, 'b, 'e: 'b>(
    mag: Value<'ctx, 'b>,
    is_neg: Value<'ctx, 'b>,
    width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let out_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), width.bit_width()).into();
    let sign_mask = append_val(
        block,
        arith::extsi(is_neg, out_ty, loc),
        prog_ctx.fallback_val,
    );
    let xored = append_val(
        block,
        arith::xori(mag, sign_mask, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::subi(xored, sign_mask, loc),
        prog_ctx.fallback_val,
    )
}

/// Branchlessly encodes one digit nibble `nib` (`0..=9`) plus `pack_neg` (`i1`) into an overpunched `i8` byte.
///
/// # Arguments
///
/// * `nib` - Extracted `0..=9` `i8` nibble.
/// * `pack_neg` - `i1` negative sign flag (`true` encodes negative overpunch including `-0`).
/// * `dialect` - Active [`OverpunchDialect`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_encode_overpunch_byte<'ctx, 'b, 'e: 'b>(
    nib: Value<'ctx, 'b>,
    pack_neg: Value<'ctx, 'b>,
    dialect: OverpunchDialect,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i8_c = |v: i64| -> Value<'ctx, 'b> {
        append_val(
            block,
            arith::constant(raw, IntegerAttribute::new(i8_ty, v).into(), loc),
            prog_ctx.fallback_val,
        )
    };
    match dialect {
        OverpunchDialect::AsciiGnu | OverpunchDialect::MicroFocus => {
            let pos_b = append_val(
                block,
                arith::addi(nib, i8_c(i64::from(b'0')), loc),
                prog_ctx.fallback_val,
            );
            let neg_b = append_val(
                block,
                arith::addi(nib, i8_c(i64::from(b'p')), loc),
                prog_ctx.fallback_val,
            );
            append_val(
                block,
                arith::select(pack_neg, neg_b, pos_b, loc),
                prog_ctx.fallback_val,
            )
        }
        OverpunchDialect::Cobol85Standard => {
            let is_z = append_val(
                block,
                arith::cmpi(raw, CmpiPredicate::Eq, nib, i8_c(0), loc),
                prog_ctx.fallback_val,
            );
            let pos_nz = append_val(
                block,
                arith::addi(nib, i8_c(i64::from(b'A' - 1)), loc),
                prog_ctx.fallback_val,
            );
            let neg_nz = append_val(
                block,
                arith::addi(nib, i8_c(i64::from(b'J' - 1)), loc),
                prog_ctx.fallback_val,
            );
            let pos_b = append_val(
                block,
                arith::select(is_z, i8_c(i64::from(b'{')), pos_nz, loc),
                prog_ctx.fallback_val,
            );
            let neg_b = append_val(
                block,
                arith::select(is_z, i8_c(i64::from(b'}')), neg_nz, loc),
                prog_ctx.fallback_val,
            );
            append_val(
                block,
                arith::select(pack_neg, neg_b, pos_b, loc),
                prog_ctx.fallback_val,
            )
        }
        OverpunchDialect::EbcdicIbm => {
            let pos_b = append_val(
                block,
                arith::ori(nib, i8_c(-64), loc),
                prog_ctx.fallback_val,
            );
            let neg_b = append_val(
                block,
                arith::ori(nib, i8_c(-48), loc),
                prog_ctx.fallback_val,
            );
            append_val(
                block,
                arith::select(pack_neg, neg_b, pos_b, loc),
                prog_ctx.fallback_val,
            )
        }
    }
}
