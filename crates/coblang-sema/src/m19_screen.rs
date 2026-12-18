//! Semantic validation, vendor rule enforcement (`gc`/`std`/`acu`/`mf`/`rm`/`xopen`),
//! and HIR lowering for Milestone M19 (`SCREEN SECTION`, extended `DISPLAY`/`ACCEPT`, and `SET ... ATTRIBUTE`).

#![deny(clippy::indexing_slicing)]

use std::collections::{BTreeMap, BTreeSet};

use coblang_common::{
    ByteLength, ByteOffset, DigitCount, ExpansionId, FileId, LevelNumber, ScaleFactor, SourceSpan,
    SymbolId,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DialectConfig, FeatureDisposition, ScreenConflictPolicy,
    ScreenSectionRules, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    BlankZeroSpec, DataCategory, HirConstValue, HirDecimalSign, HirExpr, HirFigurative, HirM19Stmt,
    HirPlace, HirScreenBindingPlan, HirScreenColorSpec, HirScreenCoordSpec, HirScreenDisplayItem,
    HirScreenFieldPlan, HirScreenGroupPlan, HirScreenNodePlan, HirScreenOverrides, HirScreenPlan,
    HirScreenPromptSpec, HirScreenSpecialRegs, HirStmt, HirType, JustifiedSpec, NumericSignSpec,
};
use coblang_syntax::ast::{
    AcceptSource, BlankWhenZeroMode, ConsoleMode, DataDivision, DataEntryName, DisplayAdvancing,
    EnvironmentDivision, EventHandlers, Expr, FigurativeValue, JustificationMode,
    ScreenAcceptStmtAst, ScreenClauseAst, ScreenCoordAst, ScreenCoordDirAst, ScreenDisplayItemAst,
    ScreenDisplayStmtAst, ScreenEntry, SetScreenAttrToggleAst, SignClause, SpecialNamesDataRole,
    UsageKind, ValueAtom,
};

use crate::lower_hir::{
    UnitLowerCtx, lower_event_handlers, lower_expr_with_cat, resolve_place,
    resolve_place_allow_table, simple_place_for_item,
};
use crate::picture::{ElementaryClauses, PictureContext, compile_elementary_type};
use crate::symbols::ResolvedSymbol;

/// Attribute bit `0`: `BLANK SCREEN`.
const ATTR_BLANK_SCREEN: u32 = 1 << 0;
/// Attribute bit `1`: `BLANK LINE`.
const ATTR_BLANK_LINE: u32 = 1 << 1;
/// Attribute bit `2`: `ERASE EOL`.
const ATTR_ERASE_EOL: u32 = 1 << 2;
/// Attribute bit `3`: `ERASE EOS`.
const ATTR_ERASE_EOS: u32 = 1 << 3;
/// Attribute bit `4`: `BELL` / `BEEP`.
const ATTR_BELL: u32 = 1 << 4;
/// Attribute bit `5`: `HIGHLIGHT`.
const ATTR_HIGHLIGHT: u32 = 1 << 5;
/// Attribute bit `6`: `LOWLIGHT`.
const ATTR_LOWLIGHT: u32 = 1 << 6;
/// Attribute bit `7`: `REVERSE-VIDEO`.
const ATTR_REVERSE_VIDEO: u32 = 1 << 7;
/// Attribute bit `8`: `UNDERLINE`.
const ATTR_UNDERLINE: u32 = 1 << 8;
/// Attribute bit `9`: `BLINK`.
const ATTR_BLINK: u32 = 1 << 9;
/// Attribute bit `10`: `LEFTLINE` / `RIGHTLINE`.
const ATTR_LEFTLINE: u32 = 1 << 10;
/// Attribute bit `11`: `OVERLINE`.
const ATTR_OVERLINE: u32 = 1 << 11;
/// Attribute bit `12`: `AUTO` / `AUTO-SKIP`.
const ATTR_AUTO: u32 = 1 << 12;
/// Attribute bit `13`: `SECURE` / `NO-ECHO`.
const ATTR_SECURE: u32 = 1 << 13;
/// Attribute bit `14`: `REQUIRED` / `EMPTY-CHECK`.
const ATTR_REQUIRED: u32 = 1 << 14;
/// Attribute bit `15`: `FULL` / `LENGTH-CHECK`.
const ATTR_FULL: u32 = 1 << 15;
/// Attribute bit `16`: `PROMPT`.
const ATTR_PROMPT: u32 = 1 << 16;
/// Attribute bit `17`: `ZERO-FILL`.
const ATTR_ZERO_FILL: u32 = 1 << 17;
/// Attribute bit `18`: `BLANK WHEN ZERO`.
const ATTR_BLANK_WHEN_ZERO: u32 = 1 << 18;
/// Attribute bit `19`: `JUSTIFIED RIGHT`.
const ATTR_JUSTIFIED_RIGHT: u32 = 1 << 19;
/// Attribute bit `20`: `UPDATE`.
const ATTR_UPDATE: u32 = 1 << 20;
/// Attribute bit `21`: `INITIAL`.
const ATTR_INITIAL: u32 = 1 << 21;
/// Bitmask bit `0` in `UnpackedScreenClauses::coord_rel_mask`: relative `LINE`.
const REL_COORD_LINE: u8 = 1 << 0;
/// Bitmask bit `1` in `UnpackedScreenClauses::coord_rel_mask`: relative `COLUMN`.
const REL_COORD_COL: u8 = 1 << 1;

/// Pre-indexed `SCREEN SECTION` & `CONSOLE IS CRT` lookup catalog for a compilation unit.
#[derive(Debug, Clone, Default)]
pub struct UnitScreenCatalog {
    /// Maps addressable `SCREEN SECTION` item symbol -> `screen_id` in `HirProgram::screen_plans`.
    pub screen_by_sym: BTreeMap<SymbolId, u32>,
    /// `true` when `SPECIAL-NAMES. CONSOLE IS CRT` is active.
    pub console_is_crt: bool,
    /// Non-CRT mnemonic/device symbols declared in `SPECIAL-NAMES` (`SYSERR`, `CONSOLE`, `SYSOUT`, etc.).
    pub non_crt_devices: BTreeSet<SymbolId>,
}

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

/// Resolves `HirScreenSpecialRegs` and validates/lowers all `SCREEN SECTION` entries into [`HirScreenPlan`]s.
///
/// # Arguments
///
/// * `env_div` - Unit `ENVIRONMENT DIVISION`.
/// * `data_div` - Unit `DATA DIVISION`.
/// * `pic_ctx` - Active [`PictureContext`].
/// * `catalog` - Pre-built [`UnitScreenCatalog`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(crate) fn lower_unit_screen_plans(
    env_div: &EnvironmentDivision,
    data_div: &DataDivision,
    pic_ctx: PictureContext,
    catalog: &UnitScreenCatalog,
    ctx: &mut UnitLowerCtx<'_>,
) -> (Vec<HirScreenPlan>, HirScreenSpecialRegs) {
    let special_regs = resolve_screen_special_regs(env_div, ctx);
    let entries = &data_div.screen_section;
    if entries.is_empty() {
        return (Vec::new(), special_regs);
    }

    let mut plans_by_id: BTreeMap<u32, HirScreenPlan> = BTreeMap::new();
    let mut i = 0;
    while let Some(top) = entries.get(i) {
        if matches!(top.level, LevelNumber::Condition88) {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(top.span),
                String::from("level `88` condition-name is not allowed in `SCREEN SECTION`"),
            ));
            i += 1;
            continue;
        }
        let top_lvl = screen_level_u8(top);
        let end = find_screen_subtree_end(entries, i, top_lvl);
        let mut walk_env = ScreenSubtreeWalkEnv {
            pic_ctx,
            cur_row: 1,
            cur_col: 1,
            catalog,
            plans_by_id: &mut plans_by_id,
        };
        let node = lower_screen_subtree(entries, top, i, end, 0, &mut walk_env, ctx);
        if let DataEntryName::Named(sym) = top.name {
            let sid = catalog.screen_by_sym.get(&sym).copied().unwrap_or(0);
            let nm = String::from(ctx.interner.resolve_canonical(sym).unwrap_or("SCREEN"));
            plans_by_id.insert(
                sid,
                HirScreenPlan {
                    screen_id: sid,
                    name: nm,
                    root: node,
                },
            );
        }
        i = end;
    }

    let plans = plans_by_id.into_values().collect();
    (plans, special_regs)
}

/// Resolves `SPECIAL-NAMES. CURSOR IS`, `CRT STATUS IS`, Data Division `IS SPECIAL-NAMES`, and `COB-CRT-STATUS`.
///
/// # Arguments
///
/// * `env_div` - Unit `ENVIRONMENT DIVISION`.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn resolve_screen_special_regs(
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

