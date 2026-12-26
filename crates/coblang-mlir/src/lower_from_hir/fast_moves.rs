//! Cohesive `fast_moves` submodule for `lower_from_hir`.

use super::control_flow::{lower_display, lower_divide_remainder, lower_initialize};
use super::decimal_and_divrem::lower_assign_arith;
use super::driver_ext::{is_numeric_cmp_pair, lower_if, lower_return};
use super::fast_edit_display::{prog_has_arith_osvs, prog_has_marker_item};
use super::fast_int_arith::{
    classify_high_op_tag, collect_slice_fast_decimals, lower_alter_stmt, lower_flow_exit_stmt,
    lower_jump_stmt, lower_move, lower_sentence_stmt, lower_set_switch_stmt,
};
use super::place_views::{
    clamp_count_i64, direct_primary_children, eval_odo_dim_checked, eval_scalar_item_as_i64,
};
use super::storage_globals::has_independent_segment_alter;
use super::{
    BodyExecContext, IfStmtSpec, LoopDecimalHoistCollector, ModuleLowerState,
    PendingLoopDecimalWriteback, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_storage_ptr, finish_ok, keep_ok, lower_condition, lower_place_view,
    lower_place_view_ok, lower_stmt_slice_ok, unimpl,
};
use crate::fast_decimal::{
    FastDecimalBlockCache, FastNumericWidth, HoistedLoopDecimalSlot,
    collect_fast_decimal_expr_loads, emit_pack_signed_fast_decimal_value,
    eval_fast_decimal_load_with_sign, try_classify_fast_decimal_cmp,
};
use crate::ops::{CobolLoopOp, CobolPerformRangeOp, CobolYieldOp, RtDispatchTarget};
use crate::opt_fastpath::try_classify_fast_int_cmp_for_target;
use crate::storage_init::build_serialized_table_sort_plan;
use coblang_common::{Result, SourceSpan};
use coblang_diag::SymbolInterner;
use coblang_hir::{
    DynamicOdoPresence, ExceptionCheckMask, HirCondition, HirDataItem, HirExpr, HirLoopKind,
    HirLoopTest, HirOdoSlideMode, HirPlace, HirSortTableSpec, HirStmt, HirType,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::IntegerAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

/// Computes the active runtime byte length of a single occurrence of `item` (handling nested ODO and `odoslide`).
///
/// # Arguments
///
/// * `item` - Target [`HirDataItem`].
/// * `check_mask` - Active [`ExceptionCheckMask`].
/// * `span` - Access site span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if span resolution or subordinate ODO span evaluation fails.
pub(super) fn compute_dynamic_elem_len<'ctx, 'b, 'e: 'b>(
    item: &HirDataItem,
    check_mask: ExceptionCheckMask,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let loc = state.loc_or_unknown(span);
    if !matches!(
        item.ty,
        HirType::Group {
            odo_presence: DynamicOdoPresence::HasDynamicOdo,
            ..
        }
    ) {
        return Ok(emit_i64(
            i64::from(
                item.ty
                    .static_byte_size_for_target(state.pointer_width)
                    .max(1),
            ),
            block,
            prog_ctx,
            state,
            loc,
        ));
    }
    let children = direct_primary_children(item.id, &prog_ctx.prog.data_items);
    let Some(last_child) = children.last().copied() else {
        return Ok(emit_i64(
            i64::from(
                item.ty
                    .static_byte_size_for_target(state.pointer_width)
                    .max(1),
            ),
            block,
            prog_ctx,
            state,
            loc,
        ));
    };

    if prog_ctx.prog.odo_slide == HirOdoSlideMode::SlideOffsets {
        let mut acc = emit_i64(0, block, prog_ctx, state, loc);
        let mut prev_static_end = item.byte_offset.as_u32();
        for child in children {
            let slack = child.byte_offset.as_u32().saturating_sub(prev_static_end);
            if slack > 0 {
                let sv = emit_i64(i64::from(slack), block, prog_ctx, state, loc);
                acc = append_val(block, arith::addi(acc, sv, loc), prog_ctx.fallback_val);
            }
            let c_bytes = keep_ok(
                compute_child_active_span(
                    child,
                    item.dimensions.len(),
                    check_mask,
                    span,
                    block,
                    prog_ctx,
                    state,
                ),
                prog_ctx.fallback_val,
                state,
            );
            acc = append_val(block, arith::addi(acc, c_bytes, loc), prog_ctx.fallback_val);
            prev_static_end = child
                .byte_offset
                .as_u32()
                .saturating_add(child.total_byte_size);
        }
        return Ok(acc);
    }

    let prefix = i64::from(
        last_child
            .byte_offset
            .as_u32()
            .saturating_sub(item.byte_offset.as_u32()),
    );
    let tail_bytes = keep_ok(
        compute_child_active_span(
            last_child,
            item.dimensions.len(),
            check_mask,
            span,
            block,
            prog_ctx,
            state,
        ),
        prog_ctx.fallback_val,
        state,
    );
    if prefix == 0 {
        Ok(tail_bytes)
    } else {
        let pv = emit_i64(prefix, block, prog_ctx, state, loc);
        finish_ok(
            append_val(
                block,
                arith::addi(pv, tail_bytes, loc),
                prog_ctx.fallback_val,
            ),
            state,
        )
    }
}

/// Computes the active byte span contributed by direct child `child` inside a parent of depth `parent_dim_depth`.
///
/// # Arguments
///
/// * `child` - Direct child [`HirDataItem`].
/// * `parent_dim_depth` - Dimension count inherited from parent.
/// * `check_mask` - Active [`ExceptionCheckMask`].
/// * `span` - Access site span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if child element length or ODO count evaluation fails.
pub(super) fn compute_child_active_span<'ctx, 'b, 'e: 'b>(
    child: &HirDataItem,
    parent_dim_depth: usize,
    check_mask: ExceptionCheckMask,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let loc = state.loc_or_unknown(span);
    let elem_len = keep_ok(
        compute_dynamic_elem_len(child, check_mask, span, block, prog_ctx, state),
        prog_ctx.fallback_val,
        state,
    );
    _ = check_mask;
    if let Some(own_dim) = child
        .dimensions
        .last()
        .filter(|_| child.dimensions.len() > parent_dim_depth)
    {
        let child_orig = child
            .name
            .and_then(|sym| state.interner.resolve_original(sym).ok())
            .unwrap_or("?");
        let cnt_val = keep_ok(
            eval_odo_dim_checked(
                (own_dim, child_orig),
                ExceptionCheckMask::NONE,
                span,
                block,
                prog_ctx,
                state,
            ),
            None,
            state,
        )
        .map_or_else(
            || emit_i64(i64::from(own_dim.max), block, prog_ctx, state, loc),
            |raw_odo| clamp_count_i64(raw_odo, own_dim.max, block, prog_ctx, state, loc),
        );
        if prog_ctx.prog.odo_slide == HirOdoSlideMode::FixedOffsets
            && matches!(
                child.ty,
                HirType::Group {
                    odo_presence: DynamicOdoPresence::HasDynamicOdo,
                    ..
                }
            )
        {
            let raw = state.ctx.raw();
            let z64 = emit_i64(0, block, prog_ctx, state, loc);
            let one64 = emit_i64(1, block, prog_ctx, state, loc);
            let stride64 = emit_i64(
                i64::from(own_dim.element_byte_stride),
                block,
                prog_ctx,
                state,
                loc,
            );
            let is_zero = append_val(
                block,
                arith::cmpi(raw, CmpiPredicate::Sle, cnt_val, z64, loc),
                prog_ctx.fallback_val,
            );
            let cnt_minus_one = append_val(
                block,
                arith::subi(cnt_val, one64, loc),
                prog_ctx.fallback_val,
            );
            let prev_bytes = append_val(
                block,
                arith::muli(cnt_minus_one, stride64, loc),
                prog_ctx.fallback_val,
            );
            let non_zero_span = append_val(
                block,
                arith::addi(prev_bytes, elem_len, loc),
                prog_ctx.fallback_val,
            );
            return Ok(append_val(
                block,
                arith::select(is_zero, z64, non_zero_span, loc),
                prog_ctx.fallback_val,
            ));
        }
        return Ok(append_val(
            block,
            arith::muli(cnt_val, elem_len, loc),
            prog_ctx.fallback_val,
        ));
    }
    finish_ok(elem_len, state)
}

/// Computes the signed byte delta (`<= 0`) caused by preceding `OCCURS DEPENDING ON` siblings under `ODOSLIDE`.
///
/// # Arguments
///
/// * `item_opt` - Target [`HirDataItem`], if resolved.
/// * `check_mask` - Active [`ExceptionCheckMask`].
/// * `span` - Access site span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if sibling active byte span evaluation fails.
pub(super) fn compute_slide_offset_delta<'ctx, 'b, 'e: 'b>(
    item_opt: Option<&HirDataItem>,
    check_mask: ExceptionCheckMask,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Option<Value<'ctx, 'b>>> {
    let loc = state.loc_or_unknown(span);
    let mut delta_opt: Option<Value<'ctx, 'b>> = None;
    let mut cur_opt = item_opt;
    for _ in 0..prog_ctx.prog.data_items.len() {
        let Some((cur, parent_id, parent_item)) = cur_opt.and_then(|c| {
            c.parent.and_then(|pid| {
                prog_ctx
                    .prog
                    .data_items
                    .get(pid.as_u32() as usize)
                    .map(|p| (c, pid, p))
            })
        }) else {
            break;
        };
        for sib in direct_primary_children(parent_id, &prog_ctx.prog.data_items) {
            if sib.id.as_u32() >= cur.id.as_u32() {
                break;
            }
            let sib_has_odo = matches!(
                sib.ty,
                HirType::Group {
                    odo_presence: DynamicOdoPresence::HasDynamicOdo,
                    ..
                }
            ) || sib
                .dimensions
                .get(parent_item.dimensions.len()..)
                .unwrap_or(&[])
                .iter()
                .any(|d| d.depending_on.is_some());
            if sib_has_odo {
                let active_bytes = keep_ok(
                    compute_child_active_span(
                        sib,
                        parent_item.dimensions.len(),
                        check_mask,
                        span,
                        block,
                        prog_ctx,
                        state,
                    ),
                    prog_ctx.fallback_val,
                    state,
                );
                let max_bytes =
                    emit_i64(i64::from(sib.total_byte_size), block, prog_ctx, state, loc);
                let diff = append_val(
                    block,
                    arith::subi(active_bytes, max_bytes, loc),
                    prog_ctx.fallback_val,
                );
                delta_opt = Some(delta_opt.map_or(diff, |prev| {
                    append_val(block, arith::addi(prev, diff, loc), prog_ctx.fallback_val)
                }));
            }
        }
        cur_opt = Some(parent_item);
    }
    finish_ok(delta_opt, state)
}

/// Lowers a contiguous slice of [`HirStmt`]s within a single basic block, maintaining a
/// [`FastDecimalBlockCache`] (`LastStoredFastDecimal`) across adjacent fast decimal statements.
///
/// # Arguments
///
/// * `stmts` - Sequential statements inside `block`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if lowering any statement in `stmts` fails.
pub(crate) fn lower_stmt_slice<'ctx, 'b, 'e: 'b>(
    stmts: &[HirStmt],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let mut bb_cache = FastDecimalBlockCache::new();
    for st in stmts {
        lower_stmt_with_cache(st, &mut bb_cache, block, prog_ctx, state)?;
    }
    finish_ok((), state)
}

/// Dispatches lowering for a single [`HirStmt`] without cross-statement SSA caching.
///
/// # Arguments
///
/// * `stmt` - Statement node to lower.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if lowering `stmt` fails.
pub(crate) fn lower_stmt<'ctx, 'b, 'e: 'b>(
    stmt: &HirStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let mut bb_cache = FastDecimalBlockCache::new();
    lower_stmt_with_cache(stmt, &mut bb_cache, block, prog_ctx, state)
}

/// Dispatches lowering for a single [`HirStmt`] using the active [`FastDecimalBlockCache`].
///
/// # Arguments
///
/// * `stmt` - Statement node to lower.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if lowering `stmt` fails.
pub(super) fn lower_stmt_with_cache<'ctx, 'b, 'e: 'b>(
    stmt: &HirStmt,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    if !matches!(
        stmt,
        HirStmt::Move { .. } | HirStmt::AssignArith { .. } | HirStmt::If { .. }
    ) {
        bb_cache.clear();
    }
    match stmt {
        HirStmt::Move { src, dst, span } => {
            lower_move(src, dst, *span, bb_cache, block, prog_ctx, state)
        }
        HirStmt::AssignArith {
            targets: t,
            expr: e,
            on_size_error: se,
            not_on_size_error: nse,
            span: sp,
        } => lower_assign_arith((t, e, *sp), (se, nse), bb_cache, block, prog_ctx, state),
        HirStmt::DivideRemainder(spec) => lower_divide_remainder(spec, block, prog_ctx, state),
        HirStmt::Initialize {
            targets: t,
            filler: f,
            value_mode: vm,
            replacements: reps,
            span: sp,
        } => lower_initialize((t, *f, *vm, *sp), reps, block, prog_ctx, state),
        HirStmt::Display {
            operands: ops,
            device: dev,
            advancing: adv,
            span: sp,
        } => lower_display(ops, (*dev, *adv, *sp), (&[], &[]), block, prog_ctx, state),
        HirStmt::DisplayGuarded {
            operands: ops,
            device: dev,
            advancing: adv,
            on_exception: on_ex,
            not_on_exception: not_ex,
            span: sp,
        } => lower_display(
            ops,
            (*dev, *adv, *sp),
            (on_ex, not_ex),
            block,
            prog_ctx,
            state,
        ),
        HirStmt::If {
            cond,
            then_body,
            else_body,
            span,
        } => lower_if(
            &IfStmtSpec {
                cond,
                then_body,
                else_body,
                span: *span,
            },
            bb_cache,
            block,
            prog_ctx,
            state,
        ),
        HirStmt::Sentence { body, span } => {
            lower_sentence_stmt(body, *span, block, prog_ctx, state)
        }
        HirStmt::PerformRange {
            start_proc: s,
            end_proc: e,
            span,
        } => lower_perform_range(s.as_u32(), e.as_u32(), *span, block, prog_ctx, state),
        HirStmt::Loop {
            kind: k,
            test_before: tb,
            until: u,
            body: b,
            cycle_step: cs,
            span: sp,
        } => lower_loop_stmt((*k, *tb, *sp), u, (b, cs), block, prog_ctx, state),
        HirStmt::FlowExit { kind, span } => {
            lower_flow_exit_stmt(*kind, *span, block, prog_ctx, state)
        }
        HirStmt::Alter { pairs, span } => lower_alter_stmt(pairs, *span, block, state),
        HirStmt::SetSwitch {
            switch_index: idx,
            state: sw,
            span,
        } => lower_set_switch_stmt(*idx, *sw, *span, block, prog_ctx, state),
        HirStmt::Return { mode, code, span } => {
            lower_return(*mode, code.as_ref(), *span, block, prog_ctx, state)
        }
        HirStmt::Jump {
            targets: t,
            depending_on: dep,
            span: sp,
        } => lower_jump_stmt((t, dep.as_ref(), *sp), block, prog_ctx, state),
        _ => lower_m10_or_m11_stmt(stmt, block, prog_ctx, state),
    }
}

/// Dispatches `CALL`/`CANCEL`, table `SORT`, Communications Module, M10 string/environment, and M11 pointer verbs.
///
/// # Arguments
///
/// * `stmt` - HIR statement variant.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if lowering the statement fails.
pub(super) fn lower_m10_or_m11_stmt<'ctx, 'b, 'e: 'b>(
    stmt: &HirStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    use crate::lower_m10::{
        lower_accept_stmt, lower_display_env_stmt, lower_inspect_stmt, lower_string_stmt,
        lower_unstring_stmt,
    };
    match stmt {
        HirStmt::Call(spec) => crate::lower_m11::lower_m11_call_stmt(spec, block, prog_ctx, state),
        HirStmt::Cancel { targets, span } => {
            crate::lower_m11::lower_m11_cancel_stmt(targets, *span, block, prog_ctx, state)
        }
        HirStmt::SortTable(spec) => lower_sort_table_stmt(spec, block, prog_ctx, state),
        HirStmt::Comm(spec) => crate::lower_comm::lower_comm_stmt(spec, block, prog_ctx, state),
        HirStmt::DisplayEnv {
            operands: ops,
            target: tgt,
            span: sp,
        } => lower_display_env_stmt(ops, *tgt, *sp, block, prog_ctx, state),
        HirStmt::Accept(spec) => lower_accept_stmt(spec, block, prog_ctx, state),
        HirStmt::StringVerb(spec) => lower_string_stmt(spec, block, prog_ctx, state),
        HirStmt::Unstring(spec) => lower_unstring_stmt(spec, block, prog_ctx, state),
        HirStmt::Inspect(spec) => lower_inspect_stmt(spec, block, prog_ctx, state),
        HirStmt::SetPointer(spec) => {
            crate::lower_m11::lower_set_pointer_stmt(spec, block, prog_ctx, state)
        }
        HirStmt::Allocate(spec) => {
            crate::lower_m11::lower_allocate_stmt(spec, block, prog_ctx, state)
        }
        HirStmt::Free { targets, span } => {
            crate::lower_m11::lower_free_stmt(targets, *span, block, prog_ctx, state)
        }
        _ => lower_file_or_milestone_stmt(stmt, block, prog_ctx, state),
    }
}

/// Dispatches M13–M20 file I/O, sort/merge, report, screen, XML/JSON/OO, and exception statements.
///
/// # Arguments
///
/// * `stmt` - HIR statement variant.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if subsystem statement lowering fails or encounters an unimplemented verb.
pub(super) fn lower_file_or_milestone_stmt<'ctx, 'b, 'e: 'b>(
    stmt: &HirStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    match stmt {
        HirStmt::FileOpen(spec) => crate::lower_m14::lower_file_open(spec, block, prog_ctx, state),
        HirStmt::FileClose(spec) => {
            crate::lower_m14::lower_file_close(spec, block, prog_ctx, state)
        }
        HirStmt::FileRead(spec) => crate::lower_m14::lower_file_read(spec, block, prog_ctx, state),
        HirStmt::FileWrite(spec) => {
            crate::lower_m14::lower_file_write(spec, block, prog_ctx, state)
        }
        HirStmt::FileRewrite(spec) => {
            crate::lower_m14::lower_file_rewrite(spec, block, prog_ctx, state)
        }
        HirStmt::FileDelete(spec) => {
            crate::lower_m14::lower_file_delete(spec, block, prog_ctx, state)
        }
        HirStmt::FileDeletePhysical(spec) => {
            crate::lower_m14::lower_file_delete_physical(spec, block, prog_ctx, state)
        }
        HirStmt::FileStart(spec) => {
            crate::lower_m14::lower_file_start(spec, block, prog_ctx, state)
        }
        HirStmt::FileUnlock(spec) => {
            crate::lower_m14::lower_file_unlock(spec, block, prog_ctx, state)
        }
        HirStmt::SortFile(spec) => crate::lower_m16::lower_sort_file(spec, block, prog_ctx, state),
        HirStmt::MergeFile(spec) => {
            crate::lower_m16::lower_merge_file(spec, block, prog_ctx, state)
        }
        HirStmt::ReleaseRecord(spec) => {
            crate::lower_m16::lower_release_record(spec, block, prog_ctx, state)
        }
        HirStmt::ReturnRecord(spec) => {
            crate::lower_m16::lower_return_record(spec, block, prog_ctx, state)
        }
        HirStmt::M18(m18) => crate::lower_m18::lower_m18_stmt(m18, block, prog_ctx, state),
        HirStmt::M19(m19) => crate::lower_m19::lower_m19_stmt(m19, block, prog_ctx, state),
        HirStmt::M20(m20) => crate::lower_m20::lower_m20_stmt(m20, block, prog_ctx, state),
        HirStmt::SetTurn(spec) => {
            crate::lower_m13::lower_set_turn_stmt(spec, block, prog_ctx, state)
        }
        HirStmt::SetLastExceptionOff { span } => {
            crate::lower_m13::lower_set_last_exception_off(*span, block, prog_ctx, state)
        }
        HirStmt::CheckException(spec) => {
            let m13_unit = state.m13_units.get(&prog_ctx.prog.id).copied();
            crate::lower_m13::lower_check_exception_stmt(spec, m13_unit, block, prog_ctx, state)
        }
        HirStmt::DebugTrace(spec) => {
            let m13_unit = state.m13_units.get(&prog_ctx.prog.id).copied();
            crate::lower_m13::lower_debug_trace_stmt(spec, m13_unit, block, prog_ctx, state)
        }
        HirStmt::Raise(r) => crate::lower_m13::lower_raise_stmt(r, block, prog_ctx, state),
        HirStmt::Resume(r) => crate::lower_m13::lower_resume_stmt(r, block, prog_ctx, state),
        HirStmt::HighLevelOp { verb, span, .. } => lower_unimpl_high_op(*verb, *span, state),
        _ => finish_ok((), state),
    }
}

/// Lowers `HirStmt::SortTable` into `cobol.rt_dispatch` calling `@coblang_rt_sort_table`.
///
/// # Arguments
///
/// * `spec` - Resolved [`HirSortTableSpec`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if table view lowering, ODO checking, or `SortTable` dispatch fails.
pub(super) fn lower_sort_table_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirSortTableSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let pv = lower_place_view_ok(&spec.table, block, prog_ctx, state);
    let hir_item = prog_ctx
        .prog
        .data_items
        .get(spec.table.item.as_u32() as usize);
    if let Some(own_dim) = hir_item.and_then(|it| it.dimensions.last()) {
        let tbl_orig = hir_item
            .and_then(|it| it.name)
            .and_then(|sym| state.interner.resolve_original(sym).ok())
            .unwrap_or("?");
        let _ignored = keep_ok(
            eval_odo_dim_checked(
                (own_dim, tbl_orig),
                spec.table.check_mask,
                spec.span,
                block,
                prog_ctx,
                state,
            ),
            None,
            state,
        );
    }
    let count_val = if let Some(odo_id) = spec.count_odo {
        let raw_odo = keep_ok(
            eval_scalar_item_as_i64(odo_id, spec.span, block, prog_ctx, state),
            prog_ctx.fallback_val,
            state,
        );
        clamp_count_i64(raw_odo, spec.max_count, block, prog_ctx, state, loc)
    } else {
        emit_i64(i64::from(spec.max_count), block, prog_ctx, state, loc)
    };
    let buf_cap = i64::from(spec.max_count).saturating_mul(i64::from(spec.stride.max(1)));
    let buf_cap_val = emit_i64(buf_cap, block, prog_ctx, state, loc);
    let plan_bytes = build_serialized_table_sort_plan(spec, prog_ctx.prog);
    let (plan_ptr, plan_len) = emit_const_slice(&plan_bytes, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::SortTable,
        &[pv.ptr, buf_cap_val, count_val, plan_ptr, plan_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Returns [`coblang_common::CoblangError::UnimplementedFeature`] for an unlowered [`HirStmt::HighLevelOp`].
///
/// # Arguments
///
/// * `verb` - Interned verb symbol.
/// * `span` - Statement source span.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Always returns [`coblang_common::CoblangError::UnimplementedFeature`] tagged for `verb`.
pub(super) fn lower_unimpl_high_op(
    verb: coblang_common::SymbolId,
    span: SourceSpan,
    state: &ModuleLowerState<'_, '_>,
) -> Result<()> {
    let vname = state.interner.resolve_canonical(verb).unwrap_or("HIGH-OP");
    Err(unimpl(
        classify_high_op_tag(vname),
        format!("verb `{vname}`"),
        state.source_map,
        span,
    ))
}

/// Emits a `CobolPerformRangeOp` invoking paragraph indices `start_proc..=end_proc`.
///
/// # Arguments
///
/// * `start_proc` - First procedure index in range.
/// * `end_proc` - Inclusive last procedure index in range.
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if `cobol.perform_range` or debug/segment helper emission fails.
pub(super) fn lower_perform_range<'ctx, 'b, 'e: 'b>(
    start_proc: u32,
    end_proc: u32,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    if state
        .m13_units
        .get(&prog_ctx.prog.id)
        .is_some_and(|u| u.debugging_mode == coblang_hir::HirDebugCompileMode::WithDebuggingMode)
    {
        let one_32 = emit_i32(1, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M13DebugSetSuppress,
            &[one_32],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    let op = crate::ops::unwrap_built_op(
        CobolPerformRangeOp {
            start_proc,
            end_proc,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = block.append_operation(op);
    if has_independent_segment_alter(prog_ctx.prog, prog_ctx.alterable_procs) {
        let origin_seg = match prog_ctx.body_ctx {
            BodyExecContext::Paragraph { pid, .. } => prog_ctx
                .prog
                .procedures
                .get(pid as usize)
                .map_or(0, |p| p.segment_priority),
            BodyExecContext::ProgramEntry | BodyExecContext::EntryHelper => 0,
        };
        let target_seg = prog_ctx
            .prog
            .procedures
            .get(start_proc as usize)
            .map_or(0, |p| p.segment_priority);
        if origin_seg < 50 || target_seg < prog_ctx.prog.segment_limit {
            let seg_sym = format!("__cobol_active_seg_{}", prog_ctx.canon_sym);
            let seg_ptr = emit_storage_ptr(&seg_sym, 0, 4, block, prog_ctx, state, loc);
            let seg_val = emit_i32(i32::from(origin_seg), block, prog_ctx, state, loc);
            let _ignored = block.append_operation(llvm::store(
                state.ctx.raw(),
                seg_val,
                seg_ptr,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
    }
    finish_ok((), state)
}

/// Lowers structured `PERFORM` loops (`TIMES`, `UNTIL`, `VARYING ... AFTER ...`) into `CobolLoopOp`.
///
/// # Arguments
///
/// * `modes` - `(HirLoopKind, HirLoopTest, SourceSpan)` loop tier, test placement, and span.
/// * `until` - Termination condition.
/// * `slices` - `(body, cycle_step)` statement slices.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if condition, body, step, or `cobol.loop` construction fails.
pub(super) fn lower_loop_stmt<'ctx, 'b, 'e: 'b>(
    modes: (HirLoopKind, HirLoopTest, SourceSpan),
    until: &HirCondition,
    slices: (&[HirStmt], &[HirStmt]),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let (kind, test_before, span) = modes;
    let (body, cycle_step) = slices;
    let loc = state.loc_or_unknown(span);
    let hoisted_owner =
        setup_hoisted_loop_decimals(until, body, cycle_step, block, prog_ctx, state, loc);

    let cond_region = Region::new();
    let cond_blk = cond_region.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    let cond_val = keep_ok(
        lower_condition(until, span, &cond_blk, prog_ctx, state),
        prog_ctx.fallback_val,
        state,
    );
    let _ignored = cond_blk.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp {
            value: Some(cond_val),
        }
        .build(state.ctx, loc),
        loc,
    ));

    let body_region = Region::new();
    let body_blk = body_region.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    lower_stmt_slice_ok(body, &body_blk, prog_ctx, state);
    let _ignored = body_blk.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp { value: None }.build(state.ctx, loc),
        loc,
    ));

    let step_region = Region::new();
    let step_blk = step_region.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    lower_stmt_slice_ok(cycle_step, &step_blk, prog_ctx, state);
    state.last_emitted_stmt_trace = None;
    let _ignored = step_blk.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp { value: None }.build(state.ctx, loc),
        loc,
    ));

    let loop_kind = match kind {
        HirLoopKind::UserPerform => "user_perform",
        HirLoopKind::InternalAfterTier => "after_tier",
    };
    let test_pos = match test_before {
        HirLoopTest::Before => "before",
        HirLoopTest::After => "after",
    };
    let op = crate::ops::unwrap_built_op(
        CobolLoopOp {
            loop_kind,
            test_pos,
            cond_region,
            body_region,
            step_region,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = block.append_operation(op);
    if let Some(hoisted_stores) = hoisted_owner.as_deref() {
        flush_hoisted_loop_decimals(hoisted_stores, block, prog_ctx, state, loc);
    }
    finish_ok((), state)
}

/// Unpacks eligible non-aliased scalar `COMP-3` / `ZonedDecimal` items into entry-block `alloca`s
/// before a pure `PERFORM` loop so LLVM `SROA` promotes loop accumulators into SSA registers.
///
/// # Arguments
///
/// * `until` - Loop termination condition.
/// * `body` - Loop body statement slice.
/// * `cycle_step` - Loop step statement slice.
/// * `block` - Enclosing pre-loop block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Loop source location.
pub(super) fn setup_hoisted_loop_decimals<'a, 'ctx, 'b, 'e: 'b>(
    until: &'a HirCondition,
    body: &'a [HirStmt],
    cycle_step: &'a [HirStmt],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Option<Vec<PendingLoopDecimalWriteback<'a, 'ctx, 'e>>> {
    let eligible = prog_ctx.hoisted_loop_decimals.borrow().is_empty()
        && !prog_ctx.has_ec_tracking
        && !prog_has_arith_osvs(prog_ctx.prog, state.interner)
        && !prog_has_marker_item(prog_ctx.prog, state.interner, "__COBLANG_GNU_DEBUG_NUMERIC")
        && !prog_has_marker_item(prog_ctx.prog, state.interner, "__COBLANG_NO_FAST_COMPARE");
    if !eligible {
        return None;
    }
    let mut collector = LoopDecimalHoistCollector::default();
    let is_pure = collect_cond_fast_decimals(until, prog_ctx, state.interner, &mut collector)
        && collect_slice_fast_decimals(body, prog_ctx, state.interner, &mut collector)
        && collect_slice_fast_decimals(cycle_step, prog_ctx, state.interner, &mut collector);
    for (&id, &(pl, st_kind, sc)) in &collector.stores {
        let (lk, md) = st_kind.to_load_kind_and_digits();
        let _ignored = collector.loads.entry(id).or_insert((pl, lk, sc, md));
    }
    for pinned_id in &collector.subscript_items {
        let _ignored = collector.loads.remove(pinned_id);
        let _ignored = collector.stores.remove(pinned_id);
    }
    if !is_pure || collector.has_opaque_subscript || collector.loads.is_empty() {
        return None;
    }

    let raw = state.ctx.raw();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let zero_i1 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    let mut writebacks = Vec::new();
    for (&id, &(place, lk, scale, max_digits)) in &collector.loads {
        let width = if max_digits <= 18 {
            FastNumericWidth::Bits64
        } else {
            FastNumericWidth::Bits128
        };
        let slot_ty: Type<'ctx> = IntegerType::new(raw, width.bit_width()).into();
        let val_slot = crate::lower_m11::emit_entry_seed_alloca(1, slot_ty, prog_ctx, state, loc);
        let neg_slot = crate::lower_m11::emit_entry_seed_alloca(1, i1_ty, prog_ctx, state, loc);
        let (init_val, init_neg) =
            eval_fast_decimal_load_with_sign(place, lk, width, block, prog_ctx, state, loc)
                .unwrap_or((prog_ctx.fallback_val, zero_i1));
        let _ignored = block.append_operation(llvm::store(
            raw,
            init_val,
            val_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let _ignored = block.append_operation(llvm::store(
            raw,
            init_neg,
            neg_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let d_slot = crate::lower_m11::emit_entry_seed_alloca(1, i1_ty, prog_ctx, state, loc);
        let _ignored = block.append_operation(llvm::store(
            raw,
            zero_i1,
            d_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        if let Some(&(dst_place, dst_kind, _)) = collector.stores.get(&id) {
            writebacks.push(PendingLoopDecimalWriteback {
                dst_place,
                dst_kind,
                val_slot,
                neg_slot,
                dirty_slot: d_slot,
            });
        }
        let _ignored = prog_ctx.hoisted_loop_decimals.borrow_mut().insert(
            id,
            HoistedLoopDecimalSlot {
                val_slot,
                neg_slot,
                dirty_slot: d_slot,
                width,
                scale,
            },
        );
    }
    Some(writebacks)
}

/// Clears active loop-hoisted decimal slots and packs dirty modified scalars back to storage on loop exit.
///
/// # Arguments
///
/// * `writebacks` - Dirty-tracked scalar writebacks prepared before the loop.
/// * `block` - Post-loop insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Loop source location.
pub(super) fn flush_hoisted_loop_decimals<'ctx, 'b, 'e: 'b>(
    writebacks: &[PendingLoopDecimalWriteback<'_, 'ctx, 'e>],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    prog_ctx.hoisted_loop_decimals.borrow_mut().clear();
    let raw = state.ctx.raw();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    for wb in writebacks {
        let is_dirty = append_val(
            block,
            llvm::load(
                raw,
                wb.dirty_slot,
                i1_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        );
        let store_ty: Type<'ctx> =
            IntegerType::new(raw, wb.dst_kind.stored_width().bit_width()).into();
        let then_reg = Region::new();
        let then_blk = then_reg.append_block(Block::new(&[]));
        let final_val = append_val(
            &then_blk,
            llvm::load(
                raw,
                wb.val_slot,
                store_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        );
        let final_neg = append_val(
            &then_blk,
            llvm::load(raw, wb.neg_slot, i1_ty, loc, llvm::LoadStoreOptions::new()),
            prog_ctx.fallback_val,
        );
        let dst_ptr = lower_place_view(wb.dst_place, &then_blk, prog_ctx, state)
            .map_or(prog_ctx.fallback_val, |v| v.ptr);
        emit_pack_signed_fast_decimal_value(
            (final_val, final_neg),
            wb.dst_kind,
            dst_ptr,
            &then_blk,
            prog_ctx,
            state,
            loc,
        );
        let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));
        let else_reg = Region::new();
        let else_blk = else_reg.append_block(Block::new(&[]));
        let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
        let _ignored = block.append_operation(scf::r#if(is_dirty, &[], then_reg, else_reg, loc));
    }
}

impl LoopDecimalHoistCollector<'_> {
    /// Records every `DataItemId` read inside `place.subscripts`.
    ///
    /// # Arguments
    ///
    /// * `place` - Inspected [`HirPlace`].
    pub(super) fn record_place(&mut self, place: &HirPlace) {
        for (sub, _) in &place.subscripts {
            self.record_expr(sub, true);
        }
    }

    /// Walks `expr`, pinning [`HirPlace`] items when `in_subscript` is `true` and flagging opaque calls.
    ///
    /// # Arguments
    ///
    /// * `expr` - Inspected [`HirExpr`].
    /// * `in_subscript` - `true` when `expr` occurs inside a `HirPlace::subscripts` expression.
    pub(super) fn record_expr(&mut self, expr: &HirExpr, in_subscript: bool) {
        match expr {
            HirExpr::Place(pl) => {
                if in_subscript {
                    let _ignored = self.subscript_items.insert(pl.item);
                }
                self.record_place(pl);
            }
            HirExpr::Const { .. } => {}
            HirExpr::Neg(inner) => self.record_expr(inner, in_subscript),
            HirExpr::Binary { lhs, rhs, .. } => {
                self.record_expr(lhs, in_subscript);
                self.record_expr(rhs, in_subscript);
            }
            _ => {
                if in_subscript {
                    self.has_opaque_subscript = true;
                }
            }
        }
    }
}

/// Verifies `cond` lowers purely via inline `fast_int` or `fast_decimal` comparisons, collecting scalar decimal loads.
///
/// # Arguments
///
/// * `cond` - Candidate [`HirCondition`].
/// * `prog_ctx` - Program lowering context.
/// * `interner` - Symbol interner.
/// * `collector` - Loop scalar and subscript access collector.
pub(super) fn collect_cond_fast_decimals<'a>(
    cond: &'a HirCondition,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    interner: &SymbolInterner,
    collector: &mut LoopDecimalHoistCollector<'a>,
) -> bool {
    match cond {
        HirCondition::BoolConst(_) => true,
        HirCondition::Compare { lhs, rhs, .. } => {
            if !is_numeric_cmp_pair(lhs, rhs) {
                return false;
            }
            collector.record_expr(lhs, false);
            collector.record_expr(rhs, false);
            if try_classify_fast_int_cmp_for_target(lhs, rhs, interner, prog_ctx.pointer_width)
                .is_some()
            {
                return true;
            }
            let Some(plan) = try_classify_fast_decimal_cmp(lhs, rhs, prog_ctx.prog, interner)
            else {
                return false;
            };
            collect_fast_decimal_expr_loads(
                &plan.lhs,
                &prog_ctx.non_aliased_fast_items,
                &mut collector.loads,
            );
            collect_fast_decimal_expr_loads(
                &plan.rhs,
                &prog_ctx.non_aliased_fast_items,
                &mut collector.loads,
            );
            true
        }
        HirCondition::Not(inner) => {
            collect_cond_fast_decimals(inner, prog_ctx, interner, collector)
        }
        HirCondition::And(a, b) | HirCondition::Or(a, b) => {
            collect_cond_fast_decimals(a, prog_ctx, interner, collector)
                && collect_cond_fast_decimals(b, prog_ctx, interner, collector)
        }
        _ => false,
    }
}
