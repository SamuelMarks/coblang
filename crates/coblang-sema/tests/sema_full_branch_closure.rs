//! Targeted 100.00% function, line, and branch coverage suite for `coblang-sema`
//! (`intrinsics`, `layout`, `lower_hir`, `m13_exceptions`, `m14_fileio`, `m17_charset`,
//! `m19_screen`, `m20_xml_json_oo`, `special_names_hir`, `symbols`, and `typecheck`).

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::Path;

use coblang_common::{CoblangError, Dialect, Result, SourceFormat};
use coblang_diag::{
    DiagnosticSink, DialectConfig, FeatureDisposition, InternalCharsetMode, SourceMap,
    SymbolInterner, WarningPolicy,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::{lower_compilation_group, m17_charset::hp_octal_bytes_to_u128};
use coblang_syntax::{
    ast::{CompilationUnit, Stmt},
    parse_preprocessed_unit,
};

/// Preprocesses, parses, and lowers `src` under `dcfg` in free format, ignoring semantic hard errors.
///
/// # Arguments
///
/// * `file_name` - Logical source filename.
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
///
/// # Errors
///
/// Propagates warning-policy, preprocessor, or parser resource errors.
fn run_free_sema(file_name: &str, src: &str, dcfg: &DialectConfig) -> Result<DiagnosticSink> {
    let mut wpol = WarningPolicy::new();
    wpol.apply_cli_flag("-Wall")?;
    wpol.apply_cli_flag("-Wextra")?;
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
    let mut sink = DiagnosticSink::new(wpol, 512);
    let unit = preprocess_source_file(file_name, Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let grp = parse_preprocessed_unit(&unit, dcfg, &mut interner, &mut sink)?;
    let _ignored = lower_compilation_group(&grp, dcfg, &mut interner, &mut sink);
    Ok(sink)
}

/// Verifies `cond`, returning an [`CoblangError::InvalidCli`] failure when `false`.
///
/// # Arguments
///
/// * `cond` - Expected boolean predicate.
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

/// Covers `intrinsics.rs` (`FUNCTION-ID` ODO group `RETURNING` item and EBCDIC `FIND-STRING`/`SUBSTITUTE`).
///
/// # Errors
///
/// Propagates preprocessing, parsing, or assertion errors.
#[test]
fn cover_intrinsics_odo_return_and_ebcdic_find_substitute() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let sink_odo = run_free_sema(
        "udf_odo_ret.cob",
        "IDENTIFICATION DIVISION.\n\
         FUNCTION-ID. F-ODO-RET.\n\
         DATA DIVISION.\n\
         WORKING-STORAGE SECTION.\n\
         01 WS-CNT PIC 99 VALUE 2.\n\
         LINKAGE SECTION.\n\
         01 RET-GRP.\n\
            05 RET-ELEM PIC X OCCURS 1 TO 5 TIMES DEPENDING ON WS-CNT.\n\
         PROCEDURE DIVISION RETURNING RET-GRP.\n\
             GOBACK.\n\
         END FUNCTION F-ODO-RET.\n",
        &gnu,
    )?;
    ensure_ok(sink_odo.error_count() == 0, "expected clean ODO UDF return")?;

    let mut ebcdic = DialectConfig::for_dialect(Dialect::Gnu);
    ebcdic.internal_charset = InternalCharsetMode::Ebcdic;
    let sink_eb = run_free_sema(
        "ebcdic_find_sub.cob",
        "IDENTIFICATION DIVISION.\n\
         PROGRAM-ID. EB-FIND.\n\
         DATA DIVISION.\n\
         WORKING-STORAGE SECTION.\n\
         01 WS-N PIC 9(4).\n\
         01 WS-X PIC X(10).\n\
         PROCEDURE DIVISION.\n\
             MOVE FUNCTION LENGTH(\"ABC\") TO WS-N.\n\
             MOVE FUNCTION FIND-STRING(\"ABCABC\" \"B\" START AFTER 1) TO WS-N.\n\
             MOVE FUNCTION SUBSTITUTE(\"ABC\" \"B\" \"Z\") TO WS-X.\n\
             STOP RUN.\n",
        &ebcdic,
    )?;
    ensure_ok(
        sink_eb.error_count() == 0,
        "expected clean EBCDIC intrinsics",
    )
}

/// Covers `m13_exceptions.rs` duplicate file token in `>>TURN`, `special_names_hir.rs` `X"..."` alphabet,
/// `m19_screen.rs` `COLOR`/`CONTROL` clauses, and `symbols.rs` section/program-name collision check.
///
/// # Errors
///
/// Propagates preprocessing, parsing, or assertion errors.
#[test]
fn cover_m13_special_names_screen_and_symbols_gaps() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = run_free_sema(
        "m13_sn_scr.cob",
        "IDENTIFICATION DIVISION.\n\
         PROGRAM-ID. M13-SCR.\n\
         ENVIRONMENT DIVISION.\n\
         CONFIGURATION SECTION.\n\
         SPECIAL-NAMES.\n\
             ALPHABET HEX-ALPHA IS X\"41\" ALSO X\"42\".\n\
         INPUT-OUTPUT SECTION.\n\
         FILE-CONTROL.\n\
             SELECT F1 ASSIGN TO \"f1.dat\".\n\
         DATA DIVISION.\n\
         FILE SECTION.\n\
         FD F1.\n\
         01 R1 PIC X(8).\n\
         WORKING-STORAGE SECTION.\n\
         01 WS-CLR PIC 9(4) VALUE 3.\n\
         01 WS-CTRL PIC X(10) VALUE \"BOLD\".\n\
         SCREEN SECTION.\n\
         01 SCR-ROOT.\n\
            05 LINE 1 COL 1 VALUE \"A\" FOREGROUND-COLOR 1 BACKGROUND-COLOR 2 COLOR WS-CLR CONTROL WS-CTRL.\n\
            05 LINE 2 COL 1 VALUE \"B\" COLOR WS-CLR.\n\
         PROCEDURE DIVISION.\n\
         >>TURN EC-I-O F1 F1 CHECKING ON\n\
             DISPLAY SCR-ROOT.\n\
             STOP RUN.\n",
        &gnu,
    )?;

    let sink_clash = run_free_sema(
        "sec_prog_clash.cob",
        "IDENTIFICATION DIVISION.\n\
         PROGRAM-ID. CLASH-SEC.\n\
         PROCEDURE DIVISION.\n\
         CLASH-SEC SECTION.\n\
         P1.\n\
             STOP RUN.\n",
        &gnu,
    )?;
    ensure_ok(
        sink_clash.error_count() > 0,
        "expected section/prog clash error",
    )
}

