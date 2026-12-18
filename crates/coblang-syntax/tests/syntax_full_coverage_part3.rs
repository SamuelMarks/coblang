//! Targeted 100% function, line, and branch coverage tests for `parser/stmt.rs`.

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
    run_src_with_copybooks(src, fmt, dialect, &mem)
}

/// Preprocesses, lexes, and parses `src` with custom `mem` copybooks under `fmt` and `dialect`.
///
/// # Arguments
///
/// * `src` - Synthetic COBOL source code.
/// * `fmt` - Source reference format.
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
    let unit = preprocess_source_file("p3.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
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

/// Covers `DECLARATIVES`, stray tokens/verbs, `PIC`, `TRANSFORM`, `MOVE`/`STOP` section headers, and `INSPECT` lookahead.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn cover_stmt_declaratives_invalid_verbs_and_transform() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let acu = DialectConfig::for_dialect(Dialect::Acu);

    run_src(
        "PROGRAM-ID. ST1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC X.\nPROCEDURE DIVISION.\nDECLARATIVES.\nD1 SECTION.\n    USE FOR DEBUGGING ON ALL OF X.\nEND DECLARATIVES.\n",
        SourceFormat::Free,
        &acu,
    )?;
    let mut acu_er = acu.clone();
    acu_er
        .explicit_reserved_words
        .insert(String::from("REFERENCES"));
    run_src(
        "PROGRAM-ID. ST2.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC X.\nPROCEDURE DIVISION.\nDECLARATIVES.\nD1 SECTION.\n    USE FOR DEBUGGING ON ALL REFERENCES OF X.\nEND DECLARATIVES.\n",
        SourceFormat::Free,
        &acu_er,
    )?;
    let mut acu_reserved = acu;
    acu_reserved
        .reserved_words
        .insert(String::from("REFERENCES"));
    run_src(
        "PROGRAM-ID. ST3.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC X.\nPROCEDURE DIVISION.\nDECLARATIVES.\nD1 SECTION.\n    USE FOR DEBUGGING ON ALL REFERENCES OF X.\nEND DECLARATIVES.\n",
        SourceFormat::Free,
        &acu_reserved,
    )?;

    run_src(
        "IDENTIFICATION DIVISION.
PROGRAM-ID. ST4.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X(8).
01 GRP.
   05 SIN PIC X(4).
   05 C2 PIC 99 OCCURS 3.
01 C1 PIC 99.
PROCEDURE DIVISION.
    * .
    / .
    < .
    = .
    > .
    - .
    1.5 .
    : PIC X .
    PIC (9).
    PIC \x07.
    PIC X.
    PIC.
    TRANSFORM X CHARACTERS FROM 'a' TO 'b'.
    TRANSFORM FUNCTION LOWER-CASE('A') FROM 'a' TO 'b'.
    TRANSFORM TRIM('a') FROM 'a' TO 'b'.
    TRANSFORM SIN IN GRP FROM 'a' TO 'b'.
    TRANSFORM SIN OF GRP FROM 'a' TO 'b'.
    TRANSFORM 'lit' FROM 'a' TO 'b'.
    INSPECT X TALLYING C1 FOR ALL 'A' 'B' C2 IN GRP(1 + (2)) FOR ALL 'C'.
    INSPECT X TALLYING C1 FOR ALL 'A' C2(1
",
        SourceFormat::Free,
        &gnu,
    )?;

    cover_stmt_invalid_verb_and_token_slices(&gnu)?;
    Ok(())
}

/// Covers `recover_invalid_stmt_verb` under `Cobol85` and slice-EOF token streams in `stmt.rs`.
///
/// # Arguments
///
/// * `gnu` - Base `GnuCOBOL` [`DialectConfig`].
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
fn cover_stmt_invalid_verb_and_token_slices(gnu: &DialectConfig) -> Result<()> {
    let c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    run_src(
        "IDENTIFICATION DIVISION.
PROGRAM-ID. IV1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X.
PROCEDURE DIVISION.
    DESTROY X.
    TRANSFORM 1.5.
    TRANSFORM +.
    TRANSFORM SECTION.
    IF 1 = 1 TRANSFORM X END-IF.
",
        SourceFormat::Free,
        &c85,
    )?;

    let mut c85_tr = c85.clone();
    c85_tr
        .explicit_reserved_words
        .insert(String::from("TRANSFORM"));
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. IV2.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC X(4).\nPROCEDURE DIVISION.\n    TRANSFORM X FROM 'a' TO 'b'.\n",
        SourceFormat::Free,
        &c85_tr,
    )?;

    let mut unres_stop = gnu.clone();
    unres_stop
        .explicit_not_reserved_words
        .insert(String::from("STOP"));
    run_src(
        "PROGRAM-ID. IV3.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        SourceFormat::Free,
        &unres_stop,
    )?;

    cover_stmt_raw_token_slices(gnu, &c85)
}

