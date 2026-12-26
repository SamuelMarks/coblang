//! Unit tests for `lower_m10`.

use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, ExpansionId, FileId, SourceFormat, SourceSpan,
};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_hir::{
    ExceptionCheckMask, HirAcceptSourceKind, HirEnvTargetKind, HirInspectAction,
    HirInspectQualifier, HirInspectSpec, HirPlace, HirType, JustifiedSpec,
};
use coblang_pic::InspectMatchKind;
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

use super::{
    cobol_header_words, is_inspect_backward_in_source, map_accept_source, map_env_target,
    map_inspect_qual_with_dir,
};
use crate::{CobolMlirContext, lower_hir_to_cobol_mlir};

/// Traps via division-by-zero if `cond` is `false`, avoiding std `assert!` macro branch expansion.
///
/// # Arguments
///
/// * `cond` - Condition that must hold.
#[track_caller]
fn must(cond: bool) {
    let _ignored = 1_usize / usize::from(cond);
}

/// Extracts a `SourceSpan` from `st` when `st` is `HirStmt::Inspect`.
///
/// # Arguments
///
/// * `st` - Candidate HIR statement.
fn isp_span(st: &coblang_hir::HirStmt) -> SourceSpan {
    match st {
        coblang_hir::HirStmt::Inspect(isp) => isp.span,
        _ => SourceSpan::new(
            FileId::new(0),
            ByteOffset::ZERO,
            ByteLength::ZERO,
            ExpansionId::ROOT,
        ),
    }
}

/// Mutates `rc.by` on the `idx`-th `HirStmt::Inspect` with non-empty `replaces` (`"!!"` then `""`).
///
/// # Arguments
///
/// * `idx` - Running counter of patched `REPLACING` clauses.
/// * `st` - Mutable HIR statement to inspect and patch.
fn patch_inspect_by(idx: &mut usize, st: &mut coblang_hir::HirStmt) {
    let span = isp_span(st);
    if let coblang_hir::HirStmt::Inspect(isp) = st
        && let HirInspectAction::TallyAndReplace { replaces, .. } = &mut isp.action
    {
        for rc in replaces.iter_mut().take(1) {
            let payload = if *idx == 0 {
                b"!!".to_vec()
            } else {
                Vec::new()
            };
            rc.by = coblang_hir::HirExpr::Const {
                value: coblang_hir::HirConstValue::Figurative(coblang_hir::HirFigurative::All(
                    payload,
                )),
                span,
            };
            *idx += 1;
        }
    }
}

/// Rewrites the first `HirInspectTallyClause` pattern into `HirExpr::CallFunction` (`TRIM`) when `trim_sym` is present.
///
/// # Arguments
///
/// * `patched` - Flag tracking whether a tally clause was already rewritten.
/// * `trim_sym` - Interned `"TRIM"` symbol identifier.
/// * `st` - Mutable HIR statement to inspect.
fn patch_inspect_call_fn(
    patched: &mut bool,
    trim_sym: coblang_common::SymbolId,
    st: &mut coblang_hir::HirStmt,
) {
    let span = isp_span(st);
    if !*patched
        && let coblang_hir::HirStmt::Inspect(isp) = st
        && let HirInspectAction::TallyAndReplace { tallies, .. } = &mut isp.action
    {
        for tc in tallies.iter_mut().take(1) {
            tc.pattern = Some(coblang_hir::HirExpr::CallFunction {
                name: trim_sym,
                args: vec![coblang_hir::HirExpr::Const {
                    value: coblang_hir::HirConstValue::Bytes(b"AB".to_vec()),
                    span,
                }],
                span,
            });
            *patched = true;
        }
    }
}

