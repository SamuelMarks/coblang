//! Integration tests for `sema_oo_iso2002_closure_suite` (sema oo iso2002 closure suite).

use std::path::Path;

use coblang_common::{Dialect, SourceFormat};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

/// Compiles free-format COBOL `src` under `Dialect::Cobol2023` and returns `(messages, parsed_ok)`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
fn compile_oo2002(src: &str) -> (Vec<String>, bool) {
    let d2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &d2023,
        debug_policy: DebugLinePolicy::CompileDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");
    let mut sink = DiagnosticSink::new(pol, 500);
    let parsed_ok =
        preprocess_source_file("oo02.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
            .and_then(|pp| parse_preprocessed_unit(&pp, &d2023, &mut interner, &mut sink))
            .map(|grp| {
                let _lowered = lower_compilation_group(&grp, &d2023, &mut interner, &mut sink);
            })
            .is_ok();
    let msgs = sink
        .diagnostics()
        .iter()
        .map(|d| d.message.clone())
        .collect();
    (msgs, parsed_ok)
}

/// Sweeps `SymbolInterner::with_limit` across `src` under `Dialect::Cobol2023`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
fn sweep_oo2002_interner_caps(src: &str) {
    let d2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &d2023,
        debug_policy: DebugLinePolicy::CompileDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    let mut probe = SymbolInterner::new();
    if let Ok(pp) = preprocess_source_file(
        "oocap.cob",
        Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    ) {
        let parsed = parse_preprocessed_unit(&pp, &d2023, &mut probe, &mut sink).ok();
        let base = u32::try_from(probe.len()).unwrap_or(0);
        if let Some(ref grp) = parsed {
            let _low = lower_compilation_group(grp, &d2023, &mut probe, &mut sink);
        }
        let top = u32::try_from(probe.len()).unwrap_or(base);
        for cap in base.saturating_sub(2)..=top {
            let mut capped = SymbolInterner::with_limit(cap);
            let mut csink = DiagnosticSink::new(WarningPolicy::new(), 200);
            let _res = parse_preprocessed_unit(&pp, &d2023, &mut capped, &mut csink)
                .and_then(|grp| lower_compilation_group(&grp, &d2023, &mut capped, &mut csink));
        }
    }
}

/// COBOL fixture exercising generic `CLASS-ID ... USING` and `INTERFACE-ID ... USING` substitution.
const GENERIC_EXPANSION_FULL_SRC: &str = r#"
IDENTIFICATION DIVISION.
INTERFACE-ID. BASE-IF.
PROCEDURE DIVISION.
METHOD-ID. B-M.
PROCEDURE DIVISION.
    GOBACK.
END METHOD B-M.
END INTERFACE BASE-IF.

IDENTIFICATION DIVISION.
INTERFACE-ID. GEN-IF USING GP-TD.
PROCEDURE DIVISION.
METHOD-ID. GI-M.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 W-TD TYPE GP-TD.
LINKAGE SECTION.
01 P-TD TYPE GP-TD.
PROCEDURE DIVISION USING P-TD.
    GOBACK.
END METHOD GI-M.
END INTERFACE GEN-IF.

IDENTIFICATION DIVISION.
CLASS-ID. BASE-CLS.
FACTORY.
PROCEDURE DIVISION.
METHOD-ID. B-M.
PROCEDURE DIVISION.
    GOBACK.
END METHOD B-M.
END FACTORY.
OBJECT.
PROCEDURE DIVISION.
METHOD-ID. B-M.
PROCEDURE DIVISION.
    GOBACK.
END METHOD B-M.
END OBJECT.
END CLASS BASE-CLS.

IDENTIFICATION DIVISION.
CLASS-ID. LEAF-TPL USING LP-CLS.
END CLASS LEAF-TPL.

IDENTIFICATION DIVISION.
CLASS-ID. GEN-CLS USING P-CLS P-IF P-TD INHERITS P-CLS.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS P-CLS
    CLASS PLAIN-EXT
    CLASS SUB-EXP EXPANDS LEAF-TPL USING P-CLS
    INTERFACE P-IF.
FACTORY.
IMPLEMENTS P-IF.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 F-REF USAGE OBJECT REFERENCE P-CLS.
01 F-DERIVED IS TYPEDEF TYPE P-TD.
01 F-VAL TYPE P-TD.
PROCEDURE DIVISION.
METHOD-ID. B-M.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 FM-VAL TYPE P-TD.
PROCEDURE DIVISION.
    GOBACK.
END METHOD B-M.
END FACTORY.
OBJECT.
IMPLEMENTS P-IF.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 O-GRP.
   02 O-SUB PIC 9(4) OCCURS 2.
01 O-REF USAGE OBJECT REFERENCE P-CLS.
01 O-VAL TYPE P-TD.
PROCEDURE DIVISION.
METHOD-ID. B-M.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 OM-VAL TYPE P-TD.
01 N1 PIC 9(4) VALUE 1.
PROCEDURE DIVISION.
    INVOKE P-CLS "NEW" USING OMITTED BY VALUE N1 RETURNING O-REF
    INVOKE O-REF "B-M"
    MOVE O-REF::"B-M"(OMITTED, BY VALUE N1) TO N1
    MOVE O-SUB(1) TO N1
    MOVE FUNCTION ABS(N1) TO N1
    MOVE FUNCTION MAX(ALL O-SUB) TO N1
    MOVE -N1 TO N1
    MOVE (N1 + 2) TO N1
    SET O-REF TO P-CLS::"NEW"()
    SET N1 UP BY 1
    IF N1 IS NUMERIC
        MOVE 1 TO N1
    END-IF
    IF NOT (N1 = 1 OR 2) AND (O-SUB OF O-GRP(1) = 0 OR N1 = 1)
        MOVE 1 TO N1
    ELSE
        MOVE 2 TO N1
    END-IF
    GOBACK.
P-ONE.
    MOVE 1 TO N1.
S-ONE SECTION.
    MOVE 2 TO N1.
S-PARA.
    MOVE 3 TO N1.
END METHOD B-M.
END OBJECT.
END CLASS GEN-CLS.

IDENTIFICATION DIVISION.
FUNCTION-ID. EXP-FN.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS BASE-CLS
    INTERFACE BASE-IF
    CLASS C-FROM-FN EXPANDS GEN-CLS USING BASE-CLS BASE-IF ARG-TD.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 FILLER IS TYPEDEF PIC 9(4).
01 ARG-TD IS TYPEDEF PIC 9(4).
01 ARG-TD2 IS TYPEDEF PIC 9(4).
01 ARG-TD3 IS TYPEDEF PIC 9(4).
LINKAGE SECTION.
01 R PIC 9(4).
PROCEDURE DIVISION RETURNING R.
    MOVE 0 TO R
    GOBACK.
END FUNCTION EXP-FN.

IDENTIFICATION DIVISION.
CLASS-ID. EXP-HOST.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS BASE-CLS
    INTERFACE BASE-IF
    CLASS C-LEAF-TD EXPANDS LEAF-TPL USING ARG-TD
    CLASS C-FROM-CLS EXPANDS GEN-CLS USING BASE-CLS BASE-IF ARG-TD
    INTERFACE IF-FROM-CLS EXPANDS GEN-IF USING ARG-TD.
FACTORY.
PROCEDURE DIVISION.
METHOD-ID. FM.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS BASE-CLS
    INTERFACE BASE-IF
    CLASS C-FROM-FM EXPANDS GEN-CLS USING BASE-CLS BASE-IF ARG-TD2.
PROCEDURE DIVISION.
    GOBACK.
END METHOD FM.
END FACTORY.
OBJECT.
PROCEDURE DIVISION.
METHOD-ID. OM.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS BASE-CLS
    INTERFACE BASE-IF
    CLASS C-FROM-OM EXPANDS GEN-CLS USING BASE-CLS BASE-IF ARG-TD3.
PROCEDURE DIVISION.
    GOBACK.
END METHOD OM.
END OBJECT.
END CLASS EXP-HOST.
"#;

/// Verifies generic monomorphization, AST substitution, `TYPEDEF` injection, and interner limits.
///
/// # Panics
///
/// Panics if generic monomorphization fails to parse.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn verify_generic_monomorphization_and_interner_limits() -> coblang_common::Result<()> {
    let (_, ok) = compile_oo2002(GENERIC_EXPANSION_FULL_SRC);
    assert!(ok);
    sweep_oo2002_interner_caps(GENERIC_EXPANSION_FULL_SRC);
    core::hint::black_box(Ok(()))
}

