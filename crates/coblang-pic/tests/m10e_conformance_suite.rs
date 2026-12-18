//! Conformance unit tests for Milestone 10E (`INSPECT BACKWARD`, `-fdefaultbyte` `INITIALIZE`,
//! multi-character `CURRENCY SIGN`, IEEE-754 / IBM HFP float moves & formatting, and zoned fallbacks).

use coblang_common::{DigitCount, Result, ScaleFactor};
use coblang_decimal::{
    Codepage, Decimal64Bid, Decimal128Bid, FixedDecimal, FloatBinary128, HighOrderPolicy,
    OverpunchDialect, PackedSignPolicy, RoundingMode, UnmappedCharPolicy, transcode_bytes,
};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, Comp6Mode, DynamicOdoPresence, FloatBinaryWidth,
    FloatDecimalWidth, HirDisplayStyle, HirFigurative, HirType, JustifiedSpec, NumericSignSpec,
    PicEditOp, Signedness, TruncationPolicy,
};
use coblang_pic::move_engine::format_float_for_ibm_display;
use coblang_pic::{
    CurrencySignSpec, DecimalPointKind, DefaultInitMode, FillerPolicy, InitCategoryMask,
    InitTargetField, InitializeSpec, InspectConvertSpec, InspectDirection, InspectMatchKind,
    InspectOperand, InspectReplaceClause, InspectTallyClause, InspectWindowSpec, MoveFieldDesc,
    MoveSource, NumericEditConfig, NumericPictureMeta, OverlapMoveMode, PictureProgram,
    check_field_is_numeric, decode_numeric_field, encode_ascii_into_float_field,
    execute_initialize, execute_inspect_converting_with_direction,
    execute_inspect_replacing_with_direction, execute_inspect_tallying_with_direction,
    execute_move, execute_move_overlapping_mode, execute_move_with_currency,
    format_field_for_display, format_numeric_edited, store_decimal_to_field,
};

/// Exercises `PIC B99` simple insertion prior to suppression/float and `-fdefaultbyte` `INITIALIZE` modes.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_edit_simple_insertion_and_defaultbyte_initialize() -> Result<()> {
    let prog = PictureProgram::try_numeric(
        vec![
            PicEditOp::InsertBlank,
            PicEditOp::DigitSlot,
            PicEditOp::DigitSlot,
        ],
        NumericPictureMeta {
            digits: DigitCount::try_new(2)?,
            scale: ScaleFactor::ZERO,
            sign_capability: Signedness::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        DecimalPointKind::Period,
        CurrencySignSpec::try_new('$', "$")?,
    )?;
    let (formatted, _) = prog.format_numeric(
        &FixedDecimal::ZERO,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    assert_eq!(formatted, b" 00");
    let (ed_blank, _) = format_numeric_edited(
        &FixedDecimal::ZERO,
        &[PicEditOp::InsertBlank, PicEditOp::DigitSlot],
        NumericEditConfig::standard(
            DigitCount::try_new(1)?,
            ScaleFactor::ZERO,
            Signedness::Unsigned,
            BlankZeroSpec::RetainZero,
        ),
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    assert_eq!(ed_blank, b" 0");

    let alpha_desc = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    });
    let ptr_desc = MoveFieldDesc::standard_gnu(HirType::Pointer);
    let entries = [
        InitTargetField {
            offset: 0,
            byte_len: 4,
            desc: alpha_desc,
            is_filler: false,
            is_redefined: false,
            value_bytes: None,
        },
        InitTargetField {
            offset: 4,
            byte_len: 8,
            desc: ptr_desc,
            is_filler: false,
            is_redefined: false,
            value_bytes: None,
        },
    ];
    let mut buf = [0xFF_u8; 12];
    execute_initialize(
        &mut buf,
        &entries,
        &InitializeSpec {
            filler_policy: FillerPolicy::SkipFiller,
            to_value_mask: InitCategoryMask::ALL,
            replacements: &[],
            default_mode: DefaultInitMode::DefaultByteUnvalued(b'@'),
        },
    )?;
    assert_eq!(&buf[..4], b"@@@@");
    assert_eq!(&buf[4..], &[0_u8; 8]);

    execute_initialize(
        &mut buf,
        &entries,
        &InitializeSpec {
            filler_policy: FillerPolicy::SkipFiller,
            to_value_mask: InitCategoryMask::NONE,
            replacements: &[],
            default_mode: DefaultInitMode::DefaultByteForNonData(0x33),
        },
    )?;
    assert_eq!(&buf[..4], b"    ");
    assert_eq!(&buf[4..], &[0x33_u8; 8]);
    Ok(())
}

