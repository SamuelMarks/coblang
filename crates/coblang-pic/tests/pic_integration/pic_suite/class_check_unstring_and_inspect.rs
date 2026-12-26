//! Split test slice `class_check_unstring_and_inspect` for `pic_suite`.

use super::*;

/// Verifies `store_decimal_to_field` `FlagOverflow` preservation and `check_field_is_numeric`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn store_decimal_overflow_and_numeric_class_check_coverage() -> Result<()> {
    use coblang_decimal::{HighOrderPolicy, SizeErrorStatus};
    use coblang_pic::store_decimal_to_field;

    let d2 = DigitCount::try_new(2)?;
    let sc0 = ScaleFactor::ZERO;
    let zd_u2 = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: d2,
        scale: sc0,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let ne_desc = MoveFieldDesc::standard_gnu(HirType::NumericEdited {
        byte_len: 3,
        digits: DigitCount::try_new(3)?,
        scale: sc0,
        sign_capability: Signedness::Unsigned,
        edit_ops: vec![
            PicEditOp::ZeroSuppressSpace,
            PicEditOp::DigitSlot,
            PicEditOp::DigitSlot,
        ],
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let big = FixedDecimal::from_i64(999_999);
    let small = FixedDecimal::from_i64(5);
    let pd_u2 = MoveFieldDesc::standard_gnu(HirType::PackedDecimal {
        digits: d2,
        scale: sc0,
        sign: Signedness::Unsigned,
        unsigned_comp6: Comp6Mode::StandardComp3,
    });
    let bin_u1 = MoveFieldDesc::standard_gnu(HirType::BinaryInt {
        byte_width: 1,
        digits: d2,
        scale: sc0,
        sign: Signedness::Unsigned,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::TruncateToPic,
    });
    let idx_desc = MoveFieldDesc::standard_gnu(HirType::Index);
    for (desc, len) in [
        (&zd_u2, 2_usize),
        (&pd_u2, 2),
        (&bin_u1, 1),
        (&ne_desc, 3),
        (&idx_desc, 1),
    ] {
        let mut slot = vec![0xAA_u8; len];
        assert_eq!(
            store_decimal_to_field(
                &small,
                &mut slot,
                desc,
                RoundingMode::Truncation,
                HighOrderPolicy::FlagOverflow
            )?,
            SizeErrorStatus::Exact
        );
        let prev = slot.clone();
        assert_eq!(
            store_decimal_to_field(
                &big,
                &mut slot,
                desc,
                RoundingMode::Truncation,
                HighOrderPolicy::FlagOverflow
            )?,
            SizeErrorStatus::Overflowed
        );
        assert_eq!(slot, prev);
    }
    let bad_bin0 = MoveFieldDesc::standard_gnu(HirType::BinaryInt {
        byte_width: 0,
        digits: d2,
        scale: sc0,
        sign: Signedness::Unsigned,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::TruncateToPic,
    });
    assert!(
        store_decimal_to_field(
            &small,
            &mut [0],
            &bad_bin0,
            RoundingMode::Truncation,
            HighOrderPolicy::FlagOverflow
        )
        .is_err()
    );
    assert_eq!(
        store_decimal_to_field(
            &FixedDecimal::parse_str("1.5")?,
            &mut [0; 2],
            &zd_u2,
            RoundingMode::Prohibited,
            HighOrderPolicy::ModuloTruncate
        )?,
        SizeErrorStatus::Overflowed
    );
    Ok(())
}

/// Verifies `GnuPrettyWidth` vs `IsoPicWidth` negative-zero `COMP-3` truncation and `MicroFocus` odd-digit `COMP-6` checks.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn packed_neg_zero_and_mf_comp6_numeric_coverage() -> Result<()> {
    use coblang_decimal::{HighOrderPolicy, PackedSignPolicy};
    use coblang_pic::{check_field_is_numeric, store_decimal_to_field};

    let sc0 = ScaleFactor::ZERO;
    let mut pd_gnu = MoveFieldDesc::standard_gnu(HirType::PackedDecimal {
        digits: DigitCount::ONE,
        scale: sc0,
        sign: Signedness::Signed,
        unsigned_comp6: Comp6Mode::StandardComp3,
    });
    let mut pd_out = [0_u8; 1];
    store_decimal_to_field(
        &FixedDecimal::from_i64(-90),
        &mut pd_out,
        &pd_gnu,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    assert_eq!(pd_out, [0x0D]);
    pd_gnu.display_style = coblang_hir::HirDisplayStyle::IsoPicWidth;
    store_decimal_to_field(
        &FixedDecimal::from_i64(-90),
        &mut pd_out,
        &pd_gnu,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    assert_eq!(pd_out, [0x0C]);

    let mut mf_c6 = MoveFieldDesc::standard_gnu(HirType::PackedDecimal {
        digits: DigitCount::try_new(3)?,
        scale: sc0,
        sign: Signedness::Unsigned,
        unsigned_comp6: Comp6Mode::UnsignedComp6,
    });
    mf_c6.overpunch = OverpunchDialect::MicroFocus;
    assert!(!check_field_is_numeric(
        &[0x12, 0x34],
        &mf_c6,
        PackedSignPolicy::Gnu,
    ));
    assert!(check_field_is_numeric(
        &[0x02, 0x34],
        &mf_c6,
        PackedSignPolicy::Gnu,
    ));
    Ok(())
}

/// Verifies `check_field_is_numeric` across zoned, packed, binary, and alphanumeric fields.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn numeric_class_check_coverage() -> Result<()> {
    use coblang_decimal::PackedSignPolicy;
    use coblang_pic::check_field_is_numeric;

    let d2 = DigitCount::try_new(2)?;
    let sc0 = ScaleFactor::ZERO;
    let alpha3 = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 3,
        justified: JustifiedSpec::Left,
    });
    let zd_u2 = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: d2,
        scale: sc0,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let pd_u2 = MoveFieldDesc::standard_gnu(HirType::PackedDecimal {
        digits: d2,
        scale: sc0,
        sign: Signedness::Unsigned,
        unsigned_comp6: Comp6Mode::StandardComp3,
    });
    let bin_u1 = MoveFieldDesc::standard_gnu(HirType::BinaryInt {
        byte_width: 1,
        digits: d2,
        scale: sc0,
        sign: Signedness::Unsigned,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::TruncateToPic,
    });

    for (bytes, desc, pol, exp) in [
        (b"12".as_slice(), &zd_u2, PackedSignPolicy::Gnu, true),
        (b"1A", &zd_u2, PackedSignPolicy::Gnu, false),
        (b"\x10", &alpha3, PackedSignPolicy::Gnu, false),
        (&[0x01, 0x2F], &pd_u2, PackedSignPolicy::Ibm, true),
        (&[0x05], &bin_u1, PackedSignPolicy::Gnu, true),
        (b"123", &alpha3, PackedSignPolicy::Gnu, true),
        (b"12X", &alpha3, PackedSignPolicy::Gnu, false),
        (b"", &alpha3, PackedSignPolicy::Gnu, false),
    ] {
        assert_eq!(check_field_is_numeric(bytes, desc, pol), exp);
    }
    Ok(())
}

