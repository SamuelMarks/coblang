//! Split test slice `mlir_fast_int_and_figurative` for `mlir_suite`.

use super::*;

/// Exercises full HIR -> `cobol` MLIR -> `llvm` MLIR lowering across types, expressions, conditions, and opt levels.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn hir_to_llvm_mlir_comprehensive_features() -> Result<()> {
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. exit.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 C-TEN VALUE 10.
01 WS-STR PIC X(8) VALUE "  HI  ".
01 WS-ZERO PIC X(4) VALUE ZEROS.
01 WS-SP PIC X(4) VALUE SPACES.
01 WS-HI PIC X(2) VALUE HIGH-VALUES.
01 WS-LO PIC X(2) VALUE LOW-VALUES.
01 WS-QT PIC X(2) VALUE QUOTES.
01 WS-AL PIC X(4) VALUE ALL "AB".
01 WS-B1 PIC S9(2) COMP VALUE -3.
01 WS-BZ PIC S9(2) COMP VALUE ZERO.
01 WS-U1 PIC 9(2) COMP-5 VALUE 4.
01 WS-B2 PIC S9(4) COMP VALUE -12.
01 WS-U2 PIC 9(4) COMP VALUE 12.
01 WS-B4 PIC S9(8) COMP-5 VALUE 100.
LOCAL-STORAGE SECTION.
01 LS-TMP PIC X(4) VALUE "".
PROCEDURE DIVISION.
P-ENTRY.
    INITIALIZE RETURN-CODE WS-STR WS-B2.
    ADD 1 TO WS-B2.
    MOVE "ABCD" TO WS-STR.
    MOVE WS-STR TO LS-TMP.
    MOVE "" TO LS-TMP.
    MOVE -5 TO WS-B1.
    MOVE RETURN-CODE TO WS-B1.
    MOVE WS-B1 TO WS-B2.
    MOVE WS-U1 TO WS-U2.
    MOVE WS-B2 TO WS-B4.
    COMPUTE WS-B4 = (WS-B4 + 10 - 2) * 3 / 2.
    COMPUTE RETURN-CODE = -WS-B1.
    IF TRUE
        DISPLAY RETURN-CODE
    ELSE
        GOBACK
    END-IF.
    IF FALSE
        GOBACK RETURNING 3
    ELSE
        DISPLAY +5
        DISPLAY 0.005
    END-IF.
    IF RETURN-CODE = 0 OR (WS-B4 <> 0 AND NOT WS-B4 < 0 AND WS-B4 <= 999 AND WS-B4 > 1 AND WS-B4 >= 1)
        DISPLAY "" WS-STR FUNCTION TRIM(WS-STR)
        DISPLAY WS-B2 UPON SYSERR WITH NO ADVANCING
        DISPLAY 0
        DISPLAY +0.00
        DISPLAY -0.00
        DISPLAY .05
        DISPLAY 123.45
        DISPLAY -0.05
        DISPLAY -5
        DISPLAY ZERO SPACE HIGH-VALUE LOW-VALUE QUOTE ALL "Z"
    END-IF.
    CALL "NESTED-ONE".
    CALL "EXT-MOD".
    EXIT PROGRAM.
    STOP RUN.

    IDENTIFICATION DIVISION.
    PROGRAM-ID. NESTED-ONE.
    PROCEDURE DIVISION.
        GOBACK.
    END PROGRAM NESTED-ONE.
END PROGRAM exit.

IDENTIFICATION DIVISION.
PROGRAM-ID. SIBLING-TWO.
PROCEDURE DIVISION.
    CALL "NESTED-ONE".
    STOP RUN 0.
    IDENTIFICATION DIVISION.
    PROGRAM-ID. NESTED-ONE.
    PROCEDURE DIVISION.
        EXIT PROGRAM.
    END PROGRAM NESTED-ONE.
END PROGRAM SIBLING-TWO.

IDENTIFICATION DIVISION.
PROGRAM-ID. SIBLING-THREE.
PROCEDURE DIVISION.
    STOP RUN.
END PROGRAM SIBLING-THREE.
"#;

    let (sm, interner, hir) = compile_to_hir(src, Dialect::Gnu)?;
    let ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    for opt in [
        OptimizationLevel::O0,
        OptimizationLevel::O1,
        OptimizationLevel::O2,
        OptimizationLevel::O3,
        OptimizationLevel::Os,
    ] {
        let lowered = lower_cobol_to_llvm_mlir(&ctx, &verified, opt, MainEntryMode::OmitMain)?;
        assert!(lowered.to_mlir_text().contains("__coblang_prog_EXIT"));
    }
    Ok(())
}

