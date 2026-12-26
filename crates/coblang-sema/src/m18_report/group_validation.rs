//! Cohesive `group_validation` submodule for `m18_report`.

use super::lower_report_verbs::{
    encode_text_bytes, encode_value_atom_bytes, entry_level_u8, find_subtree_end,
    is_printable_leaf, lower_elem_entry, lower_entry_columns, lower_present_gate,
    lower_report_occurs, lower_report_source_kind, path_to_dataref, resolve_group_role,
};
use super::{GroupLineTracker, ReportGroupLowerEnv};
use crate::layout::SolvedDataLayout;
use crate::lower_hir::{UnitLowerCtx, resolve_place, simple_place_for_item};
use coblang_common::{DataItemId, Dialect, ScaleFactor, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, WarningGroup};
use coblang_hir::{
    HirCondition, HirExpr, HirPlace, HirReportCodeSpec, HirReportControlSpec, HirReportGroupPlan,
    HirReportGroupRole, HirReportLineSpec, HirReportNextGroupSpec, HirReportNodePlan,
    HirReportOccursSpec, HirReportSourceKind, HirReportSubGroupPlan, HirReportSumSpec, HirType,
    JustifiedSpec,
};
use coblang_syntax::ast::{
    DataEntryName, RdCodeClauseAst, RdColLimitAst, RdEntry, ReportAfterNewAtomAst,
    ReportControlAst, ReportGroupEntry, ReportGroupType, ReportLineClauseAst, ReportNextGroupAst,
    ReportPresentGateAst,
};
use std::collections::BTreeMap;

/// Lowers `RD ... CODE IS ...`.
///
/// # Arguments
///
/// * `code` - Optional parsed `CODE IS` clause on the `RD`.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn lower_rd_code_clause(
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
pub(super) fn lower_rd_col_limit(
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
pub(super) fn lower_rd_controls(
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
pub(super) fn lower_rd_groups(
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
pub(super) fn lower_typed_group_subtree(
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
pub(super) fn find_enclosing_01_item(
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
pub(super) fn validate_absolute_line_clause(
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
pub(super) fn validate_and_lower_entry_lines(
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
pub(super) fn align_nested_occurs_varying(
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
pub(super) fn reverse_present_when_subscripts_in_cond(cond: &mut HirCondition) {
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
pub(super) fn reverse_present_when_subscripts_in_expr(expr: &mut HirExpr) {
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
pub(super) fn lower_group_children(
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
pub(super) fn lower_non_sum_elem_sources(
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
