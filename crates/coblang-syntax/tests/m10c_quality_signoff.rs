//! Track 10C conformance and 100.00% branch-coverage sign-off tests for `coblang-syntax`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, Dialect, ExpansionId, FileId, Result, SourceFormat, SourceSpan,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, ExplicitSyntaxRelaxation,
    RelaxedSyntaxMode, SourceMap, SymbolInterner, WarningPolicy,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, MarginZone, PpToken, PpTokenKind, PreprocessConfig,
    SpacingHint, preprocess_source_file,
};
use coblang_syntax::lexer::lex_tokens;
use coblang_syntax::parser::parse_tokens;
use coblang_syntax::{Token, TokenKind, parse_preprocessed_unit};

/// Runs preprocessing, lexing, and parsing over `src` under `dialect` and `fmt`.
///
/// # Arguments
///
/// * `src` - Synthetic COBOL source text.
/// * `fmt` - Reference format (`Fixed` or `Free`).
/// * `dialect` - Active [`DialectConfig`].
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
fn parse_src(src: &str, fmt: SourceFormat, dialect: &DialectConfig) -> Result<DiagnosticSink> {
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
    let unit =
        preprocess_source_file("q10c.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let mut interner = SymbolInterner::new();
    let _ignored = parse_preprocessed_unit(&unit, dialect, &mut interner, &mut sink)?;
    Ok(sink)
}

/// Returns `true` when `sink` contains a diagnostic whose message includes `needle`.
///
/// # Arguments
///
/// * `sink` - Populated [`DiagnosticSink`].
/// * `needle` - Expected diagnostic substring.
fn has_msg(sink: &DiagnosticSink, needle: &str) -> bool {
    sink.diagnostics()
        .iter()
        .any(|d| d.message.contains(needle))
}

/// Covers empty-unit relaxation, lexer word-length/comma-fusion edges, and segmentation priorities.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn empty_unit_lexer_and_segmentation_conformance() -> Result<()> {
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let mut relaxed_gnu = DialectConfig::for_dialect(Dialect::Gnu);
    relaxed_gnu.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 32);
    sink.emit(Diagnostic::error(
        DiagnosticCode::E0003Syntax,
        None,
        String::from("PROGRAM-ID header missing"),
    ));
    let mut interner = SymbolInterner::new();
    let eof_toks = [Token {
        kind: TokenKind::Eof,
        span: eof_sp,
    }];
    let _ignored = parse_tokens(&eof_toks, eof_sp, &relaxed_gnu, &mut interner, &mut sink)?;
    assert_eq!(sink.error_count(), 0);
    assert!(has_msg(&sink, "PROGRAM-ID header missing - assumed"));

    // Lexer: non-Gnu relaxed dialect word > max_word_length (L948 true branch).
    let mut mf = DialectConfig::for_dialect(Dialect::MicroFocus);
    mf.explicit_relax_syntax = ExplicitSyntaxRelaxation::DefaultStandard;
    mf.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    mf.max_word_length = 31;
    let w35 = "A".repeat(35);
    let mf_sink = parse_src(
        &format!(
            "PROGRAM-ID. P.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 {w35} PIC X.
"
        ),
        SourceFormat::Free,
        &mf,
    )?;
    assert!(has_msg(&mf_sink, "word length exceeds 31 characters"));

    // Lexer: comma-decimal fusion interner capacity error propagation (L604).
    let pp_toks = [
        PpToken {
            kind: PpTokenKind::Word,
            text: String::from("DECIMAL-POINT"),
            zone: MarginZone::AreaB,
            spacing: SpacingHint::Newline,
            span: eof_sp,
        },
        PpToken {
            kind: PpTokenKind::Word,
            text: String::from("COMMA"),
            zone: MarginZone::AreaB,
            spacing: SpacingHint::Space,
            span: eof_sp,
        },
        PpToken {
            kind: PpTokenKind::Word,
            text: String::from("1"),
            zone: MarginZone::AreaB,
            spacing: SpacingHint::Space,
            span: eof_sp,
        },
        PpToken {
            kind: PpTokenKind::SeparatorPunct,
            text: String::from(","),
            zone: MarginZone::AreaB,
            spacing: SpacingHint::Tight,
            span: eof_sp,
        },
        PpToken {
            kind: PpTokenKind::Word,
            text: String::from("25"),
            zone: MarginZone::AreaB,
            spacing: SpacingHint::Tight,
            span: eof_sp,
        },
    ];
    let mut tiny_int = SymbolInterner::with_limit(2);
    let mut lex_sink = DiagnosticSink::new(WarningPolicy::new(), 16);
    assert!(lex_tokens(&pp_toks, eof_sp, &relaxed_gnu, &mut tiny_int, &mut lex_sink).is_err());
    Ok(())
}

