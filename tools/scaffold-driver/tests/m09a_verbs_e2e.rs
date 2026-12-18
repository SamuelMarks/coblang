//! End-to-end matrix verification for `09A` Section 1: all 47+ COBOL statements across
//! Parse -> Sema/HIR -> `cobol` MLIR -> `llvm` MLIR -> Native Execution.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use coblang_common::{DriverFlavor, Result};
use coblang_rt as _;
use coblang_scaffold_driver::execute_compiler_driver;

/// Monotonic scratch directory counter.
static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(1);

/// Creates an isolated scratch directory under `std::env::temp_dir()`.
///
/// # Arguments
///
/// * `tag` - Disambiguating label for the temporary directory name.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
fn make_tmp_dir(tag: &str) -> Result<PathBuf> {
    let n = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("coblang_m09a_s1_{tag}_{}_{n}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Resolves the directory containing `libcoblang_rt` for native linking and execution.
fn find_rt_lib_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| coblang_codegen::locate_runtime_lib_dir(None, Some(&exe), &[]).ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Compiles `src` into a native executable inside `dir` and returns the binary path.
///
/// # Arguments
///
/// * `dir` - Isolated scratch directory.
/// * `src` - COBOL source text.
/// * `extra_flags` - Optional additional CLI compiler flags.
///
/// # Errors
///
/// Returns `CoblangError` if `write` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn compile_in_dir(dir: &Path, src: &str, extra_flags: &[&str]) -> Result<PathBuf> {
    let cob_path = dir.join("prog.cob");
    let bin_path = dir.join("prog.bin");
    fs::write(&cob_path, src)?;

    let rt_dir = find_rt_lib_dir();
    let mut args = vec![
        String::from("-x"),
        String::from("-free"),
        cob_path.display().to_string(),
        String::from("-o"),
        bin_path.display().to_string(),
        format!("-L{}", rt_dir.display()),
    ];
    for &fl in extra_flags {
        args.push(String::from(fl));
    }

    let mut out_buf = Vec::new();
    let mut err_buf = Vec::new();
    let rc = execute_compiler_driver(
        DriverFlavor::Coblang,
        &args,
        &[],
        dir,
        &mut out_buf,
        &mut err_buf,
    );
    assert_eq!(
        rc,
        0,
        "compilation failed in `{}`:
{}",
        dir.display(),
        String::from_utf8_lossy(&err_buf)
    );
    Ok(bin_path)
}

/// Compiles and runs `src` with optional `stdin_bytes`, `cli_args`, and `envs`, returning `(exit_code, stdout, stderr)`.
///
/// # Arguments
///
/// * `tag` - Disambiguating scratch directory label.
/// * `src` - COBOL source text.
/// * `extra_flags` - Optional additional CLI compiler flags.
/// * `stdin_bytes` - Bytes piped to child stdin.
/// * `cli_args` - Runtime command-line arguments passed to the binary.
/// * `envs` - Runtime `(key, value)` environment pairs.
///
/// # Errors
///
/// Returns `Err(String, String))` when validation, decoding, or execution fails.
fn run_cobol_full(
    tag: &str,
    src: &str,
    extra_flags: &[&str],
    stdin_bytes: &[u8],
    cli_args: &[&str],
    envs: &[(&str, &str)],
) -> Result<(i32, String, String)> {
    let dir = make_tmp_dir(tag)?;
    let bin_path = compile_in_dir(&dir, src, extra_flags)?;
    let rt_dir = find_rt_lib_dir();

    let mut cmd = Command::new(&bin_path);
    cmd.current_dir(&dir)
        .args(cli_args)
        .env("DYLD_LIBRARY_PATH", &rt_dir)
        .env("LD_LIBRARY_PATH", &rt_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        let path_val = match std::env::var("PATH") {
            Ok(p) => format!("{};{p}", rt_dir.display()),
            Err(_) => rt_dir.display().to_string(),
        };
        cmd.env("PATH", path_val);
    }
    for &(k, v) in envs {
        cmd.env(k, v);
    }

    let mut child = cmd.spawn()?;
    if !stdin_bytes.is_empty()
        && let Some(mut sin) = child.stdin.take()
    {
        sin.write_all(stdin_bytes)?;
    }
    let out = child.wait_with_output()?;
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let _ignored = fs::remove_dir_all(&dir);
    Ok((code, stdout, stderr))
}

/// Verifies `ADD` (`TO`, `GIVING`, `CORRESPONDING`, `ROUNDED`, `SIZE ERROR`),
///
/// `SUBTRACT` (`FROM`, `GIVING`, `CORRESPONDING`, `ROUNDED`, `SIZE ERROR`),
/// `MULTIPLY` (`BY`, `GIVING`, `ROUNDED`, `SIZE ERROR`),
/// `DIVIDE` (`INTO`, `BY`, `GIVING`, `REMAINDER`, `ROUNDED`, `SIZE ERROR`),
/// and `COMPUTE` (`ROUNDED MODE`, `SIZE ERROR`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn verbs_add_subtract_multiply_divide_and_compute_e2e() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. ARITHVERBS.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 GRP-A.
   05 F-X PIC 9(3) VALUE 10.
   05 F-Y PIC 9(3) VALUE 20.
01 GRP-B.
   05 F-X PIC 9(3) VALUE 5.
   05 F-Y PIC 9(3) VALUE 8.
01 WS-ADD   PIC 9(2) VALUE 90.
01 WS-GIV   PIC 9(3) VALUE 0.
01 WS-RND   PIC 9(2)V9 VALUE 0.
01 WS-QUO   PIC 9(2) VALUE 0.
01 WS-REM   PIC 9(2) VALUE 0.
01 WS-DIV-I PIC 9(2) VALUE 20.
01 WS-CMP   PIC 9(2) VALUE 0.
01 WS-SZ    PIC 9(2) VALUE 0.
PROCEDURE DIVISION.
    ADD 5 TO WS-ADD.
    ADD 100 23 GIVING WS-GIV.
    ADD CORRESPONDING GRP-B TO GRP-A.
    ADD 1.26 TO WS-RND ROUNDED.
    ADD 10 TO WS-ADD ON SIZE ERROR ADD 1 TO WS-SZ END-ADD.

    SUBTRACT 3 FROM F-X OF GRP-A.
    SUBTRACT 50 FROM WS-GIV GIVING WS-QUO.
    SUBTRACT CORRESPONDING GRP-B FROM GRP-A.
    SUBTRACT 0.05 FROM WS-RND ROUNDED.
    SUBTRACT 200 FROM WS-ADD ON SIZE ERROR ADD 1 TO WS-SZ END-SUBTRACT.

    MULTIPLY 2 BY F-X OF GRP-A.
    MULTIPLY 3.35 BY 2 GIVING WS-RND ROUNDED.
    MULTIPLY 99 BY WS-ADD ON SIZE ERROR ADD 1 TO WS-SZ END-MULTIPLY.

    DIVIDE 4 INTO WS-DIV-I.
    DIVIDE 17 BY 5 GIVING WS-QUO REMAINDER WS-REM.
    DIVIDE 10 BY 3 GIVING WS-RND ROUNDED.
    DIVIDE 10 BY 0 GIVING WS-QUO ON SIZE ERROR ADD 1 TO WS-SZ END-DIVIDE.

    COMPUTE WS-CMP ROUNDED MODE IS NEAREST-EVEN = 2.5 + 2.0.
    COMPUTE WS-CMP = 99 + 5 ON SIZE ERROR ADD 1 TO WS-SZ END-COMPUTE.

    DISPLAY F-X OF GRP-A "|" F-Y OF GRP-A "|" WS-ADD "|" WS-DIV-I "|" WS-QUO "|" WS-REM "|" WS-RND "|" WS-CMP "|" WS-SZ.
    STOP RUN.
"#;
    let (rc, stdout, stderr) = run_cobol_full("arith_verbs", src, &[], &[], &[], &[])?;
    assert_eq!(rc, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "014|020|95|05|03|02|03.3|04|05");
    Ok(())
}

