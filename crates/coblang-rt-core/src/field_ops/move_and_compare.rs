//! Cohesive `move_and_compare` submodule for `field_ops`.

use super::bounds_and_decimal_ext::record_float_to_dec_mantissa;
use super::eval_stack::{alpha_virtual_byte_collated, strip_zoned_sign_for_alpha_cmp};
use super::{
    AlphaCmpOperand, ClassTestKind, DecimalArithOp, NegZeroPolicy, RelCmpOp, RuntimeMoveSourceKind,
};
use crate::desc_codec::decode_field_spec;
use coblang_common::{CoblangError, Result};
use coblang_decimal::{
    Codepage, Decimal128Bid, FixedDecimal, FloatBinary128, OverpunchDialect, RoundingMode,
    SizeErrorStatus, UnmappedCharPolicy, transcode_bytes,
};
use coblang_hir::{DataCategory, FloatBinaryWidth, HirDisplayStyle, HirFigurative, HirType};
use coblang_pic::{MoveFieldDesc, MoveSource, decode_numeric_field, execute_move};
use core::cmp::Ordering;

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
pub(super) fn try_fast_ascii_left_alphanumeric_move(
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
pub(super) fn execute_cached_field_source_move(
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
pub(super) fn move_bound_figurative_to_field(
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
pub(super) fn move_decimal_ascii_to_field(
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
pub(super) fn move_figurative_to_zoned_or_exec(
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
pub(super) fn is_iso_pic_width_field_operand(op: &AlphaCmpOperand<'_>) -> bool {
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
pub(super) fn iso_explicit_alphabet_max_rank(ranks: &[u8; 256]) -> u8 {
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
pub(super) const fn effective_alpha_cmp_len(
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
pub(super) fn is_unicode_cmp_operand(op: &AlphaCmpOperand<'_>) -> bool {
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
pub(super) fn is_ebcdic_field_operand(op: &AlphaCmpOperand<'_>) -> bool {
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
pub(super) fn compare_unicode_operands(
    lhs: &AlphaCmpOperand<'_>,
    rhs: &AlphaCmpOperand<'_>,
) -> Ordering {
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
pub(super) fn decode_operand_unicode_chars(op: &AlphaCmpOperand<'_>) -> Vec<char> {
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
pub(super) fn unicode_virtual_char(
    kind: RuntimeMoveSourceKind,
    chars: &[char],
    idx: usize,
) -> char {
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
pub(super) fn coerce_integer_operand_for_alpha_cmp(op: &AlphaCmpOperand<'_>) -> Option<Vec<u8>> {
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
