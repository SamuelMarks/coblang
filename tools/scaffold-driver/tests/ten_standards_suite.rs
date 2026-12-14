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
fn make_std_dir() -> Result<std::path::PathBuf> {
    let id = STD_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-10std-{}-{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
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
#[test]
fn pre_cobol74_standards_positive_and_boundary_matrix() -> Result<()> {
    let dir = make_std_dir()?;

    std::fs::write(
        dir.join("c60_ok.cob"),
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. C60OK.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       77 WS-X PIC X(4) VALUE \"A0B0\".\n       PROCEDURE DIVISION.\n       P-START.\n           EXAMINE WS-X REPLACING ALL \"0\" BY \"1\".\n           DISPLAY WS-X.\n           STOP RUN.\n",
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
    let (rc65_cp, _, _) = run_drv(&dir, &["-std=cobol65", "-fsyntax-only", "c68_ok.cob"]);
    assert_eq!(rc65_cp, EXIT_INPUT_ERROR);
    let (rc68, out68, err68) = run_drv(&dir, &["-std=cobol-68", "-x", "-j", "c68_ok.cob"]);
    assert_eq!(rc68, 0, "COBOL-68 COPY failed: {err68}");
    assert_eq!(out68.trim(), "OK68");

    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Verifies `COBOL-74`, `COBOL-85`, `COBOL-2002`, `COBOL-2014`, and `COBOL-2023` positive execution & era boundaries.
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
