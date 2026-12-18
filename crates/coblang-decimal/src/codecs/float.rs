//! `COMP-1` (`f32`), `COMP-2` (`f64`), `FLOAT-EXTENDED` (`binary128`), and `FLOAT-DECIMAL-16/34` (`BID`/`DPD`) codecs.

use core::cmp::Ordering;

use coblang_common::{CoblangError, Result};

use crate::fixed_decimal::FixedDecimal;
use crate::rounding::{RoundingMode, SizeErrorStatus, round_quotient_with_remainder};
use crate::wide_int::{DecimalSign, SignedInt256, Uint256};

/// Encodes a [`FixedDecimal`] into 4-byte native-endian IEEE 754 `COMP-1` (`f32`).
///
/// # Arguments
///
/// * `val` - Source [`FixedDecimal`].
#[must_use]
pub fn encode_comp1_ne(val: &FixedDecimal) -> [u8; 4] {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "COMP-1 explicitly converts f64 approximation to IEEE 754 binary32."
    )]
    let f = val.to_f64() as f32;
    f.to_ne_bytes()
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

/// Pure-Rust IEEE 754 quadruple-precision (`binary128` / `FLOAT-EXTENDED`) 16-byte representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FloatBinary128([u8; 16]);

/// Tracks whether bits shifted off below bit `0` of an intermediate `binary128` significand were non-zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiscardedBitsSticky {
    /// All discarded bits below bit `0` were zero.
    Clean,
    /// At least one discarded bit below bit `0` was non-zero.
    HasNonZeroBits,
}

impl DiscardedBitsSticky {
    /// Classifies a boolean remainder/sticky predicate into [`DiscardedBitsSticky`].
    ///
    /// # Arguments
    ///
    /// * `has_nonzero` - `true` when discarded low-order bits were non-zero.
    #[must_use]
    const fn from_nonzero(has_nonzero: bool) -> Self {
        if has_nonzero {
            Self::HasNonZeroBits
        } else {
            Self::Clean
        }
    }

    /// Returns `true` when at least one discarded bit was non-zero.
    #[must_use]
    const fn is_nonzero(self) -> bool {
        matches!(self, Self::HasNonZeroBits)
    }
}

