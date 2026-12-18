//! Comprehensive Sema unit, dialect-rule, and negative-diagnostic tests for Milestone M17
//! (`m17_charset`), Milestone M18 (`m18_report`), and Milestone M19 (`m19_screen`).

use std::path::Path;

use coblang_common::{Dialect, Result, SourceFormat};
use coblang_diag::{
    DiagnosticSink, DialectConfig, FeatureDisposition, InternalCharsetMode, ScreenSectionRules,
    SourceMap, SymbolInterner, WarningPolicy,
};
use coblang_hir::{DataCategory, HirConstValue, HirFigurative, ResolvedHirModule};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_sema::m17_charset::const_value_category;
use coblang_syntax::parse_preprocessed_unit;

/// Runs preprocess + parse + sema with a custom [`DialectConfig`].
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
///
/// # Errors
///
/// Returns `Err(DiagnosticSink))` when validation, decoding, or execution fails.
fn sema_with_cfg(
    src: &str,
    dcfg: &DialectConfig,
) -> Result<(Result<ResolvedHirModule>, DiagnosticSink)> {
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    let unit = preprocess_source_file(
        "m17_19.cob",
        Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let group = parse_preprocessed_unit(&unit, dcfg, &mut interner, &mut sink)?;
    let res = lower_compilation_group(&group, dcfg, &mut interner, &mut sink);
    Ok((res, sink))
}

/// Exercises `m17_charset` EBCDIC/ASCII literal & figurative encoding, built-in alphabets,
/// `SYMBOLIC CHARACTERS`, `const_value_category`, `refmod_max_positions`, and `MOVE` category errors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m17_charset_ebcdic_unicode_alphabets_and_move_rules() -> Result<()> {
    let mut ebc_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    ebc_cfg.internal_charset = InternalCharsetMode::Ebcdic;

    let pos_src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. M17-POS.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    DECIMAL-POINT IS COMMA
    ALPHABET A-NAT IS NATIVE
    ALPHABET A-S1 IS STANDARD-1
    ALPHABET A-S2 IS STANDARD-2
    ALPHABET A-EBC IS EBCDIC
    ALPHABET A-DUP IS "A" ALSO "B"
    SYMBOLIC CHARACTERS SYM-IN IS 66 IN A-S1
                        SYM-UNMAPPED IS 66 IN A-DUP
                        SYM-PLAIN IS 66.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 C-STR VALUE "HI".
01 WS-PLAIN PIC X(4) VALUE "ABCD".
01 WS-HV PIC X VALUE HIGH-VALUE.
01 WS-LV PIC X VALUE LOW-VALUE.
01 WS-QT PIC X VALUE QUOTE.
01 WS-Z PIC X(4) VALUE Z"AB".
01 WS-HEX PIC X(2) VALUE X"C1C2".
01 WS-NAT PIC N(4) VALUE N"ABCD".
01 WS-NX PIC N(2) VALUE NX"00410042".
01 WS-U8 PIC U(4) VALUE U"ABCD".
01 WS-UX PIC U(2) VALUE UX"4142".
01 WS-ALL PIC X(4) VALUE ALL "XY".
01 WS-NATED PIC N/N.
01 WS-FLT COMP-2 VALUE 1,5E1.
01 WS-DEC PIC S9(3)V9 VALUE +12,3.
01 WS-NEG PIC S9(3)V9 VALUE -12,3.
01 WS-FROM-C PIC X(2) VALUE C-STR.
PROCEDURE DIVISION.
    MOVE WS-NAT(1:2) TO WS-NX.
    MOVE WS-NATED(1:1) TO WS-NX.
    MOVE ALL "Z" TO WS-PLAIN.
    MOVE SYM-IN TO WS-PLAIN.
    DISPLAY WS-PLAIN WS-Z WS-NAT WS-U8.
    STOP RUN.
"#;
    let (res_ebc, sink_ebc) = sema_with_cfg(pos_src, &ebc_cfg)?;
    assert!(
        !sink_ebc.has_errors(),
        "diags: {:?}",
        sink_ebc.diagnostics()
    );
    let _ignored = res_ebc?;

    let asc_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    let (_, sink_asc) = sema_with_cfg(pos_src, &asc_cfg)?;
    assert!(
        !sink_asc.has_errors(),
        "diags: {:?}",
        sink_asc.diagnostics()
    );
    Ok(())
}

/// Exercises `const_value_category` arms and invalid `National`/`NationalEdited` `MOVE` diagnostics.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m17_const_categories_and_bad_move_diagnostics() -> Result<()> {
    let asc_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    assert_eq!(
        const_value_category(&HirConstValue::NationalBytes(vec![0, 65])),
        DataCategory::National
    );
    assert_eq!(
        const_value_category(&HirConstValue::Utf8Bytes(vec![65])),
        DataCategory::Utf8
    );
    assert_eq!(
        const_value_category(&HirConstValue::Bytes(vec![65])),
        DataCategory::Alphanumeric
    );
    assert_eq!(
        const_value_category(&HirConstValue::Figurative(HirFigurative::Space)),
        DataCategory::Alphanumeric
    );

    let bad_move_src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. M17-BAD.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    SYMBOLIC CHARACTERS SYM-BAD IS 66 IN NO-SUCH-ALPHA.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K-NOT-VAR VALUE 1.
01 WS-NAT PIC N(2).
01 WS-NED PIC N/N.
01 WS-ALP PIC A(2).
01 WS-X PIC X(2).
01 WS-XED PIC X/X.
01 WS-NUM PIC 99.
01 WS-NUMED PIC Z9.
01 WS-BAD-ID PIC X(2) VALUE WS-X.
PROCEDURE DIVISION.
    MOVE WS-NAT TO WS-ALP.
    MOVE WS-NAT TO WS-X.
    MOVE WS-NAT TO WS-XED.
    MOVE WS-NED TO WS-ALP.
    MOVE WS-NED TO WS-NUM.
    MOVE WS-NED TO WS-NUMED.
    STOP RUN.
";
    let (_, sink_bad) = sema_with_cfg(bad_move_src, &asc_cfg)?;
    assert!(sink_bad.has_errors());
    Ok(())
}

/// Positive M18 Report Writer fixture exercising `RD`, all 7 group `TYPE`s, `CONTROLS`, `SUM` rolling/`UPON`/`RESET`,
///
/// `OCCURS VARYING`, multi-`COLUMN` / multi-`VALUE`, alignments, `PRESENT WHEN` / `AFTER NEW`, and `USE BEFORE REPORTING`.
const M18_POS_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. M18-POS.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT R-FILE ASSIGN TO "rep.out" ORGANIZATION IS LINE SEQUENTIAL.
DATA DIVISION.
FILE SECTION.
FD R-FILE REPORT IS REP-A REP-B.
WORKING-STORAGE SECTION.
01 WS-DEPT PIC X(2) VALUE "D1".
01 WS-EMP PIC X(2) VALUE "E1".
01 WS-AMT PIC S9(4)V99 VALUE 12.50.
01 WS-BONUS PIC 9(3) COMP-3 VALUE 5.
01 WS-IX PIC 99 VALUE 1.
01 WS-CODE PIC X(2) VALUE "PF".
01 WS-ARR.
   05 WS-CELL PIC X(3) OCCURS 3 TIMES VALUE "ABC".
