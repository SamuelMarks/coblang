//! Stage `11I` self-contained branch, line, and function coverage suite for `coblang-sema`
//! subsystem modules (`m13_exceptions`, `m14_fileio`, `m17_charset`, `m18_report`, `m19_screen`,
//! and `m20_xml_json_oo`).

use std::path::Path;

use coblang_common::{CoblangError, Dialect, Result, SourceFormat};
use coblang_diag::{
    AssignClauseDefault, DefaultColSeqMode, DiagnosticSink, DialectConfig, FeatureDisposition,
    RelaxedSyntaxMode, SourceMap, SymbolInterner, WarningPolicy,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

/// Asserts a boolean condition and returns a descriptive [`CoblangError::InvalidCli`] on failure.
///
/// # Arguments
///
/// * `cond` - Condition expected to hold.
/// * `msg` - Diagnostic failure message.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] when `cond` is `false`.
fn ensure_cond(cond: bool, msg: &str) -> Result<()> {
    if cond {
        Ok(())
    } else {
        Err(CoblangError::InvalidCli {
            message: String::from(msg),
        })
    }
}

/// Preprocesses, parses, and lowers free-format COBOL source under `dcfg`, returning the [`DiagnosticSink`].
///
/// # Arguments
///
/// * `file_name` - Logical source filename.
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
///
/// # Errors
///
/// Returns [`CoblangError`] if preprocessing, parsing, or HIR lowering hits a fatal resource limit.
fn lower_free_with_cfg(file_name: &str, src: &str, dcfg: &DialectConfig) -> Result<DiagnosticSink> {
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::CompileDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut wpol = WarningPolicy::new();
    wpol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(wpol, 1000);
    let unit = preprocess_source_file(file_name, Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    if let Ok(grp) = parse_preprocessed_unit(&unit, dcfg, &mut interner, &mut sink) {
        match lower_compilation_group(&grp, dcfg, &mut interner, &mut sink) {
            Ok(_) | Err(CoblangError::SemanticError { .. }) => {}
            Err(other) => return Err(other),
        }
    }
    Ok(sink)
}

/// Covers `m13_exceptions` multi-unit `>>TURN` span bounds, suppressed `DEBUG-ITEM`, and `USE FOR
/// DEBUGGING` dialect labels and dispositions (`Acu` strict/relaxed, `Ibm`, `Archaic`, `Warning`).
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering fails or expected diagnostics are missing.
#[test]
fn m13_turn_debug_item_and_use_for_debugging_dialects() -> Result<()> {
    let multi_turn_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM13U1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 DEBUG-ITEM CONSTANT IS GLOBAL AS 7.
PROCEDURE DIVISION.
    GOBACK.
IDENTIFICATION DIVISION.
PROGRAM-ID. PM13U1SUB.
PROCEDURE DIVISION.
    GOBACK.
END PROGRAM PM13U1SUB.
END PROGRAM PM13U1.

>>TURN EC-ALL CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. PM13U2.
PROCEDURE DIVISION.
    GOBACK.
END PROGRAM PM13U2.
";
    let mut gnu_unres_dbg = DialectConfig::for_dialect(Dialect::Gnu);
    gnu_unres_dbg
        .disabled_registers
        .insert(String::from("DEBUG-ITEM"));
    let sink_multi = lower_free_with_cfg("m13_multi_turn.cob", multi_turn_src, &gnu_unres_dbg)?;
    ensure_cond(
        !sink_multi.has_errors(),
        "expected clean multi-unit TURN lowering",
    )?;

    let c85_cfg = DialectConfig::for_dialect(Dialect::Cobol85);
    let _ignored = lower_free_with_cfg(
        "m13_c85_dbg.cob",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. PC85.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        &c85_cfg,
    )?;

    let acu_dbg_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM13ACU.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. X WITH DEBUGGING MODE.
PROCEDURE DIVISION.
DECLARATIVES.
D-SEC SECTION.
    USE FOR DEBUGGING ON ALL PROCEDURES.
D-PAR.
    CONTINUE.
END DECLARATIVES.
MAIN-SEC SECTION.
P1.
    GOBACK.
";
    let mut acu_strict = DialectConfig::for_dialect(Dialect::Acu);
    acu_strict.relaxed_syntax = RelaxedSyntaxMode::Strict;
    let sink_acu_strict = lower_free_with_cfg("m13_acu_strict.cob", acu_dbg_src, &acu_strict)?;
    ensure_cond(
        sink_acu_strict.has_errors(),
        "expected ACU strict debugging error",
    )?;

    let mut acu_relaxed = DialectConfig::for_dialect(Dialect::Acu);
    acu_relaxed.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    let _ignored = lower_free_with_cfg("m13_acu_relaxed.cob", acu_dbg_src, &acu_relaxed)?;

    for dial in [
        Dialect::Cobol2002,
        Dialect::Cobol2014,
        Dialect::Ibm,
        Dialect::MicroFocus,
        Dialect::Bs2000,
        Dialect::XOpen,
    ] {
        let dcfg = DialectConfig::for_dialect(dial);
        let _ignored = lower_free_with_cfg("m13_dial_lbl.cob", acu_dbg_src, &dcfg)?;
    }

    for disp in [FeatureDisposition::Archaic, FeatureDisposition::Warning] {
        let mut dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        dcfg.feature_rules
            .insert(coblang_diag::FeatureRuleKey::UseForDebugging, disp);
        let _ignored = lower_free_with_cfg("m13_ufd_disp.cob", acu_dbg_src, &dcfg)?;
    }
    Ok(())
}

/// Covers `__wno_dialect` / `Ignore` declarative jump suppression and split `implicit-goback-check`
/// vs `section-exit-check` flow instrumentation.
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering fails unexpectedly.
#[test]
fn m13_declarative_jump_suppression_and_split_flow_checks() -> Result<()> {
    let decl_jump_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM13DJMP.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO 'f1.dat'.
DATA DIVISION.
FILE SECTION.
FD F1.
01 R1 PIC X(4).
PROCEDURE DIVISION.
DECLARATIVES.
D1 SECTION.
    USE AFTER ERROR PROCEDURE ON F1.
DP1.
    GO TO MAIN-P.
END DECLARATIVES.
MAIN-S SECTION.
MAIN-P.
    GOBACK.
";
    let mut wno_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    wno_cfg.driver_flags.set(
        coblang_diag::DriverDialectFlag::SuppressDialectWarnings,
        true,
    );
    let sink_wno = lower_free_with_cfg("m13_wno_decl.cob", decl_jump_src, &wno_cfg)?;
    ensure_cond(
        !sink_wno.has_errors(),
        "expected suppressed declarative jump warning",
    )?;

    let mut ign_decl_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    ign_decl_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ReferenceOutOfDeclaratives,
        FeatureDisposition::Ignore,
    );
    let _ignored = lower_free_with_cfg("m13_ign_decl.cob", decl_jump_src, &ign_decl_cfg)?;

    let flow_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM13FLOW.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-FLG PIC 9 VALUE 1.
PROCEDURE DIVISION.
S1 SECTION.
P1.
    IF WS-FLG = 1
        EXIT SECTION
    END-IF.
    GOBACK.
";
    let mut imp_only = DialectConfig::for_dialect(Dialect::Gnu);
    imp_only.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ImplicitGobackCheck,
        FeatureDisposition::Ok,
    );
    let _ignored = lower_free_with_cfg("m13_imp_only.cob", flow_src, &imp_only)?;

    let mut sec_only = DialectConfig::for_dialect(Dialect::Gnu);
    sec_only.feature_rules.insert(
        coblang_diag::FeatureRuleKey::SectionExitCheck,
        FeatureDisposition::Ok,
    );
    let sink_sec = lower_free_with_cfg("m13_sec_only.cob", flow_src, &sec_only)?;
    ensure_cond(!sink_sec.has_errors(), "expected clean section-exit-check")
}

