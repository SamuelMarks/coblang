//! Integration tests for `sema_region_closure_suite` (sema region closure suite).

use std::path::Path;

use coblang_common::{Dialect, SourceFormat};
use coblang_diag::{
    ConstantFoldingMode, DiagnosticSink, DialectConfig, DriverDialectFlag, FeatureDisposition,
    FeatureRuleKey, SourceMap, SymbolInterner, WarningPolicy,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

/// Compiles `src` under `format` and `dcfg` with `-Wall`, returning `(messages, parsed_ok)`.
///
/// # Arguments
///
/// * `src` - COBOL source text.
/// * `format` - [`SourceFormat`] (`Free` or `Fixed`).
/// * `dcfg` - Active [`DialectConfig`].
fn compile_messages_with_format(
    src: &str,
    format: SourceFormat,
    dcfg: &DialectConfig,
) -> (Vec<String>, bool) {
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: format,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::CompileDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");
    let mut sink = DiagnosticSink::new(pol, 500);
    let parsed_ok =
        preprocess_source_file("clos.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
            .and_then(|pp| parse_preprocessed_unit(&pp, dcfg, &mut interner, &mut sink))
            .map(|grp| {
                let _lowered = lower_compilation_group(&grp, dcfg, &mut interner, &mut sink);
            })
            .is_ok();
    let msgs = sink
        .diagnostics()
        .iter()
        .map(|d| d.message.clone())
        .collect();
    (msgs, parsed_ok)
}

/// Compiles `src` through preprocessor, parser, and semantic lowering under `dcfg` with `-Wall`,
/// returning collected diagnostic messages and whether parsing succeeded cleanly into sema.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
fn compile_messages(src: &str, dcfg: &DialectConfig) -> (Vec<String>, bool) {
    compile_messages_with_format(src, SourceFormat::Free, dcfg)
}

/// Sweeps `SymbolInterner::with_limit` caps across parsing and semantic lowering of `src`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
fn sweep_sema_interner_caps(src: &str, dcfg: &DialectConfig) {
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::CompileDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    let mut probe = SymbolInterner::new();
    if let Ok(pp) =
        preprocess_source_file("cap.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
    {
        let parsed = parse_preprocessed_unit(&pp, dcfg, &mut probe, &mut sink).ok();
        let base = u32::try_from(probe.len()).unwrap_or(0);
        if let Some(ref grp) = parsed {
            let _low = lower_compilation_group(grp, dcfg, &mut probe, &mut sink);
        }
        let top = u32::try_from(probe.len()).unwrap_or(base);
        for cap in base.saturating_sub(2)..=top {
            let mut capped = SymbolInterner::with_limit(cap);
            let mut csink = DiagnosticSink::new(WarningPolicy::new(), 200);
            let _res = parse_preprocessed_unit(&pp, dcfg, &mut capped, &mut csink)
                .and_then(|grp| lower_compilation_group(&grp, dcfg, &mut capped, &mut csink));
        }
    }
}

/// Exercises `picture`, `symbols`, `m19_screen`, `m18_report`, and `m14_fileio` edge branches.
///
/// # Panics
///
/// Panics if parsing or expected diagnostics fail.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn verify_picture_symbols_screen_report_and_fileio_edges() -> coblang_common::Result<()> {
    let d60 = DialectConfig::for_dialect(Dialect::Cobol60);
    let (_, ok60) = compile_messages(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P60.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nSPECIAL-NAMES.\n    DECIMAL-POINT IS COMMA.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 N1 SIZE IS 4 DIGITS CLASS IS NUMERIC POINT LEFT 2.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        &d60,
    );
    assert!(ok60);

    let mut d_reg = DialectConfig::for_dialect(Dialect::Cobol2023);
    d_reg.custom_registers.insert(String::from("TIME-OF-DAY"));
    d_reg
        .custom_registers
        .insert(String::from("USER-CUSTOM-REG"));
    let (scr_msgs, ok_reg) = compile_messages(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. PREG.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 USER-CUSTOM-REG PIC 9(4).\n01 X PIC X VALUE 'A'.\nSCREEN SECTION.\n01 S1 PIC X USING X COLOR 1.\nPROCEDURE DIVISION.\n    DISPLAY TIME-OF-DAY\n    STOP RUN.\n",
        &d_reg,
    );
    assert!(ok_reg, "{scr_msgs:?}");
    assert!(scr_msgs.iter().any(|m| m.contains("COLOR")));

    let d2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let (_, report_ok) = compile_messages(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. PREP.\nENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\n    SELECT RF ASSIGN TO 'r.txt'.\nDATA DIVISION.\nFILE SECTION.\nFD RF REPORT IS R1\n    LINAGE IS LN OF LGRP.\n01 RREC PIC X(80).\nWORKING-STORAGE SECTION.\n01 LGRP.\n   02 LN PIC 99 VALUE 40.\n01 I PIC 99 VALUE 1.\n01 J PIC 99 VALUE 1.\nREPORT SECTION.\nRD R1.\n01 DETAIL-G TYPE DETAIL.\n   03 OUTER-G OCCURS 2 STEP 1 VARYING I.\n      05 PLAIN-SG.\n         07 L-PLAIN LINE PLUS 1 COL 1 PIC X VALUE 'P'.\n      05 EL-UNVAR LINE PLUS 1 COL 2 PIC X VALUE 'Y' OCCURS 2.\n      05 SUB-G OCCURS 2 STEP 1 VARYING J.\n         07 L1 LINE PLUS 1 COL 1 PIC X VALUE 'B'.\nPROCEDURE DIVISION.\n    INITIATE R1\n    GENERATE DETAIL-G\n    TERMINATE R1\n    STOP RUN.\n",
        &d2023,
    );
    assert!(report_ok);

    let vof_src = "IDENTIFICATION DIVISION.\nPROGRAM-ID. PVOF.\nENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\n    SELECT F ASSIGN TO 'v.dat'.\nDATA DIVISION.\nFILE SECTION.\nFD F VALUE OF FILE-ID IS 'v.dat'.\n01 FREC PIC X(10).\nPROCEDURE DIVISION.\n    STOP RUN.\n";
    let mut d2002_err = DialectConfig::for_dialect(Dialect::Cobol2002);
    d2002_err
        .feature_rules
        .insert(FeatureRuleKey::ValueOfClause, FeatureDisposition::Error);
    let (_, ok_vof_err) = compile_messages(vof_src, &d2002_err);
    assert!(ok_vof_err);

    let mut d2002_cobc = d2002_err.clone();
    d2002_cobc
        .driver_flags
        .set(DriverDialectFlag::CobcFlavor, true);
    let (_, ok_vof) = compile_messages(vof_src, &d2002_cobc);
    assert!(ok_vof);
    core::hint::black_box(Ok(()))
}

/// Exercises `m13_exceptions` and `m09a_verbs` (`VALIDATE` `OCCURS VARYING` and `DESTINATION`).
///
/// # Panics
///
/// Panics if parsing or lowering validation fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn verify_m13_exceptions_and_m09a_validate_edges() -> coblang_common::Result<()> {
    let mut d_exc = DialectConfig::for_dialect(Dialect::Cobol2023);
    d_exc
        .disabled_registers
        .insert(String::from("EXCEPTION-OBJECT"));
    let (exc_msgs, ok_exc) = compile_messages(
        "IDENTIFICATION DIVISION.\nCLASS-ID. MYEXC AS 'ExtMyExc'.\nEND CLASS MYEXC.\n\nIDENTIFICATION DIVISION.\nPROGRAM-ID. PEXC.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY.\n    CLASS EXC-ALIAS AS 'ExtMyExc'.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 WS-EO PIC X.\n   88 EXCEPTION-OBJECT VALUE 'A'.\n01 EOBJ USAGE OBJECT REFERENCE EXC-ALIAS.\nPROCEDURE DIVISION.\nDECLARATIVES.\nD1 SECTION.\n    USE AFTER EXCEPTION OBJECT EXC-ALIAS.\nP1.\n    CONTINUE.\nEND DECLARATIVES.\nMAIN SECTION.\n    RAISE EOBJ\n    STOP RUN.\n",
        &d_exc,
    );
    assert!(ok_exc, "{exc_msgs:?}");

    let d_gnu = DialectConfig::for_dialect(Dialect::Gnu);
    sweep_sema_interner_caps(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. PCAP.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        &d_gnu,
    );

    let d2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let (_, ok_val) = compile_messages(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. PVAL.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 IDX PIC 9(4) COMP.\n01 GRP.\n   02 TBL OCCURS 2 VARYING IDX.\n      03 ELEM PIC 9 DEFAULT IS 1.\n01 DST-TBL.\n   02 DST PIC X OCCURS 2.\n01 SRC PIC X VALUE 'A' DESTINATION IS DST(1).\nPROCEDURE DIVISION.\n    VALIDATE GRP\n    VALIDATE ELEM\n    VALIDATE SRC\n    STOP RUN.\n",
        &d2023,
    );
    assert!(ok_val);
    core::hint::black_box(Ok(()))
}

/// Exercises `m11_pointers` `STRONG TYPEDEF` `CALL` diagnostics and `Gnu` `BY VALUE` warnings.
///
/// # Panics
///
/// Panics if expected `STRONG TYPEDEF` or `BY CONTENT` diagnostics are missing.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn verify_m11_call_strong_typedef_and_gnu_by_value_edges() -> coblang_common::Result<()> {
    let d2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let (strong_msgs, ok_strong) = compile_messages(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. CALLEE.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 T1 IS TYPEDEF STRONG PIC 9(4).\nLINKAGE SECTION.\n01 P-PLAIN PIC X(4).\n01 P-STRONG TYPE T1.\n01 R-STRONG TYPE T1.\nPROCEDURE DIVISION USING P-PLAIN P-STRONG RETURNING R-STRONG.\n    GOBACK.\nEND PROGRAM CALLEE.\n\nIDENTIFICATION DIVISION.\nPROGRAM-ID. CALLER.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 T1 IS TYPEDEF STRONG PIC 9(4).\n01 T2 IS TYPEDEF STRONG PIC 9(4).\n01 A-PLAIN PIC X(4).\n01 A-UNTYPED PIC 9(4).\n01 A-T2 TYPE T2.\nPROCEDURE DIVISION.\n    CALL 'CALLEE' USING A-PLAIN A-UNTYPED RETURNING A-UNTYPED\n    CALL 'CALLEE' USING A-PLAIN A-T2 RETURNING A-T2\n    STOP RUN.\nEND PROGRAM CALLER.\n",
        &d2023,
    );
    assert!(ok_strong, "{strong_msgs:?}");
    assert!(
        strong_msgs
            .iter()
            .any(|m| m.contains("incompatible STRONG TYPEDEF types"))
    );

    let d_gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let (gnu_msgs, ok_gnu) = compile_messages(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. PGNU.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 PTR USAGE POINTER.\n01 TXT PIC X(4) VALUE 'ABCD'.\nPROCEDURE DIVISION.\n    CALL 'EXTFN' USING BY VALUE PTR BY VALUE TXT BY REFERENCE 123\n    STOP RUN.\n",
        &d_gnu,
    );
    assert!(ok_gnu);
    assert!(gnu_msgs.iter().any(|m| m.contains("BY CONTENT assumed")));
    core::hint::black_box(Ok(()))
}

