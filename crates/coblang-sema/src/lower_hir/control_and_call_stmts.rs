//! Cohesive `control_and_call_stmts` submodule for `lower_hir`.

use super::arith_and_move_stmts::{count_arith_binops, maybe_warn_osvs_arith_expr};
use super::table_sort_and_misc::{
    fold_arith_operands, lower_arith_operand_expr, lower_size_error, map_rounding,
    resolve_giving_targets, resolve_place_with_policy,
};
use super::{
    AddParts, DivideParts, MultiplyParts, SubtractParts, UnitLowerCtx, is_arithmetic_osvs,
    lower_expr_with_cat, resolve_place, resolve_place_allow_table, unpack_bit_literal_chars,
};
use crate::layout::SolvedDataLayout;
use crate::symbols::ResolvedSymbol;
use crate::typecheck::{EditedTargetPolicy, SubscriptArityPolicy, validate_arith_category};
use coblang_common::{DataItemId, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode, WarningGroup};
use coblang_hir::{
    DataCategory, ExceptionCheckMask, HirBinOp, HirCondition, HirConstValue, HirDataItem, HirExpr,
    HirFigurative, HirInitFiller, HirInitValueMode, HirPlace, HirRelOp, HirRounding, HirStmt,
};
use coblang_syntax::ast::{
    CorrespondingMode, DataRef, DivideOrientation, Expr, FigurativeValue, InitializeFillerMode,
    InitializeValueMode, RoundedTarget, SizeErrorHandlers, ValueAtom,
};

/// Lowers an `ADD` statement.
///
/// # Arguments
///
/// * `parts` - Borrowed `ADD` AST parts.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_add_stmt(
    parts: &AddParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if parts.mode == CorrespondingMode::Table {
        validate_table_arith_operands_and_targets(
            parts.operands,
            parts.to_giving_mid,
            parts.to_targets,
            parts.giving_targets,
            ctx,
        );
        return;
    }
    if parts.mode == CorrespondingMode::Corresponding {
        lower_arith_corresponding(
            parts.operands,
            parts.to_targets,
            HirBinOp::Add,
            parts.size_error,
            parts.span,
            out,
            ctx,
        );
        return;
    }
    let sum_expr = fold_arith_operands(parts.operands, HirBinOp::Add, parts.span, ctx);
    if parts.giving_targets.is_empty() {
        if is_arithmetic_osvs(ctx.dialect) && count_arith_binops(&sum_expr) >= 1 {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Others,
                Some(parts.span),
                String::from("precision of result may change with arithmetic-osvs"),
            ));
        }
        emit_inplace_arith_targets(
            parts.to_targets,
            &sum_expr,
            HirBinOp::Add,
            parts.size_error,
            parts.span,
            out,
            ctx,
        );
    } else {
        let total = if let Some(mid) = parts.to_giving_mid {
            let (m_hir, m_cat) = lower_arith_operand_expr(mid, ctx);
            validate_arith_category(
                m_cat,
                EditedTargetPolicy::StrictNumeric,
                mid.span(),
                ctx.sink,
            );
            HirExpr::Binary {
                op: HirBinOp::Add,
                lhs: Box::new(sum_expr),
                rhs: Box::new(m_hir),
                span: parts.span,
            }
        } else {
            sum_expr
        };
        maybe_warn_osvs_arith_expr(&total, parts.span, ctx);
        let tlist = resolve_giving_targets(parts.giving_targets, ctx);
        let (on_se, not_se) = lower_size_error(parts.size_error, ctx);
        out.push(HirStmt::AssignArith {
            targets: tlist,
            expr: total,
            on_size_error: on_se,
            not_on_size_error: not_se,
            span: parts.span,
        });
    }
}

