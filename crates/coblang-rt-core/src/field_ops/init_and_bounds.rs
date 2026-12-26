//! Cohesive `init_and_bounds` submodule for `field_ops`.

use super::bounds_and_decimal_ext::extract_quotient_capacity;
use super::{
    DecimalArithOp, DecimalEvalStack, DivRemOutcome, EvalStackItem, FastCompareOperand,
    NegZeroPolicy, RelCmpOp,
};
use crate::desc_codec::decode_field_spec;
use crate::exceptions::SizeOverflowCause;
use coblang_common::{CoblangError, DigitCount, Result, ScaleFactor};
use coblang_decimal::{
    Decimal128Bid, FixedDecimal, FloatBinary128, HighOrderPolicy, RoundingMode, SizeErrorStatus,
};
use coblang_hir::{FloatBinaryWidth, FloatDecimalWidth, HirType, NumericSignSpec};
use coblang_pic::{
    MoveFieldDesc, decode_numeric_field, encode_zoned_negative_zero, is_zoned_negative_zero,
    store_decimal_to_field,
};
use core::cmp::Ordering;

impl DecimalEvalStack {
    /// Evaluates a 64-bit IEEE binary float (or mixed float + scientific literal) binary operation and pushes the result.
    ///
    /// # Arguments
    ///
    /// * `lhs_item` - Left-hand [`EvalStackItem`].
    /// * `rhs_item` - Right-hand [`EvalStackItem`].
    /// * `op` - Binary arithmetic operator.
    /// * `gnu_tol` - Whether `GnuCOBOL` binary-float tolerance is active.
    pub(super) fn push_f64_or_sci_float_bin_binop(
        &mut self,
        lhs_item: &EvalStackItem,
        rhs_item: &EvalStackItem,
        op: DecimalArithOp,
        gnu_tol: bool,
    ) {
        let has_sci = matches!(lhs_item, EvalStackItem::SciExpr { .. })
            || matches!(rhs_item, EvalStackItem::SciExpr { .. });
        let (res_f64, quad_val, st) = if has_sci {
            let (r128, s128) = apply_f128_binop(lhs_item.to_f128(), rhs_item.to_f128(), op);
            let v = r128
                .to_f64_with_rounding(RoundingMode::Truncation)
                .unwrap_or(f64::INFINITY);
            (v, r128, s128)
        } else {
            let (v, sf) = apply_f64_binop(lhs_item.to_f64(), rhs_item.to_f64(), op);
            (
                v,
                FloatBinary128::from_f64(v).unwrap_or(FloatBinary128::ZERO),
                sf,
            )
        };
        self.record_sticky_if_error(st);
        self.values.push(EvalStackItem::FloatBin {
            width: FloatBinaryWidth::Bits64,
            f64_val: res_f64,
            f128_val: quad_val,
            gnu_tolerance: gnu_tol,
        });
    }

    /// Evaluates a scientific-literal (`SciExpr`) binary operation across `f64`, `f128`, `d128`, and exact decimal tracks.
    ///
    /// # Arguments
    ///
    /// * `lhs_item` - Left-hand [`EvalStackItem`].
    /// * `rhs_item` - Right-hand [`EvalStackItem`].
    /// * `op` - Binary arithmetic operator.
    pub(super) fn push_sci_expr_binop(
        &mut self,
        lhs_item: &EvalStackItem,
        rhs_item: &EvalStackItem,
        op: DecimalArithOp,
    ) {
        let (f64_val, st_f) = apply_f64_binop(lhs_item.to_f64(), rhs_item.to_f64(), op);
        let (f128_val, _) = apply_f128_binop(lhs_item.to_f128(), rhs_item.to_f128(), op);
        let (d128_val, _) = apply_d128_binop(lhs_item.to_d128(), rhs_item.to_d128(), op);
        let exact_dec = match (lhs_item.exact_sci_decimal(), rhs_item.exact_sci_decimal()) {
            (Some(ld), Some(rd)) => eval_sci_exact_decimal_binop(&ld, &rd, op),
            _ => None,
        };
        self.record_sticky_if_error(st_f);
        self.values.push(EvalStackItem::SciExpr {
            f64_val,
            f128_val,
            d128_val,
            exact_dec,
        });
    }