/// Verifies `MOVE` (elementary, group, `CORRESPONDING`, de-editing),
///
/// `INITIALIZE` (`WITH FILLER`, `REPLACING`, `TO VALUE`, `DEFAULT`),
/// `INSPECT` (`TALLYING`, `REPLACING`, `CONVERTING`), `TRANSFORM`,
/// `STRING` (`DELIMITED BY`, `WITH POINTER`, `OVERFLOW`),
/// and `UNSTRING` (`DELIMITED BY`, `DELIMITER IN`, `COUNT IN`, `POINTER`, `TALLYING`, `OVERFLOW`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn verbs_move_initialize_inspect_transform_string_and_unstring_e2e() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. STRVERBS.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 SRC-GRP.
   05 K-ID  PIC 9(3) VALUE 42.
   05 K-TAG PIC X(3) VALUE "SRC".
01 DST-GRP.
   05 FILLER PIC X(2) VALUE "XX".
   05 K-ID   PIC 9(3) VALUE 999.
   05 K-TAG  PIC X(3) VALUE "OLD".
01 WS-ED    PIC $999.99.
01 WS-DEED  PIC 9(3)V99 VALUE 0.
01 WS-INSP  PIC X(8) VALUE "aabbccaa".
01 WS-TALLY PIC 9(2) VALUE 0.
01 WS-STR   PIC X(7) VALUE SPACES.
01 WS-SPTR  PIC 9(2) VALUE 1.
01 WS-SOVF  PIC X(3) VALUE "NO ".
01 WS-UIN   PIC X(11) VALUE "ONE,TWO;END".
01 WS-U1    PIC X(4) VALUE SPACES.
01 WS-U2    PIC X(4) VALUE SPACES.
01 WS-DL1   PIC X(1) VALUE SPACE.
01 WS-CT1   PIC 9(2) VALUE 0.
01 WS-UPTR  PIC 9(2) VALUE 1.
01 WS-UTAL  PIC 9(2) VALUE 0.
01 WS-UOVF  PIC X(3) VALUE "NO ".
PROCEDURE DIVISION.
    INITIALIZE DST-GRP WITH FILLER ALL TO VALUE THEN TO DEFAULT.
    INITIALIZE DST-GRP REPLACING ALPHANUMERIC DATA BY "ZZZ" NUMERIC DATA BY 111.
    MOVE CORRESPONDING SRC-GRP TO DST-GRP.
    MOVE 123.45 TO WS-ED.
    MOVE WS-ED TO WS-DEED.

    INSPECT WS-INSP TALLYING WS-TALLY FOR ALL "a".
    INSPECT WS-INSP REPLACING FIRST "bb" BY "XX".
    INSPECT WS-INSP CONVERTING "ac" TO "AC".
    TRANSFORM WS-INSP FROM "AC" TO "13".

    STRING "HI-" DELIMITED BY SIZE
           "WORLD!" DELIMITED BY "!"
           INTO WS-STR WITH POINTER WS-SPTR
           ON OVERFLOW MOVE "OVF" TO WS-SOVF
    END-STRING.

    UNSTRING WS-UIN DELIMITED BY "," OR ";"
        INTO WS-U1 DELIMITER IN WS-DL1 COUNT IN WS-CT1
             WS-U2
        WITH POINTER WS-UPTR
        TALLYING IN WS-UTAL
        ON OVERFLOW MOVE "UOV" TO WS-UOVF
    END-UNSTRING.

    DISPLAY K-ID OF DST-GRP "|" K-TAG OF DST-GRP "|" WS-DEED "|" WS-TALLY "|" WS-INSP "|" WS-STR "|" WS-SOVF "|" WS-U1 "|" WS-DL1 "|" WS-CT1 "|" WS-U2 "|" WS-UTAL "|" WS-UOVF.
    STOP RUN.