/// Validates numeric category on `ADD TABLE` / `SUBTRACT TABLE` slice operands (`syn_misc/0090`).
///
/// # Arguments
///
/// * `operands` - Source table expressions.
/// * `mid_operand` - Optional `TO b` / `FROM b` middle expression before `GIVING`.
/// * `inplace_targets` - In-place `TO` / `FROM` destination targets.
/// * `giving_targets` - `GIVING` destination targets.
/// * `ctx` - Unit lowering context.
pub(super) fn validate_table_arith_operands_and_targets(
    operands: &[Expr],
    mid_operand: Option<&Expr>,
    inplace_targets: &[RoundedTarget],
    giving_targets: &[RoundedTarget],
    ctx: &mut UnitLowerCtx<'_>,
) {
    let mut check_dref = |dref: &DataRef, allow_edited: bool| {
        if let Some(pl) =
            resolve_place_with_policy(dref, SubscriptArityPolicy::AllowPartialTableSlice, ctx)
        {
            let cat = pl.effective_ty.category();
            let ok = matches!(
                cat,
                DataCategory::Numeric | DataCategory::Index | DataCategory::BooleanBit
            ) || (allow_edited && cat == DataCategory::NumericEdited);
            if !ok {
                let orig = ctx
                    .interner
                    .resolve_original(dref.name.base)
                    .unwrap_or("item");
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(dref.span),
                    format!("'{orig}' is not numeric"),
                ));
            }
        }
    };
    for op in operands.iter().chain(mid_operand) {
        if let Expr::Data(dref) = op {
            check_dref(dref, false);
        }
    }
    for rt in inplace_targets {
        check_dref(&rt.target, false);
    }
    for rt in giving_targets {
        check_dref(&rt.target, true);
    }
}

/// Lowers a `SUBTRACT` statement.
///
/// # Arguments
///
/// * `parts` - Borrowed `SUBTRACT` AST parts.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_subtract_stmt(
    parts: &SubtractParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if parts.mode == CorrespondingMode::Table {
        validate_table_arith_operands_and_targets(
            parts.subtrahends,
            parts.from_giving_minuend,
            parts.from_targets,
            parts.giving_targets,
            ctx,
        );
        return;
    }
    if parts.mode == CorrespondingMode::Corresponding {
        lower_arith_corresponding(
            parts.subtrahends,
            parts.from_targets,
            HirBinOp::Sub,
            parts.size_error,
            parts.span,
            out,
            ctx,
        );
        return;
    }
    let sub_sum = fold_arith_operands(parts.subtrahends, HirBinOp::Add, parts.span, ctx);
    if parts.giving_targets.is_empty() {
        if is_arithmetic_osvs(ctx.dialect) && count_arith_binops(&sub_sum) >= 1 {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Others,
                Some(parts.span),
                String::from("precision of result may change with arithmetic-osvs"),
            ));
        }
        emit_inplace_arith_targets(
            parts.from_targets,
            &sub_sum,
            HirBinOp::Sub,
            parts.size_error,
            parts.span,
            out,
            ctx,
        );
    } else if let Some(minuend) = parts.from_giving_minuend {
        let (m_hir, m_cat) = lower_arith_operand_expr(minuend, ctx);
        validate_arith_category(
            m_cat,
            EditedTargetPolicy::StrictNumeric,
            minuend.span(),
            ctx.sink,
        );
        let combined = HirExpr::Binary {
            op: HirBinOp::Sub,
            lhs: Box::new(m_hir),
            rhs: Box::new(sub_sum),
            span: parts.span,
        };
        maybe_warn_osvs_arith_expr(&combined, parts.span, ctx);
        let tlist = resolve_giving_targets(parts.giving_targets, ctx);
        let (on_se, not_se) = lower_size_error(parts.size_error, ctx);
        out.push(HirStmt::AssignArith {
            targets: tlist,
            expr: combined,
            on_size_error: on_se,
            not_on_size_error: not_se,
            span: parts.span,
        });
    }
}

/// Lowers a `MULTIPLY` statement.
///
/// # Arguments
///
/// * `parts` - Borrowed `MULTIPLY` AST parts.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_multiply_stmt(
    parts: &MultiplyParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let (l_hir, l_cat) = lower_arith_operand_expr(parts.lhs, ctx);
    validate_arith_category(
        l_cat,
        EditedTargetPolicy::StrictNumeric,
        parts.lhs.span(),
        ctx.sink,
    );
    if parts.giving_targets.is_empty() {
        emit_inplace_arith_targets(
            parts.by_targets,
            &l_hir,
            HirBinOp::Mul,
            parts.size_error,
            parts.span,
            out,
            ctx,
        );
    } else if let Some(r_ast) = parts.rhs {
        let (r_hir, r_cat) = lower_arith_operand_expr(r_ast, ctx);
        validate_arith_category(
            r_cat,
            EditedTargetPolicy::StrictNumeric,
            r_ast.span(),
            ctx.sink,
        );
        let tlist = resolve_giving_targets(parts.giving_targets, ctx);
        let (on_se, not_se) = lower_size_error(parts.size_error, ctx);
        out.push(HirStmt::AssignArith {
            targets: tlist,
            expr: HirExpr::Binary {
                op: HirBinOp::Mul,
                lhs: Box::new(l_hir),
                rhs: Box::new(r_hir),
                span: parts.span,
            },
            on_size_error: on_se,
            not_on_size_error: not_se,
            span: parts.span,
        });
    }
}

