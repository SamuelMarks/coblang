//! Comprehensive semantic and HIR-desugaring coverage tests for Milestone `09A` (`m09a_verbs`).

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::Path;

use coblang_common::{CoblangError, Dialect, Result, SourceFormat};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_hir::ResolvedHirModule;
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

/// Runs preprocess, parse, and semantic lowering on free-format COBOL `src`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
///
/// # Errors
///
/// Returns [`CoblangError`] if preprocessing or parsing exceeds configured resource limits.
fn run_sema(src: &str) -> Result<(Result<ResolvedHirModule>, DiagnosticSink)> {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    let unit =
        preprocess_source_file("m09a.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let grp = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    let res = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink);
    Ok((res, sink))
}

/// Verifies `cond` and returns [`CoblangError::InvalidCli`] when `false`.
///
/// # Arguments
///
/// * `cond` - Condition expected to hold.
/// * `msg` - Failure diagnostic message.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] when `!cond`.
fn ensure_ok(cond: bool, msg: &str) -> Result<()> {
    if cond {
        Ok(())
    } else {
        Err(CoblangError::InvalidCli {
            message: String::from(msg),
        })
    }
}

/// Covers all `SET LOCALE` categories (`LC_ALL`, `LC_COLLATE`, `LC_CTYPE`, `LC_MESSAGES`,
///
/// `LC_MONETARY`, `LC_NUMERIC`, `LC_TIME`, `USER-DEFAULT`, omitted), `SYSTEM-DEFAULT` / `USER-DEFAULT` /
/// expression sources, and `SET ... FROM LOCALE` (resolved & unresolved targets).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m09a_set_locale_all_categories_and_sources_coverage() -> Result<()> {
    let ok_src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. LOCCOV.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-LOC PIC X(16) VALUE "en_US".
01 WS-OUT PIC X(16) VALUE SPACES.
PROCEDURE DIVISION.
    SET LOCALE TO DEFAULT.
    SET LOCALE TO SYSTEM-DEFAULT.
    SET LOCALE TO USER-DEFAULT.
    SET LOCALE LC_ALL TO WS-LOC.
    SET LOCALE LC_COLLATE TO WS-LOC.
    SET LOCALE LC_CTYPE TO WS-LOC.
    SET LOCALE LC_MESSAGES TO WS-LOC.
    SET LOCALE LC_MONETARY TO WS-LOC.
    SET LOCALE LC_NUMERIC TO WS-LOC.
    SET LOCALE LC_TIME TO WS-LOC.
    SET LOCALE USER-DEFAULT TO WS-LOC.
    SET WS-OUT FROM LOCALE.
    SET WS-OUT FROM LOCALE LC_TIME.
    STOP RUN.
"#;
    let (res, sink) = run_sema(ok_src)?;
    ensure_ok(res.is_ok(), "unexpected sema error")?;
    ensure_ok(!sink.has_errors(), "unexpected diagnostic error")?;

    let bad_src = "IDENTIFICATION DIVISION.
PROGRAM-ID. LOCBAD.
PROCEDURE DIVISION.
    SET NO-SUCH-TARGET FROM LOCALE.
    STOP RUN.
";
    let (_, bad_sink) = run_sema(bad_src)?;
    ensure_ok(bad_sink.has_errors(), "expected unresolved target error")?;
    Ok(())
}

/// Covers `EXHIBIT` (`Always` vs `ChangedOnly`, `Named` vs `ValuesOnly`, identifier vs literal,
/// mnemonic `UPON` console/stderr/stdout), `STOP` literal/run, `CONTINUE AFTER`, `COMMIT`, and `ROLLBACK`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m09a_exhibit_stop_continue_and_tx_coverage() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. EXHCOV.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    CONSOLE IS MY-CON
    SYSERR IS MY-ERR.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC 9(3) VALUE 12.
01 WS-B PIC X(3) VALUE "XYZ".
PROCEDURE DIVISION.
    EXHIBIT WS-A "LIT" UPON MY-CON.
    EXHIBIT NAMED WS-A "LIT" UPON MY-ERR.
    EXHIBIT CHANGED WS-A "LIT" UPON SYSOUT.
    EXHIBIT CHANGED NAMED WS-A WS-B "LIT".
    CONTINUE AFTER 1.5 SECONDS.
    COMMIT.
    ROLLBACK.
    STOP 123.
    STOP "PAUSE".
    STOP RUN.
"#;
    let (res, sink) = run_sema(src)?;
    ensure_ok(res.is_ok(), "expected clean exhibit/stop/tx lowering")?;
    ensure_ok(!sink.has_errors(), "unexpected exhibit/stop/tx errors")?;
    Ok(())
}

/// Covers `split_alt_entries_into_paragraphs` across initial sentences, paragraphs, sections
/// (both section-header sentences and section paragraphs), and multi-`ENTRY` sentences.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m09a_entry_splitting_in_paragraphs_sections_and_multi_entry_sentences() -> Result<()> {
    let para_src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. ENTPARA.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-X PIC 9(2) VALUE 0.
PROCEDURE DIVISION.
P1.
    MOVE 1 TO WS-X
    ENTRY "E_P1"
    MOVE 2 TO WS-X
    ENTRY "E_P2"
    MOVE 3 TO WS-X.
    GOBACK.
