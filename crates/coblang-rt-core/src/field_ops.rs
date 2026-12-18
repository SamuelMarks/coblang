//! Pure-Rust runtime execution engine for `MOVE`, `INITIALIZE`, 38/76-digit `FixedDecimal` arithmetic,
//! relational comparisons, `IS NUMERIC`/`ALPHABETIC` class checks, and `DISPLAY`/`HEX-OF` staging.

use core::cmp::Ordering;
use std::io::Write;

use coblang_common::{CoblangError, DigitCount, Result, ScaleFactor};
use coblang_decimal::{
    ArithmeticDialectMode, Codepage, Decimal64Bid, Decimal128Bid, FixedDecimal, FloatBinary128,
    HighOrderPolicy, OverpunchDialect, RoundingMode, SignednessPolicy, SizeErrorStatus,
    UnmappedCharPolicy, transcode_bytes,
};
use coblang_hir::{
    DataCategory, FloatBinaryWidth, FloatDecimalWidth, HirDisplayStyle, HirFigurative,
    HirSortDirection, HirType, NumericSignSpec, Signedness,
};
use coblang_pic::{
    InitTargetField, InitializeSpec, MoveFieldDesc, MoveSource, check_field_is_numeric,
    decode_numeric_field, encode_zoned_negative_zero, execute_initialize, execute_move,
    format_field_for_display, is_zoned_negative_zero, store_decimal_to_field,
};

use crate::LineAdvancing;
use crate::desc_codec::{
    DecodedTableSortPlan, FillerMembership, RedefinesMembership, RuntimeTableSortKey,
    decode_field_spec, decode_init_plan, decode_table_sort_plan,
};
use crate::exceptions::SizeOverflowCause;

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

impl RuntimeMoveSourceKind {
    /// Decodes a C-ABI source kind integer (`0..=11`).
    ///
    /// # Arguments
    ///
    /// * `code` - Raw ABI integer code.
    #[must_use]
    pub const fn from_abi_code(code: i32) -> Self {
        match code {
            0 => Self::Field,
            2 => Self::FigZero,
            3 => Self::FigSpace,
            4 => Self::FigHigh,
            5 => Self::FigLow,
            6 => Self::FigQuote,
            7 => Self::FigNull,
            8 => Self::FigAll,
            9 => Self::DecimalAscii,
            10 => Self::NationalLiteral,
            11 => Self::Utf8Literal,
            _ => Self::AlphanumericLiteral,
        }
    }

    /// Encodes this source kind into its C-ABI integer representation.
    #[must_use]
    pub const fn to_abi_code(self) -> i32 {
        match self {
            Self::Field => 0,
            Self::AlphanumericLiteral => 1,
            Self::FigZero => 2,
            Self::FigSpace => 3,
            Self::FigHigh => 4,
            Self::FigLow => 5,
            Self::FigQuote => 6,
            Self::FigNull => 7,
            Self::FigAll => 8,
            Self::DecimalAscii => 9,
            Self::NationalLiteral => 10,
            Self::Utf8Literal => 11,
        }
    }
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

impl DecimalArithOp {
    /// Decodes a C-ABI binary arithmetic opcode (`0..=4`).
    ///
    /// # Arguments
    ///
    /// * `code` - Raw opcode integer.
    #[must_use]
    pub const fn from_abi_code(code: i32) -> Self {
        match code {
            1 => Self::Sub,
            2 => Self::Mul,
            3 => Self::Div,
            4 => Self::Pow,
            _ => Self::Add,
        }
    }

    /// Encodes this binary arithmetic operator into its C-ABI opcode.
    #[must_use]
    pub const fn to_abi_code(self) -> i32 {
        match self {
            Self::Add => 0,
            Self::Sub => 1,
            Self::Mul => 2,
            Self::Div => 3,
            Self::Pow => 4,
        }
    }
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

impl RelCmpOp {
    /// Decodes a C-ABI relational operator code (`0..=5`).
    ///
    /// # Arguments
    ///
    /// * `code` - Raw relational opcode.
    #[must_use]
    pub const fn from_abi_code(code: i32) -> Self {
        match code {
            1 => Self::Ne,
            2 => Self::Lt,
            3 => Self::Le,
            4 => Self::Gt,
            5 => Self::Ge,
            _ => Self::Eq,
        }
    }

    /// Encodes this relational operator into its C-ABI integer code.
    #[must_use]
    pub const fn to_abi_code(self) -> i32 {
        match self {
            Self::Eq => 0,
            Self::Ne => 1,
            Self::Lt => 2,
            Self::Le => 3,
            Self::Gt => 4,
            Self::Ge => 5,
        }
    }

    /// Evaluates `ord` against this relational operator.
    ///
    /// # Arguments
    ///
    /// * `ord` - [`Ordering`] of `lhs` vs `rhs`.
    #[must_use]
    pub const fn matches_ordering(self, ord: Ordering) -> bool {
        match self {
            Self::Eq => matches!(ord, Ordering::Equal),
            Self::Ne => !matches!(ord, Ordering::Equal),
            Self::Lt => matches!(ord, Ordering::Less),
            Self::Le => matches!(ord, Ordering::Less | Ordering::Equal),
            Self::Gt => matches!(ord, Ordering::Greater),
            Self::Ge => matches!(ord, Ordering::Greater | Ordering::Equal),
        }
    }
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

impl ClassTestKind {
    /// Decodes a C-ABI class condition code (`0..=4`).
    ///
    /// # Arguments
    ///
    /// * `code` - Raw class opcode.
    #[must_use]
    pub const fn from_abi_code(code: i32) -> Self {
        match code {
            1 => Self::Alphabetic,
            2 => Self::AlphabeticLower,
            3 => Self::AlphabeticUpper,
            4 => Self::AlphabeticPre85,
            _ => Self::Numeric,
        }
    }

    /// Encodes this class condition into its C-ABI integer code.
    #[must_use]
    pub const fn to_abi_code(self) -> i32 {
        match self {
            Self::Numeric => 0,
            Self::Alphabetic => 1,
            Self::AlphabeticLower => 2,
            Self::AlphabeticUpper => 3,
            Self::AlphabeticPre85 => 4,
        }
    }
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

impl NegZeroPolicy {
    /// Decodes a C-ABI policy integer (`0` -> `NormalizePositiveZero`, `2` -> `PackedIntByteCapacity`, else `PreserveExistingNegZero`).
    ///
    /// # Arguments
    ///
    /// * `code` - Raw ABI policy integer.
    #[must_use]
    pub const fn from_abi_code(code: i32) -> Self {
        match code {
            0 => Self::NormalizePositiveZero,
            2 => Self::PackedIntByteCapacity,
            _ => Self::PreserveExistingNegZero,
        }
    }

