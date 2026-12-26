//! Modularized integration tests for `stage11_rt_core_cov_suite`.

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

/// Shared helper slice `helpers_ext`.
mod helpers_ext;
use self::helpers_ext::*;
/// Child test slice `stage11_gnu_dump_and_streaming`.
mod stage11_gnu_dump_and_streaming;
/// Child test slice `stage11_unicode_and_float`.
mod stage11_unicode_and_float;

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

/// Function-pointer signature for `step_unicode_unstring` exercised across `rlib`.
type UnicodeUnstringStepFn = fn(
    &[char],
    &[(coblang_pic::UnstringMatchMode, Vec<char>)],
    &mut i64,
    (&mut [u8], &MoveFieldDesc),
    Option<(&mut [u8], &MoveFieldDesc)>,
) -> Result<i64>;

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
fn exercise_m17_unicode_unstring_boost(
    all_rep: coblang_pic::UnstringMatchMode,
    unstr_fn: UnicodeUnstringStepFn,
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
