//! Cohesive `init_and_terminate` submodule for `lower_m18`.

use super::source_eval::{
    alloc_stack_slot, emit_action_branch, eval_present_when, format_site_string, load_i32_slot,
    store_i32_to_data_item,
};
use super::stepper_and_groups::{
    emit_accum_sums_dispatch, emit_clear_group_backing_to_spaces, emit_render_group_dispatch,
    emit_run_hook_dispatch, emit_walk_group,
};
use super::{GroupWalkMode, GroupWalkSpec, StepperBodyDispatch, StepperCaller, SubtreeOccursEnv};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_spec_slice, eval_expr_as_i64_ok, finish_ok, keep_ok, keep_unit,
    lower_place_view_ok,
};
use crate::lower_m14::emit_null_ptr;
use crate::ops::{CobolLoopOp, CobolYieldOp, RtDispatchTarget, llvm_ptr_type};
use coblang_common::{Result, SourceSpan};
use coblang_hir::{
    ExceptionCheckMask, HirPlace, HirReportCodeSpec, HirReportControlSpec, HirReportGroupRole,
    HirReportNextGroupSpec, HirReportPlan,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::IntegerAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

/// Lowers `HirM18Stmt::Initiate` by registering schemas, calling `ReportInitiate`, and resetting special registers.
///
/// # Arguments
///
/// * `reports` - Slice of `(ReportId, report_name)` targets.
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `emit_register_report_schema` or a downstream fallible operation fails.
pub(super) fn lower_initiate_stmt<'ctx, 'b, 'e: 'b>(
    reports: &[(coblang_common::ReportId, String)],
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let site = format_site_string(span, state);
    let (site_ptr, site_len) = emit_const_slice(site.as_bytes(), block, prog_ctx, state, loc);
    for (rid, _) in reports {
        if let Some(plan) = prog_ctx
            .prog
            .report_plans
            .iter()
            .find(|p| p.report_id == *rid)
        {
            keep_unit(
                emit_register_report_schema(plan, block, prog_ctx, state, loc),
                state,
            );
            let rid_v = emit_i32(
                i32::try_from(rid.as_u32()).unwrap_or(0),
                block,
                prog_ctx,
                state,
                loc,
            );
            let rc = emit_rt_call(
                RtDispatchTarget::ReportInitiate,
                &[rid_v, site_ptr, site_len],
                block,
                prog_ctx,
                state,
                loc,
            );
            let z0 = emit_i32(0, block, prog_ctx, state, loc);
            let is_ok = append_val(
                block,
                arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, rc, z0, loc),
                z0,
            );
            let then_reg = Region::new();
            let else_reg = Region::new();
            let tb = then_reg.append_block(Block::new(&[]));
            let one = emit_i32(1, &tb, prog_ctx, state, loc);
            let zero = emit_i32(0, &tb, prog_ctx, state, loc);
            keep_unit(
                store_i32_to_data_item(plan.page_counter_item, one, span, &tb, prog_ctx, state),
                state,
            );
            keep_unit(
                store_i32_to_data_item(plan.line_counter_item, zero, span, &tb, prog_ctx, state),
                state,
            );
            keep_unit(
                store_i32_to_data_item(plan.print_switch_item, zero, span, &tb, prog_ctx, state),
                state,
            );
            for grp in &plan.groups {
                if let Some((root_id, root_sz)) = grp.backing_root_item {
                    keep_unit(
                        emit_clear_group_backing_to_spaces(
                            root_id, root_sz, span, &tb, prog_ctx, state, loc,
                        ),
                        state,
                    );
                }
            }
            keep_unit(
                emit_sync_named_sum_backing_items(plan, span, &tb, prog_ctx, state),
                state,
            );
            let _ignored = tb.append_operation(scf::r#yield(&[], loc));
            let eb = else_reg.append_block(Block::new(&[]));
            let _ignored = eb.append_operation(scf::r#yield(&[], loc));
            let _ignored = block.append_operation(scf::r#if(is_ok, &[], then_reg, else_reg, loc));
        }
    }
    finish_ok((), state)
}

/// Lowers `HirM18Stmt::Terminate` into `ReportBeginTerminate` followed by the report stepper loop.
///
/// # Arguments
///
/// * `reports` - Slice of `(ReportId, report_name)` targets.
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `emit_sync_dynamic_env_and_controls` or a downstream fallible operation fails.
pub(super) fn lower_terminate_stmt<'ctx, 'b, 'e: 'b>(
    reports: &[(coblang_common::ReportId, String)],
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let site = format_site_string(span, state);
    let (site_ptr, site_len) = emit_const_slice(site.as_bytes(), block, prog_ctx, state, loc);
    for (rid, rep_name) in reports {
        let Some(plan) = prog_ctx
            .prog
            .report_plans
            .iter()
            .find(|p| p.report_id == *rid)
        else {
            continue;
        };
        keep_unit(
            emit_sync_dynamic_env_and_controls(plan, span, block, prog_ctx, state),
            state,
        );
        let rid_v = emit_i32(
            i32::try_from(rid.as_u32()).unwrap_or(0),
            block,
            prog_ctx,
            state,
            loc,
        );
        let (rep_ptr, rep_len) = emit_const_slice(rep_name.as_bytes(), block, prog_ctx, state, loc);
        let rc = emit_rt_call(
            RtDispatchTarget::ReportBeginTerminate,
            &[rid_v, rep_ptr, rep_len, site_ptr, site_len],
            block,
            prog_ctx,
            state,
            loc,
        );
        let z0 = emit_i32(0, block, prog_ctx, state, loc);
        let ok_cond = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, rc, z0, loc),
            z0,
        );
        let then_reg = Region::new();
        let else_reg = Region::new();
        let tb = then_reg.append_block(Block::new(&[]));
        keep_unit(
            emit_report_stepper_loop(plan, StepperCaller::Terminate, span, &tb, prog_ctx, state),
            state,
        );
        let _ignored = tb.append_operation(scf::r#yield(&[], loc));
        let eb = else_reg.append_block(Block::new(&[]));
        let _ignored = eb.append_operation(scf::r#yield(&[], loc));
        let _ignored = block.append_operation(scf::r#if(ok_cond, &[], then_reg, else_reg, loc));
    }
    finish_ok((), state)
}

/// Shared `GENERATE` emitter (`detail_idx >= 0` for detail, `-1` for summary).
///
/// # Arguments
///
/// * `plan` - Target [`HirReportPlan`].
/// * `report_name` - Report identifier text for diagnostics.
/// * `detail_idx` - Zero-based detail group index (`-1` for summary `GENERATE <report>`).
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `emit_sync_dynamic_env_and_controls` or a downstream fallible operation fails.
pub(super) fn emit_generate_common<'ctx, 'b, 'e: 'b>(
    plan: &HirReportPlan,
    report_name: &str,
    detail_idx: i32,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    keep_unit(
        emit_sync_dynamic_env_and_controls(plan, span, block, prog_ctx, state),
        state,
    );
    let rid_v = emit_i32(
        i32::try_from(plan.report_id.as_u32()).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let (rep_ptr, rep_len) = emit_const_slice(report_name.as_bytes(), block, prog_ctx, state, loc);
    let det_v = emit_i32(detail_idx, block, prog_ctx, state, loc);
    let site = format_site_string(span, state);
    let (site_ptr, site_len) = emit_const_slice(site.as_bytes(), block, prog_ctx, state, loc);
    let rc = emit_rt_call(
        RtDispatchTarget::ReportBeginGenerate,
        &[rid_v, rep_ptr, rep_len, det_v, site_ptr, site_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    let z0 = emit_i32(0, block, prog_ctx, state, loc);
    let ok_cond = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, rc, z0, loc),
        z0,
    );
    let then_reg = Region::new();
    let else_reg = Region::new();
    let tb = then_reg.append_block(Block::new(&[]));
    keep_unit(
        emit_report_stepper_loop(plan, StepperCaller::Generate, span, &tb, prog_ctx, state),
        state,
    );
    let _ignored = tb.append_operation(scf::r#yield(&[], loc));
    let eb = else_reg.append_block(Block::new(&[]));
    let _ignored = eb.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(ok_cond, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}

/// Registers static schema, groups, and `SUM` counter links for `plan` prior to `ReportInitiate`.
///
/// # Arguments
///
/// * `plan` - Target [`HirReportPlan`].
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call`, `emit_register_report_groups` or a downstream fallible operation fails.
pub(super) fn emit_register_report_schema<'ctx, 'b, 'e: 'b>(
    plan: &HirReportPlan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let rid_v = emit_i32(
        i32::try_from(plan.report_id.as_u32()).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let (rep_name_ptr, rep_name_len) =
        emit_const_slice(plan.report_name.as_bytes(), block, prog_ctx, state, loc);
    let (file_name_ptr, file_name_len) =
        emit_const_slice(plan.file_name.as_bytes(), block, prog_ctx, state, loc);
    let (assign_ptr, assign_len) =
        emit_const_slice(plan.assign_target.as_bytes(), block, prog_ctx, state, loc);

    let page_lim_v = emit_i64(
        plan.page_limits.line_limit.map_or(-1, i64::from),
        block,
        prog_ctx,
        state,
        loc,
    );
    let heading_v = emit_i64(
        plan.page_limits.heading.map_or(-1, i64::from),
        block,
        prog_ctx,
        state,
        loc,
    );
    let first_det_v = emit_i64(
        plan.page_limits.first_detail.map_or(-1, i64::from),
        block,
        prog_ctx,
        state,
        loc,
    );
    let last_det_v = emit_i64(
        plan.page_limits.last_detail.map_or(-1, i64::from),
        block,
        prog_ctx,
        state,
        loc,
    );
    let footing_v = emit_i64(
        plan.page_limits.footing.map_or(-1, i64::from),
        block,
        prog_ctx,
        state,
        loc,
    );
    let ctrl_cnt = emit_i32(
        i32::try_from(plan.controls.len()).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let sum_cnt = emit_i32(
        i32::try_from(plan.sum_counters.len()).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let grp_cnt = emit_i32(
        i32::try_from(plan.groups.len()).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::ReportInitSchema,
        &[
            rid_v,
            rep_name_ptr,
            rep_name_len,
            file_name_ptr,
            file_name_len,
            assign_ptr,
            assign_len,
            page_lim_v,
            heading_v,
            first_det_v,
            last_det_v,
            footing_v,
            ctrl_cnt,
            sum_cnt,
            grp_cnt,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );

    keep_unit(
        emit_register_report_groups(plan, rid_v, block, prog_ctx, state, loc),
        state,
    );
    emit_register_report_sums(plan, rid_v, block, prog_ctx, state, loc)
}

/// Registers every `01` report group descriptor on `rid_v` via `ReportConfigGroup`.
///
/// # Arguments
///
/// * `plan` - Target [`HirReportPlan`].
/// * `rid_v` - Report handle SSA `i32`.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call` or a downstream fallible operation fails.
pub(super) fn emit_register_report_groups<'ctx, 'b, 'e: 'b>(
    plan: &HirReportPlan,
    rid_v: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    for (g_idx, grp) in plan.groups.iter().enumerate() {
        let g_v = emit_i32(
            i32::try_from(g_idx).unwrap_or(0),
            block,
            prog_ctx,
            state,
            loc,
        );
        let g_nm = grp.name.as_deref().unwrap_or("");
        let (grp_ptr, grp_len) = emit_const_slice(g_nm.as_bytes(), block, prog_ctx, state, loc);
        let (role_code, c_idx) = match grp.role {
            HirReportGroupRole::ReportHeading => (0_i32, 0_i32),
            HirReportGroupRole::PageHeading => (1, 0),
            HirReportGroupRole::ControlHeading(ci) => (2, i32::from(ci)),
            HirReportGroupRole::Detail => (3, 0),
            HirReportGroupRole::ControlFooting(ci) => (4, i32::from(ci)),
            HirReportGroupRole::PageFooting => (5, 0),
            HirReportGroupRole::ReportFooting => (6, 0),
        };
        let (ng_kind, ng_val) = match grp.next_group {
            None => (0_i32, 0_i32),
            Some(HirReportNextGroupSpec::Absolute(n)) => (1, i32::try_from(n).unwrap_or(0)),
            Some(HirReportNextGroupSpec::Relative(n)) => (2, i32::try_from(n).unwrap_or(0)),
            Some(HirReportNextGroupSpec::NextPage) => (3, 0),
        };
        let has_hook = grp
            .name
            .as_deref()
            .is_some_and(|nm| plan.hooks.iter().any(|h| h.group_name == nm));
        let role_v = emit_i32(role_code, block, prog_ctx, state, loc);
        let ctrl_v = emit_i32(c_idx, block, prog_ctx, state, loc);
        let next_kind_v = emit_i32(ng_kind, block, prog_ctx, state, loc);
        let next_val_v = emit_i32(ng_val, block, prog_ctx, state, loc);
        let hook_v = emit_i32(i32::from(has_hook), block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::ReportConfigGroup,
            &[
                rid_v,
                g_v,
                grp_ptr,
                grp_len,
                role_v,
                ctrl_v,
                next_kind_v,
                next_val_v,
                hook_v,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Registers every `SUM` counter, rolling link, and `UPON` filter via `ReportConfigSum*`.
///
/// # Arguments
///
/// * `plan` - Target [`HirReportPlan`].
/// * `rid_v` - Report handle SSA `i32`.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call`, `emit_const_slice` or a downstream fallible operation fails.
pub(super) fn emit_register_report_sums<'ctx, 'b, 'e: 'b>(
    plan: &HirReportPlan,
    rid_v: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    for (s_idx, sc) in plan.sum_counters.iter().enumerate() {
        let s_v = emit_i32(
            i32::try_from(s_idx).unwrap_or(0),
            block,
            prog_ctx,
            state,
            loc,
        );
        let owner_ctrl_v = emit_i32(i32::from(sc.owner_control_idx), block, prog_ctx, state, loc);
        let reset_ctrl_v = emit_i32(i32::from(sc.reset_control_idx), block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::ReportConfigSum,
            &[rid_v, s_v, owner_ctrl_v, reset_ctrl_v],
            block,
            prog_ctx,
            state,
            loc,
        );
        let (empty_p, zero_l) = emit_const_slice(&[], block, prog_ctx, state, loc);
        for &sub_idx in &sc.rolling_counters {
            let sub_v = emit_i32(
                i32::try_from(sub_idx).unwrap_or(0),
                block,
                prog_ctx,
                state,
                loc,
            );
            let _ignored = emit_rt_call(
                RtDispatchTarget::ReportConfigSumLink,
                &[rid_v, s_v, sub_v, empty_p, zero_l],
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        let neg1 = emit_i32(-1, block, prog_ctx, state, loc);
        for upon_nm in &sc.upon_details {
            let (up_p, up_l) = emit_const_slice(upon_nm.as_bytes(), block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::ReportConfigSumLink,
                &[rid_v, s_v, neg1, up_p, up_l],
                block,
                prog_ctx,
                state,
                loc,
            );
        }
    }
    finish_ok((), state)
}

/// Pushes dynamic `CODE IS`, dynamic `COLUMNS`, and live control snapshots to `report_abi`.
///
/// # Arguments
///
/// * `plan` - Target [`HirReportPlan`].
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `emit_const_slice` or a downstream fallible operation fails.
pub(super) fn emit_sync_dynamic_env_and_controls<'ctx, 'b, 'e: 'b>(
    plan: &HirReportPlan,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let rid_v = emit_i32(
        i32::try_from(plan.report_id.as_u32()).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let (code_ptr, code_len) = match &plan.code_spec {
        HirReportCodeSpec::None => emit_const_slice(&[], block, prog_ctx, state, loc),
        HirReportCodeSpec::Literal(bytes) => emit_const_slice(bytes, block, prog_ctx, state, loc),
        HirReportCodeSpec::Place(pl) => {
            let v = lower_place_view_ok(pl, block, prog_ctx, state);
            (v.ptr, v.len_i64)
        }
    };
    let col_lim_v = if let Some(cl_e) = &plan.page_limits.col_limit {
        eval_expr_as_i64_ok(cl_e, block, prog_ctx, state)
    } else {
        emit_i64(0, block, prog_ctx, state, loc)
    };
    let _ignored = emit_rt_call(
        RtDispatchTarget::ReportSetDynamicEnv,
        &[rid_v, code_ptr, code_len, col_lim_v],
        block,
        prog_ctx,
        state,
        loc,
    );

    let null_p = emit_null_ptr(block, prog_ctx, state, loc);
    let zero_l = emit_i64(0, block, prog_ctx, state, loc);
    for (c_idx, ctrl) in plan.controls.iter().enumerate() {
        let ci_v = emit_i32(
            i32::try_from(c_idx).unwrap_or(0),
            block,
            prog_ctx,
            state,
            loc,
        );
        match ctrl {
            HirReportControlSpec::Final => {
                let _ignored = emit_rt_call(
                    RtDispatchTarget::ReportSnapshotControl,
                    &[rid_v, ci_v, null_p, zero_l],
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
            }
            HirReportControlSpec::Field { place, .. } => {
                let v = lower_place_view_ok(place, block, prog_ctx, state);
                let _ignored = emit_rt_call(
                    RtDispatchTarget::ReportSnapshotControl,
                    &[rid_v, ci_v, v.ptr, v.len_i64],
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
            }
        }
    }
    finish_ok((), state)
}

/// Emits the `CobolLoopOp` stepper driving `CHECK_GATE`, `COLLECT_LINES`, `RUN_HOOK`, `RENDER_GROUP`, and `ACCUM_SUMS`.
///
/// # Arguments
///
/// * `plan` - Target [`HirReportPlan`].
/// * `caller` - Statement (`GENERATE` vs `TERMINATE`) driving the stepper.
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `emit_rt_call` or a downstream fallible operation fails.
pub(super) fn emit_report_stepper_loop<'ctx, 'b, 'e: 'b>(
    plan: &HirReportPlan,
    caller: StepperCaller,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let one_i64 = emit_i64(1, block, prog_ctx, state, loc);

    let grp_slot = alloc_stack_slot(block, state.ctx.raw(), ptr_ty, i32_ty, one_i64, loc);
    let page_slot = alloc_stack_slot(block, state.ctx.raw(), ptr_ty, i32_ty, one_i64, loc);
    let line_slot = alloc_stack_slot(block, state.ctx.raw(), ptr_ty, i32_ty, one_i64, loc);
    let action_slot = alloc_stack_slot(block, state.ctx.raw(), ptr_ty, i32_ty, one_i64, loc);

    let cond_region = build_stepper_cond_region(
        plan,
        (grp_slot, page_slot, line_slot, action_slot),
        span,
        prog_ctx,
        state,
        loc,
    );

    let body_region = Region::new();
    let body_block = body_region.append_block(Block::new(&[]));
    let act_b = load_i32_slot(&body_block, state.ctx.raw(), action_slot, i32_ty, loc);
    let grp_b = load_i32_slot(&body_block, state.ctx.raw(), grp_slot, i32_ty, loc);
    let dispatch = StepperBodyDispatch {
        plan,
        caller,
        action_code: act_b,
        group_idx: grp_b,
        span,
        loc,
    };
    keep_unit(
        emit_stepper_body_branches(&dispatch, &body_block, prog_ctx, state),
        state,
    );
    let yield_body =
        crate::ops::unwrap_built_op(CobolYieldOp { value: None }.build(state.ctx, loc), loc);
    let _ignored = body_block.append_operation(yield_body);

    let step_region = Region::new();
    let step_block = step_region.append_block(Block::new(&[]));
    let yield_step =
        crate::ops::unwrap_built_op(CobolYieldOp { value: None }.build(state.ctx, loc), loc);
    let _ignored = step_block.append_operation(yield_step);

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

/// Builds the condition `Region` polling `ReportNextStep` and updating `PAGE-COUNTER` / `LINE-COUNTER`.
///
/// # Arguments
///
/// * `plan` - Active [`HirReportPlan`].
/// * `slots` - `(grp_slot, page_slot, line_slot, action_slot)` stack pointers.
/// * `span` - Statement source span.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn build_stepper_cond_region<'ctx, 'b, 'e: 'b>(
    plan: &HirReportPlan,
    slots: (
        Value<'ctx, 'b>,
        Value<'ctx, 'b>,
        Value<'ctx, 'b>,
        Value<'ctx, 'b>,
    ),
    span: SourceSpan,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Region<'ctx> {
    let (grp_slot, page_slot, line_slot, action_slot) = slots;
    let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
    let cond_region = Region::new();
    let cond_block = cond_region.append_block(Block::new(&[]));
    let rid_c = emit_i32(
        i32::try_from(plan.report_id.as_u32()).unwrap_or(0),
        &cond_block,
        prog_ctx,
        state,
        loc,
    );
    let act_v = emit_rt_call(
        RtDispatchTarget::ReportNextStep,
        &[rid_c, grp_slot, page_slot, line_slot],
        &cond_block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = cond_block.append_operation(llvm::store(
        state.ctx.raw(),
        act_v,
        action_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let cur_page = load_i32_slot(&cond_block, state.ctx.raw(), page_slot, i32_ty, loc);
    let cur_line = load_i32_slot(&cond_block, state.ctx.raw(), line_slot, i32_ty, loc);
    keep_unit(
        store_i32_to_data_item(
            plan.page_counter_item,
            cur_page,
            span,
            &cond_block,
            prog_ctx,
            state,
        ),
        state,
    );
    keep_unit(
        store_i32_to_data_item(
            plan.line_counter_item,
            cur_line,
            span,
            &cond_block,
            prog_ctx,
            state,
        ),
        state,
    );
    let z0 = emit_i32(0, &cond_block, prog_ctx, state, loc);
    let is_done = append_val(
        &cond_block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, act_v, z0, loc),
        z0,
    );
    let yield_cond = crate::ops::unwrap_built_op(
        CobolYieldOp {
            value: Some(is_done),
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = cond_block.append_operation(yield_cond);
    cond_region
}

/// Emits the four `scf.if` action arms (`1`, `3`, `4`, `5`) inside the report stepper body.
///
/// # Arguments
///
/// * `dispatch` - Active `StepperBodyDispatch` context for the current step.
/// * `body_block` - Stepper loop body block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_sync_named_sum_backing_items` or a downstream fallible operation fails.
pub(super) fn emit_stepper_body_branches<'ctx, 'b, 'e: 'b>(
    dispatch: &StepperBodyDispatch<'_, 'ctx, 'b>,
    body_block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let plan = dispatch.plan;
    let caller = dispatch.caller;
    let act_b = dispatch.action_code;
    let grp_b = dispatch.group_idx;
    let span = dispatch.span;
    let loc = dispatch.loc;
    let r1 = emit_action_branch(
        body_block,
        act_b,
        1,
        state,
        prog_ctx,
        loc,
        |ab, pctx, st| {
            keep_unit(
                emit_sync_named_sum_backing_items(plan, span, ab, pctx, st),
                st,
            );
            emit_check_gate_and_collect_dispatch(plan, caller, grp_b, span, ab, pctx, st)
        },
    );
    keep_unit(r1, state);
    let r3 = emit_action_branch(
        body_block,
        act_b,
        3,
        state,
        prog_ctx,
        loc,
        |ab, pctx, st| {
            keep_unit(
                emit_sync_named_sum_backing_items(plan, span, ab, pctx, st),
                st,
            );
            emit_run_hook_dispatch(plan, grp_b, span, ab, pctx, st)
        },
    );
    keep_unit(r3, state);
    let r4 = emit_action_branch(
        body_block,
        act_b,
        4,
        state,
        prog_ctx,
        loc,
        |ab, pctx, st| {
            keep_unit(
                emit_sync_named_sum_backing_items(plan, span, ab, pctx, st),
                st,
            );
            emit_render_group_dispatch(plan, caller, grp_b, span, ab, pctx, st)
        },
    );
    keep_unit(r4, state);
    emit_action_branch(
        body_block,
        act_b,
        5,
        state,
        prog_ctx,
        loc,
        |ab, pctx, st| emit_accum_sums_dispatch(plan, grp_b, span, ab, pctx, st),
    )
}

/// Syncs every `SUM` counter that has a `backing_item` into its live Working-Storage `DataItemId`.
///
/// # Arguments
///
/// * `plan` - Target [`HirReportPlan`].
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `lower_place_view` or a downstream fallible operation fails.
pub(super) fn emit_sync_named_sum_backing_items<'ctx, 'b, 'e: 'b>(
    plan: &HirReportPlan,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let rid_v = emit_i32(
        i32::try_from(plan.report_id.as_u32()).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    for (s_idx, sc) in plan.sum_counters.iter().enumerate() {
        let Some(item_id) = sc.backing_item else {
            continue;
        };
        let Some(item) = prog_ctx.prog.data_items.get(item_id.as_u32() as usize) else {
            continue;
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
        let (sp_ptr, sp_len) = emit_spec_slice(&v.spec, block, prog_ctx, state, loc);
        let s_v = emit_i32(
            i32::try_from(s_idx).unwrap_or(0),
            block,
            prog_ctx,
            state,
            loc,
        );
        let _ignored = emit_rt_call(
            RtDispatchTarget::ReportSyncSumField,
            &[rid_v, s_v, v.ptr, v.len_i64, sp_ptr, sp_len],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Emits Action 1 (`CHECK_GATE` + inline `COLLECT_LINES` + `ReportFinishCollect`) per report group.
///
/// # Arguments
///
/// * `plan` - Target [`HirReportPlan`].
/// * `caller` - Statement (`GENERATE` vs `TERMINATE`) driving the stepper.
/// * `grp_idx_v` - Active group index SSA `i32`.
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `emit_rt_call` or a downstream fallible operation fails.
pub(super) fn emit_check_gate_and_collect_dispatch<'ctx, 'b, 'e: 'b>(
    plan: &HirReportPlan,
    caller: StepperCaller,
    grp_idx_v: Value<'ctx, 'b>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let rid_v = emit_i32(
        i32::try_from(plan.report_id.as_u32()).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let walk = GroupWalkSpec {
        plan,
        mode: GroupWalkMode::CollectLineSpecs,
        span,
    };
    for (g_idx, grp) in plan.groups.iter().enumerate() {
        let r = emit_action_branch(
            block,
            grp_idx_v,
            i32::try_from(g_idx).unwrap_or(0),
            state,
            prog_ctx,
            loc,
            |gb, pctx, st| {
                let vis_i1 = keep_ok(
                    eval_present_when(
                        plan.report_id.as_u32(),
                        &grp.present_when,
                        span,
                        gb,
                        pctx,
                        st,
                    ),
                    pctx.fallback_val,
                    st,
                );
                let i32_ty: Type<'ctx> = IntegerType::new(st.ctx.raw(), 32).into();
                let vis_i32 = append_val(gb, arith::extui(vis_i1, i32_ty, loc), grp_idx_v);
                let go = emit_rt_call(
                    RtDispatchTarget::ReportSubmitGate,
                    &[rid_v, vis_i32],
                    gb,
                    pctx,
                    st,
                    loc,
                );
                let z0 = emit_i32(0, gb, pctx, st, loc);
                let should_collect = append_val(
                    gb,
                    arith::cmpi(st.ctx.raw(), CmpiPredicate::Ne, go, z0, loc),
                    z0,
                );
                let c_then = Region::new();
                let c_else = Region::new();
                let cb = c_then.append_block(Block::new(&[]));
                let i1_ty: Type<'ctx> = IntegerType::new(st.ctx.raw(), 1).into();
                let false_i1 = append_val(
                    &cb,
                    arith::constant(st.ctx.raw(), IntegerAttribute::new(i1_ty, 0).into(), loc),
                    emit_i32(0, &cb, pctx, st, loc),
                );
                let env = SubtreeOccursEnv {
                    byte_offset_i64: emit_i64(0, &cb, pctx, st, loc),
                    col_step_i32: emit_i32(0, &cb, pctx, st, loc),
                    active_step_cols: 0,
                    in_occurs_after_first: false_i1,
                    report_root_id: grp
                        .backing_root_item
                        .map_or(u32::MAX, |(id, _)| id.as_u32()),
                    caller,
                    group_role: grp.role,
                };
                keep_unit(emit_walk_group(&walk, grp, env, &cb, pctx, st), st);
                let _ignored = emit_rt_call(
                    RtDispatchTarget::ReportFinishCollect,
                    &[rid_v],
                    &cb,
                    pctx,
                    st,
                    loc,
                );
                let _ignored = cb.append_operation(scf::r#yield(&[], loc));
                let eb = c_else.append_block(Block::new(&[]));
                let _ignored = eb.append_operation(scf::r#yield(&[], loc));
                let _ignored =
                    gb.append_operation(scf::r#if(should_collect, &[], c_then, c_else, loc));
                Ok(())
            },
        );
        keep_unit(r, state);
    }
    finish_ok((), state)
}