    /// Encodes this policy into its C-ABI integer code.
    #[must_use]
    pub const fn to_abi_code(self) -> i32 {
        match self {
            Self::NormalizePositiveZero => 0,
            Self::PreserveExistingNegZero => 1,
            Self::PackedIntByteCapacity => 2,
        }
    }
}

/// Decodes a C-ABI rounding mode integer (`0..=7`) into [`RoundingMode`].
///
/// # Arguments
///
/// * `code` - Raw ABI rounding integer.
#[must_use]
pub const fn rounding_from_abi_code(code: i32) -> RoundingMode {
    match code {
        1 => RoundingMode::NearestAwayFromZero,
        2 => RoundingMode::NearestEven,
        3 => RoundingMode::NearestTowardZero,
        4 => RoundingMode::Prohibited,
        5 => RoundingMode::TowardGreater,
        6 => RoundingMode::TowardLesser,
        7 => RoundingMode::AwayFromZero,
        _ => RoundingMode::Truncation,
    }
}

/// Encodes a [`RoundingMode`] into its C-ABI integer code (`0..=7`).
///
/// # Arguments
///
/// * `mode` - Rounding mode to encode.
#[must_use]
pub const fn rounding_to_abi_code(mode: RoundingMode) -> i32 {
    match mode {
        RoundingMode::Truncation => 0,
        RoundingMode::NearestAwayFromZero => 1,
        RoundingMode::NearestEven => 2,
        RoundingMode::NearestTowardZero => 3,
        RoundingMode::Prohibited => 4,
        RoundingMode::TowardGreater => 5,
        RoundingMode::TowardLesser => 6,
        RoundingMode::AwayFromZero => 7,
    }
}

/// Executes an overlap-safe category-aware `MOVE` from `src_bytes` into `dst_bytes`.
///
/// Note: callers at the FFI boundary snapshot `src_bytes` into an owned buffer before
/// creating `&mut dst_bytes`, ensuring aliasing `REDEFINES` / `RefMod` moves are 100% sound.
///
/// Attempts the zero-allocation ASCII left-justified alphanumeric fast path for [`runtime_execute_move`].
///
/// # Arguments
///
/// * `src_kind` - [`RuntimeMoveSourceKind`] tag.
/// * `src_bytes` - Source operand slice.
/// * `src_spec_bytes` - Serialized source [`MoveFieldDesc`].
/// * `dst_bytes` - Mutable destination storage slice.
/// * `dst_spec_bytes` - Serialized destination [`MoveFieldDesc`].
#[must_use]
fn try_fast_ascii_left_alphanumeric_move(
    src_kind: RuntimeMoveSourceKind,
    src_bytes: &[u8],
    src_spec_bytes: &[u8],
    dst_bytes: &mut [u8],
    dst_spec_bytes: &[u8],
) -> bool {
    if !crate::desc_codec::is_ascii_left_alphanumeric_spec(dst_spec_bytes) {
        return false;
    }
    if src_kind == RuntimeMoveSourceKind::FigZero {
        dst_bytes.fill(b'0');
        return true;
    }
    if src_kind == RuntimeMoveSourceKind::AlphanumericLiteral
        || (src_kind == RuntimeMoveSourceKind::Field
            && (crate::desc_codec::is_ascii_alpha_or_group_spec(src_spec_bytes)
                || (crate::desc_codec::is_ascii_unsigned_int_zoned_spec(src_spec_bytes).is_some()
                    && src_bytes.iter().all(u8::is_ascii_digit))))
    {
        let n = src_bytes.len().min(dst_bytes.len());
        let (head, tail) = dst_bytes.split_at_mut(n);
        let _ignored = src_bytes.get(..n).map(|s| head.copy_from_slice(s));
        tail.fill(b' ');
        return true;
    }
    false
}

/// Executes a runtime `MOVE` directly from serialized source/destination descriptors.
///
/// Executes `MOVE` from a `RuntimeMoveSourceKind::Field` operand using `src_cache` and records float-to-decimal mantissas.
///
/// # Arguments
///
/// * `src_bytes` - Snapshot of source field bytes.
/// * `src_spec_bytes` - Serialized source [`MoveFieldDesc`].
/// * `dst_bytes` - Mutable destination storage slice.
/// * `dst_desc` - Decoded destination [`MoveFieldDesc`].
/// * `src_cache` - Thread-local source [`crate::desc_codec::CompiledPicCache`].
///
/// # Errors
///
/// Returns [`CoblangError`] if source descriptor decoding or `MOVE` execution fails.
fn execute_cached_field_source_move(
    src_bytes: &[u8],
    src_spec_bytes: &[u8],
    dst_bytes: &mut [u8],
    dst_desc: &MoveFieldDesc,
    src_cache: &mut crate::desc_codec::CompiledPicCache,
) -> Result<()> {
    let (s_spec, _, _) = src_cache.lookup_or_decode(src_spec_bytes)?;
    execute_move(
        MoveSource::Field {
            bytes: src_bytes,
            desc: &s_spec.desc,
        },
        dst_bytes,
        dst_desc,
    )?;
    if matches!(s_spec.desc.ty, HirType::FloatBinary { .. })
        && dst_desc.ty.category() == DataCategory::Numeric
        && !matches!(
            dst_desc.ty,
            HirType::FloatBinary { .. } | HirType::FloatDecimal { .. }
        )
    {
        record_float_to_dec_mantissa(src_bytes, &s_spec.desc, dst_desc);
    }
    Ok(())
}

/// Executes `MOVE HIGH-VALUES` or `MOVE LOW-VALUES` honoring active collating-sequence bound bytes.
///
/// # Arguments
///
/// * `is_high` - `true` for `HIGH-VALUES`, `false` for `LOW-VALUES`.
/// * `bound_byte` - Active collating highest or lowest byte.
/// * `dst_bytes` - Mutable destination storage slice.
/// * `dst_desc` - Decoded destination [`MoveFieldDesc`].
///
/// # Errors
///
/// Returns [`CoblangError`] if `MOVE` execution fails.
fn move_bound_figurative_to_field(
    is_high: bool,
    bound_byte: u8,
    dst_bytes: &mut [u8],
    dst_desc: &MoveFieldDesc,
) -> Result<()> {
    let fig = match (is_high, bound_byte) {
        (true, 0xFF) => HirFigurative::HighValue,
        (false, 0x00) => HirFigurative::LowValue,
        _ => HirFigurative::All(vec![bound_byte]),
    };
    move_figurative_to_zoned_or_exec(fig, bound_byte, dst_bytes, dst_desc)
}

/// Executes a runtime `MOVE` using serialized source/destination field descriptors.
///
/// # Arguments
///
/// * `src_kind` - [`RuntimeMoveSourceKind`] tag.
/// * `src_bytes` - Snapshot of source operand bytes.
/// * `src_spec_bytes` - Serialized source [`MoveFieldDesc`] when `src_kind == Field`.
/// * `dst_bytes` - Mutable destination storage slice.
/// * `dst_spec_bytes` - Serialized destination [`MoveFieldDesc`].
///
/// # Errors
///
/// Returns [`CoblangError`] if descriptor decoding or `MOVE` conversion fails.
pub fn runtime_execute_move(
    src_kind: RuntimeMoveSourceKind,
    src_bytes: &[u8],
    src_spec_bytes: &[u8],
    dst_bytes: &mut [u8],
    dst_spec_bytes: &[u8],
) -> Result<()> {
    if try_fast_ascii_left_alphanumeric_move(
        src_kind,
        src_bytes,
        src_spec_bytes,
        dst_bytes,
        dst_spec_bytes,
    ) {
        return Ok(());
    }
    crate::desc_codec::with_tls_compiled_pic_cache(
        dst_spec_bytes,
        &mut |dst_spec, low_byte, high_byte, src_cache| match src_kind {
            RuntimeMoveSourceKind::Field => execute_cached_field_source_move(
                src_bytes,
                src_spec_bytes,
                dst_bytes,
                &dst_spec.desc,
                src_cache,
            ),
            RuntimeMoveSourceKind::AlphanumericLiteral => execute_move(
                MoveSource::AlphanumericLiteral(src_bytes),
                dst_bytes,
                &dst_spec.desc,
            ),
            RuntimeMoveSourceKind::FigZero => execute_move(
                MoveSource::Figurative(HirFigurative::Zero),
                dst_bytes,
                &dst_spec.desc,
            ),
            RuntimeMoveSourceKind::FigSpace => {
                let fill = dst_spec.desc.overpunch.space_byte();
                move_figurative_to_zoned_or_exec(
                    HirFigurative::Space,
                    fill,
                    dst_bytes,
                    &dst_spec.desc,
                )
            }
            RuntimeMoveSourceKind::FigHigh => {
                move_bound_figurative_to_field(true, high_byte, dst_bytes, &dst_spec.desc)
            }
            RuntimeMoveSourceKind::FigLow => {
                move_bound_figurative_to_field(false, low_byte, dst_bytes, &dst_spec.desc)
            }
            RuntimeMoveSourceKind::FigQuote => {
                let q = if dst_spec.desc.overpunch == OverpunchDialect::EbcdicIbm {
                    0x7F
                } else {
                    b'"'
                };
                move_figurative_to_zoned_or_exec(HirFigurative::Quote, q, dst_bytes, &dst_spec.desc)
            }
            RuntimeMoveSourceKind::FigNull => move_figurative_to_zoned_or_exec(
                HirFigurative::Null,
                0x00,
                dst_bytes,
                &dst_spec.desc,
            ),
            RuntimeMoveSourceKind::FigAll => execute_move(
                MoveSource::Figurative(HirFigurative::All(src_bytes.to_vec())),
                dst_bytes,
                &dst_spec.desc,
            ),
            RuntimeMoveSourceKind::DecimalAscii => {
                move_decimal_ascii_to_field(src_bytes, dst_bytes, &dst_spec.desc)
            }
            RuntimeMoveSourceKind::NationalLiteral => {
                let u16_le = swap_utf16be_to_le(src_bytes);
                execute_move(
                    MoveSource::NationalLiteralUtf16Le(&u16_le),
                    dst_bytes,
                    &dst_spec.desc,
                )
            }
            RuntimeMoveSourceKind::Utf8Literal => execute_move(
                MoveSource::Utf8Literal(src_bytes),
                dst_bytes,
                &dst_spec.desc,
            ),
        },
    )
}

/// Moves an ASCII numeric/scientific literal (`src_bytes`) into `dst_bytes` according to `dst_desc`.
///
/// # Arguments
///
/// * `src_bytes` - UTF-8 numeric or floating-point literal bytes.
/// * `dst_bytes` - Mutable destination storage slice.
/// * `dst_desc` - Destination [`MoveFieldDesc`].
///
/// # Errors
///
/// Returns `CoblangError::DecimalDomain` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn move_decimal_ascii_to_field(
    src_bytes: &[u8],
    dst_bytes: &mut [u8],
    dst_desc: &MoveFieldDesc,
) -> Result<()> {
    let text = core::str::from_utf8(src_bytes).map_err(|_err| CoblangError::DecimalDomain {
        operation: coblang_common::DecimalOpKind::MoveNumeric,
        message: String::from("non-UTF8 decimal ASCII literal"),
    })?;
    if matches!(
        dst_desc.ty,
        HirType::FloatBinary { .. } | HirType::FloatDecimal { .. }
    ) {
        if dst_desc.display_style != HirDisplayStyle::IsoPicWidth
            && dst_desc.ty
                == (HirType::FloatBinary {
                    width: FloatBinaryWidth::Bits64,
                })
            && text.contains(['E', 'e'])
        {
            let norm = text.trim().replace(',', ".");
            let b128 = FloatBinary128::parse_str(&norm)?;
            let v = b128
                .to_f64_with_rounding(RoundingMode::Truncation)
                .unwrap_or(f64::INFINITY);
            if !v.is_finite() {
                return Err(CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FloatBinaryCodec,
                    message: format!("overflow in float literal `{text}`"),
                });
            }
            if let Some(dst) = dst_bytes.get_mut(..8) {
                dst.copy_from_slice(&v.to_ne_bytes());
            }
            return Ok(());
        }
        return coblang_pic::move_engine::encode_ascii_into_float_field(
            text,
            dst_bytes,
            &dst_desc.ty,
        );
    }
    let dec = if text.contains(['E', 'e']) {
        let norm = text.trim().replace(',', ".");
        let (d128, _) = Decimal128Bid::parse_str(&norm, RoundingMode::Truncation)?;
        d128.to_fixed_decimal()?
    } else {
        FixedDecimal::parse_str(text)?
    };
    execute_move(MoveSource::Decimal(dec), dst_bytes, dst_desc)
}

/// Moves a non-`ZERO` single-character figurative constant to `dst_bytes`, filling raw bytes on
/// `ZonedDecimal` (or substituting `ZERO` under `MicroFocus`).
///
/// # Arguments
///
/// * `fig` - Source [`HirFigurative`].
/// * `raw_fill` - Raw single-byte fill value for `ZonedDecimal`.
/// * `dst_bytes` - Mutable destination storage slice.
/// * `dst_desc` - Destination [`MoveFieldDesc`].
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
fn move_figurative_to_zoned_or_exec(
    fig: HirFigurative,
    raw_fill: u8,
    dst_bytes: &mut [u8],
    dst_desc: &MoveFieldDesc,
) -> Result<()> {
    if matches!(dst_desc.ty, HirType::ZonedDecimal { .. }) {
        if dst_desc.overpunch == OverpunchDialect::MicroFocus {
            return execute_move(
                MoveSource::Figurative(HirFigurative::Zero),
                dst_bytes,
                dst_desc,
            );
        }
        dst_bytes.fill(raw_fill);
        return Ok(());
    }
    execute_move(MoveSource::Figurative(fig), dst_bytes, dst_desc)
}

/// Converts big-endian UTF-16BE byte pairs (`N"..."` / `NX"..."`) into little-endian UTF-16LE bytes.
///
/// # Arguments
///
/// * `be_bytes` - UTF-16BE byte slice.
#[must_use]
pub fn swap_utf16be_to_le(be_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(be_bytes.len());
    for pair in be_bytes.as_chunks::<2>().0 {
        out.push(pair[1]);
        out.push(pair[0]);
    }
    out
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

/// Evaluates ISO COBOL non-numeric / group / figurative / integer-vs-alphanumeric comparison,
///
/// coercing integer numeric operands to unsigned `USAGE DISPLAY` digits (`14.8.30.1.2`),
/// supporting `NATIONAL` (`UTF-16`) / `UTF-8` cross-charset comparison, and optionally
/// ordering single-byte operands via `collation_ranks`.
///
/// # Arguments
///
/// * `lhs` - Left [`AlphaCmpOperand`].
/// * `rhs` - Right [`AlphaCmpOperand`].
/// * `rel` - Relational operator.
/// * `collation_ranks` - Optional 256-byte ordinal weight table (`None` uses native byte order).
#[must_use]
pub fn runtime_compare_alphanumeric_ex(
    lhs: &AlphaCmpOperand<'_>,
    rhs: &AlphaCmpOperand<'_>,
    rel: RelCmpOp,
    collation_ranks: Option<&[u8; 256]>,
) -> bool {
    if collation_ranks.is_none()
        && lhs.bytes.len() == rhs.bytes.len()
        && matches!(
            lhs.kind,
            RuntimeMoveSourceKind::Field | RuntimeMoveSourceKind::AlphanumericLiteral
        )
        && matches!(
            rhs.kind,
            RuntimeMoveSourceKind::Field | RuntimeMoveSourceKind::AlphanumericLiteral
        )
        && (lhs.spec_bytes.is_empty()
            || crate::desc_codec::is_ascii_alpha_or_group_spec(lhs.spec_bytes))
        && (rhs.spec_bytes.is_empty()
            || crate::desc_codec::is_ascii_alpha_or_group_spec(rhs.spec_bytes))
    {
        return rel.matches_ordering(lhs.bytes.cmp(rhs.bytes));
    }
    if is_unicode_cmp_operand(lhs) || is_unicode_cmp_operand(rhs) {
        let ord = compare_unicode_operands(lhs, rhs);
        return rel.matches_ordering(ord);
    }
    let space_byte = if is_ebcdic_field_operand(lhs) || is_ebcdic_field_operand(rhs) {
        0x40
    } else {
        b' '
    };
    let l_conv = coerce_integer_operand_for_alpha_cmp(lhs);
    let r_conv = coerce_integer_operand_for_alpha_cmp(rhs);
    let lb_eff = l_conv.as_deref().unwrap_or(lhs.bytes);
    let rb_eff = r_conv.as_deref().unwrap_or(rhs.bytes);
    let style = if is_iso_pic_width_field_operand(lhs) || is_iso_pic_width_field_operand(rhs) {
        HirDisplayStyle::IsoPicWidth
    } else {
        HirDisplayStyle::GnuPrettyWidth
    };
    let (low_byte, high_byte) = collation_ranks.map_or((0x00, 0xFF), |r| {
        collation_extreme_bytes_for_style(r, style)
    });
    let len = effective_alpha_cmp_len(lhs.kind, lb_eff.len(), rhs.kind, rb_eff.len());
    let mut idx = 0;
    let mut ord = Ordering::Equal;
    while idx < len {
        let lb =
            alpha_virtual_byte_collated(lhs.kind, lb_eff, idx, space_byte, low_byte, high_byte);
        let rb =
            alpha_virtual_byte_collated(rhs.kind, rb_eff, idx, space_byte, low_byte, high_byte);
        let (lw, rw) = collation_ranks.map_or((lb, rb), |ranks| {
            (
                ranks.get(usize::from(lb)).copied().unwrap_or(lb),
                ranks.get(usize::from(rb)).copied().unwrap_or(rb),
            )
        });
        if lw != rw {
            ord = lw.cmp(&rw);
            break;
        }
        idx += 1;
    }
    rel.matches_ordering(ord)
}

/// Returns `true` when `op` carries a serialized `RuntimeFieldSpec` with `HirDisplayStyle::IsoPicWidth`.
///
/// # Arguments
///
/// * `op` - Comparison operand.
fn is_iso_pic_width_field_operand(op: &AlphaCmpOperand<'_>) -> bool {
    !op.spec_bytes.is_empty()
        && decode_field_spec(op.spec_bytes)
            .is_ok_and(|s| s.desc.display_style == HirDisplayStyle::IsoPicWidth)
}

/// Returns `(low_value_byte, high_value_byte)` with the minimum and maximum ordinal weights in `ranks`.
///
/// # Arguments
///
/// * `ranks` - 256-byte ordinal weight table.
#[must_use]
pub fn collation_extreme_bytes(ranks: &[u8; 256]) -> (u8, u8) {
    collation_extreme_bytes_for_style(ranks, HirDisplayStyle::GnuPrettyWidth)
}

/// Returns `(low_value_byte, high_value_byte)` for `ranks`, honoring ISO 2023 explicit-alphabet
/// `HIGH-VALUE` bounds when `style == HirDisplayStyle::IsoPicWidth`.
///
/// # Arguments
///
/// * `ranks` - 256-byte ordinal weight table.
/// * `style` - Active [`HirDisplayStyle`].
#[must_use]
pub fn collation_extreme_bytes_for_style(ranks: &[u8; 256], style: HirDisplayStyle) -> (u8, u8) {
    let cap_w = if style == HirDisplayStyle::IsoPicWidth {
        iso_explicit_alphabet_max_rank(ranks)
    } else {
        u8::MAX
    };
    let mut min_b = 0_u8;
    let mut min_w = u8::MAX;
    let mut max_b = u8::MAX;
    let mut max_w = 0_u8;
    for (idx, &w) in ranks.iter().enumerate() {
        let b = u8::try_from(idx).unwrap_or(0);
        if w < min_w {
            min_w = w;
            min_b = b;
        }
        if w <= cap_w && w >= max_w {
            max_w = w;
            max_b = b;
        }
    }
    (min_b, max_b)
}

/// Detects the highest explicitly specified rank in a custom `ALPHABET` table when unmentioned
/// native characters (`0x00..=0xFF`) were appended sequentially starting at `ranks[0] > 0`.
///
/// # Arguments
///
/// * `ranks` - 256-byte ordinal weight table.
#[must_use]
fn iso_explicit_alphabet_max_rank(ranks: &[u8; 256]) -> u8 {
    let r0 = ranks[0];
    if r0 == 0 {
        return u8::MAX;
    }
    let mut expected = r0;
    let mut last_idx = 0_usize;
    for (idx, &w) in ranks.iter().enumerate() {
        if w >= r0 {
            if w != expected {
                return u8::MAX;
            }
            expected = expected.saturating_add(1);
            last_idx = idx;
        }
    }
    if last_idx == 255 { r0 - 1 } else { u8::MAX }
}

/// Computes the ISO COBOL comparison length for `(lhs, rhs)`, sizing `ALL literal` to its peer operand.
///
/// # Arguments
///
/// * `lk` - Left [`RuntimeMoveSourceKind`].
/// * `l_len` - Left materialized byte length.
/// * `rk` - Right [`RuntimeMoveSourceKind`].
/// * `r_len` - Right materialized byte length.
#[must_use]
const fn effective_alpha_cmp_len(
    lk: RuntimeMoveSourceKind,
    l_len: usize,
    rk: RuntimeMoveSourceKind,
    r_len: usize,
) -> usize {
    let l_is_fig = matches!(
        lk,
        RuntimeMoveSourceKind::FigAll
            | RuntimeMoveSourceKind::FigZero
            | RuntimeMoveSourceKind::FigSpace
            | RuntimeMoveSourceKind::FigHigh
            | RuntimeMoveSourceKind::FigLow
            | RuntimeMoveSourceKind::FigQuote
            | RuntimeMoveSourceKind::FigNull
    );
    let r_is_fig = matches!(
        rk,
        RuntimeMoveSourceKind::FigAll
            | RuntimeMoveSourceKind::FigZero
            | RuntimeMoveSourceKind::FigSpace
            | RuntimeMoveSourceKind::FigHigh
            | RuntimeMoveSourceKind::FigLow
            | RuntimeMoveSourceKind::FigQuote
            | RuntimeMoveSourceKind::FigNull
    );
    match (l_is_fig, r_is_fig) {
        (true, false) => {
            if r_len > 0 {
                r_len
            } else {
                1
            }
        }
        (false, true) => {
            if l_len > 0 {
                l_len
            } else {
                1
            }
        }
        (true, true) => {
            let sum = l_len.saturating_add(r_len);
            if sum > 0 { sum } else { 1 }
        }
        (false, false) => {
            let m = if l_len > r_len { l_len } else { r_len };
            if m > 0 { m } else { 1 }
        }
    }
}

/// Returns `true` when `op` is a `NATIONAL` or `UTF-8` field or literal.
///
/// # Arguments
///
/// * `op` - Inspected [`AlphaCmpOperand`].
#[must_use]
fn is_unicode_cmp_operand(op: &AlphaCmpOperand<'_>) -> bool {
    match op.kind {
        RuntimeMoveSourceKind::NationalLiteral | RuntimeMoveSourceKind::Utf8Literal => true,
        RuntimeMoveSourceKind::Field if !op.spec_bytes.is_empty() => {
            decode_field_spec(op.spec_bytes).is_ok_and(|s| {
                matches!(
                    s.desc.ty,
                    HirType::National { .. }
                        | HirType::NationalEdited { .. }
                        | HirType::Utf8 { .. }
                        | HirType::Utf8Chars { .. }
                )
            })
        }
        _ => false,
    }
}

/// Returns `true` when `op` is a `Field` backed by native EBCDIC storage (`OverpunchDialect::EbcdicIbm`).
///
/// # Arguments
///
/// * `op` - Inspected [`AlphaCmpOperand`].
#[must_use]
fn is_ebcdic_field_operand(op: &AlphaCmpOperand<'_>) -> bool {
    op.kind == RuntimeMoveSourceKind::Field
        && !op.spec_bytes.is_empty()
        && decode_field_spec(op.spec_bytes)
            .is_ok_and(|s| s.desc.overpunch == OverpunchDialect::EbcdicIbm)
}

/// Compares two [`AlphaCmpOperand`]s by Unicode scalar sequence (`U+0020` space-padded).
///
/// # Arguments
///
/// * `lhs` - Left operand.
/// * `rhs` - Right operand.
#[must_use]
fn compare_unicode_operands(lhs: &AlphaCmpOperand<'_>, rhs: &AlphaCmpOperand<'_>) -> Ordering {
    let l_chars = decode_operand_unicode_chars(lhs);
    let r_chars = decode_operand_unicode_chars(rhs);
    let len = l_chars.len().max(r_chars.len()).max(1);
    for idx in 0..len {
        let lc = unicode_virtual_char(lhs.kind, &l_chars, idx);
        let rc = unicode_virtual_char(rhs.kind, &r_chars, idx);
        if lc != rc {
            return lc.cmp(&rc);
        }
    }
    Ordering::Equal
}

/// Decodes `op` into its Unicode `char` sequence for cross-charset comparison.
///
/// # Arguments
///
/// * `op` - Comparison operand.
#[must_use]
fn decode_operand_unicode_chars(op: &AlphaCmpOperand<'_>) -> Vec<char> {
    if let Some(int_digs) = coerce_integer_operand_for_alpha_cmp(op) {
        return int_digs.into_iter().map(char::from).collect();
    }
    match op.kind {
        RuntimeMoveSourceKind::NationalLiteral => {
            let u16_le = swap_utf16be_to_le(op.bytes);
            let utf8 = transcode_bytes(
                &u16_le,
                Codepage::Utf16Le,
                Codepage::Utf8,
                UnmappedCharPolicy::Substitute('\u{FFFD}'),
            )
            .unwrap_or_default();
            String::from_utf8_lossy(&utf8).chars().collect()
        }
        RuntimeMoveSourceKind::Utf8Literal => String::from_utf8_lossy(op.bytes).chars().collect(),
        RuntimeMoveSourceKind::Field if !op.spec_bytes.is_empty() => {
            if let Ok(spec) = decode_field_spec(op.spec_bytes) {
                match spec.desc.ty {
                    HirType::National { .. } | HirType::NationalEdited { .. } => {
                        let utf8 = transcode_bytes(
                            op.bytes,
                            Codepage::Utf16Le,
                            Codepage::Utf8,
                            UnmappedCharPolicy::Substitute('\u{FFFD}'),
                        )
                        .unwrap_or_default();
                        return String::from_utf8_lossy(&utf8).chars().collect();
                    }
                    HirType::Utf8 { .. } => {
                        return String::from_utf8_lossy(op.bytes).chars().collect();
                    }
                    HirType::Utf8Chars { max_chars, .. } => {
                        let active = coblang_pic::utf8_active_prefix(op.bytes, max_chars);
                        return String::from_utf8_lossy(active).chars().collect();
                    }
                    _ if spec.desc.overpunch == OverpunchDialect::EbcdicIbm => {
                        let utf8 = transcode_bytes(
                            op.bytes,
                            Codepage::Cp1140,
                            Codepage::Utf8,
                            UnmappedCharPolicy::Substitute('\u{FFFD}'),
                        )
                        .unwrap_or_default();
                        return String::from_utf8_lossy(&utf8).chars().collect();
                    }
                    _ => {}
                }
            }
            op.bytes.iter().map(|&b| char::from(b)).collect()
        }
        _ => op.bytes.iter().map(|&b| char::from(b)).collect(),
    }
}

/// Returns the Unicode scalar at `idx` for `kind` (`' '` past end of plain strings).
///
/// # Arguments
///
/// * `kind` - Operand kind.
/// * `chars` - Decoded scalar vector.
/// * `idx` - 0-based character index.
#[must_use]
fn unicode_virtual_char(kind: RuntimeMoveSourceKind, chars: &[char], idx: usize) -> char {
    match kind {
        RuntimeMoveSourceKind::FigZero => '0',
        RuntimeMoveSourceKind::FigSpace => ' ',
        RuntimeMoveSourceKind::FigHigh => char::MAX,
        RuntimeMoveSourceKind::FigLow | RuntimeMoveSourceKind::FigNull => '\0',
        RuntimeMoveSourceKind::FigQuote => '"',
        RuntimeMoveSourceKind::FigAll => {
            if chars.is_empty() {
                ' '
            } else {
                chars.get(idx % chars.len()).copied().unwrap_or(' ')
            }
        }
        _ => chars.get(idx).copied().unwrap_or(' '),
    }
}

/// Converts an integer numeric `Field` or signed `DecimalAscii` literal into unsigned ASCII digits for alphanumeric comparison.
///
/// # Arguments
///
/// * `op` - Operand to inspect and convert if integer numeric.
#[must_use]
fn coerce_integer_operand_for_alpha_cmp(op: &AlphaCmpOperand<'_>) -> Option<Vec<u8>> {
    match op.kind {
        RuntimeMoveSourceKind::DecimalAscii => {
            let stripped = op
                .bytes
                .strip_prefix(b"+")
                .or_else(|| op.bytes.strip_prefix(b"-"))
                .unwrap_or(op.bytes);
            Some(stripped.to_vec())
        }
        RuntimeMoveSourceKind::Field if !op.spec_bytes.is_empty() => {
            let spec = decode_field_spec(op.spec_bytes).ok()?;
            let (digits, scale_i16) = match &spec.desc.ty {
                HirType::ZonedDecimal { sign, .. } => {
                    return strip_zoned_sign_for_alpha_cmp(op.bytes, *sign);
                }
                HirType::PackedDecimal { digits, scale, .. }
                | HirType::BinaryInt { digits, scale, .. } => (digits.get(), scale.get()),
                HirType::Index => (10, 0),
                _ => return None,
            };
            let val = decode_numeric_field(op.bytes, &spec.desc).ok()?;
            let (scaled, _) = val
                .abs()
                .rescale(scale_i16, RoundingMode::Truncation)
                .unwrap_or((FixedDecimal::ZERO, SizeErrorStatus::Exact));
            let mag_digits = scaled.mantissa().magnitude().to_decimal_digits();
            let width = usize::from(digits.max(1));
            let mut out = Vec::with_capacity(width);
            if mag_digits.len() >= width {
                let start = mag_digits.len() - width;
                out.extend_from_slice(mag_digits.get(start..).unwrap_or(b"0"));
            } else {
                out.extend(core::iter::repeat_n(b'0', width - mag_digits.len()));
                out.extend_from_slice(&mag_digits);
            }
            Some(out)
        }
        _ => None,
    }
}

/// Normalizes a `ZonedDecimal` field's operational sign for ISO 14.8.30.1.2 alphanumeric comparison,
/// returning `None` when unsigned (raw storage bytes are already unsigned `USAGE DISPLAY` characters).
///
/// # Arguments
///
/// * `bytes` - Stored zoned decimal bytes.
/// * `sign` - Declared [`NumericSignSpec`].
#[must_use]
fn strip_zoned_sign_for_alpha_cmp(bytes: &[u8], sign: NumericSignSpec) -> Option<Vec<u8>> {
    match sign {
        NumericSignSpec::Unsigned => None,
        NumericSignSpec::SeparateLeading => bytes.get(1..).map(<[u8]>::to_vec),
        NumericSignSpec::SeparateTrailing => bytes
            .get(..bytes.len().saturating_sub(1))
            .map(<[u8]>::to_vec),
        NumericSignSpec::EmbeddedLeading => {
            let mut out = bytes.to_vec();
            if let Some(first) = out.first_mut() {
                *first = strip_ascii_overpunch_byte(*first);
            }
            Some(out)
        }
        NumericSignSpec::EmbeddedTrailing => {
            let mut out = bytes.to_vec();
            if let Some(last) = out.last_mut() {
                *last = strip_ascii_overpunch_byte(*last);
            }
            Some(out)
        }
    }
}

/// Strips ASCII/EBCDIC-style overpunch sign encoding from a single zoned byte into `'0'..='9'`,
/// returning `b` unchanged if `b` is not an overpunched digit.
///
/// # Arguments
///
/// * `b` - Candidate sign-bearing byte.
#[must_use]
const fn strip_ascii_overpunch_byte(b: u8) -> u8 {
    match b {
        b'{' | b'}' | b'p' => b'0',
        b'A'..=b'I' => b'1' + (b - b'A'),
        b'J'..=b'R' => b'1' + (b - b'J'),
        b'q'..=b'y' => b'1' + (b - b'q'),
        _ => b,
    }
}

/// Evaluates ISO COBOL non-numeric / group / figurative comparison with space-padded shorter operand.
///
/// # Arguments
///
/// * `lhs` - Left `(kind, bytes)` operand.
/// * `rhs` - Right `(kind, bytes)` operand.
/// * `rel` - Relational operator.
#[must_use]
pub fn runtime_compare_alphanumeric(
    lhs: (RuntimeMoveSourceKind, &[u8]),
    rhs: (RuntimeMoveSourceKind, &[u8]),
    rel: RelCmpOp,
) -> bool {
    runtime_compare_alphanumeric_ex(
        &AlphaCmpOperand {
            kind: lhs.0,
            bytes: lhs.1,
            spec_bytes: &[],
        },
        &AlphaCmpOperand {
            kind: rhs.0,
            bytes: rhs.1,
            spec_bytes: &[],
        },
        rel,
        None,
    )
}

/// Returns the byte at `idx` of a string/field or tiled figurative operand (`space_byte` past end of plain strings).
///
/// # Arguments
///
/// * `kind` - Operand kind.
/// * `bytes` - Backing bytes.
/// * `idx` - Byte index.
/// * `space_byte` - Active space byte (`0x20` ASCII, `0x40` EBCDIC).
/// * `low_byte` - Active `LOW-VALUE` byte under the collating sequence.
/// * `high_byte` - Active `HIGH-VALUE` byte under the collating sequence.
#[must_use]
fn alpha_virtual_byte_collated(
    kind: RuntimeMoveSourceKind,
    bytes: &[u8],
    idx: usize,
    space_byte: u8,
    low_byte: u8,
    high_byte: u8,
) -> u8 {
    match kind {
        RuntimeMoveSourceKind::FigZero => {
            if space_byte == 0x40 {
                0xF0
            } else {
                b'0'
            }
        }
        RuntimeMoveSourceKind::FigSpace => space_byte,
        RuntimeMoveSourceKind::FigHigh => high_byte,
        RuntimeMoveSourceKind::FigLow => low_byte,
        RuntimeMoveSourceKind::FigNull => 0x00,
        RuntimeMoveSourceKind::FigQuote => {
            if space_byte == 0x40 {
                0x7F
            } else {
                b'"'
            }
        }
        RuntimeMoveSourceKind::FigAll => {
            if bytes.is_empty() {
                space_byte
            } else {
                bytes.get(idx % bytes.len()).copied().unwrap_or(space_byte)
            }
        }
        RuntimeMoveSourceKind::Field
        | RuntimeMoveSourceKind::AlphanumericLiteral
        | RuntimeMoveSourceKind::DecimalAscii
        | RuntimeMoveSourceKind::NationalLiteral
        | RuntimeMoveSourceKind::Utf8Literal => bytes.get(idx).copied().unwrap_or(space_byte),
    }
}

/// Computes the 0-based byte offset of 1-based UTF-8 character index `one_based_char` inside `bytes`.
///
/// # Arguments
///
/// * `bytes` - UTF-8 byte slice.
/// * `one_based_char` - 1-based Unicode scalar index (`<= 1` returns `0`).
#[must_use]
pub fn utf8_refmod_byte_offset(bytes: &[u8], one_based_char: i64) -> i64 {
    if one_based_char <= 1 {
        return 0;
    }
    let target = usize::try_from(one_based_char - 1).unwrap_or(bytes.len());
    let text = String::from_utf8_lossy(bytes);
    let off = text
        .char_indices()
        .nth(target)
        .map_or(bytes.len(), |(b_idx, _)| b_idx)
        .min(bytes.len());
    i64::try_from(off).unwrap_or(0)
}

/// Computes the byte length of `char_count` UTF-8 scalars starting at `byte_off` inside `bytes`
/// (`char_count < 0` returns remaining bytes `bytes.len() - byte_off`).
///
/// # Arguments
///
/// * `bytes` - UTF-8 byte slice.
/// * `byte_off` - 0-based starting byte offset.
/// * `char_count` - Requested scalar count (`< 0` selects rest of field).
#[must_use]
pub fn utf8_refmod_byte_length(bytes: &[u8], byte_off: i64, char_count: i64) -> i64 {
    let start = usize::try_from(byte_off.max(0))
        .unwrap_or(bytes.len())
        .min(bytes.len());
    let tail = bytes.get(start..).unwrap_or(&[]);
    if char_count < 0 {
        return i64::try_from(tail.len()).unwrap_or(0);
    }
    let n_chars = usize::try_from(char_count).unwrap_or(0);
    if n_chars == 0 {
        return 0;
    }
    let text = String::from_utf8_lossy(tail);
    let len = text
        .char_indices()
        .nth(n_chars)
        .map_or(tail.len(), |(b_idx, _)| b_idx)
        .min(tail.len());
    i64::try_from(len).unwrap_or(0)
}

/// Evaluates `IS NUMERIC`, `IS ALPHABETIC`, `IS ALPHABETIC-LOWER`, or `IS ALPHABETIC-UPPER`.
///
/// # Arguments
///
/// * `bytes` - Stored field bytes.
/// * `spec_bytes` - Serialized [`crate::desc_codec::RuntimeFieldSpec`].
/// * `kind` - Class condition kind.
///
/// # Errors
///
/// Returns [`CoblangError::PictureCodec`] if `spec_bytes` is malformed.
pub fn runtime_check_class(bytes: &[u8], spec_bytes: &[u8], kind: ClassTestKind) -> Result<bool> {
    if kind == ClassTestKind::Numeric && crate::desc_codec::is_ascii_alpha_or_group_spec(spec_bytes)
    {
        return Ok(!bytes.is_empty() && bytes.iter().all(u8::is_ascii_digit));
    }
    let spec = decode_field_spec(spec_bytes)?;
    if kind == ClassTestKind::Numeric {
        return Ok(check_field_is_numeric(
            bytes,
            &spec.desc,
            spec.packed_sign_rule,
        ));
    }
    let (owned_buf, sp) = if matches!(
        spec.desc.ty,
        HirType::National { .. } | HirType::NationalEdited { .. }
    ) {
        (
            Some(
                transcode_bytes(
                    bytes,
                    Codepage::Utf16Le,
                    Codepage::Utf8,
                    UnmappedCharPolicy::Substitute('?'),
                )
                .unwrap_or_default(),
            ),
            b' ',
        )
    } else if spec.desc.overpunch == OverpunchDialect::EbcdicIbm {
        (
            Some(
                transcode_bytes(
                    bytes,
                    Codepage::Cp1140,
                    Codepage::Iso8859_1,
                    UnmappedCharPolicy::Substitute('?'),
                )
                .unwrap_or_default(),
            ),
            b' ',
        )
    } else {
        (None, spec.desc.overpunch.space_byte())
    };
    let inspect_bytes = owned_buf.as_deref().unwrap_or(bytes);
    Ok(match kind {
        ClassTestKind::Alphabetic => inspect_bytes
            .iter()
            .all(|&b| b == sp || b.is_ascii_alphabetic()),
        ClassTestKind::AlphabeticLower => inspect_bytes
            .iter()
            .all(|&b| b == sp || b.is_ascii_lowercase()),
        ClassTestKind::AlphabeticUpper
        | ClassTestKind::AlphabeticPre85
        | ClassTestKind::Numeric => inspect_bytes
            .iter()
            .all(|&b| b == sp || b.is_ascii_uppercase()),
    })
}

/// Evaluates a `SPECIAL-NAMES. CLASS` condition by testing every byte in `bytes` against a 32-byte (`256`-bit) bitmap.
///
/// # Arguments
///
/// * `bytes` - Subject byte slice.
/// * `bitmap` - 32-byte (`256`-bit) character membership bitmap.
#[must_use]
pub fn runtime_check_custom_class(bytes: &[u8], bitmap: &[u8; 32]) -> bool {
    bytes.iter().all(|&b| {
        let idx = usize::from(b >> 3);
        let bit = b & 7;
        bitmap
            .get(idx)
            .is_some_and(|&mask| ((mask >> bit) & 1) == 1)
    })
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

impl EvalStackItem {
    /// Converts `self` into `f64`.
    #[must_use]
    fn to_f64(&self) -> f64 {
        match self {
            Self::Decimal { val, .. } => val.to_f64(),
            Self::SciExpr { f64_val, .. } | Self::FloatBin { f64_val, .. } => *f64_val,
            Self::FloatDec { d128_val } => d128_val
                .format_general(2, b'.')
                .ok()
                .and_then(|b| {
                    core::str::from_utf8(&b)
                        .ok()
                        .and_then(|s| s.parse::<f64>().ok())
                })
                .unwrap_or(0.0),
        }
    }

    /// Converts `self` into `f32`.
    #[must_use]
    fn to_f32(&self) -> f32 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "Explicit narrowing to IEEE 754 binary32."
        )]
        match self {
            Self::Decimal { val, .. } => val.to_string().parse::<f32>().unwrap_or(0.0),
            Self::SciExpr { f64_val, .. } | Self::FloatBin { f64_val, .. } => *f64_val as f32,
            Self::FloatDec { .. } => self.to_f64() as f32,
        }
    }

    /// Converts `self` into 113-bit [`FloatBinary128`].
    #[must_use]
    fn to_f128(&self) -> FloatBinary128 {
        match self {
            Self::Decimal { val, .. } => {
                FloatBinary128::from_fixed_decimal(val).unwrap_or(FloatBinary128::ZERO)
            }
            Self::SciExpr { f128_val, .. }
            | Self::FloatBin {
                width: FloatBinaryWidth::Bits128,
                f128_val,
                ..
            } => *f128_val,
            Self::FloatBin { f64_val, .. } => {
                FloatBinary128::from_f64(*f64_val).unwrap_or(FloatBinary128::ZERO)
            }
            Self::FloatDec { d128_val } => d128_val
                .format_general(2, b'.')
                .ok()
                .and_then(|b| {
                    core::str::from_utf8(&b)
                        .ok()
                        .and_then(|s| FloatBinary128::parse_str(s).ok())
                })
                .unwrap_or(FloatBinary128::ZERO),
        }
    }

    /// Converts `self` into 34-digit [`Decimal128Bid`].
    #[must_use]
    fn to_d128(&self) -> Decimal128Bid {
        match self {
            Self::Decimal { val, .. } => {
                Decimal128Bid::from_fixed_decimal(val, RoundingMode::NearestEven)
                    .unwrap_or(Decimal128Bid::from_ne_bytes([0; 16]))
            }
            Self::SciExpr { d128_val, .. } | Self::FloatDec { d128_val } => *d128_val,
            Self::FloatBin {
                width: FloatBinaryWidth::Bits128,
                f128_val,
                ..
            } => f128_val
                .format_general(37, 2, b'.')
                .ok()
                .and_then(|b| {
                    core::str::from_utf8(&b)
                        .ok()
                        .and_then(|s| Decimal128Bid::parse_str(s, RoundingMode::NearestEven).ok())
                })
                .map_or(Decimal128Bid::from_ne_bytes([0; 16]), |(d, _)| d),
            Self::FloatBin { f64_val, .. } => {
                Decimal128Bid::parse_str(&format!("{f64_val:.17e}"), RoundingMode::NearestEven)
                    .map_or(Decimal128Bid::from_ne_bytes([0; 16]), |(d, _)| d)
            }
        }
    }

    /// Converts `self` into a [`FixedDecimal`] for fixed-point arithmetic or `pop_decimal`.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
    fn to_fixed_decimal(&self) -> Result<FixedDecimal> {
        match self {
            Self::Decimal { val, .. } => Ok(*val),
            Self::SciExpr { d128_val, .. } | Self::FloatDec { d128_val } => {
                d128_val.to_fixed_decimal()
            }
            Self::FloatBin {
                width: FloatBinaryWidth::Bits128,
                f128_val,
                ..
            } => f128_val
                .to_fixed_decimal(34, RoundingMode::NearestEven)
                .map(|(d, _)| d),
            Self::FloatBin { f64_val, .. } => {
                FixedDecimal::from_f64(*f64_val, 18, RoundingMode::NearestEven).map(|(d, _)| d)
            }
        }
    }

    /// Returns the exact high-precision [`FixedDecimal`] for `Decimal` or in-range `SciExpr` items.
    #[must_use]
    const fn exact_sci_decimal(&self) -> Option<FixedDecimal> {
        match self {
            Self::Decimal { val, .. } => Some(*val),
            Self::SciExpr { exact_dec, .. } => *exact_dec,
            Self::FloatBin { .. } | Self::FloatDec { .. } => None,
        }
    }

    /// Negates `self` (`UnaryMinus`).
    #[must_use]
    fn negated(&self) -> Self {
        match self {
            Self::Decimal { val, .. } => Self::Decimal {
                val: val.negated(),
                fast_cmp: None,
            },
            Self::SciExpr {
                f64_val,
                f128_val,
                d128_val,
                exact_dec,
            } => {
                let neg_d = Decimal128Bid::from_ne_bytes(
                    (u128::from_ne_bytes(d128_val.to_ne_bytes()) ^ (1_u128 << 127)).to_ne_bytes(),
                );
                Self::SciExpr {
                    f64_val: -*f64_val,
                    f128_val: f128_val.negated(),
                    d128_val: neg_d,
                    exact_dec: exact_dec.map(|d| d.negated()),
                }
            }
            Self::FloatBin {
                width,
                f64_val,
                f128_val,
                gnu_tolerance,
            } => Self::FloatBin {
                width: *width,
                f64_val: -*f64_val,
                f128_val: f128_val.negated(),
                gnu_tolerance: *gnu_tolerance,
            },
            Self::FloatDec { d128_val } => Self::FloatDec {
                d128_val: Decimal128Bid::from_ne_bytes(
                    (u128::from_ne_bytes(d128_val.to_ne_bytes()) ^ (1_u128 << 127)).to_ne_bytes(),
                ),
            },
        }
    }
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

impl Default for DecimalEvalStack {
    /// Creates an empty [`DecimalEvalStack`] with `fast_compare` enabled.
    fn default() -> Self {
        Self::new()
    }
}

impl DecimalEvalStack {
    /// Creates an empty [`DecimalEvalStack`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            values: Vec::new(),
            sticky_status: None,
            arith_mode: ArithmeticDialectMode::Default,
            max_operand_scale: 0,
            osvs_target: (0, false),
            fast_compare: true,
        }
    }

