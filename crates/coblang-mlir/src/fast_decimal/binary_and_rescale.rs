//! Cohesive `binary_and_rescale` submodule for `fast_decimal`.

use super::bcd_comp3::{
    emit_extract_decimal_digits_i8, emit_pack_nibbles_to_comp3,
    emit_pack_nibbles_to_unsigned_zoned_ascii, emit_udiv_rem_u128_by_pow10,
    emit_unpack_zoned_display,
};
use super::outlined_helpers::emit_call_outlined_decimal_helper;
use super::policy_and_plan::{coerce_signed_width, emit_pow10_const};
use super::pow10_math::emit_unpack_comp3_to_int;
use super::zoned_overpunch::{
    emit_apply_iso_rounding, emit_pack_nibbles_to_zoned_display, emit_prepare_top_div_operands,
    emit_unsigned_div_rem, eval_and_round_expr_rhs,
};
use super::{
    Comp3PackSpec, EvaluatedPlanRhs, FastDecimalArithPlan, FastDecimalBlockCache,
    FastDecimalLoadKind, FastDecimalRhs, FastDecimalStoreKind, FastDecimalStoreReq,
    FastNumericWidth, FullBinaryWrapSpec, IsoRoundingSpec, OutlinedDecimalHelperKey,
    PackedBcdUnpackSpec, PackedSignRule, PreWrapRoundedVal, ScaledExprRhsReq, StorePackNegReq,
    TopDivRhsReq, ZonedDisplayPackSpec, ZonedDisplayUnpackSpec, ZonedZeroSignPolicy,
    emit_uint256_const, emit_unpack_unsigned_zoned_ascii,
};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, finish_ok, lower_place_view_ok,
};
use crate::opt_fastpath::{hardware_bounds, pow10_i128};
use coblang_common::{DigitCount, Result};
use coblang_decimal::{OverpunchDialect, Uint256};
use coblang_hir::{HirPlace, NumericSignSpec, Signedness, TruncationPolicy};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm};
use melior::ir::attribute::IntegerAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Type, Value};

