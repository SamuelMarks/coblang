//! Category-by-category ISO COBOL `MOVE` engine with overlap-safe execution and `ALL` tiling.

use core::ops::Range;

use coblang_common::{CoblangError, DigitCount, Result, ScaleFactor};
use coblang_decimal::charset::{Codepage, UnmappedCharPolicy, transcode_bytes};
use coblang_decimal::{
    BinaryByteOrder, BinaryLayout, BinarySignMode, BinaryTruncMode, BlankZeroMode, Decimal64Bid,
    Decimal128Bid, FixedDecimal, FloatBinary128, HighOrderPolicy, OverpunchDialect, PackedKind,
    PackedLayout, PackedSignPolicy, RoundingMode, SignPlacement, SizeErrorStatus, decode_binary,
    decode_comp1_ne, decode_comp2_ne, decode_packed, decode_zoned, encode_binary, encode_comp1_ne,
    encode_comp2_ne, encode_packed_infallible, encode_zoned, format_f32_general,
    format_f64_general, format_f64_ibm_hfp, is_valid_packed_bcd, is_valid_zoned_numeric,
};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, Comp6Mode, DataCategory, FloatBinaryWidth, FloatDecimalWidth,
    HirDisplayStyle, HirFigurative, HirType, JustifiedSpec, NumericSignSpec, Signedness,
    TruncationPolicy,
};

use crate::de_edit::{de_edit_to_decimal, de_edit_to_decimal_with_currency};
use crate::edit::{CurrencySignSpec, DecimalPointKind, NumericPictureMeta, PictureProgram};
use crate::edit_alpha::{
    ascii_to_national_utf16le, format_alphanumeric, format_alphanumeric_edited, format_national,
    format_national_edited,
};
use crate::edit_numeric::{NumericEditConfig, format_numeric_edited};
use crate::move_matrix::{
    Justification, pad_or_truncate_utf8_bytes_lossless, pad_or_truncate_utf8_chars_lossless,
    utf8_active_prefix,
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

impl MoveFieldDesc {
    /// Constructs a standard ASCII/`GnuCOBOL` `.`/`$` [`MoveFieldDesc`] for `ty`.
    ///
    /// # Arguments
    ///
    /// * `ty` - Resolved [`HirType`].
    #[must_use]
    pub const fn standard_gnu(ty: HirType) -> Self {
        Self {
            ty,
            overpunch: OverpunchDialect::AsciiGnu,
            decimal_char: b'.',
            currency_symbol: '$',
            display_style: HirDisplayStyle::GnuPrettyWidth,
        }
    }

    /// Returns the ISO COBOL [`DataCategory`] of this field.
    #[must_use]
    pub const fn category(&self) -> DataCategory {
        match &self.ty {
            HirType::Alphabetic { .. } => DataCategory::Alphabetic,
            HirType::Alphanumeric { .. } => DataCategory::Alphanumeric,
            HirType::AlphanumericEdited { .. } => DataCategory::AlphanumericEdited,
            HirType::ZonedDecimal { .. }
            | HirType::PackedDecimal { .. }
            | HirType::BinaryInt { .. }
            | HirType::FloatBinary { .. }
            | HirType::FloatDecimal { .. } => DataCategory::Numeric,
            HirType::NumericEdited { .. } => DataCategory::NumericEdited,
            HirType::National { .. } => DataCategory::National,
            HirType::NationalEdited { .. } => DataCategory::NationalEdited,
            HirType::Utf8 { .. } | HirType::Utf8Chars { .. } => DataCategory::Utf8,
            HirType::Bit { .. } => DataCategory::BooleanBit,
            HirType::Pointer | HirType::ProgramPointer => DataCategory::Pointer,
            HirType::Index => DataCategory::Index,
            HirType::ObjectRef { .. } => DataCategory::ObjectReference,
            HirType::Group { .. } => DataCategory::Group,
        }
    }

    /// Returns the grouping separator byte (`b','` when `decimal_char == b'.'`, else `b'.'`).
    #[must_use]
    pub const fn group_sep_char(&self) -> u8 {
        if self.decimal_char == b',' {
            b'.'
        } else {
            b','
        }
    }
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

/// Executes an overlap-safe `MOVE` within a shared storage buffer (such as `REDEFINES` or reference-modified `Group` slices).
///
/// Always snapshots `buf[src_range]` before writing `buf[dst_range]` when ranges overlap.
///
/// # Arguments
///
/// * `buf` - Backing Working/Local/Linkage storage byte slice.
/// * `src_spec` - Source `(byte_range, descriptor)`.
/// * `dst_spec` - Destination `(byte_range, descriptor)`.
///
/// # Errors
///
/// Returns [`CoblangError::PictureCodec`] or [`CoblangError::DecimalDomain`] if ranges are out of bounds or codecs fail.
pub fn execute_move_overlapping(
    buf: &mut [u8],
    src_spec: (Range<usize>, &MoveFieldDesc),
    dst_spec: (Range<usize>, &MoveFieldDesc),
) -> Result<()> {
    execute_move_overlapping_mode(buf, src_spec, dst_spec, OverlapMoveMode::IsoSafe)
}

/// Executes a shared-buffer `MOVE` under `mode` (`IsoSafe` snapshot vs `IbmDestructive` forward byte copy).
///
/// # Arguments
///
/// * `buf` - Backing Working/Local/Linkage storage byte slice.
/// * `src_spec` - Source `(byte_range, descriptor)`.
/// * `dst_spec` - Destination `(byte_range, descriptor)`.
/// * `mode` - [`OverlapMoveMode`] governing overlapping ranges.
///
/// # Errors
///
/// Returns [`CoblangError::PictureCodec`] or [`CoblangError::DecimalDomain`] if ranges are out of bounds or codecs fail.
pub fn execute_move_overlapping_mode(
    buf: &mut [u8],
    src_spec: (Range<usize>, &MoveFieldDesc),
    dst_spec: (Range<usize>, &MoveFieldDesc),
    mode: OverlapMoveMode,
) -> Result<()> {
    let (src_range, src_desc) = src_spec;
    let (dst_range, dst_desc) = dst_spec;
    if src_range.end > buf.len() || src_range.start > src_range.end {
        return Err(CoblangError::PictureCodec {
            picture: String::from("MOVE"),
            message: String::from("source slice range out of bounds"),
        });
    }
    if dst_range.end > buf.len() || dst_range.start > dst_range.end {
        return Err(CoblangError::PictureCodec {
            picture: String::from("MOVE"),
            message: String::from("destination slice range out of bounds"),
        });
    }
    if mode == OverlapMoveMode::IbmDestructive
        && matches!(
            dst_desc.category(),
            DataCategory::Alphanumeric | DataCategory::Alphabetic | DataCategory::Group
        )
        && matches!(
            src_desc.category(),
            DataCategory::Alphanumeric
                | DataCategory::Alphabetic
                | DataCategory::AlphanumericEdited
                | DataCategory::Group
        )
        && matches!(
            dst_desc.ty,
            HirType::Group { .. }
                | HirType::Alphanumeric {
                    justified: JustifiedSpec::Left,
                    ..
                }
                | HirType::Alphabetic {
                    justified: JustifiedSpec::Left,
                    ..
                }
        )
    {
        let src_len = src_range.len();
        let dst_len = dst_range.len();
        let copy_len = src_len.min(dst_len);
        for i in 0..copy_len {
            let b = buf.get(src_range.start + i).copied().unwrap_or(b' ');
            buf.get_mut(dst_range.start + i..=dst_range.start + i)
                .unwrap_or(&mut [])
                .fill(b);
        }
        let sp = dst_desc.overpunch.space_byte();
        buf.get_mut(dst_range.start + copy_len..dst_range.end)
            .unwrap_or(&mut [])
            .fill(sp);
        return Ok(());
    }
    let src_copy = buf.get(src_range).unwrap_or(&[]).to_vec();
    let dst_slice = buf.get_mut(dst_range).unwrap_or(&mut []);
    execute_move(
        MoveSource::Field {
            bytes: &src_copy,
            desc: src_desc,
        },
        dst_slice,
        dst_desc,
    )
}

/// Executes a category-aware `MOVE` using an explicit single- or multi-byte [`CurrencySignSpec`].
///
/// # Arguments
///
/// * `src` - [`MoveSource`] operand.
/// * `dst_bytes` - Mutable destination storage slice.
/// * `dst_desc` - Destination [`MoveFieldDesc`].
/// * `currency` - Active [`CurrencySignSpec`] (such as `"EUR "`, `" ct (EUR)"`, or `"$US"`).
///
/// # Errors
///
/// Returns [`CoblangError`] if source de-editing or destination formatting fails.
pub fn execute_move_with_currency(
    src: MoveSource<'_>,
    dst_bytes: &mut [u8],
    dst_desc: &MoveFieldDesc,
    currency: &CurrencySignSpec,
) -> Result<()> {
    let dec_opt = match src {
        MoveSource::AlphanumericLiteral(lit) | MoveSource::Utf8Literal(lit)
            if matches!(
                dst_desc.category(),
                DataCategory::Numeric | DataCategory::NumericEdited
            ) =>
        {
            Some(de_edit_to_decimal_with_currency(
                lit,
                dst_desc.decimal_char,
                currency.as_bytes(),
            )?)
        }
        MoveSource::Field { bytes, desc }
            if matches!(
                desc.ty,
                HirType::NumericEdited { .. } | HirType::Alphanumeric { .. }
            ) && matches!(
                dst_desc.category(),
                DataCategory::Numeric | DataCategory::NumericEdited
            ) =>
        {
            Some(de_edit_to_decimal_with_currency(
                bytes,
                desc.decimal_char,
                currency.as_bytes(),
            )?)
        }
        _ => None,
    };
    if let HirType::NumericEdited {
        digits,
        scale,
        sign_capability,
        edit_ops,
        blank_zero,
        ..
    } = &dst_desc.ty
    {
        let dec = match dec_opt {
            Some(d) => d,
            None => extract_decimal_source(src)?,
        };
        let meta = NumericPictureMeta {
            digits: *digits,
            scale: *scale,
            sign_capability: *sign_capability,
            blank_zero: *blank_zero,
        };
        let prog = PictureProgram::try_numeric(
            edit_ops.clone(),
            meta,
            DecimalPointKind::from_decimal_byte(dst_desc.decimal_char),
            currency.clone(),
        )?;
        let (mut enc, _) = prog.format_numeric_with_meta(
            &dec,
            meta,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
        );
        if dst_desc.overpunch == OverpunchDialect::EbcdicIbm {
            enc = transcode_bytes(
                &enc,
                Codepage::Iso8859_1,
                Codepage::Cp1140,
                UnmappedCharPolicy::Substitute('?'),
            )
            .unwrap_or(enc);
        }
        write_exact_or_prefix(dst_bytes, &enc, dst_desc.overpunch.space_byte());
        return Ok(());
    }
    if let Some(dec) = dec_opt {
        return encode_decimal_into_numeric_field(&dec, dst_bytes, dst_desc);
    }
    execute_move(src, dst_bytes, dst_desc)
}

/// Executes a full ISO COBOL category-aware `MOVE` into `dst_bytes`.
///
/// # Arguments
///
/// * `src` - [`MoveSource`] operand.
/// * `dst_bytes` - Mutable destination storage slice.
/// * `dst_desc` - Destination [`MoveFieldDesc`].
///
/// # Errors
///
/// Returns [`CoblangError`] if source numeric decoding or destination encoding fails.
pub fn execute_move(
    src: MoveSource<'_>,
    dst_bytes: &mut [u8],
    dst_desc: &MoveFieldDesc,
) -> Result<()> {
    if let HirType::Group { .. } = &dst_desc.ty {
        move_into_group(src, dst_bytes, dst_desc.overpunch.space_byte());
        return Ok(());
    }

    // Group source to elementary item: raw alphanumeric move (transcoding only for Unicode targets).
    if let MoveSource::Field { bytes, desc } = src
        && desc.category() == DataCategory::Group
    {
        if matches!(
            dst_desc.ty,
            HirType::National { .. }
                | HirType::NationalEdited { .. }
                | HirType::Utf8 { .. }
                | HirType::Utf8Chars { .. }
        ) {
            return execute_move(MoveSource::AlphanumericLiteral(bytes), dst_bytes, dst_desc);
        }
        let sp = dst_desc.overpunch.space_byte();
        move_into_group(MoveSource::AlphanumericLiteral(bytes), dst_bytes, sp);
        return Ok(());
    }

    match &dst_desc.ty {
        HirType::Alphabetic { justified, .. } | HirType::Alphanumeric { justified, .. } => {
            move_to_alphanumeric(src, dst_bytes, *justified, dst_desc)
        }
        HirType::Utf8 { .. } => move_to_utf8(src, dst_bytes, dst_bytes.len(), dst_desc),
        HirType::Utf8Chars { max_chars, .. } => {
            move_to_utf8(src, dst_bytes, *max_chars as usize, dst_desc)
        }
        HirType::AlphanumericEdited { edit_ops, .. } => {
            let raw = extract_alpha_source_bytes(src, dst_bytes.len(), dst_desc)?;
            let formatted = format_alphanumeric_edited(
                &raw,
                edit_ops,
                JustifiedSpec::Left,
                dst_desc.overpunch.space_byte(),
            );
            write_exact_or_prefix(dst_bytes, &formatted, dst_desc.overpunch.space_byte());
            Ok(())
        }
        HirType::National {
            char_len,
            justified,
        } => move_to_national(src, dst_bytes, *char_len as usize, *justified, dst_desc),
        HirType::NationalEdited { edit_ops, .. } => {
            let raw_u16 = extract_national_source_bytes(src, edit_ops.len(), dst_desc)?;
            let formatted = format_national_edited(&raw_u16, edit_ops);
            write_exact_or_prefix(dst_bytes, &formatted, 0);
            Ok(())
        }
        HirType::NumericEdited { .. }
        | HirType::ZonedDecimal { .. }
        | HirType::PackedDecimal { .. }
        | HirType::BinaryInt { .. }
        | HirType::FloatBinary { .. }
        | HirType::FloatDecimal { .. }
        | HirType::Index => {
            if let MoveSource::Field { bytes, desc } = src
                && matches!(
                    desc.ty,
                    HirType::FloatBinary { .. } | HirType::FloatDecimal { .. }
                )
            {
                if matches!(
                    dst_desc.ty,
                    HirType::FloatBinary { .. } | HirType::FloatDecimal { .. }
                ) {
                    return move_float_to_float(bytes, &desc.ty, dst_bytes, &dst_desc.ty);
                }
                if dst_desc.display_style == HirDisplayStyle::IsoPicWidth
                    && matches!(dst_desc.ty, HirType::BinaryInt { .. })
                {
                    let dec = extract_decimal_source(src)?;
                    let _ignored = store_decimal_to_field(
                        &dec,
                        dst_bytes,
                        dst_desc,
                        RoundingMode::NearestAwayFromZero,
                        HighOrderPolicy::ModuloTruncate,
                    )?;
                    return Ok(());
                }
            }
            let dec = extract_decimal_source(src)?;
            encode_decimal_into_numeric_field(&dec, dst_bytes, dst_desc)
        }
        HirType::Bit { bit_len } => move_to_bit(src, dst_bytes, *bit_len, dst_desc),
        HirType::Pointer
        | HirType::ProgramPointer
        | HirType::ObjectRef { .. }
        | HirType::Group { .. } => {
            move_raw_or_zero(src, dst_bytes);
            Ok(())
        }
    }
}

/// Decodes a numeric COBOL field (`ZonedDecimal`, `PackedDecimal`, `BinaryInt`, `FloatBinary`, `FloatDecimal`, `Index`, `Bit`) into `FixedDecimal`.
///
/// # Arguments
///
/// * `bytes` - Raw storage bytes of the field.
/// * `desc` - [`MoveFieldDesc`] describing the field.
///
/// # Errors
///
/// Returns [`CoblangError`] if the underlying storage codec detects malformed bytes or lengths.
pub fn decode_numeric_field(bytes: &[u8], desc: &MoveFieldDesc) -> Result<FixedDecimal> {
    match &desc.ty {
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            blank_zero,
        } => {
            let layout = build_zoned_layout(*digits, *scale, *sign, *blank_zero, desc.overpunch);
            decode_zoned(bytes, layout)
        }
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            unsigned_comp6,
        } => {
            let layout = build_packed_layout(*digits, *scale, *sign, *unsigned_comp6);
            decode_packed(bytes, layout)
        }
        HirType::BinaryInt {
            byte_width,
            digits,
            scale,
            sign,
            endian,
            trunc,
        } => {
            let layout = build_binary_layout(*byte_width, *digits, *scale, *sign, *endian, *trunc);
            decode_gnu_or_iso_binary(bytes, layout, desc.display_style)
        }
        HirType::FloatBinary { width } => decode_float_field(bytes, FloatFieldKind::Binary(*width)),
        HirType::FloatDecimal { width } => {
            decode_float_field(bytes, FloatFieldKind::Decimal(*width))
        }
        HirType::Index => {
            let layout = BinaryLayout {
                byte_width: u8::try_from(bytes.len().clamp(1, 16)).unwrap_or(4),
                digits: DigitCount::ONE,
                scale: ScaleFactor::ZERO,
                sign: BinarySignMode::Signed,
                byte_order: BinaryByteOrder::NativeEndian,
                trunc: BinaryTruncMode::FullBinaryRange,
            };
            decode_binary(bytes, layout)
        }
        HirType::Bit { .. } => {
            let layout = BinaryLayout {
                byte_width: u8::try_from(bytes.len().clamp(1, 16)).unwrap_or(1),
                digits: DigitCount::ONE,
                scale: ScaleFactor::ZERO,
                sign: BinarySignMode::Unsigned,
                byte_order: BinaryByteOrder::BigEndian,
                trunc: BinaryTruncMode::FullBinaryRange,
            };
            decode_binary(bytes, layout)
        }
        HirType::NumericEdited {
            scale, edit_ops, ..
        } => decode_numeric_edited_field(bytes, desc, *scale, edit_ops),
        HirType::Alphanumeric { .. } => {
            if desc.overpunch == OverpunchDialect::EbcdicIbm {
                let asc = transcode_bytes(
                    bytes,
                    Codepage::Cp1140,
                    Codepage::Iso8859_1,
                    UnmappedCharPolicy::Substitute('?'),
                )
                .unwrap_or_default();
                de_edit_to_decimal(&asc, desc.decimal_char, desc.currency_symbol)
            } else {
                de_edit_to_decimal(bytes, desc.decimal_char, desc.currency_symbol)
            }
        }
        HirType::National { .. } | HirType::NationalEdited { .. } => {
            let asc = transcode_bytes(
                bytes,
                Codepage::Utf16Le,
                Codepage::Iso8859_1,
                UnmappedCharPolicy::Substitute('?'),
            )
            .unwrap_or_default();
            de_edit_to_decimal(&asc, desc.decimal_char, desc.currency_symbol)
        }
        HirType::Utf8 { .. } => de_edit_to_decimal(bytes, desc.decimal_char, desc.currency_symbol),
        HirType::Utf8Chars { max_chars, .. } => de_edit_to_decimal(
            utf8_active_prefix(bytes, *max_chars),
            desc.decimal_char,
            desc.currency_symbol,
        ),
        other => Err(CoblangError::PictureCodec {
            picture: format!("{other:?}"),
            message: String::from("cannot decode non-numeric field as FixedDecimal"),
        }),
    }
}

