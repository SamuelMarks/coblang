//! Zero-gap branch coverage suite closing targeted parser and lexer branches across `coblang-syntax`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, Dialect, ExpansionId, FileId, Result, SourceFormat, SourceSpan,
};
use coblang_diag::{
    DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy,
    dialect_conf::{CliIntrinsicImportMode, SourceFormatVariant},
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, MarginZone, PpToken, PpTokenKind, PreprocessConfig,
    SpacingHint, preprocess_source_file,
};
use coblang_syntax::lexer::lex_tokens;
use coblang_syntax::{parse_preprocessed_unit, parser::parse_tokens};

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
fn run_one(src: &str, fmt: SourceFormat, dialect: &DialectConfig) -> Result<()> {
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
    let unit = preprocess_source_file("zg.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let mut interner = SymbolInterner::new();
    let _ignored = parse_preprocessed_unit(&unit, dialect, &mut interner, &mut sink)?;
    Ok(())
}

/// Closes `lexer.rs`, `word_directives.rs`, `stmt_diag.rs`, and `parser/mod.rs` zero-gap branches.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_lexer_directives_and_mod_zero_gap() -> Result<()> {
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let acu = DialectConfig::for_dialect(Dialect::Acu);

    let w35 = "M".repeat(35);
    run_one(
        &format!(
            "PROGRAM-ID. A35.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 {w35} PIC X.
"
        ),
        SourceFormat::Free,
        &acu,
    )?;

    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 256);
    let mk_pp = |kind: PpTokenKind, text: &str, spacing: SpacingHint| PpToken {
        kind,
        text: String::from(text),
        span: eof_sp,
        zone: MarginZone::AreaB,
        spacing,
    };
    let _ignored = lex_tokens(
        &[
            mk_pp(PpTokenKind::Word, "+@OPTIONS1", SpacingHint::Space),
            mk_pp(PpTokenKind::Word, "DECIMAL-POINT", SpacingHint::Newline),
            mk_pp(PpTokenKind::Word, "COMMA", SpacingHint::Space),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Space),
            mk_pp(PpTokenKind::Word, "-5", SpacingHint::Tight),
        ],
        eof_sp,
        &gnu,
        &mut interner,
        &mut sink,
    )?;

    run_one(
        "      $SET ADDSYN 'STOP' = 'MYSTOP' ADDRSV 'MYSTOP' ADDRSV 'STOP'
      >>COBOL-WORDS EQUATE 'STOP' WITH 'MYSTOP2'
      $SET ADDRSV 'MYSTOP2'
       IDENTIFICATION DIVISION.
       PROGRAM-ID. WDG.
",
        SourceFormat::Fixed,
        &gnu,
    )?;
    run_one(
        "PROGRAM-ID. SDG1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X.
PROCEDURE DIVISION STDCALL.
EXAMINE X TALLYING ALL X(1 + 2",
        SourceFormat::Free,
        &gnu,
    )?;
    for m in [
        "IDENTIFICATION DIVISION.
IDENTIFICATION FOO.
PROGRAM-ID. PM1.
",
        "IDENTIFICATION DIVISION.
IDENTIFICATION DIVISION.
IDENTIFICATION FOO.
PROGRAM-ID. PM2.
",
        "BEGIN.
PROCEDURE FOO.
",
        "IDENTIFICATION DIVISION.
FUNCTION-ID. FN1.
DATA DIVISION.
LINKAGE SECTION.
01 R PIC 9.
PROCEDURE DIVISION RETURNING R.
GOBACK.
FUNCTION-ID. FN2.
DATA DIVISION.
LINKAGE SECTION.
01 R2 PIC 9.
PROCEDURE DIVISION RETURNING R2.
GOBACK.
END FUNCTION FN2.
END FUNCTION FN1.
",
    ] {
        run_one(m, SourceFormat::Free, &gnu)?;
    }
    Ok(())
}

