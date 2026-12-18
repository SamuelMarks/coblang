//! End-to-end positive execution and negative era-boundary verification across all 10 formal COBOL standards (`1960`–`2023`).

#![forbid(unsafe_code)]

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use coblang_common::{DriverFlavor, Result};
use coblang_scaffold_driver::{EXIT_INPUT_ERROR, execute_compiler_driver};

use coblang_rt as _;

/// Monotonic sandbox directory counter.
static STD_SEQ: AtomicU64 = AtomicU64::new(1);

/// Creates an isolated temporary directory for multi-standard driver tests.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
fn make_std_dir() -> Result<std::path::PathBuf> {
    let id = STD_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-10std-{}-{id}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Runs `coblang` with `flags` in `cwd` and returns `(exit_code, stdout_str, stderr_str)`.
///
/// # Arguments
///
/// * `cwd` - Sandbox working directory.
/// * `flags` - CLI arguments excluding `argv[0]`.
fn run_drv(cwd: &Path, flags: &[&str]) -> (u8, String, String) {
    let args: Vec<String> = flags.iter().map(|s| String::from(*s)).collect();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let rc = execute_compiler_driver(DriverFlavor::Coblang, &args, &[], cwd, &mut out, &mut err);
    (
        rc,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    )
}

/// Verifies `COBOL-60`, `COBOL-61`, `COBOL-61 Extended`, `COBOL-65`, and `COBOL-68` positive execution & era boundaries.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pre_cobol74_standards_positive_and_boundary_matrix() -> Result<()> {
    let dir = make_std_dir()?;

    std::fs::write(
        dir.join("c60_ok.cob"),
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. C60OK.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       77 WS-X SIZE IS 4 CHARACTERS CLASS IS ALPHANUMERIC VALUE \"A0B0\".\n       PROCEDURE DIVISION.\n       P-START.\n           EXAMINE WS-X REPLACING ALL \"0\" BY \"1\".\n           DISPLAY WS-X.\n           STOP RUN.\n",
    )?;
    let (rc60, out60, err60) = run_drv(&dir, &["-std=cobol-60", "-x", "-j", "-g", "c60_ok.cob"]);
    assert_eq!(rc60, 0, "COBOL-60 positive failed: {err60}");
    assert_eq!(out60.trim(), "A1B1");

    std::fs::write(
        dir.join("c60_bad.cob"),
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. C60BAD.\n       PROCEDURE DIVISION.\n       P1.\n           CALL \"SUB\".\n           STOP RUN.\n",
    )?;
    let (rc60b, _, err60b) = run_drv(&dir, &["-std=cobol60", "-fsyntax-only", "c60_bad.cob"]);
    assert_eq!(
        rc60b, EXIT_INPUT_ERROR,
        "expected CALL rejected in COBOL-60: {err60b}"
    );

    std::fs::write(
        dir.join("c61_ok.cob"),
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. C61OK.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       01 REC.\n          05 A PIC X(2) VALUE \"HI\".\n          05 B PIC X(2) VALUE \"61\".\n       66 FULL-REC RENAMES A THRU B.\n       PROCEDURE DIVISION.\n       P1.\n           DISPLAY FULL-REC.\n           STOP RUN.\n",
    )?;
    let (rc61, out61, err61) = run_drv(&dir, &["-std=cobol-61", "-x", "-j", "c61_ok.cob"]);
    assert_eq!(rc61, 0, "COBOL-61 positive failed: {err61}");
    assert_eq!(out61.trim(), "HI61");

    std::fs::write(
        dir.join("c61e_bad.cob"),
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. C61EB.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       01 T.\n          05 E PIC X OCCURS 3 INDEXED BY IDX.\n       PROCEDURE DIVISION.\n       P1.\n           STOP RUN.\n",
    )?;
    let (rc61eb, _, _) = run_drv(
        &dir,
        &["-std=cobol-61-extended", "-fsyntax-only", "c61e_bad.cob"],
    );
    assert_eq!(rc61eb, EXIT_INPUT_ERROR);
    let (rc65, _, err65) = run_drv(&dir, &["-std=cobol-65", "-fsyntax-only", "c61e_bad.cob"]);
    assert_eq!(rc65, 0, "INDEXED BY must pass in COBOL-65: {err65}");

    std::fs::write(
        dir.join("msg.cpy"),
        "       77 CP-MSG PIC X(4) VALUE \"OK68\".\n",
    )?;
    std::fs::write(
        dir.join("c68_ok.cob"),
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. C68OK.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       COPY \"msg.cpy\".\n       PROCEDURE DIVISION.\n       P1.\n           DISPLAY CP-MSG.\n           STOP RUN.\n",
    )?;
    let (rc61e_cp, _, _) = run_drv(&dir, &["-std=cobol61ext", "-fsyntax-only", "c68_ok.cob"]);
    assert_eq!(rc61e_cp, EXIT_INPUT_ERROR);
    let (rc65_cp, out65_cp, err65_cp) = run_drv(&dir, &["-std=cobol65", "-x", "-j", "c68_ok.cob"]);
    assert_eq!(rc65_cp, 0, "COBOL-65 COPY failed: {err65_cp}");
    assert_eq!(out65_cp.trim(), "OK68");
    let (rc68, out68, err68) = run_drv(&dir, &["-std=cobol-68", "-x", "-j", "c68_ok.cob"]);
    assert_eq!(rc68, 0, "COBOL-68 COPY failed: {err68}");
    assert_eq!(out68.trim(), "OK68");

    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Verifies `COBOL-74`, `COBOL-85`, `COBOL-2002`, `COBOL-2014`, and `COBOL-2023` positive execution & era boundaries.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobol74_through_cobol2023_positive_and_boundary_matrix() -> Result<()> {
    let dir = make_std_dir()?;

    std::fs::write(
        dir.join("c74_ok.cob"),
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. C74OK.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       77 S PIC X(4) VALUE \"a-b-\".\n       PROCEDURE DIVISION.\n       P1.\n           INSPECT S REPLACING ALL \"-\" BY \"+\".\n           DISPLAY S.\n           STOP RUN.\n",
    )?;
    let (rc68_in, _, _) = run_drv(&dir, &["-std=cobol68", "-fsyntax-only", "c74_ok.cob"]);
    assert_eq!(rc68_in, EXIT_INPUT_ERROR);
    let (rc74, out74, err74) = run_drv(&dir, &["-std=cobol-74", "-x", "-j", "c74_ok.cob"]);
    assert_eq!(rc74, 0, "COBOL-74 INSPECT failed: {err74}");
    assert_eq!(out74.trim(), "a+b+");

    std::fs::write(
        dir.join("c85_ok.cob"),
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. C85OK.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       77 S PIC X(6) VALUE \"ABCDEF\".\n       PROCEDURE DIVISION.\n           IF S(2:3) = \"BCD\"\n               DISPLAY FUNCTION LOWER-CASE(S(2:3))\n           END-IF.\n           STOP RUN.\n",
    )?;
    let (rc74_end, _, _) = run_drv(&dir, &["-std=cobol74", "-fsyntax-only", "c85_ok.cob"]);
    assert_eq!(rc74_end, EXIT_INPUT_ERROR);
    let (rc85, out85, err85) = run_drv(&dir, &["-std=cobol-85", "-x", "-j", "c85_ok.cob"]);
    assert_eq!(rc85, 0, "COBOL-85 failed: {err85}");
    assert_eq!(out85.trim(), "bcd");

    std::fs::write(
        dir.join("c02_ok.cob"),
        "       >>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. C02OK.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 NAT-ITEM PIC N(2) USAGE NATIONAL VALUE N\"02\".\n01 SCR-VAL  PIC X(2) VALUE \"OK\".\nSCREEN SECTION.\n01 MAIN-SCR.\n   05 LINE 1 COL 1 PIC X(2) FROM SCR-VAL.\nPROCEDURE DIVISION.\n    DISPLAY MAIN-SCR.\n    DISPLAY FUNCTION DISPLAY-OF(NAT-ITEM, 1208).\n    GOBACK.\n",
    )?;
    let (rc85_free, _, _) = run_drv(&dir, &["-std=cobol85", "-fsyntax-only", "c02_ok.cob"]);
    assert_eq!(rc85_free, EXIT_INPUT_ERROR);
    let (rc02, out02, err02) = run_drv(&dir, &["-std=cobol-2002", "-x", "-j", "c02_ok.cob"]);
    assert_eq!(rc02, 0, "COBOL-2002 failed: {err02}");
    assert!(
        out02.contains("02"),
        "unexpected COBOL-2002 stdout: {out02}"
    );

    std::fs::write(
        dir.join("c14_ok.cob"),
        "       >>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. C14OK.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 T-AMT IS TYPEDEF PIC 9(4).\n01 V-AMT TYPE T-AMT VALUE 2014.\n01 DF USAGE FLOAT-DECIMAL-16.\nPROCEDURE DIVISION.\n    MOVE V-AMT TO DF.\n    DISPLAY V-AMT.\n    GOBACK.\n",
    )?;
    let (rc02_df, _, _) = run_drv(&dir, &["-std=cobol2002", "-fsyntax-only", "c14_ok.cob"]);
    assert_eq!(rc02_df, EXIT_INPUT_ERROR);
    let (rc14, out14, err14) = run_drv(&dir, &["-std=cobol-2014", "-x", "-j", "c14_ok.cob"]);
    assert_eq!(rc14, 0, "COBOL-2014 failed: {err14}");
    assert_eq!(out14.trim(), "2014");

    std::fs::write(
        dir.join("c23_ok.cob"),
        "       >>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. C23OK.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 U-TXT PIC U(4) VALUE \"2023\".\n01 X-DOC PIC X(24) VALUE \"<amt>42</amt>\".\n01 X-SCH PIC X(120) VALUE '<xs:schema xmlns:xs=\"http://www.w3.org/2001/XMLSchema\"><xs:element name=\"amt\" type=\"xs:integer\"/></xs:schema>'.\nPROCEDURE DIVISION.\n    XML PARSE X-DOC VALIDATING WITH X-SCH PROCESSING PROCEDURE P-EV\n        ON EXCEPTION DISPLAY \"BAD\"\n    END-XML.\n    COMMIT.\n    ROLLBACK.\n    DISPLAY U-TXT.\n    GOBACK.\nP-EV.\n    CONTINUE.\n",
    )?;
    let (rc14_u, _, _) = run_drv(&dir, &["-std=cobol2014", "-fsyntax-only", "c23_ok.cob"]);
    assert_eq!(rc14_u, EXIT_INPUT_ERROR);
    let (rc02_u, _, _) = run_drv(&dir, &["-std=cobol2002", "-fsyntax-only", "c23_ok.cob"]);
    assert_eq!(rc02_u, EXIT_INPUT_ERROR);
    let (rc23, out23, err23) = run_drv(&dir, &["-std=cobol-2023", "-x", "-j", "c23_ok.cob"]);
    assert_eq!(rc23, 0, "COBOL-2023 failed: {err23}");
    assert_eq!(out23.trim(), "2023");

    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Verifies Phase G7 WebAssembly companion C thunk synthesis (variadic, 64-bit, floats, pointer returns)
/// and `-fsanitize=address,undefined` / `-fno-sanitize=...` object emission flags.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase_g7_wasm_c_companion_tail_and_sanitizer_driver_flags() -> Result<()> {
    use coblang_scaffold_driver::pipeline::synthesize_wasm_c_companion_registration_tail;

    assert_eq!(
        synthesize_wasm_c_companion_registration_tail(
            "/* comment only */\nstatic int hidden(void) { return 1; }\n"
        ),
        ""
    );
    assert_eq!(
        synthesize_wasm_c_companion_registration_tail(
            "extern void coblang_rt_register_static_entry(void); int f(void) { return 0; }"
        ),
        ""
    );

    let rich_c = r#"
#include <stdint.h>
// Line comment with "quotes" and 'c'
/* Block comment */
void reset_unit(void) {}
char *fetch_ptr(const char *key) { return (char *)key; }
int64_t calc64(int64_t a, float b, double c) { return a + (int64_t)b + (int64_t)c; }
int CAPI(void *p1, ...) { return p1 != 0; }
int main(void) { return 0; }
"#;
    let tail = synthesize_wasm_c_companion_registration_tail(rich_c);
    assert!(tail.contains("reset_unit\\t4"));
    assert!(tail.contains("fetch_ptr\\t4"));
    assert!(tail.contains("(__UINTPTR_TYPE__)(fetch_ptr("));
    assert!(tail.contains("calc64\\t4"));
    assert!(tail.contains("CAPI\\t4"));
    assert!(!tail.contains("\"main\\t4\""));

    let dir = make_std_dir()?;
    std::fs::write(
        dir.join("san_ok.cob"),
        "       >>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. SANOK.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 V PIC X(4) VALUE \"ABCD\".\nPROCEDURE DIVISION.\n    DISPLAY V.\n    GOBACK.\n",
    )?;
    let (rc_san, _, err_san) = run_drv(
        &dir,
        &[
            "-c",
            "-fsanitize=address,undefined",
            "-o",
            "san_ok.o",
            "san_ok.cob",
        ],
    );
    assert_eq!(rc_san, 0, "sanitizer object compile failed: {err_san}");
    assert!(dir.join("san_ok.o").is_file());

    let (rc_bad_san, _, _) = run_drv(&dir, &["-c", "-fsanitize=bogus_sanitizer", "san_ok.cob"]);
    assert_ne!(rc_bad_san, 0);

    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Verifies `COBOL-60`, `COBOL-61`, `COBOL-61 Extended`, and `COBOL-65` end-to-end execution.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobol60_through_cobol65_end_to_end_conformance_suite() -> Result<()> {
    let dir = make_std_dir()?;
    verify_cobol60_and_61_e2e(&dir)?;
    verify_cobol61_extended_and_65_e2e(&dir)?;
    verify_cobol65_actual_key_e2e(&dir)?;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Runs `COBOL-60` and `COBOL-61` positive execution and negative era-boundary checks in `dir`.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem setup failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol60_and_61_e2e(dir: &Path) -> Result<()> {
    std::fs::write(
        dir.join("rates.inc"),
        "       01 K-TAX SIZE IS 2 DIGITS CLASS IS NUMERIC VALUE 15.\n",
    )?;
    std::fs::write(
        dir.join("c60_e2e.cob"),
        concat!(
            "       IDENTIFICATION DIVISION.\n",
            "       PROGRAM-ID. C60E2E.\n",
            "       DATA DIVISION.\n",
            "       WORKING-STORAGE SECTION.\n",
            "       77 BASE-AMT SIZE IS 3 DIGITS CLASS IS NUMERIC VALUE 100.\n",
            "       77 TOT-AMT  SIZE IS 3 DIGITS CLASS IS NUMERIC VALUE 0.\n",
            "       77 EDIT-OUT SIZE IS 4 ZERO SUPPRESS.\n",
            "       CONSTANT SECTION.\n",
            "       INCLUDE \"rates.inc\".\n",
            "       PROCEDURE DIVISION.\n",
            "       P-DOC.\n",
            "           NOTE DON'T WORRY ABOUT \"UNCLOSED QUOTES IN THIS PARAGRAPH.\n",
            "           STILL IGNORED IN COBOL-60!\n",
            "       P-EXEC.\n",
            "           DEFINE ADD-RATE (SRC, RATE, DST) AS\n",
            "               COMPUTE DST EQUALS SRC + RATE.\n",
            "           NOTE INLINE DON'T FAIL ON APOSTROPHE.\n",
            "           ADD-RATE (BASE-AMT, K-TAX, TOT-AMT).\n",
            "           COMPUTE EDIT-OUT FROM TOT-AMT.\n",
            "           ENTER COBOL.\n",
            "           DISPLAY TOT-AMT \":\" EDIT-OUT.\n",
            "           STOP RUN.\n",
        ),
    )?;
    let (rc60, out60, err60) = run_drv(dir, &["-std=cobol60", "-x", "-j", "c60_e2e.cob"]);
    assert_eq!(rc60, 0, "COBOL-60 E2E failed: {err60}");
    assert_eq!(out60.trim(), "115: 115");

    std::fs::write(
        dir.join("c60_pic_bad.cob"),
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. C60PB.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       77 X PIC 99.\n       PROCEDURE DIVISION.\n           STOP RUN.\n",
    )?;
    let (rc60_pic, _, _) = run_drv(dir, &["-std=cobol60", "-fsyntax-only", "c60_pic_bad.cob"]);
    assert_eq!(rc60_pic, EXIT_INPUT_ERROR);

    std::fs::write(
        dir.join("c61_seek.cob"),
        concat!(
            "       IDENTIFICATION DIVISION.\n",
            "       PROGRAM-ID. C61SK.\n",
            "       DATA DIVISION.\n",
            "       WORKING-STORAGE SECTION.\n",
            "       77 V PIC 9(3) SIZE IS 3 DIGITS CLASS IS NUMERIC VALUE 061.\n",
            "       PROCEDURE DIVISION.\n",
            "       P1.\n",
            "           DISPLAY V.\n",
            "           STOP RUN.\n",
        ),
    )?;
    let (rc61, out61, err61) = run_drv(dir, &["-std=cobol61", "-x", "-j", "c61_seek.cob"]);
    assert_eq!(rc61, 0, "COBOL-61 E2E failed: {err61}");
    assert_eq!(out61.trim(), "061");
    Ok(())
}

/// Runs `COBOL-61 Extended` (`RENAMES`, `CORRESPONDING`, `SORT`, `REPORT WRITER`) and `COBOL-65` (`ACTUAL KEY` + `SEEK`) E2E tests.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem setup failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol61_extended_and_65_e2e(dir: &Path) -> Result<()> {
    std::fs::write(
        dir.join("c61ext_e2e.cob"),
        concat!(
            "       IDENTIFICATION DIVISION.\n",
            "       PROGRAM-ID. C61EXT.\n",
            "       ENVIRONMENT DIVISION.\n",
            "       INPUT-OUTPUT SECTION.\n",
            "       FILE-CONTROL.\n",
            "           SELECT S-WORK ASSIGN TO \"sw.tmp\".\n",
            "           SELECT R-OUT  ASSIGN TO \"rpt61e.txt\".\n",
            "       DATA DIVISION.\n",
            "       FILE SECTION.\n",
            "       SD S-WORK.\n",
            "       01 S-REC.\n",
            "          05 S-KEY PIC X(2).\n",
            "       FD R-OUT LABEL RECORDS ARE OMITTED REPORT IS RPT1.\n",
            "       WORKING-STORAGE SECTION.\n",
            "       01 G-SRC.\n",
            "          05 A PIC 99 VALUE 20.\n",
            "          05 B PIC 99 VALUE 05.\n",
            "       66 AB-REN RENAMES A THRU B.\n",
            "       01 G-DST.\n",
            "          05 A PIC 99 VALUE 00.\n",
            "          05 B PIC 99 VALUE 00.\n",
            "       77 SORTED-OUT PIC X(4) VALUE SPACES.\n",
            "       REPORT SECTION.\n",
            "       RD RPT1 PAGE LIMIT IS 20 LINES.\n",
            "       01 R-LINE TYPE IS DETAIL LINE IS PLUS 1.\n",
            "          05 COLUMN NUMBER IS 1 PIC X(4) SOURCE IS AB-REN.\n",
            "       PROCEDURE DIVISION.\n",
            "       P-MAIN.\n",
            "           MOVE CORRESPONDING G-SRC TO G-DST.\n",
            "           ADD CORRESPONDING G-SRC TO G-DST.\n",
            "           SUBTRACT CORRESPONDING G-SRC FROM G-DST.\n",
            "           SORT S-WORK ON ASCENDING KEY S-KEY\n",
            "               INPUT PROCEDURE IS P-IN\n",
            "               OUTPUT PROCEDURE IS P-OUT.\n",
            "           OPEN OUTPUT R-OUT.\n",
            "           INITIATE RPT1.\n",
            "           GENERATE R-LINE.\n",
            "           TERMINATE RPT1.\n",
            "           CLOSE R-OUT.\n",
            "           DISPLAY AB-REN \":\" A OF G-DST \":\" B OF G-DST \":\" SORTED-OUT.\n",
            "           STOP RUN.\n",
            "       P-IN.\n",
            "           MOVE \"B2\" TO S-KEY. RELEASE S-REC.\n",
            "           MOVE \"A1\" TO S-KEY. RELEASE S-REC.\n",
            "       P-OUT.\n",
            "           RETURN S-WORK AT END GO TO P-OUT-END.\n",
            "           MOVE S-KEY TO SORTED-OUT.\n",
            "       P-OUT-END.\n",
            "           EXIT.\n",
        ),
    )?;
    for flag in ["-std=cobol61ext", "-std=cobol-61-extended"] {
        let (rc, out, err) = run_drv(dir, &[flag, "-x", "-j", "c61ext_e2e.cob"]);
        assert_eq!(rc, 0, "`{flag}` E2E failed: {err}");
        assert_eq!(out.trim(), "2005:20:05:A1");
        let rpt_text = std::fs::read_to_string(dir.join("rpt61e.txt"))?;
        assert!(
            rpt_text.contains("2005"),
            "missing report line in `{rpt_text}`"
        );
    }
    Ok(())
}

/// Runs `COBOL-65` mass-storage `ACTUAL KEY` + `SEEK` random-access `READ`/`WRITE` E2E verification.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem setup failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol65_actual_key_e2e(dir: &Path) -> Result<()> {
    std::fs::write(
        dir.join("c65_mass.cob"),
        concat!(
            "       IDENTIFICATION DIVISION.\n",
            "       PROGRAM-ID. C65MASS.\n",
            "       ENVIRONMENT DIVISION.\n",
            "       INPUT-OUTPUT SECTION.\n",
            "       FILE-CONTROL.\n",
            "           SELECT F-MS ASSIGN TO \"mass65.dat\"\n",
            "               ACCESS MODE IS RANDOM\n",
            "               ACTUAL KEY IS WS-KEY.\n",
            "       DATA DIVISION.\n",
            "       FILE SECTION.\n",
            "       FD F-MS LABEL RECORDS ARE STANDARD.\n",
            "       01 MS-REC PIC X(4).\n",
            "       WORKING-STORAGE SECTION.\n",
            "       77 WS-KEY PIC 99 VALUE 0.\n",
            "       77 GOT-3  PIC X(4) VALUE SPACES.\n",
            "       77 MISS-9 PIC X(2) VALUE \"NO\".\n",
            "       PROCEDURE DIVISION.\n",
            "       P-RUN.\n",
            "           OPEN OUTPUT F-MS.\n",
            "           MOVE 3 TO WS-KEY. MOVE \"REC3\" TO MS-REC.\n",
            "           SEEK F-MS RECORD. WRITE MS-REC.\n",
            "           MOVE 1 TO WS-KEY. MOVE \"REC1\" TO MS-REC. WRITE MS-REC.\n",
            "           CLOSE F-MS.\n",
            "           OPEN INPUT F-MS.\n",
            "           MOVE 3 TO WS-KEY. SEEK F-MS RECORD.\n",
            "           READ F-MS INVALID KEY MOVE \"ERR3\" TO MS-REC.\n",
            "           MOVE MS-REC TO GOT-3.\n",
            "           MOVE 9 TO WS-KEY.\n",
            "           READ F-MS INVALID KEY MOVE \"OK\" TO MISS-9.\n",
            "           CLOSE F-MS.\n",
            "           DISPLAY GOT-3 \":\" MISS-9.\n",
            "           STOP RUN.\n",
        ),
    )?;
    let (rc65, out65, err65) = run_drv(dir, &["-std=cobol-65", "-x", "-j", "c65_mass.cob"]);
    assert_eq!(rc65, 0, "COBOL-65 ACTUAL KEY + SEEK E2E failed: {err65}");
    assert_eq!(out65.trim(), "REC3:OK");
    Ok(())
}

/// Verifies `COBOL-68` `COMMUNICATION SECTION` (`CD`) execution and COBOL-74 file I/O era gating.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobol68_communications_and_fileio_era_gating_suite() -> Result<()> {
    let dir = make_std_dir()?;
    verify_cobol68_mcs_e2e(&dir)?;
    verify_cobol68_era_rejections(&dir)?;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Runs a full `COBOL-68` in-memory `COMMUNICATION SECTION` (`ENABLE`, `SEND`, `ACCEPT COUNT`, `RECEIVE`, `PURGE`, `DISABLE`) program.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem setup failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol68_mcs_e2e(dir: &Path) -> Result<()> {
    std::fs::write(
        dir.join("c68_mcs.cob"),
        concat!(
            "       IDENTIFICATION DIVISION.\n",
            "       PROGRAM-ID. C68MCS.\n",
            "       DATA DIVISION.\n",
            "       WORKING-STORAGE SECTION.\n",
            "       77 WS-SEG1 PIC X(3) VALUE \"HEL\".\n",
            "       77 WS-SEG2 PIC X(2) VALUE \"LO\".\n",
            "       77 WS-IN   PIC X(6) VALUE SPACES.\n",
            "       77 WS-TAG  PIC X(4) VALUE \"NONE\".\n",
            "       COMMUNICATION SECTION.\n",
            "       CD CD-OUT FOR OUTPUT\n",
            "           DESTINATION COUNT IS OUT-CNT\n",
            "           TEXT LENGTH IS OUT-LEN\n",
            "           STATUS KEY IS OUT-ST\n",
            "           ERROR KEY IS OUT-ERR\n",
            "           SYMBOLIC DESTINATION IS OUT-DEST.\n",
            "       CD CD-IN FOR INPUT\n",
            "           SYMBOLIC QUEUE IS IN-Q\n",
            "           SYMBOLIC SUB-QUEUE-1 IS IN-SQ1\n",
            "           SYMBOLIC SUB-QUEUE-2 IS IN-SQ2\n",
            "           SYMBOLIC SUB-QUEUE-3 IS IN-SQ3\n",
            "           MESSAGE DATE IS IN-DT\n",
            "           MESSAGE TIME IS IN-TM\n",
            "           SYMBOLIC SOURCE IS IN-SRC\n",
            "           TEXT LENGTH IS IN-LEN\n",
            "           END KEY IS IN-END\n",
            "           STATUS KEY IS IN-ST\n",
            "           MESSAGE COUNT IS IN-CNT.\n",
            "       PROCEDURE DIVISION.\n",
            "       P-MAIN.\n",
            "           MOVE \"QMAIN\" TO OUT-DEST IN-Q.\n",
            "           MOVE 1 TO OUT-CNT.\n",
            "           ENABLE OUTPUT CD-OUT WITH KEY \"K68\".\n",
            "           ENABLE INPUT CD-IN WITH KEY \"K68\".\n",
            "           MOVE 3 TO OUT-LEN.\n",
            "           SEND CD-OUT FROM WS-SEG1 WITH ESI.\n",
            "           MOVE 2 TO OUT-LEN.\n",
            "           SEND CD-OUT FROM WS-SEG2 WITH EMI.\n",
            "           ACCEPT CD-IN MESSAGE COUNT.\n",
            "           RECEIVE CD-IN MESSAGE INTO WS-IN\n",
            "               NO DATA MOVE \"NODA\" TO WS-TAG\n",
            "               WITH DATA MOVE \"DATA\" TO WS-TAG.\n",
            "           DISPLAY IN-CNT \":\" WS-TAG \":\" WS-IN \":\" IN-LEN\n",
            "               \":\" IN-END \":\" IN-ST.\n",
            "           RECEIVE CD-IN MESSAGE INTO WS-IN\n",
            "               NO DATA MOVE \"EMPT\" TO WS-TAG.\n",
            "           MOVE 3 TO OUT-LEN.\n",
            "           SEND CD-OUT FROM WS-SEG1 WITH ESI.\n",
            "           PURGE CD-IN.\n",
            "           ACCEPT CD-IN MESSAGE COUNT.\n",
            "           DISABLE INPUT CD-IN WITH KEY \"K68\".\n",
            "           DISABLE OUTPUT CD-OUT WITH KEY \"K68\".\n",
            "           DISPLAY WS-TAG \":\" IN-CNT \":\" OUT-ST.\n",
            "           STOP RUN.\n",
        ),
    )?;
    let (rc, out, err) = run_drv(dir, &["-std=cobol68", "-x", "-j", "c68_mcs.cob"]);
    assert_eq!(rc, 0, "COBOL-68 MCS E2E failed: {err}");
    assert_eq!(out.trim(), "000001:DATA:HELLO :0005:2:00\nEMPT:000000:00");
    Ok(())
}

/// Verifies `CD` era rejection (`Cobol65`, `Cobol2002`) and COBOL-74 file I/O rejection in `Cobol68`.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem setup failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol68_era_rejections(dir: &Path) -> Result<()> {
    for bad_std in ["-std=cobol65", "-std=cobol2002"] {
        let (rc, _, _) = run_drv(dir, &[bad_std, "-fsyntax-only", "c68_mcs.cob"]);
        assert_eq!(rc, EXIT_INPUT_ERROR, "`{bad_std}` must reject `CD`");
    }
    let bad_c68_cases = [
        (
            "c68_idx.cob",
            "           SELECT F1 ASSIGN TO \"x\" ORGANIZATION IS INDEXED\n               RECORD KEY IS K.\n",
            "           OPEN INPUT F1.\n",
        ),
        (
            "c68_rel.cob",
            "           SELECT F1 ASSIGN TO \"x\" ORGANIZATION IS RELATIVE.\n",
            "           OPEN INPUT F1.\n",
        ),
        (
            "c68_dyn.cob",
            "           SELECT F1 ASSIGN TO \"x\" ACCESS MODE IS DYNAMIC.\n",
            "           OPEN INPUT F1.\n",
        ),
        (
            "c68_fst.cob",
            "           SELECT F1 ASSIGN TO \"x\" FILE STATUS IS WS-ST.\n",
            "           OPEN INPUT F1.\n",
        ),
        (
            "c68_ext.cob",
            "           SELECT F1 ASSIGN TO \"x\".\n",
            "           OPEN EXTEND F1.\n",
        ),
        (
            "c68_rew.cob",
            "           SELECT F1 ASSIGN TO \"x\".\n",
            "           REWRITE R1.\n",
        ),
        (
            "c68_del.cob",
            "           SELECT F1 ASSIGN TO \"x\".\n",
            "           DELETE F1 RECORD.\n",
        ),
        (
            "c68_str.cob",
            "           SELECT F1 ASSIGN TO \"x\".\n",
            "           START F1.\n",
        ),
    ];
    for (fname, sel_clause, verb_line) in bad_c68_cases {
        let src = format!(
            concat!(
                "       IDENTIFICATION DIVISION.\n",
                "       PROGRAM-ID. BAD68.\n",
                "       ENVIRONMENT DIVISION.\n",
                "       INPUT-OUTPUT SECTION.\n",
                "       FILE-CONTROL.\n",
                "{}",
                "       DATA DIVISION.\n",
                "       FILE SECTION.\n",
                "       FD F1 LABEL RECORDS ARE STANDARD.\n",
                "       01 R1.\n",
                "          05 K PIC X(4).\n",
                "       WORKING-STORAGE SECTION.\n",
                "       77 WS-ST PIC XX.\n",
                "       PROCEDURE DIVISION.\n",
                "       P1.\n",
                "{}",
                "           STOP RUN.\n",
            ),
            sel_clause, verb_line
        );
        std::fs::write(dir.join(fname), src)?;
        let (rc, _, _) = run_drv(dir, &["-std=cobol68", "-fsyntax-only", fname]);
        assert_eq!(rc, EXIT_INPUT_ERROR, "`-std=cobol68` must reject `{fname}`");
    }
    Ok(())
}

