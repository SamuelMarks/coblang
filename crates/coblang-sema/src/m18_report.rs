//! Semantic validation, storage synthesis, and HIR lowering for Milestone M18
//! (`REPORT SECTION` `RD`, `INITIATE`, `GENERATE`, `TERMINATE`, `SUPPRESS`, and `USE BEFORE REPORTING`).

#![deny(clippy::indexing_slicing)]

use std::collections::{BTreeMap, BTreeSet};

use coblang_common::{
    ByteOffset, DataItemId, Dialect, DigitCount, FileConnectorId, LevelNumber, ProcedureId,
    ReportId, Result, ScaleFactor, ScopeId, SourceSpan, SymbolId,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, InternalCharsetMode, SymbolInterner,
    WarningGroup, WarningPolicy,
};
use coblang_hir::{
    BinaryEndianness, DataCategory, HirCondition, HirDataItem, HirExpr, HirGroupIndicateMode,
    HirM18Stmt, HirPlace, HirReportCodeSpec, HirReportColAlign, HirReportColSpec,
    HirReportControlSpec, HirReportElemPlan, HirReportFormatterKind, HirReportGroupPlan,
    HirReportGroupRole, HirReportHookPlan, HirReportLineSpec, HirReportNextGroupSpec,
    HirReportNodePlan, HirReportOccursSpec, HirReportPageLimits, HirReportPlan,
    HirReportPresentKind, HirReportSourceKind, HirReportSubGroupPlan, HirReportSumSpec, HirStmt,
    HirStorageSection, HirType, JustifiedSpec, Signedness, TruncationPolicy,
};
use coblang_syntax::ast::{
    BlankWhenZeroMode, DataClauseCounts, DataDivision, DataEntry, DataEntryName, Expr,
    FigurativeValue, GlobalVisibility, JustificationMode, OccursClause, OccursUpperBound,
    ProcedureDivision, RdCodeClauseAst, RdColLimitAst, RdEntry, ReportAfterNewAtomAst,
    ReportColAlignAst, ReportColCoordAst, ReportControlAst, ReportGroupEntry, ReportGroupType,
    ReportLineClauseAst, ReportNextGroupAst, ReportPresentGateAst, ReportPresentPolarity,
    StorageLinkageFlags, SyncAlignment, UsageKind, UseClause, ValueAtom,
};

use crate::layout::{SectionLayoutCtx, SolvedDataLayout, solve_entry_slice_with_ids};
use crate::lower_hir::{
    UnitLowerCtx, lower_condition, lower_expr_with_cat, resolve_place, simple_place_for_item,
};
use crate::m13_exceptions::DeclarativeRegion;
use crate::picture::{ElementaryClauses, PictureContext, compile_elementary_type};
use crate::symbols::{ResolvedSymbol, SymbolCandidate, SymbolTable};

/// Pre-indexed report & group lookup table for a compilation unit.
#[derive(Debug, Clone, Default)]
pub struct UnitReportCatalog {
    /// Maps `RD` symbol -> `(ReportId, original_name, has_detail_group)`.
    pub rd_by_sym: BTreeMap<SymbolId, (ReportId, String, bool)>,
    /// Maps report group symbol -> `(ReportId, original_rd_name, uppercase_group_name, ReportGroupType)`.
    pub group_by_sym: BTreeMap<SymbolId, (ReportId, String, String, ReportGroupType)>,
    /// Inherited `IS GLOBAL` `RD` entries from enclosing programs.
    pub inherited_rds: BTreeMap<SymbolId, (ReportId, String, bool)>,
    /// Inherited `IS GLOBAL` report groups from enclosing programs.
    pub inherited_groups: BTreeMap<SymbolId, (ReportId, String, String, ReportGroupType)>,
    /// Validated `USE [GLOBAL] BEFORE REPORTING` hooks per `ReportId`.
    pub hooks_by_report: BTreeMap<ReportId, Vec<(HirReportHookPlan, GlobalVisibility)>>,
    /// File connector symbols associated with an `FD ... REPORT IS` clause.
    pub report_file_syms: BTreeSet<SymbolId>,
    /// Undefined report symbols already diagnosed once (`syn_reportwriter/0001`).
    pub seen_undef_reports: std::cell::RefCell<BTreeSet<SymbolId>>,
}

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

/// Infallible internal implementation of [`solve_report_section_storage`].
///
/// # Arguments
///
/// * `report_section` - Slice of parsed `RD` entries.
/// * `scope` - Owning unit [`ScopeId`].
/// * `pic_ctx` - Active [`PictureContext`].
/// * `out` - Mutable [`SolvedDataLayout`] accumulator.
/// * `env` - Shared layout environment (`dialect`, `symtab`, `interner`, `sink`).
pub(crate) fn solve_report_section_storage_infallible(
    report_section: &[RdEntry],
    scope: ScopeId,
    pic_ctx: PictureContext,
    out: &mut SolvedDataLayout,
    env: crate::layout::DataLayoutEnv<'_>,
) {
    let crate::layout::DataLayoutEnv {
        dialect,
        symtab,
        interner,
        sink,
    } = env;
    if report_section.is_empty() {
        return;
    }

    let page_counter_sym = interner.intern("PAGE-COUNTER").unwrap_or(SymbolId::new(0));
    let line_counter_sym = interner.intern("LINE-COUNTER").unwrap_or(SymbolId::new(0));
    let print_switch_sym = interner.intern("PRINT-SWITCH").unwrap_or(SymbolId::new(0));
    let _ignored = symtab.scope_mut(scope).map(|sc| {
        let _ignored = sc.by_name.remove(&page_counter_sym);
        let _ignored = sc.by_name.remove(&line_counter_sym);
        let _ignored = sc.by_name.remove(&print_switch_sym);
    });

    let s9_9 = HirType::BinaryInt {
        byte_width: 4,
        digits: DigitCount::try_new(9).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };

    for (rd_idx, rd) in report_section.iter().enumerate() {
        let page_counter_id =
            alloc_rd_special_reg(scope, page_counter_sym, rd, s9_9.clone(), out, symtab);
        let line_counter_id =
            alloc_rd_special_reg(scope, line_counter_sym, rd, s9_9.clone(), out, symtab);
        let print_switch_id =
            alloc_rd_special_reg(scope, print_switch_sym, rd, s9_9.clone(), out, symtab);
        out.rd_special_regs
            .push((page_counter_id, line_counter_id, print_switch_id));
        alloc_rd_varying_vars(rd, scope, &s9_9, out, symtab);

        let synth_entries = synthesize_rd_data_entries(&rd.groups, pic_ctx, dialect, interner);
        let mut dummy_sink = DiagnosticSink::new(WarningPolicy::default(), 0);
        let mut ctx = SectionLayoutCtx {
            scope,
            section: HirStorageSection::WorkingStorage,
            file_qual: Some(rd.report_name),
            inherited_global: rd.global,
            pic_ctx,
            dialect,
            symtab,
            interner,
            sink: &mut dummy_sink,
        };
        let ids = solve_entry_slice_with_ids(&synth_entries, out, &mut ctx);
        for (g_idx, opt_id) in ids.into_iter().enumerate() {
            let _ignored = opt_id.map(|id| out.report_entry_items.insert((rd_idx, g_idx), id));
        }
        _ = &sink;
    }
}

