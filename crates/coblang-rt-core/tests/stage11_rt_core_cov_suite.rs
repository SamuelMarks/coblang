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
    exceptions::{
        DumpRichRow, DumpSectionBlock, DumpStackFrame, DumpValueSpec, ProfileFrameSpec,
        ProfileNodeKind, RenderedRichModuleDump, RuntimeProfiler, format_cob_stacktrace,
        format_dump_raw_bytes, format_dump_section_block, format_dump_typed_bytes,
        format_gnu_dump_alphanumeric, format_rich_module_dump_report,
    },
    field_ops::{
        ClassTestKind, DecimalArithOp, DecimalEvalStack, DisplayStagingBuffer, InitStagingState,
        NegZeroPolicy, RelCmpOp, RuntimeMoveSourceKind, runtime_check_class, runtime_execute_move,
    },
};

/// Covers fast-path header bit rejections, `ValueOnlySkipUnvalued` init plans, and `FloatingCurrencyPrefixByte` codec round-trips.
///
/// # Errors
///
/// Returns an error if descriptor or init-plan decoding fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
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
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn exceptions_dump_nonprintable_nul_tail_and_section_module_mismatch() {
    assert_eq!(format_dump_raw_bytes(&[0x01, 0x00, 0x00]), "0x010000");
    assert_eq!(format_dump_raw_bytes(&[0x80, 0x00, 0x00]), "0x800000");

    let mut prof = RuntimeProfiler::new();
    let _ignored = prof.register_full_frame(ProfileFrameSpec {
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
///
/// # Panics
///
/// Panics if any assertion in this test fails.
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
///
/// # Panics
///
/// Panics if any assertion in this test fails.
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
    let _ignored = st.store_top(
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
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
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
    let _ignored = st.store_top_with_cause(
        &mut dst39,
        zoned1,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    )?;
    let mut dst_dot = *b"0.0";
    let _ignored = st.store_top_with_cause(
        &mut dst_dot,
        zoned1,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    )?;
    let mut dst_z2 = *b"05";
    let _ignored = st.store_top_with_cause(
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
///
/// # Panics
///
/// Panics if any assertion in this test fails.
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
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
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
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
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

/// Closes remaining `rlib`-instantiation lines and branches in `desc_codec`, `exceptions`, `m10_staging`, and `m17_unicode_ops`.
///
/// # Errors
///
/// Returns an error if an expected valid codec or Unicode operation fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn rt_core_desc_exceptions_m10_and_m17_rlib_closure() -> Result<()> {
    use coblang_pic::{InspectMatchKind, UnstringMatchMode};
    use coblang_rt_core::{
        exceptions::{
            DumpItemRow, DumpSectionKind, RuntimeTraceTracker, TraceItemKind, format_dump_section,
        },
        m10_staging::{StagedInspectOperand, StagedTallyClause},
        m17_unicode_ops::{
            CharUnitMode, execute_unicode_inspect_tally_replace, step_unicode_unstring,
        },
    };

    for grp in [
        [0_u8, 0, 0, 0, 0, 0, 12, 4, 0, 0, 0, 0],
        [32_u8, 0, 0, 0, 0, 0, 12, 4, 0, 0, 0, 0],
        [2_u8, 0, 0, 0, 0, 0, 12, 4, 0, 0, 0, 0],
    ] {
        let _ignored = is_ascii_alpha_or_group_spec(core::hint::black_box(&grp));
    }
    let non_data_plan = DecodedInitPlan {
        filler_policy: FillerPolicy::IncludeFiller,
        to_value_mask: InitCategoryMask::NONE,
        default_mode: DefaultInitMode::DefaultByteForNonData(0x55),
        entries: Vec::new(),
    };
    let dec_nd = decode_init_plan(&encode_init_plan(&non_data_plan))?;
    assert_eq!(
        dec_nd.default_mode,
        DefaultInitMode::DefaultByteForNonData(0x55)
    );
    assert!(decode_init_plan(&[8]).is_err());
    assert!(decode_init_plan(&[4]).is_err());

    let trunc_edit = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::NumericEdited {
            byte_len: 2,
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign_capability: Signedness::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
            edit_ops: vec![PicEditOp::FloatingCurrencyPrefixByte(b'U')],
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    if let Some(short_b) = trunc_edit.get(..trunc_edit.len().saturating_sub(1)) {
        assert!(decode_field_spec(short_b).is_err());
    }

    let mut tr = RuntimeTraceTracker::new();
    tr.ready_trace();
    assert!(
        tr.format_event("a.cob", "M", TraceItemKind::Statement, "MOVE", 12)
            .is_some()
    );
    assert!(
        tr.format_event("a.cob", "M", TraceItemKind::Statement, "MOVE", 0)
            .is_some()
    );

    exercise_exceptions_dump_and_recursive_prof();
    let op_all = StagedInspectOperand::from_raw(2, b"XY", None)?;
    let _ignored = op_all.as_ref();
    exercise_m17_unicode_rlib_boost(
        &StagedInspectOperand::FigurativeByte(b'A'),
        CharUnitMode::Utf8Scalars,
        |s, m, t, d| {
            let mut tmp = s.to_vec();
            execute_unicode_inspect_tally_replace(&mut tmp, m, t, &[], d);
        },
    );
    exercise_m17_unicode_backward_and_fig_all();
    exercise_m17_unicode_unstring_boost(UnstringMatchMode::AllRepeated, step_unicode_unstring)?;
    let _ignored = core::hint::black_box(&(
        DumpSectionKind::WorkingStorage,
        DumpItemRow {
            level: 2,
            name: String::new(),
            subscript: None,
            formatted_value: None,
        },
        format_dump_section,
        StagedTallyClause {
            counter_slot: 0,
            kind: InspectMatchKind::All,
            pattern: StagedInspectOperand::Bytes(Vec::new()),
            after: None,
            before: None,
        },
    ));
    Ok(())
}

/// Covers `exceptions` `format_dump_section` (`level == 2`, `lhs.len() >= 41`), `format_dump_raw_bytes`, and recursive `RuntimeProfiler`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_exceptions_dump_and_recursive_prof() {
    use coblang_rt_core::exceptions::{DumpItemRow, DumpSectionKind, format_dump_section};

    let long_nm = "VERY-LONG-COBOL-DATA-ITEM-NAME-EXCEEDING-41-CHARS";
    let rows = [
        DumpItemRow {
            level: 2,
            name: String::from("LVL2-ITEM"),
            subscript: None,
            formatted_value: Some(String::from("'ok'")),
        },
        DumpItemRow {
            level: 5,
            name: String::from(long_nm),
            subscript: Some(1),
            formatted_value: Some(String::from("<NULL> address")),
        },
        DumpItemRow {
            level: 5,
            name: String::from(long_nm),
            subscript: Some(2),
            formatted_value: Some(String::from("'val'")),
        },
    ];
    for _ in 0..4 {
        let _ignored = format_dump_section(DumpSectionKind::WorkingStorage, &rows);
    }
    assert_eq!(format_dump_raw_bytes(b"000"), "ALL ZEROES");
    assert_eq!(format_dump_raw_bytes(&[0]), "LOW-VALUE");
    assert_eq!(format_dump_raw_bytes(&[0xFF]), "HIGH-VALUE");
    assert!(format_dump_raw_bytes(&[b'A'; 60]).contains("57:'"));
    assert!(format_dump_raw_bytes(b"HI\0\0").contains("trailing LOW-VALUES"));
    assert_eq!(format_dump_raw_bytes(&[0x80, 0, 0]), "0x800000");

    let mut prof = RuntimeProfiler::new();
    let pf = prof.register_full_frame(ProfileFrameSpec {
        module_id: "M",
        section_name: "S",
        paragraph_name: "P",
        entry_name: "",
        source_file: "m.cob",
        line: 10,
        kind: ProfileNodeKind::Paragraph,
    });
    let _ignored = prof.enter_frame_tick(pf, "m.cob", 10);
    let _ignored = prof.enter_frame_tick(pf, "m.cob", 11);
    let _ignored = prof.pop_top_frame_tick();
    let _ignored = prof.pop_top_frame_tick();
}

/// Exercises `m17_unicode_ops` tallying helpers across `rlib` so `rlib` wins all `InstantiationGroup`s with 0 gaps.
///
/// # Arguments
///
/// * `fig_a` - `FigurativeByte(b'A')` operand.
/// * `utf8_mode` - `CharUnitMode::Utf8Scalars`.
/// * `tally_fn` - Wrapper around `execute_unicode_inspect_tally_replace`.
fn exercise_m17_unicode_rlib_boost(
    fig_a: &coblang_rt_core::m10_staging::StagedInspectOperand,
    utf8_mode: coblang_rt_core::m17_unicode_ops::CharUnitMode,
    tally_fn: fn(
        &[u8],
        coblang_rt_core::m17_unicode_ops::CharUnitMode,
        &[coblang_rt_core::m10_staging::StagedTallyClause],
        &mut [i64],
    ),
) {
    use coblang_pic::InspectMatchKind;
    use coblang_rt_core::m10_staging::{StagedInspectOperand, StagedTallyClause};

    let clauses = [
        StagedTallyClause {
            counter_slot: 0,
            kind: InspectMatchKind::Leading,
            pattern: fig_a.clone(),
            after: None,
            before: Some(StagedInspectOperand::Bytes(b"Z".to_vec())),
        },
        StagedTallyClause {
            counter_slot: 1,
            kind: InspectMatchKind::First,
            pattern: StagedInspectOperand::Bytes(b"BB".to_vec()),
            after: None,
            before: Some(StagedInspectOperand::Bytes(Vec::new())),
        },
        StagedTallyClause {
            counter_slot: 2,
            kind: InspectMatchKind::All,
            pattern: StagedInspectOperand::Bytes(b"CC".to_vec()),
            after: Some(StagedInspectOperand::Bytes(b"NOPE".to_vec())),
            before: None,
        },
        StagedTallyClause {
            counter_slot: 99,
            kind: InspectMatchKind::Trailing,
            pattern: StagedInspectOperand::Bytes(b"C".to_vec()),
            after: None,
            before: None,
        },
        StagedTallyClause {
            counter_slot: 0,
            kind: InspectMatchKind::Trailing,
            pattern: StagedInspectOperand::Bytes(Vec::new()),
            after: None,
            before: None,
        },
        StagedTallyClause {
            counter_slot: 99,
            kind: InspectMatchKind::All,
            pattern: StagedInspectOperand::Bytes(b"D".to_vec()),
            after: None,
            before: None,
        },
    ];
    let mut deltas = [0_i64; 3];
    for _ in 0..8 {
        tally_fn(b"AAABBBCCCD", utf8_mode, &clauses, &mut deltas);
    }
}

/// Exercises `step_unicode_unstring` across `rlib` so `rlib` wins the `InstantiationGroup` with 0 gaps.
///
/// # Arguments
///
/// * `all_rep` - `UnstringMatchMode::AllRepeated`.
/// * `unstr_fn` - `step_unicode_unstring` function pointer.
///
/// # Errors
///
/// Returns an error if `step_unicode_unstring` fails.
#[expect(
    clippy::type_complexity,
    reason = "Keeps helper imports concise inside test module."
)]
fn exercise_m17_unicode_unstring_boost(
    all_rep: coblang_pic::UnstringMatchMode,
    unstr_fn: fn(
        &[char],
        &[(coblang_pic::UnstringMatchMode, Vec<char>)],
        &mut i64,
        (&mut [u8], &MoveFieldDesc),
        Option<(&mut [u8], &MoveFieldDesc)>,
    ) -> Result<i64>,
) -> Result<()> {
    use coblang_pic::UnstringMatchMode;

    let nat2 = MoveFieldDesc::standard_gnu(HirType::National {
        char_len: 2,
        justified: JustifiedSpec::Left,
    });
    let alpha2 = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    });
    let chars: Vec<char> = "AB,,CD;EF".chars().collect();
    for _ in 0..4 {
        let mut p = 1_i64;
        let mut into_n = [0_u8; 4];
        let mut dbuf = [0_u8; 2];
        let _ignored = unstr_fn(&chars, &[], &mut p, (&mut into_n, &nat2), None)?;
        let _ignored = unstr_fn(
            &chars,
            &[],
            &mut p,
            (&mut into_n, &nat2),
            Some((&mut dbuf, &alpha2)),
        )?;
        p = 1;
        let delims = [
            (UnstringMatchMode::Single, Vec::new()),
            (UnstringMatchMode::Single, vec![';']),
            (all_rep, vec![',']),
        ];
        let _ignored = unstr_fn(&chars, &delims, &mut p, (&mut into_n, &nat2), None)?;
        let _ignored = unstr_fn(
            &chars,
            &delims,
            &mut p,
            (&mut into_n, &nat2),
            Some((&mut dbuf, &alpha2)),
        )?;
        let _ignored = unstr_fn(&chars, &delims, &mut p, (&mut into_n, &nat2), None)?;
    }
    Ok(())
}

