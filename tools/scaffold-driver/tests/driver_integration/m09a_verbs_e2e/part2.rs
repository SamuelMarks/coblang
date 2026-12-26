//! Split test slice `part2` for `m09a_verbs_e2e`.

use super::*;

/// Verifies `ENTRY` alternate subprogram entry points (`USING`, shared `WORKING-STORAGE`, sequential fallthrough, and `PROGRAM-POINTER`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn verbs_entry_alternate_subprogram_points_e2e() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. ENTRYDRV.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-INIT  PIC 9(3) VALUE 100.
01 WS-DELTA PIC 9(3) VALUE 25.
01 WS-RES   PIC 9(3) VALUE 0.
01 WS-PPTR  USAGE PROGRAM-POINTER VALUE NULL.
PROCEDURE DIVISION.
    CALL "STATEFUL" USING WS-INIT.
    CALL "ADDSTATE" USING WS-DELTA.
    SET WS-PPTR TO ENTRY "GETSTATE".
    CALL WS-PPTR USING WS-RES.
    DISPLAY "ENTRY-RES=" WS-RES.
    STOP RUN.
END PROGRAM ENTRYDRV.

IDENTIFICATION DIVISION.
PROGRAM-ID. STATEFUL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 S-ACC PIC 9(3) VALUE 0.
LINKAGE SECTION.
01 L-SEED  PIC 9(3).
01 L-ADD   PIC 9(3).
01 L-OUT   PIC 9(3).
PROCEDURE DIVISION USING L-SEED.
    MOVE L-SEED TO S-ACC.
    ADD 5 TO S-ACC.
    ENTRY "FALLTHRU_NOP".
    ADD 1 TO S-ACC.
    GOBACK.

P-ALT.
    ENTRY "ADDSTATE" USING L-ADD.
    ADD L-ADD TO S-ACC.
    GOBACK.

    ENTRY "GETSTATE" USING L-OUT.
    MOVE S-ACC TO L-OUT.
    GOBACK.
END PROGRAM STATEFUL.
"#;
    let (rc, stdout, stderr) = run_cobol_full("entry_verb", src, &[], &[], &[], &[])?;
    assert_eq!(rc, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "ENTRY-RES=131");
    Ok(())
}

/// Verifies ISO Data Division `VALIDATE` (`DESTINATION`, `DEFAULT`, `PRESENT WHEN`, `88 VALID`/`INVALID`, `INVALID WHEN`, and `VALIDATE-STATUS`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn verbs_validate_data_division_status_and_destination_rules_e2e() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. VALTEST.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-HAS-OPT   PIC X VALUE "Y".
01 DST-QTY      PIC 9(3) VALUE 0.
01 DST-CODE     PIC X(2) VALUE "XX".
01 ST-QTY       PIC 9 VALUE 0.
01 ST-TAG       PIC X(3) VALUE "OK ".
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
    MOVE 025 TO RAW-QTY.
    MOVE SPACES TO OPT-CODE.
    VALIDATE IN-FORM.
    DISPLAY "PASS1=" DST-QTY "|" DST-CODE "|" ST-QTY "|" ST-TAG.

    MOVE "AB!DF" TO IN-FORM.
    VALIDATE IN-FORM.
    DISPLAY "FMT=" DST-QTY "|" ST-QTY "|" ST-TAG.

    MOVE 099 TO RAW-QTY.
    VALIDATE IN-FORM.
    DISPLAY "CNT=" DST-QTY "|" ST-QTY "|" ST-TAG.

    MOVE "OK " TO ST-TAG.
    MOVE 050 TO RAW-QTY.
    MOVE "N" TO WS-HAS-OPT.
    MOVE "ZZ" TO DST-CODE.
    VALIDATE IN-FORM.
    DISPLAY "REL=" DST-QTY "|" DST-CODE "|" ST-QTY "|" ST-TAG.
    STOP RUN.
"#;
    let (rc, stdout, stderr) = run_cobol_full("validate_verb", src, &[], &[], &[], &[])?;
    assert_eq!(rc, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines,
        vec![
            "PASS1=025|DF|0|OK ",
            "FMT=025|1|OK ",
            "CNT=025|2|BAD",
            "REL=025|DF|3|OK ",
        ]
    );
    Ok(())
}
