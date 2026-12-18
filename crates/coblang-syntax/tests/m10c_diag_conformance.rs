//! Conformance and branch-coverage tests for Milestone 10C syntax recovery, word directives, and `-W*` diagnostics.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::Path;

use coblang_common::{DiagnosticSeverity, Dialect, Result, SourceFormat};
use coblang_diag::dialect_conf::SourceFormatVariant;
use coblang_diag::{
    BoundCheckToggle, DiagnosticSink, DialectConfig, ExplicitSyntaxRelaxation, FeatureDisposition,
    RelaxedSyntaxMode, SourceMap, SymbolInterner, WarningPolicy,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_syntax::ast::CompilationGroup;
use coblang_syntax::parse_preprocessed_unit;

/// Preprocesses, lexes, and parses synthetic COBOL `src` with custom `dialect` and `policy`.
///
/// # Arguments
///
/// * `src` - Synthetic COBOL source code.
/// * `fmt` - Initial reference format (`Fixed` or `Free`).
/// * `dialect` - Active [`DialectConfig`].
/// * `policy` - Active [`WarningPolicy`].
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
fn run_parse_with(
    src: &str,
    fmt: SourceFormat,
    dialect: &DialectConfig,
    policy: WarningPolicy,
) -> Result<(CompilationGroup, DiagnosticSink)> {
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: fmt,
        dialect_config: dialect,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(policy, 256);
    let unit =
        preprocess_source_file("prog.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let mut interner = SymbolInterner::new();
    let group = parse_preprocessed_unit(&unit, dialect, &mut interner, &mut sink)?;
    Ok((group, sink))
}

/// Checks whether `sink` contains a diagnostic of `severity` whose message contains `needle`.
///
/// # Arguments
///
/// * `sink` - Populated [`DiagnosticSink`].
/// * `severity` - Expected [`DiagnosticSeverity`].
/// * `needle` - Substring expected inside the diagnostic message.
fn has_diag(sink: &DiagnosticSink, severity: DiagnosticSeverity, needle: &str) -> bool {
    sink.diagnostics()
        .iter()
        .any(|d| d.severity == severity && d.message.contains(needle))
}

/// Exercises missing headers, empty/period-only/1-line files, duplicate `IDENTIFICATION DIVISION`, and nested-unit missing `PROCEDURE DIVISION`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn missing_headers_empty_files_and_duplicate_ident_division() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);

    let (_, s_empty) = run_parse_with("", SourceFormat::Fixed, &gnu, WarningPolicy::new())?;
    assert!(has_diag(
        &s_empty,
        DiagnosticSeverity::Error,
        "PROGRAM-ID header missing"
    ));

    let (_, s_dot) = run_parse_with("       . ", SourceFormat::Fixed, &gnu, WarningPolicy::new())?;
    assert!(has_diag(
        &s_dot,
        DiagnosticSeverity::Error,
        "PROGRAM-ID header missing"
    ));

    let mut relaxed = gnu.clone();
    relaxed.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let (g_rel_empty, s_rel_empty) = run_parse_with(
        "       . ",
        SourceFormat::Fixed,
        &relaxed,
        WarningPolicy::new(),
    )?;
    assert!(!s_rel_empty.has_errors());
    assert_eq!(g_rel_empty.units.len(), 1);
    assert!(has_diag(
        &s_rel_empty,
        DiagnosticSeverity::Warning,
        "PROGRAM-ID header missing - assumed"
    ));

    let (_, s_one) = run_parse_with(
        r#"       DISPLAY "minimal"."#,
        SourceFormat::Fixed,
        &gnu,
        WarningPolicy::new(),
    )?;
    assert!(has_diag(
        &s_one,
        DiagnosticSeverity::Error,
        "PROGRAM-ID header missing"
    ));
    assert!(has_diag(
        &s_one,
        DiagnosticSeverity::Error,
        "PROCEDURE DIVISION header missing"
    ));

    let missing_all = r#"       SOURCE-COMPUTER. TEST-CPU.
       SELECT F1 ASSIGN TO "f1.dat".
       DATA DIVISION.
       FD F1.
       01 F1-REC PIC X(10).
       DISPLAY "HI".
"#;
    let (_, s_all) = run_parse_with(missing_all, SourceFormat::Fixed, &gnu, WarningPolicy::new())?;
    for expected in [
        "PROGRAM-ID header missing",
        "ENVIRONMENT DIVISION header missing",
        "CONFIGURATION SECTION header missing",
        "INPUT-OUTPUT SECTION header missing",
        "FILE-CONTROL header missing",
        "FILE SECTION header missing",
        "PROCEDURE DIVISION header missing",
    ] {
        assert!(
            has_diag(&s_all, DiagnosticSeverity::Error, expected),
            "missing `{expected}` in {:?}",
            s_all.diagnostics()
        );
    }
    Ok(())
}

/// Exercises missing `DATA DIVISION` / `FILE SECTION` headers and duplicate `IDENTIFICATION DIVISION.` headers.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn missing_data_fd_and_duplicate_ident_division() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let missing_data = "       01 WS-X PIC X.\n       GOBACK.\n";
    let (_, s_mdata) = run_parse_with(
        missing_data,
        SourceFormat::Fixed,
        &gnu,
        WarningPolicy::new(),
    )?;
    assert!(has_diag(
        &s_mdata,
        DiagnosticSeverity::Error,
        "DATA DIVISION header missing"
    ));
    assert!(has_diag(
        &s_mdata,
        DiagnosticSeverity::Error,
        "WORKING-STORAGE SECTION header missing"
    ));

    let missing_fd = "       FD F2.
       01 F2-REC PIC X.
       GOBACK.
";
    let (_, s_mfd) = run_parse_with(missing_fd, SourceFormat::Fixed, &gnu, WarningPolicy::new())?;
    assert!(has_diag(
        &s_mfd,
        DiagnosticSeverity::Error,
        "DATA DIVISION header missing"
    ));
    assert!(has_diag(
        &s_mfd,
        DiagnosticSeverity::Error,
        "FILE SECTION header missing"
    ));

    let dup_ident = r"IDENTIFICATION DIVISION.
IDENTIFICATION DIVISION.
PROGRAM-ID. OUTER-P.
IDENTIFICATION DIVISION.
PROGRAM-ID. INNER-P.
END PROGRAM INNER-P.
END PROGRAM OUTER-P.
";
    let (_, s_dup) = run_parse_with(dup_ident, SourceFormat::Free, &gnu, WarningPolicy::new())?;
    assert!(has_diag(
        &s_dup,
        DiagnosticSeverity::Error,
        "unexpected IDENTIFICATION"
    ));
    assert!(has_diag(
        &s_dup,
        DiagnosticSeverity::Error,
        "PROCEDURE DIVISION header missing"
    ));
    Ok(())
}

