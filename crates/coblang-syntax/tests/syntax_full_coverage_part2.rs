//! Targeted 100% function, line, and branch coverage tests for `parser/ident_env.rs` and `parser/data.rs`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, Dialect, ExpansionId, FileId, Result, SourceFormat, SourceSpan,
};
use coblang_diag::{
    DiagnosticSink, DialectConfig, ExplicitSyntaxRelaxation, FeatureDisposition, RelaxedSyntaxMode,
    SourceMap, SymbolInterner, WarningPolicy, dialect_conf::SourceFormatVariant,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, MarginZone, PreprocessConfig, preprocess_source_file,
};
use coblang_syntax::parser::parse_tokens;
use coblang_syntax::{Token, TokenKind, WordRole, parse_preprocessed_unit};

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
fn run_src(src: &str, fmt: SourceFormat, dialect: &DialectConfig) -> Result<()> {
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
    let unit = preprocess_source_file("p2.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let mut interner = SymbolInterner::new();
    let _ignored = parse_preprocessed_unit(&unit, dialect, &mut interner, &mut sink)?;
    Ok(())
}

/// Constructs a word [`Token`] for direct token-stream parser tests.
///
/// # Arguments
///
/// * `sym` - Interned symbol identifier for the word token.
/// * `sp` - Source span attached to the token.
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

/// Covers `PROGRAM-ID`, `OBJECT-COMPUTER`, and `SPECIAL-NAMES` branches in `ident_env.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn cover_ident_and_config_section_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 256);
    let s_pid = interner.intern("PROGRAM-ID")?;
    let s_bad = interner.intern("_BAD")?;
    let s_proc = interner.intern("PROCEDURE")?;
    let s_div = interner.intern("DIVISION")?;
    let s_foo = interner.intern("FOO")?;
    let s_data = interner.intern("DATA")?;
    let dot = Token {
        kind: TokenKind::Period,
        span: eof_sp,
    };
    for tail in [
        [mk_word(s_proc, eof_sp), mk_word(s_div, eof_sp)],
        [mk_word(s_proc, eof_sp), mk_word(s_foo, eof_sp)],
        [mk_word(s_data, eof_sp), mk_word(s_foo, eof_sp)],
    ] {
        let toks = [
            mk_word(s_pid, eof_sp),
            dot.clone(),
            mk_word(s_bad, eof_sp),
            dot.clone(),
            tail[0].clone(),
            tail[1].clone(),
        ];
        let _ignored = parse_tokens(&toks, eof_sp, &gnu, &mut interner, &mut sink)?;
    }

    let s_env = interner.intern("ENVIRONMENT")?;
    let s_cfg = interner.intern("CONFIGURATION")?;
    let s_sec = interner.intern("SECTION")?;
    let s_sn = interner.intern("SPECIAL-NAMES")?;
    let s_alpha = interner.intern("ALPHABET")?;
    let s_a1 = interner.intern("A1")?;
    let s_is = interner.intern("IS")?;
    let sym_switch = interner.intern("SWITCH")?;
    let alpha_eof = [
        mk_word(s_env, eof_sp),
        mk_word(s_div, eof_sp),
        dot.clone(),
        mk_word(s_cfg, eof_sp),
        mk_word(s_sec, eof_sp),
        dot.clone(),
        mk_word(s_sn, eof_sp),
        dot.clone(),
        mk_word(s_alpha, eof_sp),
        mk_word(s_a1, eof_sp),
        mk_word(s_is, eof_sp),
        Token {
            kind: TokenKind::Comma,
            span: eof_sp,
        },
    ];
    let _ignored = parse_tokens(&alpha_eof, eof_sp, &gnu, &mut interner, &mut sink)?;
    let sw_eof = [
        mk_word(s_env, eof_sp),
        mk_word(s_div, eof_sp),
        dot.clone(),
        mk_word(s_sn, eof_sp),
        dot,
        mk_word(sym_switch, eof_sp),
    ];
    let _ignored = parse_tokens(&sw_eof, eof_sp, &gnu, &mut interner, &mut sink)?;

    for s in [
        "PROGRAM-ID. PROCEDURE DIVISION.\n",
        "PROGRAM-ID. PROCEDURE FOO.\n",
        "PROGRAM-ID. P1 RECURSIVE INITIAL.\n",
        "PROGRAM-ID. OC1.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nOBJECT-COMPUTER. IBM1 PROGRAM SEQUENCE FOR ALPHANUMERIC IS A1 FOR NATIONAL IS N1.\nWORKING-STORAGE SECTION.\n01 X PIC X.\n",
        "PROGRAM-ID. OC2.\nENVIRONMENT DIVISION.\nOBJECT-COMPUTER. IBM2 SEQUENCE FOR ALPHANUMERIC .\n",
        "PROGRAM-ID. OC3.\nENVIRONMENT DIVISION.\nOBJECT-COMPUTER. IBM3 SEQUENCE FOR NATIONAL .\n",
        "PROGRAM-ID. OC4.\nENVIRONMENT DIVISION.\nOBJECT-COMPUTER. IBM4 SEQUENCE FOR .\n",
        "PROGRAM-ID. OC5.\nENVIRONMENT DIVISION.\nOBJECT-COMPUTER. IBM5 COLLATING SEQUENCE IS .\n",
        "PROGRAM-ID. OC6.\nENVIRONMENT DIVISION.\nOBJECT-COMPUTER. IBM6 COLLATING SEQUENCE IS A1 N1.\n",
        "PROGRAM-ID. OC7.\nENVIRONMENT DIVISION.\nOBJECT-COMPUTER. IBM7 COLLATING SEQUENCE IS A1 123.\n",
    ] {
        run_src(s, SourceFormat::Free, &gnu)?;
    }
    Ok(())
}

