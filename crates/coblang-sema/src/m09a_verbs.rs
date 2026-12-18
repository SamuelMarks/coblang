//! Milestone `09A` HIR desugaring for `STOP literal`, `CONTINUE AFTER`, `COMMIT`, `ROLLBACK`,
//! `SET LOCALE` / `SET ... FROM LOCALE`, and dialect `EXHIBIT [NAMED] [CHANGED]`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use coblang_common::{DataItemId, DigitCount, ScaleFactor, SourceSpan, SymbolId};
use coblang_diag::SymbolInterner;
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, DataCategory, ExceptionCheckMask, HirAcceptSourceKind,
    HirAcceptSpec, HirAcceptTarget, HirAdvancing, HirAltEntrySpec, HirBinOp, HirCallArg,
    HirCallReturning, HirCallSpec, HirCheckExceptionStmt, HirCondition, HirConstValue,
    HirDecimalSign, HirDisplayDevice, HirEnvTargetKind, HirExpr, HirFigurative, HirPlace,
    HirRaiseStmt, HirRaiseTarget, HirRelOp, HirReturnMode, HirRounding, HirStmt, HirTruthValue,
    HirType, JustifiedSpec, NumericSignSpec, Signedness, TruncationPolicy,
};
use coblang_rt_core::exceptions::ExceptionCode;
use coblang_syntax::ast::{
    DataRef, ExhibitChangedMode, ExhibitNamedMode, Expr, LocaleDefaultKind, LocaleSourceAst,
    Paragraph, ProcedureDivision, ProcedureSection, Sentence, Stmt, StopKind, UsingParam,
    ValidateDefaultSpec, ValidateStageFilter, ValidateStatusClause,
};

use crate::layout::DataValidationRule;
use crate::lower_hir::{
    UnitLowerCtx, lower_condition, lower_expr_with_cat, resolve_place, resolve_using_param_slice,
};
use crate::m8_flow::alloc_temp_place;
use crate::typecheck::{EditedTargetPolicy, validate_arith_category};

/// Transaction control action (`COMMIT` vs `ROLLBACK`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum TxControlKind {
    /// `COMMIT` — flush and release all held record locks across open file connectors.
    Commit,
    /// `ROLLBACK` — release all held record locks across open file connectors.
    Rollback,
}

/// Bundled AST components for an `EXHIBIT` statement.
pub(crate) struct ExhibitStmtSpec<'a> {
    /// `ValuesOnly` vs `Named` (`NAME = value`).
    pub(crate) named: ExhibitNamedMode,
    /// `Always` vs `ChangedOnly`.
    pub(crate) changed: ExhibitChangedMode,
    /// Exhibited operand expressions.
    pub(crate) operands: &'a [Expr],
    /// Optional `UPON` device/mnemonic symbol.
    pub(crate) upon: Option<SymbolId>,
    /// Enclosing statement span.
    pub(crate) span: SourceSpan,
}

/// Canonical internal environment keys controlled by `SET LOCALE LC_ALL`.
const ALL_LOCALE_ENV_KEYS: &[&str] = &[
    "COBLANG_LOCALE_ALL",
    "COBLANG_LOCALE_LC_COLLATE",
    "COBLANG_LOCALE_LC_CTYPE",
    "COBLANG_LOCALE_LC_MESSAGES",
    "COBLANG_LOCALE_LC_MONETARY",
    "COBLANG_LOCALE_LC_NUMERIC",
    "COBLANG_LOCALE_LC_TIME",
];

/// Lowers `STOP RUN [RETURNING expr]` or ANSI-85 `STOP literal` (operator display + console pause).
///
/// # Arguments
///
/// * `kind` - `StopKind::Run` or `StopKind::Literal`.
/// * `span` - Enclosing statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Shared unit lowering context.
pub(crate) fn lower_stop_stmt_m09a(
    kind: &StopKind,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match kind {
        StopKind::Run(ret_opt) => {
            let code = ret_opt.as_ref().map(|e| lower_expr_with_cat(e, ctx).0);
            out.push(HirStmt::Return {
                mode: HirReturnMode::StopRun,
                code,
                span,
            });
        }
        StopKind::Literal {
            expr: lit_expr,
            next_tok_span,
        } => {
            let (op_hir, _) = lower_expr_with_cat(lit_expr, ctx);
            emit_stop_obsolete_diagnostics(lit_expr, &op_hir, *next_tok_span, ctx);
            out.push(HirStmt::Display {
                operands: vec![op_hir],
                device: HirDisplayDevice::Stdout,
                advancing: HirAdvancing::AdvanceLine,
                span,
            });
            out.push(HirStmt::Accept(Box::new(HirAcceptSpec {
                target: HirAcceptTarget::Omitted,
                source: HirAcceptSourceKind::OperatorStopPrompt,
                on_exception: vec![HirStmt::Return {
                    mode: HirReturnMode::StopRun,
                    code: None,
                    span,
                }],
                not_on_exception: Vec::new(),
                span,
            })));
        }
    }
}

/// Emits `-Wobsolete` diagnostics for `STOP <identifier>` and `STOP <literal>` (`syn_misc/0098`).
///
/// # Arguments
///
/// * `lit_expr` - AST operand expression following `STOP`.
/// * `op_hir` - Lowered [`HirExpr`] distinguishing storage items (`Place`) from constants (`Const`).
/// * `next_tok_span` - Lookahead token span following `lit_expr`.
/// * `ctx` - Shared unit lowering context.
fn emit_stop_obsolete_diagnostics(
    lit_expr: &Expr,
    op_hir: &HirExpr,
    next_tok_span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let dialect_lbl = if ctx.dialect.base_dialect.is_standard_cobol() {
        ctx.dialect.base_dialect.display_label()
    } else {
        "GnuCOBOL"
    };
    if matches!(op_hir, HirExpr::Place(_)) {
        let disp = ctx
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::StopIdentifier)
            .or_else(|| {
                ctx.dialect
                    .feature_rules
                    .get(&coblang_diag::FeatureRuleKey::StopIdentifierStatement)
            })
            .copied()
            .unwrap_or(coblang_diag::FeatureDisposition::Obsolete);
        if disp == coblang_diag::FeatureDisposition::Obsolete
            || disp == coblang_diag::FeatureDisposition::Warning
        {
            ctx.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Obsolete,
                Some(next_tok_span),
                format!("STOP identifier is obsolete in {dialect_lbl}"),
            ));
        } else if matches!(
            disp,
            coblang_diag::FeatureDisposition::Unconformable
                | coblang_diag::FeatureDisposition::Error
        ) {
            ctx.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                Some(next_tok_span),
                format!("STOP identifier does not conform to {dialect_lbl}"),
            ));
        }
    } else if matches!(op_hir, HirExpr::Const { .. })
        && (!ctx.dialect.is_cobc_flavor() || matches!(lit_expr, Expr::Data(_)))
    {
        let disp = ctx
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::StopLiteral)
            .or_else(|| {
                ctx.dialect
                    .feature_rules
                    .get(&coblang_diag::FeatureRuleKey::StopLiteralStatement)
            })
            .copied()
            .unwrap_or(coblang_diag::FeatureDisposition::Obsolete);
        if disp == coblang_diag::FeatureDisposition::Obsolete
            || disp == coblang_diag::FeatureDisposition::Warning
        {
            ctx.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Obsolete,
                Some(lit_expr.span()),
                format!("STOP literal is obsolete in {dialect_lbl}"),
            ));
        } else if matches!(
            disp,
            coblang_diag::FeatureDisposition::Unconformable
                | coblang_diag::FeatureDisposition::Error
        ) {
            ctx.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                Some(lit_expr.span()),
                format!("STOP literal does not conform to {dialect_lbl}"),
            ));
        }
    }
}

