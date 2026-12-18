//! Sema branch-coverage tests ported from Track `10H` (`m8_flow`, `m9_tables`, `m09a_verbs`,
//! `intrinsics`, and `m13_exceptions`).

use coblang_common::{CoblangError, Dialect, Result, SourceFormat};
use coblang_diag::{
    BoundCheckToggle, DiagnosticSink, DialectConfig, FeatureDisposition, RefModZeroLengthPolicy,
    SourceMap, SubscriptCheckScope, SymbolInterner, WarningPolicy,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

/// Preprocesses, parses, and runs `coblang-sema` expecting zero diagnostics errors.
///
/// # Arguments
///
/// * `file_name` - Logical source filename.
/// * `format` - [`SourceFormat`] (`Free` or `Fixed`).
/// * `src` - COBOL source text.
/// * `dcfg` - [`DialectConfig`] settings.
/// * `wpol` - [`WarningPolicy`] settings.
///
/// # Errors
///
/// Returns `CoblangError::InvalidCli` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn run_sema_clean(
    file_name: &str,
    format: SourceFormat,
    src: &str,
    dcfg: &DialectConfig,
    wpol: WarningPolicy,
) -> Result<()> {
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: format,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::CompileDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(wpol, 200);
    let unit = preprocess_source_file(
        file_name,
        std::path::Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let grp = parse_preprocessed_unit(&unit, dcfg, &mut interner, &mut sink)?;
    let _hir = lower_compilation_group(&grp, dcfg, &mut interner, &mut sink)?;
    if sink.has_errors() {
        return Err(CoblangError::InvalidCli {
            message: format!(
                "{file_name} had unexpected sema errors: {:?}",
                sink.diagnostics()
            ),
        });
    }
    Ok(())
}

/// Preprocesses, parses, and runs `coblang-sema` allowing expected semantic errors.
///
/// # Arguments
///
/// * `file_name` - Logical source filename.
/// * `format` - [`SourceFormat`] (`Free` or `Fixed`).
/// * `src` - COBOL source text.
/// * `dcfg` - [`DialectConfig`] settings.
/// * `wpol` - [`WarningPolicy`] settings.
///
/// # Errors
///
/// Returns `CoblangError` if `parse_preprocessed_unit` or a downstream fallible operation fails.
fn run_sema_any(
    file_name: &str,
    format: SourceFormat,
    src: &str,
    dcfg: &DialectConfig,
    wpol: WarningPolicy,
) -> Result<()> {
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: format,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::CompileDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(wpol, 200);
    let unit = preprocess_source_file(
        file_name,
        std::path::Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let grp = parse_preprocessed_unit(&unit, dcfg, &mut interner, &mut sink)?;
    let _ignored = lower_compilation_group(&grp, dcfg, &mut interner, &mut sink);
    Ok(())
}

/// Exercises `m8_flow` `TEST AFTER` trace hooks, `EVALUATE ANY`/condition, `SET ENVIRONMENT`, and const-numlit warnings.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m8_flow_set_evaluate_and_const_cond_branches() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
    cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::Traceall,
        FeatureDisposition::Ok,
    );
    let mut wpol = WarningPolicy::new();
    wpol.apply_cli_flag("-Wall")?;
    wpol.apply_cli_flag("-Wextra")?;

    let ok_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. M8OK.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A    PIC S9(4) VALUE 1.
01 WS-X    PIC X(4) VALUE 'ABCD'.
01 WS-NATP PIC N(2) USAGE NATIONAL VALUE N'AB'.
   88 C-NAT VALUE N'AB'.
01 WS-UIDX USAGE INDEX.
01 WS-NUM  PIC 9(2) VALUE 0.
   88 C-ZERO VALUE ZERO.
01 WS-TBL.
   05 WS-EL OCCURS 4 TIMES INDEXED BY IDX-A PIC X(2).
PROCEDURE DIVISION.
    PERFORM WITH TEST AFTER UNTIL WS-A = 1
        CONTINUE
    END-PERFORM.
    EVALUATE TRUE
        WHEN WS-A = 1 CONTINUE
    END-EVALUATE.
    EVALUATE WS-A ALSO TRUE
        WHEN ANY ALSO TRUE CONTINUE
    END-EVALUATE.
    SET WS-UIDX TO 5.
    SET IDX-A TO WS-A.
    SET IDX-A TO ZERO.
    SET IDX-A TO -5.
    SET IDX-A TO 99.
    SET ENVIRONMENT 'COB_TEST_K' TO 'V'.
    SET C-ZERO TO TRUE.
    SET C-NAT TO TRUE.
    IF TRUE CONTINUE END-IF.
    IF NOT (0 = 1) CONTINUE END-IF.
    IF (1 = 1) AND (1 = 1) CONTINUE END-IF.
    IF (1 = 1) AND (WS-A = 9) CONTINUE END-IF.
    IF (1 = 1) OR (WS-A = 9) CONTINUE END-IF.
    IF (WS-A = 9) OR (1 = 1) CONTINUE END-IF.
    IF (WS-A = 8) OR (WS-A = 9) CONTINUE END-IF.
    IF 1 <> 1 CONTINUE END-IF.
    IF 1 < 0 CONTINUE END-IF.
    IF 2 <= 1 CONTINUE END-IF.
    IF 1 > 2 CONTINUE END-IF.
    IF 1 >= 2 CONTINUE END-IF.
    IF WS-A = 99
        PERFORM UNTIL FALSE EXIT PERFORM END-PERFORM
        PERFORM UNTIL 1 = 1 EXIT PERFORM END-PERFORM
        PERFORM UNTIL -1 = 1 EXIT PERFORM END-PERFORM
        PERFORM UNTIL 0.0000000000000000001 = 1 EXIT PERFORM END-PERFORM
        PERFORM UNTIL 99999999999999999999999999999999999999 = 1 EXIT PERFORM END-PERFORM
        PERFORM UNTIL (0 = 1) AND (WS-A = 1) EXIT PERFORM END-PERFORM
        PERFORM UNTIL (WS-A = 1) AND (0 = 1) EXIT PERFORM END-PERFORM
        PERFORM UNTIL (0 = 1) OR (WS-A = 1) EXIT PERFORM END-PERFORM
        PERFORM UNTIL (WS-A = 1) OR (0 = 1) EXIT PERFORM END-PERFORM
        PERFORM UNTIL (0 = 1) OR (2 = 3) EXIT PERFORM END-PERFORM
        PERFORM UNTIL NOT TRUE EXIT PERFORM END-PERFORM
        PERFORM UNTIL NOT (NOT (0 = 1)) EXIT PERFORM END-PERFORM
        PERFORM UNTIL NOT ((1 = 1) AND (1 = 1)) EXIT PERFORM END-PERFORM
        PERFORM UNTIL NOT ((1 = 1) AND (WS-A = 1)) EXIT PERFORM END-PERFORM
        PERFORM UNTIL NOT ((WS-A = 1) AND (1 = 1)) EXIT PERFORM END-PERFORM
        PERFORM UNTIL NOT ((1 = 1) OR (WS-A = 1)) EXIT PERFORM END-PERFORM
        PERFORM UNTIL NOT ((WS-A = 1) OR (1 = 1)) EXIT PERFORM END-PERFORM
        PERFORM UNTIL NOT ((WS-A = 1) OR (WS-A = 2)) EXIT PERFORM END-PERFORM
        PERFORM UNTIL NOT (WS-A = 1) EXIT PERFORM END-PERFORM
        PERFORM UNTIL WS-X IS ALPHABETIC EXIT PERFORM END-PERFORM
        PERFORM UNTIL NOT (WS-X IS ALPHABETIC) EXIT PERFORM END-PERFORM
        PERFORM UNTIL 1 <> 1 EXIT PERFORM END-PERFORM
        PERFORM UNTIL 1 < 0 EXIT PERFORM END-PERFORM
        PERFORM UNTIL 2 <= 1 EXIT PERFORM END-PERFORM
        PERFORM UNTIL 1 > 2 EXIT PERFORM END-PERFORM
        PERFORM UNTIL 1 >= 2 EXIT PERFORM END-PERFORM
    END-IF.
    STOP RUN.
";
    run_sema_clean("m8ok.cob", SourceFormat::Free, ok_src, &cfg, wpol)
}

