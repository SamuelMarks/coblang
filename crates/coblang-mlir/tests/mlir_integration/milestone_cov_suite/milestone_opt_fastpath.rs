//! Split test slice `milestone_opt_fastpath` for `milestone_cov_suite`.

use super::*;

/// Covers remaining `RtDispatchTarget` symbol-name and return-kind metadata arms in `ops.rs`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn ops_rt_dispatch_target_remaining_arms() -> Result<()> {
    assert_eq!(
        RtDispatchTarget::Utf8RefModOff.symbol_name(),
        "coblang_rt_utf8_refmod_off"
    );
    assert_eq!(
        RtDispatchTarget::Utf8RefModLen.symbol_name(),
        "coblang_rt_utf8_refmod_len"
    );
    assert_eq!(
        RtDispatchTarget::FileFhFcdPtr.symbol_name(),
        "coblang_rt_file_fh_fcd_ptr"
    );
    assert_eq!(
        RtDispatchTarget::FileFhKeydefPtr.symbol_name(),
        "coblang_rt_file_fh_keydef_ptr"
    );
    assert_eq!(
        RtDispatchTarget::M12LeaveModule.symbol_name(),
        "coblang_rt_m12_leave_module"
    );
    assert_eq!(
        RtDispatchTarget::UnstrByteFast.symbol_name(),
        "coblang_rt_unstring_byte_fast"
    );
    assert_eq!(
        RtDispatchTarget::Utf8RefModOff.return_kind(),
        RtReturnKind::I64
    );
    assert_eq!(
        RtDispatchTarget::FileFhFcdPtr.return_kind(),
        RtReturnKind::Ptr
    );
    core::hint::black_box(Ok(()))
}

/// Covers `opt_fastpath.rs` alphanumeric self-move and division-compare rejection guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn opt_fastpath_move_and_div_cmp_guards() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("fp.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let interner = SymbolInterner::new();

    let alpha_ty = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let src_pl = mk_place(1, 0, alpha_ty.clone(), sp);
    let dst_pl = mk_place(0, 0, alpha_ty, sp);
    assert!(
        try_classify_fast_move(
            &HirExpr::Place(src_pl),
            &dst_pl,
            None,
            DataItemId::new(0),
            HirProgramFormatting::default(),
        )
        .is_none()
    );

    let int_ty = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let dst_int = mk_place(0, 0, int_ty, sp);
    let leaf = HirExpr::Place(dst_int);
    let div_e = HirExpr::Binary {
        op: HirBinOp::Div,
        lhs: Box::new(leaf.clone()),
        rhs: Box::new(leaf.clone()),
        span: sp,
    };
    assert!(try_classify_fast_int_cmp(&div_e, &leaf, &interner).is_none());
    assert!(
        try_classify_fast_int_cmp(&leaf, &HirExpr::Neg(Box::new(div_e.clone())), &interner)
            .is_none()
    );
    let add_div_lhs = HirExpr::Binary {
        op: HirBinOp::Add,
        lhs: Box::new(div_e.clone()),
        rhs: Box::new(leaf.clone()),
        span: sp,
    };
    let add_div_rhs = HirExpr::Binary {
        op: HirBinOp::Add,
        lhs: Box::new(leaf.clone()),
        rhs: Box::new(div_e),
        span: sp,
    };
    assert!(try_classify_fast_int_cmp(&add_div_lhs, &leaf, &interner).is_none());
    assert!(try_classify_fast_int_cmp(&add_div_rhs, &leaf, &interner).is_none());
    Ok(())
}

