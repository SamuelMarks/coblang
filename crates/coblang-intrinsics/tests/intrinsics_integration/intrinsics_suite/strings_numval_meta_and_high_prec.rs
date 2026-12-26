//! Split test slice `strings_numval_meta_and_high_prec` for `intrinsics_suite`.

use super::*;

/// Verifies `BASECONVERT`, `BOOLEAN-OF-INTEGER`, `INTEGER-OF-BOOLEAN`, `BIT-*`, and `HEX-*`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn strings_base_boolean_bit_and_hex_coverage() -> Result<()> {
    assert!(NumericBase::try_new(1).is_err());
    assert!(NumericBase::try_new(37).is_err());
    let b2 = NumericBase::try_new(2)?;
    let b10 = NumericBase::try_new(10)?;
    let b16 = NumericBase::try_new(16)?;
    let b36 = NumericBase::try_new(36)?;
    assert_eq!(str_baseconvert(b"0", b10, b16)?, b"0");
    assert_eq!(str_baseconvert(b"+255", b10, b16)?, b"FF");
    assert_eq!(str_baseconvert(b" -ff ", b16, b10)?, b"-255");
    assert_eq!(str_baseconvert(b"Z", b36, b2)?, b"100011");
    for bad_bc in [&b"   "[..], b"+", b"1$0", b"102"] {
        assert!(str_baseconvert(bad_bc, b2, b10).is_err());
    }
    let over_mul = vec![b'Z'; 60];
    assert!(str_baseconvert(&over_mul, b36, b10).is_err());
    let max_str = Uint256::MAX.to_string();
    let max_plus_1 = format!("{}9", &max_str[..max_str.len() - 1]);
    assert!(str_baseconvert(max_plus_1.as_bytes(), b10, b16).is_err());

    assert_eq!(str_boolean_of_integer(&dec("5"), 4)?, b"0101");
    assert_eq!(str_integer_of_boolean(b"0101")?, dec("5"));
    assert!(str_boolean_of_integer(&dec("5"), 0).is_err());
    assert!(str_boolean_of_integer(&dec("-1"), 4).is_err());
    assert!(str_boolean_of_integer(&dec("1.5"), 4).is_err());
    assert!(str_integer_of_boolean(b"").is_err());
    assert!(str_integer_of_boolean(&vec![b'0'; 257]).is_err());
    assert!(str_integer_of_boolean(b"012").is_err());

    assert_eq!(str_bit_of(b"A"), b"01000001");
    assert_eq!(str_bit_to_char(b"01000001")?, b"A");
    assert!(str_bit_to_char(b"").is_err());
    assert!(str_bit_to_char(b"0101").is_err());
    assert!(str_bit_to_char(b"0100000X").is_err());

    assert_eq!(str_hex_of(b"\x0F\xA5"), b"0FA5");
    assert_eq!(str_hex_to_char(b"0Fa5")?, b"\x0F\xA5");
    assert!(str_hex_to_char(b"").is_err());
    assert!(str_hex_to_char(b"0F0").is_err());
    assert!(str_hex_to_char(b"0G").is_err());
    Ok(())
}

/// Verifies ISO 2023 `CONVERT`, `STANDARD-COMPARE`, and `LOCALE-COMPARE`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn strings_convert_and_collation_compare_coverage() -> Result<()> {
    assert_eq!(
        str_convert(
            b"ab-c",
            ConvertSpec::Alphabet {
                from_chars: b"abc",
                to_chars: b"ABC",
            },
        )?,
        b"AB-C"
    );
    assert!(
        str_convert(
            b"a",
            ConvertSpec::Alphabet {
                from_chars: b"ab",
                to_chars: b"A",
            },
        )
        .is_err()
    );
    for plain in [&b"M"[..], b"Ma", b"Man", b"\xFB\xFF\x00Hello"] {
        let b64 = str_convert(
            plain,
            ConvertSpec::Format {
                source: ConvertFormat::Alphanumeric,
                target: ConvertFormat::Base64,
            },
        )?;
        let round = str_convert(
            &b64,
            ConvertSpec::Format {
                source: ConvertFormat::Base64,
                target: ConvertFormat::Alphanumeric,
            },
        )?;
        assert_eq!(round, plain);
    }
    let hex_lo = str_convert(
        b"\xAB",
        ConvertSpec::Format {
            source: ConvertFormat::Alphanumeric,
            target: ConvertFormat::HexLower,
        },
    )?;
    let bits = str_convert(
        &hex_lo,
        ConvertSpec::Format {
            source: ConvertFormat::HexLower,
            target: ConvertFormat::BitString,
        },
    )?;
    assert_eq!(
        str_convert(
            &bits,
            ConvertSpec::Format {
                source: ConvertFormat::BitString,
                target: ConvertFormat::HexUpper,
            },
        )?,
        b"AB"
    );
    for bad_b64 in [
        &b"ABC"[..],
        b"!BCD",
        b"AB=D",
        b"AA==AAAA",
        b"AB$=AAAA",
        b"AAA=AAAA",
        b"AAA$",
    ] {
        assert!(
            str_convert(
                bad_b64,
                ConvertSpec::Format {
                    source: ConvertFormat::Base64,
                    target: ConvertFormat::Alphanumeric,
                },
            )
            .is_err()
        );
    }
    Ok(())
}

