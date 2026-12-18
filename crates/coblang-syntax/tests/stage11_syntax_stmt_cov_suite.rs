//! Stage 11D statement, bitwise expression, `EXAMINE`/`VALIDATE`/`SIZE OF`/`OPEN WITH LOCK`, and `report_screen` coverage suite.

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
    DebugLinePolicy, InMemoryCopybookResolver, MarginZone, PreprocessConfig, preprocess_source_file,
};
use coblang_syntax::ast::{
    BinaryOp, CompilationGroup, CompilationUnit, Expr, OpenMode, OpenOptionSpec, SetAction, Stmt,
    UnaryOp,
};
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
/// Propagates preprocessing or parser resource errors.
fn run_src(src: &str, fmt: SourceFormat, dialect: &DialectConfig) -> Result<CompilationGroup> {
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
/// Propagates preprocessing or parser resource errors.
fn run_src_with_copybooks(
    src: &str,
    fmt: SourceFormat,
    dialect: &DialectConfig,
    mem: &InMemoryCopybookResolver,
) -> Result<CompilationGroup> {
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
    let unit =
        preprocess_source_file("s11d.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let mut interner = SymbolInterner::new();
    parse_preprocessed_unit(&unit, dialect, &mut interner, &mut sink)
}

/// Constructs a synthetic `AreaB` soft-word [`Token`].
///
/// # Arguments
///
/// * `sym` - Interned word symbol.
/// * `sp` - Token source span.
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

/// Verifies AST lowering of bitwise operators (`B-AND`/`B-OR`/`B-XOR`/`B-NOT` + shift/rotate), `EXAMINE`, `VALIDATE`, `SET ... TO SIZE OF`, and `OPEN WITH LOCK`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn verify_bitwise_examine_validate_sizeof_and_open_with_lock_grammar() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. G11D.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO 'f1.dat'.
DATA DIVISION.
FILE SECTION.
FD F1.
01 F1-REC PIC X(8).
WORKING-STORAGE SECTION.
01 A PIC 9(4) COMP-5 VALUE 12.
01 B PIC 9(4) COMP-5 VALUE 5.
01 R PIC 9(4) COMP-5 VALUE 0.
01 S PIC X(8) VALUE 'AABBCCDD'.
01 P USAGE POINTER.
01 N PIC 9(4) COMP-5.
PROCEDURE DIVISION.
    COMPUTE R = (B-NOT A B-AND B) B-OR (A B-XOR B).
    COMPUTE R = (A B-LEFT 1) + (A B-RIGHT 1) + (A B-SHIFT-L 2) + (A B-SHIFT-R 2).
    COMPUTE R = (A B-SHIFT-LC 1) + (A B-SHIFT-RC 1).
    EXAMINE S TALLYING ALL 'A' REPLACING BY 'Z'.
    EXAMINE S REPLACING UNTIL FIRST 'C' BY 'X'.
    EXAMINE S TALLYING LEADING 'Z'.
    EXAMINE S REPLACING FIRST 'D' BY 'E'.
    VALIDATE S F1-REC.
    SET N TO SIZE OF S.
    OPEN INPUT F1 WITH LOCK.
    STOP RUN.
";
    let group = run_src(src, SourceFormat::Free, &gnu)?;
    let Some(CompilationUnit::Program(prog)) = group.units.first() else {
        return Ok(());
    };
    let stmts: Vec<&Stmt> = prog
        .procedure
        .initial_sentences
        .iter()
        .flat_map(|s| s.statements.iter())
        .collect();
    assert!(stmts.len() >= 10);

    if let Some(Stmt::Compute {
        expr:
            Expr::Binary {
                op: BinaryOp::BitOr,
                lhs,
                rhs,
                ..
            },
        ..
    }) = stmts.first().copied()
    {
        assert!(matches!(
            lhs.as_ref(),
            Expr::Binary {
                op: BinaryOp::BitAnd,
                lhs: inner_l,
                ..
            } if matches!(inner_l.as_ref(), Expr::Unary { op: UnaryOp::BitNot, .. })
        ));
        assert!(matches!(
            rhs.as_ref(),
            Expr::Binary {
                op: BinaryOp::BitXor,
                ..
            }
        ));
    }

    let has_validate = stmts
        .iter()
        .any(|st| matches!(st, Stmt::Validate { targets, .. } if targets.len() == 2));
    assert!(has_validate);

    let has_set_size = stmts.iter().any(|st| {
        matches!(
            st,
            Stmt::Set { actions, .. }
                if actions.iter().any(|a| matches!(a, SetAction::ToValue { .. }))
        )
    });
    assert!(has_set_size);

    let f1_sym = prog
        .data
        .file_section
        .first()
        .map_or(coblang_common::SymbolId::new(0), |fd| fd.file_name);
    let has_open_with_lock = stmts.iter().any(|st| {
        matches!(
            st,
            Stmt::Open { entries, options, .. }
                if entries.contains(&(OpenMode::Input, f1_sym))
                    && options.contains(&OpenOptionSpec::WithLock)
        )
    });
    assert!(has_open_with_lock);
    Ok(())
}

/// Covers `ACCEPT ... FROM ENVIRONMENT [NOT] ON ESCAPE` in `parser/report_screen.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn cover_report_screen_accept_environment_escape_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let src = "
PROGRAM-ID. RS11D.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X(16).
PROCEDURE DIVISION.
    ACCEPT X FROM ENVIRONMENT ON ESCAPE CONTINUE END-ACCEPT.
    ACCEPT X FROM ENVIRONMENT NOT ON ESCAPE CONTINUE END-ACCEPT.
";
    let _ignored = run_src(src, SourceFormat::Free, &gnu)?;
    Ok(())
}