/// Exercises `INSPECT BACKWARD` `TALLYING` (`Leading`, `Trailing`, `First`, `All`, `Characters`) and `FigurativeAll`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_inspect_backward_and_signed_zoned_targets() {
    assert_eq!(InspectDirection::default(), InspectDirection::Forward);
    assert_eq!(
        InspectDirection::from_abi_code(0),
        InspectDirection::Forward
    );
    assert_eq!(
        InspectDirection::from_abi_code(1),
        InspectDirection::Backward
    );
    assert_eq!(InspectDirection::Forward.to_abi_code(), 0);
    assert_eq!(InspectDirection::Backward.to_abi_code(), 1);
    assert_eq!(
        InspectOperand::FigurativeAll(b"").materialize_for_len(3),
        b"   "
    );
    assert_eq!(
        InspectOperand::FigurativeAll(b"AB").materialize_for_len(5),
        b"ABABA"
    );

    let win = |after, before| InspectWindowSpec { after, before };
    let mut deltas = [0_i64; 5];
    execute_inspect_tallying_with_direction(
        b"ABABXABYABAB",
        None,
        &[
            InspectTallyClause {
                counter_slot: 0,
                kind: InspectMatchKind::Leading,
                pattern: InspectOperand::Bytes(b"AB"),
                window: InspectWindowSpec::default(),
            },
            InspectTallyClause {
                counter_slot: 1,
                kind: InspectMatchKind::Trailing,
                pattern: InspectOperand::Bytes(b"AB"),
                window: InspectWindowSpec::default(),
            },
            InspectTallyClause {
                counter_slot: 2,
                kind: InspectMatchKind::First,
                pattern: InspectOperand::Bytes(b"AB"),
                window: win(
                    Some(InspectOperand::Bytes(b"Y")),
                    Some(InspectOperand::Bytes(b"X")),
                ),
            },
            InspectTallyClause {
                counter_slot: 3,
                kind: InspectMatchKind::All,
                pattern: InspectOperand::Bytes(b"Z"),
                window: win(Some(InspectOperand::Bytes(b"MISSING")), None),
            },
            InspectTallyClause {
                counter_slot: 4,
                kind: InspectMatchKind::Characters,
                pattern: InspectOperand::Bytes(b""),
                window: win(
                    Some(InspectOperand::Bytes(b"X")),
                    Some(InspectOperand::Bytes(b"Y")),
                ),
            },
        ],
        &mut deltas,
        InspectDirection::Backward,
    );
    assert_eq!(deltas, [2, 2, 1, 0, 0]);
}

/// Exercises `INSPECT BACKWARD` consumed-`Leading`, short-window, odd-`Trailing`, and multi-`First` boundaries.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_inspect_backward_edge_boundaries() {
    let mut d_edge = [0_i64; 4];
    execute_inspect_tallying_with_direction(
        b"ABABAXC",
        None,
        &[
            InspectTallyClause {
                counter_slot: 0,
                kind: InspectMatchKind::All,
                pattern: InspectOperand::Bytes(b"C"),
                window: InspectWindowSpec::default(),
            },
            InspectTallyClause {
                counter_slot: 1,
                kind: InspectMatchKind::Leading,
                pattern: InspectOperand::Bytes(b"BC"),
                window: InspectWindowSpec::default(),
            },
            InspectTallyClause {
                counter_slot: 1,
                kind: InspectMatchKind::Leading,
                pattern: InspectOperand::Bytes(b"C"),
                window: InspectWindowSpec::default(),
            },
            InspectTallyClause {
                counter_slot: 1,
                kind: InspectMatchKind::Leading,
                pattern: InspectOperand::Bytes(b"VERYLONGPAT"),
                window: InspectWindowSpec::default(),
            },
            InspectTallyClause {
                counter_slot: 2,
                kind: InspectMatchKind::Trailing,
                pattern: InspectOperand::Bytes(b"AB"),
                window: InspectWindowSpec::default(),
            },
            InspectTallyClause {
                counter_slot: 2,
                kind: InspectMatchKind::Trailing,
                pattern: InspectOperand::Bytes(b"A"),
                window: InspectWindowSpec {
                    after: Some(InspectOperand::Bytes(b"TOOLONGNEEDLE")),
                    before: None,
                },
            },
            InspectTallyClause {
                counter_slot: 3,
                kind: InspectMatchKind::First,
                pattern: InspectOperand::Bytes(b"A"),
                window: InspectWindowSpec::default(),
            },
        ],
        &mut d_edge,
        InspectDirection::Backward,
    );
    assert_eq!(d_edge, [1, 0, 2, 1]);

    let mut d_align = [0_i64; 2];
    execute_inspect_tallying_with_direction(
        b"AAAAAA",
        None,
        &[
            InspectTallyClause {
                counter_slot: 0,
                kind: InspectMatchKind::First,
                pattern: InspectOperand::Bytes(b"A"),
                window: InspectWindowSpec::default(),
            },
            InspectTallyClause {
                counter_slot: 1,
                kind: InspectMatchKind::Trailing,
                pattern: InspectOperand::Bytes(b"AAA"),
                window: InspectWindowSpec::default(),
            },
        ],
        &mut d_align,
        InspectDirection::Backward,
    );
    assert_eq!(d_align, [1, 1]);

    let mut d_full_lead = [0_i64; 1];
    execute_inspect_tallying_with_direction(
        b"AB",
        None,
        &[InspectTallyClause {
            counter_slot: 0,
            kind: InspectMatchKind::Leading,
            pattern: InspectOperand::Bytes(b"AB"),
            window: InspectWindowSpec::default(),
        }],
        &mut d_full_lead,
        InspectDirection::Backward,
    );
    assert_eq!(d_full_lead, [1]);
}

