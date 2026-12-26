//! Split test slice `part2` for `lower_hir_coverage`.

use super::*;

/// Exercises M8 `SPECIAL-NAMES` (`ALPHABET`, `CLASS`, `SWITCH`), `EVALUATE`, `PERFORM VARYING ... AFTER`, `SET`, `ALTER`, and `NEXT SENTENCE`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m8_special_names_and_control_flow_desugaring_coverage() -> Result<()> {
    let m8_ok = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. M8OK.\n",
        "ENVIRONMENT DIVISION.\n",
        "CONFIGURATION SECTION.\n",
        "OBJECT-COMPUTER. M1 PROGRAM COLLATING SEQUENCE IS CUSTOM-A.\n",
        "SPECIAL-NAMES.\n",
        "    SWITCH-1 IS SW1 ON STATUS IS SW1-ON OFF STATUS IS SW1-OFF\n",
        "    SWITCH-2 IS SWA ON STATUS IS SWA-ON\n",
        "    UPSI-0 IS UP0\n",
        "    SWITCH-3 IS VSW ON STATUS IS VSW-ON\n",
        "    ALPHABET NAT-A IS NATIVE\n",
        "    ALPHABET S1-A IS STANDARD-1\n",
        "    ALPHABET S2-A IS STANDARD-2\n",
        "    ALPHABET EB-A IS EBCDIC\n",
        "    ALPHABET CUSTOM-A IS 'Z' THRU 'T', '1' THRU '9', SPACE, ZERO, QUOTE,\n",
        "        LOW-VALUE, HIGH-VALUE, 61, BC, 'a' ALSO 'A'\n",
        "    ALPHABET TRUNC-THRU IS 'X' THRU\n",
        "    ALPHABET TRUNC-ALSO IS 'Y' ALSO\n",
        "    CLASS C-FWD IS 'A' THRU 'F', 'X'\n",
        "    CLASS C-REV IS 'F' THRU 'A'\n",
        "    CLASS C-AFWD IS 'Z' THRU 'A' IN CUSTOM-A\n",
        "    CLASS C-AREV IS 'A' THRU 'Z' IN CUSTOM-A.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "01 I PIC 99 COMP-5.\n",
        "01 J PIC 99 COMP-5.\n",
        "01 S1 PIC X(4) VALUE 'ABCD'.\n",
        "01 S2 PIC X(4) VALUE 'WXYZ'.\n",
        "01 PTR USAGE POINTER.\n",
        "01 B1 PIC X BASED.\n",
        "01 GRP.\n",
        "   05 ARR PIC X OCCURS 3 INDEXED BY IDX.\n",
        "      88 ARR-OK VALUE 'Y'.\n",
        "01 FLAG PIC X VALUE 'N'.\n",
        "   88 IS-YES VALUE 'Y' WHEN SET TO FALSE IS 'N'.\n",
        "PROCEDURE DIVISION.\n",
        "S-MAIN SECTION.\n",
        "P-START.\n",
        "    CONTINUE AFTER 1 SECONDS.\n",
        "    SET SW1 TO ON. SET SW1 TO OFF.\n",
        "    IF SW1-ON DISPLAY 'ON' END-IF. IF SW1-OFF DISPLAY 'OFF' END-IF.\n",
        "    SET IS-YES TO TRUE. SET IS-YES TO FALSE. SET ARR-OK(1) TO TRUE.\n",
        "    SET ADDRESS OF B1 TO PTR. SET ADDRESS OF B1 TO ADDRESS OF S1.\n",
        "    SET PTR TO NULL. SET PTR UP BY 1.\n",
        "    SET IDX TO 1. SET IDX UP BY 1. SET IDX DOWN BY 1.\n",
        "    PERFORM VARYING I FROM 1 BY 1 UNTIL I > 2\n",
        "            AFTER J FROM 1 BY 1 UNTIL J > 2\n",
        "        DISPLAY I J\n",
        "    END-PERFORM.\n",
        "    PERFORM WITH TEST AFTER VARYING I FROM 1 BY 1 UNTIL I >= 2\n",
        "            AFTER J FROM 1 BY 1 UNTIL J >= 2\n",
        "        DISPLAY I J\n",
        "    END-PERFORM.\n",
        "    EVALUATE IS-YES\n",
        "        WHEN TRUE NEXT SENTENCE\n",
        "        WHEN FALSE DISPLAY 'F'\n",
        "    END-EVALUATE.\n",
        "    EVALUATE (I + J) ALSO (S1 & S2)\n",
        "        WHEN 2 THRU 10 ALSO ANY DISPLAY 'M'\n",
        "        WHEN OTHER DISPLAY 'O'\n",
        "    END-EVALUATE.\n",
        "    EVALUATE I = 1\n",
        "        WHEN TRUE DISPLAY 'T'\n",
        "        WHEN FALSE DISPLAY 'F'\n",
        "        WHEN IS-YES DISPLAY 'Y'\n",
        "    END-EVALUATE.\n",
        "    EVALUATE FALSE\n",
        "        WHEN IS-YES DISPLAY 'NY'\n",
        "    END-EVALUATE.\n",
        "    EVALUATE TRUE\n",
        "        WHEN 1 DISPLAY 'NO1'\n",
        "        WHEN 2 THRU 3 DISPLAY 'NO2'\n",
        "    END-EVALUATE.\n",
        "    EVALUATE FLAG\n",
        "        WHEN 'A'\n",
        "        WHEN 'B' DISPLAY 'AB'\n",
        "        WHEN S1 DISPLAY 'S'\n",
        "        WHEN IS-YES DISPLAY 'Y'\n",
        "        WHEN NOT IS-YES DISPLAY 'N'\n",
        "    END-EVALUATE.\n",
        "    SEARCH ARR AT END NEXT SENTENCE WHEN ARR(IDX) = 'Y' CONTINUE END-SEARCH.\n",
        "    ADD 1 TO I ON SIZE ERROR NEXT SENTENCE END-ADD.\n",
        "    CALL 'SUB1' ON EXCEPTION NEXT SENTENCE END-CALL.\n",
        "P-ALT.\n",
        "    GO TO P-END.\n",
        "P-END.\n",
        "    ALTER P-ALT TO PROCEED TO P-END.\n",
        "    STOP RUN.\n",
    );
    let (ok_mod, ok_sink) = lower_cobol(m8_ok, Dialect::Gnu)?;
    assert!(
        ok_mod.is_some() && !ok_sink.has_errors(),
        "unexpected diagnostics: {:?}",
        ok_sink.diagnostics()
    );
    Ok(())
}