/// Evaluates `FastDecimalRhs::TopDiv` with zero-divisor protection and ISO rounding.
///
/// # Arguments
///
/// * `req` - Top-level division operands, scale shift, evaluation width, and rounding mode.
/// * `false_i1` - `i1` `false` constant.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if dividend or divisor lowering fails.
pub(super) fn eval_and_round_top_div_rhs<'ctx, 'b, 'e: 'b>(
    req: &TopDivRhsReq<'_, '_>,
    false_i1: Value<'ctx, 'b>,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<EvaluatedPlanRhs<'ctx, 'b>> {
    let raw = state.ctx.raw();
    let w = req.eval_width;
    let (num_mag, safe_den, true_neg, div_zero) =
        emit_prepare_top_div_operands(req, bb_cache, block, prog_ctx, state, loc);
    if w != FastNumericWidth::Bits64
        && state
            .decimal_policy
            .should_outline_digits(w.max_safe_digits())
    {
        let w_ty: Type<'ctx> = IntegerType::new(raw, w.bit_width()).into();
        let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
        let res = emit_call_outlined_decimal_helper(
            OutlinedDecimalHelperKey::TopDivRemRounded {
                width: w,
                rounding: req.rounding,
            },
            &[num_mag, safe_den, true_neg],
            &[w_ty, i1_ty],
            block,
            prog_ctx,
            state,
            loc,
        );
        let rounded = res.first().copied().unwrap_or(prog_ctx.fallback_val);
        let proh = res.get(1).copied().unwrap_or(false_i1);
        return Ok(EvaluatedPlanRhs {
            rounded_mag: rounded,
            true_neg,
            div_zero,
            proh_err: proh,
            eval_w: w,
        });
    }
    let (q_mag, r_mag) = emit_unsigned_div_rem(num_mag, safe_den, w, block, prog_ctx, state, loc);
    let (rounded, proh) = emit_apply_iso_rounding(
        &IsoRoundingSpec {
            q_mag,
            r_mag,
            safe_den,
            true_neg,
            rounding: req.rounding,
            width: w,
        },
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok(
        EvaluatedPlanRhs {
            rounded_mag: rounded,
            true_neg,
            div_zero,
            proh_err: proh,
            eval_w: w,
        },
        state,
    )
}

/// Evaluates `plan.rhs` and rescales/rounds to `plan.dst_scale`.
///
/// # Arguments
///
/// * `plan` - Classified `FastDecimalArithPlan`.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if operand evaluation fails.
pub(super) fn eval_and_round_plan_rhs<'ctx, 'b, 'e: 'b>(
    plan: &FastDecimalArithPlan<'_>,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<EvaluatedPlanRhs<'ctx, 'b>> {
    let raw = state.ctx.raw();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let false_i1 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );

    match &plan.rhs {
        FastDecimalRhs::Expr { expr, eval_width } => Ok(eval_and_round_expr_rhs(
            &ScaledExprRhsReq {
                expr,
                eval_width: *eval_width,
                dst_scale: plan.dst_scale,
                rounding: plan.rounding,
            },
            false_i1,
            bb_cache,
            block,
            prog_ctx,
            state,
            loc,
        )),
        FastDecimalRhs::TopDiv {
            dividend,
            divisor,
            scale_shift,
            eval_width,
        } => eval_and_round_top_div_rhs(
            &TopDivRhsReq {
                dividend,
                divisor,
                scale_shift: *scale_shift,
                eval_width: *eval_width,
                rounding: plan.rounding,
            },
            false_i1,
            bb_cache,
            block,
            prog_ctx,
            state,
            loc,
        ),
    }
}

/// Emits an unsigned `u128` constant widened to `width`.
///
/// # Arguments
///
/// * `mag` - Unsigned 128-bit magnitude.
/// * `width` - Target `FastNumericWidth`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_u128_mag_const<'ctx, 'b, 'e: 'b>(
    mag: u128,
    width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    emit_uint256_const(
        Uint256::from_limbs([
            u64::try_from(mag & u128::from(u64::MAX)).unwrap_or(0),
            u64::try_from(mag >> 64).unwrap_or(0),
            0,
            0,
        ]),
        width,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Checks hardware min/max bounds for `COMP-5` / `BinaryNoTrunc` destinations and narrows to `spec.store_w`.
///
/// # Arguments
///
/// * `spec` - Rounded magnitude, effective sign, SSA widths, and hardware bounds.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn check_and_wrap_full_binary_store<'ctx, 'b, 'e: 'b>(
    spec: &FullBinaryWrapSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
) {
    let raw = state.ctx.raw();
    let store_ty: Type<'ctx> = IntegerType::new(raw, spec.store_w.bit_width()).into();
    let (min_i128, max_i128) = hardware_bounds(spec.byte_width, spec.sign).unwrap_or((0, 0));
    let z_eval = emit_uint256_const(Uint256::ZERO, spec.eval_w, block, prog_ctx, state, loc);
    let neg_eval = append_val(
        block,
        arith::subi(z_eval, spec.rounded_mag, loc),
        prog_ctx.fallback_val,
    );
    let signed_eval = append_val(
        block,
        arith::select(spec.eff_neg, neg_eval, spec.rounded_mag, loc),
        prog_ctx.fallback_val,
    );
    let min_pos = emit_u128_mag_const(
        min_i128.unsigned_abs(),
        spec.eval_w,
        block,
        prog_ctx,
        state,
        loc,
    );
    let min_c = if min_i128 < 0 {
        append_val(
            block,
            arith::subi(z_eval, min_pos, loc),
            prog_ctx.fallback_val,
        )
    } else {
        min_pos
    };
    let max_c = emit_u128_mag_const(
        max_i128.unsigned_abs(),
        spec.eval_w,
        block,
        prog_ctx,
        state,
        loc,
    );
    let lt = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, signed_eval, min_c, loc),
        prog_ctx.fallback_val,
    );
    let gt = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Sgt, signed_eval, max_c, loc),
        prog_ctx.fallback_val,
    );
    let ov = append_val(block, arith::ori(lt, gt, loc), prog_ctx.fallback_val);
    let mag_store = if spec.eval_w == spec.store_w {
        spec.rounded_mag
    } else {
        append_val(
            block,
            arith::trunci(spec.rounded_mag, store_ty, loc),
            prog_ctx.fallback_val,
        )
    };
    let signed_store = coerce_signed_width(
        signed_eval,
        spec.eval_w,
        spec.store_w,
        block,
        prog_ctx,
        state,
        loc,
    );
    (mag_store, spec.eff_neg, ov, signed_store)
}