"#;
    let (rc, stdout, stderr) = run_cobol_full("str_verbs", src, &[], &[], &[], &[])?;
    assert_eq!(rc, 0, "stderr: {stderr}");
    assert_eq!(
        stdout.trim(),
        "042|SRC|123.45|04|11XX3311|HI-WORL|OVF|ONE |,|03|TWO |02|UOV"
    );
    Ok(())
}

/// Verifies `IF` (`THEN`/`ELSE`/`END-IF`), `NEXT SENTENCE`, `EVALUATE` (`ALSO`, `THRU`, `WHEN OTHER`),
///
/// `PERFORM` (inline, `THRU`, `TIMES`, `UNTIL`, `VARYING ... AFTER`), `GO TO` (unconditional, `DEPENDING ON`, altered),
/// `ALTER` (`PROCEED TO`), and `SEARCH` (serial `SEARCH` & binary `SEARCH ALL`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn verbs_if_next_sentence_evaluate_perform_goto_alter_and_search_e2e() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. FLOWVERBS.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-X      PIC 9(2) VALUE 15.
01 WS-Y      PIC X(1) VALUE "B".
01 WS-TAG    PIC X(4) VALUE SPACES.
01 WS-I      PIC 9(2) VALUE 0.
01 WS-J      PIC 9(2) VALUE 0.
01 WS-GRID   PIC 9(3) VALUE 0.
01 WS-DEP    PIC 9(1) VALUE 2.
01 WS-PATH   PIC X(6) VALUE SPACES.
01 WS-PPTR   PIC 9(2) VALUE 1.
01 WS-TBL-DATA VALUE "10AA20BB30CC".
   05 WS-ROW OCCURS 3 TIMES ASCENDING KEY IS WS-RK INDEXED BY R-IDX.
      10 WS-RK PIC 9(2).
      10 WS-RV PIC X(2).
01 WS-S1     PIC X(2) VALUE SPACES.
01 WS-S2     PIC X(2) VALUE SPACES.
PROCEDURE DIVISION.
MAIN-S SECTION.
P-START.
    IF WS-X > 10 THEN
        NEXT SENTENCE
    ELSE
        MOVE "BAD " TO WS-TAG
    END-IF.
    MOVE "BAD2" TO WS-TAG.
    EVALUATE WS-X ALSO WS-Y
        WHEN 10 THRU 20 ALSO "B"
            MOVE "EVAL" TO WS-TAG
        WHEN OTHER
            MOVE "OTHR" TO WS-TAG
    END-EVALUATE.

    PERFORM P-STEP1 THRU P-STEP2 2 TIMES.
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 2
            AFTER WS-J FROM 1 BY 1 UNTIL WS-J > 3
        ADD 1 TO WS-GRID
    END-PERFORM.

    SET R-IDX TO 1.
    SEARCH WS-ROW
        AT END MOVE "NO" TO WS-S1
        WHEN WS-RK(R-IDX) = 20
            MOVE WS-RV(R-IDX) TO WS-S1
    END-SEARCH.

    SEARCH ALL WS-ROW
        AT END MOVE "NO" TO WS-S2
        WHEN WS-RK(R-IDX) = 30
            MOVE WS-RV(R-IDX) TO WS-S2
    END-SEARCH.

    ALTER P-ALT-GATE TO PROCEED TO P-ALT-TARGET.
    GO TO P-DEP1 P-DEP2 DEPENDING ON WS-DEP.
P-DEP1.
    STRING "1" DELIMITED BY SIZE INTO WS-PATH WITH POINTER WS-PPTR.
    GO TO P-ALT-GATE.
P-DEP2.
    STRING "2" DELIMITED BY SIZE INTO WS-PATH WITH POINTER WS-PPTR.
    GO TO P-ALT-GATE.
P-ALT-GATE.
    GO TO P-WRONG.
P-WRONG.
    STRING "W" DELIMITED BY SIZE INTO WS-PATH WITH POINTER WS-PPTR.
    GO TO P-FINISH.
P-ALT-TARGET.
    STRING "A" DELIMITED BY SIZE INTO WS-PATH WITH POINTER WS-PPTR.
P-FINISH.
    DISPLAY WS-TAG "|" WS-GRID "|" WS-S1 "|" WS-S2 "|" FUNCTION TRIM(WS-PATH).
    STOP RUN.

P-STEP1.
    ADD 10 TO WS-GRID.
P-STEP2.
    ADD 5 TO WS-GRID.
"#;
    let (rc, stdout, stderr) = run_cobol_full("flow_verbs", src, &[], &[], &[], &[])?;
    assert_eq!(rc, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "EVAL|036|BB|CC|2A");
    Ok(())
}

/// Verifies `ACCEPT` (console, date/day/time, args, env, screen) and `DISPLAY` (`UPON`, `WITH NO ADVANCING`, env, screen).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn verbs_accept_and_display_all_modes_e2e() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. ACCDISP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-LINE      PIC X(5) VALUE SPACES.
01 WS-DT        PIC 9(8) VALUE 0.
01 WS-DY        PIC 9(7) VALUE 0.
01 WS-DOW       PIC 9(1) VALUE 0.
01 WS-TM        PIC 9(8) VALUE 0.
01 WS-ARGC      PIC 9(2) VALUE 0.
01 WS-ARG1      PIC X(6) VALUE SPACES.
01 WS-CMD       PIC X(12) VALUE SPACES.
01 WS-ENV       PIC X(6) VALUE SPACES.
01 WS-SCR-FLD   PIC X(4) VALUE "INIT".
SCREEN SECTION.
01 SCR-FORM.
   05 LINE 1 COL 1 VALUE "LBL:".
   05 SCR-ITEM LINE 1 COL 6 PIC X(4) USING WS-SCR-FLD.