/// Extracts the effective `(varying_sym, from_val, by_val, span)` tuple for a report `OCCURS` clause,
/// falling back to `occ.base.indexed_by` when the shared `OCCURS` parser captured `VARYING <id>`.
///
/// # Arguments
///
/// * `occ` - Report `OCCURS` AST clause.
fn effective_rd_varying(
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
fn alloc_rd_varying_vars(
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
fn alloc_rd_special_reg(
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
fn synthesize_rd_data_entries(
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
fn estimate_value_len(values: &[(ValueAtom, SourceSpan)], interner: &SymbolInterner) -> u32 {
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
fn validate_fd_report_refs_and_hooks(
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
fn collect_typed_groups_into_catalog(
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

/// Validates and lowers all `RD` entries in `data.report_section` into [`HirReportPlan`]s.
///
/// # Arguments
///
/// * `data` - Unit `DATA DIVISION`.
/// * `catalog` - Pre-built [`UnitReportCatalog`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(crate) fn lower_unit_report_plans(
    data: &DataDivision,
    catalog: &UnitReportCatalog,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<HirReportPlan> {
    if !data.report_section.is_empty() {
        validate_report_unit_fd_clauses(data, catalog, ctx);
    }
    let mut plans = Vec::with_capacity(data.report_section.len());
    for (rd_idx, rd) in data.report_section.iter().enumerate() {
        plans.push(lower_single_rd_plan(rd_idx, rd, data, catalog, ctx));
    }
    plans
}

/// Validates `FD` dialect clauses (`LABEL RECORDS`, `DATA RECORDS`, `RECORD` on `LINE SEQUENTIAL`, missing `01`) in Report Writer units (`syn_reportwriter/0006`).
///
/// # Arguments
///
/// * `data` - Unit `DATA DIVISION`.
/// * `catalog` - Pre-built [`UnitReportCatalog`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn validate_report_unit_fd_clauses(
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
fn lower_single_rd_plan(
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
fn validate_rd_page_limits(rd: &RdEntry, sink: &mut DiagnosticSink) {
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
fn resolve_rd_file_binding(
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

/// Lowers `RD ... CODE IS ...`.
///
/// # Arguments
///
/// * `code` - Optional parsed `CODE IS` clause on the `RD`.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn lower_rd_code_clause(
    code: Option<&RdCodeClauseAst>,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirReportCodeSpec {
    match code {
        None => HirReportCodeSpec::None,
        Some(RdCodeClauseAst::Literal(sym, _)) => {
            let raw = ctx.interner.resolve_original(*sym).unwrap_or("");
            HirReportCodeSpec::Literal(encode_text_bytes(raw, ctx.dialect))
        }
        Some(RdCodeClauseAst::DataName(path, sp)) => {
            let dref = path_to_dataref(path, *sp);
            resolve_place(&dref, ctx).map_or(HirReportCodeSpec::None, HirReportCodeSpec::Place)
        }
    }
}

/// Lowers `PAGE LIMIT ... c COLUMNS` / `LINE LIMIT c`.
///
/// # Arguments
///
/// * `col_lim` - Optional parsed column/line width limit AST clause.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn lower_rd_col_limit(
    col_lim: Option<&RdColLimitAst>,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirExpr> {
    match col_lim {
        None => None,
        Some(RdColLimitAst::Literal(n, sp)) => {
            let sym = ctx
                .interner
                .intern(&n.to_string())
                .unwrap_or(SymbolId::new(0));
            Some(HirExpr::Const {
                value: coblang_hir::HirConstValue::Decimal {
                    text: sym,
                    scale: ScaleFactor::ZERO,
                    sign: coblang_hir::HirDecimalSign::UnsignedOrEmbedded,
                },
                span: *sp,
            })
        }
        Some(RdColLimitAst::DataName(path, sp)) => {
            let dref = path_to_dataref(path, *sp);
            resolve_place(&dref, ctx).map(HirExpr::Place)
        }
    }
}

/// Validates and lowers `RD ... CONTROLS ARE ...`.
///
/// # Arguments
///
/// * `rd` - `RD` entry whose control hierarchy is lowered.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn lower_rd_controls(
    rd: &RdEntry,
    ctx: &mut UnitLowerCtx<'_>,
) -> (Vec<HirReportControlSpec>, BTreeMap<DataItemId, u16>) {
    let mut out = Vec::new();
    let mut lookup = BTreeMap::new();

    let has_implicit_final_ref = rd.groups.iter().any(|g| {
        matches!(g.type_control, Some(ReportControlAst::Final(_)))
            || g.sums
                .iter()
                .any(|s| matches!(s.reset_on, Some(ReportControlAst::Final(_))))
    });
    let explicit_final_first = matches!(rd.control_items.first(), Some(ReportControlAst::Final(_)));
    if !explicit_final_first && has_implicit_final_ref {
        out.push(HirReportControlSpec::Final);
    }

    for (idx, item) in rd.control_items.iter().enumerate() {
        match item {
            ReportControlAst::Final(sp) => {
                if idx > 0 {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(*sp),
                        String::from(
                            "`FINAL` may only appear once as the first control in `CONTROLS`",
                        ),
                    ));
                } else {
                    out.push(HirReportControlSpec::Final);
                }
            }
            ReportControlAst::Field(path, sp) => {
                let dref = path_to_dataref(path, *sp);
                if let Some(pl) = resolve_place(&dref, ctx) {
                    let c_idx = u16::try_from(out.len()).unwrap_or(0);
                    let nm = path
                        .first()
                        .and_then(|s| ctx.interner.resolve_canonical(*s).ok())
                        .unwrap_or("CTRL")
                        .to_owned();
                    lookup.insert(pl.item, c_idx);
                    out.push(HirReportControlSpec::Field {
                        name: nm,
                        place: pl,
                    });
                }
            }
        }
    }

    // GnuCOBOL permits `PRESENT AFTER NEW <field>` even when `<field>` is omitted from `CONTROLS` (`syn_reportwriter/0010`).
    for g in &rd.groups {
        if let Some(ReportPresentGateAst::AfterNew { triggers, .. }) = &g.present_gate {
            for trig in triggers {
                if let ReportAfterNewAtomAst::Control(path, sp) = trig {
                    let dref = path_to_dataref(path, *sp);
                    if let Some(pl) = resolve_place(&dref, ctx)
                        && !lookup.contains_key(&pl.item)
                    {
                        let c_idx = u16::try_from(out.len()).unwrap_or(0);
                        let nm = path
                            .first()
                            .and_then(|s| ctx.interner.resolve_canonical(*s).ok())
                            .unwrap_or("CTRL")
                            .to_owned();
                        lookup.insert(pl.item, c_idx);
                        out.push(HirReportControlSpec::Field {
                            name: nm,
                            place: pl,
                        });
                    }
                }
            }
        }
    }
    (out, lookup)
}

/// Validates and lowers all typed report groups under `rd`.
///
/// # Arguments
///
/// * `rd_idx` - Zero-based index of `rd` in `REPORT SECTION`.
/// * `rd` - `RD` entry whose report groups are lowered.
/// * `controls` - Ordered [`HirReportControlSpec`] table for `rd`.
/// * `ctrl_lookup` - Map from control `DataItemId` to zero-based index in `controls`.
/// * `sum_counters` - Output accumulator of [`HirReportSumSpec`] counters.
/// * `sum_name_to_idx` - Map from named `SUM` item [`SymbolId`] to counter index.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn lower_rd_groups(
    rd_idx: usize,
    rd: &RdEntry,
    controls: &[HirReportControlSpec],
    ctrl_lookup: &BTreeMap<DataItemId, u16>,
    sum_counters: &mut Vec<HirReportSumSpec>,
    sum_name_to_idx: &mut BTreeMap<SymbolId, u32>,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<HirReportGroupPlan> {
    let mut plans = Vec::new();
    let entries = &rd.groups;
    let mut i = 0;

    let mut group_env = ReportGroupLowerEnv {
        rd_idx,
        owner_ctrl_idx: 0,
        controls,
        ctrl_lookup,
        sum_counters,
        sum_name_to_idx,
    };

    while let Some(top) = entries.get(i) {
        let top_lvl = entry_level_u8(top);
        let end = find_subtree_end(entries, i, top_lvl);

        if let Some(gt) = top.group_type {
            for sub in entries.get(i + 1..end).unwrap_or(&[]) {
                if sub.group_type.is_some() {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        sub.group_type_span.or(Some(sub.span)),
                        String::from("secondary `TYPE` clause is not permitted inside a typed `01` report group"),
                    ));
                }
            }
            plans.push(lower_typed_group_subtree(
                rd,
                top,
                (i, end),
                gt,
                &mut group_env,
                ctx,
            ));
        } else {
            // Untyped `01` container (COBOL 2002 super-group, e.g. `01 HEADING-LINE` -> `02 TYPE PH ...`).
            let sub_entries = entries.get(..end).unwrap_or(entries);
            let mut j = i + 1;
            let mut found_typed_sub = false;
            while let Some(sub) = sub_entries.get(j) {
                let sub_lvl = entry_level_u8(sub);
                let sub_end = find_subtree_end(entries, j, sub_lvl);
                if let Some(gt) = sub.group_type {
                    found_typed_sub = true;
                    plans.push(lower_typed_group_subtree(
                        rd,
                        sub,
                        (j, sub_end),
                        gt,
                        &mut group_env,
                        ctx,
                    ));
                }
                j = sub_end;
            }
            if !found_typed_sub {
                // Validate untyped `01` standalone items (`RW301M` / `syn_reportwriter/0006`).
                let _ignored = lower_typed_group_subtree(
                    rd,
                    top,
                    (i, end),
                    ReportGroupType::Detail,
                    &mut group_env,
                    ctx,
                );
            }
        }
        i = end;
    }

    plans
}

/// Shared `RD` hierarchy and `SUM` counter accumulators threaded across report group lowering.
struct ReportGroupLowerEnv<'a> {
    /// Zero-based index of the owning `RD` in `REPORT SECTION`.
    rd_idx: usize,
    /// Zero-based index of the active owning control in `controls`.
    owner_ctrl_idx: u16,
    /// Ordered [`HirReportControlSpec`] table for the owning `RD`.
    controls: &'a [HirReportControlSpec],
    /// Map from control [`DataItemId`] to zero-based index in `controls`.
    ctrl_lookup: &'a BTreeMap<DataItemId, u16>,
    /// Output accumulator of [`HirReportSumSpec`] counters.
    sum_counters: &'a mut Vec<HirReportSumSpec>,
    /// Map from named `SUM` item [`SymbolId`] to counter index.
    sum_name_to_idx: &'a mut BTreeMap<SymbolId, u32>,
}

/// Validates and lowers a single typed report group subtree `entries[bounds.0..bounds.1]`.
///
/// # Arguments
///
/// * `rd` - Owning `RD` AST entry.
/// * `root` - Root [`ReportGroupEntry`] of the subtree.
/// * `bounds` - `(root_idx, end_idx)` range in `rd.groups`.
/// * `gt` - Declared [`ReportGroupType`] of the subtree.
/// * `env` - Shared `RD` control and `SUM` counter state.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn lower_typed_group_subtree(
    rd: &RdEntry,
    root: &ReportGroupEntry,
    bounds: (usize, usize),
    gt: ReportGroupType,
    env: &mut ReportGroupLowerEnv<'_>,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirReportGroupPlan {
    let (root_idx, end_idx) = bounds;
    let entries = &rd.groups;
    let role = resolve_group_role(gt, root, env.controls, env.ctrl_lookup, ctx);

    let mut line_tracker = GroupLineTracker {
        page_limit: rd.page_limit,
        role,
        seen_relative: false,
        last_group_abs: None,
        last_elem_abs: None,
        has_writable_elem: false,
    };

    let root_has_children = root_idx + 1 < end_idx;
    let root_line = validate_and_lower_entry_lines(
        root,
        !root_has_children,
        &mut line_tracker,
        ctx.dialect,
        ctx.sink,
    );
    let next_group = root.next_group.map(|ng| match ng {
        ReportNextGroupAst::Absolute { line, .. } => HirReportNextGroupSpec::Absolute(line),
        ReportNextGroupAst::Relative { offset, .. } => HirReportNextGroupSpec::Relative(offset),
        ReportNextGroupAst::NextPage { .. } => HirReportNextGroupSpec::NextPage,
    });
    let present_when = lower_present_gate(
        root.present_gate.as_ref(),
        env.controls,
        env.ctrl_lookup,
        ctx,
    );

    env.owner_ctrl_idx = match role {
        HirReportGroupRole::ControlFooting(ci) | HirReportGroupRole::ControlHeading(ci) => ci,
        _ => u16::try_from(env.controls.len().saturating_sub(1)).unwrap_or(0),
    };

    let mut first_on_line = root_line.is_some();
    let children = if root_has_children {
        lower_group_children(
            entries,
            root_idx + 1,
            end_idx,
            &mut line_tracker,
            &mut first_on_line,
            env,
            ctx,
        )
    } else if is_printable_leaf(root) {
        let elem = lower_elem_entry(
            root_idx,
            root,
            None,
            &mut line_tracker,
            &mut first_on_line,
            env,
            ctx,
        );
        vec![HirReportNodePlan::Elementary(elem)]
    } else {
        Vec::new()
    };

    let name = match root.name {
        DataEntryName::Named(sym) => Some(String::from(
            ctx.interner.resolve_canonical(sym).unwrap_or(""),
        )),
        DataEntryName::Filler => None,
    };

    let backing_root_item = if line_tracker.has_writable_elem {
        find_enclosing_01_item(env.rd_idx, entries, root_idx, ctx.layout)
    } else {
        None
    };

    HirReportGroupPlan {
        name,
        role,
        line: root_line,
        next_group,
        present_when,
        backing_root_item,
        children,
    }
}

/// Finds the synthesized `01` `(DataItemId, total_byte_size)` enclosing `entry_idx`.
///
/// # Arguments
///
/// * `rd_idx` - Zero-based index of the owning `RD`.
/// * `entries` - Flat slice of [`ReportGroupEntry`] nodes in the `RD`.
/// * `entry_idx` - Target entry index within `entries`.
/// * `layout` - Solved data layout containing synthesized report items.
fn find_enclosing_01_item(
    rd_idx: usize,
    entries: &[ReportGroupEntry],
    entry_idx: usize,
    layout: &SolvedDataLayout,
) -> Option<(DataItemId, u32)> {
    entries
        .get(..=entry_idx)
        .unwrap_or(&[])
        .iter()
        .rposition(|e| entry_level_u8(e) == 1)
        .and_then(|k| layout.report_entry_items.get(&(rd_idx, k)).copied())
        .and_then(|id| {
            layout
                .items
                .get(id.as_u32() as usize)
                .map(|it| (id, it.total_byte_size))
        })
}

/// Line-order & `PAGE LIMIT` state tracked within one report group.
struct GroupLineTracker {
    /// Optional `RD` `PAGE LIMIT`.
    page_limit: Option<u32>,
    /// Active group role.
    role: HirReportGroupRole,
    /// `true` once any relative `LINE PLUS n` clause has appeared in this group.
    seen_relative: bool,
    /// Previous group-level absolute `LINE n`.
    last_group_abs: Option<u32>,
    /// Previous elementary-level absolute `LINE n`.
    last_elem_abs: Option<u32>,
    /// Set to `true` if any elementary item reads/clears its own report-section storage.
    has_writable_elem: bool,
}

/// Validates an absolute `LINE n` clause and updates `tracker` when valid.
///
/// # Arguments
///
/// * `line` - Absolute 1-based line coordinate.
/// * `span` - Clause source span.
/// * `is_elementary` - Whether the owning entry is an elementary report item.
/// * `tracker` - Mutable [`GroupLineTracker`] state.
/// * `dialect` - Active dialect configuration.
/// * `sink` - Diagnostic sink receiving layout errors or warnings.
fn validate_absolute_line_clause(
    line: u32,
    span: SourceSpan,
    is_elementary: bool,
    tracker: &mut GroupLineTracker,
    dialect: &DialectConfig,
    sink: &mut DiagnosticSink,
) -> Option<HirReportLineSpec> {
    if line == 0 {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            String::from("`LINE` integer must be > 0"),
        ));
        None
    } else if tracker.page_limit.is_none()
        && !matches!(dialect.base_dialect, Dialect::Gnu | Dialect::MicroFocus)
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("`LINE {line}` requires `PAGE LIMIT` in `RD`"),
        ));
        None
    } else if let Some(lim) = tracker.page_limit
        && line > lim
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("`LINE {line}` exceeds `PAGE LIMIT {lim}`"),
        ));
        None
    } else if tracker.seen_relative {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            String::from("absolute `LINE` clause cannot follow relative `LINE PLUS` in same group"),
        ));
        None
    } else if is_elementary && tracker.last_elem_abs == Some(line) {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Redefinition,
            Some(span),
            format!("duplicate `LINE {line}` ignored"),
        ));
        None
    } else if tracker.last_group_abs.is_some_and(|prev| line <= prev) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("non-ascending `LINE {line}` in report group"),
        ));
        None
    } else {
        tracker.last_group_abs = Some(line);
        tracker.last_elem_abs = Some(line);
        Some(HirReportLineSpec::Absolute(line))
    }
}