REPORT SECTION.
RD REP-A IS GLOBAL
    CODE IS "AA"
    CONTROLS ARE FINAL WS-DEPT WS-EMP
    PAGE LIMIT IS 40 LINES, 80 COLUMNS
    HEADING 1
    FIRST DETAIL 5
    LAST DETAIL 32
    FOOTING 36.
01 RH-GRP TYPE IS REPORT HEADING NEXT GROUP IS NEXT PAGE.
   02 LINE IS 1.
      03 COLUMN 10 CENTER PIC X(12) VALUE "CORP REPORT".
01 PH-GRP TYPE IS PAGE HEADING LINE PLUS 1.
   02 COLUMN 1 LEFT PIC X(6) VALUE "PAGE:".
   02 COLUMN PLUS 2 PIC ZZ9 SOURCE PAGE-COUNTER.
   02 COLUMN PLUS 2 PIC ZZ9 SOURCE LINE-COUNTER.
01 CH-FINAL TYPE IS CONTROL HEADING FINAL LINE PLUS 1.
   02 COLUMN 1 PIC X(5) VALUE "START".
01 CH-DEPT TYPE IS CONTROL HEADING WS-DEPT NEXT GROUP IS PLUS 1.
   02 LINE PLUS 1 PRESENT AFTER NEW PAGE.
      03 COLUMN 1 PIC X(2) SOURCE WS-DEPT.
01 DTL-1 TYPE IS DETAIL NEXT GROUP IS 20.
   02 LINE PLUS 1 PRESENT WHEN WS-AMT > 0.
      03 COL 1 PIC X(2) SOURCE WS-DEPT GROUP INDICATE.
      03 COL 12 RIGHT PIC $$$9.99 SOURCE WS-AMT.
      03 COL 30, 40 PIC X(3) VALUES "ONE" "TWO".
      03 OCCURS 2 TIMES STEP 6 VARYING WS-IX FROM 1 BY 1.
         04 COL 50 PIC X(3) SOURCE WS-CELL(WS-IX).
      03 RW-EDITABLE COL 70 PIC X(4) VALUE ALL "*".
01 DTL-2 TYPE IS DETAIL LINE NEXT PAGE.
   02 COL 1 PIC X(4) VALUE "DTL2" PRESENT AFTER NEW WS-DEPT.
01 CF-EMP TYPE IS CONTROL FOOTING WS-EMP NEXT GROUP IS PLUS 1.
   02 LINE PLUS 1.
      03 EMP-SUM COL 10 PIC $$$$9.99 SUM WS-AMT WS-BONUS UPON DTL-1 RESET ON WS-DEPT.
01 CF-DEPT TYPE IS CONTROL FOOTING WS-DEPT.
   02 LINE PLUS 1.
      03 DEPT-SUM COL 10 PIC $$$$9.99 SUM EMP-SUM RESET ON FINAL.
01 CF-FINAL TYPE IS CONTROL FOOTING FINAL.
   02 LINE PLUS 1.
      03 FIN-SUM COL 10 PIC $$$$9.99 SUM DEPT-SUM.
01 PF-GRP TYPE IS PAGE FOOTING LINE 38.
   02 COL 1 PIC X(3) VALUE "END".
01 RF-GRP TYPE IS REPORT FOOTING LINE PLUS 2.
   02 COL 1 PIC X(4) VALUE "DONE".

RD REP-B CODE IS WS-CODE.
01 B-DTL TYPE IS DETAIL LINE PLUS 1.
   02 COL 1 PIC X(4) VALUE "BVAL" JUSTIFIED RIGHT.
   02 COL 8 PIC 9(4) BLANK WHEN ZERO SOURCE WS-BONUS.

PROCEDURE DIVISION.
DECLARATIVES.
USE-DTL SECTION.
    USE GLOBAL BEFORE REPORTING DTL-1.
P-HOOK.
    MOVE "ABCD" TO RW-EDITABLE.
    SUPPRESS PRINTING.
END DECLARATIVES.
MAIN-SEC SECTION.
    OPEN OUTPUT R-FILE.
    INITIATE REP-A REP-B.
    GENERATE DTL-1.
    GENERATE DTL-2.
    GENERATE REP-A.
    GENERATE B-DTL.
    TERMINATE REP-A REP-B.
    CLOSE R-FILE.
    STOP RUN.
"#;

/// Verifies positive M18 Report Writer semantic lowering and negative report diagnostics.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m18_report_positive_and_negative_sema_coverage() -> Result<()> {
    let cfg = DialectConfig::for_dialect(Dialect::Gnu);
    let (res, sink) = sema_with_cfg(M18_POS_SRC, &cfg)?;
    assert!(!sink.has_errors(), "diags: {:?}", sink.diagnostics());
    let hir = res?;
    assert_eq!(hir.0.programs.len(), 1);

    let neg_src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. M18-NEG.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT R-F ASSIGN TO "r.out".
DATA DIVISION.
FILE SECTION.
FD R-F REPORT IS R-GOOD R-MISSING.
01 RF-REC PIC X(10).
WORKING-STORAGE SECTION.
01 WS-X PIC X(4).
REPORT SECTION.
RD R-GOOD
    PAGE LIMIT IS 10 LINES
    HEADING 5
    FIRST DETAIL 3
    LAST DETAIL 12
    FOOTING 8.
01 G-ORPHAN LINE PLUS 1 COL 1 PIC X(2) VALUE "NO".
01 G-DTL TYPE IS DETAIL.
   02 LINE PLUS 1.
      03 COL 1 PIC X(2) SOURCE UNKNOWN-VAR.
      03 COL 5 PIC 99 SUM WS-X UPON NO-SUCH-DTL RESET ON WS-X.
PROCEDURE DIVISION.
    WRITE RF-REC.
    REWRITE RF-REC.
    INITIATE WS-X.
    GENERATE WS-X.
    TERMINATE WS-X.
    STOP RUN.
"#;
    let (_, neg_sink) = sema_with_cfg(neg_src, &cfg)?;
    assert!(neg_sink.has_errors());
    Ok(())
}

/// Positive M19 `SCREEN SECTION`, extended `DISPLAY`/`ACCEPT`, and `SET ... ATTRIBUTE` fixture.
const M19_POS_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. M19-POS.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    CONSOLE IS CRT
    CURSOR IS WS-CUR6
    CRT STATUS IS WS-CRT4
    SYSERR IS MY-ERR.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-CUR6 PIC 9(6) VALUE 001001.