/// Covers all `m20_xml_json_oo.rs` `XML PARSE ... VALIDATING` schema resolution branches.
///
/// # Errors
///
/// Propagates preprocessing, parsing, or assertion errors.
#[test]
fn cover_m20_xml_parse_validating_all_arms() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = run_free_sema(
        "xml_validating_arms.cob",
        "IDENTIFICATION DIVISION.\n\
         PROGRAM-ID. XML-VAL-ARMS.\n\
         ENVIRONMENT DIVISION.\n\
         CONFIGURATION SECTION.\n\
         SPECIAL-NAMES.\n\
             XML-SCHEMA SCH1 IS \"schema.xsd\".\n\
         DATA DIVISION.\n\
         WORKING-STORAGE SECTION.\n\
         01 WS-XML PIC X(32) VALUE \"<a/>\".\n\
         01 WS-BUF PIC X(32) VALUE \"xsd\".\n\
         01 GRP.\n\
            05 QUAL-SCH PIC X(32) VALUE \"xsd\".\n\
         01 TBL.\n\
            05 ARR-SCH PIC X(32) OCCURS 2.\n\
         PROCEDURE DIVISION.\n\
             XML PARSE WS-XML VALIDATING FILE \"schema.xsd\" PROCESSING PROCEDURE P1 END-XML.\n\
             XML PARSE WS-XML VALIDATING LENGTH OF WS-BUF PROCESSING PROCEDURE P1 END-XML.\n\
             XML PARSE WS-XML VALIDATING QUAL-SCH OF GRP PROCESSING PROCEDURE P1 END-XML.\n\
             XML PARSE WS-XML VALIDATING ARR-SCH(1) PROCESSING PROCEDURE P1 END-XML.\n\
             XML PARSE WS-XML VALIDATING WS-BUF(1:4) PROCESSING PROCEDURE P1 END-XML.\n\
             XML PARSE WS-XML VALIDATING SCH1 PROCESSING PROCEDURE P1 END-XML.\n\
             XML PARSE WS-XML VALIDATING UNKNOWN-SCHEMA-FILE PROCESSING PROCEDURE P1 END-XML.\n\
             XML PARSE WS-XML VALIDATING WS-BUF PROCESSING PROCEDURE P1 END-XML.\n\
             STOP RUN.\n\
         P1.\n\
             CONTINUE.\n",
        &gnu,
    )?;
    Ok(())
}

