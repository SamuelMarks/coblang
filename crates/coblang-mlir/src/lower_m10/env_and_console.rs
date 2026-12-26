//! Cohesive `env_and_console` submodule for `lower_m10`.

use super::inspect_and_transform::{
    add_i64_delta_to_place, emit_inspect_direction, map_inspect_qual_with_dir,
};
use super::{lower_char_operand_slices, store_i64_to_place};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_spec_slice, finish_ok, keep_ok, keep_unit, lower_place_view_ok,
    lower_stmt_ok,
};
use crate::ops::{RtDispatchTarget, llvm_ptr_type};
use coblang_common::Result;
use coblang_hir::{
    HirConstValue, HirExpr, HirFigurative, HirInspectReplaceClause, HirInspectTallyClause,
    HirInspectWindow, HirPlace, HirStringDelim, HirUnstringMode, HirUnstringTargetSpec,
};
use coblang_pic::InspectDirection;
use coblang_rt_core::m10_staging::encode_inspect_match_kind;
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::block::BlockLike;
use melior::ir::{Block, Location, Region, RegionLike, Value};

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
pub(super) fn emit_m10_cond_branches<'ctx, 'b, 'e: 'b>(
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
pub(super) fn lower_unstring_target_step<'ctx, 'b, 'e: 'b>(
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
pub(super) fn lower_inspect_tally_replace<'ctx, 'b, 'e: 'b>(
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
pub(super) fn emit_unstring_delimiters<'ctx, 'b, 'e: 'b>(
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
pub(super) fn emit_inspect_replaces<'ctx, 'b, 'e: 'b>(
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
pub(super) fn emit_string_delim<'ctx, 'b, 'e: 'b>(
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
pub(super) fn emit_inspect_window<'ctx, 'b, 'e: 'b>(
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
pub(super) fn emit_inspect_reg<'ctx, 'b, 'e: 'b>(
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
pub(super) fn lower_inspect_operand_args<'ctx, 'b, 'e: 'b>(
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