/// Exercises `-Wmissing-period`, `-Wterminator`, `DATE-WRITTEN` obsolete warning, `NEXT SENTENCE`, and empty `WHEN` arms.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn optional_periods_terminators_next_sentence_and_empty_when() -> Result<()> {
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    pol.apply_cli_flag("-Wterminator")?;
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);

    let src = r#"       IDENTIFICATION DIVISION
       PROGRAM-ID. P1.
       DATE-WRITTEN. 2026-11-24.
       DATA DIVISION
       WORKING-STORAGE SECTION
       77 X PIC X
       PROCEDURE DIVISION.
           DISPLAY "A"
"#;
    let (_, s_fixed) = run_parse_with(src, SourceFormat::Fixed, &gnu, pol.clone())?;
    assert!(has_diag(
        &s_fixed,
        DiagnosticSeverity::Warning,
        "optional period used"
    ));
    assert!(has_diag(
        &s_fixed,
        DiagnosticSeverity::Warning,
        "DATE-WRITTEN is obsolete in GnuCOBOL"
    ));
    assert!(has_diag(
        &s_fixed,
        DiagnosticSeverity::Error,
        "syntax error, unexpected Literal"
    ));
    assert!(has_diag(
        &s_fixed,
        DiagnosticSeverity::Warning,
        "DISPLAY statement not terminated by END-DISPLAY"
    ));

    let mut cob85_fmt = gnu.clone();
    cob85_fmt.format_variant = SourceFormatVariant::Cobol85;
    let (_, s_c85) = run_parse_with(src, SourceFormat::Fixed, &cob85_fmt, pol.clone())?;
    assert!(!s_c85.has_errors());
    assert!(has_diag(
        &s_c85,
        DiagnosticSeverity::Warning,
        "optional period used"
    ));

    let next_and_when = r"PROGRAM-ID. NW.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC 9.
PROCEDURE DIVISION.
    IF X = 1 NEXT SENTENCE END-IF.
    EVALUATE X
        WHEN 1
    END-EVALUATE.
    EVALUATE X
        WHEN 1
        WHEN OTHER
            CONTINUE
    END-EVALUATE.
";
    let (_, s_wall) = run_parse_with(next_and_when, SourceFormat::Free, &gnu, pol)?;
    assert!(has_diag(
        &s_wall,
        DiagnosticSeverity::Warning,
        "NEXT SENTENCE is archaic in GnuCOBOL"
    ));
    assert!(has_diag(
        &s_wall,
        DiagnosticSeverity::Error,
        "WHEN without imperative statement"
    ));
    assert!(has_diag(
        &s_wall,
        DiagnosticSeverity::Error,
        "fall-through to WHEN OTHER is not allowed"
    ));
    Ok(())
}

/// Exercises `-debug` and custom feature dispositions for `NEXT SENTENCE` and `missing-statement`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn next_sentence_and_empty_when_disposition_variants() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let next_and_when = r"PROGRAM-ID. NW.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC 9.
PROCEDURE DIVISION.
    IF X = 1 NEXT SENTENCE END-IF.
    EVALUATE X
        WHEN 1
    END-EVALUATE.
    EVALUATE X
        WHEN 1
        WHEN OTHER
            CONTINUE
    END-EVALUATE.
