//! Stage 11 gap-closure coverage suite for `coblang-rt-core` (`desc_codec`, `exceptions`, `field_ops`).

use coblang_common::{DigitCount, Result, ScaleFactor};
use coblang_decimal::{
    HighOrderPolicy, OverpunchDialect, PackedSignPolicy, RoundingMode, SizeErrorStatus,
};
use coblang_hir::{
    BlankZeroSpec, DynamicOdoPresence, FloatBinaryWidth, HirDisplayStyle, HirType, JustifiedSpec,
    NumericSignSpec, PicEditOp, Signedness,
};
use coblang_pic::{DefaultInitMode, FillerPolicy, InitCategoryMask, MoveFieldDesc};
use coblang_rt_core::{
    desc_codec::{
        DecodedInitPlan, FillerMembership, RedefinesMembership, RuntimeFieldSpec, RuntimeInitEntry,
        decode_field_spec, decode_init_plan, encode_field_spec, encode_field_spec_with_collation,
        encode_init_plan, is_ascii_alpha_or_group_spec, is_ascii_left_alphanumeric_spec,
        is_ascii_unsigned_int_zoned_spec,
    },
    exceptions::{ProfileFrameSpec, ProfileNodeKind, RuntimeProfiler, format_dump_raw_bytes},
    field_ops::{
        ClassTestKind, DecimalArithOp, DecimalEvalStack, InitStagingState, NegZeroPolicy, RelCmpOp,
        RuntimeMoveSourceKind, runtime_check_class, runtime_execute_move,
    },
};

/// Covers fast-path header bit rejections, `ValueOnlySkipUnvalued` init plans, and `FloatingCurrencyPrefixByte` codec round-trips.
///
/// # Errors
///
/// Returns an error if descriptor or init-plan decoding fails.
#[test]
fn desc_codec_header_guards_value_only_plan_and_currency_prefix_op() -> Result<()> {
    let alpha_gnu = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    });
    let alpha_col_bytes = encode_field_spec_with_collation(
        &RuntimeFieldSpec {
            desc: alpha_gnu,
            packed_sign_rule: PackedSignPolicy::Gnu,
        },
        0x01,
        0xFE,
    );
    assert!(!is_ascii_left_alphanumeric_spec(&alpha_col_bytes));
    assert!(!is_ascii_alpha_or_group_spec(&alpha_col_bytes));

    let raw_col_12 = [32_u8, 0, 0, 0, 0, 0, 1, 4, 0, 0, 0, 0];
    let raw_ebcdic_12 = [2_u8, 0, 0, 0, 0, 0, 1, 4, 0, 0, 0, 0];
    assert!(!is_ascii_left_alphanumeric_spec(&raw_col_12));
    assert!(!is_ascii_left_alphanumeric_spec(&raw_ebcdic_12));
    assert!(!is_ascii_alpha_or_group_spec(&raw_col_12));
    assert!(!is_ascii_alpha_or_group_spec(&raw_ebcdic_12));

    let zoned_col_12 = [32_u8, 0, 0, 0, 0, 0, 3, 4, 0, 0, 0, 0];
    let zoned_ebcdic_12 = [2_u8, 0, 0, 0, 0, 0, 3, 4, 0, 0, 0, 0];
    assert_eq!(is_ascii_unsigned_int_zoned_spec(&zoned_col_12), None);
    assert_eq!(is_ascii_unsigned_int_zoned_spec(&zoned_ebcdic_12), None);
    let mut ebcdic_desc = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    });
    ebcdic_desc.overpunch = OverpunchDialect::EbcdicIbm;
    let ebcdic_bytes = encode_field_spec(&RuntimeFieldSpec {
        desc: ebcdic_desc,
        packed_sign_rule: PackedSignPolicy::Ibm,
    });
    assert!(!is_ascii_left_alphanumeric_spec(&ebcdic_bytes));

    let plan = DecodedInitPlan {
        filler_policy: FillerPolicy::SkipFiller,
        to_value_mask: InitCategoryMask::ALL,
        default_mode: DefaultInitMode::ValueOnlySkipUnvalued,
        entries: Vec::new(),
    };
    let decoded_plan = decode_init_plan(&encode_init_plan(&plan))?;
    assert_eq!(
        decoded_plan.default_mode,
        DefaultInitMode::ValueOnlySkipUnvalued
    );

    let d2 = DigitCount::try_new(2)?;
    let edited_spec = RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::NumericEdited {
            byte_len: 3,
            digits: d2,
            scale: ScaleFactor::ZERO,
            sign_capability: Signedness::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
            edit_ops: vec![
                PicEditOp::FloatingCurrencyPrefixByte(b'U'),
                PicEditOp::FloatingCurrency('$'),
                PicEditOp::DigitSlot,
            ],
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    };
    let round_trip = decode_field_spec(&encode_field_spec(&edited_spec))?;
    assert_eq!(round_trip, edited_spec);
    Ok(())
}

