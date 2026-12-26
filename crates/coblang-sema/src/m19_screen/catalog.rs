//! Cohesive `catalog` submodule for `m19_screen`.

use super::clause_validation::{
    apply_misc_screen_clause, emit_screen_conflict, reject_vendor_screen_clause_in_strict_std,
    unpack_screen_clause_slice, validate_vendor_elementary_rules,
};
use super::lower_verbs::{
    binding_display_width, build_elementary_binding, emit_warn, expr_to_coord_spec,
    find_screen_subtree_end, infer_from_expr_width, lower_screen_coord, path_to_dataref,
    screen_level_u8, validate_and_lower_at_expr,
};
use super::{
    ATTR_AUTO, ATTR_BELL, ATTR_BLANK_LINE, ATTR_BLANK_SCREEN, ATTR_BLANK_WHEN_ZERO, ATTR_ERASE_EOL,
    ATTR_ERASE_EOS, ATTR_HIGHLIGHT, ATTR_JUSTIFIED_RIGHT, ATTR_LOWLIGHT, ClauseScanState,
    REL_COORD_COL, REL_COORD_LINE, ScreenSubtreeWalkEnv, ScreenTabPresence, UnitScreenCatalog,
    UnpackedScreenClauses,
};
use crate::lower_hir::{
    UnitLowerCtx, lower_expr_with_cat, resolve_place, resolve_place_allow_table,
    simple_place_for_item,
};
use crate::picture::PictureContext;
use coblang_common::{
    ByteLength, ByteOffset, ExpansionId, FileId, LevelNumber, ScaleFactor, SourceSpan, SymbolId,
};
use coblang_diag::{Diagnostic, DiagnosticCode, ScreenSectionRules, SymbolInterner};
use coblang_hir::{
    HirConstValue, HirDecimalSign, HirExpr, HirPlace, HirScreenBindingPlan, HirScreenColorSpec,
    HirScreenCoordSpec, HirScreenFieldPlan, HirScreenGroupPlan, HirScreenNodePlan, HirScreenPlan,
    HirScreenSpecialRegs,
};
use coblang_syntax::ast::{
    ConsoleMode, DataDivision, DataEntryName, EnvironmentDivision, Expr, ScreenClauseAst,
    ScreenCoordDirAst, ScreenEntry, SpecialNamesDataRole, UsageKind,
};
use std::collections::{BTreeMap, BTreeSet};

impl UnitScreenCatalog {
    /// Looks up a `SCREEN SECTION` item `screen_id` by symbol.
    ///
    /// # Arguments
    ///
    /// * `sym` - Screen item symbol.
    #[must_use]
    pub fn lookup_screen(&self, sym: SymbolId) -> Option<u32> {
        self.screen_by_sym.get(&sym).copied()
    }
}

/// Builds the [`UnitScreenCatalog`] for `env_div` and `data_div`, assigning `screen_id`s to named items.
///
/// # Arguments
///
/// * `env_div` - Unit `ENVIRONMENT DIVISION`.
/// * `data_div` - Unit `DATA DIVISION`.
/// * `interner` - Shared [`SymbolInterner`].
#[must_use]
pub fn build_unit_screen_catalog(
    env_div: &EnvironmentDivision,
    data_div: &DataDivision,
    interner: &SymbolInterner,
) -> UnitScreenCatalog {
    let mut cat = UnitScreenCatalog {
        screen_by_sym: BTreeMap::new(),
        console_is_crt: env_div.configuration.special_names.console_mode
            == ConsoleMode::ConsoleIsCrt,
        non_crt_devices: BTreeSet::new(),
    };
    for dev in &env_div.configuration.special_names.devices {
        let sys_up = interner.resolve_canonical(dev.system_device).unwrap_or("");
        if !matches!(sys_up, "CRT" | "CRT-UNDER") {
            cat.non_crt_devices.insert(dev.mnemonic);
        }
    }
    let mut next_id = 0_u32;
    for entry in &data_div.screen_section {
        if matches!(entry.level, LevelNumber::Condition88) {
            continue;
        }
        if let DataEntryName::Named(sym) = entry.name {
            cat.screen_by_sym.entry(sym).or_insert_with(|| {
                let id = next_id;
                next_id += 1;
                id
            });
        }
    }
    cat
}