01 WS-CRT4 PIC 9(4).
01 WS-F1 PIC X(6) VALUE "HELLO".
01 WS-NUM PIC S9(3)V9 VALUE -12.3.
01 WS-AT4 PIC 9(4) VALUE 0205.
01 WS-AT6 PIC 9(6) VALUE 003010.
01 WS-GRP4.
   05 WS-G-L PIC 99 VALUE 04.
   05 WS-G-C PIC 99 VALUE 08.
01 WS-FG PIC 99 VALUE 3.
01 WS-PCH PIC X VALUE ".".
01 WS-TMO PIC 99 VALUE 2.
01 WS-COFF PIC 99 VALUE 1.
SCREEN SECTION.
01 SCR-MAIN BLANK SCREEN FOREGROUND-COLOR 7 BACKGROUND-COLOR 1.
   05 LINE 1 COLUMN 1 VALUE "TITLE" HIGHLIGHT UNDERLINE OVERLINE LEFTLINE GRID.
   05 LINE + 1 COLUMN + 2 PIC X(6) USING WS-F1 AUTO FULL REQUIRED PROMPT CHARACTER IS WS-PCH.
   05 LINE - 1 COLUMN - 1 PIC S9(3)V9 FROM WS-NUM TO WS-NUM SIGN IS LEADING SEPARATE ZERO-FILL.
   05 LINE 3 COLUMN 20 PIC 9(4) FROM 0 BLANK WHEN ZERO.
   05 LINE COLUMN PIC X(4) FROM "PASS" SECURE BLINK REVERSE-VIDEO LOWLIGHT BELL ERASE EOL.
   05 LINE 4 COL 1 PIC X(4) VALUE "EOS!" ERASE EOS BLANK LINE.
   05 LINE 5 COL 1 PIC X(4) TO WS-F1 JUSTIFIED RIGHT PROMPT CHARACTER IS "x" COLOR IS 14 SIZE IS 4.
   05 LINE 6 COL 1 PIC X(4) TO WS-F1 PROMPT CHARACTER IS SPACE FOREGROUND-COLOR WS-FG BACKGROUND-COLOR WS-FG.
77 SCR-SOLO LINE 8 COL 1 PIC X(6) USING WS-F1 PROMPT.
PROCEDURE DIVISION.
    SET SCR-MAIN ATTRIBUTE BELL ON BLINK OFF HIGHLIGHT ON REVERSE-VIDEO ON
        UNDERLINE ON OVERLINE ON LEFTLINE ON AUTO ON SECURE ON REQUIRED ON FULL ON PROMPT ON.
    SET SCR-MAIN ATTRIBUTE LOWLIGHT OFF.
    DISPLAY SCR-MAIN AT 0101 ON EXCEPTION CONTINUE NOT ON EXCEPTION CONTINUE END-DISPLAY.
    DISPLAY SCR-SOLO.
    DISPLAY WS-F1 AT WS-AT4 WITH HIGHLIGHT FOREGROUND-COLOR 2 BACKGROUND-COLOR 0 SIZE 4 SCROLL UP 1 LINE.
    DISPLAY WS-F1 AT WS-AT6 WITH LOWLIGHT SCROLL DOWN.
    DISPLAY WS-F1 AT WS-GRP4.
    DISPLAY WS-F1 LINE 0 COL 0.
    DISPLAY WS-F1 UPON MY-ERR.
    DISPLAY WS-F1 UPON CRT.
    ACCEPT SCR-MAIN ON EXCEPTION CONTINUE NOT ON EXCEPTION CONTINUE END-ACCEPT.
    ACCEPT WS-F1 FROM CRT AT +001001 WITH UPDATE AUTO TIME-OUT AFTER WS-TMO CURSOR WS-COFF PROMPT ".".
    ACCEPT WS-F1 LINE + 1 COL + 1 WITH NO UPDATE SCROLL UP.
    ACCEPT OMITTED WITH SECURE TIMEOUT 1.
    STOP RUN.
"#;

/// Verifies positive M19 `SCREEN SECTION` semantic lowering and dialect/negative diagnostics.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m19_screen_positive_rules_and_negative_diagnostics() -> Result<()> {
    let cfg = DialectConfig::for_dialect(Dialect::Gnu);
    let (res, sink) = sema_with_cfg(M19_POS_SRC, &cfg)?;
    assert!(!sink.has_errors(), "diags: {:?}", sink.diagnostics());
    let _ignored = res?;

    // Strict screen clause rules + accept-display-extensions = Warning & Error
    for (rule, disp) in [
        (ScreenSectionRules::Gc, FeatureDisposition::Warning),
        (ScreenSectionRules::Xopen, FeatureDisposition::Error),
        (ScreenSectionRules::Std, FeatureDisposition::Unconformable),
        (ScreenSectionRules::Mf, FeatureDisposition::Ignore),
        (ScreenSectionRules::Acu, FeatureDisposition::Archaic),
    ] {
        let mut rcfg = DialectConfig::for_dialect(Dialect::Gnu);
        rcfg.screen_section_rules = rule;
        let _ignored = rcfg
            .feature_rules
            .insert(coblang_diag::FeatureRuleKey::AcceptDisplayExtensions, disp);
        let ext_src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. M19-EXT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC X(4).
01 WS-BAD-AT PIC 9(3) VALUE 123.
01 WS-BAD-GRP.
   05 G1 PIC X(3).
SCREEN SECTION.
01 S1 LINE 1 COL 1 PIC X(4) USING WS-A.
01 S2 LINE 2 COL 1 PIC X(4) USING WS-A.
PROCEDURE DIVISION.
    DISPLAY S1 S2 AT 0101.
    DISPLAY WS-A AT ZERO.
    DISPLAY WS-A AT 123.
    DISPLAY WS-A AT WS-BAD-AT.
    DISPLAY WS-A AT WS-BAD-GRP.
    DISPLAY WS-A AT WS-A.
    DISPLAY S1 WS-A.
    DISPLAY WS-A UPON CRT WS-A UPON SYSOUT.
    DISPLAY WS-A LINE 0 COL 0 WITH NO ADVANCING.
    ACCEPT S1 AT 0101.
    ACCEPT WS-A LINE 0 COL 0.
    SET S1 ATTRIBUTE HIGHLIGHT ON LOWLIGHT ON.
    SET WS-A ATTRIBUTE BELL ON.
    STOP RUN.
";
        let (_, s_ext) = sema_with_cfg(ext_src, &rcfg)?;
        assert_ne!(s_ext.diagnostics(), []);
    }
    Ok(())
}

/// Exercises M18 nested `IS GLOBAL` inheritance, `EBCDIC` encoding, dynamic/device `ASSIGN`,
/// untyped `01` super-groups, `ABSENT`, and implicit `VARYING`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m18_report_global_inheritance_and_ebcdic_encoding() -> Result<()> {
    let mut ebc_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    ebc_cfg.internal_charset = InternalCharsetMode::Ebcdic;
    let global_ebc_src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. OUTER-RPT.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-DYN ASSIGN TO DYNAMIC WS-DYN-PATH.
    SELECT F-DEV ASSIGN TO DISPLAY.
