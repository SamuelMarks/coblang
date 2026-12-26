//! Shared test helper functions `helpers_ext` for `mlir_gap_closure_11`.

use super::*;

/// Locates `needle` inside `text` and builds a [`SourceSpan`] of `len` bytes in `fid`.
///
/// # Arguments
///
/// * `fid` - Owning [`FileId`].
/// * `text` - Full source text registered for `fid`.
/// * `needle` - Substring locating the start offset.
/// * `len` - Span byte length.
pub(super) fn span_in_text(fid: FileId, text: &str, needle: &str, len: u32) -> SourceSpan {
    let off = u32::try_from(text.find(needle).unwrap_or(0)).unwrap_or(0);
    SourceSpan::new(
        fid,
        ByteOffset::new(off),
        ByteLength::new(len),
        ExpansionId::ROOT,
    )
}

/// Builds the 5 `PROF` quoted-`ENTRY` hooks and 2 `MOD_ENTRY_DECL` hooks for `lower_m13.rs`, returning `(sp_cont, stmts)`.
///
/// # Arguments
///
/// * `fid1` - [`FileId`] of [`GAP11_M13_DECL_SRC`].
/// * `fid2` - [`FileId`] of `src_no_decl`.
/// * `src_no_decl` - Source text without `END DECLARATIVES`.
pub(super) fn build_gap11_m13_prof_and_decl_stmts(
    fid1: FileId,
    fid2: FileId,
    src_no_decl: &str,
) -> (SourceSpan, Vec<HirStmt>) {
    let sp_cont = span_in_text(fid1, GAP11_M13_DECL_SRC, "CONTINUE", 8);
    let sp_edbl = span_in_text(fid1, GAP11_M13_DECL_SRC, "ENTRY \"MyQuoted\"", 16);
    let sp_esgl = span_in_text(fid1, GAP11_M13_DECL_SRC, "ENTRY 'MySingle'", 16);
    let sp_eunc = span_in_text(fid1, GAP11_M13_DECL_SRC, "ENTRY \"unclosed", 15);
    let sp_ebar = span_in_text(fid1, GAP11_M13_DECL_SRC, "ENTRY BARE", 10);
    let sp_nodecl = span_in_text(fid2, src_no_decl, "END OTHER", 9);

    let stmts = vec![
        mk_dbg(
            "__M13_RT__:PROF:REG:1",
            "S\tP\tCONT",
            HirDebugContents::Spaces,
            sp_cont,
        ),
        mk_dbg(
            "__M13_RT__:PROF:REG:1",
            "S\tP\tMYQUOTED",
            HirDebugContents::Spaces,
            sp_edbl,
        ),
        mk_dbg(
            "__M13_RT__:PROF:ENTER:1",
            "S\tP\tMYSINGLE",
            HirDebugContents::Spaces,
            sp_esgl,
        ),
        mk_dbg(
            "__M13_RT__:PROF:REG:1",
            "S\tP\tUNCLOSED",
            HirDebugContents::Spaces,
            sp_eunc,
        ),
        mk_dbg(
            "__M13_RT__:PROF:REG:1",
            "S\tP\tBARE",
            HirDebugContents::Spaces,
            sp_ebar,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:MOD_ENTRY_DECL",
            "M12M13",
            HirDebugContents::Spaces,
            sp_cont,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:MOD_ENTRY_DECL",
            "M12M13",
            HirDebugContents::Spaces,
            sp_nodecl,
        ),
    ];
    (sp_cont, stmts)
}