/// Resolves `SPECIAL-NAMES. CURSOR IS`, `CRT STATUS IS`, Data Division `IS SPECIAL-NAMES`, and `COB-CRT-STATUS`.
///
/// # Arguments
///
/// * `env_div` - Unit `ENVIRONMENT DIVISION`.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn resolve_screen_special_regs(
    env_div: &EnvironmentDivision,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirScreenSpecialRegs {
    let sn = &env_div.configuration.special_names;
    let sp = env_div.span.unwrap_or_else(|| {
        SourceSpan::new(
            FileId::new(0),
            ByteOffset::ZERO,
            ByteLength::ZERO,
            ExpansionId::ROOT,
        )
    });

    let mut cursor_place = sn
        .cursor
        .map(|sym| path_to_dataref(&[sym], sp))
        .and_then(|dref| resolve_place(&dref, ctx));
    let mut crt_status_place = sn
        .crt_status
        .map(|sym| path_to_dataref(&[sym], sp))
        .and_then(|dref| resolve_place(&dref, ctx));

    for &(role, item_id) in &ctx.layout.special_names_role_items.clone() {
        for it in ctx
            .layout
            .items
            .iter()
            .skip(item_id.as_u32() as usize)
            .take(1)
        {
            let pl = simple_place_for_item(it, sp);
            match role {
                SpecialNamesDataRole::CrtStatus if crt_status_place.is_none() => {
                    crt_status_place = Some(pl);
                }
                SpecialNamesDataRole::Cursor if cursor_place.is_none() => {
                    cursor_place = Some(pl);
                }
                _ => {}
            }
        }
    }

    let cob_crt_status_place = ctx.interner.lookup("COB-CRT-STATUS").and_then(|sym| {
        ctx.layout
            .items
            .iter()
            .find(|it| it.name == Some(sym))
            .map(|it| simple_place_for_item(it, sp))
    });

    HirScreenSpecialRegs {
        cursor_place,
        crt_status_place,
        cob_crt_status_place,
    }
}

/// Recursively lowers subordinate children `entries[start..end]` of a `SCREEN SECTION` group.
///
/// # Arguments
///
/// * `entries` - Flat slice of [`ScreenEntry`] AST nodes.
/// * `start` - Inclusive starting child index.
/// * `end` - Exclusive ending child index.
/// * `inherited_attrs` - Inherited group `ATTR_*` bitmask.
/// * `env` - Mutable [`ScreenSubtreeWalkEnv`] cursor and registration state.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn lower_screen_group_children(
    entries: &[ScreenEntry],
    start: usize,
    end: usize,
    inherited_attrs: u32,
    env: &mut ScreenSubtreeWalkEnv<'_>,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<HirScreenNodePlan> {
    let mut children = Vec::new();
    let bounded = entries.get(..end).unwrap_or(entries);
    let mut k = start;
    while let Some(ch) = bounded.get(k) {
        let ch_lvl = screen_level_u8(ch);
        let ch_end = find_screen_subtree_end(entries, k, ch_lvl).min(end);
        let ch_node = lower_screen_subtree(entries, ch, k, ch_end, inherited_attrs, env, ctx);
        children.push(ch_node);
        k = ch_end;
    }
    children
}