/// Verifies that newly-implemented Part 5 & M8 Data Division, `MOVE`, `INITIALIZE`, `PICTURE`, arithmetic, and control-flow constructs lower cleanly through `llvm` MLIR!
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn part5_data_move_init_and_arithmetic_lower_cleanly() -> Result<()> {
    let snippets: &[&str] = &[
        "IDENTIFICATION DIVISION.\u{000a}PROGRAM-ID. P.\u{000a}DATA DIVISION.\u{000a}WORKING-STORAGE SECTION.\u{000a}01 BT PIC 1(4) USAGE BIT VALUE B\"1010\".\u{000a}PROCEDURE DIVISION.\u{000a}  ADD 1 TO BT.\u{000a}  DISPLAY BT.\u{000a}  STOP RUN.",
        "IDENTIFICATION DIVISION.\u{000a}PROGRAM-ID. P.\u{000a}DATA DIVISION.\u{000a}WORKING-STORAGE SECTION.\u{000a}01 T PIC X OCCURS 3.\u{000a}01 A PIC X(4) VALUE 'ABCD'.\u{000a}01 B REDEFINES A PIC 9(4).\u{000a}01 G.\u{000a}  05 E PIC X(4) JUSTIFIED RIGHT VALUE 'HI'.\u{000a}  05 K PIC S9(5)V99 COMP-3 VALUE -12.34.\u{000a}  05 ED PIC Z,ZZ9.99.\u{000a}  05 FL COMP-2 VALUE 1.5.\u{000a}  05 PT USAGE POINTER.\u{000a}  05 B8 PIC S9(18) COMP-5 VALUE -9223372036854775808.\u{000a}PROCEDURE DIVISION.\u{000a}MAIN.\u{000a}  PERFORM WORK.\u{000a}  GOBACK.\u{000a}WORK.\u{000a}  INITIALIZE G.\u{000a}  MOVE K TO ED.\u{000a}  ADD 1.5 TO K ROUNDED ON SIZE ERROR DISPLAY 'ERR' NOT ON SIZE ERROR DISPLAY ED END-ADD.\u{000a}  DIVIDE 7 BY 2 GIVING B REMAINDER B8.\u{000a}  IF A(1:2) = 'AB' AND K IS NUMERIC DISPLAY FUNCTION HEX-OF(K) PT FL 1.5E2 (B8 + 1) END-IF.\u{000a}  MOVE FUNCTION TRIM(A) TO T(2).",
        "IDENTIFICATION DIVISION.\u{000a}PROGRAM-ID. P.\u{000a}DATA DIVISION.\u{000a}WORKING-STORAGE SECTION.\u{000a}01 I PIC 9 VALUE 1.\u{000a}PROCEDURE DIVISION.\u{000a}S1 SECTION.\u{000a}P1.\u{000a}  PERFORM UNTIL I > 2\u{000a}    ADD 1 TO I\u{000a}  END-PERFORM.\u{000a}  IF I = 3 NEXT SENTENCE END-IF.\u{000a}  GO TO P2.\u{000a}P2.\u{000a}  DISPLAY I.\u{000a}  EXIT PARAGRAPH.\u{000a}P3.\u{000a}  STOP RUN.",
    ];
    let ctx = CobolMlirContext::new();
    for &src in snippets {
        let (sm, interner, hir) = compile_to_hir(src, Dialect::Gnu)?;
        let cobol_mod = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
        let llvm_mod = lower_cobol_to_llvm_mlir(
            &ctx,
            &cobol_mod,
            OptimizationLevel::O1,
            MainEntryMode::EmitMain,
        )?;
        assert!(llvm_mod.to_mlir_text().contains("coblang_rt_"));
    }
    Ok(())
}

/// Verifies that every unimplemented M5–M20 construct returns `CoblangError::UnimplementedFeature` cleanly.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn unimplemented_hir_constructs_return_clean_feature_errors() -> Result<()> {
    let ctx = CobolMlirContext::new();
    for &src in unimplemented_data_snippets()
        .iter()
        .chain(unimplemented_proc_snippets())
    {
        let (sm, interner, hir) = compile_to_hir(src, Dialect::Gnu)?;
        let res = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner);
        assert!(
            matches!(res, Err(CoblangError::UnimplementedFeature { .. })),
            "expected UnimplementedFeature for:\u{000a}{src}\u{000a}got: {res:?}"
        );
    }
    Ok(())
}

/// Exercises synthetic HIR and `lower_to_llvm` edge branches (`empty HirModule`, `PassManager` failure, unterminated `cobol.program`, empty `DISPLAY`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn synthetic_hir_and_llvm_lowering_edge_branches() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let sm = SourceMap::new();
    let mut interner = SymbolInterner::new();

    // 1. Empty `HirModule` -> `CoblangError::HirLowering`.
    let empty_hir = ResolvedHirModule(coblang_hir::HirModule::default());
    assert!(matches!(
        lower_hir_to_cobol_mlir(&ctx, &empty_hir, &sm, &interner),
        Err(CoblangError::HirLowering { .. })
    ));

    // 2. Storage-only `VerifiedCobolMlirModule` (`primary_prog_sym == None`) + unterminated `cobol.program` + empty `cobol.display`.
    let loc = ctx.unknown_location();
    let st_only = Module::new(loc);
    let _ignored = st_only.body().append_operation(melior::dialect::func::func(
        ctx.raw(),
        StringAttribute::new(ctx.raw(), "__ext_noop"),
        melior::ir::attribute::TypeAttribute::new(
            melior::ir::r#type::FunctionType::new(ctx.raw(), &[], &[]).into(),
        ),
        Region::new(),
        &[(
            Identifier::new(ctx.raw(), "sym_visibility"),
            StringAttribute::new(ctx.raw(), "private").into(),
        )],
        loc,
    ));
    let _ignored = st_only.body().append_operation(
        CobolStorageOp {
            sym_name: "__rc_edge",
            storage_kind: StorageKind::Working,
            byte_size: 4,
            alignment: 4,
            init_bytes: &[0, 0, 0, 0],
        }
        .build(&ctx, loc)?,
    );
    let verified_st = verify_cobol_module(st_only)?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified_st,
        OptimizationLevel::O0,
        MainEntryMode::EmitMain,
    )?;

    let m_unterm = Module::new(loc);
    let _ignored = m_unterm.body().append_operation(
        CobolStorageOp {
            sym_name: "__rc_u",
            storage_kind: StorageKind::Working,
            byte_size: 4,
            alignment: 4,
            init_bytes: &[0, 0, 0, 0],
        }
        .build(&ctx, loc)?,
    );
    let reg = Region::new();
    let blk = reg.append_block(Block::new(&[]));
    let _ignored = blk.append_operation(
        CobolDisplayOp {
            ptr_len_pairs: &[],
            item_kinds: &[],
            item_scales: &[],
            device: OutputDevice::Stdout,
            advancing: LineAdvancing::NoAdvancing,
        }
        .build(&ctx, loc)?,
    );
    let _ignored = blk.append_operation(
        CobolPerformRangeOp {
            start_proc: 99,
            end_proc: 99,
        }
        .build(&ctx, loc)?,
    );
    let _ignored = m_unterm.body().append_operation(
        CobolProgramOp {
            sym_name: String::from("__cobol_proc_U_0"),
            raw_c_alias: String::new(),
            rc_slot_sym: String::from("__rc_u"),
            initial_state: InitialStateMode::Retained,
            recursivity: RecursivityMode::NonRecursive,
            entry_convention: EntryConventionMode::Cobol,
            body: reg,
        }
        .build(&ctx, loc)?,
    );
    let verified_u = verify_cobol_module(m_unterm)?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified_u,
        OptimizationLevel::O0,
        MainEntryMode::OmitMain,
    )?;

    synthetic_hir_remaining_unimpl_edges(&ctx, &sm, &mut interner)
}