/// Covers COBOL-85 and `GnuCOBOL` segmentation module section priorities (`0043`).
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn segmentation_module_priority_conformance() -> Result<()> {
    let seg_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. SEG1.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO 'f1'.
DATA DIVISION.
FILE SECTION.
FD F1 DATA RECORDS ARE R1 BLOCK CONTAINS 1 RECORDS.
01 R1 PIC X.
PROCEDURE DIVISION.
DECLARATIVES.
D1 SECTION 49.
    CONTINUE.
D2 SECTION 50.
    USE AFTER ERROR PROCEDURE ON F1.
    CONTINUE.
END DECLARATIVES.
S1 SECTION 00.
    CONTINUE.
S2 SECTION -00.
    CONTINUE.
S3 SECTION + 00.
    CONTINUE.
S4 SECTION 100.
    STOP RUN.
";
    let gnu_seg = parse_src(
        seg_src,
        SourceFormat::Free,
        &DialectConfig::for_dialect(Dialect::Gnu),
    )?;
    assert!(has_msg(&gnu_seg, "section segments ignored"));
    assert!(has_msg(&gnu_seg, "unsigned integer value expected"));

    let c85_seg = parse_src(
        seg_src,
        SourceFormat::Free,
        &DialectConfig::for_dialect(Dialect::Cobol85),
    )?;
    assert!(has_msg(
        &c85_seg,
        "section segments is obsolete in COBOL 85"
    ));
    assert!(has_msg(
        &c85_seg,
        "SECTION segment-number in DECLARATIVES must be less than 50"
    ));
    assert!(has_msg(
        &c85_seg,
        "SECTION segment within DECLARATIVES is not implemented"
    ));
    assert!(has_msg(
        &c85_seg,
        "SECTION segment-number must be less than or equal to 99"
    ));
    Ok(())
}

/// Covers ACUCOBOL window, graphical control, `DISPLAY MESSAGE`, and CGI `EXTERNAL-FORM` rules.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn acucobol_window_graphical_message_and_cgi_conformance() -> Result<()> {
    let mut acu = DialectConfig::for_dialect(Dialect::Acu);
    acu.explicit_relax_syntax = ExplicitSyntaxRelaxation::DefaultStandard;
    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. GUI1.
DATA DIVISION.
WORKING-STORAGE SECTION.
77 H-GEN USAGE HANDLE.
77 H-THR USAGE HANDLE OF THREAD.
77 H-WIN USAGE HANDLE OF WINDOW.
77 N-LN PIC 99 VALUE 5.
77 N-SZ PIC 99 VALUE 20.
77 N-CL PIC 99 VALUE 2.
01 FORM-GRP IS EXTERNAL-FORM.
   03 F-FLD PIC X(10) IDENTIFIED BY 'fld'.