/// Recursively validates and lowers a `SCREEN SECTION` node `entries[idx..end]`, registering named sub-nodes.
///
/// # Arguments
///
/// * `entries` - Flat slice of [`ScreenEntry`] AST nodes.
/// * `entry` - Borrowed [`ScreenEntry`] at `entries[idx]`.
/// * `idx` - Target node index in `entries`.
/// * `end` - Exclusive subtree end index in `entries`.
/// * `inherited_attrs` - Inherited parent `ATTR_*` bitmask.
/// * `env` - Mutable [`ScreenSubtreeWalkEnv`] cursor and registration state.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn lower_screen_subtree(
    entries: &[ScreenEntry],
    entry: &ScreenEntry,
    idx: usize,
    end: usize,
    inherited_attrs: u32,
    env: &mut ScreenSubtreeWalkEnv<'_>,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirScreenNodePlan {
    let mut j = idx + 1;
    while let Some(peek_e) = entries.get(j) {
        if matches!(peek_e.level, LevelNumber::Condition88) {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(peek_e.span),
                String::from("level `88` condition-name is not allowed in `SCREEN SECTION`"),
            ));
            j += 1;
        } else {
            break;
        }
    }
    let has_children = j < end;
    let unpacked = unpack_and_validate_entry_clauses(entry, true, env.pic_ctx, ctx);

    let line_spec = unpacked.line.clone().unwrap_or(HirScreenCoordSpec::Omitted);
    let col_spec = unpacked.col.clone().unwrap_or(HirScreenCoordSpec::Omitted);
    advance_static_cursor_on_entry(&line_spec, &col_spec, &mut env.cur_row, &mut env.cur_col);
    let resolved_static_row = env.cur_row;
    let resolved_static_col = env.cur_col;

    let item_name_orig = match entry.name {
        DataEntryName::Named(sym) => {
            String::from(ctx.interner.resolve_original(sym).unwrap_or("FILLER"))
        }
        DataEntryName::Filler => String::from("FILLER"),
    };
    let opt_up_name = match entry.name {
        DataEntryName::Named(sym) => Some(String::from(
            ctx.interner.resolve_canonical(sym).unwrap_or(""),
        )),
        DataEntryName::Filler => None,
    };

    let node = if has_children {
        let next_inherited = inherited_attrs
            | (unpacked.attr_bits
                & !(ATTR_BLANK_SCREEN
                    | ATTR_BLANK_LINE
                    | ATTR_ERASE_EOL
                    | ATTR_ERASE_EOS
                    | ATTR_BELL));
        let children = lower_screen_group_children(entries, j, end, next_inherited, env, ctx);
        HirScreenNodePlan::Group(Box::new(HirScreenGroupPlan {
            name: opt_up_name,
            line: line_spec,
            col: col_spec,
            attr_bits: unpacked.attr_bits,
            fg_color: unpacked.fg_color,
            bg_color: unpacked.bg_color,
            children,
        }))
    } else {
        validate_vendor_elementary_rules(entry, &item_name_orig, &unpacked, inherited_attrs, ctx);
        let binding = build_elementary_binding(&unpacked, ctx.dialect, ctx.interner);
        let width = binding_display_width(&binding);
        env.cur_col = env.cur_col.saturating_add(width);
        HirScreenNodePlan::Field(Box::new(HirScreenFieldPlan {
            name: opt_up_name,
            line: line_spec.clone(),
            col: col_spec.clone(),
            attr_bits: unpacked.attr_bits,
            fg_color: unpacked.fg_color,
            bg_color: unpacked.bg_color,
            prompt: unpacked.prompt,
            size_expr: unpacked.size_expr,
            binding,
        }))
    };
    let node = expand_screen_node_occurs(node, unpacked.occurs_spec, env, ctx);

    if idx > 0
        && let DataEntryName::Named(sym) = entry.name
    {
        let sid = env.catalog.screen_by_sym.get(&sym).copied().unwrap_or(0);
        let sub_name = String::from(ctx.interner.resolve_canonical(sym).unwrap_or("SCREEN"));
        env.plans_by_id.entry(sid).or_insert_with(|| {
            let standalone_root = anchor_subordinate_node(
                &node,
                inherited_attrs,
                resolved_static_row,
                resolved_static_col,
            );
            HirScreenPlan {
                screen_id: sid,
                name: sub_name,
                root: standalone_root,
            }
        });
    }

    node
}

