//! MLIR lowering integration tests for Milestone M12 (`lower_m12.rs`: intrinsics, `ALL` slices,
//! `FUNCTION-ID` UDFs, algebraic/ODO probes, OO/unicode/pointer staging) and Milestone M13
//! (`lower_m13.rs`: `>>TURN`, `RAISE`/`RESUME`, `DECLARATIVES`, recursive frames, and NIST `DB`).

#![forbid(unsafe_code)]

use std::path::Path;
use std::sync::Mutex;

/// Serializes MLIR context creation across integration tests.
static MLIR_LOCK: Mutex<()> = Mutex::new(());

use coblang_common::{CoblangError, Dialect, OptimizationLevel, Result, SourceFormat};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_hir::{
    HirDebugCompileMode, HirDebugContents, HirDebugTraceStmt, HirDeclRef, HirStmt,
    ResolvedHirModule,
};
use coblang_mlir::{
    CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_hir_to_cobol_mlir,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

/// Lowers `hir` to verified COBOL MLIR (`lower_m12` / `lower_m13` target).
///
/// # Arguments
///
/// * `hir` - Resolved HIR module under test.
/// * `sm` - Source map for span lookups.
/// * `interner` - Shared symbol interner.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_hir_to_cobol_mlir` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn lower_full(hir: &ResolvedHirModule, sm: &SourceMap, interner: &SymbolInterner) -> Result<()> {
    let ctx = CobolMlirContext::new();
    let cob_mod = lower_hir_to_cobol_mlir(&ctx, hir, sm, interner)?;
    assert_ne!(cob_mod.as_module().as_operation().to_string(), "");
    Ok(())
}

/// Compiles free-format COBOL source through preprocessing, parsing, and semantic lowering into `ResolvedHirModule`.
///
/// # Arguments
///
/// * `src` - Inline COBOL source text.
/// * `dialect` - Target COBOL dialect.
///
/// # Errors
///
/// Returns `Err(SymbolInterner, ResolvedHirModule))` when validation, decoding, or execution fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn compile_free_to_hir(
    src: &str,
    dialect: Dialect,
) -> Result<(SourceMap, SymbolInterner, ResolvedHirModule)> {
    let dcfg = DialectConfig::for_dialect(dialect);
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    let unit = preprocess_source_file(
        "m12_m13_mlir.cob",
        Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let mut interner = SymbolInterner::new();
    let group = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&group, &dcfg, &mut interner, &mut sink)?;
    assert_eq!(
        sink.error_count(),
        0,
        "unexpected errors: {:?}",
        sink.diagnostics()
    );
    Ok((sm, interner, hir))
}

/// Exercises OO `M20` inline method invokes inside `M12` intrinsic arguments (`ABS`, `CONCATENATE`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m12_oo_inline_invokes_in_intrinsics_lower_to_llvm_mlir() -> Result<()> {
    let _g = MLIR_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let oo_src = r#"
IDENTIFICATION DIVISION.
CLASS-ID. NUM-CLS.
FACTORY.
PROCEDURE DIVISION.
IDENTIFICATION DIVISION.
METHOD-ID. GET-NUM.
DATA DIVISION.
LINKAGE SECTION.
01 LK-OUT PIC S9(4) COMP-5.
PROCEDURE DIVISION RETURNING LK-OUT.
    MOVE 7 TO LK-OUT.
    GOBACK.
END METHOD GET-NUM.
IDENTIFICATION DIVISION.
METHOD-ID. GET-STR.
DATA DIVISION.
LINKAGE SECTION.
01 LK-S PIC X(4).
PROCEDURE DIVISION RETURNING LK-S.
    MOVE "ABCD" TO LK-S.
    GOBACK.