/// Lowers ISO 2023 / `GnuCOBOL` `CONTINUE AFTER sec_expr [SECONDS]` into nanosecond conversion + `CBL_OC_NANOSLEEP`.
///
/// # Arguments
///
/// * `sec_expr` - Delay duration expression in seconds (supports fractional decimals).
/// * `span` - Enclosing statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Shared unit lowering context.
pub(crate) fn lower_continue_after_stmt(
    sec_expr: &Expr,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let (sec_hir, sec_cat) = lower_expr_with_cat(sec_expr, ctx);
    validate_arith_category(sec_cat, EditedTargetPolicy::StrictNumeric, span, ctx.sink);

    let d18 = DigitCount::try_new(18).unwrap_or(DigitCount::ONE);
    let ns_place = alloc_temp_place(
        HirType::ZonedDecimal {
            digits: d18,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        span,
        ctx,
    );

    let zero_expr = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Zero),
        span,
    };
    let billion_sym = ctx.interner.intern("1000000000").unwrap_or(ctx.unit_name);
    let billion_expr = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: billion_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span,
    };
    let mul_expr = HirExpr::Binary {
        op: HirBinOp::Mul,
        lhs: Box::new(sec_hir.clone()),
        rhs: Box::new(billion_expr),
        span,
    };
    let assign_ns = HirStmt::AssignArith {
        targets: vec![(ns_place.clone(), HirRounding::NearestAwayFromZero)],
        expr: mul_expr,
        on_size_error: Vec::new(),
        not_on_size_error: Vec::new(),
        span,
    };
    let sleep_call = HirStmt::Call(Box::new(HirCallSpec {
        callee: bytes_const(b"CBL_OC_NANOSLEEP", span),
        args: vec![HirCallArg::ByReference(ns_place)],
        returning: HirCallReturning::Omitted,
        on_exception: Vec::new(),
        not_on_exception: Vec::new(),
        span,
    }));

    out.push(HirStmt::If {
        cond: HirCondition::Compare {
            op: HirRelOp::Gt,
            lhs: sec_hir,
            rhs: zero_expr,
        },
        then_body: vec![assign_ns, sleep_call],
        else_body: Vec::new(),
        span,
    });
}

/// Lowers `COMMIT` or `ROLLBACK` to `CBL_OC_COMMIT` / `CBL_OC_ROLLBACK`.
///
/// # Arguments
///
/// * `kind` - `Commit` vs `Rollback`.
/// * `span` - Enclosing statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Shared unit lowering context.
pub(crate) fn lower_tx_control_stmt(
    kind: TxControlKind,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &UnitLowerCtx<'_>,
) {
    _ = ctx;
    let sym_bytes: &[u8] = match kind {
        TxControlKind::Commit => b"CBL_OC_COMMIT",
        TxControlKind::Rollback => b"CBL_OC_ROLLBACK",
    };
    out.push(HirStmt::Call(Box::new(HirCallSpec {
        callee: bytes_const(sym_bytes, span),
        args: Vec::new(),
        returning: HirCallReturning::Omitted,
        on_exception: Vec::new(),
        not_on_exception: Vec::new(),
        span,
    })));
}

/// Lowers `SET LOCALE [category] TO <source>` into `COBLANG_LOCALE_*` runtime environment updates.
///
/// # Arguments
///
/// * `category` - Optional locale category symbol (`None` or `LC_ALL`/`ALL` updates all categories).
/// * `source` - `DEFAULT` / `USER-DEFAULT` / `SYSTEM-DEFAULT` or explicit locale expression.
/// * `span` - Enclosing statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Shared unit lowering context.
pub(crate) fn lower_set_locale_action(
    category: Option<SymbolId>,
    source: &LocaleSourceAst,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let val_expr = match source {
        LocaleSourceAst::DefaultSpec(
            LocaleDefaultKind::Default | LocaleDefaultKind::SystemDefault,
        ) => bytes_const(b"C", span),
        LocaleSourceAst::DefaultSpec(LocaleDefaultKind::UserDefault) => bytes_const(b"POSIX", span),
        LocaleSourceAst::Expr(expr) => lower_expr_with_cat(expr, ctx).0,
    };

    let cat_canon = category.and_then(|c| ctx.interner.resolve_canonical(c).ok());
    if let Some(specific_key) = map_specific_locale_env_key(cat_canon) {
        emit_set_env_pair(specific_key.as_bytes(), val_expr, span, out);
    } else {
        for &env_key in ALL_LOCALE_ENV_KEYS {
            emit_set_env_pair(env_key.as_bytes(), val_expr.clone(), span, out);
        }
    }
}

/// Lowers `SET target ... FROM LOCALE [category]` into `COBLANG_LOCALE_*` environment reads with `"C"` default.
///
/// # Arguments
///
/// * `targets` - Destination data references receiving the active locale string.
/// * `category` - Optional locale category symbol (`None` reads `COBLANG_LOCALE_ALL`).
/// * `span` - Enclosing statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Shared unit lowering context.
pub(crate) fn lower_from_locale_action(
    targets: &[DataRef],
    category: Option<SymbolId>,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let cat_canon = category.and_then(|c| ctx.interner.resolve_canonical(c).ok());
    let env_key = map_specific_locale_env_key(cat_canon).unwrap_or("COBLANG_LOCALE_ALL");

    for target in targets {
        let Some(dst_pl) = resolve_place(target, ctx) else {
            continue;
        };
        out.push(HirStmt::DisplayEnv {
            operands: vec![bytes_const(env_key.as_bytes(), span)],
            target: HirEnvTargetKind::EnvironmentName,
            span,
        });
        let default_c = HirStmt::Move {
            src: bytes_const(b"C", span),
            dst: dst_pl.clone(),
            span,
        };
        out.push(HirStmt::Accept(Box::new(HirAcceptSpec {
            target: HirAcceptTarget::Place(dst_pl),
            source: HirAcceptSourceKind::EnvironmentValue,
            on_exception: vec![default_c],
            not_on_exception: Vec::new(),
            span,
        })));
    }
}

/// Lowers dialect `EXHIBIT [NAMED] [CHANGED] expr ... [UPON device]`.
///
/// # Arguments
///
/// * `spec` - Parsed [`ExhibitStmtSpec`] options and operands.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Shared unit lowering context.
pub(crate) fn lower_exhibit_stmt(
    spec: &ExhibitStmtSpec<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let device = resolve_upon_stream(spec.upon, ctx);
    match spec.changed {
        ExhibitChangedMode::Always => lower_exhibit_always(spec, device, out, ctx),
        ExhibitChangedMode::ChangedOnly => lower_exhibit_changed(spec, device, out, ctx),
    }
}

/// Lowers unconditional `EXHIBIT [NAMED] expr ...`.
///
/// # Arguments
///
/// * `spec` - Parsed [`ExhibitStmtSpec`].
/// * `device` - Resolved output stream (`Stdout` vs `Stderr`).
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Shared unit lowering context.
fn lower_exhibit_always(
    spec: &ExhibitStmtSpec<'_>,
    device: HirDisplayDevice,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let is_named = spec.named == ExhibitNamedMode::Named
        || ctx.dialect.base_dialect == coblang_common::Dialect::Ibm;
    let mut ops = Vec::new();
    for (idx, op_ast) in spec.operands.iter().enumerate() {
        if idx > 0 {
            ops.push(bytes_const(b" ", spec.span));
        }
        if is_named && let Some(label) = extract_exhibit_label(op_ast, ctx) {
            ops.push(bytes_const(format!("{label} = ").as_bytes(), spec.span));
        }
        let (op_hir, _) = lower_expr_with_cat(op_ast, ctx);
        let disp_expr = coerce_exhibit_display_expr(&op_hir, spec.span, out, ctx);
        ops.push(disp_expr);
    }
    out.push(HirStmt::Display {
        operands: ops,
        device,
        advancing: HirAdvancing::AdvanceLine,
        span: spec.span,
    });
}