/// Covers non-printable prefixes followed by trailing NULs in `format_dump_raw_bytes` and cross-module section lookup.
#[test]
fn exceptions_dump_nonprintable_nul_tail_and_section_module_mismatch() {
    assert_eq!(format_dump_raw_bytes(&[0x01, 0x00, 0x00]), "0x010000");
    assert_eq!(format_dump_raw_bytes(&[0x80, 0x00, 0x00]), "0x800000");

    let mut prof = RuntimeProfiler::new();
    let _ = prof.register_full_frame(ProfileFrameSpec {
        module_id: "MOD_A",
        section_name: "SEC_MAIN",
        paragraph_name: "",
        entry_name: "",
        source_file: "a.cob",
        line: 25,
        kind: ProfileNodeKind::Section,
    });
    assert_eq!(prof.section_decl_line("MOD_B", "SEC_MAIN"), None);
    assert_eq!(prof.section_decl_line("MOD_A", "SEC_MAIN"), Some(25));
}

/// Covers fast zoned-to-alpha `runtime_execute_move`, `COMP-2` scientific literal paths, and alpha `IS NUMERIC`.
///
/// # Errors
///
/// Returns an error if an expected valid move or class check fails.
#[test]
fn field_ops_move_fastpaths_comp2_scientific_and_alpha_numeric_class() -> Result<()> {
    let alpha4 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let zoned3 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(3)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let mut dst = [0_u8; 4];
    runtime_execute_move(
        RuntimeMoveSourceKind::Field,
        b"123",
        &zoned3,
        &mut dst,
        &alpha4,
    )?;
    assert_eq!(&dst, b"123 ");
    runtime_execute_move(
        RuntimeMoveSourceKind::Field,
        b"12 ",
        &zoned3,
        &mut dst,
        &alpha4,
    )?;
    assert_eq!(&dst, b"12  ");

    let comp1 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatBinary {
            width: FloatBinaryWidth::Bits32,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let comp2 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let mut f32_buf = [0_u8; 4];
    runtime_execute_move(
        RuntimeMoveSourceKind::DecimalAscii,
        b"1.5E+01",
        &[],
        &mut f32_buf,
        &comp1,
    )?;
    let mut f64_buf = [0_u8; 8];
    runtime_execute_move(
        RuntimeMoveSourceKind::DecimalAscii,
        b"2.5",
        &[],
        &mut f64_buf,
        &comp2,
    )?;
    runtime_execute_move(
        RuntimeMoveSourceKind::DecimalAscii,
        b"1.25E+02",
        &[],
        &mut f64_buf,
        &comp2,
    )?;
    assert!((f64::from_ne_bytes(f64_buf) - 125.0).abs() < 1e-12);

    let mut short_f64 = [0_u8; 4];
    runtime_execute_move(
        RuntimeMoveSourceKind::DecimalAscii,
        b"1.25E+02",
        &[],
        &mut short_f64,
        &comp2,
    )?;
    assert!(
        runtime_execute_move(
            RuntimeMoveSourceKind::DecimalAscii,
            b"1.0E+400",
            &[],
            &mut f64_buf,
            &comp2,
        )
        .is_err()
    );

    assert!(!runtime_check_class(b"", &alpha4, ClassTestKind::Numeric)?);
    assert!(runtime_check_class(
        b"907",
        &alpha4,
        ClassTestKind::Numeric
    )?);
    assert!(!runtime_check_class(
        b"90A",
        &alpha4,
        ClassTestKind::Numeric
    )?);
    Ok(())
}

/// Covers `DecimalEvalStack` `push_field`, `push_ascii`, `COMP-2` + `SciExpr` binop, `store_top_with_cause`, and fast compare.
///
/// # Errors
///
/// Returns an error if stack push, binop, compare, or store fails unexpectedly.
#[test]
fn field_ops_decimal_eval_stack_edge_branches() -> Result<()> {
    let zoned1 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let mut iso_z2_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    iso_z2_desc.display_style = HirDisplayStyle::IsoPicWidth;
    let iso_z2 = encode_field_spec(&RuntimeFieldSpec {
        desc: iso_z2_desc,
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let gnu_z2 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(2)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let gnu_z2_v1 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(2)?,
            scale: ScaleFactor::try_new(1)?,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let gnu_z3 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(3)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });

    let mut st = DecimalEvalStack::new();
    st.set_fast_compare(true);
    st.begin();
    st.push_field(b"5", &zoned1)?;
    st.push_field(&[b'1'; 39], &zoned1)?;
    st.push_field(&[0xFF, 0xFE], &zoned1)?;
    st.push_field(b"AB", &zoned1)?;
    st.push_field(b" 5", &iso_z2)?;
    st.push_field(&[b'0'; 39], &gnu_z2)?;
    st.push_ascii(b"0.0")?;
    st.push_ascii(b"0.")?;

    st.begin();
    st.push_field(b"12", &gnu_z2)?;
    st.push_field(b"012", &gnu_z3)?;
    assert!(st.compare_top_two(RelCmpOp::Eq)?);

    st.begin();
    st.push_field(b"12", &gnu_z2)?;
    st.push_field(b"12", &gnu_z2_v1)?;
    assert!(st.compare_top_two(RelCmpOp::Gt)?);

    let comp2 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    st.begin();
    st.push_field(&10.0_f64.to_ne_bytes(), &comp2)?;
    st.push_ascii(b"2.5E+01")?;
    st.apply_binop(DecimalArithOp::Add)?;
    let mut out_f64 = [0_u8; 8];
    let _ = st.store_top(
        &mut out_f64,
        &comp2,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    )?;
    assert!((f64::from_ne_bytes(out_f64) - 35.0).abs() < 1e-12);
    exercise_store_top_zoned_and_packed_edges(&mut st, &zoned1, &gnu_z2_v1)?;
    Ok(())
}

/// Exercises `store_top_with_cause` >`u64` / >`u128` zoned integer, dynamic length `>38` / `.`, and non-packed `PackedIntByteCapacity` paths.
///
/// # Arguments
///
/// * `st` - Active [`DecimalEvalStack`].
/// * `zoned1` - Serialized `PIC 9` descriptor.
/// * `gnu_z2_v1` - Serialized `PIC 9V9` descriptor.
///
/// # Errors
///
/// Returns an error if `push_ascii` or `store_top_with_cause` fails.
fn exercise_store_top_zoned_and_packed_edges(
    st: &mut DecimalEvalStack,
    zoned1: &[u8],
    gnu_z2_v1: &[u8],
) -> Result<()> {
    let mut dst1 = *b"0";
    st.begin();
    st.push_ascii(b"1000000000000000000000000")?;
    let (s_u64_ovf, _) = st.store_top_with_cause(
        &mut dst1,
        zoned1,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    )?;
    assert_eq!(s_u64_ovf, SizeErrorStatus::Exact);

    st.begin();
    st.push_ascii(b"1000000000000000000000000000000000000000")?;
    let (s_u128_ovf, _) = st.store_top_with_cause(
        &mut dst1,
        zoned1,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    )?;
    assert_eq!(s_u128_ovf, SizeErrorStatus::Exact);

    st.begin();
    st.push_ascii(b"7")?;
    let mut dst39 = [b'0'; 39];
    let _ = st.store_top_with_cause(
        &mut dst39,
        zoned1,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    )?;
    let mut dst_dot = *b"0.0";
    let _ = st.store_top_with_cause(
        &mut dst_dot,
        zoned1,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    )?;
    let mut dst_z2 = *b"05";
    let _ = st.store_top_with_cause(
        &mut dst_z2,
        gnu_z2_v1,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::PackedIntByteCapacity,
    )?;
    Ok(())
}

/// Covers streaming `INITIALIZE` unbounded/empty buffers, clamped `Group`/non-alpha targets, `ValueOnlySkipUnvalued`, 4-byte `Index`, and 3D tables.
///
/// # Errors
///
/// Returns an error if an expected valid `INITIALIZE` plan execution fails.
#[test]
fn field_ops_streaming_initialize_edge_branches() -> Result<()> {
    let alpha4_desc = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    });
    let mut init = InitStagingState::new();

    let plan_empty_unb = encode_init_plan(&DecodedInitPlan {
        filler_policy: FillerPolicy::SkipFiller,
        to_value_mask: InitCategoryMask::NONE,
        default_mode: DefaultInitMode::StandardCobol,
        entries: vec![RuntimeInitEntry {
            offset: 0,
            dims: vec![(2, 4), (u32::MAX, 4)],
            byte_len: 4,
            filler: FillerMembership::NamedField,
            redefines: RedefinesMembership::PrimaryStorage,
            desc: alpha4_desc.clone(),
            value_bytes: None,
        }],
    });
    init.execute_plan(&mut [], &plan_empty_unb)?;

    let plan_empty_bounded = encode_init_plan(&DecodedInitPlan {
        filler_policy: FillerPolicy::SkipFiller,
        to_value_mask: InitCategoryMask::NONE,
        default_mode: DefaultInitMode::StandardCobol,
        entries: vec![RuntimeInitEntry {
            offset: 0,
            dims: vec![(2, 4)],
            byte_len: 4,
            filler: FillerMembership::NamedField,
            redefines: RedefinesMembership::PrimaryStorage,
            desc: alpha4_desc.clone(),
            value_bytes: None,
        }],
    });
    assert!(init.execute_plan(&mut [], &plan_empty_bounded).is_err());

    let plan_empty_scalar = encode_init_plan(&DecodedInitPlan {
        filler_policy: FillerPolicy::SkipFiller,
        to_value_mask: InitCategoryMask::NONE,
        default_mode: DefaultInitMode::StandardCobol,
        entries: vec![RuntimeInitEntry {
            offset: 0,
            dims: Vec::new(),
            byte_len: 4,
            filler: FillerMembership::NamedField,
            redefines: RedefinesMembership::PrimaryStorage,
            desc: alpha4_desc.clone(),
            value_bytes: None,
        }],
    });
    assert!(init.execute_plan(&mut [], &plan_empty_scalar).is_err());

    exercise_streaming_init_clamp_and_splat(&mut init, &alpha4_desc)?;
    Ok(())
}