/// Verifies `run_llvm_lowering_pipeline` returns `CoblangError::MlirPassExecution` on invalid ops.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn llvm_lowering_pipeline_pass_failure_coverage() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let loc = ctx.unknown_location();
    let mut bad_pm_mod = Module::new(loc);
    let broken = finish_op_build(OperationBuilder::new("arith.addi", loc), "arith.addi")?;
    let _ignored = bad_pm_mod.body().append_operation(broken);
    let pm_err = coblang_mlir::lower_to_llvm::run_llvm_lowering_pipeline(
        &ctx,
        &mut bad_pm_mod,
        OptimizationLevel::O0,
    );
    assert!(matches!(
        pm_err,
        Err(CoblangError::MlirPassExecution { .. })
    ));
    Ok(())
}

/// Exercises all `opt_fastpath::try_classify_fast_move` branches (`FigurativeFill`, `DirectCopyPad`, overlap, subscripts, refmod, `Justified::Right`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn opt_fastpath_move_matrix_coverage() -> Result<()> {
    use coblang_common::{DataItemId, DigitCount, ScaleFactor};
    use coblang_hir::{
        BlankZeroSpec, DynamicOdoPresence, ExceptionCheckMask, HirConstValue, HirDecimalSign,
        HirExpr, HirPlace, HirProgramFormatting, HirType, JustifiedSpec, NumericSignSpec,
    };
    use coblang_mlir::opt_fastpath::{FastMovePlan, try_classify_fast_move};

    let sp = SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::new(1),
        ExpansionId::ROOT,
    );
    let mut interner = SymbolInterner::new();
    let z_sym = interner.intern("0")?;
    let fmt = HirProgramFormatting::default();
    let (r0, r1) = (DataItemId::new(0), DataItemId::new(1));
    let mk_place = |ty: HirType| HirPlace {
        item: r0,
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: ty,
        check_mask: ExceptionCheckMask::default(),
        span: sp,
    };
    let z_expr = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: z_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    };
    let dst_a4 = mk_place(HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    });
    let dst_sub = HirPlace {
        subscripts: vec![(z_expr.clone(), 1)],
        ..dst_a4.clone()
    };
    let dst_rm = HirPlace {
        refmod: Some(coblang_hir::HirRefMod {
            offset: Box::new(z_expr),
            length: None,
        }),
        ..dst_a4.clone()
    };
    let dst_right = mk_place(HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Right,
    });
    let dst_zlen = mk_place(HirType::Alphanumeric {
        byte_len: 0,
        justified: JustifiedSpec::Left,
    });
    let dst_num = mk_place(HirType::ZonedDecimal {
        digits: DigitCount::ONE,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let dst_grp = mk_place(HirType::Group {
        static_byte_len: 4,
        odo_presence: DynamicOdoPresence::StaticSize,
    });
    let lit_ab = HirExpr::Const {
        value: HirConstValue::Bytes(vec![b'A', b'B']),
        span: sp,
    };

    for bad_dst in [&dst_rm, &dst_right, &dst_num] {
        assert!(try_classify_fast_move(&lit_ab, bad_dst, None, r0, fmt).is_none());
    }
    for ok_dst in [&dst_sub, &dst_zlen, &dst_grp] {
        assert!(matches!(
            try_classify_fast_move(&lit_ab, ok_dst, None, r0, fmt),
            Some(FastMovePlan::DirectCopyPad { .. })
        ));
    }
    let src_pl = HirExpr::Place(dst_a4.clone());
    assert!(try_classify_fast_move(&src_pl, &dst_a4, Some(r0), r0, fmt).is_none());
    assert!(try_classify_fast_move(&src_pl, &dst_a4, Some(r1), r0, fmt).is_some());
    for bad_sp in [dst_rm, mk_place(HirType::Pointer)] {
        assert!(
            try_classify_fast_move(&HirExpr::Place(bad_sp), &dst_a4, Some(r1), r0, fmt).is_none()
        );
    }
    Ok(())
}

/// Exercises `opt_fastpath::try_classify_fast_move` figurative and non-literal source branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn opt_fastpath_move_figurative_coverage() -> Result<()> {
    use coblang_common::{DataItemId, ScaleFactor};
    use coblang_hir::{
        ExceptionCheckMask, HirConstValue, HirDecimalSign, HirExpr, HirFigurative, HirPlace,
        HirProgramFormatting, HirType, JustifiedSpec,
    };
    use coblang_mlir::opt_fastpath::{FastMovePlan, try_classify_fast_move};

    let sp = SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::new(1),
        ExpansionId::ROOT,
    );
    let mut interner = SymbolInterner::new();
    let z_sym = interner.intern("0")?;
    let fmt = HirProgramFormatting::default();
    let r0 = DataItemId::new(0);
    let dst_a4 = HirPlace {
        item: r0,
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        },
        check_mask: ExceptionCheckMask::default(),
        span: sp,
    };
    let z_expr = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: z_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    };
    for fig in [
        HirFigurative::Space,
        HirFigurative::Zero,
        HirFigurative::LowValue,
        HirFigurative::Null,
        HirFigurative::HighValue,
        HirFigurative::Quote,
        HirFigurative::All(vec![b'Z']),
    ] {
        let fe = HirExpr::Const {
            value: HirConstValue::Figurative(fig),
            span: sp,
        };
        assert!(matches!(
            try_classify_fast_move(&fe, &dst_a4, None, r0, fmt),
            Some(FastMovePlan::FigurativeFill { .. })
        ));
    }
    let multi = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::All(vec![b'A', b'B'])),
        span: sp,
    };
    for bad_src in [multi, z_expr.clone(), HirExpr::Neg(Box::new(z_expr))] {
        assert!(try_classify_fast_move(&bad_src, &dst_a4, None, r0, fmt).is_none());
    }
    Ok(())
}

