//! Cohesive `numval_and_radix` submodule for `strings`.

use super::text_and_collation::standard_compare_valid_level;
use super::{
    CaseSensitivity, CollatingTable, CompareIndicator, CurrencyCasePolicy, ExponentSignPolicy,
    FindStringMode, FindStringSpec,
};
use crate::ec_argument_function;
use coblang_common::Result;
use coblang_decimal::{DecimalSign, FixedDecimal, SignedInt256, Uint256};
use coblang_pic::DecimalPointKind;

/// Evaluates `FUNCTION LOCALE-COMPARE(lhs, rhs, locale)`.
///
/// # Arguments
///
/// * `lhs` - Left operand bytes.
/// * `rhs` - Right operand bytes.
/// * `locale` - Optional locale identifier (`"C"`/`"POSIX"` uses exact bytewise order, else cultural).
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if an explicit `locale` string is empty/whitespace-only.
pub fn str_locale_compare(
    lhs: &[u8],
    rhs: &[u8],
    locale: Option<&str>,
) -> Result<CompareIndicator> {
    let is_posix = if let Some(raw) = locale {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ec_argument_function(
                "LOCALE-COMPARE",
                raw,
                "explicit locale name must not be empty",
            ));
        }
        trimmed.eq_ignore_ascii_case("C") || trimmed.eq_ignore_ascii_case("POSIX")
    } else {
        false
    };
    if is_posix {
        return Ok(standard_compare_valid_level(
            lhs,
            rhs,
            CollatingTable::NativeAscii,
            4,
        ));
    }
    // Cultural multi-pass: primary case-folded, tertiary exact case tie-break.
    let p1 = standard_compare_valid_level(lhs, rhs, CollatingTable::NativeAscii, 1);
    if p1 != CompareIndicator::Equal {
        return Ok(p1);
    }
    Ok(standard_compare_valid_level(
        lhs,
        rhs,
        CollatingTable::NativeAscii,
        3,
    ))
}

/// Evaluates `GnuCOBOL` `FUNCTION STORED-CHAR-LENGTH(bytes)` (length excluding trailing spaces).
///
/// # Arguments
///
/// * `bytes` - Raw alphanumeric byte slice.
#[must_use]
pub fn str_stored_char_length(bytes: &[u8]) -> usize {
    let trailing_spaces = bytes.iter().rev().take_while(|&&b| b == b' ').count();
    bytes.len() - trailing_spaces
}

/// Simultaneous single-pass replacement engine backing `SUBSTITUTE` and `SUBSTITUTE-CASE`.
///
/// # Arguments
///
/// * `fn_name` - Intrinsic name for diagnostics.
/// * `subject` - Input byte slice.
/// * `pairs` - Non-empty `(search, replacement)` pairs.
/// * `case_mode` - [`CaseSensitivity`] mode.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
pub(super) fn substitute_impl(
    fn_name: &'static str,
    subject: &[u8],
    pairs: &[(&[u8], &[u8])],
    case_mode: CaseSensitivity,
) -> Result<Vec<u8>> {
    if pairs.is_empty() {
        return Err(ec_argument_function(
            fn_name,
            "",
            "at least one search/replacement pair is required",
        ));
    }
    for &(pat, _) in pairs {
        if pat.is_empty() {
            return Err(ec_argument_function(
                fn_name,
                "",
                "search pattern in SUBSTITUTE must not be empty",
            ));
        }
    }
    let mut out = Vec::with_capacity(subject.len());
    let mut pos = 0_usize;
    while pos < subject.len() {
        let rem = subject.get(pos..).unwrap_or(&[]);
        let mut matched: Option<(usize, &[u8])> = None;
        for &(pat, rep) in pairs {
            if let Some(prefix) = rem.get(..pat.len())
                && slice_eq_with_case(prefix, pat, case_mode)
            {
                matched = Some((pat.len(), rep));
                break;
            }
        }
        if let Some((adv, rep)) = matched {
            out.extend_from_slice(rep);
            pos += adv;
        } else {
            out.push(subject.get(pos).copied().unwrap_or(0));
            pos += 1;
        }
    }
    Ok(out)
}

