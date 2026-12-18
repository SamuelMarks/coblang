//! Branch and line coverage suite for `lexer.rs`, `stmt_diag.rs`, `word_directives.rs`, `parser/mod.rs`, `ident_env.rs`, and `expr_cond.rs`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, Dialect, ExpansionId, FileId, Result, SourceFormat, SourceSpan,
};
use coblang_diag::{
    BoundCheckToggle, DiagnosticSink, DialectConfig, ExplicitSyntaxRelaxation, FeatureDisposition,
    SourceMap, SymbolInterner, WarningPolicy, dialect_conf::CliIntrinsicImportMode,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, LineIndicator, MarginZone, NormalizedLine, PpToken,
    PpTokenKind, PreprocessConfig, SpacingHint, preprocess_source_file,
};
use coblang_syntax::lexer::lex_tokens;
use coblang_syntax::parser::{ParserLimits, parse_tokens, parse_tokens_with_limits};
use coblang_syntax::{StringPrefix, Token, TokenKind, WordRole, parse_preprocessed_unit};

/// Preprocesses, lexes, and parses synthetic `src` under `fmt`, `dialect`, and `policy`.
///
/// # Arguments
///
/// * `src` - Synthetic COBOL source code.
/// * `fmt` - Source reference format (`Fixed` or `Free`).
/// * `dialect` - Active [`DialectConfig`].
/// * `policy` - Active [`WarningPolicy`].
///
/// # Errors
///
/// Propagates preprocessing, lexing, or parsing capacity errors.
fn parse_src(
    src: &str,
    fmt: SourceFormat,
    dialect: &DialectConfig,
    policy: WarningPolicy,
) -> Result<DiagnosticSink> {
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: fmt,
        dialect_config: dialect,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(policy, 512);
    let unit = preprocess_source_file("cov.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let mut interner = SymbolInterner::new();
    let _ignored = parse_preprocessed_unit(&unit, dialect, &mut interner, &mut sink)?;
    Ok(sink)
}

/// Constructs a synthetic [`PpToken`] for targeted lexer branch tests.
///
/// # Arguments
///
/// * `kind` - Preprocessor token classification.
/// * `text` - Raw token text.
/// * `spacing` - Preceding whitespace hint.
fn mk_pp(kind: PpTokenKind, text: &str, spacing: SpacingHint) -> PpToken {
    PpToken {
        kind,
        text: String::from(text),
        span: SourceSpan::new(
            FileId::new(1),
            ByteOffset::ZERO,
            ByteLength::new(1),
            ExpansionId::ROOT,
        ),
        zone: MarginZone::AreaB,
        spacing,
    }
}

/// Exercises remaining `lexer.rs` radix literals and float/word limits.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn lexer_radix_gcos_comma_and_limit_branches() -> Result<()> {
    // 1. Cobol2023 comment-paragraph Ok disposition + @OPTIONS variations + ACUCOBOL B#/O#/X#/H# literals.
    let mut iso23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    iso23.enable_gcobol_flavor();
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let _ignored = parse_src(
        "IDENTIFICATION DIVISION.
AUTHOR. ALICE.
PROGRAM-ID. C23.
",
        SourceFormat::Free,
        &iso23,
        pol.clone(),
    )?;

    let acu = DialectConfig::for_dialect(Dialect::Acu);
    let long_word = "A".repeat(65);
    let long_bin65 = "1".repeat(65);
    let long_bin40_ok = format!("{}1", "0".repeat(39));
    let long_hex17 = "F".repeat(17);
    let acu_src = format!(
        r"@OPTIONS
@OPT
@OPTIONSA
@OPTIONS1
@OPTIONS-
IDENTIFICATION DIVISION.
PROGRAM-ID. ACULIT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 {long_word} PIC 9 VALUE B#101.
01 V2 PIC 99 VALUE O#77.
01 V3 PIC 999 VALUE X#1aF.
01 V4 PIC 999 VALUE H#9f.
01 V5 PIC 9 VALUE B#.
01 V6 PIC 9 VALUE B#2.
01 V6O PIC 9 VALUE O#8.
01 V6X PIC 9 VALUE X#1G.
01 V6L PIC 9 VALUE X#100000000.
01 V6B PIC 9 VALUE B#{long_bin40_ok}.
01 V7 PIC 9 VALUE X#{long_hex17}.
01 V8 PIC 9 VALUE B#{long_bin65}.
01 V9 PIC X(4) VALUE NX'004G'.
01 V10 PIC X(4) VALUE NX'00412'.
01 V11 PIC X(4) VALUE B'102'.
01 V12 PIC X(4) VALUE B'{long_bin65}'.
PROCEDURE DIVISION.
1000.
    STOP B'101'.
    STOP B''.
    STOP B'2'.
    STOP B'{long_bin65}'.
    STOP X'{long_hex17}'.
    STOP X'1G'.
"
    );
    let _ignored = parse_src(&acu_src, SourceFormat::Free, &acu, pol.clone())?;

    // Unconformable ACUCOBOL literal under strict Cobol85 + relaxed 65-char word warning.
    let cob85 = DialectConfig::for_dialect(Dialect::Cobol85);
    let _ignored = parse_src(
        "IDENTIFICATION DIVISION.
PROGRAM-ID. A85.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 V PIC 9 VALUE B#1.
",
        SourceFormat::Free,
        &cob85,
        pol.clone(),
    )?;
    let mut rel_gnu = DialectConfig::for_dialect(Dialect::Gnu);
    rel_gnu.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let _ignored = parse_src(
        &format!(
            "PROGRAM-ID. RW.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 {long_word} PIC X.
01 G64 PIC 9(12) VALUE X#100000000.
"
        ),
        SourceFormat::Free,
        &rel_gnu,
        pol.clone(),
    )?;

    // HP COBOL octal % empty, >22 digits, u64 overflow, and invalid digit + dialect rejected string literal.
    let mut hp_cfg = DialectConfig::for_dialect(Dialect::Cobol85);
    hp_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::HpOctalLiterals,
        FeatureDisposition::Ok,
    );
    let oct23 = "7".repeat(23);
    let _ignored = parse_src(
        &format!(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. HPO.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 A PIC 9 VALUE %.\n01 B PIC 9 VALUE %{oct23}.\n01 C PIC 9 VALUE %1777777777777777777777.\n01 D PIC 9 VALUE %8.\n01 E PIC X VALUE BX'0F'.\n"
        ),
        SourceFormat::Free,
        &hp_cfg,
        pol,
    )?;
    Ok(())
}