    /// Evaluates `op` in IEEE-754 binary/decimal floating-point when either operand is floating-point,
    /// pushing the result and returning `true` when handled.
    ///
    /// # Arguments
    ///
    /// * `lhs_item` - Left-hand [`EvalStackItem`].
    /// * `rhs_item` - Right-hand [`EvalStackItem`].
    /// * `op` - Binary arithmetic operator.
    pub(super) fn try_apply_float_binop(
        &mut self,
        lhs_item: &EvalStackItem,
        rhs_item: &EvalStackItem,
        op: DecimalArithOp,
    ) -> bool {
        let gnu_tol = matches!(
            lhs_item,
            EvalStackItem::FloatBin {
                gnu_tolerance: true,
                ..
            }
        ) || matches!(
            rhs_item,
            EvalStackItem::FloatBin {
                gnu_tolerance: true,
                ..
            }
        );
        let has_float_bin = matches!(
            (lhs_item, rhs_item),
            (EvalStackItem::FloatBin { .. }, _) | (_, EvalStackItem::FloatBin { .. })
        );
        if has_float_bin
            && (!gnu_tol
                || matches!(
                    (lhs_item, rhs_item),
                    (
                        EvalStackItem::FloatBin {
                            width: FloatBinaryWidth::Bits128,
                            ..
                        },
                        _
                    ) | (
                        _,
                        EvalStackItem::FloatBin {
                            width: FloatBinaryWidth::Bits128,
                            ..
                        }
                    )
                ))
        {
            let (res128, st) = apply_f128_binop(lhs_item.to_f128(), rhs_item.to_f128(), op);
            self.record_sticky_if_error(st);
            self.values.push(EvalStackItem::FloatBin {
                width: FloatBinaryWidth::Bits128,
                f64_val: res128.to_f64().unwrap_or(f64::INFINITY),
                f128_val: res128,
                gnu_tolerance: gnu_tol,
            });
            return true;
        }
        if matches!(
            (lhs_item, rhs_item),
            (EvalStackItem::FloatDec { .. }, _) | (_, EvalStackItem::FloatDec { .. })
        ) {
            let (res_d, st) = apply_d128_binop(lhs_item.to_d128(), rhs_item.to_d128(), op);
            self.record_sticky_if_error(st);
            self.values
                .push(EvalStackItem::FloatDec { d128_val: res_d });
            return true;
        }
        if has_float_bin {
            self.push_f64_or_sci_float_bin_binop(lhs_item, rhs_item, op, gnu_tol);
            return true;
        }
        if matches!(
            (lhs_item, rhs_item),
            (EvalStackItem::SciExpr { .. }, _) | (_, EvalStackItem::SciExpr { .. })
        ) {
            self.push_sci_expr_binop(lhs_item, rhs_item, op);
            return true;
        }
        false
    }

    /// Peeks the top operand and stores it into `dst_bytes` with `mode`, `high_order`, and `neg_zero`.
    ///
    /// # Arguments
    ///
    /// * `dst_bytes` - Destination field bytes.
    /// * `dst_spec_bytes` - Serialized destination [`crate::desc_codec::RuntimeFieldSpec`].
    /// * `mode` - Rounding mode.
    /// * `high_order` - `FlagOverflow` vs `ModuloTruncate`.
    /// * `neg_zero` - Negative-zero preservation policy.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] on empty stack or descriptor error.
    pub fn store_top(
        &self,
        dst_bytes: &mut [u8],
        dst_spec_bytes: &[u8],
        mode: RoundingMode,
        high_order: HighOrderPolicy,
        neg_zero: NegZeroPolicy,
    ) -> Result<SizeErrorStatus> {
        self.store_top_with_cause(dst_bytes, dst_spec_bytes, mode, high_order, neg_zero)
            .map(|(st, _)| st)
    }

    /// Fast-paths storing a non-negative integer decimal into an ASCII unsigned integer zoned field.
    ///
    /// # Arguments
    ///
    /// * `item` - Top [`EvalStackItem`].
    /// * `dst_bytes` - Destination field bytes.
    /// * `dst_spec_bytes` - Serialized destination descriptor.
    /// * `high_order` - `FlagOverflow` vs `ModuloTruncate`.
    pub(super) fn try_fast_store_unsigned_zoned_int(
        item: &EvalStackItem,
        dst_bytes: &mut [u8],
        dst_spec_bytes: &[u8],
        high_order: HighOrderPolicy,
    ) -> bool {
        if let EvalStackItem::Decimal { val, .. } = item
            && val.scale() == 0
            && !val.is_negative()
            && let Some(d) = crate::desc_codec::is_ascii_unsigned_int_zoned_spec(dst_spec_bytes)
            && usize::from(d) == dst_bytes.len()
            && let Some(rem) = val.mantissa().to_u128()
            && let Ok(mut u) = u64::try_from(rem)
        {
            let cap = 10_u64.saturating_pow(u32::from(d));
            if u < cap || high_order == HighOrderPolicy::ModuloTruncate {
                for slot in dst_bytes.iter_mut().rev() {
                    *slot = b'0' + u8::try_from(u % 10).unwrap_or(0);
                    u /= 10;
                }
                return true;
            }
        }
        false
    }