/// Exercises negative `SET` diagnostics across incompatible `INDEX`, `NATIONAL`, and level-`88` operands.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m8_flow_negative_set_diagnostics() -> Result<()> {
    let cfg = DialectConfig::for_dialect(Dialect::Gnu);
    let neg_src = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. M8NEG.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-X   PIC X(4).
01 WS-NAT PIC N(2) USAGE NATIONAL.
01 WS-NUM PIC 9(2).
   88 C-BAD VALUE SPACE.
01 WS-TBL.
   05 WS-EL OCCURS 3 TIMES INDEXED BY IDX-B PIC X(2).
PROCEDURE DIVISION.
    SET IDX-B TO SPACE.
    SET IDX-B TO 1.5.
    SET IDX-B TO WS-NAT.
    SET WS-NAT TO 1.
    SET WS-X TO 1.
    SET WS-X TO IDX-B.
    SET C-BAD TO TRUE.
    STOP RUN.
";
    run_sema_any(
        "m8neg.cob",
        SourceFormat::Free,
        neg_src,
        &cfg,
        WarningPolicy::new(),
    )
}

/// Exercises `intrinsics` `LOCALE` EBCDIC, `REPOSITORY`, `MODULE-ID`, `SUBSTITUTE`, `CONTENT-OF`, `LENGTH` multi-dim/ODO, and `NATIONAL`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn intrinsics_locale_repository_and_multidim_length_branches() -> Result<()> {
    let gnu_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    let src_gnu = "
IDENTIFICATION DIVISION.
FUNCTION-ID. LOCALUDF AS 'EXT-LOCALUDF'.
DATA DIVISION.
LINKAGE SECTION.
01 RET-V PIC 9(4).
PROCEDURE DIVISION RETURNING RET-V.
    MOVE 7 TO RET-V.
    GOBACK.
END FUNCTION LOCALUDF.

IDENTIFICATION DIVISION.
PROGRAM-ID. INTRP1.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    LOCALE LOC-EB IS 'IBM1140'
    LOCALE LOC-US IS 'en_US'.
REPOSITORY.
    FUNCTION LOCALUDF AS 'EXT-LOCALUDF'
    FUNCTION PI E INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 FIRST   PIC X(4) VALUE 'ABCD'.
01 WS-PTR  USAGE POINTER.
01 WS-N    PIC 9(2) VALUE 2.
01 WS-OUT  PIC X(32).
01 WS-NUM  PIC 9(8).
01 WS-NAT  PIC N(6) USAGE NATIONAL VALUE N'ABCDEF'.
01 WS-G1.
   05 WS-G2 OCCURS 2 TIMES.
      10 WS-E1 OCCURS 3 TIMES PIC X(2).
01 WS-GO1.
   05 WS-GO2 OCCURS 1 TO 3 TIMES DEPENDING ON WS-N.
      10 WS-EO1 PIC X(4).
01 WS-GN1.
   05 WS-GN2 OCCURS 2 TIMES PIC N(3) USAGE NATIONAL.
PROCEDURE DIVISION.
    MOVE FUNCTION HEX-OF(WS-NAT) TO WS-OUT.
    MOVE FUNCTION CONVERT('AB', ALPHANUMERIC, NATIONAL) TO WS-NAT.
    MOVE FUNCTION CONVERT(FIRST, ALPHANUMERIC, HEX) TO WS-OUT.
    MOVE FUNCTION MODULE-ID TO WS-OUT.
    MOVE FUNCTION MODULE-ID(TOP-LEVEL) TO WS-OUT.
    MOVE FUNCTION SUBSTITUTE(FIRST, ANYCASE, 'A', 'X') TO WS-OUT.
    MOVE FUNCTION SUBSTITUTE('abc', FIRST, 'a', 'x') TO WS-OUT.
    MOVE FUNCTION SUBSTITUTE('abc', LAST, 'a', 'x') TO WS-OUT.
    MOVE FUNCTION FIND-STRING(FIRST, 'A') TO WS-NUM.
    MOVE FUNCTION NUMVAL-C(FIRST) TO WS-NUM.
    MOVE FUNCTION SUBSTITUTE-CASE('abc', 'a', 'x') TO WS-OUT.
    MOVE FUNCTION CONTENT-OF(WS-PTR) TO WS-OUT.
    MOVE FUNCTION LENGTH(WS-E1(1)) TO WS-NUM.
    MOVE FUNCTION LENGTH(WS-E1(1, 1)) TO WS-NUM.
    MOVE FUNCTION LENGTH(WS-G1) TO WS-NUM.
    MOVE FUNCTION LENGTH(WS-G2) TO WS-NUM.
    MOVE FUNCTION LENGTH(WS-GO2) TO WS-NUM.
    MOVE FUNCTION LENGTH(WS-GN2) TO WS-NUM.
    MOVE FUNCTION BYTE-LENGTH(WS-GN2) TO WS-NUM.
    MOVE FUNCTION TRIM(WS-NAT) TO WS-NAT.
    COMPUTE WS-NUM = PI + LOCALUDF().
    STOP RUN.
END PROGRAM INTRP1.
";
    run_sema_clean(
        "intrp1.cob",
        SourceFormat::Free,
        src_gnu,
        &gnu_cfg,
        WarningPolicy::new(),
    )?;
    let ibm_cfg = DialectConfig::for_dialect(Dialect::Ibm);
    run_sema_any(
        "intrp_ibm.cob",
        SourceFormat::Free,
        src_gnu,
        &ibm_cfg,
        WarningPolicy::new(),
    )
}

/// Exercises ISO 2023 negative `REPOSITORY` unseen symbols and unimported bare intrinsics.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn intrinsics_iso_unseen_repository_and_bare_error() -> Result<()> {
    let iso_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let src_iso_neg = "\
    IDENTIFICATION DIVISION.
    PROGRAM-ID. INTRNEG.
    ENVIRONMENT DIVISION.
    CONFIGURATION SECTION.
    REPOSITORY.
    PROGRAM UNSEEN-PROG
    FUNCTION UNSEEN-FUNC.
    DATA DIVISION.
    WORKING-STORAGE SECTION.
    01 WS-N PIC 9(4).
    PROCEDURE DIVISION.
    COMPUTE WS-N = SIN(0).
    STOP RUN.
    ";
    run_sema_any(
        "intrneg.cob",
        SourceFormat::Free,
        src_iso_neg,
        &iso_cfg,
        WarningPolicy::new(),
    )
}

/// Exercises `m13_exceptions` `Cobol2023` `USE FOR DEBUGGING` ODO remapping and `ALL REFERENCES OF` qualified dref walks.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m13_cobol2023_debugging_odo_and_qualified_drefs() -> Result<()> {
    let mut iso_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    iso_cfg.enable_gcobol_flavor();
    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. DBG23.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. COB-CPU WITH DEBUGGING MODE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 GRP-A.
   05 FLD-1 PIC 9(4) VALUE 2.
   05 FLD-2 PIC 9(4) VALUE 3.
   05 TBL-1 OCCURS 3 TIMES PIC X(4).
01 LOG-X   PIC X(40).
PROCEDURE DIVISION.
DECLARATIVES.
DBG-SEC SECTION.
    USE FOR DEBUGGING ON ALL PROCEDURES ALL REFERENCES OF FLD-1 IN GRP-A ALL REFERENCES OF TBL-1.
