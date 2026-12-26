//! Cohesive `rd_catalog` submodule for `m18_report`.

use super::group_validation::{
    lower_rd_code_clause, lower_rd_col_limit, lower_rd_controls, lower_rd_groups,
};
use super::{UnitReportCatalog, solve_report_section_storage_infallible};
use crate::layout::SolvedDataLayout;
use crate::lower_hir::{UnitLowerCtx, simple_place_for_item};
use crate::picture::PictureContext;
use crate::symbols::{ResolvedSymbol, SymbolCandidate, SymbolTable};
use coblang_common::{
    ByteOffset, DataItemId, Dialect, FileConnectorId, LevelNumber, ProcedureId, ReportId, Result,
    ScopeId, SourceSpan, SymbolId,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    HirDataItem, HirPlace, HirReportHookPlan, HirReportPageLimits, HirReportPlan,
    HirStorageSection, HirType,
};
use coblang_syntax::ast::{
    DataClauseCounts, DataDivision, DataEntry, DataEntryName, GlobalVisibility, OccursClause,
    OccursUpperBound, ProcedureDivision, RdEntry, ReportGroupEntry, ReportGroupType,
    StorageLinkageFlags, SyncAlignment, UseClause, ValueAtom,
};
use std::collections::{BTreeMap, BTreeSet};

impl UnitReportCatalog {
    /// Looks up an `RD` by symbol (local first, then inherited `GLOBAL`).
    ///
    /// # Arguments
    ///
    /// * `sym` - `RD` identifier symbol.
    #[must_use]
    pub fn lookup_rd(&self, sym: SymbolId) -> Option<&(ReportId, String, bool)> {
        self.rd_by_sym
            .get(&sym)
            .or_else(|| self.inherited_rds.get(&sym))
    }

    /// Looks up a typed report group by symbol (local first, then inherited `GLOBAL`).
    ///
    /// # Arguments
    ///
    /// * `sym` - Report group identifier symbol.
    #[must_use]
    pub fn lookup_group(
        &self,
        sym: SymbolId,
    ) -> Option<&(ReportId, String, String, ReportGroupType)> {
        self.group_by_sym
            .get(&sym)
            .or_else(|| self.inherited_groups.get(&sym))
    }
}

/// Synthesizes per-`RD` `PAGE-COUNTER`, `LINE-COUNTER`, `PRINT-SWITCH`, `VARYING` indices,
/// and `01`..`49` `REPORT SECTION` backing storage in `SolvedDataLayout`.
///
/// # Arguments
///
/// * `report_section` - Parsed `RD` entries.
/// * `scope` - Unit lexical [`ScopeId`].
/// * `pic_ctx` - Active [`PictureContext`].
/// * `out` - Mutable [`SolvedDataLayout`].
/// * `env` - Shared [`crate::layout::DataLayoutEnv`] holding dialect configuration, symbol tables, and diagnostic sink.
///
/// # Errors
///
/// This entry point is infallible and always returns `Ok(())`.
pub fn solve_report_section_storage(
    report_section: &[RdEntry],
    scope: ScopeId,
    pic_ctx: PictureContext,
    out: &mut SolvedDataLayout,
    env: crate::layout::DataLayoutEnv<'_>,
) -> Result<()> {
    solve_report_section_storage_infallible(report_section, scope, pic_ctx, out, env);
    Ok(())
}

/// Extracts the effective `(varying_sym, from_val, by_val, span)` tuple for a report `OCCURS` clause,
/// falling back to `occ.base.indexed_by` when the shared `OCCURS` parser captured `VARYING <id>`.
///
/// # Arguments
///
/// * `occ` - Report `OCCURS` AST clause.
pub(super) fn effective_rd_varying(
    occ: &coblang_syntax::ast::ReportOccursExtAst,
) -> Option<(SymbolId, i64, i64, SourceSpan)> {
    occ.varying.or_else(|| {
        occ.base
            .indexed_by
            .first()
            .copied()
            .map(|sym| (sym, 1, 1, occ.base.span))
    })
}

