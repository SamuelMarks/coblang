//! Stage 11 exhaustive 100% function, line, and branch coverage suite for `coblang-syntax`.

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
    CdfEnv, DebugLinePolicy, InMemoryCopybookResolver, LineIndicator, MarginZone, NormalizedLine,
    PpToken, PpTokenKind, PreprocessConfig, PreprocessedUnit, SpacingHint, preprocess_source_file,
};
use coblang_syntax::lexer::lex_tokens;
use coblang_syntax::parser::parse_tokens;
use coblang_syntax::{StringPrefix, Token, TokenKind, WordRole, parse_preprocessed_unit};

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
    let mem = InMemoryCopybookResolver::new();
    run_src_with_copybooks(src, fmt, dialect, &mem)
}

/// Preprocesses, lexes, and parses `src` with custom `mem` copybooks under `fmt` and `dialect`.
///
/// # Arguments
///
/// * `src` - Synthetic COBOL source text.
/// * `fmt` - Active [`SourceFormat`].
/// * `dialect` - Active [`DialectConfig`].
/// * `mem` - In-memory copybook resolver.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing or parsing fails.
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
    let unit = preprocess_source_file("s11.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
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

/// Constructs a word [`Token`] for direct token-stream parser tests.
///
/// # Arguments
///
/// * `sym` - Interned symbol ID.
/// * `sp` - Source span.
const fn mk_word(sym: coblang_common::SymbolId, sp: SourceSpan) -> Token {
    Token {
        kind: TokenKind::Word {
            sym,
            area: MarginZone::AreaB,
            role: WordRole::ContextSoftWord,
        },
        span: sp,
    }
}

/// Covers remaining lines and branches in `src/lib.rs` and `src/lexer.rs`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected capacity errors.
#[test]
fn cover_lib_and_lexer_remaining_gaps() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    run_src("PROGRAM-ID. \"   \".\n", SourceFormat::Free, &gnu)?;

    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &gnu,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 256);
    let mut unit = preprocess_source_file(
        "raw.cob",
        Path::new("."),
        "PROGRAM-ID. P1.\n",
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    if let Some(p1_tok) = unit.tokens.iter().find(|t| t.text == "P1").cloned() {
        let end_off = p1_tok
            .span
            .start
            .as_u32()
            .saturating_add(p1_tok.span.len.as_u32());
        unit.tokens.insert(
            0,
            PpToken {
                kind: PpTokenKind::SeparatorPunct,
                text: String::from(" "),
                span: SourceSpan::new(
                    p1_tok.span.file_id,
                    ByteOffset::new(end_off),
                    ByteLength::ZERO,
                    ExpansionId::ROOT,
                ),
                zone: MarginZone::FreeFlow,
                spacing: SpacingHint::Space,
            },
        );
    }
    let mut interner = SymbolInterner::new();
    let _ignored = parse_preprocessed_unit(&unit, &gnu, &mut interner, &mut sink)?;

    cover_lexer_picture_and_national_zero_len(&gnu)
}

