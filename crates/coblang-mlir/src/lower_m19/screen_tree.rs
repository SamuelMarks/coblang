//! Cohesive `screen_tree` submodule for `lower_m19`.

use super::adhoc_tui::{
    emit_exception_branches, emit_special_reg_ptrs, emit_stage_adhoc_accept_place,
    emit_stage_adhoc_display_item, emit_stage_screen_field, emit_store_i64_slot_into_place,
    eval_at_pair, eval_color, eval_coord, eval_prompt_i32, eval_width_i32,
    format_expr_into_screen_ty, merge_color,
};
use super::{ATTR_UPDATE_BIT, EditableBinding, ScreenInheritEnv, StagedFieldHeader};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_spec_slice, eval_expr_as_i64_ok, finish_ok, keep_ok, keep_unit,
    lower_place_view_ok,
};
use crate::ops::{RtDispatchTarget, llvm_ptr_type};
use coblang_common::{Result, SourceSpan};
use coblang_hir::{
    HirExpr, HirPlace, HirScreenBindingPlan, HirScreenCoordSpec, HirScreenDisplayItem,
    HirScreenFieldPlan, HirScreenGroupPlan, HirScreenNodePlan, HirScreenOverrides, HirStmt,
    HirType,
};
use melior::dialect::{arith, llvm};
use melior::ir::attribute::TypeAttribute;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Type, Value};