/// Exercises `Group`/non-alpha clamping, `ValueOnlySkipUnvalued`, 4-byte `Index`, 3D splatting, and unbounded ODO truncation.
///
/// # Arguments
///
/// * `init` - Mutable [`InitStagingState`].
/// * `alpha4_desc` - Reusable `PIC X(4)` [`MoveFieldDesc`].
///
/// # Errors
///
/// Returns an error if an expected valid `execute_plan` call fails.
fn exercise_streaming_init_clamp_and_splat(
    init: &mut InitStagingState,
    alpha4_desc: &MoveFieldDesc,
) -> Result<()> {
    let grp_plan = encode_init_plan(&DecodedInitPlan {
        filler_policy: FillerPolicy::SkipFiller,
        to_value_mask: InitCategoryMask::NONE,
        default_mode: DefaultInitMode::StandardCobol,
        entries: vec![RuntimeInitEntry {
            offset: 0,
            dims: Vec::new(),
            byte_len: 8,
            filler: FillerMembership::NamedField,
            redefines: RedefinesMembership::PrimaryStorage,
            desc: MoveFieldDesc::standard_gnu(HirType::Group {
                static_byte_len: 8,
                odo_presence: DynamicOdoPresence::StaticSize,
            }),
            value_bytes: None,
        }],
    });
    let mut short_grp = *b"XYZ";
    init.execute_plan(&mut short_grp, &grp_plan)?;
    assert_eq!(&short_grp, b"   ");

    let zoned_short_plan = encode_init_plan(&DecodedInitPlan {
        filler_policy: FillerPolicy::SkipFiller,
        to_value_mask: InitCategoryMask::NONE,
        default_mode: DefaultInitMode::StandardCobol,
        entries: vec![RuntimeInitEntry {
            offset: 0,
            dims: Vec::new(),
            byte_len: 5,
            filler: FillerMembership::NamedField,
            redefines: RedefinesMembership::PrimaryStorage,
            desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
                digits: DigitCount::try_new(5)?,
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            }),
            value_bytes: None,
        }],
    });
    let mut short_num = *b"999";
    assert!(
        init.execute_plan(&mut short_num, &zoned_short_plan)
            .is_err()
    );
    exercise_streaming_init_value_index_and_3d(init, alpha4_desc)
}