/// Exercises `INSPECT BACKWARD` empty-pattern/window edges, `REPLACING`, `CONVERTING`, and signed zoned targets.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_inspect_backward_replacing_converting_and_zoned() -> Result<()> {
    let win = |after, before| InspectWindowSpec { after, before };
    let mut d2 = [0_i64; 3];
    execute_inspect_tallying_with_direction(
        b"CDABEF",
        None,
        &[
            InspectTallyClause {
                counter_slot: 0,
                kind: InspectMatchKind::Characters,
                pattern: InspectOperand::Bytes(b""),
                window: win(None, Some(InspectOperand::Bytes(b"EF"))),
            },
            InspectTallyClause {
                counter_slot: 1,
                kind: InspectMatchKind::Leading,
                pattern: InspectOperand::Bytes(b"EF"),
                window: win(Some(InspectOperand::Bytes(b"AB")), None),
            },
            InspectTallyClause {
                counter_slot: 1,
                kind: InspectMatchKind::Leading,
                pattern: InspectOperand::Bytes(b"ZZ"),
                window: InspectWindowSpec::default(),
            },
            InspectTallyClause {
                counter_slot: 2,
                kind: InspectMatchKind::All,
                pattern: InspectOperand::Bytes(b""),
                window: win(None, Some(InspectOperand::Bytes(b""))),
            },
            InspectTallyClause {
                counter_slot: 2,
                kind: InspectMatchKind::First,
                pattern: InspectOperand::Bytes(b""),
                window: win(None, Some(InspectOperand::Bytes(b"NOPE"))),
            },
            InspectTallyClause {
                counter_slot: 2,
                kind: InspectMatchKind::Trailing,
                pattern: InspectOperand::Bytes(b""),
                window: InspectWindowSpec::default(),
            },
        ],
        &mut d2,
        InspectDirection::Backward,
    );
    assert_eq!(d2, [0, 0, 0]);

    let mut rep_buf = *b"AXABBCAB";
    execute_inspect_replacing_with_direction(
        &mut rep_buf,
        None,
        &[
            InspectReplaceClause {
                kind: InspectMatchKind::All,
                pattern: InspectOperand::Bytes(b"AB"),
                by: InspectOperand::Bytes(b"XY"),
                window: win(None, Some(InspectOperand::Bytes(b"BC"))),
            },
            InspectReplaceClause {
                kind: InspectMatchKind::Characters,
                pattern: InspectOperand::Bytes(b""),
                by: InspectOperand::FigurativeByte(b'!'),
                window: win(
                    Some(InspectOperand::Bytes(b"BC")),
                    Some(InspectOperand::Bytes(b"X")),
                ),
            },
        ],
        InspectDirection::Backward,
    );
    assert_eq!(&rep_buf, b"AX!!BCXY");

    let mut conv_buf = *b"abcXabcYabc";
    execute_inspect_converting_with_direction(
        &mut conv_buf,
        None,
        InspectConvertSpec {
            from: InspectOperand::Bytes(b"abc"),
            to: InspectOperand::Bytes(b"ABC"),
            window: win(
                Some(InspectOperand::Bytes(b"Y")),
                Some(InspectOperand::Bytes(b"X")),
            ),
        },
        InspectDirection::Backward,
    );
    assert_eq!(&conv_buf, b"abcXABCYabc");
    m10e_inspect_signed_zoned_helper()
}

