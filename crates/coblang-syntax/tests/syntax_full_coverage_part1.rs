//! Targeted 100% function, line, and branch coverage tests for `lib`, `lexer`, `stmt_diag`, `report_screen`, `word_directives`, `parser/mod`, and `expr_cond`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, Dialect, ExpansionId, FileId, Result, SourceFormat, SourceSpan,
};
use coblang_diag::{
    DiagnosticSink, DialectConfig, ExplicitSyntaxRelaxation, FeatureDisposition, SourceMap,
    SymbolInterner, WarningPolicy,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, MarginZone, PpToken, PpTokenKind, PreprocessConfig,
    SpacingHint, preprocess_source_file,
};
use coblang_syntax::lexer::lex_tokens;
use coblang_syntax::parser::parse_tokens;
use coblang_syntax::{Token, TokenKind, WordRole, parse_preprocessed_unit};

/// Preprocesses, lexes, and parses `src` under `fmt` and `dialect`.
///
/// # Arguments
///
/// * `src` - Synthetic COBOL source code.
/// * `fmt` - Source reference format (`Fixed` or `Free`).
/// * `dialect` - Active [`DialectConfig`].
///
/// # Errors
///
/// Propagates preprocessing, lexing, or parsing capacity errors.
fn run_src(src: &str, fmt: SourceFormat, dialect: &DialectConfig) -> Result<()> {
    let mem = InMemoryCopybookResolver::new();
    run_src_with_copybooks(src, fmt, dialect, &mem)
}

/// Preprocesses, lexes, and parses `src` with custom `mem` copybooks under `fmt` and `dialect`.
///
/// # Arguments
///
/// * `src` - Synthetic COBOL source code.
/// * `fmt` - Source reference format (`Fixed` or `Free`).
/// * `dialect` - Active [`DialectConfig`].
/// * `mem` - In-memory copybook resolver.
///
/// # Errors
///
/// Propagates CLI warning policy, preprocessing, lexing, or parsing errors.
fn run_src_with_copybooks(
    src: &str,
    fmt: SourceFormat,
    dialect: &DialectConfig,
    mem: &InMemoryCopybookResolver,
) -> Result<()> {
    let pp_cfg = PreprocessConfig {
        initial_format: fmt,
        dialect_config: dialect,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: mem,
    };
    let mut sm = SourceMap::new();
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 2048);
    let unit = preprocess_source_file("p1.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let mut interner = SymbolInterner::new();
    let _ignored = parse_preprocessed_unit(&unit, dialect, &mut interner, &mut sink)?;
    Ok(())
}

/// Constructs a synthetic [`PpToken`] for direct lexer branch tests.
///
/// # Arguments
///
/// * `kind` - Preprocessor token classification.
/// * `text` - Raw token text.
/// * `zone` - Margin zone (`AreaA` or `AreaB`).
/// * `spacing` - Preceding whitespace classification.
fn mk_pp(kind: PpTokenKind, text: &str, zone: MarginZone, spacing: SpacingHint) -> PpToken {
    PpToken {
        kind,
        text: String::from(text),
        span: SourceSpan::new(
            FileId::new(1),
            ByteOffset::ZERO,
            ByteLength::ZERO,
            ExpansionId::ROOT,
        ),
        zone,
        spacing,
    }
}

/// Covers remaining branches in `src/lib.rs` and `src/parser/stmt_diag.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn cover_lib_and_stmt_diag_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut mem = InMemoryCopybookResolver::new();
    mem.insert(None, "hdr.cpy", "hdr.cpy", "IDENTIFICATION DIVISION.\n");
    run_src_with_copybooks(
        "COPY \"hdr.cpy\".\nPROGRAM-ID. MYPROG.\n",
        SourceFormat::Free,
        &gnu,
        &mem,
    )?;
    run_src("PROGRAM-ID. \"\".\n", SourceFormat::Free, &gnu)?;
    run_src(
        "PROGRAM-ID. SD1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X.
PROCEDURE DIVISION.
    CALL STATIC 'sub1'.
    EXAMINE X TALLYING ALL 12.
    STOP RUN.
",
        SourceFormat::Free,
        &gnu,
    )?;
    Ok(())
}

