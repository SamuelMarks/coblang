//! Cohesive `text_and_collation` submodule for `strings`.

use super::numval_and_radix::{
    decode_base36_digit, decode_base64, decode_hex_nibble, encode_base64, encode_hex_bytes,
    encode_uint256_in_base, find_string_checked, scan_numval_currency, scan_numval_float,
    scan_numval_plain, slice_eq_with_case, standard_level_key, substitute_impl,
    validate_currency_arg,
};
use super::{
    CaseSensitivity, CollatingTable, CompareIndicator, ConvertFormat, ConvertSpec,
    CurrencyCasePolicy, ExponentSignPolicy, FindStringMode, FindStringSpec, MAX_BOOLEAN_BIT_WIDTH,
    MeasuredItem, NumericBase, SubstituteOccurrence, SubstituteRule, TrimDirection,
};
use crate::ec_argument_function;
use coblang_common::Result;
use coblang_decimal::{DecimalSign, FixedDecimal, RoundingMode, SignedInt256, Uint256};
use coblang_pic::DecimalPointKind;
use core::cmp::Ordering;

impl FindStringSpec {
    /// Constructs a default [`FindStringSpec`] (`First`, `Sensitive`, `after_pos = 0`).
    #[must_use]
    pub const fn first_sensitive() -> Self {
        Self {
            mode: FindStringMode::First,
            case_mode: CaseSensitivity::Sensitive,
            after_pos: 0,
        }
    }
}

impl NumericBase {
    /// Validates that `radix` lies in `2..=36`.
    ///
    /// # Arguments
    ///
    /// * `radix` - Candidate integer base (`2..=36`).
    ///
    /// # Errors
    ///
    /// Returns `EC-ARGUMENT-FUNCTION` if `radix < 2` or `radix > 36`.
    pub fn try_new(radix: u8) -> Result<Self> {
        if !(2..=36).contains(&radix) {
            return Err(ec_argument_function(
                "BASECONVERT",
                radix.to_string(),
                "numeric base must lie in 2..=36",
            ));
        }
        Ok(Self(radix))
    }

    /// Returns the underlying integer radix (`2..=36`).
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

impl CompareIndicator {
    /// Returns the single ASCII byte (`b'<'`, `b'='`, or `b'>'`) representing `self`.
    #[must_use]
    pub const fn as_byte(self) -> u8 {
        match self {
            Self::Less => b'<',
            Self::Equal => b'=',
            Self::Greater => b'>',
        }
    }

    /// Returns the 1-character `&'static str` (`"<"`, `"="`, or `">"`) representing `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Less => "<",
            Self::Equal => "=",
            Self::Greater => ">",
        }
    }
}

/// Evaluates `FUNCTION BYTE-LENGTH(bytes)` (physical storage byte count).
///
/// # Arguments
///
/// * `bytes` - Raw field byte slice.
#[must_use]
pub const fn str_byte_length(bytes: &[u8]) -> usize {
    bytes.len()
}

/// Evaluates `FUNCTION LENGTH(item)` (logical character count).
///
/// # Arguments
///
/// * `item` - Categorized [`MeasuredItem`].
#[must_use]
pub fn str_length(item: MeasuredItem<'_>) -> usize {
    match item {
        MeasuredItem::Alphanumeric(b) => b.len(),
        MeasuredItem::NationalUtf16(b) => b.len() / 2,
        MeasuredItem::Utf8(s) => s.chars().count(),
    }
}

/// Evaluates `GnuCOBOL` `FUNCTION LENGTH-AN(bytes)` (alphanumeric byte length).
///
/// # Arguments
///
/// * `bytes` - Raw field byte slice.
#[must_use]
pub const fn str_length_an(bytes: &[u8]) -> usize {
    bytes.len()
}

/// Evaluates `FUNCTION CHAR(ordinal)` (`1`-based ordinal `1..=256` -> single character byte).
///
/// # Arguments
///
/// * `ordinal` - `1`-based character position in `collation` (`1..=256`).
/// * `collation` - Active [`CollatingTable`].
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `ordinal` lies outside `1..=256`.
pub fn str_char(ordinal: i64, collation: CollatingTable<'_>) -> Result<u8> {
    if !(1..=256).contains(&ordinal) {
        return Err(ec_argument_function(
            "CHAR",
            ordinal.to_string(),
            "ordinal position must lie in 1..=256",
        ));
    }
    let idx = usize::try_from(ordinal - 1).unwrap_or(0);
    Ok(match collation {
        CollatingTable::NativeAscii => u8::try_from(idx).unwrap_or(0),
        CollatingTable::Custom(tbl) => tbl.get(idx).copied().unwrap_or(0),
    })
}

