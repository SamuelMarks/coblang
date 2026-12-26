//! Cohesive `numeric_store` submodule for `move_engine`.

use super::{MoveFieldDesc, MoveSource, decode_numeric_field};
use crate::de_edit::de_edit_to_decimal;
use crate::edit_numeric::{NumericEditConfig, format_numeric_edited};
use coblang_common::{CoblangError, DigitCount, Result, ScaleFactor};
use coblang_decimal::charset::{Codepage, UnmappedCharPolicy, transcode_bytes};
use coblang_decimal::{
    BinaryByteOrder, BinaryLayout, BinarySignMode, BinaryTruncMode, BlankZeroMode, Decimal64Bid,
    Decimal128Bid, FixedDecimal, FloatBinary128, HighOrderPolicy, OverpunchDialect, PackedKind,
    PackedLayout, PackedSignPolicy, RoundingMode, SignPlacement, SizeErrorStatus, decode_binary,
    decode_packed, encode_binary, encode_comp1_ne, encode_comp2_ne, encode_packed_infallible,
    encode_zoned, is_valid_packed_bcd, is_valid_zoned_numeric,
};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, Comp6Mode, DataCategory, FloatBinaryWidth, FloatDecimalWidth,
    HirDisplayStyle, HirFigurative, HirType, NumericSignSpec, Signedness, TruncationPolicy,
};

/// Evaluates `src` into a `FixedDecimal` for numeric or numeric-edited destinations.
///
/// # Arguments
///
/// * `src` - Source operand.
///
/// # Errors
///
/// Returns `CoblangError::PictureCodec` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
pub(super) fn extract_decimal_source(src: MoveSource<'_>) -> Result<FixedDecimal> {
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
pub(super) fn decode_zoned_nibble_fallback(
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
pub(super) fn encode_decimal_payload(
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
pub(super) fn encode_gnu_or_iso_binary(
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
pub(super) fn decode_gnu_or_iso_binary(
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
pub(super) fn encode_fallback_binary_payload(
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
pub(super) fn encode_packed_decimal_payload(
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
pub(super) fn encode_bit_decimal(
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
pub(super) const fn mask_high_unused_bits(bytes: &mut [u8], bit_len: u32) {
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
pub(super) fn format_bit_field_display(bytes: &[u8], bit_len: u32) -> Vec<u8> {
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
pub(super) fn move_to_bit(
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
pub(super) fn store_decimal_to_float_field(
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
pub(super) fn encode_decimal_into_numeric_field(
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
pub(super) fn fill_figurative(dst_bytes: &mut [u8], fig: &HirFigurative, space_byte: u8) {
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
pub(super) fn move_raw_or_zero(src: MoveSource<'_>, dst_bytes: &mut [u8]) {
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
pub(super) fn write_exact_or_prefix(dst: &mut [u8], src: &[u8], pad: u8) {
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
pub(super) const fn numeric_pic_digits(ty: &HirType) -> usize {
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
pub(super) const fn build_zoned_layout(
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
pub(super) const fn build_packed_layout(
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
pub(super) const fn build_binary_layout(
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
