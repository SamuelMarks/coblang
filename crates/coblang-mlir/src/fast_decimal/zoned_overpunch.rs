//! Cohesive `zoned_overpunch` submodule for `fast_decimal`.

use super::bcd_comp3::{
    emit_encode_overpunch_byte, emit_store_bytes_simd, emit_udiv_rem_u128_by_pow10,
};
use super::binary_and_rescale::emit_load_fast_decimal_from_ptr;
use super::outlined_helpers::emit_call_outlined_decimal_helper;
use super::policy_and_plan::{coerce_signed_width, emit_pow10_const};
use super::{
    AddSubKind, EvaluatedPlanRhs, FastDecimalAddSubExprReq, FastDecimalBlockCache, FastDecimalExpr,
    FastDecimalLoadExprReq, FastDecimalModRemExprReq, FastNumericWidth, IsoRoundingSpec,
    OutlinedDecimalHelperKey, RescaleDownMagReq, ScaledExprRhsReq, TopDivRhsReq,
    ZonedDisplayPackSpec, emit_uint256_const,
};
use crate::lower_from_hir::{
    FastIntModRemSpec, ModuleLowerState, ProgramLowerCtx, append_val, emit_fast_int_mod_rem,
    finish_ok, keep_ok, lower_place_view_ok,
};
use crate::opt_fastpath::FastIntWidth;
use coblang_common::Result;
use coblang_decimal::Uint256;
use coblang_hir::{HirRounding, NumericSignSpec};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::IntegerAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

/// Packs `digits` `i8` nibbles (`0..=9`) plus `spec.pack_neg` into a signed or EBCDIC `USAGE DISPLAY` (`ZonedDisplay`) buffer.
///
/// # Arguments
///
/// * `spec` - Extracted nibbles, physical sign flag, zoned layout, and destination pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_pack_nibbles_to_zoned_display<'ctx, 'b, 'e: 'b>(
    spec: &ZonedDisplayPackSpec<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let zero_u8 = spec.dialect.zero_digit_byte();
    let zero_ch = append_val(
        block,
        arith::constant(
            raw,
            IntegerAttribute::new(i8_ty, i64::from(zero_u8)).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let make_sep_sign = || -> Value<'ctx, 'b> {
        let (plus_u8, minus_u8) = spec.dialect.separate_sign_bytes();
        let plus_c = append_val(
            block,
            arith::constant(
                raw,
                IntegerAttribute::new(i8_ty, i64::from(plus_u8)).into(),
                loc,
            ),
            prog_ctx.fallback_val,
        );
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
            arith::select(spec.pack_neg, minus_c, plus_c, loc),
            prog_ctx.fallback_val,
        )
    };

    let last_idx = spec.nibbles_msb.len() - 1;
    let mut out_bytes = Vec::with_capacity(spec.nibbles_msb.len() + 1);
    if spec.sign == NumericSignSpec::SeparateLeading {
        out_bytes.push(make_sep_sign());
    }
    for (idx, &nib) in spec.nibbles_msb.iter().enumerate() {
        let byte_val = match spec.sign {
            NumericSignSpec::EmbeddedLeading if idx == 0 => emit_encode_overpunch_byte(
                nib,
                spec.pack_neg,
                spec.dialect,
                block,
                prog_ctx,
                state,
                loc,
            ),
            NumericSignSpec::EmbeddedTrailing if idx == last_idx => emit_encode_overpunch_byte(
                nib,
                spec.pack_neg,
                spec.dialect,
                block,
                prog_ctx,
                state,
                loc,
            ),
            _ => append_val(block, arith::addi(nib, zero_ch, loc), prog_ctx.fallback_val),
        };
        out_bytes.push(byte_val);
    }
    if spec.sign == NumericSignSpec::SeparateTrailing {
        out_bytes.push(make_sep_sign());
    }
    emit_store_bytes_simd(&out_bytes, spec.dst_ptr, block, prog_ctx, state, loc);
}

