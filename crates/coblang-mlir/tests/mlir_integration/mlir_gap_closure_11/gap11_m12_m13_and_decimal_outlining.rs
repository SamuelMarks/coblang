//! Split test slice `gap11_m12_m13_and_decimal_outlining` for `mlir_gap_closure_11`.

use super::*;

/// Covers `ops.rs` symbol names, C-alias float `BY VALUE` parameters in `lower_to_llvm.rs`,
/// and `RestoreCategory(DataCategory::Numeric)` in `storage_init.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn gap11_ops_c_float_alias_and_storage_init() -> Result<()> {
    assert_eq!(
        RtDispatchTarget::StrSetDstSpec.symbol_name(),
        "coblang_rt_str_set_dst_spec"
    );
    assert_eq!(
        RtDispatchTarget::M20DecPushNumval.symbol_name(),
        "coblang_rt_m20_dec_push_numval"
    );

    let cob_src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. c-flt-alias.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-ALPHA PIC X(4) VALUE "ABCD".
LINKAGE SECTION.
01 LK-F32 COMP-1.
01 LK-F64 COMP-2.
PROCEDURE DIVISION USING BY VALUE LK-F32 LK-F64.
    CALL "ext_by_val_alpha" USING BY VALUE WS-ALPHA.
    GOBACK.
END PROGRAM c-flt-alias.
"#;
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let llvm_ir = compile_and_lower_llvm("c_flt_alias.cob", cob_src, &dcfg)?;
    assert!(llvm_ir.contains("c_flt_alias"));

    let mut sm = SourceMap::new();
    let fid = sm.add_file(
        String::from("init_cat.cob"),
        String::from("IDENTIFICATION DIVISION.\nPROGRAM-ID. \"   \".\n"),
    )?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("M14M20")?;

    let a8 = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let i32_ty = HirType::BinaryInt {
        byte_width: 4,
        digits: DigitCount::try_new(9)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let items = vec![
        mk_item(0, Some(psym), 0, 8, a8.clone(), sp),
        mk_item(1, Some(psym), 8, 4, i32_ty, sp),
    ];
    let a8_pl = mk_pl(0, 0, a8, sp);
    let base_prog = mk_prog(psym, HirProgramFormatting::default(), items, sp);
    let _ignored = build_serialized_init_plan(
        &a8_pl,
        HirInitFiller::IncludeFiller,
        HirInitValueMode::RestoreCategory(DataCategory::Numeric),
        &base_prog,
        &interner,
    )?;
    Ok(())
}

/// Covers `lower_m11.rs` alphanumeric `ByValue` calls, `lower_m14.rs` dialect file profiles,
/// and `lower_m20.rs` intrinsic decimal arms.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn gap11_m14_profiles_and_m20_intrinsic_decimal_arms() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(
        String::from("m14m20.cob"),
        String::from("IDENTIFICATION DIVISION.\nPROGRAM-ID. \"   \".\n"),
    )?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("M14M20")?;

    let a8 = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let i32_ty = HirType::BinaryInt {
        byte_width: 4,
        digits: DigitCount::try_new(9)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let items = vec![
        mk_item(0, Some(psym), 0, 8, a8.clone(), sp),
        mk_item(1, Some(psym), 8, 4, i32_ty.clone(), sp),
    ];
    let a8_pl = mk_pl(0, 0, a8, sp);
    let i32_pl = mk_pl(1, 8, i32_ty, sp);
    let entry_stmts = build_gap11_m14_m20_entry_stmts(psym, &a8_pl, &i32_pl, sp);

    for (fmt, coll, ovr) in [
        (
            HirProgramFormatting::default(),
            Some(usize::MAX - 1),
            HirFileFormatOverride::GcIsam,
        ),
        (
            HirProgramFormatting {
                sign_convention: HirSignConvention::MicroFocus,
                ..HirProgramFormatting::default()
            },
            None,
            HirFileFormatOverride::DefaultDialect,
        ),
        (
            HirProgramFormatting {
                display_style: HirDisplayStyle::IsoPicWidth,
                ..HirProgramFormatting::default()
            },
            None,
            HirFileFormatOverride::DefaultDialect,
        ),
    ] {
        let mut p = mk_prog(psym, fmt, items.clone(), sp);
        p.files.push(mk_file_connector(0, psym, coll, ovr, sp));
        p.entry_statements.clone_from(&entry_stmts);
        let hir_mod = ResolvedHirModule(HirModule {
            programs: vec![p],
            ..HirModule::default()
        });
        let ctx = CobolMlirContext::new();
        let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    }
    Ok(())
}

