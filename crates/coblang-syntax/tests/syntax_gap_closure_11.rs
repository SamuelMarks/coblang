//! Targeted 100.00% function, line, and branch gap-closure tests for `coblang-syntax`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, Dialect, ExpansionId, FileId, Result, SourceFormat, SourceSpan,
};
use coblang_diag::{
    DiagnosticSink, DialectConfig, ExplicitSyntaxRelaxation, FeatureDisposition, SourceMap,
    SymbolInterner, WarningPolicy, dialect_conf::CliIntrinsicImportMode,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, LineIndicator, MarginZone, PpToken, PpTokenKind,
    PreprocessConfig, SpacingHint, preprocess_source_file,
};
use coblang_syntax::{
    ParserLimits, Token, TokenKind, WordRole, lex_tokens, parse_preprocessed_unit,
    parse_preprocessed_unit_with_limits, parse_tokens,
};

/// Preprocesses, lexes, and parses `src` under `fmt` and `dialect`.
///
/// # Arguments
///
/// * `src` - Synthetic COBOL source code.
/// * `fmt` - Source reference format.
/// * `dialect` - Active [`DialectConfig`].
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
fn run_syntax(src: &str, fmt: SourceFormat, dialect: &DialectConfig) -> Result<DiagnosticSink> {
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
    let unit = preprocess_source_file(
        "gap11.cob",
        Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let mut interner = SymbolInterner::new();
    let _ignored = parse_preprocessed_unit(&unit, dialect, &mut interner, &mut sink)?;
    Ok(sink)
}

/// Sweeps `SymbolInterner::with_limit(cap)` from `0` through `16` over `parse_preprocessed_unit_with_limits`.
///
/// # Arguments
///
/// * `src` - Synthetic COBOL source code.
/// * `fmt` - Source reference format.
/// * `dialect` - Active [`DialectConfig`].
///
/// # Errors
///
/// Propagates preprocessing errors.
fn sweep_pp_unit_interner_caps(
    src: &str,
    fmt: SourceFormat,
    dialect: &DialectConfig,
) -> Result<()> {
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: fmt,
        dialect_config: dialect,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let unit = preprocess_source_file("cap.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    for cap in 0..=18 {
        let mut capped = SymbolInterner::with_limit(cap);
        let mut s2 = DiagnosticSink::new(WarningPolicy::new(), 128);
        let _ignored = parse_preprocessed_unit_with_limits(
            &unit,
            dialect,
            ParserLimits::default(),
            &mut capped,
            &mut s2,
        );
    }
    Ok(())
}

/// Closes remaining lines and branches in `lexer.rs`, `lib.rs`, and `parser/mod.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_lexer_lib_and_mod_100() -> Result<()> {
    let sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::new(10),
        ByteLength::new(8),
        ExpansionId::ROOT,
    );
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);

    let mk_pp = |kind: PpTokenKind, text: &str, spacing: SpacingHint| PpToken {
        kind,
        text: String::from(text),
        span: sp,
        zone: MarginZone::AreaB,
        spacing,
    };

    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 256);
    let _ignored = lex_tokens(
        &[
            mk_pp(PpTokenKind::Word, "PIC", SpacingHint::Space),
            mk_pp(PpTokenKind::Word, "X", SpacingHint::Space),
            mk_pp(PpTokenKind::Period, ".", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "X\tX", SpacingHint::Tight),
            mk_pp(PpTokenKind::Period, ".", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "PIC+9", SpacingHint::Space),
            mk_pp(PpTokenKind::Period, ".", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "9", SpacingHint::Tight),
            mk_pp(PpTokenKind::Period, ".", SpacingHint::Tight),
        ],
        sp,
        &gnu,
        &mut interner,
        &mut sink,
    )?;

    let _ignored = run_syntax(
        "PROGRAM-ID. \"   \".\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC N VALUE N\"\".\n",
        SourceFormat::Free,
        &gnu,
    )?;
    let _ignored = run_syntax(
        "PROGRAM-ID. \" P1 \".\nIDENTIFICATION DIVISION.\nPROGRAM-ID. INNER1.\nEND PROGRAM \"\".\nIDENTIFICATION DIVISION.\nPROGRAM-ID. INNER2.\nEND PROGRAM \"   \".\nEND PROGRAM P1.\n",
        SourceFormat::Free,
        &gnu,
    )?;
    let _ignored = run_syntax("PROGRAM-ID. \"P2\".\n", SourceFormat::Free, &c23)?;
    Ok(())
}

