//! Cohesive `ieee_dec_bid_dpd` submodule for `float`.

use super::scientific_fmt::{
    extract_rust_sci_parts, parse_scientific_parts, render_bid_decimal,
    render_general_from_sci_digits,
};
use super::{Decimal64Bid, Decimal128Bid};
use crate::fixed_decimal::FixedDecimal;
use crate::rounding::{RoundingMode, SizeErrorStatus, round_quotient_with_remainder};
use crate::wide_int::{DecimalSign, SignedInt256, Uint256};
use coblang_common::{CoblangError, Result};
use core::cmp::Ordering;

impl Decimal128Bid {
    /// IEEE 754-2008 `decimal128` exponent bias (`6176`).
    const EXP_BIAS: i32 = 6176;

    /// Maximum 34-digit BID128 coefficient ($10^{34} - 1$).
    const MAX_COEFF: u128 = 9_999_999_999_999_999_999_999_999_999_999_999;

    /// Wraps raw native-endian 16-byte BID128 storage.
    ///
    /// # Arguments
    ///
    /// * `bytes` - 16-byte native-endian BID128 representation.
    #[must_use]
    pub const fn from_ne_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// Returns raw native-endian 16-byte BID128 storage.
    #[must_use]
    pub const fn to_ne_bytes(self) -> [u8; 16] {
        self.0
    }

    /// Encodes a [`FixedDecimal`] into IEEE 754-2008 `decimal128` BID128 (rounding to 34 significant digits if needed).
    ///
    /// # Arguments
    ///
    /// * `val` - Source [`FixedDecimal`].
    /// * `mode` - Rounding mode when `val` has $> 34$ significant digits.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] on internal scale rescaling error.
    pub fn from_fixed_decimal(val: &FixedDecimal, mode: RoundingMode) -> Result<Self> {
        if val.is_zero() {
            let biased = u128::try_from(Self::EXP_BIAS - i32::from(val.scale())).unwrap_or(6176);
            return Ok(Self((biased << 113).to_ne_bytes()));
        }

        let mut cur = *val;
        while cur.mantissa().magnitude() > Uint256::from_u128(Self::MAX_COEFF) {
            let next_scale = cur.scale().saturating_sub(1);
            let (r, _) = cur.rescale(next_scale, mode)?;
            cur = r;
        }

        let coeff = cur
            .mantissa()
            .magnitude()
            .to_u128()
            .unwrap_or(Self::MAX_COEFF);
        let biased_i32 = Self::EXP_BIAS - i32::from(cur.scale());
        let exp = u128::try_from(biased_i32).unwrap_or(0);
        let sign_bit = if cur.is_negative() { 1_u128 << 127 } else { 0 };
        let bits = sign_bit | (exp << 113) | coeff;
        Ok(Self(bits.to_ne_bytes()))
    }

    /// Decodes `self` into an exact [`FixedDecimal`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if `self` encodes `NaN`/`Infinity` or scale exceeds `76`.
    pub fn to_fixed_decimal(self) -> Result<FixedDecimal> {
        let bits = u128::from_ne_bytes(self.0);
        let is_neg = (bits >> 127) != 0;
        let top2 = (bits >> 125) & 0b11;
        if top2 == 0b11 && ((bits >> 123) & 0b11) == 0b11 {
            return Err(CoblangError::DecimalDomain {
                operation: coblang_common::DecimalOpKind::FloatDecimalCodec,
                message: String::from("non-finite BID128 value"),
            });
        }
        let (biased_exp, raw_coeff) = if top2 == 0b11 {
            let e = ((bits >> 111) & 0x3FFF) as i32;
            let c = (0b100_u128 << 111) | (bits & ((1_u128 << 111) - 1));
            (e, c)
        } else {
            let e = ((bits >> 113) & 0x3FFF) as i32;
            let c = bits & ((1_u128 << 113) - 1);
            (e, c)
        };
        let coeff = if raw_coeff > Self::MAX_COEFF {
            0
        } else {
            raw_coeff
        };
        let [s0, s1, ..] = (Self::EXP_BIAS - biased_exp).to_le_bytes();
        let scale = i16::from_le_bytes([s0, s1]);
        let sign = if is_neg {
            DecimalSign::Negative
        } else {
            DecimalSign::Positive
        };
        FixedDecimal::try_new(
            SignedInt256::from_parts(Uint256::from_u128(coeff), sign),
            scale,
        )
    }

