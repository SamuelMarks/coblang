//! Split test slice `part2` for `sema_proc_gap_closure_11`.

use super::*;

/// Covers `lower_hir` `EC-*` check verb keys, `RETURN-CODE` disabled diagnostics, `MOVE` multi-target
///
/// staging, `ACU`/`move-ibm`, `DISPLAY` `EC-BOUND-FATAL` span adjustment, `run_in_dead_branch`,
/// `arithmetic-osvs`, `ADD/SUBTRACT TABLE`, `CORRESPONDING` latching, and bitwise operators.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn lower_hir_verbs_bitwise_corr_and_subscripts() -> Result<()> {
    let mut ec_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    ec_cfg.bounds_checks.refmod = BoundCheckToggle::EnabledFatal;
    ec_cfg
        .disabled_registers
        .insert(String::from("RETURN-CODE"));
    ec_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::MoveIbm,
        FeatureDisposition::Ok,
    );
    ec_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ArithmeticOsvs,
        FeatureDisposition::Ok,
    );

    let s1 = run_free("ec_arith.cob", EC_AND_ARITH_SRC, &ec_cfg)?;
    ensure_true(s1.has_errors(), "expected RETURN-CODE disabled diagnostics")?;

    let acu_cfg = DialectConfig::for_dialect(Dialect::Acu);
    let acu_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P-ACU.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-NUM PIC 9(4) VALUE 1234.
01 WS-X   PIC X(4) VALUE 'ABCD'.
PROCEDURE DIVISION.
    MOVE SPACES TO WS-NUM.
    MOVE SPACES TO WS-X.
    MOVE SPACES TO WS-NUM(1:2).
    GOBACK.
";
    let s_acu = run_free("acu_move.cob", acu_src, &acu_cfg)?;
    ensure_true(!s_acu.has_errors(), "acu figurative move should succeed")?;

    lower_hir_table_arith_typedef_and_copy_refmod()?;
    Ok(())
}

/// Covers `m09a_verbs` `STOP` obsolete dialect labels/dispositions, unsigned 5-digit `COMP`
/// `EXHIBIT`, `ENTRY FOR GO TO` / `GO TO ENTRY` flattening, and `VALIDATE` `OCCURS` subtrees.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m09a_verbs_stop_goto_entry_and_validate() -> Result<()> {
    let stop_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PSTOP.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 C-MSG VALUE 'BYE'.
01 WS-MSG PIC X(4) VALUE 'STOP'.
01 WS-U5  PIC 9(5) COMP VALUE 12.
PROCEDURE DIVISION.
    EXHIBIT NAMED WS-U5.
    STOP WS-MSG.
    STOP C-MSG.
    GOBACK.
";
    for dial in [
        Dialect::Cobol85,
        Dialect::Cobol2002,
        Dialect::Cobol2014,
        Dialect::Cobol2023,
        Dialect::Gnu,
    ] {
        let cfg = DialectConfig::for_dialect(dial);
        let _ignored = run_free("stop_dial.cob", stop_src, &cfg)?;
    }
    for disp in [FeatureDisposition::Warning, FeatureDisposition::Ok] {
        let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
        cfg.feature_rules
            .insert(coblang_diag::FeatureRuleKey::StopIdentifier, disp);
        cfg.feature_rules
            .insert(coblang_diag::FeatureRuleKey::StopLiteral, disp);
        let _ignored = run_free("stop_disp.cob", stop_src, &cfg)?;
    }

    let mf_cfg = DialectConfig::for_dialect(Dialect::MicroFocus);
    let _ignored = run_free("goto_ent.cob", GOTO_ENTRY_SRC, &mf_cfg)?;

    let iso_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let validate_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PVAL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 ST-TBL.
   05 ST-ARR PIC X OCCURS 2.
01 BAD-ST PIC X.
   88 ST-88 VALUE '1'.
01 VAL-GRP.
   05 V-EL PIC 9(2) OCCURS 2
      INVALID WHEN V-EL(1) = 99
      VALIDATE-STATUS IS ST-ARR
      VALIDATE-STATUS IS ST-88.
PROCEDURE DIVISION.
    VALIDATE VAL-GRP.
    GOBACK.
";
    let _ignored = run_free("validate_occ.cob", validate_src, &iso_cfg)?;
    Ok(())
}

