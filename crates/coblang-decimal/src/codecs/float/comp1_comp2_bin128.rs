//! Cohesive `comp1_comp2_bin128` submodule for `float`.

use super::scientific_fmt::{
    parse_scientific_parts, render_general_from_sci_digits, round_decimal_digits_even,
    u256_bit_len, u256_shl, u256_shr_round_sticky,
};
use super::{BigPos, Decimal64Bid, DiscardedBitsSticky, FloatBinary128};
use crate::fixed_decimal::FixedDecimal;
use crate::rounding::{RoundingMode, SizeErrorStatus, round_quotient_with_remainder};
use crate::wide_int::{DecimalSign, SignedInt256, Uint256};
use coblang_common::{CoblangError, Result};
use core::cmp::Ordering;

/// Narrows an IEEE 754 `binary64` (`f64`) value to `binary32` (`f32`) using round-to-nearest-even.
///
/// # Arguments
///
/// * `val` - Source `f64` floating-point value.
#[must_use]
pub const fn narrow_f64_to_f32(val: f64) -> f32 {
    let bits = val.to_bits();
    let [_, _, _, _, b4, b5, b6, b7] = bits.to_le_bytes();
    let hi32 = u32::from_le_bytes([b4, b5, b6, b7]);
    let sign32 = hi32 & 0x8000_0000;
    let exp64 = (hi32 >> 20) & 0x7FF;
    let frac64 = bits & 0x000F_FFFF_FFFF_FFFF;

    if exp64 == 0x7FF {
        if frac64 == 0 {
            return f32::from_bits(sign32 | 0x7F80_0000);
        }
        let [p0, p1, p2, p3, ..] = (frac64 >> 29).to_le_bytes();
        let payload = u32::from_le_bytes([p0, p1, p2, p3]) & 0x007F_FFFF;
        return f32::from_bits(sign32 | 0x7FC0_0000 | payload);
    }
    if exp64 > 1150 {
        return f32::from_bits(sign32 | 0x7F80_0000);
    }
    if exp64 < 873 {
        return f32::from_bits(sign32);
    }

    let sig53 = (1_u64 << 52) | frac64;
    let (shift, exp_base) = if exp64 >= 897 {
        (29_u32, (exp64 - 897) << 23)
    } else {
        (29_u32 + (897 - exp64), 0_u32)
    };
    let q64 = sig53 >> shift;
    let rem = sig53 & ((1_u64 << shift) - 1);
    let half = 1_u64 << (shift - 1);
    let round_up = if rem > half || (rem == half && (q64 & 1) == 1) {
        1_u64
    } else {
        0_u64
    };
    let [r0, r1, r2, r3, ..] = (q64 + round_up).to_le_bytes();
    let rounded = u32::from_le_bytes([r0, r1, r2, r3]);
    f32::from_bits(sign32 | (exp_base + rounded))
}

/// Encodes a [`FixedDecimal`] into 4-byte native-endian IEEE 754 `COMP-1` (`f32`).
///
/// # Arguments
///
/// * `val` - Source [`FixedDecimal`].
#[must_use]
pub fn encode_comp1_ne(val: &FixedDecimal) -> [u8; 4] {
    narrow_f64_to_f32(val.to_f64()).to_ne_bytes()
}

/// Decodes 4-byte native-endian IEEE 754 `COMP-1` (`f32`) into a [`FixedDecimal`].
///
/// # Arguments
///
/// * `bytes` - 4-byte `COMP-1` storage.
/// * `target_scale` - Destination fractional scale (`-76..=76`).
/// * `mode` - Rounding mode.
///
/// # Errors
///
/// Returns [`CoblangError::DecimalDomain`] if the float is `NaN`/`Inf` or `target_scale` is invalid.
pub fn decode_comp1_ne(
    bytes: [u8; 4],
    target_scale: i16,
    mode: RoundingMode,
) -> Result<(FixedDecimal, SizeErrorStatus)> {
    let f = f64::from(f32::from_ne_bytes(bytes));
    FixedDecimal::from_f64(f, target_scale, mode)
}

/// Encodes a [`FixedDecimal`] into 8-byte native-endian IEEE 754 `COMP-2` (`f64`).
///
/// # Arguments
///
/// * `val` - Source [`FixedDecimal`].
#[must_use]
pub fn encode_comp2_ne(val: &FixedDecimal) -> [u8; 8] {
    val.to_f64().to_ne_bytes()
}

