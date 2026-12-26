//! Cohesive `goto_and_validate` submodule for `m09a_verbs`.

use super::tx_stop_and_exhibit::bytes_const;
use crate::layout::DataValidationRule;
use crate::lower_hir::{UnitLowerCtx, lower_condition, resolve_place};
use crate::m8_flow::alloc_temp_place;
use coblang_common::{DataItemId, DigitCount, ScaleFactor, SourceSpan, SymbolId};
use coblang_diag::SymbolInterner;
use coblang_hir::{
    BinaryEndianness, DataCategory, ExceptionCheckMask, HirBinOp, HirCheckExceptionStmt,
    HirCondition, HirConstValue, HirDecimalSign, HirExpr, HirFigurative, HirPlace, HirRaiseStmt,
    HirRaiseTarget, HirRelOp, HirRounding, HirStmt, HirTruthValue, HirType, JustifiedSpec,
    Signedness, TruncationPolicy,
};
use coblang_rt_core::exceptions::ExceptionCode;
use coblang_syntax::ast::{ValidateDefaultSpec, ValidateStageFilter, ValidateStatusClause};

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
pub(super) fn collect_validate_subtree(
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
pub(super) fn emit_validate_occurs_loop(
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
pub(super) fn emit_varying_inits_and_steps(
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
pub(super) fn resolve_path_place(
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
pub(super) fn lower_validate_single_item(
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
pub(super) fn finalize_validate_destinations_and_presence(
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
pub(super) fn emit_validate_stage_checks(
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
pub(super) fn emit_validate_content_88_checks(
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
pub(super) fn build_88_disjunction(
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
pub(super) fn build_validate_failure_stmts(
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
pub(super) fn status_code_expr(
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