/// Covers `opt_fastpath.rs` 63-bit depth and magnitude `Mul` guard rejections.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn opt_fastpath_mul_63bit_depth_and_magnitude_guards() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("fp_mul.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let one_sym = interner.intern("1")?;
    let big_sym = interner.intern("5000000000")?;

    let int_ty = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let dst_int = mk_place(0, 0, int_ty, sp);
    let one_e = mk_dec_const(
        one_sym,
        ScaleFactor::ZERO,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let big_e = mk_dec_const(
        big_sym,
        ScaleFactor::ZERO,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let mut deep = one_e.clone();
    for _ in 0..5 {
        deep = HirExpr::Binary {
            op: HirBinOp::Add,
            lhs: Box::new(deep),
            rhs: Box::new(one_e.clone()),
            span: sp,
        };
    }
    for bad_lhs in [
        deep,
        HirExpr::Binary {
            op: HirBinOp::Add,
            lhs: Box::new(big_e.clone()),
            rhs: Box::new(one_e.clone()),
            span: sp,
        },
        HirExpr::Binary {
            op: HirBinOp::Add,
            lhs: Box::new(one_e.clone()),
            rhs: Box::new(big_e),
            span: sp,
        },
    ] {
        let mul = HirExpr::Binary {
            op: HirBinOp::Mul,
            lhs: Box::new(bad_lhs),
            rhs: Box::new(one_e.clone()),
            span: sp,
        };
        assert!(try_classify_fast_int_move(&dst_int, &mul, &interner).is_none());
    }
    Ok(())
}

/// Covers UDF-only LLVM lowering, `"val_u32"` C-ABI wrapper params, quoted `PROGRAM-ID`s, and UTF-8 open refmods.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn lower_to_llvm_udf_only_u32_c_abi_and_utf8_open_refmod() -> Result<()> {
    let udf_only_src = r"
IDENTIFICATION DIVISION.
FUNCTION-ID. ONLY-UDF.
DATA DIVISION.
LINKAGE SECTION.
01 LK-R PIC S9(4) COMP-5.
PROCEDURE DIVISION RETURNING LK-R.
    MOVE 1 TO LK-R.
    GOBACK.
END FUNCTION ONLY-UDF.
";
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let ir_udf = compile_and_lower_llvm("udf_only.cob", SourceFormat::Free, udf_only_src, &dcfg)?;
    assert!(ir_udf.contains("__coblang_rc_udf_0"));

    let c_abi_src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. "c_u32_prog".
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-U8 PIC U(8) VALUE "hello".
01 WS-TBL.
   05 WS-EL OCCURS 2 TIMES INDEXED BY IDX-V PIC X(2).
LINKAGE SECTION.
01 LK-UBIN PIC 9(4) COMP-5.
01 LK-UZON PIC 9(4).
01 LK-B8   PIC S9(18) COMP-5.
01 LK-Z12  PIC S9(12).
01 LK-ANY  PIC X ANY LENGTH.
PROCEDURE DIVISION USING BY VALUE LK-UBIN LK-UZON LK-B8 LK-Z12 BY REFERENCE LK-ANY.
    SET IDX-V TO 1.
    DISPLAY WS-U8(2:).
    CALL "ext_idx" USING BY VALUE IDX-V.
    GOBACK.
END PROGRAM "c_u32_prog".

IDENTIFICATION DIVISION.
PROGRAM-ID. 'sgl_q_prog'.
PROCEDURE DIVISION.
    GOBACK.
END PROGRAM 'sgl_q_prog'.
"#;
    let ir_c = compile_and_lower_llvm("c_u32.cob", SourceFormat::Free, c_abi_src, &dcfg)?;
    assert!(ir_c.contains("coblang_rt_utf8_refmod_len"));
    assert!(ir_c.contains("c_u32_prog"));
    Ok(())
}

/// Covers `lower_m11` (`FileFhFcd`/`Keydef`, `place_has_dynamic_odo` children), `lower_m14`, and `lower_m20` `OdoLengthProbe`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn lower_m11_m14_m20_synthetic_edges() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("m14s.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("M14S")?;

    let (unsigned_native, items) = build_synthetic_m11_m14_items(psym, sp)?;
    let mut prog = empty_prog(
        psym,
        HirProgramFormatting::default(),
        HirPerformStyle::IsoStack,
        items,
        sp,
    );
    prog.alphabets.push(HirAlphabetTable {
        name: psym,
        ranks: vec![0_u8; 256],
    });
    prog.files.push(build_synthetic_m14_file(psym, sp));
    prog.entry_statements = build_synthetic_m11_m14_m20_stmts(psym, &unsigned_native, sp);
    let hir_mod = ResolvedHirModule(HirModule {
        programs: vec![prog],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let cob = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    let _ignored =
        lower_cobol_to_llvm_mlir(&ctx, &cob, OptimizationLevel::O0, MainEntryMode::OmitMain)?;
    Ok(())
}

/// Covers all remaining lines and branches in `lower_m12.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn lower_m12_all_remaining_paths() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("m12t.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let prog_sym = interner.intern("M12T")?;
    let syms = [
        prog_sym,
        interner.intern("MYUDF")?,
        interner.intern("__ISO2023__")?,
        interner.intern("M12T; ")?,
        interner.intern("LEADING")?,
        interner.intern("TRAILING")?,
        interner.intern("BOTH")?,
    ];
    let (items, stmts) = build_m12_test_items_and_stmts(syms, sp)?;

    for (charset, curr) in [
        (HirInternalCharset::Ascii, '$'),
        (HirInternalCharset::Ebcdic, '£'),
    ] {
        let fmt = HirProgramFormatting {
            internal_charset: charset,
            currency_symbol: curr,
            ..HirProgramFormatting::default()
        };
        let mut prog = empty_prog(prog_sym, fmt, HirPerformStyle::IsoStack, items.clone(), sp);
        prog.entry_statements.clone_from(&stmts);
        let mut bad_child = prog.clone();
        bad_child.id = ProgramUnitId::new(1);
        bad_child.name = SymbolId::new(99_999);
        bad_child.entry_statements = vec![HirStmt::Return {
            mode: HirReturnMode::ExitProgram,
            code: None,
            span: sp,
        }];
        prog.nested.push(bad_child);
        let hir_mod = ResolvedHirModule(HirModule {
            programs: vec![prog],
            ..HirModule::default()
        });
        let ctx = CobolMlirContext::new();
        let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    }
    Ok(())
}