/// Helper exercising signed `ZonedDecimal` and non-zoned `Some(desc)` targets in `INSPECT`.
///
/// # Errors
///
/// Returns `CoblangError` if `try_new`, `decode_numeric_field` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn m10e_inspect_signed_zoned_helper() -> Result<()> {
    let d2 = DigitCount::try_new(2)?;
    let s0 = ScaleFactor::ZERO;
    for sign in [
        NumericSignSpec::EmbeddedTrailing,
        NumericSignSpec::EmbeddedLeading,
        NumericSignSpec::SeparateLeading,
    ] {
        let z_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: d2,
            scale: s0,
            sign,
            blank_zero: BlankZeroSpec::RetainZero,
        });
        let mut z_buf = if sign == NumericSignSpec::SeparateLeading {
            vec![b'-', b'1', b'1']
        } else {
            let mut v = vec![0_u8; 2];
            execute_move(
                MoveSource::Decimal(FixedDecimal::from_i64(-11)),
                &mut v,
                &z_desc,
            )?;
            v
        };
        let mut cnt = [0_i64; 1];
        execute_inspect_tallying_with_direction(
            &z_buf,
            Some(&z_desc),
            &[InspectTallyClause {
                counter_slot: 0,
                kind: InspectMatchKind::All,
                pattern: InspectOperand::Bytes(b"1"),
                window: InspectWindowSpec::default(),
            }],
            &mut cnt,
            InspectDirection::Forward,
        );
        assert_eq!(cnt[0], 2);
        execute_inspect_converting_with_direction(
            &mut z_buf,
            Some(&z_desc),
            InspectConvertSpec {
                from: InspectOperand::Bytes(b"12"),
                to: InspectOperand::Bytes(b"23"),
                window: InspectWindowSpec::default(),
            },
            InspectDirection::Forward,
        );
        assert_eq!(
            decode_numeric_field(&z_buf, &z_desc)?,
            FixedDecimal::from_i64(-22)
        );
    }
    Ok(())
}

/// Exercises `execute_move_overlapping_mode`, `execute_move_with_currency`, group/EBCDIC moves, and `decode_numeric_edited_field`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_overlap_currency_and_edited_de_edit_moves() -> Result<()> {
    let a6 = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 6,
        justified: JustifiedSpec::Left,
    });
    let mut ov = *b"ABCDEF";
    let bad_r = core::ops::Range { start: 3, end: 2 };
    assert!(
        execute_move_overlapping_mode(&mut ov, (9..10, &a6), (0..2, &a6), OverlapMoveMode::IsoSafe)
            .is_err()
    );
    assert!(
        execute_move_overlapping_mode(
            &mut ov,
            (bad_r.clone(), &a6),
            (0..2, &a6),
            OverlapMoveMode::IsoSafe
        )
        .is_err()
    );
    assert!(
        execute_move_overlapping_mode(&mut ov, (0..2, &a6), (9..10, &a6), OverlapMoveMode::IsoSafe)
            .is_err()
    );
    assert!(
        execute_move_overlapping_mode(&mut ov, (0..2, &a6), (bad_r, &a6), OverlapMoveMode::IsoSafe)
            .is_err()
    );
    execute_move_overlapping_mode(
        &mut ov,
        (0..2, &a6),
        (1..5, &a6),
        OverlapMoveMode::IbmDestructive,
    )?;
    assert_eq!(&ov, b"AAA  F");
    assert_eq!(
        decode_numeric_field(b"000042", &a6)?,
        FixedDecimal::from_i64(42)
    );

    let eur = CurrencySignSpec::try_new('$', "EUR")?;
    let ne_ty = HirType::NumericEdited {
        byte_len: 7,
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign_capability: Signedness::Unsigned,
        edit_ops: vec![
            PicEditOp::FixedCurrency('$'),
            PicEditOp::DigitSlot,
            PicEditOp::DigitSlot,
            PicEditOp::DigitSlot,
            PicEditOp::DigitSlot,
        ],
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let ne_desc = MoveFieldDesc::standard_gnu(ne_ty);
    let mut dst_ne = [0_u8; 7];
    execute_move_with_currency(
        MoveSource::AlphanumericLiteral(b"EUR12"),
        &mut dst_ne,
        &ne_desc,
        &eur,
    )?;
    execute_move_with_currency(
        MoveSource::Utf8Literal(b"EUR12"),
        &mut dst_ne,
        &ne_desc,
        &eur,
    )?;
    assert_eq!(&dst_ne, b"EUR0012");

    let z4_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let mut z4 = [0_u8; 4];
    execute_move_with_currency(
        MoveSource::Field {
            bytes: &dst_ne,
            desc: &ne_desc,
        },
        &mut z4,
        &z4_desc,
        &eur,
    )?;
    assert_eq!(&z4, b"0012");

    execute_move_with_currency(
        MoveSource::Decimal(FixedDecimal::from_i64(34)),
        &mut dst_ne,
        &ne_desc,
        &eur,
    )?;
    assert_eq!(&dst_ne, b"EUR0034");
    Ok(())
}