/// Expands an `OCCURS n` screen node into `n` repeated nodes with 1-based table subscript bindings.
///
/// # Arguments
///
/// * `base_node` - Lowered single-occurrence [`HirScreenNodePlan`].
/// * `occurs_spec` - Optional `(count, span)` from `ScreenClauseAst::Occurs`.
/// * `env` - Mutable [`ScreenSubtreeWalkEnv`] cursor tracker.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn expand_screen_node_occurs(
    base_node: HirScreenNodePlan,
    occurs_spec: Option<(u32, SourceSpan)>,
    env: &mut ScreenSubtreeWalkEnv<'_>,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirScreenNodePlan {
    let Some((count, occ_sp)) = occurs_spec else {
        return base_node;
    };
    if count <= 1 {
        let mut single = base_node;
        bind_screen_node_occurrence(&mut single, 1, occ_sp, ctx);
        return single;
    }
    let mut reps = Vec::with_capacity(count as usize);
    for idx_1based in 1..=count {
        let mut clone_node = base_node.clone();
        bind_screen_node_occurrence(&mut clone_node, idx_1based, occ_sp, ctx);
        if idx_1based >= 2 {
            match &clone_node {
                HirScreenNodePlan::Field(f) => {
                    advance_static_cursor_on_entry(
                        &f.line,
                        &f.col,
                        &mut env.cur_row,
                        &mut env.cur_col,
                    );
                    env.cur_col = env
                        .cur_col
                        .saturating_add(binding_display_width(&f.binding));
                }
                HirScreenNodePlan::Group(g) => {
                    advance_static_cursor_on_entry(
                        &g.line,
                        &g.col,
                        &mut env.cur_row,
                        &mut env.cur_col,
                    );
                }
            }
        }
        reps.push(clone_node);
    }
    let grp_name = match &base_node {
        HirScreenNodePlan::Field(f) => f.name.clone(),
        HirScreenNodePlan::Group(g) => g.name.clone(),
    };
    HirScreenNodePlan::Group(Box::new(HirScreenGroupPlan {
        name: grp_name,
        line: HirScreenCoordSpec::Omitted,
        col: HirScreenCoordSpec::Omitted,
        attr_bits: 0,
        fg_color: HirScreenColorSpec::Default,
        bg_color: HirScreenColorSpec::Default,
        children: reps,
    }))
}

/// Appends 1-based subscript `occ_1based` onto any unsubscripted table [`HirPlace`] inside `node`.
///
/// # Arguments
///
/// * `node` - Screen node updated in place.
/// * `occ_1based` - 1-based occurrence index (`1..=count`).
/// * `span` - `OCCURS` clause span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn bind_screen_node_occurrence(
    node: &mut HirScreenNodePlan,
    occ_1based: u32,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match node {
        HirScreenNodePlan::Group(g) => {
            for ch in &mut g.children {
                bind_screen_node_occurrence(ch, occ_1based, span, ctx);
            }
        }
        HirScreenNodePlan::Field(f) => {
            let sub_sym = ctx
                .interner
                .intern(&occ_1based.to_string())
                .unwrap_or(ctx.unit_name);
            let sub_expr = HirExpr::Const {
                value: HirConstValue::Decimal {
                    text: sub_sym,
                    scale: ScaleFactor::ZERO,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
                span,
            };
            let attach = |pl: &mut HirPlace| {
                for it in ctx
                    .layout
                    .items
                    .iter()
                    .skip(pl.item.as_u32() as usize)
                    .take(1)
                {
                    if let Some(dim) = it.dimensions.get(pl.subscripts.len()) {
                        pl.subscripts
                            .push((sub_expr.clone(), dim.element_byte_stride));
                    }
                }
            };
            match &mut f.binding {
                HirScreenBindingPlan::UsingPlace { target, .. } => attach(target),
                HirScreenBindingPlan::ToPlace { dst, .. } => attach(dst),
                HirScreenBindingPlan::FromAndTo { src, dst, .. } => {
                    if let HirExpr::Place(pl) = src {
                        attach(pl);
                    }
                    attach(dst);
                }
                HirScreenBindingPlan::FromExpr { src, .. } => {
                    if let HirExpr::Place(pl) = src {
                        attach(pl);
                    }
                }
                HirScreenBindingPlan::None
                | HirScreenBindingPlan::StaticValue(_)
                | HirScreenBindingPlan::FigurativeAll { .. } => {}
            }
        }
    }
}

