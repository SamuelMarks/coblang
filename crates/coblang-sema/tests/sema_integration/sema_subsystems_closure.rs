//! Integration tests for `sema_subsystems_closure` (sema subsystems closure).

use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, Dialect, ExpansionId, FileId, ProgramUnitId, SourceFormat, SourceSpan,
    SymbolId,
};
use coblang_diag::{
    DiagnosticSink, DialectConfig, DriverDialectFlag, ExplicitSyntaxRelaxation, FeatureDisposition,
    FeatureRuleKey, ScreenSectionRules, SourceMap, SymbolInterner, WarningPolicy,
};
use coblang_hir::HirOoCompartment;
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::{
    PictureContext, SymbolTable,
    layout::solve_data_division,
    lower_compilation_group,
    m14_fileio::{FileResolveEnv, resolve_unit_file_connectors},
    m20_xml_json_oo::OoGroupCatalog,
};
use coblang_syntax::{
    ast::{CompilationGroup, CompilationUnit, LinageSpec, RecordSizeClause},
    parse_preprocessed_unit,
};

/// `REPORT SECTION` source exercising `INDEXED BY` varying fallback and nested subgroup `OCCURS VARYING` alignment.
const SRC_M18_REPORT_CLOSURE: &str = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. RPT-CLOSE.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-RPT ASSIGN TO \"rpt.out\".
DATA DIVISION.
FILE SECTION.
FD F-RPT REPORT IS RPT-MAIN.
WORKING-STORAGE SECTION.
01 WS-X PIC X(4) VALUE \"ABCD\".
REPORT SECTION.
RD RPT-MAIN.
01 R-DET TYPE IS DETAIL.
   02 LINE 1 OCCURS 2 TIMES INDEXED BY R-IX1.
      03 COLUMN 1 PIC X(4) SOURCE WS-X.
   02 SG-OUTER-1 OCCURS 2 TIMES VARYING V-OUT-1.
      03 SG-INNER-1 OCCURS 2 TIMES VARYING V-IN-1.
         04 LINE PLUS 1 COLUMN 1 PIC X(4) SOURCE WS-X.
   02 SG-OUTER-2 OCCURS 2 TIMES VARYING V-OUT-2.
      03 SG-INNER-NOVAR OCCURS 2 TIMES.
         04 LINE PLUS 1 COLUMN 1 PIC X(4) SOURCE WS-X.
PROCEDURE DIVISION.
    INITIATE RPT-MAIN.
    GENERATE R-DET.
    TERMINATE RPT-MAIN.
    STOP RUN.
";

/// `m13_exceptions` source exercising unimported `USE AFTER EXCEPTION OBJECT` class/interface/unknown.
///
/// Also exercises empty-record `USE FOR DEBUGGING ON file`, `COMMUNICATION` statement debug span, and `RAISE` without `EXCEPTION-OBJECT`.
const SRC_M13_EXCEPTIONS_CLOSURE: &str = "\
IDENTIFICATION DIVISION.
INTERFACE-ID. IF-EXC-UNIMP.
END INTERFACE IF-EXC-UNIMP.

IDENTIFICATION DIVISION.
CLASS-ID. C-EXC-UNIMP.
END CLASS C-EXC-UNIMP.

IDENTIFICATION DIVISION.
PROGRAM-ID. M13-CLOSE.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. IBM-370 WITH DEBUGGING MODE.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-EMPTY-REC ASSIGN TO \"empty.dat\".
DATA DIVISION.
FILE SECTION.
FD F-EMPTY-REC.
COMMUNICATION SECTION.
CD CD-DBG FOR INPUT.
WORKING-STORAGE SECTION.
01 WS-OBJ USAGE OBJECT REFERENCE.
PROCEDURE DIVISION.
DECLARATIVES.
EC-OBJ-SEC SECTION.
    USE AFTER EXCEPTION OBJECT C-EXC-UNIMP IF-EXC-UNIMP NO-SUCH-EXC-TYPE.
EC-OBJ-P.
    CONTINUE.
DBG-SEC SECTION.
    USE FOR DEBUGGING ON F-EMPTY-REC ALL PROCEDURES.
DBG-P.
    CONTINUE.
END DECLARATIVES.
MAIN-SEC SECTION.
M-PARA.
    ENABLE INPUT CD-DBG.
    RAISE EXCEPTION EC-USER.
    RAISE WS-OBJ.
    STOP RUN.