/// Coerces 9-digit signed `BinaryInt` operands (`PIC S9(9)` special registers such as `SORT-RETURN`
/// and `RETURN-CODE`) into `LeadingSeparate` `NumericDisplay` so `EXHIBIT` prints `+000000000`.
///
/// # Arguments
///
/// * `op_hir` - Lowered [`HirExpr`] operand.
/// * `span` - Enclosing `EXHIBIT` statement span.
/// * `pre_stmts` - Output accumulator for preparatory `MOVE` statements.
/// * `ctx` - Shared unit lowering context.
fn coerce_exhibit_display_expr(
    op_hir: &HirExpr,
    span: SourceSpan,
    pre_stmts: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirExpr {
    if let HirExpr::Place(pl) = op_hir
        && let HirType::BinaryInt {
            digits,
            scale,
            sign,
            byte_width: 4,
            trunc: TruncationPolicy::TruncateToPic,
            ..
        } = pl.effective_ty
        && scale == ScaleFactor::ZERO
        && ((sign == Signedness::Signed && digits.get() == 9)
            || (sign == Signedness::Unsigned && digits.get() == 5))
    {
        let disp_sign = if sign == Signedness::Signed {
            NumericSignSpec::SeparateLeading
        } else {
            NumericSignSpec::Unsigned
        };
        let disp_ty = HirType::ZonedDecimal {
            digits,
            scale: ScaleFactor::ZERO,
            sign: disp_sign,
            blank_zero: BlankZeroSpec::RetainZero,
        };
        let tmp_pl = alloc_temp_place(disp_ty, span, ctx);
        pre_stmts.push(HirStmt::Move {
            src: op_hir.clone(),
            dst: tmp_pl.clone(),
            span,
        });
        return HirExpr::Place(tmp_pl);
    }
    op_hir.clone()
}

/// Lowers stateful `EXHIBIT CHANGED [NAMED] expr ...` using per-site shadow Working-Storage state.
///
/// # Arguments
///
/// * `spec` - Parsed [`ExhibitStmtSpec`].
/// * `device` - Resolved output stream (`Stdout` vs `Stderr`).
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Shared unit lowering context.
fn lower_exhibit_changed(
    spec: &ExhibitStmtSpec<'_>,
    device: HirDisplayDevice,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let flag_ty = HirType::Alphanumeric {
        byte_len: 1,
        justified: JustifiedSpec::Left,
    };
    let printed_any = alloc_temp_place(flag_ty.clone(), spec.span, ctx);
    out.push(HirStmt::Move {
        src: bytes_const(b"0", spec.span),
        dst: printed_any.clone(),
        span: spec.span,
    });

    for op_ast in spec.operands {
        let label_opt = (spec.named == ExhibitNamedMode::Named)
            .then(|| extract_exhibit_label(op_ast, ctx))
            .flatten();
        let (op_hir, _) = lower_expr_with_cat(op_ast, ctx);

        let mut print_seq = vec![HirStmt::If {
            cond: HirCondition::Compare {
                op: HirRelOp::Eq,
                lhs: HirExpr::Place(printed_any.clone()),
                rhs: bytes_const(b"1", spec.span),
            },
            then_body: vec![HirStmt::Display {
                operands: vec![bytes_const(b" ", spec.span)],
                device,
                advancing: HirAdvancing::NoAdvancing,
                span: spec.span,
            }],
            else_body: Vec::new(),
            span: spec.span,
        }];
        let mut disp_ops = Vec::new();
        if let Some(lbl) = label_opt {
            disp_ops.push(bytes_const(format!("{lbl} = ").as_bytes(), spec.span));
        }
        let disp_expr = coerce_exhibit_display_expr(&op_hir, spec.span, &mut print_seq, ctx);
        disp_ops.push(disp_expr);
        print_seq.push(HirStmt::Display {
            operands: disp_ops,
            device,
            advancing: HirAdvancing::NoAdvancing,
            span: spec.span,
        });
        print_seq.push(HirStmt::Move {
            src: bytes_const(b"1", spec.span),
            dst: printed_any.clone(),
            span: spec.span,
        });

        if let HirExpr::Place(cur_pl) = &op_hir {
            let seen_pl = alloc_temp_place(flag_ty.clone(), spec.span, ctx);
            let prev_pl = alloc_temp_place(cur_pl.effective_ty.clone(), spec.span, ctx);
            print_seq.push(HirStmt::Move {
                src: op_hir.clone(),
                dst: prev_pl.clone(),
                span: spec.span,
            });
            print_seq.push(HirStmt::Move {
                src: bytes_const(b"1", spec.span),
                dst: seen_pl.clone(),
                span: spec.span,
            });
            let not_seen = HirCondition::Compare {
                op: HirRelOp::Ne,
                lhs: HirExpr::Place(seen_pl),
                rhs: bytes_const(b"1", spec.span),
            };
            let val_diff = HirCondition::Compare {
                op: HirRelOp::Ne,
                lhs: op_hir,
                rhs: HirExpr::Place(prev_pl),
            };
            out.push(HirStmt::If {
                cond: HirCondition::Or(Box::new(not_seen), Box::new(val_diff)),
                then_body: print_seq,
                else_body: Vec::new(),
                span: spec.span,
            });
        } else {
            out.extend(print_seq);
        }
    }

    out.push(HirStmt::If {
        cond: HirCondition::Compare {
            op: HirRelOp::Eq,
            lhs: HirExpr::Place(printed_any),
            rhs: bytes_const(b"1", spec.span),
        },
        then_body: vec![HirStmt::Display {
            operands: Vec::new(),
            device,
            advancing: HirAdvancing::AdvanceLine,
            span: spec.span,
        }],
        else_body: Vec::new(),
        span: spec.span,
    });
}

/// Extracts the original identifier spelling for `EXHIBIT NAMED` when `expr` is a `DataRef`.
///
/// # Arguments
///
/// * `expr` - Exhibited AST expression.
/// * `ctx` - Shared unit lowering context.
#[must_use]
fn extract_exhibit_label(expr: &Expr, ctx: &UnitLowerCtx<'_>) -> Option<String> {
    match expr {
        Expr::Data(dref) => ctx
            .interner
            .resolve_original(dref.name.base)
            .ok()
            .map(String::from),
        _ => None,
    }
}

/// Resolves optional `UPON` symbol to `HirDisplayDevice` (`Stdout` vs `Stderr`).
///
/// # Arguments
///
/// * `upon` - Optional `UPON` device or mnemonic symbol.
/// * `ctx` - Shared unit lowering context.
#[must_use]
fn resolve_upon_stream(upon: Option<SymbolId>, ctx: &UnitLowerCtx<'_>) -> HirDisplayDevice {
    let Some(dev_sym) = upon else {
        return HirDisplayDevice::Stdout;
    };
    let resolved_sym = ctx
        .device_map
        .iter()
        .find(|d| d.mnemonic == dev_sym)
        .map_or(dev_sym, |d| d.system_device);
    let dev_name = ctx.interner.resolve_canonical(resolved_sym).unwrap_or("");
    match dev_name {
        "SYSERR" | "STDERR" => HirDisplayDevice::Stderr,
        "PRINTER" | "SYSLST" => HirDisplayDevice::Printer,
        "SYSPUNCH" | "SYSPCH" => HirDisplayDevice::Syspunch,
        _ => HirDisplayDevice::Stdout,
    }
}

/// Maps an optional canonical locale category name to its specific `COBLANG_LOCALE_*` key,
/// returning `None` when `LC_ALL` / `ALL` / `None` applies across all categories.
///
/// # Arguments
///
/// * `cat` - Optional uppercase canonical category string.
#[must_use]
fn map_specific_locale_env_key(cat: Option<&str>) -> Option<&'static str> {
    match cat {
        Some("LC_COLLATE" | "LC-COLLATE") => Some("COBLANG_LOCALE_LC_COLLATE"),
        Some("LC_CTYPE" | "LC-CTYPE") => Some("COBLANG_LOCALE_LC_CTYPE"),
        Some("LC_MESSAGES" | "LC-MESSAGES") => Some("COBLANG_LOCALE_LC_MESSAGES"),
        Some("LC_MONETARY" | "LC-MONETARY") => Some("COBLANG_LOCALE_LC_MONETARY"),
        Some("LC_NUMERIC" | "LC-NUMERIC") => Some("COBLANG_LOCALE_LC_NUMERIC"),
        Some("LC_TIME" | "LC-TIME") => Some("COBLANG_LOCALE_LC_TIME"),
        Some("USER-DEFAULT" | "USER_DEFAULT") => Some("COBLANG_LOCALE_USER_DEFAULT"),
        _ => None,
    }
}

/// Emits a `DisplayEnv(EnvironmentName)` + `DisplayEnv(EnvironmentValue)` pair.
///
/// # Arguments
///
/// * `key` - Environment variable name bytes.
/// * `val` - Environment variable value expression.
/// * `span` - Enclosing statement span.
/// * `out` - Output [`HirStmt`] accumulator.
fn emit_set_env_pair(key: &[u8], val: HirExpr, span: SourceSpan, out: &mut Vec<HirStmt>) {
    out.push(HirStmt::DisplayEnv {
        operands: vec![bytes_const(key, span)],
        target: HirEnvTargetKind::EnvironmentName,
        span,
    });
    out.push(HirStmt::DisplayEnv {
        operands: vec![val],
        target: HirEnvTargetKind::EnvironmentValue,
        span,
    });
}

/// Builds a byte-slice [`HirExpr::Const`] at `span`.
///
/// # Arguments
///
/// * `bytes` - Raw byte slice.
/// * `span` - Source span.
#[must_use]
fn bytes_const(bytes: &[u8], span: SourceSpan) -> HirExpr {
    HirExpr::Const {
        value: HirConstValue::Bytes(bytes.to_vec()),
        span,
    }
}

/// Lowers `ENTRY "name" [USING ...]` into [`HirStmt::AltEntry`].
///
/// # Arguments
///
/// * `entry_name` - Entry point name symbol.
/// * `using_params` - AST `USING` formal parameters on the `ENTRY` statement.
/// * `span` - Enclosing statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Shared unit lowering context.
pub(crate) fn lower_entry_stmt(
    entry_name: SymbolId,
    using_params: &[UsingParam],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let resolved = resolve_using_param_slice(
        using_params,
        ctx.linkage_entries,
        ctx.scope,
        ctx.symtab,
        ctx.interner,
        ctx.sink,
    );
    for up in &resolved {
        ctx.bound_items.insert(up.item);
    }
    out.push(HirStmt::AltEntry(Box::new(HirAltEntrySpec {
        entry_name,
        using_params: resolved,
        span,
    })));
}