DBG-PAR.
    IF DEBUG-NAME = 'FLD-1'
        MOVE DEBUG-CONTENTS TO LOG-X
        INSPECT LOG-X REPLACING ALL DEBUG-LINE BY '      '
    END-IF.
END DECLARATIVES.
MAIN-SEC SECTION.
MAIN-PAR.
    SUBTRACT 1 FROM FLD-1 IN GRP-A GIVING FLD-2 IN GRP-A
        ON SIZE ERROR MOVE 0 TO FLD-1 IN GRP-A
    END-SUBTRACT.
    MULTIPLY 2 BY FLD-1 IN GRP-A.
    DIVIDE 1 INTO FLD-1 IN GRP-A.
    COMPUTE FLD-1 IN GRP-A = FLD-2 IN GRP-A + 1.
    IF FLD-1 IN GRP-A = 1 OR 2
        MOVE 'ABCD' TO TBL-1(1)
    END-IF.
    PERFORM SUB-P FLD-1 IN GRP-A TIMES.
    PERFORM VARYING FLD-1 IN GRP-A FROM 1 BY 1 UNTIL FLD-1 IN GRP-A > 2
        EVALUATE FLD-1 IN GRP-A
            WHEN 1 MOVE 'X' TO TBL-1(FLD-1 IN GRP-A)
            WHEN OTHER CONTINUE
        END-EVALUATE
    END-PERFORM.
    STOP RUN.
SUB-P.
    CONTINUE.
";
    run_sema_clean(
        "dbg23.cob",
        SourceFormat::Free,
        src,
        &iso_cfg,
        WarningPolicy::new(),
    )
}

/// Exercises `m13_exceptions` `Cobol2023` `EC-I-O` file status sync (`OPEN`, `READ`, `WRITE`, `REWRITE`, `DELETE`, `START`, `CLOSE`, `RESUME`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m13_cobol2023_io_status_sync_and_resume_next_stmt() -> Result<()> {
    let iso_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let src = "
>>TURN EC-ALL CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. IOSYNC23.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-IDX ASSIGN TO 'iosync.dat'
        ORGANIZATION IS INDEXED
        ACCESS MODE IS DYNAMIC
        RECORD KEY IS F-KEY
        FILE STATUS IS WS-FS.
DATA DIVISION.
FILE SECTION.
FD F-IDX.
01 F-REC.
   05 F-KEY PIC X(4).
   05 F-VAL PIC X(8).
WORKING-STORAGE SECTION.
01 WS-FS PIC X(2).
PROCEDURE DIVISION.
DECLARATIVES.
ERR-SEC SECTION.
    USE AFTER EXCEPTION CONDITION EC-ALL.
ERR-PAR.
    RESUME AT NEXT STATEMENT.
END DECLARATIVES.
MAIN-SEC SECTION.
MAIN-PAR.
    IF WS-FS = '00'
        OPEN I-O F-IDX
    END-IF.
    PERFORM 1 TIMES
        WRITE F-REC INVALID KEY CONTINUE NOT INVALID KEY CONTINUE END-WRITE
        READ F-IDX NEXT AT END CONTINUE NOT AT END CONTINUE END-READ
        REWRITE F-REC INVALID KEY CONTINUE END-REWRITE
        START F-IDX KEY IS >= F-KEY INVALID KEY CONTINUE END-START
        DELETE F-IDX INVALID KEY CONTINUE END-DELETE
    END-PERFORM.
    CLOSE F-IDX.
    STOP RUN.
";
    run_sema_clean(
        "iosync23.cob",
        SourceFormat::Free,
        src,
        &iso_cfg,
        WarningPolicy::new(),
    )
}

/// Exercises `m13_exceptions` `-fprof` section-entry statements, top-level-only programs, dynamic `CALL`, `77`/`FD` `-fdump`, and `-ftrace`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m13_prof_section_entry_dynamic_call_fdump_77_and_ftrace() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
    cfg.dump_divisions_mask.enable_all();
    cfg.memory_check_policy = coblang_diag::MemoryCheckPolicy::AllStorage;
    for (k, d) in [
        (coblang_diag::FeatureRuleKey::Prof, FeatureDisposition::Ok),
        (coblang_diag::FeatureRuleKey::Trace, FeatureDisposition::Ok),
        (
            coblang_diag::FeatureRuleKey::SectionExitCheck,
            FeatureDisposition::Ok,
        ),
        (
            coblang_diag::FeatureRuleKey::ImplicitGobackCheck,
            FeatureDisposition::Ok,
        ),
        (
            coblang_diag::FeatureRuleKey::EcSizeOverflow,
            FeatureDisposition::Ignore,
        ),
    ] {
        cfg.feature_rules.insert(k, d);
    }

    let src1 = "
       IDENTIFICATION DIVISION.
       PROGRAM-ID. TOPONLY.
       ENVIRONMENT DIVISION.
       INPUT-OUTPUT SECTION.
       FILE-CONTROL.
           SELECT F-SEQ ASSIGN TO 'seq.dat'.
       DATA DIVISION.
       FILE SECTION.
       FD F-SEQ.
       01 F-SREC PIC X(8).
       WORKING-STORAGE SECTION.
       77 WS-IND77 PIC X(6) VALUE 'HELLO'.
       01 WS-CALLEE PIC X(8) VALUE 'DYNMOD'.
       01 WS-FLAG   PIC 9 VALUE 1.
          88 IS-ONE VALUE 1.
       PROCEDURE DIVISION.
      $SET TRACE
           IF IS-ONE
               NEXT SENTENCE
           END-IF.
           ACCEPT WS-CALLEE FROM COMMAND-LINE.
           CALL WS-CALLEE
               ON EXCEPTION CONTINUE
           END-CALL.
      $SET NOTRACE
           PERFORM 2 TIMES
               DISPLAY WS-IND77
           END-PERFORM.
       END PROGRAM TOPONLY.

       IDENTIFICATION DIVISION.
       PROGRAM-ID. SECENTRY.
       DATA DIVISION.
       WORKING-STORAGE SECTION.
       01 WS-X PIC 9(2) VALUE 1.
       PROCEDURE DIVISION.
           MOVE 2 TO WS-X.
       SEC-A SECTION.
           ADD 1 TO WS-X.
           IF WS-X = 9
               NEXT SENTENCE
           END-IF.
       PAR-A1.
           PERFORM UNTIL WS-X > 3
               ADD 1 TO WS-X
           END-PERFORM.
           STOP RUN.
       END PROGRAM SECENTRY.
";
    run_sema_clean(
        "profsec.cob",
        SourceFormat::Fixed,
        src1,
        &cfg,
        WarningPolicy::new(),
    )
}

/// Exercises `intrinsics` UDF return layouts, bare `PI`/UDF, `TEST-FORMATTED-DATETIME`, `ABS`, and dynamic refmod.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn intrinsics_udf_return_repo_and_refmod_edge_branches() -> Result<()> {
    let gnu_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    let src_ok = "\
IDENTIFICATION DIVISION.
FUNCTION-ID. F-COMP1.
DATA DIVISION.
LINKAGE SECTION.
01 R-FLT USAGE COMP-1.
PROCEDURE DIVISION RETURNING R-FLT.
    MOVE 1 TO R-FLT.
    GOBACK.
END FUNCTION F-COMP1.

IDENTIFICATION DIVISION.
FUNCTION-ID. F-SUBGRP.
DATA DIVISION.
LINKAGE SECTION.
01 R-GRP.
   05 SUB-G.
      10 SUB-E PIC X(2).
      10 SUB-U USAGE COMP-1.
PROCEDURE DIVISION RETURNING R-GRP.
    GOBACK.
END FUNCTION F-SUBGRP.

IDENTIFICATION DIVISION.
PROGRAM-ID. INTREDG1.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    FUNCTION F-COMP1
    FUNCTION F-SUBGRP
    FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-DT  PIC X(8) VALUE '20260101'.
