//! Shared test helper functions `helpers_ext` for `ten_standards_suite`.

use super::*;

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
pub(super) fn verify_cobol2002_bits_arithmetic_and_screen(dir: &Path) -> Result<()> {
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
pub(super) fn verify_cobol2014_dynamic_tables_and_era_gates(dir: &Path) -> Result<()> {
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
pub(super) fn verify_cobol2014_oo_overloading_and_standard_decimal(dir: &Path) -> Result<()> {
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
pub(super) fn verify_cobol2014_raising_fn_ptr_and_is_specified(dir: &Path) -> Result<()> {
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
pub(super) fn verify_cobol2014_fn_ptr_negative_rejections(dir: &Path) -> Result<()> {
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
pub(super) fn verify_cobol2023_xor_and_utf8_semantics(dir: &Path) -> Result<()> {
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
pub(super) fn verify_cobol2023_apply_commit_transaction_scoping(dir: &Path) -> Result<()> {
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
pub(super) fn verify_cobol2023_mcs_send_receive_e2e(dir: &Path) -> Result<()> {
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
pub(super) fn verify_cobol2023_async_execution_e2e(dir: &Path) -> Result<()> {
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
pub(super) fn verify_cobol2023_era_boundary_rejections(dir: &Path) -> Result<()> {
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
