//! Cohesive `decimal_and_divrem` submodule for `lower_from_hir`.

use super::driver_ext_part2::lower_const_move_source_args;
use super::fast_edit_display::{
    classify_inplace_add_sub_policy, emit_decimal_expr_osvs, emit_i128_const, expr_contains_div,
    map_hir_rounding, osvs_max_leaf_scale, osvs_targets_hint, prog_has_arith_osvs,
    prog_has_marker_item,
};
use super::{
    FastIntBinOpSpec, FastIntBinaryLoadSpec, FastIntBoundCheckSpec, FastIntModRemSpec,
    FastIntStoreGuardSpec, FastIntTruncStoreSpec, ModuleLowerState, ProgramLowerCtx, append_val,
    append_val_pair, emit_const_slice, emit_decimal_expr, emit_i32, emit_i64, emit_rt_call,
    emit_size_error_branch, emit_spec_slice, finish_ok, keep_ok, keep_unit,
    lower_move_source_args_ok, lower_place_view, lower_place_view_ok, lower_stmt_slice_ok, unimpl,
};
use crate::fast_decimal::{
    FastDecimalArithEmitSpec, FastDecimalBlockCache, ZonedZeroSignPolicy, emit_fast_decimal_arith,
    try_classify_fast_decimal_arith,
};
use crate::ops::{CobolTrimOp, RtDispatchTarget, llvm_ptr_type};
use crate::opt_fastpath::{
    FastIntArithPlan, FastIntBinOp, FastIntBoundRule, FastIntExpr, FastIntWidth, ModuloSemantics,
    try_classify_fast_int_arith_for_target,
};
use crate::storage_init::make_runtime_field_spec;
use coblang_common::{DigitCount, FeatureTag, Result, ScaleFactor, SourceSpan};
use coblang_diag::SymbolInterner;
use coblang_hir::{
    BinaryEndianness, HirConstValue, HirExpr, HirPlace, HirProgram, HirRounding, HirStmt, HirType,
    Signedness, TruncationPolicy,
};
use coblang_rt_core::{
    TrimDirection,
    field_ops::{NegZeroPolicy, RuntimeMoveSourceKind, rounding_to_abi_code},
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::{IntegerAttribute, TypeAttribute};
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

/// Encodes any non-arithmetic `HirExpr` into `(kind_i32, ptr, len_i64, spec_ptr, spec_len_i64)` for `MoveDesc` / `InitPushRep`.
///
/// # Arguments
///
/// * `src` - Source expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if lowering `src` as a runtime `MOVE` source fails.
pub(crate) fn lower_move_source_args<'ctx, 'b, 'e: 'b>(
    src: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
)> {
    let (empty_ptr, zero_i64) = emit_const_slice(&[], block, prog_ctx, state, loc);
    match src {
        HirExpr::Place(pl) => {
            let v = lower_place_view(pl, block, prog_ctx, state)?;
            let (sp_ptr, sp_len) = emit_spec_slice(&v.spec, block, prog_ctx, state, loc);
            let k = emit_i32(
                RuntimeMoveSourceKind::Field.to_abi_code(),
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok((k, v.ptr, v.len_i64, sp_ptr, sp_len))
        }
        HirExpr::Const { value, .. } => {
            lower_const_move_source_args(value, (empty_ptr, zero_i64), block, prog_ctx, state, loc)
        }
        HirExpr::CallFunction { name, args, span } => {
            lower_intrinsic_as_move_source(*name, args, *span, block, prog_ctx, state, loc)
        }
        HirExpr::M12Call(c) => {
            if let Some(res) = keep_ok(
                crate::lower_m20::try_lower_m12_call_move_source(c, block, prog_ctx, state, loc),
                None,
                state,
            ) {
                return Ok(res);
            }
            crate::lower_m12::lower_m12_call_move_source(c, block, prog_ctx, state, loc)
        }
        HirExpr::M20(m) => crate::lower_m20::lower_m20_move_source(m, block, prog_ctx, state, loc),
        HirExpr::AddressOf(pl) => {
            let addr_ptr = crate::lower_m11::eval_address_of_place(pl, block, prog_ctx, state)?;
            let raw = state.ctx.raw();
            let ptr_ty = llvm_ptr_type(state.ctx);
            let one64 = emit_i64(1, block, prog_ctx, state, loc);
            let ptr_bytes = emit_i64(
                i64::from(state.pointer_width.as_u32()),
                block,
                prog_ctx,
                state,
                loc,
            );
            let slot = append_val(
                prog_ctx.entry_block,
                llvm::alloca(
                    raw,
                    one64,
                    ptr_ty,
                    loc,
                    llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(ptr_ty))),
                ),
                prog_ctx.fallback_val,
            );
            let _ignored = block.append_operation(llvm::store(
                raw,
                addr_ptr,
                slot,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
            let ptr_spec = make_runtime_field_spec(HirType::Pointer, prog_ctx.prog.formatting);
            let (sp_ptr, sp_len) = emit_spec_slice(&ptr_spec, block, prog_ctx, state, loc);
            let k = emit_i32(
                RuntimeMoveSourceKind::Field.to_abi_code(),
                block,
                prog_ctx,
                state,
                loc,
            );
            finish_ok((k, slot, ptr_bytes, sp_ptr, sp_len), state)
        }
        HirExpr::LengthOf(_) | HirExpr::Neg(_) | HirExpr::Binary { .. } => {
            lower_decimal_expr_move_source(src, block, prog_ctx, state, loc)
        }
    }
}

/// Evaluates an inline numeric expression (`LENGTH OF`, unary `-`, or binary arithmetic) into a temporary `i64` `MOVE` source slot.
///
/// # Arguments
///
/// * `src` - Numeric expression node.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if decimal expression evaluation or descriptor interning fails.
pub(super) fn lower_decimal_expr_move_source<'ctx, 'b, 'e: 'b>(
    src: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
)> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let one64 = emit_i64(1, block, prog_ctx, state, loc);
    let eight64 = emit_i64(8, block, prog_ctx, state, loc);
    let slot = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            one64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
    keep_unit(emit_decimal_expr(src, block, prog_ctx, state), state);
    let tmp_spec = make_runtime_field_spec(
        HirType::BinaryInt {
            byte_width: 8,
            digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        prog_ctx.prog.formatting,
    );
    let (sp_ptr, sp_len) = emit_spec_slice(&tmp_spec, block, prog_ctx, state, loc);
    let z0 = emit_i32(0, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecStore,
        &[slot, eight64, sp_ptr, sp_len, z0, z0, z0],
        block,
        prog_ctx,
        state,
        loc,
    );
    let k = emit_i32(
        RuntimeMoveSourceKind::Field.to_abi_code(),
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((k, slot, eight64, sp_ptr, sp_len), state)
}

/// Lowers supported string intrinsics (`TRIM`) when used as `MOVE` / `COMPARE` operands.
///
/// # Arguments
///
/// * `name` - Interned intrinsic function name.
/// * `args` - Call arguments.
/// * `span` - Call source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::UnimplementedFeature`] for unsupported intrinsics.
pub(crate) fn lower_intrinsic_as_move_source<'ctx, 'b, 'e: 'b>(
    name: coblang_common::SymbolId,
    args: &[HirExpr],
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
)> {
    let fname = state.interner.resolve_canonical(name).unwrap_or("");
    if fname == "TRIM"
        && let Some(first) = args.first()
    {
        let dir = parse_trim_dir(args.get(1), state.interner);
        let (_, s_ptr, s_len, _, _) = lower_move_source_args_ok(first, block, prog_ctx, state, loc);
        let trim_op = crate::ops::unwrap_built_op(
            CobolTrimOp {
                src_ptr: s_ptr,
                src_len: s_len,
                direction: dir,
            }
            .build(state.ctx, loc),
            loc,
        );
        let (t_ptr, t_len) = append_val_pair(block, trim_op, prog_ctx.fallback_val);
        let (empty_ptr, zero_i64) = emit_const_slice(&[], block, prog_ctx, state, loc);
        let k = emit_i32(
            RuntimeMoveSourceKind::AlphanumericLiteral.to_abi_code(),
            block,
            prog_ctx,
            state,
            loc,
        );
        return finish_ok((k, t_ptr, t_len, empty_ptr, zero_i64), state);
    }
    Err(unimpl(
        FeatureTag::FeatureIntrinsics,
        format!("FUNCTION {fname}"),
        state.source_map,
        span,
    ))
}

/// Extracts [`TrimDirection`] from an optional second `FUNCTION TRIM` argument.
///
/// # Arguments
///
/// * `arg` - Optional second argument (`LEADING` / `TRAILING`).
/// * `interner` - Symbol interner.
pub(super) fn parse_trim_dir(arg: Option<&HirExpr>, interner: &SymbolInterner) -> TrimDirection {
    let Some(HirExpr::Const {
        value: HirConstValue::Bytes(b),
        ..
    }) = arg
    else {
        _ = interner;
        return TrimDirection::Both;
    };
    if b.eq_ignore_ascii_case(b"LEADING") {
        TrimDirection::Leading
    } else if b.eq_ignore_ascii_case(b"TRAILING") {
        TrimDirection::Trailing
    } else {
        TrimDirection::Both
    }
}

/// Builds a [`crate::fast_decimal::FastDecimalArithPlan`] with [`ZonedZeroSignPolicy`] for a single-target `AssignArith`.
///
/// # Arguments
///
/// * `targets` - Destination `(place, rounding)` slice.
/// * `has_se` - `true` when `ON SIZE ERROR` or `NOT ON SIZE ERROR` is attached.
/// * `expr` - Right-hand arithmetic expression.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
pub(super) fn try_build_assign_fast_decimal_plan<'a>(
    targets: &'a [(HirPlace, HirRounding)],
    has_se: bool,
    expr: &'a HirExpr,
    prog: &'a HirProgram,
    interner: &SymbolInterner,
) -> Option<crate::fast_decimal::FastDecimalArithPlan<'a>> {
    let [(dst_pl, rnd)] = targets else {
        return None;
    };
    let neg_pol = classify_inplace_add_sub_policy(dst_pl, *rnd, has_se, expr);
    if neg_pol == NegZeroPolicy::PackedIntByteCapacity {
        return None;
    }
    let dec_plan = try_classify_fast_decimal_arith(dst_pl, *rnd, expr, prog, interner)?;
    let zero_pol = if neg_pol == NegZeroPolicy::PreserveExistingNegZero {
        ZonedZeroSignPolicy::ArithPreserveExistingNegZero
    } else {
        ZonedZeroSignPolicy::ArithModuloNegZero
    };
    Some(dec_plan.with_zero_sign_policy(zero_pol))
}

/// Lowers `HirStmt::AssignArith` via `opt_fastpath` (inline `i128`) or `DecimalEvalStack` (38/76-digit exact).
///
/// # Arguments
///
/// * `arith_op` - `(targets, expr, span)` tuple.
/// * `se_handlers` - `(on_size_error, not_on_size_error)` statement slices.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if expression evaluation, destination store, or `SIZE ERROR` handler lowering fails.
pub(super) fn lower_assign_arith<'ctx, 'b, 'e: 'b>(
    arith_op: (&[(HirPlace, HirRounding)], &HirExpr, SourceSpan),
    se_handlers: (&[HirStmt], &[HirStmt]),
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let (targets, expr, span) = arith_op;
    let is_iso_arith = prog_ctx.prog.arithmetic_mode != coblang_hir::HirArithmeticMode::Native;
    let is_osvs_div = prog_has_arith_osvs(prog_ctx.prog, state.interner) && expr_contains_div(expr);
    if !prog_ctx.has_ec_tracking
        && !is_osvs_div
        && !is_iso_arith
        && let Some(fast_plan) = try_classify_fast_int_arith_for_target(
            targets,
            expr,
            state.interner,
            state.pointer_width,
        )
    {
        if !se_handlers.0.is_empty() || !se_handlers.1.is_empty() {
            bb_cache.clear();
        } else {
            bb_cache.remove(fast_plan.dst_place.item);
        }
        return emit_fast_int_arith(&fast_plan, se_handlers, span, block, prog_ctx, state);
    }

    let (on_se, not_se) = se_handlers;
    let has_se = !on_se.is_empty() || !not_se.is_empty();
    let check_gnu_num =
        prog_has_marker_item(prog_ctx.prog, state.interner, "__COBLANG_GNU_DEBUG_NUMERIC");
    if !prog_ctx.has_ec_tracking
        && !is_osvs_div
        && !is_iso_arith
        && !check_gnu_num
        && let Some(dec_plan) =
            try_build_assign_fast_decimal_plan(targets, has_se, expr, prog_ctx.prog, state.interner)
    {
        return emit_fast_decimal_arith(
            &FastDecimalArithEmitSpec {
                plan: &dec_plan,
                se_handlers,
                span,
                non_aliased: &prog_ctx.non_aliased_fast_items,
            },
            bb_cache,
            block,
            prog_ctx,
            state,
        );
    }
    bb_cache.clear();
    let loc = state.loc_or_unknown(span);
    if has_se || prog_ctx.has_ec_tracking {
        crate::lower_m13::emit_arm_stmt_location("COMPUTE", span, block, prog_ctx, state, loc);
    }

    let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
    if is_osvs_div {
        let dmax = osvs_max_leaf_scale(expr)
            .max(osvs_targets_hint(targets))
            .clamp(0, 20);
        let _ignored = keep_ok(
            emit_decimal_expr_osvs(expr, dmax, block, prog_ctx, state),
            0,
            state,
        );
    } else {
        emit_decimal_expr(expr, block, prog_ctx, state)?;
    }

    let any_se = emit_decimal_assign_targets((targets, expr, has_se), loc, block, prog_ctx, state)?;

    if has_se {
        keep_unit(
            emit_size_error_branch(any_se, on_se, not_se, loc, block, prog_ctx, state),
            state,
        );
    }
    Ok(())
}

/// Emits `DecStore` calls across `targets` for a decimal expression assignment and returns the accumulated `i1` `SIZE ERROR` flag.
///
/// # Arguments
///
/// * `assign_spec` - `(targets, expr, has_se)` tuple describing target places/roundings, source expression, and `SIZE ERROR` presence.
/// * `loc` - Active MLIR source [`Location`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if `lower_place_view` fails for any destination place.
pub(super) fn emit_decimal_assign_targets<'ctx, 'b, 'e: 'b>(
    assign_spec: (&[(HirPlace, HirRounding)], &HirExpr, bool),
    loc: Location<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let (targets, expr, has_se) = assign_spec;
    let i1_ty = IntegerType::new(state.ctx.raw(), 1).into();
    let mut any_se = append_val(
        block,
        arith::constant(state.ctx.raw(), IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    let zero_i32 = emit_i32(0, block, prog_ctx, state, loc);
    let flag_ov = emit_i32(i32::from(has_se), block, prog_ctx, state, loc);

    for (dst_pl, rnd) in targets {
        let dv = lower_place_view(dst_pl, block, prog_ctx, state)?;
        let (ds_ptr, ds_len) = emit_spec_slice(&dv.spec, block, prog_ctx, state, loc);
        let rnd_v = emit_i32(
            rounding_to_abi_code(map_hir_rounding(*rnd)),
            block,
            prog_ctx,
            state,
            loc,
        );
        let nz_v = emit_i32(
            classify_inplace_add_sub_policy(dst_pl, *rnd, has_se, expr).to_abi_code(),
            block,
            prog_ctx,
            state,
            loc,
        );
        let st = emit_rt_call(
            RtDispatchTarget::DecStore,
            &[dv.ptr, dv.len_i64, ds_ptr, ds_len, rnd_v, flag_ov, nz_v],
            block,
            prog_ctx,
            state,
            loc,
        );
        let is_err = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, st, zero_i32, loc),
            prog_ctx.fallback_val,
        );
        any_se = append_val(
            block,
            arith::ori(any_se, is_err, loc),
            prog_ctx.fallback_val,
        );
    }
    Ok(any_se)
}

/// Emits inline `i64` / `i128` fast-path arithmetic + optional `ON SIZE ERROR` guard for [`FastIntArithPlan`].
///
/// # Arguments
///
/// * `plan` - Classified inline `i64` / `i128` arithmetic plan.
/// * `se_handlers` - `(on_size_error, not_on_size_error)` statement slices.
/// * `span` - Statement source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if operand evaluation, destination view lowering, or `SIZE ERROR` handler lowering fails.
pub(super) fn emit_fast_int_arith<'ctx, 'b, 'e: 'b>(
    plan: &FastIntArithPlan<'_>,
    se_handlers: (&[HirStmt], &[HirStmt]),
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let int_bits = match plan.width {
        FastIntWidth::I64 => 64,
        FastIntWidth::I128 => 128,
    };
    let int_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), int_bits).into();
    let (raw_val, div_zero) = keep_ok(
        eval_fast_int(&plan.expr, plan.width, int_ty, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let zero_val = emit_fast_int_const(0, plan.width, int_ty, block, prog_ctx, state, loc);
    let signed_adjusted = if plan.dst_sign == Signedness::Unsigned {
        let is_neg = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Slt, raw_val, zero_val, loc),
            prog_ctx.fallback_val,
        );
        let neg_val = append_val(
            block,
            arith::subi(zero_val, raw_val, loc),
            prog_ctx.fallback_val,
        );
        append_val(
            block,
            arith::select(is_neg, neg_val, raw_val, loc),
            prog_ctx.fallback_val,
        )
    } else {
        raw_val
    };

    let (stored_val, bound_err) = check_fast_int_bounds(
        &FastIntBoundCheckSpec {
            val: signed_adjusted,
            rule: plan.bound_rule,
            width: plan.width,
            int_ty,
        },
        block,
        prog_ctx,
        state,
        loc,
    );

    let dst_view = lower_place_view_ok(plan.dst_place, block, prog_ctx, state);
    emit_fast_int_store_or_guard(
        &FastIntStoreGuardSpec {
            plan,
            eval_res: (stored_val, div_zero, bound_err),
            dst_ptr: dst_view.ptr,
            se_handlers,
            span,
        },
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Emits either an `ON SIZE ERROR` `scf.if` diamond, a division-by-zero `scf.if` guard, or a direct store for `FastIntArithPlan`.
///
/// # Arguments
///
/// * `spec` - Plan, evaluated SSA triple, destination pointer, `SIZE ERROR` slices, and span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Lowered MLIR location.
///
/// # Errors
///
/// Propagates `CoblangError` if `EC-SIZE` notification or `SIZE ERROR` handler lowering fails.
pub(super) fn emit_fast_int_store_or_guard<'ctx, 'b, 'e: 'b>(
    spec: &FastIntStoreGuardSpec<'_, '_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (stored_val, div_zero, bound_err) = spec.eval_res;
    let (on_se, not_se) = spec.se_handlers;
    let store_spec = FastIntTruncStoreSpec {
        stored_val,
        width: spec.plan.width,
        dst_byte_width: spec.plan.dst_byte_width,
        dst_ptr: spec.dst_ptr,
    };
    if !on_se.is_empty() || !not_se.is_empty() {
        let i1_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 1).into();
        let false_i1 = append_val(
            block,
            arith::constant(state.ctx.raw(), IntegerAttribute::new(i1_ty, 0).into(), loc),
            prog_ctx.fallback_val,
        );
        let se_cond = append_val(
            block,
            arith::ori(div_zero, bound_err, loc),
            prog_ctx.fallback_val,
        );
        let then_reg = Region::new();
        let then_blk = then_reg.append_block(Block::new(&[]));
        keep_unit(
            crate::lower_m13::emit_note_ec_size_error(
                (div_zero, false_i1),
                spec.span,
                &then_blk,
                prog_ctx,
                state,
                loc,
            ),
            state,
        );
        lower_stmt_slice_ok(on_se, &then_blk, prog_ctx, state);
        let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

        let else_reg = Region::new();
        let else_blk = else_reg.append_block(Block::new(&[]));
        emit_trunc_and_store_int(&store_spec, &else_blk, prog_ctx, state, loc);
        lower_stmt_slice_ok(not_se, &else_blk, prog_ctx, state);
        let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
        let _ignored = block.append_operation(scf::r#if(se_cond, &[], then_reg, else_reg, loc));
    } else if spec.plan.expr.has_div() {
        let then_reg = Region::new();
        let then_blk = then_reg.append_block(Block::new(&[]));
        let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

        let else_reg = Region::new();
        let else_blk = else_reg.append_block(Block::new(&[]));
        emit_trunc_and_store_int(&store_spec, &else_blk, prog_ctx, state, loc);
        let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
        let _ignored = block.append_operation(scf::r#if(div_zero, &[], then_reg, else_reg, loc));
    } else {
        emit_trunc_and_store_int(&store_spec, block, prog_ctx, state, loc);
    }
    finish_ok((), state)
}

/// Truncates `spec.stored_val` (when narrower than `spec.width`) and stores it into `spec.dst_ptr`.
///
/// # Arguments
///
/// * `spec` - Bounded value, width, destination byte width, and destination pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_trunc_and_store_int<'ctx, 'b, 'e: 'b>(
    spec: &FastIntTruncStoreSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let src_bits: u32 = match spec.width {
        FastIntWidth::I64 => 64,
        FastIntWidth::I128 => 128,
    };
    let dst_bits = u32::from(spec.dst_byte_width) * 8;
    let out_v = if dst_bits == src_bits {
        spec.stored_val
    } else {
        let dst_int_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), dst_bits).into();
        append_val(
            block,
            arith::trunci(spec.stored_val, dst_int_ty, loc),
            prog_ctx.fallback_val,
        )
    };
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        out_v,
        spec.dst_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
}