/// Covers `m10_strings` `ACCEPT FROM ENVIRONMENT` / `ARGUMENT-VALUE(idx)` and `INSPECT` diagnostics.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m10_strings_accept_env_arg_and_inspect() -> Result<()> {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM10GAP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-X   PIC X(10) VALUE 'AABBCCDD'.
01 WS-NUM PIC 9(4) VALUE 10.
PROCEDURE DIVISION.
    ACCEPT WS-X FROM ENVIRONMENT 'PATH'.
    ACCEPT WS-NUM FROM ENVIRONMENT 'PORT'.
    ACCEPT OMITTED FROM ENVIRONMENT 'HOME'.
    ACCEPT WS-X FROM ENVIRONMENT 'USER'
        ON EXCEPTION DISPLAY 'EX'
    END-ACCEPT.
    ACCEPT WS-X FROM ARGUMENT-VALUE(1).
    ACCEPT WS-NUM FROM ARGUMENT-VALUE(2).
    ACCEPT OMITTED FROM COMMAND-LINE(1).
    ACCEPT WS-X FROM ARGUMENT-VALUE(3)
        ON EXCEPTION DISPLAY 'EX'
    END-ACCEPT.
    INSPECT 'ABC' TALLYING WS-NUM FOR ALL 'A'.
    INSPECT FUNCTION LOWER-CASE(WS-X) TALLYING WS-NUM FOR ALL 'a'.
    INSPECT +WS-NUM TALLYING WS-NUM FOR ALL '0'.
    INSPECT SPACES TALLYING WS-NUM FOR ALL ' '.
    INSPECT 'ABC' REPLACING ALL 'A' BY 'B'.
    INSPECT 'ABC' CONVERTING 'A' TO 'B'.
    INSPECT UNDECL-TGT REPLACING ALL 'A' BY 'B'.
    INSPECT UNDECL-TGT CONVERTING 'A' TO 'B'.
    INSPECT WS-X TALLYING WS-X FOR ALL 'A'.
    INSPECT WS-X TALLYING UNDECL-CNT FOR CHARACTERS.
    INSPECT WS-X REPLACING ALL 'AB' BY 'CDE'.
    INSPECT WS-X TALLYING WS-NUM FOR ALL 123.
    INSPECT WS-X TALLYING WS-NUM FOR ALL 12.34.
    INSPECT WS-X TALLYING WS-NUM FOR ALL 1.5E2.
    GOBACK.
";
    let sink = run_free("m10_gap.cob", src, &dcfg)?;
    ensure_true(sink.has_errors(), "expected m10_strings diagnostics")
}

/// Covers `m11_pointers` `REPOSITORY. PROGRAM` prototype calls/entries, `ALLOCATE` strict vs linkage,
/// and `CALL X"91"` arity errors/warnings.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m11_pointers_repo_proto_allocate_and_x91() -> Result<()> {
    let mut warn_proto_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    warn_proto_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ProgramPrototypes,
        FeatureDisposition::Warning,
    );

    let repo_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. EXT-PROTO IS PROTOTYPE.
PROCEDURE DIVISION.
END PROGRAM EXT-PROTO.

IDENTIFICATION DIVISION.
PROGRAM-ID. SHADOW-PROTO IS PROTOTYPE.
PROCEDURE DIVISION.
END PROGRAM SHADOW-PROTO.

IDENTIFICATION DIVISION.
PROGRAM-ID. PM11.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    PROGRAM EXT-PROTO
    PROGRAM SHADOW-PROTO.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN 'f1.dat'.
DATA DIVISION.
FILE SECTION.
FD F1.
01 F1-REC PIC X(8).
WORKING-STORAGE SECTION.
01 SHADOW-PROTO PIC X(8) VALUE 'SHAD'.
01 PPTR USAGE PROGRAM-POINTER.
01 GRP.
   05 SUB-CALLEE PIC X(8) VALUE 'SUB'.
   05 ARR-CALLEE PIC X(8) OCCURS 2.
01 RES-B PIC X COMP-X.
01 FUN-B PIC X COMP-X.
LINKAGE SECTION.
01 LNK-BUF PIC X(16).
PROCEDURE DIVISION.
    CALL EXT-PROTO.
    SET PPTR TO ENTRY EXT-PROTO.
    SET PPTR TO ENTRY SUB-CALLEE.
    SET PPTR TO ENTRY SHADOW-PROTO.
    SET PPTR TO ENTRY ADDRESS OF SHADOW-PROTO.
    SET PPTR TO ENTRY SUB-CALLEE OF GRP.
    SET PPTR TO ENTRY ARR-CALLEE(1).
    SET PPTR TO ENTRY SHADOW-PROTO(1:2).
    CALL ADDRESS OF SHADOW-PROTO.
    CALL SUB-CALLEE OF GRP.
    CALL ARR-CALLEE(1).
    CALL SHADOW-PROTO(1:2).
    CALL UNDECL-PROG.
    ALLOCATE LNK-BUF.
    CALL X'91' USING RES-B.
    CALL X'91' USING RES-B FUN-B F1.
    CALL X'91' USING RES-B FUN-B F1 RES-B.
    GOBACK.