/// Computes `rounded_mag % 10^dst_digits` at `eval_w`, outlining `Bits128` modulo under `FastDecimalLoweringPolicy`.
///
/// # Arguments
///
/// * `rounded_mag` - Unsigned rounded magnitude at `eval_w`.
/// * `cap_eval` - `10^dst_digits` constant at `eval_w`.
/// * `wrap_meta` - `(dst_digits, eval_w)` destination digit count and evaluation width.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_decimal_mod_pow10_wrap<'ctx, 'b, 'e: 'b>(
    rounded_mag: Value<'ctx, 'b>,
    cap_eval: Value<'ctx, 'b>,
    wrap_meta: (u8, FastNumericWidth),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let (dst_digits, eval_w) = wrap_meta;
    if eval_w == FastNumericWidth::Bits128 {
        if state.decimal_policy.should_outline_digits(dst_digits) {
            let i128_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 128).into();
            let res = emit_call_outlined_decimal_helper(
                OutlinedDecimalHelperKey::UremPow10U128 { exp: dst_digits },
                &[rounded_mag],
                &[i128_ty],
                block,
                prog_ctx,
                state,
                loc,
            );
            res.first().copied().unwrap_or(prog_ctx.fallback_val)
        } else {
            emit_udiv_rem_u128_by_pow10(rounded_mag, dst_digits, block, prog_ctx, state, loc).1
        }
    } else {
        append_val(
            block,
            arith::remui(rounded_mag, cap_eval, loc),
            prog_ctx.fallback_val,
        )
    }
}

/// Narrows modulo-wrapped `wrapped_eval` to `dst_kind.stored_width()` and computes `(mag_store, final_neg, signed_store)`.
///
/// # Arguments
///
/// * `pre_wrap` - Pre-wrap rounded magnitude, sign, and evaluation width.
/// * `vals` - `(wrapped_eval, false_i1)` modulo-wrapped magnitude at `pre_wrap.eval_w` and `i1` `false`.
/// * `dst_kind` - Target `FastDecimalStoreKind`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn finalize_decimal_wrapped_store<'ctx, 'b, 'e: 'b>(
    pre_wrap: &PreWrapRoundedVal<'ctx, 'b>,
    vals: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    dst_kind: FastDecimalStoreKind,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (wrapped_eval, false_i1) = vals;
    let raw = state.ctx.raw();
    let store_w = dst_kind.stored_width();
    let store_ty: Type<'ctx> = IntegerType::new(raw, store_w.bit_width()).into();
    let mag_store = if pre_wrap.eval_w == store_w {
        wrapped_eval
    } else {
        append_val(
            block,
            arith::trunci(wrapped_eval, store_ty, loc),
            prog_ctx.fallback_val,
        )
    };
    let z_store = emit_uint256_const(Uint256::ZERO, store_w, block, prog_ctx, state, loc);
    let final_neg = if dst_kind.signedness() == Signedness::Signed {
        let nz = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Ne, mag_store, z_store, loc),
            prog_ctx.fallback_val,
        );
        append_val(
            block,
            arith::andi(pre_wrap.true_neg, nz, loc),
            prog_ctx.fallback_val,
        )
    } else {
        false_i1
    };
    let neg_store = append_val(
        block,
        arith::subi(z_store, mag_store, loc),
        prog_ctx.fallback_val,
    );
    let signed_store = append_val(
        block,
        arith::select(final_neg, neg_store, mag_store, loc),
        prog_ctx.fallback_val,
    );
    let _ignored = core::hint::black_box(&(pow10_i128));
    (mag_store, final_neg, signed_store)
}