/// Flattens `PERFORM <n> TIMES` blocks containing `ENTRY FOR GO TO` and splits top-level
///
/// `Stmt::Entry` / `Stmt::EntryForGoTo` labels into synthetic paragraphs, returning any
/// synthesized signed loop-counter `(SymbolId, SourceSpan)` pairs to register in Working-Storage.
///
/// # Arguments
///
/// * `proc_div` - Source [`ProcedureDivision`].
/// * `interner` - Mutable symbol interner.
#[must_use]
pub(crate) fn normalize_proc_entries_and_gotos(
    proc_div: &ProcedureDivision,
    interner: &mut SymbolInterner,
) -> (Option<ProcedureDivision>, Vec<(SymbolId, SourceSpan)>) {
    if !proc_has_top_entry(proc_div) {
        return (None, Vec::new());
    }
    let mut counter = 0_u32;
    let mut goto_counters = Vec::new();
    let flat_init =
        flatten_sents_for_goto_entries(&proc_div.initial_sentences, &mut goto_counters, interner);
    let (init_head, mut extra_paras) =
        split_sentences_at_entries(&flat_init, &mut counter, interner);

    for para in &proc_div.paragraphs {
        let flat_p = flatten_sents_for_goto_entries(&para.sentences, &mut goto_counters, interner);
        let (p_head, tail_paras) = split_sentences_at_entries(&flat_p, &mut counter, interner);
        extra_paras.push(Paragraph {
            name: para.name,
            sentences: p_head,
            span: para.span,
        });
        extra_paras.extend(tail_paras);
    }

    let mut new_sections = Vec::with_capacity(proc_div.sections.len());
    for sec in &proc_div.sections {
        let flat_sec_init =
            flatten_sents_for_goto_entries(&sec.initial_sentences, &mut goto_counters, interner);
        let (sec_init_head, mut sec_paras) =
            split_sentences_at_entries(&flat_sec_init, &mut counter, interner);
        for para in &sec.paragraphs {
            let flat_p =
                flatten_sents_for_goto_entries(&para.sentences, &mut goto_counters, interner);
            let (p_head, tail_paras) = split_sentences_at_entries(&flat_p, &mut counter, interner);
            sec_paras.push(Paragraph {
                name: para.name,
                sentences: p_head,
                span: para.span,
            });
            sec_paras.extend(tail_paras);
        }
        new_sections.push(ProcedureSection {
            name: sec.name,
            segment_priority: sec.segment_priority,
            initial_sentences: sec_init_head,
            paragraphs: sec_paras,
            span: sec.span,
        });
    }

    (
        Some(ProcedureDivision {
            header: proc_div.header.clone(),
            declaratives: proc_div.declaratives.clone(),
            initial_sentences: init_head,
            paragraphs: extra_paras,
            sections: new_sections,
            span: proc_div.span,
        }),
        goto_counters,
    )
}

/// Returns `true` if `stmts` (recursively across `IF`/`EVALUATE`/`PERFORM`) contains `Stmt::EntryForGoTo`.
///
/// # Arguments
///
/// * `stmts` - Inspected statement slice.
#[must_use]
fn stmts_have_entry_for_goto(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|st| match st {
        Stmt::EntryForGoTo { .. } => true,
        Stmt::PerformInline { body, .. } => stmts_have_entry_for_goto(body),
        Stmt::If {
            then_body,
            else_body,
            ..
        } => stmts_have_entry_for_goto(then_body) || stmts_have_entry_for_goto(else_body),
        Stmt::Evaluate {
            branches,
            when_other,
            ..
        } => {
            branches.iter().any(|b| stmts_have_entry_for_goto(&b.body))
                || stmts_have_entry_for_goto(when_other)
        }
        _ => false,
    })
}

/// Flattens `PERFORM <n> TIMES` inline loops that contain `Stmt::EntryForGoTo` (`run_misc/0187`).
///
/// # Arguments
///
/// * `sents` - Input sentence slice.
/// * `counters` - Output synthesized counter `(SymbolId, SourceSpan)` list.
/// * `interner` - Mutable symbol interner.
fn flatten_sents_for_goto_entries(
    sents: &[Sentence],
    counters: &mut Vec<(SymbolId, SourceSpan)>,
    interner: &mut SymbolInterner,
) -> Vec<Sentence> {
    sents
        .iter()
        .map(|s| Sentence {
            statements: flatten_stmts_for_goto_entries(&s.statements, counters, interner),
            span: s.span,
        })
        .collect()
}

/// Flattens any `Stmt::PerformInline { control: PerformControl::Times(_), .. }` containing
/// `Stmt::EntryForGoTo` into unstructured `EntryForGoTo` / `GoToEntry` statements.
///
/// # Arguments
///
/// * `stmts` - Input statement slice.
/// * `counters` - Output synthesized counter `(SymbolId, SourceSpan)` list.
/// * `interner` - Mutable symbol interner.
fn flatten_stmts_for_goto_entries(
    stmts: &[Stmt],
    counters: &mut Vec<(SymbolId, SourceSpan)>,
    interner: &mut SymbolInterner,
) -> Vec<Stmt> {
    use coblang_syntax::ast::PerformControl;

    let mut out = Vec::with_capacity(stmts.len());
    for st in stmts {
        if let Stmt::PerformInline {
            control: PerformControl::Times(count_expr),
            body,
            span,
        } = st
            && stmts_have_entry_for_goto(body)
        {
            expand_perform_times_for_goto(count_expr, body, *span, &mut out, counters, interner);
        } else {
            out.push(st.clone());
        }
    }
    out
}

/// Expands a single `PERFORM <count_expr> TIMES` containing `ENTRY FOR GO TO` into explicit loop statements.
///
/// # Arguments
///
/// * `count_expr` - Iteration count expression.
/// * `body` - Inline `PERFORM` body statements.
/// * `sp` - Source span of the `PERFORM` statement.
/// * `out` - Destination statement vector.
/// * `counters` - Output synthesized counter `(SymbolId, SourceSpan)` list.
/// * `interner` - Mutable symbol interner.
fn expand_perform_times_for_goto(
    count_expr: &Expr,
    body: &[Stmt],
    sp: SourceSpan,
    out: &mut Vec<Stmt>,
    counters: &mut Vec<(SymbolId, SourceSpan)>,
    interner: &mut SymbolInterner,
) {
    use coblang_syntax::ast::{
        AbbrevRhs, BinaryOp, Condition, DataRefModifier, NegationMode, QualifiedName, RelOp,
        RoundedTarget, RoundingSpec, SizeErrorHandlers, ValueAtom,
    };

    let idx = counters.len();
    let fallback_sym = SymbolId::new(0);
    let cnt_sym = interner
        .intern(&format!("__COBLANG_GOTO_CNT_{idx}"))
        .unwrap_or(fallback_sym);
    let top_sym = interner
        .intern(&format!("__COBLANG_PERF_TOP_{idx}"))
        .unwrap_or(fallback_sym);
    let step_sym = interner
        .intern(&format!("__COBLANG_PERF_STEP_{idx}"))
        .unwrap_or(fallback_sym);
    let end_sym = interner
        .intern(&format!("__COBLANG_PERF_END_{idx}"))
        .unwrap_or(fallback_sym);
    let zero_sym = interner.intern("0").unwrap_or(fallback_sym);
    let one_sym = interner.intern("1").unwrap_or(fallback_sym);
    counters.push((cnt_sym, sp));
    let cnt_dref = DataRef {
        name: QualifiedName {
            base: cnt_sym,
            qualifiers: Vec::new(),
            span: sp,
        },
        subscripts: Vec::new(),
        refmod: None,
        modifier: DataRefModifier::Plain,
        span: sp,
    };
    out.push(Stmt::Compute {
        targets: vec![RoundedTarget {
            target: cnt_dref.clone(),
            rounding: RoundingSpec::Unrounded,
        }],
        expr: count_expr.clone(),
        size_error: SizeErrorHandlers::default(),
        span: sp,
    });
    out.push(Stmt::EntryForGoTo {
        entry_name: top_sym,
        span: sp,
    });
    out.push(Stmt::If {
        condition: Condition::Relation {
            subject: Expr::Data(cnt_dref.clone()),
            op: RelOp::Le,
            rhs: AbbrevRhs::Leaf {
                negated: NegationMode::Positive,
                op: None,
                object: Expr::Literal {
                    atom: ValueAtom::Integer(zero_sym),
                    span: sp,
                },
                span: sp,
            },
            span: sp,
        },
        then_body: vec![Stmt::GoToEntry {
            targets: vec![(end_sym, sp)],
            depending_on: None,
            span: sp,
        }],
        else_body: Vec::new(),
        span: sp,
    });
    let inner = flatten_stmts_for_goto_entries(body, counters, interner);
    out.extend(rewrite_exit_perform_for_goto(&inner, step_sym, end_sym));
    out.push(Stmt::EntryForGoTo {
        entry_name: step_sym,
        span: sp,
    });
    out.push(Stmt::Compute {
        targets: vec![RoundedTarget {
            target: cnt_dref.clone(),
            rounding: RoundingSpec::Unrounded,
        }],
        expr: Expr::Binary {
            op: BinaryOp::Sub,
            lhs: Box::new(Expr::Data(cnt_dref)),
            rhs: Box::new(Expr::Literal {
                atom: ValueAtom::Integer(one_sym),
                span: sp,
            }),
            span: sp,
        },
        size_error: SizeErrorHandlers::default(),
        span: sp,
    });
    out.push(Stmt::GoToEntry {
        targets: vec![(top_sym, sp)],
        depending_on: None,
        span: sp,
    });
    out.push(Stmt::EntryForGoTo {
        entry_name: end_sym,
        span: sp,
    });
}

