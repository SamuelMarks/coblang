//! Pure-Rust runtime execution engine for `MOVE`, `INITIALIZE`, 38/76-digit `FixedDecimal` arithmetic,
//! relational comparisons, `IS NUMERIC`/`ALPHABETIC` class checks, and `DISPLAY`/`HEX-OF` staging.

/// Submodule `bounds_and_decimal_ext` of `field_ops`.
mod bounds_and_decimal_ext;
/// Submodule `eval_stack` of `field_ops`.
mod eval_stack;
/// Submodule `init_and_bounds` of `field_ops`.
mod init_and_bounds;
/// Submodule `move_and_compare` of `field_ops`.
mod move_and_compare;

use coblang_decimal::{
    ArithmeticDialectMode, Decimal128Bid, FixedDecimal, FloatBinary128, SizeErrorStatus,
};
use coblang_hir::{DataCategory, FloatBinaryWidth, HirFigurative};
use coblang_pic::MoveFieldDesc;

#[cfg(test)]
use self::bounds_and_decimal_ext::apply_init_entry_streaming;
pub use self::bounds_and_decimal_ext::{
    evaluate_based_pointer, evaluate_odo_bound, evaluate_refmod_bound, evaluate_subscript_bound,
    format_non_numeric_error, runtime_sort_table,
};
pub use self::eval_stack::{
    runtime_check_class, runtime_check_custom_class, runtime_compare_alphanumeric,
    utf8_refmod_byte_length, utf8_refmod_byte_offset,
};
pub use self::move_and_compare::{
    collation_extreme_bytes, collation_extreme_bytes_for_style, rounding_from_abi_code,
    rounding_to_abi_code, runtime_compare_alphanumeric_ex, runtime_execute_move,
    swap_utf16be_to_le,
};

/// Source operand kind passed across the runtime `MOVE` / `INITIALIZE` / `COMPARE` boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuntimeMoveSourceKind {
    /// Stored COBOL field (`bytes` + `RuntimeFieldSpec`).
    Field,
    /// Raw alphanumeric literal bytes.
    AlphanumericLiteral,
    /// Figurative `ZERO`.
    FigZero,
    /// Figurative `SPACE`.
    FigSpace,
    /// Figurative `HIGH-VALUE`.
    FigHigh,
    /// Figurative `LOW-VALUE`.
    FigLow,
    /// Figurative `QUOTE`.
    FigQuote,
    /// Figurative `NULL`.
    FigNull,
    /// Figurative `ALL <pattern>` (`bytes` holds pattern).
    FigAll,
    /// Exact ASCII decimal constant (`[+|-]digits[.digits]`).
    DecimalAscii,
    /// `NATIONAL` (`N"..."` / `NX"..."`) UTF-16BE literal bytes.
    NationalLiteral,
    /// `UTF-8` (`U"..."` / `UX"..."`) UTF-8 literal bytes.
    Utf8Literal,
}

/// Binary arithmetic operator evaluated on [`DecimalEvalStack`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecimalArithOp {
    /// `lhs + rhs`.
    Add,
    /// `lhs - rhs`.
    Sub,
    /// `lhs * rhs`.
    Mul,
    /// `lhs / rhs` at 38 fractional digits.
    Div,
    /// `lhs ** rhs` at 38 fractional digits.
    Pow,
}

/// Relational operator for runtime decimal and alphanumeric comparisons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelCmpOp {
    /// `=`.
    Eq,
    /// `<>`.
    Ne,
    /// `<`.
    Lt,
    /// `<=`.
    Le,
    /// `>`.
    Gt,
    /// `>=`.
    Ge,
}

/// Built-in COBOL class condition kind (`IS NUMERIC` / `IS ALPHABETIC*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClassTestKind {
    /// `IS NUMERIC`.
    Numeric,
    /// `IS ALPHABETIC` (`'A'..='Z'`, `'a'..='z'`, `' '`).
    Alphabetic,
    /// `IS ALPHABETIC-LOWER` (`'a'..='z'`, `' '`).
    AlphabeticLower,
    /// `IS ALPHABETIC-UPPER` (`'A'..='Z'`, `' '`).
    AlphabeticUpper,
    /// Pre-COBOL-85 (`COBOL-60`..=`COBOL-74`) `IS ALPHABETIC` (`'A'..='Z'`, `' '` only).
    AlphabeticPre85,
}

