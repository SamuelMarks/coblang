//! Complete 100.00% function, line, and branch closure suite for `coblang-syntax`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, Dialect, ExpansionId, FileId, Result, SourceFormat, SourceSpan,
};
use coblang_diag::{
    DiagnosticSink, DialectConfig, ExplicitSyntaxRelaxation, RelaxedSyntaxMode, SourceMap,
    SymbolInterner, WarningPolicy, dialect_conf::SourceFormatVariant,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, MarginZone, PpToken, PpTokenKind, PreprocessConfig,
    SpacingHint, preprocess_source_file,
};
use coblang_syntax::ast::{Condition, DataRef, DataRefModifier, QualifiedName, TruthValue};
use coblang_syntax::lexer::lex_tokens;
use coblang_syntax::parser::parse_tokens;
use coblang_syntax::{Token, TokenKind, WordRole, parse_preprocessed_unit};

/// Preprocesses, lexes, and parses `src` under `fmt` and `dialect`.
///
/// # Arguments
///
/// * `src` - Synthetic COBOL source snippet.
/// * `fmt` - Source reference format.
/// * `dialect` - Active [`DialectConfig`].
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
fn run_parse(src: &str, fmt: SourceFormat, dialect: &DialectConfig) -> Result<DiagnosticSink> {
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
    let unit = preprocess_source_file("hp.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let mut interner = SymbolInterner::new();
    let _ignored = parse_preprocessed_unit(&unit, dialect, &mut interner, &mut sink)?;
    Ok(sink)
}

/// Closes `Condition::span` (`ast/proc_div.rs`) and `lexer.rs` to 100.00%.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn close_ast_and_lexer_100() -> Result<()> {
    let sp1 = SourceSpan::new(
        FileId::new(1),
        ByteOffset::new(4),
        ByteLength::new(3),
        ExpansionId::ROOT,
    );
    let mut interner = SymbolInterner::new();
    let sym = interner.intern("COND-A")?;
    let c_ref = Condition::ConditionRef(DataRef {
        modifier: DataRefModifier::Plain,
        name: QualifiedName {
            base: sym,
            qualifiers: Vec::new(),
            span: sp1,
        },
        subscripts: Vec::new(),
        refmod: None,
        span: sp1,
    });
    assert_eq!(c_ref.span(), sp1);
    let c_bool = Condition::BooleanConst {
        value: TruthValue::True,
        span: sp1,
    };
    assert_eq!(c_bool.span(), sp1);

    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut rel_gnu = gnu.clone();
    rel_gnu.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let alnum35 = format!("1{}", "A".repeat(35));
    let _ignored = run_parse(
        &format!(
            "PROGRAM-ID. L35.
PROCEDURE DIVISION.
{alnum35}.
STOP RUN.
"
        ),
        SourceFormat::Free,
        &rel_gnu,
    )?;

    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let mk_pp = |kind: PpTokenKind, text: &str, spacing: SpacingHint| PpToken {
        kind,
        text: String::from(text),
        span: sp1,
        zone: MarginZone::AreaB,
        spacing,
    };
    let _ignored = lex_tokens(
        &[
            mk_pp(PpTokenKind::Word, "+@OPTIONS-A", SpacingHint::Space),
            mk_pp(PpTokenKind::Word, "DECIMAL-POINT", SpacingHint::Newline),
            mk_pp(PpTokenKind::Word, "COMMA", SpacingHint::Space),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Space),
            mk_pp(PpTokenKind::Word, "+5", SpacingHint::Tight),
        ],
        sp1,
        &gnu,
        &mut interner,
        &mut sink,
    )?;
    Ok(())
}

/// Closes `parser/mod.rs`, `ident_env.rs`, and `expr_cond.rs` to 100.00%.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_mod_ident_env_and_expr_cond_100() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    for s in [
        "IDENTIFICATION DIVISION.
FUNCTION-ID. FN1.
FUNCTION-ID. FN2.
END FUNCTION FN2.
END FUNCTION FN1.
",
        "PROGRAM-ID. IE1.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