/// Mutable cursor and plan-registration state threaded down `SCREEN SECTION` hierarchy lowering.
struct ScreenSubtreeWalkEnv<'a> {
    /// Active `DECIMAL-POINT` / currency `PICTURE` context.
    pic_ctx: PictureContext,
    /// Compile-time static 1-based row estimate.
    cur_row: u16,
    /// Compile-time static 1-based column estimate.
    cur_col: u16,
    /// Pre-indexed [`UnitScreenCatalog`].
    catalog: &'a UnitScreenCatalog,
    /// Output map of addressable [`HirScreenPlan`]s keyed by `screen_id`.
    plans_by_id: &'a mut BTreeMap<u32, HirScreenPlan>,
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
fn lower_screen_group_children(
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
fn lower_screen_subtree(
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
fn expand_screen_node_occurs(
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
fn bind_screen_node_occurrence(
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
fn anchor_subordinate_node(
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
fn advance_static_cursor_on_entry(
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

/// Whether the `TAB` clause was specified on a `SCREEN SECTION` or extended I/O item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScreenTabPresence {
    /// `TAB` was not specified.
    Absent,
    /// `TAB` was explicitly specified.
    Present,
}

/// Unpacked clause summary for a single `SCREEN SECTION` or extended I/O item.
struct UnpackedScreenClauses {
    /// Optional lowered `LINE` coordinate.
    line: Option<HirScreenCoordSpec>,
    /// Span of a literal `LINE 0` clause when present.
    line_is_zero_const: Option<SourceSpan>,
    /// Optional lowered `COLUMN` coordinate.
    col: Option<HirScreenCoordSpec>,
    /// Span of a literal `COLUMN 0` clause when present.
    col_is_zero_const: Option<SourceSpan>,
    /// Bitmask of relative coordinates (`REL_COORD_LINE` | `REL_COORD_COL`).
    coord_rel_mask: u8,
    /// Optional compact `AT expr` (`(expr, digit_count, span)`).
    at_combined: Option<(HirExpr, u8, SourceSpan)>,
    /// Span of an MS-COBOL `(line, col)` position clause when present.
    has_ms_pos: Option<SourceSpan>,
    /// Optional compiled `PICTURE` type and clause span.
    pic_ty: Option<(HirType, SourceSpan)>,
    /// Optional `VALUE` literal atom, `implicit_keyword` flag, and span.
    value_atom: Option<(ValueAtom, bool, SourceSpan)>,
    /// Optional `FROM` expression, inferred static width, and span.
    from_expr: Option<(HirExpr, Option<u16>, SourceSpan)>,
    /// Optional `TO` target place and span.
    to_place: Option<(HirPlace, SourceSpan)>,
    /// Optional `USING` target place and span.
    using_place: Option<(HirPlace, SourceSpan)>,
    /// Optional `SIGN` clause and span.
    sign: Option<(SignClause, SourceSpan)>,
    /// Span of `BLANK WHEN ZERO` when present.
    has_bwz: Option<SourceSpan>,
    /// Span of `JUSTIFIED` when present.
    has_just: Option<SourceSpan>,
    /// Optional `(occurrence_count, span)` of `OCCURS` when present.
    occurs_spec: Option<(u32, SourceSpan)>,
    /// Bitmask of active `ATTR_*` flags.
    attr_bits: u32,
    /// `true` when explicit `NO UPDATE` overrides default `UPDATE`.
    force_no_update: bool,
    /// Whether `TAB` was specified.
    tab_presence: ScreenTabPresence,
    /// Foreground color specification.
    fg_color: HirScreenColorSpec,
    /// Background color specification.
    bg_color: HirScreenColorSpec,
    /// `PROMPT` character specification.
    prompt: HirScreenPromptSpec,
    /// Optional dynamic `SIZE` expression.
    size_expr: Option<HirExpr>,
    /// Optional `TIME-OUT` / `BEFORE TIME` expression.
    timeout_expr: Option<HirExpr>,
    /// Millisecond scale factor for `timeout_expr`.
    timeout_scale_ms: u32,
    /// Optional writable `CURSOR` offset place.
    cursor_offset_place: Option<HirPlace>,
    /// Optional read-only `CURSOR` offset expression.
    cursor_offset_expr: Option<HirExpr>,
    /// Optional signed `SCROLL` line count expression.
    scroll_lines: Option<HirExpr>,
    /// `true` when any extended `WITH`/attribute clause appeared on the item.
    has_with_ext_clause: bool,
}

/// Duplicate/conflict state accumulated while scanning a slice of [`ScreenClauseAst`]s.
#[derive(Default)]
struct ClauseScanState {
    /// Previously seen `SCROLL UP` (`Some(false)`) or `SCROLL DOWN` (`Some(true)`).
    seen_scroll_down: Option<bool>,
    /// Previously seen `UPDATE` (`Some(true)`) or `NO UPDATE` (`Some(false)`).
    seen_update: Option<bool>,
    /// Deferred raw `PIC` symbol and span compiled after `SIGN`/`JUSTIFIED`/`BLANK WHEN ZERO`.
    raw_pic_pair: Option<(SymbolId, SourceSpan)>,
    /// `true` when the clause slice contains an `OCCURS` clause (enabling unsubscripted table bindings).
    has_occurs_clause: bool,
}

/// Unpacks, deduplicates, conflict-checks, and lowers a slice of [`ScreenClauseAst`]s.
///
/// # Arguments
///
/// * `entry` - `SCREEN SECTION` entry whose clauses are unpacked.
/// * `in_screen_section` - `true` when validating a `SCREEN SECTION` entry rather than procedural I/O.
/// * `pic_ctx` - Active [`PictureContext`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn unpack_and_validate_entry_clauses(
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
fn apply_coord_or_data_clause(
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
fn apply_data_binding_clause(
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
fn apply_screen_occurs_clause(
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
fn apply_visual_or_runtime_clause(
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

/// Applies simple toggle flags, colors, prompt, update, scroll, timeout, and cursor clauses onto `u`.
///
/// # Arguments
///
/// * `cl` - Screen clause AST node.
/// * `in_screen_section` - `true` inside `SCREEN SECTION`.
/// * `u` - Mutable [`UnpackedScreenClauses`] accumulator.
/// * `scan` - Mutable [`ClauseScanState`] tracking update/scroll conflicts.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn apply_misc_screen_clause(
    cl: &ScreenClauseAst,
    in_screen_section: bool,
    u: &mut UnpackedScreenClauses,
    scan: &mut ClauseScanState,
    ctx: &mut UnitLowerCtx<'_>,
) {
    u.has_with_ext_clause = true;
    match cl {
        ScreenClauseAst::Bell(_) => u.attr_bits |= ATTR_BELL,
        ScreenClauseAst::Blink(_) => u.attr_bits |= ATTR_BLINK,
        ScreenClauseAst::ReverseVideo(_) => u.attr_bits |= ATTR_REVERSE_VIDEO,
        ScreenClauseAst::Underline(_) => u.attr_bits |= ATTR_UNDERLINE,
        ScreenClauseAst::Overline(_) => u.attr_bits |= ATTR_OVERLINE,
        ScreenClauseAst::Leftline(_) | ScreenClauseAst::Rightline(_) => {
            u.attr_bits |= ATTR_LEFTLINE;
        }
        ScreenClauseAst::Grid(s) => emit_warn(*s, "`GRID` is not implemented", ctx),
        ScreenClauseAst::Secure(_) => u.attr_bits |= ATTR_SECURE,
        ScreenClauseAst::Required(_) => u.attr_bits |= ATTR_REQUIRED,
        ScreenClauseAst::Full(_) => u.attr_bits |= ATTR_FULL,
        ScreenClauseAst::ZeroFill(_) => u.attr_bits |= ATTR_ZERO_FILL,
        ScreenClauseAst::Initial(_) => u.attr_bits |= ATTR_INITIAL,
        ScreenClauseAst::Prompt { char_expr, span } => {
            reject_vendor_screen_clause_in_strict_std("PROMPT", *span, ctx);
            u.attr_bits |= ATTR_PROMPT;
            u.prompt = lower_prompt_spec(char_expr.as_ref(), ctx);
        }
        ScreenClauseAst::Update { enabled, span } => {
            if scan.seen_update == Some(!*enabled) {
                let msg = if *enabled {
                    "cannot specify both `UPDATE` and `NO UPDATE`"
                } else {
                    "cannot specify both `NO UPDATE` and `UPDATE`"
                };
                emit_screen_conflict(msg, *span, ctx);
            }
            scan.seen_update = Some(*enabled);
            if *enabled {
                u.attr_bits |= ATTR_UPDATE;
            } else {
                u.force_no_update = true;
                u.attr_bits &= !ATTR_UPDATE;
            }
        }
        ScreenClauseAst::Size { expr, .. } => u.size_expr = Some(lower_expr_with_cat(expr, ctx).0),
        ScreenClauseAst::ForegroundColor { expr, .. } => u.fg_color = lower_color_spec(expr, ctx),
        ScreenClauseAst::BackgroundColor { expr, .. } => u.bg_color = lower_color_spec(expr, ctx),
        ScreenClauseAst::Color { expr, span } => {
            reject_vendor_screen_clause_in_strict_std("COLOR", *span, ctx);
            let comb = lower_expr_with_cat(expr, ctx).0;
            if u.fg_color == HirScreenColorSpec::Default {
                u.fg_color = HirScreenColorSpec::CombinedBitmask(comb.clone());
            }
            if u.bg_color == HirScreenColorSpec::Default {
                u.bg_color = HirScreenColorSpec::CombinedBitmask(comb);
            }
        }
        ScreenClauseAst::Control { expr, span } => {
            reject_vendor_screen_clause_in_strict_std("CONTROL", *span, ctx);
            let _ignored = lower_expr_with_cat(expr, ctx);
        }
        ScreenClauseAst::Conversion(s) if !in_screen_section => {
            emit_warn(*s, "`WITH CONVERSION` is not implemented", ctx);
        }
        _ => apply_scroll_timeout_or_cursor_clause(cl, u, scan, ctx),
    }
}

/// Applies `SCROLL`, `TIME-OUT`, and `CURSOR` [`ScreenClauseAst`] variants onto `u`.
///
/// # Arguments
///
/// * `cl` - Screen clause AST node.
/// * `u` - Mutable [`UnpackedScreenClauses`] accumulator.
/// * `scan` - Mutable [`ClauseScanState`] tracking scroll conflicts.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn apply_scroll_timeout_or_cursor_clause(
    cl: &ScreenClauseAst,
    u: &mut UnpackedScreenClauses,
    scan: &mut ClauseScanState,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match cl {
        ScreenClauseAst::Scroll { down, lines, span } => {
            if scan.seen_scroll_down == Some(!*down) {
                let msg = if *down {
                    "cannot specify both `SCROLL DOWN` and `SCROLL UP`"
                } else {
                    "cannot specify both `SCROLL UP` and `SCROLL DOWN`"
                };
                emit_screen_conflict(msg, *span, ctx);
            }
            scan.seen_scroll_down = Some(*down);
            let base_e = if let Some(le) = lines {
                lower_expr_with_cat(le, ctx).0
            } else {
                HirExpr::Const {
                    value: HirConstValue::Decimal {
                        text: ctx.builtins_get("1"),
                        scale: ScaleFactor::ZERO,
                        sign: HirDecimalSign::UnsignedOrEmbedded,
                    },
                    span: *span,
                }
            };
            u.scroll_lines = Some(if *down {
                HirExpr::Neg(Box::new(base_e))
            } else {
                base_e
            });
        }
        ScreenClauseAst::Timeout {
            expr,
            unit_ms,
            span,
        } => {
            reject_vendor_screen_clause_in_strict_std("TIME-OUT", *span, ctx);
            u.timeout_expr = Some(lower_expr_with_cat(expr, ctx).0);
            u.timeout_scale_ms = *unit_ms;
        }
        ScreenClauseAst::CursorOffset { expr, .. } => {
            if let Expr::Data(dref) = expr
                && let Some(pl) = resolve_place(dref, ctx)
            {
                u.cursor_offset_place = Some(pl);
            } else {
                u.cursor_offset_expr = Some(lower_expr_with_cat(expr, ctx).0);
            }
        }
        _ => {}
    }
}

/// Unpacks a slice of [`ScreenClauseAst`]s on either a `ScreenEntry` or extended `DISPLAY`/`ACCEPT`.
///
/// # Arguments
///
/// * `clauses` - Slice of [`ScreenClauseAst`] nodes on the entry or statement item.
/// * `in_screen_section` - `true` when validating a `SCREEN SECTION` entry.
/// * `pic_ctx` - Active [`PictureContext`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn unpack_screen_clause_slice(
    clauses: &[ScreenClauseAst],
    in_screen_section: bool,
    pic_ctx: PictureContext,
    ctx: &mut UnitLowerCtx<'_>,
) -> UnpackedScreenClauses {
    let mut u = UnpackedScreenClauses {
        line: None,
        line_is_zero_const: None,
        col: None,
        col_is_zero_const: None,
        coord_rel_mask: 0,
        at_combined: None,
        has_ms_pos: None,
        pic_ty: None,
        value_atom: None,
        from_expr: None,
        to_place: None,
        using_place: None,
        sign: None,
        has_bwz: None,
        has_just: None,
        occurs_spec: None,
        attr_bits: 0,
        force_no_update: false,
        tab_presence: ScreenTabPresence::Absent,
        fg_color: HirScreenColorSpec::Default,
        bg_color: HirScreenColorSpec::Default,
        prompt: HirScreenPromptSpec::Disabled,
        size_expr: None,
        timeout_expr: None,
        timeout_scale_ms: 1000,
        cursor_offset_place: None,
        cursor_offset_expr: None,
        scroll_lines: None,
        has_with_ext_clause: false,
    };

    let mut seen_tags: BTreeSet<&'static str> = BTreeSet::new();
    let mut scan = ClauseScanState {
        has_occurs_clause: clauses
            .iter()
            .any(|c| matches!(c, ScreenClauseAst::Occurs(_))),
        ..ClauseScanState::default()
    };

    for cl in clauses {
        let sp = cl.span();
        if let Some(dup_tag) = clause_dup_tag(cl)
            && !seen_tags.insert(dup_tag)
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sp),
                format!("duplicate `{dup_tag}` clause"),
            ));
        }
        if !apply_coord_or_data_clause(cl, in_screen_section, &mut u, &mut scan, ctx) {
            apply_visual_or_runtime_clause(cl, in_screen_section, &mut u, &mut scan, ctx);
        }
    }

    if let Some((_, occ_sp)) = u.occurs_spec
        && u.coord_rel_mask == 0
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(occ_sp),
            String::from("relative `LINE`/`COLUMN` clause required with `OCCURS`"),
        ));
    }

    if let Some((pic_sym, pic_sp)) = scan.raw_pic_pair {
        let pic_raw_str = String::from(ctx.interner.resolve_original(pic_sym).unwrap_or("X"));
        let disp_usage = UsageKind::Display;
        let clauses_elem = ElementaryClauses {
            raw_pic: Some((&pic_raw_str, pic_sp)),
            entry_span: pic_sp,
            pic_ctx,
            usage: Some(&disp_usage),
            sign_clause: u.sign.map(|(s, _)| s),
            justified: if u.has_just.is_some() {
                JustificationMode::JustifiedRight
            } else {
                JustificationMode::StandardLeft
            },
            blank_zero: if u.has_bwz.is_some() {
                BlankWhenZeroMode::BlankWhenZero
            } else {
                BlankWhenZeroMode::Normal
            },
        };
        let compiled_ty = compile_elementary_type(&clauses_elem, ctx.dialect, ctx.sink);
        if (u.attr_bits & ATTR_FULL) != 0 && compiled_ty.category() == DataCategory::Numeric {
            emit_warn(
                pic_sp,
                "`FULL` has no effect on unedited numeric items; consider `REQUIRED` or `PIC Z`",
                ctx,
            );
        }
        u.pic_ty = Some((compiled_ty, pic_sp));
    }

    u
}