/// Covers all `__M13_RT__:*` runtime control hooks, `$SET` trace overrides, and last-line `PROCEDURE DIVISION`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn lower_m13_all_hooks_and_last_line_proc_div() -> Result<()> {
    let mut sm = SourceMap::new();
    let spans = build_m13_hook_spans(&mut sm)?;
    let sp_rdy = spans[0];

    let mut interner = SymbolInterner::new();
    let prog_sym = interner.intern("M13H")?;
    let par_sym = interner.intern("PAR-A")?;
    let alpha_ty = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let item = mk_ws_item(0, Some(prog_sym), 0, 8, alpha_ty.clone(), sp_rdy);
    let pl = mk_place(0, 0, alpha_ty, sp_rdy);
    let hooks = build_all_m13_hooks(&pl, &spans);

    for (style, name_sym, empty_procs) in [
        (HirPerformStyle::IsoStack, prog_sym, false),
        (
            HirPerformStyle::OsVsContinuation,
            SymbolId::new(88_888),
            false,
        ),
        (HirPerformStyle::IsoStack, prog_sym, true),
    ] {
        let mut prog = empty_prog(
            name_sym,
            HirProgramFormatting::default(),
            style,
            vec![item.clone()],
            sp_rdy,
        );
        if empty_procs {
            prog.entry_statements.clone_from(&hooks);
        } else {
            prog.procedures = vec![HirParagraph {
                id: ProcedureId::new(0),
                name: par_sym,
                kind: HirProcKind::Paragraph,
                segment_priority: 0,
                section_end: ProcedureId::new(0),
                statements: hooks.clone(),
                span: sp_rdy,
            }];
        }
        let hir_mod = ResolvedHirModule(HirModule {
            programs: vec![prog],
            ..HirModule::default()
        });
        let ctx = CobolMlirContext::new();
        let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    }
    Ok(())
}

/// Covers 4-byte `HirType::Index` slice encoding and refmod/`HasDynamicOdo` `build_serialized_init_plan` branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn storage_init_short_index_and_init_plan_edges() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("si.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("SI")?;
    let two_sym = interner.intern("2")?;

    let odo_grp_ty = HirType::Group {
        static_byte_len: 8,
        odo_presence: DynamicOdoPresence::HasDynamicOdo,
    };
    let prog = build_storage_init_edge_prog(psym, two_sym, &odo_grp_ty, sp);
    let _ignored = build_program_storage_plan(&prog, "si_prog", &sm, &interner)?;

    let rm = Some(HirRefMod {
        offset: Box::new(HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            span: sp,
        }),
        length: None,
    });
    for id_num in [999_u32, 2, 3, 6] {
        let mut p_rm = mk_place(id_num, 0, odo_grp_ty.clone(), sp);
        p_rm.refmod.clone_from(&rm);
        let _ignored = build_serialized_init_plan(
            &p_rm,
            HirInitFiller::IncludeFiller,
            HirInitValueMode::RestoreValue,
            &prog,
            &interner,
        )?;
        let p_plain = mk_place(id_num, 0, odo_grp_ty.clone(), sp);
        let _ignored = build_serialized_init_plan(
            &p_plain,
            HirInitFiller::ExcludeFiller,
            HirInitValueMode::RestoreValue,
            &prog,
            &interner,
        )?;
    }
    Ok(())
}

/// Covers `EXHIBIT`, `traceall`, and `SEARCH ALL` lowering with bounds and section/goback checks.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn sema_exhibit_traceall_and_search_all_suite() -> Result<()> {
    let mut cfg1 = DialectConfig::for_dialect(Dialect::Gnu);
    cfg1.bounds_checks.subscript = BoundCheckToggle::EnabledFatal;
    cfg1.bounds_checks.subscript_scope = SubscriptCheckScope::MaxStatic;
    cfg1.bounds_checks.odo = BoundCheckToggle::EnabledFatal;
    cfg1.bounds_checks.refmod = BoundCheckToggle::EnabledFatal;
    cfg1.bounds_checks.ref_mod_zero_length = RefModZeroLengthPolicy::Allowed;
    for k in [
        coblang_diag::FeatureRuleKey::Traceall,
        coblang_diag::FeatureRuleKey::SectionExitCheck,
        coblang_diag::FeatureRuleKey::ImplicitGobackCheck,
    ] {
        cfg1.feature_rules.insert(k, FeatureDisposition::Ok);
    }
    let src1 = "
