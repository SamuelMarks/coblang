//! Modularized integration tests for `lower_hir_coverage`.

use coblang_common::{
    ByteLength, ByteOffset, Dialect, ExpansionId, FileId, Result, SourceFormat, SourceSpan,
    SymbolId,
};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::ast::{
    CallArg, CompilationGroup, CompilationUnit, CorrespondingMode, DivideOrientation, Expr,
    FunctionCallSyntax, PassingMode, RoundedTarget, RoundingSpec, Sentence, SizeErrorHandlers,
    Stmt, SubscriptItem, ValueAtom,
};
use coblang_syntax::parse_preprocessed_unit;
use std::path::Path;

/// Child test slice `part2`.
mod part2;

/// Dummy span helper for synthetic AST edge cases.
const fn span() -> SourceSpan {
    SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::new(1),
        ExpansionId::ROOT,
    )
}

/// Preprocesses and parses `src` into `(CompilationGroup, SymbolInterner, DiagnosticSink)`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dialect` - Target COBOL dialect.
///
/// # Errors
///
/// Returns an error if preprocessing or parsing exceeds resource limits.
fn parse_only(
    src: &str,
    dialect: Dialect,
) -> Result<(CompilationGroup, SymbolInterner, DiagnosticSink)> {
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
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 500);
    let unit = preprocess_source_file(
        "lower_test.cob",
        Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let mut interner = SymbolInterner::new();
    let grp = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    Ok((grp, interner, sink))
}

/// Preprocesses, parses, and lowers `src` into `(Option<ResolvedHirModule>, DiagnosticSink)`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dialect` - Target COBOL dialect.
///
/// # Errors
///
/// Returns an error only if preprocessing or parsing exceeds configured resource limits.
fn lower_cobol(
    src: &str,
    dialect: Dialect,
) -> Result<(Option<coblang_hir::ResolvedHirModule>, DiagnosticSink)> {
    let dcfg = DialectConfig::for_dialect(dialect);
    let (grp, mut interner, mut sink) = parse_only(src, dialect)?;
    match lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink) {
        Ok(hir) => Ok((Some(hir), sink)),
        Err(coblang_common::CoblangError::SemanticError { .. }) => Ok((None, sink)),
        Err(other) => Err(other),
    }
}

/// Helper lowering free-format `src` with an explicit [`DialectConfig`].
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `cfg` - Explicit [`DialectConfig`] with feature-rule overrides.
///
/// # Errors
///
/// Returns an error if preprocessing, parsing, or HIR lowering fails.
fn lower_with_dialect_cfg(src: &str, cfg: &DialectConfig) -> Result<DiagnosticSink> {
    let mut sm = SourceMap::new();
    let mut sk = DiagnosticSink::new(WarningPolicy::new(), 500);
    let resolver = InMemoryCopybookResolver::new();
    let pp = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let u = preprocess_source_file("s11g.cob", Path::new("."), src, &pp, &mut sm, &mut sk)?;
    let mut int = SymbolInterner::new();
    let g = parse_preprocessed_unit(&u, cfg, &mut int, &mut sk)?;
    let _ignored = lower_compilation_group(&g, cfg, &mut int, &mut sk)?;
    Ok(sk)
}

/// Covers `PROGRAM-ID`, `REPORT SECTION`, `DECLARATIVES`, `SPECIAL-NAMES`, sections, and nested programs.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn program_special_names_declaratives_and_nested_programs() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. MAIN-UNIT.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    SYSERR IS MY-ERR-DEV
    ALPHABET MY-ALPHA IS STANDARD-1
    SYMBOLIC CHARACTERS SYM-A SYM-BIG ARE 66 999
    CLASS CLS-DIGITS IS "0" THRU "9"
    CURRENCY SIGN IS "EUR" WITH PICTURE SYMBOL '$'
    CONSOLE IS CRT
    SWITCH-0 IS SW-ZERO ON STATUS IS SW-ON OFF STATUS IS SW-OFF.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-MAIN ASSIGN TO "main.dat".
DATA DIVISION.
FILE SECTION.
FD F-MAIN REPORT IS REP-ONE.
01 F-MAIN-REC PIC X(10).
WORKING-STORAGE SECTION.
01 WS-AMT PIC $99 VALUE 12.
REPORT SECTION.
RD REP-ONE PAGE LIMIT IS 10.
01 TYPE DETAIL LINE 1.
   05 COL 1 PIC X(4) SOURCE F-MAIN-REC.
PROCEDURE DIVISION.
DECLARATIVES.
DECL-SEC SECTION.
    USE AFTER STANDARD ERROR PROCEDURE ON F-MAIN.
    DISPLAY "DECL-INIT".
DECL-PARA.
    DISPLAY "DECL-PARA".
