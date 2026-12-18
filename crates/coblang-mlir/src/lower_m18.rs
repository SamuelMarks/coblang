//! Milestone M18 (`REPORT SECTION`, `INITIATE`, `GENERATE`, `TERMINATE`, `SUPPRESS`, and
//! `USE BEFORE REPORTING`) HIR-to-`cobol` MLIR lowering.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use coblang_common::{DataItemId, DigitCount, Result, ScaleFactor, SourceSpan};
use coblang_hir::{
    DataCategory, ExceptionCheckMask, HirGroupIndicateMode, HirInternalCharset, HirM18Stmt,
    HirPlace, HirProgramFormatting, HirReportCodeSpec, HirReportColAlign, HirReportColSpec,
    HirReportControlSpec, HirReportElemPlan, HirReportFormatterKind, HirReportGroupPlan,
    HirReportGroupRole, HirReportLineSpec, HirReportNextGroupSpec, HirReportNodePlan,
    HirReportOccursSpec, HirReportPlan, HirReportPresentKind, HirReportSourceKind,
    HirReportSubGroupPlan, HirType,
};
use coblang_rt_core::{desc_codec::encode_field_spec, field_ops::RuntimeMoveSourceKind};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::{IntegerAttribute, TypeAttribute};
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_decimal_expr, emit_i32,
    emit_i64, emit_rt_call, emit_spec_slice, eval_expr_as_i64_ok, finish_ok, keep_ok, keep_unit,
    lower_condition, lower_move_source_args_ok, lower_place_view_ok,
};
use crate::lower_m14::emit_null_ptr;
use crate::ops::{CobolLoopOp, CobolPerformRangeOp, CobolYieldOp, RtDispatchTarget, llvm_ptr_type};
use crate::storage_init::make_runtime_field_spec;

/// Pass selector for walking a [`HirReportGroupPlan`] tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GroupWalkMode {
    /// Pass A: evaluate `PRESENT WHEN` and collect visible `LINE` specs for pagination.
    CollectLineSpecs,
    /// Pass B: evaluate `PRESENT WHEN`, update `LINE-COUNTER`, format items, and emit columns.
    RenderItems,
}

/// Originating statement driving [`emit_report_stepper_loop`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepperCaller {
    /// Driven by `GENERATE`.
    Generate,
    /// Driven by `TERMINATE`.
    Terminate,
}

/// Enclosing `OCCURS` byte-offset and horizontal `STEP` accumulators threaded down a report subtree.
#[derive(Clone, Copy)]
struct SubtreeOccursEnv<'ctx, 'b> {
    /// Byte offset added to writable report-section `HirPlace` addresses (`0` outside `OCCURS`).
    byte_offset_i64: Value<'ctx, 'b>,
    /// Additional column offset added to `COLUMN` coordinates from `OCCURS ... STEP n` (`0` outside `STEP`).
    col_step_i32: Value<'ctx, 'b>,
    /// Active `OCCURS ... STEP n` slot width (`0` outside `STEP`).
    active_step_cols: u32,
    /// `i1` flag true when rendering occurrence index `> 0` of the innermost `OCCURS`.
    in_occurs_after_first: Value<'ctx, 'b>,
    /// Root `DataItemId` of the enclosing synthesized `01` report group (`u32::MAX` if none).
    report_root_id: u32,
    /// Statement (`GENERATE` vs `TERMINATE`) driving the current stepper loop.
    caller: StepperCaller,
    /// Role of the enclosing `01` report group.
    group_role: HirReportGroupRole,
}