/// Verifies `STANDARD-COMPARE` and `LOCALE-COMPARE` cultural and custom collation ordering.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn strings_collation_compare_coverage() -> Result<()> {
    assert_eq!(CompareIndicator::Less.as_byte(), b'<');
    assert_eq!(CompareIndicator::Equal.as_byte(), b'=');
    assert_eq!(CompareIndicator::Greater.as_byte(), b'>');
    assert_eq!(CompareIndicator::Less.as_str(), "<");
    assert_eq!(CompareIndicator::Equal.as_str(), "=");
    assert_eq!(CompareIndicator::Greater.as_str(), ">");

    assert_eq!(
        str_standard_compare(b"abc", b"ABC", CollatingTable::NativeAscii, Some(1))?,
        CompareIndicator::Equal
    );
    assert_eq!(
        str_standard_compare(b"abc", b"ABC", CollatingTable::NativeAscii, Some(3))?,
        CompareIndicator::Less
    );
    assert_eq!(
        str_standard_compare(b"z", b"a", CollatingTable::NativeAscii, None)?,
        CompareIndicator::Greater
    );
    let mut rev_ab = [0_u8; 256];
    rev_ab[0] = b'b';
    rev_ab[1] = b'a';
    assert_eq!(
        str_standard_compare(b"b", b"z", CollatingTable::Custom(&rev_ab), Some(4))?,
        CompareIndicator::Less
    );
    assert!(str_standard_compare(b"a", b"b", CollatingTable::NativeAscii, Some(0)).is_err());

    assert_eq!(
        str_locale_compare(b"a", b"A", Some("C"))?,
        CompareIndicator::Greater
    );
    assert_eq!(
        str_locale_compare(b"a", b"A", Some("POSIX"))?,
        CompareIndicator::Greater
    );
    assert_eq!(
        str_locale_compare(b"a", b"A", None)?,
        CompareIndicator::Less
    );
    assert_eq!(
        str_locale_compare(b"a", b"b", Some("en_US"))?,
        CompareIndicator::Less
    );
    assert!(str_locale_compare(b"a", b"b", Some("  ")).is_err());
    Ok(())
}

/// Verifies `CHAR-NATIONAL`, `DISPLAY-OF`, `NATIONAL-OF`, and ISO 2023 `U*` Unicode intrinsics.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn meta_national_and_unicode_intrinsics_coverage() -> Result<()> {
    assert_eq!(
        meta_char_national(66, NationalByteOrder::BigEndian)?,
        vec![0x00, 0x41]
    );
    assert_eq!(
        meta_char_national(66, NationalByteOrder::LittleEndian)?,
        vec![0x41, 0x00]
    );
    assert_eq!(
        meta_char_national(0x1F600 + 1, NationalByteOrder::BigEndian)?,
        vec![0xD8, 0x3D, 0xDE, 0x00]
    );
    for bad_ord in [i64::MIN, 0, 0xD801, 0x11_0001] {
        assert!(meta_char_national(bad_ord, NationalByteOrder::BigEndian).is_err());
    }

    let nat_be = meta_national_of(
        b"HI",
        Codepage::Iso8859_1,
        NationalByteOrder::BigEndian,
        UnmappedCharPolicy::StrictError,
    )?;
    assert_eq!(nat_be, vec![0x00, b'H', 0x00, b'I']);
    assert_eq!(
        meta_display_of(
            &nat_be,
            NationalByteOrder::BigEndian,
            Codepage::Iso8859_1,
            UnmappedCharPolicy::StrictError,
        )?,
        b"HI"
    );
    assert!(
        meta_national_of(
            &[0xFF],
            Codepage::Utf8,
            NationalByteOrder::LittleEndian,
            UnmappedCharPolicy::StrictError,
        )
        .is_err()
    );
    assert!(
        meta_display_of(
            &[0x20, 0xAC],
            NationalByteOrder::BigEndian,
            Codepage::Iso8859_1,
            UnmappedCharPolicy::StrictError,
        )
        .is_err()
    );
    Ok(())
}

/// Verifies ISO 2023 `ULENGTH`, `UPOS`, `USUBSTR`, `USUPPLEMENTARY`, `UVALID`, and `UWIDTH`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn meta_unicode_u_family_coverage() -> Result<()> {
    let sample = "A\u{00E9}\u{1F600}B";
    let u8_in = UnicodeSlice::Utf8(sample.as_bytes());
    let big_vec = meta_national_of(
        sample.as_bytes(),
        Codepage::Utf8,
        NationalByteOrder::BigEndian,
        UnmappedCharPolicy::StrictError,
    )?;
    let little_vec = meta_national_of(
        sample.as_bytes(),
        Codepage::Utf8,
        NationalByteOrder::LittleEndian,
        UnmappedCharPolicy::StrictError,
    )?;
    let big_in = UnicodeSlice::Utf16Be(&big_vec);
    let little_in = UnicodeSlice::Utf16Le(&little_vec);

    assert_eq!(meta_uvalid(u8_in), 0);
    assert_eq!(meta_uvalid(big_in), 0);
    assert_eq!(meta_uvalid(little_in), 0);
    assert_eq!(meta_ulength(u8_in)?, 4);
    assert_eq!(meta_ulength(big_in)?, 4);
    assert_eq!(meta_ulength(little_in)?, 4);
    assert_eq!(meta_upos(u8_in, 3)?, 4);
    assert_eq!(meta_upos(big_in, 4)?, 5);
    assert_eq!(meta_uwidth(u8_in, 3)?, 4);
    assert_eq!(meta_uwidth(little_in, 3)?, 4);
    assert_eq!(meta_usupplementary(u8_in)?, 4);
    assert_eq!(meta_usupplementary(big_in)?, 3);
    assert_eq!(meta_usupplementary(UnicodeSlice::Utf8(b"AB"))?, 0);

    assert_eq!(meta_usubstr(u8_in, 2, 2)?, "\u{00E9}\u{1F600}".as_bytes());
    assert_eq!(meta_usubstr(big_in, 1, 1)?, vec![0x00, b'A']);
    assert_eq!(meta_usubstr(little_in, 5, 0)?, Vec::<u8>::new());

    assert!(meta_upos(u8_in, 0).is_err());
    assert!(meta_upos(u8_in, 5).is_err());
    assert!(meta_uwidth(u8_in, 0).is_err());
    assert!(meta_uwidth(u8_in, 5).is_err());
    assert!(meta_usubstr(u8_in, 0, 1).is_err());
    assert!(meta_usubstr(u8_in, 6, 0).is_err());
    assert!(meta_usubstr(u8_in, 3, 3).is_err());

    let bad_u8 = UnicodeSlice::Utf8(&[b'A', 0xFF]);
    assert_eq!(meta_uvalid(bad_u8), 2);
    assert!(meta_ulength(bad_u8).is_err());
    assert!(meta_upos(bad_u8, 1).is_err());
    assert!(meta_usubstr(bad_u8, 1, 1).is_err());
    assert!(meta_usupplementary(bad_u8).is_err());
    assert!(meta_uwidth(bad_u8, 1).is_err());

    for bad_16 in [
        &[0x00_u8][..],
        &[0xDC, 0x00],
        &[0xD8, 0x00],
        &[0xD8, 0x00, 0x00, 0x41],
    ] {
        assert_eq!(meta_uvalid(UnicodeSlice::Utf16Be(bad_16)), 1);
    }
    Ok(())
}

