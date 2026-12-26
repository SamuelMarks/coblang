//! Unit tests for `lower_m16`.

use std::path::Path;

use coblang_common::{Dialect, FileConnectorId, OptimizationLevel, SourceFormat};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_hir::{HirSortInput, HirSortOutput, HirStmt, ResolvedHirModule};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

use crate::{CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_hir_to_cobol_mlir};

/// Asserts `cond` without introducing an untaken branch in `mod tests`.
///
/// # Arguments
///
/// * `cond` - Condition that must hold.
fn must(cond: bool) {
    let _ignored = 1_usize / usize::from(cond);
}

/// Multi-program COBOL fixture covering `SORT`, `MERGE`, `SORT-RETURN`, and `USE FOR DEBUGGING ON`.
const M16_TEST_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. M16T.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. X86 WITH DEBUGGING MODE.
SPECIAL-NAMES.
ALPHABET REV-A IS "Z" THRU "A".
INPUT-OUTPUT SECTION.
FILE-CONTROL.
SELECT F-IN1 ASSIGN "in1.dat".
SELECT F-IN2 ASSIGN "in2.dat".
SELECT F-OUT ASSIGN "out.dat".
SELECT S-WK ASSIGN "wk.tmp".
DATA DIVISION.
FILE SECTION.
FD F-IN1.
01 R-IN1 PIC X(8).
FD F-IN2.
01 R-IN2 PIC X(8).
FD F-OUT RECORD IS VARYING IN SIZE FROM 4 TO 8 DEPENDING ON WS-DEP.
01 R-OUT PIC X(8).
SD S-WK RECORD IS VARYING IN SIZE FROM 4 TO 8 DEPENDING ON WS-DEP.
01 R-WK PIC X(8).
WORKING-STORAGE SECTION.
01 WS-BUF PIC X(8).
01 WS-DEP PIC 9(4) COMP-5 VALUE 8.
PROCEDURE DIVISION.
DECLARATIVES.
DBG-S SECTION.
USE FOR DEBUGGING ON F-IN1 F-OUT.
DBG-P.
CONTINUE.
END DECLARATIVES.
MAIN-S SECTION.
MOVE 0 TO SORT-RETURN
SORT S-WK ON ASCENDING KEY R-WK WITH DUPLICATES IN ORDER COLLATING SEQUENCE IS REV-A
    USING F-IN1 GIVING F-OUT
SORT S-WK ON DESCENDING KEY R-WK
    INPUT PROCEDURE S-IN-PROC
    OUTPUT PROCEDURE S-OUT-PROC
MERGE S-WK ON ASCENDING KEY R-WK
    USING F-IN1 F-IN2 GIVING F-OUT
MERGE S-WK ON ASCENDING KEY R-WK
    USING F-IN1 F-IN2 OUTPUT PROCEDURE S-OUT-PROC
STOP RUN.
S-IN-PROC SECTION.
RELEASE R-WK FROM WS-BUF.
S-OUT-PROC SECTION.
RETURN S-WK INTO WS-BUF
    AT END CONTINUE
    NOT AT END CONTINUE
END-RETURN.
END PROGRAM M16T.

IDENTIFICATION DIVISION.
PROGRAM-ID. M16NODBG.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
SELECT F-IN1 ASSIGN "in1.dat".
SELECT F-IN2 ASSIGN "in2.dat".
SELECT F-OUT ASSIGN "out.dat".
SELECT F-DEC-IN ASSIGN "din.dat".
SELECT F-DEC-OUT ASSIGN "dout.dat".
SELECT F-VAR ASSIGN "var.dat".
SELECT F-REL ASSIGN "rel.dat"
    ORGANIZATION IS RELATIVE
    ACCESS MODE IS SEQUENTIAL
    RELATIVE KEY IS WS-RKEY.
SELECT S-WK ASSIGN "wk.tmp".
DATA DIVISION.
FILE SECTION.
FD F-IN1.
01 R-IN1 PIC X(8).
FD F-IN2.
01 R-IN2 PIC X(8).
FD F-OUT.
01 R-OUT PIC X(8).
FD F-DEC-IN.
01 R-DEC-IN PIC X(8).
FD F-DEC-OUT.
01 R-DEC-OUT PIC X(8).
FD F-VAR
RECORD IS VARYING IN SIZE FROM 2 TO 8 CHARACTERS DEPENDING ON WS-VLEN.
01 R-VAR PIC X(8).
FD F-REL.
01 R-REL PIC X(8).
SD S-WK.
01 R-WK PIC X(8).
WORKING-STORAGE SECTION.
01 WS-BUF PIC X(8).
01 WS-VLEN PIC 99 VALUE 8.
01 WS-RKEY PIC 99 VALUE 1.
PROCEDURE DIVISION.
DECLARATIVES.
D-SEC SECTION.
USE AFTER EXCEPTION PROCEDURE ON F-DEC-IN F-DEC-OUT.
D-PARA.
CONTINUE.
END DECLARATIVES.
MAIN-SEC SECTION.
SORT S-WK ON ASCENDING KEY R-WK USING F-IN1 GIVING F-OUT
SORT S-WK ON ASCENDING KEY R-WK USING F-DEC-IN GIVING F-DEC-OUT
SORT S-WK ON ASCENDING KEY R-WK USING F-VAR GIVING F-REL
SORT S-WK ON ASCENDING KEY R-WK USING F-IN1 GIVING F-VAR
SORT S-WK ON ASCENDING KEY R-WK INPUT PROCEDURE S-IN OUTPUT PROCEDURE S-OUT
MERGE S-WK ON ASCENDING KEY R-WK USING F-IN1 F-IN2 GIVING F-OUT
STOP RUN.
S-IN.
RELEASE R-WK.
S-OUT.
RETURN S-WK AT END CONTINUE END-RETURN.
END PROGRAM M16NODBG.
"#;