END PROGRAM PM11.
";
    let s_warn = run_free("m11_warn.cob", repo_src, &warn_proto_cfg)?;
    ensure_true(s_warn.has_errors(), "expected m11 call/x91 errors")?;

    let ok_proto_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = run_free("m11_ok.cob", repo_src, &ok_proto_cfg)?;

    let strict_iso = DialectConfig::for_dialect(Dialect::Cobol2023);
    let strict_alloc_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PALLOC-STRICT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-PLAIN PIC X(8).
PROCEDURE DIVISION.
    ALLOCATE WS-PLAIN.
    GOBACK.
";
    let s_iso = run_free("m11_strict_alloc.cob", strict_alloc_src, &strict_iso)?;
    ensure_true(s_iso.has_errors(), "expected strict ALLOCATE BASED error")
}

/// Covers `m13_exceptions` `DEBUG-ITEM` disabled, `USE FOR DEBUGGING` dialects, `Cobol2023`
///
/// `LAST EXCEPTION` observers, `ArithEcDialectMode::GnuOsVs`, `-ftraceall` `DivideRemainder`/`Call`,
/// `-fdump` scope filters, and `-fmemory-check-pointer`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m13_exceptions_debug_dialects_osvs_trace_and_fdump() -> Result<()> {
    let mut nodbg_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    nodbg_cfg
        .disabled_registers
        .insert(String::from("DEBUG-ITEM"));
    let _ignored = run_free(
        "no_dbg_reg.cob",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. PNODBG.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 DEBUG-ITEM CONSTANT IS GLOBAL AS 7.\nPROCEDURE DIVISION.\n    GOBACK.\nIDENTIFICATION DIVISION.\nPROGRAM-ID. PNODBG-CHILD.\nPROCEDURE DIVISION.\n    GOBACK.\nEND PROGRAM PNODBG-CHILD.\nEND PROGRAM PNODBG.\n",
        &nodbg_cfg,
    )?;
    let _ignored = run_free(
        "use_dbg_no_mode.cob",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. PDBGNO.\nPROCEDURE DIVISION.\nDECLARATIVES.\nD1 SECTION.\n    USE FOR DEBUGGING ON ALL PROCEDURES.\nD1-P.\n    CONTINUE.\nEND DECLARATIVES.\nM1 SECTION.\nP1.\n    GOBACK.\n",
        &nodbg_cfg,
    )?;

    let c85_cfg = DialectConfig::for_dialect(Dialect::Cobol85);
    let _ignored = run_free(
        "c85_plain.cob",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. PC85.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nSOURCE-COMPUTER. X WITH DEBUGGING MODE.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        &c85_cfg,
    )?;

    let use_dbg_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PUSEDBG.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. IBM-370 WITH DEBUGGING MODE.
PROCEDURE DIVISION.
DECLARATIVES.
D1 SECTION.
    USE FOR DEBUGGING ON ALL PROCEDURES.
D1-P.
    CONTINUE.
END DECLARATIVES.
MAIN-SEC SECTION.
P1.
    PERFORM D1-P.
    GOBACK.
";
    for dial in [
        Dialect::Cobol2002,
        Dialect::Cobol2014,
        Dialect::Acu,
        Dialect::Ibm,
        Dialect::Bs2000,
        Dialect::XOpen,
    ] {
        let cfg = DialectConfig::for_dialect(dial);
        let _ignored = run_free("use_dbg_dial.cob", use_dbg_src, &cfg)?;
    }
    let mut acu_strict = DialectConfig::for_dialect(Dialect::Acu);
    acu_strict.relaxed_syntax = RelaxedSyntaxMode::Strict;
    let _ignored = run_free("use_dbg_acu_strict.cob", use_dbg_src, &acu_strict)?;

    for disp in [FeatureDisposition::Archaic, FeatureDisposition::Warning] {
        let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
        cfg.feature_rules
            .insert(coblang_diag::FeatureRuleKey::UseForDebugging, disp);
        let _ignored = run_free("use_dbg_disp.cob", use_dbg_src, &cfg)?;
    }

    let decl_out_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PDECLOUT.
PROCEDURE DIVISION.
DECLARATIVES.
D1 SECTION.
    USE AFTER STANDARD EXCEPTION PROCEDURE ON INPUT.
D1-P.
    PERFORM P-OUT.
END DECLARATIVES.
MAIN-SEC SECTION.
P-OUT.
    GOBACK.
