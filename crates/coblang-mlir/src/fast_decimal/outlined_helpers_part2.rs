//! Cohesive `outlined_helpers_part2` submodule for `fast_decimal`.

use super::bcd_comp3::{emit_extract_decimal_digits_i8, emit_store_bytes_simd};
use super::{FastNumericEditedMoveReq, FastNumericWidth, NumericEditScanState, NumericEditSsaEnv};
use crate::lower_from_hir::{ModuleLowerState, ProgramLowerCtx, append_val, emit_i64};
use coblang_hir::Signedness;
use coblang_pic::{FastEditSlotOp, FastFloatSymbol, SuppressFillKind};
use melior::dialect::arith;
use melior::dialect::arith::CmpiPredicate;
use melior::ir::attribute::IntegerAttribute;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Type, Value};

/// Rescales `mag64` (`|src_val|`) by `scale_diff` (`dst_scale - src_scale`) and wraps modulo `10^digits` in `i64`.
///
/// # Arguments
///
/// * `mag64` - Unsigned `i64` source magnitude (`0 <= mag64 < 10^18`).
/// * `scale_diff` - `i32::from(dst_scale) - i32::from(src_scale)`.
/// * `digits` - Destination `PICTURE` digit count (`1..=18`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_rescale_and_fit_i64<'ctx, 'b, 'e: 'b>(
    mag64: Value<'ctx, 'b>,
    scale_diff: i32,
    digits: u8,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let pow10_i64 = |exp: u8| -> Value<'ctx, 'b> {
        let p = 10_u64.checked_pow(u32::from(exp)).unwrap_or(1);
        emit_i64(i64::try_from(p).unwrap_or(1), block, prog_ctx, state, loc)
    };
    let cap64 = pow10_i64(digits);
    match scale_diff.cmp(&0) {
        core::cmp::Ordering::Equal => append_val(
            block,
            arith::remui(mag64, cap64, loc),
            prog_ctx.fallback_val,
        ),
        core::cmp::Ordering::Greater => {
            let up = u32::try_from(scale_diff).unwrap_or(0);
            if up >= u32::from(digits) {
                emit_i64(0, block, prog_ctx, state, loc)
            } else {
                let up_u8 = u8::try_from(up).unwrap_or(0);
                let rem_cap = pow10_i64(digits - up_u8);
                let mul = pow10_i64(up_u8);
                let rem = append_val(
                    block,
                    arith::remui(mag64, rem_cap, loc),
                    prog_ctx.fallback_val,
                );
                append_val(block, arith::muli(rem, mul, loc), prog_ctx.fallback_val)
            }
        }
        core::cmp::Ordering::Less => {
            let drop = u32::try_from(-scale_diff).unwrap_or(20);
            if drop > 18 {
                emit_i64(0, block, prog_ctx, state, loc)
            } else {
                let div64 = pow10_i64(u8::try_from(drop).unwrap_or(0));
                let q = append_val(
                    block,
                    arith::divui(mag64, div64, loc),
                    prog_ctx.fallback_val,
                );
                append_val(block, arith::remui(q, cap64, loc), prog_ctx.fallback_val)
            }
        }
    }
}

/// Emits an `i8` `arith.constant` SSA value for `byte_val`.
///
/// # Arguments
///
/// * `byte_val` - Unsigned byte literal.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_edit_i8_const<'ctx, 'b, 'e: 'b>(
    byte_val: u8,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    append_val(
        block,
        arith::constant(
            raw,
            IntegerAttribute::new(i8_ty, i64::from(byte_val)).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    )
}

