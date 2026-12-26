//! Cohesive `storage_globals` submodule for `lower_from_hir`.

use super::driver_ext::{compute_place_item_lengths, resolve_active_proc_label};
use super::driver_ext_part2::emit_body_startup_prologues;
use super::fast_moves::compute_slide_offset_delta;
use super::place_views::{lower_place_subscripts, try_lower_special_place_view};
use super::{
    BodyExecContext, DeferredBssAction, DeferredBssRoot, EntryValuePool, LoweredPlaceView,
    LoweringUnitKind, ModuleLowerState, ProgramBodySharedEnv, ProgramBodySpec, ProgramLowerCtx,
    RefModBaseView, append_val, dummy_place_view, eval_expr_as_i64, finish_ok, keep_ok, keep_unit,
    lower_move_source_args, lower_place_refmod, lower_stmt, lower_stmt_slice, unimpl,
};
use crate::cfg_perform::PERFORM_STACK_STORAGE_BYTES;
use crate::fast_decimal::compute_non_aliased_fast_items;
use crate::ops::{
    CobolFieldViewOp, CobolGobackOp, CobolInitOp, CobolPerformRangeOp, CobolProgramOp,
    CobolRtDispatchOp, CobolStorageOp, EntryConventionMode, FieldAttrDesc, GobackMode, InitPolicy,
    InitialStateMode, RecursivityMode, RtDispatchTarget, StorageKind, llvm_ptr_type,
};
use crate::storage_init::{ProgramStoragePlan, make_runtime_field_spec};
use coblang_common::{FeatureTag, PointerByteWidth, Result, SourceSpan};
use coblang_hir::{
    HirExpr, HirInitialState, HirOdoSlideMode, HirPerformStyle, HirPlace, HirProgram,
    HirRecursivity, HirStmt, HirType, Signedness,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::IntegerAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Operation, Region, RegionLike, Type, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

/// Recursively collects `from_proc` IDs referenced in any [`HirStmt::Alter`] inside `stmts`.
///
/// # Arguments
///
/// * `stmts` - Statement slice to inspect.
/// * `out` - Set of alterable paragraph IDs.
pub(super) fn scan_stmts_for_alter(stmts: &[HirStmt], out: &mut BTreeSet<u32>) {
    for st in stmts {
        match st {
            HirStmt::Alter { pairs, .. } => {
                for (from_p, _) in pairs {
                    let _ignored = out.insert(from_p.as_u32());
                }
            }
            HirStmt::If {
                then_body,
                else_body,
                ..
            } => {
                scan_stmts_for_alter(then_body, out);
                scan_stmts_for_alter(else_body, out);
            }
            HirStmt::Loop {
                body, cycle_step, ..
            } => {
                scan_stmts_for_alter(body, out);
                scan_stmts_for_alter(cycle_step, out);
            }
            HirStmt::Sentence { body, .. } => scan_stmts_for_alter(body, out),
            HirStmt::AssignArith {
                on_size_error,
                not_on_size_error,
                ..
            } => {
                scan_stmts_for_alter(on_size_error, out);
                scan_stmts_for_alter(not_on_size_error, out);
            }
            HirStmt::DivideRemainder(spec) => {
                scan_stmts_for_alter(&spec.on_size_error, out);
                scan_stmts_for_alter(&spec.not_on_size_error, out);
            }
            HirStmt::Accept(spec) => {
                scan_stmts_for_alter(&spec.on_exception, out);
                scan_stmts_for_alter(&spec.not_on_exception, out);
            }
            HirStmt::StringVerb(spec) => {
                scan_stmts_for_alter(&spec.on_overflow, out);
                scan_stmts_for_alter(&spec.not_on_overflow, out);
            }
            HirStmt::Unstring(spec) => {
                scan_stmts_for_alter(&spec.on_overflow, out);
                scan_stmts_for_alter(&spec.not_on_overflow, out);
            }
            HirStmt::Call(spec) => {
                scan_stmts_for_alter(&spec.on_exception, out);
                scan_stmts_for_alter(&spec.not_on_exception, out);
            }
            _ => {}
        }
    }
}

/// Emits zero-heap-allocation `PerformStack` / `PerformContinuationSlot` and `ALTER` globals for `prog`.
///
/// # Arguments
///
/// * `prog` - Enclosing HIR program.
/// * `canon_sym` - Mangled program symbol.
/// * `alterable_procs` - Discovered `ALTER`able paragraph map.
/// * `prog_loc` - Program source location.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if constructing any `PERFORM`, `ALTER`, or segment global fails.
pub(super) fn emit_perform_and_alter_globals(
    prog: &HirProgram,
    canon_sym: &str,
    alterable_procs: &BTreeMap<u32, i32>,
    prog_loc: Location<'_>,
    state: &ModuleLowerState<'_, '_>,
) -> Result<()> {
    keep_unit(
        crate::lower_m11::emit_cancel_pending_global(canon_sym, prog_loc, state),
        state,
    );
    if !prog.procedures.is_empty() {
        let (pfm_sym, pfm_bytes) = match prog.perform_style {
            HirPerformStyle::IsoStack => (
                format!("__cobol_pfm_stk_{canon_sym}"),
                PERFORM_STACK_STORAGE_BYTES,
            ),
            HirPerformStyle::OsVsContinuation => {
                let n = u32::try_from(prog.procedures.len()).unwrap_or(1).max(1);
                (
                    format!("__cobol_pfm_slots_{canon_sym}"),
                    n.saturating_mul(4),
                )
            }
        };
        let pfm_op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &pfm_sym,
                storage_kind: StorageKind::Working,
                byte_size: pfm_bytes,
                alignment: 4,
                init_bytes: &[0],
            }
            .build(state.ctx, prog_loc),
            prog_loc,
        );
        let _ignored = state.module.body().append_operation(pfm_op);
    }

    for (&pid, &init_target) in alterable_procs {
        let asym = format!("__cobol_alter_{canon_sym}_{pid}");
        let init_bytes = if state.target_endianness.is_big_endian() {
            init_target.to_be_bytes()
        } else {
            init_target.to_le_bytes()
        };
        let a_op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &asym,
                storage_kind: StorageKind::Working,
                byte_size: 4,
                alignment: 4,
                init_bytes: &init_bytes,
            }
            .build(state.ctx, prog_loc),
            prog_loc,
        );
        let _ignored = state.module.body().append_operation(a_op);
    }
    if has_independent_segment_alter(prog, alterable_procs) {
        let seg_sym = format!("__cobol_active_seg_{canon_sym}");
        let neg_one = (-1_i32).to_ne_bytes();
        let seg_op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &seg_sym,
                storage_kind: StorageKind::Working,
                byte_size: 4,
                alignment: 4,
                init_bytes: &neg_one,
            }
            .build(state.ctx, prog_loc),
            prog_loc,
        );
        let _ignored = state.module.body().append_operation(seg_op);
    }
    finish_ok((), state)
}