/// Decodes 8-byte native-endian IEEE 754 `COMP-2` (`f64`) into a [`FixedDecimal`].
///
/// # Arguments
///
/// * `bytes` - 8-byte `COMP-2` storage.
/// * `target_scale` - Destination fractional scale (`-76..=76`).
/// * `mode` - Rounding mode.
///
/// # Errors
///
/// Returns [`CoblangError::DecimalDomain`] if the float is `NaN`/`Inf` or `target_scale` is invalid.
pub fn decode_comp2_ne(
    bytes: [u8; 8],
    target_scale: i16,
    mode: RoundingMode,
) -> Result<(FixedDecimal, SizeErrorStatus)> {
    let f = f64::from_ne_bytes(bytes);
    FixedDecimal::from_f64(f, target_scale, mode)
}

impl DiscardedBitsSticky {
    /// Classifies a boolean remainder/sticky predicate into [`DiscardedBitsSticky`].
    ///
    /// # Arguments
    ///
    /// * `has_nonzero` - `true` when discarded low-order bits were non-zero.
    #[must_use]
    pub(super) const fn from_nonzero(has_nonzero: bool) -> Self {
        if has_nonzero {
            Self::HasNonZeroBits
        } else {
            Self::Clean
        }
    }

    /// Returns `true` when at least one discarded bit was non-zero.
    #[must_use]
    pub(super) const fn is_nonzero(self) -> bool {
        matches!(self, Self::HasNonZeroBits)
    }
}

impl FloatBinary128 {
    /// IEEE 754 binary128 exponent bias (`16383`).
    pub(super) const EXP_BIAS: i32 = 16_383;

    /// Wraps raw native-endian 16-byte `binary128` storage.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Native-endian 16-byte IEEE binary128 value.
    #[must_use]
    pub const fn from_ne_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// Returns the raw native-endian 16-byte `binary128` representation.
    #[must_use]
    pub const fn to_ne_bytes(self) -> [u8; 16] {
        self.0
    }

    /// Encodes a finite `f64` losslessly into IEEE 754 `binary128`.
    ///
    /// # Arguments
    ///
    /// * `val` - Finite IEEE 754 `f64`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if `!val.is_finite()`.
    pub fn from_f64(val: f64) -> Result<Self> {
        if !val.is_finite() {
            return Err(CoblangError::DecimalDomain {
                operation: coblang_common::DecimalOpKind::FloatBinaryCodec,
                message: format!("non-finite f64 `{val}`"),
            });
        }
        let bits64 = val.to_bits();
        let sign = u128::from(bits64 >> 63);
        let exp64 = ((bits64 >> 52) & 0x7FF) as i32;
        let frac64 = u128::from(bits64 & 0x000F_FFFF_FFFF_FFFF);

        if exp64 == 0 && frac64 == 0 {
            return Ok(Self((sign << 127).to_ne_bytes()));
        }

        let (exp128, frac128) = if exp64 == 0 {
            // Normalize subnormal f64 into normal binary128!
            let lz = frac64.leading_zeros().cast_signed() - (128 - 52);
            let shifted = (frac64 << (lz + 1)) & ((1_u128 << 52) - 1);
            let unbiased = -1022 - (lz + 1);
            let biased = u128::try_from(unbiased + Self::EXP_BIAS).unwrap_or(0);
            (biased, shifted << (112 - 52))
        } else {
            let unbiased = exp64 - 1023;
            let biased = u128::try_from(unbiased + Self::EXP_BIAS).unwrap_or(0);
            (biased, frac64 << (112 - 52))
        };

        let bits128 = (sign << 127) | (exp128 << 112) | frac128;
        Ok(Self(bits128.to_ne_bytes()))
    }

    /// Decodes `self` into an IEEE 754 `f64` using round-to-nearest-even.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if `self` encodes `NaN` or `Infinity`.
    pub fn to_f64(self) -> Result<f64> {
        self.to_f64_with_rounding(RoundingMode::NearestEven)
    }

