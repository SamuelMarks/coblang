//! Cohesive `table_sort_and_misc` submodule for `lower_hir`.

use super::arith_and_move_stmts::maybe_warn_osvs_arith_expr;
use super::corresponding_and_init::{lower_concat_hir_expr, reject_strong_typedef_arith_operands};
use super::{
    UnitLowerCtx, apply_polarity, expand_condition_ref, is_condition_symbol_silent,
    lookup_constant_silent, lower_expr_with_cat, lower_stmt_slice, normalize_bit_relation_operands,
    resolve_place,
};
use crate::symbols::ResolvedSymbol;
use crate::typecheck::{
    EditedTargetPolicy, ElementaryRefModPolicy, ItemLengthBounds, RefModCheckOptions,
    SubscriptArityPolicy, validate_arith_category, validate_place_subscripts_and_refmod,
};
use coblang_common::{DataItemId, ScaleFactor, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode, SymbolInterner};
use coblang_hir::{
    DataCategory, ExceptionCheckMask, HirBinOp, HirCondition, HirConstValue, HirDataItem,
    HirDecimalSign, HirExpr, HirFigurative, HirPlace, HirRefMod, HirRelOp, HirRounding, HirStmt,
};
use coblang_syntax::ast::{
    AbbrevLogicOp, AbbrevRhs, BinaryOp, DataRef, DataRefModifier, Expr, RelOp, RoundedTarget,
    RoundingSpec, SizeErrorHandlers, SubscriptItem, UnaryOp, ValueAtom,
};

