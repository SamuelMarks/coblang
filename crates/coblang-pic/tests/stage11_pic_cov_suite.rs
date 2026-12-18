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
///
/// # Panics
///
/// Panics if any assertion in this test fails.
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
///
/// # Panics
///
/// Panics if any assertion in this test fails.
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
///
/// # Panics
///
/// Panics if any assertion in this test fails.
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
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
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

/// Verifies Phase 5 wire tag roundtrips and `FastNumericEditTemplate::try_compile` rejection cases.
///
/// # Errors
///
/// Returns `CoblangError` if digit-count construction or wire tag decoding fails.
///
/// # Panics
///
/// Panics if any assertion in this helper fails.
fn assert_phase5_wire_tags_and_rejections() -> Result<()> {
    use coblang_hir::{BlankZeroSpec, PicEditOp, Signedness};
    use coblang_pic::{
        DIGIT_PAIRS_100, FastNumericEditMaskKind, FastNumericEditTemplate, NumericEditConfig,
    };

    assert_eq!(DIGIT_PAIRS_100.get(0..2), Some(b"00".as_slice()));
    assert_eq!(DIGIT_PAIRS_100.get(198..200), Some(b"99".as_slice()));
    for (kind, tag) in [
        (FastNumericEditMaskKind::FloatingCurrencyMask, 0_u8),
        (FastNumericEditMaskKind::ZeroSuppressMask, 1),
        (FastNumericEditMaskKind::PureFixedDigitsDotMask, 2),
    ] {
        assert_eq!(kind.to_wire_tag(), tag);
        assert_eq!(FastNumericEditMaskKind::from_wire_tag(tag)?, kind);
    }
    assert!(FastNumericEditMaskKind::from_wire_tag(9).is_err());

    let cfg_38 = NumericEditConfig::standard(
        DigitCount::try_new(38)?,
        ScaleFactor::ZERO,
        Signedness::Signed,
        BlankZeroSpec::RetainZero,
    );
    assert!(FastNumericEditTemplate::try_compile(&[PicEditOp::DigitSlot; 38], cfg_38).is_none());
    let cfg_1 = NumericEditConfig::standard(
        DigitCount::ONE,
        ScaleFactor::ZERO,
        Signedness::Signed,
        BlankZeroSpec::RetainZero,
    );
    assert!(FastNumericEditTemplate::try_compile(&[PicEditOp::ScalingPosition], cfg_1).is_none());
    assert!(FastNumericEditTemplate::try_compile(&[PicEditOp::InsertBlank; 260], cfg_1).is_none());
    for bad_op in [
        PicEditOp::FloatingCurrency('\u{00A3}'),
        PicEditOp::FloatingCurrency('\0'),
        PicEditOp::FixedCurrency('\u{20AC}'),
        PicEditOp::FloatingCurrencyPrefixByte(b'U'),
        PicEditOp::AlphaSlot,
        PicEditOp::AnyCharSlot,
        PicEditOp::BitSlot,
        PicEditOp::NationalSlot,
        PicEditOp::Utf8Slot,
    ] {
        assert!(
            FastNumericEditTemplate::try_compile(&[PicEditOp::DigitSlot, bad_op], cfg_1).is_none()
        );
    }
    Ok(())
}