/// Covers `SPECIAL-NAMES` (`ALPHABET`, `SYMBOLIC CONSTANT`, `SWITCH`) across dialects in `ident_env.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn cover_special_names_symbolic_constant_and_switch_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    run_src(
        "PROGRAM-ID. SN1.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    CURRENCY SIGN IS '$' WITH PICTURE SYMBOL .
SPECIAL-NAMES.
    CRT STATUS IS .
SPECIAL-NAMES.
    CURSOR IS .
SPECIAL-NAMES.
    ALPHABET AN1 FOR NATIONAL IS 'A' 'B' N'C'.
    SYMBOLIC CONSTANT C1 IS 10 C2 1.5 C3 'abc' 42 IS 7 + .
SPECIAL-NAMES.
    SYMBOLIC CONSTANT C4 IS + .
SPECIAL-NAMES.
    SYMBOLIC CONSTANT C5 IS 1 CLASS CL1 IS 'A'.
SPECIAL-NAMES.
    SYMBOLIC CONSTANT .
SPECIAL-NAMES.
    SWITCH 0 IS SW0 ON STATUS IS ON0 OFF STATUS IS OFF0
    SWITCH A IS SWA
    SWITCH LONGNAME IS SWL
    SWITCH 'lit'
    SWITCH IS SW1 ON STATUS IS .
SPECIAL-NAMES.
    SWITCH IS SW2 OFF STATUS IS .
