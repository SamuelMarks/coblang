//! Final branch-closure tests targeting remaining edge arms across `coblang-syntax`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, Dialect, ExpansionId, FileId, Result, SourceFormat, SourceSpan,
};
use coblang_diag::{
    BoundCheckToggle, DiagnosticSink, DialectConfig, ExplicitSyntaxRelaxation, FeatureDisposition,
    RelaxedSyntaxMode, SourceMap, SymbolInterner, WarningPolicy,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, LineIndicator, MarginZone, NormalizedLine, PpToken,
    PpTokenKind, PreprocessConfig, SpacingHint, preprocess_source_file,
};
use coblang_syntax::lexer::lex_tokens;
use coblang_syntax::parser::parse_tokens;
use coblang_syntax::{StringPrefix, Token, TokenKind, WordRole, parse_preprocessed_unit};

/// Runs preprocessing, lexing, and parsing over `src` under `dialect` and `fmt`.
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
fn parse_with(src: &str, fmt: SourceFormat, dialect: &DialectConfig) -> Result<DiagnosticSink> {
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
    let unit = preprocess_source_file("fin.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let mut interner = SymbolInterner::new();
    let _ignored = parse_preprocessed_unit(&unit, dialect, &mut interner, &mut sink)?;
    Ok(sink)
}

/// Closes remaining branches in `lexer.rs`, `stmt_diag.rs`, `word_directives.rs`, `parser/mod.rs`, `ident_env.rs`, and `expr_cond.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_lexer_mod_directives_ident_and_expr_branches() -> Result<()> {
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let def_cfg = DialectConfig::for_dialect(Dialect::Default);

    // 1. Lexer: H'...' (>16 digits, invalid digit, empty), B'...' in PIC 1 (invalid digit, >64 bits),
    // HP octal > u64::MAX (%2000000000000000000000), 65-char word under Dialect::Default,
    // decimal-comma with signed right token ('1,+2'), and GCOS EBCDIC edge cases.
    let long_w = "B".repeat(65);
    let long_h = "F".repeat(17);
    let long_b = "1".repeat(65);
    let mut hp_gnu = gnu.clone();
    hp_gnu.feature_rules.insert(
        coblang_diag::FeatureRuleKey::HpOctalLiterals,
        FeatureDisposition::Ok,
    );
    let lex_src = format!(
        r"IDENTIFICATION DIVISION.
PROGRAM-ID. LFIN.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 {long_w} PIC 9 VALUE H'{long_h}'.
01 H-BAD PIC 9 VALUE H'1G'.
01 H-EMP PIC 9 VALUE H''.
01 H-OK  PIC 9 VALUE H'1A'.
01 B-BAD PIC 1 VALUE B'2'.
01 B-LNG PIC 1 VALUE B'{long_b}'.
01 B-OK  PIC 1 VALUE B'1'.
01 O-BIG PIC 9 VALUE %2000000000000000000000.
PROCEDURE DIVISION.
    STOP RUN.
"
    );
    let _ignored = parse_with(&lex_src, SourceFormat::Free, &def_cfg)?;
    let _ignored = parse_with(&lex_src, SourceFormat::Free, &hp_gnu)?;

    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 256);
    let mk_pp = |kind: PpTokenKind, text: &str, spacing: SpacingHint| PpToken {
        kind,
        text: String::from(text),
        span: eof_sp,
        zone: MarginZone::AreaB,
        spacing,
    };
    let mut gcos = gnu.clone();
    gcos.feature_rules.insert(
        coblang_diag::FeatureRuleKey::EbcdicSymbolicCharacters,
        FeatureDisposition::Ok,
    );
    for pp_seq in [
        // Decimal-comma: '1,+2' (right starts with '+') and '1,2' ending cleanly at EOF.
        vec![
            mk_pp(PpTokenKind::Word, "DECIMAL-POINT", SpacingHint::Newline),
            mk_pp(PpTokenKind::Word, "COMMA", SpacingHint::Space),
            mk_pp(PpTokenKind::Word, "1", SpacingHint::Space),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "+2", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "1", SpacingHint::Space),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "2", SpacingHint::Tight),
        ],
        // GCOS: single-quoted '' followed by double-quoted "x" (quote_ch mismatch), followed by Period.
        vec![
            mk_pp(PpTokenKind::StringLiteral, "''", SpacingHint::Space),
            mk_pp(PpTokenKind::Word, "65", SpacingHint::Tight),
            mk_pp(PpTokenKind::StringLiteral, r#""x""#, SpacingHint::Tight),
            mk_pp(PpTokenKind::Period, ".", SpacingHint::Tight),
        ],
    ] {
        let _ignored = lex_tokens(&pp_seq, eof_sp, &gcos, &mut interner, &mut sink)?;
    }

    // 2. word_directives: EQUATE non-reserved RHS ('NOTRES' is not a reserved word) & unreserve non-base word.
    let mem = InMemoryCopybookResolver::new();
    let mut unres_gnu = gnu;
    unres_gnu
        .explicit_not_reserved_words
        .insert(String::from("CUSTOM-NONBASE"));
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &unres_gnu,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut unit =
        preprocess_source_file("wd.cob", Path::new("."), "", &pp_cfg, &mut sm, &mut sink)?;
    unit.root_lines = vec![NormalizedLine {
        line_no: 1,
        sequence: String::new(),
        indicator: LineIndicator::NormalSpace,
        zone: MarginZone::AreaB,
        code: String::from(r#"  >>COBOL-WORDS EQUATE "NOTRES" WITH "X""#),
        span: eof_sp,
        listing_control: None,
    }];
    let _ignored = parse_preprocessed_unit(&unit, &unres_gnu, &mut interner, &mut sink)?;
    Ok(())
}