/// Covers `lower_from_hir.rs` symbol aliases, C-ABI parameter marshaling, `-fdump`, and debug prologues.
///
/// Exercises reserved C aliases (`AltEntry`/`UDF`), `fallthrough_limit_pid`, C-ABI float/zoned params,
/// `ANY LENGTH` place loads, `-fdump` `BASED` & missing items, `IF` refmod span filter, and `WithDebuggingMode`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn gap11_lower_from_hir_symbols_c_abi_dump_and_debug() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid1 = sm.add_file(String::from("main1.cob"), String::from("ID DIVISION.\n"))?;
    let fid2 = sm.add_file(String::from("copy2.cpy"), String::from("ID DIVISION.\n"))?;
    let sp1 = mk_span(fid1);
    let sp2 = mk_span(fid2);
    let mut interner = SymbolInterner::new();
    let p_sym = interner.intern("GAP11P")?;
    let exit_sym = interner.intern("exit")?;
    let free_sym = interner.intern("free")?;
    let one_sym = interner.intern("1")?;
    let a4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };

    let items = build_c_abi_and_dump_items(p_sym, sp1)?;
    let mut prog = mk_prog(p_sym, HirProgramFormatting::default(), items, sp1);
    prog.fallthrough_limit_pid = Some(ProcedureId::new(1));
    prog.using_params = build_c_abi_using_params(sp1);
    prog.entry_statements = build_c_abi_entry_stmts(one_sym, &a4, sp1, sp2);
    prog.procedures = build_c_abi_procedures(p_sym, exit_sym, sp1);

    let mut udf_free = mk_prog(free_sym, HirProgramFormatting::default(), Vec::new(), sp1);
    udf_free.id = ProgramUnitId::new(1);

    let hir_mod = ResolvedHirModule(HirModule {
        programs: vec![prog.clone()],
        functions: vec![HirFunction {
            name: free_sym,
            external_name: free_sym,
            body: udf_free,
        }],
        m13_units: vec![HirM13UnitSpec {
            unit_id: ProgramUnitId::new(0),
            debugging_mode: HirDebugCompileMode::WithDebuggingMode,
            debug_item: None,
            ec_declaratives: Vec::new(),
            file_debug_hooks: Vec::new(),
        }],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;

    let mut bad_dump_prog = prog;
    bad_dump_prog.entry_statements = vec![mk_dbg(
        "__M13_RT__:DUMP:VAR:1:1:0",
        "BAD-V",
        HirDebugContents::PlaceValue(mk_pl(999, 0, a4, sp1)),
        sp1,
    )];
    let bad_mod = ResolvedHirModule(HirModule {
        programs: vec![bad_dump_prog],
        ..HirModule::default()
    });
    assert!(lower_hir_to_cobol_mlir(&ctx, &bad_mod, &sm, &interner).is_err());
    Ok(())
}

/// Covers `lower_from_hir.rs` arithmetic, ODO, `INITIALIZE`, and `DISPLAY` lowering edges.
///
/// Exercises ODO `Hierarchy(1)` child scan, 1-arg `TRIM`, OS/VS div without EC, `PackedDecimal` `has_se`,
/// `OoSelf` span/display, `NUMVAL` decimal, `muli`/scaled `i64` eval, subscripted `table_init_values`,
/// `GnuHardwareWidth` `LengthOf` display, `Cancel`, and `NO_FAST_COMPARE`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn gap11_lower_from_hir_arith_odo_init_and_display() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(
        String::from("arith_gap.cob"),
        String::from("ID DIVISION.\n"),
    )?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("AGAP")?;
    let trim_sym = interner.intern("TRIM")?;
    let numval_sym = interner.intern("NUMVAL")?;
    let osvs_sym = interner.intern("__COBLANG_ARITH_OSVS")?;
    let no_fast_sym = interner.intern("__COBLANG_NO_FAST_COMPARE")?;
    let one_sym = interner.intern("1")?;
    let two_sym = interner.intern("2")?;

    let (items, [pk_pl, pic_l_pl]) = build_arith_gap_data_items(psym, no_fast_sym, sp)?;
    let one_e = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: one_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    };
    let sc_e = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: two_sym,
            scale: ScaleFactor::try_new(1)?,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    };
    let idx_pl = mk_pl(4, 24, HirType::Index, sp);

    let fmt = HirProgramFormatting {
        display_style: HirDisplayStyle::GnuHardwareWidth,
        ..HirProgramFormatting::default()
    };
    let mut prog = mk_prog(psym, fmt, items, sp);
    prog.pic_l_depending
        .insert(DataItemId::new(6), (DataItemId::new(1), 1));
    prog.table_init_values.insert(
        DataItemId::new(3),
        vec![
            HirConstValue::Bytes(b"AAAA".to_vec()),
            HirConstValue::Bytes(b"BBBB".to_vec()),
        ],
    );
    prog.using_params = build_arith_gap_using_params(sp);
    let mut entry_stmts = build_arith_gap_odo_and_decimal_stmts(
        [trim_sym, numval_sym],
        &one_e,
        &pk_pl,
        &pic_l_pl,
        sp,
    );
    entry_stmts.extend(build_arith_gap_return_init_and_display_stmts(
        &one_e, sc_e, &idx_pl, pic_l_pl, sp,
    ));
    prog.entry_statements = entry_stmts;

    let osvs_prog = build_osvs_div_no_ec_prog(psym, osvs_sym, one_e, sp)?;
    let hir_mod = ResolvedHirModule(HirModule {
        programs: vec![prog, osvs_prog],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    Ok(())
}

/// Covers all remaining `lower_m12.rs` and `lower_m13.rs` functions, lines, and branches (`PROF` quoted `ENTRY`,
/// `MOD_ENTRY_DECL`, `EV_CUR`, `AT END` line resolution, and duplicate `EV:3` suppression).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn gap11_lower_m12_and_m13_remaining_paths() -> Result<()> {
    let src_no_decl = "       END OTHER.\n";
    let mut sm = SourceMap::new();
    let fid1 = sm.add_file(
        String::from("m13_full.cob"),
        String::from(GAP11_M13_DECL_SRC),
    )?;
    let fid2 = sm.add_file(String::from("m13_nodecl.cob"), String::from(src_no_decl))?;
    let (sp_cont, prof_decl_stmts) = build_gap11_m13_prof_and_decl_stmts(fid1, fid2, src_no_decl);
    let ev_trace_stmts = build_gap11_m13_ev_trace_stmts(fid1, sp_cont);

    let mut interner = SymbolInterner::new();
    let psym = interner.intern("M12M13")?;
    let lead_sym = interner.intern("LEADING")?;
    let trail_sym = interner.intern("TRAILING")?;
    let both_sym = interner.intern("BOTH")?;
    let loc_sym = interner.intern("M12M13; ")?;

    let a8 = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let nat4 = HirType::National {
        char_len: 4,
        justified: JustifiedSpec::Left,
    };
    let items = vec![
        mk_item(0, Some(psym), 0, 8, a8.clone(), sp_cont),
        mk_item(1, Some(psym), 8, 8, nat4.clone(), sp_cont),
    ];

    let mut stmts = build_gap11_m12_stmts(
        [lead_sym, trail_sym, both_sym, loc_sym],
        [mk_pl(0, 0, a8, sp_cont), mk_pl(1, 8, nat4, sp_cont)],
        sp_cont,
    );
    stmts.extend(prof_decl_stmts);
    stmts.extend(ev_trace_stmts);

    for charset in [HirInternalCharset::Ascii, HirInternalCharset::Ebcdic] {
        let fmt = HirProgramFormatting {
            internal_charset: charset,
            ..HirProgramFormatting::default()
        };
        let mut prog = mk_prog(psym, fmt, items.clone(), sp_cont);
        prog.entry_statements.clone_from(&stmts);
        let hir_mod = ResolvedHirModule(HirModule {
            programs: vec![prog],
            ..HirModule::default()
        });
        let ctx = CobolMlirContext::new();
        let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    }
    Ok(())
}