/// Anchors a subordinate screen node at its statically resolved `(row, col)` with inherited parent attributes.
///
/// # Arguments
///
/// * `node` - Subordinate [`HirScreenNodePlan`] to clone as a standalone plan root.
/// * `inherited_attrs` - Inherited parent `ATTR_*` bitmask.
/// * `row` - Statically resolved 1-based starting row.
/// * `col` - Statically resolved 1-based starting column.
pub(super) fn anchor_subordinate_node(
    node: &HirScreenNodePlan,
    inherited_attrs: u32,
    row: u16,
    col: u16,
) -> HirScreenNodePlan {
    match node {
        HirScreenNodePlan::Field(f) => {
            let mut copy = f.clone();
            copy.line = HirScreenCoordSpec::Absolute(row.max(1));
            copy.col = HirScreenCoordSpec::Absolute(col.max(1));
            copy.attr_bits |= inherited_attrs;
            HirScreenNodePlan::Field(copy)
        }
        HirScreenNodePlan::Group(g) => {
            let mut copy = g.clone();
            copy.line = HirScreenCoordSpec::Absolute(row.max(1));
            copy.col = HirScreenCoordSpec::Absolute(col.max(1));
            copy.attr_bits |= inherited_attrs;
            HirScreenNodePlan::Group(copy)
        }
    }
}

/// Updates compile-time `(cur_row, cur_col)` cursor estimate across sibling screen items.
///
/// # Arguments
///
/// * `line` - Lowered `LINE` coordinate specification.
/// * `col` - Lowered `COLUMN` coordinate specification.
/// * `cur_row` - Mutable 1-based row estimate.
/// * `cur_col` - Mutable 1-based column estimate.
pub(super) fn advance_static_cursor_on_entry(
    line: &HirScreenCoordSpec,
    col: &HirScreenCoordSpec,
    cur_row: &mut u16,
    cur_col: &mut u16,
) {
    let row_changed = match *line {
        HirScreenCoordSpec::Omitted
        | HirScreenCoordSpec::Absolute(0)
        | HirScreenCoordSpec::Dynamic(_)
        | HirScreenCoordSpec::DynamicPlus(_)
        | HirScreenCoordSpec::DynamicMinus(_) => false,
        HirScreenCoordSpec::Absolute(r) => {
            *cur_row = r;
            true
        }
        HirScreenCoordSpec::Plus(d) => {
            *cur_row = cur_row.saturating_add(d.max(1));
            true
        }
        HirScreenCoordSpec::Minus(d) => {
            *cur_row = cur_row.saturating_sub(d.max(1)).max(1);
            true
        }
    };
    match *col {
        HirScreenCoordSpec::Omitted => {
            if row_changed {
                *cur_col = 1;
            }
        }
        HirScreenCoordSpec::Absolute(0)
        | HirScreenCoordSpec::Dynamic(_)
        | HirScreenCoordSpec::DynamicPlus(_)
        | HirScreenCoordSpec::DynamicMinus(_) => {}
        HirScreenCoordSpec::Absolute(c) => *cur_col = c,
        HirScreenCoordSpec::Plus(d) => {
            *cur_col = if row_changed {
                1_u16.saturating_add(d)
            } else {
                cur_col.saturating_add(d.saturating_sub(1))
            };
        }
        HirScreenCoordSpec::Minus(d) => {
            *cur_col = cur_col.saturating_sub(d).max(1);
        }
    }
}