/// Exercises `opt_fastpath` destination target rules, scaling, and `hardware_bounds`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn opt_fastpath_int_targets_and_scaling_coverage() -> Result<()> {
    use coblang_common::ScaleFactor;
    use coblang_hir::{
        BinaryEndianness, HirConstValue, HirDecimalSign, HirExpr, HirPlace, HirRounding, HirType,
        Signedness, TruncationPolicy,
    };
    use coblang_mlir::opt_fastpath::try_classify_fast_int_arith;

    let sp = SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::new(1),
        ExpansionId::ROOT,
    );
    let mut interner = SymbolInterner::new();
    let s_nat_full = (
        Signedness::Signed,
        BinaryEndianness::Native,
        TruncationPolicy::FullBinaryRange,
    );
    let s_nat_pic = (
        Signedness::Signed,
        BinaryEndianness::Native,
        TruncationPolicy::TruncateToPic,
    );
    let s_be_full = (
        Signedness::Signed,
        BinaryEndianness::BigEndian,
        TruncationPolicy::FullBinaryRange,
    );
    let s4 = mk_fast_bin_place((4, 9, 0), s_nat_full, sp)?;
    let s4_sc2 = mk_fast_bin_place((4, 9, 2), s_nat_pic, sp)?;
    let s4_sc38 = mk_fast_bin_place((4, 9, 38), s_nat_full, sp)?;
    let s4_neg37 = mk_fast_bin_place((4, 9, -37), s_nat_full, sp)?;

    let (sym_5, sym_500) = (interner.intern("5")?, interner.intern("500")?);
    let c5 = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: sym_5,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::Negative,
        },
        span: sp,
    };
    let c5_exact = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: sym_500,
            scale: ScaleFactor::try_new(2)?,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    };
    assert!(try_classify_fast_int_arith(&[], &c5, &interner).is_none());
    assert!(
        try_classify_fast_int_arith(&[(s4.clone(), HirRounding::NearestEven)], &c5, &interner)
            .is_none()
    );
    let s4_rm = HirPlace {
        refmod: Some(coblang_hir::HirRefMod {
            offset: Box::new(c5.clone()),
            length: None,
        }),
        ..s4.clone()
    };
    for bad_dst in [
        s4_rm,
        mk_fast_bin_place((16, 35, 0), s_nat_full, sp)?,
        mk_fast_bin_place((4, 9, 0), s_be_full, sp)?,
        mk_fast_bin_place((8, 38, 0), s_nat_full, sp)?,
        HirPlace {
            effective_ty: HirType::Pointer,
            ..s4.clone()
        },
    ] {
        assert!(
            try_classify_fast_int_arith(&[(bad_dst, HirRounding::Truncate)], &c5, &interner)
                .is_none()
        );
    }
    let tgt_sc2 = [(s4_sc2.clone(), HirRounding::Truncate)];
    assert!(
        try_classify_fast_int_arith(&tgt_sc2, &HirExpr::Place(s4_sc2.clone()), &interner).is_some()
    );
    assert!(try_classify_fast_int_arith(&tgt_sc2, &c5, &interner).is_some());
    assert!(
        try_classify_fast_int_arith(&[(s4.clone(), HirRounding::Truncate)], &c5_exact, &interner)
            .is_some()
    );
    assert!(
        try_classify_fast_int_arith(
            &[(s4, HirRounding::Truncate)],
            &HirExpr::Place(s4_sc2),
            &interner
        )
        .is_none()
    );
    assert!(
        try_classify_fast_int_arith(&[(s4_sc38, HirRounding::Truncate)], &c5, &interner).is_none()
    );
    assert!(try_classify_fast_int_arith(&tgt_sc2, &HirExpr::Place(s4_neg37), &interner).is_none());
    Ok(())
}

/// Exercises `opt_fastpath::lower_fast_int_expr` expression & 63-bit multiplication rules.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn opt_fastpath_int_expr_and_mul_coverage() -> Result<()> {
    use coblang_common::ScaleFactor;
    use coblang_hir::{
        BinaryEndianness, HirBinOp, HirConstValue, HirExpr, HirFigurative, HirPlace, HirRounding,
        HirType, Signedness, TruncationPolicy,
    };
    use coblang_mlir::opt_fastpath::try_classify_fast_int_arith;

    let sp = SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::new(1),
        ExpansionId::ROOT,
    );
    let mut interner = SymbolInterner::new();
    let s_nat_full = (
        Signedness::Signed,
        BinaryEndianness::Native,
        TruncationPolicy::FullBinaryRange,
    );
    let s4 = mk_fast_bin_place((4, 9, 0), s_nat_full, sp)?;
    let s4_sc2 = mk_fast_bin_place((4, 9, 2), s_nat_full, sp)?;

    let (sym_5, sym_bad) = (interner.intern("5")?, interner.intern("bad")?);
    let sym_huge = interner.intern("99999999999999999999999999")?;
    let c5 = mk_dec_expr(sym_5, ScaleFactor::ZERO, sp);
    let s4_rm = HirPlace {
        refmod: Some(coblang_hir::HirRefMod {
            offset: Box::new(c5.clone()),
            length: None,
        }),
        ..s4.clone()
    };
    let tgt0 = [(s4.clone(), HirRounding::Truncate)];
    let tgt_sc2 = [(s4_sc2, HirRounding::Truncate)];

    let s16_p = mk_fast_bin_place((16, 35, 0), s_nat_full, sp)?;
    for bad_e in [
        HirExpr::Place(s4_rm),
        HirExpr::Place(s16_p),
        HirExpr::Place(HirPlace {
            effective_ty: HirType::Pointer,
            ..s4.clone()
        }),
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Space),
            span: sp,
        },
        mk_dec_expr(sym_5, ScaleFactor::try_new(2)?, sp),
        mk_dec_expr(sym_bad, ScaleFactor::ZERO, sp),
        mk_dec_expr(sym_huge, ScaleFactor::ZERO, sp),
        HirExpr::Neg(Box::new(HirExpr::LengthOf(s4.clone()))),
        HirExpr::Binary {
            op: HirBinOp::Pow,
            lhs: Box::new(c5.clone()),
            rhs: Box::new(c5.clone()),
            span: sp,
        },
        HirExpr::LengthOf(s4),
    ] {
        assert!(try_classify_fast_int_arith(&tgt0, &bad_e, &interner).is_none());
    }
    let div_e = HirExpr::Binary {
        op: HirBinOp::Div,
        lhs: Box::new(c5.clone()),
        rhs: Box::new(c5),
        span: sp,
    };
    assert!(try_classify_fast_int_arith(&tgt_sc2, &div_e, &interner).is_none());
    Ok(())
}

