//! Split test slice `part2` for `m10e_conformance_suite`.

use super::*;

/// Exercises `decode_zoned_nibble_fallback`, EBCDIC zoned->alpha moves, and `IsoPicWidth` `store_decimal_to_field`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_zoned_nibble_fallback_and_iso_truncation() -> Result<()> {
    let pk_hw = MoveFieldDesc::standard_gnu(HirType::PackedDecimal {
        digits: DigitCount::try_new(3)?,
        scale: ScaleFactor::try_new(1)?,
        sign: Signedness::Unsigned,
        unsigned_comp6: Comp6Mode::StandardComp3,
    });
    let usd = CurrencySignSpec::try_new('$', "$")?;
    let ne_dst = MoveFieldDesc::standard_gnu(HirType::NumericEdited {
        byte_len: 3,
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign_capability: Signedness::Signed,
        edit_ops: vec![
            PicEditOp::FixedSignPlus,
            PicEditOp::DigitSlot,
            PicEditOp::DigitSlot,
        ],
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let mut ne_buf = [0_u8; 3];
    assert!(
        execute_move_with_currency(
            MoveSource::Field {
                bytes: &[0xFF],
                desc: &pk_hw
            },
            &mut ne_buf,
            &ne_dst,
            &usd
        )
        .is_err()
    );
    for (sign, raw) in [
        (NumericSignSpec::SeparateLeading, b"-A ".as_slice()),
        (NumericSignSpec::SeparateTrailing, b" A-".as_slice()),
        (NumericSignSpec::EmbeddedLeading, b"JA".as_slice()),
        (NumericSignSpec::EmbeddedTrailing, b"A}".as_slice()),
        (NumericSignSpec::EmbeddedTrailing, b"A1".as_slice()),
        (NumericSignSpec::EmbeddedTrailing, b"@p".as_slice()),
        (NumericSignSpec::Unsigned, b"1A".as_slice()),
    ] {
        let s_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(2)?,
            scale: ScaleFactor::ZERO,
            sign,
            blank_zero: BlankZeroSpec::RetainZero,
        });
        execute_move_with_currency(
            MoveSource::Field {
                bytes: raw,
                desc: &s_desc,
            },
            &mut ne_buf,
            &ne_dst,
            &usd,
        )?;
    }
    let mut ebc_s = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::EmbeddedTrailing,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    ebc_s.overpunch = OverpunchDialect::EbcdicIbm;
    execute_move_with_currency(
        MoveSource::Field {
            bytes: &[0xC1, 0xC2],
            desc: &ebc_s,
        },
        &mut ne_buf,
        &ne_dst,
        &usd,
    )?;
    execute_move_with_currency(
        MoveSource::Field {
            bytes: &[0xC1, 0xD2],
            desc: &ebc_s,
        },
        &mut ne_buf,
        &ne_dst,
        &usd,
    )?;
    assert_eq!(&ne_buf, b"-12");

    let bit_desc = MoveFieldDesc::standard_gnu(HirType::Bit { bit_len: 2 });
    let mut bit_buf = [0_u8; 1];
    let _ignored = store_decimal_to_field(
        &FixedDecimal::from_i64(9),
        &mut bit_buf,
        &bit_desc,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    Ok(())
}