";

    let mut dbg_cfg = gnu.clone();
    dbg_cfg.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    dbg_cfg.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    dbg_cfg
        .bounds_checks
        .apply_ec_cli_flag(BoundCheckToggle::EnabledFatal, "bound");
    dbg_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::MissingStatement,
        FeatureDisposition::Warning,
    );
    let (_, s_dbg) = run_parse_with(
        next_and_when,
        SourceFormat::Free,
        &dbg_cfg,
        WarningPolicy::new(),
    )?;
    assert!(!s_dbg.has_errors());
    assert!(has_diag(
        &s_dbg,
        DiagnosticSeverity::Warning,
        "NEXT SENTENCE is archaic in GnuCOBOL"
    ));
    assert!(has_diag(
        &s_dbg,
        DiagnosticSeverity::Warning,
        "WHEN without imperative statement used"
    ));
    assert!(has_diag(
        &s_dbg,
        DiagnosticSeverity::Warning,
        "fall-through to WHEN OTHER"
    ));

    for disp in [
        FeatureDisposition::Obsolete,
        FeatureDisposition::Error,
        FeatureDisposition::Ok,
    ] {
        let mut cfg = gnu.clone();
        cfg.feature_rules
            .insert(coblang_diag::FeatureRuleKey::NextSentencePhrase, disp);
        cfg.feature_rules
            .insert(coblang_diag::FeatureRuleKey::MissingStatement, disp);
        let _ignored = run_parse_with(
            next_and_when,
            SourceFormat::Free,
            &cfg,
            WarningPolicy::new(),
        )?;
    }
    Ok(())
}

/// Exercises `-Wparentheses` abbreviated relation warnings and invalid conditional expressions.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn parentheses_warnings_and_invalid_conditional_expressions() -> Result<()> {
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);

    let paren_src = r"PROGRAM-ID. PAR.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    SWITCH-1 ON STATUS IS SW-ON OFF STATUS IS SW-OFF
    CLASS VALID-CH IS 'A' THRU 'Z'.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 A PIC 9 VALUE 1.
01 B PIC 9 VALUE 2.
01 C PIC 9 VALUE 3.
01 FLAG PIC X.
   88 IS-READY VALUE 'Y'.
01 BIT-F PIC 1(2) USAGE BIT.
PROCEDURE DIVISION.
    IF C = A AND B OR C CONTINUE END-IF.
    IF 3 = 1 OR 2 AND 3 CONTINUE END-IF.
    IF C > A AND NOT < B OR C CONTINUE END-IF.
    IF IS-READY OR SW-ON OR BIT-F OR FLAG IS VALID-CH CONTINUE END-IF.
";
    let (_, s_par) = run_parse_with(paren_src, SourceFormat::Free, &gnu, pol)?;
    assert!(!s_par.has_errors());
    assert!(has_diag(
        &s_par,
        DiagnosticSeverity::Warning,
        "suggest parentheses around AND within OR"
    ));
    assert!(has_diag(
        &s_par,
        DiagnosticSeverity::Warning,
        "suggest parentheses around OR within AND"
    ));

    let bad_cond_src = r"PROGRAM-ID. BADC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 V PIC 9.
78 C78 VALUE 'A'.
PROCEDURE DIVISION.
    IF V CONTINUE END-IF.
    IF '2' CONTINUE END-IF.
    IF C78 OR V CONTINUE END-IF.
    IF 1 AND 2 > 1 CONTINUE END-IF.
    IF (V = 1) AND V CONTINUE END-IF.
    IF V IS NUMERIC OR C78 CONTINUE END-IF.
    IF 1 == 2 CONTINUE END-IF.
    IF +
        CONTINUE.
    IF -
        CONTINUE.
    EVALUATE TRUE
        WHEN V IS 'ABC'
            CONTINUE
        WHEN V IS UNDECLARED-CLS
            CONTINUE
        WHEN V ELSE UNDECLARED-ID
            CONTINUE
    END-EVALUATE.
";
    let (_, s_bad) = run_parse_with(bad_cond_src, SourceFormat::Free, &gnu, WarningPolicy::new())?;
    for expected in [
        "incomplete expression",
        "invalid conditional expression",
        "invalid expression: boolean expected with logical operator",
        "invalid expression: unfinished expression",
        "invalid expression",
        "syntax error, unexpected Literal",
        "syntax error, unexpected Identifier",
        "syntax error, unexpected ELSE",
        "WHEN without imperative statement",
    ] {
        assert!(
            has_diag(&s_bad, DiagnosticSeverity::Error, expected),
            "missing `{expected}` in {:?}",
            s_bad.diagnostics()
        );
    }

    let iso23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let (_, s_iso) = run_parse_with(
        r#"IDENTIFICATION DIVISION.
PROGRAM-ID. B23.
PROCEDURE DIVISION.
IF B"1" CONTINUE END-IF.
"#,
        SourceFormat::Free,
        &iso23,
        WarningPolicy::new(),
    )?;
    assert!(!s_iso.has_errors());
    Ok(())
}

/// Exercises `INSPECT`, `EXAMINE`, `STRING`, `UNSTRING`, `PERFORM`, `GO TO SECTION`, and `ENTRY`/`CALL-CONVENTION` checks.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn inspect_examine_string_unstring_perform_and_conventions() -> Result<()> {
    let mut gnu = DialectConfig::for_dialect(Dialect::Gnu);
    gnu.explicit_reserved_words.insert(String::from("EXAMINE"));
    gnu.feature_rules.insert(
        coblang_diag::FeatureRuleKey::SectionExitCheck,
        FeatureDisposition::Ok,
    );
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;

    let stmt_src = r#"PROGRAM-ID. STMTD.
OPTIONS. ENTRY-CONVENTION IS COBOL.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    CALL-CONVENTION 0 IS MYCONV.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X(10).
01 Y PIC X.
01 YY PIC XX.
01 CNT PIC 9(4).
PROCEDURE DIVISION EXTERN WITH C LINKAGE.
S1 SECTION.
P-EARLY.
    CONTINUE.