/// Canonical duplicate-detection key for a [`ScreenClauseAst`].
///
/// # Arguments
///
/// * `cl` - Screen clause AST node to classify.
const fn clause_dup_tag(cl: &ScreenClauseAst) -> Option<&'static str> {
    match cl {
        ScreenClauseAst::Line(_) => Some("LINE"),
        ScreenClauseAst::Column(_) => Some("COLUMN"),
        ScreenClauseAst::At { .. } => Some("AT"),
        ScreenClauseAst::Picture { .. } => Some("PIC"),
        ScreenClauseAst::Value { .. } => Some("VALUE"),
        ScreenClauseAst::From { .. } => Some("FROM"),
        ScreenClauseAst::To { .. } => Some("TO"),
        ScreenClauseAst::Using { .. } => Some("USING"),
        ScreenClauseAst::Usage { .. } => Some("USAGE"),
        ScreenClauseAst::Sign { .. } => Some("SIGN"),
        ScreenClauseAst::BlankWhenZero(_) => Some("BLANK WHEN ZERO"),
        ScreenClauseAst::Justified(_) => Some("JUSTIFIED"),
        ScreenClauseAst::Occurs(_) => Some("OCCURS"),
        ScreenClauseAst::BlankScreen(_) => Some("BLANK SCREEN"),
        ScreenClauseAst::BlankLine(_) => Some("BLANK LINE"),
        ScreenClauseAst::EraseEol(_) => Some("ERASE EOL"),
        ScreenClauseAst::EraseEos(_) => Some("ERASE EOS"),
        ScreenClauseAst::Bell(_) => Some("BELL"),
        ScreenClauseAst::Highlight(_) => Some("HIGHLIGHT"),
        ScreenClauseAst::Lowlight(_) => Some("LOWLIGHT"),
        ScreenClauseAst::Blink(_) => Some("BLINK"),
        ScreenClauseAst::ReverseVideo(_) => Some("REVERSE-VIDEO"),
        ScreenClauseAst::Underline(_) => Some("UNDERLINE"),
        ScreenClauseAst::Overline(_) => Some("OVERLINE"),
        ScreenClauseAst::Leftline(_) => Some("LEFTLINE"),
        ScreenClauseAst::Rightline(_) => Some("RIGHTLINE"),
        ScreenClauseAst::Grid(_) => Some("GRID"),
        ScreenClauseAst::Auto(_) => Some("AUTO"),
        ScreenClauseAst::Tab(_) => Some("TAB"),
        ScreenClauseAst::Secure(_) => Some("SECURE"),
        ScreenClauseAst::Required(_) => Some("REQUIRED"),
        ScreenClauseAst::Full(_) => Some("FULL"),
        ScreenClauseAst::Prompt { .. } => Some("PROMPT"),
        ScreenClauseAst::Update { .. } => Some("UPDATE"),
        ScreenClauseAst::ZeroFill(_) => Some("ZERO-FILL"),
        ScreenClauseAst::Initial(_) => Some("INITIAL"),
        ScreenClauseAst::Size { .. } => Some("SIZE"),
        ScreenClauseAst::ForegroundColor { .. } => Some("FOREGROUND-COLOR"),
        ScreenClauseAst::BackgroundColor { .. } => Some("BACKGROUND-COLOR"),
        ScreenClauseAst::ModeIsBlock(_) => Some("MODE IS BLOCK"),
        ScreenClauseAst::Conversion(_) => Some("CONVERSION"),
        ScreenClauseAst::Timeout { .. } => Some("TIME-OUT"),
        ScreenClauseAst::CursorOffset { .. } => Some("CURSOR"),
        ScreenClauseAst::MsPosition { .. }
        | ScreenClauseAst::Control { .. }
        | ScreenClauseAst::Color { .. }
        | ScreenClauseAst::Scroll { .. } => None,
    }
}

/// Emits a conflicting-clause diagnostic honoring `-frelax-syntax-checks` (`Error` vs `Warning`).
///
/// # Arguments
///
/// * `msg` - Diagnostic message text.
/// * `span` - Offending clause span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn emit_screen_conflict(msg: &str, span: SourceSpan, ctx: &mut UnitLowerCtx<'_>) {
    match ctx.dialect.screen_conflict_policy {
        ScreenConflictPolicy::StrictError => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                String::from(msg),
            ));
        }
        ScreenConflictPolicy::RelaxedWarning => {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Redefinition,
                Some(span),
                String::from(msg),
            ));
        }
    }
}

/// Bitflag constants summarizing elementary screen item clauses for vendor rule checks.
const FACT_PIC: u16 = 1 << 0;
/// Fact flag: `VALUE` clause present.
const FACT_VAL: u16 = 1 << 1;
/// Fact flag: `VALUE` atom is numeric (`Integer` or `Decimal`).
const FACT_VAL_NUM: u16 = 1 << 2;
/// Fact flag: `VALUE` atom is a figurative constant.
const FACT_VAL_FIG: u16 = 1 << 3;
/// Fact flag: `FROM`, `TO`, or `USING` clause present.
const FACT_DATA_BINDING: u16 = 1 << 4;
/// Fact flag: `TO` or `USING` writable target present.
const FACT_WRITABLE_TARGET: u16 = 1 << 5;
/// Fact flag: `TO` clause present.
const FACT_TO_ONLY: u16 = 1 << 6;
/// Fact flag: `BELL` clause present.
const FACT_BELL: u16 = 1 << 7;
/// Fact flag: `BLANK SCREEN` or `BLANK LINE` present.
const FACT_BLANK: u16 = 1 << 8;
/// Fact flag: `ERASE EOL` or `ERASE EOS` present.
const FACT_ERASE: u16 = 1 << 9;
/// Fact flag: `LINE` or `COLUMN` present.
const FACT_LINE_OR_COL: u16 = 1 << 10;
/// Fact flag: implied `PIC` width can be inferred from data binding.
const FACT_IMPLIED_PIC_OK: u16 = 1 << 11;

/// Validates ISO `Std` elementary screen item rules.
///
/// # Arguments
///
/// * `sp` - Entry source span.
/// * `name` - Entry display name.
/// * `facts` - Packed `FACT_*` summary bitmask.
/// * `eff_attrs` - Effective `ATTR_*` bitmask including inherited attributes.
/// * `u` - Unpacked elementary [`UnpackedScreenClauses`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn validate_std_rules(
    sp: SourceSpan,
    name: &str,
    facts: u16,
    eff_attrs: u32,
    u: &UnpackedScreenClauses,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let has = |bit: u16| (facts & bit) != 0;
    if !has(FACT_PIC | FACT_DATA_BINDING | FACT_VAL | FACT_BELL | FACT_BLANK | FACT_ERASE) {
        emit_err(
            sp,
            &format!(
                "`{name}` needs a `PIC`, `FROM`, `TO`, `USING`, `VALUE`, `BELL`, `BLANK`, or `ERASE` clause"
            ),
            ctx,
        );
    }
    if has(FACT_PIC) && !has(FACT_DATA_BINDING) && !(has(FACT_VAL) && has(FACT_VAL_NUM)) {
        emit_err(
            sp,
            &format!(
                "`{name}` cannot have `PIC` without `FROM`, `TO`, `USING`, or numeric `VALUE`"
            ),
            ctx,
        );
    }
    if has(FACT_DATA_BINDING) && !has(FACT_PIC) {
        emit_err(
            sp,
            "cannot have `FROM`, `TO`, or `USING` without `PIC`",
            ctx,
        );
    }
    if (eff_attrs & ATTR_FULL) != 0 && u.has_just.is_some() {
        emit_err(sp, "cannot specify both `FULL` and `JUSTIFIED`", ctx);
    }
    if has(FACT_VAL_FIG) {
        emit_err(sp, "`VALUE` may not contain a figurative constant", ctx);
    }
    if has(FACT_VAL) && has(FACT_VAL_NUM) && !has(FACT_PIC) {
        emit_err(sp, "cannot have numeric `VALUE` without `PIC`", ctx);
    }
}