/// Verifies `encode_zoned_negative_zero` and `is_zoned_negative_zero` across dialects.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn zoned_negative_zero_dialects_coverage() -> Result<()> {
    use coblang_decimal::OverpunchDialect;
    use coblang_pic::{encode_zoned_negative_zero, is_zoned_negative_zero};

    let d2 = DigitCount::try_new(2)?;
    let sc0 = ScaleFactor::ZERO;
    let alpha3 = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 3,
        justified: JustifiedSpec::Left,
    });
    let zd_u2 = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: d2,
        scale: sc0,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });

    // 4. `encode_zoned_negative_zero` + `is_zoned_negative_zero` across all sign placements and dialects.
    let mut dummy = [b'X'; 3];
    encode_zoned_negative_zero(&mut dummy, &alpha3);
    assert!(!is_zoned_negative_zero(&dummy, &alpha3));
    assert!(!is_zoned_negative_zero(b"00", &zd_u2));

    let bwz_zd = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: d2,
        scale: sc0,
        sign: NumericSignSpec::EmbeddedTrailing,
        blank_zero: BlankZeroSpec::BlankWhenZero,
    });
    let mut bwz_b = [b'9'; 2];
    encode_zoned_negative_zero(&mut bwz_b, &bwz_zd);
    assert_eq!(&bwz_b, b"  ");
    encode_zoned_negative_zero(&mut bwz_b, &zd_u2);
    assert_eq!(&bwz_b, b"00");

    for dialect in [
        OverpunchDialect::AsciiGnu,
        OverpunchDialect::Cobol85Standard,
        OverpunchDialect::EbcdicIbm,
    ] {
        for sign in [
            NumericSignSpec::EmbeddedTrailing,
            NumericSignSpec::EmbeddedLeading,
            NumericSignSpec::SeparateTrailing,
            NumericSignSpec::SeparateLeading,
        ] {
            let len = if matches!(
                sign,
                NumericSignSpec::SeparateTrailing | NumericSignSpec::SeparateLeading
            ) {
                3
            } else {
                2
            };
            let mut zd = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
                digits: d2,
                scale: sc0,
                sign,
                blank_zero: BlankZeroSpec::RetainZero,
            });
            zd.overpunch = dialect;
            let mut b = vec![0_u8; len];
            encode_zoned_negative_zero(&mut [], &zd);
            encode_zoned_negative_zero(&mut b, &zd);
            assert!(is_zoned_negative_zero(&b, &zd));
            assert!(!is_zoned_negative_zero(&[], &zd));
            assert!(!is_zoned_negative_zero(b"@@@", &zd));
            execute_move(MoveSource::Decimal(FixedDecimal::from_i64(0)), &mut b, &zd)?;
            assert!(!is_zoned_negative_zero(&b, &zd));
            execute_move(MoveSource::Decimal(FixedDecimal::from_i64(-5)), &mut b, &zd)?;
            assert!(!is_zoned_negative_zero(&b, &zd));
        }
    }
    Ok(())
}