/// Verifies `COBOL-74` `PERFORM VARYING ... AFTER`, `IS ALPHABETIC`, `FILE STATUS`, and COBOL-85 era gating.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobol74_semantics_and_era_gating_suite() -> Result<()> {
    let dir = make_std_dir()?;
    verify_cobol74_varying_and_alphabetic(&dir)?;
    verify_cobol74_file_status_e2e(&dir)?;
    verify_cobol74_era_rejections(&dir)?;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Verifies pre-COBOL-85 `PERFORM VARYING ... AFTER` reset order and uppercase-only `IS ALPHABETIC` vs `COBOL-85`.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem setup failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol74_varying_and_alphabetic(dir: &Path) -> Result<()> {
    std::fs::write(
        dir.join("c74_sem.cob"),
        concat!(
            "       IDENTIFICATION DIVISION.\n",
            "       PROGRAM-ID. C74SEM.\n",
            "       AUTHOR. CLEAN-ROOM.\n",
            "       ENVIRONMENT DIVISION.\n",
            "       CONFIGURATION SECTION.\n",
            "       SPECIAL-NAMES.\n",
            "           ALPHA74 IS STANDARD-1.\n",
            "       DATA DIVISION.\n",
            "       WORKING-STORAGE SECTION.\n",
            "       77 I       PIC 9 VALUE 0.\n",
            "       77 J       PIC 9 VALUE 0.\n",
            "       77 CNT     PIC 9 VALUE 0.\n",
            "       77 S-UP    PIC X(3) VALUE \"AB \".\n",
            "       77 S-MIX   PIC X(3) VALUE \"Ab \".\n",
            "       77 R-UP    PIC X(2) VALUE \"NO\".\n",
            "       77 R-MIX   PIC X(2) VALUE \"NO\".\n",
            "       PROCEDURE DIVISION.\n",
            "       P-MAIN.\n",
            "           PERFORM P-STEP\n",
            "               VARYING I FROM 1 BY 1 UNTIL I > 2\n",
            "               AFTER   J FROM I BY 1 UNTIL J > 2.\n",
            "           IF S-UP IS ALPHABETIC MOVE \"OK\" TO R-UP.\n",
            "           IF S-MIX IS ALPHABETIC MOVE \"OK\" TO R-MIX.\n",
            "           DISPLAY CNT \":\" I \":\" J \":\" R-UP \":\" R-MIX.\n",
            "           STOP RUN.\n",
            "       P-STEP.\n",
            "           ADD 1 TO CNT.\n",
        ),
    )?;
    let (rc74, out74, err74) = run_drv(dir, &["-std=cobol74", "-x", "-j", "c74_sem.cob"]);
    assert_eq!(rc74, 0, "COBOL-74 semantics E2E failed: {err74}");
    assert_eq!(out74.trim(), "4:3:2:OK:NO");

    let (rc85, out85, err85) = run_drv(dir, &["-std=cobol85", "-x", "-j", "c74_sem.cob"]);
    assert_eq!(rc85, 0, "COBOL-85 comparison run failed: {err85}");
    assert_eq!(out85.trim(), "3:3:3:OK:OK");
    Ok(())
}