/// Covers `Cobol2023` standalone `DEBUG-ITEM` ODO remapping across open-ended refmods, subscripts,
/// unary negation, `ALL` table slices, class/sign checks, and negated conditions.
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering fails unexpectedly.
#[test]
fn m13_cobol2023_standalone_debug_odo_remapping() -> Result<()> {
    let iso_odo_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM13ODO.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. X WITH DEBUGGING MODE.
REPOSITORY.
    FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-OUT PIC X(10).
01 WS-SUM PIC S9(6) VALUE 2.
01 WS-GRP.
   05 WS-NUM PIC 9(2) OCCURS 3 VALUE 1.
PROCEDURE DIVISION.
    MOVE DEBUG-LINE(2:) TO WS-OUT.
    MOVE WS-NUM(1) TO WS-SUM.
    COMPUTE WS-SUM = -WS-SUM + SUM(WS-NUM(ALL)).
    IF DEBUG-LINE IS ALPHABETIC
        CONTINUE
    END-IF.
    IF NOT (DEBUG-LINE = SPACES)
        CONTINUE
    END-IF.
    IF WS-SUM IS POSITIVE
        CONTINUE
    END-IF.
    GOBACK.
";
    let mut iso_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    iso_cfg.enable_gcobol_flavor();
    let sink_odo = lower_free_with_cfg("m13_iso_odo.cob", iso_odo_src, &iso_cfg)?;
    ensure_cond(!sink_odo.has_errors(), "expected clean Cobol2023 ODO remap")
}

/// Covers `-farithmetic-osvs` condition/pow hoisting, standard nested negated/binary hoisting,
/// `Cobol2023` float negation under `EC-SIZE-TRUNCATION`, `-fdump-ws`, and `memory-check-pointer`.
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering fails unexpectedly.
#[test]
fn m13_osvs_hoisting_fdump_ws_and_memcheck_pointer() -> Result<()> {
    let iso_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let osvs_src = "
>>TURN EC-SIZE-ZERO-DIVIDE CHECKING ON
>>TURN EC-SIZE-TRUNCATION CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. PM13OSVS.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC S9(4) VALUE 10.
01 WS-B PIC S9(4) VALUE 2.
01 WS-FL USAGE COMP-2.
PROCEDURE DIVISION.
    IF WS-A / WS-B > 1
        CONTINUE
    END-IF.
    IF -(WS-A + WS-B) > 0
        CONTINUE
    END-IF.
    COMPUTE WS-A = (WS-A + 1) ** (-WS-B).
    COMPUTE WS-A = -WS-FL.
    GOBACK.
";
    let mut osvs_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    osvs_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ArithmeticOsvs,
        FeatureDisposition::Ok,
    );
    let sink_osvs = lower_free_with_cfg("m13_osvs.cob", osvs_src, &osvs_cfg)?;
    ensure_cond(!sink_osvs.has_errors(), "expected clean OSVS EC lowering")?;

    let std_hoist_src = "
>>TURN EC-SIZE-ZERO-DIVIDE CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. PM13HOIST.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC S9(4) VALUE 10.
01 WS-B PIC S9(4) VALUE 2.
PROCEDURE DIVISION.
    IF -((WS-A / WS-B) + 1) > 0
        CONTINUE
    END-IF.
    GOBACK.
";
    let gnu_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = lower_free_with_cfg("m13_std_hoist.cob", std_hoist_src, &gnu_cfg)?;
    let _ignored = lower_free_with_cfg("m13_iso_flneg.cob", osvs_src, &iso_cfg)?;

    let dump_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM13DUMP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-KEEP PIC X(8) VALUE 'HELLO'.
LOCAL-STORAGE SECTION.
01 LS-SKIP PIC X(8) VALUE 'SKIP'.
PROCEDURE DIVISION.
    GOBACK.