/// Verifies 32-bit `ILP32` (`PointerByteWidth::Bytes4`) lowering of `CALL ... USING file-name` (`CobField` + `CobFile` + `CobX91FileBridge`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase_g7_ilp32_fd_bridge_and_cob_field_lowering() -> Result<()> {
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. FD32TEST.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT MY-FILE ASSIGN TO "fd32.dat"
        ORGANIZATION IS LINE SEQUENTIAL.
DATA DIVISION.
FILE SECTION.
FD MY-FILE.
01 MY-REC PIC X(16).
PROCEDURE DIVISION.
    CALL "c_inspect_file" USING MY-FILE.
    GOBACK.
"#;
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
    let unit =
        preprocess_source_file("fd32.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let grp = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    let mut hir = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink)?;
    assert_eq!(sink.error_count(), 0);
    hir.0.pointer_width = coblang_common::PointerByteWidth::Bytes4;

    let ctx = CobolMlirContext::new();
    let cob = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let llvm = coblang_mlir::lower_cobol_to_llvm_mlir_for_target(
        &ctx,
        &cob,
        OptimizationLevel::O0,
        MainEntryMode::EmitMain,
        Some("wasm32-wasip1"),
    )?;
    let cob_txt = cob.to_mlir_text();
    let ir_txt = llvm.to_mlir_text();
    assert!(ir_txt.contains("coblang_rt_call_invoke"));
    assert!(
        cob_txt.contains("arith.trunci") && ir_txt.contains("llvm.trunc"),
        "expected ILP32 CobFile+CobX91FileBridge alloca and i32 truncations"
    );
    Ok(())
}