/// Exercises listing directives (`EJECT`, `TITLE`) via synthetic token streams.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_mod_and_stmt_listing_directive_tokens() -> Result<()> {
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 256);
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
    let toks = vec![
        mk_w(&mut interner, "IDENTIFICATION")?,
        mk_w(&mut interner, "DIVISION")?,
        dot.clone(),
        mk_w(&mut interner, "PROGRAM-ID")?,
        dot.clone(),
        mk_w(&mut interner, "M1")?,
        dot.clone(),
        mk_w(&mut interner, "EJECT")?,
        mk_w(&mut interner, "TITLE")?,
        Token {
            kind: TokenKind::StringLit {
                prefix: StringPrefix::Plain,
                bytes: b"T".to_vec(),
            },
            span: eof_sp,
        },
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
        mk_w(&mut interner, "X")?,
        mk_w(&mut interner, "EJECT")?,
        mk_w(&mut interner, "PIC")?,
        mk_w(&mut interner, "X")?,
        dot.clone(),
        mk_w(&mut interner, "PROCEDURE")?,
        mk_w(&mut interner, "DIVISION")?,
        dot.clone(),
        mk_w(&mut interner, "EJECT")?,
        mk_w(&mut interner, "TITLE")?,
        Token {
            kind: TokenKind::StringLit {
                prefix: StringPrefix::Plain,
                bytes: b"T2".to_vec(),
            },
            span: eof_sp,
        },
        mk_w(&mut interner, "TITLE")?,
        Token {
            kind: TokenKind::Eof,
            span: eof_sp,
        },
    ];
    let _ignored = parse_tokens(&toks, eof_sp, &gnu, &mut interner, &mut sink)?;

    let toks_title_eof = vec![
        mk_w(&mut interner, "PROGRAM-ID")?,
        dot.clone(),
        mk_w(&mut interner, "M2")?,
        dot,
        mk_w(&mut interner, "TITLE")?,
    ];
    let _ignored = parse_tokens(&toks_title_eof, eof_sp, &gnu, &mut interner, &mut sink)?;
    Ok(())
}

/// Closes `stmt_diag`, `ident_env`, and `expr_cond` linkage, repository, and abbreviated expression branches.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_stmt_diag_ident_and_expr_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut sub_cfg = gnu.clone();
    sub_cfg.bounds_checks.subscript = BoundCheckToggle::EnabledFatal;
    let _ignored = parse_with(
        r"IDENTIFICATION DIVISION.
PROGRAM-ID. SD2.
OPTIONS. ENTRY-CONVENTION COBOL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X.
PROCEDURE DIVISION.
S1 SECTION.
P1.
    IF X = 'A' NEXT SENTENCE END-IF.
    ENTRY 'e1' WITH STDCALL LINKAGE.
    EXAMINE X REPLACING ALL 'A' BY 'B'.
    PERFORM S1 THRU S2.
    PERFORM S1 THRU P1.
S2 SECTION.
P2.
    STOP RUN.
",
        SourceFormat::Free,
        &sub_cfg,
    )?;

    let _ignored = parse_with(
        r"IDENTIFICATION DIVISION.
FUNCTION-ID. FN1 AS 'fn1_ext' IS PROTOTYPE.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    LOCALE .
    SYMBOLIC .
    CLASS C1 IS 'A' 'B' IS .
REPOSITORY.
    INTERFACE IFC1 USING P1 P2 123
    FUNCTION MYFN INTRINSIC.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO 'a' ORGANIZATION SEQUENTIAL ORGANIZATION INDEXED DELIMITER IS STANDARD-1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 ARR OCCURS 3 PIC X(4).
01 MYFN.
   05 SUBF PIC 9.
01 N PIC 99.
LINKAGE SECTION.
01 R PIC 99.
PROCEDURE DIVISION RETURNING R.
    MOVE SIZE OF ARR TO N.
    MOVE ARR(ALL) TO ARR(1).
    MOVE MYFN IN MYFN TO N.
    MOVE MYFN OF MYFN TO N.
    MOVE FUNCTION UPPER-CASE ('abc') TO ARR(1).
    MOVE FUNCTION UPPER-CASE(1:1) TO ARR(1).
    IF N NOT (<) 0 MOVE 1 TO N END-IF.
    IF N = 1 AND 2 OR < 3 CONTINUE END-IF.
    GOBACK.
END FUNCTION FN1.
IDENTIFICATION DIVISION.
CLASS-ID. C-IMP.
OBJECT.
IMPLEMENTS I1 123
PROCEDURE DIVISION.
END OBJECT.
END CLASS C-IMP.
",
        SourceFormat::Free,
        &gnu,
    )?;

    for mini in [
        "IDENTIFICATION
PROGRAM-ID. I1.
IDENTIFICATION
",
        "PROGRAM-ID. I2.
ENVIRONMENT DIVISION.
CONFIGURATION
DATA DIVISION.
",
        "PROGRAM-ID. I3.
SELECT F1 OPTIONAL.
",
    ] {
        let _ignored = parse_with(mini, SourceFormat::Free, &gnu)?;
    }
    Ok(())
}