/// Validates `entry.line_clauses` against ISO / `GnuCOBOL` line ordering rules.
///
/// # Arguments
///
/// * `entry` - Report group entry whose `LINE` clauses are checked.
/// * `is_elementary` - Whether `entry` has no subordinate children.
/// * `tracker` - Mutable [`GroupLineTracker`] state.
/// * `dialect` - Active dialect configuration.
/// * `sink` - Diagnostic sink receiving layout diagnostics.
fn validate_and_lower_entry_lines(
    entry: &ReportGroupEntry,
    is_elementary: bool,
    tracker: &mut GroupLineTracker,
    dialect: &DialectConfig,
    sink: &mut DiagnosticSink,
) -> Option<HirReportLineSpec> {
    let mut resolved = None;
    for lc in &entry.line_clauses {
        match *lc {
            ReportLineClauseAst::Absolute { line, span } => {
                if let Some(spec) =
                    validate_absolute_line_clause(line, span, is_elementary, tracker, dialect, sink)
                {
                    resolved = Some(spec);
                }
            }
            ReportLineClauseAst::Relative { offset, span } => {
                if offset == 0 {
                    if dialect.base_dialect == Dialect::MicroFocus {
                        sink.emit(Diagnostic::error(
                            DiagnosticCode::E0007InvalidLayout,
                            Some(span),
                            String::from("`LINE PLUS 0` is invalid; must be > 0"),
                        ));
                    } else {
                        sink.emit(Diagnostic::warning(
                            DiagnosticCode::W0006GeneralWarning,
                            WarningGroup::Redefinition,
                            Some(span),
                            String::from("`LINE PLUS 0` is not implemented"),
                        ));
                    }
                }
                tracker.seen_relative = true;
                tracker.last_elem_abs = None;
                resolved = Some(HirReportLineSpec::Relative(offset));
            }
            ReportLineClauseAst::OnNextPage { line, span } => {
                if tracker.page_limit.is_none() {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(span),
                        String::from("`NEXT PAGE` requires `PAGE LIMIT` in `RD`"),
                    ));
                } else if matches!(
                    tracker.role,
                    HirReportGroupRole::ReportHeading
                        | HirReportGroupRole::PageHeading
                        | HirReportGroupRole::PageFooting
                ) {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(span),
                        String::from(
                            "`ON NEXT PAGE` is not permitted on heading/page-footing groups",
                        ),
                    ));
                } else if tracker
                    .page_limit
                    .is_some_and(|lim| line == 0 || line > lim)
                {
                    let lim = tracker.page_limit.unwrap_or(0);
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(span),
                        format!("`LINE {line} NEXT PAGE` exceeds `PAGE LIMIT {lim}`"),
                    ));
                } else {
                    tracker.last_elem_abs = Some(line);
                    resolved = Some(HirReportLineSpec::OnNextPage(line));
                }
            }
        }
    }
    resolved
}

