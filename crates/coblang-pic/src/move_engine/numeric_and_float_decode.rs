//! Cohesive `numeric_and_float_decode` submodule for `move_engine`.

use super::numeric_store::{
    fill_figurative, format_bit_field_display, numeric_pic_digits, write_exact_or_prefix,
};
use super::{BinaryIntDisplaySpec, MoveFieldDesc, MoveSource, decode_numeric_field};
use crate::edit_alpha::{ascii_to_national_utf16le, format_alphanumeric, format_national};
use crate::move_matrix::{
    Justification, pad_or_truncate_utf8_bytes_lossless, pad_or_truncate_utf8_chars_lossless,
    utf8_active_prefix,
};
use coblang_common::{CoblangError, DigitCount, Result, ScaleFactor};
use coblang_decimal::charset::{Codepage, UnmappedCharPolicy, transcode_bytes};
use coblang_decimal::{
    Decimal64Bid, Decimal128Bid, FixedDecimal, FloatBinary128, OverpunchDialect, RoundingMode,
    format_f32_general, format_f64_general, format_f64_ibm_hfp,
};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, DataCategory, FloatBinaryWidth, FloatDecimalWidth,
    HirDisplayStyle, HirFigurative, HirType, JustifiedSpec, NumericSignSpec, Signedness,
    TruncationPolicy,
};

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
pub(super) fn format_zoned_for_display(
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
pub(super) fn format_binary_int_for_display(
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
pub(super) fn format_pointer_for_display(bytes: &[u8]) -> Vec<u8> {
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
pub(super) fn format_binary_float_for_display(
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
pub(super) fn format_decimal_float_for_display(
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
pub(super) const fn hw_display_digits(byte_width: u8) -> u8 {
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
pub(super) fn format_fixed_decimal_cobol_display(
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
pub(super) fn move_into_group(src: MoveSource<'_>, dst_bytes: &mut [u8], space_byte: u8) {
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
pub(super) fn move_to_utf8(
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
pub(super) fn move_to_alphanumeric(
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
pub(super) fn extract_alpha_source_bytes(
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
pub(super) fn extract_numeric_field_as_alpha_digits(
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
pub(super) fn move_to_national(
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
pub(super) fn extract_national_source_bytes(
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
pub(super) fn fill_national_figurative(fig: &HirFigurative, char_len: usize) -> Vec<u8> {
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