/// Unpacks, deduplicates, conflict-checks, and lowers a slice of [`ScreenClauseAst`]s.
///
/// # Arguments
///
/// * `entry` - `SCREEN SECTION` entry whose clauses are unpacked.
/// * `in_screen_section` - `true` when validating a `SCREEN SECTION` entry rather than procedural I/O.
/// * `pic_ctx` - Active [`PictureContext`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn unpack_and_validate_entry_clauses(
    entry: &ScreenEntry,
    in_screen_section: bool,
    pic_ctx: PictureContext,
    ctx: &mut UnitLowerCtx<'_>,
) -> UnpackedScreenClauses {
    unpack_screen_clause_slice(&entry.clauses, in_screen_section, pic_ctx, ctx)
}

/// Applies coordinate, data-binding, and `PICTURE` [`ScreenClauseAst`] variants onto `u`.
///
/// # Arguments
///
/// * `cl` - Screen clause AST node.
/// * `in_screen_section` - `true` inside `SCREEN SECTION`.
/// * `u` - Mutable [`UnpackedScreenClauses`] accumulator.
/// * `scan` - Mutable [`ClauseScanState`] tracking deferred `PIC` and conflicts.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn apply_coord_or_data_clause(
    cl: &ScreenClauseAst,
    in_screen_section: bool,
    u: &mut UnpackedScreenClauses,
    scan: &mut ClauseScanState,
    ctx: &mut UnitLowerCtx<'_>,
) -> bool {
    let sp = cl.span();
    match cl {
        ScreenClauseAst::Line(coord) => {
            if u.at_combined.is_some() {
                emit_screen_conflict("cannot specify both `AT` and `LINE`/`COLUMN`", sp, ctx);
            }
            let (spec, is_rel, zero_sp) = lower_screen_coord(coord, in_screen_section, ctx);
            u.line = Some(spec);
            if is_rel {
                u.coord_rel_mask |= REL_COORD_LINE;
            }
            u.line_is_zero_const = zero_sp;
        }
        ScreenClauseAst::Column(coord) => {
            if u.at_combined.is_some() {
                emit_screen_conflict("cannot specify both `AT` and `LINE`/`COLUMN`", sp, ctx);
            }
            let (spec, is_rel, zero_sp) = lower_screen_coord(coord, in_screen_section, ctx);
            u.col = Some(spec);
            if is_rel {
                u.coord_rel_mask |= REL_COORD_COL;
            }
            u.col_is_zero_const = zero_sp;
        }
        ScreenClauseAst::At {
            expr,
            post_span,
            span,
        } => {
            if u.line.is_some() || u.col.is_some() {
                emit_screen_conflict(
                    "cannot specify both `AT` screen-location and `LINE` or `COLUMN`",
                    *span,
                    ctx,
                );
            }
            if let Some((at_e, digits)) = validate_and_lower_at_expr(expr, *post_span, *span, ctx) {
                u.at_combined = Some((at_e, digits, *span));
            }
        }
        ScreenClauseAst::MsPosition { line, col, span } => {
            u.has_ms_pos = Some(*span);
            u.line = line.as_ref().map(|le| {
                let (he, _) = lower_expr_with_cat(le, ctx);
                expr_to_coord_spec(he, ScreenCoordDirAst::Absolute, ctx.interner)
            });
            u.col = col.as_ref().map(|ce| {
                let (he, _) = lower_expr_with_cat(ce, ctx);
                expr_to_coord_spec(he, ScreenCoordDirAst::Absolute, ctx.interner)
            });
        }
        ScreenClauseAst::Picture { raw, span } => {
            scan.raw_pic_pair = Some((*raw, *span));
        }
        _ => return apply_data_binding_clause(cl, u, scan.has_occurs_clause, ctx),
    }
    true
}