/// Evaluates `FUNCTION ORD(ch_bytes)` (single character -> `1`-based ordinal `1..=256`).
///
/// # Arguments
///
/// * `ch_bytes` - Single-byte character operand (`len == 1`).
/// * `collation` - Active [`CollatingTable`].
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `ch_bytes.len() != 1` or the byte is absent from `collation`.
pub fn str_ord(ch_bytes: &[u8], collation: CollatingTable<'_>) -> Result<u16> {
    let [byte] = ch_bytes else {
        return Err(ec_argument_function(
            "ORD",
            format!("len={}", ch_bytes.len()),
            "ORD requires a 1-character argument",
        ));
    };
    match collation {
        CollatingTable::NativeAscii => Ok(u16::from(*byte) + 1),
        CollatingTable::Custom(tbl) => {
            for (i, &entry) in tbl.iter().enumerate() {
                if entry == *byte {
                    return Ok(u16::try_from(i + 1).unwrap_or(1));
                }
            }
            Err(ec_argument_function(
                "ORD",
                byte.to_string(),
                "character not present in custom collating table",
            ))
        }
    }
}

/// Evaluates `FUNCTION CONCAT(pieces)` (alias of `CONCATENATE`).
///
/// # Arguments
///
/// * `pieces` - Ordered byte slices to concatenate.
#[must_use]
pub fn str_concat(pieces: &[&[u8]]) -> Vec<u8> {
    str_concatenate(pieces)
}

/// Evaluates `FUNCTION CONCATENATE(pieces)`.
///
/// # Arguments
///
/// * `pieces` - Ordered byte slices to concatenate.
#[must_use]
pub fn str_concatenate(pieces: &[&[u8]]) -> Vec<u8> {
    let cap: usize = pieces.iter().map(|p| p.len()).sum();
    let mut out = Vec::with_capacity(cap);
    for piece in pieces {
        out.extend_from_slice(piece);
    }
    out
}

/// Evaluates `FUNCTION REVERSE(input)` (reversing UTF-8 scalar order when valid UTF-8, else bytewise).
///
/// # Arguments
///
/// * `input` - Source character bytes.
#[must_use]
pub fn str_reverse(input: &[u8]) -> Vec<u8> {
    if let Ok(s) = core::str::from_utf8(input) {
        return s.chars().rev().collect::<String>().into_bytes();
    }
    input.iter().copied().rev().collect()
}

/// Evaluates `FUNCTION UPPER-CASE(input)` (Unicode uppercase when valid UTF-8, else ASCII uppercase).
///
/// # Arguments
///
/// * `input` - Source character bytes.
#[must_use]
pub fn str_upper_case(input: &[u8]) -> Vec<u8> {
    if !input.is_ascii()
        && let Ok(s) = core::str::from_utf8(input)
    {
        return s.to_uppercase().into_bytes();
    }
    let mut out = input.to_vec();
    coblang_pic::uppercase_ascii_in_place_16(&mut out);
    out
}

/// Evaluates `FUNCTION LOWER-CASE(input)` (Unicode lowercase when valid UTF-8, else ASCII lowercase).
///
/// # Arguments
///
/// * `input` - Source character bytes.
#[must_use]
pub fn str_lower_case(input: &[u8]) -> Vec<u8> {
    if !input.is_ascii()
        && let Ok(s) = core::str::from_utf8(input)
    {
        return s.to_lowercase().into_bytes();
    }
    let mut out = input.to_vec();
    coblang_pic::lowercase_ascii_in_place_16(&mut out);
    out
}