/// Verifies Phase 5 floating-currency, zero-suppression, `BLANK WHEN ZERO`, and asterisk-fill templates.
///
/// # Errors
///
/// Returns `CoblangError` if template compilation or wire formatting fails.
///
/// # Panics
///
/// Panics if any assertion in this helper fails.
fn assert_phase5_currency_and_zero_suppress() -> Result<()> {
    use coblang_hir::{BlankZeroSpec, PicEditOp, Signedness};
    use coblang_pic::{
        FastNumericEditMaskKind, FastNumericEditTemplate, HardDigitPresence, NumericEditConfig,
        SuppressFillKind, format_i128_fast_wire,
    };

    let ops_cur = vec![
        PicEditOp::FloatingCurrency('$'),
        PicEditOp::FloatingCurrency('$'),
        PicEditOp::FloatingCurrency('$'),
        PicEditOp::InsertGroupSep,
        PicEditOp::FloatingCurrency('$'),
        PicEditOp::FloatingCurrency('$'),
        PicEditOp::FloatingCurrency('$'),
        PicEditOp::InsertGroupSep,
        PicEditOp::FloatingCurrency('$'),
        PicEditOp::FloatingCurrency('$'),
        PicEditOp::DigitSlot,
        PicEditOp::InsertDecimalPoint,
        PicEditOp::DigitSlot,
        PicEditOp::DigitSlot,
        PicEditOp::FixedCreditCr,
    ];
    let cfg_cur = NumericEditConfig::standard(
        DigitCount::try_new(10)?,
        ScaleFactor::try_new(2)?,
        Signedness::Signed,
        BlankZeroSpec::RetainZero,
    );
    let tpl_cur = FastNumericEditTemplate::try_compile(&ops_cur, cfg_cur).ok_or_else(|| {
        coblang_common::CoblangError::PictureCodec {
            picture: String::from("cur"),
            message: String::from("tpl_cur"),
        }
    })?;
    assert_eq!(
        tpl_cur.mask_kind,
        FastNumericEditMaskKind::FloatingCurrencyMask
    );
    assert_eq!(tpl_cur.suppress_fill, SuppressFillKind::Space);
    assert_eq!(tpl_cur.hard_digit, HardDigitPresence::HasHardDigit);
    let wire_cur = tpl_cur.encode_wire();
    let mut out16 = [0_u8; 16];
    format_i128_fast_wire(-1_234_567, 0, &wire_cur, &mut out16)?;
    assert_eq!(&out16, b"    $12,345.67CR");
    format_i128_fast_wire(0, 0, &wire_cur, &mut out16)?;
    assert_eq!(&out16, b"         $0.00  ");
    format_i128_fast_wire(9_999_999_999, 0, &wire_cur, &mut out16)?;
    assert_eq!(&out16, b"$99,999,999.99  ");

    let ops_zs = vec![
        PicEditOp::ZeroSuppressSpace,
        PicEditOp::InsertBlank,
        PicEditOp::ZeroSuppressSpace,
        PicEditOp::InsertZero,
        PicEditOp::ZeroSuppressSpace,
        PicEditOp::InsertSlash,
        PicEditOp::DigitSlot,
        PicEditOp::ImpliedDecimal,
        PicEditOp::ScalingPosition,
        PicEditOp::DigitSlot,
        PicEditOp::FixedSignMinus,
    ];
    let cfg_zs = NumericEditConfig::standard(
        DigitCount::try_new(5)?,
        ScaleFactor::try_new(1)?,
        Signedness::Signed,
        BlankZeroSpec::BlankWhenZero,
    );
    let tpl_zs = FastNumericEditTemplate::try_compile(&ops_zs, cfg_zs).ok_or_else(|| {
        coblang_common::CoblangError::PictureCodec {
            picture: String::from("zs"),
            message: String::from("tpl_zs"),
        }
    })?;
    assert_eq!(tpl_zs.mask_kind, FastNumericEditMaskKind::ZeroSuppressMask);
    let wire_zs = tpl_zs.encode_wire();
    let mut out9 = [0_u8; 9];
    format_i128_fast_wire(0, 0, &wire_zs, &mut out9)?;
    assert_eq!(&out9, b"         ");
    format_i128_fast_wire(-5, 0, &wire_zs, &mut out9)?;
    assert_eq!(&out9, b"      05-");
    format_i128_fast_wire(12345, 0, &wire_zs, &mut out9)?;
    assert_eq!(&out9, b"1 203/45 ");
    Ok(())
}

/// Verifies Phase 5 asterisk all-suppressed masks, floating `+`/`-` signs, and trailing pending-float flushes.
///
/// # Errors
///
/// Returns `CoblangError` if template compilation or wire formatting fails.
///
/// # Panics
///
/// Panics if any assertion in this helper fails.
fn assert_phase5_all_suppressed_and_floating_signs() -> Result<Vec<u8>> {
    use coblang_hir::{BlankZeroSpec, PicEditOp, Signedness};
    use coblang_pic::{
        FastNumericEditTemplate, HardDigitPresence, NumericEditConfig, SuppressFillKind,
        format_i128_fast_wire,
    };

    let ops_ast = vec![
        PicEditOp::ZeroSuppressAsterisk,
        PicEditOp::ZeroSuppressAsterisk,
        PicEditOp::ImpliedDecimal,
        PicEditOp::InsertDecimalPoint,
        PicEditOp::ZeroSuppressAsterisk,
        PicEditOp::FixedDebitDb,
    ];
    let cfg_ast = NumericEditConfig::standard(
        DigitCount::try_new(3)?,
        ScaleFactor::try_new(1)?,
        Signedness::Signed,
        BlankZeroSpec::RetainZero,
    );
    let tpl_ast = FastNumericEditTemplate::try_compile(&ops_ast, cfg_ast).ok_or_else(|| {
        coblang_common::CoblangError::PictureCodec {
            picture: String::from("ast"),
            message: String::from("tpl_ast"),
        }
    })?;
    assert_eq!(tpl_ast.suppress_fill, SuppressFillKind::Asterisk);
    assert_eq!(tpl_ast.hard_digit, HardDigitPresence::AllSuppressed);
    let wire_ast = tpl_ast.encode_wire();
    let mut ast_buf = [0_u8; 6];
    format_i128_fast_wire(0, 0, &wire_ast, &mut ast_buf)?;
    assert_eq!(&ast_buf, b"**.***");
    format_i128_fast_wire(-7, 0, &wire_ast, &mut ast_buf)?;
    assert_eq!(&ast_buf, b"**.7DB");

    let ops_z_only = vec![PicEditOp::ZeroSuppressSpace, PicEditOp::ZeroSuppressSpace];
    let uns_two_cfg = NumericEditConfig::standard(
        DigitCount::try_new(2)?,
        ScaleFactor::ZERO,
        Signedness::Unsigned,
        BlankZeroSpec::RetainZero,
    );
    let wire_all_z = FastNumericEditTemplate::try_compile(&ops_z_only, uns_two_cfg)
        .ok_or_else(|| coblang_common::CoblangError::PictureCodec {
            picture: String::from("zo"),
            message: String::from("zo"),
        })?
        .encode_wire();
    let mut z2_buf = [0_u8; 2];
    format_i128_fast_wire(0, 0, &wire_all_z, &mut z2_buf)?;
    assert_eq!(&z2_buf, b"  ");

    for (fop, pos_exp, neg_exp) in [
        (PicEditOp::FloatingSignPlus, b" +5", b" -5"),
        (PicEditOp::FloatingSignMinus, b"  5", b" -5"),
    ] {
        let f_ops = vec![fop, fop, fop];
        let sgn_two_cfg = NumericEditConfig::standard(
            DigitCount::try_new(2)?,
            ScaleFactor::ZERO,
            Signedness::Signed,
            BlankZeroSpec::RetainZero,
        );
        let w = FastNumericEditTemplate::try_compile(&f_ops, sgn_two_cfg)
            .ok_or_else(|| coblang_common::CoblangError::PictureCodec {
                picture: String::from("fl"),
                message: String::from("fl"),
            })?
            .encode_wire();
        let mut flt_buf = [0_u8; 3];
        format_i128_fast_wire(5, 0, &w, &mut flt_buf)?;
        assert_eq!(&flt_buf, pos_exp);
        format_i128_fast_wire(-5, 0, &w, &mut flt_buf)?;
        assert_eq!(&flt_buf, neg_exp);
    }
    Ok(wire_all_z)
}