/// De-edits a `NumericEdited` field, honoring implied `V` scaling and `GnuCOBOL` `DB` behavior.
///
/// # Arguments
///
/// * `bytes` - Raw display bytes of the `NumericEdited` field.
/// * `desc` - Source [`MoveFieldDesc`].
/// * `scale` - Declared `PICTURE` scale factor.
/// * `edit_ops` - Compiled `PicEditOp` slice of the `NumericEdited` field.
///
/// # Errors
///
/// Returns `CoblangError` if `de_edit_to_decimal_with_currency` or a downstream fallible operation fails.
fn decode_numeric_edited_field(
    bytes: &[u8],
    desc: &MoveFieldDesc,
    scale: ScaleFactor,
    edit_ops: &[coblang_hir::PicEditOp],
) -> Result<FixedDecimal> {
    let asc_cow = if desc.overpunch == OverpunchDialect::EbcdicIbm {
        transcode_bytes(
            bytes,
            Codepage::Cp1140,
            Codepage::Iso8859_1,
            UnmappedCharPolicy::Substitute('?'),
        )
        .unwrap_or_default()
    } else {
        bytes.to_vec()
    };
    let mut work = asc_cow;
    if desc.display_style != HirDisplayStyle::IsoPicWidth {
        let trimmed_end = work
            .iter()
            .rposition(|&b| b != b' ' && b != b'*')
            .map_or(0, |p| p + 1);
        if let Some([first, second]) = trimmed_end
            .checked_sub(2)
            .and_then(|start| work.get_mut(start..trimmed_end))
            && first.eq_ignore_ascii_case(&b'D')
            && second.eq_ignore_ascii_case(&b'B')
        {
            *first = b' ';
            *second = b' ';
        }
    }
    let cur_bytes = extract_currency_bytes_from_ops(edit_ops, desc.currency_symbol);
    let val = de_edit_to_decimal_with_currency(&work, desc.decimal_char, &cur_bytes)?;
    if !edit_ops.contains(&coblang_hir::PicEditOp::InsertDecimalPoint) && scale.get() != 0 {
        return FixedDecimal::try_new(val.mantissa(), scale.get());
    }
    Ok(val)
}

/// Extracts the active single- or multi-byte currency string encoded inside `edit_ops`,
/// falling back to `fallback_sym` when `edit_ops` contains no currency instructions.
///
/// # Arguments
///
/// * `edit_ops` - Compiled `PicEditOp` bytecode slice.
/// * `fallback_sym` - Program default single-character currency symbol.
#[must_use]
fn extract_currency_bytes_from_ops(
    edit_ops: &[coblang_hir::PicEditOp],
    fallback_sym: char,
) -> Vec<u8> {
    let mut fixed = Vec::new();
    let mut float_prefix = Vec::new();
    for &op in edit_ops {
        match op {
            coblang_hir::PicEditOp::FixedCurrency(ch) => {
                if let Ok(b) = u8::try_from(u32::from(ch)) {
                    fixed.push(b);
                } else {
                    let mut buf = [0_u8; 4];
                    fixed.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
            }
            coblang_hir::PicEditOp::FloatingCurrencyPrefixByte(b) => float_prefix.push(b),
            coblang_hir::PicEditOp::FloatingCurrency(ch) => {
                if let Ok(b) = u8::try_from(u32::from(ch)) {
                    float_prefix.push(b);
                } else {
                    let mut buf = [0_u8; 4];
                    float_prefix.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                return float_prefix;
            }
            _ => {}
        }
    }
    if !fixed.is_empty() {
        return fixed;
    }
    let mut buf = [0_u8; 4];
    fallback_sym.encode_utf8(&mut buf).as_bytes().to_vec()
}

/// Strongly-typed floating-point width selector for [`decode_float_field`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FloatFieldKind {
    /// IEEE-754 binary floating-point (`COMP-1`, `COMP-2`, `FLOAT-EXTENDED`).
    Binary(FloatBinaryWidth),
    /// IEEE-754 decimal floating-point (`FLOAT-DECIMAL-16`, `FLOAT-DECIMAL-34`).
    Decimal(FloatDecimalWidth),
}

/// Decodes a `FloatBinary` or `FloatDecimal` field into a [`FixedDecimal`].
///
/// # Arguments
///
/// * `bytes` - Raw IEEE-754 storage bytes.
/// * `kind` - Floating-point width variant.
///
/// # Errors
///
/// Returns `CoblangError::DecimalDomain` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn decode_float_field(bytes: &[u8], kind: FloatFieldKind) -> Result<FixedDecimal> {
    match kind {
        FloatFieldKind::Binary(FloatBinaryWidth::Bits32) => {
            let arr: [u8; 4] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FloatBinaryCodec,
                    message: format!("expected 4 bytes, found {}", bytes.len()),
                })?;
            Ok(decode_comp1_ne(arr, 18, RoundingMode::NearestEven)?.0)
        }
        FloatFieldKind::Binary(FloatBinaryWidth::Bits64) => {
            let arr: [u8; 8] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FloatBinaryCodec,
                    message: format!("expected 8 bytes, found {}", bytes.len()),
                })?;
            Ok(decode_comp2_ne(arr, 18, RoundingMode::NearestEven)?.0)
        }
        FloatFieldKind::Binary(FloatBinaryWidth::Bits128) => {
            let arr: [u8; 16] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FloatBinaryCodec,
                    message: format!("expected 16 bytes, found {}", bytes.len()),
                })?;
            Ok(FloatBinary128::from_ne_bytes(arr)
                .to_fixed_decimal(34, RoundingMode::NearestEven)?
                .0)
        }
        FloatFieldKind::Decimal(FloatDecimalWidth::Decimal64) => {
            let arr: [u8; 8] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FloatDecimalCodec,
                    message: format!("expected 8 bytes, found {}", bytes.len()),
                })?;
            Decimal64Bid::from_ne_bytes(arr).to_fixed_decimal()
        }
        FloatFieldKind::Decimal(FloatDecimalWidth::Decimal128) => {
            let arr: [u8; 16] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FloatDecimalCodec,
                    message: format!("expected 16 bytes, found {}", bytes.len()),
                })?;
            Decimal128Bid::from_ne_bytes(arr).to_fixed_decimal()
        }
    }
}