/// Exercises M10 `execute_string` and `normalize_display_operand_bytes` across all branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10_string_engine_coverage() -> Result<()> {
    use coblang_pic::{
        StringDelimiter, StringFlowOutcome, StringSourcePiece, execute_string,
        normalize_display_operand_bytes,
    };

    let d2 = DigitCount::try_new(2)?;
    let sc0 = ScaleFactor::ZERO;
    let alpha_desc = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    });
    assert_eq!(normalize_display_operand_bytes(b"AB", None), b"AB");
    assert_eq!(
        normalize_display_operand_bytes(b"AB", Some(&alpha_desc)),
        b"AB"
    );
    for sign in [
        NumericSignSpec::Unsigned,
        NumericSignSpec::EmbeddedLeading,
        NumericSignSpec::EmbeddedTrailing,
        NumericSignSpec::SeparateLeading,
    ] {
        let zd = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: d2,
            scale: sc0,
            sign,
            blank_zero: BlankZeroSpec::RetainZero,
        });
        let _ignored = normalize_display_operand_bytes(b"p1", Some(&zd));
    }

    let mut dst = *b"......";
    let mut ptr = 0_i64;
    assert_eq!(
        execute_string(&[], &mut dst, &mut ptr),
        StringFlowOutcome::Overflowed
    );
    ptr = 7;
    assert_eq!(
        execute_string(&[], &mut dst, &mut ptr),
        StringFlowOutcome::Overflowed
    );
    ptr = 1;
    let pieces = [
        StringSourcePiece {
            bytes: b"A|X",
            delimiter: StringDelimiter::Pattern(b"|"),
        },
        StringSourcePiece {
            bytes: b"B C",
            delimiter: StringDelimiter::FigurativeByte(b' '),
        },
        StringSourcePiece {
            bytes: b"D",
            delimiter: StringDelimiter::Pattern(b""),
        },
        StringSourcePiece {
            bytes: b"E",
            delimiter: StringDelimiter::Pattern(b"NOTFOUND"),
        },
        StringSourcePiece {
            bytes: b"F",
            delimiter: StringDelimiter::Size,
        },
    ];
    assert_eq!(
        execute_string(&pieces, &mut dst, &mut ptr),
        StringFlowOutcome::Completed
    );
    assert_eq!((&dst, ptr), (b"ABDEF.", 6));
    assert_eq!(
        execute_string(
            &[StringSourcePiece {
                bytes: b"XY",
                delimiter: StringDelimiter::Size,
            }],
            &mut dst,
            &mut ptr,
        ),
        StringFlowOutcome::Overflowed
    );
    assert_eq!(&dst, b"ABDEFX");
    Ok(())
}

/// Exercises M10 `execute_unstring` pointer bounds and un-delimited fixed-width splitting.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10_unstring_undelimited_coverage() -> Result<()> {
    use coblang_pic::{StringFlowOutcome, UnstringIntoSlot, execute_unstring};

    let mut u_ptr = 0_i64;
    let mut tally = 9_i64;
    assert_eq!(
        execute_unstring(b"ABCD", &[], &mut [], &mut u_ptr, &mut tally)?,
        StringFlowOutcome::Overflowed
    );
    u_ptr = 5;
    assert_eq!(
        execute_unstring(b"ABCD", &[], &mut [], &mut u_ptr, &mut tally)?,
        StringFlowOutcome::Overflowed
    );

    let (mut b1, mut b2, mut b3) = (*b"  ", *b"  ", *b"  ");
    let a2 = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    });
    u_ptr = 1;
    assert_eq!(
        execute_unstring(
            b"ABC",
            &[],
            &mut [
                UnstringIntoSlot {
                    into_buf: &mut b1,
                    into_desc: &a2,
                    delim_in: None,
                    count_out: None,
                },
                UnstringIntoSlot {
                    into_buf: &mut b2,
                    into_desc: &a2,
                    delim_in: None,
                    count_out: None,
                },
                UnstringIntoSlot {
                    into_buf: &mut b3,
                    into_desc: &a2,
                    delim_in: None,
                    count_out: None,
                },
            ],
            &mut u_ptr,
            &mut tally,
        )?,
        StringFlowOutcome::Completed
    );
    assert_eq!((&b1, &b2, tally), (b"AB", b"C ", 2));
    Ok(())
}