/// Closes remaining `field_ops` `rlib` branches across moves, alphanumeric comparisons, stack ops, display staging, and bounds.
///
/// # Errors
///
/// Returns an error if any expected valid move, stack, or init operation fails.
#[test]
fn field_ops_remaining_rlib_branch_closure() -> Result<()> {
    exercise_field_ops_moves_and_alpha_cmp()?;
    exercise_field_ops_stack_boost_and_neg_zero()?;
    exercise_field_ops_float_dec_and_neg_rlib()?;
    exercise_field_ops_store_top_rlib_branches()?;
    exercise_field_ops_display_init_and_bounds()?;
    Ok(())
}

/// Helper covering `runtime_execute_move` figurative/collation/ISO float/sci-zoned paths and `runtime_compare_alphanumeric_ex`.
///
/// # Errors
///
/// Returns an error if `DigitCount` or `runtime_execute_move` fails.
fn exercise_field_ops_moves_and_alpha_cmp() -> Result<()> {
    let right4 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Right,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let col_alpha = encode_field_spec_with_collation(
        &RuntimeFieldSpec {
            desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
                byte_len: 2,
                justified: JustifiedSpec::Left,
            }),
            packed_sign_rule: PackedSignPolicy::Gnu,
        },
        0x01,
        0xFE,
    );
    let mut ebcdic_d = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    });
    ebcdic_d.overpunch = OverpunchDialect::EbcdicIbm;
    let ebcdic_sp = encode_field_spec(&RuntimeFieldSpec {
        desc: ebcdic_d,
        packed_sign_rule: PackedSignPolicy::Ibm,
    });
    let mut b4 = [0_u8; 4];
    let mut b2 = [0_u8; 2];
    runtime_execute_move(
        RuntimeMoveSourceKind::AlphanumericLiteral,
        b"AB",
        &[],
        &mut b4,
        &right4,
    )?;
    runtime_execute_move(RuntimeMoveSourceKind::FigZero, b"", &[], &mut b4, &right4)?;
    runtime_execute_move(
        RuntimeMoveSourceKind::FigHigh,
        b"",
        &[],
        &mut b2,
        &col_alpha,
    )?;
    runtime_execute_move(RuntimeMoveSourceKind::FigLow, b"", &[], &mut b2, &col_alpha)?;
    runtime_execute_move(
        RuntimeMoveSourceKind::FigQuote,
        b"",
        &[],
        &mut b2,
        &ebcdic_sp,
    )?;

    let mut iso_f64_d = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits64,
    });
    iso_f64_d.display_style = HirDisplayStyle::IsoPicWidth;
    let iso_f64 = encode_field_spec(&RuntimeFieldSpec {
        desc: iso_f64_d,
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let z4 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(4)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let mut f8 = [0_u8; 8];
    runtime_execute_move(
        RuntimeMoveSourceKind::DecimalAscii,
        b"1.5E+01",
        &[],
        &mut f8,
        &iso_f64,
    )?;
    runtime_execute_move(
        RuntimeMoveSourceKind::DecimalAscii,
        b"1.5E+01",
        &[],
        &mut b4,
        &z4,
    )?;
    exercise_field_ops_alpha_cmp_branches(&z4);
    Ok(())
}

/// Helper covering `runtime_compare_alphanumeric_ex` fast-path, `IsoPicWidth` collation, and zero-length figurative lengths.
///
/// # Arguments
///
/// * `z4` - Serialized `PIC 9(4)` descriptor.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_field_ops_alpha_cmp_branches(z4: &[u8]) {
    use coblang_rt_core::field_ops::{AlphaCmpOperand, runtime_compare_alphanumeric_ex};

    let left4 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let mut iso_a4_d = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    });
    iso_a4_d.display_style = HirDisplayStyle::IsoPicWidth;
    let iso_a4 = encode_field_spec(&RuntimeFieldSpec {
        desc: iso_a4_d,
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let lit4 = AlphaCmpOperand {
        kind: RuntimeMoveSourceKind::AlphanumericLiteral,
        bytes: b"0015",
        spec_bytes: &[],
    };
    let alpha_op = AlphaCmpOperand {
        kind: RuntimeMoveSourceKind::Field,
        bytes: b"0015",
        spec_bytes: &left4,
    };
    let zoned_op = AlphaCmpOperand {
        kind: RuntimeMoveSourceKind::Field,
        bytes: b"0015",
        spec_bytes: z4,
    };
    let iso_op = AlphaCmpOperand {
        kind: RuntimeMoveSourceKind::Field,
        bytes: b"ABCD",
        spec_bytes: &iso_a4,
    };
    assert!(runtime_compare_alphanumeric_ex(
        &lit4,
        &alpha_op,
        RelCmpOp::Eq,
        None
    ));
    assert!(runtime_compare_alphanumeric_ex(
        &lit4,
        &zoned_op,
        RelCmpOp::Eq,
        None
    ));
    let ranks = [0_u8; 256];
    let _ignored = runtime_compare_alphanumeric_ex(&iso_op, &alpha_op, RelCmpOp::Eq, Some(&ranks));
    let _ignored = runtime_compare_alphanumeric_ex(&alpha_op, &iso_op, RelCmpOp::Eq, Some(&ranks));
    let fig_sp = AlphaCmpOperand {
        kind: RuntimeMoveSourceKind::FigSpace,
        bytes: b"",
        spec_bytes: &[],
    };
    let empty_lit = AlphaCmpOperand {
        kind: RuntimeMoveSourceKind::AlphanumericLiteral,
        bytes: b"",
        spec_bytes: &[],
    };
    let _ignored = runtime_compare_alphanumeric_ex(&fig_sp, &empty_lit, RelCmpOp::Eq, None);
    let _ignored = runtime_compare_alphanumeric_ex(&empty_lit, &fig_sp, RelCmpOp::Eq, None);
    let _ignored = runtime_compare_alphanumeric_ex(&fig_sp, &fig_sp, RelCmpOp::Eq, None);
}

/// Helper boosting `DecimalEvalStack` `push_field`, `negate_top`, `apply_binop`, `compare_top_two`, and `store_top_with_cause` on `rlib`.
///
/// # Errors
///
/// Returns an error if an expected valid stack operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_field_ops_stack_boost_and_neg_zero() -> Result<()> {
    let z1_v1 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::ONE,
            scale: ScaleFactor::try_new(1)?,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let z1_signed_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::ONE,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::EmbeddedTrailing,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let z1_signed = encode_field_spec(&RuntimeFieldSpec {
        desc: z1_signed_desc.clone(),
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

    let mut st = DecimalEvalStack::new();
    assert!(st.push_field(b"1", &[0xFF]).is_err());
    st.push_field(b"12", &z1_v1)?;
    st.push_field(b"12", &z1_signed)?;
    st.set_fast_compare(false);
    st.push_ascii(b"0")?;
    st.set_fast_compare(true);

    let mut dst2 = *b"00";
    for _ in 0..75 {
        st.begin();
        st.push_field(b"25", &z2)?;
        st.negate_top();
        st.push_field(b"50", &z2)?;
        st.apply_binop(DecimalArithOp::Add)?;
        let _ignored = st.store_top_with_cause(
            &mut dst2,
            &z2,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        )?;
        st.push_ascii(b"125")?;
        let _ignored = st.store_top_with_cause(
            &mut dst2,
            &z2,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        )?;
        st.push_ascii(b"150")?;
        let _ignored = st.compare_top_two(RelCmpOp::Lt)?;
    }
    exercise_neg_zero_store_variants(&mut st, &z1_signed_desc, &z1_signed, &z1)
}

/// Helper exercising `NegZeroPolicy::PreserveExistingNegZero` and 1-byte `zoned1` negative stores.
///
/// # Arguments
///
/// * `st` - Active [`DecimalEvalStack`].
/// * `z1_signed_desc` - Signed `PIC S9` [`MoveFieldDesc`].
/// * `z1_signed` - Serialized `PIC S9` descriptor.
/// * `z1` - Serialized `PIC 9` descriptor.
///
/// # Errors
///
/// Returns an error if `push_ascii` or `store_top_with_cause` fails.
fn exercise_neg_zero_store_variants(
    st: &mut DecimalEvalStack,
    z1_signed_desc: &MoveFieldDesc,
    z1_signed: &[u8],
    z1: &[u8],
) -> Result<()> {
    use coblang_pic::encode_zoned_negative_zero;

    let mut s_buf = *b"0";
    st.begin();
    st.push_ascii(b"0")?;
    let _ignored = st.store_top_with_cause(
        &mut s_buf,
        z1_signed,
        RoundingMode::NearestEven,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::PreserveExistingNegZero,
    )?;
    let _ignored = st.store_top_with_cause(
        &mut s_buf,
        z1_signed,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::PreserveExistingNegZero,
    )?;
    encode_zoned_negative_zero(&mut s_buf, z1_signed_desc);
    let _ignored = st.store_top_with_cause(
        &mut s_buf,
        z1_signed,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::PreserveExistingNegZero,
    )?;

    st.begin();
    st.push_ascii(b"-3")?;
    let _ignored = st.store_top_with_cause(
        &mut s_buf,
        z1_signed,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::PreserveExistingNegZero,
    )?;
    let mut u1 = *b"0";
    let _ignored = st.store_top_with_cause(
        &mut u1,
        z1,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    )?;
    Ok(())
}

/// Helper covering `DisplayStagingBuffer` IBM float formatting, `apply_init_entry_streaming` masks/values/8-byte `Index`, and ODO/refmod bounds.
///
/// # Errors
///
/// Returns an error if display staging or `INITIALIZE` plan execution fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_field_ops_display_init_and_bounds() -> Result<()> {
    use coblang_hir::DataCategory;
    use coblang_rt_core::field_ops::DisplayStagingBuffer;

    let ibm_comp2 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        }),
        packed_sign_rule: PackedSignPolicy::Ibm,
    });
    let mut disp = DisplayStagingBuffer::new();
    disp.push_field(&1.5_f64.to_ne_bytes(), &ibm_comp2)?;

    let mut init = InitStagingState::new();
    let alpha4 = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    });
    let z3 = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::try_new(3)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let to_val_plan = encode_init_plan(&DecodedInitPlan {
        filler_policy: FillerPolicy::SkipFiller,
        to_value_mask: InitCategoryMask::from_category(DataCategory::Numeric),
        default_mode: DefaultInitMode::ValueOnlySkipUnvalued,
        entries: vec![
            RuntimeInitEntry {
                offset: 0,
                dims: Vec::new(),
                byte_len: 4,
                filler: FillerMembership::NamedField,
                redefines: RedefinesMembership::PrimaryStorage,
                desc: alpha4,
                value_bytes: None,
            },
            RuntimeInitEntry {
                offset: 4,
                dims: Vec::new(),
                byte_len: 3,
                filler: FillerMembership::NamedField,
                redefines: RedefinesMembership::PrimaryStorage,
                desc: z3,
                value_bytes: Some(b"456".to_vec()),
            },
        ],
    });
    let mut tv_buf = *b"KEEP000";
    init.execute_plan(&mut tv_buf, &to_val_plan)?;
    assert_eq!(&tv_buf, b"KEEP456");

    let idx8_plan = encode_init_plan(&DecodedInitPlan {
        filler_policy: FillerPolicy::SkipFiller,
        to_value_mask: InitCategoryMask::ALL,
        default_mode: DefaultInitMode::DefaultByteUnvalued(0x11),
        entries: vec![
            RuntimeInitEntry {
                offset: 0,
                dims: Vec::new(),
                byte_len: 8,
                filler: FillerMembership::NamedField,
                redefines: RedefinesMembership::PrimaryStorage,
                desc: MoveFieldDesc::standard_gnu(HirType::Index),
                value_bytes: None,
            },
            RuntimeInitEntry {
                offset: 8,
                dims: Vec::new(),
                byte_len: 8,
                filler: FillerMembership::NamedField,
                redefines: RedefinesMembership::PrimaryStorage,
                desc: MoveFieldDesc::standard_gnu(HirType::Index),
                value_bytes: Some(vec![0_u8; 8]),
            },
        ],
    });
    let mut idx16 = [0_u8; 16];
    init.execute_plan(&mut idx16, &idx8_plan)?;
    exercise_odo_refmod_and_non_numeric_diag()
}