/// Converts directly between IEEE-754 binary/decimal floating-point representations without `FixedDecimal` clamping.
///
/// # Arguments
///
/// * `src_bytes` - Source float storage bytes.
/// * `src_ty` - Source float [`HirType`].
/// * `dst_bytes` - Mutable destination storage bytes.
/// * `dst_ty` - Destination float [`HirType`].
///
/// # Errors
///
/// Returns `CoblangError::DecimalDomain` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn move_float_to_float(
    src_bytes: &[u8],
    src_ty: &HirType,
    dst_bytes: &mut [u8],
    dst_ty: &HirType,
) -> Result<()> {
    if src_ty == dst_ty && src_bytes.len() == dst_bytes.len() {
        dst_bytes.copy_from_slice(src_bytes);
        return Ok(());
    }
    if let (HirType::FloatBinary { width: src_w }, HirType::FloatBinary { width: dst_w }) =
        (src_ty, dst_ty)
    {
        return move_binary_float_to_binary_float(src_bytes, *src_w, dst_bytes, *dst_w);
    }
    match (src_ty, dst_ty) {
        (
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal64,
            },
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal128,
            },
        ) => {
            let arr: [u8; 8] =
                src_bytes
                    .try_into()
                    .map_err(|_err| CoblangError::DecimalDomain {
                        operation: coblang_common::DecimalOpKind::MoveNumeric,
                        message: String::from("invalid FLOAT-DECIMAL-16 length"),
                    })?;
            let d128 = Decimal128Bid::from_decimal64(Decimal64Bid::from_ne_bytes(arr))?;
            write_exact_or_prefix(dst_bytes, &d128.to_ne_bytes(), 0);
            Ok(())
        }
        (
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal128,
            },
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal64,
            },
        ) => {
            let arr: [u8; 16] =
                src_bytes
                    .try_into()
                    .map_err(|_err| CoblangError::DecimalDomain {
                        operation: coblang_common::DecimalOpKind::MoveNumeric,
                        message: String::from("invalid FLOAT-DECIMAL-34 length"),
                    })?;
            let (d64, _) =
                Decimal128Bid::from_ne_bytes(arr).to_decimal64(RoundingMode::Truncation)?;
            write_exact_or_prefix(dst_bytes, &d64.to_ne_bytes(), 0);
            Ok(())
        }
        _ => {
            let sci = format_float_as_ascii(src_bytes, src_ty)?;
            encode_ascii_into_float_field(&sci, dst_bytes, dst_ty)
        }
    }
}

/// Converts between `COMP-1`, `COMP-2`, and `FLOAT-EXTENDED` binary floats directly.
///
/// # Arguments
///
/// * `src_bytes` - Source binary float storage bytes.
/// * `src_w` - Source [`FloatBinaryWidth`].
/// * `dst_bytes` - Mutable destination storage bytes.
/// * `dst_w` - Destination [`FloatBinaryWidth`].
///
/// # Errors
///
/// Returns `CoblangError::DecimalDomain` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn move_binary_float_to_binary_float(
    src_bytes: &[u8],
    src_w: FloatBinaryWidth,
    dst_bytes: &mut [u8],
    dst_w: FloatBinaryWidth,
) -> Result<()> {
    let f64_val = match src_w {
        FloatBinaryWidth::Bits32 => {
            let arr: [u8; 4] =
                src_bytes
                    .try_into()
                    .map_err(|_err| CoblangError::DecimalDomain {
                        operation: coblang_common::DecimalOpKind::MoveNumeric,
                        message: String::from("invalid COMP-1 length"),
                    })?;
            f64::from(f32::from_ne_bytes(arr))
        }
        FloatBinaryWidth::Bits64 => {
            let arr: [u8; 8] =
                src_bytes
                    .try_into()
                    .map_err(|_err| CoblangError::DecimalDomain {
                        operation: coblang_common::DecimalOpKind::MoveNumeric,
                        message: String::from("invalid COMP-2 length"),
                    })?;
            f64::from_ne_bytes(arr)
        }
        FloatBinaryWidth::Bits128 => {
            let arr: [u8; 16] =
                src_bytes
                    .try_into()
                    .map_err(|_err| CoblangError::DecimalDomain {
                        operation: coblang_common::DecimalOpKind::MoveNumeric,
                        message: String::from("invalid FLOAT-EXTENDED length"),
                    })?;
            FloatBinary128::from_ne_bytes(arr).to_f64()?
        }
    };
    match dst_w {
        FloatBinaryWidth::Bits32 => {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "COBOL MOVE to COMP-1 narrows f64 to IEEE binary32."
            )]
            let f32_val = f64_val as f32;
            write_exact_or_prefix(dst_bytes, &f32_val.to_ne_bytes(), 0);
        }
        FloatBinaryWidth::Bits64 => {
            write_exact_or_prefix(dst_bytes, &f64_val.to_ne_bytes(), 0);
        }
        FloatBinaryWidth::Bits128 => {
            let b128 = FloatBinary128::from_f64(f64_val)?;
            write_exact_or_prefix(dst_bytes, &b128.to_ne_bytes(), 0);
        }
    }
    Ok(())
}

/// Formats any float field into canonical `'.'`-decimal scientific ASCII for cross-radix float conversion.
///
/// # Arguments
///
/// * `bytes` - Source float storage bytes.
/// * `ty` - Source float [`HirType`].
///
/// # Errors
///
/// Returns `CoblangError::DecimalDomain` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn format_float_as_ascii(bytes: &[u8], ty: &HirType) -> Result<String> {
    let raw = match ty {
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits32,
        } => {
            let arr: [u8; 4] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: String::from("invalid COMP-1 length"),
                })?;
            format_f32_general(f32::from_ne_bytes(arr), 10, 2, b'.')
        }
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        } => {
            let arr: [u8; 8] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: String::from("invalid COMP-2 length"),
                })?;
            format_f64_general(f64::from_ne_bytes(arr), 18, 2, b'.')
        }
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits128,
        } => {
            let arr: [u8; 16] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: String::from("invalid FLOAT-EXTENDED length"),
                })?;
            FloatBinary128::from_ne_bytes(arr).format_general(37, 2, b'.')?
        }
        HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal64,
        } => {
            let arr: [u8; 8] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: String::from("invalid FLOAT-DECIMAL-16 length"),
                })?;
            Decimal64Bid::from_ne_bytes(arr).format_general(2, b'.')?
        }
        _ => {
            let arr: [u8; 16] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: String::from("invalid FLOAT-DECIMAL-34 length"),
                })?;
            Decimal128Bid::from_ne_bytes(arr).format_general(2, b'.')?
        }
    };
    Ok(String::from_utf8_lossy(&raw).into_owned())
}

/// Parses scientific/decimal `text` directly into `dst_bytes` for any `FloatBinary` or `FloatDecimal` [`HirType`].
///
/// # Arguments
///
/// * `text` - Scientific or decimal literal string.
/// * `dst_bytes` - Mutable destination float storage slice.
/// * `dst_ty` - Destination float [`HirType`].
///
/// # Errors
///
/// Returns [`CoblangError::DecimalDomain`] if `text` is syntactically invalid or overflows `dst_ty`.
pub fn encode_ascii_into_float_field(
    text: &str,
    dst_bytes: &mut [u8],
    dst_ty: &HirType,
) -> Result<()> {
    let norm = text.trim().replace(',', ".");
    match dst_ty {
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits32,
        } => {
            let v: f32 = norm.parse().map_err(|_err| CoblangError::DecimalDomain {
                operation: coblang_common::DecimalOpKind::FloatBinaryCodec,
                message: format!("invalid float literal `{text}`"),
            })?;
            write_exact_or_prefix(dst_bytes, &v.to_ne_bytes(), 0);
        }
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        } => {
            let v: f64 = norm.parse().map_err(|_err| CoblangError::DecimalDomain {
                operation: coblang_common::DecimalOpKind::FloatBinaryCodec,
                message: format!("invalid float literal `{text}`"),
            })?;
            write_exact_or_prefix(dst_bytes, &v.to_ne_bytes(), 0);
        }
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits128,
        } => {
            let b128 = FloatBinary128::parse_str(&norm)?;
            write_exact_or_prefix(dst_bytes, &b128.to_ne_bytes(), 0);
        }
        HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal64,
        } => {
            let (d64, _) = Decimal64Bid::parse_str(&norm, RoundingMode::NearestEven)?;
            write_exact_or_prefix(dst_bytes, &d64.to_ne_bytes(), 0);
        }
        _ => {
            let (d128, _) = Decimal128Bid::parse_str(&norm, RoundingMode::NearestEven)?;
            write_exact_or_prefix(dst_bytes, &d128.to_ne_bytes(), 0);
        }
    }
    Ok(())
}

/// Formats a `ZonedDecimal` field into display output bytes for `DISPLAY`.
///
/// # Arguments
///
/// * `bytes` - Raw storage bytes of the field.
/// * `desc` - [`MoveFieldDesc`] of the field.
/// * `digits` - Total `PICTURE` digit count.
/// * `scale` - Decimal scale factor.
/// * `sign` - [`NumericSignSpec`].
/// * `blank_zero` - [`BlankZeroSpec`].
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
fn format_zoned_for_display(
    bytes: &[u8],
    desc: &MoveFieldDesc,
    digits: DigitCount,
    scale: ScaleFactor,
    sign: NumericSignSpec,
    blank_zero: BlankZeroSpec,
) -> Result<Vec<u8>> {
    let sp = desc.overpunch.space_byte();
    if blank_zero == BlankZeroSpec::BlankWhenZero && bytes.iter().all(|&b| b == sp) {
        return Ok(vec![b' '; bytes.len()]);
    }
    if desc.display_style == HirDisplayStyle::GnuHardwareWidth {
        return Ok(bytes.to_vec());
    }
    let val = match decode_numeric_field(bytes, desc) {
        Ok(v) => v,
        Err(err) if desc.display_style != HirDisplayStyle::IsoPicWidth => return Err(err),
        Err(_) => {
            let nul_trimmed = bytes.split(|&b| b == 0).next().unwrap_or(bytes);
            return if desc.overpunch == OverpunchDialect::EbcdicIbm {
                transcode_bytes(
                    nul_trimmed,
                    Codepage::Cp1140,
                    Codepage::Iso8859_1,
                    UnmappedCharPolicy::Substitute('?'),
                )
            } else {
                Ok(nul_trimmed.to_vec())
            };
        }
    };
    if sign == NumericSignSpec::SeparateTrailing {
        let mut formatted = format_fixed_decimal_cobol_display(
            &val,
            digits.get(),
            scale.get(),
            false,
            desc.decimal_char,
        );
        formatted.push(if val.is_negative() { b'-' } else { b'+' });
        return Ok(formatted);
    }
    let is_signed = !matches!(sign, NumericSignSpec::Unsigned);
    Ok(format_fixed_decimal_cobol_display(
        &val,
        digits.get(),
        scale.get(),
        is_signed,
        desc.decimal_char,
    ))
}