    /// Configures whether `-ffast-compare` raw byte ordering on unsigned `DISPLAY` items is enabled.
    ///
    /// # Arguments
    ///
    /// * `enabled` - `true` for `-ffast-compare` (default), `false` for `-fno-fast-compare`.
    pub const fn set_fast_compare(&mut self, enabled: bool) {
        self.fast_compare = enabled;
    }

    /// Returns `true` when `-ffast-compare` raw byte ordering on unsigned `DISPLAY` items is enabled.
    #[must_use]
    pub const fn fast_compare(&self) -> bool {
        self.fast_compare
    }

    /// Resets operands and clears sticky error state before an expression or arithmetic statement.
    pub fn begin(&mut self) {
        self.values.clear();
        self.sticky_status = None;
        self.arith_mode = ArithmeticDialectMode::Default;
        self.max_operand_scale = 0;
        self.osvs_target = (0, false);
    }

    /// Configures `Default` vs `Osvs` intermediate arithmetic discipline for the active expression.
    ///
    /// # Arguments
    ///
    /// * `mode` - [`ArithmeticDialectMode`] (`Default` or `Osvs`).
    /// * `target_scale` - Destination `PICTURE` scale (`0` when relational).
    /// * `is_rounded` - `true` when any destination specifies `ROUNDED`.
    pub const fn set_arithmetic_mode(
        &mut self,
        mode: ArithmeticDialectMode,
        target_scale: i16,
        is_rounded: bool,
    ) {
        self.arith_mode = mode;
        self.osvs_target = (target_scale, is_rounded);
    }

    /// Decodes a stored COBOL field and pushes its value onto the stack.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Stored field bytes.
    /// * `spec_bytes` - Serialized [`crate::desc_codec::RuntimeFieldSpec`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if descriptor decoding or numeric field decoding fails.
    pub fn push_field(&mut self, bytes: &[u8], spec_bytes: &[u8]) -> Result<()> {
        if let Some(d) = crate::desc_codec::is_ascii_unsigned_int_zoned_spec(spec_bytes)
            && usize::from(d) == bytes.len()
            && bytes.iter().all(u8::is_ascii_digit)
        {
            let mut acc = 0_i64;
            for &b in bytes {
                acc = acc.wrapping_mul(10).wrapping_add(i64::from(b - b'0'));
            }
            let fast_cmp = if self.fast_compare {
                let mut raw = [b'0'; 38];
                for (dst_b, &src_b) in raw.iter_mut().zip(bytes.iter()) {
                    *dst_b = src_b;
                }
                Some(FastCompareOperand::UnsignedZoned {
                    digits: d,
                    scale: 0,
                    raw,
                })
            } else {
                None
            };
            self.values.push(EvalStackItem::Decimal {
                val: FixedDecimal::from_i64(acc),
                fast_cmp,
            });
            return Ok(());
        }
        let spec = decode_field_spec(spec_bytes)?;
        let gnu_tol = spec.desc.display_style != HirDisplayStyle::IsoPicWidth;
        match spec.desc.ty {
            HirType::FloatBinary { width } => self.push_float_binary_field(bytes, width, gnu_tol),
            HirType::FloatDecimal { width } => {
                let d128_val = match width {
                    FloatDecimalWidth::Decimal64 => {
                        let arr: [u8; 8] =
                            bytes
                                .try_into()
                                .map_err(|_err| CoblangError::DecimalDomain {
                                    operation: coblang_common::DecimalOpKind::EvalStack,
                                    message: String::from("invalid FLOAT-DECIMAL-16 byte length"),
                                })?;
                        Decimal128Bid::from_decimal64(Decimal64Bid::from_ne_bytes(arr))?
                    }
                    FloatDecimalWidth::Decimal128 => {
                        let arr: [u8; 16] =
                            bytes
                                .try_into()
                                .map_err(|_err| CoblangError::DecimalDomain {
                                    operation: coblang_common::DecimalOpKind::EvalStack,
                                    message: String::from("invalid FLOAT-DECIMAL-34 byte length"),
                                })?;
                        Decimal128Bid::from_ne_bytes(arr)
                    }
                };
                self.values.push(EvalStackItem::FloatDec { d128_val });
                Ok(())
            }
            HirType::ZonedDecimal {
                digits,
                scale,
                sign,
                ..
            } => {
                if digits.get() == 1
                    && scale == ScaleFactor::ZERO
                    && sign == NumericSignSpec::Unsigned
                    && bytes.len() > 1
                    && bytes.len() <= 38
                    && let Ok(s) = core::str::from_utf8(bytes)
                    && let Ok(val) = FixedDecimal::parse_str(s.trim())
                {
                    self.max_operand_scale = self.max_operand_scale.max(val.scale());
                    self.values.push(EvalStackItem::Decimal {
                        val,
                        fast_cmp: None,
                    });
                    return Ok(());
                }
                self.push_zoned_decimal_field(bytes, &spec.desc, scale, sign, gnu_tol);
                Ok(())
            }
            _ => {
                let val = decode_numeric_field(bytes, &spec.desc)?;
                self.max_operand_scale = self.max_operand_scale.max(val.scale());
                self.values.push(EvalStackItem::Decimal {
                    val,
                    fast_cmp: None,
                });
                Ok(())
            }
        }
    }

    /// Decodes a `COMP-1`, `COMP-2`, or `FLOAT-EXTENDED` binary float field onto the stack.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Stored binary float bytes (`4`, `8`, or `16` bytes).
    /// * `width` - [`FloatBinaryWidth`] variant.
    /// * `gnu_tol` - `true` when `GnuCOBOL` relative epsilon comparison tolerance applies.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError::DecimalDomain` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
    fn push_float_binary_field(
        &mut self,
        bytes: &[u8],
        width: FloatBinaryWidth,
        gnu_tol: bool,
    ) -> Result<()> {
        let (f64_val, f128_val) = match width {
            FloatBinaryWidth::Bits32 => {
                let arr: [u8; 4] =
                    bytes
                        .try_into()
                        .map_err(|_err| CoblangError::DecimalDomain {
                            operation: coblang_common::DecimalOpKind::EvalStack,
                            message: String::from("invalid COMP-1 byte length"),
                        })?;
                let v = f64::from(f32::from_ne_bytes(arr));
                (
                    v,
                    FloatBinary128::from_f64(v).unwrap_or(FloatBinary128::ZERO),
                )
            }
            FloatBinaryWidth::Bits64 => {
                let arr: [u8; 8] =
                    bytes
                        .try_into()
                        .map_err(|_err| CoblangError::DecimalDomain {
                            operation: coblang_common::DecimalOpKind::EvalStack,
                            message: String::from("invalid COMP-2 byte length"),
                        })?;
                let v = f64::from_ne_bytes(arr);
                (
                    v,
                    FloatBinary128::from_f64(v).unwrap_or(FloatBinary128::ZERO),
                )
            }
            FloatBinaryWidth::Bits128 => {
                let arr: [u8; 16] =
                    bytes
                        .try_into()
                        .map_err(|_err| CoblangError::DecimalDomain {
                            operation: coblang_common::DecimalOpKind::EvalStack,
                            message: String::from("invalid FLOAT-EXTENDED byte length"),
                        })?;
                let b128 = FloatBinary128::from_ne_bytes(arr);
                (b128.to_f64().unwrap_or(0.0), b128)
            }
        };
        self.values.push(EvalStackItem::FloatBin {
            width,
            f64_val,
            f128_val,
            gnu_tolerance: gnu_tol,
        });
        Ok(())
    }

    /// Decodes a `ZonedDecimal` field (with `GnuCOBOL` space/low-byte coercion fallback) onto the stack.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Stored zoned decimal bytes.
    /// * `desc` - Source [`MoveFieldDesc`].
    /// * `scale` - Declared `PICTURE` [`ScaleFactor`].
    /// * `sign` - Declared [`NumericSignSpec`].
    /// * `gnu_tol` - `true` when `GnuCOBOL` `< '0'` relational ordering applies.
    fn push_zoned_decimal_field(
        &mut self,
        bytes: &[u8],
        desc: &MoveFieldDesc,
        scale: ScaleFactor,
        sign: NumericSignSpec,
        gnu_tol: bool,
    ) {
        self.max_operand_scale = self.max_operand_scale.max(scale.get());
        let fast_cmp = if self.fast_compare
            && gnu_tol
            && sign == NumericSignSpec::Unsigned
            && !bytes.is_empty()
            && bytes.len() <= 38
        {
            let mut raw = [b'0'; 38];
            for (dst_b, &src_b) in raw.iter_mut().zip(bytes.iter()) {
                *dst_b = src_b;
            }
            Some(FastCompareOperand::UnsignedZoned {
                digits: u8::try_from(bytes.len()).unwrap_or(1),
                scale: scale.get(),
                raw,
            })
        } else {
            None
        };
        if let Ok(val) = decode_numeric_field(bytes, desc) {
            self.values.push(EvalStackItem::Decimal { val, fast_cmp });
            return;
        }
        let mut zero_desc = desc.clone();
        zero_desc.ty = HirType::ZonedDecimal {
            digits: DigitCount::try_new(u8::try_from(bytes.len().clamp(1, 38)).unwrap_or(1))
                .unwrap_or(DigitCount::ONE),
            scale,
            sign,
            blank_zero: coblang_hir::BlankZeroSpec::RetainZero,
        };
        let mut tmp = vec![b'0'; bytes.len().max(1)];
        let _ignored = execute_move(MoveSource::Field { bytes, desc }, &mut tmp, &zero_desc);
        let val = decode_numeric_field(&tmp, &zero_desc).unwrap_or(FixedDecimal::ZERO);
        self.values.push(EvalStackItem::Decimal { val, fast_cmp });
    }

    /// Parses an exact ASCII decimal or scientific literal and pushes it onto the stack.
    ///
    /// # Arguments
    ///
    /// * `ascii` - UTF-8 decimal or scientific string (`[+|-]digits[.digits][E[+|-]exp]`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if `ascii` is not valid UTF-8 or numeric syntax.
    pub fn push_ascii(&mut self, ascii: &[u8]) -> Result<()> {
        let raw = core::str::from_utf8(ascii).map_err(|_err| CoblangError::DecimalDomain {
            operation: coblang_common::DecimalOpKind::EvalStack,
            message: String::from("non-UTF8 decimal constant"),
        })?;
        let norm = raw.trim().replace(',', ".");
        if !norm.contains(['E', 'e'])
            && let Ok(val) = FixedDecimal::parse_str(&norm)
        {
            self.max_operand_scale = self.max_operand_scale.max(val.scale());
            let fast_cmp =
                if self.fast_compare && val.is_zero() && val.scale() == 0 && !norm.contains('.') {
                    Some(FastCompareOperand::IntZeroLiteral)
                } else {
                    None
                };
            self.values.push(EvalStackItem::Decimal { val, fast_cmp });
            return Ok(());
        }
        let f64_val = norm
            .parse::<f64>()
            .map_err(|_err| CoblangError::DecimalDomain {
                operation: coblang_common::DecimalOpKind::EvalStack,
                message: format!("invalid numeric constant `{raw}`"),
            })?;
        let f128_val = FloatBinary128::parse_str(&norm)
            .unwrap_or_else(|_| FloatBinary128::from_f64(f64_val).unwrap_or(FloatBinary128::ZERO));
        let (d128_val, _) = Decimal128Bid::parse_str(&norm, RoundingMode::NearestEven)?;
        let exact_dec = d128_val.to_fixed_decimal().ok().map(|d| {
            if d.scale() < 0 && d.scale() >= -38 {
                d.rescale(0, RoundingMode::Truncation).map_or(d, |(r, _)| r)
            } else {
                d
            }
        });
        self.values.push(EvalStackItem::SciExpr {
            f64_val,
            f128_val,
            d128_val,
            exact_dec,
        });
        Ok(())
    }

    /// Pushes a pre-computed [`FixedDecimal`] value directly onto the evaluation stack.
    ///
    /// # Arguments
    ///
    /// * `val` - Exact [`FixedDecimal`] operand or intrinsic result.
    pub fn push_decimal(&mut self, val: FixedDecimal) {
        self.max_operand_scale = self.max_operand_scale.max(val.scale());
        self.values.push(EvalStackItem::Decimal {
            val,
            fast_cmp: None,
        });
    }

    /// Pops and returns the top [`FixedDecimal`] from the evaluation stack.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] if the evaluation stack is empty or non-convertible.
    pub fn pop_decimal(&mut self) -> Result<FixedDecimal> {
        self.pop_item("m12_arg")?.to_fixed_decimal()
    }

    /// Negates the top operand on the stack (`UnaryMinus`).
    pub fn negate_top(&mut self) {
        if let Some(top) = self.values.last_mut() {
            *top = top.negated();
        }
    }

    /// Pops `(lhs, rhs)`, evaluates `op`, latches any size error, and pushes the result.
    ///
    /// # Arguments
    ///
    /// * `op` - Binary arithmetic operator.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] on stack underflow or scale bound error.
    pub fn apply_binop(&mut self, op: DecimalArithOp) -> Result<()> {
        self.apply_binop_with_mode(op, self.arith_mode)
    }

    /// Pops `(lhs, rhs)`, evaluates `op` under explicit `mode` (`Default`, `Osvs`, `IsoStandard`,
    /// `IsoStandardBinary`, or `IsoStandardDecimal`), latches any size error, and pushes the result.
    ///
    /// # Arguments
    ///
    /// * `op` - Binary arithmetic operator.
    /// * `mode` - Explicit [`ArithmeticDialectMode`] governing intermediate representation and rounding.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] on stack underflow or scale bound error.
    pub fn apply_binop_with_mode(
        &mut self,
        op: DecimalArithOp,
        mode: ArithmeticDialectMode,
    ) -> Result<()> {
        let rhs_item = self.pop_item("rhs")?;
        let lhs_item = self.pop_item("lhs")?;
        if mode == ArithmeticDialectMode::IsoStandardDecimal {
            let (res_d, st) = apply_d128_binop(lhs_item.to_d128(), rhs_item.to_d128(), op);
            if st.is_error() && self.sticky_status.is_none() {
                self.sticky_status = Some(st);
            }
            self.values
                .push(EvalStackItem::FloatDec { d128_val: res_d });
            return Ok(());
        }
        if mode == ArithmeticDialectMode::IsoStandardBinary {
            let is_f128 = matches!(
                (&lhs_item, &rhs_item),
                (
                    EvalStackItem::FloatBin {
                        width: FloatBinaryWidth::Bits128,
                        ..
                    },
                    _
                ) | (
                    _,
                    EvalStackItem::FloatBin {
                        width: FloatBinaryWidth::Bits128,
                        ..
                    }
                )
            );
            if is_f128 {
                let _ignored = self.try_apply_float_binop(&lhs_item, &rhs_item, op);
                return Ok(());
            }
            let (res_f64, st) = apply_f64_binop(lhs_item.to_f64(), rhs_item.to_f64(), op);
            if st.is_error() && self.sticky_status.is_none() {
                self.sticky_status = Some(st);
            }
            self.values.push(EvalStackItem::FloatBin {
                width: FloatBinaryWidth::Bits64,
                f64_val: res_f64,
                f128_val: FloatBinary128::from_f64(res_f64).unwrap_or(FloatBinary128::ZERO),
                gnu_tolerance: false,
            });
            return Ok(());
        }
        if self.try_apply_float_binop(&lhs_item, &rhs_item, op) {
            return Ok(());
        }

        let lhs = lhs_item.exact_sci_decimal().unwrap_or(FixedDecimal::ZERO);
        let rhs = rhs_item.exact_sci_decimal().unwrap_or(FixedDecimal::ZERO);
        let div_scale = mode.division_intermediate_scale(
            self.max_operand_scale,
            self.osvs_target.0,
            self.osvs_target.1,
        );
        let div_round = if mode == ArithmeticDialectMode::IsoStandard {
            RoundingMode::NearestAwayFromZero
        } else {
            RoundingMode::Truncation
        };
        let (res, st) = match op {
            DecimalArithOp::Add => lhs.checked_add(&rhs),
            DecimalArithOp::Sub => lhs.checked_sub(&rhs),
            DecimalArithOp::Mul => lhs.checked_mul(&rhs),
            DecimalArithOp::Div => lhs.checked_div(&rhs, div_scale, div_round),
            DecimalArithOp::Pow => lhs.checked_pow(
                &rhs,
                FixedDecimal::DEFAULT_DIV_SCALE,
                RoundingMode::NearestAwayFromZero,
            ),
        }
        .unwrap_or((FixedDecimal::ZERO, SizeErrorStatus::Overflowed));
        if st.is_error() && self.sticky_status.is_none() {
            self.sticky_status = Some(st);
        }
        self.max_operand_scale = self.max_operand_scale.max(res.scale());
        self.values.push(EvalStackItem::Decimal {
            val: res,
            fast_cmp: None,
        });
        Ok(())
    }

    /// Records `st` in `self.sticky_status` if `st` represents an arithmetic error and no sticky error is set yet.
    ///
    /// # Arguments
    ///
    /// * `st` - Candidate [`SizeErrorStatus`].
    const fn record_sticky_if_error(&mut self, st: SizeErrorStatus) {
        if st.is_error() && self.sticky_status.is_none() {
            self.sticky_status = Some(st);
        }
    }

    /// Evaluates a 64-bit IEEE binary float (or mixed float + scientific literal) binary operation and pushes the result.
    ///
    /// # Arguments
    ///
    /// * `lhs_item` - Left-hand [`EvalStackItem`].
    /// * `rhs_item` - Right-hand [`EvalStackItem`].
    /// * `op` - Binary arithmetic operator.
    /// * `gnu_tol` - Whether `GnuCOBOL` binary-float tolerance is active.
    fn push_f64_or_sci_float_bin_binop(
        &mut self,
        lhs_item: &EvalStackItem,
        rhs_item: &EvalStackItem,
        op: DecimalArithOp,
        gnu_tol: bool,
    ) {
        let has_sci = matches!(lhs_item, EvalStackItem::SciExpr { .. })
            || matches!(rhs_item, EvalStackItem::SciExpr { .. });
        let (res_f64, quad_val, st) = if has_sci {
            let (r128, s128) = apply_f128_binop(lhs_item.to_f128(), rhs_item.to_f128(), op);
            let v = r128
                .to_f64_with_rounding(RoundingMode::Truncation)
                .unwrap_or(f64::INFINITY);
            (v, r128, s128)
        } else {
            let (v, sf) = apply_f64_binop(lhs_item.to_f64(), rhs_item.to_f64(), op);
            (
                v,
                FloatBinary128::from_f64(v).unwrap_or(FloatBinary128::ZERO),
                sf,
            )
        };
        self.record_sticky_if_error(st);
        self.values.push(EvalStackItem::FloatBin {
            width: FloatBinaryWidth::Bits64,
            f64_val: res_f64,
            f128_val: quad_val,
            gnu_tolerance: gnu_tol,
        });
    }

    /// Evaluates a scientific-literal (`SciExpr`) binary operation across `f64`, `f128`, `d128`, and exact decimal tracks.
    ///
    /// # Arguments
    ///
    /// * `lhs_item` - Left-hand [`EvalStackItem`].
    /// * `rhs_item` - Right-hand [`EvalStackItem`].
    /// * `op` - Binary arithmetic operator.
    fn push_sci_expr_binop(
        &mut self,
        lhs_item: &EvalStackItem,
        rhs_item: &EvalStackItem,
        op: DecimalArithOp,
    ) {
        let (f64_val, st_f) = apply_f64_binop(lhs_item.to_f64(), rhs_item.to_f64(), op);
        let (f128_val, _) = apply_f128_binop(lhs_item.to_f128(), rhs_item.to_f128(), op);
        let (d128_val, _) = apply_d128_binop(lhs_item.to_d128(), rhs_item.to_d128(), op);
        let exact_dec = match (lhs_item.exact_sci_decimal(), rhs_item.exact_sci_decimal()) {
            (Some(ld), Some(rd)) => eval_sci_exact_decimal_binop(&ld, &rd, op),
            _ => None,
        };
        self.record_sticky_if_error(st_f);
        self.values.push(EvalStackItem::SciExpr {
            f64_val,
            f128_val,
            d128_val,
            exact_dec,
        });
    }

    /// Evaluates `op` in IEEE-754 binary/decimal floating-point when either operand is floating-point,
    /// pushing the result and returning `true` when handled.
    ///
    /// # Arguments
    ///
    /// * `lhs_item` - Left-hand [`EvalStackItem`].
    /// * `rhs_item` - Right-hand [`EvalStackItem`].
    /// * `op` - Binary arithmetic operator.
    fn try_apply_float_binop(
        &mut self,
        lhs_item: &EvalStackItem,
        rhs_item: &EvalStackItem,
        op: DecimalArithOp,
    ) -> bool {
        let gnu_tol = matches!(
            lhs_item,
            EvalStackItem::FloatBin {
                gnu_tolerance: true,
                ..
            }
        ) || matches!(
            rhs_item,
            EvalStackItem::FloatBin {
                gnu_tolerance: true,
                ..
            }
        );
        let has_float_bin = matches!(
            (lhs_item, rhs_item),
            (EvalStackItem::FloatBin { .. }, _) | (_, EvalStackItem::FloatBin { .. })
        );
        if has_float_bin
            && (!gnu_tol
                || matches!(
                    (lhs_item, rhs_item),
                    (
                        EvalStackItem::FloatBin {
                            width: FloatBinaryWidth::Bits128,
                            ..
                        },
                        _
                    ) | (
                        _,
                        EvalStackItem::FloatBin {
                            width: FloatBinaryWidth::Bits128,
                            ..
                        }
                    )
                ))
        {
            let (res128, st) = apply_f128_binop(lhs_item.to_f128(), rhs_item.to_f128(), op);
            self.record_sticky_if_error(st);
            self.values.push(EvalStackItem::FloatBin {
                width: FloatBinaryWidth::Bits128,
                f64_val: res128.to_f64().unwrap_or(f64::INFINITY),
                f128_val: res128,
                gnu_tolerance: gnu_tol,
            });
            return true;
        }
        if matches!(
            (lhs_item, rhs_item),
            (EvalStackItem::FloatDec { .. }, _) | (_, EvalStackItem::FloatDec { .. })
        ) {
            let (res_d, st) = apply_d128_binop(lhs_item.to_d128(), rhs_item.to_d128(), op);
            self.record_sticky_if_error(st);
            self.values
                .push(EvalStackItem::FloatDec { d128_val: res_d });
            return true;
        }
        if has_float_bin {
            self.push_f64_or_sci_float_bin_binop(lhs_item, rhs_item, op, gnu_tol);
            return true;
        }
        if matches!(
            (lhs_item, rhs_item),
            (EvalStackItem::SciExpr { .. }, _) | (_, EvalStackItem::SciExpr { .. })
        ) {
            self.push_sci_expr_binop(lhs_item, rhs_item, op);
            return true;
        }
        false
    }

    /// Peeks the top operand and stores it into `dst_bytes` with `mode`, `high_order`, and `neg_zero`.
    ///
    /// # Arguments
    ///
    /// * `dst_bytes` - Destination field bytes.
    /// * `dst_spec_bytes` - Serialized destination [`crate::desc_codec::RuntimeFieldSpec`].
    /// * `mode` - Rounding mode.
    /// * `high_order` - `FlagOverflow` vs `ModuloTruncate`.
    /// * `neg_zero` - Negative-zero preservation policy.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] on empty stack or descriptor error.
    pub fn store_top(
        &self,
        dst_bytes: &mut [u8],
        dst_spec_bytes: &[u8],
        mode: RoundingMode,
        high_order: HighOrderPolicy,
        neg_zero: NegZeroPolicy,
    ) -> Result<SizeErrorStatus> {
        self.store_top_with_cause(dst_bytes, dst_spec_bytes, mode, high_order, neg_zero)
            .map(|(st, _)| st)
    }

    /// Fast-paths storing a non-negative integer decimal into an ASCII unsigned integer zoned field.
    ///
    /// # Arguments
    ///
    /// * `item` - Top [`EvalStackItem`].
    /// * `dst_bytes` - Destination field bytes.
    /// * `dst_spec_bytes` - Serialized destination descriptor.
    /// * `high_order` - `FlagOverflow` vs `ModuloTruncate`.
    fn try_fast_store_unsigned_zoned_int(
        item: &EvalStackItem,
        dst_bytes: &mut [u8],
        dst_spec_bytes: &[u8],
        high_order: HighOrderPolicy,
    ) -> bool {
        if let EvalStackItem::Decimal { val, .. } = item
            && val.scale() == 0
            && !val.is_negative()
            && let Some(d) = crate::desc_codec::is_ascii_unsigned_int_zoned_spec(dst_spec_bytes)
            && usize::from(d) == dst_bytes.len()
            && let Some(rem) = val.mantissa().to_u128()
            && let Ok(mut u) = u64::try_from(rem)
        {
            let cap = 10_u64.saturating_pow(u32::from(d));
            if u < cap || high_order == HighOrderPolicy::ModuloTruncate {
                for slot in dst_bytes.iter_mut().rev() {
                    *slot = b'0' + u8::try_from(u % 10).unwrap_or(0);
                    u /= 10;
                }
                return true;
            }
        }
        false
    }