    /// Unpacks `self` into `(is_neg, exp10_unbiased, coeff_u128)` across the full `-6176..=+6111` exponent range.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if `self` encodes `NaN` or `Infinity`.
    pub fn unpack_parts(self) -> Result<(bool, i32, u128)> {
        let bits = u128::from_ne_bytes(self.0);
        let is_neg = (bits >> 127) != 0;
        let top2 = (bits >> 125) & 0b11;
        if top2 == 0b11 && ((bits >> 123) & 0b11) == 0b11 {
            return Err(CoblangError::DecimalDomain {
                operation: coblang_common::DecimalOpKind::FloatDecimalCodec,
                message: String::from("non-finite BID128 value"),
            });
        }
        let (biased_exp, raw_coeff) = if top2 == 0b11 {
            let e = ((bits >> 111) & 0x3FFF) as i32;
            let c = (0b100_u128 << 111) | (bits & ((1_u128 << 111) - 1));
            (e, c)
        } else {
            let e = ((bits >> 113) & 0x3FFF) as i32;
            let c = bits & ((1_u128 << 113) - 1);
            (e, c)
        };
        let coeff = if raw_coeff > Self::MAX_COEFF {
            0
        } else {
            raw_coeff
        };
        Ok((is_neg, biased_exp - Self::EXP_BIAS, coeff))
    }

    /// Packs `(is_neg, exp10_unbiased, mag, mode)` into `Decimal128Bid` (max biased exponent `12287`).
    ///
    /// # Arguments
    ///
    /// * `is_neg` - Sign flag.
    /// * `exp10` - Unbiased decimal exponent of `mag`.
    /// * `mag` - Unsigned 256-bit decimal coefficient.
    /// * `mode` - Rounding mode when `mag > MAX_COEFF` or subnormal.
    #[must_use]
    pub fn pack_parts(
        is_neg: bool,
        mut exp10: i32,
        mut mag: Uint256,
        mode: RoundingMode,
    ) -> (Self, SizeErrorStatus) {
        let sign_bit = if is_neg { 1_u128 << 127 } else { 0 };
        if mag.is_zero() {
            let biased = u128::try_from((exp10 + Self::EXP_BIAS).clamp(0, 12_287)).unwrap_or(6176);
            return (
                Self((sign_bit | (biased << 113)).to_ne_bytes()),
                SizeErrorStatus::Exact,
            );
        }
        let max_c = Uint256::from_u128(Self::MAX_COEFF);
        let ten = Uint256::from_u64(10);
        let mut rem_acc = Uint256::ZERO;
        let mut div_acc = Uint256::ONE;
        while mag > max_c {
            let (q, r) = mag
                .checked_div_rem(ten)
                .unwrap_or((Uint256::ZERO, Uint256::ZERO));
            rem_acc = if !r.is_zero() {
                if rem_acc.is_zero() {
                    r
                } else {
                    r.checked_mul(ten)
                        .and_then(|v| v.checked_add(Uint256::ONE))
                        .unwrap_or(r)
                }
            } else if !rem_acc.is_zero() {
                Uint256::ONE
            } else {
                Uint256::ZERO
            };
            div_acc = ten;
            mag = q;
            exp10 += 1;
        }
        let sign_pol = if is_neg {
            DecimalSign::Negative
        } else {
            DecimalSign::Positive
        };
        let (rounded, st) = round_quotient_with_remainder(mag, rem_acc, div_acc, sign_pol, mode);
        let mut r_mag = rounded.magnitude();
        if r_mag > max_c {
            r_mag = r_mag.checked_div_rem(ten).map_or(Uint256::ZERO, |(q, _)| q);
            exp10 += 1;
        }
        let billion = Uint256::from_u64(1_000_000_000);
        while r_mag >= billion {
            let (q, r) = r_mag
                .checked_div_rem(billion)
                .unwrap_or((Uint256::ZERO, Uint256::ONE));
            if r.is_zero() {
                r_mag = q;
                exp10 += 9;
            } else {
                break;
            }
        }
        while r_mag >= ten {
            let (q, r) = r_mag
                .checked_div_rem(ten)
                .unwrap_or((Uint256::ZERO, Uint256::ONE));
            if r.is_zero() {
                r_mag = q;
                exp10 += 1;
            } else {
                break;
            }
        }
        if exp10 + Self::EXP_BIAS < 0 {
            return (
                Self((sign_bit | (6176_u128 << 113)).to_ne_bytes()),
                SizeErrorStatus::Exact,
            );
        }
        if exp10 + Self::EXP_BIAS > 12_287 {
            return (Self::from_ne_bytes([0; 16]), SizeErrorStatus::Overflowed);
        }
        let biased = u128::try_from(exp10 + Self::EXP_BIAS).unwrap_or(6176);
        let coeff = r_mag.to_u128().unwrap_or(Self::MAX_COEFF);
        let bits = sign_bit | (biased << 113) | coeff;
        (Self(bits.to_ne_bytes()), st)
    }