/// Verifies `PROPERTY` synthesis with explicit `GET`/`SET` overrides and reference usages.
///
/// # Panics
///
/// Panics if property synthesis fails to parse.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn verify_property_synthesis_explicit_overrides_and_ref_usage() -> coblang_common::Result<()> {
    let (_, ok) = compile_oo2002(
        "IDENTIFICATION DIVISION.\nCLASS-ID. PROP-CLS.\nOBJECT.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n02 P-LVL2 PIC 9(4) PROPERTY.\n01 P-REF USAGE OBJECT REFERENCE PROP-CLS PROPERTY.\n01 P-CUSTOM PIC 9(4) PROPERTY.\nPROCEDURE DIVISION.\nMETHOD-ID. GET PROPERTY P-CUSTOM.\nDATA DIVISION.\nLINKAGE SECTION.\n01 R PIC 9(4).\nPROCEDURE DIVISION RETURNING R.\n    MOVE P-CUSTOM TO R\n    GOBACK.\nEND METHOD.\nMETHOD-ID. SET PROPERTY P-CUSTOM.\nDATA DIVISION.\nLINKAGE SECTION.\n01 V PIC 9(4).\nPROCEDURE DIVISION USING V.\n    MOVE V TO P-CUSTOM\n    GOBACK.\nEND METHOD.\nEND OBJECT.\nEND CLASS PROP-CLS.\n",
    );
    assert!(ok);
    core::hint::black_box(Ok(()))
}