/// Emits a signed `i128` fixed-point mantissa constant at `target_width`.
///
/// # Arguments
///
/// * `mantissa` - Signed unscaled `i128` constant value.
/// * `target_width` - Target SSA `FastNumericWidth`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_fast_decimal_const<'ctx, 'b, 'e: 'b>(
    mantissa: i128,
    target_width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let mag = mantissa.unsigned_abs();
    let lo = u64::try_from(mag & u128::from(u64::MAX)).unwrap_or(0);
    let hi = u64::try_from(mag >> 64).unwrap_or(0);
    let pos_v = emit_uint256_const(
        Uint256::from_limbs([lo, hi, 0, 0]),
        target_width,
        block,
        prog_ctx,
        state,
        loc,
    );
    if mantissa < 0 {
        let z = emit_uint256_const(Uint256::ZERO, target_width, block, prog_ctx, state, loc);
        append_val(block, arith::subi(z, pos_v, loc), prog_ctx.fallback_val)
    } else {
        pos_v
    }
}

/// Evaluates a `FastDecimalExpr::Load` leaf using `bb_cache`, hoisted loop slots, or memory unpacking.
///
/// # Arguments
///
/// * `req` - Leaf place, codec, scale, and target SSA width.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if place view lowering fails.
pub(super) fn eval_fast_decimal_load_expr<'ctx, 'b, 'e: 'b>(
    req: &FastDecimalLoadExprReq<'_>,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let raw = state.ctx.raw();
    if req.place.subscripts.is_empty() {
        if let Some(cached) = bb_cache.get_matching(req.place.item, req.scale) {
            return Ok(coerce_signed_width(
                cached.signed_val,
                cached.width,
                req.target_width,
                block,
                prog_ctx,
                state,
                loc,
            ));
        }
        if let Some(hoisted) = prog_ctx
            .hoisted_loop_decimals
            .borrow()
            .get(&req.place.item)
            .copied()
            .filter(|h| h.scale == req.scale)
        {
            let slot_ty: Type<'ctx> = IntegerType::new(raw, hoisted.width.bit_width()).into();
            let slot_val = append_val(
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
            return Ok(coerce_signed_width(
                slot_val,
                hoisted.width,
                req.target_width,
                block,
                prog_ctx,
                state,
                loc,
            ));
        }
    }
    let pv = lower_place_view_ok(req.place, block, prog_ctx, state);
    let (val, _) = emit_load_fast_decimal_from_ptr(
        pv.ptr,
        req.kind,
        req.target_width,
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok(val, state)
}

/// Evaluates a `FastDecimalExpr::AddSub` node at `req.target_width`.
///
/// # Arguments
///
/// * `req` - Operator kind, operands, scale alignment, and target width.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if operand evaluation fails.
pub(super) fn eval_fast_decimal_add_sub_expr<'ctx, 'b, 'e: 'b>(
    req: &FastDecimalAddSubExprReq<'_, '_>,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let mut lv = eval_fast_decimal_expr_ok(
        req.lhs,
        req.target_width,
        bb_cache,
        block,
        prog_ctx,
        state,
        loc,
    );
    let mut rv = eval_fast_decimal_expr_ok(
        req.rhs,
        req.target_width,
        bb_cache,
        block,
        prog_ctx,
        state,
        loc,
    );
    if req.align.lhs_scale_up > 0 {
        let f = emit_pow10_const(
            req.align.lhs_scale_up,
            req.target_width,
            block,
            prog_ctx,
            state,
            loc,
        );
        lv = append_val(block, arith::muli(lv, f, loc), prog_ctx.fallback_val);
    }
    if req.align.rhs_scale_up > 0 {
        let f = emit_pow10_const(
            req.align.rhs_scale_up,
            req.target_width,
            block,
            prog_ctx,
            state,
            loc,
        );
        rv = append_val(block, arith::muli(rv, f, loc), prog_ctx.fallback_val);
    }
    let op = match req.kind {
        AddSubKind::Add => arith::addi(lv, rv, loc),
        AddSubKind::Sub => arith::subi(lv, rv, loc),
    };
    finish_ok(append_val(block, op, prog_ctx.fallback_val), state)
}

/// Evaluates a `FastDecimalExpr::IntModRem` node (`FUNCTION MOD` / `FUNCTION REM`) via `i64` fast integer lowering.
///
/// # Arguments
///
/// * `req` - Modulo semantics, dividend/divisor expressions, and target width.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if operand or integer modulo lowering fails.
pub(super) fn eval_fast_decimal_mod_rem_expr<'ctx, 'b, 'e: 'b>(
    req: &FastDecimalModRemExprReq<'_, '_>,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let i64_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 64).into();
    let lv = eval_fast_decimal_expr_ok(
        req.dividend,
        FastNumericWidth::Bits64,
        bb_cache,
        block,
        prog_ctx,
        state,
        loc,
    );
    let rv = eval_fast_decimal_expr_ok(
        req.divisor,
        FastNumericWidth::Bits64,
        bb_cache,
        block,
        prog_ctx,
        state,
        loc,
    );
    let fb = prog_ctx.fallback_val;
    let rem64 = keep_ok(
        emit_fast_int_mod_rem(
            &FastIntModRemSpec {
                operands: (lv, rv),
                semantics: req.semantics,
                ec_opt: None,
                width: FastIntWidth::I64,
                int_ty: i64_ty,
            },
            block,
            prog_ctx,
            state,
            loc,
        ),
        fb,
        state,
    );
    finish_ok(
        coerce_signed_width(
            rem64,
            FastNumericWidth::Bits64,
            req.target_width,
            block,
            prog_ctx,
            state,
            loc,
        ),
        state,
    )
}

/// Evaluates a `FastDecimalExpr::Neg` node (`0 - inner`) at `target_width`.
///
/// # Arguments
///
/// * `inner` - Negated operand expression.
/// * `target_width` - Target SSA width.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if operand evaluation fails.
pub(super) fn eval_fast_decimal_neg_expr<'ctx, 'b, 'e: 'b>(
    inner: &FastDecimalExpr<'_>,
    target_width: FastNumericWidth,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let v = eval_fast_decimal_expr_ok(inner, target_width, bb_cache, block, prog_ctx, state, loc);
    let z = emit_uint256_const(Uint256::ZERO, target_width, block, prog_ctx, state, loc);
    finish_ok(
        append_val(block, arith::subi(z, v, loc), prog_ctx.fallback_val),
        state,
    )
}

/// Evaluates a `FastDecimalExpr::Mul` node (`lhs * rhs`) at `target_width`.
///
/// # Arguments
///
/// * `operands` - `(lhs, rhs)` factor expressions.
/// * `target_width` - Target SSA width.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if factor evaluation fails.
pub(super) fn eval_fast_decimal_mul_expr<'ctx, 'b, 'e: 'b>(
    operands: (&FastDecimalExpr<'_>, &FastDecimalExpr<'_>),
    target_width: FastNumericWidth,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let (lhs, rhs) = operands;
    let lv = eval_fast_decimal_expr_ok(lhs, target_width, bb_cache, block, prog_ctx, state, loc);
    let rv = eval_fast_decimal_expr_ok(rhs, target_width, bb_cache, block, prog_ctx, state, loc);
    finish_ok(
        append_val(block, arith::muli(lv, rv, loc), prog_ctx.fallback_val),
        state,
    )
}

/// Evaluates a `FastDecimalExpr` into a signed SSA integer at `target_width` (`i64`, `i128`, or `i256`).
///
/// # Arguments
///
/// * `expr` - Verified fixed-point expression tree.
/// * `target_width` - Target SSA width.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if place view lowering fails.
pub(crate) fn eval_fast_decimal_expr<'ctx, 'b, 'e: 'b>(
    expr: &FastDecimalExpr<'_>,
    target_width: FastNumericWidth,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    match expr {
        FastDecimalExpr::Const { mantissa, .. } => Ok(emit_fast_decimal_const(
            *mantissa,
            target_width,
            block,
            prog_ctx,
            state,
            loc,
        )),
        FastDecimalExpr::Load {
            place, kind, scale, ..
        } => eval_fast_decimal_load_expr(
            &FastDecimalLoadExprReq {
                place,
                kind: *kind,
                scale: *scale,
                target_width,
            },
            bb_cache,
            block,
            prog_ctx,
            state,
            loc,
        ),
        FastDecimalExpr::Neg { inner, .. } => {
            eval_fast_decimal_neg_expr(inner, target_width, bb_cache, block, prog_ctx, state, loc)
        }
        FastDecimalExpr::AddSub {
            kind,
            lhs,
            rhs,
            align,
        } => eval_fast_decimal_add_sub_expr(
            &FastDecimalAddSubExprReq {
                kind: *kind,
                lhs,
                rhs,
                align: *align,
                target_width,
            },
            bb_cache,
            block,
            prog_ctx,
            state,
            loc,
        ),
        FastDecimalExpr::Mul { lhs, rhs, .. } => eval_fast_decimal_mul_expr(
            (lhs, rhs),
            target_width,
            bb_cache,
            block,
            prog_ctx,
            state,
            loc,
        ),
        FastDecimalExpr::IntModRem {
            semantics,
            dividend,
            divisor,
            ..
        } => eval_fast_decimal_mod_rem_expr(
            &FastDecimalModRemExprReq {
                semantics: *semantics,
                dividend,
                divisor,
                target_width,
            },
            bb_cache,
            block,
            prog_ctx,
            state,
            loc,
        ),
    }
}

/// Evaluates [`eval_fast_decimal_expr`], deferring any error into `state.deferred_error`.
///
/// # Arguments
///
/// * `expr` - Verified fixed-point expression tree.
/// * `target_width` - Target SSA width.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn eval_fast_decimal_expr_ok<'ctx, 'b, 'e: 'b>(
    expr: &FastDecimalExpr<'_>,
    target_width: FastNumericWidth,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let fb = prog_ctx.fallback_val;
    keep_ok(
        eval_fast_decimal_expr(expr, target_width, bb_cache, block, prog_ctx, state, loc),
        fb,
        state,
    )
}

