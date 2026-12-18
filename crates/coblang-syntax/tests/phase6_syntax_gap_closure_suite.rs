//! Phase 6 100% function, line, branch, and region gap-closure suite for `coblang-syntax`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, Dialect, ExpansionId, FileId, Result, SourceFormat, SourceSpan,
};
use coblang_diag::{
    DiagnosticSink, DialectConfig, DriverDialectFlag, ExplicitSyntaxRelaxation, FeatureDisposition,
    FeatureRuleKey, ScreenSectionRules, SourceMap, SymbolInterner, WarningPolicy,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, MarginZone, PpToken, PpTokenKind, PreprocessConfig,
    PreprocessedUnit, SpacingHint, preprocess_source_file,
};
use coblang_syntax::{
    ParserLimits, Token, TokenKind, WordRole, lex_tokens, parse_preprocessed_unit,
    parse_tokens_with_limits,
};

/// Preprocesses `src` under `fmt` and `dialect` into a [`PreprocessedUnit`].
///
/// # Arguments
///
/// * `src` - Synthetic COBOL source text.
/// * `fmt` - Active [`SourceFormat`].
/// * `dialect` - Active [`DialectConfig`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing fails.
fn mk_unit(src: &str, fmt: SourceFormat, dialect: &DialectConfig) -> Result<PreprocessedUnit> {
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: fmt,
        dialect_config: dialect,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 2048);
    preprocess_source_file("p6.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
}

/// Preprocesses, lexes, and parses `src` under `fmt` and `dialect`.
///
/// # Arguments
///
/// * `src` - Synthetic COBOL source text.
/// * `fmt` - Active [`SourceFormat`].
/// * `dialect` - Active [`DialectConfig`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing or parsing fails.
fn run_src(src: &str, fmt: SourceFormat, dialect: &DialectConfig) -> Result<()> {
    let unit = mk_unit(src, fmt, dialect)?;
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 2048);
    let mut interner = SymbolInterner::new();
    let _ignored = parse_preprocessed_unit(&unit, dialect, &mut interner, &mut sink)?;
    Ok(())
}

/// Constructs a synthetic [`PpToken`] for direct lexer tests.
///
/// # Arguments
///
/// * `kind` - Preprocessor token classification.
/// * `text` - Raw token text.
/// * `zone` - Source margin zone.
/// * `spacing` - Adjacent spacing hint.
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

/// Runs `SymbolInterner::with_limit` exhaustion (`0..8` lexer and `exact..=exact+24` parser) over `samples`.
///
/// # Arguments
///
/// * `dialect` - Active [`DialectConfig`].
/// * `samples` - Focused COBOL snippets targeting interning call sites.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if baseline preprocessing or lexing fails.
fn sweep_interner_for_dialect(dialect: &DialectConfig, samples: &[&str]) -> Result<()> {
    for src in samples {
        let unit = mk_unit(src, SourceFormat::Free, dialect)?;
        let eof_sp = SourceSpan::new(
            unit.root_file_id,
            ByteOffset::ZERO,
            ByteLength::ZERO,
            ExpansionId::ROOT,
        );
        for cap in 0..8 {
            let mut int_lex = SymbolInterner::with_limit(cap);
            let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
            let _ignored = parse_preprocessed_unit(&unit, dialect, &mut int_lex, &mut sink);
            let mut int_raw = SymbolInterner::with_limit(cap);
            let _ignored = lex_tokens(&unit.tokens, eof_sp, dialect, &mut int_raw, &mut sink);
        }
        let mut full_int = SymbolInterner::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
        let toks = lex_tokens(&unit.tokens, eof_sp, dialect, &mut full_int, &mut sink)?;
        let exact_cap = u32::try_from(full_int.len()).unwrap_or(u32::MAX);
        for extra in 0..=24 {
            let cap = exact_cap.saturating_add(extra);
            let mut capped = SymbolInterner::with_limit(cap);
            let mut p_sink = DiagnosticSink::new(WarningPolicy::new(), 64);
            let _ignored = parse_preprocessed_unit(&unit, dialect, &mut capped, &mut p_sink);
            let mut capped2 = SymbolInterner::with_limit(cap);
            if let Ok(toks2) = lex_tokens(&unit.tokens, eof_sp, dialect, &mut capped2, &mut p_sink)
            {
                let _ignored = parse_tokens_with_limits(
                    &toks2,
                    eof_sp,
                    dialect,
                    ParserLimits::default(),
                    &mut capped2,
                    &mut p_sink,
                );
            }
        }
        let _ignored = toks.len();
    }
    Ok(())
}

/// Runs `max_depth` (`0..=8`) and `max_steps` (`1..=1200`) sweeps over `src` under `dialect`.
///
/// # Arguments
///
/// * `dialect` - Active [`DialectConfig`].
/// * `src` - Synthetic COBOL program source text.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if baseline preprocessing or lexing fails.
fn sweep_steps_and_depths_for(dialect: &DialectConfig, src: &str) -> Result<()> {
    let unit = mk_unit(src, SourceFormat::Free, dialect)?;
    let eof_sp = SourceSpan::new(
        unit.root_file_id,
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 512);
    let toks = lex_tokens(&unit.tokens, eof_sp, dialect, &mut interner, &mut sink)?;

    for depth in 0..=8 {
        let mut d_sink = DiagnosticSink::new(WarningPolicy::new(), 512);
        let _ignored = parse_tokens_with_limits(
            &toks,
            eof_sp,
            dialect,
            ParserLimits::new(100_000, depth),
            &mut interner,
            &mut d_sink,
        );
    }
    for steps in 1..=1200 {
        let mut s_sink = DiagnosticSink::new(WarningPolicy::new(), 512);
        let res = parse_tokens_with_limits(
            &toks,
            eof_sp,
            dialect,
            ParserLimits::new(steps, 256),
            &mut interner,
            &mut s_sink,
        );
        if res.is_ok() {
            break;
        }
    }
    Ok(())
}