/// Verifies ANS X3.23-1974 (`-std=cobol74`) `FILE STATUS` codes (`00` vs `05`/`07`, `30` vs `35`, `91`/`92` vs `41`/`42`).
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem setup failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol74_file_status_e2e(dir: &Path) -> Result<()> {
    std::fs::write(
        dir.join("c74_fs.cob"),
        concat!(
            "       IDENTIFICATION DIVISION.\n",
            "       PROGRAM-ID. C74FS.\n",
            "       ENVIRONMENT DIVISION.\n",
            "       INPUT-OUTPUT SECTION.\n",
            "       FILE-CONTROL.\n",
            "           SELECT OPTIONAL F-OPT ASSIGN TO \"no_opt74.dat\"\n",
            "               FILE STATUS IS ST-OPT.\n",
            "           SELECT F-REQ ASSIGN TO \"no_req74.dat\"\n",
            "               FILE STATUS IS ST-REQ.\n",
            "       DATA DIVISION.\n",
            "       FILE SECTION.\n",
            "       FD F-OPT LABEL RECORDS ARE STANDARD.\n",
            "       01 R-OPT PIC X(4).\n",
            "       FD F-REQ LABEL RECORDS ARE STANDARD.\n",
            "       01 R-REQ PIC X(4).\n",
            "       WORKING-STORAGE SECTION.\n",
            "       77 ST-OPT PIC XX VALUE SPACES.\n",
            "       77 ST-DUP PIC XX VALUE SPACES.\n",
            "       77 ST-NRW PIC XX VALUE SPACES.\n",
            "       77 ST-CLS PIC XX VALUE SPACES.\n",
            "       77 ST-REQ PIC XX VALUE SPACES.\n",
            "       PROCEDURE DIVISION.\n",
            "       P-IO.\n",
            "           OPEN INPUT F-OPT. MOVE ST-OPT TO ST-DUP.\n",
            "           OPEN INPUT F-OPT.\n",
            "           MOVE ST-OPT TO ST-NRW.\n",
            "           CLOSE F-OPT WITH NO REWIND.\n",
            "           MOVE ST-OPT TO ST-CLS.\n",
            "           CLOSE F-OPT.\n",
            "           OPEN INPUT F-REQ.\n",
            "           DISPLAY ST-DUP \":\" ST-NRW \":\" ST-CLS \":\" ST-OPT \":\" ST-REQ.\n",
            "           STOP RUN.\n",
        ),
    )?;
    let (rc74, out74, err74) = run_drv(dir, &["-std=cobol74", "-x", "-j", "c74_fs.cob"]);
    assert_eq!(rc74, 0, "COBOL-74 FILE STATUS E2E failed: {err74}");
    assert_eq!(out74.trim(), "00:91:00:92:30");
    Ok(())
}