impl FloatBinary128 {
    /// IEEE 754 binary128 exponent bias (`16383`).
    const EXP_BIAS: i32 = 16_383;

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
    const fn unpack_finite(self) -> Option<(bool, i32, u128)> {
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
    fn pack_rounded(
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
    fn rounded_sci_digits(exp2: i32, sig: u128, prec: usize) -> (Vec<u8>, i32) {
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

/// IEEE 754-2008 64-bit Decimal Floating-Point (`FLOAT-DECIMAL-16` / `decimal64` BID64).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Decimal64Bid([u8; 8]);

impl Decimal64Bid {
    /// IEEE 754-2008 `decimal64` exponent bias (`398`).
    const EXP_BIAS: i32 = 398;

    /// Maximum 16-digit BID64 coefficient ($10^{16} - 1$).
    const MAX_COEFF: u64 = 9_999_999_999_999_999;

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
        #[expect(
            clippy::cast_possible_truncation,
            reason = "398 - (0..=1023) lies in -625..=398, fitting in i16."
        )]
        let scale = (Self::EXP_BIAS - biased_exp) as i16;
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

/// IEEE 754-2008 128-bit Decimal Floating-Point (`FLOAT-DECIMAL-34` / `decimal128` BID128).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Decimal128Bid([u8; 16]);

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
        #[expect(
            clippy::cast_possible_truncation,
            reason = "6176 - (0..=16383) lies in -10207..=6176, fitting in i16."
        )]
        let scale = (Self::EXP_BIAS - biased_exp) as i16;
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
fn format_rust_sci_to_general(sci: &str, min_exp_digits: usize, dec_char: u8) -> Vec<u8> {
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

/// Splits Rust's `"{val:.prec$e}"` string into `(is_neg, ascii_digits, sci_exp10)`.
///
/// # Arguments
///
/// * `sci` - Rust lowercase `'e'` scientific string.
#[must_use]
fn extract_rust_sci_parts(sci: &str) -> (bool, Vec<u8>, i32) {
    let (is_neg, body) = sci
        .strip_prefix('-')
        .map_or((false, sci), |rest| (true, rest));
    let (mant_s, exp_s) = body.split_once('e').unwrap_or((body, "0"));
    let digits: Vec<u8> = mant_s.bytes().filter(u8::is_ascii_digit).collect();
    let exp10 = exp_s.parse::<i32>().unwrap_or(0);
    (is_neg, digits, exp10)
}

/// Renders an unpacked decimal float `(is_neg, exp10, coeff_str)` under ISO (`%G`) or `GnuCOBOL` quantum formatting.
///
/// # Arguments
///
/// * `is_neg` - Sign flag.
/// * `exp10` - Unbiased decimal exponent of `coeff_str`.
/// * `coeff_str` - Non-zero ASCII coefficient string.
/// * `max_prec` - Precision ceiling (`16` for `Decimal64`, `34` for `Decimal128`).
/// * `min_exp_digits` - `2` for ISO/`gcobol`, `1` for `GnuCOBOL`.
/// * `dec_char` - Decimal point byte (`b'.'` or `b','`).
#[must_use]
fn render_bid_decimal(
    is_neg: bool,
    mut exp10: i32,
    coeff_str: &str,
    max_prec: usize,
    min_exp_digits: usize,
    dec_char: u8,
) -> Vec<u8> {
    let mut digs = coeff_str.as_bytes();
    while digs.len() > 1 && digs.last() == Some(&b'0') {
        digs = digs.get(..digs.len() - 1).unwrap_or(b"0");
        exp10 += 1;
    }
    if min_exp_digits >= 2 {
        let sci_exp10 = exp10 + i32::try_from(digs.len().saturating_sub(1)).unwrap_or(0);
        return render_general_from_sci_digits(is_neg, digs, sci_exp10, min_exp_digits, dec_char);
    }
    let mut out = Vec::with_capacity(max_prec + 10);
    if is_neg {
        out.push(b'-');
    }
    let dlen = digs.len();
    if exp10 == 0 {
        out.extend_from_slice(digs);
    } else if exp10 > 0 && dlen.saturating_add(exp10.cast_unsigned() as usize) <= max_prec {
        out.extend_from_slice(digs);
        out.extend(core::iter::repeat_n(b'0', exp10.cast_unsigned() as usize));
    } else if exp10 < 0 && ((-exp10).cast_unsigned() as usize) < dlen {
        let frac = (-exp10).cast_unsigned() as usize;
        let split = dlen - frac;
        out.extend_from_slice(digs.get(..split).unwrap_or(&[]));
        out.push(dec_char);
        out.extend_from_slice(digs.get(split..).unwrap_or(&[]));
    } else if exp10 < 0 && ((-exp10).cast_unsigned() as usize) <= dlen + 5 {
        let total_frac = (-exp10).cast_unsigned() as usize;
        out.push(b'0');
        out.push(dec_char);
        out.extend(core::iter::repeat_n(b'0', total_frac - dlen));
        out.extend_from_slice(digs);
    } else {
        out.extend_from_slice(digs);
        out.push(b'E');
        out.extend_from_slice(exp10.to_string().as_bytes());
    }
    out
}

/// Renders `(is_neg, digits, sci_exp10)` according to C99 `%G` rules (`-4 <= exp10 < P` fixed, else `E±`).
///
/// # Arguments
///
/// * `is_neg` - Sign flag.
/// * `digits` - Significant ASCII digits (`d_0 d_1 ... d_{P-1}`).
/// * `sci_exp10` - Scientific exponent of `d_0 . d_1 ...`.
/// * `min_exp_digits` - Minimum exponent width (`1` or `2`).
/// * `dec_char` - Decimal separator byte (`b'.'` or `b','`).
#[must_use]
fn render_general_from_sci_digits(
    is_neg: bool,
    digits: &[u8],
    sci_exp10: i32,
    min_exp_digits: usize,
    dec_char: u8,
) -> Vec<u8> {
    let mut trimmed_len = digits.len();
    while trimmed_len > 1 && digits.get(trimmed_len - 1) == Some(&b'0') {
        trimmed_len -= 1;
    }
    let sig = digits.get(..trimmed_len).unwrap_or(b"0");
    let p_i32 = i32::try_from(digits.len().max(1)).unwrap_or(1);
    let sci_upper = if min_exp_digits >= 2 { 6 } else { p_i32 };
    let mut out = Vec::with_capacity(sig.len() + 10);
    if is_neg {
        out.push(b'-');
    }
    if (-4..sci_upper).contains(&sci_exp10) {
        if sci_exp10 < 0 {
            out.push(b'0');
            out.push(dec_char);
            let zeros = (-sci_exp10 - 1).cast_unsigned() as usize;
            out.extend(core::iter::repeat_n(b'0', zeros));
            out.extend_from_slice(sig);
        } else {
            let int_count = (sci_exp10 + 1).cast_unsigned() as usize;
            if int_count >= sig.len() {
                out.extend_from_slice(sig);
                out.extend(core::iter::repeat_n(b'0', int_count - sig.len()));
            } else {
                out.extend_from_slice(sig.get(..int_count).unwrap_or(&[]));
                out.push(dec_char);
                out.extend_from_slice(sig.get(int_count..).unwrap_or(&[]));
            }
        }
    } else {
        out.push(sig.first().copied().unwrap_or(b'0'));
        if sig.len() > 1 {
            out.push(dec_char);
            out.extend_from_slice(sig.get(1..).unwrap_or(&[]));
        }
        out.push(b'E');
        out.push(if sci_exp10 < 0 { b'-' } else { b'+' });
        let abs_e = sci_exp10.unsigned_abs();
        if min_exp_digits >= 2 || (sig.len() == 1 && sci_exp10 < 0) {
            out.extend_from_slice(format!("{abs_e:02}").as_bytes());
        } else {
            out.extend_from_slice(abs_e.to_string().as_bytes());
        }
    }
    out
}

/// Rounds an exact ASCII digit slice `raw` (`d_0 . d_1 ... * 10^sci_exp10`) half-to-even to `prec` digits.
///
/// # Arguments
///
/// * `raw` - Exact non-empty ASCII decimal digits (`'1'..'9'` first).
/// * `sci_exp10` - Scientific base-10 exponent of `raw[0]`.
/// * `prec` - Target significant digit count (`>= 1`).
#[must_use]
fn round_decimal_digits_even(raw: &[u8], sci_exp10: i32, prec: usize) -> (Vec<u8>, i32) {
    if raw.len() <= prec {
        let mut padded = raw.to_vec();
        padded.resize(prec, b'0');
        return (padded, sci_exp10);
    }
    let mut kept = raw.get(..prec).unwrap_or(&[]).to_vec();
    let guard = raw.get(prec).copied().unwrap_or(b'0');
    let rest_nz = raw
        .get(prec + 1..)
        .is_some_and(|tail| tail.iter().any(|&b| b != b'0'));
    let last_odd = kept.last().is_some_and(|&b| (b - b'0') % 2 == 1);
    let round_up = guard > b'5' || (guard == b'5' && (rest_nz || last_odd));
    if !round_up {
        return (kept, sci_exp10);
    }
    let mut carry = true;
    for slot in kept.iter_mut().rev() {
        if *slot < b'9' {
            *slot += 1;
            carry = false;
            break;
        }
        *slot = b'0';
    }
    if carry {
        let mut carried = Vec::with_capacity(prec);
        carried.push(b'1');
        carried.resize(prec, b'0');
        (carried, sci_exp10 + 1)
    } else {
        (kept, sci_exp10)
    }
}

/// Parses a COBOL numeric or scientific literal into `(is_neg, significant_digits, exp10_at_lsb)`.
///
/// # Arguments
///
/// * `text` - Input decimal/scientific string (supports `.` or `,` decimal point and `E`/`e` exponent).
/// * `op` - Operation name for [`CoblangError::DecimalDomain`].
///
/// # Errors
///
/// Returns `CoblangError::DecimalDomain` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn parse_scientific_parts(
    text: &str,
    op: coblang_common::DecimalOpKind,
) -> Result<(bool, Vec<u8>, i32)> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(CoblangError::DecimalDomain {
            operation: op,
            message: String::from("empty floating-point literal"),
        });
    }
    let (is_neg, rest) = trimmed.strip_prefix('-').map_or_else(
        || {
            trimmed
                .strip_prefix('+')
                .map_or((false, trimmed), |s| (false, s))
        },
        |s| (true, s),
    );
    let (mant_part, exp_part) = rest.find(['E', 'e']).map_or((rest, None), |idx| {
        (
            rest.get(..idx).unwrap_or(""),
            Some(rest.get(idx + 1..).unwrap_or("")),
        )
    });
    let exp_val = match exp_part {
        Some(es) => es
            .trim()
            .parse::<i32>()
            .map_err(|_err| CoblangError::DecimalDomain {
                operation: op,
                message: format!("invalid scientific exponent in `{text}`"),
            })?,
        None => 0,
    };
    let mut digits = Vec::with_capacity(mant_part.len());
    let mut seen_dot = false;
    let mut frac_digits = 0_i32;
    let mut any_digit = false;
    for b in mant_part.bytes() {
        if b.is_ascii_digit() {
            any_digit = true;
            if seen_dot {
                frac_digits += 1;
            }
            if !(digits.is_empty() && b == b'0') {
                digits.push(b);
            }
        } else if (b == b'.' || b == b',') && !seen_dot {
            seen_dot = true;
        } else {
            return Err(CoblangError::DecimalDomain {
                operation: op,
                message: format!("invalid character in floating-point literal `{text}`"),
            });
        }
    }
    if !any_digit {
        return Err(CoblangError::DecimalDomain {
            operation: op,
            message: format!("floating-point literal `{text}` contains no digits"),
        });
    }
    Ok((is_neg, digits, exp_val - frac_digits))
}