01 FORM-ELEM IS EXTERNAL-FORM IDENTIFIED 'https://example.invalid'.
01 FORM-PIC IS EXTERNAL-FORM PIC X(4).
SCREEN SECTION.
01 SCR-GUI.
   03 C1 LIST-BOX 3-D UNSORTED EXCEPTION-VALUE = 13 COLOR = N-CL
      CLINE 1 CCOL 1 LINES = N-LN SIZE = N-SZ.
   03 C2 ENTRY-FIELD BOXED CLINES 2 CSIZE 8 COLOR N-CL LINES 2 SIZE 8 VALUE 'ok'.
   03 C3 PUSH-BUTTON PIC X.
   03 C4 LABEL FROM F-FLD.
   03 C5 CHECK-BOX TO F-FLD.
   03 C6 RADIO-BUTTON USING F-FLD.
   03 S-FN PIC X(4) FROM FUNCTION LENGTH(F-FLD).
PROCEDURE DIVISION.
    DISPLAY FLOATING WINDOW POP-UP AREA = H-THR TITLE 'bad' END-DISPLAY.
    DISPLAY STANDARD WINDOW POP-UP AREA IS H-WIN.
    DISPLAY INITIAL WINDOW POP-UP 1.
    DISPLAY INDEPENDENT WINDOW.
    DISPLAY SUBWINDOW AT 0101.
    DISPLAY WINDOW AT 0202.
    MODIFY C1 ITEM-TO-ADD = 'item' END-MODIFY.
    INQUIRE C1 SELECTION-INDEX IN N-LN END-INQUIRE.
    DISPLAY MESSAGE BOX 'hello' TITLE = 'hdr' END-DISPLAY.
    DISPLAY 123.
    DESTROY C1.
    CLOSE WINDOW H-WIN.
    STOP RUN.
";
    let sink = parse_src(src, SourceFormat::Free, &acu)?;
    assert!(has_msg(&sink, "EXTERNAL-FORM is not implemented"));
    assert!(has_msg(
        &sink,
        "EXTERNAL-FORM (IDENTIFIED BY) is not implemented"
    ));
    assert!(has_msg(&sink, "GRAPHICAL CONTROL is not implemented"));
    assert!(has_msg(&sink, "COLOR clause (SCREEN) is not implemented"));
    assert!(has_msg(&sink, "LINES clause is not implemented"));
    assert!(has_msg(
        &sink,
        "screen positions from data-item is not implemented"
    ));
    assert!(has_msg(&sink, "GRAPHICAL WINDOW is not implemented"));
    assert!(has_msg(
        &sink,
        "HANDLE must be either a generic or a WINDOW HANDLE or X(10)"
    ));
    assert!(has_msg(
        &sink,
        "handling of DISPLAY MESSAGE is unfinished; implementation is likely to be changed"
    ));

    // Variable named `MESSAGE` must still parse as a normal `DISPLAY` operand.
    let msg_var_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. MSGVAR.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 MESSAGE PIC X(4) VALUE 'DATA'.
PROCEDURE DIVISION.
    DISPLAY MESSAGE.
    STOP RUN.
";
    let msg_sink = parse_src(msg_var_src, SourceFormat::Free, &acu)?;
    assert!(!has_msg(
        &msg_sink,
        "handling of DISPLAY MESSAGE is unfinished"
    ));
    Ok(())
}

/// Covers `78 VALUE` in IBM, `CONTINUE AFTER` in COBOL 2014, `NOT` before `ON` in COBOL 85, and duplicate `USING`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn dialect_78_continue_handler_order_and_duplicate_using() -> Result<()> {
    // 0100: 78 VALUE under IBM strict vs IBM relaxed.
    let mut ibm_strict = DialectConfig::for_dialect(Dialect::Ibm);
    ibm_strict.explicit_relax_syntax = ExplicitSyntaxRelaxation::DefaultStandard;
    let c78_src = "IDENTIFICATION DIVISION.
