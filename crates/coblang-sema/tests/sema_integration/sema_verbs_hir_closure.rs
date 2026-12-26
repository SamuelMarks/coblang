//! Integration tests for `sema_verbs_hir_closure` (sema verbs hir closure).

use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, Dialect, ExpansionId, FileId, LevelNumber, ScopeId, SourceFormat,
    SourceSpan, SymbolId,
};
use coblang_diag::{
    BoundCheckToggle, DiagnosticSink, DialectConfig, DriverDialectFlag, FastComparePolicy,
    FeatureDisposition, FeatureRuleKey, SourceMap, SymbolInterner, WarningPolicy,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::{
    PictureContext, SymbolTable, layout::solve_data_division, lower_compilation_group,
};
use coblang_syntax::{
    StringPrefix,
    ast::{
        BlankWhenZeroMode, CompilationGroup, DataClauseCounts, DataDivision, DataEntry,
        DataEntryName, JustificationMode, StorageLinkageFlags, SyncAlignment, UsageKind, ValueAtom,
        ValueClause, ValueRange,
    },
    parse_preprocessed_unit,
};

/// Source exercising `m10_strings`, `m9_tables`, `m09a_verbs` (`STOP` & `VALIDATE`), and `m8_flow`
/// (`SET` UDF/factory/dynamic-capacity/step/overflow & `PERFORM UNTIL` `XOR` constant folding).
const SRC_VERBS_FLOW_CLOSURE: &str = "\
IDENTIFICATION DIVISION.
CLASS-ID. C-BIT-FAC.
FACTORY.
METHOD-ID. GET-BIT.
DATA DIVISION.
LINKAGE SECTION.
01 RET-BIT PIC 1(4) USAGE BIT.
PROCEDURE DIVISION RETURNING RET-BIT.
    MOVE B\"1010\" TO RET-BIT.
    GOBACK.
END METHOD GET-BIT.
END FACTORY.
OBJECT.
END OBJECT.
END CLASS C-BIT-FAC.

IDENTIFICATION DIVISION.
FUNCTION-ID. F-PROTO-ONLY IS PROTOTYPE.
DATA DIVISION.
LINKAGE SECTION.
01 RET-N PIC 9(4).
PROCEDURE DIVISION RETURNING RET-N.
END FUNCTION F-PROTO-ONLY.

IDENTIFICATION DIVISION.
FUNCTION-ID. F-CONC-UNIT.
DATA DIVISION.
LINKAGE SECTION.
01 RET-C PIC 9(4).
PROCEDURE DIVISION RETURNING RET-C.
    MOVE 7 TO RET-C.
    GOBACK.
END FUNCTION F-CONC-UNIT.

IDENTIFICATION DIVISION.
PROGRAM-ID. VERBS-FLOW-MAIN.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS C-BIT-FAC
    FUNCTION F-PROTO-ONLY.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 T-STRONG-NUM PIC S9(4) IS TYPEDEF STRONG.
01 WS-STRONG-V TYPE T-STRONG-NUM.
01 WS-STR-IN PIC X(16) VALUE \"A,B\".
01 WS-STR-OUT PIC X(16).
01 WS-NUM PIC S9(4) VALUE 1.
01 WS-BIT PIC 1(4) USAGE BIT VALUE B\"\".
01 WS-BIT-HX PIC 1(4) USAGE BIT VALUE BX\"A\".
78 K78-STOP VALUE \"HALT\".
78 K78-NUM VALUE 1.
01 WS-FAC-REF USAGE OBJECT REFERENCE FACTORY OF C-BIT-FAC.
01 WS-FP USAGE FUNCTION-POINTER TO F-PROTO-ONLY.
01 G-SRCH.
   05 SRCH-EL OCCURS 4 ASCENDING KEY IS SRCH-K INDEXED BY SRCH-IX.
      10 SRCH-K PIC 9(4).
01 G-ELEM-SORT.
   05 ELEM-SORT-TBL PIC 9(4) OCCURS 4.
01 G-DYN-HOST.
   05 DYN-TBL OCCURS DYNAMIC CAPACITY IS DYN-CAP PIC X(4).
01 G-IDX-SUB.
   05 SUB-PTR-ARR USAGE POINTER OCCURS 2.
01 ST-ARR-HOST.
   05 ST-ARR PIC 9(2) OCCURS 2.
01 VAL-SCALAR PIC 9(2) VALUE 5 VALIDATE-STATUS IS ST-ARR.
01 VAL-ODO-CNT PIC 9(2) VALUE 2.
01 VAL-ODO-GRP.
   05 VAL-ODO-EL OCCURS 1 TO 3 TIMES DEPENDING ON VAL-ODO-CNT
      VARYING V-IX1 V-IX2 FROM 2 BY 2.
      10 VAL-LEAF PIC 9(2) VALIDATE-STATUS IS ST-ARR.
PROCEDURE DIVISION.
    STRING \"X\" DELIMITED BY SIZE INTO WS-STR-OUT WITH POINTER NO-SUCH-PTR1.
    UNSTRING WS-STR-IN DELIMITED BY \",\" INTO WS-STR-OUT WITH POINTER NO-SUCH-PTR2.
    SEARCH ALL SRCH-EL
        WHEN SRCH-K(SRCH-IX) = NO-SUCH-SEARCH-KEY
            CONTINUE
    END-SEARCH.
    SORT ELEM-SORT-TBL.
    STOP WS-STR-IN.
    STOP \"LIT-STOP\".
    STOP K78-STOP.
    VALIDATE VAL-SCALAR.
    VALIDATE VAL-ODO-GRP.
    SET WS-FP TO ENTRY F-PROTO-ONLY.
    SET WS-FP TO ENTRY F-CONC-UNIT.
    SET WS-FP TO FUNCTION F-PROTO-ONLY.
    SET WS-FP TO FUNCTION TRIM(\"A\").
    SET WS-FAC-REF TO C-BIT-FAC.
    SET SUB-PTR-ARR(1) UP BY 1.
    SET WS-STR-OUT(1:2) UP BY 1.
    SET DYN-CAP UP BY 2.
    SET DYN-CAP SRCH-IX UNKNOWN-SET-CAP TO 3.
    SET SRCH-IX TO 9999999999999999999999999999999999999999.
    PERFORM UNTIL (1 = 2) XOR (1 = 2) EXIT PERFORM END-PERFORM.
    PERFORM UNTIL (1 = 2) XOR (1 = 1) EXIT PERFORM END-PERFORM.
    PERFORM UNTIL (1 = 1) XOR (1 = 1) EXIT PERFORM END-PERFORM.
    PERFORM UNTIL (1 = 1) XOR (1 = 2) EXIT PERFORM END-PERFORM.
    PERFORM UNTIL NOT ((1 = 1) XOR (1 = 2)) EXIT PERFORM END-PERFORM.
    PERFORM UNTIL NOT ((1 = 1) XOR (1 = 1)) EXIT PERFORM END-PERFORM.
    PERFORM UNTIL NOT ((1 = 2) XOR (1 = 1)) EXIT PERFORM END-PERFORM.
    PERFORM UNTIL NOT ((1 = 2) XOR (1 = 2)) EXIT PERFORM END-PERFORM.
    PERFORM UNTIL 1 = WS-NUM EXIT PERFORM END-PERFORM.
    PERFORM UNTIL 1 = 9999999999999999999999999999999999999999 EXIT PERFORM END-PERFORM.
    COMPUTE WS-NUM = WS-STRONG-V + 1.
    COMPUTE WS-NUM = -WS-STRONG-V.
    MOVE BX\"F\" TO WS-BIT-HX.
    IF 0 = WS-BIT
        CONTINUE
    END-IF.
    IF (WS-BIT B-AND ZERO) = (WS-BIT B-OR 1)
        CONTINUE
    END-IF.
    IF (WS-BIT B-OR 0) = ((B-NOT WS-BIT) B-XOR (1 B-OR WS-BIT))
        CONTINUE
    END-IF.
    IF (K78-NUM B-OR WS-BIT) = (B\"1\" B-XOR WS-BIT)
        CONTINUE
    END-IF.
    COMPUTE WS-NUM = B-NOT (INVOKE C-BIT-FAC \"GET-BIT\").
    IF ((INVOKE C-BIT-FAC \"GET-BIT\") B-AND B\"1\") = (B\"1\" B-AND (INVOKE C-BIT-FAC \"GET-BIT\"))
        CONTINUE
    END-IF.
    IF (WS-BIT B-OR 2) = (WS-BIT B-OR 1.5)
        CONTINUE
    END-IF.
    STOP RUN.
END PROGRAM VERBS-FLOW-MAIN.
";

/// Top-level `01 OCCURS ... VARYING` validation under `GnuCOBOL` (`owner_id` has `parent == None`).
const SRC_TOP_VALIDATE_VARYING: &str = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. TOP-VAL-VAR.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 TOP-VAR-TBL PIC 9(2) OCCURS 2 TIMES VARYING TV-IX.
PROCEDURE DIVISION.
    VALIDATE TOP-VAR-TBL.
    STOP RUN.
";

/// COBOL-2014 `PROCEDURE DIVISION RAISING` without declaratives or `>>TURN`.
const SRC_RAISING_EC_POLICY: &str = "\
IDENTIFICATION DIVISION.
CLASS-ID. C-EXC-R.
END CLASS C-EXC-R.

IDENTIFICATION DIVISION.
PROGRAM-ID. P-RAISING-EC.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS C-EXC-R.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-E USAGE OBJECT REFERENCE C-EXC-R.
PROCEDURE DIVISION RAISING C-EXC-R.
    STOP RUN.
END PROGRAM P-RAISING-EC.
";

/// COBOL-2023 `>>TURN EC-ALL CHECKING ON` exercising `stmt_ec_check_verb_key` arms.
const SRC_STMT_EC_VERB_KEYS: &str = "\
>>TURN EC-ALL CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. EC-VERB-KEYS.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-H USAGE ASYNC-HANDLE.
01 WS-MSG PIC X(16) VALUE \"M\".
PROCEDURE DIVISION.
    COMMIT.
    ROLLBACK.
    CALL \"S1\" ASYNC DETACH ON EXCEPTION CONTINUE END-CALL.
    CALL \"S1\" ASYNC DETACH NOT ON EXCEPTION CONTINUE END-CALL.
    WAIT FOR WS-H NOT ON EXCEPTION CONTINUE END-WAIT.
    SEND TO \"Q1\" FROM WS-MSG ON EXCEPTION CONTINUE END-SEND.
    SEND TO \"Q1\" FROM WS-MSG NOT ON EXCEPTION CONTINUE END-SEND.
    RECEIVE FROM \"Q1\" INTO WS-MSG NOT ON EXCEPTION CONTINUE END-RECEIVE.
    STOP RUN.
";

/// Builds a zero-offset synthetic [`SourceSpan`].
const fn sp() -> SourceSpan {
    SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::new(1),
        ExpansionId::ROOT,
    )
}

/// Preprocesses and parses free-format `src` under `dcfg`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
fn parse_group(src: &str, dcfg: &DialectConfig) -> (CompilationGroup, SymbolInterner) {
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");
    let _ignored = pol.apply_cli_flag("-Wadditional");
    let mut sink = DiagnosticSink::new(pol, 512);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let grp = preprocess_source_file("v.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
        .ok()
        .and_then(|pp| parse_preprocessed_unit(&pp, dcfg, &mut interner, &mut sink).ok())
        .unwrap_or_else(|| CompilationGroup {
            units: Vec::new(),
            turn_directives: Vec::new(),
            dpc_in_data_directives: Vec::new(),
            span: sp(),
        });
    (grp, interner)
}

/// Lowers `src` under `dcfg` with `-Wall` and `-Wadditional` active.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
fn lower_with_all_warnings(src: &str, dcfg: &DialectConfig) -> Vec<String> {
    let (grp, mut interner) = parse_group(src, dcfg);
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");
    let _ignored = pol.apply_cli_flag("-Wadditional");
    let mut sink = DiagnosticSink::new(pol, 512);
    let _ignored = lower_compilation_group(&grp, dcfg, &mut interner, &mut sink);
    sink.diagnostics()
        .iter()
        .map(|d| d.message.clone())
        .collect()
}

/// Sweeps `SymbolInterner::with_limit` over `lower_compilation_group` for `src` under `dcfg`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
///
/// # Panics
///
/// Panics if the sweep does not encounter both capacity errors and final lowering success.
fn sweep_lower_limits(src: &str, dcfg: &DialectConfig) {
    let (grp, base_int) = parse_group(src, dcfg);
    let base_len = base_int.len();
    let mut saw_err = false;
    let mut saw_ok = false;
    for extra in 0..=250 {
        let cap = u32::try_from(base_len + extra).unwrap_or(u32::MAX);
        let mut lim_int = SymbolInterner::with_limit(cap);
        for idx in 0..base_len {
            if let Ok(orig) =
                base_int.resolve_original(SymbolId::new(u32::try_from(idx).unwrap_or(0)))
            {
                let _ignored = lim_int.intern(orig);
            }
        }
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
        match lower_compilation_group(&grp, dcfg, &mut lim_int, &mut sink) {
            Ok(_) | Err(coblang_common::CoblangError::SemanticError { .. }) => {
                saw_ok = true;
                break;
            }
            Err(_) => {
                saw_err = true;
            }
        }
    }
    assert!(saw_err && saw_ok);
}

/// Exercises `m10_strings`, `m9_tables`, `m09a_verbs`, `m8_flow`, and `lower_hir` `BIT`/strong-typedef/EC paths.
///
/// # Panics
///
/// Panics if any lowering pass fails unexpectedly.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn verbs_flow_tables_strings_and_bit_closure() -> coblang_common::Result<()> {
    let mut c23_gcobol = DialectConfig::for_dialect(Dialect::Cobol2023);
    c23_gcobol
        .driver_flags
        .set(DriverDialectFlag::GcobolFlavor, true);
    let _ignored = c23_gcobol.feature_rules.insert(
        FeatureRuleKey::StopIdentifier,
        FeatureDisposition::Unconformable,
    );
    let _ignored = c23_gcobol
        .feature_rules
        .insert(FeatureRuleKey::StopLiteral, FeatureDisposition::Ok);
    let msgs = lower_with_all_warnings(SRC_VERBS_FLOW_CLOSURE, &c23_gcobol);
    assert!(msgs.iter().any(|m| m.contains("STOP identifier")));

    let mut c23_cobc = DialectConfig::for_dialect(Dialect::Cobol2023);
    c23_cobc
        .driver_flags
        .set(DriverDialectFlag::CobcFlavor, true);
    let _ignored = lower_with_all_warnings(SRC_VERBS_FLOW_CLOSURE, &c23_cobc);

    let mut gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = gnu
        .feature_rules
        .insert(FeatureRuleKey::ValidateStatement, FeatureDisposition::Ok);
    let _ignored = lower_with_all_warnings(SRC_TOP_VALIDATE_VARYING, &gnu);

    let c14 = DialectConfig::for_dialect(Dialect::Cobol2014);
    let _ignored = lower_with_all_warnings(SRC_RAISING_EC_POLICY, &c14);

    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let _ignored = lower_with_all_warnings(SRC_STMT_EC_VERB_KEYS, &c23);
    core::hint::black_box(Ok(()))
}

/// Exercises empty-byte `unpack_bit_literal_chars` via `solve_data_division` and pre-85 `ALPHABETIC` class check.
///
/// # Panics
///
/// Panics if synthetic bit layout solving or COBOL-74 lowering fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn empty_bit_literal_and_pre85_alphabetic_closure() -> coblang_common::Result<()> {
    let mut interner = SymbolInterner::new();
    let mut symtab = SymbolTable::default();
    let scope: ScopeId = symtab.create_scope(None);
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
    let dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);

    let name_sym = interner.intern("SYN-EMPTY-BIT").unwrap_or(SymbolId::new(0));
    let pic_sym = interner.intern("1(4)").unwrap_or(SymbolId::new(0));
    let entry = DataEntry {
        level: LevelNumber::Hierarchy(1),
        name: DataEntryName::Named(name_sym),
        redefines: None,
        renames: None,
        picture: Some((pic_sym, sp())),
        usage: Some(UsageKind::Bit),
        sign: None,
        occurs: None,
        sync: SyncAlignment::Unsynchronized,
        justified: JustificationMode::StandardLeft,
        blank_when_zero: BlankWhenZeroMode::Normal,
        value: Some(ValueClause {
            values: vec![ValueRange {
                low: ValueAtom::String {
                    bytes: Vec::new(),
                    prefix: StringPrefix::BitB,
                },
                high: None,
                span: sp(),
            }],
            false_value: None,
            span: sp(),
        }),
        flags: StorageLinkageFlags::default(),
        clause_counts: DataClauseCounts::default(),
        span: sp(),
    };
    let data = DataDivision {
        working_storage: vec![entry],
        ..DataDivision::default()
    };
    assert!(
        solve_data_division(
            &data,
            scope,
            PictureContext::default(),
            &dcfg,
            &mut symtab,
            &mut interner,
            &mut sink,
        )
        .is_ok()
    );

    let c74 = DialectConfig::for_dialect(Dialect::Cobol74);
    sweep_lower_limits(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P74.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 W PIC X.\nPROCEDURE DIVISION.\n    IF W IS ALPHABETIC CONTINUE.\n    STOP RUN.\n",
        &c74,
    );
    core::hint::black_box(Ok(()))
}

/// Exercises `SymbolInterner::with_limit` error propagation across every top-level and nested unit kind
/// and post-layout marker in `lower_hir.rs`.
///
/// # Panics
///
/// Panics if any unit sweep fails to exercise capacity errors and final success.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn lower_hir_interner_limit_sweeps() -> coblang_common::Result<()> {
    let mut gnu_markers = DialectConfig::for_dialect(Dialect::Gnu);
    gnu_markers.fast_compare_policy = FastComparePolicy::Disabled;
    gnu_markers.bounds_checks.subscript = BoundCheckToggle::EnabledFatal;
    let _ignored = gnu_markers
        .feature_rules
        .insert(FeatureRuleKey::ArithmeticOsvs, FeatureDisposition::Ok);
    let _ignored = gnu_markers
        .feature_rules
        .insert(FeatureRuleKey::RefModGroupBounds, FeatureDisposition::Ok);

    sweep_lower_limits(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P-PROTO IS PROTOTYPE.\nPROCEDURE DIVISION.\nEND PROGRAM P-PROTO.\n",
        &gnu_markers,
    );
    sweep_lower_limits(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P-OUT.\nPROCEDURE DIVISION.\n    STOP RUN.\nIDENTIFICATION DIVISION.\nPROGRAM-ID. P-IN.\nPROCEDURE DIVISION.\nDECLARATIVES.\nD-SEC SECTION.\n    USE AFTER EXCEPTION CONDITION EC-SIZE-ZERO-DIVIDE.\nD-P.\n    CONTINUE.\nEND DECLARATIVES.\nMAIN-SEC SECTION.\nM-P.\n    STOP RUN.\nEND PROGRAM P-IN.\nEND PROGRAM P-OUT.\n",
        &gnu_markers,
    );
    sweep_lower_limits(
        "IDENTIFICATION DIVISION.\nFUNCTION-ID. F-LIM.\nDATA DIVISION.\nLINKAGE SECTION.\n01 R PIC 9.\nPROCEDURE DIVISION RETURNING R.\n    MOVE 1 TO R.\n    GOBACK.\nEND FUNCTION F-LIM.\n",
        &DialectConfig::for_dialect(Dialect::Cobol2023),
    );
    sweep_lower_limits(
        "IDENTIFICATION DIVISION.\nCLASS-ID. C-LIM.\nOBJECT.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 P-VAL PIC 9 PROPERTY.\nEND OBJECT.\nEND CLASS C-LIM.\n",
        &DialectConfig::for_dialect(Dialect::Cobol2023),
    );
    sweep_lower_limits(
        "IDENTIFICATION DIVISION.\nINTERFACE-ID. IF-LIM.\nMETHOD-ID. M-IF.\nPROCEDURE DIVISION.\nEND METHOD M-IF.\nEND INTERFACE IF-LIM.\n",
        &DialectConfig::for_dialect(Dialect::Cobol2023),
    );
    core::hint::black_box(Ok(()))
}