PROCEDURE DIVISION.
    ACCEPT WS-LINE.
    ACCEPT WS-DT FROM DATE YYYYMMDD.
    ACCEPT WS-DY FROM DAY YYYYDDD.
    ACCEPT WS-DOW FROM DAY-OF-WEEK.
    ACCEPT WS-TM FROM TIME.
    ACCEPT WS-ARGC FROM ARGUMENT-NUMBER.
    DISPLAY 1 UPON ARGUMENT-NUMBER.
    ACCEPT WS-ARG1 FROM ARGUMENT-VALUE.
    ACCEPT WS-CMD FROM COMMAND-LINE.
    DISPLAY "COBL_CUSTOM_KEY" UPON ENVIRONMENT-NAME.
    DISPLAY "ENVVAL" UPON ENVIRONMENT-VALUE.
    DISPLAY "COBL_CUSTOM_KEY" UPON ENVIRONMENT-NAME.
    ACCEPT WS-ENV FROM ENVIRONMENT-VALUE.
    DISPLAY SCR-FORM.
    ACCEPT SCR-FORM.
    DISPLAY "ERR-OK" UPON SYSERR.
    DISPLAY WS-LINE "|" WITH NO ADVANCING UPON SYSOUT.
    IF WS-DT > 20000000 AND WS-DY > 2000000 AND WS-DOW >= 1 AND WS-ARGC = 2
        DISPLAY WS-ARG1 "|" WS-ENV "|" WS-SCR-FLD
    END-IF.
    STOP RUN.
"#;
    let (rc, stdout, stderr) = run_cobol_full(
        "acc_disp",
        src,
        &[],
        b"HELLO
SCR!
",
        &["ALPHA1", "BETA2"],
        &[("TERM", "dumb")],
    )?;
    assert_eq!(rc, 0, "stderr: {stderr}");
    assert!(stderr.contains("ERR-OK"), "stderr was: {stderr}");
    assert!(
        stdout.contains("HELLO|ALPHA1|ENVVAL|"),
        "stdout was: {stdout}"
    );
    Ok(())
}

/// Verifies `ALLOCATE` (character count & `BASED`, `INITIALIZED`, `RETURNING`), `FREE`,
/// `CALL` (`BY REFERENCE`/`CONTENT`/`VALUE`/`OMITTED`/`RETURNING`/`EXCEPTION`), and `CANCEL`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn verbs_allocate_free_call_and_cancel_e2e() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. CALLPRG.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-PTR       USAGE POINTER VALUE NULL.
01 WS-BASED     PIC X(4) BASED.
01 WS-REF       PIC 9(3) VALUE 10.
01 WS-CNT       PIC 9(3) VALUE 20.
01 WS-VAL       PIC 9(4) COMP-5 VALUE 5.
01 WS-RET       PIC 9(4) COMP-5 VALUE 0.
01 WS-EXC       PIC X(3) VALUE "NO ".
PROCEDURE DIVISION.
    ALLOCATE 8 CHARACTERS INITIALIZED RETURNING WS-PTR.
    FREE WS-PTR.
    ALLOCATE WS-BASED INITIALIZED.
    MOVE "ABCD" TO WS-BASED.

    CALL "SUBPRG" USING BY REFERENCE WS-REF BY CONTENT WS-CNT BY VALUE WS-VAL OMITTED RETURNING WS-RET
        ON EXCEPTION MOVE "ERR" TO WS-EXC
        NOT ON EXCEPTION MOVE "OK " TO WS-EXC
    END-CALL.
    CANCEL "SUBPRG".

    CALL "NO_SUCH_DYNAMIC_MODULE_XYZ"
        ON EXCEPTION MOVE "CAUGHT" TO WS-EXC(1:3)
    END-CALL.

    DISPLAY WS-BASED "|" WS-REF "|" WS-CNT "|" WS-RET "|" WS-EXC.
    FREE ADDRESS OF WS-BASED.
    STOP RUN.
END PROGRAM CALLPRG.

IDENTIFICATION DIVISION.
PROGRAM-ID. SUBPRG.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 S-STATE PIC 9(3) VALUE 1.
LINKAGE SECTION.
01 L-REF PIC 9(3).
01 L-CNT PIC 9(3).
01 L-VAL PIC 9(4) COMP-5.
01 L-OMT PIC X(4).
PROCEDURE DIVISION USING L-REF L-CNT BY VALUE L-VAL BY REFERENCE L-OMT.
    ADD L-CNT TO L-REF.
    MOVE 999 TO L-CNT.
    ADD L-VAL TO S-STATE.
    MOVE S-STATE TO RETURN-CODE.
    EXIT PROGRAM.
END PROGRAM SUBPRG.
"#;
    let (rc, stdout, stderr) = run_cobol_full("alloc_call", src, &[], &[], &[], &[])?;
    assert_eq!(rc, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "ABCD|030|020|00006|CAU");
    Ok(())
}

/// Verifies `EXIT` (`PARAGRAPH`, `SECTION`, `PERFORM`, `PERFORM CYCLE`, `PROGRAM`, `FUNCTION`, `METHOD`) and `GOBACK RETURNING`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn verbs_exit_all_forms_and_goback_returning_e2e() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
FUNCTION-ID. DOUBLEFN.
DATA DIVISION.
LINKAGE SECTION.
01 L-IN  PIC 9(3).
01 L-OUT PIC 9(3).
PROCEDURE DIVISION USING L-IN RETURNING L-OUT.
    COMPUTE L-OUT = L-IN * 2.
    EXIT FUNCTION.
END FUNCTION DOUBLEFN.

IDENTIFICATION DIVISION.
CLASS-ID. TINYCLS.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS TINYCLS.
OBJECT.
PROCEDURE DIVISION.
METHOD-ID. PING.
DATA DIVISION.
LINKAGE SECTION.
01 R-CODE PIC 9(2).
PROCEDURE DIVISION RETURNING R-CODE.
    MOVE 55 TO R-CODE.
    EXIT METHOD.
END METHOD PING.
END OBJECT.
END CLASS TINYCLS.

IDENTIFICATION DIVISION.
PROGRAM-ID. EXITPRG.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    FUNCTION DOUBLEFN
    CLASS TINYCLS.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-I      PIC 9(2) VALUE 0.