/// Covers remaining branches and regions in `src/lexer.rs` (`NOTE`, `REMARKS`, `AUTHOR`, `BX`, `O#`, and capacity sweeps).
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected test setup failures.
#[test]
fn cover_lexer_notes_comments_radix_and_interner_gaps() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    let mut c23_gc = DialectConfig::for_dialect(Dialect::Cobol2023);
    c23_gc
        .driver_flags
        .set(DriverDialectFlag::GcobolFlavor, true);
    c23_gc
        .feature_rules
        .remove(&FeatureRuleKey::CommentParagraphs);
    c23_gc
        .feature_rules
        .remove(&FeatureRuleKey::AuthorParagraph);

    let mut c23_cobc = DialectConfig::for_dialect(Dialect::Cobol2023);
    c23_cobc
        .driver_flags
        .set(DriverDialectFlag::CobcFlavor, true);
    c23_cobc
        .feature_rules
        .remove(&FeatureRuleKey::CommentParagraphs);
    c23_cobc
        .feature_rules
        .remove(&FeatureRuleKey::AuthorParagraph);

    let mut bs2000 = DialectConfig::for_dialect(Dialect::Bs2000);
    bs2000
        .feature_rules
        .remove(&FeatureRuleKey::CommentParagraphs);
    bs2000
        .feature_rules
        .remove(&FeatureRuleKey::AuthorParagraph);

    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P1.\nAUTHOR.\nREMARKS.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 NOTE PIC X VALUE BX\"1234\".\n01 R PIC 9 VALUE O#7777777777777777777777.\nPROCEDURE\nDIVISION.\nS1\nSECTION.\nSTOP RUN.\n",
        SourceFormat::Free,
        &gnu,
    )?;
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P2.\nAUTHOR.\nREMARKS.\n",
        SourceFormat::Free,
        &c23_gc,
    )?;
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P3.\nAUTHOR.\nREMARKS.\n",
        SourceFormat::Free,
        &c23_cobc,
    )?;
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P4.\nAUTHOR.\n",
        SourceFormat::Free,
        &bs2000,
    )?;

    sweep_interner_for_dialect(
        &gnu,
        &[
            "SPECIAL-NAMES. DECIMAL-POINT IS COMMA. DATA DIVISION. WORKING-STORAGE SECTION. 01 A VALUE ,5.\n",
            "01 A PIC9.\n",
            "MOVE+1\n",
            "H\"FF\"\n",
            "BX\"0F\"\n",
            "B\"101\"\n",
            "B#101\n",
        ],
    )?;
    sweep_interner_for_dialect(&c85, &["H\"FF\"\n", "B#101\n"])
}

/// Covers all `should_exit_note_paragraph` token stream branches in `src/lexer.rs`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected lexer capacity errors.
#[test]
fn cover_lexer_note_paragraph_exit_matrix() -> Result<()> {
    let c68 = DialectConfig::for_dialect(Dialect::Cobol68);
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 256);

    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. N1.\nPROCEDURE DIVISION.\nP1.\nNOTE body\nS2 SECTION.\nP2.\nNOTE body2\nEND PROGRAM N1.\n",
        SourceFormat::Free,
        &c68,
    )?;
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. N2.\nPROCEDURE DIVISION.\nP1.\nNOTE body to eof",
        SourceFormat::Free,
        &c68,
    )?;
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. N3.\nPROCEDURE DIVISION.\nP1.\nNOTE body\n\"lit\"\nFOO BAR\nEND FOO\nLASTWORD",
        SourceFormat::Free,
        &c68,
    )?;

    let area_a_space = [
        mk_pp(
            PpTokenKind::Word,
            "PROCEDURE",
            MarginZone::AreaA,
            SpacingHint::Newline,
        ),
        mk_pp(
            PpTokenKind::Word,
            "DIVISION",
            MarginZone::AreaB,
            SpacingHint::Space,
        ),
        mk_pp(
            PpTokenKind::Period,
            ".",
            MarginZone::AreaB,
            SpacingHint::Tight,
        ),
        mk_pp(
            PpTokenKind::Word,
            "P1",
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
            "NOTE",
            MarginZone::AreaB,
            SpacingHint::Space,
        ),
        mk_pp(
            PpTokenKind::Word,
            "CONT",
            MarginZone::AreaA,
            SpacingHint::Space,
        ),
        mk_pp(
            PpTokenKind::Word,
            "NEXTP",
            MarginZone::FreeFlow,
            SpacingHint::Newline,
        ),
        mk_pp(
            PpTokenKind::StringLiteral,
            "\"X\"",
            MarginZone::FreeFlow,
            SpacingHint::Space,
        ),
    ];
    let _ignored = lex_tokens(&area_a_space, eof_sp, &c68, &mut interner, &mut sink)?;
    Ok(())
}