/// Exercises identity `PROGRAM COLLATING SEQUENCE` and negative error-recovery paths in `m8_flow.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m8_identity_collation_and_error_recovery_coverage() -> Result<()> {
    let id_coll = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. IDCOLL.\n",
        "ENVIRONMENT DIVISION.\n",
        "CONFIGURATION SECTION.\n",
        "OBJECT-COMPUTER. M1 PROGRAM COLLATING SEQUENCE IS NAT-A.\n",
        "SPECIAL-NAMES. ALPHABET NAT-A IS NATIVE.\n",
        "PROCEDURE DIVISION.\n",
        "    STOP RUN.\n",
    );
    let (id_mod, _) = lower_cobol(id_coll, Dialect::Gnu)?;
    assert!(
        id_mod
            .and_then(|m| m.0.programs.first().and_then(|p| p.collating_sequence))
            .is_none()
    );

    let m8_bad = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. M8BAD.\n",
        "ENVIRONMENT DIVISION.\n",
        "CONFIGURATION SECTION.\n",
        "SPECIAL-NAMES.\n",
        "    SWITCH-A IS SWA ON STATUS IS SWA-ON\n",
        "    ALPHABET DUP-A IS 'A', 65, 'a' ALSO 'A' ALSO 'a'.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "01 X PIC 9.\n",
        "   88 NO-F VALUE 1.\n",
        "01 T PIC X OCCURS 2.\n",
        "   88 T-OK VALUE 'Y'.\n",
        "01 PTR USAGE POINTER.\n",
        "PROCEDURE DIVISION.\n",
        "P1.\n",
        "    SET UNDEF-SW TO ON.\n",
        "    SET X TO TRUE.\n",
        "    SET NO-F TO FALSE.\n",
        "    SET T-OK(ALL) TO TRUE.\n",
        "    SET PTR TO 1.\n",
        "    SET UNDEF-IDX TO 1.\n",
        "    SET UNDEF-IDX UP BY 1.\n",
        "    PERFORM VARYING UNDEF-V FROM 1 BY 1 UNTIL 1 = 1\n",
        "        CONTINUE\n",
        "    END-PERFORM.\n",
        "    ALTER UNDEF-P TO PROCEED TO P1.\n",
    );
    let (bad_mod, bad_s) = lower_cobol(m8_bad, Dialect::Gnu)?;
    assert!(bad_mod.is_none() && bad_s.has_errors());
    Ok(())
}

/// Exercises M9 `EC-BOUND-*` masks, `DefaultColSeqMode::Ebcdic`, `SEARCH` / `SEARCH ALL`, and `SORT table` lowering.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m9_tables_search_sort_turns_and_colseq_coverage() -> Result<()> {
    use coblang_diag::{BoundCheckToggle, DefaultColSeqMode};

    let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    dcfg.default_colseq = DefaultColSeqMode::Ebcdic;
    dcfg.bounds_checks.subscript = BoundCheckToggle::EnabledFatal;
    dcfg.bounds_checks.odo = BoundCheckToggle::EnabledFatal;
    dcfg.bounds_checks.refmod = BoundCheckToggle::EnabledFatal;

    let m9_src = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. M9-OK.\n",
        "ENVIRONMENT DIVISION.\n",
        "CONFIGURATION SECTION.\n",
        "SPECIAL-NAMES.\n",
        "    ALPHABET MY-ALPHA IS EBCDIC.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "01 N PIC 9 VALUE 3.\n",
        "01 V-CNT PIC 9 VALUE 1.\n",
        "01 TARGET-A PIC X(2) VALUE 'BB'.\n",
        "01 TARGET-B PIC 9(2) VALUE 10.\n",
        "01 G1.\n",
        "   05 T-IDX OCCURS 1 TO 4 TIMES DEPENDING ON N\n",
        "      ASCENDING KEY IS KA DESCENDING KEY IS KB INDEXED BY IDX1.\n",
        "      10 KA PIC X(2).\n",
        "         88 KA-AA VALUE 'AA'.\n",
        "         88 KA-RNG VALUE 'AA' THRU 'ZZ'.\n",
        "      10 KB PIC 9(2).\n",
        "01 G2.\n",
        "   05 KA PIC X(2) VALUE 'X '.\n",
        "   05 T-PLAIN OCCURS 3 TIMES PIC X(2).\n",
        "01 G-2D.\n",
        "   05 OUTER-ROW OCCURS 2 TIMES.\n",
        "      10 INNER-CELL OCCURS 3 TIMES ASCENDING KEY IS IC-K INDEXED BY IDX2.\n",
        "         15 IC-K PIC X(2).\n",
        "PROCEDURE DIVISION.\n",
        "P-MAIN.\n",
        ">>TURN EC-ALL CHECKING OFF\n",
        ">>TURN EC-BOUND-SUBSCRIPT CHECKING ON\n",
        ">>TURN EC-BOUND-ODO CHECKING ON WITH LOCATION\n",
        ">>TURN EC-BOUND-SUBSCRIPT CHECKING OFF\n",
        ">>TURN EC-BOUND-REF-MOD CHECKING ON\n",
        ">>TURN EC-UNKNOWN-XYZ CHECKING ON\n",
        "$SET BOUND\n",
        "$SET NOBOUND\n",
        "    MOVE T-PLAIN(1)(1:1) TO TARGET-A.\n",
        "    SEARCH T-IDX VARYING IDX1 AT END CONTINUE WHEN KA OF G1(IDX1) = 'AA' CONTINUE END-SEARCH.\n",
        "    SEARCH T-IDX VARYING V-CNT WHEN KA OF G1(IDX1) = 'AA' CONTINUE END-SEARCH.\n",
        "    SEARCH T-IDX WHEN KA OF G1(IDX1) = 'AA' CONTINUE END-SEARCH.\n",
        "    SEARCH T-PLAIN VARYING V-CNT WHEN T-PLAIN(V-CNT) = 'AA' CONTINUE END-SEARCH.\n",
        "    SEARCH T-PLAIN WHEN T-PLAIN(1) = 'AA' CONTINUE END-SEARCH.\n",
        "    SEARCH ALL T-IDX AT END CONTINUE\n",
        "        WHEN KA OF G1(IDX1) = TARGET-A AND TARGET-B = KB(IDX1) CONTINUE END-SEARCH.\n",
        "    SEARCH ALL T-IDX WHEN KA-AA CONTINUE END-SEARCH.\n",
        "    SEARCH ALL INNER-CELL(1) WHEN IC-K(1, IDX2) = 'AA' CONTINUE END-SEARCH.\n",
        "    SORT T-IDX.\n",
        "    SORT T-PLAIN.\n",
        "    SORT T-IDX ON ASCENDING KEY.\n",
        "    SORT T-PLAIN ON DESCENDING KEY.\n",
        "    SORT T-IDX ON ASCENDING KEY KA OF G1 DESCENDING KEY KB SEQUENCE IS MY-ALPHA.\n",
        "    SORT T-PLAIN ON ASCENDING KEY T-PLAIN SEQUENCE IS EBCDIC.\n",
        "    SORT T-PLAIN SEQUENCE IS NATIVE.\n",
        "    STOP RUN.\n",
    );
    let (grp, mut interner, mut sink) = parse_only(m9_src, Dialect::Gnu)?;
    let lowered = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink)?;
    assert_eq!(lowered.0.programs.len(), 1);
    Ok(())
}