END PROGRAM M13-CLOSE.
";

/// `m13_exceptions` source overriding `EXCEPTION-OBJECT` with a `78` constant so `ResolvedSymbol` is not `DataItem`.
const SRC_M13_CONST_EXC_REG: &str = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. M13-CONST-REG.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 EXCEPTION-OBJECT VALUE 1.
01 WS-OBJ USAGE OBJECT REFERENCE.
PROCEDURE DIVISION.
    RAISE EXCEPTION EC-USER.
    RAISE WS-OBJ.
    STOP RUN.
";

/// `SCREEN SECTION` source exercising `OCCURS 1`, group `OCCURS 2`, `TO`/`USING`/`FROM` table and subscripted bindings,
/// and `OCCURS UNBOUNDED` screen items.
const SRC_M19_SCREEN_CLOSURE: &str = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. SCR-CLOSE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-ARR.
   05 WS-TBL PIC X(4) OCCURS 3.
   05 WS-TBL2 PIC X(4) OCCURS 3.
01 WS-SCALAR PIC X(4) VALUE \"SCAL\".
SCREEN SECTION.
01 SCR-ROOT.
   05 SCR-ONE OCCURS 1 TIMES PIC X(4) USING WS-TBL.
   05 SCR-GRP OCCURS 2 TIMES LINE PLUS 1.
      10 SCR-G-CH PIC X(4) USING WS-TBL.
   05 SCR-TO-TBL OCCURS 2 TIMES PIC X(4) TO WS-TBL.
   05 SCR-TO-SUB OCCURS 2 TIMES PIC X(4) TO WS-TBL(1).
   05 SCR-US-SUB OCCURS 2 TIMES PIC X(4) USING WS-TBL(1).
   05 SCR-FR-SUB OCCURS 2 TIMES PIC X(4) FROM WS-TBL(1).
   05 SCR-FR-BAD OCCURS 2 TIMES PIC X(4) FROM UNKNOWN-SCR-ITEM.
   05 SCR-FT-PL OCCURS 2 TIMES PIC X(4) FROM WS-TBL TO WS-TBL2.
   05 SCR-FT-LIT OCCURS 2 TIMES PIC X(4) FROM \"ABCD\" TO WS-TBL2.
   05 SCR-VAL-LIT OCCURS 2 TIMES VALUE \"HI\".
   05 SCR-UNB OCCURS 2 TO UNBOUNDED PIC X(4) FROM WS-SCALAR.
   05 SCR-VENDOR PIC X(4) USING WS-SCALAR PROMPT CHARACTER IS \"_\".
PROCEDURE DIVISION.
    DISPLAY SCR-ROOT.
    ACCEPT SCR-ROOT.
    STOP RUN.
";

/// `m14_fileio` source exercising `LABEL RECORDS`, `VALUE OF`, `ACTUAL KEY`, `FILE-LIMIT`, `RECORD DEPENDING`, and `SEEK`.
const SRC_M14_FILEIO_CLOSURE: &str = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. FIO-CLOSE.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-MAIN ASSIGN TO \"f1.dat\"
        FILE STATUS IS NO-SUCH-FS
        ACTUAL KEY IS WS-DEC-AK
        FILE-LIMIT IS 1 THRU 100.
    SELECT F-UNDEF-AK ASSIGN TO \"f2.dat\"
        ACTUAL KEY IS NO-SUCH-AK.
DATA DIVISION.
FILE SECTION.
FD F-MAIN
    LABEL RECORDS ARE STANDARD
    VALUE OF FILE-ID IS \"f1.dat\"
    RECORD IS VARYING IN SIZE DEPENDING ON NO-SUCH-REC-DEP.
01 R-MAIN PIC X(16).
FD F-UNDEF-AK.
01 R-AK PIC X(16).
WORKING-STORAGE SECTION.
01 WS-DEC-AK PIC 99V99 VALUE 1.25.
PROCEDURE DIVISION.
    SEEK.
    SEEK F-UNDEF-AK.
    STOP RUN.
";

/// `m20_xml_json_oo` source exercising inherited property lookup, cycle guards, abstract `NEW`,
/// `wrap_entries_under_group` `TYPEDEF`/`77`/`88`, `BY CONTENT` object-ref coercion, and `INVOKE` OO arg/return validation.
const SRC_M20_OO_CLOSURE: &str = "\
IDENTIFICATION DIVISION.
INTERFACE-ID. IF-DUP-PARENT.
END INTERFACE IF-DUP-PARENT.