DATA DIVISION.
FILE SECTION.
FD F-DYN REPORT IS R-GLOB.
FD F-DEV REPORT IS R-DEV.
WORKING-STORAGE SECTION.
01 WS-DYN-PATH PIC X(12) VALUE "dyn.txt".
01 WS-COL-LIM PIC 999 VALUE 80.
01 WS-CNT PIC 9 VALUE 2.
01 WS-C1 PIC XX VALUE "AA".
01 WS-C2 PIC XX VALUE "BB".
01 WS-N PIC 99 VALUE 5.
REPORT SECTION.
RD R-GLOB IS GLOBAL
    CODE IS "GL"
    CONTROLS ARE WS-C1
    PAGE LIMIT IS 30 LINES, WS-COL-LIM COLUMNS
    FIRST DETAIL 2
    LAST DETAIL 25
    FOOTING 28.
01 SUPER-HDR.
   02 PH-SUB TYPE IS PAGE HEADING LINE 1.
      03 COL 1 PIC X(4) VALUE "HDR1".
   02 DTL-SUB TYPE IS DETAIL LINE PLUS 1.
      03 COL 1 PIC X(4) SOURCE WS-N + 1.
      03 COL 8 VALUE "LIT".
      03 COL 14 VALUE 42.
      03 COL 18 VALUE 1.25.
      03 COL 24 PIC X(2) VALUE SPACE.
      03 COL 28 PIC 99 VALUE ZERO.
      03 COL 32 PIC X VALUE QUOTE.
      03 COL 35 PIC X VALUE HIGH-VALUE.
      03 COL 38 PIC X VALUE LOW-VALUE.
      03 COL 41 PIC X VALUE NULL.
      03 COL 44 PIC X(3) VALUE ALL "*".
      03 SUB-GRP OCCURS 1 TO 2 TIMES DEPENDING ON WS-CNT VARYING IMP-IX.
         04 COL + 1 PIC 99 SOURCE IMP-IX.
      03 ABS-GATE ABSENT WHEN WS-N = 0.
         04 COL + 1 PIC X VALUE "A" ABSENT AFTER NEW PAGE WS-C2.

RD R-DEV.
01 DEV-RF TYPE IS REPORT FOOTING LINE PLUS 1.
   02 COL 1 PIC 99 SUM WS-N RESET ON FINAL.

PROCEDURE DIVISION.
DECLARATIVES.
GLOB-HOOK SECTION.
    USE GLOBAL BEFORE REPORTING DTL-SUB.
P-GH.
    CONTINUE.
END DECLARATIVES.
MAIN-P.
    INITIATE R-GLOB R-DEV.
    CALL "INNER-RPT".
    TERMINATE R-GLOB R-DEV.
    STOP RUN.

IDENTIFICATION DIVISION.
PROGRAM-ID. INNER-RPT.
PROCEDURE DIVISION.
    GENERATE DTL-SUB.
    GENERATE R-GLOB.
    GOBACK.
END PROGRAM INNER-RPT.
END PROGRAM OUTER-RPT.
"#;
    let (res_ge, sink_ge) = sema_with_cfg(global_ebc_src, &ebc_cfg)?;
    assert!(!sink_ge.has_errors(), "diags: {:?}", sink_ge.diagnostics());
    let _ignored = res_ge?;
    Ok(())
}

/// Exercises missing `REPORT SECTION` and `MicroFocus`/`Cobol2002`/`Cobol85` dialect report diagnostics.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m18_report_dialect_and_layout_edge_diagnostics() -> Result<()> {
    let no_rs_src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. NO-RS.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO "a.txt".
DATA DIVISION.
FILE SECTION.
FD F1 REPORT IS R-UNDEF.
PROCEDURE DIVISION.
    INITIATE R-UNDEF R-UNDEF2.
    TERMINATE R-UNDEF R-UNDEF3.
    SUPPRESS PRINTING.
    STOP RUN.
"#;
    let (_, s_nors) = sema_with_cfg(no_rs_src, &DialectConfig::for_dialect(Dialect::Gnu))?;
    assert!(s_nors.has_errors());

    for d in [Dialect::MicroFocus, Dialect::Cobol2002, Dialect::Cobol85] {
        let dialect_src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. R-DIALECT.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-LS ASSIGN TO "ls.txt" ORGANIZATION IS LINE SEQUENTIAL.
    SELECT F-EMPTY ASSIGN TO "em.txt".
DATA DIVISION.
FILE SECTION.
FD F-LS LABEL RECORDS ARE STANDARD RECORD CONTAINS 80 CHARACTERS DATA RECORDS ARE R1 REPORT IS R-MF.
FD F-EMPTY.
FD F-UNSELECTED REPORT IS R-UNSEL.
WORKING-STORAGE SECTION.
01 WS-X PIC X(2).
01 WS-N PIC 99.
REPORT SECTION.
RD R-MF CODE IS UNKNOWN-CODE PAGE LIMIT IS 10, UNKNOWN-LIM COLUMNS
    HEADING 0 FIRST DETAIL 0 LAST DETAIL 0 FOOTING 0
    CONTROLS ARE WS-N FINAL UNKNOWN-CTRL.
01 G-PH TYPE IS PAGE HEADING NEXT GROUP IS 5.
   02 LINE 1 ON NEXT PAGE.
      03 COL 0 PIC X VALUE "A".
      03 COL + 0 CENTER PIC X VALUE "B".
01 G-Typed TYPE IS DETAIL NEXT GROUP IS 99.
   02 SUB-TYPED TYPE IS DETAIL LINE PLUS 0.
      03 COL + 2 PIC X VALUE "C".
   02 LINE 3.
      03 PIC X VALUE "D".
   02 LINE 99 ON NEXT PAGE.
      03 COL 1, 5 OCCURS 2 TIMES PIC X VALUE "E".
01 G-CH-BAD TYPE IS CONTROL HEADING WS-X.
   02 LINE 4.
      03 COL 1 PIC X VALUE "x".
   02 LINE 4.
      03 COL 5 PIC X VALUE "y".
01 G-CF-BAD TYPE IS CONTROL FOOTING WS-X.
   02 LINE 3.
      03 COL 1 SOURCE WS-N.
      03 COL 4 PIC 99 SOURCE WS-N SUM WS-N.
      03 COL 8 PIC 99 VALUE 1 SOURCE WS-N.
      03 COL 12 PIC 99 VALUE 1 SUM WS-N.
      03 COL 16 SUM WS-X.
      03 COL 20 PIC XX SUM "bad".
01 G-RF TYPE IS REPORT FOOTING NEXT GROUP IS PLUS 1.
   02 LINE 1 PRESENT AFTER NEW WS-X.
      03 COL 1 PIC X VALUE "F".
RD R-UNSEL.
01 U-NP TYPE IS DETAIL NEXT GROUP IS NEXT PAGE.
   02 LINE 1.
      03 COL 1 PIC X VALUE "U" PRESENT AFTER NEW FINAL.
   02 LINE 1 ON NEXT PAGE.
      03 COL 5 PIC X VALUE "V".
PROCEDURE DIVISION.
DECLARATIVES.
BAD-HOOK SECTION.
    USE BEFORE REPORTING NO-SUCH-GROUP.
P-BH.
    CONTINUE.
END DECLARATIVES.
    GENERATE G-PH.
    GENERATE R-UNSEL.
    STOP RUN.
"#;
        let (_, s_d) = sema_with_cfg(dialect_src, &DialectConfig::for_dialect(d))?;
        assert!(s_d.has_errors());
    }
    Ok(())
}

