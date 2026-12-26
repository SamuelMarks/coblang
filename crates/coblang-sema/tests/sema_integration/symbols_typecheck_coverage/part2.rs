//! Split test slice `part2` for `symbols_typecheck_coverage`.

use super::*;

/// Tests `FILE-CONTROL` and `FD` validation diagnostics and clean file connector resolution end-to-end.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing, parsing, or semantic lowering fails fatally.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn end_to_end_file_control_and_fd_diagnostics() -> Result<()> {
    let valid_files = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. FILE-OK.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-IDX ASSIGN TO "idx.dat"
        ORGANIZATION IS INDEXED
        ACCESS MODE IS DYNAMIC
        RECORD KEY IS IDX-KEY
        FILE STATUS IS WS-STAT.
    SELECT F-REL ASSIGN TO "rel.dat"
        ORGANIZATION IS RELATIVE
        ACCESS MODE IS RANDOM
        RELATIVE KEY IS WS-REL-KEY.
DATA DIVISION.
FILE SECTION.
FD F-IDX.
01 IDX-REC.
   05 IDX-KEY PIC X(4).
FD F-REL.
01 REL-REC PIC X(10).
WORKING-STORAGE SECTION.
01 WS-STAT PIC XX.
01 WS-REL-KEY PIC 9(4).
PROCEDURE DIVISION.
    STOP RUN.
"#;
    let (hir_ok, sink_ok) = compile_cobol(valid_files, Dialect::Cobol2023)?;
    assert!(
        !sink_ok.has_errors(),
        "unexpected errors: {:?}",
        sink_ok.diagnostics()
    );
    assert_eq!(hir_ok.map(|h| h.0.programs.len()), Some(1));

    let invalid_files = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. FILE-ERR.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-DUP ASSIGN TO "a.dat".
    SELECT F-DUP
        ORGANIZATION IS SEQUENTIAL
        ORGANIZATION IS INDEXED
        FILE STATUS IS WS-BAD-STAT.
    SELECT F-REL-BAD ASSIGN TO "r.dat"
        ORGANIZATION IS RELATIVE
        ACCESS MODE IS DYNAMIC.
    SELECT F-BAD-KEY ASSIGN TO "k.dat"
        ORGANIZATION IS INDEXED
        RECORD KEY IS UNDEFINED-KEY.
DATA DIVISION.
FILE SECTION.
FD F-ORPHAN.
01 ORPHAN-REC PIC X(4).
WORKING-STORAGE SECTION.
01 WS-BAD-STAT PIC X(5).
PROCEDURE DIVISION.
    STOP RUN.
"#;
    let (hir_err, sink_err) = compile_cobol(invalid_files, Dialect::Cobol2023)?;
    assert!(hir_err.is_none());
    assert!(sink_err.error_count() >= 5);

    Ok(())
}