/// Computes `(wrapped_value, overflow_i1)` for `FastIntBoundRule` at `spec.width` (`i64` or `i128`).
///
/// # Arguments
///
/// * `spec` - Unbounded value, bound rule, and integer width/type.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn check_fast_int_bounds<'ctx, 'b, 'e: 'b>(
    spec: &FastIntBoundCheckSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    match spec.rule {
        FastIntBoundRule::FullBinary { min_val, max_val } => {
            let min_c = emit_fast_int_const(
                min_val,
                spec.width,
                spec.int_ty,
                block,
                prog_ctx,
                state,
                loc,
            );
            let max_c = emit_fast_int_const(
                max_val,
                spec.width,
                spec.int_ty,
                block,
                prog_ctx,
                state,
                loc,
            );
            let lt = append_val(
                block,
                arith::cmpi(state.ctx.raw(), CmpiPredicate::Slt, spec.val, min_c, loc),
                prog_ctx.fallback_val,
            );
            let gt = append_val(
                block,
                arith::cmpi(state.ctx.raw(), CmpiPredicate::Sgt, spec.val, max_c, loc),
                prog_ctx.fallback_val,
            );
            (
                spec.val,
                append_val(block, arith::ori(lt, gt, loc), prog_ctx.fallback_val),
            )
        }
        FastIntBoundRule::PicModulo { modulus } => {
            let mod_c = emit_fast_int_const(
                modulus,
                spec.width,
                spec.int_ty,
                block,
                prog_ctx,
                state,
                loc,
            );
            let neg_mod_c = emit_fast_int_const(
                -modulus,
                spec.width,
                spec.int_ty,
                block,
                prog_ctx,
                state,
                loc,
            );
            let ge_hi = append_val(
                block,
                arith::cmpi(state.ctx.raw(), CmpiPredicate::Sge, spec.val, mod_c, loc),
                prog_ctx.fallback_val,
            );
            let le_lo = append_val(
                block,
                arith::cmpi(
                    state.ctx.raw(),
                    CmpiPredicate::Sle,
                    spec.val,
                    neg_mod_c,
                    loc,
                ),
                prog_ctx.fallback_val,
            );
            let ov = append_val(block, arith::ori(ge_hi, le_lo, loc), prog_ctx.fallback_val);
            let wrapped = append_val(
                block,
                arith::remsi(spec.val, mod_c, loc),
                prog_ctx.fallback_val,
            );
            (wrapped, ov)
        }
    }
}