/// Closes remaining lines and branches in `word_directives.rs` and `lib.rs` raw-name normalization.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_word_directives_and_raw_name_100() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &gnu,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut s_raw = DiagnosticSink::new(WarningPolicy::new(), 128);
    let mut unit = preprocess_source_file(
        "rawname.cob",
        Path::new("."),
        "PROGRAM-ID. P1.\n",
        &pp_cfg,
        &mut sm,
        &mut s_raw,
    )?;
    if let Some(p1_sp) = unit.tokens.iter().find(|t| t.text == "P1").map(|t| t.span) {
        unit.tokens.insert(
            0,
            PpToken {
                kind: PpTokenKind::SeparatorPunct,
                text: String::from("   "),
                span: p1_sp,
                zone: MarginZone::AreaB,
                spacing: SpacingHint::Space,
            },
        );
    }
    if let Some(base_ln) = unit.active_lines.first().cloned() {
        let mut dollar_ln = base_ln.clone();
        dollar_ln.indicator = LineIndicator::VendorDirectiveDollar;
        dollar_ln.code = String::from("   ");
        unit.active_lines.push(dollar_ln);
        for code_txt in [
            ">>",
            ">>OTHER",
            ">>SOURCE",
            ">>SOURCE FORMAT IS \"FREE\"",
            ">>SOURCE 'FREE'",
            ">>SOURCE FREE",
        ] {
            let mut ln = base_ln.clone();
            ln.code = String::from(code_txt);
            unit.active_lines.push(ln);
        }
    }
    let mut int_raw = SymbolInterner::new();
    let _ignored = parse_preprocessed_unit(&unit, &gnu, &mut int_raw, &mut s_raw)?;

    let mut rsv_cfg = gnu.clone();
    rsv_cfg
        .explicit_reserved_words
        .insert(String::from("MYWORD=STOP"));
    rsv_cfg
        .explicit_reserved_words
        .insert(String::from("MYWORD2"));
    sweep_pp_unit_interner_caps("PROGRAM-ID. P.\n", SourceFormat::Free, &rsv_cfg)?;

    for (fmt, snippet) in [
        (
            SourceFormat::Fixed,
            "      $SET ADDRSV 'MYR1' ADDSYN 'STOP' = 'MYS1'\n       PROGRAM-ID. P.\n",
        ),
        (
            SourceFormat::Fixed,
            "      $SET OVERRIDE 'STOP' = 'MYO1'\n       PROGRAM-ID. P.\n",
        ),
        (
            SourceFormat::Fixed,
            "      $SET MAKESYN 'MYM1' = 'STOP'\n       PROGRAM-ID. P.\n",
        ),
        (SourceFormat::Free, "$SET ADDRSV 'MYF1'\nPROGRAM-ID. P.\n"),
        (
            SourceFormat::Free,
            ">>COBOL-WORDS RESERVE MYCW1\nPROGRAM-ID. P.\n",
        ),
        (
            SourceFormat::Free,
            ">>COBOL-WORDS EQUATE STOP WITH MYEQ1\nPROGRAM-ID. P.\n",
        ),
        (
            SourceFormat::Free,
            ">>COBOL-WORDS SUBSTITUTE STOP BY MYSUB1\nPROGRAM-ID. P.\n",
        ),
        (
            SourceFormat::Free,
            "PROGRAM-ID. P.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nSPECIAL-NAMES. SWITCH 0 IS SW0.\n",
        ),
    ] {
        sweep_pp_unit_interner_caps(snippet, fmt, &gnu)?;
    }

    Ok(())
}

