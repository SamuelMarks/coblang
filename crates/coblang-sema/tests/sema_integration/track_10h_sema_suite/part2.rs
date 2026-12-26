//! Split test slice `part2` for `track_10h_sema_suite`.

use super::*;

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