/// Exercises synthetic M9 AST edge cases and negative `SEARCH` / `SORT` table diagnostics.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m9_synthetic_ast_and_negative_diagnostics_coverage() -> Result<()> {
    use coblang_pp::{TurnCheckingState, TurnDirectiveRecord};
    use coblang_syntax::ast::{DataRef, DataRefModifier, QualifiedName, SearchMode, TruthValue};

    let syn_src = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. M9-SYN.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "01 G-2D.\n",
        "   05 OUTER-ROW OCCURS 2 TIMES.\n",
        "      10 INNER-CELL OCCURS 3 TIMES ASCENDING KEY IS IC-K INDEXED BY IDX2.\n",
        "         15 IC-K PIC X(2).\n",
        "PROCEDURE DIVISION.\n",
        "P-MAIN.\n",
        "    CONTINUE.\n",
    );
    let (mut grp, mut interner, mut sink) = parse_only(syn_src, Dialect::Gnu)?;
    grp.turn_directives.push(TurnDirectiveRecord {
        exception_names: vec![String::from("EC-BOUND")],
        state: TurnCheckingState::Enabled,
        span: SourceSpan::new(
            FileId::new(99),
            ByteOffset::ZERO,
            ByteLength::new(1),
            ExpansionId::ROOT,
        ),
    });
    let sym_inner = interner.intern("INNER-CELL")?;
    let mk_dref = |base, subscripts| DataRef {
        modifier: DataRefModifier::Plain,
        name: QualifiedName {
            base,
            qualifiers: Vec::new(),
            span: span(),
        },
        subscripts,
        refmod: None,
        span: span(),
    };
    if let Some(CompilationUnit::Program(p)) = grp.units.first_mut()
        && let Some(para) = p.procedure.paragraphs.first_mut()
        && let Some(sent) = para.sentences.first_mut()
    {
        sent.statements.push(Stmt::Search {
            mode: SearchMode::BinaryAll,
            table: mk_dref(
                sym_inner,
                vec![SubscriptItem::Expr(Expr::Literal {
                    atom: ValueAtom::Integer(interner.intern("1")?),
                    span: span(),
                })],
            ),
            varying: None,
            at_end: Vec::new(),
            when_arms: Vec::new(),
            span: span(),
        });
        sent.statements.push(Stmt::SortTable {
            table: mk_dref(sym_inner, vec![SubscriptItem::AllWildcard(span())]),
            keys: Vec::new(),
            duplicates_in_order: TruthValue::False,
            collating_sequence: None,
            span: span(),
        });
    }
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let lowered = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink)?;
    assert_eq!(lowered.0.programs.len(), 1);

    let m9_bad = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. M9-BAD.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "78 K78 VALUE 1.\n",
        "01 SCALAR-X PIC X(2).\n",
        "01 TBL-OK OCCURS 2 TIMES ASCENDING KEY IS TBL-OK INDEXED BY IDX-OK PIC X(2).\n",
        "PROCEDURE DIVISION.\n",
        "PARA-1.\n",
        "    SEARCH NO-SUCH-TBL WHEN 1 = 1 CONTINUE END-SEARCH.\n",
        "    SEARCH K78 WHEN 1 = 1 CONTINUE END-SEARCH.\n",
        "    SEARCH SCALAR-X WHEN 1 = 1 CONTINUE END-SEARCH.\n",
        "    SEARCH ALL TBL-OK WHEN PARA-1 AND K78 AND K78 = 1 CONTINUE END-SEARCH.\n",
        "    SORT NO-SUCH-TBL.\n",
        "    SORT TBL-OK ON ASCENDING KEY PARA-1.\n",
        "    STOP RUN.\n",
    );
    let (bad_m9, bad_m9_sink) = lower_cobol(m9_bad, Dialect::Gnu)?;
    assert!(bad_m9.is_none() && bad_m9_sink.error_count() >= 5);
    Ok(())
}

