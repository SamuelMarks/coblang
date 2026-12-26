//! Split test slice `charset_and_ieee_float128_bid_dpd` for `decimal_suite`.

use super::*;

/// Verifies `COMP-3` (signed/unsigned) and `COMP-6` encoding, decoding, and `GnuCOBOL` vs IBM `IS NUMERIC` validation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn packed_bcd_comp3_and_comp6_codecs() -> Result<()> {
    let sc0 = ScaleFactor::ZERO;
    for digits_raw in [2_u8, 3] {
        let digits = DigitCount::try_new(digits_raw)?;
        for kind in [
            PackedKind::Comp3Signed,
            PackedKind::Comp3Unsigned,
            PackedKind::Comp6Unsigned,
        ] {
            let layout = PackedLayout {
                digits,
                scale: sc0,
                kind,
            };
            for sample in [0_i64, 7, 99, -45] {
                let (enc, _) = encode_packed(
                    &FixedDecimal::from_i64(sample),
                    layout,
                    RoundingMode::Truncation,
                    HighOrderPolicy::ModuloTruncate,
                )?;
                assert!(is_valid_packed_bcd(&enc, layout, PackedSignPolicy::Gnu));
                assert!(is_valid_packed_bcd(&enc, layout, PackedSignPolicy::Ibm));
                let dec = decode_packed(&enc, layout)?;
                let exp = if kind.is_signed() {
                    sample % 10_i64.pow(u32::from(digits_raw))
                } else {
                    sample.abs() % 10_i64.pow(u32::from(digits_raw))
                };
                assert_eq!(dec, FixedDecimal::from_i64(exp));
            }
        }
    }
    packed_bcd_invalid_and_sign_policy_edges(sc0)
}

/// Verifies `1..=16` byte `BINARY` / `COMP-5` big-endian and native-endian codecs under both truncation policies.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn binary_1_to_16_byte_codecs() -> Result<()> {
    let bad = BinaryLayout {
        byte_width: 0,
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: BinarySignMode::Signed,
        byte_order: BinaryByteOrder::BigEndian,
        trunc: BinaryTruncMode::FullBinaryRange,
    };
    assert!(
        encode_binary(
            &FixedDecimal::ZERO,
            bad,
            RoundingMode::Truncation,
            HighOrderPolicy::FlagOverflow
        )
        .is_err()
    );
    assert!(decode_binary(&[], bad).is_err());

    for width in [1_u8, 2, 3, 4, 5, 6, 7, 8, 16] {
        for byte_order in [BinaryByteOrder::BigEndian, BinaryByteOrder::NativeEndian] {
            for sign in [BinarySignMode::Signed, BinarySignMode::Unsigned] {
                let layout = BinaryLayout {
                    byte_width: width,
                    digits: DigitCount::try_new(2)?,
                    scale: ScaleFactor::ZERO,
                    sign,
                    byte_order,
                    trunc: BinaryTruncMode::FullBinaryRange,
                };
                for sample in [0_i64, 42, -42] {
                    let (enc, st) = encode_binary(
                        &FixedDecimal::from_i64(sample),
                        layout,
                        RoundingMode::Truncation,
                        HighOrderPolicy::ModuloTruncate,
                    )?;
                    assert_eq!(st, SizeErrorStatus::Exact);
                    let dec = decode_binary(&enc, layout)?;
                    let exp = if sign == BinarySignMode::Signed {
                        sample
                    } else {
                        sample.abs()
                    };
                    assert_eq!(dec, FixedDecimal::from_i64(exp));
                }
            }
        }
    }
    binary_overflow_and_trunc_edges()
}

/// Verifies `COMP-1`, `COMP-2`, `FloatBinary128`, `Decimal64Bid`, `Decimal128Bid`, and all 1,000 `DPD` declets.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn float_binary_and_ieee754_decimal_bid_dpd_codecs() -> Result<()> {
    let sample = FixedDecimal::parse_str("-12.5")?;
    let c1 = encode_comp1_ne(&sample);
    assert_eq!(
        decode_comp1_ne(c1, 1, RoundingMode::NearestAwayFromZero)?.0,
        sample
    );
    let c2 = encode_comp2_ne(&sample);
    assert_eq!(
        decode_comp2_ne(c2, 1, RoundingMode::NearestAwayFromZero)?.0,
        sample
    );

    // FloatBinary128: normal, +/-0.0, subnormal f64, subnormal binary128, NaN/Inf rejection.
    assert!(FloatBinary128::from_f64(f64::INFINITY).is_err());
    for f in [0.0_f64, -0.0, 1.5, -42.25, f64::from_bits(1)] {
        let b128 = FloatBinary128::from_f64(f)?;
        let round = FloatBinary128::from_ne_bytes(b128.to_ne_bytes()).to_f64()?;
        assert!((round - f).abs() <= 1e-300);
    }
    let sub128 = FloatBinary128::from_ne_bytes(1_u128.to_ne_bytes());
    assert_eq!(sub128.to_f64()?, 0.0);
    let inf128 = FloatBinary128::from_ne_bytes((0x7FFF_u128 << 112).to_ne_bytes());
    assert!(inf128.to_f64().is_err());

    // Decimal64Bid & Decimal128Bid: zero, small/large coefficients (both top2==0b11 and normal), >16/>34 digits, NaN, out-of-range exp.
    let z64 = Decimal64Bid::from_fixed_decimal(&FixedDecimal::ZERO, RoundingMode::Truncation)?;
    assert!(
        Decimal64Bid::from_ne_bytes(z64.to_ne_bytes())
            .to_fixed_decimal()?
            .is_zero()
    );
    let z128 = Decimal128Bid::from_fixed_decimal(&FixedDecimal::ZERO, RoundingMode::Truncation)?;
    assert!(
        Decimal128Bid::from_ne_bytes(z128.to_ne_bytes())
            .to_fixed_decimal()?
            .is_zero()
    );

    for txt in ["123.45", "-9999999999999999", "12345678901234567890"] {
        let d = FixedDecimal::parse_str(txt)?;
        let b64 = Decimal64Bid::from_fixed_decimal(&d, RoundingMode::NearestAwayFromZero)?;
        let _ignored = b64.to_fixed_decimal()?;
    }
    // Non-canonical (> MAX_COEFF -> 0), NaN, and extreme exponent decode errors on BID64.
    let noncanon64 = Decimal64Bid::from_ne_bytes(
        ((0b11_u64 << 61) | (398_u64 << 51) | ((1_u64 << 51) - 1)).to_ne_bytes(),
    );
    assert!(noncanon64.to_fixed_decimal()?.is_zero());
    let nan64 = Decimal64Bid::from_ne_bytes((0x1F_u64 << 59).to_ne_bytes());
    assert!(nan64.to_fixed_decimal().is_err());
    let huge_exp64 = Decimal64Bid::from_ne_bytes(1_u64.to_ne_bytes());
    assert!(huge_exp64.to_fixed_decimal().is_err());

    for txt in [
        "-123.45",
        "9999999999999999999999999999999999",
        "-123456789012345678901234567890123456",
    ] {
        let d = FixedDecimal::parse_str(txt)?;
        let b128 = Decimal128Bid::from_fixed_decimal(&d, RoundingMode::NearestAwayFromZero)?;
        let _ignored = b128.to_fixed_decimal()?;
    }
    let noncanon128 = Decimal128Bid::from_ne_bytes(
        ((0b11_u128 << 125) | (6176_u128 << 111) | ((1_u128 << 111) - 1)).to_ne_bytes(),
    );
    assert!(noncanon128.to_fixed_decimal()?.is_zero());
    let nan128 = Decimal128Bid::from_ne_bytes((0x1F_u128 << 123).to_ne_bytes());
    assert!(nan128.to_fixed_decimal().is_err());
    let huge_exp128 = Decimal128Bid::from_ne_bytes(1_u128.to_ne_bytes());
    assert!(huge_exp128.to_fixed_decimal().is_err());

    // Exhaustive 000..=999 DPD declet pack/unpack bijection + invalid inputs.
    assert!(pack_dpd_declet([10, 0, 0]).is_err());
    assert!(pack_dpd_declet([0, 10, 0]).is_err());
    assert!(pack_dpd_declet([0, 0, 10]).is_err());
    assert!(unpack_dpd_declet(0x0400).is_err());
    for d2 in 0..=9_u8 {
        for d1 in 0..=9_u8 {
            for d0 in 0..=9_u8 {
                let declet = pack_dpd_declet([d2, d1, d0])?;
                assert_eq!(unpack_dpd_declet(declet)?, [d2, d1, d0]);
            }
        }
    }
    Ok(())
}