/// Returns `true` when `prog` has at least one `ALTER`able procedure in an independent segment (`>= 50`).
///
/// # Arguments
///
/// * `prog` - Enclosing [`HirProgram`].
/// * `alterable_procs` - Discovered `ALTER`able paragraph map.
pub(super) fn has_independent_segment_alter(
    prog: &HirProgram,
    alterable_procs: &BTreeMap<u32, i32>,
) -> bool {
    alterable_procs.keys().any(|&pid| {
        prog.procedures
            .get(pid as usize)
            .is_some_and(|p| p.segment_priority >= 50)
    })
}

/// Emits one `CobolProgramOp` (either the main program entry or a paragraph helper).
///
/// # Arguments
///
/// * `spec` - Per-body [`ProgramBodySpec`].
/// * `env` - Shared [`ProgramBodySharedEnv`].
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if span resolution, statement lowering, or `cobol.program` building fails.
pub(super) fn emit_program_or_para_body(
    spec: &ProgramBodySpec<'_>,
    env: &ProgramBodySharedEnv<'_>,
    state: &mut ModuleLowerState<'_, '_>,
) -> Result<()> {
    let (sym_name, _, rc_slot_sym) = spec.syms;
    let loc = state.loc_or_unknown(spec.span);
    let region = Region::new();
    let entry_block = region.append_block(Block::new(&[]));

    let i32_ty = IntegerType::new(state.ctx.raw(), 32).into();
    let seed_op = arith::constant(
        state.ctx.raw(),
        IntegerAttribute::new(i32_ty, 0).into(),
        loc,
    );
    let appended_seed = entry_block.append_operation(seed_op);
    for seed_val in (0..1).filter_map(|i| appended_seed.result(i).ok().map(Into::into)) {
        let mut init_pool = EntryValuePool::default();
        init_pool.i32_consts.insert(0, seed_val);
        let unit_kind = if state.udf_unit_ids.contains(&env.prog.id) {
            LoweringUnitKind::UserDefinedFunction
        } else {
            LoweringUnitKind::Program
        };
        let has_ec_declaratives = env.cobol2014.raising_spec.is_some()
            || state
                .m13_units
                .get(&env.prog.id)
                .is_some_and(|u| !u.ec_declaratives.is_empty());
        let has_ec_tracking = has_ec_declaratives
            || env
                .prog
                .entry_statements
                .iter()
                .chain(env.prog.procedures.iter().flat_map(|p| p.statements.iter()))
                .any(|s| matches!(s, HirStmt::SetTurn(_) | HirStmt::CheckException(_)));
        let active_proc_label = resolve_active_proc_label(spec.body_ctx, env.prog, state.interner);
        let prog_ctx = ProgramLowerCtx {
            prog: env.prog,
            pointer_width: state.pointer_width,
            target_endianness: state.target_endianness,
            rc_slot_sym: String::from(rc_slot_sym),
            idx_scratch_sym: String::from("__coblang_idx_scratch"),
            return_code_item_id: env.return_code_item_id,
            storage: env.storage,
            cobol2014: env.cobol2014,
            local_children: env.local_children,
            canon_sym: String::from(env.canon_sym),
            body_ctx: spec.body_ctx,
            unit_kind,
            has_ec_tracking,
            has_ec_declaratives,
            active_proc_label,
            alterable_procs: env.alterable_procs,
            entry_block: &entry_block,
            seed_anchor: appended_seed,
            fallback_val: seed_val,
            entry_pool: RefCell::new(init_pool),
            cond_stmt_span: std::cell::Cell::new(None),
            non_aliased_fast_items: compute_non_aliased_fast_items(env.prog),
            hoisted_loop_decimals: RefCell::new(BTreeMap::new()),
        };
        keep_unit(
            emit_body_startup_prologues(spec, env, &entry_block, &prog_ctx, state, loc),
            state,
        );
        state.last_emitted_stmt_trace = None;
        lower_stmt_slice(spec.stmts, &entry_block, &prog_ctx, state)?;
        if let Some((sp, ep)) = spec.trailing_range {
            let target_prog_opt = (sym_name != env.canon_sym).then_some(env.canon_sym);
            let pr_op = crate::ops::unwrap_built_op(
                CobolPerformRangeOp {
                    start_proc: sp,
                    end_proc: ep,
                }
                .build_with_target_prog(target_prog_opt, state.ctx, loc),
                loc,
            );
            let _ignored = entry_block.append_operation(pr_op);
        }
        if spec.body_ctx == BodyExecContext::ProgramEntry {
            emit_program_entry_epilogue(spec.span, &entry_block, &prog_ctx, state, loc);
        }
    }

    let end_mode = match spec.body_ctx {
        BodyExecContext::ProgramEntry => GobackMode::ExitProgram,
        BodyExecContext::EntryHelper | BodyExecContext::Paragraph { .. } => {
            GobackMode::ParaFallthrough
        }
    };
    let fallthrough =
        crate::ops::unwrap_built_op(CobolGobackOp { mode: end_mode }.build(state.ctx, loc), loc);
    let _ignored = entry_block.append_operation(fallthrough);
    append_built_cobol_program_op(spec, env, region, state, loc)
}