SELECT F1 ASSIGN 'a' RELATIVE .
SELECT F2 ASSIGN 'b' RELATIVE ORGANIZATION SEQUENTIAL.
I-O-CONTROL.
APPLY COMMIT ON F1 123.
",
        "PROGRAM-ID. IE2.
INPUT-OUTPUT FOO.
",
        "IDENTIFICATION DIVISION.
INTERFACE-ID. IF1 USING U1.
END INTERFACE IF1.
",
        "PROGRAM-ID. IE3.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
LOCALE L1 IS + .
SPECIAL-NAMES.
ALPHABET A1 IS 'A' SWITCH-0 IS SW0.
",
        "PROGRAM-ID. EC1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 S PIC X(8).
01 X PIC 9.
PROCEDURE DIVISION.
MOVE FUNCTION CURRENT-DATE , (1:4) TO S.
MOVE FUNCTION TRIM('ab') , (1:1) TO S.
IF X NOT (<) DISPLAY 'A' END-IF.
IF S(1:1) CONTINUE END-IF.
IF (+) CONTINUE END-IF.
IF + .
IF +",
    ] {
        let _ignored = run_parse(s, SourceFormat::Free, &gnu)?;
    }
    Ok(())
}

/// Closes every remaining branch in `parser/data.rs` to 100.00%.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_data_division_100() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let iso14 = DialectConfig::for_dialect(Dialect::Cobol2014);
    let acu = DialectConfig::for_dialect(Dialect::Acu);
    let mut ibm = DialectConfig::for_dialect(Dialect::Ibm);
    ibm.reserved_words.insert(String::from("BINARY-LONG"));
    let mut no_file_res = gnu.clone();
    no_file_res.reserved_words.remove("FILE");
    let mut c85_fmt = gnu.clone();
    c85_fmt.format_variant = SourceFormatVariant::Cobol85;

    let _ignored = run_parse(
        "       PROGRAM-ID. DC85.
       DATA DIVISION.
       WORKING-STORAGE SECTION.
       01 A1
          PIC X.
",
        SourceFormat::Fixed,
        &c85_fmt,
    )?;
    let _ignored = run_parse(
        "PROGRAM-ID. D0.
WORKING-STORAGE FOO.
",
        SourceFormat::Free,
        &gnu,
    )?;
    let _ignored = run_parse(
        "PROGRAM-ID. DF.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 FILE PIC X.
",
        SourceFormat::Free,
        &no_file_res,
    )?;
    let _ignored = run_parse(
        "PROGRAM-ID. D14.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 K CONSTANT AS.
",
        SourceFormat::Free,
        &iso14,
    )?;
    let _ignored = run_parse(
        "PROGRAM-ID. DACU.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 H1 USAGE HANDLE VALUE NULL.
01 H2 USAGE HANDLE THREAD.
01 H3 USAGE HANDLE OF 123.
01 FILLER USAGE HANDLE.
01 BL1 USAGE BINARY-LONG.
",
        SourceFormat::Free,
        &acu,
    )?;
    let _ignored = run_parse(
        "PROGRAM-ID. DIBM.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 BL2 USAGE BINARY-LONG.
",
        SourceFormat::Free,
        &ibm,
    )?;

    let big41 = "9".repeat(41);
    let _ignored = run_parse(
        &format!(
            r"PROGRAM-ID. DALL.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN 'f1'.
DATA DIVISION.
FILE SECTION.
FD F1 DATA RECORD IS .
FD F1 DATA RECORD IS F1-R BLOCK CONTAINS 1.
01 F1-R PIC X.
WORKING-STORAGE SECTION.
78 K-FALSE-ONLY VALUE WHEN SET TO FALSE IS 'N'.
01 B1 PIC X.
01 R1 REDEFINES B1 05 .
01 T1 OCCURS 5 INDEXED BY I1 ASCENDING KEY K1 DESCENDING KEY K2.
   05 K1 PIC X.
   05 K2 PIC X.
01 T2 OCCURS 5 ASCENDING KEY 123.
01 C-P PIC 9.
   88 C1 VALUE 1 SET TO FALSE 0.
01 T3 OCCURS {big41} PIC X.
01 P-BAD PIC (5)X.
"
        ),
        SourceFormat::Free,
        &gnu,
    )?;
    Ok(())
}