>>TURN EC-BOUNDS CHECKING ON
>>TURN REF-MOD-ZERO-LENGTH CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. TRCALL1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-I9  PIC S9(9) COMP VALUE -42.
01 WS-X   PIC X(6) VALUE 'ABCDEF'.
01 WS-CNT PIC 9(2) VALUE 1.
01 WS-TBL.
   05 WS-ROW OCCURS 4 TIMES ASCENDING KEY IS WS-KEY INDEXED BY IDX-A.
      10 WS-KEY PIC X(2).
PROCEDURE DIVISION.
MAIN-SEC SECTION.
MAIN-PAR.
    READY TRACE.
    EXHIBIT NAMED WS-I9 WS-X 'LIT'.
    SET IDX-A TO 1.
    SEARCH ALL WS-ROW WHEN WS-KEY(IDX-A) = 'CC' MOVE 4 TO WS-CNT END-SEARCH.
    RESET TRACE.
    STOP RUN.
";
    let _ignored = compile_and_lower_llvm("trcall1.cob", SourceFormat::Free, src1, &cfg1)?;
    Ok(())
}

/// Covers `-fprof`, `-fdump`, `-fmemory-check`, and `EC-SIZE-*` recursive lowering.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn sema_prof_fdump_memory_check_and_ec_size_suite() -> Result<()> {
    let mut cfg2 = DialectConfig::for_dialect(Dialect::Gnu);
    cfg2.bounds_checks.subscript = BoundCheckToggle::EnabledFatal;
    cfg2.bounds_checks.odo = BoundCheckToggle::EnabledFatal;
    cfg2.bounds_checks.refmod = BoundCheckToggle::EnabledFatal;
    cfg2.dump_divisions_mask.enable_all();
    cfg2.memory_check_policy = coblang_diag::MemoryCheckPolicy::AllStorage;
    for k in [
        coblang_diag::FeatureRuleKey::Prof,
        coblang_diag::FeatureRuleKey::StackCheck,
        coblang_diag::FeatureRuleKey::EcSizeOverflow,
        coblang_diag::FeatureRuleKey::EcSizeTruncation,
        coblang_diag::FeatureRuleKey::EcSizeZeroDivide,
        coblang_diag::FeatureRuleKey::EcSizeExponentiation,
    ] {
        cfg2.feature_rules.insert(k, FeatureDisposition::Ok);
    }
    let src2 = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PROFDMP1 IS RECURSIVE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC S9(4) VALUE 10.
01 WS-B PIC S9(4) VALUE 2.
01 WS-N PIC 9(2) VALUE 2.
01 WS-STR PIC X(10) VALUE 'ABCDEFGHIJ'.
01 WS-GRP.
   05 WS-ELEM PIC X(4) OCCURS 1 TO 4 TIMES DEPENDING ON WS-N.
PROCEDURE DIVISION.
SEC-ONE SECTION.
PAR-ONE.
    IF (WS-A / WS-B) > 1
        MOVE WS-STR(WS-A / 5 : WS-B ** 1) TO WS-ELEM(WS-B / 1)
    END-IF.
    PERFORM SEC-TWO.
    GOBACK.
SEC-TWO SECTION.
PAR-TWO.
    EXIT SECTION.
END PROGRAM PROFDMP1.
";
    let _ignored = compile_and_lower_llvm("profdmp1.cob", SourceFormat::Free, src2, &cfg2)?;
    Ok(())
}

