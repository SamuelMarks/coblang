//! Cohesive `scientific_fmt` submodule for `float`.

use super::BigPos;
use crate::wide_int::Uint256;
use coblang_common::{CoblangError, Result};
use core::cmp::Ordering;

/// Splits Rust's `"{val:.prec$e}"` string into `(is_neg, ascii_digits, sci_exp10)`.
///
/// # Arguments
///
/// * `sci` - Rust lowercase `'e'` scientific string.
#[must_use]
pub(super) fn extract_rust_sci_parts(sci: &str) -> (bool, Vec<u8>, i32) {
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
pub(super) fn render_bid_decimal(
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
pub(super) fn render_general_from_sci_digits(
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
pub(super) fn round_decimal_digits_even(raw: &[u8], sci_exp10: i32, prec: usize) -> (Vec<u8>, i32) {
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
pub(super) fn parse_scientific_parts(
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
pub(super) fn u256_bit_len(v: Uint256) -> u16 {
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
pub(super) fn u256_shl(v: Uint256, shift: u16) -> Uint256 {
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
pub(super) fn u256_shr_round_sticky(v: Uint256, shift: u16) -> (Uint256, bool, bool) {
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

impl BigPos {
    /// Constructs [`BigPos`] from a `u128`.
    ///
    /// # Arguments
    ///
    /// * `val` - Initial unsigned value.
    #[must_use]
    pub(super) fn from_u128(val: u128) -> Self {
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
    pub(super) fn from_decimal_digits(digits: &[u8]) -> Self {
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
    pub(super) fn trim(limbs: &mut Vec<u32>) {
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
    pub(super) fn mul_add_u32(&mut self, mul: u32, add: u32) {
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
    pub(super) fn mul_pow5(&mut self, mut exp5: u32) {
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
    pub(super) fn bit_len(&self) -> u32 {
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
    pub(super) fn shl_bits(&mut self, bits: u32) {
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
    pub(super) fn extract_top_u256(&self, keep_bits: u32) -> (Uint256, u16, bool) {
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
    pub(super) fn to_low_u256(&self) -> Uint256 {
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
    pub(super) fn cmp_big(&self, rhs: &Self) -> Ordering {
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
    pub(super) fn sub_assign_big(&mut self, rhs: &Self) {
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
    pub(super) fn div_quotient_u256(num: &Self, den: &Self) -> (Uint256, bool) {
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
    pub(super) fn to_decimal_ascii(&self) -> Vec<u8> {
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
pub(super) const fn bcd_bits(digit: u8) -> (u16, u16, u16, u16) {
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