/// Synchronizes `RETURNING` outputs and implicit fallthrough debug hooks at the end of a `ProgramEntry` body.
///
/// # Arguments
///
/// * `span` - Owning program [`SourceSpan`].
/// * `entry_block` - Program entry [`Block`].
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_program_entry_epilogue<'ctx, 'b, 'e: 'b>(
    span: SourceSpan,
    entry_block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    if prog_ctx.is_udf_unit() {
        keep_unit(
            crate::lower_m11::emit_udf_returning_len_sync(entry_block, prog_ctx, state, loc),
            state,
        );
    } else {
        keep_unit(
            crate::lower_m13::emit_implicit_fallthrough_debug_epilogue(
                span,
                entry_block,
                prog_ctx,
                state,
                loc,
            ),
            state,
        );
        keep_unit(
            crate::lower_m11::emit_returning_item_sync(entry_block, prog_ctx, state, loc),
            state,
        );
    }
}

/// Builds and appends the `CobolProgramOp` wrapping `region` to `state.module`.
///
/// # Arguments
///
/// * `spec` - Per-body [`ProgramBodySpec`].
/// * `env` - Shared [`ProgramBodySharedEnv`].
/// * `region` - Populated MLIR body region.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Propagates MLIR operation construction errors.
pub(super) fn append_built_cobol_program_op<'ctx>(
    spec: &ProgramBodySpec<'_>,
    env: &ProgramBodySharedEnv<'_>,
    region: Region<'ctx>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (sym_name, raw_c_alias, rc_slot_sym) = spec.syms;
    let initial_state = match env.prog.initial_state {
        HirInitialState::RetainStorage => InitialStateMode::Retained,
        HirInitialState::ResetInitial => InitialStateMode::Initial,
    };
    let recursivity = match env.prog.recursivity {
        HirRecursivity::NonRecursive => RecursivityMode::NonRecursive,
        HirRecursivity::Recursive => RecursivityMode::Recursive,
    };
    let c_abi_sig = if spec.body_ctx == BodyExecContext::ProgramEntry && !raw_c_alias.is_empty() {
        encode_program_c_abi_params(env.prog, env.storage, state.pointer_width)
    } else {
        String::new()
    };
    let prog_op = crate::ops::unwrap_built_op(
        CobolProgramOp {
            sym_name: String::from(sym_name),
            raw_c_alias: String::from(raw_c_alias),
            rc_slot_sym: String::from(rc_slot_sym),
            initial_state,
            recursivity,
            entry_convention: EntryConventionMode::Cobol,
            body: region,
        }
        .build_with_c_abi_params(&c_abi_sig, state.ctx, loc),
        loc,
    );
    let _ignored = state.module.body().append_operation(prog_op);
    finish_ok((), state)
}

