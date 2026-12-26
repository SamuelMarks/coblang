//! Split test slice `mlir_odoslide_and_synthetic_edges` for `mlir_suite`.

use super::*;

/// Exercises remaining unimplemented `Move`, `AssignArith`, and `HirCondition` arms in `lower_from_hir.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn synthetic_hir_cond_and_expr_errors_coverage() -> Result<()> {
    use coblang_common::{DataItemId, LevelNumber, ScopeId};
    use coblang_hir::{
        ExceptionCheckMask, HirCondition, HirDataItem, HirExpr, HirPlace, HirStmt,
        HirStorageSection, HirType, JustifiedSpec,
    };

    let ctx = CobolMlirContext::new();
    let (sm, mut interner, base_prog) = empty_hir_template()?;
    let ok_sp = base_prog.span;
    let (trim_sym, cls_sym, num_sym) = (
        interner.intern("TRIM")?,
        interner.intern("CUSTOM-CLS")?,
        interner.intern("NUMERIC")?,
    );
    let hex_sym = interner.intern("HEX-OF")?;
    let a_ty = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Right,
    };
    let a_item = HirDataItem {
        id: DataItemId::new(0),
        scope: ScopeId::new(0),
        name: None,
        level: LevelNumber::parse(1)?,
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty: a_ty.clone(),
        byte_offset: ByteOffset::ZERO,
        total_byte_size: 4,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span: ok_sp,
    };
    let a_pl = HirPlace {
        item: DataItemId::new(0),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: a_ty,
        check_mask: ExceptionCheckMask::default(),
        span: ok_sp,
    };
    let mk_if = |cond: HirCondition| HirStmt::If {
        cond,
        then_body: Vec::new(),
        else_body: Vec::new(),
        span: ok_sp,
    };
    let call_trim = HirExpr::CallFunction {
        name: trim_sym,
        args: Vec::new(),
        span: ok_sp,
    };
    let call_hex = HirExpr::CallFunction {
        name: hex_sym,
        args: Vec::new(),
        span: ok_sp,
    };
    let bogus_a_pl = HirPlace {
        item: DataItemId::new(999),
        ..a_pl.clone()
    };
    for st in [
        HirStmt::Move {
            src: HirExpr::AddressOf(bogus_a_pl.clone()),
            dst: a_pl.clone(),
            span: ok_sp,
        },
        HirStmt::Move {
            src: call_trim,
            dst: a_pl.clone(),
            span: ok_sp,
        },
        HirStmt::Display {
            operands: vec![call_hex],
            device: coblang_hir::HirDisplayDevice::Stdout,
            advancing: coblang_hir::HirAdvancing::AdvanceLine,
            span: ok_sp,
        },
        mk_if(HirCondition::Omitted {
            item: DataItemId::new(999),
        }),
        mk_if(HirCondition::ClassCheck {
            expr: HirExpr::Place(a_pl),
            class_name: cls_sym,
        }),
        mk_if(HirCondition::ClassCheck {
            expr: HirExpr::AddressOf(bogus_a_pl),
            class_name: num_sym,
        }),
    ] {
        let mut p = base_prog.clone();
        p.data_items = vec![a_item.clone()];
        p.entry_statements = vec![st];
        assert!(lower_hir_to_cobol_mlir(&ctx, &single_prog_mod(p), &sm, &interner).is_err());
    }
    Ok(())
}

/// Exercises remaining unimplemented `Loop` (`WITH TEST AFTER`) and `AssignArith` (`CallFunction`, `Space`, `Concat`) arms.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn synthetic_hir_arith_and_loop_errors_coverage() -> Result<()> {
    use coblang_common::{DataItemId, LevelNumber, ScopeId};
    use coblang_hir::{
        ExceptionCheckMask, HirCondition, HirDataItem, HirExpr, HirPlace, HirRounding, HirStmt,
        HirStorageSection, HirType, JustifiedSpec,
    };

    let ctx = CobolMlirContext::new();
    let (sm, mut interner, base_prog) = empty_hir_template()?;
    let ok_sp = base_prog.span;
    let trim_sym = interner.intern("TRIM")?;
    let z_sym = interner.intern("0")?;
    let a_item = HirDataItem {
        id: DataItemId::new(0),
        scope: ScopeId::new(0),
        name: None,
        level: LevelNumber::parse(1)?,
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty: HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Right,
        },
        byte_offset: ByteOffset::ZERO,
        total_byte_size: 4,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span: ok_sp,
    };
    let a_pl = HirPlace {
        item: DataItemId::new(0),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: a_item.ty.clone(),
        check_mask: ExceptionCheckMask::default(),
        span: ok_sp,
    };
    let z_dec = mk_dec_expr(z_sym, coblang_common::ScaleFactor::ZERO, ok_sp);
    for expr in [
        HirExpr::CallFunction {
            name: trim_sym,
            args: Vec::new(),
            span: ok_sp,
        },
        HirExpr::Const {
            value: coblang_hir::HirConstValue::Figurative(coblang_hir::HirFigurative::Space),
            span: ok_sp,
        },
        HirExpr::Binary {
            op: coblang_hir::HirBinOp::Concat,
            lhs: Box::new(z_dec.clone()),
            rhs: Box::new(z_dec),
            span: ok_sp,
        },
    ] {
        let mut p = base_prog.clone();
        p.data_items = vec![a_item.clone()];
        p.entry_statements = vec![HirStmt::AssignArith {
            targets: vec![(a_pl.clone(), HirRounding::Truncate)],
            expr,
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: ok_sp,
        }];
        assert!(lower_hir_to_cobol_mlir(&ctx, &single_prog_mod(p), &sm, &interner).is_err());
    }
    let empty_sym = interner.intern("")?;
    let empty_dec = mk_dec_expr(empty_sym, coblang_common::ScaleFactor::ZERO, ok_sp);
    let mut p_emp = base_prog.clone();
    p_emp.data_items = vec![a_item.clone()];
    p_emp.entry_statements = vec![HirStmt::Move {
        src: empty_dec,
        dst: a_pl,
        span: ok_sp,
    }];
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &single_prog_mod(p_emp), &sm, &interner)?;
    let mut p_loop = base_prog;
    p_loop.data_items = vec![a_item];
    p_loop.entry_statements = vec![HirStmt::Loop {
        kind: coblang_hir::HirLoopKind::UserPerform,
        test_before: coblang_hir::HirLoopTest::After,
        until: HirCondition::BoolConst(coblang_hir::HirTruthValue::True),
        body: Vec::new(),
        cycle_step: Vec::new(),
        span: ok_sp,
    }];
    let verified = lower_hir_to_cobol_mlir(&ctx, &single_prog_mod(p_loop), &sm, &interner)?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified,
        OptimizationLevel::O0,
        MainEntryMode::OmitMain,
    )?;
    Ok(())
}

