//! Cohesive `control_flow` submodule for `lower_from_hir`.

use super::fast_edit_display::{map_hir_rounding, try_eval_unscaled_place_as_i64};
use super::fast_int_arith::is_descendant_item;
use super::storage_globals::emit_i8;
use super::{
    DeferredRemainderDivRemSpec, DynamicGroupValueFillSpec, FastIntModRemSpec, ModuleLowerState,
    PreEvalM12Display, ProgramLowerCtx, append_val, emit_const_slice, emit_decimal_expr,
    emit_display_operand, emit_fast_int_mod_rem, emit_i32, emit_i64, emit_rt_call,
    emit_size_error_branch, emit_spec_slice, eval_expr_as_i64_ok, expr_span, finish_ok, keep_ok,
    keep_unit, lower_move_source_args_ok, lower_place_view, lower_place_view_allow_null_ok,
    lower_place_view_ok, lower_stmt_slice_ok,
};
use crate::ops::{RtDispatchTarget, llvm_ptr_type};
use crate::opt_fastpath::{FastIntWidth, ModuloSemantics};
use crate::storage_init::{
    SubscriptedInitPlan, build_serialized_init_plan, enumerate_subscripted_init_plans,
    make_runtime_field_spec,
};
use coblang_common::{DataItemId, DigitCount, Result, ScaleFactor, SourceSpan};
use coblang_hir::{
    BinaryEndianness, DataCategory, DynamicOdoPresence, ExceptionCheckMask, HirAdvancing, HirBinOp,
    HirConstValue, HirDataItem, HirDisplayDevice, HirDivideRemainderSpec, HirExpr, HirFigurative,
    HirInitFiller, HirInitValueMode, HirM12Arg, HirM12Callee, HirM12FunctionCall, HirPlace,
    HirStmt, HirType, Signedness, TruncationPolicy,
};
use coblang_intrinsics::IntrinsicId;
use coblang_rt_core::{
    LineAdvancing, OutputDevice,
    desc_codec::encode_data_category,
    field_ops::{RuntimeMoveSourceKind, rounding_to_abi_code},
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::TypeAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

/// Evaluates `expr` as a signed `i64` SSA value (for subscripts, `RefMod` offsets/lengths, and exit codes).
///
/// # Arguments
///
/// * `expr` - Integer-valued expression node.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if operand lowering fails.
pub(crate) fn eval_expr_as_i64<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let loc = state.loc_or_unknown(expr_span(expr));
    if let HirExpr::LengthOf(pl) = expr {
        let pv = lower_place_view_allow_null_ok(pl, block, prog_ctx, state);
        return crate::lower_m11::effective_place_call_len(
            pl, pv.len_i64, block, prog_ctx, state, loc,
        );
    }
    let i64_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 64).into();
    if let HirExpr::Const {
        value: HirConstValue::Decimal { text, scale, sign },
        ..
    } = expr
        && scale.get() == 0
    {
        let trimmed = state.interner.resolve_original(*text).unwrap_or("").trim();
        let is_neg = *sign == coblang_hir::HirDecimalSign::Negative || trimmed.starts_with('-');
        if let Ok(mag) = trimmed.trim_start_matches(['+', '-']).parse::<i64>() {
            let v = if is_neg { -mag } else { mag };
            return Ok(emit_i64(v, block, prog_ctx, state, loc));
        }
    }
    if let HirExpr::Place(pl) = expr
        && let Some(val) = keep_ok(
            try_eval_unscaled_place_as_i64(pl, i64_ty, block, prog_ctx, state, loc),
            None,
            state,
        )
    {
        return Ok(val);
    }
    if let HirExpr::Neg(inner) = expr
        && expr_is_unscaled_integer(inner)
    {
        let inner_v = eval_expr_as_i64_ok(inner, block, prog_ctx, state);
        let zero_v = emit_i64(0, block, prog_ctx, state, loc);
        return Ok(append_val(
            block,
            arith::subi(zero_v, inner_v, loc),
            prog_ctx.fallback_val,
        ));
    }
    if let HirExpr::Binary {
        op: op @ (HirBinOp::Add | HirBinOp::Sub | HirBinOp::Mul),
        lhs,
        rhs,
        ..
    } = expr
        && expr_is_unscaled_integer(lhs)
        && expr_is_unscaled_integer(rhs)
    {
        let lv = eval_expr_as_i64_ok(lhs, block, prog_ctx, state);
        let rv = eval_expr_as_i64_ok(rhs, block, prog_ctx, state);
        let bin = match op {
            HirBinOp::Add => arith::addi(lv, rv, loc),
            HirBinOp::Sub => arith::subi(lv, rv, loc),
            _ => arith::muli(lv, rv, loc),
        };
        return finish_ok(append_val(block, bin, prog_ctx.fallback_val), state);
    }
    if let HirExpr::M12Call(call) = expr
        && let Some((sem, lhs, rhs)) = match_unscaled_mod_rem_call(call)
        && expr_is_unscaled_integer(lhs)
        && expr_is_unscaled_integer(rhs)
    {
        let lv = eval_expr_as_i64_ok(lhs, block, prog_ctx, state);
        let rv = eval_expr_as_i64_ok(rhs, block, prog_ctx, state);
        let ec_opt = prog_ctx
            .has_ec_tracking
            .then_some((call.location_sym, call.span));
        let m_loc = state.loc_or_unknown(call.span);
        return emit_fast_int_mod_rem(
            &FastIntModRemSpec {
                operands: (lv, rv),
                semantics: sem,
                ec_opt,
                width: FastIntWidth::I64,
                int_ty: i64_ty,
            },
            block,
            prog_ctx,
            state,
            m_loc,
        );
    }

    eval_expr_as_i64_slow(expr, block, prog_ctx, state, loc)
}