END DECLARATIVES.
    DISPLAY "ENTRY" SYM-A SYM-BIG.
TOP-PARA.
    DISPLAY "TOP".
MAIN-SEC SECTION.
    DISPLAY "SEC-INIT".
SEC-PARA.
    STOP RUN.

IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-COMMON IS COMMON.
PROCEDURE DIVISION.
    GOBACK.
END PROGRAM SUB-COMMON.

IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-LOCAL.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    CURRENCY SIGN IS "$".
PROCEDURE DIVISION.
    GOBACK RETURNING 0.
END PROGRAM SUB-LOCAL.
END PROGRAM MAIN-UNIT.
"#;
    let (hir_opt, sink) = lower_cobol(src, Dialect::Cobol2023)?;
    assert!(!sink.has_errors());
    let hir = hir_opt.ok_or_else(|| coblang_common::CoblangError::InvalidCli {
        message: String::from("expected resolved HIR"),
    })?;
    assert_eq!(hir.0.programs.len(), 1);
    assert_eq!(hir.0.programs.first().map_or(0, |p| p.nested.len()), 2);
    Ok(())
}

/// Covers `FUNCTION-ID`, `CLASS-ID` (`FACTORY` & `OBJECT`), and `INTERFACE-ID` HIR lowering.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn function_class_and_interface_units_lowering() -> Result<()> {
    let src = r"IDENTIFICATION DIVISION.
FUNCTION-ID. FN-DOUBLE.
DATA DIVISION.
LINKAGE SECTION.
01 LK-IN PIC 9(4).
01 LK-OUT PIC 9(4).
PROCEDURE DIVISION USING LK-IN RETURNING LK-OUT.
    COMPUTE LK-OUT = LK-IN * 2.
    GOBACK.
END FUNCTION FN-DOUBLE.

IDENTIFICATION DIVISION.
CLASS-ID. CLS-BASE.
END CLASS CLS-BASE.

IDENTIFICATION DIVISION.
CLASS-ID. CLS-SAMPLE INHERITS CLS-BASE.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS CLS-BASE.
FACTORY.
PROCEDURE DIVISION.
METHOD-ID. FAC-METH.
PROCEDURE DIVISION.
    GOBACK.
END METHOD FAC-METH.
END FACTORY.
OBJECT.
PROCEDURE DIVISION.
METHOD-ID. OBJ-METH.
PROCEDURE DIVISION.
    GOBACK.
END METHOD OBJ-METH.
END OBJECT.
END CLASS CLS-SAMPLE.

IDENTIFICATION DIVISION.
INTERFACE-ID. IFC-BASE.
END INTERFACE IFC-BASE.

IDENTIFICATION DIVISION.
INTERFACE-ID. IFC-SAMPLE INHERITS IFC-BASE.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    INTERFACE IFC-BASE.
PROCEDURE DIVISION.
METHOD-ID. IFC-METH.
PROCEDURE DIVISION.
    GOBACK.
END METHOD IFC-METH.
END INTERFACE IFC-SAMPLE.
";
    let (hir_opt, sink) = lower_cobol(src, Dialect::Cobol2023)?;
    assert!(!sink.has_errors());
    let hir = hir_opt.ok_or_else(|| coblang_common::CoblangError::InvalidCli {
        message: String::from("expected resolved HIR"),
    })?;
    assert_eq!(hir.0.functions.len(), 1);
    assert_eq!(hir.0.classes.len(), 4);
    Ok(())
}

/// Covers `SymbolInterner` capacity exhaustion across `BuiltinSymbols::new` and all unit kinds.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn interner_capacity_exhaustion_across_all_unit_kinds() -> Result<()> {
    let dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 20);

    // 1. Exhaustion inside `BuiltinSymbols::new` (limit < 52).
    let (grp_prog, _, _) = parse_only(
        "IDENTIFICATION DIVISION.
PROGRAM-ID. P.
PROCEDURE DIVISION.
STOP RUN.
",
        Dialect::Cobol2023,
    )?;
    assert!(
        lower_compilation_group(
            &grp_prog,
            &dcfg,
            &mut SymbolInterner::with_limit(4),
            &mut sink
        )
        .is_err()
    );

    // 2. Exhaustion inside `Program` (`solve_data_division` special registers need > 52 symbols).
    assert!(
        lower_compilation_group(
            &grp_prog,
            &dcfg,
            &mut SymbolInterner::with_limit(55),
            &mut sink
        )
        .is_err()
    );

    // 3. Exhaustion inside `Function`, `Class`, and `Interface` method lowering.
    let (grp_fn, _, _) = parse_only(
        "IDENTIFICATION DIVISION.
FUNCTION-ID. F.
PROCEDURE DIVISION.
GOBACK.
END FUNCTION F.
",
        Dialect::Cobol2023,
    )?;
    assert!(
        lower_compilation_group(
            &grp_fn,
            &dcfg,
            &mut SymbolInterner::with_limit(55),
            &mut sink
        )
        .is_err()
    );

    let (grp_cls, _, _) = parse_only(
        "IDENTIFICATION DIVISION.
CLASS-ID. C.
OBJECT.
PROCEDURE DIVISION.
METHOD-ID. M.
PROCEDURE DIVISION.
GOBACK.
END METHOD M.
END OBJECT.
END CLASS C.
",
        Dialect::Cobol2023,
    )?;
    assert!(
        lower_compilation_group(
            &grp_cls,
            &dcfg,
            &mut SymbolInterner::with_limit(55),
            &mut sink
        )
        .is_err()
    );

    let (grp_ifc, _, _) = parse_only(
        "IDENTIFICATION DIVISION.
INTERFACE-ID. I.
PROCEDURE DIVISION.
METHOD-ID. M.
PROCEDURE DIVISION.
GOBACK.
END METHOD M.
END INTERFACE I.
",
        Dialect::Cobol2023,
    )?;
    assert!(
        lower_compilation_group(
            &grp_ifc,
            &dcfg,
            &mut SymbolInterner::with_limit(55),
            &mut sink
        )
        .is_err()
    );
    Ok(())
}