01 WS-OUT PIC X(32).
01 WS-N   PIC 9(8).
01 WS-C5V PIC S9(9)V9 COMP-5 VALUE 2.
01 WS-BL  USAGE BINARY-LONG VALUE -5.
01 WS-G1.
   05 WS-G2 OCCURS 2 TIMES.
      10 WS-E1 OCCURS 3 TIMES PIC X(2).
PROCEDURE DIVISION.
    MOVE PI TO WS-N.
    MOVE F-SUBGRP TO WS-OUT.
    MOVE FUNCTION TEST-FORMATTED-DATETIME('YYYYMMDD', WS-DT) TO WS-N.
    MOVE FUNCTION LENGTH(WS-E1(ALL)) TO WS-N.
    MOVE FUNCTION LENGTH('LITERAL') TO WS-N.
    MOVE FUNCTION ABS(WS-C5V) TO WS-N.
    MOVE FUNCTION ABS(WS-BL) TO WS-N.
    MOVE FUNCTION TRIM(WS-OUT) TO WS-OUT.
    MOVE FUNCTION CURRENT-DATE(WS-N:2) TO WS-OUT.
    STOP RUN.
END PROGRAM INTREDG1.
";
    run_sema_clean(
        "intredg1.cob",
        SourceFormat::Free,
        src_ok,
        &gnu_cfg,
        WarningPolicy::new(),
    )
}

/// Exercises negative `REPOSITORY`, UDF `OCCURS` return, refmod diagnostic, and unimported bare-intrinsic branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn intrinsics_negative_repo_refmod_and_bare_unimported() -> Result<()> {
    let gnu_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    let src_neg = "\
IDENTIFICATION DIVISION.
FUNCTION-ID. F-OCCBAD.
DATA DIVISION.
LINKAGE SECTION.
01 R-OCC OCCURS 2 TIMES PIC X(2).
PROCEDURE DIVISION RETURNING R-OCC.
    CONTINUE.
    GOBACK.
END FUNCTION F-OCCBAD.

IDENTIFICATION DIVISION.
PROGRAM-ID. INTRNEG2.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    ALPHABET MY-ALPH IS STANDARD-1.
REPOSITORY.
    PROGRAM INTRNEG2
    PROGRAM P1 AS 'EXTP'
    PROGRAM P1 AS 'EXTP'
    PROGRAM P2 AS 'EXTP'
    FUNCTION MY-ALPH AS 'F-OCCBAD'
    FUNCTION ALL INTRINSIC.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-TMP ASSIGN TO 'tmp.dat'.
DATA DIVISION.
FILE SECTION.
FD F-TMP.
01 F-TREC PIC X(4).
WORKING-STORAGE SECTION.
01 WS-X PIC X(10).
01 WS-N PIC 9(4).
PROCEDURE DIVISION.
    MOVE SIN TO WS-N.
    MOVE NO-SUCH-IDENT TO WS-N.
    MOVE FUNCTION HEX-OF(UNDEF-VAR) TO WS-X.
    MOVE FUNCTION TEST-FORMATTED-DATETIME('YYYYMMDD', UNDEF-VAR) TO WS-N.
    MOVE FUNCTION CHAR(65, UNDEF-VAR) TO WS-X.
    MOVE FUNCTION HIGHEST-ALGEBRAIC(UNDEF-VAR) TO WS-N.
    MOVE FUNCTION LENGTH(UNDEF-VAR(1)) TO WS-N.
    MOVE FUNCTION LENGTH(F-TMP(1)) TO WS-N.
    MOVE FUNCTION LENGTH(UNDEF-VAR) TO WS-N.
    MOVE FUNCTION CURRENT-DATE(25:1) TO WS-X.
    MOVE FUNCTION CHAR(65)(1:1) TO WS-X.
    MOVE FUNCTION FORMATTED-CURRENT-DATE('YYYYMMDD') TO WS-X.
    STOP RUN.
";
    run_sema_any(
        "intrneg2.cob",
        SourceFormat::Free,
        src_neg,
        &gnu_cfg,
        WarningPolicy::new(),
    )?;
    intrinsics_bare_data_ref_and_unimported_ast_edges()
}

/// Exercises `is_bare_repository_function` on `Expr::Data` AST nodes and unimported `BareRepository` calls.
///
/// # Errors
///
/// Returns `CoblangError` if `parse_preprocessed_unit` or a downstream fallible operation fails.
fn intrinsics_bare_data_ref_and_unimported_ast_edges() -> Result<()> {
    let parse_src = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. BARENOIMP.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    FUNCTION F-UDF1
    FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-N PIC X(32).
PROCEDURE DIVISION.
    COMPUTE WS-N = SIN(0).
    STOP RUN.
";
    let dref_src = "\
IDENTIFICATION DIVISION.
FUNCTION-ID. F-UDF1.
DATA DIVISION.
LINKAGE SECTION.
01 R-V PIC X(4).
PROCEDURE DIVISION RETURNING R-V.
    MOVE 'ABCD' TO R-V.
    GOBACK.
END FUNCTION F-UDF1.

IDENTIFICATION DIVISION.
PROGRAM-ID. BAREDREF.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-OUT PIC X(32).
01 WS-NUM PIC 9(4).
PROCEDURE DIVISION.
    MOVE F-UDF1 TO WS-OUT.
    MOVE PI TO WS-NUM.
    MOVE SIN TO WS-NUM.
    MOVE UNKNOWN-IDENT TO WS-NUM.
    STOP RUN.
";
    let resolver = InMemoryCopybookResolver::new();
    let iso_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &iso_cfg,
        debug_policy: DebugLinePolicy::CompileDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let u1 = preprocess_source_file(
        "b1.cob",
        std::path::Path::new("."),
        parse_src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let mut grp1 = parse_preprocessed_unit(&u1, &iso_cfg, &mut interner, &mut sink)?;
    let u2 = preprocess_source_file(
        "b2.cob",
        std::path::Path::new("."),
        dref_src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let mut grp2 = parse_preprocessed_unit(&u2, &iso_cfg, &mut interner, &mut sink)?;
    if let Some(coblang_syntax::ast::CompilationUnit::Program(p1)) = grp1.units.first_mut() {
        let saved_repo = std::mem::take(&mut p1.environment.configuration.repository);
        if let Some(coblang_syntax::ast::CompilationUnit::Program(p2)) = grp2.units.get_mut(1) {
            p2.environment.configuration.repository = saved_repo;
        }
    }
    let _ignored = lower_compilation_group(&grp1, &iso_cfg, &mut interner, &mut sink);
    let _ignored = lower_compilation_group(&grp2, &iso_cfg, &mut interner, &mut sink);
    Ok(())
}

/// Exercises standalone `Cobol2023` `DEBUG-ITEM` ODO, `BASED`/file `USE FOR DEBUGGING`, and `EC-SIZE` loop/display hoisting.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m13_standalone_debug_odo_based_file_and_hoist_edges() -> Result<()> {
    let mut iso_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    iso_cfg.enable_gcobol_flavor();
    let standalone_dbg = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. STADBG23.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. COB-CPU WITH DEBUGGING MODE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-OUT PIC X(80).
PROCEDURE DIVISION.
    MOVE 'ABC' TO DEBUG-CONTENTS.
    MOVE 'XYZ' TO DEBUG-ITEM.
    INITIALIZE DEBUG-NAME REPLACING ALPHANUMERIC DATA BY 'Z'.
    IF DEBUG-NAME IS ALPHABETIC
        MOVE DEBUG-ITEM(1:10) TO WS-OUT
        NEXT SENTENCE
    END-IF.
    STOP RUN.
";
    run_sema_clean(
        "stadbg23.cob",
        SourceFormat::Free,
        standalone_dbg,
        &iso_cfg,
        WarningPolicy::new(),
    )?;

    let dbg_based_file = "\
>>TURN EC-ALL CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. DBGBF23.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. COB-CPU WITH DEBUGGING MODE.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-DBG ASSIGN TO 'dbg.dat'.
DATA DIVISION.
FILE SECTION.
FD F-DBG.
01 F-DREC PIC X(8).
WORKING-STORAGE SECTION.
01 BIG-X    PIC X(100).
01 WS-BASED PIC X(4) BASED.
01 WS-A     PIC S9(4) VALUE 8.
01 WS-B     PIC S9(4) VALUE 2.
01 WS-PTR   USAGE POINTER.
01 WS-TBL.
   05 WS-EL PIC 9(4) OCCURS 5 TIMES.
PROCEDURE DIVISION.
DECLARATIVES.
D-SEC SECTION.
    USE FOR DEBUGGING ON F-DBG ALL REFERENCES OF BIG-X ALL REFERENCES OF WS-BASED MAIN-P.
D-PAR.
    CONTINUE.
END DECLARATIVES.
MAIN-SEC SECTION.
MAIN-P.
    ALLOCATE WS-BASED RETURNING WS-PTR.
    SET ADDRESS OF WS-BASED TO WS-PTR.
    FREE WS-BASED.
    OPEN OUTPUT F-DBG.
    WRITE F-DREC.
    CLOSE F-DBG.
    CALL 'EXT' USING BIG-X
        ON EXCEPTION MOVE 'E' TO BIG-X
        NOT ON EXCEPTION MOVE 'O' TO BIG-X
    END-CALL.
    PERFORM UNTIL (WS-A / WS-B) > 9
        ADD 1 TO WS-EL(WS-A / WS-B)
        EXIT PERFORM
    END-PERFORM.
    IF NOT ((WS-A / WS-B) = 4)
        DISPLAY (WS-A / WS-B)
    END-IF.
    STOP RUN.
";
    run_sema_clean(
        "dbgbf23.cob",
        SourceFormat::Free,
        dbg_based_file,
        &iso_cfg,
        WarningPolicy::new(),
    )
}

/// Exercises negative `>>TURN` and `USE FOR DEBUGGING` diagnostics in `m13_exceptions`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m13_negative_turn_and_declarative_diagnostics() -> Result<()> {
    let iso_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let mut wpol = WarningPolicy::new();
    wpol.apply_cli_flag("-Wall")?;
    let neg_turn = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. M13NEG.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. COB-CPU WITH DEBUGGING MODE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-T.
   05 WS-E OCCURS 2 TIMES PIC X(2).
PROCEDURE DIVISION.
DECLARATIVES.
D1 SECTION.
    USE FOR DEBUGGING ON ALL PROCEDURES.
P1.
    PERFORM MAIN-P.
    PERFORM P2.
D2 SECTION.
    USE FOR DEBUGGING ON ALL PROCEDURES ALL REFERENCES OF WS-E(1) ALL REFERENCES OF UNDEF-REF WS-E(1) P1 A IN B IN C.
P2.
    RESUME P1.
END DECLARATIVES.
MAIN-S SECTION.
MAIN-P.
>>TURN EC-I-O MISSING-FILE CHECKING ON
>>TURN EC-BOGUS CHECKING ON
>>TURN BOGUS-THING CHECKING ON
>>TURN ODOSLIDE CHECKING ON
    GO TO P1.
    STOP RUN.
";
    run_sema_any("m13neg.cob", SourceFormat::Free, neg_turn, &iso_cfg, wpol)
}

