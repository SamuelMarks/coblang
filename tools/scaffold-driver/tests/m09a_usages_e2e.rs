//! End-to-end matrix verification for `09A` Section 2: all 28 COBOL `USAGE` representations
//! across Layout -> Move -> Arith -> Compare -> Display.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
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
        std::env::temp_dir().join(format!("coblang_m09a_s2_{tag}_{}_{n}", std::process::id()));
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

/// Compiles `src` as free-format COBOL and executes the resulting native binary, returning stdout.
///
/// # Arguments
///
/// * `tag` - Disambiguating scratch directory label.
/// * `src` - Free-format COBOL source text.
/// * `extra_flags` - Optional additional CLI compiler flags.
///
/// # Errors
///
/// Returns `CoblangError` if `make_tmp_dir`, `write` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn compile_and_run(tag: &str, src: &str, extra_flags: &[&str]) -> Result<String> {
    let dir = make_tmp_dir(tag)?;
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
        &dir,
        &mut out_buf,
        &mut err_buf,
    );
    assert_eq!(
        rc,
        0,
        "compilation failed for `{tag}`:
{}",
        String::from_utf8_lossy(&err_buf)
    );

    let mut cmd = Command::new(&bin_path);
    cmd.current_dir(&dir)
        .env("DYLD_LIBRARY_PATH", &rt_dir)
        .env("LD_LIBRARY_PATH", &rt_dir);
    #[cfg(windows)]
    {
        let path_val = match std::env::var("PATH") {
            Ok(p) => format!("{};{p}", rt_dir.display()),
            Err(_) => rt_dir.display().to_string(),
        };
        cmd.env("PATH", path_val);
    }
    let run = cmd.output()?;
    assert!(
        run.status.success(),
        "execution failed for `{tag}`: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let _ignored = fs::remove_dir_all(&dir);
    Ok(stdout)
}

/// Verifies character, national, UTF-8, edited, zoned, packed (`COMP-3`/`COMP-6`), and binary (`BINARY`/`COMP`/`COMP-4`/`COMP-5`/`COMP-X`/`COMP-N`) usages.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn section2_character_decimal_packed_and_binary_usages_e2e() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. USAGES1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 U-ALPHA      PIC A(4) USAGE DISPLAY VALUE "ABCD".
01 U-ALNUM      PIC X(5) USAGE DISPLAY VALUE "HELLO".
01 U-AED        PIC XX/XX USAGE DISPLAY.
01 U-NED        PIC Z,ZZ9.99 USAGE DISPLAY.
01 U-ZONED      PIC S9(4)V99 USAGE DISPLAY VALUE -12.34.
01 U-NAT        PIC N(4) USAGE NATIONAL VALUE N"UTF6".
01 U-UTF8       PIC U(5) USAGE UTF-8 VALUE U"WORLD".
01 U-BIN        PIC S9(4) USAGE BINARY VALUE 100.
01 U-COMP       PIC S9(4) USAGE COMP VALUE 200.
01 U-COMP4      PIC S9(4) USAGE COMP-4 VALUE 300.
01 U-COMP5      PIC S9(9) USAGE COMP-5 VALUE 100000.
01 U-PACKED     PIC S9(5)V99 USAGE PACKED-DECIMAL VALUE 123.45.
01 U-COMP3      PIC 9(5) USAGE COMP-3 VALUE 500.
01 U-COMP6      PIC 9(5) USAGE COMP-6 VALUE 600.
01 U-COMPX      PIC X(2) USAGE COMP-X.
01 U-COMPN      PIC X(2) USAGE COMP-N.
PROCEDURE DIVISION.
    MOVE "EFGH" TO U-ALPHA.
    MOVE "1234" TO U-AED.
    ADD 20.34 TO U-ZONED.
    MOVE U-ZONED TO U-NED.
    MOVE N"COBL" TO U-NAT.
    MOVE U"UTF8!" TO U-UTF8.
    ADD U-BIN U-COMP GIVING U-COMP4.
    ADD 234 TO U-COMP5.
    ADD 10.55 TO U-PACKED.
    ADD 50 TO U-COMP3.
    ADD 40 TO U-COMP6.
    MOVE 258 TO U-COMPX.
    ADD 2 TO U-COMPX.
    MOVE 512 TO U-COMPN.
    ADD 3 TO U-COMPN.
    IF U-ALPHA = "EFGH"
       AND U-ALNUM = "HELLO"
       AND U-ZONED = 8
       AND U-NAT = N"COBL"
       AND U-UTF8 = U"UTF8!"
       AND U-COMP4 = 300
       AND U-COMP5 = 100234
       AND U-PACKED = 134
       AND U-COMP3 = 550
       AND U-COMP6 = 640
       AND U-COMPX = 260
       AND U-COMPN = 515
        DISPLAY "OK1|" U-ALPHA "|" U-ALNUM "|" U-AED "|" U-NED "|" U-ZONED "|" U-NAT "|" U-UTF8 "|" U-BIN "|" U-COMP "|" U-COMP4 "|" U-COMP5 "|" U-PACKED "|" U-COMP3 "|" U-COMP6 "|" U-COMPX "|" U-COMPN
    END-IF.
    STOP RUN.