PROGRAM-ID. P78.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K VALUE 1.
";
    let ibm_s = parse_src(c78_src, SourceFormat::Free, &ibm_strict)?;
    assert!(has_msg(&ibm_s, "78 VALUE does not conform to IBM COBOL"));
    let ibm_rel = DialectConfig::for_dialect(Dialect::Ibm);
    let ibm_r = parse_src(c78_src, SourceFormat::Free, &ibm_rel)?;
    assert!(!has_msg(&ibm_r, "78 VALUE does not conform to IBM COBOL"));

    // 0125: CONTINUE AFTER under COBOL 2014 strict vs relaxed vs Gnu.
    let cont_src = "IDENTIFICATION DIVISION.
PROGRAM-ID. PC.
PROCEDURE DIVISION.
    CONTINUE AFTER 1 SECONDS.
";
    let c14 = DialectConfig::for_dialect(Dialect::Cobol2014);
    let c14_s = parse_src(cont_src, SourceFormat::Free, &c14)?;
    assert!(has_msg(
        &c14_s,
        "AFTER phrase in CONTINUE statement does not conform to COBOL 2014"
    ));
    let mut c14_rel = c14;
    c14_rel.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let c14_r = parse_src(cont_src, SourceFormat::Free, &c14_rel)?;
    assert!(!has_msg(&c14_r, "does not conform to COBOL 2014"));

    // 0060: NOT END-OF-PAGE / NOT ON EXCEPTION before positive handler in COBOL 85 vs Gnu.
    let ord_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PORD.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F ASSIGN TO 'f'.
DATA DIVISION.
FILE SECTION.
FD F.
01 REC PIC X.
PROCEDURE DIVISION.
    WRITE REC NOT END-OF-PAGE CONTINUE END-OF-PAGE CONTINUE END-WRITE.
    CALL 'sub' NOT ON EXCEPTION CONTINUE ON EXCEPTION CONTINUE END-CALL.
    CALL 'ok' ON EXCEPTION CONTINUE NOT ON EXCEPTION CONTINUE END-CALL.
";
    let c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    let ord_c85 = parse_src(ord_src, SourceFormat::Free, &c85)?;
    assert!(has_msg(
        &ord_c85,
        "NOT AT END-OF-PAGE before AT END-OF-PAGE does not conform to COBOL 85"
    ));
    assert!(has_msg(
        &ord_c85,
        "NOT EXCEPTION before EXCEPTION does not conform to COBOL 85"
    ));
    let mut c85_rel = c85;
    c85_rel.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let ord_rel = parse_src(ord_src, SourceFormat::Free, &c85_rel)?;
    assert!(!has_msg(&ord_rel, "does not conform to COBOL 85"));

    // 0088 & 0089: duplicate USING BY REFERENCE in PROCEDURE DIVISION, ENTRY, and CALL.
    let dup_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PDUP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 G.
   05 Q PIC X.
01 T.
   05 E PIC X OCCURS 2.
01 P PIC X(4).
LINKAGE SECTION.
01 L1 PIC X.
01 L2 PIC X.
PROCEDURE DIVISION USING L1 L1 BY VALUE L2 L2.
    ENTRY 'E1' USING L1 L1.
    CALL 'C1' USING BY REFERENCE P P BY CONTENT P
                    BY REFERENCE 1 ADDRESS OF P E(1) P(1:2) Q OF G OMITTED.
    STOP RUN.
";
    let dup_sink = parse_src(
        dup_src,
        SourceFormat::Free,
        &DialectConfig::for_dialect(Dialect::Gnu),
    )?;
    assert!(has_msg(&dup_sink, "duplicate USING BY REFERENCE item 'L1'"));
    assert!(has_msg(&dup_sink, "duplicate USING BY REFERENCE item 'P'"));
    Ok(())
}

