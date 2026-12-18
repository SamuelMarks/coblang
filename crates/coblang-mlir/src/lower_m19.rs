//! Milestone M19 (`SCREEN SECTION`, extended `DISPLAY`/`ACCEPT`, and `SET ... ATTRIBUTE`)
//! HIR-to-`cobol` MLIR lowering.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use coblang_common::{DigitCount, Result, ScaleFactor, SourceSpan};
use coblang_hir::{
    BlankZeroSpec, DataCategory, HirConstValue, HirExpr, HirFigurative, HirM19Stmt, HirPlace,
    HirScreenBindingPlan, HirScreenColorSpec, HirScreenCoordSpec, HirScreenDisplayItem,
    HirScreenFieldPlan, HirScreenGroupPlan, HirScreenNodePlan, HirScreenOverrides,
    HirScreenPromptSpec, HirScreenSpecialRegs, HirStmt, HirType, JustifiedSpec, NumericSignSpec,
    Signedness,
};
use coblang_rt_core::{desc_codec::encode_field_spec, field_ops::RuntimeMoveSourceKind};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::TypeAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_decimal_expr, emit_i32,
    emit_i64, emit_rt_call, emit_spec_slice, eval_expr_as_i64_ok, finish_ok, keep_ok, keep_unit,
    lower_move_source_args_ok, lower_place_view_ok, lower_stmt_ok,
};
use crate::lower_m14::emit_null_ptr;
use crate::ops::{RtDispatchTarget, llvm_ptr_type};
use crate::storage_init::make_runtime_field_spec;

/// Bit `20` in `ScreenAttrFlags` (`ATTR_UPDATE`).
const ATTR_UPDATE_BIT: u32 = 1 << 20;

/// Inherited group attributes & colors threaded down a `HirScreenNodePlan` hierarchy.
#[derive(Clone)]
struct ScreenInheritEnv {
    /// Owning `screen_id`.
    screen_id: i32,
    /// Inherited `ScreenAttrFlags` bitmask.
    attr_bits: u32,
    /// Inherited foreground color.
    fg_color: HirScreenColorSpec,
    /// Inherited background color.
    bg_color: HirScreenColorSpec,
    /// Whether root `overrides` apply to the very first positioned item.
    root_overrides: Option<HirScreenOverrides>,
}

/// Pre-evaluated common coordinates, colors, and flags for staging a single elementary screen field.
#[derive(Clone, Copy)]
struct StagedFieldHeader<'ctx, 'b> {
    /// Owning `screen_id` (`-1` for ad-hoc items).
    sid_v: Value<'ctx, 'b>,
    /// Compact `AT` coordinate value (`-1` when omitted).
    at_v: Value<'ctx, 'b>,
    /// Digit width (`4` or `6`) of `at_v`.
    at_d: Value<'ctx, 'b>,
    /// `LINE` coordinate kind tag.
    lk: Value<'ctx, 'b>,
    /// `LINE` coordinate value.
    lv: Value<'ctx, 'b>,
    /// `COLUMN` coordinate kind tag.
    ck: Value<'ctx, 'b>,
    /// `COLUMN` coordinate value.
    cv: Value<'ctx, 'b>,
    /// Packed `ScreenAttrFlags` bitmask as `i32`.
    bits_v: Value<'ctx, 'b>,
    /// Foreground color code (`-1` default).
    fore_v: Value<'ctx, 'b>,
    /// Background color code (`-1` default).
    back_v: Value<'ctx, 'b>,
    /// Constant `0_i32`.
    z0_32: Value<'ctx, 'b>,
    /// Effective `ScreenAttrFlags` bitmask as `u32`.
    eff_bits: u32,
    /// `true` when explicit `NO UPDATE` was supplied on the statement root.
    force_no_update: bool,
}