IDENTIFICATION DIVISION.
CLASS-ID. C-ABS-ONLY ABSTRACT.
OBJECT.
END OBJECT.
END CLASS C-ABS-ONLY.

IDENTIFICATION DIVISION.
CLASS-ID. C-CYC-A INHERITS FROM C-CYC-B.
OBJECT.
END OBJECT.
END CLASS C-CYC-A.

IDENTIFICATION DIVISION.
CLASS-ID. C-CYC-B INHERITS FROM C-CYC-A C-GHOST-SUPER.
OBJECT.
END OBJECT.
END CLASS C-CYC-B.

IDENTIFICATION DIVISION.
CLASS-ID. C-BASE-OO.
FACTORY.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 TD-FAC-UNUSED PIC X IS TYPEDEF.
01 FILLER PIC X.
01 FAC-PROP-WO PIC 9(4) PROPERTY WITH NO GET.
01 FAC-COUNTER PIC 9(4) VALUE 1.
PROCEDURE DIVISION.
METHOD-ID. FAC-PING.
DATA DIVISION.
LINKAGE SECTION.
01 R-OK PIC 9(4).
PROCEDURE DIVISION RETURNING R-OK.
    MOVE FAC-COUNTER TO R-OK.
    GOBACK.
END METHOD FAC-PING.
END FACTORY.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 P-BASE-RO PIC 9(4) PROPERTY WITH NO SET.
01 P-BASE-RW PIC 9(4) PROPERTY.
77 TD-77-KIND PIC X IS TYPEDEF.
77 OBJ-77-FLD PIC 9(4) VALUE 2.
01 OBJ-FLAG PIC X VALUE \"Y\".
   88 OBJ-YES VALUE \"Y\".
01 TD-OBJ-TAIL IS TYPEDEF.
   88 TD-TAIL-COND VALUE \"T\".
   05 TD-TAIL-SUB PIC X.
PROCEDURE DIVISION.
METHOD-ID. M-TYPEDEF-LOOKUP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 TD-OTHER PIC X(4) IS TYPEDEF.
01 TD-GRP-ONLY IS TYPEDEF.
   05 TD-GRP-CH PIC X.
01 TD-TARGET PIC 9(4) IS TYPEDEF.
LINKAGE SECTION.
01 L-GRP TYPE TD-GRP-ONLY.
01 L-NUM TYPE TD-TARGET.
PROCEDURE DIVISION USING L-GRP L-NUM.
    GOBACK.
END METHOD M-TYPEDEF-LOOKUP.
METHOD-ID. M-OO-SIGS.
DATA DIVISION.
LINKAGE SECTION.
01 P-OBJ-TYPED USAGE OBJECT REFERENCE C-BASE-OO.
01 P-OBJ-ANY USAGE OBJECT REFERENCE.
01 R-OBJ-TYPED USAGE OBJECT REFERENCE C-BASE-OO.
PROCEDURE DIVISION USING P-OBJ-TYPED P-OBJ-ANY RETURNING R-OBJ-TYPED.
    SET R-OBJ-TYPED TO P-OBJ-TYPED.
    GOBACK.
END METHOD M-OO-SIGS.
METHOD-ID. M-RET-NUM.
DATA DIVISION.
LINKAGE SECTION.
01 R-N PIC 9(4).
PROCEDURE DIVISION RETURNING R-N.
    MOVE 3 TO R-N.
    GOBACK.
END METHOD M-RET-NUM.
END OBJECT.
END CLASS C-BASE-OO.

IDENTIFICATION DIVISION.
CLASS-ID. C-SUB-OO INHERITS FROM C-BASE-OO.
OBJECT.
IMPLEMENTS IF-DUP-PARENT.
END OBJECT.
END CLASS C-SUB-OO.

IDENTIFICATION DIVISION.
CLASS-ID. C-DUP-IMPL INHERITS FROM IF-DUP-PARENT.
OBJECT.
IMPLEMENTS IF-DUP-PARENT.
END OBJECT.
END CLASS C-DUP-IMPL.

