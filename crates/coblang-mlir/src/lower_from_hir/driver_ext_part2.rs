//! Cohesive `driver_ext_part2` submodule for `lower_from_hir`.

use super::fast_edit_display::prog_has_marker_item;
use super::place_views::{clamp_count_i64, eval_odo_dim_checked};
use super::storage_globals::{emit_deferred_bss_startup, has_independent_segment_alter};
use super::{
    BodyExecContext, ModuleLowerState, ProgramBodySharedEnv, ProgramBodySpec, ProgramLowerCtx,
    append_val, emit_const_slice, emit_i32, emit_i64, emit_rt_call, emit_storage_ptr, finish_ok,
    keep_ok, keep_unit,
};
use crate::ops::{RtDispatchTarget, llvm_ptr_type};
use crate::storage_init::format_hir_decimal_ascii;
use coblang_common::{DataItemId, Result, SourceSpan};
use coblang_hir::{
    HirConstValue, HirDataItem, HirFigurative, HirInitialState, HirOccursDim, HirPlace, HirProgram,
    HirRecursivity, HirStmt,
};
use coblang_rt_core::field_ops::RuntimeMoveSourceKind;
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm};
use melior::ir::attribute::TypeAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Type, Value};

/// Evaluates the clamped dynamic byte length of a `PIC L ... DEPENDING ON` item.
///
/// # Arguments
///
/// * `dep_pair` - `(dep_id, filler_ord)` metadata from `pic_l_depending`.
/// * `static_elem_len` - Maximum static byte capacity.
/// * `place` - Accessed [`HirPlace`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn eval_pic_l_depending_len<'ctx, 'b, 'e: 'b>(
    dep_pair: (DataItemId, u32),
    static_elem_len: u32,
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let (dep_id, filler_ord) = dep_pair;
    let bound_max = static_elem_len.max(1);
    let synth_dim = HirOccursDim {
        min: 1,
        max: bound_max,
        element_byte_stride: 1,
        depending_on: Some(dep_id),
        keys: Vec::new(),
        indexed_by: Vec::new(),
    };
    let filler_lbl = format!("FILLER {filler_ord}");
    let raw_odo = keep_ok(
        eval_odo_dim_checked(
            (&synth_dim, &filler_lbl),
            place.check_mask,
            place.span,
            block,
            prog_ctx,
            state,
        ),
        None,
        state,
    )
    .unwrap_or(prog_ctx.fallback_val);
    clamp_count_i64(raw_odo, bound_max, block, prog_ctx, state, loc)
}

/// Resolves the runtime `USING` parameter slot index for a `PIC X ANY LENGTH` formal item.
///
/// # Arguments
///
/// * `item_id` - Target [`DataItemId`] referenced by a place expression.
/// * `prog_ctx` - Active program lowering context.
#[must_use]
pub(super) fn find_any_length_using_slot(
    item_id: DataItemId,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
) -> Option<usize> {
    prog_ctx
        .prog
        .using_params
        .iter()
        .filter(|p| p.source == coblang_hir::HirParamSource::Using)
        .enumerate()
        .find(|(_, p)| {
            p.item == item_id && p.length_mode == coblang_hir::HirParamLengthMode::AnyLength
        })
        .map(|(ord, _)| ord + usize::from(prog_ctx.is_udf_unit()))
}

/// Computes the remaining byte extent from `item`'s offset to the end of its enclosing root `01` group.
///
/// # Arguments
///
/// * `item` - Subordinate [`HirDataItem`] being reference-modified.
/// * `prog` - Enclosing [`HirProgram`].
/// * `static_elem_len` - Fallback static element byte size.
#[must_use]
pub(super) fn compute_root_group_remaining_extent(
    item: &HirDataItem,
    prog: &HirProgram,
    static_elem_len: u32,
) -> u32 {
    let mut root = item;
    for _ in 0..prog.data_items.len() {
        let Some(p) = root
            .parent
            .and_then(|pid| prog.data_items.get(pid.as_u32() as usize))
        else {
            break;
        };
        root = p;
    }
    root.total_byte_size
        .saturating_sub(item.byte_offset.as_u32())
        .max(static_elem_len)
}