/// Covers remaining branches in `src/parser/report_screen.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn cover_report_screen_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    run_src(
        "PROGRAM-ID. RS1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X(32).
PROCEDURE DIVISION.
    ACCEPT X FROM ENVIRONMENT 'PATH' END-ACCEPT.
    ACCEPT X FROM ENVIRONMENT END-ACCEPT.
    ACCEPT X FROM ENVIRONMENT ON EXCEPTION CONTINUE END-ACCEPT.
    ACCEPT X FROM ENVIRONMENT NOT ON EXCEPTION CONTINUE END-ACCEPT.
    ACCEPT X FROM ARGUMENT-VALUE(1).
    DISPLAY X LINE CONVERSION.
    DISPLAY X LINE COLUMN 5.
    STOP RUN.
",
        SourceFormat::Free,
        &gnu,
    )?;

    let mut unres_cfg = gnu;
    unres_cfg
        .explicit_not_reserved_words
        .insert(String::from("LINES"));
    unres_cfg
        .explicit_not_reserved_words
        .insert(String::from("CONVERSION"));
    run_src(
        "PROGRAM-ID. RS2.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X(16).
01 CONVERSION PIC 99 VALUE 3.
PROCEDURE DIVISION.
    ACCEPT X FROM LINES.
    DISPLAY X LINE CONVERSION.
    STOP RUN.
",
        SourceFormat::Free,
        &unres_cfg,
    )?;
    Ok(())
}

/// Covers remaining functions, lines, and branches in `src/parser/word_directives.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn cover_word_directives_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let fixed_directives = "\
       $
       $OTHER
       $SET
       $SET ASSIGN
       $SET ASSIGN = \"EXTERNAL\"
       $SET ASSIGN \"DYNAMIC\"
       $SET ASSIGN \"UNKNOWN\"
       $SET COMP-1
       $SET COMP-1(BINARY)
       $SET COMP1 = \"FLOAT\"
       $SET COMP1(OTHER)
       $SET NOBINARY-COMP-1
       $SET BINARY-COMP-1
       $SET UNKNOWN-SUBCMD
       >>
       >>SOURCE
       >>SOURCE FREE
       >>SOURCE 'FIXED'
       >>COBOL-WORDSX
       >>CALL-CONVENTION STATIC
       >>CALL-CONVENTION COBOL
       IDENTIFICATION DIVISION.
       PROGRAM-ID. WD1.
";
    run_src(fixed_directives, SourceFormat::Fixed, &gnu)?;
    run_src(
        "       >>SOURCE FORMAT IS \"FREE\"\n",
        SourceFormat::Fixed,
        &gnu,
    )?;
    Ok(())
}

/// Covers remaining functions, lines, and branches in `src/parser/mod.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn cover_parser_mod_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    run_src(
        "IDENTIFICATION DIVISION.
PROGRAM-ID. \"OUTER1\".
PROCEDURE DIVISION.
    CONTINUE.
IDENTIFICATION DIVISION.
PROGRAM-ID. INNER1.
PROCEDURE DIVISION.
    CONTINUE.
END PROGRAM \"OUTER1\".
",
        SourceFormat::Free,
        &gnu,
    )?;
    run_src(
        "IDENTIFICATION DIVISION.
PROGRAM-ID. \"OUTER2\".
PROCEDURE DIVISION.
    CONTINUE.
END PROGRAM \"NOTOPEN\".
",
        SourceFormat::Free,
        &gnu,
    )?;

    for pic_case in [
        "PIC.",
        "PIC X(ABC).",
        "PIC X(12).",
        "PIC X().",
        "PIC X(A.",
        "PIC X\x07.",
    ] {
        run_src(pic_case, SourceFormat::Free, &gnu)?;
    }

    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let s_skip = interner.intern("SKIP1")?;
    let s_title = interner.intern("TITLE")?;
    let s_pid = interner.intern("PROGRAM-ID")?;
    let s_p1 = interner.intern("P1")?;
    let mk_w = |sym| Token {
        kind: TokenKind::Word {
            sym,
            area: MarginZone::AreaB,
            role: WordRole::ContextSoftWord,
        },
        span: eof_sp,
    };
    let toks = [
        mk_w(s_skip),
        mk_w(s_title),
        Token {
            kind: TokenKind::StringLit {
                bytes: b"hdr".to_vec(),
                prefix: coblang_syntax::StringPrefix::Plain,
            },
            span: eof_sp,
        },
        mk_w(s_title),
        mk_w(s_pid),
        Token {
            kind: TokenKind::Period,
            span: eof_sp,
        },
        mk_w(s_p1),
        Token {
            kind: TokenKind::Period,
            span: eof_sp,
        },
    ];
    let _ignored = parse_tokens(&toks, eof_sp, &gnu, &mut interner, &mut sink)?;
    cover_parser_mod_missing_period_dialects(gnu)
}