    /// Adapts `base_desc` for dynamic-width `ZonedDecimal` slices and `PackedIntByteCapacity` widening.
    ///
    /// # Arguments
    ///
    /// * `base_desc` - Decoded target [`MoveFieldDesc`].
    /// * `val` - Fixed-point decimal being stored.
    /// * `dst_bytes` - Current destination field bytes.
    /// * `high_order` - `FlagOverflow` vs `ModuloTruncate`.
    /// * `neg_zero` - Negative-zero / packed-byte-capacity policy.
    pub(super) fn adapt_target_desc_for_store(
        base_desc: &MoveFieldDesc,
        val: &FixedDecimal,
        dst_bytes: &[u8],
        high_order: HighOrderPolicy,
        neg_zero: NegZeroPolicy,
    ) -> MoveFieldDesc {
        let mut eff_desc = base_desc.clone();
        if let HirType::ZonedDecimal {
            digits,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero,
        } = eff_desc.ty
            && digits.get() == 1
            && dst_bytes.len() > 1
            && dst_bytes.len() <= 38
            && !dst_bytes.contains(&b'.')
        {
            let has_lead_sign = matches!(dst_bytes.first(), Some(b'+' | b'-'));
            let dyn_digits = dst_bytes.len().saturating_sub(usize::from(has_lead_sign));
            let n = u8::try_from(dyn_digits).unwrap_or(1);
            let dc = DigitCount::try_new(n).unwrap_or(DigitCount::ONE);
            eff_desc.ty = HirType::ZonedDecimal {
                digits: dc,
                scale: ScaleFactor::ZERO,
                sign: if has_lead_sign {
                    NumericSignSpec::SeparateLeading
                } else {
                    NumericSignSpec::Unsigned
                },
                blank_zero,
            };
        }
        if neg_zero == NegZeroPolicy::PackedIntByteCapacity
            && high_order == HighOrderPolicy::ModuloTruncate
            && let Ok(before) = decode_numeric_field(dst_bytes, base_desc)
        {
            let dst_neg = dst_bytes.last().is_some_and(|&b| (b & 0x0F) == 0x0D);
            let ord = val.cmp_numeric(&before);
            let same_sign_add = if dst_neg {
                ord == Ordering::Less
            } else {
                ord != Ordering::Less
            };
            if same_sign_add
                && let HirType::PackedDecimal { digits, .. } = &mut eff_desc.ty
                && let Ok(wide_d) = DigitCount::try_new(digits.get() | 1)
            {
                *digits = wide_d;
            }
        }
        eff_desc
    }

    /// Peeks the top operand, stores it into `dst_bytes`, and returns `(status, overflow_cause)`.
    ///
    /// # Arguments
    ///
    /// * `dst_bytes` - Destination field bytes.
    /// * `dst_spec_bytes` - Serialized destination [`crate::desc_codec::RuntimeFieldSpec`].
    /// * `mode` - Rounding mode.
    /// * `high_order` - `FlagOverflow` vs `ModuloTruncate`.
    /// * `neg_zero` - Negative-zero preservation policy.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] on empty stack or descriptor error.
    pub fn store_top_with_cause(
        &self,
        dst_bytes: &mut [u8],
        dst_spec_bytes: &[u8],
        mode: RoundingMode,
        high_order: HighOrderPolicy,
        neg_zero: NegZeroPolicy,
    ) -> Result<(SizeErrorStatus, SizeOverflowCause)> {
        if let Some(err_st) = self.sticky_status {
            return Ok((err_st, SizeOverflowCause::HighOrderOverflow));
        }
        let item = self
            .values
            .last()
            .ok_or_else(|| CoblangError::DecimalDomain {
                operation: coblang_common::DecimalOpKind::EvalStack,
                message: String::from("empty decimal evaluation stack"),
            })?;
        if Self::try_fast_store_unsigned_zoned_int(item, dst_bytes, dst_spec_bytes, high_order) {
            return Ok((SizeErrorStatus::Exact, SizeOverflowCause::HighOrderOverflow));
        }
        let spec = decode_field_spec(dst_spec_bytes)?;
        match spec.desc.ty {
            HirType::FloatBinary { width } => {
                let st = store_item_to_binary_float(item, width, dst_bytes, high_order);
                return Ok((st, SizeOverflowCause::HighOrderOverflow));
            }
            HirType::FloatDecimal { width } => {
                let (st, cause) =
                    store_item_to_decimal_float(item, width, mode, dst_bytes, high_order)?;
                return Ok((st, cause));
            }
            _ => {}
        }
        let val = item_to_fixed_for_target(item, &spec.desc.ty, mode);
        let Ok((val, pre_st, pre_cause)) = val else {
            return Ok((
                SizeErrorStatus::Overflowed,
                SizeOverflowCause::HighOrderOverflow,
            ));
        };
        if pre_st.is_error() {
            return Ok((pre_st, pre_cause));
        }
        if neg_zero == NegZeroPolicy::PreserveExistingNegZero
            && mode == RoundingMode::Truncation
            && val.is_zero()
            && is_zoned_negative_zero(dst_bytes, &spec.desc)
        {
            return Ok((SizeErrorStatus::Exact, SizeOverflowCause::HighOrderOverflow));
        }
        let eff_desc =
            Self::adapt_target_desc_for_store(&spec.desc, &val, dst_bytes, high_order, neg_zero);
        let cause = if mode == RoundingMode::Prohibited
            && store_decimal_to_field(
                &val,
                &mut dst_bytes.to_vec(),
                &eff_desc,
                RoundingMode::Truncation,
                HighOrderPolicy::FlagOverflow,
            )
            .is_ok_and(|trunc_st| !trunc_st.is_error())
        {
            SizeOverflowCause::ProhibitedTruncation
        } else {
            SizeOverflowCause::HighOrderOverflow
        };
        let st = store_decimal_to_field(&val, dst_bytes, &eff_desc, mode, high_order)?;
        if !st.is_error()
            && high_order == HighOrderPolicy::ModuloTruncate
            && let HirType::ZonedDecimal { scale, sign, .. } = &spec.desc.ty
            && *sign != NumericSignSpec::Unsigned
            && decode_numeric_field(dst_bytes, &spec.desc).is_ok_and(|d| d.is_zero())
            && val
                .rescale(scale.get(), mode)
                .is_ok_and(|(rescaled, _)| rescaled.is_negative())
        {
            encode_zoned_negative_zero(dst_bytes, &spec.desc);
        }
        Ok((st, cause))
    }