/// Tests `check_and_resolve_files` when `FILE STATUS` resolves to an out-of-range `DataItemId`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn check_and_resolve_files_out_of_range_status_id() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let f_sym = interner.intern("F-SYN")?;
    let st_sym = interner.intern("WS-OUT-OF-RANGE")?;
    let cond_sym = interner.intern("COND-88-NOT-ITEM")?;
    let mut symtab = SymbolTable::default();
    let sc = symtab.create_scope(None);
    symtab.insert_symbol(
        sc,
        st_sym,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(DataItemId::new(999)),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    symtab.insert_symbol(
        sc,
        cond_sym,
        SymbolCandidate {
            target: ResolvedSymbol::Condition88(0),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    let mut env = coblang_syntax::ast::EnvironmentDivision::default();
    env.input_output
        .file_control
        .push(coblang_syntax::ast::FileControlEntry {
            file_name: f_sym,
            optionality: coblang_syntax::ast::SelectOptionality::Required,
            assign_targets: vec![coblang_syntax::ast::AssignTarget::Literal(f_sym)],
            organization: coblang_syntax::ast::FileOrganization::Sequential,
            access_mode: coblang_syntax::ast::AccessMode::Sequential,
            record_key: None,
            alternate_keys: Vec::new(),
            relative_key: Some(vec![cond_sym]),
            file_status: Some(vec![st_sym]),
            secondary_status: None,
            lock_mode: None,
            lock_batch_hint: coblang_common::FileLockBatchHint::None,
            sharing_mode: None,
            padding_char: None,
            collating_sequence: None,
            organization_clause_count: 1,
            syntax_meta: coblang_syntax::ast::SelectSyntaxMeta::default(),
            span: span(),
        });
    let mut layout = coblang_sema::layout::SolvedDataLayout::default();
    layout.fd_bindings = vec![(f_sym, FileConnectorId::new(0), Vec::new(), 0, span())];
    let mut syn_sink = DiagnosticSink::new(WarningPolicy::new(), 20);
    let conns = coblang_sema::typecheck::check_and_resolve_files(
        &env,
        &coblang_syntax::ast::DataDivision::default(),
        &layout,
        sc,
        &symtab,
        &interner,
        &mut syn_sink,
    );
    assert_eq!(conns.len(), 1);
    assert!(!syn_sink.has_errors());

    Ok(())
}

/// Tests end-to-end nested programs (`GLOBAL`, `COMMON`), `SPECIAL-NAMES`, `CORRESPONDING`, `SET`, and intrinsics.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing, parsing, or semantic lowering fails fatally.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn end_to_end_nested_programs_and_procedure_typechecking() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. OUTER-PROG.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    SWITCH-1 ON STATUS IS SW-ON OFF STATUS IS SW-OFF.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 SHARED-GRP IS GLOBAL.
   05 SHARED-NUM PIC 9(4) VALUE 10.
01 DST-GRP.
   05 SHARED-NUM PIC Z(3)9.
01 TBL-WRAP.
   05 TBL-ITEM PIC X(6) OCCURS 3 TIMES INDEXED BY IDX-1.
01 FLAG-ITEM PIC X VALUE "N".
   88 FLAG-YES VALUE "Y".
PROCEDURE DIVISION.
SEC-MAIN SECTION.
PARA-1.
    MOVE CORRESPONDING SHARED-GRP TO DST-GRP
    SET FLAG-YES TO TRUE
    SET IDX-1 TO 1
    SET IDX-1 UP BY 1
    MOVE FUNCTION UPPER-CASE(TBL-ITEM(2)(1:3)) TO TBL-ITEM(1)
    CALL "HELPER-PROG"
    STOP RUN.
IDENTIFICATION DIVISION.
PROGRAM-ID. HELPER-PROG IS COMMON.
PROCEDURE DIVISION.
    ADD 1 TO SHARED-NUM
    EXIT PROGRAM.
END PROGRAM HELPER-PROG.
END PROGRAM OUTER-PROG.
"#;
    let (hir, sink) = compile_cobol(src, Dialect::Cobol2023)?;
    assert!(
        !sink.has_errors(),
        "unexpected errors: {:?}",
        sink.diagnostics()
    );
    assert_eq!(
        hir.and_then(|h| h.0.programs.first().map(|p| p.nested.len())),
        Some(1)
    );
    Ok(())
}

/// Exercises dialect-aware `MOVE` diagnostics, storage overlap analysis, static `IF` folding, and `78`-constant `PIC` repetitions.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing, parsing, or semantic lowering fails fatally.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn move_overlap_static_if_folding_and_refmod_bounds_coverage() -> Result<()> {
    let overlap_src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. OVLP-TEST.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 CONST4 VALUE 4.
78 NEG2   VALUE -2.
01 GRP1.
   05 F1 PIC X(5).
   05 F2 PIC X(10).
01 GRP2 REDEFINES GRP1.
   05 F3 PIC X(8).
01 TBL-G.
   05 FIELDO PIC X(2) OCCURS 5.
01 NUMV PIC 9 VALUE 2.
01 PIC-C PIC X(CONST4+0*2).
01 FRAC  PIC 9V9 VALUE 1.5.
01 ALPH  PIC A(4).
01 NUM9  PIC 9(4).
01 G-EMPTY-A.
   05 ONLY-A PIC X.
01 G-EMPTY-B.
   05 ONLY-B PIC X.
01 COND-HOLDER PIC X VALUE "A".
   88 IS-A VALUE "A".
LINKAGE SECTION.
01 DYN-X PIC X ANY LENGTH.
PROCEDURE DIVISION USING DYN-X.
    MOVE GRP1 TO GRP2.
    MOVE GRP1(1:NUMV) TO GRP1(3:5).
    MOVE GRP1(NUMV:1) TO GRP1(3:5).
    MOVE FIELDO(CONST4) TO FIELDO(4).
    MOVE FIELDO(NUMV) TO FIELDO(NUMV).
    MOVE FIELDO(1) TO FIELDO(2).
    DISPLAY PIC-C(NUMV:4) PIC-C(4:NUMV) DYN-X(NUMV:2).
    MOVE CORRESPONDING G-EMPTY-A TO G-EMPTY-B.
    IF CONST4 < 4 AND NOT (1 = 2 OR 3 > 5)
        DISPLAY PIC-C(4 - CONST4:1)
        DISPLAY PIC-C(1:4 - CONST4)
        DISPLAY PIC-C(NUMV:9)
        INSPECT PIC-C CONVERTING "ABC" TO PIC-C(1:0 + CONST4)
    ELSE
        DISPLAY "LIVE"
    END-IF.
    IF 1 = 1
        CONTINUE
    ELSE
        DISPLAY PIC-C(0:1)
    END-IF.
    STOP RUN.
"#;
    let (_, sink_gnu) = compile_cobol(overlap_src, Dialect::Gnu)?;
    assert!(
        !sink_gnu.has_errors(),
        "diags: {:?}",
        sink_gnu.diagnostics()
    );

    let fig_src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. FIG-TEST.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 MYFLD PIC 9(4).
01 MYALP PIC A(2).
01 FRAC  PIC 9V9.
01 CH-X  PIC X(4).
01 G1.
   05 A PIC X.
01 G2.
   05 A PIC X.
01 H88 PIC X.
   88 C88 VALUE "Y".
PROCEDURE DIVISION.
    MOVE SPACES TO MYFLD.
    MOVE LOW-VALUES TO MYFLD.
    MOVE HIGH-VALUES TO MYFLD.
    MOVE QUOTE TO MYFLD.
    MOVE ALL "*" TO MYFLD.
    MOVE ZERO TO MYALP.
    MOVE NULL TO MYFLD.
    MOVE FRAC TO CH-X.
    MOVE CORRESPONDING G1(1:1) TO G2(1:1).
    DISPLAY C88(1:1).
    IF C88(1:1)
        CONTINUE
    END-IF.
    STOP RUN.
"#;
    let (_, sink_mf) = compile_cobol(fig_src, Dialect::MicroFocus)?;
    assert!(sink_mf.has_errors());
    let (_, sink_g2) = compile_cobol(fig_src, Dialect::Gnu)?;
    assert!(sink_g2.has_errors());
    Ok(())
}