P-LATE.
    PERFORM P-LATE THRU P-EARLY.
    PERFORM S1 THRU S2.
    GO TO S2.
    INSPECT X TALLYING CNT FOR ALL LEADING "A".
    INSPECT X TALLYING CNT FOR.
    INSPECT X TALLYING CNT FOR Y FOR LEADING "A".
    INSPECT X TALLYING CNT FOR ALL.
    INSPECT X REPLACING CHARACTERS BY "Z" BEFORE "A" BEFORE "B" AFTER "C" AFTER "D".
    EXAMINE X TALLYING ALL "AA" REPLACING BY "BB".
    EXAMINE X TALLYING LEADING SPACE.
    EXAMINE X TALLYING FIRST Y.
    EXAMINE X REPLACING UNTIL FIRST YY BY N"AB".
    EXAMINE X TALLYING ALL X(1).
    EXAMINE X TALLYING UNTIL FIRST ALL.
    EXAMINE X REPLACING FIRST Z"AB" BY "C".
    STRING DELIMITED BY SIZE INTO X END-STRING.
    STRING Y DELIMITED BY SIZE DELIMITED BY SPACE INTO X END-STRING.
    STRING Y DELIMITED BY SIZE END-STRING.
    STRING Y DELIMITED BY SIZE INTO END-STRING.
    UNSTRING DELIMITED BY SPACE INTO X END-UNSTRING.
    UNSTRING X DELIMITED BY SPACE Y END-UNSTRING.
    UNSTRING X DELIMITED BY SPACE DELIMITED BY SIZE INTO Y END-UNSTRING.
    UNSTRING X DELIMITED BY SPACE INTO END-UNSTRING.
    ENTRY MYCONV "e1" USING Y WITH C LINKAGE.
    CALL STDCALL "c1" USING Y RETURNING CNT WITH C LINKAGE.
    CALL "c2" C LINKAGE.
    PERFORM LENGTH(X) TIMES
        DISPLAY Y.
S2 SECTION.
    IF Y = "A" GO TO S1 END-IF.
    EVALUATE Y WHEN "A" GO TO S1 WHEN OTHER GO TO S2 END-EVALUATE.
    PERFORM 1 TIMES GO TO S1 END-PERFORM.
"#;
    let (_, sink) = run_parse_with(stmt_src, SourceFormat::Free, &gnu, pol.clone())?;
    for err_msg in [
        "CALL-CONVENTION and WITH LINKAGE are mutually exclusive",
        "missing value between ALL/LEADING/TRAILING words",
        "TALLYING clause is incomplete",
        "missing CHARACTERS/ALL/LEADING/TRAILING phrase after FOR phrase",
        "syntax error, unexpected BEFORE",
        "syntax error, unexpected AFTER",
        "single-character literal or data item expected",
        "syntax error, unexpected (",
        "syntax error, unexpected ALL",
        "syntax error, unexpected DELIMITED",
        "syntax error, unexpected END-STRING, expecting INTO",
        "syntax error, unexpected END-STRING, expecting class-name",
        "syntax error, unexpected Identifier, expecting INTO",
        "syntax error, unexpected END-UNSTRING, expecting class-name",
        "syntax error, unexpected ., expecting END-PERFORM",
    ] {
        assert!(has_diag(&sink, DiagnosticSeverity::Error, err_msg));
    }
    for warn_msg in [
        "overriding convention specified in ENTRY-CONVENTION",
        "P-EARLY is defined before P-LATE",
        "PERFORM ... THROUGH SECTION and -fsection-exit-check are mutually exclusive",
        "GO TO SECTION 'S2'",
    ] {
        assert!(has_diag(&sink, DiagnosticSeverity::Warning, warn_msg));
    }

    let cob85 = DialectConfig::for_dialect(Dialect::Cobol85);
    verify_convention_dialect_and_override_warnings(&cob85, &gnu, pol)?;
    Ok(())
}

/// Verifies `CALL-CONVENTION` / `WITH ... LINKAGE` COBOL-85 rejection and `ENTRY-CONVENTION` override warnings.
///
/// # Arguments
///
/// * `cob85` - Strict COBOL-85 [`DialectConfig`].
/// * `gnu` - `GnuCOBOL` [`DialectConfig`].
/// * `pol` - Active [`WarningPolicy`].
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_convention_dialect_and_override_warnings(
    cob85: &DialectConfig,
    gnu: &DialectConfig,
    pol: WarningPolicy,
) -> Result<()> {
    let (_, s85) = run_parse_with(
        r#"IDENTIFICATION DIVISION.
PROGRAM-ID. C85.
PROCEDURE DIVISION WITH C LINKAGE.
    CALL EXTERN "sub".
"#,
        SourceFormat::Free,
        cob85,
        pol.clone(),
    )?;
    assert!(has_diag(
        &s85,
        DiagnosticSeverity::Error,
        "WITH ... LINKAGE does not conform to COBOL 85"
    ));
    assert!(has_diag(
        &s85,
        DiagnosticSeverity::Error,
        "CALL-/ENTRY-CONVENTION does not conform to COBOL 85"
    ));

    let (_, s_override) = run_parse_with(
        r#"PROGRAM-ID. OVR.
OPTIONS. ENTRY-CONVENTION IS COBOL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 P1 PIC X.
PROCEDURE DIVISION CHAINING P1 WITH C LINKAGE.
    ENTRY "e2" RETURNING P1.
    CALL STATIC.
"#,
        SourceFormat::Free,
        gnu,
        pol,
    )?;
    assert!(has_diag(
        &s_override,
        DiagnosticSeverity::Warning,
        "overriding convention specified in ENTRY-CONVENTION"
    ));
    Ok(())
}