/// Verifies `Codepage` parsing, `TextEncoding` conversion, and 256-byte bijective round-trips.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m17_codepages_and_bijective_ebcdic_round_trips_coverage() -> Result<()> {
    use coblang_common::TextEncoding;
    use coblang_decimal::charset::{Codepage, UnmappedCharPolicy, transcode_bytes};

    for &cp in Codepage::all() {
        let cname = cp.canonical_name();
        assert_eq!(Codepage::from_name(cname)?, cp);
        let tenc = cp.to_text_encoding();
        assert_eq!(Codepage::from_text_encoding(&tenc)?, cp);
        if cp.is_ebcdic() {
            assert_eq!(cp.single_byte_space(), Some(0x40));
        }
    }
    assert_eq!(Codepage::Utf8.single_byte_space(), Some(0x20));
    assert_eq!(Codepage::Utf16Be.single_byte_space(), None);
    for (alias, expected) in [
        ("ebcdic", Codepage::Cp1140),
        ("ibm_037", Codepage::Cp037),
        ("latin-1", Codepage::Iso8859_1),
        ("latin-9", Codepage::Iso8859_15),
        ("windows-1252", Codepage::Cp1252),
        ("national", Codepage::Utf16Be),
    ] {
        assert_eq!(Codepage::from_name(alias)?, expected);
    }
    assert!(Codepage::from_name("BOGUS_CP").is_err());
    assert!(Codepage::from_text_encoding(&TextEncoding::Codepage(String::from("BAD"))).is_err());

    let all_256: Vec<u8> = (0_u8..=255_u8).collect();
    for bijective_cp in [
        Codepage::Cp1140,
        Codepage::Cp037,
        Codepage::Cp500,
        Codepage::Cp1047,
        Codepage::Iso8859_1,
        Codepage::Iso8859_15,
    ] {
        let utf8 = transcode_bytes(
            &all_256,
            bijective_cp,
            Codepage::Utf8,
            UnmappedCharPolicy::StrictError,
        )?;
        let back = transcode_bytes(
            &utf8,
            Codepage::Utf8,
            bijective_cp,
            UnmappedCharPolicy::StrictError,
        )?;
        assert_eq!(back, all_256);
    }

    let ebcdic_a0 = transcode_bytes(
        b"A0 \xE2\x82\xAC",
        Codepage::Utf8,
        Codepage::Cp1140,
        UnmappedCharPolicy::StrictError,
    )?;
    assert_eq!(ebcdic_a0, vec![0xC1, 0xF0, 0x40, 0x9F]);
    Ok(())
}

/// Verifies `CP1252`, `UTF-8`, and `UTF-16BE`/`UTF-16LE` strict vs substitution error handling.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m17_charset_utf8_utf16_and_sbcs_error_recovery_coverage() -> Result<()> {
    use coblang_decimal::charset::{
        Codepage, UnmappedCharPolicy, decode_to_chars, encode_from_chars,
    };

    assert!(decode_to_chars(&[0x81], Codepage::Cp1252, UnmappedCharPolicy::StrictError).is_err());
    assert_eq!(
        decode_to_chars(
            &[0x41, 0x81],
            Codepage::Cp1252,
            UnmappedCharPolicy::Substitute('?')
        )?,
        vec!['A', '?']
    );
    assert!(
        decode_to_chars(
            &[0x41, 0xFF, 0x42],
            Codepage::Utf8,
            UnmappedCharPolicy::StrictError
        )
        .is_err()
    );
    assert_eq!(
        decode_to_chars(
            &[0x41, 0xFF, 0x42],
            Codepage::Utf8,
            UnmappedCharPolicy::Substitute('?')
        )?,
        vec!['A', '?', 'B']
    );

    let rocket_chars = ['A', '🚀', '\u{FFFE}'];
    let big_endian_u16 = encode_from_chars(
        &rocket_chars,
        Codepage::Utf16Be,
        UnmappedCharPolicy::StrictError,
    )?;
    let little_endian_u16 = encode_from_chars(
        &rocket_chars,
        Codepage::Utf16Le,
        UnmappedCharPolicy::StrictError,
    )?;
    assert_eq!(
        decode_to_chars(
            &big_endian_u16,
            Codepage::Utf16Be,
            UnmappedCharPolicy::StrictError
        )?,
        rocket_chars
    );
    assert_eq!(
        decode_to_chars(
            &little_endian_u16,
            Codepage::Utf16Le,
            UnmappedCharPolicy::StrictError
        )?,
        rocket_chars
    );
    Ok(())
}