/// Covers arithmetic (`ADD`, `SUBTRACT`, `MULTIPLY`, `DIVIDE`, `COMPUTE`) and `CORRESPONDING` desugaring.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn arithmetic_and_corresponding_desugaring_coverage() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. ARITH-LOWER.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 A PIC S9(4) VALUE 10.
01 B PIC S9(4) VALUE 20.
01 C PIC S9(4) VALUE 0.
01 ED PIC Z(4)9.
01 S1 PIC X(6) VALUE "HELLO ".
01 GRP-SRC.
   05 FILLER PIC X(2).
   05 NUM-F PIC 9(3).
   05 MIX-NUM PIC 9(2).
   05 STR-F PIC X(3).
   05 REDEF-F REDEFINES STR-F PIC X(3).
   05 REDEF-ONLY PIC X(3).
   05 DIM-ONLY PIC X(2).
   05 TBL-F OCCURS 2 TIMES INDEXED BY IDX-A PIC X(2).
   05 SUB-GRP.
      10 LEAF-X PIC X(2).
   05 MISMATCH-F PIC X(2).
   05 GRP-TO-EL.
      10 G-LEAF PIC X.
01 GRP-DST.
   05 FILLER PIC 9(2).
   05 NUM-F PIC 9(3).
   05 MIX-NUM PIC X(2).
   05 STR-F PIC X(3).
   05 REDEF-F REDEFINES STR-F PIC X(3).
   05 REDEF-ONLY REDEFINES STR-F PIC X(3).
   05 DIM-ONLY OCCURS 2 TIMES PIC X(2).
   05 TBL-F OCCURS 2 TIMES PIC X(2).
   05 SUB-GRP.
      10 LEAF-X PIC X(2).
   05 MISMATCH-F.
      10 INNER-M PIC X(2).
   05 GRP-TO-EL PIC X.
PROCEDURE DIVISION.
    ADD A B TO C ROUNDED, A
        ON SIZE ERROR DISPLAY "SE"
        NOT ON SIZE ERROR DISPLAY "OK"
    END-ADD.
    ADD A TO B GIVING C ROUNDED, ED.
    ADD A B GIVING C.
    ADD CORRESPONDING GRP-SRC TO GRP-DST ROUNDED.
    SUBTRACT A B FROM C.
    SUBTRACT A FROM B GIVING C ROUNDED.
    SUBTRACT CORRESPONDING GRP-SRC FROM GRP-DST.
    MULTIPLY A BY B.
    MULTIPLY A BY B GIVING C ROUNDED.
    DIVIDE A INTO B.
    DIVIDE A INTO B GIVING C REMAINDER A.
    DIVIDE A BY B GIVING ED REMAINDER B.
    COMPUTE C ROUNDED = +A + (-B) - (A * B / 2 ** 1) + (IDX-A + 1) + (1 + IDX-A).
    MOVE "HI" & S1(1:2) & S1(2:) & LEAF-X OF SUB-GRP OF GRP-SRC TO S1.
    MOVE CORRESPONDING GRP-SRC TO GRP-DST.
    SET IDX-A TO 1.
    STOP RUN.
"#;
    let (hir_opt, sink) = lower_cobol(src, Dialect::Cobol2023)?;
    assert!(!sink.has_errors());
    assert!(hir_opt.is_some());
    Ok(())
}

/// Covers negative/error paths in `MOVE`, `MOVE CORRESPONDING`, `ADD CORRESPONDING`, and unresolved places.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn move_and_arith_corresponding_error_branches() -> Result<()> {
    let err_src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. CORR-ERR.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 ELEM-A PIC 9(3).