    /// Decodes `self` into an IEEE 754 `f64` under `mode` (`NearestEven` vs `Truncation` toward zero).
    ///
    /// # Arguments
    ///
    /// * `mode` - Rounding mode applied to the discarded 60 significand bits.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if `self` encodes `NaN` or `Infinity`.
    pub fn to_f64_with_rounding(self, mode: RoundingMode) -> Result<f64> {
        let bits128 = u128::from_ne_bytes(self.0);
        let sign_u64 = u64::from((bits128 >> 127) != 0) << 63;
        let exp128 = ((bits128 >> 112) & 0x7FFF) as i32;
        let frac128 = bits128 & ((1_u128 << 112) - 1);

        if exp128 == 0x7FFF {
            return Err(CoblangError::DecimalDomain {
                operation: coblang_common::DecimalOpKind::FloatBinaryCodec,
                message: String::from("non-finite binary128 value"),
            });
        }
        if exp128 == 0 && frac128 == 0 {
            return Ok(f64::from_bits(sign_u64));
        }

        let (unbiased, sig113) = if exp128 == 0 {
            let lz = (frac128.leading_zeros().cast_signed()) - 15;
            (1 - Self::EXP_BIAS - lz, frac128 << lz)
        } else {
            (exp128 - Self::EXP_BIAS, (1_u128 << 112) | frac128)
        };
        let exp64 = unbiased + 1023;
        if exp64 >= 0x7FF {
            return Ok(f64::from_bits(sign_u64 | (0x7FF_u64 << 52)));
        }
        if exp64 <= 0 {
            let shr = 60 + (1 - exp64);
            if shr >= 114 {
                return Ok(f64::from_bits(sign_u64));
            }
            let shr_u32 = u32::try_from(shr).unwrap_or(113);
            let mut q = u64::try_from(sig113 >> shr_u32).unwrap_or(0);
            if mode != RoundingMode::Truncation {
                let rem = sig113 & ((1_u128 << shr_u32) - 1);
                let half = 1_u128 << (shr_u32 - 1);
                if rem > half || (rem == half && (q & 1) != 0) {
                    q += 1;
                }
            }
            return Ok(f64::from_bits(sign_u64 | q));
        }

        let mut q53 = u64::try_from(sig113 >> 60).unwrap_or(0);
        if mode != RoundingMode::Truncation {
            let rem60 = u64::try_from(sig113 & ((1_u128 << 60) - 1)).unwrap_or(0);
            let half60 = 1_u64 << 59;
            if rem60 > half60 || (rem60 == half60 && (q53 & 1) != 0) {
                q53 += 1;
            }
        }
        let (exp_u64, frac52) = if (q53 >> 53) != 0 {
            (u64::try_from(exp64 + 1).unwrap_or(0x7FF), 0_u64)
        } else {
            (u64::try_from(exp64).unwrap_or(0), q53 & ((1_u64 << 52) - 1))
        };
        if exp_u64 >= 0x7FF {
            return Ok(f64::from_bits(sign_u64 | (0x7FF_u64 << 52)));
        }
        Ok(f64::from_bits(sign_u64 | (exp_u64 << 52) | frac52))
    }

    /// Returns `true` when `self` is finite (biased exponent `< 0x7FFF`).
    #[must_use]
    pub const fn is_finite(self) -> bool {
        let bits = u128::from_ne_bytes(self.0);
        ((bits >> 112) & 0x7FFF) != 0x7FFF
    }

    /// Returns `+0.0` in IEEE 754 `binary128`.
    pub const ZERO: Self = Self([0; 16]);

    /// Negates the sign bit of `self`.
    #[must_use]
    pub const fn negated(self) -> Self {
        let bits = u128::from_ne_bytes(self.0) ^ (1_u128 << 127);
        Self(bits.to_ne_bytes())
    }

    /// Unpacks finite `self` into `(is_neg, exp2_unbiased_at_lsb, significand_113)`.
    #[must_use]
    pub(super) const fn unpack_finite(self) -> Option<(bool, i32, u128)> {
        let bits = u128::from_ne_bytes(self.0);
        let is_neg = (bits >> 127) != 0;
        let exp_raw = ((bits >> 112) & 0x7FFF) as i32;
        let frac = bits & ((1_u128 << 112) - 1);
        if exp_raw == 0x7FFF {
            return None;
        }
        if exp_raw == 0 && frac == 0 {
            return Some((is_neg, 0, 0));
        }
        if exp_raw == 0 {
            let shift = (frac.leading_zeros().cast_signed()) - 15;
            let norm_sig = frac << shift;
            let exp2 = (1 - Self::EXP_BIAS - 112) - shift;
            Some((is_neg, exp2, norm_sig))
        } else {
            let sig = (1_u128 << 112) | frac;
            let exp2 = exp_raw - Self::EXP_BIAS - 112;
            Some((is_neg, exp2, sig))
        }
    }