/// Verifies `UnmappedCharPolicy`, UTF-16 surrogate/odd-byte recovery, `national_of`, `display_of`, and `PIC N`/`PIC U` moves.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m17_charset_substitution_national_and_utf8_moves_coverage() -> Result<()> {
    use coblang_decimal::charset::{
        Codepage, NationalJustify, UnmappedCharPolicy, decode_to_chars, display_of,
        encode_from_chars, move_national_utf16be, move_utf8_characters, national_of,
    };

    for unmapped_ch in ['🚀', '\u{FFFE}'] {
        assert!(
            encode_from_chars(
                &[unmapped_ch],
                Codepage::Iso8859_1,
                UnmappedCharPolicy::StrictError
            )
            .is_err()
        );
    }
    assert_eq!(
        encode_from_chars(
            &['🚀'],
            Codepage::Iso8859_1,
            UnmappedCharPolicy::Substitute('!')
        )?,
        b"!"
    );
    assert_eq!(
        encode_from_chars(
            &['🚀'],
            Codepage::Iso8859_1,
            UnmappedCharPolicy::Substitute('🚀')
        )?,
        b"?"
    );

    for (bad_u16, expected_sub) in [
        (&[0xD8_u8, 0x00][..], vec!['?']),
        (&[0x00_u8, 0x41, 0x99][..], vec!['A', '?']),
    ] {
        assert!(
            decode_to_chars(bad_u16, Codepage::Utf16Be, UnmappedCharPolicy::StrictError).is_err()
        );
        assert_eq!(
            decode_to_chars(
                bad_u16,
                Codepage::Utf16Be,
                UnmappedCharPolicy::Substitute('?')
            )?,
            expected_sub
        );
    }

    let nat = national_of(b"HI", Codepage::Iso8859_1, UnmappedCharPolicy::StrictError)?;
    assert_eq!(nat, vec![0x00, 0x48, 0x00, 0x49]);
    assert_eq!(
        display_of(&nat, Codepage::Cp037, UnmappedCharPolicy::StrictError)?,
        vec![0xC8, 0xC9]
    );
    assert!(move_national_utf16be(&[0x00], 2, NationalJustify::Left).is_err());
    assert_eq!(
        move_national_utf16be(&nat, 4, NationalJustify::Left)?,
        vec![0x00, 0x48, 0x00, 0x49, 0x00, 0x20, 0x00, 0x20]
    );
    assert_eq!(
        move_national_utf16be(&nat, 1, NationalJustify::Right)?,
        vec![0x00, 0x49]
    );
    assert_eq!(
        move_national_utf16be(&nat, 3, NationalJustify::Right)?,
        vec![0x00, 0x20, 0x00, 0x48, 0x00, 0x49]
    );

    assert_eq!(move_utf8_characters("A€B", 3, 4, 6), b"A\xE2\x82\xAC  ");
    assert_eq!(move_utf8_characters("ABC", 2, 10, 0), b"AB");
    Ok(())
}

/// Verifies `EbcdicCodepage` bijective tables, `ORD`/`CHAR`, EBCDIC/`NATIONAL` comparisons, and figurative units.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m17_ebcdic_bijective_collation_ordinals_and_figuratives_coverage() -> Result<()> {
    use coblang_decimal::charset::{
        ALL_FIGURATIVE_CHARS, Codepage, EbcdicCodepage, FigurativeConstantChar, FigurativeUnit,
        compare_alphanumeric_ebcdic, compare_national_utf16be, fill_figurative_bytes,
    };

    for (alias, expected_cp) in [
        ("CP01140//TRANSLIT", Codepage::Cp1140),
        ("CSIBM037", Codepage::Cp037),
        ("ebcdic500_latin1", Codepage::Cp500),
        ("IBM01047", Codepage::Cp1047),
        ("ANSI_X3.4-1968", Codepage::Iso8859_1),
    ] {
        if alias == "ANSI_X3.4-1968" {
            assert!(Codepage::from_name(alias).is_err());
        } else {
            assert_eq!(Codepage::from_name(alias)?, expected_cp);
        }
    }
    assert_eq!(Codepage::from_name("ANSI-X34-1968")?, Codepage::Iso8859_1);
    assert_eq!(Codepage::from_name("ISO-IR-203")?, Codepage::Iso8859_15);
    assert_eq!(Codepage::from_name("MS-1252")?, Codepage::Cp1252);
    assert_eq!(Codepage::from_name("UTF-8//IGNORE")?, Codepage::Utf8);
    assert_eq!(Codepage::from_name("UCS-2BE")?, Codepage::Utf16Be);
    assert_eq!(Codepage::from_name("UCS-2LE")?, Codepage::Utf16Le);

    for (tbl_name, expected_eb) in [
        ("default", EbcdicCodepage::Cp1140),
        ("ibm", EbcdicCodepage::Cp037),
        ("restricted-gc", EbcdicCodepage::Cp500),
        ("cp1047", EbcdicCodepage::Cp1047),
    ] {
        assert_eq!(
            EbcdicCodepage::from_ebcdic_table_name(tbl_name)?,
            expected_eb
        );
    }
    assert!(EbcdicCodepage::from_ebcdic_table_name("UTF-8").is_err());

    for &cp in Codepage::all() {
        assert_eq!(
            EbcdicCodepage::try_from_codepage(cp).is_some(),
            cp.is_ebcdic()
        );
        for fig in ALL_FIGURATIVE_CHARS {
            let unit = cp.figurative_unit(fig);
            let slice = unit.as_bytes();
            let mut buf = vec![0_u8; slice.len() * 2];
            fill_figurative_bytes(&mut buf, cp, fig)?;
            assert_eq!(buf.get(..slice.len()), Some(slice));
            if matches!(unit, FigurativeUnit::DoubleByte(_)) {
                let mut odd = [0_u8; 3];
                assert!(fill_figurative_bytes(&mut odd, cp, fig).is_err());
            }
        }
    }
    assert_eq!(
        Codepage::Cp1140.figurative_unit(FigurativeConstantChar::Zero),
        FigurativeUnit::SingleByte(0xF0)
    );
    assert_eq!(
        Codepage::Utf16Be.figurative_unit(FigurativeConstantChar::HighValue),
        FigurativeUnit::DoubleByte([0xFF, 0xFF])
    );

    let all_256: Vec<u8> = (0_u8..=255_u8).collect();
    for &eb in EbcdicCodepage::all() {
        assert_eq!(
            EbcdicCodepage::try_from_codepage(eb.to_codepage()),
            Some(eb)
        );
        let enc = eb.ascii_to_ebcdic_bytes(&all_256);
        let dec = eb.ebcdic_to_ascii_bytes(&enc);
        assert_eq!(dec, all_256);
        for b in 0_u8..=255_u8 {
            let ord = eb.ord_1based_of_ascii(b);
            assert!((1..=256).contains(&ord));
            assert_eq!(eb.ascii_char_from_ord_1based(ord)?, b);
        }
        assert!(eb.ascii_char_from_ord_1based(0).is_err());
        assert!(eb.ascii_char_from_ord_1based(257).is_err());
    }

    assert_eq!(
        compare_alphanumeric_ebcdic(b"a", b"A", EbcdicCodepage::Cp1140),
        Ordering::Less
    );
    assert_eq!(
        compare_alphanumeric_ebcdic(b"0", b"Z", EbcdicCodepage::Cp1140),
        Ordering::Greater
    );
    assert_eq!(
        compare_alphanumeric_ebcdic(b"AB", b"AB  ", EbcdicCodepage::Cp1140),
        Ordering::Equal
    );

    assert!(compare_national_utf16be(&[0x00], &[0x00, 0x20]).is_err());
    assert!(compare_national_utf16be(&[0x00, 0x20], &[0x00]).is_err());
    assert_eq!(
        compare_national_utf16be(&[0x00, 0x41], &[0x00, 0x41, 0x00, 0x20])?,
        Ordering::Equal
    );
    assert_eq!(
        compare_national_utf16be(&[0x00, 0x41], &[0x00, 0x42])?,
        Ordering::Less
    );
    Ok(())
}