/// Exercises all 6 `ScreenSectionRules` (`Gc`, `Std`, `Acu`, `Mf`, `Rm`, `Xopen`) under both
///
/// `StrictError` and `RelaxedWarning`, missing `ENVIRONMENT DIVISION`, `IS SPECIAL-NAMES` registers,
/// and duplicate/invalid `SCREEN` & `DISPLAY`/`ACCEPT` clauses.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m19_screen_vendor_matrices_special_regs_and_conflicts() -> Result<()> {
    use coblang_diag::ScreenConflictPolicy;

    // 1. No ENVIRONMENT DIVISION + `IS SPECIAL-NAMES CRT STATUS / CURSOR` + `COB-CRT-STATUS`
    let no_env_src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. NO-ENV-SCR.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-CRT PIC 9(4) IS SPECIAL-NAMES CRT STATUS.
01 WS-CSR PIC 9(6) IS SPECIAL-NAMES CURSOR.
01 COB-CRT-STATUS PIC 9(4).
01 WS-V PIC X(4) VALUE "DATA".
SCREEN SECTION.
01 S-ROOT.
   05 S-SUB LINE 1 COL 1.
      10 PIC X(4) USING WS-V.
   05 FILLER LINE 2 COL 1 VALUE 123.
   05 FILLER LINE 2 COL 10 VALUE 12.5.
   05 FILLER LINE 2 COL 20 PIC X(2) VALUE SPACE.
   05 FILLER LINE 2 COL 24 PIC 99 VALUE ZERO.
   05 FILLER LINE 2 COL 28 PIC X VALUE QUOTE.
   05 FILLER LINE 2 COL 30 PIC X VALUE HIGH-VALUE.
   05 FILLER LINE 2 COL 32 PIC X VALUE LOW-VALUE.
   05 FILLER LINE 2 COL 34 PIC X VALUE NULL.
   05 FILLER LINE 2 COL 36 PIC X(4) VALUE ALL "XY".
   05 FILLER LINE + 1 COL 1 OCCURS 2 TIMES PIC X(2) FROM "OK".
PROCEDURE DIVISION.
    DISPLAY S-SUB.
    ACCEPT S-SUB.
    STOP RUN.
"#;
    let (r_ne, s_ne) = sema_with_cfg(no_env_src, &DialectConfig::for_dialect(Dialect::Gnu))?;
    assert!(!s_ne.has_errors(), "diags: {:?}", s_ne.diagnostics());
    let _ignored = r_ne?;

    // 2. Vendor conflict matrix across all 6 rule sets x {StrictError, RelaxedWarning}
    let conflict_src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. SCR-CONFLICTS.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    CURSOR IS BAD-CUR
    CRT STATUS IS BAD-CRT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 BAD-CUR PIC 999.
01 BAD-CRT PIC 99.
01 WS-X PIC X(4).
01 WS-N PIC 99.
SCREEN SECTION.
01 GRP-BAD PIC X(4) VALUE "NO" AUTO FULL REQUIRED PROMPT SECURE ZERO-FILL BLANK WHEN ZERO JUSTIFIED RIGHT SIGN LEADING.
   05 E-DOES-NOTHING.
   05 E-DUP LINE 1 LINE 2 COL 1 COL 2 BLANK SCREEN BLANK LINE ERASE EOL ERASE EOS HIGHLIGHT LOWLIGHT.
   05 E-OCC OCCURS 2 TIMES PIC X(2) FROM WS-X VALUE "AB".
   05 E-TO-VAL LINE 3 COL 1 PIC X(2) TO WS-X VALUE "CD" SECURE.
   05 E-USING-FROM LINE 4 COL 1 PIC X(2) USING WS-X FROM WS-X.
   05 E-NO-TO LINE 5 COL 1 PIC X(2) FROM WS-X FULL REQUIRED AUTO ZERO-FILL JUSTIFIED RIGHT.
   05 E-BAD-EXPR LINE 6 COL 1 FROM 1 + 2 FOREGROUND-COLOR 99 BACKGROUND-COLOR 99 SIZE 0 PROMPT CHARACTER IS "AB".
   05 E-BAD-PCH LINE 7 COL 1 PIC X(2) USING WS-X PROMPT CHARACTER IS WS-N.
PROCEDURE DIVISION.
    DISPLAY WS-X LINE 1 COL 1 ERASE SCROLL UP 0.
    ACCEPT WS-X LINE 1 COL 1 ERASE WITH TIMEOUT 0 CURSOR 0.
    STOP RUN.
"#;
    for rules in [
        ScreenSectionRules::Gc,
        ScreenSectionRules::Std,
        ScreenSectionRules::Acu,
        ScreenSectionRules::Mf,
        ScreenSectionRules::Rm,
        ScreenSectionRules::Xopen,
    ] {
        for policy in [
            ScreenConflictPolicy::StrictError,
            ScreenConflictPolicy::RelaxedWarning,
        ] {
            let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
            cfg.screen_section_rules = rules;
            cfg.screen_conflict_policy = policy;
            let (_, sink) = sema_with_cfg(conflict_src, &cfg)?;
            assert_ne!(sink.diagnostics(), []);
        }
    }
    Ok(())
}

/// Covers remaining `m17_charset` branches (`ordinal 256` unmapped in duplicate-rank custom alphabet and non-National `refmod_max_positions`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m17_unmapped_symbolic_rank_and_alpha_refmod() -> Result<()> {
    use coblang_hir::{HirType, JustifiedSpec};
    use coblang_sema::m17_charset::refmod_max_positions;

    assert_eq!(
        refmod_max_positions(
            std::hint::black_box(&HirType::National {
                char_len: 5,
                justified: JustifiedSpec::Left,
            }),
            std::hint::black_box(10),
        ),
        5
    );
    assert_eq!(
        refmod_max_positions(
            std::hint::black_box(&HirType::Alphanumeric {
                byte_len: 7,
                justified: JustifiedSpec::Left,
            }),
            std::hint::black_box(7),
        ),
        7
    );
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. M17-UNMAP.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    ALPHABET A-DUP IS "A" ALSO "B"
    SYMBOLIC CHARACTERS SYM-TOP IS 256 IN A-DUP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-X PIC X VALUE SYM-TOP.