    /// Parses a decimal or scientific literal into `Decimal128Bid` using `mode`.
    ///
    /// # Arguments
    ///
    /// * `text` - Decimal or scientific literal text.
    /// * `mode` - Rounding mode when $> 34$ digits are supplied.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if `text` is syntactically invalid.
    pub fn parse_str(text: &str, mode: RoundingMode) -> Result<(Self, SizeErrorStatus)> {
        let (is_neg, digits, exp10) =
            parse_scientific_parts(text, coblang_common::DecimalOpKind::FloatDecimalCodec)?;
        if digits.is_empty() {
            return Ok(Self::pack_parts(is_neg, 0, Uint256::ZERO, mode));
        }
        let keep = digits.len().min(36);
        let mut mag = Uint256::ZERO;
        let ten = Uint256::from_u64(10);
        for &d in digits.get(..keep).unwrap_or(&[]) {
            mag = mag
                .checked_mul(ten)
                .and_then(|v| v.checked_add(Uint256::from_u64(u64::from(d - b'0'))))
                .unwrap_or(mag);
        }
        let dropped = i32::try_from(digits.len() - keep).unwrap_or(0);
        if dropped > 0
            && digits
                .get(keep..)
                .is_some_and(|rest| rest.iter().any(|&b| b != b'0'))
            && mag.to_u128().unwrap_or(0).is_multiple_of(10)
        {
            mag = mag.checked_add(Uint256::ONE).unwrap_or(mag);
        }
        Ok(Self::pack_parts(is_neg, exp10 + dropped, mag, mode))
    }

    /// Narrows `self` into 64-bit `Decimal64Bid` (`FLOAT-DECIMAL-16`) using `mode`.
    ///
    /// # Arguments
    ///
    /// * `mode` - Rounding mode when $> 16$ digits are present.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if `self` is non-finite.
    pub fn to_decimal64(self, mode: RoundingMode) -> Result<(Decimal64Bid, SizeErrorStatus)> {
        let (is_neg, exp10, coeff) = self.unpack_parts()?;
        Ok(Decimal64Bid::pack_parts(
            is_neg,
            exp10,
            Uint256::from_u128(coeff),
            mode,
        ))
    }

    /// Widens a 64-bit `Decimal64Bid` losslessly into `Decimal128Bid`.
    ///
    /// # Arguments
    ///
    /// * `d64` - Source `Decimal64Bid`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if `d64` is non-finite.
    pub fn from_decimal64(d64: Decimal64Bid) -> Result<Self> {
        let (is_neg, exp10, coeff) = d64.unpack_parts()?;
        Ok(Self::pack_parts(
            is_neg,
            exp10,
            Uint256::from_u64(coeff),
            RoundingMode::NearestEven,
        )
        .0)
    }