/// Bit-length (`0..=256`) of a `Uint256`.
///
/// # Arguments
///
/// * `v` - Unsigned 256-bit integer.
#[must_use]
fn u256_bit_len(v: Uint256) -> u16 {
    let [l0, l1, l2, l3] = v.limbs();
    let hi = (u128::from(l3) << 64) | u128::from(l2);
    let lo = (u128::from(l1) << 64) | u128::from(l0);
    let total = if hi != 0 {
        256 - hi.leading_zeros()
    } else {
        128 - lo.leading_zeros()
    };
    u16::try_from(total).unwrap_or(0)
}

/// Shifts `v` left by `shift` bits (`0..=255`).
///
/// # Arguments
///
/// * `v` - Unsigned 256-bit integer.
/// * `shift` - Bit count (`<= 255`).
#[must_use]
fn u256_shl(v: Uint256, shift: u16) -> Uint256 {
    let shift = shift.min(255);
    if shift == 0 {
        return v;
    }
    let src = v.limbs();
    let word_shift = usize::from(shift / 64);
    let bit_shift = u32::from(shift % 64);
    let mut dst = [0_u64; 4];
    for (i, out_slot) in dst.iter_mut().enumerate() {
        if i >= word_shift {
            let base = src.get(i - word_shift).copied().unwrap_or(0);
            let lo = base << bit_shift;
            let hi = if bit_shift > 0 && i > word_shift {
                src.get(i - word_shift - 1).copied().unwrap_or(0) >> (64 - bit_shift)
            } else {
                0
            };
            *out_slot = lo | hi;
        }
    }
    Uint256::from_limbs(dst)
}