",
        SourceFormat::Free,
        &gnu,
    )?;

    let mut sw_res = gnu;
    sw_res
        .explicit_reserved_words
        .insert(String::from("SWITCH LONGNAME"));
    run_src(
        "PROGRAM-ID. SN2.\nENVIRONMENT DIVISION.\nSPECIAL-NAMES. SWITCH LONGNAME IS SWL.\n",
        SourceFormat::Free,
        &sw_res,
    )?;
    let acu = DialectConfig::for_dialect(Dialect::Acu);
    run_src(
        "PROGRAM-ID. SN3.\nENVIRONMENT DIVISION.\nSPECIAL-NAMES. SWITCH LONGNAME IS SWL.\n",
        SourceFormat::Free,
        &acu,
    )?;

    let mf = DialectConfig::for_dialect(Dialect::MicroFocus);
    run_src(
        "PROGRAM-ID. MF1.\nENVIRONMENT DIVISION.\nSPECIAL-NAMES. SYMBOLIC CONSTANT M1 's1' M2 's2'.\n",
        SourceFormat::Free,
        &mf,
    )?;
    run_src(
        "PROGRAM-ID. MF2.\nENVIRONMENT DIVISION.\nSPECIAL-NAMES. SYMBOLIC CONSTANT M3 10.\n",
        SourceFormat::Free,
        &mf,
    )?;
    let mut mf_rel = mf;
    mf_rel.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    run_src(
        "PROGRAM-ID. MF3.\nENVIRONMENT DIVISION.\nSPECIAL-NAMES. SYMBOLIC CONSTANT MR1 10.\n",
        SourceFormat::Free,
        &mf_rel,
    )?;

    for d in [
        Dialect::Cobol85,
        Dialect::Cobol2002,
        Dialect::Cobol2014,
        Dialect::Cobol2023,
    ] {
        let cfg = DialectConfig::for_dialect(d);
        run_src(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. ISO1.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nSPECIAL-NAMES. SYMBOLIC CONSTANT S1 1.\n",
            SourceFormat::Free,
            &cfg,
        )?;
    }
    let mut c85_ok = DialectConfig::for_dialect(Dialect::Cobol85);
    c85_ok.feature_rules.insert(
        coblang_diag::FeatureRuleKey::SymbolicConstant,
        FeatureDisposition::Ok,
    );
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. ISO2.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nSPECIAL-NAMES. SYMBOLIC CONSTANT S1 1.\n",
        SourceFormat::Free,
        &c85_ok,
    )?;
    Ok(())
}

/// Covers `FILE-CONTROL` / `SELECT` / `ASSIGN` clauses and feature rules in `ident_env.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn cover_select_and_assign_branches() -> Result<()> {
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

    run_src(
        "       IDENTIFICATION DIVISION.
       PROGRAM-ID. SEL1.
       ENVIRONMENT DIVISION.
       INPUT-OUTPUT SECTION.
       FILE-CONTROL.
           SELECT F0 ASSIGN TO V0.
       $SET ASSIGN \"EXTERNAL\"
           SELECT F1 ASSIGN TO V1.
           SELECT ASSIGN 'f1'.
           SELECT ASSIGN F2.
           SELECT INPUT F3.
           SELECT F4 ASSIGN 'f' ACCESS MODE IS BADMODE ORGANIZATION SEQUENTIAL.
           SELECT F5 ASSIGN 'f' ACCESS MODE IS ORGANIZATION SEQUENTIAL.
           SELECT F6 ASSIGN 'f' ACCESS MODE IS .
           SELECT F7 ASSIGN 'f' RECORD DELIMITER IS .
           SELECT F8 ASSIGN 'f' PASSWORD IS 'pw' FILE-LIMIT IS 1 THRU 10 TRACK-AREA IS 100 TRACK-LIMIT IS 10 ACTUAL KEY IS K1 ORGANIZATION SEQUENTIAL.
           SELECT F9 ASSIGN 'f' PASSWORD IS .
           SELECT F10 ASSIGN 'f' FILE-LIMITS ARE 1 .
           SELECT F11 ASSIGN 'f' TRACK-AREA IS 100 .
           SELECT F12 ASSIGN 'f' TRACK-LIMIT IS 10 .
           SELECT F13 ASSIGN 'f' ORGANIZATION INDEXED RECORD KEY IS K1 NO DUPLICATES DUPLICATES PASSWORD IS 'p1' PASSWORD IS .
           SELECT F14 ASSIGN 'f' COLLATING SEQUENCE FOR NATIONAL IS N1 COLLATING SEQUENCE FOR ALPHANUMERIC IS A1 COLLATING SEQUENCE FOR K1 IS A1 COLLATING SEQUENCE FOR K2 IS .
           SELECT F15 ASSIGN 'f' COLLATING SEQUENCE FOR .
           SELECT F16 ASSIGN 'f' LOCK MODE IS MANUAL MASS-UPDATE BULK-ADDITION WITH LOCK ON RECORD RECORD KEY IS K1.
           SELECT F17 ASSIGN 'f' LOCK MANUAL RECORD DELIMITER IS S1.
           SELECT F18 ASSIGN 'f' LOCK MANUAL RECORD SEQUENTIAL.
           SELECT F19 ASSIGN TO USING U1 VARYING U2 DISK USING U3 DISK FROM U4 EXTERNAL D1.
           SELECT F20 ASSIGN TO DISK FROM .
           SELECT F21 ASSIGN 'f' ORGANIZATION INDEXED RECORD KEY IS K1 ALTERNATE RECORD KEY IS AK1 WITH NO DUPLICATES WITH OTHER NO DUPLICATES PASSWORD IS 'pw' PASSWORD IS .
",
        SourceFormat::Fixed,
        &cfg,
    )?;
    Ok(())
}