/// Exercises M10 `ACCEPT`, `STRING`, `UNSTRING`, `INSPECT`, and `TRANSFORM` valid lowering across all sources, qualifiers, bounds, alphabets, and pointer types.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10_strings_accept_inspect_transform_lowering_coverage() -> Result<()> {
    let m10_ok = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. M10-OK.\n",
        "ENVIRONMENT DIVISION.\n",
        "CONFIGURATION SECTION.\n",
        "SPECIAL-NAMES.\n",
        "    SYSIN IS MY-CON\n",
        "    ALPHABET ALPHA-EB IS EBCDIC.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "01 G.\n",
        "   05 S1 PIC X(10) VALUE 'AABBCC'.\n",
        "   05 S2 PIC X(10) OCCURS 2.\n",
        "01 DST PIC X(12).\n",
        "01 DLM PIC X(2).\n",
        "01 P-Z PIC 9(2) VALUE 1.\n",
        "01 P-Z38 PIC 9(38) VALUE 1.\n",
        "01 P-P PIC 9(3) COMP-3 VALUE 1.\n",
        "01 P-BT PIC 9(3) BINARY VALUE 1.\n",
        "01 P-C5 PIC S9(9) COMP-5 VALUE 1.\n",
        "01 P-U128 PIC 9(38) COMP-5 VALUE 1.\n",
        "01 P-IDX USAGE INDEX.\n",
        "PROCEDURE DIVISION.\n",
        "P-MAIN.\n",
        "    ACCEPT OMITTED.\n",
        "    ACCEPT OMITTED FROM CRT.\n",
        "    ACCEPT DST FROM CRT.\n",
        "    ACCEPT S1 OF G FROM MY-CON.\n",
        "    ACCEPT S2(1) FROM SYSIN.\n",
        "    ACCEPT DST(1:4) FROM STDIN.\n",
        "    ACCEPT DST FROM DATE.\n",
        "    ACCEPT DST FROM DATE YYYYMMDD.\n",
        "    ACCEPT DST FROM DAY.\n",
        "    ACCEPT DST FROM DAY YYYYDDD.\n",
        "    ACCEPT DST FROM DAY-OF-WEEK.\n",
        "    ACCEPT DST FROM TIME.\n",
        "    ACCEPT DST FROM MICROSECOND-TIME.\n",
        "    ACCEPT DST FROM ARGUMENT-NUMBER.\n",
        "    ACCEPT DST FROM ARGUMENT-VALUE ON EXCEPTION CONTINUE NOT ON EXCEPTION CONTINUE END-ACCEPT.\n",
        "    ACCEPT DST FROM COMMAND-LINE.\n",
        "    ACCEPT DST FROM ENVIRONMENT-NAME.\n",
        "    ACCEPT DST FROM ENVIRONMENT-VALUE.\n",
        "    STRING S1 DELIMITED BY SIZE S2(1) DELIMITED BY ',' INTO DST WITH POINTER P-Z ON OVERFLOW CONTINUE END-STRING.\n",
        "    STRING 'A' DELIMITED BY SIZE INTO DST(1:4) WITH POINTER P-Z38.\n",
        "    STRING 'A' DELIMITED BY SIZE INTO DST WITH POINTER P-P.\n",
        "    STRING 'A' DELIMITED BY SIZE INTO DST WITH POINTER P-BT.\n",
        "    STRING 'A' DELIMITED BY SIZE INTO DST WITH POINTER P-C5.\n",
        "    STRING 'A' DELIMITED BY SIZE INTO DST WITH POINTER P-U128.\n",
        "    STRING 'A' DELIMITED BY SIZE INTO DST WITH POINTER P-IDX.\n",
        "    UNSTRING S1 DELIMITED BY ',' OR ALL '-' INTO DST DELIMITER IN DLM COUNT IN P-Z S2(1) WITH POINTER P-C5 TALLYING IN P-P ON OVERFLOW CONTINUE END-UNSTRING.\n",
        "    UNSTRING S1(1:4) INTO DST.\n",
        "    INSPECT DST TALLYING P-Z FOR CHARACTERS BEFORE INITIAL 'Z' AFTER INITIAL 'A'\n",
        "        P-Z FOR ALL 'B' P-C5 FOR LEADING 'C' P-C5 FOR FIRST 'D' P-C5 FOR TRAILING 'E'\n",
        "        REPLACING CHARACTERS BY 'X' BEFORE 'Z' ALL 'A' BY 'B' LEADING 'B' BY 'C' FIRST 'C' BY 'D' TRAILING 'D' BY 'E'.\n",
        "    INSPECT DST REPLACING ALL 'AABBCCDDEE' BY S1 OF G.\n",
        "    INSPECT DST REPLACING ALL 'AABBCCDDEE' BY S2(1).\n",
        "    INSPECT DST REPLACING ALL 'A' BY DST(1:1).\n",
        "    INSPECT DST CONVERTING ALPHA-EB TO ALPHA-EB AFTER 'A' BEFORE 'Z'.\n",
        "    TRANSFORM DST CHARACTERS FROM ALPHA-EB TO 'abc'.\n",
        "    STOP RUN.\n",
    );
    let (gnu_mod, gnu_sink) = lower_cobol(m10_ok, Dialect::Gnu)?;
    assert!(
        gnu_mod.is_some() && !gnu_sink.has_errors(),
        "{:?}",
        gnu_sink.diagnostics()
    );

    let acu_time = "IDENTIFICATION DIVISION.\nPROGRAM-ID. ACUT.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 T PIC X(12).\nPROCEDURE DIVISION.\n    ACCEPT T FROM TIME.\n    STOP RUN.\n";
    let (acu_mod, acu_sink) = lower_cobol(acu_time, Dialect::Acu)?;
    assert!(acu_mod.is_some() && !acu_sink.has_errors());
    Ok(())
}