/// Rewrites `EXIT PERFORM` and `EXIT PERFORM CYCLE` inside a flattened `PERFORM` body into `GoToEntry` jumps.
///
/// # Arguments
///
/// * `stmts` - Flattened body statements.
/// * `step_sym` - Target label symbol for `EXIT PERFORM CYCLE`.
/// * `end_sym` - Target label symbol for `EXIT PERFORM`.
fn rewrite_exit_perform_for_goto(
    stmts: &[Stmt],
    step_sym: SymbolId,
    end_sym: SymbolId,
) -> Vec<Stmt> {
    use coblang_syntax::ast::ExitKind;

    stmts
        .iter()
        .map(|st| match st {
            Stmt::Exit {
                kind: ExitKind::PerformBreak,
                span,
            } => Stmt::GoToEntry {
                targets: vec![(end_sym, *span)],
                depending_on: None,
                span: *span,
            },
            Stmt::Exit {
                kind: ExitKind::PerformCycle,
                span,
            } => Stmt::GoToEntry {
                targets: vec![(step_sym, *span)],
                depending_on: None,
                span: *span,
            },
            Stmt::If {
                condition,
                then_body,
                else_body,
                span,
            } => Stmt::If {
                condition: condition.clone(),
                then_body: rewrite_exit_perform_for_goto(then_body, step_sym, end_sym),
                else_body: rewrite_exit_perform_for_goto(else_body, step_sym, end_sym),
                span: *span,
            },
            _ => st.clone(),
        })
        .collect()
}

/// Returns `true` if any sentence in `proc_div` contains `Stmt::Entry` or `Stmt::EntryForGoTo`.
///
/// # Arguments
///
/// * `proc_div` - Inspected [`ProcedureDivision`].
#[must_use]
fn proc_has_top_entry(proc_div: &ProcedureDivision) -> bool {
    let in_sents = |sents: &[Sentence]| {
        sents.iter().any(|s| {
            s.statements
                .iter()
                .any(|st| matches!(st, Stmt::Entry { .. }))
                || stmts_have_entry_for_goto(&s.statements)
        })
    };
    in_sents(&proc_div.initial_sentences)
        || proc_div.paragraphs.iter().any(|p| in_sents(&p.sentences))
        || proc_div.sections.iter().any(|sec| {
            in_sents(&sec.initial_sentences)
                || sec.paragraphs.iter().any(|p| in_sents(&p.sentences))
        })
}

/// Splits `sentences` whenever a top-level `Stmt::Entry` or `Stmt::EntryForGoTo` is encountered,
/// returning `(leading_sentences, synthetic_entry_paragraphs)`.
///
/// # Arguments
///
/// * `sentences` - Source sentence list.
/// * `counter` - Monotonic synthetic paragraph counter.
/// * `interner` - Mutable symbol interner.
fn split_sentences_at_entries(
    sentences: &[Sentence],
    counter: &mut u32,
    interner: &mut SymbolInterner,
) -> (Vec<Sentence>, Vec<Paragraph>) {
    let mut head_sents: Vec<Sentence> = Vec::new();
    let mut synth_paras: Vec<(SymbolId, Vec<Sentence>, SourceSpan)> = Vec::new();

    for sent in sentences {
        let mut cur_stmts: Vec<Stmt> = Vec::new();
        for st in &sent.statements {
            match st {
                Stmt::Entry { entry_name, .. } => {
                    if !cur_stmts.is_empty() {
                        let part = Sentence {
                            statements: std::mem::take(&mut cur_stmts),
                            span: sent.span,
                        };
                        if let Some(last_p) = synth_paras.last_mut() {
                            last_p.1.push(part);
                        } else {
                            head_sents.push(part);
                        }
                    }
                    let p_name = interner
                        .intern(&format!("__COBLANG_ALT_ENTRY_{}", *counter))
                        .unwrap_or(*entry_name);
                    *counter = counter.saturating_add(1);
                    synth_paras.push((p_name, Vec::new(), st.span()));
                    cur_stmts.push(st.clone());
                }
                Stmt::EntryForGoTo { entry_name, span } => {
                    if !cur_stmts.is_empty() {
                        let part = Sentence {
                            statements: std::mem::take(&mut cur_stmts),
                            span: sent.span,
                        };
                        if let Some(last_p) = synth_paras.last_mut() {
                            last_p.1.push(part);
                        } else {
                            head_sents.push(part);
                        }
                    }
                    let raw = interner.resolve_original(*entry_name).unwrap_or("");
                    let p_name = interner
                        .intern(&format!("__COBLANG_ALT_ENTRY_GOTO_{raw}"))
                        .unwrap_or(*entry_name);
                    synth_paras.push((p_name, Vec::new(), *span));
                }
                _ => cur_stmts.push(st.clone()),
            }
        }
        if !cur_stmts.is_empty() || synth_paras.is_empty() {
            let part = Sentence {
                statements: cur_stmts,
                span: sent.span,
            };
            if let Some(last_p) = synth_paras.last_mut() {
                last_p.1.push(part);
            } else {
                head_sents.push(part);
            }
        }
    }

    let built = synth_paras
        .into_iter()
        .map(|(name, sents, span)| Paragraph {
            name,
            sentences: sents,
            span,
        })
        .collect();
    (head_sents, built)
}

/// Lowers ISO/IEC 1989:2023 `VALIDATE target-1 ...` across Format, Content (`88` `VALID`/`INVALID`),
/// Relation (`INVALID WHEN`), `PRESENT WHEN`, `DEFAULT`, `VALIDATE-STATUS`, and `DESTINATION` rules.
///
/// # Arguments
///
/// * `targets` - Validated data item references.
/// * `span` - Enclosing statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Shared unit lowering context.
pub(crate) fn lower_validate_stmt(
    targets: &[DataRef],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    for target in targets {
        let Some(root_pl) = crate::lower_hir::resolve_place_allow_table(target, ctx) else {
            continue;
        };
        let active_subs = root_pl.subscripts.clone();
        collect_validate_subtree(&root_pl, root_pl.item, &active_subs, span, out, ctx);
    }
}