/// Exercises Phase 3 `opt_fastpath` `HirType::Index` and accepted `FUNCTION MOD`/`REM` plans.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase3_opt_fastpath_index_and_mod_rem_acceptance() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let sym_3 = interner.intern("3")?;
    let sym_loc = interner.intern("P; ; 1")?;
    let sp = mk_span(FileId::new(0));

    let idx_pl = mk_place(0, 0, HirType::Index, sp);
    let s4_pl = mk_full_bin_place(4, 9, Signedness::Signed, sp)?;
    let s8_pl = mk_full_bin_place(8, 18, Signedness::Signed, sp)?;
    let s4_sc2 = mk_phase3_bin_place(
        4,
        9,
        2,
        Signedness::Signed,
        TruncationPolicy::FullBinaryRange,
        sp,
    )?;
    let c3 = mk_uint_const(sym_3, sp);

    let idx_plan = try_classify_fast_int_move(&idx_pl, &c3, &interner);
    assert_eq!(idx_plan.as_ref().map(|p| p.width), Some(FastIntWidth::I64));
    assert!(idx_plan.is_some_and(|p| !p.expr.has_div()));
    assert!(
        try_classify_fast_int_move(&s4_pl, &HirExpr::Place(idx_pl.clone()), &interner).is_some()
    );
    assert!(try_classify_fast_int_move(&s4_sc2, &HirExpr::Place(idx_pl), &interner).is_none());

    let mod_cal = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Mod.to_abi_code(),
    };
    let rem_cal = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Rem.to_abi_code(),
    };
    let args = vec![
        HirM12Arg::Expr(HirExpr::Place(s4_pl.clone())),
        HirM12Arg::Expr(c3.clone()),
    ];
    let mod_ok = mk_m12_expr(
        mod_cal,
        args.clone(),
        None,
        &s8_pl.effective_ty,
        sym_loc,
        sp,
    );
    let rem_ok = mk_m12_expr(rem_cal, args, None, &s8_pl.effective_ty, sym_loc, sp);
    assert_ne!(
        ModuloSemantics::FlooredIsoMod,
        ModuloSemantics::TruncatedIsoRem
    );
    assert_eq!(
        try_classify_fast_int_move(&s4_pl, &mod_ok, &interner).map(|p| p.width),
        Some(FastIntWidth::I64)
    );
    assert_eq!(
        try_classify_fast_int_move(&s4_pl, &rem_ok, &interner).map(|p| p.width),
        Some(FastIntWidth::I64)
    );
    let mod_mul = mk_bin_expr(HirBinOp::Mul, mod_ok, c3, sp);
    assert_eq!(
        try_classify_fast_int_move(&s4_pl, &mod_mul, &interner).map(|p| p.width),
        Some(FastIntWidth::I64)
    );
    Ok(())
}

/// Exercises Phase 3 `opt_fastpath` `MOD`/`REM` target-scale, `refmod`, UDF, and non-modulo callee rejections.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase3_opt_fastpath_mod_rem_callee_rejections() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let sym_3 = interner.intern("3")?;
    let sym_udf = interner.intern("MYUDF")?;
    let sym_loc = interner.intern("P; ; 1")?;
    let sp = mk_span(FileId::new(0));

    let s4_pl = mk_full_bin_place(4, 9, Signedness::Signed, sp)?;
    let s8_pl = mk_full_bin_place(8, 18, Signedness::Signed, sp)?;
    let s4_sc2 = mk_phase3_bin_place(
        4,
        9,
        2,
        Signedness::Signed,
        TruncationPolicy::FullBinaryRange,
        sp,
    )?;
    let c3 = mk_uint_const(sym_3, sp);
    let mod_cal = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Mod.to_abi_code(),
    };
    let abs_cal = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Abs.to_abi_code(),
    };
    let ret_ty = &s8_pl.effective_ty;
    let mod_ok = mk_m12_expr(
        mod_cal.clone(),
        vec![
            HirM12Arg::Expr(HirExpr::Place(s4_pl.clone())),
            HirM12Arg::Expr(c3.clone()),
        ],
        None,
        ret_ty,
        sym_loc,
        sp,
    );
    assert!(try_classify_fast_int_move(&s4_sc2, &mod_ok, &interner).is_none());

    let rm_some = Some(HirRefMod {
        offset: Box::new(c3.clone()),
        length: None,
    });
    let two_c3 = vec![HirM12Arg::Expr(c3.clone()), HirM12Arg::Expr(c3.clone())];
    for bad_call in [
        mk_m12_expr(mod_cal, two_c3.clone(), rm_some, ret_ty, sym_loc, sp),
        mk_m12_expr(
            HirM12Callee::UserDefined {
                external_name: sym_udf,
            },
            two_c3,
            None,
            ret_ty,
            sym_loc,
            sp,
        ),
        mk_m12_expr(
            abs_cal,
            vec![HirM12Arg::Expr(c3)],
            None,
            ret_ty,
            sym_loc,
            sp,
        ),
    ] {
        assert!(try_classify_fast_int_move(&s4_pl, &bad_call, &interner).is_none());
    }
    Ok(())
}