/// Exercises M8 MLIR & CFG lowering across `IsoStack`, `OsVsContinuation`, `ALTER`, `GO TO DEPENDING ON`,
/// `EXIT PERFORM [CYCLE]`, `EXIT SECTION`, custom `ALPHABET`/`CLASS`/`SWITCH`, and `fast_expr_has_div`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn part6_m8_cfg_perform_osvs_alter_goto_and_special_names_coverage() -> Result<()> {
    let m8_src = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. M8MLIR IS RECURSIVE.\n",
        "ENVIRONMENT DIVISION.\n",
        "CONFIGURATION SECTION.\n",
        "OBJECT-COMPUTER. M1 PROGRAM COLLATING SEQUENCE IS REV-A.\n",
        "SPECIAL-NAMES.\n",
        "    SWITCH-1 IS SW1 ON STATUS IS SW1-ON OFF STATUS IS SW1-OFF\n",
        "    ALPHABET REV-A IS 'Z' THRU 'A'\n",
        "    CLASS MY-CLS IS 'A' THRU 'C'.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "01 I PIC S9(4) COMP-5 VALUE 2.\n",
        "01 J PIC S9(4) COMP-5 VALUE 1.\n",
        "01 K PIC 9(4) COMP-5 VALUE 2.\n",
        "01 P PIC 9(3) COMP-3 VALUE 7.\n",
        "01 S1 PIC X(2) VALUE 'AB'.\n",
        "01 S2 PIC X(2) VALUE 'AC'.\n",
        "PROCEDURE DIVISION.\n",
        "    IF I = 99 GO TO P-TWO END-IF.\n",
        "    IF I = 1 NEXT SENTENCE ELSE NEXT SENTENCE.\n",
        "    DISPLAY 'A' NEXT SENTENCE.\n",
        "    PERFORM 2 TIMES EXIT PERFORM END-PERFORM.\n",
        "    MOVE P TO RETURN-CODE.\n",
        "    SET SW1 TO ON. SET SW1 TO OFF.\n",
        "    IF (SW1-ON OR SW1-OFF) AND S1 < S2 AND S1 IS MY-CLS\n",
        "        DISPLAY 'OK'\n",
        "    END-IF.\n",
        "    IF (I / 2) = 1 AND 1 = (I / 2) AND ((I / 2) + 1) = 2 AND (1 + (I / 2)) = 2 AND -(I / 2) = -1\n",
        "        PERFORM S-WORK THRU P-TWO\n",
        "    END-IF.\n",
        "    PERFORM VARYING I FROM 1 BY 1 UNTIL I > 2\n",
        "            AFTER J FROM 1 BY 1 UNTIL J > 2\n",
        "        IF J = 1 EXIT PERFORM CYCLE END-IF\n",
        "        IF I = 2 EXIT PERFORM END-IF\n",
        "    END-PERFORM.\n",
        "    STOP RUN.\n",
        "S-WORK SECTION.\n",
        "P-UNALTERED-BARE.\n",
        "    GO TO.\n",
        "P-ALT.\n",
        "    MOVE 2 TO K.\n",
        "    GO TO P-TWO.\n",
        "P-ONE.\n",
        "    ALTER P-ALT TO PROCEED TO P-TWO.\n",
        "    GO TO P-ONE P-TWO DEPENDING ON K.\n",
        "P-TWO.\n",
        "    EXIT SECTION.\n",
    );

    let ctx = CobolMlirContext::new();
    for osvs in [false, true] {
        let mut dialect = DialectConfig::for_dialect(Dialect::Gnu);
        if osvs {
            dialect.apply_conf_key_value("perform-osvs", "yes", "cli", 1)?;
        }
        let resolver = InMemoryCopybookResolver::new();
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: &dialect,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &resolver,
        };
        let mut sm = SourceMap::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
        let unit = preprocess_source_file(
            "m8.cob",
            std::path::Path::new("."),
            m8_src,
            &pp_cfg,
            &mut sm,
            &mut sink,
        )?;
        let mut interner = SymbolInterner::new();
        let grp = parse_preprocessed_unit(&unit, &dialect, &mut interner, &mut sink)?;
        let hir = lower_compilation_group(&grp, &dialect, &mut interner, &mut sink)?;
        let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
        let lowered = lower_cobol_to_llvm_mlir(
            &ctx,
            &verified,
            OptimizationLevel::O0,
            MainEntryMode::EmitMain,
        )?;
        assert!(lowered.to_mlir_text().contains("__cobol_dispatch_"));
    }

    synthetic_m8_cfg_defensive_branches(&ctx)?;
    Ok(())
}