    /// Packs `(is_neg, exp2_at_lsb, mag, sticky)` into IEEE 754 `binary128` using round-to-nearest-even.
    ///
    /// # Arguments
    ///
    /// * `is_neg` - Sign bit (`true` for negative).
    /// * `exp2` - Unbiased binary exponent of bit 0 of `mag`.
    /// * `mag` - Non-zero 256-bit unsigned significand.
    /// * `extra_sticky` - Sticky classification for bits discarded below bit 0 of `mag`.
    #[must_use]
    pub(super) fn pack_rounded(
        is_neg: bool,
        mut exp2: i32,
        mut mag: Uint256,
        mut extra_sticky: DiscardedBitsSticky,
    ) -> (Self, SizeErrorStatus) {
        let sign_mask = if is_neg { 1_u128 << 127 } else { 0 };
        let bit_len = u256_bit_len(mag);
        if bit_len > 113 {
            let drop = bit_len - 113;
            let (q, round_bit, low_sticky) = u256_shr_round_sticky(mag, drop);
            let odd = (q.to_u128().unwrap_or(0) & 1) != 0;
            mag = q;
            exp2 += i32::from(drop);
            if round_bit && (low_sticky || extra_sticky.is_nonzero() || odd) {
                mag = mag.checked_add(Uint256::ONE).unwrap_or(mag);
                if u256_bit_len(mag) > 113 {
                    let (q2, _, _) = u256_shr_round_sticky(mag, 1);
                    mag = q2;
                    exp2 += 1;
                }
            }
            extra_sticky = DiscardedBitsSticky::Clean;
        } else if bit_len < 113 {
            let boost = 113 - bit_len;
            mag = u256_shl(mag, boost);
            exp2 -= i32::from(boost);
        }
        _ = extra_sticky;
        let unbiased_top = exp2 + 112;
        let biased = unbiased_top + Self::EXP_BIAS;
        if biased >= 0x7FFF {
            let inf = sign_mask | (0x7FFF_u128 << 112);
            return (Self(inf.to_ne_bytes()), SizeErrorStatus::Overflowed);
        }
        let sig128 = mag.to_u128().unwrap_or(0);
        if biased <= 0 {
            let sub_shift = 1 - biased;
            if sub_shift >= 114 {
                return (Self(sign_mask.to_ne_bytes()), SizeErrorStatus::Exact);
            }
            let shift_u8 = u8::try_from(sub_shift).unwrap_or(114);
            let (sub_q, r_bit, s_bit) =
                u256_shr_round_sticky(Uint256::from_u128(sig128), u16::from(shift_u8));
            let mut sub128 = sub_q.to_u128().unwrap_or(0);
            if r_bit && (s_bit || (sub128 & 1) != 0) {
                sub128 += 1;
            }
            let bits = if (sub128 >> 112) != 0 {
                sign_mask | (1_u128 << 112) | (sub128 & ((1_u128 << 112) - 1))
            } else {
                sign_mask | sub128
            };
            return (Self(bits.to_ne_bytes()), SizeErrorStatus::Exact);
        }
        let exp_u128 = u128::try_from(biased).unwrap_or(0);
        let bits = sign_mask | (exp_u128 << 112) | (sig128 & ((1_u128 << 112) - 1));
        (Self(bits.to_ne_bytes()), SizeErrorStatus::Exact)
    }

