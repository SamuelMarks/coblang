//! Category-by-category ISO COBOL `MOVE` engine with overlap-safe execution and `ALL` tiling.

/// Submodule `descriptors_and_dispatch` of `move_engine`.
mod descriptors_and_dispatch;
/// Submodule `numeric_and_float_decode` of `move_engine`.
mod numeric_and_float_decode;
/// Submodule `numeric_store` of `move_engine`.
mod numeric_store;

use coblang_common::{DigitCount, ScaleFactor};
use coblang_decimal::{FixedDecimal, OverpunchDialect};
use coblang_hir::{
    BinaryEndianness, FloatBinaryWidth, FloatDecimalWidth, HirDisplayStyle, HirFigurative, HirType,
    Signedness, TruncationPolicy,
};

pub use self::descriptors_and_dispatch::{
    decode_numeric_field, encode_ascii_into_float_field, execute_move, execute_move_overlapping,
    execute_move_overlapping_mode, execute_move_with_currency,
};
pub use self::numeric_and_float_decode::{format_field_for_display, format_float_for_ibm_display};
pub use self::numeric_store::{
    check_field_is_numeric, encode_zoned_negative_zero, is_zoned_negative_zero,
    store_decimal_to_field,
};

/// Complete runtime/compile-time field descriptor driving [`execute_move`] and [`format_field_for_display`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveFieldDesc {
    /// Resolved HIR storage type (`Alphanumeric`, `ZonedDecimal`, `PackedDecimal`, `BinaryInt`, `NumericEdited`, `Group`, etc.).
    pub ty: HirType,
    /// Active zoned overpunch dialect (`AsciiGnu`, `Cobol85Standard`, `EbcdicIbm`, `MicroFocus`).
    pub overpunch: OverpunchDialect,
    /// Active decimal separator byte (`b'.'` or `b','`).
    pub decimal_char: u8,
    /// Active currency picture character (`'$'` by default).
    pub currency_symbol: char,
    /// Numeric `DISPLAY` digit-width style (`GnuPrettyWidth` vs `IsoPicWidth`).
    pub display_style: HirDisplayStyle,
}

/// Source value supplied to [`execute_move`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveSource<'a> {
    /// Stored COBOL field bytes paired with its [`MoveFieldDesc`].
    Field {
        /// Raw source storage bytes.
        bytes: &'a [u8],
        /// Source field descriptor.
        desc: &'a MoveFieldDesc,
    },
    /// Pre-evaluated exact `FixedDecimal` literal or arithmetic result.
    Decimal(FixedDecimal),
    /// Raw alphanumeric/string literal bytes.
    AlphanumericLiteral(&'a [u8]),
    /// `NATIONAL` (`N"..."` / `NX"..."`) literal pre-normalized to UTF-16LE bytes.
    NationalLiteralUtf16Le(&'a [u8]),
    /// `UTF-8` (`U"..."` / `UX"..."`) literal UTF-8 bytes.
    Utf8Literal(&'a [u8]),
    /// Figurative constant (`ZERO`, `SPACE`, `HIGH-VALUE`, `LOW-VALUE`, `QUOTE`, `NULL`, `ALL "pat"`).
    Figurative(HirFigurative),
}

/// Overlap execution policy for `MOVE` within a shared storage buffer (`-fmove-ibm` vs ISO standard).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverlapMoveMode {
    /// ISO COBOL standard overlap-safe `MOVE` (snapshots source before writing destination).
    IsoSafe,
    /// IBM mainframe byte-by-byte forward `MVC` overlap (`-fmove-ibm`).
    IbmDestructive,
}

/// Strongly-typed floating-point width selector for `decode_float_field`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FloatFieldKind {
    /// IEEE-754 binary floating-point (`COMP-1`, `COMP-2`, `FLOAT-EXTENDED`).
    Binary(FloatBinaryWidth),
    /// IEEE-754 decimal floating-point (`FLOAT-DECIMAL-16`, `FLOAT-DECIMAL-34`).
    Decimal(FloatDecimalWidth),
}

/// Unpacked `HirType::BinaryInt` storage and `PICTURE` attributes for `DISPLAY` formatting.
#[derive(Debug, Clone, Copy)]
struct BinaryIntDisplaySpec {
    /// Storage width in bytes.
    byte_width: u8,
    /// Declared `PICTURE` digit count.
    digits: DigitCount,
    /// Declared `PICTURE` decimal scale factor.
    scale: ScaleFactor,
    /// Declared [`Signedness`].
    sign: Signedness,
    /// Storage [`BinaryEndianness`].
    endian: BinaryEndianness,
    /// Active [`TruncationPolicy`].
    trunc: TruncationPolicy,
}