/// Exercises qualified procedure `USE FOR DEBUGGING`, float/refmod hoisting, `ALTER`/`GO TO` unhooked, and `STRING`/`UNSTRING`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m13_qualified_proc_debug_and_verb_hooks() -> Result<()> {
    let mut iso_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    iso_cfg.enable_gcobol_flavor();
    let src = "\
>>TURN EC-ALL CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. M13QP.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. COB-CPU WITH DEBUGGING MODE.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-UNSEC ASSIGN TO 'u.dat' FILE STATUS IS WS-FS.
DATA DIVISION.
FILE SECTION.
FD F-UNSEC.
01 F-UREC PIC X(8).
WORKING-STORAGE SECTION.
01 WS-FS  PIC X(2).
01 WS-BUF PIC X(8).
01 WS-FLT USAGE COMP-2 VALUE 1.
01 WS-A   PIC S9(4) VALUE 8.
01 WS-B   PIC S9(4) VALUE 2.
01 WS-PTR USAGE POINTER.
01 UNHOOK-BASED PIC X(4) BASED.
01 HOOK-BASED   PIC X(4) BASED.
01 GRP-A.
   05 FLD-1 PIC X(8) VALUE 'ABCDEFGH'.
   05 FLD-N PIC 9(4) VALUE 2.
   05 TBL-N PIC 9(4) OCCURS 3 TIMES.
PROCEDURE DIVISION.
DECLARATIVES.
E-SEC SECTION.
    USE AFTER EXCEPTION CONDITION EC-ALL.
E-PAR.
    RESUME AT NEXT STATEMENT.
D-SEC SECTION.
    USE FOR DEBUGGING ON MAIN-P IN MAIN-S F-UNSEC ALL REFERENCES OF HOOK-BASED ALL REFERENCES OF FLD-1 IN GRP-A ALL REFERENCES OF FLD-N IN GRP-A.
D-PAR.
    CONTINUE.
END DECLARATIVES.
MAIN-S SECTION.
MAIN-P.
    OPEN I-O F-UNSEC.
    WRITE F-UREC FROM FLD-1 IN GRP-A.
    REWRITE F-UREC FROM FLD-1 IN GRP-A.
    REWRITE F-UREC.
    CLOSE F-UNSEC.
    ALLOCATE HOOK-BASED.
    ALLOCATE UNHOOK-BASED.
    MOVE FLD-1 IN GRP-A(1:2) TO FLD-1 IN GRP-A(3:).
    MOVE FLD-1 IN GRP-A(WS-A / WS-B : 2) TO FLD-1 IN GRP-A(1 : WS-A / WS-B).
    MOVE FLD-1 IN GRP-A(WS-A / WS-B :) TO FLD-1 IN GRP-A.
    MOVE TBL-N(1) TO TBL-N(WS-A / WS-B).
    ADD FLD-N IN GRP-A TO FLD-N IN GRP-A.
    ADD 1 TO 2 GIVING FLD-N IN GRP-A NOT ON SIZE ERROR CONTINUE END-ADD.
    SUBTRACT 1 FROM FLD-N IN GRP-A.
    DIVIDE 8 BY 2 GIVING FLD-N IN GRP-A REMAINDER TBL-N(1)
        ON SIZE ERROR CONTINUE NOT ON SIZE ERROR CONTINUE END-DIVIDE.
    STRING FLD-1 IN GRP-A DELIMITED BY SIZE INTO WS-BUF.
    UNSTRING FLD-1 IN GRP-A DELIMITED BY SPACE INTO WS-BUF.
    COMPUTE FLD-N IN GRP-A = FUNCTION MAX(TBL-N(ALL)).
    COMPUTE WS-FLT = WS-FLT + 1.
    PERFORM WITH TEST AFTER UNTIL (WS-A / WS-B) > 9
        EXIT PERFORM
    END-PERFORM.
    SET WS-PTR TO ADDRESS OF FLD-1 IN GRP-A.
    SET WS-PTR TO NULL.
    PERFORM UNHOOK-P.
    ALTER UNHOOK-P TO PROCEED TO MAIN-P.
    CALL 'EXT2' ON EXCEPTION CONTINUE END-CALL.
    CALL 'EXT2' USING BY CONTENT (WS-A + 1) OMITTED RETURNING FLD-N IN GRP-A.
    IF WS-A = 99
        GO TO UNHOOK-P
    END-IF.
    IF WS-A = 8
        NEXT SENTENCE.
