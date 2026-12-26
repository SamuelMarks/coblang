//! Shared test helper functions `helpers_ext` for `stage11_rt_core_cov_suite`.

use super::*;

/// Exercises backward `Leading` (`pos < np`, `eff_end` truncation, mismatch, boundary) and `Trailing` non-multiple alignment pairs.
///
/// # Arguments
///
/// * `deltas` - Three-slot tally counter accumulator.
pub(super) fn exercise_m17_unicode_backward_pairs(deltas: &mut [i64; 3]) {
    use coblang_pic::{InspectDirection, InspectMatchKind};
    use coblang_rt_core::{
        m10_staging::{StagedInspectOperand, StagedTallyClause},
        m17_unicode_ops::{CharUnitMode, execute_unicode_inspect_tally_replace_with_direction},
    };

    for (subj, c1_pat, c2_kind, c2_pat) in [
        (
            b"CCBBAD".as_slice(),
            b"D".as_slice(),
            InspectMatchKind::Leading,
            b"D".as_slice(),
        ),
        (b"XYZ", b"Z", InspectMatchKind::Leading, b"YZ"),
        (b"BAA", b"NO", InspectMatchKind::Leading, b"A"),
        (b"AA", b"NO", InspectMatchKind::Leading, b"A"),
        (b"AAAA", b"A", InspectMatchKind::Trailing, b"AA"),
    ] {
        let pair = [
            StagedTallyClause {
                counter_slot: 0,
                kind: InspectMatchKind::First,
                pattern: StagedInspectOperand::Bytes(c1_pat.to_vec()),
                after: None,
                before: None,
            },
            StagedTallyClause {
                counter_slot: 99,
                kind: c2_kind,
                pattern: StagedInspectOperand::Bytes(c2_pat.to_vec()),
                after: None,
                before: None,
            },
        ];
        let mut tmp = subj.to_vec();
        execute_unicode_inspect_tally_replace_with_direction(
            &mut tmp,
            CharUnitMode::Utf8Scalars,
            &pair,
            &[],
            deltas,
            InspectDirection::Backward,
        );
    }
}

/// Exercises `EvalStackItem::negated` and `DecimalEvalStack::push_field` (`FloatDecimal`, `fast_compare = false`, `zoned1`, `PackedDecimal`) on `rlib`.
///
/// # Errors
///
/// Returns an error if valid decimal/float push operations fail.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_field_ops_float_dec_and_neg_rlib() -> Result<()> {
    use coblang_hir::{Comp6Mode, FloatDecimalWidth};

    let d64_s = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal64,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let d128_s = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal128,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let f64_s = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let z2 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(2)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let z1 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let mut z1_ebcdic_d = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::ONE,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    z1_ebcdic_d.overpunch = OverpunchDialect::EbcdicIbm;
    let z1_ebcdic = encode_field_spec(&RuntimeFieldSpec {
        desc: z1_ebcdic_d,
        packed_sign_rule: PackedSignPolicy::Ibm,
    });
    let comp3 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::PackedDecimal {
            digits: DigitCount::try_new(3)?,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            unsigned_comp6: Comp6Mode::StandardComp3,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });

    let mut st = DecimalEvalStack::new();
    st.set_fast_compare(false);
    st.push_field(b"25", &z2)?;
    st.set_fast_compare(true);
    assert!(st.push_field(&[0; 7], &d64_s).is_err());
    let _ignored = st.push_field(&0x7C00_0000_0000_0000_u64.to_ne_bytes(), &d64_s);
    st.push_field(&[0_u8; 8], &d64_s)?;
    assert!(st.push_field(&[0; 9], &d128_s).is_err());
    st.push_field(&[0_u8; 16], &d128_s)?;
    st.negate_top();
    st.push_field(&1.5_f64.to_ne_bytes(), &f64_s)?;
    st.negate_top();
    st.push_ascii(b"1.25E1")?;
    st.negate_top();
    st.push_field(b"12", &z1)?;
    st.push_field(b"XX", &z1)?;
    st.push_field(&[0xF5], &z1_ebcdic)?;
    st.push_field(&[0x12, 0x3C], &comp3)?;
    Ok(())
}