/// Covers remaining branches and interner/step regions in `word_directives.rs`, `parser/mod.rs`, and `ident_env.rs`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected test setup failures.
#[test]
fn cover_word_directives_mod_and_ident_env_gaps() -> Result<()> {
    let mut d_unres = DialectConfig::for_dialect(Dialect::Gnu);
    d_unres
        .explicit_not_reserved_words
        .insert(String::from("MYUNRES"));
    sweep_interner_for_dialect(&d_unres, &["PROGRAM-ID. P.\n"])?;

    let mut d_relaxed = DialectConfig::for_dialect(Dialect::Gnu);
    d_relaxed.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    sweep_interner_for_dialect(&d_relaxed, &[""])?;

    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    sweep_interner_for_dialect(
        &gnu,
        &[
            ">>COBOL-WORDS UNDEFINE MOVE\nPROGRAM-ID. P.\n",
            "   $SET ADDSYN \"MOVE\"=\"MYMV\"\nPROGRAM-ID. P.\n",
            "   $SET MAKESYN \"ADD\"=\"MOVE\"\nPROGRAM-ID. P.\n",
            "   $SET REMOVE \"MOVE\"\nPROGRAM-ID. P.\n",
            "PROGRAM-ID. \"STRPROG\".\n",
            "PROGRAM-ID.\nPROCEDURE DIVISION.\n",
            "PROGRAM-ID. P.\nENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\nSELECT INPUT.\n",
            "PROGRAM-ID. P.\nENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\nSELECT ASSIGN.\n",
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nENTRY \"ENTSTR\".\n",
        ],
    )?;

    // Direct token stream with `_BAD` word token after `PROGRAM-ID.` hitting `ident_env.rs:87..99`.
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    for cap in 3..=6 {
        let mut build_int = SymbolInterner::new();
        let s_pid = build_int.intern("PROGRAM-ID")?;
        let s_bad = build_int.intern("_BAD")?;
        let s_proc = build_int.intern("PROCEDURE")?;
        let s_div = build_int.intern("DIVISION")?;
        let toks = [
            Token::new(
                TokenKind::Word {
                    sym: s_pid,
                    area: MarginZone::AreaA,
                    role: WordRole::ReservedKeyword,
                },
                eof_sp,
            ),
            Token::new(TokenKind::Period, eof_sp),
            Token::new(
                TokenKind::Word {
                    sym: s_bad,
                    area: MarginZone::AreaB,
                    role: WordRole::ContextSoftWord,
                },
                eof_sp,
            ),
            Token::new(TokenKind::Period, eof_sp),
            Token::new(
                TokenKind::Word {
                    sym: s_proc,
                    area: MarginZone::AreaA,
                    role: WordRole::ReservedKeyword,
                },
                eof_sp,
            ),
            Token::new(
                TokenKind::Word {
                    sym: s_div,
                    area: MarginZone::AreaB,
                    role: WordRole::ReservedKeyword,
                },
                eof_sp,
            ),
            Token::new(TokenKind::Eof, eof_sp),
        ];
        let mut lim_int = SymbolInterner::with_limit(cap);
        let _ignored = lim_int.intern("PROGRAM-ID");
        let _ignored = lim_int.intern("_BAD");
        let _ignored = lim_int.intern("PROCEDURE");
        let _ignored = lim_int.intern("DIVISION");
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
        let _ignored = parse_tokens_with_limits(
            &toks,
            eof_sp,
            &gnu,
            ParserLimits::default(),
            &mut lim_int,
            &mut sink,
        );
    }
    Ok(())
}

/// Covers remaining flavor, `SPECIAL-NAMES`, `REPOSITORY`, and OO/function unit gaps in `parser/mod.rs` and `ident_env.rs`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected test setup failures.
#[test]
fn cover_ident_env_and_oo_unit_branches_and_sweeps() -> Result<()> {
    let mut c23_gc = DialectConfig::for_dialect(Dialect::Cobol2023);
    c23_gc
        .driver_flags
        .set(DriverDialectFlag::GcobolFlavor, true);
    run_src(
        "PROGRAM-ID. P1.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nSPECIAL-NAMES.\nSOURCE-COMPUTER. X.\n",
        SourceFormat::Free,
        &c23_gc,
    )?;

    let mut c74_cobc = DialectConfig::for_dialect(Dialect::Cobol74);
    c74_cobc
        .driver_flags
        .set(DriverDialectFlag::CobcFlavor, true);
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P2.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nSOURCE-COMPUTER. IBM WITH DEBUGGING MODE.\nPROCEDURE DIVISION.\nIF 1 = 1 CONTINUE END-IF.\nEXIT PARAGRAPH.\n",
        SourceFormat::Free,
        &c74_cobc,
    )?;

    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    run_src(
        concat!(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. P3.\n",
            "ENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\n",
            "SPECIAL-NAMES.\n",
            "    SYMBOLIC CHARACTERS A IS 1 B IS 2 IN ALPHA1\n",
            "    SYMBOLIC CHARACTERS C IS 3 UPSI-0 IS U0\n",
            "    SYMBOLIC CHARACTERS D IS 4 DEV1 IS MNEM1\n",
            "    SYMBOLIC CHARACTERS E F.\n",
            "    SYMBOLIC CHARACTERS G CURRENCY SIGN IS '$'\n",
            "    SYMBOLIC CHARACTERS IN ALPHA1\n",
            "    ALPHA2 IS .\n",
            "REPOSITORY.\n",
            "    CLASS C1 EXPANDS .\n",
        ),
        SourceFormat::Free,
        &c23,
    )?;
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P4.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nSPECIAL-NAMES. ALPHA1",
        SourceFormat::Free,
        &c23,
    )?;

    for unit_src in [
        "FUNCTION-ID. F1.\nENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\nSELECT F ASSIGN TO \"a\".\nPROCEDURE DIVISION.\nGOBACK.\nFUNCTION-ID. F2.\nPROCEDURE DIVISION.\nGOBACK.\nEND FUNCTION F2.\nPROGRAM-ID. P2.\nPROCEDURE DIVISION.\nGOBACK.\nEND PROGRAM P2.\nEND FUNCTION F1.\n",
        "CLASS-ID. C1.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY. CLASS B.\nFACTORY.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY. CLASS B.\nPROCEDURE DIVISION.\nMETHOD-ID. M1.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY. CLASS B.\nPROCEDURE DIVISION.\nEXIT METHOD.\nEND METHOD M1.\nEND FACTORY.\nEND CLASS C1.\n",
        "INTERFACE-ID. I1.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY. CLASS B.\nPROCEDURE DIVISION.\nEND INTERFACE I1.\n",
    ] {
        sweep_steps_and_depths_for(&c23, unit_src)?;
    }
    Ok(())
}