/// Lowers a `DIVIDE` statement.
///
/// # Arguments
///
/// * `parts` - Borrowed `DIVIDE` AST parts.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_divide_stmt(
    parts: &DivideParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let (l_hir, l_cat) = lower_arith_operand_expr(parts.lhs, ctx);
    validate_arith_category(
        l_cat,
        EditedTargetPolicy::StrictNumeric,
        parts.lhs.span(),
        ctx.sink,
    );
    let rem_place = parts.remainder.and_then(|rem_ref| {
        let rem_pl = resolve_place(rem_ref, ctx)?;
        validate_arith_category(
            rem_pl.effective_ty.category(),
            EditedTargetPolicy::AllowNumericEdited,
            rem_ref.span,
            ctx.sink,
        );
        Some(rem_pl)
    });
    if parts.giving_targets.is_empty() {
        if let (Some(rem_pl), [only_into]) = (rem_place, parts.into_targets)
            && let Some(q_pl) = resolve_place(&only_into.target, ctx)
        {
            validate_arith_category(
                q_pl.effective_ty.category(),
                EditedTargetPolicy::StrictNumeric,
                only_into.target.span,
                ctx.sink,
            );
            let (on_se, not_se) = lower_size_error(parts.size_error, ctx);
            out.push(HirStmt::DivideRemainder(Box::new(
                coblang_hir::HirDivideRemainderSpec {
                    dividend: HirExpr::Place(q_pl.clone()),
                    divisor: l_hir,
                    quotient: (
                        q_pl,
                        map_rounding(only_into.rounding, ctx.default_rounding, ctx.interner),
                    ),
                    remainder: rem_pl,
                    on_size_error: on_se,
                    not_on_size_error: not_se,
                    span: parts.span,
                },
            )));
            return;
        }
        emit_inplace_arith_targets(
            parts.into_targets,
            &l_hir,
            HirBinOp::Div,
            parts.size_error,
            parts.span,
            out,
            ctx,
        );
    } else if let Some(r_ast) = parts.rhs {
        let (r_hir, r_cat) = lower_arith_operand_expr(r_ast, ctx);
        validate_arith_category(
            r_cat,
            EditedTargetPolicy::StrictNumeric,
            r_ast.span(),
            ctx.sink,
        );
        let (dividend, divisor) = match parts.orientation {
            DivideOrientation::By => (l_hir, r_hir),
            DivideOrientation::Into => (r_hir, l_hir),
        };
        let tlist = resolve_giving_targets(parts.giving_targets, ctx);
        let (on_se, not_se) = lower_size_error(parts.size_error, ctx);
        if let (Some(rem_pl), [(q_pl, q_rnd)]) = (rem_place, tlist.as_slice()) {
            out.push(HirStmt::DivideRemainder(Box::new(
                coblang_hir::HirDivideRemainderSpec {
                    dividend,
                    divisor,
                    quotient: (q_pl.clone(), *q_rnd),
                    remainder: rem_pl,
                    on_size_error: on_se,
                    not_on_size_error: not_se,
                    span: parts.span,
                },
            )));
            return;
        }
        out.push(HirStmt::AssignArith {
            targets: tlist,
            expr: HirExpr::Binary {
                op: HirBinOp::Div,
                lhs: Box::new(dividend),
                rhs: Box::new(divisor),
                span: parts.span,
            },
            on_size_error: on_se,
            not_on_size_error: not_se,
            span: parts.span,
        });
    }
}