/// Emits unsigned `(q_mag, r_mag)` for `num_mag / safe_den` at `width` (using `u128` fast dispatch when `width == Bits256` and operands fit in `u128`).
///
/// # Arguments
///
/// * `num_mag` - Unsigned numerator at `width`.
/// * `safe_den` - Strictly positive unsigned denominator (`>= 1`) at `width`.
/// * `width` - Evaluation width.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_unsigned_div_rem<'ctx, 'b, 'e: 'b>(
    num_mag: Value<'ctx, 'b>,
    safe_den: Value<'ctx, 'b>,
    width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    emit_unsigned_div_rem_inline(num_mag, safe_den, width, block, prog_ctx, state, loc)
}

/// Emits inline unsigned `(q_mag, r_mag)` for `num_mag / safe_den` at `width`.
///
/// # Arguments
///
/// * `num_mag` - Unsigned numerator at `width`.
/// * `safe_den` - Strictly positive unsigned denominator (`>= 1`) at `width`.
/// * `width` - Evaluation width.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_unsigned_div_rem_inline<'ctx, 'b, 'e: 'b>(
    num_mag: Value<'ctx, 'b>,
    safe_den: Value<'ctx, 'b>,
    width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let q_mag = if width == FastNumericWidth::Bits256 {
        let i256_ty: Type<'ctx> = IntegerType::new(raw, 256).into();
        let i128_ty: Type<'ctx> = IntegerType::new(raw, 128).into();
        let u128_max = emit_uint256_const(
            Uint256::from_limbs([u64::MAX, u64::MAX, 0, 0]),
            FastNumericWidth::Bits256,
            block,
            prog_ctx,
            state,
            loc,
        );
        let both_or = append_val(
            block,
            arith::ori(num_mag, safe_den, loc),
            prog_ctx.fallback_val,
        );
        let fits_128 = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Ule, both_or, u128_max, loc),
            prog_ctx.fallback_val,
        );

        let then_reg = Region::new();
        let then_blk = then_reg.append_block(Block::new(&[]));
        let n128 = append_val(
            &then_blk,
            arith::trunci(num_mag, i128_ty, loc),
            prog_ctx.fallback_val,
        );
        let d128 = append_val(
            &then_blk,
            arith::trunci(safe_den, i128_ty, loc),
            prog_ctx.fallback_val,
        );
        let q128 = append_val(
            &then_blk,
            arith::divui(n128, d128, loc),
            prog_ctx.fallback_val,
        );
        let q128_ext = append_val(
            &then_blk,
            arith::extui(q128, i256_ty, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = then_blk.append_operation(scf::r#yield(&[q128_ext], loc));

        let else_reg = Region::new();
        let else_blk = else_reg.append_block(Block::new(&[]));
        let q256 = append_val(
            &else_blk,
            arith::divui(num_mag, safe_den, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = else_blk.append_operation(scf::r#yield(&[q256], loc));

        append_val(
            block,
            scf::r#if(fits_128, &[i256_ty], then_reg, else_reg, loc),
            prog_ctx.fallback_val,
        )
    } else {
        append_val(
            block,
            arith::divui(num_mag, safe_den, loc),
            prog_ctx.fallback_val,
        )
    };
    let prod = append_val(
        block,
        arith::muli(q_mag, safe_den, loc),
        prog_ctx.fallback_val,
    );
    let r_mag = append_val(
        block,
        arith::subi(num_mag, prod, loc),
        prog_ctx.fallback_val,
    );
    (q_mag, r_mag)
}

/// Emits the `i1` increment predicate for ISO `NEAREST-EVEN` (banker's) rounding.
///
/// # Arguments
///
/// * `spec` - Quotient, remainder, divisor, and evaluation `FastNumericWidth`.
/// * `rem_preds` - `(rem_nz, z_w)` non-zero remainder `i1` predicate and zero constant at `spec.width`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_nearest_even_increment_cond<'ctx, 'b, 'e: 'b>(
    spec: &IsoRoundingSpec<'ctx, 'b>,
    rem_preds: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let (rem_nz, z_w) = rem_preds;
    let raw = state.ctx.raw();
    let rem_comp = append_val(
        block,
        arith::subi(spec.safe_den, spec.r_mag, loc),
        prog_ctx.fallback_val,
    );
    let gt_half = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Ugt, spec.r_mag, rem_comp, loc),
        prog_ctx.fallback_val,
    );
    let eq_half = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, spec.r_mag, rem_comp, loc),
        prog_ctx.fallback_val,
    );
    let one_w = emit_uint256_const(Uint256::ONE, spec.width, block, prog_ctx, state, loc);
    let q_bit = append_val(
        block,
        arith::andi(spec.q_mag, one_w, loc),
        prog_ctx.fallback_val,
    );
    let q_odd = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Ne, q_bit, z_w, loc),
        prog_ctx.fallback_val,
    );
    let tie_odd = append_val(
        block,
        arith::andi(eq_half, q_odd, loc),
        prog_ctx.fallback_val,
    );
    let half_cond = append_val(
        block,
        arith::ori(gt_half, tie_odd, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::andi(rem_nz, half_cond, loc),
        prog_ctx.fallback_val,
    )
}

