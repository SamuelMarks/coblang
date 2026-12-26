//! Integration tests for `exec_and_era_pp_suite` (exec and era pp suite).

use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, CodepageId, Dialect, ExpansionId, FileId, Result, SourceFormat,
    SourceSpan, TargetArch, TargetDataModel, TargetOsFamily,
};
use coblang_diag::{DiagnosticSink, DialectConfig, InternalCharsetMode, SourceMap, WarningPolicy};
use coblang_pp::{
    CdfEnv, CdfValue, DebugLinePolicy, ExecCicsBackend, ExecPreprocessConfig, ExecSqlBackend,
    InMemoryCopybookResolver, MarginZone, NoExternalSqlPreprocessor, PpToken, PpTokenKind,
    PreprocessConfig, SpacingHint, SqlPreprocessorPort, lower_exec_blocks_in_tokens,
    preprocess_source_file,
};

/// Mock external precompiler returning deterministic COBOL tokens including quotes, parens, and periods.
#[derive(Debug)]
struct MockExternalPrecompiler;

impl SqlPreprocessorPort for MockExternalPrecompiler {
    /// Synthesizes a deterministic `MOVE` + `CALL` snippet containing single/double quotes and parens.
    ///
    /// # Arguments
    ///
    /// * `program` - External precompiler binary name.
    /// * `kind` - `"EXEC SQL"` or `"EXEC CICS"`.
    /// * `body` - Joined inner tokens.
    /// * `location` - Source location string.
    ///
    /// # Errors
    ///
    /// Never fails in mock mode.
    fn preprocess_external(
        &self,
        program: &str,
        kind: coblang_common::ExecStatementKind,
        body: &str,
        location: &coblang_common::SourceLocus,
    ) -> Result<String> {
        _ = (kind, body, location);
        Ok(format!(
            "MOVE 'O''K' TO WS-BUF(1) CALL \"{program}\" USING \"A\"\"B\"."
        ))
    }
}

/// Tokenizes free-format `src` through `preprocess_source_file` for `EXEC` block tests.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `sm` - Mutable [`SourceMap`].
///
/// # Errors
///
/// Propagates preprocessor errors.
fn pp_free_tokens(src: &str, sm: &mut SourceMap) -> Result<Vec<PpToken>> {
    let dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let resolver = InMemoryCopybookResolver::new();
    let pcfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit = preprocess_source_file("exec_test.cbl", Path::new("."), src, &pcfg, sm, &mut sink)?;
    Ok(unit.tokens)
}

/// Verifies `ExecSqlBackend` and `ExecCicsBackend` CLI parsers and disabled/external ports.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn exec_backend_cli_parsing_and_external_ports() -> Result<()> {
    assert_eq!(
        ExecSqlBackend::parse_cli_value("none")?,
        ExecSqlBackend::Disabled
    );
    assert_eq!(
        ExecSqlBackend::parse_cli_value("ocsql")?,
        ExecSqlBackend::Ocsql
    );
    assert_eq!(
        ExecSqlBackend::parse_cli_value("GIXSQL")?,
        ExecSqlBackend::Gixsql
    );
    assert_eq!(
        ExecSqlBackend::parse_cli_value("external:db2prep")?,
        ExecSqlBackend::ExternalProgram(String::from("db2prep"))
    );
    assert_eq!(
        ExecSqlBackend::parse_cli_value("EXTERNAL:ecpg")?,
        ExecSqlBackend::ExternalProgram(String::from("ecpg"))
    );
    assert!(ExecSqlBackend::parse_cli_value("external:").is_err());
    assert!(ExecSqlBackend::parse_cli_value("bogus").is_err());

    assert_eq!(
        ExecCicsBackend::parse_cli_value("off")?,
        ExecCicsBackend::Disabled
    );
    assert_eq!(
        ExecCicsBackend::parse_cli_value("dfhei1")?,
        ExecCicsBackend::Dfhei1
    );
    assert_eq!(
        ExecCicsBackend::parse_cli_value("CICS")?,
        ExecCicsBackend::Dfhei1
    );
    assert_eq!(
        ExecCicsBackend::parse_cli_value("external:cicstran")?,
        ExecCicsBackend::ExternalProgram(String::from("cicstran"))
    );
    assert_eq!(
        ExecCicsBackend::parse_cli_value("EXTERNAL:cics2")?,
        ExecCicsBackend::ExternalProgram(String::from("cics2"))
    );
    assert!(ExecCicsBackend::parse_cli_value("external:   ").is_err());
    assert!(ExecCicsBackend::parse_cli_value("bogus").is_err());

    let mut sm = SourceMap::new();
    let toks = pp_free_tokens(
        "EXEC SQL SELECT 1 END-EXEC EXEC CICS RETURN END-EXEC EXEC OTHER",
        &mut sm,
    )?;
    let disabled_cfg = ExecPreprocessConfig {
        sql_backend: &ExecSqlBackend::Disabled,
        cics_backend: &ExecCicsBackend::Disabled,
        external_port: &NoExternalSqlPreprocessor,
    };
    let unchanged = lower_exec_blocks_in_tokens(&toks, &disabled_cfg, &mut sm)?;
    assert_eq!(unchanged.len(), toks.len());

    let ext_sql = ExecSqlBackend::ExternalProgram(String::from("db2"));
    let ext_cics = ExecCicsBackend::ExternalProgram(String::from("cicstr"));
    let fail_cfg = ExecPreprocessConfig {
        sql_backend: &ext_sql,
        cics_backend: &ext_cics,
        external_port: &NoExternalSqlPreprocessor,
    };
    assert!(lower_exec_blocks_in_tokens(&toks, &fail_cfg, &mut sm).is_err());

    let ok_cfg = ExecPreprocessConfig {
        sql_backend: &ext_sql,
        cics_backend: &ext_cics,
        external_port: &MockExternalPrecompiler,
    };
    let lowered = lower_exec_blocks_in_tokens(&toks, &ok_cfg, &mut sm)?;
    assert!(lowered.iter().any(|t| t.text == "\"db2\""));
    assert!(lowered.iter().any(|t| t.text == "\"cicstr\""));
    assert!(
        lowered
            .iter()
            .any(|t| t.span.expansion_id != ExpansionId::ROOT)
    );
    Ok(())
}

