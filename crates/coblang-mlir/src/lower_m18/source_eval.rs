//! Cohesive `source_eval` submodule for `lower_m18`.

use super::{FormattedDestBuf, GroupWalkMode, GroupWalkSpec, StepperCaller, SubtreeOccursEnv};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_decimal_expr, emit_i32, emit_i64,
    emit_rt_call, emit_spec_slice, eval_expr_as_i64_ok, finish_ok, keep_ok, keep_unit,
    lower_condition, lower_move_source_args_ok, lower_place_view_ok,
};
use crate::ops::{CobolLoopOp, CobolYieldOp, RtDispatchTarget, llvm_ptr_type};
use crate::storage_init::make_runtime_field_spec;
use coblang_common::{DataItemId, Result, SourceSpan};
use coblang_hir::{
    DataCategory, ExceptionCheckMask, HirPlace, HirReportGroupRole, HirReportLineSpec,
    HirReportOccursSpec, HirReportPlan, HirReportPresentKind, HirType,
};
use coblang_rt_core::field_ops::RuntimeMoveSourceKind;
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::{IntegerAttribute, TypeAttribute};
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

/// Populates `dest` from a `HirPlace` report item source.
///
/// # Arguments
///
/// * `pl` - Source [`HirPlace`].
/// * `dest` - Allocated [`FormattedDestBuf`] stack buffer and spec slice.
/// * `env` - Enclosing [`SubtreeOccursEnv`].
/// * `block` - Target MLIR insertion block.
/// * `lower_ctx` - Tuple `(prog_ctx, state, loc)` lowering context.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_place_view_with_report_offset`, `emit_spec_slice` or a downstream fallible operation fails.
pub(super) fn populate_place_report_buf<'ctx, 'b, 'e: 'b>(
    pl: &HirPlace,
    dest: &FormattedDestBuf<'ctx, 'b>,
    env: SubtreeOccursEnv<'ctx, 'b>,
    block: &'b Block<'ctx>,
    lower_ctx: (
        &ProgramLowerCtx<'_, 'ctx, 'e>,
        &mut ModuleLowerState<'_, 'ctx>,
        Location<'ctx>,
    ),
) -> Result<()> {
    let (prog_ctx, state, loc) = lower_ctx;
    let (fld_ptr, fld_len, fld_spec) = keep_ok(
        lower_place_view_with_report_offset(pl, env, block, prog_ctx, state, loc),
        (
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            make_runtime_field_spec(HirType::Index, prog_ctx.prog.formatting),
        ),
        state,
    );
    let (src_spec_ptr, src_spec_len) = emit_spec_slice(&fld_spec, block, prog_ctx, state, loc);
    let k = emit_i32(
        RuntimeMoveSourceKind::Field.to_abi_code(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::MoveDesc,
        &[
            k,
            fld_ptr,
            fld_len,
            src_spec_ptr,
            src_spec_len,
            dest.dst_ptr,
            dest.dst_len_v,
            dest.spec_ptr,
            dest.spec_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Populates `dest` from an arbitrary `HirExpr` report `SOURCE` expression.
///
/// # Arguments
///
/// * `expr` - Source [`coblang_hir::HirExpr`].
/// * `dest` - Allocated [`FormattedDestBuf`] stack buffer and spec slice.
/// * `block` - Target MLIR insertion block.
/// * `lower_ctx` - Tuple `(prog_ctx, state, loc)` lowering context.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call`, `emit_decimal_expr` or a downstream fallible operation fails.
pub(super) fn populate_expr_report_buf<'ctx, 'b, 'e: 'b>(
    expr: &coblang_hir::HirExpr,
    dest: &FormattedDestBuf<'ctx, 'b>,
    block: &'b Block<'ctx>,
    lower_ctx: (
        &ProgramLowerCtx<'_, 'ctx, 'e>,
        &mut ModuleLowerState<'_, 'ctx>,
        Location<'ctx>,
    ),
) -> Result<()> {
    let (prog_ctx, state, loc) = lower_ctx;
    if matches!(
        dest.dst_ty.category(),
        DataCategory::Numeric | DataCategory::NumericEdited
    ) {
        let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
        keep_unit(emit_decimal_expr(expr, block, prog_ctx, state), state);
        let z0 = emit_i32(0, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::DecStore,
            &[
                dest.dst_ptr,
                dest.dst_len_v,
                dest.spec_ptr,
                dest.spec_len,
                z0,
                z0,
                z0,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
    } else {
        let (k, expr_ptr, expr_len, src_spec_ptr, src_spec_len) =
            lower_move_source_args_ok(expr, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::MoveDesc,
            &[
                k,
                expr_ptr,
                expr_len,
                src_spec_ptr,
                src_spec_len,
                dest.dst_ptr,
                dest.dst_len_v,
                dest.spec_ptr,
                dest.spec_len,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Lowers `pl` and adds `env.byte_offset_i64` when `pl.item` belongs to the enclosing `01` report group.
///
/// # Arguments
///
/// * `pl` - Target [`HirPlace`].
/// * `env` - Enclosing [`SubtreeOccursEnv`].
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>, coblang_rt_core::desc_codec::RuntimeFieldSpec, ))` when validation, decoding, or execution fails.
pub(super) fn lower_place_view_with_report_offset<'ctx, 'b, 'e: 'b>(
    pl: &HirPlace,
    env: SubtreeOccursEnv<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    coblang_rt_core::desc_codec::RuntimeFieldSpec,
)> {
    let v = lower_place_view_ok(pl, block, prog_ctx, state);
    if is_inside_report_root(pl.item, env.report_root_id, &prog_ctx.prog.data_items) {
        let ptr_ty = llvm_ptr_type(state.ctx);
        let i8_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 8).into();
        let adj_ptr = append_val(
            block,
            llvm::get_element_ptr_dynamic(
                state.ctx.raw(),
                v.ptr,
                &[env.byte_offset_i64],
                i8_ty,
                ptr_ty,
                loc,
            ),
            v.ptr,
        );
        Ok((adj_ptr, v.len_i64, v.spec))
    } else {
        finish_ok((v.ptr, v.len_i64, v.spec), state)
    }
}

/// Checks whether `item_id` is `root_id` or a descendant of `root_id` in `data_items`.
///
/// # Arguments
///
/// * `item_id` - Candidate [`DataItemId`].
/// * `root_id` - Enclosing `01` report group root ID (`u32::MAX` if none).
/// * `data_items` - Program data item table.
pub(super) fn is_inside_report_root(
    item_id: DataItemId,
    root_id: u32,
    data_items: &[coblang_hir::HirDataItem],
) -> bool {
    if root_id == u32::MAX {
        return false;
    }
    let mut cur = Some(item_id);
    while let Some(id) = cur {
        if id.as_u32() == root_id {
            return true;
        }
        cur = data_items
            .get(id.as_u32() as usize)
            .and_then(|it| it.parent);
    }
    false
}

/// Starts a new print line (`ReportCollectLineSpec` in Pass A, `ReportBeginRenderLine` + `LINE-COUNTER` sync in Pass B).
///
/// # Arguments
///
/// * `walk` - Shared `GroupWalkSpec` carrying the report plan, pass mode, and span.
/// * `ls` - Line positioning specification.
/// * `has_open_line_slot` - Stack slot tracking whether a print line is currently open.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `store_i32_to_data_item` or a downstream fallible operation fails.
pub(super) fn emit_start_new_line<'ctx, 'b, 'e: 'b>(
    walk: &GroupWalkSpec<'_>,
    ls: HirReportLineSpec,
    has_open_line_slot: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(walk.span);
    let rid_v = emit_i32(
        i32::try_from(walk.plan.report_id.as_u32()).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let one = emit_i32(1, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        one,
        has_open_line_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));

    match walk.mode {
        GroupWalkMode::CollectLineSpecs => {
            let (kind, val) = match ls {
                HirReportLineSpec::Absolute(n) => (1_i32, i32::try_from(n).unwrap_or(1)),
                HirReportLineSpec::Relative(d) => (2, i32::try_from(d).unwrap_or(1)),
                HirReportLineSpec::OnNextPage(n) => (3, i32::try_from(n).unwrap_or(1)),
            };
            let k_v = emit_i32(kind, block, prog_ctx, state, loc);
            let v_v = emit_i32(val, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::ReportCollectLineSpec,
                &[rid_v, k_v, v_v],
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        GroupWalkMode::RenderItems => {
            let target_lc = emit_rt_call(
                RtDispatchTarget::ReportBeginRenderLine,
                &[rid_v],
                block,
                prog_ctx,
                state,
                loc,
            );
            keep_unit(
                store_i32_to_data_item(
                    walk.plan.line_counter_item,
                    target_lc,
                    walk.span,
                    block,
                    prog_ctx,
                    state,
                ),
                state,
            );
        }
    }
    finish_ok((), state)
}

/// Wraps `body_fn` inside a `PRESENT WHEN` / `AFTER NEW` `scf.if` when `gate != Always`.
///
/// # Arguments
///
/// * `plan` - Target [`HirReportPlan`].
/// * `gate` - Presence condition gate.
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `body_fn` - Callback emitting gated operations inside the `then` block.
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `body_fn` or a downstream fallible operation fails.
pub(super) fn emit_with_present_gate<'ctx, 'b, 'e: 'b, F>(
    plan: &HirReportPlan,
    gate: &HirReportPresentKind,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    body_fn: F,
) -> Result<()>
where
    F: for<'sb> FnOnce(
        &'sb Block<'ctx>,
        &ProgramLowerCtx<'_, 'ctx, 'e>,
        &mut ModuleLowerState<'_, 'ctx>,
    ) -> Result<()>,
{
    if matches!(gate, HirReportPresentKind::Always) {
        return body_fn(block, prog_ctx, state);
    }
    let loc = state.loc_or_unknown(span);
    let cond_i1 = keep_ok(
        eval_present_when(plan.report_id.as_u32(), gate, span, block, prog_ctx, state),
        prog_ctx.fallback_val,
        state,
    );
    let then_reg = Region::new();
    let else_reg = Region::new();
    let tb = then_reg.append_block(Block::new(&[]));
    keep_unit(body_fn(&tb, prog_ctx, state), state);
    let _ignored = tb.append_operation(scf::r#yield(&[], loc));
    let eb = else_reg.append_block(Block::new(&[]));
    let _ignored = eb.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(cond_i1, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}

/// Computes the per-iteration [`SubtreeOccursEnv`] and updates any `VARYING` variable for iteration `body_i`.
///
/// # Arguments
///
/// * `occ` - Active [`HirReportOccursSpec`].
/// * `env` - Outer [`SubtreeOccursEnv`].
/// * `body_i` - Zero-based loop iteration SSA `i64`.
/// * `span` - Statement source span.
/// * `bb` - Loop body MLIR block.
/// * `lower_ctx` - Tuple `(prog_ctx, state, loc)` lowering context.
///
/// # Errors
///
/// Returns `CoblangError` if `store_i32_to_data_item` or a downstream fallible operation fails.
pub(super) fn compute_occurs_sub_env<'ctx, 'b, 'e: 'b>(
    occ: &HirReportOccursSpec,
    env: SubtreeOccursEnv<'ctx, 'b>,
    body_i: Value<'ctx, 'b>,
    span: SourceSpan,
    bb: &'b Block<'ctx>,
    lower_ctx: (
        &ProgramLowerCtx<'_, 'ctx, 'e>,
        &mut ModuleLowerState<'_, 'ctx>,
        Location<'ctx>,
    ),
) -> Result<SubtreeOccursEnv<'ctx, 'b>> {
    let (prog_ctx, state, loc) = lower_ctx;
    let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
    if let Some((var_pl, from_v, by_v)) = &occ.varying_place {
        let from_c = emit_i64(*from_v, bb, prog_ctx, state, loc);
        let by_c = emit_i64(*by_v, bb, prog_ctx, state, loc);
        let prod = append_val(bb, arith::muli(body_i, by_c, loc), body_i);
        let var_val = append_val(bb, arith::addi(from_c, prod, loc), from_c);
        let var_i32 = append_val(bb, arith::trunci(var_val, i32_ty, loc), var_val);
        keep_unit(
            store_i32_to_data_item(var_pl.item, var_i32, span, bb, prog_ctx, state),
            state,
        );
    }

    let stride_c = emit_i64(i64::from(occ.occurs_byte_stride), bb, prog_ctx, state, loc);
    let off_delta = append_val(bb, arith::muli(body_i, stride_c, loc), body_i);
    let next_byte_off = append_val(
        bb,
        arith::addi(env.byte_offset_i64, off_delta, loc),
        env.byte_offset_i64,
    );

    let step_c = emit_i64(
        i64::from(occ.step_cols.unwrap_or(0)),
        bb,
        prog_ctx,
        state,
        loc,
    );
    let col_delta_64 = append_val(bb, arith::muli(body_i, step_c, loc), body_i);
    let col_delta_32 = append_val(bb, arith::trunci(col_delta_64, i32_ty, loc), col_delta_64);
    let next_col_step = append_val(
        bb,
        arith::addi(env.col_step_i32, col_delta_32, loc),
        env.col_step_i32,
    );

    let zero_bb = emit_i64(0, bb, prog_ctx, state, loc);
    let after_first = append_val(
        bb,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Sgt, body_i, zero_bb, loc),
        body_i,
    );
    finish_ok(
        SubtreeOccursEnv {
            byte_offset_i64: next_byte_off,
            col_step_i32: next_col_step,
            active_step_cols: occ.step_cols.unwrap_or(env.active_step_cols),
            in_occurs_after_first: after_first,
            report_root_id: env.report_root_id,
            caller: env.caller,
            group_role: env.group_role,
        },
        state,
    )
}

/// Wraps `body_fn` inside a dynamic `CobolLoopOp` when `occurs.is_some()`, updating `VARYING`, `STEP`, and `occurs_byte_stride`.
///
/// # Arguments
///
/// * `occurs` - Optional [`HirReportOccursSpec`].
/// * `env` - Outer [`SubtreeOccursEnv`].
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `body_fn` - Callback emitting loop body operations with updated [`SubtreeOccursEnv`].
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `eval_expr_as_i64` or a downstream fallible operation fails.
pub(super) fn emit_with_optional_occurs<'ctx, 'b, 'e: 'b, F>(
    occurs: Option<&HirReportOccursSpec>,
    env: SubtreeOccursEnv<'ctx, 'b>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    body_fn: F,
) -> Result<()>
where
    F: for<'sb> FnOnce(
        &'sb Block<'ctx>,
        SubtreeOccursEnv<'ctx, 'sb>,
        &ProgramLowerCtx<'_, 'ctx, 'e>,
        &mut ModuleLowerState<'_, 'ctx>,
    ) -> Result<()>,
{
    let Some(occ) = occurs else {
        return body_fn(block, env, prog_ctx, state);
    };
    let loc = state.loc_or_unknown(span);
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 64).into();
    let one_i64 = emit_i64(1, block, prog_ctx, state, loc);
    let idx_slot = alloc_stack_slot(block, state.ctx.raw(), ptr_ty, i64_ty, one_i64, loc);
    let zero_i64 = emit_i64(0, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        zero_i64,
        idx_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));

    let max_v = emit_i64(i64::from(occ.max_count), block, prog_ctx, state, loc);
    let active_limit = occ.depending_on.as_ref().map_or(max_v, |odo_e| {
        let dyn_v = eval_expr_as_i64_ok(odo_e, block, prog_ctx, state);
        let clamped_lo = append_val(block, arith::maxsi(dyn_v, zero_i64, loc), dyn_v);
        append_val(block, arith::minsi(clamped_lo, max_v, loc), clamped_lo)
    });

    let cond_region = Region::new();
    let cb = cond_region.append_block(Block::new(&[]));
    let cur_i = load_i64_slot(&cb, state.ctx.raw(), idx_slot, i64_ty, loc);
    let is_done = append_val(
        &cb,
        arith::cmpi(
            state.ctx.raw(),
            CmpiPredicate::Sge,
            cur_i,
            active_limit,
            loc,
        ),
        cur_i,
    );
    let _ignored = cb.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp {
            value: Some(is_done),
        }
        .build(state.ctx, loc),
        loc,
    ));

    let body_region = Region::new();
    let bb = body_region.append_block(Block::new(&[]));
    let body_i = load_i64_slot(&bb, state.ctx.raw(), idx_slot, i64_ty, loc);
    let sub_env = keep_ok(
        compute_occurs_sub_env(occ, env, body_i, span, &bb, (prog_ctx, state, loc)),
        SubtreeOccursEnv {
            byte_offset_i64: prog_ctx.fallback_val,
            col_step_i32: prog_ctx.fallback_val,
            active_step_cols: 0,
            in_occurs_after_first: prog_ctx.fallback_val,
            report_root_id: u32::MAX,
            caller: StepperCaller::Generate,
            group_role: HirReportGroupRole::Detail,
        },
        state,
    );
    keep_unit(body_fn(&bb, sub_env, prog_ctx, state), state);
    let _ignored = bb.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp { value: None }.build(state.ctx, loc),
        loc,
    ));

    let step_region = Region::new();
    let sb = step_region.append_block(Block::new(&[]));
    let prev_i = load_i64_slot(&sb, state.ctx.raw(), idx_slot, i64_ty, loc);
    let step_one = emit_i64(1, &sb, prog_ctx, state, loc);
    let next_i = append_val(&sb, arith::addi(prev_i, step_one, loc), prev_i);
    let _ignored = sb.append_operation(llvm::store(
        state.ctx.raw(),
        next_i,
        idx_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let _ignored = sb.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp { value: None }.build(state.ctx, loc),
        loc,
    ));

    let loop_op = crate::ops::unwrap_built_op(
        CobolLoopOp {
            loop_kind: "user_perform",
            test_pos: "before",
            cond_region,
            body_region,
            step_region,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = block.append_operation(loop_op);
    finish_ok((), state)
}

/// Evaluates [`HirReportPresentKind`] to an `i1` SSA value.
///
/// # Arguments
///
/// * `report_id` - Numeric report identifier.
/// * `present` - Presence predicate to evaluate.
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `emit_after_new_check_i1` or a downstream fallible operation fails.
pub(super) fn eval_present_when<'ctx, 'b, 'e: 'b>(
    report_id: u32,
    present: &HirReportPresentKind,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let loc = state.loc_or_unknown(span);
    let i1_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 1).into();
    match present {
        HirReportPresentKind::Always => {
            let t = arith::constant(state.ctx.raw(), IntegerAttribute::new(i1_ty, 1).into(), loc);
            Ok(append_val(
                block,
                t,
                emit_i32(1, block, prog_ctx, state, loc),
            ))
        }
        HirReportPresentKind::Condition(cond) => {
            lower_condition(cond, span, block, prog_ctx, state)
        }
        HirReportPresentKind::AfterNewControl { control_idx } => {
            emit_after_new_check_i1(report_id, *control_idx, block, prog_ctx, state, loc)
        }
        HirReportPresentKind::AnyAfterNew(list) => {
            let mut acc = append_val(
                block,
                arith::constant(state.ctx.raw(), IntegerAttribute::new(i1_ty, 0).into(), loc),
                emit_i32(0, block, prog_ctx, state, loc),
            );
            for &ci in list {
                let term = keep_ok(
                    emit_after_new_check_i1(report_id, ci, block, prog_ctx, state, loc),
                    prog_ctx.fallback_val,
                    state,
                );
                acc = append_val(block, arith::ori(acc, term, loc), acc);
            }
            Ok(acc)
        }
        HirReportPresentKind::Not(inner) => {
            let base = keep_ok(
                eval_present_when(report_id, inner, span, block, prog_ctx, state),
                prog_ctx.fallback_val,
                state,
            );
            let one = append_val(
                block,
                arith::constant(state.ctx.raw(), IntegerAttribute::new(i1_ty, 1).into(), loc),
                base,
            );
            finish_ok(append_val(block, arith::xori(base, one, loc), base), state)
        }
    }
}

/// Calls `ReportCheckAfterNew(report_id, ctrl_idx)` and compares `!= 0` to `i1`.
///
/// # Arguments
///
/// * `report_id` - Numeric report identifier.
/// * `ctrl_idx` - Zero-based control break level index.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call` or a downstream fallible operation fails.
pub(super) fn emit_after_new_check_i1<'ctx, 'b, 'e: 'b>(
    report_id: u32,
    ctrl_idx: u16,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let rid_v = emit_i32(
        i32::try_from(report_id).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let ci_v = emit_i32(i32::from(ctrl_idx), block, prog_ctx, state, loc);
    let res = emit_rt_call(
        RtDispatchTarget::ReportCheckAfterNew,
        &[rid_v, ci_v],
        block,
        prog_ctx,
        state,
        loc,
    );
    let z0 = emit_i32(0, block, prog_ctx, state, loc);
    finish_ok(
        append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, res, z0, loc),
            z0,
        ),
        state,
    )
}

/// Emits `scf.if (code_v == expected)` executing `body_fn` inside the `then` region.
///
/// # Arguments
///
/// * `block` - Target MLIR insertion block.
/// * `code_v` - Runtime discriminant SSA `i32`.
/// * `expected` - Constant integer value to match.
/// * `state` - Module lowering state.
/// * `prog_ctx` - Active program lowering context.
/// * `loc` - MLIR source location.
/// * `body_fn` - Callback emitting operations inside the `then` region.
///
/// # Errors
///
/// Returns `CoblangError` if `body_fn` or a downstream fallible operation fails.
pub(super) fn emit_action_branch<'ctx, 'b, 'e: 'b, F>(
    block: &'b Block<'ctx>,
    code_v: Value<'ctx, 'b>,
    expected: i32,
    state: &mut ModuleLowerState<'_, 'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    loc: Location<'ctx>,
    body_fn: F,
) -> Result<()>
where
    F: for<'sb> FnOnce(
        &'sb Block<'ctx>,
        &ProgramLowerCtx<'_, 'ctx, 'e>,
        &mut ModuleLowerState<'_, 'ctx>,
    ) -> Result<()>,
{
    let exp_v = emit_i32(expected, block, prog_ctx, state, loc);
    let cmp = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, code_v, exp_v, loc),
        exp_v,
    );
    let then_reg = Region::new();
    let else_reg = Region::new();
    let tb = then_reg.append_block(Block::new(&[]));
    keep_unit(body_fn(&tb, prog_ctx, state), state);
    let _ignored = tb.append_operation(scf::r#yield(&[], loc));
    let eb = else_reg.append_block(Block::new(&[]));
    let _ignored = eb.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(cmp, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}

/// Allocates an `llvm.alloca` slot of `count` elements of `elem_ty`.
///
/// # Arguments
///
/// * `block` - Target MLIR insertion block.
/// * `ctx` - Raw Melior context.
/// * `ptr_ty` - Opaque `!llvm.ptr` type.
/// * `elem_ty` - Element MLIR type.
/// * `count` - Element count SSA `i64`.
/// * `loc` - MLIR source location.
pub(super) fn alloc_stack_slot<'ctx, 'b>(
    block: &'b Block<'ctx>,
    ctx: &'ctx melior::Context,
    ptr_ty: Type<'ctx>,
    elem_ty: Type<'ctx>,
    count: Value<'ctx, 'b>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let op = llvm::alloca(
        ctx,
        count,
        ptr_ty,
        loc,
        llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(elem_ty))),
    );
    append_val(block, op, count)
}

/// Loads an `i32` from stack slot `ptr`.
///
/// # Arguments
///
/// * `block` - Target MLIR insertion block.
/// * `ctx` - Raw Melior context.
/// * `ptr` - Pointer SSA value.
/// * `i32_ty` - `i32` MLIR type.
/// * `loc` - MLIR source location.
pub(super) fn load_i32_slot<'ctx, 'b>(
    block: &'b Block<'ctx>,
    ctx: &'ctx melior::Context,
    ptr: Value<'ctx, 'b>,
    i32_ty: Type<'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let op = llvm::load(ctx, ptr, i32_ty, loc, llvm::LoadStoreOptions::new());
    append_val(block, op, ptr)
}

/// Loads an `i64` from stack slot `ptr`.
///
/// # Arguments
///
/// * `block` - Target MLIR insertion block.
/// * `ctx` - Raw Melior context.
/// * `ptr` - Pointer SSA value.
/// * `i64_ty` - `i64` MLIR type.
/// * `loc` - MLIR source location.
pub(super) fn load_i64_slot<'ctx, 'b>(
    block: &'b Block<'ctx>,
    ctx: &'ctx melior::Context,
    ptr: Value<'ctx, 'b>,
    i64_ty: Type<'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let op = llvm::load(ctx, ptr, i64_ty, loc, llvm::LoadStoreOptions::new());
    append_val(block, op, ptr)
}

/// Stores a native `i32` SSA value into a 4-byte `BinaryInt` `DataItemId`.
///
/// # Arguments
///
/// * `item_id` - Target [`DataItemId`].
/// * `val_i32` - Value to store.
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `lower_place_view` or a downstream fallible operation fails.
pub(super) fn store_i32_to_data_item<'ctx, 'b, 'e: 'b>(
    item_id: DataItemId,
    val_i32: Value<'ctx, 'b>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let Some(item) = prog_ctx.prog.data_items.get(item_id.as_u32() as usize) else {
        return Ok(());
    };
    let loc = state.loc_or_unknown(span);
    let pl = HirPlace {
        item: item_id,
        static_offset: item.byte_offset,
        effective_ty: item.ty.clone(),
        subscripts: Vec::new(),
        refmod: None,
        check_mask: ExceptionCheckMask::NONE,
        span,
    };
    let v = lower_place_view_ok(&pl, block, prog_ctx, state);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        val_i32,
        v.ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    finish_ok((), state)
}

/// Loads a native `i32` SSA value from a 4-byte `BinaryInt` `DataItemId`.
///
/// # Arguments
///
/// * `item_id` - Source [`DataItemId`].
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `lower_place_view` or a downstream fallible operation fails.
pub(super) fn load_i32_from_data_item<'ctx, 'b, 'e: 'b>(
    item_id: DataItemId,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let loc = state.loc_or_unknown(span);
    let Some(item) = prog_ctx.prog.data_items.get(item_id.as_u32() as usize) else {
        return Ok(emit_i32(0, block, prog_ctx, state, loc));
    };
    let pl = HirPlace {
        item: item_id,
        static_offset: item.byte_offset,
        effective_ty: item.ty.clone(),
        subscripts: Vec::new(),
        refmod: None,
        check_mask: ExceptionCheckMask::NONE,
        span,
    };
    let v = lower_place_view_ok(&pl, block, prog_ctx, state);
    let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
    finish_ok(
        load_i32_slot(block, state.ctx.raw(), v.ptr, i32_ty, loc),
        state,
    )
}

/// Formats `item_id` (`PAGE-COUNTER` / `LINE-COUNTER`) into `dest` via `MoveDesc`.
///
/// # Arguments
///
/// * `item_id` - Source special-register `DataItemId`.
/// * `dest` - Destination `FormattedDestBuf` buffer and encoded field spec slice.
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_place_view_ok` or a downstream fallible operation fails.
pub(super) fn emit_move_data_item_to_buf<'ctx, 'b, 'e: 'b>(
    item_id: DataItemId,
    dest: &FormattedDestBuf<'ctx, 'b>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let Some(item) = prog_ctx.prog.data_items.get(item_id.as_u32() as usize) else {
        return Ok(());
    };
    let loc = state.loc_or_unknown(span);
    let pl = HirPlace {
        item: item_id,
        static_offset: item.byte_offset,
        effective_ty: item.ty.clone(),
        subscripts: Vec::new(),
        refmod: None,
        check_mask: ExceptionCheckMask::NONE,
        span,
    };
    let v = lower_place_view_ok(&pl, block, prog_ctx, state);
    let (src_spec_ptr, src_spec_len) = emit_spec_slice(&v.spec, block, prog_ctx, state, loc);
    let k = emit_i32(
        RuntimeMoveSourceKind::Field.to_abi_code(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::MoveDesc,
        &[
            k,
            v.ptr,
            v.len_i64,
            src_spec_ptr,
            src_spec_len,
            dest.dst_ptr,
            dest.dst_len_v,
            dest.spec_ptr,
            dest.spec_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Formats `<basename>:<line>` (e.g. `"prog.cob:31"`) from `span` using `state.source_map`.
///
/// # Arguments
///
/// * `span` - Source span of the report statement.
/// * `state` - Module lowering state holding `source_map`.
pub(super) fn format_site_string(span: SourceSpan, state: &ModuleLowerState<'_, '_>) -> String {
    state
        .source_map
        .resolve_span(span)
        .map_or_default(|resolved| {
            let base = std::path::Path::new(&resolved.file_path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&resolved.file_path);
            format!("{base}:{}", resolved.line.get())
        })
}