/// Encodes the C-ABI parameter signature of `prog.using_params` for `raw_c_alias` wrapper generation.
///
/// # Arguments
///
/// * `prog` - Enclosing [`HirProgram`] (or alternate `ENTRY` clone).
/// * `storage` - Solved [`ProgramStoragePlan`].
/// * `ptr_width` - Target pointer storage width (`Bytes4` vs `Bytes8`).
pub(super) fn encode_program_c_abi_params(
    prog: &HirProgram,
    storage: &ProgramStoragePlan,
    ptr_width: PointerByteWidth,
) -> String {
    let mut parts = Vec::new();
    for up in &prog.using_params {
        if up.source != coblang_hir::HirParamSource::Using {
            continue;
        }
        let item_loc = storage
            .items
            .get(up.item.as_u32() as usize)
            .and_then(Option::as_ref);
        if up.length_mode == coblang_hir::HirParamLengthMode::AnyLength {
            parts.push(String::from("ref_cstr"));
        } else if up.mode == coblang_hir::HirPassingMode::ByValue {
            let tag = match item_loc.map(|l| &l.field_spec.desc.ty) {
                Some(HirType::FloatBinary {
                    width: coblang_hir::FloatBinaryWidth::Bits32,
                }) => "val_f32",
                Some(HirType::FloatDecimal {
                    width: coblang_hir::FloatDecimalWidth::Decimal64,
                }) => "val_dec64",
                Some(HirType::FloatDecimal {
                    width: coblang_hir::FloatDecimalWidth::Decimal128,
                }) => "val_dec128",
                Some(HirType::FloatBinary { .. }) => "val_f64",
                Some(HirType::BinaryInt {
                    byte_width, sign, ..
                }) if *byte_width <= 4 => {
                    if *sign == Signedness::Unsigned {
                        "val_u32"
                    } else {
                        "val_i32"
                    }
                }
                Some(HirType::ZonedDecimal { digits, sign, .. }) if digits.get() <= 9 => {
                    if *sign == coblang_hir::NumericSignSpec::Unsigned {
                        "val_u32"
                    } else {
                        "val_i32"
                    }
                }
                Some(HirType::Pointer | HirType::ProgramPointer | HirType::Index)
                    if ptr_width == PointerByteWidth::Bytes4 =>
                {
                    "val_u32"
                }
                _ => "val_i64",
            };
            parts.push(String::from(tag));
        } else {
            let sz = item_loc.map_or(0, |l| l.elem_byte_len);
            parts.push(format!("ref_{sz}"));
        }
    }
    parts.join(",")
}