END METHOD GET-STR.
END FACTORY.
OBJECT.
PROCEDURE DIVISION.
IDENTIFICATION DIVISION.
METHOD-ID. INST-M.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS NUM-CLS.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-NAT PIC N(2).
01 WS-U8 PIC U(2).
PROCEDURE DIVISION.
    DISPLAY FUNCTION ABS(NUM-CLS::"GET-NUM"())
            FUNCTION CONCATENATE(WS-NAT, WS-U8, N"AB", NUM-CLS::"GET-STR"()).
    GOBACK.
END METHOD INST-M.
END OBJECT.
END CLASS NUM-CLS.
"#;
    let (sm_oo, int_oo, hir_oo) = compile_free_to_hir(oo_src, Dialect::Cobol2023)?;
    let ctx = CobolMlirContext::new();
    let cob_oo = lower_hir_to_cobol_mlir(&ctx, &hir_oo, &sm_oo, &int_oo)?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &cob_oo,
        OptimizationLevel::O0,
        MainEntryMode::EmitMain,
    )?;
    Ok(())
}

/// Mutates numeric `M12Call` display operands on `hir` to exercise `ZonedDecimal` and `Index` formatting arms.
///
/// # Arguments
///
/// * `hir` - Mutable [`ResolvedHirModule`] whose first program's `DISPLAY` operands are patched.
fn patch_m12_display_return_types(hir: &mut ResolvedHirModule) {
    if let Some(prog) = hir.0.programs.first_mut() {
        let zoned_opt = prog
            .data_items
            .iter()
            .find(|d| matches!(d.ty, coblang_hir::HirType::ZonedDecimal { .. }))
            .map(|d| d.ty.clone());
        let mut set_zoned = false;
        let mut set_index = false;
        for st in &mut prog.entry_statements {
            if let HirStmt::Display { operands, .. } = st {
                for op in operands {
                    if let coblang_hir::HirExpr::M12Call(c) = op
                        && c.return_ty.category() == coblang_hir::DataCategory::Numeric
                    {
                        if !set_zoned && let Some(zt) = zoned_opt.clone() {
                            c.return_ty = zt;
                            set_zoned = true;
                        } else if !set_index {
                            c.return_ty = coblang_hir::HirType::Index;
                            set_index = true;
                        }
                    }
                }
            }
        }
    }
}

/// Exercises every M12 MLIR lowering path (`MOVE` & `DISPLAY` & `COMPUTE` for UDFs, National UDFs,
///
/// refmods with/without length, `OBJECT-COMPUTER` collating sequence, `ALL` slices, `ODO` length probes,
/// `AlgebraicProbe`, `AddressOf`, `Pointer`, and all 5 `ExtIntrinsic`s).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m12_intrinsics_all_slices_udf_and_probes_lower_to_mlir() -> Result<()> {
    let _g = MLIR_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let src = r#"
IDENTIFICATION DIVISION.
FUNCTION-ID. FACT-UDF.
DATA DIVISION.
LOCAL-STORAGE SECTION.
01 LS-TMP PIC S9(8) COMP-5 VALUE 1.
LINKAGE SECTION.
01 LK-N PIC S9(8) COMP-5.
01 LK-RET PIC S9(8) COMP-5.
PROCEDURE DIVISION USING LK-N RETURNING LK-RET.
P-FACT.
    IF LK-N <= 1
        MOVE 1 TO LK-RET
    ELSE
        COMPUTE LK-RET = LK-N * FUNCTION FACT-UDF(LK-N - 1)
    END-IF.
    GOBACK.
END FUNCTION FACT-UDF.

IDENTIFICATION DIVISION.
FUNCTION-ID. NAT-UDF.
DATA DIVISION.
LINKAGE SECTION.
01 LK-IN PIC X(2).
01 LK-NAT PIC N(4).
PROCEDURE DIVISION USING LK-IN RETURNING LK-NAT.
    MOVE FUNCTION NATIONAL-OF(LK-IN) TO LK-NAT.
    GOBACK.
END FUNCTION NAT-UDF.