/// Exercises remaining `DecimalEvalStack::store_top_with_cause` branches (`2091`, `FloatDecimal`, `NaN`/overflow float, `zoned1`, `PackedIntByteCapacity`, `-10` modulo `-0`) on `rlib`.
///
/// # Errors
///
/// Returns an error if valid stack push/store operations fail.
pub(super) fn exercise_field_ops_store_top_rlib_branches() -> Result<()> {
    use coblang_hir::{Comp6Mode, FloatDecimalWidth};

    let z2 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(2)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let z1 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let z1_signed = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let f64_s = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let d64_s = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal64,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let comp3_38 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::PackedDecimal {
            digits: DigitCount::try_new(38)?,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            unsigned_comp6: Comp6Mode::StandardComp3,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });

    let mut st = DecimalEvalStack::new();
    let mut dst2 = *b"00";
    let mut dst8 = [0_u8; 8];
    st.push_ascii(b"123")?;
    let _ignored = st.store_top_with_cause(
        &mut dst2,
        &z2,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    )?;
    let _ignored = st.store_top_with_cause(
        &mut dst8,
        &d64_s,
        RoundingMode::NearestEven,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    )?;
    let _ignored = st.store_top_with_cause(
        &mut dst2,
        &z2,
        RoundingMode::Prohibited,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    )?;

    st.begin();
    st.push_field(&f64::INFINITY.to_ne_bytes(), &f64_s)?;
    let _ignored = st.store_top_with_cause(
        &mut dst2,
        &z2,
        RoundingMode::Truncation,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    )?;
    st.begin();
    st.push_field(&1.5_f64.to_ne_bytes(), &f64_s)?;
    let _ignored = st.store_top_with_cause(
        &mut dst2,
        &z2,
        RoundingMode::Prohibited,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    )?;
    exercise_field_ops_store_top_tail(&mut st, &z1, &z1_signed, &comp3_38)
}

/// Tail helper for `exercise_field_ops_store_top_rlib_branches` covering `zoned1` dynamic sign, `PackedIntByteCapacity` 38-digit, and `-10` modulo `-0`.
///
/// # Arguments
///
/// * `st` - Active [`DecimalEvalStack`].
/// * `z1` - Serialized `PIC 9` descriptor.
/// * `z1_signed` - Serialized `PIC S9` descriptor.
/// * `comp3_38` - Serialized 38-digit `COMP-3` descriptor.
///
/// # Errors
///
/// Returns an error if valid stack push/store operations fail.
pub(super) fn exercise_field_ops_store_top_tail(
    st: &mut DecimalEvalStack,
    z1: &[u8],
    z1_signed: &[u8],
    comp3_38: &[u8],
) -> Result<()> {
    st.begin();
    st.push_ascii(b"-3")?;
    for mut dyn_buf in [*b"00", *b"+0", *b"0."] {
        let _ignored = st.store_top_with_cause(
            &mut dyn_buf,
            z1,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        )?;
    }

    st.begin();
    st.push_ascii(b"5")?;
    let mut s1 = *b"0";
    let _ignored = st.store_top_with_cause(
        &mut s1,
        z1_signed,
        RoundingMode::Truncation,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::PackedIntByteCapacity,
    )?;
    let mut bad_pk = [0xFF_u8; 20];
    let _ignored = st.store_top_with_cause(
        &mut bad_pk,
        comp3_38,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::PackedIntByteCapacity,
    );
    let mut ok_pk38 = [0_u8; 20];
    if let Some(last) = ok_pk38.last_mut() {
        *last = 0x0C;
    }
    let _ignored = st.store_top_with_cause(
        &mut ok_pk38,
        comp3_38,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::PackedIntByteCapacity,
    )?;

    st.begin();
    st.push_ascii(b"-10")?;
    let _ignored = st.store_top_with_cause(
        &mut s1,
        z1_signed,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    )?;
    exercise_display_staging_float_nan_and_ibm_styles()
}