/// Closes remaining branches in `data.rs`, `stmt.rs`, and `report_screen.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_data_stmt_and_report_screen_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut cob85_rel = DialectConfig::for_dialect(Dialect::Cobol85);
    cob85_rel.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;

    // Unnamed section allowed under relaxed Cobol85 + PROCEDURE DIVISION missing before DECLARATIVES / SECTION.
    let _ignored = parse_with(
        "IDENTIFICATION DIVISION.
PROGRAM-ID. R85.
PROCEDURE DIVISION.
DISPLAY 'A'.
S1 SECTION.
STOP RUN.
",
        SourceFormat::Free,
        &cob85_rel,
    )?;
    let _ignored = parse_with(
        "IDENTIFICATION DIVISION.
PROGRAM-ID. ND1.
DECLARATIVES.
D1 SECTION.
USE AFTER ERROR ON F1.
END DECLARATIVES.
",
        SourceFormat::Free,
        &gnu,
    )?;
    let _ignored = parse_with(
        "IDENTIFICATION DIVISION.
PROGRAM-ID. NS1.
S1 SECTION.
STOP RUN.
",
        SourceFormat::Free,
        &gnu,
    )?;

    // data.rs remaining branches: RECORD DELIMITER IS, RECORD CONTAINS ... DEPENDING ON,
    // FILLER, 88 VALID / INVALID before VALUE, VALIDATE-STATUS non-literal target,
    // OCCURS + 2 / + . / ., PIC '9(' unclosed paren, unreserved VOLATILE, IBM relaxed BINARY-LONG,
    // missing period before WORKING-STORAGE SECTION on next line, REDEFINES + COMP-5.
    let mut no_vol = gnu;
    no_vol
        .explicit_not_reserved_words
        .insert(String::from("VOLATILE"));
    no_vol.reserved_words.insert(String::from("FILE"));
    let _ignored = parse_with(
        r"IDENTIFICATION DIVISION.
PROGRAM-ID. DFIN.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO 'f1'.
    SELECT F2 ASSIGN TO 'f2'.
DATA DIVISION.
FILE SECTION.
FD F1 RECORD DELIMITER IS STANDARD-1.
01 F1-R PIC X(80).
FD F2 RECORD CONTAINS 10 TO 80 CHARACTERS DEPENDING ON WS-LEN.
01 F2-R PIC X(80).
WORKING-STORAGE SECTION.
01 WS-LEN PIC 99.
01 FILE PIC X.
01 FILLER PIC X VALUE NULL.
01 VOLATILE PIC X.
01 BASE-X PIC X(4).
01 REDEF-X REDEFINES BASE-X PIC 9(4) COMP-5.
01 BAD-PIC PIC 9(4.
01 C1 CONSTANT AS LENGTH OF BAD-PIC.
01 OCC-GRP.
   05 O1 OCCURS + 2 PIC X.
   05 O2 OCCURS + .
   05 O3 OCCURS .
   05 O4 OCCURS 2 ASCENDING KEY OK1 INDEXED BY OIX1.
      10 OK1 PIC 9.
01 V-PARENT PIC 9.
   88 V-OK VALID VALUE 1.
   88 V-NG INVALID VALUE 2.
   88 V-F  VALUE 3 FALSE 4.
01 V-DEST PIC X DESTINATION IS 123.
01 V-STAT PIC X VALIDATE-STATUS IS .
01 NO-DOT PIC X
LOCAL-STORAGE SECTION.
01 LS PIC X.
",
        SourceFormat::Free,
        &no_vol,
    )?;

    let mut ibm_rel = DialectConfig::for_dialect(Dialect::Ibm);
    ibm_rel.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    ibm_rel.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    let _ignored = parse_with(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. IBMR.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 B USAGE BINARY-LONG.\n",
        SourceFormat::Free,
        &ibm_rel,
    )?;
    Ok(())
}

/// Closes `stmt.rs` verb and clause recovery branches.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_stmt_verb_and_clause_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = parse_with(
        r"IDENTIFICATION DIVISION.
PROGRAM-ID. SFIN.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO 'f1' ORGANIZATION INDEXED ACCESS DYNAMIC RECORD KEY FK1.
DATA DIVISION.
FILE SECTION.
FD F1 LINAGE IS 40 LINES.
01 F1-R.
   05 FK1 PIC X(4).
WORKING-STORAGE SECTION.
01 X PIC X(8).
01 Y PIC X(8).
01 N PIC 99.
01 ARR OCCURS 3 PIC 9.
PROCEDURE DIVISION.
P1.
    RESETNTF.
    CALL 'c1' WITH STDCALL LINKAGE RETURNING N.
    CLOSE F1 FOR .
    EVALUATE N = 1
        WHEN 1 THRU 2 CONTINUE
        WHEN 1 + 1 = 2 CONTINUE
    END-EVALUATE.
    EVALUATE TRUE
        WHEN N = 1 ALSO N = 2 CONTINUE
    END-EVALUATE.
    EVALUATE N ALSO X
        WHEN 1 OR 2 ALSO 'A' OR 'B' CONTINUE
    END-EVALUATE.
    EVALUATE N
        WHEN >= 1 CONTINUE
        WHEN (N + 1) = 2 CONTINUE
        WHEN N EQUAL 1 CONTINUE
        WHEN (N + 1) CONTINUE
    END-EVALUATE.
    EVALUATE N
        WHEN 1.
    MERGE F1 ON ASCENDING KEY FK1 SEQUENCE IS ASCII USING F1 GIVING F1.
    OPEN EXCLUSIVE INPUT F1, F1.
    OPEN INPUT F1 NO OTHER.
    PERFORM 3 TIMES CONTINUE END-PERFORM.
    PERFORM X OF 123.
    PERFORM ARR((1)) TIMES CONTINUE END-PERFORM.
    PERFORM ARR(1.
    PERFORM UNDECL_ARR(1) TIMES CONTINUE END-PERFORM.
    READ F1 RETRY 2 TIMES.
    READ F1 RETRY 2 SECONDS FOO.
    SET LOCALE TO 'C'.
    START F1 KEY IS FIRST.
    START F1 KEY IS LAST.
    STOP.
    STRING INTO X.
    UNSTRING DELIMITED BY ',' INTO X.
    UNSTRING (X(1:4)) DELIMITED BY ',' INTO Y.
    UNSTRING FUNCTION SUM(ARR(ALL)) DELIMITED BY ',' INTO Y.
    WRITE F1-R NOT AT EOP CONTINUE AT EOP CONTINUE END-WRITE.
    XML GENERATE X FROM Y NAME OF 123 SUPPRESS EVERY WHEN 123 END-XML.
    JSON GENERATE X FROM Y CONVERTING X TO JSON BOOLEAN USING 'T' END-JSON.
    RECEIVE X MESSAGE INTO Y WITH DATA .
    SEND X FROM Y MOVE 1 TO N.
",
        SourceFormat::Free,
        &gnu,
    )?;
    Ok(())
}

/// Closes `report_screen.rs` RD, report group, screen section, and MS position branches.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_report_screen_ms_and_color_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = parse_with(
        r"IDENTIFICATION DIVISION.