/// Exercises EBCDIC currency moves, figurative currency moves, and `Group` -> `Zoned`/`Utf8` moves.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_ebcdic_currency_and_group_moves() -> Result<()> {
    let eur = CurrencySignSpec::try_new('$', "EUR")?;
    let a6 = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 6,
        justified: JustifiedSpec::Left,
    });
    let z4_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let mut z4 = [0_u8; 4];
    let mut ne_desc = MoveFieldDesc::standard_gnu(HirType::NumericEdited {
        byte_len: 7,
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign_capability: Signedness::Unsigned,
        edit_ops: vec![
            PicEditOp::FixedCurrency('$'),
            PicEditOp::DigitSlot,
            PicEditOp::DigitSlot,
            PicEditOp::DigitSlot,
            PicEditOp::DigitSlot,
        ],
        blank_zero: BlankZeroSpec::RetainZero,
    });

    ne_desc.overpunch = OverpunchDialect::EbcdicIbm;
    let usd = CurrencySignSpec::try_new('$', "$")?;
    let mut ebcdic_ne = [0_u8; 5];
    execute_move_with_currency(
        MoveSource::Decimal(FixedDecimal::from_i64(56)),
        &mut ebcdic_ne,
        &ne_desc,
        &usd,
    )?;
    assert_eq!(
        decode_numeric_field(&ebcdic_ne, &ne_desc)?,
        FixedDecimal::from_i64(56)
    );

    let mut dst_a = [0_u8; 6];
    execute_move_with_currency(
        MoveSource::Figurative(HirFigurative::Space),
        &mut dst_a,
        &a6,
        &eur,
    )?;
    assert_eq!(&dst_a, b"      ");

    let grp_desc = MoveFieldDesc::standard_gnu(HirType::Group {
        static_byte_len: 4,
        odo_presence: DynamicOdoPresence::StaticSize,
    });
    execute_move(
        MoveSource::Field {
            bytes: b"0078",
            desc: &grp_desc,
        },
        &mut z4,
        &z4_desc,
    )?;
    assert_eq!(&z4, b"0078");
    let u8_desc = MoveFieldDesc::standard_gnu(HirType::Utf8 { byte_len: 4 });
    let mut u8_buf = [0_u8; 4];
    execute_move(
        MoveSource::Field {
            bytes: b"ABCD",
            desc: &grp_desc,
        },
        &mut u8_buf,
        &u8_desc,
    )?;
    assert_eq!(&u8_buf, b"ABCD");
    Ok(())
}