/// Covers `DisplayStagingBuffer::push_field` for `NaN` `COMP-1`/`COMP-2`, `Bits128` non-ISO `NaN` error, and `PackedSignPolicy::Ibm` with `GnuPrettyWidth` vs `IsoPicWidth`.
///
/// # Errors
///
/// Returns an error if valid float display formatting fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_display_staging_float_nan_and_ibm_styles() -> Result<()> {
    let mut disp = DisplayStagingBuffer::new();
    let gnu_ibm_f32 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatBinary {
            width: FloatBinaryWidth::Bits32,
        }),
        packed_sign_rule: PackedSignPolicy::Ibm,
    });
    disp.push_field(&3.141_592_5_f32.to_ne_bytes(), &gnu_ibm_f32)?;
    assert_eq!(disp.take_bytes(), b"3.1415925");

    disp.push_field(&f32::NAN.to_ne_bytes(), &gnu_ibm_f32)?;
    assert_eq!(disp.take_bytes(), b"NaN");

    let gnu_f64 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    disp.push_field(&f64::NAN.to_ne_bytes(), &gnu_f64)?;
    assert_eq!(disp.take_bytes(), b"NaN");

    let gnu_f128 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatBinary {
            width: FloatBinaryWidth::Bits128,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    assert!(disp.push_field(&[0xFF_u8; 16], &gnu_f128).is_err());

    let mut iso_gnu_f32_desc = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits32,
    });
    iso_gnu_f32_desc.display_style = HirDisplayStyle::IsoPicWidth;
    let iso_gnu_f32 = encode_field_spec(&RuntimeFieldSpec {
        desc: iso_gnu_f32_desc,
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    disp.push_field(&1.5_f32.to_ne_bytes(), &iso_gnu_f32)?;
    assert_eq!(disp.take_bytes(), b"1.5");
    exercise_gnu_dump_typed_values_and_rich_sections();
    Ok(())
}

/// Covers all branches of `DumpValueSpec`, `format_dump_typed_bytes`, `format_gnu_dump_alphanumeric`,
/// `format_dump_section_block`, and `format_rich_module_dump_report`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_gnu_dump_typed_values_and_rich_sections() {
    let specs = [
        DumpValueSpec::LegacyRaw { is_group: false },
        DumpValueSpec::LegacyRaw { is_group: true },
        DumpValueSpec::Group,
        DumpValueSpec::Alphanumeric,
        DumpValueSpec::ZonedDecimal {
            digits: 4,
            scale: 2,
            signed: true,
            leading_sign: true,
            separate_sign: true,
        },
        DumpValueSpec::PackedDecimal {
            digits: 5,
            scale: 0,
            signed: true,
            comp6: true,
        },
        DumpValueSpec::BinaryInt {
            digits: 9,
            scale: 0,
            signed: true,
            big_endian: true,
        },
        DumpValueSpec::Pointer,
    ];
    for sp in specs {
        let bits = sp.to_packed_bits(5);
        assert_eq!(DumpValueSpec::from_packed_bits(bits), (5, sp));
    }
    assert!(DumpValueSpec::LegacyRaw { is_group: true }.is_group());
    assert!(!DumpValueSpec::LegacyRaw { is_group: false }.is_group());
    assert!(DumpValueSpec::Group.is_group());
    assert!(!DumpValueSpec::Alphanumeric.is_group());
    assert!(!DumpValueSpec::Pointer.is_group());
    assert!(!specs[3].is_group());
    assert!(!specs[4].is_group());
    assert!(!specs[5].is_group());
    assert_eq!(format_dump_typed_bytes(b"AB", specs[1]), None);
    assert_eq!(format_dump_typed_bytes(b"AB", DumpValueSpec::Group), None);
    assert_eq!(
        format_dump_typed_bytes(b"AB", specs[0]).as_deref(),
        Some("'AB'")
    );
    assert_eq!(
        format_dump_typed_bytes(&0x1234_5678_u32.to_ne_bytes(), DumpValueSpec::Pointer).as_deref(),
        Some(" 0x12345678")
    );
    assert_eq!(
        format_dump_typed_bytes(
            &0x0102_0304_0506_0708_u64.to_ne_bytes(),
            DumpValueSpec::Pointer
        )
        .as_deref(),
        Some(" 0x0102030405060708")
    );
    assert_eq!(
        format_dump_typed_bytes(b"XY", DumpValueSpec::Pointer).as_deref(),
        Some("'XY'")
    );

    exercise_gnu_dump_alphanumeric_variants();
    exercise_gnu_dump_zoned_packed_binary_variants();
    exercise_gnu_dump_rich_section_blocks();
    exercise_dangling_entry_profiler_and_float_fill_display();
}

/// Exercises all figurative, quoted, trailing-NUL, escaped, and 2-line hex-ruler paths in `format_gnu_dump_alphanumeric`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_gnu_dump_alphanumeric_variants() {
    assert_eq!(format_gnu_dump_alphanumeric(b""), "''");
    assert_eq!(format_gnu_dump_alphanumeric(b" "), "SPACE");
    assert_eq!(format_gnu_dump_alphanumeric(b"  "), "ALL SPACES");
    assert_eq!(format_gnu_dump_alphanumeric(b"0"), "'0'");
    assert_eq!(format_gnu_dump_alphanumeric(b"00"), "ALL ZEROES");
    assert_eq!(format_gnu_dump_alphanumeric(b"\0"), "LOW-VALUE");
    assert_eq!(format_gnu_dump_alphanumeric(b"\0\0"), "ALL LOW-VALUES");
    assert_eq!(format_gnu_dump_alphanumeric(b"\xFF"), "HIGH-VALUE");
    assert_eq!(format_gnu_dump_alphanumeric(b"\xFF\xFF"), "ALL HIGH-VALUES");

    let mut long_pr = vec![b'A'; 60];
    long_pr.extend_from_slice(b"   ");
    let q = format_gnu_dump_alphanumeric(&long_pr);
    assert!(q.contains("57:'AAA'"));

    let mut tr_nul = b"Hello  ".to_vec();
    tr_nul.extend_from_slice(&[0, 0, 0]);
    assert!(format_gnu_dump_alphanumeric(&tr_nul).contains("trailing LOW-VALUES"));
    assert_eq!(format_gnu_dump_alphanumeric(b"A\t\0\0"), "A\\t\\0\\0");

    let mut esc_nul_tail = vec![b'X'; 56];
    esc_nul_tail.extend_from_slice(b"\\");
    esc_nul_tail.extend_from_slice(b"\t\n\r\0\0   ");
    let esc_s = format_dump_typed_bytes(&esc_nul_tail, DumpValueSpec::Alphanumeric);
    assert!(esc_s.as_deref().unwrap_or("").contains(" : "));
    assert_eq!(format_gnu_dump_alphanumeric(b"\0\t"), "\\0\\t");

    let mut ruler = vec![b'Q'; 26];
    if let Some(slot) = ruler.get_mut(1) {
        *slot = 0x11;
    }
    let hex_r = format_gnu_dump_alphanumeric(&ruler);
    assert!(hex_r.contains(" 1 x ") && hex_r.contains("25 x "));
}