/// Exercises M10 `execute_unstring` with `Single` / `AllRepeated` delimiters, `DELIMITER IN`, and `COUNT IN`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10_unstring_delimited_coverage() -> Result<()> {
    use coblang_pic::{
        StringFlowOutcome, UnstringDelimSpec, UnstringIntoSlot, UnstringMatchMode, execute_unstring,
    };

    let num_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let a1 = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 1,
        justified: JustifiedSpec::Left,
    });
    let a2 = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    });
    let (mut b1, mut b2, mut d1, mut n1) = (*b"  ", *b"  ", [b' '; 1], *b"99");
    let (mut c1, mut u_ptr, mut tally) = (0_i64, 1_i64, 0_i64);
    let delims = [
        UnstringDelimSpec {
            mode: UnstringMatchMode::Single,
            pattern: b"",
        },
        UnstringDelimSpec {
            mode: UnstringMatchMode::AllRepeated,
            pattern: b"-",
        },
        UnstringDelimSpec {
            mode: UnstringMatchMode::Single,
            pattern: b",",
        },
    ];
    assert_eq!(
        execute_unstring(
            b",12--X",
            &delims,
            &mut [
                UnstringIntoSlot {
                    into_buf: &mut n1,
                    into_desc: &num_desc,
                    delim_in: Some((&mut d1, &a1)),
                    count_out: Some(&mut c1),
                },
                UnstringIntoSlot::simple(&mut b1, &a2),
            ],
            &mut u_ptr,
            &mut tally,
        )?,
        StringFlowOutcome::Overflowed
    );
    assert_eq!(
        (&n1, &d1, c1, &b1, u_ptr, tally),
        (b"00", b",", 0, b"12", 6, 2)
    );

    u_ptr = 1;
    assert_eq!(
        execute_unstring(
            b"A-B,C",
            &delims,
            &mut [UnstringIntoSlot::simple(&mut b1, &a2)],
            &mut u_ptr,
            &mut tally
        )?,
        StringFlowOutcome::Overflowed
    );
    u_ptr = 1;
    assert_eq!(
        execute_unstring(
            b"HI",
            &delims,
            &mut [
                UnstringIntoSlot::simple(&mut b1, &a2),
                UnstringIntoSlot::simple(&mut b2, &a2),
            ],
            &mut u_ptr,
            &mut tally,
        )?,
        StringFlowOutcome::Completed
    );
    assert_eq!(tally, 1);
    Ok(())
}

/// Exercises M10 `execute_inspect_tallying` across all qualifiers and window bounds.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m10_inspect_tallying_coverage() -> Result<()> {
    use coblang_pic::InspectMatchKind::{All, Characters, First, Leading, Trailing};
    use coblang_pic::InspectOperand::Bytes;
    use coblang_pic::{InspectTallyClause, InspectWindowSpec, execute_inspect_tallying};

    let mut deltas = [0_i64; 3];
    let win = |after, before| InspectWindowSpec { after, before };
    let tc = |counter_slot, kind, pattern, window| InspectTallyClause {
        counter_slot,
        kind,
        pattern,
        window,
    };
    let win_all = InspectWindowSpec::default();
    let win_ab = win(Some(Bytes(b"A")), Some(Bytes(b"Z")));
    let t1 = *b"0000";
    execute_inspect_tallying(
        &t1,
        None,
        &[
            tc(0, First, Bytes(b"0"), win_all),
            tc(0, Leading, Bytes(b"00"), win_all),
            tc(1, Trailing, Bytes(b"00"), win_all),
            tc(1, First, Bytes(b"00"), win_all),
        ],
        &mut deltas,
    );
    assert_eq!((deltas[0], deltas[1]), (1, 1));
    deltas = [0, 0, 0];
    let clauses = [
        tc(0, Leading, Bytes(b"00"), win_ab),
        tc(1, Trailing, Bytes(b"00"), win_ab),
        tc(2, First, Bytes(b"ZZ"), win(None, Some(Bytes(b"")))),
        tc(2, First, Bytes(b"B"), win_all),
        tc(2, All, Bytes(b"ZZ"), win_all),
        tc(2, All, Bytes(b""), win_all),
        tc(2, First, Bytes(b""), win_all),
        tc(2, All, Bytes(b"X"), win(Some(Bytes(b"")), None)),
        tc(2, First, Bytes(b""), win(Some(Bytes(b"NOPE")), None)),
        tc(2, Characters, Bytes(b""), win(None, Some(Bytes(b"NOPE")))),
    ];
    let t2 = *b"A000BC000Z";
    execute_inspect_tallying(&t2, None, &clauses, &mut deltas);
    assert_eq!(deltas, [1, 1, 6]);
    core::hint::black_box(Ok(()))
}