/// Shifts `v` right by `shift` bits (`1..=255`), returning `(quotient, round_bit, low_sticky)`.
///
/// # Arguments
///
/// * `v` - Unsigned 256-bit integer.
/// * `shift` - Right shift count (`1..=255`).
#[must_use]
fn u256_shr_round_sticky(v: Uint256, shift: u16) -> (Uint256, bool, bool) {
    let shift = shift.min(255);
    if shift == 0 {
        return (v, false, false);
    }
    let src = v.limbs();
    let r_pos = shift - 1;
    let r_word = usize::from(r_pos / 64);
    let r_limb = src.get(r_word).copied().unwrap_or(0);
    let r_bit = ((r_limb >> (r_pos % 64)) & 1) != 0;
    let mut sticky = src
        .get(..r_word)
        .is_some_and(|low| low.iter().any(|&w| w != 0));
    let low_mask_bits = r_pos % 64;
    if low_mask_bits > 0 && (r_limb & ((1_u64 << low_mask_bits) - 1)) != 0 {
        sticky = true;
    }
    let word_shift = usize::from(shift / 64);
    let bit_shift = u32::from(shift % 64);
    let mut dst = [0_u64; 4];
    for (i, out_slot) in dst.iter_mut().enumerate() {
        let lo = src.get(i + word_shift).map_or(0, |&w| w >> bit_shift);
        let hi = if bit_shift > 0 {
            src.get(i + word_shift + 1)
                .map_or(0, |&w| w << (64 - bit_shift))
        } else {
            0
        };
        *out_slot = lo | hi;
    }
    (Uint256::from_limbs(dst), r_bit, sticky)
}

