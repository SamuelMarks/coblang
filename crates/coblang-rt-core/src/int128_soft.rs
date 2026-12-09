//! Pure-safe, non-recursive 128-bit integer division and remainder algorithms for PE/COFF compiler-rt builtins.
//!
//! Microsoft's Visual C++ runtime libraries (`msvcrt.lib`, `vcruntime.lib`, `ucrt.lib`) do not export
//! LLVM's 128-bit (`ti`) integer division and remainder helper symbols (`__udivti3`, `__umodti3`,
//! `__divti3`, `__modti3`). Implementing these routines purely via 64-bit hardware fast paths and
//! binary shift-subtract steps without `u128` `/` or `%` operators guarantees that LLVM never lowers
//! them into recursive self-calls at any optimization level (`-O0` through `-O3`).

/// Extracts the low 64 bits of a `u128` value without truncation casts or slice indexing.
///
/// # Arguments
///
/// * `val` - Unsigned 128-bit integer whose low 64-bit limb is extracted.
#[must_use]
const fn low_u64_of_u128(val: u128) -> u64 {
    let [b0, b1, b2, b3, b4, b5, b6, b7, ..] = val.to_le_bytes();
    u64::from_le_bytes([b0, b1, b2, b3, b4, b5, b6, b7])
}

/// Reinterprets an unsigned 128-bit two's-complement bit pattern as `i128` without `as` casts.
///
/// # Arguments
///
/// * `bits` - Two's-complement 128-bit unsigned representation.
#[must_use]
const fn u128_bits_to_i128(bits: u128) -> i128 {
    i128::from_ne_bytes(bits.to_ne_bytes())
}

/// Computes unsigned 128-bit `(quotient, remainder)` for `numerator / denominator` without emitting
/// `__udivti3` or `__umodti3` libcalls.
///
/// Returns `(0, 0)` when `denominator == 0` (compiled COBOL programs guard zero divisors prior to
/// division, so this total fallback avoids panics across `extern "C"` FFI boundaries).
///
/// # Arguments
///
/// * `numerator` - Unsigned 128-bit dividend.
/// * `denominator` - Unsigned 128-bit divisor.
#[must_use]
pub const fn udivmod_u128_soft(numerator: u128, denominator: u128) -> (u128, u128) {
    if denominator == 0 {
        return (0, 0);
    }
    if (numerator | denominator) >> 64 == 0 {
        let n64 = low_u64_of_u128(numerator);
        let d64 = low_u64_of_u128(denominator);
        return ((n64 / d64) as u128, (n64 % d64) as u128);
    }
    if numerator < denominator {
        return (0, numerator);
    }

    let mut rem = numerator;
    let mut quot = 0_u128;
    let mut shift = denominator
        .leading_zeros()
        .saturating_sub(numerator.leading_zeros());
    loop {
        let shifted_den = denominator << shift;
        if rem >= shifted_den {
            rem -= shifted_den;
            quot |= 1_u128 << shift;
        }
        if shift == 0 {
            break;
        }
        shift -= 1;
    }
    (quot, rem)
}

/// Computes unsigned 128-bit quotient `numerator / denominator` (`__udivti3` semantics).
///
/// # Arguments
///
/// * `numerator` - Unsigned 128-bit dividend.
/// * `denominator` - Unsigned 128-bit divisor.
#[must_use]
pub const fn udiv_u128_soft(numerator: u128, denominator: u128) -> u128 {
    udivmod_u128_soft(numerator, denominator).0
}

/// Computes unsigned 128-bit remainder `numerator % denominator` (`__umodti3` semantics).
///
/// # Arguments
///
/// * `numerator` - Unsigned 128-bit dividend.
/// * `denominator` - Unsigned 128-bit divisor.
#[must_use]
pub const fn urem_u128_soft(numerator: u128, denominator: u128) -> u128 {
    udivmod_u128_soft(numerator, denominator).1
}

/// Computes signed 128-bit truncating quotient `numerator / denominator` (`__divti3` semantics,
/// wrapping `i128::MIN / -1` to `i128::MIN` in two's-complement without overflow traps).
///
/// # Arguments
///
/// * `numerator` - Signed 128-bit dividend.
/// * `denominator` - Signed 128-bit divisor.
#[must_use]
pub const fn sdiv_i128_soft(numerator: i128, denominator: i128) -> i128 {
    let neg = (numerator < 0) ^ (denominator < 0);
    let q_mag = udivmod_u128_soft(numerator.unsigned_abs(), denominator.unsigned_abs()).0;
    let bits = if neg { q_mag.wrapping_neg() } else { q_mag };
    u128_bits_to_i128(bits)
}

/// Computes signed 128-bit truncating remainder `numerator % denominator` (`__modti3` semantics,
/// where the non-zero remainder carries the sign of `numerator` and `i128::MIN % -1 == 0`).
///
/// # Arguments
///
/// * `numerator` - Signed 128-bit dividend.
/// * `denominator` - Signed 128-bit divisor.
#[must_use]
pub const fn srem_i128_soft(numerator: i128, denominator: i128) -> i128 {
    let r_mag = udivmod_u128_soft(numerator.unsigned_abs(), denominator.unsigned_abs()).1;
    let bits = if numerator < 0 {
        r_mag.wrapping_neg()
    } else {
        r_mag
    };
    u128_bits_to_i128(bits)
}