/// Exercises EBCDIC zoned->alpha moves, `IsoPicWidth` `store_decimal_to_field`, `Comp3` `+0`, and `Comp6` class checks.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_ebcdic_zoned_iso_truncation_and_comp6_class() -> Result<()> {
    let ebc_u = MoveFieldDesc {
        ty: HirType::ZonedDecimal {
            digits: DigitCount::try_new(2)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        overpunch: OverpunchDialect::EbcdicIbm,
        display_style: HirDisplayStyle::GnuPrettyWidth,
        decimal_char: b'.',
        currency_symbol: '$',
    };
    let mut ebc_alpha = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    });
    ebc_alpha.overpunch = OverpunchDialect::EbcdicIbm;
    let mut out_ea = [0_u8; 2];
    execute_move(
        MoveSource::Field {
            bytes: &[0xF1, 0xF2],
            desc: &ebc_u,
        },
        &mut out_ea,
        &ebc_alpha,
    )?;
    assert_eq!(out_ea, [0xF1, 0xF2]);
    let asc_12 = transcode_bytes(
        b"12",
        Codepage::Iso8859_1,
        Codepage::Cp1140,
        UnmappedCharPolicy::Substitute('?'),
    )?;
    assert_eq!(
        decode_numeric_field(&asc_12, &ebc_alpha)?,
        FixedDecimal::from_i64(12)
    );

    let mut iso_bin2 = MoveFieldDesc::standard_gnu(HirType::BinaryInt {
        byte_width: 2,
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        endian: BinaryEndianness::BigEndian,
        trunc: TruncationPolicy::TruncateToPic,
    });
    iso_bin2.display_style = HirDisplayStyle::IsoPicWidth;
    let mut b2 = [0_u8; 2];
    let _ignored = store_decimal_to_field(
        &FixedDecimal::from_i64(123),
        &mut b2,
        &iso_bin2,
        RoundingMode::Truncation,
        HighOrderPolicy::FlagOverflow,
    )?;
    let _ignored = store_decimal_to_field(
        &FixedDecimal::from_i64(123),
        &mut b2,
        &iso_bin2,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    let _ignored = store_decimal_to_field(
        &FixedDecimal::parse_str("1.5")?,
        &mut b2,
        &iso_bin2,
        RoundingMode::Prohibited,
        HighOrderPolicy::ModuloTruncate,
    )?;
    let _ignored = store_decimal_to_field(
        &FixedDecimal::from_i64(5),
        &mut b2,
        &iso_bin2,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    Ok(())
}

/// Exercises `Comp3` `+0` canonical sign and `Gnu`/`MicroFocus` `Comp6` numeric class checks.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_comp3_zero_and_comp6_numeric_class() -> Result<()> {
    let pk_s = MoveFieldDesc::standard_gnu(HirType::PackedDecimal {
        digits: DigitCount::try_new(3)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        unsigned_comp6: Comp6Mode::StandardComp3,
    });
    let mut pk_buf = [0_u8; 2];
    execute_move(MoveSource::Decimal(FixedDecimal::ZERO), &mut pk_buf, &pk_s)?;
    assert_eq!(pk_buf, [0x00, 0x0C]);

    let gnu_c6 = MoveFieldDesc::standard_gnu(HirType::PackedDecimal {
        digits: DigitCount::try_new(3)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        unsigned_comp6: Comp6Mode::UnsignedComp6,
    });
    assert!(check_field_is_numeric(
        &[0x01, 0x23],
        &gnu_c6,
        PackedSignPolicy::Gnu
    ));
    let mut mf_c6_even = MoveFieldDesc::standard_gnu(HirType::PackedDecimal {
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        unsigned_comp6: Comp6Mode::UnsignedComp6,
    });
    mf_c6_even.overpunch = OverpunchDialect::MicroFocus;
    assert!(check_field_is_numeric(
        &[0x12],
        &mf_c6_even,
        PackedSignPolicy::Gnu
    ));
    Ok(())
}

/// Closes remaining line and branch gaps in `edit_numeric` and `initialize`.
///
/// # Errors
///
/// Returns an error if `DigitCount` construction, `format_numeric_edited`, or `execute_initialize` fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pic_remaining_edit_numeric_and_initialize_closure() -> Result<()> {
    use coblang_hir::DataCategory;

    let cfg1 = NumericEditConfig::standard(
        DigitCount::try_new(1)?,
        ScaleFactor::ZERO,
        Signedness::Signed,
        BlankZeroSpec::RetainZero,
    );
    // 1. `edit_numeric`: `out` empty when `flush_float_on_start` runs (`out.get_mut(start..=end)` is `None`).
    let (ed_empty_out, _) = format_numeric_edited(
        &FixedDecimal::from_i64(5),
        &[PicEditOp::DigitSlot, PicEditOp::FloatingSignPlus],
        cfg1,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    assert_eq!(ed_empty_out, b"5 ");

    // 2. `edit_numeric`: `FloatingCurrencyPrefixByte` with short prefix before `DigitSlot` (`dst.len() != fl.len()`).
    let (ed_short_fl, _) = format_numeric_edited(
        &FixedDecimal::from_i64(5),
        &[
            PicEditOp::FloatingCurrencyPrefixByte(b'U'),
            PicEditOp::DigitSlot,
            PicEditOp::FloatingCurrency('S'),
        ],
        cfg1,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    assert_eq!(ed_short_fl.len(), 3);

    // 3. `edit_numeric`: normal multi-byte floating currency (`$US5`).
    let (ed_us, _) = format_numeric_edited(
        &FixedDecimal::from_i64(5),
        &[
            PicEditOp::FloatingCurrencyPrefixByte(b'$'),
            PicEditOp::FloatingCurrencyPrefixByte(b'U'),
            PicEditOp::FloatingCurrency('S'),
            PicEditOp::FloatingCurrency('S'),
            PicEditOp::DigitSlot,
        ],
        NumericEditConfig::standard(
            DigitCount::try_new(2)?,
            ScaleFactor::ZERO,
            Signedness::Unsigned,
            BlankZeroSpec::RetainZero,
        ),
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    assert_eq!(ed_us, b" $US5");

    // 4. `initialize`: `DefaultInitMode::ValueOnlySkipUnvalued` with empty `replacements` and `value_bytes: None`.
    let alpha2 = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    });
    let mut init_buf = *b"XY";
    execute_initialize(
        &mut init_buf,
        &[InitTargetField {
            offset: 0,
            byte_len: 2,
            desc: alpha2,
            is_filler: false,
            is_redefined: false,
            value_bytes: None,
        }],
        &InitializeSpec {
            filler_policy: FillerPolicy::SkipFiller,
            to_value_mask: InitCategoryMask::from_category(DataCategory::Alphanumeric),
            replacements: &[],
            default_mode: DefaultInitMode::ValueOnlySkipUnvalued,
        },
    )?;
    assert_eq!(&init_buf, b"XY");
    Ok(())
}