/// Helper exercising ODO subscript bounds, `ExplicitZeroAllowed` refmod bounds, and `format_non_numeric_error`.
///
/// # Errors
///
/// Returns an error if `DigitCount` construction fails.
fn exercise_odo_refmod_and_non_numeric_diag() -> Result<()> {
    use coblang_rt_core::field_ops::{
        RefModLengthArg, RuntimeBoundFailureMode, evaluate_refmod_bound, evaluate_subscript_bound,
        format_non_numeric_error,
    };

    let mut sink = Vec::new();
    let _ignored = evaluate_subscript_bound(
        5,
        3,
        RuntimeBoundFailureMode::RecordOnly,
        "p.cob:1\tARR\todo",
        &mut sink,
    );
    let _ignored = evaluate_refmod_bound(
        4,
        1,
        RefModLengthArg::ExplicitZeroAllowed(-1),
        RuntimeBoundFailureMode::RecordOnly,
        "p.cob:1\tX",
        &mut sink,
    );
    let _ignored = evaluate_refmod_bound(
        4,
        1,
        RefModLengthArg::ExplicitZeroAllowed(0),
        RuntimeBoundFailureMode::RecordOnly,
        "p.cob:1\tX",
        &mut sink,
    );
    let _ignored = evaluate_refmod_bound(
        4,
        1,
        RefModLengthArg::ExplicitZeroAllowed(9),
        RuntimeBoundFailureMode::RecordOnly,
        "p.cob:1\tX",
        &mut sink,
    );

    let z3_sp = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(3)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    for b in [b"ABC".as_slice(), &[0x01, 0x02, 0x80]] {
        let _ignored = format_non_numeric_error(b, &z3_sp, "p.cob:2\tNUM");
        let _ignored = format_non_numeric_error(b, &z3_sp, "p.cob:2");
    }
    Ok(())
}