IDENTIFICATION DIVISION.
PROGRAM-ID. M12-MAIN.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
OBJECT-COMPUTER. TEST-CPU PROGRAM COLLATING SEQUENCE IS MY-EBCDIC.
SPECIAL-NAMES.
    ALPHABET MY-EBCDIC IS EBCDIC.
REPOSITORY.
    FUNCTION FACT-UDF
    FUNCTION NAT-UDF
    FUNCTION EXT-UDF AS "ext_udf"
    FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-TAB-GRP.
   05 WS-TAB OCCURS 3 TIMES PIC S9(4) COMP-5.
   05 WS-STR-TAB OCCURS 2 TIMES PIC X(6).
01 WS-CNT PIC 99 VALUE 2.
01 WS-ODO-GRP.
   05 WS-ODO-ITEM OCCURS 1 TO 4 TIMES DEPENDING ON WS-CNT PIC X(3).
01 WS-OUT PIC X(16).
01 WS-NAT PIC N(4).
01 WS-UTF8 PIC U(4).
01 WS-PTR USAGE POINTER.
01 WS-NUM PIC S9(6)V99.
01 WS-PKD PIC S9(5) COMP-3.
01 WS-FLT USAGE COMP-2.
PROCEDURE DIVISION.
    MOVE EXT-UDF("hello") TO WS-OUT.
    MOVE EXT-UDF("hello")(2:3) TO WS-OUT.
    MOVE EXT-UDF(OMITTED) TO WS-OUT.
    MOVE NAT-UDF("AB")(1:1) TO WS-NAT.
    MOVE UPPER-CASE("abcdef")(2:) TO WS-OUT.
    MOVE NATIONAL-OF("AB") TO WS-NAT.
    MOVE ABS(WS-NUM) TO WS-NUM.
    COMPUTE WS-NUM = FACT-UDF(5) + FACT-UDF(WS-TAB(1)) + SUM(WS-TAB(ALL))
                     + ORD-MAX(WS-ODO-ITEM(ALL)) + FUNCTION BYTE-LENGTH(WS-ODO-GRP).
    DISPLAY EXT-UDF("hi") EXT-UDF("hi")(1:1) NAT-UDF("AB")(1:1) NATIONAL-OF("AB").
    DISPLAY MAX(WS-STR-TAB(ALL)(1:3)) CONTENT-OF(WS-PTR, 4) CONTENT-OF(ADDRESS OF WS-OUT, 2)
            FUNCTION CONTENT-LENGTH(WS-PTR)
            FUNCTION NUMERIC-DECIMAL-POINT FUNCTION NUMERIC-THOUSANDS-SEPARATOR
            FUNCTION MONETARY-DECIMAL-POINT FUNCTION MONETARY-THOUSANDS-SEPARATOR.
    DISPLAY RANDOM(OMITTED) YEAR-TO-YYYY(26, OMITTED, 2020) TRIM(" hi " LEADING)
            HIGHEST-ALGEBRAIC(WS-PKD) HIGHEST-ALGEBRAIC(WS-FLT)
            FUNCTION BYTE-LENGTH(WS-ODO-GRP PHYSICAL)
            ABS(-WS-NUM) ABS(SIN(0.5))
            CONCATENATE(NATIONAL-OF("A"), "b").
    CALL "ext_sub" USING BY CONTENT CONCATENATE("ab" "cd").
    STOP RUN.
END PROGRAM M12-MAIN.
"#;
    let (sm, interner, mut hir) = compile_free_to_hir(src, Dialect::Gnu)?;
    lower_full(&hir, &sm, &interner)?;
    patch_m12_display_return_types(&mut hir);
    lower_full(&hir, &sm, &interner)?;
    Ok(())
}