PROCEDURE DIVISION.
    STOP RUN.
"#;
    let (_, sink) = sema_with_cfg(src, &DialectConfig::for_dialect(Dialect::Gnu))?;
    assert!(!sink.has_errors());
    Ok(())
}

/// Multi-RD COBOL fixture exercising writable elementary items, orphan/unselected `RD`s, page bounds, and `SUM` edges.
const M18_EDGES_A_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. M18-EDGES-A.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO "r1.txt".
    SELECT F-EXT ASSIGN TO EXTERNAL ENVREP.
DATA DIVISION.
FILE SECTION.
FD F1 REPORT IS R1, R-SUM-ONLY.
FD F-EXT REPORT IS R-UNPAGED.
FD F-NOSEL REPORT IS R-NOSEL.
WORKING-STORAGE SECTION.
78 K-STR VALUE "KV".
01 GRP.
   05 WS-C1 PIC XX VALUE "AA".
   05 WS-N  PIC 99 VALUE 5.
01 WS-TBL.
   05 WS-EL PIC 99 OCCURS 2 TIMES.
REPORT SECTION.
RD R-ORPHAN.
01 R-ROOT-PIC TYPE DETAIL LINE 1 PIC X(3).
01 R-ROOT-VAL TYPE DETAIL LINE 2 VALUE "W".
01 R-ROOT-SRC TYPE DETAIL LINE 3 SOURCE WS-N OF GRP.
01 D-BARE TYPE DETAIL LINE 4.
   02 E-BARE.
01 FILLER TYPE DETAIL LINE 5.
   02 LEAF-PIC PIC X(3).
   02 LEAF-VAL VALUE SPACE.
   02 LEAF-SRC SOURCE WS-N OF GRP.
   02 COL 5 VALUE ZERO.
   02 COL 8 VALUE QUOTE.
   02 COL 11 VALUE .5.
   02 COL 15 VALUE "JR" JUSTIFIED RIGHT.

RD R-P1 PAGE LIMIT IS 20 LINES HEADING 0.
01 P1-D TYPE DETAIL LINE 1.
   02 COL 1 VALUE "1".
RD R-P2 PAGE LIMIT IS 20 LINES HEADING 25 FIRST DETAIL 10 LAST DETAIL 12 FOOTING 15.
01 P2-D TYPE DETAIL LINE 12.
   02 COL 1 VALUE "2".
RD R-P3 PAGE LIMIT IS 20 LINES FIRST DETAIL 25 LAST DETAIL 12 FOOTING 15.
01 P3-D TYPE DETAIL LINE 12.
   02 COL 1 VALUE "3".
RD R-P4 PAGE LIMIT IS 20 LINES FIRST DETAIL 12 LAST DETAIL 10.
01 P4-D TYPE DETAIL LINE 12.
   02 COL 1 VALUE "4".
RD R-P5 PAGE LIMIT IS 20 LINES LAST DETAIL 15 FOOTING 12.
01 P5-D TYPE DETAIL LINE 12.
   02 COL 1 VALUE "5".

RD R-UNPAGED.
01 UP-D1 TYPE DETAIL LINE 99 ON NEXT PAGE.
   02 COL LEFT + 2 PIC X(4) JUSTIFIED RIGHT SOURCE WS-C1 OF GRP.
   02 COL RIGHT + 2 PIC 99 SOURCE WS-N OF GRP.
01 UP-NOLINE TYPE DETAIL.
   02 PIC X(3) VALUE "W".
   02 SOURCE WS-N OF GRP.

RD R-NOSEL
    CODE IS UNDEF-CODE
    CONTROLS ARE WS-C1 OF GRP, FINAL, UNDEF-CTRL
    PAGE LIMIT IS 20 LINES, UNDEF-COL COLUMNS
    HEADING 5 FIRST DETAIL 10 LAST DETAIL 25 FOOTING 30.
01 NS-EMPTY TYPE DETAIL.
01 NS-CONTAINER.
   02 NS-UNTYPED.
      03 COL 1 VALUE "U".

RD R-SUM-ONLY
    PAGE LIMIT IS 20 LINES HEADING 10 LAST DETAIL 8 FOOTING 9.
01 SO-RH TYPE IS RH LINE 1 NEXT GROUP IS 99.
   02 SUB-COL COL 5.
      03 SUB-REL COL + 2.
         04 R-WRIT COL 1 PIC X(4).
         04 R-PICONLY PIC X(3).
         04 COL 10 PIC Z9 BLANK WHEN ZERO SOURCE WS-N OF GRP.
         04 COL 15 VALUE 0.5.
         04 COL 20 PIC X(2) VALUE ALL "".
      03 UNB-GRP OCCURS 1 TO UNBOUNDED DEPENDING ON WS-N OF GRP.
         04 COL + 1 VALUE "U".
   02 E-DUP1 LINE 5 COL 1 VALUE "A".
   02 E-DUP2 LINE 5 COL 5 VALUE "B".
   02 E-ZERO LINE 0 COL 1 VALUE "Z".
   02 E-HIGH LINE 99 COL 1 VALUE "H".
   02 E-IMP1 LINE 6 PIC X(2) SOURCE WS-C1 OF GRP.
   02 E-IMP2 LINE 7 VALUE "V".

RD R1
    CONTROLS ARE FINAL, WS-C1 OF GRP
    PAGE LIMIT IS 20 LINES HEADING 10 FIRST DETAIL 12.
01 CH-DEF TYPE IS CH LINE PLUS 1.
   02 COL 1 VALUE "H".
01 D1 TYPE DETAIL LINE PLUS 1 PRESENT AFTER NEW WS-C1 OF GRP.
   02 COL 1 PIC 99 SOURCE PAGE-COUNTER OF R1.
   02 COL 5 PIC 99 SOURCE LINE-COUNTER OF R1.
   02 COL 9 PIC X(2) SOURCE UNDEF-SRC.
   02 E-NP-OK LINE 14 ON NEXT PAGE COL 1 VALUE "O".
01 D-AF-FIN TYPE DETAIL LINE PLUS 1 PRESENT AFTER NEW FINAL.
   02 COL 1 VALUE "F".
01 D-AF-UND TYPE DETAIL LINE PLUS 1 PRESENT AFTER NEW UNDEF-TRIG.
   02 E-NP-HI LINE 99 ON NEXT PAGE COL 1 VALUE "H".
01 D-NP-ZERO TYPE DETAIL LINE PLUS 1.
   02 E-NP-Z LINE 0 ON NEXT PAGE COL 1 VALUE "Z".
01 CF-DEF TYPE IS CF LINE PLUS 1.
   02 S-UPON SUM WS-N OF GRP UPON D1.
   02 S-LNSUM LINE 8 SUM WS-N OF GRP.
