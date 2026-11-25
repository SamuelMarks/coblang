//! Lowering of Milestone M11 pointers (`USAGE POINTER` / `PROGRAM-POINTER`), `ADDRESS OF`,
//! `BASED` / `LINKAGE` indirect base pointers, `SET` pointer/address/entry operations,
//! `ALLOCATE`, and `FREE` from HIR to `cobol` MLIR.

use coblang_common::{
    ByteLength, ByteOffset, DataItemId, DigitCount, FeatureTag, Result, ScaleFactor, SourceSpan,
};
use coblang_hir::{
    BinaryEndianness, DataCategory, ExceptionCheckMask, HirAllocateInit, HirAllocateSize,
    HirAllocateSpec, HirCallArg, HirCallReturning, HirCallSpec, HirConstValue, HirExpr,
    HirFigurative, HirFreeTarget, HirInitialState, HirParamSource, HirPassingMode, HirPlace,
    HirPointerTarget, HirPointerValue, HirProgram, HirRecursivity, HirRelOp, HirSetPointerSpec,
    HirStepDir, HirStorageSection, HirType, Signedness, TruncationPolicy,
};
use coblang_rt_core::field_ops::RuntimeMoveSourceKind;
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::{IntegerAttribute, StringAttribute, TypeAttribute};
use melior::ir::block::BlockLike;
use melior::ir::operation::{OperationBuilder, OperationLike, OperationMutLike};
use melior::ir::r#type::{IntegerType, Type};
use melior::ir::{Block, Location, Operation, OperationRef, Region, RegionLike, Value, ValueLike};

use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, const_to_display_bytes, emit_const_slice,
    emit_i32, emit_i64, emit_rt_call, emit_spec_slice, emit_storage_ptr, eval_expr_as_i64,
    expr_span, lower_intrinsic_as_move_source, lower_place_view, lower_place_view_allow_null,
    lower_stmt, unimpl,
};
use crate::ops::{
    CallDispatchKind, CobolCallOp, CobolFieldViewOp, CobolGetReturnCodeOp, CobolGobackOp,
    CobolMoveOp, CobolProgramOp, CobolRtDispatchOp, CobolSetReturnCodeOp, CobolStorageOp,
    EntryConventionMode, ExceptionBranches, FieldAttrDesc, GobackMode, InitialStateMode,
    MoveEncodingKind, RecursivityMode, RtDispatchTarget, StorageKind, llvm_ptr_type,
};
use crate::storage_init::{
    ResolvedItemStorage, RootBackingKind, RootInitStrategy, RootStorageRecord,
    make_runtime_field_spec,
};

/// Null-pointer check policy when resolving an [`RootBackingKind::IndirectBasePointer`] item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum NullPtrPolicy {
    /// Emit `@coblang_rt_check_based` before dereference (`EC-DATA-PTR-NULL`).
    CheckNonNull,
    /// Allow `NULL` base pointer when computing `ADDRESS OF item` (ISO 2023 `NULL` propagation).
    AllowNullForAddressOf,
}

/// Computes the unsubscripted element `(1, 1, ...)` base pointer for `item_loc`, loading indirect
/// `BASED` / `LINKAGE` / `EXTERNAL` pointers and optionally checking `EC-DATA-PTR-NULL`.
///
/// Returns `(element_base_ptr, opt_loaded_root_base_ptr)`.
///
/// # Arguments
///
/// * `item_loc` - Resolved storage layout of the accessed item.
/// * `place` - Accessed [`HirPlace`] (`item` + `span`).
/// * `policy` - [`NullPtrPolicy`] governing `BASED` `NULL` trapping vs `ADDRESS OF` passthrough.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
pub(crate) fn emit_item_base_ptr<'ctx, 'b, 'e: 'b>(
    item_loc: &ResolvedItemStorage,
    place: &HirPlace,
    policy: NullPtrPolicy,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Option<Value<'ctx, 'b>>)> {
    let root_backing = prog_ctx
        .storage
        .roots
        .get(item_loc.root_idx)
        .map_or(RootBackingKind::DirectBuffer, |r| r.backing);

    if matches!(
        root_backing,
        RootBackingKind::DirectBuffer | RootBackingKind::InheritedGlobalBuffer
    ) {
        let ptr = emit_storage_ptr(
            &item_loc.root_storage_sym,
            item_loc.base_byte_offset,
            item_loc.elem_byte_len,
            block,
            prog_ctx,
            state,
            loc,
        )?;
        record_special_place_ssa_ptr(place, ptr, prog_ctx, state);
        return Ok((ptr, None));
    }

    let slot_ptr = emit_storage_ptr(
        &item_loc.root_storage_sym,
        0,
        8,
        block,
        prog_ctx,
        state,
        loc,
    )?;
    let ptr_ty = llvm_ptr_type(state.ctx);
    let raw_base = append_val(
        block,
        llvm::load(
            state.ctx.raw(),
            slot_ptr,
            ptr_ty,
            loc,
            llvm::LoadStoreOptions::new(),
        ),
        prog_ctx.fallback_val,
    );

    if root_backing == RootBackingKind::IndirectBasePointer && policy == NullPtrPolicy::CheckNonNull
    {
        emit_null_based_guard(
            raw_base,
            item_loc.root_id,
            place,
            block,
            prog_ctx,
            state,
            loc,
        )?;
    }

    let eff_ptr = if item_loc.base_byte_offset == 0 {
        raw_base
    } else {
        let off_v = emit_i64(
            i64::from(item_loc.base_byte_offset),
            block,
            prog_ctx,
            state,
            loc,
        );
        let i8_ty = IntegerType::new(state.ctx.raw(), 8).into();
        let gep =
            llvm::get_element_ptr_dynamic(state.ctx.raw(), raw_base, &[off_v], i8_ty, ptr_ty, loc);
        append_val(block, gep, prog_ctx.fallback_val)
    };
    record_special_place_ssa_ptr(place, eff_ptr, prog_ctx, state);
    Ok((eff_ptr, Some(raw_base)))
}

/// Records SSA pointer handles of unsubscripted `ANY LENGTH` parameters, elementary `POINTER`
/// items, and `NUMBER-OF-CALL-PARAMETERS` in [`MODULE_M11_RULES`] for post-lowering IR fixup.
///
/// # Arguments
///
/// * `place` - Accessed [`HirPlace`].
/// * `ptr` - Emitted SSA base pointer.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
fn record_special_place_ssa_ptr(
    place: &HirPlace,
    ptr: Value<'_, '_>,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    state: &ModuleLowerState<'_, '_>,
) {
    if !place.subscripts.is_empty() || place.refmod.is_some() {
        return;
    }
    let raw_key = ptr.to_raw().ptr as usize;
    let state_key = (&raw const state.program_symbols) as usize;

    let mut any_slot: Option<usize> = None;
    let mut use_idx = 0_usize;
    for up in &prog_ctx.prog.using_params {
        if up.source == HirParamSource::Using {
            if up.item == place.item && up.length_mode == coblang_hir::HirParamLengthMode::AnyLength
            {
                any_slot = Some(use_idx);
                break;
            }
            use_idx += 1;
        }
    }
    let is_ptr_ty = matches!(
        place.effective_ty,
        HirType::Pointer | HirType::ProgramPointer
    );
    let is_narg = prog_ctx
        .prog
        .data_items
        .get(place.item.as_u32() as usize)
        .is_some_and(|di| {
            di.section == HirStorageSection::SpecialRegister
                && di
                    .name
                    .and_then(|s| state.interner.resolve_canonical(s).ok())
                    == Some("NUMBER-OF-CALL-PARAMETERS")
        });

    if any_slot.is_none() && !is_ptr_ty && !is_narg {
        return;
    }
    let mod_ptr_id = state.module.as_operation().to_raw().ptr as usize;
    MODULE_M11_RULES.with(|cell| {
        let mut map = cell.borrow_mut();
        let entry = map.entry(state_key).or_default();
        if entry.module_raw_ptr != mod_ptr_id {
            *entry = ModuleM11UnitRules {
                module_raw_ptr: mod_ptr_id,
                ..ModuleM11UnitRules::default()
            };
        }
        if let Some(slot) = any_slot {
            let _ = entry.any_len_ssa_ptrs.insert(raw_key, slot);
        }
        if is_ptr_ty {
            let _ = entry.pointer_ssa_ptrs.insert(raw_key);
        }
        if is_narg {
            let _ = entry.narg_ssa_ptrs.insert(raw_key);
        }
    });
}

/// Emits `@coblang_rt_check_based` with `file:line`, root name, and accessed item name.
///
/// # Arguments
///
/// * `raw_base` - Loaded `!llvm.ptr` base pointer.
/// * `root_id` - Owning `01`/`77` root [`DataItemId`].
/// * `place` - Accessed [`HirPlace`] (`item` + `span`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_null_based_guard<'ctx, 'b, 'e: 'b>(
    raw_base: Value<'ctx, 'b>,
    root_id: DataItemId,
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let r = state.source_map.resolve_span(place.span)?;
    let fname = std::path::Path::new(&r.file_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&r.file_path);
    let site_text = format!("{fname}:{}", r.line.get());
    let raw_root_name = resolve_item_original_name(root_id, prog_ctx, state);
    let is_using_param = prog_ctx
        .prog
        .using_params
        .iter()
        .any(|up| up.source == HirParamSource::Using && up.item == root_id);
    let root_name = if is_using_param {
        format!("L:{raw_root_name}")
    } else {
        raw_root_name
    };
    let item_name = if place.item == root_id {
        String::new()
    } else {
        resolve_item_original_name(place.item, prog_ctx, state)
    };
    let (lp, ll) = emit_const_slice(site_text.as_bytes(), block, prog_ctx, state, loc)?;
    let (rp, rl) = emit_const_slice(root_name.as_bytes(), block, prog_ctx, state, loc)?;
    let (ip, il) = emit_const_slice(item_name.as_bytes(), block, prog_ctx, state, loc)?;
    let _ = emit_rt_call(
        RtDispatchTarget::CheckBased,
        &[raw_base, lp, ll, rp, rl, ip, il],
        block,
        prog_ctx,
        state,
        loc,
    )?;
    Ok(())
}

/// Resolves the original source spelling of `item_id` (or `"FILLER"` when unnamed).
///
/// # Arguments
///
/// * `item_id` - Target [`DataItemId`].
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
fn resolve_item_original_name(
    item_id: DataItemId,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    state: &ModuleLowerState<'_, '_>,
) -> String {
    prog_ctx
        .prog
        .data_items
        .get(item_id.as_u32() as usize)
        .and_then(|it| it.name)
        .and_then(|sym| state.interner.resolve_original(sym).ok())
        .unwrap_or("FILLER")
        .to_owned()
}

/// Emits an `llvm.ptrtoint` operation converting `!llvm.ptr` `ptr_val` into `i64`.
///
/// # Arguments
///
/// * `ptr_val` - Pointer SSA operand.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_ptr_to_i64<'ctx, 'b, 'e: 'b>(
    ptr_val: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i64_ty = IntegerType::new(raw, 64).into();
    let op = OperationBuilder::new("llvm.ptrtoint", loc)
        .add_operands(&[ptr_val])
        .add_results(&[i64_ty])
        .build()
        .unwrap_or(llvm::unreachable(loc));
    append_val(block, op, prog_ctx.fallback_val)
}

/// Propagates `NULL` for `ADDRESS OF sub-item` when `raw_base` is `NULL` (ISO 2023 14.7.2).
///
/// # Arguments
///
/// * `raw_base` - Unoffset base pointer loaded from `@__cobol_ws_<prog>_<root>`.
/// * `computed_ptr` - Computed element/field pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn select_null_if_base_null<'ctx, 'b, 'e: 'b>(
    raw_base: Value<'ctx, 'b>,
    computed_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let base_int = emit_ptr_to_i64(raw_base, block, prog_ctx, state, loc);
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let is_null = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, base_int, z64, loc),
        prog_ctx.fallback_val,
    );
    let null_ptr = append_val(block, llvm::zero(ptr_ty, loc), prog_ctx.fallback_val);
    append_val(
        block,
        arith::select(is_null, null_ptr, computed_ptr, loc),
        prog_ctx.fallback_val,
    )
}

/// Evaluates `ADDRESS OF place` into an `!llvm.ptr` SSA value without triggering `CheckBased`.
///
/// # Arguments
///
/// * `place` - Target [`HirPlace`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if place view lowering fails.
pub(crate) fn eval_address_of_place<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    Ok(lower_place_view_allow_null(place, block, prog_ctx, state)?.ptr)
}

/// Returns `true` when `lhs <op> rhs` compares pointers, `ADDRESS OF`, or `NULL`.
///
/// # Arguments
///
/// * `lhs` - Left-hand expression.
/// * `rhs` - Right-hand expression.
#[must_use]
pub(crate) fn is_pointer_compare_pair(lhs: &HirExpr, rhs: &HirExpr) -> bool {
    let is_ptr_expr = |e: &HirExpr| match e {
        HirExpr::AddressOf(_) => true,
        HirExpr::Place(pl) => matches!(pl.effective_ty, HirType::Pointer | HirType::ProgramPointer),
        _ => false,
    };
    let is_null_lit = |e: &HirExpr| {
        matches!(
            e,
            HirExpr::Const {
                value: HirConstValue::Figurative(HirFigurative::Null),
                ..
            }
        )
    };
    is_ptr_expr(lhs) || is_ptr_expr(rhs) || (is_null_lit(lhs) && is_null_lit(rhs))
}

/// Lowers pointer relational comparison `lhs <op> rhs` into `i1`.
///
/// # Arguments
///
/// * `op` - Relational operator.
/// * `lhs` - Left-hand expression.
/// * `rhs` - Right-hand expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if operand lowering fails.
pub(crate) fn lower_pointer_compare_cond<'ctx, 'b, 'e: 'b>(
    op: HirRelOp,
    lhs: &HirExpr,
    rhs: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let lv = eval_ptr_expr_as_i64(lhs, block, prog_ctx, state, loc)?;
    let rv = eval_ptr_expr_as_i64(rhs, block, prog_ctx, state, loc)?;
    let pred = match op {
        HirRelOp::Eq => CmpiPredicate::Eq,
        HirRelOp::Ne => CmpiPredicate::Ne,
        HirRelOp::Lt => CmpiPredicate::Ult,
        HirRelOp::Le => CmpiPredicate::Ule,
        HirRelOp::Gt => CmpiPredicate::Ugt,
        HirRelOp::Ge => CmpiPredicate::Uge,
    };
    Ok(append_val(
        block,
        arith::cmpi(state.ctx.raw(), pred, lv, rv, loc),
        prog_ctx.fallback_val,
    ))
}

/// Evaluates a pointer/`ADDRESS OF`/`NULL` expression as a 64-bit unsigned address (`i64`).
///
/// # Arguments
///
/// * `expr` - Pointer expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn eval_ptr_expr_as_i64<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let raw = state.ctx.raw();
    let i64_ty = IntegerType::new(raw, 64).into();
    match expr {
        HirExpr::AddressOf(pl) => {
            let p = eval_address_of_place(pl, block, prog_ctx, state)?;
            Ok(emit_ptr_to_i64(p, block, prog_ctx, state, loc))
        }
        HirExpr::Place(pl)
            if matches!(pl.effective_ty, HirType::Pointer | HirType::ProgramPointer) =>
        {
            let pv = lower_place_view(pl, block, prog_ctx, state)?;
            Ok(append_val(
                block,
                llvm::load(raw, pv.ptr, i64_ty, loc, llvm::LoadStoreOptions::new()),
                prog_ctx.fallback_val,
            ))
        }
        HirExpr::Const {
            value:
                HirConstValue::Figurative(
                    HirFigurative::Null | HirFigurative::Zero | HirFigurative::LowValue,
                ),
            ..
        } => Ok(emit_i64(0, block, prog_ctx, state, loc)),
        other => eval_expr_as_i64(other, block, prog_ctx, state),
    }
}

/// Lowers `HirStmt::SetPointer` (`SET ptr / ADDRESS OF item TO ...` and `UP/DOWN BY`).
///
/// # Arguments
///
/// * `spec` - Resolved [`HirSetPointerSpec`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if source or target lowering fails.
pub(crate) fn lower_set_pointer_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirSetPointerSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc(spec.span)?;
    let ptr_ty = llvm_ptr_type(state.ctx);
    match &spec.value {
        HirPointerValue::StepBytes { direction, amount } => {
            let amt_v = eval_expr_as_i64(amount, block, prog_ctx, state)?;
            let signed_delta = match direction {
                HirStepDir::Up => amt_v,
                HirStepDir::Down => {
                    let z64 = emit_i64(0, block, prog_ctx, state, loc);
                    append_val(block, arith::subi(z64, amt_v, loc), prog_ctx.fallback_val)
                }
            };
            let i8_ty = IntegerType::new(state.ctx.raw(), 8).into();
            for tgt in &spec.targets {
                let slot_ptr = resolve_target_slot_ptr(tgt, block, prog_ctx, state, loc)?;
                let cur_ptr = append_val(
                    block,
                    llvm::load(
                        state.ctx.raw(),
                        slot_ptr,
                        ptr_ty,
                        loc,
                        llvm::LoadStoreOptions::new(),
                    ),
                    prog_ctx.fallback_val,
                );
                let next_ptr = append_val(
                    block,
                    llvm::get_element_ptr_dynamic(
                        state.ctx.raw(),
                        cur_ptr,
                        &[signed_delta],
                        i8_ty,
                        ptr_ty,
                        loc,
                    ),
                    prog_ctx.fallback_val,
                );
                store_ptr_to_slot(next_ptr, slot_ptr, block, state, loc);
            }
            Ok(())
        }
        other_val => {
            let rhs_ptr = eval_pointer_rhs(other_val, spec.span, block, prog_ctx, state, loc)?;
            for tgt in &spec.targets {
                let slot_ptr = resolve_target_slot_ptr(tgt, block, prog_ctx, state, loc)?;
                store_ptr_to_slot(rhs_ptr, slot_ptr, block, state, loc);
            }
            Ok(())
        }
    }
}