/// Exercises M9 `FixedMaxOffsets` ODO groups, `INITIALIZE`, `EC-BOUND-*` runtime checks, and `SORT` lowering to LLVM MLIR.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m9_fixed_odo_bounds_and_sort_table_mlir_coverage() -> Result<()> {
    use coblang_diag::BoundCheckToggle;
    use std::path::Path;

    let ctx = CobolMlirContext::new();
    let fixed_odo_src = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. M9-FIXED.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "01 G-INIT.\n",
        "   05 N PIC 9 VALUE 2.\n",
        "   05 T1 PIC X(2) OCCURS 1 TO 3 TIMES DEPENDING ON N.\n",
        "01 G-FIRST-ODO.\n",
        "   05 T-FIRST PIC X(2) OCCURS 1 TO 3 TIMES DEPENDING ON N.\n",
        "01 G-NESTED.\n",
        "   05 OUTER-ODO OCCURS 1 TO 2 TIMES DEPENDING ON N.\n",
        "      10 INNER-ODO OCCURS 1 TO 2 TIMES DEPENDING ON N.\n",
        "         15 INNER-CH PIC X.\n",
        "01 FIXED-TBL PIC X(2) OCCURS 3 TIMES.\n",
        "01 OUT-BUF PIC X(10).\n",
        "PROCEDURE DIVISION.\n",
        "    INITIALIZE G-INIT.\n",
        "    MOVE G-INIT TO OUT-BUF.\n",
        "    MOVE G-FIRST-ODO(1:2) TO OUT-BUF.\n",
        "    MOVE G-NESTED(1:) TO OUT-BUF.\n",
        "    MOVE T1(1) TO FIXED-TBL(2).\n",
        ">>TURN EC-BOUND CHECKING ON\n",
        "    MOVE OUT-BUF(2:3) TO OUT-BUF.\n",
        "    SORT T1 ASCENDING.\n",
        "    SORT FIXED-TBL ASCENDING.\n",
        "    STOP RUN.\n",
    );
    let mut d_fixed = DialectConfig::for_dialect(Dialect::Gnu);
    d_fixed.complex_odo = coblang_diag::OdoComplexity::ComplexAllowed;
    d_fixed.bounds_checks.subscript = BoundCheckToggle::EnabledFatal;
    d_fixed.bounds_checks.odo = BoundCheckToggle::EnabledFatal;
    d_fixed.bounds_checks.refmod = BoundCheckToggle::EnabledFatal;
    let mem = InMemoryCopybookResolver::new();
    let pp_fixed = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &d_fixed,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm1 = SourceMap::new();
    let mut sink1 = DiagnosticSink::new(WarningPolicy::new(), 50);
    let u1 = preprocess_source_file(
        "m9_fixed.cob",
        Path::new("."),
        fixed_odo_src,
        &pp_fixed,
        &mut sm1,
        &mut sink1,
    )?;
    let mut int1 = SymbolInterner::new();
    let grp1 = parse_preprocessed_unit(&u1, &d_fixed, &mut int1, &mut sink1)?;
    let hir1 = lower_compilation_group(&grp1, &d_fixed, &mut int1, &mut sink1)?;
    let cob1 = lower_hir_to_cobol_mlir(&ctx, &hir1, &sm1, &int1)?;
    let llvm1 =
        lower_cobol_to_llvm_mlir(&ctx, &cob1, OptimizationLevel::O0, MainEntryMode::OmitMain)?;
    let llvm1_txt = llvm1.to_mlir_text();
    assert!(llvm1_txt.contains("coblang_rt_check_odo"));
    assert!(llvm1_txt.contains("coblang_rt_check_sub"));
    assert!(llvm1_txt.contains("coblang_rt_check_refmod"));
    assert!(llvm1_txt.contains("coblang_rt_sort_table"));
    Ok(())
}

/// Exercises M9 `ODOSLIDE` (`SlideVariablyLocated`) dynamic sibling offsets and outer ODO group subscripting.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m9_odoslide_mlir_coverage() -> Result<()> {
    use coblang_diag::OdoSlidePolicy;
    use std::path::Path;

    let ctx = CobolMlirContext::new();
    let slide_src = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. M9-SLIDE.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "78 K78 VALUE 1.\n",
        "01 N1 PIC 9 VALUE 2.\n",
        "01 N2 PIC 9 VALUE 1.\n",
        "01 G-SLIDE.\n",
        "   05 HDR PIC X.\n",
        "      88 HDR-A VALUE 'A'.\n",
        "   05 HDR-RED REDEFINES HDR PIC X.\n",
        "   05 S-SYNC PIC 9(4) COMP SYNCHRONIZED.\n",
        "   05 ODO-A PIC X OCCURS 1 TO 3 TIMES DEPENDING ON N1.\n",
        "   05 FIXED-MID PIC X OCCURS 2 TIMES.\n",
        "   05 ODO-B PIC X OCCURS 1 TO 2 TIMES DEPENDING ON N2.\n",
        "   05 AFTER-GRP.\n",
        "      10 AFTER-LEAF PIC X(2).\n",
        "66 REN-HDR RENAMES HDR.\n",
        "01 G-OUTER-SLIDE.\n",
        "   05 ROW-SLIDE OCCURS 2 TIMES.\n",
        "      10 ROW-V PIC X OCCURS 1 TO 2 TIMES DEPENDING ON N1.\n",
        "      10 ROW-TAIL PIC X.\n",
        "01 PLAIN-TBL PIC X OCCURS 2 TIMES.\n",
        "PROCEDURE DIVISION.\n",
        "    MOVE 'XY' TO AFTER-LEAF.\n",
        "    DISPLAY G-SLIDE.\n",
        "    MOVE 'Z' TO ROW-TAIL(2).\n",
        "    MOVE 'Q' TO PLAIN-TBL(1).\n",
        "    STOP RUN.\n",
    );
    let mut d_slide = DialectConfig::for_dialect(Dialect::Gnu);
    d_slide.odo_slide = OdoSlidePolicy::SlideVariablyLocated;
    let mem = InMemoryCopybookResolver::new();
    let pp_slide = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &d_slide,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm2 = SourceMap::new();
    let mut sink2 = DiagnosticSink::new(WarningPolicy::new(), 50);
    let u2 = preprocess_source_file(
        "m9_slide.cob",
        Path::new("."),
        slide_src,
        &pp_slide,
        &mut sm2,
        &mut sink2,
    )?;
    let mut int2 = SymbolInterner::new();
    let grp2 = parse_preprocessed_unit(&u2, &d_slide, &mut int2, &mut sink2)?;
    let hir2 = lower_compilation_group(&grp2, &d_slide, &mut int2, &mut sink2)?;
    let cob2 = lower_hir_to_cobol_mlir(&ctx, &hir2, &sm2, &int2)?;
    let _ignored =
        lower_cobol_to_llvm_mlir(&ctx, &cob2, OptimizationLevel::O0, MainEntryMode::OmitMain)?;
    Ok(())
}