/// Allocates implicit 4-byte signed binary items for undeclared `OCCURS ... VARYING` identifiers in `rd`.
///
/// # Arguments
///
/// * `rd` - `RD` entry whose report groups are scanned for `OCCURS ... VARYING`.
/// * `scope` - Unit lexical [`ScopeId`].
/// * `s9_9` - Synthesized 4-byte binary [`HirType`].
/// * `out` - Mutable [`SolvedDataLayout`] receiving synthesized items.
/// * `symtab` - Mutable [`SymbolTable`] receiving symbol bindings.
pub(super) fn alloc_rd_varying_vars(
    rd: &RdEntry,
    scope: ScopeId,
    s9_9: &HirType,
    out: &mut SolvedDataLayout,
    symtab: &mut SymbolTable,
) {
    for g in &rd.groups {
        if let Some(occ) = &g.occurs
            && let Some((v_sym, _, _, v_sp)) = effective_rd_varying(occ)
            && symtab.resolve_symbol_silent(scope, v_sym, &[]).is_none()
        {
            let v_id = DataItemId::new(u32::try_from(out.items.len()).unwrap_or(0));
            out.items.push(HirDataItem {
                id: v_id,
                scope,
                name: Some(v_sym),
                level: LevelNumber::Independent77,
                parent: None,
                children: Vec::new(),
                section: HirStorageSection::WorkingStorage,
                ty: s9_9.clone(),
                byte_offset: ByteOffset::ZERO,
                total_byte_size: 4,
                dimensions: Vec::new(),
                redefines: None,
                strong_typedef: None,
                initial_value: None,
                span: v_sp,
            });
            symtab.insert_symbol(
                scope,
                v_sym,
                SymbolCandidate {
                    target: ResolvedSymbol::DataItem(v_id),
                    qualifiers: Vec::new(),
                    visibility: rd.global,
                },
            );
        }
    }
}

/// Allocates a single 4-byte binary special-register item qualified by `rd.report_name`.
///
/// # Arguments
///
/// * `scope` - Unit lexical [`ScopeId`].
/// * `reg_sym` - Special-register [`SymbolId`] (`PAGE-COUNTER`, `LINE-COUNTER`, or `PRINT-SWITCH`).
/// * `rd` - Enclosing [`RdEntry`] supplying report name, visibility, and span.
/// * `ty` - Synthesized 4-byte binary [`HirType`].
/// * `out` - Mutable [`SolvedDataLayout`] receiving the allocated item.
/// * `symtab` - Mutable [`SymbolTable`] receiving the `RD`-qualified symbol binding.
pub(super) fn alloc_rd_special_reg(
    scope: ScopeId,
    reg_sym: SymbolId,
    rd: &RdEntry,
    ty: HirType,
    out: &mut SolvedDataLayout,
    symtab: &mut SymbolTable,
) -> DataItemId {
    let id = DataItemId::new(u32::try_from(out.items.len()).unwrap_or(0));
    out.items.push(HirDataItem {
        id,
        scope,
        name: Some(reg_sym),
        level: LevelNumber::Independent77,
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty,
        byte_offset: ByteOffset::ZERO,
        total_byte_size: 4,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span: rd.span,
    });
    symtab.insert_symbol(
        scope,
        reg_sym,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(id),
            qualifiers: vec![rd.report_name],
            visibility: rd.global,
        },
    );
    id
}

