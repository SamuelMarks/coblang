//! Cohesive `fast_int_arith` submodule for `lower_from_hir`.

use super::decimal_and_divrem::emit_fast_int_arith;
use super::driver_ext::try_lower_fast_numeric_edited_move;
use super::fast_edit_display::{classify_inplace_add_sub_policy, prog_has_marker_item};
use super::fast_moves::collect_cond_fast_decimals;
use super::{
    BodyExecContext, FastMoveOutcome, FastScalarMoveProbe, LoopDecimalHoistCollector,
    LoweredPlaceView, ModuleLowerState, PreparedOdoMoveArgs, ProgramLowerCtx, RuntimeMoveTailSpec,
    append_val, emit_const_slice, emit_decimal_expr, emit_i32, emit_i64, emit_rt_call,
    emit_spec_slice, eval_expr_as_i64_ok, finish_ok, keep_ok, keep_unit, lower_move_source_args,
    lower_move_source_args_ok, lower_place_view, lower_place_view_ok, lower_stmt_slice_ok,
};
use crate::fast_decimal::{
    FastDecimalArithEmitSpec, FastDecimalBlockCache, collect_fast_decimal_plan_accesses,
    emit_fast_decimal_arith, try_classify_fast_decimal_arith,
};
use crate::ops::{
    CobolAlterOp, CobolFlowExitOp, CobolGotoOp, CobolInitOp, CobolMoveOp, CobolSentenceOp,
    CobolYieldOp, InitPolicy, MoveEncodingKind, RtDispatchTarget,
};
use crate::opt_fastpath::{
    FastAlphaSource, FastMovePlan, try_classify_fast_int_arith_for_target,
    try_classify_fast_int_move_for_target, try_classify_fast_move,
};
use crate::storage_init::make_runtime_field_spec;
use coblang_common::{DataItemId, FeatureTag, LevelNumber, Result, SourceSpan};
use coblang_diag::SymbolInterner;
use coblang_hir::{
    DataCategory, DynamicOdoPresence, ExceptionCheckMask, HirConstValue, HirDataItem, HirExpr,
    HirFlowExitKind, HirOdoSlideMode, HirPlace, HirProgram, HirRounding, HirStmt, HirTruthValue,
    HirType,
};
use coblang_rt_core::field_ops::{NegZeroPolicy, RuntimeMoveSourceKind};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, scf};
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike};
use std::collections::BTreeSet;

/// Verifies every statement in `stmts` lowers purely via inline `fast_int`/`fast_decimal` arithmetic or structured control flow.
///
/// # Arguments
///
/// * `stmts` - Statement slice to inspect.
/// * `prog_ctx` - Program lowering context.
/// * `interner` - Symbol interner.
/// * `collector` - Loop scalar and subscript access collector.
pub(super) fn collect_slice_fast_decimals<'a>(
    stmts: &'a [HirStmt],
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    interner: &SymbolInterner,
    collector: &mut LoopDecimalHoistCollector<'a>,
) -> bool {
    stmts
        .iter()
        .all(|st| collect_stmt_fast_decimals(st, prog_ctx, interner, collector))
}

/// Verifies a single [`HirStmt`] is pure for loop decimal hoisting, recording scalar decimal reads and writes.
///
/// # Arguments
///
/// * `stmt` - Candidate [`HirStmt`].
/// * `prog_ctx` - Program lowering context.
/// * `interner` - Symbol interner.
/// * `collector` - Loop scalar and subscript access collector.
pub(super) fn collect_stmt_fast_decimals<'a>(
    stmt: &'a HirStmt,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    interner: &SymbolInterner,
    collector: &mut LoopDecimalHoistCollector<'a>,
) -> bool {
    match stmt {
        HirStmt::FlowExit {
            kind: HirFlowExitKind::ExitPerformBreak | HirFlowExitKind::ExitPerformCycle,
            ..
        } => true,
        HirStmt::If {
            cond,
            then_body,
            else_body,
            ..
        } => {
            collect_cond_fast_decimals(cond, prog_ctx, interner, collector)
                && collect_slice_fast_decimals(then_body, prog_ctx, interner, collector)
                && collect_slice_fast_decimals(else_body, prog_ctx, interner, collector)
        }
        HirStmt::Loop {
            until,
            body,
            cycle_step,
            ..
        } => {
            collect_cond_fast_decimals(until, prog_ctx, interner, collector)
                && collect_slice_fast_decimals(body, prog_ctx, interner, collector)
                && collect_slice_fast_decimals(cycle_step, prog_ctx, interner, collector)
        }
        HirStmt::Move { src, dst, .. } => {
            if dst.check_mask.contains(ExceptionCheckMask::MOVE_IBM) {
                return false;
            }
            collector.record_place(dst);
            collector.record_expr(src, false);
            if try_classify_fast_int_move_for_target(dst, src, interner, prog_ctx.pointer_width)
                .is_some()
            {
                return true;
            }
            let Some(plan) = try_classify_fast_decimal_arith(
                dst,
                HirRounding::Truncate,
                src,
                prog_ctx.prog,
                interner,
            ) else {
                return false;
            };
            collect_fast_decimal_plan_accesses(
                &plan,
                &prog_ctx.non_aliased_fast_items,
                &mut collector.loads,
                &mut collector.stores,
            );
            true
        }
        HirStmt::AssignArith {
            targets,
            expr,
            on_size_error,
            not_on_size_error,
            ..
        } => collect_assign_arith_fast_decimals(
            targets,
            expr,
            on_size_error,
            not_on_size_error,
            prog_ctx,
            interner,
            collector,
        ),
        _ => false,
    }
}

