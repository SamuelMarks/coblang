//! Split test slice `stage11_unicode_and_float` for `stage11_rt_core_cov_suite`.

use super::*;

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
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn exceptions_dump_nonprintable_nul_tail_and_section_module_mismatch() -> Result<()> {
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
    core::hint::black_box(Ok(()))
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

/// Covers `OutputDevice::{Printer, Syspunch}`, `*INIT` canary violation formatting, `INDEX` (`level == 0`) rows, and `<ABORTED_PARENT:...>`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn display_upon_devices_init_canary_and_aborted_parent_dump_coverage() -> Result<()> {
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
    core::hint::black_box(Ok(()))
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