UNHOOK-P.
    GO TO DONE-P.
DONE-P.
    STOP RUN.
";
    run_sema_clean(
        "m13qp.cob",
        SourceFormat::Free,
        src,
        &iso_cfg,
        WarningPolicy::new(),
    )
}

/// Exercises `Cobol2023` file-status sync in an unsectioned `PROCEDURE DIVISION` paragraph.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m13_unsectioned_iso2023_file_status_sync() -> Result<()> {
    let iso_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let unsec_io = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. UNSECIO.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-U ASSIGN TO 'u2.dat' FILE STATUS IS WS-S.
DATA DIVISION.
FILE SECTION.
FD F-U.
01 F-R PIC X(4).
WORKING-STORAGE SECTION.
01 WS-S PIC X(2).
PROCEDURE DIVISION.
P-UNSEC.
    OPEN INPUT F-U.
    CLOSE F-U.
    STOP RUN.
";
    run_sema_clean(
        "unsecio.cob",
        SourceFormat::Free,
        unsec_io,
        &iso_cfg,
        WarningPolicy::new(),
    )
}

/// Exercises `-ftraceall` verbs, `set-notrace`, prefix `>>TURN TRACE`/`NOTRACE`, `-fprof` `ENTRY`, and `-fdump` declaratives.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m13_traceall_verbs_and_entry_prof() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
    cfg.dump_divisions_mask.enable_all();
    for k in [
        coblang_diag::FeatureRuleKey::Prof,
        coblang_diag::FeatureRuleKey::Traceall,
        coblang_diag::FeatureRuleKey::SectionExitCheck,
        coblang_diag::FeatureRuleKey::ImplicitGobackCheck,
    ] {
        cfg.feature_rules.insert(k, FeatureDisposition::Ok);
    }
    let src = "\
>>TURN TRACE CHECKING OFF
>>TURN TRACE CHECKING ON
>>TURN NOTRACE CHECKING ON
>>TURN TRACE CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. EMPTYTOP.
PROCEDURE DIVISION.
END PROGRAM EMPTYTOP.

IDENTIFICATION DIVISION.
PROGRAM-ID. ENTPROF.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. COB-CPU WITH DEBUGGING MODE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A   PIC X(8) VALUE 'A B'.
01 WS-B   PIC X(8).
01 WS-PTR USAGE POINTER.
PROCEDURE DIVISION.
DECLARATIVES.
D-S SECTION.
    USE FOR DEBUGGING ON ALL PROCEDURES.
D-P.
    CONTINUE.
END DECLARATIVES.
ENTRY 'FIRST-ENT'.
SEC-1 SECTION.
    ENTRY 'SEC-HEAD-ENT'.
PAR-1.
    INITIALIZE WS-B.
    STRING WS-A DELIMITED BY SIZE INTO WS-B.
    UNSTRING WS-A DELIMITED BY SPACE INTO WS-B.
    INSPECT WS-A REPLACING ALL 'A' BY 'B'.
    SET WS-PTR TO NULL.
    CANCEL 'DYNMOD'.
    IF WS-A = 'X'
        NEXT SENTENCE.
    GO TO PAR-2.
PAR-2.
    CONTINUE.
ENTRY 'SECOND-ENT'.
    EXIT PROGRAM.
    GOBACK.
END PROGRAM ENTPROF.
";
    run_sema_clean(
        "entprof.cob",
        SourceFormat::Free,
        src,
        &cfg,
        WarningPolicy::new(),
    )?;
    cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::SetNotrace,
        FeatureDisposition::Ok,
    );
    run_sema_clean(
        "entprof_ntr.cob",
        SourceFormat::Free,
        src,
        &cfg,
        WarningPolicy::new(),
    )
}

/// Exercises CLI bare intrinsics, `FUNCTION-ID` importing UDFs, 78-level date format constants, and `RAISE` errors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn intrinsics_cli_bare_udf_caller_and_bad_raise() -> Result<()> {
    let mut bare_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    bare_cfg.apply_intrinsics_cli_flag("ABS");
    let udf_and_iso_src = "\
IDENTIFICATION DIVISION.
FUNCTION-ID. F-CALLEE.
DATA DIVISION.
LINKAGE SECTION.
01 L-RET PIC S9(4).
PROCEDURE DIVISION RETURNING L-RET.
    MOVE 7 TO L-RET.
    GOBACK.
END FUNCTION F-CALLEE.

IDENTIFICATION DIVISION.
FUNCTION-ID. F-CALLER.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    FUNCTION F-CALLEE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 C-DT CONSTANT AS '20260101'.
01 WS-X   PIC X(8) VALUE '20260101'.
01 WS-N   PIC S9(8).
01 TBL-I.
   05 EL-I PIC X OCCURS 2 TIMES INDEXED BY IDX-I.
LINKAGE SECTION.
01 L-OUT PIC S9(8).
PROCEDURE DIVISION RETURNING L-OUT.
    MOVE ABS(-5) TO WS-N.
    MOVE F-CALLEE() TO WS-N.
    MOVE FUNCTION TEST-FORMATTED-DATETIME('YYYYMMDD', C-DT) TO WS-N.
    MOVE FUNCTION TEST-NUMVAL-C(WS-X, ANYCASE) TO WS-N.
    MOVE FUNCTION DATE-TO-YYYYMMDD(WS-X) TO WS-N.
    SET IDX-I TO 1.
    MOVE FUNCTION FACTORIAL(IDX-I) TO WS-N.
    MOVE WS-N TO L-OUT.
    GOBACK.
END FUNCTION F-CALLER.
";
    run_sema_clean(
        "udf_iso_closure.cob",
        SourceFormat::Free,
        udf_and_iso_src,
        &bare_cfg,
        WarningPolicy::new(),
    )?;

    let bad_intr_src = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. BADINTR.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. COB-CPU WITH DEBUGGING MODE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-X PIC X(8) VALUE 'abc'.
01 WS-N PIC S9(8).
01 WS-TBL.
   05 WS-ARR PIC X(4) OCCURS 2 TIMES.
PROCEDURE DIVISION.
DECLARATIVES.
D-BAD SECTION.
    USE FOR DEBUGGING ON ALL REFERENCES OF WS-N.
D-BAD-P.
    CONTINUE.
END DECLARATIVES.
    MOVE FUNCTION SUBSTITUTE-CASE('abc', 'a', 'b', 'c') TO WS-X.
    MOVE FUNCTION TEST-FORMATTED-DATETIME('YYYYMMDD', ADDRESS OF WS-X) TO WS-N.
    MOVE FUNCTION ORD(ALL) TO WS-N.
    RAISE EC-NO-SUCH-CODE.
    RAISE WS-ARR(1).
    GOBACK.
";
    run_sema_any(
        "bad_intr.cob",
        SourceFormat::Free,
        bad_intr_src,
        &DialectConfig::for_dialect(Dialect::Cobol2023),
        WarningPolicy::new(),
    )
}

/// Exercises `m13_exceptions` duplicate paragraph `USE FOR DEBUGGING`, `ClassCheck`/`Not`/88, and nested subscript hoisting.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m13_dup_paragraph_debug_and_nested_subscript_hoist() -> Result<()> {
    let dbg_src = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. DBGFULL1.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. COB-CPU WITH DEBUGGING MODE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-MON PIC S9(4) VALUE 1.
01 WS-DIV PIC S9(4) VALUE 1.
01 WS-PTR USAGE POINTER.
01 GRP-Q.
   05 FLD-Q PIC X(4) VALUE '1234'.
      88 IS-1234 VALUE '1234'.
01 GRP-R.
   05 FLD-Q PIC X(4) VALUE '5678'.