/// Verifies `CONTENT-OF`, `CURRENCY-SYMBOL`, `MODULE-*`, `EXCEPTION-*`, and `UUID4`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn meta_reflection_exceptions_and_uuid4_coverage() -> Result<()> {
    assert_eq!(meta_content_of(Some(b"HELLO\0WORLD"), None)?, b"HELLO");
    assert_eq!(meta_content_of(Some(b"HELLO"), None)?, b"HELLO");
    assert_eq!(meta_content_of(Some(b"HELLO"), Some(3))?, b"HEL");
    assert!(meta_content_of(None, None).is_err());
    assert!(meta_content_of(Some(b"HI"), Some(5)).is_err());

    assert_eq!(meta_currency_symbol("")?, "$");
    assert_eq!(meta_currency_symbol("EUR")?, "EUR");
    assert!(meta_currency_symbol("\x07").is_err());
    assert!(meta_currency_symbol("\x7F").is_err());

    let mod_info = ModuleReflectionInfo {
        module_id: String::from("PAYROLL"),
        caller_id: String::from("MAIN"),
        compile_date_yyyymmdd: *b"20261119",
        compile_time_hhmmss: *b"143000",
        formatted_compile_date: String::from("2026-11-19T14:30:00Z"),
        module_path: String::from("/bin/payroll"),
        module_source: String::from("payroll.cob"),
    };
    assert_eq!(meta_module_id(&mod_info), "PAYROLL");
    assert_eq!(meta_module_name(&mod_info), "PAYROLL");
    assert_eq!(meta_module_caller_id(&mod_info), "MAIN");
    assert_eq!(&meta_module_date(&mod_info), b"20261119");
    assert_eq!(&meta_module_time(&mod_info), b"143000");
    assert_eq!(
        meta_module_formatted_date(&mod_info),
        "2026-11-19T14:30:00Z"
    );
    assert_eq!(meta_module_path(&mod_info), "/bin/payroll");
    assert_eq!(meta_module_source(&mod_info), "payroll.cob");

    let cleared = ExceptionReflectionState::default();
    assert_eq!(meta_exception_file(&cleared), "00");
    assert_eq!(meta_exception_location(&cleared), " ");
    assert_eq!(
        meta_exception_status(&cleared),
        [b' '; EXCEPTION_REGISTER_WIDTH]
    );
    assert_eq!(
        meta_exception_statement(&cleared),
        [b' '; EXCEPTION_REGISTER_WIDTH]
    );

    let active = ExceptionReflectionState {
        status_name: Some(String::from("ec-io-at-end")),
        statement_verb: Some(String::from("read")),
        location: Some(String::from("PAYROLL;P1;88")),
        io_status: *b"10",
        file_name: String::from("IN-FILE"),
    };
    assert_eq!(meta_exception_file(&active), "10IN-FILE");
    assert_eq!(
        meta_exception_file_n(&active, NationalByteOrder::BigEndian).len(),
        18
    );
    assert_eq!(meta_exception_location(&active), "PAYROLL;P1;88");
    assert_eq!(
        meta_exception_location_n(&active, NationalByteOrder::LittleEndian).len(),
        26
    );
    let empty_loc = ExceptionReflectionState {
        location: Some(String::new()),
        ..cleared
    };
    assert_eq!(meta_exception_location(&empty_loc), " ");
    assert!(meta_exception_status(&active).starts_with(b"EC-IO-AT-END "));
    assert!(meta_exception_statement(&active).starts_with(b"READ "));

    let mut g_zero = Uuid4Generator::from_seeds(0, 0);
    let mut g_cancel = Uuid4Generator::from_seeds(0xA076_1D64_78BD_642F, 1);
    let mut g_sys = Uuid4Generator::from_system_clock();
    for u in [
        meta_uuid4(&mut g_zero),
        meta_uuid4(&mut g_cancel),
        meta_uuid4(&mut g_sys),
        meta_uuid4_from_entropy([
            0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0xFE, 0xDC, 0xBA, 0x98, 0x76, 0x54,
            0x32, 0x10,
        ]),
    ] {
        assert_eq!(u.len(), 36);
        assert_eq!((u[8], u[13], u[18], u[23]), (b'-', b'-', b'-', b'-'));
        assert_eq!(u[14], b'4');
        assert!(matches!(u[19], b'8' | b'9' | b'a' | b'b'));
    }
    Ok(())
}