/// Exercises M10 negative semantic diagnostics and synthetic AST branches in `m10_strings.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10_strings_negative_diagnostics_and_synthetic_coverage() -> Result<()> {
    use coblang_syntax::ast::{
        AcceptSource, DataRef, DataRefModifier, EventHandlers, QualifiedName,
    };

    let m10_bad = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. M10-BAD.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "01 S PIC X(20).\n",
        "01 C5 PIC S9(4) COMP-5.\n",
        "01 TINY PIC 9 VALUE 1.\n",
        "01 FRAC PIC 9V9 VALUE 0.\n",
        "01 FRAC-PKD PIC 9V9 COMP-3 VALUE 0.\n",
        "01 FRAC-BIN PIC 9V9 COMP-5 VALUE 0.\n",
        "PROCEDURE DIVISION.\n",
        "P-MAIN.\n",
        "    ACCEPT UNDEF-ACC FROM TIME.\n",
        "    ACCEPT ADDRESS OF S FROM TIME.\n",
        "    STRING C5 DELIMITED BY C5 INTO C5 WITH POINTER TINY.\n",
        "    STRING 'A' DELIMITED BY SIZE INTO S WITH POINTER TINY.\n",
        "    STRING 'A' DELIMITED BY SIZE INTO UNDEF-INTO WITH POINTER UNDEF-PTR.\n",
        "    STRING 'A' DELIMITED BY SIZE INTO S WITH POINTER FRAC.\n",
        "    STRING 'A' DELIMITED BY SIZE INTO S WITH POINTER FRAC-PKD.\n",
        "    STRING 'A' DELIMITED BY SIZE INTO S WITH POINTER FRAC-BIN.\n",
        "    STRING 'A' DELIMITED BY SIZE INTO S WITH POINTER S.\n",
        "    UNSTRING C5 DELIMITED BY C5 INTO UNDEF-INTO DELIMITER IN UNDEF-DLM COUNT IN UNDEF-CNT WITH POINTER UNDEF-PTR TALLYING IN UNDEF-TAL.\n",
        "    UNSTRING UNDEF-SRC INTO S COUNT IN FRAC WITH POINTER TINY TALLYING IN S.\n",
        "    INSPECT UNDEF-INSP TALLYING UNDEF-CNT FOR ALL C5.\n",
        "    INSPECT C5 REPLACING ALL ADDRESS OF S BY 'X'.\n",
        "    TRANSFORM UNDEF-TR CHARACTERS FROM 'a' TO 'b'.\n",
        "    TRANSFORM C5 CHARACTERS FROM 'a' TO 'b'.\n",
        "    STOP RUN.\n",
    );
    let (bad_mod, bad_sink) = lower_cobol(m10_bad, Dialect::Gnu)?;
    assert!(bad_mod.is_none() && bad_sink.error_count() >= 8);

    // Synthetic `AcceptSource::ProcessInfo(unknown_sym)` -> `None` branch in `match_accept_source_keyword`.
    let syn_src = "IDENTIFICATION DIVISION.\nPROGRAM-ID. M10-SYN.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 S PIC X(4).\nPROCEDURE DIVISION.\n    STOP RUN.\n";
    let (mut grp, mut interner, mut sink) = parse_only(syn_src, Dialect::Gnu)?;
    let sym_s = interner.intern("S")?;
    let sym_unk = interner.intern("TOTALLY-UNKNOWN-ACCEPT-SRC")?;
    if let Some(CompilationUnit::Program(prog)) = grp.units.first_mut() {
        prog.procedure.initial_sentences.push(Sentence {
            statements: vec![Stmt::Accept {
                target: DataRef {
                    modifier: DataRefModifier::Plain,
                    name: QualifiedName {
                        base: sym_s,
                        qualifiers: Vec::new(),
                        span: span(),
                    },
                    subscripts: Vec::new(),
                    refmod: None,
                    span: span(),
                },
                source: AcceptSource::ProcessInfo(sym_unk),
                screen_ext: None,
                handlers: EventHandlers::default(),
                span: span(),
            }],
            span: span(),
        });
    }
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let lowered = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink)?;
    assert_eq!(lowered.0.programs.len(), 1);
    Ok(())
}

/// Covers M11 valid `USING`/`CHAINING`/`RETURNING`, `SET` pointer/address/entry/step/object-ref,
/// `ALLOCATE`, `FREE`, and multi-level nested `IS GLOBAL` storage inheritance.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m11_pointers_allocate_free_and_nested_global_valid_coverage() -> Result<()> {
    let valid_src = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. OUTER-G.\n",
        "ENVIRONMENT DIVISION.\n",
        "INPUT-OUTPUT SECTION.\n",
        "FILE-CONTROL.\n",
        "    SELECT F-GLOB ASSIGN TO 'fglob.dat'.\n",
        "DATA DIVISION.\n",
        "FILE SECTION.\n",
        "FD F-GLOB IS GLOBAL.\n",
        "01 F-REC PIC X(4).\n",
        "WORKING-STORAGE SECTION.\n",
        "01 G-SHADOW PIC X(4) IS GLOBAL VALUE 'ABCD'.\n",
        "01 G-EXT PIC X(4) IS EXTERNAL IS GLOBAL.\n",
        "01 G-COMPLEX IS GLOBAL.\n",
        "   05 G-CNT PIC 99 COMP VALUE 2.\n",
        "   05 G-FLAG PIC X VALUE 'Y'.\n",
        "      88 G-YES VALUE 'Y'.\n",
        "   05 G-TBL OCCURS 1 TO 4 DEPENDING ON G-CNT ASCENDING KEY IS G-KEY INDEXED BY G-IDX.\n",
        "      10 G-KEY PIC X(2).\n",
        "01 G-BASE PIC X(11) IS GLOBAL.\n",
        "01 G-RED REDEFINES G-BASE PIC X(11) IS GLOBAL.\n",
        "01 LOCAL-ONLY PIC X(2) VALUE 'LO'.\n",
        "01 PTR-A USAGE POINTER.\n",
        "01 PTR-B USAGE POINTER.\n",
        "01 PROG-P USAGE PROGRAM-POINTER.\n",
        "01 OBJ-A USAGE OBJECT REFERENCE.\n",
        "01 B-REC BASED.\n",
        "   05 B-FLD PIC X(4).\n",
        "77 B-77 PIC X(4) BASED.\n",
        "LINKAGE SECTION.\n",
        "01 L-REF PIC X(4).\n",
        "01 L-CNT PIC X(4).\n",
        "01 L-VAL PIC S9(4) COMP-5.\n",
        "77 L-77 PIC X(4).\n",
        "01 L-CHAIN PIC X(4).\n",
        "01 L-RET PIC S9(4) COMP-5.\n",
        "PROCEDURE DIVISION USING BY REFERENCE L-REF BY CONTENT OPTIONAL L-CNT BY VALUE L-VAL CHAINING L-CHAIN RETURNING L-RET.\n",
        "P-ONE.\n",
        "    SET PTR-A TO NULL.\n",
        "    SET PTR-B TO PTR-A.\n",
        "    SET PTR-A TO ADDRESS OF LOCAL-ONLY.\n",
        "    SET ADDRESS OF B-REC TO PTR-A.\n",
        "    SET ADDRESS OF L-77 TO PTR-B.\n",
        "    SET PROG-P TO ENTRY 'SUB1'.\n",
        "    SET PTR-A UP BY 1.\n",
        "    SET PTR-A DOWN BY 1.\n",
        "    SET ADDRESS OF B-REC UP BY 2.\n",
        "    SET ADDRESS OF B-REC DOWN BY 2.\n",
        "    SET OBJ-A TO OBJ-A.\n",
        "    SET LOCAL-ONLY TO OBJ-A.\n",
        "    ALLOCATE 16 CHARACTERS RETURNING PTR-A.\n",
        "    ALLOCATE 16 CHARACTERS INITIALIZED RETURNING PTR-A.\n",
        "    ALLOCATE 16 CHARACTERS INITIALIZED TO 'Z' RETURNING PTR-A.\n",
        "    ALLOCATE 16 CHARACTERS INITIALIZED TO ZERO RETURNING PTR-A.\n",
        "    ALLOCATE B-REC.\n",
        "    ALLOCATE B-77 INITIALIZED.\n",
        "    FREE PTR-A, B-REC, ADDRESS OF B-77.\n",
        "    STOP RUN.\n",
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. MID-G.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "01 G-SHADOW PIC X(2) IS GLOBAL VALUE 'XY'.\n",
        "PROCEDURE DIVISION.\n",
        "    IF G-YES DISPLAY G-SHADOW END-IF.\n",
        "    GOBACK.\n",
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. INNER-G.\n",
        "PROCEDURE DIVISION.\n",
        "    IF G-YES DISPLAY G-SHADOW G-EXT G-RED END-IF.\n",
        "    GOBACK.\n",
        "END PROGRAM INNER-G.\n",
        "END PROGRAM MID-G.\n",
        "END PROGRAM OUTER-G.\n",
    );
    let (mod_opt, sink) = lower_cobol(valid_src, Dialect::Gnu)?;
    assert!(
        !sink.has_errors(),
        "unexpected errors: {:?}",
        sink.diagnostics()
    );
    assert!(mod_opt.is_some());
    Ok(())
}