01 WS-SUM    PIC 9(3) VALUE 0.
01 WS-FN-ARG PIC 9(3) VALUE 21.
01 WS-FN-RES PIC 9(3) VALUE 0.
01 WS-OBJ    USAGE OBJECT REFERENCE TINYCLS.
01 WS-MRES   PIC 9(2) VALUE 0.
PROCEDURE DIVISION.
MAIN-SEC SECTION.
MAIN-P.
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 5
        IF WS-I = 2
            EXIT PERFORM CYCLE
        END-IF
        IF WS-I = 5
            EXIT PERFORM
        END-IF
        ADD WS-I TO WS-SUM
    END-PERFORM.
    PERFORM TEST-PARA.
    PERFORM TEST-SEC.
    MOVE FUNCTION DOUBLEFN(WS-FN-ARG) TO WS-FN-RES.
    INVOKE TINYCLS "NEW" RETURNING WS-OBJ.
    INVOKE WS-OBJ "PING" RETURNING WS-MRES.
    DISPLAY WS-SUM "|" WS-FN-RES "|" WS-MRES.
    GOBACK RETURNING 0.

TEST-PARA.
    ADD 10 TO WS-SUM.
    EXIT PARAGRAPH.
    ADD 99 TO WS-SUM.

TEST-SEC SECTION.
TS-P1.
    ADD 100 TO WS-SUM.
    EXIT SECTION.
TS-P2.
    ADD 99 TO WS-SUM.
END PROGRAM EXITPRG.
"#;
    let (rc, stdout, stderr) = run_cobol_full("exit_goback", src, &[], &[], &[], &[])?;
    assert_eq!(rc, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "118|042|55");
    Ok(())
}

/// Verifies sequential/LINAGE `OPEN` (`INPUT`, `OUTPUT`, `EXTEND`), `CLOSE` (`REEL`/`UNIT`, `WITH LOCK`),
/// `WRITE` (`FROM`, `BEFORE`/`AFTER ADVANCING`, `END-OF-PAGE`), `READ` (`NEXT`, `INTO`, `AT END`), and `DELETE FILE`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn verbs_sequential_and_linage_open_write_read_close_delete_file_e2e() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. SEQVERBS.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT SEQ-F ASSIGN TO "seq_test.dat"
        ORGANIZATION IS LINE SEQUENTIAL
        FILE STATUS IS WS-SEQ-ST.
    SELECT RPT-F ASSIGN TO "linage_test.dat"
        ORGANIZATION IS SEQUENTIAL
        FILE STATUS IS WS-RPT-ST.
DATA DIVISION.
FILE SECTION.
FD SEQ-F.
01 SEQ-REC PIC X(6).
FD RPT-F LINAGE IS 2 LINES WITH FOOTING AT 2 LINES AT TOP 0 LINES AT BOTTOM 0.
01 RPT-REC PIC X(6).
WORKING-STORAGE SECTION.
01 WS-SEQ-ST  PIC XX VALUE SPACES.
01 WS-RPT-ST  PIC XX VALUE SPACES.
01 WS-SRC     PIC X(6) VALUE "LINE01".
01 WS-INTO    PIC X(6) VALUE SPACES.
01 WS-EOP     PIC X(3) VALUE "NO ".
01 WS-EOF-CNT PIC 9(2) VALUE 0.
PROCEDURE DIVISION.
    OPEN OUTPUT SEQ-F.
    WRITE SEQ-REC FROM WS-SRC.
    CLOSE SEQ-F.

    OPEN EXTEND SEQ-F.
    MOVE "LINE02" TO WS-SRC.
    WRITE SEQ-REC FROM WS-SRC.
    CLOSE SEQ-F REEL.
    CLOSE SEQ-F.

    OPEN INPUT SEQ-F.
    PERFORM UNTIL WS-EOF-CNT = 99
        READ SEQ-F NEXT INTO WS-INTO
            AT END MOVE 99 TO WS-EOF-CNT
            NOT AT END ADD 1 TO WS-EOF-CNT
        END-READ
    END-PERFORM.
    CLOSE SEQ-F WITH LOCK.

    OPEN OUTPUT RPT-F.
    MOVE "L1    " TO RPT-REC.
    WRITE RPT-REC AFTER ADVANCING 1 LINE.
    MOVE "L2    " TO RPT-REC.
    WRITE RPT-REC BEFORE ADVANCING 1 LINE
        AT END-OF-PAGE MOVE "EOP" TO WS-EOP
    END-WRITE.
    CLOSE RPT-F.
    DELETE FILE RPT-F.

    DISPLAY WS-INTO "|" WS-EOP.
    STOP RUN.
"#;
    let (rc, stdout, stderr) = run_cobol_full("seq_verbs", src, &[], &[], &[], &[])?;
    assert_eq!(rc, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "LINE02|EOP");
    Ok(())
}

/// Verifies indexed `OPEN I-O`, `WRITE` (`INVALID KEY`), `START` (`KEY IS`, `INVALID KEY`),
/// `READ` (`NEXT`, `PREVIOUS`, `INTO`, `KEY IS`, `WITH LOCK`, `INVALID KEY`), `REWRITE` (`FROM`, `INVALID KEY`),
/// `UNLOCK`, and `DELETE` (`INVALID KEY`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn verbs_isam_start_read_rewrite_unlock_and_delete_record_e2e() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. ISAMVERBS.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT IDX-F ASSIGN TO "idx_test.ism"
        ORGANIZATION IS INDEXED
        ACCESS MODE IS DYNAMIC
        RECORD KEY IS IDX-KEY
        FILE STATUS IS WS-IDX-ST.
DATA DIVISION.
FILE SECTION.
FD IDX-F.
01 IDX-REC.
   05 IDX-KEY PIC X(3).
   05 IDX-VAL PIC X(4).
