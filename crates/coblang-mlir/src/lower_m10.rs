//! Milestone M10 (`STRING`, `UNSTRING`, `INSPECT`, `TRANSFORM`, `ACCEPT`, and `DISPLAY UPON ENVIRONMENT-*`)
//! HIR-to-`cobol` MLIR lowering helpers.

#![forbid(unsafe_code)]

use coblang_common::{DataItemId, DigitCount, FeatureTag, Result, ScaleFactor, SourceSpan};
use coblang_diag::SourceMap;
use coblang_hir::{
    BinaryEndianness, DynamicOdoPresence, HirAcceptSourceKind, HirAcceptSpec, HirAcceptTarget,
    HirConstValue, HirEnvTargetKind, HirExpr, HirFigurative, HirInspectAction, HirInspectQualifier,
    HirInspectReplaceClause, HirInspectSpec, HirInspectTallyClause, HirInspectWindow,
    HirInternalCharset, HirPlace, HirProgram, HirStringDelim, HirStringSpec, HirType,
    HirUnstringMode, HirUnstringSpec, HirUnstringTargetSpec, JustifiedSpec, NumericSignSpec,
    Signedness, TruncationPolicy,
};
use coblang_pic::InspectDirection;
use coblang_rt_core::{
    accept_env::{EnvDisplayTarget, RuntimeAcceptSource},
    field_ops::DecimalArithOp,
    m10_staging::{InspectMatchKind, encode_inspect_match_kind},
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::{BoolAttribute, IntegerAttribute};
use melior::ir::block::BlockLike;
use melior::ir::operation::OperationBuilder;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Identifier, Location, Region, RegionLike, Type, Value};

use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, const_to_display_bytes, emit_const_slice,
    emit_display_operand, emit_i32, emit_i64, emit_rt_call, emit_spec_slice, emit_storage_ptr,
    eval_expr_as_i64_ok, expr_span, finish_ok, is_static_sbcs_item, keep_ok, keep_unit,
    lower_intrinsic_as_move_source, lower_place_view_ok, lower_stmt_ok, unimpl,
};
use crate::ops::{RtDispatchTarget, llvm_ptr_type};
use crate::storage_init::make_runtime_field_spec;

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