/// Executes `FIND-STRING` after arguments have been validated.
///
/// # Arguments
///
/// * `subject` - Haystack bytes.
/// * `pattern` - Non-empty needle bytes.
/// * `spec` - Validated [`FindStringSpec`].
#[must_use]
pub(super) fn find_string_checked(subject: &[u8], pattern: &[u8], spec: FindStringSpec) -> usize {
    let start = spec.after_pos;
    match spec.mode {
        FindStringMode::AnyChar => {
            for idx in start..subject.len() {
                let b = subject.get(idx).copied().unwrap_or(0);
                if pattern
                    .iter()
                    .any(|&p| byte_eq_with_case(b, p, spec.case_mode))
                {
                    return idx + 1;
                }
            }
            0
        }
        FindStringMode::Last | FindStringMode::LastOccurrence(_) => {
            if pattern.len() > subject.len().saturating_sub(start) {
                return 0;
            }
            let target_rev = match spec.mode {
                FindStringMode::LastOccurrence(n) => n,
                _ => 1_usize,
            };
            let mut found = 0_usize;
            let mut cursor = subject.len() - pattern.len();
            loop {
                let win = subject.get(cursor..cursor + pattern.len()).unwrap_or(&[]);
                if slice_eq_with_case(win, pattern, spec.case_mode) {
                    found += 1;
                    if found == target_rev {
                        return cursor + 1;
                    }
                    let Some(next) = cursor.checked_sub(pattern.len()) else {
                        break;
                    };
                    if next < start {
                        break;
                    }
                    cursor = next;
                } else {
                    if cursor == start {
                        break;
                    }
                    cursor -= 1;
                }
            }
            0
        }
        FindStringMode::First | FindStringMode::Occurrence(_) | FindStringMode::AllCount => {
            let target_occ = match spec.mode {
                FindStringMode::First => Some(1_usize),
                FindStringMode::Occurrence(n) => Some(n),
                _ => None,
            };
            let mut count = 0_usize;
            let mut pos = start;
            while pos + pattern.len() <= subject.len() {
                let win = subject.get(pos..pos + pattern.len()).unwrap_or(&[]);
                if slice_eq_with_case(win, pattern, spec.case_mode) {
                    count += 1;
                    if target_occ == Some(count) {
                        return pos + 1;
                    }
                    pos += pattern.len();
                } else {
                    pos += 1;
                }
            }
            if spec.mode == FindStringMode::AllCount {
                count
            } else {
                0
            }
        }
    }
}

/// Folds a single EBCDIC lowercase Latin letter (`'a'..'z'`) to EBCDIC uppercase (`'A'..'Z'`).
///
/// # Arguments
///
/// * `b` - Raw EBCDIC byte.
#[must_use]
pub(super) const fn ebcdic_to_upper(b: u8) -> u8 {
    if (b >= 0x81 && b <= 0x89) || (b >= 0x91 && b <= 0x99) || (b >= 0xA2 && b <= 0xA9) {
        b + 0x40
    } else {
        b
    }
}

/// Compares two equal-length byte slices under `case_mode`.
///
/// # Arguments
///
/// * `a` - First slice.
/// * `b` - Second slice.
/// * `case_mode` - [`CaseSensitivity`] mode.
#[must_use]
pub(super) fn slice_eq_with_case(a: &[u8], b: &[u8], case_mode: CaseSensitivity) -> bool {
    match case_mode {
        CaseSensitivity::Sensitive => a == b,
        CaseSensitivity::Insensitive => a.eq_ignore_ascii_case(b),
        CaseSensitivity::InsensitiveEbcdic => a
            .iter()
            .copied()
            .map(ebcdic_to_upper)
            .eq(b.iter().copied().map(ebcdic_to_upper)),
    }
}

/// Compares two single bytes under `case_mode`.
///
/// # Arguments
///
/// * `a` - First byte.
/// * `b` - Second byte.
/// * `case_mode` - [`CaseSensitivity`] mode.
#[must_use]
pub(super) const fn byte_eq_with_case(a: u8, b: u8, case_mode: CaseSensitivity) -> bool {
    match case_mode {
        CaseSensitivity::Sensitive => a == b,
        CaseSensitivity::Insensitive => a.eq_ignore_ascii_case(&b),
        CaseSensitivity::InsensitiveEbcdic => ebcdic_to_upper(a) == ebcdic_to_upper(b),
    }
}