/// Covers raw slice-EOF token streams in `stmt.rs`.
///
/// # Arguments
///
/// * `gnu` - Base `GnuCOBOL` [`DialectConfig`].
/// * `c85` - Strict COBOL-85 [`DialectConfig`].
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
fn cover_stmt_raw_token_slices(gnu: &DialectConfig, c85: &DialectConfig) -> Result<()> {
    let eof_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 256);
    let kw_prog_id = interner.intern("PROGRAM-ID")?;
    let prog_one = interner.intern("P1")?;
    let s_proc = interner.intern("PROCEDURE")?;
    let s_div = interner.intern("DIVISION")?;
    let s_123 = interner.intern("123")?;
    let s_tr = interner.intern("TRANSFORM")?;
    let dot = Token {
        kind: TokenKind::Period,
        span: eof_sp,
    };

    let int_at_eof = [
        mk_word(kw_prog_id, eof_sp),
        dot.clone(),
        mk_word(prog_one, eof_sp),
        dot.clone(),
        mk_word(s_proc, eof_sp),
        mk_word(s_div, eof_sp),
        dot.clone(),
        Token {
            kind: TokenKind::IntegerLit(s_123),
            span: eof_sp,
        },
    ];
    let _ignored = parse_tokens(&int_at_eof, eof_sp, gnu, &mut interner, &mut sink)?;

    let tr_at_eof = [
        mk_word(kw_prog_id, eof_sp),
        dot.clone(),
        mk_word(prog_one, eof_sp),
        dot.clone(),
        mk_word(s_proc, eof_sp),
        mk_word(s_div, eof_sp),
        dot.clone(),
        mk_word(s_tr, eof_sp),
    ];
    let _ignored = parse_tokens(&tr_at_eof, eof_sp, c85, &mut interner, &mut sink)?;

    let comma_num_para = [
        mk_word(kw_prog_id, eof_sp),
        dot.clone(),
        mk_word(prog_one, eof_sp),
        dot.clone(),
        mk_word(s_proc, eof_sp),
        mk_word(s_div, eof_sp),
        dot.clone(),
        Token {
            kind: TokenKind::Comma,
            span: eof_sp,
        },
        Token {
            kind: TokenKind::IntegerLit(s_123),
            span: eof_sp,
        },
        dot.clone(),
    ];
    let _ignored = parse_tokens(&comma_num_para, eof_sp, gnu, &mut interner, &mut sink)?;
    let raw_comma_first = [
        Token {
            kind: TokenKind::Comma,
            span: eof_sp,
        },
        Token {
            kind: TokenKind::IntegerLit(s_123),
            span: eof_sp,
        },
        dot,
    ];
    let _ignored = parse_tokens(&raw_comma_first, eof_sp, gnu, &mut interner, &mut sink)?;
    cover_stmt_inspect_eof_slices(gnu, eof_sp, &mut interner, &mut sink)
}