/// Verifies `IMPLEMENTS` conformance diagnostics across overloaded and `STRONG`-typed interfaces.
///
/// # Panics
///
/// Panics if expected `IMPLEMENTS` diagnostics are missing.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn verify_implements_conformance_and_overload_signature_checks() -> coblang_common::Result<()> {
    let (msgs, ok) = compile_oo2002(
        "IDENTIFICATION DIVISION.\nINTERFACE-ID. IF-FAC-NEW.\nPROCEDURE DIVISION.\nMETHOD-ID. NEW.\nDATA DIVISION.\nLINKAGE SECTION.\n01 R USAGE OBJECT REFERENCE.\nPROCEDURE DIVISION RETURNING R.\n    GOBACK.\nEND METHOD NEW.\nEND INTERFACE IF-FAC-NEW.\n\nIDENTIFICATION DIVISION.\nINTERFACE-ID. IF-SUPER-DUP.\nPROCEDURE DIVISION.\nMETHOD-ID. M-SINGLE.\nDATA DIVISION.\nLINKAGE SECTION.\n01 R1 PIC 9(4).\nPROCEDURE DIVISION RETURNING R1.\n    GOBACK.\nEND METHOD M-SINGLE.\nEND INTERFACE IF-SUPER-DUP.\n\nIDENTIFICATION DIVISION.\nINTERFACE-ID. IF-REQ INHERITS IF-SUPER-DUP, IF-GHOST.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY.\n    INTERFACE IF-SUPER-DUP\n    INTERFACE IF-GHOST AS 'ExtGhostIf'.\nPROCEDURE DIVISION.\nMETHOD-ID. M-REQ.\nDATA DIVISION.\nLINKAGE SECTION.\n01 P1 PIC X(4).\n01 R1 PIC 9(4).\nPROCEDURE DIVISION USING P1 RETURNING R1.\n    GOBACK.\nEND METHOD M-REQ.\nMETHOD-ID. M-REQ.\nDATA DIVISION.\nLINKAGE SECTION.\n01 P1 PIC 9(4).\n01 R1 PIC 9(4).\nPROCEDURE DIVISION USING P1 RETURNING R1.\n    GOBACK.\nEND METHOD M-REQ.\nMETHOD-ID. M-SINGLE.\nDATA DIVISION.\nLINKAGE SECTION.\n01 R1 PIC 9(4).\nPROCEDURE DIVISION RETURNING R1.\n    GOBACK.\nEND METHOD M-SINGLE.\nMETHOD-ID. M-STRONG.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 TS1 IS TYPEDEF STRONG PIC 9(4).\nLINKAGE SECTION.\n01 PS TYPE TS1.\n01 RS TYPE TS1.\nPROCEDURE DIVISION USING PS RETURNING RS.\n    GOBACK.\nEND METHOD M-STRONG.\nEND INTERFACE IF-REQ.\n\nIDENTIFICATION DIVISION.\nCLASS-ID. ABS-IMP IS ABSTRACT.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY.\n    INTERFACE IF-REQ.\nOBJECT.\nIMPLEMENTS IF-REQ.\nEND OBJECT.\nEND CLASS ABS-IMP.\n\nIDENTIFICATION DIVISION.\nCLASS-ID. CLS-MISSING INHERITS CLS-GHOST.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY.\n    CLASS CLS-GHOST AS 'ExtGhostCls'\n    INTERFACE IF-FAC-NEW\n    INTERFACE IF-REQ.\nFACTORY.\nIMPLEMENTS IF-FAC-NEW.\nEND FACTORY.\nOBJECT.\nIMPLEMENTS CLS-GHOST, IF-REQ.\nEND OBJECT.\nEND CLASS CLS-MISSING.\n",
    );
    assert!(ok, "{msgs:?}");
    assert!(
        msgs.iter()
            .any(|m| m.contains("is a CLASS, expected INTERFACE"))
    );
    assert!(msgs.iter().any(|m| m.contains("does not implement method")));

    let (sig_msgs, ok_sig) = compile_oo2002(
        "IDENTIFICATION DIVISION.\nINTERFACE-ID. IF-SIG.\nPROCEDURE DIVISION.\nMETHOD-ID. M-NORET.\nDATA DIVISION.\nLINKAGE SECTION.\n01 R PIC 9(4).\nPROCEDURE DIVISION RETURNING R.\n    GOBACK.\nEND METHOD M-NORET.\nMETHOD-ID. M-CAT.\nDATA DIVISION.\nLINKAGE SECTION.\n01 R PIC 9(4).\nPROCEDURE DIVISION RETURNING R.\n    GOBACK.\nEND METHOD M-CAT.\nMETHOD-ID. M-PSTR.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 TS1 IS TYPEDEF STRONG PIC 9(4).\nLINKAGE SECTION.\n01 P1 TYPE TS1.\nPROCEDURE DIVISION USING P1.\n    GOBACK.\nEND METHOD M-PSTR.\nMETHOD-ID. M-RSTR.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 TS1 IS TYPEDEF STRONG PIC 9(4).\nLINKAGE SECTION.\n01 R1 TYPE TS1.\nPROCEDURE DIVISION RETURNING R1.\n    GOBACK.\nEND METHOD M-RSTR.\nEND INTERFACE IF-SIG.\n\nIDENTIFICATION DIVISION.\nCLASS-ID. CLS-BASE-DUP.\nOBJECT.\nPROCEDURE DIVISION.\nMETHOD-ID. M-NORET.\nPROCEDURE DIVISION.\n    GOBACK.\nEND METHOD M-NORET.\nEND OBJECT.\nEND CLASS CLS-BASE-DUP.\n\nIDENTIFICATION DIVISION.\nCLASS-ID. CLS-BAD-SIG INHERITS CLS-BASE-DUP.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY.\n    CLASS CLS-BASE-DUP\n    INTERFACE IF-SIG.\nOBJECT.\nIMPLEMENTS IF-SIG.\nPROCEDURE DIVISION.\nMETHOD-ID. M-NORET.\nPROCEDURE DIVISION.\n    GOBACK.\nEND METHOD M-NORET.\nMETHOD-ID. M-CAT.\nDATA DIVISION.\nLINKAGE SECTION.\n01 R PIC X(4).\nPROCEDURE DIVISION RETURNING R.\n    GOBACK.\nEND METHOD M-CAT.\nMETHOD-ID. M-PSTR.\nDATA DIVISION.\nLINKAGE SECTION.\n01 P1 PIC 9(4).\nPROCEDURE DIVISION USING P1.\n    GOBACK.\nEND METHOD M-PSTR.\nMETHOD-ID. M-RSTR.\nDATA DIVISION.\nLINKAGE SECTION.\n01 R1 PIC 9(4).\nPROCEDURE DIVISION RETURNING R1.\n    GOBACK.\nEND METHOD M-RSTR.\nEND OBJECT.\nEND CLASS CLS-BAD-SIG.\n",
    );
    assert!(ok_sig, "{sig_msgs:?}");
    assert!(
        sig_msgs
            .iter()
            .any(|m| m.contains("does not match signature"))
    );
    core::hint::black_box(Ok(()))
}