/// Emits once-per-run-unit startup `InitExec` calls for `.bss` roots exceeding 64 KiB.
///
/// # Arguments
///
/// * `guard_sym` - Global guard byte symbol preventing duplicate re-init on re-entry.
/// * `roots` - Deferred `.bss` roots to initialize.
/// * `block` - Target entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if emitting guard pointer views or `InitExec` dispatches fails.
pub(super) fn emit_deferred_bss_startup<'ctx, 'b, 'e: 'b>(
    guard_sym: &str,
    roots: &[DeferredBssRoot],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let i8_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 8).into();
    let guard_ptr = emit_storage_ptr(guard_sym, 0, 1, block, prog_ctx, state, loc);
    let cur_flag = append_val(
        block,
        llvm::load(
            state.ctx.raw(),
            guard_ptr,
            i8_ty,
            loc,
            llvm::LoadStoreOptions::new(),
        ),
        prog_ctx.fallback_val,
    );
    let zero_8 = emit_i8(0, block, prog_ctx, state, loc);
    let need_init = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, cur_flag, zero_8, loc),
        prog_ctx.fallback_val,
    );

    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    let one_8 = emit_i8(1, &then_blk, prog_ctx, state, loc);
    let _ignored = then_blk.append_operation(llvm::store(
        state.ctx.raw(),
        one_8,
        guard_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    for root in roots {
        let root_ptr = emit_storage_ptr(
            &root.sym_name,
            0,
            root.byte_size,
            &then_blk,
            prog_ctx,
            state,
            loc,
        );
        match &root.action {
            DeferredBssAction::UniformMemset(fill_byte) => {
                let init_op = crate::ops::unwrap_built_op(
                    CobolInitOp {
                        dst_view: root_ptr,
                        policy: InitPolicy::DefinedValue,
                        byte_len: root.byte_size.max(1),
                        fill_byte: *fill_byte,
                    }
                    .build(state.ctx, loc),
                    loc,
                );
                let _ignored = then_blk.append_operation(init_op);
            }
            DeferredBssAction::InitPlan(plan_bytes) => {
                let len_64 = emit_i64(i64::from(root.byte_size), &then_blk, prog_ctx, state, loc);
                let (plan_ptr, plan_len) =
                    emit_const_slice(plan_bytes, &then_blk, prog_ctx, state, loc);
                let _ignored = emit_rt_call(
                    RtDispatchTarget::InitBegin,
                    &[],
                    &then_blk,
                    prog_ctx,
                    state,
                    loc,
                );
                let _ignored = emit_rt_call(
                    RtDispatchTarget::InitExec,
                    &[root_ptr, len_64, plan_ptr, plan_len],
                    &then_blk,
                    prog_ctx,
                    state,
                    loc,
                );
            }
        }
    }
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(need_init, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}

/// Inserts a hoisted constant/field-view `op` right after `prog_ctx.seed_anchor` in `entry_block`.
///
/// # Arguments
///
/// * `op` - Newly constructed MLIR operation.
/// * `prog_ctx` - Program lowering context owning `entry_block`.
pub(super) fn insert_hoisted_val<'ctx, 'b>(
    op: Operation<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
) -> Value<'ctx, 'b> {
    prog_ctx
        .entry_block
        .insert_operation_after(prog_ctx.seed_anchor, op)
        .result(0)
        .map_or(prog_ctx.fallback_val, Into::into)
}

/// Emits (or reuses a dominated entry-block) `i32` integer constant.
///
/// # Arguments
///
/// * `val` - Constant `i32` value.
/// * `_block` - Current insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_i32<'ctx, 'b, 'e: 'b>(
    val: i32,
    _block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    if let Some(&cached) = prog_ctx.entry_pool.borrow().i32_consts.get(&val) {
        return cached;
    }
    let ty = IntegerType::new(state.ctx.raw(), 32).into();
    let op = arith::constant(
        state.ctx.raw(),
        IntegerAttribute::new(ty, i64::from(val)).into(),
        loc,
    );
    let v = insert_hoisted_val(op, prog_ctx);
    let _ignored = prog_ctx.entry_pool.borrow_mut().i32_consts.insert(val, v);
    v
}

/// Emits (or reuses a dominated entry-block) `i64` integer constant.
///
/// # Arguments
///
/// * `val` - Constant `i64` value.
/// * `_block` - Current insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_i64<'ctx, 'b, 'e: 'b>(
    val: i64,
    _block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    if let Some(&cached) = prog_ctx.entry_pool.borrow().i64_consts.get(&val) {
        return cached;
    }
    let ty = IntegerType::new(state.ctx.raw(), 64).into();
    let op = arith::constant(state.ctx.raw(), IntegerAttribute::new(ty, val).into(), loc);
    let v = insert_hoisted_val(op, prog_ctx);
    let _ignored = prog_ctx.entry_pool.borrow_mut().i64_consts.insert(val, v);
    v
}