/// Checks target capacity / hardware bounds and computes `(wrapped_mag_at_store_w, final_neg_i1, overflow_i1, signed_at_store_w)`.
///
/// # Arguments
///
/// * `pre_wrap` - Unsigned rounded magnitude, algebraic sign, and evaluation width.
/// * `dst_kind` - Target `FastDecimalStoreKind`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn check_and_wrap_store_value<'ctx, 'b, 'e: 'b>(
    pre_wrap: &PreWrapRoundedVal<'ctx, 'b>,
    dst_kind: FastDecimalStoreKind,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
) {
    let raw = state.ctx.raw();
    let store_w = dst_kind.stored_width();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let false_i1 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );

    if let FastDecimalStoreKind::BinaryNative {
        byte_width,
        sign,
        trunc: TruncationPolicy::FullBinaryRange | TruncationPolicy::BinaryNoTrunc,
        ..
    } = dst_kind
    {
        let eff_neg = if sign == Signedness::Signed {
            pre_wrap.true_neg
        } else {
            false_i1
        };
        return check_and_wrap_full_binary_store(
            &FullBinaryWrapSpec {
                rounded_mag: pre_wrap.rounded_mag,
                eff_neg,
                eval_w: pre_wrap.eval_w,
                store_w,
                byte_width,
                sign,
            },
            block,
            prog_ctx,
            state,
            loc,
        );
    }

    let dst_digits = match dst_kind {
        FastDecimalStoreKind::BinaryNative { digits, .. }
        | FastDecimalStoreKind::PackedBcd { digits, .. }
        | FastDecimalStoreKind::UnsignedAsciiZoned { digits, .. }
        | FastDecimalStoreKind::ZonedDisplay { digits, .. } => digits.get(),
    };
    let cap_eval = emit_pow10_const(dst_digits, pre_wrap.eval_w, block, prog_ctx, state, loc);
    let ov = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Uge, pre_wrap.rounded_mag, cap_eval, loc),
        prog_ctx.fallback_val,
    );
    let wrapped_eval = emit_decimal_mod_pow10_wrap(
        pre_wrap.rounded_mag,
        cap_eval,
        (dst_digits, pre_wrap.eval_w),
        block,
        prog_ctx,
        state,
        loc,
    );
    let (mag_store, final_neg, signed_store) = finalize_decimal_wrapped_store(
        pre_wrap,
        (wrapped_eval, false_i1),
        dst_kind,
        block,
        prog_ctx,
        state,
        loc,
    );
    (mag_store, final_neg, ov, signed_store)
}

/// Loads a `BinaryNative` integer at `ptr`, extends to `target_width`, and computes `(signed_val, is_neg)`.
///
/// # Arguments
///
/// * `ptr` - Source storage pointer (`!llvm.ptr`).
/// * `layout` - `(byte_width, sign)` native storage byte width and signedness.
/// * `target_width` - Target SSA `FastNumericWidth`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_load_binary_native_from_ptr<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    layout: (u8, Signedness),
    target_width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (byte_width, sign) = layout;
    let raw = state.ctx.raw();
    let target_ty: Type<'ctx> = IntegerType::new(raw, target_width.bit_width()).into();
    let mem_ty: Type<'ctx> = IntegerType::new(raw, u32::from(byte_width) * 8).into();
    let loaded = append_val(
        block,
        llvm::load(raw, ptr, mem_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let ext = match sign {
        Signedness::Signed => arith::extsi(loaded, target_ty, loc),
        Signedness::Unsigned => arith::extui(loaded, target_ty, loc),
    };
    let v = append_val(block, ext, prog_ctx.fallback_val);
    let z = emit_uint256_const(Uint256::ZERO, target_width, block, prog_ctx, state, loc);
    let neg = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, v, z, loc),
        prog_ctx.fallback_val,
    );
    (v, neg)
}