/// Loads a native-endian binary integer place and extends it to `spec.int_ty`.
///
/// # Arguments
///
/// * `spec` - Source binary place, byte width, signedness, and target SSA width/type.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn eval_fast_int_load_binary<'ctx, 'b, 'e: 'b>(
    spec: &FastIntBinaryLoadSpec<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let pv = lower_place_view_ok(spec.place, block, prog_ctx, state);
    let bits = u32::from(spec.byte_width) * 8;
    let mem_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), bits).into();
    let loaded = append_val(
        block,
        llvm::load(
            state.ctx.raw(),
            pv.ptr,
            mem_ty,
            loc,
            llvm::LoadStoreOptions::new(),
        ),
        prog_ctx.fallback_val,
    );
    if spec.width == FastIntWidth::I64 && spec.byte_width == 8 {
        return loaded;
    }
    let ext = match spec.sign {
        Signedness::Signed => arith::extsi(loaded, spec.int_ty, loc),
        Signedness::Unsigned => arith::extui(loaded, spec.int_ty, loc),
    };
    append_val(block, ext, prog_ctx.fallback_val)
}

/// Evaluates a `FastIntExpr` into `(value, div_by_zero_i1)` at `width` (`i64` or `i128`).
///
/// # Arguments
///
/// * `expr` - Classified inline integer expression node.
/// * `width` - SSA evaluation width (`I64` or `I128`).
/// * `int_ty` - Corresponding MLIR integer type (`i64` or `i128`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if operand place or `EC-ARGUMENT-FUNCTION` hook lowering fails.
pub(super) fn eval_fast_int<'ctx, 'b, 'e: 'b>(
    expr: &FastIntExpr<'_>,
    width: FastIntWidth,
    int_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let i1_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 1).into();
    let false_i1 = append_val(
        block,
        arith::constant(state.ctx.raw(), IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    match expr {
        FastIntExpr::Const(n) => Ok((
            emit_fast_int_const(*n, width, int_ty, block, prog_ctx, state, loc),
            false_i1,
        )),
        FastIntExpr::LoadBinary {
            place,
            byte_width,
            sign,
        } => Ok((
            eval_fast_int_load_binary(
                &FastIntBinaryLoadSpec {
                    place,
                    byte_width: *byte_width,
                    sign: *sign,
                    width,
                    int_ty,
                },
                block,
                prog_ctx,
                state,
                loc,
            ),
            false_i1,
        )),
        FastIntExpr::Neg(inner) => {
            let (v, dz) = eval_fast_int_ok(inner, width, int_ty, block, prog_ctx, state, loc);
            let z = emit_fast_int_const(0, width, int_ty, block, prog_ctx, state, loc);
            finish_ok(
                (
                    append_val(block, arith::subi(z, v, loc), prog_ctx.fallback_val),
                    dz,
                ),
                state,
            )
        }
        FastIntExpr::Binary { op, lhs, rhs } => {
            let (lv, l_dz) = eval_fast_int_ok(lhs, width, int_ty, block, prog_ctx, state, loc);
            let (rv, r_dz) = eval_fast_int_ok(rhs, width, int_ty, block, prog_ctx, state, loc);
            let dz = append_val(block, arith::ori(l_dz, r_dz, loc), prog_ctx.fallback_val);
            finish_ok(
                emit_fast_int_binop(
                    &FastIntBinOpSpec {
                        op: *op,
                        operands: (lv, rv),
                        dz,
                        width,
                        int_ty,
                    },
                    block,
                    prog_ctx,
                    state,
                    loc,
                ),
                state,
            )
        }
        FastIntExpr::IntModRem {
            semantics,
            dividend,
            divisor,
            location_sym,
            span,
        } => {
            let (lv, l_dz) = eval_fast_int_ok(dividend, width, int_ty, block, prog_ctx, state, loc);
            let (rv, r_dz) = eval_fast_int_ok(divisor, width, int_ty, block, prog_ctx, state, loc);
            let dz = append_val(block, arith::ori(l_dz, r_dz, loc), prog_ctx.fallback_val);
            let ec_opt = prog_ctx.has_ec_tracking.then_some((*location_sym, *span));
            let m_loc = state.loc_or_unknown(*span);
            let rem_val = keep_ok(
                emit_fast_int_mod_rem(
                    &FastIntModRemSpec {
                        operands: (lv, rv),
                        semantics: *semantics,
                        ec_opt,
                        width,
                        int_ty,
                    },
                    block,
                    prog_ctx,
                    state,
                    m_loc,
                ),
                prog_ctx.fallback_val,
                state,
            );
            finish_ok((rem_val, dz), state)
        }
    }
}

/// Evaluates [`eval_fast_int`] while recording any [`coblang_common::CoblangError`] into `state.deferred_error`.
///
/// # Arguments
///
/// * `expr` - Classified inline integer expression node.
/// * `width` - SSA evaluation width (`I64` or `I128`).
/// * `int_ty` - Corresponding MLIR integer type (`i64` or `i128`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn eval_fast_int_ok<'ctx, 'b, 'e: 'b>(
    expr: &FastIntExpr<'_>,
    width: FastIntWidth,
    int_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let res = eval_fast_int(expr, width, int_ty, block, prog_ctx, state, loc);
    keep_ok(res, (prog_ctx.fallback_val, prog_ctx.fallback_val), state)
}