/// Arbitrary-precision unsigned integer (`2^{32}`-radix little-endian limbs) for exact `binary128` decimal conversion.
struct BigPos {
    /// Little-endian base-$2^{32}$ limbs (no trailing zero limbs).
    limbs: Vec<u32>,
}

impl BigPos {
    /// Constructs [`BigPos`] from a `u128`.
    ///
    /// # Arguments
    ///
    /// * `val` - Initial unsigned value.
    #[must_use]
    fn from_u128(val: u128) -> Self {
        let mut limbs = vec![
            u32::try_from(val & 0xFFFF_FFFF).unwrap_or(0),
            u32::try_from((val >> 32) & 0xFFFF_FFFF).unwrap_or(0),
            u32::try_from((val >> 64) & 0xFFFF_FFFF).unwrap_or(0),
            u32::try_from((val >> 96) & 0xFFFF_FFFF).unwrap_or(0),
        ];
        Self::trim(&mut limbs);
        Self { limbs }
    }

    /// Parses ASCII digits `'0'..'9'` into [`BigPos`].
    ///
    /// # Arguments
    ///
    /// * `digits` - ASCII digits slice.
    #[must_use]
    fn from_decimal_digits(digits: &[u8]) -> Self {
        let mut out = Self { limbs: Vec::new() };
        for chunk in digits.chunks(9) {
            let mut val = 0_u32;
            let mut mul = 1_u32;
            for &b in chunk {
                val = val * 10 + u32::from(b - b'0');
                mul *= 10;
            }
            out.mul_add_u32(mul, val);
        }
        out
    }

    /// Removes trailing zero limbs.
    ///
    /// # Arguments
    ///
    /// * `limbs` - Mutable limb vector.
    fn trim(limbs: &mut Vec<u32>) {
        while limbs.last() == Some(&0) {
            let _ignored = limbs.pop();
        }
    }

    /// Computes `self = self * mul + add`.
    ///
    /// # Arguments
    ///
    /// * `mul` - Unsigned 32-bit multiplier.
    /// * `add` - Unsigned 32-bit addend.
    fn mul_add_u32(&mut self, mul: u32, add: u32) {
        let mut carry = u64::from(add);
        let m = u64::from(mul);
        for slot in &mut self.limbs {
            let prod = u64::from(*slot) * m + carry;
            *slot = u32::try_from(prod & 0xFFFF_FFFF).unwrap_or(0);
            carry = prod >> 32;
        }
        if carry != 0 {
            self.limbs.push(u32::try_from(carry).unwrap_or(u32::MAX));
        }
        Self::trim(&mut self.limbs);
    }

    /// Multiplies `self` by $5^{\text{exp5}}$.
    ///
    /// # Arguments
    ///
    /// * `exp5` - Power of 5 exponent.
    fn mul_pow5(&mut self, mut exp5: u32) {
        while exp5 >= 13 {
            self.mul_add_u32(1_220_703_125, 0);
            exp5 -= 13;
        }
        if exp5 > 0 {
            self.mul_add_u32(5_u32.pow(exp5), 0);
        }
    }

    /// Bit-length of `self`.
    #[must_use]
    fn bit_len(&self) -> u32 {
        let top_idx = self.limbs.len().saturating_sub(1);
        let top = self.limbs.get(top_idx).copied().unwrap_or(1);
        let words = u32::try_from(top_idx).unwrap_or(0);
        words * 32 + (32 - top.leading_zeros())
    }

    /// Shifts `self` left by `bits` bits.
    ///
    /// # Arguments
    ///
    /// * `bits` - Bit shift count.
    fn shl_bits(&mut self, bits: u32) {
        if bits == 0 {
            return;
        }
        let word_shift = (bits / 32) as usize;
        let bit_shift = bits % 32;
        if bit_shift > 0 {
            let mut carry = 0_u32;
            for slot in &mut self.limbs {
                let next_carry = *slot >> (32 - bit_shift);
                *slot = (*slot << bit_shift) | carry;
                carry = next_carry;
            }
            if carry != 0 {
                self.limbs.push(carry);
            }
        }
        if word_shift > 0 {
            let mut shifted = vec![0_u32; word_shift];
            shifted.extend_from_slice(&self.limbs);
            Self::trim(&mut shifted);
            self.limbs = shifted;
        }
    }