/// Verifies Phase 5 `PureFixedDigitsDotMask`, leading insertion literals, and malformed wire header/opcode errors.
///
/// # Arguments
///
/// * `wire_all_z` - Encoded 2-byte `ZZ` wire template used for length-mismatch and zero-digit validation checks.
///
/// # Errors
///
/// Returns `CoblangError` if valid template compilation or wire formatting fails.
///
/// # Panics
///
/// Panics if any assertion in this helper fails.
fn assert_phase5_pure_fixed_and_wire_errors(wire_all_z: &[u8]) -> Result<()> {
    use coblang_hir::{BlankZeroSpec, PicEditOp, Signedness};
    use coblang_pic::{
        FastNumericEditMaskKind, FastNumericEditTemplate, NumericEditConfig, format_i128_fast_wire,
    };

    let mut ops_pure = vec![PicEditOp::FixedSignPlus, PicEditOp::FixedCurrency('$')];
    ops_pure.extend(core::iter::repeat_n(PicEditOp::DigitSlot, 20));
    ops_pure.push(PicEditOp::InsertDecimalPoint);
    ops_pure.push(PicEditOp::DigitSlot);
    ops_pure.push(PicEditOp::DigitSlot);
    let cfg_pure = NumericEditConfig::standard(
        DigitCount::try_new(22)?,
        ScaleFactor::try_new(2)?,
        Signedness::Signed,
        BlankZeroSpec::RetainZero,
    );
    let tpl_pure = FastNumericEditTemplate::try_compile(&ops_pure, cfg_pure).ok_or_else(|| {
        coblang_common::CoblangError::PictureCodec {
            picture: String::from("pure"),
            message: String::from("pure"),
        }
    })?;
    assert_eq!(
        tpl_pure.mask_kind,
        FastNumericEditMaskKind::PureFixedDigitsDotMask
    );
    let wire_pure = tpl_pure.encode_wire();
    let mut pure_buf = [0_u8; 25];
    format_i128_fast_wire(
        1_234_567_890_123_456_789_012_i128,
        0,
        &wire_pure,
        &mut pure_buf,
    )?;
    assert_eq!(&pure_buf, b"+$12345678901234567890.12");
    format_i128_fast_wire(-15, 2, &wire_pure, &mut pure_buf)?;
    assert_eq!(&pure_buf, b"-$00000000000000000015.00");
    format_i128_fast_wire(99, 25, &wire_pure, &mut pure_buf)?;
    assert_eq!(&pure_buf, b"+$00000000000000000000.00");
    format_i128_fast_wire(12345, -2, &wire_pure, &mut pure_buf)?;
    assert_eq!(&pure_buf, b"+$00000000000000000001.23");
    format_i128_fast_wire(12345, -40, &wire_pure, &mut pure_buf)?;
    assert_eq!(&pure_buf, b"+$00000000000000000000.00");
    format_i128_fast_wire(5_000_000_000_000_000_000_i128, 0, &wire_pure, &mut pure_buf)?;
    assert_eq!(&pure_buf, b"+$00050000000000000000.00");

    let tpl_lead_ins = FastNumericEditTemplate::try_compile(
        &[
            PicEditOp::InsertBlank,
            PicEditOp::ZeroSuppressSpace,
            PicEditOp::DigitSlot,
        ],
        NumericEditConfig::standard(
            DigitCount::try_new(2)?,
            ScaleFactor::ZERO,
            Signedness::Unsigned,
            BlankZeroSpec::RetainZero,
        ),
    )
    .ok_or_else(|| coblang_common::CoblangError::PictureCodec {
        picture: String::from("bzz"),
        message: String::from("bzz"),
    })?;
    let mut lead_ins_buf = [0_u8; 3];
    format_i128_fast_wire(5, 0, &tpl_lead_ins.encode_wire(), &mut lead_ins_buf)?;
    assert_eq!(&lead_ins_buf, b"  5");

    let mut z2_buf = [0_u8; 2];
    let mut syn_buf = [0_u8; 3];
    assert!(format_i128_fast_wire(0, 0, &[0_u8; 5], &mut z2_buf).is_err());
    let mut bad_digits_wire = wire_all_z.to_vec();
    if let Some(d) = bad_digits_wire.get_mut(1) {
        *d = 0;
    }
    assert!(format_i128_fast_wire(0, 0, &bad_digits_wire, &mut z2_buf).is_err());
    assert!(format_i128_fast_wire(0, 0, wire_all_z, &mut syn_buf).is_err());
    let mut bad_op_wire = wire_pure;
    if let Some(last) = bad_op_wire.last_mut() {
        *last = 99;
    }
    assert!(format_i128_fast_wire(1, 0, &bad_op_wire, &mut pure_buf).is_err());
    Ok(())
}