/// Evaluates `FUNCTION TRIM(input, direction, pad_byte)`.
///
/// # Arguments
///
/// * `input` - Source byte slice.
/// * `direction` - [`TrimDirection`] (`Both`, `Leading`, or `Trailing`).
/// * `pad_byte` - Optional trim character (defaults to ASCII space `0x20`).
#[must_use]
pub fn str_trim(input: &[u8], direction: TrimDirection, pad_byte: Option<u8>) -> Vec<u8> {
    let single = [pad_byte.unwrap_or(b' ')];
    str_trim_set(input, direction, &single)
}

/// Evaluates `FUNCTION TRIM` stripping any byte present in `trim_chars` (defaulting to ASCII space `0x20` when empty).
///
/// # Arguments
///
/// * `input` - Source byte slice.
/// * `direction` - [`TrimDirection`] (`Both`, `Leading`, or `Trailing`).
/// * `trim_chars` - Set of bytes to strip (uses `[b' ']` if empty).
#[must_use]
pub fn str_trim_set(input: &[u8], direction: TrimDirection, trim_chars: &[u8]) -> Vec<u8> {
    let eff: &[u8] = if trim_chars.is_empty() {
        b" "
    } else {
        trim_chars
    };
    let start = match direction {
        TrimDirection::Both | TrimDirection::Leading => {
            input.iter().take_while(|b| eff.contains(b)).count()
        }
        TrimDirection::Trailing => 0,
    };
    let after_lead = input.get(start..).unwrap_or(&[]);
    let keep_len = match direction {
        TrimDirection::Both | TrimDirection::Trailing => {
            let suffix_count = after_lead
                .iter()
                .rev()
                .take_while(|b| eff.contains(b))
                .count();
            after_lead.len() - suffix_count
        }
        TrimDirection::Leading => after_lead.len(),
    };
    after_lead.get(..keep_len).unwrap_or(&[]).to_vec()
}

/// Evaluates `FUNCTION TRIM` sequentially stripping each character in `trim_chars` in left-to-right argument order.
///
/// # Arguments
///
/// * `input` - Source byte slice.
/// * `direction` - [`TrimDirection`] (`Both`, `Leading`, or `Trailing`).
/// * `trim_chars` - Ordered slice of trim bytes (defaults to `[b' ']` when empty).
#[must_use]
pub fn str_trim_seq(input: &[u8], direction: TrimDirection, trim_chars: &[u8]) -> Vec<u8> {
    if trim_chars.is_empty() {
        return str_trim(input, direction, Some(b' '));
    }
    let mut cur = input.to_vec();
    for &ch in trim_chars {
        cur = str_trim(&cur, direction, Some(ch));
    }
    cur
}