/// Exercises `>>COBOL-WORDS`, Micro Focus `$SET`, `-freserved=`, and `-fnot-reserved=` rules.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobol_words_mf_set_and_cli_reserved_word_directives() -> Result<()> {
    let mut gnu = DialectConfig::for_dialect(Dialect::Gnu);
    gnu.explicit_not_reserved_words.insert(String::from("FILE"));
    gnu.explicit_reserved_words
        .insert(String::from("CUSTOM-KW"));
    gnu.explicit_reserved_words
        .insert(String::from("BACKGROUND-COLOR"));
    gnu.explicit_reserved_words
        .insert(String::from("SHOUT=DISPLAY"));
    gnu.explicit_reserved_words
        .insert(String::from("YELL:SHOUT"));
    gnu.explicit_reserved_words
        .insert(String::from("BAD=NOTRESERVED*"));
    gnu.explicit_reserved_words.insert(String::from("="));

    let cw_src = r#"      >>COBOL-WORDS
      >>COBOL-WORDS RESERVE "CAT" "MOUSE"
      >>COBOL-WORDS EQUATE "VALUE" WITH "VA"
      >>COBOL-WORDS EQUATE "BREAD" WITH "BARA"
      >>COBOL-WORDS EQUATE "CHARACTER" WITH "ID"
      >>COBOL-WORDS EQUATE "PIC"
      >>COBOL-WORDS SUBSTITUTE "JUST" BY "JS"
      >>COBOL-WORDS UNDEFINE "MOUSE" "BREAD"
      >>COBOL-WORDS UNKNOWN-VERB
      $SET
      $SET SOURCEFORMAT"FIXED"
      $SET ADDRSV "DOG" "FROG"
      $SET ADDSYN "DIVISION" = "DIV"
      $SET MAKESYN "STOP" = "COMP-2"
      $SET OVERRIDE "SYNC" = "SY"
      $SET REMOVE "BREAD" (DOG)REMOVE(FROG)
      $SET ADDRSV "UNTERM
       IDENTIFICATION DIV.
       PROGRAM-ID. WDIR.
       DATA DIV.
       WORKING-STORAGE SECTION.
       01 file PIC XX VA "AB" JS.
       01 just PIC X.
       01 sync PIC X SY.
       01 cat PIC X.
       01 custom-kw PIC X.
       01 background-color PIC X.
       01 dog PIC X.
       PROCEDURE DIV.
           YELL "HI".
           COMP-2 RUN.
"#;
    let (_, sink) = run_parse_with(cw_src, SourceFormat::Fixed, &gnu, WarningPolicy::new())?;
    for expected in [
        "'NOTRESERVED*' is not a default reserved word, so cannot be aliased",
        "'BREAD' is not a default reserved word, so cannot be aliased",
        "'ID' is already reserved",
        "'BREAD' is not a reserved word",
        "'cat' is a reserved word, but isn't supported",
        "'custom-kw' is a reserved word, but isn't supported",
        "syntax error, unexpected BACKGROUND-COLOR",
    ] {
        assert!(
            has_diag(&sink, DiagnosticSeverity::Error, expected),
            "missing `{expected}` in {:?}",
            sink.diagnostics()
        );
    }

    let mut ibm_strict = DialectConfig::for_dialect(Dialect::Ibm);
    ibm_strict.relaxed_syntax = RelaxedSyntaxMode::Strict;
    ibm_strict.explicit_relax_syntax = ExplicitSyntaxRelaxation::DefaultStandard;
    ibm_strict.reserved_words.remove("BINARY-LONG");
    let bin_src = r"IDENTIFICATION DIVISION.
PROGRAM-ID. IBMW.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X USAGE BINARY-LONG VALUE 1.
";
    let (_, s_ibm_err) = run_parse_with(
        bin_src,
        SourceFormat::Free,
        &ibm_strict,
        WarningPolicy::new(),
    )?;
    assert!(s_ibm_err.has_errors());

    ibm_strict
        .explicit_reserved_words
        .insert(String::from("BINARY-LONG"));
    let (_, s_ibm_ok) = run_parse_with(
        bin_src,
        SourceFormat::Free,
        &ibm_strict,
        WarningPolicy::new(),
    )?;
    assert!(!s_ibm_ok.has_errors());
    Ok(())
}

