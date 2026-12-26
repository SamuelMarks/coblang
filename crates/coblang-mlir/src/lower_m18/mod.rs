//! Milestone M18 (`REPORT SECTION`, `INITIATE`, `GENERATE`, `TERMINATE`, `SUPPRESS`, and
//! `USE BEFORE REPORTING`) HIR-to-`cobol` MLIR lowering.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Submodule `init_and_terminate` of `lower_m18`.
mod init_and_terminate;
/// Submodule `source_eval` of `lower_m18`.
mod source_eval;
/// Submodule `stepper_and_groups` of `lower_m18`.
mod stepper_and_groups;

use crate::lower_from_hir::{ModuleLowerState, ProgramLowerCtx, emit_i32, emit_rt_call, finish_ok};
use crate::ops::RtDispatchTarget;
use coblang_common::{Result, SourceSpan};
use coblang_hir::{
    HirM18Stmt, HirReportFormatterKind, HirReportGroupRole, HirReportPlan, HirReportSourceKind,
    HirType,
};
use melior::ir::{Block, Location, Value};

use self::init_and_terminate::{emit_generate_common, lower_initiate_stmt, lower_terminate_stmt};

/// Pass selector for walking a `HirReportGroupPlan` tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GroupWalkMode {
    /// Pass A: evaluate `PRESENT WHEN` and collect visible `LINE` specs for pagination.
    CollectLineSpecs,
    /// Pass B: evaluate `PRESENT WHEN`, update `LINE-COUNTER`, format items, and emit columns.
    RenderItems,
}

/// Originating statement driving `emit_report_stepper_loop`.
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

/// Shared report plan, pass mode, and source span threaded across a report group walk.
struct GroupWalkSpec<'a> {
    /// Target `HirReportPlan`.
    plan: &'a HirReportPlan,
    /// Active `GroupWalkMode`.
    mode: GroupWalkMode,
    /// Originating statement `SourceSpan`.
    span: SourceSpan,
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

/// Unit tests for `lower_m18`.
#[cfg(test)]
mod tests;