/// Validates `Acu` elementary screen item rules.
///
/// # Arguments
///
/// * `sp` - Entry source span.
/// * `name` - Entry display name.
/// * `facts` - Packed `FACT_*` summary bitmask.
/// * `u` - Unpacked elementary [`UnpackedScreenClauses`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn validate_acu_rules(
    sp: SourceSpan,
    name: &str,
    facts: u16,
    u: &UnpackedScreenClauses,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let has = |bit: u16| (facts & bit) != 0;
    if has(FACT_PIC) && has(FACT_VAL) {
        emit_err(sp, "cannot specify both `PIC` and `VALUE`", ctx);
    }
    if has(FACT_PIC) && !has(FACT_DATA_BINDING) {
        emit_err(
            sp,
            "cannot have `PIC` without `FROM`, `TO`, or `USING`",
            ctx,
        );
    }
    if has(FACT_VAL) && has(FACT_VAL_NUM) {
        emit_err(sp, "`VALUE` item may not be numeric", ctx);
    }
    if has(FACT_DATA_BINDING) && !has(FACT_PIC) {
        emit_warn(
            sp,
            &format!("`{name}` has `FROM`, `TO`, or `USING` without `PIC`; `PIC` will be implied"),
            ctx,
        );
    }
    if u.has_bwz.is_some() && !has(FACT_PIC) {
        emit_err(sp, "cannot have `BLANK WHEN ZERO` without `PIC`", ctx);
    }
    if u.has_just.is_some() && !has(FACT_PIC) {
        emit_err(sp, "cannot have `JUSTIFIED` without `PIC`", ctx);
    }
}

/// Validates `Mf` elementary screen item rules.
///
/// # Arguments
///
/// * `sp` - Entry source span.
/// * `name` - Entry display name.
/// * `facts` - Packed `FACT_*` summary bitmask.
/// * `eff_attrs` - Effective `ATTR_*` bitmask including inherited attributes.
/// * `u` - Unpacked elementary [`UnpackedScreenClauses`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn validate_mf_rules(
    sp: SourceSpan,
    name: &str,
    facts: u16,
    eff_attrs: u32,
    u: &UnpackedScreenClauses,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let has = |bit: u16| (facts & bit) != 0;
    if !has(FACT_PIC | FACT_LINE_OR_COL | FACT_VAL | FACT_BELL | FACT_BLANK) {
        emit_err(
            sp,
            &format!("`{name}` needs a `PIC`, `COL`, `LINE`, `VALUE`, `BELL`, or `BLANK` clause"),
            ctx,
        );
    }
    if has(FACT_PIC) && has(FACT_VAL) {
        emit_err(sp, "cannot specify both `PIC` and `VALUE`", ctx);
    }
    if has(FACT_PIC) && !has(FACT_DATA_BINDING) {
        emit_err(
            sp,
            "cannot have `PIC` without `FROM`, `TO`, or `USING`",
            ctx,
        );
    }
    if has(FACT_VAL) && has(FACT_VAL_NUM) {
        emit_err(sp, "`VALUE` item may not be numeric", ctx);
    }
    if has(FACT_DATA_BINDING) && !has(FACT_PIC) {
        emit_warn(
            sp,
            &format!("`{name}` has `FROM`, `TO`, or `USING` without `PIC`; `PIC` will be implied"),
            ctx,
        );
    }
    if (eff_attrs & (ATTR_AUTO | ATTR_FULL | ATTR_PROMPT | ATTR_REQUIRED | ATTR_SECURE)) != 0
        && !has(FACT_WRITABLE_TARGET)
    {
        emit_err(
            sp,
            "cannot use `AUTO`, `FULL`, `PROMPT`, `REQUIRED`, or `SECURE` on elementary item without `TO` or `USING`",
            ctx,
        );
    }
    if (u.has_bwz.is_some() || u.has_just.is_some() || u.occurs_spec.is_some() || u.sign.is_some())
        && !has(FACT_DATA_BINDING)
    {
        emit_err(
            sp,
            "cannot use `BLANK WHEN ZERO`, `JUSTIFIED`, `OCCURS`, or `SIGN` on item without `FROM`, `TO`, or `USING`",
            ctx,
        );
    }
    if has(FACT_VAL_FIG) {
        emit_err(sp, "`VALUE` may not contain a figurative constant", ctx);
    }
}

/// Validates `Rm` elementary screen item rules.
///
/// # Arguments
///
/// * `sp` - Entry source span.
/// * `facts` - Packed `FACT_*` summary bitmask.
/// * `eff_attrs` - Effective `ATTR_*` bitmask including inherited attributes.
/// * `u` - Unpacked elementary [`UnpackedScreenClauses`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn validate_rm_rules(
    sp: SourceSpan,
    facts: u16,
    eff_attrs: u32,
    u: &UnpackedScreenClauses,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let has = |bit: u16| (facts & bit) != 0;
    if has(FACT_PIC) && has(FACT_VAL) {
        emit_err(sp, "cannot specify both `PIC` and `VALUE`", ctx);
    }
    if has(FACT_PIC) && !has(FACT_DATA_BINDING) {
        emit_err(
            sp,
            "cannot have `PIC` without `FROM`, `TO`, or `USING`",
            ctx,
        );
    }
    if has(FACT_VAL) && has(FACT_VAL_NUM) {
        emit_err(sp, "`VALUE` item may not be numeric", ctx);
    }
    if has(FACT_DATA_BINDING) && !has(FACT_PIC) {
        emit_err(
            sp,
            "cannot have `FROM`, `TO`, or `USING` without `PIC`",
            ctx,
        );
    }
    if (eff_attrs & (ATTR_AUTO | ATTR_FULL | ATTR_REQUIRED | ATTR_SECURE)) != 0
        && !has(FACT_DATA_BINDING)
    {
        emit_err(
            sp,
            "cannot use `AUTO`, `FULL`, `REQUIRED`, or `SECURE` on elementary item without `FROM`, `TO`, or `USING`",
            ctx,
        );
    }
    if (u.has_bwz.is_some() || u.has_just.is_some() || u.sign.is_some())
        && !(has(FACT_DATA_BINDING) && has(FACT_PIC))
    {
        emit_err(
            sp,
            "cannot use `BLANK WHEN ZERO`, `JUSTIFIED`, or `SIGN` without `FROM`, `TO`, or `USING`",
            ctx,
        );
    }
}

/// Validates `Xopen` elementary screen item rules.
///
/// # Arguments
///
/// * `sp` - Entry source span.
/// * `name` - Entry display name.
/// * `facts` - Packed `FACT_*` summary bitmask.
/// * `eff_attrs` - Effective `ATTR_*` bitmask including inherited attributes.
/// * `u` - Unpacked elementary [`UnpackedScreenClauses`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn validate_xopen_rules(
    sp: SourceSpan,
    name: &str,
    facts: u16,
    eff_attrs: u32,
    u: &UnpackedScreenClauses,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let has = |bit: u16| (facts & bit) != 0;
    if !has(FACT_PIC | FACT_LINE_OR_COL | FACT_VAL | FACT_BELL | FACT_BLANK) {
        emit_err(
            sp,
            &format!("`{name}` needs a `PIC`, `COL`, `LINE`, `VALUE`, `BELL`, or `BLANK` clause"),
            ctx,
        );
    }
    if has(FACT_PIC) && has(FACT_VAL) {
        emit_err(sp, "cannot specify both `PIC` and `VALUE`", ctx);
    }
    if has(FACT_PIC) && !has(FACT_DATA_BINDING) {
        emit_err(
            sp,
            "cannot have `PIC` without `FROM`, `TO`, or `USING`",
            ctx,
        );
    }
    if has(FACT_VAL) && has(FACT_VAL_NUM) {
        emit_err(sp, "`VALUE` item may not be numeric", ctx);
    }
    if has(FACT_DATA_BINDING) && !has(FACT_PIC) {
        emit_err(
            sp,
            "cannot have `FROM`, `TO`, or `USING` without `PIC`",
            ctx,
        );
    }
    if (eff_attrs & ATTR_AUTO) != 0 && !has(FACT_DATA_BINDING) {
        emit_err(
            sp,
            "cannot have `AUTO` without `FROM`, `TO`, or `USING`",
            ctx,
        );
    }
    if (eff_attrs & (ATTR_FULL | ATTR_REQUIRED)) != 0 && !has(FACT_WRITABLE_TARGET) {
        emit_err(
            sp,
            "cannot use `FULL` or `REQUIRED` on item without `TO` or `USING`",
            ctx,
        );
    }
    if (eff_attrs & ATTR_FULL) != 0 && u.has_just.is_some() {
        emit_err(sp, "cannot specify both `FULL` and `JUSTIFIED`", ctx);
    }
    if (eff_attrs & ATTR_SECURE) != 0 && !has(FACT_TO_ONLY) {
        emit_err(sp, "`SECURE` must be used with `TO`", ctx);
    }
}

/// Validates `GnuCOBOL` `Gc` elementary screen item rules.
///
/// # Arguments
///
/// * `entry` - Elementary [`ScreenEntry`] AST node.
/// * `name` - Entry display name.
/// * `facts` - Packed `FACT_*` summary bitmask.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn validate_gc_rules(entry: &ScreenEntry, name: &str, facts: u16, ctx: &mut UnitLowerCtx<'_>) {
    let sp = entry.span;
    let has = |bit: u16| (facts & bit) != 0;
    if !has(FACT_DATA_BINDING | FACT_VAL | FACT_BELL | FACT_BLANK | FACT_ERASE | FACT_LINE_OR_COL) {
        emit_warn(sp, &format!("`{name}` does nothing"), ctx);
    }
    if has(FACT_DATA_BINDING) && !has(FACT_PIC) {
        emit_warn(
            sp,
            &format!("`{name}` has `FROM`, `TO`, or `USING` without `PIC`; `PIC` will be implied"),
            ctx,
        );
        if !has(FACT_IMPLIED_PIC_OK) {
            emit_err(sp, &format!("`PICTURE` clause required for `{name}`"), ctx);
        }
    }
    if has(FACT_VAL) && has(FACT_VAL_NUM) && !has(FACT_PIC) {
        emit_warn(
            sp,
            &format!("`{name}` has numeric `VALUE` without `PIC`; `PIC` will be implied"),
            ctx,
        );
    }
}