/// Validates and trims the optional `currency` parameter of `NUMVAL-C` / `TEST-NUMVAL-C`.
///
/// # Arguments
///
/// * `fn_name` - Intrinsic name for diagnostics.
/// * `currency` - Optional raw currency bytes.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
pub(super) fn validate_currency_arg<'a>(
    fn_name: &'static str,
    currency: Option<&'a [u8]>,
) -> Result<&'a [u8]> {
    let Some(raw) = currency else {
        return Ok(b"$");
    };
    let start = raw.iter().take_while(|&&b| b == b' ').count();
    let tail = raw.get(start..).unwrap_or(&[]);
    let end_spaces = tail.iter().rev().take_while(|&&b| b == b' ').count();
    let cs = tail.get(..tail.len() - end_spaces).unwrap_or(&[]);
    if cs.is_empty()
        || cs
            .iter()
            .any(|&b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b',' | b' '))
    {
        return Err(ec_argument_function(
            fn_name,
            String::from_utf8_lossy(raw).into_owned(),
            "currency string must be non-empty and free of digits, signs, separators, and spaces",
        ));
    }
    Ok(cs)
}

/// Scans an ISO COBOL `NUMVAL` string, returning `Ok(FixedDecimal)` or `Err(1_based_error_pos)`.
///
/// # Arguments
///
/// * `input` - Raw input bytes.
/// * `dec_point` - Active [`DecimalPointKind`].
///
/// # Errors
///
/// Returns `Err(usize)` when validation, decoding, or execution fails.
pub(super) fn scan_numval_plain(
    input: &[u8],
    dec_point: DecimalPointKind,
) -> core::result::Result<FixedDecimal, usize> {
    let dec_b = decimal_sep_byte(dec_point);
    let mut pos = skip_ascii_spaces(input, 0);
    if pos == input.len() {
        return Err(input.len() + 1);
    }
    let mut negative = false;
    let mut has_lead_sign = false;
    let first_b = input.get(pos).copied().unwrap_or(0);
    if first_b == b'+' || first_b == b'-' {
        has_lead_sign = true;
        negative = first_b == b'-';
        pos = skip_ascii_spaces(input, pos + 1);
    }
    let mut acc = 0_u128;
    let mut digit_count = 0_usize;
    while let Some(&b) = input.get(pos) {
        if b.is_ascii_digit() {
            acc = acc.wrapping_mul(10).wrapping_add(u128::from(b - b'0'));
            digit_count += 1;
            pos += 1;
        } else {
            break;
        }
    }
    let mut frac_count = 0_usize;
    if input.get(pos).copied() == Some(dec_b) {
        pos += 1;
        while let Some(&b) = input.get(pos) {
            if b.is_ascii_digit() {
                acc = acc.wrapping_mul(10).wrapping_add(u128::from(b - b'0'));
                digit_count += 1;
                frac_count += 1;
                pos += 1;
            } else {
                break;
            }
        }
    }
    if digit_count == 0 {
        return Err(pos + 1);
    }
    if digit_count > 38 {
        return Err(input.len());
    }
    pos = skip_ascii_spaces(input, pos);
    if !has_lead_sign && pos < input.len() {
        let (trail_neg, after_sign) = scan_trailing_sign(input, pos)?;
        negative = trail_neg;
        pos = skip_ascii_spaces(input, after_sign);
    }
    if pos < input.len() {
        return Err(pos + 1);
    }
    let sign = if acc == 0 {
        DecimalSign::UnsignedZero
    } else if negative {
        DecimalSign::Negative
    } else {
        DecimalSign::Positive
    };
    let scale = i16::try_from(frac_count).unwrap_or(0);
    Ok(FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::from_u128(acc), sign),
        scale,
    )
    .unwrap_or(FixedDecimal::ZERO))
}