    /// Pops `(dividend, divisor)` and computes ISO COBOL `DIVIDE ... GIVING q [ROUNDED] REMAINDER r`.
    ///
    /// Returns `(new_q_bytes, new_r_bytes, status)` where `None` indicates the target must remain untouched.
    ///
    /// # Arguments
    ///
    /// * `q_init` - Current quotient `(initial_bytes, spec_bytes, rounding_mode)`.
    /// * `r_init` - Current remainder `(initial_bytes, spec_bytes)`.
    /// * `high_order` - `FlagOverflow` vs `ModuloTruncate`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] on stack underflow or descriptor error.
    pub fn divide_remainder(
        &mut self,
        q_init: (&[u8], &[u8], RoundingMode),
        r_init: (&[u8], &[u8]),
        high_order: HighOrderPolicy,
    ) -> Result<DivRemOutcome> {
        let divisor = self.pop_item("divisor")?.to_fixed_decimal()?;
        let dividend = self.pop_item("dividend")?.to_fixed_decimal()?;
        if let Some(err_st) = self.sticky_status {
            return Ok(DivRemOutcome {
                quotient_bytes: None,
                remainder_bytes: None,
                status: err_st,
            });
        }
        let (q_cur, q_spec_bytes, q_mode) = q_init;
        let (r_cur, r_spec_bytes) = r_init;
        let q_spec = decode_field_spec(q_spec_bytes)?;
        let r_spec = decode_field_spec(r_spec_bytes)?;
        let (q_digits, q_scale, q_signed) = extract_quotient_capacity(&q_spec.desc);

        let (q_val, rem_val, div_status) = dividend
            .checked_div_rem_cobol(&divisor, (q_digits, q_scale, q_signed), q_mode)
            .unwrap_or((
                FixedDecimal::ZERO,
                FixedDecimal::ZERO,
                SizeErrorStatus::Overflowed,
            ));
        if div_status.is_error() {
            if high_order == HighOrderPolicy::ModuloTruncate
                && div_status == SizeErrorStatus::Overflowed
            {
                let mut q_buf = q_cur.to_vec();
                let _ignored = store_decimal_to_field(
                    &q_val,
                    &mut q_buf,
                    &q_spec.desc,
                    q_mode,
                    HighOrderPolicy::ModuloTruncate,
                )?;
                return Ok(DivRemOutcome {
                    quotient_bytes: Some(q_buf),
                    remainder_bytes: None,
                    status: div_status,
                });
            }
            return Ok(DivRemOutcome {
                quotient_bytes: None,
                remainder_bytes: None,
                status: div_status,
            });
        }

        let mut q_buf = q_cur.to_vec();
        let q_store_st =
            store_decimal_to_field(&q_val, &mut q_buf, &q_spec.desc, q_mode, high_order)?;
        if q_store_st.is_error() {
            return Ok(DivRemOutcome {
                quotient_bytes: None,
                remainder_bytes: None,
                status: q_store_st,
            });
        }
        let mut r_buf = r_cur.to_vec();
        let r_store_st = store_decimal_to_field(
            &rem_val,
            &mut r_buf,
            &r_spec.desc,
            RoundingMode::Truncation,
            high_order,
        )?;
        if r_store_st.is_error() {
            return Ok(DivRemOutcome {
                quotient_bytes: Some(q_buf),
                remainder_bytes: None,
                status: r_store_st,
            });
        }
        Ok(DivRemOutcome {
            quotient_bytes: Some(q_buf),
            remainder_bytes: Some(r_buf),
            status: SizeErrorStatus::Exact,
        })
    }