/// Verifies `OCSQL` / `GIXSQL` SQL verbs, `SQLCA`, `DECLARE SECTION`, `WHENEVER`, `:host[:ind]`, and `DFHEI1`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn exec_sql_and_cics_clean_room_lowering_and_provenance() -> Result<()> {
    let src = r#"
        EXEC SQL INCLUDE SQLCA END-EXEC.
        EXEC SQL BEGIN DECLARE SECTION END-EXEC.
        EXEC SQL END DECLARE SECTION END-EXEC.
        EXEC SQL BEGIN OTHER END-EXEC.
        EXEC SQL INCLUDE OTHER END-EXEC.
        EXEC SQL WHENEVER SQLERROR GO TO ERR-P END-EXEC.
        EXEC SQL WHENEVER SQLWARNING GOTO WARN-P END-EXEC.
        EXEC SQL WHENEVER NOT FOUND GO EOF-P END-EXEC.
        EXEC SQL CONNECT :DB-URI END-EXEC.
        EXEC SQL DECLARE C1 CURSOR FOR SELECT A FROM T END-EXEC.
        EXEC SQL OPEN C1 END-EXEC.
        EXEC SQL FETCH C1 INTO :HV-A:IND-A, :HV-B:NOTCOLON END-EXEC.
        EXEC SQL SELECT A INTO :HV-A FROM T WHERE ID = (:HV-ID) END-EXEC.
        EXEC SQL WHENEVER SQLERROR CONTINUE END-EXEC.
        EXEC SQL CLOSE C1 END-EXEC.
        EXEC SQL COMMIT END-EXEC.
        EXEC SQL ROLLBACK END-EXEC.
        EXEC CICS SEND MAP("M1") FROM(WS-REC) LENGTH((10 + 2)) RESP() END-EXEC.
    "#;
    let mut sm = SourceMap::new();
    let toks = pp_free_tokens(src, &mut sm)?;

    let ocsql_only = ExecPreprocessConfig {
        sql_backend: &ExecSqlBackend::Ocsql,
        cics_backend: &ExecCicsBackend::Disabled,
        external_port: &NoExternalSqlPreprocessor,
    };
    let out_oc = lower_exec_blocks_in_tokens(&toks, &ocsql_only, &mut sm)?;
    assert!(out_oc.iter().any(|t| t.text == "SQLCAID"));
    assert!(out_oc.iter().any(|t| t.text == "\"OCSQLFTCH\""));

    let gix_and_cics = ExecPreprocessConfig {
        sql_backend: &ExecSqlBackend::Gixsql,
        cics_backend: &ExecCicsBackend::Dfhei1,
        external_port: &NoExternalSqlPreprocessor,
    };
    let out_gix = lower_exec_blocks_in_tokens(&toks, &gix_and_cics, &mut sm)?;
    assert!(out_gix.iter().any(|t| t.text == "\"GIXSQLSLCT\""));
    assert!(out_gix.iter().any(|t| t.text == "\"DFHEI1\""));

    let cics_only = ExecPreprocessConfig {
        sql_backend: &ExecSqlBackend::Disabled,
        cics_backend: &ExecCicsBackend::Dfhei1,
        external_port: &NoExternalSqlPreprocessor,
    };
    let out_cics = lower_exec_blocks_in_tokens(&toks, &cics_only, &mut sm)?;
    assert!(out_cics.iter().any(|t| t.text == "\"DFHEI1\""));
    Ok(())
}