/// Exercises `opt_fastpath` 63-bit leaf multiplication safety rules.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn opt_fastpath_int_63bit_mul_coverage() -> Result<()> {
    use coblang_common::ScaleFactor;
    use coblang_hir::{
        BinaryEndianness, HirBinOp, HirConstValue, HirExpr, HirFigurative, HirRounding, Signedness,
        TruncationPolicy,
    };
    use coblang_mlir::opt_fastpath::try_classify_fast_int_arith;

    let sp = SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::new(1),
        ExpansionId::ROOT,
    );
    let mut interner = SymbolInterner::new();
    let s_nat_full = (
        Signedness::Signed,
        BinaryEndianness::Native,
        TruncationPolicy::FullBinaryRange,
    );
    let u_nat_full = (
        Signedness::Unsigned,
        BinaryEndianness::Native,
        TruncationPolicy::FullBinaryRange,
    );
    let s4 = mk_fast_bin_place((4, 9, 0), s_nat_full, sp)?;
    let s4_sc2 = mk_fast_bin_place((4, 9, 2), s_nat_full, sp)?;
    let u8_p = mk_fast_bin_place((8, 18, 0), u_nat_full, sp)?;
    let s8_p = mk_fast_bin_place((8, 18, 0), s_nat_full, sp)?;
    let c5 = mk_dec_expr(interner.intern("5")?, ScaleFactor::ZERO, sp);
    let tgt0 = [(s4.clone(), HirRounding::Truncate)];
    let tgt_sc2 = [(s4_sc2, HirRounding::Truncate)];

    let c_big = mk_dec_expr(interner.intern("5000000000")?, ScaleFactor::ZERO, sp);
    let add_c5 = HirExpr::Binary {
        op: HirBinOp::Add,
        lhs: Box::new(c5.clone()),
        rhs: Box::new(c_big),
        span: sp,
    };
    for bad_lhs in [HirExpr::Place(u8_p), add_c5] {
        let m = HirExpr::Binary {
            op: HirBinOp::Mul,
            lhs: Box::new(bad_lhs),
            rhs: Box::new(c5.clone()),
            span: sp,
        };
        assert!(try_classify_fast_int_arith(&tgt0, &m, &interner).is_none());
    }
    let mul_c5 = HirExpr::Binary {
        op: HirBinOp::Mul,
        lhs: Box::new(c5.clone()),
        rhs: Box::new(c5),
        span: sp,
    };
    assert!(try_classify_fast_int_arith(&tgt_sc2, &mul_c5, &interner).is_none());
    let zero_c = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Zero),
        span: sp,
    };
    let neg_mul = HirExpr::Binary {
        op: HirBinOp::Mul,
        lhs: Box::new(HirExpr::Place(s8_p.clone())),
        rhs: Box::new(HirExpr::Neg(Box::new(HirExpr::Neg(Box::new(
            HirExpr::Neg(Box::new(HirExpr::Neg(Box::new(HirExpr::Neg(Box::new(
                zero_c.clone(),
            )))))),
        ))))),
        span: sp,
    };
    assert!(try_classify_fast_int_arith(&tgt0, &neg_mul, &interner).is_none());
    for ok_lhs in [s8_p, s4] {
        let m = HirExpr::Binary {
            op: HirBinOp::Mul,
            lhs: Box::new(HirExpr::Place(ok_lhs)),
            rhs: Box::new(zero_c.clone()),
            span: sp,
        };
        assert!(try_classify_fast_int_arith(&tgt0, &m, &interner).is_some());
    }
    Ok(())
}

/// Exercises `storage_init` formatting conventions, type alignments, scientific parsing, and `format_hir_decimal_ascii`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn storage_init_helpers_and_scientific_coverage() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_hir::{
        BinaryEndianness, BlankZeroSpec, FloatBinaryWidth, FloatDecimalWidth, HirConstValue,
        HirDecimalSign, HirProgramFormatting, HirSignConvention, HirType, NumericSignSpec,
        Signedness, TruncationPolicy,
    };
    use coblang_mlir::storage_init::{
        encode_const_into_slice, format_hir_decimal_ascii, make_runtime_field_spec,
        parse_scientific_or_decimal, required_type_alignment,
    };

    for sc in [
        HirSignConvention::AsciiGnu,
        HirSignConvention::EbcdicOverpunch,
        HirSignConvention::IbmMainframe,
    ] {
        let fmt = HirProgramFormatting {
            sign_convention: sc,
            ..HirProgramFormatting::default()
        };
        let _ignored = make_runtime_field_spec(HirType::Pointer, fmt);
    }

    assert_eq!(required_type_alignment(&HirType::Bit { bit_len: 4 }), 1);
    for bw in [1_u8, 2, 3, 6, 16] {
        let ty = HirType::BinaryInt {
            byte_width: bw,
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        };
        assert!(required_type_alignment(&ty) >= 1);
    }
    for fty in [
        FloatBinaryWidth::Bits32,
        FloatBinaryWidth::Bits64,
        FloatBinaryWidth::Bits128,
    ] {
        assert!(required_type_alignment(&HirType::FloatBinary { width: fty }) >= 4);
    }
    for dty in [FloatDecimalWidth::Decimal64, FloatDecimalWidth::Decimal128] {
        assert!(required_type_alignment(&HirType::FloatDecimal { width: dty }) >= 8);
    }

    assert!(parse_scientific_or_decimal("1.25E2").is_ok());
    for bad_s in ["badE2", "bad"] {
        assert!(parse_scientific_or_decimal(bad_s).is_err());
    }
    assert_eq!(
        format_hir_decimal_ascii("", ScaleFactor::ZERO, HirDecimalSign::UnsignedOrEmbedded),
        "0"
    );
    assert_eq!(
        format_hir_decimal_ascii("5", ScaleFactor::try_new(3)?, HirDecimalSign::Negative),
        "-0.005"
    );

    let mut interner = SymbolInterner::new();
    let (z0, empty_s) = (interner.intern("00")?, interner.intern("")?);
    let zd_ty = HirType::ZonedDecimal {
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::EmbeddedTrailing,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let zd_spec = make_runtime_field_spec(zd_ty, HirProgramFormatting::default());
    let mut slice = [0_u8; 2];
    let neg0 = HirConstValue::Decimal {
        text: z0,
        scale: ScaleFactor::ZERO,
        sign: HirDecimalSign::Negative,
    };
    encode_const_into_slice(&neg0, &mut slice, &zd_spec.desc, &interner)?;
    assert_eq!(&slice, b"0p");
    let ptr_spec = make_runtime_field_spec(HirType::Pointer, HirProgramFormatting::default());
    encode_const_into_slice(&neg0, &mut [0; 8], &ptr_spec.desc, &interner)?;
    for txt in [z0, empty_s] {
        let pos = HirConstValue::Decimal {
            text: txt,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        };
        encode_const_into_slice(&pos, &mut slice, &zd_spec.desc, &interner)?;
    }
    Ok(())
}