    /// Pops `(lhs, rhs)` and evaluates `lhs <rel> rhs` algebraically or under IEEE/GnuCOBOL float rules.
    ///
    /// # Arguments
    ///
    /// * `rel` - Relational operator.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] on stack underflow.
    pub fn compare_top_two(&mut self, rel: RelCmpOp) -> Result<bool> {
        let rhs = self.pop_item("rhs")?;
        let lhs = self.pop_item("lhs")?;
        let ord = compare_eval_items(&lhs, &rhs);
        Ok(rel.matches_ordering(ord))
    }

    /// Pops one [`EvalStackItem`] or returns [`CoblangError::DecimalDomain`].
    ///
    /// # Arguments
    ///
    /// * `label` - Operand label for diagnostics.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError::DecimalDomain` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
    pub(super) fn pop_item(&mut self, label: &'static str) -> Result<EvalStackItem> {
        self.values
            .pop()
            .ok_or_else(|| CoblangError::DecimalDomain {
                operation: coblang_common::DecimalOpKind::EvalStack,
                message: format!("decimal evaluation stack underflow ({label})"),
            })
    }
}

/// Applies `op` in IEEE 754 `f64`.
///
/// # Arguments
///
/// * `la` - Left `f64`.
/// * `rb` - Right `f64`.
/// * `op` - Arithmetic operator.
#[must_use]
pub(super) fn apply_f64_binop(la: f64, rb: f64, op: DecimalArithOp) -> (f64, SizeErrorStatus) {
    match op {
        DecimalArithOp::Add => {
            let v = la + rb;
            (
                v,
                if v.is_finite() {
                    SizeErrorStatus::Exact
                } else {
                    SizeErrorStatus::Overflowed
                },
            )
        }
        DecimalArithOp::Sub => {
            let v = la - rb;
            (
                v,
                if v.is_finite() {
                    SizeErrorStatus::Exact
                } else {
                    SizeErrorStatus::Overflowed
                },
            )
        }
        DecimalArithOp::Mul => {
            let v = la * rb;
            (
                v,
                if v.is_finite() {
                    SizeErrorStatus::Exact
                } else {
                    SizeErrorStatus::Overflowed
                },
            )
        }
        DecimalArithOp::Div => {
            if rb == 0.0 {
                return (0.0, SizeErrorStatus::DivisionByZero);
            }
            let v = la / rb;
            (
                v,
                if v.is_finite() {
                    SizeErrorStatus::Exact
                } else {
                    SizeErrorStatus::Overflowed
                },
            )
        }
        DecimalArithOp::Pow => {
            if la == 0.0 && rb == 0.0 {
                return (0.0, SizeErrorStatus::InvalidExponent);
            }
            if la == 0.0 && rb < 0.0 {
                return (0.0, SizeErrorStatus::DivisionByZero);
            }
            let v = la.powf(rb);
            (
                v,
                if v.is_finite() {
                    SizeErrorStatus::Exact
                } else if la < 0.0 {
                    SizeErrorStatus::InvalidExponent
                } else {
                    SizeErrorStatus::Overflowed
                },
            )
        }
    }
}

/// Applies `op` in 113-bit [`FloatBinary128`].
///
/// # Arguments
///
/// * `la` - Left `FloatBinary128`.
/// * `rb` - Right `FloatBinary128`.
/// * `op` - Arithmetic operator.
#[must_use]
pub(super) fn apply_f128_binop(
    la: FloatBinary128,
    rb: FloatBinary128,
    op: DecimalArithOp,
) -> (FloatBinary128, SizeErrorStatus) {
    match op {
        DecimalArithOp::Add => la.checked_add(rb),
        DecimalArithOp::Sub => la.checked_sub(rb),
        DecimalArithOp::Mul => la.checked_mul(rb),
        DecimalArithOp::Div => la.checked_div(rb),
        DecimalArithOp::Pow => {
            let (v, st) =
                apply_f64_binop(la.to_f64().unwrap_or(0.0), rb.to_f64().unwrap_or(0.0), op);
            (
                FloatBinary128::from_f64(v).unwrap_or(FloatBinary128::ZERO),
                st,
            )
        }
    }
}