/// Exercises `build_serialized_table_sort_plan` with short `collating_ranks` and scalar `SortTable` lowering.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m9_synthetic_sort_plan_mlir_coverage() -> Result<()> {
    use coblang_common::DataItemId;
    use coblang_hir::{
        ExceptionCheckMask, HirPlace, HirSortDirection, HirSortTableKey, HirSortTableSpec, HirStmt,
        HirType, JustifiedSpec,
    };
    use coblang_mlir::storage_init::build_serialized_table_sort_plan;

    let ctx = CobolMlirContext::new();
    let (sm, int, hir_res) = compile_to_hir(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. M9-SP.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC X VALUE 'A'.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        Dialect::Gnu,
    )?;
    let sp = SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::new(1),
        ExpansionId::ROOT,
    );
    let alpha1 = HirType::Alphanumeric {
        byte_len: 1,
        justified: JustifiedSpec::Left,
    };
    let mut syn_hir = hir_res.0;
    if let Some(prog) = syn_hir.programs.first_mut() {
        let short_spec = HirSortTableSpec {
            table: HirPlace {
                item: DataItemId::new(0),
                static_offset: ByteOffset::ZERO,
                subscripts: Vec::new(),
                refmod: None,
                effective_ty: alpha1.clone(),
                check_mask: ExceptionCheckMask::NONE,
                span: sp,
            },
            count_odo: Some(DataItemId::new(999)),
            max_count: 2,
            stride: 1,
            keys: vec![HirSortTableKey {
                direction: HirSortDirection::Ascending,
                rel_offset: 0,
                byte_len: 1,
                ty: alpha1,
            }],
            collating_ranks: Some(vec![1, 0]),
            span: sp,
        };
        assert!(build_serialized_table_sort_plan(&short_spec, prog).len() > 256);
        prog.entry_statements
            .push(HirStmt::SortTable(Box::new(short_spec)));
    }
    let cob = lower_hir_to_cobol_mlir(&ctx, &ResolvedHirModule(syn_hir), &sm, &int)?;
    let _ignored =
        lower_cobol_to_llvm_mlir(&ctx, &cob, OptimizationLevel::O0, MainEntryMode::OmitMain)?;
    Ok(())
}

/// Exercises synthetic M9 HIR edge branches (unmapped spans, childless ODO, unbounded tables, broken `SlideOffsets` parent).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m9_synthetic_hir_edges_mlir_coverage() -> Result<()> {
    use coblang_common::{DataItemId, ScaleFactor};
    use coblang_hir::{
        DynamicOdoPresence, ExceptionCheckMask, HirAdvancing, HirDisplayDevice, HirOccursDim,
        HirOdoSlideMode, HirPlace, HirRefMod, HirStmt, HirStorageSection, HirType, JustifiedSpec,
    };

    let ctx = CobolMlirContext::new();
    let (sm2, mut int2, hir_res) = compile_to_hir(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. M9-SYN.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC X VALUE 'A'.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        Dialect::Gnu,
    )?;
    let unmapped_span = SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::new(1),
        ExpansionId::ROOT,
    );
    let alpha1 = HirType::Alphanumeric {
        byte_len: 1,
        justified: JustifiedSpec::Left,
    };
    let mut syn_hir = hir_res.0;
    if let Some(prog) = syn_hir.programs.first_mut()
        && let Some(template) = prog.data_items.first().cloned()
    {
        prog.odo_slide = HirOdoSlideMode::SlideOffsets;
        let one_expr = coblang_hir::HirExpr::Const {
            value: coblang_hir::HirConstValue::Decimal {
                text: int2.intern("1")?,
                scale: ScaleFactor::ZERO,
                sign: coblang_hir::HirDecimalSign::UnsignedOrEmbedded,
            },
            span: unmapped_span,
        };
        let empty_odo_id = DataItemId::new(u32::try_from(prog.data_items.len()).unwrap_or(0));
        let mut empty_odo = template.clone();
        empty_odo.id = empty_odo_id;
        empty_odo.section = HirStorageSection::WorkingStorage;
        empty_odo.ty = HirType::Group {
            static_byte_len: 4,
            odo_presence: DynamicOdoPresence::HasDynamicOdo,
        };
        prog.data_items.push(empty_odo);

        let unb_id = DataItemId::new(u32::try_from(prog.data_items.len()).unwrap_or(0));
        let mut unb_item = template;
        unb_item.id = unb_id;
        unb_item.section = HirStorageSection::WorkingStorage;
        unb_item.parent = None;
        unb_item.dimensions = vec![HirOccursDim {
            min: 1,
            max: u32::MAX,
            depending_on: None,
            indexed_by: Vec::new(),
            keys: Vec::new(),
            element_byte_stride: 1,
        }];
        prog.data_items.push(unb_item);

        prog.entry_statements.push(HirStmt::Display {
            operands: vec![
                coblang_hir::HirExpr::Place(HirPlace {
                    item: empty_odo_id,
                    static_offset: ByteOffset::ZERO,
                    subscripts: Vec::new(),
                    refmod: Some(HirRefMod {
                        offset: Box::new(one_expr.clone()),
                        length: None,
                    }),
                    effective_ty: alpha1.clone(),
                    check_mask: ExceptionCheckMask::BOUND_REF_MOD,
                    span: unmapped_span,
                }),
                coblang_hir::HirExpr::Place(HirPlace {
                    item: unb_id,
                    static_offset: ByteOffset::ZERO,
                    subscripts: vec![(one_expr.clone(), 1), (one_expr, 1)],
                    refmod: None,
                    effective_ty: alpha1,
                    check_mask: ExceptionCheckMask::BOUND_SUBSCRIPT,
                    span: unmapped_span,
                }),
            ],
            device: HirDisplayDevice::Stdout,
            advancing: HirAdvancing::AdvanceLine,
            span: unmapped_span,
        });
    }
    let cob3 = lower_hir_to_cobol_mlir(&ctx, &ResolvedHirModule(syn_hir), &sm2, &int2)?;
    let _ignored =
        lower_cobol_to_llvm_mlir(&ctx, &cob3, OptimizationLevel::O0, MainEntryMode::OmitMain)?;
    Ok(())
}