/// Injects synthetic `DebugTrace` and `Resume` statements into `hir` and exercises `m13_units` edge guards.
///
/// # Arguments
///
/// * `hir` - Mutable [`ResolvedHirModule`] containing `REC-WITH-PFM` and `M13-MAIN`.
/// * `sm` - Source map for span resolution.
/// * `interner` - Shared symbol interner.
///
/// # Errors
///
/// Returns `CoblangError::InvalidCli` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn verify_m13_synthetic_debug_guards(
    hir: &mut ResolvedHirModule,
    sm: &SourceMap,
    interner: &SymbolInterner,
) -> Result<()> {
    let sp = hir
        .0
        .programs
        .first()
        .ok_or_else(|| CoblangError::InvalidCli {
            message: String::from("missing program 0"),
        })?
        .span;
    let main_unit_id = hir
        .0
        .programs
        .get(1)
        .ok_or_else(|| CoblangError::InvalidCli {
            message: String::from("missing program 1"),
        })?
        .id;
    let dummy_sec = HirDeclRef {
        owner_unit: main_unit_id,
        proc_start: coblang_common::ProcedureId::new(0),
        proc_end: coblang_common::ProcedureId::new(0),
    };
    if let Some(p0) = hir.0.programs.first_mut() {
        p0.entry_statements
            .push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
                line_text: String::new(),
                name_text: String::from("NO-DBG"),
                subscripts: Vec::new(),
                contents: HirDebugContents::Spaces,
                section: dummy_sec,
                span: sp,
            })));
        p0.entry_statements
            .push(HirStmt::Resume(coblang_hir::HirResumeStmt {
                target: coblang_hir::HirResumeTarget::NextStatement,
                span: sp,
            }));
    }
    if let Some(p1) = hir.0.programs.get_mut(1) {
        p1.entry_statements
            .push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
                line_text: String::new(),
                name_text: String::from("EMPTY-LINE"),
                subscripts: Vec::new(),
                contents: HirDebugContents::Spaces,
                section: dummy_sec,
                span: sp,
            })));
        p1.entry_statements
            .push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
                line_text: String::from("42"),
                name_text: String::from("EXPLICIT-LINE"),
                subscripts: Vec::new(),
                contents: HirDebugContents::Spaces,
                section: dummy_sec,
                span: sp,
            })));
    }

    lower_full(hir, sm, interner)?;

    let saved_units = std::mem::take(&mut hir.0.m13_units);
    lower_full(hir, sm, interner)?;

    hir.0.m13_units = saved_units;
    for u in &mut hir.0.m13_units {
        if u.unit_id == main_unit_id {
            u.debugging_mode = HirDebugCompileMode::WithDebuggingMode;
            u.debug_item = Some(coblang_common::DataItemId::new(99_999));
        }
    }
    lower_full(hir, sm, interner)?;

    for u in &mut hir.0.m13_units {
        if u.unit_id == main_unit_id {
            u.debug_item = None;
        }
    }
    lower_full(hir, sm, interner)
}

/// Exercises every M13 MLIR lowering path (`RECURSIVE` program with `PERFORM` stack save/restore,
///
/// `>>TURN` `ON` / `ON WITH LOCATION` / `EC-I-O file`, explicit & bare `RAISE`, `RESUME` `NEXT STATEMENT`
/// & `procedure`, nested `GLOBAL` `DECLARATIVES`, 3D subscripted NIST `DB` traces, and synthetic `DebugTrace` guards).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m13_turn_raise_resume_declaratives_recursive_and_debug_lower_to_llvm_mlir() -> Result<()> {
    let _g = MLIR_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. REC-WITH-PFM IS RECURSIVE.
DATA DIVISION.
LOCAL-STORAGE SECTION.
01 LS-COUNTER PIC 9(4) VALUE 1.
PROCEDURE DIVISION.
    PERFORM P-STEP.
    GOBACK.
P-STEP.
    ADD 1 TO LS-COUNTER.
END PROGRAM REC-WITH-PFM.