/// Exercises minimal `PROGRAM-ID` forms (`0042`), COBOL-85 unnamed sections (`0048`), invalid `NOT (...)` conditions (`0132`), and context-sensitive aliases (`0161`).
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn minimal_program_id_unnamed_sections_and_context_aliases() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let iso14 = DialectConfig::for_dialect(Dialect::Cobol2014);
    let def_cfg = DialectConfig::for_dialect(Dialect::Default);

    // 0042 prog_1..prog_4 under Gnu, Cobol2014, and Default.
    let (_, s_p1_gnu) = run_parse_with(
        "PROGRAM-ID. prog.",
        SourceFormat::Free,
        &gnu,
        WarningPolicy::new(),
    )?;
    assert!(!s_p1_gnu.has_errors());
    let (_, s_p1_iso) = run_parse_with(
        "PROGRAM-ID. prog.",
        SourceFormat::Free,
        &iso14,
        WarningPolicy::new(),
    )?;
    assert!(has_diag(
        &s_p1_iso,
        DiagnosticSeverity::Error,
        "IDENTIFICATION DIVISION header missing"
    ));

    let (_, s_p2_gnu) = run_parse_with(
        "PROGRAM-ID. prog",
        SourceFormat::Free,
        &gnu,
        WarningPolicy::new(),
    )?;
    assert!(has_diag(
        &s_p2_gnu,
        DiagnosticSeverity::Warning,
        "PROGRAM-ID. header missing - assumed"
    ));
    let (_, s_p2_iso) = run_parse_with(
        "PROGRAM-ID. prog",
        SourceFormat::Free,
        &iso14,
        WarningPolicy::new(),
    )?;
    assert!(has_diag(
        &s_p2_iso,
        DiagnosticSeverity::Error,
        "syntax error, unexpected end of file, expecting ."
    ));
    let (_, s_p2_def) = run_parse_with(
        "PROGRAM-ID. prog",
        SourceFormat::Free,
        &def_cfg,
        WarningPolicy::new(),
    )?;
    assert!(!s_p2_def.has_errors());
    let mut rel_def = def_cfg;
    rel_def.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let (_, s_p2_rel) = run_parse_with(
        "PROGRAM-ID. prog",
        SourceFormat::Free,
        &rel_def,
        WarningPolicy::new(),
    )?;
    assert!(has_diag(
        &s_p2_rel,
        DiagnosticSeverity::Warning,
        "PROGRAM-ID. header missing - assumed"
    ));
    Ok(())
}

/// Exercises bare `PROGRAM-ID.` / `PROGRAM-ID` missing-name diagnostics under `GnuCOBOL` and ISO dialects.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn bare_program_id_missing_name_diagnostics() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let iso14 = DialectConfig::for_dialect(Dialect::Cobol2014);
    let (_, s_p3_gnu) = run_parse_with(
        "PROGRAM-ID.",
        SourceFormat::Free,
        &gnu,
        WarningPolicy::new(),
    )?;
    assert!(has_diag(
        &s_p3_gnu,
        DiagnosticSeverity::Error,
        "syntax error, unexpected ."
    ));
    let (_, s_p3_dot) = run_parse_with(
        "PROGRAM-ID. .",
        SourceFormat::Free,
        &gnu,
        WarningPolicy::new(),
    )?;
    assert!(has_diag(
        &s_p3_dot,
        DiagnosticSeverity::Error,
        "syntax error, unexpected ."
    ));

    let (_, s_p4_gnu) =
        run_parse_with("PROGRAM-ID", SourceFormat::Free, &gnu, WarningPolicy::new())?;
    assert!(has_diag(
        &s_p4_gnu,
        DiagnosticSeverity::Warning,
        "PROGRAM-ID. header missing - assumed"
    ));
    assert!(has_diag(
        &s_p4_gnu,
        DiagnosticSeverity::Error,
        "PROGRAM-ID header missing"
    ));
    let (_, s_p4_iso) = run_parse_with(
        "PROGRAM-ID",
        SourceFormat::Free,
        &iso14,
        WarningPolicy::new(),
    )?;
    assert!(has_diag(
        &s_p4_iso,
        DiagnosticSeverity::Error,
        "syntax error, unexpected end of file, expecting ."
    ));
    let (_, s_p4_more) = run_parse_with(
        "PROGRAM-ID + .",
        SourceFormat::Free,
        &gnu,
        WarningPolicy::new(),
    )?;
    assert!(has_diag(
        &s_p4_more,
        DiagnosticSeverity::Error,
        "expected program name after `PROGRAM-ID`"
    ));
    Ok(())
}

/// Exercises COBOL-85 unnamed sections, invalid parenthesized `NOT`/`IS` operators, and context-sensitive aliases.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobol85_unnamed_sections_and_context_aliases() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let cob85 = DialectConfig::for_dialect(Dialect::Cobol85);
    let (_, s_u1) = run_parse_with(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. U1.\nPROCEDURE DIVISION.\nDISPLAY 'A'.\nS1 SECTION.\nDISPLAY 'B'.\n",
        SourceFormat::Free,
        &cob85,
        WarningPolicy::new(),
    )?;
    assert!(!s_u1.has_errors());
    let (_, s_u2) = run_parse_with(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. U2.\nPROCEDURE DIVISION.\nP1.\nDISPLAY 'A'.\nS1 SECTION.\nDISPLAY 'B'.\n",
        SourceFormat::Free,
        &cob85,
        WarningPolicy::new(),
    )?;
    assert!(!s_u2.has_errors());

    // 0132: invalid parenthesized operator after NOT / IS with condition terminators, verbs, period, and EOF.
    for cond_src in [
        "PROGRAM-ID. C1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 N PIC 9.\nPROCEDURE DIVISION.\nIF N NOT (LESS OR EQUALS) 0 CONTINUE END-IF.\n",
        "PROGRAM-ID. C2.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 N PIC 9.\nPROCEDURE DIVISION.\nIF N IS (<) 0 THEN CONTINUE END-IF.\n",
        "PROGRAM-ID. C3.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 N PIC 9.\nPROCEDURE DIVISION.\nIF N NOT (LESS.\n",
        "PROGRAM-ID. C4.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 N PIC 9.\nPROCEDURE DIVISION.\nIF N NOT (LESS",
        "PROGRAM-ID. C5.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 N PIC 9.\nPROCEDURE DIVISION.\nIF N NOT (<) 0.\n",
        "PROGRAM-ID. C6.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 N PIC 9.\nPROCEDURE DIVISION.\nIF N NOT (<) 0",
    ] {
        let (_, s_c) = run_parse_with(cond_src, SourceFormat::Free, &gnu, WarningPolicy::new())?;
        assert!(has_diag(
            &s_c,
            DiagnosticSeverity::Error,
            "invalid expression: unfinished expression"
        ));
    }

    // 0161: context-sensitive -freserved=XX*=BYTE-LENGTH alias.
    let mut ctx_alias = gnu;
    ctx_alias
        .explicit_reserved_words
        .insert(String::from("XX*=BYTE-LENGTH"));
    ctx_alias
        .explicit_reserved_words
        .insert(String::from("NADA=ZERO"));
    let (g_ctx, s_ctx) = run_parse_with(
        r"IDENTIFICATION DIVISION.
PROGRAM-ID. CTX.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 XX PIC 99.
01 X CONSTANT AS XX OF XX.
PROCEDURE DIVISION.
    MOVE NADA TO XX.
    MOVE X TO XX.
    DISPLAY XX NO ADVANCING END-DISPLAY.
    STOP RUN.
",
        SourceFormat::Free,
        &ctx_alias,
        WarningPolicy::new(),
    )?;
    assert!(
        !s_ctx.has_errors(),
        "unexpected diags: {:?}",
        s_ctx.diagnostics()
    );
    assert_eq!(g_ctx.units.len(), 1);
    Ok(())
}