/// Recursively emits `VALIDATE` checks across `cur_id` and all non-redefining subordinate items,
/// generating runtime `1..=bound` loops across unsubscripted `OCCURS` dimensions and stepping `VARYING` items.
///
/// # Arguments
///
/// * `root_pl` - Root target [`HirPlace`] (preserving optional root `refmod`).
/// * `cur_id` - Current [`DataItemId`] in the validated subtree.
/// * `active_subs` - Active occurrence `(subscript_expr, stride)` pairs resolved for ancestor dimensions.
/// * `span` - Enclosing statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Shared unit lowering context.
fn collect_validate_subtree(
    root_pl: &HirPlace,
    cur_id: DataItemId,
    active_subs: &[(HirExpr, u32)],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let target_items: Vec<_> = ctx
        .layout
        .items
        .iter()
        .skip(cur_id.as_u32() as usize)
        .take(1)
        .cloned()
        .collect();
    for cur_item in target_items {
        if active_subs.len() < cur_item.dimensions.len() {
            let dim_idx = active_subs.len();
            for dim in cur_item.dimensions.iter().skip(dim_idx).take(1) {
                emit_validate_occurs_loop(
                    root_pl,
                    cur_id,
                    dim,
                    dim_idx,
                    active_subs,
                    (span, out),
                    ctx,
                );
            }
        } else {
            let subs: Vec<(HirExpr, u32)> = cur_item
                .dimensions
                .iter()
                .enumerate()
                .filter_map(|(i, d)| {
                    active_subs
                        .get(i)
                        .map(|(sub_e, _)| (sub_e.clone(), d.element_byte_stride))
                })
                .collect();
            let item_pl = HirPlace {
                item: cur_item.id,
                static_offset: cur_item.byte_offset,
                subscripts: subs,
                refmod: if cur_id == root_pl.item {
                    root_pl.refmod.clone()
                } else {
                    None
                },
                effective_ty: if cur_id == root_pl.item {
                    root_pl.effective_ty.clone()
                } else {
                    cur_item.ty
                },
                check_mask: ExceptionCheckMask::NONE,
                span,
            };
            let rule = ctx
                .layout
                .validation_rules
                .get(&cur_id)
                .cloned()
                .unwrap_or_default();
            lower_validate_single_item(&item_pl, &rule, span, out, ctx);

            let children: Vec<DataItemId> = ctx
                .layout
                .items
                .iter()
                .filter(|it| it.parent == Some(cur_id) && it.redefines.is_none())
                .map(|it| it.id)
                .collect();
            for child_id in children {
                collect_validate_subtree(root_pl, child_id, active_subs, span, out, ctx);
            }
        }
    }
}

/// Wraps [`collect_validate_subtree`] in a `1..=bound` [`HirStmt::Loop`] for dimension `dim_idx` of `cur_id`,
/// initializing and stepping any `OCCURS ... VARYING` index items declared on that dimension.
///
/// # Arguments
///
/// * `root_pl` - Root target [`HirPlace`].
/// * `cur_id` - Current [`DataItemId`] introducing or inheriting `dim_idx`.
/// * `dim` - [`coblang_hir::HirOccursDim`] metadata for `dim_idx`.
/// * `dim_idx` - Zero-based `OCCURS` dimension index.
/// * `active_subs` - Outer active subscripts (`len == dim_idx`).
/// * `span_and_out` - `(span, out)` statement span and output vector.
/// * `ctx` - Shared unit lowering context.
fn emit_validate_occurs_loop(
    root_pl: &HirPlace,
    cur_id: DataItemId,
    dim: &coblang_hir::HirOccursDim,
    dim_idx: usize,
    active_subs: &[(HirExpr, u32)],
    span_and_out: (SourceSpan, &mut Vec<HirStmt>),
    ctx: &mut UnitLowerCtx<'_>,
) {
    let (span, out) = span_and_out;
    let i64_ty = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let occ_pl = alloc_temp_place(i64_ty, span, ctx);
    let one_sym = ctx.interner.intern("1").unwrap_or(ctx.unit_name);
    let one_expr = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: one_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span,
    };
    out.push(HirStmt::AssignArith {
        targets: vec![(occ_pl.clone(), HirRounding::Truncate)],
        expr: one_expr.clone(),
        on_size_error: Vec::new(),
        not_on_size_error: Vec::new(),
        span,
    });

    let bound_expr = if let Some(odo_it) = dim
        .depending_on
        .and_then(|odo_id| ctx.layout.items.get(odo_id.as_u32() as usize))
    {
        HirExpr::Place(HirPlace {
            item: odo_it.id,
            static_offset: odo_it.byte_offset,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty: odo_it.ty.clone(),
            check_mask: ExceptionCheckMask::NONE,
            span,
        })
    } else {
        let max_sym = ctx.interner.intern(&dim.max.to_string()).unwrap_or(one_sym);
        HirExpr::Const {
            value: HirConstValue::Decimal {
                text: max_sym,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::UnsignedOrEmbedded,
            },
            span,
        }
    };

    let mut cycle_step = Vec::new();
    emit_varying_inits_and_steps(cur_id, dim_idx, &one_expr, span, out, &mut cycle_step, ctx);
    cycle_step.push(HirStmt::AssignArith {
        targets: vec![(occ_pl.clone(), HirRounding::Truncate)],
        expr: HirExpr::Binary {
            op: HirBinOp::Add,
            lhs: Box::new(HirExpr::Place(occ_pl.clone())),
            rhs: Box::new(one_expr),
            span,
        },
        on_size_error: Vec::new(),
        not_on_size_error: Vec::new(),
        span,
    });

    let mut next_subs = active_subs.to_vec();
    next_subs.push((HirExpr::Place(occ_pl.clone()), dim.element_byte_stride));
    let mut loop_body = Vec::new();
    collect_validate_subtree(root_pl, cur_id, &next_subs, span, &mut loop_body, ctx);
    out.push(HirStmt::Loop {
        kind: coblang_hir::HirLoopKind::InternalAfterTier,
        test_before: coblang_hir::HirLoopTest::Before,
        until: HirCondition::Compare {
            op: HirRelOp::Gt,
            lhs: HirExpr::Place(occ_pl),
            rhs: bound_expr,
        },
        body: loop_body,
        cycle_step,
        span,
    });
}

/// Emits pre-loop `FROM` initializations and latch `BY` increments for `OCCURS ... VARYING` items on `(cur_id, dim_idx)`.
///
/// # Arguments
///
/// * `cur_id` - Item whose `dim_idx` dimension is being looped.
/// * `dim_idx` - Zero-based `OCCURS` dimension index.
/// * `one_expr` - Default integer `1` expression.
/// * `span` - Statement span.
/// * `pre_out` - Pre-loop initialization [`HirStmt`] accumulator.
/// * `cycle_step` - Loop latch increment [`HirStmt`] accumulator.
/// * `ctx` - Shared unit lowering context.
fn emit_varying_inits_and_steps(
    cur_id: DataItemId,
    dim_idx: usize,
    one_expr: &HirExpr,
    span: SourceSpan,
    pre_out: &mut Vec<HirStmt>,
    cycle_step: &mut Vec<HirStmt>,
    ctx: &UnitLowerCtx<'_>,
) {
    let mut owner_id = cur_id;
    while let Some(pid) = ctx
        .layout
        .items
        .get(owner_id.as_u32() as usize)
        .and_then(|it| it.parent)
    {
        if ctx
            .layout
            .items
            .get(pid.as_u32() as usize)
            .is_some_and(|pit| pit.dimensions.len() > dim_idx)
        {
            owner_id = pid;
        } else {
            break;
        }
    }
    let Some(specs) = ctx.layout.occurs_varying.get(&(owner_id, dim_idx)).cloned() else {
        return;
    };
    for vspec in specs {
        for idx_it in ctx
            .layout
            .items
            .iter()
            .skip(vspec.index_item.as_u32() as usize)
            .take(1)
            .cloned()
        {
            let idx_pl = HirPlace {
                item: idx_it.id,
                static_offset: idx_it.byte_offset,
                subscripts: Vec::new(),
                refmod: None,
                effective_ty: idx_it.ty,
                check_mask: ExceptionCheckMask::NONE,
                span,
            };
            let default_from = one_expr.clone();
            let default_by = one_expr.clone();
            let from_e = vspec
                .from
                .as_ref()
                .and_then(|a| {
                    crate::m17_charset::atom_to_hir_const_m17(a, ctx.scope, ctx.symtab, ctx.dialect)
                })
                .map_or(default_from, |value| HirExpr::Const { value, span });
            let by_e = vspec
                .by
                .as_ref()
                .and_then(|a| {
                    crate::m17_charset::atom_to_hir_const_m17(a, ctx.scope, ctx.symtab, ctx.dialect)
                })
                .map_or(default_by, |value| HirExpr::Const { value, span });
            pre_out.push(HirStmt::AssignArith {
                targets: vec![(idx_pl.clone(), HirRounding::Truncate)],
                expr: from_e,
                on_size_error: Vec::new(),
                not_on_size_error: Vec::new(),
                span,
            });
            cycle_step.push(HirStmt::AssignArith {
                targets: vec![(idx_pl.clone(), HirRounding::Truncate)],
                expr: HirExpr::Binary {
                    op: HirBinOp::Add,
                    lhs: Box::new(HirExpr::Place(idx_pl)),
                    rhs: Box::new(by_e),
                    span,
                },
                on_size_error: Vec::new(),
                not_on_size_error: Vec::new(),
                span,
            });
        }
    }
}