/// Covers all M11 negative diagnostic branches across `SET`, `ALLOCATE`, `FREE`, and `PROCEDURE USING`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m11_pointers_allocate_free_diagnostic_branches_coverage() -> Result<()> {
    let bad_src = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. M11-BAD.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "01 WS-PLAIN PIC X(4).\n",
        "   88 WS-COND VALUE 'ABCD'.\n",
        "01 WS-NUM PIC 9(4) VALUE 10.\n",
        "01 PTR-1 USAGE POINTER.\n",
        "01 OBJ-1 USAGE OBJECT REFERENCE.\n",
        "01 B-REC BASED.\n",
        "   05 B-SUB PIC X(2).\n",
        "PROCEDURE DIVISION USING UNDEF-U CHAINING UNDEF-CH RETURNING P-PARA.\n",
        "P-PARA.\n",
        "    SET ADDRESS OF P-PARA TO NULL.\n",
        "    SET ADDRESS OF WS-COND TO NULL.\n",
        "    SET WS-COND TO 1.\n",
        "    SET P-PARA TO 1.\n",
        "    SET ADDRESS OF UNDEF-ADDR TO NULL.\n",
        "    SET ADDRESS OF WS-PLAIN TO NULL.\n",
        "    SET ADDRESS OF B-SUB TO NULL.\n",
        "    SET WS-PLAIN TO NULL.\n",
        "    SET UNDEF-PTR TO NULL.\n",
        "    SET PTR-1 TO 123.\n",
        "    SET ADDRESS OF WS-PLAIN TO ENTRY 'S1'.\n",
        "    SET PTR-1, WS-PLAIN TO ENTRY 'S1'.\n",
        "    SET ADDRESS OF WS-PLAIN UP BY 1.\n",
        "    SET ADDRESS OF B-REC, OBJ-1 TO NULL.\n",
        "    SET P-PARA TO OBJ-1.\n",
        "    ALLOCATE 8 CHARACTERS.\n",
        "    ALLOCATE 'BAD' CHARACTERS RETURNING PTR-1.\n",
        "    ALLOCATE 8 CHARACTERS RETURNING WS-PLAIN.\n",
        "    ALLOCATE 8 CHARACTERS RETURNING UNDEF-RET.\n",
        "    ALLOCATE 8 CHARACTERS INITIALIZED TO WS-NUM RETURNING PTR-1.\n",
        "    ALLOCATE 123.\n",
        "    ALLOCATE UNDEF-BASED.\n",
        "    ALLOCATE WS-PLAIN.\n",
        "    ALLOCATE B-SUB.\n",
        "    FREE UNDEF-FREE.\n",
        "    FREE ADDRESS OF WS-PLAIN.\n",
        "    FREE WS-PLAIN.\n",
        "    STOP RUN.\n",
    );
    let (bad_mod, bad_sink) = lower_cobol(bad_src, Dialect::Gnu)?;
    assert!(bad_mod.is_none() && bad_sink.error_count() >= 15);
    Ok(())
}