/// Emits (or reuses a dominated entry-block) `i8` integer constant.
///
/// # Arguments
///
/// * `val` - Constant `u8` byte value.
/// * `_block` - Current insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_i8<'ctx, 'b, 'e: 'b>(
    val: u8,
    _block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    if let Some(&cached) = prog_ctx.entry_pool.borrow().i8_consts.get(&val) {
        return cached;
    }
    let ty = IntegerType::new(state.ctx.raw(), 8).into();
    let op = arith::constant(
        state.ctx.raw(),
        IntegerAttribute::new(ty, i64::from(val)).into(),
        loc,
    );
    let v = insert_hoisted_val(op, prog_ctx);
    let _ignored = prog_ctx.entry_pool.borrow_mut().i8_consts.insert(val, v);
    v
}

/// Emits (or reuses a dominated entry-block) `!llvm.ptr` pointing to byte `offset` of `storage_sym`.
///
/// # Arguments
///
/// * `storage_sym` - Global storage symbol name.
/// * `offset` - Static byte offset inside `storage_sym`.
/// * `byte_len` - Field byte length.
/// * `_block` - Current insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_storage_ptr<'ctx, 'b, 'e: 'b>(
    storage_sym: &str,
    offset: u32,
    byte_len: u32,
    _block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let norm_len = byte_len.max(1);
    let key = (String::from(storage_sym), offset, norm_len);
    if let Some(&cached) = prog_ctx.entry_pool.borrow().field_views.get(&key) {
        return cached;
    }
    let fv = crate::ops::unwrap_built_op(
        CobolFieldViewOp {
            storage_sym,
            byte_offset: offset,
            byte_len: norm_len,
            attr: FieldAttrDesc {
                kind_tag: 0,
                digits: 0,
                scale: 0,
            },
        }
        .build(state.ctx, loc),
        loc,
    );
    let v = insert_hoisted_val(fv, prog_ctx);
    let _ignored = prog_ctx.entry_pool.borrow_mut().field_views.insert(key, v);
    v
}

/// Emits `(ptr: !llvm.ptr, len_i64: i64)` for a deduplicated read-only byte slice.
///
/// # Arguments
///
/// * `bytes` - Raw byte slice to intern.
/// * `block` - Current insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_const_slice<'ctx, 'b, 'e: 'b>(
    bytes: &[u8],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (sym, actual_len) = state.intern_const_bytes(bytes, loc);
    let ptr = emit_storage_ptr(&sym, 0, actual_len.max(1), block, prog_ctx, state, loc);
    let len_val = emit_i64(i64::from(actual_len), block, prog_ctx, state, loc);
    (ptr, len_val)
}

/// Emits `(spec_ptr: !llvm.ptr, spec_len_i64: i64)` for `spec`.
///
/// # Arguments
///
/// * `spec` - Runtime field descriptor to serialize and intern.
/// * `block` - Current insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_spec_slice<'ctx, 'b, 'e: 'b>(
    spec: &coblang_rt_core::desc_codec::RuntimeFieldSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (sym, len) = state.intern_field_spec(spec, loc);
    let ptr = emit_storage_ptr(&sym, 0, len.max(1), block, prog_ctx, state, loc);
    let len_val = emit_i64(i64::from(len), block, prog_ctx, state, loc);
    (ptr, len_val)
}

/// Emits a `cobol.rt_dispatch` operation and returns its result (or `fallback_val` if void).
///
/// # Arguments
///
/// * `target` - Runtime dispatch ABI target.
/// * `operands` - SSA argument values.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_rt_call<'ctx, 'b, 'e: 'b>(
    target: RtDispatchTarget,
    operands: &[Value<'ctx, 'b>],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let op = crate::ops::unwrap_built_op(
        CobolRtDispatchOp { target, operands }.build(state.ctx, loc),
        loc,
    );
    append_val(block, op, prog_ctx.fallback_val)
}