PROGRAM-ID. RSFIN.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 COL PIC 99.
01 WS-V PIC S9(4).
01 WS-S PIC X(8).
REPORT SECTION.
noise-rpt.
RD R-NP1 FIRST DETAIL 2.
RD R-NP2 LAST DETAIL 10.
RD R-NP3 FOOTING 12.
RD R-COL1 LINE LIMIT 80 LINE LIMIT 90.
RD R-COL2 COL LIMIT 80 COL LIMIT WS-V.
RD R-COL3 PAGE 60 LINES 80 COLUMNS 90 COLUMNS.
RD R-TR1 60 LINES.
RD R-TR2 WS-V LINES.
RD R-BAD HEADING + FOOTING + .
01 G1 TYPE CONTROL HEADING + LINE + 2 LINE - 1 LINE 1.5 COLUMN CENTRE + 2, - 1, -1.
   05 RF1 PIC X(4) SOURCE WS-S SUM WS-V UPON 123.
   05 RF2 LEADING PIC S9(4) SOURCE WS-V.
   05 RF3 TRAILING PIC S9(4) SOURCE WS-V.
   05 RF4 PRESENT WHEN WS-V = 1 OR + PIC X SOURCE WS-S.
   05 .
   noise-grp.
SCREEN SECTION.
noise-scr.
01 SC1.
   05 COLUMN NUMBER 2 LINE (1 + 1) FOREGROUND-COLOR BLACK BACKGROUND-COLOR WS-V NO DEFAULT VALUE .
   05 USAGE 123.
   05 LEADING PIC S9(4) USING WS-V.
   05 TRAILING PIC S9(4) USING WS-V.
   05 PIC .
   05 COL +1.5 LINE -1.5.
PROCEDURE DIVISION.
    SET WS-S ATTRIBUTE .
    DISPLAY WS-S UPON CONSOLE WITH NO ADVANCING ON EXCEPTION CONTINUE NOT ON EXCEPTION CONTINUE END-DISPLAY.
    DISPLAY (1 + 1, 2 + 1) WS-S.
    DISPLAY (, ) WS-S.
    ACCEPT WS-S (2, 3) ON EXCEPTION CONTINUE NOT ON EXCEPTION CONTINUE END-ACCEPT.
    STOP RUN.
",
        SourceFormat::Free,
        &gnu,
    )?;
    Ok(())
}

/// Exercises the remaining tail of lexical, directive, and diagnostic branches.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_remaining_edge_arms() -> Result<()> {
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let iso23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let cob85 = DialectConfig::for_dialect(Dialect::Cobol85);

    // 1. ISO 2023 decode_bit_string invalid / >64-bit, Cobol85 empty Z"" dialect_rejected,
    // unclosed B", @OPTIONS-, and GCOS EBCDIC multi-segment / comma / unclosed-1char cases.
    let long_b = "1".repeat(65);
    let _ignored = parse_with(
        &format!(
            "PROGRAM-ID. ISO23B.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 A PIC 1 VALUE B'2'.\n01 B PIC 1 VALUE B'{long_b}'.\n01 C PIC 1 VALUE B'101010101'.\n"
        ),
        SourceFormat::Free,
        &iso23,
    )?;
    let _ignored = parse_with(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. C85Z.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 A PIC X VALUE Z''.\n",
        SourceFormat::Free,
        &cob85,
    )?;

    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 512);
    let mk_pp = |kind: PpTokenKind, text: &str, spacing: SpacingHint| PpToken {
        kind,
        text: String::from(text),
        span: eof_sp,
        zone: MarginZone::AreaB,
        spacing,
    };
    let mut gcos = gnu;
    gcos.feature_rules.insert(
        coblang_diag::FeatureRuleKey::EbcdicSymbolicCharacters,
        FeatureDisposition::Ok,
    );
    for seq in [
        // Unclosed B" -> empty body in decode_binary_numeric_u64; "a"@OPTIONS- tight word after string.
        vec![
            mk_pp(PpTokenKind::StringLiteral, "B\"", SpacingHint::Space),
            mk_pp(PpTokenKind::Word, "X@OPTIONS-", SpacingHint::Space),
            mk_pp(PpTokenKind::Word, "DECIMAL-POINT", SpacingHint::Newline),
            mk_pp(PpTokenKind::Word, "COMMA", SpacingHint::Space),
            mk_pp(PpTokenKind::Word, "+", SpacingHint::Space),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "-5", SpacingHint::Tight),
        ],
        // GCOS: 1-char unclosed '"' followed tightly by 65, double comma, BAD after comma, trailing comma before closing '"x"',
        // followed tightly by 66 and then spaced STOP (hitting else { break; } and str_tok.kind != StringLiteral).
        vec![
            mk_pp(PpTokenKind::StringLiteral, "\"", SpacingHint::Space),
            mk_pp(PpTokenKind::Word, "65", SpacingHint::Tight),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "BAD", SpacingHint::Space),
            mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
            mk_pp(PpTokenKind::StringLiteral, r#""x""#, SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "66", SpacingHint::Tight),
            mk_pp(PpTokenKind::Word, "STOP", SpacingHint::Space),
        ],
    ] {
        let _ignored = lex_tokens(&seq, eof_sp, &gcos, &mut interner, &mut sink)?;
    }
    Ok(())
}