/// Verifies all error diagnostics in `exec_block.rs` (empty, unterminated, unmapped `FileId`, bad `WHENEVER`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn exec_sql_and_cics_error_branches() -> Result<()> {
    let cfg = ExecPreprocessConfig {
        sql_backend: &ExecSqlBackend::Ocsql,
        cics_backend: &ExecCicsBackend::Dfhei1,
        external_port: &NoExternalSqlPreprocessor,
    };
    for bad_src in [
        "EXEC SQL END-EXEC",
        "EXEC SQL SELECT 1",
        "EXEC SQL WHENEVER BOGUS END-EXEC",
        "EXEC SQL WHENEVER SQLERROR BOGUS END-EXEC",
        "EXEC CICS END-EXEC",
        "EXEC CICS SEND",
    ] {
        let mut sm = SourceMap::new();
        let toks = pp_free_tokens(bad_src, &mut sm)?;
        assert!(lower_exec_blocks_in_tokens(&toks, &cfg, &mut sm).is_err());
    }

    let orphan_span = SourceSpan::new(
        FileId::new(999),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let orphan_toks = vec![
        PpToken {
            text: String::from("EXEC"),
            kind: PpTokenKind::Word,
            zone: MarginZone::AreaB,
            spacing: SpacingHint::Space,
            span: orphan_span,
        },
        PpToken {
            text: String::from("SQL"),
            kind: PpTokenKind::Word,
            zone: MarginZone::AreaB,
            spacing: SpacingHint::Space,
            span: orphan_span,
        },
    ];
    let mut empty_sm = SourceMap::new();
    let err = lower_exec_blocks_in_tokens(&orphan_toks, &cfg, &mut empty_sm);
    assert!(err.is_err());
    Ok(())
}

/// Verifies cross-architecture CDF target symbols (`BIG-ENDIAN`, `S390X`, `%EBCDIC-MODE`, `>>DEFINE OFF`) and era gates.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cdf_target_architectures_ebcdic_define_off_and_pp_era_gates() -> Result<()> {
    for (triple, expected_sym, is_big) in [
        ("s390x-unknown-linux-gnu", "S390X", true),
        ("powerpc64-ibm-aix", "PPC64", true),
        ("powerpc64le-unknown-linux-gnu", "PPC64", false),
        ("riscv64gc-unknown-linux-gnu", "RISCV64", false),
        ("x86_64-unknown-linux-gnu", "X86_64", false),
        ("aarch64-apple-darwin", "AARCH64", false),
        ("i686-unknown-linux-gnu", "I686", false),
        ("armv7-unknown-linux-gnueabihf", "ARMV7", false),
        ("wasm32-wasip1", "WASM32", false),
        ("wasm64-unknown-unknown", "WASM64", false),
    ] {
        let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
        dcfg.apply_target_triple(triple);
        let mut env = CdfEnv::new();
        env.configure_dialect(&dcfg);
        assert!(env.get(expected_sym).is_some());
        if is_big {
            assert!(env.get("BIG-ENDIAN").is_some());
            assert!(env.get("%BIG-ENDIAN").is_some());
            assert!(env.get("LITTLE-ENDIAN").is_none());
        } else {
            assert!(env.get("LITTLE-ENDIAN").is_some());
            assert!(env.get("%LITTLE-ENDIAN").is_some());
            assert!(env.get("BIG-ENDIAN").is_none());
        }
    }
    let mut env_other = CdfEnv::with_defines(&[
        (String::from("P64"), CdfValue::Integer(1)),
        (String::from("%EBCDIC-MODE"), CdfValue::Integer(1)),
    ]);
    env_other.configure_target(
        TargetArch::Other,
        TargetOsFamily::Linux,
        TargetDataModel::Ilp32,
    );
    assert_eq!(env_other.get("P64"), Some(&CdfValue::Integer(1)));
    let mut d_ascii = DialectConfig::for_dialect(Dialect::Cobol2023);
    env_other.configure_dialect(&d_ascii);
    assert_eq!(env_other.get("%EBCDIC-MODE"), Some(&CdfValue::Integer(1)));

    d_ascii.exec_codepage = CodepageId::Ibm1140;
    let mut env_eb = CdfEnv::new();
    env_eb.configure_dialect(&d_ascii);
    assert!(env_eb.get("%EBCDIC-MODE").is_some());
    d_ascii.exec_codepage = CodepageId::Utf8;
    d_ascii.internal_charset = InternalCharsetMode::Ebcdic;
    env_eb.configure_dialect(&d_ascii);
    assert!(env_eb.get("%EBCDIC-MODE").is_some());
    core::hint::black_box(Ok(()))
}