/// Extracts the source [`SourceSpan`] of any [`HirExpr`].
///
/// # Arguments
///
/// * `expr` - HIR expression node.
pub(crate) fn expr_span(expr: &HirExpr) -> SourceSpan {
    match expr {
        HirExpr::Place(p) | HirExpr::AddressOf(p) | HirExpr::LengthOf(p) => p.span,
        HirExpr::Const { span, .. }
        | HirExpr::Binary { span, .. }
        | HirExpr::CallFunction { span, .. } => *span,
        HirExpr::Neg(inner) => expr_span(inner),
        HirExpr::M12Call(c) => c.span,
        HirExpr::M20(m) => m.span(),
    }
}

/// Resolves any addressable [`HirPlace`] (including `RETURN-CODE`, subscripts, and `RefMod`) into [`LoweredPlaceView`].
///
/// # Arguments
///
/// * `place` - Resolved HIR place expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if subscript, refmod, or storage view lowering fails.
pub(crate) fn lower_place_view<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<LoweredPlaceView<'ctx, 'b>> {
    lower_place_view_with_policy(
        place,
        crate::lower_m11::NullPtrPolicy::CheckNonNull,
        block,
        prog_ctx,
        state,
    )
}

/// Lowers `place` into a [`LoweredPlaceView`] allowing `NULL` base pointers (propagating `NULL` for `ADDRESS OF`).
///
/// # Arguments
///
/// * `place` - Resolved HIR place expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if subscript, refmod, or storage view lowering fails.
pub(crate) fn lower_place_view_allow_null<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<LoweredPlaceView<'ctx, 'b>> {
    lower_place_view_with_policy(
        place,
        crate::lower_m11::NullPtrPolicy::AllowNullForAddressOf,
        block,
        prog_ctx,
        state,
    )
}

/// Lowers `place` via [`lower_place_view`], deferring any error into `state.deferred_error`.
///
/// # Arguments
///
/// * `place` - Resolved HIR place expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
pub(crate) fn lower_place_view_ok<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> LoweredPlaceView<'ctx, 'b> {
    let fb = dummy_place_view(prog_ctx);
    keep_ok(lower_place_view(place, block, prog_ctx, state), fb, state)
}

/// Lowers `place` via [`lower_place_view_allow_null`], deferring any error into `state.deferred_error`.
///
/// # Arguments
///
/// * `place` - Resolved HIR place expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
pub(crate) fn lower_place_view_allow_null_ok<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> LoweredPlaceView<'ctx, 'b> {
    let fb = dummy_place_view(prog_ctx);
    keep_ok(
        lower_place_view_allow_null(place, block, prog_ctx, state),
        fb,
        state,
    )
}

/// Evaluates `expr` via [`eval_expr_as_i64`], deferring any error into `state.deferred_error`.
///
/// # Arguments
///
/// * `expr` - HIR integer expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
pub(crate) fn eval_expr_as_i64_ok<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Value<'ctx, 'b> {
    let fb = prog_ctx.fallback_val;
    keep_ok(eval_expr_as_i64(expr, block, prog_ctx, state), fb, state)
}

/// Lowers `stmt` via [`lower_stmt`], deferring any error into `state.deferred_error`.
///
/// # Arguments
///
/// * `stmt` - HIR statement to lower.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
pub(crate) fn lower_stmt_ok<'ctx, 'b, 'e: 'b>(
    stmt: &HirStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) {
    keep_unit(lower_stmt(stmt, block, prog_ctx, state), state);
}

/// Lowers `stmts` via [`lower_stmt_slice`], deferring any error into `state.deferred_error`.
///
/// # Arguments
///
/// * `stmts` - HIR statement slice to lower.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
pub(crate) fn lower_stmt_slice_ok<'ctx, 'b, 'e: 'b>(
    stmts: &[HirStmt],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) {
    keep_unit(lower_stmt_slice(stmts, block, prog_ctx, state), state);
}

/// Lowers `src` via [`lower_move_source_args`], deferring any error into `state.deferred_error`.
///
/// # Arguments
///
/// * `src` - Source HIR expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn lower_move_source_args_ok<'ctx, 'b, 'e: 'b>(
    src: &HirExpr,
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
    let fb = prog_ctx.fallback_val;
    keep_ok(
        lower_move_source_args(src, block, prog_ctx, state, loc),
        (fb, fb, fb, fb, fb),
        state,
    )
}