/// Covers Phase 5 `DIGIT_PAIRS_100`, `FastNumericEditTemplate::try_compile`, and `format_i128_fast_wire` across all masks and error paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase5_fast_numeric_edit_template_and_wire_formatter() -> Result<()> {
    use coblang_hir::{BlankZeroSpec, PicEditOp, Signedness};
    use coblang_pic::{FastNumericEditTemplate, NumericEditConfig, format_i128_fast_wire};

    assert_phase5_wire_tags_and_rejections()?;
    assert_phase5_currency_and_zero_suppress()?;
    let wire_all_z = assert_phase5_all_suppressed_and_floating_signs()?;

    let mut syn_float_wire = FastNumericEditTemplate::try_compile(
        &[
            PicEditOp::FloatingCurrency('$'),
            PicEditOp::InsertGroupSep,
            PicEditOp::FloatingCurrency('$'),
        ],
        NumericEditConfig::standard(
            DigitCount::ONE,
            ScaleFactor::ZERO,
            Signedness::Unsigned,
            BlankZeroSpec::RetainZero,
        ),
    )
    .ok_or_else(|| coblang_common::CoblangError::PictureCodec {
        picture: String::from("sf"),
        message: String::from("sf"),
    })?
    .encode_wire();
    if let Some(fl) = syn_float_wire.get_mut(4) {
        *fl |= 8;
    }
    let mut syn_buf = [0_u8; 3];
    format_i128_fast_wire(0, 0, &syn_float_wire, &mut syn_buf)?;
    assert_eq!(&syn_buf, b"  $");

    assert_phase5_pure_fixed_and_wire_errors(&wire_all_z)
}