/// Exercises `lexer.rs` GCOS EBCDIC symbolic character sequences, decimal-comma fusion, and float mantissa/exponent slices.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn lexer_gcos_comma_and_float_pp_slices() -> Result<()> {
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let mut gcos = DialectConfig::for_dialect(Dialect::Gnu);
    gcos.feature_rules.insert(
        coblang_diag::FeatureRuleKey::EbcdicSymbolicCharacters,
        FeatureDisposition::Ok,
    );
    let _ignored = parse_src(
        r#"IDENTIFICATION DIVISION.
PROGRAM-ID. GC1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 A PIC X(10) VALUE "abc"NL"def".
01 B PIC X(10) VALUE ""65, 66"".
01 C PIC X(10) VALUE "", 65,, 999, BAD,"".
01 D PIC X(10) VALUE ""65,
01 E PIC X(10) VALUE "plain" NEXT-WORD.
"#,
        SourceFormat::Free,
        &gcos,
        WarningPolicy::new(),
    )?;

    // Direct PpToken slices for trailing comma at EOF, unclosed quote, GCOS non-matching quote / non-string continuation,
    // decimal-comma edge cases, numeric label at EOF, 3-digit level non-match, 37-digit float mantissa, and scientific lookahead.
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let long_mantissa = format!("{}.0E1", "9".repeat(37));
    let pp_cases: Vec<Vec<PpToken>> = vec![
        // GCOS ending at EOF without closing string + ending at mismatched single quote + ending at non-string after space.
        vec![
            mk_pp(PpTokenKind::StringLiteral, r#""a""#, SpacingHint::Space),
            mk_pp(PpTokenKind::Word, "65", SpacingHint::Tight),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
        ],
        vec![
            mk_pp(PpTokenKind::StringLiteral, r#""""#, SpacingHint::Space),
            mk_pp(PpTokenKind::Word, "65", SpacingHint::Space),
            mk_pp(PpTokenKind::StringLiteral, "'b'", SpacingHint::Space),
        ],
        vec![mk_pp(
            PpTokenKind::StringLiteral,
            r#""unclosed"#,
            SpacingHint::Space,
        )],
        // Decimal-Point IS COMMA followed by trailing ',', ',5', ',A', '1,2,3', '1,2;5', '1,2 3', '1,A'.
        vec![
            mk_pp(PpTokenKind::Word, "DECIMAL-POINT", SpacingHint::Newline),
            mk_pp(PpTokenKind::Word, "COMMA", SpacingHint::Space),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Space),
            mk_pp(PpTokenKind::Word, "5", SpacingHint::Tight),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Space),
            mk_pp(PpTokenKind::Word, "A", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "1", SpacingHint::Space),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "2", SpacingHint::Tight),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "3", SpacingHint::Tight),
            mk_pp(PpTokenKind::SeparatorPunct, ";", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "4", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "1", SpacingHint::Space),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "2", SpacingHint::Tight),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            mk_pp(PpTokenKind::Period, ".", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "1", SpacingHint::Space),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "2", SpacingHint::Tight),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "3", SpacingHint::Space),
            mk_pp(PpTokenKind::Word, "1", SpacingHint::Space),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "2", SpacingHint::Tight),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "X", SpacingHint::Tight),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Space),
        ],
        // Float mantissa empty (.E1), >36 sig digits, '1E' at EOF, '1E+2', '1E+', '1E.5', '1EA', and 3-digit newline number at EOF.
        vec![
            mk_pp(PpTokenKind::Word, ".E1", SpacingHint::Newline),
            mk_pp(PpTokenKind::Word, &long_mantissa, SpacingHint::Newline),
            mk_pp(PpTokenKind::Word, "1.5E", SpacingHint::Newline),
            mk_pp(PpTokenKind::Word, "1.5E+", SpacingHint::Newline),
            mk_pp(PpTokenKind::Word, "1.5E.2", SpacingHint::Newline),
            mk_pp(PpTokenKind::Word, "1.5EX", SpacingHint::Newline),
            mk_pp(PpTokenKind::Word, "100", SpacingHint::Newline),
        ],
    ];
    for case in &pp_cases {
        let _ignored = lex_tokens(case, eof_sp, &gcos, &mut interner, &mut sink)?;
    }
    Ok(())
}