/// Covers high-precision fixed-point transcendental, statistical, ISO-8601, and `NUMVAL` branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn high_precision_math_stats_datetime_and_numval_branch_coverage() -> Result<()> {
    let half = FixedDecimal::parse_str("0.5")?;
    let neg_half = FixedDecimal::parse_str("-0.5")?;
    let neg_two = FixedDecimal::from_i64(-2);
    let huge_sq = FixedDecimal::parse_str("100000000000000000000000000000000000000")?;
    let near_pi_2 = FixedDecimal::parse_str("1.57079632679489661923132169163975144209")?;

    assert!(math_sin(&half).to_f64() > 0.47);
    assert!(
        math_cos(&FixedDecimal::parse_str("-0.2345")?)
            .to_string()
            .starts_with("0.97263064125625818471341696241456141")
    );
    assert!(
        math_asin(&FixedDecimal::parse_str("-0.2345")?)?
            .to_string()
            .starts_with("-0.23670419431334681587017874688345882")
    );
    assert!(
        stats_annuity(&FixedDecimal::from_i64(3), &FixedDecimal::from_i64(5))?
            .to_string()
            .starts_with("3.00293255131964809384164222873900293")
    );
    assert!(math_sin(&huge_sq).to_f64().abs() <= 1.0);
    let ten_pow_40 = FixedDecimal::parse_str("10000000000000000000000000000000000000000")?;
    assert!(math_sin(&ten_pow_40).to_f64().abs() <= 1.0);
    assert!(math_cos(&half).to_f64() > 0.87);
    assert!(math_tan(&half).to_f64() > 0.54);
    assert!(math_tan(&near_pi_2).to_f64().abs() > 1.0e35);
    assert!(math_atan(&FixedDecimal::ZERO).is_zero());
    assert!(math_atan(&neg_two).is_negative());
    assert!(math_asin(&half)?.to_f64() > 0.52);
    assert!(math_asin(&FixedDecimal::from_i64(-1))?.is_negative());
    assert!(math_acos(&neg_half)?.to_f64() > 2.09);
    assert!(math_sqrt(&FixedDecimal::from_i64(1000))?.to_f64() > 31.6);
    assert!(math_sqrt(&huge_sq)?.to_f64() > 1.0e18);
    assert!(math_exp(&FixedDecimal::from_i64(-95))?.is_zero());
    assert!(math_exp(&FixedDecimal::parse_str("0.1")?)?.to_f64() > 1.1);
    assert!(math_exp(&FixedDecimal::from_i64(-5))?.to_f64() < 0.01);
    assert!(math_exp(&FixedDecimal::from_i64(120))?.to_f64() > 1.0e50);
    assert!(math_log(&FixedDecimal::parse_str("3.5")?)?.to_f64() > 1.25);

    // ANNUITY large/tiny rates + VARIANCE small/medium/huge magnitudes.
    let ann_big = stats_annuity(&FixedDecimal::from_i64(10), &FixedDecimal::from_i64(100))?;
    assert!(ann_big.to_f64() > 9.9);
    let tiny_rate = FixedDecimal::parse_str("0.0000000000000000000000000000000000000001")?;
    let ann_tiny = stats_annuity(&tiny_rate, &FixedDecimal::from_i64(2))?;
    assert!((ann_tiny.to_f64() - 0.5).abs() < 1.0e-6);
    let small_vals = [half, FixedDecimal::parse_str("1.5")?];
    assert!(stats_variance(&small_vals)?.to_f64() > 0.24);
    let med_vals = [FixedDecimal::from_i64(100), FixedDecimal::from_i64(200)];
    assert!(
        stats_variance(&med_vals)?
            .cmp_numeric(&FixedDecimal::from_i64(2500))
            .is_eq()
    );
    let mid_high_vals = [
        FixedDecimal::from_i64(100_000_000),
        FixedDecimal::from_i64(300_000_000),
    ];
    assert!(stats_variance(&mid_high_vals)?.to_f64() > 1.0e15);
    let big_vals = [
        FixedDecimal::parse_str("1000000000000000000")?,
        FixedDecimal::parse_str("3000000000000000000")?,
    ];
    assert!(stats_variance(&big_vals)?.to_f64() > 1.0e35);

    // ISO-8601 trailing spaces and '0'-prefixed timezone offsets.
    Ok(())
}