01 TBL-HOIST.
   05 IDX-ARR PIC S9(4) OCCURS 2 TIMES VALUE 1.
   05 OUT-ARR PIC X(2) OCCURS 4 TIMES.
   05 ROW-2D  OCCURS 2 TIMES.
      10 COL-2D PIC X(2) OCCURS 2 TIMES.
PROCEDURE DIVISION.
DECLARATIVES.
E-EXPLICIT SECTION.
    USE AFTER EXCEPTION CONDITION EC-ALL.
E-EXPL-PAR.
    CONTINUE.
D-DUP SECTION.
    USE FOR DEBUGGING ON E-EXPL-PAR PAR-DUP OF SEC-B ALL REFERENCES OF WS-MON ALL REFERENCES OF FLD-Q IN GRP-Q.
D-DUP-P.
    CONTINUE.
END DECLARATIVES.
PAR-UNSEC.
    MOVE FLD-Q IN GRP-Q TO FLD-Q IN GRP-R.
    DIVIDE 8 BY 2 GIVING WS-MON REMAINDER WS-MON.
    STOP 'PAUSE'.
    MOVE FUNCTION MAX(IDX-ARR(ALL)) TO WS-MON.
    MULTIPLY 2 BY 3 GIVING WS-MON ON SIZE ERROR MOVE 1 TO WS-MON END-MULTIPLY.
    COMPUTE WS-MON = 1 + 1 ON SIZE ERROR MOVE 1 TO WS-MON END-COMPUTE.
    INSPECT FLD-Q IN GRP-Q TALLYING WS-MON FOR ALL '1'.
    IF IS-1234 IN GRP-Q
        CONTINUE
    END-IF.
    PERFORM UNTIL IS-1234 IN GRP-Q
        EXIT PERFORM
    END-PERFORM.
    PERFORM UNTIL TRUE
        EXIT PERFORM
    END-PERFORM.
    IF TRUE AND (1 / WS-DIV) > 0
        MOVE 'AB' TO COL-2D(1, 1 / WS-DIV)
    END-IF.
    IF FLD-Q IN GRP-Q NUMERIC AND NOT (FLD-Q IN GRP-Q = 'ABCD')
        MOVE 'EF' TO OUT-ARR(IDX-ARR(1) / WS-DIV)
    END-IF.
    GO TO PAR-DUP OF SEC-A.
SEC-A SECTION.
PAR-DUP.
    IF WS-MON = 9
        MOVE 2 TO WS-MON
    ELSE
        IF WS-MON = 8
            MOVE 3 TO WS-MON
        END-IF
    END-IF.
    PERFORM UNTIL WS-MON = 1
        MOVE 1 TO WS-MON
    END-PERFORM.
SEC-B SECTION.
PAR-DUP.
    ACCEPT WS-MON FROM ARGUMENT-NUMBER.
    SET WS-PTR TO ADDRESS OF GRP-Q.
    SET WS-PTR UP BY WS-MON.
    IF NOT (WS-MON = 0)
        IF WS-MON = 7
            MOVE 1 TO WS-MON
        ELSE
            CONTINUE
        END-IF
    END-IF.
    PERFORM WITH TEST AFTER VARYING WS-MON FROM 1 BY 1 UNTIL NOT (WS-MON = 2) AND (WS-MON > 1)
        CONTINUE
    END-PERFORM.
    PERFORM PAR-DUP OF SEC-B.
    GOBACK.
END PROGRAM DBGFULL1.
";
    run_sema_clean(
        "dbgfull1.cob",
        SourceFormat::Free,
        dbg_src,
        &DialectConfig::for_dialect(Dialect::Gnu),
        WarningPolicy::new(),
    )
}

/// Exercises `ALL PROCEDURES` with `EC-ALL` declarative and data-only `USE FOR DEBUGGING` with `GO TO`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m13_all_procedures_ec_and_data_only_debug() -> Result<()> {
    let dbg_src = "\
>>TURN EC-ALL CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. DBGFULL2.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. COB-CPU WITH DEBUGGING MODE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-HIDDEN PIC X(4).
01 FILLER   PIC X(4).
01 WS-LIVE  PIC X(4) VALUE 'ABCD'.
PROCEDURE DIVISION.
DECLARATIVES.
E-SEC SECTION.
    USE AFTER EXCEPTION CONDITION EC-ALL.
E-PAR.
    CONTINUE.
D-ALL SECTION.
    USE FOR DEBUGGING ON ALL PROCEDURES.
D-ALL-P.
    CONTINUE.
END DECLARATIVES.
    MOVE WS-LIVE TO WS-LIVE.
P-MAIN.
    PERFORM UNTIL WS-LIVE = 'ABCD'
        CONTINUE
    END-PERFORM.
    GOBACK.
END PROGRAM DBGFULL2.

IDENTIFICATION DIVISION.
PROGRAM-ID. DBGFULL3.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. COB-CPU WITH DEBUGGING MODE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-ONLY PIC X(2) VALUE 'AB'.
PROCEDURE DIVISION.
DECLARATIVES.
D-DATA-ONLY SECTION.
    USE FOR DEBUGGING ON ALL REFERENCES OF WS-ONLY.
D-DO-P.
    CONTINUE.
END DECLARATIVES.
P-START.
    GO TO P-END.
P-END.
    GOBACK.
END PROGRAM DBGFULL3.
";
    run_sema_clean(
        "dbgfull23.cob",
        SourceFormat::Free,
        dbg_src,
        &DialectConfig::for_dialect(Dialect::Gnu),
        WarningPolicy::new(),
    )
}

/// Exercises consecutive `ENTRY` under `-fprof`, `-fdump` + `-fmemory-check` special items, and cross-file `COPY` `>>TURN`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m13_consecutive_entry_prof_fdump_and_copy_turn() -> Result<()> {
    let mut prof_dump_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    prof_dump_cfg.dump_divisions_mask.enable_all();
    prof_dump_cfg.memory_check_policy = coblang_diag::MemoryCheckPolicy::AllStorage;
    for k in [
        coblang_diag::FeatureRuleKey::Prof,
        coblang_diag::FeatureRuleKey::Traceall,
    ] {
        prof_dump_cfg
            .feature_rules
            .insert(k, FeatureDisposition::Ok);
    }
    let mut resolver = InMemoryCopybookResolver::new();
    resolver.insert(
        None,
        "TURNCPY",
        "turncpy.cpy",
        ">>TURN EC-SIZE CHECKING ON\n",
    );
    let cpy_src = "\
COPY TURNCPY.
IDENTIFICATION DIVISION.
PROGRAM-ID. ALTENT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-INTERN PIC X(4).
01 FILLER     PIC X(4).
01 DEBUG-ITEM PIC X(8).
01 WS-V       PIC S9(4) VALUE 1.
   88 IS-V1 VALUE 1.
01 GRP-REN.
   05 REN-A   PIC X(2).
66 R-V RENAMES REN-A.
SCREEN SECTION.
01 SCR-1 LINE 1 COLUMN 1 VALUE 'HI'.
PROCEDURE DIVISION.
P-TOP.
    IF WS-V = 9
        NEXT SENTENCE.
    EVALUATE WS-V
        WHEN 1
            IF WS-V = 1
                MOVE 2 TO WS-V
            ELSE
                MOVE 3 TO WS-V
            END-IF
        WHEN OTHER
            CONTINUE
    END-EVALUATE.
    PERFORM VARYING WS-V FROM 1 BY 1 UNTIL WS-V > 2
        MOVE WS-V TO WS-V
    END-PERFORM.
    ENTRY 'ALT-ONE'.
    MOVE 1 TO WS-V.
    ENTRY 'ALT-TWO'.
    EXIT PROGRAM.
    GOBACK.