/// Verifies Phase G8 `FastDecimalLoweringPolicy` threshold predicates across `-O2`, `-O3`, and `-Oz`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase_g8_fast_decimal_lowering_policy_thresholds() -> Result<()> {
    use coblang_common::DecimalOutlineDigitThreshold;
    use coblang_mlir::FastDecimalLoweringPolicy;

    let pol_o2 = FastDecimalLoweringPolicy::default();
    assert_eq!(pol_o2.opt_level, OptimizationLevel::O2);
    assert!(pol_o2.should_outline_digits(19));
    assert!(!pol_o2.should_outline_digits(18));
    assert!(pol_o2.should_outline_codec_digits(8));
    assert!(!pol_o2.should_outline_codec_digits(7));
    assert!(pol_o2.mark_helpers_noinline());

    let pol_o3 = FastDecimalLoweringPolicy::for_opt_level(OptimizationLevel::O3);
    assert!(!pol_o3.should_outline_digits(37));
    assert!(!pol_o3.should_outline_codec_digits(37));
    assert!(!pol_o3.mark_helpers_noinline());

    let pol_custom = FastDecimalLoweringPolicy::with_threshold(
        OptimizationLevel::Oz,
        DecimalOutlineDigitThreshold::try_new(5)?,
    );
    assert!(pol_custom.should_outline_codec_digits(5));
    assert!(!pol_custom.should_outline_codec_digits(4));
    Ok(())
}