/// Validates all 6 `-fscreen-section-rules` (`Std`, `Acu`, `Mf`, `Rm`, `Xopen`, `Gc`) on an elementary item.
///
/// # Arguments
///
/// * `entry` - Elementary [`ScreenEntry`] AST node.
/// * `name` - Resolved display name of `entry`.
/// * `u` - Unpacked [`UnpackedScreenClauses`] for `entry`.
/// * `inherited_attrs` - Inherited parent `ATTR_*` bitmask.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn validate_vendor_elementary_rules(
    entry: &ScreenEntry,
    name: &str,
    u: &UnpackedScreenClauses,
    inherited_attrs: u32,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let rules = ctx.dialect.screen_section_rules;
    let eff_attrs = u.attr_bits | inherited_attrs;
    let has_pic = u.pic_ty.is_some();
    let has_data_binding = u.from_expr.is_some() || u.to_place.is_some() || u.using_place.is_some();
    let has_writable_target = u.to_place.is_some() || u.using_place.is_some();
    let implied_pic_ok = if has_data_binding && !has_pic {
        has_writable_target || u.from_expr.as_ref().is_some_and(|(_, w, _)| w.is_some())
    } else {
        true
    };

    let mut facts = 0_u16;
    if has_pic {
        facts |= FACT_PIC;
    }
    if u.value_atom.is_some() {
        facts |= FACT_VAL;
    }
    if u.value_atom
        .as_ref()
        .is_some_and(|(a, _, _)| matches!(a, ValueAtom::Integer(_) | ValueAtom::Decimal { .. }))
    {
        facts |= FACT_VAL_NUM;
    }
    if u.value_atom
        .as_ref()
        .is_some_and(|(a, _, _)| matches!(a, ValueAtom::Figurative(_)))
    {
        facts |= FACT_VAL_FIG;
    }
    if has_data_binding {
        facts |= FACT_DATA_BINDING;
    }
    if has_writable_target {
        facts |= FACT_WRITABLE_TARGET;
    }
    if u.to_place.is_some() {
        facts |= FACT_TO_ONLY;
    }
    if (u.attr_bits & ATTR_BELL) != 0 {
        facts |= FACT_BELL;
    }
    if (u.attr_bits & (ATTR_BLANK_SCREEN | ATTR_BLANK_LINE)) != 0 {
        facts |= FACT_BLANK;
    }
    if (u.attr_bits & (ATTR_ERASE_EOL | ATTR_ERASE_EOS)) != 0 {
        facts |= FACT_ERASE;
    }
    if u.line.is_some() || u.col.is_some() {
        facts |= FACT_LINE_OR_COL;
    }
    if implied_pic_ok {
        facts |= FACT_IMPLIED_PIC_OK;
    }

    match rules {
        ScreenSectionRules::Std => {
            validate_std_rules(entry.span, name, facts, eff_attrs, u, ctx);
        }
        ScreenSectionRules::Acu => {
            validate_acu_rules(entry.span, name, facts, u, ctx);
        }
        ScreenSectionRules::Mf => {
            validate_mf_rules(entry.span, name, facts, eff_attrs, u, ctx);
        }
        ScreenSectionRules::Rm => {
            validate_rm_rules(entry.span, facts, eff_attrs, u, ctx);
        }
        ScreenSectionRules::Xopen => {
            validate_xopen_rules(entry.span, name, facts, eff_attrs, u, ctx);
        }
        ScreenSectionRules::Gc => {
            validate_gc_rules(entry, name, facts, ctx);
        }
    }
}

/// Emits a screen layout error diagnostic.
///
/// # Arguments
///
/// * `sp` - Diagnostic source span.
/// * `msg` - Error message text.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn emit_err(sp: SourceSpan, msg: &str, ctx: &mut UnitLowerCtx<'_>) {
    ctx.sink.emit(Diagnostic::error(
        DiagnosticCode::E0007InvalidLayout,
        Some(sp),
        String::from(msg),
    ));
}

/// Emits `E0009DialectUnconformable` for vendor screen clauses under strict ISO `ScreenSectionRules::Std`.
///
/// # Arguments
///
/// * `clause_kw` - Vendor screen clause keyword (`"COLOR"`, `"CONTROL"`, `"PROMPT"`, `"TAB"`, `"TIME-OUT"`).
/// * `span` - Offending clause span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn reject_vendor_screen_clause_in_strict_std(
    clause_kw: &str,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if ctx.dialect.screen_section_rules == ScreenSectionRules::Std
        && ctx.dialect.is_strict_standard_cobol()
        && !ctx.dialect.is_cobc_flavor()
        && ctx.dialect.explicit_relax_syntax
            != coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(span),
            format!(
                "`{clause_kw}` screen clause does not conform to {}",
                ctx.dialect.base_dialect.display_label()
            ),
        ));
    }
}

/// Emits a screen layout warning diagnostic.
///
/// # Arguments
///
/// * `sp` - Diagnostic source span.
/// * `msg` - Warning message text.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn emit_warn(sp: SourceSpan, msg: &str, ctx: &mut UnitLowerCtx<'_>) {
    ctx.sink.emit(Diagnostic::warning(
        DiagnosticCode::W0006GeneralWarning,
        WarningGroup::Redefinition,
        Some(sp),
        String::from(msg),
    ));
}

/// Infers fixed display width from a `FROM` operand (`DataRef`, string literal, or string `78` constant).
///
/// # Arguments
///
/// * `expr` - `FROM` operand expression AST node.
/// * `ctx` - Shared [`UnitLowerCtx`].
fn infer_from_expr_width(expr: &Expr, ctx: &UnitLowerCtx<'_>) -> Option<u16> {
    match expr {
        Expr::Literal {
            atom: ValueAtom::String { bytes, .. },
            ..
        } => u16::try_from(bytes.len().max(1)).ok(),
        Expr::Data(dref) => ctx
            .symtab
            .resolve_symbol_silent(ctx.scope, dref.name.base, &dref.name.qualifiers)
            .and_then(|res| match res {
                ResolvedSymbol::DataItem(id) => ctx
                    .layout
                    .items
                    .get(id.as_u32() as usize)
                    .and_then(|it| u16::try_from(it.ty.static_byte_size().max(1)).ok()),
                ResolvedSymbol::Constant(HirConstValue::Bytes(bytes)) => {
                    u16::try_from(bytes.len().max(1)).ok()
                }
                _ => None,
            }),
        _ => None,
    }
}

/// Builds [`HirScreenBindingPlan`] for an elementary `SCREEN SECTION` leaf.
///
/// # Arguments
///
/// * `u` - Unpacked [`UnpackedScreenClauses`] for the elementary item.
/// * `dialect` - Active dialect configuration.
/// * `interner` - Symbol interner resolving literals.
fn build_elementary_binding(
    u: &UnpackedScreenClauses,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
) -> HirScreenBindingPlan {
    let default_alpha = |w: u16| HirType::Alphanumeric {
        byte_len: u32::from(w.max(1)),
        justified: if u.has_just.is_some() {
            JustifiedSpec::Right
        } else {
            JustifiedSpec::Left
        },
    };

    if let Some((pl, _)) = &u.using_place {
        let screen_ty = u
            .pic_ty
            .as_ref()
            .map_or_else(|| pl.effective_ty.clone(), |(t, _)| t.clone());
        let width = u16::try_from(screen_ty.static_byte_size().max(1)).unwrap_or(1);
        return HirScreenBindingPlan::UsingPlace {
            target: pl.clone(),
            width,
            screen_ty,
        };
    }
    if let (Some((src, inf_w, _)), Some((dst, _))) = (&u.from_expr, &u.to_place) {
        let screen_ty = u
            .pic_ty
            .as_ref()
            .map_or_else(|| dst.effective_ty.clone(), |(t, _)| t.clone());
        let width = u16::try_from(screen_ty.static_byte_size().max(1))
            .ok()
            .or(*inf_w)
            .unwrap_or(1);
        return HirScreenBindingPlan::FromAndTo {
            src: src.clone(),
            dst: dst.clone(),
            width,
            screen_ty,
        };
    }
    if let Some((src, inf_w, _)) = &u.from_expr {
        let width = u
            .pic_ty
            .as_ref()
            .and_then(|(t, _)| u16::try_from(t.static_byte_size().max(1)).ok())
            .or(*inf_w)
            .unwrap_or(1);
        let screen_ty = u
            .pic_ty
            .as_ref()
            .map_or_else(|| default_alpha(width), |(t, _)| t.clone());
        return HirScreenBindingPlan::FromExpr {
            src: src.clone(),
            width,
            screen_ty,
        };
    }
    if let Some((dst, _)) = &u.to_place {
        let screen_ty = u
            .pic_ty
            .as_ref()
            .map_or_else(|| dst.effective_ty.clone(), |(t, _)| t.clone());
        let width = u16::try_from(screen_ty.static_byte_size().max(1)).unwrap_or(1);
        return HirScreenBindingPlan::ToPlace {
            dst: dst.clone(),
            width,
            screen_ty,
        };
    }
    if let Some((atom, _, _)) = &u.value_atom {
        return build_value_binding(atom, u.pic_ty.as_ref().map(|(t, _)| t), dialect, interner);
    }
    HirScreenBindingPlan::None
}

/// Encodes a `VALUE` atom on a screen item into [`HirScreenBindingPlan`].
///
/// # Arguments
///
/// * `atom` - Parsed `VALUE` literal atom.
/// * `pic_ty` - Optional compiled `PICTURE` type supplying display width.
/// * `dialect` - Active dialect configuration.
/// * `interner` - Symbol interner resolving numeric/identifier atoms.
fn build_value_binding(
    atom: &ValueAtom,
    pic_ty: Option<&HirType>,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
) -> HirScreenBindingPlan {
    let pic_w = pic_ty.and_then(|t| u16::try_from(t.static_byte_size().max(1)).ok());
    match atom {
        ValueAtom::Figurative(FigurativeValue::All(pat)) => HirScreenBindingPlan::FigurativeAll {
            pattern: if pat.is_empty() {
                vec![b' ']
            } else {
                pat.clone()
            },
            width: pic_w.unwrap_or(1),
        },
        ValueAtom::Figurative(fig) => {
            let b = match fig {
                FigurativeValue::Zero => b'0',
                FigurativeValue::Quote => b'"',
                FigurativeValue::LowValue | FigurativeValue::Null => 0x00,
                FigurativeValue::HighValue => 0xFF,
                FigurativeValue::Space | FigurativeValue::All(_) => b' ',
            };
            let w = pic_w.unwrap_or(1);
            HirScreenBindingPlan::StaticValue(vec![b; usize::from(w)])
        }
        ValueAtom::String { bytes, .. } => {
            _ = dialect;
            let mut out = bytes.clone();
            if let Some(w) = pic_w {
                out.resize(usize::from(w), b' ');
            }
            HirScreenBindingPlan::StaticValue(out)
        }
        ValueAtom::Integer(sym) | ValueAtom::Float(sym) | ValueAtom::Identifier(sym) => {
            let raw = interner.resolve_original(*sym).unwrap_or("0");
            let clean = raw.trim_start_matches('+');
            let w = usize::from(
                pic_w.unwrap_or_else(|| u16::try_from(clean.len().max(1)).unwrap_or(1)),
            );
            let padded = format!("{clean:>0w$}");
            HirScreenBindingPlan::StaticValue(padded.into_bytes())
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
            HirScreenBindingPlan::StaticValue(formatted.into_bytes())
        }
    }
}