01 ELEM-B PIC 9(3).
   88 IS-ZERO VALUE 0.
01 GRP-OK.
   05 ELEM-A PIC 9(3).
PROCEDURE DIVISION.
    MOVE 123 TO UNDEF-DST, IS-ZERO.
    MOVE CORRESPONDING "LIT" TO GRP-OK.
    MOVE CORRESPONDING IS-ZERO TO GRP-OK.
    MOVE CORRESPONDING UNDEF-SRC TO GRP-OK.
    MOVE CORRESPONDING ELEM-A TO ELEM-B, UNDEF-DST, GRP-OK.
    ADD CORRESPONDING UNDEF-SRC TO GRP-OK.
    ADD CORRESPONDING GRP-OK TO UNDEF-DST.
    ADD 1 TO UNDEF-DST.
    COMPUTE UNDEF-DST = UNDEF-EXPR-VAR.
    DIVIDE 2 INTO 4 GIVING ELEM-A REMAINDER UNDEF-REM.
    STOP RUN.
"#;
    let (hir_opt, sink) = lower_cobol(err_src, Dialect::Cobol2023)?;
    assert!(hir_opt.is_none());
    assert!(sink.error_count() >= 8);
    Ok(())
}

/// Covers conditions (`88`, switches, class/sign/omitted checks, abbreviated relations) and control flow.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn conditions_and_control_flow_lowering_coverage() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. COND-FLOW.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    SWITCH-1 IS SW1-MNEM ON STATUS IS SW1-ON
    CLASS CLS-ALPHA IS "A" THRU "Z".
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K-TEN VALUE 10.
78 K-TXT VALUE "AB".
78 K-FLT VALUE 1.5E1.
01 NUM-X PIC S9(3) VALUE 5.
   88 X-SINGLE VALUE 5.
   88 X-MULTI VALUE 1, 10 THRU 20.
01 STR-X PIC X(4) VALUE "ABCD".
01 TBL-G.
   05 TBL-EL OCCURS 3 TIMES PIC 9(2).
LINKAGE SECTION.
01 LK-OPT PIC X(2).
PROCEDURE DIVISION USING OPTIONAL LK-OPT.
P-START.
    IF TRUE AND NOT FALSE OR X-SINGLE OR X-MULTI OR SW1-ON
        DISPLAY "B1" WITH NO ADVANCING
    ELSE
        DISPLAY "B2"
    END-IF.
    IF LK-OPT IS OMITTED OR LK-OPT IS NOT OMITTED
        DISPLAY K-TEN K-TXT K-FLT
    END-IF.
    IF NUM-X IS POSITIVE OR NUM-X IS NEGATIVE OR NUM-X IS NOT ZERO
        DISPLAY ADDRESS OF STR-X LENGTH OF STR-X
    END-IF.
    IF STR-X IS NUMERIC OR STR-X IS ALPHABETIC
        OR STR-X IS ALPHABETIC-LOWER OR STR-X IS ALPHABETIC-UPPER
        OR STR-X IS KANJI OR STR-X IS NOT CLS-ALPHA
        DISPLAY N"AB" NX"0041" U"CD" UX"42" 1.25 2.5E2 ZERO SPACES
    END-IF.
    IF NUM-X = 1 OR > 2 AND NOT < 3 OR <= 4 OR >= 5 OR <> 6 OR NOT X-SINGLE
        PERFORM P-MID
        PERFORM P-MID THRU P-END
    END-IF.
    PERFORM DISPLAY "ONCE" END-PERFORM.
    PERFORM 2 TIMES DISPLAY "T" END-PERFORM.
    PERFORM WITH TEST BEFORE UNTIL NUM-X > 9 DISPLAY "U1" END-PERFORM.
    PERFORM WITH TEST AFTER UNTIL NUM-X = 0 DISPLAY "U2" END-PERFORM.
    PERFORM WITH TEST BEFORE VARYING NUM-X FROM 1 BY 1 UNTIL NUM-X > 3 DISPLAY "V1" END-PERFORM.
    PERFORM WITH TEST AFTER VARYING NUM-X FROM 1 BY 1 UNTIL NUM-X > 2 DISPLAY "V2" END-PERFORM.
    GO TO P-MID P-END DEPENDING ON NUM-X.
P-MID.
    CALL "EXT-SUB" USING BY REFERENCE STR-X OMITTED RETURNING NUM-X
        ON EXCEPTION DISPLAY "EX"
        NOT ON EXCEPTION DISPLAY "OK"
    END-CALL.
    CALL "EXT-NO-RET".
    GO TO P-END.
P-END.
    STOP "DONE".
    STOP RUN RETURNING 0.