/// Verifies `ArithmeticDialectMode::division_intermediate_scale`, `SignedInt256::to_i128_saturating`,
/// and `FixedDecimal` 256-bit rescaling multiplication and `DIVIDE ... REMAINDER` edge cases.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_osvs_dialect_saturating_i128_and_fixed_decimal_edges() -> Result<()> {
    assert_eq!(
        ArithmeticDialectMode::Default.division_intermediate_scale(2, 4, false),
        38
    );
    for iso_m in [
        ArithmeticDialectMode::IsoStandard,
        ArithmeticDialectMode::IsoStandardBinary,
        ArithmeticDialectMode::IsoStandardDecimal,
    ] {
        assert_eq!(iso_m.division_intermediate_scale(2, 4, false), 38);
    }
    assert_eq!(
        ArithmeticDialectMode::Osvs.division_intermediate_scale(6, 2, false),
        6
    );
    assert_eq!(
        ArithmeticDialectMode::Osvs.division_intermediate_scale(1, 3, true),
        4
    );
    assert_eq!(
        ArithmeticDialectMode::Osvs.division_intermediate_scale(-5, -2, false),
        0
    );
    assert_eq!(
        ArithmeticDialectMode::Osvs.division_intermediate_scale(45, 10, true),
        38
    );

    assert_eq!(SignedInt256::from_i128(-42).to_i128_saturating(), -42);
    let big_pos = SignedInt256::from_parts(Uint256::MAX, DecimalSign::Positive);
    let big_neg = SignedInt256::from_parts(Uint256::MAX, DecimalSign::Negative);
    assert_eq!(big_pos.to_i128_saturating(), i128::MAX);
    assert_eq!(big_neg.to_i128_saturating(), i128::MIN);

    let hi_lhs = FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::pow10(50)?, DecimalSign::Positive),
        15,
    )?;
    let hi_rhs = FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::pow10(30)?, DecimalSign::Positive),
        5,
    )?;
    let (p1, st1) = hi_lhs.checked_mul(&hi_rhs)?;
    assert_eq!(st1, SizeErrorStatus::Exact);
    assert!(!p1.is_zero());
    let (p2, st2) = hi_rhs.checked_mul(&hi_lhs)?;
    assert_eq!(st2, SizeErrorStatus::Exact);
    assert_eq!(p1, p2);

    let neg_scale = FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::pow10(45)?, DecimalSign::Positive),
        -1,
    )?;
    let pos_scale = FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::pow10(35)?, DecimalSign::Positive),
        5,
    )?;
    let (_, st3) = neg_scale.checked_mul(&pos_scale)?;
    assert_eq!(st3, SizeErrorStatus::Exact);
    let (_, st4) = pos_scale.checked_mul(&neg_scale)?;
    assert_eq!(st4, SizeErrorStatus::Exact);

    let (q_tr, r_tr, st_tr) = FixedDecimal::parse_str("7.9")?.checked_div_rem_cobol(
        &FixedDecimal::from_i64(2),
        (
            DigitCount::try_new(2)?,
            ScaleFactor::ZERO,
            SignednessPolicy::Signed,
        ),
        RoundingMode::Truncation,
    )?;
    assert_eq!(st_tr, SizeErrorStatus::Exact);
    assert_eq!(q_tr, FixedDecimal::from_i64(3));
    assert_eq!(r_tr, FixedDecimal::parse_str("1.9")?);

    let max_n75 = FixedDecimal::try_new(big_pos, -75)?;
    let (half_u256, _) = Uint256::MAX.checked_div_rem(Uint256::from_u64(2))?;
    let div_half = FixedDecimal::try_new(
        SignedInt256::from_parts(half_u256, DecimalSign::Positive),
        0,
    )?;
    let (_, _, st_prod_ovf) = max_n75.checked_div_rem_cobol(
        &div_half,
        (
            DigitCount::try_new(38)?,
            ScaleFactor::try_new(-38)?,
            SignednessPolicy::Signed,
        ),
        RoundingMode::Truncation,
    )?;
    assert_eq!(st_prod_ovf, SizeErrorStatus::Overflowed);
    Ok(())
}

/// Verifies `FloatBinary128` parsing, rounding, subnormals, arithmetic, comparisons, and `%G` formatting.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_float_binary128_arithmetic_and_formatting_coverage() -> Result<()> {
    assert!(FloatBinary128::parse_str("").is_err());
    assert!(FloatBinary128::parse_str("1.2E+abc").is_err());
    assert!(FloatBinary128::parse_str("1.2.3").is_err());
    assert!(FloatBinary128::parse_str("+.").is_err());
    assert!(FloatBinary128::parse_str("1E5000").is_err());
    assert!(FloatBinary128::parse_str("9.9E4933").is_err());

    let z_pos = FloatBinary128::parse_str("+0.00")?;
    let z_neg = FloatBinary128::parse_str("-0,00")?;
    let z_tiny = FloatBinary128::parse_str("-1E-5100")?;
    assert!(z_pos.is_finite());
    assert_eq!(z_pos.format_general(37, 2, b'.')?, b"0");
    assert_eq!(z_neg.format_general(37, 2, b'.')?, b"-0");
    assert_eq!(z_tiny.format_general(37, 2, b'.')?, b"-0");

    let inf_b = FloatBinary128::from_ne_bytes((0x7FFF_u128 << 112).to_ne_bytes());
    assert!(!inf_b.is_finite());
    assert!(inf_b.format_general(37, 2, b'.').is_err());
    assert!(inf_b.to_fixed_decimal(0, RoundingMode::Truncation).is_err());

    let sub_deep = FloatBinary128::parse_str("1E-4965")?;
    assert_eq!(sub_deep.to_f64()?, 0.0);
    let sub_mid = FloatBinary128::parse_str("1.23456789012345E-4940")?;
    assert!(sub_mid.is_finite());
    let sub_edge_bits = (1_u128 << 112) - 1;
    let sub_edge = FloatBinary128::from_ne_bytes(sub_edge_bits.to_ne_bytes());
    let min_sub = FloatBinary128::from_ne_bytes(1_u128.to_ne_bytes());
    let (promoted, st_prom) = sub_edge.checked_add(min_sub);
    assert_eq!(st_prom, SizeErrorStatus::Exact);
    assert!(promoted.is_finite());
    let (_, st_uflow) = min_sub.checked_div(FloatBinary128::parse_str("1E40")?);
    assert_eq!(st_uflow, SizeErrorStatus::Exact);

    let max_b128 =
        FloatBinary128::from_ne_bytes(((0x7FFE_u128 << 112) | ((1_u128 << 112) - 1)).to_ne_bytes());
    assert_eq!(
        max_b128.checked_add(max_b128).1,
        SizeErrorStatus::Overflowed
    );
    let near_carry = FloatBinary128::parse_str("9999999999999999999999999999999999999")?;
    assert_eq!(near_carry.format_general(5, 2, b'.')?, b"1E+37");
    let large_exp = FloatBinary128::parse_str("1E50")?;
    assert_eq!(large_exp.format_general(10, 1, b',')?, b"1E+50");

    assert_eq!(
        z_pos.to_fixed_decimal(2, RoundingMode::Truncation)?.0,
        FixedDecimal::try_new(SignedInt256::ZERO, 2)?
    );
    let neg_v = FloatBinary128::from_fixed_decimal(&FixedDecimal::parse_str("-12.75")?)?;
    assert_eq!(
        neg_v.to_fixed_decimal(2, RoundingMode::NearestEven)?.0,
        FixedDecimal::parse_str("-12.75")?
    );
    let pos_v = FloatBinary128::parse_str("250")?;
    assert_eq!(
        pos_v.to_fixed_decimal(2, RoundingMode::NearestEven)?.0,
        FixedDecimal::parse_str("250.00")?
    );
    let huge_b = FloatBinary128::parse_str("1E400")?;
    assert_eq!(
        huge_b.to_fixed_decimal(0, RoundingMode::Truncation)?.1,
        SizeErrorStatus::Overflowed
    );
    let e90 = FloatBinary128::parse_str("1E90")?;
    assert_eq!(
        e90.to_fixed_decimal(0, RoundingMode::Truncation)?.1,
        SizeErrorStatus::Overflowed
    );
    let e60 = FloatBinary128::parse_str("1.234567890123456789012345678901234567E75")?;
    assert_eq!(
        e60.to_fixed_decimal(10, RoundingMode::Truncation)?.1,
        SizeErrorStatus::Overflowed
    );
    let tiny_b = FloatBinary128::parse_str("1E-100")?;
    assert_eq!(
        tiny_b.to_fixed_decimal(0, RoundingMode::Prohibited)?.1,
        SizeErrorStatus::Overflowed
    );

    m10e_float_binary128_ops_and_cmp(inf_b, z_pos, z_neg)?;
    Ok(())
}