";
    let mut fdump_ws_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    fdump_ws_cfg
        .dump_divisions_mask
        .enable_scope(coblang_diag::DumpDivisionScope::WorkingStorage);
    let sink_dump = lower_free_with_cfg("m13_fdump_ws.cob", dump_src, &fdump_ws_cfg)?;
    ensure_cond(!sink_dump.has_errors(), "expected clean fdump-ws lowering")?;

    let mut mem_ptr_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    mem_ptr_cfg.memory_check_policy = coblang_diag::MemoryCheckPolicy::PointerOnly;
    let sink_mem = lower_free_with_cfg("m13_mem_ptr.cob", dump_src, &mem_ptr_cfg)?;
    ensure_cond(
        !sink_mem.has_errors(),
        "expected clean memory-check-pointer lowering",
    )
}

/// Covers `proc_div_observes_last_exception` across `COMPUTE` (`expr` and `ON SIZE ERROR`), `IF`,
///
/// `EVALUATE` (`subject` and `WHEN` body), `PERFORM` (`UNTIL`, `FROM`, `BY`), combined/abbreviated
/// conditions, binary `lhs`, and `EXCEPTION-OBJECT` under `Cobol2023`.
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering fails unexpectedly.
#[test]
fn m13_observes_last_exception_ast_walker_branches() -> Result<()> {
    let cases = [
        "COMPUTE WS-N = -WS-N + LENGTH(EXCEPTION-STATUS) + 1.",
        "COMPUTE WS-N = 1 ON SIZE ERROR MOVE EXCEPTION-STATUS TO WS-E END-COMPUTE.",
        "IF EXCEPTION-STATUS = 'A' CONTINUE END-IF.",
        "IF (EXCEPTION-STATUS = 'A') AND (WS-N = 1) CONTINUE END-IF.",
        "IF WS-E = EXCEPTION-STATUS OR 'B' CONTINUE END-IF.",
        "EVALUATE EXCEPTION-STATUS WHEN 'A' CONTINUE END-EVALUATE.",
        "EVALUATE WS-E WHEN 'A' MOVE EXCEPTION-STATUS TO WS-E END-EVALUATE.",
        "PERFORM P-NOP. PERFORM 2 TIMES CONTINUE END-PERFORM. PERFORM UNTIL EXCEPTION-STATUS = 'A' CONTINUE END-PERFORM.",
        "PERFORM VARYING WS-N FROM LENGTH(EXCEPTION-STATUS) BY 1 UNTIL WS-N > 2 CONTINUE END-PERFORM.",
        "PERFORM VARYING WS-N FROM 1 BY LENGTH(EXCEPTION-STATUS) UNTIL WS-N > 2 CONTINUE END-PERFORM.",
        "IF EXCEPTION-OBJECT = NULL CONTINUE END-IF.",
    ];
    let iso_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    for (idx, stmt_txt) in cases.iter().enumerate() {
        let src = format!(
            "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM13OBS{idx}.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-N PIC S9(4) VALUE 1.
01 WS-E PIC X(32).
PROCEDURE DIVISION.
MAIN-P.
    {stmt_txt}
    GOBACK.
P-NOP.
    CONTINUE.
"
        );
        let name = format!("m13_obs_{idx}.cob");
        let sink = lower_free_with_cfg(&name, &src, &iso_cfg)?;
        ensure_cond(!sink.has_errors(), &format!("unexpected error in {name}"))?;
    }
    Ok(())
}

/// Covers `m14_fileio` `ASSIGN DISK FROM`, `VALUE OF FILE-ID`, `78` constant `ASSIGN`, obsolete
/// `I-O-CONTROL`/`SELECT` clauses, and `assign-variable`/`implicit-assign-dynamic-var` dispositions.
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering fails unexpectedly.
#[test]
fn m14_assign_disk_from_value_of_and_assign_dispositions() -> Result<()> {
    let df_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM14DF.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-SYN ASSIGN TO DYNAMIC WS-SYNTH.
    SELECT F-DF-OK ASSIGN TO DISK FROM WS-DECL.
    SELECT F-DF-SYN ASSIGN TO DISK FROM WS-SYNTH.
    SELECT F-DF-UND ASSIGN TO DISK FROM WS-UNDECL.
    SELECT F-DYNC ASSIGN TO DYNAMIC C-PATH.
    SELECT F-C78 ASSIGN TO C-PATH
        LOCK MODE IS MANUAL WITH MASS-UPDATE
        TRACK-AREA IS 1
        COLLATING SEQUENCE FOR NATIONAL IS NATIVE.
    SELECT F-VO1 ASSIGN TO 'vo1.dat'.
    SELECT F-VO2 ASSIGN TO 'vo2.dat'.
    SELECT F-VO3 ASSIGN TO 'vo3.dat'.
I-O-CONTROL.
    MULTIPLE FILE TAPE CONTAINS F-VO1.
DATA DIVISION.
FILE SECTION.
FD F-SYN. 01 R-SYN PIC X(4).
FD F-DF-OK. 01 R-DF1 PIC X(4).
FD F-DF-SYN. 01 R-DF2 PIC X(4).
FD F-DF-UND. 01 R-DF3 PIC X(4).
FD F-DYNC. 01 R-DYNC PIC X(4).
FD F-C78. 01 R-C78 PIC X(4).
FD F-VO1 VALUE OF FILE-ID IS 'lit.dat'. 01 R-VO1 PIC X(4).
FD F-VO2 VALUE OF FILE-ID IS WS-DECL. 01 R-VO2 PIC X(4).
FD F-VO3 VALUE OF FILE-ID IS WS-IMP-VO. 01 R-VO3 PIC X(4).
WORKING-STORAGE SECTION.
78 C-PATH VALUE 'const.dat'.
01 WS-DECL PIC X(32) VALUE 'ok.dat'.
PROCEDURE DIVISION.
    GOBACK.
";
    let mut dyn_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    dyn_cfg.assign_clause = AssignClauseDefault::Dynamic;
    dyn_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::AssignVariable,
        FeatureDisposition::Ok,
    );
    let sink_df = lower_free_with_cfg("m14_df_vo.cob", df_src, &dyn_cfg)?;
    ensure_cond(
        sink_df.has_errors(),
        "expected undefined error on undeclared/synthesized DISK FROM",
    )?;

    let mut strict_asn_cfg = dyn_cfg;
    strict_asn_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::AssignVariable,
        FeatureDisposition::Error,
    );
    strict_asn_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ImplicitAssignDynamicVar,
        FeatureDisposition::Error,
    );
    let strict_asn_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM14SASN.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-VAR ASSIGN TO WS-DECL.
    SELECT F-DYN ASSIGN TO DYNAMIC WS-IMP-ERR.