/// Covers `DATA DIVISION`, `FD`, `TYPEDEF`, `LIKE`, `USAGE`, and `CONSTANT` dialect branches in `data.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn cover_data_fd_typedef_like_and_usage_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    run_src(
        "       IDENTIFICATION DIVISION.
       PROGRAM-ID. DT1.
       ENVIRONMENT DIVISION.
       CONFIGURATION SECTION.
       REPOSITORY.
           FUNCTION MYUDF.
       DATA DIVISION.
       FILE SECTION.
       FD EXTERNAL.
       FD INPUT.
       FD F1 VALUE OF ID1 IS 'lit' ID2 IS MYVAR ID3 IS SPACE ID4 IS .
       FD F2 VALUE OF 123.
       FD F3 VALUE OF ID1 IS 'a'.
       FD F4 RECORDING MODE IS F RECORD CONTAINS 10 RECORD CONTAINS 10 CODE-SET IS ASCII FOR REC1 REC2 EXTERNAL.
       FD F5 RECORDING MODE IS .
       FD F6 CODE-SET IS ASCII FOR 123.
       FD F7 CODE-SET IS ASCII FOR REC1.
       WORKING-STORAGE SECTION.
       01 C0 COMP-1.
       $SET COMP-1(BINARY)
       01 C1 COMP-1.
       $SET COMP1 = \"FLOAT\"
       01 C2 COMP-1.
       01 MYUDF PIC X.
       01 K-FROM CONSTANT FROM C1.
       01 V-DEP PIC X(10) DEPENDING ON C1.
       01 FILLER IS TYPEDEF PIC X.
       01 T1 PIC X(4) IS TYPEDEF.
       01 T2 TYPE T1 IS TYPEDEF.
       01 T3 IS TYPEDEF TYPE T1.
       01 I1 T1.
       01 L1 LIKE T1.
       01 L2 LIKE T1 (+4).
       01 L3 LIKE T1 (-2).
       01 L4 LIKE T1 (4).
       01 L5 LIKE T1 (99999999999999999999).
       01 L6 LIKE T1 (X).
       01 PP1 USAGE PROCEDURE-POINTER.
       01 P6 PIC 9(4) COMP-3 WITH NO SIGN.
       01 PT1 USAGE POINTER TO C1.
       01 PT2 USAGE POINTER T1.
       01 PP2 USAGE PROGRAM-POINTER TO PROG1.
       01 PP3 USAGE PROGRAM-POINTER PROG1.
       01 PP4 USAGE PROGRAM-POINTER VALUE NULL.
       01 FP1 USAGE FUNCTION-POINTER TO FUNCTION FN1.
       01 FP2 USAGE FUNCTION-POINTER FUNCTION FN1.
       SCREEN SECTION.
       01 S1.
          05 USAGE BOGUS PIC X.
       MY-BOGUS SECTION.
",
        SourceFormat::Fixed,
        &gnu,
    )?;

    run_src(
        "PROGRAM-ID. DT2.\nDATA DIVISION.\nMY-BOGUS SECTION.\n",
        SourceFormat::Free,
        &gnu,
    )?;
    run_src(
        "PROGRAM-ID. DT3.\nDATA DIVISION.\n<\n",
        SourceFormat::Free,
        &gnu,
    )?;

    let mut rel_gnu = gnu.clone();
    rel_gnu.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    run_src(
        "PROGRAM-ID. DT4.\nDATA DIVISION.\nFILE SECTION.\nFD F1 RECORD CONTAINS 10 RECORD CONTAINS 10.\n",
        SourceFormat::Free,
        &rel_gnu,
    )?;

    let acu = DialectConfig::for_dialect(Dialect::Acu);
    run_src(
        "PROGRAM-ID. DT5.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 ENCRYPTION PIC X.\n",
        SourceFormat::Free,
        &acu,
    )?;

    cover_data_dialect_and_token_edges(&gnu)?;
    Ok(())
}