/// Aligns `OCCURS ... VARYING` variable bindings across nested report `OCCURS` levels.
///
/// # Arguments
///
/// * `outer_occ` - Mutable outer `OCCURS` specification on the subgroup.
/// * `children` - Mutable child nodes of the subgroup.
fn align_nested_occurs_varying(
    outer_occ: &mut Option<HirReportOccursSpec>,
    children: &mut [HirReportNodePlan],
) {
    let Some(outer) = outer_occ.as_mut() else {
        return;
    };
    if outer.varying_place.is_none() {
        return;
    }
    for child in children {
        let child_occ = match child {
            HirReportNodePlan::SubGroup(sg) => sg.occurs.as_mut(),
            HirReportNodePlan::Elementary(el) => el.occurs.as_mut(),
        };
        if let Some(inner) = child_occ
            && inner.varying_place.is_some()
        {
            std::mem::swap(&mut outer.varying_place, &mut inner.varying_place);
            break;
        }
    }
}

/// Reverses multi-dimensional subscript lists inside a `REPORT SECTION` `PRESENT WHEN` [`HirCondition`].
///
/// # Arguments
///
/// * `cond` - Mutable lowered [`HirCondition`].
fn reverse_present_when_subscripts_in_cond(cond: &mut HirCondition) {
    match cond {
        HirCondition::Not(inner) => reverse_present_when_subscripts_in_cond(inner),
        HirCondition::And(lhs, rhs) | HirCondition::Xor(lhs, rhs) | HirCondition::Or(lhs, rhs) => {
            reverse_present_when_subscripts_in_cond(lhs);
            reverse_present_when_subscripts_in_cond(rhs);
        }
        HirCondition::Compare { lhs, rhs, .. } => {
            reverse_present_when_subscripts_in_expr(lhs);
            reverse_present_when_subscripts_in_expr(rhs);
        }
        HirCondition::ClassCheck { expr, .. } => reverse_present_when_subscripts_in_expr(expr),
        HirCondition::BoolConst(_) | HirCondition::Omitted { .. } | HirCondition::Switch { .. } => {
        }
    }
}

/// Reverses multi-dimensional subscript expressions inside a `REPORT SECTION` `PRESENT WHEN` [`HirExpr`].
///
/// # Arguments
///
/// * `expr` - Mutable lowered [`HirExpr`].
fn reverse_present_when_subscripts_in_expr(expr: &mut HirExpr) {
    match expr {
        HirExpr::Place(pl) => {
            for (sub_e, _) in &mut pl.subscripts {
                reverse_present_when_subscripts_in_expr(sub_e);
            }
            if pl.subscripts.len() > 1 {
                let rev_exprs: Vec<HirExpr> =
                    pl.subscripts.iter().rev().map(|(e, _)| e.clone()).collect();
                for ((slot, _), new_e) in pl.subscripts.iter_mut().zip(rev_exprs) {
                    *slot = new_e;
                }
            }
        }
        HirExpr::Neg(inner) => reverse_present_when_subscripts_in_expr(inner),
        HirExpr::Binary { lhs, rhs, .. } => {
            reverse_present_when_subscripts_in_expr(lhs);
            reverse_present_when_subscripts_in_expr(rhs);
        }
        _ => {}
    }
}

/// Recursively lowers subordinate nodes `entries[start..end]` inside a report group.
///
/// # Arguments
///
/// * `entries` - Flat slice of [`ReportGroupEntry`] nodes in the `RD`.
/// * `start` - Inclusive starting index of subordinate entries.
/// * `end` - Exclusive ending index of subordinate entries.
/// * `line_tracker` - Mutable [`GroupLineTracker`] tracking vertical coordinates.
/// * `first_on_line` - Tracks whether the next printable item is the first on the current line.
/// * `env` - Shared `RD` control and `SUM` counter state.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn lower_group_children(
    entries: &[ReportGroupEntry],
    start: usize,
    end: usize,
    line_tracker: &mut GroupLineTracker,
    first_on_line: &mut bool,
    env: &mut ReportGroupLowerEnv<'_>,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<HirReportNodePlan> {
    let mut nodes = Vec::new();
    let bounded = entries.get(..end).unwrap_or(entries);
    let mut i = start;
    while let Some(entry) = bounded.get(i) {
        let lvl = entry_level_u8(entry);
        let sub_end = find_subtree_end(entries, i, lvl).min(end);
        let has_children = i + 1 < sub_end;
        let line = validate_and_lower_entry_lines(
            entry,
            !has_children,
            line_tracker,
            ctx.dialect,
            ctx.sink,
        );
        if line.is_some() {
            *first_on_line = true;
        }
        if has_children {
            let col_vec = lower_entry_columns(entry, first_on_line, false, ctx);
            let present_when = lower_present_gate(
                entry.present_gate.as_ref(),
                env.controls,
                env.ctrl_lookup,
                ctx,
            );
            let mut occurs = lower_report_occurs(env.rd_idx, i, entry, ctx);
            let mut sub_children = lower_group_children(
                entries,
                i + 1,
                sub_end,
                line_tracker,
                first_on_line,
                env,
                ctx,
            );
            align_nested_occurs_varying(&mut occurs, &mut sub_children);
            let name = match entry.name {
                DataEntryName::Named(s) => Some(String::from(
                    ctx.interner.resolve_canonical(s).unwrap_or(""),
                )),
                DataEntryName::Filler => None,
            };
            nodes.push(HirReportNodePlan::SubGroup(HirReportSubGroupPlan {
                name,
                line,
                column: col_vec.first().copied(),
                present_when,
                occurs,
                children: sub_children,
            }));
        } else {
            let elem = lower_elem_entry(i, entry, line, line_tracker, first_on_line, env, ctx);
            nodes.push(HirReportNodePlan::Elementary(elem));
        }
        i = sub_end;
    }
    nodes
}

/// Resolves non-`SUM` data sources (`SOURCE`, `VALUE`, or writable backing slot) for an elementary item.
///
/// # Arguments
///
/// * `entry` - Elementary [`ReportGroupEntry`] being lowered.
/// * `has_columns` - Whether `entry` resolved at least one `COLUMN` coordinate.
/// * `item_id_opt` - Optional synthesized [`DataItemId`] backing `entry`.
/// * `item_ty_opt` - Optional synthesized [`HirType`] of `entry`.
/// * `line_tracker` - Mutable [`GroupLineTracker`] marking writable items.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn lower_non_sum_elem_sources(
    entry: &ReportGroupEntry,
    has_columns: bool,
    item_id_opt: Option<DataItemId>,
    item_ty_opt: Option<&HirType>,
    line_tracker: &mut GroupLineTracker,
    ctx: &mut UnitLowerCtx<'_>,
) -> (Vec<HirReportSourceKind>, Option<HirPlace>) {
    let mut sources = Vec::new();
    let mut clear_place_after_present = None;
    if !entry.sources.is_empty() {
        if entry.picture.is_none() {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(entry.span),
                String::from("`PICTURE` clause required for `SOURCE` report item"),
            ));
        }
        for (src_expr, _) in &entry.sources {
            sources.push(lower_report_source_kind(src_expr, ctx));
        }
    } else if !entry.values.is_empty() {
        let target_w = item_ty_opt.map_or(1, |t| t.static_byte_size().max(1));
        for (atom, _) in &entry.values {
            sources.push(HirReportSourceKind::LiteralBytes(encode_value_atom_bytes(
                atom,
                target_w,
                ctx.dialect,
                ctx.interner,
            )));
        }
    } else {
        _ = has_columns;
        let _ignored = item_id_opt
            .and_then(|own_id| ctx.layout.items.get(own_id.as_u32() as usize))
            .map(|own_it| {
                // COBOL 2002 / GnuCOBOL writable report item (`MOVE 100 TO NUMS(1)`): reads own backing slot
                // as raw display bytes so post-`GENERATE` space-cleared slots render spaces instead of zeros.
                let mut own_pl = simple_place_for_item(own_it, entry.span);
                own_pl.effective_ty = HirType::Alphanumeric {
                    byte_len: own_it.ty.static_byte_size(),
                    justified: JustifiedSpec::Left,
                };
                line_tracker.has_writable_elem = true;
                clear_place_after_present = Some(own_pl.clone());
                sources.push(HirReportSourceKind::Place(own_pl));
            });
    }
    (sources, clear_place_after_present)
}