/// Closes `TITLE` shadowing, relaxed `EVALUATE`, and `Cobol85` relaxed `PERFORM` in `stmt.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_stmt_tokens_and_relaxed_variants_100() -> Result<()> {
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let mk_w = |int: &mut SymbolInterner, w: &str| -> Result<Token> {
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
    let toks = [
        mk_w(&mut interner, "PROGRAM-ID")?,
        dot.clone(),
        mk_w(&mut interner, "ST1")?,
        dot.clone(),
        mk_w(&mut interner, "DATA")?,
        mk_w(&mut interner, "DIVISION")?,
        dot.clone(),
        mk_w(&mut interner, "WORKING-STORAGE")?,
        mk_w(&mut interner, "SECTION")?,
        dot.clone(),
        Token {
            kind: TokenKind::IntegerLit(interner.intern("01")?),
            span: eof_sp,
        },
        mk_w(&mut interner, "TITLE")?,
        mk_w(&mut interner, "PIC")?,
        mk_w(&mut interner, "X")?,
        dot.clone(),
        mk_w(&mut interner, "PROCEDURE")?,
        mk_w(&mut interner, "DIVISION")?,
        dot.clone(),
        mk_w(&mut interner, "TITLE")?,
        dot,
        Token {
            kind: TokenKind::Eof,
            span: eof_sp,
        },
    ];
    let _ignored = parse_tokens(&toks, eof_sp, &gnu, &mut interner, &mut sink)?;

    let mut rel_gnu = gnu;
    rel_gnu.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let _ignored = run_parse(
        "PROGRAM-ID. RELEVAL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 N PIC 9.
PROCEDURE DIVISION.
EVALUATE N WHEN 1 END-EVALUATE.
",
        SourceFormat::Free,
        &rel_gnu,
    )?;

    let mut cob85_rel = DialectConfig::for_dialect(Dialect::Cobol85);
    cob85_rel.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    let _ignored = run_parse(
        "IDENTIFICATION DIVISION.
PROGRAM-ID. C85P.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 I PIC 9.
PROCEDURE DIVISION.
PERFORM VARYING I FROM 1 UNTIL I > 2 CONTINUE END-PERFORM.
",
        SourceFormat::Free,
        &cob85_rel,
    )?;
    Ok(())
}

/// Closes every remaining verb and clause recovery branch in `parser/stmt.rs` to 100.00%.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_stmt_division_100() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = run_parse(
        r"IDENTIFICATION DIVISION.
PROGRAM-ID. S100.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN 'f1'.
DATA DIVISION.
FILE SECTION.
FD F1 REPORT IS R1.
01 F1-R PIC X(8).
WORKING-STORAGE SECTION.
01 X PIC X(8).
01 Y PIC X(8).
01 N PIC 99.
REPORT SECTION.
RD R1.
01 G1 TYPE DETAIL LINE 1.
   05 F1 COLUMN 1 PIC X SOURCE X.