/// Covers `m17_charset::hp_octal_bytes_to_u128`, `layout.rs` (`%777` `VALUE` & implicit `PIC N`/`PIC U` era checks),
/// `lower_hir.rs` (`%777` `MOVE`/`ADD` & `ref-mod-group-bounds`), and `typecheck.rs`.
///
/// # Errors
///
/// Propagates preprocessing, parsing, configuration, or assertion errors.
#[test]
fn cover_hp_octal_implicit_pic_era_and_refmod_group_bounds() -> Result<()> {
    ensure_ok(hp_octal_bytes_to_u128(&[]) == 0, "empty octal bytes")?;
    ensure_ok(hp_octal_bytes_to_u128(&[0x01, 0xFF]) == 511, "0o777 == 511")?;

    let mut era_cfg = DialectConfig::for_dialect(Dialect::Cobol85);
    era_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::NationalUsage,
        FeatureDisposition::Unconformable,
    );
    era_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::Utf8Usage,
        FeatureDisposition::Unconformable,
    );
    let sink_era = run_free_sema(
        "pic_n_u_era.cob",
        "IDENTIFICATION DIVISION.\n\
         PROGRAM-ID. PIC-ERA.\n\
         DATA DIVISION.\n\
         WORKING-STORAGE SECTION.\n\
         01 WS-NAT PIC N(4).\n\
         01 WS-UTF PIC U(4).\n\
         PROCEDURE DIVISION.\n\
             STOP RUN.\n",
        &era_cfg,
    )?;
    ensure_ok(
        sink_era.error_count() >= 2,
        "expected national/utf8 era errors",
    )?;

    let mut hp_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    hp_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::HpOctalLiterals,
        FeatureDisposition::Ok,
    );
    hp_cfg.apply_conf_key_value("ref-mod-group-bounds", "yes", "<test>", 1)?;
    ensure_ok(
        hp_cfg.ref_mod_group_bounds(),
        "ref_mod_group_bounds enabled",
    )?;

    let _ignored = run_free_sema(
        "hp_octal_and_rmgb.cob",
        "IDENTIFICATION DIVISION.\n\
         PROGRAM-ID. HP-RMGB.\n\
         DATA DIVISION.\n\
         WORKING-STORAGE SECTION.\n\
         01 WS-BIN PIC 9(4) COMP VALUE %777.\n\
         01 WS-X1 PIC X(1) VALUE %777.\n\
         01 WS-X4 PIC X(4) VALUE %777.\n\
         01 WS-ZONED PIC 9(4) VALUE %777.\n\
         01 WS-TOP PIC X(8) VALUE \"ABCDEFGH\".\n\
         01 WS-NAT-OUT PIC N(4).\n\
         01 WS-GRP.\n\
            05 WS-NAT-SUB PIC N(4).\n\
            05 WS-SUB.\n\
               10 WS-LEAF PIC X(2) VALUE \"AB\".\n\
            05 WS-TAIL PIC X(6) VALUE \"CDEFGH\".\n\
         PROCEDURE DIVISION.\n\
             MOVE %777 TO WS-BIN.\n\
             MOVE %777 TO WS-X1.\n\
             MOVE %777 TO WS-X4.\n\
             MOVE %777 TO WS-ZONED.\n\
             ADD %777 TO WS-BIN.\n\
             MOVE WS-TOP(1:2) TO WS-X4.\n\
             MOVE WS-TOP(7:4) TO WS-X4.\n\
             MOVE WS-NAT-SUB(1:2) TO WS-NAT-OUT.\n\
             MOVE WS-LEAF(1:4) TO WS-X4.\n\
             STOP RUN.\n",
        &hp_cfg,
    )?;
    Ok(())
}