/// Exercises zoned (`SEPARATE` and overpunch) formatting in `format_dump_typed_bytes`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_gnu_dump_zoned_packed_binary_variants() {
    let z_sep_lead = DumpValueSpec::ZonedDecimal {
        digits: 3,
        scale: 1,
        signed: true,
        leading_sign: true,
        separate_sign: true,
    };
    let z_sep_trail = DumpValueSpec::ZonedDecimal {
        digits: 2,
        scale: 0,
        signed: true,
        leading_sign: false,
        separate_sign: true,
    };
    assert_eq!(
        format_dump_typed_bytes(b"", z_sep_lead).as_deref(),
        Some("''")
    );
    assert_eq!(
        format_dump_typed_bytes(b"-", z_sep_lead).as_deref(),
        Some("'-'")
    );
    assert_eq!(
        format_dump_typed_bytes(b"-123", z_sep_lead).as_deref(),
        Some(" -12.3")
    );
    assert_eq!(
        format_dump_typed_bytes(b"+000", z_sep_lead).as_deref(),
        Some(" +00.0")
    );
    assert_eq!(
        format_dump_typed_bytes(b"12 ", z_sep_trail).as_deref(),
        Some(" +12")
    );
    assert_eq!(
        format_dump_typed_bytes(b"?12", z_sep_lead).as_deref(),
        Some("'?12'")
    );
    assert_eq!(
        format_dump_typed_bytes(b"-1X", z_sep_lead).as_deref(),
        Some("'-1X'")
    );

    let z_ovp_lead = DumpValueSpec::ZonedDecimal {
        digits: 2,
        scale: 0,
        signed: true,
        leading_sign: true,
        separate_sign: false,
    };
    let z_ovp_trail = DumpValueSpec::ZonedDecimal {
        digits: 2,
        scale: 0,
        signed: true,
        leading_sign: false,
        separate_sign: false,
    };
    let z_uns = DumpValueSpec::ZonedDecimal {
        digits: 3,
        scale: 0,
        signed: false,
        leading_sign: false,
        separate_sign: false,
    };
    for inp in [
        b"{5".as_slice(),
        b"@5",
        b"A5",
        b"}0",
        b"J5",
        b"p5",
        b"95",
        b"Z5",
    ] {
        let _ignored = format_dump_typed_bytes(inp, z_ovp_lead);
    }
    assert_eq!(
        format_dump_typed_bytes(b"1B", z_ovp_trail).as_deref(),
        Some(" +12")
    );
    assert_eq!(format_dump_typed_bytes(b"", z_uns).as_deref(), Some("''"));
    assert_eq!(
        format_dump_typed_bytes(b"7", z_uns).as_deref(),
        Some(" 007")
    );
    assert_eq!(
        format_dump_typed_bytes(b"7X", z_uns).as_deref(),
        Some("'7X'")
    );
    exercise_gnu_dump_packed_variants();
    exercise_gnu_dump_binary_variants();
}

/// Exercises `COMP-3` and `COMP-6` packed BCD formatting in `format_dump_typed_bytes`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_gnu_dump_packed_variants() {
    let pk_s = DumpValueSpec::PackedDecimal {
        digits: 5,
        scale: 0,
        signed: true,
        comp6: false,
    };
    let pk_u = DumpValueSpec::PackedDecimal {
        digits: 5,
        scale: 0,
        signed: false,
        comp6: false,
    };
    let pk_c6 = DumpValueSpec::PackedDecimal {
        digits: 5,
        scale: 0,
        signed: false,
        comp6: true,
    };
    assert_eq!(format_dump_typed_bytes(b"", pk_s).as_deref(), Some("''"));
    assert_eq!(
        format_dump_typed_bytes(&[0x58, 0x58, 0x58], pk_u).as_deref(),
        Some(" 58585")
    );
    assert_eq!(
        format_dump_typed_bytes(&[0x00, 0x42, 0x5D], pk_s).as_deref(),
        Some(" -00425")
    );
    assert_eq!(
        format_dump_typed_bytes(&[0x00, 0x42, 0x5B], pk_s).as_deref(),
        Some(" -00425")
    );
    assert_eq!(
        format_dump_typed_bytes(&[0x00, 0x42, 0x5C], pk_s).as_deref(),
        Some(" +00425")
    );
    let _ignored = format_dump_typed_bytes(&[0xA0, 0x1C], pk_s);
    let _ignored = format_dump_typed_bytes(&[0x0A, 0x1C], pk_s);
    let _ignored = format_dump_typed_bytes(&[0x01, 0xAC], pk_s);
    assert_eq!(
        format_dump_typed_bytes(&[0x12, 0x34], pk_c6).as_deref(),
        Some(" 01234")
    );
    let _ignored = format_dump_typed_bytes(&[0xA2], pk_c6);
    let _ignored = format_dump_typed_bytes(&[0x1A], pk_c6);
}

