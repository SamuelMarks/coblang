//! Unit tests for `lower_m14`.

use std::path::Path;

use coblang_common::{Dialect, FileConnectorId, OptimizationLevel, SourceFormat};
use coblang_diag::{
    AssignClauseDefault, DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy,
};
use coblang_hir::{
    HirAssignSpec, HirLinageClause, HirLinageParam, HirReadLockPolicy, HirStartMode,
    HirStartRelation, HirStmt, ResolvedHirModule,
};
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

/// Compiles `src` under `dcfg` into [`ResolvedHirModule`] and lowers through `lower_cobol_to_llvm_mlir`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
fn lower_src(
    src: &str,
    dcfg: &DialectConfig,
) -> Option<(ResolvedHirModule, SourceMap, SymbolInterner)> {
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    let hir = preprocess_source_file(
        "m14t.cob",
        Path::new("m14t.cob"),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )
    .ok()
    .and_then(|pp| parse_preprocessed_unit(&pp, dcfg, &mut interner, &mut sink).ok())
    .and_then(|grp| lower_compilation_group(&grp, dcfg, &mut interner, &mut sink).ok());
    hir.and_then(|h| {
        let ctx = CobolMlirContext::new();
        lower_hir_to_cobol_mlir(&ctx, &h, &sm, &interner)
            .ok()
            .and_then(|cob_mod| {
                lower_cobol_to_llvm_mlir(
                    &ctx,
                    &cob_mod,
                    OptimizationLevel::O0,
                    MainEntryMode::EmitMain,
                )
                .ok()
            })
            .map(|_| (h, sm, interner))
    })
}

/// COBOL source fixture covering `EBCDIC`, `BASED`/`LINKAGE`/implicit `ASSIGN`, and `EC-I-O`.
const M14_TEST_SRC: &str = r#"
  >>TURN EC-I-O CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. M14SUB.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
ALPHABET MY-A IS ASCII.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
SELECT F-EB ASSIGN B-SUB
    ORGANIZATION INDEXED
    ACCESS DYNAMIC
    RECORD KEY IS R-EBK
    COLLATING SEQUENCE IS EBCDIC.
SELECT F-EXT ASSIGN WS-DYN-PATH
    ORGANIZATION INDEXED
    ACCESS DYNAMIC
    RECORD KEY IS R-EXTK
    COLLATING SEQUENCE IS MY-A.
SELECT F-LK ASSIGN LK-PATH
    ORGANIZATION RELATIVE
    ACCESS DYNAMIC
    RELATIVE KEY IS WS-BIN-RK.
SELECT F-CR ASSIGN "crel.dat"
    ORGANIZATION RELATIVE
    ACCESS DYNAMIC
    RELATIVE KEY IS WS-COMP-RK.
SELECT F-ZRK ASSIGN "zrk.dat"
    ORGANIZATION RELATIVE
    ACCESS DYNAMIC
    RELATIVE KEY IS WS-ZONED-RK.
SELECT F-LM ASSIGN "lmin.dat"
    ORGANIZATION SEQUENTIAL.
SELECT F-IMP ASSIGN IMP-VAR
    ORGANIZATION LINE SEQUENTIAL.
DATA DIVISION.
FILE SECTION.
FD F-EB.
01 R-EB.
   05 R-EBK PIC X(4).
FD F-EXT IS EXTERNAL.
01 R-EXT.
   05 R-EXTK PIC X(4).
FD F-LK.
01 R-LK PIC X(4).
FD F-CR.
01 R-CR PIC X(4).
FD F-ZRK.
01 R-ZRK PIC X(4).
FD F-LM LINAGE IS WS-LIN LINES WITH FOOTING AT 8 LINES AT TOP WS-LIN LINES AT BOTTOM 2.
01 R-LM PIC X(4).
FD F-IMP.
01 R-IMP PIC X(4).
WORKING-STORAGE SECTION.
01 WS-DYN-PATH PIC X(16) VALUE "ext.dat".
01 WS-BUF PIC X(4) VALUE "ABCD".
01 WS-LIN PIC 99 VALUE 10.
01 WS-BIN-RK PIC 9(4) COMP-5 VALUE 1.
01 WS-COMP-RK PIC 9(4) COMP VALUE 1.
01 WS-ZONED-RK PIC 9(4) VALUE 1.
01 B-GRP BASED.
   05 B-SUB PIC X(16).
LINKAGE SECTION.
01 LK-GRP.
   05 LK-PATH PIC X(16).
PROCEDURE DIVISION USING LK-GRP.
DECLARATIVES.
EC-SEC SECTION.
USE AFTER EXCEPTION EC-I-O.
EC-P.
CONTINUE.
END DECLARATIVES.
MAIN-P.
OPEN I-O F-EB F-EXT F-LK F-CR F-ZRK OUTPUT F-LM F-IMP
READ F-EB NEXT WITH LOCK
READ F-EB NEXT WITH KEPT LOCK
READ F-EB NEXT WITH NO LOCK
READ F-EB PREVIOUS INTO WS-BUF
    AT END CONTINUE
    NOT AT END CONTINUE
END-READ
READ F-EB KEY IS R-EBK
    INVALID KEY CONTINUE
    NOT INVALID KEY CONTINUE
END-READ
READ F-EB
    INVALID KEY CONTINUE
END-READ
WRITE R-IMP
WRITE R-LM FROM WS-BUF AFTER ADVANCING 2 LINES
    AT END-OF-PAGE CONTINUE
    NOT AT END-OF-PAGE CONTINUE
END-WRITE
WRITE R-EB FROM WS-BUF
    INVALID KEY CONTINUE
END-WRITE
REWRITE R-EB FROM WS-BUF
    INVALID KEY CONTINUE
    NOT INVALID KEY CONTINUE
