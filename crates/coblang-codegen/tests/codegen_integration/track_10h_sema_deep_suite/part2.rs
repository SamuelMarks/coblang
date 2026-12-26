//! Split test slice `part2` for `track_10h_sema_deep_suite`.

use super::*;

/// Exercises `-ftraceall` verbs, `set-notrace`, prefix `>>TURN TRACE`/`NOTRACE`, `-fprof` `ENTRY` fallthrough/`GO TO`, and `-fdump` declaratives.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m13_traceall_verbs_and_entry_prof() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
    cfg.dump_divisions_mask.enable_all();
    for k in [
        coblang_diag::FeatureRuleKey::Prof,
        coblang_diag::FeatureRuleKey::Traceall,
        coblang_diag::FeatureRuleKey::SectionExitCheck,
        coblang_diag::FeatureRuleKey::ImplicitGobackCheck,
    ] {
        cfg.feature_rules.insert(k, FeatureDisposition::Ok);
    }
    let src = "\
>>TURN TRACE CHECKING OFF
>>TURN TRACE CHECKING ON
>>TURN NOTRACE CHECKING ON
>>TURN TRACE CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. EMPTYTOP.
PROCEDURE DIVISION.
END PROGRAM EMPTYTOP.

IDENTIFICATION DIVISION.
PROGRAM-ID. ENTPROF.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. COB-CPU WITH DEBUGGING MODE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A   PIC X(8) VALUE 'A B'.
01 WS-B   PIC X(8).
01 WS-PTR USAGE POINTER.
PROCEDURE DIVISION.
DECLARATIVES.
D-S SECTION.
    USE FOR DEBUGGING ON ALL PROCEDURES.
D-P.
    CONTINUE.
END DECLARATIVES.
ENTRY 'FIRST-ENT'.
SEC-1 SECTION.
    ENTRY 'SEC-HEAD-ENT'.
PAR-1.
    INITIALIZE WS-B.
    STRING WS-A DELIMITED BY SIZE INTO WS-B.
    UNSTRING WS-A DELIMITED BY SPACE INTO WS-B.
    INSPECT WS-A REPLACING ALL 'A' BY 'B'.
    SET WS-PTR TO NULL.
    CANCEL 'DYNMOD'.
    IF WS-A = 'X'
        NEXT SENTENCE.
    GO TO PAR-2.
PAR-2.
    CONTINUE.
ENTRY 'SECOND-ENT'.
    EXIT PROGRAM.
    GOBACK.
END PROGRAM ENTPROF.
";
    run_sema_and_optional_mlir(
        "entprof.cob",
        SourceFormat::Free,
        src,
        &cfg,
        WarningPolicy::new(),
        true,
    )?;
    cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::SetNotrace,
        FeatureDisposition::Ok,
    );
    run_sema_and_optional_mlir(
        "entprof_ntr.cob",
        SourceFormat::Free,
        src,
        &cfg,
        WarningPolicy::new(),
        true,
    )
}

/// Closes all remaining branch and line paths in `intrinsics.rs` and `m13_exceptions.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m13_and_intrinsics_final_branch_closure() -> Result<()> {
    assert_udf_and_bad_intrinsics_closure()?;
    run_sema_and_optional_mlir(
        "dbgfull.cob",
        SourceFormat::Free,
        DBGFULL_CLOSURE_SRC,
        &DialectConfig::for_dialect(Dialect::Gnu),
        WarningPolicy::new(),
        true,
    )?;

    let mut prof_dump_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    prof_dump_cfg.dump_divisions_mask.enable_all();
    prof_dump_cfg.memory_check_policy = coblang_diag::MemoryCheckPolicy::AllStorage;
    for k in [
        coblang_diag::FeatureRuleKey::Prof,
        coblang_diag::FeatureRuleKey::Traceall,
    ] {
        prof_dump_cfg
            .feature_rules
            .insert(k, FeatureDisposition::Ok);
    }
    let mut resolver = InMemoryCopybookResolver::new();
    resolver.insert(
        None,
        "TURNCPY",
        "turncpy.cpy",
        ">>TURN EC-SIZE CHECKING ON\n",
    );
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &prof_dump_cfg,
        debug_policy: DebugLinePolicy::CompileDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    let unit = preprocess_source_file(
        "altent.cob",
        std::path::Path::new("."),
        ALTENT_CLOSURE_SRC,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let grp = parse_preprocessed_unit(&unit, &prof_dump_cfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&grp, &prof_dump_cfg, &mut interner, &mut sink)?;
    assert!(
        !sink.has_errors(),
        "altent.cob errors: {:?}",
        sink.diagnostics()
    );
    let ctx = CobolMlirContext::new();
    let _verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;

    let mut set_ntr_only_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    set_ntr_only_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::SetNotrace,
        FeatureDisposition::Ok,
    );
    run_sema_and_optional_mlir(
        "set_ntr_only.cob",
        SourceFormat::Free,
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. SNTR.\nPROCEDURE DIVISION.\n    CONTINUE.\n    GOBACK.\n",
        &set_ntr_only_cfg,
        WarningPolicy::new(),
        true,
    )?;
    Ok(())
}