/// Closes remaining lines and branches in `parser/data.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_parser_data_100() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let c85 = DialectConfig::for_dialect(Dialect::Cobol85);

    let _ignored = run_syntax(
        r#"IDENTIFICATION DIVISION.
PROGRAM-ID. DG1.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO "f1".
DATA DIVISION.
FILE SECTION.
FD F1 CODE-SET IS ASCII FOR REC-1 EXTERNAL.
01 REC-1 PIC X(10).
WORKING-STORAGE SECTION.
01 T1 PIC X TYPEDEF.
01 V1 USAGE IS T1.
01 A PIC X(5).
01 B LIKE A(- 2).
01 C LIKE A(+ 2).
78 K1 VALUE 1 + 2, .
78 K2 VALUE & "A".
78 K3 VALUE "A" & K1.
78 K4 VALUE 10 +5.
78 K5 VALUE 10 -3.
78 K6 VALUE (1 + 2) * 3.
78 K7 VALUE - 5.
MY-SEC SECTION.
"#,
        SourceFormat::Free,
        &gnu,
    )?;

    let _ignored = run_syntax(
        "PROGRAM-ID. DG2.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 A PIC X.\n<\n",
        SourceFormat::Free,
        &gnu,
    )?;
    let _ignored = run_syntax(
        "PROGRAM-ID. DG3.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n78 K8 VALUE 1 + 2,\nPROCEDURE DIVISION.\nSTOP RUN.\n",
        SourceFormat::Free,
        &gnu,
    )?;

    // Micro Focus `01 CONSTANT` branches.
    let mut mf_const = DialectConfig::for_dialect(Dialect::MicroFocus);
    mf_const.reserved_words.insert(String::from("CONSTANT"));
    let _ignored = run_syntax(
        "PROGRAM-ID. MFC1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n78 K78 VALUE 1.\n01 C1 CONSTANT IS GLOBAL AS 5.\n01 C2 CONSTANT AS (K78 + FOO) BAR.\n01 C3 CONSTANT AS 5\nPROCEDURE DIVISION.\nSTOP RUN.\n",
        SourceFormat::Free,
        &mf_const,
    )?;
    let _ignored = run_syntax(
        "PROGRAM-ID. MFC2.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 C4 CONSTANT AS (FOO.\n01 AFTER-P PIC X.\nPROCEDURE DIVISION.\nSTOP RUN.\n",
        SourceFormat::Free,
        &mf_const,
    )?;
    let _ignored = run_syntax(
        "PROGRAM-ID. MFC3.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 C5 CONSTANT AS (FOO.\n01 AFTER-EOF PIC X.\n",
        SourceFormat::Free,
        &mf_const,
    )?;

    let mut mf_relaxed = mf_const.clone();
    mf_relaxed.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let _ignored = run_syntax(
        "PROGRAM-ID. MFC4.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 C6 CONSTANT AS 5.\n",
        SourceFormat::Free,
        &mf_relaxed,
    )?;

    let mut mf_allowed = mf_const;
    mf_allowed.feature_rules.insert(
        coblang_diag::FeatureRuleKey::Constant01,
        FeatureDisposition::Ok,
    );
    let _ignored = run_syntax(
        "PROGRAM-ID. MFC5.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 C7 CONSTANT AS 5.\n",
        SourceFormat::Free,
        &mf_allowed,
    )?;

    // Strict COBOL-85 `HANDLE` fallback branches.
    let _ignored = run_syntax(
        "PROGRAM-ID. H85.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 H1 PIC X HANDLE.\n01 H2 USAGE COMP HANDLE.\n01 H3 HANDLE\nPROCEDURE DIVISION.\nSTOP RUN.\n",
        SourceFormat::Free,
        &c85,
    )?;

    Ok(())
}

/// Closes remaining functions, lines, and branches in `parser/ident_env.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_ident_env_100() -> Result<()> {
    let sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mf = DialectConfig::for_dialect(Dialect::MicroFocus);

    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let mut mk_w = |w: &str| -> Result<Token> {
        let sym = interner.intern(w)?;
        Ok(Token {
            kind: TokenKind::Word {
                sym,
                role: WordRole::ReservedKeyword,
                area: MarginZone::AreaB,
            },
            span: sp,
        })
    };
    let toks_no_eof = vec![
        mk_w("ENVIRONMENT")?,
        mk_w("DIVISION")?,
        Token {
            kind: TokenKind::Period,
            span: sp,
        },
        mk_w("CONFIGURATION")?,
        mk_w("SECTION")?,
        Token {
            kind: TokenKind::Period,
            span: sp,
        },
        mk_w("SPECIAL-NAMES")?,
        Token {
            kind: TokenKind::Period,
            span: sp,
        },
        mk_w("ALPHABET")?,
        mk_w("A1")?,
        mk_w("IS")?,
        Token {
            kind: TokenKind::Comma,
            span: sp,
        },
    ];
    let _ignored = parse_tokens(&toks_no_eof, sp, &gnu, &mut interner, &mut sink)?;

    let _ignored = run_syntax(
        "PROGRAM-ID. MFS1.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nSPECIAL-NAMES.\n    SYMBOLIC CONSTANT C1 IS 65.\n",
        SourceFormat::Free,
        &mf,
    )?;
    let _ignored = run_syntax(
        "PROGRAM-ID. MFS2.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nSPECIAL-NAMES.\n    SYMBOLIC CONSTANT C1 IS \"A\" C2 IS \"B\".\n",
        SourceFormat::Free,
        &mf,
    )?;
    Ok(())
}