    /// Adapts `base_desc` for dynamic-width `ZonedDecimal` slices and `PackedIntByteCapacity` widening.
    ///
    /// # Arguments
    ///
    /// * `base_desc` - Decoded target [`MoveFieldDesc`].
    /// * `val` - Fixed-point decimal being stored.
    /// * `dst_bytes` - Current destination field bytes.
    /// * `high_order` - `FlagOverflow` vs `ModuloTruncate`.
    /// * `neg_zero` - Negative-zero / packed-byte-capacity policy.
    fn adapt_target_desc_for_store(
        base_desc: &MoveFieldDesc,
        val: &FixedDecimal,
        dst_bytes: &[u8],
        high_order: HighOrderPolicy,
        neg_zero: NegZeroPolicy,
    ) -> MoveFieldDesc {
        let mut eff_desc = base_desc.clone();
        if let HirType::ZonedDecimal {
            digits,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero,
        } = eff_desc.ty
            && digits.get() == 1
            && dst_bytes.len() > 1
            && dst_bytes.len() <= 38
            && !dst_bytes.contains(&b'.')
        {
            let has_lead_sign = matches!(dst_bytes.first(), Some(b'+' | b'-'));
            let dyn_digits = dst_bytes.len().saturating_sub(usize::from(has_lead_sign));
            let n = u8::try_from(dyn_digits).unwrap_or(1);
            let dc = DigitCount::try_new(n).unwrap_or(DigitCount::ONE);
            eff_desc.ty = HirType::ZonedDecimal {
                digits: dc,
                scale: ScaleFactor::ZERO,
                sign: if has_lead_sign {
                    NumericSignSpec::SeparateLeading
                } else {
                    NumericSignSpec::Unsigned
                },
                blank_zero,
            };
        }
        if neg_zero == NegZeroPolicy::PackedIntByteCapacity
            && high_order == HighOrderPolicy::ModuloTruncate
            && let Ok(before) = decode_numeric_field(dst_bytes, base_desc)
        {
            let dst_neg = dst_bytes.last().is_some_and(|&b| (b & 0x0F) == 0x0D);
            let ord = val.cmp_numeric(&before);
            let same_sign_add = if dst_neg {
                ord == Ordering::Less
            } else {
                ord != Ordering::Less
            };
            if same_sign_add
                && let HirType::PackedDecimal { digits, .. } = &mut eff_desc.ty
                && let Ok(wide_d) = DigitCount::try_new(digits.get() | 1)
            {
                *digits = wide_d;
            }
        }
        eff_desc
    }

    /// Peeks the top operand, stores it into `dst_bytes`, and returns `(status, overflow_cause)`.
    ///
    /// # Arguments
    ///
    /// * `dst_bytes` - Destination field bytes.
    /// * `dst_spec_bytes` - Serialized destination [`crate::desc_codec::RuntimeFieldSpec`].
    /// * `mode` - Rounding mode.
    /// * `high_order` - `FlagOverflow` vs `ModuloTruncate`.
    /// * `neg_zero` - Negative-zero preservation policy.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] on empty stack or descriptor error.
    pub fn store_top_with_cause(
        &self,
        dst_bytes: &mut [u8],
        dst_spec_bytes: &[u8],
        mode: RoundingMode,
        high_order: HighOrderPolicy,
        neg_zero: NegZeroPolicy,
    ) -> Result<(SizeErrorStatus, SizeOverflowCause)> {
        if let Some(err_st) = self.sticky_status {
            return Ok((err_st, SizeOverflowCause::HighOrderOverflow));
        }
        let item = self
            .values
            .last()
            .ok_or_else(|| CoblangError::DecimalDomain {
                operation: coblang_common::DecimalOpKind::EvalStack,
                message: String::from("empty decimal evaluation stack"),
            })?;
        if Self::try_fast_store_unsigned_zoned_int(item, dst_bytes, dst_spec_bytes, high_order) {
            return Ok((SizeErrorStatus::Exact, SizeOverflowCause::HighOrderOverflow));
        }
        let spec = decode_field_spec(dst_spec_bytes)?;
        match spec.desc.ty {
            HirType::FloatBinary { width } => {
                let st = store_item_to_binary_float(item, width, dst_bytes, high_order);
                return Ok((st, SizeOverflowCause::HighOrderOverflow));
            }
            HirType::FloatDecimal { width } => {
                let (st, cause) =
                    store_item_to_decimal_float(item, width, mode, dst_bytes, high_order)?;
                return Ok((st, cause));
            }
            _ => {}
        }
        let val = item_to_fixed_for_target(item, &spec.desc.ty, mode);
        let Ok((val, pre_st, pre_cause)) = val else {
            return Ok((
                SizeErrorStatus::Overflowed,
                SizeOverflowCause::HighOrderOverflow,
            ));
        };
        if pre_st.is_error() {
            return Ok((pre_st, pre_cause));
        }
        if neg_zero == NegZeroPolicy::PreserveExistingNegZero
            && mode == RoundingMode::Truncation
            && val.is_zero()
            && is_zoned_negative_zero(dst_bytes, &spec.desc)
        {
            return Ok((SizeErrorStatus::Exact, SizeOverflowCause::HighOrderOverflow));
        }
        let eff_desc =
            Self::adapt_target_desc_for_store(&spec.desc, &val, dst_bytes, high_order, neg_zero);
        let cause = if mode == RoundingMode::Prohibited
            && store_decimal_to_field(
                &val,
                &mut dst_bytes.to_vec(),
                &eff_desc,
                RoundingMode::Truncation,
                HighOrderPolicy::FlagOverflow,
            )
            .is_ok_and(|trunc_st| !trunc_st.is_error())
        {
            SizeOverflowCause::ProhibitedTruncation
        } else {
            SizeOverflowCause::HighOrderOverflow
        };
        let st = store_decimal_to_field(&val, dst_bytes, &eff_desc, mode, high_order)?;
        if !st.is_error()
            && high_order == HighOrderPolicy::ModuloTruncate
            && let HirType::ZonedDecimal { scale, sign, .. } = &spec.desc.ty
            && *sign != NumericSignSpec::Unsigned
            && decode_numeric_field(dst_bytes, &spec.desc).is_ok_and(|d| d.is_zero())
            && val
                .rescale(scale.get(), mode)
                .is_ok_and(|(rescaled, _)| rescaled.is_negative())
        {
            encode_zoned_negative_zero(dst_bytes, &spec.desc);
        }
        Ok((st, cause))
    }

    /// Pops `(dividend, divisor)` and computes ISO COBOL `DIVIDE ... GIVING q [ROUNDED] REMAINDER r`.
    ///
    /// Returns `(new_q_bytes, new_r_bytes, status)` where `None` indicates the target must remain untouched.
    ///
    /// # Arguments
    ///
    /// * `q_init` - Current quotient `(initial_bytes, spec_bytes, rounding_mode)`.
    /// * `r_init` - Current remainder `(initial_bytes, spec_bytes)`.
    /// * `high_order` - `FlagOverflow` vs `ModuloTruncate`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] on stack underflow or descriptor error.
    pub fn divide_remainder(
        &mut self,
        q_init: (&[u8], &[u8], RoundingMode),
        r_init: (&[u8], &[u8]),
        high_order: HighOrderPolicy,
    ) -> Result<DivRemOutcome> {
        let divisor = self.pop_item("divisor")?.to_fixed_decimal()?;
        let dividend = self.pop_item("dividend")?.to_fixed_decimal()?;
        if let Some(err_st) = self.sticky_status {
            return Ok(DivRemOutcome {
                quotient_bytes: None,
                remainder_bytes: None,
                status: err_st,
            });
        }
        let (q_cur, q_spec_bytes, q_mode) = q_init;
        let (r_cur, r_spec_bytes) = r_init;
        let q_spec = decode_field_spec(q_spec_bytes)?;
        let r_spec = decode_field_spec(r_spec_bytes)?;
        let (q_digits, q_scale, q_signed) = extract_quotient_capacity(&q_spec.desc);

        let (q_val, rem_val, div_status) = dividend
            .checked_div_rem_cobol(&divisor, (q_digits, q_scale, q_signed), q_mode)
            .unwrap_or((
                FixedDecimal::ZERO,
                FixedDecimal::ZERO,
                SizeErrorStatus::Overflowed,
            ));
        if div_status.is_error() {
            if high_order == HighOrderPolicy::ModuloTruncate
                && div_status == SizeErrorStatus::Overflowed
            {
                let mut q_buf = q_cur.to_vec();
                let _ignored = store_decimal_to_field(
                    &q_val,
                    &mut q_buf,
                    &q_spec.desc,
                    q_mode,
                    HighOrderPolicy::ModuloTruncate,
                )?;
                return Ok(DivRemOutcome {
                    quotient_bytes: Some(q_buf),
                    remainder_bytes: None,
                    status: div_status,
                });
            }
            return Ok(DivRemOutcome {
                quotient_bytes: None,
                remainder_bytes: None,
                status: div_status,
            });
        }

        let mut q_buf = q_cur.to_vec();
        let q_store_st =
            store_decimal_to_field(&q_val, &mut q_buf, &q_spec.desc, q_mode, high_order)?;
        if q_store_st.is_error() {
            return Ok(DivRemOutcome {
                quotient_bytes: None,
                remainder_bytes: None,
                status: q_store_st,
            });
        }
        let mut r_buf = r_cur.to_vec();
        let r_store_st = store_decimal_to_field(
            &rem_val,
            &mut r_buf,
            &r_spec.desc,
            RoundingMode::Truncation,
            high_order,
        )?;
        if r_store_st.is_error() {
            return Ok(DivRemOutcome {
                quotient_bytes: Some(q_buf),
                remainder_bytes: None,
                status: r_store_st,
            });
        }
        Ok(DivRemOutcome {
            quotient_bytes: Some(q_buf),
            remainder_bytes: Some(r_buf),
            status: SizeErrorStatus::Exact,
        })
    }

    /// Pops `(lhs, rhs)` and evaluates `lhs <rel> rhs` algebraically or under IEEE/GnuCOBOL float rules.
    ///
    /// # Arguments
    ///
    /// * `rel` - Relational operator.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DecimalDomain`] on stack underflow.
    pub fn compare_top_two(&mut self, rel: RelCmpOp) -> Result<bool> {
        let rhs = self.pop_item("rhs")?;
        let lhs = self.pop_item("lhs")?;
        let ord = compare_eval_items(&lhs, &rhs);
        Ok(rel.matches_ordering(ord))
    }

    /// Pops one [`EvalStackItem`] or returns [`CoblangError::DecimalDomain`].
    ///
    /// # Arguments
    ///
    /// * `label` - Operand label for diagnostics.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError::DecimalDomain` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
    fn pop_item(&mut self, label: &'static str) -> Result<EvalStackItem> {
        self.values
            .pop()
            .ok_or_else(|| CoblangError::DecimalDomain {
                operation: coblang_common::DecimalOpKind::EvalStack,
                message: format!("decimal evaluation stack underflow ({label})"),
            })
    }
}

/// Applies `op` in IEEE 754 `f64`.
///
/// # Arguments
///
/// * `la` - Left `f64`.
/// * `rb` - Right `f64`.
/// * `op` - Arithmetic operator.
#[must_use]
fn apply_f64_binop(la: f64, rb: f64, op: DecimalArithOp) -> (f64, SizeErrorStatus) {
    match op {
        DecimalArithOp::Add => {
            let v = la + rb;
            (
                v,
                if v.is_finite() {
                    SizeErrorStatus::Exact
                } else {
                    SizeErrorStatus::Overflowed
                },
            )
        }
        DecimalArithOp::Sub => {
            let v = la - rb;
            (
                v,
                if v.is_finite() {
                    SizeErrorStatus::Exact
                } else {
                    SizeErrorStatus::Overflowed
                },
            )
        }
        DecimalArithOp::Mul => {
            let v = la * rb;
            (
                v,
                if v.is_finite() {
                    SizeErrorStatus::Exact
                } else {
                    SizeErrorStatus::Overflowed
                },
            )
        }
        DecimalArithOp::Div => {
            if rb == 0.0 {
                return (0.0, SizeErrorStatus::DivisionByZero);
            }
            let v = la / rb;
            (
                v,
                if v.is_finite() {
                    SizeErrorStatus::Exact
                } else {
                    SizeErrorStatus::Overflowed
                },
            )
        }
        DecimalArithOp::Pow => {
            if la == 0.0 && rb == 0.0 {
                return (0.0, SizeErrorStatus::InvalidExponent);
            }
            if la == 0.0 && rb < 0.0 {
                return (0.0, SizeErrorStatus::DivisionByZero);
            }
            let v = la.powf(rb);
            (
                v,
                if v.is_finite() {
                    SizeErrorStatus::Exact
                } else if la < 0.0 {
                    SizeErrorStatus::InvalidExponent
                } else {
                    SizeErrorStatus::Overflowed
                },
            )
        }
    }
}

/// Applies `op` in 113-bit [`FloatBinary128`].
///
/// # Arguments
///
/// * `la` - Left `FloatBinary128`.
/// * `rb` - Right `FloatBinary128`.
/// * `op` - Arithmetic operator.
#[must_use]
fn apply_f128_binop(
    la: FloatBinary128,
    rb: FloatBinary128,
    op: DecimalArithOp,
) -> (FloatBinary128, SizeErrorStatus) {
    match op {
        DecimalArithOp::Add => la.checked_add(rb),
        DecimalArithOp::Sub => la.checked_sub(rb),
        DecimalArithOp::Mul => la.checked_mul(rb),
        DecimalArithOp::Div => la.checked_div(rb),
        DecimalArithOp::Pow => {
            let (v, st) =
                apply_f64_binop(la.to_f64().unwrap_or(0.0), rb.to_f64().unwrap_or(0.0), op);
            (
                FloatBinary128::from_f64(v).unwrap_or(FloatBinary128::ZERO),
                st,
            )
        }
    }
}

/// Applies `op` in 34-digit [`Decimal128Bid`].
///
/// # Arguments
///
/// * `la` - Left `Decimal128Bid`.
/// * `rb` - Right `Decimal128Bid`.
/// * `op` - Arithmetic operator.
#[must_use]
fn apply_d128_binop(
    la: Decimal128Bid,
    rb: Decimal128Bid,
    op: DecimalArithOp,
) -> (Decimal128Bid, SizeErrorStatus) {
    let mode = RoundingMode::Truncation;
    match op {
        DecimalArithOp::Add => la.checked_add(rb, mode),
        DecimalArithOp::Sub => la.checked_sub(rb, mode),
        DecimalArithOp::Mul => la.checked_mul(rb, mode),
        DecimalArithOp::Div => la.checked_div(rb, mode),
        DecimalArithOp::Pow => {
            let (Ok(ld), Ok(rd)) = (la.to_fixed_decimal(), rb.to_fixed_decimal()) else {
                return (
                    Decimal128Bid::from_ne_bytes([0; 16]),
                    SizeErrorStatus::Overflowed,
                );
            };
            let (p, st) = ld
                .checked_pow(&rd, 34, mode)
                .unwrap_or((FixedDecimal::ZERO, SizeErrorStatus::Overflowed));
            (
                Decimal128Bid::from_fixed_decimal(&p, mode)
                    .unwrap_or(Decimal128Bid::from_ne_bytes([0; 16])),
                st,
            )
        }
    }
}

/// Stores `item` into an IEEE 754 binary float (`COMP-1`, `COMP-2`, `FLOAT-EXTENDED`), honoring `ON SIZE ERROR` on overflow.
///
/// # Arguments
///
/// * `item` - Evaluated top-of-stack operand.
/// * `width` - Target binary float width.
/// * `dst_bytes` - Mutable destination storage slice.
/// * `high_order` - `FlagOverflow` leaves `dst_bytes` unmodified on non-finite overflow.
#[must_use]
fn store_item_to_binary_float(
    item: &EvalStackItem,
    width: FloatBinaryWidth,
    dst_bytes: &mut [u8],
    high_order: HighOrderPolicy,
) -> SizeErrorStatus {
    match width {
        FloatBinaryWidth::Bits32 => {
            let v = item.to_f32();
            if !v.is_finite() {
                if high_order == HighOrderPolicy::ModuloTruncate
                    && let Some(s) = dst_bytes.get_mut(..4)
                {
                    s.copy_from_slice(&v.to_ne_bytes());
                }
                return SizeErrorStatus::Overflowed;
            }
            if let Some(s) = dst_bytes.get_mut(..4) {
                s.copy_from_slice(&v.to_ne_bytes());
            }
        }
        FloatBinaryWidth::Bits64 => {
            let v = item.to_f64();
            if !v.is_finite() {
                if high_order == HighOrderPolicy::ModuloTruncate
                    && let Some(s) = dst_bytes.get_mut(..8)
                {
                    s.copy_from_slice(&v.to_ne_bytes());
                }
                return SizeErrorStatus::Overflowed;
            }
            if let Some(s) = dst_bytes.get_mut(..8) {
                s.copy_from_slice(&v.to_ne_bytes());
            }
        }
        FloatBinaryWidth::Bits128 => {
            let b128 = item.to_f128();
            if !b128.is_finite() {
                return SizeErrorStatus::Overflowed;
            }
            if let Some(s) = dst_bytes.get_mut(..16) {
                s.copy_from_slice(&b128.to_ne_bytes());
            }
        }
    }
    SizeErrorStatus::Exact
}

/// Evaluates `op` on high-precision [`FixedDecimal`] intermediates (`50` fractional digits for division).
///
/// # Arguments
///
/// * `ld` - Left [`FixedDecimal`].
/// * `rd` - Right [`FixedDecimal`].
/// * `op` - Arithmetic operator.
#[must_use]
fn eval_sci_exact_decimal_binop(
    ld: &FixedDecimal,
    rd: &FixedDecimal,
    op: DecimalArithOp,
) -> Option<FixedDecimal> {
    let outcome = match op {
        DecimalArithOp::Add => ld.checked_add(rd),
        DecimalArithOp::Sub => ld.checked_sub(rd),
        DecimalArithOp::Mul => ld.checked_mul(rd),
        DecimalArithOp::Div => ld.checked_div(rd, 50, RoundingMode::Truncation),
        DecimalArithOp::Pow => ld.checked_pow(
            rd,
            FixedDecimal::DEFAULT_DIV_SCALE,
            RoundingMode::Truncation,
        ),
    };
    outcome
        .ok()
        .and_then(|(res, st)| (!st.is_error()).then_some(res))
}

/// Stores `item` into `FLOAT-DECIMAL-16` or `FLOAT-DECIMAL-34` using `mode`.
///
/// # Arguments
///
/// * `item` - Evaluated top-of-stack operand.
/// * `width` - Target decimal float width.
/// * `mode` - Active [`RoundingMode`].
/// * `dst_bytes` - Mutable destination storage slice.
/// * `high_order` - `FlagOverflow` vs `ModuloTruncate`.
///
/// # Errors
///
/// Returns `Err(SizeOverflowCause))` when validation, decoding, or execution fails.
fn store_item_to_decimal_float(
    item: &EvalStackItem,
    width: FloatDecimalWidth,
    mode: RoundingMode,
    dst_bytes: &mut [u8],
    high_order: HighOrderPolicy,
) -> Result<(SizeErrorStatus, SizeOverflowCause)> {
    let d128 = item
        .exact_sci_decimal()
        .and_then(|dec| Decimal128Bid::from_fixed_decimal(&dec, mode).ok())
        .unwrap_or_else(|| item.to_d128());
    match width {
        FloatDecimalWidth::Decimal64 => {
            let (d64, st) = d128.to_decimal64(mode)?;
            let cause = if mode == RoundingMode::Prohibited && st.is_error() {
                SizeOverflowCause::ProhibitedTruncation
            } else {
                SizeOverflowCause::HighOrderOverflow
            };
            if st.is_error() && high_order == HighOrderPolicy::FlagOverflow {
                return Ok((st, cause));
            }
            if let Some(s) = dst_bytes.get_mut(..8) {
                s.copy_from_slice(&d64.to_ne_bytes());
            }
            Ok((st, cause))
        }
        FloatDecimalWidth::Decimal128 => {
            if let Some(s) = dst_bytes.get_mut(..16) {
                s.copy_from_slice(&d128.to_ne_bytes());
            }
            Ok((SizeErrorStatus::Exact, SizeOverflowCause::HighOrderOverflow))
        }
    }
}

/// Quantizes `item` into a [`FixedDecimal`] suitable for storing into fixed-point `target_ty` under `mode`.
///
/// # Arguments
///
/// * `item` - Evaluated top-of-stack operand.
/// * `target_ty` - Destination [`HirType`].
/// * `mode` - Active [`RoundingMode`].
///
/// # Errors
///
/// Returns `Err(SizeErrorStatus, SizeOverflowCause))` when validation, decoding, or execution fails.
fn item_to_fixed_for_target(
    item: &EvalStackItem,
    target_ty: &HirType,
    mode: RoundingMode,
) -> Result<(FixedDecimal, SizeErrorStatus, SizeOverflowCause)> {
    let target_scale = match target_ty {
        HirType::ZonedDecimal { scale, .. }
        | HirType::PackedDecimal { scale, .. }
        | HirType::BinaryInt { scale, .. }
        | HirType::NumericEdited { scale, .. } => scale.get(),
        _ => 0,
    };
    match item {
        EvalStackItem::Decimal { val, .. } => Ok((
            *val,
            SizeErrorStatus::Exact,
            SizeOverflowCause::HighOrderOverflow,
        )),
        EvalStackItem::FloatBin {
            width: FloatBinaryWidth::Bits128,
            f128_val,
            ..
        } => {
            let (d, st) = f128_val.to_fixed_decimal(target_scale, mode)?;
            let cause = if mode == RoundingMode::Prohibited
                && st.is_error()
                && f128_val
                    .to_fixed_decimal(target_scale, RoundingMode::Truncation)
                    .is_ok_and(|(_, ts)| !ts.is_error())
            {
                SizeOverflowCause::ProhibitedTruncation
            } else {
                SizeOverflowCause::HighOrderOverflow
            };
            Ok((d, st, cause))
        }
        EvalStackItem::FloatBin { f64_val, .. } | EvalStackItem::SciExpr { f64_val, .. } => {
            let (d, st) = FixedDecimal::from_f64(*f64_val, target_scale, mode)?;
            let cause = if mode == RoundingMode::Prohibited
                && st.is_error()
                && FixedDecimal::from_f64(*f64_val, target_scale, RoundingMode::Truncation)
                    .is_ok_and(|(_, ts)| !ts.is_error())
            {
                SizeOverflowCause::ProhibitedTruncation
            } else {
                SizeOverflowCause::HighOrderOverflow
            };
            Ok((d, st, cause))
        }
        EvalStackItem::FloatDec { d128_val } => d128_val.to_fixed_decimal().map(|d| {
            (
                d,
                SizeErrorStatus::Exact,
                SizeOverflowCause::HighOrderOverflow,
            )
        }),
    }
}

/// Compares two [`EvalStackItem`] operands according to ISO 2023 / `GnuCOBOL` numeric & float rules.
///
/// # Arguments
///
/// * `lhs` - Left operand.
/// * `rhs` - Right operand.
#[must_use]
fn compare_eval_items(lhs: &EvalStackItem, rhs: &EvalStackItem) -> Ordering {
    if let (
        EvalStackItem::Decimal {
            val: lv,
            fast_cmp: l_fast,
        },
        EvalStackItem::Decimal {
            val: rv,
            fast_cmp: r_fast,
        },
    ) = (lhs, rhs)
    {
        match (l_fast, r_fast) {
            (
                Some(FastCompareOperand::UnsignedZoned {
                    digits: d1,
                    scale: s1,
                    raw: b1,
                }),
                Some(FastCompareOperand::UnsignedZoned {
                    digits: d2,
                    scale: s2,
                    raw: b2,
                }),
            ) if d1 == d2 && s1 == s2 => {
                let n = usize::from(*d1);
                return b1.get(..n).unwrap_or(&[]).cmp(b2.get(..n).unwrap_or(&[]));
            }
            (
                Some(FastCompareOperand::UnsignedZoned {
                    digits: d,
                    scale: 0,
                    raw: b,
                }),
                Some(FastCompareOperand::IntZeroLiteral),
            ) => {
                let n = usize::from(*d);
                let zeros = [b'0'; 38];
                return b.get(..n).unwrap_or(&[]).cmp(zeros.get(..n).unwrap_or(&[]));
            }
            (
                Some(FastCompareOperand::IntZeroLiteral),
                Some(FastCompareOperand::UnsignedZoned {
                    digits: d,
                    scale: 0,
                    raw: b,
                }),
            ) => {
                let n = usize::from(*d);
                let zeros = [b'0'; 38];
                return zeros.get(..n).unwrap_or(&[]).cmp(b.get(..n).unwrap_or(&[]));
            }
            _ => {}
        }
        return lv.cmp_numeric(rv);
    }
    if matches!(
        (lhs, rhs),
        (EvalStackItem::FloatBin { .. }, _) | (_, EvalStackItem::FloatBin { .. })
    ) {
        return compare_binary_float_items(lhs, rhs);
    }
    lhs.to_d128().cmp_numeric(rhs.to_d128())
}

/// Compares `lhs` and `rhs` when at least one operand is `EvalStackItem::FloatBin`.
///
/// # Arguments
///
/// * `lhs` - Left operand.
/// * `rhs` - Right operand.
#[must_use]
fn compare_binary_float_items(lhs: &EvalStackItem, rhs: &EvalStackItem) -> Ordering {
    let gnu_tol = matches!(
        lhs,
        EvalStackItem::FloatBin {
            gnu_tolerance: true,
            ..
        }
    ) || matches!(
        rhs,
        EvalStackItem::FloatBin {
            gnu_tolerance: true,
            ..
        }
    );
    if gnu_tol {
        let lf = lhs.to_f64();
        let rf = rhs.to_f64();
        if lf == 0.0 && rf == 0.0 {
            return Ordering::Equal;
        }
        if lf != 0.0 && rf != 0.0 && (lf - rf).abs() <= 1e-7_f64 * lf.abs().max(rf.abs()) {
            return Ordering::Equal;
        }
        return lf.total_cmp(&rf);
    }
    if matches!(
        (lhs, rhs),
        (
            EvalStackItem::FloatBin {
                width: FloatBinaryWidth::Bits32,
                ..
            },
            EvalStackItem::Decimal { .. } | EvalStackItem::SciExpr { .. }
        ) | (
            EvalStackItem::Decimal { .. } | EvalStackItem::SciExpr { .. },
            EvalStackItem::FloatBin {
                width: FloatBinaryWidth::Bits32,
                ..
            }
        )
    ) {
        let lf = lhs.to_f32();
        let rf = rhs.to_f32();
        return if lf == 0.0 && rf == 0.0 {
            Ordering::Equal
        } else {
            lf.total_cmp(&rf)
        };
    }
    if matches!(
        (lhs, rhs),
        (
            EvalStackItem::FloatBin {
                width: FloatBinaryWidth::Bits128,
                ..
            },
            _
        ) | (
            _,
            EvalStackItem::FloatBin {
                width: FloatBinaryWidth::Bits128,
                ..
            }
        )
    ) {
        return lhs.to_f128().cmp_numeric(rhs.to_f128());
    }
    let lf = lhs.to_f64();
    let rf = rhs.to_f64();
    if lf == 0.0 && rf == 0.0 {
        Ordering::Equal
    } else {
        lf.total_cmp(&rf)
    }
}