/// Emits `rem_nz && cmpi(pred, r_mag, safe_den - r_mag)` for `NEAREST-AWAY-FROM-ZERO` / `NEAREST-TOWARD-ZERO`.
///
/// # Arguments
///
/// * `spec` - Quotient, remainder, and divisor at `spec.width`.
/// * `rem_nz` - `i1` predicate indicating `spec.r_mag != 0`.
/// * `pred` - Unsigned comparison predicate (`Uge` or `Ugt`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_halfway_rounding_cond<'ctx, 'b, 'e: 'b>(
    spec: &IsoRoundingSpec<'ctx, 'b>,
    rem_nz: Value<'ctx, 'b>,
    pred: CmpiPredicate,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let rem_comp = append_val(
        block,
        arith::subi(spec.safe_den, spec.r_mag, loc),
        prog_ctx.fallback_val,
    );
    let cmp_half = append_val(
        block,
        arith::cmpi(state.ctx.raw(), pred, spec.r_mag, rem_comp, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::andi(rem_nz, cmp_half, loc),
        prog_ctx.fallback_val,
    )
}

/// Applies all 8 ISO/IEC 1989:2023 `HirRounding` modes to `spec`, returning `(rounded_mag, prohibited_err_i1)`.
///
/// # Arguments
///
/// * `spec` - Unsigned quotient/remainder/divisor, algebraic sign, rounding mode, and width.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_apply_iso_rounding<'ctx, 'b, 'e: 'b>(
    spec: &IsoRoundingSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let work_ty: Type<'ctx> = IntegerType::new(raw, spec.width.bit_width()).into();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let false_i1 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    let true_i1 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 1).into(), loc),
        prog_ctx.fallback_val,
    );
    let z_w = emit_uint256_const(Uint256::ZERO, spec.width, block, prog_ctx, state, loc);
    let rem_nz = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Ne, spec.r_mag, z_w, loc),
        prog_ctx.fallback_val,
    );

    let inc_i1 = match spec.rounding {
        HirRounding::Truncate => return (spec.q_mag, false_i1),
        HirRounding::Prohibited => return (spec.q_mag, rem_nz),
        HirRounding::AwayFromZero => rem_nz,
        HirRounding::TowardGreater => {
            let is_pos = append_val(
                block,
                arith::xori(spec.true_neg, true_i1, loc),
                prog_ctx.fallback_val,
            );
            append_val(
                block,
                arith::andi(rem_nz, is_pos, loc),
                prog_ctx.fallback_val,
            )
        }
        HirRounding::TowardLesser => append_val(
            block,
            arith::andi(rem_nz, spec.true_neg, loc),
            prog_ctx.fallback_val,
        ),
        HirRounding::NearestAwayFromZero => emit_halfway_rounding_cond(
            spec,
            rem_nz,
            CmpiPredicate::Uge,
            block,
            prog_ctx,
            state,
            loc,
        ),
        HirRounding::NearestTowardZero => emit_halfway_rounding_cond(
            spec,
            rem_nz,
            CmpiPredicate::Ugt,
            block,
            prog_ctx,
            state,
            loc,
        ),
        HirRounding::NearestEven => {
            emit_nearest_even_increment_cond(spec, (rem_nz, z_w), block, prog_ctx, state, loc)
        }
    };
    let inc_w = append_val(
        block,
        arith::extui(inc_i1, work_ty, loc),
        prog_ctx.fallback_val,
    );
    let rounded = append_val(
        block,
        arith::addi(spec.q_mag, inc_w, loc),
        prog_ctx.fallback_val,
    );
    (rounded, false_i1)
}