/// Covers Phase 6 `unstring_single_delim_alpha_fast` and `UnstringFastOutcome` byte scanning.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase6_fast_unstring_byte_scanner() {
    use coblang_pic::{UnstringFastOutcome, UnstringMatchMode, unstring_single_delim_alpha_fast};

    let mut t1 = *b"XXXXXXXXXX";
    let mut t2 = *b"YYYYYYYYYY";
    let mut t3 = *b"ZZZZZZZZZZ";
    {
        let mut slots: [&mut [u8]; 3] = [&mut t1, &mut t2, &mut t3];
        assert_eq!(
            unstring_single_delim_alpha_fast(
                b"",
                b'|',
                UnstringMatchMode::Single,
                b' ',
                &mut slots
            ),
            UnstringFastOutcome::Overflow
        );
        assert_eq!(&t1, b"XXXXXXXXXX");
    }
    {
        let mut slots: [&mut [u8]; 3] = [&mut t1, &mut t2, &mut t3];
        let out = unstring_single_delim_alpha_fast(
            b"ACCT-042|REG-WEST|STAT-ACT",
            b'|',
            UnstringMatchMode::Single,
            b' ',
            &mut slots,
        );
        assert_eq!(out, UnstringFastOutcome::Completed);
        assert_eq!(out.to_abi_code(), 0);
        assert_eq!(UnstringFastOutcome::Overflow.to_abi_code(), 1);
    }
    assert_eq!(&t1, b"ACCT-042  ");
    assert_eq!(&t2, b"REG-WEST  ");
    assert_eq!(&t3, b"STAT-ACT  ");

    t3 = *b"KEEP_ME___";
    {
        let mut slots: [&mut [u8]; 3] = [&mut t1, &mut t2, &mut t3];
        assert_eq!(
            unstring_single_delim_alpha_fast(
                b"A|||B",
                b'|',
                UnstringMatchMode::AllRepeated,
                b' ',
                &mut slots
            ),
            UnstringFastOutcome::Completed
        );
    }
    assert_eq!(&t1, b"A         ");
    assert_eq!(&t2, b"B         ");
    assert_eq!(&t3, b"KEEP_ME___");

    {
        let mut slots: [&mut [u8]; 3] = [&mut t1, &mut t2, &mut t3];
        assert_eq!(
            unstring_single_delim_alpha_fast(
                b"A||B|",
                b'|',
                UnstringMatchMode::Single,
                0x40,
                &mut slots
            ),
            UnstringFastOutcome::Completed
        );
    }
    assert_eq!(
        &t1,
        &[b'A', 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40]
    );
    assert_eq!(&t2, &[0x40; 10]);
    assert_eq!(
        &t3,
        &[b'B', 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40]
    );

    let mut short_slot = [0_u8; 3];
    {
        let mut slots: [&mut [u8]; 1] = [&mut short_slot];
        assert_eq!(
            unstring_single_delim_alpha_fast(
                b"ABCDEF|TAIL",
                b'|',
                UnstringMatchMode::Single,
                b' ',
                &mut slots
            ),
            UnstringFastOutcome::Overflow
        );
    }
    assert_eq!(&short_slot, b"ABC");
}

/// Covers Phase 6 zero-allocation single-clause `INSPECT TALLYING` and `REPLACING` fastpaths.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase6_fast_inspect_single_clause_paths() {
    use coblang_pic::{
        InspectMatchKind, InspectOperand, InspectReplaceClause, InspectTallyClause,
        InspectWindowSpec, execute_inspect_replacing, execute_inspect_tallying,
    };

    let mut deltas = [0_i64; 2];
    execute_inspect_tallying(
        b"A-B--C",
        None,
        &[InspectTallyClause {
            counter_slot: 0,
            kind: InspectMatchKind::Characters,
            pattern: InspectOperand::Bytes(b""),
            window: InspectWindowSpec::default(),
        }],
        &mut deltas,
    );
    assert_eq!(deltas, [6, 0]);

    for (pat, expected) in [
        (InspectOperand::Bytes(b"-"), 3_i64),
        (InspectOperand::FigurativeByte(b'-'), 3),
        (InspectOperand::FigurativeAll(b""), 0),
        (InspectOperand::FigurativeAll(b"-X"), 3),
        (InspectOperand::Bytes(b""), 0),
        (InspectOperand::Bytes(b"--"), 1),
    ] {
        let mut d = [0_i64; 1];
        execute_inspect_tallying(
            b"A-B--C",
            None,
            &[InspectTallyClause {
                counter_slot: 0,
                kind: InspectMatchKind::All,
                pattern: pat,
                window: InspectWindowSpec::default(),
            }],
            &mut d,
        );
        assert_eq!(d, [expected]);
    }

    let mut buf = *b"A-B--C";
    execute_inspect_replacing(
        &mut buf,
        None,
        &[InspectReplaceClause {
            kind: InspectMatchKind::All,
            pattern: InspectOperand::Bytes(b"-"),
            by: InspectOperand::Bytes(b"_"),
            window: InspectWindowSpec::default(),
        }],
    );
    assert_eq!(&buf, b"A_B__C");

    execute_inspect_replacing(
        &mut buf,
        None,
        &[InspectReplaceClause {
            kind: InspectMatchKind::Characters,
            pattern: InspectOperand::Bytes(b""),
            by: InspectOperand::Bytes(b"XY"),
            window: InspectWindowSpec::default(),
        }],
    );
    assert_eq!(&buf, b"XXXXXX");
    execute_inspect_replacing(
        &mut buf,
        None,
        &[InspectReplaceClause {
            kind: InspectMatchKind::Characters,
            pattern: InspectOperand::Bytes(b""),
            by: InspectOperand::FigurativeAll(b""),
            window: InspectWindowSpec::default(),
        }],
    );
    assert_eq!(&buf, b"      ");
    execute_inspect_replacing(
        &mut buf,
        None,
        &[InspectReplaceClause {
            kind: InspectMatchKind::All,
            pattern: InspectOperand::Bytes(b" "),
            by: InspectOperand::Bytes(b"ZZ"),
            window: InspectWindowSpec::default(),
        }],
    );
    assert_eq!(&buf, b"ZZZZZZ");
}