/// Verifies `Decimal64Bid`, `Decimal128Bid`, and `format_f32_general`/`format_f64_general`/`format_f64_ibm_hfp`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_decimal_bid_and_general_hfp_formatters_coverage() -> Result<()> {
    let nan64 = Decimal64Bid::from_ne_bytes((0x1F_u64 << 59).to_ne_bytes());
    let nan128 = Decimal128Bid::from_ne_bytes((0x1F_u128 << 123).to_ne_bytes());
    assert!(nan64.unpack_parts().is_err());
    assert!(nan128.unpack_parts().is_err());
    assert!(nan64.format_general(1, b'.').is_err());
    assert!(nan128.format_general(1, b'.').is_err());
    assert!(Decimal128Bid::from_decimal64(nan64).is_err());
    assert!(nan128.to_decimal64(RoundingMode::NearestEven).is_err());

    let noncanon64 = Decimal64Bid::from_ne_bytes(
        ((0b11_u64 << 61) | (398_u64 << 51) | ((1_u64 << 51) - 1)).to_ne_bytes(),
    );
    assert_eq!(noncanon64.unpack_parts()?.2, 0);
    let noncanon128 = Decimal128Bid::from_ne_bytes(
        ((0b11_u128 << 125) | (6176_u128 << 111) | ((1_u128 << 111) - 1)).to_ne_bytes(),
    );
    assert_eq!(noncanon128.unpack_parts()?.2, 0);

    let (z128, _) = Decimal128Bid::parse_str("-0.0", RoundingMode::NearestEven)?;
    assert_eq!(z128.format_general(1, b'.')?, b"0");
    let (z64, _) = Decimal64Bid::parse_str("0", RoundingMode::NearestEven)?;
    assert_eq!(z64.format_general(1, b'.')?, b"0");

    let (long128, st_l) = Decimal128Bid::parse_str(
        "-1000000000000000000000000000000000001",
        RoundingMode::Prohibited,
    )?;
    assert_eq!(st_l, SizeErrorStatus::Overflowed);
    let _ignored = long128.format_general(2, b',')?;
    let (_, st_d64_p) = Decimal64Bid::parse_str("12345678901234567", RoundingMode::Prohibited)?;
    assert_eq!(st_d64_p, SizeErrorStatus::Overflowed);

    let _ignored = Decimal128Bid::pack_parts(false, 0, Uint256::MAX, RoundingMode::AwayFromZero);
    let _ignored =
        Decimal128Bid::pack_parts(true, 0, Uint256::pow10(35)?, RoundingMode::Truncation);
    let all9_35 = Uint256::pow10(35)?
        .checked_sub(Uint256::ONE)
        .unwrap_or(Uint256::ONE);
    let _ignored = Decimal128Bid::pack_parts(false, 0, all9_35, RoundingMode::AwayFromZero);
    assert_eq!(
        Decimal128Bid::pack_parts(true, -7000, Uint256::ONE, RoundingMode::NearestEven).1,
        SizeErrorStatus::Exact
    );
    assert_eq!(
        Decimal128Bid::pack_parts(false, 7000, Uint256::ONE, RoundingMode::NearestEven).1,
        SizeErrorStatus::Overflowed
    );

    let _ignored = Decimal64Bid::pack_parts(false, 0, Uint256::MAX, RoundingMode::AwayFromZero);
    let _ignored = Decimal64Bid::pack_parts(true, 0, Uint256::pow10(18)?, RoundingMode::Truncation);
    let all9_17 = Uint256::pow10(17)?
        .checked_sub(Uint256::ONE)
        .unwrap_or(Uint256::ONE);
    let _ignored = Decimal64Bid::pack_parts(false, 0, all9_17, RoundingMode::AwayFromZero);
    let big54 = Decimal64Bid::pack_parts(
        true,
        0,
        Uint256::from_u64(9_500_000_000_000_001),
        RoundingMode::NearestEven,
    )
    .0;
    let w128 = Decimal128Bid::from_decimal64(big54)?;
    assert_eq!(w128.to_decimal64(RoundingMode::NearestEven)?.0, big54);
    assert_eq!(
        Decimal64Bid::pack_parts(true, -500, Uint256::ONE, RoundingMode::NearestEven).1,
        SizeErrorStatus::Exact
    );
    assert_eq!(
        Decimal64Bid::pack_parts(false, 500, Uint256::ONE, RoundingMode::NearestEven).1,
        SizeErrorStatus::Overflowed
    );

    m10e_decimal128_arith_and_formatters(nan128, z128)?;
    Ok(())
}