/// Verifies Phase G8 `-O2` module-outlined wide-decimal helpers vs `-O3` inline WASM `simd128` lowering.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase_g8_decimal_outlining_promoted_perform_thru_and_simd_edit() -> Result<()> {
    use coblang_common::PointerByteWidth;
    use coblang_mlir::{FastDecimalLoweringPolicy, lower_hir_to_cobol_mlir_with_policy};

    let pol_o2 = FastDecimalLoweringPolicy::default();
    let pol_o3 = FastDecimalLoweringPolicy::for_opt_level(OptimizationLevel::O3);
    let src = PHASE_G8_COBOL_SRC;

    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
    let unit = preprocess_source_file("g8.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let grp = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    let mut hir = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink)?;
    assert_eq!(sink.error_count(), 0);

    for sign_conv in [
        HirSignConvention::AsciiGnu,
        HirSignConvention::EbcdicOverpunch,
        HirSignConvention::MicroFocus,
        HirSignConvention::EbcdicNative,
    ] {
        if let Some(p0) = hir.0.programs.first_mut() {
            p0.formatting.sign_convention = sign_conv;
        }
        hir.0.pointer_width = PointerByteWidth::Bytes8;
        let ctx = CobolMlirContext::new();
        let cob_o2 = lower_hir_to_cobol_mlir_with_policy(&ctx, &hir, &sm, &interner, pol_o2)?;
        let cob_o2_txt = cob_o2.to_mlir_text();
        assert!(cob_o2_txt.contains("__cobol_dec_unpack_bcd_"));
        assert!(cob_o2_txt.contains("__cobol_dec_pack_bcd_"));
        assert!(cob_o2_txt.contains("__cobol_dec_unpack_zoned_"));
        assert!(cob_o2_txt.contains("__cobol_dec_pack_zoned_"));
        assert!(cob_o2_txt.contains("__cobol_dec_topdiv_i256_"));
        let llvm_o2 = coblang_mlir::lower_cobol_to_llvm_mlir_for_target(
            &ctx,
            &cob_o2,
            OptimizationLevel::O2,
            MainEntryMode::EmitMain,
            None,
        )?;
        assert!(llvm_o2.to_mlir_text().contains("__cobol_dec_"));
    }

    if let Some(p0) = hir.0.programs.first_mut() {
        p0.formatting.sign_convention = HirSignConvention::AsciiGnu;
    }
    hir.0.pointer_width = PointerByteWidth::Bytes4;
    let ctx = CobolMlirContext::new();
    let cob_o3 = lower_hir_to_cobol_mlir_with_policy(&ctx, &hir, &sm, &interner, pol_o3)?;
    assert!(!cob_o3.to_mlir_text().contains("__cobol_dec_"));
    let llvm_wasi = coblang_mlir::lower_cobol_to_llvm_mlir_for_target(
        &ctx,
        &cob_o3,
        OptimizationLevel::O3,
        MainEntryMode::EmitMain,
        Some("wasm32-wasip1"),
    )?;
    assert!(llvm_wasi.to_mlir_text().contains("vector<16xi8>"));
    Ok(())
}

/// Verifies 64-bit `LP64` `CALL ... USING file-name` across `Sequential`, `Relative` (`Random`),
/// `Indexed` (`Dynamic`), and out-of-range synthetic `__COBLANG_FD_ARG__` descriptors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase_g7_lp64_fd_bridge_orgs_and_missing_fc_coverage() -> Result<()> {
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. FD64TEST.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-SEQ ASSIGN TO "seq.dat"
        ORGANIZATION IS SEQUENTIAL.
    SELECT F-REL ASSIGN TO "rel.dat"
        ORGANIZATION IS RELATIVE
        ACCESS MODE IS RANDOM
        RELATIVE KEY IS WS-RK.
    SELECT F-IDX ASSIGN TO "idx.dat"
        ORGANIZATION IS INDEXED
        ACCESS MODE IS DYNAMIC
        RECORD KEY IS IR-K.
DATA DIVISION.
FILE SECTION.
FD F-SEQ.
01 SEQ-REC PIC X(8).
FD F-REL.
01 REL-REC PIC X(8).
FD F-IDX.
01 IDX-REC.
   05 IR-K PIC X(4).
   05 IR-V PIC X(4).
WORKING-STORAGE SECTION.
01 WS-RK PIC 9(4) VALUE 1.
PROCEDURE DIVISION.
    CALL "c_inspect_files" USING F-SEQ F-REL F-IDX
        BY CONTENT X"5F5F434F424C414E475F46445F4152475F5F00FF030000".
    GOBACK.
"#;
    let (sm, interner, mut hir) = compile_free_hir(src, Dialect::Gnu)?;
    hir.0.pointer_width = coblang_common::PointerByteWidth::Bytes8;
    let ctx = CobolMlirContext::new();
    let cob = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let llvm =
        lower_cobol_to_llvm_mlir(&ctx, &cob, OptimizationLevel::O0, MainEntryMode::EmitMain)?;
    assert!(llvm.to_mlir_text().contains("coblang_rt_call_invoke"));
    Ok(())
}