DATA DIVISION.
FILE SECTION.
FD F-VAR. 01 R-VAR PIC X(4).
FD F-DYN. 01 R-DYN PIC X(4).
WORKING-STORAGE SECTION.
01 WS-DECL PIC X(16).
PROCEDURE DIVISION.
    GOBACK.
";
    let sink_sasn = lower_free_with_cfg("m14_strict_asn.cob", strict_asn_src, &strict_asn_cfg)?;
    ensure_cond(sink_sasn.has_errors(), "expected assign-variable errors")
}

/// Covers missing `SELECT`/`FD` sentinels, non-obsolete `LABEL`/`DATA RECORDS`, `EXTERNAL` file
/// `PASSWORD` checks, and `RECORDING MODE U` validation.
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering fails unexpectedly.
#[test]
fn m14_missing_sentinels_external_password_and_recording_mode() -> Result<()> {
    let mut dyn_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    dyn_cfg.assign_clause = AssignClauseDefault::Dynamic;
    let miss_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM14MISS.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT.
DATA DIVISION.
FILE SECTION.
FD.
01 R1 PIC X(4).
PROCEDURE DIVISION.
    GOBACK.
";
    let _ignored = lower_free_with_cfg("m14_miss_sel_fd.cob", miss_src, &dyn_cfg)?;

    let ibm_lbl_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM14IBM.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-IBM ASSIGN TO 'ibm.dat'.
DATA DIVISION.
FILE SECTION.
FD F-IBM LABEL RECORDS ARE STANDARD DATA RECORDS ARE R-IBM.
01 R-IBM PIC X(8).
PROCEDURE DIVISION.
    GOBACK.
";
    let iso_cfg = DialectConfig::for_dialect(Dialect::Ibm);
    let sink_ibm = lower_free_with_cfg("m14_ibm_lbl.cob", ibm_lbl_src, &iso_cfg)?;
    ensure_cond(!sink_ibm.has_errors(), "expected clean LABEL/DATA RECORDS")?;

    let pw_rm_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM14PWRM.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-EXT ASSIGN TO 'ext.dat'
        PASSWORD IS PW-UNDECL
        PASSWORD IS PW-EXT
        PASSWORD IS PW-LOC.
    SELECT F-RM-SEQ ASSIGN TO 'rms.dat' ORGANIZATION IS SEQUENTIAL.
    SELECT F-RM-LS ASSIGN TO 'rml.dat' ORGANIZATION IS LINE SEQUENTIAL.
DATA DIVISION.
FILE SECTION.
FD F-EXT IS EXTERNAL. 01 R-EXT PIC X(8).
FD F-RM-SEQ RECORDING MODE IS U. 01 R-RMS PIC X(8).
FD F-RM-LS RECORDING MODE IS U. 01 R-RML PIC X(8).
WORKING-STORAGE SECTION.
01 PW-EXT IS EXTERNAL PIC X(8).
01 PW-LOC PIC X(8).
PROCEDURE DIVISION.
    GOBACK.
";
    let sink_pw = lower_free_with_cfg("m14_pw_rm.cob", pw_rm_src, &dyn_cfg)?;
    ensure_cond(
        sink_pw.has_errors(),
        "expected external password / recording mode diagnostics",
    )
}