/// Rescales `req.src_val`, extracts decimal `i8` nibbles, and pre-builds shared `i1`/`i8` constants.
///
/// # Arguments
///
/// * `req` - Unpacked `i64` source, scale delta, template, and destination pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn prepare_numeric_edit_ssa_env<'a, 'ctx, 'b, 'e: 'b>(
    req: &FastNumericEditedMoveReq<'a, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> NumericEditSsaEnv<'a, 'ctx, 'b> {
    let raw = state.ctx.raw();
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
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let raw_neg = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, req.src_val, z64, loc),
        prog_ctx.fallback_val,
    );
    let neg_src = append_val(
        block,
        arith::subi(z64, req.src_val, loc),
        prog_ctx.fallback_val,
    );
    let mag64 = append_val(
        block,
        arith::select(raw_neg, neg_src, req.src_val, loc),
        prog_ctx.fallback_val,
    );
    let fitted_mag = emit_rescale_and_fit_i64(
        mag64,
        req.scale_diff,
        req.tpl.digits.get(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let is_neg = if req.tpl.sign_capability == Signedness::Signed {
        let nz = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Ne, fitted_mag, z64, loc),
            prog_ctx.fallback_val,
        );
        append_val(block, arith::andi(raw_neg, nz, loc), prog_ctx.fallback_val)
    } else {
        false_i1
    };
    let nibs = emit_extract_decimal_digits_i8(
        fitted_mag,
        FastNumericWidth::Bits64,
        req.tpl.digits.get(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let space_c = emit_edit_i8_const(b' ', block, prog_ctx, state, loc);
    let fill_c = match req.tpl.suppress_fill {
        SuppressFillKind::Space => space_c,
        SuppressFillKind::Asterisk => emit_edit_i8_const(b'*', block, prog_ctx, state, loc),
    };
    NumericEditSsaEnv {
        tpl: req.tpl,
        nibs,
        is_neg,
        false_i1,
        true_i1,
        z8: emit_edit_i8_const(0, block, prog_ctx, state, loc),
        asc0: emit_edit_i8_const(b'0', block, prog_ctx, state, loc),
        space_c,
        plus_c: emit_edit_i8_const(b'+', block, prog_ctx, state, loc),
        minus_c: emit_edit_i8_const(b'-', block, prog_ctx, state, loc),
        fill_c,
    }
}

/// Emits one `FastEditSlotOp::ZeroSuppress` slot (`Z` or `*`) into `scan`.
///
/// # Arguments
///
/// * `env` - Pre-computed edit SSA environment.
/// * `scan` - Mutable output byte and significance accumulator.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_edit_zero_suppress_slot<'ctx, 'b, 'e: 'b>(
    env: &NumericEditSsaEnv<'_, 'ctx, 'b>,
    scan: &mut NumericEditScanState<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    scan.seen_sup_or_float = true;
    let nib = env.nibs.get(scan.dig_idx).copied().unwrap_or(env.z8);
    scan.dig_idx += 1;
    let d_nz = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, nib, env.z8, loc),
        prog_ctx.fallback_val,
    );
    scan.started = append_val(
        block,
        arith::ori(scan.started, d_nz, loc),
        prog_ctx.fallback_val,
    );
    let d_asc = append_val(
        block,
        arith::addi(nib, env.asc0, loc),
        prog_ctx.fallback_val,
    );
    scan.out_bytes.push(append_val(
        block,
        arith::select(scan.started, d_asc, env.fill_c, loc),
        prog_ctx.fallback_val,
    ));
}

/// Emits one `FastEditSlotOp::FloatDigit` slot (`+`, `-`, or currency floating position) into `scan`.
///
/// # Arguments
///
/// * `env` - Pre-computed edit SSA environment.
/// * `scan` - Mutable output byte and significance accumulator.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_edit_float_digit_slot<'ctx, 'b, 'e: 'b>(
    env: &NumericEditSsaEnv<'_, 'ctx, 'b>,
    scan: &mut NumericEditScanState<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    scan.seen_sup_or_float = true;
    let nib = env.nibs.get(scan.dig_idx).copied().unwrap_or(env.z8);
    scan.dig_idx += 1;
    let d_nz = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, nib, env.z8, loc),
        prog_ctx.fallback_val,
    );
    scan.started = append_val(
        block,
        arith::ori(scan.started, d_nz, loc),
        prog_ctx.fallback_val,
    );
    let d_asc = append_val(
        block,
        arith::addi(nib, env.asc0, loc),
        prog_ctx.fallback_val,
    );
    scan.float_positions
        .push((scan.out_bytes.len(), scan.started));
    scan.out_bytes.push(append_val(
        block,
        arith::select(scan.started, d_asc, env.space_c, loc),
        prog_ctx.fallback_val,
    ));
}

/// Emits one simple insertion character (`GroupSep`, `B`, `0`, or `/`) into `scan`.
///
/// # Arguments
///
/// * `lit_b` - ASCII insertion character byte.
/// * `env` - Pre-computed edit SSA environment.
/// * `scan` - Mutable output byte and significance accumulator.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_edit_insertion_slot<'ctx, 'b, 'e: 'b>(
    lit_b: u8,
    env: &NumericEditSsaEnv<'_, 'ctx, 'b>,
    scan: &mut NumericEditScanState<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let lit_c = emit_edit_i8_const(lit_b, block, prog_ctx, state, loc);
    if scan.seen_sup_or_float {
        if scan.in_float_prefix {
            scan.float_positions
                .push((scan.out_bytes.len(), scan.started));
        }
        scan.out_bytes.push(append_val(
            block,
            arith::select(scan.started, lit_c, env.fill_c, loc),
            prog_ctx.fallback_val,
        ));
    } else {
        scan.out_bytes.push(lit_c);
    }
}