/// Exercises M10 `execute_inspect_replacing` across all qualifiers (`Leading`, `Trailing`, `First`, `All`, `Characters`).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m10_inspect_replacing_coverage() -> Result<()> {
    use coblang_pic::{
        InspectMatchKind, InspectOperand, InspectReplaceClause, InspectWindowSpec,
        execute_inspect_replacing,
    };

    let win_all = InspectWindowSpec::default();
    let win_missing_after = InspectWindowSpec {
        after: Some(InspectOperand::Bytes(b"NOPE")),
        before: None,
    };
    let rc = |kind, pattern, by, window| InspectReplaceClause {
        kind,
        pattern,
        by,
        window,
    };
    let mut rep_buf = *b"00ABBA00";
    execute_inspect_replacing(
        &mut rep_buf,
        None,
        &[
            rc(
                InspectMatchKind::Leading,
                InspectOperand::Bytes(b""),
                InspectOperand::Bytes(b"X"),
                win_all,
            ),
            rc(
                InspectMatchKind::Trailing,
                InspectOperand::Bytes(b""),
                InspectOperand::Bytes(b"X"),
                win_all,
            ),
            rc(
                InspectMatchKind::Leading,
                InspectOperand::FigurativeByte(b'0'),
                InspectOperand::FigurativeByte(b' '),
                win_all,
            ),
            rc(
                InspectMatchKind::Trailing,
                InspectOperand::Bytes(b"0"),
                InspectOperand::Bytes(b"-"),
                win_all,
            ),
            rc(
                InspectMatchKind::First,
                InspectOperand::Bytes(b"BB"),
                InspectOperand::Bytes(b"12"),
                win_all,
            ),
            rc(
                InspectMatchKind::All,
                InspectOperand::Bytes(b"A"),
                InspectOperand::Bytes(b"Q"),
                win_all,
            ),
            rc(
                InspectMatchKind::Characters,
                InspectOperand::Bytes(b""),
                InspectOperand::Bytes(b"?"),
                win_missing_after,
            ),
        ],
    );
    assert_eq!(&rep_buf, b"  Q12Q--");
    core::hint::black_box(Ok(()))
}

/// Exercises M10 `execute_inspect_converting` and zoned overpunch sign detach/restore across all 4 dialects.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10_inspect_converting_and_zoned_coverage() -> Result<()> {
    use coblang_pic::{
        InspectConvertSpec, InspectOperand, InspectWindowSpec, execute_inspect_converting,
    };

    let win_all = InspectWindowSpec::default();
    let mut conv_buf = *b"ABCA";
    let alpha_desc = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    });
    execute_inspect_converting(
        &mut conv_buf,
        Some(&alpha_desc),
        InspectConvertSpec {
            from: InspectOperand::Bytes(b"AABC"),
            to: InspectOperand::Bytes(b"BCDE"),
            window: win_all,
        },
    );
    assert_eq!(&conv_buf, b"BDEB");

    let d2 = DigitCount::try_new(2)?;
    let sc0 = ScaleFactor::ZERO;
    for dialect in [
        OverpunchDialect::AsciiGnu,
        OverpunchDialect::Cobol85Standard,
        OverpunchDialect::EbcdicIbm,
        OverpunchDialect::MicroFocus,
    ] {
        for sign in [
            NumericSignSpec::EmbeddedLeading,
            NumericSignSpec::EmbeddedTrailing,
            NumericSignSpec::Unsigned,
        ] {
            let mut zd = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
                digits: d2,
                scale: sc0,
                sign,
                blank_zero: BlankZeroSpec::RetainZero,
            });
            zd.overpunch = dialect;
            execute_inspect_converting(
                &mut [],
                Some(&zd),
                InspectConvertSpec {
                    from: InspectOperand::Bytes(b"0"),
                    to: InspectOperand::Bytes(b"1"),
                    window: win_all,
                },
            );
            for sample in [[b'0', 0x71], *b"}J", *b"{A", [0xD0, 0xC1], *b"XY"] {
                let mut zbuf = sample;
                execute_inspect_converting(
                    &mut zbuf,
                    Some(&zd),
                    InspectConvertSpec {
                        from: InspectOperand::Bytes(b"01"),
                        to: InspectOperand::Bytes(b"10"),
                        window: win_all,
                    },
                );
                execute_inspect_converting(
                    &mut zbuf,
                    Some(&zd),
                    InspectConvertSpec {
                        from: InspectOperand::Bytes(&[b'0', b'1', 0xF0, 0xF1]),
                        to: InspectOperand::Bytes(b"XXXX"),
                        window: win_all,
                    },
                );
            }
        }
    }
    Ok(())
}