/// Best-effort `NUMVAL` / `NUMVAL-C` fallback extractor invoked after `EC-ARGUMENT-FUNCTION`
/// is recorded (extracting valid digits, first decimal separator, sign/`CR`/`DB`, and low-order 38 digits).
///
/// # Arguments
///
/// * `input` - Raw input bytes.
/// * `dec_point` - Active [`DecimalPointKind`].
#[must_use]
pub fn str_numval_salvage(input: &[u8], dec_point: DecimalPointKind) -> FixedDecimal {
    let dec_b = decimal_sep_byte(dec_point);
    let mut digits = Vec::with_capacity(38);
    let mut seen_dec = false;
    let mut frac_count = 0_usize;
    let mut negative = false;
    let mut has_sign = false;
    let mut idx = 0_usize;
    while let Some(&b) = input.get(idx) {
        if b.is_ascii_digit() {
            digits.push(b);
            if seen_dec {
                frac_count += 1;
            }
            idx += 1;
        } else if b == dec_b && !seen_dec {
            seen_dec = true;
            idx += 1;
        } else if (b == b'+' || b == b'-') && !has_sign {
            has_sign = true;
            negative = b == b'-';
            idx += 1;
        } else if !digits.is_empty()
            && let Some(two) = input.get(idx..idx + 2)
            && (two.eq_ignore_ascii_case(b"CR") || two.eq_ignore_ascii_case(b"DB"))
        {
            negative = true;
            break;
        } else {
            idx += 1;
        }
    }
    if digits.is_empty() {
        return FixedDecimal::ZERO;
    }
    let slice = if digits.len() > 38 {
        digits.get(digits.len() - 38..).unwrap_or(&digits)
    } else {
        digits.as_slice()
    };
    let eff_frac = frac_count.min(slice.len());
    let scale = i16::try_from(eff_frac).unwrap_or(0);
    build_parsed_decimal_with_scale(slice, scale, negative, input.len())
        .unwrap_or(FixedDecimal::ZERO)
}

/// Scans an ISO COBOL `NUMVAL-C` string, returning `Ok(FixedDecimal)` or `Err(1_based_error_pos)`.
///
/// # Arguments
///
/// * `input` - Raw input bytes.
/// * `cs` - Validated non-empty currency symbol bytes.
/// * `case_policy` - [`CurrencyCasePolicy`].
/// * `dec_point` - Active [`DecimalPointKind`].
///
/// # Errors
///
/// Returns `Err(usize)` when validation, decoding, or execution fails.
pub(super) fn scan_numval_currency(
    input: &[u8],
    cs: &[u8],
    case_policy: CurrencyCasePolicy,
    dec_point: DecimalPointKind,
) -> core::result::Result<FixedDecimal, usize> {
    let dec_b = decimal_sep_byte(dec_point);
    let grp_b = if dec_b == b'.' { b',' } else { b'.' };
    let case_mode = match case_policy {
        CurrencyCasePolicy::ExactCase => CaseSensitivity::Sensitive,
        CurrencyCasePolicy::AnyCase => CaseSensitivity::Insensitive,
    };
    let mut pos = skip_ascii_spaces(input, 0);
    if pos == input.len() {
        return Err(input.len() + 1);
    }
    let mut negative = false;
    let mut has_lead_sign = false;
    let first_b = input.get(pos).copied().unwrap_or(0);
    if first_b == b'+' || first_b == b'-' {
        has_lead_sign = true;
        negative = first_b == b'-';
        pos = skip_ascii_spaces(input, pos + 1);
    }
    if let Some(prefix) = input.get(pos..pos + cs.len())
        && slice_eq_with_case(prefix, cs, case_mode)
    {
        pos = skip_ascii_spaces(input, pos + cs.len());
        let sb = input.get(pos).copied().unwrap_or(0);
        if !has_lead_sign && (sb == b'+' || sb == b'-') {
            has_lead_sign = true;
            negative = sb == b'-';
            pos = skip_ascii_spaces(input, pos + 1);
        }
    }
    let (digits, frac_count, next_pos) = scan_mantissa_digits(input, pos, dec_b, Some(grp_b))?;
    if digits.len() > 38 {
        return Err(input.len());
    }
    pos = skip_ascii_spaces(input, next_pos);
    if !has_lead_sign && pos < input.len() {
        let (trail_neg, after_sign) = scan_trailing_sign(input, pos)?;
        negative = trail_neg;
        pos = skip_ascii_spaces(input, after_sign);
    }
    if pos < input.len() {
        return Err(pos + 1);
    }
    let scale = i16::try_from(frac_count).unwrap_or(0);
    build_parsed_decimal_with_scale(&digits, scale, negative, input.len())
}

