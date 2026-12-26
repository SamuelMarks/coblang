//! Cohesive `fast_edit_display` submodule for `lower_from_hir`.

use super::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_spec_slice, emit_storage_ptr, eval_expr_as_i64_ok, expr_span, finish_ok,
    keep_ok, keep_unit, lower_place_view, lower_place_view_allow_null_ok, lower_place_view_ok,
    lower_stmt_slice_ok, unimpl,
};
use crate::ops::{RtDispatchTarget, llvm_ptr_type};
use crate::storage_init::make_runtime_field_spec;
use coblang_common::{DigitCount, FeatureTag, Result, ScaleFactor, SourceSpan};
use coblang_diag::SymbolInterner;
use coblang_hir::{
    BinaryEndianness, HirBinOp, HirConstValue, HirExpr, HirPlace, HirProgram, HirRounding, HirStmt,
    HirType, Signedness, TruncationPolicy,
};
use coblang_rt_core::field_ops::{DecimalArithOp, NegZeroPolicy};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::{IntegerAttribute, TypeAttribute};
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

/// Emits an exact `i128` constant in `block` from two `i64` halves (`lo`, `hi`).
///
/// # Arguments
///
/// * `val` - Constant `i128` value.
/// * `i128_ty` - MLIR `i128` integer type.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_i128_const<'ctx, 'b, 'e: 'b>(
    val: i128,
    i128_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    if let Ok(fits_i64) = i64::try_from(val) {
        if fits_i64 >= 0 {
            let op = arith::constant(
                state.ctx.raw(),
                IntegerAttribute::new(i128_ty, fits_i64).into(),
                loc,
            );
            return append_val(block, op, prog_ctx.fallback_val);
        }
        let i64_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 64).into();
        let c64 = append_val(
            block,
            arith::constant(
                state.ctx.raw(),
                IntegerAttribute::new(i64_ty, fits_i64).into(),
                loc,
            ),
            prog_ctx.fallback_val,
        );
        return append_val(
            block,
            arith::extsi(c64, i128_ty, loc),
            prog_ctx.fallback_val,
        );
    }
    let raw_bytes = val.to_le_bytes();
    let low_bits = raw_bytes
        .get(..8)
        .and_then(|s| <[u8; 8]>::try_from(s).ok())
        .map_or(0, i64::from_le_bytes);
    let high_bits = raw_bytes
        .get(8..)
        .and_then(|s| <[u8; 8]>::try_from(s).ok())
        .map_or(0, i64::from_le_bytes);
    let i64_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 64).into();
    let low_v64 = append_val(
        block,
        arith::constant(
            state.ctx.raw(),
            IntegerAttribute::new(i64_ty, low_bits).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let high_v64 = append_val(
        block,
        arith::constant(
            state.ctx.raw(),
            IntegerAttribute::new(i64_ty, high_bits).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let low_ext = append_val(
        block,
        arith::extui(low_v64, i128_ty, loc),
        prog_ctx.fallback_val,
    );
    let high_ext = append_val(
        block,
        arith::extui(high_v64, i128_ty, loc),
        prog_ctx.fallback_val,
    );
    let c64 = append_val(
        block,
        arith::constant(
            state.ctx.raw(),
            IntegerAttribute::new(i128_ty, 64).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let high_shifted = append_val(
        block,
        arith::shli(high_ext, c64, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::ori(high_shifted, low_ext, loc),
        prog_ctx.fallback_val,
    )
}

/// Classifies the [`NegZeroPolicy`] for an unrounded in-place `ADD rhs TO dst` or `SUBTRACT rhs FROM dst`.
///
/// # Arguments
///
/// * `dst` - Target receiving place.
/// * `rnd` - Target rounding mode.
/// * `has_se` - Whether `ON SIZE ERROR` / `NOT ON SIZE ERROR` is attached.
/// * `expr` - Assigned binary expression.
pub(super) fn classify_inplace_add_sub_policy(
    dst: &HirPlace,
    rnd: HirRounding,
    has_se: bool,
    expr: &HirExpr,
) -> NegZeroPolicy {
    if rnd != HirRounding::Truncate {
        return NegZeroPolicy::NormalizePositiveZero;
    }
    let HirExpr::Binary { op, lhs, rhs, .. } = expr else {
        return NegZeroPolicy::NormalizePositiveZero;
    };
    if !matches!(op, HirBinOp::Add | HirBinOp::Sub) {
        return NegZeroPolicy::NormalizePositiveZero;
    }
    let same_place = |e: &HirExpr| {
        matches!(
            e,
            HirExpr::Place(p)
                if (p.item, &p.subscripts, &p.refmod) == (dst.item, &dst.subscripts, &dst.refmod)
        )
    };
    let other_op = if same_place(lhs) {
        rhs.as_ref()
    } else if *op == HirBinOp::Add && same_place(rhs) {
        lhs.as_ref()
    } else {
        return NegZeroPolicy::NormalizePositiveZero;
    };
    match &dst.effective_ty {
        HirType::ZonedDecimal { .. } => NegZeroPolicy::PreserveExistingNegZero,
        HirType::PackedDecimal {
            digits,
            scale,
            unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
            ..
        } if !has_se
            && scale.get() == 0
            && (digits.get() & 1) == 0
            && is_small_int_addend(other_op) =>
        {
            NegZeroPolicy::PackedIntByteCapacity
        }
        _ => NegZeroPolicy::NormalizePositiveZero,
    }
}

/// Returns `true` when `rhs` is an unscaled 32-bit integer operand (`scale == 0`, `digits <= 9`) eligible for `cob_add_packed_int`.
///
/// # Arguments
///
/// * `rhs` - Right-hand side [`HirExpr`].
pub(super) const fn is_small_int_addend(rhs: &HirExpr) -> bool {
    match rhs {
        HirExpr::Place(rp) => match &rp.effective_ty {
            HirType::ZonedDecimal { digits, scale, .. }
            | HirType::PackedDecimal { digits, scale, .. }
            | HirType::BinaryInt { digits, scale, .. } => scale.get() == 0 && digits.get() <= 9,
            _ => false,
        },
        HirExpr::Const {
            value: HirConstValue::Decimal { scale, .. },
            ..
        } => scale.get() == 0,
        _ => false,
    }
}

/// Maps [`HirRounding`] to `coblang_decimal::RoundingMode`.
///
/// # Arguments
///
/// * `r` - HIR rounding mode.
pub(super) const fn map_hir_rounding(r: HirRounding) -> coblang_decimal::RoundingMode {
    match r {
        HirRounding::Truncate => coblang_decimal::RoundingMode::Truncation,
        HirRounding::NearestAwayFromZero => coblang_decimal::RoundingMode::NearestAwayFromZero,
        HirRounding::NearestEven => coblang_decimal::RoundingMode::NearestEven,
        HirRounding::NearestTowardZero => coblang_decimal::RoundingMode::NearestTowardZero,
        HirRounding::Prohibited => coblang_decimal::RoundingMode::Prohibited,
        HirRounding::TowardGreater => coblang_decimal::RoundingMode::TowardGreater,
        HirRounding::TowardLesser => coblang_decimal::RoundingMode::TowardLesser,
        HirRounding::AwayFromZero => coblang_decimal::RoundingMode::AwayFromZero,
    }
}

/// Emits an `scf.if` branch for `ON SIZE ERROR` / `NOT ON SIZE ERROR` (or `OVERFLOW` / `EXCEPTION`).
///
/// # Arguments
///
/// * `cond_i1` - Boolean `i1` size-error condition.
/// * `on_se` - Statements executed when size error occurred.
/// * `not_se` - Statements executed when no size error occurred.
/// * `loc` - Source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if lowering any nested handler statement fails.
pub(crate) fn emit_size_error_branch<'ctx, 'b, 'e: 'b>(
    cond_i1: Value<'ctx, 'b>,
    on_se: &[HirStmt],
    not_se: &[HirStmt],
    loc: Location<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    lower_stmt_slice_ok(on_se, &then_blk, prog_ctx, state);
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    lower_stmt_slice_ok(not_se, &else_blk, prog_ctx, state);
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));

    let _ignored = block.append_operation(scf::r#if(cond_i1, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}

/// Pushes `LENGTH OF place` onto the runtime `DecimalEvalStack`.
///
/// # Arguments
///
/// * `pl` - Target place whose byte length is queried.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if place view lowering or decimal push dispatch fails.
pub(super) fn emit_length_of_decimal<'ctx, 'b, 'e: 'b>(
    pl: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let pv = lower_place_view_allow_null_ok(pl, block, prog_ctx, state);
    let eff_len = keep_ok(
        crate::lower_m11::effective_place_call_len(pl, pv.len_i64, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let scratch_ptr =
        emit_storage_ptr(&prog_ctx.idx_scratch_sym, 0, 8, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        eff_len,
        scratch_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let spec = make_runtime_field_spec(
        HirType::BinaryInt {
            byte_width: 8,
            digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        prog_ctx.prog.formatting,
    );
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

/// Evaluates an unsigned bitwise or shift/rotate operator (`B-AND`, `B-OR`, `B-XOR`, `B-LEFT`, `B-RIGHT`, `B-SHIFT-*`) onto the decimal stack.
///
/// # Arguments
///
/// * `op` - Bitwise or shift/rotate [`HirBinOp`].
/// * `lhs` - Left-hand operand expression.
/// * `rhs` - Right-hand operand expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if operand `i64` evaluation or decimal push dispatch fails.
pub(super) fn emit_bitwise_decimal<'ctx, 'b, 'e: 'b>(
    op: HirBinOp,
    lhs: &HirExpr,
    rhs: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let raw_l = eval_expr_as_i64_ok(lhs, block, prog_ctx, state);
    let raw_r = eval_expr_as_i64_ok(rhs, block, prog_ctx, state);
    let res_i64 = match op {
        HirBinOp::BitAnd | HirBinOp::BitOr | HirBinOp::BitXor => {
            let mask32 = emit_i64(0xFFFF_FFFF, block, prog_ctx, state, loc);
            let lv = append_val(block, arith::andi(raw_l, mask32, loc), raw_l);
            let rv = append_val(block, arith::andi(raw_r, mask32, loc), raw_r);
            let bit_op = if op == HirBinOp::BitAnd {
                arith::andi(lv, rv, loc)
            } else if op == HirBinOp::BitOr {
                arith::ori(lv, rv, loc)
            } else {
                arith::xori(lv, rv, loc)
            };
            append_val(block, bit_op, lv)
        }
        HirBinOp::BitShiftLeft | HirBinOp::BitShiftRight => {
            let c63 = emit_i64(63, block, prog_ctx, state, loc);
            let sh = append_val(block, arith::andi(raw_r, c63, loc), raw_r);
            let sh_op = if op == HirBinOp::BitShiftLeft {
                arith::shli(raw_l, sh, loc)
            } else {
                arith::shrui(raw_l, sh, loc)
            };
            append_val(block, sh_op, raw_l)
        }
        _ => {
            let byte_w = match lhs {
                HirExpr::Place(pl) => pl
                    .effective_ty
                    .static_byte_size_for_target(state.pointer_width)
                    .clamp(1, 8),
                _ => 8,
            };
            let w_bits = i64::from(byte_w) * 8;
            let w_mask_i64 = if w_bits >= 64 {
                -1_i64
            } else {
                (1_i64 << w_bits) - 1
            };
            let w_mask = emit_i64(w_mask_i64, block, prog_ctx, state, loc);
            let w_val = emit_i64(w_bits, block, prog_ctx, state, loc);
            let w_minus_1 = emit_i64(w_bits - 1, block, prog_ctx, state, loc);
            let lv = append_val(block, arith::andi(raw_l, w_mask, loc), raw_l);
            let r_mod = append_val(block, arith::remui(raw_r, w_val, loc), raw_r);
            let comp_raw = append_val(block, arith::subi(w_val, r_mod, loc), w_val);
            let comp = append_val(block, arith::andi(comp_raw, w_minus_1, loc), comp_raw);
            let (hi, lo) = if op == HirBinOp::BitRotateLeft {
                (
                    append_val(block, arith::shli(lv, r_mod, loc), lv),
                    append_val(block, arith::shrui(lv, comp, loc), lv),
                )
            } else {
                (
                    append_val(block, arith::shrui(lv, r_mod, loc), lv),
                    append_val(block, arith::shli(lv, comp, loc), lv),
                )
            };
            let combined = append_val(block, arith::ori(hi, lo, loc), hi);
            let masked = append_val(block, arith::andi(combined, w_mask, loc), combined);
            let z0 = emit_i64(0, block, prog_ctx, state, loc);
            let is_z = append_val(
                block,
                arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, r_mod, z0, loc),
                prog_ctx.fallback_val,
            );
            append_val(block, arith::select(is_z, lv, masked, loc), lv)
        }
    };
    let scratch_ptr =
        emit_storage_ptr(&prog_ctx.idx_scratch_sym, 0, 8, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        res_i64,
        scratch_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let spec = make_runtime_field_spec(
        HirType::BinaryInt {
            byte_width: 8,
            digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        prog_ctx.prog.formatting,
    );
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

/// Pushes a compile-time [`HirConstValue`] onto the runtime `DecimalEvalStack`.
///
/// # Arguments
///
/// * `value` - Constant literal value.
/// * `span` - Literal source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if literal conversion or `DecPushAscii` dispatch fails.
pub(super) fn emit_decimal_const<'ctx, 'b, 'e: 'b>(
    value: &HirConstValue,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let ascii = crate::lower_m17::const_to_decimal_ascii_m17(
        value,
        prog_ctx.prog.formatting,
        span,
        state.source_map,
        state.interner,
    )?;
    let (p, l) = emit_const_slice(ascii.as_bytes(), block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecPushAscii,
        &<[_; 2]>::from((p, l)),
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Returns `true` when `prog` carries the synthetic `marker_name` item emitted by `coblang-sema`.
///
/// # Arguments
///
/// * `prog` - Active [`HirProgram`].
/// * `interner` - Symbol interner.
/// * `marker_name` - Canonical `__COBLANG_*` marker identifier.
pub(super) fn prog_has_marker_item(
    prog: &HirProgram,
    interner: &SymbolInterner,
    marker_name: &str,
) -> bool {
    prog.data_items.iter().any(|it| {
        it.name
            .and_then(|s| interner.resolve_canonical(s).ok())
            .is_some_and(|c| c == marker_name)
    })
}

/// Returns `true` when `prog` carries the `-farithmetic-osvs` marker synthesized by `coblang-sema`.
///
/// # Arguments
///
/// * `prog` - Active [`HirProgram`].
/// * `interner` - Symbol interner.
pub(super) fn prog_has_arith_osvs(prog: &HirProgram, interner: &SymbolInterner) -> bool {
    prog_has_marker_item(prog, interner, "__COBLANG_ARITH_OSVS")
}

/// Returns `true` when `expr` contains at least one [`HirBinOp::Div`] subexpression.
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
pub(super) fn expr_contains_div(expr: &HirExpr) -> bool {
    match expr {
        HirExpr::Neg(inner) => expr_contains_div(inner),
        HirExpr::Binary { op, lhs, rhs, .. } => {
            *op == HirBinOp::Div || expr_contains_div(lhs) || expr_contains_div(rhs)
        }
        _ => false,
    }
}

/// Returns the non-negative decimal scale (`0..=38`) of `ty` for OSVS `dmax` computation.
///
/// # Arguments
///
/// * `ty` - Numeric or edited [`HirType`].
pub(super) const fn osvs_ty_scale(ty: &HirType) -> i16 {
    let raw = match ty {
        HirType::ZonedDecimal { scale, .. }
        | HirType::PackedDecimal { scale, .. }
        | HirType::BinaryInt { scale, .. }
        | HirType::NumericEdited { scale, .. } => scale.get(),
        _ => 0,
    };
    if raw < 0 { 0 } else { raw }
}

/// Computes `max(target_scale + is_rounded)` across all receiving `AssignArith` targets.
///
/// # Arguments
///
/// * `targets` - `(HirPlace, HirRounding)` slice.
pub(super) fn osvs_targets_hint(targets: &[(HirPlace, HirRounding)]) -> i16 {
    targets
        .iter()
        .map(|(pl, rnd)| {
            osvs_ty_scale(&pl.effective_ty).saturating_add(i16::from(*rnd != HirRounding::Truncate))
        })
        .max()
        .unwrap_or(0)
}

/// Truncates the top operand on `DecimalEvalStack` in-place to `dmax` fractional digits (`0..=20`)
/// while preserving any sticky `SIZE ERROR` / `DIVIDE BY ZERO` status.
///
/// # Arguments
///
/// * `dmax` - Target fractional digit precision (`0..=20`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if constant interning or decimal stack runtime calls fail.
pub(super) fn emit_osvs_truncate_top_to_scale<'ctx, 'b, 'e: 'b>(
    dmax: i16,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    /// Pre-initialized 20-byte positive packed-decimal zero buffer (`0x0C` sign nibble).
    const ZERO_PACKED: [u8; 20] = [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x0C,
    ];
    let clamped = dmax.clamp(0, 20);
    let i8_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let twenty = emit_i64(20, block, prog_ctx, state, loc);
    let tmp_ptr = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            state.ctx.raw(),
            twenty,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let (zp_ptr, _) = emit_const_slice(&ZERO_PACKED, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::RawCopy,
        &[tmp_ptr, zp_ptr, twenty],
        block,
        prog_ctx,
        state,
        loc,
    );
    let tmp_spec = make_runtime_field_spec(
        HirType::PackedDecimal {
            digits: DigitCount::try_new(38).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::try_new(clamped).unwrap_or(ScaleFactor::ZERO),
            sign: Signedness::Signed,
            unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
        },
        prog_ctx.prog.formatting,
    );
    let (sp_ptr, sp_len) = emit_spec_slice(&tmp_spec, block, prog_ctx, state, loc);
    let z0 = emit_i32(0, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecStore,
        &[tmp_ptr, twenty, sp_ptr, sp_len, z0, z0, z0],
        block,
        prog_ctx,
        state,
        loc,
    );
    let (zero_asc_p, zero_asc_l) = emit_const_slice(b"0", block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecPushAscii,
        &<[_; 2]>::from((zero_asc_p, zero_asc_l)),
        block,
        prog_ctx,
        state,
        loc,
    );
    let mul_op = emit_i32(
        DecimalArithOp::Mul.to_abi_code(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecBinop,
        &[mul_op],
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecPushField,
        &[tmp_ptr, twenty, sp_ptr, sp_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    let add_op = emit_i32(
        DecimalArithOp::Add.to_abi_code(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecBinop,
        &[add_op],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Computes the maximum decimal scale across all leaf operands (`Place` and `Const`) of `expr`.
///
/// # Arguments
///
/// * `expr` - Root numeric [`HirExpr`].
#[must_use]
pub(super) fn osvs_max_leaf_scale(expr: &HirExpr) -> i16 {
    match expr {
        HirExpr::Place(pl) => osvs_ty_scale(&pl.effective_ty),
        HirExpr::Const {
            value: HirConstValue::Decimal { scale, .. },
            ..
        } => scale.get().max(0),
        HirExpr::Neg(inner) => osvs_max_leaf_scale(inner),
        HirExpr::Binary { lhs, rhs, .. } => osvs_max_leaf_scale(lhs).max(osvs_max_leaf_scale(rhs)),
        _ => 0,
    }
}

/// Evaluates an arithmetic expression under IBM/OSVS intermediate decimal truncation rules (`max(ls - rs, dmax)`).
///
/// # Arguments
///
/// * `expr` - Numeric expression node.
/// * `dmax` - Precomputed `max(target_hint, osvs_max_leaf_scale(expr))` floor (`0..=20`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if operand evaluation or OSVS truncation lowering fails.
pub(super) fn emit_decimal_expr_osvs<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    dmax: i16,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<i16> {
    let loc = state.loc_or_unknown(expr_span(expr));
    match expr {
        HirExpr::Place(pl) => {
            keep_unit(emit_decimal_expr(expr, block, prog_ctx, state), state);
            Ok(osvs_ty_scale(&pl.effective_ty))
        }
        HirExpr::Const { value, .. } => {
            keep_unit(emit_decimal_expr(expr, block, prog_ctx, state), state);
            let sc = match value {
                HirConstValue::Decimal { scale, .. } => scale.get().max(0),
                _ => 0,
            };
            Ok(sc)
        }
        HirExpr::Neg(inner) => {
            let sc = keep_ok(
                emit_decimal_expr_osvs(inner, dmax, block, prog_ctx, state),
                0,
                state,
            );
            let _ignored = emit_rt_call(RtDispatchTarget::DecNeg, &[], block, prog_ctx, state, loc);
            Ok(sc)
        }
        HirExpr::Binary {
            op: op @ (HirBinOp::Add | HirBinOp::Sub | HirBinOp::Mul | HirBinOp::Div),
            lhs,
            rhs,
            ..
        } => {
            let ls = keep_ok(
                emit_decimal_expr_osvs(lhs, dmax, block, prog_ctx, state),
                0,
                state,
            );
            let rs = keep_ok(
                emit_decimal_expr_osvs(rhs, dmax, block, prog_ctx, state),
                0,
                state,
            );
            let dop = match op {
                HirBinOp::Add => DecimalArithOp::Add,
                HirBinOp::Sub => DecimalArithOp::Sub,
                HirBinOp::Mul => DecimalArithOp::Mul,
                _ => DecimalArithOp::Div,
            };
            let op_v = emit_i32(dop.to_abi_code(), block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::DecBinop,
                &[op_v],
                block,
                prog_ctx,
                state,
                loc,
            );
            let res_sc = match op {
                HirBinOp::Add | HirBinOp::Sub => ls.max(rs),
                HirBinOp::Mul => ls.saturating_add(rs).min(38),
                _ => {
                    let div_sc = ls.saturating_sub(rs).max(dmax).clamp(0, 20);
                    keep_unit(
                        emit_osvs_truncate_top_to_scale(div_sc, block, prog_ctx, state, loc),
                        state,
                    );
                    div_sc
                }
            };
            Ok(res_sc)
        }
        _ => {
            keep_unit(emit_decimal_expr(expr, block, prog_ctx, state), state);
            finish_ok(0, state)
        }
    }
}

/// Pushes an arbitrary numeric [`HirExpr`] onto the runtime `DecimalEvalStack`.
///
/// # Arguments
///
/// * `expr` - Numeric expression node.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if lowering `expr` onto the decimal evaluator stack fails.
pub(crate) fn emit_decimal_expr<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(expr_span(expr));
    match expr {
        HirExpr::Place(pl) => {
            let pv = lower_place_view(pl, block, prog_ctx, state)?;
            let (sp_ptr, sp_len) = emit_spec_slice(&pv.spec, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::DecPushField,
                &[pv.ptr, pv.len_i64, sp_ptr, sp_len],
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok(())
        }
        HirExpr::Const { value, span } => {
            emit_decimal_const(value, *span, block, prog_ctx, state, loc)
        }
        HirExpr::Neg(operand) => {
            emit_decimal_expr(operand, block, prog_ctx, state)?;
            let _ignored = emit_rt_call(RtDispatchTarget::DecNeg, &[], block, prog_ctx, state, loc);
            Ok(())
        }
        HirExpr::Binary { op, lhs, rhs, span } => {
            let dop = match op {
                HirBinOp::Add => DecimalArithOp::Add,
                HirBinOp::Sub => DecimalArithOp::Sub,
                HirBinOp::Mul => DecimalArithOp::Mul,
                HirBinOp::Div => DecimalArithOp::Div,
                HirBinOp::Pow => DecimalArithOp::Pow,
                HirBinOp::BitAnd
                | HirBinOp::BitOr
                | HirBinOp::BitXor
                | HirBinOp::BitShiftLeft
                | HirBinOp::BitShiftRight
                | HirBinOp::BitRotateLeft
                | HirBinOp::BitRotateRight => {
                    return emit_bitwise_decimal(*op, lhs, rhs, block, prog_ctx, state, loc);
                }
                HirBinOp::Concat => {
                    return Err(unimpl(
                        FeatureTag::FeatureStringInspect,
                        "string concatenation `&`",
                        state.source_map,
                        *span,
                    ));
                }
            };
            keep_unit(emit_decimal_expr(lhs, block, prog_ctx, state), state);
            keep_unit(emit_decimal_expr(rhs, block, prog_ctx, state), state);
            let op_v = emit_i32(
                encode_dec_binop_abi_code(prog_ctx.prog.arithmetic_mode, dop),
                block,
                prog_ctx,
                state,
                loc,
            );
            let _ignored = emit_rt_call(
                RtDispatchTarget::DecBinop,
                &[op_v],
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok(())
        }
        HirExpr::CallFunction { name, args, span } => {
            emit_call_function_decimal(*name, args, *span, block, prog_ctx, state, loc)
        }
        HirExpr::M12Call(c) => {
            if keep_ok(
                crate::lower_m20::try_emit_m12_call_decimal(c, block, prog_ctx, state, loc),
                false,
                state,
            ) {
                return finish_ok((), state);
            }
            crate::lower_m12::emit_m12_call_decimal(c, block, prog_ctx, state, loc)
        }
        HirExpr::M20(m) => crate::lower_m20::emit_m20_decimal_expr(m, block, prog_ctx, state, loc),
        HirExpr::LengthOf(pl) => emit_length_of_decimal(pl, block, prog_ctx, state, loc),
        HirExpr::AddressOf(pl) => emit_address_of_decimal(pl, block, prog_ctx, state, loc),
    }
}

/// Lowers `HirExpr::CallFunction` onto the runtime decimal stack or reports an unimplemented intrinsic.
///
/// # Arguments
///
/// * `name` - Interned intrinsic function name.
/// * `args` - Argument expression slice.
/// * `span` - Call [`SourceSpan`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if the intrinsic is unsupported or argument lowering fails.
pub(super) fn emit_call_function_decimal<'ctx, 'b, 'e: 'b>(
    name: coblang_common::SymbolId,
    args: &[HirExpr],
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let fname = state
        .interner
        .resolve_canonical(name)
        .unwrap_or("INTRINSIC");
    if keep_ok(
        crate::lower_m20::try_emit_m20_intrinsic_decimal(fname, args, block, prog_ctx, state, loc),
        false,
        state,
    ) {
        return finish_ok((), state);
    }
    Err(unimpl(
        FeatureTag::FeatureIntrinsics,
        format!("FUNCTION {fname}"),
        state.source_map,
        span,
    ))
}

/// Packs `(iso_arithmetic_mode << 8) | dop.to_abi_code()` for [`RtDispatchTarget::DecBinop`].
///
/// # Arguments
///
/// * `mode` - Program [`coblang_hir::HirArithmeticMode`].
/// * `dop` - [`DecimalArithOp`] operator code.
#[must_use]
pub(super) const fn encode_dec_binop_abi_code(
    mode: coblang_hir::HirArithmeticMode,
    dop: DecimalArithOp,
) -> i32 {
    let iso_mode_code = match mode {
        coblang_hir::HirArithmeticMode::Native => 0,
        coblang_hir::HirArithmeticMode::Standard => 1,
        coblang_hir::HirArithmeticMode::StandardBinary => 2,
        coblang_hir::HirArithmeticMode::StandardDecimal => 3,
    };
    (iso_mode_code << 8) | dop.to_abi_code()
}

/// Pushes `ADDRESS OF place` as an unsigned 64-bit integer onto the decimal evaluator stack.
///
/// # Arguments
///
/// * `pl` - Target [`HirPlace`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if address resolution or decimal push dispatch fails.
pub(super) fn emit_address_of_decimal<'ctx, 'b, 'e: 'b>(
    pl: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let addr_ptr = crate::lower_m11::eval_address_of_place(pl, block, prog_ctx, state)?;
    let addr_i64 = crate::lower_m11::emit_ptr_to_i64(addr_ptr, block, prog_ctx, state, loc);
    let scratch_ptr =
        emit_storage_ptr(&prog_ctx.idx_scratch_sym, 0, 8, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        addr_i64,
        scratch_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let spec = make_runtime_field_spec(
        HirType::BinaryInt {
            byte_width: 8,
            digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        prog_ctx.prog.formatting,
    );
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

/// Loads an unscaled `HirType::Index` or native `HirType::BinaryInt` place directly as an `i64` SSA value when eligible.
///
/// # Arguments
///
/// * `pl` - Candidate [`HirPlace`].
/// * `i64_ty` - 64-bit integer MLIR type.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if place view lowering fails.
pub(super) fn try_eval_unscaled_place_as_i64<'ctx, 'b, 'e: 'b>(
    pl: &HirPlace,
    i64_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Option<Value<'ctx, 'b>>> {
    if pl.refmod.is_some() {
        return Ok(None);
    }
    if pl.effective_ty == HirType::Index {
        let pv = lower_place_view_ok(pl, block, prog_ctx, state);
        let elem_bytes = prog_ctx
            .storage
            .items
            .get(pl.item.as_u32() as usize)
            .and_then(Option::as_ref)
            .map_or(state.pointer_width.as_u32(), |it| it.elem_byte_len);
        if elem_bytes == 4 {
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
            return Ok(Some(append_val(
                block,
                arith::extsi(loaded32, i64_ty, loc),
                prog_ctx.fallback_val,
            )));
        }
        return Ok(Some(append_val(
            block,
            llvm::load(
                state.ctx.raw(),
                pv.ptr,
                i64_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        )));
    }
    if let HirType::BinaryInt {
        byte_width: bw @ (1 | 2 | 4 | 8),
        scale,
        sign,
        endian: BinaryEndianness::Native,
        ..
    } = &pl.effective_ty
        && scale.get() == 0
    {
        let pv = lower_place_view_ok(pl, block, prog_ctx, state);
        let mem_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), u32::from(*bw) * 8).into();
        let loaded = append_val(
            block,
            llvm::load(
                state.ctx.raw(),
                pv.ptr,
                mem_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        );
        if *bw == 8 {
            return Ok(Some(loaded));
        }
        let ext = match sign {
            Signedness::Signed => arith::extsi(loaded, i64_ty, loc),
            Signedness::Unsigned => arith::extui(loaded, i64_ty, loc),
        };
        return Ok(Some(append_val(block, ext, prog_ctx.fallback_val)));
    }
    finish_ok(None, state)
}