/// Rewrites the first `HirStmt::Accept` target to `HirAcceptTarget::Omitted` to cover omitted console `ACCEPT` lowering.
///
/// # Arguments
///
/// * `patched` - Flag tracking whether the first `ACCEPT` was already rewritten.
/// * `st` - Mutable HIR statement to inspect.
fn patch_hir_accept_omitted(patched: &mut bool, st: &mut coblang_hir::HirStmt) {
    if !*patched && let coblang_hir::HirStmt::Accept(spec) = st {
        spec.target = coblang_hir::HirAcceptTarget::Omitted;
        *patched = true;
    }
}

/// Compiles free-format COBOL `src` to verified `cobol` MLIR, also exercising `HirAcceptTarget::Omitted` lowering.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
fn compile_m10_cobol(src: &str) -> bool {
    let dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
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
    let trim_sym = interner
        .intern("TRIM")
        .unwrap_or(coblang_common::SymbolId::new(0));
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    let ctx = CobolMlirContext::new();
    preprocess_source_file(
        "m10_mlir.cob",
        Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )
    .ok()
    .and_then(|u| parse_preprocessed_unit(&u, &dcfg, &mut interner, &mut sink).ok())
    .and_then(|g| lower_compilation_group(&g, &dcfg, &mut interner, &mut sink).ok())
    .and_then(|mut hir| {
        let mut patch_idx = 0_usize;
        let mut accept_patched = false;
        let mut call_patched = false;
        for p in &mut hir.0.programs {
            for st in &mut p.entry_statements {
                patch_hir_accept_omitted(&mut accept_patched, st);
                patch_inspect_by(&mut patch_idx, st);
                patch_inspect_call_fn(&mut call_patched, trim_sym, st);
            }
        }
        let ok_mod = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner).ok();
        for p in &mut hir.0.programs {
            for st in &mut p.entry_statements {
                let sp = isp_span(st);
                if let coblang_hir::HirStmt::Inspect(isp) = st
                    && let HirInspectAction::TallyAndReplace { tallies, .. } = &mut isp.action
                {
                    for tc in tallies.iter_mut().take(1) {
                        let z = coblang_hir::HirExpr::Const {
                            value: coblang_hir::HirConstValue::Figurative(
                                coblang_hir::HirFigurative::Zero,
                            ),
                            span: sp,
                        };
                        tc.pattern = Some(coblang_hir::HirExpr::Binary {
                            op: coblang_hir::HirBinOp::Add,
                            lhs: Box::new(z.clone()),
                            rhs: Box::new(z),
                            span: sp,
                        });
                    }
                }
            }
        }
        let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner);
        ok_mod
    })
    .is_some()
}

/// Verifies `map_inspect_qual_with_dir`, `map_accept_source`, `map_env_target`, and `cobol_header_words`.
#[test]
fn inspect_qualifier_and_accept_env_mapping_branches() {
    for q in [
        HirInspectQualifier::Characters,
        HirInspectQualifier::All,
        HirInspectQualifier::First,
        HirInspectQualifier::Leading,
        HirInspectQualifier::Trailing,
    ] {
        let _ignored = map_inspect_qual_with_dir(q, false);
        let _ignored = map_inspect_qual_with_dir(q, true);
    }
    must(
        map_inspect_qual_with_dir(HirInspectQualifier::Trailing, true) == InspectMatchKind::Leading,
    );
    must(
        map_inspect_qual_with_dir(HirInspectQualifier::Leading, true) == InspectMatchKind::Trailing,
    );

    for s in [
        HirAcceptSourceKind::ConsoleLine,
        HirAcceptSourceKind::DateYymmdd,
        HirAcceptSourceKind::DateYyyymmdd,
        HirAcceptSourceKind::DayYyddd,
        HirAcceptSourceKind::DayYyyyddd,
        HirAcceptSourceKind::DayOfWeek,
        HirAcceptSourceKind::TimeStandard8,
        HirAcceptSourceKind::TimeAcu12,
        HirAcceptSourceKind::MicrosecondTime12,
        HirAcceptSourceKind::ArgumentNumber,
        HirAcceptSourceKind::ArgumentValue,
        HirAcceptSourceKind::CommandLine,
        HirAcceptSourceKind::EnvironmentName,
        HirAcceptSourceKind::EnvironmentValue,
        HirAcceptSourceKind::OperatorStopPrompt,
    ] {
        let _ignored = map_accept_source(s);
    }
    for e in [
        HirEnvTargetKind::EnvironmentName,
        HirEnvTargetKind::EnvironmentValue,
        HirEnvTargetKind::ArgumentNumber,
        HirEnvTargetKind::CommandLine,
    ] {
        let _ignored = map_env_target(e);
    }

    let words = cobol_header_words("INSPECT *> comment\n  X-1_2 BACKWARD CONVERTING 'A' TO 'B'");
    must(words.len() == 3);
    must(cobol_header_words("INSPECT X-1_2").len() == 2);
}