/// Covers remaining branches and interner/step regions in `src/parser/data.rs`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected test setup failures.
#[test]
fn cover_data_division_branches_and_sweeps() -> Result<()> {
    let c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mf = DialectConfig::for_dialect(Dialect::MicroFocus);
    let c60 = DialectConfig::for_dialect(Dialect::Cobol60);
    let mut c60_gc = DialectConfig::for_dialect(Dialect::Cobol60);
    c60_gc
        .driver_flags
        .set(DriverDialectFlag::GcobolFlavor, true);

    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. D85.\nDATA DIVISION.\nLOCAL-STORAGE SECTION.\n01 A PIC X.\n",
        SourceFormat::Free,
        &c85,
    )?;
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. D60.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 A SIZE 2 BOGUS 05 B SIZE 1.\n",
        SourceFormat::Free,
        &c60,
    )?;
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. D60G.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 A PIC 9.\n",
        SourceFormat::Free,
        &c60_gc,
    )?;
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. DGNU.\nDATA DIVISION.\nFILE SECTION.\nFD F1 RECORD CONTAINS 99999999999999999999 CHARACTERS.\n01 FR PIC X.\nWORKING-STORAGE SECTION.\n01 T OCCURS DYNAMIC PIC X.\n78 C1 VALUE 1 + LENGTH.\n78 C2 VALUE 1 * .\n",
        SourceFormat::Free,
        &gnu,
    )?;
    run_src(
        concat!(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. D23.\n",
            "DATA DIVISION.\nWORKING-STORAGE SECTION.\n",
            "01 BYTE-LENGTH PIC 9.\n",
            "01 B1 BYTE-LENGTH OF BYTE-LENGTH.\n",
            "01 B2 PIC U BYTE-LENGTH IS .\n",
            "01 B3 PIC U BYTE-LENGTH IS \"BAD\".\n",
            "01 P1 PIC 9 PROPERTY WITH GET.\n",
            "01 P2 PIC 9 PROPERTY WITH NO.\n",
            "01 FP USAGE FUNCTION-POINTER MY-PROTO.\n",
            "01 N PIC 9.\n",
            "01 TD OCCURS DYNAMIC DEPENDING ON N INITIALIZED PIC X.\n",
            "01 TC OCCURS DYNAMIC CAPACITY IN .\n",
            "01 U8 PIC X(4) USAGE UTF-8.\n",
            "01 ARR OCCURS 3 PIC X.\n",
            "01 STR PIC X(4).\n",
            "01 V1 PIC X DESTINATION IS ARR(1) STR(1:2).\n",
        ),
        SourceFormat::Free,
        &c23,
    )?;

    sweep_interner_for_dialect(
        &mf,
        &["PROGRAM-ID. P.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 C1 CONSTANT AS 5.\n"],
    )?;
    sweep_interner_for_dialect(
        &c85,
        &["PROGRAM-ID. P.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 H USAGE HANDLE.\n"],
    )?;
    sweep_interner_for_dialect(
        &gnu,
        &[
            "PROGRAM-ID. P.\nDATA DIVISION.\nFILE SECTION.\nFD INPUT.\n",
            "PROGRAM-ID. P.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 E EXTERNAL-FORM.\n",
            "PROGRAM-ID. P.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n05 C1 CONSTANT.\n",
            "PROGRAM-ID. P.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n78 C VALUE (1).\n",
            "PROGRAM-ID. P.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n78 C VALUE 1 * 2.\n",
            "PROGRAM-ID. P.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n78 C VALUE 1 +5.\n",
            "PROGRAM-ID. P.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n78 C VALUE 1 +1.5.\n",
            "PROGRAM-ID. P.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n78 C VALUE LENGTH OF \"ABC\".\n",
            "PROGRAM-ID. P.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n78 C VALUE SIZE OF A.\n",
            "PROGRAM-ID. P.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n78 C VALUE ).\n",
            "PROGRAM-ID. P.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 A VALUE LENGTH OF \"ABC\".\n",
        ],
    )?;
    sweep_steps_and_depths_for(
        &c23,
        concat!(
            "PROGRAM-ID. DS.\nDATA DIVISION.\n",
            "CONSTANT SECTION.\n01 CS1 CONSTANT AS 1 + 2.\n",
            "FILE SECTION.\nFD F1.\n01 FR PIC X.\n",
            "WORKING-STORAGE SECTION.\n",
            "01 U1 PIC U BYTE-LENGTH IS 4.\n",
            "01 A1 PIC X(4) VALUE \"A\".\n",
            "01 V1 PIC X DESTINATION IS A1 DEFAULT IS \"A\" VALID WHEN A1 = \"A\" VALIDATE-STATUS IS 1 WHEN ERROR.\n",
        ),
    )
}