/// Exercises Phase 3 `opt_fastpath` `MOD` arity, `Omitted`, and `LengthOf` argument-shape rejections.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase3_opt_fastpath_mod_rem_arity_and_arg_shape_rejections() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let sym_3 = interner.intern("3")?;
    let sym_loc = interner.intern("P; ; 1")?;
    let sp = mk_span(FileId::new(0));

    let s4_pl = mk_full_bin_place(4, 9, Signedness::Signed, sp)?;
    let s8_pl = mk_full_bin_place(8, 18, Signedness::Signed, sp)?;
    let c3 = mk_uint_const(sym_3, sp);
    let mod_cal = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Mod.to_abi_code(),
    };
    let ret_ty = &s8_pl.effective_ty;

    for bad_args in [
        vec![HirM12Arg::Expr(c3.clone())],
        vec![HirM12Arg::Omitted, HirM12Arg::Expr(c3.clone())],
        vec![
            HirM12Arg::Expr(HirExpr::LengthOf(s4_pl.clone())),
            HirM12Arg::Expr(c3.clone()),
        ],
        vec![
            HirM12Arg::Expr(c3),
            HirM12Arg::Expr(HirExpr::LengthOf(s4_pl.clone())),
        ],
    ] {
        let bad_call = mk_m12_expr(mod_cal.clone(), bad_args, None, ret_ty, sym_loc, sp);
        assert!(try_classify_fast_int_move(&s4_pl, &bad_call, &interner).is_none());
    }
    Ok(())
}

/// Exercises Phase 3 `opt_fastpath` `MOD`/`REM` nested-division and unbounded `u64` operand rejections.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase3_opt_fastpath_mod_rem_div_and_u64_rejections() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let sym_3 = interner.intern("3")?;
    let sym_loc = interner.intern("P; ; 1")?;
    let sp = mk_span(FileId::new(0));

    let s4_pl = mk_full_bin_place(4, 9, Signedness::Signed, sp)?;
    let s8_pl = mk_full_bin_place(8, 18, Signedness::Signed, sp)?;
    let u8_pl = mk_full_bin_place(8, 18, Signedness::Unsigned, sp)?;
    let c3 = mk_uint_const(sym_3, sp);
    let div_s4 = mk_bin_expr(HirBinOp::Div, HirExpr::Place(s4_pl.clone()), c3.clone(), sp);
    let mod_cal = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Mod.to_abi_code(),
    };
    let ret_ty = &s8_pl.effective_ty;

    for (lhs_e, rhs_e) in [
        (div_s4.clone(), c3.clone()),
        (c3.clone(), div_s4),
        (HirExpr::Place(u8_pl.clone()), c3.clone()),
        (c3, HirExpr::Place(u8_pl)),
    ] {
        let bad_call = mk_m12_expr(
            mod_cal.clone(),
            vec![HirM12Arg::Expr(lhs_e), HirM12Arg::Expr(rhs_e)],
            None,
            ret_ty,
            sym_loc,
            sp,
        );
        assert!(try_classify_fast_int_move(&s4_pl, &bad_call, &interner).is_none());
    }
    Ok(())
}

/// Exercises Phase 3 `FastIntWidth::{I64, I128}` interval bounds across `Neg`, `Add`, `Sub`, and `Div`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase3_opt_fastpath_neg_add_sub_div_width_bounds() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let sym_3 = interner.intern("3")?;
    let sym_neg1 = interner.intern("-1")?;
    let sym_u63 = interner.intern("9223372036854775808")?;
    let sp = mk_span(FileId::new(0));

    let s4_pl = mk_full_bin_place(4, 9, Signedness::Signed, sp)?;
    let s8_pl = mk_full_bin_place(8, 18, Signedness::Signed, sp)?;
    let u8_pl = mk_full_bin_place(8, 18, Signedness::Unsigned, sp)?;
    let c3 = mk_uint_const(sym_3, sp);
    let c_neg1 = mk_dec_const(sym_neg1, ScaleFactor::ZERO, HirDecimalSign::Negative, sp);
    let c_u63 = mk_uint_const(sym_u63, sp);

    for wide_e in [
        c_u63,
        HirExpr::Neg(Box::new(HirExpr::Place(u8_pl.clone()))),
        HirExpr::Neg(Box::new(HirExpr::Place(s8_pl.clone()))),
        mk_bin_expr(HirBinOp::Add, HirExpr::Place(u8_pl.clone()), c3.clone(), sp),
        mk_bin_expr(HirBinOp::Add, c3.clone(), HirExpr::Place(u8_pl), sp),
        mk_bin_expr(HirBinOp::Add, HirExpr::Place(s8_pl.clone()), c_neg1, sp),
        mk_bin_expr(HirBinOp::Div, HirExpr::Place(s8_pl.clone()), c3.clone(), sp),
    ] {
        assert_eq!(
            try_classify_fast_int_move(&s8_pl, &wide_e, &interner).map(|p| p.width),
            Some(FastIntWidth::I128)
        );
    }

    assert_eq!(
        try_classify_fast_int_move(
            &s8_pl,
            &HirExpr::Neg(Box::new(HirExpr::Place(s4_pl.clone()))),
            &interner
        )
        .map(|p| p.width),
        Some(FastIntWidth::I64)
    );
    for narrow_e in [
        mk_bin_expr(HirBinOp::Sub, HirExpr::Place(s4_pl.clone()), c3.clone(), sp),
        mk_bin_expr(HirBinOp::Div, HirExpr::Place(s4_pl.clone()), c3, sp),
    ] {
        assert_eq!(
            try_classify_fast_int_move(&s4_pl, &narrow_e, &interner).map(|p| p.width),
            Some(FastIntWidth::I64)
        );
    }
    Ok(())
}