/// Verifies strict `-std=cobol74` rejection of deleted `REMARKS.` and all COBOL-85+ constructs.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem setup failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol74_era_rejections(dir: &Path) -> Result<()> {
    let bad_c74_programs: &[(&str, &str)] = &[
        (
            "c74_rem.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       REMARKS. DELETED.\n       PROCEDURE DIVISION.\n       P1. STOP RUN.\n",
        ),
        (
            "c74_init_attr.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P IS INITIAL.\n       PROCEDURE DIVISION.\n       P1. STOP RUN.\n",
        ),
        (
            "c74_alpha_kw.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       ENVIRONMENT DIVISION.\n       CONFIGURATION SECTION.\n       SPECIAL-NAMES.\n           ALPHABET A1 IS STANDARD-1.\n       PROCEDURE DIVISION.\n       P1. STOP RUN.\n",
        ),
        (
            "c74_replace.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       REPLACE ==X== BY ==Y==.\n       PROCEDURE DIVISION.\n       P1. STOP RUN.\n",
        ),
        (
            "c74_ext_ws.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       01 X PIC X IS EXTERNAL.\n       PROCEDURE DIVISION.\n       P1. STOP RUN.\n",
        ),
        (
            "c74_glb_ws.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       01 X PIC X IS GLOBAL.\n       PROCEDURE DIVISION.\n       P1. STOP RUN.\n",
        ),
        (
            "c74_conv.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       77 X PIC X(3) VALUE \"abc\".\n       PROCEDURE DIVISION.\n       P1. INSPECT X CONVERTING \"a\" TO \"A\". STOP RUN.\n",
        ),
        (
            "c74_inl_perf.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       PROCEDURE DIVISION.\n       P1. PERFORM 2 TIMES DISPLAY \"X\" END-PERFORM. STOP RUN.\n",
        ),
        (
            "c74_test_aft.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       77 I PIC 9 VALUE 1.\n       PROCEDURE DIVISION.\n       P1. PERFORM P2 WITH TEST AFTER UNTIL I > 1. STOP RUN.\n       P2. ADD 1 TO I.\n",
        ),
        (
            "c74_3after.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       77 A PIC 9.\n       77 B PIC 9.\n       77 C PIC 9.\n       77 D PIC 9.\n       PROCEDURE DIVISION.\n       P1. PERFORM P2 VARYING A FROM 1 BY 1 UNTIL A > 1\n               AFTER B FROM 1 BY 1 UNTIL B > 1\n               AFTER C FROM 1 BY 1 UNTIL C > 1\n               AFTER D FROM 1 BY 1 UNTIL D > 1.\n           STOP RUN.\n       P2. EXIT.\n",
        ),
        (
            "c74_not_se.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       77 X PIC 9 VALUE 1.\n       PROCEDURE DIVISION.\n       P1. ADD 1 TO X NOT ON SIZE ERROR DISPLAY X. STOP RUN.\n",
        ),
        (
            "c74_dow.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       77 D PIC 9.\n       PROCEDURE DIVISION.\n       P1. ACCEPT D FROM DAY-OF-WEEK. STOP RUN.\n",
        ),
        (
            "c74_aupper.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       77 X PIC X VALUE \"A\".\n       PROCEDURE DIVISION.\n       P1. IF X IS ALPHABETIC-UPPER DISPLAY X. STOP RUN.\n",
        ),
        (
            "c74_nested.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. OUTER1.\n       PROCEDURE DIVISION.\n       P1. STOP RUN.\n       IDENTIFICATION DIVISION.\n       PROGRAM-ID. INNER1.\n       PROCEDURE DIVISION.\n       P2. EXIT PROGRAM.\n       END PROGRAM INNER1.\n       END PROGRAM OUTER1.\n",
        ),
    ];
    for &(fname, src) in bad_c74_programs {
        std::fs::write(dir.join(fname), src)?;
        let (rc, _, _) = run_drv(dir, &["-std=cobol74", "-fsyntax-only", fname]);
        assert_eq!(rc, EXIT_INPUT_ERROR, "`-std=cobol74` must reject `{fname}`");
    }
    Ok(())
}

/// Verifies `COBOL-85` `-Wobsolete` diagnostics, strict `COBOL-85` rejection of `COBOL-2002`+ constructs,
/// and `COBOL-2002`..=`COBOL-2023` rejection of all ISO-2002 deleted elements.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobol85_and_cobol2002_deleted_conformance_suite() -> Result<()> {
    let dir = make_std_dir()?;
    verify_cobol85_obsolete_and_2002_deleted(&dir)?;
    verify_cobol85_strict_post85_rejections(&dir)?;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Verifies all 13 ANSI-85 obsolete elements warn under `-std=cobol85 -Wobsolete` and error under `-std=cobol2002/2014/2023`.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem setup failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol85_obsolete_and_2002_deleted(dir: &Path) -> Result<()> {
    let obsolete_85_cases: &[(&str, &str)] = &[
        (
            "obs_alter.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       PROCEDURE DIVISION.\n       P1. ALTER P2 TO PROCEED TO P3.\n       P2. GO TO.\n       P3. STOP RUN.\n",
        ),
        (
            "obs_stoplit.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       PROCEDURE DIVISION.\n       P1. STOP \"PAUSE\". STOP RUN.\n",
        ),
        (
            "obs_author.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       AUTHOR. CLEAN-ROOM.\n       PROCEDURE DIVISION.\n       P1. STOP RUN.\n",
        ),
        (
            "obs_memsz.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       ENVIRONMENT DIVISION.\n       CONFIGURATION SECTION.\n       OBJECT-COMPUTER. X MEMORY SIZE 4096 WORDS.\n       PROCEDURE DIVISION.\n       P1. STOP RUN.\n",
        ),
        (
            "obs_seglim.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       ENVIRONMENT DIVISION.\n       CONFIGURATION SECTION.\n       OBJECT-COMPUTER. X SEGMENT-LIMIT IS 50.\n       PROCEDURE DIVISION.\n       S1 SECTION 49.\n       P1. STOP RUN.\n",
        ),
        (
            "obs_file.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       ENVIRONMENT DIVISION.\n       INPUT-OUTPUT SECTION.\n       FILE-CONTROL.\n           SELECT F1 ASSIGN TO \"f1.dat\".\n       I-O-CONTROL.\n           RERUN EVERY 10 RECORDS OF F1.\n           MULTIPLE FILE TAPE CONTAINS F1.\n       DATA DIVISION.\n       FILE SECTION.\n       FD F1 LABEL RECORDS ARE STANDARD\n           VALUE OF ID IS \"X\" DATA RECORD IS R1.\n       01 R1 PIC X(4).\n       PROCEDURE DIVISION.\n       P1. STOP RUN.\n",
        ),
        (
            "obs_dbg.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       ENVIRONMENT DIVISION.\n       CONFIGURATION SECTION.\n       SOURCE-COMPUTER. X WITH DEBUGGING MODE.\n       PROCEDURE DIVISION.\n       DECLARATIVES.\n       D1 SECTION.\n           USE FOR DEBUGGING ON ALL PROCEDURES.\n       DP1. EXIT.\n       END DECLARATIVES.\n       M1 SECTION.\n       MP1.\n      D    DISPLAY \"DBG\".\n           STOP RUN.\n",
        ),
        (
            "obs_cd.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       DATA DIVISION.\n       COMMUNICATION SECTION.\n       CD CM-IN FOR INPUT.\n       PROCEDURE DIVISION.\n       P1. STOP RUN.\n",
        ),
    ];
    for &(fname, src) in obsolete_85_cases {
        std::fs::write(dir.join(fname), src)?;
        let (rc85, _, err85) =
            run_drv(dir, &["-std=cobol85", "-Wobsolete", "-fsyntax-only", fname]);
        assert_eq!(rc85, 0, "`-std=cobol85` must accept `{fname}`: {err85}");
        assert!(
            err85.contains("obsolete"),
            "expected `-Wobsolete` diagnostic on `{fname}`, got: {err85}"
        );
        for std_mod in ["-std=cobol2002", "-std=cobol2014", "-std=cobol2023"] {
            let (rc_m, _, _) = run_drv(dir, &[std_mod, "-fsyntax-only", fname]);
            assert_eq!(
                rc_m, EXIT_INPUT_ERROR,
                "`{std_mod}` must reject deleted `{fname}`"
            );
        }
    }
    std::fs::write(
        dir.join("del_dbgitem.cob"),
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       PROCEDURE DIVISION.\n       P1. DISPLAY DEBUG-ITEM. STOP RUN.\n",
    )?;
    for std_mod in ["-std=cobol2002", "-std=cobol2014", "-std=cobol2023"] {
        let (rc_m, _, _) = run_drv(dir, &[std_mod, "-fsyntax-only", "del_dbgitem.cob"]);
        assert_eq!(rc_m, EXIT_INPUT_ERROR, "`{std_mod}` must reject DEBUG-ITEM");
    }
    Ok(())
}

