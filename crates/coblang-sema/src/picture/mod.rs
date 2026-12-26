//! Clean-room COBOL `PICTURE` parser, validator, and `PicEditOp` bytecode compiler.

/// Submodule `scanner_and_rules` of `picture`.
mod scanner_and_rules;
/// Submodule `usage_and_bytecode` of `picture`.
mod usage_and_bytecode;

use coblang_common::SourceSpan;
use coblang_hir::{NumericSignSpec, PicEditOp, Signedness};
use coblang_syntax::ast::{
    BlankWhenZeroMode, DecimalPointKind, JustificationMode, SignClause, SignPlacement,
    SignSeparation, UsageKind,
};

#[cfg(test)]
use self::scanner_and_rules::try_parse_large_vendor_picture;
pub use self::scanner_and_rules::{
    compile_elementary_type, compile_elementary_type_with_cobol60, parse_picture_string,
};
#[cfg(test)]
use self::usage_and_bytecode::{comp_x_alpha_digit_capacity, compute_comp_x_numeric_byte_width};

/// Single compiled `CURRENCY SIGN IS <lit> [WITH PICTURE SYMBOL <sym>]` binding in [`PictureContext`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrencySymbolEntry {
    /// Single-character symbol matched in `PICTURE` strings (e.g. `'$'`, `'@'`, `'&'`).
    pub pic_symbol: char,
    /// Inline byte buffer of the displayed currency string (up to 23 bytes).
    pub sign_bytes: [u8; 23],
    /// Active byte length inside `sign_bytes` (`1..=23`).
    pub sign_len: u8,
}

/// Environment parameters governing `PICTURE` interpretation in the current unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PictureContext {
    /// Active decimal separator (`Period` vs `Comma`).
    pub decimal_point: DecimalPointKind,
    /// Active primary currency picture symbol (`'$'` by default).
    pub currency_symbol: char,
    /// Fixed-capacity table of declared `SPECIAL-NAMES` currency symbols (up to 8).
    pub currencies: [CurrencySymbolEntry; 8],
    /// Number of active entries in `currencies` (`0` uses `currency_symbol` single-char fallback).
    pub currency_count: u8,
}

/// Bundled Data Division item clauses paired with `PICTURE` during elementary type compilation.
#[derive(Debug, Clone, Copy)]
pub struct ElementaryClauses<'a> {
    /// Optional raw `PICTURE` character-string and its span.
    pub raw_pic: Option<(&'a str, SourceSpan)>,
    /// Span of the enclosing data entry.
    pub entry_span: SourceSpan,
    /// Active `DECIMAL-POINT` and `CURRENCY` context.
    pub pic_ctx: PictureContext,
    /// Optional explicit or group-inherited `USAGE`.
    pub usage: Option<&'a UsageKind>,
    /// Optional explicit `SIGN` clause.
    pub sign_clause: Option<SignClause>,
    /// `JUSTIFIED` mode.
    pub justified: JustificationMode,
    /// `BLANK WHEN ZERO` mode.
    pub blank_zero: BlankWhenZeroMode,
}

/// Variable-length `L` indicator status of a [`ParsedPicture`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PicVariableLength {
    /// Fixed-length `PICTURE` string (no `'L'` indicator).
    Fixed,
    /// Valid leading `'L'` variable-length indicator at index `0`.
    LeadingL,
    /// Invalid non-leading `'L'` indicator (`idx > 0`).
    MisplacedL,
}

/// Intermediate classification of an expanded `PICTURE` string prior to `USAGE` combination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPicture {
    /// Compiled editing/slot operations.
    pub ops: Vec<PicEditOp>,
    /// Total display character/byte positions.
    pub display_len: u32,
    /// Total numeric digit positions (`9`, `Z`, `*`, floating sign/currency digits).
    pub digit_positions: u32,
    /// Effective decimal scale (`-38..=38`).
    pub scale: i16,
    /// Whether `S` or editing signs (`+`, `-`, `CR`, `DB`) are present.
    pub signed: Signedness,
    /// Dominant character class.
    pub kind: PictureFlavor,
    /// ISO 2023 `'L'` variable-length status.
    pub var_len: PicVariableLength,
}