/// Exercises continuation-line buffer overrun (`lib.rs`), AST `.span()` accessors, `stmt_diag`, `word_directives`, and `parser/mod` edge branches.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn continuation_overrun_ast_spans_and_directive_recovery_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);

    // 529 consecutive '-' continuation lines in fixed format -> overrun error in lib.rs.
    let mut cont_src = String::from(
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. CONT.\n       PROCEDURE DIVISION.\n           DISPLAY \"A\n",
    );
    for _ in 0..530 {
        cont_src.push_str("      -    \"B\n");
    }
    cont_src.push_str("      -    \"C\".\n");
    let (_, s_cont) = run_parse_with(&cont_src, SourceFormat::Fixed, &gnu, WarningPolicy::new())?;
    assert!(has_diag(
        &s_cont,
        DiagnosticSeverity::Error,
        "buffer overrun - too many continuation lines"
    ));

    // Exercise Stmt::span, ReportLineClauseAst::span, and ScreenClauseAst::span.
    let (grp_spans, _) = run_parse_with(
        r#"IDENTIFICATION DIVISION.
PROGRAM-ID. SPANS.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT RFILE ASSIGN TO "r.txt".
DATA DIVISION.
FILE SECTION.
FD RFILE REPORT IS R1.
WORKING-STORAGE SECTION.
01 W PIC X.
REPORT SECTION.
RD R1.
01 GRP1 TYPE DETAIL LINE 1.
   05 F1 COLUMN 1 PIC X SOURCE W.
SCREEN SECTION.
01 SCR1.
   05 LINE 1 COL 1 VALUE "A" BELL.
   05 AT 0201 PIC X USING W OCCURS 2.
PROCEDURE DIVISION.
    ACCEPT OMITTED.
    CONTINUE.
"#,
        SourceFormat::Free,
        &gnu,
        WarningPolicy::new(),
    )?;
    if let Some(coblang_syntax::ast::CompilationUnit::Program(p)) = grp_spans.units.first() {
        for s in &p.procedure.initial_sentences {
            for st in &s.statements {
                let _ignored = st.span();
            }
        }
        for rd in &p.data.report_section {
            for g in &rd.groups {
                for lc in &g.line_clauses {
                    let _ignored = lc.span();
                }
            }
        }
        for se in &p.data.screen_section {
            for cl in &se.clauses {
                let _ignored = cl.span();
            }
        }
    }
    Ok(())
}