/// Exercises Phase 3 `FastIntWidth::I128` promotion for wide `Mul` and `IntModRem` operands.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase3_opt_fastpath_mul_and_mod_i128_width_bounds() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let sym_3 = interner.intern("3")?;
    let sym_u63 = interner.intern("9223372036854775808")?;
    let sym_loc = interner.intern("P; ; 1")?;
    let sp = mk_span(FileId::new(0));

    let u4_pl = mk_full_bin_place(4, 9, Signedness::Unsigned, sp)?;
    let s8_pl = mk_full_bin_place(8, 18, Signedness::Signed, sp)?;
    let c3 = mk_uint_const(sym_3, sp);
    let c_u63 = mk_uint_const(sym_u63, sp);
    let mod_cal = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Mod.to_abi_code(),
    };
    let u4_sq = mk_bin_expr(
        HirBinOp::Mul,
        HirExpr::Place(u4_pl.clone()),
        HirExpr::Place(u4_pl),
        sp,
    );
    let mod_div_i128 = mk_m12_expr(
        mod_cal.clone(),
        vec![HirM12Arg::Expr(c_u63.clone()), HirM12Arg::Expr(c3.clone())],
        None,
        &s8_pl.effective_ty,
        sym_loc,
        sp,
    );
    let mod_den_i128 = mk_m12_expr(
        mod_cal,
        vec![HirM12Arg::Expr(c3), HirM12Arg::Expr(c_u63)],
        None,
        &s8_pl.effective_ty,
        sym_loc,
        sp,
    );
    for e128 in [u4_sq, mod_div_i128, mod_den_i128] {
        assert_eq!(
            try_classify_fast_int_move(&s8_pl, &e128, &interner).map(|p| p.width),
            Some(FastIntWidth::I128)
        );
    }
    Ok(())
}

/// Exercises Phase 3 `FastIntWidth` across unsigned/PIC-modulo targets and `select_fast_cmp_width`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase3_opt_fastpath_target_trunc_and_cmp_widths() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let sym_3 = interner.intern("3")?;
    let sp = mk_span(FileId::new(0));

    let idx_pl = mk_place(0, 0, HirType::Index, sp);
    let s4_pl = mk_full_bin_place(4, 9, Signedness::Signed, sp)?;
    let u4_pl = mk_full_bin_place(4, 9, Signedness::Unsigned, sp)?;
    let s8_pl = mk_full_bin_place(8, 18, Signedness::Signed, sp)?;
    let u8_pl = mk_full_bin_place(8, 18, Signedness::Unsigned, sp)?;
    let narrow_pic_pl = mk_phase3_bin_place(
        4,
        9,
        0,
        Signedness::Signed,
        TruncationPolicy::TruncateToPic,
        sp,
    )?;
    let wide_pic_pl = mk_phase3_bin_place(
        8,
        19,
        0,
        Signedness::Signed,
        TruncationPolicy::TruncateToPic,
        sp,
    )?;
    let c3 = mk_uint_const(sym_3, sp);

    assert_eq!(
        try_classify_fast_int_move(&u4_pl, &HirExpr::Place(s8_pl), &interner).map(|p| p.width),
        Some(FastIntWidth::I128)
    );
    assert_eq!(
        try_classify_fast_int_move(&u4_pl, &HirExpr::Place(s4_pl.clone()), &interner)
            .map(|p| p.width),
        Some(FastIntWidth::I64)
    );
    assert_eq!(
        try_classify_fast_int_move(&u8_pl, &HirExpr::Place(s4_pl), &interner).map(|p| p.width),
        Some(FastIntWidth::I128)
    );
    assert_eq!(
        try_classify_fast_int_move(&narrow_pic_pl, &c3, &interner).map(|p| p.width),
        Some(FastIntWidth::I64)
    );
    assert_eq!(
        try_classify_fast_int_move(&wide_pic_pl, &c3, &interner).map(|p| p.width),
        Some(FastIntWidth::I128)
    );

    assert!(matches!(
        try_classify_fast_int_cmp(&HirExpr::Place(idx_pl), &c3, &interner),
        Some((left_64, right_64)) if select_fast_cmp_width(&left_64, &right_64) == FastIntWidth::I64
    ));
    assert!(matches!(
        try_classify_fast_int_cmp(&HirExpr::Place(u8_pl), &c3, &interner),
        Some((left_128, right_128))
            if select_fast_cmp_width(&left_128, &right_128) == FastIntWidth::I128
                && select_fast_cmp_width(&right_128, &left_128) == FastIntWidth::I128
    ));
    Ok(())
}