/// Evaluates ISO/IEC 1989:2023 `FUNCTION SUBSTITUTE` with per-pair `ANYCASE`, `FIRST`, and `LAST` modifiers.
///
/// # Arguments
///
/// * `subject` - Input byte slice.
/// * `rules` - Non-empty slice of [`SubstituteRule`] entries.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `rules` is empty or any `search` pattern is empty.
pub fn str_substitute_with_rules(subject: &[u8], rules: &[SubstituteRule<'_>]) -> Result<Vec<u8>> {
    if rules.is_empty() {
        return Err(ec_argument_function(
            "SUBSTITUTE",
            "",
            "at least one search/replacement pair is required",
        ));
    }
    for rule in rules {
        if rule.search.is_empty() {
            return Err(ec_argument_function(
                "SUBSTITUTE",
                "",
                "search pattern in SUBSTITUTE must not be empty",
            ));
        }
    }
    let last_offsets: Vec<Option<usize>> = rules
        .iter()
        .map(|r| {
            if r.occurrence == SubstituteOccurrence::Last && r.search.len() <= subject.len() {
                let max_i = subject.len() - r.search.len();
                (0..=max_i).rev().find(|&idx| {
                    let win = subject.get(idx..idx + r.search.len()).unwrap_or(&[]);
                    slice_eq_with_case(win, r.search, r.case_mode)
                })
            } else {
                None
            }
        })
        .collect();
    let mut first_used = std::collections::BTreeSet::new();
    let mut out = Vec::with_capacity(subject.len());
    let mut pos = 0_usize;
    while pos < subject.len() {
        let rem = subject.get(pos..).unwrap_or(&[]);
        let mut matched: Option<(usize, &[u8])> = None;
        for (r_idx, rule) in rules.iter().enumerate() {
            let Some(prefix) = rem.get(..rule.search.len()) else {
                continue;
            };
            if !slice_eq_with_case(prefix, rule.search, rule.case_mode) {
                continue;
            }
            match rule.occurrence {
                SubstituteOccurrence::All => {
                    matched = Some((rule.search.len(), rule.replacement));
                    break;
                }
                SubstituteOccurrence::First => {
                    if first_used.insert(r_idx) {
                        matched = Some((rule.search.len(), rule.replacement));
                        break;
                    }
                }
                SubstituteOccurrence::Last => {
                    if last_offsets.get(r_idx).copied().flatten() == Some(pos) {
                        matched = Some((rule.search.len(), rule.replacement));
                        break;
                    }
                }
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

/// Evaluates `FUNCTION SUBSTITUTE(subject, pairs)` (single-pass simultaneous left-to-right replacement).
///
/// # Arguments
///
/// * `subject` - Input byte slice.
/// * `pairs` - Non-empty `(search, replacement)` byte-slice pairs.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `pairs` is empty or any `search` pattern is empty.
pub fn str_substitute(subject: &[u8], pairs: &[(&[u8], &[u8])]) -> Result<Vec<u8>> {
    substitute_impl("SUBSTITUTE", subject, pairs, CaseSensitivity::Sensitive)
}

/// Evaluates `FUNCTION SUBSTITUTE-CASE(subject, pairs)` (case-insensitive simultaneous replacement).
///
/// # Arguments
///
/// * `subject` - Input byte slice.
/// * `pairs` - Non-empty `(search, replacement)` byte-slice pairs.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `pairs` is empty or any `search` pattern is empty.
pub fn str_substitute_case(subject: &[u8], pairs: &[(&[u8], &[u8])]) -> Result<Vec<u8>> {
    substitute_impl(
        "SUBSTITUTE-CASE",
        subject,
        pairs,
        CaseSensitivity::Insensitive,
    )
}

/// Evaluates ISO 2023 `FUNCTION FIND-STRING(subject, pattern, spec)`.
///
/// # Arguments
///
/// * `subject` - Haystack byte slice.
/// * `pattern` - Non-empty needle byte slice.
/// * `spec` - [`FindStringSpec`] (`FIRST`, `LAST`, `Occurrence`, `ANY`, `ALL`, `INSENSITIVE`, `AFTER`).
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `pattern` is empty, `after_pos > subject.len()`, or `Occurrence(0)`.
pub fn str_find_string(subject: &[u8], pattern: &[u8], spec: FindStringSpec) -> Result<usize> {
    if pattern.is_empty() {
        return Err(ec_argument_function(
            "FIND-STRING",
            "empty-pattern",
            "search pattern must not be empty",
        ));
    }
    if spec.after_pos > subject.len() {
        return Err(ec_argument_function(
            "FIND-STRING",
            spec.after_pos.to_string(),
            "AFTER position exceeds subject length",
        ));
    }
    if matches!(
        spec.mode,
        FindStringMode::Occurrence(0) | FindStringMode::LastOccurrence(0)
    ) {
        return Err(ec_argument_function(
            "FIND-STRING",
            "0",
            "occurrence index must be >= 1",
        ));
    }
    Ok(find_string_checked(subject, pattern, spec))
}

/// Evaluates `FUNCTION TEST-NUMVAL(input, dec_point)`.
///
/// Returns `0` when valid, or the `1`-based character index (`1..=input.len() + 1`) of the first flaw.
///
/// # Arguments
///
/// * `input` - Candidate numeric string bytes.
/// * `dec_point` - Active [`DecimalPointKind`] (`Period` vs `Comma`).
#[must_use]
pub fn str_test_numval(input: &[u8], dec_point: DecimalPointKind) -> usize {
    match scan_numval_plain(input, dec_point) {
        Ok(_) => 0,
        Err(bad_pos) => bad_pos,
    }
}

/// Evaluates `FUNCTION NUMVAL(input, dec_point)`.
///
/// # Arguments
///
/// * `input` - Candidate numeric string bytes.
/// * `dec_point` - Active [`DecimalPointKind`] (`Period` vs `Comma`).
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `str_test_numval(input, dec_point) != 0`.
pub fn str_numval(input: &[u8], dec_point: DecimalPointKind) -> Result<FixedDecimal> {
    scan_numval_plain(input, dec_point).map_err(|pos| {
        ec_argument_function(
            "NUMVAL",
            String::from_utf8_lossy(input).into_owned(),
            format!("invalid numeric character at position {pos}"),
        )
    })
}

/// Evaluates `FUNCTION TEST-NUMVAL-C(input, currency, case_policy, dec_point)`.
///
/// Returns `0` when valid, or the `1`-based offending position (`1..=input.len() + 1`).
///
/// # Arguments
///
/// * `input` - Candidate monetary numeric string bytes.
/// * `currency` - Optional currency string (defaults to `b"$"`).
/// * `case_policy` - [`CurrencyCasePolicy`] (`ExactCase` vs `AnyCase`).
/// * `dec_point` - Active [`DecimalPointKind`].
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `currency` itself is empty or contains forbidden numeric characters.
pub fn str_test_numval_c(
    input: &[u8],
    currency: Option<&[u8]>,
    case_policy: CurrencyCasePolicy,
    dec_point: DecimalPointKind,
) -> Result<usize> {
    let cs = validate_currency_arg("TEST-NUMVAL-C", currency)?;
    Ok(
        match scan_numval_currency(input, cs, case_policy, dec_point) {
            Ok(_) => 0,
            Err(bad_pos) => bad_pos,
        },
    )
}

/// Evaluates `FUNCTION NUMVAL-C(input, currency, case_policy, dec_point)`.
///
/// # Arguments
///
/// * `input` - Candidate monetary numeric string bytes.
/// * `currency` - Optional currency string (defaults to `b"$"`).
/// * `case_policy` - [`CurrencyCasePolicy`] (`ExactCase` vs `AnyCase`).
/// * `dec_point` - Active [`DecimalPointKind`].
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `currency` or `input` is invalid.
pub fn str_numval_c(
    input: &[u8],
    currency: Option<&[u8]>,
    case_policy: CurrencyCasePolicy,
    dec_point: DecimalPointKind,
) -> Result<FixedDecimal> {
    let cs = validate_currency_arg("NUMVAL-C", currency)?;
    scan_numval_currency(input, cs, case_policy, dec_point).map_err(|pos| {
        ec_argument_function(
            "NUMVAL-C",
            String::from_utf8_lossy(input).into_owned(),
            format!("invalid monetary character at position {pos}"),
        )
    })
}

/// Evaluates `FUNCTION TEST-NUMVAL-F(input, dec_point)`.
///
/// Returns `0` when valid, or the `1`-based offending position (`1..=input.len() + 1`).
///
/// # Arguments
///
/// * `input` - Candidate floating-point numeric string bytes.
/// * `dec_point` - Active [`DecimalPointKind`].
#[must_use]
pub fn str_test_numval_f(input: &[u8], dec_point: DecimalPointKind) -> usize {
    match scan_numval_float(input, dec_point, ExponentSignPolicy::RequireSign) {
        Ok(_) => 0,
        Err(bad_pos) => bad_pos,
    }
}

/// Evaluates `FUNCTION NUMVAL-F(input, dec_point)`.
///
/// # Arguments
///
/// * `input` - Candidate floating-point numeric string bytes.
/// * `dec_point` - Active [`DecimalPointKind`].
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `input` is syntactically invalid or overflows `FixedDecimal`.
pub fn str_numval_f(input: &[u8], dec_point: DecimalPointKind) -> Result<FixedDecimal> {
    scan_numval_float(input, dec_point, ExponentSignPolicy::OptionalSign).map_err(|pos| {
        ec_argument_function(
            "NUMVAL-F",
            String::from_utf8_lossy(input).into_owned(),
            format!("invalid floating-point syntax or range at position {pos}"),
        )
    })
}

/// Evaluates ISO 2023 `FUNCTION BASECONVERT(input, src_base, dst_base)` across bases `2..=36`.
///
/// # Arguments
///
/// * `input` - Integer numeral string in `src_base` (optional leading `+`/`-` and surrounding spaces).
/// * `src_base` - Validated source [`NumericBase`] (`2..=36`).
/// * `dst_base` - Validated destination [`NumericBase`] (`2..=36`).
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `input` is empty, contains out-of-radix digits, or overflows 256 bits.
pub fn str_baseconvert(
    input: &[u8],
    src_base: NumericBase,
    dst_base: NumericBase,
) -> Result<Vec<u8>> {
    let trimmed = str_trim(input, TrimDirection::Both, Some(b' '));
    let (neg, digits) = match trimmed.split_first() {
        None => {
            return Err(ec_argument_function(
                "BASECONVERT",
                "",
                "input numeral must not be empty",
            ));
        }
        Some((&b'-', rest)) => (true, rest),
        Some((&b'+', rest)) => (false, rest),
        Some(_) => (false, trimmed.as_slice()),
    };
    if digits.is_empty() {
        return Err(ec_argument_function(
            "BASECONVERT",
            String::from_utf8_lossy(input).into_owned(),
            "missing digits after sign",
        ));
    }
    let radix_u64 = u64::from(src_base.get());
    let mut value = Uint256::ZERO;
    for &b in digits {
        let Some(d) = decode_base36_digit(b) else {
            return Err(ec_argument_function(
                "BASECONVERT",
                char::from(b).to_string(),
                "invalid alphanumeric radix digit",
            ));
        };
        if d >= src_base.get() {
            return Err(ec_argument_function(
                "BASECONVERT",
                char::from(b).to_string(),
                "digit exceeds source base",
            ));
        }
        let Some(scaled) = value.checked_mul_u64(radix_u64) else {
            return Err(ec_argument_function(
                "BASECONVERT",
                String::from_utf8_lossy(input).into_owned(),
                "value exceeds 256-bit BASECONVERT capacity",
            ));
        };
        let Some(added) = scaled.checked_add(Uint256::from_u64(u64::from(d))) else {
            return Err(ec_argument_function(
                "BASECONVERT",
                String::from_utf8_lossy(input).into_owned(),
                "value exceeds 256-bit BASECONVERT capacity",
            ));
        };
        value = added;
    }
    Ok(encode_uint256_in_base(value, neg, dst_base.get()))
}

/// Evaluates ISO 2023 `FUNCTION BOOLEAN-OF-INTEGER(value, bit_length)`.
///
/// # Arguments
///
/// * `value` - Exact non-negative integer operand.
/// * `bit_length` - Target bit-string width (`1..=256`).
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `value` is negative/fractional or `bit_length` lies outside `1..=256`.
pub fn str_boolean_of_integer(value: &FixedDecimal, bit_length: usize) -> Result<Vec<u8>> {
    if !(1..=MAX_BOOLEAN_BIT_WIDTH).contains(&bit_length) {
        return Err(ec_argument_function(
            "BOOLEAN-OF-INTEGER",
            bit_length.to_string(),
            "bit length must lie in 1..=256",
        ));
    }
    if value.is_negative() {
        return Err(ec_argument_function(
            "BOOLEAN-OF-INTEGER",
            value.to_string(),
            "integer operand must be non-negative",
        ));
    }
    let (unscaled, status) = value
        .rescale(0, RoundingMode::Prohibited)
        .unwrap_or((*value, coblang_decimal::SizeErrorStatus::Overflowed));
    if status.is_error() {
        return Err(ec_argument_function(
            "BOOLEAN-OF-INTEGER",
            value.to_string(),
            "operand must be an exact integer",
        ));
    }
    let mut mag = unscaled.mantissa().magnitude();
    let two = Uint256::from_u64(2);
    let mut out = vec![b'0'; bit_length];
    for slot in out.iter_mut().rev() {
        let (q, rem) = mag
            .checked_div_rem(two)
            .unwrap_or((Uint256::ZERO, Uint256::ZERO));
        if !rem.is_zero() {
            *slot = b'1';
        }
        mag = q;
    }
    Ok(out)
}

/// Evaluates ISO 2023 `FUNCTION INTEGER-OF-BOOLEAN(bit_chars)`.
///
/// # Arguments
///
/// * `bit_chars` - Non-empty `'0'`/`'1'` bit-character sequence (`1..=256` bits).
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `bit_chars` is empty, exceeds `256` bits, or contains non-bit bytes.
pub fn str_integer_of_boolean(bit_chars: &[u8]) -> Result<FixedDecimal> {
    if bit_chars.is_empty() || bit_chars.len() > MAX_BOOLEAN_BIT_WIDTH {
        return Err(ec_argument_function(
            "INTEGER-OF-BOOLEAN",
            format!("len={}", bit_chars.len()),
            "boolean bit string length must lie in 1..=256",
        ));
    }
    let mut acc = Uint256::ZERO;
    for &b in bit_chars {
        let bit = match b {
            b'0' => 0_u64,
            b'1' => 1_u64,
            _ => {
                return Err(ec_argument_function(
                    "INTEGER-OF-BOOLEAN",
                    char::from(b).to_string(),
                    "boolean string may only contain '0' and '1'",
                ));
            }
        };
        let shifted = acc.checked_mul_u64(2).unwrap_or(Uint256::MAX);
        acc = shifted
            .checked_add(Uint256::from_u64(bit))
            .unwrap_or(Uint256::MAX);
    }
    Ok(
        FixedDecimal::try_new(SignedInt256::from_parts(acc, DecimalSign::Positive), 0)
            .unwrap_or(FixedDecimal::ZERO),
    )
}

/// Evaluates `FUNCTION BIT-OF(bytes)` (8 `'0'`/`'1'` characters per input byte, MSB first).
///
/// # Arguments
///
/// * `bytes` - Raw byte slice.
#[must_use]
pub fn str_bit_of(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() * 8);
    for &byte in bytes {
        for shift in (0..8_u8).rev() {
            out.push(if (byte >> shift) & 1 == 1 { b'1' } else { b'0' });
        }
    }
    out
}

/// Evaluates `FUNCTION BIT-TO-CHAR(bit_chars)` (packing 8 `'0'`/`'1'` characters per output byte).
///
/// # Arguments
///
/// * `bit_chars` - Non-empty bit-character slice whose length is a multiple of `8`.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `bit_chars` is empty, not a multiple of `8`, or contains non-bits.
pub fn str_bit_to_char(bit_chars: &[u8]) -> Result<Vec<u8>> {
    if bit_chars.is_empty() || !bit_chars.len().is_multiple_of(8) {
        return Err(ec_argument_function(
            "BIT-TO-CHAR",
            format!("len={}", bit_chars.len()),
            "bit string length must be a non-zero multiple of 8",
        ));
    }
    let mut out = Vec::with_capacity(bit_chars.len() / 8);
    for chunk in bit_chars.as_chunks::<8>().0 {
        let mut byte = 0_u8;
        for &b in chunk {
            let bit = match b {
                b'0' => 0_u8,
                b'1' => 1_u8,
                _ => {
                    return Err(ec_argument_function(
                        "BIT-TO-CHAR",
                        char::from(b).to_string(),
                        "bit string may only contain '0' and '1'",
                    ));
                }
            };
            byte = (byte << 1) | bit;
        }
        out.push(byte);
    }
    Ok(out)
}

/// Evaluates `FUNCTION HEX-OF(bytes)` (2 uppercase ASCII hex characters per input byte).
///
/// # Arguments
///
/// * `bytes` - Raw byte slice.
#[must_use]
pub fn str_hex_of(bytes: &[u8]) -> Vec<u8> {
    encode_hex_bytes(bytes, true)
}

/// Evaluates `FUNCTION HEX-TO-CHAR(hex_chars)` (decoding pairs of ASCII hex digits into raw bytes).
///
/// # Arguments
///
/// * `hex_chars` - Non-empty even-length hexadecimal character slice.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `hex_chars` is empty, has odd length, or contains non-hex characters.
pub fn str_hex_to_char(hex_chars: &[u8]) -> Result<Vec<u8>> {
    if hex_chars.is_empty() || !hex_chars.len().is_multiple_of(2) {
        return Err(ec_argument_function(
            "HEX-TO-CHAR",
            format!("len={}", hex_chars.len()),
            "hex string length must be a non-zero multiple of 2",
        ));
    }
    let mut out = Vec::with_capacity(hex_chars.len() / 2);
    for &[hi_b, lo_b] in hex_chars.as_chunks::<2>().0 {
        let (Some(hi), Some(lo)) = (decode_hex_nibble(hi_b), decode_hex_nibble(lo_b)) else {
            return Err(ec_argument_function(
                "HEX-TO-CHAR",
                String::from_utf8_lossy(&[hi_b, lo_b]).into_owned(),
                "invalid hexadecimal nibble",
            ));
        };
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

/// Evaluates ISO 2023 `FUNCTION CONVERT(input, spec)` (format conversion or alphabet translation).
///
/// # Arguments
///
/// * `input` - Source byte slice.
/// * `spec` - [`ConvertSpec`] (`Format { source, target }` or `Alphabet { from_chars, to_chars }`).
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `input` fails `source` decoding or `from_chars.len() != to_chars.len()`.
pub fn str_convert(input: &[u8], spec: ConvertSpec<'_>) -> Result<Vec<u8>> {
    match spec {
        ConvertSpec::Alphabet {
            from_chars,
            to_chars,
        } => {
            if from_chars.len() != to_chars.len() {
                return Err(ec_argument_function(
                    "CONVERT",
                    format!("{} != {}", from_chars.len(), to_chars.len()),
                    "source and target alphabets must have equal length",
                ));
            }
            let mut out = input.to_vec();
            for slot in &mut out {
                for (i, &src_c) in from_chars.iter().enumerate() {
                    if *slot == src_c {
                        *slot = to_chars.get(i).copied().unwrap_or(*slot);
                        break;
                    }
                }
            }
            Ok(out)
        }
        ConvertSpec::Format { source, target } => {
            let raw = match source {
                ConvertFormat::Alphanumeric => input.to_vec(),
                ConvertFormat::HexUpper | ConvertFormat::HexLower => str_hex_to_char(input)?,
                ConvertFormat::BitString => str_bit_to_char(input)?,
                ConvertFormat::Base64 => decode_base64(input)?,
            };
            Ok(match target {
                ConvertFormat::Alphanumeric => raw,
                ConvertFormat::HexUpper => encode_hex_bytes(&raw, true),
                ConvertFormat::HexLower => encode_hex_bytes(&raw, false),
                ConvertFormat::BitString => str_bit_of(&raw),
                ConvertFormat::Base64 => encode_base64(&raw),
            })
        }
    }
}

/// Compares `lhs` and `rhs` at an already-validated ISO 14651 `level` (`1..=4`).
///
/// # Arguments
///
/// * `lhs` - Left operand bytes.
/// * `rhs` - Right operand bytes.
/// * `collation` - Active [`CollatingTable`].
/// * `level` - Validated comparison level (`1..=4`).
#[must_use]
pub(super) fn standard_compare_valid_level(
    lhs: &[u8],
    rhs: &[u8],
    collation: CollatingTable<'_>,
    level: u8,
) -> CompareIndicator {
    let max_len = lhs.len().max(rhs.len());
    for i in 0..max_len {
        let a = lhs.get(i).copied().unwrap_or(b' ');
        let b = rhs.get(i).copied().unwrap_or(b' ');
        let wa = standard_level_key(a, level, collation);
        let wb = standard_level_key(b, level, collation);
        match wa.cmp(&wb) {
            Ordering::Less => return CompareIndicator::Less,
            Ordering::Greater => return CompareIndicator::Greater,
            Ordering::Equal => {}
        }
    }
    CompareIndicator::Equal
}

/// Evaluates ISO 2023 `FUNCTION STANDARD-COMPARE(lhs, rhs, collation, cultural_level)`.
///
/// # Arguments
///
/// * `lhs` - Left operand bytes.
/// * `rhs` - Right operand bytes.
/// * `collation` - Active [`CollatingTable`].
/// * `cultural_level` - Optional ISO 14651 comparison level (`1..=4`, defaults to `4`).
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `cultural_level` is outside `1..=4`.
pub fn str_standard_compare(
    lhs: &[u8],
    rhs: &[u8],
    collation: CollatingTable<'_>,
    cultural_level: Option<u8>,
) -> Result<CompareIndicator> {
    let level = cultural_level.unwrap_or(4);
    if !(1..=4).contains(&level) {
        return Err(ec_argument_function(
            "STANDARD-COMPARE",
            level.to_string(),
            "comparison level must lie in 1..=4",
        ));
    }
    Ok(standard_compare_valid_level(lhs, rhs, collation, level))
}