/// Unpacks any `FastDecimalLoadKind` at `ptr` into `(signed_val_at_target_width, raw_is_neg_i1)`.
///
/// # Arguments
///
/// * `ptr` - Source storage pointer (`!llvm.ptr`).
/// * `kind` - Leaf storage codec.
/// * `target_width` - Target SSA width (`Bits64`, `Bits128`, or `Bits256`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_load_fast_decimal_from_ptr<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    kind: FastDecimalLoadKind,
    target_width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let false_i1 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    match kind {
        FastDecimalLoadKind::BinaryNative { byte_width, sign } => emit_load_binary_native_from_ptr(
            ptr,
            (byte_width, sign),
            target_width,
            block,
            prog_ctx,
            state,
            loc,
        ),
        FastDecimalLoadKind::PackedBcd {
            byte_len,
            digits,
            sign_rule,
        } => {
            let spec = PackedBcdUnpackSpec {
                ptr,
                byte_len,
                digits,
                sign_rule,
            };
            let (v, w) = emit_unpack_comp3_to_int(&spec, block, prog_ctx, state, loc);
            let coerced = coerce_signed_width(v, w, target_width, block, prog_ctx, state, loc);
            let z = emit_uint256_const(Uint256::ZERO, target_width, block, prog_ctx, state, loc);
            let neg = append_val(
                block,
                arith::cmpi(raw, CmpiPredicate::Slt, coerced, z, loc),
                prog_ctx.fallback_val,
            );
            (coerced, neg)
        }
        FastDecimalLoadKind::UnsignedAsciiZoned { byte_len } => {
            let (v, w) =
                emit_unpack_unsigned_zoned_ascii(ptr, byte_len, block, prog_ctx, state, loc);
            let coerced = coerce_signed_width(v, w, target_width, block, prog_ctx, state, loc);
            (coerced, false_i1)
        }
        FastDecimalLoadKind::ZonedDisplay {
            digits,
            sign,
            dialect,
        } => {
            let spec = ZonedDisplayUnpackSpec {
                ptr,
                digits,
                sign,
                dialect,
            };
            let (v, raw_neg, w) = emit_unpack_zoned_display(&spec, block, prog_ctx, state, loc);
            let coerced = coerce_signed_width(v, w, target_width, block, prog_ctx, state, loc);
            (coerced, raw_neg)
        }
    }
}

/// Unpacks `place` at `target_width` returning `(signed_val, raw_is_neg)` to seed a `HoistedLoopDecimalSlot`.
///
/// # Arguments
///
/// * `place` - Scalar [`HirPlace`] being hoisted.
/// * `kind` - Leaf storage codec.
/// * `target_width` - Hoisted slot width (`Bits64` or `Bits128`).
/// * `block` - Loop preheader insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if place view lowering fails.
pub(crate) fn eval_fast_decimal_load_with_sign<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    kind: FastDecimalLoadKind,
    target_width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let pv = lower_place_view_ok(place, block, prog_ctx, state);
    finish_ok(
        emit_load_fast_decimal_from_ptr(pv.ptr, kind, target_width, block, prog_ctx, state, loc),
        state,
    )
}