/// Verifies `HirType::Bit` (`PIC 1(n)`), `HirType::Index`, and `HirType::ObjectRef` move, decode, overflow, and display branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn usage_bit_and_index_move_arith_display_coverage() -> Result<()> {
    use coblang_decimal::{HighOrderPolicy, RoundingMode, SizeErrorStatus};
    use coblang_pic::store_decimal_to_field;

    let bit4_desc = MoveFieldDesc::standard_gnu(HirType::Bit { bit_len: 4 });
    let bit8_desc = MoveFieldDesc::standard_gnu(HirType::Bit { bit_len: 8 });
    let z2_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });

    let mut b4 = [0_u8; 1];
    execute_move(
        MoveSource::Figurative(HirFigurative::HighValue),
        &mut b4,
        &bit4_desc,
    )?;
    assert_eq!(b4, [0x0F]);
    assert_eq!(format_field_for_display(&b4, &bit4_desc)?, b"1111");
    assert_eq!(
        decode_numeric_field(&b4, &bit4_desc)?,
        FixedDecimal::from_i64(15)
    );

    execute_move(
        MoveSource::Figurative(HirFigurative::Zero),
        &mut b4,
        &bit4_desc,
    )?;
    assert_eq!(b4, [0x00]);
    execute_move(
        MoveSource::Figurative(HirFigurative::Quote),
        &mut b4,
        &bit4_desc,
    )?;
    assert_eq!(b4, [b'"' & 0x0F]);

    execute_move(
        MoveSource::Field {
            bytes: b"10",
            desc: &z2_desc,
        },
        &mut b4,
        &bit4_desc,
    )?;
    assert_eq!(format_field_for_display(&b4, &bit4_desc)?, b"1010");

    execute_move(
        MoveSource::Field {
            bytes: &[0xFF, 0x05],
            desc: &bit8_desc,
        },
        &mut b4,
        &bit4_desc,
    )?;
    assert_eq!(b4, [0x05]);

    let in_range_res = store_decimal_to_field(
        &FixedDecimal::from_i64(12),
        &mut b4,
        &bit4_desc,
        RoundingMode::Truncation,
        HighOrderPolicy::FlagOverflow,
    )?;
    assert!(!in_range_res.is_error());
    assert_eq!(b4, [0x0C]);

    let overflow_res = store_decimal_to_field(
        &FixedDecimal::from_i64(19),
        &mut b4,
        &bit4_desc,
        RoundingMode::Truncation,
        HighOrderPolicy::FlagOverflow,
    )?;
    assert_eq!(overflow_res, SizeErrorStatus::Overflowed);
    assert_eq!(b4, [0x0C]);

    let mut b8 = [0_u8; 1];
    execute_move(
        MoveSource::Figurative(HirFigurative::HighValue),
        &mut b8,
        &bit8_desc,
    )?;
    assert_eq!(b8, [0xFF]);
    execute_move(
        MoveSource::Figurative(HirFigurative::Quote),
        &mut b8,
        &bit8_desc,
    )?;
    assert_eq!(b8, [b'"']);
    let _ignored = store_decimal_to_field(
        &FixedDecimal::from_i64(200),
        &mut b8,
        &bit8_desc,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    assert_eq!(b8, [200]);
    Ok(())
}

/// Verifies empty `HirType::Bit` buffers and `HirType::Index` display formatting.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn usage_bit_empty_and_index_display_coverage() -> Result<()> {
    use coblang_decimal::{HighOrderPolicy, RoundingMode};
    use coblang_pic::store_decimal_to_field;

    let bit4_desc = MoveFieldDesc::standard_gnu(HirType::Bit { bit_len: 4 });
    let mut empty_bit: [u8; 0] = [];
    let _ignored = store_decimal_to_field(
        &FixedDecimal::from_i64(1),
        &mut empty_bit,
        &bit4_desc,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    let _ignored = format_field_for_display(&empty_bit, &bit4_desc)?;

    let idx_desc = MoveFieldDesc::standard_gnu(HirType::Index);
    let idx_bytes = 7_i64.to_ne_bytes();
    assert_eq!(format_field_for_display(&idx_bytes, &idx_desc)?, b"7");

    execute_move(
        MoveSource::AlphanumericLiteral(b"1010"),
        &mut empty_bit,
        &bit4_desc,
    )?;

    Ok(())
}