/// Applies `VALUE`, `FROM`, `TO`, and `USING` [`ScreenClauseAst`] variants onto `u`.
///
/// # Arguments
///
/// * `cl` - Screen clause AST node.
/// * `u` - Mutable [`UnpackedScreenClauses`] accumulator.
/// * `has_occurs_clause` - `true` when the owning screen entry declares `OCCURS`.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn apply_data_binding_clause(
    cl: &ScreenClauseAst,
    u: &mut UnpackedScreenClauses,
    has_occurs_clause: bool,
    ctx: &mut UnitLowerCtx<'_>,
) -> bool {
    match cl {
        ScreenClauseAst::Value {
            atom,
            implicit_keyword,
            span,
        } => {
            if *implicit_keyword && ctx.dialect.screen_section_rules == ScreenSectionRules::Std {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0003Syntax,
                    Some(*span),
                    String::from("missing `VALUE` keyword before literal in `SCREEN SECTION`"),
                ));
            }
            u.value_atom = Some((atom.clone(), *implicit_keyword, *span));
        }
        ScreenClauseAst::From { expr, span } => {
            let is_dummy_reserved = matches!(
                expr,
                Expr::Data(d) if ctx.interner.resolve_canonical(d.name.base).ok() == Some("__INVALID_RESERVED_FROM")
            );
            if !is_dummy_reserved {
                let inferred_w = infer_from_expr_width(expr, ctx);
                let he = if has_occurs_clause
                    && let Expr::Data(dref) = expr
                    && dref.subscripts.is_empty()
                    && let Some(pl) = resolve_place_allow_table(dref, ctx)
                {
                    HirExpr::Place(pl)
                } else {
                    lower_expr_with_cat(expr, ctx).0
                };
                u.from_expr = Some((he, inferred_w, *span));
            }
        }
        ScreenClauseAst::To { target, span } => {
            if ctx.interner.resolve_canonical(target.name.base).ok()
                != Some("__INVALID_RESERVED_TARGET")
            {
                let resolved = if has_occurs_clause && target.subscripts.is_empty() {
                    resolve_place_allow_table(target, ctx)
                } else {
                    resolve_place(target, ctx)
                };
                if let Some(pl) = resolved {
                    u.to_place = Some((pl, *span));
                }
            }
        }
        ScreenClauseAst::Using { target, span } => {
            if ctx.interner.resolve_canonical(target.name.base).ok()
                != Some("__INVALID_RESERVED_TARGET")
            {
                let resolved = if has_occurs_clause && target.subscripts.is_empty() {
                    resolve_place_allow_table(target, ctx)
                } else {
                    resolve_place(target, ctx)
                };
                if let Some(pl) = resolved {
                    u.using_place = Some((pl, *span));
                }
            }
        }
        _ => return false,
    }
    true
}

/// Records `OCCURS` bounds on `u` and emits the `cobc`-flavor unimplemented warning when applicable.
///
/// # Arguments
///
/// * `occ` - Parsed [`coblang_syntax::ast::OccursClause`].
/// * `u` - Mutable [`UnpackedScreenClauses`] accumulator.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn apply_screen_occurs_clause(
    occ: &coblang_syntax::ast::OccursClause,
    u: &mut UnpackedScreenClauses,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let count = match occ.max {
        coblang_syntax::ast::OccursUpperBound::Bounded(n) => n,
        coblang_syntax::ast::OccursUpperBound::Unbounded => occ.min,
    }
    .max(1);
    u.occurs_spec = Some((count, occ.span));
    if ctx.dialect.is_cobc_flavor() {
        emit_warn(occ.span, "`OCCURS` on screen items is not implemented", ctx);
    }
}