/// Extracts `(ModuloSemantics, lhs, rhs)` if `call` is an un-refmodded `FUNCTION MOD(a, b)` or `FUNCTION REM(a, b)`.
///
/// # Arguments
///
/// * `call` - Candidate [`HirM12FunctionCall`].
#[must_use]
pub(super) const fn match_unscaled_mod_rem_call(
    call: &HirM12FunctionCall,
) -> Option<(ModuloSemantics, &HirExpr, &HirExpr)> {
    if call.refmod.is_some() {
        return None;
    }
    let HirM12Callee::Intrinsic { abi_code } = call.callee else {
        return None;
    };
    let sem = if abi_code == IntrinsicId::Mod.to_abi_code() {
        ModuloSemantics::FlooredIsoMod
    } else if abi_code == IntrinsicId::Rem.to_abi_code() {
        ModuloSemantics::TruncatedIsoRem
    } else {
        return None;
    };
    let [HirM12Arg::Expr(lhs), HirM12Arg::Expr(rhs)] = call.args.as_slice() else {
        return None;
    };
    Some((sem, lhs, rhs))
}

/// Returns `true` when `expr` evaluates to an unscaled (`scale == 0`) integer or index value without fractional rounding.
///
/// # Arguments
///
/// * `expr` - Candidate HIR expression.
#[must_use]
pub(super) fn expr_is_unscaled_integer(expr: &HirExpr) -> bool {
    match expr {
        HirExpr::Const {
            value: HirConstValue::Decimal { scale, .. },
            ..
        } => scale.get() == 0,
        HirExpr::LengthOf(_)
        | HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            ..
        } => true,
        HirExpr::Place(pl) if pl.refmod.is_none() => match &pl.effective_ty {
            HirType::Index => true,
            HirType::BinaryInt { scale, .. }
            | HirType::ZonedDecimal { scale, .. }
            | HirType::PackedDecimal { scale, .. } => scale.get() == 0,
            _ => false,
        },
        HirExpr::Neg(inner) => expr_is_unscaled_integer(inner),
        HirExpr::Binary {
            op: HirBinOp::Add | HirBinOp::Sub | HirBinOp::Mul,
            lhs,
            rhs,
            ..
        } => expr_is_unscaled_integer(lhs) && expr_is_unscaled_integer(rhs),
        HirExpr::M12Call(call) => match_unscaled_mod_rem_call(call)
            .is_some_and(|(_, a, b)| expr_is_unscaled_integer(a) && expr_is_unscaled_integer(b)),
        _ => false,
    }
}