/// Covers binary128 subnormal/carry rounding and `FixedDecimal` remainder-product overflow.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_float_binary128_subnormal_and_carry_coverage() -> Result<()> {
    let max_n76 = FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::MAX, DecimalSign::Positive),
        -76,
    )?;
    let (half_u256, _) = Uint256::MAX.checked_div_rem(Uint256::from_u64(2))?;
    let div_n40 = FixedDecimal::try_new(
        SignedInt256::from_parts(half_u256, DecimalSign::Positive),
        -40,
    )?;
    let (_, _, st_rem_prod) = max_n76.checked_div_rem_cobol(
        &div_n40,
        (
            DigitCount::try_new(38)?,
            ScaleFactor::try_new(-38)?,
            SignednessPolicy::Signed,
        ),
        RoundingMode::Truncation,
    )?;
    assert_eq!(st_rem_prod, SizeErrorStatus::Exact);

    let exp0_bits = 0x3FFF_u128 << 112;
    let all_ones_113 =
        FloatBinary128::from_ne_bytes((exp0_bits | ((1_u128 << 112) - 1)).to_ne_bytes());
    let half_ulp = FloatBinary128::from_ne_bytes(((0x3FFF_u128 - 113) << 112).to_ne_bytes());
    let (carried, st_c) = all_ones_113.checked_add(half_ulp);
    assert_eq!(
        (carried, st_c),
        (FloatBinary128::from_f64(2.0)?, SizeErrorStatus::Exact)
    );
    let even_113 = FloatBinary128::from_ne_bytes(exp0_bits.to_ne_bytes());
    assert_eq!(even_113.checked_add(half_ulp).0, even_113);

    let num_es = FloatBinary128::from_ne_bytes((exp0_bits | 0x3).to_ne_bytes());
    let den_es = FloatBinary128::from_ne_bytes((exp0_bits | 0x2).to_ne_bytes());
    let _ignored = num_es.checked_div(den_es);

    let one_plus_eighth = FloatBinary128::from_f64(1.125)?;
    let minus_one = FloatBinary128::from_f64(-1.0)?;
    assert_eq!(
        one_plus_eighth.checked_add(minus_one).0,
        FloatBinary128::from_f64(0.125)?
    );
    assert_eq!(
        FloatBinary128::from_f64(1.0)?
            .checked_add(FloatBinary128::from_f64(1.5)?)
            .0,
        FloatBinary128::from_f64(2.5)?
    );

    let min_norm_all1 =
        FloatBinary128::from_ne_bytes(((1_u128 << 112) | ((1_u128 << 112) - 1)).to_ne_bytes());
    let min_norm_even =
        FloatBinary128::from_ne_bytes(((1_u128 << 112) | ((1_u128 << 112) - 3)).to_ne_bytes());
    let two = FloatBinary128::from_f64(2.0)?;
    let (promoted, _) = min_norm_all1.checked_div(two);
    assert_eq!(u128::from_ne_bytes(promoted.to_ne_bytes()) >> 112, 1);
    let (sub_even, _) = min_norm_even.checked_div(two);
    assert_eq!(u128::from_ne_bytes(sub_even.to_ne_bytes()) >> 112, 0);
    let pow2_64 = FloatBinary128::from_ne_bytes(((0x3FFF_u128 + 64) << 112).to_ne_bytes());
    let _ignored = min_norm_all1.checked_div(pow2_64);
    let diff4_small =
        FloatBinary128::from_ne_bytes((((0x3FFF_u128 - 4) << 112) | 0x1).to_ne_bytes());
    let _ignored = even_113.checked_add(diff4_small);

    let sub_51 = FloatBinary128::from_ne_bytes((1_u128 << 50).to_ne_bytes());
    let sub_64 = FloatBinary128::from_ne_bytes((1_u128 << 63).to_ne_bytes());
    let sub_65 = FloatBinary128::from_ne_bytes((1_u128 << 64).to_ne_bytes());
    let big_norm = FloatBinary128::from_ne_bytes(((0x7530_u128 << 112) | 0x1).to_ne_bytes());
    let _ignored = sub_51.checked_mul(big_norm);
    let _ignored = sub_64.checked_mul(big_norm);
    let _ignored = sub_65.checked_mul(big_norm);
    Ok(())
}

/// Covers binary128 string parsing, overflow conversion, and `format_general` rounding edges.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_float_binary128_parse_and_format_coverage() -> Result<()> {
    let mode = RoundingMode::NearestEven;
    let two = FloatBinary128::from_f64(2.0)?;
    assert_eq!(
        FloatBinary128::parse_str("1E36")?
            .to_fixed_decimal(2, mode)?
            .1,
        SizeErrorStatus::Exact
    );
    assert_eq!(
        FloatBinary128::parse_str("1E80")?
            .to_fixed_decimal(2, mode)?
            .1,
        SizeErrorStatus::Overflowed
    );
    assert_eq!(
        FloatBinary128::parse_str("1E300")?
            .to_fixed_decimal(2, mode)?
            .1,
        SizeErrorStatus::Overflowed
    );
    let _ignored = FloatBinary128::parse_str("900000000000000000000000000000000000000000000000")?;
    let _ignored = FloatBinary128::parse_str(&((1_u128 << 127).to_string() + "0"))?;
    assert!(FloatBinary128::parse_str("1.2.3").is_err());

    assert_eq!(two.format_general(10, 1, b'.')?, b"2");
    assert_eq!(
        FloatBinary128::from_f64(1.25)?.format_general(2, 1, b'.')?,
        b"1.2"
    );
    assert_eq!(
        FloatBinary128::from_f64(9.99)?.format_general(2, 1, b'.')?,
        b"10"
    );
    assert_eq!(
        FloatBinary128::parse_str("5E-10")?.format_general(1, 1, b'.')?,
        b"5E-10"
    );
    assert_eq!(
        FloatBinary128::parse_str("1.5E-10")?.format_general(2, 1, b'.')?,
        b"1.5E-10"
    );
    Ok(())
}