/// Validates and lowers one elementary `ReportGroupEntry` into [`HirReportElemPlan`].
///
/// # Arguments
///
/// * `entry_idx` - Zero-based index of `entry` in `rd.groups`.
/// * `entry` - Elementary [`ReportGroupEntry`] AST node.
/// * `line` - Optional lowered [`HirReportLineSpec`] on `entry`.
/// * `line_tracker` - Mutable [`GroupLineTracker`] state.
/// * `first_on_line` - Tracks whether `entry` is the first printable item on its line.
/// * `env` - Shared `RD` control and `SUM` counter state.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn lower_elem_entry(
    entry_idx: usize,
    entry: &ReportGroupEntry,
    line: Option<HirReportLineSpec>,
    line_tracker: &mut GroupLineTracker,
    first_on_line: &mut bool,
    env: &mut ReportGroupLowerEnv<'_>,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirReportElemPlan {
    let mut columns = lower_entry_columns(entry, first_on_line, true, ctx);
    if columns.is_empty()
        && entry.sums.is_empty()
        && ctx.dialect.base_dialect != Dialect::Cobol85
        && (line.is_some() || line_tracker.seen_relative || line_tracker.last_group_abs.is_some())
        && (!entry.sources.is_empty() || !entry.values.is_empty() || entry.picture.is_some())
    {
        columns.push(HirReportColSpec::Relative {
            offset: 1,
            align: HirReportColAlign::Left,
        });
        *first_on_line = false;
    }
    let item_id_opt = ctx
        .layout
        .report_entry_items
        .get(&(env.rd_idx, entry_idx))
        .copied();
    let item_ty_opt = item_id_opt
        .and_then(|id| ctx.layout.items.get(id.as_u32() as usize))
        .map(|it| it.ty.clone());

    validate_source_value_sum_exclusivity(entry, ctx.sink);

    let (sources, clear_place_after_present) = if entry.sums.is_empty() {
        lower_non_sum_elem_sources(
            entry,
            !columns.is_empty(),
            item_id_opt,
            item_ty_opt.as_ref(),
            line_tracker,
            ctx,
        )
    } else {
        let c_idx = lower_sum_clauses_for_elem(entry, item_id_opt, item_ty_opt.as_ref(), env, ctx);
        (vec![HirReportSourceKind::SumCounter(c_idx)], None)
    };

    let formatter = if clear_place_after_present.is_some() {
        let space_byte = match ctx.dialect.internal_charset {
            InternalCharsetMode::Ascii => b' ',
            InternalCharsetMode::Ebcdic => 0x40,
        };
        let w = item_ty_opt
            .as_ref()
            .map_or(1, |t| t.static_byte_size().max(1));
        HirReportFormatterKind::FixedAlpha {
            width: w,
            justified: JustifiedSpec::Left,
            space_byte,
        }
    } else {
        build_elem_formatter(
            entry,
            item_ty_opt.as_ref(),
            &sources,
            ctx.pic_ctx,
            ctx.dialect,
            ctx.interner,
        )
    };
    let group_indicate = if entry.group_indicate.is_some() {
        HirGroupIndicateMode::GroupIndicate
    } else {
        HirGroupIndicateMode::AlwaysDisplay
    };
    let present_when = lower_present_gate(
        entry.present_gate.as_ref(),
        env.controls,
        env.ctrl_lookup,
        ctx,
    );
    let occurs = lower_report_occurs(env.rd_idx, entry_idx, entry, ctx);
    let name = match entry.name {
        DataEntryName::Named(s) => Some(String::from(
            ctx.interner.resolve_canonical(s).unwrap_or(""),
        )),
        DataEntryName::Filler => None,
    };

    HirReportElemPlan {
        name,
        line,
        columns,
        sources,
        formatter,
        group_indicate,
        present_when,
        occurs,
        clear_place_after_present,
    }
}

/// Checks `SOURCE` / `VALUE` / `SUM` mutual exclusion on a single report entry (`syn_reportwriter/0006`).
///
/// # Arguments
///
/// * `entry` - Elementary [`ReportGroupEntry`] being validated.
/// * `sink` - Diagnostic sink receiving conflict errors.
fn validate_source_value_sum_exclusivity(entry: &ReportGroupEntry, sink: &mut DiagnosticSink) {
    if !entry.sources.is_empty() && !entry.sums.is_empty() {
        let sp = entry.sums.first().map_or(entry.span, |s| s.span);
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(sp),
            String::from("report entry cannot specify both `SOURCE` and `SUM`"),
        ));
    }
    if !entry.sources.is_empty() && !entry.values.is_empty() {
        let sp = entry.sources.first().map_or(entry.span, |(_, s)| *s);
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(sp),
            String::from("report entry cannot specify both `VALUE` and `SOURCE`"),
        ));
    }
    if !entry.values.is_empty() && !entry.sums.is_empty() {
        let sp = entry.sums.first().map_or(entry.span, |s| s.span);
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(sp),
            String::from("report entry cannot specify both `VALUE` and `SUM`"),
        ));
    }
}

/// Validates and lowers `SUM` clauses on an elementary report item (`syn_reportwriter/0004`).
///
/// # Arguments
///
/// * `entry` - Elementary [`ReportGroupEntry`] declaring `SUM` clauses.
/// * `item_id_opt` - Optional synthesized [`DataItemId`] backing the counter.
/// * `item_ty_opt` - Optional [`HirType`] of the counter item.
/// * `env` - Shared `RD` control and `SUM` counter state.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn lower_sum_clauses_for_elem(
    entry: &ReportGroupEntry,
    item_id_opt: Option<DataItemId>,
    item_ty_opt: Option<&HirType>,
    env: &mut ReportGroupLowerEnv<'_>,
    ctx: &mut UnitLowerCtx<'_>,
) -> u32 {
    let counter_is_numeric = item_ty_opt.is_some_and(|t| {
        matches!(
            t.category(),
            DataCategory::Numeric | DataCategory::NumericEdited
        )
    });
    if entry.picture.is_none() {
        let sp = entry.sums.first().map_or(entry.span, |s| s.span);
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(sp),
            String::from("`SUM` target item requires a `PICTURE` clause"),
        ));
    } else if !counter_is_numeric {
        let sp = entry.sums.first().map_or(entry.span, |s| s.span);
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Redefinition,
            Some(sp),
            String::from("non-numeric `PICTURE` clause for `SUM`"),
        ));
    }

    let mut addend_exprs = Vec::new();
    let mut rolling_counters = Vec::new();
    let mut upon_details = Vec::new();
    let mut reset_control_idx = env.owner_ctrl_idx;

    for sc in &entry.sums {
        for op_expr in &sc.operands {
            if let Expr::Data(dref) = op_expr
                && dref.qualifiers_and_subscripts_empty()
                && let Some(&sub_cidx) = env.sum_name_to_idx.get(&dref.name.base)
                && env
                    .sum_counters
                    .get(sub_cidx as usize)
                    .is_some_and(|sub| sub.owner_control_idx > env.owner_ctrl_idx)
            {
                rolling_counters.push(sub_cidx);
                continue;
            }
            if let Expr::Data(dref) = op_expr {
                if let Some(pl) = resolve_place(dref, ctx) {
                    let op_cat = pl.effective_ty.category();
                    if !matches!(op_cat, DataCategory::Numeric | DataCategory::NumericEdited) {
                        ctx.sink.emit(Diagnostic::error(
                            DiagnosticCode::E0008TypeMismatch,
                            Some(dref.span),
                            String::from("`SUM` operand must be numeric"),
                        ));
                    }
                    addend_exprs.push(HirExpr::Place(pl));
                }
            } else {
                let (he, cat) = lower_expr_with_cat(op_expr, ctx);
                if !matches!(cat, DataCategory::Numeric | DataCategory::NumericEdited) {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(op_expr.span()),
                        String::from("`SUM` operand must be numeric"),
                    ));
                }
                addend_exprs.push(he);
            }
        }
        for &(det_sym, _) in &sc.upon_details {
            upon_details.push(String::from(
                ctx.interner.resolve_canonical(det_sym).unwrap_or(""),
            ));
        }
        if let Some(rst) = &sc.reset_on
            && let Some(r_idx) = resolve_control_index(rst, env.controls, env.ctrl_lookup, ctx)
        {
            reset_control_idx = r_idx;
        }
    }

    let c_idx = u32::try_from(env.sum_counters.len()).unwrap_or(0);
    let name = match entry.name {
        DataEntryName::Named(sym) => {
            env.sum_name_to_idx.insert(sym, c_idx);
            Some(String::from(
                ctx.interner.resolve_canonical(sym).unwrap_or(""),
            ))
        }
        DataEntryName::Filler => None,
    };
    env.sum_counters.push(HirReportSumSpec {
        counter_idx: c_idx,
        name,
        backing_item: item_id_opt,
        owner_control_idx: env.owner_ctrl_idx,
        reset_control_idx,
        addend_exprs,
        rolling_counters,
        upon_details,
    });
    c_idx
}

/// Trait-like helper checking whether a `DataRef` is a bare unqualified, unsubscripted name.
trait BareDataRefExt {
    /// Returns `true` when `qualifiers`, `subscripts`, and `refmod` are all empty.
    fn qualifiers_and_subscripts_empty(&self) -> bool;
}