/// Exercises M10 `DisplayEnv`, `Accept`, `StringVerb`, `Unstring`, and `Inspect` MLIR/LLVM lowering across all standard forms.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10_mlir_and_llvm_lowering_full_coverage() -> Result<()> {
    let m10_src = concat!(
        "IDENTIFICATION DIVISION.\u{000a}",
        "PROGRAM-ID. M10M.\u{000a}",
        "DATA DIVISION.\u{000a}",
        "WORKING-STORAGE SECTION.\u{000a}",
        "01 S PIC X(12) VALUE 'AABBCC'.\u{000a}",
        "01 D PIC X(12).\u{000a}",
        "01 DM PIC X(2).\u{000a}",
        "01 P PIC 9(2) VALUE 1.\u{000a}",
        "01 C PIC 9(2) VALUE 0.\u{000a}",
        "PROCEDURE DIVISION.\u{000a}",
        "P1.\u{000a}",
        "    DISPLAY 'K' UPON ENVIRONMENT-NAME.\u{000a}",
        "    DISPLAY 'V' UPON ENVIRONMENT-VALUE.\u{000a}",
        "    DISPLAY '1' UPON ARGUMENT-NUMBER.\u{000a}",
        "    DISPLAY 'A' & 'B' UPON COMMAND-LINE.\u{000a}",
        "    ACCEPT OMITTED.\u{000a}",
        "    ACCEPT S FROM DATE.\u{000a}",
        "    ACCEPT S FROM DATE YYYYMMDD.\u{000a}",
        "    ACCEPT S FROM DAY.\u{000a}",
        "    ACCEPT S FROM DAY YYYYDDD.\u{000a}",
        "    ACCEPT S FROM DAY-OF-WEEK.\u{000a}",
        "    ACCEPT S FROM TIME.\u{000a}",
        "    ACCEPT S FROM MICROSECOND-TIME.\u{000a}",
        "    ACCEPT S FROM ARGUMENT-NUMBER.\u{000a}",
        "    ACCEPT S FROM ARGUMENT-VALUE ON EXCEPTION DISPLAY 'E' END-ACCEPT.\u{000a}",
        "    ACCEPT S FROM COMMAND-LINE NOT ON EXCEPTION DISPLAY 'O' END-ACCEPT.\u{000a}",
        "    ACCEPT S FROM ENVIRONMENT-NAME.\u{000a}",
        "    ACCEPT S FROM ENVIRONMENT-VALUE.\u{000a}",
        "    STRING S DELIMITED BY SIZE 'X' DELIMITED BY SPACES FUNCTION TRIM(S) DELIMITED BY ZERO\u{000a}",
        "        'Y' DELIMITED BY HIGH-VALUE 'Z' DELIMITED BY LOW-VALUE 'Q' DELIMITED BY QUOTE\u{000a}",
        "        'N' DELIMITED BY NULL 'M' DELIMITED BY ALL '*' 'W' DELIMITED BY ALL 'AB' 'P' DELIMITED BY '|'\u{000a}",
        "        INTO D.\u{000a}",
        "    STRING 'A' DELIMITED BY SIZE INTO D WITH POINTER P ON OVERFLOW DISPLAY 'OV' END-STRING.\u{000a}",
        "    STRING 'A' DELIMITED BY SIZE INTO D NOT ON OVERFLOW DISPLAY 'NO' END-STRING.\u{000a}",
        "    UNSTRING S INTO D.\u{000a}",
        "    UNSTRING S DELIMITED BY ',' OR ALL '-' INTO D DELIMITER IN DM COUNT IN C WITH POINTER P TALLYING IN C ON OVERFLOW DISPLAY 'U1' END-UNSTRING.\u{000a}",
        "    UNSTRING S INTO D NOT ON OVERFLOW DISPLAY 'U2' END-UNSTRING.\u{000a}",
        "    INSPECT S TALLYING C FOR CHARACTERS AFTER 'A' BEFORE 'Z' C FOR ALL 'A' C FOR LEADING 'B' C FOR FIRST 'C' C FOR TRAILING 'D'.\u{000a}",
        "    INSPECT S REPLACING CHARACTERS BY SPACE ALL 'A' BY ZERO LEADING 'B' BY '*' FIRST 'C' BY ALL '+' TRAILING 'D' BY ALL 'XY'.\u{000a}",
        "    INSPECT S CONVERTING 'abc' TO SPACES AFTER 'A' BEFORE 'Z'.\u{000a}",
        "    ALTER P2 TO PROCEED TO P3.\u{000a}",
        "P2.\u{000a}",
        "    GO TO P3.\u{000a}",
        "P3.\u{000a}",
        "    STOP RUN.\u{000a}",
    );
    let ctx = CobolMlirContext::new();
    let (sm, interner, hir) = compile_to_hir(m10_src, Dialect::Gnu)?;
    let cob_mod = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let llvm_mod = lower_cobol_to_llvm_mlir(
        &ctx,
        &cob_mod,
        OptimizationLevel::O0,
        MainEntryMode::EmitMain,
    )?;
    assert!(llvm_mod.to_mlir_text().contains("coblang_rt_insp_convert"));
    Ok(())
}