"#;
    let (hir_opt, sink) = lower_cobol(src, Dialect::Gnu)?;
    assert!(!sink.has_errors(), "unexpected: {:?}", sink.diagnostics());
    assert!(hir_opt.is_some());
    Ok(())
}

/// Covers invalid conditions, unresolved `PERFORM` / `GO TO` / `OMITTED`, and intrinsics.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn invalid_conditions_and_intrinsics_coverage() -> Result<()> {
    let ok_intrinsics = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. INTR-OK.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 S-OUT PIC X(20).
01 N-OUT PIC N(10).
01 NUM-OUT PIC 9(4).
01 TBL-NUM.
   05 ITEM-N OCCURS 3 TIMES PIC 9(2).
PROCEDURE DIVISION.
    MOVE FUNCTION TRIM(" HI ") TO S-OUT.
    MOVE FUNCTION NATIONAL-OF("AB") TO N-OUT.
    COMPUTE NUM-OUT = FUNCTION SUM(ITEM-N(ALL)) + FUNCTION LENGTH("ABC") + FUNCTION ORD-MAX(ALL).
    STOP RUN.
"#;
    let (hir_ok, sink_ok) = lower_cobol(ok_intrinsics, Dialect::Cobol2023)?;
    assert!(!sink_ok.has_errors());
    assert!(hir_ok.is_some());

    let bad_conds = r"IDENTIFICATION DIVISION.
PROGRAM-ID. COND-BAD.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 PLAIN-VAR PIC 9(4).
01 OTHER-VAR PIC 9(4).
PROCEDURE DIVISION.
    IF PLAIN-VAR = 1 OR OTHER-VAR OR NO-SUCH-ABBREV
        CONTINUE
    END-IF.
    IF PLAIN-VAR OR NO-SUCH-COND OR NO-SUCH-OMIT IS OMITTED
        PERFORM NO-SUCH-P1
        PERFORM PLAIN-PARA THRU NO-SUCH-P2
        GO TO NO-SUCH-P3
    END-IF.
PLAIN-PARA.
    STOP RUN.
";
    let (hir_bad, sink_bad) = lower_cobol(bad_conds, Dialect::Cobol2023)?;
    assert!(hir_bad.is_none());
    assert!(sink_bad.error_count() >= 5);
    Ok(())
}

/// Covers all checked high-level verbs (`ACCEPT`, `ALLOCATE`, `ALTER`, `CANCEL`, `EVALUATE`,
/// `EXHIBIT`, `FREE`, `INITIALIZE`, `INSPECT`, `READ`, `REWRITE`, `SEARCH`, `STRING`, `UNSTRING`,
/// `VALIDATE`, `WRITE`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn checked_high_level_verbs_lowering_coverage() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. HIGH-CHECKED.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-IO ASSIGN TO "io.dat"
        ORGANIZATION IS INDEXED
        ACCESS MODE IS DYNAMIC
        RECORD KEY IS IO-KEY.
DATA DIVISION.
FILE SECTION.
FD F-IO.
01 IO-REC.
   05 IO-KEY PIC X(4).
   05 IO-BODY PIC X(6).
WORKING-STORAGE SECTION.
01 WS-BUF PIC X(10).
01 WS-CNT PIC 9(4).
01 WS-PTR USAGE POINTER.
01 WS-BASED PIC X(8) BASED.
01 TBL-BOX.
   05 TBL-ROW OCCURS 4 TIMES INDEXED BY ROW-IDX PIC X(4).
PROCEDURE DIVISION.
P-ONE.
    ACCEPT WS-BUF ON EXCEPTION DISPLAY "E" END-ACCEPT.
    ALLOCATE 16 CHARACTERS RETURNING WS-PTR.
    ALLOCATE WS-BASED.
    ALTER P-ONE TO PROCEED TO P-TWO.
    CANCEL "MOD-A".
    EVALUATE WS-CNT ALSO TRUE
        WHEN ANY ALSO WS-CNT = 0
            DISPLAY "ANY"
        WHEN 1 THRU 5 ALSO 1 = 1
            DISPLAY "RNG"
        WHEN 6 ALSO ANY
            DISPLAY "SIX"
        WHEN OTHER
            DISPLAY "OTH"
    END-EVALUATE.
    EXHIBIT NAMED WS-BUF.
    FREE WS-PTR.
    INITIALIZE WS-BUF REPLACING ALPHANUMERIC DATA BY "X".
    INSPECT WS-BUF TALLYING WS-CNT FOR CHARACTERS WS-CNT FOR ALL "A".
    INSPECT WS-BUF REPLACING CHARACTERS BY "B" ALL "B" BY "C".
    INSPECT WS-BUF CONVERTING "ABC" TO "XYZ".
    READ F-IO.
    READ F-IO INTO WS-BUF KEY IS IO-KEY INVALID KEY DISPLAY "IK" END-READ.
    WRITE IO-REC.
    WRITE IO-REC FROM WS-BUF.
    REWRITE IO-REC.
    REWRITE IO-REC FROM WS-BUF.
    SEARCH TBL-ROW VARYING ROW-IDX AT END DISPLAY "END" WHEN TBL-ROW(ROW-IDX) = "ABCD" DISPLAY "HIT" END-SEARCH.
    SEARCH TBL-ROW WHEN TBL-ROW(ROW-IDX) = "WXYZ" CONTINUE END-SEARCH.
    STRING "A" DELIMITED BY SIZE INTO WS-BUF WITH POINTER WS-CNT END-STRING.
    STRING "B" DELIMITED BY SIZE INTO WS-BUF END-STRING.
    UNSTRING WS-BUF DELIMITED BY " " INTO IO-KEY WITH POINTER WS-CNT TALLYING IN WS-CNT END-UNSTRING.
    UNSTRING WS-BUF DELIMITED BY " " INTO IO-KEY END-UNSTRING.
    VALIDATE WS-BUF.