/// Covers `SKIP1` inside `DataEntry` and `CONSTANT` under `Gnu`, `Ibm`, and `MicroFocus` in `data.rs`.
///
/// # Arguments
///
/// * `gnu` - Base `GnuCOBOL` [`DialectConfig`].
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
fn cover_data_dialect_and_token_edges(gnu: &DialectConfig) -> Result<()> {
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let kw_prog_id = interner.intern("PROGRAM-ID")?;
    let prog_one = interner.intern("P1")?;
    let s_data = interner.intern("DATA")?;
    let s_div = interner.intern("DIVISION")?;
    let s_ws = interner.intern("WORKING-STORAGE")?;
    let s_sec = interner.intern("SECTION")?;
    let lvl_zero_one = interner.intern("01")?;
    let s_x = interner.intern("X")?;
    let s_skip = interner.intern("SKIP1")?;
    let kw_picture = interner.intern("PIC")?;
    let dot = Token {
        kind: TokenKind::Period,
        span: eof_sp,
    };
    let toks = [
        mk_word(kw_prog_id, eof_sp),
        dot.clone(),
        mk_word(prog_one, eof_sp),
        dot.clone(),
        mk_word(s_data, eof_sp),
        mk_word(s_div, eof_sp),
        dot.clone(),
        mk_word(s_ws, eof_sp),
        mk_word(s_sec, eof_sp),
        dot.clone(),
        Token {
            kind: TokenKind::IntegerLit(lvl_zero_one),
            span: eof_sp,
        },
        mk_word(s_x, eof_sp),
        mk_word(s_skip, eof_sp),
        mk_word(kw_picture, eof_sp),
        Token {
            kind: TokenKind::PictureString(s_x),
            span: eof_sp,
        },
        dot,
    ];
    let _ignored = parse_tokens(&toks, eof_sp, gnu, &mut interner, &mut sink)?;

    let mut unres_const = gnu.clone();
    unres_const
        .explicit_not_reserved_words
        .insert(String::from("CONSTANT"));
    run_src(
        "PROGRAM-ID. UC1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X1 CONSTANT.
01 X2 PIC X CONSTANT.
01 X3 COMP CONSTANT.
01 X4 CONSTANT
PROCEDURE DIVISION.
",
        SourceFormat::Free,
        &unres_const,
    )?;

    cover_data_ibm_mf_and_cobol85_edges()
}

/// Covers `Ibm` `CONSTANT`, `MicroFocus` `CONSTANT AS`, and `Cobol85` `USAGE` diagnostics in `data.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
fn cover_data_ibm_mf_and_cobol85_edges() -> Result<()> {
    let mut ibm_const = DialectConfig::for_dialect(Dialect::Ibm);
    ibm_const.reserved_words.insert(String::from("CONSTANT"));
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. IC1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X CONSTANT AS 1.\n",
        SourceFormat::Free,
        &ibm_const,
    )?;

    let mf = DialectConfig::for_dialect(Dialect::MicroFocus);
    for mf_src in [
        "PROGRAM-ID. MFC1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n78 K78 VALUE 5.\n01 C1 CONSTANT AS (1 + 2) + K78.\n01 C2 CONSTANT AS BAD1 BAD2.\n01 C3 CONSTANT AS (BAD1.\nPROCEDURE DIVISION.\n",
        "PROGRAM-ID. MFC2.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 C4 CONSTANT AS (BAD1.",
        "PROGRAM-ID. MFC3.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 C5 CONSTANT AS 1\nPROCEDURE DIVISION.\n",
    ] {
        run_src(mf_src, SourceFormat::Free, &mf)?;
    }
    let mut mf_rel = mf;
    mf_rel.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    run_src(
        "PROGRAM-ID. MFC4.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 C6 CONSTANT AS 1.\n",
        SourceFormat::Free,
        &mf_rel,
    )?;

    let mut c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    c85.format_variant = SourceFormatVariant::Default;
    run_src(
        "IDENTIFICATION DIVISION.
PROGRAM-ID. C85D1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 A1 PIC X
01 A2 PIC X
01 T1 USAGE MYTYPE.
01 H1 USAGE HANDLE PIC X.
01 H2 USAGE HANDLE
PROCEDURE DIVISION.
",
        SourceFormat::Free,
        &c85,
    )?;

    let mut c85_rel = c85.clone();
    c85_rel.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. C85D2.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 U2 USAGE FLOAT.\n",
        SourceFormat::Free,
        &c85_rel,
    )?;
    c85.reserved_words.insert(String::from("FLOAT"));
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. C85D3.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 U3 USAGE FLOAT.\n",
        SourceFormat::Free,
        &c85,
    )?;
    Ok(())
}