/// Exercises remaining `word_directives.rs`, `stmt_diag.rs`, and `parser/mod.rs` branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn word_directives_stmt_diag_and_mod_remaining_branches() -> Result<()> {
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let mut gnu = DialectConfig::for_dialect(Dialect::Gnu);
    gnu.explicit_not_reserved_words.insert(String::from("STOP"));

    // Synthetic NormalizedLines to cover free-form '$', quoted '>>SOURCE FORMAT', empty '$SET', '$OTHER',
    // unknown COBOL-WORDS sub-clauses, SUBSTITUTE non-reserved RHS, and trailing word boundary in strip_cobol_words_prefix.
    let mk_ln = |indicator: LineIndicator, code: &str| NormalizedLine {
        line_no: 1,
        sequence: String::new(),
        indicator,
        zone: MarginZone::AreaB,
        code: String::from(code),
        span: eof_sp,
        listing_control: None,
    };
    let root_lines = vec![
        mk_ln(LineIndicator::NormalSpace, "  $"),
        mk_ln(LineIndicator::NormalSpace, "  $OTHER"),
        mk_ln(LineIndicator::NormalSpace, "  $SET UNKNOWNKEY ADDRSV 'W1'"),
        mk_ln(LineIndicator::NormalSpace, r#"  >>SOURCE FORMAT IS "FREE""#),
        mk_ln(LineIndicator::NormalSpace, "  >>SOURCE FORMAT 'FIXED'"),
        mk_ln(LineIndicator::NormalSpace, "  >>SOURCE FORMAT FREE"),
        mk_ln(LineIndicator::NormalSpace, "  >>SOURCE"),
        mk_ln(LineIndicator::NormalSpace, "  >>COBOL-WORDSX"),
        mk_ln(
            LineIndicator::NormalSpace,
            r#"  >>COBOL-WORDS SUBSTITUTE "NOTRES" BY "X""#,
        ),
    ];
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &gnu,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let mut unit =
        preprocess_source_file("dir.cob", Path::new("."), "", &pp_cfg, &mut sm, &mut sink)?;
    unit.root_lines = root_lines;
    let _ignored = parse_preprocessed_unit(&unit, &gnu, &mut interner, &mut sink)?;

    // Relaxed mode downgrade of pre-emitted 'PROGRAM-ID header missing' from quoted >>SOURCE FORMAT.
    let mut rel_gnu = DialectConfig::for_dialect(Dialect::Gnu);
    rel_gnu.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let mut sink_rel = DiagnosticSink::new(WarningPolicy::new(), 64);
    unit.root_lines = vec![mk_ln(
        LineIndicator::NormalSpace,
        r#">>SOURCE FORMAT "FREE""#,
    )];
    let _ignored = parse_preprocessed_unit(&unit, &rel_gnu, &mut interner, &mut sink_rel)?;
    assert!(!sink_rel.has_errors());
    Ok(())
}