    /// Parses a decimal or scientific literal (`"123.45"`, `"-9.99E+4927"`, `"1,5E2"`) into IEEE 754 `binary128`.
    ///
    /// # Arguments
    ///
    /// * `text` - Decimal or scientific literal text.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if `text` is syntactically invalid or overflows `binary128`.
    pub fn parse_str(text: &str) -> Result<Self> {
        let (is_neg, digits, exp10) =
            parse_scientific_parts(text, coblang_common::DecimalOpKind::FloatBinaryCodec)?;
        let sign_mask = if is_neg { 1_u128 << 127 } else { 0 };
        if digits.is_empty() {
            return Ok(Self(sign_mask.to_ne_bytes()));
        }
        if exp10 > 4960 {
            return Err(CoblangError::DecimalDomain {
                operation: coblang_common::DecimalOpKind::FloatBinaryCodec,
                message: format!("exponent {exp10} overflows binary128"),
            });
        }
        if exp10 < -5050 {
            return Ok(Self(sign_mask.to_ne_bytes()));
        }
        let mut num = BigPos::from_decimal_digits(&digits);
        let (top256, exp2, sticky) = if exp10 >= 0 {
            let pow5 = u32::try_from(exp10).unwrap_or(0);
            num.mul_pow5(pow5);
            let (m, s_drop, st) = num.extract_top_u256(128);
            (m, exp10 + i32::from(s_drop), st)
        } else {
            let k = u32::try_from(-exp10).unwrap_or(0);
            let mut den = BigPos::from_u128(1);
            den.mul_pow5(k);
            let n_bits = num.bit_len();
            let d_bits = den.bit_len();
            let target_bits = d_bits.saturating_add(116);
            let shl = target_bits.saturating_sub(n_bits);
            num.shl_bits(shl);
            let (q, rem_nz) = BigPos::div_quotient_u256(&num, &den);
            let exp2_q = exp10 - i32::try_from(shl).unwrap_or(0);
            (q, exp2_q, rem_nz)
        };
        let (res, st) = Self::pack_rounded(
            is_neg,
            exp2,
            top256,
            DiscardedBitsSticky::from_nonzero(sticky),
        );
        if st.is_error() {
            return Err(CoblangError::DecimalDomain {
                operation: coblang_common::DecimalOpKind::FloatBinaryCodec,
                message: String::from("value overflows IEEE binary128"),
            });
        }
        Ok(res)
    }

    /// Converts an exact [`FixedDecimal`] into IEEE 754 `binary128` at full 113-bit precision.
    ///
    /// # Arguments
    ///
    /// * `val` - Source [`FixedDecimal`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if `val` overflows `binary128`.
    pub fn from_fixed_decimal(val: &FixedDecimal) -> Result<Self> {
        Self::parse_str(&val.to_string())
    }

    /// Converts `self` into a [`FixedDecimal`] at `target_scale` (`-76..=76`) using `mode`.
    ///
    /// # Arguments
    ///
    /// * `target_scale` - Destination fractional digit scale (`-76..=76`).
    /// * `mode` - ISO COBOL [`RoundingMode`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if `self` is non-finite or `target_scale` is invalid.
    pub fn to_fixed_decimal(
        self,
        target_scale: i16,
        mode: RoundingMode,
    ) -> Result<(FixedDecimal, SizeErrorStatus)> {
        let Some((is_neg, exp2, sig)) = self.unpack_finite() else {
            return Err(CoblangError::DecimalDomain {
                operation: coblang_common::DecimalOpKind::FloatBinaryCodec,
                message: String::from("non-finite binary128 value"),
            });
        };
        if sig == 0 {
            return FixedDecimal::try_new(SignedInt256::ZERO, target_scale)
                .map(|d| (d, SizeErrorStatus::Exact));
        }
        let (digits, sci_exp) = Self::rounded_sci_digits(exp2, sig, 37);
        let exp10 = sci_exp - i32::try_from(digits.len().saturating_sub(1)).unwrap_or(0);
        let mut mag = Uint256::ZERO;
        let ten = Uint256::from_u64(10);
        for &d in &digits {
            mag = mag
                .checked_mul(ten)
                .and_then(|v| v.checked_add(Uint256::from_u64(u64::from(d - b'0'))))
                .unwrap_or(mag);
        }
        let sign = if is_neg {
            DecimalSign::Negative
        } else {
            DecimalSign::Positive
        };
        let shift10 = exp10 + i32::from(target_scale);
        _ = exp2;
        if shift10 >= 0 {
            let Some(scaled_mag) = u8::try_from(shift10)
                .ok()
                .and_then(|pow_u8| Uint256::pow10(pow_u8).ok())
                .and_then(|factor| mag.checked_mul(factor))
            else {
                return Ok((FixedDecimal::ZERO, SizeErrorStatus::Overflowed));
            };
            return FixedDecimal::try_new(SignedInt256::from_parts(scaled_mag, sign), target_scale)
                .map(|d| (d, SizeErrorStatus::Exact));
        }
        let drop = (-shift10).cast_unsigned();
        if drop > 77 {
            let (_, st) =
                round_quotient_with_remainder(Uint256::ZERO, Uint256::ONE, ten, sign, mode);
            return FixedDecimal::try_new(SignedInt256::ZERO, target_scale).map(|d| (d, st));
        }
        let div = Uint256::pow10(u8::try_from(drop).unwrap_or(1)).unwrap_or(Uint256::ONE);
        let (q_mag, r_mag) = mag
            .checked_div_rem(div)
            .unwrap_or((Uint256::ZERO, Uint256::ZERO));
        let (rounded, st) = round_quotient_with_remainder(q_mag, r_mag, div, sign, mode);
        FixedDecimal::try_new(rounded, target_scale).map(|d| (d, st))
    }