/// Covers `keep_dot`, control-char tab/newline filtering in `PICTURE`, and empty `N""`/`NX""` literals.
///
/// # Arguments
///
/// * `gnu` - Base `GnuCOBOL` [`DialectConfig`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected lexer capacity errors.
fn cover_lexer_picture_and_national_zero_len(gnu: &DialectConfig) -> Result<()> {
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 256);

    let pic_dot_tight = [
        mk_pp(
            PpTokenKind::Word,
            "PIC",
            MarginZone::AreaB,
            SpacingHint::Space,
        ),
        mk_pp(
            PpTokenKind::Word,
            "9",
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
            "99",
            MarginZone::AreaB,
            SpacingHint::Tight,
        ),
    ];
    let _ignored = lex_tokens(&pic_dot_tight, eof_sp, gnu, &mut interner, &mut sink)?;

    let pic_tab_ctrl = [
        mk_pp(
            PpTokenKind::Word,
            "PIC",
            MarginZone::AreaB,
            SpacingHint::Space,
        ),
        mk_pp(
            PpTokenKind::Word,
            "X\t\n\r\x07",
            MarginZone::AreaB,
            SpacingHint::Space,
        ),
    ];
    let _ignored = lex_tokens(&pic_tab_ctrl, eof_sp, gnu, &mut interner, &mut sink)?;

    let pic_fused_dot = [
        mk_pp(
            PpTokenKind::Word,
            "PIC+9",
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
            "99",
            MarginZone::AreaB,
            SpacingHint::Tight,
        ),
    ];
    let _ignored = lex_tokens(&pic_fused_dot, eof_sp, gnu, &mut interner, &mut sink)?;

    let mut nat_cfg = gnu.clone();
    nat_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::NationalLiterals,
        FeatureDisposition::Ok,
    );
    nat_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::HexadecimalNationalLiterals,
        FeatureDisposition::Ok,
    );
    run_src(
        "PROGRAM-ID. NL1.\nPROCEDURE DIVISION.\n    DISPLAY N\"\" NX\"\".\n",
        SourceFormat::Free,
        &nat_cfg,
    )?;
    Ok(())
}

/// Covers remaining branches in `word_directives.rs`, `parser/mod.rs`, and `report_screen.rs`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected capacity errors.
#[test]
fn cover_word_directives_mod_and_report_screen_gaps() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let mk_ln = |line_no: u32, indicator: LineIndicator, code: &str| NormalizedLine {
        line_no,
        sequence: String::new(),
        indicator,
        zone: MarginZone::FreeFlow,
        code: String::from(code),
        span: sp,
        listing_control: None,
    };

    let unit = PreprocessedUnit {
        root_file_id: FileId::new(1),
        root_eof_offset: ByteOffset::ZERO,
        root_lines: Vec::new(),
        active_lines: vec![
            mk_ln(1, LineIndicator::VendorDirectiveDollar, "   "),
            mk_ln(2, LineIndicator::NormalSpace, ">>"),
            mk_ln(3, LineIndicator::NormalSpace, ">>OTHER"),
            mk_ln(4, LineIndicator::NormalSpace, ">>SOURCE"),
            mk_ln(5, LineIndicator::NormalSpace, ">>SOURCE FORMAT IS"),
            mk_ln(6, LineIndicator::NormalSpace, ">>SOURCE FREE"),
            mk_ln(7, LineIndicator::NormalSpace, ">>SOURCE FORMAT 'FIXED'"),
            mk_ln(8, LineIndicator::NormalSpace, ">>SOURCE IS \"FREE\""),
        ],
        tokens: Vec::new(),
        cdf_env: CdfEnv::default(),
    };
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 256);
    let mut interner = SymbolInterner::new();
    let _ignored = parse_preprocessed_unit(&unit, &gnu, &mut interner, &mut sink)?;

    for prog_src in [
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. \"\".\nPROCEDURE DIVISION.\n    CONTINUE.\nIDENTIFICATION DIVISION.\nPROGRAM-ID. IN1.\nPROCEDURE DIVISION.\n    CONTINUE.\nEND PROGRAM \"\".\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. \"   \".\nPROCEDURE DIVISION.\n    CONTINUE.\nIDENTIFICATION DIVISION.\nPROGRAM-ID. IN2.\nPROCEDURE DIVISION.\n    CONTINUE.\nEND PROGRAM \"   \".\n",
        "PROGRAM-ID. \" P1 \".\n",
        "PROGRAM-ID. RS1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC X(16).\nPROCEDURE DIVISION.\n    ACCEPT X FROM ENVIRONMENT ON ESCAPE CONTINUE END-ACCEPT.\n    ACCEPT X FROM ENVIRONMENT NOT ON ESCAPE CONTINUE END-ACCEPT.\n",
    ] {
        run_src(prog_src, SourceFormat::Free, &gnu)?;
    }
    Ok(())
}