/// Evaluates a non-stepping [`HirPointerValue`] (`Null`, `AddressOf`, `PointerPlace`, `Entry`) into `!llvm.ptr`.
///
/// # Arguments
///
/// * `val` - Pointer value source.
/// * `span` - Enclosing statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn eval_pointer_rhs<'ctx, 'b, 'e: 'b>(
    val: &HirPointerValue,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let ptr_ty = llvm_ptr_type(state.ctx);
    match val {
        HirPointerValue::Null | HirPointerValue::StepBytes { .. } => Ok(append_val(
            block,
            llvm::zero(ptr_ty, loc),
            prog_ctx.fallback_val,
        )),
        HirPointerValue::AddressOf(pl) => eval_address_of_place(pl, block, prog_ctx, state),
        HirPointerValue::PointerPlace(pl) => {
            let pv = lower_place_view(pl, block, prog_ctx, state)?;
            Ok(append_val(
                block,
                llvm::load(
                    state.ctx.raw(),
                    pv.ptr,
                    ptr_ty,
                    loc,
                    llvm::LoadStoreOptions::new(),
                ),
                prog_ctx.fallback_val,
            ))
        }
        HirPointerValue::Entry(entry_expr) => {
            let (np, nl) = lower_raw_bytes_expr(entry_expr, span, block, prog_ctx, state, loc)?;
            emit_rt_call(
                RtDispatchTarget::ResolveEntry,
                &[np, nl],
                block,
                prog_ctx,
                state,
                loc,
            )
        }
    }
}

/// Resolves the 8-byte `!llvm.ptr` storage slot address of a [`HirPointerTarget`].
///
/// # Arguments
///
/// * `target` - Pointer place or `BaseAddressOf` root target.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn resolve_target_slot_ptr<'ctx, 'b, 'e: 'b>(
    target: &HirPointerTarget,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    match target {
        HirPointerTarget::PointerPlace(pl) => Ok(lower_place_view(pl, block, prog_ctx, state)?.ptr),
        HirPointerTarget::BaseAddressOf(root_id) => {
            let root = find_storage_root(*root_id, prog_ctx, state, prog_ctx.prog.span)?;
            emit_storage_ptr(&root.sym_name, 0, 8, block, prog_ctx, state, loc)
        }
    }
}

/// Stores an `!llvm.ptr` value `val` into `slot_ptr`.
///
/// # Arguments
///
/// * `val` - Pointer SSA value to store.
/// * `slot_ptr` - Destination 8-byte slot pointer.
/// * `block` - Target insertion block.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn store_ptr_to_slot<'ctx, 'b>(
    val: Value<'ctx, 'b>,
    slot_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let _ = block.append_operation(llvm::store(
        state.ctx.raw(),
        val,
        slot_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
}

/// Finds the [`RootStorageRecord`] for `root_id`.
///
/// # Arguments
///
/// * `root_id` - Primary `01`/`77` [`DataItemId`].
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `span` - Diagnostic source span.
fn find_storage_root<'p>(
    root_id: DataItemId,
    prog_ctx: &'p ProgramLowerCtx<'_, '_, '_>,
    state: &ModuleLowerState<'_, '_>,
    span: SourceSpan,
) -> Result<&'p RootStorageRecord> {
    prog_ctx
        .storage
        .roots
        .iter()
        .find(|r| r.root_id == root_id)
        .ok_or_else(|| {
            unimpl(
                FeatureTag::FeatureAllocateBased,
                "unresolved BASED/LINKAGE root storage",
                state.source_map,
                span,
            )
        })
}

/// Lowers `HirStmt::Allocate` (ISO 2023 Rules 6–9 + `INITIALIZED TO expr`).
///
/// # Arguments
///
/// * `spec` - Resolved [`HirAllocateSpec`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if allocation operand lowering fails.
pub(crate) fn lower_allocate_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirAllocateSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc(spec.span)?;
    let def_fill = i32::from(prog_ctx.prog.formatting.default_byte.unwrap_or(0));
    let alloc_ptr = match &spec.size {
        HirAllocateSize::CharCount(sz_expr) => {
            let sz_v = eval_expr_as_i64(sz_expr, block, prog_ctx, state)?;
            lower_char_count_alloc(sz_v, spec, def_fill, block, prog_ctx, state, loc)?
        }
        HirAllocateSize::BasedItem(root_id) => {
            lower_based_item_alloc(*root_id, spec, def_fill, block, prog_ctx, state, loc)?
        }
    };
    if let Some(ret_pl) = &spec.returning {
        let ret_pv = lower_place_view(ret_pl, block, prog_ctx, state)?;
        store_ptr_to_slot(alloc_ptr, ret_pv.ptr, block, state, loc);
    }
    Ok(())
}

/// Lowers `ALLOCATE expr CHARACTERS [INITIALIZED [TO expr]]` into `!llvm.ptr`.
///
/// # Arguments
///
/// * `sz_v` - Requested byte count (`i64`).
/// * `spec` - Enclosing [`HirAllocateSpec`] (`init` + `span`).
/// * `def_fill` - Active `default_byte` (`0..=255`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn lower_char_count_alloc<'ctx, 'b, 'e: 'b>(
    sz_v: Value<'ctx, 'b>,
    spec: &HirAllocateSpec,
    def_fill: i32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    match &spec.init {
        HirAllocateInit::Uninitialized | HirAllocateInit::InitializedDefault => {
            let fill_v = emit_i32(def_fill, block, prog_ctx, state, loc);
            emit_rt_call(
                RtDispatchTarget::Alloc,
                &[sz_v, fill_v],
                block,
                prog_ctx,
                state,
                loc,
            )
        }
        HirAllocateInit::InitializedTo(fill_expr) => {
            if let HirExpr::Const {
                value: HirConstValue::Figurative(fig),
                ..
            } = fill_expr
            {
                let (pat_bytes, pad_code) = match fig {
                    HirFigurative::Zero => (&b"0"[..], i32::from(b'0')),
                    HirFigurative::Space => (&b" "[..], i32::from(b' ')),
                    HirFigurative::HighValue => (&[0xFF][..], 0xFF),
                    HirFigurative::LowValue | HirFigurative::Null => (&[0x00][..], 0x00),
                    HirFigurative::Quote => (&b"\""[..], i32::from(b'"')),
                    HirFigurative::All(p) => (p.as_slice(), -1),
                };
                let (pp, pl) = emit_const_slice(pat_bytes, block, prog_ctx, state, loc)?;
                let pad_v = emit_i32(pad_code, block, prog_ctx, state, loc);
                return emit_rt_call(
                    RtDispatchTarget::AllocFillPattern,
                    &[sz_v, pp, pl, pad_v],
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
            }
            let (pp, pl) = lower_raw_bytes_expr(fill_expr, spec.span, block, prog_ctx, state, loc)?;
            let space_pad = emit_i32(i32::from(b' '), block, prog_ctx, state, loc);
            emit_rt_call(
                RtDispatchTarget::AllocFillPattern,
                &[sz_v, pp, pl, space_pad],
                block,
                prog_ctx,
                state,
                loc,
            )
        }
    }
}

/// Lowers `ALLOCATE based-item [INITIALIZED]` (ISO 2023 Rules 7 & 9), storing the new pointer into
/// `ADDRESS OF based-item` and returning `!llvm.ptr`.
///
/// # Arguments
///
/// * `root_id` - `01`/`77` `BASED` root [`DataItemId`].
/// * `spec` - Enclosing [`HirAllocateSpec`] (`init` + `span`).
/// * `def_fill` - Active `default_byte` (`0..=255`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn lower_based_item_alloc<'ctx, 'b, 'e: 'b>(
    root_id: DataItemId,
    spec: &HirAllocateSpec,
    def_fill: i32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let root = find_storage_root(root_id, prog_ctx, state, spec.span)?.clone();
    let sz_v = emit_i64(i64::from(root.byte_size), block, prog_ctx, state, loc);
    let fill_v = emit_i32(def_fill, block, prog_ctx, state, loc);
    let raw_ptr = emit_rt_call(
        RtDispatchTarget::Alloc,
        &[sz_v, fill_v],
        block,
        prog_ctx,
        state,
        loc,
    )?;

    match &spec.init {
        HirAllocateInit::Uninitialized => {
            if def_fill != 0 {
                zero_pointer_leaves(
                    raw_ptr,
                    &root.pointer_zero_offsets,
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
            }
        }
        HirAllocateInit::InitializedDefault | HirAllocateInit::InitializedTo(_) => {
            apply_based_root_value_image(raw_ptr, &root, block, prog_ctx, state, loc)?;
        }
    }

    let slot_ptr = emit_storage_ptr(&root.sym_name, 0, 8, block, prog_ctx, state, loc)?;
    store_ptr_to_slot(raw_ptr, slot_ptr, block, state, loc);
    Ok(raw_ptr)
}

/// Copies a `BASED` root's compile-time `VALUE`/default image (`StaticImage` or `DeferredBss`) into `raw_ptr`.
///
/// # Arguments
///
/// * `raw_ptr` - Newly allocated heap pointer.
/// * `root` - [`RootStorageRecord`] of the `BASED` item.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn apply_based_root_value_image<'ctx, 'b, 'e: 'b>(
    raw_ptr: Value<'ctx, 'b>,
    root: &RootStorageRecord,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    match &root.init {
        RootInitStrategy::StaticImage(img_bytes) => {
            let (img_ptr, _) = emit_const_slice(img_bytes, block, prog_ctx, state, loc)?;
            let mv_op = CobolMoveOp {
                src: img_ptr,
                dst_view: raw_ptr,
                encoding: MoveEncodingKind::RawBytesCopyPad,
                src_byte_len: root.byte_size,
                dst_byte_len: root.byte_size,
            }
            .build(state.ctx, loc)?;
            let _ = block.append_operation(mv_op);
            Ok(())
        }
        RootInitStrategy::DeferredBss {
            byte_size,
            plan_bytes,
        } => {
            let len_64 = emit_i64(i64::from(*byte_size), block, prog_ctx, state, loc);
            let (plan_ptr, plan_len) = emit_const_slice(plan_bytes, block, prog_ctx, state, loc)?;
            let _ = emit_rt_call(
                RtDispatchTarget::InitBegin,
                &[],
                block,
                prog_ctx,
                state,
                loc,
            )?;
            let _ = emit_rt_call(
                RtDispatchTarget::InitExec,
                &[raw_ptr, len_64, plan_ptr, plan_len],
                block,
                prog_ctx,
                state,
                loc,
            )?;
            Ok(())
        }
    }
}

/// Stores `0_i64` (`NULL`) at each 8-byte pointer leaf offset inside `raw_ptr` (ISO 2023 Rule 9).
///
/// # Arguments
///
/// * `raw_ptr` - Allocated `BASED` root pointer.
/// * `offsets` - Byte offsets of 8-byte pointer leaves.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn zero_pointer_leaves<'ctx, 'b, 'e: 'b>(
    raw_ptr: Value<'ctx, 'b>,
    offsets: &[u32],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i8_ty = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    for &off in offsets {
        let leaf_ptr = if off == 0 {
            raw_ptr
        } else {
            let off_v = emit_i64(i64::from(off), block, prog_ctx, state, loc);
            append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, raw_ptr, &[off_v], i8_ty, ptr_ty, loc),
                prog_ctx.fallback_val,
            )
        };
        let _ = block.append_operation(llvm::store(
            raw,
            z64,
            leaf_ptr,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
}

/// Lowers `HirStmt::Free` (`FREE based-item | ADDRESS OF based-item | ptr`), releasing heap memory
/// and resetting each target pointer slot to `NULL`.
///
/// # Arguments
///
/// * `targets` - Ordered [`HirFreeTarget`] slice.
/// * `span` - Statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if target slot lowering fails.
pub(crate) fn lower_free_stmt<'ctx, 'b, 'e: 'b>(
    targets: &[HirFreeTarget],
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc(span)?;
    let ptr_ty = llvm_ptr_type(state.ctx);
    let null_ptr = append_val(block, llvm::zero(ptr_ty, loc), prog_ctx.fallback_val);
    for tgt in targets {
        let slot_ptr = match tgt {
            HirFreeTarget::BasedItem(root_id) => {
                let root = find_storage_root(*root_id, prog_ctx, state, span)?;
                emit_storage_ptr(&root.sym_name, 0, 8, block, prog_ctx, state, loc)?
            }
            HirFreeTarget::PointerPlace(pl) => lower_place_view(pl, block, prog_ctx, state)?.ptr,
        };
        let cur_ptr = append_val(
            block,
            llvm::load(
                state.ctx.raw(),
                slot_ptr,
                ptr_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        );
        let _ = emit_rt_call(
            RtDispatchTarget::Free,
            &[cur_ptr],
            block,
            prog_ctx,
            state,
            loc,
        )?;
        store_ptr_to_slot(null_ptr, slot_ptr, block, state, loc);
    }
    Ok(())
}

/// Lowers a character/alphanumeric expression (`Const`, `Place`, `FUNCTION TRIM`) into `(ptr, len_i64)`.
///
/// # Arguments
///
/// * `expr` - Character expression.
/// * `span` - Fallback diagnostic span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn lower_raw_bytes_expr<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    match expr {
        HirExpr::Const { value, .. } => {
            let bytes = const_to_display_bytes(value, state.interner);
            emit_const_slice(&bytes, block, prog_ctx, state, loc)
        }
        HirExpr::Place(pl) => {
            let pv = lower_place_view(pl, block, prog_ctx, state)?;
            Ok((pv.ptr, pv.len_i64))
        }
        HirExpr::CallFunction {
            name,
            args,
            span: fn_sp,
        } => {
            let (_, p, l, _, _) =
                lower_intrinsic_as_move_source(*name, args, *fn_sp, block, prog_ctx, state, loc)?;
            Ok((p, l))
        }
        HirExpr::M12Call(c) => {
            if let Some((_, p, l, _, _)) =
                crate::lower_m20::try_lower_m12_call_move_source(c, block, prog_ctx, state, loc)?
            {
                return Ok((p, l));
            }
            let (_, p, l, _, _) =
                crate::lower_m12::lower_m12_call_move_source(c, block, prog_ctx, state, loc)?;
            Ok((p, l))
        }
        other => Err(unimpl(
            FeatureTag::FeatureAllocateBased,
            format!("character expression `{other:?}`"),
            state.source_map,
            expr_span(other).merge(span),
        )),
    }
}

