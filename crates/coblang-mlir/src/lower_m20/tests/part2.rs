//! Unit test slice `part2` for `lower_m20`.

use super::*;

/// Exercises all XML special registers, `TRIM`/`HEX-OF`/`LENGTH`/`BYTE-LENGTH`/`NUMVAL`/`NUMVAL-C`,
/// `XML`/`JSON` option permutations, OO comparisons, and `HirExpr::CallFunction` / `M12Call` fallbacks.
#[test]
fn m20_mlir_registers_intrinsics_markup_and_oo_branches() {
    let mut dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = dcfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::OoCobol,
        FeatureDisposition::Ok,
    );
    dcfg.xml_parse_mode = XmlParseMode::Compat;
    dcfg.dpc_in_data = DpcInDataMode::All;
    must(
        lower_src(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. NOOO.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
            &dcfg,
        )
        .is_some(),
    );
    let mut dcfg_xmlss = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = dcfg_xmlss.feature_rules.insert(
        coblang_diag::FeatureRuleKey::OoCobol,
        FeatureDisposition::Ok,
    );
    let period_src = M20_TEST_SRC
        .replace("DECIMAL-POINT IS COMMA.", "")
        .replace("PIC 99,99.", "PIC 99.99.");
    must(lower_src(&period_src, &dcfg_xmlss).is_some());

    let out = lower_src(M20_TEST_SRC, &dcfg);
    must(out.is_some());

    let _ignored = out.map(|(mut hir, sm, interner)| {
        let mut ext_interner = interner;
        let unknown_sym = ext_interner.intern("UNKNOWNFN").unwrap_or(SymbolId::new(0));
        exercise_synthetic_oo_class_templates(&mut hir.0.classes, &sm, &ext_interner);
        prepare_driver_program_for_m20_edges(&mut hir.0.programs, unknown_sym, &mut ext_interner);

        let ctx = CobolMlirContext::new();
        let cob_opt = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &ext_interner).ok();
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
        let mut hir_w32 = hir.clone();
        hir_w32.0.pointer_width = coblang_common::PointerByteWidth::Bytes4;
        must(lower_hir_to_cobol_mlir(&ctx, &hir_w32, &sm, &ext_interner).is_ok());
        exercise_synthetic_m20_stmt_guards(&ctx, &hir, &sm, &ext_interner);
        exercise_non_m20_call_fallbacks(&ctx, &hir, &sm, &ext_interner, unknown_sym);
        exercise_m20_split_intrinsics_and_oo_edges(&ctx, &hir, &sm, &ext_interner);
        exercise_m20_oo_template_and_deferred_errors(&ctx, &hir, &sm, &mut ext_interner);
    });
}