/// Builds the 2 `EV_CUR` and 5 `EV:3` (`AT END` resolution and duplicate suppression) trace hooks.
///
/// # Arguments
///
/// * `fid1` - [`FileId`] of [`GAP11_M13_DECL_SRC`].
/// * `sp_cont` - Span pointing at `"CONTINUE"`.
pub(super) fn build_gap11_m13_ev_trace_stmts(fid1: FileId, sp_cont: SourceSpan) -> Vec<HirStmt> {
    let sp_at_end = span_in_text(fid1, GAP11_M13_DECL_SRC, "SEARCH T AT END", 16);
    let sp_bare_end = span_in_text(fid1, GAP11_M13_DECL_SRC, "SEARCH U END", 13);
    let sp_no_end = span_in_text(fid1, GAP11_M13_DECL_SRC, "MOVE 9 TO Z", 11);

    vec![
        mk_dbg(
            "__M13_RT__:TRACE:EV_CUR:1",
            "SEC-1",
            HirDebugContents::Spaces,
            sp_cont,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV_CUR:bad",
            "SEC-1",
            HirDebugContents::Spaces,
            sp_cont,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV:3",
            "AT END",
            HirDebugContents::Spaces,
            sp_at_end,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV:3",
            "AT END",
            HirDebugContents::Spaces,
            sp_bare_end,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV:3",
            "AT END",
            HirDebugContents::Spaces,
            sp_no_end,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV:3",
            "STOP",
            HirDebugContents::Spaces,
            sp_cont,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV:3",
            "STOP",
            HirDebugContents::Spaces,
            sp_cont,
        ),
    ]
}

/// Compiles free-format COBOL `src` under `dialect` into `(SourceMap, SymbolInterner, ResolvedHirModule)`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dialect` - Target [`Dialect`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing, parsing, or semantic lowering fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn compile_free_hir(
    src: &str,
    dialect: Dialect,
) -> Result<(SourceMap, SymbolInterner, ResolvedHirModule)> {
    let mut dcfg = DialectConfig::for_dialect(dialect);
    dcfg.max_pic_digits = 38;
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
    let unit = preprocess_source_file("gap.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let grp = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink)?;
    assert_eq!(
        sink.error_count(),
        0,
        "diagnostics: {:?}",
        sink.diagnostics()
    );
    Ok((sm, interner, hir))
}

/// Replaces one post-float `DigitSlot` in `ED-PH1` and `ED-PH2` with `ZeroSuppress` cloned from `ED-Z`
/// so `is_inline_simd_scatter_eligible` exercises both phase-1 and phase-2 rejection branches.
///
/// # Arguments
///
/// * `hir` - Mutable [`ResolvedHirModule`] containing `BESIMD`.
/// * `interner` - [`SymbolInterner`] resolving item names.
pub(super) fn inject_phase1_and_phase2_float_suppress_ops(
    hir: &mut ResolvedHirModule,
    interner: &SymbolInterner,
) {
    let Some(p0) = hir.0.programs.first_mut() else {
        return;
    };
    let z_op_opt = p0.data_items.iter().find_map(|it| {
        let nm = it.name.and_then(|s| interner.resolve_original(s).ok())?;
        if nm == "ED-Z"
            && let HirType::NumericEdited { edit_ops, .. } = &it.ty
        {
            return edit_ops.first().copied();
        }
        None
    });
    let Some(z_op) = z_op_opt else {
        return;
    };
    let mut patched_tys = BTreeMap::new();
    for it in &mut p0.data_items {
        let Some(nm) = it.name.and_then(|s| interner.resolve_original(s).ok()) else {
            continue;
        };
        if (nm == "ED-PH1" || nm == "ED-PH2")
            && let HirType::NumericEdited { edit_ops, .. } = &mut it.ty
        {
            let target_idx = if nm == "ED-PH1" { 3 } else { 4 };
            if let Some(slot) = edit_ops.get_mut(target_idx) {
                *slot = z_op;
            }
            let _ignored = patched_tys.insert(it.id, it.ty.clone());
        }
    }
    for proc_def in &mut p0.procedures {
        for st in &mut proc_def.statements {
            if let HirStmt::Move { dst, .. } = st
                && let Some(new_ty) = patched_tys.get(&dst.item)
            {
                dst.effective_ty = new_ty.clone();
            }
        }
    }
}