/// Verifies `OverpunchDialect::EbcdicIbm`, `HirType::Utf8`, and `MoveSource::NationalLiteralUtf16Le`
/// across `decode_numeric_field`, `format_field_for_display`, and `execute_move`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn ebcdic_utf8_and_national_literal_move_and_display_coverage() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::OverpunchDialect;
    use coblang_hir::{BlankZeroSpec, JustifiedSpec, NumericSignSpec};
    use coblang_pic::decode_numeric_field;

    let mut ebcdic_alpha = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    });
    ebcdic_alpha.overpunch = OverpunchDialect::EbcdicIbm;

    assert_eq!(
        decode_numeric_field(&[0xF1, 0xF2], &ebcdic_alpha)?,
        FixedDecimal::from_i64(12)
    );
    assert_eq!(
        format_field_for_display(&[0xC1, 0xC2], &ebcdic_alpha)?,
        b"AB"
    );

    let utf8_desc = MoveFieldDesc::standard_gnu(HirType::Utf8 { byte_len: 4 });
    assert_eq!(
        decode_numeric_field(b"34", &utf8_desc)?,
        FixedDecimal::from_i64(34)
    );
    assert_eq!(format_field_for_display(b"HI", &utf8_desc)?, b"HI");

    let ptr_desc = MoveFieldDesc::standard_gnu(HirType::Pointer);
    assert!(decode_numeric_field(&[0; 8], &ptr_desc).is_err());

    let nat_12: [u8; 4] = [b'1', 0, b'2', 0];
    let mut u8_buf = [0_u8; 4];
    execute_move(
        MoveSource::NationalLiteralUtf16Le(&nat_12),
        &mut u8_buf,
        &utf8_desc,
    )?;
    assert_eq!(&u8_buf[..2], b"12");

    let ascii_alpha = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    });
    assert_eq!(format_field_for_display(b"AB", &ascii_alpha)?, b"AB");
    let mut a_buf = [0_u8; 2];
    execute_move(
        MoveSource::NationalLiteralUtf16Le(&nat_12),
        &mut a_buf,
        &ascii_alpha,
    )?;
    assert_eq!(&a_buf, b"12");

    let mut e_buf = [0_u8; 2];
    execute_move(
        MoveSource::NationalLiteralUtf16Le(&nat_12),
        &mut e_buf,
        &ebcdic_alpha,
    )?;
    assert_eq!(e_buf, [0xF1, 0xF2]);

    execute_move(
        MoveSource::Decimal(FixedDecimal::from_i64(45)),
        &mut e_buf,
        &ebcdic_alpha,
    )?;
    assert_eq!(e_buf, [0xF4, 0xF5]);

    let zoned_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let mut z_buf = *b"00";
    execute_move(
        MoveSource::NationalLiteralUtf16Le(&nat_12),
        &mut z_buf,
        &zoned_desc,
    )?;
    assert_eq!(&z_buf, b"12");
    execute_move(
        MoveSource::Field {
            bytes: &z_buf,
            desc: &zoned_desc,
        },
        &mut e_buf,
        &ebcdic_alpha,
    )?;
    assert_eq!(e_buf, [0xF1, 0xF2]);

    let mut ebcdic_nat = MoveFieldDesc::standard_gnu(HirType::National {
        char_len: 2,
        justified: JustifiedSpec::Left,
    });
    ebcdic_nat.overpunch = OverpunchDialect::EbcdicIbm;
    let mut n_buf = [0_u8; 4];
    execute_move(
        MoveSource::AlphanumericLiteral(&[0xC1, 0xC2]),
        &mut n_buf,
        &ebcdic_nat,
    )?;
    assert_eq!(n_buf, [b'A', 0, b'B', 0]);

    Ok(())
}

/// Verifies `NationalLiteralUtf16Le` / `Utf8Literal` moves into `National` and `EbcdicIbm` `NumericEdited` stores.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn ebcdic_numeric_edited_and_national_literal_targets_coverage() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::{HighOrderPolicy, OverpunchDialect, RoundingMode};
    use coblang_hir::{JustifiedSpec, PicEditOp};
    use coblang_pic::store_decimal_to_field;

    let nat_desc = MoveFieldDesc::standard_gnu(HirType::National {
        char_len: 2,
        justified: JustifiedSpec::Left,
    });
    let mut n_buf = [0_u8; 4];
    execute_move(
        MoveSource::NationalLiteralUtf16Le(&[b'X', 0, b'Y', 0]),
        &mut n_buf,
        &nat_desc,
    )?;
    assert_eq!(n_buf, [b'X', 0, b'Y', 0]);
    execute_move(MoveSource::Utf8Literal(b"PQ"), &mut n_buf, &nat_desc)?;
    assert_eq!(n_buf, [b'P', 0, b'Q', 0]);
    assert_eq!(format_field_for_display(&n_buf, &nat_desc)?, b"PQ");

    let u8_desc = MoveFieldDesc::standard_gnu(HirType::Utf8 { byte_len: 4 });
    let mut u8_dst = [0_u8; 4];
    execute_move(MoveSource::Utf8Literal(b"UV"), &mut u8_dst, &u8_desc)?;
    assert_eq!(&u8_dst, b"UV  ");

    let mut ebcdic_ned = MoveFieldDesc::standard_gnu(HirType::NumericEdited {
        byte_len: 2,
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign_capability: Signedness::Unsigned,
        edit_ops: vec![PicEditOp::DigitSlot, PicEditOp::DigitSlot],
        blank_zero: BlankZeroSpec::RetainZero,
    });
    ebcdic_ned.overpunch = OverpunchDialect::EbcdicIbm;
    let mut ned_buf = [0_u8; 2];
    let _ignored = store_decimal_to_field(
        &FixedDecimal::from_i64(42),
        &mut ned_buf,
        &ebcdic_ned,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    assert_eq!(ned_buf, [0xF4, 0xF2]);

    let sep_trail_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::SeparateTrailing,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    assert_eq!(format_field_for_display(b"12+", &sep_trail_desc)?, b"12+");
    assert_eq!(format_field_for_display(b"12-", &sep_trail_desc)?, b"12-");
    Ok(())
}