/// Extracts `(DigitCount, ScaleFactor, SignednessPolicy)` for `DIVIDE ... REMAINDER` quotient calculation.
///
/// # Arguments
///
/// * `desc` - Quotient field descriptor.
fn extract_quotient_capacity(desc: &MoveFieldDesc) -> (DigitCount, ScaleFactor, SignednessPolicy) {
    match &desc.ty {
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            ..
        } => (
            *digits,
            *scale,
            if matches!(sign, NumericSignSpec::Unsigned) {
                SignednessPolicy::Unsigned
            } else {
                SignednessPolicy::Signed
            },
        ),
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            ..
        }
        | HirType::NumericEdited {
            digits,
            scale,
            sign_capability: sign,
            ..
        } => (
            *digits,
            *scale,
            if *sign == Signedness::Signed {
                SignednessPolicy::Signed
            } else {
                SignednessPolicy::Unsigned
            },
        ),
        HirType::BinaryInt {
            byte_width,
            digits,
            scale,
            sign,
            trunc,
            ..
        } => {
            let eff_digits = match trunc {
                coblang_hir::TruncationPolicy::TruncateToPic => *digits,
                coblang_hir::TruncationPolicy::FullBinaryRange
                | coblang_hir::TruncationPolicy::BinaryNoTrunc => {
                    let hw = match *byte_width {
                        1 => 3,
                        2 => 5,
                        3 => 8,
                        4 => 10,
                        5..=7 => 18,
                        8 => 20,
                        _ => 38,
                    };
                    DigitCount::try_new(hw).unwrap_or(DigitCount::ONE)
                }
            };
            (
                eff_digits,
                *scale,
                if *sign == Signedness::Signed {
                    SignednessPolicy::Signed
                } else {
                    SignednessPolicy::Unsigned
                },
            )
        }
        _ => (
            DigitCount::try_new(38).unwrap_or(DigitCount::ONE),
            ScaleFactor::ZERO,
            SignednessPolicy::Signed,
        ),
    }
}

/// Cached `f64` bit pattern of the most recent `FloatBinary`-to-fixed-decimal conversion's unscaled mantissa.
static LAST_FLOAT_TO_DEC_F64_BITS: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Resets [`LAST_FLOAT_TO_DEC_F64_BITS`] to `0.0` at run-unit initialization and teardown.
pub(crate) fn reset_float_dec_register() {
    LAST_FLOAT_TO_DEC_F64_BITS.store(0, core::sync::atomic::Ordering::Relaxed);
}

/// Captures the unscaled integer mantissa produced when moving a `FloatBinary` source into a fixed-point numeric destination.
///
/// # Arguments
///
/// * `src_bytes` - Stored IEEE-754 binary float bytes.
/// * `src_desc` - Source [`MoveFieldDesc`].
/// * `dst_desc` - Destination [`MoveFieldDesc`].
fn record_float_to_dec_mantissa(
    src_bytes: &[u8],
    src_desc: &MoveFieldDesc,
    dst_desc: &MoveFieldDesc,
) {
    let (_, dst_scale, _) = extract_quotient_capacity(dst_desc);
    let bits = decode_numeric_field(src_bytes, src_desc)
        .and_then(|val| val.rescale(dst_scale.get(), RoundingMode::Truncation))
        .map_or(0_u64, |(scaled, _)| {
            let unscaled: String = scaled.to_string().chars().filter(|&c| c != '.').collect();
            unscaled.parse::<f64>().unwrap_or(0.0).to_bits()
        });
    LAST_FLOAT_TO_DEC_F64_BITS.store(bits, core::sync::atomic::Ordering::Relaxed);
}

/// Staging buffer accumulating formatted `DISPLAY` items without stack `alloca`s.
#[derive(Debug, Default)]
pub struct DisplayStagingBuffer {
    /// Accumulated output bytes for the active `DISPLAY` statement.
    buf: Vec<u8>,
}

/// Returns `true` when `bytes` holds an IEEE-754 `NaN` bit pattern for `COMP-1` (`Bits32`) or `COMP-2` (`Bits64`).
///
/// # Arguments
///
/// * `bytes` - Stored float bytes.
/// * `width` - Declared [`FloatBinaryWidth`].
fn is_non_iso_ieee_nan(bytes: &[u8], width: FloatBinaryWidth) -> bool {
    match width {
        FloatBinaryWidth::Bits32 => <[u8; 4]>::try_from(bytes)
            .map(f32::from_ne_bytes)
            .is_ok_and(f32::is_nan),
        FloatBinaryWidth::Bits64 => <[u8; 8]>::try_from(bytes)
            .map(f64::from_ne_bytes)
            .is_ok_and(f64::is_nan),
        FloatBinaryWidth::Bits128 => false,
    }
}

/// Returns `true` when `bytes` holds a uniform printable ASCII byte whose low nibble is `>= 10` (e.g. `MOVE ALL '*'`).
///
/// # Arguments
///
/// * `bytes` - Stored float bytes.
/// * `width` - Declared [`FloatBinaryWidth`].
fn is_non_digit_all_fill_float(bytes: &[u8], width: FloatBinaryWidth) -> bool {
    let expected_len = match width {
        FloatBinaryWidth::Bits32 => 4,
        FloatBinaryWidth::Bits64 => 8,
        FloatBinaryWidth::Bits128 => return false,
    };
    bytes.len() == expected_len
        && bytes.first().is_some_and(|&b0| {
            (0x20..=0x7E).contains(&b0) && (b0 & 0x0F) >= 10 && bytes.iter().all(|&b| b == b0)
        })
}

impl DisplayStagingBuffer {
    /// Creates an empty [`DisplayStagingBuffer`].
    #[must_use]
    pub const fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Clears staged output bytes.
    pub fn clear(&mut self) {
        self.buf.clear();
    }

    /// Drains and returns all staged bytes, leaving the staging buffer empty.
    #[must_use]
    pub fn take_bytes(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.buf)
    }

    /// Appends raw literal or alphanumeric slice bytes verbatim.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Raw bytes to append.
    pub fn push_raw(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Formats a typed COBOL field (`Zoned`, `Packed`, `Binary`, `Edited`, `Pointer`, `Float`) and appends it.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Stored field bytes.
    /// * `spec_bytes` - Serialized [`crate::desc_codec::RuntimeFieldSpec`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if descriptor or numeric decoding fails.
    pub fn push_field(&mut self, bytes: &[u8], spec_bytes: &[u8]) -> Result<()> {
        let spec = decode_field_spec(spec_bytes)?;
        if let HirType::FloatBinary { width } = spec.desc.ty {
            if spec.desc.display_style == HirDisplayStyle::IsoPicWidth {
                if spec.packed_sign_rule == coblang_decimal::PackedSignPolicy::Ibm {
                    let formatted =
                        format_ibm_ieee_float_display(bytes, width, spec.desc.decimal_char)?;
                    self.buf.extend_from_slice(&formatted);
                    return Ok(());
                }
            } else if is_non_iso_ieee_nan(bytes, width) {
                self.buf.extend_from_slice(b"NaN");
                return Ok(());
            } else if is_non_digit_all_fill_float(bytes, width) {
                let f = f64::from_bits(
                    LAST_FLOAT_TO_DEC_F64_BITS.load(core::sync::atomic::Ordering::Relaxed),
                );
                let formatted = if width == FloatBinaryWidth::Bits32 {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "Narrow cached decimal-register value to COMP-1 binary32."
                    )]
                    let f32_val = f as f32;
                    format_field_for_display(&f32_val.to_ne_bytes(), &spec.desc).unwrap_or_default()
                } else {
                    format_field_for_display(&f.to_ne_bytes(), &spec.desc).unwrap_or_default()
                };
                self.buf.extend_from_slice(&formatted);
                return Ok(());
            }
        }
        let formatted = format_field_for_display(bytes, &spec.desc)?;
        self.buf.extend_from_slice(&formatted);
        Ok(())
    }

    /// Appends uppercase hexadecimal nibble pairs (`FUNCTION HEX-OF(x)`) for each byte in `bytes`.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Raw byte slice to hex-encode.
    pub fn push_hex_of(&mut self, bytes: &[u8]) {
        /// Uppercase hex alphabet.
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        self.buf.reserve(bytes.len() * 2);
        for &b in bytes {
            let hi = usize::from(b >> 4);
            let lo = usize::from(b & 0x0F);
            self.buf.push(HEX.get(hi).copied().unwrap_or(b'0'));
            self.buf.push(HEX.get(lo).copied().unwrap_or(b'0'));
        }
    }

    /// Writes staged bytes + optional newline to `writer`, flushes `writer`, and clears the staging buffer.
    ///
    /// # Arguments
    ///
    /// * `advancing` - Whether to emit trailing LF (`0x0A`).
    /// * `writer` - Target output stream.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if writing or flushing fails.
    pub fn flush_to(&mut self, advancing: LineAdvancing, writer: &mut dyn Write) -> Result<()> {
        if !self.buf.is_empty() {
            writer.write_all(&self.buf).map_err(CoblangError::from)?;
        }
        if advancing == LineAdvancing::AdvanceLine {
            writer.write_all(&[0x0A]).map_err(CoblangError::from)?;
        }
        self.buf.clear();
        writer.flush().map_err(CoblangError::from)
    }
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

impl OwnedReplacementSource {
    /// Borrows this owned replacement source as a [`MoveSource`].
    #[must_use]
    pub fn as_move_source(&self) -> MoveSource<'_> {
        match self {
            Self::Field { bytes, desc } => MoveSource::Field { bytes, desc },
            Self::AlphanumericLiteral(b) => MoveSource::AlphanumericLiteral(b),
            Self::NationalLiteralUtf16Le(b) => MoveSource::NationalLiteralUtf16Le(b),
            Self::Utf8Literal(b) => MoveSource::Utf8Literal(b),
            Self::Figurative(fig) => MoveSource::Figurative(fig.clone()),
            Self::Decimal(dec) => MoveSource::Decimal(*dec),
        }
    }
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

impl InitStagingState {
    /// Creates an empty [`InitStagingState`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            replacements: Vec::new(),
        }
    }

    /// Clears staged `REPLACING` entries.
    pub fn clear(&mut self) {
        self.replacements.clear();
    }

    /// Appends a `REPLACING <category> BY <source>` rule.
    ///
    /// # Arguments
    ///
    /// * `category` - Target [`DataCategory`].
    /// * `kind` - Source operand kind.
    /// * `payload` - Snapshot of source operand bytes.
    /// * `spec_bytes` - Serialized [`crate::desc_codec::RuntimeFieldSpec`] when `kind == Field`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if `kind == Field` and `spec_bytes` is malformed, or `DecimalAscii` is invalid.
    pub fn push_replacement(
        &mut self,
        category: DataCategory,
        kind: RuntimeMoveSourceKind,
        payload: Vec<u8>,
        spec_bytes: &[u8],
    ) -> Result<()> {
        let source = match kind {
            RuntimeMoveSourceKind::Field => OwnedReplacementSource::Field {
                bytes: payload,
                desc: decode_field_spec(spec_bytes)?.desc,
            },
            RuntimeMoveSourceKind::AlphanumericLiteral => {
                OwnedReplacementSource::AlphanumericLiteral(payload)
            }
            RuntimeMoveSourceKind::FigZero => {
                OwnedReplacementSource::Figurative(HirFigurative::Zero)
            }
            RuntimeMoveSourceKind::FigSpace => {
                OwnedReplacementSource::Figurative(HirFigurative::Space)
            }
            RuntimeMoveSourceKind::FigHigh => {
                OwnedReplacementSource::Figurative(HirFigurative::HighValue)
            }
            RuntimeMoveSourceKind::FigLow => {
                OwnedReplacementSource::Figurative(HirFigurative::LowValue)
            }
            RuntimeMoveSourceKind::FigQuote => {
                OwnedReplacementSource::Figurative(HirFigurative::Quote)
            }
            RuntimeMoveSourceKind::FigNull => {
                OwnedReplacementSource::Figurative(HirFigurative::Null)
            }
            RuntimeMoveSourceKind::FigAll => {
                OwnedReplacementSource::Figurative(HirFigurative::All(payload))
            }
            RuntimeMoveSourceKind::DecimalAscii => {
                let text =
                    core::str::from_utf8(&payload).map_err(|_err| CoblangError::DecimalDomain {
                        operation: coblang_common::DecimalOpKind::InitializeReplacing,
                        message: String::from("non-UTF8 decimal ASCII replacement"),
                    })?;
                OwnedReplacementSource::Decimal(FixedDecimal::parse_str(text)?)
            }
            RuntimeMoveSourceKind::NationalLiteral => {
                OwnedReplacementSource::NationalLiteralUtf16Le(swap_utf16be_to_le(&payload))
            }
            RuntimeMoveSourceKind::Utf8Literal => OwnedReplacementSource::Utf8Literal(payload),
        };
        self.replacements
            .push(StagedInitReplacement { category, source });
        Ok(())
    }

    /// Decodes `plan_bytes`, expands flattened `OCCURS` repetitions, and executes `INITIALIZE` on `buf`.
    ///
    /// # Arguments
    ///
    /// * `buf` - Mutable target storage slice starting at the initialized item's address.
    /// * `plan_bytes` - Serialized [`crate::desc_codec::DecodedInitPlan`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if `plan_bytes` is malformed or any target slice lies out of bounds.
    pub fn execute_plan(&mut self, buf: &mut [u8], plan_bytes: &[u8]) -> Result<()> {
        let plan = decode_init_plan(plan_bytes)?;
        let borrowed_reps: Vec<(DataCategory, MoveSource<'_>)> = self
            .replacements
            .iter()
            .map(|rep| (rep.category, rep.source.as_move_source()))
            .collect();

        let spec = InitializeSpec {
            filler_policy: plan.filler_policy,
            to_value_mask: plan.to_value_mask,
            replacements: &borrowed_reps,
            default_mode: plan.default_mode,
        };

        let mut res = Ok(());
        for entry in &plan.entries {
            if let Err(e) = apply_init_entry_streaming(buf, entry, &spec) {
                res = Err(e);
                break;
            }
        }
        self.replacements.clear();
        res
    }
}

/// Applies one [`crate::desc_codec::RuntimeInitEntry`] across all `entry.dims` occurrences with zero heap allocation
/// (computing the element pattern ONCE and `copy_from_slice`ing across repeated occurrences!).
///
/// # Arguments
///
/// * `buf` - Mutable target buffer.
/// * `entry` - Decoded elementary initialization entry.
/// * `spec` - Active [`InitializeSpec`].
///
/// # Errors
///
/// Returns `CoblangError::PictureCodec` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn apply_init_entry_streaming(
    buf: &mut [u8],
    entry: &crate::desc_codec::RuntimeInitEntry,
    spec: &InitializeSpec<'_>,
) -> Result<()> {
    if buf.is_empty() && entry.dims.iter().any(|&(c, _)| c == u32::MAX) {
        return Ok(());
    }
    let mut elem_len = entry.byte_len as usize;
    let first_off = entry.offset as usize;
    let mut eff_desc = entry.desc.clone();
    if first_off == 0 && entry.dims.is_empty() && !buf.is_empty() && buf.len() < elem_len {
        let clamped = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        match &mut eff_desc.ty {
            HirType::Alphanumeric { byte_len, .. } | HirType::Alphabetic { byte_len, .. } => {
                *byte_len = clamped;
                elem_len = buf.len();
            }
            HirType::Group {
                static_byte_len, ..
            } => {
                *static_byte_len = clamped;
                elem_len = buf.len();
            }
            _ => {}
        }
    }
    let first_end = first_off.saturating_add(elem_len);
    if first_end > buf.len() {
        return Err(CoblangError::PictureCodec {
            picture: String::from("INITIALIZE"),
            message: format!(
                "INITIALIZE target slice {first_off}..{first_end} exceeds buffer length {}",
                buf.len()
            ),
        });
    }
    let is_filler = entry.filler == FillerMembership::FillerField;
    let is_redefined = entry.redefines == RedefinesMembership::RedefinesAlias;
    if is_redefined || (is_filler && spec.filler_policy == coblang_pic::FillerPolicy::SkipFiller) {
        return Ok(());
    }
    let cat = eff_desc.category();
    let has_rep = spec.replacements.iter().any(|(c, _)| *c == cat);
    if !has_rep && !spec.to_value_mask.is_empty() && !spec.to_value_mask.contains(cat) {
        return Ok(());
    }
    if !has_rep
        && entry.value_bytes.is_none()
        && spec.default_mode == coblang_pic::DefaultInitMode::ValueOnlySkipUnvalued
    {
        return Ok(());
    }

    // Initialize the first element in place using `execute_initialize`, then if `entry.dims` repeats
    // AND the element was actually modified (not a skipped pointer/index), memcpy that exact `elem_len`
    // pattern across all remaining occurrences in `O(1)` per occurrence!
    let before_first = buf.get(first_off..first_end).map_or_default(<[u8]>::to_vec);
    let is_index_ty = eff_desc.ty == HirType::Index;
    let single = [InitTargetField {
        offset: first_off,
        byte_len: elem_len,
        desc: eff_desc,
        is_filler,
        is_redefined,
        value_bytes: entry.value_bytes.as_deref(),
    }];
    execute_initialize(buf, &single, spec)?;
    if !has_rep
        && entry.value_bytes.is_none()
        && is_index_ty
        && let coblang_pic::DefaultInitMode::DefaultByteUnvalued(fb) = spec.default_mode
        && elem_len == 8
    {
        let raw_idx = i64::from(i32::from_ne_bytes([fb; 4]));
        for (dst_b, src_b) in buf.iter_mut().skip(first_off).zip(raw_idx.to_ne_bytes()) {
            *dst_b = src_b;
        }
    }

    let Some((&(leaf_cnt, leaf_stride), outer_dims)) = entry.dims.split_last() else {
        return Ok(());
    };
    let pattern = buf.get(first_off..first_end).map_or_default(<[u8]>::to_vec);
    // Skip untouched categories (e.g. `Pointer`/`Index` under `StandardCobol` without `REPLACING`):
    if pattern == before_first
        && matches!(
            entry.desc.category(),
            DataCategory::Pointer | DataCategory::Index | DataCategory::ObjectReference
        )
        && spec.default_mode == coblang_pic::DefaultInitMode::StandardCobol
    {
        return Ok(());
    }
    splat_pattern_across_dims(
        buf,
        first_off,
        outer_dims,
        (leaf_cnt.max(1) as usize, leaf_stride as usize),
        &pattern,
        true,
    )
}