/// Covers ISO-8601 trailing-space / `'0'`-offset checks and `NUMVAL` / `NUMVAL-C` / `NUMVAL-F` branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn iso8601_and_numval_branch_coverage() -> Result<()> {
    let dt_fmt = "YYYY-MM-DDThh:mm:ss+hh:mm";
    assert_eq!(
        dt_test_formatted_datetime(dt_fmt, "2026-11-19T12:00:00+00:00   ")?,
        0
    );
    assert_eq!(
        dt_test_formatted_datetime(dt_fmt, "2026-11-19T12:00:00000:00")?,
        0
    );
    assert_eq!(
        dt_test_formatted_datetime(dt_fmt, "2026-11-19T12:00:00000:01")?,
        25
    );

    // NUMVAL / NUMVAL-C / NUMVAL-F branches.
    assert_eq!(
        str_numval(b"123", DecimalPointKind::Period)?,
        FixedDecimal::from_i64(123)
    );
    let over38 = b"9".repeat(39);
    assert!(str_numval(&over38, DecimalPointKind::Period).is_err());
    assert!(
        str_numval_c(
            &[b"$", over38.as_slice()].concat(),
            Some(b"$"),
            CurrencyCasePolicy::ExactCase,
            DecimalPointKind::Period,
        )
        .is_err()
    );
    assert_eq!(
        str_numval_c(
            b"% -9876.12",
            Some(b"%"),
            CurrencyCasePolicy::ExactCase,
            DecimalPointKind::Period,
        )?,
        FixedDecimal::parse_str("-9876.12")?
    );
    assert_eq!(
        str_numval_c(
            b"% +9876.12",
            Some(b"%"),
            CurrencyCasePolicy::ExactCase,
            DecimalPointKind::Period,
        )?,
        FixedDecimal::parse_str("9876.12")?
    );
    assert_eq!(str_test_numval_f(b"1.1 +", DecimalPointKind::Period), 0);
    assert_eq!(str_test_numval_f(b"+1.1 E001", DecimalPointKind::Period), 7);
    assert_eq!(str_test_numval(b"123 X", DecimalPointKind::Period), 5);
    assert_eq!(str_test_numval_f(b"1.0E+", DecimalPointKind::Period), 6);
    let over78_float = [b"9".repeat(79).as_slice(), b"E+1"].concat();
    assert!(str_numval_f(&over78_float, DecimalPointKind::Period).is_err());

    assert!(
        math_sqrt(&FixedDecimal::parse_str("0.25")?)?
            .cmp_numeric(&FixedDecimal::parse_str("0.5")?)
            .is_eq()
    );
    for (raw, expected) in [
        (&b"   "[..], FixedDecimal::ZERO),
        (b"12.34.56", FixedDecimal::parse_str("12.3456")?),
        (b"+12+99", FixedDecimal::from_i64(1299)),
        (b"-34-1", FixedDecimal::from_i64(-341)),
        (b"CR12", FixedDecimal::from_i64(12)),
        (b"56CR", FixedDecimal::from_i64(-56)),
        (b"78DB", FixedDecimal::from_i64(-78)),
        (b"90C", FixedDecimal::from_i64(90)),
        (b"91CX", FixedDecimal::from_i64(91)),
    ] {
        assert!(
            coblang_intrinsics::strings::str_numval_salvage(raw, DecimalPointKind::Period)
                .cmp_numeric(&expected)
                .is_eq()
        );
    }
    let salvage_long = b"1".repeat(42);
    assert!(
        !coblang_intrinsics::strings::str_numval_salvage(&salvage_long, DecimalPointKind::Period)
            .is_zero()
    );
    Ok(())
}

/// Verifies ISO 2023 / `gcobol` datetime extensions (`MAXX`/`MINN`, `SECONDS-PAST-MIDNIGHT`, `COMBINED-DATETIME`, `FORMATTED-TIME`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn iso2023_gcobol_datetime_extensions() -> Result<()> {
    use coblang_intrinsics::datetime::{
        dt_combined_datetime_gcobol, dt_formatted_datetime_iso2023, dt_formatted_time_iso2023,
        dt_seconds_past_midnight_env,
    };

    assert_eq!(IntrinsicId::from_cobol_name("maxx")?, IntrinsicId::Max);
    assert_eq!(IntrinsicId::from_cobol_name("minn")?, IntrinsicId::Min);

    let clk = ClockSnapshot::from_unix_utc(0, 0);
    let spm = dt_seconds_past_midnight_env(clk, Some("1945/06/01 12:34:56\0   "))?;
    assert!(spm.cmp_numeric(&FixedDecimal::from_i64(45_296)).is_eq());
    assert!(dt_seconds_past_midnight_env(clk, Some("bad")).is_err());

    let l_std = dt_combined_datetime_gcobol(1, &FixedDecimal::from_i64(12))?;
    assert!(
        l_std
            .cmp_numeric(&FixedDecimal::parse_str("1.00012")?)
            .is_eq()
    );
    let l_gcob = dt_combined_datetime_gcobol(19_450_601, &FixedDecimal::from_i64(123_456))?;
    assert!(
        l_gcob
            .cmp_numeric(&FixedDecimal::parse_str("19450601.123456")?)
            .is_eq()
    );
    assert!(dt_combined_datetime_gcobol(19_450_601, &FixedDecimal::from_i64(-1)).is_err());
    assert!(dt_combined_datetime_gcobol(19_450_601, &FixedDecimal::from_i64(240_000)).is_err());
    assert!(dt_combined_datetime_gcobol(19_450_601, &FixedDecimal::from_i64(126_000)).is_err());
    assert!(dt_combined_datetime_gcobol(19_450_601, &FixedDecimal::from_i64(120_060)).is_err());
    assert!(dt_combined_datetime_gcobol(19_450_601, &FixedDecimal::parse_str("1.5")?).is_err());
    assert!(dt_combined_datetime_gcobol(19_000_229, &FixedDecimal::ZERO).is_err());

    let secs_frac = FixedDecimal::parse_str("45296.987654321")?;
    assert_eq!(
        dt_formatted_time_iso2023("hhmmss.ssssZ", &secs_frac, Some(-300), None)?,
        "173456.0000Z"
    );
    assert_eq!(
        dt_formatted_time_iso2023("hhmmss.ssssZ", &secs_frac, Some(0), None)?,
        "123456.9876Z"
    );
    assert_eq!(
        dt_formatted_time_iso2023("hhmmss.ssss", &secs_frac, None, None)?,
        "123456.9876"
    );
    assert!(dt_formatted_time_iso2023("YYYYMMDD", &secs_frac, None, None).is_err());
    assert!(dt_formatted_time_iso2023("invalid", &secs_frac, None, None).is_err());
    assert!(
        dt_formatted_time_iso2023("hhmmss", &FixedDecimal::from_i64(99_999), None, None).is_err()
    );
    assert!(dt_formatted_time_iso2023("hhmmss+hhmm", &secs_frac, None, None).is_err());

    assert_eq!(
        dt_formatted_datetime_iso2023("YYYYMMDDThhmmss.ssssZ", 1, &secs_frac, Some(-300), None)?,
        "16010101T173456.0000Z"
    );
    assert_eq!(
        dt_formatted_datetime_iso2023("YYYYMMDDThhmmss.ssssZ", 1, &secs_frac, Some(0), None)?,
        "16010101T123456.9876Z"
    );
    assert_eq!(
        dt_formatted_datetime_iso2023("YYYYMMDDThhmmss.ssss", 1, &secs_frac, None, None)?,
        "16010101T123456.9876"
    );
    assert!(dt_formatted_datetime_iso2023("YYYYMMDD", 1, &secs_frac, None, None).is_err());
    assert!(dt_formatted_datetime_iso2023("bad-fmt", 1, &secs_frac, None, None).is_err());
    assert!(dt_formatted_datetime_iso2023("YYYYMMDDThhmmss", 0, &secs_frac, None, None).is_err());
    assert!(
        dt_formatted_datetime_iso2023(
            "YYYYMMDDThhmmss",
            1,
            &FixedDecimal::from_i64(99_999),
            None,
            None,
        )
        .is_err()
    );
    assert!(
        dt_formatted_datetime_iso2023("YYYYMMDDThhmmss+hhmm", 1, &secs_frac, None, None).is_err()
    );
    Ok(())
}