/// Verifies strict `-std=cobol85` rejection of `COBOL-2002`+ syntax, verbs, phrases, and de-editing `MOVE`.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem setup failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol85_strict_post85_rejections(dir: &Path) -> Result<()> {
    let bad_c85_cases: &[(&str, &str)] = &[
        (
            "c85_stargt.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P. *> inline\n       PROCEDURE DIVISION.\n       P1. STOP RUN.\n",
        ),
        (
            "c85_cdf.cob",
            "       >>DEFINE X AS 1\n       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       PROCEDURE DIVISION.\n       P1. STOP RUN.\n",
        ),
        (
            "c85_goback.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       PROCEDURE DIVISION.\n       P1. GOBACK.\n",
        ),
        (
            "c85_exitp.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       PROCEDURE DIVISION.\n       P1. EXIT PARAGRAPH.\n",
        ),
        (
            "c85_rdprev.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       ENVIRONMENT DIVISION.\n       INPUT-OUTPUT SECTION.\n       FILE-CONTROL.\n           SELECT F1 ASSIGN TO \"x\" ORGANIZATION IS SEQUENTIAL.\n       DATA DIVISION.\n       FILE SECTION.\n       FD F1.\n       01 R1 PIC X(4).\n       PROCEDURE DIVISION.\n       P1. READ F1 PREVIOUS. STOP RUN.\n",
        ),
        (
            "c85_opshar.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       ENVIRONMENT DIVISION.\n       INPUT-OUTPUT SECTION.\n       FILE-CONTROL.\n           SELECT F1 ASSIGN TO \"x\".\n       DATA DIVISION.\n       FILE SECTION.\n       FD F1.\n       01 R1 PIC X(4).\n       PROCEDURE DIVISION.\n       P1. OPEN INPUT F1 SHARING WITH NO OTHER. STOP RUN.\n",
        ),
        (
            "c85_unlock.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       ENVIRONMENT DIVISION.\n       INPUT-OUTPUT SECTION.\n       FILE-CONTROL.\n           SELECT F1 ASSIGN TO \"x\".\n       DATA DIVISION.\n       FILE SECTION.\n       FD F1.\n       01 R1 PIC X(4).\n       PROCEDURE DIVISION.\n       P1. UNLOCK F1. STOP RUN.\n",
        ),
        (
            "c85_wrfile.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       ENVIRONMENT DIVISION.\n       INPUT-OUTPUT SECTION.\n       FILE-CONTROL.\n           SELECT F1 ASSIGN TO \"x\".\n       DATA DIVISION.\n       FILE SECTION.\n       FD F1.\n       01 R1 PIC X(4).\n       WORKING-STORAGE SECTION.\n       77 W1 PIC X(4) VALUE \"ABCD\".\n       PROCEDURE DIVISION.\n       P1. WRITE FILE F1 FROM W1. STOP RUN.\n",
        ),
        (
            "c85_tblsort.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       01 G1.\n          05 E1 PIC X(2) OCCURS 3 TIMES ASCENDING KEY IS E1.\n       PROCEDURE DIVISION.\n       P1. SORT E1. STOP RUN.\n",
        ),
        (
            "c85_initfil.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       01 G1.\n          05 FILLER PIC X VALUE \"A\".\n       PROCEDURE DIVISION.\n       P1. INITIALIZE G1 WITH FILLER. STOP RUN.\n",
        ),
        (
            "c85_setfalse.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       01 F1 PIC X VALUE \"N\".\n          88 IS-YES VALUE \"Y\" FALSE \"N\".\n       PROCEDURE DIVISION.\n       P1. SET IS-YES TO FALSE. STOP RUN.\n",
        ),
        (
            "c85_stopret.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       PROCEDURE DIVISION.\n       P1. STOP RUN RETURNING 0.\n",
        ),
        (
            "c85_rndmode.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       77 N1 PIC 99 VALUE 1.\n       PROCEDURE DIVISION.\n       P1. ADD 1 TO N1 ROUNDED MODE IS NEAREST-EVEN. STOP RUN.\n",
        ),
        (
            "c85_xml.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       77 X1 PIC X(20).\n       77 S1 PIC X(4) VALUE \"A\".\n       PROCEDURE DIVISION.\n       P1. XML GENERATE X1 FROM S1. STOP RUN.\n",
        ),
        (
            "c85_deedit.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       77 E1 PIC ZZ9 VALUE 12.\n       77 N1 PIC 999.\n       PROCEDURE DIVISION.\n       P1. MOVE E1 TO N1. STOP RUN.\n",
        ),
        (
            "c85_valcl.cob",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       01 V1 PIC 99 DEFAULT IS 5.\n       PROCEDURE DIVISION.\n       P1. STOP RUN.\n",
        ),
    ];
    for &(fname, src) in bad_c85_cases {
        std::fs::write(dir.join(fname), src)?;
        let (rc, _, _) = run_drv(dir, &["-std=cobol85", "-fsyntax-only", fname]);
        assert_eq!(rc, EXIT_INPUT_ERROR, "`-std=cobol85` must reject `{fname}`");
    }
    Ok(())
}

/// Verifies `COBOL-2002` `VALIDATE`, `TYPEDEF IS STRONG`, OO COBOL, bit algebra, arithmetic, and `SCREEN` rules.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobol2002_positive_and_negative_conformance_suite() -> Result<()> {
    let dir = make_std_dir()?;
    verify_cobol2002_validate_and_strong_typedef(&dir)?;
    verify_cobol2002_oo_generics_properties_and_exceptions(&dir)?;
    verify_cobol2002_oo_negative_rejections(&dir)?;
    verify_cobol2002_bits_arithmetic_and_screen(&dir)?;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Verifies `COBOL-2002` multi-dimensional `VALIDATE` (`OCCURS ... VARYING`) and `TYPEDEF IS STRONG`.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem I/O failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol2002_validate_and_strong_typedef(dir: &Path) -> Result<()> {
    let val_src = "       >>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
PROGRAM-ID. C02VAL.
DATA DIVISION.
WORKING-STORAGE SECTION.
77 VR PIC 99 VALUE 0.
77 VC PIC 99 VALUE 0.
01 DEST-TBL.
   05 D-ROW OCCURS 2 TIMES.
      10 D-COL PIC 99 OCCURS 3 TIMES VALUE 0.
01 SRC-TBL.
   05 S-ROW OCCURS 2 TIMES VARYING VR FROM 10 BY 10.
      10 S-COL PIC 99 OCCURS 3 TIMES VARYING VC FROM 1 BY 2
         DEFAULT IS 77
         DESTINATION IS D-COL(1, 1).
PROCEDURE DIVISION.
    MOVE SPACES TO SRC-TBL.
    VALIDATE SRC-TBL.
    DISPLAY VR \"-\" VC \"-\" D-COL(1, 1).
    STOP RUN.
";
    std::fs::write(dir.join("c02_val.cob"), val_src)?;
    let (rc_v, out_v, err_v) = run_drv(dir, &["-std=cobol2002", "-x", "-j", "c02_val.cob"]);
    assert_eq!(rc_v, 0, "COBOL-2002 VALIDATE failed: {err_v}");
    assert_eq!(out_v.trim(), "30-07-77");

    let strong_ok = "       >>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
PROGRAM-ID. C02STR.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 PRICE-T IS TYPEDEF STRONG PIC 9(4).
01 P1 TYPE PRICE-T.
01 P2 TYPE PRICE-T.
PROCEDURE DIVISION.
    MOVE P1 TO P2.
    IF P1 = P2
       DISPLAY \"STRONG-OK\"
    END-IF.
    STOP RUN.
";
    std::fs::write(dir.join("c02_str_ok.cob"), strong_ok)?;
    let (rc_s, out_s, err_s) = run_drv(dir, &["-std=cobol2002", "-x", "-j", "c02_str_ok.cob"]);
    assert_eq!(
        rc_s, 0,
        "COBOL-2002 STRONG TYPEDEF positive failed: {err_s}"
    );
    assert_eq!(out_s.trim(), "STRONG-OK");

    let bad_strong: &[(&str, &str)] = &[
        (
            "str_lit_move.cob",
            "       >>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. P.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 T1 IS TYPEDEF STRONG PIC 9(4).\n01 A TYPE T1.\nPROCEDURE DIVISION.\n    MOVE 12 TO A.\n    STOP RUN.\n",
        ),
        (
            "str_cross_move.cob",
            "       >>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. P.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 T1 IS TYPEDEF STRONG PIC 9(4).\n01 T2 IS TYPEDEF STRONG PIC 9(4).\n01 A TYPE T1.\n01 B TYPE T2.\nPROCEDURE DIVISION.\n    MOVE A TO B.\n    STOP RUN.\n",
        ),
        (
            "str_cmp.cob",
            "       >>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. P.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 T1 IS TYPEDEF STRONG PIC 9(4).\n01 T2 IS TYPEDEF STRONG PIC 9(4).\n01 A TYPE T1.\n01 B TYPE T2.\nPROCEDURE DIVISION.\n    IF A = B DISPLAY \"X\" END-IF.\n    STOP RUN.\n",
        ),
        (
            "str_redef.cob",
            "       >>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. P.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 T1 IS TYPEDEF STRONG PIC X(4).\n01 A TYPE T1.\n01 B REDEFINES A PIC X(4).\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        ),
    ];
    for &(fname, src) in bad_strong {
        std::fs::write(dir.join(fname), src)?;
        let (rc_b, _, _) = run_drv(dir, &["-std=cobol2002", "-fsyntax-only", fname]);
        assert_eq!(
            rc_b, EXIT_INPUT_ERROR,
            "`-std=cobol2002` must reject STRONG violation `{fname}`"
        );
    }
    Ok(())
}

/// Verifies ISO-2002 OO `IMPLEMENTS`, generic `CLASS-ID ... USING` / `EXPANDS`, `PROPERTY`, and `RAISE` exception objects.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem I/O failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol2002_oo_generics_properties_and_exceptions(dir: &Path) -> Result<()> {
    let oo_ok = "       >>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION. INTERFACE-ID. IHOLDER.
PROCEDURE DIVISION.
    IDENTIFICATION DIVISION. METHOD-ID. DESCRIBE.
    DATA DIVISION. LINKAGE SECTION. 01 R PIC 9(4).
    PROCEDURE DIVISION RETURNING R. END METHOD DESCRIBE.
END INTERFACE IHOLDER.
IDENTIFICATION DIVISION. CLASS-ID. GEN-BOX USING PAYLOAD-T.
ENVIRONMENT DIVISION. CONFIGURATION SECTION. REPOSITORY. INTERFACE IHOLDER.
OBJECT. IMPLEMENTS IHOLDER.
    DATA DIVISION. WORKING-STORAGE SECTION.
    01 ITEM-VAL TYPE PAYLOAD-T PROPERTY.
    PROCEDURE DIVISION.
    IDENTIFICATION DIVISION. METHOD-ID. DESCRIBE.
    DATA DIVISION. LINKAGE SECTION. 01 R PIC 9(4).
    PROCEDURE DIVISION RETURNING R. MOVE ITEM-VAL TO R. END METHOD DESCRIBE.
END OBJECT. END CLASS GEN-BOX.
IDENTIFICATION DIVISION. CLASS-ID. BASE-EXC. OBJECT. END OBJECT. END CLASS BASE-EXC.
IDENTIFICATION DIVISION. CLASS-ID. SUB-EXC INHERITS BASE-EXC.
ENVIRONMENT DIVISION. CONFIGURATION SECTION. REPOSITORY. CLASS BASE-EXC.
OBJECT. DATA DIVISION. WORKING-STORAGE SECTION.
    01 ERR-CODE PIC 9(4) PROPERTY.
END OBJECT. END CLASS SUB-EXC.
IDENTIFICATION DIVISION. PROGRAM-ID. C02OOMAIN.
ENVIRONMENT DIVISION. CONFIGURATION SECTION. REPOSITORY.
    INTERFACE IHOLDER CLASS GEN-BOX CLASS BASE-EXC CLASS SUB-EXC
    CLASS NUM-BOX EXPANDS GEN-BOX USING NUM-T.
DATA DIVISION. WORKING-STORAGE SECTION.
01 NUM-T IS TYPEDEF PIC 9(4).
01 BOX-REF USAGE OBJECT REFERENCE ONLY NUM-BOX.
01 IFACE-REF USAGE OBJECT REFERENCE IHOLDER.
01 EXC-REF USAGE OBJECT REFERENCE SUB-EXC.
01 CAUGHT-SUB USAGE OBJECT REFERENCE SUB-EXC.
01 OUT-N PIC 9(4) VALUE 0.
01 CAUGHT-FLAG PIC X VALUE \"N\".
PROCEDURE DIVISION.
DECLARATIVES.
EXC-SEC SECTION.
    USE AFTER EXCEPTION OBJECT BASE-EXC.
EXC-PARA.
    IF EXCEPTION-OBJECT NOT = NULL MOVE \"Y\" TO CAUGHT-FLAG END-IF.
    RESUME AT NEXT STATEMENT.
END DECLARATIVES.
MAIN-SEC SECTION.
MAIN-PARA.
    INVOKE NUM-BOX \"NEW\" RETURNING BOX-REF.
    MOVE 1234 TO BOX-REF::ITEM-VAL.
    SET IFACE-REF TO BOX-REF.
    INVOKE IFACE-REF \"DESCRIBE\" RETURNING OUT-N.
    INVOKE SUB-EXC \"NEW\" RETURNING EXC-REF.
    MOVE 99 TO EXC-REF::ERR-CODE.
    RAISE EXC-REF.
    SET CAUGHT-SUB TO EXC-REF.
    DISPLAY OUT-N \"-\" BOX-REF::ITEM-VAL \"-\" CAUGHT-FLAG \"-\" CAUGHT-SUB::ERR-CODE.
    STOP RUN.
END PROGRAM C02OOMAIN.
";
    std::fs::write(dir.join("c02_oo_ok.cob"), oo_ok)?;
    let (rc_oo, out_oo, err_oo) = run_drv(dir, &["-std=cobol2002", "-x", "-j", "c02_oo_ok.cob"]);
    assert_eq!(rc_oo, 0, "COBOL-2002 OO positive failed: {err_oo}");
    assert_eq!(out_oo.trim(), "1234-1234-Y-0099");
    Ok(())
}