/// Returns static column width occupied by `binding`.
///
/// # Arguments
///
/// * `binding` - Elementary [`HirScreenBindingPlan`].
fn binding_display_width(binding: &HirScreenBindingPlan) -> u16 {
    match binding {
        HirScreenBindingPlan::None => 0,
        HirScreenBindingPlan::StaticValue(b) => u16::try_from(b.len()).unwrap_or(1),
        HirScreenBindingPlan::FigurativeAll { width, .. }
        | HirScreenBindingPlan::FromExpr { width, .. }
        | HirScreenBindingPlan::ToPlace { width, .. }
        | HirScreenBindingPlan::FromAndTo { width, .. }
        | HirScreenBindingPlan::UsingPlace { width, .. } => *width,
    }
}

// ============================================================================
// Procedural `DISPLAY` / `ACCEPT` / `SET ... ATTRIBUTE` Lowering
// ============================================================================

/// Summary flags accumulated across operands of a single screen `DISPLAY` statement.
#[derive(Default)]
struct DisplayStmtItemFlags {
    /// Bitmask: `1 = screen_item`, `2 = field_item`, `4 = screen_clause`, `8 = non_crt_upon`.
    bits: u8,
}

/// Lowers one [`ScreenDisplayItemAst`] inside a Milestone M19 `DISPLAY` statement.
///
/// # Arguments
///
/// * `item` - AST display item with optional operand, clauses, and `UPON`.
/// * `trailing_upon` - Optional statement-level trailing `UPON` device.
/// * `item_count` - Total number of display items in the statement.
/// * `pic_ctx` - Active [`PictureContext`].
/// * `catalog` - Pre-indexed [`UnitScreenCatalog`].
/// * `flags` - Mutable [`DisplayStmtItemFlags`] tracking mixed-target diagnostics.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn lower_one_m19_display_item(
    item: &ScreenDisplayItemAst,
    trailing_upon: Option<(SymbolId, SourceSpan)>,
    item_count: usize,
    pic_ctx: PictureContext,
    catalog: &UnitScreenCatalog,
    flags: &mut DisplayStmtItemFlags,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirScreenDisplayItem {
    let eff_upon = item.upon.or(trailing_upon);
    let item_non_crt = eff_upon.is_some_and(|(d, _)| is_non_crt_upon(d, catalog, ctx.interner));
    if item_non_crt {
        flags.bits |= 8;
    }
    if !item.clauses.is_empty() {
        flags.bits |= 4;
        if item_non_crt {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0003Syntax,
                Some(item.span),
                String::from("screen clauses may only be used for `DISPLAY` on `CRT`"),
            ));
        }
    }

    let unpacked = unpack_screen_clause_slice(&item.clauses, false, pic_ctx, ctx);
    let overrides = build_hir_overrides(&unpacked);

    if let Some(op) = &item.operand {
        if let Some(sid) = expr_screen_id(op, catalog) {
            flags.bits |= 1;
            if item_non_crt {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0003Syntax,
                    Some(item.span),
                    String::from("screens may only be displayed on `CRT`"),
                ));
            }
            check_accept_display_extensions_on_display(true, item_count, &unpacked, item.span, ctx);
            HirScreenDisplayItem::NamedScreen {
                screen_id: sid,
                overrides,
            }
        } else {
            flags.bits |= 2;
            check_accept_display_extensions_on_display(
                false, item_count, &unpacked, item.span, ctx,
            );
            let (he, _) = lower_expr_with_cat(op, ctx);
            HirScreenDisplayItem::ExtendedField {
                expr: Some(he),
                overrides,
            }
        }
    } else {
        flags.bits |= 2;
        check_accept_display_extensions_on_display(false, item_count, &unpacked, item.span, ctx);
        HirScreenDisplayItem::ExtendedField {
            expr: None,
            overrides,
        }
    }
}

/// Bundled AST inputs for [`try_lower_m19_display_stmt`].
pub(crate) struct ScreenDisplayLowerReq<'a> {
    /// Display operand expressions.
    pub(crate) operands: &'a [Expr],
    /// Optional `UPON` device symbol.
    pub(crate) upon: Option<SymbolId>,
    /// `WITH NO ADVANCING` mode.
    pub(crate) advancing: DisplayAdvancing,
    /// Optional extended screen `DISPLAY` clause AST.
    pub(crate) screen_ext: Option<&'a ScreenDisplayStmtAst>,
    /// `ON EXCEPTION` / `NOT ON EXCEPTION` handlers.
    pub(crate) handlers: &'a EventHandlers,
    /// Statement source span.
    pub(crate) span: SourceSpan,
}

/// Bundled AST inputs for [`try_lower_m19_accept_stmt`].
pub(crate) struct ScreenAcceptLowerReq<'a> {
    /// `ACCEPT` target data or screen reference.
    pub(crate) target: &'a coblang_syntax::ast::DataRef,
    /// `ACCEPT` source classification (`Screen`, `InputDevice`, etc.).
    pub(crate) source: &'a AcceptSource,
    /// Optional extended screen `ACCEPT` clauses.
    pub(crate) screen_ext: Option<&'a ScreenAcceptStmtAst>,
    /// `ON EXCEPTION` / `NOT ON EXCEPTION` handlers.
    pub(crate) handlers: &'a EventHandlers,
    /// Statement source span.
    pub(crate) span: SourceSpan,
}

/// Attempts to lower a `Stmt::Display` as a Milestone M19 screen `DISPLAY`, returning `true` if handled.
///
/// # Arguments
///
/// * `req` - [`ScreenDisplayLowerReq`] AST operands, clauses, and event handlers.
/// * `pic_ctx` - Active [`PictureContext`].
/// * `catalog` - Pre-indexed [`UnitScreenCatalog`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(crate) fn try_lower_m19_display_stmt(
    req: &ScreenDisplayLowerReq<'_>,
    pic_ctx: PictureContext,
    catalog: &UnitScreenCatalog,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) -> bool {
    let &ScreenDisplayLowerReq {
        operands,
        upon,
        advancing,
        screen_ext,
        handlers,
        span,
    } = req;
    let any_screen_sym = operands
        .iter()
        .any(|op| expr_screen_id(op, catalog).is_some());
    let has_screen_clauses = screen_ext.is_some_and(|ext| {
        ext.items.iter().any(|it| {
            !it.clauses.is_empty()
                || it
                    .upon
                    .is_some_and(|(d, _)| is_crt_device_sym(d, ctx.interner))
        }) || ext
            .trailing_upon
            .is_some_and(|(d, _)| is_crt_device_sym(d, ctx.interner))
    });
    let upon_is_non_crt = upon.is_some_and(|u| is_non_crt_upon(u, catalog, ctx.interner));
    let console_crt_active = catalog.console_is_crt && !upon_is_non_crt;

    if !any_screen_sym && !has_screen_clauses && !console_crt_active {
        return false;
    }

    let synth_items: Vec<ScreenDisplayItemAst>;
    let items_slice: &[ScreenDisplayItemAst] = if let Some(ext) = screen_ext {
        &ext.items
    } else {
        synth_items = operands
            .iter()
            .map(|op| ScreenDisplayItemAst {
                operand: Some(op.clone()),
                clauses: Vec::new(),
                upon: None,
                span: op.span(),
            })
            .collect();
        &synth_items
    };
    let trailing_upon = screen_ext.and_then(|e| e.trailing_upon);
    let no_adv_span = screen_ext.and_then(|e| e.no_advancing_span).unwrap_or(span);

    if advancing == DisplayAdvancing::NoAdvancing {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            Some(no_adv_span),
            String::from("cannot specify `NO ADVANCING` in screen `DISPLAY`"),
        ));
    }

    let mut flags = DisplayStmtItemFlags::default();
    let mut lowered_items = Vec::with_capacity(items_slice.len());
    for item in items_slice {
        lowered_items.push(lower_one_m19_display_item(
            item,
            trailing_upon,
            items_slice.len(),
            pic_ctx,
            catalog,
            &mut flags,
            ctx,
        ));
    }

    if (flags.bits & 0x03) == 0x03 {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            Some(span),
            String::from("cannot mix screens and fields in the same `DISPLAY` statement"),
        ));
    } else if (flags.bits & 0x0C) == 0x0C && items_slice.len() > 1 {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            Some(span),
            String::from(
                "ambiguous `DISPLAY`; put items to display on device in separate `DISPLAY`",
            ),
        ));
    }

    let (on_exception, not_on_exception) = lower_event_handlers(handlers, ctx);
    out.push(HirStmt::M19(Box::new(HirM19Stmt::DisplayScreen {
        items: lowered_items,
        on_exception,
        not_on_exception,
        span,
    })));
    true
}

/// Attempts to lower a `Stmt::Accept` as a Milestone M19 screen `ACCEPT`, returning `true` if handled.
///
/// # Arguments
///
/// * `req` - [`ScreenAcceptLowerReq`] AST target, source, clauses, and event handlers.
/// * `pic_ctx` - Active [`PictureContext`].
/// * `catalog` - Pre-indexed [`UnitScreenCatalog`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(crate) fn try_lower_m19_accept_stmt(
    req: &ScreenAcceptLowerReq<'_>,
    pic_ctx: PictureContext,
    catalog: &UnitScreenCatalog,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) -> bool {
    let &ScreenAcceptLowerReq {
        target,
        source,
        screen_ext,
        handlers,
        span,
    } = req;
    let sid_opt = if target.qualifiers_and_subscripts_empty_m19() {
        catalog.lookup_screen(target.name.base)
    } else {
        None
    };
    let is_screen_src = matches!(source, AcceptSource::Screen);
    let is_plain_console = matches!(source, AcceptSource::InputDevice(None));
    let has_ext = screen_ext.is_some();
    let is_crt_console = catalog.console_is_crt && is_plain_console;

    if sid_opt.is_none() && !is_screen_src && !has_ext && !is_crt_console {
        return false;
    }

    let clauses: &[ScreenClauseAst] = screen_ext.map_or(&[], |e| e.clauses.as_slice());
    let unpacked = unpack_screen_clause_slice(clauses, false, pic_ctx, ctx);
    check_accept_display_extensions_on_accept(sid_opt.is_some(), &unpacked, span, ctx);
    let overrides = build_hir_overrides(&unpacked);

    let adhoc_place = if sid_opt.is_none() {
        resolve_place(target, ctx)
    } else {
        None
    };

    let (on_exception, not_on_exception) = lower_event_handlers(handlers, ctx);
    out.push(HirStmt::M19(Box::new(HirM19Stmt::AcceptScreen {
        screen_id: sid_opt,
        adhoc_place,
        overrides: Box::new(overrides),
        on_exception,
        not_on_exception,
        span,
    })));
    true
}

