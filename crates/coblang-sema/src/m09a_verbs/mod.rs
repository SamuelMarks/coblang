//! Milestone `09A` HIR desugaring for `STOP literal`, `CONTINUE AFTER`, `COMMIT`, `ROLLBACK`,
//! `SET LOCALE` / `SET ... FROM LOCALE`, and dialect `EXHIBIT [NAMED] [CHANGED]`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Submodule `goto_and_validate` of `m09a_verbs`.
mod goto_and_validate;
/// Submodule `tx_stop_and_exhibit` of `m09a_verbs`.
mod tx_stop_and_exhibit;

use crate::lower_hir::{
    UnitLowerCtx, lower_expr_with_cat, resolve_place, resolve_using_param_slice,
};
use crate::m8_flow::alloc_temp_place;
use crate::typecheck::{EditedTargetPolicy, validate_arith_category};
use coblang_common::{DigitCount, ScaleFactor, SourceSpan, SymbolId};
use coblang_diag::SymbolInterner;
use coblang_hir::{
    BlankZeroSpec, HirAcceptSourceKind, HirAcceptSpec, HirAcceptTarget, HirAdvancing,
    HirAltEntrySpec, HirBinOp, HirCallArg, HirCallReturning, HirCallSpec, HirCondition,
    HirConstValue, HirDecimalSign, HirDisplayDevice, HirEnvTargetKind, HirExpr, HirFigurative,
    HirRelOp, HirReturnMode, HirRounding, HirStmt, HirType, NumericSignSpec,
};
use coblang_syntax::ast::{
    DataRef, ExhibitChangedMode, ExhibitNamedMode, Expr, LocaleDefaultKind, LocaleSourceAst,
    Paragraph, ProcedureDivision, ProcedureSection, StopKind, UsingParam,
};

use self::goto_and_validate::collect_validate_subtree;
use self::tx_stop_and_exhibit::{
    bytes_const, emit_set_env_pair, emit_stop_obsolete_diagnostics, flatten_sents_for_goto_entries,
    lower_exhibit_always, lower_exhibit_changed, map_specific_locale_env_key, proc_has_top_entry,
    resolve_upon_stream, split_sentences_at_entries,
};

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