/// Formats a stored COBOL field into display output bytes for `DISPLAY`.
///
/// # Arguments
///
/// * `bytes` - Raw storage bytes of the field.
/// * `desc` - [`MoveFieldDesc`] of the field.
///
/// # Errors
///
/// Returns [`CoblangError`] if numeric decoding fails.
pub fn format_field_for_display(bytes: &[u8], desc: &MoveFieldDesc) -> Result<Vec<u8>> {
    match &desc.ty {
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            blank_zero,
        } => format_zoned_for_display(bytes, desc, *digits, *scale, *sign, *blank_zero),
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            ..
        } => {
            let val = decode_numeric_field(bytes, desc)?;
            let disp_scale = if desc.display_style == HirDisplayStyle::GnuHardwareWidth {
                0
            } else {
                scale.get()
            };
            Ok(format_fixed_decimal_cobol_display(
                &val,
                digits.get(),
                disp_scale,
                *sign == Signedness::Signed,
                desc.decimal_char,
            ))
        }
        HirType::BinaryInt {
            byte_width,
            digits,
            scale,
            sign,
            endian,
            trunc,
        } => format_binary_int_for_display(
            bytes,
            desc,
            BinaryIntDisplaySpec {
                byte_width: *byte_width,
                digits: *digits,
                scale: *scale,
                sign: *sign,
                endian: *endian,
                trunc: *trunc,
            },
        ),
        HirType::FloatBinary { width } => format_binary_float_for_display(bytes, *width, desc),
        HirType::FloatDecimal { width } => format_decimal_float_for_display(bytes, *width, desc),
        HirType::Index => {
            if desc.display_style == HirDisplayStyle::IsoPicWidth
                && let Ok(raw) = <[u8; 8]>::try_from(bytes)
            {
                return Ok(u64::from_ne_bytes(raw).to_string().into_bytes());
            }
            let val = decode_numeric_field(bytes, desc)?;
            Ok(val.to_string().into_bytes())
        }
        HirType::Bit { bit_len } => Ok(format_bit_field_display(bytes, *bit_len)),
        HirType::Pointer | HirType::ProgramPointer | HirType::ObjectRef { .. } => {
            Ok(format_pointer_for_display(bytes))
        }
        HirType::National { .. } | HirType::NationalEdited { .. } => transcode_bytes(
            bytes,
            Codepage::Utf16Le,
            Codepage::Utf8,
            UnmappedCharPolicy::Substitute('\u{FFFD}'),
        ),
        HirType::Utf8 { .. } => Ok(bytes.to_vec()),
        HirType::Utf8Chars { max_chars, .. } => Ok(utf8_active_prefix(bytes, *max_chars).to_vec()),
        _ => {
            let eff = if desc.display_style == HirDisplayStyle::IsoPicWidth {
                bytes.split(|&b| b == 0).next().unwrap_or(bytes)
            } else {
                bytes
            };
            if desc.overpunch == OverpunchDialect::EbcdicIbm {
                transcode_bytes(
                    eff,
                    Codepage::Cp1140,
                    Codepage::Iso8859_1,
                    UnmappedCharPolicy::Substitute('?'),
                )
            } else {
                Ok(eff.to_vec())
            }
        }
    }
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

/// Formats a binary integer (`BINARY`, `COMP`, `COMP-4`, `COMP-5`, `COMP-X`) for `DISPLAY`.
///
/// # Arguments
///
/// * `bytes` - Raw binary integer storage bytes.
/// * `desc` - Field [`MoveFieldDesc`].
/// * `spec` - Unpacked [`BinaryIntDisplaySpec`] storage and `PICTURE` attributes.
///
/// # Errors
///
/// Returns `CoblangError` if `decode_numeric_field` or a downstream fallible operation fails.
fn format_binary_int_for_display(
    bytes: &[u8],
    desc: &MoveFieldDesc,
    spec: BinaryIntDisplaySpec,
) -> Result<Vec<u8>> {
    let BinaryIntDisplaySpec {
        byte_width,
        digits,
        scale,
        sign,
        endian,
        trunc,
    } = spec;
    let val = decode_numeric_field(bytes, desc)?;
    if endian == BinaryEndianness::Native
        && trunc == TruncationPolicy::FullBinaryRange
        && byte_width > 8
        && scale.get() == 0
    {
        return Ok(val.to_string().into_bytes());
    }
    let (disp_digits, disp_scale) = match (desc.display_style, trunc) {
        (HirDisplayStyle::GnuHardwareWidth, _) => (hw_display_digits(byte_width), 0),
        (HirDisplayStyle::IsoPicWidth, _)
        | (
            HirDisplayStyle::GnuPrettyWidth,
            TruncationPolicy::TruncateToPic | TruncationPolicy::BinaryNoTrunc,
        ) => (digits.get(), scale.get()),
        (HirDisplayStyle::GnuPrettyWidth, TruncationPolicy::FullBinaryRange) => {
            let has_p_scaling = scale.get() < 0 || scale.get() > i16::from(digits.get());
            let eff_scale = if has_p_scaling { 0 } else { scale.get() };
            let w = if endian == BinaryEndianness::BigEndian {
                digits.get()
            } else {
                hw_display_digits(byte_width)
            };
            (w, eff_scale)
        }
    };
    Ok(format_fixed_decimal_cobol_display(
        &val,
        disp_digits,
        disp_scale,
        sign == Signedness::Signed,
        desc.decimal_char,
    ))
}

/// Formats an 8-byte native pointer or object reference as `0x<16-hex>`.
///
/// # Arguments
///
/// * `bytes` - Raw pointer storage bytes.
#[must_use]
fn format_pointer_for_display(bytes: &[u8]) -> Vec<u8> {
    let mut raw = [0_u8; 8];
    for (dst_b, &src_b) in raw.iter_mut().zip(bytes.iter()) {
        *dst_b = src_b;
    }
    format!("0x{:016x}", u64::from_ne_bytes(raw)).into_bytes()
}

/// Formats an IEEE-754 binary float (`COMP-1`, `COMP-2`, `FLOAT-EXTENDED`) for `DISPLAY`.
///
/// # Arguments
///
/// * `bytes` - Raw IEEE-754 storage bytes.
/// * `width` - [`FloatBinaryWidth`] variant.
/// * `desc` - Field [`MoveFieldDesc`].
///
/// # Errors
///
/// Returns `CoblangError::DecimalDomain` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn format_binary_float_for_display(
    bytes: &[u8],
    width: FloatBinaryWidth,
    desc: &MoveFieldDesc,
) -> Result<Vec<u8>> {
    let is_iso = desc.display_style == HirDisplayStyle::IsoPicWidth;
    let min_exp = if is_iso { 2 } else { 1 };
    match width {
        FloatBinaryWidth::Bits32 => {
            let arr: [u8; 4] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: format!("expected 4 bytes, found {}", bytes.len()),
                })?;
            let v = f32::from_ne_bytes(arr);
            if !v.is_finite() {
                return Err(CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: format!("non-finite IEEE float `{v}`"),
                });
            }
            Ok(format_f32_general(
                v,
                if is_iso { 10 } else { 8 },
                min_exp,
                desc.decimal_char,
            ))
        }
        FloatBinaryWidth::Bits64 => {
            let arr: [u8; 8] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: format!("expected 8 bytes, found {}", bytes.len()),
                })?;
            let v = f64::from_ne_bytes(arr);
            if !v.is_finite() {
                return Err(CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: format!("non-finite IEEE float `{v}`"),
                });
            }
            Ok(format_f64_general(
                v,
                if is_iso { 18 } else { 16 },
                min_exp,
                desc.decimal_char,
            ))
        }
        FloatBinaryWidth::Bits128 => {
            let arr: [u8; 16] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: format!("expected 16 bytes, found {}", bytes.len()),
                })?;
            FloatBinary128::from_ne_bytes(arr).format_general(
                if is_iso { 37 } else { 34 },
                min_exp,
                desc.decimal_char,
            )
        }
    }
}

/// Formats an IEEE-754-2008 decimal float (`FLOAT-DECIMAL-16`, `FLOAT-DECIMAL-34`) for `DISPLAY`.
///
/// # Arguments
///
/// * `bytes` - Raw BID64 or BID128 storage bytes.
/// * `width` - [`FloatDecimalWidth`] variant.
/// * `desc` - Field [`MoveFieldDesc`].
///
/// # Errors
///
/// Returns `CoblangError::DecimalDomain` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn format_decimal_float_for_display(
    bytes: &[u8],
    width: FloatDecimalWidth,
    desc: &MoveFieldDesc,
) -> Result<Vec<u8>> {
    let min_exp = if desc.display_style == HirDisplayStyle::IsoPicWidth {
        2
    } else {
        1
    };
    match width {
        FloatDecimalWidth::Decimal64 => {
            let arr: [u8; 8] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: format!("expected 8 bytes, found {}", bytes.len()),
                })?;
            Decimal64Bid::from_ne_bytes(arr).format_general(min_exp, desc.decimal_char)
        }
        FloatDecimalWidth::Decimal128 => {
            let arr: [u8; 16] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: format!("expected 16 bytes, found {}", bytes.len()),
                })?;
            Decimal128Bid::from_ne_bytes(arr).format_general(min_exp, desc.decimal_char)
        }
    }
}

/// Formats `COMP-1` (`-.9(8)E-99`) or `COMP-2` (`-.9(17)E-99`) in IBM Enterprise COBOL external float format.
///
/// # Arguments
///
/// * `bytes` - Raw `COMP-1` or `COMP-2` storage bytes.
/// * `width` - [`FloatBinaryWidth`] variant.
/// * `dec_char` - Active decimal point byte.
///
/// # Errors
///
/// Returns [`CoblangError::DecimalDomain`] if `bytes` does not match `width`.
pub fn format_float_for_ibm_display(
    bytes: &[u8],
    width: FloatBinaryWidth,
    dec_char: u8,
) -> Result<Vec<u8>> {
    match width {
        FloatBinaryWidth::Bits32 => {
            let arr: [u8; 4] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: format!("expected 4 bytes, found {}", bytes.len()),
                })?;
            Ok(format_f64_ibm_hfp(
                f64::from(f32::from_ne_bytes(arr)),
                8,
                dec_char,
            ))
        }
        FloatBinaryWidth::Bits64 => {
            let arr: [u8; 8] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: format!("expected 8 bytes, found {}", bytes.len()),
                })?;
            Ok(format_f64_ibm_hfp(f64::from_ne_bytes(arr), 17, dec_char))
        }
        FloatBinaryWidth::Bits128 => {
            let arr: [u8; 16] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: format!("expected 16 bytes, found {}", bytes.len()),
                })?;
            FloatBinary128::from_ne_bytes(arr).format_general(37, 2, dec_char)
        }
    }
}

/// Returns standard `GnuCOBOL` hardware display digit width for `COMP-5` / `-fnotrunc` binary integers.
///
/// # Arguments
///
/// * `byte_width` - Storage byte width (`1..=16`).
#[must_use]
const fn hw_display_digits(byte_width: u8) -> u8 {
    match byte_width {
        1 => 3,
        2 => 5,
        3 => 8,
        4 => 10,
        5 => 13,
        6 => 15,
        7 => 17,
        8 => 20,
        _ => 38,
    }
}

/// Formats `val` using `GnuCOBOL` / ISO COBOL `DISPLAY` conventions (`+000`, `-123`, `.000128`, `091000`).
///
/// # Arguments
///
/// * `val` - Decoded `FixedDecimal`.
/// * `pic_digits` - Declared or hardware display digit width.
/// * `scale` - Scale factor (`-38..=38`).
/// * `is_signed` - Whether a leading `'+'` / `'-'` sign is emitted.
/// * `dec_ch` - Decimal point byte (`b'.'` or `b','`).
#[must_use]
fn format_fixed_decimal_cobol_display(
    val: &FixedDecimal,
    pic_digits: u8,
    scale: i16,
    is_signed: bool,
    dec_ch: u8,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(usize::from(pic_digits) + 4);
    if is_signed {
        out.push(if val.is_negative() { b'-' } else { b'+' });
    }
    let raw = val.mantissa().magnitude().to_decimal_digits();
    let d_len = usize::from(pic_digits);
    let mut aligned = vec![b'0'; d_len];
    let copy_len = raw.len().min(d_len);
    let src_start = raw.len() - copy_len;
    let dst_start = d_len - copy_len;
    for (slot, &b) in aligned
        .get_mut(dst_start..)
        .unwrap_or(&mut [])
        .iter_mut()
        .zip(raw.get(src_start..).unwrap_or(&[]))
    {
        *slot = b;
    }

    if scale <= 0 {
        out.extend_from_slice(&aligned);
        let trailing_zeros = usize::try_from(-scale).unwrap_or(0);
        out.extend(core::iter::repeat_n(b'0', trailing_zeros));
        return out;
    }

    let frac_len = usize::try_from(scale).unwrap_or(0);
    if frac_len >= d_len {
        out.push(dec_ch);
        out.extend(core::iter::repeat_n(b'0', frac_len - d_len));
        out.extend_from_slice(&aligned);
    } else {
        let split = d_len - frac_len;
        out.extend_from_slice(aligned.get(..split).unwrap_or(&[]));
        out.push(dec_ch);
        out.extend_from_slice(aligned.get(split..).unwrap_or(&[]));
    }
    out
}