/// Converts `ReportGroupEntry` items into synthetic `DataEntry` declarations for layout calculation.
///
/// # Arguments
///
/// * `groups` - Report group entries under one `RD`.
/// * `pic_ctx` - Active [`PictureContext`].
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Shared [`SymbolInterner`].
pub(super) fn synthesize_rd_data_entries(
    groups: &[ReportGroupEntry],
    pic_ctx: PictureContext,
    dialect: &DialectConfig,
    interner: &mut SymbolInterner,
) -> Vec<DataEntry> {
    let mut out = Vec::with_capacity(groups.len());
    for (idx, g) in groups.iter().enumerate() {
        let lvl_num = g.level.as_u8();
        let has_child = groups
            .get(idx + 1)
            .is_some_and(|nxt| nxt.level.as_u8() > lvl_num);
        _ = (pic_ctx, dialect);
        let picture = g.picture.map_or_else(
            || {
                if !has_child && g.sums.is_empty() {
                    let fallback_len = estimate_value_len(&g.values, interner).max(1);
                    let pic_sym = interner
                        .intern(&format!("X({fallback_len})"))
                        .unwrap_or(SymbolId::new(0));
                    Some((pic_sym, g.span))
                } else {
                    None
                }
            },
            Some,
        );
        let occurs = g.occurs.as_ref().map_or_else(
            || {
                if g.columns.len() > 1 {
                    let cnt = u32::try_from(g.columns.len()).unwrap_or(1);
                    Some(OccursClause {
                        min: cnt,
                        max: OccursUpperBound::Bounded(cnt),
                        depending_on: None,
                        keys: Vec::new(),
                        indexed_by: Vec::new(),
                        meta: coblang_syntax::ast::OccursSyntaxMeta::default(),
                        span: g.span,
                    })
                } else {
                    None
                }
            },
            |occ_ext| {
                let mut base = occ_ext.base.clone();
                if effective_rd_varying(occ_ext).is_some() {
                    base.indexed_by.clear();
                }
                Some(base)
            },
        );
        out.push(DataEntry {
            level: g.level,
            name: g.name,
            redefines: None,
            renames: None,
            picture,
            usage: g.usage.clone(),
            sign: g.sign,
            justified: g.justified,
            blank_when_zero: g.blank_when_zero,
            sync: SyncAlignment::Unsynchronized,
            occurs,
            value: None,
            flags: StorageLinkageFlags::default(),
            clause_counts: DataClauseCounts::default(),
            span: g.span,
        });
    }
    out
}

/// Estimates byte length from `VALUE` literals when `PIC` is omitted on a report literal item.
///
/// # Arguments
///
/// * `values` - Sequence of `(ValueAtom, SourceSpan)` literals declared on the report entry.
/// * `interner` - Shared [`SymbolInterner`] used to resolve numeric and identifier literal text.
pub(super) fn estimate_value_len(
    values: &[(ValueAtom, SourceSpan)],
    interner: &SymbolInterner,
) -> u32 {
    let mut best = 1_u32;
    for (atom, _) in values {
        let n = match atom {
            ValueAtom::String { bytes, .. } => u32::try_from(bytes.len()).unwrap_or(1),
            ValueAtom::Integer(sym) | ValueAtom::Float(sym) => {
                u32::try_from(interner.resolve_original(*sym).map_or(1, str::len)).unwrap_or(1)
            }
            ValueAtom::Decimal { digits, .. } => {
                let a = interner.resolve_original(*digits).map_or(1, str::len);
                u32::try_from(a.saturating_add(1)).unwrap_or(1)
            }
            _ => 1,
        };
        best = best.max(n);
    }
    best
}

