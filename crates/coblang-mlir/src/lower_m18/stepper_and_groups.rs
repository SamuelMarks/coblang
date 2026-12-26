//! Cohesive `stepper_and_groups` submodule for `lower_m18`.

use super::init_and_terminate::emit_sync_named_sum_backing_items;
use super::source_eval::{
    alloc_stack_slot, emit_action_branch, emit_move_data_item_to_buf, emit_start_new_line,
    emit_with_optional_occurs, emit_with_present_gate, is_inside_report_root,
    load_i32_from_data_item, load_i32_slot, lower_place_view_with_report_offset,
    populate_expr_report_buf, populate_place_report_buf, store_i32_to_data_item,
};
use super::{
    FormattedDestBuf, GroupWalkMode, GroupWalkSpec, ReportSourceFormatSpec, StepperCaller,
    SubtreeOccursEnv,
};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_decimal_expr, emit_i32,
    emit_i64, emit_rt_call, finish_ok, keep_ok, keep_unit, lower_place_view_ok,
};
use crate::ops::{CobolPerformRangeOp, RtDispatchTarget, llvm_ptr_type};
use crate::storage_init::make_runtime_field_spec;
use coblang_common::{DataItemId, DigitCount, Result, ScaleFactor, SourceSpan};
use coblang_hir::{
    ExceptionCheckMask, HirGroupIndicateMode, HirInternalCharset, HirPlace, HirProgramFormatting,
    HirReportColAlign, HirReportColSpec, HirReportElemPlan, HirReportFormatterKind,
    HirReportGroupPlan, HirReportGroupRole, HirReportLineSpec, HirReportNodePlan, HirReportPlan,
    HirReportPresentKind, HirReportSourceKind, HirReportSubGroupPlan, HirType,
};
use coblang_rt_core::{desc_codec::encode_field_spec, field_ops::RuntimeMoveSourceKind};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::IntegerAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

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
pub(super) fn emit_run_hook_dispatch<'ctx, 'b, 'e: 'b>(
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
pub(super) fn emit_render_group_dispatch<'ctx, 'b, 'e: 'b>(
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
pub(super) fn emit_clear_group_backing_to_spaces<'ctx, 'b, 'e: 'b>(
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
pub(super) fn emit_accum_sums_dispatch<'ctx, 'b, 'e: 'b>(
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
pub(super) fn build_signed_decimal_text_type() -> HirType {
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
pub(super) fn emit_walk_group<'ctx, 'b, 'e: 'b>(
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
pub(super) fn emit_walk_node<'ctx, 'b, 'e: 'b>(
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
pub(super) fn emit_walk_subgroup_body<'ctx, 'b, 'e: 'b>(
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
pub(super) fn ensure_elem_line_opened<'ctx, 'b, 'e: 'b>(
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
pub(super) fn emit_put_elem_column<'ctx, 'b, 'e: 'b>(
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
pub(super) fn emit_walk_elem_body<'ctx, 'b, 'e: 'b>(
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
pub(super) fn emit_elem_columns<'ctx, 'b, 'e: 'b>(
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
pub(super) fn format_report_source_to_slice<'ctx, 'b, 'e: 'b>(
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
pub(super) fn populate_formatted_report_buf<'ctx, 'b, 'e: 'b>(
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