01 CF1 TYPE IS CF WS-C1 OF GRP LINE PLUS 1.
   02 S-HI PIC 999 SUM WS-EL(1) RESET ON UNDEF-RST.
   02 S-BAD1 PIC 999 SUM WS-C1 OF GRP.
   02 S-BAD2 PIC 999 SUM UNDEF-SUM.
   02 S-EXPR PIC 999 SUM WS-N OF GRP + 1.
   02 S-SAME PIC 999 SUM S-HI.
01 CF-BAD TYPE IS CH P-HOOK LINE PLUS 1.
   02 COL 1 VALUE "B".

PROCEDURE DIVISION.
DECLARATIVES.
IO-ERR SECTION.
    USE AFTER STANDARD ERROR PROCEDURE ON F1.
P-IO.
    CONTINUE.
LOCAL-HOOK SECTION.
    USE BEFORE REPORTING D1.
P-HOOK.
    CONTINUE.
END DECLARATIVES.
P-MAIN.
    INITIATE R1 R-SUM-ONLY.
    GENERATE R-SUM-ONLY.
    TERMINATE R1 R-SUM-ONLY.
    CALL "INNER-NOHOOK".
    STOP RUN.

IDENTIFICATION DIVISION.
PROGRAM-ID. INNER-NOHOOK.
PROCEDURE DIVISION.
    GOBACK.
END PROGRAM INNER-NOHOOK.
END PROGRAM M18-EDGES-A.
"#;

/// Covers writable elementary report items (ASCII & EBCDIC), orphan/unselected `RD`s, page-limit ordering matrix,
///
/// `SUM` rolling/type diagnostics, qualified counters, and non-global nested hooks in `m18_report`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m18_report_writable_items_page_bounds_and_sum_edges() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let (_, sink1) = sema_with_cfg(M18_EDGES_A_SRC, &gnu)?;
    assert!(sink1.has_errors());
    let mut ebc = DialectConfig::for_dialect(Dialect::Gnu);
    ebc.internal_charset = InternalCharsetMode::Ebcdic;
    let (_, sink2) = sema_with_cfg(M18_EDGES_A_SRC, &ebc)?;
    assert!(sink2.has_errors());
    Ok(())
}

/// Covers remaining `m18_report` dialect `FD` rules (`MicroFocus`, `Cobol2002`, `Cobol85`) and `FOOTING` / `LAST DETAIL` combinations.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m18_report_fd_dialects_and_footing_combinations() -> Result<()> {
    let mf_src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. M18-MF.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-OTHER ASSIGN TO "other.dat" ORGANIZATION IS RELATIVE.
    SELECT F-LS ASSIGN TO "ls.dat" ORGANIZATION IS LINE SEQUENTIAL.
DATA DIVISION.
FILE SECTION.
FD F-NOSEL-MF RECORD CONTAINS 80 CHARACTERS REPORT IS R-SEQ.
FD F-LS RECORD CONTAINS 80 CHARACTERS REPORT IS R1 R2.
01 F-REC PIC X(80).
REPORT SECTION.
RD R-SEQ.
01 D-SEQ TYPE DETAIL LINE 1.
   02 COL 1 VALUE "S".
RD R1 PAGE LIMIT IS 20 LINES HEADING 5 FIRST DETAIL 12 FOOTING 10.
01 D1 TYPE DETAIL LINE 12.
   02 PIC X(4) VALUE "ABCD".
RD R2 PAGE LIMIT IS 20 LINES HEADING 10 FOOTING 8.
01 D2 TYPE DETAIL LINE 12 PRESENT AFTER NEW FINAL.
   02 COL 1 VALUE "X".
PROCEDURE DIVISION.
    STOP RUN.
"#;
    for d in [Dialect::MicroFocus, Dialect::Cobol2002, Dialect::Cobol85] {
        let (_, sink) = sema_with_cfg(mf_src, &DialectConfig::for_dialect(d))?;
        let _ignored = sink.diagnostics();
    }
    Ok(())
}

/// COBOL fixture exercising `SCREEN SECTION` `88`/`FILLER`/duplicate screens, `CRT`/`SYSOUT` mixing, MS `(r, c)`, and vendor rules.
const M19_EDGES_A_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. M19-EDGES-A.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    CRT IS MY-CRT
    SYSERR IS MY-ERR
    CURSOR IS WS-CUR1
    CRT STATUS IS WS-CRT1.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K-TXT VALUE "HI".
78 K-NUM VALUE 42.
78 K-AT4 VALUE 0101.
78 K-AT6 VALUE 001001.
78 K-AT3 VALUE 123.
01 WS-DUMMY PIC X.
   88 COB-CRT-STATUS VALUE "X".
01 WS-CUR1 PIC 9(4).
01 WS-CRT1 PIC 9(4).
01 WS-CUR2 PIC 9(4) IS SPECIAL-NAMES CURSOR.
01 WS-CRT2 PIC 9(4) IS SPECIAL-NAMES CRT STATUS.
01 WS-GRP4.
   05 WS-A PIC X(2).
   05 WS-B PIC X(2).
01 WS-GRP6.
   05 WS-G6 PIC X(6).
01 WS-N PIC 99.
01 WS-COMP PIC 9(4) USAGE COMP.
SCREEN SECTION.
88 TOP-88 VALUE "X".
77 S-77 LINE 1 COL 1 VALUE "7".
01 FILLER LINE 1 COL 1 VALUE "F".
01 S-MAIN.
   88 CHILD-88 VALUE "Y".
   05 S-SUB LINE 5 COL 10.
      10 S-A LINE PLUS 1 COL PLUS 2 PIC X(2) USING WS-A OF WS-GRP4.
      88 AFTER-A-88 VALUE "Z".
      10 S-ROWONLY LINE 6 VALUE "R".
      10 S-SAMEROW COL PLUS 2 VALUE "S".
      10 S-DYNREL LINE PLUS WS-N COL MINUS WS-N VALUE "D".
      10 S-ZERO-LN LINE ZERO COL WS-N VALUE "Z".
      10 S-B LINE MINUS 1 COL MINUS 1 PIC X(2) FROM "LT" JUSTIFIED.
      10 S-C LINE PLUS ZERO COL MINUS ZERO PIC X(2) FROM K-TXT.
      10 S-D PIC 99 FROM K-NUM.
      10 S-E PIC 99 USING WS-N FULL CONVERSION.
      10 S-F PIC X(2) VALUE ALL "".
      10 S-G VALUE .5.
      10 S-H "IMPLICIT".
      10 S-I USAGE COMP PIC 99 USING WS-COMP.
      10 S-I2 USAGE DISPLAY PIC X(2) USING WS-A OF WS-GRP4.
      10 S-J FOREGROUND-COLOR 999 BACKGROUND-COLOR "B" VALUE "C".
      10 S-K PROMPT CHARACTER IS UNDEF-PR PIC X USING WS-A OF WS-GRP4.
      10 S-K2 PROMPT CHARACTER IS 1 PIC X USING WS-A OF WS-GRP4.
      10 S-L LINE 1.5 COL -2 VALUE "M".
      10 S-DUPC RIGHTLINE RIGHTLINE INITIAL INITIAL MODE IS BLOCK MODE IS BLOCK VALUE "Q".
      10 S-ATCOL COL 1 AT 0101 VALUE "X".