/// Dispatches [`HirM19Stmt`] statements into `cobol` MLIR operations.
///
/// # Arguments
///
/// * `stmt` - Lowered M19 screen statement.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
pub(crate) fn lower_m19_stmt<'ctx, 'b, 'e: 'b>(
    stmt: &HirM19Stmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    match stmt {
        HirM19Stmt::SetScreenAttr {
            screen_id,
            on_bits,
            off_bits,
            span,
        } => {
            let loc = state.loc_or_unknown(*span);
            let sid_v = emit_i32(
                i32::try_from(*screen_id).unwrap_or(0),
                block,
                prog_ctx,
                state,
                loc,
            );
            let on_v = emit_i32(
                i32::from_ne_bytes(on_bits.to_ne_bytes()),
                block,
                prog_ctx,
                state,
                loc,
            );
            let off_v = emit_i32(
                i32::from_ne_bytes(off_bits.to_ne_bytes()),
                block,
                prog_ctx,
                state,
                loc,
            );
            let _ignored = emit_rt_call(
                RtDispatchTarget::ScreenSetAttr,
                &[sid_v, on_v, off_v],
                block,
                prog_ctx,
                state,
                loc,
            );
            finish_ok((), state)
        }
        HirM19Stmt::DisplayScreen {
            items,
            on_exception,
            not_on_exception,
            span,
        } => lower_display_screen_stmt(
            items,
            on_exception,
            not_on_exception,
            *span,
            block,
            prog_ctx,
            state,
        ),
        HirM19Stmt::AcceptScreen {
            screen_id,
            adhoc_place,
            overrides,
            on_exception,
            not_on_exception,
            span,
        } => lower_accept_screen_stmt(
            *screen_id,
            adhoc_place.as_ref(),
            overrides,
            (on_exception, not_on_exception),
            *span,
            block,
            (prog_ctx, state),
        ),
    }
}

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
fn lower_display_screen_stmt<'ctx, 'b, 'e: 'b>(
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
fn stage_accept_screen_targets<'ctx, 'b, 'e: 'b>(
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
fn lower_accept_screen_stmt<'ctx, 'b, 'e: 'b>(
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
fn emit_stage_screen_node<'ctx, 'b, 'e: 'b>(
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
fn emit_stage_screen_group<'ctx, 'b, 'e: 'b>(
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
fn emit_stage_display_item_call<'a, 'ctx, 'b, 'e: 'b>(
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

/// Borrowed editable (`TO`, `USING`, or `FROM ... TO`) screen binding variants.
#[derive(Clone, Copy)]
enum EditableBinding<'a> {
    /// `TO <dst>` input-only binding (`(dst, width)`).
    ToPlace(&'a HirPlace, u16),
    /// `USING <target>` bidirectional binding (`(target, width, screen_ty)`).
    UsingPlace(&'a HirPlace, u16, &'a HirType),
    /// `FROM <src> TO <dst>` split binding (`(src, dst, width, screen_ty)`).
    FromAndTo(&'a HirExpr, &'a HirPlace, u16, &'a HirType),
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
fn eval_width_i32_ok<'ctx, 'b, 'e: 'b>(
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
fn emit_stage_readonly_field<'a, 'ctx, 'b, 'e: 'b>(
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
fn emit_stage_editable_field<'ctx, 'b, 'e: 'b>(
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
fn emit_stage_preloaded_edit_or_display<'ctx, 'b, 'e: 'b>(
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

/// Stages a single elementary `HirScreenFieldPlan`.
///
/// # Arguments
///
/// * `fld` - Elementary [`HirScreenFieldPlan`] to stage.
/// * `for_accept` - `true` when staging editable items for `ACCEPT`.
/// * `env` - Mutable [`ScreenInheritEnv`] carrying inherited attributes and colors.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `CoblangError` if `eval_at_pair`, `eval_coord` or a downstream fallible operation fails.
fn emit_stage_screen_field<'ctx, 'b, 'e: 'b>(
    fld: &HirScreenFieldPlan,
    for_accept: bool,
    env: &mut ScreenInheritEnv,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let root_ov = env.root_overrides.take();
    let effective_fore = merge_color(&fld.fg_color, &env.fg_color);
    let effective_back = merge_color(&fld.bg_color, &env.bg_color);
    let eff_bits = env.attr_bits | fld.attr_bits;

    let eff_line = root_ov
        .as_ref()
        .filter(|ov| !matches!(ov.line, HirScreenCoordSpec::Omitted))
        .map_or(&fld.line, |ov| &ov.line);
    let eff_col = root_ov
        .as_ref()
        .filter(|ov| !matches!(ov.col, HirScreenCoordSpec::Omitted))
        .map_or(&fld.col, |ov| &ov.col);
    let at_pair = root_ov.as_ref().and_then(|ov| ov.at_combined.as_ref());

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
    let bits_v = emit_i32(
        i32::from_ne_bytes(eff_bits.to_ne_bytes()),
        block,
        prog_ctx,
        state,
        loc,
    );
    let z0_32 = emit_i32(0, block, prog_ctx, state, loc);
    let hdr = StagedFieldHeader {
        sid_v,
        at_v,
        at_d,
        lk,
        lv,
        ck,
        cv,
        bits_v,
        fore_v,
        back_v,
        z0_32,
        eff_bits,
        force_no_update: root_ov.as_ref().is_some_and(|ov| ov.force_no_update),
    };

    if let Some(edit) = keep_ok(
        emit_stage_readonly_field(fld, hdr, block, prog_ctx, state, loc),
        None,
        state,
    ) {
        keep_unit(
            emit_stage_editable_field((fld, edit), for_accept, hdr, block, prog_ctx, state, loc),
            state,
        );
    }
    finish_ok((), state)
}

/// Checks whether an ad-hoc `DISPLAY` operand is a figurative `LOW-VALUE`, `SPACE`, or `ALL` constant.
///
/// # Arguments
///
/// * `val` - Constant [`HirConstValue`] to inspect.
const fn classify_figurative_display(val: &HirConstValue) -> Option<(u32, i32, &[u8])> {
    match val {
        HirConstValue::Figurative(HirFigurative::LowValue) => Some((1, 2, &[0x00])),
        HirConstValue::Figurative(HirFigurative::Space) => Some((80, 1, b" ")),
        HirConstValue::Figurative(HirFigurative::All(pat)) => {
            let non_empty = if pat.is_empty() {
                b" ".as_slice()
            } else {
                pat.as_slice()
            };
            Some((80, 1, non_empty))
        }
        _ => None,
    }
}

/// Stages an ad-hoc `DISPLAY <expr> AT/LINE/COL/WITH ...` item.
///
/// # Arguments
///
/// * `expr` - Optional display operand expression (`None` for directive-only `DISPLAY`).
/// * `ov` - Statement-level [`HirScreenOverrides`].
/// * `span` - Item source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `eval_coord` or a downstream fallible operation fails.
fn emit_stage_adhoc_display_item<'ctx, 'b, 'e: 'b>(
    expr: Option<&HirExpr>,
    ov: &HirScreenOverrides,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let neg1 = emit_i32(-1, block, prog_ctx, state, loc);
    let fb2 = (prog_ctx.fallback_val, prog_ctx.fallback_val);
    let (at_v, at_d) = keep_ok(
        eval_at_pair(ov.at_combined.as_ref(), block, prog_ctx, state, loc),
        fb2,
        state,
    );
    let (lk, lv) = keep_ok(
        eval_coord(&ov.line, block, prog_ctx, state, loc),
        fb2,
        state,
    );
    let (ck, cv) = keep_ok(eval_coord(&ov.col, block, prog_ctx, state, loc), fb2, state);
    let bits_v = emit_i32(
        i32::from_ne_bytes(ov.attr_bits.to_ne_bytes()),
        block,
        prog_ctx,
        state,
        loc,
    );
    let fore_v = keep_ok(
        eval_color(&ov.fg_color, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let back_v = keep_ok(
        eval_color(&ov.bg_color, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let scroll_v = if let Some(se) = &ov.scroll_lines {
        let s64 = eval_expr_as_i64_ok(se, block, prog_ctx, state);
        let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
        append_val(block, arith::trunci(s64, i32_ty, loc), neg1)
    } else {
        emit_i32(0, block, prog_ctx, state, loc)
    };

    let Some(e) = expr else {
        let z0_32 = emit_i32(0, block, prog_ctx, state, loc);
        let (emp_p, z0_64) = emit_const_slice(&[], block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::ScreenStageDisplayItem,
            &[
                neg1, at_v, at_d, lk, lv, ck, cv, bits_v, fore_v, back_v, scroll_v, z0_32, z0_32,
                emp_p, z0_64,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok(());
    };

    if let HirExpr::Const { value, .. } = e
        && let Some((def_w, mode_code, slice_bytes)) = classify_figurative_display(value)
    {
        let w_v = eval_width_i32_ok(ov.size_expr.as_ref(), def_w, block, prog_ctx, state, loc);
        let mode_v = emit_i32(mode_code, block, prog_ctx, state, loc);
        let (d_ptr, d_len) = emit_const_slice(slice_bytes, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::ScreenStageDisplayItem,
            &[
                neg1, at_v, at_d, lk, lv, ck, cv, bits_v, fore_v, back_v, scroll_v, w_v, mode_v,
                d_ptr, d_len,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok(());
    }

    let (d_ptr, d_len, default_w) = keep_ok(
        format_adhoc_display_expr(e, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val, 0),
        state,
    );
    let w_v = eval_width_i32_ok(
        ov.size_expr.as_ref(),
        default_w,
        block,
        prog_ctx,
        state,
        loc,
    );
    let z0_32 = emit_i32(0, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::ScreenStageDisplayItem,
        &[
            neg1, at_v, at_d, lk, lv, ck, cv, bits_v, fore_v, back_v, scroll_v, w_v, z0_32, d_ptr,
            d_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Stages an ad-hoc `ACCEPT <place> AT/LINE/COL/WITH ...` editable item.
///
/// # Arguments
///
/// * `pl` - Target [`HirPlace`] to read into.
/// * `ov` - Statement-level [`HirScreenOverrides`].
/// * `span` - Statement source span.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if `loc`, `eval_coord` or a downstream fallible operation fails.
fn emit_stage_adhoc_accept_place<'ctx, 'b, 'e: 'b>(
    pl: &HirPlace,
    ov: &HirScreenOverrides,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let neg1 = emit_i32(-1, block, prog_ctx, state, loc);
    let fb2 = (prog_ctx.fallback_val, prog_ctx.fallback_val);
    let (at_v, at_d) = keep_ok(
        eval_at_pair(ov.at_combined.as_ref(), block, prog_ctx, state, loc),
        fb2,
        state,
    );
    let (lk, lv) = keep_ok(
        eval_coord(&ov.line, block, prog_ctx, state, loc),
        fb2,
        state,
    );
    let (ck, cv) = keep_ok(eval_coord(&ov.col, block, prog_ctx, state, loc), fb2, state);
    let bits_v = emit_i32(
        i32::from_ne_bytes(ov.attr_bits.to_ne_bytes()),
        block,
        prog_ctx,
        state,
        loc,
    );
    let no_upd_v = emit_i32(i32::from(ov.force_no_update), block, prog_ctx, state, loc);
    let fore_v = keep_ok(
        eval_color(&ov.fg_color, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let back_v = keep_ok(
        eval_color(&ov.bg_color, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let prompt_v = keep_ok(
        eval_prompt_i32(&ov.prompt, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );

    let field_w = pl.effective_ty.static_byte_size().max(1);
    let w_v = keep_ok(
        eval_width_i32(ov.size_expr.as_ref(), field_w, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let has_upd = (ov.attr_bits & ATTR_UPDATE_BIT) != 0 && !ov.force_no_update;
    let preload_v = emit_i32(i32::from(has_upd), block, prog_ctx, state, loc);

    let dst_v = lower_place_view_ok(pl, block, prog_ctx, state);
    let (sp_ptr, sp_len) = emit_spec_slice(&dst_v.spec, block, prog_ctx, state, loc);
    let src_e = HirExpr::Place(pl.clone());
    let (init_ptr, init_len) = keep_ok(
        format_expr_into_screen_ty(
            &src_e,
            &pl.effective_ty,
            field_w,
            block,
            prog_ctx,
            state,
            loc,
        ),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );

    let _ignored = emit_rt_call(
        RtDispatchTarget::ScreenStageEditItem,
        &[
            neg1,
            at_v,
            at_d,
            lk,
            lv,
            ck,
            cv,
            bits_v,
            no_upd_v,
            fore_v,
            back_v,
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
    finish_ok((), state)
}

/// Formats `expr` through `screen_ty` (`byte_width` bytes) into a stack buffer `(ptr, len_i64)`.
///
/// # Arguments
///
/// * `expr` - Source [`HirExpr`] to format.
/// * `screen_ty` - Target [`HirType`] formatting picture.
/// * `byte_width` - Minimum stack buffer width in bytes.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>))` when validation, decoding, or execution fails.
fn format_expr_into_screen_ty<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    screen_ty: &HirType,
    byte_width: u32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let w = byte_width.max(screen_ty.static_byte_size()).max(1);
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 8).into();
    let len_v = emit_i64(i64::from(w), block, prog_ctx, state, loc);
    let buf_ptr = append_val(
        block,
        llvm::alloca(
            state.ctx.raw(),
            len_v,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
        ),
        len_v,
    );
    let spec = make_runtime_field_spec(screen_ty.clone(), prog_ctx.prog.formatting);
    let spec_bytes = encode_field_spec(&spec);
    let (dst_spec_ptr, dst_spec_len) = emit_const_slice(&spec_bytes, block, prog_ctx, state, loc);

    if matches!(
        screen_ty.category(),
        DataCategory::Numeric | DataCategory::NumericEdited
    ) && !matches!(expr, HirExpr::Place(_) | HirExpr::Const { .. })
    {
        let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
        keep_unit(emit_decimal_expr(expr, block, prog_ctx, state), state);
        let z0 = emit_i32(0, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::DecStore,
            &[buf_ptr, len_v, dst_spec_ptr, dst_spec_len, z0, z0, z0],
            block,
            prog_ctx,
            state,
            loc,
        );
    } else {
        let (k, s_ptr, s_len, src_spec_ptr, src_spec_len) =
            lower_move_source_args_ok(expr, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::MoveDesc,
            &[
                k,
                s_ptr,
                s_len,
                src_spec_ptr,
                src_spec_len,
                buf_ptr,
                len_v,
                dst_spec_ptr,
                dst_spec_len,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((buf_ptr, len_v), state)
}

/// Formats an arbitrary ad-hoc `DISPLAY` operand into `(ptr, len_i64, default_width)`.
///
/// # Arguments
///
/// * `expr` - Display operand expression.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>, u32))` when validation, decoding, or execution fails.
fn format_adhoc_display_expr<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>, u32)> {
    match expr {
        HirExpr::Const {
            value: HirConstValue::Bytes(bytes),
            ..
        } => {
            let w = u32::try_from(bytes.len()).unwrap_or(1).max(1);
            let (p, l) = emit_const_slice(bytes, block, prog_ctx, state, loc);
            Ok((p, l, w))
        }
        HirExpr::Const {
            value: HirConstValue::Decimal { text, .. },
            ..
        } => {
            let s = state.interner.resolve_original(*text).unwrap_or("0");
            let w = u32::try_from(s.len()).unwrap_or(1).max(1);
            let (p, l) = emit_const_slice(s.as_bytes(), block, prog_ctx, state, loc);
            Ok((p, l, w))
        }
        HirExpr::Place(pl) => {
            if matches!(
                pl.effective_ty,
                HirType::Alphanumeric { .. }
                    | HirType::Alphabetic { .. }
                    | HirType::AlphanumericEdited { .. }
                    | HirType::Group { .. }
            ) {
                let v = lower_place_view_ok(pl, block, prog_ctx, state);
                let w = pl.effective_ty.static_byte_size().max(1);
                Ok((v.ptr, v.len_i64, w))
            } else {
                let w = pl.effective_ty.static_byte_size().max(1);
                let disp_ty = match &pl.effective_ty {
                    HirType::BinaryInt {
                        digits,
                        scale,
                        sign,
                        ..
                    }
                    | HirType::PackedDecimal {
                        digits,
                        scale,
                        sign,
                        ..
                    } => HirType::ZonedDecimal {
                        digits: *digits,
                        scale: *scale,
                        sign: match sign {
                            Signedness::Unsigned => NumericSignSpec::Unsigned,
                            Signedness::Signed => NumericSignSpec::SeparateLeading,
                        },
                        blank_zero: BlankZeroSpec::RetainZero,
                    },
                    other => other.clone(),
                };
                let dw = disp_ty.static_byte_size().max(w);
                let (p, l) = keep_ok(
                    format_expr_into_screen_ty(expr, &disp_ty, dw, block, prog_ctx, state, loc),
                    (prog_ctx.fallback_val, prog_ctx.fallback_val),
                    state,
                );
                Ok((p, l, dw))
            }
        }
        HirExpr::Binary { .. } | HirExpr::Neg(_) => {
            let num_ty = HirType::ZonedDecimal {
                digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::SeparateLeading,
                blank_zero: BlankZeroSpec::RetainZero,
            };
            let (p, l) = keep_ok(
                format_expr_into_screen_ty(expr, &num_ty, 19, block, prog_ctx, state, loc),
                (prog_ctx.fallback_val, prog_ctx.fallback_val),
                state,
            );
            Ok((p, l, 19))
        }
        _ => {
            let alpha_ty = HirType::Alphanumeric {
                byte_len: 32,
                justified: JustifiedSpec::Left,
            };
            let (p, l) = keep_ok(
                format_expr_into_screen_ty(expr, &alpha_ty, 32, block, prog_ctx, state, loc),
                (prog_ctx.fallback_val, prog_ctx.fallback_val),
                state,
            );
            finish_ok((p, l, 32), state)
        }
    }
}

/// Evaluates `HirScreenCoordSpec` into `(kind_i32, val_i64)`.
///
/// # Arguments
///
/// * `coord` - Lowered coordinate specification.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>))` when validation, decoding, or execution fails.
fn eval_coord<'ctx, 'b, 'e: 'b>(
    coord: &HirScreenCoordSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    match coord {
        HirScreenCoordSpec::Omitted => Ok((
            emit_i32(0, block, prog_ctx, state, loc),
            emit_i64(0, block, prog_ctx, state, loc),
        )),
        HirScreenCoordSpec::Absolute(n) => Ok((
            emit_i32(1, block, prog_ctx, state, loc),
            emit_i64(i64::from(*n), block, prog_ctx, state, loc),
        )),
        HirScreenCoordSpec::Plus(d) => Ok((
            emit_i32(2, block, prog_ctx, state, loc),
            emit_i64(i64::from(*d), block, prog_ctx, state, loc),
        )),
        HirScreenCoordSpec::Minus(d) => Ok((
            emit_i32(3, block, prog_ctx, state, loc),
            emit_i64(i64::from(*d), block, prog_ctx, state, loc),
        )),
        HirScreenCoordSpec::Dynamic(e) => {
            let v = eval_expr_as_i64_ok(e, block, prog_ctx, state);
            Ok((emit_i32(1, block, prog_ctx, state, loc), v))
        }
        HirScreenCoordSpec::DynamicPlus(e) => {
            let v = eval_expr_as_i64_ok(e, block, prog_ctx, state);
            Ok((emit_i32(2, block, prog_ctx, state, loc), v))
        }
        HirScreenCoordSpec::DynamicMinus(e) => {
            let v = eval_expr_as_i64_ok(e, block, prog_ctx, state);
            finish_ok((emit_i32(3, block, prog_ctx, state, loc), v), state)
        }
    }
}

/// Evaluates optional `AT (expr, digits)` into `(at_val_i64, at_digits_i32)`.
///
/// # Arguments
///
/// * `at_opt` - Optional compact `AT (expr, digit_count)` pair.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>))` when validation, decoding, or execution fails.
fn eval_at_pair<'ctx, 'b, 'e: 'b>(
    at_opt: Option<&(HirExpr, u8)>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    if let Some((e, digits)) = at_opt {
        let v = eval_expr_as_i64_ok(e, block, prog_ctx, state);
        let d = emit_i32(i32::from(*digits), block, prog_ctx, state, loc);
        Ok((v, d))
    } else {
        finish_ok(
            (
                emit_i64(-1, block, prog_ctx, state, loc),
                emit_i32(4, block, prog_ctx, state, loc),
            ),
            state,
        )
    }
}

/// Evaluates `HirScreenColorSpec` into an `i32` (`-1` when default, `0..=15` otherwise).
///
/// # Arguments
///
/// * `col` - Color specification to evaluate.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `CoblangError` if `eval_expr_as_i64` or a downstream fallible operation fails.
fn eval_color<'ctx, 'b, 'e: 'b>(
    col: &HirScreenColorSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    match col {
        HirScreenColorSpec::Default => Ok(emit_i32(-1, block, prog_ctx, state, loc)),
        HirScreenColorSpec::Static(c) => Ok(emit_i32(i32::from(*c), block, prog_ctx, state, loc)),
        HirScreenColorSpec::Dynamic(e) => {
            let v64 = eval_expr_as_i64_ok(e, block, prog_ctx, state);
            let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
            Ok(append_val(block, arith::trunci(v64, i32_ty, loc), v64))
        }
        HirScreenColorSpec::CombinedBitmask(e) => {
            let v64 = eval_expr_as_i64_ok(e, block, prog_ctx, state);
            let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
            let v32 = append_val(block, arith::trunci(v64, i32_ty, loc), v64);
            let mask_v = emit_i32(0x00FF_FFFF, block, prog_ctx, state, loc);
            let tag_v = emit_i32(0x4000_0000, block, prog_ctx, state, loc);
            let low = append_val(block, arith::andi(v32, mask_v, loc), v32);
            finish_ok(append_val(block, arith::ori(low, tag_v, loc), low), state)
        }
    }
}

/// Merges child color over inherited parent color.
///
/// # Arguments
///
/// * `child` - Child item color specification.
/// * `parent` - Inherited parent color specification.
fn merge_color(child: &HirScreenColorSpec, parent: &HirScreenColorSpec) -> HirScreenColorSpec {
    if matches!(child, HirScreenColorSpec::Default) {
        parent.clone()
    } else {
        child.clone()
    }
}

/// Evaluates optional `SIZE expr` override (`fallback_w` when omitted).
///
/// # Arguments
///
/// * `size_expr` - Optional dynamic `SIZE` expression.
/// * `fallback_w` - Default width in bytes when `size_expr` is `None`.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `CoblangError` if `eval_expr_as_i64` or a downstream fallible operation fails.
fn eval_width_i32<'ctx, 'b, 'e: 'b>(
    size_expr: Option<&HirExpr>,
    fallback_w: u32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    if let Some(se) = size_expr {
        let v64 = eval_expr_as_i64_ok(se, block, prog_ctx, state);
        let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
        Ok(append_val(block, arith::trunci(v64, i32_ty, loc), v64))
    } else {
        finish_ok(
            emit_i32(
                i32::try_from(fallback_w.max(1)).unwrap_or(1),
                block,
                prog_ctx,
                state,
                loc,
            ),
            state,
        )
    }
}

/// Evaluates `HirScreenPromptSpec` into `i32` (`-1` when disabled, `0..=255` byte when enabled).
///
/// # Arguments
///
/// * `prompt` - Prompt character specification.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_place_view` or a downstream fallible operation fails.
fn eval_prompt_i32<'ctx, 'b, 'e: 'b>(
    prompt: &HirScreenPromptSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    match prompt {
        HirScreenPromptSpec::Disabled => Ok(emit_i32(-1, block, prog_ctx, state, loc)),
        HirScreenPromptSpec::StaticByte(b) => {
            Ok(emit_i32(i32::from(*b), block, prog_ctx, state, loc))
        }
        HirScreenPromptSpec::Dynamic(pl) => {
            let v = lower_place_view_ok(pl, block, prog_ctx, state);
            let i8_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 8).into();
            let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
            let b8 = append_val(
                block,
                llvm::load(
                    state.ctx.raw(),
                    v.ptr,
                    i8_ty,
                    loc,
                    llvm::LoadStoreOptions::new(),
                ),
                v.ptr,
            );
            finish_ok(append_val(block, arith::extui(b8, i32_ty, loc), b8), state)
        }
    }
}

/// Resolves `(cursor_ptr, cursor_len, status_ptr, status_len, cob_crt_ptr)` for `ScreenExecute*`.
///
/// # Arguments
///
/// * `regs` - Resolved [`HirScreenSpecialRegs`] places.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>, ))` when validation, decoding, or execution fails.
fn emit_special_reg_ptrs<'ctx, 'b, 'e: 'b>(
    regs: &HirScreenSpecialRegs,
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
    let null_p = emit_null_ptr(block, prog_ctx, state, loc);
    let z0 = emit_i64(0, block, prog_ctx, state, loc);
    let (cursor_ptr, cursor_len) = regs.cursor_place.as_ref().map_or((null_p, z0), |pl| {
        let v = lower_place_view_ok(pl, block, prog_ctx, state);
        (v.ptr, v.len_i64)
    });
    let (status_ptr, status_len) = regs.crt_status_place.as_ref().map_or((null_p, z0), |pl| {
        let v = lower_place_view_ok(pl, block, prog_ctx, state);
        (v.ptr, v.len_i64)
    });
    let cob_ptr = regs.cob_crt_status_place.as_ref().map_or(null_p, |pl| {
        lower_place_view_ok(pl, block, prog_ctx, state).ptr
    });
    finish_ok(
        (cursor_ptr, cursor_len, status_ptr, status_len, cob_ptr),
        state,
    )
}

/// Writes an `i64` stack slot value (`*slot_ptr`) back into `dst_place` via `MoveDesc`.
///
/// # Arguments
///
/// * `slot_ptr` - Pointer to the 8-byte signed `i64` stack slot.
/// * `dst_place` - Destination [`HirPlace`] receiving the updated cursor offset.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_const_slice`, `lower_place_view` or a downstream fallible operation fails.
fn emit_store_i64_slot_into_place<'ctx, 'b, 'e: 'b>(
    slot_ptr: Value<'ctx, 'b>,
    dst_place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let bin64_ty = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: coblang_hir::BinaryEndianness::Native,
        trunc: coblang_hir::TruncationPolicy::FullBinaryRange,
    };
    let src_spec = make_runtime_field_spec(bin64_ty, prog_ctx.prog.formatting);
    let src_spec_bytes = encode_field_spec(&src_spec);
    let (src_spec_ptr, src_spec_len) =
        emit_const_slice(&src_spec_bytes, block, prog_ctx, state, loc);
    let eight_i64 = emit_i64(8, block, prog_ctx, state, loc);

    let dst_v = lower_place_view_ok(dst_place, block, prog_ctx, state);
    let (dst_spec_ptr, dst_spec_len) = emit_spec_slice(&dst_v.spec, block, prog_ctx, state, loc);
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
            slot_ptr,
            eight_i64,
            src_spec_ptr,
            src_spec_len,
            dst_v.ptr,
            dst_v.len_i64,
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

/// Emits `scf.if (exc != 0)` for `ON EXCEPTION` / `NOT ON EXCEPTION` statement blocks.
///
/// # Arguments
///
/// * `exc` - `i32` exception code returned by `ScreenExecute*`.
/// * `on_exception` - `ON EXCEPTION` handler statements.
/// * `not_on_exception` - `NOT ON EXCEPTION` handler statements.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_stmt` or a downstream fallible operation fails.
fn emit_exception_branches<'ctx, 'b, 'e: 'b>(
    exc: Value<'ctx, 'b>,
    on_exception: &[HirStmt],
    not_on_exception: &[HirStmt],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if on_exception.is_empty() && not_on_exception.is_empty() {
        return Ok(());
    }
    let z0 = emit_i32(0, block, prog_ctx, state, loc);
    let cond = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, exc, z0, loc),
        z0,
    );
    let then_reg = Region::new();
    let else_reg = Region::new();
    let tb = then_reg.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    for s in on_exception {
        lower_stmt_ok(s, &tb, prog_ctx, state);
    }
    let _ignored = tb.append_operation(scf::r#yield(&[], loc));
    let eb = else_reg.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    for s in not_on_exception {
        lower_stmt_ok(s, &eb, prog_ctx, state);
    }
    let _ignored = eb.append_operation(scf::r#yield(&[], loc));
    state.last_emitted_stmt_trace = None;
    let _ignored = block.append_operation(scf::r#if(cond, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}