/// Lowers an `Expr::Data` reference (constant `78` vs addressable `HirPlace`).
///
/// # Arguments
///
/// * `dref` - AST data reference.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_data_expr(
    dref: &DataRef,
    ctx: &mut UnitLowerCtx<'_>,
) -> (HirExpr, DataCategory) {
    if let Some(oo_pair) = crate::m20_xml_json_oo::try_lower_self_or_super_data(dref, ctx) {
        return oo_pair;
    }
    if let Some(ResolvedSymbol::Constant(c)) = lookup_constant_silent(dref, ctx) {
        let cat = crate::m17_charset::const_value_category(&c);
        return (
            HirExpr::Const {
                value: c,
                span: dref.span,
            },
            cat,
        );
    }
    if dref.name.qualifiers.is_empty()
        && dref.subscripts.is_empty()
        && dref.refmod.is_none()
        && dref.modifier == DataRefModifier::LengthOf
        && !has_data_symbol_silent(dref.name.base, ctx)
        && let Some(&td_sz) = ctx.layout.typedef_sizes.get(&dref.name.base)
    {
        let fallback_one = ctx.builtins.get("1");
        let sz_sym = ctx
            .interner
            .intern(&td_sz.to_string())
            .unwrap_or(fallback_one);
        return (
            HirExpr::Const {
                value: HirConstValue::Decimal {
                    text: sz_sym,
                    scale: ScaleFactor::ZERO,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
                span: dref.span,
            },
            DataCategory::Numeric,
        );
    }
    if dref.name.qualifiers.is_empty()
        && dref.subscripts.is_empty()
        && dref.modifier == DataRefModifier::Plain
        && !has_data_symbol_silent(dref.name.base, ctx)
        && crate::intrinsics::is_bare_repository_function(dref.name.base, ctx)
    {
        return crate::intrinsics::lower_m12_function_call(
            dref.name.base,
            coblang_syntax::ast::FunctionCallSyntax::BareRepository,
            &[],
            dref.refmod.as_ref(),
            dref.span,
            ctx,
        );
    }
    if let Some(pl) = resolve_place(dref, ctx) {
        match dref.modifier {
            DataRefModifier::AddressOf => (HirExpr::AddressOf(pl), DataCategory::Pointer),
            DataRefModifier::LengthOf => lower_length_of_place_expr(pl, dref.span, ctx),
            DataRefModifier::Plain => {
                let mut cat = pl.effective_ty.category();
                if cat == DataCategory::NumericEdited
                    && ctx
                        .layout
                        .report_entry_items
                        .values()
                        .any(|&id| id == pl.item)
                {
                    cat = DataCategory::Numeric;
                }
                (HirExpr::Place(pl), cat)
            }
        }
    } else {
        (
            HirExpr::Const {
                value: HirConstValue::Decimal {
                    text: ctx.builtins.get("0"),
                    scale: ScaleFactor::ZERO,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
                span: dref.span,
            },
            DataCategory::Numeric,
        )
    }
}

/// Lowers a resolved `LENGTH OF <place>` expression, folding static non-linkage sizes to constants.
///
/// # Arguments
///
/// * `pl` - Resolved [`HirPlace`].
/// * `span` - Source span of the `LENGTH OF` reference.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_length_of_place_expr(
    pl: HirPlace,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> (HirExpr, DataCategory) {
    let item_opt = ctx.layout.items.get(pl.item.as_u32() as usize);
    let is_non_linkage =
        item_opt.is_some_and(|it| it.section != coblang_hir::HirStorageSection::Linkage);
    let is_acu = ctx.dialect.base_dialect == coblang_common::Dialect::Acu;
    if is_non_linkage
        && pl.refmod.is_none()
        && pl
            .subscripts
            .iter()
            .all(|(e, _)| matches!(e, HirExpr::Const { .. }))
        && !ctx.layout.pic_l_depending.contains_key(&pl.item)
        && (is_acu
            || !matches!(
                pl.effective_ty,
                coblang_hir::HirType::Group {
                    odo_presence: coblang_hir::DynamicOdoPresence::HasDynamicOdo,
                    ..
                }
            ))
    {
        let elem_sz = pl
            .effective_ty
            .static_byte_size_for_target(ctx.dialect.pointer_width);
        let byte_sz = if is_acu && pl.subscripts.is_empty() {
            item_opt.map_or(elem_sz, |it| it.total_byte_size.max(elem_sz))
        } else {
            elem_sz
        };
        let txt = if is_acu {
            format!("{byte_sz:010}")
        } else {
            byte_sz.to_string()
        };
        let sym = ctx.interner.intern(&txt).unwrap_or(ctx.builtins.zero);
        (
            HirExpr::Const {
                value: HirConstValue::Decimal {
                    text: sym,
                    scale: ScaleFactor::ZERO,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
                span,
            },
            DataCategory::Numeric,
        )
    } else {
        let mut static_pl = pl;
        static_pl.check_mask = static_pl
            .check_mask
            .union(ExceptionCheckMask::STATIC_PIC_L_LEN);
        (HirExpr::LengthOf(static_pl), DataCategory::Numeric)
    }
}

/// Lowers a binary arithmetic or `&` concatenation expression.
///
/// # Arguments
///
/// * `op` - AST binary operator.
/// * `lhs` - Left operand.
/// * `rhs` - Right operand.
/// * `span` - Expression span.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_binary_expr(
    op: BinaryOp,
    lhs: &Expr,
    rhs: &Expr,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> (HirExpr, DataCategory) {
    if op == BinaryOp::Div {
        crate::typecheck::validate_divide_by_zero_constant(
            rhs,
            ctx.scope,
            ctx.symtab,
            span,
            ctx.interner,
            ctx.sink,
        );
    } else if op == BinaryOp::Pow {
        crate::typecheck::validate_pow_zero_constant(
            lhs,
            rhs,
            ctx.scope,
            ctx.symtab,
            span,
            ctx.interner,
            ctx.sink,
        );
    }
    if matches!(op, BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor)
        && let Some(bit_res) = try_lower_iso_bit_binary(op, lhs, rhs, span, ctx)
    {
        return bit_res;
    }
    let (l_hir, l_cat) = if op == BinaryOp::Concat {
        lower_expr_with_cat(lhs, ctx)
    } else {
        lower_arith_operand_expr(lhs, ctx)
    };
    let (r_hir, r_cat) = if op == BinaryOp::Concat {
        lower_expr_with_cat(rhs, ctx)
    } else {
        lower_arith_operand_expr(rhs, ctx)
    };
    if op != BinaryOp::Concat {
        reject_strong_typedef_arith_operands(&l_hir, lhs.span(), &r_hir, rhs.span(), ctx);
    }
    let hir_op = map_ast_bin_op(op);
    if hir_op == HirBinOp::Concat {
        return lower_concat_hir_expr(l_hir, r_hir, span);
    }
    if l_cat != DataCategory::Index {
        validate_arith_category(
            l_cat,
            EditedTargetPolicy::StrictNumeric,
            lhs.span(),
            ctx.sink,
        );
    }
    if r_cat != DataCategory::Index {
        validate_arith_category(
            r_cat,
            EditedTargetPolicy::StrictNumeric,
            rhs.span(),
            ctx.sink,
        );
    }
    (
        HirExpr::Binary {
            op: hir_op,
            lhs: Box::new(l_hir),
            rhs: Box::new(r_hir),
            span,
        },
        DataCategory::Numeric,
    )
}

/// Maps a syntax [`BinaryOp`] directly to its [`HirBinOp`] counterpart.
///
/// # Arguments
///
/// * `op` - AST binary operator.
#[must_use]
pub(super) const fn map_ast_bin_op(op: BinaryOp) -> HirBinOp {
    match op {
        BinaryOp::Add => HirBinOp::Add,
        BinaryOp::Sub => HirBinOp::Sub,
        BinaryOp::Mul => HirBinOp::Mul,
        BinaryOp::Div => HirBinOp::Div,
        BinaryOp::Pow => HirBinOp::Pow,
        BinaryOp::Concat => HirBinOp::Concat,
        BinaryOp::BitAnd => HirBinOp::BitAnd,
        BinaryOp::BitOr => HirBinOp::BitOr,
        BinaryOp::BitXor => HirBinOp::BitXor,
        BinaryOp::BitShiftLeft => HirBinOp::BitShiftLeft,
        BinaryOp::BitShiftRight => HirBinOp::BitShiftRight,
        BinaryOp::BitRotateLeft => HirBinOp::BitRotateLeft,
        BinaryOp::BitRotateRight => HirBinOp::BitRotateRight,
    }
}

/// Resolves a [`DataRef`] into a [`HirPlace`] under an explicit [`SubscriptArityPolicy`].
///
/// # Arguments
///
/// * `dref` - AST data reference.
/// * `arity_policy` - Policy governing unsubscripted table items.
/// * `ctx` - Unit lowering context.
pub(super) fn resolve_place_with_policy(
    dref: &DataRef,
    arity_policy: SubscriptArityPolicy,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirPlace> {
    if ctx.interner.resolve_canonical(dref.name.base).ok() == Some("__INVALID_RESERVED_TARGET") {
        return None;
    }
    let res = ctx.symtab.resolve_symbol(
        ctx.scope,
        dref.name.base,
        &dref.name.qualifiers,
        dref.span,
        ctx.interner,
        ctx.sink,
    )?;
    let ResolvedSymbol::DataItem(item_id) = res else {
        if let Some(rm) = &dref.refmod {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(rm.span),
                String::from("condition-name or file cannot be reference modified"),
            ));
        }
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dref.span),
            String::from("expected addressable data item, found condition-name or file"),
        ));
        return None;
    };
    ctx.layout
        .items
        .get(item_id.as_u32() as usize)
        .cloned()
        .map(|item| build_resolved_item_place(dref, item_id, &item, arity_policy, ctx))
}