/// Exercises listing directives (`EJECT`, `SKIP2`, `TITLE`, `CBL`) via synthetic token streams.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn listing_directives_and_card_eof_token_streams() -> Result<()> {
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let mk_word = |int: &mut SymbolInterner, w: &str| -> Result<Token> {
        let sym = int.intern(w)?;
        Ok(Token {
            kind: TokenKind::Word {
                sym,
                area: MarginZone::AreaB,
                role: WordRole::ContextSoftWord,
            },
            span: eof_sp,
        })
    };
    let dot = Token {
        kind: TokenKind::Period,
        span: eof_sp,
    };
    let listing_toks = vec![
        mk_word(&mut interner, "PROCESS")?,
        mk_word(&mut interner, "IDENTIFICATION")?,
        mk_word(&mut interner, "DIVISION")?,
        dot.clone(),
        mk_word(&mut interner, "PROGRAM-ID")?,
        dot.clone(),
        mk_word(&mut interner, "LP")?,
        dot.clone(),
        mk_word(&mut interner, "DATA")?,
        mk_word(&mut interner, "DIVISION")?,
        dot.clone(),
        mk_word(&mut interner, "WORKING-STORAGE")?,
        mk_word(&mut interner, "SECTION")?,
        dot.clone(),
        Token {
            kind: TokenKind::IntegerLit(interner.intern("01")?),
            span: eof_sp,
        },
        mk_word(&mut interner, "SKIP2")?,
        mk_word(&mut interner, "PIC")?,
        mk_word(&mut interner, "X")?,
        dot.clone(),
        mk_word(&mut interner, "EJECT")?,
        mk_word(&mut interner, "TITLE")?,
        Token {
            kind: TokenKind::StringLit {
                prefix: StringPrefix::Plain,
                bytes: b"HDR".to_vec(),
            },
            span: eof_sp,
        },
        mk_word(&mut interner, "TITLE")?,
        mk_word(&mut interner, "PROCEDURE")?,
        mk_word(&mut interner, "DIVISION")?,
        dot.clone(),
        mk_word(&mut interner, "MOVE")?,
        Token {
            kind: TokenKind::StringLit {
                prefix: StringPrefix::Plain,
                bytes: b"A".to_vec(),
            },
            span: eof_sp,
        },
        mk_word(&mut interner, "TO")?,
        mk_word(&mut interner, "SKIP2")?,
        dot,
        Token {
            kind: TokenKind::Eof,
            span: eof_sp,
        },
    ];
    let _ignored = parse_tokens(&listing_toks, eof_sp, &gnu, &mut interner, &mut sink)?;
    let card_eof_toks = vec![
        mk_word(&mut interner, "CBL")?,
        mk_word(&mut interner, "OPT1")?,
        Token {
            kind: TokenKind::Eof,
            span: eof_sp,
        },
    ];
    let _ignored = parse_tokens_with_limits(
        &card_eof_toks,
        eof_sp,
        &gnu,
        ParserLimits::default(),
        &mut interner,
        &mut sink,
    )?;
    Ok(())
}

/// Exercises `parser/mod.rs` missing division headers, nested `FUNCTION-ID`, `OBJECT IMPLEMENTS`, and `stmt_diag.rs` bounds/linkage checks.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn mod_headers_and_stmt_diag_remaining_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    for src in [
        "IDENTIFICATION DIVISION.
PROGRAM-ID. ID1.
IDENTIFICATION FOO.
PROCEDURE FOO.
",
        "PROGRAM-ID. TALLY1.
PROCEDURE DIVISION.
    EXAMINE X TALLYING ALL 'A'.
",
        "PROGRAM-ID. TALLY2.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X.
PROCEDURE DIVISION.
    EXAMINE X TALLYING ALL 'A'.
",
        "IDENTIFICATION DIVISION.
PROGRAM-ID. OUTERP.
PROCEDURE DIVISION.
    STOP RUN.
FUNCTION-ID. NESTF.
DATA DIVISION.
LINKAGE SECTION.
01 R PIC 9.
PROCEDURE DIVISION RETURNING R.
    GOBACK.