/// Emits a binary `FastIntBinOp` (`Add`, `Sub`, `Mul`, or zero-guarded `Div`) at `spec.width`.
///
/// # Arguments
///
/// * `spec` - Operator, operand SSA pair, divide-by-zero flag, and integer width/type.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_fast_int_binop<'ctx, 'b, 'e: 'b>(
    spec: &FastIntBinOpSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (lv, rv) = spec.operands;
    match spec.op {
        FastIntBinOp::Add => (
            append_val(block, arith::addi(lv, rv, loc), prog_ctx.fallback_val),
            spec.dz,
        ),
        FastIntBinOp::Sub => (
            append_val(block, arith::subi(lv, rv, loc), prog_ctx.fallback_val),
            spec.dz,
        ),
        FastIntBinOp::Mul => (
            append_val(block, arith::muli(lv, rv, loc), prog_ctx.fallback_val),
            spec.dz,
        ),
        FastIntBinOp::Div => {
            let z = emit_fast_int_const(0, spec.width, spec.int_ty, block, prog_ctx, state, loc);
            let one = emit_fast_int_const(1, spec.width, spec.int_ty, block, prog_ctx, state, loc);
            let is_zero = append_val(
                block,
                arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, rv, z, loc),
                prog_ctx.fallback_val,
            );
            let safe_den = append_val(
                block,
                arith::select(is_zero, one, rv, loc),
                prog_ctx.fallback_val,
            );
            let q = append_val(
                block,
                arith::divsi(lv, safe_den, loc),
                prog_ctx.fallback_val,
            );
            let all_dz = append_val(
                block,
                arith::ori(spec.dz, is_zero, loc),
                prog_ctx.fallback_val,
            );
            (q, all_dz)
        }
    }
}

