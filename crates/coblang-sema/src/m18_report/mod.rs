//! Semantic validation, storage synthesis, and HIR lowering for Milestone M18
//! (`REPORT SECTION` `RD`, `INITIATE`, `GENERATE`, `TERMINATE`, `SUPPRESS`, and `USE BEFORE REPORTING`).

#![deny(clippy::indexing_slicing)]

/// Submodule `group_validation` of `m18_report`.
mod group_validation;
/// Submodule `lower_report_verbs` of `m18_report`.
mod lower_report_verbs;
/// Submodule `rd_catalog` of `m18_report`.
mod rd_catalog;

use crate::layout::{SectionLayoutCtx, SolvedDataLayout, solve_entry_slice_with_ids};
use crate::lower_hir::UnitLowerCtx;
use crate::m13_exceptions::DeclarativeRegion;
use crate::picture::PictureContext;
use coblang_common::{
    DataItemId, DigitCount, ReportId, ScaleFactor, ScopeId, SourceSpan, SymbolId,
};
use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, WarningPolicy};
use coblang_hir::{
    BinaryEndianness, HirM18Stmt, HirReportControlSpec, HirReportGroupRole, HirReportHookPlan,
    HirReportPlan, HirReportSumSpec, HirStmt, HirStorageSection, HirType, Signedness,
    TruncationPolicy,
};
use coblang_syntax::ast::{DataDivision, GlobalVisibility, RdEntry, ReportGroupType};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
use self::group_validation::reverse_present_when_subscripts_in_cond;
use self::rd_catalog::{
    alloc_rd_special_reg, alloc_rd_varying_vars, lower_single_rd_plan, synthesize_rd_data_entries,
    validate_report_unit_fd_clauses,
};
pub use self::rd_catalog::{build_unit_report_catalog, solve_report_section_storage};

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

/// Trait-like helper checking whether a `DataRef` is a bare unqualified, unsubscripted name.
trait BareDataRefExt {
    /// Returns `true` when `qualifiers`, `subscripts`, and `refmod` are all empty.
    fn qualifiers_and_subscripts_empty(&self) -> bool;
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

#[cfg(test)]
use crate::symbols::SymbolTable;
#[cfg(test)]
use coblang_hir::HirCondition;

/// Unit tests for `m18_report`.
#[cfg(test)]
mod tests;