/// Covers remaining branches and interner/step regions in `expr_cond.rs`, `report_screen.rs`, and `stmt_diag.rs`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected test setup failures.
#[test]
fn cover_expr_cond_report_screen_and_stmt_diag_gaps() -> Result<()> {
    let c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);

    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. E85.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 FUNCTION PIC 9.\n01 XOR PIC 9.\nPROCEDURE DIVISION.\nCOMPUTE FUNCTION = FUNCTION + 1.\nIF FUNCTION = XOR CONTINUE END-IF.\n",
        SourceFormat::Free,
        &c85,
    )?;
    let mut c23_rel = DialectConfig::for_dialect(Dialect::Cobol2023);
    c23_rel.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    run_src(
        "PROGRAM-ID. E23.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 XOR PIC 9.\n01 A PIC 9.\n01 B PIC 9.\nSCREEN SECTION.\n01 S1 NO-ECHO PIC X TO A.\nPROCEDURE DIVISION.\nIF A XOR B = 1 CONTINUE END-IF.\nIF A = 1 XOR B CONTINUE END-IF.\nIF A = XOR CONTINUE END-IF.\n",
        SourceFormat::Free,
        &c23_rel,
    )?;
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. S23.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 A PIC X.\nSCREEN SECTION.\n01 S1 NO-ECHO PIC X TO A.\n99 BAD PIC X.\n",
        SourceFormat::Free,
        &c23,
    )?;
    let mut c23_cobc = DialectConfig::for_dialect(Dialect::Cobol2023);
    c23_cobc
        .driver_flags
        .set(DriverDialectFlag::CobcFlavor, true);
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. S23C.\nDATA DIVISION.\nSCREEN SECTION.\n01 S1 NO-ECHO VALUE \"X\".\n",
        SourceFormat::Free,
        &c23_cobc,
    )?;
    let mut mf_std_scr = DialectConfig::for_dialect(Dialect::MicroFocus);
    mf_std_scr.screen_section_rules = ScreenSectionRules::Std;
    run_src(
        "PROGRAM-ID. SMF.\nDATA DIVISION.\nSCREEN SECTION.\n01 S1 NO-ECHO VALUE \"X\".\n",
        SourceFormat::Free,
        &mf_std_scr,
    )?;
    run_src(
        concat!(
            "PROGRAM-ID. EGNU.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC 9.\n",
            "REPORT SECTION.\nRD R1.\n01 G1 LINE PLUS 99999999999999999999.\n   05 C1 COLUMN 1 VARYING IX FROM 99999999999999999999 BY 1 PIC 9 SOURCE X.\n",
            "PROCEDURE DIVISION USING X.\n",
            "IF X IS SPECIFIED CONTINUE END-IF.\n",
            "IF X = 1 OR IS NOT",
        ),
        SourceFormat::Free,
        &gnu,
    )?;

    let mut d_dbg = DialectConfig::for_dialect(Dialect::Gnu);
    d_dbg
        .explicit_reserved_words
        .insert(String::from("DEBUG-NAME"));
    sweep_interner_for_dialect(
        &d_dbg,
        &["PROGRAM-ID. P.\nPROCEDURE DIVISION.\nMOVE DEBUG-NAME TO A.\n"],
    )
}

/// Covers interner capacity and step/depth sweeps in `expr_cond.rs`, `report_screen.rs`, and `stmt_diag.rs`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected test setup failures.
#[test]
fn cover_expr_cond_report_screen_and_stmt_diag_sweeps() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    sweep_interner_for_dialect(
        &gnu,
        &[
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nMOVE . TO A.\n",
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nMOVE COL TO A.\n",
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nCOMPUTE A = LENGTH OF \"ABC\".\n",
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nIF A CONTINUE.\n",
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nCOMPUTE A = + .\n",
            "PROGRAM-ID. P.\nDATA DIVISION.\nREPORT SECTION.\nRD R CODE \"AB\".\n",
            "PROGRAM-ID. P.\nDATA DIVISION.\nSCREEN SECTION.\n05 S LINE PLUS VALUE \"A\".\n",
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nACCEPT A FROM ESCAPE KEY.\n",
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nACCEPT A FROM EXCEPTION STATUS.\n",
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nACCEPT A FROM USER NAME.\n",
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nACCEPT A FROM ENVIRONMENT.\n",
        ],
    )?;
    sweep_steps_and_depths_for(
        &gnu,
        concat!(
            "PROGRAM-ID. ERS.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC X.\n01 Y PIC X.\n01 Z PIC X.\n",
            "REPORT SECTION.\nRD R1 CODE \"A\" CONTROL FINAL X.\n",
            "01 G1 TYPE CONTROL FOOTING X PRESENT WHEN X = Y.\n   05 S1 COLUMN 1 PIC 9 SUM X UPON G1.\n",
            "PROCEDURE DIVISION.\n",
            "EXAMINE X REPLACING ALL Y BY Z.\n",
            "COMPUTE X = (1 B-SHIFT-L 2) +1 + LENGTH OF Y.\n",
            "IF (X = 1 XOR Y = 2) OR (X = 1 XOR 2 AND 3) CONTINUE END-IF.\n",
            "IF X IS (1) CONTINUE END-IF.\n",
            "IF X IS 1 CONTINUE END-IF.\n",
        ),
    )?;
    sweep_steps_and_depths_for(
        &gnu,
        concat!(
            "PROGRAM-ID. SCRS.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC 9.\n",
            "SCREEN SECTION.\n",
            "01 S1 GRAPHICAL PUSH-BUTTON TITLE \"B\" ID 1.\n",
            "01 S2 LINE X COL X POS X SIZE X COLOR X CONTROL X PROMPT X PICTURE X FROM X TO X USING X.\n",
            "   05 S3 FOREGROUND-COLOR X BACKGROUND-COLOR X HELP-ID X.\n",
            "PROCEDURE DIVISION.\n",
            "DISPLAY S2 AT LINE X COL X WITH FOREGROUND-COLOR X.\n",
            "DISPLAY (1, 2) X WITH BACKGROUND-COLOR X.\n",
            "ACCEPT S2 AT 0101 ON EXCEPTION MOVE 1 TO X END-ACCEPT.\n",
            "ACCEPT (1, 2) X FROM CRT FOREGROUND-COLOR X ON EXCEPTION MOVE 1 TO X END-ACCEPT.\n",
            "ACCEPT X FROM ENVIRONMENT \"HOME\".\n",
            "ACCEPT X FROM ARGUMENT-VALUE(1).\n",
        ),
    )
}