/// Exercises `$SET`, `>>COBOL-WORDS`, quoted `>>SOURCE FORMAT`, and `missing-statement` disposition variants.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn free_directives_and_missing_stmt_dispositions() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut dir_cfg = gnu.clone();
    dir_cfg.explicit_reserved_words.insert(String::from("=BAD"));
    dir_cfg.explicit_reserved_words.insert(String::from("BAD="));
    dir_cfg
        .explicit_reserved_words
        .insert(String::from("ALIAS1=STOP"));
    dir_cfg
        .explicit_not_reserved_words
        .insert(String::from("ALIAS1"));
    for free_dir in [
        ">>SOURCE FORMAT \"FREE\"\nPROGRAM-ID. D1.\n",
        ">>SOURCE FORMAT IS 'FIXED'\n       PROGRAM-ID. D2.\n",
        ">>SOURCE\nPROGRAM-ID. D3.\n",
        ">>\nPROGRAM-ID. D4.\n",
        ">>TURN EC-ALL CHECKING ON\nPROGRAM-ID. D5.\n",
        "$SET\n$\n$OTHER\n$SET ADDRSV '' 'K1'\n>>COBOL-WORDS-EXTRA\n>>COBOL-WORDS EQUATE 'A' BY 'B'\n>>COBOL-WORDS SUBSTITUTE 'NOTRES' BY 'X'\nPROGRAM-ID. D6.\n",
    ] {
        let _ignored =
            run_parse_with(free_dir, SourceFormat::Free, &dir_cfg, WarningPolicy::new())?;
    }
    let mut rel_gnu = gnu.clone();
    rel_gnu.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let (_, s_qfmt_rel) = run_parse_with(
        ">>SOURCE FORMAT \"FREE\"\nPROGRAM-ID. D7.\n",
        SourceFormat::Free,
        &rel_gnu,
        WarningPolicy::new(),
    )?;
    assert!(has_diag(
        &s_qfmt_rel,
        DiagnosticSeverity::Error,
        "invalid SOURCE directive option"
    ));

    for disp in [
        Some(FeatureDisposition::Warning),
        Some(FeatureDisposition::Error),
        Some(FeatureDisposition::Ok),
        None,
    ] {
        let mut ms_cfg = gnu.clone();
        if let Some(d) = disp {
            ms_cfg
                .feature_rules
                .insert(coblang_diag::FeatureRuleKey::MissingStatement, d);
        }
        let _ignored = run_parse_with(
            r#"PROGRAM-ID. MSD.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 EXTERN PIC X(2).
01 TALLY PIC 99.
PROCEDURE DIVISION.
S1 SECTION.
P1.
    IF EXTERN = "AA"
    ELSE
        CONTINUE
    END-IF.
    INSPECT EXTERN TALLYING TALLY FOR CHARACTERS AFTER "A" BEFORE "B".
    EXAMINE EXTERN TALLYING ALL "A".
    EXAMINE EXTERN TALLYING ALL EXTERN.
    EXAMINE EXTERN TALLYING ALL (1 + 2.
    PERFORM P1 OF S1 THRU P2 OF S1.
    GO TO P2 OF S1.
P2.
    ENTRY "sub1" WITH STDCALL LINKAGE.
"#,
            SourceFormat::Free,
            &ms_cfg,
            WarningPolicy::new(),
        )?;
    }
    Ok(())
}

/// Exercises `parser/mod.rs` unit headers, nested function/program recovery, OO `IMPLEMENTS`, and `PROCESS`/`CBL` cards.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn mod_unit_headers_implements_and_card_recovery_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    for mod_src in [
        "BEGIN A B. PROCEDURE DIVISION. STOP RUN.",
        "BEGIN A B",
        "IDENTIFICATION DIVISION. PROGRAM-ID. OUTER1. PROCEDURE DIVISION. STOP RUN. IDENTIFICATION DIVISION. FUNCTION-ID. BADFN. DATA DIVISION. LINKAGE SECTION. 01 R PIC 9. PROCEDURE DIVISION RETURNING R. END FUNCTION BADFN. END PROGRAM OUTER1.",
        "IDENTIFICATION DIVISION. FUNCTION-ID. OUTERFN. DATA DIVISION. LINKAGE SECTION. 01 R PIC 9. PROCEDURE DIVISION RETURNING R. GOBACK. IDENTIFICATION DIVISION. FUNCTION-ID. INNERFN. DATA DIVISION. LINKAGE SECTION. 01 R2 PIC 9. PROCEDURE DIVISION RETURNING R2. END FUNCTION INNERFN. IDENTIFICATION DIVISION. PROGRAM-ID. INNERPR. END PROGRAM INNERPR. END FUNCTION OUTERFN.",
        "IDENTIFICATION DIVISION. CLASS-ID. C1 IMPLEMENTS I1 I2. END PROGRAM C1.",
        "IDENTIFICATION DIVISION. INTERFACE-ID. IF1 IMPLEMENTS I1 + . END INTERFACE WRONG.",
        "PROCESS NOADV\nCBL ARITH(EXTEND)\n@OPTIONS MAIN\nIDENTIFICATION DIVISION.\nPROGRAM-ID. CARDS.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 EJECT PIC X.\nPROCEDURE DIVISION.\n    SKIP1\n    TITLE \"MY TITLE\"\n    TITLE\n    MOVE 'A' TO EJECT.\n",
    ] {
        let mut pol = WarningPolicy::new();
        pol.apply_cli_flag("-Wall")?;
        let _ignored = run_parse_with(mod_src, SourceFormat::Free, &gnu, pol.clone())?;
        let ibm = DialectConfig::for_dialect(Dialect::Ibm);
        let _ignored = run_parse_with(mod_src, SourceFormat::Free, &ibm, pol)?;
    }

    // Also test PROCESS / CBL cards via parse_tokens_with_limits (empty root_line_map branch).
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &gnu,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
    let unit = preprocess_source_file(
        "cards.cob",
        Path::new("."),
        "PROCESS OPT1.\nCBL\nPROGRAM-ID. C2.\n",
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let mut interner = SymbolInterner::new();
    let eof_span = coblang_common::SourceSpan::new(
        unit.root_file_id,
        coblang_common::ByteOffset::ZERO,
        coblang_common::ByteLength::ZERO,
        coblang_common::ExpansionId::ROOT,
    );
    let toks =
        coblang_syntax::lexer::lex_tokens(&unit.tokens, eof_span, &gnu, &mut interner, &mut sink)?;
    let _ignored = coblang_syntax::parser::parse_tokens_with_limits(
        &toks,
        eof_span,
        &gnu,
        coblang_syntax::ParserLimits::default(),
        &mut interner,
        &mut sink,
    )?;
    Ok(())
}