/// Covers `INSPECT` slice-EOF token streams without trailing `TokenKind::Eof` in `stmt.rs`.
///
/// # Arguments
///
/// * `gnu` - Base `GnuCOBOL` [`DialectConfig`].
/// * `eof_sp` - Synthetic end-of-file span.
/// * `interner` - Shared mutable [`SymbolInterner`].
/// * `sink` - Shared mutable [`DiagnosticSink`].
///
/// # Errors
///
/// Propagates symbol interning or parser resource errors.
fn cover_stmt_inspect_eof_slices(
    gnu: &DialectConfig,
    eof_sp: SourceSpan,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<()> {
    let kw_prog_id = interner.intern("PROGRAM-ID")?;
    let prog_one = interner.intern("P1")?;
    let s_proc = interner.intern("PROCEDURE")?;
    let s_div = interner.intern("DIVISION")?;
    let s_insp = interner.intern("INSPECT")?;
    let s_x = interner.intern("X")?;
    let s_tal = interner.intern("TALLYING")?;
    let cnt_first = interner.intern("C1")?;
    let s_for = interner.intern("FOR")?;
    let s_all = interner.intern("ALL")?;
    let cnt_second = interner.intern("C2")?;
    let dot = Token {
        kind: TokenKind::Period,
        span: eof_sp,
    };

    let lit_a = Token {
        kind: TokenKind::StringLit {
            bytes: b"A".to_vec(),
            prefix: coblang_syntax::StringPrefix::Plain,
        },
        span: eof_sp,
    };
    let insp_no_eof = [
        mk_word(kw_prog_id, eof_sp),
        dot.clone(),
        mk_word(prog_one, eof_sp),
        dot.clone(),
        mk_word(s_proc, eof_sp),
        mk_word(s_div, eof_sp),
        dot,
        mk_word(s_insp, eof_sp),
        mk_word(s_x, eof_sp),
        mk_word(s_tal, eof_sp),
        mk_word(cnt_first, eof_sp),
        mk_word(s_for, eof_sp),
        mk_word(s_all, eof_sp),
        lit_a,
        mk_word(cnt_second, eof_sp),
    ];
    let _ignored = parse_tokens(&insp_no_eof, eof_sp, gnu, interner, sink)?;
    let mut insp_paren_no_eof = insp_no_eof.to_vec();
    insp_paren_no_eof.push(Token {
        kind: TokenKind::LParen,
        span: eof_sp,
    });
    let _ignored = parse_tokens(&insp_paren_no_eof, eof_sp, gnu, interner, sink)?;
    Ok(())
}

/// Covers `ADD`/`SUBTRACT`/`COMPUTE`/`STRING` with `HANDLE`/`TABLE`, `CALL` conventions, `EXIT`, `INITIALIZE`, `OPEN`, `PERFORM`, `SEARCH`, and `STOP`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn cover_stmt_verbs_open_perform_search_and_paragraphs() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    run_src(
        "       IDENTIFICATION DIVISION.
       PROGRAM-ID. SV1.
       DATA DIVISION.
       WORKING-STORAGE SECTION.
       01 H1 USAGE HANDLE.
       01 X PIC 99.
       01 Y PIC 99.
       01 S PIC X(16).
       01 G.
          05 TBL OCCURS 4 ASCENDING KEY IS TBL-K INDEXED BY IDX.
             10 TBL-K PIC 99.
       PROCEDURE DIVISION.
           CALL 'early' ON EXCEPTION CONTINUE END-CALL.
       >>CALL-CONVENTION STATIC
           CALL 's1' ON EXCEPTION CONTINUE END-CALL.
           CALL STATIC 's2' ON EXCEPTION CONTINUE END-CALL.
           CALL STDCALL 's3' ON EXCEPTION CONTINUE END-CALL.
       >>CALL-CONVENTION COBOL
           CALL 's4' ON EXCEPTION CONTINUE END-CALL.
           ADD TABLE X TO Y.
           ADD H1 TO Y.
           ADD 1 TO H1.
           ADD 1 TO 'badlit'.
           COMPUTE H1 = 1.
           COMPUTE Y = - H1 + 1.
           STRING H1 DELIMITED BY SIZE INTO S.
           STRING 'a' DELIMITED BY SIZE INTO H1.
           SUBTRACT TABLE X FROM Y.
           IF 1 = 1 EXIT BADWORD EXTRA END-IF.
           EXIT BADWORD.
           IF 1 = 1 EXIT END-IF.
           EXIT MOVE 1 TO X.
           INITIALIZE X DEFAULT.
           INITIALIZE X TO DEFAULT.
           INITIALIZE X ALL TO VALUE TO DEFAULT.
           OPEN SHARING WITH NO OTHER F1 INPUT F2 OUTPUT F3 I-O F4 EXTEND F5.
           OPEN OUTPUT F1.
           OPEN I-O F1.
           OPEN EXTEND F1.
           OPEN INPUT F1 ALLOWING NO OTHERS F2 ALLOWING READERS F3 ALLOWING ALL F4 ALLOWING BOGUS.
           OPEN I-O F1 FOR LOCK F2 LOCK F3 BULK-ADDITION F4 MASS-UPDATE F5 LEAVE F6 WITH BULK-ADDITION F7 WITH MASS-UPDATE.
           PERFORM PERFORM P-SUB END-PERFORM.
           PERFORM LENGTH S TIMES CONTINUE END-PERFORM.
           PERFORM LENGTH OF S TIMES CONTINUE END-PERFORM.
           SEARCH ALL TBL WHEN TBL-K(1) = 1 CONTINUE WHEN TBL-K(1) = 2 CONTINUE AT END CONTINUE END-SEARCH.
           SEARCH ALL TBL WHEN TBL-K(1) = 1 CONTINUE END CONTINUE.
           DISPLAY X, SEND H1.
           EXIT
       P-SUB.
           DISPLAY 'A'
       0100.
           MOVE 1 TO X
       S1 SECTION.
           STOP RUN
       S2 SECTION.
           EXIT
       S3 SECTION.
           STOP RUN.
",
        SourceFormat::Fixed,
        &gnu,
    )?;

    cover_stmt_send_paragraph_and_relaxed_perform(&gnu)?;
    Ok(())
}