P-TWO.
    STOP RUN.
"#;
    let (hir_opt, sink) = lower_cobol(src, Dialect::Gnu)?;
    assert!(!sink.has_errors());
    assert!(hir_opt.is_some());
    Ok(())
}

/// Covers all 28 pure tag-stamped M8–M20 high-level verbs (`CLOSE` through `XML PARSE`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pure_tag_high_level_verbs_lowering_coverage() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. HIGH-PURE.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-DAT ASSIGN TO "d.dat".
    SELECT F-SRT ASSIGN TO "s.dat".
DATA DIVISION.
FILE SECTION.
FD F-DAT REPORT IS R-TEST.
01 DAT-REC PIC X(8).
SD F-SRT.
01 SRT-REC.
   05 SRT-KEY PIC X(4).
WORKING-STORAGE SECTION.
01 WS-DOC PIC X(32).
01 WS-OBJ USAGE OBJECT REFERENCE.
01 WS-TBL.
   05 WS-EL OCCURS 4 TIMES ASCENDING KEY IS WS-EL PIC X(2).
REPORT SECTION.
RD R-TEST PAGE LIMIT IS 10.
01 R-DTL TYPE DETAIL LINE 1.
   05 COL 1 PIC X(4) SOURCE WS-DOC.
PROCEDURE DIVISION.
DECLARATIVES.
REP-DECL SECTION.
    USE BEFORE REPORTING R-DTL.
    SUPPRESS PRINTING.
END DECLARATIVES.
MAIN-BODY SECTION.
P-MAIN.
    OPEN INPUT F-DAT.
    START F-DAT.
    DELETE F-DAT.
    UNLOCK F-DAT.
    CLOSE F-DAT.
    COMMIT.
    ROLLBACK.
    CONTINUE.
    ENTRY "ALT-ENTRY".
    INITIATE R-TEST.
    GENERATE R-DTL.
    TERMINATE R-TEST.
    INVOKE WS-OBJ "PING".
    JSON GENERATE WS-DOC FROM WS-TBL.
    JSON PARSE WS-DOC INTO WS-TBL.
    XML GENERATE WS-DOC FROM WS-TBL.
    XML PARSE WS-DOC PROCESSING PROCEDURE P-XML.
    SORT F-SRT ON ASCENDING KEY SRT-KEY USING F-DAT GIVING F-DAT.
    MERGE F-SRT ON ASCENDING KEY SRT-KEY USING F-DAT F-DAT GIVING F-DAT.
    SORT WS-EL.
    RELEASE SRT-REC.
    RETURN F-SRT.
    TRANSFORM WS-DOC CHARACTERS FROM "A" TO "B".
    RAISE.
    RESUME.
    IF 1 = 2 NEXT SENTENCE END-IF.
    EXIT PARAGRAPH.
P-XML.
    STOP RUN.
"#;
    let (hir_opt, sink) = lower_cobol(src, Dialect::Gnu)?;
    assert!(!sink.has_errors());
    assert!(hir_opt.is_some());
    Ok(())
}

/// Covers synthetic `ValueAtom::Identifier`, `InlineInvoke`, and uninterned bare repository calls.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn synthetic_inline_invoke_and_identifier_atom_branches() -> Result<()> {
    let base_src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. SYN-LOWER.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K-NUM VALUE 1.
78 K-STR VALUE "A".
01 V-NUM PIC 9 VALUE 0.
PROCEDURE DIVISION.
    STOP RUN.
