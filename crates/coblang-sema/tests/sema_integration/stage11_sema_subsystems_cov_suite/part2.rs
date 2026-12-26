//! Split test slice `part2` for `stage11_sema_subsystems_cov_suite`.

use super::*;

/// Covers `m20_xml_json_oo` `XML GENERATE` destination category, subscripted/refmodded destination,
/// and subscripted `NAME OF` subclause diagnostics.
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering fails unexpectedly.
#[test]
fn m20_xml_generate_destination_and_subclause_diagnostics() -> Result<()> {
    let xml_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM20XML.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-NUM-DST PIC 9(8).
01 WS-JR-DST PIC X(32) JUSTIFIED RIGHT.
01 WS-OUT PIC X(64).
01 WS-ARR.
   05 WS-ELEM PIC X(32) OCCURS 2.
01 WS-SRC.
   05 WS-ITEM PIC X(8) OCCURS 2.
PROCEDURE DIVISION.
    XML GENERATE WS-NUM-DST FROM WS-SRC END-XML.
    XML GENERATE WS-JR-DST FROM WS-SRC END-XML.
    XML GENERATE WS-ELEM(1) FROM WS-SRC END-XML.
    XML GENERATE WS-OUT(1:10) FROM WS-SRC END-XML.
    XML GENERATE WS-OUT FROM WS-SRC
        NAME OF WS-ITEM(1) IS 'item'
        NAME OF WS-SRC IS 'root'
    END-XML.
    GOBACK.
";
    let gnu_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    for _ in 0..20 {
        let _ignored = lower_free_with_cfg("m20_xml_diag.cob", xml_src, &gnu_cfg)?;
    }
    let sink = lower_free_with_cfg("m20_xml_diag.cob", xml_src, &gnu_cfg)?;
    ensure_cond(
        sink.error_count() >= 4,
        "expected XML GENERATE destination/NAME OF diagnostics",
    )
}

/// Covers `Cobol60..=Cobol74` semantic branches across `layout` (`RENAMES` uncommon levels),
///
/// `m09a_verbs` (`STOP identifier` dialect label), `m13_exceptions` (`USE FOR DEBUGGING` label),
/// and `m14_fileio` (`vsam-status` standard vs vendor error prose).
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering fails unexpectedly.
#[test]
fn pre_cobol85_sema_renames_stop_debugging_and_vsam_status_branches() -> Result<()> {
    let era_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PERASEMA.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. X WITH DEBUGGING MODE.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-VSAM ASSIGN TO 'vsam.dat' FILE STATUS IS WS-FS1 WS-FS2.
DATA DIVISION.
FILE SECTION.
FD F-VSAM.
01 R-VSAM PIC X(4).
WORKING-STORAGE SECTION.
01 WS-GRP PIC X(4).
66 WS-REN RENAMES WS-GRP.
01 WS-FS1 PIC XX.
01 WS-FS2 PIC X(6).
01 WS-STOP-ID PIC 9 VALUE 1.
PROCEDURE DIVISION.
DECLARATIVES.
D-SEC SECTION.
    USE FOR DEBUGGING ON ALL PROCEDURES.
D-P.
    CONTINUE.
END DECLARATIVES.
MAIN-S SECTION.
MAIN-P.
    STOP WS-STOP-ID.
    GOBACK.
";
    for dial in [
        Dialect::Cobol60,
        Dialect::Cobol61,
        Dialect::Cobol61Extended,
        Dialect::Cobol65,
        Dialect::Cobol68,
        Dialect::Cobol74,
    ] {
        let mut dcfg = DialectConfig::for_dialect(dial);
        dcfg.feature_rules.insert(
            coblang_diag::FeatureRuleKey::UseForDebugging,
            FeatureDisposition::Error,
        );
        let sink = lower_free_with_cfg("era_sema.cob", era_src, &dcfg)?;
        ensure_cond(sink.has_errors(), "expected era non-conformance errors")?;
    }

    let mut gnu_vsam_err = DialectConfig::for_dialect(Dialect::Gnu);
    gnu_vsam_err.feature_rules.insert(
        coblang_diag::FeatureRuleKey::VsamStatus,
        FeatureDisposition::Error,
    );
    let sink_gnu = lower_free_with_cfg("gnu_vsam_err.cob", era_src, &gnu_vsam_err)?;
    ensure_cond(sink_gnu.has_errors(), "expected vendor vsam-status error")
}

/// Covers `COBOL-60`/`61` elementary clause synthesis, `CONSTANT SECTION` immutability, and `SEEK`.
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering fails unexpectedly.
#[test]
fn cobol60_to_68_sema_elementary_constant_immutability_and_seek_actual_key() -> Result<()> {
    let d60 = DialectConfig::for_dialect(Dialect::Cobol60);
    let s60_ok = lower_free_with_cfg(
        "c60_sema_ok.cob",
        "
IDENTIFICATION DIVISION.
PROGRAM-ID. C60SOK.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO 'f1.dat' FILE-LIMIT IS 1 THRU 5.
I-O-CONTROL.
    MULTIPLE FILE TAPE CONTAINS F1.
DATA DIVISION.
FILE SECTION.
FD F1 LABEL RECORDS ARE STANDARD VALUE OF FILE-ID IS 'f1.dat'.
01 R1 SIZE IS 4 CHARACTERS CLASS IS ALPHANUMERIC.
WORKING-STORAGE SECTION.
01 G-SYNC OCCURS 2.
   05 S-CH SIZE IS 4 DIGITS USAGE COMPUTATIONAL SYNCHRONIZED.
01 N-ALL.
   05 P-EQ SIZE 3 POINT LEFT 3.
   05 P-GT SIZE 2 POINT LEFT 4.
   05 P-LB SIZE 4 POINT LEFT 6 BITS.
   05 P-RP SIZE 3 POINT RIGHT 2 PLACES.
   05 P-RB SIZE 3 POINT RIGHT 6 BITS.
   05 E-Z1 SIZE 4 POINT LEFT 2 ZERO SUPPRESS.
   05 E-C1 SIZE 4 POINT LEFT 2 CHECK PROTECT.
   05 E-F1 SIZE 4 POINT LEFT 2 FLOAT DOLLAR SIGN.
   05 E-D1 SIZE 4 POINT LEFT 2 DOLLAR SIGN.
   05 E-Z0 SIZE 4 ZERO SUPPRESS.
   05 E-C0 SIZE 4 CHECK PROTECT.
   05 E-F0 SIZE 4 FLOAT DOLLAR SIGN.
   05 E-D0 SIZE 4 DOLLAR SIGN.
   05 A-AL SIZE 3 CLASS ALPHABETIC.
   05 S-ONLY SIZE 3 SIGNED.
   05 B-CMP SIZE 4 USAGE COMPUTATIONAL.
   05 B-FLT SIGNED USAGE COMPUTATIONAL-1.
CONSTANT SECTION.
01 K-GRP.
   05 K-NUM SIZE IS 3 DIGITS VALUE 10.
   05 K-TXT SIZE IS 4 CHARACTERS VALUE 'ABCD'.
PROCEDURE DIVISION.
    DISPLAY K-NUM K-TXT R1 S-CH(1) N-ALL.
    STOP RUN.
",
        &d60,
    )?;
    ensure_cond(
        !s60_ok.has_errors() && s60_ok.warning_count() == 0,
        &format!(
            "expected clean COBOL-60 sema without obsolete warnings: {:?}",
            s60_ok.diagnostics()
        ),
    )?;

    verify_cobol61_65_constant_mutations_and_seek_sema()?;
    verify_modern_constant_mutations_and_obsolete_file_clauses()
}