/// Resolves a qualified symbol path `[base, qual1, ...]` to a [`HirPlace`], reusing `active_subs` for table dimensions.
///
/// # Arguments
///
/// * `path` - Qualified symbol path.
/// * `active_subs` - Active occurrence subscripts from the enclosing `VALIDATE` loop.
/// * `span` - Source span.
/// * `ctx` - Shared unit lowering context.
fn resolve_path_place(
    path: &[SymbolId],
    active_subs: &[(HirExpr, u32)],
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirPlace> {
    let base = path.first().copied().unwrap_or(ctx.unit_name);
    let quals = path.get(1..).unwrap_or(&[]);
    let crate::symbols::ResolvedSymbol::DataItem(item_id) =
        ctx.symtab
            .resolve_symbol(ctx.scope, base, quals, span, ctx.interner, ctx.sink)?
    else {
        return None;
    };
    let one_sym = ctx.interner.intern("1").unwrap_or(ctx.unit_name);
    let one_sub = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: one_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span,
    };
    ctx.layout.items.get(item_id.as_u32() as usize).map(|it| {
        let subs = it
            .dimensions
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let default_sub = one_sub.clone();
                let sub_e = active_subs.get(i).map_or(default_sub, |(e, _)| e.clone());
                (sub_e, d.element_byte_stride)
            })
            .collect();
        HirPlace {
            item: it.id,
            static_offset: it.byte_offset,
            subscripts: subs,
            refmod: None,
            effective_ty: it.ty.clone(),
            check_mask: ExceptionCheckMask::NONE,
            span,
        }
    })
}

/// Emits the 5-stage ISO validation sequence for a single `item_pl` and its [`DataValidationRule`].
///
/// # Arguments
///
/// * `item_pl` - Validated data item [`HirPlace`].
/// * `rule` - Associated [`DataValidationRule`].
/// * `span` - Enclosing statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Shared unit lowering context.
fn lower_validate_single_item(
    item_pl: &HirPlace,
    rule: &DataValidationRule,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let spec_opt = rule.spec.as_ref();
    let status_clauses: &[ValidateStatusClause] =
        spec_opt.map_or(&[], |s| s.status_clauses.as_slice());

    for sc in status_clauses {
        if sc.error_value.is_none()
            && let Some(st_pl) = resolve_path_place(&sc.target, &item_pl.subscripts, span, ctx)
        {
            let zero_src = status_code_expr(&st_pl, "0", span, ctx.interner, ctx.unit_name);
            out.push(HirStmt::Move {
                src: zero_src,
                dst: st_pl,
                span,
            });
        }
    }

    let def_const_opt = spec_opt
        .and_then(|s| s.default_value.as_ref())
        .and_then(|dv| match dv {
            ValidateDefaultSpec::NoneSpec => None,
            ValidateDefaultSpec::Atom(atom) => {
                crate::m17_charset::atom_to_hir_const_m17(atom, ctx.scope, ctx.symtab, ctx.dialect)
            }
        });

    let dest_places: Vec<HirPlace> = spec_opt
        .map_or(&[][..], |s| s.destinations.as_slice())
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            if let Some(Some(dref)) = spec_opt.and_then(|s| s.destination_refs.get(i)) {
                resolve_place(dref, ctx)
            } else {
                resolve_path_place(p, &item_pl.subscripts, span, ctx)
            }
        })
        .collect();

    let mut body = Vec::new();
    let flag_ty = HirType::Alphanumeric {
        byte_len: 1,
        justified: JustifiedSpec::Left,
    };
    let err_flag = alloc_temp_place(flag_ty, span, ctx);
    body.push(HirStmt::Move {
        src: bytes_const(b"0", span),
        dst: err_flag.clone(),
        span,
    });

    if let Some(def_c) = &def_const_opt {
        body.push(HirStmt::If {
            cond: HirCondition::Compare {
                op: HirRelOp::Eq,
                lhs: HirExpr::Place(item_pl.clone()),
                rhs: HirExpr::Const {
                    value: HirConstValue::Figurative(HirFigurative::Space),
                    span,
                },
            },
            then_body: vec![HirStmt::Move {
                src: HirExpr::Const {
                    value: def_c.clone(),
                    span,
                },
                dst: item_pl.clone(),
                span,
            }],
            else_body: Vec::new(),
            span,
        });
    }

    emit_validate_stage_checks(item_pl, &err_flag, rule, span, &mut body, ctx);
    finalize_validate_destinations_and_presence(
        item_pl,
        err_flag,
        &dest_places,
        def_const_opt,
        spec_opt.and_then(|s| s.present_when.as_deref()),
        (body, span),
        (out, ctx),
    );
}