/// Covers Phase 6 `INSPECT` window (`BEFORE` / `AFTER`) and `Backward` direction fallback paths.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase6_fast_inspect_window_and_backward_fallbacks() {
    use coblang_pic::{
        InspectDirection, InspectMatchKind, InspectOperand, InspectReplaceClause,
        InspectTallyClause, InspectWindowSpec, execute_inspect_replacing,
        execute_inspect_replacing_with_direction, execute_inspect_tallying,
    };

    let mut deltas = [0_i64; 2];
    let mut buf = *b"ZZZZZZ";
    let win_after = InspectWindowSpec {
        after: Some(InspectOperand::Bytes(b"Z")),
        before: None,
    };
    let win_before = InspectWindowSpec {
        after: None,
        before: Some(InspectOperand::Bytes(b"Z")),
    };
    for win in [win_after, win_before] {
        execute_inspect_tallying(
            &buf,
            None,
            &[InspectTallyClause {
                counter_slot: 0,
                kind: InspectMatchKind::All,
                pattern: InspectOperand::Bytes(b"Z"),
                window: win,
            }],
            &mut deltas,
        );
        execute_inspect_replacing(
            &mut buf,
            None,
            &[InspectReplaceClause {
                kind: InspectMatchKind::All,
                pattern: InspectOperand::Bytes(b"Z"),
                by: InspectOperand::Bytes(b"Y"),
                window: win,
            }],
        );
    }
    execute_inspect_replacing_with_direction(
        &mut buf,
        None,
        &[InspectReplaceClause {
            kind: InspectMatchKind::All,
            pattern: InspectOperand::Bytes(b"Z"),
            by: InspectOperand::Bytes(b"W"),
            window: InspectWindowSpec::default(),
        }],
        InspectDirection::Backward,
    );
    assert_eq!(&buf, b"WYYYYY");
}

/// Covers 64-bit `rescale_and_fit_i128` positive and negative `scale_diff` branches in `format_i128_fast_wire`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase6_fast_wire_rescale_positive_and_negative_scale_diff() -> Result<()> {
    use coblang_pic::{FastNumericEditTemplate, format_i128_fast_wire};

    let cfg = NumericEditConfig::standard(
        DigitCount::try_new(5)?,
        ScaleFactor::ZERO,
        Signedness::Unsigned,
        BlankZeroSpec::RetainZero,
    );
    let ops = [PicEditOp::DigitSlot; 5];
    let Some(tmpl) = FastNumericEditTemplate::try_compile(&ops, cfg) else {
        return Err(coblang_common::CoblangError::PictureCodec {
            picture: String::from("9(5)"),
            message: String::from("expected FastNumericEditTemplate compilation"),
        });
    };
    let wire = tmpl.encode_wire();
    let mut dst = [0_u8; 5];

    format_i128_fast_wire(123, 2, &wire, &mut dst)?;
    assert_eq!(&dst, b"12300");

    format_i128_fast_wire(123, 6, &wire, &mut dst)?;
    assert_eq!(&dst, b"00000");

    format_i128_fast_wire(12345, -2, &wire, &mut dst)?;
    assert_eq!(&dst, b"00123");

    format_i128_fast_wire(12345, -25, &wire, &mut dst)?;
    assert_eq!(&dst, b"00000");
    assert!(format_i128_fast_wire(0, 0, &[0xFF; 12], &mut [0_u8; 2]).is_err());
    Ok(())
}

/// Covers `utf8_active_prefix`, `execute_initialize` numeric move failure, and `execute_unstring` delimiter move failure.
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn utf8_active_prefix_initialize_and_unstring_error_paths() -> Result<()> {
    use coblang_hir::JustifiedSpec;
    use coblang_pic::{
        UnstringDelimSpec, UnstringIntoSlot, UnstringMatchMode, execute_unstring,
        utf8_active_prefix,
    };

    assert_eq!(utf8_active_prefix(b"ab", 5), b"ab");
    let bad_utf8 = [
        b'A', 0xC3, 0xA9, 0xE2, 0x82, 0xAC, 0xF0, 0x9F, 0x98, 0x80, 0xFF,
    ];
    assert_eq!(
        utf8_active_prefix(&bad_utf8, 3),
        bad_utf8.get(..6).unwrap_or(&[])
    );
    assert_eq!(utf8_active_prefix(&bad_utf8, 20), &bad_utf8);

    let bad_bin_desc = MoveFieldDesc::standard_gnu(HirType::BinaryInt {
        byte_width: 0,
        digits: DigitCount::ONE,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    });
    let mut init_buf = [0_u8; 1];
    let fields = [InitTargetField {
        offset: 0,
        byte_len: 1,
        desc: bad_bin_desc,
        is_filler: false,
        is_redefined: false,
        value_bytes: None,
    }];
    assert!(execute_initialize(&mut init_buf, &fields, &InitializeSpec::default()).is_err());

    let alpha_desc = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    });
    let zoned_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let mut into_buf = [0_u8; 2];
    let mut delim_buf = [0_u8; 2];
    let mut ptr = 1_i64;
    let mut tally = 0_i64;
    let delims = [UnstringDelimSpec {
        mode: UnstringMatchMode::Single,
        pattern: b":",
    }];
    let mut slots = [UnstringIntoSlot {
        into_buf: &mut into_buf,
        into_desc: &alpha_desc,
        delim_in: Some((&mut delim_buf, &zoned_desc)),
        count_out: None,
    }];
    assert!(execute_unstring(b"12:34", &delims, &mut slots, &mut ptr, &mut tally).is_err());
    Ok(())
}