/// Exercises all signed/unsigned, big/little-endian, and `> 8`-byte one's-complement binary paths.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_gnu_dump_binary_variants() {
    let big_signed = DumpValueSpec::BinaryInt {
        digits: 4,
        scale: 0,
        signed: true,
        big_endian: true,
    };
    let native_signed = DumpValueSpec::BinaryInt {
        digits: 2,
        scale: 0,
        signed: true,
        big_endian: false,
    };
    let big_unsigned = DumpValueSpec::BinaryInt {
        digits: 3,
        scale: 0,
        signed: false,
        big_endian: true,
    };
    let native_unsigned = DumpValueSpec::BinaryInt {
        digits: 3,
        scale: 0,
        signed: false,
        big_endian: false,
    };
    assert_eq!(
        format_dump_typed_bytes(b"", big_signed).as_deref(),
        Some("''")
    );
    let _ignored = format_dump_typed_bytes(&[0_u8; 17], big_signed);
    assert_eq!(
        format_dump_typed_bytes(&(-12_i16).to_be_bytes(), big_signed).as_deref(),
        Some(" -0012")
    );
    assert_eq!(
        format_dump_typed_bytes(&12_i16.to_be_bytes(), big_signed).as_deref(),
        Some(" +0012")
    );
    assert_eq!(
        format_dump_typed_bytes(&(-1234_i16).to_le_bytes(), native_signed).as_deref(),
        Some(" -34")
    );
    assert_eq!(
        format_dump_typed_bytes(&1234_i16.to_le_bytes(), native_signed).as_deref(),
        Some(" +34")
    );
    assert_eq!(
        format_dump_typed_bytes(&[13_u8], big_unsigned).as_deref(),
        Some(" 013")
    );
    assert_eq!(
        format_dump_typed_bytes(&13_u16.to_le_bytes(), native_unsigned).as_deref(),
        Some(" 013")
    );
    let mut be12_neg = [0xFF_u8; 12];
    if let Some(last) = be12_neg.last_mut() {
        *last = 0xFE;
    }
    assert_eq!(
        format_dump_typed_bytes(&be12_neg, big_signed).as_deref(),
        Some(" -0001")
    );
    assert_eq!(
        format_dump_typed_bytes(&[0xFF_u8; 12], big_signed).as_deref(),
        Some(" +0000")
    );
    assert_eq!(
        format_dump_typed_bytes(&[0_u8; 12], big_signed).as_deref(),
        Some(" +0000")
    );
}

/// Builds sample [`DumpRichRow`] entries for `exercise_gnu_dump_rich_section_blocks`.
pub(super) fn sample_rich_dump_rows() -> Vec<DumpRichRow> {
    let long_nm = "VERY-LONG-THIRTY-FIVE-CHARACTER-ITEM-NAME";
    vec![
        DumpRichRow {
            level: 1,
            name: String::from("GRP"),
            is_group: true,
            subscripts: Vec::new(),
            formatted_value: None,
        },
        DumpRichRow {
            level: 5,
            name: String::from("NULL-GRP"),
            is_group: true,
            subscripts: Vec::new(),
            formatted_value: Some(String::from("<NULL> address")),
        },
        DumpRichRow {
            level: 77,
            name: String::from(long_nm),
            is_group: false,
            subscripts: Vec::new(),
            formatted_value: Some(String::from("<NULL> address")),
        },
        DumpRichRow {
            level: 5,
            name: String::from(long_nm),
            is_group: false,
            subscripts: Vec::new(),
            formatted_value: Some(String::from("'v'")),
        },
        DumpRichRow {
            level: 5,
            name: String::from("BAD"),
            is_group: false,
            subscripts: Vec::new(),
            formatted_value: Some(String::from("<ABORTED>")),
        },
        DumpRichRow {
            level: 15,
            name: String::from("T2"),
            is_group: false,
            subscripts: vec![4, 1],
            formatted_value: Some(String::from("'X'")),
        },
        DumpRichRow {
            level: 15,
            name: String::from("T2"),
            is_group: false,
            subscripts: vec![4, 2],
            formatted_value: Some(String::from("'X'")),
        },
        DumpRichRow {
            level: 1,
            name: String::from("S"),
            is_group: false,
            subscripts: vec![1],
            formatted_value: Some(String::from(" 01")),
        },
        DumpRichRow {
            level: 1,
            name: String::from("S"),
            is_group: false,
            subscripts: vec![2],
            formatted_value: Some(String::from(" 01")),
        },
        DumpRichRow {
            level: 1,
            name: String::from("S"),
            is_group: false,
            subscripts: vec![3],
            formatted_value: Some(String::from(" 01")),
        },
        DumpRichRow {
            level: 1,
            name: String::from("S"),
            is_group: false,
            subscripts: vec![4],
            formatted_value: Some(String::from(" 02")),
        },
    ]
}