/// Exercises M10 synthetic ACU `TimeAcu12`, empty operand slices, `"ACCEPT-SCREEN"` tag, and unsupported operand error paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10_synthetic_hir_and_acu_lowering_coverage() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let acu_src = "IDENTIFICATION DIVISION.\u{000a}PROGRAM-ID. PA.\u{000a}DATA DIVISION.\u{000a}WORKING-STORAGE SECTION.\u{000a}01 T PIC X(12).\u{000a}PROCEDURE DIVISION.\u{000a}ACCEPT T FROM TIME.\u{000a}STOP RUN.\u{000a}";
    let (sm_a, int_a, mut hir_a) = compile_to_hir(acu_src, Dialect::Acu)?;
    if let Some(prog) = hir_a.0.programs.first_mut() {
        let sp = prog.span;
        let t_pl = coblang_hir::HirPlace {
            item: coblang_common::DataItemId::new(0),
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty: coblang_hir::HirType::Alphanumeric {
                byte_len: 12,
                justified: coblang_hir::JustifiedSpec::Left,
            },
            check_mask: coblang_hir::ExceptionCheckMask::NONE,
            span: sp,
        };
        prog.entry_statements.insert(
            0,
            coblang_hir::HirStmt::DisplayEnv {
                operands: Vec::new(),
                target: coblang_hir::HirEnvTargetKind::EnvironmentName,
                span: sp,
            },
        );
        prog.entry_statements.insert(
            1,
            coblang_hir::HirStmt::StringVerb(Box::new(coblang_hir::HirStringSpec {
                pieces: Vec::new(),
                into: t_pl.clone(),
                pointer: None,
                on_overflow: Vec::new(),
                not_on_overflow: Vec::new(),
                span: sp,
            })),
        );
        prog.entry_statements.insert(
            2,
            coblang_hir::HirStmt::Unstring(Box::new(coblang_hir::HirUnstringSpec {
                source: t_pl,
                delimiters: Vec::new(),
                targets: Vec::new(),
                pointer: None,
                tallying: None,
                on_overflow: Vec::new(),
                not_on_overflow: Vec::new(),
                span: sp,
            })),
        );
    }
    let cob_a = lower_hir_to_cobol_mlir(&ctx, &hir_a, &sm_a, &int_a)?;
    let _ignored =
        lower_cobol_to_llvm_mlir(&ctx, &cob_a, OptimizationLevel::O0, MainEntryMode::OmitMain)?;

    let scr_src = "IDENTIFICATION DIVISION.\u{000a}PROGRAM-ID. PS.\u{000a}DATA DIVISION.\u{000a}WORKING-STORAGE SECTION.\u{000a}01 T PIC X(4).\u{000a}PROCEDURE DIVISION.\u{000a}ACCEPT T FROM CRT.\u{000a}STOP RUN.\u{000a}";
    let (sm_s, int_s, hir_s) = compile_to_hir(scr_src, Dialect::Gnu)?;
    let cob_s = lower_hir_to_cobol_mlir(&ctx, &hir_s, &sm_s, &int_s)?;
    let _ignored =
        lower_cobol_to_llvm_mlir(&ctx, &cob_s, OptimizationLevel::O0, MainEntryMode::OmitMain)?;

    if let Some(prog) = hir_a.0.programs.first_mut() {
        let sp = prog.span;
        let t_pl = coblang_hir::HirPlace {
            item: coblang_common::DataItemId::new(0),
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty: coblang_hir::HirType::Alphanumeric {
                byte_len: 12,
                justified: coblang_hir::JustifiedSpec::Left,
            },
            check_mask: coblang_hir::ExceptionCheckMask::NONE,
            span: sp,
        };
        prog.entry_statements.insert(
            0,
            coblang_hir::HirStmt::StringVerb(Box::new(coblang_hir::HirStringSpec {
                pieces: vec![(
                    coblang_hir::HirExpr::AddressOf(t_pl.clone()),
                    coblang_hir::HirStringDelim::Size,
                )],
                into: t_pl,
                pointer: None,
                on_overflow: Vec::new(),
                not_on_overflow: Vec::new(),
                span: sp,
            })),
        );
    }
    assert!(matches!(
        lower_hir_to_cobol_mlir(&ctx, &hir_a, &sm_a, &int_a),
        Err(CoblangError::UnimplementedFeature { .. })
    ));
    Ok(())
}

/// Exercises M11 `POINTER`, `BASED`, `ADDRESS OF`, `SET`, `ALLOCATE`, `FREE`, `GLOBAL`, `EXTERNAL`,
/// `defaultbyte`, and `DeferredBss` `BASED` records across `coblang-mlir`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m11_mlir_and_llvm_lowering_full_coverage() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
    cfg.apply_conf_key_value("odoslide", "yes", "<test>", 1)?;
    cfg.apply_conf_key_value("defaultbyte", "0x58", "<test>", 1)?;

    let m11_src = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. M11-MAIN.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "01 G-SHARED PIC X(4) IS GLOBAL VALUE 'GLOB'.\n",
        "01 EXT-REC IS EXTERNAL.\n",
        "   05 EXT-A PIC X(2).\n",
        "   05 EXT-B PIC X(2).\n",
        "01 ODO-CNT PIC 99 COMP-5 VALUE 2.\n",
        "01 ODO-GRP.\n",
        "   05 ODO-ARR PIC X(2) OCCURS 1 TO 4 DEPENDING ON ODO-CNT INDEXED BY ODO-IDX.\n",
        "   05 ODO-AFTER PIC X(4).\n",
        "01 WS-NAME PIC X(8) VALUE 'SUB1    '.\n",
        "01 PTR-1 USAGE POINTER.\n",
        "01 PTR-2 USAGE POINTER.\n",
        "01 PROG-P USAGE PROGRAM-POINTER.\n",
        "01 B-SMALL BASED.\n",
        "   05 B-PTR-0 USAGE POINTER.\n",
        "   05 B-TXT PIC X(8) VALUE 'HELLO!  '.\n",
        "   05 B-PTR-RED REDEFINES B-TXT USAGE POINTER.\n",
        "   05 B-PTR-8 USAGE POINTER.\n",
        "01 B-HUGE BASED.\n",
        "   05 B-HUGE-HDR PIC X(4) VALUE 'BIG!'.\n",
        "   05 B-HUGE-PAD PIC X(100) OCCURS 700.\n",
        "PROCEDURE DIVISION.\n",
        "    DISPLAY EXT-A EXT-B.\n",
        "    DISPLAY ADDRESS OF WS-NAME, ADDRESS OF RETURN-CODE, ADDRESS OF ODO-GRP.\n",
        "    DISPLAY ADDRESS OF ODO-ARR(1), ADDRESS OF ODO-AFTER, ADDRESS OF B-TXT(1:2).\n",
        "    IF PTR-1 = NULL AND NULL = NULL AND ADDRESS OF WS-NAME = NULL AND PTR-1 NOT = PTR-2 CONTINUE END-IF.\n",
        "    IF PTR-1 < ADDRESS OF WS-NAME OR PTR-1 <= ZERO CONTINUE END-IF.\n",
        "    IF PTR-1 > LOW-VALUE OR PTR-1 >= 0 OR 1 = PTR-1 CONTINUE END-IF.\n",
        "    SET PTR-1 TO NULL. SET PTR-2 TO PTR-1. SET PTR-1 TO ADDRESS OF WS-NAME.\n",
        "    SET ADDRESS OF B-SMALL TO PTR-1. SET PROG-P TO ENTRY 'SUB1'.\n",
        "    SET PROG-P TO ENTRY WS-NAME. SET PROG-P TO ENTRY FUNCTION TRIM(WS-NAME).\n",
        "    SET PTR-1 UP BY 2. SET ADDRESS OF B-SMALL DOWN BY 2.\n",
        "    ALLOCATE 16 CHARACTERS RETURNING PTR-1.\n",
        "    ALLOCATE 16 CHARACTERS INITIALIZED RETURNING PTR-1.\n",
        "    ALLOCATE 16 CHARACTERS INITIALIZED TO ZERO RETURNING PTR-1.\n",
        "    ALLOCATE 16 CHARACTERS INITIALIZED TO SPACE RETURNING PTR-1.\n",
        "    ALLOCATE 16 CHARACTERS INITIALIZED TO HIGH-VALUE RETURNING PTR-1.\n",
        "    ALLOCATE 16 CHARACTERS INITIALIZED TO LOW-VALUE RETURNING PTR-1.\n",
        "    ALLOCATE 16 CHARACTERS INITIALIZED TO NULL RETURNING PTR-1.\n",
        "    ALLOCATE 16 CHARACTERS INITIALIZED TO QUOTE RETURNING PTR-1.\n",
        "    ALLOCATE 16 CHARACTERS INITIALIZED TO ALL 'XY' RETURNING PTR-1.\n",
        "    ALLOCATE 16 CHARACTERS INITIALIZED TO WS-NAME RETURNING PTR-1.\n",
        "    ALLOCATE B-SMALL. ALLOCATE B-SMALL INITIALIZED RETURNING PTR-2.\n",
        "    ALLOCATE B-HUGE INITIALIZED. DISPLAY B-SMALL B-TXT.\n",
        "    FREE PTR-1, B-SMALL, B-HUGE. STOP RUN.\n",
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. M11-NEST.\n",
        "PROCEDURE DIVISION.\n",
        "    DISPLAY G-SHARED.\n",
        "    GOBACK.\n",
        "END PROGRAM M11-NEST.\n",
        "END PROGRAM M11-MAIN.\n",
    );

    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let pp = preprocess_source_file(
        "m11.cob",
        std::path::Path::new("."),
        m11_src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let grp = parse_preprocessed_unit(&pp, &cfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&grp, &cfg, &mut interner, &mut sink)?;
    assert!(!sink.has_errors(), "sema errors: {:?}", sink.diagnostics());

    let ctx = CobolMlirContext::new();
    let cob_mod = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let llvm_mod = lower_cobol_to_llvm_mlir(
        &ctx,
        &cob_mod,
        OptimizationLevel::O0,
        MainEntryMode::EmitMain,
    )?;
    assert!(
        llvm_mod
            .to_mlir_text()
            .contains("coblang_rt_resolve_external")
    );
    Ok(())
}