    /// IEEE 754 `binary128` addition (`self + rhs`) with round-to-nearest-even and overflow status.
    ///
    /// # Arguments
    ///
    /// * `rhs` - Addend.
    #[must_use]
    pub fn checked_add(self, rhs: Self) -> (Self, SizeErrorStatus) {
        let (Some((la_neg, la_e, la_s)), Some((rb_neg, rb_e, rb_s))) =
            (self.unpack_finite(), rhs.unpack_finite())
        else {
            return (Self::ZERO, SizeErrorStatus::Overflowed);
        };
        if la_s == 0 {
            return (rhs, SizeErrorStatus::Exact);
        }
        if rb_s == 0 {
            return (self, SizeErrorStatus::Exact);
        }
        let (big_neg, big_exp, big_sig, small_neg, small_exp, small_sig) =
            if la_e > rb_e || (la_e == rb_e && la_s >= rb_s) {
                (la_neg, la_e, la_s, rb_neg, rb_e, rb_s)
            } else {
                (rb_neg, rb_e, rb_s, la_neg, la_e, la_s)
            };
        let diff = (big_exp - small_exp).cast_unsigned();
        let guard = 3_u16;
        let hi_shifted = u256_shl(Uint256::from_u128(big_sig), guard);
        let (lo_aligned, sticky) = if diff > 120 {
            (Uint256::ZERO, true)
        } else {
            let lo_g = u256_shl(Uint256::from_u128(small_sig), guard);
            let sh = u16::try_from(diff).unwrap_or(120);
            let (q, r_b, s_b) = u256_shr_round_sticky(lo_g, sh);
            (q, r_b || s_b)
        };
        if big_neg == small_neg {
            let sum = hi_shifted.checked_add(lo_aligned).unwrap_or(hi_shifted);
            Self::pack_rounded(
                big_neg,
                big_exp - i32::from(guard),
                sum,
                DiscardedBitsSticky::from_nonzero(sticky),
            )
        } else {
            let mut sub = hi_shifted.checked_sub(lo_aligned).unwrap_or(Uint256::ZERO);
            if sticky {
                sub = sub.checked_sub(Uint256::ONE).unwrap_or(sub);
            }
            if sub.is_zero() {
                return (Self::ZERO, SizeErrorStatus::Exact);
            }
            Self::pack_rounded(
                big_neg,
                big_exp - i32::from(guard),
                sub,
                DiscardedBitsSticky::from_nonzero(sticky),
            )
        }
    }

    /// IEEE 754 `binary128` subtraction (`self - rhs`).
    ///
    /// # Arguments
    ///
    /// * `rhs` - Subtrahend.
    #[must_use]
    pub fn checked_sub(self, rhs: Self) -> (Self, SizeErrorStatus) {
        self.checked_add(rhs.negated())
    }

    /// IEEE 754 `binary128` multiplication (`self * rhs`).
    ///
    /// # Arguments
    ///
    /// * `rhs` - Multiplier.
    #[must_use]
    pub fn checked_mul(self, rhs: Self) -> (Self, SizeErrorStatus) {
        let (Some((la_neg, la_e, la_s)), Some((rb_neg, rb_e, rb_s))) =
            (self.unpack_finite(), rhs.unpack_finite())
        else {
            return (Self::ZERO, SizeErrorStatus::Overflowed);
        };
        let is_neg = la_neg ^ rb_neg;
        if la_s == 0 || rb_s == 0 {
            let sign_mask = if is_neg { 1_u128 << 127 } else { 0 };
            return (Self(sign_mask.to_ne_bytes()), SizeErrorStatus::Exact);
        }
        let prod = Uint256::from_u128(la_s)
            .checked_mul(Uint256::from_u128(rb_s))
            .unwrap_or(Uint256::MAX);
        Self::pack_rounded(is_neg, la_e + rb_e, prod, DiscardedBitsSticky::Clean)
    }