01 S-MAIN LINE 2 COL 1 VALUE "DUP".
01 S-PIC-ONLY PIC X(4).
01 S-NUM-NOPIC VALUE 42.
01 S-NUM-PIC PIC 99 VALUE 42.
01 S-FIG-VAL VALUE SPACE.
01 S-BWZ-VAL BLANK WHEN ZERO VALUE "A".
01 S-BWZ-PIC PIC 99 BLANK WHEN ZERO USING WS-N.
01 S-JUST-FROM FROM "AB" JUSTIFIED.
01 S-JUST-NOPIC JUSTIFIED USING WS-A OF WS-GRP4.
01 S-SIGN-NOBIND PIC S99 SIGN IS LEADING.
01 S-SIGN-OK PIC S99 SIGN IS LEADING USING WS-N.
01 S-USING-NOPIC USING WS-N.
01 S-FT-NOPIC FROM WS-N TO WS-N.
01 S-TO-NOPIC TO WS-N.
01 S-COL-ONLY COL 5 VALUE "C".
01 S-FROM-UNDEF FROM UNDEF-FROM.
01 S-FROM-NP FROM WS-N + 1.
01 S-FROM-PIC PIC X(4) FROM WS-N + 1.
01 S-RES1 FROM IF TO IF.
01 S-RES2 USING IF.
01 S-RES3 TO UNDEF-TO USING UNDEF-US.
PROCEDURE DIVISION.
    DISPLAY "PLAIN".
    ACCEPT WS-N.
    DISPLAY "LIT-AT" LINE 1 COL 1.
    DISPLAY (2, 5) WS-A OF WS-GRP4 (, 6) WS-B OF WS-GRP4 (3, ) WS-N.
    DISPLAY AT 0101 WITH BLANK SCREEN.
    DISPLAY WS-A OF WS-GRP4 AT WS-GRP4.
    DISPLAY WS-A OF WS-GRP4 AT WS-GRP6.
    DISPLAY WS-A OF WS-GRP4 AT K-AT4.
    DISPLAY WS-A OF WS-GRP4 AT K-AT6.
    DISPLAY WS-A OF WS-GRP4 AT K-AT3.
    DISPLAY WS-A OF WS-GRP4 AT 12.34.
    DISPLAY WS-A OF WS-GRP4 AT 1.2.
    DISPLAY WS-A OF WS-GRP4 AT +0101.
    DISPLAY WS-A OF WS-GRP4 AT (1000 + 101).
    DISPLAY WS-A OF WS-GRP4 AT 0101 LINE 1.
    DISPLAY WS-A OF WS-GRP4 LINE 1 AT 0101.
    DISPLAY WS-A OF WS-GRP4 AT 0101 COL 1.
    DISPLAY WS-A OF WS-GRP4 COL 1 AT 0101.
    DISPLAY S-SUB UPON MY-ERR.
    DISPLAY WS-A OF WS-GRP4 AT 0101 UPON MY-ERR.
    DISPLAY WS-A OF WS-GRP4 AT 0101 WS-B OF WS-GRP4 UPON MY-ERR.
    DISPLAY S-SUB.
    DISPLAY S-SUB AT 0101.
    DISPLAY S-SUB WITH ERASE EOL.
    DISPLAY S-SUB LINE 1 (1, 1).
    DISPLAY WS-N COL 2.
    DISPLAY WS-N WITH BELL.
    DISPLAY "CRT-PLAIN" UPON CRT.
    DISPLAY WS-A OF WS-GRP4 BLANK LINE BLANK SCREEN ERASE EOS ERASE EOL LOWLIGHT HIGHLIGHT SCROLL DOWN 1 SCROLL UP 1.
    ACCEPT S-SUB.
    ACCEPT S-SUB WITH BELL.
    ACCEPT (1, 1) S-SUB.
    ACCEPT WS-N COL 2.
    ACCEPT WS-N AT 0101.
    ACCEPT (1, 1) WS-N.
    ACCEPT WS-N WITH BELL.
    ACCEPT WS-A OF WS-GRP4(1:1) WITH AUTO.
    ACCEPT WS-A OF WS-GRP4 TAB AUTO NO UPDATE UPDATE WITH CONVERSION CURSOR UNDEF-CUR.
    ACCEPT WS-A OF WS-GRP4 AUTO TAB UPDATE NO UPDATE SCROLL UP 1 SCROLL DOWN 1.
    SET S-SUB ATTRIBUTE LOWLIGHT ON HIGHLIGHT ON BOGUS-ATTR ON.
    STOP RUN.
"#;

/// Covers remaining `m19_screen` clauses, `88`/`FILLER`/duplicate screens, `CRT`/`SYSOUT` mixing,
/// MS `(r, c)` coordinates, vendor matrix items, and `SET ATTRIBUTE` / `FeatureDisposition` modes.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m19_screen_clauses_devices_and_vendor_edges() -> Result<()> {
    for rules in [
        ScreenSectionRules::Gc,
        ScreenSectionRules::Std,
        ScreenSectionRules::Acu,
        ScreenSectionRules::Mf,
        ScreenSectionRules::Rm,
        ScreenSectionRules::Xopen,
    ] {
        for disp in [
            FeatureDisposition::Ok,
            FeatureDisposition::Warning,
            FeatureDisposition::Error,
        ] {
            let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
            cfg.screen_section_rules = rules;
            cfg.feature_rules
                .insert(coblang_diag::FeatureRuleKey::AcceptDisplayExtensions, disp);
            let (_, sink) = sema_with_cfg(M19_EDGES_A_SRC, &cfg)?;
            assert_ne!(sink.diagnostics(), []);
        }
    }
    let crt_src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. M19-CRT-CON.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    CONSOLE IS CRT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 COB-CRT-STATUS CONSTANT AS 1.
01 WS-N PIC 99.
SCREEN SECTION.
01 S-DUMMY LINE 1 COL 1 VALUE "D".
PROCEDURE DIVISION.
    DISPLAY WS-N.
    ACCEPT WS-N.
    STOP RUN.

IDENTIFICATION DIVISION.
PROGRAM-ID. INNER-CRT-CON.
PROCEDURE DIVISION.
    GOBACK.
END PROGRAM INNER-CRT-CON.
END PROGRAM M19-CRT-CON.
"#;
    let mut crt_cfg = DialectConfig::for_dialect(Dialect::Cobol2002);
    crt_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::AcceptDisplayExtensions,
        FeatureDisposition::Warning,
    );
    let (_, crt_sink) = sema_with_cfg(crt_src, &crt_cfg)?;
    assert!(!crt_sink.has_errors());
    Ok(())
}