/// Loads `i1` indicating whether a signed `ZonedDisplay` destination currently holds negative zero (`-0`).
///
/// # Arguments
///
/// * `dst_place` - Destination [`HirPlace`].
/// * `zoned_layout` - `(digits, sign, dialect)` of the destination field.
/// * `dst_ptr` - Destination byte pointer (`!llvm.ptr`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_load_zoned_dst_was_neg_zero<'ctx, 'b, 'e: 'b>(
    dst_place: &HirPlace,
    zoned_layout: (DigitCount, NumericSignSpec, OverpunchDialect),
    dst_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    if dst_place.subscripts.is_empty()
        && let Some(hoisted) = prog_ctx
            .hoisted_loop_decimals
            .borrow()
            .get(&dst_place.item)
            .copied()
    {
        let slot_ty: Type<'ctx> = IntegerType::new(raw, hoisted.width.bit_width()).into();
        let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
        let cur_v = append_val(
            block,
            llvm::load(
                raw,
                hoisted.val_slot,
                slot_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        );
        let cur_neg = append_val(
            block,
            llvm::load(
                raw,
                hoisted.neg_slot,
                i1_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        );
        let z_h = emit_uint256_const(Uint256::ZERO, hoisted.width, block, prog_ctx, state, loc);
        let cur_is_z = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Eq, cur_v, z_h, loc),
            prog_ctx.fallback_val,
        );
        return append_val(
            block,
            arith::andi(cur_is_z, cur_neg, loc),
            prog_ctx.fallback_val,
        );
    }
    let (digits, sign, dialect) = zoned_layout;
    let (cur_v, raw_neg, w) = emit_unpack_zoned_display(
        &ZonedDisplayUnpackSpec {
            ptr: dst_ptr,
            digits,
            sign,
            dialect,
        },
        block,
        prog_ctx,
        state,
        loc,
    );
    let z_w = emit_uint256_const(Uint256::ZERO, w, block, prog_ctx, state, loc);
    let cur_is_z = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, cur_v, z_w, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::andi(cur_is_z, raw_neg, loc),
        prog_ctx.fallback_val,
    )
}