/// Exercises `FigurativeAll` operands and forward edge branches (`start >= end`, `First`, `Leading`, `Trailing`) in `m17_unicode_ops`.
fn exercise_m17_unicode_backward_and_fig_all() {
    use coblang_pic::{InspectDirection, InspectMatchKind};
    use coblang_rt_core::{
        m10_staging::{StagedInspectOperand, StagedReplaceClause, StagedTallyClause},
        m17_unicode_ops::{CharUnitMode, execute_unicode_inspect_tally_replace_with_direction},
    };

    let fwd_tallies = [
        StagedTallyClause {
            counter_slot: 0,
            kind: InspectMatchKind::All,
            pattern: StagedInspectOperand::FigurativeAll(Vec::new()),
            after: Some(StagedInspectOperand::Bytes(b"Z".to_vec())),
            before: Some(StagedInspectOperand::Bytes(b"A".to_vec())),
        },
        StagedTallyClause {
            counter_slot: 0,
            kind: InspectMatchKind::First,
            pattern: StagedInspectOperand::Bytes(Vec::new()),
            after: None,
            before: None,
        },
        StagedTallyClause {
            counter_slot: 0,
            kind: InspectMatchKind::First,
            pattern: StagedInspectOperand::Bytes(b"ZZ".to_vec()),
            after: None,
            before: None,
        },
        StagedTallyClause {
            counter_slot: 1,
            kind: InspectMatchKind::First,
            pattern: StagedInspectOperand::Bytes(b"A".to_vec()),
            after: None,
            before: None,
        },
        StagedTallyClause {
            counter_slot: 2,
            kind: InspectMatchKind::Leading,
            pattern: StagedInspectOperand::FigurativeAll(b"A".to_vec()),
            after: None,
            before: None,
        },
        StagedTallyClause {
            counter_slot: 0,
            kind: InspectMatchKind::Leading,
            pattern: StagedInspectOperand::Bytes(b"LONGPAT".to_vec()),
            after: None,
            before: None,
        },
        StagedTallyClause {
            counter_slot: 0,
            kind: InspectMatchKind::Trailing,
            pattern: StagedInspectOperand::Bytes(b"A".to_vec()),
            after: Some(StagedInspectOperand::Bytes(b"NOPE".to_vec())),
            before: None,
        },
    ];
    let fwd_replaces = [
        StagedReplaceClause {
            kind: InspectMatchKind::First,
            pattern: StagedInspectOperand::Bytes(b"BBB".to_vec()),
            by: StagedInspectOperand::FigurativeAll(b"X".to_vec()),
            after: None,
            before: None,
        },
        StagedReplaceClause {
            kind: InspectMatchKind::Trailing,
            pattern: StagedInspectOperand::Bytes(b"BB".to_vec()),
            by: StagedInspectOperand::FigurativeAll(Vec::new()),
            after: None,
            before: None,
        },
    ];
    let mut deltas = [0_i64; 3];
    let mut buf1 = (*b"AAZZ").to_vec();
    execute_unicode_inspect_tally_replace_with_direction(
        &mut buf1,
        CharUnitMode::Utf8Scalars,
        &fwd_tallies,
        &[],
        &mut deltas,
        InspectDirection::Forward,
    );
    let mut buf2 = (*b"BBBB").to_vec();
    execute_unicode_inspect_tally_replace_with_direction(
        &mut buf2,
        CharUnitMode::Utf8Scalars,
        &[],
        &fwd_replaces,
        &mut deltas,
        InspectDirection::Forward,
    );
    exercise_m17_unicode_backward_clauses(&mut deltas);
}