/// Verifies a `HirStmt::AssignArith` node is pure for loop decimal hoisting and records accesses.
///
/// # Arguments
///
/// * `targets` - Target `(HirPlace, HirRounding)` pairs.
/// * `expr` - Right-hand arithmetic [`HirExpr`].
/// * `on_size_error` - `ON SIZE ERROR` handler statements.
/// * `not_on_size_error` - `NOT ON SIZE ERROR` handler statements.
/// * `prog_ctx` - Program lowering context.
/// * `interner` - Symbol interner.
/// * `collector` - Loop scalar and subscript access collector.
pub(super) fn collect_assign_arith_fast_decimals<'a>(
    targets: &'a [(HirPlace, HirRounding)],
    expr: &'a HirExpr,
    on_size_error: &'a [HirStmt],
    not_on_size_error: &'a [HirStmt],
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    interner: &SymbolInterner,
    collector: &mut LoopDecimalHoistCollector<'a>,
) -> bool {
    collector.record_expr(expr, false);
    for (pl, _) in targets {
        collector.record_place(pl);
    }
    if try_classify_fast_int_arith_for_target(targets, expr, interner, prog_ctx.pointer_width)
        .is_some()
    {
        return collect_slice_fast_decimals(on_size_error, prog_ctx, interner, collector)
            && collect_slice_fast_decimals(not_on_size_error, prog_ctx, interner, collector);
    }
    let has_se = !on_size_error.is_empty() || !not_on_size_error.is_empty();
    let [(dst_pl, rnd)] = targets else {
        return false;
    };
    if classify_inplace_add_sub_policy(dst_pl, *rnd, has_se, expr)
        == NegZeroPolicy::PackedIntByteCapacity
    {
        return false;
    }
    let Some(plan) = try_classify_fast_decimal_arith(dst_pl, *rnd, expr, prog_ctx.prog, interner)
    else {
        return false;
    };
    collect_fast_decimal_plan_accesses(
        &plan,
        &prog_ctx.non_aliased_fast_items,
        &mut collector.loads,
        &mut collector.stores,
    );
    collect_slice_fast_decimals(on_size_error, prog_ctx, interner, collector)
        && collect_slice_fast_decimals(not_on_size_error, prog_ctx, interner, collector)
}

/// Lowers `HirStmt::Sentence` into a `CobolSentenceOp` anchoring `NEXT SENTENCE` jumps.
///
/// # Arguments
///
/// * `body` - Statements inside the period-terminated sentence.
/// * `span` - Sentence span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if sentence body lowering or `cobol.sentence` construction fails.
pub(super) fn lower_sentence_stmt<'ctx, 'b, 'e: 'b>(
    body: &[HirStmt],
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let body_region = Region::new();
    let body_blk = body_region.append_block(Block::new(&[]));
    lower_stmt_slice_ok(body, &body_blk, prog_ctx, state);
    let _ignored = body_blk.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp { value: None }.build(state.ctx, loc),
        loc,
    ));
    let op =
        crate::ops::unwrap_built_op(CobolSentenceOp { body_region }.build(state.ctx, loc), loc);
    let _ignored = block.append_operation(op);
    finish_ok((), state)
}