/// Evaluates non-fast-path `HirExpr` operands into an `i64` stack slot via `MoveDesc` or `DecimalEvalStack`.
///
/// # Arguments
///
/// * `expr` - HIR expression to evaluate.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if scratch storage, `MoveDesc`, or `DecimalEvalStack` emission fails.
pub(super) fn eval_expr_as_i64_slow<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let i64_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 64).into();
    let scratch_ty = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let scratch_spec = make_runtime_field_spec(scratch_ty, prog_ctx.prog.formatting);
    let (sp_ptr, sp_len) = emit_spec_slice(&scratch_spec, block, prog_ctx, state, loc);
    let one_i64 = emit_i64(1, block, prog_ctx, state, loc);
    let ptr_ty = llvm_ptr_type(state.ctx);
    let scratch_ptr = append_val(
        block,
        llvm::alloca(
            state.ctx.raw(),
            one_i64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        one_i64,
    );
    let eight = emit_i64(8, block, prog_ctx, state, loc);
    let z0 = emit_i32(0, block, prog_ctx, state, loc);

    if let HirExpr::Place(pl) = expr {
        let pv = lower_place_view(pl, block, prog_ctx, state)?;
        let (src_spec_ptr, src_spec_len) = emit_spec_slice(&pv.spec, block, prog_ctx, state, loc);
        let kind_v = emit_i32(
            RuntimeMoveSourceKind::Field.to_abi_code(),
            block,
            prog_ctx,
            state,
            loc,
        );
        let _ignored = emit_rt_call(
            RtDispatchTarget::MoveDesc,
            &[
                kind_v,
                pv.ptr,
                pv.len_i64,
                src_spec_ptr,
                src_spec_len,
                scratch_ptr,
                eight,
                sp_ptr,
                sp_len,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok(append_val(
            block,
            llvm::load(
                state.ctx.raw(),
                scratch_ptr,
                i64_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        ));
    }

    // General expression fallback: evaluate on `DecimalEvalStack` and store into `scratch_ptr` (`i64`).
    let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
    emit_decimal_expr(expr, block, prog_ctx, state)?;
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecStore,
        &[scratch_ptr, eight, sp_ptr, sp_len, z0, z0, z0],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok(
        append_val(
            block,
            llvm::load(
                state.ctx.raw(),
                scratch_ptr,
                i64_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        ),
        state,
    )
}

/// Lowers `HirStmt::DivideRemainder`.
///
/// # Arguments
///
/// * `spec` - `DIVIDE ... REMAINDER` specification.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if operand evaluation, `DecDivRem`, or `SIZE ERROR` handler lowering fails.
pub(super) fn lower_divide_remainder<'ctx, 'b, 'e: 'b>(
    spec: &HirDivideRemainderSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let has_se = !spec.on_size_error.is_empty() || !spec.not_on_size_error.is_empty();
    let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
    keep_unit(
        emit_decimal_expr(&spec.dividend, block, prog_ctx, state),
        state,
    );
    keep_unit(
        emit_decimal_expr(&spec.divisor, block, prog_ctx, state),
        state,
    );

    let qv = lower_place_view_ok(&spec.quotient.0, block, prog_ctx, state);
    let (qs_ptr, qs_len) = emit_spec_slice(&qv.spec, block, prog_ctx, state, loc);
    let q_rnd = emit_i32(
        rounding_to_abi_code(map_hir_rounding(spec.quotient.1)),
        block,
        prog_ctx,
        state,
        loc,
    );
    let flag_ov = emit_i32(i32::from(has_se), block, prog_ctx, state, loc);
    let defer_rem = !spec.remainder.subscripts.is_empty() || spec.remainder.refmod.is_some();

    let st = if defer_rem {
        keep_ok(
            emit_deferred_remainder_divrem(
                &DeferredRemainderDivRemSpec {
                    div_spec: spec,
                    qv: &qv,
                    qs_ptr,
                    qs_len,
                    q_rnd,
                    flag_ov,
                },
                block,
                prog_ctx,
                state,
                loc,
            ),
            prog_ctx.fallback_val,
            state,
        )
    } else {
        let rv = lower_place_view_ok(&spec.remainder, block, prog_ctx, state);
        let (rs_ptr, rs_len) = emit_spec_slice(&rv.spec, block, prog_ctx, state, loc);
        emit_rt_call(
            RtDispatchTarget::DecDivRem,
            &[
                qv.ptr, qv.len_i64, qs_ptr, qs_len, q_rnd, rv.ptr, rv.len_i64, rs_ptr, rs_len,
                flag_ov,
            ],
            block,
            prog_ctx,
            state,
            loc,
        )
    };
    if has_se {
        let z0 = emit_i32(0, block, prog_ctx, state, loc);
        let cond = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, st, z0, loc),
            prog_ctx.fallback_val,
        );
        keep_unit(
            emit_size_error_branch(
                cond,
                &spec.on_size_error,
                &spec.not_on_size_error,
                loc,
                block,
                prog_ctx,
                state,
            ),
            state,
        );
    }
    finish_ok((), state)
}

/// Evaluates `DecDivRem` into stack-allocated temporary remainder storage so subscripted/refmodded
/// `REMAINDER` operands observe updated `GIVING` quotient values and remain unchanged on `SIZE ERROR`.
///
/// # Arguments
///
/// * `req` - Pre-lowered quotient view/descriptor values and `DIVIDE ... REMAINDER` specification.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if `DecDivRem`, remainder place lowering, or `RawCopy` dispatch fails.
pub(super) fn emit_deferred_remainder_divrem<'ctx, 'b, 'e: 'b>(
    req: &DeferredRemainderDivRemSpec<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let i8_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let r_cap_bytes = i64::from(
        req.div_spec
            .remainder
            .effective_ty
            .static_byte_size_for_target(state.pointer_width)
            .max(1),
    );
    let r_cap_v = emit_i64(r_cap_bytes, block, prog_ctx, state, loc);
    let tmp_r_ptr = append_val(
        block,
        llvm::alloca(
            state.ctx.raw(),
            r_cap_v,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
        ),
        r_cap_v,
    );
    let r_spec = make_runtime_field_spec(
        req.div_spec.remainder.effective_ty.clone(),
        prog_ctx.prog.formatting,
    );
    let (rs_ptr, rs_len) = emit_spec_slice(&r_spec, block, prog_ctx, state, loc);
    let st_v = emit_rt_call(
        RtDispatchTarget::DecDivRem,
        &[
            req.qv.ptr,
            req.qv.len_i64,
            req.qs_ptr,
            req.qs_len,
            req.q_rnd,
            tmp_r_ptr,
            r_cap_v,
            rs_ptr,
            rs_len,
            req.flag_ov,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    let z0 = emit_i32(0, block, prog_ctx, state, loc);
    let ok_cond = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, st_v, z0, loc),
        prog_ctx.fallback_val,
    );
    let ok_reg = Region::new();
    let ok_blk = ok_reg.append_block(Block::new(&[]));
    let rv = lower_place_view_ok(&req.div_spec.remainder, &ok_blk, prog_ctx, state);
    let _ignored = emit_rt_call(
        RtDispatchTarget::RawCopy,
        &[rv.ptr, tmp_r_ptr, rv.len_i64],
        &ok_blk,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = ok_blk.append_operation(scf::r#yield(&[], loc));
    let skip_reg = Region::new();
    let skip_blk = skip_reg.append_block(Block::new(&[]));
    let _ignored = skip_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(ok_cond, &[], ok_reg, skip_reg, loc));
    finish_ok(st_v, state)
}

/// Lowers `HirStmt::Initialize` across all target places and `REPLACING` rules.
///
/// # Arguments
///
/// * `init_spec` - `(targets, filler, value_mode, span)` tuple.
/// * `replacements` - `(DataCategory, replacement_expr)` rules.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if target view lowering, plan serialization, or `INITIALIZE` dispatch fails.
pub(super) fn lower_initialize<'ctx, 'b, 'e: 'b>(
    init_spec: (&[HirPlace], HirInitFiller, HirInitValueMode, SourceSpan),
    replacements: &[(DataCategory, HirExpr)],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let (targets, filler, value_mode, span) = init_spec;
    let loc = state.loc_or_unknown(span);
    for target in targets {
        let tv = lower_place_view(target, block, prog_ctx, state)?;
        let has_unbounded = prog_ctx
            .prog
            .data_items
            .get((target.item.as_u32() as usize)..)
            .unwrap_or(&[])
            .iter()
            .take_while(|cand| {
                cand.id == target.item
                    || is_descendant_item(cand.id, target.item, &prog_ctx.prog.data_items)
            })
            .any(|cand| cand.dimensions.iter().any(|d| d.max == u32::MAX));
        let init_len = if value_mode != HirInitValueMode::DefaultCategory
            && target.refmod.is_none()
            && !has_unbounded
        {
            let elem_cap = target
                .effective_ty
                .static_byte_size_for_target(state.pointer_width);
            let cap = if target.subscripts.is_empty() {
                prog_ctx
                    .prog
                    .data_items
                    .get(target.item.as_u32() as usize)
                    .map_or(elem_cap, |it| it.total_byte_size)
            } else {
                elem_cap
            };
            emit_i64(i64::from(cap.max(1)), block, prog_ctx, state, loc)
        } else {
            tv.len_i64
        };
        if value_mode != HirInitValueMode::DefaultCategory
            && replacements.is_empty()
            && is_dynamic_group_init_target(target, has_unbounded)
            && let Some(dyn_val) =
                uniform_group_init_const(target.item, &prog_ctx.prog.data_items).cloned()
        {
            keep_unit(
                emit_dynamic_group_value_fill(
                    &DynamicGroupValueFillSpec {
                        val: &dyn_val,
                        dst_ptr: tv.ptr,
                        dst_len: init_len,
                        span,
                    },
                    block,
                    prog_ctx,
                    state,
                    loc,
                ),
                state,
            );
            continue;
        }
        let (plan_ptr, plan_len) = resolve_initialize_plan_slice(
            target,
            tv.ptr,
            (filler, value_mode),
            block,
            prog_ctx,
            state,
            loc,
        );

        let _ignored = emit_rt_call(
            RtDispatchTarget::InitBegin,
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
        for (cat, rep_expr) in replacements {
            let cat_v = emit_i8(encode_data_category(*cat), block, prog_ctx, state, loc);
            let (kind_v, p, l, sp_p, sp_l) =
                lower_move_source_args_ok(rep_expr, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::InitPushRep,
                &[cat_v, kind_v, p, l, sp_p, sp_l],
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        let _ignored = emit_rt_call(
            RtDispatchTarget::InitExec,
            &[tv.ptr, init_len, plan_ptr, plan_len],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Resolves the `(plan_ptr, plan_len)` serialized `INITIALIZE` plan slice for `target`.
///
/// # Arguments
///
/// * `target` - Initialized [`HirPlace`].
/// * `target_ptr` - Lowered base pointer of `target`.
/// * `modes` - `(filler, value_mode)` policy pair.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn resolve_initialize_plan_slice<'ctx, 'b, 'e: 'b>(
    target: &HirPlace,
    target_ptr: Value<'ctx, 'b>,
    modes: (HirInitFiller, HirInitValueMode),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (filler, value_mode) = modes;
    if let Some(variants) = keep_ok(
        enumerate_subscripted_init_plans(target, filler, value_mode, prog_ctx.prog, state.interner),
        None,
        state,
    ) {
        keep_ok(
            select_subscripted_init_plan_slice(
                target, target_ptr, &variants, block, prog_ctx, state, loc,
            ),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        )
    } else {
        let plan_bytes = keep_ok(
            build_serialized_init_plan(target, filler, value_mode, prog_ctx.prog, state.interner),
            Vec::new(),
            state,
        );
        emit_const_slice(&plan_bytes, block, prog_ctx, state, loc)
    }
}

/// Returns `true` when `target` is reference-modified or has runtime-dependent ODO/unbounded bounds.
///
/// # Arguments
///
/// * `target` - Initialized [`HirPlace`].
/// * `has_unbounded` - Whether `target` or a descendant owns an `OCCURS UNBOUNDED` dimension.
pub(super) const fn is_dynamic_group_init_target(target: &HirPlace, has_unbounded: bool) -> bool {
    target.refmod.is_some()
        || has_unbounded
        || matches!(
            target.effective_ty,
            HirType::Group {
                odo_presence: DynamicOdoPresence::HasDynamicOdo,
                ..
            }
        )
}

/// Returns `Some(&HirConstValue)` when `group_id` is a group carrying an `initial_value` and no descendant
/// overrides it with a distinct `initial_value` (`run_extensions/0020`).
///
/// # Arguments
///
/// * `group_id` - Target [`DataItemId`].
/// * `items` - Program [`HirDataItem`] slice.
pub(super) fn uniform_group_init_const(
    group_id: DataItemId,
    items: &[HirDataItem],
) -> Option<&HirConstValue> {
    items
        .get(group_id.as_u32() as usize)
        .filter(|base| matches!(base.ty, HirType::Group { .. }))
        .and_then(|base| base.initial_value.as_ref())
        .filter(|_| {
            !items
                .get((group_id.as_u32() as usize + 1)..)
                .unwrap_or(&[])
                .iter()
                .take_while(|cand| is_descendant_item(cand.id, group_id, items))
                .any(|cand| cand.initial_value.is_some())
        })
}

/// Fills `(spec.dst_ptr, spec.dst_len)` dynamically with `spec.val` via `MoveDesc` when `dst_len > 0` (`run_extensions/0020`).
///
/// # Arguments
///
/// * `spec` - Group `VALUE` constant, target pointer/length, and statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if source literal lowering or `MoveDesc` dispatch fails.
pub(super) fn emit_dynamic_group_value_fill<'ctx, 'b, 'e: 'b>(
    spec: &DynamicGroupValueFillSpec<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let gt_zero = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Sgt, spec.dst_len, z64, loc),
        prog_ctx.fallback_val,
    );
    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    let src_expr = HirExpr::Const {
        value: spec.val.clone(),
        span: spec.span,
    };
    let (kind_v, src_ptr, src_len, spec_ptr, spec_len) =
        lower_move_source_args_ok(&src_expr, &then_blk, prog_ctx, state, loc);
    let alpha_spec = make_runtime_field_spec(
        HirType::Alphanumeric {
            byte_len: 1,
            justified: coblang_hir::JustifiedSpec::Left,
        },
        prog_ctx.prog.formatting,
    );
    let (alpha_ptr, alpha_len) = emit_spec_slice(&alpha_spec, &then_blk, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::MoveDesc,
        &[
            kind_v,
            src_ptr,
            src_len,
            spec_ptr,
            spec_len,
            spec.dst_ptr,
            spec.dst_len,
            alpha_ptr,
            alpha_len,
        ],
        &then_blk,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));
    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(gt_zero, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}

/// Selects the `(plan_ptr, plan_len)` slice matching `sub_ptr`'s byte offset from the unsubscripted table base.
///
/// # Arguments
///
/// * `target` - Subscripted target [`HirPlace`].
/// * `sub_ptr` - Lowered element pointer for `target`.
/// * `variants` - Non-empty [`SubscriptedInitPlan`] entries.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if unsubscripted base lowering or plan constant interning fails.
pub(super) fn select_subscripted_init_plan_slice<'ctx, 'b, 'e: 'b>(
    target: &HirPlace,
    sub_ptr: Value<'ctx, 'b>,
    variants: &[SubscriptedInitPlan],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let mut unsub = target.clone();
    unsub.subscripts.clear();
    unsub.refmod = None;
    unsub.check_mask = ExceptionCheckMask::NONE;
    let unsub_view = lower_place_view_ok(&unsub, block, prog_ctx, state);
    let sub_addr = crate::lower_m11::emit_ptr_to_i64(sub_ptr, block, prog_ctx, state, loc);
    let base_addr = crate::lower_m11::emit_ptr_to_i64(unsub_view.ptr, block, prog_ctx, state, loc);
    let rel_bytes = append_val(
        block,
        arith::subi(sub_addr, base_addr, loc),
        prog_ctx.fallback_val,
    );
    let first_bytes = variants
        .first()
        .map_or(&[][..], |v| v.plan_bytes.as_slice());
    let (mut cur_ptr, mut cur_len) = emit_const_slice(first_bytes, block, prog_ctx, state, loc);
    for variant in variants.iter().skip(1) {
        let (cand_ptr, cand_len) =
            emit_const_slice(&variant.plan_bytes, block, prog_ctx, state, loc);
        let expected = emit_i64(i64::from(variant.rel_offset), block, prog_ctx, state, loc);
        let cond = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, rel_bytes, expected, loc),
            prog_ctx.fallback_val,
        );
        cur_ptr = append_val(
            block,
            arith::select(cond, cand_ptr, cur_ptr, loc),
            prog_ctx.fallback_val,
        );
        cur_len = append_val(
            block,
            arith::select(cond, cand_len, cur_len, loc),
            prog_ctx.fallback_val,
        );
    }
    finish_ok((cur_ptr, cur_len), state)
}

/// Lowers `HirStmt::Display` and `HirStmt::DisplayGuarded` via staged `DispBegin` / `DispPush*` / `DispFlush` ops.
///
/// # Arguments
///
/// * `operands` - Expressions to display in left-to-right order.
/// * `disp_opts` - `(device, advancing, span)` tuple.
/// * `handlers` - `(on_exception, not_on_exception)` statement lists.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if operand evaluation or display staging dispatch fails.
pub(super) fn lower_display<'ctx, 'b, 'e: 'b>(
    operands: &[HirExpr],
    disp_opts: (HirDisplayDevice, HirAdvancing, SourceSpan),
    handlers: (&[HirStmt], &[HirStmt]),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let (device, advancing, span) = disp_opts;
    let (on_exception, not_on_exception) = handlers;
    let loc = state.loc_or_unknown(span);
    if prog_ctx.has_ec_tracking
        || matches!(
            device,
            HirDisplayDevice::Printer | HirDisplayDevice::Syspunch
        )
    {
        crate::lower_m13::emit_arm_stmt_location("DISPLAY", span, block, prog_ctx, state, loc);
    }
    let mut pre_m12 = Vec::new();
    keep_unit(
        collect_pre_eval_m12_display(operands, &mut pre_m12, block, prog_ctx, state, loc),
        state,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::DispBegin,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );
    let mut m12_idx = 0_usize;
    for op_expr in operands {
        emit_display_operand_with_m12(
            op_expr,
            &pre_m12,
            &mut m12_idx,
            block,
            prog_ctx,
            state,
            loc,
        )?;
    }
    let dev_code = match device {
        HirDisplayDevice::Stdout => OutputDevice::Stdout.to_abi_code(),
        HirDisplayDevice::Stderr => OutputDevice::Stderr.to_abi_code(),
        HirDisplayDevice::Printer => OutputDevice::Printer.to_abi_code(),
        HirDisplayDevice::Syspunch => OutputDevice::Syspunch.to_abi_code(),
    };
    let adv_code = match advancing {
        HirAdvancing::AdvanceLine => LineAdvancing::AdvanceLine.to_abi_code(),
        HirAdvancing::NoAdvancing => LineAdvancing::NoAdvancing.to_abi_code(),
    };
    let dv = emit_i32(dev_code, block, prog_ctx, state, loc);
    let av = emit_i32(adv_code, block, prog_ctx, state, loc);
    let rc = emit_rt_call(
        RtDispatchTarget::DispFlush,
        &[dv, av],
        block,
        prog_ctx,
        state,
        loc,
    );
    if !on_exception.is_empty() || !not_on_exception.is_empty() {
        let zero = emit_i32(0, block, prog_ctx, state, loc);
        let is_err = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, rc, zero, loc),
            prog_ctx.fallback_val,
        );
        let then_region = Region::new();
        let then_blk = then_region.append_block(Block::new(&[]));
        lower_stmt_slice_ok(on_exception, &then_blk, prog_ctx, state);
        let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

        let else_region = Region::new();
        let else_blk = else_region.append_block(Block::new(&[]));
        lower_stmt_slice_ok(not_on_exception, &else_blk, prog_ctx, state);
        let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));

        let _ignored =
            block.append_operation(scf::r#if(is_err, &[], then_region, else_region, loc));
    }
    finish_ok((), state)
}

/// Pre-evaluates all non-M20 `HirExpr::M12Call` subexpressions in `operands` prior to `DispBegin`.
///
/// # Arguments
///
/// * `operands` - `DISPLAY` operand slice.
/// * `out` - Output vector of pre-evaluated tuples.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if pre-evaluating any `M12Call` subexpression fails.
pub(super) fn collect_pre_eval_m12_display<'ctx, 'b, 'e: 'b>(
    operands: &[HirExpr],
    out: &mut Vec<Option<PreEvalM12Display<'ctx, 'b>>>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    for expr in operands {
        keep_unit(
            collect_pre_eval_m12_expr(expr, out, block, prog_ctx, state, loc),
            state,
        );
    }
    finish_ok((), state)
}

/// Recursively pre-evaluates `M12Call` nodes inside `expr` (`Concat` or top-level `M12Call`).
///
/// # Arguments
///
/// * `expr` - Operand expression.
/// * `out` - Output vector of pre-evaluated tuples.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if lowering a non-deferred `M12Call` fails.
pub(super) fn collect_pre_eval_m12_expr<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    out: &mut Vec<Option<PreEvalM12Display<'ctx, 'b>>>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    match expr {
        HirExpr::Binary {
            op: HirBinOp::Concat,
            lhs,
            rhs,
            ..
        } => {
            keep_unit(
                collect_pre_eval_m12_expr(lhs, out, block, prog_ctx, state, loc),
                state,
            );
            collect_pre_eval_m12_expr(rhs, out, block, prog_ctx, state, loc)
        }
        HirExpr::M12Call(c) => {
            let skip_pre = matches!(
                c.callee,
                HirM12Callee::Intrinsic { abi_code }
                    if abi_code == IntrinsicId::HexOf.to_abi_code()
                        || abi_code == IntrinsicId::Trim.to_abi_code()
                        || abi_code == IntrinsicId::ContentOf.to_abi_code()
                        || abi_code == IntrinsicId::DisplayOf.to_abi_code()
                        || abi_code == IntrinsicId::NationalOf.to_abi_code()
            ) && c.refmod.is_none();
            if skip_pre {
                out.push(None);
            } else {
                let eval = keep_ok(
                    crate::lower_m12::pre_eval_m12_for_display(c, block, prog_ctx, state, loc),
                    (prog_ctx.fallback_val, prog_ctx.fallback_val, None),
                    state,
                );
                out.push(Some(eval));
            }
            Ok(())
        }
        _ => finish_ok((), state),
    }
}