/// Binds every [`RootBackingKind::ExternalPointer`] root slot in `roots` at `ProgramEntry` via
/// `@coblang_rt_resolve_external`.
///
/// # Arguments
///
/// * `roots` - Program [`RootStorageRecord`] slice.
/// * `block` - Program entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
pub(crate) fn emit_external_roots_startup<'ctx, 'b, 'e: 'b>(
    roots: &[RootStorageRecord],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    for root in roots {
        let Some(ext_name) = &root.external_name else {
            continue;
        };
        let item_span = prog_ctx
            .prog
            .data_items
            .get(root.root_id.as_u32() as usize)
            .map_or(prog_ctx.prog.span, |it| it.span);
        let ext_with_loc = if let Ok(res) = state.source_map.resolve_span(item_span) {
            format!("{ext_name}\t{}:{}", res.file_path, res.line.get())
        } else {
            ext_name.clone()
        };
        let (name_ptr, name_len) =
            emit_const_slice(ext_with_loc.as_bytes(), block, prog_ctx, state, loc)?;
        let (init_ptr, init_len) =
            emit_const_slice(root.init.static_image_slice(), block, prog_ctx, state, loc)?;
        let sz_val = emit_i64(
            i64::from(root.byte_size.max(1)),
            block,
            prog_ctx,
            state,
            loc,
        );
        let ext_ptr = emit_rt_call(
            RtDispatchTarget::ResolveExternal,
            &[name_ptr, name_len, sz_val, init_ptr, init_len],
            block,
            prog_ctx,
            state,
            loc,
        )?;
        let slot_ptr = emit_storage_ptr(&root.sym_name, 0, 8, block, prog_ctx, state, loc)?;
        let _ = block.append_operation(llvm::store(
            state.ctx.raw(),
            ext_ptr,
            slot_ptr,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    Ok(())
}

/// Emits the 1-byte `@__cobol_cancel_pending_<canon_sym>` global flag for `CANCEL` state reset.
///
/// # Arguments
///
/// * `canon_sym` - Canonical program symbol.
/// * `loc` - Source location.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `cobol.storage` construction fails.
pub(crate) fn emit_cancel_pending_global(
    canon_sym: &str,
    loc: Location<'_>,
    state: &mut ModuleLowerState<'_, '_>,
) -> Result<()> {
    let sym = format!("__cobol_cancel_pending_{canon_sym}");
    let op = CobolStorageOp {
        sym_name: &sym,
        storage_kind: StorageKind::Working,
        byte_size: 1,
        alignment: 1,
        init_bytes: &[0],
    }
    .build(state.ctx, loc)?;
    let _ = state.module.body().append_operation(op);
    Ok(())
}

/// Compile-time metadata tracked per [`ModuleLowerState`] for nested visibility, `AS` aliases,
/// `INITIAL`/`CHAINING` markers, and post-lowering `ANY LENGTH` / `POINTER` / `NARG` IR fixups.
#[derive(Default)]
struct ModuleM11UnitRules {
    /// Raw MLIR `Module` operation pointer identifying the active compilation unit.
    module_raw_ptr: usize,
    /// Map of `child_canon_sym -> (parent_canon_sym, is_common)` for all nested programs in tree.
    contained: std::collections::BTreeMap<String, (String, bool)>,
    /// Exact-case `(parent_canon_opt, external_or_orig_name) -> canon_sym` for `AS "..."` / nested resolution.
    scoped_names: Vec<(Option<String>, String, String, bool)>,
    /// Canonical symbols of non-recursive `IS INITIAL` programs or `CHAINING` programs.
    guarded_targets: std::collections::BTreeSet<String>,
    /// Emitted marker symbol names to avoid duplicate `CobolProgramOp` wrappers.
    emitted_markers: std::collections::BTreeSet<String>,
    /// Recorded SSA pointer key -> `0`-based `USING` parameter index for `ANY LENGTH` items.
    any_len_ssa_ptrs: std::collections::BTreeMap<usize, usize>,
    /// Recorded SSA pointer keys of unsubscripted `POINTER` / `PROGRAM-POINTER` items.
    pointer_ssa_ptrs: std::collections::BTreeSet<usize>,
    /// Recorded SSA pointer keys of `NUMBER-OF-CALL-PARAMETERS` special-register views.
    narg_ssa_ptrs: std::collections::BTreeSet<usize>,
}

std::thread_local! {
    /// Per-thread lowering table keyed by `&state.program_symbols` address.
    static MODULE_M11_RULES: std::cell::RefCell<std::collections::BTreeMap<usize, ModuleM11UnitRules>> =
        const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}

/// Recursively records containment, `COMMON` visibility, and `PROGRAM-ID ... AS "..."` aliases
/// for `prog` and all nested descendants inside `rules`.
///
/// # Arguments
///
/// * `prog` - Current [`HirProgram`].
/// * `parent_canon` - Enclosing parent's canonical symbol (`None` for top-level program).
/// * `state` - Module lowering state.
/// * `rules` - Mutable [`ModuleM11UnitRules`].
/// * `alias_wrappers` - Output `(target_canon, exported_alias_sym)` pairs to emit.
fn collect_containment_subtree(
    prog: &HirProgram,
    parent_canon: Option<&str>,
    state: &ModuleLowerState<'_, '_>,
    rules: &mut ModuleM11UnitRules,
    alias_wrappers: &mut Vec<(String, String)>,
) {
    let Some((my_canon, _)) = state.program_symbols.get(&prog.id) else {
        return;
    };
    let my_canon = my_canon.clone();
    let is_comm = parent_canon.is_some() && is_common_nested_prog(prog, state);
    if let Some(p_sym) = parent_canon {
        rules
            .contained
            .entry(my_canon.clone())
            .or_insert_with(|| (p_sym.to_owned(), is_comm));
        for ((uid, _), (alt_canon, _)) in &state.alt_entry_symbols {
            if *uid == prog.id {
                rules
                    .contained
                    .entry(alt_canon.clone())
                    .or_insert_with(|| (p_sym.to_owned(), false));
            }
        }
    }
    let orig_name = state
        .interner
        .resolve_original(prog.name)
        .unwrap_or("PROG")
        .trim()
        .to_owned();
    let as_alias = extract_program_id_as_literal(prog, state);
    let effective_name = as_alias.clone().unwrap_or_else(|| orig_name.clone());
    let rec_tuple = (
        parent_canon.map(str::to_owned),
        effective_name.clone(),
        my_canon.clone(),
        prog.recursivity == HirRecursivity::Recursive,
    );
    if !rules.scoped_names.contains(&rec_tuple) {
        rules.scoped_names.push(rec_tuple);
    }
    if let Some(as_lit) = as_alias {
        let mangled_as = coblang_dynload::mangle_program_symbol(
            &as_lit,
            coblang_dynload::SymbolMangleStyle::CobolCanonical,
        );
        if mangled_as != my_canon
            && !state
                .program_symbols
                .values()
                .any(|(c, _)| c == &mangled_as)
            && rules.emitted_markers.insert(mangled_as.clone())
        {
            alias_wrappers.push((my_canon.clone(), mangled_as));
        }
    }
    for child in &prog.nested {
        collect_containment_subtree(child, Some(&my_canon), state, rules, alias_wrappers);
    }
}

/// Emits a private `CobolProgramOp` stub with `raw_c_alias = exported_sym` so `lower_to_llvm`
/// exports `@<exported_sym>` without perturbing `primary_prog_sym`.
///
/// # Arguments
///
/// * `stub_tag` - Unique internal suffix for `__cobol_proc_m11_<stub_tag>`.
/// * `exported_sym` - Public symbol name to export via `raw_c_alias`.
/// * `forward_to` - Optional canonical COBOL symbol to forward control to (`AS "..."` trampoline).
/// * `rc_slot_sym` - Program `RETURN-CODE` storage symbol.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_exported_marker_or_alias_stub(
    stub_tag: &str,
    exported_sym: &str,
    forward_to: Option<&str>,
    rc_slot_sym: &str,
    state: &mut ModuleLowerState<'_, '_>,
    loc: Location<'_>,
) -> Result<()> {
    let region = Region::new();
    let blk = region.append_block(Block::new(&[]));
    if let Some(target_sym) = forward_to {
        let call_op = CobolCallOp {
            dispatch: CallDispatchKind::StaticSymbol,
            callee: target_sym,
            args: &[],
            exception_branches: ExceptionBranches::None,
        }
        .build(state.ctx, loc)?;
        let _ = blk.append_operation(call_op);
    }
    let gb = CobolGobackOp {
        mode: GobackMode::ExitProgram,
    }
    .build(state.ctx, loc)?;
    let _ = blk.append_operation(gb);
    let priv_sym = format!("__cobol_proc_m11_{stub_tag}");
    let op = CobolProgramOp {
        sym_name: priv_sym,
        raw_c_alias: exported_sym.to_owned(),
        rc_slot_sym: rc_slot_sym.to_owned(),
        initial_state: InitialStateMode::Retained,
        recursivity: RecursivityMode::Recursive,
        entry_convention: EntryConventionMode::Cobol,
        body: region,
    }
    .build(state.ctx, loc)?;
    let _ = state.module.body().append_operation(op);
    Ok(())
}

/// Records nested program containment and `INITIAL`/`CHAINING`/`PRIMARY` markers for `prog_ctx.prog`.
///
/// # Arguments
///
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn register_program_m11_markers_and_tree(
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    state: &mut ModuleLowerState<'_, '_>,
    loc: Location<'_>,
) -> Result<()> {
    let key = (&raw const state.program_symbols) as usize;
    let is_nonrec_init = prog_ctx.prog.initial_state == HirInitialState::ResetInitial
        && prog_ctx.prog.recursivity != HirRecursivity::Recursive;
    let has_chaining = prog_ctx
        .prog
        .using_params
        .iter()
        .any(|p| p.source == HirParamSource::Chaining);

    let mod_ptr_id = state.module.as_operation().to_raw().ptr as usize;
    let mut new_markers: Vec<String> = Vec::new();
    let mut alias_wrappers: Vec<(String, String)> = Vec::new();
    let mut is_top_level = false;
    MODULE_M11_RULES.with(|cell| {
        let mut map = cell.borrow_mut();
        let entry = map.entry(key).or_default();
        if entry.module_raw_ptr != mod_ptr_id {
            *entry = ModuleM11UnitRules {
                module_raw_ptr: mod_ptr_id,
                ..ModuleM11UnitRules::default()
            };
        }
        entry.any_len_ssa_ptrs.clear();
        entry.pointer_ssa_ptrs.clear();
        entry.narg_ssa_ptrs.clear();
        is_top_level = !entry.contained.contains_key(&prog_ctx.canon_sym);
        let parent_c = entry
            .contained
            .get(&prog_ctx.canon_sym)
            .map(|(p, _)| p.clone());
        collect_containment_subtree(
            prog_ctx.prog,
            parent_c.as_deref(),
            state,
            entry,
            &mut alias_wrappers,
        );
        if is_nonrec_init || has_chaining {
            let _ = entry.guarded_targets.insert(prog_ctx.canon_sym.clone());
        }
        if is_top_level && !prog_ctx.is_udf_unit {
            let pm = format!("__coblang_primary_{}", prog_ctx.canon_sym);
            if entry.emitted_markers.insert(pm.clone()) {
                new_markers.push(pm);
            }
        }
        if is_nonrec_init {
            let m = format!("__cobol_nonrec_init_{}", prog_ctx.canon_sym);
            if entry.emitted_markers.insert(m.clone()) {
                new_markers.push(m);
            }
        }
        if has_chaining {
            let m = format!("__cobol_chaining_{}", prog_ctx.canon_sym);
            if entry.emitted_markers.insert(m.clone()) {
                new_markers.push(m);
            }
        }
    });

    for (idx, sym) in new_markers.iter().enumerate() {
        let tag = format!("mk_{}_{idx}", prog_ctx.prog.id.as_u32());
        emit_exported_marker_or_alias_stub(&tag, sym, None, "__coblang_rc_0", state, loc)?;
    }
    for (idx, (target_c, alias_sym)) in alias_wrappers.iter().enumerate() {
        let tag = format!("as_{}_{idx}", prog_ctx.prog.id.as_u32());
        emit_exported_marker_or_alias_stub(
            &tag,
            alias_sym,
            Some(target_c),
            "__coblang_rc_0",
            state,
            loc,
        )?;
    }
    let _ = is_top_level;
    Ok(())
}

/// Extracts an explicit `PROGRAM-ID. ident AS "literal"` external name from `prog.span` when present.
///
/// # Arguments
///
/// * `prog` - Inspected [`HirProgram`].
/// * `state` - Module lowering state.
#[must_use]
fn extract_program_id_as_literal(
    prog: &HirProgram,
    state: &ModuleLowerState<'_, '_>,
) -> Option<String> {
    let file = state.source_map.get_file(prog.span.file_id).ok()?;
    let start = usize::try_from(prog.span.start.as_u32()).unwrap_or(0);
    let src = file.content();
    let window_end = start.saturating_add(240).min(src.len());
    let head = src.get(start..window_end)?;
    let period_end = head.find('.').unwrap_or(head.len());
    let clause = head.get(..period_end)?;
    let upper = clause.to_ascii_uppercase();
    let mut search_from = 0_usize;
    while let Some(rel) = upper.get(search_from..)?.find("AS") {
        let idx = search_from + rel;
        let prev_ok = idx == 0
            || upper
                .as_bytes()
                .get(idx - 1)
                .is_some_and(u8::is_ascii_whitespace);
        let after = idx + 2;
        let next_ok = upper
            .as_bytes()
            .get(after)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'"' || *b == b'\'');
        if prev_ok && next_ok {
            let rest = clause.get(after..)?.trim_start();
            let quote = rest.chars().next()?;
            if quote == '"' || quote == '\'' {
                let inner = rest.get(1..)?;
                let end_q = inner.find(quote)?;
                return Some(inner.get(..end_q)?.to_owned());
            }
        }
        search_from = after;
    }
    None
}

/// Inspects source text at `child.span` for the `COMMON` attribute keyword on a nested `PROGRAM-ID`.
///
/// # Arguments
///
/// * `child` - Nested [`coblang_hir::HirProgram`].
/// * `state` - Module lowering state.
#[must_use]
fn is_common_nested_prog(child: &HirProgram, state: &ModuleLowerState<'_, '_>) -> bool {
    let Ok(file) = state.source_map.get_file(child.span.file_id) else {
        return false;
    };
    let start = usize::try_from(child.span.start.as_u32()).unwrap_or(0);
    let src = file.content();
    let window_end = start.saturating_add(240).min(src.len());
    let head = src.get(start..window_end).unwrap_or("");
    let before_div = head
        .to_ascii_uppercase()
        .split("ENVIRONMENT")
        .next()
        .unwrap_or("")
        .split("DATA")
        .next()
        .unwrap_or("")
        .split("PROCEDURE")
        .next()
        .unwrap_or("")
        .to_owned();
    before_div
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .any(|tok| tok == "COMMON")
}

/// Returns `true` when `root_id` belongs to `LOCAL-STORAGE` (either directly or as an `INDEXED BY`
/// index item owned by a `LOCAL-STORAGE` `OCCURS` table, e.g. `0011_local_storage_3`).
///
/// # Arguments
///
/// * `root_id` - Candidate root [`DataItemId`].
/// * `prog` - Enclosing [`HirProgram`].
#[must_use]
fn is_local_storage_or_index_root(root_id: DataItemId, prog: &HirProgram) -> bool {
    let Some(item) = prog.data_items.get(root_id.as_u32() as usize) else {
        return false;
    };
    if item.section == HirStorageSection::LocalStorage {
        return true;
    }
    if item.ty == HirType::Index {
        return prog.data_items.iter().any(|di| {
            di.section == HirStorageSection::LocalStorage
                && di
                    .dimensions
                    .iter()
                    .any(|occ| occ.indexed_by.contains(&root_id))
        });
    }
    false
}

/// Returns `true` when `prog_ctx` has non-recursive `DirectBuffer` `LOCAL-STORAGE` roots saved via `M13RecFrame`.
///
/// # Arguments
///
/// * `prog_ctx` - Program lowering context.
#[must_use]
fn has_saved_direct_local_storage(prog_ctx: &ProgramLowerCtx<'_, '_, '_>) -> bool {
    if prog_ctx.is_udf_unit || prog_ctx.prog.recursivity == HirRecursivity::Recursive {
        return false;
    }
    prog_ctx.storage.roots.iter().any(|root| {
        root.backing == RootBackingKind::DirectBuffer
            && is_local_storage_or_index_root(root.root_id, prog_ctx.prog)
    })
}

/// Emits Milestone M11 program entry startup: `LOCAL-STORAGE` / `IS INITIAL` / `CANCEL` state reset,
/// `NUMBER-OF-CALL-PARAMETERS` sync, and `PROCEDURE DIVISION USING / CHAINING` parameter binding.
///
/// # Arguments
///
/// * `block` - Program entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
pub(crate) fn emit_m11_program_entry_prologue<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    register_program_m11_markers_and_tree(prog_ctx, state, loc)?;
    emit_storage_reinit_and_cancel_check(block, prog_ctx, state, loc)?;
    emit_narg_special_register_sync(block, prog_ctx, state, loc)?;
    emit_formal_params_prologue(block, prog_ctx, state, loc)
}