/// Covers all syntax forms, clauses, verbs, and sweeps in `src/parser/cobol2023.rs` and `src/parser/comm.rs`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected test setup failures.
#[test]
fn cover_phase6_cobol2023_and_comm_exhaustive() -> Result<()> {
    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let c14 = DialectConfig::for_dialect(Dialect::Cobol2014);
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);

    let c23_prog = concat!(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P23.\n",
        "DATA DIVISION.\nWORKING-STORAGE SECTION.\n",
        "01 H1 USAGE ASYNC-HANDLE.\n01 H2 USAGE ASYNC-HANDLE.\n",
        "01 C1 PIC 9.\n01 F1 PIC 9.\n01 X PIC X(8).\n01 CV1 PIC X(8).\n",
        "PROCEDURE DIVISION.\nP1.\n",
        "    PERFORM ASYNC IN H1 MOVE 1 TO C1 END-PERFORM.\n",
        "    PERFORM ASYNC DETACH MOVE 1 TO C1 END-PERFORM.\n",
        "    PERFORM ASYNC MOVE 1 TO C1 END-PERFORM.\n",
        "    PERFORM P2 THRU P2 ASYNC END-PERFORM.\n",
        "    PERFORM 1 TIMES PERFORM P2 ASYNC DETACH END-PERFORM.\n",
        "    CALL ASYNC IN H1 \"SUB\" USING X RETURNING C1 END-CALL.\n",
        "    CALL \"SUB\" ASYNC USING X END-CALL.\n",
        "    CALL \"SUB\" USING X ASYNC RETURNING C1 END-CALL.\n",
        "    CALL \"SUB\" USING X RETURNING C1 ASYNC END-CALL.\n",
        "    WAIT FOR H1 H2 COUNT IN C1 COMPLETED INTO F1 NOT ON EXCEPTION MOVE 1 TO C1 ON EXCEPTION MOVE 2 TO C1 END-WAIT.\n",
        "    WAIT H1 COMPLETED END-WAIT.\n",
        "    WAIT H1 COMPLETED COUNT IN C1.\n",
        "    WAIT H1 BOGUS_STOP.\n",
        "    SEND TO X FROM X CONVERSATION IN CV1 KEEPING CONVERSATION WITH WAIT 5 NOT EXCEPTION MOVE 1 TO C1 EXCEPTION MOVE 2 TO C1 END-SEND.\n",
        "    SEND FROM X CONVERSATION IS CV1 ENDING CONVERSATION WITH WAIT END-SEND.\n",
        "    SEND CONVERSATION CV1 FROM X WITH NO WAIT NOT ON EXCEPTION MOVE 1 TO C1 ON EXCEPTION MOVE 2 TO C1 END-SEND.\n",
        "    SEND TO X FROM X WITH END-SEND.\n",
        "    SEND TO X FROM X BOGUS_STOP.\n",
        "    RECEIVE FROM X INTO X CONVERSATION IN CV1 KEEPING WITH WAIT 2 NOT ON EXCEPTION MOVE 1 TO C1 ON EXCEPTION MOVE 2 TO C1 END-RECEIVE.\n",
        "    RECEIVE INTO X ENDING WAIT NOT EXCEPTION MOVE 1 TO C1 EXCEPTION MOVE 2 TO C1 END-RECEIVE.\n",
        "    RECEIVE CONVERSATION CV1 INTO X NO WAIT BOGUS_STOP.\n",
        "P2.\n    CONTINUE.\n",
    );
    run_src(c23_prog, SourceFormat::Free, &c23)?;
    run_src(c23_prog, SourceFormat::Free, &c14)?;
    sweep_steps_and_depths_for(&c23, c23_prog)?;

    let comm_prog = concat!(
        "PROGRAM-ID. PCOMM.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC X(16).\n01 K1 PIC X(8).\n",
        "COMMUNICATION SECTION.\n",
        "01 ORPHAN PIC X.\n",
        "STRAY_TOKEN.\n",
        "CD .\n",
        "CD CM-POS1 FOR INITIAL INPUT F1 FILLER F3.\n",
        "01 CM-OVERLAY PIC X(87).\n",
        "CD CM-POS2 FOR INPUT A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 EXTRA1 EXTRA2.\n",
        "CD CM-POS3 FOR INPUT 123.\n",
        "CD CM-IN1 FOR INPUT SYMBOLIC QUEUE IS Q1 SYMBOLIC SUB-QUEUE-1 IS SQ1 SUB-QUEUE-2 IS SQ2 SUB-QUEUE-3 IS SQ3 ",
        "MESSAGE DATE IS MD MESSAGE TIME IS MT MESSAGE COUNT IS MC MESSAGE BOGUS DATE IS D2 TIME IS T2 ",
        "SYMBOLIC SOURCE IS SRC TEXT LENGTH IS TL END KEY IS EK STATUS KEY IS SK COUNT IS C2 BOGUS_TOK.\n",
        "CD CM-OUT1 FOR OUTPUT DESTINATION COUNT IS DC TEXT LENGTH IS OTL STATUS KEY IS OSK ",
        "DESTINATION TABLE OCCURS 3 TIMES INDEXED BY IX1 IX2 ERROR KEY IS OEK SYMBOLIC DESTINATION IS OSD1.\n",
        "CD CM-OUT2 FOR OUTPUT DESTINATION TABLE OCCURS INDEXED BY 123 DESTINATION IS OSD2 BOGUS_TOK.\n",
        "CD CM-OUT3 FOR OUTPUT DESTINATION TABLE OCCURS 2.\n",
        "CD CM-OUT4 FOR OUTPUT DESTINATION TABLE OCCURS 2 INDEXED BY IX3.\n",
        "CD CM-IO0 FOR I-O.\n",
        "CD CM-IO1 FOR INITIAL I-O I1 I2.\n",
        "CD CM-IO2 FOR I-O J1 J2 J3 J4 J5 J6.\n",
        "CD CM-IO3 FOR I-O MESSAGE DATE IS IMD MESSAGE TIME IS IMT SYMBOLIC TERMINAL IS ITM ",
        "TEXT LENGTH IS ITL END KEY IS IEK STATUS KEY IS ISK DATE IS ID2 TIME IS IT2 BOGUS_TOK.\n",
        "PROCEDURE DIVISION.\n",
        "    ENABLE OUTPUT CM-OUT1 WITH KEY K1.\n",
        "    DISABLE I-O TERMINAL CM-IO1.\n",
        "    ENABLE INPUT TERMINAL CM-IN1 KEY K1.\n",
        "    DISABLE INPUT CM-IN1.\n",
        "    PURGE CM-OUT1.\n",
        "    RECEIVE CM-IN1 SEGMENT INTO X WITH DATA IF TRUE MOVE 'Y' TO X NO DATA MOVE 'N' TO X END-RECEIVE.\n",
        "    SEND CM-OUT1 FROM X WITH EGI BEFORE ADVANCING PAGE REPLACING LINE END-SEND.\n",
        "    SEND CM-OUT1 FROM X WITH K1 AFTER ADVANCING 2 LINES.\n",
        "    ACCEPT CM-IN1 COUNT.\n",
        "    ACCEPT CM-IN1 MESSAGE COUNT.\n",
    );
    run_src(comm_prog, SourceFormat::Free, &gnu)?;
    sweep_steps_and_depths_for(&gnu, comm_prog)?;
    sweep_interner_for_dialect(
        &gnu,
        &[
            "PROGRAM-ID. P.\nDATA DIVISION.\nCOMMUNICATION SECTION.\nCD .\n",
            "PROGRAM-ID. P.\nDATA DIVISION.\nCOMMUNICATION SECTION.\nCD C1 FOR OUTPUT.\n",
            "PROGRAM-ID. P.\nDATA DIVISION.\nCOMMUNICATION SECTION.\nCD C1 FOR OUTPUT DESTINATION TABLE OCCURS 2.\n",
            "PROGRAM-ID. P.\nDATA DIVISION.\nCOMMUNICATION SECTION.\nCD C1 FOR I-O.\n",
        ],
    )
}