/// Exercises `.bss` > 64 KiB, `INITIALIZE TO VALUE` with inherited group `VALUE`, `RefMod` init, and fast `i128` arithmetic.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn part5_full_pipeline_fast_int_bss_and_cond_coverage() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. P5FULL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 BIG-BSS.
   05 BIG-HDR PIC X(5) VALUE "HELLO".
   05 BIG-PAD PIC X(100) OCCURS 700.
01 BIG-BSS-2.
   05 BIG-PAD-2 PIC X(100) OCCURS 700.
01 GRP-VAL VALUE "ABCD".
   05 GV-1 PIC X(2).
   05 GV-2 PIC X(2).
01 FAST-BINS.
   05 B1-S BINARY-CHAR SIGNED VALUE -2.
   05 B1-U BINARY-CHAR UNSIGNED VALUE 2.
   05 B2-S BINARY-SHORT SIGNED VALUE -10.
   05 B2-U BINARY-SHORT UNSIGNED VALUE 10.
   05 B4-TR PIC 9(4) BINARY VALUE 12.
   05 B8-S BINARY-DOUBLE SIGNED VALUE 100.
   05 B16-S PIC S9(30) COMP-5 VALUE 1.
   05 ZD-NEG PIC S9(3) VALUE -0.
   05 A-STR PIC X(6) VALUE " abCD ".
PROCEDURE DIVISION.
MAIN-P.
    ADD B1-S TO B2-S ON SIZE ERROR DISPLAY "SE" NOT ON SIZE ERROR DISPLAY "OK" END-ADD.
    SUBTRACT B1-U FROM B2-U.
    MULTIPLY 3 BY B4-TR ON SIZE ERROR CONTINUE END-MULTIPLY.
    DIVIDE 2 INTO B8-S ON SIZE ERROR CONTINUE NOT ON SIZE ERROR DISPLAY "OK" END-DIVIDE.
    DIVIDE 2 INTO B8-S.
    COMPUTE B8-S = - B2-S + (B1-S * 4) - (B2-U / 2).
    COMPUTE B8-S = B8-S + 1 ON SIZE ERROR DISPLAY "SE" NOT ON SIZE ERROR DISPLAY "OK" END-COMPUTE.
    ADD 0 TO ZD-NEG.
    COMPUTE ZD-NEG = - ZD-NEG + LENGTH OF A-STR + 1.5E1 - 2 ** 2.
    MOVE (B2-S + 1) TO ZD-NEG.
    MOVE 123 TO A-STR.
    MOVE ALL "Z" TO A-STR.
    MOVE ALL "XY" TO A-STR.
    MOVE FUNCTION TRIM(A-STR "LEADING") TO GV-1.
    MOVE FUNCTION TRIM(A-STR "TRAILING") TO GV-2.
    MOVE FUNCTION TRIM(A-STR "BOTH") TO GV-2.
    INITIALIZE GRP-VAL WITH FILLER ALL TO VALUE.
    INITIALIZE A-STR(1:2).
    INITIALIZE FAST-BINS REPLACING NUMERIC BY 1 ALPHANUMERIC BY "Q".
    INITIALIZE FAST-BINS REPLACING NUMERIC BY 1.
    IF A-STR IS ALPHABETIC OR A-STR IS ALPHABETIC-LOWER OR A-STR IS ALPHABETIC-UPPER
        DISPLAY "CLASS" UPON SYSERR WITH NO ADVANCING
    END-IF.
    IF ZD-NEG = ZERO AND ZERO <= ZD-NEG AND ZD-NEG <> 5 AND ZD-NEG < 9 AND ZD-NEG > -9 AND ZD-NEG >= -9
        DISPLAY ZERO SPACE HIGH-VALUE LOW-VALUE QUOTE ALL "!" 1.5E1 LENGTH OF GV-1 FUNCTION TRIM(GV-1)
    END-IF.
    STOP RUN RETURNING B2-S.
"#;
    let ctx = CobolMlirContext::new();
    let (sm, interner, hir) = compile_to_hir(src, Dialect::Gnu)?;
    let cobol_mod = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let llvm_mod = lower_cobol_to_llvm_mlir(
        &ctx,
        &cobol_mod,
        OptimizationLevel::O0,
        MainEntryMode::EmitMain,
    )?;
    assert!(llvm_mod.to_mlir_text().contains("__cobol_bss_guard_"));
    Ok(())
}

/// Exercises `COMP-5` inline `i128` fast-path arithmetic, all 8 rounding modes, `DIVIDE ... REMAINDER ... ON SIZE ERROR`, 2D `OCCURS`, and `JUSTIFIED RIGHT` moves.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn fast_int_comp5_rounding_and_cond_pipeline_coverage() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. COMP5FAST.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 C78-FIVE VALUE 5.
01 COMP5-BINS.
   05 C1-S PIC S9(2) COMP-5 VALUE -2.
   05 C1-U PIC 9(2) COMP-5 VALUE 2.
   05 C2-S PIC S9(4) COMP-5 VALUE -0.
   05 C2-SC PIC S9(2)V9(2) COMP-5 VALUE 1.25.
   05 C4-S PIC S9(9) COMP-5 VALUE 100.
   05 C8-S PIC S9(18) COMP-5 VALUE 1000.
   05 ZD-A PIC S9(4) VALUE 10.
   05 ZD-B PIC S9(4) VALUE 20.
   05 JR-STR PIC X(4) JUSTIFIED RIGHT.
   05 A-STR PIC X(6) VALUE "ABCDEF".