/// Verifies ISO 2023 `MODULE-NAME` selector modes and `EXCEPTION-STATEMENT` / `EXCEPTION-STATUS` trimming.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn iso2023_gcobol_meta_reflection_extensions() -> Result<()> {
    use coblang_intrinsics::meta_unicode::{
        ModuleNameSelector, meta_exception_statement_trimmed, meta_exception_status_trimmed,
        meta_module_name_selected,
    };

    assert_eq!(
        meta_module_name_selected(ModuleNameSelector::Current, &[]),
        " "
    );
    let stack1 = [("level-1", "level-1")];
    assert_eq!(
        meta_module_name_selected(ModuleNameSelector::Activating, &stack1),
        " "
    );
    let stack_empty_caller = [("", "level-1"), ("level-2", "level-2")];
    assert_eq!(
        meta_module_name_selected(ModuleNameSelector::Activating, &stack_empty_caller),
        " "
    );
    let stack3 = [
        ("level-1", "level-1"),
        ("level-3", "level-3"),
        ("level-3a", "level-3"),
    ];
    assert_eq!(
        meta_module_name_selected(ModuleNameSelector::Current, &stack3),
        "level-3"
    );
    assert_eq!(
        meta_module_name_selected(ModuleNameSelector::Nested, &stack3),
        "level-3a"
    );
    assert_eq!(
        meta_module_name_selected(ModuleNameSelector::Activating, &stack3),
        "level-3"
    );
    assert_eq!(
        meta_module_name_selected(ModuleNameSelector::TopLevel, &stack3),
        "level-1"
    );
    assert_eq!(
        meta_module_name_selected(ModuleNameSelector::Stack, &stack3),
        "level-3a;level-3;level-1; "
    );

    let cleared = ExceptionReflectionState::default();
    assert_eq!(meta_exception_statement_trimmed(&cleared), " ");
    assert_eq!(meta_exception_status_trimmed(&cleared), " ");
    let blank_refl = ExceptionReflectionState {
        statement_verb: Some(String::from("   ")),
        status_name: Some(String::from("   ")),
        ..cleared
    };
    assert_eq!(meta_exception_statement_trimmed(&blank_refl), " ");
    assert_eq!(meta_exception_status_trimmed(&blank_refl), " ");
    let set_refl = ExceptionReflectionState {
        statement_verb: Some(String::from(" open ")),
        status_name: Some(String::from(" ec-i-o-permanent-error ")),
        ..ExceptionReflectionState::default()
    };
    assert_eq!(meta_exception_statement_trimmed(&set_refl), "OPEN");
    assert_eq!(
        meta_exception_status_trimmed(&set_refl),
        "EC-I-O-PERMANENT-ERROR"
    );
    core::hint::black_box(Ok(()))
}

/// Verifies ISO 2023 / `gcobol` `SUBSTITUTE` occurrence modifiers and `TRIM` set/sequential stripping.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn iso2023_gcobol_substitute_and_trim_extensions() -> Result<()> {
    use coblang_intrinsics::strings::{
        SubstituteOccurrence, SubstituteRule, str_substitute_with_rules, str_trim_seq, str_trim_set,
    };

    assert_eq!(str_trim_set(b"  hi  ", TrimDirection::Both, b""), b"hi");
    assert_eq!(
        str_trim_set(b"a0\"cxyzca0 ", TrimDirection::Both, b" \"0ca"),
        b"xyz"
    );
    assert_eq!(
        str_trim_set(b"a0xyz0a", TrimDirection::Leading, b"0a"),
        b"xyz0a"
    );
    assert_eq!(
        str_trim_set(b"a0xyz0a", TrimDirection::Trailing, b"0a"),
        b"a0xyz"
    );
    assert_eq!(str_trim_seq(b"  hi  ", TrimDirection::Both, b""), b"hi");
    assert_eq!(
        str_trim_seq(
            b"  \"\"\"000Bobaaabbbccc    ",
            TrimDirection::Both,
            b" \"0cba",
        ),
        b"Bob"
    );

    assert!(str_substitute_with_rules(b"abc", &[]).is_err());
    assert!(
        str_substitute_with_rules(
            b"abc",
            &[SubstituteRule {
                search: b"",
                replacement: b"x",
                case_mode: CaseSensitivity::Sensitive,
                occurrence: SubstituteOccurrence::All,
            }]
        )
        .is_err()
    );
    let rules = [
        SubstituteRule {
            search: b"abc",
            replacement: b"Z",
            case_mode: CaseSensitivity::Insensitive,
            occurrence: SubstituteOccurrence::First,
        },
        SubstituteRule {
            search: b"xy",
            replacement: b"Q",
            case_mode: CaseSensitivity::Sensitive,
            occurrence: SubstituteOccurrence::Last,
        },
        SubstituteRule {
            search: b"toolongpattern",
            replacement: b"!",
            case_mode: CaseSensitivity::Sensitive,
            occurrence: SubstituteOccurrence::Last,
        },
        SubstituteRule {
            search: b"-",
            replacement: b"_",
            case_mode: CaseSensitivity::Sensitive,
            occurrence: SubstituteOccurrence::All,
        },
    ];
    assert_eq!(
        str_substitute_with_rules(b"Abc-abc-xy-xy", &rules)?,
        b"Z_abc_xy_Q"
    );
    Ok(())
}