/// Covers remaining statement dialect branches, macro-verbs, and interner/step regions in `src/parser/stmt.rs`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected test setup failures.
#[test]
fn cover_stmt_remaining_branches_and_macro_verbs() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let ibm = DialectConfig::for_dialect(Dialect::Ibm);
    let c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    let c14 = DialectConfig::for_dialect(Dialect::Cobol2014);

    run_src(
        "PROGRAM-ID. R1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 DEFINE PIC X.\nPROCEDURE DIVISION RAISING LAST EXCEPTION, OBJECT C1, FACTORY OF C2, CONDITION MY-COND, EC-ALL, C3, 123.\nDEFINE.\nCOMPUTE DEFINE EQUALS 1.\nREAD F1 WAIT.\nSET TO FALSE.\nSET P TO FUNCTION F(1).\nGO TO DEPENDING ON DEFINE.\nMOVE 1 TO OBJ:: .\n",
        SourceFormat::Free,
        &gnu,
    )?;
    run_src(
        "PROGRAM-ID. R2.\nPROCEDURE DIVISION RAISING EC-ALL USING P1.\nSTOP RUN.\n",
        SourceFormat::Free,
        &gnu,
    )?;
    run_src(
        "PROGRAM-ID. R3.\nPROCEDURE DIVISION RAISING EC-ALL WITH C LINKAGE.\nSTOP RUN.\n",
        SourceFormat::Free,
        &gnu,
    )?;
    run_src(
        "PROGRAM-ID. RIBM.\nPROCEDURE DIVISION.\nTRANSFORM A FROM \"a\" TO \"b\".\n",
        SourceFormat::Free,
        &ibm,
    )?;
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. R85.\nPROCEDURE DIVISION.\nREADY TRACE.\nIF 1 = 1 MOVE 1 TO X SEEK.\n",
        SourceFormat::Free,
        &c85,
    )?;
    let mut c85_res = DialectConfig::for_dialect(Dialect::Cobol85);
    c85_res
        .explicit_reserved_words
        .insert(String::from("TRACE"));
    c85_res
        .explicit_reserved_words
        .insert(String::from("EXHIBIT"));
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. R85R.\nPROCEDURE DIVISION.\nREADY TRACE.\nEXHIBIT X.\n",
        SourceFormat::Free,
        &c85_res,
    )?;
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. R14.\nPROCEDURE DIVISION.\nIF 1 = 1 MOVE 1 TO X SEND.\n",
        SourceFormat::Free,
        &c14,
    )
}

/// Covers section segments, `ENTER`, `SEEK`, `WAIT`, and `COBOL-60` `DEFINE` macro-verb branches in `src/parser/stmt.rs`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected test setup failures.
#[test]
fn cover_stmt_segments_enter_and_cobol60_macro_verbs() -> Result<()> {
    let c60 = DialectConfig::for_dialect(Dialect::Cobol60);
    let c68 = DialectConfig::for_dialect(Dialect::Cobol68);
    let c74 = DialectConfig::for_dialect(Dialect::Cobol74);
    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);

    let mut c23_cobc = DialectConfig::for_dialect(Dialect::Cobol2023);
    c23_cobc
        .driver_flags
        .set(DriverDialectFlag::CobcFlavor, true);
    c23_cobc
        .feature_rules
        .insert(FeatureRuleKey::SectionSegments, FeatureDisposition::Error);
    let mut c23_gc = DialectConfig::for_dialect(Dialect::Cobol2023);
    c23_gc
        .driver_flags
        .set(DriverDialectFlag::GcobolFlavor, true);
    c23_gc
        .feature_rules
        .insert(FeatureRuleKey::SectionSegments, FeatureDisposition::Error);
    let mut c23_rel = DialectConfig::for_dialect(Dialect::Cobol2023);
    c23_rel.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    c23_rel
        .feature_rules
        .insert(FeatureRuleKey::SectionSegments, FeatureDisposition::Error);

    for d in [&c23_cobc, &c23_gc, &c23_rel] {
        run_src(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. SEG.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 WAIT PIC 9.\nPROCEDURE DIVISION.\nS1 SECTION 50.\nSEEK X.\nENTER \"C\".\nIF 1 = 1 MOVE 1 TO X WAIT.\n",
            SourceFormat::Free,
            d,
        )?;
    }
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. ENT23.\nPROCEDURE DIVISION.\nENTER \"C\".\n",
        SourceFormat::Free,
        &c23,
    )?;
    let mut gnu_ent = DialectConfig::for_dialect(Dialect::Gnu);
    gnu_ent
        .explicit_reserved_words
        .insert(String::from("ENTER"));
    run_src(
        "PROGRAM-ID. ENTGNU.\nPROCEDURE DIVISION.\nENTER \"C\".\n",
        SourceFormat::Free,
        &gnu_ent,
    )?;

    let c60_macro = concat!(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. MAC60.\nPROCEDURE DIVISION.\n",
        "DEFINE M-EMPTY (A) = .\n",
        "DEFINE M-EOF (A) = MOVE A TO X.\n",
        "DEFINE M-SIGN (A) = MOVE A TO X.\n",
        "DEFINE M-TWO (A) = A MOVE 2 TO X.\n",
        "M-EMPTY ().\n",
        "M-EOF.\n",
        "M-SIGN (+1).\n",
        "M-SIGN (T(1(2))).\n",
        "M-TWO (T(. MOVE 1 TO X)).\n",
    );
    run_src(c60_macro, SourceFormat::Free, &c60)?;
    sweep_steps_and_depths_for(&c60, c60_macro)?;

    sweep_interner_for_dialect(
        &c68,
        &["IDENTIFICATION DIVISION.\nPROGRAM-ID. P.\nPROCEDURE DIVISION.\nSEEK .\n"],
    )?;
    sweep_interner_for_dialect(
        &c74,
        &["IDENTIFICATION DIVISION.\nPROGRAM-ID. P.\nPROCEDURE DIVISION.\nENTER .\n"],
    )?;
    Ok(())
}