/// Lowers `EXIT PARAGRAPH`, `EXIT SECTION`, `EXIT PERFORM [CYCLE]`, and `NEXT SENTENCE` into `CobolFlowExitOp`.
///
/// # Arguments
///
/// * `kind` - [`HirFlowExitKind`] variant.
/// * `span` - Statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if `cobol.flow_exit` construction fails.
pub(super) fn lower_flow_exit_stmt<'ctx>(
    kind: HirFlowExitKind,
    span: SourceSpan,
    block: &Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, '_>,
    state: &ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let exit_kind = match kind {
        HirFlowExitKind::ExitParagraph => "paragraph",
        HirFlowExitKind::ExitSection => "section",
        HirFlowExitKind::ExitPerformBreak => "perform_break",
        HirFlowExitKind::ExitPerformCycle => "perform_cycle",
        HirFlowExitKind::NextSentence => "next_sentence",
    };
    let section_end = match prog_ctx.body_ctx {
        BodyExecContext::Paragraph { section_end, .. } => section_end,
        BodyExecContext::ProgramEntry | BodyExecContext::EntryHelper => 0,
    };
    let op = crate::ops::unwrap_built_op(
        CobolFlowExitOp {
            exit_kind,
            section_end,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = block.append_operation(op);
    finish_ok((), state)
}

/// Lowers `ALTER` `(from_proc, to_proc)` pairs into `CobolAlterOp` operations.
///
/// # Arguments
///
/// * `pairs` - `(from_proc, to_proc)` pairs.
/// * `span` - Statement span.
/// * `block` - Target insertion block.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if `cobol.alter` construction fails.
pub(super) fn lower_alter_stmt<'ctx>(
    pairs: &[(coblang_common::ProcedureId, coblang_common::ProcedureId)],
    span: SourceSpan,
    block: &Block<'ctx>,
    state: &ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    for (p1, p2) in pairs {
        let op = crate::ops::unwrap_built_op(
            CobolAlterOp {
                altered_para: p1.as_u32(),
                new_target: p2.as_u32(),
            }
            .build(state.ctx, loc),
            loc,
        );
        let _ignored = block.append_operation(op);
    }
    finish_ok((), state)
}

