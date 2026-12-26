//! Cohesive `lower_verbs` submodule for `m19_screen`.

use super::clause_validation::{emit_err, unpack_screen_clause_slice};
use super::{BareScreenRefExt, DisplayStmtItemFlags, UnitScreenCatalog, UnpackedScreenClauses};
use crate::lower_hir::{UnitLowerCtx, lower_expr_with_cat, resolve_place};
use crate::picture::PictureContext;
use crate::symbols::ResolvedSymbol;
use coblang_common::{DigitCount, LevelNumber, ScaleFactor, SourceSpan, SymbolId};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DialectConfig, FeatureDisposition, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    BlankZeroSpec, HirConstValue, HirDecimalSign, HirExpr, HirFigurative, HirPlace,
    HirScreenBindingPlan, HirScreenColorSpec, HirScreenCoordSpec, HirScreenDisplayItem,
    HirScreenOverrides, HirScreenPromptSpec, HirType, JustifiedSpec, NumericSignSpec,
};
use coblang_syntax::ast::{
    Expr, FigurativeValue, ScreenCoordAst, ScreenCoordDirAst, ScreenDisplayItemAst, ScreenEntry,
    ValueAtom,
};

/// Emits a screen layout warning diagnostic.
///
/// # Arguments
///
/// * `sp` - Diagnostic source span.
/// * `msg` - Warning message text.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn emit_warn(sp: SourceSpan, msg: &str, ctx: &mut UnitLowerCtx<'_>) {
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
pub(super) fn infer_from_expr_width(expr: &Expr, ctx: &UnitLowerCtx<'_>) -> Option<u16> {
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
pub(super) fn build_elementary_binding(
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
pub(super) fn build_value_binding(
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
pub(super) fn binding_display_width(binding: &HirScreenBindingPlan) -> u16 {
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
pub(super) fn lower_one_m19_display_item(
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

/// Enforces `-faccept-display-extensions` disposition on `DISPLAY` (`syn_screen/0004`).
///
/// # Arguments
///
/// * `is_screen_item` - `true` when the operand names a `SCREEN SECTION` item.
/// * `item_count` - Number of operands in the enclosing `DISPLAY` statement.
/// * `u` - Unpacked [`UnpackedScreenClauses`] on the item.
/// * `span` - Item source span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn check_accept_display_extensions_on_display(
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
pub(super) fn check_accept_display_extensions_on_accept(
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
pub(super) fn emit_feature_disp(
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
pub(super) fn lower_screen_coord(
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
pub(super) fn expr_to_coord_spec(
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
pub(super) fn is_compile_time_zero_expr(he: &HirExpr, interner: &SymbolInterner) -> bool {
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
pub(super) fn validate_at_place_operand(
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
pub(super) fn validate_and_lower_at_expr(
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
pub(super) fn lower_prompt_spec(
    char_expr: Option<&Expr>,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirScreenPromptSpec {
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
pub(super) fn lower_color_spec(expr: &Expr, ctx: &mut UnitLowerCtx<'_>) -> HirScreenColorSpec {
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
pub(super) fn build_hir_overrides(u: &UnpackedScreenClauses) -> HirScreenOverrides {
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
pub(super) fn expr_screen_id(expr: &Expr, catalog: &UnitScreenCatalog) -> Option<u32> {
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
pub(super) fn is_crt_device_sym(sym: SymbolId, interner: &SymbolInterner) -> bool {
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
pub(super) fn is_non_crt_upon(
    sym: SymbolId,
    catalog: &UnitScreenCatalog,
    interner: &SymbolInterner,
) -> bool {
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
pub(super) const fn screen_level_u8(entry: &ScreenEntry) -> u8 {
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
pub(super) fn find_screen_subtree_end(
    entries: &[ScreenEntry],
    idx: usize,
    parent_lvl: u8,
) -> usize {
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

impl BareScreenRefExt for coblang_syntax::ast::DataRef {
    /// Returns `true` when `qualifiers`, `subscripts`, and `refmod` are empty.
    fn qualifiers_and_subscripts_empty_m19(&self) -> bool {
        self.name.qualifiers.is_empty() && self.subscripts.is_empty() && self.refmod.is_none()
    }
}