/// Syntactic category of a `PICTURE` string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureFlavor {
    /// Pure `A(...)`.
    Alphabetic,
    /// Pure `X(...)` or mixed `A`/`X`/`9` without editing symbols.
    Alphanumeric,
    /// `A`/`X`/`9` combined with `B`, `0`, or `/`.
    AlphanumericEdited,
    /// Pure `[S][P...]9(...)[V9(...)][P...]`.
    Numeric,
    /// Numeric with editing symbols (`Z`, `*`, `.`, `,`, `+`, `-`, `CR`, `DB`, `$`, `B`, `0`, `/`).
    NumericEdited,
    /// Pure `N(...)`.
    National,
    /// `N` with `B`, `0`, `/`.
    NationalEdited,
    /// Pure `U(...)`.
    Utf8,
    /// Pure `1(...)` bit/boolean.
    Bit,
}

/// Maps a syntactic [`SignClause`] to its HIR [`NumericSignSpec`].
///
/// # Arguments
///
/// * `sc` - Parsed `SIGN IS` clause.
#[must_use]
pub(crate) const fn map_sign_clause(sc: SignClause) -> NumericSignSpec {
    match (sc.placement, sc.separation) {
        (SignPlacement::Trailing, SignSeparation::Embedded) => NumericSignSpec::EmbeddedTrailing,
        (SignPlacement::Leading, SignSeparation::Embedded) => NumericSignSpec::EmbeddedLeading,
        (SignPlacement::Trailing, SignSeparation::SeparateCharacter) => {
            NumericSignSpec::SeparateTrailing
        }
        (SignPlacement::Leading, SignSeparation::SeparateCharacter) => {
            NumericSignSpec::SeparateLeading
        }
    }
}

/// Bitmask flags tracking seen symbols and emitted errors inside `validate_numeric_edited_ops`.
const NE_SEEN_Z: u16 = 1 << 0;

/// Seen `*` suppression op.
const NE_SEEN_STAR: u16 = 1 << 1;

/// Seen `9` digit slot.
const NE_SEEN_9: u16 = 1 << 2;

/// Seen decimal point (`V` or `.`).
const NE_SEEN_DEC: u16 = 1 << 3;

/// Seen floating currency symbol.
const NE_SEEN_FLOAT_CUR: u16 = 1 << 4;

/// Seen simple insertion (`B`, `0`, `/`).
const NE_SEEN_SIMPLE_INS: u16 = 1 << 5;

/// Seen trailing fixed currency symbol.
const NE_SEEN_TRAIL_CUR: u16 = 1 << 6;

/// Already emitted `Z`+`*` conflict diagnostic.
const NE_REP_Z_STAR: u16 = 1 << 7;

/// Already emitted floating-after-`9` diagnostic.
const NE_REP_FLOAT_9: u16 = 1 << 8;

/// Already emitted `Z`/`*`-after-floating-currency diagnostic.
const NE_REP_Z_CUR: u16 = 1 << 9;

/// Already emitted fixed-currency ordering diagnostic.
const NE_REP_FIXED_CUR: u16 = 1 << 10;

/// Zero-suppression fill symbol in a numeric-edited `PICTURE` string.
#[derive(Clone, Copy)]
enum SuppressionSymbol {
    /// Blank-fill zero suppression (`Z`).
    SpaceZ,
    /// Check-protect asterisk suppression (`*`).
    Asterisk,
}