/// Covers remaining lines and branches in `parser/data.rs`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected capacity errors.
#[test]
fn cover_data_division_remaining_gaps() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    for src in [
        "PROGRAM-ID. D1.\nDATA DIVISION.\nFILE SECTION.\nFD F1 CODE-SET IS ASCII FOR REC1 EXTERNAL.\nWORKING-STORAGE SECTION.\n01 X PIC X.\nMY-BOGUS SECTION.\n",
        "PROGRAM-ID. D2.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC X.\n<\n",
        "PROGRAM-ID. D3.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 T1 IS TYPEDEF PIC X(4).\n01 U1 USAGE T1.\n01 L1 LIKE T1 (+ 4).\n01 L2 LIKE T1 (- 2).\n78 K-AMP1 VALUE 'A' & 2.\n78 K-AMP2 VALUE 1 & 2.\n78 K-DIV VALUE 8 / 2.\n01 K-SINT CONSTANT AS 5 +2 -1.\n01 K-UNARY2 CONSTANT AS (+ 5) + (- 3).\n",
    ] {
        run_src(src, SourceFormat::Free, &gnu)?;
    }

    cover_data_constant_and_dialect_branches()
}

/// Covers `01 CONSTANT` and `CONSTANT` recovery across `Ibm`, `MicroFocus`, and `Cobol85` in `parser/data.rs`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected capacity errors.
fn cover_data_constant_and_dialect_branches() -> Result<()> {
    let mut ibm_res = DialectConfig::for_dialect(Dialect::Ibm);
    ibm_res.explicit_relax_syntax = ExplicitSyntaxRelaxation::DefaultStandard;
    ibm_res.explicit_not_reserved_words.remove("CONSTANT");
    ibm_res.reserved_words.insert(String::from("CONSTANT"));
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. IC1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X CONSTANT AS 1.\n",
        SourceFormat::Free,
        &ibm_res,
    )?;

    let mut ibm_exp = DialectConfig::for_dialect(Dialect::Ibm);
    ibm_exp.explicit_relax_syntax = ExplicitSyntaxRelaxation::DefaultStandard;
    ibm_exp.explicit_not_reserved_words.remove("CONSTANT");
    ibm_exp.reserved_words.remove("CONSTANT");
    ibm_exp
        .explicit_reserved_words
        .insert(String::from("CONSTANT"));
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. IC2.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X CONSTANT AS 1.\n",
        SourceFormat::Free,
        &ibm_exp,
    )?;

    let mut mf = DialectConfig::for_dialect(Dialect::MicroFocus);
    mf.explicit_relax_syntax = ExplicitSyntaxRelaxation::DefaultStandard;
    mf.explicit_not_reserved_words.remove("CONSTANT");
    mf.explicit_reserved_words.insert(String::from("CONSTANT"));
    for mf_src in [
        "PROGRAM-ID. MFC1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n78 K78 VALUE 5.\n01 C1 CONSTANT IS GLOBAL AS (1 + 2) + K78.\n01 C2 CONSTANT AS BAD1 BAD2.\n01 C3 CONSTANT AS (BAD1.\nPROCEDURE DIVISION.\n",
        "PROGRAM-ID. MFC2.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 C4 CONSTANT AS (BAD1.",
        "PROGRAM-ID. MFC3.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 C5 CONSTANT AS 1\nPROCEDURE DIVISION.\n",
    ] {
        run_src(mf_src, SourceFormat::Free, &mf)?;
    }

    let mut mf_ok = mf;
    mf_ok.feature_rules.insert(
        coblang_diag::FeatureRuleKey::Constant01,
        FeatureDisposition::Ok,
    );
    run_src(
        "PROGRAM-ID. MFC4.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 C6 CONSTANT AS 1.\n",
        SourceFormat::Free,
        &mf_ok,
    )?;

    let mut c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    c85.explicit_not_reserved_words.clear();
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. C85C.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X1 CONSTANT EXTRA.\n01 X2 PIC X CONSTANT.\n01 X3 COMP CONSTANT.\n01 X4 CONSTANT\nPROCEDURE DIVISION.\n",
        SourceFormat::Free,
        &c85,
    )?;
    Ok(())
}