/// Controls in-place `ADD`/`SUBTRACT` sign-preservation and `COMP-3` byte-capacity semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NegZeroPolicy {
    /// Normalize zero results to `+0` (`'0'` / `'{'` / `'+'`).
    NormalizePositiveZero,
    /// Preserve `-0` (`'p'`) when target already held `-0` and unrounded result is `0`.
    PreserveExistingNegZero,
    /// Use full `2 * byte_len - 1` BCD nibble capacity on even-digit `COMP-3` (`cob_add_packed_int`).
    PackedIntByteCapacity,
}

/// Borrowed alphanumeric/integer comparison operand bundling source kind, payload bytes, and optional field spec.
#[derive(Debug)]
pub struct AlphaCmpOperand<'a> {
    /// Source representation kind.
    pub kind: RuntimeMoveSourceKind,
    /// Backing storage or literal bytes.
    pub bytes: &'a [u8],
    /// Optional serialized `RuntimeFieldSpec` (`&[]` when non-field).
    pub spec_bytes: &'a [u8],
}

/// Outcome of [`DecimalEvalStack::divide_remainder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DivRemOutcome {
    /// Updated quotient bytes (`None` when quotient must remain untouched on `SIZE ERROR`).
    pub quotient_bytes: Option<Vec<u8>>,
    /// Updated remainder bytes (`None` when remainder must remain untouched on `SIZE ERROR`).
    pub remainder_bytes: Option<Vec<u8>>,
    /// Resulting size-error status (`Exact`, `Overflowed`, or `DivisionByZero`).
    pub status: SizeErrorStatus,
}

/// Raw operand metadata retained for `GnuCOBOL` `-ffast-compare` relational comparisons (`0208`).
#[derive(Debug, Clone, Copy)]
enum FastCompareOperand {
    /// Unsigned `USAGE DISPLAY` (`ZonedDecimal`) field of `1..=38` bytes.
    UnsignedZoned {
        /// Declared digit count (`1..=38`).
        digits: u8,
        /// Declared `PICTURE` scale factor.
        scale: i16,
        /// Raw field bytes in `raw[..digits]`.
        raw: [u8; 38],
    },
    /// Unscaled integer `0` literal (`push_ascii(b"0")`).
    IntZeroLiteral,
}

/// Typed intermediate operand on [`DecimalEvalStack`].
#[derive(Debug, Clone)]
enum EvalStackItem {
    /// Exact fixed-point decimal operand.
    Decimal {
        /// Parsed or decoded fixed-point value.
        val: FixedDecimal,
        /// Optional `-ffast-compare` raw `USAGE DISPLAY` / integer-zero metadata.
        fast_cmp: Option<FastCompareOperand>,
    },
    /// Scientific literal or expression keeping full `f64`, `binary128`, `BID128`, and high-precision decimal representations.
    SciExpr {
        /// 64-bit IEEE binary approximation.
        f64_val: f64,
        /// 128-bit IEEE binary approximation.
        f128_val: FloatBinary128,
        /// 128-bit IEEE decimal floating-point value.
        d128_val: Decimal128Bid,
        /// High-precision intermediate [`FixedDecimal`] when exponent fits within `[-76, 76]`.
        exact_dec: Option<FixedDecimal>,
    },
    /// IEEE 754 binary floating-point field or intermediate (`COMP-1`, `COMP-2`, `FLOAT-EXTENDED`).
    FloatBin {
        /// Binary float width.
        width: FloatBinaryWidth,
        /// 64-bit value when `Bits32` or `Bits64`.
        f64_val: f64,
        /// 128-bit value when `Bits128`.
        f128_val: FloatBinary128,
        /// `true` when `GnuCOBOL` `1e-7` relative float equality tolerance applies.
        gnu_tolerance: bool,
    },
    /// IEEE 754-2008 decimal floating-point field or intermediate (`FLOAT-DECIMAL-16`, `FLOAT-DECIMAL-34`).
    FloatDec {
        /// 34-digit decimal floating-point value.
        d128_val: Decimal128Bid,
    },
}