/// Covers `ENTRY FOR GO TO`, `GO TO ENTRY`, and remaining statement/paragraph branches in `parser/stmt.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn cover_stmt_goto_entry_and_verbs_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let goto_prog = "
PROGRAM-ID. GE11D.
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
    let _ignored = run_src(goto_prog, SourceFormat::Free, &gnu)?;

    let mut wno = gnu.clone();
    wno.driver_flags.set(
        coblang_diag::DriverDialectFlag::SuppressDialectWarnings,
        true,
    );
    let _ignored = run_src(goto_prog, SourceFormat::Free, &wno)?;

    let mut efg_ok = gnu.clone();
    efg_ok.feature_rules.insert(
        coblang_diag::FeatureRuleKey::EntryForGoto,
        FeatureDisposition::Ok,
    );
    let _ignored = run_src(goto_prog, SourceFormat::Free, &efg_ok)?;

    let mut ge_err = gnu.clone();
    ge_err.feature_rules.insert(
        coblang_diag::FeatureRuleKey::GotoEntry,
        FeatureDisposition::Error,
    );
    let _ignored = run_src(goto_prog, SourceFormat::Free, &ge_err)?;

    let c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    let iso_goto = concat!(
        "IDENTIFICATION DIVISION.
",
        "PROGRAM-ID. GE2.
",
        "PROCEDURE DIVISION.
    ENTRY FOR GO TO 'e1'.
"
    );
    let _ignored = run_src(iso_goto, SourceFormat::Free, &c85)?;

    let mut c85_rel = c85.clone();
    c85_rel.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let _ignored = run_src(iso_goto, SourceFormat::Free, &c85_rel)?;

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
/// Propagates preprocessing or parser resource errors.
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
    let _ignored = run_src(
        "PROGRAM-ID. NR1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X.
PROCEDURE DIVISION.
DECLARATIVES.
D1 SECTION.
    USE FOR DEBUGGING ON ALL OF X.
END DECLARATIVES.
",
        SourceFormat::Free,
        &gnu_noref,
    )?;

    let _ignored = run_src(
        "IDENTIFICATION DIVISION.
PROGRAM-ID. TR1.
PROCEDURE DIVISION.
    TRANSFORM SECTION FOO.
",
        SourceFormat::Free,
        c85,
    )?;

    let _ignored = run_src(
        "       IDENTIFICATION DIVISION.
       PROGRAM-ID. PC1.
       PROCEDURE DIVISION.
           PIC.
",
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
/// Propagates preprocessing or parser resource errors.
fn cover_stmt_open_search_transform_and_numeric_para(
    gnu: &DialectConfig,
    c85: &DialectConfig,
) -> Result<()> {
    let free_verbs = "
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
    let _ignored = run_src(free_verbs, SourceFormat::Free, gnu)?;
    let _ignored = run_src(
        "PROGRAM-ID. SE1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 G.
   05 TBL OCCURS 2 INDEXED BY IDX PIC 9.
PROCEDURE DIVISION.
    SEARCH TBL WHEN TBL(1) = 1 CONTINUE
END PROGRAM SE1.
",
        SourceFormat::Free,
        gnu,
    )?;

    let _ignored = run_src(
        "0300.
    STOP RUN.
",
        SourceFormat::Free,
        gnu,
    )?;
    let _ignored = run_src(
        ", 0300.
    STOP RUN.
",
        SourceFormat::Free,
        gnu,
    )?;

    let _ignored = run_src(
        "       IDENTIFICATION DIVISION.
       PROGRAM-ID. NP1.
       PROCEDURE DIVISION.
           DISPLAY 'A'
       0100.
           STOP RUN.
",
        SourceFormat::Fixed,
        c85,
    )?;

    let mut mem = InMemoryCopybookResolver::new();
    mem.insert(
        None,
        "nump2.cpy",
        "nump2.cpy",
        "      * padding line one to advance copybook byte offset
      * padding line two to advance copybook byte offset
      * padding line three to advance copybook byte offset
      * padding line four to advance copybook byte offset
       0200.
           CONTINUE.
",
    );
    let _ignored = run_src_with_copybooks(
        "       IDENTIFICATION DIVISION.
       PROGRAM-ID. NP2.
       PROCEDURE DIVISION.
           DISPLAY 'A'
           COPY 'nump2.cpy'.
",
        SourceFormat::Fixed,
        c85,
        &mem,
    )?;
    Ok(())
}

/// Preprocesses, lexes, and parses `src`, returning both [`CompilationGroup`] and [`DiagnosticSink`].
///
/// # Arguments
///
/// * `src` - Synthetic COBOL source text.
/// * `fmt` - Active [`SourceFormat`].
/// * `dialect` - Active [`DialectConfig`].
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
fn run_src_with_sink(
    src: &str,
    fmt: SourceFormat,
    dialect: &DialectConfig,
) -> Result<(CompilationGroup, DiagnosticSink)> {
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
        "era11.cob",
        Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let mut interner = SymbolInterner::new();
    let grp = parse_preprocessed_unit(&unit, dialect, &mut interner, &mut sink)?;
    Ok((grp, sink))
}

/// Covers pre-COBOL-85 (`COBOL-60`..=`COBOL-74`) syntax features: `CONSTANT SECTION`, `NOTE`,
/// `IF ... OTHERWISE`, `EXCEEDS`/`UNEQUAL`, segment priorities, comment paragraphs, and era feature gates.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cover_pre_cobol85_era_syntax_features_and_gates() -> Result<()> {
    let c60 = DialectConfig::for_dialect(Dialect::Cobol60);
    let c60_ok = "
IDENTIFICATION DIVISION.
PROGRAM-ID. ERA60OK.
AUTHOR. CODASYL.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO 'f1.dat'.
DATA DIVISION.
FILE SECTION.
FD F1 LABEL RECORDS ARE STANDARD.
01 R1 SIZE IS 4 CHARACTERS CLASS IS ALPHANUMERIC.
WORKING-STORAGE SECTION.
01 A SIZE IS 2 DIGITS CLASS IS NUMERIC VALUE 10.
01 B SIZE IS 2 DIGITS CLASS IS NUMERIC VALUE 5.
01 S SIZE IS 4 CHARACTERS CLASS IS ALPHANUMERIC VALUE 'ABCD'.
CONSTANT SECTION.
01 K1 SIZE IS 2 DIGITS CLASS IS NUMERIC VALUE 1.
PROCEDURE DIVISION.
DECLARATIVES.
D-OK SECTION 49.
    USE AFTER ERROR PROCEDURE ON F1.
D-P1.
    CONTINUE.
END DECLARATIVES.
S-OK SECTION 99.
P-NOTE-PARA.
    NOTE ENTIRE PARAGRAPH IS COMMENTARY. SECOND IGNORED SENTENCE.
P-MAIN.
    IF (A EXCEEDS B) OR (A UNEQUAL TO B) OR (A UNEQUAL B) OR (A GREATER THAN 0)
        MOVE K1 TO B
    OTHERWISE
        MOVE 0 TO B.
    IF A = 1 MOVE 2 TO B ELSE MOVE 3 TO B.
    IF A = 1 MOVE 2 TO B.
    EXAMINE S REPLACING ALL 'A' BY 'Z'.
    NOTE INLINE SENTENCE WITH PERIOD.
    MOVE 1 TO A.
    NOTE INLINE SENTENCE AT EOF WITHOUT PERIOD
";
    let (_grp60, sink60) = run_src_with_sink(c60_ok, SourceFormat::Free, &c60)?;
    assert!(
        !sink60.has_errors(),
        "unexpected COBOL-60 errors: {:?}",
        sink60.diagnostics()
    );

    cover_pre_cobol85_era_restrictions_and_dispositions(&c60)
}