/// Covers `missing-period` dialect disposition branches in `src/parser/mod.rs`.
///
/// # Arguments
///
/// * `gnu` - Base `GnuCOBOL` [`DialectConfig`] mutated to test `missing-period` dispositions.
///
/// # Errors
///
/// Propagates preprocessing, lexing, or parsing errors.
fn cover_parser_mod_missing_period_dialects(gnu: DialectConfig) -> Result<()> {
    let mut c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    c85.feature_rules
        .remove(&coblang_diag::FeatureRuleKey::MissingPeriod);
    run_src(
        "IDENTIFICATION DIVISION\nPROGRAM-ID. C85A.\n",
        SourceFormat::Free,
        &c85,
    )?;
    c85.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    run_src(
        "IDENTIFICATION DIVISION\nPROGRAM-ID. C85B.\n",
        SourceFormat::Free,
        &c85,
    )?;
    let mut ok_mp = gnu;
    ok_mp.feature_rules.insert(
        coblang_diag::FeatureRuleKey::MissingPeriod,
        FeatureDisposition::Ok,
    );
    run_src(
        "IDENTIFICATION DIVISION\nPROGRAM-ID. OKMP.\n",
        SourceFormat::Free,
        &ok_mp,
    )?;
    Ok(())
}

/// Covers remaining functions, lines, and branches in `src/parser/expr_cond.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn cover_expr_cond_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    run_src(
        "PROGRAM-ID. EC1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X(4).
01 N PIC 9(4).
01 B-NOT PIC 9 VALUE 1.
01 G.
   05 ARR PIC 9 OCCURS 2.
PROCEDURE DIVISION.
    MOVE 1 TO SIZE OF X.
    MOVE 1 TO DEBUG-LINE.
    COMPUTE N = B-NOT.
    COMPUTE N = SIZE X.
    COMPUTE N = LENGTH 'ABCD'.
    COMPUTE N = LENGTH N'AB'.
    COMPUTE N = BYTE-LENGTH OF N'AB'.
    COMPUTE N = LENGTH X.
    COMPUTE N = LENGTH SOURCE.
    COMPUTE N = LENGTH UNDECL1.
    COMPUTE N = 1 B-OR 2 B-XOR 3 B-AND 4.
    IF NOT N = 1 CONTINUE END-IF.
    IF NOT NOT N = 1 CONTINUE END-IF.
    IF NOT N = 1 OR 2 CONTINUE END-IF.
    IF MOVE 1 TO N END-IF.
    IF ARR(1) CONTINUE END-IF.
    STOP RUN.
",
        SourceFormat::Free,
        &gnu,
    )?;

    let mut bnot_cfg = gnu;
    bnot_cfg
        .explicit_reserved_words
        .insert(String::from("DEBUG-LINE"));
    run_src(
        "PROGRAM-ID. EC2.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 N PIC 9(4).
PROCEDURE DIVISION.
    MOVE 1 TO DEBUG-LINE.
    COMPUTE N = B-NOT 1.
    STOP RUN.
",
        SourceFormat::Free,
        &bnot_cfg,
    )?;
    Ok(())
}

/// Covers remaining functions, lines, and branches in `src/lexer.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn cover_lexer_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    run_src(
        "IDENTIFICATION DIVISION.
PROGRAM-ID. LX1.
AUTHOR, .
    comment words here