/// Closes `ident_env.rs` and `expr_cond.rs` zero-gap branches.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_ident_and_expr_zero_gap() -> Result<()> {
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut intr_cfg = gnu.clone();
    intr_cfg.cli_intrinsics_mode = CliIntrinsicImportMode::Listed;
    intr_cfg.bare_intrinsics_set.insert(String::from("SIN"));
    intr_cfg
        .bare_intrinsics_set
        .insert(String::from("NOT-KNOWN-INTR"));
    run_one(
        r"IDENTIFICATION DIVISION.
CLASS-ID. CUG1 USING T1 IS FINAL.
END CLASS CUG1.
IDENTIFICATION DIVISION.
INTERFACE-ID. IUG1 USING U1 INHERITS IB1.
END INTERFACE IUG1.
IDENTIFICATION DIVISION.
PROGRAM-ID. EIG1.
OPTIONS. ENTRY-CONVENTION COBOL.
ENVIRONMENT DIVISION.
INPUT-OUTPUT FOO.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    ALPHABET A1 IS 'A' SYMBOLIC IS
    LOCALE L1 .
SPECIAL-NAMES.
    CALL-CONVENTION 0 IS .
REPOSITORY.
    CLASS RC1 EXPANDS RB1 USING T1 + .
INPUT-OUTPUT SECTION.
I-O-CONTROL.
    MULTIPLE FILE TAPE CONTAINS F1 POSITION 1 + .
DATA DIVISION.
WORKING-STORAGE SECTION.
01 Y PIC 99.
01 S PIC X(4).
PROCEDURE DIVISION.
    MOVE SIN TO Y.
    MOVE NOT-KNOWN-INTR TO Y.
    MOVE FUNCTION TRIM('ab')(1:1) TO S.
    MOVE FUNCTION TRIM('ab') TO S.
",
        SourceFormat::Free,
        &intr_cfg,
    )?;

    for s in [
        "PROGRAM-ID. . .",
        "PROGRAM-ID. EEOF1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 S PIC X.
PROCEDURE DIVISION.
MOVE 'A' &",
        "PROGRAM-ID. EEOF2.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC 9.
PROCEDURE DIVISION.
IF (X = 1 OR) CONTINUE END-IF.
IF X = 1 OR .
IF X = 1 OR",
    ] {
        run_one(s, SourceFormat::Free, &gnu)?;
    }

    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
    let p_sym = interner.intern("PROGRAM-ID")?;
    let two_dots = [
        coblang_syntax::Token {
            kind: coblang_syntax::TokenKind::Word {
                sym: p_sym,
                area: MarginZone::AreaB,
                role: coblang_syntax::WordRole::ReservedKeyword,
            },
            span: eof_sp,
        },
        coblang_syntax::Token {
            kind: coblang_syntax::TokenKind::Period,
            span: eof_sp,
        },
        coblang_syntax::Token {
            kind: coblang_syntax::TokenKind::Period,
            span: eof_sp,
        },
    ];
    let _ignored = parse_tokens(&two_dots, eof_sp, &gnu, &mut interner, &mut sink)?;
    Ok(())
}

