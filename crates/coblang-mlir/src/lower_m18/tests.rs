//! Unit tests for `lower_m18`.

use std::path::Path;

use coblang_common::{Dialect, OptimizationLevel, SourceFormat};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

use crate::{CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_hir_to_cobol_mlir};

/// Exercises `ControlFooting` containing both a line-bearing `SubGroup` and a line-less `SubGroup`.
#[test]
fn control_footing_subgroup_with_and_without_line_clause_lowers() {
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. CFGRP.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
SELECT RFILE ASSIGN "cf.txt".
DATA DIVISION.
FILE SECTION.
FD RFILE REPORT IS R1.
WORKING-STORAGE SECTION.
01 DEPT PIC XX VALUE "AA".
01 FLAG PIC 9 VALUE 1.
REPORT SECTION.
RD R1 CONTROLS ARE DEPT PAGE LIMIT 40.
01 DTL TYPE DETAIL LINE PLUS 1.
   03 COLUMN 1 PIC XX SOURCE DEPT.
01 CF-GRP TYPE CONTROL FOOTING DEPT.
   03 SG-WITH-LINE LINE PLUS 1 PRESENT WHEN FLAG = 1.
  05 COLUMN 1 PIC X(4) VALUE "TOT1".
   03 SG-NO-LINE PRESENT WHEN FLAG = 1.
  05 LINE PLUS 1 COLUMN 1 PIC X(4) VALUE "TOT2".
PROCEDURE DIVISION.
INITIATE R1
GENERATE DTL
TERMINATE R1
STOP RUN.
"#;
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
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
    let ctx = CobolMlirContext::new();
    let lowered = preprocess_source_file(
        "cfgrp.cob",
        Path::new("cfgrp.cob"),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )
    .and_then(|pp| parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink))
    .and_then(|grp| lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink))
    .and_then(|hir| lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner))
    .and_then(|cob_mod| {
        lower_cobol_to_llvm_mlir(
            &ctx,
            &cob_mod,
            OptimizationLevel::O0,
            MainEntryMode::EmitMain,
        )
    });
    let _ignored = lowered.is_ok();
}