/// Exercises `ValueOnlySkipUnvalued`, 4-byte `Index`, 3D splatting, and unbounded ODO truncation.
///
/// # Arguments
///
/// * `init` - Mutable [`InitStagingState`].
/// * `alpha4_desc` - Reusable `PIC X(4)` [`MoveFieldDesc`].
///
/// # Errors
///
/// Returns an error if an expected valid `execute_plan` call fails.
fn exercise_streaming_init_value_index_and_3d(
    init: &mut InitStagingState,
    alpha4_desc: &MoveFieldDesc,
) -> Result<()> {
    let val_only_plan = encode_init_plan(&DecodedInitPlan {
        filler_policy: FillerPolicy::SkipFiller,
        to_value_mask: InitCategoryMask::NONE,
        default_mode: DefaultInitMode::ValueOnlySkipUnvalued,
        entries: vec![RuntimeInitEntry {
            offset: 0,
            dims: Vec::new(),
            byte_len: 4,
            filler: FillerMembership::NamedField,
            redefines: RedefinesMembership::PrimaryStorage,
            desc: alpha4_desc.clone(),
            value_bytes: None,
        }],
    });
    let mut keep_buf = *b"KEEP";
    init.execute_plan(&mut keep_buf, &val_only_plan)?;
    assert_eq!(&keep_buf, b"KEEP");

    let idx4_plan = encode_init_plan(&DecodedInitPlan {
        filler_policy: FillerPolicy::SkipFiller,
        to_value_mask: InitCategoryMask::NONE,
        default_mode: DefaultInitMode::DefaultByteUnvalued(0xAA),
        entries: vec![RuntimeInitEntry {
            offset: 0,
            dims: Vec::new(),
            byte_len: 4,
            filler: FillerMembership::NamedField,
            redefines: RedefinesMembership::PrimaryStorage,
            desc: MoveFieldDesc::standard_gnu(HirType::Index),
            value_bytes: None,
        }],
    });
    let mut idx4_buf = [0xFF_u8; 4];
    init.execute_plan(&mut idx4_buf, &idx4_plan)?;
    assert_eq!(idx4_buf, [0_u8; 4]);

    let dim3_plan = encode_init_plan(&DecodedInitPlan {
        filler_policy: FillerPolicy::SkipFiller,
        to_value_mask: InitCategoryMask::NONE,
        default_mode: DefaultInitMode::StandardCobol,
        entries: vec![
            RuntimeInitEntry {
                offset: 0,
                dims: vec![(2, 16), (2, 8), (2, 4)],
                byte_len: 4,
                filler: FillerMembership::NamedField,
                redefines: RedefinesMembership::PrimaryStorage,
                desc: alpha4_desc.clone(),
                value_bytes: None,
            },
            RuntimeInitEntry {
                offset: 0,
                dims: vec![(u32::MAX, 4)],
                byte_len: 4,
                filler: FillerMembership::NamedField,
                redefines: RedefinesMembership::PrimaryStorage,
                desc: alpha4_desc.clone(),
                value_bytes: None,
            },
        ],
    });
    let mut buf32 = [b'X'; 32];
    init.execute_plan(&mut buf32, &dim3_plan)?;
    assert_eq!(buf32, [b' '; 32]);
    Ok(())
}