/// Resolves `(ptr, static_elem_byte_len)` for module-entry `-fdump` variable registration (`DUMP:VAR`)
/// without dereferencing runtime `OCCURS DEPENDING ON` linkage items that may still be `NULL` (`0149`/`0150`).
///
/// # Arguments
///
/// * `place` - Unsubscripted [`HirPlace`] being registered for `-fdump`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `place` cannot be resolved in `prog_ctx.storage.items`.
pub(crate) fn lower_place_static_dump_registration<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let loc = state.loc_or_unknown(place.span);
    let Some(Some(item_loc)) = prog_ctx.storage.items.get(place.item.as_u32() as usize) else {
        return Err(unimpl(
            FeatureTag::FeatureMoveInit,
            "unresolved -fdump storage item",
            state.source_map,
            place.span,
        ));
    };
    let (mut ptr, opt_raw_base) = keep_ok(
        crate::lower_m11::emit_item_base_ptr(
            item_loc,
            place,
            crate::lower_m11::NullPtrPolicy::AllowNullForAddressOf,
            block,
            prog_ctx,
            state,
            loc,
        ),
        (prog_ctx.fallback_val, None),
        state,
    );
    if let Some(raw_base) = opt_raw_base {
        ptr =
            crate::lower_m11::select_null_if_base_null(raw_base, ptr, block, prog_ctx, state, loc);
    }
    let len_i64 = emit_i64(
        i64::from(item_loc.elem_byte_len),
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((ptr, len_i64), state)
}

/// Lowers `place` into a [`LoweredPlaceView`] under the specified [`crate::lower_m11::NullPtrPolicy`].
///
/// # Arguments
///
/// * `place` - Resolved HIR place expression.
/// * `policy` - Null-pointer check policy for `BASED` / `LINKAGE` roots.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `place` cannot be resolved or subscript/refmod lowering fails.
pub(super) fn lower_place_view_with_policy<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    policy: crate::lower_m11::NullPtrPolicy,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<LoweredPlaceView<'ctx, 'b>> {
    let loc = state.loc(place.span)?;

    if let Some(special_view) = try_lower_special_place_view(place, block, prog_ctx, state, loc) {
        return finish_ok(special_view, state);
    }

    let Some(Some(item_loc)) = prog_ctx.storage.items.get(place.item.as_u32() as usize) else {
        return Err(unimpl(
            FeatureTag::FeatureMoveInit,
            "unresolved storage item",
            state.source_map,
            place.span,
        ));
    };

    let hir_item = prog_ctx.prog.data_items.get(place.item.as_u32() as usize);
    let (mut ptr, opt_raw_base) = keep_ok(
        crate::lower_m11::emit_item_base_ptr(item_loc, place, policy, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, None),
        state,
    );

    if prog_ctx.prog.odo_slide == HirOdoSlideMode::SlideOffsets
        && let Some(slide_delta) = keep_ok(
            compute_slide_offset_delta(
                hir_item,
                place.check_mask,
                place.span,
                block,
                prog_ctx,
                state,
            ),
            None,
            state,
        )
    {
        let raw = state.ctx.raw();
        let i8_ty = IntegerType::new(raw, 8).into();
        let ptr_ty = llvm_ptr_type(state.ctx);
        let gep = llvm::get_element_ptr_dynamic(raw, ptr, &[slide_delta], i8_ty, ptr_ty, loc);
        ptr = append_val(block, gep, prog_ctx.fallback_val);
    }

    if !place.subscripts.is_empty() {
        ptr = keep_ok(
            lower_place_subscripts(place, hir_item, ptr, block, prog_ctx, state, loc),
            prog_ctx.fallback_val,
            state,
        );
    }

    let (base_item_len_val, mut len_i64) = keep_ok(
        compute_place_item_lengths(
            place,
            hir_item,
            item_loc.elem_byte_len,
            block,
            prog_ctx,
            state,
            loc,
        ),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );

    if let Some(rm) = &place.refmod {
        let base_view = RefModBaseView {
            ptr,
            byte_len: base_item_len_val,
        };
        let (sliced_ptr, sliced_len) = keep_ok(
            lower_place_refmod(place, rm, &base_view, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        );
        ptr = sliced_ptr;
        len_i64 = sliced_len;
    }

    if policy == crate::lower_m11::NullPtrPolicy::AllowNullForAddressOf
        && let Some(raw_base) = opt_raw_base
    {
        ptr =
            crate::lower_m11::select_null_if_base_null(raw_base, ptr, block, prog_ctx, state, loc);
    }

    finish_ok(
        LoweredPlaceView {
            ptr,
            len_i64,
            spec: make_runtime_field_spec(place.effective_ty.clone(), prog_ctx.prog.formatting),
            root_id: Some(item_loc.root_id),
        },
        state,
    )
}