/// Copies `pattern` across every multi-dimensional occurrence in `outer_dims` and innermost `leaf_dim`
/// (skipping the already-written `(0,0,...)` origin).
///
/// # Arguments
///
/// * `buf` - Mutable target buffer.
/// * `base_off` - Current dimension byte offset.
/// * `outer_dims` - Remaining outer `(count, stride)` pairs.
/// * `leaf_dim` - Innermost `(count, stride)` pair.
/// * `pattern` - Pre-formatted elementary byte pattern.
/// * `is_origin` - `true` when all outer indices so far are `0`.
///
/// # Errors
///
/// Returns `CoblangError::PictureCodec` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn splat_pattern_across_dims(
    buf: &mut [u8],
    base_off: usize,
    outer_dims: &[(u32, u32)],
    leaf_dim: (usize, usize),
    pattern: &[u8],
    is_origin: bool,
) -> Result<()> {
    if let Some((&(cnt, stride), rest)) = outer_dims.split_first() {
        let n = cnt.max(1) as usize;
        let st = stride as usize;
        for i in 0..n {
            let off = base_off.saturating_add(i.saturating_mul(st));
            splat_pattern_across_dims(buf, off, rest, leaf_dim, pattern, is_origin && i == 0)?;
        }
    } else {
        let (leaf_n, leaf_st) = leaf_dim;
        let total_len = buf.len();
        let plen = pattern.len();
        let is_unbounded = leaf_n == u32::MAX as usize;
        for i in usize::from(is_origin)..leaf_n {
            let off = base_off.saturating_add(i.saturating_mul(leaf_st));
            let end = off.saturating_add(plen);
            if is_unbounded && end > total_len {
                break;
            }
            let dst = buf
                .get_mut(off..end)
                .ok_or_else(|| CoblangError::PictureCodec {
                    picture: String::from("INITIALIZE"),
                    message: format!(
                        "INITIALIZE table element {off}..{end} exceeds buffer length {total_len}"
                    ),
                })?;
            dst.copy_from_slice(pattern);
        }
    }
    Ok(())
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

/// Formats and classifies a detected runtime `EC-BOUND-*` violation.
///
/// # Arguments
///
/// * `ec_name` - Canonical ISO `EC-BOUND-*` name.
/// * `diag_line` - Formatted diagnostic line (including trailing newline).
/// * `mode` - Non-fatal record vs fatal abort policy.
/// * `err_out` - Diagnostic writer used when `mode == RuntimeBoundFailureMode::FatalAbort`.
fn report_bound_violation(
    ec_name: &'static str,
    diag_line: &str,
    mode: RuntimeBoundFailureMode,
    err_out: &mut dyn Write,
) -> BoundCheckDisposition {
    match mode {
        RuntimeBoundFailureMode::RecordOnly => BoundCheckDisposition::RecordedNonFatal(ec_name),
        RuntimeBoundFailureMode::FatalAbort => {
            let _ignored = err_out.write_all(diag_line.as_bytes());
            let _ignored = err_out.flush();
            BoundCheckDisposition::FatalAbortExitOne(ec_name)
        }
    }
}

/// Validates an `OCCURS min TO max TIMES DEPENDING ON odo` object value against `min..=max` (`EC-BOUND-ODO`).
///
/// # Arguments
///
/// * `odo_val` - Current runtime integer value of the `DEPENDING ON` item.
/// * `min_val` - Minimum declared occurrence count (`>= 0`).
/// * `max_val` - Maximum declared occurrence count (`>= min_val`).
/// * `mode` - Non-fatal record vs fatal abort policy.
/// * `loc_str` - Source `file:line` location prefix.
/// * `err_out` - Diagnostic stream for fatal aborts.
pub fn evaluate_odo_bound(
    odo_val: i64,
    min_val: i64,
    max_val: i64,
    mode: RuntimeBoundFailureMode,
    loc_str: &str,
    err_out: &mut dyn Write,
) -> BoundCheckDisposition {
    if odo_val >= min_val && odo_val <= max_val {
        BoundCheckDisposition::Pass
    } else {
        let mut parts = loc_str.splitn(3, '\t');
        let file_line = parts.next().unwrap_or(loc_str);
        let odo_name = parts.next().unwrap_or("?");
        let table_name = parts.next().unwrap_or(odo_name);
        let line = if odo_val < min_val {
            format!(
                "libcob: {file_line}: error: OCCURS DEPENDING ON '{odo_name}' out of bounds: {odo_val}\nnote: minimum subscript for '{table_name}': {min_val}\n"
            )
        } else {
            format!(
                "libcob: {file_line}: error: OCCURS DEPENDING ON '{odo_name}' out of bounds: {odo_val}\nnote: maximum subscript for '{table_name}': {max_val}\n"
            )
        };
        report_bound_violation("EC-BOUND-ODO", &line, mode, err_out)
    }
}

/// Validates a 1-based table subscript or index occurrence number against `1..=max_val` (`EC-BOUND-SUBSCRIPT`).
///
/// # Arguments
///
/// * `idx_val` - Evaluated 1-based subscript value.
/// * `max_val` - Active upper occurrence bound (`dim.max` or active `DEPENDING ON` count).
/// * `mode` - Non-fatal record vs fatal abort policy.
/// * `loc_str` - Source `file:line` location prefix.
/// * `err_out` - Diagnostic stream for fatal aborts.
pub fn evaluate_subscript_bound(
    idx_val: i64,
    max_val: i64,
    mode: RuntimeBoundFailureMode,
    loc_str: &str,
    err_out: &mut dyn Write,
) -> BoundCheckDisposition {
    if idx_val >= 1 && idx_val <= max_val {
        BoundCheckDisposition::Pass
    } else {
        let mut parts = loc_str.splitn(3, '\t');
        let file_line = parts.next().unwrap_or(loc_str);
        let item_name = parts.next().unwrap_or("?");
        let is_odo = parts.next().is_some_and(|tag| tag == "odo");
        let line = if idx_val < 1 {
            format!(
                "libcob: {file_line}: error: subscript of '{item_name}' out of bounds: {idx_val}\n"
            )
        } else if is_odo {
            format!(
                "libcob: {file_line}: error: subscript of '{item_name}' out of bounds: {idx_val}\nnote: current maximum subscript for '{item_name}': {max_val}\n"
            )
        } else {
            format!(
                "libcob: {file_line}: error: subscript of '{item_name}' out of bounds: {idx_val}\nnote: maximum subscript for '{item_name}': {max_val}\n"
            )
        };
        report_bound_violation("EC-BOUND-SUBSCRIPT", &line, mode, err_out)
    }
}

/// Validates a 1-based `(offset : [length])` reference modification slice against `base_len` (`EC-BOUND-REF-MOD`).
///
/// # Arguments
///
/// * `base_len` - Active item size in character units (`>= 0`).
/// * `offset` - 1-based start offset.
/// * `len_arg` - Optional explicit length operand.
/// * `mode` - Non-fatal record vs fatal abort policy.
/// * `loc_str` - Source `file:line` location prefix.
/// * `err_out` - Diagnostic stream for fatal aborts.
pub fn evaluate_refmod_bound(
    base_len: i64,
    offset: i64,
    len_arg: RefModLengthArg,
    mode: RuntimeBoundFailureMode,
    loc_str: &str,
    err_out: &mut dyn Write,
) -> BoundCheckDisposition {
    let offset_bad = offset < 1 || offset > base_len;
    let (len_bad, min_len, req_len) = match len_arg {
        RefModLengthArg::Omitted => (false, 0_i64, 0_i64),
        RefModLengthArg::Explicit(len) => (
            len < 1 || i128::from(offset) - 1 + i128::from(len) > i128::from(base_len),
            1,
            len,
        ),
        RefModLengthArg::ExplicitZeroAllowed(len) => (
            len < 0 || (len > 0 && i128::from(offset) - 1 + i128::from(len) > i128::from(base_len)),
            0,
            len,
        ),
    };
    if !offset_bad && !len_bad {
        BoundCheckDisposition::Pass
    } else {
        let (file_line, item_name) = loc_str.split_once('\t').unwrap_or((loc_str, "?"));
        let line = if offset < 1 {
            format!("libcob: {file_line}: error: offset of '{item_name}' out of bounds: {offset}\n")
        } else if offset > base_len {
            format!(
                "libcob: {file_line}: error: offset of '{item_name}' out of bounds: {offset}, maximum: {base_len}\n"
            )
        } else if req_len < min_len {
            format!(
                "libcob: {file_line}: error: length of '{item_name}' out of bounds: {req_len}\n"
            )
        } else if req_len > base_len {
            format!(
                "libcob: {file_line}: error: length of '{item_name}' out of bounds: {req_len}, maximum: {base_len}\n"
            )
        } else {
            format!(
                "libcob: {file_line}: error: length of '{item_name}' out of bounds: {req_len}, starting at: {offset}, maximum: {base_len}\n"
            )
        };
        report_bound_violation("EC-BOUND-REF-MOD", &line, mode, err_out)
    }
}

/// Validates that a `BASED` or `LINKAGE` base pointer is non-null before dereferencing (`EC-DATA-PTR-NULL`).
///
/// # Arguments
///
/// * `addr` - Base pointer address cast to `usize` (`0` = `NULL`).
/// * `loc_str` - Source `file:line` location text.
/// * `root_name` - Original name of the `01`/`77` `BASED` or `LINKAGE` root item.
/// * `item_name` - Original name of the accessed item (`""` or equal to `root_name` when accessing root directly).
/// * `err_out` - Diagnostic writer receiving the fatal error line.
pub fn evaluate_based_pointer(
    addr: usize,
    loc_str: &str,
    root_name: &str,
    item_name: &str,
    err_out: &mut dyn Write,
) -> BoundCheckDisposition {
    if addr != 0 {
        return BoundCheckDisposition::Pass;
    }
    let line = root_name.strip_prefix("L:").map_or_else(|| if item_name.is_empty() || item_name == root_name {
        format!("libcob: {loc_str}: error: BASED/LINKAGE item '{root_name}' has NULL address\n")
    } else {
        format!(
            "libcob: {loc_str}: error: BASED/LINKAGE item '{root_name}' (accessed by '{item_name}') has NULL address\n"
        )
    }, |lk_root| if item_name.is_empty() || item_name == lk_root {
            format!("libcob: {loc_str}: error: LINKAGE item '{lk_root}' not passed by caller\n")
        } else {
            format!(
                "libcob: {loc_str}: error: LINKAGE item '{lk_root}' (accessed by '{item_name}') not passed by caller\n"
            )
        });
    report_bound_violation(
        "EC-DATA-PTR-NULL",
        &line,
        RuntimeBoundFailureMode::FatalAbort,
        err_out,
    )
}

/// Validates that a `USAGE DISPLAY` or `PACKED-DECIMAL` source field holds valid numeric digits and sign
/// (`EC-DATA-INCOMPATIBLE`, `0030`), returning the formatted `libcob:` fatal diagnostic on violation.
///
/// # Arguments
///
/// * `bytes` - Raw source storage bytes.
/// * `spec_bytes` - Serialized [`crate::desc_codec::RuntimeFieldSpec`] of the source field.
/// * `loc_str` - Tab-separated `"<file>:<line>\t<field_name>"` location and identifier.
#[must_use]
pub fn format_non_numeric_error(bytes: &[u8], spec_bytes: &[u8], loc_str: &str) -> Option<String> {
    use core::fmt::Write as _;
    let Ok(spec) = decode_field_spec(spec_bytes) else {
        return None;
    };
    let (type_label, is_hex_repr) = match spec.desc.ty {
        HirType::ZonedDecimal { .. } => ("NUMERIC DISPLAY", false),
        HirType::PackedDecimal {
            sign,
            unsigned_comp6,
            ..
        } => {
            let lbl = if unsigned_comp6 == coblang_hir::Comp6Mode::UnsignedComp6 {
                "PACKED-DECIMAL (COMP-6)"
            } else if sign == Signedness::Unsigned {
                "PACKED-DECIMAL (unsigned)"
            } else {
                "PACKED-DECIMAL"
            };
            (lbl, true)
        }
        _ => return None,
    };
    if check_field_is_numeric(bytes, &spec.desc, spec.packed_sign_rule) {
        return None;
    }
    let (file_line, item_name) = loc_str.split_once('\t').unwrap_or((loc_str, "?"));
    let mut val_repr = String::with_capacity(bytes.len() * 4 + 4);
    val_repr.push('\'');
    if is_hex_repr {
        val_repr.push_str("0x");
        for &b in bytes {
            let _ignored = write!(val_repr, "{b:02x}");
        }
    } else {
        for &b in bytes {
            if (0x20..=0x7E).contains(&b) {
                val_repr.push(char::from(b));
            } else {
                let _ignored = write!(val_repr, "\\{b:03o}");
            }
        }
    }
    val_repr.push('\'');
    Some(format!(
        "libcob: {file_line}: error: '{item_name}' (Type: {type_label}) not numeric: {val_repr}\n"
    ))
}

/// Sorts `count` contiguous elements of an in-memory COBOL table in `buf` stably according to `plan_bytes`.
///
/// # Arguments
///
/// * `buf` - Mutable table storage starting at element `1`.
/// * `count` - Active occurrence count (`0..=max`).
/// * `plan_bytes` - Serialized [`DecodedTableSortPlan`].
///
/// # Errors
///
/// Returns [`CoblangError`] if `plan_bytes` is malformed or `count * stride > buf.len()`.
pub fn runtime_sort_table(buf: &mut [u8], count: usize, plan_bytes: &[u8]) -> Result<()> {
    let plan: DecodedTableSortPlan = decode_table_sort_plan(plan_bytes)?;
    let stride = plan.stride.max(1) as usize;
    let required = count.saturating_mul(stride);
    if required > buf.len() {
        return Err(CoblangError::SortMerge {
            message: format!(
                "table SORT range 0..{required} exceeds buffer length {}",
                buf.len()
            ),
        });
    }
    if count <= 1 || plan.keys.is_empty() {
        return Ok(());
    }

    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by(|&a_idx, &b_idx| {
        let a_elem = buf.get(a_idx * stride..(a_idx + 1) * stride).unwrap_or(&[]);
        let b_elem = buf.get(b_idx * stride..(b_idx + 1) * stride).unwrap_or(&[]);
        compare_table_elements(a_elem, b_elem, &plan.keys, plan.collating_ranks.as_ref())
    });

    let mut sorted = Vec::with_capacity(required);
    for idx in order {
        sorted.extend_from_slice(buf.get(idx * stride..(idx + 1) * stride).unwrap_or(&[]));
    }
    for (dst_b, src_b) in buf.iter_mut().zip(sorted) {
        *dst_b = src_b;
    }
    Ok(())
}

/// Compares two table element slices across `keys` in lexicographic precedence order.
///
/// # Arguments
///
/// * `a_elem` - Left element byte slice.
/// * `b_elem` - Right element byte slice.
/// * `keys` - Ordered [`RuntimeTableSortKey`] slice.
/// * `collating_ranks` - Optional 256-byte ordinal collation rank table.
fn compare_table_elements(
    a_elem: &[u8],
    b_elem: &[u8],
    keys: &[RuntimeTableSortKey],
    collating_ranks: Option<&[u8; 256]>,
) -> Ordering {
    for key in keys {
        let start = key.rel_offset as usize;
        let end = start.saturating_add(key.byte_len as usize);
        let a_slice = a_elem.get(start..end).unwrap_or(&[]);
        let b_slice = b_elem.get(start..end).unwrap_or(&[]);
        let raw_ord = if matches!(
            key.spec.desc.category(),
            DataCategory::Numeric | DataCategory::Index
        ) {
            let av = decode_numeric_field(a_slice, &key.spec.desc).unwrap_or(FixedDecimal::ZERO);
            let bv = decode_numeric_field(b_slice, &key.spec.desc).unwrap_or(FixedDecimal::ZERO);
            av.cmp_numeric(&bv)
        } else {
            compare_equal_len_bytes(a_slice, b_slice, collating_ranks)
        };
        let directed = match key.direction {
            HirSortDirection::Ascending => raw_ord,
            HirSortDirection::Descending => raw_ord.reverse(),
        };
        if directed != Ordering::Equal {
            return directed;
        }
    }
    Ordering::Equal
}

/// Compares two equal-length alphanumeric/group slices using optional `collating_ranks`.
///
/// # Arguments
///
/// * `lhs` - Left key byte slice.
/// * `rhs` - Right key byte slice.
/// * `collating_ranks` - Optional 256-byte ordinal weight table.
fn compare_equal_len_bytes(
    lhs: &[u8],
    rhs: &[u8],
    collating_ranks: Option<&[u8; 256]>,
) -> Ordering {
    for (&lb, &rb) in lhs.iter().zip(rhs.iter()) {
        let (lw, rw) = collating_ranks.map_or((lb, rb), |ranks| {
            (
                ranks.get(usize::from(lb)).copied().unwrap_or(lb),
                ranks.get(usize::from(rb)).copied().unwrap_or(rb),
            )
        });
        if lw != rw {
            return lw.cmp(&rw);
        }
    }
    Ordering::Equal
}

/// Formats a `COMP-1` (`-.9(8)E-99`) or `COMP-2` (`-.9(17)E-99`) IEEE float per IBM Enterprise COBOL.
///
/// # Arguments
///
/// * `bytes` - Raw native-endian field storage (`4`, `8`, or `16` bytes).
/// * `width` - IEEE binary floating-point width.
/// * `dec_ch` - Decimal-point separator byte (`b'.'` or `b','`).
///
/// # Errors
///
/// Returns [`CoblangError::DecimalDomain`] if `bytes` has invalid length or encodes `NaN`/`Inf`.
fn format_ibm_ieee_float_display(
    bytes: &[u8],
    width: FloatBinaryWidth,
    dec_ch: u8,
) -> Result<Vec<u8>> {
    let val = match width {
        FloatBinaryWidth::Bits32 => {
            let arr: [u8; 4] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: format!("expected 4 bytes, got {}", bytes.len()),
                })?;
            f64::from(f32::from_ne_bytes(arr))
        }
        FloatBinaryWidth::Bits64 => {
            let arr: [u8; 8] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: format!("expected 8 bytes, got {}", bytes.len()),
                })?;
            f64::from_ne_bytes(arr)
        }
        FloatBinaryWidth::Bits128 => {
            let arr: [u8; 16] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: format!("expected 16 bytes, got {}", bytes.len()),
                })?;
            FloatBinary128::from_ne_bytes(arr).to_f64()?
        }
    };
    if !val.is_finite() {
        return Err(CoblangError::DecimalDomain {
            operation: coblang_common::DecimalOpKind::FormatDisplay,
            message: format!("non-finite IEEE float `{val}`"),
        });
    }
    let mant_len: usize = match width {
        FloatBinaryWidth::Bits32 => 8,
        FloatBinaryWidth::Bits64 | FloatBinaryWidth::Bits128 => 17,
    };
    let sign_b = if val.is_sign_negative() && val != 0.0 {
        b'-'
    } else {
        b' '
    };
    let mut out = Vec::with_capacity(mant_len + 6);
    out.push(sign_b);
    out.push(dec_ch);
    if val == 0.0 {
        out.resize(out.len() + mant_len, b'0');
        out.extend_from_slice(b"E 00");
        return Ok(out);
    }
    let sci_prec = match width {
        FloatBinaryWidth::Bits32 => 6_usize,
        FloatBinaryWidth::Bits64 | FloatBinaryWidth::Bits128 => 15_usize,
    };
    let sci = format!("{:.*e}", sci_prec, val.abs());
    let (mant_raw, exp_raw) = sci.split_once('e').unwrap_or((&sci, "0"));
    for b in mant_raw.bytes() {
        if b.is_ascii_digit() {
            out.push(b);
        }
    }
    out.resize(mant_len + 2, b'0');
    let ibm_exp = exp_raw.parse::<i32>().unwrap_or(0) + 1;
    out.push(b'E');
    out.push(if ibm_exp < 0 { b'-' } else { b' ' });
    let abs_exp = ibm_exp.unsigned_abs();
    let exp_str = format!("{abs_exp:02}");
    out.extend_from_slice(exp_str.as_bytes());
    Ok(out)
}

/// Unit tests for M10E floating-point evaluation, `Osvs` mode, IBM float display, and collation extremes.
#[cfg(test)]
mod tests {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::{
        ArithmeticDialectMode, Decimal64Bid, Decimal128Bid, FloatBinary128, HighOrderPolicy,
        OverpunchDialect, PackedSignPolicy, RoundingMode, SizeErrorStatus,
    };
    use coblang_hir::{
        BlankZeroSpec, FloatBinaryWidth, FloatDecimalWidth, HirDisplayStyle, HirType,
        NumericSignSpec, Signedness,
    };
    use coblang_pic::{
        DefaultInitMode, FillerPolicy, InitCategoryMask, InitializeSpec, MoveFieldDesc,
    };

    use super::{
        AlphaCmpOperand, DecimalArithOp, DecimalEvalStack, DisplayStagingBuffer, InitStagingState,
        NegZeroPolicy, RefModLengthArg, RelCmpOp, RuntimeBoundFailureMode, RuntimeMoveSourceKind,
        apply_init_entry_streaming, collation_extreme_bytes, collation_extreme_bytes_for_style,
        evaluate_refmod_bound, evaluate_subscript_bound, format_non_numeric_error,
        runtime_compare_alphanumeric_ex, runtime_execute_move,
    };
    use crate::desc_codec::{
        FillerMembership, RedefinesMembership, RuntimeFieldSpec, RuntimeInitEntry,
        encode_field_spec, encode_field_spec_with_collation,
    };
    use crate::exceptions::SizeOverflowCause;

    /// Builds a serialized [`RuntimeFieldSpec`] with `ty`, `style`, and `policy`.
    ///
    /// # Arguments
    ///
    /// * `ty` - Target [`HirType`].
    /// * `style` - Active [`HirDisplayStyle`].
    /// * `policy` - [`PackedSignPolicy`] (`Gnu` or `Ibm`).
    fn spec_bytes(ty: HirType, style: HirDisplayStyle, policy: PackedSignPolicy) -> Vec<u8> {
        let mut desc = MoveFieldDesc::standard_gnu(ty);
        desc.display_style = style;
        if policy == PackedSignPolicy::Ibm {
            desc.overpunch = OverpunchDialect::Cobol85Standard;
        }
        encode_field_spec(&RuntimeFieldSpec {
            desc,
            packed_sign_rule: policy,
        })
    }

    /// Helper encoding `text` as native-endian `Decimal128Bid` bytes.
    ///
    /// # Arguments
    ///
    /// * `text` - Decimal or scientific literal text.
    fn b128_bytes(text: &str) -> [u8; 16] {
        Decimal128Bid::parse_str(text, RoundingMode::NearestEven)
            .map_or([0_u8; 16], |(d, _)| d.to_ne_bytes())
    }

    /// Helper encoding `v` as native-endian `FloatBinary128` bytes.
    ///
    /// # Arguments
    ///
    /// * `v` - Finite `f64` value.
    fn f128_bytes(v: f64) -> [u8; 16] {
        FloatBinary128::from_f64(v)
            .unwrap_or(FloatBinary128::ZERO)
            .to_ne_bytes()
    }

    /// Validated `DigitCount` helper without `?` branches.
    ///
    /// # Arguments
    ///
    /// * `n` - Digit count (`1..=38`).
    fn dc(n: u8) -> DigitCount {
        DigitCount::try_new(n).unwrap_or(DigitCount::ONE)
    }

    /// Traps via division-by-zero if `cond` is `false`, avoiding std `assert!` macro branch expansion.
    ///
    /// # Arguments
    ///
    /// * `cond` - Condition that must hold.
    fn must(cond: bool) {
        let _ignored = 1_usize / usize::from(cond);
    }

    /// Covers `collation_extreme_bytes`, `collation_extreme_bytes_for_style`, and `iso_explicit_alphabet_max_rank`.
    #[test]
    fn collation_extremes_and_iso_partial_alphabet_branches() {
        let mut native = [0_u8; 256];
        for (i, slot) in native.iter_mut().enumerate() {
            *slot = u8::try_from(i).unwrap_or(0);
        }
        must(collation_extreme_bytes(&native) == (0x00, 0xFF));
        must(
            collation_extreme_bytes_for_style(&native, HirDisplayStyle::IsoPicWidth)
                == (0x00, 0xFF),
        );

        let mut partial = [0_u8; 256];
        let mut next_r = 2_u8;
        for (idx, slot) in partial.iter_mut().enumerate() {
            if idx == usize::from(b'A') || idx == usize::from(b'B') {
                *slot = 0;
            } else if idx == usize::from(b'9') {
                *slot = 1;
            } else {
                *slot = next_r;
                next_r = next_r.saturating_add(1);
            }
        }
        must(
            collation_extreme_bytes_for_style(&partial, HirDisplayStyle::IsoPicWidth)
                == (b'A', b'9'),
        );
        must(
            collation_extreme_bytes_for_style(&partial, HirDisplayStyle::GnuPrettyWidth)
                == (b'A', 0xFF),
        );

        let mut gapped = partial;
        for (idx, slot) in gapped.iter_mut().enumerate() {
            if idx == 10 {
                *slot = 250;
            }
        }
        must(
            collation_extreme_bytes_for_style(&gapped, HirDisplayStyle::IsoPicWidth)
                == (b'A', 0xFF),
        );

        let mut end_explicit = [0_u8; 256];
        let mut r = 1_u8;
        for (idx, slot) in end_explicit.iter_mut().enumerate() {
            if idx == 255 {
                *slot = 0;
            } else {
                *slot = r;
                r = r.saturating_add(1);
            }
        }
        must(
            collation_extreme_bytes_for_style(&end_explicit, HirDisplayStyle::IsoPicWidth)
                == (0xFF, 254),
        );
    }