/// Verifies `f128` nearest-even formatting and `NUMVAL-F` edge cases.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn iso2023_gcobol_f128_formatting_coverage() -> Result<()> {
    use coblang_intrinsics::math::math_format_decimal_f128;

    assert!(
        str_numval_f(b"123.456E2", DecimalPointKind::Period)?
            .cmp_numeric(&FixedDecimal::parse_str("12345.6")?)
            .is_eq()
    );
    assert!(str_numval_f(b"0.0E+2", DecimalPointKind::Period)?.is_zero());
    assert!(str_numval_f(b"   .   ", DecimalPointKind::Period).is_err());
    assert!(str_numval_f(b"1.0EX", DecimalPointKind::Period).is_err());

    assert_eq!(math_format_decimal_f128(&FixedDecimal::ZERO), "0");
    assert_eq!(
        math_format_decimal_f128(&FixedDecimal::from_i64(123)),
        "123"
    );
    assert_eq!(
        math_format_decimal_f128(&FixedDecimal::parse_str("123.4")?),
        "123.4000000000000000000000000000000049"
    );
    assert_eq!(
        math_format_decimal_f128(&FixedDecimal::parse_str("-123.5")?),
        "-123.5"
    );
    assert_eq!(
        math_format_decimal_f128(&FixedDecimal::parse_str("0.5")?),
        "0.5"
    );
    assert!(
        math_format_decimal_f128(&FixedDecimal::parse_str("0.0001234")?).starts_with("0.0001234")
    );
    assert!(math_format_decimal_f128(&FixedDecimal::parse_str("0.3")?).starts_with("0.299999"));
    assert!(math_format_decimal_f128(&FixedDecimal::parse_str("1.6")?).starts_with("1.600000"));
    assert!(math_format_decimal_f128(&FixedDecimal::parse_str("1.1")?).starts_with("1.100000"));
    assert!(
        math_format_decimal_f128(&FixedDecimal::parse_str("281474976710656.1")?)
            .starts_with("281474976710656.1")
    );
    let tie_even = FixedDecimal::parse_str("5192296858534827628530496329220096.5")?;
    let tie_odd = FixedDecimal::parse_str("5192296858534827628530496329220097.5")?;
    assert_eq!(
        math_format_decimal_f128(&tie_even),
        "5192296858534827628530496329220096"
    );
    assert_eq!(
        math_format_decimal_f128(&tie_odd),
        "5192296858534827628530496329220098"
    );
    let huge_f = FixedDecimal::parse_str("60000000000000000000000000000000000.5")?;
    assert_ne!(math_format_decimal_f128(&huge_f), "");
    let l2_val = FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::from_limbs([1, 0, 5, 0]), DecimalSign::Positive),
        1,
    )?;
    assert_ne!(math_format_decimal_f128(&l2_val), "");
    let l3_val = FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::from_limbs([1, 0, 0, 1]), DecimalSign::Positive),
        1,
    )?;
    assert_ne!(math_format_decimal_f128(&l3_val), "");
    Ok(())
}

/// Exercises `meta_display_of_codepage` and `meta_national_of_codepage` across BE/LE byte orders and error paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn meta_display_and_national_codepage_variants_and_errors() -> Result<()> {
    use coblang_common::CodepageId;
    use coblang_diag::UnmappedCodepagePolicy;
    use coblang_intrinsics::meta_unicode::{
        NationalByteOrder, meta_display_of_codepage, meta_national_of_codepage,
    };

    let nat_big = meta_national_of_codepage(
        &[0xC1, 0xC2],
        CodepageId::Ibm037,
        NationalByteOrder::BigEndian,
        UnmappedCodepagePolicy::StrictError,
    )?;
    assert_eq!(nat_big, vec![0x00, b'A', 0x00, b'B']);

    let disp_big = meta_display_of_codepage(
        &nat_big,
        NationalByteOrder::BigEndian,
        CodepageId::Ibm037,
        UnmappedCodepagePolicy::StrictError,
    )?;
    assert_eq!(disp_big, vec![0xC1, 0xC2]);

    let nat_little = meta_national_of_codepage(
        &[0x80],
        CodepageId::Windows1252,
        NationalByteOrder::LittleEndian,
        UnmappedCodepagePolicy::StrictError,
    )?;
    assert_eq!(nat_little, vec![0xAC, 0x20]);

    let disp_little = meta_display_of_codepage(
        &nat_little,
        NationalByteOrder::LittleEndian,
        CodepageId::Windows1252,
        UnmappedCodepagePolicy::StrictError,
    )?;
    assert_eq!(disp_little, vec![0x80]);

    assert!(
        meta_display_of_codepage(
            &[0x00],
            NationalByteOrder::BigEndian,
            CodepageId::Utf8,
            UnmappedCodepagePolicy::StrictError,
        )
        .is_err()
    );
    assert!(
        meta_national_of_codepage(
            &[0x81],
            CodepageId::Windows1252,
            NationalByteOrder::LittleEndian,
            UnmappedCodepagePolicy::StrictError,
        )
        .is_err()
    );
    Ok(())
}