/// Exercises `decode_numeric_edited_field` for `DB`, implied-`V`, `IsoPicWidth`, and explicit `.`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_numeric_edited_de_edit_db_and_implied_v() -> Result<()> {
    let db_desc = MoveFieldDesc::standard_gnu(HirType::NumericEdited {
        byte_len: 5,
        digits: DigitCount::try_new(3)?,
        scale: ScaleFactor::try_new(2)?,
        sign_capability: Signedness::Signed,
        edit_ops: vec![
            PicEditOp::DigitSlot,
            PicEditOp::DigitSlot,
            PicEditOp::DigitSlot,
            PicEditOp::FixedDebitDb,
        ],
        blank_zero: BlankZeroSpec::RetainZero,
    });
    assert_eq!(
        decode_numeric_field(b"125DB", &db_desc)?,
        FixedDecimal::parse_str("1.25")?
    );
    assert!(decode_numeric_field(b"125DX", &db_desc).is_err());
    assert_eq!(
        decode_numeric_field(b"    5", &db_desc)?,
        FixedDecimal::parse_str("0.05")?
    );
    assert_eq!(
        decode_numeric_field(b"     ", &db_desc)?,
        FixedDecimal::parse_str("0.00")?
    );
    let mut iso_db_desc = db_desc;
    iso_db_desc.display_style = HirDisplayStyle::IsoPicWidth;
    assert_eq!(
        decode_numeric_field(b"00125", &iso_db_desc)?,
        FixedDecimal::parse_str("1.25")?
    );
    let dot_ed = MoveFieldDesc::standard_gnu(HirType::NumericEdited {
        byte_len: 4,
        digits: DigitCount::try_new(3)?,
        scale: ScaleFactor::try_new(2)?,
        sign_capability: Signedness::Unsigned,
        edit_ops: vec![
            PicEditOp::DigitSlot,
            PicEditOp::InsertDecimalPoint,
            PicEditOp::DigitSlot,
            PicEditOp::DigitSlot,
        ],
        blank_zero: BlankZeroSpec::RetainZero,
    });
    assert_eq!(
        decode_numeric_field(b"1.25", &dot_ed)?,
        FixedDecimal::parse_str("1.25")?
    );
    Ok(())
}

/// Exercises all IEEE-754 binary & BID decimal float-to-float moves, ASCII float encoding, and ISO float->binary moves.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_float_to_float_and_ascii_float_encoding() -> Result<()> {
    let f_short = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits32,
    });
    let f_long = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits64,
    });
    let f_ext = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits128,
    });
    let d16 = MoveFieldDesc::standard_gnu(HirType::FloatDecimal {
        width: FloatDecimalWidth::Decimal64,
    });
    let d34 = MoveFieldDesc::standard_gnu(HirType::FloatDecimal {
        width: FloatDecimalWidth::Decimal128,
    });
    let a4 = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    });

    let mut b4 = [0_u8; 4];
    let mut b8 = [0_u8; 8];
    let mut b16 = [0_u8; 16];
    let mut d8 = [0_u8; 8];
    let mut d16b = [0_u8; 16];

    encode_ascii_into_float_field("1,5", &mut b4, &f_short.ty)?;
    encode_ascii_into_float_field("2,5", &mut b8, &f_long.ty)?;
    encode_ascii_into_float_field("3,5", &mut b16, &f_ext.ty)?;
    encode_ascii_into_float_field("4,5", &mut d8, &d16.ty)?;
    encode_ascii_into_float_field("5,5", &mut d16b, &d34.ty)?;
    assert!(encode_ascii_into_float_field("bad", &mut b4, &f_short.ty).is_err());
    assert!(encode_ascii_into_float_field("bad", &mut b8, &f_long.ty).is_err());
    encode_ascii_into_float_field("1.0", &mut b4, &a4.ty)?;

    let mut copy4 = [0_u8; 4];
    execute_move(
        MoveSource::Field {
            bytes: &b4,
            desc: &f_short,
        },
        &mut copy4,
        &f_short,
    )?;
    assert_eq!(copy4, b4);
    assert!(
        execute_move(
            MoveSource::Field {
                bytes: &[0; 2],
                desc: &f_short
            },
            &mut copy4,
            &f_short
        )
        .is_err()
    );

    let mut tmp8 = [0_u8; 8];
    let mut tmp16 = [0_u8; 16];
    let mut tmp4 = [0_u8; 4];
    execute_move(
        MoveSource::Field {
            bytes: &b4,
            desc: &f_short,
        },
        &mut tmp8,
        &f_long,
    )?;
    execute_move(
        MoveSource::Field {
            bytes: &b8,
            desc: &f_long,
        },
        &mut tmp16,
        &f_ext,
    )?;
    execute_move(
        MoveSource::Field {
            bytes: &b16,
            desc: &f_ext,
        },
        &mut tmp4,
        &f_short,
    )?;
    Ok(())
}