/// Verifies `>>DEFINE OFF` and `COPY` / `REPLACE` / `>>SOURCE FORMAT IS FREE` era diagnostics (`Phase G1`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cdf_define_off_and_preprocessor_era_conformance() -> Result<()> {
    let mut resolver = InMemoryCopybookResolver::new();
    resolver.insert(None, "B1", "B1.cpy", "       01 X PIC 9.\n");
    let copy_and_replace_src = concat!(
        "       >>SOURCE FORMAT IS FREE\n",
        "       IDENTIFICATION DIVISION.\n",
        "       PROGRAM-ID. REPLACE.\n",
        "       >>DEFINE F1 AS 1\n",
        "       >>DEFINE F1 OFF\n",
        "       DATA DIVISION.\n",
        "       WORKING-STORAGE SECTION.\n",
        "       COPY B1.\n",
        "       REPLACE ==X== BY ==Y==.\n",
    );
    let d61e = DialectConfig::for_dialect(Dialect::Cobol61Extended);
    let p61e = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: &d61e,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm61e = SourceMap::new();
    let mut sink61e = DiagnosticSink::new(WarningPolicy::new(), 50);
    let _ignored = preprocess_source_file(
        "p61e.cob",
        Path::new("."),
        copy_and_replace_src,
        &p61e,
        &mut sm61e,
        &mut sink61e,
    )?;
    assert_eq!(sink61e.error_count(), 5);

    let mut sm65 = SourceMap::new();
    let mut sink65 = DiagnosticSink::new(WarningPolicy::new(), 50);
    let d65 = DialectConfig::for_dialect(Dialect::Cobol65);
    let p65 = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: &d65,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let u65 = preprocess_source_file(
        "p65.cob",
        Path::new("."),
        copy_and_replace_src,
        &p65,
        &mut sm65,
        &mut sink65,
    )?;
    assert!(u65.cdf_env.get("F1").is_none());
    assert_eq!(sink65.error_count(), 4);

    let mut sm23 = SourceMap::new();
    let mut sink23 = DiagnosticSink::new(WarningPolicy::new(), 50);
    let d23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let p23 = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: &d23,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let _ignored = preprocess_source_file(
        "p23.cob",
        Path::new("."),
        copy_and_replace_src,
        &p23,
        &mut sm23,
        &mut sink23,
    )?;
    assert_eq!(sink23.error_count(), 0);
    Ok(())
}

/// Mock external precompiler returning an unterminated quoted fragment to exercise synthetic lexer EOF.
#[derive(Debug)]
struct MockUnterminatedQuotePrecompiler;

impl SqlPreprocessorPort for MockUnterminatedQuotePrecompiler {
    /// Emits an intentionally unterminated string literal fragment.
    ///
    /// # Arguments
    ///
    /// * `program` - External precompiler binary name.
    /// * `kind` - `"EXEC SQL"` or `"EXEC CICS"`.
    /// * `body` - Joined inner tokens.
    /// * `location` - Source location string.
    ///
    /// # Errors
    ///
    /// Never fails in mock mode.
    fn preprocess_external(
        &self,
        program: &str,
        kind: coblang_common::ExecStatementKind,
        body: &str,
        location: &coblang_common::SourceLocus,
    ) -> Result<String> {
        _ = (program, kind, body, location);
        Ok(String::from("DISPLAY \"UNTERMINATED"))
    }
}