/// Builds [`UnitReportCatalog`] and validates `FD ... REPORT IS`, `RD`, and `USE BEFORE REPORTING` bindings.
///
/// # Arguments
///
/// * `data` - Unit `DATA DIVISION`.
/// * `proc_div` - Unit `PROCEDURE DIVISION`.
/// * `normal_proc_cnt` - Count of non-declarative procedures (base `ProcedureId` for declaratives).
/// * `inherited` - Optional parent [`UnitReportCatalog`] for `IS GLOBAL` inheritance.
/// * `interner` - Shared [`SymbolInterner`].
/// * `sink` - Diagnostic sink.
pub fn build_unit_report_catalog(
    data: &DataDivision,
    proc_div: &ProcedureDivision,
    normal_proc_cnt: u32,
    inherited: Option<&UnitReportCatalog>,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> UnitReportCatalog {
    let mut cat = UnitReportCatalog::default();
    if let Some(parent) = inherited {
        cat.inherited_rds.clone_from(&parent.inherited_rds);
        cat.inherited_groups.clone_from(&parent.inherited_groups);
        cat.report_file_syms.clone_from(&parent.report_file_syms);
        for (&rid, hooks) in &parent.hooks_by_report {
            for (h, vis) in hooks {
                if *vis == GlobalVisibility::Global {
                    cat.hooks_by_report
                        .entry(rid)
                        .or_default()
                        .push((h.clone(), *vis));
                }
            }
        }
    }

    let mut fd_by_report: BTreeMap<SymbolId, SymbolId> = BTreeMap::new();
    let rd_set: BTreeSet<SymbolId> = data.report_section.iter().map(|r| r.report_name).collect();

    for fd in &data.file_section {
        if !fd.reports.is_empty() {
            cat.report_file_syms.insert(fd.file_name);
        }
        for &(rep_sym, _) in &fd.report_spans {
            fd_by_report.insert(rep_sym, fd.file_name);
        }
    }

    for (idx, rd) in data.report_section.iter().enumerate() {
        let rid = ReportId::new(u32::try_from(idx).unwrap_or(0));
        let orig_rd = String::from(
            interner
                .resolve_original(rd.report_name)
                .unwrap_or("report"),
        );
        if !fd_by_report.contains_key(&rd.report_name) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                Some(rd.span),
                format!("`{orig_rd}` is not defined in any `FD`"),
            ));
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(rd.span),
                format!("report `{orig_rd}` is not referenced by any `FD ... REPORT IS` clause"),
            ));
        }
        let mut has_detail = false;
        collect_typed_groups_into_catalog(
            &rd.groups,
            rid,
            &orig_rd,
            rd.global,
            &mut has_detail,
            &mut cat,
            interner,
        );
        cat.rd_by_sym
            .insert(rd.report_name, (rid, orig_rd.clone(), has_detail));
        if rd.global == GlobalVisibility::Global {
            cat.inherited_rds
                .insert(rd.report_name, (rid, orig_rd, has_detail));
        }
    }

    validate_fd_report_refs_and_hooks(
        data,
        proc_div,
        normal_proc_cnt,
        &rd_set,
        &mut cat,
        interner,
        sink,
    );
    cat
}