/// Lowers `ACCEPT OMITTED ...` into [`HirStmt::M19`].
///
/// # Arguments
///
/// * `spec` - Parsed `ACCEPT OMITTED` statement AST.
/// * `pic_ctx` - Active [`PictureContext`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(crate) fn lower_m19_accept_omitted(
    spec: &ScreenAcceptStmtAst,
    pic_ctx: PictureContext,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let unpacked = unpack_screen_clause_slice(&spec.clauses, false, pic_ctx, ctx);
    check_accept_display_extensions_on_accept(false, &unpacked, spec.span, ctx);
    let overrides = build_hir_overrides(&unpacked);
    let (on_exception, not_on_exception) = lower_event_handlers(&spec.handlers, ctx);
    out.push(HirStmt::M19(Box::new(HirM19Stmt::AcceptScreen {
        screen_id: None,
        adhoc_place: None,
        overrides: Box::new(overrides),
        on_exception,
        not_on_exception,
        span: spec.span,
    })));
}

/// Lowers `SET screen-name ATTRIBUTE <attr> ON/OFF ...` (`syn_screen/0011`).
///
/// # Arguments
///
/// * `target` - Target screen reference.
/// * `toggles` - Slice of attribute `ON`/`OFF` toggle clauses.
/// * `span` - Statement source span.
/// * `catalog` - Pre-indexed [`UnitScreenCatalog`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(crate) fn lower_m19_set_screen_attributes(
    target: &coblang_syntax::ast::DataRef,
    toggles: &[SetScreenAttrToggleAst],
    span: SourceSpan,
    catalog: &UnitScreenCatalog,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let mut on_bits = 0_u32;
    let mut off_bits = 0_u32;
    let mut touched_bits = 0_u32;

    for tog in toggles {
        let name = ctx.interner.resolve_canonical(tog.attr_name).unwrap_or("");
        let bit = match name {
            "BELL" | "BEEP" => ATTR_BELL,
            "BLINK" => ATTR_BLINK,
            "HIGHLIGHT" => {
                if (touched_bits & ATTR_LOWLIGHT) != 0 {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(tog.span),
                        String::from("cannot specify both `HIGHLIGHT` and `LOWLIGHT`"),
                    ));
                }
                ATTR_HIGHLIGHT
            }
            "LOWLIGHT" => {
                if (touched_bits & ATTR_HIGHLIGHT) != 0 {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(tog.span),
                        String::from("cannot specify both `HIGHLIGHT` and `LOWLIGHT`"),
                    ));
                }
                ATTR_LOWLIGHT
            }
            "REVERSE-VIDEO" | "REVERSED" | "REVERSE" => ATTR_REVERSE_VIDEO,
            "UNDERLINE" => ATTR_UNDERLINE,
            "OVERLINE" => ATTR_OVERLINE,
            "LEFTLINE" => ATTR_LEFTLINE,
            "AUTO" | "AUTO-SKIP" => ATTR_AUTO,
            "SECURE" | "NO-ECHO" => ATTR_SECURE,
            "REQUIRED" | "EMPTY-CHECK" => ATTR_REQUIRED,
            "FULL" | "LENGTH-CHECK" => ATTR_FULL,
            "PROMPT" => ATTR_PROMPT,
            _ => 0,
        };
        touched_bits |= bit;
        if tog.enabled {
            on_bits |= bit;
            off_bits &= !bit;
        } else {
            off_bits |= bit;
            on_bits &= !bit;
        }
    }

    if let Some(sid) = catalog.lookup_screen(target.name.base) {
        out.push(HirStmt::M19(Box::new(HirM19Stmt::SetScreenAttr {
            screen_id: sid,
            on_bits,
            off_bits,
            span,
        })));
    } else {
        let _ignored = resolve_place(target, ctx);
    }
}

// ============================================================================
// Internal Coordinate, `AT`, & `-faccept-display-extensions` Helpers
// ============================================================================

/// Enforces `-faccept-display-extensions` disposition on `DISPLAY` (`syn_screen/0004`).
///
/// # Arguments
///
/// * `is_screen_item` - `true` when the operand names a `SCREEN SECTION` item.
/// * `item_count` - Number of operands in the enclosing `DISPLAY` statement.
/// * `u` - Unpacked [`UnpackedScreenClauses`] on the item.
/// * `span` - Item source span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn check_accept_display_extensions_on_display(
    is_screen_item: bool,
    item_count: usize,
    u: &UnpackedScreenClauses,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some(&disp) = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::AcceptDisplayExtensions)
    else {
        return;
    };
    if disp == FeatureDisposition::Ok {
        return;
    }
    if let Some((_, _, at_sp)) = u.at_combined {
        emit_feature_disp(disp, "`AT` clause used", at_sp, ctx);
    }
    if let Some(z_sp) = u.line_is_zero_const {
        emit_feature_disp(disp, "`LINE 0` used", z_sp, ctx);
    }
    if let Some(z_sp) = u.col_is_zero_const {
        emit_feature_disp(disp, "`COLUMN 0` used", z_sp, ctx);
    }
    let non_std = if is_screen_item {
        item_count > 1 || u.has_with_ext_clause || u.at_combined.is_some() || u.has_ms_pos.is_some()
    } else {
        u.has_ms_pos.is_some()
            || u.line.is_some()
            || u.col.is_some()
            || u.at_combined.is_some()
            || u.has_with_ext_clause
    };
    if non_std {
        emit_feature_disp(disp, "non-standard `DISPLAY` used", span, ctx);
    }
}

/// Enforces `-faccept-display-extensions` disposition on `ACCEPT` (`syn_screen/0004`).
///
/// # Arguments
///
/// * `is_screen_item` - `true` when the target names a `SCREEN SECTION` item.
/// * `u` - Unpacked [`UnpackedScreenClauses`] on the statement.
/// * `span` - Statement source span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn check_accept_display_extensions_on_accept(
    is_screen_item: bool,
    u: &UnpackedScreenClauses,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some(&disp) = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::AcceptDisplayExtensions)
    else {
        return;
    };
    if disp == FeatureDisposition::Ok {
        return;
    }
    if let Some((_, _, at_sp)) = u.at_combined {
        emit_feature_disp(disp, "`AT` clause used", at_sp, ctx);
    }
    if let Some(z_sp) = u.line_is_zero_const {
        emit_feature_disp(disp, "`LINE 0` used", z_sp, ctx);
    }
    if let Some(z_sp) = u.col_is_zero_const {
        emit_feature_disp(disp, "`COLUMN 0` used", z_sp, ctx);
    }
    let non_std = if is_screen_item {
        u.has_with_ext_clause || u.at_combined.is_some() || u.has_ms_pos.is_some()
    } else {
        u.has_ms_pos.is_some()
            || u.line.is_some()
            || u.col.is_some()
            || u.at_combined.is_some()
            || u.has_with_ext_clause
    };
    if non_std {
        emit_feature_disp(disp, "non-standard `ACCEPT` used", span, ctx);
    }
}

/// Emits warning or error according to [`FeatureDisposition`].
///
/// # Arguments
///
/// * `disp` -Configured [`FeatureDisposition`] severity.
/// * `msg` - Diagnostic message text.
/// * `span` - Offending clause source span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn emit_feature_disp(
    disp: FeatureDisposition,
    msg: &str,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match disp {
        FeatureDisposition::Ok | FeatureDisposition::Ignore => {}
        FeatureDisposition::Warning
        | FeatureDisposition::Archaic
        | FeatureDisposition::Obsolete => {
            emit_warn(span, msg, ctx);
        }
        FeatureDisposition::Error | FeatureDisposition::Unconformable => {
            emit_err(span, msg, ctx);
        }
    }
}

/// Validates and lowers a `ScreenCoordAst` (`syn_screen/0004`, `0007`).
///
/// # Arguments
///
/// * `coord` - Parsed `LINE` or `COLUMN` coordinate AST.
/// * `in_screen_section` - `true` inside `SCREEN SECTION`.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn lower_screen_coord(
    coord: &ScreenCoordAst,
    in_screen_section: bool,
    ctx: &mut UnitLowerCtx<'_>,
) -> (HirScreenCoordSpec, bool, Option<SourceSpan>) {
    if in_screen_section && let Some(bad_sp) = coord.malformed_literal {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(bad_sp),
            String::from("unsigned integer value expected in `SCREEN SECTION` `LINE`/`COLUMN`"),
        ));
    }
    let is_rel = coord.dir != ScreenCoordDirAst::Absolute;
    let Some(expr) = &coord.expr else {
        return (HirScreenCoordSpec::Absolute(1), is_rel, None);
    };
    let (he, _) = lower_expr_with_cat(expr, ctx);
    let zero_sp = if !is_rel && is_compile_time_zero_expr(&he, ctx.interner) {
        Some(coord.span)
    } else {
        None
    };
    (
        expr_to_coord_spec(he, coord.dir, ctx.interner),
        is_rel,
        zero_sp,
    )
}

/// Converts a lowered [`HirExpr`] + direction into [`HirScreenCoordSpec`].
///
/// # Arguments
///
/// * `expr` - Lowered coordinate expression.
/// * `dir` - Coordinate direction (`Absolute`, `Plus`, or `Minus`).
/// * `interner` - Symbol interner resolving unsigned integer coordinate literals.
fn expr_to_coord_spec(
    expr: HirExpr,
    dir: ScreenCoordDirAst,
    interner: &SymbolInterner,
) -> HirScreenCoordSpec {
    let static_u16 = match &expr {
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            ..
        } => Some(0_u16),
        HirExpr::Const {
            value:
                HirConstValue::Decimal {
                    text,
                    scale,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
            ..
        } if *scale == ScaleFactor::ZERO => interner
            .resolve_original(*text)
            .ok()
            .and_then(|s| s.parse::<u16>().ok()),
        _ => None,
    };
    if let Some(n) = static_u16 {
        return match dir {
            ScreenCoordDirAst::Absolute => HirScreenCoordSpec::Absolute(n),
            ScreenCoordDirAst::Plus => HirScreenCoordSpec::Plus(n),
            ScreenCoordDirAst::Minus => HirScreenCoordSpec::Minus(n),
        };
    }
    match dir {
        ScreenCoordDirAst::Absolute => HirScreenCoordSpec::Dynamic(expr),
        ScreenCoordDirAst::Plus => HirScreenCoordSpec::DynamicPlus(expr),
        ScreenCoordDirAst::Minus => HirScreenCoordSpec::DynamicMinus(expr),
    }
}