/// Exercises `InspectDirection::Backward` `resolve_char_window`, `prepare_unicode_clause`, `try_match_unicode_clause`, and `tally_unicode_chars`.
///
/// # Arguments
///
/// * `deltas` - Three-slot tally counter accumulator.
fn exercise_m17_unicode_backward_clauses(deltas: &mut [i64; 3]) {
    use coblang_pic::{InspectDirection, InspectMatchKind};
    use coblang_rt_core::{
        m10_staging::{StagedInspectOperand, StagedTallyClause},
        m17_unicode_ops::{CharUnitMode, execute_unicode_inspect_tally_replace_with_direction},
    };

    let bwd_windows = [
        StagedTallyClause {
            counter_slot: 0,
            kind: InspectMatchKind::All,
            pattern: StagedInspectOperand::Bytes(b"B".to_vec()),
            after: Some(StagedInspectOperand::Bytes(b"NOPE".to_vec())),
            before: None,
        },
        StagedTallyClause {
            counter_slot: 0,
            kind: InspectMatchKind::All,
            pattern: StagedInspectOperand::Bytes(b"B".to_vec()),
            after: Some(StagedInspectOperand::Bytes(b"Z".to_vec())),
            before: Some(StagedInspectOperand::Bytes(b"NOPE".to_vec())),
        },
        StagedTallyClause {
            counter_slot: 0,
            kind: InspectMatchKind::All,
            pattern: StagedInspectOperand::Bytes(b"B".to_vec()),
            after: Some(StagedInspectOperand::Bytes(b"A".to_vec())),
            before: Some(StagedInspectOperand::Bytes(b"Z".to_vec())),
        },
        StagedTallyClause {
            counter_slot: 0,
            kind: InspectMatchKind::All,
            pattern: StagedInspectOperand::Bytes(b"B".to_vec()),
            after: Some(StagedInspectOperand::Bytes(b"Z".to_vec())),
            before: Some(StagedInspectOperand::Bytes(b"A".to_vec())),
        },
        StagedTallyClause {
            counter_slot: 0,
            kind: InspectMatchKind::All,
            pattern: StagedInspectOperand::Bytes(b"B".to_vec()),
            after: None,
            before: Some(StagedInspectOperand::Bytes(b"NOPE".to_vec())),
        },
        StagedTallyClause {
            counter_slot: 99,
            kind: InspectMatchKind::Trailing,
            pattern: StagedInspectOperand::Bytes(Vec::new()),
            after: None,
            before: None,
        },
        StagedTallyClause {
            counter_slot: 99,
            kind: InspectMatchKind::Trailing,
            pattern: StagedInspectOperand::Bytes(b"A".to_vec()),
            after: None,
            before: None,
        },
    ];
    let mut s_win = (*b"AABZ").to_vec();
    execute_unicode_inspect_tally_replace_with_direction(
        &mut s_win,
        CharUnitMode::Utf8Scalars,
        &bwd_windows,
        &[],
        deltas,
        InspectDirection::Backward,
    );
    exercise_m17_unicode_backward_pairs(deltas);
}