/// Covers ISO `VALIDATE` data clauses and remaining `data.rs`, `expr_cond.rs`, `report_screen.rs`, and `stmt.rs` branches.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn iso_validate_and_remaining_parser_branch_closure() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let val_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PVAL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 W4 PIC 9(4) COMP-5.
01 T-GRP.
   03 WK OCCURS 3 VARYING IDX1 FROM 1 BY 1 IDX2
         ERROR DESTINATION OUT-WK ((IDX1 + 0)) DEFAULT 1.
      05 FLD PIC X CLASS IS ALPHABETIC-UPPER DEFAULT NONE.
      05 BAD-DEF PIC 9 DEFAULT PROCEDURE.
      05 EMP-DEF PIC 9 DEFAULT .
      88 VALUE SPACES IS VALID.
      88 VALUES 'A' ARE VALID WHEN W4 = 1.
      88 VALUES 'Z' ARE INVALID.
   03 WK-B OCCURS 2 VARYING IDX3 ASCENDING KEY B1.
      05 B1 PIC X DESTINATION 123.
   03 WK-C OCCURS 2 VARYING 1.
      05 C1 PIC 1(8) USAGE BIT ALIGNED.
   03 OUT-WK PIC X OCCURS 3.
   03 PIC X(10) VALIDATE-STATUS 'ERR' WHEN NO ERROR ON ALL FOR FLD.
REPORT SECTION.
RD R1.
01 G1 TYPE DE LINE PLUS - 5.
   05 COLUMN - 5 PIC X SOURCE W4.
01 G2 TYPE DE NEXT GROUP PLUS .
   05 COLUMN 1 PIC X SOURCE W4.
PROCEDURE DIVISION.
    IF W4 IS (0) DISPLAY 'U' END-IF.
    IF W4 = 1 123 END-IF.
    EVALUATE W4 ALSO W4 WHEN 1 OR 2 OR 3 CONTINUE END-EVALUATE.
    EVALUATE W4 WHEN 1 WHEN 2 CONTINUE END-EVALUATE.
    EVALUATE TRUE WHEN W4 DISPLAY 'V' END-EVALUATE.
    INITIALIZE T-GRP REPLACING NUMERIC BY 1 WITH FILLER.
    INITIALIZE T-GRP REPLACING 1.
    INSPECT OUT-WK(1) REPLACING ALL OUT-WK(1)(2:) BY 'A'
                                ALL OUT-WK(1)(1:W4) BY 'B'
                                ALL FUNCTION MAX(ALL OUT-WK) BY 'C'.
    RECEIVE W4 MESSAGE INTO W4 WITH NO DATA SEND W4 WITH ESI WITH DATA CONTINUE END-RECEIVE.
    VALIDATE T-GRP.
    STOP RUN.
";
    let sink = parse_src(val_src, SourceFormat::Free, &gnu)?;
    assert!(has_msg(&sink, "syntax error, unexpected PROCEDURE"));
    assert!(has_msg(&sink, "optional period used"));

    // BINARY-LONG under COBOL 85 with Relaxed mode and with explicit/default reserved sets.
    let bl_src = "IDENTIFICATION DIVISION.
PROGRAM-ID. PBL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 B USAGE BINARY-LONG.
";
    let mut c85_rel_mode = DialectConfig::for_dialect(Dialect::Cobol85);
    c85_rel_mode.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    let s1 = parse_src(bl_src, SourceFormat::Free, &c85_rel_mode)?;
    assert!(!has_msg(&s1, "unexpected Identifier"));

    let mut c85_exp = DialectConfig::for_dialect(Dialect::Cobol85);
    c85_exp
        .explicit_reserved_words
        .insert(String::from("BINARY-LONG"));
    let s2 = parse_src(bl_src, SourceFormat::Free, &c85_exp)?;
    assert!(!has_msg(&s2, "unexpected Identifier"));

    let mut c85_res = DialectConfig::for_dialect(Dialect::Cobol85);
    c85_res.reserved_words.insert(String::from("BINARY-LONG"));
    let s3 = parse_src(bl_src, SourceFormat::Free, &c85_res)?;
    assert!(!has_msg(&s3, "unexpected Identifier"));
    Ok(())
}