/// Covers trailing/non-word `EXEC` tokens, `BEGIN DECLARE` non-section SQL, host-binding colon edge cases,
/// unclosed CICS parentheses, and unterminated external synthetic quotes.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn exec_block_boundary_tokens_and_unterminated_quote_branches() -> Result<()> {
    use coblang_pp::extract_sql_query_and_host_bindings;

    let mut sm = SourceMap::new();
    let toks = pp_free_tokens(
        concat!(
            "EXEC . ",
            "EXEC SQL BEGIN DECLARE WORK END-EXEC ",
            "EXEC SQL INSERT INTO T ( COL1 ) VALUES ( :HV1 ) END-EXEC ",
            "EXEC CICS SEND FROM(WS-BUF END-EXEC ",
            "EXEC"
        ),
        &mut sm,
    )?;
    let sql_backend = ExecSqlBackend::Ocsql;
    let cics_backend = ExecCicsBackend::Dfhei1;
    let cfg = ExecPreprocessConfig {
        sql_backend: &sql_backend,
        cics_backend: &cics_backend,
        external_port: &NoExternalSqlPreprocessor,
    };
    let lowered = lower_exec_blocks_in_tokens(&toks, &cfg, &mut sm)?;
    assert_ne!(lowered.len(), 0);

    let sp = SourceSpan::new(
        FileId::new(0),
        ByteOffset::new(0),
        ByteLength::new(1),
        ExpansionId::ROOT,
    );
    let mk = |text: &str, kind: PpTokenKind| PpToken {
        text: String::from(text),
        kind,
        zone: MarginZone::AreaB,
        spacing: SpacingHint::Space,
        span: sp,
    };
    let (sql_a, binds_a) = extract_sql_query_and_host_bindings(&[
        mk(":", PpTokenKind::Colon),
        mk("HV-A", PpTokenKind::Word),
        mk(":", PpTokenKind::Colon),
        mk("(", PpTokenKind::LParen),
        mk(":", PpTokenKind::Colon),
        mk("(", PpTokenKind::LParen),
        mk(":", PpTokenKind::Colon),
    ]);
    assert_eq!(binds_a.len(), 1);
    assert!(sql_a.starts_with('?'));

    let (_, binds_b) = extract_sql_query_and_host_bindings(&[
        mk(":", PpTokenKind::Colon),
        mk("HV-B", PpTokenKind::Word),
        mk(":", PpTokenKind::Colon),
    ]);
    assert_eq!(binds_b.len(), 1);
    assert_eq!(binds_b.first().and_then(|b| b.indicator_var.as_ref()), None);

    let ext_toks = pp_free_tokens("EXEC SQL SELECT 1 END-EXEC", &mut sm)?;
    let ext_sql = ExecSqlBackend::ExternalProgram(String::from("mock-unterm"));
    let ext_cics = ExecCicsBackend::Disabled;
    let ext_cfg = ExecPreprocessConfig {
        sql_backend: &ext_sql,
        cics_backend: &ext_cics,
        external_port: &MockUnterminatedQuotePrecompiler,
    };
    let ext_lowered = lower_exec_blocks_in_tokens(&ext_toks, &ext_cfg, &mut sm)?;
    assert!(
        ext_lowered
            .iter()
            .any(|t| t.kind == PpTokenKind::StringLiteral)
    );
    Ok(())
}

/// Verifies `COBOL-60`..=`COBOL-65` `INCLUDE` expansion, `EXEC SQL INCLUDE` shielding, and `NOTE` quotes.
///
/// # Errors
///
/// Returns `CoblangError` if preprocessing exceeds configured budgets.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobol60_include_comment_gates_and_note_quote_suppression() -> Result<()> {
    let mut resolver = InMemoryCopybookResolver::new();
    resolver.insert(None, "INC1", "INC1.cpy", "       01 A SIZE IS 2 DIGITS.\n");
    resolver.insert(
        Some("SUB"),
        "INC2",
        "SUB/INC2.cpy",
        "       01 B SIZE IS 3 DIGITS.\n",
    );
    resolver.insert(None, "CYC", "CYC.cpy", "       INCLUDE CYC.\n");

    let d60 = DialectConfig::for_dialect(Dialect::Cobol60);
    let p60 = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: &d60,
        debug_policy: DebugLinePolicy::CompileDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut s_ok = DiagnosticSink::new(WarningPolicy::new(), 50);
    let u_inc = preprocess_source_file(
        "inc_ok.cob",
        Path::new("."),
        concat!(
            "       IDENTIFICATION DIVISION.\n",
            "       PROGRAM-ID. INCOK.\n",
            "       DATA DIVISION.\n",
            "       WORKING-STORAGE SECTION.\n",
            "       77 NOTEBOOK SIZE IS 2 DIGITS.\n",
            "       INCLUDE INC1.\n",
            "       INCLUDE INC2 IN SUB SUPPRESS PRINTING REPLACING ==B== BY ==B2==.\n",
            "       PROCEDURE DIVISION.\n",
            "       S-NOTE SECTION.\n",
            "           EXEC SQL INCLUDE SQLCA END-EXEC.\n",
            "           EXECUTE SQL INCLUDE SQLCA END-EXEC.\n",
            "       P-NOTE.\n",
            "           NOTE LINE ONE\n",
            "           LINE TWO DON'T PARSE \"UNCLOSED. SECOND SENTENCE.\n",
            "       P-RUN.\n",
            "           MOVE 1 TO NOTEBOOK\n",
            "           NOTE\n",
            "           INLINE DON'T \"UNCLOSED.\n",
            "           STOP RUN.\n",
        ),
        &p60,
        &mut sm,
        &mut s_ok,
    )?;
    assert!(
        !s_ok.has_errors(),
        "unexpected INCLUDE/NOTE errors: {:?}",
        s_ok.diagnostics()
    );
    assert!(u_inc.tokens.iter().any(|t| t.text == "B2"));

    verify_cobol60_include_errors_and_format_gates(&d60, &resolver)
}