impl BareDataRefExt for coblang_syntax::ast::DataRef {
    /// Returns `true` when `qualifiers`, `subscripts`, and `refmod` are all empty.
    fn qualifiers_and_subscripts_empty(&self) -> bool {
        self.name.qualifiers.is_empty() && self.subscripts.is_empty() && self.refmod.is_none()
    }
}

/// Lowers a `SOURCE IS expr` expression into [`HirReportSourceKind`].
///
/// # Arguments
///
/// * `expr` - `SOURCE` operand expression AST node.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn lower_report_source_kind(expr: &Expr, ctx: &mut UnitLowerCtx<'_>) -> HirReportSourceKind {
    if let Expr::Data(dref) = expr {
        let base_up = ctx.interner.resolve_canonical(dref.name.base).unwrap_or("");
        if base_up == "PAGE-COUNTER" && dref.name.qualifiers.is_empty() {
            return HirReportSourceKind::PageCounter;
        }
        if base_up == "LINE-COUNTER" && dref.name.qualifiers.is_empty() {
            return HirReportSourceKind::LineCounter;
        }
        if let Some(pl) = resolve_place(dref, ctx) {
            return HirReportSourceKind::Place(pl);
        }
    }
    let (hir_e, _) = lower_expr_with_cat(expr, ctx);
    HirReportSourceKind::Expr(hir_e)
}

/// Validates and lowers `COLUMN` coordinates (`LEFT`/`CENTER`/`RIGHT`, `PLUS` on first column).
///
/// # Arguments
///
/// * `entry` - Report group entry declaring `COLUMN` clauses.
/// * `first_on_line` - Tracks whether `entry` is the first printable item on its line.
/// * `is_printable` - Whether `entry` is a leaf printable item rather than a subgroup.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn lower_entry_columns(
    entry: &ReportGroupEntry,
    first_on_line: &mut bool,
    is_printable: bool,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<HirReportColSpec> {
    let mut out = Vec::with_capacity(entry.columns.len());
    for coord in &entry.columns {
        match *coord {
            ReportColCoordAst::Absolute { col, align, span } => {
                if col == 0 {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(span),
                        String::from("`COLUMN` integer must be > 0"),
                    ));
                }
                let hir_align = match align {
                    ReportColAlignAst::LeftDefault => HirReportColAlign::Left,
                    ReportColAlignAst::ExplicitLeft => HirReportColAlign::ExplicitLeft,
                    ReportColAlignAst::Center => HirReportColAlign::Center,
                    ReportColAlignAst::Right => HirReportColAlign::Right,
                };
                out.push(HirReportColSpec::Absolute {
                    col: col.max(1),
                    align: hir_align,
                });
                if is_printable {
                    *first_on_line = false;
                }
            }
            ReportColCoordAst::Relative {
                offset,
                align,
                span,
            } => {
                if offset == 0 && ctx.dialect.base_dialect == Dialect::MicroFocus {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(span),
                        String::from("`COLUMN PLUS 0` is invalid; must be > 0"),
                    ));
                }
                let hir_align = match align {
                    ReportColAlignAst::LeftDefault => HirReportColAlign::Left,
                    ReportColAlignAst::ExplicitLeft => HirReportColAlign::ExplicitLeft,
                    ReportColAlignAst::Center => HirReportColAlign::Center,
                    ReportColAlignAst::Right => HirReportColAlign::Right,
                };
                if align != ReportColAlignAst::LeftDefault {
                    if ctx.dialect.base_dialect == Dialect::MicroFocus {
                        ctx.sink.emit(Diagnostic::warning(
                            DiagnosticCode::W0006GeneralWarning,
                            WarningGroup::Redefinition,
                            Some(span),
                            String::from(
                                "`PLUS` is not recommended with `LEFT`, `RIGHT`, or `CENTER`",
                            ),
                        ));
                    } else {
                        ctx.sink.emit(Diagnostic::error(
                            DiagnosticCode::E0007InvalidLayout,
                            Some(span),
                            String::from("`PLUS` is not allowed with `LEFT`, `RIGHT`, or `CENTER`"),
                        ));
                    }
                }
                if is_printable && *first_on_line {
                    ctx.sink.emit(Diagnostic::warning(
                        DiagnosticCode::W0006GeneralWarning,
                        WarningGroup::Redefinition,
                        Some(span),
                        String::from("`PLUS` is ignored on first field of line"),
                    ));
                    out.push(HirReportColSpec::Absolute {
                        col: 1,
                        align: hir_align,
                    });
                    *first_on_line = false;
                } else {
                    out.push(HirReportColSpec::Relative {
                        offset,
                        align: hir_align,
                    });
                    if is_printable {
                        *first_on_line = false;
                    }
                }
            }
        }
    }
    out
}

/// Lowers `[NOT] PRESENT WHEN / AFTER [NEW]` or `ABSENT WHEN / AFTER [NEW]`.
///
/// # Arguments
///
/// * `gate` - Optional AST visibility gate (`PRESENT`/`ABSENT`).
/// * `controls` - Ordered [`HirReportControlSpec`] table for the owning `RD`.
/// * `ctrl_lookup` - Map from control [`DataItemId`] to zero-based index in `controls`.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn lower_present_gate(
    gate: Option<&ReportPresentGateAst>,
    controls: &[HirReportControlSpec],
    ctrl_lookup: &BTreeMap<DataItemId, u16>,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirReportPresentKind {
    let Some(g) = gate else {
        return HirReportPresentKind::Always;
    };
    match g {
        ReportPresentGateAst::WhenCondition {
            polarity,
            condition,
            ..
        } => {
            let mut hc: HirCondition = lower_condition(condition, ctx);
            if matches!(ctx.dialect.base_dialect, Dialect::Gnu | Dialect::Default) {
                reverse_present_when_subscripts_in_cond(&mut hc);
            }
            let base = HirReportPresentKind::Condition(Box::new(hc));
            if matches!(polarity, ReportPresentPolarity::Present) {
                return base;
            }
            HirReportPresentKind::Not(Box::new(base))
        }
        ReportPresentGateAst::AfterNew {
            polarity, triggers, ..
        } => {
            let mut idxs = Vec::with_capacity(triggers.len());
            for trig in triggers {
                match trig {
                    ReportAfterNewAtomAst::Page(_) => idxs.push(u16::MAX),
                    ReportAfterNewAtomAst::Final(sp) => {
                        if let Some(ci) = resolve_control_index(
                            &ReportControlAst::Final(*sp),
                            controls,
                            ctrl_lookup,
                            ctx,
                        ) {
                            idxs.push(ci);
                        }
                    }
                    ReportAfterNewAtomAst::Control(path, sp) => {
                        if let Some(ci) = resolve_control_index(
                            &ReportControlAst::Field(path.clone(), *sp),
                            controls,
                            ctrl_lookup,
                            ctx,
                        ) {
                            idxs.push(ci);
                        }
                    }
                }
            }
            let base = if let [single] = idxs.as_slice() {
                HirReportPresentKind::AfterNewControl {
                    control_idx: *single,
                }
            } else {
                HirReportPresentKind::AnyAfterNew(idxs)
            };
            match polarity {
                ReportPresentPolarity::Present => base,
                ReportPresentPolarity::Absent => HirReportPresentKind::Not(Box::new(base)),
            }
        }
    }
}

/// Lowers `OCCURS ... [STEP s] [VARYING idx]` on a report group/elementary item.
///
/// # Arguments
///
/// * `rd_idx` - Zero-based index of the owning `RD`.
/// * `entry_idx` - Zero-based index of `entry` in `rd.groups`.
/// * `entry` - Report group entry carrying an optional `OCCURS` clause.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn lower_report_occurs(
    rd_idx: usize,
    entry_idx: usize,
    entry: &ReportGroupEntry,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirReportOccursSpec> {
    let occ = entry.occurs.as_ref()?;
    if entry.columns.len() > 1 {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("`OCCURS` and multiple `COLUMN`s is not allowed"),
        ));
    }
    let max_count = match occ.base.max {
        OccursUpperBound::Bounded(n) => n.max(1),
        OccursUpperBound::Unbounded => occ.base.min.max(1),
    };
    let depending_on = occ.base.depending_on.as_ref().and_then(|path| {
        let dref = path_to_dataref(path, occ.base.span);
        resolve_place(&dref, ctx).map(HirExpr::Place)
    });
    let varying_place = effective_rd_varying(occ).and_then(|(v_sym, from_v, by_v, v_sp)| {
        let dref = path_to_dataref(&[v_sym], v_sp);
        resolve_place(&dref, ctx).map(|pl| (pl, from_v, by_v))
    });
    let occurs_byte_stride = ctx
        .layout
        .report_entry_items
        .get(&(rd_idx, entry_idx))
        .and_then(|id| ctx.layout.items.get(id.as_u32() as usize))
        .and_then(|it| it.dimensions.last())
        .map_or(0, |d| d.element_byte_stride);
    Some(HirReportOccursSpec {
        max_count,
        depending_on,
        step_cols: occ.step,
        varying_place,
        occurs_byte_stride,
    })
}