"#;
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let (mut grp, mut interner, mut sink) = parse_only(base_src, Dialect::Gnu)?;
    let k_num = interner.intern("K-NUM")?;
    let k_str = interner.intern("K-STR")?;
    let v_num = interner.intern("V-NUM")?;
    let meth_sym = interner.intern("DO-IT")?;

    let inline_inv = Expr::InlineInvoke {
        receiver: Box::new(Expr::Literal {
            atom: ValueAtom::Identifier(k_str),
            span: span(),
        }),
        method: meth_sym,
        args: vec![
            CallArg::Value {
                mode: PassingMode::ByReference,
                expr: Expr::Literal {
                    atom: ValueAtom::Identifier(k_num),
                    span: span(),
                },
            },
            CallArg::Omitted(span()),
        ],
        span: span(),
    };
    let bogus_fn = Expr::FunctionCall {
        name: SymbolId::new(999_999),
        syntax: FunctionCallSyntax::BareRepository,
        args: vec![SubscriptItem::Expr(Expr::Literal {
            atom: ValueAtom::Identifier(v_num),
            span: span(),
        })],
        refmod: None,
        span: span(),
    };
    if let Some(CompilationUnit::Program(prog)) = grp.units.first_mut() {
        prog.procedure.initial_sentences.push(Sentence {
            statements: vec![Stmt::Display {
                operands: vec![inline_inv, bogus_fn],
                upon: None,
                advancing: coblang_syntax::ast::DisplayAdvancing::AdvanceLine,
                screen_ext: None,
                handlers: coblang_syntax::ast::EventHandlers::default(),
                span: span(),
            }],
            span: span(),
        });
    }
    let res = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink)?;
    assert_eq!(res.0.programs.len(), 1);
    Ok(())
}

/// Covers synthetic empty arithmetic `operands` and `GIVING` statements with `rhs: None`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn synthetic_empty_arith_and_missing_rhs_branches() -> Result<()> {
    let base_src = "IDENTIFICATION DIVISION.\nPROGRAM-ID. SYN-AR.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 V-NUM PIC 9 VALUE 0.\nPROCEDURE DIVISION.\nSTOP RUN.\n";
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let (mut grp, mut interner, mut sink) = parse_only(base_src, Dialect::Gnu)?;
    let v_num = interner.intern("V-NUM")?;
    let v_ref = coblang_syntax::ast::DataRef {
        name: coblang_syntax::ast::QualifiedName {
            base: v_num,
            qualifiers: Vec::new(),
            span: span(),
        },
        subscripts: Vec::new(),
        refmod: None,
        modifier: coblang_syntax::ast::DataRefModifier::Plain,
        span: span(),
    };
    let rt = RoundedTarget {
        target: v_ref.clone(),
        rounding: RoundingSpec::Unrounded,
    };
    if let Some(CompilationUnit::Program(prog)) = grp.units.first_mut() {
        prog.procedure.initial_sentences.push(Sentence {
            statements: vec![
                Stmt::Add {
                    mode: CorrespondingMode::Standard,
                    operands: Vec::new(),
                    to_giving_mid: None,
                    to_targets: vec![rt.clone()],
                    giving_targets: Vec::new(),
                    size_error: SizeErrorHandlers::default(),
                    span: span(),
                },
                Stmt::Add {
                    mode: CorrespondingMode::Corresponding,
                    operands: Vec::new(),
                    to_giving_mid: None,
                    to_targets: vec![rt.clone()],
                    giving_targets: Vec::new(),
                    size_error: SizeErrorHandlers::default(),
                    span: span(),
                },
                Stmt::Subtract {
                    mode: CorrespondingMode::Standard,
                    subtrahends: Vec::new(),
                    from_giving_minuend: None,
                    from_targets: Vec::new(),
                    giving_targets: vec![rt.clone()],
                    size_error: SizeErrorHandlers::default(),
                    span: span(),
                },
                Stmt::Multiply {
                    lhs: Expr::Data(v_ref.clone()),
                    rhs: None,
                    by_targets: Vec::new(),
                    giving_targets: vec![rt.clone()],
                    size_error: SizeErrorHandlers::default(),
                    span: span(),
                },
                Stmt::Divide {
                    orientation: DivideOrientation::Into,
                    lhs: Expr::Data(v_ref),
                    rhs: None,
                    into_targets: Vec::new(),
                    giving_targets: vec![rt],
                    remainder: None,
                    size_error: SizeErrorHandlers::default(),
                    span: span(),
                },
            ],
            span: span(),
        });
    }
    let res = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink)?;
    assert_eq!(res.0.programs.len(), 1);
    Ok(())
}