01 NEST-GRP.
   05 FILLER PIC X VALUE "F".
   05 SUB-GRP.
      10 SUB-ITEM PIC X VALUE "S".
         88 IS-S VALUE "S".
   05 R-ORIG PIC X(2) VALUE "OR".
   05 R-ALIAS REDEFINES R-ORIG PIC X(2).
01 MAT-2D.
   05 M-ROW OCCURS 2.
      10 M-COL PIC X(2) OCCURS 2 VALUE "XY".
PROCEDURE DIVISION.
MAIN-P.
    ADD C1-S TO C2-S ON SIZE ERROR DISPLAY "SE" NOT ON SIZE ERROR CONTINUE END-ADD.
    SUBTRACT 5 FROM C1-U.
    COMPUTE C8-S = - C4-S + (C2-S * 3) - (C4-S / 2) ON SIZE ERROR DISPLAY "SE" NOT ON SIZE ERROR DISPLAY "OK" END-COMPUTE.
    COMPUTE ZD-A = - ZD-A.
    ADD 1 TO ZD-A ZD-B.
    ADD 1 TO ZD-A ROUNDED MODE IS NEAREST-EVEN.
    ADD 1 TO ZD-A ROUNDED MODE IS NEAREST-TOWARD-ZERO.
    ADD 1 TO ZD-A ROUNDED MODE IS PROHIBITED.
    ADD 1 TO ZD-A ROUNDED MODE IS TOWARD-GREATER.
    ADD 1 TO ZD-A ROUNDED MODE IS TOWARD-LESSER.
    ADD 1 TO ZD-A ROUNDED MODE IS AWAY-FROM-ZERO.
    DIVIDE 7 BY 2 GIVING ZD-A REMAINDER ZD-B ON SIZE ERROR DISPLAY "DSE" NOT ON SIZE ERROR CONTINUE END-DIVIDE.
    PERFORM DISPLAY C78-FIVE END-PERFORM.
    MOVE SPACES TO A-STR.
    MOVE A-STR(2:) TO JR-STR.
    MOVE ZERO TO JR-STR.
    MOVE SPACE TO JR-STR.
    MOVE HIGH-VALUE TO JR-STR.
    MOVE LOW-VALUE TO JR-STR.
    MOVE QUOTE TO JR-STR.
    MOVE ALL "K" TO JR-STR.
    MOVE -12 TO A-STR.
    MOVE 1.25 TO A-STR.
    MOVE 1.5E1 TO A-STR.
    INITIALIZE NEST-GRP.
    INITIALIZE MAT-2D.
    IF (C2-S + 1) > 0 AND FUNCTION TRIM(A-STR) = "AB"
        STOP RUN RETURNING C8-S
    END-IF.
    IF C1-U > 0
        STOP RUN RETURNING C1-U
    END-IF.
    IF C2-S > 0
        STOP RUN RETURNING C2-S
    END-IF.
    IF C2-SC > 0
        STOP RUN RETURNING C2-SC
    END-IF.
    IF ZD-B > 0
        STOP RUN RETURNING A-STR(1:1)
    END-IF.
    IF ZD-A = 999
        STOP RUN RETURNING 1.5
    END-IF.
    STOP RUN RETURNING 99999999999999999999999.
"#;
    let ctx = CobolMlirContext::new();
    let (sm, interner, hir) = compile_to_hir(src, Dialect::Gnu)?;
    let cobol_mod = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &cobol_mod,
        OptimizationLevel::O0,
        MainEntryMode::EmitMain,
    )?;
    Ok(())
}

/// Exercises native-endian `PicModulo` fast-int bounds, 128-bit `emit_i128_const`, and synthetic HIR `storage_init` / `lower_from_hir` edges.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn synthetic_hir_128bit_cycles_and_unimpl_coverage() -> Result<()> {
    use coblang_common::{DataItemId, DigitCount, LevelNumber, ScaleFactor, ScopeId};
    use coblang_hir::{
        BinaryEndianness, ExceptionCheckMask, HirConstValue, HirDataItem, HirExpr, HirOccursDim,
        HirPlace, HirRounding, HirStmt, HirStorageSection, HirType, Signedness, TruncationPolicy,
    };

    let ctx = CobolMlirContext::new();
    let (sm, mut interner, base_prog) = empty_hir_template()?;
    let ok_sp = base_prog.span;
    let sr_sym = interner.intern("SORT-RETURN")?;
    let c0_sym = interner.intern("0")?;

    let b8_pic20 = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(20)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::TruncateToPic,
    };
    let dim10k = HirOccursDim {
        min: 10_000,
        max: 10_000,
        depending_on: None,
        element_byte_stride: 8,
        keys: Vec::new(),
        indexed_by: Vec::new(),
    };
    let item0 = HirDataItem {
        id: DataItemId::new(0),
        scope: ScopeId::new(0),
        name: None,
        level: LevelNumber::parse(77)?,
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty: b8_pic20.clone(),
        byte_offset: ByteOffset::ZERO,
        total_byte_size: 80_000,
        dimensions: vec![dim10k],
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span: ok_sp,
    };
    let sr_item = HirDataItem {
        id: DataItemId::new(1),
        name: Some(sr_sym),
        section: HirStorageSection::SpecialRegister,
        total_byte_size: 8,
        dimensions: Vec::new(),
        ..item0.clone()
    };
    let pl0 = HirPlace {
        item: DataItemId::new(0),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: b8_pic20,
        check_mask: ExceptionCheckMask::default(),
        span: ok_sp,
    };
    let c0_val = HirConstValue::Decimal {
        text: c0_sym,
        scale: ScaleFactor::ZERO,
        sign: coblang_hir::HirDecimalSign::UnsignedOrEmbedded,
    };
    let mut p_ok = base_prog;
    p_ok.data_items = vec![item0, sr_item];
    p_ok.entry_statements = vec![
        HirStmt::AssignArith {
            targets: vec![(pl0.clone(), HirRounding::Truncate)],
            expr: HirExpr::Const {
                value: c0_val,
                span: ok_sp,
            },
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: ok_sp,
        },
        HirStmt::AssignArith {
            targets: vec![(pl0.clone(), HirRounding::NearestEven)],
            expr: HirExpr::Const {
                value: HirConstValue::Bytes(vec![b'7']),
                span: ok_sp,
            },
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: ok_sp,
        },
        HirStmt::Move {
            src: HirExpr::Const {
                value: HirConstValue::Figurative(coblang_hir::HirFigurative::Null),
                span: ok_sp,
            },
            dst: pl0,
            span: ok_sp,
        },
    ];
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &single_prog_mod(p_ok), &sm, &interner)?;
    Ok(())
}