/// Applies visual, cursor, attribute, and erasure [`ScreenClauseAst`] variants onto `u` and `scan`.
///
/// # Arguments
///
/// * `cl` - Screen clause AST node.
/// * `in_screen_section` - `true` for `SCREEN SECTION` items, `false` for extended statement I/O.
/// * `u` - Mutable [`UnpackedScreenClauses`] accumulator.
/// * `scan` - Mutable [`ClauseScanState`] tracking update/scroll conflicts.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn apply_visual_or_runtime_clause(
    cl: &ScreenClauseAst,
    in_screen_section: bool,
    u: &mut UnpackedScreenClauses,
    scan: &mut ClauseScanState,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match cl {
        ScreenClauseAst::Usage { usage, span } => {
            if !matches!(
                usage,
                UsageKind::Display | UsageKind::Display1 | UsageKind::National | UsageKind::Utf8
            ) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(*span),
                    String::from(
                        "only `DISPLAY`, `DISPLAY-1`, `NATIONAL`, or `UTF-8` usage is permitted in `SCREEN SECTION`",
                    ),
                ));
            }
        }
        ScreenClauseAst::Sign { sign, span } => u.sign = Some((*sign, *span)),
        ScreenClauseAst::BlankWhenZero(s) => {
            u.has_bwz = Some(*s);
            u.attr_bits |= ATTR_BLANK_WHEN_ZERO;
        }
        ScreenClauseAst::Justified(s) => {
            u.has_just = Some(*s);
            u.attr_bits |= ATTR_JUSTIFIED_RIGHT;
        }
        ScreenClauseAst::Occurs(occ) => apply_screen_occurs_clause(occ, u, ctx),
        ScreenClauseAst::BlankScreen(s) => {
            if (u.attr_bits & ATTR_BLANK_LINE) != 0 {
                emit_screen_conflict(
                    "cannot specify both `BLANK SCREEN` and `BLANK LINE`",
                    *s,
                    ctx,
                );
            }
            u.attr_bits |= ATTR_BLANK_SCREEN;
            u.has_with_ext_clause = true;
        }
        ScreenClauseAst::BlankLine(s) => {
            if (u.attr_bits & ATTR_BLANK_SCREEN) != 0 {
                emit_screen_conflict(
                    "cannot specify both `BLANK LINE` and `BLANK SCREEN`",
                    *s,
                    ctx,
                );
            }
            u.attr_bits |= ATTR_BLANK_LINE;
            u.has_with_ext_clause = true;
        }
        ScreenClauseAst::EraseEol(s) => {
            if (u.attr_bits & ATTR_ERASE_EOS) != 0 {
                emit_screen_conflict("cannot specify both `ERASE EOL` and `ERASE EOS`", *s, ctx);
            }
            u.attr_bits |= ATTR_ERASE_EOL;
            u.has_with_ext_clause = true;
        }
        ScreenClauseAst::EraseEos(s) => {
            if (u.attr_bits & ATTR_ERASE_EOL) != 0 {
                emit_screen_conflict("cannot specify both `ERASE EOS` and `ERASE EOL`", *s, ctx);
            }
            u.attr_bits |= ATTR_ERASE_EOS;
            u.has_with_ext_clause = true;
        }
        ScreenClauseAst::Highlight(s) => {
            if (u.attr_bits & ATTR_LOWLIGHT) != 0 {
                emit_screen_conflict("cannot specify both `HIGHLIGHT` and `LOWLIGHT`", *s, ctx);
            }
            u.attr_bits |= ATTR_HIGHLIGHT;
            u.has_with_ext_clause = true;
        }
        ScreenClauseAst::Lowlight(s) => {
            if (u.attr_bits & ATTR_HIGHLIGHT) != 0 {
                emit_screen_conflict("cannot specify both `LOWLIGHT` and `HIGHLIGHT`", *s, ctx);
            }
            u.attr_bits |= ATTR_LOWLIGHT;
            u.has_with_ext_clause = true;
        }
        ScreenClauseAst::Auto(s) => {
            if u.tab_presence == ScreenTabPresence::Present {
                emit_screen_conflict("cannot specify both `AUTO` and `TAB`", *s, ctx);
            }
            u.attr_bits |= ATTR_AUTO;
            u.has_with_ext_clause = true;
        }
        ScreenClauseAst::Tab(s) => {
            reject_vendor_screen_clause_in_strict_std("TAB", *s, ctx);
            if (u.attr_bits & ATTR_AUTO) != 0 {
                emit_screen_conflict("cannot specify both `TAB` and `AUTO`", *s, ctx);
            }
            u.tab_presence = ScreenTabPresence::Present;
            u.has_with_ext_clause = true;
        }
        _ => apply_misc_screen_clause(cl, in_screen_section, u, scan, ctx),
    }
}