/// Covers `m14_fileio` `__wunsupported_explicit` / `__has_callfh`, `DATA DIVISION`-less `SELECT`,
/// `__file-format-mf` / `__file-format-gc`, and all `RECORD DELIMITER` combinations.
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering fails unexpectedly.
#[test]
fn m14_callfh_nodata_formats_and_record_delimiters() -> Result<()> {
    let idx_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM14CFH.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-IDX ASSIGN TO 'idx.dat'
        ORGANIZATION IS INDEXED
        RECORD KEY IS R-KEY.
DATA DIVISION.
FILE SECTION.
FD F-IDX.
01 R-IDX.
   05 R-KEY PIC X(4).
PROCEDURE DIVISION.
    GOBACK.
";
    let mut unsup_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    unsup_cfg.driver_flags.set(
        coblang_diag::DriverDialectFlag::ExplicitWarnUnsupported,
        true,
    );
    let _ignored = lower_free_with_cfg("m14_unsup_no_cfh.cob", idx_src, &unsup_cfg)?;

    unsup_cfg
        .driver_flags
        .set(coblang_diag::DriverDialectFlag::HasCallfh, true);
    let _ignored = lower_free_with_cfg("m14_unsup_with_cfh.cob", idx_src, &unsup_cfg)?;

    let nodata_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM14NODAT.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-ND ASSIGN TO 'nd.dat'.
PROCEDURE DIVISION.
    GOBACK.
";
    let gnu_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = lower_free_with_cfg("m14_nodata.cob", nodata_src, &gnu_cfg)?;

    let mut mf_fmt_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    mf_fmt_cfg.file_format_profile = coblang_diag::FileFormatProfile::MicroFocus;
    let _ignored = lower_free_with_cfg("m14_fmt_mf.cob", idx_src, &mf_fmt_cfg)?;

    let mut gc_fmt_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    gc_fmt_cfg.file_format_profile = coblang_diag::FileFormatProfile::GcIsam;
    let _ignored = lower_free_with_cfg("m14_fmt_gc.cob", idx_src, &gc_fmt_cfg)?;

    let delim_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM14DELIM.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-LS-FIX ASSIGN TO 'd1' ORGANIZATION IS SEQUENTIAL RECORD DELIMITER IS LINE-SEQUENTIAL.
    SELECT F-LS-VAR ASSIGN TO 'd2' ORGANIZATION IS SEQUENTIAL RECORD DELIMITER IS LINE-SEQUENTIAL.
    SELECT F-LS-NOFD ASSIGN TO 'd3' ORGANIZATION IS SEQUENTIAL RECORD DELIMITER IS LINE-SEQUENTIAL.
    SELECT F-PRE-IDX ASSIGN TO 'd4' RECORD DELIMITER IS LINE-SEQUENTIAL ORGANIZATION IS INDEXED RECORD KEY IS K4.
    SELECT F-POST-IDX ASSIGN TO 'd5' ORGANIZATION IS INDEXED RECORD DELIMITER IS LINE-SEQUENTIAL RECORD KEY IS K5.
    SELECT F-BIN-SEQ ASSIGN TO 'd6' ORGANIZATION IS SEQUENTIAL RECORD DELIMITER IS BINARY-SEQUENTIAL.
    SELECT F-BIN-IDX ASSIGN TO 'd7' ORGANIZATION IS INDEXED RECORD DELIMITER IS BINARY-SEQUENTIAL RECORD KEY IS K7.
    SELECT F-ST1-SEQ ASSIGN TO 'd8' ORGANIZATION IS SEQUENTIAL RECORD DELIMITER IS STANDARD-1.
    SELECT F-ST1-IDX ASSIGN TO 'd9' ORGANIZATION IS INDEXED RECORD DELIMITER IS STANDARD-1 RECORD KEY IS K9.
    SELECT F-CUS-SEQ ASSIGN TO 'd10' ORGANIZATION IS SEQUENTIAL RECORD DELIMITER IS CUSTOM-DELIM.
    SELECT F-CUS-IDX ASSIGN TO 'd11' ORGANIZATION IS INDEXED RECORD DELIMITER IS CUSTOM-DELIM RECORD KEY IS K11.
DATA DIVISION.
FILE SECTION.
FD F-LS-FIX.
01 R1 PIC X(8).
FD F-LS-VAR RECORD IS VARYING IN SIZE FROM 4 TO 8 CHARACTERS.
01 R2 PIC X(8).
FD F-PRE-IDX.
01 R4. 05 K4 PIC X(4).
FD F-POST-IDX.
01 R5. 05 K5 PIC X(4).
FD F-BIN-SEQ.
01 R6 PIC X(8).
FD F-BIN-IDX.
01 R7. 05 K7 PIC X(4).
FD F-ST1-SEQ.
01 R8 PIC X(8).
FD F-ST1-IDX.
01 R9. 05 K9 PIC X(4).
FD F-CUS-SEQ.
01 R10 PIC X(8).
FD F-CUS-IDX.
01 R11. 05 K11 PIC X(4).
PROCEDURE DIVISION.
    GOBACK.
";
    for _ in 0..24 {
        let _ignored = lower_free_with_cfg("m14_delims.cob", delim_src, &gnu_cfg)?;
    }
    let sink_delim = lower_free_with_cfg("m14_delims.cob", delim_src, &gnu_cfg)?;
    ensure_cond(
        sink_delim.has_errors(),
        "expected diagnostics on invalid RECORD DELIMITER combinations",
    )
}

/// Covers `m14_fileio` `CODE-SET ... FOR`, invalid primary/alternate split keys, per-key
/// `COLLATING SEQUENCE OF`, and `DefaultColSeqMode::Ebcdic`.
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering fails unexpectedly.
#[test]
fn m14_codeset_for_items_split_keys_and_key_collation() -> Result<()> {
    let cs_col_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM14CSCOL.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    ALPHABET ALPHA-EBC IS EBCDIC
    ALPHABET ALPHA-NAT IS NATIVE.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-CS ASSIGN TO 'cs.dat'.
    SELECT F-BADK ASSIGN TO 'bk.dat'
        ORGANIZATION IS INDEXED
        RECORD KEY IS PK-SPLIT = WS-SUB-K, WS-01-K, CS-REC1
        ALTERNATE RECORD KEY IS AK-SPLIT = WS-SUB-K, WS-01-K, CS-REC1.
    SELECT F-COL ASSIGN TO 'col.dat'
        ORGANIZATION IS INDEXED
        RECORD KEY IS PK-NUM
        ALTERNATE RECORD KEY IS AK-SP = AK-S1, AK-S2
        ALTERNATE RECORD KEY IS AK-AL
        ALTERNATE RECORD KEY IS AK-UNK
        ALTERNATE RECORD KEY IS AK-UND
        COLLATING SEQUENCE IS EBCDIC
        COLLATING SEQUENCE OF PK-NUM IS ALPHA-NAT
        COLLATING SEQUENCE OF AK-SP IS EBCDIC
        COLLATING SEQUENCE OF AK-AL IS ASCII
        COLLATING SEQUENCE OF AK-UNK IS UNKNOWN-ALPHA
        COLLATING SEQUENCE OF AK-UND IS UNKNOWN-ALPHA
        COLLATING SEQUENCE OF NO-SUCH-KEY IS EBCDIC.
    SELECT F-COL2 ASSIGN TO 'col2.dat'
        ORGANIZATION IS INDEXED
        RECORD KEY IS PK-SP2 = PK2-S1, PK2-S2
        COLLATING SEQUENCE OF PK-SP2 IS NATIVE.
DATA DIVISION.
FILE SECTION.
FD F-CS CODE-SET IS ALPHA-EBC FOR NO-SUCH-ITEM, CS-REC1, WS-SUB-K, CS-F1, CS-F2.
01 CS-REC1. 05 CS-F1 PIC X(4).
01 CS-REC2. 05 CS-F2 PIC X(4).
FD F-BADK. 01 BK-REC PIC X(8).
FD F-COL RECORD IS VARYING IN SIZE FROM 16 TO 32 CHARACTERS.
01 COL-REC.
   05 PK-NUM PIC 9(4).
   05 AK-S1 PIC X(2).
   05 AK-S2 PIC X(2).
   05 AK-AL PIC X(4).
   05 AK-UNK PIC X(2).
FD F-COL2.
01 COL2-REC. 05 PK2-S1 PIC X(2). 05 PK2-S2 PIC X(2).
WORKING-STORAGE SECTION.
01 WS-01-K PIC X(4).
01 WS-GRP. 05 WS-SUB-K PIC X(4).
PROCEDURE DIVISION.
    READ UNDECL-FILE INTO WS-01-K KEY IS WS-SUB-K END-READ.
    GOBACK.
";
    let mut ebc_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    ebc_cfg.default_file_colseq = DefaultColSeqMode::Ebcdic;
    for _ in 0..9 {
        let _ignored = lower_free_with_cfg("m14_cs_col.cob", cs_col_src, &ebc_cfg)?;
    }
    let sink_cs = lower_free_with_cfg("m14_cs_col.cob", cs_col_src, &ebc_cfg)?;
    ensure_cond(
        sink_cs.has_errors(),
        "expected diagnostics on invalid CODE-SET/keys/undeclared READ",
    )
}

