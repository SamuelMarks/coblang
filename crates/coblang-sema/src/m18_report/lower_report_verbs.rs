//! Cohesive `lower_report_verbs` submodule for `m18_report`.

use super::group_validation::{
    lower_non_sum_elem_sources, reverse_present_when_subscripts_in_cond,
};
use super::rd_catalog::effective_rd_varying;
use super::{BareDataRefExt, GroupLineTracker, ReportGroupLowerEnv};
use crate::lower_hir::{UnitLowerCtx, lower_condition, lower_expr_with_cat, resolve_place};
use crate::picture::{ElementaryClauses, PictureContext, compile_elementary_type};
use crate::symbols::ResolvedSymbol;
use coblang_common::{DataItemId, Dialect, SourceSpan, SymbolId};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, InternalCharsetMode, SymbolInterner,
    WarningGroup, WarningPolicy,
};
use coblang_hir::{
    DataCategory, HirCondition, HirExpr, HirGroupIndicateMode, HirReportColAlign, HirReportColSpec,
    HirReportControlSpec, HirReportElemPlan, HirReportFormatterKind, HirReportGroupRole,
    HirReportLineSpec, HirReportOccursSpec, HirReportPresentKind, HirReportSourceKind,
    HirReportSumSpec, HirType, JustifiedSpec,
};
use coblang_syntax::ast::{
    BlankWhenZeroMode, DataEntryName, Expr, FigurativeValue, JustificationMode, OccursUpperBound,
    ReportAfterNewAtomAst, ReportColAlignAst, ReportColCoordAst, ReportControlAst,
    ReportGroupEntry, ReportGroupType, ReportPresentGateAst, ReportPresentPolarity, UsageKind,
    ValueAtom,
};
use std::collections::BTreeMap;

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
pub(super) fn lower_elem_entry(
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
pub(super) fn validate_source_value_sum_exclusivity(
    entry: &ReportGroupEntry,
    sink: &mut DiagnosticSink,
) {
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
pub(super) fn lower_sum_clauses_for_elem(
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
pub(super) fn lower_report_source_kind(
    expr: &Expr,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirReportSourceKind {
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
pub(super) fn lower_entry_columns(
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
pub(super) fn lower_present_gate(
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
pub(super) fn lower_report_occurs(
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
pub(super) fn resolve_group_role(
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
pub(super) fn resolve_control_index(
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
pub(super) fn build_elem_formatter(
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

/// Extracts numeric hierarchy level (`1`..=`88`) from a `ReportGroupEntry`.
///
/// # Arguments
///
/// * `entry` - Report group entry to inspect.
pub(super) const fn entry_level_u8(entry: &ReportGroupEntry) -> u8 {
    entry.level.as_u8()
}

/// Finds the exclusive end index of `entries[idx]`'s subordinate subtree (`level > parent_lvl`).
///
/// # Arguments
///
/// * `entries` - Flat slice of [`ReportGroupEntry`] nodes.
/// * `idx` - Parent entry index.
/// * `parent_lvl` - Numeric hierarchy level of `entries[idx]`.
pub(super) fn find_subtree_end(entries: &[ReportGroupEntry], idx: usize, parent_lvl: u8) -> usize {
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
pub(super) const fn is_printable_leaf(entry: &ReportGroupEntry) -> bool {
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
pub(super) fn path_to_dataref(path: &[SymbolId], span: SourceSpan) -> coblang_syntax::ast::DataRef {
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
pub(super) fn encode_text_bytes(s: &str, dialect: &DialectConfig) -> Vec<u8> {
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
pub(super) fn encode_value_atom_bytes(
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