/// Exercises M11 synthetic HIR error/fallback branches (`AddressOf` in decimal expr, unresolved roots,
/// `default_byte = None` `BASED` alloc, `DeferredBss::static_image_slice`, and invalid spans).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m11_synthetic_hir_and_storage_init_edge_coverage() -> Result<()> {
    use coblang_mlir::storage_init::{RootInitStrategy, build_program_storage_plan};

    let def_bss = RootInitStrategy::DeferredBss {
        byte_size: 8,
        plan_bytes: vec![1, 2],
    };
    assert_eq!(def_bss.static_image_slice(), &[] as &[u8]);

    // Default `default_byte = None` (`def_fill == 0`) with `ALLOCATE B-PLAIN.` + unnamed `FILLER BASED` + invalid span.
    let plain_src = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. M11-PLAIN.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "01 FILLER PIC X(4) BASED.\n",
        "01 B-PLAIN PIC X(4) BASED.\n",
        "01 BIG-DEF.\n",
        "   05 BIG-PAD PIC X(100) OCCURS 700.\n",
        "PROCEDURE DIVISION.\n",
        "    ALLOCATE B-PLAIN.\n",
        "    DISPLAY B-PLAIN.\n",
        "    STOP RUN.\n",
    );
    let ctx = CobolMlirContext::new();
    let (sm, interner, mut hir) = compile_to_hir(plain_src, Dialect::Gnu)?;
    let bad_sp = SourceSpan::new(
        FileId::new(99),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    if let Some(prog) = hir.0.programs.first_mut() {
        for it in &mut prog.data_items {
            it.span = bad_sp;
        }
        prog.formatting.default_byte = Some(b' ');
        let _ignored = build_program_storage_plan(prog, "P", &sm, &interner)?;
        prog.formatting.default_byte = None;
    }
    let cob_ok = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &cob_ok,
        OptimizationLevel::O0,
        MainEntryMode::OmitMain,
    )?;

    // Invalid `SourceSpan` on `FileSection` item (`storage_init.rs:368`).
    let file_src = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. M11-FS.\n",
        "ENVIRONMENT DIVISION.\n",
        "INPUT-OUTPUT SECTION.\n",
        "FILE-CONTROL.\n",
        "    SELECT F1 ASSIGN TO 'f1.dat'.\n",
        "DATA DIVISION.\n",
        "FILE SECTION.\n",
        "FD F1.\n",
        "01 F1-REC PIC X(4).\n",
        "PROCEDURE DIVISION.\n",
        "    STOP RUN.\n",
    );
    let (sm_f, int_f, mut hir_f) = compile_to_hir(file_src, Dialect::Gnu)?;
    if let Some(prog) = hir_f.0.programs.first_mut() {
        for it in &mut prog.data_items {
            it.span = bad_sp;
        }
        assert!(build_program_storage_plan(prog, "P", &sm_f, &int_f).is_ok());
    }
    Ok(())
}

