//! Split test slice `part2` for `phase6_sema_coverage`.

use super::*;

/// Covers 100% of `cobol2023.rs` (`ASYNC` `CALL`/`PERFORM`/`WAIT`, MCS `SEND`/`RECEIVE`, and `APPLY COMMIT`).
///
/// # Errors
///
/// Propagates preprocessing, parsing, or assertion errors.
#[test]
fn cover_cobol2023_async_mcs_and_apply_commit() -> Result<()> {
    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let sink = run_free_sema("c2023_full.cob", SRC_COBOL2023_FULL, &c23)?;
    ensure_ok(
        sink.error_count() > 0,
        "expected cobol2023 negative-branch diagnostics",
    )
}

/// Covers `cobol2014.rs` dynamic-capacity tables (`OCCURS DYNAMIC`, `INITIALIZED`, writes across all verbs,
/// and `m11_pointers.rs` `FREE` / `BY VALUE`).
///
/// # Errors
///
/// Propagates preprocessing, parsing, or assertion errors.
#[test]
fn cover_cobol2014_dynamic_tables_and_m11_free() -> Result<()> {
    let c14 = DialectConfig::for_dialect(Dialect::Cobol2014);
    let sink = run_free_sema("c2014_dyn.cob", SRC_COBOL2014_DYN, &c14)?;
    ensure_ok(
        sink.error_count() > 0,
        "expected invalid OCCURS DYNAMIC diagnostics",
    )
}

/// Covers `cobol2014.rs` `USAGE FUNCTION-POINTER` (`SET`, prototype checks, pointer copy, invocation,
/// `refmod`, `ALL` wildcard, `OMITTED`, `STRONG` args) and `PROCEDURE DIVISION RAISING`.
///
/// # Errors
///
/// Propagates preprocessing, parsing, or assertion errors.
#[test]
fn cover_cobol2014_function_pointers_and_raising() -> Result<()> {
    let c14 = DialectConfig::for_dialect(Dialect::Cobol2014);
    let sink = run_free_sema("c2014_fp_raising.cob", SRC_COBOL2014_FP_RAISING, &c14)?;
    ensure_ok(
        sink.error_count() > 0,
        "expected function-pointer and RAISING diagnostics",
    )
}

/// Covers `cobol2014.rs` OO method overloading and `infer_approx_hir_expr_cat` arms.
///
/// Exercises `encode_oo_param_sig_tag`, `validate_and_record_oo_overload` in pre-2014 and 2014 modes,
/// `resolve_best_oo_method_overload`, `score_oo_overload_candidate`, and `score_single_non_strong_param`.
///
/// # Errors
///
/// Propagates preprocessing, parsing, or assertion errors.
#[test]
fn cover_cobol2014_oo_method_overloading_and_expr_categories() -> Result<()> {
    let c02 = DialectConfig::for_dialect(Dialect::Cobol2002);
    let pre14_sink = run_free_sema("oo_ovl_pre14.cob", SRC_PRE2014_OVL, &c02)?;
    ensure_ok(
        pre14_sink.error_count() > 0,
        "expected pre-2014 overloading rejection",
    )?;
    let c14 = DialectConfig::for_dialect(Dialect::Cobol2014);
    let sink = run_free_sema("oo_ovl_2014.cob", SRC_COBOL2014_OO_OVL, &c14)?;
    ensure_ok(
        sink.error_count() > 0,
        "expected duplicate/ambiguous/unmatched overload diagnostics",
    )
}

/// Covers `oo_iso2002.rs` generic class & interface expansion, AST substitution, `PROPERTY` synthesis,
/// and every `SymbolInterner::with_limit` error-propagation `?` path.
///
/// # Errors
///
/// Propagates preprocessing, parsing, or assertion errors.
#[test]
fn cover_oo_iso2002_generics_properties_and_interner_limits() -> Result<()> {
    let c14 = DialectConfig::for_dialect(Dialect::Cobol2014);
    let (grp, base_interner, _) =
        parse_free_group("oo_gen_props.cob", SRC_OO_GENERICS_PROPS, &c14)?;
    let base_count = count_interned_symbols(&base_interner);
    for extra in 0..24 {
        let mut lim = clone_interner_with_limit(&base_interner, base_count, base_count + extra)?;
        let mut lim_sink = DiagnosticSink::new(WarningPolicy::new(), 256);
        let _ignored = preprocess_oo_compilation_group(&grp, &mut lim, &mut lim_sink);
    }

    for prop_src in [
        "IDENTIFICATION DIVISION.\nCLASS-ID. C-FRO.\nFACTORY.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 P1 PIC 9 PROPERTY WITH NO SET.\nEND FACTORY.\nEND CLASS C-FRO.\n",
        "IDENTIFICATION DIVISION.\nCLASS-ID. C-OWO.\nOBJECT.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 P1 PIC 9 PROPERTY WITH NO GET.\nEND OBJECT.\nEND CLASS C-OWO.\n",
    ] {
        let (p_grp, prop_interner, _) = parse_free_group("oo_prop_lim.cob", prop_src, &c14)?;
        let sym_total = count_interned_symbols(&prop_interner);
        let mut lim = clone_interner_with_limit(&prop_interner, sym_total, sym_total)?;
        let mut lim_sink = DiagnosticSink::new(WarningPolicy::new(), 64);
        ensure_ok(
            preprocess_oo_compilation_group(&p_grp, &mut lim, &mut lim_sink).is_err(),
            "expected interner limit error during property synthesis",
        )?;
    }

    let sink = run_free_sema("oo_gen_props_full.cob", SRC_OO_GENERICS_PROPS, &c14)?;
    ensure_ok(
        sink.error_count() > 0,
        "expected missing/arity generic template diagnostics",
    )
}

/// Covers `oo_iso2002.rs` interface conformance, diamond subtyping, `ACTIVE-CLASS`, `FACTORY OF`,
/// `ONLY`, `SELF` in `FINAL` factory/object and non-OO program contexts, and direct catalog helpers.
///
/// # Errors
///
/// Propagates preprocessing, parsing, or assertion errors.
#[test]
fn cover_oo_iso2002_conformance_subtyping_and_ref_compatibility() -> Result<()> {
    let c14 = DialectConfig::for_dialect(Dialect::Cobol2014);
    let sink = run_free_sema("oo_conformance_refs.cob", SRC_OO_CONFORMANCE_REFS, &c14)?;
    ensure_ok(
        sink.error_count() > 0,
        "expected OO conformance and OBJECT REFERENCE diagnostics",
    )?;
    cover_direct_oo_catalog_edge_cases(&c14)
}