/// Exercises `INCLUDE` error diagnostics, `FreeFlow` `NOTE` paragraph exits, and col-7/`*>`/`>>` era gates.
///
/// # Arguments
///
/// * `d60` - `COBOL-60` [`DialectConfig`].
/// * `resolver` - In-memory copybook resolver.
///
/// # Errors
///
/// Returns `CoblangError` if preprocessing fails unexpectedly.
///
/// # Panics
///
/// Panics if any assertion in this helper fails.
fn verify_cobol60_include_errors_and_format_gates(
    d60: &DialectConfig,
    resolver: &InMemoryCopybookResolver,
) -> Result<()> {
    let p60_free = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: d60,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: resolver,
    };
    let mut sm = SourceMap::new();
    let mut s_free_note = DiagnosticSink::new(WarningPolicy::new(), 50);
    let _ignored = preprocess_source_file(
        "free_note.cob",
        Path::new("."),
        concat!(
            "IDENTIFICATION DIVISION.\n",
            "PROGRAM-ID. FN.\n",
            "PROCEDURE DIVISION.\n",
            "DECLARATIVES.\n",
            "D1 SECTION.\n",
            "    USE AFTER ERROR PROCEDURE ON INPUT.\n",
            "DP1.\n",
            "    NOTE IN DECL DON'T\n",
            "\n",
            "END DECLARATIVES.\n",
            "S1 SECTION.\n",
            ".\n",
            "P!.\n",
            "P1.\n",
            "    NOTE PARA1 DON'T \"UNCLOSED\n",
            "    STILL IN NOTE. EXTRA\n",
            "P2 .\n",
            "    NOTE PARA2 DON'T\n",
            "S2 SECTION.\n",
            "P3.\n",
            "    NOTE PARA3 DON'T\n",
            "END PROGRAM FN.\n",
        ),
        &p60_free,
        &mut sm,
        &mut s_free_note,
    )?;
    assert!(!s_free_note.has_errors());

    let mut s_inc_err = DiagnosticSink::new(WarningPolicy::new(), 50);
    let _ignored = preprocess_source_file(
        "inc_err.cob",
        Path::new("."),
        "INCLUDE.\nINCLUDE INC1 IN.\nINCLUDE INC1 BOGUS.\nINCLUDE CYC.\nINCLUDE UNTERM",
        &p60_free,
        &mut sm,
        &mut s_inc_err,
    )?;
    assert!(s_inc_err.error_count() >= 5);

    let p60_fixed = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: d60,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: resolver,
    };
    let mut s_gates = DiagnosticSink::new(WarningPolicy::new(), 50);
    let _ignored = preprocess_source_file(
        "gates60.cob",
        Path::new("."),
        concat!(
            "      * col-7 comment\n",
            "      / col-7 page eject\n",
            "      D     DISPLAY 'DBG'.\n",
            "       *> full-line floating\n",
            "       IDENTIFICATION DIVISION. *> inline floating\n",
            "       >>PAGE\n",
            "       >>IF 0 = 1\n",
            "       >>DEFINE SKIPPED AS 1\n",
            "       >>END-IF\n",
            "       *<<\n",
            "       inside block\n",
            "       *>>\n",
            "       PROGRAM-ID. G60. DISPLAY \"*>not-comment\".\n",
        ),
        &p60_fixed,
        &mut sm,
        &mut s_gates,
    )?;
    assert!(s_gates.error_count() >= 7);
    verify_cobc_flavor_cobol85_comment_relaxation(resolver)
}

/// Verifies `DriverDialectFlag::CobcFlavor` preserves floating `*>` comments under `-std=cobol85` in `cobc` flavor.
///
/// # Arguments
///
/// * `resolver` - In-memory copybook resolver.
///
/// # Errors
///
/// Returns `CoblangError` if preprocessing fails unexpectedly.
///
/// # Panics
///
/// Panics if any assertion in this helper fails.
fn verify_cobc_flavor_cobol85_comment_relaxation(
    resolver: &InMemoryCopybookResolver,
) -> Result<()> {
    let mut sm = SourceMap::new();
    let mut d85_cobc = DialectConfig::for_dialect(Dialect::Cobol85);
    d85_cobc
        .driver_flags
        .set(coblang_diag::DriverDialectFlag::CobcFlavor, true);
    assert!(d85_cobc.is_cobc_flavor());
    let p85_cobc = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: &d85_cobc,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: resolver,
    };
    let mut s_cobc = DiagnosticSink::new(WarningPolicy::new(), 50);
    let _ignored = preprocess_source_file(
        "cobc85.cob",
        Path::new("."),
        "       IDENTIFICATION DIVISION. *> allowed in cobc flavor\n       PROGRAM-ID. C85.\n",
        &p85_cobc,
        &mut sm,
        &mut s_cobc,
    )?;
    assert!(!s_cobc.has_errors());
    Ok(())
}

