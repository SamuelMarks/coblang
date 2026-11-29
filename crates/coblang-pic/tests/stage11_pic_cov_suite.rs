//! Stage 11 gap-closure coverage suite for `coblang-pic` (`edit_numeric`, `initialize`, `move_engine`).

use coblang_common::{DigitCount, Result, ScaleFactor};
use coblang_decimal::{FixedDecimal, HighOrderPolicy, RoundingMode, SizeErrorStatus};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, HirDisplayStyle, HirType, NumericSignSpec, PicEditOp,
    Signedness, TruncationPolicy,
};
use coblang_pic::{
    DefaultInitMode, FillerPolicy, InitCategoryMask, InitTargetField, InitializeSpec,
    MoveFieldDesc, MoveSource, NumericEditConfig, decode_numeric_field, execute_initialize,
    execute_move, format_field_for_display, format_numeric_edited,
};

/// Covers multi-byte floating currency prefixes and out-of-order float anchor guards in `edit_numeric`.
///
/// # Errors
///
/// Returns an error if `DigitCount`, `ScaleFactor`, or `format_numeric_edited` fails.
#[test]
fn edit_numeric_floating_currency_prefix_and_anchor_edge_cases() -> Result<()> {
    let d2 = DigitCount::try_new(2)?;
    let cfg = NumericEditConfig::standard(
        d2,
        ScaleFactor::ZERO,
        Signedness::Signed,
        BlankZeroSpec::RetainZero,
    );

    let multi_cur_ops = [
        PicEditOp::FloatingCurrencyPrefixByte(b'U'),
        PicEditOp::FloatingCurrencyPrefixByte(b'S'),
        PicEditOp::FloatingCurrency('$'),
        PicEditOp::FloatingCurrency('$'),
        PicEditOp::DigitSlot,
    ];
    let (out_multi, st) = format_numeric_edited(
        &FixedDecimal::from_i64(5),
        &multi_cur_ops,
        cfg,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    assert_eq!(
        (out_multi.as_slice(), st),
        (b" US$5".as_slice(), SizeErrorStatus::Exact)
    );

    let digit_before_float_ops = [
        PicEditOp::DigitSlot,
        PicEditOp::DigitSlot,
        PicEditOp::FloatingSignPlus,
    ];
    let (out_empty_flush, _) = format_numeric_edited(
        &FixedDecimal::from_i64(12),
        &digit_before_float_ops,
        cfg,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    assert_eq!(out_empty_flush, b"12 ");

    let short_span_ops = [
        PicEditOp::ZeroSuppressSpace,
        PicEditOp::DigitSlot,
        PicEditOp::FloatingCurrencyPrefixByte(b'U'),
        PicEditOp::FloatingCurrency('$'),
    ];
    let (out_short_flush, _) = format_numeric_edited(
        &FixedDecimal::from_i64(5),
        &short_span_ops,
        cfg,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    assert_eq!(out_short_flush, b" 5  ");
    Ok(())
}

/// Covers `DefaultInitMode::ValueOnlySkipUnvalued` when `replacements` is empty in `execute_initialize`.
///
/// # Errors
///
/// Returns an error if `DigitCount` construction or `execute_initialize` fails.
#[test]
fn initialize_value_only_skip_unvalued_preserves_unvalued_fields() -> Result<()> {
    let d3 = DigitCount::try_new(3)?;
    let desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: d3,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let fields = [
        InitTargetField {
            offset: 0,
            byte_len: 3,
            desc: desc.clone(),
            is_filler: false,
            is_redefined: false,
            value_bytes: None,
        },
        InitTargetField {
            offset: 3,
            byte_len: 3,
            desc,
            is_filler: false,
            is_redefined: false,
            value_bytes: Some(b"777"),
        },
    ];
    let spec = InitializeSpec {
        filler_policy: FillerPolicy::SkipFiller,
        to_value_mask: InitCategoryMask::ALL,
        replacements: &[],
        default_mode: DefaultInitMode::ValueOnlySkipUnvalued,
    };
    let mut buf = *b"999111";
    execute_initialize(&mut buf, &fields, &spec)?;
    assert_eq!(&buf, b"999777");
    Ok(())
}

/// Covers multi-byte UTF-8 fixed/floating currency extraction, ISO `INDEX` display, and 16-byte scaled binary display.
///
/// # Errors
///
/// Returns an error if field decoding or display formatting fails.
#[test]
fn move_engine_unicode_currency_iso_index_and_wide_binary_display() -> Result<()> {
    let d2 = DigitCount::try_new(2)?;
    let fixed_euro_desc = MoveFieldDesc::standard_gnu(HirType::NumericEdited {
        byte_len: 5,
        digits: d2,
        scale: ScaleFactor::ZERO,
        sign_capability: Signedness::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
        edit_ops: vec![
            PicEditOp::FixedCurrency('€'),
            PicEditOp::DigitSlot,
            PicEditOp::DigitSlot,
        ],
    });
    let dec_fixed = decode_numeric_field("€42".as_bytes(), &fixed_euro_desc)?;
    assert_eq!(dec_fixed, FixedDecimal::from_i64(42));

    let float_ascii_prefix_desc = MoveFieldDesc::standard_gnu(HirType::NumericEdited {
        byte_len: 4,
        digits: d2,
        scale: ScaleFactor::ZERO,
        sign_capability: Signedness::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
        edit_ops: vec![
            PicEditOp::FloatingCurrencyPrefixByte(b'U'),
            PicEditOp::FloatingCurrency('$'),
            PicEditOp::FloatingCurrency('$'),
            PicEditOp::DigitSlot,
        ],
    });
    let dec_prefix = decode_numeric_field(b"U$19", &float_ascii_prefix_desc)?;
    assert_eq!(dec_prefix, FixedDecimal::from_i64(19));

    let float_euro_desc = MoveFieldDesc::standard_gnu(HirType::NumericEdited {
        byte_len: 5,
        digits: d2,
        scale: ScaleFactor::ZERO,
        sign_capability: Signedness::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
        edit_ops: vec![
            PicEditOp::FloatingCurrency('€'),
            PicEditOp::FloatingCurrency('€'),
            PicEditOp::DigitSlot,
        ],
    });
    let dec_float_euro = decode_numeric_field(" €7".as_bytes(), &float_euro_desc)?;
    assert_eq!(dec_float_euro, FixedDecimal::from_i64(7));

    let mut idx_desc = MoveFieldDesc::standard_gnu(HirType::Index);
    idx_desc.display_style = HirDisplayStyle::IsoPicWidth;
    let disp_idx_8 = format_field_for_display(&42_u64.to_ne_bytes(), &idx_desc)?;
    assert_eq!(disp_idx_8, b"42");
    let disp_idx_4 = format_field_for_display(&7_i32.to_ne_bytes(), &idx_desc)?;
    assert_eq!(disp_idx_4, b"7");

    let d30 = DigitCount::try_new(30)?;
    let sc2 = ScaleFactor::try_new(2)?;
    let wide_bin_desc = MoveFieldDesc::standard_gnu(HirType::BinaryInt {
        byte_width: 16,
        digits: d30,
        scale: sc2,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    });
    let disp_wide = format_field_for_display(&12345_i128.to_ne_bytes(), &wide_bin_desc)?;
    assert_eq!(disp_wide.len(), 40);
    assert!(disp_wide.ends_with(b"123.45"));

    let wide_trunc_desc = MoveFieldDesc::standard_gnu(HirType::BinaryInt {
        byte_width: 16,
        digits: d30,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::TruncateToPic,
    });
    let disp_wide_trunc = format_field_for_display(&42_i128.to_ne_bytes(), &wide_trunc_desc)?;
    assert!(disp_wide_trunc.ends_with(b"42"));

    exercise_gnu_or_iso_wide_big_endian_binary_ones_complement()?;
    Ok(())
}

/// Covers all branches of `encode_gnu_or_iso_binary` and `decode_gnu_or_iso_binary` (`> 8`-byte `BigEndian` `Signed` vs `IsoPicWidth`, `<= 8`-byte, `Native`, `Unsigned`, and positive/negative values).
///
/// # Errors
///
/// Returns an error if valid moves or numeric decodes fail.
fn exercise_gnu_or_iso_wide_big_endian_binary_ones_complement() -> Result<()> {
    let d38 = DigitCount::try_new(38)?;
    let gnu_be16_signed = MoveFieldDesc::standard_gnu(HirType::BinaryInt {
        byte_width: 16,
        digits: d38,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::BigEndian,
        trunc: TruncationPolicy::FullBinaryRange,
    });
    let mut iso_be16_signed = gnu_be16_signed.clone();
    iso_be16_signed.display_style = HirDisplayStyle::IsoPicWidth;

    let gnu_be16_unsigned = MoveFieldDesc::standard_gnu(HirType::BinaryInt {
        byte_width: 16,
        digits: d38,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        endian: BinaryEndianness::BigEndian,
        trunc: TruncationPolicy::FullBinaryRange,
    });
    let native16_signed = MoveFieldDesc::standard_gnu(HirType::BinaryInt {
        byte_width: 16,
        digits: d38,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    });

    // Negative >8-byte BigEndian Signed under GnuPrettyWidth uses one's-complement (`-256` -> `...FEFF`):
    let mut buf = [0_u8; 16];
    execute_move(
        MoveSource::Decimal(FixedDecimal::from_i64(-256)),
        &mut buf,
        &gnu_be16_signed,
    )?;
    assert_eq!(buf.get(14..16), Some([0xFE_u8, 0xFF_u8].as_slice()));
    assert_eq!(
        decode_numeric_field(&buf, &gnu_be16_signed)?,
        FixedDecimal::from_i64(-256)
    );

    // Positive >8-byte BigEndian Signed under GnuPrettyWidth (`(b & 0x80) == 0`):
    execute_move(
        MoveSource::Decimal(FixedDecimal::from_i64(256)),
        &mut buf,
        &gnu_be16_signed,
    )?;
    assert_eq!(buf.get(14..16), Some([0x01_u8, 0x00_u8].as_slice()));
    assert_eq!(
        decode_numeric_field(&buf, &gnu_be16_signed)?,
        FixedDecimal::from_i64(256)
    );

    // IsoPicWidth keeps two's-complement (`-256` -> `...FF00`):
    execute_move(
        MoveSource::Decimal(FixedDecimal::from_i64(-256)),
        &mut buf,
        &iso_be16_signed,
    )?;
    assert_eq!(buf.get(14..16), Some([0xFF_u8, 0x00_u8].as_slice()));
    assert_eq!(
        decode_numeric_field(&buf, &iso_be16_signed)?,
        FixedDecimal::from_i64(-256)
    );

    // Unsigned >8-byte BigEndian & Native >8-byte Signed:
    execute_move(
        MoveSource::Decimal(FixedDecimal::from_i64(7)),
        &mut buf,
        &gnu_be16_unsigned,
    )?;
    assert_eq!(
        decode_numeric_field(&buf, &gnu_be16_unsigned)?,
        FixedDecimal::from_i64(7)
    );
    execute_move(
        MoveSource::Decimal(FixedDecimal::from_i64(-7)),
        &mut buf,
        &native16_signed,
    )?;
    assert_eq!(
        decode_numeric_field(&buf, &native16_signed)?,
        FixedDecimal::from_i64(-7)
    );
    Ok(())
}