/// Emits one `DISPLAY` operand consuming pre-evaluated `M12Call` slots in `pre_m12`.
///
/// # Arguments
///
/// * `op_expr` - Operand expression.
/// * `pre_m12` - Pre-evaluated `M12Call` buffer slice.
/// * `m12_idx` - Mutable cursor into `pre_m12`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if display operand push emission fails.
pub(super) fn emit_display_operand_with_m12<'ctx, 'b, 'e: 'b>(
    op_expr: &HirExpr,
    pre_m12: &[Option<PreEvalM12Display<'ctx, 'b>>],
    m12_idx: &mut usize,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    match op_expr {
        HirExpr::Binary {
            op: HirBinOp::Concat,
            lhs,
            rhs,
            ..
        } => {
            keep_unit(
                emit_display_operand_with_m12(lhs, pre_m12, m12_idx, block, prog_ctx, state, loc),
                state,
            );
            emit_display_operand_with_m12(rhs, pre_m12, m12_idx, block, prog_ctx, state, loc)
        }
        HirExpr::M12Call(_) => {
            let slot = pre_m12.get(*m12_idx).copied().flatten();
            *m12_idx += 1;
            if let Some((ptr, len_i64, opt_spec)) = slot {
                if let Some((sp_ptr, sp_len)) = opt_spec {
                    let _ignored = emit_rt_call(
                        RtDispatchTarget::DispPushField,
                        &[ptr, len_i64, sp_ptr, sp_len],
                        block,
                        prog_ctx,
                        state,
                        loc,
                    );
                } else {
                    let _ignored = emit_rt_call(
                        RtDispatchTarget::DispPushRaw,
                        &[ptr, len_i64],
                        block,
                        prog_ctx,
                        state,
                        loc,
                    );
                }
                finish_ok((), state)
            } else {
                emit_display_operand(op_expr, block, prog_ctx, state, loc)
            }
        }
        _ => emit_display_operand(op_expr, block, prog_ctx, state, loc),
    }
}