/// Verifies ISO/IEC 1989:2002 `>>LEAP-SECOND [ON | OFF]` and `>>PROPAGATE [ON | OFF]` directives,
/// `>>PUSH`/`>>POP` state restoration, and syntax diagnostics on invalid arguments.
///
/// # Errors
///
/// Returns `CoblangError` if preprocessing fails unexpectedly.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cdf_leap_second_and_propagate_directives_conformance() -> Result<()> {
    use coblang_pp::{LeapSecondMode, PropagateMode};

    let resolver = InMemoryCopybookResolver::new();
    let d02 = DialectConfig::for_dialect(Dialect::Cobol2002);
    let p02 = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &d02,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };

    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let u_on = preprocess_source_file(
        "lp_on.cob",
        Path::new("."),
        ">>LEAP-SECOND ON\n>>PROPAGATE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. P.\n",
        &p02,
        &mut sm,
        &mut sink,
    )?;
    assert!(!sink.has_errors());
    assert_eq!(u_on.cdf_env.leap_second_mode(), LeapSecondMode::On);
    assert_eq!(u_on.cdf_env.propagate_mode(), PropagateMode::On);

    let mut sink_push = DiagnosticSink::new(WarningPolicy::new(), 50);
    let u_push = preprocess_source_file(
        "lp_push.cob",
        Path::new("."),
        concat!(
            ">>LEAP-SECOND ON\n",
            ">>PROPAGATE ON\n",
            ">>PUSH\n",
            ">>LEAP-SECOND OFF\n",
            ">>PROPAGATE OFF\n",
            ">>POP\n",
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. P.\n",
        ),
        &p02,
        &mut sm,
        &mut sink_push,
    )?;
    assert!(!sink_push.has_errors());
    assert_eq!(u_push.cdf_env.leap_second_mode(), LeapSecondMode::On);
    assert_eq!(u_push.cdf_env.propagate_mode(), PropagateMode::On);

    let mut sink_off = DiagnosticSink::new(WarningPolicy::new(), 50);
    let u_off = preprocess_source_file(
        "lp_off.cob",
        Path::new("."),
        ">>LEAP-SECOND\n>>LEAP-SECOND OFF\n>>PROPAGATE OFF\n>>LEAP-SECOND MAYBE\n>>PROPAGATE MAYBE\n",
        &p02,
        &mut sm,
        &mut sink_off,
    )?;
    assert_eq!(sink_off.error_count(), 2);
    assert_eq!(u_off.cdf_env.leap_second_mode(), LeapSecondMode::Off);
    assert_eq!(u_off.cdf_env.propagate_mode(), PropagateMode::Off);
    Ok(())
}