/// Emits in-place `dst = dst op rhs_expr` [`HirStmt::AssignArith`] statements for each target in `targets`.
///
/// # Arguments
///
/// * `targets` - In-place destination targets.
/// * `rhs_expr` - Right-hand operand expression.
/// * `op` - Binary operator (`Add`, `Sub`, `Mul`, `Div`).
/// * `size_error` - Size error handlers.
/// * `span` - Statement span.
/// * `out` - Output statement accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn emit_inplace_arith_targets(
    targets: &[RoundedTarget],
    rhs_expr: &HirExpr,
    op: HirBinOp,
    size_error: &SizeErrorHandlers,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let has_se = !size_error.on_size_error.is_empty() || !size_error.not_on_size_error.is_empty();
    let mut resolved_targets = Vec::with_capacity(targets.len());
    for rt in targets {
        if let Some(pl) = resolve_place(&rt.target, ctx) {
            validate_arith_category(
                pl.effective_ty.category(),
                EditedTargetPolicy::StrictNumeric,
                rt.target.span,
                ctx.sink,
            );
            resolved_targets.push((
                pl,
                map_rounding(rt.rounding, ctx.default_rounding, ctx.interner),
            ));
        }
    }
    if resolved_targets.len() > 1 && has_se {
        let latch_pl = crate::m8_flow::alloc_i64_counter_place(span, ctx);
        let zero_expr = crate::m8_flow::const_int_expr("0", span, ctx);
        let one_expr = crate::m8_flow::const_int_expr("1", span, ctx);
        out.push(HirStmt::Move {
            src: zero_expr.clone(),
            dst: latch_pl.clone(),
            span,
        });
        for (pl, rnd) in resolved_targets {
            let combined = HirExpr::Binary {
                op,
                lhs: Box::new(HirExpr::Place(pl.clone())),
                rhs: Box::new(rhs_expr.clone()),
                span,
            };
            out.push(HirStmt::AssignArith {
                targets: vec![(pl, rnd)],
                expr: combined,
                on_size_error: vec![HirStmt::Move {
                    src: one_expr.clone(),
                    dst: latch_pl.clone(),
                    span,
                }],
                not_on_size_error: Vec::new(),
                span,
            });
        }
        let (on_se, not_se) = lower_size_error(size_error, ctx);
        out.push(HirStmt::If {
            cond: HirCondition::Compare {
                op: HirRelOp::Ne,
                lhs: HirExpr::Place(latch_pl),
                rhs: zero_expr,
            },
            then_body: on_se,
            else_body: not_se,
            span,
        });
        return;
    }
    for (pl, rnd) in resolved_targets {
        let combined = HirExpr::Binary {
            op,
            lhs: Box::new(HirExpr::Place(pl.clone())),
            rhs: Box::new(rhs_expr.clone()),
            span,
        };
        let (on_se, not_se) = lower_size_error(size_error, ctx);
        out.push(HirStmt::AssignArith {
            targets: vec![(pl, rnd)],
            expr: combined,
            on_size_error: on_se,
            not_on_size_error: not_se,
            span,
        });
    }
}

/// Lowers an `INITIALIZE` statement (including `WITH FILLER`, `TO VALUE`, and `REPLACING`) into [`HirStmt::Initialize`].
///
/// # Arguments
///
/// * `targets` - Initialized data references.
/// * `filler` - AST filler policy.
/// * `value_mode` - AST `TO VALUE` policy.
/// * `replacing` - Category replacement `(cat_sym, expr)` pairs.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_initialize_stmt(
    targets: &[DataRef],
    filler: InitializeFillerMode,
    value_mode: InitializeValueMode,
    replacing: &[(SymbolId, Expr)],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let resolved_targets: Vec<HirPlace> = targets
        .iter()
        .filter_map(|t| match value_mode {
            InitializeValueMode::CategoryDefault => resolve_place(t, ctx),
            InitializeValueMode::DefinedValue
            | InitializeValueMode::DefinedValueThenDefault
            | InitializeValueMode::CategoryDefinedValue(_) => resolve_place_allow_table(t, ctx),
        })
        .collect();
    let mut lowered_reps = Vec::with_capacity(replacing.len());
    for (cat_sym, rep_expr) in replacing {
        let (e_hir, _) = lower_expr_with_cat(rep_expr, ctx);
        let cat_name = ctx.interner.resolve_canonical(*cat_sym).unwrap_or("");
        if let Some(cat) = parse_init_category_name(cat_name) {
            lowered_reps.push((cat, e_hir));
        }
    }
    let hir_val_mode = match value_mode {
        InitializeValueMode::CategoryDefault => HirInitValueMode::DefaultCategory,
        InitializeValueMode::DefinedValue => HirInitValueMode::RestoreValue,
        InitializeValueMode::DefinedValueThenDefault => HirInitValueMode::RestoreValueThenDefault,
        InitializeValueMode::CategoryDefinedValue(cat_sym) => {
            let cat_name = ctx.interner.resolve_canonical(cat_sym).unwrap_or("");
            parse_init_category_name(cat_name).map_or(
                HirInitValueMode::RestoreValue,
                HirInitValueMode::RestoreCategory,
            )
        }
    };
    out.push(HirStmt::Initialize {
        targets: resolved_targets,
        filler: match filler {
            InitializeFillerMode::ExcludeFiller => HirInitFiller::ExcludeFiller,
            InitializeFillerMode::IncludeFiller => HirInitFiller::IncludeFiller,
        },
        value_mode: hir_val_mode,
        replacements: lowered_reps,
        span,
    });
}