WORKING-STORAGE SECTION.
01 WS-IDX-ST  PIC XX VALUE SPACES.
01 WS-IK      PIC X(3) VALUE "NO ".
01 WS-NEW-IDX PIC X(7) VALUE "K02UPD!".
01 WS-RD-IDX  PIC X(7) VALUE SPACES.
PROCEDURE DIVISION.
    OPEN OUTPUT IDX-F.
    MOVE "K01AAAA" TO IDX-REC.
    WRITE IDX-REC INVALID KEY MOVE "BAD" TO WS-IK END-WRITE.
    MOVE "K02BBBB" TO IDX-REC.
    WRITE IDX-REC INVALID KEY MOVE "BAD" TO WS-IK END-WRITE.
    CLOSE IDX-F.

    OPEN I-O IDX-F.
    MOVE "K02" TO IDX-KEY.
    START IDX-F KEY IS >= IDX-KEY
        INVALID KEY MOVE "BAD" TO WS-IK
    END-START.
    READ IDX-F NEXT INTO WS-RD-IDX WITH LOCK
        AT END MOVE "BAD" TO WS-IK
    END-READ.
    REWRITE IDX-REC FROM WS-NEW-IDX
        INVALID KEY MOVE "BAD" TO WS-IK
    END-REWRITE.
    UNLOCK IDX-F.
    MOVE "K02" TO IDX-KEY.
    READ IDX-F KEY IS IDX-KEY INTO WS-RD-IDX
        INVALID KEY MOVE "BAD" TO WS-IK
    END-READ.
    READ IDX-F PREVIOUS
        AT END MOVE "BAD" TO WS-IK
    END-READ.
    MOVE "K01" TO IDX-KEY.
    DELETE IDX-F RECORD
        INVALID KEY MOVE "BAD" TO WS-IK
    END-DELETE.
    MOVE "K99" TO IDX-KEY.
    DELETE IDX-F RECORD
        INVALID KEY MOVE "INV" TO WS-IK
    END-DELETE.
    CLOSE IDX-F.

    DISPLAY WS-RD-IDX "|" IDX-REC "|" WS-IK.
    STOP RUN.
"#;
    let (rc, stdout, stderr) = run_cobol_full("isam_verbs", src, &[], &[], &[], &[])?;
    assert_eq!(rc, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "K02UPD!|K99AAAA|INV");
    Ok(())
}

/// Verifies file `SORT`, table `SORT`, `MERGE` (`ON KEY`, `COLLATING SEQUENCE`, `USING`, `GIVING`, `OUTPUT PROCEDURE`), `RELEASE`, and `RETURN`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn verbs_sort_merge_release_return_e2e() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. SORTMRG.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    ALPHABET ASCII-SEQ IS STANDARD-1.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT S-WORK ASSIGN TO "work.tmp".
    SELECT M-IN1  ASSIGN TO "m1.dat" ORGANIZATION IS LINE SEQUENTIAL.
    SELECT M-IN2  ASSIGN TO "m2.dat" ORGANIZATION IS LINE SEQUENTIAL.
    SELECT M-OUT  ASSIGN TO "mout.dat" ORGANIZATION IS LINE SEQUENTIAL.
DATA DIVISION.
FILE SECTION.
SD S-WORK.
01 S-REC.
   05 S-KEY PIC X(2).
   05 S-PAY PIC X(2).
FD M-IN1.
01 M1-REC PIC X(4).
FD M-IN2.
01 M2-REC PIC X(4).
FD M-OUT.
01 MO-REC PIC X(4).
WORKING-STORAGE SECTION.
01 WS-TBL-GRP.
   05 WS-ITEM OCCURS 3 TIMES ASCENDING KEY IS WS-K.
      10 WS-K PIC X(2).
01 WS-TMP    PIC X(4) VALUE SPACES.
01 WS-ACC    PIC X(12) VALUE SPACES.
01 WS-PTR    PIC 9(2) VALUE 1.
01 WS-DONE   PIC 9 VALUE 0.
01 WS-MACC   PIC X(8) VALUE SPACES.
01 WS-MPTR   PIC 9(2) VALUE 1.
PROCEDURE DIVISION.
MAIN-S SECTION.
    MOVE "CCAA BB" TO WS-TBL-GRP.
    MOVE "CC" TO WS-K(1).
    MOVE "AA" TO WS-K(2).
    MOVE "BB" TO WS-K(3).
    SORT WS-ITEM ON ASCENDING KEY WS-K.

    SORT S-WORK ON ASCENDING KEY S-KEY
        INPUT PROCEDURE IS FEED-SORT
        OUTPUT PROCEDURE IS DRAIN-SORT.

    OPEN OUTPUT M-IN1.
    MOVE "10A1" TO M1-REC. WRITE M1-REC.
    CLOSE M-IN1.
    OPEN OUTPUT M-IN2.
    MOVE "05B2" TO M2-REC. WRITE M2-REC.
    CLOSE M-IN2.

    MERGE S-WORK ON ASCENDING KEY S-KEY
        COLLATING SEQUENCE IS ASCII-SEQ
        USING M-IN1 M-IN2
        GIVING M-OUT.

    MOVE 0 TO WS-DONE.
    MERGE S-WORK ON ASCENDING KEY S-KEY
        COLLATING SEQUENCE IS ASCII-SEQ
        USING M-IN1 M-IN2
        OUTPUT PROCEDURE IS DRAIN-MERGE.

    DISPLAY WS-K(1) WS-K(2) WS-K(3) "|" WS-ACC "|" WS-MACC.
    STOP RUN.

FEED-SORT SECTION.
    MOVE "30CC" TO WS-TMP.
    RELEASE S-REC FROM WS-TMP.
    MOVE "10AA" TO WS-TMP.
    RELEASE S-REC FROM WS-TMP.
    MOVE "20BB" TO WS-TMP.
    RELEASE S-REC FROM WS-TMP.

DRAIN-SORT SECTION.
    PERFORM UNTIL WS-DONE = 1
        RETURN S-WORK INTO WS-TMP
            AT END MOVE 1 TO WS-DONE
            NOT AT END
                STRING WS-TMP DELIMITED BY SIZE INTO WS-ACC WITH POINTER WS-PTR
        END-RETURN
    END-PERFORM.