/// Scans an ISO COBOL `NUMVAL-F` string, returning `Ok(FixedDecimal)` or `Err(1_based_error_pos)`.
///
/// # Arguments
///
/// * `input` - Raw input bytes.
/// * `dec_point` - Active [`DecimalPointKind`].
/// * `sign_policy` - [`ExponentSignPolicy`] after `'E'`/`'e'`.
///
/// # Errors
///
/// Returns `Err(usize)` when validation, decoding, or execution fails.
pub(super) fn scan_numval_float(
    input: &[u8],
    dec_point: DecimalPointKind,
    sign_policy: ExponentSignPolicy,
) -> core::result::Result<FixedDecimal, usize> {
    let dec_b = decimal_sep_byte(dec_point);
    let mut pos = skip_ascii_spaces(input, 0);
    if pos == input.len() {
        return Err(input.len() + 1);
    }
    let mut negative = false;
    let mut has_lead_sign = false;
    let first_b = input.get(pos).copied().unwrap_or(0);
    if first_b == b'+' || first_b == b'-' {
        has_lead_sign = true;
        negative = first_b == b'-';
        pos = skip_ascii_spaces(input, pos + 1);
    }
    let (digits, frac_count, next_pos) = scan_mantissa_digits(input, pos, dec_b, None)?;
    pos = skip_ascii_spaces(input, next_pos);
    if !has_lead_sign
        && let Some(&ts) = input.get(pos)
        && (ts == b'+' || ts == b'-')
    {
        negative = ts == b'-';
        pos = skip_ascii_spaces(input, pos + 1);
    }
    let mut exp_val = 0_i32;
    if let Some(&e_byte) = input.get(pos)
        && e_byte.eq_ignore_ascii_case(&b'E')
    {
        pos = skip_ascii_spaces(input, pos + 1);
        let Some(&sb) = input.get(pos) else {
            return Err(pos + 1);
        };
        let exp_neg = if sb == b'+' || sb == b'-' {
            pos = skip_ascii_spaces(input, pos + 1);
            sb == b'-'
        } else if sign_policy == ExponentSignPolicy::OptionalSign && sb.is_ascii_digit() {
            false
        } else {
            return Err(pos + 1);
        };
        let exp_start = pos;
        while let Some(&db) = input.get(pos) {
            if !db.is_ascii_digit() {
                break;
            }
            if pos - exp_start >= 4 {
                return Err(pos + 1);
            }
            exp_val = exp_val * 10 + i32::from(db - b'0');
            pos += 1;
        }
        if pos == exp_start {
            return Err(pos + 1);
        }
        if exp_neg {
            exp_val = -exp_val;
        }
        pos = skip_ascii_spaces(input, pos);
    }
    if pos < input.len() {
        return Err(pos + 1);
    }
    let adj_scale_i32 = i32::try_from(frac_count).unwrap_or(i32::MAX) - exp_val;
    if !(-i32::from(FixedDecimal::MAX_INTERMEDIATE_SCALE)
        ..=i32::from(FixedDecimal::MAX_INTERMEDIATE_SCALE))
        .contains(&adj_scale_i32)
    {
        return Err(input.len());
    }
    let adj_scale = i16::try_from(adj_scale_i32).unwrap_or(0);
    build_parsed_decimal_with_scale(&digits, adj_scale, negative, input.len())
}