/// Exercises BID decimal float-to-float and cross binary/BID float conversions.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m10e_bid_and_cross_float_moves() -> Result<()> {
    let f_short = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits32,
    });
    let f_long = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits64,
    });
    let f_ext = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits128,
    });
    let d16 = MoveFieldDesc::standard_gnu(HirType::FloatDecimal {
        width: FloatDecimalWidth::Decimal64,
    });
    let d34 = MoveFieldDesc::standard_gnu(HirType::FloatDecimal {
        width: FloatDecimalWidth::Decimal128,
    });
    let b4 = 1.5_f32.to_ne_bytes();
    let b8 = 2.5_f64.to_ne_bytes();
    let b16 = FloatBinary128::from_f64(3.5)?.to_ne_bytes();
    let mut d8 = [0_u8; 8];
    let mut d16b = [0_u8; 16];
    encode_ascii_into_float_field("4,5", &mut d8, &d16.ty)?;
    encode_ascii_into_float_field("5,5", &mut d16b, &d34.ty)?;
    let mut tmp4 = [0_u8; 4];
    let mut tmp8 = [0_u8; 8];
    let mut bid34_out = [0_u8; 16];
    let mut bid16_out = [0_u8; 8];
    execute_move(
        MoveSource::Field {
            bytes: &d8,
            desc: &d16,
        },
        &mut bid34_out,
        &d34,
    )?;
    execute_move(
        MoveSource::Field {
            bytes: &d16b,
            desc: &d34,
        },
        &mut bid16_out,
        &d16,
    )?;

    execute_move(
        MoveSource::Field {
            bytes: &b4,
            desc: &f_short,
        },
        &mut bid16_out,
        &d16,
    )?;
    execute_move(
        MoveSource::Field {
            bytes: &b8,
            desc: &f_long,
        },
        &mut bid16_out,
        &d16,
    )?;
    execute_move(
        MoveSource::Field {
            bytes: &b16,
            desc: &f_ext,
        },
        &mut bid16_out,
        &d16,
    )?;
    execute_move(
        MoveSource::Field {
            bytes: &d8,
            desc: &d16,
        },
        &mut tmp4,
        &f_short,
    )?;
    execute_move(
        MoveSource::Field {
            bytes: &d16b,
            desc: &d34,
        },
        &mut tmp8,
        &f_long,
    )?;
    Ok(())
}

/// Exercises short-buffer error guards and ISO float-to-binary moves across IEEE-754 and BID float descriptors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_float_to_float_errors_and_iso_binary_moves() -> Result<()> {
    let f_short = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits32,
    });
    let f_long = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits64,
    });
    let f_ext = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits128,
    });
    let d16 = MoveFieldDesc::standard_gnu(HirType::FloatDecimal {
        width: FloatDecimalWidth::Decimal64,
    });
    let d34 = MoveFieldDesc::standard_gnu(HirType::FloatDecimal {
        width: FloatDecimalWidth::Decimal128,
    });
    let b4 = 1.5_f32.to_ne_bytes();
    let b8 = 2.5_f64.to_ne_bytes();
    let b16 = FloatBinary128::from_f64(3.5)?.to_ne_bytes();
    for (src_desc, dst_len, dst_desc) in [
        (&f_short, 8_usize, &f_long),
        (&f_long, 4, &f_short),
        (&f_ext, 4, &f_short),
        (&d16, 16, &d34),
        (&d34, 8, &d16),
        (&f_short, 8, &d16),
        (&f_long, 8, &d16),
        (&f_ext, 8, &d16),
        (&d16, 4, &f_short),
        (&d34, 8, &f_long),
    ] {
        let mut dst_buf = vec![0_u8; dst_len];
        assert!(
            execute_move(
                MoveSource::Field {
                    bytes: &[0; 2],
                    desc: src_desc,
                },
                &mut dst_buf,
                dst_desc,
            )
            .is_err()
        );
    }

    let mut iso_short = f_short.clone();
    iso_short.display_style = HirDisplayStyle::IsoPicWidth;
    let mut iso_long = f_long;
    iso_long.display_style = HirDisplayStyle::IsoPicWidth;
    let mut iso_ext = f_ext;
    iso_ext.display_style = HirDisplayStyle::IsoPicWidth;
    let mut iso_bin = MoveFieldDesc::standard_gnu(HirType::BinaryInt {
        byte_width: 4,
        digits: DigitCount::try_new(9)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    });
    let gnu_bin = iso_bin.clone();
    iso_bin.display_style = HirDisplayStyle::IsoPicWidth;
    let mut bin_out = [0_u8; 4];
    execute_move(
        MoveSource::Field {
            bytes: &b4,
            desc: &iso_short,
        },
        &mut bin_out,
        &iso_bin,
    )?;
    execute_move(
        MoveSource::Field {
            bytes: &b4,
            desc: &f_short,
        },
        &mut bin_out,
        &gnu_bin,
    )?;
    let _ignored = decode_numeric_field(&b8, &iso_long)?;
    let _ignored = decode_numeric_field(&b16, &iso_ext)?;
    Ok(())
}