/// Preprocesses, parses, and lowers `M16_TEST_SRC` to HIR under the GNU dialect.
fn compile_m16_fixture() -> Option<(ResolvedHirModule, SourceMap, SymbolInterner)> {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    preprocess_source_file(
        "m16t.cob",
        Path::new("m16t.cob"),
        M16_TEST_SRC,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )
    .ok()
    .and_then(|pp| parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink).ok())
    .and_then(|grp| lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink).ok())
    .map(|hir| (hir, sm, interner))
}

/// Exercises `SORT-RETURN` presence/absence, `USE FOR DEBUGGING ON` file hooks, and LLVM MLIR lowering.
#[test]
fn m16_sort_return_and_debug_hooks_lowering() {
    let compiled = compile_m16_fixture();
    must(compiled.is_some());
    let _ignored = compiled.map(|(mut hir, sm, interner)| {
        let ctx = CobolMlirContext::new();
        let cob_opt = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner).ok();
        must(cob_opt.is_some());
        let _ignored = cob_opt.map(|cob_mod| {
            must(
                lower_cobol_to_llvm_mlir(
                    &ctx,
                    &cob_mod,
                    OptimizationLevel::O0,
                    MainEntryMode::EmitMain,
                )
                .is_ok(),
            );
        });

        hir.0.programs.iter_mut().for_each(|p0| {
            p0.entry_statements
                .iter_mut()
                .chain(p0.procedures.iter_mut().flat_map(|pr| &mut pr.statements))
                .for_each(|stmt| match stmt {
                    HirStmt::SortFile(s) => s.sort_return_item = None,
                    HirStmt::MergeFile(m) => m.sort_return_item = None,
                    HirStmt::ReleaseRecord(r) => r.sort_return_item = None,
                    HirStmt::ReturnRecord(rt) => rt.sort_return_item = None,
                    _ => {}
                });
        });
        must(lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner).is_ok());
    });
}

/// Exercises missing `FileConnectorId` defensive guards across `SORT`, `MERGE`, `RELEASE`, and `RETURN`.
#[test]
fn m16_missing_file_connector_guards() {
    let compiled = compile_m16_fixture();
    must(compiled.is_some());
    let _ignored = compiled.map(|(mut hir, sm, interner)| {
        let ctx = CobolMlirContext::new();
        let bad_fc = FileConnectorId::new(999);
        let mut hir_bad_tf = hir.clone();
        hir_bad_tf.0.programs.iter_mut().for_each(|p0| {
            p0.entry_statements
                .iter_mut()
                .chain(p0.procedures.iter_mut().flat_map(|pr| &mut pr.statements))
                .for_each(|stmt| {
                    if let HirStmt::SortFile(s) = stmt {
                        if let HirSortInput::Using(u) = &mut s.input {
                            for tf in u {
                                tf.file = bad_fc;
                            }
                        }
                        if let HirSortOutput::Giving(g) = &mut s.output {
                            for gf in g {
                                gf.file = bad_fc;
                            }
                        }
                    }
                });
        });
        must(lower_hir_to_cobol_mlir(&ctx, &hir_bad_tf, &sm, &interner).is_ok());

        hir.0.programs.iter_mut().for_each(|p0| {
            p0.entry_statements
                .iter_mut()
                .chain(p0.procedures.iter_mut().flat_map(|pr| &mut pr.statements))
                .for_each(|stmt| match stmt {
                    HirStmt::SortFile(s) => s.sd_file = bad_fc,
                    HirStmt::MergeFile(m) => m.sd_file = bad_fc,
                    HirStmt::ReleaseRecord(r) => r.sd_file = bad_fc,
                    HirStmt::ReturnRecord(rt) => rt.sd_file = bad_fc,
                    _ => {}
                });
        });
        must(lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner).is_ok());
    });
}