/// Scans `[int_digits (with optional grp_sep)] [dec_sep frac_digits]` starting at `start`.
///
/// # Arguments
///
/// * `input` - Input byte slice.
/// * `start` - 0-based cursor index.
/// * `dec_b` - Active decimal separator byte (`b'.'` or `b','`).
/// * `grp_b` - Optional grouping separator byte.
///
/// # Errors
///
/// Returns `Err(usize, usize), usize)` when validation, decoding, or execution fails.
pub(super) fn scan_mantissa_digits(
    input: &[u8],
    start: usize,
    dec_b: u8,
    grp_b: Option<u8>,
) -> core::result::Result<(Vec<u8>, usize, usize), usize> {
    let mut digits = Vec::with_capacity(16);
    let mut pos = start;
    while let Some(&b) = input.get(pos) {
        if b.is_ascii_digit() {
            digits.push(b);
            pos += 1;
        } else if grp_b == Some(b) {
            if digits.is_empty() {
                return Err(pos + 1);
            }
            let Some(&next_b) = input.get(pos + 1) else {
                return Err(pos + 2);
            };
            if !next_b.is_ascii_digit() {
                return Err(pos + 2);
            }
            pos += 1;
        } else {
            break;
        }
    }
    let mut frac_count = 0_usize;
    if input.get(pos).copied() == Some(dec_b) {
        pos += 1;
        while let Some(&b) = input.get(pos) {
            if b.is_ascii_digit() {
                digits.push(b);
                frac_count += 1;
                pos += 1;
            } else {
                break;
            }
        }
    }
    if digits.is_empty() {
        return Err(pos + 1);
    }
    Ok((digits, frac_count, pos))
}

/// Scans a trailing `+`, `-`, `CR`, or `DB` sign starting at `pos` (case-insensitive per ISO COBOL).
///
/// # Arguments
///
/// * `input` - Input byte slice.
/// * `pos` - 0-based index of the first trailing non-space byte.
///
/// # Errors
///
/// Returns `Err(usize), usize)` when validation, decoding, or execution fails.
pub(super) fn scan_trailing_sign(
    input: &[u8],
    pos: usize,
) -> core::result::Result<(bool, usize), usize> {
    let b0 = input.get(pos).copied().unwrap_or(0);
    if b0 == b'+' {
        return Ok((false, pos + 1));
    }
    if b0 == b'-' {
        return Ok((true, pos + 1));
    }
    if byte_eq_with_case(b0, b'C', CaseSensitivity::Insensitive) {
        let Some(&b1) = input.get(pos + 1) else {
            return Err(pos + 2);
        };
        if byte_eq_with_case(b1, b'R', CaseSensitivity::Insensitive) {
            return Ok((true, pos + 2));
        }
        return Err(pos + 2);
    }
    if byte_eq_with_case(b0, b'D', CaseSensitivity::Insensitive) {
        let Some(&b1) = input.get(pos + 1) else {
            return Err(pos + 2);
        };
        if byte_eq_with_case(b1, b'B', CaseSensitivity::Insensitive) {
            return Ok((true, pos + 2));
        }
        return Err(pos + 2);
    }
    Err(pos + 1)
}

/// Converts collected ASCII digits and signed `scale` (`-76..=76`) into a [`FixedDecimal`].
///
/// # Arguments
///
/// * `digits` - Collected ASCII `'0'..'9'` digits.
/// * `scale` - Validated scale in `-76..=76`.
/// * `negative` - Sign flag.
/// * `err_pos` - Fallback 1-based error position on 256-bit overflow.
///
/// # Errors
///
/// Returns `Err(usize)` when validation, decoding, or execution fails.
pub(super) fn build_parsed_decimal_with_scale(
    digits: &[u8],
    scale: i16,
    negative: bool,
    err_pos: usize,
) -> core::result::Result<FixedDecimal, usize> {
    let Ok(mag) = Uint256::from_decimal_digits(digits) else {
        return Err(err_pos);
    };
    if mag.is_zero() {
        return Ok(FixedDecimal::ZERO);
    }
    let sign = if negative {
        DecimalSign::Negative
    } else {
        DecimalSign::Positive
    };
    Ok(
        FixedDecimal::try_new(SignedInt256::from_parts(mag, sign), scale)
            .unwrap_or(FixedDecimal::ZERO),
    )
}

/// Advances `pos` past contiguous ASCII spaces (`0x20`).
///
/// # Arguments
///
/// * `input` - Input byte slice.
/// * `pos` - Starting cursor index.
#[must_use]
pub(super) fn skip_ascii_spaces(input: &[u8], pos: usize) -> usize {
    let tail = input.get(pos..).unwrap_or(&[]);
    pos + tail.iter().position(|&b| b != b' ').unwrap_or(tail.len())
}