/// Builds edge-case [`DumpRichRow`] entries exercising run-length compression break conditions.
pub(super) fn sample_rich_dump_edge_rows() -> Vec<DumpRichRow> {
    let mut edge_rows = sample_rich_dump_rows();
    edge_rows.extend([
        DumpRichRow {
            level: 5,
            name: String::from("R0"),
            is_group: false,
            subscripts: vec![1],
            formatted_value: None,
        },
        DumpRichRow {
            level: 5,
            name: String::from("R1"),
            is_group: false,
            subscripts: vec![1],
            formatted_value: Some(String::from("<NULL> address")),
        },
        DumpRichRow {
            level: 5,
            name: String::from("R2"),
            is_group: false,
            subscripts: vec![1],
            formatted_value: Some(String::from("<ABORTED>")),
        },
        DumpRichRow {
            level: 5,
            name: String::from("R3"),
            is_group: false,
            subscripts: vec![1],
            formatted_value: Some(String::from("'A'")),
        },
        DumpRichRow {
            level: 5,
            name: String::from("R3"),
            is_group: true,
            subscripts: vec![2],
            formatted_value: None,
        },
        DumpRichRow {
            level: 5,
            name: String::from("R4"),
            is_group: false,
            subscripts: vec![1],
            formatted_value: Some(String::from("'A'")),
        },
        DumpRichRow {
            level: 5,
            name: String::from("OTHER"),
            is_group: false,
            subscripts: vec![2],
            formatted_value: Some(String::from("'A'")),
        },
        DumpRichRow {
            level: 5,
            name: String::from("R5"),
            is_group: false,
            subscripts: vec![1],
            formatted_value: Some(String::from("'A'")),
        },
        DumpRichRow {
            level: 5,
            name: String::from("R5"),
            is_group: false,
            subscripts: vec![9],
            formatted_value: Some(String::from("'A'")),
        },
    ]);
    edge_rows
}

/// Exercises `format_dump_section_block`, `format_rich_module_dump_report`, and empty-file skipping in `format_cob_stacktrace`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_gnu_dump_rich_section_blocks() {
    let empty_blk = DumpSectionBlock {
        header_title: String::from("WORKING-STORAGE"),
        preamble: String::new(),
        rows: Vec::new(),
    };
    assert_eq!(format_dump_section_block(&empty_blk), "");
    let st_single_named = format_cob_stacktrace(
        &[DumpStackFrame {
            module_name: String::from("m"),
            entry_name: String::from("m"),
            entry_file: String::from("m.cob"),
            entry_line: 10,
            last_verb: String::from("MOVE"),
            locations: vec![(String::from("P1"), String::from("m.cob"), 12)],
        }],
        "m",
    );
    assert!(st_single_named.contains("\tP1 at m.cob:12\n"));
    let blk = DumpSectionBlock {
        header_title: String::from("FD FLATFILE"),
        preamble: String::from("   File is OPEN\n   FILE STATUS  '00'\n"),
        rows: sample_rich_dump_edge_rows(),
    };
    let st = format_cob_stacktrace(
        &[DumpStackFrame {
            module_name: String::from("m"),
            entry_name: String::from("m"),
            entry_file: String::from("m.cob"),
            entry_line: 10,
            last_verb: String::from("MOVE"),
            locations: vec![
                (String::new(), String::new(), 0),
                (String::from("P"), String::from("m.cob"), 12),
            ],
        }],
        "m",
    );
    assert!(st.contains("\tP at m.cob:12\n") && !st.contains("at :0"));
    let rep = format_rich_module_dump_report(
        "test",
        &st,
        &[RenderedRichModuleDump {
            program_id: String::from("m"),
            source_file: String::from("m.cob"),
            compile_time: String::from("Jan 25 2002 12:00:00"),
            blocks: vec![empty_blk, blk],
        }],
    );
    assert!(rep.contains("T2 (4,2) same as (1)") && rep.contains("S (2..3) same as (1)"));
    let rep_no_st = format_rich_module_dump_report("test", "", &[]);
    assert!(rep_no_st.contains("Module dump due to test"));
}