/// Covers remaining functions, lines, and branches in `parser/ident_env.rs`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected capacity errors.
#[test]
fn cover_ident_env_remaining_gaps() -> Result<()> {
    let mut mf = DialectConfig::for_dialect(Dialect::MicroFocus);
    mf.explicit_relax_syntax = ExplicitSyntaxRelaxation::DefaultStandard;
    mf.explicit_not_reserved_words.remove("CONSTANT");
    mf.explicit_reserved_words.insert(String::from("CONSTANT"));
    run_src(
        "PROGRAM-ID. MFS1.\nENVIRONMENT DIVISION.\nSPECIAL-NAMES. SYMBOLIC CONSTANT M1 's1' M2 's2'.\n",
        SourceFormat::Free,
        &mf,
    )?;
    run_src(
        "PROGRAM-ID. MFS2.\nENVIRONMENT DIVISION.\nSPECIAL-NAMES. SYMBOLIC CONSTANT M3 10.\n",
        SourceFormat::Free,
        &mf,
    )?;

    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let mut capped = SymbolInterner::with_limit(6);
    let s_pid = capped.intern("PROGRAM-ID")?;
    let s_p1 = capped.intern("P1")?;
    let s_env = capped.intern("ENVIRONMENT")?;
    let s_div = capped.intern("DIVISION")?;
    let kw_special_names = capped.intern("SPECIAL-NAMES")?;
    let kw_switch = capped.intern("SWITCH")?;
    let dot = Token {
        kind: TokenKind::Period,
        span: eof_sp,
    };
    let sw_toks = [
        mk_word(s_pid, eof_sp),
        dot.clone(),
        mk_word(s_p1, eof_sp),
        dot.clone(),
        mk_word(s_env, eof_sp),
        mk_word(s_div, eof_sp),
        dot.clone(),
        mk_word(kw_special_names, eof_sp),
        dot.clone(),
        mk_word(kw_switch, eof_sp),
        Token {
            kind: TokenKind::IntegerLit(s_p1),
            span: eof_sp,
        },
        dot,
    ];
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let _ignored = parse_tokens(&sw_toks, eof_sp, &gnu, &mut capped, &mut sink)?;

    cover_select_free_format_clauses()
}

/// Covers `SELECT` and `ASSIGN` sub-clauses in `SourceFormat::Free` without column-72 truncation.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected capacity errors.
fn cover_select_free_format_clauses() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
    cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::AssignUsingVariable,
        FeatureDisposition::Warning,
    );
    cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::AssignDiskFrom,
        FeatureDisposition::Error,
    );
    cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::AssignExtDyn,
        FeatureDisposition::Ok,
    );

    let src = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. SEL1.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN 'f' TRACK-AREA IS 100 ORGANIZATION SEQUENTIAL.
    SELECT F2 ASSIGN 'f' TRACK-LIMIT IS 10 ORGANIZATION SEQUENTIAL.
    SELECT F3 ASSIGN 'f' ACTUAL KEY IS K1.
    SELECT F4 ASSIGN 'f' ORGANIZATION INDEXED
        RECORD KEY IS K1 NO DUPLICATES DUPLICATES PASSWORD IS 'p1' PASSWORD IS .
    SELECT F5 ASSIGN 'f' COLLATING SEQUENCE IS A1.
    SELECT F6 ASSIGN 'f' COLLATING SEQUENCE FOR ALPHANUMERIC IS A1.
    SELECT F7 ASSIGN 'f' COLLATING SEQUENCE FOR K1 IS A1.
    SELECT F8 ASSIGN 'f' COLLATING SEQUENCE FOR K2 IS .
    SELECT F9 ASSIGN 'f' COLLATING SEQUENCE FOR .
    SELECT F10 ASSIGN 'f' LOCK MODE IS MANUAL
        BULK-ADDITION WITH LOCK ON RECORD RECORD KEY IS K1.
    SELECT F11 ASSIGN 'f' LOCK MODE IS MANUAL RECORD SEQUENTIAL.
    SELECT F12 ASSIGN TO USING U1 DISK FROM U2 EXTERNAL D1.
    SELECT F13 ASSIGN 'f' ORGANIZATION INDEXED RECORD KEY IS K1
        ALTERNATE RECORD KEY IS AK1
        NO DUPLICATES PASSWORD IS 'pw' WITH NO DUPLICATES WITH DUPLICATES WITH .
    SELECT F14 ASSIGN 'f' ORGANIZATION INDEXED RECORD KEY IS K1
        ALTERNATE RECORD KEY IS AK2 PASSWORD IS .