";
    let mut decl_ok = DialectConfig::for_dialect(Dialect::Gnu);
    decl_ok.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ReferenceOutOfDeclaratives,
        FeatureDisposition::Ok,
    );
    let _ignored = run_free("decl_ok.cob", decl_out_src, &decl_ok)?;

    let mut decl_wno = DialectConfig::for_dialect(Dialect::Gnu);
    decl_wno.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ReferenceOutOfDeclaratives,
        FeatureDisposition::Warning,
    );
    decl_wno.driver_flags.set(
        coblang_diag::DriverDialectFlag::SuppressDialectWarnings,
        true,
    );
    let _ignored = run_free("decl_wno.cob", decl_out_src, &decl_wno)?;

    m13_iso_observers_osvs_trace_and_dump()?;
    Ok(())
}

/// Covers `m14_fileio` `DISK FROM`, `VALUE OF`, `PASSWORD`, `RECORDING MODE`, `RECORD DELIMITER`,
/// `CODE-SET FOR`, `KEY COLLATING SEQUENCE`, split key diagnostics, and `READ` undeclared file.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m14_fileio_assign_delims_codeset_and_collation() -> Result<()> {
    let mut mf_fmt_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    mf_fmt_cfg.assign_clause = AssignClauseDefault::Dynamic;
    mf_fmt_cfg.default_file_colseq = DefaultColSeqMode::Ebcdic;
    mf_fmt_cfg.file_format_profile = coblang_diag::FileFormatProfile::MicroFocus;
    mf_fmt_cfg.driver_flags.set(
        coblang_diag::DriverDialectFlag::ExplicitWarnUnsupported,
        true,
    );
    mf_fmt_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::AssignVariable,
        FeatureDisposition::Ok,
    );
    mf_fmt_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::RecordDelimWithFixedRecs,
        FeatureDisposition::Warning,
    );

    let _ignored = run_free("m14_a.cob", FILEIO_ASSIGN_CODESET_SRC, &mf_fmt_cfg)?;
    let mut callfh_cfg = mf_fmt_cfg.clone();
    callfh_cfg
        .driver_flags
        .set(coblang_diag::DriverDialectFlag::HasCallfh, true);
    let _ignored = run_free("m14_a_fh.cob", FILEIO_ASSIGN_CODESET_SRC, &callfh_cfg)?;

    m14_fileio_delimiters_collations_and_missing_headers()?;
    Ok(())
}

/// Covers `m8_flow` unreachable verb labels, `PERFORM UNTIL` boolean/const-true `ONCE`, `EVALUATE`
///
/// dead branches, `SET ... TO ADDRESS OF FH--FCD/FH--KEYDEF`, `SET` condition errors, and `m9_tables`
/// `SEARCH ALL` key/non-key diagnostics and 2D unsubscripted `SORT`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m8_flow_and_m9_tables_gap_closure() -> Result<()> {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = run_free("m8_gap.cob", M8_FLOW_GAP_SRC, &dcfg)?;

    let m8_zero_files = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM8NOF.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-PTR USAGE POINTER.
PROCEDURE DIVISION.
    SET WS-PTR TO ADDRESS OF FH--FCD.
    GOBACK.
";
    let _ignored = run_free("m8_nof.cob", m8_zero_files, &dcfg)?;

    let s_m9 = run_free("m9_gap.cob", M9_TABLES_GAP_SRC, &dcfg)?;
    ensure_true(s_m9.has_errors(), "expected SEARCH ALL diagnostics")
}

/// Covers synthetic AST edge paths unreachable from the surface parser: `ACCEPT OMITTED` with
///
/// `EnvironmentVar`/`ArgumentAt`, unresolved `ValueAtom::Identifier` in `SymbolicConstantDecl`,
/// and empty `Sentence` inside `split_sentences_at_entries`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn synthetic_ast_omitted_accept_symconst_and_empty_sentence() -> Result<()> {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::CompileDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    let base_src = "
>>TURN EC-BOUND-FATAL CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. PSYNTH11.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-TBL.
   05 WS-EL PIC X OCCURS 2.
PROCEDURE DIVISION.
    ENTRY 'E-SYN'.
P-EMPTY.
    GOBACK.
";
    let unit = preprocess_source_file(
        "synth11.cob",
        std::path::Path::new("."),
        base_src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let mut grp = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    if let Some(coblang_syntax::ast::CompilationUnit::Program(prog)) = grp.units.first_mut() {
        inject_synthetic_proc_edge_stmts(prog, &mut interner)?;
    }
    let _ignored = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink);
    Ok(())
}