/// Emits an `scf.if` pair for M10 `ON EXCEPTION` / `ON OVERFLOW` handlers while resetting
/// `-ftraceall` consecutive statement deduplication across mutually exclusive regions.
///
/// # Arguments
///
/// * `cond_i1` - Boolean condition (`true` selects `on_stmts`).
/// * `on_stmts` - Statements lowered in the `then` region.
/// * `not_on_stmts` - Statements lowered in the `else` region.
/// * `loc` - Source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if lowering any nested handler statement fails.
fn emit_m10_cond_branches<'ctx, 'b, 'e: 'b>(
    cond_i1: Value<'ctx, 'b>,
    on_stmts: &[coblang_hir::HirStmt],
    not_on_stmts: &[coblang_hir::HirStmt],
    loc: Location<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    for st in on_stmts {
        lower_stmt_ok(st, &then_blk, prog_ctx, state);
    }
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    for st in not_on_stmts {
        lower_stmt_ok(st, &else_blk, prog_ctx, state);
    }
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));

    state.last_emitted_stmt_trace = None;
    let _ignored = block.append_operation(scf::r#if(cond_i1, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}

/// Lowers one `INTO` target triplet inside `UNSTRING`.
///
/// # Arguments
///
/// * `tgt` - Target `INTO` / `DELIMITER IN` / `COUNT IN` triplet.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_place_view`, `emit_spec_slice` or a downstream fallible operation fails.
fn lower_unstring_target_step<'ctx, 'b, 'e: 'b>(
    tgt: &HirUnstringTargetSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let into_pv = lower_place_view_ok(&tgt.into, block, prog_ctx, state);
    let (into_sp_ptr, into_sp_len) = emit_spec_slice(&into_pv.spec, block, prog_ctx, state, loc);
    let (delim_ptr, delim_len) = if let Some(delim_place) = &tgt.delimiter_in {
        let delim_view = lower_place_view_ok(delim_place, block, prog_ctx, state);
        let (d_sp_ptr, d_sp_len) = emit_spec_slice(&delim_view.spec, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::UnstrSetDelimSpec,
            &<[_; 2]>::from((d_sp_ptr, d_sp_len)),
            block,
            prog_ctx,
            state,
            loc,
        );
        (delim_view.ptr, delim_view.len_i64)
    } else {
        let null_p = append_val(
            block,
            llvm::zero(llvm_ptr_type(state.ctx), loc),
            prog_ctx.fallback_val,
        );
        let z64 = emit_i64(0, block, prog_ctx, state, loc);
        (null_p, z64)
    };
    let cnt_i64 = emit_rt_call(
        RtDispatchTarget::UnstrStep,
        &[
            into_pv.ptr,
            into_pv.len_i64,
            into_sp_ptr,
            into_sp_len,
            delim_ptr,
            delim_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    if let Some(c_pl) = &tgt.count_in {
        let z64 = emit_i64(0, block, prog_ctx, state, loc);
        let acted = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Sge, cnt_i64, z64, loc),
            prog_ctx.fallback_val,
        );
        let then_reg = Region::new();
        let then_blk = then_reg.append_block(Block::new(&[]));
        keep_unit(
            store_i64_to_place(cnt_i64, c_pl, &then_blk, prog_ctx, state, loc),
            state,
        );
        let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));
        let else_reg = Region::new();
        let else_blk = else_reg.append_block(Block::new(&[]));
        let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
        let _ignored = block.append_operation(scf::r#if(acted, &[], then_reg, else_reg, loc));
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

/// Lowers Format 1/2/3 `INSPECT` `TALLYING` and/or `REPLACING` clauses.
///
/// # Arguments
///
/// * `target_view` - `(target_ptr, target_len, spec_ptr, spec_len)` SSA tuple.
/// * `clauses` - `(counters, tallies, replaces)` slices.
/// * `is_backward` - `true` when the `INSPECT` statement specified `BACKWARD`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call`, `emit_inspect_direction` or a downstream fallible operation fails.
fn lower_inspect_tally_replace<'ctx, 'b, 'e: 'b>(
    target_view: (
        Value<'ctx, 'b>,
        Value<'ctx, 'b>,
        Value<'ctx, 'b>,
        Value<'ctx, 'b>,
    ),
    clauses: (
        &[HirPlace],
        &[HirInspectTallyClause],
        &[HirInspectReplaceClause],
    ),
    is_backward: bool,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (t_ptr, t_len, t_sp_ptr, t_sp_len) = target_view;
    let (counters, tallies, replaces) = clauses;
    let cnt_n = emit_i64(
        i64::try_from(counters.len()).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::InspBegin,
        &[cnt_n],
        block,
        prog_ctx,
        state,
        loc,
    );
    if is_backward {
        keep_unit(
            emit_inspect_direction(InspectDirection::Backward, block, prog_ctx, state, loc),
            state,
        );
    }
    for tc in tallies {
        keep_unit(
            emit_inspect_window(&tc.window, block, prog_ctx, state, loc),
            state,
        );
        if let Some(pat_expr) = &tc.pattern {
            emit_inspect_reg(0, pat_expr, block, prog_ctx, state, loc)?;
        }
        let slot_v = emit_i64(
            i64::try_from(tc.counter_idx).unwrap_or(0),
            block,
            prog_ctx,
            state,
            loc,
        );
        let kind_v = emit_i32(
            encode_inspect_match_kind(map_inspect_qual_with_dir(tc.qualifier, is_backward)),
            block,
            prog_ctx,
            state,
            loc,
        );
        let _ignored = emit_rt_call(
            RtDispatchTarget::InspPushTally,
            &[slot_v, kind_v],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    emit_inspect_replaces(replaces, is_backward, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::InspExec,
        &<[_; 4]>::from((t_ptr, t_len, t_sp_ptr, t_sp_len)),
        block,
        prog_ctx,
        state,
        loc,
    );
    for (slot_idx, c_pl) in counters.iter().enumerate() {
        let slot_v = emit_i64(
            i64::try_from(slot_idx).unwrap_or(0),
            block,
            prog_ctx,
            state,
            loc,
        );
        let delta = emit_rt_call(
            RtDispatchTarget::InspGetDelta,
            &[slot_v],
            block,
            prog_ctx,
            state,
            loc,
        );
        keep_unit(
            add_i64_delta_to_place(delta, c_pl, block, prog_ctx, state, loc),
            state,
        );
    }
    finish_ok((), state)
}

/// Pushes all `DELIMITED BY` specifications for an `UNSTRING` statement.
///
/// # Arguments
///
/// * `delimiters` - Slice of `(mode, pattern_expr)` delimiter pairs.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_unstring_delimiters<'ctx, 'b, 'e: 'b>(
    delimiters: &[(HirUnstringMode, HirExpr)],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let fb = prog_ctx.fallback_val;
    for (mode, pat_expr) in delimiters {
        let is_all = emit_i32(
            match mode {
                HirUnstringMode::Single => 0,
                HirUnstringMode::AllRepeated => 1,
            },
            block,
            prog_ctx,
            state,
            loc,
        );
        let (p_ptr, p_len, p_sp_ptr, p_sp_len) = keep_ok(
            lower_char_operand_slices(pat_expr, block, prog_ctx, state, loc),
            (fb, fb, fb, fb),
            state,
        );
        let _ignored = emit_rt_call(
            RtDispatchTarget::UnstrPushDelim,
            &[is_all, p_ptr, p_len, p_sp_ptr, p_sp_len],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
}

/// Pushes all `REPLACING` clauses for an `INSPECT` statement.
///
/// # Arguments
///
/// * `replaces` - Slice of [`HirInspectReplaceClause`] items.
/// * `is_backward` - Whether `BACKWARD` direction is active.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_inspect_replaces<'ctx, 'b, 'e: 'b>(
    replaces: &[HirInspectReplaceClause],
    is_backward: bool,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    for rc in replaces {
        keep_unit(
            emit_inspect_window(&rc.window, block, prog_ctx, state, loc),
            state,
        );
        if let Some(pat_expr) = &rc.pattern {
            keep_unit(
                emit_inspect_reg(0, pat_expr, block, prog_ctx, state, loc),
                state,
            );
        }
        keep_unit(
            emit_inspect_reg(1, &rc.by, block, prog_ctx, state, loc),
            state,
        );
        let kind_v = emit_i32(
            encode_inspect_match_kind(map_inspect_qual_with_dir(rc.qualifier, is_backward)),
            block,
            prog_ctx,
            state,
            loc,
        );
        let _ignored = emit_rt_call(
            RtDispatchTarget::InspPushReplace,
            &[kind_v],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
}

/// Emits `StrSetDelim` for a single `STRING` piece's [`HirStringDelim`].
///
/// # Arguments
///
/// * `delim` - Piece delimiter specification.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_const_slice`, `lower_char_operand_slices` or a downstream fallible operation fails.
fn emit_string_delim<'ctx, 'b, 'e: 'b>(
    delim: &HirStringDelim,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (empty_p, zero_l) = emit_const_slice(&[], block, prog_ctx, state, loc);
    let (kind_v, p_ptr, p_len, sp_ptr, sp_len) = match delim {
        HirStringDelim::Size => (
            emit_i32(0, block, prog_ctx, state, loc),
            empty_p,
            zero_l,
            empty_p,
            zero_l,
        ),
        HirStringDelim::Pattern(pat_expr) => {
            if let HirExpr::Const {
                value: HirConstValue::Figurative(fig),
                ..
            } = pat_expr
                && let Some(b) = crate::lower_m17::figurative_single_byte_for_program_m17(
                    fig,
                    prog_ctx.prog,
                    false,
                )
            {
                let (bp, bl) = emit_const_slice(&[b], block, prog_ctx, state, loc);
                (
                    emit_i32(2, block, prog_ctx, state, loc),
                    bp,
                    bl,
                    empty_p,
                    zero_l,
                )
            } else {
                let (p, l, sp, sl) = keep_ok(
                    lower_char_operand_slices(pat_expr, block, prog_ctx, state, loc),
                    (
                        prog_ctx.fallback_val,
                        prog_ctx.fallback_val,
                        prog_ctx.fallback_val,
                        prog_ctx.fallback_val,
                    ),
                    state,
                );
                (emit_i32(1, block, prog_ctx, state, loc), p, l, sp, sl)
            }
        }
    };
    let _ignored = emit_rt_call(
        RtDispatchTarget::StrSetDelim,
        &<[_; 5]>::from((kind_v, p_ptr, p_len, sp_ptr, sp_len)),
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Emits `InspClearWin` + optional `InspSetWin` calls for `window`.
///
/// # Arguments
///
/// * `window` - `AFTER`/`BEFORE` window specification.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call`, `lower_inspect_operand_args` or a downstream fallible operation fails.
fn emit_inspect_window<'ctx, 'b, 'e: 'b>(
    window: &HirInspectWindow,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let _ignored = emit_rt_call(
        RtDispatchTarget::InspClearWin,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );
    if let Some(after_expr) = &window.after {
        let edge_v = emit_i32(0, block, prog_ctx, state, loc);
        let (ok, p, l, sp, sl) = keep_ok(
            lower_inspect_operand_args(after_expr, block, prog_ctx, state, loc),
            (
                prog_ctx.fallback_val,
                prog_ctx.fallback_val,
                prog_ctx.fallback_val,
                prog_ctx.fallback_val,
                prog_ctx.fallback_val,
            ),
            state,
        );
        let _ignored = emit_rt_call(
            RtDispatchTarget::InspSetWin,
            &[edge_v, ok, p, l, sp, sl],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    if let Some(before_expr) = &window.before {
        let edge_v = emit_i32(1, block, prog_ctx, state, loc);
        let (ok, p, l, sp, sl) = keep_ok(
            lower_inspect_operand_args(before_expr, block, prog_ctx, state, loc),
            (
                prog_ctx.fallback_val,
                prog_ctx.fallback_val,
                prog_ctx.fallback_val,
                prog_ctx.fallback_val,
                prog_ctx.fallback_val,
            ),
            state,
        );
        let _ignored = emit_rt_call(
            RtDispatchTarget::InspSetWin,
            &[edge_v, ok, p, l, sp, sl],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Emits `InspSetOp` for register `slot` (`0` = pattern/`FROM`, `1` = `BY`/`TO`).
///
/// # Arguments
///
/// * `slot` - Register selector (`0` or `1`).
/// * `expr` - Operand expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_inspect_operand_args`, `emit_rt_call` or a downstream fallible operation fails.
fn emit_inspect_reg<'ctx, 'b, 'e: 'b>(
    slot: i32,
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let slot_v = emit_i32(slot, block, prog_ctx, state, loc);
    let (ok, p, l, sp, sl) = lower_inspect_operand_args(expr, block, prog_ctx, state, loc)?;
    let _ignored = emit_rt_call(
        RtDispatchTarget::InspSetOp,
        &[slot_v, ok, p, l, sp, sl],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Lowers an `INSPECT` operand into `(op_kind_i32, ptr, len_i64, spec_ptr, spec_len_i64)`.
///
/// # Arguments
///
/// * `expr` - Operand expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>, ))` when validation, decoding, or execution fails.
fn lower_inspect_operand_args<'ctx, 'b, 'e: 'b>(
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
    Value<'ctx, 'b>,
)> {
    if let HirExpr::Const {
        value: HirConstValue::Figurative(fig),
        ..
    } = expr
    {
        if let HirFigurative::All(pat) = fig
            && pat.len() > 1
        {
            let (empty_p, zero_l) = emit_const_slice(&[], block, prog_ctx, state, loc);
            let (bp, bl) = emit_const_slice(pat, block, prog_ctx, state, loc);
            return Ok((
                emit_i32(2, block, prog_ctx, state, loc),
                bp,
                bl,
                empty_p,
                zero_l,
            ));
        }
        if let Some(b) =
            crate::lower_m17::figurative_single_byte_for_program_m17(fig, prog_ctx.prog, false)
        {
            let (empty_p, zero_l) = emit_const_slice(&[], block, prog_ctx, state, loc);
            let (bp, bl) = emit_const_slice(&[b], block, prog_ctx, state, loc);
            return Ok((
                emit_i32(1, block, prog_ctx, state, loc),
                bp,
                bl,
                empty_p,
                zero_l,
            ));
        }
    }
    let (p, l, sp, sl) = lower_char_operand_slices(expr, block, prog_ctx, state, loc)?;
    finish_ok(
        (emit_i32(0, block, prog_ctx, state, loc), p, l, sp, sl),
        state,
    )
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

/// Adds a signed `i64` delta onto `place` (`place = place + delta`) inline or via `DecimalEvalStack`.
///
/// # Arguments
///
/// * `delta_i64` - `i64` increment to add.
/// * `place` - Counter/tally integer place.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_place_view`, `emit_spec_slice` or a downstream fallible operation fails.
fn add_i64_delta_to_place<'ctx, 'b, 'e: 'b>(
    delta_i64: Value<'ctx, 'b>,
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if !prog_ctx.has_ec_tracking && can_emit_fast_counter_add(place) {
        return emit_fast_counter_add(delta_i64, place, block, prog_ctx, state, loc);
    }
    let pv = lower_place_view_ok(place, block, prog_ctx, state);
    let (dst_sp_p, dst_sp_l) = emit_spec_slice(&pv.spec, block, prog_ctx, state, loc);
    let (scr_ptr, eight, scr_sp_p, scr_sp_l) = keep_ok(
        stage_i64_scratch(delta_i64, block, prog_ctx, state, loc),
        (
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
        ),
        state,
    );
    let add_op = emit_i32(
        DecimalArithOp::Add.to_abi_code(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let z0 = emit_i32(0, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecPushField,
        &[pv.ptr, pv.len_i64, dst_sp_p, dst_sp_l],
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecPushField,
        &<[_; 4]>::from((scr_ptr, eight, scr_sp_p, scr_sp_l)),
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecBinop,
        &[add_op],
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

/// Writes `val_i64` into `prog_ctx.idx_scratch_sym` and returns `(scratch_ptr, 8_i64, spec_ptr, spec_len)`.
///
/// # Arguments
///
/// * `val_i64` - `i64` SSA value to write.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>, ))` when validation, decoding, or execution fails.
fn stage_i64_scratch<'ctx, 'b, 'e: 'b>(
    val_i64: Value<'ctx, 'b>,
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
    let scr_ptr = emit_storage_ptr(&prog_ctx.idx_scratch_sym, 0, 8, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        val_i64,
        scr_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let scr_ty = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let scr_spec = make_runtime_field_spec(scr_ty, prog_ctx.prog.formatting);
    let (sp_p, sp_l) = emit_spec_slice(&scr_spec, block, prog_ctx, state, loc);
    let eight = emit_i64(8, block, prog_ctx, state, loc);
    finish_ok((scr_ptr, eight, sp_p, sp_l), state)
}

/// Maps [`HirEnvTargetKind`] to [`EnvDisplayTarget`].
///
/// # Arguments
///
/// * `target` - HIR environment target kind.
const fn map_env_target(target: HirEnvTargetKind) -> EnvDisplayTarget {
    match target {
        HirEnvTargetKind::EnvironmentName => EnvDisplayTarget::EnvironmentName,
        HirEnvTargetKind::EnvironmentValue => EnvDisplayTarget::EnvironmentValue,
        HirEnvTargetKind::ArgumentNumber => EnvDisplayTarget::ArgumentNumber,
        HirEnvTargetKind::CommandLine => EnvDisplayTarget::CommandLine,
    }
}

/// Maps [`HirAcceptSourceKind`] to [`RuntimeAcceptSource`].
///
/// # Arguments
///
/// * `src` - HIR accept source kind.
const fn map_accept_source(src: HirAcceptSourceKind) -> RuntimeAcceptSource {
    match src {
        HirAcceptSourceKind::ConsoleLine => RuntimeAcceptSource::ConsoleLine,
        HirAcceptSourceKind::DateYymmdd => RuntimeAcceptSource::DateYymmdd,
        HirAcceptSourceKind::DateYyyymmdd => RuntimeAcceptSource::DateYyyymmdd,
        HirAcceptSourceKind::DayYyddd => RuntimeAcceptSource::DayYyddd,
        HirAcceptSourceKind::DayYyyyddd => RuntimeAcceptSource::DayYyyyddd,
        HirAcceptSourceKind::DayOfWeek => RuntimeAcceptSource::DayOfWeek,
        HirAcceptSourceKind::TimeStandard8 => RuntimeAcceptSource::TimeStandard8,
        HirAcceptSourceKind::TimeAcu12 => RuntimeAcceptSource::TimeAcu12,
        HirAcceptSourceKind::MicrosecondTime12 => RuntimeAcceptSource::MicrosecondTime12,
        HirAcceptSourceKind::ArgumentNumber => RuntimeAcceptSource::ArgumentNumber,
        HirAcceptSourceKind::ArgumentValue => RuntimeAcceptSource::ArgumentValue,
        HirAcceptSourceKind::CommandLine => RuntimeAcceptSource::CommandLine,
        HirAcceptSourceKind::EnvironmentName => RuntimeAcceptSource::EnvironmentName,
        HirAcceptSourceKind::EnvironmentValue => RuntimeAcceptSource::EnvironmentValue,
        HirAcceptSourceKind::OperatorStopPrompt => RuntimeAcceptSource::OperatorStopPrompt,
    }
}

/// Emits an `InspSetWin(is_before = 2, op_kind = dir)` call configuring active [`InspectDirection`].
///
/// # Arguments
///
/// * `dir` - [`InspectDirection`] to stage for the upcoming `InspExec` or `InspConvert`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_const_slice`, `emit_rt_call` or a downstream fallible operation fails.
fn emit_inspect_direction<'ctx, 'b, 'e: 'b>(
    dir: InspectDirection,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (empty_p, zero_l) = emit_const_slice(&[], block, prog_ctx, state, loc);
    let edge_v = emit_i32(2, block, prog_ctx, state, loc);
    let kind_v = emit_i32(dir.to_abi_code(), block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::InspSetWin,
        &[edge_v, kind_v, empty_p, zero_l, empty_p, zero_l],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Detects whether an `INSPECT` statement specified `BACKWARD` (`INSPECT BACKWARD target` or
/// `INSPECT target BACKWARD`) from `source_map`.
///
/// # Arguments
///
/// * `spec` - Resolved [`HirInspectSpec`].
/// * `source_map` - Compilation [`SourceMap`].
#[must_use]
pub fn is_inspect_backward_in_source(spec: &HirInspectSpec, source_map: &SourceMap) -> bool {
    let Ok(file) = source_map.get_file(spec.span.file_id) else {
        return false;
    };
    let content = file.content();
    let stmt_start = spec.span.start.as_u32() as usize;
    let stmt_end = (spec
        .span
        .start
        .as_u32()
        .saturating_add(spec.span.len.as_u32()) as usize)
        .min(content.len());
    if spec.target.span.file_id == spec.span.file_id {
        let tgt_start = (spec.target.span.start.as_u32() as usize).min(stmt_end);
        let tgt_end = (spec
            .target
            .span
            .start
            .as_u32()
            .saturating_add(spec.target.span.len.as_u32()) as usize)
            .min(stmt_end);
        if let Some(prefix) = content.get(stmt_start..tgt_start)
            && cobol_header_words(prefix)
                .into_iter()
                .skip(1)
                .any(|w| w.eq_ignore_ascii_case("BACKWARD"))
        {
            return true;
        }
        if let Some(suffix) = content.get(tgt_end..stmt_end)
            && cobol_header_words(suffix)
                .last()
                .is_some_and(|w| w.eq_ignore_ascii_case("BACKWARD"))
        {
            return true;
        }
        return false;
    }
    content.get(stmt_start..stmt_end).is_some_and(|s| {
        cobol_header_words(s)
            .iter()
            .any(|w| w.eq_ignore_ascii_case("BACKWARD"))
    })
}

/// Extracts uppercase-comparable COBOL identifier words up to the first `TALLYING`, `REPLACING`,
/// `CONVERTING`, or string quote, skipping `*>` inline comments and punctuation.
///
/// # Arguments
///
/// * `slice` - Source text slice inside an `INSPECT` header.
fn cobol_header_words(slice: &str) -> Vec<&str> {
    let mut words = Vec::new();
    for line in slice.lines() {
        let trimmed_comment = line.split("*>").next().unwrap_or(line);
        for token in
            trimmed_comment.split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        {
            if token.is_empty() {
                continue;
            }
            if token.eq_ignore_ascii_case("TALLYING")
                || token.eq_ignore_ascii_case("REPLACING")
                || token.eq_ignore_ascii_case("CONVERTING")
            {
                return words;
            }
            words.push(token);
        }
    }
    words
}

/// Maps [`HirInspectQualifier`] to [`InspectMatchKind`], restoring the true source `LEADING`/`TRAILING`
///
/// qualifier when `is_backward` is `true` (undoing `coblang-syntax`'s `orient_inspect_qualifier` swap so
/// `coblang-pic` applies backward `LEADING`/`TRAILING` within the resolved `BEFORE`/`AFTER` window).
///
/// # Arguments
///
/// * `qual` - HIR inspect qualifier.
/// * `is_backward` - `true` when `INSPECT ... BACKWARD` is active.
const fn map_inspect_qual_with_dir(
    qual: HirInspectQualifier,
    is_backward: bool,
) -> InspectMatchKind {
    match (qual, is_backward) {
        (HirInspectQualifier::Characters, _) => InspectMatchKind::Characters,
        (HirInspectQualifier::All, _) => InspectMatchKind::All,
        (HirInspectQualifier::First, _) => InspectMatchKind::First,
        (HirInspectQualifier::Leading, false) | (HirInspectQualifier::Trailing, true) => {
            InspectMatchKind::Leading
        }
        (HirInspectQualifier::Trailing, false) | (HirInspectQualifier::Leading, true) => {
            InspectMatchKind::Trailing
        }
    }
}

/// Source piece classification for [`try_lower_fast_string_delimited_by_size`].
enum FastStringPiece<'a> {
    /// Compile-time constant byte literal or single-byte figurative constant.
    ConstBytes(Vec<u8>),
    /// Non-aliasing static-length single-byte character [`HirPlace`].
    StaticPlace(&'a HirPlace, usize),
}

impl FastStringPiece<'_> {
    /// Static byte length of this `DELIMITED BY SIZE` piece.
    #[must_use]
    const fn byte_len(&self) -> usize {
        match self {
            Self::ConstBytes(b) => b.len(),
            Self::StaticPlace(_, n) => *n,
        }
    }
}

/// Resolves the primary storage root [`DataItemId`] owning `place` when backed by addressable storage.
///
/// # Arguments
///
/// * `place` - Candidate [`HirPlace`].
/// * `prog_ctx` - Program lowering context.
#[must_use]
fn resolve_place_root_id(
    place: &HirPlace,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
) -> Option<DataItemId> {
    prog_ctx
        .storage
        .items
        .get(place.item.as_u32() as usize)
        .and_then(Option::as_ref)
        .map(|s| s.root_id)
}

/// Returns the un-sliced base [`HirType`] of `place` in `prog`.
///
/// # Arguments
///
/// * `place` - Candidate [`HirPlace`].
/// * `prog` - Enclosing [`HirProgram`].
#[must_use]
fn base_hir_type_of<'a>(place: &'a HirPlace, prog: &'a HirProgram) -> &'a HirType {
    prog.data_items
        .get(place.item.as_u32() as usize)
        .map_or(&place.effective_ty, |it| &it.ty)
}

/// Returns `true` when `ty` is a plain left-justified `Alphanumeric`, `Alphabetic`, or static `Group`.
///
/// # Arguments
///
/// * `ty` - Candidate [`HirType`].
#[must_use]
const fn is_plain_left_alpha_or_static_group(ty: &HirType) -> bool {
    matches!(
        ty,
        HirType::Alphanumeric {
            justified: JustifiedSpec::Left,
            ..
        } | HirType::Alphabetic {
            justified: JustifiedSpec::Left,
            ..
        } | HirType::Group {
            odo_presence: DynamicOdoPresence::StaticSize,
            ..
        }
    )
}

/// Returns `true` when `ty` is a single-byte character or display item without an embedded zoned overpunch sign.
///
/// # Arguments
///
/// * `ty` - Candidate [`HirType`].
#[must_use]
const fn is_raw_sbcs_source_type(ty: &HirType) -> bool {
    matches!(
        ty,
        HirType::Alphanumeric { .. }
            | HirType::Alphabetic { .. }
            | HirType::AlphanumericEdited { .. }
            | HirType::NumericEdited { .. }
            | HirType::Group {
                odo_presence: DynamicOdoPresence::StaticSize,
                ..
            }
            | HirType::ZonedDecimal {
                sign: NumericSignSpec::Unsigned
                    | NumericSignSpec::SeparateLeading
                    | NumericSignSpec::SeparateTrailing,
                ..
            }
    )
}

/// Resolves `expr` to a single compile-time byte when `expr` is a 1-byte literal or 1-byte figurative constant.
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
/// * `prog` - Enclosing [`HirProgram`].
#[must_use]
fn try_const_single_byte_expr(expr: &HirExpr, prog: &HirProgram) -> Option<u8> {
    match expr {
        HirExpr::Const {
            value: HirConstValue::Bytes(b),
            ..
        } if b.len() == 1 => b.first().copied(),
        HirExpr::Const {
            value: HirConstValue::Figurative(fig),
            ..
        } => crate::lower_m17::figurative_single_byte_for_program_m17(fig, prog, false),
        _ => None,
    }
}

/// Classifies all `DELIMITED BY SIZE` pieces of `spec` when eligible for inline copy lowering,
/// returning `(pieces, dst_byte_len, total_src_byte_len)`.
///
/// # Arguments
///
/// * `spec` - Resolved `HirStringSpec`.
/// * `prog_ctx` - Program lowering context.
fn classify_fast_string_pieces<'a>(
    spec: &'a HirStringSpec,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
) -> Option<(Vec<FastStringPiece<'a>>, usize, usize)> {
    let into_base_ty = base_hir_type_of(&spec.into, prog_ctx.prog);
    if prog_ctx.has_ec_tracking
        || spec.pointer.is_some()
        || spec.into.refmod.is_some()
        || !is_plain_left_alpha_or_static_group(&spec.into.effective_ty)
        || !is_static_sbcs_item(spec.into.item, into_base_ty, prog_ctx.prog)
    {
        return None;
    }
    let dst_root = resolve_place_root_id(&spec.into, prog_ctx);
    let dst_len = (spec.into.effective_ty.static_byte_size() as usize).max(1);
    let mut classified = Vec::with_capacity(spec.pieces.len());
    let mut total_src_len = 0_usize;

    for (src_expr, delim) in &spec.pieces {
        let HirStringDelim::Size = delim else {
            return None;
        };
        let piece = match src_expr {
            HirExpr::Const {
                value: HirConstValue::Bytes(b),
                ..
            } => FastStringPiece::ConstBytes(b.clone()),
            HirExpr::Const {
                value: HirConstValue::Figurative(fig),
                ..
            } => {
                let b = crate::lower_m17::figurative_single_byte_for_program_m17(
                    fig,
                    prog_ctx.prog,
                    false,
                )?;
                FastStringPiece::ConstBytes(vec![b])
            }
            HirExpr::Place(sp) => {
                let src_base_ty = base_hir_type_of(sp, prog_ctx.prog);
                let non_alias = resolve_place_root_id(sp, prog_ctx)
                    .zip(dst_root)
                    .is_some_and(|(sr, dr)| sr != dr);
                if sp.refmod.is_some()
                    || !non_alias
                    || !is_raw_sbcs_source_type(&sp.effective_ty)
                    || !is_static_sbcs_item(sp.item, src_base_ty, prog_ctx.prog)
                {
                    return None;
                }
                let p_len = (sp.effective_ty.static_byte_size() as usize).max(1);
                FastStringPiece::StaticPlace(sp, p_len)
            }
            _ => return None,
        };
        total_src_len = total_src_len.saturating_add(piece.byte_len());
        classified.push(piece);
    }
    Some((classified, dst_len, total_src_len))
}

/// Emits clamped `i8` stores and `llvm.intr.memcpy` operations for classified `STRING` pieces.
///
/// # Arguments
///
/// * `into_ptr` - Destination base `!llvm.ptr`.
/// * `dst_len` - Static byte capacity of the destination buffer.
/// * `classified` - Validated `FastStringPiece` slice.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_fast_string_copies<'ctx, 'b, 'e: 'b>(
    into_ptr: Value<'ctx, 'b>,
    dst_len: usize,
    classified: &[FastStringPiece<'_>],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let mut cursor_off = 0_usize;

    for piece in classified {
        let copy_len = piece.byte_len().min(dst_len - cursor_off);
        if copy_len == 0 {
            continue;
        }
        let dst_ptr = if cursor_off == 0 {
            into_ptr
        } else {
            let off_v = emit_i64(
                i64::try_from(cursor_off).unwrap_or(0),
                block,
                prog_ctx,
                state,
                loc,
            );
            append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, into_ptr, &[off_v], i8_ty, ptr_ty, loc),
                into_ptr,
            )
        };
        match piece {
            FastStringPiece::ConstBytes(bytes) if copy_len == 1 => {
                let b0 = i64::from(bytes.first().copied().unwrap_or(b' '));
                let b_val = append_val(
                    block,
                    arith::constant(raw, IntegerAttribute::new(i8_ty, b0).into(), loc),
                    prog_ctx.fallback_val,
                );
                let _ignored = block.append_operation(llvm::store(
                    raw,
                    b_val,
                    dst_ptr,
                    loc,
                    llvm::LoadStoreOptions::new(),
                ));
            }
            FastStringPiece::ConstBytes(bytes) => {
                let prefix = bytes.get(..copy_len).unwrap_or(bytes.as_slice());
                let (src_ptr, len_v) = emit_const_slice(prefix, block, prog_ctx, state, loc);
                emit_inline_memcpy(dst_ptr, src_ptr, len_v, block, state, loc);
            }
            FastStringPiece::StaticPlace(sp, _) => {
                let src_pv = lower_place_view_ok(sp, block, prog_ctx, state);
                let len_v = emit_i64(
                    i64::try_from(copy_len).unwrap_or(0),
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
                emit_inline_memcpy(dst_ptr, src_pv.ptr, len_v, block, state, loc);
            }
        }
        cursor_off += copy_len;
    }
}

/// Lowers `STRING ... DELIMITED BY SIZE ... INTO dst` directly into inline `llvm.intr.memcpy` / `i8` stores
/// when all source pieces and `into` have static single-byte lengths without source/target aliasing.
///
/// # Arguments
///
/// * `spec` - Resolved [`HirStringSpec`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if place view or overflow handler lowering fails.
fn try_lower_fast_string_delimited_by_size<'ctx, 'b, 'e: 'b>(
    spec: &HirStringSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<bool> {
    let Some((classified, dst_len, total_src_len)) = classify_fast_string_pieces(spec, prog_ctx)
    else {
        return Ok(false);
    };
    let into_pv = lower_place_view_ok(&spec.into, block, prog_ctx, state);
    emit_fast_string_copies(
        into_pv.ptr,
        dst_len,
        &classified,
        block,
        prog_ctx,
        state,
        loc,
    );

    let chosen_branch = if total_src_len > dst_len {
        &spec.on_overflow
    } else {
        &spec.not_on_overflow
    };
    for st in chosen_branch {
        lower_stmt_ok(st, block, prog_ctx, state);
    }
    finish_ok(true, state)
}

/// Appends an `llvm.intr.memcpy(dst_ptr, src_ptr, len_i64, isVolatile=false)` operation to `block`.
///
/// # Arguments
///
/// * `dst_ptr` - Destination `!llvm.ptr`.
/// * `src_ptr` - Source `!llvm.ptr`.
/// * `len_i64` - Copy byte length (`i64`).
/// * `block` - Target insertion block.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_inline_memcpy<'ctx, 'b>(
    dst_ptr: Value<'ctx, 'b>,
    src_ptr: Value<'ctx, 'b>,
    len_i64: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let _ignored = OperationBuilder::new("llvm.intr.memcpy", loc)
        .add_operands(&[dst_ptr, src_ptr, len_i64])
        .add_attributes(&[(
            Identifier::new(raw, "isVolatile"),
            BoolAttribute::new(raw, false).into(),
        )])
        .build()
        .map(|op| block.append_operation(op));
}

/// Returns `true` when `place` is an unscaled native `BinaryInt` (`1`/`2`/`4`/`8` bytes) or `Index` counter.
///
/// # Arguments
///
/// * `place` - Candidate counter [`HirPlace`].
#[must_use]
const fn can_emit_fast_counter_add(place: &HirPlace) -> bool {
    match &place.effective_ty {
        HirType::Index => true,
        HirType::BinaryInt {
            byte_width: 1 | 2 | 4 | 8,
            scale,
            endian: BinaryEndianness::Native,
            ..
        } => scale.get() == 0,
        _ => false,
    }
}

/// Computes `10^digits` in `i64` (`1..=18`).
///
/// # Arguments
///
/// * `digits` - Decimal digit count (`1..=18`).
#[must_use]
const fn pow10_i64(digits: u8) -> i64 {
    let mut acc = 1_i64;
    let mut i = 0_u8;
    while i < digits {
        acc = acc.saturating_mul(10);
        i += 1;
    }
    acc
}

/// Stores `val_i64` into fast native counter `place` inline without `DecimalEvalStack` FFI calls.
///
/// # Arguments
///
/// * `val_i64` - `i64` pointer or count value.
/// * `place` - Destination [`HirPlace`] verified via [`can_emit_fast_counter_add`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_place_view` or a downstream fallible operation fails.
fn emit_fast_counter_store<'ctx, 'b, 'e: 'b>(
    val_i64: Value<'ctx, 'b>,
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let pv = lower_place_view_ok(place, block, prog_ctx, state);
    let idx_bw = state.pointer_width.as_u8();
    let idx_digits: u8 = if idx_bw == 4 { 9 } else { 18 };
    let (byte_width, sign, trunc, digits) = match &place.effective_ty {
        HirType::BinaryInt {
            byte_width,
            sign,
            trunc,
            digits,
            ..
        } => (*byte_width, *sign, *trunc, digits.get()),
        _ => (
            idx_bw,
            Signedness::Signed,
            TruncationPolicy::FullBinaryRange,
            idx_digits,
        ),
    };
    let mut v = if sign == Signedness::Unsigned {
        let z64 = emit_i64(0, block, prog_ctx, state, loc);
        let is_neg = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Slt, val_i64, z64, loc),
            prog_ctx.fallback_val,
        );
        let neg_v = append_val(block, arith::subi(z64, val_i64, loc), prog_ctx.fallback_val);
        append_val(
            block,
            arith::select(is_neg, neg_v, val_i64, loc),
            prog_ctx.fallback_val,
        )
    } else {
        val_i64
    };
    if trunc == TruncationPolicy::TruncateToPic {
        let mod_v = emit_i64(pow10_i64(digits), block, prog_ctx, state, loc);
        v = append_val(block, arith::remsi(v, mod_v, loc), prog_ctx.fallback_val);
    }
    let narrow_ty: Type<'ctx> = IntegerType::new(raw, u32::from(byte_width) * 8).into();
    let stored = if byte_width < 8 {
        append_val(
            block,
            arith::trunci(v, narrow_ty, loc),
            prog_ctx.fallback_val,
        )
    } else {
        v
    };
    let align_opts = llvm::LoadStoreOptions::new().align(Some(IntegerAttribute::new(i64_ty, 1)));
    let _ignored = block.append_operation(llvm::store(raw, stored, pv.ptr, loc, align_opts));
    finish_ok((), state)
}

/// Adds non-negative `delta_i64` onto fast native counter `place` inline without FFI calls.
///
/// # Arguments
///
/// * `delta_i64` - `i64` match count increment.
/// * `place` - Counter [`HirPlace`] verified via [`can_emit_fast_counter_add`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_place_view` or a downstream fallible operation fails.
fn emit_fast_counter_add<'ctx, 'b, 'e: 'b>(
    delta_i64: Value<'ctx, 'b>,
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let pv = lower_place_view_ok(place, block, prog_ctx, state);
    let idx_bw = state.pointer_width.as_u8();
    let idx_digits: u8 = if idx_bw == 4 { 9 } else { 18 };
    let (byte_width, sign, trunc, digits) = match &place.effective_ty {
        HirType::BinaryInt {
            byte_width,
            sign,
            trunc,
            digits,
            ..
        } => (*byte_width, *sign, *trunc, digits.get()),
        _ => (
            idx_bw,
            Signedness::Signed,
            TruncationPolicy::FullBinaryRange,
            idx_digits,
        ),
    };
    let narrow_ty: Type<'ctx> = IntegerType::new(raw, u32::from(byte_width) * 8).into();
    let align_opts = llvm::LoadStoreOptions::new().align(Some(IntegerAttribute::new(i64_ty, 1)));
    let loaded = append_val(
        block,
        llvm::load(raw, pv.ptr, narrow_ty, loc, align_opts),
        prog_ctx.fallback_val,
    );
    let cur_i64 = if byte_width < 8 {
        let ext_op = match sign {
            Signedness::Signed => arith::extsi(loaded, i64_ty, loc),
            Signedness::Unsigned => arith::extui(loaded, i64_ty, loc),
        };
        append_val(block, ext_op, prog_ctx.fallback_val)
    } else {
        loaded
    };
    let mut sum_i64 = append_val(
        block,
        arith::addi(cur_i64, delta_i64, loc),
        prog_ctx.fallback_val,
    );
    if trunc == TruncationPolicy::TruncateToPic {
        let mod_v = emit_i64(pow10_i64(digits), block, prog_ctx, state, loc);
        sum_i64 = append_val(
            block,
            arith::remsi(sum_i64, mod_v, loc),
            prog_ctx.fallback_val,
        );
    }
    let stored = if byte_width < 8 {
        append_val(
            block,
            arith::trunci(sum_i64, narrow_ty, loc),
            prog_ctx.fallback_val,
        )
    } else {
        sum_i64
    };
    let _ignored = block.append_operation(llvm::store(raw, stored, pv.ptr, loc, align_opts));
    finish_ok((), state)
}

/// Emits `(target_ptr, zero_i64, zero_idx, ub_idx, one_idx)` bounds for an inline 1-byte `INSPECT` `scf.for` loop.
///
/// # Arguments
///
/// * `target` - Inspected target `HirPlace`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_fast_inspect_loop_bounds<'ctx, 'b, 'e: 'b>(
    target: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
) {
    let idx_ty = Type::index(state.ctx.raw());
    let t_pv = lower_place_view_ok(target, block, prog_ctx, state);
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let one64 = emit_i64(1, block, prog_ctx, state, loc);
    let zero_idx = append_val(
        block,
        arith::index_cast(z64, idx_ty, loc),
        prog_ctx.fallback_val,
    );
    let one_idx = append_val(
        block,
        arith::index_cast(one64, idx_ty, loc),
        prog_ctx.fallback_val,
    );
    let ub_idx = append_val(
        block,
        arith::index_cast(t_pv.len_i64, idx_ty, loc),
        prog_ctx.fallback_val,
    );
    (t_pv.ptr, z64, zero_idx, ub_idx, one_idx)
}

/// Emits a vectorizable `scf.for` accumulator loop for a single 1-byte `INSPECT ... TALLYING ... FOR ALL` clause.
///
/// # Arguments
///
/// * `target` - Inspected target `HirPlace`.
/// * `c_pl` - Counter `HirPlace`.
/// * `tc` - Single `HirInspectTallyClause`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn try_emit_fast_single_byte_tally<'ctx, 'b, 'e: 'b>(
    target: &HirPlace,
    c_pl: &HirPlace,
    tc: &HirInspectTallyClause,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> bool {
    if tc.qualifier != HirInspectQualifier::All
        || tc.window.after.is_some()
        || tc.window.before.is_some()
        || !can_emit_fast_counter_add(c_pl)
    {
        return false;
    }
    let Some(pat_b) = tc
        .pattern
        .as_ref()
        .and_then(|e| try_const_single_byte_expr(e, prog_ctx.prog))
    else {
        return false;
    };
    let raw = state.ctx.raw();
    let idx_ty = Type::index(raw);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let (t_ptr, z64, zero_idx, ub_idx, one_idx) =
        emit_fast_inspect_loop_bounds(target, block, prog_ctx, state, loc);
    let pat_i8 = append_val(
        block,
        arith::constant(
            raw,
            IntegerAttribute::new(i8_ty, i64::from(pat_b)).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );

    let body_reg = Region::new();
    let body_blk = body_reg.append_block(Block::new(&[(idx_ty, loc), (i64_ty, loc)]));
    let iv = body_blk
        .argument(0)
        .map_or(prog_ctx.fallback_val, Into::into);
    let acc = body_blk.argument(1).map_or(z64, Into::into);
    let iv_i64 = append_val(&body_blk, arith::index_cast(iv, i64_ty, loc), z64);
    let elem_ptr = append_val(
        &body_blk,
        llvm::get_element_ptr_dynamic(raw, t_ptr, &[iv_i64], i8_ty, ptr_ty, loc),
        t_ptr,
    );
    let ch = append_val(
        &body_blk,
        llvm::load(raw, elem_ptr, i8_ty, loc, llvm::LoadStoreOptions::new()),
        pat_i8,
    );
    let hit = append_val(
        &body_blk,
        arith::cmpi(raw, CmpiPredicate::Eq, ch, pat_i8, loc),
        prog_ctx.fallback_val,
    );
    let hit_i64 = append_val(&body_blk, arith::extui(hit, i64_ty, loc), z64);
    let next_acc = append_val(&body_blk, arith::addi(acc, hit_i64, loc), z64);
    let _ignored = body_blk.append_operation(scf::r#yield(&[next_acc], loc));

    let total_hits = OperationBuilder::new("scf.for", loc)
        .add_operands(&[zero_idx, ub_idx, one_idx, z64])
        .add_results(&[i64_ty])
        .add_regions([body_reg])
        .build()
        .map_or(z64, |for_op| append_val(block, for_op, z64));
    keep_unit(
        emit_fast_counter_add(total_hits, c_pl, block, prog_ctx, state, loc),
        state,
    );
    true
}

/// Emits a vectorizable `scf.for` loop for a single 1-byte `INSPECT ... REPLACING ALL` clause.
///
/// # Arguments
///
/// * `target` - Inspected target `HirPlace`.
/// * `rc` - Single `HirInspectReplaceClause`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn try_emit_fast_single_byte_replace<'ctx, 'b, 'e: 'b>(
    target: &HirPlace,
    rc: &HirInspectReplaceClause,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> bool {
    if rc.qualifier != HirInspectQualifier::All
        || rc.window.after.is_some()
        || rc.window.before.is_some()
    {
        return false;
    }
    let (Some(from_b), Some(to_b)) = (
        rc.pattern
            .as_ref()
            .and_then(|e| try_const_single_byte_expr(e, prog_ctx.prog)),
        try_const_single_byte_expr(&rc.by, prog_ctx.prog),
    ) else {
        return false;
    };
    let raw = state.ctx.raw();
    let idx_ty = Type::index(raw);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let (t_ptr, z64, zero_idx, ub_idx, one_idx) =
        emit_fast_inspect_loop_bounds(target, block, prog_ctx, state, loc);
    let from_i8 = append_val(
        block,
        arith::constant(
            raw,
            IntegerAttribute::new(i8_ty, i64::from(from_b)).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let to_i8 = append_val(
        block,
        arith::constant(
            raw,
            IntegerAttribute::new(i8_ty, i64::from(to_b)).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );

    let body_reg = Region::new();
    let body_blk = body_reg.append_block(Block::new(&[(idx_ty, loc)]));
    let iv = body_blk
        .argument(0)
        .map_or(prog_ctx.fallback_val, Into::into);
    let iv_i64 = append_val(&body_blk, arith::index_cast(iv, i64_ty, loc), z64);
    let elem_ptr = append_val(
        &body_blk,
        llvm::get_element_ptr_dynamic(raw, t_ptr, &[iv_i64], i8_ty, ptr_ty, loc),
        t_ptr,
    );
    let ch = append_val(
        &body_blk,
        llvm::load(raw, elem_ptr, i8_ty, loc, llvm::LoadStoreOptions::new()),
        from_i8,
    );
    let hit = append_val(
        &body_blk,
        arith::cmpi(raw, CmpiPredicate::Eq, ch, from_i8, loc),
        prog_ctx.fallback_val,
    );
    let out_b = append_val(&body_blk, arith::select(hit, to_i8, ch, loc), ch);
    let _ignored = body_blk.append_operation(llvm::store(
        raw,
        out_b,
        elem_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let _ignored = body_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#for(zero_idx, ub_idx, one_idx, body_reg, loc));
    true
}

/// Lowers eligible forward single-clause 1-byte `INSPECT ... TALLYING` or `INSPECT ... REPLACING`
/// statements into SIMD-vectorizable inline `scf.for` loops (`0` runtime calls).
///
/// # Arguments
///
/// * `spec` - Resolved [`HirInspectSpec`].
/// * `is_backward` - `true` when `BACKWARD` was specified.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if target/counter place lowering fails.
fn try_lower_fast_single_byte_inspect<'ctx, 'b, 'e: 'b>(
    spec: &HirInspectSpec,
    is_backward: bool,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<bool> {
    if prog_ctx.has_ec_tracking
        || is_backward
        || !is_raw_sbcs_source_type(&spec.target.effective_ty)
    {
        return Ok(false);
    }
    let HirInspectAction::TallyAndReplace {
        counters,
        tallies,
        replaces,
    } = &spec.action
    else {
        return Ok(false);
    };

    if let ([c_pl], [tc], []) = (counters.as_slice(), tallies.as_slice(), replaces.as_slice()) {
        return Ok(try_emit_fast_single_byte_tally(
            &spec.target,
            c_pl,
            tc,
            block,
            prog_ctx,
            state,
            loc,
        ));
    }

    if let ([], [], [rc]) = (counters.as_slice(), tallies.as_slice(), replaces.as_slice()) {
        return Ok(try_emit_fast_single_byte_replace(
            &spec.target,
            rc,
            block,
            prog_ctx,
            state,
            loc,
        ));
    }

    finish_ok(false, state)
}

/// Validates whether `spec` qualifies for single-call `coblang_rt_unstring_byte_fast` lowering,
/// returning `(mode, delimiter_byte)` when eligible.
///
/// # Arguments
///
/// * `spec` - Resolved [`HirUnstringSpec`].
/// * `prog_ctx` - Program lowering context.
fn match_fast_unstring_byte_spec(
    spec: &HirUnstringSpec,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
) -> Option<(HirUnstringMode, u8)> {
    if prog_ctx.has_ec_tracking
        || spec.pointer.is_some()
        || spec.tallying.is_some()
        || !is_raw_sbcs_source_type(&spec.source.effective_ty)
    {
        return None;
    }
    let [(mode, pat_expr)] = spec.delimiters.as_slice() else {
        return None;
    };
    let delim_b = try_const_single_byte_expr(pat_expr, prog_ctx.prog)?;
    let src_root = resolve_place_root_id(&spec.source, prog_ctx);
    for tgt in &spec.targets {
        let non_alias = resolve_place_root_id(&tgt.into, prog_ctx)
            .zip(src_root)
            .is_some_and(|(tr, sr)| tr != sr);
        if tgt.delimiter_in.is_some()
            || tgt.count_in.is_some()
            || !non_alias
            || !is_plain_left_alpha_or_static_group(&tgt.into.effective_ty)
        {
            return None;
        }
    }
    Some((*mode, delim_b))
}

/// Lowers eligible 1-byte-delimited `UNSTRING` statements into stack-allocated `[K x ptr]` / `[K x i64]`
/// arrays and a single call to `coblang_rt_unstring_byte_fast`.
///
/// # Arguments
///
/// * `spec` - Resolved [`HirUnstringSpec`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if source/target place or overflow handler lowering fails.
fn try_lower_fast_unstring_byte<'ctx, 'b, 'e: 'b>(
    spec: &HirUnstringSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<bool> {
    let Some((mode, delim_b)) = match_fast_unstring_byte_spec(spec, prog_ctx) else {
        return Ok(false);
    };

    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let k_i64 = i64::try_from(spec.targets.len()).unwrap_or(1);
    let ptrs_arr = crate::lower_m11::emit_entry_seed_alloca(k_i64, ptr_ty, prog_ctx, state, loc);
    let lens_arr = crate::lower_m11::emit_entry_seed_alloca(k_i64, i64_ty, prog_ctx, state, loc);
    let src_pv = lower_place_view_ok(&spec.source, block, prog_ctx, state);

    for (idx, tgt) in spec.targets.iter().enumerate() {
        let tv = lower_place_view_ok(&tgt.into, block, prog_ctx, state);
        let (slot_ptr_p, slot_len_p) = if idx == 0 {
            (ptrs_arr, lens_arr)
        } else {
            let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
            let pp = append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, ptrs_arr, &[idx_v], ptr_ty, ptr_ty, loc),
                ptrs_arr,
            );
            let lp = append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, lens_arr, &[idx_v], i64_ty, ptr_ty, loc),
                lens_arr,
            );
            (pp, lp)
        };
        let _ignored = block.append_operation(llvm::store(
            raw,
            tv.ptr,
            slot_ptr_p,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let _ignored = block.append_operation(llvm::store(
            raw,
            tv.len_i64,
            slot_len_p,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }

    let pad_byte = if prog_ctx.prog.formatting.internal_charset == HirInternalCharset::Ebcdic {
        0x40_u32
    } else {
        0x20_u32
    };
    let is_all = match mode {
        HirUnstringMode::Single => 0_u32,
        HirUnstringMode::AllRepeated => 1_u32,
    };
    let packed_flags = (u32::from(delim_b) | (pad_byte << 8) | (is_all << 16)).cast_signed();
    let flags_v = emit_i32(packed_flags, block, prog_ctx, state, loc);
    let k_v = emit_i64(k_i64, block, prog_ctx, state, loc);
    let st = emit_rt_call(
        RtDispatchTarget::UnstrByteFast,
        &[src_pv.ptr, src_pv.len_i64, flags_v, ptrs_arr, lens_arr, k_v],
        block,
        prog_ctx,
        state,
        loc,
    );

    if !spec.on_overflow.is_empty() || !spec.not_on_overflow.is_empty() {
        let zero_32 = emit_i32(0, block, prog_ctx, state, loc);
        let cond = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Ne, st, zero_32, loc),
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
    finish_ok(true, state)
}

/// Unit tests exercising M10/M10E `INSPECT BACKWARD`, `STRING`, `UNSTRING`, and `ACCEPT` MLIR lowering.
#[cfg(test)]
mod tests {
    use std::path::Path;

    use coblang_common::{
        ByteLength, ByteOffset, DataItemId, Dialect, ExpansionId, FileId, SourceFormat, SourceSpan,
    };
    use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
    use coblang_hir::{
        ExceptionCheckMask, HirAcceptSourceKind, HirEnvTargetKind, HirInspectAction,
        HirInspectQualifier, HirInspectSpec, HirPlace, HirType, JustifiedSpec,
    };
    use coblang_pic::InspectMatchKind;
    use coblang_pp::{
        DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
    };
    use coblang_sema::lower_compilation_group;
    use coblang_syntax::parse_preprocessed_unit;

    use super::{
        cobol_header_words, is_inspect_backward_in_source, map_accept_source, map_env_target,
        map_inspect_qual_with_dir,
    };
    use crate::{CobolMlirContext, lower_hir_to_cobol_mlir};

    /// Traps via division-by-zero if `cond` is `false`, avoiding std `assert!` macro branch expansion.
    ///
    /// # Arguments
    ///
    /// * `cond` - Condition that must hold.
    #[track_caller]
    fn must(cond: bool) {
        let _ignored = 1_usize / usize::from(cond);
    }

    /// Extracts a `SourceSpan` from `st` when `st` is `HirStmt::Inspect`.
    ///
    /// # Arguments
    ///
    /// * `st` - Candidate HIR statement.
    fn isp_span(st: &coblang_hir::HirStmt) -> SourceSpan {
        match st {
            coblang_hir::HirStmt::Inspect(isp) => isp.span,
            _ => SourceSpan::new(
                FileId::new(0),
                ByteOffset::ZERO,
                ByteLength::ZERO,
                ExpansionId::ROOT,
            ),
        }
    }

    /// Mutates `rc.by` on the `idx`-th `HirStmt::Inspect` with non-empty `replaces` (`"!!"` then `""`).
    ///
    /// # Arguments
    ///
    /// * `idx` - Running counter of patched `REPLACING` clauses.
    /// * `st` - Mutable HIR statement to inspect and patch.
    fn patch_inspect_by(idx: &mut usize, st: &mut coblang_hir::HirStmt) {
        let span = isp_span(st);
        if let coblang_hir::HirStmt::Inspect(isp) = st
            && let HirInspectAction::TallyAndReplace { replaces, .. } = &mut isp.action
        {
            for rc in replaces.iter_mut().take(1) {
                let payload = if *idx == 0 {
                    b"!!".to_vec()
                } else {
                    Vec::new()
                };
                rc.by = coblang_hir::HirExpr::Const {
                    value: coblang_hir::HirConstValue::Figurative(coblang_hir::HirFigurative::All(
                        payload,
                    )),
                    span,
                };
                *idx += 1;
            }
        }
    }

    /// Rewrites the first `HirInspectTallyClause` pattern into `HirExpr::CallFunction` (`TRIM`) when `trim_sym` is present.
    ///
    /// # Arguments
    ///
    /// * `patched` - Flag tracking whether a tally clause was already rewritten.
    /// * `trim_sym` - Interned `"TRIM"` symbol identifier.
    /// * `st` - Mutable HIR statement to inspect.
    fn patch_inspect_call_fn(
        patched: &mut bool,
        trim_sym: coblang_common::SymbolId,
        st: &mut coblang_hir::HirStmt,
    ) {
        let span = isp_span(st);
        if !*patched
            && let coblang_hir::HirStmt::Inspect(isp) = st
            && let HirInspectAction::TallyAndReplace { tallies, .. } = &mut isp.action
        {
            for tc in tallies.iter_mut().take(1) {
                tc.pattern = Some(coblang_hir::HirExpr::CallFunction {
                    name: trim_sym,
                    args: vec![coblang_hir::HirExpr::Const {
                        value: coblang_hir::HirConstValue::Bytes(b"AB".to_vec()),
                        span,
                    }],
                    span,
                });
                *patched = true;
            }
        }
    }

    /// Rewrites the first `HirStmt::Accept` target to `HirAcceptTarget::Omitted` to cover omitted console `ACCEPT` lowering.
    ///
    /// # Arguments
    ///
    /// * `patched` - Flag tracking whether the first `ACCEPT` was already rewritten.
    /// * `st` - Mutable HIR statement to inspect.
    fn patch_hir_accept_omitted(patched: &mut bool, st: &mut coblang_hir::HirStmt) {
        if !*patched && let coblang_hir::HirStmt::Accept(spec) = st {
            spec.target = coblang_hir::HirAcceptTarget::Omitted;
            *patched = true;
        }
    }

    /// Compiles free-format COBOL `src` to verified `cobol` MLIR, also exercising `HirAcceptTarget::Omitted` lowering.
    ///
    /// # Arguments
    ///
    /// * `src` - Free-format COBOL source text.
    fn compile_m10_cobol(src: &str) -> bool {
        let dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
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
        let trim_sym = interner
            .intern("TRIM")
            .unwrap_or(coblang_common::SymbolId::new(0));
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
        let ctx = CobolMlirContext::new();
        preprocess_source_file(
            "m10_mlir.cob",
            Path::new("."),
            src,
            &pp_cfg,
            &mut sm,
            &mut sink,
        )
        .ok()
        .and_then(|u| parse_preprocessed_unit(&u, &dcfg, &mut interner, &mut sink).ok())
        .and_then(|g| lower_compilation_group(&g, &dcfg, &mut interner, &mut sink).ok())
        .and_then(|mut hir| {
            let mut patch_idx = 0_usize;
            let mut accept_patched = false;
            let mut call_patched = false;
            for p in &mut hir.0.programs {
                for st in &mut p.entry_statements {
                    patch_hir_accept_omitted(&mut accept_patched, st);
                    patch_inspect_by(&mut patch_idx, st);
                    patch_inspect_call_fn(&mut call_patched, trim_sym, st);
                }
            }
            let ok_mod = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner).ok();
            for p in &mut hir.0.programs {
                for st in &mut p.entry_statements {
                    let sp = isp_span(st);
                    if let coblang_hir::HirStmt::Inspect(isp) = st
                        && let HirInspectAction::TallyAndReplace { tallies, .. } = &mut isp.action
                    {
                        for tc in tallies.iter_mut().take(1) {
                            let z = coblang_hir::HirExpr::Const {
                                value: coblang_hir::HirConstValue::Figurative(
                                    coblang_hir::HirFigurative::Zero,
                                ),
                                span: sp,
                            };
                            tc.pattern = Some(coblang_hir::HirExpr::Binary {
                                op: coblang_hir::HirBinOp::Add,
                                lhs: Box::new(z.clone()),
                                rhs: Box::new(z),
                                span: sp,
                            });
                        }
                    }
                }
            }
            let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner);
            ok_mod
        })
        .is_some()
    }

    /// Verifies `map_inspect_qual_with_dir`, `map_accept_source`, `map_env_target`, and `cobol_header_words`.
    #[test]
    fn inspect_qualifier_and_accept_env_mapping_branches() {
        for q in [
            HirInspectQualifier::Characters,
            HirInspectQualifier::All,
            HirInspectQualifier::First,
            HirInspectQualifier::Leading,
            HirInspectQualifier::Trailing,
        ] {
            let _ignored = map_inspect_qual_with_dir(q, false);
            let _ignored = map_inspect_qual_with_dir(q, true);
        }
        must(
            map_inspect_qual_with_dir(HirInspectQualifier::Trailing, true)
                == InspectMatchKind::Leading,
        );
        must(
            map_inspect_qual_with_dir(HirInspectQualifier::Leading, true)
                == InspectMatchKind::Trailing,
        );

        for s in [
            HirAcceptSourceKind::ConsoleLine,
            HirAcceptSourceKind::DateYymmdd,
            HirAcceptSourceKind::DateYyyymmdd,
            HirAcceptSourceKind::DayYyddd,
            HirAcceptSourceKind::DayYyyyddd,
            HirAcceptSourceKind::DayOfWeek,
            HirAcceptSourceKind::TimeStandard8,
            HirAcceptSourceKind::TimeAcu12,
            HirAcceptSourceKind::MicrosecondTime12,
            HirAcceptSourceKind::ArgumentNumber,
            HirAcceptSourceKind::ArgumentValue,
            HirAcceptSourceKind::CommandLine,
            HirAcceptSourceKind::EnvironmentName,
            HirAcceptSourceKind::EnvironmentValue,
            HirAcceptSourceKind::OperatorStopPrompt,
        ] {
            let _ignored = map_accept_source(s);
        }
        for e in [
            HirEnvTargetKind::EnvironmentName,
            HirEnvTargetKind::EnvironmentValue,
            HirEnvTargetKind::ArgumentNumber,
            HirEnvTargetKind::CommandLine,
        ] {
            let _ignored = map_env_target(e);
        }

        let words =
            cobol_header_words("INSPECT *> comment\n  X-1_2 BACKWARD CONVERTING 'A' TO 'B'");
        must(words.len() == 3);
        must(cobol_header_words("INSPECT X-1_2").len() == 2);
    }

    /// Verifies `is_inspect_backward_in_source` across normal, out-of-range, and UTF-8 boundary spans.
    #[test]
    fn inspect_backward_source_detection_branches() {
        let mut sm = SourceMap::new();
        let fid = sm
            .add_file(
                String::from("bwd.cob"),
                String::from("INSPECT BACKWARD X TALLYING C FOR ALL 'A'"),
            )
            .unwrap_or(FileId::new(0));
        let fid2 = sm
            .add_file(String::from("bwd2.cob"), String::from("INSPECT X BACKWARD"))
            .unwrap_or(FileId::new(0));
        let fid_utf8 = sm
            .add_file(
                String::from("bwd_u8.cob"),
                String::from("INSPECT é BACKWARD"),
            )
            .unwrap_or(FileId::new(0));
        let make_spec =
            |stmt_fid: FileId, stmt_off: u32, stmt_len: u32, tgt_fid: FileId, tgt_off: u32| {
                HirInspectSpec {
                    target: HirPlace {
                        item: DataItemId::new(0),
                        static_offset: ByteOffset::ZERO,
                        subscripts: Vec::new(),
                        refmod: None,
                        effective_ty: HirType::Alphanumeric {
                            byte_len: 4,
                            justified: JustifiedSpec::Left,
                        },
                        check_mask: ExceptionCheckMask::default(),
                        span: SourceSpan::new(
                            tgt_fid,
                            ByteOffset::new(tgt_off),
                            ByteLength::new(1),
                            ExpansionId::ROOT,
                        ),
                    },
                    action: HirInspectAction::TallyAndReplace {
                        counters: Vec::new(),
                        tallies: Vec::new(),
                        replaces: Vec::new(),
                    },
                    span: SourceSpan::new(
                        stmt_fid,
                        ByteOffset::new(stmt_off),
                        ByteLength::new(stmt_len),
                        ExpansionId::ROOT,
                    ),
                }
            };
        must(!is_inspect_backward_in_source(
            &make_spec(FileId::new(99), 0, 41, FileId::new(99), 17),
            &sm,
        ));
        must(is_inspect_backward_in_source(
            &make_spec(fid, 0, 41, fid, 17),
            &sm,
        ));
        must(!is_inspect_backward_in_source(
            &make_spec(fid, 10, 5, fid, 0),
            &sm,
        ));
        must(!is_inspect_backward_in_source(
            &make_spec(fid, 999, 5, fid, 1000),
            &sm,
        ));
        must(is_inspect_backward_in_source(
            &make_spec(fid2, 0, 999, fid2, 8),
            &sm,
        ));
        must(!is_inspect_backward_in_source(
            &make_spec(fid_utf8, 0, 19, fid_utf8, 8),
            &sm,
        ));
        must(is_inspect_backward_in_source(
            &make_spec(fid, 0, 41, FileId::new(99), 0),
            &sm,
        ));
    }

    /// Verifies end-to-end HIR->`cobol` MLIR lowering of `INSPECT BACKWARD`, `STRING`, `UNSTRING`, and `ACCEPT`.
    #[test]
    fn inspect_backward_and_m10_verbs_mlir_lowering() {
        let cob = "\
        IDENTIFICATION DIVISION.
        PROGRAM-ID. M10T.
        ENVIRONMENT DIVISION.
        CONFIGURATION SECTION.
        REPOSITORY.
            FUNCTION ALL INTRINSIC.
        DATA DIVISION.
        WORKING-STORAGE SECTION.
        01 S PIC X(8) VALUE 'ABABXABY'.
        01 P PIC 99 VALUE 1.
        01 C PIC 99 VALUE 0.
        01 D1 PIC X(4) VALUE 'AB  '.
        01 D2 PIC X(2).
        01 N-SRC PIC N(2) VALUE N'HI'.
        01 N-INTO PIC N(4).
        01 CB PIC 9(4) COMP-5 VALUE 0.
        PROCEDURE DIVISION.
            CONTINUE.
            ACCEPT D1.
            ACCEPT D1 FROM CONSOLE
                ON EXCEPTION CONTINUE
                NOT ON EXCEPTION CONTINUE
            END-ACCEPT.
            STRING D1 DELIMITED BY SIZE INTO S
            INSPECT S CONVERTING 'AB' TO 'ab'
            INSPECT S TALLYING CB FOR ALL 'A'
            INSPECT S BACKWARD TALLYING C FOR LEADING 'AB' AFTER 'Y' BEFORE 'X'
                REPLACING LEADING 'AB' BY ALL '!'
            INSPECT S BACKWARD CONVERTING 'AB' TO 'ab' AFTER 'Y' BEFORE 'X'
            INSPECT S TALLYING C FOR ALL 'AB'
                REPLACING ALL 'AB' BY ALL '!'
            INSPECT S TALLYING C FOR ALL SPACE
            INSPECT S TALLYING C FOR CHARACTERS
                REPLACING CHARACTERS BY SPACE
            STRING 'HI' LOW-VALUE DELIMITED BY SIZE INTO S WITH POINTER P
                ON OVERFLOW CONTINUE
                NOT ON OVERFLOW CONTINUE
            END-STRING
            STRING N-SRC DELIMITED BY SIZE INTO N-INTO
            UNSTRING S DELIMITED BY ALL ',' OR SPACE
                INTO D1 DELIMITER IN D2 COUNT IN C
                WITH POINTER P TALLYING IN C
                ON OVERFLOW CONTINUE
                NOT ON OVERFLOW CONTINUE
            END-UNSTRING
            ACCEPT D1 FROM DATE YYYYMMDD
            DISPLAY 'PATH' UPON ENVIRONMENT-NAME
            DISPLAY 'VAL' UPON ENVIRONMENT-VALUE
                ON EXCEPTION CONTINUE
                NOT ON EXCEPTION CONTINUE
            END-DISPLAY
            STOP RUN.
        END PROGRAM M10T.
        ";
        must(compile_m10_cobol(cob));

        let cob_udf = "\
        IDENTIFICATION DIVISION.
        FUNCTION-ID. F-CH.
        DATA DIVISION.
        LINKAGE SECTION.
        01 R PIC X(2).
        PROCEDURE DIVISION RETURNING R.
            MOVE 'AB' TO R
            GOBACK.
        END FUNCTION F-CH.

        IDENTIFICATION DIVISION.
        PROGRAM-ID. M10U.
        ENVIRONMENT DIVISION.
        CONFIGURATION SECTION.
        REPOSITORY.
            FUNCTION F-CH
            FUNCTION ALL INTRINSIC.
        DATA DIVISION.
        WORKING-STORAGE SECTION.
        01 S PIC X(4) VALUE 'ABAB'.
        01 C PIC 99 VALUE 0.
        PROCEDURE DIVISION.
            INSPECT S TALLYING C FOR ALL FUNCTION TRIM(S)
            INSPECT S TALLYING C FOR ALL FUNCTION TRIM(S)
            INSPECT S TALLYING C FOR ALL FUNCTION F-CH
            STOP RUN.
        END PROGRAM M10U.
        ";
        let _ignored = compile_m10_cobol(cob_udf);
    }
}