/// Validates `FD ... REPORT IS` references and indexes `USE BEFORE REPORTING` hooks in `cat`.
///
/// # Arguments
///
/// * `data` - Unit `DATA DIVISION`.
/// * `proc_div` - Unit `PROCEDURE DIVISION`.
/// * `normal_proc_cnt` - Count of non-declarative procedures.
/// * `rd_set` - Declared `RD` report symbols in `data.report_section`.
/// * `cat` - Mutable [`UnitReportCatalog`] being populated.
/// * `interner` - Shared [`SymbolInterner`].
/// * `sink` - Diagnostic sink.
pub(super) fn validate_fd_report_refs_and_hooks(
    data: &DataDivision,
    proc_div: &ProcedureDivision,
    normal_proc_cnt: u32,
    rd_set: &BTreeSet<SymbolId>,
    cat: &mut UnitReportCatalog,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    for fd in &data.file_section {
        for &(rep_sym, rep_span) in &fd.report_spans {
            if !rd_set.contains(&rep_sym) {
                let lbl = interner.resolve_original(rep_sym).unwrap_or("report");
                let _ignored = cat.seen_undef_reports.borrow_mut().insert(rep_sym);
                if data.report_section.is_empty() {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0004UndefinedSymbol,
                        Some(rep_span),
                        format!("no `RD` entry defined for report `{lbl}`"),
                    ));
                }
            } else if let Some((_, orig_rd, false)) = cat.rd_by_sym.get(&rep_sym) {
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Redefinition,
                    Some(rep_span),
                    format!("no `DETAIL` line defined in report `{orig_rd}`"),
                ));
            }
        }
    }

    let mut pid = normal_proc_cnt;
    for decl in &proc_div.declaratives {
        let para_cnt = u32::try_from(decl.paragraphs.len()).unwrap_or(0);
        let start_proc = ProcedureId::new(pid);
        let end_proc = ProcedureId::new(pid.saturating_add(para_cnt));
        pid = pid.saturating_add(1).saturating_add(para_cnt);

        if let UseClause::BeforeReporting {
            global,
            group,
            use_span,
        } = &decl.use_clause
        {
            if let Some((rid, _, grp_up, _)) = cat.lookup_group(*group).cloned() {
                cat.hooks_by_report.entry(rid).or_default().push((
                    HirReportHookPlan {
                        group_name: grp_up,
                        start_proc,
                        end_proc,
                    },
                    *global,
                ));
            } else {
                let lbl = interner.resolve_original(*group).unwrap_or("group");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0004UndefinedSymbol,
                    Some(*use_span),
                    format!("`{lbl}` in `USE BEFORE REPORTING` is not a report group"),
                ));
            }
        }
    }
}

/// Indexes named typed report groups (`01` or typed `02` under untyped `01`) in `cat`.
///
/// # Arguments
///
/// * `groups` - Report group entries under one `RD`.
/// * `rid` - Assigned [`ReportId`].
/// * `orig_rd` - Original `RD` report name text.
/// * `rd_global` - `IS GLOBAL` visibility of the `RD`.
/// * `has_detail` - Output flag set if any `TYPE DETAIL` group is encountered.
/// * `cat` - Mutable [`UnitReportCatalog`] receiving group mappings.
/// * `interner` - Shared [`SymbolInterner`].
pub(super) fn collect_typed_groups_into_catalog(
    groups: &[ReportGroupEntry],
    rid: ReportId,
    orig_rd: &str,
    rd_global: GlobalVisibility,
    has_detail: &mut bool,
    cat: &mut UnitReportCatalog,
    interner: &SymbolInterner,
) {
    let mut enclosing_01_typed = false;
    for g in groups {
        let lvl = g.level.as_u8();
        if lvl == 1 {
            enclosing_01_typed = g.group_type.is_some();
        }
        if let Some(gt) = g.group_type
            && (lvl == 1 || !enclosing_01_typed)
        {
            if gt == ReportGroupType::Detail {
                *has_detail = true;
            }
            if let DataEntryName::Named(sym) = g.name {
                let up = String::from(interner.resolve_canonical(sym).unwrap_or(""));
                let entry = (rid, String::from(orig_rd), up, gt);
                cat.group_by_sym.insert(sym, entry.clone());
                if rd_global == GlobalVisibility::Global {
                    cat.inherited_groups.insert(sym, entry);
                }
            }
        }
    }
}