"#;
    let out = compile_and_run("s2_part1", src, &[])?;
    assert_eq!(
        out.trim(),
        "OK1|EFGH|HELLO|12/34|    8.00|+0008.00|COBL|UTF8!|+0100|+0200|+0300|+0000100234|+00134.00|00550|00640|00260|00515"
    );
    Ok(())
}

/// Verifies IEEE floating-point (`COMP-1`, `COMP-2`, `FLOAT-EXTENDED`, `FLOAT-DECIMAL-16`, `FLOAT-DECIMAL-34`),
///
/// ISO fixed-width integers (`BINARY-CHAR`/`SHORT`/`LONG`/`DOUBLE`/`C-LONG` signed & unsigned), and `USAGE BIT` (`PIC 1`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn section2_floats_iso_fixed_ints_and_bit_usages_e2e() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. USAGES2.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 F-C1         USAGE COMP-1 VALUE 1.5.
01 F-SHORT      USAGE FLOAT-SHORT VALUE 2.5.
01 F-C2         USAGE COMP-2 VALUE 10.25.
01 F-LONG       USAGE FLOAT-LONG VALUE 20.75.
01 F-EXT        USAGE FLOAT-EXTENDED VALUE 100.5.
01 F-DEC16      USAGE FLOAT-DECIMAL-16 VALUE 12.34.
01 F-DEC34      USAGE FLOAT-DECIMAL-34 VALUE 1000.05.
01 I-BCS        USAGE BINARY-CHAR SIGNED VALUE -5.
01 I-BCU        USAGE BINARY-CHAR UNSIGNED VALUE 200.
01 I-BSS        USAGE BINARY-SHORT SIGNED VALUE -1000.
01 I-BSU        USAGE BINARY-SHORT UNSIGNED VALUE 50000.
01 I-BLS        USAGE BINARY-LONG SIGNED VALUE -100000.
01 I-BLU        USAGE BINARY-LONG UNSIGNED VALUE 3000000000.
01 I-BDS        USAGE BINARY-DOUBLE SIGNED VALUE -5000000000.
01 I-BDU        USAGE BINARY-DOUBLE UNSIGNED VALUE 9000000000.
01 I-BCLS       USAGE BINARY-C-LONG SIGNED VALUE -42.
01 I-BCLU       USAGE BINARY-C-LONG UNSIGNED VALUE 42.
01 BT-1         PIC 1 USAGE BIT VALUE B"1".
01 BT-4         PIC 1(4) USAGE BIT VALUE B"1010".
PROCEDURE DIVISION.
    ADD F-C1 TO F-SHORT.
    ADD F-C2 TO F-LONG.
    ADD 0.5 TO F-EXT.
    ADD 1.66 TO F-DEC16.
    ADD 0.95 TO F-DEC34.
    ADD 15 TO I-BCS.
    ADD 10 TO I-BCU.
    ADD 2000 TO I-BSS.
    ADD 1000 TO I-BSU.
    ADD 200000 TO I-BLS.
    ADD 1 TO I-BLU.
    ADD 6000000000 TO I-BDS.
    ADD 1 TO I-BDU.
    ADD 50 TO I-BCLS.
    ADD 8 TO I-BCLU.
    MOVE B"0" TO BT-1.
    ADD 3 TO BT-4.
    IF F-SHORT = 4
       AND F-LONG = 31
       AND F-EXT = 101
       AND F-DEC16 = 14
       AND F-DEC34 = 1001
       AND I-BCS = 10
       AND I-BCU = 210
       AND I-BSS = 1000
       AND I-BSU = 51000
       AND I-BLS = 100000
       AND I-BLU = 3000000001
       AND I-BDS = 1000000000
       AND I-BDU = 9000000001
       AND I-BCLS = 8
       AND I-BCLU = 50
       AND BT-1 = 0
       AND BT-4 = 13
       AND BT-4 = B"1101"
        DISPLAY "OK2|" F-SHORT "|" F-LONG "|" F-EXT "|" F-DEC16 "|" F-DEC34 "|" I-BCS "|" I-BCU "|" I-BSS "|" I-BSU "|" I-BLS "|" I-BLU "|" I-BDS "|" I-BDU "|" I-BCLS "|" I-BCLU "|" BT-1 "|" BT-4
    END-IF.
    STOP RUN.