/// Covers `execute_move_with_currency` error paths and `IsoPicWidth` float-to-binary error paths.
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` or `CurrencySignSpec::try_new` fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn move_engine_currency_and_iso_float_to_binary_error_paths() -> Result<()> {
    use coblang_hir::{FloatBinaryWidth, JustifiedSpec};
    use coblang_pic::{CurrencySignSpec, execute_move_with_currency};

    let d2 = DigitCount::try_new(2)?;
    let cur = CurrencySignSpec::try_new('$', "$")?;
    let zoned_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: d2,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let alpha_desc = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 3,
        justified: JustifiedSpec::Left,
    });
    let empty_ne_desc = MoveFieldDesc::standard_gnu(HirType::NumericEdited {
        byte_len: 1,
        digits: DigitCount::ONE,
        scale: ScaleFactor::ZERO,
        sign_capability: Signedness::Unsigned,
        edit_ops: Vec::new(),
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let mut zbuf = [0_u8; 2];
    assert!(
        execute_move_with_currency(
            MoveSource::AlphanumericLiteral(b"XYZ"),
            &mut zbuf,
            &zoned_desc,
            &cur
        )
        .is_err()
    );
    assert!(
        execute_move_with_currency(
            MoveSource::Field {
                bytes: b"XYZ",
                desc: &alpha_desc
            },
            &mut zbuf,
            &zoned_desc,
            &cur
        )
        .is_err()
    );
    assert!(
        execute_move_with_currency(
            MoveSource::Decimal(FixedDecimal::ZERO),
            &mut [0_u8; 1],
            &empty_ne_desc,
            &cur
        )
        .is_err()
    );

    let f32_desc = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits32,
    });
    let mut iso_good = MoveFieldDesc::standard_gnu(HirType::BinaryInt {
        byte_width: 2,
        digits: d2,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    });
    iso_good.display_style = HirDisplayStyle::IsoPicWidth;
    let mut iso_bad = iso_good.clone();
    iso_bad.ty = HirType::BinaryInt {
        byte_width: 0,
        digits: d2,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    assert!(
        execute_move(
            MoveSource::Field {
                bytes: &f32::NAN.to_ne_bytes(),
                desc: &f32_desc
            },
            &mut [0_u8; 2],
            &iso_good
        )
        .is_err()
    );
    assert!(
        execute_move(
            MoveSource::Field {
                bytes: &1.0_f32.to_ne_bytes(),
                desc: &f32_desc
            },
            &mut [0_u8; 1],
            &iso_bad
        )
        .is_err()
    );
    Ok(())
}

/// Covers `move_engine` `Utf8Chars`, edited, bit, and index error/decode branches.
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` or valid `MOVE`/`decode_numeric_field` calls fail.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn move_engine_utf8_chars_edited_bit_and_index_error_paths() -> Result<()> {
    use coblang_hir::{Comp6Mode, JustifiedSpec};

    let alpha_desc = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 3,
        justified: JustifiedSpec::Left,
    });
    let packed_desc = MoveFieldDesc::standard_gnu(HirType::PackedDecimal {
        digits: DigitCount::try_new(3)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        unsigned_comp6: Comp6Mode::StandardComp3,
    });
    let ae_desc = MoveFieldDesc::standard_gnu(HirType::AlphanumericEdited {
        byte_len: 2,
        edit_ops: vec![PicEditOp::AnyCharSlot, PicEditOp::InsertBlank],
    });
    let ne_nat_desc = MoveFieldDesc::standard_gnu(HirType::NationalEdited {
        char_len: 1,
        edit_ops: vec![PicEditOp::AnyCharSlot],
    });
    let utf8_desc = MoveFieldDesc::standard_gnu(HirType::Utf8 { byte_len: 4 });
    let utf8_chars_desc = MoveFieldDesc::standard_gnu(HirType::Utf8Chars {
        max_chars: 2,
        byte_len: 8,
    });
    let bit_desc = MoveFieldDesc::standard_gnu(HirType::Bit { bit_len: 4 });
    let idx_desc = MoveFieldDesc::standard_gnu(HirType::Index);
    let bad_packed = MoveSource::Field {
        bytes: &[0xFF, 0xFF],
        desc: &packed_desc,
    };
    assert!(execute_move(bad_packed.clone(), &mut [0_u8; 2], &ae_desc).is_err());
    assert!(
        execute_move(
            MoveSource::Utf8Literal(&[0xFF]),
            &mut [0_u8; 2],
            &ne_nat_desc
        )
        .is_err()
    );
    assert!(
        execute_move(
            MoveSource::NationalLiteralUtf16Le(&[0x00]),
            &mut [0_u8; 4],
            &utf8_desc
        )
        .is_err()
    );
    assert!(execute_move(bad_packed.clone(), &mut [0_u8; 3], &alpha_desc).is_err());
    assert!(execute_move(bad_packed, &mut [0_u8; 1], &bit_desc).is_err());
    assert!(format_field_for_display(&[], &idx_desc).is_err());
    assert_eq!(
        decode_numeric_field(b"42      ", &utf8_chars_desc)?,
        FixedDecimal::from_i64(42)
    );
    let mut dst_alpha = [0_u8; 3];
    execute_move(
        MoveSource::Field {
            bytes: b"AB      ",
            desc: &utf8_chars_desc,
        },
        &mut dst_alpha,
        &alpha_desc,
    )?;
    assert_eq!(&dst_alpha, b"AB ");
    let mut dst_u8c = [0_u8; 8];
    execute_move(
        MoveSource::Utf8Literal("éZ".as_bytes()),
        &mut dst_u8c,
        &utf8_chars_desc,
    )?;
    assert_eq!(
        format_field_for_display(&dst_u8c, &utf8_chars_desc)?,
        "éZ".as_bytes()
    );
    let raw_4b = [0xF0_u8, 0x9F, 0x98, 0x80, 0xFF];
    assert_eq!(coblang_pic::utf8_active_prefix(&raw_4b, 4), &raw_4b[..]);
    Ok(())
}

