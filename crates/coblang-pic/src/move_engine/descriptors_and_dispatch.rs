//! Cohesive `descriptors_and_dispatch` submodule for `move_engine`.

use super::numeric_and_float_decode::{
    extract_alpha_source_bytes, extract_national_source_bytes, move_into_group,
    move_to_alphanumeric, move_to_national, move_to_utf8,
};
use super::numeric_store::{
    build_binary_layout, build_packed_layout, build_zoned_layout, decode_gnu_or_iso_binary,
    encode_decimal_into_numeric_field, extract_decimal_source, move_raw_or_zero, move_to_bit,
    write_exact_or_prefix,
};
use super::{FloatFieldKind, MoveFieldDesc, MoveSource, OverlapMoveMode, store_decimal_to_field};
use crate::de_edit::{de_edit_to_decimal, de_edit_to_decimal_with_currency};
use crate::edit::{CurrencySignSpec, DecimalPointKind, NumericPictureMeta, PictureProgram};
use crate::edit_alpha::{format_alphanumeric_edited, format_national_edited};
use crate::move_matrix::utf8_active_prefix;
use coblang_common::{CoblangError, DigitCount, Result, ScaleFactor};
use coblang_decimal::charset::{Codepage, UnmappedCharPolicy, transcode_bytes};
use coblang_decimal::{
    BinaryByteOrder, BinaryLayout, BinarySignMode, BinaryTruncMode, Decimal64Bid, Decimal128Bid,
    FixedDecimal, FloatBinary128, HighOrderPolicy, OverpunchDialect, RoundingMode, decode_binary,
    decode_comp1_ne, decode_comp2_ne, decode_packed, decode_zoned, format_f32_general,
    format_f64_general,
};
use coblang_hir::{
    DataCategory, FloatBinaryWidth, FloatDecimalWidth, HirDisplayStyle, HirType, JustifiedSpec,
};
use core::ops::Range;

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
pub(super) fn decode_numeric_edited_field(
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
pub(super) fn extract_currency_bytes_from_ops(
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
pub(super) fn decode_float_field(bytes: &[u8], kind: FloatFieldKind) -> Result<FixedDecimal> {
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
pub(super) fn move_float_to_float(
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
pub(super) fn move_binary_float_to_binary_float(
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
            let f32_val = coblang_decimal::narrow_f64_to_f32(f64_val);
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
pub(super) fn format_float_as_ascii(bytes: &[u8], ty: &HirType) -> Result<String> {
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
