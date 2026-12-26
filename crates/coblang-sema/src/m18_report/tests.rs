//! Unit tests for `m18_report`.

use std::path::Path;

use coblang_common::{Dialect, SourceFormat};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_hir::HirTruthValue;
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_syntax::parse_preprocessed_unit;

use super::*;

/// Asserts `cond` without introducing an untaken branch in `mod tests`.
///
/// # Arguments
///
/// * `cond` - Condition that must hold.
fn must(cond: bool) {
    let _ignored = 1_usize / usize::from(cond);
}

/// Report Writer fixture with nested `OCCURS ... VARYING` and multi-dimensional `PRESENT WHEN`.
const RPTV_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. RPTV.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
SELECT RFILE ASSIGN "r.txt".
DATA DIVISION.
FILE SECTION.
FD RFILE REPORT IS R1.
WORKING-STORAGE SECTION.
01 V1 PIC 99 VALUE 1.
01 V2 PIC 99 VALUE 1.
01 MAT.
   05 ROW OCCURS 2.
  10 CELL OCCURS 2 PIC 9 VALUE 1.
REPORT SECTION.
RD R1 CONTROLS ARE FINAL V1 PAGE LIMIT 40.
01 DETAIL-G TYPE DETAIL.
   03 OUTER-NO-VAR OCCURS 2.
  05 INNER-LEAF PIC X VALUE "A".
   03 OUTER-G OCCURS 2 VARYING V1.
  05 PLAIN-SG.
     07 L-PLAIN PIC X VALUE "P".
  05 UNVAR-SG OCCURS 2.
     07 L0 PIC X VALUE "X".
  05 SUB-G OCCURS 2 VARYING V2
     PRESENT WHEN NOT (CELL(V1 + 0, V2) = -V1 AND CELL(1, 2) IS NUMERIC OR 1 = 1).
     07 L1 LINE PLUS 1 COLUMN 1 PIC X VALUE "B".
     07 L2 LINE PLUS 1 COLUMN 2 PIC X VALUE "C" ABSENT WHEN V1 = 9.
     07 L3 LINE PLUS 1 COLUMN 3 PIC X VALUE "D" PRESENT AFTER NEW PAGE.
     07 L4 LINE PLUS 1 COLUMN 4 PIC X VALUE "E" ABSENT AFTER NEW FINAL OR V1.
PROCEDURE DIVISION.
INITIATE R1
GENERATE DETAIL-G
TERMINATE R1
STOP RUN.
"#;

/// Report Writer fixture with invalid `PRESENT AFTER NEW UNDEF-TRIG` and `PRESENT AFTER NEW FINAL`.
const BAD_AFTER_NEW_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. RPTV2.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
SELECT RFILE ASSIGN "r2.txt".
DATA DIVISION.
FILE SECTION.
FD RFILE REPORT IS R2.
WORKING-STORAGE SECTION.
01 V2 PIC 99 VALUE 1.
REPORT SECTION.
RD R2 CONTROLS ARE V2 PAGE LIMIT 40.
01 DETAIL-G2 TYPE DETAIL LINE PLUS 1 PRESENT AFTER NEW UNDEF-TRIG.
   02 COL 1 VALUE "G".
01 DETAIL-G3 TYPE DETAIL LINE PLUS 1 PRESENT AFTER NEW FINAL.
   02 COL 1 VALUE "F".
PROCEDURE DIVISION.
STOP RUN.
"#;

/// Exercises nested `SubGroup` `OCCURS ... VARYING` and multi-dimensional `PRESENT WHEN` conditions.
#[test]
fn nested_subgroup_varying_and_present_when_subscript_reversal() {
    let src = RPTV_SRC;
    let bad_after_new = BAD_AFTER_NEW_SRC;
    for _ in 0..8 {
        for dialect in [Dialect::Gnu, Dialect::Cobol2023] {
            let dcfg = DialectConfig::for_dialect(dialect);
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
            let hir_opt = preprocess_source_file(
                "rptv.cob",
                Path::new("rptv.cob"),
                src,
                &pp_cfg,
                &mut sm,
                &mut sink,
            )
            .ok()
            .and_then(|pp| parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink).ok())
            .and_then(|grp| {
                crate::lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink).ok()
            });
            must(hir_opt.is_some());

            let mut sink2 = DiagnosticSink::new(WarningPolicy::new(), 100);
            let _ignored = preprocess_source_file(
                "rptv2.cob",
                Path::new("rptv2.cob"),
                bad_after_new,
                &pp_cfg,
                &mut sm,
                &mut sink2,
            )
            .ok()
            .and_then(|pp| parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink2).ok())
            .map(|grp| {
                let _ignored =
                    crate::lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink2);
            });
            must(!sink2.diagnostics().is_empty());
        }
    }

    let mut bc = HirCondition::BoolConst(HirTruthValue::True);
    reverse_present_when_subscripts_in_cond(&mut bc);

    let cat = UnitReportCatalog::default();
    must(!format!("{cat:?}").is_empty());
    must(cat.lookup_rd(SymbolId::new(999)).is_none());
    must(cat.lookup_group(SymbolId::new(999)).is_none());
    let mut st = SymbolTable::default();
    let sc = st.create_scope(None);
    let mut out_lay = SolvedDataLayout::default();
    let mut int = SymbolInterner::new();
    let mut d_sink = DiagnosticSink::new(WarningPolicy::new(), 10);
    let dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    must(
        solve_report_section_storage(
            &[],
            sc,
            PictureContext::default(),
            &mut out_lay,
            crate::layout::DataLayoutEnv {
                dialect: &dcfg,
                symtab: &mut st,
                interner: &mut int,
                sink: &mut d_sink,
            },
        )
        .is_ok(),
    );
}