    /// Extracts the top `keep_bits` (`<= 256`) into `(Uint256, dropped_bits, any_dropped_nonzero)`.
    ///
    /// # Arguments
    ///
    /// * `keep_bits` - Number of most-significant bits to retain (`<= 256`).
    #[must_use]
    fn extract_top_u256(&self, keep_bits: u32) -> (Uint256, u16, bool) {
        let total = self.bit_len();
        if total <= keep_bits {
            return (self.to_low_u256(), 0, false);
        }
        let drop = total - keep_bits;
        let word_drop = (drop / 32) as usize;
        let bit_drop = drop % 32;
        let sticky = self
            .limbs
            .get(..word_drop)
            .is_some_and(|s| s.iter().any(|&w| w != 0))
            || (bit_drop > 0
                && self
                    .limbs
                    .get(word_drop)
                    .is_some_and(|&w| (w & ((1_u32 << bit_drop) - 1)) != 0));
        let mut acc = [0_u64; 4];
        let extract_w32 = |idx: usize| -> u32 {
            let lo = self.limbs.get(word_drop + idx).copied().unwrap_or(0);
            if bit_drop == 0 {
                lo
            } else {
                let hi = self.limbs.get(word_drop + idx + 1).copied().unwrap_or(0);
                (lo >> bit_drop) | (hi << (32 - bit_drop))
            }
        };
        for (pair_idx, slot) in acc.iter_mut().enumerate() {
            let lo32 = u64::from(extract_w32(pair_idx * 2));
            let hi32 = u64::from(extract_w32(pair_idx * 2 + 1));
            *slot = lo32 | (hi32 << 32);
        }
        (
            Uint256::from_limbs(acc),
            u16::try_from(drop).unwrap_or(u16::MAX),
            sticky,
        )
    }

    /// Converts the low 256 bits of `self` into `Uint256`.
    #[must_use]
    fn to_low_u256(&self) -> Uint256 {
        let mut acc = [0_u64; 4];
        for (pair_idx, slot) in acc.iter_mut().enumerate() {
            let lo32 = u64::from(self.limbs.get(pair_idx * 2).copied().unwrap_or(0));
            let hi32 = u64::from(self.limbs.get(pair_idx * 2 + 1).copied().unwrap_or(0));
            *slot = lo32 | (hi32 << 32);
        }
        Uint256::from_limbs(acc)
    }

    /// Compares `self` with `rhs`.
    ///
    /// # Arguments
    ///
    /// * `rhs` - Right-hand [`BigPos`].
    #[must_use]
    fn cmp_big(&self, rhs: &Self) -> Ordering {
        match self.limbs.len().cmp(&rhs.limbs.len()) {
            Ordering::Equal => {
                for (&a, &b) in self.limbs.iter().rev().zip(rhs.limbs.iter().rev()) {
                    if a != b {
                        return a.cmp(&b);
                    }
                }
                Ordering::Equal
            }
            ord => ord,
        }
    }

    /// Subtracts `rhs` from `self` in place (`self >= rhs`).
    ///
    /// # Arguments
    ///
    /// * `rhs` - Subtrahend (`<= self`).
    fn sub_assign_big(&mut self, rhs: &Self) {
        let mut borrow = 0_u64;
        for (i, slot) in self.limbs.iter_mut().enumerate() {
            let r = u64::from(rhs.limbs.get(i).copied().unwrap_or(0)) + borrow;
            let s = u64::from(*slot);
            if s < r {
                *slot = u32::try_from((s + (1_u64 << 32)) - r).unwrap_or(0);
                borrow = 1;
            } else {
                *slot = u32::try_from(s - r).unwrap_or(0);
                borrow = 0;
            }
        }
        Self::trim(&mut self.limbs);
    }