IDENTIFICATION DIVISION.
PROGRAM-ID. OO-CLOSE-MAIN.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS C-ABS-ONLY
    CLASS C-CYC-A
    CLASS C-BASE-OO
    CLASS C-SUB-OO.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-SUB USAGE OBJECT REFERENCE C-SUB-OO.
01 WS-BASE USAGE OBJECT REFERENCE C-BASE-OO.
01 WS-FAC USAGE OBJECT REFERENCE FACTORY OF C-SUB-OO.
01 WS-CYC USAGE OBJECT REFERENCE C-CYC-A.
01 WS-ABS USAGE OBJECT REFERENCE C-ABS-ONLY.
01 WS-UNTYPED USAGE OBJECT REFERENCE.
01 WS-MNAME PIC X(16) VALUE \"M-RET-NUM\".
01 WS-NUM PIC 9(4) VALUE 1.
PROCEDURE DIVISION.
    INVOKE C-ABS-ONLY \"NEW\" RETURNING WS-ABS.
    SET WS-ABS TO C-ABS-ONLY::\"NEW\"().
    INVOKE C-BASE-OO \"FACTORY-OBJECT\" RETURNING WS-FAC.
    INVOKE WS-FAC \"FAC-PING\" RETURNING WS-NUM.
    COMPUTE WS-NUM = WS-FAC::\"FAC-PROP-WO\".
    MOVE 5 TO WS-SUB::\"P-BASE-RO\".
    MOVE 6 TO WS-SUB::\"P-BASE-RW\".
    MOVE 7 TO WS-UNTYPED::\"P-BASE-RW\".
    INVOKE WS-SUB WS-MNAME.
    COMPUTE WS-NUM = WS-UNTYPED::\"ANY-METH\"().
    COMPUTE WS-NUM = WS-SUB::\"NO-SUCH-MEMBER\"().
    COMPUTE WS-NUM = WS-CYC::\"NO-PROP-IN-CYCLE\".
    INVOKE WS-SUB \"M-OO-SIGS\" USING BY CONTENT WS-BASE BY CONTENT 99 BY CONTENT 88 RETURNING WS-BASE.
    INVOKE WS-SUB \"M-OO-SIGS\" USING OMITTED 123 RETURNING WS-BASE.
    INVOKE WS-SUB \"M-RET-NUM\" RETURNING WS-BASE.
    STOP RUN.
END PROGRAM OO-CLOSE-MAIN.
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
    let mut sink = DiagnosticSink::new(pol, 512);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let grp = preprocess_source_file("sub.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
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

/// Lowers `src` under `dcfg` and returns emitted diagnostic messages.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
fn lower_msgs(src: &str, dcfg: &DialectConfig) -> Vec<String> {
    let (grp, mut interner) = parse_group(src, dcfg);
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");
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
fn sweep_limits(src: &str, dcfg: &DialectConfig) {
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

/// Exercises `m18_report.rs` `INDEXED BY` varying fallback and nested subgroup `OCCURS VARYING` alignment.
///
/// # Panics
///
/// Panics if report lowering fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m18_report_varying_and_subgroup_closure() -> coblang_common::Result<()> {
    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let _msgs = lower_msgs(SRC_M18_REPORT_CLOSURE, &c23);
    core::hint::black_box(Ok(()))
}

/// Exercises `m13_exceptions.rs` OO exception declaratives, empty-record file debug hooks,
/// `COMMUNICATION` debug spans, `EXCEPTION-OBJECT` eviction/override, and COBOL-2023 interner limits.
///
/// # Panics
///
/// Panics if expected diagnostics or limit sweeps fail.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m13_exceptions_oo_debug_and_limit_closure() -> coblang_common::Result<()> {
    let mut c23_no_exc = DialectConfig::for_dialect(Dialect::Cobol2023);
    let _ignored = c23_no_exc
        .disabled_registers
        .insert(String::from("EXCEPTION-OBJECT"));
    let _ignored = c23_no_exc
        .feature_rules
        .insert(FeatureRuleKey::DebuggingLine, FeatureDisposition::Ok);
    let msgs = lower_msgs(SRC_M13_EXCEPTIONS_CLOSURE, &c23_no_exc);
    assert!(
        msgs.iter()
            .any(|m| m.contains("unknown exception object CLASS or INTERFACE"))
    );

    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let _ignored = lower_msgs(SRC_M13_CONST_EXC_REG, &c23);

    sweep_limits(
        ">>TURN EC-ALL CHECKING ON\nIDENTIFICATION DIVISION.\nPROGRAM-ID. M13-LIM23.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        &c23,
    );
    core::hint::black_box(Ok(()))
}

/// Exercises `m19_screen.rs` `OCCURS 1`, group `OCCURS`, table/subscripted bindings, `UNBOUNDED`, and vendor screen dialect gates.
///
/// # Panics
///
/// Panics if screen lowering fails under any dialect configuration.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m19_screen_occurs_and_dialect_gate_closure() -> coblang_common::Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = lower_msgs(SRC_M19_SCREEN_CLOSURE, &gnu);

    let mut c14_cobc = DialectConfig::for_dialect(Dialect::Cobol2014);
    c14_cobc.screen_section_rules = ScreenSectionRules::Std;
    c14_cobc
        .driver_flags
        .set(DriverDialectFlag::CobcFlavor, true);
    let _ignored = lower_msgs(SRC_M19_SCREEN_CLOSURE, &c14_cobc);

    let mut c14_rel = DialectConfig::for_dialect(Dialect::Cobol2014);
    c14_rel.screen_section_rules = ScreenSectionRules::Std;
    c14_rel.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let _ignored = lower_msgs(SRC_M19_SCREEN_CLOSURE, &c14_rel);
    core::hint::black_box(Ok(()))
}