/// Precomputed per-string character totals for `scan_single_pic_char`.
#[derive(Debug, Clone, Copy)]
struct PicCharEnv {
    /// Decimal point character.
    dec_ch: char,
    /// Grouping separator character.
    grp_ch: char,
    /// Active [`PictureContext`] including multi-currency table.
    ctx: PictureContext,
    /// Expanded string length.
    total_len: usize,
    /// Total `'+'` count.
    total_plus: usize,
    /// Total `'-'` count.
    total_minus: usize,
    /// Total currency symbol count.
    total_cur: usize,
    /// Number of distinct currency picture symbols encountered in this `PICTURE`.
    distinct_cur: u8,
    /// Clause span.
    span: SourceSpan,
}

/// Bitflag for `'A'` seen in `PICTURE`.
const PIC_A: u16 = 1 << 0;

/// Bitflag for `'X'` seen in `PICTURE`.
const PIC_X: u16 = 1 << 1;

/// Bitflag for `'9'` seen in `PICTURE`.
const PIC_9: u16 = 1 << 2;

/// Bitflag for `'N'` seen in `PICTURE`.
const PIC_N: u16 = 1 << 3;

/// Bitflag for `'U'` seen in `PICTURE`.
const PIC_U: u16 = 1 << 4;

/// Bitflag for `'1'` seen in `PICTURE`.
const PIC_BIT: u16 = 1 << 5;

/// Bitflag for `B`, `0`, or `/` seen in `PICTURE`.
const PIC_SIMPLE_INS: u16 = 1 << 6;

/// Bitflag for numeric editing (`Z`, `*`, `.`, `,`, `+`, `-`, `CR`, `DB`, `$`).
const PIC_NUM_EDIT: u16 = 1 << 7;

/// Bitflag for any sign indicator (`S`, `+`, `-`, `CR`, `DB`).
const PIC_SIGN: u16 = 1 << 8;

/// Bitflag for explicit `'S'`.
const PIC_S: u16 = 1 << 9;

/// Bitflag for decimal point (`V` or `.`/`,`).
const PIC_DEC: u16 = 1 << 10;

/// Bitflag for ISO 2023 `'L'` variable-length symbol.
const PIC_L: u16 = 1 << 11;

/// Bitflag for `'L'` appearing after index `0`.
const PIC_L_BAD_POS: u16 = 1 << 12;

/// Mutable accumulator used while scanning expanded `PICTURE` characters.
#[derive(Debug, Default)]
struct PicScanState {
    /// Compiled editing ops.
    ops: Vec<PicEditOp>,
    /// Display byte/char count.
    display_len: u32,
    /// Digit slots before decimal point.
    int_digits: u32,
    /// Digit slots after decimal point.
    frac_digits: u32,
    /// Leading `P` scaling count.
    leading_p: i16,
    /// Trailing `P` scaling count.
    trailing_p: i16,
    /// Packed `PIC_*` bitflags.
    flags: u16,
    /// Count of floating `+` occurrences.
    floating_plus: u32,
    /// Count of floating `-` occurrences.
    floating_minus: u32,
    /// Count of floating currency occurrences.
    floating_cur: u32,
}

/// Hard safeguard cap on total expanded `PICTURE` characters (`65_535`).
const MAX_EXPANDED_PICTURE_LEN: usize = 65_535;

/// Vendor raw binary usage variant (`COMP-X` vs `COMP-N`).
#[derive(Clone, Copy)]
enum CompXUsageVariant {
    /// Big-endian `COMP-X` (8-byte display width = 19 digits).
    CompX,
    /// Native-endian `COMP-N` (8-byte display width = 20 digits).
    CompN,
}

#[cfg(test)]
use coblang_diag::{
    BinarySizePolicy, DiagnosticSink, DialectConfig, SymbolInterner, TruncationMode,
};
#[cfg(test)]
use coblang_hir::HirType;
#[cfg(test)]
use coblang_syntax::ast::{
    Cobol60ClassKind, Cobol60EditKind, Cobol60ElementarySpec, Cobol60PointDirection,
    Cobol60PointUnit, Cobol60SignPresence, Cobol60SizeUnit, SpecialNamesParagraph,
};

/// Unit tests for `picture`.
#[cfg(test)]
mod tests;