/// Exercises `$SET MAKESYN`, `STDCALL ENTRY` without `OPTIONS`, `section-exit-check`, and `IMPLEMENTS` recovery.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_makesyn_stdcall_and_implements_arms() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);

    // 2. word_directives: $SET MAKESYN "STOP" = "NOTRES" and $SET ADDSYN "STOP" = "MYSTOP" ADDRSV "MYSTOP".
    let _ignored = parse_with(
        "      $SET MAKESYN 'STOP' = 'NOTRES'\n      $SET ADDSYN 'STOP' = 'MYSTOP' ADDRSV 'MYSTOP'\n       IDENTIFICATION DIVISION.\n       PROGRAM-ID. WD2.\n",
        SourceFormat::Fixed,
        &gnu,
    )?;

    // 3. stmt_diag: leading STDCALL ENTRY without OPTIONS; odo_slide+refmod without subscript;
    // EXAMINE X.; EXAMINE X TALLYING ALL (1 + 2).; PERFORM P1 THRU P2 OF S1.; section-exit-check on S1 THRU S1 and S1 THRU S2.
    let mut sd_cfg = gnu.clone();
    sd_cfg.bounds_checks.odo = BoundCheckToggle::EnabledFatal;
    sd_cfg.bounds_checks.refmod = BoundCheckToggle::EnabledFatal;
    sd_cfg.bounds_checks.subscript = BoundCheckToggle::Disabled;
    sd_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::SectionExitCheck,
        FeatureDisposition::Ok,
    );
    let _ignored = parse_with(
        r"IDENTIFICATION DIVISION.
PROGRAM-ID. SD3.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X.
PROCEDURE DIVISION.
S1 SECTION.
P1.
    IF X = 'A' NEXT SENTENCE END-IF.
    STDCALL ENTRY 'e1'.
    EXAMINE X.
    EXAMINE X TALLYING ALL (1 + 2).
    PERFORM P1 THRU P2 OF S1.
    PERFORM S1 THRU S1.
    PERFORM S1 THRU S2.
P2.
S2 SECTION.
    STOP RUN.
",
        SourceFormat::Free,
        &sd_cfg,
    )?;

    for m_src in [
        "PROGRAM-ID. U1.\nPROCEDURE DIVISION.\nUNSTRING 'A,B' DELIMITED BY ',' INTO X.\n",
        "IDENTIFICATION FOO.\nPROGRAM-ID. U2.\n",
        "IDENTIFICATION DIVISION.\nCLASS-ID. CI1.\nOBJECT IMPLEMENTS IF1.\nEND OBJECT.\nEND CLASS CI1.\n",
        "IDENTIFICATION DIVISION.\nCLASS-ID. CI2.\nOBJECT IMPLEMENTS IF1 DATA DIVISION.\nEND OBJECT.\nEND CLASS CI2.\n",
        "IDENTIFICATION DIVISION.\nFUNCTION-ID. F1.\nPROCEDURE FOO.\nFUNCTION-ID. F2.\nEND FUNCTION F2.\nEND FUNCTION F1.\n",
    ] {
        let _ignored = parse_with(m_src, SourceFormat::Free, &gnu)?;
    }
    Ok(())
}

/// Exercises bare intrinsic qualification and repository/file-control clauses.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_bare_intrinsic_and_repo_arms() -> Result<()> {
    use coblang_diag::dialect_conf::CliIntrinsicImportMode;

    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut sin_cfg = gnu;
    sin_cfg.cli_intrinsics_mode = CliIntrinsicImportMode::Listed;
    sin_cfg.bare_intrinsics_set.insert(String::from("SIN"));
    sin_cfg.disabled_intrinsics.insert(String::from("COS"));
    sin_cfg.bare_intrinsics_set.insert(String::from("COS"));
    let _ignored = parse_with(
        r"IDENTIFICATION DIVISION.
PROGRAM-ID. EI1.
AUTHOR. A. .
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    CLASS C1 IS 'A' CLASS IS 'B'.
REPOSITORY.
    CLASS RC1 EXPANDS RB1 USING T1 T2 123 .
    CLASS RC2 EXPANDS RB2 .
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ORGANIZATION SEQUENTIAL ASSIGN TO LINE ADVANCING 'f1' RECORD DELIMITER IS STANDARD-1.
    SELECT F2 ASSIGN TO 'f2' RELATIVE IS RK1.
    SELECT F3 ASSIGN TO 'f3' RELATIVE RK2.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 ARR OCCURS 3.
   05 SUB-ARR OCCURS 3 PIC X(4).
01 X PIC 9.
   88 X VALUE 1.
01 G1.
   05 SIN PIC 9.
PROCEDURE DIVISION.
    COMPUTE X = FUNCTION SUM(SUB-ARR(ALL, ALL, 1)).
    MOVE FUNCTION TRIM('ab') (1:1) TO SUB-ARR(1, 1).
    IF X CONTINUE END-IF.
    IF SUB-ARR(1, 1)(1:1) CONTINUE END-IF.
    IF X NOT (<) MOVE 1 TO X END-IF.
    IF (X = 1 AND) CONTINUE END-IF.
    IF X = 1 AND .
    PERFORM SIN(0) TIMES CONTINUE END-PERFORM.
    CLOSE F1 FOR REMOVAL.
    INSPECT BACKWARD SUB-ARR(1, 1) TALLYING X FOR ALL 'A'.
    IF X = 1 STOP RUN END-IF.
    STOP RUN 0.
    GOBACK 0.
",
        SourceFormat::Free,
        &sin_cfg,
    )?;
    Ok(())
}