    /// IEEE 754-2008 `decimal128` addition (`self + rhs`).
    ///
    /// # Arguments
    ///
    /// * `rhs` - Addend.
    /// * `mode` - Rounding mode.
    #[must_use]
    pub fn checked_add(self, rhs: Self, mode: RoundingMode) -> (Self, SizeErrorStatus) {
        let (Ok((la_neg, la_e, la_c)), Ok((rb_neg, rb_e, rb_c))) =
            (self.unpack_parts(), rhs.unpack_parts())
        else {
            return (Self([0; 16]), SizeErrorStatus::Overflowed);
        };
        if la_c == 0 {
            return (rhs, SizeErrorStatus::Exact);
        }
        if rb_c == 0 {
            return (self, SizeErrorStatus::Exact);
        }
        let (big_neg, mut big_exp, big_coeff, small_neg, small_exp, small_coeff) = if la_e >= rb_e {
            (la_neg, la_e, la_c, rb_neg, rb_e, rb_c)
        } else {
            (rb_neg, rb_e, rb_c, la_neg, la_e, la_c)
        };
        let mut big_m = Uint256::from_u128(big_coeff);
        let mut small_m = Uint256::from_u128(small_coeff);
        let ten = Uint256::from_u64(10);
        let max_scale = Uint256::pow10(38).unwrap_or(Uint256::MAX);
        while big_exp > small_exp && big_m < max_scale {
            big_m = big_m.checked_mul(ten).unwrap_or(max_scale);
            big_exp -= 1;
        }
        let rem_diff = (big_exp - small_exp).cast_unsigned();
        if rem_diff > 0 {
            if rem_diff > 38 {
                small_m = Uint256::ZERO;
            } else {
                let div =
                    Uint256::pow10(u8::try_from(rem_diff).unwrap_or(1)).unwrap_or(Uint256::ONE);
                let (q, r) = small_m
                    .checked_div_rem(div)
                    .unwrap_or((Uint256::ZERO, Uint256::ZERO));
                small_m = if !r.is_zero() && q.to_u128().unwrap_or(0).is_multiple_of(10) {
                    q.checked_add(Uint256::ONE).unwrap_or(q)
                } else {
                    q
                };
            }
        }
        if big_neg == small_neg {
            let sum = big_m.checked_add(small_m).unwrap_or(Uint256::MAX);
            Self::pack_parts(big_neg, big_exp, sum, mode)
        } else if big_m >= small_m {
            let diff = big_m.checked_sub(small_m).unwrap_or(Uint256::ZERO);
            Self::pack_parts(
                if diff.is_zero() { false } else { big_neg },
                big_exp,
                diff,
                mode,
            )
        } else {
            let diff = small_m.checked_sub(big_m).unwrap_or(Uint256::ZERO);
            Self::pack_parts(small_neg, big_exp, diff, mode)
        }
    }

    /// IEEE 754-2008 `decimal128` subtraction (`self - rhs`).
    ///
    /// # Arguments
    ///
    /// * `rhs` - Subtrahend.
    /// * `mode` - Rounding mode.
    #[must_use]
    pub fn checked_sub(self, rhs: Self, mode: RoundingMode) -> (Self, SizeErrorStatus) {
        let neg_rhs = Self((u128::from_ne_bytes(rhs.0) ^ (1_u128 << 127)).to_ne_bytes());
        self.checked_add(neg_rhs, mode)
    }

    /// IEEE 754-2008 `decimal128` multiplication (`self * rhs`).
    ///
    /// # Arguments
    ///
    /// * `rhs` - Multiplier.
    /// * `mode` - Rounding mode.
    #[must_use]
    pub fn checked_mul(self, rhs: Self, mode: RoundingMode) -> (Self, SizeErrorStatus) {
        let (Ok((la_neg, la_e, la_c)), Ok((rb_neg, rb_e, rb_c))) =
            (self.unpack_parts(), rhs.unpack_parts())
        else {
            return (Self([0; 16]), SizeErrorStatus::Overflowed);
        };
        let prod = Uint256::from_u128(la_c)
            .checked_mul(Uint256::from_u128(rb_c))
            .unwrap_or(Uint256::MAX);
        Self::pack_parts(la_neg ^ rb_neg, la_e + rb_e, prod, mode)
    }

    /// IEEE 754-2008 `decimal128` division (`self / rhs`).
    ///
    /// # Arguments
    ///
    /// * `rhs` - Divisor.
    /// * `mode` - Rounding mode.
    #[must_use]
    pub fn checked_div(self, rhs: Self, mode: RoundingMode) -> (Self, SizeErrorStatus) {
        let (Ok((la_neg, la_e, la_c)), Ok((rb_neg, rb_e, rb_c))) =
            (self.unpack_parts(), rhs.unpack_parts())
        else {
            return (Self([0; 16]), SizeErrorStatus::Overflowed);
        };
        if rb_c == 0 {
            return (Self([0; 16]), SizeErrorStatus::DivisionByZero);
        }
        let is_neg = la_neg ^ rb_neg;
        if la_c == 0 {
            return Self::pack_parts(is_neg, 0, Uint256::ZERO, mode);
        }
        let scale_up = 36_u8;
        let factor = Uint256::pow10(scale_up).unwrap_or(Uint256::ONE);
        let num = Uint256::from_u128(la_c)
            .checked_mul(factor)
            .unwrap_or(Uint256::MAX);
        let den = Uint256::from_u128(rb_c);
        let (q, r) = num
            .checked_div_rem(den)
            .unwrap_or((Uint256::ZERO, Uint256::ZERO));
        let sign_pol = if is_neg {
            DecimalSign::Negative
        } else {
            DecimalSign::Positive
        };
        let (rounded, _) = round_quotient_with_remainder(q, r, den, sign_pol, mode);
        Self::pack_parts(
            is_neg,
            la_e - rb_e - i32::from(scale_up),
            rounded.magnitude(),
            mode,
        )
    }