/// Covers remaining `SymbolInterner` and `ParseSteps`/`ParseRecursionDepth` regions across `src/parser/stmt.rs`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected test setup failures.
#[test]
fn cover_stmt_interner_and_step_depth_sweeps() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let acu = DialectConfig::for_dialect(Dialect::Acu);
    let c68 = DialectConfig::for_dialect(Dialect::Cobol68);

    sweep_interner_for_dialect(
        &gnu,
        &[
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nDECLARATIVES.\nD SECTION.\nUSE AFTER EXCEPTION PROCEDURE ON OBJECT C1.\nEND DECLARATIVES.\n",
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nENTRY FOR GO TO .\n",
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nENTRY .\n",
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nPERFORM VARYING I FROM A UNTIL I = B.\n",
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nSTOP ERROR.\n",
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nSTRING A INTO .\n",
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nUNSTRING INTO A.\n",
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nUNSTRING \"AB\" INTO A.\n",
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nXML GENERATE A FROM FUNCTION ORD(\"A\").\n",
            "PROGRAM-ID. P.\nPROCEDURE DIVISION.\nADD A TO \"LIT\".\n",
        ],
    )?;

    sweep_steps_and_depths_for(
        &c68,
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P68.\nPROCEDURE DIVISION.\nENTER \"C\".\nSEEK F1 RECORD.\n",
    )?;
    sweep_steps_and_depths_for(
        &acu,
        concat!(
            "PROGRAM-ID. PACU.\nPROCEDURE DIVISION.\n",
            "PERFORM THREAD HANDLE IN H1 UNTIL A = B MOVE 1 TO X END-PERFORM.\n",
            "CALL THREAD \"S\" HANDLE IN H1 USING X RETURNING R ON EXCEPTION MOVE 1 TO X END-CALL.\n",
        ),
    )?;
    sweep_steps_and_depths_for(
        &gnu,
        concat!(
            "PROGRAM-ID. PGNU1.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY.\n    FUNCTION ALL INTRINSIC.\n",
            "PROCEDURE DIVISION.\nDECLARATIVES.\nD1 SECTION.\n    USE FOR DEBUGGING ON P1.\nEND DECLARATIVES.\n",
            "P1.\n",
            "    ENTRY \"E1\" USING A.\n",
            "    EXIT PROGRAM RETURNING 1.\n",
            "    OPEN RETRY FOREVER INPUT F1 RETRY 2 TIMES.\n",
            "    ALLOCATE 8 INITIALIZED TO 0 LOC IS 1 RETURNING P.\n",
            "    DISPLAY \"A\" AT 0101 ON EXCEPTION MOVE 1 TO X END-DISPLAY.\n",
            "    EVALUATE X\n        WHEN 1 OR 2\n        WHEN POSITIVE MOVE 1 TO X\n    END-EVALUATE.\n",
            "    EVALUATE X ALSO Y\n        WHEN 1 ALSO 2 OR 3 MOVE 1 TO X\n    END-EVALUATE.\n",
            "    GO TO ENTRY \"E1\" DEPENDING ON X.\n",
            "    PERFORM THREAD P1 UNTIL A = B.\n",
        ),
    )?;
    sweep_steps_and_depths_for(
        &gnu,
        concat!(
            "PROGRAM-ID. PGNU2.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY.\n    FUNCTION ALL INTRINSIC.\n",
            "PROCEDURE DIVISION.\n",
            "    INSPECT X TALLYING C FOR BOGUS FOR CHARACTERS BEFORE \"A\" REPLACING CHARACTERS BY \"B\" AFTER \"C\".\n",
            "    PERFORM 2 TIMES MOVE 1 TO X END-PERFORM.\n",
            "    READ F1 RETRY 1 TIMES.\n",
            "    REWRITE R1 RETRY 1 TIMES.\n",
            "    WRITE R1 RETRY 1 TIMES.\n",
            "    SEARCH T WHEN A = B MOVE 1 TO X END-SEARCH.\n",
            "    SET ENVIRONMENT \"A\" TO \"B\" P TO ENTRY \"E\" P TO FUNCTION F P TO ADDRESS OF ENTRY \"E\".\n",
            "    START F1 KEY LENGTH 4.\n",
            "    STOP RUN RETURNING 0.\n",
            "    TRANSFORM \"A\" FROM \"A\" TO \"B\".\n",
            "    TRANSFORM TRIM(\"A\") FROM \"A\" TO \"B\".\n",
            "    UNSTRING \"AB\" INTO X.\n",
            "    XML GENERATE X FROM Y SUPPRESS Z.\n",
            "    XML GENERATE X FROM FUNCTION ORD(\"A\").\n",
        ),
    )
}