/// Verifies ISO-2002 OO negative rejections (`IMPLEMENTS` missing method, `NO GET`/`NO SET`, `ONLY`, `FACTORY OF`, `SUPER`).
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem I/O failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol2002_oo_negative_rejections(dir: &Path) -> Result<()> {
    let bad_oo: &[(&str, &str)] = &[
        (
            "oo_missing_impl.cob",
            "       >>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nINTERFACE-ID. IF1.\nPROCEDURE DIVISION.\nIDENTIFICATION DIVISION.\nMETHOD-ID. M1.\nPROCEDURE DIVISION.\nEND METHOD M1.\nEND INTERFACE IF1.\nIDENTIFICATION DIVISION.\nCLASS-ID. C1.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY.\n    INTERFACE IF1.\nOBJECT.\n    IMPLEMENTS IF1.\nEND OBJECT.\nEND CLASS C1.\n",
        ),
        (
            "oo_noset.cob",
            "       >>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nCLASS-ID. C1.\nOBJECT.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 P1 PIC 99 PROPERTY WITH NO SET.\nEND OBJECT.\nEND CLASS C1.\nIDENTIFICATION DIVISION.\nPROGRAM-ID. M.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY. CLASS C1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 R USAGE OBJECT REFERENCE C1.\nPROCEDURE DIVISION.\n    MOVE 5 TO R::P1.\n    STOP RUN.\n",
        ),
        (
            "oo_noget.cob",
            "       >>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nCLASS-ID. C1.\nOBJECT.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 P1 PIC 99 PROPERTY WITH NO GET.\nEND OBJECT.\nEND CLASS C1.\nIDENTIFICATION DIVISION.\nPROGRAM-ID. M.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY. CLASS C1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 R USAGE OBJECT REFERENCE C1.\nPROCEDURE DIVISION.\n    DISPLAY R::P1.\n    STOP RUN.\n",
        ),
        (
            "oo_only_sub.cob",
            "       >>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nCLASS-ID. B1.\nOBJECT.\nEND OBJECT.\nEND CLASS B1.\nIDENTIFICATION DIVISION.\nCLASS-ID. S1 INHERITS B1.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY. CLASS B1.\nOBJECT.\nEND OBJECT.\nEND CLASS S1.\nIDENTIFICATION DIVISION.\nPROGRAM-ID. M.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY. CLASS B1 CLASS S1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 RB USAGE OBJECT REFERENCE ONLY B1.\n01 RS USAGE OBJECT REFERENCE S1.\nPROCEDURE DIVISION.\n    SET RB TO RS.\n    STOP RUN.\n",
        ),
        (
            "oo_fac_mismatch.cob",
            "       >>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nCLASS-ID. C1.\nOBJECT.\nEND OBJECT.\nEND CLASS C1.\nIDENTIFICATION DIVISION.\nPROGRAM-ID. M.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY. CLASS C1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 RF USAGE OBJECT REFERENCE FACTORY OF C1.\n01 RI USAGE OBJECT REFERENCE C1.\nPROCEDURE DIVISION.\n    SET RF TO RI.\n    STOP RUN.\n",
        ),
        (
            "oo_bad_super.cob",
            "       >>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nCLASS-ID. B1.\nOBJECT.\nEND OBJECT.\nEND CLASS B1.\nIDENTIFICATION DIVISION.\nCLASS-ID. S1 INHERITS B1.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY. CLASS B1.\nOBJECT.\nPROCEDURE DIVISION.\nIDENTIFICATION DIVISION.\nMETHOD-ID. M1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 R USAGE OBJECT REFERENCE B1.\nPROCEDURE DIVISION.\n    SET R TO SUPER.\nEND METHOD M1.\nEND OBJECT.\nEND CLASS S1.\n",
        ),
    ];
    for &(fname, src) in bad_oo {
        std::fs::write(dir.join(fname), src)?;
        let (rc, _, _) = run_drv(dir, &["-std=cobol2002", "-fsyntax-only", fname]);
        assert_eq!(
            rc, EXIT_INPUT_ERROR,
            "`-std=cobol2002` must reject OO violation `{fname}`"
        );
    }
    Ok(())
}

/// Verifies >64-bit `PIC 1(72)` bit algebra, `OPTIONS. ARITHMETIC IS STANDARD / STANDARD-BINARY`, and `SCREEN` `OCCURS`/vendor rules.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem I/O failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol2002_bits_arithmetic_and_screen(dir: &Path) -> Result<()> {
    let bit_src = "       >>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
PROGRAM-ID. C02BITS.
OPTIONS.
    ARITHMETIC IS STANDARD.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 B72-A PIC 1(72) USAGE BIT VALUE B\"1011\".
01 B72-B PIC 1(72) USAGE BIT VALUE B\"1100\".
01 B72-R PIC 1(72) USAGE BIT.
01 B4-N  PIC 1(4)  USAGE BIT.
01 AR-RES PIC 9V9(6) VALUE 0.
01 AR-RND PIC 9V9(6) VALUE 0.
SCREEN SECTION.
01 SCR-TBL.
   05 SCR-ROW LINE PLUS 1 COLUMN 1 PIC X(3) FROM \"OK!\" OCCURS 2 TIMES.