/// Closes remaining `SELECT` clauses in `ident_env.rs` and `DISPLAY`/`ACCEPT` in `report_screen.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_select_and_report_screen_100() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = run_syntax(
        r#"IDENTIFICATION DIVISION.
PROGRAM-ID. IOGAP.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    ALPHABET A1 IS STANDARD-1.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO DISK FROM WS-PATH
        TRACK-AREA IS 100
        TRACK-LIMIT IS 50
        ACTUAL KEY IS K1
        ORGANIZATION IS INDEXED
        COLLATING SEQUENCE OF ALPHANUMERIC IS A1
        COLLATING SEQUENCE OF K1 IS A1
        LOCK MODE IS AUTOMATIC WITH BULK-ADDITION WITH LOCK ON RECORD
        RECORD KEY IS K1 NO DUPLICATES DUPLICATES PASSWORD IS PW1
        ALTERNATE RECORD KEY IS AK1 WITH NO DUPLICATES
        ALTERNATE RECORD KEY IS AK2 WITH PASSWORD IS PW2
        ALTERNATE RECORD KEY IS AK3 NO DUPLICATES.
    SELECT F2 ASSIGN TO "f2"
        ORGANIZATION IS INDEXED
        LOCK MODE IS AUTOMATIC RECORD KEY IS K1 PASSWORD IS .
    SELECT F3 ASSIGN TO "f3"
        COLLATING SEQUENCE OF K1 IS .
    SELECT F4 ASSIGN TO "f4"
        ORGANIZATION IS INDEXED
        RECORD KEY IS K1
        ALTERNATE RECORD KEY IS AK1 PASSWORD IS .
PROCEDURE DIVISION.
    ACCEPT X FROM ENVIRONMENT ON EXCEPTION CONTINUE END-ACCEPT.
    ACCEPT X FROM ENVIRONMENT NOT ON EXCEPTION CONTINUE END-ACCEPT.
    STOP RUN.
"#,
        SourceFormat::Free,
        &gnu,
    )?;

    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &gnu,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut s_disp = DiagnosticSink::new(WarningPolicy::new(), 128);
    let disp_unit = preprocess_source_file(
        "disp_lim.cob",
        Path::new("."),
        "PROGRAM-ID. DL.\nPROCEDURE DIVISION.\n    DISPLAY X LINE 1 + 2 COL 3 + 4.\n",
        &pp_cfg,
        &mut sm,
        &mut s_disp,
    )?;
    for steps in 1..=45 {
        let mut int_d = SymbolInterner::new();
        let mut sd = DiagnosticSink::new(WarningPolicy::new(), 128);
        let _ignored = parse_preprocessed_unit_with_limits(
            &disp_unit,
            &gnu,
            ParserLimits {
                max_steps: steps,
                max_depth: 64,
            },
            &mut int_d,
            &mut sd,
        );
    }

    Ok(())
}