/// Validates `FD` dialect clauses (`LABEL RECORDS`, `DATA RECORDS`, `RECORD` on `LINE SEQUENTIAL`, missing `01`) in Report Writer units (`syn_reportwriter/0006`).
///
/// # Arguments
///
/// * `data` - Unit `DATA DIVISION`.
/// * `catalog` - Pre-built [`UnitReportCatalog`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn validate_report_unit_fd_clauses(
    data: &DataDivision,
    catalog: &UnitReportCatalog,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let base = ctx.dialect.base_dialect;
    if !matches!(base, Dialect::MicroFocus | Dialect::Cobol2002) {
        return;
    }
    for fd in &data.file_section {
        if let Some(sp) = fd.label_records_span
            && base == Dialect::Cobol2002
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0003Syntax,
                Some(sp),
                String::from("`LABEL RECORDS` is deleted in COBOL 2002"),
            ));
        }
        if let Some(sp) = fd.record_clause_span
            && base == Dialect::MicroFocus
            && ctx.files.iter().any(|fc| {
                fc.name == fd.file_name
                    && fc.organization == coblang_hir::HirFileOrganization::LineSequential
            })
        {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Redefinition,
                Some(sp),
                String::from("`RECORD` clause ignored for `LINE SEQUENTIAL`"),
            ));
        }
        if base == Dialect::Cobol2002
            && fd.records.is_empty()
            && !fd.reports.iter().any(|r| catalog.rd_by_sym.contains_key(r))
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(fd.after_fd_span),
                String::from("`RECORD` description missing or invalid"),
            ));
        }
    }
}

/// Lowers one [`RdEntry`] into a [`HirReportPlan`], checking all ISO / `GnuCOBOL` semantic rules.
///
/// # Arguments
///
/// * `rd_idx` - Zero-based index of `rd` in `data.report_section`.
/// * `rd` - `RD` entry to lower.
/// * `data` - Unit `DATA DIVISION`.
/// * `catalog` - Pre-built [`UnitReportCatalog`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn lower_single_rd_plan(
    rd_idx: usize,
    rd: &RdEntry,
    data: &DataDivision,
    catalog: &UnitReportCatalog,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirReportPlan {
    let rid = ReportId::new(u32::try_from(rd_idx).unwrap_or(0));
    let report_name = String::from(
        ctx.interner
            .resolve_original(rd.report_name)
            .unwrap_or("report"),
    );

    validate_rd_page_limits(rd, ctx.sink);

    let (fc_id, file_name, assign_target, assign_is_external, assign_place) =
        resolve_rd_file_binding(rd, data, ctx);

    let code_spec = lower_rd_code_clause(rd.code_clause.as_ref(), ctx);
    let col_limit = lower_rd_col_limit(rd.col_limit.as_ref(), ctx);
    let page_limits = HirReportPageLimits {
        line_limit: rd.page_limit,
        col_limit,
        heading: rd.heading,
        first_detail: rd.first_detail,
        last_detail: rd.last_detail,
        footing: rd.footing,
    };

    let (controls, ctrl_lookup) = lower_rd_controls(rd, ctx);

    let (page_counter_id, line_counter_id, print_switch_id) = ctx
        .layout
        .rd_special_regs
        .get(rd_idx)
        .copied()
        .unwrap_or((DataItemId::new(0), DataItemId::new(0), DataItemId::new(0)));

    let mut sum_counters = Vec::new();
    let mut sum_name_to_idx: BTreeMap<SymbolId, u32> = BTreeMap::new();
    let groups = lower_rd_groups(
        rd_idx,
        rd,
        &controls,
        &ctrl_lookup,
        &mut sum_counters,
        &mut sum_name_to_idx,
        ctx,
    );

    let hooks = catalog
        .hooks_by_report
        .get(&rid)
        .map_or_else(Vec::new, |list| {
            list.iter().map(|(h, _)| h.clone()).collect()
        });

    HirReportPlan {
        report_id: rid,
        report_name,
        file_connector: fc_id,
        file_name,
        assign_target,
        assign_is_external,
        assign_place,
        has_line_advancing: true,
        code_spec,
        page_limits,
        controls,
        sum_counters,
        groups,
        hooks,
        page_counter_item: page_counter_id,
        line_counter_item: line_counter_id,
        print_switch_item: print_switch_id,
    }
}