DRAIN-MERGE SECTION.
    PERFORM UNTIL WS-DONE = 1
        RETURN S-WORK INTO WS-TMP
            AT END MOVE 1 TO WS-DONE
            NOT AT END
                STRING WS-TMP DELIMITED BY SIZE INTO WS-MACC WITH POINTER WS-MPTR
        END-RETURN
    END-PERFORM.
"#;
    let (rc, stdout, stderr) = run_cobol_full("sort_merge", src, &[], &[], &[], &[])?;
    assert_eq!(rc, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "AABBCC|10AA20BB30CC|05B210A1");
    Ok(())
}

/// Verifies Report Writer statements: `INITIATE`, `GENERATE` (detail & summary report), `SUPPRESS PRINTING`, and `TERMINATE`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn verbs_report_writer_initiate_generate_suppress_terminate_e2e() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. RPTVERBS.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT RPT-OUT ASSIGN TO "report_out.txt"
        ORGANIZATION IS LINE SEQUENTIAL.
    SELECT RPT-IN ASSIGN TO "report_out.txt"
        ORGANIZATION IS LINE SEQUENTIAL.
DATA DIVISION.
FILE SECTION.
FD RPT-OUT REPORT IS SALES-RPT.
FD RPT-IN.
01 RPT-IN-REC PIC X(30).
WORKING-STORAGE SECTION.
01 WS-AMT  PIC 9(3) VALUE 0.
01 WS-SKIP PIC 9 VALUE 0.
01 WS-LINE PIC X(30) VALUE SPACES.
01 WS-EOF  PIC 9 VALUE 0.
01 WS-SEEN PIC 9(2) VALUE 0.
REPORT SECTION.
RD SALES-RPT
    PAGE LIMIT IS 40 LINES
    FIRST DETAIL 1
    LAST DETAIL 30.
01 TYPE IS REPORT HEADING.
   05 LINE 1 COL 1 PIC X(7) VALUE "HDR-RPT".
01 DETAIL-LINE TYPE IS DETAIL.
   05 LINE PLUS 1 COL 1 PIC 9(3) SOURCE IS WS-AMT.
01 TYPE IS REPORT FOOTING.
   05 LINE PLUS 1 COL 1 PIC X(7) VALUE "FTR-RPT".
PROCEDURE DIVISION.
DECLARATIVES.
SUPP-SEC SECTION.
    USE BEFORE REPORTING DETAIL-LINE.
SUPP-P.
    IF WS-SKIP = 1
        SUPPRESS PRINTING
    END-IF.
END DECLARATIVES.
MAIN-SEC SECTION.
    OPEN OUTPUT RPT-OUT.
    INITIATE SALES-RPT.
    MOVE 100 TO WS-AMT.
    MOVE 0 TO WS-SKIP.
    GENERATE DETAIL-LINE.
    MOVE 200 TO WS-AMT.
    MOVE 1 TO WS-SKIP.
    GENERATE DETAIL-LINE.
    GENERATE SALES-RPT.
    TERMINATE SALES-RPT.
    CLOSE RPT-OUT.

    OPEN INPUT RPT-IN.
    PERFORM UNTIL WS-EOF = 1
        READ RPT-IN INTO WS-LINE
            AT END MOVE 1 TO WS-EOF
            NOT AT END
                IF WS-LINE(1:3) = "100" OR WS-LINE(1:7) = "HDR-RPT" OR WS-LINE(1:7) = "FTR-RPT"
                    ADD 1 TO WS-SEEN
                END-IF
                IF WS-LINE(1:3) = "200"
                    ADD 99 TO WS-SEEN
                END-IF
        END-READ
    END-PERFORM.
    CLOSE RPT-IN.
    DISPLAY "RPT-COUNT=" WS-SEEN.
    STOP RUN.
"#;
    let (rc, stdout, stderr) = run_cobol_full("rpt_verbs", src, &[], &[], &[], &[])?;
    assert_eq!(rc, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "RPT-COUNT=03");
    Ok(())
}

/// Verifies `RAISE` (`EXCEPTION`), `RESUME` (`AT NEXT STATEMENT`, `AT proc`), `XML GENERATE`, `XML PARSE`, `JSON GENERATE`, `JSON PARSE`, and `INVOKE`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn verbs_exceptions_raise_resume_and_xml_json_invoke_e2e() -> Result<()> {
    let src = r#"               >>TURN EC-ALL CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. EXCXJ.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-MODE   PIC 9 VALUE 1.
01 WS-TRACE  PIC X(12) VALUE SPACES.
01 WS-PTR    PIC 9(2) VALUE 1.
01 REC.
   05 ITEM-NAME PIC X(4) VALUE "BOLT".
01 XML-BUF   PIC X(80) VALUE SPACES.
01 XML-CNT   PIC 9(4) COMP-5 VALUE 0.
01 JSON-BUF  PIC X(80) VALUE SPACES.
01 JSON-CNT  PIC 9(4) COMP-5 VALUE 0.
01 XML-EVTS  PIC 9(2) VALUE 0.
PROCEDURE DIVISION.
DECLARATIVES.
USER-ERR SECTION.
    USE AFTER STANDARD EXCEPTION PROCEDURE ON EC-USER-EXCEPTION.
USER-ERR-P.
    STRING "H" DELIMITED BY SIZE INTO WS-TRACE WITH POINTER WS-PTR.
    IF WS-MODE = 1
        RESUME AT NEXT STATEMENT
    ELSE
        RESUME AT AFTER-JUMP
    END-IF.
END DECLARATIVES.
MAIN-SEC SECTION.
MAIN-P.
    RAISE EXCEPTION EC-USER-EXCEPTION.
    STRING "N" DELIMITED BY SIZE INTO WS-TRACE WITH POINTER WS-PTR.
    MOVE 2 TO WS-MODE.
    RAISE EXCEPTION EC-USER-EXCEPTION.
    STRING "X" DELIMITED BY SIZE INTO WS-TRACE WITH POINTER WS-PTR.