    /// Computes `(floor(num / den), rem != 0)` when the quotient fits in `Uint256`.
    ///
    /// # Arguments
    ///
    /// * `num` - Numerator.
    /// * `den` - Non-zero denominator.
    #[must_use]
    fn div_quotient_u256(num: &Self, den: &Self) -> (Uint256, bool) {
        let n_bits = num.bit_len();
        let d_bits = den.bit_len();
        let max_shift = n_bits.saturating_sub(d_bits).min(255);
        let mut rem = Self {
            limbs: num.limbs.clone(),
        };
        let mut q = Uint256::ZERO;
        let mut bit = max_shift;
        loop {
            let mut shifted_den = Self {
                limbs: den.limbs.clone(),
            };
            shifted_den.shl_bits(bit);
            if rem.cmp_big(&shifted_den) != Ordering::Less {
                rem.sub_assign_big(&shifted_den);
                q = q
                    .checked_add(u256_shl(Uint256::ONE, u16::try_from(bit).unwrap_or(0)))
                    .unwrap_or(q);
            }
            if bit == 0 {
                break;
            }
            bit -= 1;
        }
        (q, !rem.limbs.is_empty())
    }

    /// Converts non-zero `self` into exact big-endian ASCII decimal digits `'0'..'9'`.
    #[must_use]
    fn to_decimal_ascii(&self) -> Vec<u8> {
        let mut work = self.limbs.clone();
        let mut groups = Vec::new();
        while !work.is_empty() {
            let mut rem = 0_u64;
            for slot in work.iter_mut().rev() {
                let cur = (rem << 32) | u64::from(*slot);
                *slot = u32::try_from(cur / 1_000_000_000).unwrap_or(0);
                rem = cur % 1_000_000_000;
            }
            Self::trim(&mut work);
            groups.push(u32::try_from(rem).unwrap_or(0));
        }
        let mut out = Vec::with_capacity(groups.len() * 9);
        let (&top, rest) = groups.split_last().unwrap_or((&0, &[]));
        out.extend_from_slice(top.to_string().as_bytes());
        for &g in rest.iter().rev() {
            out.extend_from_slice(format!("{g:09}").as_bytes());
        }
        out
    }
}

/// Splits a single BCD digit (`0..=9`) into its four `u16` bits `(b3, b2, b1, b0)`.
///
/// # Arguments
///
/// * `digit` - Decimal digit (`0..=9`).
#[must_use]
const fn bcd_bits(digit: u8) -> (u16, u16, u16, u16) {
    (
        (digit >> 3) as u16,
        ((digit >> 2) & 1) as u16,
        ((digit >> 1) & 1) as u16,
        (digit & 1) as u16,
    )
}

/// Packs three decimal digits `(d2, d1, d0)` (`0..=9`) into an IEEE 754-2008 10-bit Densely Packed Decimal (DPD) declet.
///
/// # Arguments
///
/// * `digits` - High-to-low decimal digits `[d2, d1, d0]`, each in `0..=9`.
///
/// # Errors
///
/// Returns [`CoblangError::DecimalDomain`] if any digit exceeds `9`.
pub fn pack_dpd_declet(digits: [u8; 3]) -> Result<u16> {
    let [d2, d1, d0] = digits;
    if d2 > 9 || d1 > 9 || d0 > 9 {
        return Err(CoblangError::DecimalDomain {
            operation: coblang_common::DecimalOpKind::FloatDecimalCodec,
            message: format!("DPD digit out of 0..=9: [{d2}, {d1}, {d0}]"),
        });
    }
    let (d2_b3, d2_b2, d2_b1, d2_b0) = bcd_bits(d2);
    let (d1_b3, d1_b2, d1_b1, d1_b0) = bcd_bits(d1);
    let (d0_b3, d0_b2, d0_b1, d0_b0) = bcd_bits(d0);
    let low3_flag = 1_u16 << 3;
    let declet = match (d2_b3, d1_b3, d0_b3) {
        (0, 0, 0) => {
            (d2_b2 << 9)
                | (d2_b1 << 8)
                | (d2_b0 << 7)
                | (d1_b2 << 6)
                | (d1_b1 << 5)
                | (d1_b0 << 4)
                | (d0_b2 << 2)
                | (d0_b1 << 1)
                | d0_b0
        }
        (0, 0, 1) => {
            (d2_b2 << 9)
                | (d2_b1 << 8)
                | (d2_b0 << 7)
                | (d1_b2 << 6)
                | (d1_b1 << 5)
                | (d1_b0 << 4)
                | low3_flag
                | d0_b0
        }
        (0, 1, 0) => {
            (d2_b2 << 9)
                | (d2_b1 << 8)
                | (d2_b0 << 7)
                | (d0_b2 << 6)
                | (d0_b1 << 5)
                | (d1_b0 << 4)
                | low3_flag
                | 0b010
                | d0_b0
        }
        (1, 0, 0) => {
            (d0_b2 << 9)
                | (d0_b1 << 8)
                | (d2_b0 << 7)
                | (d1_b2 << 6)
                | (d1_b1 << 5)
                | (d1_b0 << 4)
                | low3_flag
                | 0b100
                | d0_b0
        }
        (0, 1, 1) => {
            (d2_b2 << 9)
                | (d2_b1 << 8)
                | (d2_b0 << 7)
                | (1 << 6)
                | (d1_b0 << 4)
                | low3_flag
                | 0b110
                | d0_b0
        }
        (1, 0, 1) => {
            (d1_b2 << 9)
                | (d1_b1 << 8)
                | (d2_b0 << 7)
                | (1 << 5)
                | (d1_b0 << 4)
                | low3_flag
                | 0b110
                | d0_b0
        }
        (1, 1, 0) => {
            (d0_b2 << 9) | (d0_b1 << 8) | (d2_b0 << 7) | (d1_b0 << 4) | low3_flag | 0b110 | d0_b0
        }
        _ => (d2_b0 << 7) | (0b11 << 5) | (d1_b0 << 4) | low3_flag | 0b110 | d0_b0,
    };
    Ok(declet)
}