/// Covers `SEND` verb/data disambiguation, numeric paragraph headers in `COPY`, and relaxed `PERFORM`.
///
/// # Arguments
///
/// * `gnu` - Base `GnuCOBOL` [`DialectConfig`].
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
fn cover_stmt_send_paragraph_and_relaxed_perform(gnu: &DialectConfig) -> Result<()> {
    run_src(
        "PROGRAM-ID. SP1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 SEND PIC X.
PROCEDURE DIVISION.
    DISPLAY SEND SEND.
",
        SourceFormat::Free,
        gnu,
    )?;

    let c2014 = DialectConfig::for_dialect(Dialect::Cobol2014);
    run_src(
        "IDENTIFICATION DIVISION.
PROGRAM-ID. SP2.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 SEND PIC X.
PROCEDURE DIVISION.
    CALL 'sub' USING SEND.
    DISPLAY SEND SEND.
",
        SourceFormat::Free,
        &c2014,
    )?;

    let c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    run_src(
        "       IDENTIFICATION DIVISION.
       PROGRAM-ID. SP3.
       PROCEDURE DIVISION.
       P1.
           DISPLAY 'A'
       P2.
           STOP RUN.
",
        SourceFormat::Fixed,
        &c85,
    )?;

    let mut mem = InMemoryCopybookResolver::new();
    mem.insert(
        None,
        "nump.cpy",
        "nump.cpy",
        "       0200.\n           CONTINUE.\n",
    );
    run_src_with_copybooks(
        "       IDENTIFICATION DIVISION.
       PROGRAM-ID. SP4.
       PROCEDURE DIVISION.
           DISPLAY 'A'
           COPY \"nump.cpy\".
",
        SourceFormat::Fixed,
        gnu,
        &mem,
    )?;

    let mut rel = gnu.clone();
    rel.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    rel.feature_rules.insert(
        coblang_diag::FeatureRuleKey::MissingStatement,
        FeatureDisposition::Warning,
    );
    run_src(
        "PROGRAM-ID. RP1.\nPROCEDURE DIVISION.\n    PERFORM .\n    PERFORM",
        SourceFormat::Free,
        &rel,
    )?;
    Ok(())
}

/// Covers ACUCOBOL `THREAD` statements (`PERFORM THREAD`, `STOP THREAD`, `CALL [IN] THREAD`) in both enabled and disabled dialects.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn cover_stmt_acu_thread_branches() -> Result<()> {
    let acu = DialectConfig::for_dialect(Dialect::Acu);
    run_src(
        "PROGRAM-ID. TH1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 HT USAGE HANDLE OF THREAD.
01 HW USAGE HANDLE OF WINDOW.
01 X PIC 99.
PROCEDURE DIVISION.
    PERFORM THREAD HANDLE IN HT UNTIL X = 1 CONTINUE END-PERFORM.
    PERFORM THREAD HANDLE .
    PERFORM THREAD UNTIL X = 1 HANDLE IN HW CONTINUE END-PERFORM.
    PERFORM THREAD UNTIL X = 1 HANDLE .
    PERFORM THREAD HANDLE IN X CONTINUE END-PERFORM.
    STOP THREAD HT.
    STOP THREAD .
    CALL IN THREAD 'sub1' HANDLE IN HT USING BY REFERENCE X BY VALUE 1 RETURNING X END-CALL.
    CALL THREAD 'sub2' HANDLE .
    CALL IN THREAD 'sub3' USING OMITTED RETURNING OMITTED END-CALL.
",
        SourceFormat::Free,
        &acu,
    )?;

    let c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    run_src(
        "IDENTIFICATION DIVISION.
PROGRAM-ID. TH2.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 HT PIC 99.
01 X PIC 99.
PROCEDURE DIVISION.
    PERFORM THREAD.
    PERFORM THREAD UNTIL X = 1 HANDLE IN HT.
    PERFORM THREAD UNTIL X = 1.
    PERFORM THREAD UNTIL X = 1 MOVE 1 TO X.
    IF 1 = 1 PERFORM THREAD UNTIL X = 1 END-IF.
    PERFORM THREAD UNTIL 1.
    STOP THREAD HT.
    STOP THREAD.
    CALL IN THREAD 'sub1' END-CALL.
    CALL IN THREAD 'sub1'.
",
        SourceFormat::Free,
        &c85,
    )?;

    let mut no_th = acu;
    no_th
        .explicit_not_reserved_words
        .insert(String::from("THREAD"));
    run_src(
        "PROGRAM-ID. TH3.\nPROCEDURE DIVISION.\n    CALL IN THREAD 'sub1'.\n",
        SourceFormat::Free,
        &no_th,
    )?;

    let mut c85_th = c85;
    c85_th.reserved_words.insert(String::from("THREAD"));
    run_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. TH4.\nPROCEDURE DIVISION.\n    STOP THREAD.\n",
        SourceFormat::Free,
        &c85_th,
    )?;
    Ok(())
}