/// Constructs a validated [`HirPlace`] for a resolved [`HirDataItem`].
///
/// # Arguments
///
/// * `dref` - AST data reference.
/// * `item_id` - Resolved [`DataItemId`].
/// * `item` - Cloned [`HirDataItem`] layout metadata.
/// * `arity_policy` - Policy governing unsubscripted table items.
/// * `ctx` - Unit lowering context.
pub(super) fn build_resolved_item_place(
    dref: &DataRef,
    item_id: DataItemId,
    item: &HirDataItem,
    arity_policy: SubscriptArityPolicy,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirPlace {
    ctx.referenced_items.insert(item_id);
    let sub_relax = match ctx.dialect.explicit_relax_syntax {
        coblang_diag::ExplicitSyntaxRelaxation::DefaultStandard => {
            coblang_diag::RelaxedSyntaxMode::Strict
        }
        coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed => {
            coblang_diag::RelaxedSyntaxMode::Relaxed
        }
    };
    let length_bounds = if ctx.layout.dynamic_length_items.contains(&item.id) {
        ItemLengthBounds::DynamicAnyLength
    } else if ctx.dialect.ref_mod_group_bounds()
        && item.parent.is_some()
        && !matches!(
            item.ty,
            coblang_hir::HirType::National { .. } | coblang_hir::HirType::NationalEdited { .. }
        )
    {
        ItemLengthBounds::StaticGroupRemaining(compute_group_remaining_bytes(
            item,
            &ctx.layout.items,
        ))
    } else {
        ItemLengthBounds::Static
    };
    let rm_opts = RefModCheckOptions {
        elem_policy: ElementaryRefModPolicy::AllowComputational,
        length_bounds,
        folding: ctx.dialect.constant_folding,
        const_env: Some((ctx.scope, ctx.symtab)),
    };
    let effective_ty = validate_place_subscripts_and_refmod(
        dref,
        item,
        arity_policy,
        sub_relax,
        &rm_opts,
        ctx.interner,
        ctx.sink,
    );
    let mut subscripts: Vec<(HirExpr, u32)> = dref
        .subscripts
        .iter()
        .enumerate()
        .map(|(i, sub)| {
            let stride = item.dimensions.get(i).map_or(1, |d| d.element_byte_stride);
            (lower_single_subscript_item(sub, ctx), stride)
        })
        .collect();

    if arity_policy == SubscriptArityPolicy::RequireAllSubscripts
        && sub_relax == coblang_diag::RelaxedSyntaxMode::Relaxed
        && subscripts.len() < item.dimensions.len()
    {
        pad_relaxed_missing_subscripts(
            &mut subscripts,
            &item.dimensions,
            ctx.builtins.get("1"),
            dref.span,
        );
    }

    let refmod = dref.refmod.as_ref().map(|rm| HirRefMod {
        offset: Box::new(lower_expr_with_cat(&rm.offset, ctx).0),
        length: rm
            .length
            .as_ref()
            .map(|l| Box::new(lower_expr_with_cat(l, ctx).0)),
    });

    let check_mask = crate::m9_tables::compute_active_check_mask(
        dref.span,
        ctx.dialect.bounds_checks,
        ctx.turn_directives,
    );
    let place_span = if refmod.is_some() {
        ctx.turn_directives
            .iter()
            .rev()
            .find(|d| {
                d.span.file_id == dref.span.file_id
                    && d.span.start <= dref.span.start
                    && dref.span.start.as_u32() - d.span.start.as_u32() <= 80
                    && d.state == coblang_pp::TurnCheckingState::Disabled
                    && d.exception_names.iter().any(|n| n == "REF-MOD-ZERO-LENGTH")
            })
            .map_or(dref.span, |d| d.span)
    } else {
        dref.span
    };
    HirPlace {
        item: item_id,
        static_offset: item.byte_offset,
        subscripts,
        refmod,
        effective_ty,
        check_mask,
        span: place_span,
    }
}

/// Lowers a single [`SubscriptItem`] (`Expr` or `ALL`) and validates integer/index category.
///
/// # Arguments
///
/// * `sub` - Parsed [`SubscriptItem`].
/// * `ctx` - Unit lowering context.
pub(super) fn lower_single_subscript_item(
    sub: &SubscriptItem,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirExpr {
    match sub {
        SubscriptItem::Expr(e) => {
            let (sub_expr, sub_cat) = lower_expr_with_cat(e, ctx);
            if !matches!(sub_cat, DataCategory::Numeric | DataCategory::Index) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(e.span()),
                    format!("subscript must be a numeric integer or index, found `{sub_cat:?}`"),
                ));
            }
            sub_expr
        }
        SubscriptItem::AllWildcard(sp) => HirExpr::Const {
            value: HirConstValue::Decimal {
                text: ctx.builtins.get("1"),
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::UnsignedOrEmbedded,
            },
            span: *sp,
        },
    }
}