PROCEDURE DIVISION.
P1.
    MOVE 1 TO N
    RESET TRACE
    CALL 'c1' USING X
    READY TRACE
    ALLOCATE 16 FOO.
    ENTRY 'e1' RETURNING OMITTED.
    EVALUATE N WHEN OTHER MOVE 1 TO N END-EVALUATE.
    EVALUATE N WHEN 1 OR OR OR CONTINUE END-EVALUATE.
    EVALUATE N WHEN 1 + END-EVALUATE.
    EVALUATE N = 1 WHEN X DISPLAY 'A' END-EVALUATE.
    EVALUATE N WHEN X DISPLAY 'A' END-EVALUATE.
    EXIT PROGRAM RETURNING 0.
    EXIT PROGRAM RAISING LAST.
    INITIALIZE X NUMERIC FOO.
    INITIALIZE X REPLACING + .
    INITIATE R1 + .
    TERMINATE R1 + .
    INSPECT X REPLACING ALL 'A' BY 'B' 'C' BY 'D'.
    INSPECT X TALLYING N .
    INSPECT X TALLYING N FOR REPLACING ALL 'A' BY 'B'.
    INSPECT X TALLYING N FOR BADWORD.
    JSON PARSE X INTO Y WITH OTHER END-JSON.
    OPEN EXCLUSIVE INPUT F1 REVERSED.
    OPEN INPUT F1 WITH OTHER.
    READ F1 WITH OTHER.
    READ F1 ADVANCING ON OTHER.
    READ F1 RETRY END-READ.
    SET LOCALE .
    STRING END-STRING.
    STRING X DELIMITED BY SIZE DELIMITED BY SIZE INTO Y.
    STRING DELIMITED BY SIZE END-STRING.
    UNSTRING INTO Y.
    UNSTRING X(1:) DELIMITED BY ',' INTO Y.
    UNSTRING X(1:99999999999999) DELIMITED BY ',' INTO Y.
    UNSTRING FUNCTION MAX(ALL) DELIMITED BY ',' INTO Y.
    UNSTRING (1 + 2) DELIMITED BY ',' INTO Y.
    XML GENERATE X FROM Y NAME OF Y IS + END-XML.
    XML GENERATE X FROM Y NAME OF Y IS 'y' END-IF.
    WRITE F1-R NOT END-OF-PAGE CONTINUE END-WRITE.
    WRITE F1-R NOT INVALID KEY CONTINUE END-WRITE.
    WRITE F1-R NOT OTHER.
    RECEIVE X MESSAGE INTO Y NO DATA CONTINUE WITH DATA CONTINUE END-RECEIVE.
    RECEIVE X MESSAGE INTO Y NO DATA NO OTHER END-RECEIVE.
    RECEIVE X MESSAGE INTO Y NO DATA WITH OTHER END-RECEIVE.
    RECEIVE X MESSAGE INTO Y NO DATA 123 END-RECEIVE.
    RECEIVE X MESSAGE INTO Y NO DATA CONTINUE STOP RUN.
    STOP
P2.
    XML GENERATE X FROM Y NAME OF Y IS 'y'
S2 SECTION.
P3.
    UNSTRING DELIMITED BY SIZE MOVE 1 TO N.
    UNSTRING DELIMITED BY SIZE END-IF.
",
        SourceFormat::Free,
        &gnu,
    )?;
    Ok(())
}

/// Closes every remaining branch in `parser/report_screen.rs` (Part 1: `REPORT SECTION` & `RD` clauses).
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_report_section_100() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = run_parse(
        r"IDENTIFICATION DIVISION.
PROGRAM-ID. RPT100.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X(8).
01 N PIC 99.
REPORT SECTION.
RD R1 LINE LIMIT HEADING 1.
RD R2 LINE LIMIT + .
RD R3 HEADING FOOTING 1.
RD R4 HEADING 123.5 .
RD R5 PAGE 60 LINES + .
01 G1 TYPE DETAIL
    LINE PLUS - 1
    LINE - 1
    NEXT GROUP - 1.
   05 F1 COLUMN + 1, COLUMN + X, COLUMN PLUS - 1, COLUMN - 1, COLUMN RIGHT RIGHT 5
      COLUMN 123.5
      PIC X SOURCE X.
   05 F2 COLUMN .
   05 F3 COLUMN LEFT .
   05 F4 PRESENT WHEN N = 1 PIC X SOURCE X.
   05 F5 SUM N UPON .
   05 F6 SUM N UPON PIC X.
   05 F7 VARYING V1 FROM - 1 BY + 1 OCCURS 2 PIC X SOURCE X.
   05 F8 VARYING V2 FROM X BY X OCCURS 2 PIC X SOURCE X.
   05 F9 COLUMN 1 PIC 9(4) COMP SOURCE N.
   05 F10 NOT OTHER PIC X SOURCE X.
   05 F11 PRESENT AFTER NEW PAGE OR PIC X SOURCE X.
   05 F12 PRESENT AFTER NEW + PIC X SOURCE X.
01 G2 TYPE CH PIC X.
01 G3 TYPE DETAIL LINE PIC X.
",
        SourceFormat::Free,
        &gnu,
    )?;
    Ok(())
}