/// Maps an `INITIALIZE ... REPLACING <category>` keyword into [`DataCategory`].
///
/// # Arguments
///
/// * `name` - Canonical uppercase category keyword.
#[must_use]
pub(super) fn parse_init_category_name(name: &str) -> Option<DataCategory> {
    match name {
        "ALPHABETIC" => Some(DataCategory::Alphabetic),
        "ALPHANUMERIC" => Some(DataCategory::Alphanumeric),
        "ALPHANUMERIC-EDITED" => Some(DataCategory::AlphanumericEdited),
        "NUMERIC" => Some(DataCategory::Numeric),
        "NUMERIC-EDITED" => Some(DataCategory::NumericEdited),
        "NATIONAL" => Some(DataCategory::National),
        "NATIONAL-EDITED" => Some(DataCategory::NationalEdited),
        "UTF-8" => Some(DataCategory::Utf8),
        "BOOLEAN" | "BIT" => Some(DataCategory::BooleanBit),
        "DATA-POINTER" | "PROGRAM-POINTER" | "FUNCTION-POINTER" => Some(DataCategory::Pointer),
        "INDEX" => Some(DataCategory::Index),
        "OBJECT-REFERENCE" => Some(DataCategory::ObjectReference),
        _ => None,
    }
}

/// Desugars `MOVE CORRESPONDING src TO dst ...` into elementary `HirStmt::Move` pairs!
///
/// # Arguments
///
/// * `source` - Source group expression.
/// * `targets` - Destination group references.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_move_corresponding(
    source: &Expr,
    targets: &[DataRef],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Expr::Data(src_ref) = source else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("`MOVE CORRESPONDING` source must be a group data item"),
        ));
        return;
    };
    let Some((src_base_pl, src_grp)) = resolve_place(src_ref, ctx).and_then(|pl| {
        ctx.layout
            .items
            .get(pl.item.as_u32() as usize)
            .cloned()
            .map(|g| (pl, g))
    }) else {
        return;
    };
    let src_id = src_grp.id;
    let src_not_group = src_grp.ty.category() != DataCategory::Group || src_ref.refmod.is_some();
    if src_not_group {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(src_ref.span),
            String::from("`MOVE CORRESPONDING` source must be a group item"),
        ));
    }

    for dst_ref in targets {
        let Some((dst_base_pl, dst_grp)) = resolve_place(dst_ref, ctx).and_then(|pl| {
            ctx.layout
                .items
                .get(pl.item.as_u32() as usize)
                .cloned()
                .map(|g| (pl, g))
        }) else {
            continue;
        };
        let dst_id = dst_grp.id;
        if dst_grp.ty.category() != DataCategory::Group || dst_ref.refmod.is_some() {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(dst_ref.span),
                String::from("`MOVE CORRESPONDING` destination must be a group item"),
            ));
            continue;
        }
        if src_not_group {
            continue;
        }
        let before_len = out.len();
        emit_matching_children_moves(
            (src_id, &src_base_pl.subscripts, src_base_pl.check_mask),
            (dst_id, &dst_base_pl.subscripts, dst_base_pl.check_mask),
            span,
            out,
            ctx.layout,
        );
        if out.len() == before_len {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(span),
                String::from("no CORRESPONDING items found"),
            ));
        }
    }
}