DATA DIVISION.
WORKING-STORAGE SECTION.
01 A PIC, X.
01 B PIC+9(2).
01 C PIC+9 VALUE 1.
PROCEDURE DIVISION.
    MOVE _BADWORD TO A.
    MOVE |BADWORD TO A.
    STOP RUN.
",
        SourceFormat::Free,
        &gnu,
    )?;

    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 256);

    let pic_edge_slices: [&[PpToken]; 3] = [
        &[
            mk_pp(
                PpTokenKind::Word,
                "PIC",
                MarginZone::AreaB,
                SpacingHint::Space,
            ),
            mk_pp(
                PpTokenKind::SeparatorPunct,
                ":",
                MarginZone::AreaB,
                SpacingHint::Space,
            ),
            mk_pp(
                PpTokenKind::Word,
                "X\x07\t",
                MarginZone::AreaB,
                SpacingHint::Space,
            ),
        ],
        &[mk_pp(
            PpTokenKind::Word,
            "PIC+9",
            MarginZone::AreaB,
            SpacingHint::Space,
        )],
        &[
            mk_pp(
                PpTokenKind::Word,
                "IDENTIFICATION",
                MarginZone::AreaA,
                SpacingHint::Newline,
            ),
            mk_pp(
                PpTokenKind::Word,
                "AUTHOR",
                MarginZone::AreaA,
                SpacingHint::Newline,
            ),
            mk_pp(
                PpTokenKind::Period,
                ".",
                MarginZone::AreaB,
                SpacingHint::Tight,
            ),
            mk_pp(
                PpTokenKind::Word,
                "DATA",
                MarginZone::AreaA,
                SpacingHint::Space,
            ),
        ],
    ];
    for slice in pic_edge_slices {
        let _ignored = lex_tokens(slice, eof_sp, &gnu, &mut interner, &mut sink)?;
    }

    cover_lexer_comma_float_fusion(&gnu, eof_sp, &mut interner, &mut sink)?;
    Ok(())
}

/// Exercises all `emit_comma_fused_tokens` `E`/`e` exponent continuation branches in `src/lexer.rs`.
///
/// # Arguments
///
/// * `gnu` - Active [`DialectConfig`].
/// * `eof_sp` - Sentinel EOF [`SourceSpan`].
/// * `interner` - Mutable [`SymbolInterner`].
/// * `sink` - Mutable [`DiagnosticSink`].
///
/// # Errors
///
/// Propagates lexical symbol interning errors.
fn cover_lexer_comma_float_fusion(
    gnu: &DialectConfig,
    eof_sp: SourceSpan,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<()> {
    let w = |t, sp| mk_pp(PpTokenKind::Word, t, MarginZone::AreaB, sp);
    let p = |k, t, sp| mk_pp(k, t, MarginZone::AreaB, sp);
    let hdr = || {
        vec![
            w("DECIMAL-POINT", SpacingHint::Space),
            w("COMMA", SpacingHint::Space),
            w("1", SpacingHint::Space),
            p(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            w("5E1", SpacingHint::Tight),
        ]
    };

    let tails: [Vec<PpToken>; 7] = [
        vec![],
        vec![
            p(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            w("2", SpacingHint::Tight),
        ],
        vec![
            p(PpTokenKind::Period, ".", SpacingHint::Tight),
            w("2", SpacingHint::Tight),
        ],
        vec![
            p(PpTokenKind::SeparatorPunct, ";", SpacingHint::Tight),
            w("2", SpacingHint::Tight),
        ],
        vec![
            p(PpTokenKind::SeparatorPunct, ",", SpacingHint::Space),
            w("2", SpacingHint::Tight),
        ],
        vec![
            p(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            p(PpTokenKind::Period, ".", SpacingHint::Tight),
        ],
        vec![
            p(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            w("2", SpacingHint::Space),
            w("1", SpacingHint::Space),
            p(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            w("5E1", SpacingHint::Tight),
            p(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            w("X", SpacingHint::Tight),
        ],
    ];
    for tail in tails {
        let mut seq = hdr();
        seq.extend(tail);
        let _ignored = lex_tokens(&seq, eof_sp, gnu, interner, sink)?;
    }
    Ok(())
}