/// Emits a 2-byte trailing `CR` or `DB` sign indicator into `scan`.
///
/// # Arguments
///
/// * `pair` - `(first_byte, second_byte)` (`(b'C', b'R')` or `(b'D', b'B')`).
/// * `env` - Pre-computed edit SSA environment.
/// * `scan` - Mutable output byte and significance accumulator.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_edit_cr_db_slot<'ctx, 'b, 'e: 'b>(
    pair: (u8, u8),
    env: &NumericEditSsaEnv<'_, 'ctx, 'b>,
    scan: &mut NumericEditScanState<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let c0 = emit_edit_i8_const(pair.0, block, prog_ctx, state, loc);
    let c1 = emit_edit_i8_const(pair.1, block, prog_ctx, state, loc);
    scan.out_bytes.push(append_val(
        block,
        arith::select(env.is_neg, c0, env.space_c, loc),
        prog_ctx.fallback_val,
    ));
    scan.out_bytes.push(append_val(
        block,
        arith::select(env.is_neg, c1, env.space_c, loc),
        prog_ctx.fallback_val,
    ));
}

/// Emits one `FastEditSlotOp::DigitSlot` (`9`) into `scan`.
///
/// # Arguments
///
/// * `env` - Pre-computed edit SSA environment.
/// * `scan` - Mutable output byte and significance accumulator.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `loc` - Source location.
pub(super) fn emit_edit_hard_digit_slot<'ctx, 'b, 'e: 'b>(
    env: &NumericEditSsaEnv<'_, 'ctx, 'b>,
    scan: &mut NumericEditScanState<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    loc: Location<'ctx>,
) {
    scan.in_float_prefix = false;
    let nib = env.nibs.get(scan.dig_idx).copied().unwrap_or(env.z8);
    scan.dig_idx += 1;
    scan.started = env.true_i1;
    scan.out_bytes.push(append_val(
        block,
        arith::addi(nib, env.asc0, loc),
        prog_ctx.fallback_val,
    ));
}

/// Appends the output byte(s) and significance transitions for one `FastEditSlotOp` into `scan`.
///
/// # Arguments
///
/// * `slot` - Current `FastEditSlotOp` instruction.
/// * `env` - Pre-computed edit SSA environment.
/// * `scan` - Mutable output byte and significance accumulator.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_edit_single_slot<'ctx, 'b, 'e: 'b>(
    slot: FastEditSlotOp,
    env: &NumericEditSsaEnv<'_, 'ctx, 'b>,
    scan: &mut NumericEditScanState<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    match slot {
        FastEditSlotOp::ImpliedDecimal => {
            scan.in_float_prefix = false;
            scan.started = env.true_i1;
        }
        FastEditSlotOp::DigitSlot => {
            emit_edit_hard_digit_slot(env, scan, block, prog_ctx, loc);
        }
        FastEditSlotOp::ZeroSuppress => {
            emit_edit_zero_suppress_slot(env, scan, block, prog_ctx, state, loc);
        }
        FastEditSlotOp::FloatAnchor => {
            scan.seen_sup_or_float = true;
            scan.in_float_prefix = true;
            scan.float_positions
                .push((scan.out_bytes.len(), env.false_i1));
            scan.out_bytes.push(env.space_c);
        }
        FastEditSlotOp::FloatDigit => {
            emit_edit_float_digit_slot(env, scan, block, prog_ctx, state, loc);
        }
        FastEditSlotOp::DecimalPoint => {
            scan.in_float_prefix = false;
            scan.started = env.true_i1;
            let dec_c = emit_edit_i8_const(env.tpl.decimal_char, block, prog_ctx, state, loc);
            scan.out_bytes.push(dec_c);
        }
        FastEditSlotOp::GroupSep
        | FastEditSlotOp::InsertBlank
        | FastEditSlotOp::InsertZero
        | FastEditSlotOp::InsertSlash => {
            let lit_b = match slot {
                FastEditSlotOp::GroupSep => env.tpl.group_sep_char,
                FastEditSlotOp::InsertBlank => b' ',
                FastEditSlotOp::InsertZero => b'0',
                _ => b'/',
            };
            emit_edit_insertion_slot(lit_b, env, scan, block, prog_ctx, state, loc);
        }
        FastEditSlotOp::FixedSignPlus => {
            scan.out_bytes.push(append_val(
                block,
                arith::select(env.is_neg, env.minus_c, env.plus_c, loc),
                prog_ctx.fallback_val,
            ));
        }
        FastEditSlotOp::FixedSignMinus => {
            scan.out_bytes.push(append_val(
                block,
                arith::select(env.is_neg, env.minus_c, env.space_c, loc),
                prog_ctx.fallback_val,
            ));
        }
        FastEditSlotOp::FixedCreditCr | FastEditSlotOp::FixedDebitDb => {
            let pair = if slot == FastEditSlotOp::FixedCreditCr {
                (b'C', b'R')
            } else {
                (b'D', b'B')
            };
            emit_edit_cr_db_slot(pair, env, scan, block, prog_ctx, state, loc);
        }
        FastEditSlotOp::FixedCurrencyByte(b) => {
            scan.out_bytes
                .push(emit_edit_i8_const(b, block, prog_ctx, state, loc));
        }
    }
}