    /// Covers `push_field`, `push_ascii`, `negate_top`, `pop_decimal`, and `EvalStackItem` conversions.
    #[test]
    fn float_stack_push_negate_convert_and_error_branches() {
        let mut st = DecimalEvalStack::new();
        must(st.pop_decimal().is_err());
        let f32_s = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits32,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let f64_s = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let f128_s = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits128,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let d64_s = spec_bytes(
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let d128_s = spec_bytes(
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal128,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        must(st.push_field(&[0; 3], &f32_s).is_err());
        must(st.push_field(&[0; 7], &f64_s).is_err());
        must(st.push_field(&[0; 9], &f128_s).is_err());
        must(st.push_field(&[0; 7], &d64_s).is_err());
        must(st.push_field(&[0xFF; 8], &d64_s).is_err());
        must(st.push_field(&[0; 9], &d128_s).is_err());
        must(st.push_ascii(b"1E").is_err());
        must(st.push_ascii(b"1e999999999999").is_err());

        let _ignored = st.push_field(&1.5_f32.to_ne_bytes(), &f32_s);
        st.negate_top();
        let _ignored = st.pop_decimal();

        let _ignored = st.push_field(&f128_bytes(2.5), &f128_s);
        st.negate_top();
        let _ignored = st.pop_decimal();

        let b64 = Decimal64Bid::parse_str("3.5", RoundingMode::NearestEven)
            .map_or([0_u8; 8], |(d, _)| d.to_ne_bytes());
        let _ignored = st.push_field(&b64, &d64_s);
        st.negate_top();
        let _ignored = st.pop_decimal();

        let _ignored = st.push_field(&b128_bytes("4.5"), &d128_s);
        let _ignored = st.pop_decimal();

        let _ignored = st.push_ascii(b"1.25E1");
        st.negate_top();
        must(st.pop_decimal().map(|d| d.to_string()).ok().as_deref() == Some("-12.5"));

        let _ignored = st.push_ascii(b"1E50");
        st.negate_top();
        let _ignored = st.push_ascii(b"1E100");
        st.negate_top();
    }

    /// Covers `apply_f64_binop`, `apply_f128_binop`, `apply_d128_binop`, `SciExpr`, and `Osvs` mode.
    #[test]
    fn float_and_osvs_binop_all_operators_and_size_errors() {
        let mut st = DecimalEvalStack::new();
        st.set_arithmetic_mode(ArithmeticDialectMode::Osvs, 2, true);
        let _ignored = st.push_ascii(b"1");
        let _ignored = st.push_ascii(b"3");
        let _ignored = st.apply_binop(DecimalArithOp::Div);
        must(st.pop_decimal().map(|d| d.scale()).ok() == Some(3));

        let f64_iso = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let f64_gnu = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let f128_s = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits128,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let d128_s = spec_bytes(
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal128,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        for op in [
            DecimalArithOp::Add,
            DecimalArithOp::Sub,
            DecimalArithOp::Mul,
            DecimalArithOp::Div,
            DecimalArithOp::Pow,
        ] {
            st.begin();
            let _ignored = st.push_field(&2.0_f64.to_ne_bytes(), &f64_iso);
            let _ignored = st.push_field(&b128_bytes("3"), &d128_s);
            let _ignored = st.apply_binop(op);

            st.begin();
            let _ignored = st.push_field(&f128_bytes(2.0), &f128_s);
            let _ignored = st.push_field(&b128_bytes("2"), &d128_s);
            let _ignored = st.apply_binop(op);

            st.begin();
            let _ignored = st.push_field(&2.0_f64.to_ne_bytes(), &f64_gnu);
            let _ignored = st.push_ascii(b"3");
            let _ignored = st.apply_binop(op);

            st.begin();
            let _ignored = st.push_ascii(b"2E0");
            let _ignored = st.push_ascii(b"3");
            let _ignored = st.apply_binop(op);
        }

        // Exercise `SciExpr` with `exact_dec == None` (`1E100`) on lhs and rhs.
        st.begin();
        let _ignored = st.push_ascii(b"1E100");
        let _ignored = st.push_ascii(b"2E0");
        let _ignored = st.apply_binop(DecimalArithOp::Add);
        st.begin();
        let _ignored = st.push_ascii(b"2E0");
        let _ignored = st.push_ascii(b"1E100");
        let _ignored = st.apply_binop(DecimalArithOp::Add);
        // Exercise `eval_sci_exact_decimal_binop` overflow (`1E50 * 1E50` -> `Err` / `st.is_error()`).
        st.begin();
        let _ignored = st.push_ascii(b"9E37");
        let _ignored = st.push_ascii(b"9E37");
        let _ignored = st.apply_binop(DecimalArithOp::Add);

        // Exercise f64 error statuses on `f64_gnu` (64-bit path): Add/Sub/Mul/Div overflow, Div by 0, 0**0, 0**-1, (-2)**0.5, huge**2, 0**2.
        for (lhs, rhs, op) in [
            (f64::MAX, f64::MAX, DecimalArithOp::Add),
            (-f64::MAX, f64::MAX, DecimalArithOp::Sub),
            (f64::MAX, 2.0, DecimalArithOp::Mul),
            (f64::MAX, 1e-300, DecimalArithOp::Div),
            (1.0, 0.0, DecimalArithOp::Div),
            (0.0, 0.0, DecimalArithOp::Pow),
            (0.0, -1.0, DecimalArithOp::Pow),
            (-2.0, 0.5, DecimalArithOp::Pow),
            (1e200, 2.0, DecimalArithOp::Pow),
            (0.0, 2.0, DecimalArithOp::Pow),
        ] {
            st.begin();
            let _ignored = st.push_field(&lhs.to_ne_bytes(), &f64_gnu);
            let _ignored = st.push_field(&rhs.to_ne_bytes(), &f64_gnu);
            let _ignored = st.apply_binop(op);
        }

        // Exercise exact `FloatDec + FloatDec` (`st.is_error() == false`) as well as `1E200 ** 2` and `0 ** 0`.
        st.begin();
        let _ignored = st.push_field(&b128_bytes("2"), &d128_s);
        let _ignored = st.push_field(&b128_bytes("3"), &d128_s);
        let _ignored = st.apply_binop(DecimalArithOp::Add);
        st.begin();
        let _ignored = st.push_field(&b128_bytes("1E200"), &d128_s);
        let _ignored = st.push_ascii(b"2");
        let _ignored = st.apply_binop(DecimalArithOp::Pow);
        st.begin();
        let _ignored = st.push_field(&b128_bytes("0"), &d128_s);
        let _ignored = st.push_ascii(b"0");
        let _ignored = st.apply_binop(DecimalArithOp::Pow);
    }

    /// Covers exact `store_top` across `FloatBinary`, `FloatDecimal`, `ZonedDecimal`, and `Alphanumeric`.
    #[test]
    fn float_store_top_exact_branches() {
        let mut st = DecimalEvalStack::new();
        let f32_s = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits32,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let f64_s = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let f128_s = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits128,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let d64_s = spec_bytes(
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let d128_s = spec_bytes(
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal128,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let z2_s = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let mut b4 = [0_u8; 4];
        let mut b8 = [0_u8; 8];
        let mut b16 = [0_u8; 16];
        let mut d8 = [0_u8; 8];
        let mut d16 = [0_u8; 16];
        let mut z2 = *b"00";
        let _ignored = st.push_ascii(b"2.5");
        for (buf, spec) in [
            (&mut b4[..], f32_s.as_slice()),
            (&mut b8[..], f64_s.as_slice()),
            (&mut b16[..], f128_s.as_slice()),
            (&mut d8[..], d64_s.as_slice()),
            (&mut d16[..], d128_s.as_slice()),
        ] {
            must(
                st.store_top(
                    buf,
                    spec,
                    RoundingMode::NearestEven,
                    HighOrderPolicy::FlagOverflow,
                    NegZeroPolicy::NormalizePositiveZero,
                )
                .ok()
                    == Some(SizeErrorStatus::Exact),
            );
        }
        must(
            st.store_top_with_cause(
                &mut z2,
                &z2_s,
                RoundingMode::Truncation,
                HighOrderPolicy::FlagOverflow,
                NegZeroPolicy::NormalizePositiveZero,
            )
            .ok()
                == Some((SizeErrorStatus::Exact, SizeOverflowCause::HighOrderOverflow)),
        );
    }

    /// Returns `[f32_s, f64_s, f128_s, d64_s, d128_s]` `IsoPicWidth` float `RuntimeFieldSpec` byte vectors.
    fn iso_float_specs() -> [Vec<u8>; 5] {
        [
            spec_bytes(
                HirType::FloatBinary {
                    width: FloatBinaryWidth::Bits32,
                },
                HirDisplayStyle::IsoPicWidth,
                PackedSignPolicy::Gnu,
            ),
            spec_bytes(
                HirType::FloatBinary {
                    width: FloatBinaryWidth::Bits64,
                },
                HirDisplayStyle::IsoPicWidth,
                PackedSignPolicy::Gnu,
            ),
            spec_bytes(
                HirType::FloatBinary {
                    width: FloatBinaryWidth::Bits128,
                },
                HirDisplayStyle::IsoPicWidth,
                PackedSignPolicy::Gnu,
            ),
            spec_bytes(
                HirType::FloatDecimal {
                    width: FloatDecimalWidth::Decimal64,
                },
                HirDisplayStyle::IsoPicWidth,
                PackedSignPolicy::Gnu,
            ),
            spec_bytes(
                HirType::FloatDecimal {
                    width: FloatDecimalWidth::Decimal128,
                },
                HirDisplayStyle::IsoPicWidth,
                PackedSignPolicy::Gnu,
            ),
        ]
    }

    /// Covers `store_top` short destination slices, invalid binary width, `Alphanumeric` target, and NaN `d128 -> d64`.
    #[test]
    fn float_store_top_short_slice_and_nan_edges() {
        let mut st = DecimalEvalStack::new();
        let [f32_s, f64_s, f128_s, d64_s, d128_s] = iso_float_specs();
        let a2_s = spec_bytes(
            HirType::Alphanumeric {
                byte_len: 2,
                justified: coblang_hir::JustifiedSpec::Left,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let ptr_s = spec_bytes(
            HirType::BinaryInt {
                byte_width: 0,
                digits: dc(1),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                endian: coblang_hir::BinaryEndianness::Native,
                trunc: coblang_hir::TruncationPolicy::FullBinaryRange,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let mut tiny = [0_u8; 1];
        let mut z2 = *b"00";
        let mut d8 = [0_u8; 8];
        let _ignored = st.push_ascii(b"2.5");
        for spec in [&f32_s, &f64_s, &f128_s, &d64_s, &d128_s] {
            let _ignored = st.store_top(
                &mut tiny,
                spec,
                RoundingMode::Prohibited,
                HighOrderPolicy::FlagOverflow,
                NegZeroPolicy::NormalizePositiveZero,
            );
        }
        must(
            st.store_top(
                &mut tiny,
                &ptr_s,
                RoundingMode::Truncation,
                HighOrderPolicy::FlagOverflow,
                NegZeroPolicy::NormalizePositiveZero,
            )
            .is_err(),
        );
        st.begin();
        let _ignored = st.push_field(&2.0_f64.to_ne_bytes(), &f64_s);
        let _ignored = st.store_top(
            &mut z2,
            &a2_s,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        );
        let _ignored = st.store_top(
            &mut d8,
            &d64_s,
            RoundingMode::NearestEven,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
        st.begin();
        let _ignored = st.push_field(&[0xFF; 16], &d128_s);
        must(
            st.store_top(
                &mut d8,
                &d64_s,
                RoundingMode::NearestEven,
                HighOrderPolicy::FlagOverflow,
                NegZeroPolicy::NormalizePositiveZero,
            )
            .is_err(),
        );
    }

    /// Covers overflow `store_top` across `FloatBinary`, `FloatDecimal`, and `ZonedDecimal`.
    #[test]
    fn float_store_top_overflow_branches() {
        let mut st = DecimalEvalStack::new();
        let [f32_s, f64_s, f128_s, d64_s, d128_s] = iso_float_specs();
        let z2_s = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let mut b16 = [0_u8; 16];
        let _ignored = st.push_field(&b128_bytes("1E500"), &d128_s);
        for (dst_len, spec, pol) in [
            (4_usize, f32_s.as_slice(), HighOrderPolicy::ModuloTruncate),
            (4, f32_s.as_slice(), HighOrderPolicy::FlagOverflow),
            (8, f64_s.as_slice(), HighOrderPolicy::ModuloTruncate),
            (8, f64_s.as_slice(), HighOrderPolicy::FlagOverflow),
            (8, d64_s.as_slice(), HighOrderPolicy::FlagOverflow),
            (8, d64_s.as_slice(), HighOrderPolicy::ModuloTruncate),
            (2, z2_s.as_slice(), HighOrderPolicy::FlagOverflow),
        ] {
            let mut buf = vec![b'0'; dst_len];
            must(
                st.store_top(
                    &mut buf,
                    spec,
                    RoundingMode::NearestEven,
                    pol,
                    NegZeroPolicy::NormalizePositiveZero,
                )
                .ok()
                    == Some(SizeErrorStatus::Overflowed),
            );
        }
        st.begin();
        let inf128 = FloatBinary128::from_ne_bytes((0x7FFF_u128 << 112).to_ne_bytes());
        let _ignored = st.push_field(&inf128.to_ne_bytes(), &f128_s);
        for pol in [
            HighOrderPolicy::FlagOverflow,
            HighOrderPolicy::ModuloTruncate,
        ] {
            must(
                st.store_top(
                    &mut b16,
                    &f128_s,
                    RoundingMode::NearestEven,
                    pol,
                    NegZeroPolicy::NormalizePositiveZero,
                )
                .ok()
                    == Some(SizeErrorStatus::Overflowed),
            );
        }
        let mut z2 = *b"00";
        let _ignored = st.store_top(
            &mut z2,
            &z2_s,
            RoundingMode::NearestEven,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
        st.begin();
        let _ignored = st.push_field(&f64::INFINITY.to_ne_bytes(), &f64_s);
        let _ignored = st.store_top(
            &mut z2,
            &z2_s,
            RoundingMode::NearestEven,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
    }

    /// Covers `ProhibitedTruncation` causes across `FloatBinary` and `FloatDecimal`.
    #[test]
    fn prohibited_rounding_cause_branches() {
        let mut st = DecimalEvalStack::new();
        let f64_iso = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Ibm,
        );
        let f128_iso = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits128,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Ibm,
        );
        let d64_s = spec_bytes(
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let z2_u = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let mut z2 = *b"00";
        let mut b8 = [0_u8; 8];
        let _ignored = st.push_field(&f128_bytes(1.5), &f128_iso);
        must(
            st.store_top_with_cause(
                &mut z2,
                &z2_u,
                RoundingMode::Prohibited,
                HighOrderPolicy::FlagOverflow,
                NegZeroPolicy::NormalizePositiveZero,
            )
            .ok()
                == Some((
                    SizeErrorStatus::Overflowed,
                    SizeOverflowCause::ProhibitedTruncation,
                )),
        );
        st.begin();
        let _ignored = st.push_field(&1.5_f64.to_ne_bytes(), &f64_iso);
        must(
            st.store_top_with_cause(
                &mut z2,
                &z2_u,
                RoundingMode::Prohibited,
                HighOrderPolicy::FlagOverflow,
                NegZeroPolicy::NormalizePositiveZero,
            )
            .ok()
                == Some((
                    SizeErrorStatus::Overflowed,
                    SizeOverflowCause::ProhibitedTruncation,
                )),
        );
        st.begin();
        let _ignored = st.push_ascii(b"1.12345678901234567");
        must(
            st.store_top_with_cause(
                &mut b8,
                &d64_s,
                RoundingMode::Prohibited,
                HighOrderPolicy::FlagOverflow,
                NegZeroPolicy::NormalizePositiveZero,
            )
            .ok()
                == Some((
                    SizeErrorStatus::Overflowed,
                    SizeOverflowCause::ProhibitedTruncation,
                )),
        );
    }

    /// Covers `PackedIntByteCapacity` widening for positive and negative even-digit `COMP-3`.
    #[test]
    fn packed_int_byte_capacity_branches() {
        let mut st = DecimalEvalStack::new();
        let p2_s = spec_bytes(
            HirType::PackedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Signed,
                unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let mut p_pos = [0x09_u8, 0x9C];
        let _ignored = st.push_ascii(b"150");
        let _ignored = st.store_top(
            &mut p_pos,
            &p2_s,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::PackedIntByteCapacity,
        );
        let mut p_neg = [0x09_u8, 0x9D];
        st.begin();
        let _ignored = st.push_ascii(b"-150");
        let _ignored = st.store_top(
            &mut p_neg,
            &p2_s,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::PackedIntByteCapacity,
        );
    }

    /// Covers `compare_binary_float_items`, `< '0'` zoned ordering, and IBM float `DISPLAY`.
    #[test]
    fn float_comparisons_and_ibm_display_branches() {
        let mut st = DecimalEvalStack::new();
        let f64_gnu = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let f32_iso = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits32,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Ibm,
        );
        let f64_iso = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Ibm,
        );
        let f128_iso = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits128,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Ibm,
        );
        let z2_u = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );

        let _ignored = st.push_field(b"  ", &z2_u);
        let _ignored = st.push_ascii(b"0");
        must(st.compare_top_two(RelCmpOp::Lt).ok() == Some(true));
        st.begin();
        let _ignored = st.push_ascii(b"0");
        let _ignored = st.push_field(b"  ", &z2_u);
        must(st.compare_top_two(RelCmpOp::Gt).ok() == Some(true));

        for (lhs, rhs, expected) in [
            (0.0_f64, -0.0_f64, RelCmpOp::Eq),
            (1.0_f64, 1.000_000_05_f64, RelCmpOp::Eq),
            (1.0_f64, 2.0_f64, RelCmpOp::Lt),
        ] {
            st.begin();
            let _ignored = st.push_field(&lhs.to_ne_bytes(), &f64_gnu);
            let _ignored = st.push_field(&rhs.to_ne_bytes(), &f64_gnu);
            must(st.compare_top_two(expected).ok() == Some(true));
        }

        st.begin();
        let _ignored = st.push_field(&0.0_f32.to_ne_bytes(), &f32_iso);
        let _ignored = st.push_ascii(b"0");
        must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));
        st.begin();
        let _ignored = st.push_ascii(b"1.5");
        let _ignored = st.push_field(&1.5_f32.to_ne_bytes(), &f32_iso);
        must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));
        st.begin();
        let _ignored = st.push_field(&f128_bytes(2.0), &f128_iso);
        let _ignored = st.push_ascii(b"2");
        must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));
        st.begin();
        let _ignored = st.push_field(&0.0_f64.to_ne_bytes(), &f64_iso);
        let _ignored = st.push_field(&(-0.0_f64).to_ne_bytes(), &f64_iso);
        must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));
        st.begin();
        let _ignored = st.push_field(&1.0_f64.to_ne_bytes(), &f64_iso);
        let _ignored = st.push_field(&2.0_f64.to_ne_bytes(), &f64_iso);
        must(st.compare_top_two(RelCmpOp::Lt).ok() == Some(true));
        st.begin();
        let _ignored = st.push_ascii(b"1E1");
        let _ignored = st.push_ascii(b"10");
        must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));

        let mut disp = DisplayStagingBuffer::new();
        let _ignored = disp.push_field(&0.0_f32.to_ne_bytes(), &f32_iso);
        let _ignored = disp.push_field(&1.5_f32.to_ne_bytes(), &f32_iso);
        let _ignored = disp.push_field(&(-0.01_f64).to_ne_bytes(), &f64_iso);
        let _ignored = disp.push_field(&f128_bytes(12.5), &f128_iso);
        must(!disp.take_bytes().is_empty());
        must(disp.push_field(&[0; 2], &f32_iso).is_err());
        must(disp.push_field(&[0; 2], &f64_iso).is_err());
        must(disp.push_field(&[0; 2], &f128_iso).is_err());
        must(
            disp.push_field(&f32::INFINITY.to_ne_bytes(), &f32_iso)
                .is_err(),
        );
        let inf128 = FloatBinary128::from_ne_bytes((0x7FFF_u128 << 112).to_ne_bytes());
        must(disp.push_field(&inf128.to_ne_bytes(), &f128_iso).is_err());
    }

    /// Covers collated `FigHigh`/`FigLow` moves, `DecimalAscii` float/fixed moves, and `MicroFocus` figurative zoned moves.
    #[test]
    fn collated_and_float_runtime_move_branches() {
        let a2_spec = RuntimeFieldSpec {
            desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
                byte_len: 2,
                justified: coblang_hir::JustifiedSpec::Left,
            }),
            packed_sign_rule: PackedSignPolicy::Gnu,
        };
        let coll_a2 = encode_field_spec_with_collation(&a2_spec, b'A', b'9');
        let mut dst2 = [0_u8; 2];
        must(
            runtime_execute_move(
                RuntimeMoveSourceKind::FigHigh,
                &[],
                &[],
                &mut dst2,
                &coll_a2,
            )
            .is_ok(),
        );
        must(&dst2 == b"99");
        must(
            runtime_execute_move(RuntimeMoveSourceKind::FigLow, &[], &[], &mut dst2, &coll_a2)
                .is_ok(),
        );
        must(&dst2 == b"AA");

        let f64_s = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let mut f8 = [0_u8; 8];
        must(
            runtime_execute_move(
                RuntimeMoveSourceKind::DecimalAscii,
                b"1.5E1",
                &[],
                &mut f8,
                &f64_s,
            )
            .is_ok(),
        );
        must(f8 == 15.0_f64.to_ne_bytes());

        let mut mf_z2_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        });
        mf_z2_desc.overpunch = OverpunchDialect::MicroFocus;
        let mf_z2 = encode_field_spec(&RuntimeFieldSpec {
            desc: mf_z2_desc,
            packed_sign_rule: PackedSignPolicy::Gnu,
        });
        must(
            runtime_execute_move(RuntimeMoveSourceKind::FigSpace, &[], &[], &mut dst2, &mf_z2)
                .is_ok(),
        );
        must(&dst2 == b"00");
        must(
            runtime_execute_move(
                RuntimeMoveSourceKind::DecimalAscii,
                b"1.5E1",
                &[],
                &mut dst2,
                &mf_z2,
            )
            .is_ok(),
        );
        must(&dst2 == b"15");
        must(
            runtime_execute_move(
                RuntimeMoveSourceKind::DecimalAscii,
                b"1E",
                &[],
                &mut dst2,
                &mf_z2,
            )
            .is_err(),
        );
        must(
            runtime_execute_move(
                RuntimeMoveSourceKind::DecimalAscii,
                b"1E200",
                &[],
                &mut dst2,
                &mf_z2,
            )
            .is_err(),
        );
    }

    /// Covers `Bits128 -> Decimal128`, edited/zoned `push_field`, and `divide_remainder` error edges.
    #[test]
    fn zoned_fallback_edited_and_refmod_zero_branches() {
        let mut st = DecimalEvalStack::new();
        let f128_s = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits128,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let d128_s = spec_bytes(
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal128,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let z2_u = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let z2_iso = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let ae_s = spec_bytes(
            HirType::AlphanumericEdited {
                byte_len: 2,
                edit_ops: vec![
                    coblang_hir::PicEditOp::AnyCharSlot,
                    coblang_hir::PicEditOp::AnyCharSlot,
                ],
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let ne_s = spec_bytes(
            HirType::NumericEdited {
                byte_len: 2,
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign_capability: Signedness::Unsigned,
                edit_ops: vec![
                    coblang_hir::PicEditOp::DigitSlot,
                    coblang_hir::PicEditOp::DigitSlot,
                ],
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );

        let mut b16 = [0_u8; 16];
        let mut z2 = *b"00";
        let _ignored = st.push_field(&f128_bytes(3.25), &f128_s);
        let _ignored = st.store_top(
            &mut b16,
            &d128_s,
            RoundingMode::NearestEven,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
        st.begin();
        let _ignored = st.push_field(&b16, &d128_s);
        let _ignored = st.store_top(
            &mut z2,
            &z2_u,
            RoundingMode::Truncation,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );

        st.begin();
        must(st.push_field(b"12", &ae_s).is_err());
        let _ignored = st.push_field(b"12", &ne_s);
        let _ignored = st.push_field(b"12", &z2_iso);
        let _ignored = st.push_field(b"\x01\x02", &z2_u);
        let _ignored = st.pop_decimal();
        let _ignored = st.pop_decimal();
        let _ignored = st.pop_decimal();
    }

    /// Covers `divide_remainder` error propagation on NaN operands and malformed/non-numeric quotient specs.
    #[test]
    fn divide_remainder_error_branches() {
        let mut st = DecimalEvalStack::new();
        let d128_s = spec_bytes(
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal128,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let z2_u = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let ae_s = spec_bytes(
            HirType::AlphanumericEdited {
                byte_len: 2,
                edit_ops: vec![
                    coblang_hir::PicEditOp::AnyCharSlot,
                    coblang_hir::PicEditOp::AnyCharSlot,
                ],
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let _ignored = st.push_ascii(b"10");
        let _ignored = st.push_field(&[0xFF; 16], &d128_s);
        must(
            st.divide_remainder(
                (b"00", &z2_u, RoundingMode::Truncation),
                (b"00", &z2_u),
                HighOrderPolicy::FlagOverflow,
            )
            .is_err(),
        );
        st.begin();
        let _ignored = st.push_field(&[0xFF; 16], &d128_s);
        let _ignored = st.push_ascii(b"2");
        must(
            st.divide_remainder(
                (b"00", &z2_u, RoundingMode::Truncation),
                (b"00", &z2_u),
                HighOrderPolicy::FlagOverflow,
            )
            .is_err(),
        );
        st.begin();
        let _ignored = st.push_ascii(b"10");
        let _ignored = st.push_ascii(b"3");
        must(
            st.divide_remainder(
                (b"00", &[0xFF], RoundingMode::Truncation),
                (b"00", &z2_u),
                HighOrderPolicy::FlagOverflow,
            )
            .is_err(),
        );
        st.begin();
        let _ignored = st.push_ascii(b"10");
        let _ignored = st.push_ascii(b"3");
        let _ignored = st.divide_remainder(
            (b"00", &ae_s, RoundingMode::Truncation),
            (b"00", &z2_u),
            HighOrderPolicy::FlagOverflow,
        );
    }

    /// Covers `Prohibited` fixed-decimal store, `-0` `ModuloTruncate`, and `ExplicitZeroAllowed`/`Omitted` refmod bounds.
    #[test]
    fn prohibited_decimal_neg_zero_and_refmod_zero_branches() {
        let mut st = DecimalEvalStack::new();
        let z2_u = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let z2_s = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::EmbeddedTrailing,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let mut z2 = *b"00";
        let _ignored = st.push_ascii(b"1.5");
        must(
            st.store_top_with_cause(
                &mut z2,
                &z2_u,
                RoundingMode::Prohibited,
                HighOrderPolicy::FlagOverflow,
                NegZeroPolicy::NormalizePositiveZero,
            )
            .ok()
                == Some((
                    SizeErrorStatus::Overflowed,
                    SizeOverflowCause::ProhibitedTruncation,
                )),
        );

        st.begin();
        let _ignored = st.push_ascii(b"-100");
        let _ignored = st.store_top(
            &mut z2,
            &z2_s,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        );

        let mut sink = Vec::new();
        for (off, arg) in [
            (0_i64, RefModLengthArg::Omitted),
            (1, RefModLengthArg::Explicit(4)),
            (1, RefModLengthArg::Explicit(5)),
            (2, RefModLengthArg::Explicit(4)),
            (1, RefModLengthArg::ExplicitZeroAllowed(0)),
            (1, RefModLengthArg::ExplicitZeroAllowed(-1)),
            (2, RefModLengthArg::ExplicitZeroAllowed(5)),
            (5, RefModLengthArg::Omitted),
            (6, RefModLengthArg::Omitted),
        ] {
            let _ignored = evaluate_refmod_bound(
                4,
                off,
                arg,
                RuntimeBoundFailureMode::RecordOnly,
                "t.cob:1\tX",
                &mut sink,
            );
        }
    }

    /// Covers repeated sticky errors across float/scientific ops and short destination slices.
    #[test]
    fn float_sticky_short_slice_and_prohibited_edges() {
        let mut st = DecimalEvalStack::new();
        let f32_s = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits32,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let f64_iso = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let f64_gnu = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let f128_s = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits128,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let d64_s = spec_bytes(
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let d128_s = spec_bytes(
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal128,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );

        // Trigger sticky_status twice in a row on Bits128, FloatDec, Bits64 (`gnu_tol == true`), and SciExpr.
        let _ignored = st.push_field(&f128_bytes(1.0), &f128_s);
        let _ignored = st.push_ascii(b"0");
        let _ignored = st.apply_binop(DecimalArithOp::Div);
        let _ignored = st.push_ascii(b"0");
        let _ignored = st.apply_binop(DecimalArithOp::Div);

        st.begin();
        let _ignored = st.push_field(&b128_bytes("1"), &d128_s);
        let _ignored = st.push_ascii(b"0");
        let _ignored = st.apply_binop(DecimalArithOp::Div);
        let _ignored = st.push_ascii(b"0");
        let _ignored = st.apply_binop(DecimalArithOp::Div);

        st.begin();
        let _ignored = st.push_field(&1.0_f64.to_ne_bytes(), &f64_gnu);
        let _ignored = st.push_ascii(b"0");
        let _ignored = st.apply_binop(DecimalArithOp::Div);
        let _ignored = st.push_ascii(b"0");
        let _ignored = st.apply_binop(DecimalArithOp::Div);

        st.begin();
        let _ignored = st.push_ascii(b"1E0");
        let _ignored = st.push_ascii(b"0");
        let _ignored = st.apply_binop(DecimalArithOp::Div);
        let _ignored = st.push_ascii(b"0");
        let _ignored = st.apply_binop(DecimalArithOp::Div);

        // Short destination buffers (`len == 1`) across float store helpers.
        let mut tiny = [0_u8; 1];
        for spec in [&f32_s, &f64_iso, &f128_s, &d64_s, &d128_s] {
            let _ignored = st.store_top(
                &mut tiny,
                spec,
                RoundingMode::Prohibited,
                HighOrderPolicy::ModuloTruncate,
                NegZeroPolicy::NormalizePositiveZero,
            );
        }
        st.begin();
        let _ignored = st.push_field(&b128_bytes("1E500"), &d128_s);
        for spec in [&f32_s, &f64_iso, &d64_s] {
            let _ignored = st.store_top(
                &mut tiny,
                spec,
                RoundingMode::Prohibited,
                HighOrderPolicy::ModuloTruncate,
                NegZeroPolicy::NormalizePositiveZero,
            );
        }
    }

    /// Covers `Prohibited` exact and high-order-overflow fixed-point target conversions.
    #[test]
    fn prohibited_exact_and_overflow_target_edges() {
        let mut st = DecimalEvalStack::new();
        let f64_s = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let f128_s = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits128,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let z2_u = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let mut z2 = *b"00";
        let huge128 = ((0x4100_u128 << 112) | 1).to_ne_bytes();
        for b128 in [f128_bytes(2.0), huge128] {
            st.begin();
            let _ignored = st.push_field(&b128, &f128_s);
            let _ignored = st.store_top(
                &mut z2,
                &z2_u,
                RoundingMode::Prohibited,
                HighOrderPolicy::FlagOverflow,
                NegZeroPolicy::NormalizePositiveZero,
            );
        }
        for v64 in [2.0_f64, 1e200_f64] {
            st.begin();
            let _ignored = st.push_field(&v64.to_ne_bytes(), &f64_s);
            let _ignored = st.store_top(
                &mut z2,
                &z2_u,
                RoundingMode::Prohibited,
                HighOrderPolicy::FlagOverflow,
                NegZeroPolicy::NormalizePositiveZero,
            );
        }
        st.begin();
        let _ignored = st.push_ascii(b"200");
        let _ignored = st.store_top(
            &mut z2,
            &z2_u,
            RoundingMode::Prohibited,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
    }

    /// Covers `PackedIntByteCapacity` guard permutations.
    #[test]
    fn packed_capacity_guard_edges() {
        let mut st = DecimalEvalStack::new();
        let p2_s = spec_bytes(
            HirType::PackedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Signed,
                unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let p38_s = spec_bytes(
            HirType::PackedDecimal {
                digits: dc(38),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Signed,
                unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let z2_u = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let mut p_pos = [0x09_u8, 0x9C];
        let mut p_bad = [0xFF_u8, 0xFF];
        let mut p38 = [
            0_u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x0C,
        ];
        let mut z2 = *b"00";
        let _ignored = st.push_ascii(b"50");
        let _ignored = st.store_top(
            &mut p_pos,
            &p2_s,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::PackedIntByteCapacity,
        );
        let _ignored = st.store_top(
            &mut p_pos,
            &p2_s,
            RoundingMode::Truncation,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::PackedIntByteCapacity,
        );
        let _ignored = st.store_top(
            &mut p_bad,
            &p2_s,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::PackedIntByteCapacity,
        );
        let _ignored = st.store_top(
            &mut z2,
            &z2_u,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::PackedIntByteCapacity,
        );
        let _ignored = st.store_top(
            &mut p38,
            &p38_s,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::PackedIntByteCapacity,
        );
    }

    /// Covers `-0.0` IBM display and zero-vs-nonzero float comparisons.
    #[test]
    fn zero_float_comparison_and_neg_zero_ibm_display_edges() {
        let mut st = DecimalEvalStack::new();
        let z2_u = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let f64_gnu = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let f32_iso = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits32,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Ibm,
        );
        let f64_iso = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Ibm,
        );

        let _ignored = st.push_field(b"  ", &z2_u);
        let _ignored = st.push_field(b"05", &z2_u);
        must(st.compare_top_two(RelCmpOp::Lt).ok() == Some(true));
        st.begin();
        let _ignored = st.push_field(b"05", &z2_u);
        let _ignored = st.push_field(b"  ", &z2_u);
        must(st.compare_top_two(RelCmpOp::Gt).ok() == Some(true));

        st.begin();
        let _ignored = st.push_field(&0.0_f64.to_ne_bytes(), &f64_gnu);
        let _ignored = st.push_field(&1.0_f64.to_ne_bytes(), &f64_gnu);
        must(st.compare_top_two(RelCmpOp::Lt).ok() == Some(true));
        st.begin();
        let _ignored = st.push_field(&1.0_f64.to_ne_bytes(), &f64_gnu);
        let _ignored = st.push_field(&0.0_f64.to_ne_bytes(), &f64_gnu);
        must(st.compare_top_two(RelCmpOp::Gt).ok() == Some(true));

        st.begin();
        let _ignored = st.push_field(&0.0_f32.to_ne_bytes(), &f32_iso);
        let _ignored = st.push_ascii(b"1");
        must(st.compare_top_two(RelCmpOp::Lt).ok() == Some(true));
        st.begin();
        let _ignored = st.push_field(&0.0_f64.to_ne_bytes(), &f64_iso);
        let _ignored = st.push_field(&1.0_f64.to_ne_bytes(), &f64_iso);
        must(st.compare_top_two(RelCmpOp::Lt).ok() == Some(true));

        let mut disp = DisplayStagingBuffer::new();
        let _ignored = disp.push_field(&(-0.0_f32).to_ne_bytes(), &f32_iso);
        must(!disp.take_bytes().is_empty());
    }

    /// Covers `EbcdicIbm` `FigQuote`, `Gnu` `FigSpace` zoned move, `IsoPicWidth` alpha cmp, `National` class check, and `INITIALIZE`.
    #[test]
    fn alpha_cmp_iso_style_and_odo_bound_edges() {
        let ebcdic_a1 = spec_bytes(
            HirType::Alphanumeric {
                byte_len: 1,
                justified: coblang_hir::JustifiedSpec::Left,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Ibm,
        );
        let nat_s = spec_bytes(
            HirType::National {
                char_len: 1,
                justified: coblang_hir::JustifiedSpec::Left,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let _ignored =
            super::runtime_check_class(&[0x41], &nat_s, super::ClassTestKind::Alphabetic);

        let mut e_desc = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 1,
            justified: coblang_hir::JustifiedSpec::Left,
        });
        e_desc.overpunch = OverpunchDialect::EbcdicIbm;
        let ebcdic_spec = encode_field_spec(&RuntimeFieldSpec {
            desc: e_desc,
            packed_sign_rule: PackedSignPolicy::Ibm,
        });
        let mut b1 = [0_u8; 1];
        let _ignored = runtime_execute_move(
            RuntimeMoveSourceKind::FigQuote,
            &[],
            &[],
            &mut b1,
            &ebcdic_spec,
        );
        must(b1 == [0x7F]);
        let _ignored = runtime_execute_move(
            RuntimeMoveSourceKind::FigQuote,
            &[],
            &[],
            &mut b1,
            &ebcdic_a1,
        );

        let z2_u = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let mut z2 = *b"00";
        let _ignored =
            runtime_execute_move(RuntimeMoveSourceKind::FigSpace, &[], &[], &mut z2, &z2_u);
        must(&z2 == b"  ");

        must(runtime_compare_alphanumeric_ex(
            &AlphaCmpOperand {
                kind: RuntimeMoveSourceKind::Field,
                bytes: b"A",
                spec_bytes: &ebcdic_a1,
            },
            &AlphaCmpOperand {
                kind: RuntimeMoveSourceKind::Field,
                bytes: b"A",
                spec_bytes: &ebcdic_a1,
            },
            RelCmpOp::Eq,
            None,
        ));
        must(runtime_compare_alphanumeric_ex(
            &AlphaCmpOperand {
                kind: RuntimeMoveSourceKind::AlphanumericLiteral,
                bytes: b"A",
                spec_bytes: &[],
            },
            &AlphaCmpOperand {
                kind: RuntimeMoveSourceKind::Field,
                bytes: b"A",
                spec_bytes: &ebcdic_a1,
            },
            RelCmpOp::Eq,
            None,
        ));
    }

    /// Covers `FigAll` empty comparisons, `byte_width: 0` integer alpha coercion, and `FillerField` `INITIALIZE`.
    #[test]
    fn alpha_cmp_fig_all_and_filler_init_edges() {
        let f64_s = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let bad_bin_s = spec_bytes(
            HirType::BinaryInt {
                byte_width: 0,
                digits: dc(1),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                endian: coblang_hir::BinaryEndianness::Native,
                trunc: coblang_hir::TruncationPolicy::FullBinaryRange,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let _ignored = runtime_compare_alphanumeric_ex(
            &AlphaCmpOperand {
                kind: RuntimeMoveSourceKind::Field,
                bytes: &1.0_f64.to_ne_bytes(),
                spec_bytes: &f64_s,
            },
            &AlphaCmpOperand {
                kind: RuntimeMoveSourceKind::Field,
                bytes: b"",
                spec_bytes: &bad_bin_s,
            },
            RelCmpOp::Eq,
            None,
        );
        for (lk, rk) in [
            (RuntimeMoveSourceKind::FigAll, RuntimeMoveSourceKind::Field),
            (RuntimeMoveSourceKind::Field, RuntimeMoveSourceKind::FigAll),
            (RuntimeMoveSourceKind::FigAll, RuntimeMoveSourceKind::FigAll),
        ] {
            let _ignored = runtime_compare_alphanumeric_ex(
                &AlphaCmpOperand {
                    kind: lk,
                    bytes: b"",
                    spec_bytes: &[],
                },
                &AlphaCmpOperand {
                    kind: rk,
                    bytes: b"",
                    spec_bytes: &[],
                },
                RelCmpOp::Eq,
                None,
            );
        }

        let e_desc = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 1,
            justified: coblang_hir::JustifiedSpec::Left,
        });
        let entry = RuntimeInitEntry {
            offset: 0,
            byte_len: 1,
            dims: Vec::new(),
            filler: FillerMembership::FillerField,
            redefines: RedefinesMembership::PrimaryStorage,
            desc: e_desc,
            value_bytes: None,
        };
        for (pol, mask) in [
            (FillerPolicy::SkipFiller, InitCategoryMask::from_bits(0)),
            (FillerPolicy::IncludeFiller, InitCategoryMask::from_bits(0)),
            (
                FillerPolicy::IncludeFiller,
                InitCategoryMask::from_category(coblang_hir::DataCategory::Numeric),
            ),
            (
                FillerPolicy::IncludeFiller,
                InitCategoryMask::from_category(coblang_hir::DataCategory::Alphanumeric),
            ),
        ] {
            let spec = InitializeSpec {
                filler_policy: pol,
                to_value_mask: mask,
                replacements: &[],
                default_mode: DefaultInitMode::DefaultByteUnvalued(b' '),
            };
            let mut buf = *b"X";
            let _ignored = apply_init_entry_streaming(&mut buf, &entry, &spec);
        }
    }

    /// Covers `NearestEven` float->fixed target conversion, empty/signed zoned `push_field`, and `odo` bounds.
    #[test]
    fn float_nearest_even_target_and_odo_bound_edges() {
        let z2_u = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let z2_s = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::EmbeddedTrailing,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let f64_s = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let f128_s = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits128,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let mut z2 = *b"00";
        let mut st = DecimalEvalStack::new();
        let _ignored = st.push_field(&[], &z2_u);
        let _ignored = st.push_field(b"00", &z2_s);
        st.begin();
        let _ignored = st.push_field(&f128_bytes(2.5), &f128_s);
        let _ignored = st.store_top(
            &mut z2,
            &z2_u,
            RoundingMode::NearestEven,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
        st.begin();
        let _ignored = st.push_field(&2.5_f64.to_ne_bytes(), &f64_s);
        let _ignored = st.store_top(
            &mut z2,
            &z2_u,
            RoundingMode::NearestEven,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
        z2 = *b"01";
        st.begin();
        let _ignored = st.push_ascii(b"5");
        let _ignored = st.store_top(
            &mut z2,
            &z2_u,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::PackedIntByteCapacity,
        );

        let mut sink = Vec::new();
        let _ignored = evaluate_subscript_bound(
            9,
            5,
            RuntimeBoundFailureMode::RecordOnly,
            "t.cob:1\tTBL\todo",
            &mut sink,
        );
        let _ignored = evaluate_refmod_bound(
            4,
            1,
            RefModLengthArg::Explicit(5),
            RuntimeBoundFailureMode::RecordOnly,
            "t.cob:1\tX",
            &mut sink,
        );
    }

    /// Covers `-ffast-compare` vs `-fno-fast-compare` (`0208`), `ANY NUMERIC` dynamic width (`0152`),
    /// `DefaultByteUnvalued` index init (`0011`), and `format_non_numeric_error` (`0030`).
    #[test]
    fn fast_compare_any_numeric_index_defaultbyte_and_non_numeric_diag() {
        let z6_int = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(6),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let z6_dec = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(6),
                scale: ScaleFactor::try_new(4).unwrap_or(ScaleFactor::ZERO),
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let mut st = DecimalEvalStack::default();
        must(st.fast_compare());
        let _ignored = st.push_field(b"      ", &z6_int);
        let _ignored = st.push_ascii(b"0");
        must(st.compare_top_two(RelCmpOp::Lt).ok() == Some(true));
        st.begin();
        let _ignored = st.push_ascii(b"0");
        let _ignored = st.push_field(b"      ", &z6_int);
        must(st.compare_top_two(RelCmpOp::Gt).ok() == Some(true));
        st.begin();
        let _ignored = st.push_field(b"      ", &z6_int);
        let _ignored = st.push_field(b"000000", &z6_int);
        must(st.compare_top_two(RelCmpOp::Lt).ok() == Some(true));
        st.begin();
        let _ignored = st.push_field(b"      ", &z6_dec);
        let _ignored = st.push_ascii(b"0");
        must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));
        st.begin();
        let _ignored = st.push_field(b"      ", &z6_dec);
        let _ignored = st.push_field(b"000000", &z6_int);
        must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));
        st.begin();
        let _ignored = st.push_field(b"      ", &z6_dec);
        let _ignored = st.push_field(b"000000", &z6_dec);
        must(st.compare_top_two(RelCmpOp::Lt).ok() == Some(true));

        st.set_fast_compare(false);
        must(!st.fast_compare());
        st.begin();
        let _ignored = st.push_field(b"      ", &z6_int);
        let _ignored = st.push_ascii(b"0");
        must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));
        st.begin();
        let _ignored = st.push_field(b"000000", &z6_int);
        let _ignored = st.push_ascii(b"0");
        must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));
    }

    /// Covers `ANY NUMERIC` dynamic width (`0152`) and `DefaultByteUnvalued` index init (`0011`).
    #[test]
    fn any_numeric_dynamic_width_and_index_defaultbyte_coverage() {
        let mut st = DecimalEvalStack::default();
        let z1_any = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(1),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let mut any_u = *b"000000000";
        st.begin();
        let _ignored = st.push_field(&any_u, &z1_any);
        let _ignored = st.push_ascii(b"1");
        let _ignored = st.apply_binop(DecimalArithOp::Add);
        let _ignored = st.store_top(
            &mut any_u,
            &z1_any,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        );
        must(&any_u == b"000000001");

        let mut any_s = *b"+000004096";
        st.begin();
        let _ignored = st.push_field(&any_s, &z1_any);
        let _ignored = st.push_ascii(b"1");
        let _ignored = st.apply_binop(DecimalArithOp::Sub);
        let _ignored = st.store_top(
            &mut any_s,
            &z1_any,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        );
        must(&any_s == b"+000004095");

        // `DefaultByteUnvalued(0)` on `HirType::Index` (`0011`):
        let idx_plan = crate::desc_codec::encode_init_plan(&crate::desc_codec::DecodedInitPlan {
            filler_policy: FillerPolicy::IncludeFiller,
            to_value_mask: InitCategoryMask::ALL,
            default_mode: DefaultInitMode::DefaultByteUnvalued(0),
            entries: vec![RuntimeInitEntry {
                offset: 0,
                dims: Vec::new(),
                byte_len: 8,
                desc: MoveFieldDesc::standard_gnu(HirType::Index),
                filler: FillerMembership::NamedField,
                redefines: RedefinesMembership::PrimaryStorage,
                value_bytes: None,
            }],
        });
        let mut idx_buf = 99_i64.to_ne_bytes();
        let mut init_st = InitStagingState::new();
        must(init_st.execute_plan(&mut idx_buf, &idx_plan).is_ok());
        must(i64::from_ne_bytes(idx_buf) == 0);
    }

    /// Covers `format_non_numeric_error` across `NUMERIC DISPLAY`, `COMP-3`, `COMP-6`, and non-numeric specs (`0030`).
    #[test]
    fn non_numeric_error_formatting_coverage() {
        let z6_int = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(6),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        must(format_non_numeric_error(b"000123", &z6_int, "prog.cob:16\tX-NUM").is_none());
        must(
            format_non_numeric_error(b"0\x00\x01123", &z6_int, "prog.cob:16\tX-NUM").as_deref()
                == Some(
                    "libcob: prog.cob:16: error: 'X-NUM' (Type: NUMERIC DISPLAY) not numeric: '0\\000\\001123'\n",
                ),
        );
        let pk_u = spec_bytes(
            HirType::PackedDecimal {
                digits: dc(6),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let pk_s = spec_bytes(
            HirType::PackedDecimal {
                digits: dc(6),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Signed,
                unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let pk_c6 = spec_bytes(
            HirType::PackedDecimal {
                digits: dc(6),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                unsigned_comp6: coblang_hir::Comp6Mode::UnsignedComp6,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        must(
            format_non_numeric_error(&[0x00, 0x0A, 0x12, 0x3F], &pk_u, "prog2.cob:13\tX-NUM")
                .as_deref()
                == Some(
                    "libcob: prog2.cob:13: error: 'X-NUM' (Type: PACKED-DECIMAL (unsigned)) not numeric: '0x000a123f'\n",
                ),
        );
        must(format_non_numeric_error(&[0xFF; 4], &pk_s, "p.cob:1\tP").is_some());
        must(format_non_numeric_error(&[0xFF; 3], &pk_c6, "p.cob:1\tC6").is_some());
        must(format_non_numeric_error(b"x", &[0xFF], "p.cob:1\tB").is_none());
        let al_s = spec_bytes(
            HirType::Alphanumeric {
                byte_len: 1,
                justified: coblang_hir::JustifiedSpec::Left,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        must(format_non_numeric_error(b"x", &al_s, "p.cob:1\tA").is_none());
    }

    /// Closes remaining `MOVE` fast-path and `runtime_check_class` gaps in `field_ops`.
    #[test]
    fn remaining_field_ops_branch_and_streaming_init_closure() {
        let al4 = spec_bytes(
            HirType::Alphanumeric {
                byte_len: 4,
                justified: coblang_hir::JustifiedSpec::Left,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let z2_u = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let z3_u = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(3),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let pk2_s = spec_bytes(
            HirType::PackedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Signed,
                unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );

        let mut dst4 = [0_u8; 4];
        must(
            runtime_execute_move(RuntimeMoveSourceKind::Field, b"42", &z2_u, &mut dst4, &al4)
                .is_ok(),
        );
        must(&dst4 == b"42  ");
        must(
            runtime_execute_move(RuntimeMoveSourceKind::Field, b"4 ", &z2_u, &mut dst4, &al4)
                .is_ok(),
        );
        must(
            runtime_execute_move(
                RuntimeMoveSourceKind::Field,
                &[0x04, 0x2C],
                &pk2_s,
                &mut dst4,
                &al4,
            )
            .is_ok(),
        );

        must(
            super::runtime_check_class(b"", &al4, super::ClassTestKind::Numeric).ok()
                == Some(false),
        );
        must(
            super::runtime_check_class(b"1234", &al4, super::ClassTestKind::Numeric).ok()
                == Some(true),
        );
        must(
            super::runtime_check_class(b"12A4", &al4, super::ClassTestKind::Numeric).ok()
                == Some(false),
        );

        remaining_decimal_ascii_float_move_edges();
        remaining_eval_stack_push_and_binop_edges(&z2_u, &z3_u);
        remaining_streaming_init_cases();
    }

    /// Exercises `move_decimal_ascii_to_field` `GnuPrettyWidth` float branches (`COMP-1` and `COMP-2`).
    fn remaining_decimal_ascii_float_move_edges() {
        let f32_gnu = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits32,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let f64_gnu = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let mut b4 = [0_u8; 4];
        let mut b8 = [0_u8; 8];
        for (lit, spec) in [
            (b"1.5E1".as_slice(), &f32_gnu),
            (b"1.5e2".as_slice(), &f64_gnu),
        ] {
            must(
                runtime_execute_move(RuntimeMoveSourceKind::DecimalAscii, lit, &[], &mut b4, spec)
                    .is_ok(),
            );
        }
        for lit in [b"12.5".as_slice(), b"1.5E2".as_slice()] {
            must(
                runtime_execute_move(
                    RuntimeMoveSourceKind::DecimalAscii,
                    lit,
                    &[],
                    &mut b8,
                    &f64_gnu,
                )
                .is_ok(),
            );
        }
        must(b8 == 150.0_f64.to_ne_bytes());
        for bad in [b"1E1000".as_slice(), b"1E".as_slice()] {
            must(
                runtime_execute_move(
                    RuntimeMoveSourceKind::DecimalAscii,
                    bad,
                    &[],
                    &mut b8,
                    &f64_gnu,
                )
                .is_err(),
            );
        }
    }

    /// Exercises `DecimalEvalStack` `push_field`, `push_ascii`, and `has_sci` float binop branches.
    ///
    /// # Arguments
    ///
    /// * `z2_u` - Unsigned 2-digit zoned spec.
    /// * `z3_u` - Unsigned 3-digit zoned spec.
    fn remaining_eval_stack_push_and_binop_edges(z2_u: &[u8], z3_u: &[u8]) {
        let mut st = DecimalEvalStack::new();
        let z1_any = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(1),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let z2_iso_s = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::EmbeddedTrailing,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        );
        let z_wide_scaled = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(38),
                scale: ScaleFactor::try_new(1).unwrap_or(ScaleFactor::ZERO),
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let f64_gnu = spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );

        let _ignored = st.push_field(b" ", &z1_any);
        let _ignored = st.push_field(&[b'1'; 40], &z1_any);
        let _ignored = st.push_field(&[0xFF, 0xFE], &z1_any);
        let _ignored = st.push_field(b"AB", &z1_any);
        let _ignored = st.push_field(b"12", &z2_iso_s);
        let _ignored = st.push_field(&[b'0'; 40], &z_wide_scaled);
        let _ignored = st.push_ascii(b"0.0");
        let _ignored = st.push_ascii(b"0.");

        st.begin();
        let _ignored = st.push_field(&2.5_f64.to_ne_bytes(), &f64_gnu);
        let _ignored = st.push_ascii(b"1.5E1");
        let _ignored = st.apply_binop(DecimalArithOp::Add);
        must(st.pop_decimal().is_ok());

        remaining_eval_stack_store_and_cmp_edges(&mut st, &z1_any, z2_u, z3_u);
    }

    /// Exercises `store_top` >`u64`/>`u128`/dynamic-zoned/`PackedIntByteCapacity` and `d1 != d2` fast compare.
    ///
    /// # Arguments
    ///
    /// * `st` - Active [`DecimalEvalStack`].
    /// * `z1_any` - 1-digit dynamic unsigned zoned spec.
    /// * `z2_u` - Unsigned 2-digit zoned spec.
    /// * `z3_u` - Unsigned 3-digit zoned spec.
    fn remaining_eval_stack_store_and_cmp_edges(
        st: &mut DecimalEvalStack,
        z1_any: &[u8],
        z2_u: &[u8],
        z3_u: &[u8],
    ) {
        let z2_gnu_s = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::EmbeddedTrailing,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let mut z2_buf = *b"00";
        st.begin();
        let _ignored = st.push_ascii(b"100000000000000000000");
        let _ignored = st.store_top(
            &mut z2_buf,
            z2_u,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        );
        let _ignored = st.push_ascii(b"100000000000000000000");
        let _ignored = st.apply_binop(DecimalArithOp::Mul);
        let _ignored = st.store_top(
            &mut z2_buf,
            z2_u,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        );

        st.begin();
        let _ignored = st.push_ascii(b"5");
        let mut long40 = [b'0'; 40];
        let _ignored = st.store_top(
            &mut long40,
            z1_any,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        );
        let mut dotted = *b"0.0";
        let _ignored = st.store_top(
            &mut dotted,
            z1_any,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        );

        let mut signed_zoned_out = *b"01";
        let _ignored = st.store_top(
            &mut signed_zoned_out,
            &z2_gnu_s,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::PackedIntByteCapacity,
        );

        st.begin();
        let _ignored = st.push_field(b"05", z2_u);
        let _ignored = st.push_field(b"005", z3_u);
        must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));
    }

    /// Exercises `apply_init_entry_streaming` empty/clamped/value-only cases.
    fn remaining_streaming_init_cases() {
        let al2 = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 2,
            justified: coblang_hir::JustifiedSpec::Left,
        });
        let grp4 = MoveFieldDesc::standard_gnu(HirType::Group {
            static_byte_len: 4,
            odo_presence: coblang_hir::DynamicOdoPresence::StaticSize,
        });
        let ptr_d = MoveFieldDesc::standard_gnu(HirType::Pointer);
        let std_spec = InitializeSpec::default();

        let unb_entry = RuntimeInitEntry {
            offset: 0,
            dims: vec![(u32::MAX, 2)],
            byte_len: 2,
            desc: al2.clone(),
            filler: FillerMembership::NamedField,
            redefines: RedefinesMembership::PrimaryStorage,
            value_bytes: None,
        };
        must(apply_init_entry_streaming(&mut [], &unb_entry, &std_spec).is_ok());

        let bnd_entry = RuntimeInitEntry {
            dims: vec![(2, 2)],
            ..unb_entry.clone()
        };
        must(apply_init_entry_streaming(&mut [], &bnd_entry, &std_spec).is_err());

        let scl_entry = RuntimeInitEntry {
            dims: Vec::new(),
            ..unb_entry.clone()
        };
        must(apply_init_entry_streaming(&mut [], &scl_entry, &std_spec).is_err());

        let grp_entry = RuntimeInitEntry {
            offset: 0,
            dims: Vec::new(),
            byte_len: 4,
            desc: grp4,
            filler: FillerMembership::NamedField,
            redefines: RedefinesMembership::PrimaryStorage,
            value_bytes: None,
        };
        let mut short2 = *b"XY";
        must(apply_init_entry_streaming(&mut short2, &grp_entry, &std_spec).is_ok());
        must(&short2 == b"  ");

        let ptr_entry = RuntimeInitEntry {
            desc: ptr_d,
            byte_len: 8,
            ..grp_entry
        };
        must(apply_init_entry_streaming(&mut short2, &ptr_entry, &std_spec).is_err());

        remaining_streaming_init_splat_cases(&al2, &unb_entry, &scl_entry, &std_spec);
    }

    /// Exercises `ValueOnlySkipUnvalued`, 4-byte `Index` defaultbyte, 3-D table splat, and unbounded 1-D splat.
    ///
    /// # Arguments
    ///
    /// * `al2` - 2-byte alphanumeric descriptor.
    /// * `unb_entry` - Unbounded 1-D entry.
    /// * `scl_entry` - Scalar entry.
    /// * `std_spec` - Default [`InitializeSpec`].
    fn remaining_streaming_init_splat_cases(
        al2: &MoveFieldDesc,
        unb_entry: &RuntimeInitEntry,
        scl_entry: &RuntimeInitEntry,
        std_spec: &InitializeSpec<'_>,
    ) {
        let vo_spec = InitializeSpec {
            filler_policy: FillerPolicy::SkipFiller,
            to_value_mask: InitCategoryMask::ALL,
            replacements: &[],
            default_mode: DefaultInitMode::ValueOnlySkipUnvalued,
        };
        let mut keep2 = *b"AB";
        must(apply_init_entry_streaming(&mut keep2, scl_entry, &vo_spec).is_ok());
        must(&keep2 == b"AB");

        let idx4_entry = RuntimeInitEntry {
            offset: 0,
            dims: Vec::new(),
            byte_len: 4,
            desc: MoveFieldDesc::standard_gnu(HirType::Index),
            filler: FillerMembership::NamedField,
            redefines: RedefinesMembership::PrimaryStorage,
            value_bytes: None,
        };
        let db_spec = InitializeSpec {
            filler_policy: FillerPolicy::SkipFiller,
            to_value_mask: InitCategoryMask::NONE,
            replacements: &[],
            default_mode: DefaultInitMode::DefaultByteUnvalued(0x11),
        };
        let mut idx4_buf = [0xFF_u8; 4];
        must(apply_init_entry_streaming(&mut idx4_buf, &idx4_entry, &db_spec).is_ok());

        let dim3_entry = RuntimeInitEntry {
            offset: 0,
            dims: vec![(2, 8), (2, 4), (2, 2)],
            byte_len: 2,
            desc: al2.clone(),
            filler: FillerMembership::NamedField,
            redefines: RedefinesMembership::PrimaryStorage,
            value_bytes: None,
        };
        let mut buf16 = [b'X'; 16];
        must(apply_init_entry_streaming(&mut buf16, &dim3_entry, std_spec).is_ok());
        must(buf16 == [b' '; 16]);

        let mut buf5 = [b'X'; 5];
        must(apply_init_entry_streaming(&mut buf5, unb_entry, std_spec).is_ok());
        must(&buf5 == b"    X");
    }
}