/// Covers non-finite and out-of-range IEEE binary/decimal floating-point error propagations in `move_engine`.
///
/// # Errors
///
/// Returns `CoblangError` if `FixedDecimal::try_new` fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn move_engine_float_binary_and_decimal_error_paths() -> Result<()> {
    use coblang_decimal::{DecimalSign, SignedInt256, Uint256};
    use coblang_hir::{FloatBinaryWidth, FloatDecimalWidth};
    use coblang_pic::encode_ascii_into_float_field;

    let f32_desc = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits32,
    });
    let f64_desc = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits64,
    });
    let f128_desc = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits128,
    });
    let d64_desc = MoveFieldDesc::standard_gnu(HirType::FloatDecimal {
        width: FloatDecimalWidth::Decimal64,
    });
    let d128_desc = MoveFieldDesc::standard_gnu(HirType::FloatDecimal {
        width: FloatDecimalWidth::Decimal128,
    });

    assert!(decode_numeric_field(&f32::NAN.to_ne_bytes(), &f32_desc).is_err());
    assert!(decode_numeric_field(&f64::NAN.to_ne_bytes(), &f64_desc).is_err());
    let nan_d64 = MoveSource::Field {
        bytes: &[0xFF; 8],
        desc: &d64_desc,
    };
    let nan_d128 = MoveSource::Field {
        bytes: &[0xFF; 16],
        desc: &d128_desc,
    };
    let bin_nan128 = MoveSource::Field {
        bytes: &[0xFF; 16],
        desc: &f128_desc,
    };
    let bin_nan64 = MoveSource::Field {
        bytes: &f64::NAN.to_ne_bytes(),
        desc: &f64_desc,
    };
    assert!(execute_move(nan_d64.clone(), &mut [0_u8; 16], &d128_desc).is_err());
    assert!(execute_move(nan_d128.clone(), &mut [0_u8; 8], &d64_desc).is_err());
    assert!(execute_move(bin_nan128.clone(), &mut [0_u8; 8], &f64_desc).is_err());
    assert!(execute_move(bin_nan64, &mut [0_u8; 16], &f128_desc).is_err());
    assert!(execute_move(bin_nan128, &mut [0_u8; 8], &d64_desc).is_err());
    assert!(execute_move(nan_d64, &mut [0_u8; 8], &f64_desc).is_err());
    assert!(execute_move(nan_d128, &mut [0_u8; 8], &f64_desc).is_err());

    assert!(encode_ascii_into_float_field("bad", &mut [0_u8; 16], &f128_desc.ty).is_err());
    assert!(encode_ascii_into_float_field("bad", &mut [0_u8; 8], &d64_desc.ty).is_err());
    assert!(encode_ascii_into_float_field("bad", &mut [0_u8; 16], &d128_desc.ty).is_err());

    let extreme = FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::MAX, DecimalSign::Positive),
        -76,
    )?;
    assert!(execute_move(MoveSource::Decimal(extreme), &mut [0_u8; 8], &d64_desc).is_err());
    assert!(execute_move(MoveSource::Decimal(extreme), &mut [0_u8; 16], &d128_desc).is_err());
    Ok(())
}