/// Resolves `TYPE IS ...` + optional control name into [`HirReportGroupRole`].
///
/// # Arguments
///
/// * `gt` - Parsed [`ReportGroupType`] on the group header.
/// * `entry` - Root [`ReportGroupEntry`] of the group.
/// * `controls` - Ordered [`HirReportControlSpec`] table for the owning `RD`.
/// * `ctrl_lookup` - Map from control [`DataItemId`] to zero-based index in `controls`.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn resolve_group_role(
    gt: ReportGroupType,
    entry: &ReportGroupEntry,
    controls: &[HirReportControlSpec],
    ctrl_lookup: &BTreeMap<DataItemId, u16>,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirReportGroupRole {
    match gt {
        ReportGroupType::ReportHeading => HirReportGroupRole::ReportHeading,
        ReportGroupType::PageHeading => HirReportGroupRole::PageHeading,
        ReportGroupType::Detail => HirReportGroupRole::Detail,
        ReportGroupType::PageFooting => HirReportGroupRole::PageFooting,
        ReportGroupType::ReportFooting => HirReportGroupRole::ReportFooting,
        ReportGroupType::ControlHeading => {
            let ci = entry.type_control.as_ref().map_or(0, |ctrl| {
                resolve_control_index(ctrl, controls, ctrl_lookup, ctx).unwrap_or(0)
            });
            HirReportGroupRole::ControlHeading(ci)
        }
        ReportGroupType::ControlFooting => {
            let ci = entry.type_control.as_ref().map_or(0, |ctrl| {
                resolve_control_index(ctrl, controls, ctrl_lookup, ctx).unwrap_or(0)
            });
            HirReportGroupRole::ControlFooting(ci)
        }
    }
}

/// Resolves a `ReportControlAst` (`FINAL` or field path) to its 0-based index in `controls`.
///
/// # Arguments
///
/// * `ctrl` - Control specifier (`FINAL` or field path).
/// * `controls` - Ordered [`HirReportControlSpec`] table for the owning `RD`.
/// * `ctrl_lookup` - Map from control [`DataItemId`] to zero-based index in `controls`.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn resolve_control_index(
    ctrl: &ReportControlAst,
    controls: &[HirReportControlSpec],
    ctrl_lookup: &BTreeMap<DataItemId, u16>,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<u16> {
    match ctrl {
        ReportControlAst::Final(sp) => {
            if let Some(pos) = controls
                .iter()
                .position(|c| matches!(c, HirReportControlSpec::Final))
            {
                u16::try_from(pos).ok()
            } else {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(*sp),
                    String::from("`FINAL` is not declared in `RD ... CONTROLS`"),
                ));
                None
            }
        }
        ReportControlAst::Field(path, sp) => {
            let resolved = path.first().and_then(|&base| {
                ctx.symtab
                    .resolve_symbol_silent(ctx.scope, base, path.get(1..).unwrap_or(&[]))
            });
            if let Some(ResolvedSymbol::DataItem(id)) = resolved
                && let Some(&idx) = ctrl_lookup.get(&id)
            {
                return Some(idx);
            }
            let lbl = path
                .first()
                .and_then(|s| ctx.interner.resolve_original(*s).ok())
                .unwrap_or("control");
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(*sp),
                format!("`{lbl}` is not declared in `RD ... CONTROLS`"),
            ));
            None
        }
    }
}

/// Builds the output [`HirReportFormatterKind`] for an elementary report entry.
///
/// # Arguments
///
/// * `entry` - Elementary [`ReportGroupEntry`] being formatted.
/// * `item_ty` - Optional synthesized [`HirType`] of `entry`.
/// * `sources` - Lowered [`HirReportSourceKind`] vector for `entry`.
/// * `pic_ctx` - Active `DECIMAL-POINT` / currency `PICTURE` context.
/// * `dialect` - Active dialect configuration.
/// * `interner` - Symbol interner resolving raw `PICTURE` strings.
fn build_elem_formatter(
    entry: &ReportGroupEntry,
    item_ty: Option<&HirType>,
    sources: &[HirReportSourceKind],
    pic_ctx: PictureContext,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
) -> HirReportFormatterKind {
    let space_byte = match dialect.internal_charset {
        InternalCharsetMode::Ascii => b' ',
        InternalCharsetMode::Ebcdic => 0x40,
    };
    if let Some((pic_sym, pic_sp)) = entry.picture {
        let mut eff_ty = item_ty.filter(|_| entry.sums.is_empty()).map_or_else(
            || {
                let raw = interner.resolve_original(pic_sym).unwrap_or("9");
                let disp = UsageKind::Display;
                let mut sink_tmp = DiagnosticSink::new(WarningPolicy::default(), 0);
                compile_elementary_type(
                    &ElementaryClauses {
                        raw_pic: Some((raw, pic_sp)),
                        entry_span: pic_sp,
                        pic_ctx,
                        usage: Some(&disp),
                        sign_clause: entry.sign,
                        justified: entry.justified,
                        blank_zero: entry.blank_when_zero,
                    },
                    dialect,
                    &mut sink_tmp,
                )
            },
            Clone::clone,
        );
        if entry.blank_when_zero == BlankWhenZeroMode::BlankWhenZero
            && let HirType::ZonedDecimal { blank_zero, .. } = &mut eff_ty
        {
            *blank_zero = coblang_hir::BlankZeroSpec::BlankWhenZero;
        }
        if !entry.values.is_empty() && entry.sums.is_empty() && entry.sources.is_empty() {
            let justified = match entry.justified {
                JustificationMode::JustifiedRight => JustifiedSpec::Right,
                JustificationMode::StandardLeft => JustifiedSpec::Left,
            };
            return HirReportFormatterKind::FixedAlpha {
                width: eff_ty.static_byte_size().max(1),
                justified,
                space_byte,
            };
        }
        return match &eff_ty {
            HirType::Alphanumeric {
                byte_len,
                justified,
            } => HirReportFormatterKind::FixedAlpha {
                width: (*byte_len).max(1),
                justified: *justified,
                space_byte,
            },
            _ => HirReportFormatterKind::Picture {
                byte_len: eff_ty.static_byte_size().max(1),
                ty: eff_ty,
            },
        };
    }
    if let Some(HirReportSourceKind::LiteralBytes(bytes)) = sources.first() {
        return HirReportFormatterKind::FixedAlpha {
            width: u32::try_from(bytes.len()).unwrap_or(1).max(1),
            justified: match entry.justified {
                JustificationMode::StandardLeft => JustifiedSpec::Left,
                JustificationMode::JustifiedRight => JustifiedSpec::Right,
            },
            space_byte,
        };
    }
    HirReportFormatterKind::RawBytes
}

/// Lowers `INITIATE report-1 ...` into [`HirStmt::M18`], validating `RD` existence (`syn_reportwriter/0001`, `0005`).
///
/// # Arguments
///
/// * `reports` - Target report [`SymbolId`] slice.
/// * `span` - Statement source span.
/// * `catalog` - Program [`UnitReportCatalog`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(crate) fn lower_initiate_stmt(
    reports: &[SymbolId],
    span: SourceSpan,
    catalog: &UnitReportCatalog,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let mut resolved = Vec::with_capacity(reports.len());
    for &rep_sym in reports {
        if let Some((rid, orig, _)) = catalog.lookup_rd(rep_sym) {
            resolved.push((*rid, orig.clone()));
        } else {
            let lbl = ctx.interner.resolve_original(rep_sym).unwrap_or("report");
            if ctx
                .symtab
                .resolve_symbol_silent(ctx.scope, rep_sym, &[])
                .is_none()
                && catalog.seen_undef_reports.borrow_mut().insert(rep_sym)
            {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0004UndefinedSymbol,
                    Some(span),
                    format!("`{lbl}` is not defined"),
                ));
            }
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                Some(span),
                format!("`{lbl}` in `INITIATE` is not a valid report name"),
            ));
        }
    }
    if !resolved.is_empty() {
        out.push(HirStmt::M18(Box::new(HirM18Stmt::Initiate {
            reports: resolved,
            site_label: String::new(),
            span,
        })));
    }
}