/// Divides `req.mag` by `10^req.drop` and applies `req.rounding`, outlining wide divisions under `FastDecimalLoweringPolicy`.
///
/// # Arguments
///
/// * `req` - Magnitude, sign, drop exponent, rounding mode, and width.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_rescale_down_expr_mag<'ctx, 'b, 'e: 'b>(
    req: &RescaleDownMagReq<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let w = req.width;
    if w != FastNumericWidth::Bits64
        && state
            .decimal_policy
            .should_outline_digits(w.max_safe_digits())
    {
        let w_ty: Type<'ctx> = IntegerType::new(raw, w.bit_width()).into();
        let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
        let res = emit_call_outlined_decimal_helper(
            OutlinedDecimalHelperKey::UdivRemPow10Rounded {
                width: w,
                exp: req.drop,
                rounding: req.rounding,
            },
            &[req.mag, req.is_neg],
            &[w_ty, i1_ty],
            block,
            prog_ctx,
            state,
            loc,
        );
        let rounded = res.first().copied().unwrap_or(prog_ctx.fallback_val);
        let proh = res.get(1).copied().unwrap_or(req.false_i1);
        return (rounded, proh);
    }
    let den = emit_pow10_const(req.drop, w, block, prog_ctx, state, loc);
    let (q_mag, r_mag) = if w == FastNumericWidth::Bits128 {
        emit_udiv_rem_u128_by_pow10(req.mag, req.drop, block, prog_ctx, state, loc)
    } else {
        emit_unsigned_div_rem(req.mag, den, w, block, prog_ctx, state, loc)
    };
    emit_apply_iso_rounding(
        &IsoRoundingSpec {
            q_mag,
            r_mag,
            safe_den: den,
            true_neg: req.is_neg,
            rounding: req.rounding,
            width: w,
        },
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Evaluates `FastDecimalRhs::Expr` and rescales/rounds to `req.dst_scale`.
///
/// # Arguments
///
/// * `req` - Expression, evaluation width, destination scale, and rounding mode.
/// * `false_i1` - `i1` `false` constant.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn eval_and_round_expr_rhs<'ctx, 'b, 'e: 'b>(
    req: &ScaledExprRhsReq<'_, '_>,
    false_i1: Value<'ctx, 'b>,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> EvaluatedPlanRhs<'ctx, 'b> {
    let w = req.eval_width;
    let raw_v = eval_fast_decimal_expr_ok(req.expr, w, bb_cache, block, prog_ctx, state, loc);
    let z_w = emit_uint256_const(Uint256::ZERO, w, block, prog_ctx, state, loc);
    let is_neg = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Slt, raw_v, z_w, loc),
        prog_ctx.fallback_val,
    );
    let neg_v = append_val(block, arith::subi(z_w, raw_v, loc), prog_ctx.fallback_val);
    let mag = append_val(
        block,
        arith::select(is_neg, neg_v, raw_v, loc),
        prog_ctx.fallback_val,
    );
    let (es, _) = req.expr.scale_and_digits();
    let diff = i32::from(req.dst_scale) - i32::from(es);
    match diff.cmp(&0) {
        core::cmp::Ordering::Equal => EvaluatedPlanRhs {
            rounded_mag: mag,
            true_neg: is_neg,
            div_zero: false_i1,
            proh_err: false_i1,
            eval_w: w,
        },
        core::cmp::Ordering::Greater => {
            let up = u8::try_from(diff).unwrap_or(0);
            let f = emit_pow10_const(up, w, block, prog_ctx, state, loc);
            let scaled = append_val(block, arith::muli(mag, f, loc), prog_ctx.fallback_val);
            EvaluatedPlanRhs {
                rounded_mag: scaled,
                true_neg: is_neg,
                div_zero: false_i1,
                proh_err: false_i1,
                eval_w: w,
            }
        }
        core::cmp::Ordering::Less => {
            let drop = u8::try_from(-diff).unwrap_or(0);
            let (rounded, proh) = emit_rescale_down_expr_mag(
                &RescaleDownMagReq {
                    mag,
                    is_neg,
                    false_i1,
                    drop,
                    rounding: req.rounding,
                    width: w,
                },
                block,
                prog_ctx,
                state,
                loc,
            );
            EvaluatedPlanRhs {
                rounded_mag: rounded,
                true_neg: is_neg,
                div_zero: false_i1,
                proh_err: proh,
                eval_w: w,
            }
        }
    }
}