/// Exercises `RuntimeProfiler::should_unwind_dangling_entry_module` and `record_float_to_dec_mantissa` / `is_non_digit_all_fill_float`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_dangling_entry_profiler_and_float_fill_display() {
    let mut prof = RuntimeProfiler::new();
    let mod_m1 = prof.register_frame("M1", "M1", "m1.cob", 1, ProfileNodeKind::Module);
    let mod_m2 = prof.register_frame("M2", "M2", "m2.cob", 1, ProfileNodeKind::Module);
    let _ignored = prof.register_frame("M2", "S1", "m2.cob", 5, ProfileNodeKind::Section);
    let _ignored = prof.register_frame("M1", "S2", "m1.cob", 6, ProfileNodeKind::Section);
    let _ignored = prof.register_frame("M1", "S1", "m1.cob", 7, ProfileNodeKind::Section);
    assert_eq!(prof.section_decl_line("M1", "S1"), Some(7));
    let par_m1_p1 = prof.register_full_frame(ProfileFrameSpec {
        module_id: "M1",
        section_name: "",
        paragraph_name: "P1",
        entry_name: "",
        source_file: "m1.cob",
        line: 10,
        kind: ProfileNodeKind::Paragraph,
    });
    let par_m1_p2 = prof.register_full_frame(ProfileFrameSpec {
        module_id: "M1",
        section_name: "",
        paragraph_name: "P2",
        entry_name: "",
        source_file: "m1.cob",
        line: 20,
        kind: ProfileNodeKind::Paragraph,
    });
    let par_m2_p1 = prof.register_full_frame(ProfileFrameSpec {
        module_id: "M2",
        section_name: "",
        paragraph_name: "P1",
        entry_name: "",
        source_file: "m2.cob",
        line: 10,
        kind: ProfileNodeKind::Paragraph,
    });
    let call_m1_p1 = prof.register_full_frame(ProfileFrameSpec {
        module_id: "M1",
        section_name: "",
        paragraph_name: "P1",
        entry_name: "CALLEE",
        source_file: "m1.cob",
        line: 12,
        kind: ProfileNodeKind::Call,
    });

    // Empty stack & single-element stack:
    assert!(prof.enter_frame_tick(call_m1_p1, "m1.cob", 12).is_ok());
    assert!(prof.pop_top_frame_tick());
    assert!(prof.enter_frame_tick(mod_m1, "m1.cob", 1).is_ok());
    assert!(prof.enter_frame_tick(call_m1_p1, "m1.cob", 12).is_ok());
    while prof.pop_top_frame_tick() {}

    // Non-matching stacks (`top` not Module, `top.module_id != M1`, `caller` not Paragraph, `caller.module_id != M1`, `caller.paragraph_name != P1`):
    for (bottom, top) in [
        (mod_m1, par_m1_p1),
        (par_m1_p1, mod_m2),
        (mod_m1, mod_m1),
        (par_m2_p1, mod_m1),
        (par_m1_p2, mod_m1),
    ] {
        assert!(prof.enter_frame_tick(bottom, "m1.cob", 1).is_ok());
        assert!(prof.enter_frame_tick(top, "m1.cob", 2).is_ok());
        assert!(prof.enter_frame_tick(call_m1_p1, "m1.cob", 12).is_ok());
        while prof.pop_top_frame_tick() {}
    }

    // Matching dangling `ENTRY` module stack `[par_m1_p1, mod_m1]`:
    assert!(prof.enter_frame_tick(par_m1_p1, "m1.cob", 10).is_ok());
    assert!(prof.enter_frame_tick(mod_m1, "m1.cob", 15).is_ok());
    assert!(prof.enter_frame_tick(call_m1_p1, "m1.cob", 12).is_ok());
    let exit_line = prof.format_stack_trace_line("EXIT").unwrap_or_default();
    assert!(exit_line.ends_with(" -> EXIT\n") && exit_line.lines().count() == 1);
    let enter_line = prof.format_stack_trace_line("ENTER").unwrap_or_default();
    assert!(enter_line.contains(" -> EXIT\n") && enter_line.ends_with(" -> ENTER\n"));

    exercise_float_to_dec_mantissa_and_all_fill_display();
}