/// Lowers `HirM19Stmt::DisplayScreen` into staging calls followed by `ScreenExecuteDisplay`.
///
/// # Arguments
///
/// * `items` - Slice of [`HirScreenDisplayItem`] operands to stage.
/// * `on_exception` - `ON EXCEPTION` handler statements.
/// * `not_on_exception` - `NOT ON EXCEPTION` handler statements.
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `emit_rt_call` or a downstream fallible operation fails.
pub(super) fn lower_display_screen_stmt<'ctx, 'b, 'e: 'b>(
    items: &[HirScreenDisplayItem],
    on_exception: &[HirStmt],
    not_on_exception: &[HirStmt],
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let _ignored = emit_rt_call(
        RtDispatchTarget::ScreenBeginStmt,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );
    for item in items {
        match item {
            HirScreenDisplayItem::NamedScreen {
                screen_id,
                overrides,
            } => {
                if let Some(plan) = prog_ctx
                    .prog
                    .screen_plans
                    .iter()
                    .find(|p| p.screen_id == *screen_id)
                {
                    let mut env = ScreenInheritEnv {
                        screen_id: i32::try_from(*screen_id).unwrap_or(0),
                        attr_bits: overrides.attr_bits,
                        fg_color: overrides.fg_color.clone(),
                        bg_color: overrides.bg_color.clone(),
                        root_overrides: Some(overrides.clone()),
                    };
                    keep_unit(
                        emit_stage_screen_node(
                            &plan.root, false, &mut env, span, block, prog_ctx, state,
                        ),
                        state,
                    );
                }
            }
            HirScreenDisplayItem::ExtendedField { expr, overrides } => {
                keep_unit(
                    emit_stage_adhoc_display_item(
                        expr.as_ref(),
                        overrides,
                        span,
                        block,
                        prog_ctx,
                        state,
                    ),
                    state,
                );
            }
        }
    }
    let (cursor_ptr, cursor_len, status_ptr, status_len, cob_ptr) = keep_ok(
        emit_special_reg_ptrs(
            &prog_ctx.prog.screen_special_regs,
            block,
            prog_ctx,
            state,
            loc,
        ),
        (
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
        ),
        state,
    );
    let exc = emit_rt_call(
        RtDispatchTarget::ScreenExecuteDisplay,
        &<[_; 5]>::from((cursor_ptr, cursor_len, status_ptr, status_len, cob_ptr)),
        block,
        prog_ctx,
        state,
        loc,
    );
    emit_exception_branches(
        exc,
        on_exception,
        not_on_exception,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Stages the screen section, ad-hoc place, or attribute-only directive for `ACCEPT`.
///
/// # Arguments
///
/// * `screen_id` - Optional `SCREEN SECTION` plan identifier.
/// * `adhoc_place` - Optional ad-hoc `ACCEPT <place>` target.
/// * `overrides` - Statement-level [`HirScreenOverrides`].
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_stage_screen_node`, `emit_stage_adhoc_accept_place` or a downstream fallible operation fails.
pub(super) fn stage_accept_screen_targets<'ctx, 'b, 'e: 'b>(
    screen_id: Option<u32>,
    adhoc_place: Option<&HirPlace>,
    overrides: &HirScreenOverrides,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    if let Some(sid) = screen_id {
        if let Some(plan) = prog_ctx
            .prog
            .screen_plans
            .iter()
            .find(|p| p.screen_id == sid)
        {
            let mut env = ScreenInheritEnv {
                screen_id: i32::try_from(sid).unwrap_or(0),
                attr_bits: overrides.attr_bits,
                fg_color: overrides.fg_color.clone(),
                bg_color: overrides.bg_color.clone(),
                root_overrides: Some(overrides.clone()),
            };
            keep_unit(
                emit_stage_screen_node(&plan.root, true, &mut env, span, block, prog_ctx, state),
                state,
            );
        }
    } else if let Some(pl) = adhoc_place {
        keep_unit(
            emit_stage_adhoc_accept_place(pl, overrides, span, block, prog_ctx, state),
            state,
        );
    } else if overrides.attr_bits != 0 {
        keep_unit(
            emit_stage_adhoc_display_item(None, overrides, span, block, prog_ctx, state),
            state,
        );
    }
    finish_ok((), state)
}

/// Lowers `HirM19Stmt::AcceptScreen` into staging calls followed by `ScreenExecuteAccept`.
///
/// # Arguments
///
/// * `screen_id` - Optional `SCREEN SECTION` plan identifier.
/// * `adhoc_place` - Optional ad-hoc `ACCEPT <place>` target.
/// * `overrides` - Statement-level [`HirScreenOverrides`].
/// * `handlers` - Pair of `(on_exception, not_on_exception)` statement slices.
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `lower_pair` - Pair of `(prog_ctx, state)` lowering contexts.
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `emit_rt_call` or a downstream fallible operation fails.
pub(super) fn lower_accept_screen_stmt<'ctx, 'b, 'e: 'b>(
    screen_id: Option<u32>,
    adhoc_place: Option<&HirPlace>,
    overrides: &HirScreenOverrides,
    handlers: (&[HirStmt], &[HirStmt]),
    span: SourceSpan,
    block: &'b Block<'ctx>,
    lower_pair: (
        &ProgramLowerCtx<'_, 'ctx, 'e>,
        &mut ModuleLowerState<'_, 'ctx>,
    ),
) -> Result<()> {
    let (prog_ctx, state) = lower_pair;
    let loc = state.loc_or_unknown(span);
    let _ignored = emit_rt_call(
        RtDispatchTarget::ScreenBeginStmt,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );
    keep_unit(
        stage_accept_screen_targets(
            screen_id,
            adhoc_place,
            overrides,
            span,
            block,
            prog_ctx,
            state,
        ),
        state,
    );

    let timeout_ms_v = if let Some(te) = &overrides.timeout_expr {
        let raw = eval_expr_as_i64_ok(te, block, prog_ctx, state);
        let scale = emit_i64(
            i64::from(overrides.timeout_scale_ms.max(1)),
            block,
            prog_ctx,
            state,
            loc,
        );
        append_val(block, arith::muli(raw, scale, loc), raw)
    } else {
        emit_i64(0, block, prog_ctx, state, loc)
    };

    let init_cur_v = if let Some(cp) = &overrides.cursor_offset_place {
        let ce = HirExpr::Place(cp.clone());
        eval_expr_as_i64_ok(&ce, block, prog_ctx, state)
    } else if let Some(ce) = &overrides.cursor_offset_expr {
        eval_expr_as_i64_ok(ce, block, prog_ctx, state)
    } else {
        emit_i64(0, block, prog_ctx, state, loc)
    };

    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 64).into();
    let one_i64 = emit_i64(1, block, prog_ctx, state, loc);
    let out_cur_slot = append_val(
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

    let (cursor_ptr, cursor_len, status_ptr, status_len, cob_ptr) = keep_ok(
        emit_special_reg_ptrs(
            &prog_ctx.prog.screen_special_regs,
            block,
            prog_ctx,
            state,
            loc,
        ),
        (
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
        ),
        state,
    );
    let exc = emit_rt_call(
        RtDispatchTarget::ScreenExecuteAccept,
        &[
            timeout_ms_v,
            init_cur_v,
            out_cur_slot,
            cursor_ptr,
            cursor_len,
            status_ptr,
            status_len,
            cob_ptr,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );

    if let Some(cp) = &overrides.cursor_offset_place {
        keep_unit(
            emit_store_i64_slot_into_place(out_cur_slot, cp, block, prog_ctx, state, loc),
            state,
        );
    }

    emit_exception_branches(exc, handlers.0, handlers.1, block, prog_ctx, state, loc)
}

/// Recursively stages a `HirScreenNodePlan` (`Group` or `Field`) for `DISPLAY` or `ACCEPT`.
///
/// # Arguments
///
/// * `node` - Screen hierarchy node to stage.
/// * `for_accept` - `true` when staging editable items for `ACCEPT`.
/// * `env` - Mutable [`ScreenInheritEnv`] carrying inherited attributes and colors.
/// * `span` - Enclosing statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `loc` or a downstream fallible operation fails.
pub(super) fn emit_stage_screen_node<'ctx, 'b, 'e: 'b>(
    node: &HirScreenNodePlan,
    for_accept: bool,
    env: &mut ScreenInheritEnv,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    match node {
        HirScreenNodePlan::Group(grp) => {
            emit_stage_screen_group(grp, for_accept, env, span, block, prog_ctx, state)
        }
        HirScreenNodePlan::Field(fld) => {
            let loc = state.loc_or_unknown(span);
            emit_stage_screen_field(fld, for_accept, env, block, prog_ctx, state, loc)
        }
    }
}

/// Stages a `HirScreenGroupPlan`'s positioning/directive header and recurses into its children.
///
/// # Arguments
///
/// * `grp` - Group screen plan to stage.
/// * `for_accept` - `true` when staging editable items for `ACCEPT`.
/// * `env` - Mutable [`ScreenInheritEnv`] carrying inherited attributes and colors.
/// * `span` - Enclosing statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `eval_at_pair` or a downstream fallible operation fails.
pub(super) fn emit_stage_screen_group<'ctx, 'b, 'e: 'b>(
    grp: &HirScreenGroupPlan,
    for_accept: bool,
    env: &mut ScreenInheritEnv,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let root_ov = env.root_overrides.take();
    let effective_fore = merge_color(&grp.fg_color, &env.fg_color);
    let effective_back = merge_color(&grp.bg_color, &env.bg_color);
    let grp_bits = env.attr_bits | grp.attr_bits;

    let eff_line = root_ov
        .as_ref()
        .filter(|ov| !matches!(ov.line, HirScreenCoordSpec::Omitted))
        .map_or(&grp.line, |ov| &ov.line);
    let eff_col = root_ov
        .as_ref()
        .filter(|ov| !matches!(ov.col, HirScreenCoordSpec::Omitted))
        .map_or(&grp.col, |ov| &ov.col);
    let at_pair = root_ov.as_ref().and_then(|ov| ov.at_combined.as_ref());

    if !matches!(eff_line, HirScreenCoordSpec::Omitted)
        || !matches!(eff_col, HirScreenCoordSpec::Omitted)
        || at_pair.is_some()
        || (grp.attr_bits & 0x1F) != 0
    {
        let sid_v = emit_i32(env.screen_id, block, prog_ctx, state, loc);
        let (at_v, at_d) = keep_ok(
            eval_at_pair(at_pair, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        );
        let (lk, lv) = keep_ok(
            eval_coord(eff_line, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        );
        let (ck, cv) = keep_ok(
            eval_coord(eff_col, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        );
        let fore_v = keep_ok(
            eval_color(&effective_fore, block, prog_ctx, state, loc),
            prog_ctx.fallback_val,
            state,
        );
        let back_v = keep_ok(
            eval_color(&effective_back, block, prog_ctx, state, loc),
            prog_ctx.fallback_val,
            state,
        );
        let dir_bits = grp_bits & 0x1F;
        let bits_v = emit_i32(
            i32::from_ne_bytes(dir_bits.to_ne_bytes()),
            block,
            prog_ctx,
            state,
            loc,
        );
        let z0_32 = emit_i32(0, block, prog_ctx, state, loc);
        let (emp_p, z0_64) = emit_const_slice(&[], block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::ScreenStageDisplayItem,
            &[
                sid_v, at_v, at_d, lk, lv, ck, cv, bits_v, fore_v, back_v, z0_32, z0_32, z0_32,
                emp_p, z0_64,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
    }

    let child_inherited_bits = grp_bits & !0x1F;
    for ch in &grp.children {
        let mut child_env = ScreenInheritEnv {
            screen_id: env.screen_id,
            attr_bits: child_inherited_bits,
            fg_color: effective_fore.clone(),
            bg_color: effective_back.clone(),
            root_overrides: None,
        };
        keep_unit(
            emit_stage_screen_node(ch, for_accept, &mut child_env, span, block, prog_ctx, state),
            state,
        );
    }
    finish_ok((), state)
}

/// Emits a `ScreenStageDisplayItem` runtime call for a prepared read-only payload slice.
///
/// # Arguments
///
/// * `hdr` - Pre-evaluated [`StagedFieldHeader`] coordinates, colors, and flags.
/// * `payload` - Tuple of `(width_v, repeat_flag, data_ptr, data_len)` SSA values.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call` or a downstream fallible operation fails.
pub(super) fn emit_stage_display_item_call<'a, 'ctx, 'b, 'e: 'b>(
    hdr: &StagedFieldHeader<'ctx, 'b>,
    payload: (
        Value<'ctx, 'b>,
        Value<'ctx, 'b>,
        Value<'ctx, 'b>,
        Value<'ctx, 'b>,
    ),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Option<EditableBinding<'a>>> {
    let (w_v, repeat_flag, d_ptr, d_len) = payload;
    let _ignored = emit_rt_call(
        RtDispatchTarget::ScreenStageDisplayItem,
        &[
            hdr.sid_v,
            hdr.at_v,
            hdr.at_d,
            hdr.lk,
            hdr.lv,
            hdr.ck,
            hdr.cv,
            hdr.bits_v,
            hdr.fore_v,
            hdr.back_v,
            hdr.z0_32,
            w_v,
            repeat_flag,
            d_ptr,
            d_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok(None, state)
}

/// Evaluates optional `SIZE IS` via [`eval_width_i32`], deferring any error into `state`.
///
/// # Arguments
///
/// * `size_expr` - Optional dynamic `SIZE IS` expression.
/// * `default_w` - Static fallback width.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn eval_width_i32_ok<'ctx, 'b, 'e: 'b>(
    size_expr: Option<&HirExpr>,
    default_w: u32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let fb = prog_ctx.fallback_val;
    keep_ok(
        eval_width_i32(size_expr, default_w, block, prog_ctx, state, loc),
        fb,
        state,
    )
}

/// Stages a read-only (`None`, `StaticValue`, `FigurativeAll`, `FromExpr`) screen field, or returns
/// `Some(EditableBinding)` when the field has an editable destination.
///
/// # Arguments
///
/// * `fld` - Elementary [`HirScreenFieldPlan`] to stage.
/// * `hdr` - Pre-evaluated [`StagedFieldHeader`] coordinates, colors, and flags.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_const_slice` or a downstream fallible operation fails.
pub(super) fn emit_stage_readonly_field<'a, 'ctx, 'b, 'e: 'b>(
    fld: &'a HirScreenFieldPlan,
    hdr: StagedFieldHeader<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Option<EditableBinding<'a>>> {
    match &fld.binding {
        HirScreenBindingPlan::None => {
            let (emp_p, z0_64) = emit_const_slice(&[], block, prog_ctx, state, loc);
            emit_stage_display_item_call(
                &hdr,
                (hdr.z0_32, hdr.z0_32, emp_p, z0_64),
                block,
                prog_ctx,
                state,
                loc,
            )
        }
        HirScreenBindingPlan::StaticValue(bytes) => {
            let def_w = u32::try_from(bytes.len()).unwrap_or(1);
            let w_v = eval_width_i32_ok(fld.size_expr.as_ref(), def_w, block, prog_ctx, state, loc);
            let (d_ptr, d_len) = emit_const_slice(bytes, block, prog_ctx, state, loc);
            emit_stage_display_item_call(
                &hdr,
                (w_v, hdr.z0_32, d_ptr, d_len),
                block,
                prog_ctx,
                state,
                loc,
            )
        }
        HirScreenBindingPlan::FigurativeAll { pattern, width } => {
            let w_v = eval_width_i32_ok(
                fld.size_expr.as_ref(),
                u32::from(*width),
                block,
                prog_ctx,
                state,
                loc,
            );
            let repeat_flag = emit_i32(1, block, prog_ctx, state, loc);
            let (d_ptr, d_len) = emit_const_slice(pattern, block, prog_ctx, state, loc);
            emit_stage_display_item_call(
                &hdr,
                (w_v, repeat_flag, d_ptr, d_len),
                block,
                prog_ctx,
                state,
                loc,
            )
        }
        HirScreenBindingPlan::FromExpr {
            src,
            width,
            screen_ty,
        } => {
            let w_v = eval_width_i32_ok(
                fld.size_expr.as_ref(),
                u32::from(*width),
                block,
                prog_ctx,
                state,
                loc,
            );
            let (d_ptr, d_len) = keep_ok(
                format_expr_into_screen_ty(
                    src,
                    screen_ty,
                    u32::from(*width),
                    block,
                    prog_ctx,
                    state,
                    loc,
                ),
                (prog_ctx.fallback_val, prog_ctx.fallback_val),
                state,
            );
            emit_stage_display_item_call(
                &hdr,
                (w_v, hdr.z0_32, d_ptr, d_len),
                block,
                prog_ctx,
                state,
                loc,
            )
        }
        HirScreenBindingPlan::ToPlace { dst, width, .. } => {
            Ok(Some(EditableBinding::ToPlace(dst, *width)))
        }
        HirScreenBindingPlan::UsingPlace {
            target,
            width,
            screen_ty,
        } => Ok(Some(EditableBinding::UsingPlace(target, *width, screen_ty))),
        HirScreenBindingPlan::FromAndTo {
            src,
            dst,
            width,
            screen_ty,
        } => finish_ok(
            Some(EditableBinding::FromAndTo(src, dst, *width, screen_ty)),
            state,
        ),
    }
}

/// Stages an editable (`ToPlace`, `UsingPlace`, or `FromAndTo`) elementary screen field.
///
/// # Arguments
///
/// * `field_and_edit` - Pair `(fld, edit)` of elementary [`HirScreenFieldPlan`] and [`EditableBinding`].
/// * `for_accept` - `true` when staging editable items for `ACCEPT`.
/// * `hdr` - Pre-evaluated [`StagedFieldHeader`] coordinates, colors, and flags.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `CoblangError` if `eval_prompt_i32`, `lower_place_view` or a downstream fallible operation fails.
pub(super) fn emit_stage_editable_field<'ctx, 'b, 'e: 'b>(
    field_and_edit: (&HirScreenFieldPlan, EditableBinding<'_>),
    for_accept: bool,
    hdr: StagedFieldHeader<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (fld, edit) = field_and_edit;
    match edit {
        EditableBinding::ToPlace(dst, width) => {
            let w_v = eval_width_i32_ok(
                fld.size_expr.as_ref(),
                u32::from(width),
                block,
                prog_ctx,
                state,
                loc,
            );
            if for_accept {
                let prompt_v = keep_ok(
                    eval_prompt_i32(&fld.prompt, block, prog_ctx, state, loc),
                    prog_ctx.fallback_val,
                    state,
                );
                let dst_v = lower_place_view_ok(dst, block, prog_ctx, state);
                let (sp_ptr, sp_len) = emit_spec_slice(&dst_v.spec, block, prog_ctx, state, loc);
                let (emp_p, z0_64) = emit_const_slice(&[], block, prog_ctx, state, loc);
                let _ignored = emit_rt_call(
                    RtDispatchTarget::ScreenStageEditItem,
                    &[
                        hdr.sid_v,
                        hdr.at_v,
                        hdr.at_d,
                        hdr.lk,
                        hdr.lv,
                        hdr.ck,
                        hdr.cv,
                        hdr.bits_v,
                        hdr.z0_32,
                        hdr.fore_v,
                        hdr.back_v,
                        prompt_v,
                        w_v,
                        hdr.z0_32,
                        emp_p,
                        z0_64,
                        dst_v.ptr,
                        dst_v.len_i64,
                        sp_ptr,
                        sp_len,
                    ],
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
            } else {
                let spaces = vec![b' '; usize::from(width.max(1))];
                let (d_ptr, d_len) = emit_const_slice(&spaces, block, prog_ctx, state, loc);
                let _ignored = emit_rt_call(
                    RtDispatchTarget::ScreenStageDisplayItem,
                    &[
                        hdr.sid_v, hdr.at_v, hdr.at_d, hdr.lk, hdr.lv, hdr.ck, hdr.cv, hdr.bits_v,
                        hdr.fore_v, hdr.back_v, hdr.z0_32, w_v, hdr.z0_32, d_ptr, d_len,
                    ],
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
            }
        }
        EditableBinding::UsingPlace(target, width, screen_ty) => {
            let src_e = HirExpr::Place(target.clone());
            keep_unit(
                emit_stage_preloaded_edit_or_display(
                    (fld, target, &src_e, screen_ty, width),
                    (for_accept, true, hdr.force_no_update),
                    hdr,
                    block,
                    prog_ctx,
                    state,
                    loc,
                ),
                state,
            );
        }
        EditableBinding::FromAndTo(src, dst, width, screen_ty) => {
            let preload = (hdr.eff_bits & ATTR_UPDATE_BIT) != 0 && !hdr.force_no_update;
            keep_unit(
                emit_stage_preloaded_edit_or_display(
                    (fld, dst, src, screen_ty, width),
                    (for_accept, preload, false),
                    hdr,
                    block,
                    prog_ctx,
                    state,
                    loc,
                ),
                state,
            );
        }
    }
    finish_ok((), state)
}

/// Emits `ScreenStageEditItem` (for `ACCEPT`) or `ScreenStageDisplayItem` (for `DISPLAY`) on a preloaded `USING` or `FROM ... TO` binding.
///
/// # Arguments
///
/// * `binding_parts` - Tuple `(fld, dst_place, init_src_expr, screen_ty, width)`.
/// * `mode_flags` - Tuple `(for_accept, preload_flag, no_update_flag)`.
/// * `hdr` - Pre-evaluated [`StagedFieldHeader`] coordinates, colors, and flags.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `CoblangError` if `eval_prompt_i32`, `lower_place_view` or a downstream fallible operation fails.
pub(super) fn emit_stage_preloaded_edit_or_display<'ctx, 'b, 'e: 'b>(
    binding_parts: (&HirScreenFieldPlan, &HirPlace, &HirExpr, &HirType, u16),
    mode_flags: (bool, bool, bool),
    hdr: StagedFieldHeader<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (fld, dst_place, init_src, screen_ty, width) = binding_parts;
    let (for_accept, preload_flag, no_update_flag) = mode_flags;
    let w_v = keep_ok(
        eval_width_i32(
            fld.size_expr.as_ref(),
            u32::from(width),
            block,
            prog_ctx,
            state,
            loc,
        ),
        prog_ctx.fallback_val,
        state,
    );
    let (init_ptr, init_len) = keep_ok(
        format_expr_into_screen_ty(
            init_src,
            screen_ty,
            u32::from(width),
            block,
            prog_ctx,
            state,
            loc,
        ),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    if for_accept {
        let prompt_v = keep_ok(
            eval_prompt_i32(&fld.prompt, block, prog_ctx, state, loc),
            prog_ctx.fallback_val,
            state,
        );
        let dst_v = lower_place_view_ok(dst_place, block, prog_ctx, state);
        let (sp_ptr, sp_len) = emit_spec_slice(&dst_v.spec, block, prog_ctx, state, loc);
        let preload_v = emit_i32(i32::from(preload_flag), block, prog_ctx, state, loc);
        let no_upd_v = emit_i32(i32::from(no_update_flag), block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::ScreenStageEditItem,
            &[
                hdr.sid_v,
                hdr.at_v,
                hdr.at_d,
                hdr.lk,
                hdr.lv,
                hdr.ck,
                hdr.cv,
                hdr.bits_v,
                no_upd_v,
                hdr.fore_v,
                hdr.back_v,
                prompt_v,
                w_v,
                preload_v,
                init_ptr,
                init_len,
                dst_v.ptr,
                dst_v.len_i64,
                sp_ptr,
                sp_len,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
    } else {
        let _ignored = emit_rt_call(
            RtDispatchTarget::ScreenStageDisplayItem,
            &[
                hdr.sid_v, hdr.at_v, hdr.at_d, hdr.lk, hdr.lv, hdr.ck, hdr.cv, hdr.bits_v,
                hdr.fore_v, hdr.back_v, hdr.z0_32, w_v, hdr.z0_32, init_ptr, init_len,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}