/// Returns `true` if `cat` is eligible to participate in `MOVE CORRESPONDING` when at least one side is elementary.
///
/// # Arguments
///
/// * `cat` - Candidate [`DataCategory`].
#[must_use]
pub(super) const fn is_move_corr_eligible_category(cat: DataCategory) -> bool {
    !matches!(
        cat,
        DataCategory::Index | DataCategory::Pointer | DataCategory::ObjectReference
    )
}

/// Builds a [`HirPlace`] for a `CORRESPONDING` descendant inheriting enclosing group subscripts and check flags.
///
/// # Arguments
///
/// * `item` - Matched descendant [`HirDataItem`].
/// * `base_subs` - Enclosing group `(expr, stride)` subscripts.
/// * `base_mask` - Enclosing group [`ExceptionCheckMask`].
/// * `span` - Originating statement span.
#[must_use]
pub(super) fn corr_descendant_place(
    item: &HirDataItem,
    base_subs: &[(HirExpr, u32)],
    base_mask: ExceptionCheckMask,
    span: SourceSpan,
) -> HirPlace {
    HirPlace {
        item: item.id,
        static_offset: item.byte_offset,
        subscripts: base_subs.to_vec(),
        refmod: None,
        effective_ty: item.ty.clone(),
        check_mask: base_mask.union(ExceptionCheckMask::STATIC_PIC_L_LEN),
        span,
    }
}

/// Recursively emits `HirStmt::Move` for matching named subordinate children of `src_grp` and `dst_grp`.
///
/// # Arguments
///
/// * `src_grp` - `(src_grp_id, src_base_subs, src_mask)` tuple.
/// * `dst_grp` - `(dst_grp_id, dst_base_subs, dst_mask)` tuple.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `layout` - Solved Data Division layout.
pub(super) fn emit_matching_children_moves(
    src_grp: (DataItemId, &[(HirExpr, u32)], ExceptionCheckMask),
    dst_grp: (DataItemId, &[(HirExpr, u32)], ExceptionCheckMask),
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    layout: &SolvedDataLayout,
) {
    let (src_grp_id, src_subs, src_mask) = src_grp;
    let (dst_grp_id, dst_subs, dst_mask) = dst_grp;
    layout
        .items
        .get(src_grp_id.as_u32() as usize)
        .zip(layout.items.get(dst_grp_id.as_u32() as usize))
        .into_iter()
        .for_each(|(sg, dg)| {
            for sc in sg
                .children
                .iter()
                .filter_map(|&id| layout.items.get(id.as_u32() as usize))
            {
                let Some(s_name) = sc.name else {
                    continue;
                };
                if sc.redefines.is_some() || sc.dimensions.len() > src_subs.len() {
                    continue;
                }
                for dc in dg
                    .children
                    .iter()
                    .filter_map(|&id| layout.items.get(id.as_u32() as usize))
                {
                    if dc.name != Some(s_name)
                        || dc.redefines.is_some()
                        || dc.dimensions.len() > dst_subs.len()
                    {
                        continue;
                    }
                    let s_cat = sc.ty.category();
                    let d_cat = dc.ty.category();
                    if s_cat == DataCategory::Group && d_cat == DataCategory::Group {
                        emit_matching_children_moves(
                            (sc.id, src_subs, src_mask),
                            (dc.id, dst_subs, dst_mask),
                            span,
                            out,
                            layout,
                        );
                    } else if is_move_corr_eligible_category(s_cat)
                        && is_move_corr_eligible_category(d_cat)
                    {
                        let src_pl = corr_descendant_place(sc, src_subs, src_mask, span);
                        let dst_pl = corr_descendant_place(dc, dst_subs, dst_mask, span);
                        out.push(HirStmt::Move {
                            src: HirExpr::Place(src_pl),
                            dst: dst_pl,
                            span,
                        });
                    }
                }
            }
        });
}