/// Exercises `record_float_to_dec_mantissa` and `is_non_digit_all_fill_float` across `Bits32`, `Bits64`, and `Bits128`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_float_to_dec_mantissa_and_all_fill_display() {
    let f64_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let f32_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatBinary {
            width: FloatBinaryWidth::Bits32,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let Ok(d4) = DigitCount::try_new(4) else {
        return;
    };
    let zoned_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: d4,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let alpha_right_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Right,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });

    let src_f64 = 42.5_f64.to_ne_bytes();
    let mut dst_zoned = [b'0'; 4];
    assert!(
        runtime_execute_move(
            RuntimeMoveSourceKind::Field,
            &src_f64,
            &f64_spec,
            &mut dst_zoned,
            &zoned_spec,
        )
        .is_ok()
    );
    let mut dst_f32 = [0_u8; 4];
    assert!(
        runtime_execute_move(
            RuntimeMoveSourceKind::Field,
            &src_f64,
            &f64_spec,
            &mut dst_f32,
            &f32_spec,
        )
        .is_ok()
    );
    let mut dst_alpha = [b' '; 4];
    let _ignored = runtime_execute_move(
        RuntimeMoveSourceKind::Field,
        &src_f64,
        &f64_spec,
        &mut dst_alpha,
        &alpha_right_spec,
    );

    let mut stage = DisplayStagingBuffer::new();
    let mut f32_iso_desc = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits32,
    });
    f32_iso_desc.display_style = HirDisplayStyle::IsoPicWidth;
    let f32_iso_ibm_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: f32_iso_desc,
        packed_sign_rule: PackedSignPolicy::Ibm,
    });
    assert!(
        stage
            .push_field(&1.5_f32.to_ne_bytes(), &f32_iso_ibm_spec)
            .is_ok()
    );
    assert!(stage.push_field(&[0_u8; 2], &f32_iso_ibm_spec).is_err());
    assert!(stage.push_field(b"**", &f32_spec).is_err());
    assert!(stage.push_field(b"1111", &f32_spec).is_ok());
    assert!(stage.push_field(b"*1**", &f32_spec).is_ok());
    assert!(stage.push_field(b"****", &f32_spec).is_ok());
    assert!(stage.push_field(b"********", &f64_spec).is_ok());

    let mut st = DecimalEvalStack::new();
    st.begin();
    assert!(st.push_ascii(b"12.5").is_ok());
    assert!(
        st.store_top_with_cause(
            &mut dst_zoned,
            &zoned_spec,
            RoundingMode::Prohibited,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        )
        .is_ok()
    );
}

/// Exercises `DecimalEvalStack` `push_ascii`, `IsoStandard*` binop sticky-status, `store_top_with_cause`, and `divide_remainder` error paths.
///
/// # Arguments
///
/// * `f64_spec` - Encoded `COMP-2` descriptor.
/// * `d64_spec` - Encoded `FLOAT-DECIMAL-16` descriptor.
/// * `d128_spec` - Encoded `FLOAT-DECIMAL-34` descriptor.
/// * `zoned_spec` - Encoded `PIC 9(4)` descriptor.
///
/// # Errors
///
/// Returns `CoblangError` if an expected valid stack operation fails.
///
/// # Panics
///
/// Panics if any assertion in this helper fails.
pub(super) fn exercise_eval_stack_rlib_edges(
    f64_spec: &[u8],
    d64_spec: &[u8],
    d128_spec: &[u8],
    zoned_spec: &[u8],
) -> Result<()> {
    use coblang_decimal::ArithmeticDialectMode;

    let mut st = DecimalEvalStack::new();
    st.begin();
    assert!(st.push_ascii(b"1e999999999999").is_err());

    st.push_ascii(b"10")?;
    st.push_ascii(b"3")?;
    st.apply_binop_with_mode(DecimalArithOp::Div, ArithmeticDialectMode::IsoStandard)?;

    for mode in [
        ArithmeticDialectMode::IsoStandardDecimal,
        ArithmeticDialectMode::IsoStandardBinary,
    ] {
        st.begin();
        st.push_ascii(b"4")?;
        st.push_ascii(b"2")?;
        st.apply_binop_with_mode(DecimalArithOp::Add, mode)?;
        st.push_ascii(b"0")?;
        st.apply_binop_with_mode(DecimalArithOp::Div, mode)?;
        st.push_ascii(b"0")?;
        st.apply_binop_with_mode(DecimalArithOp::Div, mode)?;
    }

    st.begin();
    st.push_field(&[0xFF; 16], d128_spec)?;
    assert!(
        st.store_top_with_cause(
            &mut [0_u8; 8],
            d64_spec,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        )
        .is_err()
    );

    let bad_bin_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::BinaryInt {
            byte_width: 0,
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: coblang_hir::BinaryEndianness::Native,
            trunc: coblang_hir::TruncationPolicy::FullBinaryRange,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    st.begin();
    st.push_ascii(b"-1")?;
    assert!(
        st.store_top_with_cause(
            &mut [0_u8; 1],
            &bad_bin_spec,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        )
        .is_err()
    );

    let q_init = (&b"0000"[..], zoned_spec, RoundingMode::Truncation);
    let r_init = (&b"0000"[..], zoned_spec);
    st.begin();
    st.push_ascii(b"10")?;
    st.push_field(&f64::NAN.to_ne_bytes(), f64_spec)?;
    assert!(
        st.divide_remainder(q_init, r_init, HighOrderPolicy::FlagOverflow)
            .is_err()
    );
    st.begin();
    st.push_field(&f64::NAN.to_ne_bytes(), f64_spec)?;
    st.push_ascii(b"2")?;
    assert!(
        st.divide_remainder(q_init, r_init, HighOrderPolicy::FlagOverflow)
            .is_err()
    );
    Ok(())
}