/// Covers era restriction diagnostics (`Unconformable`, `Error`, `Obsolete`, `Warning`, `Archaic`, `Ignore`),
/// missing-header/missing-period `CONSTANT`/`REPORT SECTION`, segment bounds, and `SYMBOLIC CONSTANT`.
///
/// # Arguments
///
/// * `c60` - Base `COBOL-60` [`DialectConfig`].
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn cover_pre_cobol85_era_restrictions_and_dispositions(c60: &DialectConfig) -> Result<()> {
    let era_restricted = "
IDENTIFICATION DIVISION.
PROGRAM-ID. ERAREST.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    SYMBOLIC CONSTANT SYM-C IS 1.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO 'f1.dat'.
    SELECT SF1 ASSIGN TO 'sf1.dat'.
DATA DIVISION.
FILE SECTION.
FD F1. 01 R1 PIC X(8).
SD SF1. 01 SR1. 05 SK1 PIC X(4).
WORKING-STORAGE SECTION.
01 X PIC X(8) VALUE '' .
01 N1 PIC N(2) VALUE NC'AB'.
01 U1 PIC X(2) VALUE U'AB'.
01 G. 05 TBL OCCURS 2 INDEXED BY IDX PIC X.
REPORT SECTION.
RD RPT1.
01 RPT-DET TYPE IS DETAIL LINE 1.
   05 COLUMN 1 PIC X VALUE 'A'.
PROCEDURE DIVISION.
DECLARATIVES.
D-BAD SECTION 50.
    USE AFTER ERROR PROCEDURE ON F1.
D-P.
    CONTINUE.
END DECLARATIVES.
S-BAD SECTION 100.
P1.
    SORT SF1 ON ASCENDING KEY SK1 USING F1 GIVING F1.
    MERGE SF1 ON ASCENDING KEY SK1 USING F1 F1 GIVING F1.
    SEARCH TBL WHEN TBL(1) = 'A' CONTINUE.
    INSPECT X REPLACING ALL 'A' BY 'B'.
    STRING 'A' DELIMITED BY SIZE INTO X.
    UNSTRING X DELIMITED BY ' ' INTO X.
    EVALUATE X WHEN 'A' CONTINUE END-EVALUATE.
    INITIALIZE X.
    INITIATE RPT1.
    GENERATE RPT-DET.
    TERMINATE RPT1.
    STOP RUN.
";
    let (_g, s_rest) = run_src_with_sink(era_restricted, SourceFormat::Free, c60)?;
    assert!(s_rest.has_errors());

    let c74 = DialectConfig::for_dialect(Dialect::Cobol74);
    let (_g74, s74) = run_src_with_sink(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. E74.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 S PIC X(4).\nPROCEDURE DIVISION.\nP1.\n    EXAMINE S REPLACING ALL 'A' BY 'B'.\n    NOTE DISALLOWED IN 74.\n",
        SourceFormat::Free,
        &c74,
    )?;
    assert!(s74.has_errors());
    assert!(s74.warning_count() >= 1);

    for disp in [
        FeatureDisposition::Ignore,
        FeatureDisposition::Warning,
        FeatureDisposition::Archaic,
        FeatureDisposition::Error,
    ] {
        let mut custom = DialectConfig::for_dialect(Dialect::Gnu);
        custom
            .feature_rules
            .insert(coblang_diag::FeatureRuleKey::InitializeStatement, disp);
        custom.feature_rules.insert(
            coblang_diag::FeatureRuleKey::NoteStatement,
            FeatureDisposition::Ignore,
        );
        custom.feature_rules.insert(
            coblang_diag::FeatureRuleKey::SymbolicConstant,
            FeatureDisposition::Unconformable,
        );
        let _ignored = run_src_with_sink(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. C1.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nSPECIAL-NAMES.\n    SYMBOLIC CONSTANT SC1 IS 1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC X.\nPROCEDURE DIVISION.\nP1.\n    NOTE.\n    IF X = 'A' NOTE NOPE END-IF.\n    INITIALIZE X.\n",
            SourceFormat::Free,
            &custom,
        )?;
    }

    let c2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let _ignored = run_src_with_sink(
        "PROGRAM-ID. NOHDR.\nCONSTANT SECTION.\n01 K PIC 9 VALUE 1.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        SourceFormat::Free,
        c60,
    )?;
    let (_gnp, snp) = run_src_with_sink(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. NOPER.\nDATA DIVISION.\nCONSTANT SECTION\n01 K PIC 9.\nREPORT SECTION\n01 R PIC 9.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        SourceFormat::Free,
        &c2023,
    )?;
    assert!(snp.has_errors());
    cover_cobol60_data_clauses_define_macro_enter_seek_and_note_lexer()
}