/// Applies `op` in 34-digit [`Decimal128Bid`].
///
/// # Arguments
///
/// * `la` - Left `Decimal128Bid`.
/// * `rb` - Right `Decimal128Bid`.
/// * `op` - Arithmetic operator.
#[must_use]
pub(super) fn apply_d128_binop(
    la: Decimal128Bid,
    rb: Decimal128Bid,
    op: DecimalArithOp,
) -> (Decimal128Bid, SizeErrorStatus) {
    let mode = RoundingMode::Truncation;
    match op {
        DecimalArithOp::Add => la.checked_add(rb, mode),
        DecimalArithOp::Sub => la.checked_sub(rb, mode),
        DecimalArithOp::Mul => la.checked_mul(rb, mode),
        DecimalArithOp::Div => la.checked_div(rb, mode),
        DecimalArithOp::Pow => {
            let (Ok(ld), Ok(rd)) = (la.to_fixed_decimal(), rb.to_fixed_decimal()) else {
                return (
                    Decimal128Bid::from_ne_bytes([0; 16]),
                    SizeErrorStatus::Overflowed,
                );
            };
            let (p, st) = ld
                .checked_pow(&rd, 34, mode)
                .unwrap_or((FixedDecimal::ZERO, SizeErrorStatus::Overflowed));
            (
                Decimal128Bid::from_fixed_decimal(&p, mode)
                    .unwrap_or(Decimal128Bid::from_ne_bytes([0; 16])),
                st,
            )
        }
    }
}

/// Stores `item` into an IEEE 754 binary float (`COMP-1`, `COMP-2`, `FLOAT-EXTENDED`), honoring `ON SIZE ERROR` on overflow.
///
/// # Arguments
///
/// * `item` - Evaluated top-of-stack operand.
/// * `width` - Target binary float width.
/// * `dst_bytes` - Mutable destination storage slice.
/// * `high_order` - `FlagOverflow` leaves `dst_bytes` unmodified on non-finite overflow.
#[must_use]
pub(super) fn store_item_to_binary_float(
    item: &EvalStackItem,
    width: FloatBinaryWidth,
    dst_bytes: &mut [u8],
    high_order: HighOrderPolicy,
) -> SizeErrorStatus {
    match width {
        FloatBinaryWidth::Bits32 => {
            let v = item.to_f32();
            if !v.is_finite() {
                if high_order == HighOrderPolicy::ModuloTruncate
                    && let Some(s) = dst_bytes.get_mut(..4)
                {
                    s.copy_from_slice(&v.to_ne_bytes());
                }
                return SizeErrorStatus::Overflowed;
            }
            if let Some(s) = dst_bytes.get_mut(..4) {
                s.copy_from_slice(&v.to_ne_bytes());
            }
        }
        FloatBinaryWidth::Bits64 => {
            let v = item.to_f64();
            if !v.is_finite() {
                if high_order == HighOrderPolicy::ModuloTruncate
                    && let Some(s) = dst_bytes.get_mut(..8)
                {
                    s.copy_from_slice(&v.to_ne_bytes());
                }
                return SizeErrorStatus::Overflowed;
            }
            if let Some(s) = dst_bytes.get_mut(..8) {
                s.copy_from_slice(&v.to_ne_bytes());
            }
        }
        FloatBinaryWidth::Bits128 => {
            let b128 = item.to_f128();
            if !b128.is_finite() {
                return SizeErrorStatus::Overflowed;
            }
            if let Some(s) = dst_bytes.get_mut(..16) {
                s.copy_from_slice(&b128.to_ne_bytes());
            }
        }
    }
    SizeErrorStatus::Exact
}

/// Evaluates `op` on high-precision [`FixedDecimal`] intermediates (`50` fractional digits for division).
///
/// # Arguments
///
/// * `ld` - Left [`FixedDecimal`].
/// * `rd` - Right [`FixedDecimal`].
/// * `op` - Arithmetic operator.
#[must_use]
pub(super) fn eval_sci_exact_decimal_binop(
    ld: &FixedDecimal,
    rd: &FixedDecimal,
    op: DecimalArithOp,
) -> Option<FixedDecimal> {
    let outcome = match op {
        DecimalArithOp::Add => ld.checked_add(rd),
        DecimalArithOp::Sub => ld.checked_sub(rd),
        DecimalArithOp::Mul => ld.checked_mul(rd),
        DecimalArithOp::Div => ld.checked_div(rd, 50, RoundingMode::Truncation),
        DecimalArithOp::Pow => ld.checked_pow(
            rd,
            FixedDecimal::DEFAULT_DIV_SCALE,
            RoundingMode::Truncation,
        ),
    };
    outcome
        .ok()
        .and_then(|(res, st)| (!st.is_error()).then_some(res))
}