/// Exercises Phase 3 MLIR/LLVM lowering for `INDEXED BY`, `FUNCTION MOD`/`REM` (with/without `>>TURN`), and static/dynamic `OCCURS` subscripts.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase3_mlir_lowering_mod_rem_index_and_static_subscripts() -> Result<()> {
    let cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let src_no_ec = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P3FAST.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-I        PIC S9(9) COMP-5 VALUE 7.
01 WS-J        PIC S9(9) COMP-5 VALUE 2.
01 WS-R4       PIC S9(9) COMP-5 VALUE 0.
01 WS-R8       PIC S9(18) COMP-5 VALUE 0.
01 WS-PIC      PIC S9(9) COMP VALUE 0.
01 WS-DEC      PIC S9(5)V99 COMP-3 VALUE 12.50.
01 WS-TBL.
   05 WS-CH    PIC X OCCURS 8 TIMES INDEXED BY IDX-1.
   05 WS-MAT   OCCURS 4 TIMES INDEXED BY IDX-M1.
      10 WS-CELL PIC S9(9) COMP-5 OCCURS 4 TIMES INDEXED BY IDX-M2.
PROCEDURE DIVISION.
    MOVE 'A' TO WS-CH(1).
    MOVE 'B' TO WS-CH(2).
    MOVE 'C' TO WS-CH(WS-I).
    COMPUTE WS-CELL(1, 1) = 10.
    COMPUTE WS-CELL(2, WS-J) = WS-I / WS-J.
    COMPUTE WS-CELL(WS-I, WS-J) = FUNCTION MOD(WS-I, 4) + FUNCTION REM(WS-I, -3).
    MOVE WS-CH(FUNCTION MOD(WS-I, 4) + 1) TO WS-CH(FUNCTION REM(WS-I, 4) + 1).
    MOVE WS-CH(FUNCTION MOD(WS-DEC, 2) + 1) TO WS-CH(FUNCTION MOD(2, WS-DEC) + 1).
    MOVE WS-CH(FUNCTION ABS(WS-I)) TO WS-CH(1).
    COMPUTE WS-R8 = FUNCTION MOD(WS-I, 3).
    COMPUTE WS-PIC = FUNCTION REM(WS-I, 3).
    SET IDX-1 TO 1.
    SET IDX-1 UP BY 2.
    SET IDX-1 DOWN BY 1.
    IF IDX-1 > 4 OR FUNCTION MOD(WS-I, 2) = 0
        ADD 1 TO WS-R4
    END-IF.
    STOP RUN.
";
    let llvm_no_ec = compile_and_lower_llvm("p3fast.cob", SourceFormat::Free, src_no_ec, &cfg)?;
    assert!(llvm_no_ec.contains("llvm.srem"));

    let src_with_ec = "
>>TURN EC-ARGUMENT-FUNCTION CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. P3EC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-I   PIC S9(9) COMP-5 VALUE 7.
01 WS-Z   PIC S9(9) COMP-5 VALUE 0.
01 WS-OUT PIC S9(9) COMP-5 VALUE 0.
01 WS-ARR.
   05 WS-EL PIC X OCCURS 4 TIMES.
PROCEDURE DIVISION.
DECLARATIVES.
EC-SEC SECTION.
    USE AFTER EXCEPTION EC-ARGUMENT-FUNCTION.
EC-PAR.
    ADD 1 TO WS-OUT.
    RESUME AT NEXT STATEMENT.
END DECLARATIVES.
MAIN-SEC SECTION.
MAIN-PAR.
    MOVE FUNCTION MOD(WS-I, WS-Z) TO WS-OUT.
    MOVE WS-EL(FUNCTION REM(WS-I, WS-Z) + 1) TO WS-EL(1).
    IF FUNCTION MOD(WS-I, WS-Z) = 0
        ADD 1 TO WS-OUT
    END-IF.
    STOP RUN.
";
    let llvm_ec = compile_and_lower_llvm("p3ec.cob", SourceFormat::Free, src_with_ec, &cfg)?;
    assert!(llvm_ec.contains("coblang_rt_m13_debug_prepare"));
    Ok(())
}