/// Covers `exec_block` expansion-budget and external CICS error propagation, plus remaining
/// `format.rs` and `pseudo_text.rs` `NOTE` commentary, `VARIABLE` short-line, `D`-line, and `ReplacementRule` edges.
///
/// # Errors
///
/// Returns `CoblangError` if expected-ok preprocessing steps fail.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn exec_budget_cics_external_err_and_note_format_pseudo_text_edges() -> Result<()> {
    let mut sm_prep = SourceMap::new();
    let sql_toks = pp_free_tokens("EXEC SQL SELECT 1 END-EXEC", &mut sm_prep)?;
    let cics_toks = pp_free_tokens("EXEC CICS RETURN END-EXEC", &mut sm_prep)?;

    let sql_back = ExecSqlBackend::Ocsql;
    let cics_back = ExecCicsBackend::Dfhei1;
    let builtin_cfg = ExecPreprocessConfig {
        sql_backend: &sql_back,
        cics_backend: &cics_back,
        external_port: &NoExternalSqlPreprocessor,
    };
    let mut sm_zero_sql = SourceMap::with_limits(16, 65_536, 0);
    assert!(lower_exec_blocks_in_tokens(&sql_toks, &builtin_cfg, &mut sm_zero_sql).is_err());
    let mut sm_zero_cics = SourceMap::with_limits(16, 65_536, 0);
    assert!(lower_exec_blocks_in_tokens(&cics_toks, &builtin_cfg, &mut sm_zero_cics).is_err());

    let ext_cics = ExecCicsBackend::ExternalProgram(String::from("missing-cics-translator"));
    let ext_cics_cfg = ExecPreprocessConfig {
        sql_backend: &sql_back,
        cics_backend: &ext_cics,
        external_port: &NoExternalSqlPreprocessor,
    };
    assert!(lower_exec_blocks_in_tokens(&cics_toks, &ext_cics_cfg, &mut sm_prep).is_err());

    let resolver = InMemoryCopybookResolver::new();
    let d60 = DialectConfig::for_dialect(Dialect::Cobol60);
    let p60_free = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &d60,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let _ignored = preprocess_source_file(
        "note_edges.cob",
        Path::new("."),
        concat!(
            ". DIVISION.\n",
            "PROCEDURE DIVISION.\n",
            "P1.\n",
            "    NOTE .5 v1.2.\n",
            "P2.\n",
            "    NOTE START PARA.\n",
            "    .\n",
            "    P$BAD.\n",
            "    P$BAD .\n",
            "P_U1.\n",
            "    NOTE UNDER1.\n",
            "P_U2 .\n",
            "    NOTE UNDER2.\n",
            "P-H1.\n",
            "    NOTE HYPH1.\n",
            "P-H2 .\n",
            "    NOTE HYPH2.\n",
            "S2 SECTION.\n",
            "    DISPLAY 'OK'..\n",
        ),
        &p60_free,
        &mut sm,
        &mut sink,
    )?;

    let mut d_gnu60 = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = d_gnu60.reserved_words.insert(String::from("NOTE"));
    let p_gnu60 = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &d_gnu60,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sink_fmt = DiagnosticSink::new(WarningPolicy::new(), 50);
    let _ignored = preprocess_source_file(
        "fmt_edges.cob",
        Path::new("."),
        concat!(
            ">>SOURCE FORMAT IS FIXED\n",
            "           PROCEDURE DIVISION.\n",
            "           NOTE.\n",
            "           NOTEBOOK 'unclosed\n",
            "           STOP RUN.\n",
            "           NOTE START\n",
            "           MID LINE\n",
            "           'unclosed\n",
            "           END.\n",
            "      >>SOURCE FORMAT IS VARIABLE\n",
            "123\n",
        ),
        &p_gnu60,
        &mut sm,
        &mut sink_fmt,
    )?;

    verify_debugging_line_dispositions_and_empty_affix_rules(&resolver)
}

/// Exercises `DebuggingLine` `Unconformable`/`Ok`/gcobol dispositions and partial/EOF `ReplacementRule`s.
///
/// # Arguments
///
/// * `resolver` - In-memory copybook resolver.
///
/// # Errors
///
/// Returns `CoblangError` if preprocessing fails unexpectedly.
///
/// # Panics
///
/// Panics if any assertion in this helper fails.
fn verify_debugging_line_dispositions_and_empty_affix_rules(
    resolver: &InMemoryCopybookResolver,
) -> Result<()> {
    use coblang_diag::{FeatureDisposition, FeatureRuleKey};
    use coblang_pp::{ReplacementPatternKind, ReplacementRule, apply_replacement_rules};

    let mut sm = SourceMap::new();
    for (disp, gcobol) in [
        (FeatureDisposition::Obsolete, false),
        (FeatureDisposition::Error, false),
        (FeatureDisposition::Error, true),
        (FeatureDisposition::Ok, false),
    ] {
        let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
        let _ignored = dcfg
            .feature_rules
            .insert(FeatureRuleKey::DebuggingLine, disp);
        if gcobol {
            dcfg.driver_flags
                .set(coblang_diag::DriverDialectFlag::GcobolFlavor, true);
        }
        let pcfg = PreprocessConfig {
            initial_format: SourceFormat::Fixed,
            dialect_config: &dcfg,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: resolver,
        };
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 20);
        let _ignored = preprocess_source_file(
            "dbg_disp.cob",
            Path::new("."),
            "      D    DISPLAY 'DBG'.\n",
            &pcfg,
            &mut sm,
            &mut sink,
        )?;
    }

    let sp = SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let single_tok = [PpToken {
        text: String::from("ALPHA"),
        kind: PpTokenKind::Word,
        zone: MarginZone::AreaB,
        spacing: SpacingHint::Space,
        span: sp,
    }];
    let rules = [
        ReplacementRule {
            kind: ReplacementPatternKind::FullSequence,
            pattern: vec![String::from("ALPHA"), String::from("BETA")],
            replacement: Vec::new(),
        },
        ReplacementRule {
            kind: ReplacementPatternKind::LeadingWordPrefix,
            pattern: Vec::new(),
            replacement: Vec::new(),
        },
        ReplacementRule {
            kind: ReplacementPatternKind::TrailingWordSuffix,
            pattern: Vec::new(),
            replacement: Vec::new(),
        },
    ];
    let out = apply_replacement_rules(&single_tok, &rules);
    assert_eq!(out.len(), 1);
    Ok(())
}