/// Exercises M11 synthetic HIR error branches in `lower_from_hir` and `lower_m11`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m11_synthetic_hir_lowering_error_branches_coverage() -> Result<()> {
    use coblang_hir::{
        HirAllocateInit, HirAllocateSize, HirAllocateSpec, HirExpr, HirFreeTarget, HirPlace,
        HirPointerTarget, HirPointerValue, HirSetPointerSpec, HirStmt, HirType, JustifiedSpec,
    };

    let ctx = CobolMlirContext::new();
    let bad_sp = SourceSpan::new(
        FileId::new(99),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );

    // Synthetic HIR error paths in `lower_from_hir` and `lower_m11`.
    let base_src = "IDENTIFICATION DIVISION.\nPROGRAM-ID. M11-ERR.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 N PIC 9(4) VALUE 0.\n01 P USAGE POINTER.\nPROCEDURE DIVISION.\n    STOP RUN.\n";
    let (sm_b, mut int_b, base_hir) = compile_to_hir(base_src, Dialect::Gnu)?;
    let alloc_sym = int_b.intern("ALLOCATE")?;
    let sp = base_hir.0.programs.first().map_or(bad_sp, |p| p.span);
    let ok_pl = HirPlace {
        item: coblang_common::DataItemId::new(0),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        },
        check_mask: coblang_hir::ExceptionCheckMask::NONE,
        span: sp,
    };
    let bogus_pl = HirPlace {
        item: coblang_common::DataItemId::new(999),
        ..ok_pl.clone()
    };
    let ptr_pl = HirPlace {
        item: coblang_common::DataItemId::new(1),
        effective_ty: HirType::Pointer,
        ..ok_pl.clone()
    };

    for err_stmt in [
        HirStmt::Display {
            operands: vec![HirExpr::AddressOf(bogus_pl.clone())],
            device: coblang_hir::HirDisplayDevice::Stdout,
            advancing: coblang_hir::HirAdvancing::AdvanceLine,
            span: sp,
        },
        HirStmt::Move {
            src: HirExpr::Neg(Box::new(HirExpr::AddressOf(bogus_pl.clone()))),
            dst: ok_pl,
            span: sp,
        },
        HirStmt::SetPointer(Box::new(HirSetPointerSpec {
            targets: vec![HirPointerTarget::PointerPlace(ptr_pl)],
            value: HirPointerValue::Entry(HirExpr::LengthOf(bogus_pl)),
            span: sp,
        })),
        HirStmt::Allocate(Box::new(HirAllocateSpec {
            size: HirAllocateSize::BasedItem(coblang_common::DataItemId::new(999)),
            init: HirAllocateInit::Uninitialized,
            returning: None,
            span: sp,
        })),
        HirStmt::Free {
            targets: vec![HirFreeTarget::BasedItem(coblang_common::DataItemId::new(
                999,
            ))],
            span: sp,
        },
        HirStmt::HighLevelOp {
            verb: alloc_sym,
            span: sp,
        },
    ] {
        let mut h = base_hir.clone();
        if let Some(p) = h.0.programs.first_mut() {
            p.entry_statements.insert(0, err_stmt);
        }
        assert!(lower_hir_to_cobol_mlir(&ctx, &h, &sm_b, &int_b).is_err());
    }

    let ret_only_src = "IDENTIFICATION DIVISION.\nPROGRAM-ID. M11-RET.\nDATA DIVISION.\nLINKAGE SECTION.\n01 L-RET PIC S9(4) COMP-5.\nPROCEDURE DIVISION RETURNING L-RET.\n    GOBACK.\n";
    let (sm_r, int_r, hir_r) = compile_to_hir(ret_only_src, Dialect::Gnu)?;
    assert!(lower_hir_to_cobol_mlir(&ctx, &hir_r, &sm_r, &int_r).is_ok());

    let len_move_src = "IDENTIFICATION DIVISION.\nPROGRAM-ID. M11-LENMV.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 TXT PIC X(12) VALUE 'HELLO'.\n01 OUT-N PIC 9(4) VALUE 0.\n01 OUT-AE PIC XX0XX.\nPROCEDURE DIVISION.\n    MOVE LENGTH OF TXT TO OUT-N.\n    MOVE 0123 TO OUT-AE.\n    DISPLAY OUT-N OUT-AE.\n    STOP RUN.\n";
    let (sm_lm, int_lm, hir_lm) = compile_to_hir(len_move_src, Dialect::Gnu)?;
    let verified_lm = lower_hir_to_cobol_mlir(&ctx, &hir_lm, &sm_lm, &int_lm)?;
    let lowered_lm = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified_lm,
        OptimizationLevel::O0,
        MainEntryMode::OmitMain,
    )?;
    assert!(lowered_lm.to_mlir_text().contains("coblang_rt_dec_store"));
    verify_m11_subprogram_call_cancel_chaining_coverage(&ctx)
}

/// Covers `find_para_alt_entry` inside `HirStmt::Sentence` (`NEXT SENTENCE`), hyphenated `ENTRY`
/// raw-alias suppression, and duplicate `ENTRY` symbol disambiguation across compilation units.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn alt_entry_sentence_and_duplicate_hyphen_symbol_coverage() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. ENTM1.
PROCEDURE DIVISION.
    ENTRY "DUP-ENT"
    IF 1 = 2
        NEXT SENTENCE
    END-IF.
    MOVE 0 TO RETURN-CODE.
    GOBACK.
END PROGRAM ENTM1.

IDENTIFICATION DIVISION.
PROGRAM-ID. ENTM2.
PROCEDURE DIVISION.
P1.
    ENTRY "DUP-ENT".
P2.
    ENTRY "DUP-ENT".
    GOBACK.
END PROGRAM ENTM2.
"#;
    let ctx = CobolMlirContext::new();
    let (sm, interner, hir) = compile_to_hir(src, Dialect::Gnu)?;
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let lowered = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified,
        OptimizationLevel::O0,
        MainEntryMode::OmitMain,
    )?;
    let mlir_txt = lowered.to_mlir_text();
    assert!(mlir_txt.contains("_e1_"), "mlir_txt was:\n{mlir_txt}");
    Ok(())
}

/// Exercises 64-byte inline wide alphanumeric comparisons, figurative constants, `> 64B` fallback, and `I128` fast int comparison.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wide_alpha_figurative_cmp_and_i128_fast_cmp_coverage() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. WIDECMP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-24 PIC X(24) VALUE SPACES.
01 WS-80 PIC X(80) VALUE SPACES.
01 WS-U64 PIC 9(18) COMP-5 VALUE 999999999999999999.
PROCEDURE DIVISION.
    IF WS-24 = LOW-VALUES
        DISPLAY "LV"
    END-IF.
    IF WS-24 = HIGH-VALUES
        DISPLAY "HV"
    END-IF.
    IF WS-24 = QUOTES
        DISPLAY "QT"
    END-IF.
    IF WS-24 = ALL "Z"
        DISPLAY "AZ"
    END-IF.
    IF WS-24 = ALL "AB"
        DISPLAY "AB"
    END-IF.
    IF WS-24 = 123
        DISPLAY "NM"
    END-IF.
    IF WS-24 = ""
        DISPLAY "EM"
    END-IF.
    IF WS-80 = SPACES
        DISPLAY "80"
    END-IF.
    IF WS-80(1:70) = SPACES
        DISPLAY "70"
    END-IF.
    IF WS-U64 = 1
        DISPLAY "U64"
    END-IF.
    GOBACK.
"#;
    let ctx = CobolMlirContext::new();
    let (sm, interner, hir) = compile_to_hir(src, Dialect::Gnu)?;
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let lowered = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified,
        OptimizationLevel::O2,
        MainEntryMode::OmitMain,
    )?;
    assert!(lowered.to_mlir_text().contains("llvm.func"));
    Ok(())
}
