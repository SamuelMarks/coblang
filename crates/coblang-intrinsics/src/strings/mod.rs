//! String, numeric parsing (`NUMVAL*`), base/bit/hex/format conversion, and collation intrinsics (`Milestone M12`).

/// Submodule `numval_and_radix` of `strings`.
mod numval_and_radix;
/// Submodule `text_and_collation` of `strings`.
mod text_and_collation;

pub use self::numval_and_radix::{str_locale_compare, str_numval_salvage, str_stored_char_length};
pub use self::text_and_collation::{
    str_baseconvert, str_bit_of, str_bit_to_char, str_boolean_of_integer, str_byte_length,
    str_char, str_concat, str_concatenate, str_convert, str_find_string, str_hex_of,
    str_hex_to_char, str_integer_of_boolean, str_length, str_length_an, str_lower_case, str_numval,
    str_numval_c, str_numval_f, str_ord, str_reverse, str_standard_compare, str_substitute,
    str_substitute_case, str_substitute_with_rules, str_test_numval, str_test_numval_c,
    str_test_numval_f, str_trim, str_trim_seq, str_trim_set, str_upper_case,
};

/// Maximum bit width accepted by `BOOLEAN-OF-INTEGER` and `INTEGER-OF-BOOLEAN` (`256` bits).
pub const MAX_BOOLEAN_BIT_WIDTH: usize = 256;

/// Character-counted item descriptor for `FUNCTION LENGTH`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeasuredItem<'a> {
    /// Single-byte alphanumeric/alphabetic item (`1` character per byte).
    Alphanumeric(&'a [u8]),
    /// `USAGE NATIONAL` UTF-16 item (`1` national character unit per `2` bytes).
    NationalUtf16(&'a [u8]),
    /// `UTF-8` string item counted by Unicode scalar values.
    Utf8(&'a str),
}

/// Active single-byte collating sequence for `CHAR`, `ORD`, and `STANDARD-COMPARE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollatingTable<'a> {
    /// Native ASCII / ISO-646 identity ordering (`0x00..=0xFF` -> ordinals `1..=256`).
    NativeAscii,
    /// Custom 256-entry alphabet mapping `0`-based ordinal index to its character byte.
    Custom(&'a [u8; 256]),
}

/// Trim side selector for `FUNCTION TRIM`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrimDirection {
    /// Strip both leading and trailing pad characters (default).
    Both,
    /// Strip leading pad characters only (`LEADING`).
    Leading,
    /// Strip trailing pad characters only (`TRAILING`).
    Trailing,
}

/// Case-matching policy for `FIND-STRING`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaseSensitivity {
    /// Exact byte/character match.
    Sensitive,
    /// ASCII case-insensitive match (`ANYCASE` under ASCII/UTF-8 execution charset).
    Insensitive,
    /// IBM EBCDIC case-insensitive match (`ANYCASE` under `-finternal-ebcdic` / `-fexec-charset=ibm1140`).
    InsensitiveEbcdic,
}

/// Match-selection mode for ISO 2023 `FUNCTION FIND-STRING`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FindStringMode {
    /// First non-overlapping substring occurrence (`FIRST` / default).
    First,
    /// Last substring occurrence (`LAST`).
    Last,
    /// Specific `1`-based reverse occurrence count from the end (`LAST [START] AFTER k` -> `k + 1`).
    LastOccurrence(usize),
    /// Specific `1`-based non-overlapping occurrence count (`>= 1`).
    Occurrence(usize),
    /// First position matching any single character in pattern (`ANY`).
    AnyChar,
    /// Count of all non-overlapping substring occurrences (`ALL`).
    AllCount,
}

/// Strongly-typed configuration for `FUNCTION FIND-STRING`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FindStringSpec {
    /// Substring / character match mode (`FIRST`, `LAST`, `ANY`, `ALL`, or `n`-th occurrence).
    pub mode: FindStringMode,
    /// Case-matching mode (`Sensitive` vs `Insensitive`).
    pub case_mode: CaseSensitivity,
    /// `AFTER` 1-based byte offset (`0` searches from the start of the subject).
    pub after_pos: usize,
}

/// Case policy for currency and `CR`/`DB` matching in `NUMVAL-C` and `TEST-NUMVAL-C`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CurrencyCasePolicy {
    /// Exact case match required.
    ExactCase,
    /// Case-insensitive currency and `CR`/`DB` match (`ANYCASE`).
    AnyCase,
}

/// Validated radix (`2..=36`) for ISO 2023 `FUNCTION BASECONVERT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NumericBase(u8);

/// Supported data representation formats for ISO 2023 `FUNCTION CONVERT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConvertFormat {
    /// Raw alphanumeric / byte representation (`ANUM` / `BYTE`).
    Alphanumeric,
    /// Uppercase hexadecimal text (`HEX` / `HEXADECIMAL`).
    HexUpper,
    /// Lowercase hexadecimal text (`HEX-LOWER`).
    HexLower,
    /// RFC 4648 `Base64` text (`BASE64`).
    Base64,
    /// ASCII `'0'`/`'1'` bit-character representation (`BIT`).
    BitString,
}

/// Operation selector for `FUNCTION CONVERT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvertSpec<'a> {
    /// ISO 2023 representation conversion between `source` and `target` formats.
    Format {
        /// Input encoding format of argument-1.
        source: ConvertFormat,
        /// Desired output encoding format.
        target: ConvertFormat,
    },
    /// 1-to-1 character translation (`from_chars.len() == to_chars.len()`).
    Alphabet {
        /// Source character set.
        from_chars: &'a [u8],
        /// Replacement character set aligned by index.
        to_chars: &'a [u8],
    },
}

/// Canonical 1-character ordering outcome returned by `STANDARD-COMPARE` and `LOCALE-COMPARE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompareIndicator {
    /// Left operand precedes right operand (`"<"`).
    Less,
    /// Operands compare equal (`"="`).
    Equal,
    /// Left operand follows right operand (`">"`).
    Greater,
}

/// Per-pair occurrence modifier for ISO/IEC 1989:2023 `FUNCTION SUBSTITUTE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubstituteOccurrence {
    /// Replace every non-overlapping match (`ALL`, default).
    All,
    /// Replace only the first match (`FIRST`).
    First,
    /// Replace only the last match (`LAST`).
    Last,
}

/// Per-pair substitution rule for ISO/IEC 1989:2023 `FUNCTION SUBSTITUTE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubstituteRule<'a> {
    /// Non-empty search byte slice.
    pub search: &'a [u8],
    /// Replacement byte slice.
    pub replacement: &'a [u8],
    /// Case sensitivity (`Sensitive` vs `Insensitive` / `ANYCASE`).
    pub case_mode: CaseSensitivity,
    /// Occurrence selector (`All`, `First`, or `Last`).
    pub occurrence: SubstituteOccurrence,
}

/// Policy governing whether `+`/`-` is mandatory after `E` in floating-point numeric strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExponentSignPolicy {
    /// Strict ISO `TEST-NUMVAL-F` syntax requiring `+` or `-` after `E`.
    RequireSign,
    /// Relaxed `NUMVAL-F` syntax allowing unsigned exponents (`"123.456E2"`).
    OptionalSign,
}