END FUNCTION NESTF.
END PROGRAM OUTERP.
",
        "IDENTIFICATION DIVISION.
CLASS-ID. CLS1.
OBJECT.
IMPLEMENTS IFC1 IFC2
DATA DIVISION.
END OBJECT.
END CLASS CLS1.
",
    ] {
        let _ignored = parse_src(src, SourceFormat::Free, &gnu, pol.clone())?;
    }

    // stmt_diag.rs remaining branches: shadowed EXTERN in ENTRY, ENTRY without OPTIONS. ENTRY-CONVENTION,
    // EnabledFatal ref_mod without subscript, EXAMINE unclosed paren at EOF, PERFORM S1 THRU S1, PERFORM P1 THRU P2, GO TO P1.
    let mut refmod_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    refmod_cfg.bounds_checks.refmod = BoundCheckToggle::EnabledFatal;
    let _ignored = parse_src(
        r#"IDENTIFICATION DIVISION.
PROGRAM-ID. SD1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 EXTERN PIC X.
PROCEDURE DIVISION.
S1 SECTION.
P1.
    IF EXTERN = "A" NEXT SENTENCE END-IF.
    ENTRY EXTERN.
    CALL "sub" WITH C LINKAGE.
    PERFORM S1 THRU S1.
    PERFORM P1 THRU P2.
    GO TO P1.
P2.
    EXAMINE EXTERN REPLACING ALL (1 + 2"#,
        SourceFormat::Free,
        &refmod_cfg,
        pol,
    )?;
    Ok(())
}

/// Exercises remaining `ident_env.rs` and `expr_cond.rs` branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn ident_env_and_expr_cond_remaining_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;

    // ident_env.rs: CLASS-ID modifiers, INTERFACE-ID USING/INHERITS, period in comment header,
    // CONFIGURATION SECTION out-of-order across dialects/dispositions, SEGMENT-LIMIT, LOCALE,
    // REPOSITORY PROGRAM AS / CLASS USING, SELECT LINE ADVANCING / PRINTER / RECORD SEQUENTIAL /
    // RELATIVE / DELIMITER / SHARING / SUPPRESS / SOURCE IS.
    for env_src in [
        r#"IDENTIFICATION DIVISION.
CLASS-ID. CMOD IS FINAL ABSTRACT PUBLIC INTERNAL PARTIAL INHERITS BASE1 USING T1 T2.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
OBJECT-COMPUTER. OC1 SEGMENT-LIMIT IS 40.
SOURCE-COMPUTER. SC1.
SPECIAL-NAMES.
    LOCALE L1 IS "en_US.UTF-8"
    LOCALE L2
    LOCALE 123
    SYMBOLIC 123
    CLASS C1 IS "A" IS "B".
REPOSITORY.
    PROGRAM P1 AS "p1_ext"
    PROGRAM P2
    PROGRAM .
    REPOSITORY.
    CLASS BC1 USING P1 P2 .
    CLASS BC2 USING 123.
END CLASS CMOD.
IDENTIFICATION DIVISION.
INTERFACE-ID. IMOD INHERITS IB1 USING U1 U2 AS "imod_ext".
END INTERFACE IMOD.
IDENTIFICATION DIVISION.
INTERFACE-ID. IMOD2 INHERITS 123 USING 456.
END INTERFACE IMOD2.
IDENTIFICATION DIVISION.
CLASS-ID. CMOD2 INHERITS 123 USING 456.
END CLASS CMOD2.
"#,
        r#"IDENTIFICATION DIVISION.
PROGRAM-ID. ENV2.
AUTHOR. .
ENVIRONMENT DIVISION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO LINE ADVANCING "f1.txt" DELIMITER IS STANDARD-1 SHARING WITH NO OTHER.
    SELECT OPTIONAL F2 ASSIGN TO PRINTER LINE ADVANCING.
    SELECT F3 ASSIGN TO PRINTER "lp0" SHARING WITH READ ONLY.
    SELECT F4 ASSIGN TO DISK RECORD SEQUENTIAL SHARING WITH ALL OTHER.
    SELECT F5 ASSIGN TO "f5.dat" RELATIVE KEY IS RK1.
    SELECT F6 ASSIGN TO "f6.dat" RELATIVE.
    SELECT F7 ASSIGN TO "f7.idx" ORGANIZATION INDEXED RECORD KEY K1 = S1
        ALTERNATE RECORD KEY K2 SOURCE IS S2 SUPPRESS WHEN ALL " "
        ALTERNATE RECORD KEY K3 SUPPRESS WHEN "0"
        ALTERNATE RECORD KEY K4 SUPPRESS WHEN .
I-O-CONTROL.
    APPLY WRITE-ONLY ON 123.
"#,
        "PROGRAM-ID. ENV3.
WORKING-STORAGE SECTION.
01 X PIC X.
",
        "PROGRAM-ID. ENV4.
SELECT F1 ASSIGN TO 'a'.
",
        "PROGRAM-ID. ENV5.
SELECT OPTIONAL F1 ASSIGN TO 'a'.
",
    ] {
        let _ignored = parse_src(env_src, SourceFormat::Free, &gnu, pol.clone())?;
    }

    for dial in [Dialect::Acu, Dialect::Cobol85] {
        let dcfg = DialectConfig::for_dialect(dial);
        let _ignored = parse_src(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. ORD.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nOBJECT-COMPUTER. A.\nSOURCE-COMPUTER. B.\n",
            SourceFormat::Free,
            &dcfg,
            pol.clone(),
        )?;
    }
    Ok(())
}