/// Covers variable-length UDF `RETURNING` (`HasDynamicOdo` and `0`-byte), `ANY LENGTH` UDF parameters,
/// EBCDIC `DISPLAY FUNCTION`, and `__COBLANG_REFMOD_GROUP_BOUNDS` root-group extent calculation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn gap11_udf_dynamic_odo_any_length_and_ebcdic_display_coverage() -> Result<()> {
    let (sm, mut interner, mut hir) = compile_free_hir(UDF_ODO_AND_REFMOD_COBOL, Dialect::Gnu)?;
    let marker_sym = interner.intern("__COBLANG_REFMOD_GROUP_BOUNDS")?;
    let zero_ty = HirType::Alphanumeric {
        byte_len: 0,
        justified: JustifiedSpec::Left,
    };
    if let Some(z_udf) = hir.0.functions.get_mut(1)
        && let Some(ret_id) = z_udf.body.returning_item
        && let Some(di) = z_udf.body.data_items.get_mut(ret_id.as_u32() as usize)
    {
        di.ty = zero_ty.clone();
    }
    if let Some(host) = hir.0.programs.first_mut() {
        if let Some(mut marker_it) = host.data_items.first().cloned() {
            marker_it.id = DataItemId::new(77_777);
            marker_it.name = Some(marker_sym);
            marker_it.parent = None;
            host.data_items.push(marker_it);
        }
        for st in &mut host.entry_statements {
            if let HirStmt::Display { operands, .. } = st {
                for op in operands {
                    if let HirExpr::Place(pl) = op
                        && pl.refmod.is_some()
                    {
                        pl.check_mask = ExceptionCheckMask::BOUND_REF_MOD;
                    }
                    if let HirExpr::M12Call(fc) = op
                        && let HirM12Callee::UserDefined { external_name } = fc.callee
                        && interner
                            .resolve_original(external_name)
                            .is_ok_and(|s| s.eq_ignore_ascii_case("ZERO-UDF"))
                    {
                        fc.return_ty = zero_ty.clone();
                    }
                }
            }
        }
    }
    for charset in [HirInternalCharset::Ascii, HirInternalCharset::Ebcdic] {
        for p in &mut hir.0.programs {
            p.formatting.internal_charset = charset;
        }
        let ctx = CobolMlirContext::new();
        let cob = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
        let _ignored =
            lower_cobol_to_llvm_mlir(&ctx, &cob, OptimizationLevel::O0, MainEntryMode::EmitMain)?;
    }
    if let Some(z_udf) = hir.0.functions.get_mut(1) {
        z_udf.body.returning_item = Some(DataItemId::new(99_999));
    }
    let ctx = CobolMlirContext::new();
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    Ok(())
}

/// Covers big-endian `ALTER` globals & 15-byte fast alpha comparison (`8/4/2/1`-byte chunks),
/// EBCDIC unsigned zoned `-O2` outlining, and `-O3` SIMD `PIC` edit eligibility & rescale edge branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn gap11_big_endian_alter_alpha_cmp_and_simd_edit_edge_coverage() -> Result<()> {
    use coblang_common::TargetEndianness;
    use coblang_mlir::{FastDecimalLoweringPolicy, lower_hir_to_cobol_mlir_with_policy};

    let (sm, interner, mut hir) = compile_free_hir(BESIMD_COBOL_SRC, Dialect::Gnu)?;
    inject_phase1_and_phase2_float_suppress_ops(&mut hir, &interner);

    hir.0.target_endianness = TargetEndianness::Big;
    let ctx = CobolMlirContext::new();
    let _ignored = lower_hir_to_cobol_mlir_with_policy(
        &ctx,
        &hir,
        &sm,
        &interner,
        FastDecimalLoweringPolicy::for_opt_level(OptimizationLevel::O3),
    )?;

    hir.0.target_endianness = TargetEndianness::Little;
    hir.0.pointer_width = coblang_common::PointerByteWidth::Bytes4;
    if let Some(p0) = hir.0.programs.first_mut() {
        p0.formatting.internal_charset = HirInternalCharset::Ebcdic;
        p0.formatting.sign_convention = HirSignConvention::EbcdicNative;
    }
    let cob_ebc = lower_hir_to_cobol_mlir_with_policy(
        &ctx,
        &hir,
        &sm,
        &interner,
        FastDecimalLoweringPolicy::default(),
    )?;
    assert!(
        cob_ebc
            .to_mlir_text()
            .contains("__cobol_dec_unpack_zoned_10d_u_ebc")
    );
    Ok(())
}