    /// Compares two `Decimal128Bid` values numerically.
    ///
    /// # Arguments
    ///
    /// * `rhs` - Right-hand `Decimal128Bid`.
    #[must_use]
    pub fn cmp_numeric(self, rhs: Self) -> Ordering {
        if self.unpack_parts().is_err() || rhs.unpack_parts().is_err() {
            return Ordering::Equal;
        }
        let (diff, _) = self.checked_sub(rhs, RoundingMode::NearestEven);
        let (is_neg, _, coeff) = diff.unpack_parts().unwrap_or((false, 0, 0));
        if coeff == 0 {
            Ordering::Equal
        } else if is_neg {
            Ordering::Less
        } else {
            Ordering::Greater
        }
    }

    /// Formats `self` using `%G` rules (`34` significant digits).
    ///
    /// # Arguments
    ///
    /// * `min_exp_digits` - Minimum exponent digits (`1` or `2`).
    /// * `dec_char` - Decimal separator byte (`b'.'` or `b','`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if `self` is non-finite.
    pub fn format_general(self, min_exp_digits: usize, dec_char: u8) -> Result<Vec<u8>> {
        let (is_neg, exp10, coeff) = self.unpack_parts()?;
        if coeff == 0 {
            return Ok(b"0".to_vec());
        }
        Ok(render_bid_decimal(
            is_neg,
            exp10,
            &coeff.to_string(),
            34,
            min_exp_digits,
            dec_char,
        ))
    }
}

impl Decimal64Bid {
    /// Unpacks `self` into `(is_neg, exp10_unbiased, coeff_u64)` across `-398..=+369`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if `self` encodes `NaN` or `Infinity`.
    pub fn unpack_parts(self) -> Result<(bool, i32, u64)> {
        let bits = u64::from_ne_bytes(self.0);
        let is_neg = (bits >> 63) != 0;
        let top2 = (bits >> 61) & 0b11;
        if top2 == 0b11 && ((bits >> 59) & 0b11) == 0b11 {
            return Err(CoblangError::DecimalDomain {
                operation: coblang_common::DecimalOpKind::FloatDecimalCodec,
                message: String::from("non-finite BID64 value"),
            });
        }
        let (biased_exp, raw_coeff) = if top2 == 0b11 {
            let e = ((bits >> 51) & 0x3FF) as i32;
            let c = (0b100_u64 << 51) | (bits & ((1_u64 << 51) - 1));
            (e, c)
        } else {
            let e = ((bits >> 53) & 0x3FF) as i32;
            let c = bits & ((1_u64 << 53) - 1);
            (e, c)
        };
        let coeff = if raw_coeff > Self::MAX_COEFF {
            0
        } else {
            raw_coeff
        };
        Ok((is_neg, biased_exp - Self::EXP_BIAS, coeff))
    }