/// Exercises `layout.rs` section, `SIGN`, `STRONG` `REDEFINES`, `OCCURS`, and `PIC` const edges.
///
/// # Panics
///
/// Panics if expected layout diagnostics are missing.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn verify_layout_section_and_pic_const_expr_edges() -> coblang_common::Result<()> {
    let mut d2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
    d2023.feature_rules.insert(
        FeatureRuleKey::TopLevelOccursClause,
        FeatureDisposition::Warning,
    );

    sweep_sema_interner_caps(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. PREPCAP.\nENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\n    SELECT RF ASSIGN TO 'r.txt'.\nDATA DIVISION.\nFILE SECTION.\nFD RF REPORT IS R1.\n01 RREC PIC X(80).\nREPORT SECTION.\nRD R1.\n01 TYPE DETAIL.\n   02 LINE PLUS 1.\n      03 COL 1 PIC X VALUE 'A'.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        &d2023,
    );

    let (msgs, ok) = compile_messages(
        "IDENTIFICATION DIVISION.\nCLASS-ID. CPROP-TD.\nOBJECT.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 T-NUM IS TYPEDEF PIC 9(4).\n01 P-PROP TYPE T-NUM PROPERTY.\nEND OBJECT.\nEND CLASS CPROP-TD.\n\nIDENTIFICATION DIVISION.\nPROGRAM-ID. PLAY.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 NEGK CONSTANT AS -3.\n01 NEGK2 CONSTANT AS (1 - 4).\n01 K-BAD CONSTANT AS ( + ).\n01 TOP-OCC OCCURS 2 PIC X.\n01 N-ODO PIC 9 VALUE 2.\n01 ODO-GRP.\n   02 BAD-ODO OCCURS 5 TO 5 DEPENDING ON N-ODO PIC X.\n01 SGRP SIGN IS LEADING SEPARATE.\n   02 SA PIC S9(4).\n   02 SB PIC X(4).\n   02 SC PIC S9(4) COMP-3.\n   02 S-TRL PIC S9(4) SIGN IS TRAILING SEPARATE.\n01 T-STR IS TYPEDEF STRONG PIC 9(4).\n01 S-ORIG TYPE T-STR.\n01 S-REDEF REDEFINES S-ORIG PIC X(4).\n01 PRE-IDX PIC 9(4) COMP.\n01 VGRP.\n   02 VTBL OCCURS 3 VARYING PRE-IDX PIC X.\n01 P1 PIC X(UNKA+1).\n01 P2 PIC X(UNKA*2).\n01 P3 PIC X(2*UNKA).\n01 P4 PIC X(NEGK+5).\n01 P5 PIC X(NEGK2+5).\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        &d2023,
    );
    assert!(ok, "{msgs:?}");
    assert!(msgs.iter().any(|m| m.contains("OCCURS")));
    assert!(msgs.iter().any(|m| m.contains("STRONG")));
    core::hint::black_box(Ok(()))
}