/// Moves `src` into a `Group` destination using alphanumeric left-justified padding or figurative fill.
///
/// # Arguments
///
/// * `src` - Source operand.
/// * `dst_bytes` - Group byte slice.
/// * `space_byte` - Space pad byte.
fn move_into_group(src: MoveSource<'_>, dst_bytes: &mut [u8], space_byte: u8) {
    match src {
        MoveSource::Figurative(fig) => fill_figurative(dst_bytes, &fig, space_byte),
        MoveSource::AlphanumericLiteral(lit)
        | MoveSource::NationalLiteralUtf16Le(lit)
        | MoveSource::Utf8Literal(lit) => {
            let formatted =
                format_alphanumeric(lit, dst_bytes.len(), JustifiedSpec::Left, space_byte);
            dst_bytes.copy_from_slice(&formatted);
        }
        MoveSource::Field { bytes, .. } => {
            let formatted =
                format_alphanumeric(bytes, dst_bytes.len(), JustifiedSpec::Left, space_byte);
            dst_bytes.copy_from_slice(&formatted);
        }
        MoveSource::Decimal(dec) => {
            let text = dec.abs().to_string();
            let formatted = format_alphanumeric(
                text.as_bytes(),
                dst_bytes.len(),
                JustifiedSpec::Left,
                space_byte,
            );
            dst_bytes.copy_from_slice(&formatted);
        }
    }
}

/// Moves `src` into a `USAGE UTF-8` destination with Unicode scalar-boundary truncation and `0x20` padding.
///
/// # Arguments
///
/// * `src` - Source operand.
/// * `dst_bytes` - Destination byte slice.
/// * `dst_desc` - Destination descriptor.
///
/// # Errors
///
/// Returns `CoblangError` if `transcode_bytes` or a downstream fallible operation fails.
/// Moves `src` into a `USAGE UTF-8` destination with Unicode scalar-boundary truncation and `0x20` padding.
///
/// # Arguments
///
/// * `src` - Source operand.
/// * `dst_bytes` - Destination UTF-8 storage slice.
/// * `max_chars` - Maximum Unicode scalar character count (`dst_bytes.len()` for fixed-byte `Utf8`, `n` for `PIC U(n)`).
/// * `dst_desc` - Destination descriptor.
///
/// # Errors
///
/// Returns `CoblangError` if `transcode_bytes` or a downstream fallible operation fails.
fn move_to_utf8(
    src: MoveSource<'_>,
    dst_bytes: &mut [u8],
    max_chars: usize,
    dst_desc: &MoveFieldDesc,
) -> Result<()> {
    if let MoveSource::Figurative(fig) = src {
        dst_bytes.fill(b' ');
        let active_len = max_chars.min(dst_bytes.len());
        fill_figurative(
            dst_bytes.get_mut(..active_len).unwrap_or(&mut []),
            &fig,
            b' ',
        );
        return Ok(());
    }
    let raw = match src {
        MoveSource::NationalLiteralUtf16Le(u16_le) => transcode_bytes(
            u16_le,
            Codepage::Utf16Le,
            Codepage::Utf8,
            UnmappedCharPolicy::StrictError,
        )?,
        MoveSource::Utf8Literal(u8_lit) => u8_lit.to_vec(),
        MoveSource::Field { bytes, desc }
            if matches!(
                desc.category(),
                DataCategory::National | DataCategory::NationalEdited
            ) =>
        {
            transcode_bytes(
                bytes,
                Codepage::Utf16Le,
                Codepage::Utf8,
                UnmappedCharPolicy::StrictError,
            )?
        }
        MoveSource::Field { bytes, desc }
            if desc.overpunch == OverpunchDialect::EbcdicIbm
                && desc.category() != DataCategory::Numeric =>
        {
            transcode_bytes(
                bytes,
                Codepage::Cp1140,
                Codepage::Utf8,
                UnmappedCharPolicy::Substitute('\u{FFFD}'),
            )
            .unwrap_or_default()
        }
        _ => extract_alpha_source_bytes(src, max_chars.min(dst_bytes.len()), dst_desc)?,
    };
    let formatted = if max_chars >= dst_bytes.len() {
        pad_or_truncate_utf8_bytes_lossless(&raw, dst_bytes.len(), Justification::Left)
    } else {
        pad_or_truncate_utf8_chars_lossless(&raw, max_chars, dst_bytes.len(), Justification::Left)
    };
    dst_bytes.copy_from_slice(&formatted);
    Ok(())
}

/// Moves `src` into an `Alphabetic` or `Alphanumeric` destination.
///
/// # Arguments
///
/// * `src` - Source operand.
/// * `dst_bytes` - Destination byte slice.
/// * `justified` - Left or Right justification.
/// * `dst_desc` - Destination descriptor.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
fn move_to_alphanumeric(
    src: MoveSource<'_>,
    dst_bytes: &mut [u8],
    justified: JustifiedSpec,
    dst_desc: &MoveFieldDesc,
) -> Result<()> {
    let sp = dst_desc.overpunch.space_byte();
    if let MoveSource::Figurative(fig) = src {
        fill_figurative(dst_bytes, &fig, sp);
        return Ok(());
    }
    let raw = extract_alpha_source_bytes(src, dst_bytes.len(), dst_desc)?;
    let formatted = format_alphanumeric(&raw, dst_bytes.len(), justified, sp);
    dst_bytes.copy_from_slice(&formatted);
    Ok(())
}

/// Extracts unedited alphanumeric byte representation from `src` (including integer-to-alphanumeric conversion).
///
/// # Arguments
///
/// * `src` - Source operand.
/// * `target_len` - Destination slot count (used for figurative tiling).
/// * `dst_desc` - Destination descriptor.
///
/// # Errors
///
/// Returns `CoblangError` if `rescale` or a downstream fallible operation fails.
fn extract_alpha_source_bytes(
    src: MoveSource<'_>,
    target_len: usize,
    dst_desc: &MoveFieldDesc,
) -> Result<Vec<u8>> {
    let sp = dst_desc.overpunch.space_byte();
    match src {
        MoveSource::AlphanumericLiteral(lit) | MoveSource::Utf8Literal(lit) => Ok(lit.to_vec()),
        MoveSource::NationalLiteralUtf16Le(u16_le) => {
            let dst_cp = if dst_desc.overpunch == OverpunchDialect::EbcdicIbm {
                Codepage::Cp1140
            } else {
                Codepage::Iso8859_1
            };
            Ok(transcode_bytes(
                u16_le,
                Codepage::Utf16Le,
                dst_cp,
                UnmappedCharPolicy::Substitute('?'),
            )
            .unwrap_or_default())
        }
        MoveSource::Figurative(fig) => {
            let mut buf = vec![sp; target_len];
            fill_figurative(&mut buf, &fig, sp);
            Ok(buf)
        }
        MoveSource::Decimal(dec) => {
            let (int_dec, _) =
                dec.rescale_scale_factor(ScaleFactor::ZERO, RoundingMode::Truncation);
            let mut digs = int_dec.mantissa().magnitude().to_decimal_digits();
            if dst_desc.overpunch == OverpunchDialect::EbcdicIbm {
                digs = transcode_bytes(
                    &digs,
                    Codepage::Iso8859_1,
                    Codepage::Cp1140,
                    UnmappedCharPolicy::Substitute('?'),
                )
                .unwrap_or(digs);
            }
            Ok(digs)
        }
        MoveSource::Field { bytes, desc } => match desc.category() {
            DataCategory::Numeric | DataCategory::Index => {
                extract_numeric_field_as_alpha_digits(bytes, desc, dst_desc)
            }
            DataCategory::National | DataCategory::NationalEdited => {
                let dst_cp = if dst_desc.overpunch == OverpunchDialect::EbcdicIbm {
                    Codepage::Cp1140
                } else {
                    Codepage::Iso8859_1
                };
                Ok(transcode_bytes(
                    bytes,
                    Codepage::Utf16Le,
                    dst_cp,
                    UnmappedCharPolicy::Substitute('?'),
                )
                .unwrap_or_default())
            }
            _ => {
                if let HirType::Utf8Chars { max_chars, .. } = desc.ty {
                    Ok(utf8_active_prefix(bytes, max_chars).to_vec())
                } else {
                    Ok(bytes.to_vec())
                }
            }
        },
    }
}

/// Extracts a numeric source field's integer digits for an alphanumeric `MOVE`.
///
/// # Arguments
///
/// * `bytes` - Source numeric field bytes.
/// * `desc` - Source numeric field descriptor.
/// * `dst_desc` - Destination alphanumeric field descriptor.
///
/// # Errors
///
/// Returns `CoblangError` if `decode_numeric_field`, `rescale` or a downstream fallible operation fails.
fn extract_numeric_field_as_alpha_digits(
    bytes: &[u8],
    desc: &MoveFieldDesc,
    dst_desc: &MoveFieldDesc,
) -> Result<Vec<u8>> {
    if let HirType::ZonedDecimal {
        scale,
        sign: NumericSignSpec::Unsigned,
        ..
    } = desc.ty
        && scale.get() == 0
        && (desc.overpunch == OverpunchDialect::EbcdicIbm)
            == (dst_desc.overpunch == OverpunchDialect::EbcdicIbm)
    {
        return Ok(bytes.to_vec());
    }
    let decoded = decode_numeric_field(bytes, desc)?;
    let raw_digits = if decoded.scale() >= 0
        && !matches!(
            desc.ty,
            HirType::FloatBinary { .. } | HirType::FloatDecimal { .. }
        ) {
        decoded.mantissa().magnitude().to_decimal_digits()
    } else {
        let (int_dec, _) =
            decoded.rescale_scale_factor(ScaleFactor::ZERO, RoundingMode::Truncation);
        int_dec.mantissa().magnitude().to_decimal_digits()
    };
    let digits_width = numeric_pic_digits(&desc.ty);
    let mut padded = vec![b'0'; digits_width];
    let copy_len = raw_digits.len().min(digits_width);
    let s_off = raw_digits.len() - copy_len;
    let d_off = digits_width - copy_len;
    for (slot, &b) in padded
        .get_mut(d_off..)
        .unwrap_or(&mut [])
        .iter_mut()
        .zip(raw_digits.get(s_off..).unwrap_or(&[]))
    {
        *slot = b;
    }
    if dst_desc.overpunch == OverpunchDialect::EbcdicIbm {
        padded = transcode_bytes(
            &padded,
            Codepage::Iso8859_1,
            Codepage::Cp1140,
            UnmappedCharPolicy::Substitute('?'),
        )
        .unwrap_or(padded);
    }
    Ok(padded)
}

/// Moves `src` into a UTF-16LE `National` destination (`2 * char_len` bytes).
///
/// # Arguments
///
/// * `src` - Source operand.
/// * `dst_bytes` - Destination byte buffer.
/// * `char_len` - UTF-16 code unit count.
/// * `justified` - Alignment.
/// * `dst_desc` - Destination descriptor.
///
/// # Errors
///
/// Returns `CoblangError` if `extract_national_source_bytes` or a downstream fallible operation fails.
fn move_to_national(
    src: MoveSource<'_>,
    dst_bytes: &mut [u8],
    char_len: usize,
    justified: JustifiedSpec,
    dst_desc: &MoveFieldDesc,
) -> Result<()> {
    let raw_u16 = extract_national_source_bytes(src, char_len, dst_desc)?;
    let formatted = format_national(&raw_u16, char_len, justified);
    write_exact_or_prefix(dst_bytes, &formatted, 0);
    Ok(())
}

/// Extracts UTF-16LE code-unit bytes from `src` for `National` / `NationalEdited` destinations.
///
/// # Arguments
///
/// * `src` - Source operand.
/// * `char_len` - Target UTF-16 code unit count.
/// * `dst_desc` - Destination descriptor.
///
/// # Errors
///
/// Returns `CoblangError` if `extract_alpha_source_bytes` or a downstream fallible operation fails.
fn extract_national_source_bytes(
    src: MoveSource<'_>,
    char_len: usize,
    dst_desc: &MoveFieldDesc,
) -> Result<Vec<u8>> {
    if let MoveSource::Figurative(fig) = src {
        return Ok(fill_national_figurative(&fig, char_len));
    }
    if let MoveSource::NationalLiteralUtf16Le(u16_le) = src {
        return Ok(u16_le.to_vec());
    }
    if let MoveSource::Utf8Literal(u8_lit) = src {
        return transcode_bytes(
            u8_lit,
            Codepage::Utf8,
            Codepage::Utf16Le,
            UnmappedCharPolicy::StrictError,
        );
    }
    if let MoveSource::AlphanumericLiteral(lit) = src
        && dst_desc.overpunch == OverpunchDialect::EbcdicIbm
    {
        return Ok(transcode_bytes(
            lit,
            Codepage::Cp1140,
            Codepage::Utf16Le,
            UnmappedCharPolicy::Substitute('?'),
        )
        .unwrap_or_default());
    }
    if let MoveSource::Field { bytes, desc } = src {
        if matches!(
            desc.category(),
            DataCategory::National | DataCategory::NationalEdited
        ) {
            return Ok(bytes.to_vec());
        }
        if desc.category() == DataCategory::Utf8 {
            return transcode_bytes(
                bytes,
                Codepage::Utf8,
                Codepage::Utf16Le,
                UnmappedCharPolicy::StrictError,
            );
        }
        if desc.overpunch == OverpunchDialect::EbcdicIbm && desc.category() != DataCategory::Numeric
        {
            return Ok(transcode_bytes(
                bytes,
                Codepage::Cp1140,
                Codepage::Utf16Le,
                UnmappedCharPolicy::Substitute('?'),
            )
            .unwrap_or_default());
        }
    }
    let ascii = extract_alpha_source_bytes(src, char_len, dst_desc)?;
    Ok(ascii_to_national_utf16le(
        &ascii,
        ascii.len(),
        JustifiedSpec::Left,
    ))
}