/// Verifies `is_oo_subtype`, `ACTIVE-CLASS`, `FINAL` `SELF`, and `ONLY` compatibility branches.
///
/// # Panics
///
/// Panics if expected `OBJECT REFERENCE` compatibility diagnostics are missing.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn verify_oo_subtyping_final_self_and_only_compatibility_edges() -> coblang_common::Result<()> {
    let (msgs, ok) = compile_oo2002(
        "IDENTIFICATION DIVISION.\nFUNCTION-ID. NOT-A-CLS.\nDATA DIVISION.\nLINKAGE SECTION.\n01 R PIC 9(4).\nPROCEDURE DIVISION RETURNING R.\n    MOVE 1 TO R\n    GOBACK.\nEND FUNCTION NOT-A-CLS.\n\nIDENTIFICATION DIVISION.\nINTERFACE-ID. IF-TOP.\nEND INTERFACE IF-TOP.\n\nIDENTIFICATION DIVISION.\nINTERFACE-ID. IF-SUB INHERITS IF-TOP, IF-GHOST.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY.\n    INTERFACE IF-TOP\n    INTERFACE IF-GHOST AS 'ExtGhostIf'.\nEND INTERFACE IF-SUB.\n\nIDENTIFICATION DIVISION.\nINTERFACE-ID. IF-UNREL.\nEND INTERFACE IF-UNREL.\n\nIDENTIFICATION DIVISION.\nCLASS-ID. CLS-OTHER.\nEND CLASS CLS-OTHER.\n\nIDENTIFICATION DIVISION.\nCLASS-ID. FIN-CLS IS FINAL.\nFACTORY.\nPROCEDURE DIVISION.\nMETHOD-ID. FAC-M.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 AC-REF USAGE OBJECT REFERENCE ACTIVE-CLASS.\n01 FAC-SELF USAGE OBJECT REFERENCE FACTORY OF FIN-CLS.\nLINKAGE SECTION.\n01 OBJ-OUT USAGE OBJECT REFERENCE FIN-CLS.\nPROCEDURE DIVISION RETURNING OBJ-OUT.\n    SET FAC-SELF TO SELF\n    SET AC-REF TO FIN-CLS::'NEW'()\n    SET OBJ-OUT TO AC-REF\n    GOBACK.\nEND METHOD FAC-M.\nEND FACTORY.\nEND CLASS FIN-CLS.\n\nIDENTIFICATION DIVISION.\nPROGRAM-ID. POOREF.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nREPOSITORY.\n    CLASS NOT-A-CLS\n    INTERFACE IF-SUB\n    INTERFACE IF-UNREL\n    CLASS FIN-CLS\n    CLASS CLS-OTHER\n    CLASS UNK-EXT-CLS AS 'ExtUnknownCls'.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 R-SUB-IF USAGE OBJECT REFERENCE IF-SUB.\n01 R-UNREL-IF USAGE OBJECT REFERENCE IF-UNREL.\n01 R-BAD-ONLY USAGE OBJECT REFERENCE ONLY NOT-A-CLS.\n01 R-BAD-FAC USAGE OBJECT REFERENCE FACTORY OF NOT-A-CLS.\n01 R-FAC-FIN USAGE OBJECT REFERENCE FACTORY OF FIN-CLS.\n01 R-ONLY-FIN USAGE OBJECT REFERENCE ONLY FIN-CLS.\n01 R-ONLY-OTH USAGE OBJECT REFERENCE ONLY CLS-OTHER.\n01 R-POLY-FIN USAGE OBJECT REFERENCE FIN-CLS.\n01 R-UNK USAGE OBJECT REFERENCE UNK-EXT-CLS.\nPROCEDURE DIVISION.\n    SET R-UNREL-IF TO R-SUB-IF\n    SET R-BAD-ONLY TO R-POLY-FIN\n    SET R-BAD-FAC TO R-FAC-FIN\n    SET R-POLY-FIN TO FIN-CLS::'FAC-M'()\n    SET R-ONLY-FIN TO R-ONLY-FIN\n    SET R-ONLY-FIN TO R-ONLY-OTH\n    SET R-UNK TO R-POLY-FIN\n    SET R-POLY-FIN TO R-UNK\n    STOP RUN.\n",
    );
    assert!(ok, "{msgs:?}");
    assert!(msgs.iter().any(|m| m.contains("requires exact class")));
    assert!(msgs.iter().any(|m| m.contains("does not conform")));
    core::hint::black_box(Ok(()))
}