/// Exact 38/76-digit and IEEE-754 floating-point RPN evaluation stack for `ADD`, `SUBTRACT`,
/// `MULTIPLY`, `DIVIDE`, `COMPUTE`, and numeric `IF`.
#[derive(Debug)]
pub struct DecimalEvalStack {
    /// Stack of typed intermediate [`EvalStackItem`] operands.
    values: Vec<EvalStackItem>,
    /// Sticky size-error status latched across expression evaluation (`DivisionByZero`, `Overflowed`, `InvalidExponent`).
    sticky_status: Option<SizeErrorStatus>,
    /// Active intermediate precision mode (`Default` vs `Osvs`).
    arith_mode: ArithmeticDialectMode,
    /// Largest operand scale seen in the current expression (used under `Osvs`).
    max_operand_scale: i16,
    /// Target `(scale, is_rounded)` hint for `Osvs` division intermediate precision.
    osvs_target: (i16, bool),
    /// Whether `GnuCOBOL` `-ffast-compare` raw byte ordering on matching unsigned `DISPLAY` fields is active.
    fast_compare: bool,
}

/// Cached `f64` bit pattern of the most recent `FloatBinary`-to-fixed-decimal conversion's unscaled mantissa.
static LAST_FLOAT_TO_DEC_F64_BITS: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Resets [`LAST_FLOAT_TO_DEC_F64_BITS`] to `0.0` at run-unit initialization and teardown.
pub(crate) fn reset_float_dec_register() {
    LAST_FLOAT_TO_DEC_F64_BITS.store(0, core::sync::atomic::Ordering::Relaxed);
}

/// Staging buffer accumulating formatted `DISPLAY` items without stack `alloca`s.
#[derive(Debug, Default)]
pub struct DisplayStagingBuffer {
    /// Accumulated output bytes for the active `DISPLAY` statement.
    buf: Vec<u8>,
}

/// Validated owned source value inside [`StagedInitReplacement`].
#[derive(Debug, Clone)]
pub enum OwnedReplacementSource {
    /// Stored COBOL field (`bytes` + validated `MoveFieldDesc`).
    Field {
        /// Snapshot of stored field bytes.
        bytes: Vec<u8>,
        /// Decoded field descriptor.
        desc: MoveFieldDesc,
    },
    /// Raw alphanumeric literal bytes.
    AlphanumericLiteral(Vec<u8>),
    /// `NATIONAL` UTF-16LE replacement literal bytes.
    NationalLiteralUtf16Le(Vec<u8>),
    /// `UTF-8` replacement literal bytes.
    Utf8Literal(Vec<u8>),
    /// Figurative constant (`ZERO`, `SPACE`, `HIGH-VALUE`, `LOW-VALUE`, `QUOTE`, `NULL`, `ALL`).
    Figurative(HirFigurative),
    /// Parsed `FixedDecimal` constant.
    Decimal(FixedDecimal),
}

/// Owned `INITIALIZE ... REPLACING` staging entry.
#[derive(Debug, Clone)]
pub struct StagedInitReplacement {
    /// Target [`DataCategory`].
    pub category: DataCategory,
    /// Validated source operand.
    pub source: OwnedReplacementSource,
}

/// Staging state for `INITIALIZE` `REPLACING` clauses + plan execution.
#[derive(Debug, Default)]
pub struct InitStagingState {
    /// Staged `REPLACING` rules for the next `execute_plan` call.
    replacements: Vec<StagedInitReplacement>,
}

/// Severity disposition when a runtime `EC-BOUND-*` check detects an out-of-bounds value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuntimeBoundFailureMode {
    /// Non-fatal ISO `>>TURN` check: record `EC-BOUND-*` in run-unit state and continue execution.
    RecordOnly,
    /// Fatal `-debug` / `$SET BOUND` / `$SET SSRANGE` check: emit stderr diagnostic and terminate with exit `1`.
    FatalAbort,
}

/// Result of evaluating a runtime `EC-BOUND-*` check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoundCheckDisposition {
    /// Tested value satisfied all declared bounds.
    Pass,
    /// Out-of-bounds value recorded non-fatally under [`RuntimeBoundFailureMode::RecordOnly`].
    RecordedNonFatal(&'static str),
    /// Out-of-bounds value formatted to `err_out` under [`RuntimeBoundFailureMode::FatalAbort`].
    FatalAbortExitOne(&'static str),
}

/// Optional explicit length operand for runtime `(offset : [length])` reference-modification checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RefModLengthArg {
    /// `(offset :)` — length defaults to remaining units through the end of the item.
    Omitted,
    /// `(offset : length)` — explicit 1-based length operand (`length >= 1`).
    Explicit(i64),
    /// `(offset : length)` with `ref-mod-zero-length` enabled (`length >= 0`).
    ExplicitZeroAllowed(i64),
}

/// Unit tests for `field_ops`.
#[cfg(test)]
mod tests;