/// Stores `item` into `FLOAT-DECIMAL-16` or `FLOAT-DECIMAL-34` using `mode`.
///
/// # Arguments
///
/// * `item` - Evaluated top-of-stack operand.
/// * `width` - Target decimal float width.
/// * `mode` - Active [`RoundingMode`].
/// * `dst_bytes` - Mutable destination storage slice.
/// * `high_order` - `FlagOverflow` vs `ModuloTruncate`.
///
/// # Errors
///
/// Returns `Err(SizeOverflowCause))` when validation, decoding, or execution fails.
pub(super) fn store_item_to_decimal_float(
    item: &EvalStackItem,
    width: FloatDecimalWidth,
    mode: RoundingMode,
    dst_bytes: &mut [u8],
    high_order: HighOrderPolicy,
) -> Result<(SizeErrorStatus, SizeOverflowCause)> {
    let d128 = item
        .exact_sci_decimal()
        .and_then(|dec| Decimal128Bid::from_fixed_decimal(&dec, mode).ok())
        .unwrap_or_else(|| item.to_d128());
    match width {
        FloatDecimalWidth::Decimal64 => {
            let (d64, st) = d128.to_decimal64(mode)?;
            let cause = if mode == RoundingMode::Prohibited && st.is_error() {
                SizeOverflowCause::ProhibitedTruncation
            } else {
                SizeOverflowCause::HighOrderOverflow
            };
            if st.is_error() && high_order == HighOrderPolicy::FlagOverflow {
                return Ok((st, cause));
            }
            if let Some(s) = dst_bytes.get_mut(..8) {
                s.copy_from_slice(&d64.to_ne_bytes());
            }
            Ok((st, cause))
        }
        FloatDecimalWidth::Decimal128 => {
            if let Some(s) = dst_bytes.get_mut(..16) {
                s.copy_from_slice(&d128.to_ne_bytes());
            }
            Ok((SizeErrorStatus::Exact, SizeOverflowCause::HighOrderOverflow))
        }
    }
}

/// Quantizes `item` into a [`FixedDecimal`] suitable for storing into fixed-point `target_ty` under `mode`.
///
/// # Arguments
///
/// * `item` - Evaluated top-of-stack operand.
/// * `target_ty` - Destination [`HirType`].
/// * `mode` - Active [`RoundingMode`].
///
/// # Errors
///
/// Returns `Err(SizeErrorStatus, SizeOverflowCause))` when validation, decoding, or execution fails.
pub(super) fn item_to_fixed_for_target(
    item: &EvalStackItem,
    target_ty: &HirType,
    mode: RoundingMode,
) -> Result<(FixedDecimal, SizeErrorStatus, SizeOverflowCause)> {
    let target_scale = match target_ty {
        HirType::ZonedDecimal { scale, .. }
        | HirType::PackedDecimal { scale, .. }
        | HirType::BinaryInt { scale, .. }
        | HirType::NumericEdited { scale, .. } => scale.get(),
        _ => 0,
    };
    match item {
        EvalStackItem::Decimal { val, .. } => Ok((
            *val,
            SizeErrorStatus::Exact,
            SizeOverflowCause::HighOrderOverflow,
        )),
        EvalStackItem::FloatBin {
            width: FloatBinaryWidth::Bits128,
            f128_val,
            ..
        } => {
            let (d, st) = f128_val.to_fixed_decimal(target_scale, mode)?;
            let cause = if mode == RoundingMode::Prohibited
                && st.is_error()
                && f128_val
                    .to_fixed_decimal(target_scale, RoundingMode::Truncation)
                    .is_ok_and(|(_, ts)| !ts.is_error())
            {
                SizeOverflowCause::ProhibitedTruncation
            } else {
                SizeOverflowCause::HighOrderOverflow
            };
            Ok((d, st, cause))
        }
        EvalStackItem::FloatBin { f64_val, .. } | EvalStackItem::SciExpr { f64_val, .. } => {
            let (d, st) = FixedDecimal::from_f64(*f64_val, target_scale, mode)?;
            let cause = if mode == RoundingMode::Prohibited
                && st.is_error()
                && FixedDecimal::from_f64(*f64_val, target_scale, RoundingMode::Truncation)
                    .is_ok_and(|(_, ts)| !ts.is_error())
            {
                SizeOverflowCause::ProhibitedTruncation
            } else {
                SizeOverflowCause::HighOrderOverflow
            };
            Ok((d, st, cause))
        }
        EvalStackItem::FloatDec { d128_val } => d128_val.to_fixed_decimal().map(|d| {
            (
                d,
                SizeErrorStatus::Exact,
                SizeOverflowCause::HighOrderOverflow,
            )
        }),
    }
}