/// Evaluates all `FastEditSlotOp` instructions in `env.tpl.slots` into a `NumericEditScanState`.
///
/// # Arguments
///
/// * `env` - Pre-computed edit SSA environment.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_edit_template_slots<'ctx, 'b, 'e: 'b>(
    env: &NumericEditSsaEnv<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> NumericEditScanState<'ctx, 'b> {
    let mut scan = NumericEditScanState {
        out_bytes: Vec::with_capacity(usize::from(env.tpl.expected_byte_len)),
        float_positions: Vec::new(),
        started: env.false_i1,
        seen_sup_or_float: false,
        in_float_prefix: false,
        dig_idx: 0,
    };
    for &slot in &env.tpl.slots {
        emit_edit_single_slot(slot, env, &mut scan, block, prog_ctx, state, loc);
    }
    scan
}

/// Overlays any active floating sign or currency symbol at the rightmost suppressed `scan.float_positions` slot.
///
/// # Arguments
///
/// * `env` - Pre-computed edit SSA environment.
/// * `scan` - Mutable output byte and floating-position accumulator.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn apply_floating_edit_symbol<'ctx, 'b, 'e: 'b>(
    env: &NumericEditSsaEnv<'_, 'ctx, 'b>,
    scan: &mut NumericEditScanState<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let float_byte_opt = match env.tpl.float_sym {
        FastFloatSymbol::None => None,
        FastFloatSymbol::SignPlusOrMinus => Some(append_val(
            block,
            arith::select(env.is_neg, env.minus_c, env.plus_c, loc),
            prog_ctx.fallback_val,
        )),
        FastFloatSymbol::SignMinusOrSpace => Some(append_val(
            block,
            arith::select(env.is_neg, env.minus_c, env.space_c, loc),
            prog_ctx.fallback_val,
        )),
        FastFloatSymbol::AsciiCurrency(b) => {
            Some(emit_edit_i8_const(b, block, prog_ctx, state, loc))
        }
    };
    if let Some(float_b) = float_byte_opt {
        for (idx, &(out_pos, cur_started)) in scan.float_positions.iter().enumerate() {
            let next_started = scan
                .float_positions
                .get(idx + 1)
                .map_or(env.true_i1, |&(_, ns)| ns);
            let not_cur = append_val(
                block,
                arith::xori(cur_started, env.true_i1, loc),
                prog_ctx.fallback_val,
            );
            let place_here = append_val(
                block,
                arith::andi(not_cur, next_started, loc),
                prog_ctx.fallback_val,
            );
            for slot_ref in scan.out_bytes.iter_mut().skip(out_pos).take(1) {
                *slot_ref = append_val(
                    block,
                    arith::select(place_here, float_b, *slot_ref, loc),
                    prog_ctx.fallback_val,
                );
            }
        }
    }
}

/// Emits branchless inline `i64`/`simd128` formatting for an eligible `1..=18`-digit `FastNumericEditTemplate`.
///
/// # Arguments
///
/// * `req` - Unpacked `i64` source value, scale delta, compiled template, and destination pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_inline_fast_numeric_edited_move<'ctx, 'b, 'e: 'b>(
    req: &FastNumericEditedMoveReq<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let env = prepare_numeric_edit_ssa_env(req, block, prog_ctx, state, loc);
    let mut scan = emit_edit_template_slots(&env, block, prog_ctx, state, loc);
    apply_floating_edit_symbol(&env, &mut scan, block, prog_ctx, state, loc);
    emit_store_bytes_simd(&scan.out_bytes, req.dst_ptr, block, prog_ctx, state, loc);
}