/// Exercises `is_item_under_redefines` (`Renames66`, `stop_parent`, cycles, missing parent), `hardware_bounds`, and ODO `validate_item_flags`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn storage_init_redefines_cycles_and_odo_coverage() -> Result<()> {
    use coblang_common::{DataItemId, LevelNumber, ScopeId};
    use coblang_hir::{HirDataItem, HirOccursDim, HirStorageSection, HirType, Signedness};
    use coblang_mlir::opt_fastpath::hardware_bounds;
    use coblang_mlir::storage_init::{build_program_storage_plan, is_item_under_redefines};

    for bw in [1_u8, 2, 4, 8] {
        assert!(hardware_bounds(bw, Signedness::Signed).is_some());
        assert!(hardware_bounds(bw, Signedness::Unsigned).is_some());
    }
    assert!(hardware_bounds(3, Signedness::Signed).is_none());

    let (sm, interner, hir) = compile_to_hir(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        Dialect::Gnu,
    )?;
    let base_prog = hir
        .0
        .programs
        .first()
        .cloned()
        .ok_or_else(|| CoblangError::HirLowering {
            construct: coblang_common::HirConstructKind::ProgramUnit,
            location: coblang_common::SourceLocus::synthetic("<test>"),
            message: String::new(),
        })?;
    let bad_sp = SourceSpan::new(
        FileId::new(99),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let item0 = HirDataItem {
        id: DataItemId::new(0),
        scope: ScopeId::new(0),
        name: None,
        level: LevelNumber::parse(1)?,
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty: HirType::Pointer,
        byte_offset: ByteOffset::ZERO,
        total_byte_size: 8,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span: bad_sp,
    };
    let mut ren66 = item0.clone();
    ren66.level = LevelNumber::Renames66;
    assert!(is_item_under_redefines(
        &ren66,
        None,
        std::slice::from_ref(&ren66)
    ));
    let mut cyc = item0.clone();
    cyc.parent = Some(DataItemId::new(0));
    assert!(!is_item_under_redefines(
        &cyc,
        Some(DataItemId::new(0)),
        std::slice::from_ref(&cyc)
    ));
    assert!(!is_item_under_redefines(
        &cyc,
        None,
        std::slice::from_ref(&cyc)
    ));
    let mut bad_parent = item0.clone();
    bad_parent.parent = Some(DataItemId::new(99));
    assert!(!is_item_under_redefines(
        &bad_parent,
        None,
        std::slice::from_ref(&bad_parent)
    ));

    let mut odo_item = item0.clone();
    odo_item.dimensions = vec![HirOccursDim {
        min: 1,
        max: 5,
        depending_on: Some(DataItemId::new(0)),
        element_byte_stride: 8,
        keys: Vec::new(),
        indexed_by: Vec::new(),
    }];
    let mut p_odo = base_prog.clone();
    p_odo.data_items = vec![odo_item];
    assert!(build_program_storage_plan(&p_odo, "P", &sm, &interner).is_ok());

    let mut based_ok = item0;
    based_ok.section = HirStorageSection::BasedStorage;
    let mut p_based = base_prog;
    p_based.data_items = vec![based_ok];
    assert!(build_program_storage_plan(&p_based, "P", &sm, &interner).is_ok());
    Ok(())
}

/// Exercises `LevelNumber::Renames66` inside a `Group` during `build_program_storage_plan` and `build_serialized_init_plan`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn storage_init_renames_in_group_coverage() -> Result<()> {
    use coblang_common::{DataItemId, LevelNumber, ScopeId};
    use coblang_hir::{HirDataItem, HirStorageSection, HirType};
    use coblang_mlir::storage_init::{build_program_storage_plan, build_serialized_init_plan};

    let (sm, interner, mut p_ren) = empty_hir_template()?;
    let sp = p_ren.span;
    let grp_root = HirDataItem {
        id: DataItemId::new(0),
        scope: ScopeId::new(0),
        name: None,
        level: LevelNumber::parse(1)?,
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty: HirType::Group {
            static_byte_len: 8,
            odo_presence: coblang_hir::DynamicOdoPresence::StaticSize,
        },
        byte_offset: ByteOffset::ZERO,
        total_byte_size: 8,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span: sp,
    };
    let ren_in_grp = HirDataItem {
        id: DataItemId::new(1),
        level: LevelNumber::Renames66,
        parent: Some(DataItemId::new(0)),
        ty: HirType::Pointer,
        ..grp_root.clone()
    };
    p_ren.data_items = vec![grp_root, ren_in_grp];
    let _ignored = build_program_storage_plan(&p_ren, "P", &sm, &interner)?;
    let grp_pl = coblang_hir::HirPlace {
        item: DataItemId::new(0),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: HirType::Pointer,
        check_mask: coblang_hir::ExceptionCheckMask::default(),
        span: sp,
    };
    let _ignored = build_serialized_init_plan(
        &grp_pl,
        coblang_hir::HirInitFiller::IncludeFiller,
        coblang_hir::HirInitValueMode::DefaultCategory,
        &p_ren,
        &interner,
    )?;
    Ok(())
}