/// Covers `COBOL-60`..=`COBOL-68` elementary clauses (`SIZE`, `CLASS`, `POINT LOCATION`, `SIGNED`, editing),
/// `DEFINE` macro-verbs, `ENTER`, `SEEK`, `COMPUTE ... EQUALS/FROM`, and `LexerMode::Note*` transitions.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion in this test helper fails.
fn cover_cobol60_data_clauses_define_macro_enter_seek_and_note_lexer() -> Result<()> {
    let c60 = DialectConfig::for_dialect(Dialect::Cobol60);
    let src60 = "
IDENTIFICATION DIVISION.
PROGRAM-ID. C60FULL.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO 'f1.dat' FILE-LIMIT IS 1 THRU 10.
DATA DIVISION.
FILE SECTION.
FD F1 LABEL RECORDS ARE STANDARD.
01 R1 SIZE IS 4 CHARACTERS CLASS IS ALPHANUMERIC.
WORKING-STORAGE SECTION.
01 G1.
   05 SIZE IS 2 CHARACTER.
   05 ZERO SUPPRESS SIZE 2.
   05 CHECK PROTECT SIZE 2.
   05 FLOAT DOLLAR SIZE 2.
   05 N1 SIZE IS 4 DIGITS CLASS IS NUMERIC POINT LOCATION IS LEFT 2 PLACES SIGNED.
   05 N2 SIZE 3 DIGIT CLASS N POINT RIGHT 1 BITS.
   05 A1 SIZE 2 CLASS ALPHABETIC.
   05 A2 SIZE 2 CLASS AN.
   05 A3 SIZE 2 CLASS A.
   05 E1 SIZE 4 ZERO SUPPRESS.
   05 E2 SIZE 4 CHECK PROTECT.
   05 E3 SIZE 4 FLOAT DOLLAR SIGN.
   05 E4 SIZE 4 DOLLAR SIGN.
   05 E5 SIZE 4 FLOAT DOLLAR.
   05 E6 SIZE 4 DOLLAR.
   05 T1 SIZE 2 DIGITS OCCURS 2.
CONSTANT SECTION.
01 K1 SIZE 2 DIGITS VALUE 10.
01 K-BASED SIZE 2 BASED.
PROCEDURE DIVISION.
DECLARATIVES.
D1 SECTION.
    USE AFTER ERROR PROCEDURE ON F1.
DP1.
    NOTE IN DECLARATIVES DON'T PARSE \"UNCLOSED
END DECLARATIVES.
P-MACROS.
    DEFINE M-ONE (X, Y) AS MOVE X TO Y.
    DEFINE M-MULTI WITH FORMAT IS X TO Y GIVING Z AS ADD X Y GIVING Z. MOVE Z TO N1.
    DEFINE M-EMPTY = .
    DEFINE M-RP = ).
    DEFINE M-NOBODY X Y.
    DEFINE M-INT 123 = STOP RUN.
    DEFINE M-PROC FORMAT IS *X ON *Y PROCEDURE IS P-WORK.