/// Returns the decimal separator byte (`b'.'` or `b','`) for `dec_point`.
///
/// # Arguments
///
/// * `dec_point` - Active [`DecimalPointKind`].
#[must_use]
pub(super) const fn decimal_sep_byte(dec_point: DecimalPointKind) -> u8 {
    match dec_point {
        DecimalPointKind::Period => b'.',
        DecimalPointKind::Comma => b',',
    }
}

/// Decodes a single alphanumeric base-36 digit (`'0'..'9'`, `'A'..'Z'`, `'a'..'z'`).
///
/// # Arguments
///
/// * `byte` - Candidate ASCII character byte.
#[must_use]
pub(super) const fn decode_base36_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'A'..=b'Z' => Some(byte - b'A' + 10),
        b'a'..=b'z' => Some(byte - b'a' + 10),
        _ => None,
    }
}

/// Encodes `value` into uppercase base-`radix` ASCII digits (`2..=36`) with optional `-` prefix.
///
/// # Arguments
///
/// * `value` - Unsigned 256-bit magnitude.
/// * `negative` - Whether to prepend `'-'` when `value > 0`.
/// * `radix` - Validated base (`2..=36`).
#[must_use]
pub(super) fn encode_uint256_in_base(mut value: Uint256, negative: bool, radix: u8) -> Vec<u8> {
    if value.is_zero() {
        return vec![b'0'];
    }
    let rad = Uint256::from_u64(u64::from(radix));
    let mut rev_digits = Vec::with_capacity(64);
    while !value.is_zero() {
        let (q, r) = value
            .checked_div_rem(rad)
            .unwrap_or((Uint256::ZERO, Uint256::ZERO));
        let rem_u8 = u8::try_from(r.to_u128().unwrap_or(0)).unwrap_or(0);
        let ch = if rem_u8 < 10 {
            b'0' + rem_u8
        } else {
            b'A' + (rem_u8 - 10)
        };
        rev_digits.push(ch);
        value = q;
    }
    if negative {
        rev_digits.push(b'-');
    }
    rev_digits.reverse();
    rev_digits
}

/// Decodes an ASCII hex digit into its 4-bit nibble (`0..=15`).
///
/// # Arguments
///
/// * `byte` - Candidate ASCII hex byte.
#[must_use]
pub(super) const fn decode_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

/// Encodes `bytes` into 2-char hexadecimal ASCII (`upper` selects `A-F` vs `a-f`).
///
/// # Arguments
///
/// * `bytes` - Raw byte slice.
/// * `upper` - Uppercase hex selector.
#[must_use]
pub(super) fn encode_hex_bytes(bytes: &[u8], upper: bool) -> Vec<u8> {
    let alpha_base = if upper { b'A' } else { b'a' };
    let mut out = Vec::with_capacity(bytes.len() * 2);
    for &b in bytes {
        for nib in [b >> 4, b & 0x0F] {
            out.push(if nib < 10 {
                b'0' + nib
            } else {
                alpha_base + (nib - 10)
            });
        }
    }
    out
}

/// Encodes `bytes` into standard RFC 4648 `Base64` with `'='` padding.
///
/// # Arguments
///
/// * `bytes` - Raw input bytes.
#[must_use]
pub(super) fn encode_base64(bytes: &[u8]) -> Vec<u8> {
    /// Standard 64-character RFC 4648 `Base64` encoding alphabet.
    const B64_ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk.first().copied().unwrap_or(0);
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        let triple = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        let i0 = usize::try_from((triple >> 18) & 0x3F).unwrap_or(0);
        let i1 = usize::try_from((triple >> 12) & 0x3F).unwrap_or(0);
        let i2 = usize::try_from((triple >> 6) & 0x3F).unwrap_or(0);
        let i3 = usize::try_from(triple & 0x3F).unwrap_or(0);
        out.push(B64_ALPHABET.get(i0).copied().unwrap_or(b'A'));
        out.push(B64_ALPHABET.get(i1).copied().unwrap_or(b'A'));
        out.push(if chunk.len() >= 2 {
            B64_ALPHABET.get(i2).copied().unwrap_or(b'A')
        } else {
            b'='
        });
        out.push(if chunk.len() == 3 {
            B64_ALPHABET.get(i3).copied().unwrap_or(b'A')
        } else {
            b'='
        });
    }
    out
}