/// Covers BID64/BID128 wide `FixedDecimal` conversion, `parse_str` edges, signed division, and non-canonical cohorts.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_decimal_bid_cohort_and_parse_edges_coverage() -> Result<()> {
    let mode = RoundingMode::NearestEven;
    let big_fd = FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::MAX, DecimalSign::Positive),
        40,
    )?;
    let _ignored = Decimal64Bid::from_fixed_decimal(&big_fd, mode)?;
    let _ignored = Decimal128Bid::from_fixed_decimal(&big_fd, mode)?;
    let max_n76 = FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::MAX, DecimalSign::Positive),
        -76,
    )?;
    assert!(Decimal64Bid::from_fixed_decimal(&max_n76, mode).is_err());
    assert!(Decimal128Bid::from_fixed_decimal(&max_n76, mode).is_err());
    assert!(Decimal64Bid::parse_str("bad", mode).is_err());
    assert_eq!(
        Decimal64Bid::parse_str("1E9999", mode)?.1,
        SizeErrorStatus::Overflowed
    );
    assert_eq!(
        Decimal64Bid::parse_str("1E500", mode)?.1,
        SizeErrorStatus::Overflowed
    );
    let (d64_v, st64) = Decimal64Bid::parse_str("12.5", mode)?;
    assert_eq!(
        (d64_v.format_general(1, b'.')?, st64),
        (b"12.5".to_vec(), SizeErrorStatus::Exact)
    );
    let _ignored = Decimal128Bid::parse_str("1000000000000000000000000000000000000", mode)?;
    let _ignored = Decimal128Bid::parse_str("1111111111111111111111111111111111111", mode)?;
    let (small_bid, _) = Decimal128Bid::parse_str("1.23", mode)?;
    let (large_bid, _) = Decimal128Bid::parse_str("100", mode)?;
    let _ignored = small_bid.checked_add(large_bid, mode);
    let (p38_a, _) = Decimal128Bid::parse_str("1000000000000000000000000000000000", mode)?;
    let (p38_b, _) = Decimal128Bid::parse_str("0.000012", mode)?;
    let _ignored = p38_a.checked_add(p38_b, mode);
    let p38_exact_b = Decimal128Bid::from_fixed_decimal(
        &FixedDecimal::try_new(SignedInt256::from_i128(1000), 6)?,
        mode,
    )?;
    let _ignored = p38_a.checked_add(p38_exact_b, mode);
    let (neg_six, _) = Decimal128Bid::parse_str("-6", mode)?;
    let (pos_two, _) = Decimal128Bid::parse_str("2", mode)?;
    assert_eq!(
        neg_six
            .checked_div(pos_two, mode)
            .0
            .format_general(1, b'.')?,
        b"-3"
    );

    let cohort_1200 = Decimal128Bid::from_ne_bytes(((0x1820_u128 << 113) | 0x04B0).to_ne_bytes());
    assert_eq!(cohort_1200.format_general(1, b'.')?, b"1200");
    let exp0_12 = Decimal128Bid::from_ne_bytes(((0x1820_u128 << 113) | 0x000C).to_ne_bytes());
    assert_eq!(exp0_12.format_general(1, b'.')?, b"12");
    let exp_pos_sci = Decimal64Bid::parse_str("12E20", mode)?.0;
    assert_eq!(exp_pos_sci.format_general(1, b'.')?, b"12E20");
    let exp_neg_sci = Decimal64Bid::parse_str("12E-10", mode)?.0;
    assert_eq!(exp_neg_sci.format_general(1, b'.')?, b"12E-10");
    Ok(())
}

/// Covers all `FloatBinary128::to_f64_with_rounding` overflow/subnormal/tie/carry branches and `wide_int` edges.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_float_binary128_to_f64_and_wide_int_closure() -> Result<()> {
    use core::fmt::Write as _;

    // Direct exp64 >= 0x7FF overflow to +Infinity.
    let huge = FloatBinary128::from_ne_bytes((17500_u128 << 112).to_ne_bytes());
    assert_eq!(
        huge.to_f64_with_rounding(RoundingMode::NearestEven)?,
        f64::INFINITY
    );

    // Subnormal f64 (`exp64 == 0` -> `exp128 = 15360`, `shr = 61`, `half = 1 << 60`):
    // Truncation, rem > half, rem == half (odd q), and rem == half (even q).
    let sub_base = 15360_u128 << 112;
    let sub_gt = FloatBinary128::from_ne_bytes((sub_base | (1_u128 << 60) | 1).to_ne_bytes());
    assert!(sub_gt.to_f64_with_rounding(RoundingMode::Truncation)? > 0.0);
    assert!(sub_gt.to_f64_with_rounding(RoundingMode::NearestEven)? > 0.0);
    let sub_tie_odd =
        FloatBinary128::from_ne_bytes((sub_base | (1_u128 << 61) | (1_u128 << 60)).to_ne_bytes());
    assert!(sub_tie_odd.to_f64_with_rounding(RoundingMode::NearestEven)? > 0.0);
    let sub_tie_even = FloatBinary128::from_ne_bytes((sub_base | (1_u128 << 60)).to_ne_bytes());
    assert!(sub_tie_even.to_f64_with_rounding(RoundingMode::NearestEven)? > 0.0);

    // Normal f64 (`exp128 = 16383`, `half60 = 1 << 59`): Truncation, rem > half, tie odd, tie even.
    let norm_base = 16383_u128 << 112;
    let norm_gt = FloatBinary128::from_ne_bytes((norm_base | (1_u128 << 59) | 1).to_ne_bytes());
    assert_eq!(norm_gt.to_f64_with_rounding(RoundingMode::Truncation)?, 1.0);
    assert!(norm_gt.to_f64_with_rounding(RoundingMode::NearestEven)? > 1.0);
    let norm_tie_odd =
        FloatBinary128::from_ne_bytes((norm_base | (1_u128 << 60) | (1_u128 << 59)).to_ne_bytes());
    assert!(norm_tie_odd.to_f64_with_rounding(RoundingMode::NearestEven)? > 1.0);
    let norm_tie_even = FloatBinary128::from_ne_bytes((norm_base | (1_u128 << 59)).to_ne_bytes());
    assert_eq!(
        norm_tie_even.to_f64_with_rounding(RoundingMode::NearestEven)?,
        1.0
    );

    // Mantissa rounding carry (`q53 >> 53 != 0`) both below `0x7FF` and overflowing into `0x7FF`.
    let mask52 = ((1_u128 << 52) - 1) << 60;
    let carry_norm =
        FloatBinary128::from_ne_bytes((norm_base | mask52 | (3_u128 << 58)).to_ne_bytes());
    assert_eq!(
        carry_norm.to_f64_with_rounding(RoundingMode::NearestEven)?,
        2.0
    );
    let carry_inf = FloatBinary128::from_ne_bytes(
        ((17406_u128 << 112) | mask52 | (3_u128 << 58)).to_ne_bytes(),
    );
    assert_eq!(
        carry_inf.to_f64_with_rounding(RoundingMode::NearestEven)?,
        f64::INFINITY
    );

    // `Uint256::checked_mul` accumulator overflow (`acc.checked_add(shifted)`), `SignedInt256` div-by-zero & fmt error.
    let mul_a = Uint256::from_limbs([0, 0, u64::MAX, 0]);
    let mul_b = Uint256::from_limbs([u64::MAX, 1, 0, 0]);
    assert!(mul_a.checked_mul(mul_b).is_none());
    assert!(
        SignedInt256::from_i64(7)
            .checked_div_rem(SignedInt256::ZERO)
            .is_err()
    );
    assert!(write!(&mut AlwaysFailFmtWriter, "{}", SignedInt256::from_i64(-9)).is_err());
    Ok(())
}