/// Closes `ENTRY FOR GO TO`, `GO TO ENTRY`, `OPEN`, and `SEARCH` branches in `parser/stmt.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_parser_stmt_goto_entry_open_search_100() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);

    let mut no_refs = gnu.clone();
    no_refs
        .explicit_not_reserved_words
        .insert(String::from("REFERENCES"));
    let _ignored = run_syntax(
        "PROGRAM-ID. DREF.\nPROCEDURE DIVISION.\nDECLARATIVES.\nD1 SECTION.\n    USE FOR DEBUGGING ON ALL REFERENCES.\nEND DECLARATIVES.\n",
        SourceFormat::Free,
        &no_refs,
    )?;

    let _ignored = run_syntax(
        "PROGRAM-ID. TRSEC.\nPROCEDURE DIVISION.\n    TRANSFORM SECTION FOO.\n    PIC.\n",
        SourceFormat::Free,
        &c85,
    )?;

    let _ignored = run_syntax(
        r#"IDENTIFICATION DIVISION.
PROGRAM-ID. STGAP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC 9.
01 TBL.
   05 EL OCCURS 4 INDEXED BY IX PIC 9.
PROCEDURE DIVISION.
    ENTRY FOR NOT-GO.
    ENTRY FOR GO TO "E1".
    ENTRY FOR GO .
    GO TO ENTRY "E1" E2 DEPENDING ON X.
    GO TO ENTRY + .
    OPEN INPUT F1 ALLOWING UPDATERS.
    OPEN INPUT F1 ALLOWING .
    OPEN INPUT F1 LEAVE.
    OPEN I-O F1 WITH BULK-ADDITION.
    OPEN I-O F1 WITH MASS-UPDATE.
    SEARCH EL WHEN X = 1 CONTINUE AT END CONTINUE END-SEARCH.
    SEARCH EL WHEN X = 1 CONTINUE END CONTINUE.
    EXIT
S2 SECTION.
    STOP RUN.
"#,
        SourceFormat::Free,
        &gnu,
    )?;

    let _ignored = run_syntax(
        "PROGRAM-ID. GTEOF.\nPROCEDURE DIVISION.\n    GO TO ENTRY \"E1\"",
        SourceFormat::Free,
        &gnu,
    )?;

    let mut wno_d = gnu.clone();
    wno_d.driver_flags.set(
        coblang_diag::DriverDialectFlag::SuppressDialectWarnings,
        true,
    );
    let _ignored = run_syntax(
        "PROGRAM-ID. GTWNO.\nPROCEDURE DIVISION.\n    ENTRY FOR GO TO E1.\n",
        SourceFormat::Free,
        &wno_d,
    )?;

    let mut gt_ok = gnu.clone();
    gt_ok.feature_rules.insert(
        coblang_diag::FeatureRuleKey::GotoEntry,
        FeatureDisposition::Ok,
    );
    let _ignored = run_syntax(
        "PROGRAM-ID. GTOK.\nPROCEDURE DIVISION.\n    ENTRY FOR GO TO E1.\n",
        SourceFormat::Free,
        &gt_ok,
    )?;

    let mut efg_err = gnu;
    efg_err.feature_rules.insert(
        coblang_diag::FeatureRuleKey::EntryForGoto,
        FeatureDisposition::Error,
    );
    let _ignored = run_syntax(
        "PROGRAM-ID. GTERR.\nPROCEDURE DIVISION.\n    ENTRY FOR GO TO E1.\n",
        SourceFormat::Free,
        &efg_err,
    )?;

    let _ignored = run_syntax(
        "PROGRAM-ID. GT23S.\nPROCEDURE DIVISION.\n    ENTRY FOR GO TO E1.\n",
        SourceFormat::Free,
        &c23,
    )?;

    let mut c23_rel = c23;
    c23_rel.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let _ignored = run_syntax(
        "PROGRAM-ID. GT23R.\nPROCEDURE DIVISION.\n    ENTRY FOR GO TO E1.\n",
        SourceFormat::Free,
        &c23_rel,
    )?;
    Ok(())
}

/// Closes `TRANSFORM` qualified intrinsic and integer paragraph-header branches in `parser/stmt.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_parser_stmt_transform_and_int_para_100() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut all_intr = gnu.clone();
    all_intr.cli_intrinsics_mode = CliIntrinsicImportMode::All;
    let _ignored = run_syntax(
        "PROGRAM-ID. TRINTR.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 G.\n   05 SIN PIC X(4).\nPROCEDURE DIVISION.\n    TRANSFORM SIN IN G FROM \"a\" TO \"A\".\n    TRANSFORM SIN OF G FROM \"a\" TO \"A\".\n",
        SourceFormat::Free,
        &all_intr,
    )?;

    let _ignored = run_syntax(
        "       100.\n           STOP RUN.\n",
        SourceFormat::Fixed,
        &gnu,
    )?;
    let _ignored = run_syntax(
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. IP1.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       01 X PIC 9.\n       PROCEDURE DIVISION.\n       P1.\n           MOVE 1 TO X\n       100.\n           STOP RUN.\n",
        SourceFormat::Fixed,
        &gnu,
    )?;

    let mut mem = InMemoryCopybookResolver::new();
    mem.insert(
        None,
        "CP1",
        "CP1.cpy",
        "       100.\n           STOP RUN.\n",
    );
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: &gnu,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 256);
    let unit = preprocess_source_file(
        "ip_copy.cob",
        Path::new("."),
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. IP2.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       01 X PIC 9.\n       PROCEDURE DIVISION.\n       P1.\n           MOVE 1 TO X\n       COPY CP1.\n",
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let mut interner = SymbolInterner::new();
    let _ignored = parse_preprocessed_unit(&unit, &gnu, &mut interner, &mut sink)?;

    Ok(())
}