/// Expands a [`HirFigurative`] constant into `char_len` UTF-16LE code units (`2 * char_len` bytes).
///
/// # Arguments
///
/// * `fig` - Figurative constant (`HIGH-VALUE` expands to `U+FFFF`).
/// * `char_len` - Target UTF-16 code unit count.
#[must_use]
fn fill_national_figurative(fig: &HirFigurative, char_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(char_len.saturating_mul(2));
    match fig {
        HirFigurative::Zero => {
            for _ in 0..char_len {
                out.extend_from_slice(&[b'0', 0x00]);
            }
        }
        HirFigurative::Space => {
            for _ in 0..char_len {
                out.extend_from_slice(&[b' ', 0x00]);
            }
        }
        HirFigurative::HighValue => {
            out.resize(char_len.saturating_mul(2), 0xFF);
        }
        HirFigurative::LowValue | HirFigurative::Null => {
            out.resize(char_len.saturating_mul(2), 0x00);
        }
        HirFigurative::Quote => {
            for _ in 0..char_len {
                out.extend_from_slice(&[b'"', 0x00]);
            }
        }
        HirFigurative::All(pat) => {
            let pat_units: Vec<[u8; 2]> = core::str::from_utf8(pat).map_or_else(
                |_| pat.iter().map(|&b| [b, 0x00]).collect(),
                |s| {
                    let mut u = Vec::new();
                    let mut buf = [0_u16; 2];
                    for ch in s.chars() {
                        for &code_unit in ch.encode_utf16(&mut buf).iter() {
                            u.push(code_unit.to_le_bytes());
                        }
                    }
                    u
                },
            );
            if pat_units.is_empty() {
                for _ in 0..char_len {
                    out.extend_from_slice(&[b' ', 0x00]);
                }
            } else {
                for idx in 0..char_len {
                    let pair = pat_units
                        .get(idx % pat_units.len())
                        .copied()
                        .unwrap_or([b' ', 0x00]);
                    out.extend_from_slice(&pair);
                }
            }
        }
    }
    out
}

/// Evaluates `src` into a `FixedDecimal` for numeric or numeric-edited destinations.
///
/// # Arguments
///
/// * `src` - Source operand.
///
/// # Errors
///
/// Returns `CoblangError::PictureCodec` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn extract_decimal_source(src: MoveSource<'_>) -> Result<FixedDecimal> {
    match src {
        MoveSource::Decimal(dec) => Ok(dec),
        MoveSource::Figurative(
            HirFigurative::Zero
            | HirFigurative::Space
            | HirFigurative::LowValue
            | HirFigurative::Null,
        ) => Ok(FixedDecimal::ZERO),
        MoveSource::Figurative(HirFigurative::All(pat)) => de_edit_to_decimal(&pat, b'.', '$'),
        MoveSource::Figurative(_) => Err(CoblangError::PictureCodec {
            picture: String::from("MOVE"),
            message: String::from("HIGH-VALUE / QUOTE figurative cannot be moved to numeric item"),
        }),
        MoveSource::AlphanumericLiteral(lit) | MoveSource::Utf8Literal(lit) => {
            de_edit_to_decimal(lit, b'.', '$')
        }
        MoveSource::NationalLiteralUtf16Le(u16_le) => {
            let asc = transcode_bytes(
                u16_le,
                Codepage::Utf16Le,
                Codepage::Iso8859_1,
                UnmappedCharPolicy::Substitute('?'),
            )
            .unwrap_or_default();
            de_edit_to_decimal(&asc, b'.', '$')
        }
        MoveSource::Field { bytes, desc } => decode_numeric_field(bytes, desc)
            .or_else(|e| decode_zoned_nibble_fallback(bytes, desc, e)),
    }
}

/// Extracts a `FixedDecimal` from low BCD nibbles (`b' '` -> `0`, `(b & 0x0F) % 10`) when a `ZonedDecimal`
/// source field contains spaces or overpunched/non-digit characters at non-sign positions.
///
/// # Arguments
///
/// * `bytes` - Raw stored bytes of the `ZonedDecimal` field.
/// * `desc` - Source [`MoveFieldDesc`].
/// * `orig_err` - Original strict codec error returned for non-`ZonedDecimal` fields.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
fn decode_zoned_nibble_fallback(
    bytes: &[u8],
    desc: &MoveFieldDesc,
    orig_err: CoblangError,
) -> Result<FixedDecimal> {
    let HirType::ZonedDecimal { scale, sign, .. } = desc.ty else {
        return Err(orig_err);
    };
    let sp = desc.overpunch.space_byte();
    let (_, minus_ch) = desc.overpunch.separate_sign_bytes();
    let mut is_neg = false;
    let digit_slice = match sign {
        NumericSignSpec::SeparateLeading => {
            is_neg = bytes.first().copied() == Some(minus_ch);
            bytes.get(1..).unwrap_or(&[])
        }
        NumericSignSpec::SeparateTrailing => {
            is_neg = bytes.last().copied() == Some(minus_ch);
            bytes.get(..bytes.len().saturating_sub(1)).unwrap_or(&[])
        }
        _ => bytes,
    };
    let mut mag = coblang_decimal::Uint256::ZERO;
    let ten = coblang_decimal::Uint256::from_u64(10);
    for (idx, &b) in digit_slice.iter().enumerate() {
        let is_sign_pos = (sign == NumericSignSpec::EmbeddedLeading && idx == 0)
            || (sign == NumericSignSpec::EmbeddedTrailing && idx + 1 == digit_slice.len());
        if is_sign_pos
            && (matches!(b, b'}' | b'J'..=b'R' | 0x70..=0x79)
                || (desc.overpunch == OverpunchDialect::EbcdicIbm && (b & 0xF0) == 0xD0))
        {
            is_neg = true;
        }
        let d = if b == sp {
            0
        } else {
            u64::from((b & 0x0F) % 10)
        };
        mag = mag
            .checked_mul(ten)
            .and_then(|v| v.checked_add(coblang_decimal::Uint256::from_u64(d)))
            .unwrap_or(mag);
    }
    let sign_pol = if is_neg && !mag.is_zero() {
        coblang_decimal::DecimalSign::Negative
    } else {
        coblang_decimal::DecimalSign::Positive
    };
    FixedDecimal::try_new(
        coblang_decimal::SignedInt256::from_parts(mag, sign_pol),
        scale.get(),
    )
}

/// Stores `dec` into a numeric or numeric-edited destination with explicit `mode` and `high_order` policies.
///
/// When `high_order == HighOrderPolicy::FlagOverflow` and overflow/truncation-prohibited occurs,
/// `dst_bytes` is left completely untouched per ISO COBOL `ON SIZE ERROR` semantics.
///
/// # Arguments
///
/// * `dec` - Source `FixedDecimal` result.
/// * `dst_bytes` - Mutable destination storage slice.
/// * `dst_desc` - Destination [`MoveFieldDesc`].
/// * `mode` - ISO 2023 [`RoundingMode`].
/// * `high_order` - Overflow vs modulo-truncation policy.
///
/// # Errors
///
/// Returns [`CoblangError`] if floating-point/BCD encoding fails on invalid bounds.
pub fn store_decimal_to_field(
    dec: &FixedDecimal,
    dst_bytes: &mut [u8],
    dst_desc: &MoveFieldDesc,
    mode: RoundingMode,
    high_order: HighOrderPolicy,
) -> Result<SizeErrorStatus> {
    if matches!(
        dst_desc.ty,
        HirType::FloatBinary { .. } | HirType::FloatDecimal { .. }
    ) {
        return store_decimal_to_float_field(dec, dst_bytes, &dst_desc.ty, mode);
    }
    let ((mut enc, status), pad_byte) =
        encode_decimal_payload(dec, dst_bytes.len(), dst_desc, mode, high_order)?;
    if status.is_error()
        && (high_order == HighOrderPolicy::FlagOverflow || mode == RoundingMode::Prohibited)
    {
        return Ok(status);
    }
    if matches!(dst_desc.ty, HirType::NumericEdited { .. })
        && dst_desc.overpunch == OverpunchDialect::EbcdicIbm
    {
        enc = transcode_bytes(
            &enc,
            Codepage::Iso8859_1,
            Codepage::Cp1140,
            UnmappedCharPolicy::Substitute('?'),
        )
        .unwrap_or(enc);
    }
    write_exact_or_prefix(dst_bytes, &enc, pad_byte);
    Ok(status)
}

/// Encodes `dec` into `(encoded_bytes, SizeErrorStatus)` and trailing pad byte for fixed-point/edited `dst_desc`.
///
/// # Arguments
///
/// * `dec` - Source fixed-point decimal value to encode.
/// * `dst_len` - Destination storage slice length in bytes.
/// * `dst_desc` - Destination field descriptor and `HirType` layout.
/// * `mode` - Rounding mode applied when fractional digits are truncated.
/// * `high_order` - High-order overflow truncation/flag policy.
///
/// # Errors
///
/// Returns `Err(SizeErrorStatus), u8))` when validation, decoding, or execution fails.
fn encode_decimal_payload(
    dec: &FixedDecimal,
    dst_len: usize,
    dst_desc: &MoveFieldDesc,
    mode: RoundingMode,
    high_order: HighOrderPolicy,
) -> Result<((Vec<u8>, SizeErrorStatus), u8)> {
    let (res, pad_byte) = match &dst_desc.ty {
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            blank_zero,
        } => (
            encode_zoned(
                dec,
                build_zoned_layout(*digits, *scale, *sign, *blank_zero, dst_desc.overpunch),
                mode,
                high_order,
            ),
            dst_desc.overpunch.zero_digit_byte(),
        ),
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            unsigned_comp6,
        } => (
            Ok(encode_packed_decimal_payload(
                dec,
                (*digits, *scale, *sign, *unsigned_comp6),
                dst_desc.display_style,
                mode,
                high_order,
            )),
            0,
        ),
        HirType::BinaryInt {
            byte_width,
            digits,
            scale,
            sign,
            endian,
            trunc,
        } => {
            let eff_trunc = if dst_desc.display_style == HirDisplayStyle::IsoPicWidth
                && high_order == HighOrderPolicy::FlagOverflow
            {
                TruncationPolicy::TruncateToPic
            } else {
                *trunc
            };
            (
                encode_gnu_or_iso_binary(
                    dec,
                    build_binary_layout(*byte_width, *digits, *scale, *sign, *endian, eff_trunc),
                    dst_desc.display_style,
                    mode,
                    high_order,
                ),
                0,
            )
        }
        HirType::NumericEdited {
            digits,
            scale,
            sign_capability,
            edit_ops,
            blank_zero,
            ..
        } => (
            format_numeric_edited(
                dec,
                edit_ops,
                NumericEditConfig {
                    digits: *digits,
                    scale: *scale,
                    sign_capability: *sign_capability,
                    blank_zero: *blank_zero,
                    decimal_char: dst_desc.decimal_char,
                    group_sep_char: dst_desc.group_sep_char(),
                },
                mode,
                high_order,
            ),
            dst_desc.overpunch.space_byte(),
        ),
        HirType::Bit { bit_len } => (
            Ok(encode_bit_decimal(dec, dst_len, *bit_len, mode, high_order)),
            0,
        ),
        _ => (
            encode_fallback_binary_payload(dec, dst_len, mode, high_order),
            0,
        ),
    };
    Ok((res?, pad_byte))
}