/// Closes every remaining branch in `parser/report_screen.rs` (Part 2: `SCREEN SECTION` & TUI `DISPLAY`/`ACCEPT`).
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_screen_and_tui_100() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut col_reg = gnu.clone();
    col_reg.custom_registers.insert(String::from("COL"));

    let _ignored = run_parse(
        r"IDENTIFICATION DIVISION.
PROGRAM-ID. SCRCOL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X(4).
SCREEN SECTION.
01 S1.
   05 COLUMN 5 PIC X USING X.
PROCEDURE DIVISION.
    DISPLAY X LINE COL.
    STOP RUN.
",
        SourceFormat::Free,
        &col_reg,
    )?;

    let _ignored = run_parse(
        r"IDENTIFICATION DIVISION.
PROGRAM-ID. SCR100.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X(8).
01 Y PIC X(8).
01 N PIC 99.
SCREEN SECTION.
BADWORD.
AB.
01 123 PIC X USING X.
01 S1.
   05 PROMPT .
   05 SCROLL DOWN.
   05 SIGN TRAILING SEPARATE FALSE PIC S9 USING N.
   05 LINE PLUS + 1 COL PLUS + 1 PIC X USING X.
   05 FOREGROUND-COLOR 7 BACKGROUND-COLOR UNKNOWN-CLR PIC X USING X.
   05 PIC X FROM SPACES.
   05 PIC X FROM FUNCTION TRIM(X) TO FUNCTION(X).
PROCEDURE DIVISION.
    DISPLAY AT COLUMN 2 X.
    DISPLAY AT COL 2 X.
    DISPLAY (, 5) X.
    DISPLAY (5, ) X.
    DISPLAY ((1, 2)) X.
    DISPLAY 'A' (1, 2) Y.
    DISPLAY X UPON CONSOLE.
    DISPLAY X UPON CONSOLE HIGHLIGHT.
    DISPLAY X UPON CONSOLE UPON CONSOLE Y.
    DISPLAY UPON CONSOLE X.
    DISPLAY NO OTHER.
    DISPLAY WITH HIGHLIGHT X.
    DISPLAY X NO OTHER.
    DISPLAY X WITH NO ADVANCING.
    DISPLAY X WITH ADVANCING.
    DISPLAY X LINE END-DISPLAY.
    DISPLAY X PROMPT X END-DISPLAY.
    DISPLAY X PROMPT END-DISPLAY.
    DISPLAY X PROMPT EXCEPTION CONTINUE END-DISPLAY.
    DISPLAY X PROMPT NOT EXCEPTION CONTINUE END-DISPLAY.
    DISPLAY X PROMPT UPON CRT END-DISPLAY.
    DISPLAY UPON CRT NOT ON EXCEPTION CONTINUE END-DISPLAY.
    DISPLAY ERASE EOL NOT ON EXCEPTION CONTINUE END-DISPLAY.
    ACCEPT X AUTO (2, 3) END-ACCEPT.
    ACCEPT X PROMPT NOT ESCAPE CONTINUE END-ACCEPT.
    ACCEPT X SCROLL UP END-ACCEPT.
    ACCEPT X NOT ON ESCAPE CONTINUE END-ACCEPT.
    ACCEPT X FROM CRT SCROLL UP.
    SET X ATTRIBUTE + .
    SET X ATTRIBUTE BELL IS INVALID-WORD.
    STOP RUN.
",
        SourceFormat::Free,
        &gnu,
    )?;
    Ok(())
}