/// Recursively collects matching numeric leaf `(src_place, dst_place, rounding)` triples for `ADD`/`SUBTRACT CORRESPONDING`.
///
/// # Arguments
///
/// * `src_grp` - `(src_grp_id, src_base_subs, src_mask)` tuple.
/// * `dst_grp` - `(dst_grp_id, dst_base_subs, dst_mask, rounding)` tuple.
/// * `span` - Statement span.
/// * `pairs` - Output accumulator of `(src_place, dst_place, rounding)`.
/// * `layout` - Solved Data Division layout.
pub(super) fn collect_matching_arith_corr_pairs(
    src_grp: (DataItemId, &[(HirExpr, u32)], ExceptionCheckMask),
    dst_grp: (
        DataItemId,
        &[(HirExpr, u32)],
        ExceptionCheckMask,
        HirRounding,
    ),
    span: SourceSpan,
    pairs: &mut Vec<(HirPlace, HirPlace, HirRounding)>,
    layout: &SolvedDataLayout,
) {
    let (src_grp_id, src_subs, src_mask) = src_grp;
    let (dst_grp_id, dst_subs, dst_mask, rnd) = dst_grp;
    layout
        .items
        .get(src_grp_id.as_u32() as usize)
        .zip(layout.items.get(dst_grp_id.as_u32() as usize))
        .into_iter()
        .for_each(|(sg, dg)| {
            for sc in sg
                .children
                .iter()
                .filter_map(|&id| layout.items.get(id.as_u32() as usize))
            {
                let Some(s_name) = sc.name else {
                    continue;
                };
                if sc.redefines.is_some() || sc.dimensions.len() > src_subs.len() {
                    continue;
                }
                for dc in dg
                    .children
                    .iter()
                    .filter_map(|&id| layout.items.get(id.as_u32() as usize))
                {
                    if dc.name != Some(s_name)
                        || dc.redefines.is_some()
                        || dc.dimensions.len() > dst_subs.len()
                    {
                        continue;
                    }
                    let s_cat = sc.ty.category();
                    let d_cat = dc.ty.category();
                    if s_cat == DataCategory::Group && d_cat == DataCategory::Group {
                        collect_matching_arith_corr_pairs(
                            (sc.id, src_subs, src_mask),
                            (dc.id, dst_subs, dst_mask, rnd),
                            span,
                            pairs,
                            layout,
                        );
                    } else if s_cat == DataCategory::Numeric && d_cat == DataCategory::Numeric {
                        let sp_pl = corr_descendant_place(sc, src_subs, src_mask, span);
                        let dp_pl = corr_descendant_place(dc, dst_subs, dst_mask, span);
                        pairs.push((sp_pl, dp_pl, rnd));
                    }
                }
            }
        });
}