PROCEDURE DIVISION.
    MOVE (B72-A B-XOR B72-B) TO B72-R.
    MOVE (B-NOT B\"1010\") TO B4-N.
    COMPUTE AR-RES = (1 / 3) * 3.
    COMPUTE AR-RND ROUNDED = (1 / 3) * 3.
    IF B72-R AND (B72-R = B\"0111\")
       DISPLAY B4-N \"-\" AR-RES \"-\" AR-RND
    END-IF.
    STOP RUN.
";
    std::fs::write(dir.join("c02_bits.cob"), bit_src)?;
    let (rc_b, out_b, err_b) = run_drv(dir, &["-std=cobol2002", "-x", "-j", "c02_bits.cob"]);
    assert_eq!(rc_b, 0, "COBOL-2002 bit/arithmetic/screen failed: {err_b}");
    assert_eq!(out_b.trim(), "0101-0.999999-1.000000");

    let stdbin_src = "       >>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
PROGRAM-ID. C02STDBIN.
OPTIONS.
    ARITHMETIC IS STANDARD-BINARY.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 A PIC S9(9) COMP-5 VALUE 2000000000.
01 B PIC S9(9) COMP-5 VALUE 2000000000.
01 R PIC S9(10) COMP-5 VALUE 0.
PROCEDURE DIVISION.
    COMPUTE R = (A + B) / 2.
    DISPLAY R.
    STOP RUN.
";
    std::fs::write(dir.join("c02_stdbin.cob"), stdbin_src)?;
    let (rc_bin, out_bin, err_bin) =
        run_drv(dir, &["-std=cobol2002", "-x", "-j", "c02_stdbin.cob"]);
    assert_eq!(rc_bin, 0, "COBOL-2002 STANDARD-BINARY failed: {err_bin}");
    assert!(
        out_bin.trim().ends_with("2000000000"),
        "unexpected STANDARD-BINARY output: {out_bin}"
    );

    let bad_scr = "       >>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
PROGRAM-ID. BADSCR.
DATA DIVISION.
SCREEN SECTION.
01 S1 LINE 1 COL 1 PIC X(4) VALUE \"ABCD\" PROMPT \"_\".
PROCEDURE DIVISION.
    STOP RUN.
";
    std::fs::write(dir.join("c02_badscr.cob"), bad_scr)?;
    let (rc_bad_scr, _, _) = run_drv(dir, &["-std=cobol2002", "-fsyntax-only", "c02_badscr.cob"]);
    assert_eq!(
        rc_bad_scr, EXIT_INPUT_ERROR,
        "`-std=cobol2002` must reject vendor SCREEN PROMPT clause"
    );
    Ok(())
}

/// Verifies ISO/IEC 1989:2014 (`COBOL-2014`) positive execution and `-std=cobol2002` negative rejections.
///
/// Covers `OCCURS DYNAMIC`, OO method overloading, `ARITHMETIC IS STANDARD-DECIMAL` + `FLOAT-DECIMAL-34` `BY VALUE`,
/// `PROCEDURE DIVISION ... RAISING ...`, strongly-typed `USAGE FUNCTION-POINTER`, and `IS [NOT] SPECIFIED`.
///
/// # Errors
///
/// Returns `CoblangError` on sandbox filesystem I/O failure.
///
/// # Panics
///
/// Panics if any positive execution or negative conformance check fails.
#[test]
fn cobol2014_positive_and_negative_conformance_suite() -> Result<()> {
    let dir = make_std_dir()?;
    verify_cobol2014_dynamic_tables_and_era_gates(&dir)?;
    verify_cobol2014_oo_overloading_and_standard_decimal(&dir)?;
    verify_cobol2014_raising_fn_ptr_and_is_specified(&dir)?;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Verifies ISO-2014 `OCCURS DYNAMIC` auto-expansion, `INITIALIZED`, `SET`, whole-group `MOVE`, `FREE`, and era/immutability rejections.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem I/O failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol2014_dynamic_tables_and_era_gates(dir: &Path) -> Result<()> {
    let dyn_src = "       >>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
PROGRAM-ID. C14DYN.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 DYN-CAP PIC 9(4) COMP-5.
01 DYN-GRP.
   05 DYN-ITEM PIC X(3) OCCURS DYNAMIC CAPACITY IN DYN-CAP FROM 2 TO 6 INITIALIZED VALUE \"DEF\".
PROCEDURE DIVISION.
    MOVE \"XYZ\" TO DYN-ITEM(4).
    SET DYN-CAP TO 5.
    DISPLAY DYN-CAP \"|\" DYN-ITEM(1) \"|\" DYN-ITEM(3) \"|\" DYN-ITEM(4) \"|\" DYN-ITEM(5).
    SET DYN-ITEM DOWN BY 2.
    DISPLAY DYN-CAP \"|\" DYN-GRP.
    FREE DYN-ITEM.
    DISPLAY DYN-CAP \"|\" DYN-ITEM(2).
    STOP RUN.
";
    std::fs::write(dir.join("c14_dyn.cob"), dyn_src)?;
    let (rc, out, err) = run_drv(dir, &["-std=cobol2014", "-x", "-j", "c14_dyn.cob"]);
    assert_eq!(rc, 0, "COBOL-2014 OCCURS DYNAMIC failed: {err}");
    let lines: Vec<&str> = out.lines().map(str::trim).collect();
    assert_eq!(
        lines,
        vec!["0005|DEF|DEF|XYZ|DEF", "0003|DEFDEFDEF", "0002|DEF"]
    );

    let (rc_02, _, _) = run_drv(dir, &["-std=cobol2002", "-fsyntax-only", "c14_dyn.cob"]);
    assert_eq!(
        rc_02, EXIT_INPUT_ERROR,
        "`-std=cobol2002` must reject `OCCURS DYNAMIC`"
    );

    let bad_cap_mut = "       >>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
PROGRAM-ID. BADCAP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 G1.
   05 E1 PIC X(2) OCCURS DYNAMIC CAPACITY IN C1.
PROCEDURE DIVISION.
    MOVE 4 TO C1.
    STOP RUN.
";
    std::fs::write(dir.join("c14_badcap.cob"), bad_cap_mut)?;
    let (rc_mut, _, _) = run_drv(dir, &["-std=cobol2014", "-fsyntax-only", "c14_badcap.cob"]);
    assert_eq!(
        rc_mut, EXIT_INPUT_ERROR,
        "direct MOVE to OCCURS DYNAMIC CAPACITY item must be rejected"
    );
    Ok(())
}

/// Verifies ISO-2014 OO method overloading, `OPTIONS. ARITHMETIC IS STANDARD-DECIMAL`, and `FLOAT-DECIMAL-34` `BY VALUE`.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem I/O failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol2014_oo_overloading_and_standard_decimal(dir: &Path) -> Result<()> {
    let ovl_src = "       >>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
CLASS-ID. FORMATTER.
OBJECT.
PROCEDURE DIVISION.
IDENTIFICATION DIVISION.
METHOD-ID. FMT.
DATA DIVISION.
LINKAGE SECTION.
01 P-NUM PIC 9(4).
01 R-OUT PIC X(6).
PROCEDURE DIVISION USING P-NUM RETURNING R-OUT.
    MOVE \"N:\" TO R-OUT(1:2).
    MOVE P-NUM TO R-OUT(3:4).
END METHOD FMT.
IDENTIFICATION DIVISION.
METHOD-ID. FMT.
DATA DIVISION.
LINKAGE SECTION.
01 P-STR PIC X(4).
01 R-OUT PIC X(6).
PROCEDURE DIVISION USING P-STR RETURNING R-OUT.
    MOVE \"S:\" TO R-OUT(1:2).
    MOVE P-STR TO R-OUT(3:4).
END METHOD FMT.
END OBJECT.
END CLASS FORMATTER.

IDENTIFICATION DIVISION.
PROGRAM-ID. C14OVL.
OPTIONS.
    ARITHMETIC IS STANDARD-DECIMAL.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS FORMATTER.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 F-REF USAGE OBJECT REFERENCE FORMATTER.
01 N-ARG PIC 9(4) VALUE 42.
01 S-ARG PIC X(4) VALUE \"ABCD\".
01 R1    PIC X(6).
01 R2    PIC X(6).
01 D34   USAGE FLOAT-DECIMAL-34 VALUE 1000.
01 D-OUT PIC 9(4) VALUE 0.
01 DEC-R PIC 9V9(6) VALUE 0.
PROCEDURE DIVISION.
    INVOKE FORMATTER \"NEW\" RETURNING F-REF.
    INVOKE F-REF \"FMT\" USING BY CONTENT N-ARG RETURNING R1.
    MOVE F-REF::FMT(S-ARG) TO R2.
    CALL \"DEC34SUB\" USING BY VALUE D34 BY REFERENCE D-OUT.
    COMPUTE DEC-R ROUNDED = (1 / 3) * 3.
    DISPLAY R1 \"|\" R2 \"|\" D-OUT \"|\" DEC-R.
    STOP RUN.
END PROGRAM C14OVL.

IDENTIFICATION DIVISION.
PROGRAM-ID. DEC34SUB.
DATA DIVISION.
LINKAGE SECTION.
01 IN-D34 USAGE FLOAT-DECIMAL-34.
01 OUT-FIX PIC 9(4).
PROCEDURE DIVISION USING BY VALUE IN-D34 BY REFERENCE OUT-FIX.
    COMPUTE OUT-FIX = IN-D34 + 25.
    GOBACK.
END PROGRAM DEC34SUB.
";
    std::fs::write(dir.join("c14_ovl.cob"), ovl_src)?;
    let (rc, out, err) = run_drv(dir, &["-std=cobol2014", "-x", "-j", "c14_ovl.cob"]);
    assert_eq!(
        rc, 0,
        "COBOL-2014 OO overloading / STANDARD-DECIMAL failed: {err}"
    );
    assert_eq!(out.trim(), "N:0042|S:ABCD|1025|1.000000");

    let (rc_02, _, _) = run_drv(dir, &["-std=cobol2002", "-fsyntax-only", "c14_ovl.cob"]);
    assert_eq!(
        rc_02, EXIT_INPUT_ERROR,
        "`-std=cobol2002` must reject OO method overloading and STANDARD-DECIMAL"
    );
    Ok(())
}

/// Verifies ISO-2014 `PROCEDURE DIVISION ... RAISING ...`, strongly-typed `USAGE FUNCTION-POINTER`, and `IS [NOT] SPECIFIED`.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem I/O failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol2014_raising_fn_ptr_and_is_specified(dir: &Path) -> Result<()> {
    let src = "       >>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
FUNCTION-ID. CALC-FN.
DATA DIVISION.
LINKAGE SECTION.
01 A1 PIC 9(4).
01 A2 PIC 9(4).
01 RV PIC 9(4).
PROCEDURE DIVISION USING A1 OPTIONAL A2 RETURNING RV.
    IF A2 IS SPECIFIED
       COMPUTE RV = (A1 * 2) + A2
    ELSE
       IF A2 IS NOT SPECIFIED
          COMPUTE RV = A1 * 2
       END-IF
    END-IF.
    GOBACK.
END FUNCTION CALC-FN.

IDENTIFICATION DIVISION.
PROGRAM-ID. C14MAIN.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    FUNCTION CALC-FN.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 FP USAGE FUNCTION-POINTER TO CALC-FN.
01 R1 PIC 9(4) VALUE 0.
01 R2 PIC 9(4) VALUE 0.
01 V1 PIC 9(4) VALUE 21.
01 V2 PIC 9(4) VALUE 8.
01 TAG1 PIC X(2) VALUE \"NO\".
01 TAG2 PIC X(2) VALUE \"NO\".
PROCEDURE DIVISION.
DECLARATIVES.
D-USER SECTION.
    USE AFTER EXCEPTION EC-USER.
P-USER.
    MOVE \"OK\" TO TAG1.
    RESUME AT NEXT STATEMENT.
D-UNSPEC SECTION.
    USE AFTER EXCEPTION EC-RAISING-NOT-SPECIFIED.
P-UNSPEC.
    MOVE \"NS\" TO TAG2.
    RESUME AT NEXT STATEMENT.
END DECLARATIVES.
MAIN-SEC SECTION.
MAIN-PARA.
    >>TURN EC-ALL CHECKING ON
    SET FP TO FUNCTION CALC-FN.
    MOVE FUNCTION FP(V1, OMITTED) TO R1.
    MOVE FUNCTION FP(V1, V2) TO R2.
    CALL \"SUB-OK\".
    CALL \"SUB-UNLISTED\".
    DISPLAY R1 \"|\" R2 \"|\" TAG1 \"|\" TAG2.
    STOP RUN.
END PROGRAM C14MAIN.

IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-OK.
PROCEDURE DIVISION RAISING EC-USER.
    RAISE EC-USER.
    GOBACK.
END PROGRAM SUB-OK.

IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-UNLISTED.
PROCEDURE DIVISION RAISING EC-BOUND-SUBSCRIPT.
    RAISE EC-USER.
    GOBACK.
END PROGRAM SUB-UNLISTED.
";
    std::fs::write(dir.join("c14_fp_raise.cob"), src)?;
    let (rc, out, err) = run_drv(dir, &["-std=cobol2014", "-x", "-j", "c14_fp_raise.cob"]);
    assert_eq!(
        rc, 0,
        "COBOL-2014 RAISING / FUNCTION-POINTER / SPECIFIED failed: {err}"
    );
    assert_eq!(out.trim(), "0042|0050|OK|NS");

    let (rc_02, _, _) = run_drv(
        dir,
        &["-std=cobol2002", "-fsyntax-only", "c14_fp_raise.cob"],
    );
    assert_eq!(
        rc_02, EXIT_INPUT_ERROR,
        "`-std=cobol2002` must reject FUNCTION-POINTER, RAISING, and IS SPECIFIED"
    );
    verify_cobol2014_fn_ptr_negative_rejections(dir)
}

/// Verifies that incompatible `USAGE FUNCTION-POINTER` prototype bindings are rejected under `-std=cobol2014`.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem I/O failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol2014_fn_ptr_negative_rejections(dir: &Path) -> Result<()> {
    let bad_proto = "       >>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
FUNCTION-ID. F1.
DATA DIVISION.
LINKAGE SECTION.
01 A PIC 9(4).
01 R PIC 9(4).
PROCEDURE DIVISION USING A RETURNING R.
    MOVE A TO R.
END FUNCTION F1.
IDENTIFICATION DIVISION.
FUNCTION-ID. F2.
DATA DIVISION.
LINKAGE SECTION.
01 A PIC 9(4).
01 B PIC 9(4).
01 R PIC 9(4).
PROCEDURE DIVISION USING A B RETURNING R.
    MOVE A TO R.
END FUNCTION F2.
IDENTIFICATION DIVISION.
PROGRAM-ID. BADFP.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    FUNCTION F1 FUNCTION F2.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 FP USAGE FUNCTION-POINTER TO F1.
PROCEDURE DIVISION.
    SET FP TO FUNCTION F2.
    STOP RUN.
";
    std::fs::write(dir.join("c14_badfp.cob"), bad_proto)?;
    let (rc_fp, _, _) = run_drv(dir, &["-std=cobol2014", "-fsyntax-only", "c14_badfp.cob"]);
    assert_eq!(
        rc_fp, EXIT_INPUT_ERROR,
        "incompatible FUNCTION-POINTER prototype binding must be rejected"
    );
    Ok(())
}

/// Verifies `COBOL-2023` (`ISO/IEC 1989:2023`) `XOR`, `PIC U(n)`, `APPLY COMMIT`, MCS `SEND`/`RECEIVE`, and `ASYNC`/`WAIT`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobol2023_positive_and_negative_conformance_suite() -> Result<()> {
    let dir = make_std_dir()?;
    verify_cobol2023_xor_and_utf8_semantics(&dir)?;
    verify_cobol2023_apply_commit_transaction_scoping(&dir)?;
    verify_cobol2023_mcs_send_receive_e2e(&dir)?;
    verify_cobol2023_async_execution_e2e(&dir)?;
    verify_cobol2023_era_boundary_rejections(&dir)?;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Verifies ISO-2023 logical `XOR` (`AND > XOR > OR` + abbreviated relations) and `PIC U(n)` vs `UTF-8 BYTE-LENGTH`.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem I/O failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol2023_xor_and_utf8_semantics(dir: &Path) -> Result<()> {
    let src = "       >>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
PROGRAM-ID. C23UTFXOR.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 A        PIC 9 VALUE 1.
01 B        PIC 9 VALUE 2.
01 X-RES    PIC X(4) VALUE \"----\".
01 U-CHARS  PIC U(5).
01 U-BYTES  USAGE UTF-8 BYTE-LENGTH IS 8.
01 CH-LEN   PIC 99 VALUE 0.
01 BY-LEN   PIC 99 VALUE 0.
01 FB-LEN   PIC 99 VALUE 0.
01 DYN-OFF  PIC 99 VALUE 6.
01 EC-TAG   PIC X(20) VALUE SPACES.
01 SLICE-OUT PIC U(2).
PROCEDURE DIVISION.
DECLARATIVES.
D-REF SECTION.
    USE AFTER EXCEPTION EC-BOUND-REF-MOD.
P-REF.
    MOVE FUNCTION EXCEPTION-STATUS TO EC-TAG.
    RESUME AT NEXT STATEMENT.
END DECLARATIVES.
MAIN-SEC SECTION.
MAIN-PARA.
    >>TURN EC-BOUND-REF-MOD CHECKING ON
    IF (A = 1 XOR B = 9) MOVE \"T\" TO X-RES(1:1) END-IF.
    IF NOT (A = 1 XOR B = 2) MOVE \"F\" TO X-RES(2:1) END-IF.
    IF (A = 1 OR A = 1 XOR B = 2 AND B = 2) MOVE \"P\" TO X-RES(3:1) END-IF.
    IF A = 1 XOR 2 MOVE \"A\" TO X-RES(4:1) END-IF.
    MOVE \"A\u{00e9}\u{20ac}\u{1f600}B\" TO U-CHARS.
    MOVE \"UTF8BYTE\" TO U-BYTES.
    MOVE FUNCTION LENGTH(U-CHARS) TO CH-LEN.
    MOVE FUNCTION BYTE-LENGTH(U-CHARS) TO BY-LEN.
    MOVE FUNCTION BYTE-LENGTH(U-BYTES) TO FB-LEN.
    MOVE U-CHARS(2:2) TO SLICE-OUT.
    MOVE U-CHARS(DYN-OFF:1) TO U-BYTES(1:1).
    DISPLAY X-RES \"|\" CH-LEN \"|\" BY-LEN \"|\" FB-LEN \"|\" U-CHARS \"|\" SLICE-OUT \"|\" FUNCTION TRIM(EC-TAG).
    STOP RUN.
";
    std::fs::write(dir.join("c23_utf_xor.cob"), src)?;
    let (rc, out, err) = run_drv(dir, &["-std=cobol2023", "-x", "-j", "c23_utf_xor.cob"]);
    assert_eq!(rc, 0, "COBOL-2023 XOR + PIC U(n) E2E failed: {err}");
    assert_eq!(
        out.trim(),
        "TFPA|05|20|08|A\u{00e9}\u{20ac}\u{1f600}B|\u{00e9}\u{20ac}|EC-BOUND-REF-MOD"
    );
    Ok(())
}

