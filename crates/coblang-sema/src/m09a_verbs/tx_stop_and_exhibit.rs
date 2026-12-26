//! Cohesive `tx_stop_and_exhibit` submodule for `m09a_verbs`.

use super::ExhibitStmtSpec;
use crate::lower_hir::{UnitLowerCtx, lower_expr_with_cat};
use crate::m8_flow::alloc_temp_place;
use coblang_common::{ScaleFactor, SourceSpan, SymbolId};
use coblang_diag::SymbolInterner;
use coblang_hir::{
    BlankZeroSpec, HirAdvancing, HirCondition, HirConstValue, HirDisplayDevice, HirEnvTargetKind,
    HirExpr, HirRelOp, HirStmt, HirType, JustifiedSpec, NumericSignSpec, Signedness,
    TruncationPolicy,
};
use coblang_syntax::ast::{
    DataRef, ExhibitNamedMode, Expr, Paragraph, ProcedureDivision, Sentence, Stmt,
};

/// Emits `-Wobsolete` diagnostics for `STOP <identifier>` and `STOP <literal>` (`syn_misc/0098`).
///
/// # Arguments
///
/// * `lit_expr` - AST operand expression following `STOP`.
/// * `op_hir` - Lowered [`HirExpr`] distinguishing storage items (`Place`) from constants (`Const`).
/// * `next_tok_span` - Lookahead token span following `lit_expr`.
/// * `ctx` - Shared unit lowering context.
pub(super) fn emit_stop_obsolete_diagnostics(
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

/// Lowers unconditional `EXHIBIT [NAMED] expr ...`.
///
/// # Arguments
///
/// * `spec` - Parsed [`ExhibitStmtSpec`].
/// * `device` - Resolved output stream (`Stdout` vs `Stderr`).
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Shared unit lowering context.
pub(super) fn lower_exhibit_always(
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
pub(super) fn coerce_exhibit_display_expr(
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
pub(super) fn lower_exhibit_changed(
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
pub(super) fn extract_exhibit_label(expr: &Expr, ctx: &UnitLowerCtx<'_>) -> Option<String> {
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
pub(super) fn resolve_upon_stream(
    upon: Option<SymbolId>,
    ctx: &UnitLowerCtx<'_>,
) -> HirDisplayDevice {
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
pub(super) fn map_specific_locale_env_key(cat: Option<&str>) -> Option<&'static str> {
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
pub(super) fn emit_set_env_pair(
    key: &[u8],
    val: HirExpr,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
) {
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
pub(super) fn bytes_const(bytes: &[u8], span: SourceSpan) -> HirExpr {
    HirExpr::Const {
        value: HirConstValue::Bytes(bytes.to_vec()),
        span,
    }
}

/// Returns `true` if `stmts` (recursively across `IF`/`EVALUATE`/`PERFORM`) contains `Stmt::EntryForGoTo`.
///
/// # Arguments
///
/// * `stmts` - Inspected statement slice.
#[must_use]
pub(super) fn stmts_have_entry_for_goto(stmts: &[Stmt]) -> bool {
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
pub(super) fn flatten_sents_for_goto_entries(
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
pub(super) fn flatten_stmts_for_goto_entries(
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
pub(super) fn expand_perform_times_for_goto(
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
pub(super) fn rewrite_exit_perform_for_goto(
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
pub(super) fn proc_has_top_entry(proc_div: &ProcedureDivision) -> bool {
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
pub(super) fn split_sentences_at_entries(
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