/// Exercises `format_field_for_display` and `format_float_for_ibm_display` across ISO, Gnu, and IBM HFP styles.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_display_formatters_iso_gnu_and_ibm() -> Result<()> {
    let z3_gnu = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::try_new(3)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    assert!(format_field_for_display(&[0, 0, 0], &z3_gnu).is_err());
    let mut z3_iso = z3_gnu;
    z3_iso.display_style = HirDisplayStyle::IsoPicWidth;
    assert_eq!(format_field_for_display(&[b'4', 0, b'9'], &z3_iso)?, b"4");
    z3_iso.overpunch = OverpunchDialect::EbcdicIbm;
    assert_eq!(
        format_field_for_display(&[0xF4, 0x00, 0xF9], &z3_iso)?,
        b"4"
    );

    let mut a3_iso = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 3,
        justified: JustifiedSpec::Left,
    });
    a3_iso.display_style = HirDisplayStyle::IsoPicWidth;
    assert_eq!(format_field_for_display(b"A\0B", &a3_iso)?, b"A");

    let mut pk_hw = MoveFieldDesc::standard_gnu(HirType::PackedDecimal {
        digits: DigitCount::try_new(3)?,
        scale: ScaleFactor::try_new(1)?,
        sign: Signedness::Unsigned,
        unsigned_comp6: Comp6Mode::StandardComp3,
    });
    pk_hw.display_style = HirDisplayStyle::GnuHardwareWidth;
    assert_eq!(format_field_for_display(&[0x12, 0x3F], &pk_hw)?, b"123");

    let cases: [(HirType, Vec<u8>); 5] = [
        (
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits32,
            },
            1.5_f32.to_ne_bytes().to_vec(),
        ),
        (
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            1.5_f64.to_ne_bytes().to_vec(),
        ),
        (
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits128,
            },
            FloatBinary128::from_f64(1.5)?.to_ne_bytes().to_vec(),
        ),
        (
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal64,
            },
            Decimal64Bid::from_fixed_decimal(
                &FixedDecimal::parse_str("1.5")?,
                RoundingMode::NearestEven,
            )?
            .to_ne_bytes()
            .to_vec(),
        ),
        (
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal128,
            },
            Decimal128Bid::from_fixed_decimal(
                &FixedDecimal::parse_str("1.5")?,
                RoundingMode::NearestEven,
            )?
            .to_ne_bytes()
            .to_vec(),
        ),
    ];
    for (prec_ty, good_bytes) in cases {
        let mut iso_d = MoveFieldDesc::standard_gnu(prec_ty);
        iso_d.display_style = HirDisplayStyle::IsoPicWidth;
        assert_eq!(format_field_for_display(&good_bytes, &iso_d)?, b"1.5");
        assert!(format_field_for_display(&[0], &iso_d).is_err());
    }
    let short_desc = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits32,
    });
    let long_desc = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits64,
    });
    assert!(format_field_for_display(&f32::NAN.to_ne_bytes(), &short_desc).is_err());
    assert!(format_field_for_display(&f64::INFINITY.to_ne_bytes(), &long_desc).is_err());
    Ok(())
}

/// Exercises `format_float_for_ibm_display` across `COMP-1`, `COMP-2`, and `FLOAT-EXTENDED`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10e_ibm_float_display_formatters() -> Result<()> {
    assert_eq!(
        format_float_for_ibm_display(&1.5_f32.to_ne_bytes(), FloatBinaryWidth::Bits32, b'.')?,
        b" .15000000E 01"
    );
    assert_eq!(
        format_float_for_ibm_display(&1.5_f64.to_ne_bytes(), FloatBinaryWidth::Bits64, b'.')?,
        b" .15000000000000000E 01"
    );
    assert_eq!(
        format_float_for_ibm_display(
            &FloatBinary128::from_f64(1.5)?.to_ne_bytes(),
            FloatBinaryWidth::Bits128,
            b'.'
        )?,
        b"1.5"
    );
    assert!(format_float_for_ibm_display(&[0], FloatBinaryWidth::Bits32, b'.').is_err());
    assert!(format_float_for_ibm_display(&[0], FloatBinaryWidth::Bits64, b'.').is_err());
    assert!(format_float_for_ibm_display(&[0], FloatBinaryWidth::Bits128, b'.').is_err());
    Ok(())
}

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
#[test]
fn phase5_string_verbs_empty_prefix_partial_head_and_zero_offset_delim() {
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
}
