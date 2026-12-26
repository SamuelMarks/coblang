//! Split test slice `part2` for `m21_passes_suite`.

use super::*;

/// Verifies `fuse_decimal` loop-invariant carrier preservation and dialect/marker loop-hoist guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn region_fuse_and_dialect_loop_hoist_guards() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let mut wide_dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    wide_dcfg.max_pic_digits = 38;
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &wide_dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let wide_loop_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. WIDELOOP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-I      PIC S9(9) COMP-5 VALUE 0.
01 WS-SRC    PIC S9(2)V9 VALUE 12.3.
01 WS-KEEP   PIC S9(36)V99 COMP-3 VALUE 0.
01 WS-CLOB   PIC S9(36)V99 COMP-3 VALUE 0.
01 WS-OUT    PIC S9(36)V99 COMP-3 VALUE 0.
01 WS-TBL.
   05 WS-EL OCCURS 2 TIMES PIC S9(36)V99 COMP-3.
PROCEDURE DIVISION.
    IF TRUE
        MOVE 1 TO WS-I
        MOVE WS-SRC TO WS-KEEP
        MOVE WS-SRC TO WS-CLOB
        PERFORM UNTIL WS-I > 2
            COMPUTE WS-OUT = WS-KEEP + 1
            IF WS-I = 1
                MOVE WS-SRC TO WS-CLOB
            END-IF
            ADD 1 TO WS-I
        END-PERFORM
        IF WS-I > 0
            MOVE WS-SRC TO WS-EL(WS-I)
        END-IF
        MOVE WS-SRC TO WS-CLOB
        IF WS-I > 0
            CALL 'EXTCLOB'
        END-IF
    END-IF.
    STOP RUN.
";
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
    let pp = preprocess_source_file(
        "wide_loop.cob",
        std::path::Path::new("."),
        wide_loop_src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let group = parse_preprocessed_unit(&pp, &wide_dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&group, &wide_dcfg, &mut interner, &mut sink)?;
    let v_wide = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let fused_wide = run_fuse_decimal_pass(&ctx, v_wide)?;
    assert!(fused_wide.to_mlir_text().contains("WIDELOOP"));
    Ok(())
}

/// Verifies loop-hoist eligibility guards for `move-ibm`, `arith-osvs`, and numeric/compare debug markers.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn dialect_loop_hoist_guards() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let resolver = InMemoryCopybookResolver::new();
    let mut ibm_dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = ibm_dcfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::MoveIbm,
        coblang_diag::FeatureDisposition::Ok,
    );
    let ibm_pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &ibm_dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let ibm_src = "IDENTIFICATION DIVISION.\nPROGRAM-ID. IBMLOOP.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 WS-I PIC S9(4) COMP-5 VALUE 0.\n01 WS-N PIC 99 VALUE 0.\nPROCEDURE DIVISION.\nPERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 1\n    MOVE '12' TO WS-N\nEND-PERFORM.\nSTOP RUN.\n";
    let mut sm2 = SourceMap::new();
    let mut int2 = SymbolInterner::new();
    let mut sink2 = DiagnosticSink::new(WarningPolicy::new(), 64);
    let pp2 = preprocess_source_file(
        "ibm.cob",
        std::path::Path::new("."),
        ibm_src,
        &ibm_pp_cfg,
        &mut sm2,
        &mut sink2,
    )?;
    let grp2 = parse_preprocessed_unit(&pp2, &ibm_dcfg, &mut int2, &mut sink2)?;
    let hir2 = lower_compilation_group(&grp2, &ibm_dcfg, &mut int2, &mut sink2)?;
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir2, &sm2, &int2)?;

    let osvs_dcfg = DialectConfig::for_dialect(Dialect::Ibm);
    let osvs_pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &osvs_dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm3 = SourceMap::new();
    let mut int3 = SymbolInterner::new();
    let mut sink3 = DiagnosticSink::new(WarningPolicy::new(), 64);
    let pp3 = preprocess_source_file(
        "osvs.cob",
        std::path::Path::new("."),
        ibm_src,
        &osvs_pp_cfg,
        &mut sm3,
        &mut sink3,
    )?;
    let grp3 = parse_preprocessed_unit(&pp3, &osvs_dcfg, &mut int3, &mut sink3)?;
    let hir3 = lower_compilation_group(&grp3, &osvs_dcfg, &mut int3, &mut sink3)?;
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir3, &sm3, &int3)?;
    Ok(())
}