/// Decodes standard RFC 4648 `Base64` bytes into raw bytes.
///
/// # Arguments
///
/// * `b64` - `Base64`-encoded ASCII slice.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
pub(super) fn decode_base64(b64: &[u8]) -> Result<Vec<u8>> {
    if !b64.len().is_multiple_of(4) {
        return Err(ec_argument_function(
            "CONVERT",
            format!("len={}", b64.len()),
            "Base64 input length must be a multiple of 4",
        ));
    }
    let mut out = Vec::with_capacity((b64.len() / 4) * 3);
    let quads = b64.as_chunks::<4>().0;
    let total_quads = quads.len();
    for (q_idx, &quad) in quads.iter().enumerate() {
        let [c0, c1, c2, c3] = quad;
        let (Some(v0), Some(v1)) = (decode_b64_sextet(c0), decode_b64_sextet(c1)) else {
            return Err(ec_argument_function(
                "CONVERT",
                String::from_utf8_lossy(&quad).into_owned(),
                "invalid Base64 character",
            ));
        };
        let is_last = q_idx + 1 == total_quads;
        if c2 == b'=' {
            if !is_last || c3 != b'=' {
                return Err(ec_argument_function(
                    "CONVERT",
                    String::from_utf8_lossy(&quad).into_owned(),
                    "malformed Base64 '=' padding",
                ));
            }
            out.push((v0 << 2) | (v1 >> 4));
        } else if c3 == b'=' {
            let Some(v2) = decode_b64_sextet(c2) else {
                return Err(ec_argument_function(
                    "CONVERT",
                    String::from_utf8_lossy(&quad).into_owned(),
                    "invalid Base64 character",
                ));
            };
            if !is_last {
                return Err(ec_argument_function(
                    "CONVERT",
                    String::from_utf8_lossy(&quad).into_owned(),
                    "Base64 padding only permitted in final quartet",
                ));
            }
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
        } else {
            let (Some(v2), Some(v3)) = (decode_b64_sextet(c2), decode_b64_sextet(c3)) else {
                return Err(ec_argument_function(
                    "CONVERT",
                    String::from_utf8_lossy(&quad).into_owned(),
                    "invalid Base64 character",
                ));
            };
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
            out.push((v2 << 6) | v3);
        }
    }
    Ok(out)
}

/// Maps a single RFC 4648 `Base64` non-padding character to `0..=63`.
///
/// # Arguments
///
/// * `ch` - Candidate ASCII byte.
#[must_use]
pub(super) const fn decode_b64_sextet(ch: u8) -> Option<u8> {
    match ch {
        b'A'..=b'Z' => Some(ch - b'A'),
        b'a'..=b'z' => Some(ch - b'a' + 26),
        b'0'..=b'9' => Some(ch - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Looks up the primary rank (`0..=255` or `u16::MAX` if absent) of `byte` in `collation`.
///
/// # Arguments
///
/// * `byte` - Single character byte.
/// * `collation` - Active [`CollatingTable`].
#[must_use]
pub(super) fn collation_rank_of(byte: u8, collation: CollatingTable<'_>) -> u16 {
    match collation {
        CollatingTable::NativeAscii => u16::from(byte),
        CollatingTable::Custom(tbl) => tbl
            .iter()
            .position(|&b| b == byte)
            .and_then(|idx| u16::try_from(idx).ok())
            .unwrap_or(u16::MAX),
    }
}

/// Computes the comparison weight tuple `(primary, case_tiebreak)` of `byte` at ISO level `1..=4`.
///
/// # Arguments
///
/// * `byte` - Single character byte.
/// * `level` - Validated level (`1..=4`).
/// * `collation` - Active [`CollatingTable`].
#[must_use]
pub(super) fn standard_level_key(byte: u8, level: u8, collation: CollatingTable<'_>) -> (u16, u8) {
    match level {
        1 | 2 => {
            let folded = byte.to_ascii_lowercase();
            (collation_rank_of(folded, collation), 0)
        }
        3 => {
            let folded = byte.to_ascii_lowercase();
            let is_upper = u8::from(byte.is_ascii_uppercase());
            (collation_rank_of(folded, collation), is_upper)
        }
        _ => (collation_rank_of(byte, collation), 0),
    }
}