    /// IEEE 754 `binary128` division (`self / rhs`).
    ///
    /// # Arguments
    ///
    /// * `rhs` - Divisor.
    #[must_use]
    pub fn checked_div(self, rhs: Self) -> (Self, SizeErrorStatus) {
        let (Some((la_neg, la_e, la_s)), Some((rb_neg, rb_e, rb_s))) =
            (self.unpack_finite(), rhs.unpack_finite())
        else {
            return (Self::ZERO, SizeErrorStatus::Overflowed);
        };
        if rb_s == 0 {
            return (Self::ZERO, SizeErrorStatus::DivisionByZero);
        }
        let is_neg = la_neg ^ rb_neg;
        if la_s == 0 {
            let sign_mask = if is_neg { 1_u128 << 127 } else { 0 };
            return (Self(sign_mask.to_ne_bytes()), SizeErrorStatus::Exact);
        }
        let num = u256_shl(Uint256::from_u128(la_s), 115);
        let den = Uint256::from_u128(rb_s);
        let (q, rem) = num
            .checked_div_rem(den)
            .unwrap_or((Uint256::ZERO, Uint256::ZERO));
        Self::pack_rounded(
            is_neg,
            la_e - rb_e - 115,
            q,
            DiscardedBitsSticky::from_nonzero(!rem.is_zero()),
        )
    }