/// Emits inline `FUNCTION MOD(lv, rv)` (`FlooredIsoMod`) or `FUNCTION REM(lv, rv)` (`TruncatedIsoRem`),
///
/// guarding `rv == 0` (yielding `0`, plus `EC-ARGUMENT-FUNCTION` when `spec.ec_opt` is `Some`) and `rv == -1` (avoiding `INT_MIN % -1` UB).
///
/// # Arguments
///
/// * `spec` - Dividend/divisor SSA pair, modulo sign rule, optional EC metadata, and width/type.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if emitting the `EC-ARGUMENT-FUNCTION` notification fails.
pub(crate) fn emit_fast_int_mod_rem<'ctx, 'b, 'e: 'b>(
    spec: &FastIntModRemSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let (lv, rv) = spec.operands;
    let zero = emit_fast_int_const(0, spec.width, spec.int_ty, block, prog_ctx, state, loc);
    let one = emit_fast_int_const(1, spec.width, spec.int_ty, block, prog_ctx, state, loc);
    let neg_one = emit_fast_int_const(-1, spec.width, spec.int_ty, block, prog_ctx, state, loc);
    let is_zero = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, rv, zero, loc),
        prog_ctx.fallback_val,
    );
    if let Some((loc_sym, span)) = spec.ec_opt {
        let then_reg = Region::new();
        let then_blk = then_reg.append_block(Block::new(&[]));
        keep_unit(
            crate::lower_m13::emit_note_ec_argument_function(
                loc_sym, span, &then_blk, prog_ctx, state, loc,
            ),
            state,
        );
        let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));
        let else_reg = Region::new();
        let else_blk = else_reg.append_block(Block::new(&[]));
        let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
        let _ignored = block.append_operation(scf::r#if(is_zero, &[], then_reg, else_reg, loc));
    }
    let is_neg_one = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, rv, neg_one, loc),
        prog_ctx.fallback_val,
    );
    let trivial_den = append_val(
        block,
        arith::ori(is_zero, is_neg_one, loc),
        prog_ctx.fallback_val,
    );
    let safe_den = append_val(
        block,
        arith::select(trivial_den, one, rv, loc),
        prog_ctx.fallback_val,
    );
    let r = append_val(
        block,
        arith::remsi(lv, safe_den, loc),
        prog_ctx.fallback_val,
    );
    match spec.semantics {
        ModuloSemantics::TruncatedIsoRem => Ok(r),
        ModuloSemantics::FlooredIsoMod => {
            let non_zero = append_val(
                block,
                arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, r, zero, loc),
                prog_ctx.fallback_val,
            );
            let xor_rb = append_val(block, arith::xori(r, rv, loc), prog_ctx.fallback_val);
            let opp_sign = append_val(
                block,
                arith::cmpi(state.ctx.raw(), CmpiPredicate::Slt, xor_rb, zero, loc),
                prog_ctx.fallback_val,
            );
            let needs_adj = append_val(
                block,
                arith::andi(non_zero, opp_sign, loc),
                prog_ctx.fallback_val,
            );
            let adj_r = append_val(block, arith::addi(r, rv, loc), prog_ctx.fallback_val);
            finish_ok(
                append_val(
                    block,
                    arith::select(needs_adj, adj_r, r, loc),
                    prog_ctx.fallback_val,
                ),
                state,
            )
        }
    }
}

/// Emits an `i64` or `i128` constant matching `width`.
///
/// # Arguments
///
/// * `val` - Constant value in `i128`.
/// * `width` - Target [`FastIntWidth`].
/// * `int_ty` - MLIR integer type matching `width`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_fast_int_const<'ctx, 'b, 'e: 'b>(
    val: i128,
    width: FastIntWidth,
    int_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    match width {
        FastIntWidth::I64 => emit_i64(i64::try_from(val).unwrap_or(0), block, prog_ctx, state, loc),
        FastIntWidth::I128 => emit_i128_const(val, int_ty, block, prog_ctx, state, loc),
    }
}