/// Covers `parse_const_expr_value_clause`, `eval_const_int_slice`, and `parse_word_value_atom` in `data.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn cover_data_const_expr_and_value_atom_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    run_src(
        "PROGRAM-ID. DCE1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 A1 PIC X(4).
78 K-L2R VALUE 2 + 3 * 4 - 1 / 2.
78 K-L2R-STOP VALUE 2 + NEXT.
01 K-STD CONSTANT AS 10 - 2 * 3 + 8 / 2.
01 K-STD-STOP CONSTANT AS 2 * 3 NEXT.
01 K-UNARY CONSTANT AS (+5) + (-3).
01 K-IN-PAREN CONSTANT AS (1 + 2 NEXT).
01 K-RPAREN CONSTANT AS ) 1.
01 K-UNCLOSED CONSTANT AS (1 + 2.
01 K-UNCLOSED-ERR CONSTANT AS ( * * 1.
01 K-CONCAT CONSTANT AS 'A' & 'B'.
01 K-TIGHT-INT CONSTANT AS 5+2-1.
01 K-TWO-INTS CONSTANT AS 5 2.
01 K-DEC1 CONSTANT AS .5.
01 K-DEC2 CONSTANT AS -1.5.
01 K-DEC3 CONSTANT AS +1.5.
01 K-DEC4 CONSTANT AS 2+1.5-1.5.
01 K-DEC5 CONSTANT AS 2 1.5.
01 K-FLT CONSTANT AS 1.5E2.
01 K-ALL CONSTANT AS ALL 'X'.
01 K-NEXT CONSTANT AS NEXT.
01 K-START1 CONSTANT AS START OF A1.
01 K-START2 CONSTANT AS START OF .
01 K-START3 CONSTANT AS START.
01 K-LEN1 CONSTANT AS LENGTH 'ABCD'.
01 K-LEN2 CONSTANT AS LENGTH N'AB'.
01 K-LEN3 CONSTANT AS BYTE-LENGTH OF N'AB'.
01 K-LEN4 CONSTANT AS LENGTH 5.
01 K-FIG CONSTANT AS ZERO.
01 K-BOUND2 CONSTANT AS 1 PIC 9.
01 K-BOUND3 CONSTANT AS 1, .
01 K-COLON CONSTANT AS 1 : 2.
01 K-HEX1 CONSTANT AS X'0102' + 1.
01 K-HEX2 CONSTANT AS X'' + 1.
01 K-HEX3 CONSTANT AS X'010203040506070809' + 1.
01 V-LEN1 PIC 99 VALUE LENGTH OF A1.
01 V-LEN2 PIC 99 VALUE LENGTH 'ABCD'.
01 V-LEN3 PIC 99 VALUE LENGTH N'AB'.
01 V-LEN4 PIC 99 VALUE BYTE-LENGTH OF N'AB'.
01 K-BOUND1 CONSTANT AS 1
PROCEDURE DIVISION.
",
        SourceFormat::Free,
        &gnu,
    )?;
    run_src(
        "PROGRAM-ID. DCE2.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 K-BOUND4 CONSTANT AS 1,
PROCEDURE DIVISION.
",
        SourceFormat::Free,
        &gnu,
    )?;
    Ok(())
}