    /// Packs `(is_neg, exp10_unbiased, mag, mode)` into `Decimal64Bid` (max biased exponent `767`).
    ///
    /// # Arguments
    ///
    /// * `is_neg` - Sign flag.
    /// * `exp10` - Unbiased decimal exponent of `mag`.
    /// * `mag` - Unsigned 256-bit decimal coefficient.
    /// * `mode` - Rounding mode when `mag > MAX_COEFF`.
    #[must_use]
    pub fn pack_parts(
        is_neg: bool,
        mut exp10: i32,
        mut mag: Uint256,
        mode: RoundingMode,
    ) -> (Self, SizeErrorStatus) {
        let sign_bit = if is_neg { 1_u64 << 63 } else { 0 };
        if mag.is_zero() {
            let biased = u64::try_from((exp10 + Self::EXP_BIAS).clamp(0, 767)).unwrap_or(398);
            return (
                Self((sign_bit | (biased << 53)).to_ne_bytes()),
                SizeErrorStatus::Exact,
            );
        }
        let max_c = Uint256::from_u64(Self::MAX_COEFF);
        let ten = Uint256::from_u64(10);
        let mut rem_acc = Uint256::ZERO;
        let mut div_acc = Uint256::ONE;
        while mag > max_c {
            let (q, r) = mag
                .checked_div_rem(ten)
                .unwrap_or((Uint256::ZERO, Uint256::ZERO));
            rem_acc = if !r.is_zero() {
                if rem_acc.is_zero() {
                    r
                } else {
                    r.checked_mul(ten)
                        .and_then(|v| v.checked_add(Uint256::ONE))
                        .unwrap_or(r)
                }
            } else if !rem_acc.is_zero() {
                Uint256::ONE
            } else {
                Uint256::ZERO
            };
            div_acc = ten;
            mag = q;
            exp10 += 1;
        }
        let sign_pol = if is_neg {
            DecimalSign::Negative
        } else {
            DecimalSign::Positive
        };
        let (rounded, st) = round_quotient_with_remainder(mag, rem_acc, div_acc, sign_pol, mode);
        let mut r_mag = rounded.magnitude();
        if r_mag > max_c {
            r_mag = r_mag.checked_div_rem(ten).map_or(Uint256::ZERO, |(q, _)| q);
            exp10 += 1;
        }
        let billion = Uint256::from_u64(1_000_000_000);
        while r_mag >= billion {
            let (q, r) = r_mag
                .checked_div_rem(billion)
                .unwrap_or((Uint256::ZERO, Uint256::ONE));
            if r.is_zero() {
                r_mag = q;
                exp10 += 9;
            } else {
                break;
            }
        }
        while r_mag >= ten {
            let (q, r) = r_mag
                .checked_div_rem(ten)
                .unwrap_or((Uint256::ZERO, Uint256::ONE));
            if r.is_zero() {
                r_mag = q;
                exp10 += 1;
            } else {
                break;
            }
        }
        if exp10 + Self::EXP_BIAS < 0 {
            return (
                Self((sign_bit | (398_u64 << 53)).to_ne_bytes()),
                SizeErrorStatus::Exact,
            );
        }
        if exp10 + Self::EXP_BIAS > 767 {
            return (Self([0; 8]), SizeErrorStatus::Overflowed);
        }
        let biased = u64::try_from(exp10 + Self::EXP_BIAS).unwrap_or(398);
        let coeff = r_mag
            .to_u128()
            .and_then(|v| u64::try_from(v).ok())
            .unwrap_or(Self::MAX_COEFF);
        let bits = if (coeff >> 53) == 0 {
            sign_bit | (biased << 53) | coeff
        } else {
            sign_bit | (0b11_u64 << 61) | (biased << 51) | (coeff & ((1_u64 << 51) - 1))
        };
        (Self(bits.to_ne_bytes()), st)
    }

    /// Parses a decimal or scientific literal into `Decimal64Bid` using `mode`.
    ///
    /// # Arguments
    ///
    /// * `text` - Decimal or scientific literal text.
    /// * `mode` - Rounding mode when $> 16$ digits are supplied.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if `text` is syntactically invalid.
    pub fn parse_str(text: &str, mode: RoundingMode) -> Result<(Self, SizeErrorStatus)> {
        let (d128, st1) = Decimal128Bid::parse_str(text, mode)?;
        let (d64, st2) = d128
            .to_decimal64(mode)
            .unwrap_or((Self([0; 8]), SizeErrorStatus::Overflowed));
        Ok((d64, if st1.is_error() { st1 } else { st2 }))
    }

    /// Formats `self` using `%G` rules (`16` significant digits).
    ///
    /// # Arguments
    ///
    /// * `min_exp_digits` - Minimum exponent digits (`1` or `2`).
    /// * `dec_char` - Decimal separator byte (`b'.'` or `b','`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if `self` is non-finite.
    pub fn format_general(self, min_exp_digits: usize, dec_char: u8) -> Result<Vec<u8>> {
        let (is_neg, exp10, coeff) = self.unpack_parts()?;
        if coeff == 0 {
            return Ok(b"0".to_vec());
        }
        Ok(render_bid_decimal(
            is_neg,
            exp10,
            &coeff.to_string(),
            16,
            min_exp_digits,
            dec_char,
        ))
    }
}