/// Exercises `typecheck.rs` and `m8_flow.rs` `SET`, `PERFORM AFTER`, `ALTER`, and `CAPACITY` edges.
///
/// # Panics
///
/// Panics if expected `de-editing`, `ALTER`, or `CAPACITY` diagnostics are missing.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn verify_typecheck_and_m8_flow_edges() -> coblang_common::Result<()> {
    let d74_de = DialectConfig::for_dialect(Dialect::Cobol74);
    let (m74_de, _) = compile_messages(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P74DE.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 NE PIC $99.\n01 N PIC 99.\nPROCEDURE DIVISION.\n    MOVE NE TO N.\n    STOP RUN.\n",
        &d74_de,
    );
    assert!(m74_de.iter().any(|m| m.contains("de-editing")));

    let mut d74 = DialectConfig::for_dialect(Dialect::Cobol74);
    d74.feature_rules
        .insert(FeatureRuleKey::AlterStatement, FeatureDisposition::Error);
    let (m74, _) = compile_messages(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P74.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 I PIC 99.\n01 J PIC 99.\nPROCEDURE DIVISION.\nP0.\n    PERFORM P1 VARYING I FROM 1 BY 1 UNTIL I > 2 AFTER J FROM 1 BY 1 UNTIL J > 2.\n    ALTER P1 TO PROCEED TO P2.\nP1.\n    GO TO P2.\nP2.\n    STOP RUN.\n",
        &d74,
    );
    assert!(
        m74.iter()
            .any(|m| m.contains("ALTER") || m.contains("AFTER"))
    );

    let mut d_nofold = DialectConfig::for_dialect(Dialect::Cobol2023);
    d_nofold.constant_folding = ConstantFoldingMode::Disabled;
    let (_, ok_nf) = compile_messages(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. PNF.\nPROCEDURE DIVISION.\n    IF 1 = 1 CONTINUE END-IF\n    STOP RUN.\n",
        &d_nofold,
    );
    assert!(ok_nf);

    let d2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let (m23, ok23) = compile_messages(
        "IDENTIFICATION DIVISION.\nFUNCTION-ID. EXT-UDF.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 EXT-UDF USAGE FUNCTION-POINTER.\nLINKAGE SECTION.\n01 R PIC 9(4).\nPROCEDURE DIVISION RETURNING R.\n    SET EXT-UDF TO EXT-UDF\n    MOVE 1 TO R\n    GOBACK.\nEND FUNCTION EXT-UDF.\n\nIDENTIFICATION DIVISION.\nPROGRAM-ID. PTC.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY.\n    FUNCTION EXT-UDF.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 U1 PIC U(4).\n01 N PIC 9 VALUE 1.\n01 FP USAGE FUNCTION-POINTER.\n01 IDX USAGE INDEX.\n01 DT-GRP.\n   02 DT OCCURS DYNAMIC CAPACITY IN CAP PIC X.\nPROCEDURE DIVISION.\n    MOVE U1(1:2) TO U1(2:2)\n    IF 1 NOT = 2 CONTINUE END-IF\n    IF (1 = 1) OR (0 = 1) CONTINUE END-IF\n    IF (0 = 1) OR (1 = 1) CONTINUE END-IF\n    IF (0 = 1) OR (N = 1) CONTINUE END-IF\n    IF N = X'FF' CONTINUE END-IF\n    SET FP TO EXT-UDF\n    SET CAP IDX TO 5\n    SET UNDEF-ITEM CAP TO 5\n    SET DT UP BY 1\n    SET CAP DOWN BY 1\n    MOVE 1 TO CAP\n    STOP RUN.\n",
        &d2023,
    );
    assert!(ok23, "{m23:?}");
    assert!(m23.iter().any(|m| m.contains("CAPACITY")));
    core::hint::black_box(Ok(()))
}