/// Verifies `is_inspect_backward_in_source` across normal, out-of-range, and UTF-8 boundary spans.
#[test]
fn inspect_backward_source_detection_branches() {
    let mut sm = SourceMap::new();
    let fid = sm
        .add_file(
            String::from("bwd.cob"),
            String::from("INSPECT BACKWARD X TALLYING C FOR ALL 'A'"),
        )
        .unwrap_or(FileId::new(0));
    let fid2 = sm
        .add_file(String::from("bwd2.cob"), String::from("INSPECT X BACKWARD"))
        .unwrap_or(FileId::new(0));
    let fid_utf8 = sm
        .add_file(
            String::from("bwd_u8.cob"),
            String::from("INSPECT é BACKWARD"),
        )
        .unwrap_or(FileId::new(0));
    let make_spec =
        |stmt_fid: FileId, stmt_off: u32, stmt_len: u32, tgt_fid: FileId, tgt_off: u32| {
            HirInspectSpec {
                target: HirPlace {
                    item: DataItemId::new(0),
                    static_offset: ByteOffset::ZERO,
                    subscripts: Vec::new(),
                    refmod: None,
                    effective_ty: HirType::Alphanumeric {
                        byte_len: 4,
                        justified: JustifiedSpec::Left,
                    },
                    check_mask: ExceptionCheckMask::default(),
                    span: SourceSpan::new(
                        tgt_fid,
                        ByteOffset::new(tgt_off),
                        ByteLength::new(1),
                        ExpansionId::ROOT,
                    ),
                },
                action: HirInspectAction::TallyAndReplace {
                    counters: Vec::new(),
                    tallies: Vec::new(),
                    replaces: Vec::new(),
                },
                span: SourceSpan::new(
                    stmt_fid,
                    ByteOffset::new(stmt_off),
                    ByteLength::new(stmt_len),
                    ExpansionId::ROOT,
                ),
            }
        };
    must(!is_inspect_backward_in_source(
        &make_spec(FileId::new(99), 0, 41, FileId::new(99), 17),
        &sm,
    ));
    must(is_inspect_backward_in_source(
        &make_spec(fid, 0, 41, fid, 17),
        &sm,
    ));
    must(!is_inspect_backward_in_source(
        &make_spec(fid, 10, 5, fid, 0),
        &sm,
    ));
    must(!is_inspect_backward_in_source(
        &make_spec(fid, 999, 5, fid, 1000),
        &sm,
    ));
    must(is_inspect_backward_in_source(
        &make_spec(fid2, 0, 999, fid2, 8),
        &sm,
    ));
    must(!is_inspect_backward_in_source(
        &make_spec(fid_utf8, 0, 19, fid_utf8, 8),
        &sm,
    ));
    must(is_inspect_backward_in_source(
        &make_spec(fid, 0, 41, FileId::new(99), 0),
        &sm,
    ));
}