/// Exercises truncated EOF expressions and `ParserLimits` depth exhaustion.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_truncation_and_depth_limit_arms() -> Result<()> {
    use coblang_diag::dialect_conf::CliIntrinsicImportMode;
    use coblang_syntax::parser::{ParserLimits, parse_tokens_with_limits};

    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 512);
    let mut sin_cfg = gnu.clone();
    sin_cfg.cli_intrinsics_mode = CliIntrinsicImportMode::Listed;
    sin_cfg.bare_intrinsics_set.insert(String::from("SIN"));
    sin_cfg.disabled_intrinsics.insert(String::from("COS"));
    sin_cfg.bare_intrinsics_set.insert(String::from("COS"));

    // Bare SIN IN / OF when SIN is NOT in declared_data_names + truncated EOF snippets + depth failure in ARR(ALL, (1)).
    for trunc in [
        "PROGRAM-ID. T1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 Y PIC 9.\nPROCEDURE DIVISION.\nMOVE SIN IN G1 TO Y.\nMOVE SIN OF G1 TO Y.\nMOVE COS(0) TO Y.\n",
        "PROGRAM-ID. T2.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 ARR OCCURS 3 PIC 9.\nPROCEDURE DIVISION.\nCOMPUTE ARR(1) = FUNCTION SUM(ARR(ALL.",
        "PROGRAM-ID. T3.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 ARR OCCURS 3 PIC 9.\nPROCEDURE DIVISION.\nCOMPUTE ARR(1) = FUNCTION SUM(ARR(ALL",
        "PROGRAM-ID. T4.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC X.\nPROCEDURE DIVISION.\nMOVE FUNCTION UPPER-CASE(1",
        "PROGRAM-ID. T5.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC X VALUE 'A' &",
        "PROGRAM-ID. T6.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC X.\nPROCEDURE DIVISION.\nMOVE 'A' &",
        "PROGRAM-ID. T7.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC 9.\nPROCEDURE DIVISION.\nIF X = 1 AND",
        "DATA DIVISION.\nFILE SECTION",
        "DATA DIVISION.\nWORKING-STORAGE SECTION",
        "DATA DIVISION.\nLOCAL-STORAGE SECTION",
        "DATA DIVISION.\nLINKAGE SECTION",
        "DATA DIVISION.\nREPORT SECTION",
        "DATA DIVISION.\nSCREEN SECTION",
        "DATA DIVISION.\nCOMMUNICATION SECTION",
        "PROGRAM-ID. T8.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 A PIC X VALUE ALL NULL.\n01 B PIC X VALUE ALL 123.\n",
    ] {
        let _ignored = parse_with(trunc, SourceFormat::Free, &sin_cfg)?;
    }

    // Depth limit failure inside ARR(ALL, ((1))) and inside DISPLAY ((1), 2) / (1, (2)).
    let mem = InMemoryCopybookResolver::new();
    for lim_src in [
        "PROGRAM-ID. DL1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 ARR OCCURS 3 PIC 9.\nPROCEDURE DIVISION.\nCOMPUTE ARR(1) = FUNCTION SUM(ARR(ALL, ((1)))).\n",
        "PROGRAM-ID. DL2.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC X.\nPROCEDURE DIVISION.\nDISPLAY (((1)), ((2))) X.\n",
    ] {
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: &gnu,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &mem,
        };
        let mut sm = SourceMap::new();
        let unit = preprocess_source_file(
            "dl.cob",
            Path::new("."),
            lim_src,
            &pp_cfg,
            &mut sm,
            &mut sink,
        )?;
        let toks = lex_tokens(&unit.tokens, eof_sp, &gnu, &mut interner, &mut sink)?;
        for d in 0..=6 {
            let _ignored = parse_tokens_with_limits(
                &toks,
                eof_sp,
                &gnu,
                ParserLimits::new(100_000, d),
                &mut interner,
                &mut sink,
            );
        }
    }
    Ok(())
}

/// Closes synthetic non-EOF token stream and lexer GCOS/comma edge branches.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_all_remaining_branches() -> Result<()> {
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);

    let mut rel_implicit = DialectConfig::for_dialect(Dialect::Default);
    rel_implicit.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    let w65 = "Z".repeat(65);
    let _ignored = parse_with(
        &format!("PROGRAM-ID. RI.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 {w65} PIC X.\n"),
        SourceFormat::Free,
        &rel_implicit,
    )?;

    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 512);
    let mk_pp = |kind: PpTokenKind, text: &str, spacing: SpacingHint| PpToken {
        kind,
        text: String::from(text),
        span: eof_sp,
        zone: MarginZone::AreaB,
        spacing,
    };
    let mut gcos = gnu.clone();
    gcos.feature_rules.insert(
        coblang_diag::FeatureRuleKey::EbcdicSymbolicCharacters,
        FeatureDisposition::Ok,
    );
    let pp_final = vec![
        mk_pp(PpTokenKind::Word, "X@OPTIONS1", SpacingHint::Space),
        mk_pp(PpTokenKind::Word, "DECIMAL-POINT", SpacingHint::Newline),
        mk_pp(PpTokenKind::Word, "COMMA", SpacingHint::Space),
        mk_pp(PpTokenKind::Word, "1", SpacingHint::Space),
        mk_pp(PpTokenKind::SeparatorPunct, ",", SpacingHint::Tight),
        mk_pp(PpTokenKind::Word, "-2", SpacingHint::Tight),
        mk_pp(PpTokenKind::StringLiteral, r#""a""#, SpacingHint::Newline),
        mk_pp(PpTokenKind::Word, "65", SpacingHint::Tight),
        mk_pp(PpTokenKind::SeparatorPunct, ";", SpacingHint::Tight),
        mk_pp(PpTokenKind::StringLiteral, "'x'", SpacingHint::Space),
    ];
    let _ignored = lex_tokens(&pp_final, eof_sp, &gcos, &mut interner, &mut sink)?;

    let _ignored = parse_with(
        "      $SET ADDSYN 'STOP' = 'MYSTOP' REMOVE 'MYSTOP'\n       IDENTIFICATION DIVISION.\n       PROGRAM-ID. WD3.\n",
        SourceFormat::Fixed,
        &gnu,
    )?;

    let mem = InMemoryCopybookResolver::new();
    let mut sd_sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let mut sm = SourceMap::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &gnu,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let sd_unit = preprocess_source_file(
        "sd4.cob",
        Path::new("."),
        "PROGRAM-ID. SD4.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC X.\nSTDCALL PROCEDURE DIVISION.\nIF X = 'A' NEXT SENTENCE END-IF.\nEXAMINE X TALLYING ALL X(1 + 2).\n",
        &pp_cfg,
        &mut sm,
        &mut sd_sink,
    )?;
    let _ignored = parse_preprocessed_unit(&sd_unit, &gnu, &mut interner, &mut sd_sink)?;
    Ok(())
}