/// Exercises `cobol2014.rs` and `m20_xml_json_oo.rs` overload scoring and property getter edges.
///
/// # Panics
///
/// Panics if parsing fails on `FUNCTION-POINTER` or OO overload fixtures.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn verify_cobol2014_and_m20_oo_overload_edges() -> coblang_common::Result<()> {
    let d_gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let (_, ok_gnu) = compile_messages(
        "IDENTIFICATION DIVISION.\nFUNCTION-ID. F1 IS PROTOTYPE.\nDATA DIVISION.\nLINKAGE SECTION.\n01 R PIC 9(4) COMP-5.\nPROCEDURE DIVISION RETURNING R.\nEND FUNCTION F1.\n\nIDENTIFICATION DIVISION.\nPROGRAM-ID. PFP.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY.\n    FUNCTION F1\n    FUNCTION UNK-P1\n    FUNCTION UNK-P2.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 PTR USAGE POINTER.\n01 FP-PLAIN USAGE FUNCTION-POINTER.\n01 FP-A USAGE FUNCTION-POINTER TO F1.\n01 FP-B USAGE FUNCTION-POINTER TO F1.\n01 FP-U1 USAGE FUNCTION-POINTER TO UNK-P1.\n01 FP-U2 USAGE FUNCTION-POINTER TO UNK-P2.\nPROCEDURE DIVISION.\n    SET FP-PLAIN TO PTR\n    SET FP-A TO FP-B\n    SET FP-U1 TO FP-U2\n    STOP RUN.\n",
        &d_gnu,
    );
    assert!(ok_gnu);

    let d2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let (ovl_msgs, ok_ovl) = compile_messages(
        "IDENTIFICATION DIVISION.\nCLASS-ID. BASE-O.\nEND CLASS BASE-O.\n\nIDENTIFICATION DIVISION.\nCLASS-ID. SUB-O INHERITS BASE-O.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY.\n    CLASS BASE-O.\nOBJECT.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 TD-TOP IS TYPEDEF PIC 9(4).\n77 TD-77 IS TYPEDEF PIC 9(4).\n01 OGRP.\n   02 TD-SUB IS TYPEDEF PIC 9(4).\n   02 OFLD PIC 9(4).\n01 P-VAL PIC 9(4) PROPERTY.\nPROCEDURE DIVISION.\nMETHOD-ID. OVL.\nDATA DIVISION.\nLINKAGE SECTION.\n01 P1 PIC X(4).\n01 P2 PIC X(4).\nPROCEDURE DIVISION USING P1 OPTIONAL P2.\n    GOBACK.\nEND METHOD OVL.\nMETHOD-ID. OVL.\nDATA DIVISION.\nLINKAGE SECTION.\n01 P1 PIC A(4).\n01 P2 USAGE OBJECT REFERENCE BASE-O.\nPROCEDURE DIVISION USING OPTIONAL P1 OPTIONAL P2.\n    GOBACK.\nEND METHOD OVL.\nMETHOD-ID. OVL.\nDATA DIVISION.\nLINKAGE SECTION.\n01 P1 PIC 9(4).\n01 P2 USAGE OBJECT REFERENCE ONLY BASE-O.\nPROCEDURE DIVISION USING P1 P2.\n    GOBACK.\nEND METHOD OVL.\nMETHOD-ID. RUNNER.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC 9(4).\nPROCEDURE DIVISION.\n    MOVE SELF::P-VAL TO X\n    INVOKE SELF 'OVL' USING 'ABCD'\n    INVOKE SELF 'OVL' USING OMITTED\n    INVOKE SELF 'OVL' USING 'ABCD' SELF\n    INVOKE SELF 'OVL' USING 1234 SELF\n    INVOKE SELF 'OVL' USING BY VALUE SELF\n    GOBACK.\nEND METHOD RUNNER.\nEND OBJECT.\nEND CLASS SUB-O.\n\nIDENTIFICATION DIVISION.\nPROGRAM-ID. PDYN.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY.\n    CLASS SUB-O.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 DT-GRP.\n   02 DT OCCURS DYNAMIC PIC X.\n01 OBJ USAGE OBJECT REFERENCE SUB-O.\n01 V PIC 9(4).\nPROCEDURE DIVISION.\n    IF 1 = 1 NEXT SENTENCE END-IF.\n    MOVE 'A' TO DT(1).\n    MOVE OBJ::P-VAL TO V.\n    STOP RUN.\n",
        &d2023,
    );
    assert!(ok_ovl, "{ovl_msgs:?}");
    core::hint::black_box(Ok(()))
}

