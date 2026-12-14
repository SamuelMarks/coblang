//! Unit and branch-coverage suite for `exec_block.rs` (`Phase G7`), cross-architecture CDF
//! symbols (`Phase G6`), and preprocessor 10-standard era enforcement (`Phase G1`).

#![forbid(unsafe_code)]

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
        kind: &'static str,
        body: &str,
        location: &str,
    ) -> Result<String> {
        let _ = (kind, body, location);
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
#[test]
fn cdf_target_architectures_ebcdic_define_off_and_pp_era_gates() {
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
}

/// Verifies `>>DEFINE OFF` and `COPY` / `REPLACE` / `>>SOURCE FORMAT IS FREE` era diagnostics (`Phase G1`).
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
    assert_eq!(sink65.error_count(), 3);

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
    let _ = preprocess_source_file(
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
        kind: &'static str,
        body: &str,
        location: &str,
    ) -> Result<String> {
        let _ = (program, kind, body, location);
        Ok(String::from("DISPLAY \"UNTERMINATED"))
    }
}

/// Covers trailing/non-word `EXEC` tokens, `BEGIN DECLARE` non-section SQL, host-binding colon edge cases,
/// unclosed CICS parentheses, and unterminated external synthetic quotes.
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