/// Evaluates whether `he` is a compile-time `0` / `ZERO` constant.
///
/// # Arguments
///
/// * `he` - Lowered [`HirExpr`] to inspect.
/// * `interner` - Symbol interner resolving decimal literal digits.
fn is_compile_time_zero_expr(he: &HirExpr, interner: &SymbolInterner) -> bool {
    match he {
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            ..
        } => true,
        HirExpr::Const {
            value: HirConstValue::Decimal { text, .. },
            ..
        } => interner
            .resolve_original(*text)
            .is_ok_and(|s| s.bytes().all(|b| b == b'0')),
        _ => false,
    }
}

/// Validates a data-item [`HirPlace`] operand of `AT <place>` (4 or 6 digits, numeric or group).
///
/// # Arguments
///
/// * `pl` - Resolved [`HirPlace`] operand.
/// * `clause_span` - Enclosing `AT` clause source span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn validate_at_place_operand(
    pl: &HirPlace,
    clause_span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<(HirExpr, u8)> {
    match &pl.effective_ty {
        HirType::ZonedDecimal { digits, .. }
        | HirType::PackedDecimal { digits, .. }
        | HirType::BinaryInt { digits, .. } => {
            let d = digits.get();
            if d == 4 || d == 6 {
                Some((HirExpr::Place(pl.clone()), d))
            } else {
                emit_err(
                    clause_span,
                    "value in `AT` clause must have 4 or 6 digits",
                    ctx,
                );
                None
            }
        }
        HirType::Group {
            static_byte_len: byte_len,
            ..
        } => {
            if *byte_len == 4 || *byte_len == 6 {
                let digits = u8::try_from(*byte_len).unwrap_or(4);
                let mut num_pl = pl.clone();
                num_pl.effective_ty = HirType::ZonedDecimal {
                    digits: DigitCount::try_new(digits).unwrap_or(DigitCount::ONE),
                    scale: ScaleFactor::ZERO,
                    sign: NumericSignSpec::Unsigned,
                    blank_zero: BlankZeroSpec::RetainZero,
                };
                Some((HirExpr::Place(num_pl), digits))
            } else {
                emit_err(
                    clause_span,
                    "value in `AT` clause must have 4 or 6 digits",
                    ctx,
                );
                None
            }
        }
        _ => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(clause_span),
                String::from("value in `AT` clause is not numeric"),
            ));
            None
        }
    }
}

/// Validates and lowers `AT <expr>` (`syn_screen/0003`: 4 or 6 digits, numeric or group, no `ZERO`).
///
/// # Arguments
///
/// * `expr` - `AT` operand expression AST node.
/// * `post_span` - Span immediately following `AT`.
/// * `clause_span` - Full `AT` clause span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn validate_and_lower_at_expr(
    expr: &Expr,
    post_span: SourceSpan,
    clause_span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<(HirExpr, u8)> {
    if matches!(
        expr,
        Expr::Literal {
            atom: ValueAtom::Figurative(FigurativeValue::Zero),
            ..
        }
    ) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(post_span),
            String::from("cannot specify figurative constant `ZERO` in `AT` clause"),
        ));
        return None;
    }

    if let Expr::Literal {
        atom: ValueAtom::Integer(sym),
        ..
    } = expr
    {
        let clean_len = ctx
            .interner
            .resolve_original(*sym)
            .unwrap_or("")
            .trim_start_matches(['+', '-'])
            .len();
        let (he, _) = lower_expr_with_cat(expr, ctx);
        if clean_len == 4 || clean_len == 6 {
            return Some((he, u8::try_from(clean_len).unwrap_or(4)));
        }
        emit_err(
            clause_span,
            "value in `AT` clause must have 4 or 6 digits",
            ctx,
        );
        return None;
    }

    let (he, _) = lower_expr_with_cat(expr, ctx);
    match &he {
        HirExpr::Const {
            value: HirConstValue::Decimal { text, .. },
            ..
        } => {
            let raw = ctx.interner.resolve_original(*text).unwrap_or("");
            let clean = raw.trim_start_matches(['+', '-']);
            if clean.len() == 4 || clean.len() == 6 {
                return Some((he, u8::try_from(clean.len()).unwrap_or(4)));
            }
            emit_err(
                clause_span,
                "value in `AT` clause must have 4 or 6 digits",
                ctx,
            );
            None
        }
        HirExpr::Place(pl) => validate_at_place_operand(pl, clause_span, ctx),
        _ => Some((he, 4)),
    }
}

/// Lowers a `PROMPT [CHARACTER IS expr]` clause.
///
/// # Arguments
///
/// * `char_expr` - Optional explicit prompt character expression.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn lower_prompt_spec(char_expr: Option<&Expr>, ctx: &mut UnitLowerCtx<'_>) -> HirScreenPromptSpec {
    let Some(e) = char_expr else {
        return HirScreenPromptSpec::StaticByte(b'_');
    };
    match e {
        Expr::Literal {
            atom: ValueAtom::String { bytes, .. },
            ..
        } => HirScreenPromptSpec::StaticByte(bytes.first().copied().unwrap_or(b'_')),
        Expr::Literal {
            atom: ValueAtom::Figurative(FigurativeValue::Space),
            ..
        } => HirScreenPromptSpec::StaticByte(b' '),
        Expr::Data(dref) => resolve_place(dref, ctx).map_or(
            HirScreenPromptSpec::StaticByte(b'_'),
            HirScreenPromptSpec::Dynamic,
        ),
        _ => {
            let _ignored = lower_expr_with_cat(e, ctx);
            HirScreenPromptSpec::StaticByte(b'_')
        }
    }
}

/// Lowers `FOREGROUND-COLOR` / `BACKGROUND-COLOR` into [`HirScreenColorSpec`].
///
/// # Arguments
///
/// * `expr` - Color number expression AST node.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn lower_color_spec(expr: &Expr, ctx: &mut UnitLowerCtx<'_>) -> HirScreenColorSpec {
    let (he, _) = lower_expr_with_cat(expr, ctx);
    if let HirExpr::Const {
        value: HirConstValue::Decimal { text, .. },
        ..
    } = &he
    {
        let raw = ctx.interner.resolve_original(*text).unwrap_or("");
        if let Ok(code) = raw.trim_start_matches('+').parse::<u8>() {
            return HirScreenColorSpec::Static(code);
        }
    }
    HirScreenColorSpec::Dynamic(he)
}

/// Converts [`UnpackedScreenClauses`] into statement-level [`HirScreenOverrides`].
///
/// # Arguments
///
/// * `u` - Unpacked [`UnpackedScreenClauses`] summary.
fn build_hir_overrides(u: &UnpackedScreenClauses) -> HirScreenOverrides {
    HirScreenOverrides {
        at_combined: u.at_combined.as_ref().map(|(e, d, _)| (e.clone(), *d)),
        line: u.line.clone().unwrap_or(HirScreenCoordSpec::Omitted),
        col: u.col.clone().unwrap_or(HirScreenCoordSpec::Omitted),
        attr_bits: u.attr_bits,
        force_no_update: u.force_no_update,
        fg_color: u.fg_color.clone(),
        bg_color: u.bg_color.clone(),
        size_expr: u.size_expr.clone(),
        prompt: u.prompt.clone(),
        timeout_expr: u.timeout_expr.clone(),
        timeout_scale_ms: u.timeout_scale_ms,
        cursor_offset_place: u.cursor_offset_place.clone(),
        cursor_offset_expr: u.cursor_offset_expr.clone(),
        scroll_lines: u.scroll_lines.clone(),
    }
}

/// Returns `Some(screen_id)` if `expr` is a bare `DataRef` naming a `SCREEN SECTION` item.
///
/// # Arguments
///
/// * `expr` - Operand expression AST node.
/// * `catalog` - Pre-indexed [`UnitScreenCatalog`].
fn expr_screen_id(expr: &Expr, catalog: &UnitScreenCatalog) -> Option<u32> {
    if let Expr::Data(dref) = expr
        && dref.qualifiers_and_subscripts_empty_m19()
    {
        return catalog.lookup_screen(dref.name.base);
    }
    None
}

/// Returns `true` if `sym` is `CRT` or `CRT-UNDER`.
///
/// # Arguments
///
/// * `sym` - Device [`SymbolId`] to inspect.
/// * `interner` - Symbol interner resolving canonical uppercase text.
fn is_crt_device_sym(sym: SymbolId, interner: &SymbolInterner) -> bool {
    matches!(
        interner.resolve_canonical(sym).ok(),
        Some("CRT" | "CRT-UNDER")
    )
}

/// Returns `true` if `sym` targets a non-CRT stream (`SYSERR`, `SYSOUT`, `CONSOLE`, or declared mnemonic).
///
/// # Arguments
///
/// * `sym` - Device [`SymbolId`] to inspect.
/// * `catalog` - Pre-indexed [`UnitScreenCatalog`].
/// * `interner` - Symbol interner resolving canonical uppercase text.
fn is_non_crt_upon(sym: SymbolId, catalog: &UnitScreenCatalog, interner: &SymbolInterner) -> bool {
    if is_crt_device_sym(sym, interner) {
        return false;
    }
    catalog.non_crt_devices.contains(&sym)
        || matches!(
            interner.resolve_canonical(sym).ok(),
            Some("SYSERR" | "STANDARD-ERROR" | "SYSOUT" | "SYSPRINT" | "PRINTER" | "CONSOLE")
        )
}

/// Extracts numeric level (`1`..=`77`) for `SCREEN SECTION` hierarchy bounds.
///
/// # Arguments
///
/// * `entry` - `SCREEN SECTION` entry to inspect.
const fn screen_level_u8(entry: &ScreenEntry) -> u8 {
    match entry.level {
        LevelNumber::Hierarchy(n) => n,
        LevelNumber::Independent77 => 1,
        _ => 88,
    }
}

/// Finds the exclusive end index of `entries[idx]`'s subordinate subtree (`level > parent_lvl`).
///
/// # Arguments
///
/// * `entries` - Flat slice of [`ScreenEntry`] AST nodes.
/// * `idx` - Parent entry index.
/// * `parent_lvl` - Numeric hierarchy level of `entries[idx]`.
fn find_screen_subtree_end(entries: &[ScreenEntry], idx: usize, parent_lvl: u8) -> usize {
    let mut cur = idx + 1;
    while let Some(nxt) = entries.get(cur) {
        if screen_level_u8(nxt) <= parent_lvl {
            break;
        }
        cur += 1;
    }
    cur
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

/// Trait-like helper checking whether a `DataRef` has no qualifiers, subscripts, or refmod.
trait BareScreenRefExt {
    /// Returns `true` when `qualifiers`, `subscripts`, and `refmod` are empty.
    fn qualifiers_and_subscripts_empty_m19(&self) -> bool;
}

impl BareScreenRefExt for coblang_syntax::ast::DataRef {
    /// Returns `true` when `qualifiers`, `subscripts`, and `refmod` are empty.
    fn qualifiers_and_subscripts_empty_m19(&self) -> bool {
        self.name.qualifiers.is_empty() && self.subscripts.is_empty() && self.refmod.is_none()
    }
}