/// Emits Stage 4 (`DESTINATION` transfer on valid) and wraps `body` in `PRESENT WHEN` when configured.
///
/// # Arguments
///
/// * `item_pl` - Validated data item [`HirPlace`].
/// * `err_flag` - Per-item `"0"`/`"1"` error flag place.
/// * `dest_places` - Resolved `DESTINATION` places.
/// * `def_const_opt` - Optional resolved `DEFAULT` constant.
/// * `present_when` - Optional `PRESENT WHEN` AST condition.
/// * `body_and_span` - `(body, span)` pair.
/// * `out_and_ctx` - `(out, ctx)` pair.
fn finalize_validate_destinations_and_presence(
    item_pl: &HirPlace,
    err_flag: HirPlace,
    dest_places: &[HirPlace],
    def_const_opt: Option<HirConstValue>,
    present_when: Option<&coblang_syntax::ast::Condition>,
    body_and_span: (Vec<HirStmt>, SourceSpan),
    out_and_ctx: (&mut Vec<HirStmt>, &mut UnitLowerCtx<'_>),
) {
    let (mut body, span) = body_and_span;
    let (out, ctx) = out_and_ctx;
    if !dest_places.is_empty() {
        let moves: Vec<HirStmt> = dest_places
            .iter()
            .map(|dpl| HirStmt::Move {
                src: HirExpr::Place(item_pl.clone()),
                dst: dpl.clone(),
                span,
            })
            .collect();
        body.push(HirStmt::If {
            cond: HirCondition::Compare {
                op: HirRelOp::Eq,
                lhs: HirExpr::Place(err_flag),
                rhs: bytes_const(b"0", span),
            },
            then_body: moves,
            else_body: Vec::new(),
            span,
        });
    }

    if let Some(pres_ast) = present_when {
        let pres_hir = lower_condition(pres_ast, ctx);
        let absent_moves: Vec<HirStmt> = def_const_opt.map_or_else(Vec::new, |def_c| {
            dest_places
                .iter()
                .map(|dpl| HirStmt::Move {
                    src: HirExpr::Const {
                        value: def_c.clone(),
                        span,
                    },
                    dst: dpl.clone(),
                    span,
                })
                .collect()
        });
        out.push(HirStmt::If {
            cond: pres_hir,
            then_body: body,
            else_body: absent_moves,
            span,
        });
    } else {
        out.extend(body);
    }
}

/// Emits Stage 1 (Format), Stage 2 (`88` `VALID`/`INVALID` Content), and Stage 3 (`INVALID WHEN` Relation) checks.
///
/// # Arguments
///
/// * `item_pl` - Validated data item [`HirPlace`].
/// * `err_flag` - Per-item `"0"`/`"1"` error flag place.
/// * `rule` - Associated [`DataValidationRule`].
/// * `span` - Enclosing statement span.
/// * `body` - Output [`HirStmt`] vector.
/// * `ctx` - Shared unit lowering context.
fn emit_validate_stage_checks(
    item_pl: &HirPlace,
    err_flag: &HirPlace,
    rule: &DataValidationRule,
    span: SourceSpan,
    body: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let spec_opt = rule.spec.as_ref();
    let status_clauses: &[ValidateStatusClause] =
        spec_opt.map_or(&[], |s| s.status_clauses.as_slice());

    let fmt_class_opt = match &item_pl.effective_ty {
        HirType::ZonedDecimal { .. } | HirType::PackedDecimal { .. } => Some("NUMERIC"),
        HirType::Alphabetic { .. } => Some("ALPHABETIC"),
        _ => None,
    };
    if let Some(cls_name) = fmt_class_opt {
        let cls_sym = ctx.interner.intern(cls_name).unwrap_or(ctx.unit_name);
        let on_fmt_err = build_validate_failure_stmts(
            (err_flag, &item_pl.subscripts),
            status_clauses,
            ValidateStageFilter::Format,
            "1",
            ExceptionCode::EcValidateFormat,
            span,
            ctx,
        );
        body.push(HirStmt::If {
            cond: HirCondition::Not(Box::new(HirCondition::ClassCheck {
                expr: HirExpr::Place(item_pl.clone()),
                class_name: cls_sym,
            })),
            then_body: on_fmt_err,
            else_body: Vec::new(),
            span,
        });
    }

    emit_validate_content_88_checks(item_pl, err_flag, rule, status_clauses, span, body, ctx);

    if let Some(inv_ast) = spec_opt.and_then(|s| s.invalid_when.as_deref()) {
        let inv_hir = lower_condition(inv_ast, ctx);
        let on_rel_err = build_validate_failure_stmts(
            (err_flag, &item_pl.subscripts),
            status_clauses,
            ValidateStageFilter::Relation,
            "3",
            ExceptionCode::EcValidateRelation,
            span,
            ctx,
        );
        body.push(HirStmt::If {
            cond: HirCondition::And(
                Box::new(HirCondition::Compare {
                    op: HirRelOp::Eq,
                    lhs: HirExpr::Place(err_flag.clone()),
                    rhs: bytes_const(b"0", span),
                }),
                Box::new(inv_hir),
            ),
            then_body: on_rel_err,
            else_body: Vec::new(),
            span,
        });
    }
}

/// Emits Stage 2 (`88` `VALID` and `88` `INVALID`) content validation checks.
///
/// # Arguments
///
/// * `item_pl` - Validated data item [`HirPlace`].
/// * `err_flag` - Per-item `"0"`/`"1"` error flag place.
/// * `rule` - Associated [`DataValidationRule`].
/// * `status_clauses` - Attached [`ValidateStatusClause`] rules.
/// * `span` - Enclosing statement span.
/// * `body` - Output [`HirStmt`] vector.
/// * `ctx` - Shared unit lowering context.
fn emit_validate_content_88_checks(
    item_pl: &HirPlace,
    err_flag: &HirPlace,
    rule: &DataValidationRule,
    status_clauses: &[ValidateStatusClause],
    span: SourceSpan,
    body: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if !rule.valid_88_indices.is_empty() {
        let valid_disj = build_88_disjunction(item_pl, &rule.valid_88_indices, span, ctx);
        let on_cnt_err = build_validate_failure_stmts(
            (err_flag, &item_pl.subscripts),
            status_clauses,
            ValidateStageFilter::Content,
            "2",
            ExceptionCode::EcValidateContent,
            span,
            ctx,
        );
        body.push(HirStmt::If {
            cond: HirCondition::And(
                Box::new(HirCondition::Compare {
                    op: HirRelOp::Eq,
                    lhs: HirExpr::Place(err_flag.clone()),
                    rhs: bytes_const(b"0", span),
                }),
                Box::new(HirCondition::Not(Box::new(valid_disj))),
            ),
            then_body: on_cnt_err,
            else_body: Vec::new(),
            span,
        });
    }
    if !rule.invalid_88_indices.is_empty() {
        let inv_disj = build_88_disjunction(item_pl, &rule.invalid_88_indices, span, ctx);
        let on_cnt_err = build_validate_failure_stmts(
            (err_flag, &item_pl.subscripts),
            status_clauses,
            ValidateStageFilter::Content,
            "2",
            ExceptionCode::EcValidateContent,
            span,
            ctx,
        );
        body.push(HirStmt::If {
            cond: HirCondition::And(
                Box::new(HirCondition::Compare {
                    op: HirRelOp::Eq,
                    lhs: HirExpr::Place(err_flag.clone()),
                    rhs: bytes_const(b"0", span),
                }),
                Box::new(inv_disj),
            ),
            then_body: on_cnt_err,
            else_body: Vec::new(),
            span,
        });
    }
}

/// Builds a disjunction (`OR`) of level-`88` range predicates against `item_pl`.
///
/// # Arguments
///
/// * `item_pl` - Parent item [`HirPlace`].
/// * `indices` - Indices into `ctx.layout.conditions_88`.
/// * `span` - Source span.
/// * `ctx` - Shared unit lowering context.
#[must_use]
fn build_88_disjunction(
    item_pl: &HirPlace,
    indices: &[usize],
    span: SourceSpan,
    ctx: &UnitLowerCtx<'_>,
) -> HirCondition {
    let subj = HirExpr::Place(item_pl.clone());
    let mut acc: Option<HirCondition> = None;
    for c88 in indices
        .iter()
        .filter_map(|&idx| ctx.layout.conditions_88.get(idx))
    {
        for (lo, hi_opt) in &c88.ranges {
            let lo_e = HirExpr::Const {
                value: lo.clone(),
                span,
            };
            let range_cond = if let Some(hi) = hi_opt {
                HirCondition::And(
                    Box::new(HirCondition::Compare {
                        op: HirRelOp::Ge,
                        lhs: subj.clone(),
                        rhs: lo_e,
                    }),
                    Box::new(HirCondition::Compare {
                        op: HirRelOp::Le,
                        lhs: subj.clone(),
                        rhs: HirExpr::Const {
                            value: hi.clone(),
                            span,
                        },
                    }),
                )
            } else {
                HirCondition::Compare {
                    op: HirRelOp::Eq,
                    lhs: subj.clone(),
                    rhs: lo_e,
                }
            };
            acc = Some(match acc {
                None => range_cond,
                Some(existing) => HirCondition::Or(Box::new(existing), Box::new(range_cond)),
            });
        }
    }
    acc.unwrap_or(HirCondition::BoolConst(HirTruthValue::False))
}

/// Builds failure statements setting `err_flag = "1"`, updating matching `VALIDATE-STATUS` targets,
/// and raising `ec_code` (evaluated against active `>>TURN` masks at runtime).
///
/// # Arguments
///
/// * `err_and_subs` - `(err_flag, active_subs)` pair.
/// * `status_clauses` - Attached [`ValidateStatusClause`] rules.
/// * `stage` - Failing stage (`Format`, `Content`, `Relation`).
/// * `default_code_ascii` - Default ASCII digit code (`"1"`, `"2"`, or `"3"`).
/// * `ec_code` - ISO `EC-VALIDATE-*` [`ExceptionCode`].
/// * `span` - Source span.
/// * `ctx` - Shared unit lowering context.
fn build_validate_failure_stmts(
    err_and_subs: (&HirPlace, &[(HirExpr, u32)]),
    status_clauses: &[ValidateStatusClause],
    stage: ValidateStageFilter,
    default_code_ascii: &str,
    ec_code: ExceptionCode,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<HirStmt> {
    let (err_flag, active_subs) = err_and_subs;
    let mut stmts = vec![HirStmt::Move {
        src: bytes_const(b"1", span),
        dst: err_flag.clone(),
        span,
    }];

    for sc in status_clauses {
        if (sc.stage == ValidateStageFilter::All || sc.stage == stage)
            && let Some(st_pl) = resolve_path_place(&sc.target, active_subs, span, ctx)
        {
            let src = if let Some(atom) = &sc.error_value
                && let Some(cval) = crate::m17_charset::atom_to_hir_const_m17(
                    atom,
                    ctx.scope,
                    ctx.symtab,
                    ctx.dialect,
                ) {
                HirExpr::Const { value: cval, span }
            } else {
                status_code_expr(
                    &st_pl,
                    default_code_ascii,
                    span,
                    ctx.interner,
                    ctx.unit_name,
                )
            };
            stmts.push(HirStmt::Move {
                src,
                dst: st_pl,
                span,
            });
        }
    }

    let location_sym = ctx.current_location_prefix_sym();
    let statement_sym = ctx.interner.intern("VALIDATE").unwrap_or(ctx.unit_name);
    stmts.push(HirStmt::Raise(HirRaiseStmt {
        target: HirRaiseTarget::EcCode(ec_code.to_abi_id()),
        location_sym,
        statement_sym,
        span,
    }));
    stmts.push(HirStmt::CheckException(HirCheckExceptionStmt {
        location_sym,
        statement_sym,
        span,
    }));
    stmts
}

/// Builds a numeric or alphanumeric status-code constant matching `dst_pl`'s category.
///
/// # Arguments
///
/// * `dst_pl` - Status destination [`HirPlace`].
/// * `digit_str` - Single-digit ASCII code (`"0"`..`"3"`).
/// * `span` - Source span.
/// * `interner` - Mutable symbol interner.
/// * `fallback_sym` - Fallback [`SymbolId`] if interning is unavailable.
#[must_use]
fn status_code_expr(
    dst_pl: &HirPlace,
    digit_str: &str,
    span: SourceSpan,
    interner: &mut SymbolInterner,
    fallback_sym: SymbolId,
) -> HirExpr {
    if dst_pl.effective_ty.category() == DataCategory::Numeric {
        let sym = interner.intern(digit_str).unwrap_or(fallback_sym);
        HirExpr::Const {
            value: HirConstValue::Decimal {
                text: sym,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::UnsignedOrEmbedded,
            },
            span,
        }
    } else {
        bytes_const(digit_str.as_bytes(), span)
    }
}