/// Unpacks a 10-bit IEEE 754-2008 Densely Packed Decimal (DPD) declet (`0..=0x3FF`) into `[d2, d1, d0]`.
///
/// # Arguments
///
/// * `declet` - 10-bit DPD declet (`<= 0x3FF`).
///
/// # Errors
///
/// Returns [`CoblangError::DecimalDomain`] if `declet > 0x3FF`.
pub fn unpack_dpd_declet(declet: u16) -> Result<[u8; 3]> {
    if declet > 0x03FF {
        return Err(CoblangError::DecimalDomain {
            operation: coblang_common::DecimalOpKind::FloatDecimalCodec,
            message: format!("DPD declet 0x{declet:04X} exceeds 10 bits"),
        });
    }
    let (b9, b8, b7, b6, b5, b4, b3, b2, b1, b0) = (
        ((declet >> 9) & 1) as u8,
        ((declet >> 8) & 1) as u8,
        ((declet >> 7) & 1) as u8,
        ((declet >> 6) & 1) as u8,
        ((declet >> 5) & 1) as u8,
        ((declet >> 4) & 1) as u8,
        ((declet >> 3) & 1) as u8,
        ((declet >> 2) & 1) as u8,
        ((declet >> 1) & 1) as u8,
        (declet & 1) as u8,
    );

    if b3 == 0 {
        return Ok([
            (b9 << 2) | (b8 << 1) | b7,
            (b6 << 2) | (b5 << 1) | b4,
            (b2 << 2) | (b1 << 1) | b0,
        ]);
    }
    match (b2, b1) {
        (0, 0) => Ok([
            (b9 << 2) | (b8 << 1) | b7,
            (b6 << 2) | (b5 << 1) | b4,
            8 | b0,
        ]),
        (0, 1) => Ok([
            (b9 << 2) | (b8 << 1) | b7,
            8 | b4,
            (b6 << 2) | (b5 << 1) | b0,
        ]),
        (1, 0) => Ok([
            8 | b7,
            (b6 << 2) | (b5 << 1) | b4,
            (b9 << 2) | (b8 << 1) | b0,
        ]),
        _ => match (b6, b5) {
            (0, 0) => Ok([8 | b7, 8 | b4, (b9 << 2) | (b8 << 1) | b0]),
            (0, 1) => Ok([8 | b7, (b9 << 2) | (b8 << 1) | b4, 8 | b0]),
            (1, 0) => Ok([(b9 << 2) | (b8 << 1) | b7, 8 | b4, 8 | b0]),
            _ => Ok([8 | b7, 8 | b4, 8 | b0]),
        },
    }
}