/// Validates `PAGE LIMIT`, `HEADING`, `FIRST DETAIL`, `LAST DETAIL`, and `FOOTING` ordering & bounds.
///
/// # Arguments
///
/// * `rd` - `RD` entry whose page limits are validated.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_rd_page_limits(rd: &RdEntry, sink: &mut DiagnosticSink) {
    let Some(limit) = rd.page_limit else {
        return;
    };
    if let Some(h) = rd.heading
        && (h == 0 || h > limit)
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            rd.heading_span.or(Some(rd.span)),
            format!("`HEADING {h}` exceeds `PAGE LIMIT {limit}`"),
        ));
    }
    if let Some(fd) = rd.first_detail {
        let bad_hi = fd == 0 || fd > limit;
        let bad_lo = rd.heading.is_some_and(|h| h <= limit && fd < h);
        if bad_hi || bad_lo {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                rd.first_detail_span.or(Some(rd.span)),
                format!("`FIRST DETAIL {fd}` conflicts with `HEADING` / `PAGE LIMIT {limit}`"),
            ));
        }
    }
    if let Some(ld) = rd.last_detail {
        let bad_hi = ld == 0 || ld > limit;
        let bad_first = rd.first_detail.is_some_and(|fd| fd <= limit && ld < fd);
        let bad_head = rd.heading.is_some_and(|h| h <= limit && ld < h);
        if bad_hi || bad_first || bad_head {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                rd.last_detail_span.or(Some(rd.span)),
                format!("`LAST DETAIL {ld}` conflicts with preceding page region bounds"),
            ));
        }
    }
    if let Some(ft) = rd.footing {
        let bad_hi = ft == 0 || ft > limit;
        let bad_last = rd.last_detail.is_some_and(|ld| ld <= limit && ft < ld);
        let bad_first = rd.first_detail.is_some_and(|fd| fd <= limit && ft < fd);
        let bad_head = rd.heading.is_some_and(|h| h <= limit && ft < h);
        if bad_hi || bad_last || bad_first || bad_head {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                rd.footing_span.or(Some(rd.span)),
                format!("`FOOTING {ft}` conflicts with preceding page region bounds"),
            ));
        }
    }
}

/// Resolves the `FD` file connector bound to `rd`.
///
/// # Arguments
///
/// * `rd` - `RD` entry to bind.
/// * `data` - Unit `DATA DIVISION`.
/// * `ctx` - Immutable [`UnitLowerCtx`].
pub(super) fn resolve_rd_file_binding(
    rd: &RdEntry,
    data: &DataDivision,
    ctx: &UnitLowerCtx<'_>,
) -> (FileConnectorId, String, String, bool, Option<HirPlace>) {
    let fd_sym = data
        .file_section
        .iter()
        .find(|fd| fd.reports.contains(&rd.report_name))
        .map(|fd| fd.file_name);
    if let Some(f_sym) = fd_sym {
        let f_orig = String::from(ctx.interner.resolve_original(f_sym).unwrap_or("REPORT"));
        if let Some(fc) = ctx.files.iter().find(|c| c.name == f_sym) {
            let (target, is_ext, pl) = match &fc.assign {
                coblang_hir::HirAssignSpec::Literal(s) => (s.clone(), false, None),
                coblang_hir::HirAssignSpec::ExternalEnv(s)
                | coblang_hir::HirAssignSpec::EnvOrLiteral(s) => (s.clone(), true, None),
                coblang_hir::HirAssignSpec::DynamicItem(item_id) => {
                    let pl = ctx
                        .layout
                        .items
                        .get(item_id.as_u32() as usize)
                        .map(|it| simple_place_for_item(it, rd.span));
                    (String::new(), false, pl)
                }
                coblang_hir::HirAssignSpec::DisplayDevice
                | coblang_hir::HirAssignSpec::KeyboardDevice => (String::new(), false, None),
            };
            return (fc.id, f_orig, target, is_ext, pl);
        }
        return (FileConnectorId::new(0), f_orig, String::new(), true, None);
    }
    (
        FileConnectorId::new(0),
        String::from("REPORT"),
        String::new(),
        true,
        None,
    )
}