/// Compares two [`EvalStackItem`] operands according to ISO 2023 / `GnuCOBOL` numeric & float rules.
///
/// # Arguments
///
/// * `lhs` - Left operand.
/// * `rhs` - Right operand.
#[must_use]
pub(super) fn compare_eval_items(lhs: &EvalStackItem, rhs: &EvalStackItem) -> Ordering {
    if let (
        EvalStackItem::Decimal {
            val: lv,
            fast_cmp: l_fast,
        },
        EvalStackItem::Decimal {
            val: rv,
            fast_cmp: r_fast,
        },
    ) = (lhs, rhs)
    {
        match (l_fast, r_fast) {
            (
                Some(FastCompareOperand::UnsignedZoned {
                    digits: d1,
                    scale: s1,
                    raw: b1,
                }),
                Some(FastCompareOperand::UnsignedZoned {
                    digits: d2,
                    scale: s2,
                    raw: b2,
                }),
            ) if d1 == d2 && s1 == s2 => {
                let n = usize::from(*d1);
                return b1.get(..n).unwrap_or(&[]).cmp(b2.get(..n).unwrap_or(&[]));
            }
            (
                Some(FastCompareOperand::UnsignedZoned {
                    digits: d,
                    scale: 0,
                    raw: b,
                }),
                Some(FastCompareOperand::IntZeroLiteral),
            ) => {
                let n = usize::from(*d);
                let zeros = [b'0'; 38];
                return b.get(..n).unwrap_or(&[]).cmp(zeros.get(..n).unwrap_or(&[]));
            }
            (
                Some(FastCompareOperand::IntZeroLiteral),
                Some(FastCompareOperand::UnsignedZoned {
                    digits: d,
                    scale: 0,
                    raw: b,
                }),
            ) => {
                let n = usize::from(*d);
                let zeros = [b'0'; 38];
                return zeros.get(..n).unwrap_or(&[]).cmp(b.get(..n).unwrap_or(&[]));
            }
            _ => {}
        }
        return lv.cmp_numeric(rv);
    }
    if matches!(
        (lhs, rhs),
        (EvalStackItem::FloatBin { .. }, _) | (_, EvalStackItem::FloatBin { .. })
    ) {
        return compare_binary_float_items(lhs, rhs);
    }
    lhs.to_d128().cmp_numeric(rhs.to_d128())
}

/// Compares `lhs` and `rhs` when at least one operand is `EvalStackItem::FloatBin`.
///
/// # Arguments
///
/// * `lhs` - Left operand.
/// * `rhs` - Right operand.
#[must_use]
pub(super) fn compare_binary_float_items(lhs: &EvalStackItem, rhs: &EvalStackItem) -> Ordering {
    let gnu_tol = matches!(
        lhs,
        EvalStackItem::FloatBin {
            gnu_tolerance: true,
            ..
        }
    ) || matches!(
        rhs,
        EvalStackItem::FloatBin {
            gnu_tolerance: true,
            ..
        }
    );
    if gnu_tol {
        let lf = lhs.to_f64();
        let rf = rhs.to_f64();
        if lf == 0.0 && rf == 0.0 {
            return Ordering::Equal;
        }
        if lf != 0.0 && rf != 0.0 && (lf - rf).abs() <= 1e-7_f64 * lf.abs().max(rf.abs()) {
            return Ordering::Equal;
        }
        return lf.total_cmp(&rf);
    }
    if matches!(
        (lhs, rhs),
        (
            EvalStackItem::FloatBin {
                width: FloatBinaryWidth::Bits32,
                ..
            },
            EvalStackItem::Decimal { .. } | EvalStackItem::SciExpr { .. }
        ) | (
            EvalStackItem::Decimal { .. } | EvalStackItem::SciExpr { .. },
            EvalStackItem::FloatBin {
                width: FloatBinaryWidth::Bits32,
                ..
            }
        )
    ) {
        let lf = lhs.to_f32();
        let rf = rhs.to_f32();
        return if lf == 0.0 && rf == 0.0 {
            Ordering::Equal
        } else {
            lf.total_cmp(&rf)
        };
    }
    if matches!(
        (lhs, rhs),
        (
            EvalStackItem::FloatBin {
                width: FloatBinaryWidth::Bits128,
                ..
            },
            _
        ) | (
            _,
            EvalStackItem::FloatBin {
                width: FloatBinaryWidth::Bits128,
                ..
            }
        )
    ) {
        return lhs.to_f128().cmp_numeric(rhs.to_f128());
    }
    let lf = lhs.to_f64();
    let rf = rhs.to_f64();
    if lf == 0.0 && rf == 0.0 {
        Ordering::Equal
    } else {
        lf.total_cmp(&rf)
    }
}