/// Pads omitted trailing subscripts with index `1` when relaxed subscript arity is active.
///
/// # Arguments
///
/// * `subscripts` - Mutable lowered `(expr, stride)` subscript list.
/// * `dims` - Declared [`coblang_hir::HirOccursDim`] table dimensions.
/// * `one_sym` - Interned `"1"` constant symbol.
/// * `span` - Reference [`SourceSpan`].
pub(super) fn pad_relaxed_missing_subscripts(
    subscripts: &mut Vec<(HirExpr, u32)>,
    dims: &[coblang_hir::HirOccursDim],
    one_sym: SymbolId,
    span: SourceSpan,
) {
    for dim in dims.iter().skip(subscripts.len()) {
        subscripts.push((
            HirExpr::Const {
                value: HirConstValue::Decimal {
                    text: one_sym,
                    scale: ScaleFactor::ZERO,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
                span,
            },
            dim.element_byte_stride,
        ));
    }
}

/// Recursively expands an ANSI-85 abbreviated relation [`AbbrevRhs`] (disambiguating `88` condition-names!).
///
/// # Arguments
///
/// * `subject` - Inherited left-hand subject expression.
/// * `inherited_op` - Mutable active relational operator.
/// * `rhs` - Abbreviated right-hand tree.
/// * `ctx` - Unit lowering context.
pub(super) fn expand_abbrev_rhs(
    subject: &HirExpr,
    inherited_op: &mut HirRelOp,
    rhs: &AbbrevRhs,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirCondition {
    match rhs {
        AbbrevRhs::Leaf {
            negated,
            op,
            object,
            ..
        } => {
            if op.is_none()
                && let Expr::Data(dref) = object
                && is_condition_symbol_silent(dref, ctx)
            {
                let c88 = expand_condition_ref(dref, ctx);
                return apply_polarity(c88, *negated);
            }
            if let Some(explicit_op) = op {
                *inherited_op = map_rel_op(*explicit_op);
            }
            let (obj_h, _) = lower_expr_with_cat(object, ctx);
            maybe_warn_osvs_arith_expr(&obj_h, object.span(), ctx);
            let (norm_lhs, norm_rhs) =
                normalize_bit_relation_operands(subject, obj_h, object.span(), ctx.interner);
            let cmp = HirCondition::Compare {
                op: *inherited_op,
                lhs: norm_lhs,
                rhs: norm_rhs,
            };
            apply_polarity(cmp, *negated)
        }
        AbbrevRhs::Binary { logic, lhs, rhs } => {
            let l = expand_abbrev_rhs(subject, inherited_op, lhs, ctx);
            let r = expand_abbrev_rhs(subject, inherited_op, rhs, ctx);
            match logic {
                AbbrevLogicOp::And => HirCondition::And(Box::new(l), Box::new(r)),
                AbbrevLogicOp::Xor => HirCondition::Xor(Box::new(l), Box::new(r)),
                AbbrevLogicOp::Or => HirCondition::Or(Box::new(l), Box::new(r)),
            }
        }
    }
}

/// Attempts to coerce `expr` into a [`coblang_hir::HirBitExpr`] for ISO-2002 bit-string algebra.
///
/// # Arguments
///
/// * `expr` - Lowered [`HirExpr`].
/// * `span` - Fallback [`SourceSpan`].
/// * `interner` - Shared [`SymbolInterner`].
pub(super) fn coerce_to_hir_bit_expr(
    expr: HirExpr,
    span: SourceSpan,
    interner: &SymbolInterner,
) -> Option<coblang_hir::HirBitExpr> {
    match expr {
        HirExpr::M20(m) => match *m {
            coblang_hir::HirM20Expr::Bit(b) => Some(*b),
            _ => None,
        },
        HirExpr::Place(pl) if matches!(pl.effective_ty, coblang_hir::HirType::Bit { .. }) => {
            Some(coblang_hir::HirBitExpr::Place(Box::new(pl)))
        }
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            span: c_sp,
        } => Some(coblang_hir::HirBitExpr::Literal {
            bits: vec![b'0'],
            span: c_sp,
        }),
        HirExpr::Const {
            value:
                HirConstValue::Decimal {
                    text,
                    scale,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
            span: c_sp,
        } if scale.get() == 0
            && interner
                .resolve_original(text)
                .is_ok_and(|s| matches!(s.trim(), "0" | "1")) =>
        {
            let bit_ch = if interner.resolve_original(text).ok() == Some("1") {
                b'1'
            } else {
                b'0'
            };
            Some(coblang_hir::HirBitExpr::Literal {
                bits: vec![bit_ch],
                span: c_sp,
            })
        }
        _ => {
            let _ignored = core::hint::black_box(&(span));
            None
        }
    }
}

/// Lowers `B-AND`, `B-OR`, or `B-XOR` to [`coblang_hir::HirM20Expr::Bit`] when either operand has [`DataCategory::BooleanBit`].
///
/// # Arguments
///
/// * `op` - Binary bitwise AST operator.
/// * `lhs` - Left AST operand.
/// * `rhs` - Right AST operand.
/// * `span` - Expression span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn try_lower_iso_bit_binary(
    op: BinaryOp,
    lhs: &Expr,
    rhs: &Expr,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<(HirExpr, DataCategory)> {
    let l_is_bit = expr_is_boolean_bit_silent(lhs, ctx);
    let r_is_bit = expr_is_boolean_bit_silent(rhs, ctx);
    if !l_is_bit && !r_is_bit {
        return None;
    }
    let (l_hir, _) = lower_expr_with_cat(lhs, ctx);
    let (r_hir, _) = lower_expr_with_cat(rhs, ctx);
    let l_bit = coerce_to_hir_bit_expr(l_hir, lhs.span(), ctx.interner)?;
    let r_bit = coerce_to_hir_bit_expr(r_hir, rhs.span(), ctx.interner)?;
    let bit_op = match op {
        BinaryOp::BitAnd => coblang_hir::HirBitBinOp::And,
        BinaryOp::BitOr => coblang_hir::HirBitBinOp::Or,
        _ => coblang_hir::HirBitBinOp::Xor,
    };
    Some((
        HirExpr::M20(Box::new(coblang_hir::HirM20Expr::Bit(Box::new(
            coblang_hir::HirBitExpr::Binary {
                op: bit_op,
                lhs: Box::new(l_bit),
                rhs: Box::new(r_bit),
                span,
            },
        )))),
        DataCategory::BooleanBit,
    ))
}

/// Checks without emitting diagnostics whether `expr` evaluates to [`DataCategory::BooleanBit`].
///
/// # Arguments
///
/// * `expr` - Candidate AST [`Expr`].
/// * `ctx` - Shared [`UnitLowerCtx`].
#[must_use]
pub(super) fn expr_is_boolean_bit_silent(expr: &Expr, ctx: &UnitLowerCtx<'_>) -> bool {
    match expr {
        Expr::Literal {
            atom:
                ValueAtom::String {
                    prefix:
                        coblang_syntax::StringPrefix::BitB | coblang_syntax::StringPrefix::BitHexBX,
                    ..
                },
            ..
        } => true,
        Expr::Data(dref) => ctx
            .symtab
            .resolve_symbol_silent(ctx.scope, dref.name.base, &dref.name.qualifiers)
            .is_some_and(|res| match res {
                ResolvedSymbol::DataItem(id) => ctx
                    .layout
                    .items
                    .get(id.as_u32() as usize)
                    .is_some_and(|it| matches!(it.ty, coblang_hir::HirType::Bit { .. })),
                _ => false,
            }),
        Expr::Unary {
            op: UnaryOp::BitNot,
            operand,
            ..
        } => expr_is_boolean_bit_silent(operand, ctx),
        Expr::Binary {
            op: BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor,
            lhs,
            rhs,
            ..
        } => expr_is_boolean_bit_silent(lhs, ctx) || expr_is_boolean_bit_silent(rhs, ctx),
        _ => false,
    }
}

/// Checks without emitting diagnostics if `sym` resolves to any `DataItem`, `ConditionName`, or `Constant` in scope.
///
/// # Arguments
///
/// * `sym` - Candidate identifier symbol.
/// * `ctx` - Unit lowering context.
#[must_use]
pub(super) fn has_data_symbol_silent(sym: SymbolId, ctx: &UnitLowerCtx<'_>) -> bool {
    let mut cur = Some(ctx.scope);
    while let Some(sc) = cur.and_then(|s| ctx.symtab.scope(s)) {
        if let Some(list) = sc.by_name.get(&sym)
            && list.iter().any(|c| {
                matches!(
                    c.target,
                    ResolvedSymbol::DataItem(_)
                        | ResolvedSymbol::Condition88 { .. }
                        | ResolvedSymbol::Constant(_)
                )
            })
        {
            return true;
        }
        cur = sc.parent_scope;
    }
    false
}

/// Computes remaining byte length from `item.byte_offset` to the end of its enclosing `01` root record (`run_refmod/0012`).
///
/// # Arguments
///
/// * `item` - Subordinate [`HirDataItem`].
/// * `items` - Unit [`HirDataItem`] layout slice.
#[must_use]
pub(super) fn compute_group_remaining_bytes(item: &HirDataItem, items: &[HirDataItem]) -> u32 {
    let mut root = item;
    for _ in 0..items.len() {
        let Some(p) = root.parent.and_then(|pid| items.get(pid.as_u32() as usize)) else {
            break;
        };
        root = p;
    }
    root.total_byte_size
        .saturating_sub(item.byte_offset.as_u32())
        .max(item.ty.static_byte_size())
}

/// Lowers an arithmetic operand expression, coercing HP3000 `%octal` literals to unsigned integer decimals (`run_extensions/0004`).
///
/// # Arguments
///
/// * `expr` - AST arithmetic operand expression.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_arith_operand_expr(
    expr: &Expr,
    ctx: &mut UnitLowerCtx<'_>,
) -> (HirExpr, DataCategory) {
    if let Expr::Literal {
        atom:
            ValueAtom::String {
                bytes,
                prefix: coblang_syntax::StringPrefix::HpOctal,
            },
        span,
    } = expr
    {
        let num = crate::m17_charset::hp_octal_bytes_to_u128(bytes);
        let sym = ctx
            .interner
            .intern(&num.to_string())
            .unwrap_or(ctx.builtins.zero);
        return (
            HirExpr::Const {
                value: HirConstValue::Decimal {
                    text: sym,
                    scale: ScaleFactor::ZERO,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
                span: *span,
            },
            DataCategory::Numeric,
        );
    }
    lower_expr_with_cat(expr, ctx)
}

/// Left-folds a slice of arithmetic source expressions with `op` after validating numeric categories.
///
/// # Arguments
///
/// * `operands` - Slice of AST arithmetic source operand expressions.
/// * `op` - Binary HIR arithmetic operator used to combine adjacent operands.
/// * `span` - Enclosing statement [`SourceSpan`] attached to synthesized binary/fallback nodes.
/// * `ctx` - Active compilation-unit HIR lowering context.
pub(super) fn fold_arith_operands(
    operands: &[Expr],
    op: HirBinOp,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirExpr {
    let mut acc: Option<HirExpr> = None;
    for e in operands {
        let (h, cat) = lower_arith_operand_expr(e, ctx);
        validate_arith_category(cat, EditedTargetPolicy::StrictNumeric, e.span(), ctx.sink);
        acc = Some(match acc {
            None => h,
            Some(prev) => HirExpr::Binary {
                op,
                lhs: Box::new(prev),
                rhs: Box::new(h),
                span,
            },
        });
    }
    acc.unwrap_or_else(|| HirExpr::Const {
        value: HirConstValue::Decimal {
            text: ctx.builtins.get("0"),
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span,
    })
}

/// Resolves `GIVING` / `COMPUTE` rounded destinations (allowing `NumericEdited`).
///
/// # Arguments
///
/// * `targets` - AST rounded targets.
/// * `ctx` - Unit lowering context.
pub(super) fn resolve_giving_targets(
    targets: &[RoundedTarget],
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<(HirPlace, HirRounding)> {
    let mut out = Vec::with_capacity(targets.len());
    for rt in targets {
        if let Some(pl) = resolve_place(&rt.target, ctx) {
            validate_arith_category(
                pl.effective_ty.category(),
                EditedTargetPolicy::AllowNumericEdited,
                rt.target.span,
                ctx.sink,
            );
            out.push((
                pl,
                map_rounding(rt.rounding, ctx.default_rounding, ctx.interner),
            ));
        }
    }
    out
}

/// Lowers `SizeErrorHandlers` into `(on_size_error, not_on_size_error)`.
///
/// # Arguments
///
/// * `se` - AST size error handlers.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_size_error(
    se: &SizeErrorHandlers,
    ctx: &mut UnitLowerCtx<'_>,
) -> (Vec<HirStmt>, Vec<HirStmt>) {
    let mut a = Vec::new();
    let mut b = Vec::new();
    lower_stmt_slice(&se.on_size_error, &mut a, ctx);
    if let Some(first) = se.on_size_error.first()
        && a.is_empty()
    {
        a.push(HirStmt::Sentence {
            body: Vec::new(),
            span: first.span(),
        });
    }
    lower_stmt_slice(&se.not_on_size_error, &mut b, ctx);
    if let Some(first) = se.not_on_size_error.first()
        && b.is_empty()
    {
        b.push(HirStmt::Sentence {
            body: Vec::new(),
            span: first.span(),
        });
    }
    (a, b)
}

/// Maps AST [`RoundingSpec`] to [`HirRounding`] across all eight ISO/IEC 1989:2023 modes.
///
/// # Arguments
///
/// * `r` - AST rounding spec.
/// * `default_rounding` - Unit default `ROUNDED` mode (`OPTIONS. DEFAULT ROUNDED`).
/// * `interner` - Symbol interner for resolving explicit `MODE IS ...` keywords.
#[must_use]
pub(super) fn map_rounding(
    r: RoundingSpec,
    default_rounding: HirRounding,
    interner: &SymbolInterner,
) -> HirRounding {
    match r {
        RoundingSpec::Unrounded => HirRounding::Truncate,
        RoundingSpec::Rounded(None) => default_rounding,
        RoundingSpec::Rounded(Some(sym)) => match interner.resolve_canonical(sym).unwrap_or("") {
            "TRUNCATION" => HirRounding::Truncate,
            "NEAREST-EVEN" => HirRounding::NearestEven,
            "NEAREST-TOWARD-ZERO" => HirRounding::NearestTowardZero,
            "PROHIBITED" => HirRounding::Prohibited,
            "TOWARD-GREATER" => HirRounding::TowardGreater,
            "TOWARD-LESSER" => HirRounding::TowardLesser,
            "AWAY-FROM-ZERO" => HirRounding::AwayFromZero,
            _ => HirRounding::NearestAwayFromZero,
        },
    }
}

/// Maps AST [`RelOp`] to [`HirRelOp`].
///
/// # Arguments
///
/// * `op` - AST relational operator.
#[must_use]
pub(super) const fn map_rel_op(op: RelOp) -> HirRelOp {
    match op {
        RelOp::Eq => HirRelOp::Eq,
        RelOp::Ne => HirRelOp::Ne,
        RelOp::Lt => HirRelOp::Lt,
        RelOp::Le => HirRelOp::Le,
        RelOp::Gt => HirRelOp::Gt,
        RelOp::Ge => HirRelOp::Ge,
    }
}