/// Resolves the physical sign bit (`pack_neg`) for a destination store, honoring `ZonedZeroSignPolicy`
/// on signed `ZonedDisplay` targets (`-0` on high-order modulo truncation and in-place `-0` preservation).
///
/// # Arguments
///
/// * `req` - Arithmetic plan, pre-wrap rounded value, algebraic sign, and destination pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_resolve_store_pack_neg<'ctx, 'b, 'e: 'b>(
    req: &StorePackNegReq<'_, '_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let FastDecimalStoreKind::ZonedDisplay {
        digits,
        sign,
        dialect,
    } = req.plan.dst_kind
    else {
        return req.alg_neg;
    };
    if sign == NumericSignSpec::Unsigned
        || req.plan.zero_sign_policy == ZonedZeroSignPolicy::MovePositiveZero
    {
        return req.alg_neg;
    }
    let raw = state.ctx.raw();
    let z_eval = emit_uint256_const(
        Uint256::ZERO,
        req.pre_wrap.eval_w,
        block,
        prog_ctx,
        state,
        loc,
    );
    let rounded_nz = append_val(
        block,
        arith::cmpi(
            raw,
            CmpiPredicate::Ne,
            req.pre_wrap.rounded_mag,
            z_eval,
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let mod_neg = append_val(
        block,
        arith::andi(req.pre_wrap.true_neg, rounded_nz, loc),
        prog_ctx.fallback_val,
    );
    if req.plan.zero_sign_policy != ZonedZeroSignPolicy::ArithPreserveExistingNegZero {
        return mod_neg;
    }
    let rounded_is_z = append_val(
        block,
        arith::cmpi(
            raw,
            CmpiPredicate::Eq,
            req.pre_wrap.rounded_mag,
            z_eval,
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let was_nz = emit_load_zoned_dst_was_neg_zero(
        req.plan.dst_place,
        (digits, sign, dialect),
        req.dst_ptr,
        block,
        prog_ctx,
        state,
        loc,
    );
    let pres_neg = append_val(
        block,
        arith::andi(rounded_is_z, was_nz, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::ori(mod_neg, pres_neg, loc),
        prog_ctx.fallback_val,
    )
}

/// Stores a `BinaryNative` integer `signed_store` at `dst_ptr`, truncating from `store_w` to `byte_width * 8` if needed.
///
/// # Arguments
///
/// * `signed_store` - Signed SSA integer at `store_w`.
/// * `widths` - `(byte_width, store_w)` native byte width and storage SSA width.
/// * `dst_ptr` - Destination memory pointer (`!llvm.ptr`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_store_binary_native_value<'ctx, 'b, 'e: 'b>(
    signed_store: Value<'ctx, 'b>,
    widths: (u8, FastNumericWidth),
    dst_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (byte_width, store_w) = widths;
    let raw = state.ctx.raw();
    let dst_bits = u32::from(byte_width) * 8;
    let out_v = if dst_bits == store_w.bit_width() {
        signed_store
    } else {
        let mem_ty: Type<'ctx> = IntegerType::new(raw, dst_bits).into();
        append_val(
            block,
            arith::trunci(signed_store, mem_ty, loc),
            prog_ctx.fallback_val,
        )
    };
    let _ignored = block.append_operation(llvm::store(
        raw,
        out_v,
        dst_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
}

/// Packs `(mag_store, pack_neg)` into a `PackedBcd` destination at `dst_ptr` (inline or outlined).
///
/// # Arguments
///
/// * `vals` - `(mag_store, pack_neg)` at `store_w`.
/// * `layout` - `(digits, sign_rule, store_w)` packed BCD layout and SSA width.
/// * `dst_ptr` - Destination memory pointer (`!llvm.ptr`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_store_packed_bcd_value<'ctx, 'b, 'e: 'b>(
    vals: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    layout: (DigitCount, PackedSignRule, FastNumericWidth),
    dst_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (mag_store, pack_neg) = vals;
    let (digits, sign_rule, store_w) = layout;
    if state
        .decimal_policy
        .should_outline_codec_digits(digits.get())
    {
        let _ignored = emit_call_outlined_decimal_helper(
            OutlinedDecimalHelperKey::PackPackedBcd { digits, sign_rule },
            &[mag_store, pack_neg, dst_ptr],
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
        return;
    }
    let nibs = emit_extract_decimal_digits_i8(
        mag_store,
        store_w,
        digits.get(),
        block,
        prog_ctx,
        state,
        loc,
    );
    emit_pack_nibbles_to_comp3(
        &Comp3PackSpec {
            nibbles_msb: &nibs,
            is_neg: pack_neg,
            sign_rule,
            dst_ptr,
        },
        block,
        prog_ctx,
        state,
        loc,
    );
}

/// Packs `(mag_store, pack_neg)` into a `ZonedDisplay` destination at `dst_ptr` (inline or outlined).
///
/// # Arguments
///
/// * `vals` - `(mag_store, pack_neg)` at `store_w`.
/// * `layout` - `(digits, sign, dialect)` zoned display layout.
/// * `dst_info` - `(dst_ptr, store_w)` destination pointer and storage SSA width.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_store_zoned_display_value<'ctx, 'b, 'e: 'b>(
    vals: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    layout: (DigitCount, NumericSignSpec, OverpunchDialect),
    dst_info: (Value<'ctx, 'b>, FastNumericWidth),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (mag_store, pack_neg) = vals;
    let (digits, sign, dialect) = layout;
    let (dst_ptr, store_w) = dst_info;
    if state
        .decimal_policy
        .should_outline_codec_digits(digits.get())
    {
        let _ignored = emit_call_outlined_decimal_helper(
            OutlinedDecimalHelperKey::PackZonedDisplay {
                digits,
                sign,
                dialect,
            },
            &[mag_store, pack_neg, dst_ptr],
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
        return;
    }
    let nibs = emit_extract_decimal_digits_i8(
        mag_store,
        store_w,
        digits.get(),
        block,
        prog_ctx,
        state,
        loc,
    );
    emit_pack_nibbles_to_zoned_display(
        &ZonedDisplayPackSpec {
            nibbles_msb: &nibs,
            pack_neg,
            sign,
            dialect,
            dst_ptr,
        },
        block,
        prog_ctx,
        state,
        loc,
    );
}

/// Emits physical memory store of `(mag_store, pack_neg, signed_store)` into `dst_ptr` according to `dst_kind`.
///
/// # Arguments
///
/// * `vals` - `(mag_store, pack_neg, signed_store)` at `dst_kind.stored_width()`.
/// * `dst_kind` - Destination `FastDecimalStoreKind`.
/// * `dst_ptr` - Destination memory pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_store_fast_decimal_value<'ctx, 'b, 'e: 'b>(
    vals: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>),
    dst_kind: FastDecimalStoreKind,
    dst_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (mag_store, pack_neg, signed_store) = vals;
    let store_w = dst_kind.stored_width();
    match dst_kind {
        FastDecimalStoreKind::BinaryNative { byte_width, .. } => {
            emit_store_binary_native_value(
                signed_store,
                (byte_width, store_w),
                dst_ptr,
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        FastDecimalStoreKind::PackedBcd {
            digits, sign_rule, ..
        } => {
            emit_store_packed_bcd_value(
                (mag_store, pack_neg),
                (digits, sign_rule, store_w),
                dst_ptr,
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        FastDecimalStoreKind::UnsignedAsciiZoned { digits, .. } => {
            if state
                .decimal_policy
                .should_outline_codec_digits(digits.get())
            {
                let _ignored = emit_call_outlined_decimal_helper(
                    OutlinedDecimalHelperKey::PackUnsignedAsciiZoned { digits },
                    &[mag_store, dst_ptr],
                    &[],
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
                return;
            }
            let nibs = emit_extract_decimal_digits_i8(
                mag_store,
                store_w,
                digits.get(),
                block,
                prog_ctx,
                state,
                loc,
            );
            emit_pack_nibbles_to_unsigned_zoned_ascii(&nibs, dst_ptr, block, prog_ctx, state, loc);
        }
        FastDecimalStoreKind::ZonedDisplay {
            digits,
            sign,
            dialect,
        } => {
            emit_store_zoned_display_value(
                (mag_store, pack_neg),
                (digits, sign, dialect),
                (dst_ptr, store_w),
                block,
                prog_ctx,
                state,
                loc,
            );
        }
    }
}

/// Stores `(mag_store, pack_neg, signed_store)` into a hoisted loop `alloca` slot if `req.dst_place` is active in
/// `prog_ctx.hoisted_loop_decimals`, or packs directly into `req.dst_ptr` otherwise.
///
/// # Arguments
///
/// * `req` - Store triple and destination place/kind/pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_store_or_hoist_fast_decimal_value<'ctx, 'b, 'e: 'b>(
    req: &FastDecimalStoreReq<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    if req.dst_place.subscripts.is_empty()
        && let Some(hoisted) = prog_ctx
            .hoisted_loop_decimals
            .borrow()
            .get(&req.dst_place.item)
            .copied()
    {
        let raw = state.ctx.raw();
        let _ignored = block.append_operation(llvm::store(
            raw,
            req.signed_store,
            hoisted.val_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let _ignored = block.append_operation(llvm::store(
            raw,
            req.pack_neg,
            hoisted.neg_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
        let one = append_val(
            block,
            arith::constant(raw, IntegerAttribute::new(i1_ty, 1).into(), loc),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            one,
            hoisted.dirty_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        return;
    }
    emit_store_fast_decimal_value(
        (req.mag_store, req.pack_neg, req.signed_store),
        req.dst_kind,
        req.dst_ptr,
        block,
        prog_ctx,
        state,
        loc,
    );
}