/// Closes remaining line and branch gaps in `move_engine` (`extract_currency_bytes_from_ops`,
/// `FloatBinary128` NaN, `IsoPicWidth` `Index`, and 16-byte scaled `BinaryInt` display).
///
/// # Errors
///
/// Returns an error if field decoding or display formatting fails unexpectedly.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pic_remaining_move_engine_closure() -> Result<()> {
    // 1. `move_engine`: `extract_currency_bytes_from_ops` non-ASCII `FixedCurrency` and ASCII/non-ASCII `FloatingCurrency`.
    for (ops, sample) in [
        (
            vec![PicEditOp::FixedCurrency('\u{20AC}'), PicEditOp::DigitSlot],
            "\u{20AC}5".as_bytes(),
        ),
        (
            vec![
                PicEditOp::FloatingCurrencyPrefixByte(b'U'),
                PicEditOp::FloatingCurrency('S'),
                PicEditOp::DigitSlot,
            ],
            b"US5".as_slice(),
        ),
        (
            vec![
                PicEditOp::FloatingCurrency('\u{20AC}'),
                PicEditOp::DigitSlot,
            ],
            "\u{20AC}5".as_bytes(),
        ),
    ] {
        let ne_desc = MoveFieldDesc::standard_gnu(HirType::NumericEdited {
            byte_len: 4,
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign_capability: Signedness::Unsigned,
            edit_ops: ops,
            blank_zero: BlankZeroSpec::RetainZero,
        });
        assert_eq!(
            decode_numeric_field(sample, &ne_desc)?,
            FixedDecimal::from_i64(5)
        );
    }

    // 2. `move_engine`: `FloatBinary128` NaN decode error (`L668`).
    let f128_desc = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits128,
    });
    assert!(decode_numeric_field(&[0xFF_u8; 16], &f128_desc).is_err());

    // 3. `move_engine`: `format_field_for_display` on `IsoPicWidth` `Index` (`8` bytes and `4` bytes).
    let mut idx_iso = MoveFieldDesc::standard_gnu(HirType::Index);
    idx_iso.display_style = HirDisplayStyle::IsoPicWidth;
    assert_eq!(
        format_field_for_display(&42_u64.to_ne_bytes(), &idx_iso)?,
        b"42"
    );
    assert_eq!(
        format_field_for_display(&42_u32.to_ne_bytes(), &idx_iso)?,
        b"42"
    );

    // 4. `move_engine`: `format_binary_int_for_display` with `byte_width = 16` and `scale != 0` (`L1120 F` and `hw_display_digits` `L1328`).
    let bin16_scaled = MoveFieldDesc::standard_gnu(HirType::BinaryInt {
        byte_width: 16,
        digits: DigitCount::try_new(10)?,
        scale: ScaleFactor::try_new(2)?,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    });
    let disp16 = format_field_for_display(&1234_i128.to_ne_bytes(), &bin16_scaled)?;
    assert_ne!(disp16, [] as [u8; 0]);
    Ok(())
}

/// Covers empty-prefix skipping in `execute_string`, multi-byte partial-head mismatch in `find_subslice`,
/// and `Some((0, ..))` immediate break in `scan_next_unstring_token`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn phase5_string_verbs_empty_prefix_partial_head_and_zero_offset_delim() -> Result<()> {
    use coblang_pic::{
        StringDelimiter, StringFlowOutcome, StringSourcePiece, UnstringDelimSpec,
        UnstringMatchMode, execute_string, scan_next_unstring_token,
    };

    let mut dst = *b"....";
    let mut ptr = 1_i64;
    let pieces = [
        StringSourcePiece {
            bytes: b"::SKIP",
            delimiter: StringDelimiter::Pattern(b"::"),
        },
        StringSourcePiece {
            bytes: b"A:B:C",
            delimiter: StringDelimiter::Pattern(b"::"),
        },
    ];
    assert_eq!(
        execute_string(&pieces, &mut dst, &mut ptr),
        StringFlowOutcome::Overflowed
    );
    assert_eq!(&dst, b"A:B:");

    let delims = [
        UnstringDelimSpec {
            mode: UnstringMatchMode::Single,
            pattern: b"::",
        },
        UnstringDelimSpec {
            mode: UnstringMatchMode::Single,
            pattern: b"|",
        },
    ];
    assert_eq!(
        scan_next_unstring_token(b"::TAIL", 0, &delims),
        (&b""[..], &b"::"[..], 2)
    );
    core::hint::black_box(Ok(()))
}