/// Covers `REDEFINES`, `APPLY COMMIT`, file/table `SORT`/`RETURN`/`RELEASE`, and `XML GENERATE` semantic validation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn redefines_sort_apply_commit_and_xml_generate_sema_coverage() -> Result<()> {
    let sort_redef_src = concat!(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. SR-BAD.\n",
        "ENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\n",
        "    SELECT F-OK ASSIGN TO 'fok'.\n",
        "    SELECT S-OK ASSIGN TO 'sok'.\n",
        "I-O-CONTROL.\n",
        "    APPLY COMMIT ON F-OK F-OK S-OK UNDEF-COMMIT WS-OK WS-REDEF WS-SUB.\n",
        "DATA DIVISION.\nFILE SECTION.\n",
        "FD F-OK.\n01 F-REC PIC X(10).\n",
        "SD S-OK.\n01 S-REC PIC X(10).\n",
        "SD S-ORPHAN.\n01 SO-REC PIC X(10).\n",
        "WORKING-STORAGE SECTION.\n",
        "01 N PIC 9 VALUE 1.\n",
        "01 WS-OK PIC X(4).\n",
        "01 WS-OK PIC X(4).\n",
        "01 WS-REDEF PIC X(4) REDEFINES WS-OK.\n",
        "01 WS-GRP.\n   03 WS-SUB PIC X(2).\n",
        "01 G-ODO.\n   02 X-FIX PIC XX.\n",
        "   02 Y-EL REDEFINES X-FIX PIC X OCCURS 1 TO 2 DEPENDING ON N.\n",
        "   02 Y-GR REDEFINES X-FIX.\n      03 Y-CH PIC X OCCURS 1 TO 2 DEPENDING ON N.\n",
        "   02 X-VAR.\n      03 XV-CH PIC X OCCURS 1 TO 2 DEPENDING ON N.\n",
        "   02 Y-ON-VAR REDEFINES X-VAR PIC X.\n",
        "01 X-ANY PIC X ANY LENGTH.\n01 Y-ON-ANY REDEFINES X-ANY PIC X.\n",
        "01 X-INT1 PIC X.\n01 X-INT2 PIC X.\n01 Y-INT REDEFINES X-INT1 PIC X.\n",
        "01 TBL-PLAIN PIC X(2) OCCURS 3.\n",
        "PROCEDURE DIVISION.\n",
        "    SORT F-OK.\n",
        "    SORT S-OK.\n",
        "    SORT TBL-PLAIN.\n",
        "    RELEASE F-REC.\n",
        "    RETURN F-OK AT END CONTINUE.\n",
        "    RETURN WS-OK AT END CONTINUE.\n",
        "    RETURN S-ORPHAN AT END CONTINUE.\n",
        "    STOP RUN.\n",
    );
    let (_, s_sr) = lower_cobol(sort_redef_src, Dialect::Gnu)?;
    assert!(s_sr.error_count() >= 12);

    // Also test free-redefines-position under Cobol85 (Error) and Ok, plus larger_redefines = Ok.
    let free_pos_src = "IDENTIFICATION DIVISION.\nPROGRAM-ID. FP.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 A PIC X.\n01 B PIC XX REDEFINES A.\nPROCEDURE DIVISION.\nSTOP RUN.\n";
    let (_, s_fp85) = lower_cobol(free_pos_src, Dialect::Cobol85)?;
    assert!(s_fp85.has_errors());
    let mut cfg_ok = DialectConfig::for_dialect(Dialect::MicroFocus);
    cfg_ok.larger_redefines = coblang_diag::FeatureDisposition::Ok;
    cfg_ok.feature_rules.insert(
        coblang_diag::FeatureRuleKey::FreeRedefinesPosition,
        coblang_diag::FeatureDisposition::Ok,
    );
    let fs_res = InMemoryCopybookResolver::new();
    let pp = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &cfg_ok,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &fs_res,
    };
    let mut sm = SourceMap::new();
    let mut sk = DiagnosticSink::new(WarningPolicy::new(), 50);
    let u = preprocess_source_file(
        "fp.cob",
        Path::new("."),
        free_pos_src,
        &pp,
        &mut sm,
        &mut sk,
    )?;
    let mut int = SymbolInterner::new();
    let g = parse_preprocessed_unit(&u, &cfg_ok, &mut int, &mut sk)?;
    let _ignored = lower_compilation_group(&g, &cfg_ok, &mut int, &mut sk)?;
    assert!(!sk.has_errors());
    Ok(())
}

/// Covers `XML GENERATE` semantic validation across receiving items, input records, `NAMESPACE`, `NAME OF`, `TYPE OF`, and `SUPPRESS`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn xml_generate_sema_validation_coverage() -> Result<()> {
    let xml_bad_src = concat!(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. XBAD.\n",
        "DATA DIVISION.\nWORKING-STORAGE SECTION.\n",
        "01 STR-OK PIC X(200).\n",
        "01 JUST-R PIC X(20) JUSTIFIED RIGHT.\n",
        "01 NUM-DST PIC 9(4).\n",
        "01 CNT-P PIC 99P(2).\n",
        "01 CNT-DEC PIC 99V99.\n",
        "01 CNT-FLT COMP-2.\n",
        "01 TBL-DST.\n   03 TD-EL PIC X(10) OCCURS 2.\n",
        "01 ALL-IGN.\n   03 FILLER PIC X.\n",
        "01 DUP-REC.\n   03 DUP-F PIC X.\n   03 SUB-G.\n      05 DUP-F PIC X.\n",
        "01 ATTR-NONE.\n   03 AN-C PIC X.\n",
        "01 REC-MAIN.\n",
        "   03 CH-1 PIC X(4).\n",
        "   03 CH-1R REDEFINES CH-1 PIC X(4).\n",
        "   03 CH-OCC PIC X(2) OCCURS 2.\n",
        "   03 CH-GRP.\n      05 CH-SUB PIC X(2) OCCURS 2.\n",
        "   03 CH-PKD PIC 99V99 COMP-3.\n",
        "   03 CH-FLT COMP-1.\n",
        "66 REN-ITEM RENAMES CH-1.\n",
        "PROCEDURE DIVISION.\n",
        "    XML GENERATE NUM-DST FROM REC-MAIN COUNT IN CNT-P NAMESPACE '<bad>' NAMESPACE-PREFIX X'00'.\n",
        "    XML GENERATE JUST-R FROM REC-MAIN COUNT IN CNT-DEC NAMESPACE 123 NAMESPACE-PREFIX NUM-DST.\n",
        "    XML GENERATE TD-EL(1) FROM REC-MAIN(1:2) COUNT IN CNT-FLT NAMESPACE SPACES NAMESPACE-PREFIX QUOTES.\n",
        "    XML GENERATE STR-OK(1:10) FROM REN-ITEM.\n",
        "    XML GENERATE STR-OK FROM ALL-IGN.\n",
        "    XML GENERATE STR-OK FROM DUP-REC.\n",
        "    XML GENERATE STR-OK FROM ATTR-NONE WITH ATTRIBUTES TYPE OF AN-C IS ELEMENT.\n",
        "    XML GENERATE STR-OK FROM FUNCTION TRIM('a') SUPPRESS FUNCTION TRIM('b') WHEN SPACES.\n",
        "    XML GENERATE STR-OK FROM REC-MAIN\n",
        "        NAME OF STR-OK IS 'x' CH-1R IS 'y' CH-1(1:1) IS X'00' CH-OCC(1) IS ':ok'\n",
        "        TYPE OF CH-GRP IS ELEMENT STR-OK IS CONTENT REC-MAIN IS CONTENT CH-1R IS ATTRIBUTE CH-1(1:1) IS ELEMENT CH-OCC(1) IS CONTENT\n",
        "        SUPPRESS CH-GRP WHEN SPACES REC-MAIN WHEN ZERO CH-1R WHEN SPACES CH-1(1:1) WHEN SPACES CH-OCC(1) WHEN SPACES\n",
        "        SUPPRESS CH-PKD WHEN SPACES CH-PKD WHEN LOW-VALUE CH-FLT WHEN HIGH-VALUE.\n",
        "    XML GENERATE STR-OK FROM ATTR-NONE WITH ATTRIBUTES\n",
        "        NAMESPACE 'http://example.com' NAMESPACE-PREFIX 'ex_1'\n",
        "        NAME OF ATTR-NONE IS 'root' AN-C IS ''\n",
        "        TYPE OF AN-C IS ATTRIBUTE\n",
        "        SUPPRESS AN-C WHEN ZEROES EVERY NONNUMERIC ELEMENT WHEN SPACES.\n",
        "    STOP RUN.\n",
    );
    let (_, s_xml) = lower_cobol(xml_bad_src, Dialect::Gnu)?;
    assert!(s_xml.error_count() >= 25);
    Ok(())
}