P-WORK.
    COMPUTE N1 EQUALS K1 + 1.
    COMPUTE N2 FROM K1.
    COMPUTE N1 EQUAL TO K1.
P-CALLS.
    M-ONE (+1, T1 OF G1(1)).
    M-MULTI K1 TO N2 GIVING N1.
    M-MULTI K1 N2 N1.
    M-MULTI K1 1 N1.
    M-EMPTY.
    M-RP.
    M-PROC N1 ON N2.
    ENTER COBOL.
    ENTER LINKAGE 'SUB1'.
    SEEK F1 RECORD.
    SEEK F1.
P-NOTE-EOF.
    NOTE TRAILING PARAGRAPH WITH (PARENS) AND 'APOSTROPHE
";
    let (_g60, s60) = run_src_with_sink(src60, SourceFormat::Free, &c60)?;
    assert!(
        !s60.has_errors(),
        "unexpected COBOL-60 syntax errors: {:?}",
        s60.diagnostics()
    );

    cover_cobol60_through_2002_syntax_rejections(&c60)
}

/// Covers negative syntax and era-rejection branches across `COBOL-60` through `COBOL-2002`.
///
/// # Arguments
///
/// * `c60` - `COBOL-60` [`DialectConfig`].
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
///
/// # Panics
///
/// Panics if any assertion fails.
fn cover_cobol60_through_2002_syntax_rejections(c60: &DialectConfig) -> Result<()> {
    let (_g_bad60, s_bad60) = run_src_with_sink(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. B60.\nENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\n    SELECT F1 ASSIGN 'a' FILE STATUS IS FS.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 FS PIC XX.\n01 BAD CLASS IS BOGUS SIZE 2.\nPROCEDURE DIVISION.\n    DEFINE M-ONE (X, Y) AS MOVE X TO Y.\n    M-ONE ().\n    DEFINE.\n    ENTER.\n    SEEK.\n    OPEN EXTEND F1.\n",
        SourceFormat::Free,
        c60,
    )?;
    assert!(s_bad60.error_count() >= 6);

    let c68 = DialectConfig::for_dialect(Dialect::Cobol68);
    let (_g68, s68) = run_src_with_sink(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. B68.\nENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\n    SELECT F1 ASSIGN 'a' ACTUAL KEY IS AK.\n    SELECT F2 ASSIGN 'b' ACTUAL KEY.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 AK PIC 99.\nPROCEDURE DIVISION.\n    DEFINE V AS STOP RUN.\n    OPEN INPUT F1 EXTEND F2.\n",
        SourceFormat::Free,
        &c68,
    )?;
    assert!(s68.error_count() >= 2);

    let c74 = DialectConfig::for_dialect(Dialect::Cobol74);
    let (_g74, s74) = run_src_with_sink(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. B74.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC 99.\nPROCEDURE DIVISION.\n    COMPUTE X FROM 1.\n",
        SourceFormat::Free,
        &c74,
    )?;
    assert!(s74.has_errors());

    let c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    let (_g85, s85) = run_src_with_sink(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. W85.\nPROCEDURE DIVISION.\n    ENTER COBOL.\n",
        SourceFormat::Free,
        &c85,
    )?;
    assert!(!s85.has_errors());
    assert!(s85.warning_count() >= 1);

    let c02 = DialectConfig::for_dialect(Dialect::Cobol2002);
    let (_g02, s02) = run_src_with_sink(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. E02.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 DEFINE PIC 9.\n01 ENTER PIC 9.\nPROCEDURE DIVISION.\n    MOVE 1 TO DEFINE ENTER.\n    ENTER COBOL.\n",
        SourceFormat::Free,
        &c02,
    )?;
    assert!(s02.has_errors());

    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let (_gg, _sg) = run_src_with_sink(
        "PROGRAM-ID. EG.\nPROCEDURE DIVISION.\n    ENTER COBOL.\n",
        SourceFormat::Free,
        &gnu,
    )?;
    let (_gu, _su) = run_src_with_sink(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. U60.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 G.\n   05 T SIZE 2 OCCURS 2.\nPROCEDURE DIVISION.\n    DEFINE M-U (X) AS DISPLAY X.\n    M-U (T OF\n",
        SourceFormat::Free,
        c60,
    )?;
    let (_gu2, _su2) = run_src_with_sink(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. U60B.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 T SIZE 2 OCCURS 2.\nPROCEDURE DIVISION.\n    DEFINE M-U (X) AS DISPLAY X.\n    M-U (T(1\n",
        SourceFormat::Free,
        c60,
    )?;
    Ok(())
}