/// Desugars `ADD/SUBTRACT CORRESPONDING` into elementary `HirStmt::AssignArith` operations with ANSI-85 `ON SIZE ERROR` latching!
///
/// # Arguments
///
/// * `sources` - Source group operand list.
/// * `targets` - Destination rounded group targets.
/// * `op` - `Add` or `Sub`.
/// * `size_error` - `ON SIZE ERROR` / `NOT ON SIZE ERROR` handlers.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_arith_corresponding(
    sources: &[Expr],
    targets: &[RoundedTarget],
    op: HirBinOp,
    size_error: &SizeErrorHandlers,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let mut pairs = Vec::new();
    let mut resolved_srcs = Vec::new();
    for src_expr in sources {
        if let Expr::Data(src_ref) = src_expr
            && let Some(src_pl) = resolve_place(src_ref, ctx)
        {
            resolved_srcs.push(src_pl);
        }
    }
    for rt in targets {
        let Some(dst_pl) = resolve_place(&rt.target, ctx) else {
            continue;
        };
        let rnd = map_rounding(rt.rounding, ctx.default_rounding, ctx.interner);
        for src_pl in &resolved_srcs {
            collect_matching_arith_corr_pairs(
                (src_pl.item, &src_pl.subscripts, src_pl.check_mask),
                (dst_pl.item, &dst_pl.subscripts, dst_pl.check_mask, rnd),
                span,
                &mut pairs,
                ctx.layout,
            );
        }
    }
    if pairs.is_empty() {
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Obsolete,
            Some(span),
            String::from("no CORRESPONDING items found"),
        ));
        return;
    }
    let has_se = !size_error.on_size_error.is_empty() || !size_error.not_on_size_error.is_empty();
    if pairs.len() > 1 && has_se {
        let latch_pl = crate::m8_flow::alloc_i64_counter_place(span, ctx);
        let zero_expr = crate::m8_flow::const_int_expr("0", span, ctx);
        let one_expr = crate::m8_flow::const_int_expr("1", span, ctx);
        out.push(HirStmt::Move {
            src: zero_expr.clone(),
            dst: latch_pl.clone(),
            span,
        });
        for (sp_pl, dp_pl, rnd) in pairs {
            out.push(HirStmt::AssignArith {
                targets: vec![(dp_pl.clone(), rnd)],
                expr: HirExpr::Binary {
                    op,
                    lhs: Box::new(HirExpr::Place(dp_pl)),
                    rhs: Box::new(HirExpr::Place(sp_pl)),
                    span,
                },
                on_size_error: vec![HirStmt::Move {
                    src: one_expr.clone(),
                    dst: latch_pl.clone(),
                    span,
                }],
                not_on_size_error: Vec::new(),
                span,
            });
        }
        let (on_se, not_se) = lower_size_error(size_error, ctx);
        out.push(HirStmt::If {
            cond: HirCondition::Compare {
                op: HirRelOp::Ne,
                lhs: HirExpr::Place(latch_pl),
                rhs: zero_expr,
            },
            then_body: on_se,
            else_body: not_se,
            span,
        });
        return;
    }
    for (sp_pl, dp_pl, rnd) in pairs {
        let (on_se, not_se) = lower_size_error(size_error, ctx);
        out.push(HirStmt::AssignArith {
            targets: vec![(dp_pl.clone(), rnd)],
            expr: HirExpr::Binary {
                op,
                lhs: Box::new(HirExpr::Place(dp_pl)),
                rhs: Box::new(HirExpr::Place(sp_pl)),
                span,
            },
            on_size_error: on_se,
            not_on_size_error: not_se,
            span,
        });
    }
}

/// Lowers an AST literal [`ValueAtom`] into `(HirExpr, DataCategory)`.
///
/// # Arguments
///
/// * `atom` - Literal atom.
/// * `span` - Literal span.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_literal_expr(
    atom: &ValueAtom,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> (HirExpr, DataCategory) {
    if let ValueAtom::String {
        bytes,
        prefix:
            prefix @ (coblang_syntax::StringPrefix::BitB | coblang_syntax::StringPrefix::BitHexBX),
    } = atom
    {
        let bits = unpack_bit_literal_chars(bytes, *prefix, span);
        return (
            HirExpr::M20(Box::new(coblang_hir::HirM20Expr::Bit(Box::new(
                coblang_hir::HirBitExpr::Literal { bits, span },
            )))),
            DataCategory::BooleanBit,
        );
    }
    let cat = match atom {
        ValueAtom::Integer(_)
        | ValueAtom::Decimal { .. }
        | ValueAtom::Float(_)
        | ValueAtom::Figurative(FigurativeValue::Zero) => DataCategory::Numeric,
        ValueAtom::String { prefix, .. } => match prefix {
            coblang_syntax::StringPrefix::NationalN
            | coblang_syntax::StringPrefix::NationalHexNX => DataCategory::National,
            coblang_syntax::StringPrefix::Utf8U | coblang_syntax::StringPrefix::Utf8HexUX => {
                DataCategory::Utf8
            }
            _ => DataCategory::Alphanumeric,
        },
        ValueAtom::Figurative(_) => DataCategory::Alphanumeric,
        ValueAtom::Identifier(sym) => {
            if let Some(ResolvedSymbol::Constant(c)) =
                ctx.symtab
                    .resolve_symbol(ctx.scope, *sym, &[], span, ctx.interner, ctx.sink)
            {
                let c_cat = crate::m17_charset::const_value_category(&c);
                return (HirExpr::Const { value: c, span }, c_cat);
            }
            DataCategory::Alphanumeric
        }
    };
    let value = crate::m17_charset::atom_to_hir_const_m17(atom, ctx.scope, ctx.symtab, ctx.dialect)
        .unwrap_or(HirConstValue::Figurative(HirFigurative::Zero));
    (HirExpr::Const { value, span }, cat)
}