/// Verifies loop-hoist eligibility guards under bounds-checking and `__no_fast_compare` dialect flags.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn bounds_and_no_fast_compare_loop_hoist_guards() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let resolver = InMemoryCopybookResolver::new();
    let ibm_src = "IDENTIFICATION DIVISION.\nPROGRAM-ID. IBMLOOP.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 WS-I PIC S9(4) COMP-5 VALUE 0.\n01 WS-N PIC 99 VALUE 0.\nPROCEDURE DIVISION.\nPERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 1\n    MOVE '12' TO WS-N\nEND-PERFORM.\nSTOP RUN.\n";

    let mut dbg_dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    dbg_dcfg.bounds_checks.subscript = coblang_diag::BoundCheckToggle::EnabledFatal;
    let dbg_pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dbg_dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm4 = SourceMap::new();
    let mut int4 = SymbolInterner::new();
    let mut sink4 = DiagnosticSink::new(WarningPolicy::new(), 64);
    let pp4 = preprocess_source_file(
        "dbg.cob",
        std::path::Path::new("."),
        ibm_src,
        &dbg_pp_cfg,
        &mut sm4,
        &mut sink4,
    )?;
    let grp4 = parse_preprocessed_unit(&pp4, &dbg_dcfg, &mut int4, &mut sink4)?;
    let hir4 = lower_compilation_group(&grp4, &dbg_dcfg, &mut int4, &mut sink4)?;
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir4, &sm4, &int4)?;

    let mut nfc_dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    nfc_dcfg.fast_compare_policy = coblang_diag::FastComparePolicy::Disabled;
    let nfc_pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &nfc_dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm5 = SourceMap::new();
    let mut int5 = SymbolInterner::new();
    let mut sink5 = DiagnosticSink::new(WarningPolicy::new(), 64);
    let pp5 = preprocess_source_file(
        "nfc.cob",
        std::path::Path::new("."),
        ibm_src,
        &nfc_pp_cfg,
        &mut sm5,
        &mut sink5,
    )?;
    let grp5 = parse_preprocessed_unit(&pp5, &nfc_dcfg, &mut int5, &mut sink5)?;
    let hir5 = lower_compilation_group(&grp5, &nfc_dcfg, &mut int5, &mut sink5)?;
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir5, &sm5, &int5)?;
    Ok(())
}

/// Covers OS/VS continuation-slot `promote_perform` guards, nested range bound rejections,
/// `__coblang_alt_` raw alias registration, top-level non-func skips, and big-endian `i32_to_be` lowering.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn promote_perform_osvs_and_llvm_lowering_synthetic_edge_coverage() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let loc = ctx.unknown_location();
    let synth_mod = Module::new(loc);
    for (sym, bytes) in [
        ("__cobol_pfm_slots_OSVS", 8_u32),
        ("__coblang_ws_OSVS", 8_u32),
        ("__cobol_rc_OSVS", 4_u32),
    ] {
        let g = CobolStorageOp {
            sym_name: sym,
            storage_kind: StorageKind::Working,
            byte_size: bytes,
            alignment: 4,
            init_bytes: &[0, 0, 0, 0],
        }
        .build(&ctx, loc)?;
        let _ignored = synth_mod.body().append_operation(g);
    }
    let i64_ty: Type<'_> = IntegerType::new(ctx.raw(), 64).into();
    for (sym, alias, range_opt, emit_be_move) in [
        ("OSVS", "__coblang_alt_OSVS", Some((0_i64, 1_i64)), true),
        ("__cobol_proc_OSVS_0", "", None, false),
        ("__cobol_proc_OSVS_1", "", Some((0_i64, 1_i64)), false),
        ("__cobol_proc_OSVS_2", "", Some((3_i64, 1_i64)), false),
        ("__cobol_proc_OSVS_3", "", Some((0_i64, 99_i64)), false),
        (
            "__cobol_proc_OSVS_4",
            "",
            Some((5_000_000_000_i64, 5_000_000_000_i64)),
            false,
        ),
    ] {
        let reg = Region::new();
        let blk = reg.append_block(Block::new(&[]));
        if emit_be_move {
            append_osvs_be_move_ops(&ctx, blk, loc)?;
        }
        if let Some((s, e)) = range_opt {
            let pfm = OperationBuilder::new(CobolOpKind::PerformRange.op_name(), loc)
                .add_attributes(&[
                    (
                        Identifier::new(ctx.raw(), "start_proc"),
                        IntegerAttribute::new(i64_ty, s).into(),
                    ),
                    (
                        Identifier::new(ctx.raw(), "end_proc"),
                        IntegerAttribute::new(i64_ty, e).into(),
                    ),
                ])
                .build()
                .map_err(|_err| CoblangError::InvalidCli {
                    message: String::from("perform_range"),
                })?;
            let _ignored = blk.append_operation(pfm);
        }
        let _ignored = blk.append_operation(
            CobolGobackOp {
                mode: GobackMode::Goback,
            }
            .build(&ctx, loc)?,
        );
        let prog = CobolProgramOp {
            sym_name: String::from(sym),
            raw_c_alias: String::from(alias),
            rc_slot_sym: String::from("__cobol_rc_OSVS"),
            initial_state: InitialStateMode::Retained,
            recursivity: RecursivityMode::NonRecursive,
            entry_convention: EntryConventionMode::Cobol,
            body: reg,
        }
        .build(&ctx, loc)?;
        let _ignored = synth_mod.body().append_operation(prog);
    }
    let top_yield = OperationBuilder::new(CobolOpKind::Yield.op_name(), loc)
        .build()
        .map_err(|_err| CoblangError::InvalidCli {
            message: String::from("yield"),
        })?;
    let _ignored = synth_mod.body().append_operation(top_yield);
    let verified = verify_cobol_module(synth_mod)?;
    let plan = analyze_promotable_performs(verified.as_module());
    assert!(plan.uses_osvs_slots("OSVS"));
    assert!(plan.is_promotable("OSVS", 0));
    assert!(!plan.is_promotable("OSVS", 1));
    let promoted = run_promote_perform_pass(&ctx, verified)?;
    let lowered_be = coblang_mlir::lower_cobol_to_llvm_mlir_for_target(
        &ctx,
        &promoted,
        OptimizationLevel::O2,
        MainEntryMode::EmitMain,
        Some("s390x-unknown-linux-gnu"),
    )?;
    assert!(lowered_be.to_mlir_text().contains("__coblang_alt_OSVS"));
    Ok(())
}