/// Lowers `GENERATE target` into [`HirStmt::M18`], validating `DETAIL` or summary `RD` (`syn_reportwriter/0005`, `0009`).
///
/// # Arguments
///
/// * `target` - Target detail group or `RD` [`SymbolId`].
/// * `span` - Statement source span.
/// * `catalog` - Program [`UnitReportCatalog`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(crate) fn lower_generate_stmt(
    target: SymbolId,
    span: SourceSpan,
    catalog: &UnitReportCatalog,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if let Some((rid, orig_rd, grp_up, gt)) = catalog.lookup_group(target).cloned() {
        if gt != ReportGroupType::Detail {
            let lbl = ctx.interner.resolve_original(target).unwrap_or("group");
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!("`GENERATE` target `{lbl}` must be a `TYPE DETAIL` group"),
            ));
            return;
        }
        out.push(HirStmt::M18(Box::new(HirM18Stmt::GenerateDetail {
            report_id: rid,
            report_name: orig_rd,
            group_name: grp_up,
            site_label: String::new(),
            span,
        })));
        return;
    }

    if let Some((rid, orig_rd, has_detail)) = catalog.lookup_rd(target).cloned() {
        if !has_detail {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!(
                    "summary `GENERATE {orig_rd}` requires at least one `TYPE DETAIL` group in `RD`"
                ),
            ));
            return;
        }
        out.push(HirStmt::M18(Box::new(HirM18Stmt::GenerateSummary {
            report_id: rid,
            report_name: orig_rd,
            site_label: String::new(),
            span,
        })));
        return;
    }

    let lbl = ctx.interner.resolve_original(target).unwrap_or("target");
    ctx.sink.emit(Diagnostic::error(
        DiagnosticCode::E0004UndefinedSymbol,
        Some(span),
        format!("`{lbl}` in `GENERATE` is neither a `DETAIL` report group nor an `RD` report"),
    ));
}

/// Lowers `TERMINATE report-1 ...` into [`HirStmt::M18`], validating `RD` existence (`syn_reportwriter/0001`, `0005`).
///
/// # Arguments
///
/// * `reports` - Target report [`SymbolId`] slice.
/// * `span` - Statement source span.
/// * `catalog` - Program [`UnitReportCatalog`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(crate) fn lower_terminate_stmt(
    reports: &[SymbolId],
    span: SourceSpan,
    catalog: &UnitReportCatalog,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let mut resolved = Vec::with_capacity(reports.len());
    for &rep_sym in reports {
        if let Some((rid, orig, _)) = catalog.lookup_rd(rep_sym) {
            resolved.push((*rid, orig.clone()));
        } else {
            let lbl = ctx.interner.resolve_original(rep_sym).unwrap_or("report");
            if ctx
                .symtab
                .resolve_symbol_silent(ctx.scope, rep_sym, &[])
                .is_none()
                && catalog.seen_undef_reports.borrow_mut().insert(rep_sym)
            {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0004UndefinedSymbol,
                    Some(span),
                    format!("`{lbl}` is not defined"),
                ));
            }
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                Some(span),
                format!("`{lbl}` in `TERMINATE` is not a valid report name"),
            ));
        }
    }
    if !resolved.is_empty() {
        out.push(HirStmt::M18(Box::new(HirM18Stmt::Terminate {
            reports: resolved,
            site_label: String::new(),
            span,
        })));
    }
}

/// Lowers `SUPPRESS [PRINTING]`, enforcing placement inside `DECLARATIVES` (`syn_reportwriter/0010`).
///
/// # Arguments
///
/// * `span` - Statement source span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(crate) fn lower_suppress_stmt(
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if ctx.decl_region == DeclarativeRegion::NormalBody {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            Some(span),
            String::from("`SUPPRESS PRINTING` is only permitted inside `DECLARATIVES`"),
        ));
        return;
    }
    out.push(HirStmt::M18(Box::new(HirM18Stmt::SuppressPrinting {
        span,
    })));
}

// ============================================================================
// Internal Helpers
// ============================================================================

/// Extracts numeric hierarchy level (`1`..=`88`) from a `ReportGroupEntry`.
///
/// # Arguments
///
/// * `entry` - Report group entry to inspect.
const fn entry_level_u8(entry: &ReportGroupEntry) -> u8 {
    entry.level.as_u8()
}

/// Finds the exclusive end index of `entries[idx]`'s subordinate subtree (`level > parent_lvl`).
///
/// # Arguments
///
/// * `entries` - Flat slice of [`ReportGroupEntry`] nodes.
/// * `idx` - Parent entry index.
/// * `parent_lvl` - Numeric hierarchy level of `entries[idx]`.
fn find_subtree_end(entries: &[ReportGroupEntry], idx: usize, parent_lvl: u8) -> usize {
    let mut cur = idx + 1;
    while let Some(nxt) = entries.get(cur) {
        if entry_level_u8(nxt) <= parent_lvl {
            break;
        }
        cur += 1;
    }
    cur
}

/// Returns `true` if `entry` has printable content (`COLUMN`, `PIC`, `VALUE`, `SOURCE`, or `SUM`).
///
/// # Arguments
///
/// * `entry` - Report group entry to inspect.
const fn is_printable_leaf(entry: &ReportGroupEntry) -> bool {
    !entry.columns.is_empty()
        || entry.picture.is_some()
        || !entry.values.is_empty()
        || !entry.sources.is_empty()
        || !entry.sums.is_empty()
}

/// Converts a symbol path `[base, qual...]` into a plain [`coblang_syntax::ast::DataRef`].
///
/// # Arguments
///
/// * `path` - Non-empty symbol path `[base, qualifiers...]`.
/// * `span` - Source span attached to the synthesized reference.
fn path_to_dataref(path: &[SymbolId], span: SourceSpan) -> coblang_syntax::ast::DataRef {
    let base = path.first().copied().unwrap_or(SymbolId::new(0));
    let rest = path.get(1..).unwrap_or(&[]);
    coblang_syntax::ast::DataRef {
        modifier: coblang_syntax::ast::DataRefModifier::Plain,
        name: coblang_syntax::ast::QualifiedName {
            base,
            qualifiers: rest.to_vec(),
            span,
        },
        subscripts: Vec::new(),
        refmod: None,
        span,
    }
}

/// Encodes UTF-8 string text into active internal character-set bytes (ASCII vs EBCDIC).
///
/// # Arguments
///
/// * `s` - Source UTF-8 text slice.
/// * `dialect` - Active dialect configuration providing EBCDIC tables when enabled.
fn encode_text_bytes(s: &str, dialect: &DialectConfig) -> Vec<u8> {
    match dialect.internal_charset {
        InternalCharsetMode::Ascii => s.as_bytes().to_vec(),
        InternalCharsetMode::Ebcdic => dialect
            .ebcdic_tables
            .transcode_ascii_to_ebcdic(s.as_bytes()),
    }
}

/// Encodes a `ValueAtom` into report literal bytes.
///
/// # Arguments
///
/// * `atom` - Parsed `VALUE` literal atom.
/// * `target_width` - Byte width used when expanding figurative constants.
/// * `dialect` - Active dialect configuration.
/// * `interner` - Symbol interner resolving numeric/identifier atoms.
fn encode_value_atom_bytes(
    atom: &ValueAtom,
    target_width: u32,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
) -> Vec<u8> {
    let w = (target_width as usize).max(1);
    match atom {
        ValueAtom::String { bytes, .. } => match dialect.internal_charset {
            InternalCharsetMode::Ascii => bytes.clone(),
            InternalCharsetMode::Ebcdic => dialect.ebcdic_tables.transcode_ascii_to_ebcdic(bytes),
        },
        ValueAtom::Integer(sym) | ValueAtom::Float(sym) | ValueAtom::Identifier(sym) => {
            let s = interner.resolve_original(*sym).unwrap_or("0");
            encode_text_bytes(s, dialect)
        }
        ValueAtom::Decimal { digits, scale, .. } => {
            let raw = interner.resolve_original(*digits).unwrap_or("0");
            let sc = usize::try_from(scale.get().max(0)).unwrap_or(0);
            let formatted = if raw.len() > sc {
                let split = raw.len() - sc;
                format!(
                    "{}.{}",
                    raw.get(..split).unwrap_or("0"),
                    raw.get(split..).unwrap_or("0")
                )
            } else {
                String::from(raw)
            };
            encode_text_bytes(&formatted, dialect)
        }
        ValueAtom::Figurative(FigurativeValue::All(pat)) => {
            let enc = match dialect.internal_charset {
                InternalCharsetMode::Ascii => pat.clone(),
                InternalCharsetMode::Ebcdic => dialect.ebcdic_tables.transcode_ascii_to_ebcdic(pat),
            };
            if enc.is_empty() {
                vec![b' '; w]
            } else {
                enc.iter().copied().cycle().take(w).collect()
            }
        }
        ValueAtom::Figurative(fig) => {
            let fill = match (fig, dialect.internal_charset) {
                (FigurativeValue::Space, InternalCharsetMode::Ascii) => b' ',
                (FigurativeValue::Space, InternalCharsetMode::Ebcdic) => 0x40,
                (FigurativeValue::Zero, InternalCharsetMode::Ascii) => b'0',
                (FigurativeValue::Zero, InternalCharsetMode::Ebcdic) => 0xF0,
                (FigurativeValue::Quote, InternalCharsetMode::Ascii) => b'"',
                (FigurativeValue::Quote, InternalCharsetMode::Ebcdic) => 0x7F,
                (FigurativeValue::HighValue, _) => 0xFF,
                (
                    FigurativeValue::LowValue | FigurativeValue::Null | FigurativeValue::All(_),
                    _,
                ) => 0x00,
            };
            vec![fill; w]
        }
    }
}

/// Unit tests for nested `OCCURS ... VARYING` subgroup normalization and `PRESENT WHEN` subscript reversal.
#[cfg(test)]
mod tests {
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
}
