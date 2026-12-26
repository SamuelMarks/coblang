//! Semantic validation, vendor rule enforcement (`gc`/`std`/`acu`/`mf`/`rm`/`xopen`),
//! and HIR lowering for Milestone M19 (`SCREEN SECTION`, extended `DISPLAY`/`ACCEPT`, and `SET ... ATTRIBUTE`).

#![deny(clippy::indexing_slicing)]

/// Submodule `catalog` of `m19_screen`.
mod catalog;
/// Submodule `clause_validation` of `m19_screen`.
mod clause_validation;
/// Submodule `lower_verbs` of `m19_screen`.
mod lower_verbs;

use crate::lower_hir::{UnitLowerCtx, lower_event_handlers, resolve_place};
use crate::picture::PictureContext;
use coblang_common::{LevelNumber, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode};
use coblang_hir::{
    HirExpr, HirM19Stmt, HirPlace, HirScreenColorSpec, HirScreenCoordSpec, HirScreenPlan,
    HirScreenPromptSpec, HirScreenSpecialRegs, HirStmt, HirType,
};
use coblang_syntax::ast::{
    AcceptSource, DataDivision, DataEntryName, DisplayAdvancing, EnvironmentDivision,
    EventHandlers, Expr, ScreenAcceptStmtAst, ScreenClauseAst, ScreenDisplayItemAst,
    ScreenDisplayStmtAst, SetScreenAttrToggleAst, SignClause, ValueAtom,
};
use std::collections::{BTreeMap, BTreeSet};

pub use self::catalog::build_unit_screen_catalog;
use self::catalog::{lower_screen_subtree, resolve_screen_special_regs};
use self::clause_validation::unpack_screen_clause_slice;
use self::lower_verbs::{
    build_hir_overrides, check_accept_display_extensions_on_accept, expr_screen_id,
    find_screen_subtree_end, is_crt_device_sym, is_non_crt_upon, lower_one_m19_display_item,
    screen_level_u8,
};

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

/// Summary flags accumulated across operands of a single screen `DISPLAY` statement.
#[derive(Default)]
struct DisplayStmtItemFlags {
    /// Bitmask: `1 = screen_item`, `2 = field_item`, `4 = screen_clause`, `8 = non_crt_upon`.
    bits: u8,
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

/// Trait-like helper checking whether a `DataRef` has no qualifiers, subscripts, or refmod.
trait BareScreenRefExt {
    /// Returns `true` when `qualifiers`, `subscripts`, and `refmod` are empty.
    fn qualifiers_and_subscripts_empty_m19(&self) -> bool;
}