/// Covers `adapt_dialect_figurative_move`, `validate_figurative_move` (`-std=mf` / `-std=acu` raw byte fill & `ALL` tiling),
/// and `-fdump` variable/file/dynamic-base instrumentation in `m13_exceptions`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn mf_acu_figurative_to_numeric_and_fdump_sema_closure() -> Result<()> {
    let fig_src = concat!(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. FIGTST.\n",
        "DATA DIVISION.\nWORKING-STORAGE SECTION.\n",
        "01 N-INT PIC 9(4).\n",
        "01 N-DEC PIC 99V99.\n",
        "01 N-FLT COMP-1.\n",
        "01 A-STR PIC X(4).\n",
        "PROCEDURE DIVISION.\n",
        "    MOVE SPACES TO N-INT.\n",
        "    MOVE SPACES TO A-STR.\n",
        "    MOVE ALL 'A1' TO N-INT.\n",
        "    MOVE ALL '21' TO N-INT.\n",
        "    MOVE ALL '21' TO N-DEC.\n",
        "    MOVE ALL '21' TO N-FLT.\n",
        "    MOVE ALL '' TO N-INT.\n",
        "    STOP RUN.\n",
    );
    let mf_default = DialectConfig::for_dialect(Dialect::MicroFocus);
    let _ignored = lower_with_dialect_cfg(fig_src, &mf_default)?;

    let mut mf_raw = DialectConfig::for_dialect(Dialect::MicroFocus);
    let _ignored = mf_raw.feature_rules.insert(
        coblang_diag::FeatureRuleKey::MoveNonNumericLitToNumericIsZero,
        coblang_diag::FeatureDisposition::Error,
    );
    let sk_mf_raw = lower_with_dialect_cfg(fig_src, &mf_raw)?;
    assert_eq!(sk_mf_raw.error_count(), 0);

    let acu_cfg = DialectConfig::for_dialect(Dialect::Acu);
    let _ignored = lower_with_dialect_cfg(fig_src, &acu_cfg)?;

    let dump_src = concat!(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. DMPTST.\n",
        "ENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\n",
        "    SELECT F1 ASSIGN TO 'f1.dat' FILE STATUS IS F1-ST.\n",
        "    SELECT F2 ASSIGN TO 'f2.dat'.\n",
        "DATA DIVISION.\nFILE SECTION.\n",
        "FD F1.\n01 F1-REC PIC X(4).\n",
        "FD F2.\n01 F2-REC PIC X(4).\n",
        "WORKING-STORAGE SECTION.\n",
        "01 F1-ST PIC XX.\n",
        "01 Z-LEAD PIC S99 SIGN IS LEADING.\n",
        "01 Z-TR-SEP PIC S99 SIGN IS TRAILING SEPARATE.\n",
        "01 Z-LD-SEP PIC S99 SIGN IS LEADING SEPARATE.\n",
        "01 PK-S PIC S9(3) COMP-3.\n",
        "01 PK-6 PIC 9(3) COMP-6.\n",
        "01 B-CX PIC X COMP-X.\n",
        "01 B-BE PIC 9(4) COMP.\n",
        "01 B-NA PIC S9(4) COMP-5.\n",
        "01 FLAG-V PIC X.\n   88 IS-YES VALUE 'Y'.\n",
        "01 TBL-G.\n   05 T1 OCCURS 2.\n      10 T2 PIC X OCCURS 2.\n",
        "01 BSD-REC BASED.\n   05 BSD-F PIC X(4).\n",
        "PROCEDURE DIVISION.\n",
        "    OPEN INPUT F1 F2.\n",
        "    ALLOCATE BSD-REC INITIALIZED.\n",
        "    PERFORM SUB-P.\n",
        "    CLOSE F1 F2.\n",
        "SUB-P.\n",
        "    MOVE 'A' TO BSD-F.\n",
    );
    let mut dump_all = DialectConfig::for_dialect(Dialect::Gnu);
    dump_all.dump_divisions_mask.enable_all();
    let sk_dmp = lower_with_dialect_cfg(dump_src, &dump_all)?;
    assert_eq!(sk_dmp.error_count(), 0);

    let mut dump_ws = DialectConfig::for_dialect(Dialect::Gnu);
    dump_ws
        .dump_divisions_mask
        .enable_scope(coblang_diag::DumpDivisionScope::WorkingStorage);
    let sk_ws = lower_with_dialect_cfg(dump_src, &dump_ws)?;
    assert_eq!(sk_ws.error_count(), 0);
    Ok(())
}