/// Verifies 16-byte (`WASM simd128`) chunked BCD and plain zoned-digit validators across chunk and remainder boundaries.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn simd128_16_byte_packed_and_zoned_digit_validation_coverage() -> Result<()> {
    use coblang_decimal::{
        OverpunchDialect, all_bcd_digit_pairs_valid_16, all_plain_zoned_digits_valid_16,
    };

    assert!(all_bcd_digit_pairs_valid_16(&[]));
    let valid_bcd_35 = vec![0x19_u8; 35];
    assert!(all_bcd_digit_pairs_valid_16(&valid_bcd_35));
    for (idx, bad_byte) in [(0_usize, 0xA0_u8), (15, 0x0A), (16, 0xF1), (34, 0x1E)] {
        let mut bad = valid_bcd_35.clone();
        if let Some(slot) = bad.get_mut(idx) {
            *slot = bad_byte;
        }
        assert!(!all_bcd_digit_pairs_valid_16(&bad));
    }

    for (dialect, zero_b, bad_b) in [
        (OverpunchDialect::AsciiGnu, b'0', b'A'),
        (OverpunchDialect::EbcdicIbm, 0xF0, 0xC1),
    ] {
        assert!(all_plain_zoned_digits_valid_16(&[], dialect));
        let valid_zoned: Vec<u8> = (0..35_u8).map(|i| zero_b + (i % 10)).collect();
        assert!(all_plain_zoned_digits_valid_16(&valid_zoned, dialect));
        for idx in [0_usize, 15, 16, 31, 32, 34] {
            let mut bad = valid_zoned.clone();
            if let Some(slot) = bad.get_mut(idx) {
                *slot = bad_b;
            }
            assert!(!all_plain_zoned_digits_valid_16(&bad, dialect));
        }
    }
    core::hint::black_box(Ok(()))
}

/// Verifies invalid embedded-leading overpunch decoding and >128-bit `to_exact_i32` rejection.
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new`, `ScaleFactor::try_new`, or `FixedDecimal::try_new` fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn embedded_leading_bad_overpunch_and_wide_to_exact_i32_none() -> Result<()> {
    let lead_layout = ZonedLayout {
        digits: DigitCount::try_new(3)?,
        scale: ScaleFactor::ZERO,
        sign: SignPlacement::EmbeddedLeading,
        blank_zero: BlankZeroMode::RetainZero,
        dialect: OverpunchDialect::AsciiGnu,
    };
    assert!(decode_zoned(b"~12", lead_layout).is_err());

    let wide = FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::MAX, DecimalSign::Positive),
        0,
    )?;
    assert_eq!(wide.to_exact_i32(), None);
    Ok(())
}

/// Verifies zoned digit/sign decode error propagation across all `SignPlacement` variants and `transcode_bytes` decode errors.
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn zoned_digit_sign_and_charset_transcode_error_regions() -> Result<()> {
    use coblang_decimal::charset::{Codepage, UnmappedCharPolicy, transcode_bytes};

    let d2 = DigitCount::try_new(2)?;
    let mk_layout = |sign: SignPlacement| ZonedLayout {
        digits: d2,
        scale: ScaleFactor::ZERO,
        sign,
        blank_zero: BlankZeroMode::RetainZero,
        dialect: OverpunchDialect::AsciiGnu,
    };

    assert!(decode_zoned(b"1X", mk_layout(SignPlacement::Unsigned)).is_err());
    assert!(decode_zoned(b"+1X", mk_layout(SignPlacement::SeparateLeading)).is_err());
    assert!(decode_zoned(b"12?", mk_layout(SignPlacement::SeparateTrailing)).is_err());
    assert!(decode_zoned(b"1X+", mk_layout(SignPlacement::SeparateTrailing)).is_err());
    assert!(decode_zoned(b"0X", mk_layout(SignPlacement::EmbeddedLeading)).is_err());

    assert!(
        transcode_bytes(
            &[0xFF],
            Codepage::Utf8,
            Codepage::Iso8859_1,
            UnmappedCharPolicy::StrictError,
        )
        .is_err()
    );
    Ok(())
}

/// Verifies IEEE 754 `narrow_f64_to_f32` across zeros, normals, subnormals, tie-to-even, overflow, and `Inf`/`NaN`.
///
/// # Errors
///
/// Returns `CoblangError` if any setup helper fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn narrow_f64_to_f32_exhausts_ieee754_rounding_and_special_branches() -> Result<()> {
    use coblang_decimal::narrow_f64_to_f32;

    // Signed zeros & deep underflow (`exp64 < 873`):
    assert_eq!(narrow_f64_to_f32(0.0_f64).to_bits(), 0.0_f32.to_bits());
    assert_eq!(narrow_f64_to_f32(-0.0_f64).to_bits(), (-0.0_f32).to_bits());
    assert_eq!(narrow_f64_to_f32(1.0e-60_f64).to_bits(), 0.0_f32.to_bits());
    assert_eq!(
        narrow_f64_to_f32(-1.0e-60_f64).to_bits(),
        (-0.0_f32).to_bits()
    );

    // Special values (`exp64 == 0x7FF`): `+Inf`, `-Inf`, and quiet `NaN` with payload:
    assert_eq!(
        narrow_f64_to_f32(f64::INFINITY).to_bits(),
        f32::INFINITY.to_bits()
    );
    assert_eq!(
        narrow_f64_to_f32(f64::NEG_INFINITY).to_bits(),
        f32::NEG_INFINITY.to_bits()
    );
    let nan_with_payload = f64::from_bits(0x7FF8_1234_5678_9ABC);
    let narrowed_nan = narrow_f64_to_f32(nan_with_payload);
    assert!(narrowed_nan.is_nan());

    // Exponent overflow (`exp64 > 1150`):
    assert_eq!(
        narrow_f64_to_f32(1.0e100_f64).to_bits(),
        f32::INFINITY.to_bits()
    );
    assert_eq!(
        narrow_f64_to_f32(-1.0e100_f64).to_bits(),
        f32::NEG_INFINITY.to_bits()
    );

    // Subnormal range (`873 <= exp64 < 897`): exact tie to 0 (even), > tie to 1, and odd tie to 2:
    let half_min_sub = f64::from_bits(873_u64 << 52);
    assert_eq!(narrow_f64_to_f32(half_min_sub).to_bits(), 0);
    let above_half_min_sub = f64::from_bits((873_u64 << 52) | 1);
    assert_eq!(narrow_f64_to_f32(above_half_min_sub).to_bits(), 1);
    let one_and_half_min_sub = f64::from_bits((874_u64 << 52) | (1_u64 << 51));
    assert_eq!(narrow_f64_to_f32(one_and_half_min_sub).to_bits(), 2);

    // Normal range (`897 <= exp64 <= 1150`): exact, round down (`rem < half`), tie-even, tie-odd, and `rem > half`:
    let (dec_sample, _) = FixedDecimal::from_f64(1.5_f64, 1, RoundingMode::NearestEven)?;
    assert_eq!(encode_comp1_ne(&dec_sample), 1.5_f32.to_ne_bytes());
    assert_eq!(narrow_f64_to_f32(1.5_f64).to_bits(), 1.5_f32.to_bits());
    let even_tie = f64::from_bits((1023_u64 << 52) | (1_u64 << 28));
    assert_eq!(narrow_f64_to_f32(even_tie).to_bits(), 1.0_f32.to_bits());
    let odd_tie = f64::from_bits((1023_u64 << 52) | (1_u64 << 29) | (1_u64 << 28));
    assert_eq!(narrow_f64_to_f32(odd_tie).to_bits(), 1.0_f32.to_bits() + 2);
    let above_tie = f64::from_bits((1023_u64 << 52) | (1_u64 << 28) | 1);
    assert_eq!(
        narrow_f64_to_f32(above_tie).to_bits(),
        1.0_f32.to_bits() + 1
    );
    Ok(())
}