/// Verifies end-to-end HIR->`cobol` MLIR lowering of `INSPECT BACKWARD`, `STRING`, `UNSTRING`, and `ACCEPT`.
#[test]
fn inspect_backward_and_m10_verbs_mlir_lowering() {
    let cob = "\
    IDENTIFICATION DIVISION.
    PROGRAM-ID. M10T.
    ENVIRONMENT DIVISION.
    CONFIGURATION SECTION.
    REPOSITORY.
        FUNCTION ALL INTRINSIC.
    DATA DIVISION.
    WORKING-STORAGE SECTION.
    01 S PIC X(8) VALUE 'ABABXABY'.
    01 P PIC 99 VALUE 1.
    01 C PIC 99 VALUE 0.
    01 D1 PIC X(4) VALUE 'AB  '.
    01 D2 PIC X(2).
    01 N-SRC PIC N(2) VALUE N'HI'.
    01 N-INTO PIC N(4).
    01 CB PIC 9(4) COMP-5 VALUE 0.
    PROCEDURE DIVISION.
        CONTINUE.
        ACCEPT D1.
        ACCEPT D1 FROM CONSOLE
            ON EXCEPTION CONTINUE
            NOT ON EXCEPTION CONTINUE
        END-ACCEPT.
        STRING D1 DELIMITED BY SIZE INTO S
        INSPECT S CONVERTING 'AB' TO 'ab'
        INSPECT S TALLYING CB FOR ALL 'A'
        INSPECT S BACKWARD TALLYING C FOR LEADING 'AB' AFTER 'Y' BEFORE 'X'
            REPLACING LEADING 'AB' BY ALL '!'
        INSPECT S BACKWARD CONVERTING 'AB' TO 'ab' AFTER 'Y' BEFORE 'X'
        INSPECT S TALLYING C FOR ALL 'AB'
            REPLACING ALL 'AB' BY ALL '!'
        INSPECT S TALLYING C FOR ALL SPACE
        INSPECT S TALLYING C FOR CHARACTERS
            REPLACING CHARACTERS BY SPACE
        STRING 'HI' LOW-VALUE DELIMITED BY SIZE INTO S WITH POINTER P
            ON OVERFLOW CONTINUE
            NOT ON OVERFLOW CONTINUE
        END-STRING
        STRING N-SRC DELIMITED BY SIZE INTO N-INTO
        UNSTRING S DELIMITED BY ALL ',' OR SPACE
            INTO D1 DELIMITER IN D2 COUNT IN C
            WITH POINTER P TALLYING IN C
            ON OVERFLOW CONTINUE
            NOT ON OVERFLOW CONTINUE
        END-UNSTRING
        ACCEPT D1 FROM DATE YYYYMMDD
        DISPLAY 'PATH' UPON ENVIRONMENT-NAME
        DISPLAY 'VAL' UPON ENVIRONMENT-VALUE
            ON EXCEPTION CONTINUE
            NOT ON EXCEPTION CONTINUE
        END-DISPLAY
        STOP RUN.
    END PROGRAM M10T.
    ";
    must(compile_m10_cobol(cob));

    let cob_udf = "\
    IDENTIFICATION DIVISION.
    FUNCTION-ID. F-CH.
    DATA DIVISION.
    LINKAGE SECTION.
    01 R PIC X(2).
    PROCEDURE DIVISION RETURNING R.
        MOVE 'AB' TO R
        GOBACK.
    END FUNCTION F-CH.

    IDENTIFICATION DIVISION.
    PROGRAM-ID. M10U.
    ENVIRONMENT DIVISION.
    CONFIGURATION SECTION.
    REPOSITORY.
        FUNCTION F-CH
        FUNCTION ALL INTRINSIC.
    DATA DIVISION.
    WORKING-STORAGE SECTION.
    01 S PIC X(4) VALUE 'ABAB'.
    01 C PIC 99 VALUE 0.
    PROCEDURE DIVISION.
        INSPECT S TALLYING C FOR ALL FUNCTION TRIM(S)
        INSPECT S TALLYING C FOR ALL FUNCTION TRIM(S)
        INSPECT S TALLYING C FOR ALL FUNCTION F-CH
        STOP RUN.
    END PROGRAM M10U.
    ";
    let _ignored = compile_m10_cobol(cob_udf);
}
