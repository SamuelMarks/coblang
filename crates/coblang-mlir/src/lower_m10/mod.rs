//! Milestone M10 (`STRING`, `UNSTRING`, `INSPECT`, `TRANSFORM`, `ACCEPT`, and `DISPLAY UPON ENVIRONMENT-*`)
//! HIR-to-`cobol` MLIR lowering helpers.

#![forbid(unsafe_code)]

/// Submodule `env_and_console` of `lower_m10`.
mod env_and_console;
/// Submodule `inspect_and_transform` of `lower_m10`.
mod inspect_and_transform;
/// Submodule `string_unstring` of `lower_m10`.
mod string_unstring;

use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, const_to_display_bytes, emit_const_slice,
    emit_display_operand, emit_i32, emit_i64, emit_rt_call, emit_spec_slice, eval_expr_as_i64_ok,
    expr_span, finish_ok, keep_ok, keep_unit, lower_intrinsic_as_move_source, lower_place_view_ok,
    unimpl,
};
use crate::ops::RtDispatchTarget;
use coblang_common::{FeatureTag, Result, SourceSpan};
use coblang_hir::{
    HirAcceptSpec, HirAcceptTarget, HirEnvTargetKind, HirExpr, HirInspectAction, HirInspectSpec,
    HirPlace, HirStringSpec, HirType, HirUnstringSpec,
};
use coblang_pic::InspectDirection;
use melior::dialect::arith;
use melior::dialect::arith::CmpiPredicate;
use melior::ir::{Block, Location, Value};

use self::env_and_console::{
    emit_inspect_reg, emit_inspect_window, emit_m10_cond_branches, emit_string_delim,
    emit_unstring_delimiters, lower_inspect_tally_replace, lower_unstring_target_step,
};
pub use self::inspect_and_transform::is_inspect_backward_in_source;
use self::inspect_and_transform::{
    add_i64_delta_to_place, emit_inspect_direction, map_accept_source, map_env_target,
    stage_i64_scratch,
};
#[cfg(test)]
use self::inspect_and_transform::{cobol_header_words, map_inspect_qual_with_dir};
use self::string_unstring::{
    can_emit_fast_counter_add, emit_fast_counter_store, try_lower_fast_single_byte_inspect,
    try_lower_fast_string_delimited_by_size, try_lower_fast_unstring_byte,
};