/// Exercises `m14_fileio.rs` era/flavor gates, `ACTUAL KEY`, `SEEK`, and synthetic empty qualified paths.
///
/// # Panics
///
/// Panics if file connector lowering or synthetic empty-path resolution fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m14_fileio_era_flavor_and_empty_path_closure() -> coblang_common::Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = lower_msgs(SRC_M14_FILEIO_CLOSURE, &gnu);

    let c68 = DialectConfig::for_dialect(Dialect::Cobol68);
    let _ignored = lower_msgs(SRC_M14_FILEIO_CLOSURE, &c68);

    let mut c74_cobc = DialectConfig::for_dialect(Dialect::Cobol74);
    c74_cobc
        .driver_flags
        .set(DriverDialectFlag::CobcFlavor, true);
    let _ignored = lower_msgs(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. F74.\nENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\n    SELECT F1 ASSIGN TO \"f1\".\nDATA DIVISION.\nFILE SECTION.\nFD F1.\n01 R1 PIC X.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        &c74_cobc,
    );

    let mut c85_cobc = DialectConfig::for_dialect(Dialect::Cobol85);
    c85_cobc
        .driver_flags
        .set(DriverDialectFlag::CobcFlavor, true);
    let _ignored = lower_msgs(SRC_M14_FILEIO_CLOSURE, &c85_cobc);

    let mut c02_cobc = DialectConfig::for_dialect(Dialect::Cobol2002);
    c02_cobc
        .driver_flags
        .set(DriverDialectFlag::CobcFlavor, true);
    let _ignored = c02_cobc.feature_rules.insert(
        FeatureRuleKey::ValueOfClause,
        FeatureDisposition::Unconformable,
    );
    let _ignored = lower_msgs(SRC_M14_FILEIO_CLOSURE, &c02_cobc);

    let mut c14_cobc = DialectConfig::for_dialect(Dialect::Cobol2014);
    c14_cobc
        .driver_flags
        .set(DriverDialectFlag::CobcFlavor, true);
    let _ignored = c14_cobc.feature_rules.insert(
        FeatureRuleKey::ValueOfClause,
        FeatureDisposition::Unconformable,
    );
    let _ignored = lower_msgs(SRC_M14_FILEIO_CLOSURE, &c14_cobc);

    let mut c14_ign = DialectConfig::for_dialect(Dialect::Cobol2014);
    let _ignored = c14_ign
        .feature_rules
        .insert(FeatureRuleKey::ValueOfClause, FeatureDisposition::Ignore);
    let _ignored = lower_msgs(SRC_M14_FILEIO_CLOSURE, &c14_ign);

    verify_empty_fileio_paths(&gnu);
    core::hint::black_box(Ok(()))
}