/// Closes non-EOF token slices and `ACU`/`GNU` data division tail branches.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_non_eof_slices_and_acu_data_tail() -> Result<()> {
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 512);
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
    let lp = Token {
        kind: TokenKind::LParen,
        span: eof_sp,
    };
    for raw_toks in [
        vec![mk_w(&mut interner, "PROGRAM-ID")?, dot.clone(), dot.clone()],
        vec![
            mk_w(&mut interner, "PROGRAM-ID")?,
            dot.clone(),
            mk_w(&mut interner, "NT1")?,
            dot.clone(),
            mk_w(&mut interner, "PROCEDURE")?,
            mk_w(&mut interner, "DIVISION")?,
            dot.clone(),
            mk_w(&mut interner, "MOVE")?,
            mk_w(&mut interner, "FUNCTION")?,
            mk_w(&mut interner, "SIN")?,
            lp.clone(),
            mk_w(&mut interner, "X")?,
        ],
        vec![
            mk_w(&mut interner, "PROGRAM-ID")?,
            dot.clone(),
            mk_w(&mut interner, "NT2")?,
            dot.clone(),
            mk_w(&mut interner, "PROCEDURE")?,
            mk_w(&mut interner, "DIVISION")?,
            dot.clone(),
            mk_w(&mut interner, "EVALUATE")?,
            mk_w(&mut interner, "X")?,
            mk_w(&mut interner, "WHEN")?,
        ],
        vec![
            mk_w(&mut interner, "PROGRAM-ID")?,
            dot.clone(),
            mk_w(&mut interner, "NT3")?,
            dot.clone(),
            mk_w(&mut interner, "PROCEDURE")?,
            mk_w(&mut interner, "DIVISION")?,
            dot.clone(),
            mk_w(&mut interner, "EVALUATE")?,
            mk_w(&mut interner, "X")?,
            mk_w(&mut interner, "WHEN")?,
            mk_w(&mut interner, "Y")?,
        ],
        vec![
            mk_w(&mut interner, "PROGRAM-ID")?,
            dot.clone(),
            mk_w(&mut interner, "NT4")?,
            dot.clone(),
            mk_w(&mut interner, "PROCEDURE")?,
            mk_w(&mut interner, "DIVISION")?,
            dot.clone(),
            mk_w(&mut interner, "DISPLAY")?,
            lp.clone(),
            mk_w(&mut interner, "X")?,
        ],
        vec![
            mk_w(&mut interner, "PROGRAM-ID")?,
            dot.clone(),
            mk_w(&mut interner, "NT5")?,
            dot.clone(),
            mk_w(&mut interner, "PROCEDURE")?,
            mk_w(&mut interner, "DIVISION")?,
            dot,
            mk_w(&mut interner, "PERFORM")?,
            mk_w(&mut interner, "X")?,
            lp,
            mk_w(&mut interner, "Y")?,
        ],
    ] {
        let _ignored = parse_tokens(&raw_toks, eof_sp, &gnu, &mut interner, &mut sink)?;
    }
    Ok(())
}

/// Closes unreserved `FILLER` and malformed division/section headers in `CF1`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_cf1_unreserved_filler_and_division_headers() -> Result<()> {
    let mut no_filler = DialectConfig::for_dialect(Dialect::Gnu);
    no_filler
        .explicit_not_reserved_words
        .insert(String::from("FILLER"));
    let _ignored = parse_with(
        r"IDENTIFICATION FOO.
PROGRAM-ID. CF1.
IDENTIFICATION FOO.
OPTIONS. .
ENVIRONMENT DIVISION.
CONFIGURATION FOO.
INPUT-OUTPUT FOO.
FILE-CONTROL.
    SELECT F1 ASSIGN TO 'f1' RELATIVE RECORD.
I-O-CONTROL.
    MULTIPLE FILE TAPE CONTAINS F1 POSITION 1 123.
DATA DIVISION.
WORKING-STORAGE FOO.
WORKING-STORAGE SECTION.
78 K-STR VALUE 'ABC'.
78 K-EMP VALUE .
01 FILLER PIC X
01 A1 PIC X
SCREEN SECTION.
01 SC-EMP.
",
        SourceFormat::Free,
        &no_filler,
    )?;
    Ok(())
}

/// Closes ACU handle/occurs/validation and report/screen/statement tail branches.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_acu_and_report_screen_stmt_tail() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut acu = DialectConfig::for_dialect(Dialect::Acu);
    acu.reserved_words.insert(String::from("BINARY-LONG"));
    let _ignored = parse_with(
        r"IDENTIFICATION DIVISION.
PROGRAM-ID. ACU2.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO 'f1'.
DATA DIVISION.
FILE SECTION.
FD F1 LABEL RECORDS STANDARD VALUE OF ID 'X' BLOCK CONTAINS 1 DATA RECORDS R1.
01 R1 PIC X.
WORKING-STORAGE SECTION.
01 H-BARE HANDLE.
01 HANDLE OF THREAD.
01 BL USAGE BINARY-LONG.
01 LW PIC X VALUE LENGTH.
01 O-HUGE OCCURS 99999999999 PIC X.
01 O-UNKN OCCURS UNKNOWN-SYM PIC X.
01 P88 PIC 9.
   88 VALID VALUE 1.
   88 C88 VALUE 2 WHEN SET TO FALSE 0.
   88 C89 INVALID WHEN P88 = 9 VALUE 3.
01 VD1 DESTINATION H-BARE DEFAULT NONE PIC X.
01 VD2 DESTINATION H-BARE PIC X.
",
        SourceFormat::Free,
        &acu,
    )?;
    let _ignored = parse_with(
        "PROGRAM-ID. FDR.\nDATA DIVISION.\nFILE SECTION.\nFD F1 REPORT IS",
        SourceFormat::Free,
        &gnu,
    )?;
    Ok(())
}

/// Closes final `RSF2` report, screen, and statement tail branches.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_rsf2_report_screen_stmt_tail() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = parse_with(
        r"IDENTIFICATION DIVISION.
PROGRAM-ID. RSF2.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X(8).
01 Y PIC X(8).
01 N PIC 99.
01 IS-SPECIAL PIC 9(4) IS SPECIAL-NAMES CURSOR.
REPORT SECTION.
RD R1 PAGE 80 COLUMNS PAGE 90 COLUMNS.
RD R2 PAGE 60 LINES 80 COLUMNS 90 COLUMNS.
RD R3 PAGE WS-C COLUMNS PAGE WS-D COLUMNS.
RD R4 PAGE LINE LIMIT 80.
RD R5 PAGE 60 LINES LINE LIMIT 80.
RD R6 PAGE WS-C.
RD R7 LINE LIMIT .
RD R8 LINE LIMIT 123X.
RD R9 COL LIMIT .
RD R10 HEADING .
01 G1 TYPE DETAIL NEXT GROUP +999999999999 LINE +999999999999 LINE -2 LINE 1.5
    COLUMN +999999999999, 5 RIGHT, LEFT, -2, 1.5 PIC X(4) VALUE 123 VALUE + PRESENT AFTER NEW .
   05 F1 OCCURS 2 PIC X STEP 1 VARYING V1 FROM +1 BY -1 SOURCE X SUM N RESET ON .
   05 F2 PIC X SOURCE X PRESENT AFTER NEW X .
   05 F3 PICTURE X USAGE 123.