/// Exercises `lower_hir.rs` `OPTIONS. ARITHMETIC`, `ENTER`, `USAGE BIT`, and `>>TURN EC-ALL` edges.
///
/// # Panics
///
/// Panics if parsing fails on any arithmetic, bit, or `EC-ALL` fixture.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn verify_lower_hir_arithmetic_bit_and_ec_all_edges() -> coblang_common::Result<()> {
    let d68 = DialectConfig::for_dialect(Dialect::Cobol68);
    let (_, ok68) = compile_messages(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P68.\nPROCEDURE DIVISION.\n    ENTER COBOL.\n    STOP RUN.\n",
        &d68,
    );
    assert!(ok68);

    let d2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
    for mode in ["STANDARD", "STANDARD-BINARY", "STANDARD-DECIMAL"] {
        let src = format!(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. PARM.\nOPTIONS.\n    ARITHMETIC IS {mode}.\nPROCEDURE DIVISION.\n    STOP RUN.\n"
        );
        let (_, ok_m) = compile_messages(&src, &d2023);
        assert!(ok_m);
    }

    let (bit_msgs, ok_bit) = compile_messages(
        ">>TURN EC-ALL CHECKING ON\nIDENTIFICATION DIVISION.\nFUNCTION-ID. BIT-UDF.\nDATA DIVISION.\nLINKAGE SECTION.\n01 R PIC 1 USAGE BIT.\nPROCEDURE DIVISION RETURNING R.\n    MOVE B'1' TO R\n    GOBACK.\nEND FUNCTION BIT-UDF.\n\nIDENTIFICATION DIVISION.\nCLASS-ID. BIT-CLS.\nOBJECT.\nPROCEDURE DIVISION.\nMETHOD-ID. BM.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 B1 PIC 1 USAGE BIT.\nPROCEDURE DIVISION.\n    IF B1 CONTINUE END-IF\n    IF B1 = SELF CONTINUE END-IF\n    COMPUTE B1 = (B1 B-AND B'1') B-AND B'1'\n    COMPUTE B1 = SELF B-AND B'1'\n    GOBACK.\nEND METHOD BM.\nEND OBJECT.\nEND CLASS BIT-CLS.\n\nIDENTIFICATION DIVISION.\nPROGRAM-ID. PEC.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY.\n    FUNCTION BIT-UDF\n    CLASS BIT-CLS.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 H USAGE ASYNC-HANDLE.\n01 MSG PIC X(8).\n01 CNT PIC 9(4) COMP.\n01 B1 PIC 1(16) USAGE BIT.\n01 X PIC 9 VALUE 1.\n01 OBJ USAGE OBJECT REFERENCE BIT-CLS.\nREPLACE ==Z== BY ==B'101010101'==.\nPROCEDURE DIVISION.\n    MOVE Z TO B1\nREPLACE OFF.\n    IF X = 1 XOR 2 CONTINUE END-IF\n    COMPUTE B1 = B-NOT FUNCTION BIT-UDF()\n    INVOKE OBJ 'BM'\n    CALL 'WORK' ASYNC H\n    CALL 'WORK' ASYNC H NOT ON EXCEPTION CONTINUE END-CALL\n    WAIT FOR H\n    WAIT FOR H ON EXCEPTION CONTINUE END-WAIT\n    WAIT FOR H NOT ON EXCEPTION CONTINUE END-WAIT\n    SEND TO 'PEER' FROM MSG\n    SEND TO 'PEER' FROM MSG NOT ON EXCEPTION CONTINUE END-SEND\n    RECEIVE FROM 'PEER' INTO MSG\n    RECEIVE FROM 'PEER' INTO MSG ON EXCEPTION CONTINUE END-RECEIVE\n    RECEIVE FROM 'PEER' INTO MSG NOT ON EXCEPTION CONTINUE END-RECEIVE\n    MOVE CNT TO CNT\n    STOP RUN.\n",
        &d2023,
    );
    assert!(ok_bit, "{bit_msgs:?}");

    let (fx_msgs, ok_fx) = compile_messages_with_format(
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. PBFX.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       01 B1 PIC 1(4) USAGE BIT.\n       PROCEDURE DIVISION.\n           MOVE B'1\n      -    '0' TO B1.\n           STOP RUN.\n",
        SourceFormat::Fixed,
        &d2023,
    );
    assert!(ok_fx, "{fx_msgs:?}");
    core::hint::black_box(Ok(()))
}