/// Closes the final residual micro-branches across `lexer.rs`, `data.rs`, `expr_cond.rs`, `report_screen.rs`, and `stmt.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn final_micro_branch_closure() -> Result<()> {
    // 1. Lexer L948: Gnu with DefaultStandard + RelaxedSyntaxMode::Relaxed on >31-char word.
    let mut gnu_rel = DialectConfig::for_dialect(Dialect::Gnu);
    gnu_rel.explicit_relax_syntax = ExplicitSyntaxRelaxation::DefaultStandard;
    gnu_rel.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    gnu_rel.max_word_length = 31;
    let w35 = "B".repeat(35);
    let g_sink = parse_src(
        &format!("PROGRAM-ID. G.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 {w35} PIC X.\n"),
        SourceFormat::Free,
        &gnu_rel,
    )?;
    assert!(has_msg(&g_sink, "word length exceeds 31 characters"));

    let mut gnu_exp = DialectConfig::for_dialect(Dialect::Gnu);
    gnu_exp.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    gnu_exp.max_word_length = 31;
    let explicit_sink = parse_src(
        &format!("PROGRAM-ID. GE.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 {w35} PIC X.\n"),
        SourceFormat::Free,
        &gnu_exp,
    )?;
    assert!(has_msg(&explicit_sink, "word length exceeds 31 characters"));

    // 2. Truncated DESTINATION '(' at EOF (data.rs L1937 !self.at_eof() false).
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = parse_src(
        "PROGRAM-ID. EOF1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 D PIC X DESTINATION OUT-D (",
        SourceFormat::Free,
        &gnu,
    )?;

    // 3. Remaining data, report, screen, expr_cond, and stmt edge arms.
    let edge_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. EDGE1.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F2 ASSIGN TO 'f2'.
    SELECT F3 ASSIGN TO 'f3'.
DATA DIVISION.
FILE SECTION.
FD F2 DATA RECORDS ARE R2.
01 R2 PIC X.
FD F3 LABEL RECORDS ARE STANDARD.
01 R3 PIC X.
WORKING-STORAGE SECTION.
01 BX PIC XX COMP-5.
01 BB PIC 99 BINARY.
01 BC PIC XX COMP-X.
01 BN PIC 99 COMP-N.
01 AE ARE EXTERNAL PIC X.
01 S8 PIC X(8).
REPORT SECTION.
RD RPT2.
01 RG1 TYPE DE LINE PLUS .
01 RG2 TYPE DE LINE PLUS - .
   05 COLUMN - .
SCREEN SECTION.
01 SCR2.
   03 LIST-BOX.
   03 S-FIG PIC X FROM SPACES.
   03 S-RET PIC 9(4) FROM RETURN-CODE.
PROCEDURE DIVISION.
S-PLUS SECTION +00.
    IF BB IS (0) DESTROY BB END-IF.
    ADD 1 TO BB ON SIZE ERROR IF BB = 1 CONTINUE NOT ON SIZE ERROR CONTINUE END-ADD.
    EVALUATE BB + 1 DISPLAY 'E' WHEN 2 CONTINUE END-EVALUATE.
    INITIALIZE BB NUMERIC DATA BY 1.
    UNSTRING (S8(2:) & 'X') INTO BX.
    UNSTRING (S8(1:BB) & 'X') INTO BX.
    UNSTRING (S8(1:99999999999999999999) & 'X') INTO BX.
    RECEIVE BB MESSAGE INTO BX WITH DATA CONTINUE NO DATA CONTINUE END-RECEIVE.
    RECEIVE BB MESSAGE INTO BX NO DATA WITH OTHER DISPLAY 'C' END-RECEIVE.
P-TAIL.
    W SECTION 1 Y.
    X SECTION + Y.
    Z SECTION + 1 Y.
    STOP RUN.
";
    let _ignored = parse_src(edge_src, SourceFormat::Free, &gnu)?;
    Ok(())
}