/// Encodes `dec` into binary bytes, matching `GnuCOBOL` GMP one's-complement storage on negative `> 8`-byte big-endian `COMP-4`.
///
/// # Arguments
///
/// * `dec` - Source fixed-point decimal value.
/// * `layout` - Validated [`BinaryLayout`].
/// * `display_style` - Active [`HirDisplayStyle`] (`GnuPrettyWidth`/`GnuHardwareWidth` vs `IsoPicWidth`).
/// * `mode` - Active [`RoundingMode`].
/// * `high_order` - Overflow vs wrap/modulo-truncation policy.
///
/// # Errors
///
/// Returns `Err(SizeErrorStatus))` when validation, decoding, or execution fails.
fn encode_gnu_or_iso_binary(
    dec: &FixedDecimal,
    layout: BinaryLayout,
    display_style: HirDisplayStyle,
    mode: RoundingMode,
    high_order: HighOrderPolicy,
) -> Result<(Vec<u8>, SizeErrorStatus)> {
    let (mut bytes, status) = encode_binary(dec, layout, mode, high_order)?;
    if display_style != HirDisplayStyle::IsoPicWidth
        && layout.byte_width > 8
        && layout.byte_order == BinaryByteOrder::BigEndian
        && layout.sign == BinarySignMode::Signed
        && bytes.first().is_some_and(|b| (b & 0x80) != 0)
    {
        let _ignored = bytes.iter_mut().rev().fold(1_u8, |borrow, b| {
            let (nb, next_borrow) = b.overflowing_sub(borrow);
            *b = nb;
            u8::from(next_borrow)
        });
    }
    Ok((bytes, status))
}

/// Decodes binary `bytes`, reversing `GnuCOBOL` GMP one's-complement storage on negative `> 8`-byte big-endian `COMP-4`.
///
/// # Arguments
///
/// * `bytes` - Stored binary bytes.
/// * `layout` - Declared [`BinaryLayout`].
/// * `display_style` - Active [`HirDisplayStyle`].
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
fn decode_gnu_or_iso_binary(
    bytes: &[u8],
    layout: BinaryLayout,
    display_style: HirDisplayStyle,
) -> Result<FixedDecimal> {
    if display_style != HirDisplayStyle::IsoPicWidth
        && layout.byte_width > 8
        && layout.byte_order == BinaryByteOrder::BigEndian
        && layout.sign == BinarySignMode::Signed
        && bytes.first().is_some_and(|b| (b & 0x80) != 0)
    {
        let inv: Vec<u8> = bytes.iter().map(|&b| !b).collect();
        let mut ul = layout;
        ul.sign = BinarySignMode::Unsigned;
        return decode_binary(&inv, ul).map(FixedDecimal::negate);
    }
    decode_binary(bytes, layout)
}

/// Encodes `dec` into a native-endian signed binary integer of width `dst_len.clamp(1, 16)` for non-numeric fallback destinations.
///
/// # Arguments
///
/// * `dec` - Source fixed-point decimal value.
/// * `dst_len` - Destination storage slice length in bytes.
/// * `mode` - Rounding mode applied when fractional digits are truncated.
/// * `high_order` - High-order overflow truncation/flag policy.
///
/// # Errors
///
/// Returns `Err(SizeErrorStatus))` when validation, decoding, or execution fails.
fn encode_fallback_binary_payload(
    dec: &FixedDecimal,
    dst_len: usize,
    mode: RoundingMode,
    high_order: HighOrderPolicy,
) -> Result<(Vec<u8>, SizeErrorStatus)> {
    encode_binary(
        dec,
        BinaryLayout {
            byte_width: u8::try_from(dst_len.clamp(1, 16)).unwrap_or(4),
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign: BinarySignMode::Signed,
            byte_order: BinaryByteOrder::NativeEndian,
            trunc: BinaryTruncMode::FullBinaryRange,
        },
        mode,
        high_order,
    )
}

/// Encodes `dec` into a `PACKED-DECIMAL` (`COMP-3` / `COMP-6`) byte buffer, preserving `-0` nibble on `GnuCOBOL` modulo truncation.
///
/// # Arguments
///
/// * `dec` - Source fixed-point decimal value to encode.
/// * `spec` - `(digits, scale, sign, unsigned_comp6)` tuple from `HirType::PackedDecimal`.
/// * `display_style` - Active [`HirDisplayStyle`] (`GnuHardwareWidth` vs `IsoPicWidth`).
/// * `mode` - Rounding mode applied when fractional digits are truncated.
/// * `high_order` - High-order overflow truncation/flag policy.
#[must_use]
fn encode_packed_decimal_payload(
    dec: &FixedDecimal,
    spec: (DigitCount, ScaleFactor, Signedness, Comp6Mode),
    display_style: HirDisplayStyle,
    mode: RoundingMode,
    high_order: HighOrderPolicy,
) -> (Vec<u8>, SizeErrorStatus) {
    let (digits, scale, sign, unsigned_comp6) = spec;
    let layout = build_packed_layout(digits, scale, sign, unsigned_comp6);
    let (mut bytes, st) = encode_packed_infallible(dec, layout, mode, high_order);
    if display_style != HirDisplayStyle::IsoPicWidth
        && high_order == HighOrderPolicy::ModuloTruncate
        && layout.kind == PackedKind::Comp3Signed
        && decode_packed(&bytes, layout).is_ok_and(|d| d.is_zero())
        && dec
            .rescale(scale.get(), mode)
            .is_ok_and(|(rescaled, _)| rescaled.is_negative())
    {
        let _ignored = bytes.last_mut().map(|last| *last = (*last & 0xF0) | 0x0D);
    }
    (bytes, st)
}

/// Encodes `dec` as an unsigned big-endian `bit_len`-bit field (`USAGE BIT`), flagging sub-byte overflow.
///
/// # Arguments
///
/// * `dec` - Source `FixedDecimal`.
/// * `dst_len` - Destination storage byte count.
/// * `bit_len` - Declared bit width (`PIC 1(n)`).
/// * `mode` - Active [`RoundingMode`].
/// * `high_order` - High-order overflow policy.
#[must_use]
fn encode_bit_decimal(
    dec: &FixedDecimal,
    dst_len: usize,
    bit_len: u32,
    mode: RoundingMode,
    high_order: HighOrderPolicy,
) -> (Vec<u8>, SizeErrorStatus) {
    let fallback = (Vec::new(), SizeErrorStatus::Exact);
    let (mut enc, mut status) = encode_binary(
        dec,
        BinaryLayout {
            byte_width: u8::try_from(dst_len.clamp(1, 16)).unwrap_or(1),
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign: BinarySignMode::Unsigned,
            byte_order: BinaryByteOrder::BigEndian,
            trunc: BinaryTruncMode::FullBinaryRange,
        },
        mode,
        high_order,
    )
    .unwrap_or(fallback);
    let rem = bit_len % 8;
    if rem != 0 {
        for first in enc.iter_mut().take(1) {
            let mask = (1_u8 << rem) - 1;
            if (*first & !mask) != 0 {
                status = SizeErrorStatus::Overflowed;
            }
            *first &= mask;
        }
    }
    (enc, status)
}

/// Masks unused high-order padding bits in the leading byte of `bytes` to `0` for `bit_len`.
///
/// # Arguments
///
/// * `bytes` - Big-endian bit storage buffer.
/// * `bit_len` - Declared bit width (`PIC 1(n)`).
const fn mask_high_unused_bits(bytes: &mut [u8], bit_len: u32) {
    let rem = bit_len % 8;
    if rem != 0
        && let Some(first) = bytes.first_mut()
    {
        *first &= (1_u8 << rem) - 1;
    }
}

/// Formats the rightmost `bit_len` bits of `bytes` as `'0'` / `'1'` ASCII characters.
///
/// # Arguments
///
/// * `bytes` - Big-endian bit storage buffer.
/// * `bit_len` - Declared bit width (`PIC 1(n)`).
#[must_use]
fn format_bit_field_display(bytes: &[u8], bit_len: u32) -> Vec<u8> {
    let n = bit_len as usize;
    let total_bits = bytes.len().saturating_mul(8);
    let pad = total_bits.saturating_sub(n);
    let mut out = Vec::with_capacity(n);
    for idx in 0..n {
        let pos = pad + idx;
        let byte_val = bytes.get(pos / 8).copied().unwrap_or(0);
        let shift = 7 - (pos % 8);
        out.push(b'0' + ((byte_val >> shift) & 1));
    }
    out
}

/// Moves `src` into a `USAGE BIT` (`PIC 1(n)`) destination, right-aligning packed bits and masking high bits.
///
/// # Arguments
///
/// * `src` - Source operand.
/// * `dst_bytes` - Mutable destination slice.
/// * `bit_len` - Declared bit width (`PIC 1(n)`).
/// * `dst_desc` - Destination field descriptor.
///
/// # Errors
///
/// Returns `CoblangError` if `decode_numeric_field` or a downstream fallible operation fails.
fn move_to_bit(
    src: MoveSource<'_>,
    dst_bytes: &mut [u8],
    bit_len: u32,
    dst_desc: &MoveFieldDesc,
) -> Result<()> {
    match src {
        MoveSource::Decimal(dec) => encode_decimal_into_numeric_field(&dec, dst_bytes, dst_desc),
        MoveSource::Field { bytes, desc } if desc.category() == DataCategory::Numeric => {
            let dec = decode_numeric_field(bytes, desc)?;
            encode_decimal_into_numeric_field(&dec, dst_bytes, dst_desc)
        }
        MoveSource::Figurative(HirFigurative::HighValue) => {
            dst_bytes.fill(0xFF);
            mask_high_unused_bits(dst_bytes, bit_len);
            Ok(())
        }
        MoveSource::Figurative(
            HirFigurative::Zero
            | HirFigurative::LowValue
            | HirFigurative::Null
            | HirFigurative::Space,
        ) => {
            dst_bytes.fill(0);
            Ok(())
        }
        MoveSource::Figurative(other) => {
            fill_figurative(dst_bytes, &other, 0);
            mask_high_unused_bits(dst_bytes, bit_len);
            Ok(())
        }
        MoveSource::Field { bytes, .. }
        | MoveSource::AlphanumericLiteral(bytes)
        | MoveSource::NationalLiteralUtf16Le(bytes)
        | MoveSource::Utf8Literal(bytes) => {
            dst_bytes.fill(0);
            let copy_len = dst_bytes.len().min(bytes.len());
            let s_off = bytes.len() - copy_len;
            let d_off = dst_bytes.len() - copy_len;
            dst_bytes
                .get_mut(d_off..)
                .unwrap_or(&mut [])
                .copy_from_slice(bytes.get(s_off..).unwrap_or(&[]));
            mask_high_unused_bits(dst_bytes, bit_len);
            Ok(())
        }
    }
}

/// Encodes `dec` into a `FloatBinary` (`COMP-1`/`COMP-2`/`FLOAT-EXTENDED`) or `FloatDecimal` (`DECIMAL64`/`DECIMAL128`) field.
///
/// # Arguments
///
/// * `dec` - Source `FixedDecimal`.
/// * `dst_bytes` - Destination storage slice.
/// * `ty` - Target float [`HirType`].
/// * `mode` - Active [`RoundingMode`] for IEEE 754 decimal encoding.
///
/// # Errors
///
/// Returns `CoblangError` if `from_fixed_decimal` or a downstream fallible operation fails.
fn store_decimal_to_float_field(
    dec: &FixedDecimal,
    dst_bytes: &mut [u8],
    ty: &HirType,
    mode: RoundingMode,
) -> Result<SizeErrorStatus> {
    match ty {
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits32,
        } => write_exact_or_prefix(dst_bytes, &encode_comp1_ne(dec), 0),
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        } => write_exact_or_prefix(dst_bytes, &encode_comp2_ne(dec), 0),
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits128,
        } => {
            let b128 = FloatBinary128::from_fixed_decimal(dec).unwrap_or(FloatBinary128::ZERO);
            write_exact_or_prefix(dst_bytes, &b128.to_ne_bytes(), 0);
        }
        HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal64,
        } => {
            let b64 = Decimal64Bid::from_fixed_decimal(dec, mode)?;
            write_exact_or_prefix(dst_bytes, &b64.to_ne_bytes(), 0);
        }
        _ => {
            let b128 = Decimal128Bid::from_fixed_decimal(dec, mode)?;
            write_exact_or_prefix(dst_bytes, &b128.to_ne_bytes(), 0);
        }
    }
    Ok(SizeErrorStatus::Exact)
}