/// Covers `m14_fileio.rs` Micro Focus implicit `RELATIVE KEY` synthesis and `allow_implicit` false gate.
///
/// # Errors
///
/// Propagates preprocessing, parsing, or assertion errors.
#[test]
fn cover_m14_microfocus_implicit_relative_key() -> Result<()> {
    let mut mf_strict = DialectConfig::for_dialect(Dialect::MicroFocus);
    mf_strict.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ImplicitAssignDynamicVar,
        FeatureDisposition::Error,
    );
    let _ignored = run_free_sema(
        "mf_rk_strict.cob",
        "IDENTIFICATION DIVISION.\n\
         PROGRAM-ID. MF-RK-STRICT.\n\
         ENVIRONMENT DIVISION.\n\
         INPUT-OUTPUT SECTION.\n\
         FILE-CONTROL.\n\
             SELECT F1 ASSIGN TO \"f1.dat\" ORGANIZATION IS RELATIVE\n\
                 ACCESS MODE IS DYNAMIC RELATIVE KEY IS UNDECL-RK.\n\
         DATA DIVISION.\n\
         FILE SECTION.\n\
         FD F1.\n\
         01 R1 PIC X(8).\n\
         PROCEDURE DIVISION.\n\
             STOP RUN.\n",
        &mf_strict,
    )?;

    let mf_allow = DialectConfig::for_dialect(Dialect::MicroFocus);
    let sink_mf = run_free_sema(
        "mf_rk_allow.cob",
        "IDENTIFICATION DIVISION.\n\
         PROGRAM-ID. MF-RK-ALLOW.\n\
         ENVIRONMENT DIVISION.\n\
         INPUT-OUTPUT SECTION.\n\
         FILE-CONTROL.\n\
             SELECT F1 ASSIGN TO \"f1.dat\" ORGANIZATION IS RELATIVE\n\
                 ACCESS MODE IS DYNAMIC RELATIVE KEY IS DECL-RK.\n\
             SELECT F2 ASSIGN TO \"f2.dat\" ORGANIZATION IS RELATIVE\n\
                 ACCESS MODE IS DYNAMIC RELATIVE KEY IS SYNTH-RK.\n\
         DATA DIVISION.\n\
         FILE SECTION.\n\
         FD F1.\n\
         01 R1 PIC X(8).\n\
         FD F2.\n\
         01 R2 PIC X(8).\n\
         WORKING-STORAGE SECTION.\n\
         01 DECL-RK PIC 9(4) VALUE 1.\n\
         01 WS-GRP.\n\
            05 WS-CHILD PIC X(4).\n\
         PROCEDURE DIVISION.\n\
             MOVE 2 TO SYNTH-RK.\n\
             STOP RUN.\n",
        &mf_allow,
    )?;
    ensure_ok(
        sink_mf.error_count() == 0,
        "expected clean MF implicit RELATIVE KEY",
    )
}