/// Closes `data.rs` and `stmt.rs` zero-gap branches.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_data_and_stmt_zero_gap() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut c85_fmt = gnu.clone();
    c85_fmt.format_variant = SourceFormatVariant::Cobol85;

    for d_src in [
        "PROGRAM-ID. DS1.
DATA DIVISION.
FILE SECTION 01 R PIC X.
LOCAL-STORAGE SECTION 01 L PIC X.
LINKAGE SECTION 01 K PIC X.
REPORT SECTION 01 G.
COMMUNICATION SECTION 01 C.
",
        "PROGRAM-ID. DS3.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K-NOVAL.
78 K-HUGE VALUE 99999999999999.
01 K-C CONSTANT.
01 B1 PIC X.
01 R1 REDEFINES B1 05 .
",
    ] {
        run_one(d_src, SourceFormat::Free, &gnu)?;
    }
    run_one(
        "       PROGRAM-ID. DS2.
       DATA DIVISION.
       WORKING-STORAGE SECTION.
       01 A1 PIC X
       01 A2 PIC X
       LOCAL-STORAGE SECTION.
       01 L1 PIC X.
",
        SourceFormat::Fixed,
        &c85_fmt,
    )?;

    let acu = DialectConfig::for_dialect(Dialect::Acu);
    run_one(
        "PROGRAM-ID. DH1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 H1 USAGE HANDLE.
01 H2 USAGE HANDLE OF .
01 H3 PIC X(2) COMP-X.
01 K1 CONSTANT AS LENGTH OF H3.
",
        SourceFormat::Free,
        &acu,
    )?;

    run_one(
        r"IDENTIFICATION DIVISION.
PROGRAM-ID. SZG1.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO 'f1'.
DATA DIVISION.
FILE SECTION.
FD F1.
01 F1-R PIC X(8).
WORKING-STORAGE SECTION.
01 X PIC X(8).
01 Y PIC X(8).
01 N PIC 99.
01 P USAGE POINTER.
PROCEDURE DIVISION.
P1.
    ALLOCATE 16 RETURNING P.
    CALL 'c1' USING X WITH C LINKAGE.
    CLOSE F1 WITH NO.
    OPEN INPUT F1 SHARING WITH .
    READ F1 RETRY FOR 2 SECONDS WAIT.
    EVALUATE N WHEN 1 ELSE . END-EVALUATE.
    EVALUATE N = 1 WHEN 1 MOVE 1 TO N END-EVALUATE.
    RECEIVE X INTO Y NO OTHER.
    RECEIVE X INTO Y WITH OTHER.
    RECEIVE X MESSAGE INTO Y NO DATA MOVE 1 TO N WITH DATA MOVE 2 TO N END-RECEIVE.
    XML PARSE X RETURNING Y PROCEDURE P1 END-XML.
    XML GENERATE X FROM Y SUPPRESS EVERY ELEMENT WHEN ZERO END-XML.
    JSON GENERATE X FROM Y CONVERTING X TO NOTBOOL CONVERTING .
",
        SourceFormat::Free,
        &gnu,
    )?;
    Ok(())
}

/// Closes `report_screen.rs` zero-gap branches.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_report_screen_zero_gap() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    run_one(
        r"IDENTIFICATION DIVISION.
PROGRAM-ID. RSZG1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X(8).
01 Y PIC X(8).
01 N PIC 99.
REPORT SECTION.
RD R1 PAGE 60 LINES HEADING 1 LINES FIRST DETAIL 2 LINE LIMIT 80.
RD R2 PAGE 60 LINES 80 HEADING 1.
RD R3 PAGE 60 LINES X HEADING 1.
RD R4 COL LIMIT 80 PAGE 90 COLUMNS.
RD R5 COL LIMIT 80 PAGE 60 LINES 90 COLUMNS.
RD R6 COL LIMIT 80 PAGE X COLUMNS.
RD R7 PAGE 60 LINES HEADING 1 LINE LIMITS 80.
01 G1 TYPE RH.
01 G2 TYPE PH.
01 G3 TYPE CH X.
01 G4 TYPE CF X.
01 G5 TYPE PF.
01 G6 TYPE RF.
01 G7 TYPE 123.
   05 F1 OCCURS 2 VARYING .
   05 F2 OCCURS 2 VARYING V1 PIC X SOURCE X.
SCREEN SECTION.
01 S1.
   05 BLANK SCREEN ERASE BEEP HIGHLIGHT PIC X USING X.
PROCEDURE DIVISION.
    DISPLAY X UPON CRT EXCEPTION CONTINUE NOT EXCEPTION CONTINUE END-DISPLAY.
    DISPLAY X EXCEPTION CONTINUE NOT EXCEPTION CONTINUE END-DISPLAY.
    DISPLAY HIGHLIGHT EXCEPTION CONTINUE END-DISPLAY.
    ACCEPT X ESCAPE CONTINUE NOT ESCAPE CONTINUE END-ACCEPT.
    STOP RUN.
",
        SourceFormat::Free,
        &gnu,
    )?;
    Ok(())
}