/// Exercises `expr_cond.rs` subscript wildcards, bit-shifts, bare intrinsics, refmods, and abbreviated conditions.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn expr_cond_intrinsics_and_abbreviated_branches() -> Result<()> {
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut bare_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    bare_cfg.cli_intrinsics_mode = CliIntrinsicImportMode::All;
    let expr_src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. EX1.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    FUNCTION MYUDF
    FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 ARR OCCURS 5 PIC 9.
01 N PIC 99 VALUE 4.
   88 IS-FOUR VALUE 4.
01 S PIC X(10).
PROCEDURE DIVISION.
    COMPUTE N = FUNCTION SUM(ARR(ALL)) + (N B-LEFT 1) + (N B-RIGHT 1)
        + (N B-SHIFT-LC 2) + (16 B-SHIFT-RC 2).
    MOVE "HEL" - "LO" - N TO S.
    MOVE ABS(-5) TO N.
    MOVE TRIM(" hi ")(1:2) TO S.
    MOVE MYUDF(1) TO N.
    CALL "c1" USING UNSIGNED SIZE AUTO N, SIGNED SIZE 4 N, SIZE IS DEFAULT N.
    EVALUATE N
        WHEN NEGATIVE CONTINUE
        WHEN OTHER CONTINUE
    END-EVALUATE.
    IF IS-FOUR CONTINUE END-IF.
    IF ARR(1) = 1 CONTINUE END-IF.
    IF N = = 1 CONTINUE END-IF.
    IF (N = 1 AND 2) CONTINUE END-IF.
"#;
    let _ignored = parse_src(expr_src, SourceFormat::Free, &bare_cfg, pol.clone())?;

    let mut single_intr = DialectConfig::for_dialect(Dialect::Gnu);
    single_intr.cli_intrinsics_mode = CliIntrinsicImportMode::Listed;
    single_intr.bare_intrinsics_set.insert(String::from("SIN"));
    for edge in [
        "PROGRAM-ID. E1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC 9.
PROCEDURE DIVISION.
MOVE SIN(0) TO X.
",
        "PROGRAM-ID. E2.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 T OCCURS 3 PIC 9.
PROCEDURE DIVISION.
MOVE T(1.
",
        "PROGRAM-ID. E3.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 T OCCURS 3 PIC 9.
PROCEDURE DIVISION.
MOVE T(1",
        r#"PROGRAM-ID. E4.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC 9.
PROCEDURE DIVISION.
MOVE FUNCTION UPPER-CASE("ab"(1:1) TO X.
"#,
        r#"PROGRAM-ID. E5.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC 9.
PROCEDURE DIVISION.
MOVE FUNCTION UPPER-CASE("ab".
"#,
        "PROGRAM-ID. E6.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC 9.
PROCEDURE DIVISION.
IF X = 1 AND < 2 OR 3 CONTINUE END-IF.
",
        "PROGRAM-ID. E7.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC 9.
PROCEDURE DIVISION.
IF X = 1 OR .
",
        "PROGRAM-ID. E8.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC 9.
PROCEDURE DIVISION.
IF X = 1 OR",
    ] {
        let _ignored = parse_src(edge, SourceFormat::Free, &single_intr, pol.clone())?;
    }
    Ok(())
}