/// Covers default `INITIALIZE`, `INITIALIZE WITH FILLER` / `TO VALUE`, and `EXIT` variants (`PlainEndpoint`, `Program`, `Function`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn initialize_and_exit_variants_lowering_coverage() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. INIT-EXIT-TEST.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    SYSOUT IS MY-DEV.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC X(4) VALUE "ABCD".
PROCEDURE DIVISION.
P-MAIN.
    INITIALIZE WS-A.
    INITIALIZE WS-A WITH FILLER.
    INITIALIZE WS-A ALL TO VALUE.
    DISPLAY WS-A UPON SYSERR.
    DISPLAY WS-A UPON MY-DEV.
    DISPLAY WS-A UPON ENVIRONMENT-NAME.
    DISPLAY WS-A UPON ENVIRONMENT-VALUE.
    DISPLAY WS-A UPON ARGUMENT-NUMBER.
    DISPLAY WS-A UPON COMMAND-LINE.
    EXIT.
    EXIT PROGRAM.
END PROGRAM INIT-EXIT-TEST.
IDENTIFICATION DIVISION.
FUNCTION-ID. FN-EXIT-TEST.
DATA DIVISION.
LINKAGE SECTION.
01 RET-VAL PIC 9.
PROCEDURE DIVISION RETURNING RET-VAL.
    MOVE 1 TO RET-VAL.
    EXIT FUNCTION.
END FUNCTION FN-EXIT-TEST.
"#;
    let (hir_opt, sink) = lower_cobol(src, Dialect::Cobol2023)?;
    assert!(!sink.has_errors(), "unexpected: {:?}", sink.diagnostics());
    assert!(hir_opt.is_some());
    Ok(())
}

/// Verifies `DisplaySignMode::Ebcdic`, out-of-line `PERFORM ... UNTIL`, in-place `DIVIDE ... REMAINDER`,
/// all `INITIALIZE REPLACING` categories, and all 8 ISO 2023 `ROUNDED MODE IS` keywords.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn ebcdic_sign_rounded_modes_and_init_categories_lowering_coverage() -> Result<()> {
    let extra_src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. INIT-ROUND-DIV.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-GRP.
   05 F-ALPHA PIC A(2).
   05 F-AN PIC X(2).
   05 F-NUM PIC 9(4).
   05 F-REM PIC 9(4).
PROCEDURE DIVISION.
P-ENTRY.
    PERFORM P-BODY UNTIL F-NUM > 10.
    DIVIDE 2 INTO F-NUM REMAINDER F-REM.
    ADD 1 TO F-NUM ROUNDED MODE IS TRUNCATION.
    ADD 1 TO F-NUM ROUNDED MODE IS NEAREST-EVEN.
    ADD 1 TO F-NUM ROUNDED MODE IS NEAREST-TOWARD-ZERO.
    ADD 1 TO F-NUM ROUNDED MODE IS PROHIBITED.
    ADD 1 TO F-NUM ROUNDED MODE IS TOWARD-GREATER.
    ADD 1 TO F-NUM ROUNDED MODE IS TOWARD-LESSER.
    ADD 1 TO F-NUM ROUNDED MODE IS AWAY-FROM-ZERO.
    ADD 1 TO F-NUM ROUNDED MODE IS NEAREST-AWAY-FROM-ZERO.
    INITIALIZE WS-GRP REPLACING
        ALPHABETIC BY "AA"
        ALPHANUMERIC BY "XX"
        ALPHANUMERIC-EDITED BY "XE"
        NUMERIC BY 1
        NUMERIC-EDITED BY 2
        NATIONAL BY "NN"
        NATIONAL-EDITED BY "NE"
        UTF-8 BY "UU"
        BOOLEAN BY 0
        DATA-POINTER BY 0
        INDEX BY 1
        OBJECT-REFERENCE BY 0
        UNKNOWN-CATEGORY BY 0.
    STOP RUN.
P-BODY.
    ADD 1 TO F-NUM.
"#;
    let mut ebcdic_sign_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    ebcdic_sign_cfg.apply_conf_key_value("sign-ebcdic", "yes", "<test>", 1)?;
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink2 = DiagnosticSink::new(WarningPolicy::new(), 100);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &ebcdic_sign_cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let unit = preprocess_source_file(
        "extra.cob",
        Path::new("."),
        extra_src,
        &pp_cfg,
        &mut sm,
        &mut sink2,
    )?;
    let grp2 = parse_preprocessed_unit(&unit, &ebcdic_sign_cfg, &mut interner, &mut sink2)?;
    let lowered2 = lower_compilation_group(&grp2, &ebcdic_sign_cfg, &mut interner, &mut sink2)?;
    assert_eq!(lowered2.0.programs.len(), 1);
    let (bad_div, bad_sink) = lower_cobol(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. BD.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 R PIC 9.\nPROCEDURE DIVISION.\n    DIVIDE 2 INTO UNDEF-Q REMAINDER R.\n",
        Dialect::Gnu,
    )?;
    assert!(bad_div.is_none() && bad_sink.has_errors());
    Ok(())
}