";
    run_src(src, SourceFormat::Free, &cfg)
}

/// Covers `ENTRY FOR GO TO`, `GO TO ENTRY`, and remaining statement/paragraph branches in `parser/stmt.rs`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected capacity errors.
#[test]
fn cover_stmt_goto_entry_and_verbs_gaps() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let goto_prog = "\
PROGRAM-ID. GE1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC 99.
PROCEDURE DIVISION.
    ENTRY FOR GO TO 'e1'.
    ENTRY FOR GO .
    ENTRY FOR 'e2'.
    GO TO ENTRY 'e1' E2 DEPENDING ON X.
    GO TO ENTRY 'e1'.
    GO TO ENTRY + .
";
    run_src(goto_prog, SourceFormat::Free, &gnu)?;

    let mut wno = gnu.clone();
    wno.driver_flags.set(
        coblang_diag::DriverDialectFlag::SuppressDialectWarnings,
        true,
    );
    run_src(goto_prog, SourceFormat::Free, &wno)?;

    let mut efg_ok = gnu.clone();
    efg_ok.feature_rules.insert(
        coblang_diag::FeatureRuleKey::EntryForGoto,
        FeatureDisposition::Ok,
    );
    run_src(goto_prog, SourceFormat::Free, &efg_ok)?;

    let mut ge_err = gnu.clone();
    ge_err.feature_rules.insert(
        coblang_diag::FeatureRuleKey::GotoEntry,
        FeatureDisposition::Error,
    );
    run_src(goto_prog, SourceFormat::Free, &ge_err)?;

    let c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    let iso_goto = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. GE2.\n",
        "PROCEDURE DIVISION.\n    ENTRY FOR GO TO 'e1'.\n"
    );
    run_src(iso_goto, SourceFormat::Free, &c85)?;

    let mut c85_rel = c85.clone();
    c85_rel.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    run_src(iso_goto, SourceFormat::Free, &c85_rel)?;

    cover_stmt_remaining_verbs_and_paragraphs(&gnu, &c85)
}

/// Covers remaining `OPEN`, `SEARCH`, `TRANSFORM`, `EXIT`, `USE FOR DEBUGGING`, and numeric paragraph branches in `stmt.rs`.
///
/// # Arguments
///
/// * `gnu` - Base `GnuCOBOL` [`DialectConfig`].
/// * `c85` - Base COBOL-85 [`DialectConfig`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected capacity errors.
fn cover_stmt_remaining_verbs_and_paragraphs(
    gnu: &DialectConfig,
    c85: &DialectConfig,
) -> Result<()> {
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let s_pid = interner.intern("PROGRAM-ID")?;
    let s_p1 = interner.intern("P1")?;
    let s_proc = interner.intern("PROCEDURE")?;
    let s_div = interner.intern("DIVISION")?;
    let kw_goto = interner.intern("GO")?;
    let kw_target = interner.intern("TO")?;
    let s_entry = interner.intern("ENTRY")?;
    let dot = Token {
        kind: TokenKind::Period,
        span: eof_sp,
    };
    let goto_eof = [
        mk_word(s_pid, eof_sp),
        dot.clone(),
        mk_word(s_p1, eof_sp),
        dot.clone(),
        mk_word(s_proc, eof_sp),
        mk_word(s_div, eof_sp),
        dot,
        mk_word(kw_goto, eof_sp),
        mk_word(kw_target, eof_sp),
        mk_word(s_entry, eof_sp),
        Token {
            kind: TokenKind::StringLit {
                bytes: b"e1".to_vec(),
                prefix: StringPrefix::Plain,
            },
            span: eof_sp,
        },
    ];
    let _ignored = parse_tokens(&goto_eof, eof_sp, gnu, &mut interner, &mut sink)?;

    let mut gnu_noref = gnu.clone();
    gnu_noref.reserved_words.remove("REFERENCES");
    gnu_noref
        .explicit_not_reserved_words
        .insert(String::from("REFERENCES"));
    run_src(
        "PROGRAM-ID. NR1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC X.\nPROCEDURE DIVISION.\nDECLARATIVES.\nD1 SECTION.\n    USE FOR DEBUGGING ON ALL OF X.\nEND DECLARATIVES.\n",
        SourceFormat::Free,
        &gnu_noref,
    )?;

    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. TR1.\nPROCEDURE DIVISION.\n    TRANSFORM SECTION FOO.\n",
        SourceFormat::Free,
        c85,
    )?;

    run_src(
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. PC1.\n       PROCEDURE DIVISION.\n           PIC.\n",
        SourceFormat::Fixed,
        gnu,
    )?;

    cover_stmt_open_search_transform_and_numeric_para(gnu, c85)
}