/// Emits program-entry startup prologues (M11, M12, M13, M20, deferred `.bss`) or paragraph debug reset.
///
/// # Arguments
///
/// * `spec` - Per-body [`ProgramBodySpec`].
/// * `env` - Shared [`ProgramBodySharedEnv`].
/// * `entry_block` - Body entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Body source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if emitting any startup prologue call fails.
pub(super) fn emit_body_startup_prologues<'ctx, 'b, 'e: 'b>(
    spec: &ProgramBodySpec<'_>,
    env: &ProgramBodySharedEnv<'_>,
    entry_block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if spec.body_ctx == BodyExecContext::ProgramEntry {
        if env.prog.initial_state == HirInitialState::ResetInitial
            || env.prog.recursivity == HirRecursivity::Recursive
        {
            let rc_ptr = emit_storage_ptr(
                &prog_ctx.rc_slot_sym,
                0,
                4,
                entry_block,
                prog_ctx,
                state,
                loc,
            );
            let z32 = emit_i32(0, entry_block, prog_ctx, state, loc);
            let _ignored = entry_block.append_operation(llvm::store(
                state.ctx.raw(),
                z32,
                rc_ptr,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
        keep_unit(
            crate::lower_m12::emit_m12_module_enter(entry_block, prog_ctx, state, loc),
            state,
        );
        keep_unit(
            crate::lower_m13::emit_m13_recursive_prologue(
                env.canon_sym,
                entry_block,
                prog_ctx,
                state,
                loc,
            ),
            state,
        );
        keep_unit(
            crate::lower_m11::emit_external_roots_startup(
                &env.storage.roots,
                entry_block,
                prog_ctx,
                state,
                loc,
            ),
            state,
        );
    }
    if let Some((guard_sym, roots)) = spec.bss_startup {
        keep_unit(
            emit_deferred_bss_startup(guard_sym, roots, entry_block, prog_ctx, state, loc),
            state,
        );
    }
    if spec.body_ctx == BodyExecContext::ProgramEntry {
        keep_unit(
            crate::lower_m11::emit_m11_program_entry_prologue(entry_block, prog_ctx, state, loc),
            state,
        );
        if !prog_ctx.is_udf_unit() {
            keep_unit(
                emit_program_entry_mode_turns(env.prog, entry_block, prog_ctx, state, loc),
                state,
            );
        }
        let oo_regs = std::mem::take(&mut state.oo_regs);
        let res =
            crate::lower_m20::emit_m20_oo_startup(&oo_regs, entry_block, prog_ctx, state, loc);
        state.oo_regs = oo_regs;
        keep_unit(res, state);
    }
    if let BodyExecContext::Paragraph { pid, .. } = spec.body_ctx
        && state.m13_units.get(&env.prog.id).is_some_and(|u| {
            u.debugging_mode == coblang_hir::HirDebugCompileMode::WithDebuggingMode
        })
        && let Some(p) = env.prog.procedures.get(pid as usize)
        && !starts_with_user_debug_trace(&p.statements)
        && !(p.kind == coblang_hir::HirProcKind::SectionHeader && p.statements.is_empty())
    {
        let zero_32 = emit_i32(0, entry_block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M13DebugSetSuppress,
            &[zero_32],
            entry_block,
            prog_ctx,
            state,
            loc,
        );
    }
    if has_independent_segment_alter(env.prog, env.alterable_procs) {
        keep_unit(
            emit_segment_alter_prologue(spec.body_ctx, entry_block, prog_ctx, state, loc),
            state,
        );
    }
    finish_ok((), state)
}

/// Returns `true` when `stmts` starts with a user-visible NIST `DB` [`HirStmt::DebugTrace`]
/// rather than an internal `__M13_RT__:*` runtime hook or ordinary statement.
///
/// # Arguments
///
/// * `stmts` - Paragraph body statement slice.
pub(super) fn starts_with_user_debug_trace(stmts: &[HirStmt]) -> bool {
    let Some(HirStmt::DebugTrace(dt)) = stmts.first() else {
        return false;
    };
    !dt.line_text.starts_with("__M13_RT__:")
}

/// Emits per-program `-98` (`NO_FAST_COMPARE`) and `-97` (`GNU_DEBUG_NUMERIC`) runtime turn flags on entry.
///
/// # Arguments
///
/// * `prog` - Source [`HirProgram`].
/// * `entry_block` - Body entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Entry source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if emitting `M13SetTurn` dispatches fails.
pub(super) fn emit_program_entry_mode_turns<'ctx, 'b, 'e: 'b>(
    prog: &HirProgram,
    entry_block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let fast_cmp_mode = i32::from(!prog_has_marker_item(
        prog,
        state.interner,
        "__COBLANG_NO_FAST_COMPARE",
    ));
    let fc_id = emit_i32(-98, entry_block, prog_ctx, state, loc);
    let fc_val = emit_i32(fast_cmp_mode, entry_block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M13SetTurn,
        &[fc_id, fc_val],
        entry_block,
        prog_ctx,
        state,
        loc,
    );
    let gnu_dbg_num = i32::from(prog_has_marker_item(
        prog,
        state.interner,
        "__COBLANG_GNU_DEBUG_NUMERIC",
    ));
    let gn_id = emit_i32(-97, entry_block, prog_ctx, state, loc);
    let gn_val = emit_i32(gnu_dbg_num, entry_block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M13SetTurn,
        &[gn_id, gn_val],
        entry_block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Conditionally resets `ALTER`able `GO TO` slots in segment `seg` when `entered_fresh` is true.
///
/// # Arguments
///
/// * `seg` - Independent segment priority (`>= 50`).
/// * `entered_fresh` - Boolean `i1` value indicating segment transition.
/// * `i32_ty` - 32-bit integer MLIR type.
/// * `block` - Body entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Body source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if emitting storage pointers for `ALTER` slots fails.
pub(super) fn emit_independent_segment_reset<'ctx, 'b, 'e: 'b>(
    seg: u8,
    entered_fresh: Value<'ctx, 'b>,
    i32_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    for (&alt_pid, &init_tgt) in prog_ctx.alterable_procs {
        let in_same_seg = prog_ctx
            .prog
            .procedures
            .get(alt_pid as usize)
            .is_some_and(|p| p.segment_priority == seg);
        if !in_same_seg {
            continue;
        }
        let asym = format!("__cobol_alter_{}_{alt_pid}", prog_ctx.canon_sym);
        let a_ptr = emit_storage_ptr(&asym, 0, 4, block, prog_ctx, state, loc);
        let cur_tgt = append_val(
            block,
            llvm::load(
                state.ctx.raw(),
                a_ptr,
                i32_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        );
        let init_v = emit_i32(init_tgt, block, prog_ctx, state, loc);
        let next_tgt = append_val(
            block,
            arith::select(entered_fresh, init_v, cur_tgt, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            state.ctx.raw(),
            next_tgt,
            a_ptr,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    finish_ok((), state)
}

/// Updates `@__cobol_active_seg_<sym>` and resets `ALTER`able `GO TO` slots when freshly entering an independent segment (`>= 50`).
///
/// # Arguments
///
/// * `body_ctx` - Active [`BodyExecContext`].
/// * `block` - Body entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Body source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if emitting segment state or `ALTER` reset pointers fails.
pub(super) fn emit_segment_alter_prologue<'ctx, 'b, 'e: 'b>(
    body_ctx: BodyExecContext,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
    let seg_sym = format!("__cobol_active_seg_{}", prog_ctx.canon_sym);
    let seg_ptr = emit_storage_ptr(&seg_sym, 0, 4, block, prog_ctx, state, loc);
    match body_ctx {
        BodyExecContext::ProgramEntry => {
            let neg_one = emit_i32(-1, block, prog_ctx, state, loc);
            let _ignored = block.append_operation(llvm::store(
                state.ctx.raw(),
                neg_one,
                seg_ptr,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
        BodyExecContext::EntryHelper => {
            let zero = emit_i32(0, block, prog_ctx, state, loc);
            let _ignored = block.append_operation(llvm::store(
                state.ctx.raw(),
                zero,
                seg_ptr,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
        BodyExecContext::Paragraph { pid, .. } => {
            let seg = prog_ctx
                .prog
                .procedures
                .get(pid as usize)
                .map_or(0, |p| p.segment_priority);
            let seg_i32 = emit_i32(i32::from(seg), block, prog_ctx, state, loc);
            if seg >= 50 {
                let prev_seg = append_val(
                    block,
                    llvm::load(
                        state.ctx.raw(),
                        seg_ptr,
                        i32_ty,
                        loc,
                        llvm::LoadStoreOptions::new(),
                    ),
                    prog_ctx.fallback_val,
                );
                let _ignored = block.append_operation(llvm::store(
                    state.ctx.raw(),
                    seg_i32,
                    seg_ptr,
                    loc,
                    llvm::LoadStoreOptions::new(),
                ));
                let entered_fresh = append_val(
                    block,
                    arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, prev_seg, seg_i32, loc),
                    prog_ctx.fallback_val,
                );
                keep_unit(
                    emit_independent_segment_reset(
                        seg,
                        entered_fresh,
                        i32_ty,
                        block,
                        prog_ctx,
                        state,
                        loc,
                    ),
                    state,
                );
            } else {
                let _ignored = block.append_operation(llvm::store(
                    state.ctx.raw(),
                    seg_i32,
                    seg_ptr,
                    loc,
                    llvm::LoadStoreOptions::new(),
                ));
            }
        }
    }
    finish_ok((), state)
}

/// Queries the caller-supplied runtime byte size of an `ANY LENGTH` `LINKAGE` parameter slot.
///
/// # Arguments
///
/// * `slot_idx` - Zero-based parameter slot index in `GetCallParam`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if emitting the `GetCallParam` runtime call fails.
pub(super) fn load_any_length_param_size<'ctx, 'b, 'e: 'b>(
    slot_idx: usize,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let one_e = emit_i64(1, prog_ctx.entry_block, prog_ctx, state, loc);
    let sz_slot = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            one_e,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        raw,
        z64,
        sz_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let idx_v = emit_i64(
        i64::try_from(slot_idx).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::GetCallParam,
        &[idx_v, sz_slot],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok(
        append_val(
            block,
            llvm::load(raw, sz_slot, i64_ty, loc, llvm::LoadStoreOptions::new()),
            prog_ctx.fallback_val,
        ),
        state,
    )
}

/// Emits `CheckSub` bounds validation and non-fatal `EC-BOUND-SUBSCRIPT` clamping for one dimension.
///
/// # Arguments
///
/// * `dim_bounds` - `(idx_val, static_max, odo_opt)` tuple for the subscript dimension.
/// * `diag_site` - `(is_fatal, loc_ptr, loc_len, span)` diagnostic metadata.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if emitting `CheckSub` or exception location arming fails.
pub(super) fn emit_checked_subscript_dim<'ctx, 'b, 'e: 'b>(
    dim_bounds: (Value<'ctx, 'b>, u32, Option<Value<'ctx, 'b>>),
    diag_site: (
        Value<'ctx, 'b>,
        Value<'ctx, 'b>,
        Value<'ctx, 'b>,
        SourceSpan,
    ),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let (mut idx_val, static_max, odo_opt) = dim_bounds;
    let (is_fatal, loc_ptr, loc_len, span) = diag_site;
    let active_max_opt = odo_opt.map_or_else(
        || {
            if static_max == u32::MAX {
                None
            } else {
                Some(emit_i64(i64::from(static_max), block, prog_ctx, state, loc))
            }
        },
        Some,
    );
    if let Some(max_val) = active_max_opt {
        if prog_ctx.has_ec_tracking {
            crate::lower_m13::emit_arm_stmt_location("", span, block, prog_ctx, state, loc);
        }
        let sub_rc = emit_rt_call(
            RtDispatchTarget::CheckSub,
            &[idx_val, max_val, is_fatal, loc_ptr, loc_len],
            block,
            prog_ctx,
            state,
            loc,
        );
        if prog_ctx.has_ec_tracking {
            let two_32 = emit_i32(2, block, prog_ctx, state, loc);
            let is_clamped = append_val(
                block,
                arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, sub_rc, two_32, loc),
                prog_ctx.fallback_val,
            );
            let one_64 = emit_i64(1, block, prog_ctx, state, loc);
            idx_val = append_val(
                block,
                arith::select(is_clamped, one_64, idx_val, loc),
                prog_ctx.fallback_val,
            );
        }
    }
    finish_ok(idx_val, state)
}

/// Lowers a [`HirConstValue`] literal or figurative constant into `MoveDesc` source SSA arguments.
///
/// # Arguments
///
/// * `value` - HIR constant literal or figurative constant.
/// * `empty_spec` - `(empty_ptr, zero_i64)` sentinel slice for literal sources without field specs.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if interning constant literal bytes or parsing floating literals fails.
pub(super) fn lower_const_move_source_args<'ctx, 'b, 'e: 'b>(
    value: &HirConstValue,
    empty_spec: (Value<'ctx, 'b>, Value<'ctx, 'b>),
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
    let (empty_ptr, zero_i64) = empty_spec;
    match value {
        HirConstValue::Bytes(bytes) => {
            let (p, l) = emit_const_slice(bytes, block, prog_ctx, state, loc);
            let k = emit_i32(
                RuntimeMoveSourceKind::AlphanumericLiteral.to_abi_code(),
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok((k, p, l, empty_ptr, zero_i64))
        }
        HirConstValue::NationalBytes(be_bytes) => crate::lower_m17::emit_m17_const_move_args(
            be_bytes,
            RuntimeMoveSourceKind::NationalLiteral,
            block,
            prog_ctx,
            state,
            loc,
        ),
        HirConstValue::Utf8Bytes(u8_bytes) => crate::lower_m17::emit_m17_const_move_args(
            u8_bytes,
            RuntimeMoveSourceKind::Utf8Literal,
            block,
            prog_ctx,
            state,
            loc,
        ),
        HirConstValue::Figurative(fig) => {
            let (rk, pat): (RuntimeMoveSourceKind, &[u8]) = match fig {
                HirFigurative::Zero => (RuntimeMoveSourceKind::FigZero, &[]),
                HirFigurative::Space => (RuntimeMoveSourceKind::FigSpace, &[]),
                HirFigurative::HighValue => (RuntimeMoveSourceKind::FigHigh, &[]),
                HirFigurative::LowValue => (RuntimeMoveSourceKind::FigLow, &[]),
                HirFigurative::Quote => (RuntimeMoveSourceKind::FigQuote, &[]),
                HirFigurative::Null => (RuntimeMoveSourceKind::FigNull, &[]),
                HirFigurative::All(p) => (RuntimeMoveSourceKind::FigAll, p.as_slice()),
            };
            let (p, l) = emit_const_slice(pat, block, prog_ctx, state, loc);
            let k = emit_i32(rk.to_abi_code(), block, prog_ctx, state, loc);
            Ok((k, p, l, empty_ptr, zero_i64))
        }
        HirConstValue::Decimal { text, scale, sign } => {
            let raw = state.interner.resolve_original(*text).unwrap_or("0");
            let ascii = format_hir_decimal_ascii(raw, *scale, *sign);
            let (p, l) = emit_const_slice(ascii.as_bytes(), block, prog_ctx, state, loc);
            let k = emit_i32(
                RuntimeMoveSourceKind::DecimalAscii.to_abi_code(),
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok((k, p, l, empty_ptr, zero_i64))
        }
        HirConstValue::Float(sym) => {
            let raw = state.interner.resolve_original(*sym).unwrap_or("0");
            let ascii = raw.trim().replace(',', ".");
            let (p, l) = emit_const_slice(ascii.as_bytes(), block, prog_ctx, state, loc);
            let k = emit_i32(
                RuntimeMoveSourceKind::DecimalAscii.to_abi_code(),
                block,
                prog_ctx,
                state,
                loc,
            );
            finish_ok((k, p, l, empty_ptr, zero_i64), state)
        }
    }
}