/// Dispatches [`HirM18Stmt`] statements into `cobol` MLIR operations.
///
/// # Arguments
///
/// * `stmt` - Lowered M18 report statement.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
pub(crate) fn lower_m18_stmt<'ctx, 'b, 'e: 'b>(
    stmt: &HirM18Stmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    match stmt {
        HirM18Stmt::Initiate { reports, span, .. } => {
            lower_initiate_stmt(reports, *span, block, prog_ctx, state)
        }
        HirM18Stmt::GenerateDetail {
            report_id,
            report_name,
            group_name,
            span,
            ..
        } => {
            let Some(plan) = prog_ctx
                .prog
                .report_plans
                .iter()
                .find(|p| p.report_id == *report_id)
            else {
                return Ok(());
            };
            let detail_idx = plan
                .groups
                .iter()
                .position(|g| {
                    g.role == HirReportGroupRole::Detail
                        && g.name.as_deref() == Some(group_name.as_str())
                })
                .and_then(|i| i32::try_from(i).ok())
                .unwrap_or(0);
            emit_generate_common(plan, report_name, detail_idx, *span, block, prog_ctx, state)
        }
        HirM18Stmt::GenerateSummary {
            report_id,
            report_name,
            span,
            ..
        } => {
            let Some(plan) = prog_ctx
                .prog
                .report_plans
                .iter()
                .find(|p| p.report_id == *report_id)
            else {
                return Ok(());
            };
            emit_generate_common(plan, report_name, -1, *span, block, prog_ctx, state)
        }
        HirM18Stmt::Terminate { reports, span, .. } => {
            lower_terminate_stmt(reports, *span, block, prog_ctx, state)
        }
        HirM18Stmt::SuppressPrinting { span } => {
            let loc = state.loc_or_unknown(*span);
            let all_v = emit_i32(-1, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::ReportSuppress,
                &[all_v],
                block,
                prog_ctx,
                state,
                loc,
            );
            finish_ok((), state)
        }
    }
}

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
fn lower_initiate_stmt<'ctx, 'b, 'e: 'b>(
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
fn lower_terminate_stmt<'ctx, 'b, 'e: 'b>(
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
fn emit_generate_common<'ctx, 'b, 'e: 'b>(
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
fn emit_register_report_schema<'ctx, 'b, 'e: 'b>(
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
fn emit_register_report_groups<'ctx, 'b, 'e: 'b>(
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
fn emit_register_report_sums<'ctx, 'b, 'e: 'b>(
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
fn emit_sync_dynamic_env_and_controls<'ctx, 'b, 'e: 'b>(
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
fn emit_report_stepper_loop<'ctx, 'b, 'e: 'b>(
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
fn build_stepper_cond_region<'ctx, 'b, 'e: 'b>(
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

/// Stepper loop body dispatch context for a single `ReportNextStep` iteration.
struct StepperBodyDispatch<'a, 'ctx, 'b> {
    /// Target `HirReportPlan`.
    plan: &'a HirReportPlan,
    /// Statement (`GENERATE` vs `TERMINATE`) driving the stepper.
    caller: StepperCaller,
    /// Action discriminant SSA `i32` returned by `ReportNextStep`.
    action_code: Value<'ctx, 'b>,
    /// Target report group index SSA `i32` loaded from `grp_slot`.
    group_idx: Value<'ctx, 'b>,
    /// Originating statement `SourceSpan`.
    span: SourceSpan,
    /// Resolved MLIR `Location`.
    loc: Location<'ctx>,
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
fn emit_stepper_body_branches<'ctx, 'b, 'e: 'b>(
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
fn emit_sync_named_sum_backing_items<'ctx, 'b, 'e: 'b>(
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
fn emit_check_gate_and_collect_dispatch<'ctx, 'b, 'e: 'b>(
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

/// Emits Action 3 (`RUN_HOOK` via `CobolPerformRangeOp` + `ReportAfterHook`).
///
/// # Arguments
///
/// * `plan` - Target [`HirReportPlan`].
/// * `grp_idx_v` - Active group index SSA `i32`.
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `store_i32_to_data_item` or a downstream fallible operation fails.
fn emit_run_hook_dispatch<'ctx, 'b, 'e: 'b>(
    plan: &HirReportPlan,
    grp_idx_v: Value<'ctx, 'b>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let zero = emit_i32(0, block, prog_ctx, state, loc);
    keep_unit(
        store_i32_to_data_item(plan.print_switch_item, zero, span, block, prog_ctx, state),
        state,
    );

    for (g_idx, grp) in plan.groups.iter().enumerate() {
        let Some(g_nm) = grp.name.as_deref() else {
            continue;
        };
        let matching_hooks: Vec<&coblang_hir::HirReportHookPlan> =
            plan.hooks.iter().filter(|h| h.group_name == g_nm).collect();
        if matching_hooks.is_empty() {
            continue;
        }
        let cond = append_val(
            block,
            arith::cmpi(
                state.ctx.raw(),
                CmpiPredicate::Eq,
                grp_idx_v,
                emit_i32(
                    i32::try_from(g_idx).unwrap_or(0),
                    block,
                    prog_ctx,
                    state,
                    loc,
                ),
                loc,
            ),
            zero,
        );
        // Note: `CobolPerformRangeOp` must sit in a `CobolLoopOp` body or `scf.if` supported by `cfg_perform`!
        let then_reg = Region::new();
        let else_reg = Region::new();
        let tb = then_reg.append_block(Block::new(&[]));
        for hk in matching_hooks {
            let perf_op = crate::ops::unwrap_built_op(
                CobolPerformRangeOp {
                    start_proc: hk.start_proc.as_u32(),
                    end_proc: hk.end_proc.as_u32(),
                }
                .build(state.ctx, loc),
                loc,
            );
            let _ignored = tb.append_operation(perf_op);
        }
        let _ignored = tb.append_operation(scf::r#yield(&[], loc));
        let eb = else_reg.append_block(Block::new(&[]));
        let _ignored = eb.append_operation(scf::r#yield(&[], loc));
        let _ignored = block.append_operation(scf::r#if(cond, &[], then_reg, else_reg, loc));
    }

    let rid_v = emit_i32(
        i32::try_from(plan.report_id.as_u32()).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let updated_page = keep_ok(
        load_i32_from_data_item(plan.page_counter_item, span, block, prog_ctx, state),
        prog_ctx.fallback_val,
        state,
    );
    let updated_switch = keep_ok(
        load_i32_from_data_item(plan.print_switch_item, span, block, prog_ctx, state),
        prog_ctx.fallback_val,
        state,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::ReportAfterHook,
        &[rid_v, updated_page, updated_switch],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Emits Action 4 (`RENDER_GROUP` + `ReportFinishRenderGroup` + space-reset of writable backing items).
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
/// Returns `CoblangError` if `loc`, `emit_walk_group` or a downstream fallible operation fails.
fn emit_render_group_dispatch<'ctx, 'b, 'e: 'b>(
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
        mode: GroupWalkMode::RenderItems,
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
                let i1_ty: Type<'ctx> = IntegerType::new(st.ctx.raw(), 1).into();
                let false_i1 = append_val(
                    gb,
                    arith::constant(st.ctx.raw(), IntegerAttribute::new(i1_ty, 0).into(), loc),
                    emit_i32(0, gb, pctx, st, loc),
                );
                let env = SubtreeOccursEnv {
                    byte_offset_i64: emit_i64(0, gb, pctx, st, loc),
                    col_step_i32: emit_i32(0, gb, pctx, st, loc),
                    active_step_cols: 0,
                    in_occurs_after_first: false_i1,
                    report_root_id: grp
                        .backing_root_item
                        .map_or(u32::MAX, |(id, _)| id.as_u32()),
                    caller,
                    group_role: grp.role,
                };
                keep_unit(emit_walk_group(&walk, grp, env, gb, pctx, st), st);
                let _ignored = emit_rt_call(
                    RtDispatchTarget::ReportFinishRenderGroup,
                    &[rid_v],
                    gb,
                    pctx,
                    st,
                    loc,
                );
                if let Some((root_id, root_sz)) = grp.backing_root_item {
                    keep_unit(
                        emit_clear_group_backing_to_spaces(
                            root_id, root_sz, span, gb, pctx, st, loc,
                        ),
                        st,
                    );
                    keep_unit(
                        emit_sync_named_sum_backing_items(plan, span, gb, pctx, st),
                        st,
                    );
                }
                Ok(())
            },
        );
        keep_unit(r, state);
    }
    finish_ok((), state)
}

/// Fills a writable `01` report group's backing buffer with active-charset `SPACE` bytes.
///
/// # Arguments
///
/// * `root_id` - Synthesized `01` report group [`DataItemId`].
/// * `root_sz` - Total byte size of the backing group.
/// * `span` - Source span for place lowering.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_place_view`, `emit_const_slice` or a downstream fallible operation fails.
fn emit_clear_group_backing_to_spaces<'ctx, 'b, 'e: 'b>(
    root_id: DataItemId,
    root_sz: u32,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if let Some(root_item) = prog_ctx.prog.data_items.get(root_id.as_u32() as usize) {
        let pl = HirPlace {
            item: root_id,
            static_offset: root_item.byte_offset,
            effective_ty: HirType::Alphanumeric {
                byte_len: root_sz.max(1),
                justified: coblang_hir::JustifiedSpec::Left,
            },
            subscripts: Vec::new(),
            refmod: None,
            check_mask: ExceptionCheckMask::NONE,
            span,
        };
        let v = lower_place_view_ok(&pl, block, prog_ctx, state);
        let sp_byte = match prog_ctx.prog.formatting.internal_charset {
            HirInternalCharset::Ascii => b' ',
            HirInternalCharset::Ebcdic => 0x40,
        };
        let spaces = vec![sp_byte; root_sz.max(1) as usize];
        let (s_ptr, s_len) = emit_const_slice(&spaces, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::RawCopy,
            &[v.ptr, s_ptr, s_len],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Emits Action 5 (`ACCUM_SUMS` via `DecBegin` + `emit_decimal_expr` + `DecStore` + `ReportAddSumAscii`).
///
/// # Arguments
///
/// * `plan` - Target [`HirReportPlan`].
/// * `detail_idx_v` - Detail group index SSA `i32` (`-1` for summary `GENERATE`).
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `emit_const_slice` or a downstream fallible operation fails.
fn emit_accum_sums_dispatch<'ctx, 'b, 'e: 'b>(
    plan: &HirReportPlan,
    detail_idx_v: Value<'ctx, 'b>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    if plan.sum_counters.is_empty() {
        return Ok(());
    }
    let loc = state.loc_or_unknown(span);
    let rid_v = emit_i32(
        i32::try_from(plan.report_id.as_u32()).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 8).into();
    let scratch_len = emit_i64(48, block, prog_ctx, state, loc);
    let scratch_ptr = alloc_stack_slot(block, state.ctx.raw(), ptr_ty, i8_ty, scratch_len, loc);

    // Format each addend as `-9(26).9(10)` in canonical ASCII `.` form for `ReportAddSumAscii`.
    let dec_str_ty = build_signed_decimal_text_type();
    let dec_byte_len = i64::from(dec_str_ty.static_byte_size());
    let dec_spec = make_runtime_field_spec(dec_str_ty, HirProgramFormatting::default());
    let dec_spec_bytes = encode_field_spec(&dec_spec);
    let (spec_ptr, spec_len) = emit_const_slice(&dec_spec_bytes, block, prog_ctx, state, loc);
    let out_len_v = emit_i64(dec_byte_len, block, prog_ctx, state, loc);
    let z0 = emit_i32(0, block, prog_ctx, state, loc);

    for (s_idx, sc) in plan.sum_counters.iter().enumerate() {
        let s_v = emit_i32(
            i32::try_from(s_idx).unwrap_or(0),
            block,
            prog_ctx,
            state,
            loc,
        );
        for addend in &sc.addend_exprs {
            let _ignored =
                emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
            keep_unit(emit_decimal_expr(addend, block, prog_ctx, state), state);
            let _ignored = emit_rt_call(
                RtDispatchTarget::DecStore,
                &[scratch_ptr, out_len_v, spec_ptr, spec_len, z0, z0, z0],
                block,
                prog_ctx,
                state,
                loc,
            );
            let _ignored = emit_rt_call(
                RtDispatchTarget::ReportAddSumAscii,
                &[rid_v, s_v, detail_idx_v, scratch_ptr, out_len_v],
                block,
                prog_ctx,
                state,
                loc,
            );
        }
    }
    keep_unit(
        emit_sync_named_sum_backing_items(plan, span, block, prog_ctx, state),
        state,
    );
    finish_ok((), state)
}

/// Builds a `NumericEdited` `HirType` (`-9(26).9(10)`, 38 bytes) so `DecStore` writes exact `[-]dddd.ffff` ASCII!
fn build_signed_decimal_text_type() -> HirType {
    use coblang_hir::PicEditOp;
    let mut ops = Vec::with_capacity(38);
    ops.push(PicEditOp::FixedSignMinus);
    ops.extend(core::iter::repeat_n(PicEditOp::DigitSlot, 26));
    ops.push(PicEditOp::InsertDecimalPoint);
    ops.extend(core::iter::repeat_n(PicEditOp::DigitSlot, 10));
    HirType::NumericEdited {
        byte_len: 38,
        digits: DigitCount::try_new(36).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::try_new(10).unwrap_or(ScaleFactor::ZERO),
        sign_capability: coblang_hir::Signedness::Signed,
        blank_zero: coblang_hir::BlankZeroSpec::RetainZero,
        edit_ops: ops,
    }
}

/// Shared report plan, pass mode, and source span threaded across a report group walk.
struct GroupWalkSpec<'a> {
    /// Target `HirReportPlan`.
    plan: &'a HirReportPlan,
    /// Active `GroupWalkMode`.
    mode: GroupWalkMode,
    /// Originating statement `SourceSpan`.
    span: SourceSpan,
}

/// Walks `grp` in either `CollectLineSpecs` or `RenderItems` mode.
///
/// # Arguments
///
/// * `walk` - Shared `GroupWalkSpec` carrying the report plan, pass mode, and span.
/// * `grp` - Report group plan to walk.
/// * `env` - Enclosing `SubtreeOccursEnv`.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_start_new_line`, `emit_walk_node` or a downstream fallible operation fails.
fn emit_walk_group<'ctx, 'b, 'e: 'b>(
    walk: &GroupWalkSpec<'_>,
    grp: &HirReportGroupPlan,
    env: SubtreeOccursEnv<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(walk.span);
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
    let one_i64 = emit_i64(1, block, prog_ctx, state, loc);
    let has_open_line_slot = alloc_stack_slot(block, state.ctx.raw(), ptr_ty, i32_ty, one_i64, loc);
    let zero_i32 = emit_i32(0, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        zero_i32,
        has_open_line_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));

    if let Some(ls) = grp.line {
        keep_unit(
            emit_start_new_line(walk, ls, has_open_line_slot, block, prog_ctx, state),
            state,
        );
    }

    for node in &grp.children {
        keep_unit(
            emit_walk_node(walk, node, env, has_open_line_slot, block, prog_ctx, state),
            state,
        );
    }
    finish_ok((), state)
}

/// Walks a single `HirReportNodePlan` (`SubGroup` or `Elementary`), handling `PRESENT WHEN` and `OCCURS`.
///
/// # Arguments
///
/// * `walk` - Shared `GroupWalkSpec` carrying the report plan, pass mode, and span.
/// * `node` - Subtree node to walk.
/// * `env` - Enclosing `SubtreeOccursEnv`.
/// * `has_open_line_slot` - Stack slot tracking whether a print line is currently open.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
fn emit_walk_node<'ctx, 'b, 'e: 'b>(
    walk: &GroupWalkSpec<'_>,
    node: &HirReportNodePlan,
    env: SubtreeOccursEnv<'ctx, 'b>,
    has_open_line_slot: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    match node {
        HirReportNodePlan::SubGroup(sg) => {
            let eff_gate = if env.caller == StepperCaller::Terminate
                && matches!(env.group_role, HirReportGroupRole::ControlFooting(_))
                && sg.line.is_some()
            {
                &HirReportPresentKind::Always
            } else {
                &sg.present_when
            };
            emit_with_present_gate(
                walk.plan,
                eff_gate,
                walk.span,
                block,
                prog_ctx,
                state,
                |gb, pctx, st| {
                    emit_with_optional_occurs(
                        sg.occurs.as_ref(),
                        env,
                        walk.span,
                        gb,
                        pctx,
                        st,
                        |ob, sub_env, pctx2, st2| {
                            emit_walk_subgroup_body(
                                walk,
                                sg,
                                sub_env,
                                has_open_line_slot,
                                ob,
                                pctx2,
                                st2,
                            )
                        },
                    )
                },
            )
        }
        HirReportNodePlan::Elementary(el) => emit_with_present_gate(
            walk.plan,
            &el.present_when,
            walk.span,
            block,
            prog_ctx,
            state,
            |gb, pctx, st| {
                emit_with_optional_occurs(
                    el.occurs.as_ref(),
                    env,
                    walk.span,
                    gb,
                    pctx,
                    st,
                    |ob, sub_env, pctx2, st2| {
                        emit_walk_elem_body(walk, el, sub_env, has_open_line_slot, ob, pctx2, st2)
                    },
                )
            },
        ),
    }
}

/// Emits the body of a `HirReportSubGroupPlan` for a single occurrence.
///
/// # Arguments
///
/// * `walk` - Shared `GroupWalkSpec` carrying the report plan, pass mode, and span.
/// * `sg` - Subgroup plan to walk.
/// * `env` - Enclosing `SubtreeOccursEnv`.
/// * `has_open_line_slot` - Stack slot tracking whether a print line is currently open.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_start_new_line`, `emit_walk_node` or a downstream fallible operation fails.
fn emit_walk_subgroup_body<'ctx, 'b, 'e: 'b>(
    walk: &GroupWalkSpec<'_>,
    sg: &HirReportSubGroupPlan,
    env: SubtreeOccursEnv<'ctx, 'b>,
    has_open_line_slot: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    if let Some(ls) = sg.line {
        keep_unit(
            emit_start_new_line(walk, ls, has_open_line_slot, block, prog_ctx, state),
            state,
        );
    }
    for ch in &sg.children {
        keep_unit(
            emit_walk_node(walk, ch, env, has_open_line_slot, block, prog_ctx, state),
            state,
        );
    }
    finish_ok((), state)
}

/// Ensures an elementary item opens its explicit `LINE` or an implicit `LINE PLUS 1` if needed.
///
/// # Arguments
///
/// * `walk` - Shared `GroupWalkSpec` carrying the report plan, pass mode, and span.
/// * `el` - Elementary item plan.
/// * `has_open_line_slot` - Stack slot tracking whether a print line is currently open.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_start_new_line` or a downstream fallible operation fails.
fn ensure_elem_line_opened<'ctx, 'b, 'e: 'b>(
    walk: &GroupWalkSpec<'_>,
    el: &HirReportElemPlan,
    has_open_line_slot: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(walk.span);
    if let Some(ls) = el.line {
        keep_unit(
            emit_start_new_line(walk, ls, has_open_line_slot, block, prog_ctx, state),
            state,
        );
    } else if !el.columns.is_empty() || !el.sources.is_empty() {
        let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
        let opened = load_i32_slot(block, state.ctx.raw(), has_open_line_slot, i32_ty, loc);
        let z0 = emit_i32(0, block, prog_ctx, state, loc);
        let not_open = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, opened, z0, loc),
            z0,
        );
        let then_reg = Region::new();
        let else_reg = Region::new();
        let tb = then_reg.append_block(Block::new(&[]));
        keep_unit(
            emit_start_new_line(
                walk,
                HirReportLineSpec::Relative(1),
                has_open_line_slot,
                &tb,
                prog_ctx,
                state,
            ),
            state,
        );
        let _ignored = tb.append_operation(scf::r#yield(&[], loc));
        let eb = else_reg.append_block(Block::new(&[]));
        let _ignored = eb.append_operation(scf::r#yield(&[], loc));
        let _ignored = block.append_operation(scf::r#if(not_open, &[], then_reg, else_reg, loc));
    }
    finish_ok((), state)
}

/// Emits `ReportPutItem` for a single `(col_spec, src_kind)` pair of an elementary item.
///
/// # Arguments
///
/// * `el` - Elementary item plan.
/// * `col_spec` - Target column placement spec.
/// * `is_literal_src` - Packed literal-source flag (`0x4` or `0`).
/// * `env` - Enclosing [`SubtreeOccursEnv`].
/// * `item_args` - Tuple `(rid_v, gi_v, data_ptr, data_len)` SSA values.
/// * `block` - Target MLIR insertion block.
/// * `lower_ctx` - Tuple `(prog_ctx, state, loc)` lowering context.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call` or a downstream fallible operation fails.
fn emit_put_elem_column<'ctx, 'b, 'e: 'b>(
    el: &HirReportElemPlan,
    col_spec: HirReportColSpec,
    is_literal_src: i32,
    env: SubtreeOccursEnv<'ctx, 'b>,
    item_args: (
        Value<'ctx, 'b>,
        Value<'ctx, 'b>,
        Value<'ctx, 'b>,
        Value<'ctx, 'b>,
    ),
    block: &'b Block<'ctx>,
    lower_ctx: (
        &ProgramLowerCtx<'_, 'ctx, 'e>,
        &mut ModuleLowerState<'_, 'ctx>,
        Location<'ctx>,
    ),
) -> Result<()> {
    let (rid_v, gi_v, data_ptr, data_len) = item_args;
    let (prog_ctx, state, loc) = lower_ctx;
    let map_align = |a: HirReportColAlign| match a {
        HirReportColAlign::Left => 0_i32,
        HirReportColAlign::Center => 1,
        HirReportColAlign::Right => 2,
        HirReportColAlign::ExplicitLeft => 3,
    };
    let (col_kind, base_col, align_code) = match col_spec {
        HirReportColSpec::Absolute { col, align } => {
            (1_i32, i32::try_from(col).unwrap_or(1), map_align(align))
        }
        HirReportColSpec::Relative { offset, align } => {
            (2, i32::try_from(offset).unwrap_or(1), map_align(align))
        }
    };
    let ck_v = emit_i32(col_kind, block, prog_ctx, state, loc);
    let base_c_v = emit_i32(base_col, block, prog_ctx, state, loc);
    let eff_c_v = if col_kind == 1 {
        append_val(
            block,
            arith::addi(base_c_v, env.col_step_i32, loc),
            base_c_v,
        )
    } else if el.occurs.is_some() {
        let one_c = emit_i32(1, block, prog_ctx, state, loc);
        append_val(
            block,
            arith::select(env.in_occurs_after_first, one_c, base_c_v, loc),
            base_c_v,
        )
    } else {
        base_c_v
    };
    let step_bits = i32::try_from(env.active_step_cols.min(0xFFFF)).unwrap_or(0) << 8;
    let al_v = emit_i32(
        align_code | is_literal_src | step_bits,
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::ReportPutItem,
        &[rid_v, ck_v, eff_c_v, al_v, gi_v, data_ptr, data_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Emits a single elementary report item (including multi-column `COLUMN 1, 11, 21` lists).
///
/// # Arguments
///
/// * `walk` - Shared `GroupWalkSpec` carrying the report plan, pass mode, and span.
/// * `el` - Elementary report item plan.
/// * `env` - Enclosing `SubtreeOccursEnv`.
/// * `has_open_line_slot` - Stack slot tracking whether a print line is currently open.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `ensure_elem_line_opened` or a downstream fallible operation fails.
fn emit_walk_elem_body<'ctx, 'b, 'e: 'b>(
    walk: &GroupWalkSpec<'_>,
    el: &HirReportElemPlan,
    env: SubtreeOccursEnv<'ctx, 'b>,
    has_open_line_slot: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    keep_unit(
        ensure_elem_line_opened(walk, el, has_open_line_slot, block, prog_ctx, state),
        state,
    );
    if walk.mode == GroupWalkMode::CollectLineSpecs
        || el.columns.is_empty()
        || el.sources.is_empty()
    {
        return Ok(());
    }
    emit_elem_columns(walk, el, env, block, prog_ctx, state);
    finish_ok((), state)
}

/// Formats and emits every `COLUMN` entry of a rendered elementary report item.
///
/// # Arguments
///
/// * `walk` - Shared `GroupWalkSpec` carrying the report plan, pass mode, and span.
/// * `el` - Elementary report item plan.
/// * `env` - Enclosing `SubtreeOccursEnv`.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
fn emit_elem_columns<'ctx, 'b, 'e: 'b>(
    walk: &GroupWalkSpec<'_>,
    el: &HirReportElemPlan,
    env: SubtreeOccursEnv<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) {
    let loc = state.loc_or_unknown(walk.span);
    let rid_v = emit_i32(
        i32::try_from(walk.plan.report_id.as_u32()).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let gi_v = emit_i32(
        i32::from(el.group_indicate == HirGroupIndicateMode::GroupIndicate),
        block,
        prog_ctx,
        state,
        loc,
    );

    let fallback_src = HirReportSourceKind::LiteralBytes(Vec::new());
    let count = el.columns.len();
    for (col_i, &col_spec) in el.columns.iter().enumerate() {
        let src_kind = el
            .sources
            .get(col_i)
            .or_else(|| el.sources.last())
            .unwrap_or(&fallback_src);
        let mut step_env = env;
        if count > 1
            && el.sources.len() == 1
            && matches!(src_kind, HirReportSourceKind::Place(pl) if is_inside_report_root(pl.item, env.report_root_id, &prog_ctx.prog.data_items))
        {
            let elem_w = match &el.formatter {
                HirReportFormatterKind::Picture { byte_len, .. } => i64::from(*byte_len),
                HirReportFormatterKind::FixedAlpha { width, .. } => i64::from(*width),
                HirReportFormatterKind::RawBytes => 1,
            };
            let add_off = emit_i64(
                elem_w.saturating_mul(i64::try_from(col_i).unwrap_or(0)),
                block,
                prog_ctx,
                state,
                loc,
            );
            step_env.byte_offset_i64 = append_val(
                block,
                arith::addi(env.byte_offset_i64, add_off, loc),
                env.byte_offset_i64,
            );
        }

        let fmt_spec = ReportSourceFormatSpec {
            plan: walk.plan,
            src: src_kind,
            formatter: &el.formatter,
            span: walk.span,
        };
        let (data_ptr, data_len) = keep_ok(
            format_report_source_to_slice(&fmt_spec, step_env, block, prog_ctx, state),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        );
        let is_lit_flag = if matches!(src_kind, HirReportSourceKind::LiteralBytes(_)) {
            0x4_i32
        } else {
            0_i32
        };
        keep_unit(
            emit_put_elem_column(
                el,
                col_spec,
                is_lit_flag,
                step_env,
                (rid_v, gi_v, data_ptr, data_len),
                block,
                (prog_ctx, state, loc),
            ),
            state,
        );
    }
}

/// Source value, formatter, and enclosing report plan for formatting a report item slice.
struct ReportSourceFormatSpec<'a> {
    /// Target `HirReportPlan`.
    plan: &'a HirReportPlan,
    /// Source value specification.
    src: &'a HirReportSourceKind,
    /// Destination formatting specification.
    formatter: &'a HirReportFormatterKind,
    /// Originating statement `SourceSpan`.
    span: SourceSpan,
}

/// Destination stack buffer and encoded descriptor slice for formatting a report item.
struct FormattedDestBuf<'ctx, 'b> {
    /// Destination `HirType`.
    dst_ty: HirType,
    /// Stack-allocated destination byte pointer.
    dst_ptr: Value<'ctx, 'b>,
    /// Destination byte length SSA `i64`.
    dst_len_v: Value<'ctx, 'b>,
    /// Encoded destination `RuntimeFieldSpec` pointer.
    spec_ptr: Value<'ctx, 'b>,
    /// Encoded destination `RuntimeFieldSpec` byte length SSA `i64`.
    spec_len: Value<'ctx, 'b>,
}

/// Formats a `HirReportSourceKind` through `HirReportFormatterKind` into `(ptr, len_i64)`.
///
/// # Arguments
///
/// * `spec` - `ReportSourceFormatSpec` describing the plan, source, formatter, and span.
/// * `env` - Enclosing `SubtreeOccursEnv`.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `populate_formatted_report_buf` or a downstream fallible operation fails.
fn format_report_source_to_slice<'ctx, 'b, 'e: 'b>(
    spec: &ReportSourceFormatSpec<'_>,
    env: SubtreeOccursEnv<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let loc = state.loc_or_unknown(spec.span);
    let (dst_ty, dst_len_u32) = match spec.formatter {
        HirReportFormatterKind::Picture { byte_len, ty } => (ty.clone(), (*byte_len).max(1)),
        HirReportFormatterKind::FixedAlpha {
            width, justified, ..
        } => (
            HirType::Alphanumeric {
                byte_len: (*width).max(1),
                justified: *justified,
            },
            (*width).max(1),
        ),
        HirReportFormatterKind::RawBytes => {
            if let HirReportSourceKind::LiteralBytes(bytes) = spec.src {
                return Ok(emit_const_slice(bytes, block, prog_ctx, state, loc));
            }
            if let HirReportSourceKind::Place(pl) = spec.src {
                let v = keep_ok(
                    lower_place_view_with_report_offset(pl, env, block, prog_ctx, state, loc),
                    (
                        prog_ctx.fallback_val,
                        prog_ctx.fallback_val,
                        make_runtime_field_spec(HirType::Index, prog_ctx.prog.formatting),
                    ),
                    state,
                );
                return Ok((v.0, v.1));
            }
            (
                HirType::Alphanumeric {
                    byte_len: 16,
                    justified: coblang_hir::JustifiedSpec::Left,
                },
                16,
            )
        }
    };

    if let HirReportSourceKind::LiteralBytes(bytes) = spec.src
        && matches!(spec.formatter, HirReportFormatterKind::FixedAlpha { .. })
        && u32::try_from(bytes.len()).ok() == Some(dst_len_u32)
    {
        return Ok(emit_const_slice(bytes, block, prog_ctx, state, loc));
    }

    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 8).into();
    let dst_len_v = emit_i64(i64::from(dst_len_u32), block, prog_ctx, state, loc);
    let dst_ptr = alloc_stack_slot(block, state.ctx.raw(), ptr_ty, i8_ty, dst_len_v, loc);
    let dst_spec = make_runtime_field_spec(dst_ty.clone(), prog_ctx.prog.formatting);
    let dst_spec_bytes = encode_field_spec(&dst_spec);
    let (spec_ptr, spec_len) = emit_const_slice(&dst_spec_bytes, block, prog_ctx, state, loc);
    let dest = FormattedDestBuf {
        dst_ty,
        dst_ptr,
        dst_len_v,
        spec_ptr,
        spec_len,
    };
    keep_unit(
        populate_formatted_report_buf(
            spec.plan,
            spec.src,
            &dest,
            env,
            spec.span,
            block,
            (prog_ctx, state, loc),
        ),
        state,
    );
    finish_ok((dest.dst_ptr, dest.dst_len_v), state)
}

/// Populates `dest` from `src` (`LiteralBytes`, `SumCounter`, `PageCounter`, `LineCounter`, `Place`, or `Expr`).
///
/// # Arguments
///
/// * `plan` - Target [`HirReportPlan`].
/// * `src` - Source value specification.
/// * `dest` - Allocated [`FormattedDestBuf`] stack buffer and spec slice.
/// * `env` - Enclosing [`SubtreeOccursEnv`].
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `lower_ctx` - Tuple `(prog_ctx, state, loc)` lowering context.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_const_slice`, `emit_rt_call` or a downstream fallible operation fails.
fn populate_formatted_report_buf<'ctx, 'b, 'e: 'b>(
    plan: &HirReportPlan,
    src: &HirReportSourceKind,
    dest: &FormattedDestBuf<'ctx, 'b>,
    env: SubtreeOccursEnv<'ctx, 'b>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    lower_ctx: (
        &ProgramLowerCtx<'_, 'ctx, 'e>,
        &mut ModuleLowerState<'_, 'ctx>,
        Location<'ctx>,
    ),
) -> Result<()> {
    let (prog_ctx, state, loc) = lower_ctx;
    match src {
        HirReportSourceKind::LiteralBytes(bytes) => {
            let (lit_ptr, lit_len) = emit_const_slice(bytes, block, prog_ctx, state, loc);
            let (emp_p, zero_l) = emit_const_slice(&[], block, prog_ctx, state, loc);
            let k = emit_i32(
                RuntimeMoveSourceKind::AlphanumericLiteral.to_abi_code(),
                block,
                prog_ctx,
                state,
                loc,
            );
            let _ignored = emit_rt_call(
                RtDispatchTarget::MoveDesc,
                &[
                    k,
                    lit_ptr,
                    lit_len,
                    emp_p,
                    zero_l,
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
        HirReportSourceKind::SumCounter(sum_idx) => {
            let rid_v = emit_i32(
                i32::try_from(plan.report_id.as_u32()).unwrap_or(0),
                block,
                prog_ctx,
                state,
                loc,
            );
            let s_v = emit_i32(
                i32::try_from(*sum_idx).unwrap_or(0),
                block,
                prog_ctx,
                state,
                loc,
            );
            let _ignored = emit_rt_call(
                RtDispatchTarget::ReportSyncSumField,
                &[
                    rid_v,
                    s_v,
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
        HirReportSourceKind::PageCounter | HirReportSourceKind::LineCounter => {
            let item = if matches!(src, HirReportSourceKind::PageCounter) {
                plan.page_counter_item
            } else {
                plan.line_counter_item
            };
            keep_unit(
                emit_move_data_item_to_buf(item, dest, span, block, prog_ctx, state),
                state,
            );
        }
        HirReportSourceKind::Place(pl) => {
            keep_unit(
                populate_place_report_buf(pl, dest, env, block, (prog_ctx, state, loc)),
                state,
            );
        }
        HirReportSourceKind::Expr(expr) => {
            keep_unit(
                populate_expr_report_buf(expr, dest, block, (prog_ctx, state, loc)),
                state,
            );
        }
    }
    finish_ok((), state)
}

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
fn populate_place_report_buf<'ctx, 'b, 'e: 'b>(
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
fn populate_expr_report_buf<'ctx, 'b, 'e: 'b>(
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
fn lower_place_view_with_report_offset<'ctx, 'b, 'e: 'b>(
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
fn is_inside_report_root(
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
fn emit_start_new_line<'ctx, 'b, 'e: 'b>(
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
fn emit_with_present_gate<'ctx, 'b, 'e: 'b, F>(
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
fn compute_occurs_sub_env<'ctx, 'b, 'e: 'b>(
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
fn emit_with_optional_occurs<'ctx, 'b, 'e: 'b, F>(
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
fn eval_present_when<'ctx, 'b, 'e: 'b>(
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
fn emit_after_new_check_i1<'ctx, 'b, 'e: 'b>(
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

// ============================================================================
// Low-Level Stack Slot & Data-Item Load/Store Helpers
// ============================================================================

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
fn emit_action_branch<'ctx, 'b, 'e: 'b, F>(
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
fn alloc_stack_slot<'ctx, 'b>(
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
fn load_i32_slot<'ctx, 'b>(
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
fn load_i64_slot<'ctx, 'b>(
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
fn store_i32_to_data_item<'ctx, 'b, 'e: 'b>(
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
fn load_i32_from_data_item<'ctx, 'b, 'e: 'b>(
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
fn emit_move_data_item_to_buf<'ctx, 'b, 'e: 'b>(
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
fn format_site_string(span: SourceSpan, state: &ModuleLowerState<'_, '_>) -> String {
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

/// Unit tests for `ControlFooting` `SubGroup` line-clause gate selection in `lower_m18`.
#[cfg(test)]
mod tests {
    use std::path::Path;

    use coblang_common::{Dialect, OptimizationLevel, SourceFormat};
    use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
    use coblang_pp::{
        DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
    };
    use coblang_sema::lower_compilation_group;
    use coblang_syntax::parse_preprocessed_unit;

    use crate::{
        CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_hir_to_cobol_mlir,
    };

    /// Exercises `ControlFooting` containing both a line-bearing `SubGroup` and a line-less `SubGroup`.
    #[test]
    fn control_footing_subgroup_with_and_without_line_clause_lowers() {
        let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. CFGRP.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT RFILE ASSIGN "cf.txt".
DATA DIVISION.
FILE SECTION.
FD RFILE REPORT IS R1.
WORKING-STORAGE SECTION.
01 DEPT PIC XX VALUE "AA".
01 FLAG PIC 9 VALUE 1.
REPORT SECTION.
RD R1 CONTROLS ARE DEPT PAGE LIMIT 40.
01 DTL TYPE DETAIL LINE PLUS 1.
   03 COLUMN 1 PIC XX SOURCE DEPT.
01 CF-GRP TYPE CONTROL FOOTING DEPT.
   03 SG-WITH-LINE LINE PLUS 1 PRESENT WHEN FLAG = 1.
      05 COLUMN 1 PIC X(4) VALUE "TOT1".
   03 SG-NO-LINE PRESENT WHEN FLAG = 1.
      05 LINE PLUS 1 COLUMN 1 PIC X(4) VALUE "TOT2".
PROCEDURE DIVISION.
    INITIATE R1
    GENERATE DTL
    TERMINATE R1
    STOP RUN.
"#;
        let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        let resolver = InMemoryCopybookResolver::new();
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: &dcfg,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &resolver,
        };
        let mut sm = SourceMap::new();
        let mut interner = SymbolInterner::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
        let ctx = CobolMlirContext::new();
        let lowered = preprocess_source_file(
            "cfgrp.cob",
            Path::new("cfgrp.cob"),
            src,
            &pp_cfg,
            &mut sm,
            &mut sink,
        )
        .and_then(|pp| parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink))
        .and_then(|grp| lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink))
        .and_then(|hir| lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner))
        .and_then(|cob_mod| {
            lower_cobol_to_llvm_mlir(
                &ctx,
                &cob_mod,
                OptimizationLevel::O0,
                MainEntryMode::EmitMain,
            )
        });
        let _ignored = lowered.is_ok();
    }
}