IDENTIFICATION DIVISION.
PROGRAM-ID. M13-MAIN.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. TEST-BOX WITH DEBUGGING MODE.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-1 ASSIGN TO "f1.dat" FILE STATUS IS WS-ST.
DATA DIVISION.
FILE SECTION.
FD F-1.
01 F1-REC PIC X(8).
WORKING-STORAGE SECTION.
01 WS-ST PIC XX.
01 WS-IDX PIC 99 VALUE 4.
01 WS-WRAP.
   05 WS-L1 OCCURS 2 TIMES.
      10 WS-L2 OCCURS 2 TIMES.
         15 WS-L3 OCCURS 2 TIMES PIC X(2).
>>TURN EC-ALL CHECKING OFF
>>TURN EC-I-O F-1 CHECKING ON
>>TURN EC-SIZE CHECKING ON
>>TURN EC-ALL CHECKING ON WITH LOCATION
PROCEDURE DIVISION.
DECLARATIVES.
EC-USER-SEC SECTION.
    USE GLOBAL AFTER STANDARD EXCEPTION PROCEDURE ON EC-USER-EXCEPTION EC-SIZE-ZERO-DIVIDE.
EC-USER-PARA.
    RESUME AT NEXT STATEMENT.
EC-ALL-SEC SECTION.
    USE AFTER STANDARD EXCEPTION PROCEDURE ON EC-ALL.
EC-ALL-PARA.
    RESUME AT REC-PARA.
DBG-SEC SECTION.
    USE FOR DEBUGGING ON MAIN-PARA F-1 ALL REFERENCES OF WS-L3.
DBG-PARA.
    DISPLAY DEBUG-ITEM.
END DECLARATIVES.
MAIN-SEC SECTION.
    RAISE EXCEPTION EC-USER-EXCEPTION.
MAIN-PARA.
    OPEN OUTPUT F-1.
    CLOSE F-1.
    SET LAST EXCEPTION TO OFF.
    MOVE "OK" TO WS-L3(1, 1, 1).
    RAISE EXCEPTION EC-USER-EXCEPTION.
    RAISE.
    GO TO REC-PARA.
REC-PARA.
    STOP RUN.

IDENTIFICATION DIVISION.
PROGRAM-ID. CHILD-PROG.
PROCEDURE DIVISION.
    RAISE EXCEPTION EC-USER-EXCEPTION.
    STOP RUN.
END PROGRAM CHILD-PROG.
END PROGRAM M13-MAIN.
"#;
    let (sm, interner, mut hir) = compile_free_to_hir(src, Dialect::Gnu)?;
    verify_m13_synthetic_debug_guards(&mut hir, &sm, &interner)
}

/// Verifies MLIR lowering of `HirStmt::DisplayGuarded`, `Printer`/`Syspunch` devices, and `SSRANGE-GROUP-BOUNDS`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn lower_display_guarded_printer_syspunch_and_ssrange_group_bounds() -> Result<()> {
    let _g = MLIR_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let src = r#"
>>TURN EC-BOUND-REF-MOD SSRANGE-GROUP-BOUNDS CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. DISP-MLIR-GUARD.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-LEN PIC 9 VALUE 3.
01 GRP.
   05 PART-A PIC X(2) VALUE "AB".
   05 PART-B PIC X(2) VALUE "CD".
PROCEDURE DIVISION.
    DISPLAY PART-A(1:WS-LEN) UPON PRINTER
        ON EXCEPTION DISPLAY "EX" UPON SYSPUNCH
        NOT ON EXCEPTION DISPLAY "OK" UPON SYSPCH
    END-DISPLAY.
    DISPLAY PART-B UPON PRINTER
        NOT ON EXCEPTION DISPLAY "OK2" UPON SYSLST
    END-DISPLAY.
    DISPLAY PART-B UPON SYSLST.
    STOP RUN.
"#;
    let (sm, interner, hir) = compile_free_to_hir(src, Dialect::Gnu)?;
    let ctx = CobolMlirContext::new();
    let cobol_mod = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &cobol_mod,
        OptimizationLevel::O0,
        MainEntryMode::EmitMain,
    )?;
    Ok(())
}