/// Lowers `SET switch-mnemonic TO {ON | OFF}` via `coblang_rt_set_switch`.
///
/// # Arguments
///
/// * `switch_index` - Zero-based switch index (`0..=36`).
/// * `sw_state` - Desired truth state.
/// * `span` - Statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if emitting the `SetSwitch` runtime dispatch fails.
pub(super) fn lower_set_switch_stmt<'ctx, 'b, 'e: 'b>(
    switch_index: u8,
    sw_state: HirTruthValue,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let idx_v = emit_i32(i32::from(switch_index), block, prog_ctx, state, loc);
    let st_v = emit_i32(
        match sw_state {
            HirTruthValue::True => 1,
            HirTruthValue::False => 0,
        },
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::SetSwitch,
        &[idx_v, st_v],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Lowers static `GO TO`, `GO TO ... DEPENDING ON`, and `ALTER`able `GO TO` into `CobolGotoOp`.
///
/// # Arguments
///
/// * `jump` - `(targets, depending_on, span)` tuple.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if `DEPENDING ON` evaluation or `cobol.goto` construction fails.
pub(super) fn lower_jump_stmt<'ctx, 'b, 'e: 'b>(
    jump: (&[coblang_common::ProcedureId], Option<&HirExpr>, SourceSpan),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let (targets, depending_on, span) = jump;
    let loc = state.loc_or_unknown(span);
    let target_ids: Vec<i32> = targets
        .iter()
        .map(|t| i32::try_from(t.as_u32()).unwrap_or(0))
        .collect();
    let selector = if let Some(dep_expr) = depending_on {
        let sel_64 = eval_expr_as_i64_ok(dep_expr, block, prog_ctx, state);
        let i32_ty = IntegerType::new(state.ctx.raw(), 32).into();
        Some(append_val(
            block,
            arith::trunci(sel_64, i32_ty, loc),
            prog_ctx.fallback_val,
        ))
    } else {
        None
    };
    let alter_sym = if depending_on.is_none()
        && let BodyExecContext::Paragraph { pid, .. } = prog_ctx.body_ctx
        && prog_ctx.alterable_procs.contains_key(&pid)
    {
        format!("__cobol_alter_{}_{pid}", prog_ctx.canon_sym)
    } else {
        String::new()
    };
    if state
        .m13_units
        .get(&prog_ctx.prog.id)
        .is_some_and(|u| u.debugging_mode == coblang_hir::HirDebugCompileMode::WithDebuggingMode)
    {
        let two_32 = emit_i32(2, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M13DebugSetSuppress,
            &[two_32],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    let op = crate::ops::unwrap_built_op(
        CobolGotoOp {
            targets: &target_ids,
            alter_slot_sym: &alter_sym,
            selector,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = block.append_operation(op);
    finish_ok((), state)
}

/// Maps an unlowered `HighLevelOp` verb name to its primary [`FeatureTag`].
///
/// # Arguments
///
/// * `verb` - Canonical uppercase COBOL verb spelling.
pub(super) fn classify_high_op_tag(verb: &str) -> FeatureTag {
    match verb {
        "ACCEPT-SCREEN" => FeatureTag::FeatureScreen,
        "SEARCH" => FeatureTag::FeatureSearchSortTable,
        "SORT" | "MERGE" | "RELEASE" | "RETURN" => FeatureTag::FeatureSortMerge,
        "OPEN" | "CLOSE" | "READ" | "WRITE" | "REWRITE" | "DELETE" | "START" | "UNLOCK"
        | "COMMIT" | "ROLLBACK" => FeatureTag::FeatureFileSeq,
        "INITIATE" | "GENERATE" | "TERMINATE" | "SUPPRESS" => FeatureTag::FeatureReportWriter,
        "ALLOCATE" | "FREE" => FeatureTag::FeatureAllocateBased,
        "INVOKE" => FeatureTag::FeatureOo,
        "XML" | "JSON" => FeatureTag::FeatureXmlJson,
        "RAISE" | "RESUME" => FeatureTag::FeatureDeclarativesExceptions,
        "CANCEL" | "ENTRY" => FeatureTag::FeatureCallSubprog,
        _ => FeatureTag::FeaturePerformEvalIf,
    }
}

/// Attempts inline `memset` / `memcpy` fast-path emission for `HirStmt::Move`.
///
/// # Arguments
///
/// * `src` - Source expression.
/// * `dst` - Destination place.
/// * `dst_view` - Resolved destination view.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if source view lowering or `cobol.init` / `cobol.move` construction fails.
pub(super) fn try_lower_fast_move<'ctx, 'b, 'e: 'b>(
    src: &HirExpr,
    dst: &HirPlace,
    dst_view: &LoweredPlaceView<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<FastMoveOutcome> {
    let src_root = match src {
        HirExpr::Place(sp) => prog_ctx
            .storage
            .items
            .get(sp.item.as_u32() as usize)
            .and_then(|o| o.as_ref().map(|r| r.root_id)),
        _ => None,
    };
    let dst_has_pic_l = !dst
        .check_mask
        .contains(ExceptionCheckMask::STATIC_PIC_L_LEN)
        && prog_ctx.prog.pic_l_depending.contains_key(&dst.item);
    let src_has_pic_l = matches!(
        src,
        HirExpr::Place(sp)
            if !sp.check_mask.contains(ExceptionCheckMask::STATIC_PIC_L_LEN)
                && prog_ctx.prog.pic_l_depending.contains_key(&sp.item)
    );
    if dst_has_pic_l || src_has_pic_l {
        return Ok(FastMoveOutcome::FallbackToRuntime);
    }
    let Some(dst_rid) = dst_view.root_id else {
        return Ok(FastMoveOutcome::FallbackToRuntime);
    };
    let Some(fast) = try_classify_fast_move(src, dst, src_root, dst_rid, prog_ctx.prog.formatting)
    else {
        return Ok(FastMoveOutcome::FallbackToRuntime);
    };
    match fast {
        FastMovePlan::FigurativeFill { dst_len, fill_byte } => {
            let op = crate::ops::unwrap_built_op(
                CobolInitOp {
                    dst_view: dst_view.ptr,
                    policy: InitPolicy::DefaultCategory,
                    byte_len: dst_len,
                    fill_byte,
                }
                .build(state.ctx, loc),
                loc,
            );
            let _ignored = block.append_operation(op);
            Ok(FastMoveOutcome::Emitted)
        }
        FastMovePlan::DirectCopyPad {
            source,
            src_len,
            dst_len,
            ..
        } => {
            let src_ptr = match source {
                FastAlphaSource::Literal(bytes) => {
                    emit_const_slice(bytes, block, prog_ctx, state, loc).0
                }
                FastAlphaSource::Place(sp) => lower_place_view_ok(sp, block, prog_ctx, state).ptr,
            };
            let op = crate::ops::unwrap_built_op(
                CobolMoveOp {
                    src: src_ptr,
                    dst_view: dst_view.ptr,
                    encoding: MoveEncodingKind::RawBytesCopyPad,
                    src_byte_len: src_len,
                    dst_byte_len: dst_len,
                }
                .build(state.ctx, loc),
                loc,
            );
            let _ignored = block.append_operation(op);
            finish_ok(FastMoveOutcome::Emitted, state)
        }
    }
}

/// Returns `true` if `candidate` is a strict subordinate descendant of `ancestor` in `all_items`.
///
/// # Arguments
///
/// * `candidate` - Candidate subordinate [`DataItemId`].
/// * `ancestor` - Enclosing group [`DataItemId`].
/// * `all_items` - Program data item table.
pub(super) fn is_descendant_item(
    candidate: DataItemId,
    ancestor: DataItemId,
    all_items: &[HirDataItem],
) -> bool {
    let mut cur = all_items
        .get(candidate.as_u32() as usize)
        .and_then(|it| it.parent);
    while let Some(pid) = cur {
        if pid == ancestor {
            return true;
        }
        cur = all_items
            .get(pid.as_u32() as usize)
            .and_then(|it| it.parent);
    }
    false
}

/// Collects subordinate `DEPENDING ON` object [`DataItemId`]s inside `dst` in ascending declaration order.
///
/// # Arguments
///
/// * `dst` - Receiving [`HirPlace`].
/// * `all_items` - Program data item table.
pub(super) fn find_internal_odo_items(
    dst: &HirPlace,
    all_items: &[HirDataItem],
) -> Vec<DataItemId> {
    if !dst.subscripts.is_empty() || dst.refmod.as_ref().is_some_and(|rm| rm.length.is_some()) {
        return Vec::new();
    }
    let Some(dst_item) = all_items.get(dst.item.as_u32() as usize) else {
        return Vec::new();
    };
    if !matches!(
        dst_item.ty,
        HirType::Group {
            odo_presence: DynamicOdoPresence::HasDynamicOdo,
            ..
        }
    ) {
        return Vec::new();
    }
    let dst_start = dst_item.byte_offset.as_u32();
    let mut odo_ids = BTreeSet::new();
    let start_idx = (dst.item.as_u32() as usize).saturating_add(1);
    for cand in all_items.get(start_idx..).unwrap_or(&[]) {
        if matches!(cand.level, LevelNumber::Hierarchy(1)) {
            break;
        }
        if !is_descendant_item(cand.id, dst.item, all_items) {
            continue;
        }
        for dim in &cand.dimensions {
            if let Some(odo_id) = dim.depending_on
                && is_descendant_item(odo_id, dst.item, all_items)
            {
                let idx = odo_id.as_u32() as usize;
                for odo_item in all_items.get(idx..=idx).unwrap_or(&[]) {
                    let end_rel = odo_item
                        .byte_offset
                        .as_u32()
                        .saturating_add(odo_item.total_byte_size)
                        .saturating_sub(dst_start);
                    if end_rel > 0 && end_rel < dst_item.total_byte_size {
                        let _ignored = odo_ids.insert(odo_id);
                    }
                }
            }
        }
    }
    odo_ids.into_iter().collect()
}

/// Returns `true` when `-fdebugging-line` / `GnuCOBOL` runtime numeric `MOVE` checking applies to `(src, dst)`.
///
/// # Arguments
///
/// * `src` - Source HIR expression.
/// * `dst` - Destination HIR place.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
#[must_use]
pub(super) fn should_check_gnu_numeric_move(
    src: &HirExpr,
    dst: &HirPlace,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> bool {
    prog_has_marker_item(prog, interner, "__COBLANG_GNU_DEBUG_NUMERIC")
        && matches!(
            src,
            HirExpr::Place(sp)
                if matches!(
                    sp.effective_ty,
                    HirType::ZonedDecimal { .. } | HirType::PackedDecimal { .. }
                )
        )
        && matches!(
            dst.effective_ty.category(),
            DataCategory::Numeric | DataCategory::NumericEdited
        )
}

/// Attempts inline fast-integer, fast-decimal, or fast numeric-edited `MOVE` lowering before falling back.
///
/// # Arguments
///
/// * `probe` - Source, destination, span, and `GnuCOBOL` numeric-move guard.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
pub(super) fn try_lower_fast_scalar_or_edited_move<'ctx, 'b, 'e: 'b>(
    probe: &FastScalarMoveProbe<'_>,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Option<Result<()>> {
    if !probe.check_gnu_num_move
        && !prog_ctx
            .cobol2014
            .dyn_table_owner
            .contains_key(&probe.dst.item)
        && let Some(int_plan) = try_classify_fast_int_move_for_target(
            probe.dst,
            probe.src,
            state.interner,
            state.pointer_width,
        )
    {
        bb_cache.remove(probe.dst.item);
        return Some(emit_fast_int_arith(
            &int_plan,
            (&[], &[]),
            probe.span,
            block,
            prog_ctx,
            state,
        ));
    }
    if !prog_ctx.has_ec_tracking
        && !probe.check_gnu_num_move
        && !probe.dst.check_mask.contains(ExceptionCheckMask::MOVE_IBM)
        && !prog_ctx
            .cobol2014
            .dyn_table_owner
            .contains_key(&probe.dst.item)
    {
        if let Some(dec_plan) = try_classify_fast_decimal_arith(
            probe.dst,
            HirRounding::Truncate,
            probe.src,
            prog_ctx.prog,
            state.interner,
        ) {
            return Some(emit_fast_decimal_arith(
                &FastDecimalArithEmitSpec {
                    plan: &dec_plan,
                    se_handlers: (&[], &[]),
                    span: probe.span,
                    non_aliased: &prog_ctx.non_aliased_fast_items,
                },
                bb_cache,
                block,
                prog_ctx,
                state,
            ));
        }
        if keep_ok(
            try_lower_fast_numeric_edited_move(
                probe.src, probe.dst, probe.span, bb_cache, block, prog_ctx, state,
            ),
            FastMoveOutcome::FallbackToRuntime,
            state,
        ) == FastMoveOutcome::Emitted
        {
            return Some(Ok(()));
        }
    }
    None
}

/// Lowers runtime decimal-expression, unsigned-int-to-alpha, or `MoveDesc` fallback `MOVE` operations.
///
/// # Arguments
///
/// * `spec` - Fallback `MOVE` source, destination view, span, and diagnostic flags.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if decimal expression or source descriptor lowering fails.
pub(super) fn emit_runtime_move_tail<'ctx, 'b, 'e: 'b>(
    spec: &RuntimeMoveTailSpec<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if matches!(
        spec.src,
        HirExpr::Neg(_) | HirExpr::Binary { .. } | HirExpr::LengthOf(_)
    ) {
        let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
        emit_decimal_expr(spec.src, block, prog_ctx, state)?;
        let (ds_ptr, ds_len) = emit_spec_slice(&spec.dst_view.spec, block, prog_ctx, state, loc);
        let z0 = emit_i32(0, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::DecStore,
            &[
                spec.dst_view.ptr,
                spec.dst_view.len_i64,
                ds_ptr,
                ds_len,
                z0,
                z0,
                z0,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok(());
    }

    if keep_ok(
        try_lower_unsigned_int_literal_to_alpha_move(
            spec.src,
            spec.dst_view,
            block,
            prog_ctx,
            state,
            loc,
        ),
        FastMoveOutcome::FallbackToRuntime,
        state,
    ) == FastMoveOutcome::Emitted
    {
        return Ok(());
    }

    if spec.check_gnu_num_move {
        crate::lower_m13::emit_arm_stmt_location("MOVE", spec.span, block, prog_ctx, state, loc);
    }

    let (mut kind_v, payload_ptr, payload_len, spec_ptr, spec_len) =
        lower_move_source_args(spec.src, block, prog_ctx, state, loc)?;
    if spec.is_move_ibm {
        let ibm_bit = emit_i32(0x100, block, prog_ctx, state, loc);
        kind_v = append_val(block, arith::ori(kind_v, ibm_bit, loc), kind_v);
    }
    let (dst_spec_ptr, dst_spec_len) =
        emit_spec_slice(&spec.dst_view.spec, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::MoveDesc,
        &[
            kind_v,
            payload_ptr,
            payload_len,
            spec_ptr,
            spec_len,
            spec.dst_view.ptr,
            spec.dst_view.len_i64,
            dst_spec_ptr,
            dst_spec_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Lowers `HirStmt::Move` via fast-integer, fast-decimal, ODO two-phase, or runtime `MoveDesc` paths.
///
/// # Arguments
///
/// * `src` - Source expression.
/// * `dst` - Destination place.
/// * `span` - Statement source span.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates `CoblangError` if source/destination lowering or runtime `MOVE` dispatch fails.
pub(super) fn lower_move<'ctx, 'b, 'e: 'b>(
    src: &HirExpr,
    dst: &HirPlace,
    span: SourceSpan,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let check_gnu_num_move = should_check_gnu_numeric_move(src, dst, prog_ctx.prog, state.interner);
    if let Some(res) = try_lower_fast_scalar_or_edited_move(
        &FastScalarMoveProbe {
            src,
            dst,
            span,
            check_gnu_num_move,
        },
        bb_cache,
        block,
        prog_ctx,
        state,
    ) {
        return res;
    }
    bb_cache.clear();
    let loc = state.loc_or_unknown(span);
    let mut effective_dst = dst.clone();
    if matches!(
        src,
        HirExpr::Place(_)
            | HirExpr::Const {
                value: HirConstValue::Bytes(_),
                ..
            }
    ) {
        let odo_items = find_internal_odo_items(dst, &prog_ctx.prog.data_items);
        if !odo_items.is_empty() {
            if prog_ctx.prog.odo_slide == HirOdoSlideMode::SlideOffsets {
                return emit_two_phase_odo_move(src, dst, &odo_items, loc, block, prog_ctx, state);
            }
            let cap = prog_ctx
                .prog
                .data_items
                .get(dst.item.as_u32() as usize)
                .map_or(1, |dst_item| dst_item.total_byte_size.max(1));
            effective_dst.effective_ty = HirType::Group {
                static_byte_len: cap,
                odo_presence: DynamicOdoPresence::StaticSize,
            };
        }
    }
    let dst = &effective_dst;
    if keep_ok(
        crate::lower_bit::try_lower_iso_bit_move(src, dst, block, prog_ctx, state, loc),
        false,
        state,
    ) {
        return Ok(());
    }
    if keep_ok(
        crate::lower_cobol2014::try_lower_dyntbl_whole_group_move(
            src, dst, block, prog_ctx, state, loc,
        ),
        false,
        state,
    ) {
        return Ok(());
    }
    let is_move_ibm = dst.check_mask.contains(ExceptionCheckMask::MOVE_IBM);
    let dst_view = lower_place_view(dst, block, prog_ctx, state)?;
    if !is_move_ibm
        && !check_gnu_num_move
        && keep_ok(
            try_lower_fast_move(src, dst, &dst_view, block, prog_ctx, state, loc),
            FastMoveOutcome::FallbackToRuntime,
            state,
        ) == FastMoveOutcome::Emitted
    {
        return Ok(());
    }
    emit_runtime_move_tail(
        &RuntimeMoveTailSpec {
            src,
            dst_view: &dst_view,
            span,
            is_move_ibm,
            check_gnu_num_move,
        },
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Emits incremental prefix `MoveDesc` calls for sliding-offset ODO items inside a destination group.
///
/// # Arguments
///
/// * `args` - Pre-lowered [`PreparedOdoMoveArgs`].
/// * `odo_items` - Subordinate `DEPENDING ON` object [`DataItemId`]s in declaration order.
/// * `dst_span` - Destination group span.
/// * `loc` - MLIR location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if subordinate ODO place view or `MoveDesc` emission fails.
pub(super) fn emit_sliding_odo_prefix_moves<'ctx, 'b, 'e: 'b>(
    args: &PreparedOdoMoveArgs<'ctx, 'b>,
    odo_items: &[DataItemId],
    dst_span: SourceSpan,
    loc: Location<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let base_addr = crate::lower_m11::emit_ptr_to_i64(args.base_ptr, block, prog_ctx, state, loc);
    for odo_item in odo_items
        .iter()
        .filter_map(|&odo_id| prog_ctx.prog.data_items.get(odo_id.as_u32() as usize))
    {
        let odo_place = HirPlace {
            item: odo_item.id,
            static_offset: odo_item.byte_offset,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty: odo_item.ty.clone(),
            check_mask: ExceptionCheckMask::NONE,
            span: dst_span,
        };
        let odo_view = lower_place_view_ok(&odo_place, block, prog_ctx, state);
        let odo_addr = crate::lower_m11::emit_ptr_to_i64(odo_view.ptr, block, prog_ctx, state, loc);
        let rel_off = append_val(
            block,
            arith::subi(odo_addr, base_addr, loc),
            prog_ctx.fallback_val,
        );
        let odo_sz = emit_i64(
            i64::from(odo_item.total_byte_size.max(1)),
            block,
            prog_ctx,
            state,
            loc,
        );
        let pref_len_v = append_val(
            block,
            arith::addi(rel_off, odo_sz, loc),
            prog_ctx.fallback_val,
        );
        let z0 = emit_i64(0, block, prog_ctx, state, loc);
        let in_range = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Sgt, pref_len_v, z0, loc),
            prog_ctx.fallback_val,
        );
        let then_reg = Region::new();
        let then_blk = then_reg.append_block(Block::new(&[]));
        let _ignored = emit_rt_call(
            RtDispatchTarget::MoveDesc,
            &[
                args.kind_v,
                args.payload_ptr,
                args.payload_len,
                args.spec_ptr,
                args.spec_len,
                args.base_ptr,
                pref_len_v,
                args.dst_spec_ptr,
                args.dst_spec_len,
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
        let _ignored = block.append_operation(scf::r#if(in_range, &[], then_reg, else_reg, loc));
    }
    finish_ok((), state)
}

/// Emits a two-phase group `MOVE` when `dst` contains subordinate `DEPENDING ON` objects so newly moved ODO counts govern the final dynamic length.
///
/// # Arguments
///
/// * `src` - Source expression.
/// * `dst` - Destination group place.
/// * `odo_items` - Subordinate `DEPENDING ON` object [`DataItemId`]s in declaration order.
/// * `loc` - MLIR location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if prefix or full group `MoveDesc` lowering fails.
pub(super) fn emit_two_phase_odo_move<'ctx, 'b, 'e: 'b>(
    src: &HirExpr,
    dst: &HirPlace,
    odo_items: &[DataItemId],
    loc: Location<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let mut static_dst = dst.clone();
    static_dst.effective_ty = HirType::Group {
        static_byte_len: 1,
        odo_presence: DynamicOdoPresence::StaticSize,
    };
    let pre_dst = lower_place_view_ok(&static_dst, block, prog_ctx, state);
    let dst_full_spec = make_runtime_field_spec(dst.effective_ty.clone(), prog_ctx.prog.formatting);
    let (mut kind_v, payload_ptr, payload_len, spec_ptr, spec_len) =
        lower_move_source_args_ok(src, block, prog_ctx, state, loc);
    let is_move_ibm = dst.check_mask.contains(ExceptionCheckMask::MOVE_IBM);
    if is_move_ibm {
        let ibm_bit = emit_i32(0x100, block, prog_ctx, state, loc);
        kind_v = append_val(block, arith::ori(kind_v, ibm_bit, loc), kind_v);
    }
    let (dst_spec_ptr, dst_spec_len) = emit_spec_slice(&dst_full_spec, block, prog_ctx, state, loc);
    let args = PreparedOdoMoveArgs {
        kind_v,
        payload_ptr,
        payload_len,
        spec_ptr,
        spec_len,
        base_ptr: pre_dst.ptr,
        dst_spec_ptr,
        dst_spec_len,
    };

    keep_unit(
        emit_sliding_odo_prefix_moves(&args, odo_items, dst.span, loc, block, prog_ctx, state),
        state,
    );

    let dst_view = lower_place_view_ok(dst, block, prog_ctx, state);
    let _ignored = emit_rt_call(
        RtDispatchTarget::MoveDesc,
        &[
            args.kind_v,
            args.payload_ptr,
            args.payload_len,
            args.spec_ptr,
            args.spec_len,
            dst_view.ptr,
            dst_view.len_i64,
            args.dst_spec_ptr,
            args.dst_spec_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Lowers `MOVE <unsigned-integer-literal> TO <alpha/edited/group>` preserving leading zeros per ISO COBOL.
///
/// # Arguments
///
/// * `src` - Source expression.
/// * `dst_view` - Resolved destination view.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if constant interning or `MoveDesc` dispatch fails.
pub(super) fn try_lower_unsigned_int_literal_to_alpha_move<'ctx, 'b, 'e: 'b>(
    src: &HirExpr,
    dst_view: &LoweredPlaceView<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<FastMoveOutcome> {
    if let HirExpr::Const {
        value:
            HirConstValue::Decimal {
                text,
                scale,
                sign: coblang_hir::HirDecimalSign::UnsignedOrEmbedded,
            },
        ..
    } = src
        && scale.get() == 0
        && matches!(
            dst_view.spec.desc.category(),
            DataCategory::Alphabetic
                | DataCategory::Alphanumeric
                | DataCategory::AlphanumericEdited
                | DataCategory::Group
        )
    {
        let trimmed = state.interner.resolve_original(*text).unwrap_or("").trim();
        if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
            let (payload_ptr, payload_len) =
                emit_const_slice(trimmed.as_bytes(), block, prog_ctx, state, loc);
            let (empty_ptr, zero_i64) = emit_const_slice(&[], block, prog_ctx, state, loc);
            let kind_v = emit_i32(
                RuntimeMoveSourceKind::AlphanumericLiteral.to_abi_code(),
                block,
                prog_ctx,
                state,
                loc,
            );
            let (dst_spec_ptr, dst_spec_len) =
                emit_spec_slice(&dst_view.spec, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::MoveDesc,
                &[
                    kind_v,
                    payload_ptr,
                    payload_len,
                    empty_ptr,
                    zero_i64,
                    dst_view.ptr,
                    dst_view.len_i64,
                    dst_spec_ptr,
                    dst_spec_len,
                ],
                block,
                prog_ctx,
                state,
                loc,
            );
            return Ok(FastMoveOutcome::Emitted);
        }
    }
    finish_ok(FastMoveOutcome::FallbackToRuntime, state)
}