END PROGRAM ALTENT.
";
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &prof_dump_cfg,
        debug_policy: DebugLinePolicy::CompileDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    let unit = preprocess_source_file(
        "altent.cob",
        std::path::Path::new("."),
        cpy_src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let grp = parse_preprocessed_unit(&unit, &prof_dump_cfg, &mut interner, &mut sink)?;
    let _hir = lower_compilation_group(&grp, &prof_dump_cfg, &mut interner, &mut sink)?;

    let mut set_ntr_only_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    set_ntr_only_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::SetNotrace,
        FeatureDisposition::Ok,
    );
    run_sema_clean(
        "set_ntr_only.cob",
        SourceFormat::Free,
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. SNTR.\nPROCEDURE DIVISION.\n    CONTINUE.\n    GOBACK.\n",
        &set_ntr_only_cfg,
        WarningPolicy::new(),
    )
}

/// Exercises `m09a_verbs` `EXHIBIT`, `m8_flow` `traceall`, and `m9_tables` `SEARCH` / `SEARCH ALL`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn sema_exhibit_traceall_search_perform_evaluate_and_bounds() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
    cfg.bounds_checks.subscript = BoundCheckToggle::EnabledFatal;
    cfg.bounds_checks.subscript_scope = SubscriptCheckScope::MaxStatic;
    cfg.bounds_checks.odo = BoundCheckToggle::EnabledFatal;
    cfg.bounds_checks.refmod = BoundCheckToggle::EnabledFatal;
    cfg.bounds_checks.ref_mod_zero_length = RefModZeroLengthPolicy::Allowed;
    for k in [
        coblang_diag::FeatureRuleKey::Traceall,
        coblang_diag::FeatureRuleKey::SectionExitCheck,
        coblang_diag::FeatureRuleKey::ImplicitGobackCheck,
    ] {
        cfg.feature_rules.insert(k, FeatureDisposition::Ok);
    }

    let src = "
>>TURN EC-BOUNDS CHECKING ON
>>TURN REF-MOD-ZERO-LENGTH CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. TRCALL1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-I9     PIC S9(9) COMP VALUE -42.
01 WS-I6     PIC S9(6) COMP VALUE 12.
01 WS-I9S    PIC S9(5)V9(4) COMP VALUE 1.
01 WS-I4     PIC S9(4) COMP VALUE 7.
01 WS-I9V    PIC S9(9)V9 COMP VALUE 3.
01 WS-U9     PIC 9(9) COMP VALUE 5.
01 WS-X      PIC X(6) VALUE 'ABCDEF'.
01 WS-CNT    PIC 9(2) VALUE 1.
01 WS-TBL.
   05 WS-ROW OCCURS 4 TIMES ASCENDING KEY IS WS-KEY INDEXED BY IDX-A.
      10 WS-KEY PIC X(2).
PROCEDURE DIVISION.
MAIN-SEC SECTION.
MAIN-PAR.
    READY TRACE.
    EXHIBIT NAMED WS-I9 WS-I6 WS-I9S WS-I4 WS-I9V WS-U9 WS-X 'LIT'.
    EXHIBIT CHANGED NAMED WS-I9 WS-X.
    EXHIBIT CHANGED WS-I4.
    SET IDX-A TO 1.
    SEARCH WS-ROW VARYING WS-CNT
        AT END MOVE 2 TO WS-CNT
        WHEN WS-KEY(IDX-A) = 'AA' MOVE 3 TO WS-CNT
    END-SEARCH.
    SEARCH WS-ROW
        WHEN WS-KEY(IDX-A) = 'BB' CONTINUE
    END-SEARCH.
    SEARCH ALL WS-ROW
        AT END CONTINUE
        WHEN WS-KEY(IDX-A) = 'CC' MOVE 4 TO WS-CNT
    END-SEARCH.
    PERFORM SUB-PAR.
    PERFORM SUB-PAR 2 TIMES.
    PERFORM SUB-PAR UNTIL WS-CNT > 5.
    PERFORM VARYING WS-CNT FROM 1 BY 1 UNTIL WS-CNT > 2
        MOVE WS-CNT TO WS-U9
    END-PERFORM.
    IF WS-CNT = 99
        PERFORM UNTIL 0 = 1
            EXIT PERFORM
        END-PERFORM
    END-IF.
    EVALUATE WS-CNT
        WHEN 1 MOVE 10 TO WS-U9
        WHEN 2 THRU 4 MOVE 20 TO WS-U9
        WHEN OTHER MOVE 30 TO WS-U9
    END-EVALUATE.
    RESET TRACE.
    STOP RUN.
SUB-PAR.
    ADD 1 TO WS-CNT.
";
    run_sema_clean(
        "trcall1.cob",
        SourceFormat::Free,
        src,
        &cfg,
        WarningPolicy::new(),
    )
}

/// Exercises `m13_exceptions` `-fprof`, `-fdump`, `-fmemory-check`, and `EC-SIZE-*` hoisting across divisions.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn sema_prof_fdump_memcheck_and_ec_size_hoisting() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
    cfg.bounds_checks.subscript = BoundCheckToggle::EnabledFatal;
    cfg.bounds_checks.odo = BoundCheckToggle::EnabledFatal;
    cfg.bounds_checks.refmod = BoundCheckToggle::EnabledFatal;
    cfg.dump_divisions_mask.enable_all();
    cfg.memory_check_policy = coblang_diag::MemoryCheckPolicy::AllStorage;
    for key in [
        coblang_diag::FeatureRuleKey::Prof,
        coblang_diag::FeatureRuleKey::StackCheck,
        coblang_diag::FeatureRuleKey::EcSizeOverflow,
        coblang_diag::FeatureRuleKey::EcSizeTruncation,
        coblang_diag::FeatureRuleKey::EcSizeZeroDivide,
        coblang_diag::FeatureRuleKey::EcSizeExponentiation,
    ] {
        cfg.feature_rules.insert(key, FeatureDisposition::Ok);
    }

    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PROFDMP1 IS RECURSIVE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A        PIC S9(4) VALUE 10.
01 WS-B        PIC S9(4) VALUE 2.
01 WS-N        PIC 9(2) VALUE 2.
01 WS-STR      PIC X(10) VALUE 'ABCDEFGHIJ'.
01 WS-REDEF REDEFINES WS-STR PIC X(10).
01 WS-GRP.
   05 WS-ELEM  PIC X(4) OCCURS 1 TO 4 TIMES DEPENDING ON WS-N.
01 WS-BASED    PIC X(8) BASED.
LOCAL-STORAGE SECTION.
01 LS-V        PIC S9(4) VALUE 3.
LINKAGE SECTION.
01 LK-ARG      PIC X(4).
PROCEDURE DIVISION.
SEC-ONE SECTION.
PAR-ONE.
    IF (WS-A / WS-B) > 1 AND (WS-A ** 2) > 5
        MOVE WS-STR(WS-A / 5 : WS-B ** 1) TO WS-ELEM(WS-B / 1)
    END-IF.
    EVALUATE WS-A / WS-B
        WHEN 5 PERFORM SEC-TWO
        WHEN OTHER CONTINUE
    END-EVALUATE.
    CALL 'EXTSUB' USING WS-A.
    GOBACK.
ENTRY 'ALTENT1' USING LK-ARG.
SEC-TWO SECTION.
PAR-TWO.
    MOVE LS-V TO WS-A.
PAR-THREE.
    EXIT SECTION.
END PROGRAM PROFDMP1.
";
    run_sema_clean(
        "profdmp1.cob",
        SourceFormat::Free,
        src,
        &cfg,
        WarningPolicy::new(),
    )?;

    let mut no_data_ec_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    no_data_ec_cfg.bounds_checks.subscript = BoundCheckToggle::EnabledFatal;
    no_data_ec_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::EcDataIncompatible,
        FeatureDisposition::Ignore,
    );
    run_sema_clean(
        "nodataec.cob",
        SourceFormat::Free,
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. NODATAEC.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        &no_data_ec_cfg,
        WarningPolicy::new(),
    )
}