/// Covers `OPEN`, `SEARCH`, bare-intrinsic `TRANSFORM`, `EXIT` before `SECTION`, and numeric paragraph boundaries.
///
/// # Arguments
///
/// * `gnu` - Base `GnuCOBOL` [`DialectConfig`].
/// * `c85` - Base COBOL-85 [`DialectConfig`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on unexpected capacity errors.
fn cover_stmt_open_search_transform_and_numeric_para(
    gnu: &DialectConfig,
    c85: &DialectConfig,
) -> Result<()> {
    let free_verbs = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. FV1.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC 99.
01 G.
   05 TBL OCCURS 4 ASCENDING KEY IS TBL-K INDEXED BY IDX.
      10 TBL-K PIC 99.
PROCEDURE DIVISION.
    OPEN INPUT F1 ALLOWING READERS F2 ALLOWING UPDATERS F3 ALLOWING BOGUS.
    OPEN I-O F1 LEAVE F2 WITH BULK-ADDITION F3 WITH MASS-UPDATE.
    SEARCH ALL TBL WHEN TBL-K(1) = 1 CONTINUE AT END CONTINUE END-SEARCH.
    SEARCH ALL TBL WHEN TBL-K(1) = 1 CONTINUE END CONTINUE.
    TRANSFORM SIN IN G FROM 'a' TO 'b'.
    TRANSFORM SIN OF G FROM 'a' TO 'b'.
    MOVE 1 TO X 10 SECTION.
    STOP RUN 20 SECTION.
    EXIT
    S1 SECTION.
    STOP RUN.
";
    run_src(free_verbs, SourceFormat::Free, gnu)?;
    run_src(
        "PROGRAM-ID. SE1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 G.\n   05 TBL OCCURS 2 INDEXED BY IDX PIC 9.\nPROCEDURE DIVISION.\n    SEARCH TBL WHEN TBL(1) = 1 CONTINUE\nEND PROGRAM SE1.\n",
        SourceFormat::Free,
        gnu,
    )?;

    run_src("0300.\n    STOP RUN.\n", SourceFormat::Free, gnu)?;
    run_src(", 0300.\n    STOP RUN.\n", SourceFormat::Free, gnu)?;

    run_src(
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. NP1.\n       PROCEDURE DIVISION.\n           DISPLAY 'A'\n       0100.\n           STOP RUN.\n",
        SourceFormat::Fixed,
        c85,
    )?;

    let mut mem = InMemoryCopybookResolver::new();
    mem.insert(
        None,
        "nump2.cpy",
        "nump2.cpy",
        "      * padding line one to advance copybook byte offset\n      * padding line two to advance copybook byte offset\n      * padding line three to advance copybook byte offset\n      * padding line four to advance copybook byte offset\n       0200.\n           CONTINUE.\n",
    );
    run_src_with_copybooks(
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. NP2.\n       PROCEDURE DIVISION.\n           DISPLAY 'A'\n           COPY \"nump2.cpy\".\n",
        SourceFormat::Fixed,
        c85,
        &mem,
    )?;
    Ok(())
}
