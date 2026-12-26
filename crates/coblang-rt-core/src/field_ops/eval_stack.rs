//! Cohesive `eval_stack` submodule for `field_ops`.

use super::init_and_bounds::{apply_d128_binop, apply_f64_binop};
use super::{
    AlphaCmpOperand, ClassTestKind, DecimalArithOp, DecimalEvalStack, EvalStackItem,
    FastCompareOperand, RelCmpOp, RuntimeMoveSourceKind, runtime_compare_alphanumeric_ex,
};
use crate::desc_codec::decode_field_spec;
use coblang_common::{CoblangError, DigitCount, Result, ScaleFactor};
use coblang_decimal::{
    ArithmeticDialectMode, Codepage, Decimal64Bid, Decimal128Bid, FixedDecimal, FloatBinary128,
    OverpunchDialect, RoundingMode, SizeErrorStatus, UnmappedCharPolicy, transcode_bytes,
};
use coblang_hir::{FloatBinaryWidth, FloatDecimalWidth, HirDisplayStyle, HirType, NumericSignSpec};
use coblang_pic::{
    MoveFieldDesc, MoveSource, check_field_is_numeric, decode_numeric_field, execute_move,
};

/// Normalizes a `ZonedDecimal` field's operational sign for ISO 14.8.30.1.2 alphanumeric comparison,
/// returning `None` when unsigned (raw storage bytes are already unsigned `USAGE DISPLAY` characters).
///
/// # Arguments
///
/// * `bytes` - Stored zoned decimal bytes.
/// * `sign` - Declared [`NumericSignSpec`].
#[must_use]
pub(super) fn strip_zoned_sign_for_alpha_cmp(
    bytes: &[u8],
    sign: NumericSignSpec,
) -> Option<Vec<u8>> {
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
pub(super) const fn strip_ascii_overpunch_byte(b: u8) -> u8 {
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
pub(super) fn alpha_virtual_byte_collated(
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

impl EvalStackItem {
    /// Converts `self` into `f64`.
    #[must_use]
    pub(super) fn to_f64(&self) -> f64 {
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
    pub(super) fn to_f32(&self) -> f32 {
        match self {
            Self::Decimal { val, .. } => val.to_string().parse::<f32>().unwrap_or(0.0),
            Self::SciExpr { f64_val, .. } | Self::FloatBin { f64_val, .. } => {
                coblang_decimal::narrow_f64_to_f32(*f64_val)
            }
            Self::FloatDec { .. } => coblang_decimal::narrow_f64_to_f32(self.to_f64()),
        }
    }

    /// Converts `self` into 113-bit [`FloatBinary128`].
    #[must_use]
    pub(super) fn to_f128(&self) -> FloatBinary128 {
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
    pub(super) fn to_d128(&self) -> Decimal128Bid {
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
    pub(super) fn to_fixed_decimal(&self) -> Result<FixedDecimal> {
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
    pub(super) const fn exact_sci_decimal(&self) -> Option<FixedDecimal> {
        match self {
            Self::Decimal { val, .. } => Some(*val),
            Self::SciExpr { exact_dec, .. } => *exact_dec,
            Self::FloatBin { .. } | Self::FloatDec { .. } => None,
        }
    }

    /// Negates `self` (`UnaryMinus`).
    #[must_use]
    pub(super) fn negated(&self) -> Self {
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
    pub(super) fn push_float_binary_field(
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
    pub(super) fn push_zoned_decimal_field(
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
    pub(super) const fn record_sticky_if_error(&mut self, st: SizeErrorStatus) {
        if st.is_error() && self.sticky_status.is_none() {
            self.sticky_status = Some(st);
        }
    }
}