/// Reinitializes `LOCAL-STORAGE` (and `IS INITIAL` `WORKING-STORAGE`) on every entry and checks
/// `@__cobol_cancel_pending_<canon_sym>` to restore `WORKING-STORAGE` after `CANCEL`.
///
/// # Arguments
///
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_storage_reinit_and_cancel_check<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let is_initial = prog_ctx.prog.initial_state == HirInitialState::ResetInitial;
    let save_local = has_saved_direct_local_storage(prog_ctx);
    if save_local {
        let _ = emit_rt_call(
            RtDispatchTarget::M13RecFrameBegin,
            &[],
            block,
            prog_ctx,
            state,
            loc,
        )?;
    }
    let mut cancel_ws_roots = Vec::new();
    for root in &prog_ctx.storage.roots {
        if root.backing != RootBackingKind::DirectBuffer {
            continue;
        }
        let is_ls = is_local_storage_or_index_root(root.root_id, prog_ctx.prog);
        let sec = prog_ctx
            .prog
            .data_items
            .get(root.root_id.as_u32() as usize)
            .map(|it| it.section);
        if is_ls || is_initial {
            let r_ptr = emit_storage_ptr(
                &root.sym_name,
                0,
                root.byte_size.max(1),
                block,
                prog_ctx,
                state,
                loc,
            )?;
            if save_local && is_ls {
                let sz_v = emit_i64(
                    i64::from(root.byte_size.max(1)),
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
                let _ = emit_rt_call(
                    RtDispatchTarget::M13RecFrameSave,
                    &[r_ptr, sz_v],
                    block,
                    prog_ctx,
                    state,
                    loc,
                )?;
            }
            apply_based_root_value_image(r_ptr, root, block, prog_ctx, state, loc)?;
        } else if sec == Some(HirStorageSection::WorkingStorage) {
            cancel_ws_roots.push(root);
        }
    }
    if cancel_ws_roots.is_empty() {
        return Ok(());
    }
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let flag_sym = format!("__cobol_cancel_pending_{}", prog_ctx.canon_sym);
    let flag_ptr = emit_storage_ptr(&flag_sym, 0, 1, block, prog_ctx, state, loc)?;
    let flag_val = append_val(
        block,
        llvm::load(raw, flag_ptr, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let z_i8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    let is_cancelled = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Ne, flag_val, z_i8, loc),
        prog_ctx.fallback_val,
    );
    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    let _ = then_blk.append_operation(llvm::store(
        raw,
        z_i8,
        flag_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    for root in cancel_ws_roots {
        let r_ptr = emit_storage_ptr(
            &root.sym_name,
            0,
            root.byte_size.max(1),
            &then_blk,
            prog_ctx,
            state,
            loc,
        )?;
        apply_based_root_value_image(r_ptr, root, &then_blk, prog_ctx, state, loc)?;
    }
    let _ = then_blk.append_operation(scf::r#yield(&[], loc));
    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    let _ = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ = block.append_operation(scf::r#if(is_cancelled, &[], then_reg, else_reg, loc));
    Ok(())
}

/// Populates the `NUMBER-OF-CALL-PARAMETERS` special register at program entry when declared.
///
/// # Arguments
///
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_narg_special_register_sync<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let narg_loc = prog_ctx
        .prog
        .data_items
        .iter()
        .find_map(|it| {
            if it.section == HirStorageSection::SpecialRegister
                && it
                    .name
                    .and_then(|s| state.interner.resolve_canonical(s).ok())
                    == Some("NUMBER-OF-CALL-PARAMETERS")
            {
                Some(it.id)
            } else {
                None
            }
        })
        .and_then(|id| prog_ctx.storage.items.get(id.as_u32() as usize)?.as_ref());
    let Some(item_loc) = narg_loc else {
        return Ok(());
    };
    let reg_ptr = emit_storage_ptr(
        &item_loc.root_storage_sym,
        item_loc.base_byte_offset,
        4,
        block,
        prog_ctx,
        state,
        loc,
    )?;
    let narg_i32 = emit_rt_call(
        RtDispatchTarget::CurrentNarg,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    )?;
    let _ = block.append_operation(llvm::store(
        state.ctx.raw(),
        narg_i32,
        reg_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    Ok(())
}

/// Binds all `PROCEDURE DIVISION USING` and `CHAINING` formal parameters at program entry.
///
/// # Arguments
///
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_lines,
    reason = "Complete USING, RETURNING, and CHAINING formal parameter binding prologue."
)]
fn emit_formal_params_prologue<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let null_ptr = append_val(block, llvm::zero(ptr_ty, loc), prog_ctx.fallback_val);
    let mut using_idx = usize::from(prog_ctx.is_udf_unit);
    let mut chain_idx = 1_usize;

    if prog_ctx.is_udf_unit
        && let Some(ret_id) = prog_ctx.prog.returning_item
        && let Some(Some(ret_loc)) = prog_ctx.storage.items.get(ret_id.as_u32() as usize)
    {
        let zero_idx = emit_i64(0, block, prog_ctx, state, loc);
        let ret_ptr = emit_rt_call(
            RtDispatchTarget::GetCallParam,
            &[zero_idx, null_ptr],
            block,
            prog_ctx,
            state,
            loc,
        )?;
        let slot_ptr =
            emit_storage_ptr(&ret_loc.root_storage_sym, 0, 8, block, prog_ctx, state, loc)?;
        let _ = block.append_operation(llvm::store(
            raw,
            ret_ptr,
            slot_ptr,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        if let Some(root_rec) = prog_ctx.storage.roots.get(ret_loc.root_idx) {
            let init_img = root_rec.init.static_image_slice();
            if init_img.is_empty() {
                let fill_byte: u8 = if matches!(
                    ret_loc.field_spec.desc.ty.category(),
                    DataCategory::Alphanumeric
                        | DataCategory::Alphabetic
                        | DataCategory::AlphanumericEdited
                        | DataCategory::NumericEdited
                ) {
                    b' '
                } else {
                    0
                };
                let fill_len = usize::try_from(root_rec.byte_size.max(1)).unwrap_or(1);
                let fill_vec = vec![fill_byte; fill_len];
                let (fp, fl) = emit_const_slice(&fill_vec, block, prog_ctx, state, loc)?;
                emit_raw_memcpy(ret_ptr, fp, fl, block, prog_ctx, state, loc)?;
            } else {
                let (ip, il) = emit_const_slice(init_img, block, prog_ctx, state, loc)?;
                emit_raw_memcpy(ret_ptr, ip, il, block, prog_ctx, state, loc)?;
            }
        }
    }

    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let one64 = emit_i64(1, block, prog_ctx, state, loc);
    let sz_slot = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            one64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );

    for up in &prog_ctx.prog.using_params {
        let Some(Some(item_loc)) = prog_ctx.storage.items.get(up.item.as_u32() as usize) else {
            continue;
        };
        match up.source {
            HirParamSource::Using => {
                let idx_v = emit_i64(
                    i64::try_from(using_idx).unwrap_or(0),
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
                using_idx += 1;
                let z64 = emit_i64(0, block, prog_ctx, state, loc);
                let _ = block.append_operation(llvm::store(
                    raw,
                    z64,
                    sz_slot,
                    loc,
                    llvm::LoadStoreOptions::new(),
                ));
                let arg_ptr = emit_rt_call(
                    RtDispatchTarget::GetCallParam,
                    &[idx_v, sz_slot],
                    block,
                    prog_ctx,
                    state,
                    loc,
                )?;
                let got_sz = append_val(
                    block,
                    llvm::load(raw, sz_slot, i64_ty, loc, llvm::LoadStoreOptions::new()),
                    prog_ctx.fallback_val,
                );
                let slot_ptr = emit_storage_ptr(
                    &item_loc.root_storage_sym,
                    0,
                    8,
                    block,
                    prog_ctx,
                    state,
                    loc,
                )?;
                let is_any_len = up.length_mode == coblang_hir::HirParamLengthMode::AnyLength;
                let is_by_val = up.mode == HirPassingMode::ByValue && !is_any_len;
                let bound_ptr = if is_by_val {
                    materialize_by_value_formal(
                        (arg_ptr, got_sz),
                        item_loc,
                        block,
                        prog_ctx,
                        state,
                        loc,
                    )?
                } else if is_any_len {
                    let (dummy_ptr, _) = emit_const_slice(b" ", block, prog_ctx, state, loc)?;
                    let p_int = emit_ptr_to_i64(arg_ptr, block, prog_ctx, state, loc);
                    let z_int = emit_i64(0, block, prog_ctx, state, loc);
                    let is_null = append_val(
                        block,
                        arith::cmpi(raw, CmpiPredicate::Eq, p_int, z_int, loc),
                        prog_ctx.fallback_val,
                    );
                    append_val(
                        block,
                        arith::select(is_null, dummy_ptr, arg_ptr, loc),
                        prog_ctx.fallback_val,
                    )
                } else {
                    arg_ptr
                };
                let _ = block.append_operation(llvm::store(
                    raw,
                    bound_ptr,
                    slot_ptr,
                    loc,
                    llvm::LoadStoreOptions::new(),
                ));
            }
            HirParamSource::Chaining => {
                let cap = i64::from(item_loc.elem_byte_len.max(256));
                let cap_v = emit_i64(cap, block, prog_ctx, state, loc);
                let idx_v = emit_i64(
                    i64::try_from(chain_idx).unwrap_or(1),
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
                chain_idx += 1;
                let buf_ptr = append_val(
                    prog_ctx.entry_block,
                    llvm::alloca(
                        raw,
                        cap_v,
                        ptr_ty,
                        loc,
                        llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
                    ),
                    prog_ctx.fallback_val,
                );
                let got_len = emit_rt_call(
                    RtDispatchTarget::CopyCliArg,
                    &[idx_v, buf_ptr, cap_v],
                    block,
                    prog_ctx,
                    state,
                    loc,
                )?;
                let ch_place = HirPlace {
                    item: up.item,
                    static_offset: ByteOffset::new(item_loc.base_byte_offset),
                    subscripts: Vec::new(),
                    refmod: None,
                    effective_ty: item_loc.field_spec.desc.ty.clone(),
                    check_mask: ExceptionCheckMask::NONE,
                    span: up.span,
                };
                emit_chaining_move_if_present(
                    &ch_place, buf_ptr, got_len, block, prog_ctx, state, loc,
                )?;
            }
        }
    }
    Ok(())
}

/// Allocates or selects the local backing buffer for a `BY VALUE` formal parameter.
///
/// # Arguments
///
/// * `item_loc` - Resolved formal parameter storage entry.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn alloc_by_value_formal_buf<'ctx, 'b, 'e: 'b>(
    item_loc: &ResolvedItemStorage,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    if prog_ctx.prog.recursivity == HirRecursivity::NonRecursive && item_loc.elem_byte_len <= 40 {
        emit_storage_ptr(
            &item_loc.root_storage_sym,
            8,
            item_loc.elem_byte_len.max(8),
            block,
            prog_ctx,
            state,
            loc,
        )
    } else {
        let raw = state.ctx.raw();
        let ptr_ty = llvm_ptr_type(state.ctx);
        let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
        let alloc_sz = emit_i64(
            i64::from(item_loc.elem_byte_len.max(8)),
            block,
            prog_ctx,
            state,
            loc,
        );
        Ok(append_val(
            prog_ctx.entry_block,
            llvm::alloca(
                raw,
                alloc_sz,
                ptr_ty,
                loc,
                llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
            ),
            prog_ctx.fallback_val,
        ))
    }
}

/// Converts a 64-bit `BY VALUE` word into a zoned, packed, or numeric-edited formal parameter buffer.
///
/// # Arguments
///
/// * `word64` - Incoming 64-bit integer value.
/// * `local_buf` - Destination formal buffer pointer.
/// * `item_loc` - Resolved formal parameter storage entry.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn store_by_value_decimal_formal<'ctx, 'b, 'e: 'b>(
    word64: Value<'ctx, 'b>,
    local_buf: Value<'ctx, 'b>,
    item_loc: &ResolvedItemStorage,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let one64 = emit_i64(1, block, prog_ctx, state, loc);
    let eight64 = emit_i64(8, block, prog_ctx, state, loc);
    let src_slot = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            one64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let _ = block.append_operation(llvm::store(
        raw,
        word64,
        src_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let src_spec = make_runtime_field_spec(
        HirType::BinaryInt {
            byte_width: 8,
            digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        prog_ctx.prog.formatting,
    );
    let dst_len = emit_i64(
        i64::from(item_loc.elem_byte_len),
        block,
        prog_ctx,
        state,
        loc,
    );
    let (src_sp_p, src_sp_l) = emit_spec_slice(&src_spec, block, prog_ctx, state, loc)?;
    let (dst_sp_p, dst_sp_l) = emit_spec_slice(&item_loc.field_spec, block, prog_ctx, state, loc)?;
    let kind_v = emit_i32(
        RuntimeMoveSourceKind::Field.to_abi_code(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ = emit_rt_call(
        RtDispatchTarget::MoveDesc,
        &[
            kind_v, src_slot, eight64, src_sp_p, src_sp_l, local_buf, dst_len, dst_sp_p, dst_sp_l,
        ],
        block,
        prog_ctx,
        state,
        loc,
    )?;
    Ok(())
}

/// Stores the low `byte_width` bytes of `word64` into `local_buf` in big-endian byte order.
///
/// # Arguments
///
/// * `word64` - Source 64-bit integer SSA value.
/// * `local_buf` - Destination stack buffer.
/// * `byte_width` - Byte width (`1`, `2`, `4`, or `8`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn store_by_value_big_endian_formal<'ctx, 'b, 'e: 'b>(
    word64: Value<'ctx, 'b>,
    local_buf: Value<'ctx, 'b>,
    byte_width: u8,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    for idx in 0..byte_width {
        let shift_bits = i64::from((byte_width - 1 - idx) * 8);
        let sh_v = emit_i64(shift_bits, block, prog_ctx, state, loc);
        let shifted = append_val(
            block,
            arith::shrui(word64, sh_v, loc),
            prog_ctx.fallback_val,
        );
        let b_val = append_val(
            block,
            arith::trunci(shifted, i8_ty, loc),
            prog_ctx.fallback_val,
        );
        let off_v = emit_i64(i64::from(idx), block, prog_ctx, state, loc);
        let dst_b = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, local_buf, &[off_v], i8_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
        let _ = block.append_operation(llvm::store(
            raw,
            b_val,
            dst_b,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
}

/// Materializes an incoming `BY VALUE` call argument into local addressable storage matching `item_loc`.
///
/// # Arguments
///
/// * `arg_pair` - `(arg_ptr, got_sz)` returned by `coblang_rt_get_call_param`.
/// * `item_loc` - Resolved formal parameter storage entry.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn materialize_by_value_formal<'ctx, 'b, 'e: 'b>(
    arg_pair: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    item_loc: &ResolvedItemStorage,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let (arg_ptr, got_sz) = arg_pair;
    let raw = state.ctx.raw();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let local_buf = alloc_by_value_formal_buf(item_loc, block, prog_ctx, state, loc)?;
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let has_buf = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Sgt, got_sz, z64, loc),
        prog_ctx.fallback_val,
    );
    let buf_reg = Region::new();
    let buf_blk = buf_reg.append_block(Block::new(&[]));
    let cap64 = emit_i64(
        i64::from(item_loc.elem_byte_len.max(1)),
        &buf_blk,
        prog_ctx,
        state,
        loc,
    );
    let is_smaller = append_val(
        &buf_blk,
        arith::cmpi(raw, CmpiPredicate::Ult, got_sz, cap64, loc),
        prog_ctx.fallback_val,
    );
    let copy_n = append_val(
        &buf_blk,
        arith::select(is_smaller, got_sz, cap64, loc),
        prog_ctx.fallback_val,
    );
    emit_raw_memcpy(local_buf, arg_ptr, copy_n, &buf_blk, prog_ctx, state, loc)?;
    let _ = buf_blk.append_operation(scf::r#yield(&[], loc));

    let reg_reg = Region::new();
    let reg_blk = reg_reg.append_block(Block::new(&[]));
    let word64 = emit_ptr_to_i64(arg_ptr, &reg_blk, prog_ctx, state, loc);
    match &item_loc.field_spec.desc.ty {
        HirType::BinaryInt {
            byte_width,
            endian: BinaryEndianness::BigEndian,
            ..
        } => {
            store_by_value_big_endian_formal(
                word64,
                local_buf,
                *byte_width,
                &reg_blk,
                prog_ctx,
                state,
                loc,
            );
        }
        HirType::FloatBinary {
            width: coblang_hir::FloatBinaryWidth::Bits32,
        } => {
            let w32 = append_val(
                &reg_blk,
                arith::trunci(word64, i32_ty, loc),
                prog_ctx.fallback_val,
            );
            let _ = reg_blk.append_operation(llvm::store(
                raw,
                w32,
                local_buf,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
        HirType::ZonedDecimal { .. }
        | HirType::PackedDecimal { .. }
        | HirType::NumericEdited { .. } => {
            store_by_value_decimal_formal(
                word64, local_buf, item_loc, &reg_blk, prog_ctx, state, loc,
            )?;
        }
        HirType::Pointer | HirType::ProgramPointer => {
            store_by_value_pointer_formal(
                (arg_ptr, got_sz, word64),
                local_buf,
                &reg_blk,
                prog_ctx,
                state,
                loc,
            );
        }
        _ => {
            let _ = reg_blk.append_operation(llvm::store(
                raw,
                word64,
                local_buf,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
    }
    let _ = reg_blk.append_operation(scf::r#yield(&[], loc));
    let _ = block.append_operation(scf::r#if(has_buf, &[], buf_reg, reg_reg, loc));
    Ok(local_buf)
}

/// Stores a `BY VALUE` `POINTER` or `PROGRAM-POINTER` formal parameter into `local_buf`.
///
/// # Arguments
///
/// * `incoming` - `(arg_ptr, got_sz, word64)` incoming call-frame values.
/// * `local_buf` - Destination formal buffer pointer.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn store_by_value_pointer_formal<'ctx, 'b, 'e: 'b>(
    incoming: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>),
    local_buf: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (arg_ptr, got_sz, word64) = incoming;
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let eight64 = emit_i64(8, block, prog_ctx, state, loc);
    let is_ref_slot = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, got_sz, eight64, loc),
        prog_ctx.fallback_val,
    );
    let then_reg = Region::new();
    let tb = then_reg.append_block(Block::new(&[]));
    let deref_w = append_val(
        &tb,
        llvm::load(raw, arg_ptr, i64_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let _ = tb.append_operation(llvm::store(
        raw,
        deref_w,
        local_buf,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let _ = tb.append_operation(scf::r#yield(&[], loc));
    let else_reg = Region::new();
    let eb = else_reg.append_block(Block::new(&[]));
    let _ = eb.append_operation(llvm::store(
        raw,
        word64,
        local_buf,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let _ = eb.append_operation(scf::r#yield(&[], loc));
    let _ = block.append_operation(scf::r#if(is_ref_slot, &[], then_reg, else_reg, loc));
}

/// Conditionally executes an alphanumeric `MOVE` of `buf_ptr[..got_len]` into `place` when `got_len >= 0`.
///
/// # Arguments
///
/// * `place` - Target `CHAINING` [`HirPlace`].
/// * `buf_ptr` - Copied CLI argument buffer.
/// * `got_len` - Copied byte count (`-1` when omitted).
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_chaining_move_if_present<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    buf_ptr: Value<'ctx, 'b>,
    got_len: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let has_arg = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Sge, got_len, z64, loc),
        prog_ctx.fallback_val,
    );
    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    let dst_view = lower_place_view(place, &then_blk, prog_ctx, state)?;
    let (empty_ptr, empty_len) = emit_const_slice(&[], &then_blk, prog_ctx, state, loc)?;
    let kind_v = emit_i32(
        RuntimeMoveSourceKind::AlphanumericLiteral.to_abi_code(),
        &then_blk,
        prog_ctx,
        state,
        loc,
    );
    let (dst_spec_ptr, dst_spec_len) =
        emit_spec_slice(&dst_view.spec, &then_blk, prog_ctx, state, loc)?;
    let _ = emit_rt_call(
        RtDispatchTarget::MoveDesc,
        &[
            kind_v,
            buf_ptr,
            got_len,
            empty_ptr,
            empty_len,
            dst_view.ptr,
            dst_view.len_i64,
            dst_spec_ptr,
            dst_spec_len,
        ],
        &then_blk,
        prog_ctx,
        state,
        loc,
    )?;
    let _ = then_blk.append_operation(scf::r#yield(&[], loc));
    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    let _ = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ = block.append_operation(scf::r#if(has_arg, &[], then_reg, else_reg, loc));
    Ok(())
}

/// Builds an unsubscripted [`HirPlace`] for `item` from `prog.data_items`.
///
/// # Arguments
///
/// * `item` - Target [`DataItemId`].
/// * `span` - Source span.
/// * `prog` - Enclosing [`HirProgram`].
fn make_direct_item_place(
    item: DataItemId,
    span: SourceSpan,
    prog: &HirProgram,
) -> Option<HirPlace> {
    let di = prog.data_items.get(item.as_u32() as usize)?;
    Some(HirPlace {
        item,
        static_offset: di.byte_offset,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: di.ty.clone(),
        check_mask: ExceptionCheckMask::NONE,
        span,
    })
}

/// Copies `prog.returning_item` (when declared on `PROCEDURE DIVISION RETURNING`) into `RETURN-CODE`
/// prior to `GOBACK`, `EXIT PROGRAM`, or program fallthrough.
///
/// # Arguments
///
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if expression evaluation fails.
pub(crate) fn emit_returning_item_sync<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if let Some(ret_id) = prog_ctx.prog.returning_item
        && let Some(ret_place) = make_direct_item_place(ret_id, prog_ctx.prog.span, prog_ctx.prog)
    {
        let raw = state.ctx.raw();
        let ptr_ty = llvm_ptr_type(state.ctx);
        let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
        let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
        let v = lower_place_view(&ret_place, block, prog_ctx, state)?;
        let (sp_p, sp_l) = if matches!(v.spec.desc.ty, HirType::Pointer | HirType::ProgramPointer) {
            let null_p = append_val(block, llvm::zero(ptr_ty, loc), prog_ctx.fallback_val);
            let z64 = emit_i64(0, block, prog_ctx, state, loc);
            (null_p, z64)
        } else {
            emit_spec_slice(&v.spec, block, prog_ctx, state, loc)?
        };
        let four64 = emit_i64(4, block, prog_ctx, state, loc);
        let pkt_ptr = append_val(
            prog_ctx.entry_block,
            llvm::alloca(
                raw,
                four64,
                ptr_ty,
                loc,
                llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
            ),
            prog_ctx.fallback_val,
        );
        let vp_i64 = emit_ptr_to_i64(v.ptr, block, prog_ctx, state, loc);
        let sp_i64 = emit_ptr_to_i64(sp_p, block, prog_ctx, state, loc);
        for (idx, word) in [vp_i64, v.len_i64, sp_i64, sp_l].into_iter().enumerate() {
            let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
            let slot = append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, pkt_ptr, &[idx_v], i64_ty, ptr_ty, loc),
                prog_ctx.fallback_val,
            );
            let _ = block.append_operation(llvm::store(
                raw,
                word,
                slot,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
        let sel_save = emit_i64(-2, block, prog_ctx, state, loc);
        let ret_ptr = emit_rt_call(
            RtDispatchTarget::GetCallParam,
            &[sel_save, pkt_ptr],
            block,
            prog_ctx,
            state,
            loc,
        )?;
        let ret_i64 = emit_ptr_to_i64(ret_ptr, block, prog_ctx, state, loc);
        let cval = append_val(
            block,
            arith::trunci(ret_i64, i32_ty, loc),
            prog_ctx.fallback_val,
        );
        let set_op = CobolSetReturnCodeOp { code: cval }.build(state.ctx, loc)?;
        let _ = block.append_operation(set_op);
    }
    rewrite_m11_special_ops_in_block(block, prog_ctx, state, loc)?;
    if has_saved_direct_local_storage(prog_ctx) {
        let _ = emit_rt_call(
            RtDispatchTarget::M13RecFrameRestore,
            &[],
            block,
            prog_ctx,
            state,
            loc,
        )?;
    }
    Ok(())
}

/// Inserts `op` right after `anchor` inside `blk`, updating `anchor` and returning result `0` (or `fallback`).
///
/// # Arguments
///
/// * `blk` - Enclosing block.
/// * `anchor` - Mutable insertion cursor (`OperationRef`).
/// * `op` - Newly built [`Operation`].
/// * `fallback` - Fallback SSA [`Value`] for zero-result operations.
fn insert_after_cursor<'ctx, 'b>(
    blk: &'b Block<'ctx>,
    anchor: &mut OperationRef<'ctx, 'b>,
    op: Operation<'ctx>,
    fallback: Value<'ctx, 'b>,
) -> Value<'ctx, 'b> {
    let inserted = blk.insert_operation_after(*anchor, op);
    *anchor = inserted;
    inserted.result(0).map_or(fallback, Into::into)
}

/// Inserts an `i64` constant right after `anchor` inside `blk`.
///
/// # Arguments
///
/// * `val` - Constant signed 64-bit integer.
/// * `blk` - Enclosing block.
/// * `anchor` - Mutable insertion cursor.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn insert_i64_after<'ctx, 'b, 'e: 'b>(
    val: i64,
    blk: &'b Block<'ctx>,
    anchor: &mut OperationRef<'ctx, 'b>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    insert_after_cursor(
        blk,
        anchor,
        arith::constant(raw, IntegerAttribute::new(i64_ty, val).into(), loc),
        prog_ctx.fallback_val,
    )
}

/// Loads the dynamic byte length (`>= 1`) of `0`-based `USING` parameter `slot_idx` after `anchor`.
///
/// # Arguments
///
/// * `slot_idx` - Zero-based `USING` parameter index.
/// * `blk` - Enclosing block.
/// * `anchor` - Mutable insertion cursor.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn insert_any_len_runtime_size<'ctx, 'b, 'e: 'b>(
    slot_idx: usize,
    blk: &'b Block<'ctx>,
    anchor: &mut OperationRef<'ctx, 'b>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let one64 = insert_i64_after(1, blk, anchor, prog_ctx, state, loc);
    let sz_slot = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            emit_i64(1, prog_ctx.entry_block, prog_ctx, state, loc),
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let _ = insert_after_cursor(
        blk,
        anchor,
        llvm::store(raw, one64, sz_slot, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let idx_v = insert_i64_after(
        i64::try_from(slot_idx.saturating_add(1)).unwrap_or(1),
        blk,
        anchor,
        prog_ctx,
        state,
        loc,
    );
    let get_op = CobolRtDispatchOp {
        target: RtDispatchTarget::GetCallParam,
        operands: &[idx_v, sz_slot],
    }
    .build(state.ctx, loc)?;
    let _ = insert_after_cursor(blk, anchor, get_op, prog_ctx.fallback_val);
    let loaded = insert_after_cursor(
        blk,
        anchor,
        llvm::load(raw, sz_slot, i64_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let gt0 = insert_after_cursor(
        blk,
        anchor,
        arith::cmpi(raw, CmpiPredicate::Sgt, loaded, one64, loc),
        prog_ctx.fallback_val,
    );
    Ok(insert_after_cursor(
        blk,
        anchor,
        arith::select(gt0, loaded, one64, loc),
        prog_ctx.fallback_val,
    ))
}

/// Inserts a loop filling `dst_slice.0[0..dst_slice.1]` with `fill_byte` right after `anchor`.
///
/// # Arguments
///
/// * `dst_slice` - `(dst_ptr, len_i64)` target byte buffer and dynamic byte count.
/// * `fill_byte` - Fill byte (`0x00..=0xFF`).
/// * `blk` - Enclosing block.
/// * `anchor` - Mutable insertion cursor.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn insert_dynamic_byte_fill_loop<'ctx, 'b, 'e: 'b>(
    dst_slice: (Value<'ctx, '_>, Value<'ctx, 'b>),
    fill_byte: u8,
    blk: &'b Block<'ctx>,
    anchor: &mut OperationRef<'ctx, 'b>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (dst_ptr, len_i64) = dst_slice;
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let idx_ty = Type::index(raw);
    let z64 = insert_i64_after(0, blk, anchor, prog_ctx, state, loc);
    let one64 = insert_i64_after(1, blk, anchor, prog_ctx, state, loc);
    let lb = insert_after_cursor(
        blk,
        anchor,
        arith::index_cast(z64, idx_ty, loc),
        prog_ctx.fallback_val,
    );
    let ub = insert_after_cursor(
        blk,
        anchor,
        arith::index_cast(len_i64, idx_ty, loc),
        prog_ctx.fallback_val,
    );
    let st = insert_after_cursor(
        blk,
        anchor,
        arith::index_cast(one64, idx_ty, loc),
        prog_ctx.fallback_val,
    );
    let fb_val = insert_after_cursor(
        blk,
        anchor,
        arith::constant(
            raw,
            IntegerAttribute::new(i8_ty, i64::from(fill_byte)).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let body_reg = Region::new();
    let body_blk = body_reg.append_block(Block::new(&[(idx_ty, loc)]));
    if let Ok(iv) = body_blk.argument(0) {
        let iv_val: Value<'ctx, '_> = iv.into();
        let off64 = append_val(
            &body_blk,
            arith::index_cast(iv_val, IntegerType::new(raw, 64).into(), loc),
            prog_ctx.fallback_val,
        );
        let p = append_val(
            &body_blk,
            llvm::get_element_ptr_dynamic(raw, dst_ptr, &[off64], i8_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
        let _ = body_blk.append_operation(llvm::store(
            raw,
            fb_val,
            p,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    let _ = body_blk.append_operation(scf::r#yield(&[], loc));
    let _ = insert_after_cursor(
        blk,
        anchor,
        scf::r#for(lb, ub, st, body_reg, loc),
        prog_ctx.fallback_val,
    );
}

/// Rewrites `ANY LENGTH` fast `cobol.init`/`cobol.move`, elementary `POINTER` `INITIALIZE`, and
/// `NUMBER-OF-CALL-PARAMETERS` `DISPLAY` operations inside `block` (and nested `scf` regions).
///
/// # Arguments
///
/// * `block` - Program entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn rewrite_m11_special_ops_in_block<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let state_key = (&raw const state.program_symbols) as usize;
    let (any_map, ptr_set, narg_set) = MODULE_M11_RULES.with(|cell| {
        let map = cell.borrow();
        map.get(&state_key).map_or_else(
            || {
                (
                    std::collections::BTreeMap::new(),
                    std::collections::BTreeSet::new(),
                    std::collections::BTreeSet::new(),
                )
            },
            |r| {
                (
                    r.any_len_ssa_ptrs.clone(),
                    r.pointer_ssa_ptrs.clone(),
                    r.narg_ssa_ptrs.clone(),
                )
            },
        )
    });
    if any_map.is_empty() && ptr_set.is_empty() && narg_set.is_empty() {
        return Ok(());
    }
    let narg_spec_sym_len = if narg_set.is_empty() {
        None
    } else {
        let spec = make_runtime_field_spec(
            HirType::BinaryInt {
                byte_width: 4,
                digits: DigitCount::try_new(9).unwrap_or(DigitCount::ONE),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Signed,
                endian: BinaryEndianness::Native,
                trunc: TruncationPolicy::TruncateToPic,
            },
            prog_ctx.prog.formatting,
        );
        let encoded = coblang_rt_core::desc_codec::encode_field_spec(&spec);
        let len_u32 = u32::try_from(encoded.len().max(1)).unwrap_or(1);
        let sym = format!("__cobol_narg_spec_{}", prog_ctx.prog.id.as_u32());
        let need_emit = MODULE_M11_RULES.with(|cell| {
            cell.borrow_mut()
                .entry(state_key)
                .or_default()
                .emitted_markers
                .insert(sym.clone())
        });
        if need_emit {
            let st_op = CobolStorageOp {
                sym_name: &sym,
                storage_kind: StorageKind::StaticConst,
                byte_size: len_u32,
                alignment: 1,
                init_bytes: &encoded,
            }
            .build(state.ctx, loc)?;
            let _ = state.module.body().append_operation(st_op);
        }
        Some((sym, u32::try_from(encoded.len()).unwrap_or(1)))
    };
    visit_and_rewrite_block_ops(
        block,
        (&any_map, &ptr_set, &narg_set),
        narg_spec_sym_len.as_ref(),
        prog_ctx,
        state,
        loc,
    )
}

/// Walks `cur_blk` (and nested `scf` blocks) applying M11 post-lowering fixups.
///
/// # Arguments
///
/// * `cur_blk` - Current block.
/// * `tables` - `(any_len_ssa_ptrs, pointer_ssa_ptrs, narg_ssa_ptrs)` lookup tables.
/// * `narg_spec_info` - Optional `(spec_sym, spec_len)` for 9-digit `NUMBER-OF-CALL-PARAMETERS`.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn visit_and_rewrite_block_ops<'ctx, 'b, 'e: 'b>(
    cur_blk: &'b Block<'ctx>,
    tables: (
        &std::collections::BTreeMap<usize, usize>,
        &std::collections::BTreeSet<usize>,
        &std::collections::BTreeSet<usize>,
    ),
    narg_spec_info: Option<&(String, u32)>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let mut scan_op = cur_blk.first_operation();
    while let Some(op) = scan_op {
        let next = op.next_in_block();
        for reg_idx in 0..op.region_count() {
            if let Ok(reg) = op.region(reg_idx) {
                let mut blk_opt = reg.first_block();
                while let Some(sub_blk) = blk_opt {
                    visit_and_rewrite_block_ops(
                        &sub_blk,
                        tables,
                        narg_spec_info,
                        prog_ctx,
                        state,
                        loc,
                    )?;
                    blk_opt = sub_blk.next_in_region();
                }
            }
        }
        apply_single_op_m11_fixup(cur_blk, op, tables, narg_spec_info, prog_ctx, state, loc)?;
        scan_op = next;
    }
    let (_, _, narg_set) = tables;
    if narg_spec_info.is_some() {
        while drop_one_unpatched_narg_disp(cur_blk.first_operation_mut(), narg_set) {}
    }
    Ok(())
}

/// Removes at most one unpatched `DispPushField` operation referencing `narg_set`, returning `true` if removed.
///
/// # Arguments
///
/// * `cur` - Current mutable operation cursor.
/// * `narg_set` - Recorded `NUMBER-OF-CALL-PARAMETERS` SSA pointer keys.
fn drop_one_unpatched_narg_disp(
    cur: Option<melior::ir::operation::OperationRefMut<'_, '_>>,
    narg_set: &std::collections::BTreeSet<usize>,
) -> bool {
    let Some(mut op) = cur else {
        return false;
    };
    let should_drop = {
        let name_id = op.name();
        let is_rt = name_id.as_string_ref().as_str() == Ok("cobol.rt_dispatch");
        let is_dp = is_rt
            && op
                .attribute("callee")
                .ok()
                .and_then(|a| StringAttribute::try_from(a).ok())
                .is_some_and(|sa| sa.value() == RtDispatchTarget::DispPushField.symbol_name());
        is_dp
            && !op.has_attribute("m11_narg_fixed")
            && op
                .operand(0)
                .is_ok_and(|p0| narg_set.contains(&(p0.to_raw().ptr as usize)))
    };
    if should_drop {
        op.remove_from_parent();
        true
    } else {
        drop_one_unpatched_narg_disp(op.next_in_block_mut(), narg_set)
    }
}

/// Applies M11 post-lowering fixup right after `op` inside `cur_blk` when matched.
///
/// # Arguments
///
/// * `cur_blk` - Enclosing block.
/// * `op` - Inspected immutable [`OperationRef`].
/// * `tables` - `(any_len_ssa_ptrs, pointer_ssa_ptrs, narg_ssa_ptrs)` lookup tables.
/// * `narg_spec_info` - Optional `(spec_sym, spec_len)`.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_lines,
    reason = "Self-contained dispatch across NARG display, POINTER init, ANY LENGTH init, and ANY LENGTH move."
)]
fn apply_single_op_m11_fixup<'ctx, 'b, 'e: 'b>(
    cur_blk: &'b Block<'ctx>,
    op: OperationRef<'ctx, 'b>,
    tables: (
        &std::collections::BTreeMap<usize, usize>,
        &std::collections::BTreeSet<usize>,
        &std::collections::BTreeSet<usize>,
    ),
    narg_spec_info: Option<&(String, u32)>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (any_map, ptr_set, narg_set) = tables;
    let name_id = op.name();
    let op_name = name_id.as_string_ref().as_str().unwrap_or("");
    let mut cursor = op;
    if op_name == "cobol.rt_dispatch" {
        let callee_s = op
            .attribute("callee")
            .ok()
            .and_then(|a| StringAttribute::try_from(a).ok())
            .map_or("", |sa| sa.value());
        if callee_s == RtDispatchTarget::DispPushField.symbol_name()
            && !op.has_attribute("m11_narg_fixed")
            && let Ok(p0) = op.operand(0)
            && let Ok(p1) = op.operand(1)
            && narg_set.contains(&(p0.to_raw().ptr as usize))
            && let Some((sym, len)) = narg_spec_info
        {
            let fv = CobolFieldViewOp {
                storage_sym: sym,
                byte_offset: 0,
                byte_len: (*len).max(1),
                attr: FieldAttrDesc {
                    kind_tag: 0,
                    digits: 0,
                    scale: 0,
                },
            }
            .build(state.ctx, loc)?;
            let sp_p = insert_after_cursor(cur_blk, &mut cursor, fv, prog_ctx.fallback_val);
            let sp_l =
                insert_i64_after(i64::from(*len), cur_blk, &mut cursor, prog_ctx, state, loc);
            let mut new_disp = CobolRtDispatchOp {
                target: RtDispatchTarget::DispPushField,
                operands: &[p0, p1, sp_p, sp_l],
            }
            .build(state.ctx, loc)?;
            new_disp.set_attribute(
                "m11_narg_fixed",
                IntegerAttribute::new(IntegerType::new(state.ctx.raw(), 1).into(), 1).into(),
            );
            let _ = insert_after_cursor(cur_blk, &mut cursor, new_disp, prog_ctx.fallback_val);
        } else if callee_s == RtDispatchTarget::InitExec.symbol_name()
            && let Ok(p0) = op.operand(0)
            && ptr_set.contains(&(p0.to_raw().ptr as usize))
        {
            let z64 = insert_i64_after(0, cur_blk, &mut cursor, prog_ctx, state, loc);
            let _ = insert_after_cursor(
                cur_blk,
                &mut cursor,
                llvm::store(state.ctx.raw(), z64, p0, loc, llvm::LoadStoreOptions::new()),
                prog_ctx.fallback_val,
            );
        }
    } else if op_name == "cobol.init"
        && let Ok(dst_v) = op.operand(0)
        && let Some(&slot_idx) = any_map.get(&(dst_v.to_raw().ptr as usize))
    {
        let fb = op
            .attribute("fill_byte")
            .ok()
            .and_then(|a| IntegerAttribute::try_from(a).ok())
            .and_then(|ia| u8::try_from(ia.value()).ok())
            .unwrap_or(b' ');
        let dyn_len =
            insert_any_len_runtime_size(slot_idx, cur_blk, &mut cursor, prog_ctx, state, loc)?;
        insert_dynamic_byte_fill_loop(
            (dst_v, dyn_len),
            fb,
            cur_blk,
            &mut cursor,
            prog_ctx,
            state,
            loc,
        );
    } else if op_name == "cobol.move"
        && let Ok(src_v) = op.operand(0)
        && let Ok(dst_v) = op.operand(1)
    {
        let src_slot = any_map.get(&(src_v.to_raw().ptr as usize)).copied();
        let dst_slot = any_map.get(&(dst_v.to_raw().ptr as usize)).copied();
        let enc_s = op
            .attribute("encoding")
            .ok()
            .and_then(|a| StringAttribute::try_from(a).ok())
            .map_or("", |sa| sa.value());
        if enc_s == MoveEncodingKind::RawBytesCopyPad.as_str()
            && (src_slot.is_some() || dst_slot.is_some())
        {
            let static_s = op
                .attribute("src_byte_len")
                .ok()
                .and_then(|a| IntegerAttribute::try_from(a).ok())
                .map_or(1, |ia| ia.value());
            let static_d = op
                .attribute("dst_byte_len")
                .ok()
                .and_then(|a| IntegerAttribute::try_from(a).ok())
                .map_or(1, |ia| ia.value());
            let s_len = if let Some(si) = src_slot {
                insert_any_len_runtime_size(si, cur_blk, &mut cursor, prog_ctx, state, loc)?
            } else {
                insert_i64_after(static_s, cur_blk, &mut cursor, prog_ctx, state, loc)
            };
            let d_len = if let Some(di) = dst_slot {
                insert_any_len_runtime_size(di, cur_blk, &mut cursor, prog_ctx, state, loc)?
            } else {
                insert_i64_after(static_d, cur_blk, &mut cursor, prog_ctx, state, loc)
            };
            insert_dynamic_byte_fill_loop(
                (dst_v, d_len),
                b' ',
                cur_blk,
                &mut cursor,
                prog_ctx,
                state,
                loc,
            );
            let lt = insert_after_cursor(
                cur_blk,
                &mut cursor,
                arith::cmpi(state.ctx.raw(), CmpiPredicate::Ult, s_len, d_len, loc),
                prog_ctx.fallback_val,
            );
            let copy_n = insert_after_cursor(
                cur_blk,
                &mut cursor,
                arith::select(lt, s_len, d_len, loc),
                prog_ctx.fallback_val,
            );
            let raw_cp = CobolRtDispatchOp {
                target: RtDispatchTarget::RawCopy,
                operands: &[dst_v, src_v, copy_n],
            }
            .build(state.ctx, loc)?;
            let _ = insert_after_cursor(cur_blk, &mut cursor, raw_cp, prog_ctx.fallback_val);
        }
    }
    Ok(())
}

/// Lowers `IF param IS OMITTED` by testing whether the `LINKAGE` root's indirect base-pointer slot is `NULL`.
///
/// # Arguments
///
/// * `item` - Tested `LINKAGE` `DataItemId`.
/// * `span` - Condition span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `item` has no indirect base-pointer slot.
pub(crate) fn lower_m11_omitted_condition<'ctx, 'b, 'e: 'b>(
    item: DataItemId,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let loc = state.loc(span)?;
    let Some(Some(item_loc)) = prog_ctx.storage.items.get(item.as_u32() as usize) else {
        return Err(unimpl(
            FeatureTag::FeatureCallSubprog,
            "unresolved IS OMITTED item",
            state.source_map,
            span,
        ));
    };
    let slot_ptr = emit_storage_ptr(
        &item_loc.root_storage_sym,
        0,
        8,
        block,
        prog_ctx,
        state,
        loc,
    )?;
    let ptr_ty = llvm_ptr_type(state.ctx);
    let base_ptr = append_val(
        block,
        llvm::load(
            state.ctx.raw(),
            slot_ptr,
            ptr_ty,
            loc,
            llvm::LoadStoreOptions::new(),
        ),
        prog_ctx.fallback_val,
    );
    let addr = emit_ptr_to_i64(base_ptr, block, prog_ctx, state, loc);
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    Ok(append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, addr, z64, loc),
        prog_ctx.fallback_val,
    ))
}

/// Lowers `HirStmt::Cancel` (`CANCEL target ...`) into `@coblang_rt_cancel_by_slice`.
///
/// # Arguments
///
/// * `targets` - Cancelled module expressions.
/// * `span` - Statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if target operand lowering fails.
pub(crate) fn lower_m11_cancel_stmt<'ctx, 'b, 'e: 'b>(
    targets: &[HirExpr],
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc(span)?;
    for tgt in targets {
        let (ptr, len) = match tgt {
            HirExpr::Const { value, .. } => {
                let bytes = const_to_display_bytes(value, state.interner);
                emit_const_slice(&bytes, block, prog_ctx, state, loc)?
            }
            HirExpr::Place(pl) => {
                let v = lower_place_view(pl, block, prog_ctx, state)?;
                (v.ptr, v.len_i64)
            }
            other => {
                return Err(unimpl(
                    FeatureTag::FeatureCallSubprog,
                    "unsupported CANCEL operand",
                    state.source_map,
                    expr_span(other),
                ));
            }
        };
        if let Ok(res) = state.source_map.resolve_span(span) {
            let mut loc_nul = format!("{}:{}", res.file_path, res.line.get()).into_bytes();
            loc_nul.push(0);
            let (loc_ptr, _) = emit_const_slice(&loc_nul, block, prog_ctx, state, loc)?;
            let sel_loc = emit_i64(-4, block, prog_ctx, state, loc);
            let _ = emit_rt_call(
                RtDispatchTarget::GetCallParam,
                &[sel_loc, loc_ptr],
                block,
                prog_ctx,
                state,
                loc,
            )?;
        }
        let _ = emit_rt_call(
            RtDispatchTarget::CancelBySlice,
            &[ptr, len],
            block,
            prog_ctx,
            state,
            loc,
        )?;
    }
    Ok(())
}

/// Lowers `HirStmt::Call` (`HirCallSpec`) supporting static/dynamic/pointer callees, `BY REFERENCE`,
/// `BY CONTENT`, `BY VALUE`, `OMITTED`, `RETURNING`, and `ON EXCEPTION` / `NOT ON EXCEPTION`.
///
/// # Arguments
///
/// * `spec` - Resolved [`HirCallSpec`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if argument or handler lowering fails.
pub(crate) fn lower_m11_call_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirCallSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc(spec.span)?;
    let caller_orig = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("MAIN");
    let caller_tag = if prog_ctx.has_ec_tracking
        && let Ok(res) = state.source_map.resolve_span(spec.span)
    {
        format!(
            "{caller_orig}\t{}:{}\t{}",
            res.file_path,
            res.line.get(),
            prog_ctx.active_proc_label.as_deref().unwrap_or("")
        )
    } else {
        caller_orig.to_owned()
    };
    let mut caller_nul = Vec::with_capacity(caller_tag.len() + 1);
    caller_nul.extend_from_slice(caller_tag.as_bytes());
    caller_nul.push(0);
    let (caller_cstr, _) = emit_const_slice(&caller_nul, block, prog_ctx, state, loc)?;

    let (argc_v, meta_ptr) = pack_call_arguments(&spec.args, block, prog_ctx, state, loc)?;
    let preserve_rc = i32::from(!matches!(
        spec.returning,
        HirCallReturning::ImplicitReturnCode
    ));
    let has_on_exc = i32::from(!spec.on_exception.is_empty());

    // Static in-module COBOL subprogram fast path (enforces nested `COMMON` visibility & guards).
    let ext_only_flag =
        match resolve_in_module_callee(&spec.callee, has_on_exc != 0, prog_ctx, state) {
            InModuleCallResolution::StaticVisible(canon_sym, target_orig) => {
                return lower_static_in_module_call(
                    spec,
                    (&canon_sym, &target_orig),
                    (caller_cstr, argc_v, meta_ptr, preserve_rc),
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
            }
            InModuleCallResolution::HiddenContained => 4_i32,
            InModuleCallResolution::DynamicDispatch => 0_i32,
        };

    let (target_ptr, mode_i64) =
        lower_dynamic_call_target(&spec.callee, block, prog_ctx, state, loc)?;
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let one_64 = emit_i64(1, block, prog_ctx, state, loc);
    let rc_slot = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            one_64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i32_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let z32 = emit_i32(0, block, prog_ctx, state, loc);
    let _ = block.append_operation(llvm::store(
        raw,
        z32,
        rc_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let flags_v = emit_i32(
        has_on_exc | (preserve_rc << 1) | ext_only_flag,
        block,
        prog_ctx,
        state,
        loc,
    );
    let status = emit_rt_call(
        RtDispatchTarget::CallInvoke,
        &[
            caller_cstr,
            target_ptr,
            mode_i64,
            flags_v,
            argc_v,
            meta_ptr,
            rc_slot,
        ],
        block,
        prog_ctx,
        state,
        loc,
    )?;
    let callee_rc = append_val(
        block,
        llvm::load(raw, rc_slot, i32_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    emit_post_call_branches(spec, status, callee_rc, block, prog_ctx, state, loc)
}

/// Lowers an in-module static COBOL subprogram `CALL` wrapped with `PushCallFrame` / `PopCallFrame`.
///
/// # Arguments
///
/// * `spec` - [`HirCallSpec`].
/// * `target_pair` - `(canonical_symbol, original_program_name)` of callee.
/// * `frame_ops` - `(caller_cstr, argc_v, meta_ptr, preserve_rc)` operands.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn lower_static_in_module_call<'ctx, 'b, 'e: 'b>(
    spec: &HirCallSpec,
    target_pair: (&str, &str),
    frame_ops: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>, i32),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (canon_sym, target_orig) = target_pair;
    let (caller_cstr, argc_v, meta_ptr, preserve_rc) = frame_ops;
    let saved_mod_rc = if matches!(spec.returning, HirCallReturning::ImplicitReturnCode) {
        None
    } else {
        let get_op = CobolGetReturnCodeOp.build(state.ctx, loc)?;
        Some(append_val(block, get_op, prog_ctx.fallback_val))
    };
    let mut target_nul = Vec::with_capacity(target_orig.len() + 1);
    target_nul.extend_from_slice(target_orig.as_bytes());
    target_nul.push(0);
    let (target_cstr, _) = emit_const_slice(&target_nul, block, prog_ctx, state, loc)?;
    let saved_rc = emit_rt_call(
        RtDispatchTarget::PushCallFrame,
        &[caller_cstr, target_cstr, argc_v, meta_ptr],
        block,
        prog_ctx,
        state,
        loc,
    )?;
    let call_op = CobolCallOp {
        dispatch: CallDispatchKind::StaticSymbol,
        callee: canon_sym,
        args: &[],
        exception_branches: ExceptionBranches::None,
    }
    .build(state.ctx, loc)?;
    let _ = block.append_operation(call_op);
    let pres_v = emit_i32(preserve_rc, block, prog_ctx, state, loc);
    let _ = emit_rt_call(
        RtDispatchTarget::PopCallFrame,
        &[saved_rc, pres_v],
        block,
        prog_ctx,
        state,
        loc,
    )?;
    let get_after = CobolGetReturnCodeOp.build(state.ctx, loc)?;
    let callee_rc = append_val(block, get_after, prog_ctx.fallback_val);
    if let Some(prev_rc) = saved_mod_rc {
        let restore_op = CobolSetReturnCodeOp { code: prev_rc }.build(state.ctx, loc)?;
        let _ = block.append_operation(restore_op);
    }
    store_call_returning(&spec.returning, callee_rc, block, prog_ctx, state, loc)?;
    for st in &spec.not_on_exception {
        lower_stmt(st, block, prog_ctx, state)?;
    }
    Ok(())
}

/// Checks whether `anc` is a strict ancestor of `desc` in `contained`.
///
/// # Arguments
///
/// * `contained` - `child_canon -> (parent_canon, is_common)` map.
/// * `anc` - Candidate ancestor symbol.
/// * `desc` - Candidate descendant symbol.
#[must_use]
fn is_contained_ancestor(
    contained: &std::collections::BTreeMap<String, (String, bool)>,
    anc: &str,
    desc: &str,
) -> bool {
    let mut cur = desc;
    while let Some((parent, _)) = contained.get(cur) {
        if parent == anc {
            return true;
        }
        cur = parent.as_str();
    }
    false
}

/// Compile-time resolution outcome for a literal `CALL` target inside the active compilation unit.
enum InModuleCallResolution {
    /// Target is a visible, unguarded in-module COBOL program `(canon_sym, target_orig)`.
    StaticVisible(String, String),
    /// Target exists only as a hidden contained program in this compilation unit (`0033` / `0034`).
    HiddenContained,
    /// Route through standard dynamic `CallInvoke`.
    DynamicDispatch,
}

/// Checks whether `target_canon` is callable from `caller_sym` under ISO COBOL containment rules.
///
/// # Arguments
///
/// * `rules` - Unit containment rules.
/// * `state` - Module lowering state.
/// * `caller_sym` - Caller canonical symbol.
/// * `target_canon` - Candidate callee canonical symbol.
#[must_use]
fn is_in_module_target_callable(
    rules: &ModuleM11UnitRules,
    state: &ModuleLowerState<'_, '_>,
    caller_sym: &str,
    target_canon: &str,
) -> bool {
    let Some((parent_sym, is_comm)) = rules.contained.get(target_canon) else {
        return true;
    };
    if caller_sym == parent_sym.as_str() {
        let is_alt_entry = state
            .alt_entry_symbols
            .values()
            .any(|(alt_c, _)| alt_c == target_canon);
        return !is_alt_entry;
    }
    *is_comm
        && caller_sym != target_canon
        && is_contained_ancestor(&rules.contained, parent_sym, caller_sym)
        && !is_contained_ancestor(&rules.contained, target_canon, caller_sym)
}

/// Resolves whether `callee` is a string literal naming a visible or hidden in-module subprogram.
///
/// # Arguments
///
/// * `callee` - Callee [`HirExpr`].
/// * `has_on_exc` - Whether `CALL` specifies `ON EXCEPTION`.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
fn resolve_in_module_callee(
    callee: &HirExpr,
    has_on_exc: bool,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    state: &ModuleLowerState<'_, '_>,
) -> InModuleCallResolution {
    let HirExpr::Const {
        value: HirConstValue::Bytes(raw_b),
        ..
    } = callee
    else {
        return InModuleCallResolution::DynamicDispatch;
    };
    let orig = String::from_utf8_lossy(raw_b).trim().to_owned();
    if orig.is_empty() {
        return InModuleCallResolution::DynamicDispatch;
    }
    let upper = orig.to_ascii_uppercase();
    let key = (&raw const state.program_symbols) as usize;
    let caller_sym = prog_ctx.canon_sym.as_str();

    let mod_ptr_id = state.module.as_operation().to_raw().ptr as usize;
    MODULE_M11_RULES.with(|cell| {
        let map = cell.borrow();
        let Some(rules) = map.get(&key).filter(|r| r.module_raw_ptr == mod_ptr_id) else {
            if let Some(canon) = prog_ctx
                .local_children
                .get(&upper)
                .or_else(|| state.in_module_programs.get(&upper))
                && !has_on_exc
            {
                return InModuleCallResolution::StaticVisible(canon.clone(), orig);
            }
            return InModuleCallResolution::DynamicDispatch;
        };

        let mut matched_hidden = false;
        for exact_case in [true, false] {
            for (_, cand_name, cand_canon, cand_rec) in &rules.scoped_names {
                let name_matches = if exact_case {
                    cand_name == &orig
                } else {
                    cand_name.eq_ignore_ascii_case(&orig)
                };
                if !name_matches {
                    continue;
                }
                if cand_canon == caller_sym && !*cand_rec {
                    continue;
                }
                if is_in_module_target_callable(rules, state, caller_sym, cand_canon) {
                    if rules.guarded_targets.contains(cand_canon)
                        || (!rules.contained.contains_key(cand_canon) && has_on_exc)
                    {
                        return InModuleCallResolution::DynamicDispatch;
                    }
                    return InModuleCallResolution::StaticVisible(cand_canon.clone(), orig);
                }
                matched_hidden = true;
            }
        }

        if let Some(canon) = prog_ctx
            .local_children
            .get(&upper)
            .or_else(|| state.in_module_programs.get(&upper))
        {
            if is_in_module_target_callable(rules, state, caller_sym, canon) {
                if !rules.guarded_targets.contains(canon)
                    && (rules.contained.contains_key(canon) || !has_on_exc)
                {
                    return InModuleCallResolution::StaticVisible(canon.clone(), orig);
                }
                return InModuleCallResolution::DynamicDispatch;
            }
            matched_hidden = true;
        }

        if matched_hidden {
            InModuleCallResolution::HiddenContained
        } else {
            InModuleCallResolution::DynamicDispatch
        }
    })
}

/// Lowers a dynamic literal, alphanumeric identifier, or `PROGRAM-POINTER` callee into `(target_ptr, mode_i64)`.
///
/// # Arguments
///
/// * `callee` - Callee [`HirExpr`].
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn lower_dynamic_call_target<'ctx, 'b, 'e: 'b>(
    callee: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    match callee {
        HirExpr::Const { value, .. } => {
            let bytes = const_to_display_bytes(value, state.interner);
            emit_const_slice(&bytes, block, prog_ctx, state, loc)
        }
        HirExpr::Place(pl) => {
            let v = lower_place_view(pl, block, prog_ctx, state)?;
            if matches!(v.spec.desc.ty, HirType::ProgramPointer | HirType::Pointer) {
                let raw = state.ctx.raw();
                let ptr_ty = llvm_ptr_type(state.ctx);
                let code_ptr = append_val(
                    block,
                    llvm::load(raw, v.ptr, ptr_ty, loc, llvm::LoadStoreOptions::new()),
                    prog_ctx.fallback_val,
                );
                let neg1 = emit_i64(-1, block, prog_ctx, state, loc);
                Ok((code_ptr, neg1))
            } else {
                Ok((v.ptr, v.len_i64))
            }
        }
        other => Err(unimpl(
            FeatureTag::FeatureCallSubprog,
            "unsupported CALL target expression",
            state.source_map,
            expr_span(other),
        )),
    }
}

/// Packs `args` into a stack `[2 * argc x i64]` array `[ptr_0, meta_0, ...]`, returning `(argc_i64, array_ptr)`.
///
/// # Arguments
///
/// * `args` - Ordered [`HirCallArg`] slice.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn pack_call_arguments<'ctx, 'b, 'e: 'b>(
    args: &[HirCallArg],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    if args.is_empty() {
        let z = emit_i64(0, block, prog_ctx, state, loc);
        let null_p = append_val(block, llvm::zero(ptr_ty, loc), prog_ctx.fallback_val);
        return Ok((z, null_p));
    }
    let argc_i64 = i64::try_from(args.len()).unwrap_or(0);
    let slots_v = emit_i64(argc_i64.saturating_mul(2), block, prog_ctx, state, loc);
    let arr_ptr = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            slots_v,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );
    for (idx, arg) in args.iter().enumerate() {
        let (pw, mw) = lower_single_call_arg(arg, block, prog_ctx, state, loc)?;
        let base_slot = i64::try_from(idx.saturating_mul(2)).unwrap_or(0);
        let idx0 = emit_i64(base_slot, block, prog_ctx, state, loc);
        let idx1 = emit_i64(base_slot + 1, block, prog_ctx, state, loc);
        let p0 = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, arr_ptr, &[idx0], i64_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
        let p1 = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, arr_ptr, &[idx1], i64_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
        let _ =
            block.append_operation(llvm::store(raw, pw, p0, loc, llvm::LoadStoreOptions::new()));
        let _ =
            block.append_operation(llvm::store(raw, mw, p1, loc, llvm::LoadStoreOptions::new()));
    }
    let argc_v = emit_i64(argc_i64, block, prog_ctx, state, loc);
    Ok((argc_v, arr_ptr))
}

/// Unpacked field-attribute properties `(ftype, digits, scale, signed, sep, lead, just, be, real_bin)`.
type RawExplicitAttrTuple = (u8, u8, i16, bool, bool, bool, bool, bool, bool);

/// Extracts [`RawExplicitAttrTuple`] from `ty` for [`pack_explicit_attr_hi_bits`].
///
/// # Arguments
///
/// * `ty` - Parameter [`HirType`].
#[must_use]
fn classify_explicit_attr_fields(ty: &HirType) -> RawExplicitAttrTuple {
    use coblang_hir::{JustifiedSpec, NumericSignSpec};

    match ty {
        HirType::Alphanumeric { justified, .. } | HirType::Alphabetic { justified, .. } => (
            0x21,
            0,
            0,
            false,
            false,
            false,
            *justified == JustifiedSpec::Right,
            false,
            false,
        ),
        HirType::National { justified, .. } => (
            0x40,
            0,
            0,
            false,
            false,
            false,
            *justified == JustifiedSpec::Right,
            false,
            false,
        ),
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            ..
        } => (
            0x10,
            digits.get().min(63),
            scale.get(),
            *sign != NumericSignSpec::Unsigned,
            matches!(
                sign,
                NumericSignSpec::SeparateLeading | NumericSignSpec::SeparateTrailing
            ),
            matches!(
                sign,
                NumericSignSpec::EmbeddedLeading | NumericSignSpec::SeparateLeading
            ),
            false,
            false,
            false,
        ),
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            ..
        } => (
            0x12,
            digits.get().min(63),
            scale.get(),
            *sign == Signedness::Signed,
            false,
            false,
            false,
            false,
            false,
        ),
        HirType::BinaryInt {
            digits,
            scale,
            sign,
            endian,
            trunc,
            ..
        } => (
            0x11,
            digits.get().min(63),
            scale.get(),
            *sign == Signedness::Signed,
            false,
            false,
            false,
            *endian == BinaryEndianness::BigEndian,
            *trunc == TruncationPolicy::FullBinaryRange,
        ),
        HirType::NumericEdited {
            digits,
            scale,
            sign_capability,
            ..
        } => (
            0x24,
            digits.get().min(63),
            scale.get(),
            *sign_capability == Signedness::Signed,
            false,
            false,
            false,
            false,
            false,
        ),
        HirType::FloatBinary { width } => {
            let code = match width {
                coblang_hir::FloatBinaryWidth::Bits32 => 0x13,
                coblang_hir::FloatBinaryWidth::Bits64 => 0x14,
                coblang_hir::FloatBinaryWidth::Bits128 => 0x15,
            };
            (code, 0, 0, true, false, false, false, false, false)
        }
        _ => (0x21, 0, 0, false, false, false, false, false, false),
    }
}

/// Packs upper 32 attribute bits (`META_EXPLICIT_ATTR_BIT`) for [`HirType`] and `const_kind`.
///
/// # Arguments
///
/// * `ty` - Parameter [`HirType`].
/// * `is_group_item` - Whether the source place is a group item (`!children.is_empty()`).
/// * `const_kind` - `0` = `BY REFERENCE`, `1` = `LITERAL`, `2` = `BY VALUE`, `3` = `BY CONTENT`.
/// * `by_val_copy_ptr` - Whether `BY VALUE` passes a temporary copy buffer pointer in `pw`.
#[must_use]
fn pack_explicit_attr_hi_bits(
    ty: &HirType,
    is_group_item: bool,
    const_kind: u8,
    by_val_copy_ptr: bool,
) -> u64 {
    let (mut ftype, digits, scale, signed, sep_sign, lead_sign, just, be, real_bin) =
        classify_explicit_attr_fields(ty);
    if is_group_item {
        ftype = 0x01;
    }
    let biased_scale: u64 = if scale == 0 {
        0
    } else {
        u64::try_from((scale + 64).clamp(1, 127)).unwrap_or(0)
    };
    let mut hi: u64 = 1_u64 << 63;
    hi |= u64::from(ftype) << 32;
    hi |= u64::from(digits & 0x3F) << 40;
    hi |= (biased_scale & 0x7F) << 46;
    hi |= u64::from(const_kind & 0x07) << 53;
    for (flag, bit) in [
        (be, 56_u32),
        (by_val_copy_ptr, 57),
        (signed, 58),
        (sep_sign, 59),
        (lead_sign, 60),
        (just, 61),
        (real_bin, 62),
    ] {
        if flag {
            hi |= 1_u64 << bit;
        }
    }
    hi
}

/// Combines dynamic `len_i64` (`low 32 bits`) with `hi_bits` (`upper 32 bits`) into an `i64` metadata word.
///
/// # Arguments
///
/// * `len_i64` - Dynamic or static parameter byte length (`i64`).
/// * `hi_bits` - Packed upper 32 attribute bits (`META_EXPLICIT_ATTR_BIT`).
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn combine_meta_len_and_hi<'ctx, 'b, 'e: 'b>(
    len_i64: Value<'ctx, 'b>,
    hi_bits: u64,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let mask_lo = emit_i64(0xFFFF_FFFF, block, prog_ctx, state, loc);
    let masked_len = append_val(
        block,
        arith::andi(len_i64, mask_lo, loc),
        prog_ctx.fallback_val,
    );
    let hi_val = emit_i64(hi_bits.cast_signed(), block, prog_ctx, state, loc);
    append_val(
        block,
        arith::ori(masked_len, hi_val, loc),
        prog_ctx.fallback_val,
    )
}

/// Returns `true` when `pl` references a group data item (`!children.is_empty()`).
///
/// # Arguments
///
/// * `pl` - Candidate [`HirPlace`].
/// * `prog_ctx` - Program lowering context.
#[must_use]
fn is_group_place(pl: &HirPlace, prog_ctx: &ProgramLowerCtx<'_, '_, '_>) -> bool {
    prog_ctx
        .prog
        .data_items
        .get(pl.item.as_u32() as usize)
        .is_some_and(|it| !it.children.is_empty())
}

/// Determines whether `prog_ctx` uses big-endian `USAGE BINARY` (`COMP` / `COMP-4`) storage.
///
/// # Arguments
///
/// * `prog_ctx` - Program lowering context.
#[must_use]
fn prog_uses_big_endian_binary(prog_ctx: &ProgramLowerCtx<'_, '_, '_>) -> bool {
    for it in &prog_ctx.prog.data_items {
        if it.section != HirStorageSection::SpecialRegister
            && let HirType::BinaryInt { endian, trunc, .. } = it.ty
            && trunc != TruncationPolicy::FullBinaryRange
        {
            return endian == BinaryEndianness::BigEndian;
        }
    }
    true
}

/// Parses the unscaled integer mantissa and digit count of an interned `HirConstValue::Decimal`.
///
/// # Arguments
///
/// * `text_sym` - Interned decimal literal text [`coblang_common::SymbolId`].
/// * `state` - Module lowering state.
#[must_use]
fn parse_decimal_const_mantissa(
    text_sym: coblang_common::SymbolId,
    state: &ModuleLowerState<'_, '_>,
) -> (i128, u8, bool) {
    let raw = state
        .interner
        .resolve_original(text_sym)
        .unwrap_or("0")
        .trim();
    let is_neg = raw.starts_with('-');
    let mut digits_only = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_digit() {
            digits_only.push(ch);
        }
    }
    let trimmed_digits = digits_only.trim_start_matches('0');
    let mag_digits = if trimmed_digits.is_empty() {
        1_u8
    } else {
        u8::try_from(trimmed_digits.len().clamp(1, 38)).unwrap_or(9)
    };
    let abs_val = digits_only.parse::<i128>().unwrap_or(0);
    let signed_val = if is_neg { -abs_val } else { abs_val };
    (signed_val, mag_digits, is_neg)
}

/// Materializes a 56-byte `CobX91FileBridge` descriptor on stack for an `FD` sentinel payload (`X"91"`).
///
/// # Arguments
///
/// * `fid_idx` - File-connector index in `prog_ctx.prog.files`.
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn lower_fd_x91_bridge_arg<'ctx, 'b, 'e: 'b>(
    fid_idx: usize,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let Some(fc) = prog_ctx.prog.files.get(fid_idx) else {
        let z = emit_i64(0, block, prog_ctx, state, loc);
        return Ok((z, z));
    };
    let h = crate::lower_m14::emit_connector_handles(fc, span, block, prog_ctx, state, loc)?;
    let (dyn_ptr, dyn_len) =
        crate::lower_m14::emit_dynamic_assign_slice(fc, span, block, prog_ctx, state, loc)?;
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let seven64 = emit_i64(7, block, prog_ctx, state, loc);
    let bridge_ptr = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            seven64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let magic = emit_i64(
        0x5839_3146_4252_4447_u64.cast_signed(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let is_ls = emit_i64(
        i64::from(fc.organization == coblang_hir::HirFileOrganization::LineSequential),
        block,
        prog_ctx,
        state,
        loc,
    );
    let words = [
        magic,
        is_ls,
        emit_ptr_to_i64(h.spec_ptr, block, prog_ctx, state, loc),
        h.spec_len,
        emit_ptr_to_i64(dyn_ptr, block, prog_ctx, state, loc),
        dyn_len,
        emit_ptr_to_i64(h.status_ptr, block, prog_ctx, state, loc),
    ];
    for (idx, w) in words.into_iter().enumerate() {
        let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
        let slot = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, bridge_ptr, &[idx_v], i64_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
        let _ = block.append_operation(llvm::store(
            raw,
            w,
            slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    let bridge_bytes = emit_i64(56, block, prog_ctx, state, loc);
    let alpha_ty = HirType::Alphanumeric {
        byte_len: 56,
        justified: coblang_hir::JustifiedSpec::Left,
    };
    let hi = pack_explicit_attr_hi_bits(&alpha_ty, true, 0, false);
    let mw = combine_meta_len_and_hi(bridge_bytes, hi, block, prog_ctx, state, loc);
    Ok((emit_ptr_to_i64(bridge_ptr, block, prog_ctx, state, loc), mw))
}

/// Lowers a single [`HirCallArg`] into `(ptr_word_i64, meta_word_i64)`.
///
/// # Arguments
///
/// * `arg` - Single [`HirCallArg`].
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn lower_single_call_arg<'ctx, 'b, 'e: 'b>(
    arg: &HirCallArg,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    match arg {
        HirCallArg::Omitted => {
            let z = emit_i64(0, block, prog_ctx, state, loc);
            Ok((z, z))
        }
        HirCallArg::ByReference(pl) => {
            let v = lower_place_view_allow_null(pl, block, prog_ctx, state)?;
            let pw = emit_ptr_to_i64(v.ptr, block, prog_ctx, state, loc);
            let hi =
                pack_explicit_attr_hi_bits(&v.spec.desc.ty, is_group_place(pl, prog_ctx), 0, false);
            let mw = combine_meta_len_and_hi(v.len_i64, hi, block, prog_ctx, state, loc);
            Ok((pw, mw))
        }
        HirCallArg::ByContent(expr) => lower_by_content_call_arg(expr, block, prog_ctx, state, loc),
        HirCallArg::ByValue(expr) => lower_by_value_call_arg(expr, block, prog_ctx, state, loc),
    }
}

/// Lowers a `BY CONTENT` call argument expression into `(temp_buf_ptr_word, byte_len)`.
///
/// # Arguments
///
/// * `expr` - `BY CONTENT` [`HirExpr`].
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_lines,
    reason = "Complete BY CONTENT marshalling across places, FD bridges, intrinsics, M12 calls, literals, and arithmetic."
)]
fn lower_by_content_call_arg<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    match expr {
        HirExpr::Place(pl) => {
            let v = lower_place_view(pl, block, prog_ctx, state)?;
            let one64 = emit_i64(1, block, prog_ctx, state, loc);
            let alloc_len = append_val(
                block,
                arith::addi(v.len_i64, one64, loc),
                prog_ctx.fallback_val,
            );
            let tmp = append_val(
                block,
                llvm::alloca(
                    raw,
                    alloc_len,
                    ptr_ty,
                    loc,
                    llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
                ),
                prog_ctx.fallback_val,
            );
            emit_memcpy_with_trailing_nul(tmp, v.ptr, v.len_i64, block, prog_ctx, state, loc)?;
            let hi =
                pack_explicit_attr_hi_bits(&v.spec.desc.ty, is_group_place(pl, prog_ctx), 3, false);
            let mw = combine_meta_len_and_hi(v.len_i64, hi, block, prog_ctx, state, loc);
            Ok((emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw))
        }
        HirExpr::Const {
            value: HirConstValue::Bytes(raw_b),
            span,
        } => {
            if let Some(tail) = raw_b.strip_prefix(b"__COBLANG_FD_ARG__\0")
                && let Ok(le4) = <[u8; 4]>::try_from(tail)
            {
                let fid_idx = u32::from_le_bytes(le4) as usize;
                return lower_fd_x91_bridge_arg(fid_idx, *span, block, prog_ctx, state, loc);
            }
            let mut nul_b = Vec::with_capacity(raw_b.len() + 1);
            nul_b.extend_from_slice(raw_b);
            nul_b.push(0);
            let (c_ptr, c_len) = emit_const_slice(&nul_b, block, prog_ctx, state, loc)?;
            let tmp = append_val(
                prog_ctx.entry_block,
                llvm::alloca(
                    raw,
                    c_len,
                    ptr_ty,
                    loc,
                    llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
                ),
                prog_ctx.fallback_val,
            );
            emit_raw_memcpy(tmp, c_ptr, c_len, block, prog_ctx, state, loc)?;
            let logical_len = emit_i64(
                i64::try_from(raw_b.len()).unwrap_or(0),
                block,
                prog_ctx,
                state,
                loc,
            );
            let alpha_ty = HirType::Alphanumeric {
                byte_len: u32::try_from(raw_b.len().max(1)).unwrap_or(1),
                justified: coblang_hir::JustifiedSpec::Left,
            };
            let hi = pack_explicit_attr_hi_bits(&alpha_ty, false, 1, false);
            let mw = combine_meta_len_and_hi(logical_len, hi, block, prog_ctx, state, loc);
            Ok((emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw))
        }
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Null),
            ..
        } => {
            let z = emit_i64(0, block, prog_ctx, state, loc);
            Ok((z, z))
        }
        HirExpr::CallFunction {
            name,
            args,
            span: fn_sp,
        } if state
            .interner
            .resolve_canonical(*name)
            .is_ok_and(|fn_name| {
                matches!(
                    fn_name,
                    "TRIM"
                        | "UPPER-CASE"
                        | "LOWER-CASE"
                        | "REVERSE"
                        | "CHAR"
                        | "CONCAT"
                        | "CONCATENATE"
                        | "SUBSTITUTE"
                        | "SUBSTITUTE-CASE"
                        | "WHEN-COMPILED"
                        | "CURRENT-DATE"
                        | "MODULE-NAME"
                        | "MODULE-ID"
                        | "MODULE-CALLER-ID"
                        | "MODULE-SOURCE"
                        | "MODULE-PATH"
                        | "MODULE-FORMATTED-DATE"
                        | "EXCEPTION-FILE"
                        | "EXCEPTION-LOCATION"
                        | "EXCEPTION-STATEMENT"
                        | "EXCEPTION-STATUS"
                        | "LOCALE-DATE"
                        | "LOCALE-TIME"
                )
            }) =>
        {
            let (_, ptr, len_i64, _, _) =
                lower_intrinsic_as_move_source(*name, args, *fn_sp, block, prog_ctx, state, loc)?;
            let one64 = emit_i64(1, block, prog_ctx, state, loc);
            let alloc_len = append_val(
                block,
                arith::addi(len_i64, one64, loc),
                prog_ctx.fallback_val,
            );
            let tmp = append_val(
                block,
                llvm::alloca(
                    raw,
                    alloc_len,
                    ptr_ty,
                    loc,
                    llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
                ),
                prog_ctx.fallback_val,
            );
            emit_memcpy_with_trailing_nul(tmp, ptr, len_i64, block, prog_ctx, state, loc)?;
            let alpha_ty = HirType::Alphanumeric {
                byte_len: 1,
                justified: coblang_hir::JustifiedSpec::Left,
            };
            let hi = pack_explicit_attr_hi_bits(&alpha_ty, false, 3, false);
            let mw = combine_meta_len_and_hi(len_i64, hi, block, prog_ctx, state, loc);
            Ok((emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw))
        }
        HirExpr::M12Call(c)
            if !matches!(
                c.return_ty.category(),
                DataCategory::Numeric | DataCategory::Index
            ) =>
        {
            let (_, ptr, len_i64, _, _) =
                crate::lower_m12::lower_m12_call_move_source(c, block, prog_ctx, state, loc)?;
            let one64 = emit_i64(1, block, prog_ctx, state, loc);
            let alloc_len = append_val(
                block,
                arith::addi(len_i64, one64, loc),
                prog_ctx.fallback_val,
            );
            let tmp = append_val(
                block,
                llvm::alloca(
                    raw,
                    alloc_len,
                    ptr_ty,
                    loc,
                    llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
                ),
                prog_ctx.fallback_val,
            );
            emit_memcpy_with_trailing_nul(tmp, ptr, len_i64, block, prog_ctx, state, loc)?;
            let hi = pack_explicit_attr_hi_bits(&c.return_ty, false, 0, false);
            let mw = combine_meta_len_and_hi(len_i64, hi, block, prog_ctx, state, loc);
            Ok((emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw))
        }
        HirExpr::AddressOf(place) => {
            let v = lower_place_view_allow_null(place, block, prog_ctx, state)?;
            let one64 = emit_i64(1, block, prog_ctx, state, loc);
            let eight64 = emit_i64(8, block, prog_ctx, state, loc);
            let tmp = append_val(
                prog_ctx.entry_block,
                llvm::alloca(
                    raw,
                    one64,
                    ptr_ty,
                    loc,
                    llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(ptr_ty))),
                ),
                prog_ctx.fallback_val,
            );
            let _ = block.append_operation(llvm::store(
                raw,
                v.ptr,
                tmp,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
            let hi = pack_explicit_attr_hi_bits(&HirType::Pointer, false, 1, false);
            let mw = combine_meta_len_and_hi(eight64, hi, block, prog_ctx, state, loc);
            Ok((emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw))
        }
        other => {
            let use_be = prog_uses_big_endian_binary(prog_ctx);
            let (val32, is_unsigned_len) = if let HirExpr::Const {
                value: HirConstValue::Decimal { text, .. },
                ..
            } = other
            {
                let (mant, _, _) = parse_decimal_const_mantissa(*text, state);
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "Intentional 32-bit modular binary literal representation (`0006` / `0043`)."
                )]
                let raw32 = mant as i32;
                let encoded = if use_be {
                    i32::from_ne_bytes(raw32.to_be_bytes())
                } else {
                    raw32
                };
                (emit_i32(encoded, block, prog_ctx, state, loc), false)
            } else {
                let val64 = eval_expr_as_i64(other, block, prog_ctx, state)?;
                let v32 = append_val(
                    block,
                    arith::trunci(val64, i32_ty, loc),
                    prog_ctx.fallback_val,
                );
                let encoded = if use_be {
                    append_val(
                        block,
                        llvm::intr_bswap(v32, i32_ty, loc),
                        prog_ctx.fallback_val,
                    )
                } else {
                    v32
                };
                let is_dyn_len = matches!(other, HirExpr::LengthOf(_));
                (encoded, is_dyn_len)
            };
            let four64 = emit_i64(4, block, prog_ctx, state, loc);
            let tmp = append_val(
                prog_ctx.entry_block,
                llvm::alloca(
                    raw,
                    four64,
                    ptr_ty,
                    loc,
                    llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
                ),
                prog_ctx.fallback_val,
            );
            let _ = block.append_operation(llvm::store(
                raw,
                val32,
                tmp,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
            let lit_ty = HirType::BinaryInt {
                byte_width: 4,
                digits: DigitCount::try_new(9).unwrap_or(DigitCount::ONE),
                scale: ScaleFactor::ZERO,
                sign: if is_unsigned_len {
                    Signedness::Unsigned
                } else {
                    Signedness::Signed
                },
                endian: if use_be {
                    BinaryEndianness::BigEndian
                } else {
                    BinaryEndianness::Native
                },
                trunc: TruncationPolicy::TruncateToPic,
            };
            let hi = pack_explicit_attr_hi_bits(&lit_ty, false, 1, false);
            let mw = combine_meta_len_and_hi(four64, hi, block, prog_ctx, state, loc);
            Ok((emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw))
        }
    }
}

/// Lowers a `BY VALUE` [`HirPlace`] call argument into `(word_i64, meta_word_i64)`.
///
/// # Arguments
///
/// * `expr` - Enclosing `HirExpr::Place`.
/// * `pl` - Referenced [`HirPlace`].
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn lower_by_value_place_arg<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    pl: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let v = lower_place_view(pl, block, prog_ctx, state)?;
    if matches!(v.spec.desc.ty, HirType::Pointer | HirType::ProgramPointer) {
        let p_val = append_val(
            block,
            llvm::load(raw, v.ptr, ptr_ty, loc, llvm::LoadStoreOptions::new()),
            prog_ctx.fallback_val,
        );
        let eight = emit_i64(8, block, prog_ctx, state, loc);
        let hi = pack_explicit_attr_hi_bits(&v.spec.desc.ty, false, 2, false);
        let mw = combine_meta_len_and_hi(eight, hi, block, prog_ctx, state, loc);
        return Ok((emit_ptr_to_i64(p_val, block, prog_ctx, state, loc), mw));
    }
    if let HirType::BinaryInt {
        digits,
        scale,
        sign,
        endian,
        trunc,
        byte_width,
    } = v.spec.desc.ty
    {
        let n64 = eval_expr_as_i64(expr, block, prog_ctx, state)?;
        let val_ty = HirType::BinaryInt {
            byte_width,
            digits,
            scale,
            sign,
            endian,
            trunc,
        };
        let hi = pack_explicit_attr_hi_bits(&val_ty, false, 2, false);
        let mw = combine_meta_len_and_hi(v.len_i64, hi, block, prog_ctx, state, loc);
        return Ok((n64, mw));
    }
    let tmp = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            v.len_i64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
        ),
        prog_ctx.fallback_val,
    );
    emit_raw_memcpy(tmp, v.ptr, v.len_i64, block, prog_ctx, state, loc)?;
    let hi = pack_explicit_attr_hi_bits(&v.spec.desc.ty, is_group_place(pl, prog_ctx), 2, true);
    let mw = combine_meta_len_and_hi(v.len_i64, hi, block, prog_ctx, state, loc);
    Ok((emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw))
}

/// Lowers a `BY VALUE` call argument expression into `(word_i64, byte_width_i64)`.
///
/// # Arguments
///
/// * `expr` - `BY VALUE` [`HirExpr`].
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn lower_by_value_call_arg<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    match expr {
        HirExpr::AddressOf(place) => {
            let v = lower_place_view_allow_null(place, block, prog_ctx, state)?;
            let eight = emit_i64(8, block, prog_ctx, state, loc);
            let hi = pack_explicit_attr_hi_bits(&HirType::Pointer, false, 2, false);
            let mw = combine_meta_len_and_hi(eight, hi, block, prog_ctx, state, loc);
            Ok((emit_ptr_to_i64(v.ptr, block, prog_ctx, state, loc), mw))
        }
        HirExpr::Place(pl) => lower_by_value_place_arg(expr, pl, block, prog_ctx, state, loc),
        HirExpr::Const {
            value: HirConstValue::Decimal { text, scale, .. },
            ..
        } => {
            let n64 = eval_expr_as_i64(expr, block, prog_ctx, state)?;
            let (_, digits_u8, is_neg) = parse_decimal_const_mantissa(*text, state);
            let disp_ty = HirType::ZonedDecimal {
                digits: DigitCount::try_new(digits_u8).unwrap_or(DigitCount::ONE),
                scale: *scale,
                sign: if is_neg {
                    coblang_hir::NumericSignSpec::EmbeddedTrailing
                } else {
                    coblang_hir::NumericSignSpec::Unsigned
                },
                blank_zero: coblang_hir::BlankZeroSpec::RetainZero,
            };
            let four = emit_i64(4, block, prog_ctx, state, loc);
            let hi = pack_explicit_attr_hi_bits(&disp_ty, false, 2, false);
            let mw = combine_meta_len_and_hi(four, hi, block, prog_ctx, state, loc);
            Ok((n64, mw))
        }
        other => {
            let n64 = eval_expr_as_i64(other, block, prog_ctx, state)?;
            let val_ty = HirType::BinaryInt {
                byte_width: 4,
                digits: DigitCount::try_new(9).unwrap_or(DigitCount::ONE),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                endian: if prog_uses_big_endian_binary(prog_ctx) {
                    BinaryEndianness::BigEndian
                } else {
                    BinaryEndianness::Native
                },
                trunc: TruncationPolicy::TruncateToPic,
            };
            let four = emit_i64(4, block, prog_ctx, state, loc);
            let hi = pack_explicit_attr_hi_bits(&val_ty, false, 2, false);
            let mw = combine_meta_len_and_hi(four, hi, block, prog_ctx, state, loc);
            Ok((n64, mw))
        }
    }
}

/// Emits `CobolMoveOp` (`RawBytesCopyPad`) copying `len` raw bytes from `src` to `dst`.
///
/// # Arguments
///
/// * `dst` - Destination `!llvm.ptr`.
/// * `src` - Source `!llvm.ptr`.
/// * `len` - Byte length `i64`.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_raw_memcpy<'ctx, 'b, 'e: 'b>(
    dst: Value<'ctx, 'b>,
    src: Value<'ctx, 'b>,
    len: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let _ = emit_rt_call(
        RtDispatchTarget::RawCopy,
        &[dst, src, len],
        block,
        prog_ctx,
        state,
        loc,
    )?;
    Ok(())
}

/// Copies `len` bytes from `src` to `dst` and writes a trailing `0_u8` NUL byte at `dst[len]`.
///
/// # Arguments
///
/// * `dst` - Destination `!llvm.ptr` of capacity `>= len + 1`.
/// * `src` - Source `!llvm.ptr`.
/// * `len` - Byte count `i64`.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_memcpy_with_trailing_nul<'ctx, 'b, 'e: 'b>(
    dst: Value<'ctx, 'b>,
    src: Value<'ctx, 'b>,
    len: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    emit_raw_memcpy(dst, src, len, block, prog_ctx, state, loc)?;
    let end_p = append_val(
        block,
        llvm::get_element_ptr_dynamic(raw, dst, &[len], i8_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let z8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    let _ = block.append_operation(llvm::store(
        raw,
        z8,
        end_p,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    Ok(())
}

/// Stores `callee_rc` (`i32`) into `dst` when `returning` is [`HirCallReturning::Place`].
///
/// # Arguments
///
/// * `returning` - `CALL RETURNING` disposition.
/// * `callee_rc` - Returned `i32` SSA value.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn store_call_returning<'ctx, 'b, 'e: 'b>(
    returning: &HirCallReturning,
    callee_rc: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    match returning {
        HirCallReturning::Omitted => return Ok(()),
        HirCallReturning::ImplicitReturnCode => {
            let set_op = CobolSetReturnCodeOp { code: callee_rc }.build(state.ctx, loc)?;
            let _ = block.append_operation(set_op);
            return Ok(());
        }
        HirCallReturning::Place(_) => {}
    }
    let HirCallReturning::Place(dst) = returning else {
        return Ok(());
    };
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let dst_view = lower_place_view(dst, block, prog_ctx, state)?;
    let (dst_sp_p, dst_sp_l) = if matches!(
        dst_view.spec.desc.ty,
        HirType::Pointer | HirType::ProgramPointer
    ) {
        let null_p = append_val(block, llvm::zero(ptr_ty, loc), prog_ctx.fallback_val);
        let z64 = emit_i64(0, block, prog_ctx, state, loc);
        (null_p, z64)
    } else {
        emit_spec_slice(&dst_view.spec, block, prog_ctx, state, loc)?
    };
    let five64 = emit_i64(5, block, prog_ctx, state, loc);
    let pkt_ptr = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            five64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let dst_ptr_word = emit_ptr_to_i64(dst_view.ptr, block, prog_ctx, state, loc);
    let spec_ptr_word = emit_ptr_to_i64(dst_sp_p, block, prog_ctx, state, loc);
    let rc_i64 = append_val(
        block,
        arith::extsi(callee_rc, i64_ty, loc),
        prog_ctx.fallback_val,
    );
    for (idx, word) in [
        dst_ptr_word,
        dst_view.len_i64,
        spec_ptr_word,
        dst_sp_l,
        rc_i64,
    ]
    .into_iter()
    .enumerate()
    {
        let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
        let slot = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, pkt_ptr, &[idx_v], i64_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
        let _ = block.append_operation(llvm::store(
            raw,
            word,
            slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    let sel_apply = emit_i64(-3, block, prog_ctx, state, loc);
    let _ = emit_rt_call(
        RtDispatchTarget::GetCallParam,
        &[sel_apply, pkt_ptr],
        block,
        prog_ctx,
        state,
        loc,
    )?;
    let _ = (
        ByteLength::ZERO,
        ByteOffset::ZERO,
        RuntimeMoveSourceKind::Field,
    );
    Ok(())
}

/// Emits post-`CallInvoke` `RETURNING` writeback and `ON EXCEPTION` / `NOT ON EXCEPTION` regions.
///
/// # Arguments
///
/// * `spec` - [`HirCallSpec`].
/// * `status` - `i32` status from `coblang_rt_call_invoke` (`0` = ok, `< 0` = exception).
/// * `callee_rc` - `i32` return value loaded from `rc_slot`.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_post_call_branches<'ctx, 'b, 'e: 'b>(
    spec: &HirCallSpec,
    status: Value<'ctx, 'b>,
    callee_rc: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if spec.on_exception.is_empty() && spec.not_on_exception.is_empty() {
        return store_call_returning(&spec.returning, callee_rc, block, prog_ctx, state, loc);
    }
    let z32 = emit_i32(0, block, prog_ctx, state, loc);
    let is_exc = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, status, z32, loc),
        prog_ctx.fallback_val,
    );
    let exc_reg = Region::new();
    let exc_blk = exc_reg.append_block(Block::new(&[]));
    for st in &spec.on_exception {
        lower_stmt(st, &exc_blk, prog_ctx, state)?;
    }
    let _ = exc_blk.append_operation(scf::r#yield(&[], loc));

    let ok_reg = Region::new();
    let ok_blk = ok_reg.append_block(Block::new(&[]));
    store_call_returning(&spec.returning, callee_rc, &ok_blk, prog_ctx, state, loc)?;
    for st in &spec.not_on_exception {
        lower_stmt(st, &ok_blk, prog_ctx, state)?;
    }
    let _ = ok_blk.append_operation(scf::r#yield(&[], loc));

    let _ = block.append_operation(scf::r#if(is_exc, &[], exc_reg, ok_reg, loc));
    Ok(())
}