/// Verifies 32-byte chunked SIMD-friendly `count_byte_chunked_32` and `replace_byte_chunked_32` across chunks and remainders.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn chunked_32_byte_inspect_count_and_replace_coverage() -> Result<()> {
    use coblang_pic::{count_byte_chunked_32, replace_byte_chunked_32};

    let mut data = vec![b'.'; 70];
    for idx in [0_usize, 15, 31, 32, 63, 64, 69] {
        if let Some(slot) = data.get_mut(idx) {
            *slot = b'X';
        }
    }
    assert_eq!(count_byte_chunked_32(&data, b'X'), 7);
    assert_eq!(count_byte_chunked_32(&data, b'Z'), 0);

    replace_byte_chunked_32(&mut data, b'X', b'!');
    assert_eq!(count_byte_chunked_32(&data, b'X'), 0);
    assert_eq!(count_byte_chunked_32(&data, b'!'), 7);

    let mut lead_delta = [0_i64; 1];
    coblang_pic::execute_inspect_tallying(
        &data,
        None,
        &[coblang_pic::InspectTallyClause {
            counter_slot: 0,
            kind: coblang_pic::InspectMatchKind::Leading,
            pattern: coblang_pic::InspectOperand::FigurativeByte(b'!'),
            window: coblang_pic::InspectWindowSpec::default(),
        }],
        &mut lead_delta,
    );
    assert_eq!(lead_delta, [1]);

    coblang_pic::execute_inspect_replacing(
        &mut data,
        None,
        &[coblang_pic::InspectReplaceClause {
            kind: coblang_pic::InspectMatchKind::Leading,
            pattern: coblang_pic::InspectOperand::FigurativeByte(b'!'),
            by: coblang_pic::InspectOperand::FigurativeByte(b'*'),
            window: coblang_pic::InspectWindowSpec::default(),
        }],
    );
    assert_eq!(data.first().copied(), Some(b'*'));
    core::hint::black_box(Ok(()))
}

/// Verifies 16-byte (`WASM simd128`) chunked `INSPECT`, ASCII case-folding, and uniform-byte helpers
/// across sub-chunk, exact-chunk, and multi-chunk-plus-remainder buffers.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn chunked_16_byte_simd128_inspect_case_and_uniform_helpers() -> Result<()> {
    use coblang_pic::{
        count_byte_chunked_16, is_all_byte_16, lowercase_ascii_in_place_16,
        replace_byte_chunked_16, uppercase_ascii_in_place_16,
    };

    let mut sample = b"abCD12!@efGH34#$ijKL56%^mnOP78&*qrST9".to_vec();
    assert_eq!(sample.len(), 37);
    uppercase_ascii_in_place_16(&mut sample);
    assert_eq!(&sample, b"ABCD12!@EFGH34#$IJKL56%^MNOP78&*QRST9");
    lowercase_ascii_in_place_16(&mut sample);
    assert_eq!(&sample, b"abcd12!@efgh34#$ijkl56%^mnop78&*qrst9");

    replace_byte_chunked_16(&mut sample, b'a', b'Z');
    replace_byte_chunked_16(&mut sample, b'9', b'Z');
    assert_eq!(count_byte_chunked_16(&sample, b'Z'), 2);
    assert_eq!(count_byte_chunked_16(&sample, b'?'), 0);

    let spaces_37 = vec![b' '; 37];
    assert!(is_all_byte_16(&[], b' '));
    assert!(is_all_byte_16(b"     ", b' '));
    assert!(is_all_byte_16(&spaces_37, b' '));
    for bad_idx in [0_usize, 15, 16, 31, 32, 36] {
        let mut mutated = spaces_37.clone();
        if let Some(slot) = mutated.get_mut(bad_idx) {
            *slot = b'X';
        }
        assert!(!is_all_byte_16(&mutated, b' '));
    }
    core::hint::black_box(Ok(()))
}
