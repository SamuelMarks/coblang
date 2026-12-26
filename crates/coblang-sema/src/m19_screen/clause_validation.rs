//! Cohesive `clause_validation` submodule for `m19_screen`.

use super::catalog::{apply_coord_or_data_clause, apply_visual_or_runtime_clause};
use super::lower_verbs::{emit_warn, lower_color_spec, lower_prompt_spec};
use super::{
    ATTR_AUTO, ATTR_BELL, ATTR_BLANK_LINE, ATTR_BLANK_SCREEN, ATTR_BLINK, ATTR_ERASE_EOL,
    ATTR_ERASE_EOS, ATTR_FULL, ATTR_INITIAL, ATTR_LEFTLINE, ATTR_OVERLINE, ATTR_PROMPT,
    ATTR_REQUIRED, ATTR_REVERSE_VIDEO, ATTR_SECURE, ATTR_UNDERLINE, ATTR_UPDATE, ATTR_ZERO_FILL,
    ClauseScanState, FACT_BELL, FACT_BLANK, FACT_DATA_BINDING, FACT_ERASE, FACT_IMPLIED_PIC_OK,
    FACT_LINE_OR_COL, FACT_PIC, FACT_TO_ONLY, FACT_VAL, FACT_VAL_FIG, FACT_VAL_NUM,
    FACT_WRITABLE_TARGET, ScreenTabPresence, UnpackedScreenClauses,
};
use crate::lower_hir::{UnitLowerCtx, lower_expr_with_cat, resolve_place};
use crate::picture::{ElementaryClauses, PictureContext, compile_elementary_type};
use coblang_common::{ScaleFactor, SourceSpan};
use coblang_diag::{
    Diagnostic, DiagnosticCode, ScreenConflictPolicy, ScreenSectionRules, WarningGroup,
};
use coblang_hir::{
    DataCategory, HirConstValue, HirDecimalSign, HirExpr, HirScreenColorSpec, HirScreenPromptSpec,
};
use coblang_syntax::ast::{
    BlankWhenZeroMode, Expr, JustificationMode, ScreenClauseAst, ScreenEntry, UsageKind, ValueAtom,
};
use std::collections::BTreeSet;

/// Applies simple toggle flags, colors, prompt, update, scroll, timeout, and cursor clauses onto `u`.
///
/// # Arguments
///
/// * `cl` - Screen clause AST node.
/// * `in_screen_section` - `true` inside `SCREEN SECTION`.
/// * `u` - Mutable [`UnpackedScreenClauses`] accumulator.
/// * `scan` - Mutable [`ClauseScanState`] tracking update/scroll conflicts.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn apply_misc_screen_clause(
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
pub(super) fn apply_scroll_timeout_or_cursor_clause(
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
pub(super) fn unpack_screen_clause_slice(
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
pub(super) const fn clause_dup_tag(cl: &ScreenClauseAst) -> Option<&'static str> {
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
pub(super) fn emit_screen_conflict(msg: &str, span: SourceSpan, ctx: &mut UnitLowerCtx<'_>) {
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
pub(super) fn validate_std_rules(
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
pub(super) fn validate_acu_rules(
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
pub(super) fn validate_mf_rules(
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
pub(super) fn validate_rm_rules(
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
pub(super) fn validate_xopen_rules(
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
pub(super) fn validate_gc_rules(
    entry: &ScreenEntry,
    name: &str,
    facts: u16,
    ctx: &mut UnitLowerCtx<'_>,
) {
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
pub(super) fn validate_vendor_elementary_rules(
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
pub(super) fn emit_err(sp: SourceSpan, msg: &str, ctx: &mut UnitLowerCtx<'_>) {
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
pub(super) fn reject_vendor_screen_clause_in_strict_std(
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