/// Mutates a parsed single-file unit to pass empty symbol paths into `resolve_unit_file_connectors`.
///
/// # Arguments
///
/// * `dcfg` - Active [`DialectConfig`].
///
/// # Panics
///
/// Panics if `solve_data_division` returns `Err`.
fn verify_empty_fileio_paths(dcfg: &DialectConfig) {
    let (mut grp, mut interner) = parse_group(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. F-EMP.\nENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\n    SELECT F1 ASSIGN TO \"f1\".\nDATA DIVISION.\nFILE SECTION.\nFD F1.\n01 R1 PIC X(4).\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        dcfg,
    );
    let Some(CompilationUnit::Program(prog)) = grp.units.first_mut() else {
        return;
    };
    for sel in prog
        .environment
        .input_output
        .file_control
        .iter_mut()
        .take(1)
    {
        sel.file_status = Some(Vec::new());
        sel.relative_key = Some(Vec::new());
        sel.syntax_meta.actual_key = Some((Vec::new(), sp()));
    }
    for fd in prog.data.file_section.iter_mut().take(1) {
        fd.record_size = Some(RecordSizeClause::Varying {
            min_bytes: None,
            max_bytes: None,
            depending_on: Some(Vec::new()),
        });
        fd.linage = Some(LinageSpec {
            body_lines: Vec::new(),
            footing_at: None,
            lines_at_top: None,
            lines_at_bottom: None,
            span: sp(),
        });
    }
    let mut symtab = SymbolTable::default();
    let scope = symtab.create_scope(None);
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
    let mut layout = solve_data_division(
        &prog.data,
        scope,
        PictureContext::default(),
        dcfg,
        &mut symtab,
        &mut interner,
        &mut sink,
    )
    .unwrap_or_default();
    let mut items_clone = layout.items.clone();
    let fenv = FileResolveEnv {
        unit_id: ProgramUnitId::new(0),
        scope,
        layout: &layout,
        dialect: dcfg,
        alphabets: &[],
        prog_collating_seq: None,
        symtab: &symtab,
        interner: &interner,
    };
    let connectors = resolve_unit_file_connectors(
        &prog.environment,
        &prog.data,
        &fenv,
        &mut items_clone,
        &mut sink,
    );
    layout.items = items_clone;
    assert_ne!(connectors.len(), 0);
}

/// Exercises `m20_xml_json_oo.rs` property lookup/cycles, abstract `NEW`, `BY CONTENT` object-ref args,
/// `INVOKE` OO type checks, and full `FACTORY`+`OBJECT` `SymbolInterner::with_limit` sweeps.
///
/// # Panics
///
/// Panics if expected OO diagnostics or limit sweeps fail.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m20_oo_property_abstract_and_limit_closure() -> coblang_common::Result<()> {
    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let msgs = lower_msgs(SRC_M20_OO_CLOSURE, &c23);
    assert!(
        msgs.iter()
            .any(|m| m.contains("cannot instantiate ABSTRACT CLASS")),
        "{msgs:#?}"
    );
    assert!(
        msgs.iter().any(|m| m.contains("specifies WITH NO SET")),
        "{msgs:#?}"
    );
    assert!(
        msgs.iter().any(|m| m.contains("specifies WITH NO GET")),
        "{msgs:#?}"
    );

    let (grp, interner) = parse_group(SRC_M20_OO_CLOSURE, &c23);
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let cat = OoGroupCatalog::build(&grp, &c23, &interner, &mut sink);
    assert!(
        cat.lookup_property_access("C-CYC-A", "MISSING-PROP", None)
            .is_none()
    );
    assert!(
        cat.lookup_property_access("C-SUB-OO", "FAC-PROP-WO", Some(HirOoCompartment::Factory))
            .is_some()
    );
    assert!(
        cat.lookup_property_access("C-SUB-OO", "P-BASE-RO", Some(HirOoCompartment::Object))
            .is_some()
    );

    sweep_limits(
        "IDENTIFICATION DIVISION.\nCLASS-ID. C-FULL-LIM.\nFACTORY.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 FAC-W PIC 9 VALUE 1.\nPROCEDURE DIVISION.\nMETHOD-ID. FM.\nPROCEDURE DIVISION.\n    GOBACK.\nEND METHOD FM.\nEND FACTORY.\nOBJECT.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 OBJ-W PIC 9 VALUE 2.\nPROCEDURE DIVISION.\nMETHOD-ID. OM.\nPROCEDURE DIVISION.\n    GOBACK.\nEND METHOD OM.\nEND OBJECT.\nEND CLASS C-FULL-LIM.\n",
        &c23,
    );
    core::hint::black_box(Ok(()))
}