"#;
    let (r1, s1) = run_sema(para_src)?;
    ensure_ok(r1.is_ok(), "expected clean paragraph ENTRY lowering")?;
    ensure_ok(!s1.has_errors(), "unexpected paragraph ENTRY errors")?;

    let sec_init_src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. ENTSEC1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-X PIC 9(2) VALUE 0.
PROCEDURE DIVISION.
S1 SECTION.
    MOVE 1 TO WS-X.
    ENTRY "E_SEC_INIT".
    GOBACK.
"#;
    let (r2, s2) = run_sema(sec_init_src)?;
    ensure_ok(r2.is_ok(), "expected clean section header ENTRY lowering")?;
    ensure_ok(!s2.has_errors(), "unexpected section header ENTRY errors")?;

    let sec_para_src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. ENTSEC2.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-X PIC 9(2) VALUE 0.
PROCEDURE DIVISION.
S1 SECTION.
SP1.
    MOVE 1 TO WS-X.
    ENTRY "E_SEC_PARA".
    GOBACK.
"#;
    let (r3, s3) = run_sema(sec_para_src)?;
    ensure_ok(
        r3.is_ok(),
        "expected clean section paragraph ENTRY lowering",
    )?;
    ensure_ok(
        !s3.has_errors(),
        "unexpected section paragraph ENTRY errors",
    )?;
    Ok(())
}

/// Covers `VALIDATE` edge cases: alphanumeric direct status, `DEFAULT IS NONE`, `PRESENT WHEN` without
///
/// `DEFAULT`, `REDEFINES` sibling skip, multi-range `88 VALID`, unresolved status/target fallbacks,
/// and symbolic-constant status fallback.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m09a_validate_all_clauses_and_diagnostic_edges_coverage() -> Result<()> {
    let ok_src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. VALCOV.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-FLAG     PIC X VALUE "Y".
01 ST-ALPH     PIC X VALUE SPACE.
01 DST-OPT     PIC X(2) VALUE SPACES.
01 GRP-VAL.
   05 ITEM-A   PIC 9(3)
               DEFAULT IS NONE
               VALIDATE-STATUS IS ST-ALPH.
      88 OK-A VALID VALUE 1, 10 THRU 20.
   05 ITEM-RED REDEFINES ITEM-A PIC X(3).
   05 ITEM-OPT PIC X(2)
               PRESENT WHEN WS-FLAG = "Y"
               DESTINATION IS DST-OPT.
PROCEDURE DIVISION.
    VALIDATE GRP-VAL.
    STOP RUN.
"#;
    let (res, sink) = run_sema(ok_src)?;
    ensure_ok(res.is_ok(), "expected clean VALIDATE lowering")?;
    ensure_ok(!sink.has_errors(), "unexpected VALIDATE errors")?;

    let neg_src = r"IDENTIFICATION DIVISION.
PROGRAM-ID. VALNEG.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 ST-OK PIC X VALUE SPACE.
01 ITEM-B PIC 9(2)
          DESTINATION IS MISSING-DST
          VALIDATE-STATUS IS MISSING-ST
          VALIDATE-STATUS IS MISSING-SYM WHEN ERROR ON FORMAT TO ST-OK.
   88 EMPTY-V VALID.
PROCEDURE DIVISION.
    VALIDATE ITEM-B MISSING-ROOT.
    STOP RUN.
";
    let (_, neg_sink) = run_sema(neg_src)?;
    ensure_ok(neg_sink.has_errors(), "expected VALIDATE diagnostic errors")?;
    Ok(())
}

/// Covers `EXHIBIT ... UPON SYSERR`, `ENTRY` in top-level initial sentences, and full `VALIDATE`
///
/// (`PIC A`, `DEFAULT` literal, `PRESENT WHEN` + `DEFAULT`, `INVALID WHEN`, `88 INVALID`, numeric status,
/// and stage-filtered literal status) so `m09a_verbs` achieves 100% standalone coverage.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m09a_validate_full_stages_syserr_and_top_entry_coverage() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. VALFULL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-HAS-OPT PIC X VALUE "Y".
01 DST-QTY    PIC 9(3) VALUE 0.
01 DST-CODE   PIC X(2) VALUE "XX".
01 ST-QTY     PIC 9 VALUE 0.
01 ST-TAG     PIC X(3) VALUE "OK ".
01 IN-FORM.
   05 RAW-QTY   PIC 9(3)
                DESTINATION IS DST-QTY
                VALIDATE-STATUS IS ST-QTY
                VALIDATE-STATUS IS "BAD" WHEN ERROR ON CONTENT TO ST-TAG
                INVALID WHEN RAW-QTY = 050.
      88 QTY-OK VALID VALUE 001 THRU 100.
      88 INVALID VALUE 099.
   05 OPT-CODE  PIC A(2)
                PRESENT WHEN WS-HAS-OPT = "Y"
                DEFAULT IS "DF"
                DESTINATION IS DST-CODE.
PROCEDURE DIVISION.
    EXHIBIT ST-TAG UPON SYSERR.
    VALIDATE IN-FORM.
    ENTRY "TOP_ALT".
    STOP RUN.
"#;
    let (res, sink) = run_sema(src)?;
    ensure_ok(res.is_ok(), "expected clean VALFULL lowering")?;
    ensure_ok(!sink.has_errors(), "unexpected VALFULL errors")?;
    Ok(())
}