/// Lowers `HirStmt::DisplayEnv` via `DispBegin` -> `DispPush*` -> `DispFlushEnv`.
///
/// # Arguments
///
/// * `operands` - Displayed operand expressions.
/// * `target` - Environment or argument register selector.
/// * `span` - Statement source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if operand lowering fails.
pub(crate) fn lower_display_env_stmt<'ctx, 'b, 'e: 'b>(
    operands: &[HirExpr],
    target: HirEnvTargetKind,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DispBegin,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );
    for op_expr in operands {
        keep_unit(
            emit_display_operand(op_expr, block, prog_ctx, state, loc),
            state,
        );
    }
    let code = map_env_target(target).to_abi_code();
    let code_v = emit_i32(code, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DispFlushEnv,
        &[code_v],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Lowers `HirStmt::Accept` via `@coblang_rt_accept` + optional `ON EXCEPTION` `scf.if`.
///
/// # Arguments
///
/// * `spec` - Resolved [`HirAcceptSpec`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if place or exception-handler lowering fails.
pub(crate) fn lower_accept_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirAcceptSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let src_v = emit_i32(
        map_accept_source(spec.source).to_abi_code(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let (omit_v, dst_ptr, dst_len, sp_ptr, sp_len) = match &spec.target {
        HirAcceptTarget::Omitted => {
            let (empty_p, zero_l) = emit_const_slice(&[], block, prog_ctx, state, loc);
            let one = emit_i32(1, block, prog_ctx, state, loc);
            (one, empty_p, zero_l, empty_p, zero_l)
        }
        HirAcceptTarget::Place(pl) => {
            let pv = lower_place_view_ok(pl, block, prog_ctx, state);
            let (s_ptr, s_len) = emit_spec_slice(&pv.spec, block, prog_ctx, state, loc);
            let zero = emit_i32(0, block, prog_ctx, state, loc);
            (zero, pv.ptr, pv.len_i64, s_ptr, s_len)
        }
    };
    let st = emit_rt_call(
        RtDispatchTarget::Accept,
        &[src_v, omit_v, dst_ptr, dst_len, sp_ptr, sp_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    if !spec.on_exception.is_empty() || !spec.not_on_exception.is_empty() {
        let zero_32 = emit_i32(0, block, prog_ctx, state, loc);
        let cond = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, st, zero_32, loc),
            prog_ctx.fallback_val,
        );
        keep_unit(
            emit_m10_cond_branches(
                cond,
                &spec.on_exception,
                &spec.not_on_exception,
                loc,
                block,
                prog_ctx,
                state,
            ),
            state,
        );
    }
    finish_ok((), state)
}

/// Lowers `HirStmt::StringVerb` via `@coblang_rt_str_*`, `WITH POINTER`, and `ON OVERFLOW`.
///
/// # Arguments
///
/// * `spec` - Resolved [`HirStringSpec`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if piece, pointer, or handler lowering fails.
pub(crate) fn lower_string_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirStringSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    if keep_ok(
        try_lower_fast_string_delimited_by_size(spec, block, prog_ctx, state, loc),
        false,
        state,
    ) {
        return Ok(());
    }
    let init_ptr = match &spec.pointer {
        Some(p_pl) => eval_expr_as_i64_ok(&HirExpr::Place(p_pl.clone()), block, prog_ctx, state),
        None => emit_i64(1, block, prog_ctx, state, loc),
    };
    let _ignored = emit_rt_call(RtDispatchTarget::StrBegin, &[], block, prog_ctx, state, loc);
    for (src_expr, delim) in &spec.pieces {
        keep_unit(emit_string_delim(delim, block, prog_ctx, state, loc), state);
        let (src_ptr, src_len, spec_ptr, spec_len) = keep_ok(
            lower_char_operand_slices(src_expr, block, prog_ctx, state, loc),
            (
                prog_ctx.fallback_val,
                prog_ctx.fallback_val,
                prog_ctx.fallback_val,
                prog_ctx.fallback_val,
            ),
            state,
        );
        let _ignored = emit_rt_call(
            RtDispatchTarget::StrPushSrc,
            &<[_; 4]>::from((src_ptr, src_len, spec_ptr, spec_len)),
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    let into_pv = lower_place_view_ok(&spec.into, block, prog_ctx, state);
    if matches!(
        spec.into.effective_ty,
        HirType::National { .. }
            | HirType::NationalEdited { .. }
            | HirType::Utf8 { .. }
            | HirType::Utf8Chars { .. }
    ) {
        let (into_sp_p, into_sp_l) = emit_spec_slice(&into_pv.spec, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::StrSetDstSpec,
            &<[_; 2]>::from((into_sp_p, into_sp_l)),
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    let st = emit_rt_call(
        RtDispatchTarget::StrExec,
        &[into_pv.ptr, into_pv.len_i64, init_ptr],
        block,
        prog_ctx,
        state,
        loc,
    );
    if let Some(p_pl) = &spec.pointer {
        let last_ptr = emit_rt_call(
            RtDispatchTarget::StrLastPtr,
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
        keep_unit(
            store_i64_to_place(last_ptr, p_pl, block, prog_ctx, state, loc),
            state,
        );
    }
    if !spec.on_overflow.is_empty() || !spec.not_on_overflow.is_empty() {
        let zero_32 = emit_i32(0, block, prog_ctx, state, loc);
        let cond = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, st, zero_32, loc),
            prog_ctx.fallback_val,
        );
        keep_unit(
            emit_m10_cond_branches(
                cond,
                &spec.on_overflow,
                &spec.not_on_overflow,
                loc,
                block,
                prog_ctx,
                state,
            ),
            state,
        );
    }
    finish_ok((), state)
}

/// Lowers `HirStmt::Unstring` via `@coblang_rt_unstr_*`, `COUNT IN`, `POINTER`, `TALLYING`, and `ON OVERFLOW`.
///
/// # Arguments
///
/// * `spec` - Resolved [`HirUnstringSpec`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if source, delimiter, target, or handler lowering fails.
pub(crate) fn lower_unstring_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirUnstringSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    if keep_ok(
        try_lower_fast_unstring_byte(spec, block, prog_ctx, state, loc),
        false,
        state,
    ) {
        return Ok(());
    }
    let init_ptr = match &spec.pointer {
        Some(p_pl) => eval_expr_as_i64_ok(&HirExpr::Place(p_pl.clone()), block, prog_ctx, state),
        None => emit_i64(1, block, prog_ctx, state, loc),
    };
    let src_pv = lower_place_view_ok(&spec.source, block, prog_ctx, state);
    let (src_sp_ptr, src_sp_len) = emit_spec_slice(&src_pv.spec, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::UnstrBegin,
        &[src_pv.ptr, src_pv.len_i64, src_sp_ptr, src_sp_len, init_ptr],
        block,
        prog_ctx,
        state,
        loc,
    );

    emit_unstring_delimiters(&spec.delimiters, block, prog_ctx, state, loc);

    for tgt in &spec.targets {
        keep_unit(
            lower_unstring_target_step(tgt, block, prog_ctx, state, loc),
            state,
        );
    }

    let st = emit_rt_call(
        RtDispatchTarget::UnstrFinish,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );
    if let Some(p_pl) = &spec.pointer {
        let last_ptr = emit_rt_call(
            RtDispatchTarget::StrLastPtr,
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
        keep_unit(
            store_i64_to_place(last_ptr, p_pl, block, prog_ctx, state, loc),
            state,
        );
    }
    if let Some(t_pl) = &spec.tallying {
        let delta = emit_rt_call(
            RtDispatchTarget::UnstrTallyDelta,
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
        keep_unit(
            add_i64_delta_to_place(delta, t_pl, block, prog_ctx, state, loc),
            state,
        );
    }
    if !spec.on_overflow.is_empty() || !spec.not_on_overflow.is_empty() {
        let zero_32 = emit_i32(0, block, prog_ctx, state, loc);
        let cond = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, st, zero_32, loc),
            prog_ctx.fallback_val,
        );
        keep_unit(
            emit_m10_cond_branches(
                cond,
                &spec.on_overflow,
                &spec.not_on_overflow,
                loc,
                block,
                prog_ctx,
                state,
            ),
            state,
        );
    }
    finish_ok((), state)
}

/// Lowers `HirStmt::Inspect` (`TALLYING`, `REPLACING`, `CONVERTING`, and `TRANSFORM`).
///
/// # Arguments
///
/// * `spec` - Resolved [`HirInspectSpec`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if target, operand, or counter lowering fails.
pub(crate) fn lower_inspect_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirInspectSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let is_backward = is_inspect_backward_in_source(spec, state.source_map);
    if keep_ok(
        try_lower_fast_single_byte_inspect(spec, is_backward, block, prog_ctx, state, loc),
        false,
        state,
    ) {
        return Ok(());
    }
    let t_pv = lower_place_view_ok(&spec.target, block, prog_ctx, state);
    let (t_sp_ptr, t_sp_len) = emit_spec_slice(&t_pv.spec, block, prog_ctx, state, loc);

    match &spec.action {
        HirInspectAction::TallyAndReplace {
            counters,
            tallies,
            replaces,
        } => lower_inspect_tally_replace(
            (t_pv.ptr, t_pv.len_i64, t_sp_ptr, t_sp_len),
            (counters, tallies, replaces),
            is_backward,
            block,
            prog_ctx,
            state,
            loc,
        ),
        HirInspectAction::Converting(conv) => {
            keep_unit(
                emit_inspect_window(&conv.window, block, prog_ctx, state, loc),
                state,
            );
            if is_backward {
                keep_unit(
                    emit_inspect_direction(InspectDirection::Backward, block, prog_ctx, state, loc),
                    state,
                );
            }
            keep_unit(
                emit_inspect_reg(0, &conv.from, block, prog_ctx, state, loc),
                state,
            );
            keep_unit(
                emit_inspect_reg(1, &conv.to, block, prog_ctx, state, loc),
                state,
            );
            let _ignored = emit_rt_call(
                RtDispatchTarget::InspConvert,
                &[t_pv.ptr, t_pv.len_i64, t_sp_ptr, t_sp_len],
                block,
                prog_ctx,
                state,
                loc,
            );
            finish_ok((), state)
        }
    }
}

/// Lowers a character operand `expr` into `(ptr, len_i64, spec_ptr, spec_len_i64)`.
///
/// # Arguments
///
/// * `expr` - Character expression (`Place`, `Const`, or `FUNCTION TRIM`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>, ))` when validation, decoding, or execution fails.
pub(crate) fn lower_char_operand_slices<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
)> {
    let (empty_p, zero_l) = emit_const_slice(&[], block, prog_ctx, state, loc);
    match expr {
        HirExpr::Place(pl) => {
            let pv = lower_place_view_ok(pl, block, prog_ctx, state);
            let (sp, sl) = emit_spec_slice(&pv.spec, block, prog_ctx, state, loc);
            Ok((pv.ptr, pv.len_i64, sp, sl))
        }
        HirExpr::Const { value, .. } => {
            let bytes = const_to_display_bytes(value, state.interner);
            let (p, l) = emit_const_slice(&bytes, block, prog_ctx, state, loc);
            Ok((p, l, empty_p, zero_l))
        }
        HirExpr::CallFunction { name, args, span } => {
            let (_, p, l, _, _) = keep_ok(
                lower_intrinsic_as_move_source(*name, args, *span, block, prog_ctx, state, loc),
                (
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                ),
                state,
            );
            Ok((p, l, empty_p, zero_l))
        }
        HirExpr::M12Call(c) => {
            if let Some((_, p, l, _, _)) = keep_ok(
                crate::lower_m20::try_lower_m12_call_move_source(c, block, prog_ctx, state, loc),
                None,
                state,
            ) {
                return Ok((p, l, empty_p, zero_l));
            }
            let (_, p, l, sp, sl) = keep_ok(
                crate::lower_m12::lower_m12_call_move_source(c, block, prog_ctx, state, loc),
                (
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                ),
                state,
            );
            finish_ok((p, l, sp, sl), state)
        }
        other => Err(unimpl(
            FeatureTag::FeatureStringInspect,
            format!("character operand `{other:?}`"),
            state.source_map,
            expr_span(other),
        )),
    }
}

/// Stores a signed `i64` SSA value into any integer [`HirPlace`] via `idx_scratch` + `DecimalEvalStack`.
///
/// # Arguments
///
/// * `val_i64` - `i64` value to store.
/// * `place` - Destination integer place (`Zoned`, `Packed`, `BinaryInt`, or `Index`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if place view lowering or decimal stack store fails.
pub(crate) fn store_i64_to_place<'ctx, 'b, 'e: 'b>(
    val_i64: Value<'ctx, 'b>,
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if !prog_ctx.has_ec_tracking && can_emit_fast_counter_add(place) {
        return emit_fast_counter_store(val_i64, place, block, prog_ctx, state, loc);
    }
    let pv = lower_place_view_ok(place, block, prog_ctx, state);
    let (dst_sp_p, dst_sp_l) = emit_spec_slice(&pv.spec, block, prog_ctx, state, loc);
    let (scr_ptr, eight, scr_sp_p, scr_sp_l) = keep_ok(
        stage_i64_scratch(val_i64, block, prog_ctx, state, loc),
        (
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
        ),
        state,
    );
    let z0 = emit_i32(0, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecPushField,
        &<[_; 4]>::from((scr_ptr, eight, scr_sp_p, scr_sp_l)),
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecStore,
        &[pv.ptr, pv.len_i64, dst_sp_p, dst_sp_l, z0, z0, z0],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Source piece classification for [`try_lower_fast_string_delimited_by_size`].
enum FastStringPiece<'a> {
    /// Compile-time constant byte literal or single-byte figurative constant.
    ConstBytes(Vec<u8>),
    /// Non-aliasing static-length single-byte character [`HirPlace`].
    StaticPlace(&'a HirPlace, usize),
}

/// Unit tests for `lower_m10`.
#[cfg(test)]
mod tests;