AFTER-JUMP.
    STRING "J" DELIMITED BY SIZE INTO WS-TRACE WITH POINTER WS-PTR.

    XML GENERATE XML-BUF FROM REC COUNT IN XML-CNT.
    XML PARSE FUNCTION TRIM(XML-BUF) PROCESSING PROCEDURE XML-CB.

    JSON GENERATE JSON-BUF FROM REC COUNT IN JSON-CNT.
    MOVE SPACES TO ITEM-NAME.
    JSON PARSE FUNCTION TRIM(JSON-BUF) INTO REC.

    IF XML-CNT > 10 AND JSON-CNT > 10 AND XML-EVTS > 0
        DISPLAY FUNCTION TRIM(WS-TRACE) "|" ITEM-NAME
    END-IF.
    STOP RUN.

XML-CB.
    ADD 1 TO XML-EVTS.
"#;
    let (rc, stdout, stderr) = run_cobol_full("exc_xj", src, &[], &[], &[], &[])?;
    assert_eq!(rc, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "HNHJ|BOLT");
    Ok(())
}

/// Verifies `COMMIT`, `ROLLBACK`, `CONTINUE` (plain & `AFTER`), and `SET`
/// (`INDEX`, `ADDRESS OF`, `POINTER`, `88` `TRUE`/`FALSE`, `SWITCH`, `LOCALE`, `LAST EXCEPTION`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn verbs_commit_rollback_continue_after_and_set_all_forms_e2e() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. BATCH4SET.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    SWITCH-1 IS SW-ONE
        ON STATUS IS SW-IS-ON
        OFF STATUS IS SW-IS-OFF
    LOCALE DE-LOC IS "de_DE".
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT TX-F ASSIGN TO "tx_lock.ism"
        ORGANIZATION IS INDEXED
        ACCESS MODE IS DYNAMIC
        RECORD KEY IS TX-K.
DATA DIVISION.
FILE SECTION.
FD TX-F.
01 TX-REC.
   05 TX-K PIC X(2).
   05 TX-V PIC X(4).
WORKING-STORAGE SECTION.
01 WS-TBL.
   05 WS-EL OCCURS 3 TIMES INDEXED BY T-IDX PIC X(2).
01 WS-PTR       USAGE POINTER VALUE NULL.
01 WS-BASED     PIC X(4) BASED.
01 WS-RAW       PIC X(4) VALUE "ABCD".
01 WS-STATUS    PIC X(1) VALUE "N".
   88 ST-ACTIVE VALUE "Y" WHEN SET TO FALSE IS "N".
01 WS-LOC-NAME  PIC X(8) VALUE SPACES.
01 WS-LOC-DT    PIC X(10) VALUE SPACES.
PROCEDURE DIVISION.
    OPEN OUTPUT TX-F.
    MOVE "01DATA" TO TX-REC.
    WRITE TX-REC.
    CLOSE TX-F.

    OPEN I-O TX-F.
    MOVE "01" TO TX-K.
    READ TX-F WITH LOCK.
    COMMIT.
    READ TX-F WITH LOCK.
    ROLLBACK.
    CLOSE TX-F.

    CONTINUE.
    CONTINUE AFTER 0 SECONDS.
    CONTINUE AFTER 0.001 SECONDS.

    SET T-IDX TO 2.
    SET T-IDX UP BY 1.
    SET WS-PTR TO ADDRESS OF WS-RAW.
    SET ADDRESS OF WS-BASED TO WS-PTR.
    SET ST-ACTIVE TO TRUE.
    SET SW-ONE TO ON.
    SET LAST EXCEPTION TO OFF.

    SET LOCALE LC_TIME TO DE-LOC.
    SET WS-LOC-NAME FROM LOCALE LC_TIME.
    MOVE FUNCTION LOCALE-DATE("20261122") TO WS-LOC-DT.
    SET LOCALE TO DEFAULT.

    IF T-IDX = 3 AND WS-BASED = "ABCD" AND ST-ACTIVE AND SW-IS-ON
        DISPLAY "LOC=" FUNCTION TRIM(WS-LOC-NAME) "|" WS-LOC-DT
    END-IF.
    SET ST-ACTIVE TO FALSE.
    SET SW-ONE TO OFF.
    STOP RUN.
"#;
    let (rc, stdout, stderr) = run_cobol_full("batch4_set", src, &[], &[], &[], &[])?;
    assert_eq!(rc, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "LOC=de_DE|22.11.2026");
    Ok(())
}

/// Verifies `EXHIBIT` (plain, `NAMED`, `CHANGED`, `CHANGED NAMED`, `UPON`) and `STOP` (`literal` & `RUN RETURNING`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn verbs_exhibit_and_stop_literal_returning_e2e() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. BATCH4EXH.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-EX PIC 9(2) VALUE 10.
01 WS-EY PIC X(2) VALUE "HI".
PROCEDURE DIVISION.
    EXHIBIT WS-EY.
    EXHIBIT NAMED WS-EX "TAG".
    PERFORM 2 TIMES
        EXHIBIT CHANGED NAMED WS-EX
    END-PERFORM.
    MOVE 25 TO WS-EX.
    EXHIBIT CHANGED NAMED WS-EX.
    EXHIBIT NAMED WS-EY UPON SYSERR.
    STOP "OP-PAUSE".
    STOP RUN RETURNING 7.
"#;
    let (rc, stdout, stderr) = run_cobol_full("batch4_exh", src, &[], b"\n", &[], &[])?;
    assert_eq!(rc, 7, "stderr: {stderr}\nstdout: {stdout}");
    assert!(stderr.contains("WS-EY = HI"), "stderr was: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines,
        vec![
            "HI",
            "WS-EX = 10 TAG",
            "WS-EX = 10",
            "WS-EX = 25",
            "OP-PAUSE"
        ]
    );
    Ok(())
}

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