    /// Compares two finite `FloatBinary128` values (`-0.0 == +0.0`).
    ///
    /// # Arguments
    ///
    /// * `rhs` - Right-hand `FloatBinary128`.
    #[must_use]
    pub fn cmp_numeric(self, rhs: Self) -> Ordering {
        let (Some((la_neg, la_e, la_s)), Some((rb_neg, rb_e, rb_s))) =
            (self.unpack_finite(), rhs.unpack_finite())
        else {
            return Ordering::Equal;
        };
        if la_s == 0 && rb_s == 0 {
            return Ordering::Equal;
        }
        if la_s == 0 {
            return if rb_neg {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
        if rb_s == 0 {
            return if la_neg {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        match (la_neg, rb_neg) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => (la_e, la_s).cmp(&(rb_e, rb_s)),
            (true, true) => (rb_e, rb_s).cmp(&(la_e, la_s)),
        }
    }

    /// Formats `self` using C `%G` style (`sig_digits` significant digits, `min_exp_digits` minimum exponent digits).
    ///
    /// # Arguments
    ///
    /// * `sig_digits` - Number of significant decimal digits (e.g. `37` for `FLOAT-EXTENDED`).
    /// * `min_exp_digits` - Minimum exponent digits (`2` for ISO/`gcobol`, `1` for `GnuCOBOL`).
    /// * `dec_char` - Decimal separator byte (`b'.'` or `b','`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if `self` is non-finite.
    pub fn format_general(
        self,
        sig_digits: usize,
        min_exp_digits: usize,
        dec_char: u8,
    ) -> Result<Vec<u8>> {
        let Some((is_neg, exp2, sig)) = self.unpack_finite() else {
            return Err(CoblangError::DecimalDomain {
                operation: coblang_common::DecimalOpKind::FloatBinaryCodec,
                message: String::from("non-finite binary128 value"),
            });
        };
        if sig == 0 {
            return Ok(if is_neg {
                b"-0".to_vec()
            } else {
                b"0".to_vec()
            });
        }
        let prec = sig_digits.clamp(1, 45);
        let (rounded_digs, final_exp10) = Self::rounded_sci_digits(exp2, sig, prec);
        Ok(render_general_from_sci_digits(
            is_neg,
            &rounded_digs,
            final_exp10,
            min_exp_digits,
            dec_char,
        ))
    }

    /// Converts an unpacked non-zero binary128 `(exp2, sig)` into `prec` rounded ASCII digits and base-10 exponent.
    ///
    /// # Arguments
    ///
    /// * `exp2` - Unbiased binary exponent (`sig * 2^exp2`).
    /// * `sig` - Non-zero 113-bit significand.
    /// * `prec` - Target significant decimal digit count (`1..=45`).
    #[must_use]
    pub(super) fn rounded_sci_digits(exp2: i32, sig: u128, prec: usize) -> (Vec<u8>, i32) {
        let (raw_digits, sci_exp10) = if exp2 >= 0 {
            let mut bp = BigPos::from_u128(sig);
            bp.shl_bits(exp2.cast_unsigned());
            let digs = bp.to_decimal_ascii();
            let e10 = i32::try_from(digs.len().saturating_sub(1)).unwrap_or(0);
            (digs, e10)
        } else {
            let m = (-exp2).cast_unsigned();
            let mut bp = BigPos::from_u128(sig);
            bp.mul_pow5(m);
            let digs = bp.to_decimal_ascii();
            let e10 = i32::try_from(digs.len().saturating_sub(1)).unwrap_or(0) - m.cast_signed();
            (digs, e10)
        };
        round_decimal_digits_even(&raw_digits, sci_exp10, prec)
    }
}

impl Decimal64Bid {
    /// IEEE 754-2008 `decimal64` exponent bias (`398`).
    pub(super) const EXP_BIAS: i32 = 398;

    /// Maximum 16-digit BID64 coefficient ($10^{16} - 1$).
    pub(super) const MAX_COEFF: u64 = 9_999_999_999_999_999;

    /// Wraps raw native-endian 8-byte BID64 storage.
    ///
    /// # Arguments
    ///
    /// * `bytes` - 8-byte native-endian BID64 representation.
    #[must_use]
    pub const fn from_ne_bytes(bytes: [u8; 8]) -> Self {
        Self(bytes)
    }

    /// Returns raw native-endian 8-byte BID64 storage.
    #[must_use]
    pub const fn to_ne_bytes(self) -> [u8; 8] {
        self.0
    }

    /// Encodes a [`FixedDecimal`] into IEEE 754-2008 `decimal64` BID64 (rounding to 16 significant digits if needed).
    ///
    /// # Arguments
    ///
    /// * `val` - Source [`FixedDecimal`].
    /// * `mode` - Rounding mode when `val` has $> 16$ significant digits.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if the biased exponent overflows `0..=767`.
    pub fn from_fixed_decimal(val: &FixedDecimal, mode: RoundingMode) -> Result<Self> {
        if val.is_zero() {
            let biased = u64::try_from(Self::EXP_BIAS - i32::from(val.scale())).unwrap_or(398);
            return Ok(Self((biased << 53).to_ne_bytes()));
        }

        let mut cur = *val;
        while cur.mantissa().magnitude() > Uint256::from_u64(Self::MAX_COEFF) {
            let next_scale = cur.scale().saturating_sub(1);
            let (r, _) = cur.rescale(next_scale, mode)?;
            cur = r;
        }

        let coeff = cur
            .mantissa()
            .magnitude()
            .to_u128()
            .and_then(|v| u64::try_from(v).ok())
            .unwrap_or(Self::MAX_COEFF);
        let biased_i32 = Self::EXP_BIAS - i32::from(cur.scale());
        let exp = u64::try_from(biased_i32).unwrap_or(0);
        let sign_bit = if cur.is_negative() { 1_u64 << 63 } else { 0 };
        let bits = if (coeff >> 53) == 0 {
            sign_bit | (exp << 53) | coeff
        } else {
            sign_bit | (0b11_u64 << 61) | (exp << 51) | (coeff & ((1_u64 << 51) - 1))
        };
        Ok(Self(bits.to_ne_bytes()))
    }

    /// Decodes `self` into an exact [`FixedDecimal`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if `self` encodes `NaN`/`Infinity` or scale exceeds `76`.
    pub fn to_fixed_decimal(self) -> Result<FixedDecimal> {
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
        let [s0, s1, ..] = (Self::EXP_BIAS - biased_exp).to_le_bytes();
        let scale = i16::from_le_bytes([s0, s1]);
        let sign = if is_neg {
            DecimalSign::Negative
        } else {
            DecimalSign::Positive
        };
        FixedDecimal::try_new(
            SignedInt256::from_parts(Uint256::from_u64(coeff), sign),
            scale,
        )
    }
}