/// Verifies ISO-2023 `I-O-CONTROL. APPLY COMMIT ON ...` scoping `COMMIT` and `ROLLBACK` strictly to enrolled items.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem I/O failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol2023_apply_commit_transaction_scoping(dir: &Path) -> Result<()> {
    let src = "       >>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
PROGRAM-ID. C23TX.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-ENR ASSIGN TO \"tx_enr.dat\"
        ORGANIZATION IS SEQUENTIAL
        FILE STATUS IS ST-ENR.
    SELECT F-OTH ASSIGN TO \"tx_oth.dat\"
        ORGANIZATION IS SEQUENTIAL
        FILE STATUS IS ST-OTH.
I-O-CONTROL.
    APPLY COMMIT ON F-ENR WS-ENROLLED.
DATA DIVISION.
FILE SECTION.
FD F-ENR.
01 R-ENR PIC X(4).
FD F-OTH.
01 R-OTH PIC X(4).
WORKING-STORAGE SECTION.
01 ST-ENR      PIC XX VALUE SPACES.
01 ST-OTH      PIC XX VALUE SPACES.
01 WS-ENROLLED PIC 9(4) VALUE 100.
01 WS-OTHER    PIC 9(4) VALUE 100.
01 CNT-ENR     PIC 9 VALUE 0.
01 CNT-OTH     PIC 9 VALUE 0.
01 EOF-FLAG    PIC 9 VALUE 0.
PROCEDURE DIVISION.
    OPEN OUTPUT F-ENR F-OTH.
    MOVE \"CMT1\" TO R-ENR R-OTH.
    WRITE R-ENR.
    WRITE R-OTH.
    MOVE 250 TO WS-ENROLLED WS-OTHER.
    COMMIT.
    MOVE \"RBK2\" TO R-ENR R-OTH.
    WRITE R-ENR.
    WRITE R-OTH.
    MOVE 999 TO WS-ENROLLED WS-OTHER.
    ROLLBACK.
    CLOSE F-ENR F-OTH.
    OPEN INPUT F-ENR F-OTH.
    MOVE 0 TO EOF-FLAG.
    PERFORM UNTIL EOF-FLAG = 1
        READ F-ENR AT END MOVE 1 TO EOF-FLAG NOT AT END ADD 1 TO CNT-ENR END-READ
    END-PERFORM.
    MOVE 0 TO EOF-FLAG.
    PERFORM UNTIL EOF-FLAG = 1
        READ F-OTH AT END MOVE 1 TO EOF-FLAG NOT AT END ADD 1 TO CNT-OTH END-READ
    END-PERFORM.
    CLOSE F-ENR F-OTH.
    DISPLAY WS-ENROLLED \"|\" WS-OTHER \"|\" CNT-ENR \"|\" CNT-OTH \"|\" ST-ENR.
    STOP RUN.
";
    std::fs::write(dir.join("c23_tx.cob"), src)?;
    let (rc, out, err) = run_drv(dir, &["-std=cobol2023", "-x", "-j", "c23_tx.cob"]);
    assert_eq!(rc, 0, "COBOL-2023 APPLY COMMIT E2E failed: {err}");
    assert_eq!(out.trim(), "0250|0999|1|2|00");
    Ok(())
}

/// Verifies ISO-2023 Message Control System (`SEND`, `RECEIVE`, `CONVERSATION`, `MCS-STATUS`, and `EC-MCS-*`).
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem I/O failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol2023_mcs_send_receive_e2e(dir: &Path) -> Result<()> {
    let src = "       >>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
PROGRAM-ID. C23MCS.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 S-CONV    PIC 9(8) COMP-5 VALUE 0.
01 R-CONV    PIC 9(8) COMP-5 VALUE 0.
01 SHORT-BUF PIC X(5) VALUE SPACES.
01 FULL-BUF  PIC X(8) VALUE SPACES.
01 ST-1      PIC XX VALUE SPACES.
01 ST-SHORT  PIC XX VALUE SPACES.
01 EC-SHORT  PIC X(26) VALUE SPACES.
01 ST-EMPTY  PIC XX VALUE SPACES.
01 ST-END    PIC XX VALUE SPACES.
01 ST-CLOSED PIC XX VALUE SPACES.
01 EC-CLOSED PIC X(26) VALUE SPACES.
PROCEDURE DIVISION.
    >>TURN EC-ALL CHECKING ON
    SEND TO \"ORDERS\" FROM \"HELLO-2023\" CONVERSATION IN S-CONV KEEPING.
    MOVE MCS-STATUS TO ST-1.
    RECEIVE FROM \"ORDERS\" INTO SHORT-BUF CONVERSATION IN R-CONV KEEPING
        ON EXCEPTION
            MOVE MCS-STATUS TO ST-SHORT
            MOVE FUNCTION EXCEPTION-STATUS TO EC-SHORT
    END-RECEIVE.
    RECEIVE FROM \"EMPTY-Q\" INTO FULL-BUF WITH NO WAIT.
    MOVE MCS-STATUS TO ST-EMPTY.
    SEND FROM \"DONE\" CONVERSATION IN S-CONV ENDING.
    RECEIVE INTO FULL-BUF CONVERSATION IN R-CONV KEEPING.
    MOVE MCS-STATUS TO ST-END.
    RECEIVE INTO FULL-BUF CONVERSATION IN R-CONV
        ON EXCEPTION
            MOVE MCS-STATUS TO ST-CLOSED
            MOVE FUNCTION EXCEPTION-STATUS TO EC-CLOSED
    END-RECEIVE.
    DISPLAY ST-1 \"|\" SHORT-BUF \"|\" ST-SHORT \"|\" FUNCTION TRIM(EC-SHORT)
        \"|\" ST-EMPTY \"|\" FUNCTION TRIM(FULL-BUF) \"|\" ST-END
        \"|\" ST-CLOSED \"|\" FUNCTION TRIM(EC-CLOSED).
    STOP RUN.
";
    std::fs::write(dir.join("c23_mcs.cob"), src)?;
    let (rc, out, err) = run_drv(dir, &["-std=cobol2023", "-x", "-j", "c23_mcs.cob"]);
    assert_eq!(rc, 0, "COBOL-2023 MCS SEND/RECEIVE E2E failed: {err}");
    assert_eq!(
        out.trim(),
        "00|HELLO|04|EC-MCS-MESSAGE-LENGTH|10|DONE|00|24|EC-MCS-NO-CONVERSATION"
    );
    Ok(())
}

/// Verifies ISO-2023 Asynchronous Execution (`USAGE ASYNC-HANDLE`, `CALL ... ASYNC`, `PERFORM ... ASYNC`, `WAIT FOR`).
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem I/O failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol2023_async_execution_e2e(dir: &Path) -> Result<()> {
    let src = "       >>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
PROGRAM-ID. C23ASYNC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 H-CALL   USAGE ASYNC-HANDLE.
01 H-PERF   USAGE ASYNC-HANDLE.
01 H-UNINIT USAGE ASYNC-HANDLE.
01 SHARED-A PIC 9(4) VALUE 10.
01 VAL-IN   PIC 9(4) VALUE 32.
01 PERF-OUT PIC 9(4) VALUE 0.
01 DONE-CNT PIC 99 VALUE 0.
01 EC-REWT  PIC X(26) VALUE SPACES.
01 EC-BADH  PIC X(26) VALUE SPACES.
PROCEDURE DIVISION.
MAIN-PARA.
    >>TURN EC-ALL CHECKING ON
    CALL \"ASYNCWRK\" USING BY REFERENCE SHARED-A BY VALUE VAL-IN ASYNC IN H-CALL.
    MOVE 99 TO VAL-IN.
    PERFORM WORK-PARA ASYNC IN H-PERF.
    WAIT FOR H-CALL H-PERF COUNT IN DONE-CNT.
    WAIT FOR H-CALL
        ON EXCEPTION MOVE FUNCTION EXCEPTION-STATUS TO EC-REWT
    END-WAIT.
    WAIT FOR H-UNINIT
        ON EXCEPTION MOVE FUNCTION EXCEPTION-STATUS TO EC-BADH
    END-WAIT.
    DISPLAY SHARED-A \"|\" PERF-OUT \"|\" DONE-CNT \"|\" FUNCTION TRIM(EC-REWT) \"|\" FUNCTION TRIM(EC-BADH).
    STOP RUN.
WORK-PARA.
    MOVE 777 TO PERF-OUT.
END PROGRAM C23ASYNC.

IDENTIFICATION DIVISION.
PROGRAM-ID. ASYNCWRK.
DATA DIVISION.
LINKAGE SECTION.
01 L-OUT PIC 9(4).
01 L-VAL PIC 9(4).
PROCEDURE DIVISION USING BY REFERENCE L-OUT BY VALUE L-VAL.
    COMPUTE L-OUT = L-OUT + L-VAL.
    GOBACK.
END PROGRAM ASYNCWRK.
";
    std::fs::write(dir.join("c23_async.cob"), src)?;
    let (rc, out, err) = run_drv(dir, &["-std=cobol2023", "-x", "-j", "c23_async.cob"]);
    assert_eq!(rc, 0, "COBOL-2023 ASYNC/WAIT E2E failed: {err}");
    assert_eq!(
        out.trim(),
        "0042|0777|02|EC-ASYNC-COMPLETED|EC-ASYNC-INVALID-HANDLE"
    );
    Ok(())
}

/// Verifies that `-std=cobol2014` rejects ISO-2023 features and `-std=cobol2023` rejects legacy `CD` `SEND` and bad `PIC U` refmod.
///
/// # Arguments
///
/// * `dir` - Sandbox working directory.
///
/// # Errors
///
/// Returns `CoblangError` on filesystem I/O failure.
///
/// # Panics
///
/// Panics if any assertion fails.
fn verify_cobol2023_era_boundary_rejections(dir: &Path) -> Result<()> {
    for c23_file in ["c23_utf_xor.cob", "c23_mcs.cob", "c23_async.cob"] {
        let (rc_14, _, _) = run_drv(dir, &["-std=cobol2014", "-fsyntax-only", c23_file]);
        assert_eq!(
            rc_14, EXIT_INPUT_ERROR,
            "`-std=cobol2014` must reject COBOL-2023 program `{c23_file}`"
        );
    }
    let bad_c23_cases = [
        (
            "c23_legacy_cd_send.cob",
            "-std=cobol2023",
            "01 MY-CD PIC X(4).\nPROCEDURE DIVISION.\n    SEND MY-CD FROM \"AB\".\n",
        ),
        (
            "c23_bad_utf8_refmod.cob",
            "-std=cobol2023",
            "01 U5 PIC U(5).\nPROCEDURE DIVISION.\n    DISPLAY U5(6:1).\n",
        ),
        (
            "c14_wait_reject.cob",
            "-std=cobol2014",
            "01 H1 PIC 9(8) COMP-5.\nPROCEDURE DIVISION.\n    WAIT FOR H1.\n",
        ),
    ];
    for (fname, std_flag, tail) in bad_c23_cases {
        let src = format!(
            "       >>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. BADC23.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n{tail}    STOP RUN.\n"
        );
        std::fs::write(dir.join(fname), src)?;
        let (rc, _, _) = run_drv(dir, &[std_flag, "-fsyntax-only", fname]);
        assert_eq!(rc, EXIT_INPUT_ERROR, "`{std_flag}` must reject `{fname}`");
    }
    Ok(())
}