/// Formats an IEEE 754 `f32` (`COMP-1`) using C `%G` general scientific/fixed conventions.
///
/// # Arguments
///
/// * `val` - Source `f32` value.
/// * `sig_digits` - Significant digits (`8` for `GnuCOBOL`, `10` for `gcobol` / ISO).
/// * `min_exp_digits` - Minimum exponent digits (`1` for `GnuCOBOL`, `2` for `gcobol` / ISO).
/// * `dec_char` - Decimal point byte (`b'.'` or `b','`).
#[must_use]
pub fn format_f32_general(
    val: f32,
    sig_digits: usize,
    min_exp_digits: usize,
    dec_char: u8,
) -> Vec<u8> {
    if !val.is_finite() {
        return val.to_string().into_bytes();
    }
    let prec = sig_digits.clamp(1, 24) - 1;
    let sci = if sig_digits > 8 {
        format!("{:.prec$e}", f64::from(val))
    } else {
        format!("{val:.prec$e}")
    };
    format_rust_sci_to_general(&sci, min_exp_digits, dec_char)
}

/// Formats an IEEE 754 `f64` (`COMP-2`) using C `%G` general scientific/fixed conventions.
///
/// # Arguments
///
/// * `val` - Source `f64` value.
/// * `sig_digits` - Significant digits (`16` for `GnuCOBOL`, `18` for `gcobol` / ISO).
/// * `min_exp_digits` - Minimum exponent digits (`1` for `GnuCOBOL`, `2` for `gcobol` / ISO).
/// * `dec_char` - Decimal point byte (`b'.'` or `b','`).
#[must_use]
pub fn format_f64_general(
    val: f64,
    sig_digits: usize,
    min_exp_digits: usize,
    dec_char: u8,
) -> Vec<u8> {
    if !val.is_finite() {
        return val.to_string().into_bytes();
    }
    let prec = sig_digits.clamp(1, 24) - 1;
    let sci = format!("{val:.prec$e}");
    format_rust_sci_to_general(&sci, min_exp_digits, dec_char)
}

/// Formats an IEEE 754 float in IBM Enterprise COBOL external floating-point style (`" .15000000E 01"`).
///
/// # Arguments
///
/// * `val` - Source `f64` value.
/// * `sig_digits` - Fraction digit count (`8` for `COMP-1`, `17` for `COMP-2`).
/// * `dec_char` - Decimal point byte (`b'.'` or `b','`).
#[must_use]
pub fn format_f64_ibm_hfp(val: f64, sig_digits: usize, dec_char: u8) -> Vec<u8> {
    let width = sig_digits.clamp(1, 24);
    let is_neg = val < 0.0;
    let mut out = Vec::with_capacity(width + 6);
    out.push(if is_neg { b'-' } else { b' ' });
    out.push(dec_char);
    if val == 0.0 || !val.is_finite() {
        out.extend(core::iter::repeat_n(b'0', width));
        out.extend_from_slice(b"E 00");
        return out;
    }
    let prec = width - 1;
    let sci = format!("{val:.prec$e}");
    let (_, digits, exp10) = extract_rust_sci_parts(&sci);
    for i in 0..width {
        out.push(digits.get(i).copied().unwrap_or(b'0'));
    }
    let ibm_exp = exp10 + 1;
    out.push(b'E');
    out.push(if ibm_exp < 0 { b'-' } else { b' ' });
    let abs_e = ibm_exp.unsigned_abs();
    out.extend_from_slice(format!("{abs_e:02}").as_bytes());
    out
}

/// Converts Rust's `"{val:.prec$e}"` output into `%G` general fixed/scientific bytes.
///
/// # Arguments
///
/// * `sci` - Rust lowercase scientific string (`"[-]d.ddde[-]exp"`).
/// * `min_exp_digits` - Minimum exponent digits (`1` or `2`).
/// * `dec_char` - Decimal separator byte.
#[must_use]
pub(super) fn format_rust_sci_to_general(
    sci: &str,
    min_exp_digits: usize,
    dec_char: u8,
) -> Vec<u8> {
    let (is_neg, digits, exp10) = extract_rust_sci_parts(sci);
    if digits.iter().all(|&b| b == b'0') {
        return if is_neg {
            b"-0".to_vec()
        } else {
            b"0".to_vec()
        };
    }
    render_general_from_sci_digits(is_neg, &digits, exp10, min_exp_digits, dec_char)
}