/// Encodes explicit `VALUE -0` into a signed `ZonedDecimal` buffer (`'p'`, `'}'`, `0xD0`, or `'-'`).
///
/// # Arguments
///
/// * `dst_bytes` - Mutable zoned storage buffer.
/// * `desc` - Field descriptor.
pub fn encode_zoned_negative_zero(dst_bytes: &mut [u8], desc: &MoveFieldDesc) {
    let HirType::ZonedDecimal {
        sign, blank_zero, ..
    } = &desc.ty
    else {
        return;
    };
    if *blank_zero == BlankZeroSpec::BlankWhenZero {
        dst_bytes.fill(desc.overpunch.space_byte());
        return;
    }
    let zero_ch = desc.overpunch.zero_digit_byte();
    dst_bytes.fill(zero_ch);
    let neg_zero_overpunch = match desc.overpunch {
        OverpunchDialect::AsciiGnu | OverpunchDialect::MicroFocus => 0x70,
        OverpunchDialect::Cobol85Standard => b'}',
        OverpunchDialect::EbcdicIbm => 0xD0,
    };
    let (_, minus_ch) = desc.overpunch.separate_sign_bytes();
    match sign {
        NumericSignSpec::Unsigned => {}
        NumericSignSpec::EmbeddedTrailing => {
            if let Some(last) = dst_bytes.last_mut() {
                *last = neg_zero_overpunch;
            }
        }
        NumericSignSpec::EmbeddedLeading => {
            if let Some(first) = dst_bytes.first_mut() {
                *first = neg_zero_overpunch;
            }
        }
        NumericSignSpec::SeparateTrailing => {
            if let Some(last) = dst_bytes.last_mut() {
                *last = minus_ch;
            }
        }
        NumericSignSpec::SeparateLeading => {
            if let Some(first) = dst_bytes.first_mut() {
                *first = minus_ch;
            }
        }
    }
}

/// Returns `true` if `bytes` is a signed `ZonedDecimal` currently holding negative zero (`-0`, e.g. `'p'`).
///
/// # Arguments
///
/// * `bytes` - Stored field bytes.
/// * `desc` - Field descriptor.
#[must_use]
pub fn is_zoned_negative_zero(bytes: &[u8], desc: &MoveFieldDesc) -> bool {
    let HirType::ZonedDecimal { sign, .. } = &desc.ty else {
        return false;
    };
    let check_byte = match sign {
        NumericSignSpec::Unsigned => return false,
        NumericSignSpec::EmbeddedTrailing | NumericSignSpec::SeparateTrailing => {
            let Some(&b) = bytes.last() else {
                return false;
            };
            b
        }
        NumericSignSpec::EmbeddedLeading | NumericSignSpec::SeparateLeading => {
            let Some(&b) = bytes.first() else {
                return false;
            };
            b
        }
    };
    let Ok(val) = decode_numeric_field(bytes, desc) else {
        return false;
    };
    if !val.is_zero() {
        return false;
    }
    let (_, minus_ch) = desc.overpunch.separate_sign_bytes();
    check_byte == minus_ch || matches!(check_byte, 0x70 | b'}' | 0xD0)
}

/// Evaluates ISO COBOL `IS NUMERIC` across `ZonedDecimal`, `PackedDecimal`, `BinaryInt`, `Float*`, and `Alphanumeric` / `Group`.
///
/// # Arguments
///
/// * `bytes` - Raw stored field bytes.
/// * `desc` - Field descriptor.
/// * `packed_sign` - Dialect `COMP-3` sign validation rule.
#[must_use]
pub fn check_field_is_numeric(
    bytes: &[u8],
    desc: &MoveFieldDesc,
    packed_sign: PackedSignPolicy,
) -> bool {
    match &desc.ty {
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            blank_zero,
        } => {
            let layout = build_zoned_layout(*digits, *scale, *sign, *blank_zero, desc.overpunch);
            is_valid_zoned_numeric(bytes, layout)
        }
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            unsigned_comp6,
        } => {
            if *unsigned_comp6 == Comp6Mode::UnsignedComp6
                && desc.overpunch == OverpunchDialect::MicroFocus
                && (digits.get() & 1) == 1
                && (bytes.first().copied().unwrap_or(0) >> 4) != 0
            {
                return false;
            }
            let layout = build_packed_layout(*digits, *scale, *sign, *unsigned_comp6);
            is_valid_packed_bcd(bytes, layout, packed_sign)
        }
        HirType::BinaryInt { .. } | HirType::FloatBinary { .. } | HirType::FloatDecimal { .. } => {
            true
        }
        _ => {
            let zero_ch = desc.overpunch.zero_digit_byte();
            !bytes.is_empty() && bytes.iter().all(|&b| b >= zero_ch && b <= zero_ch + 9)
        }
    }
}

/// Encodes `dec` into a numeric destination (`ZonedDecimal`, `PackedDecimal`, `BinaryInt`, `FloatBinary`, `FloatDecimal`, `Index`).
///
/// # Arguments
///
/// * `dec` - Source `FixedDecimal`.
/// * `dst_bytes` - Destination storage slice.
/// * `dst_desc` - Destination descriptor.
///
/// # Errors
///
/// Returns `CoblangError` if `store_decimal_to_field` or a downstream fallible operation fails.
fn encode_decimal_into_numeric_field(
    dec: &FixedDecimal,
    dst_bytes: &mut [u8],
    dst_desc: &MoveFieldDesc,
) -> Result<()> {
    let _ignored = store_decimal_to_field(
        dec,
        dst_bytes,
        dst_desc,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    Ok(())
}

/// Fills `dst_bytes` with a [`HirFigurative`] constant, tiling `ALL "pattern"` across the entire destination!
///
/// # Arguments
///
/// * `dst_bytes` - Mutable destination slice.
/// * `fig` - Figurative constant.
/// * `space_byte` - Active space byte (`0x20` ASCII, `0x40` EBCDIC).
fn fill_figurative(dst_bytes: &mut [u8], fig: &HirFigurative, space_byte: u8) {
    match fig {
        HirFigurative::Zero => dst_bytes.fill(if space_byte == 0x40 { 0xF0 } else { b'0' }),
        HirFigurative::Space => dst_bytes.fill(space_byte),
        HirFigurative::HighValue => dst_bytes.fill(0xFF),
        HirFigurative::LowValue | HirFigurative::Null => dst_bytes.fill(0x00),
        HirFigurative::Quote => dst_bytes.fill(if space_byte == 0x40 { 0x7F } else { b'"' }),
        HirFigurative::All(pat) => {
            if pat.is_empty() {
                dst_bytes.fill(space_byte);
            } else {
                for (idx, slot) in dst_bytes.iter_mut().enumerate() {
                    *slot = pat.get(idx % pat.len()).copied().unwrap_or(space_byte);
                }
            }
        }
    }
}

/// Copies raw pointer/bit bytes or zeroes `dst_bytes` for `Pointer` / `Bit` / `ObjectRef`.
///
/// # Arguments
///
/// * `src` - Source operand.
/// * `dst_bytes` - Destination slice.
fn move_raw_or_zero(src: MoveSource<'_>, dst_bytes: &mut [u8]) {
    match src {
        MoveSource::Field { bytes, .. }
        | MoveSource::AlphanumericLiteral(bytes)
        | MoveSource::NationalLiteralUtf16Le(bytes)
        | MoveSource::Utf8Literal(bytes) => {
            write_exact_or_prefix(dst_bytes, bytes, 0);
        }
        MoveSource::Figurative(fig) => fill_figurative(dst_bytes, &fig, 0),
        MoveSource::Decimal(dec) => {
            let (int_d, _) = dec.rescale_scale_factor(ScaleFactor::ZERO, RoundingMode::Truncation);
            let val = int_d.mantissa().to_i128().unwrap_or(0);
            let ne = val.to_ne_bytes();
            write_exact_or_prefix(dst_bytes, &ne, 0);
        }
    }
}

/// Writes `src` into `dst`, filling any excess trailing bytes with `pad`.
///
/// # Arguments
///
/// * `dst` - Destination byte slice.
/// * `src` - Encoded source bytes.
/// * `pad` - Trailing fill byte if `dst.len() > src.len()`.
fn write_exact_or_prefix(dst: &mut [u8], src: &[u8], pad: u8) {
    dst.fill(pad);
    let n = dst.len().min(src.len());
    dst.get_mut(..n)
        .unwrap_or(&mut [])
        .copy_from_slice(src.get(..n).unwrap_or(&[]));
}

/// Returns declared `PICTURE` digit count of a numeric [`HirType`].
///
/// # Arguments
///
/// * `ty` - Numeric `HirType`.
#[must_use]
const fn numeric_pic_digits(ty: &HirType) -> usize {
    match ty {
        HirType::ZonedDecimal { digits, scale, .. }
        | HirType::PackedDecimal { digits, scale, .. }
        | HirType::BinaryInt { digits, scale, .. } => {
            let d = digits.get() as usize;
            if scale.get() < 0 {
                d + scale.get().unsigned_abs() as usize
            } else {
                d
            }
        }
        _ => 18,
    }
}

/// Maps `HirType::ZonedDecimal` fields into a [`coblang_decimal::ZonedLayout`].
///
/// # Arguments
///
/// * `digits` - Digit count.
/// * `scale` - Scale factor.
/// * `sign` - HIR sign spec.
/// * `blank_zero` - `BLANK WHEN ZERO` spec.
/// * `dialect` - Overpunch dialect.
#[must_use]
const fn build_zoned_layout(
    digits: DigitCount,
    scale: ScaleFactor,
    sign: NumericSignSpec,
    blank_zero: BlankZeroSpec,
    dialect: OverpunchDialect,
) -> coblang_decimal::ZonedLayout {
    let placement = match sign {
        NumericSignSpec::Unsigned => SignPlacement::Unsigned,
        NumericSignSpec::EmbeddedLeading => SignPlacement::EmbeddedLeading,
        NumericSignSpec::EmbeddedTrailing => SignPlacement::EmbeddedTrailing,
        NumericSignSpec::SeparateLeading => SignPlacement::SeparateLeading,
        NumericSignSpec::SeparateTrailing => SignPlacement::SeparateTrailing,
    };
    let bz = match blank_zero {
        BlankZeroSpec::RetainZero => BlankZeroMode::RetainZero,
        BlankZeroSpec::BlankWhenZero => BlankZeroMode::BlankWhenZero,
    };
    coblang_decimal::ZonedLayout {
        digits,
        scale,
        sign: placement,
        dialect,
        blank_zero: bz,
    }
}

/// Maps `HirType::PackedDecimal` fields into a [`PackedLayout`].
///
/// # Arguments
///
/// * `digits` - Digit count.
/// * `scale` - Scale factor.
/// * `sign` - Signedness.
/// * `comp6` - `StandardComp3` vs `UnsignedComp6`.
#[must_use]
const fn build_packed_layout(
    digits: DigitCount,
    scale: ScaleFactor,
    sign: Signedness,
    comp6: Comp6Mode,
) -> PackedLayout {
    let kind = match (comp6, sign) {
        (Comp6Mode::UnsignedComp6, _) => PackedKind::Comp6Unsigned,
        (Comp6Mode::StandardComp3, Signedness::Signed) => PackedKind::Comp3Signed,
        (Comp6Mode::StandardComp3, Signedness::Unsigned) => PackedKind::Comp3Unsigned,
    };
    PackedLayout {
        digits,
        scale,
        kind,
    }
}

/// Maps `HirType::BinaryInt` fields into a [`BinaryLayout`].
///
/// # Arguments
///
/// * `byte_width` - Storage width in bytes (`1..=16`).
/// * `digits` - Declared `PICTURE` digits.
/// * `scale` - Scale factor.
/// * `sign` - Signedness.
/// * `endian` - Endianness.
/// * `trunc` - Truncation policy.
#[must_use]
const fn build_binary_layout(
    byte_width: u8,
    digits: DigitCount,
    scale: ScaleFactor,
    sign: Signedness,
    endian: BinaryEndianness,
    trunc: TruncationPolicy,
) -> BinaryLayout {
    BinaryLayout {
        byte_width,
        digits,
        scale,
        sign: match sign {
            Signedness::Signed => BinarySignMode::Signed,
            Signedness::Unsigned => BinarySignMode::Unsigned,
        },
        byte_order: match endian {
            BinaryEndianness::BigEndian => BinaryByteOrder::BigEndian,
            BinaryEndianness::Native => BinaryByteOrder::NativeEndian,
        },
        trunc: match trunc {
            TruncationPolicy::TruncateToPic => BinaryTruncMode::TruncateToPic,
            TruncationPolicy::FullBinaryRange | TruncationPolicy::BinaryNoTrunc => {
                BinaryTruncMode::FullBinaryRange
            }
        },
    }
}