SCREEN SECTION.
100 BAD-LVL.
+ .
01 S1.
   05 COMP-X.
   05 PICTURE X VALUES + .
   05 LINE 1 COLUMN 1 FROM ZERO FROM (N + 1) TO (N).
   05 PROMPT SPACE.
   05 PROMPT HIGHLIGHT.
   05 SCROLL 2 LINES.
   05 SCROLL HIGHLIGHT.
   05 LINE .
   05 LINE +999999999999.
PROCEDURE DIVISION.
P1.
    DISPLAY X (1, 2) Y.
    DISPLAY (, 2) X ((1, 2), 3) Y.
    DISPLAY HIGHLIGHT X HIGHLIGHT UPON CRT Y UPON CRT NO ADVANCING.
    DISPLAY X UPON .
    DISPLAY X WITH ADVANCING.
    DISPLAY X UPON CRT ON EXCEPTION CONTINUE END-DISPLAY.
    DISPLAY X UPON CRT NOT ON EXCEPTION CONTINUE END-DISPLAY.
    DISPLAY X LINE HIGHLIGHT.
    ACCEPT X (, 2) END-ACCEPT.
    ACCEPT (1, ) X ON ESCAPE CONTINUE NOT ON ESCAPE CONTINUE END-ACCEPT.
",
        SourceFormat::Free,
        &gnu,
    )?;
    Ok(())
}

/// Closes final `RSF3` statement recovery and verb boundary branches.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_rsf3_stmt_tail() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = parse_with(
        r"IDENTIFICATION DIVISION.
PROGRAM-ID. RSF3.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN 'f1'.
DATA DIVISION.
FILE SECTION.
FD F1.
01 R1 PIC X(8).
WORKING-STORAGE SECTION.
01 X PIC X(8).
01 Y PIC X(8).
01 N PIC 99.
PROCEDURE DIVISION.
P1.
    END-IF.
    READY FOO.
    TITLE 'H'.
    ALLOCATE 16 CHARACTERS.
    CALL 'c' WITH C LINKAGE.
    CLOSE F1 WITH .
    ENTRY 'e' USING BY VALUE OMITTED, X.
    EVALUATE N ALSO X WHEN 1 OR 2 ALSO 'A' OR 'B' OR 'C' CONTINUE WHEN + END-EVALUATE.
    EVALUATE N = 1 WHEN 1 DISPLAY 'A' END-EVALUATE.
    EVALUATE N WHEN (1 = 1) OR (2 = 2) CONTINUE WHEN 1 MOVE 1 TO N END-EVALUATE.
    EXHIBIT NAMED .
    INITIALIZE X REPLACING 123 BY 'A'.
    INSPECT X TALLYING N FOR CHARACTERS FOR ALL 'A'.
    INSPECT X TALLYING N FOR .
    OPEN EXCLUSIVE INPUT F1, OUTPUT F1.
    OPEN INPUT F1 WITH NO.
    PERFORM X(1:1) TIMES CONTINUE END-PERFORM.
    READ F1 LOCK.
    READ F1 ADVANCING.
    READ F1 RETRY 2 SECONDS END-READ.
    SET X TO TRUE.
    STRING 'A' INTO X.
    IF + = 1 CONTINUE END-IF
    UNSTRING X INTO Y.
    UNSTRING 'A' DELIMITED BY ',' INTO Y.
    UNSTRING (X(1:N)) DELIMITED BY ',' INTO Y.
    UNSTRING (X(1:2) & Y) DELIMITED BY ',' INTO Y.
    UNSTRING FUNCTION CURRENT-DATE DELIMITED BY ',' INTO Y.
    XML PARSE X RETURNING X PROCESSING PROCEDURE P1 THRU P2 END-XML.
    XML GENERATE X FROM Y NAME OF Y IS 'y' END-XML.
    XML GENERATE X FROM Y SUPPRESS EVERY NUMERIC WHEN ZERO END-XML.
    XML GENERATE X FROM Y SUPPRESS WHEN 123 END-XML.
    JSON GENERATE X FROM Y NAME OF Y IS 'y' MOVE 1 TO N.
P2.
    XML GENERATE X FROM Y NAME OF Y IS 'y'
P3.
    WRITE R1 INVALID KEY CONTINUE END-WRITE.
    WRITE R1 NOT INVALID KEY CONTINUE END-WRITE.
    RECEIVE X MESSAGE INTO Y NO DATA .
    RECEIVE X MESSAGE INTO Y NO DATA MOVE 1 TO N WITH DATA MOVE 2 TO N.
    SEND X FROM Y.
",
        SourceFormat::Free,
        &gnu,
    )?;
    Ok(())
}

/// Closes `REPORT SECTION` and `SCREEN SECTION` trailing separator-before-EOF / section-boundary branches.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn close_report_screen_trailing_comma_boundaries() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    for sec_eof in [
        "DATA DIVISION.\nREPORT SECTION. ,",
        "DATA DIVISION.\nREPORT SECTION. , SCREEN SECTION.",
        "DATA DIVISION.\nREPORT SECTION. , PROCEDURE DIVISION.",
        "DATA DIVISION.\nREPORT SECTION. RD R1. ,",
        "DATA DIVISION.\nREPORT SECTION. RD R1. , RD R2.",
        "DATA DIVISION.\nREPORT SECTION. RD R1. , SCREEN SECTION.",
        "DATA DIVISION.\nREPORT SECTION. RD R1. , PROCEDURE DIVISION.",
        "DATA DIVISION.\nSCREEN SECTION. ,",
        "DATA DIVISION.\nSCREEN SECTION. , REPORT SECTION.",
        "DATA DIVISION.\nSCREEN SECTION. , PROCEDURE DIVISION.",
    ] {
        let _ignored = parse_with(sec_eof, SourceFormat::Free, &gnu)?;
    }
    Ok(())
}