/// Evaluates `dividend` and `divisor`, extracts signs and safe unsigned magnitudes, and applies `scale_shift`.
///
/// # Arguments
///
/// * `req` - Top-level division operands, scale shift, and evaluation width.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_prepare_top_div_operands<'ctx, 'b, 'e: 'b>(
    req: &TopDivRhsReq<'_, '_>,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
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
    let w = req.eval_width;
    let num_s = eval_fast_decimal_expr_ok(req.dividend, w, bb_cache, block, prog_ctx, state, loc);
    let den_s = eval_fast_decimal_expr_ok(req.divisor, w, bb_cache, block, prog_ctx, state, loc);
    let z_w = emit_uint256_const(Uint256::ZERO, w, block, prog_ctx, state, loc);
    let one_w = emit_uint256_const(Uint256::ONE, w, block, prog_ctx, state, loc);
    let num_neg = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, num_s, z_w, loc),
        prog_ctx.fallback_val,
    );
    let den_neg = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, den_s, z_w, loc),
        prog_ctx.fallback_val,
    );
    let mut num_mag = append_val(
        block,
        arith::select(
            num_neg,
            append_val(block, arith::subi(z_w, num_s, loc), prog_ctx.fallback_val),
            num_s,
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let raw_den_mag = append_val(
        block,
        arith::select(
            den_neg,
            append_val(block, arith::subi(z_w, den_s, loc), prog_ctx.fallback_val),
            den_s,
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let div_zero = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, raw_den_mag, z_w, loc),
        prog_ctx.fallback_val,
    );
    let mut safe_den = append_val(
        block,
        arith::select(div_zero, one_w, raw_den_mag, loc),
        prog_ctx.fallback_val,
    );
    match req.scale_shift.cmp(&0) {
        core::cmp::Ordering::Equal => {}
        core::cmp::Ordering::Greater => {
            let up = u8::try_from(req.scale_shift).unwrap_or(0);
            let f = emit_pow10_const(up, w, block, prog_ctx, state, loc);
            num_mag = append_val(block, arith::muli(num_mag, f, loc), prog_ctx.fallback_val);
        }
        core::cmp::Ordering::Less => {
            let down = u8::try_from(-req.scale_shift).unwrap_or(0);
            let f = emit_pow10_const(down, w, block, prog_ctx, state, loc);
            safe_den = append_val(block, arith::muli(safe_den, f, loc), prog_ctx.fallback_val);
        }
    }
    let true_neg = append_val(
        block,
        arith::xori(num_neg, den_neg, loc),
        prog_ctx.fallback_val,
    );
    (num_mag, safe_den, true_neg, div_zero)
}