/// Covers `m14_fileio.rs` `lower_file_retry_phrase`, `WITH LOCK ON MULTIPLE RECORDS`,
/// `ADVANCING ON LOCK`, and `REWRITE` `WITH NO LOCK` / `WITH KEPT LOCK` / `LINE SEQUENTIAL` arms.
///
/// # Errors
///
/// Propagates preprocessing, parsing, or assertion errors.
#[test]
fn cover_m14_retry_multi_record_lock_and_rewrite_locks() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = run_free_sema(
        "m14_retry_locks.cob",
        "IDENTIFICATION DIVISION.\n\
         PROGRAM-ID. M14-RETRY-LOCKS.\n\
         ENVIRONMENT DIVISION.\n\
         INPUT-OUTPUT SECTION.\n\
         FILE-CONTROL.\n\
             SELECT FAUTO ASSIGN TO \"fa.dat\" ORGANIZATION IS INDEXED\n\
                 ACCESS MODE IS SEQUENTIAL RECORD KEY IS KA\n\
                 LOCK MODE IS AUTOMATIC WITH LOCK ON MULTIPLE RECORDS.\n\
             SELECT FMAN ASSIGN TO \"fm.dat\" ORGANIZATION IS INDEXED\n\
                 ACCESS MODE IS SEQUENTIAL RECORD KEY IS KM\n\
                 LOCK MODE IS MANUAL WITH LOCK ON MULTIPLE RECORDS.\n\
             SELECT FLS ASSIGN TO \"fls.dat\" ORGANIZATION IS LINE SEQUENTIAL.\n\
         DATA DIVISION.\n\
         FILE SECTION.\n\
         FD FAUTO.\n\
         01 RECA.\n\
            05 KA PIC X(4).\n\
            05 BA PIC X(4).\n\
         FD FMAN.\n\
         01 RECM.\n\
            05 KM PIC X(4).\n\
            05 BM PIC X(4).\n\
         FD FLS.\n\
         01 RECLS PIC X(8).\n\
         WORKING-STORAGE SECTION.\n\
         01 WS-SEC PIC 9(4) VALUE 3.\n\
         01 WS-BUF PIC X(8) VALUE \"ABCDEFGH\".\n\
         PROCEDURE DIVISION.\n\
             OPEN I-O FAUTO RETRY FOREVER.\n\
             OPEN I-O FAUTO RETRY FOR 5 SECONDS.\n\
             OPEN I-O FAUTO RETRY 3 TIMES.\n\
             OPEN I-O FAUTO RETRY FOR WS-SEC SECONDS.\n\
             OPEN I-O FAUTO RETRY FOR \"5\" SECONDS.\n\
             OPEN I-O FAUTO RETRY FOR 1.5 SECONDS.\n\
             OPEN I-O FAUTO RETRY FOR 999999999999 SECONDS.\n\
             READ FAUTO END-READ.\n\
             READ FAUTO WITH LOCK END-READ.\n\
             READ FAUTO ADVANCING ON LOCK END-READ.\n\
             READ FMAN END-READ.\n\
             REWRITE RECA WITH NO LOCK END-REWRITE.\n\
             REWRITE RECA WITH KEPT LOCK END-REWRITE.\n\
             REWRITE MISSING-REC FROM WS-BUF END-REWRITE.\n\
             REWRITE FILE FLS FROM WS-BUF END-REWRITE.\n\
             STOP RUN.\n",
        &gnu,
    )?;
    Ok(())
}

/// Covers `m14_fileio.rs` `lower_file_retry_phrase(None, ...)` when an `OPEN` AST node has empty `retries`.
///
/// # Errors
///
/// Propagates preprocessing or parsing errors.
#[test]
fn cover_m14_open_with_empty_retry_slice() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &gnu,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let unit = preprocess_source_file(
        "open_empty_retries.cob",
        Path::new("."),
        "IDENTIFICATION DIVISION.\n\
         PROGRAM-ID. OPEN-NONE-RETRY.\n\
         ENVIRONMENT DIVISION.\n\
         INPUT-OUTPUT SECTION.\n\
         FILE-CONTROL.\n\
             SELECT F1 ASSIGN TO \"f1.dat\".\n\
         DATA DIVISION.\n\
         FILE SECTION.\n\
         FD F1.\n\
         01 R1 PIC X(4).\n\
         PROCEDURE DIVISION.\n\
             OPEN INPUT F1.\n",
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let mut grp = parse_preprocessed_unit(&unit, &gnu, &mut interner, &mut sink)?;
    if let Some(CompilationUnit::Program(prog)) = grp.units.first_mut()
        && let Some(sent) = prog.procedure.initial_sentences.first_mut()
        && let Some(Stmt::Open { retries, .. }) = sent.statements.first_mut()
    {
        retries.clear();
    }
    let _ignored = lower_compilation_group(&grp, &gnu, &mut interner, &mut sink);
    Ok(())
}