/// Covers `START` on report vs sequential files, plus `READ`, `DELETE FILE`, and `UNLOCK` on
/// undeclared files.
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering fails unexpectedly.
#[test]
fn m14_report_start_and_undeclared_file_verbs() -> Result<()> {
    let rpt_start_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM14RPTS.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-RPT ASSIGN TO 'rpt.txt'.
    SELECT F-SEQ ASSIGN TO 'seq.txt' ORGANIZATION IS SEQUENTIAL.
DATA DIVISION.
FILE SECTION.
FD F-RPT REPORT IS R1.
FD F-SEQ.
01 R-SEQ PIC X(4).
WORKING-STORAGE SECTION.
01 WS-B PIC X(4).
REPORT SECTION.
RD R1.
01 TYPE IS DETAIL LINE 1.
   05 COLUMN 1 PIC X(4) VALUE 'TEST'.
PROCEDURE DIVISION.
    START F-RPT END-START.
    START F-SEQ END-START.
    READ UNDECL-R INTO WS-B KEY IS WS-B END-READ.
    READ F-SEQ END-READ.
    DELETE FILE UNDECL-DEL END-DELETE.
    UNLOCK UNDECL-UNL.
    GOBACK.
";
    let gnu_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    for _ in 0..20 {
        let _ignored = lower_free_with_cfg("m14_rpt_start.cob", rpt_start_src, &gnu_cfg)?;
    }
    Ok(())
}

/// Covers `S-`/`s-`/`AS-` external prefixes, `Dynamic`/`External`/`MicroFocus` assign defaults,
/// duplicate `FD`, `LINAGE`, `SAME RECORD AREA`, `EBCDIC` prog colseq, and `DECLARATIVES` `INPUT`.
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering fails unexpectedly.
#[test]
fn m14_assign_prefixes_linage_same_area_and_declaratives() -> Result<()> {
    let assign_modes_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM14ASNM.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
OBJECT-COMPUTER. X PROGRAM COLLATING SEQUENCE IS EBCDIC.
SPECIAL-NAMES.
    ALPHABET ALPHA-ID IS NATIVE.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-S1 ASSIGN TO S-EXT.
    SELECT F-S2 ASSIGN TO s-low.
    SELECT F-AS ASSIGN TO AS-EXT.
    SELECT F-IMP ASSIGN TO WS-AUTO-IMP.
    SELECT F-DUP ASSIGN TO 'dup.dat'.
    SELECT F-LIN ASSIGN TO 'lin.dat'.
    SELECT F-CS-BAD ASSIGN TO 'csb.dat' COLLATING SEQUENCE IS NO-SUCH-COL.
    SELECT F-CS-ID ASSIGN TO 'csi.dat'.
    SELECT F-NREC1 ASSIGN TO 'nr1.dat'.
    SELECT F-NREC2 ASSIGN TO 'nr2.dat'.
I-O-CONTROL.
    SAME RECORD AREA FOR NO-SUCH-F1, NO-SUCH-F2.
    SAME RECORD AREA FOR F-NREC1, F-NREC2.
DATA DIVISION.
FILE SECTION.
FD F-S1. 01 RS1 PIC X(4).
FD F-S2. 01 RS2 PIC X(4).
FD F-AS. 01 RAS PIC X(4).
FD F-IMP. 01 RIMP PIC X(4).
FD F-DUP. 01 RDUP1 PIC X(4).
FD F-DUP. 01 RDUP2 PIC X(4).
FD F-LIN LINAGE IS 40 LINES. 01 RLIN PIC X(8).
FD F-CS-BAD CODE-SET IS NO-SUCH-ALPHA. 01 RCSB PIC X(4).
FD F-CS-ID CODE-SET IS ALPHA-ID. 01 RCSI PIC X(4).
FD F-NREC1.
FD F-NREC2.
PROCEDURE DIVISION.
DECLARATIVES.
D-OPEN SECTION.
    USE AFTER ERROR PROCEDURE ON INPUT UNDECL-DECL-F.
D-OPEN-P.
    CONTINUE.
END DECLARATIVES.
MAIN-S SECTION.
MAIN-P.
    GOBACK.
";
    for mode in [
        AssignClauseDefault::Dynamic,
        AssignClauseDefault::External,
        AssignClauseDefault::MicroFocus,
    ] {
        let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
        cfg.assign_clause = mode;
        let _ignored = lower_free_with_cfg("m14_asnm.cob", assign_modes_src, &cfg)?;
    }
    Ok(())
}