/// Covers ASCII fast paths in `str_upper_case` / `str_lower_case`, `FindStringMode::LastOccurrence`,
/// and `CaseSensitivity::InsensitiveEbcdic` folding across all three EBCDIC letter bands.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn strings_ascii_case_last_occurrence_and_ebcdic_insensitive_branches() -> Result<()> {
    use coblang_intrinsics::strings::{
        CaseSensitivity, FindStringMode, FindStringSpec, str_find_string, str_lower_case,
        str_upper_case,
    };

    assert_eq!(str_upper_case(b"hello-123"), b"HELLO-123");
    assert_eq!(str_lower_case(b"HELLO-123"), b"hello-123");

    assert_eq!(
        str_find_string(
            b"AB--AB",
            b"AB",
            FindStringSpec {
                mode: FindStringMode::LastOccurrence(2),
                case_mode: CaseSensitivity::Sensitive,
                after_pos: 0,
            }
        )?,
        1
    );
    assert_eq!(
        str_find_string(
            b"ABAB",
            b"AB",
            FindStringSpec {
                mode: FindStringMode::LastOccurrence(3),
                case_mode: CaseSensitivity::Sensitive,
                after_pos: 0,
            }
        )?,
        0
    );
    assert_eq!(
        str_find_string(
            b"XXABAB",
            b"AB",
            FindStringSpec {
                mode: FindStringMode::LastOccurrence(3),
                case_mode: CaseSensitivity::Sensitive,
                after_pos: 2,
            }
        )?,
        0
    );

    let ebcdic_subj = [0x40_u8, 0x8A, 0x9A, 0x81, 0x91, 0xA2];
    let ebcdic_pat = [0xC1_u8, 0xD1, 0xE2];
    assert_eq!(
        str_find_string(
            &ebcdic_subj,
            &ebcdic_pat,
            FindStringSpec {
                mode: FindStringMode::First,
                case_mode: CaseSensitivity::InsensitiveEbcdic,
                after_pos: 0,
            }
        )?,
        4
    );
    assert_eq!(
        str_find_string(
            &ebcdic_subj,
            &[0xE2],
            FindStringSpec {
                mode: FindStringMode::AnyChar,
                case_mode: CaseSensitivity::InsensitiveEbcdic,
                after_pos: 0,
            }
        )?,
        6
    );
    Ok(())
}

/// Covers [`IntrinsicId::standard_era`] and every remaining validation error propagation path in `datetime`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn intrinsic_era_and_datetime_error_branches_coverage() -> Result<()> {
    use coblang_common::StandardEra;

    assert_eq!(IntrinsicId::Acos.standard_era(), Some(StandardEra::Cobol85));
    assert_eq!(IntrinsicId::Uuid4.standard_era(), None);

    let valid_clock = ClockSnapshot {
        year: 2026,
        month: 5,
        day: 14,
        hour: 10,
        minute: 30,
        second: 0,
        nanosecond: 0,
        offset: UtcOffsetSpec::Minutes(0),
    };
    let bad_month_clock = ClockSnapshot {
        month: 13,
        ..valid_clock
    };
    let min_lilian_plus_1h = ClockSnapshot {
        year: 1601,
        month: 1,
        day: 1,
        hour: 0,
        minute: 10,
        second: 0,
        nanosecond: 0,
        offset: UtcOffsetSpec::Minutes(60),
    };

    assert!(dt_current_date(bad_month_clock, None).is_err());
    assert!(dt_date_to_yyyymmdd(260_101, None, 1500).is_err());
    assert!(dt_day_to_yyyyddd(26_001, None, 1500).is_err());

    assert!(dt_formatted_current_date("YYYY-MM-DD", valid_clock, Some("@@@bad@@@")).is_err());
    assert!(dt_formatted_current_date("YYYY-MM-DD", bad_month_clock, None).is_err());
    assert!(dt_formatted_current_date("INVALID-FMT", valid_clock, None).is_err());
    assert!(dt_formatted_current_date("hh:mm:ssZ", min_lilian_plus_1h, None).is_err());
    assert!(dt_formatted_current_date("YYYY-MM-DDThh:mm:ssZ", min_lilian_plus_1h, None).is_err());

    assert!(dt_formatted_date("YYYY-MM-DD", 0).is_err());
    assert!(dt_formatted_time("hh:mm:ss", &FixedDecimal::from_i64(-1), None, None).is_err());
    assert!(
        dt_formatted_datetime("YYYY-MM-DDThh:mm:ss", 0, &FixedDecimal::ZERO, None, None).is_err()
    );
    assert!(
        dt_formatted_datetime(
            "YYYY-MM-DDThh:mm:ss",
            1,
            &FixedDecimal::from_i64(90_000),
            None,
            None,
        )
        .is_err()
    );

    assert!(dt_integer_of_formatted_date("INVALID-FMT", "2026-01-01").is_err());
    assert!(dt_seconds_from_formatted_time("INVALID-FMT", "12:00:00").is_err());
    assert!(dt_locale_time("123045", Some("   ")).is_err());
    assert!(dt_locale_time_from_seconds(&FixedDecimal::from_i64(3600), Some("   ")).is_err());
    core::hint::black_box(Ok(()))
}