END-REWRITE
DELETE F-EB
START F-EB KEY IS FIRST
START F-EB KEY IS LAST
START F-EB KEY = R-EBK
START F-EB KEY > R-EBK
START F-EB KEY >= R-EBK
START F-EB KEY < R-EBK
START F-EB KEY <= R-EBK WITH LENGTH 2
    INVALID KEY CONTINUE
    NOT INVALID KEY CONTINUE
END-START
UNLOCK F-EB
CLOSE F-EB F-EXT F-LK F-CR F-ZRK F-LM F-IMP
DELETE FILE F-IMP
    ON EXCEPTION CONTINUE
    NOT ON EXCEPTION CONTINUE
END-DELETE
DELETE FILE F-IMP
    NOT ON EXCEPTION CONTINUE
END-DELETE
DELETE FILE F-IMP
GOBACK.
"#;

/// Exercises `EBCDIC` collation, `BASED`/`LINKAGE`/implicit `ASSIGN`, `EC-I-O`, `ReadLockPolicy`,
/// `MicroFocus` / `IsoStandard` profiles, and invalid `FileConnectorId` guards.
#[test]
fn m14_ebcdic_based_linkage_ec_io_dialects_and_missing_fc_guards() {
    must(super::encode_read_lock(HirReadLockPolicy::Default) == 0);
    must(super::encode_read_lock(HirReadLockPolicy::WithLock) == 1);
    must(super::encode_read_lock(HirReadLockPolicy::WithKeptLock) == 2);
    must(super::encode_read_lock(HirReadLockPolicy::WithNoLock) == 3);
    must(super::encode_read_lock(HirReadLockPolicy::IgnoreLock) == 4);

    let mut d_gnu = DialectConfig::for_dialect(Dialect::Gnu);
    d_gnu.assign_clause = AssignClauseDefault::Dynamic;
    let out_gnu = lower_src(M14_TEST_SRC, &d_gnu);
    must(out_gnu.is_some());

    let mut d_mf = DialectConfig::for_dialect(Dialect::MicroFocus);
    d_mf.assign_clause = AssignClauseDefault::Dynamic;
    must(lower_src(M14_TEST_SRC, &d_mf).is_some());

    let mut d_iso = DialectConfig::for_dialect(Dialect::Cobol2023);
    d_iso.assign_clause = AssignClauseDefault::Dynamic;
    must(lower_src(M14_TEST_SRC, &d_iso).is_some());
    must(
        lower_src(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. M14TOFF.\nENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\n    SELECT F-TO ASSIGN \"to.dat\".\nDATA DIVISION.\nFILE SECTION.\nFD F-TO.\n01 R-TO PIC X(4).\nPROCEDURE DIVISION.\n      >>TURN EC-I-O CHECKING OFF\n    OPEN INPUT F-TO\n      >>TURN EC-I-O CHECKING ON\n    CLOSE F-TO\n    STOP RUN.\n",
            &d_gnu,
        )
        .is_some(),
    );

    let bad_fc = FileConnectorId::new(999);
    let _ignored = out_gnu.map(|(mut hir, sm, interner)| {
        let ctx = CobolMlirContext::new();
        let mut hir_bad_did = hir.clone();
        hir_bad_did.0.m13_units.clear();
        hir_bad_did.0.programs.iter_mut().for_each(|p0d| {
            p0d.files.first_mut().into_iter().for_each(|fc0| {
                fc0.records.clear();
                fc0.assign = HirAssignSpec::DynamicItem(coblang_common::DataItemId::new(9999));
                fc0.linage = Some(HirLinageClause {
                    body: HirLinageParam::Dynamic(coblang_common::DataItemId::new(9999)),
                    footing: None,
                    top: None,
                    bottom: None,
                    counter_item: coblang_common::DataItemId::new(9999),
                });
            });
        });
        must(lower_hir_to_cobol_mlir(&ctx, &hir_bad_did, &sm, &interner).is_ok());

        hir.0.programs.iter_mut().for_each(|p0| {
            p0.entry_statements
                .iter_mut()
                .chain(p0.procedures.iter_mut().flat_map(|pr| &mut pr.statements))
                .for_each(|stmt| match stmt {
                    HirStmt::FileOpen(so) => {
                        so.entries.iter_mut().for_each(|e| e.file = bad_fc);
                    }
                    HirStmt::FileClose(sc) => {
                        sc.entries.iter_mut().for_each(|e| e.file = bad_fc);
                    }
                    HirStmt::FileRead(r) => r.file = bad_fc,
                    HirStmt::FileWrite(w) => w.file = bad_fc,
                    HirStmt::FileRewrite(rw) => rw.file = bad_fc,
                    HirStmt::FileDelete(d) => d.file = bad_fc,
                    HirStmt::FileDeletePhysical(df) => {
                        let _ignored = df
                            .entries
                            .first()
                            .cloned()
                            .map(|first| df.entries.push(first));
                        let _ignored = df.entries.first_mut().map(|slot| slot.file = bad_fc);
                    }
                    HirStmt::FileStart(st) => {
                        st.mode = HirStartMode::Relation {
                            relation: HirStartRelation::Equal,
                            key_index: 0,
                            key_place: None,
                            key_length: None,
                        };
                    }
                    HirStmt::FileUnlock(u) => u.file = bad_fc,
                    _ => {}
                });
        });
        must(lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner).is_ok());
        hir.0.programs.iter_mut().for_each(|p0b| {
            p0b.entry_statements
                .iter_mut()
                .chain(p0b.procedures.iter_mut().flat_map(|pr| &mut pr.statements))
                .for_each(|stmt| {
                    if let HirStmt::FileStart(st) = stmt {
                        st.file = bad_fc;
                    }
                });
        });
        must(lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner).is_ok());
    });
}