/// Covers key/organization cross-checks (`RELATIVE KEY`/`RECORD KEY`/`ALTERNATE RECORD KEY`),
/// `LOCK MODE` fallback keys, and `RECORD CONTAINS` framing bounds.
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering fails unexpectedly.
#[test]
fn m14_organization_key_rules_and_record_contains_bounds() -> Result<()> {
    let mut dyn_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    dyn_cfg.assign_clause = AssignClauseDefault::Dynamic;
    let org_bounds_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM14ORGB.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-SRK1 ASSIGN TO 'o1' RELATIVE KEY IS WS-RK.
    SELECT F-SRK2 ASSIGN TO 'o2' RELATIVE KEY IS WS-RK.
    SELECT F-SEK ASSIGN TO 'o3' RECORD KEY IS R-SEK.
    SELECT F-SEA ASSIGN TO 'o4' ALTERNATE RECORD KEY IS R-SEA.
    SELECT F-IRK ASSIGN TO 'o5' ORGANIZATION IS INDEXED RELATIVE KEY IS WS-RK.
    SELECT F-ILK ASSIGN TO 'o6' ORGANIZATION IS INDEXED LOCK MODE IS MANUAL.
    SELECT F-RRK ASSIGN TO 'o7' ORGANIZATION IS RELATIVE ACCESS MODE IS RANDOM RECORD KEY IS R-RRK.
    SELECT F-RC1 ASSIGN TO 'o8'.
    SELECT F-RC2 ASSIGN TO 'o9'.
    SELECT F-RC3 ASSIGN TO 'o10'.
    SELECT F-KB ASSIGN TO 'o11'
        ORGANIZATION IS INDEXED
        RECORD KEY IS KB-NUM
        COLLATING SEQUENCE IS EBCDIC.
DATA DIVISION.
FILE SECTION.
FD F-SRK1. 01 RSRK1 PIC X(4).
FD F-SEK. 01 RSEK. 05 R-SEK PIC X(4).
FD F-SEA. 01 RSEA. 05 R-SEA PIC X(4).
FD F-IRK. 01 RIRK PIC X(4).
FD F-ILK. 01 RILK. 05 R-ILSUB PIC X(4).
FD F-RRK. 01 RRRK. 05 R-RRK PIC X(4).
FD F-RC1 RECORD CONTAINS 10 TO 5 CHARACTERS. 01 RRC1 PIC X(8).
FD F-RC2 RECORD CONTAINS 4 TO 8 CHARACTERS. 01 RRC2A PIC X(4). 01 RRC2B PIC X(8).
FD F-RC3 RECORD CONTAINS 0 CHARACTERS. 01 RRC3 PIC X(4).
FD F-KB RECORD IS VARYING IN SIZE FROM 2 TO 8 CHARACTERS.
01 RKB.
   05 KB-NUM PIC 9(4).
   05 KB-PAD PIC X(4).
WORKING-STORAGE SECTION.
01 WS-RK PIC 9(4).
PROCEDURE DIVISION.
    GOBACK.
";
    let sink = lower_free_with_cfg("m14_org_bounds.cob", org_bounds_src, &dyn_cfg)?;
    ensure_cond(
        sink.has_errors(),
        "expected invalid key/record-contains diagnostics",
    )
}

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

/// Exercises `CONSTANT SECTION` write-rejection across `COBOL-61`/`65` verbs, `SIZE`/`PIC` cross-checks,
/// and `ACTUAL KEY` + `SEEK` error/success branches.
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering fails unexpectedly.
fn verify_cobol61_65_constant_mutations_and_seek_sema() -> Result<()> {
    let d61 = DialectConfig::for_dialect(Dialect::Cobol61);
    let s_mut = lower_free_with_cfg(
        "c61_const_mut.cob",
        "
IDENTIFICATION DIVISION.
PROGRAM-ID. C61MUT.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO 'f1.dat'.
DATA DIVISION.
FILE SECTION.
FD F1.
01 R1 SIZE 4.
WORKING-STORAGE SECTION.
01 NO-SZ SIGNED.
01 ZERO-SZ SIZE 0.
01 W1 SIZE 4 DIGITS VALUE 1.
CONSTANT SECTION.
01 K-GRP.
   05 K1 SIZE 4 DIGITS VALUE 5.
   05 K2 SIZE 4 CHARACTERS VALUE 'ABCD'.
66 KR RENAMES K1.
PROCEDURE DIVISION.
P1.
    MOVE 1 TO K1.
    ADD 1 TO K1 GIVING KR.
    SUBTRACT 1 FROM K1 GIVING KR.
    MULTIPLY 2 BY K1 GIVING KR.
    DIVIDE 2 INTO K1 GIVING KR REMAINDER K1.
    COMPUTE K1 EQUALS 3.
    ACCEPT K2.
    EXAMINE K2 REPLACING ALL 'A' BY 'B'.
    READ F1 INTO K2.
    PERFORM P2 VARYING K1 FROM 1 BY 1 UNTIL K1 = 3.
P2.
    STOP RUN.
",
        &d61,
    )?;
    ensure_cond(
        s_mut.error_count() >= 12,
        "expected CONSTANT SECTION mutation and missing LABEL RECORDS errors",
    )?;

    let d65 = DialectConfig::for_dialect(Dialect::Cobol65);
    let s65_mut2 = lower_free_with_cfg(
        "c65_more_mut.cob",
        "
IDENTIFICATION DIVISION.
PROGRAM-ID. C65MUT2.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-OK ASSIGN 'ok.dat' ACCESS RANDOM ACTUAL KEY IS AK-OK.
    SELECT F-BAD1 ASSIGN 'b1.dat' ACCESS RANDOM ACTUAL KEY IS R-KEY.
    SELECT F-BAD2 ASSIGN 'b2.dat' ACCESS RANDOM ACTUAL KEY IS AK-TXT.
    SELECT SF1 ASSIGN 'sf.dat'.
DATA DIVISION.
FILE SECTION.
FD F-OK LABEL RECORDS STANDARD.
01 R-OK PIC X(4).
FD F-BAD1 LABEL RECORDS STANDARD.
01 R-BAD1.
   05 R-KEY PIC 99.
FD F-BAD2 LABEL RECORDS STANDARD.
01 R-BAD2 PIC X(4).
SD SF1.
01 SR1 PIC X(4).
WORKING-STORAGE SECTION.
01 AK-OK PIC 99 SIZE IS 2 DIGITS CLASS IS NUMERIC SIGNED POINT LEFT 0.
01 AK-TXT PIC XX SIZE IS 2 CHARACTERS CLASS IS ALPHANUMERIC.
01 C1-BAD1 PIC 999 SIZE IS 2 DIGITS CLASS IS ALPHABETIC POINT LEFT 1.
01 C1-BAD2 PIC X(2) SIZE IS 4 CHARACTERS SIGNED.
01 C1-BAD3 PIC 9V99 POINT LEFT 1.
01 C1-OK2 PIC 99 POINT RIGHT 1.
01 C1-OK3 PIC A(2) SIZE 2 CLASS ALPHABETIC.
CONSTANT SECTION.
01 K-IDX USAGE INDEX.
01 K-STR PIC X(4) VALUE 'ABCD'.
01 K-NUM PIC 99 VALUE 1.
PROCEDURE DIVISION.
    SET K-IDX TO 1.
    SET K-IDX UP BY 1.
    SEEK F-OK RECORD.
    SEEK UNDEF-FILE RECORD.
    SEEK AK-OK RECORD.
    SEEK SF1 RECORD.
    STOP RUN.
",
        &d65,
    )?;
    ensure_cond(
        s65_mut2.error_count() >= 8,
        "expected COBOL-61/65 cross-check & SEEK errors",
    )
}