"#;
    let out = compile_and_run("s2_part2", src, &[])?;
    let expected_c_long = if cfg!(windows) {
        "+0000000008|0000000050"
    } else {
        "+00000000000000000008|00000000000000000050"
    };
    assert_eq!(
        out.trim(),
        format!(
            "OK2|4|31|101|14|1001|+010|210|+01000|51000|+0000100000|3000000001|+00000000001000000000|00000000009000000001|{expected_c_long}|0|1101"
        )
    );
    Ok(())
}

/// Verifies `USAGE INDEX`, `USAGE POINTER`, `USAGE PROGRAM-POINTER`, `USAGE FUNCTION-POINTER`, and `USAGE OBJECT REFERENCE`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn section2_index_pointers_and_object_reference_usages_e2e() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
CLASS-ID. BOXCLS.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS BOXCLS.
FACTORY.
PROCEDURE DIVISION.
END FACTORY.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 BOX-VAL PIC 9(3) VALUE 77.
PROCEDURE DIVISION.
METHOD-ID. GETVAL.
DATA DIVISION.
LINKAGE SECTION.
01 RET-V PIC 9(3).
PROCEDURE DIVISION RETURNING RET-V.
    MOVE BOX-VAL TO RET-V.
    EXIT METHOD.
END METHOD GETVAL.
END OBJECT.
END CLASS BOXCLS.

IDENTIFICATION DIVISION.
PROGRAM-ID. USAGES3.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS BOXCLS.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-BUF       PIC X(8) VALUE "POINTER!".
01 U-IDX        USAGE INDEX.
01 U-PTR        USAGE POINTER VALUE NULL.
01 U-PPTR       USAGE PROGRAM-POINTER VALUE NULL.
01 U-FPTR       USAGE FUNCTION-POINTER VALUE NULL.
01 U-OBJ        USAGE OBJECT REFERENCE BOXCLS.
01 U-NULL-PTR   USAGE POINTER VALUE NULL.
01 U-OUT        PIC 9(3) VALUE 0.
PROCEDURE DIVISION.
    SET U-IDX TO 5.
    SET U-IDX UP BY 3.
    SET U-PTR TO ADDRESS OF WS-BUF.
    SET U-PTR UP BY 1.
    SET U-PTR DOWN BY 1.
    SET U-PPTR TO ENTRY "HELPSUB".
    SET U-FPTR TO U-PPTR.
    INVOKE BOXCLS "NEW" RETURNING U-OBJ.
    INVOKE U-OBJ "GETVAL" RETURNING U-OUT.
    IF U-IDX = 8
       AND U-PTR NOT = NULL
       AND U-PPTR = U-FPTR
       AND U-OBJ NOT = NULL
        CALL U-FPTR
        DISPLAY "OK3|" U-IDX "|" RETURN-CODE "|" U-OUT "|" U-NULL-PTR
    END-IF.
    MOVE 0 TO RETURN-CODE.
    STOP RUN.
END PROGRAM USAGES3.

IDENTIFICATION DIVISION.
PROGRAM-ID. HELPSUB.
PROCEDURE DIVISION.
    MOVE 99 TO RETURN-CODE.
    EXIT PROGRAM.
END PROGRAM HELPSUB.
"#;
    let out = compile_and_run("s2_part3", src, &[])?;
    assert_eq!(out.trim(), "OK3|8|+000000099|077|0x0000000000000000");
    Ok(())
}