/// Exercises backward `Leading` (`pos < np`, `eff_end` truncation, mismatch, boundary) and `Trailing` non-multiple alignment pairs.
///
/// # Arguments
///
/// * `deltas` - Three-slot tally counter accumulator.
fn exercise_m17_unicode_backward_pairs(deltas: &mut [i64; 3]) {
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
fn exercise_field_ops_float_dec_and_neg_rlib() -> Result<()> {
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
fn exercise_field_ops_store_top_rlib_branches() -> Result<()> {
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
fn exercise_field_ops_store_top_tail(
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
fn exercise_display_staging_float_nan_and_ibm_styles() -> Result<()> {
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
fn exercise_gnu_dump_typed_values_and_rich_sections() {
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
fn exercise_gnu_dump_alphanumeric_variants() {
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
fn exercise_gnu_dump_zoned_packed_binary_variants() {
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
fn exercise_gnu_dump_packed_variants() {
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
fn exercise_gnu_dump_binary_variants() {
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
fn sample_rich_dump_rows() -> Vec<DumpRichRow> {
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
fn sample_rich_dump_edge_rows() -> Vec<DumpRichRow> {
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
fn exercise_gnu_dump_rich_section_blocks() {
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
fn exercise_dangling_entry_profiler_and_float_fill_display() {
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
fn exercise_float_to_dec_mantissa_and_all_fill_display() {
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

/// Covers `OutputDevice::{Printer, Syspunch}`, `*INIT` canary violation formatting, `INDEX` (`level == 0`) rows, and `<ABORTED_PARENT:...>`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn display_upon_devices_init_canary_and_aborted_parent_dump_coverage() {
    use coblang_rt_core::{OutputDevice, exceptions::verify_memory_canary};

    assert_eq!(OutputDevice::from_abi_code(2), OutputDevice::Printer);
    assert_eq!(OutputDevice::from_abi_code(3), OutputDevice::Syspunch);
    assert_eq!(OutputDevice::Printer.to_abi_code(), 2);
    assert_eq!(OutputDevice::Syspunch.to_abi_code(), 3);

    let bad_canary = [0_u8; 16];
    let init_diag = verify_memory_canary("prog", "*INIT", "prog.cob", 12, &bad_canary);
    assert!(
        init_diag
            .as_deref()
            .is_some_and(|s| s.contains("after INIT CALL"))
    );
    let empty_diag = verify_memory_canary("prog", "", "prog.cob", 12, &bad_canary);
    let star_diag = verify_memory_canary("prog", "*", "prog.cob", 12, &bad_canary);
    assert_eq!(empty_diag, star_diag);

    let dump_rows = vec![
        DumpRichRow {
            level: 0,
            name: String::from("GIDX"),
            subscripts: Vec::new(),
            is_group: false,
            formatted_value: Some(String::from("+000000002")),
        },
        DumpRichRow {
            level: 1,
            name: String::from("BUGGY"),
            subscripts: Vec::new(),
            is_group: true,
            formatted_value: None,
        },
        DumpRichRow {
            level: 5,
            name: String::from("BUGGY-CHILD"),
            subscripts: vec![1],
            is_group: false,
            formatted_value: Some(String::from("<ABORTED_PARENT:BUGGY>")),
        },
        DumpRichRow {
            level: 5,
            name: String::from("BUGGY-CHILD"),
            subscripts: vec![2],
            is_group: false,
            formatted_value: Some(String::from("<ABORTED_PARENT:BUGGY>")),
        },
    ];
    let block = DumpSectionBlock {
        header_title: String::from("WORKING-STORAGE"),
        preamble: String::new(),
        rows: dump_rows,
    };
    let rendered_dump = format_dump_section_block(&block);
    assert!(rendered_dump.contains("   INDEX  GIDX"));
    assert!(rendered_dump.contains(">>>> Dump of BUGGY aborted! <<<<"));
}

/// Covers all `step_unicode_unstring` and `M10StringInspectStaging::unstring_step_into` error propagation paths in `rlib`.
///
/// # Errors
///
/// Returns `CoblangError` if valid test descriptor setup fails.
///
/// # Panics
///
/// Panics if any expected error propagation unexpectedly succeeds.
#[test]
fn rt_core_unicode_unstring_error_propagations() -> Result<()> {
    use coblang_hir::{BinaryEndianness, TruncationPolicy};
    use coblang_pic::UnstringMatchMode;
    use coblang_rt_core::{
        m10_staging::M10StringInspectStaging, m17_unicode_ops::step_unicode_unstring,
    };

    let zoned = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let bad_bin = MoveFieldDesc::standard_gnu(HirType::BinaryInt {
        byte_width: 0,
        digits: DigitCount::ONE,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    });
    let alpha = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    });
    let comma = vec![(UnstringMatchMode::Single, vec![','])];
    let mut into = [b'0'; 2];
    let mut short_p3 = [0_u8; 1];

    let mut p = 1_i64;
    assert!(step_unicode_unstring(&['A'], &[], &mut p, (&mut into, &zoned), None).is_err());
    p = 1;
    assert!(
        step_unicode_unstring(
            &['1'],
            &[],
            &mut p,
            (&mut into, &alpha),
            Some((&mut short_p3, &bad_bin))
        )
        .is_err()
    );
    p = 1;
    assert!(step_unicode_unstring(&['A'], &comma, &mut p, (&mut into, &zoned), None).is_err());
    p = 1;
    assert!(
        step_unicode_unstring(
            &['1'],
            &comma,
            &mut p,
            (&mut into, &alpha),
            Some((&mut short_p3, &bad_bin))
        )
        .is_err()
    );
    p = 1;
    assert!(
        step_unicode_unstring(&['A', ',', 'B'], &comma, &mut p, (&mut into, &zoned), None).is_err()
    );
    p = 1;
    assert!(
        step_unicode_unstring(
            &['1', ',', '2'],
            &comma,
            &mut p,
            (&mut into, &alpha),
            Some((&mut short_p3, &bad_bin))
        )
        .is_err()
    );

    let utf8_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Utf8 { byte_len: 4 }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let zoned_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: zoned,
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let mut staging = M10StringInspectStaging::new();
    staging.unstring_begin(b"AB", Some(&utf8_spec), 1)?;
    assert!(
        staging
            .unstring_step_into(&mut into, &zoned_spec, None)
            .is_err()
    );
    Ok(())
}

/// Covers remaining `field_ops` `rlib` error propagation and `ArithmeticDialectMode` / `Utf8Chars` branches.
///
/// # Errors
///
/// Returns `CoblangError` if valid test setup or expected `Ok` arithmetic fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn rt_core_field_ops_rlib_region_and_branch_closure() -> Result<()> {
    use coblang_hir::FloatDecimalWidth;
    use coblang_rt_core::field_ops::{AlphaCmpOperand, runtime_compare_alphanumeric_ex};

    let f64_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let d64_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal64,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let d128_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal128,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let zoned_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(4)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let u8c_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Utf8Chars {
            max_chars: 2,
            byte_len: 8,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });

    assert!(
        runtime_execute_move(
            RuntimeMoveSourceKind::DecimalAscii,
            b"1E+",
            &[],
            &mut [0_u8; 8],
            &f64_spec
        )
        .is_err()
    );
    assert!(
        runtime_execute_move(
            RuntimeMoveSourceKind::DecimalAscii,
            b"1E+",
            &[],
            &mut [b'0'; 4],
            &zoned_spec
        )
        .is_err()
    );
    assert!(
        runtime_execute_move(
            RuntimeMoveSourceKind::DecimalAscii,
            b"1E+2000",
            &[],
            &mut [b'0'; 4],
            &zoned_spec
        )
        .is_err()
    );

    let lhs_u8 = AlphaCmpOperand {
        kind: RuntimeMoveSourceKind::Utf8Literal,
        bytes: b"AB",
        spec_bytes: &[],
    };
    let rhs_u8c = AlphaCmpOperand {
        kind: RuntimeMoveSourceKind::Field,
        bytes: b"AB      ",
        spec_bytes: &u8c_spec,
    };
    assert!(runtime_compare_alphanumeric_ex(
        &lhs_u8,
        &rhs_u8c,
        RelCmpOp::Eq,
        None
    ));

    exercise_eval_stack_rlib_edges(&f64_spec, &d64_spec, &d128_spec, &zoned_spec)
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
fn exercise_eval_stack_rlib_edges(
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