/// Exercises `CONSTANT SECTION` write-rejection on modern string/call/loop verbs and era-specific
/// obsolete file-clause diagnostics in `COBOL-74` and `COBOL-85`.
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering fails unexpectedly.
fn verify_modern_constant_mutations_and_obsolete_file_clauses() -> Result<()> {
    let mut d_modern = DialectConfig::for_dialect(Dialect::Gnu);
    d_modern.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ConstantSection,
        FeatureDisposition::Ok,
    );
    let s_mod_mut = lower_free_with_cfg(
        "gnu_const_mut.cob",
        "
IDENTIFICATION DIVISION.
PROGRAM-ID. GMUT.
DATA DIVISION.
CONSTANT SECTION.
01 K-S PIC X(4) VALUE 'A,B'.
01 K-N PIC 99 VALUE 1.
PROCEDURE DIVISION.
    INITIALIZE K-S.
    INSPECT K-S TALLYING K-N FOR ALL 'A' REPLACING ALL 'A' BY 'B'.
    STRING 'X' DELIMITED BY SIZE INTO K-S WITH POINTER K-N.
    UNSTRING 'A,B' DELIMITED BY ',' INTO K-S DELIMITER IN K-S COUNT IN K-N WITH POINTER K-N TALLYING IN K-N.
    TRANSFORM K-S FROM 'A' TO 'B'.
    CALL 'SUB' USING BY REFERENCE K-S BY CONTENT K-N RETURNING K-N.
    PERFORM VARYING K-N FROM 1 BY 1 UNTIL K-N = 2
        CONTINUE
    END-PERFORM.
    STOP RUN.
",
        &d_modern,
    )?;
    ensure_cond(
        s_mod_mut.error_count() >= 10,
        "expected STRING/UNSTRING/INSPECT/CALL/PERFORM CONSTANT SECTION errors",
    )?;

    let d74 = DialectConfig::for_dialect(Dialect::Cobol74);
    let s74_obs = lower_free_with_cfg(
        "c74_flim_ak.cob",
        "
IDENTIFICATION DIVISION.
PROGRAM-ID. C74FL.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN 'a.dat' FILE-LIMIT IS 1 THRU 5 ACTUAL KEY IS K1.
    SELECT F-RPT ASSIGN 'r.dat'.
DATA DIVISION.
FILE SECTION.
FD F1 LABEL RECORDS STANDARD.
01 R1 PIC X(4).
FD F-RPT REPORT IS RP1.
WORKING-STORAGE SECTION.
01 K1 PIC 99.
REPORT SECTION.
RD RP1 PAGE LIMIT 20.
01 RL TYPE DETAIL LINE PLUS 1.
   05 COLUMN 1 PIC X VALUE 'A'.
PROCEDURE DIVISION.
    STOP RUN.
",
        &d74,
    )?;
    ensure_cond(
        s74_obs.error_count() >= 2,
        "expected FILE-LIMIT & ACTUAL KEY rejected in COBOL-74",
    )?;

    let d85 = DialectConfig::for_dialect(Dialect::Cobol85);
    let s85_obs = lower_free_with_cfg(
        "c85_vo.cob",
        "
IDENTIFICATION DIVISION.
PROGRAM-ID. C85VO.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN 'a.dat' TRACK-AREA IS 10.
I-O-CONTROL.
    MULTIPLE FILE TAPE CONTAINS F1.
DATA DIVISION.
FILE SECTION.
FD F1 VALUE OF FILE-ID IS 'a.dat' OWNER IS WS-OWN.
01 R1 PIC X(4).
WORKING-STORAGE SECTION.
01 WS-OWN PIC X(4) VALUE 'ROOT'.
PROCEDURE DIVISION.
    STOP RUN.
",
        &d85,
    )?;
    ensure_cond(
        s85_obs.warning_count() >= 2,
        "expected COBOL-85 obsolete warnings",
    )
}
