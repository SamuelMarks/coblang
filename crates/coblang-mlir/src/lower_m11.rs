//! Lowering of Milestone M11 pointers (`USAGE POINTER` / `PROGRAM-POINTER`), `ADDRESS OF`,
//! `BASED` / `LINKAGE` indirect base pointers, `SET` pointer/address/entry operations,
//! `ALLOCATE`, and `FREE` from HIR to `cobol` MLIR.

#![forbid(unsafe_code)]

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
    eval_expr_as_i64_ok, expr_span, finish_ok, keep_ok, keep_unit, lower_intrinsic_as_move_source,
    lower_place_view_allow_null, lower_place_view_allow_null_ok, lower_place_view_ok,
    lower_stmt_ok, unimpl,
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

    if prog_ctx
        .prog
        .files
        .iter()
        .any(|fc| fc.status_item == Some(place.item))
    {
        let sel5 = emit_i64(-5, block, prog_ctx, state, loc);
        let z64 = emit_i64(0, block, prog_ctx, state, loc);
        let i2p = crate::ops::unwrap_built_op(
            OperationBuilder::new("llvm.inttoptr", loc)
                .add_operands(&[z64])
                .add_results(&[llvm_ptr_type(state.ctx)])
                .build(),
            loc,
        );
        let null_p = append_val(block, i2p, prog_ctx.fallback_val);
        let _ignored = emit_rt_call(
            RtDispatchTarget::GetCallParam,
            &[sel5, null_p],
            block,
            prog_ctx,
            state,
            loc,
        );
    }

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
        );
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
    );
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
        keep_unit(
            emit_null_based_guard(
                raw_base,
                item_loc.root_id,
                place,
                block,
                prog_ctx,
                state,
                loc,
            ),
            state,
        );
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
    finish_ok((eff_ptr, Some(raw_base)), state)
}

/// Collects all `DataItemId`s declared `ANY LENGTH` (or `ANY NUMERIC`) in `prog.using_params`
/// or any `ENTRY ... USING` statement inside `prog.procedures`.
///
/// # Arguments
///
/// * `prog` - Inspected [`HirProgram`].
#[must_use]
fn collect_prog_any_length_item_ids(prog: &HirProgram) -> std::collections::BTreeSet<u32> {
    let mut out = std::collections::BTreeSet::new();
    for up in &prog.using_params {
        if up.source == HirParamSource::Using
            && up.length_mode == coblang_hir::HirParamLengthMode::AnyLength
        {
            let _ignored = out.insert(up.item.as_u32());
        }
    }
    let mut record_stmt = |s: &coblang_hir::HirStmt| {
        if let coblang_hir::HirStmt::AltEntry(spec) = s {
            for up in &spec.using_params {
                if up.length_mode == coblang_hir::HirParamLengthMode::AnyLength {
                    let _ignored = out.insert(up.item.as_u32());
                }
            }
        }
    };
    for para in &prog.procedures {
        for st in &para.statements {
            if let coblang_hir::HirStmt::Sentence { body, .. } = st {
                body.iter().for_each(&mut record_stmt);
            } else {
                record_stmt(st);
            }
        }
    }
    out
}

/// Formats the module-level 8-byte global symbol storing the active byte length of an `ANY LENGTH` item.
///
/// # Arguments
///
/// * `prog_id` - Owning `ProgramUnitId` raw index.
/// * `item_id` - `DataItemId` raw index.
#[must_use]
fn any_len_global_sym(prog_id: u32, item_id: u32) -> String {
    format!("__cobol_anylen_{prog_id}_{item_id}")
}

/// Records SSA pointer handles of unsubscripted `ANY LENGTH` parameters, elementary `POINTER`
/// items, and `NUMBER-OF-CALL-PARAMETERS` in `state.m11_rules` for post-lowering IR fixup.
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
    let prog_u32 = prog_ctx.prog.id.as_u32();
    let item_u32 = place.item.as_u32();

    let is_any_item = state
        .m11_rules
        .borrow()
        .any_len_items
        .contains(&(prog_u32, item_u32))
        || collect_prog_any_length_item_ids(prog_ctx.prog).contains(&item_u32);
    let is_ptr_ty = matches!(
        place.effective_ty,
        HirType::Pointer | HirType::ProgramPointer
    );
    let is_narg = prog_ctx
        .prog
        .data_items
        .get(item_u32 as usize)
        .is_some_and(|di| {
            di.section == HirStorageSection::SpecialRegister
                && di
                    .name
                    .and_then(|s| state.interner.resolve_canonical(s).ok())
                    == Some("NUMBER-OF-CALL-PARAMETERS")
        });

    if !is_any_item && !is_ptr_ty && !is_narg {
        return;
    }
    let mut entry = state.m11_rules.borrow_mut();
    if is_any_item {
        let _ignored = entry.any_len_items.insert((prog_u32, item_u32));
        let _ignored = entry.any_len_ssa_ptrs.insert(raw_key, item_u32);
    }
    if is_ptr_ty {
        let _ignored = entry.pointer_ssa_ptrs.insert(raw_key);
    }
    if is_narg {
        let _ignored = entry.narg_ssa_ptrs.insert(raw_key);
    }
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
///
/// # Errors
///
/// Returns `CoblangError` if `resolve_span`, `emit_rt_call` or a downstream fallible operation fails.
fn emit_null_based_guard<'ctx, 'b, 'e: 'b>(
    raw_base: Value<'ctx, 'b>,
    root_id: DataItemId,
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (file_path, line_no) =
        crate::lower_from_hir::resolve_span_or_unknown(place.span, state.source_map);
    let fname = std::path::Path::new(&file_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&file_path);
    let site_text = format!("{fname}:{line_no}");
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
    let (lp, ll) = emit_const_slice(site_text.as_bytes(), block, prog_ctx, state, loc);
    let (rp, rl) = emit_const_slice(root_name.as_bytes(), block, prog_ctx, state, loc);
    let (ip, il) = emit_const_slice(item_name.as_bytes(), block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::CheckBased,
        &[raw_base, lp, ll, rp, rl, ip, il],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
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
    let op = crate::ops::unwrap_built_op(
        OperationBuilder::new("llvm.ptrtoint", loc)
            .add_operands(&[ptr_val])
            .add_results(&[i64_ty])
            .build(),
        loc,
    );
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
    finish_ok(
        lower_place_view_allow_null(place, block, prog_ctx, state)?.ptr,
        state,
    )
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
    let lv = keep_ok(
        eval_ptr_expr_as_i64(lhs, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let rv = keep_ok(
        eval_ptr_expr_as_i64(rhs, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let pred = match op {
        HirRelOp::Eq => CmpiPredicate::Eq,
        HirRelOp::Ne => CmpiPredicate::Ne,
        HirRelOp::Lt => CmpiPredicate::Ult,
        HirRelOp::Le => CmpiPredicate::Ule,
        HirRelOp::Gt => CmpiPredicate::Ugt,
        HirRelOp::Ge => CmpiPredicate::Uge,
    };
    finish_ok(
        append_val(
            block,
            arith::cmpi(state.ctx.raw(), pred, lv, rv, loc),
            prog_ctx.fallback_val,
        ),
        state,
    )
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
///
/// # Errors
///
/// Returns `CoblangError` if `eval_address_of_place`, `lower_place_view` or a downstream fallible operation fails.
fn eval_ptr_expr_as_i64<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let raw = state.ctx.raw();
    match expr {
        HirExpr::AddressOf(pl) => {
            let p = keep_ok(
                eval_address_of_place(pl, block, prog_ctx, state),
                prog_ctx.fallback_val,
                state,
            );
            Ok(emit_ptr_to_i64(p, block, prog_ctx, state, loc))
        }
        HirExpr::Place(pl)
            if matches!(pl.effective_ty, HirType::Pointer | HirType::ProgramPointer) =>
        {
            let pv = lower_place_view_ok(pl, block, prog_ctx, state);
            let ptr_ty = llvm_ptr_type(state.ctx);
            let loaded_ptr = append_val(
                block,
                llvm::load(raw, pv.ptr, ptr_ty, loc, llvm::LoadStoreOptions::new()),
                prog_ctx.fallback_val,
            );
            Ok(emit_ptr_to_i64(loaded_ptr, block, prog_ctx, state, loc))
        }
        HirExpr::Const {
            value:
                HirConstValue::Figurative(
                    HirFigurative::Null | HirFigurative::Zero | HirFigurative::LowValue,
                ),
            ..
        } => finish_ok(emit_i64(0, block, prog_ctx, state, loc), state),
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
    let loc = state.loc_or_unknown(spec.span);
    let ptr_ty = llvm_ptr_type(state.ctx);
    match &spec.value {
        HirPointerValue::StepBytes { direction, amount } => {
            let amt_v = eval_expr_as_i64_ok(amount, block, prog_ctx, state);
            let signed_delta = match direction {
                HirStepDir::Up => amt_v,
                HirStepDir::Down => {
                    let z64 = emit_i64(0, block, prog_ctx, state, loc);
                    append_val(block, arith::subi(z64, amt_v, loc), prog_ctx.fallback_val)
                }
            };
            let i8_ty = IntegerType::new(state.ctx.raw(), 8).into();
            for tgt in &spec.targets {
                let slot_ptr = keep_ok(
                    resolve_target_slot_ptr(tgt, block, prog_ctx, state, loc),
                    prog_ctx.fallback_val,
                    state,
                );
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
        }
        other_val => {
            let rhs_ptr = eval_pointer_rhs(other_val, spec.span, block, prog_ctx, state, loc)?;
            for tgt in &spec.targets {
                let slot_ptr = resolve_target_slot_ptr(tgt, block, prog_ctx, state, loc)?;
                store_ptr_to_slot(rhs_ptr, slot_ptr, block, state, loc);
            }
        }
    }
    finish_ok((), state)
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
///
/// # Errors
///
/// Returns `CoblangError` if `lower_place_view`, `lower_raw_bytes_expr` or a downstream fallible operation fails.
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
            let pv = lower_place_view_ok(pl, block, prog_ctx, state);
            finish_ok(
                append_val(
                    block,
                    llvm::load(
                        state.ctx.raw(),
                        pv.ptr,
                        ptr_ty,
                        loc,
                        llvm::LoadStoreOptions::new(),
                    ),
                    prog_ctx.fallback_val,
                ),
                state,
            )
        }
        HirPointerValue::Entry(entry_expr) => {
            let (np, nl) = lower_raw_bytes_expr(entry_expr, span, block, prog_ctx, state, loc)?;
            Ok(emit_rt_call(
                RtDispatchTarget::ResolveEntry,
                &<[_; 2]>::from((np, nl)),
                block,
                prog_ctx,
                state,
                loc,
            ))
        }
        HirPointerValue::FileFhFcd(fc_id) => {
            crate::lower_m14::emit_file_fh_reg_ptr(*fc_id, false, span, block, prog_ctx, state, loc)
        }
        HirPointerValue::FileFhKeydef(fc_id) => {
            crate::lower_m14::emit_file_fh_reg_ptr(*fc_id, true, span, block, prog_ctx, state, loc)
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
///
/// # Errors
///
/// Returns `CoblangError` if `lower_place_view`, `find_storage_root` or a downstream fallible operation fails.
fn resolve_target_slot_ptr<'ctx, 'b, 'e: 'b>(
    target: &HirPointerTarget,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    match target {
        HirPointerTarget::PointerPlace(pl) => {
            finish_ok(lower_place_view_ok(pl, block, prog_ctx, state).ptr, state)
        }
        HirPointerTarget::BaseAddressOf(root_id) => {
            let root = find_storage_root(*root_id, prog_ctx, state, prog_ctx.prog.span)?;
            Ok(emit_storage_ptr(
                &root.sym_name,
                0,
                8,
                block,
                prog_ctx,
                state,
                loc,
            ))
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
    let _ignored = block.append_operation(llvm::store(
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
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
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
    let loc = state.loc_or_unknown(spec.span);
    let def_fill = i32::from(prog_ctx.prog.formatting.default_byte.unwrap_or(0));
    let alloc_ptr = match &spec.size {
        HirAllocateSize::CharCount(sz_expr) => {
            let sz_v = eval_expr_as_i64_ok(sz_expr, block, prog_ctx, state);
            keep_ok(
                lower_char_count_alloc(sz_v, spec, def_fill, block, prog_ctx, state, loc),
                prog_ctx.fallback_val,
                state,
            )
        }
        HirAllocateSize::BasedItem(root_id) => {
            lower_based_item_alloc(*root_id, spec, def_fill, block, prog_ctx, state, loc)?
        }
    };
    if let Some(ret_pl) = &spec.returning {
        let ret_pv = lower_place_view_ok(ret_pl, block, prog_ctx, state);
        store_ptr_to_slot(alloc_ptr, ret_pv.ptr, block, state, loc);
    }
    finish_ok((), state)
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
///
/// # Errors
///
/// Returns `CoblangError` if `emit_const_slice`, `lower_raw_bytes_expr` or a downstream fallible operation fails.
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
            Ok(emit_rt_call(
                RtDispatchTarget::Alloc,
                &[sz_v, fill_v],
                block,
                prog_ctx,
                state,
                loc,
            ))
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
                let (pp, pl) = emit_const_slice(pat_bytes, block, prog_ctx, state, loc);
                let pad_v = emit_i32(pad_code, block, prog_ctx, state, loc);
                return Ok(emit_rt_call(
                    RtDispatchTarget::AllocFillPattern,
                    &[sz_v, pp, pl, pad_v],
                    block,
                    prog_ctx,
                    state,
                    loc,
                ));
            }
            let (pp, pl) = keep_ok(
                lower_raw_bytes_expr(fill_expr, spec.span, block, prog_ctx, state, loc),
                (prog_ctx.fallback_val, prog_ctx.fallback_val),
                state,
            );
            let space_pad = emit_i32(i32::from(b' '), block, prog_ctx, state, loc);
            finish_ok(
                emit_rt_call(
                    RtDispatchTarget::AllocFillPattern,
                    &[sz_v, pp, pl, space_pad],
                    block,
                    prog_ctx,
                    state,
                    loc,
                ),
                state,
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
///
/// # Errors
///
/// Returns `CoblangError` if `find_storage_root`, `emit_rt_call` or a downstream fallible operation fails.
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
    );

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
            keep_unit(
                apply_based_root_value_image(raw_ptr, &root, block, prog_ctx, state, loc),
                state,
            );
        }
    }

    let slot_ptr = emit_storage_ptr(&root.sym_name, 0, 8, block, prog_ctx, state, loc);
    store_ptr_to_slot(raw_ptr, slot_ptr, block, state, loc);
    finish_ok(raw_ptr, state)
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
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if constant image interning or move op emission fails.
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
            let (img_ptr, _) = emit_const_slice(img_bytes, block, prog_ctx, state, loc);
            let mv_op = crate::ops::unwrap_built_op(
                CobolMoveOp {
                    src: img_ptr,
                    dst_view: raw_ptr,
                    encoding: MoveEncodingKind::RawBytesCopyPad,
                    src_byte_len: root.byte_size,
                    dst_byte_len: root.byte_size,
                }
                .build(state.ctx, loc),
                loc,
            );
            let _ignored = block.append_operation(mv_op);
            Ok(())
        }
        RootInitStrategy::UniformFillBss {
            byte_size,
            fill_byte,
        } => {
            let init_op = crate::ops::unwrap_built_op(
                crate::ops::CobolInitOp {
                    dst_view: raw_ptr,
                    policy: crate::ops::InitPolicy::DefinedValue,
                    byte_len: (*byte_size).max(1),
                    fill_byte: *fill_byte,
                }
                .build(state.ctx, loc),
                loc,
            );
            let _ignored = block.append_operation(init_op);
            Ok(())
        }
        RootInitStrategy::DeferredBss {
            byte_size,
            plan_bytes,
        } => {
            let len_64 = emit_i64(i64::from(*byte_size), block, prog_ctx, state, loc);
            let (plan_ptr, plan_len) = emit_const_slice(plan_bytes, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::InitBegin,
                &[],
                block,
                prog_ctx,
                state,
                loc,
            );
            let _ignored = emit_rt_call(
                RtDispatchTarget::InitExec,
                &[raw_ptr, len_64, plan_ptr, plan_len],
                block,
                prog_ctx,
                state,
                loc,
            );
            finish_ok((), state)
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
    let null_ptr = append_val(block, llvm::zero(ptr_ty, loc), prog_ctx.fallback_val);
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
        let _ignored = block.append_operation(llvm::store(
            raw,
            null_ptr,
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
    let loc = state.loc_or_unknown(span);
    let ptr_ty = llvm_ptr_type(state.ctx);
    let null_ptr = append_val(block, llvm::zero(ptr_ty, loc), prog_ctx.fallback_val);
    for tgt in targets {
        let slot_ptr = match tgt {
            HirFreeTarget::DynamicTable(table_id) => {
                keep_unit(
                    crate::lower_cobol2014::lower_dyntbl_free(
                        *table_id, span, block, prog_ctx, state,
                    ),
                    state,
                );
                continue;
            }
            HirFreeTarget::BasedItem(root_id) => {
                let root = find_storage_root(*root_id, prog_ctx, state, span)?;
                emit_storage_ptr(&root.sym_name, 0, 8, block, prog_ctx, state, loc)
            }
            HirFreeTarget::PointerPlace(pl) => lower_place_view_ok(pl, block, prog_ctx, state).ptr,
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
        let _ignored = emit_rt_call(
            RtDispatchTarget::Free,
            &[cur_ptr],
            block,
            prog_ctx,
            state,
            loc,
        );
        store_ptr_to_slot(null_ptr, slot_ptr, block, state, loc);
    }
    finish_ok((), state)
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
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>))` when validation, decoding, or execution fails.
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
            Ok(emit_const_slice(&bytes, block, prog_ctx, state, loc))
        }
        HirExpr::Place(pl) => {
            let pv = lower_place_view_ok(pl, block, prog_ctx, state);
            Ok((pv.ptr, pv.len_i64))
        }
        HirExpr::CallFunction {
            name,
            args,
            span: fn_sp,
        } => {
            let (_, p, l, _, _) = keep_ok(
                lower_intrinsic_as_move_source(*name, args, *fn_sp, block, prog_ctx, state, loc),
                (
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                ),
                state,
            );
            Ok((p, l))
        }
        HirExpr::M12Call(c) => {
            if let Some((_, p, l, _, _)) = keep_ok(
                crate::lower_m20::try_lower_m12_call_move_source(c, block, prog_ctx, state, loc),
                None,
                state,
            ) {
                return Ok((p, l));
            }
            let (_, p, l, _, _) = keep_ok(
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
            finish_ok((p, l), state)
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
            emit_const_slice(ext_with_loc.as_bytes(), block, prog_ctx, state, loc);
        let (init_ptr, init_len) =
            emit_const_slice(root.init.static_image_slice(), block, prog_ctx, state, loc);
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
        );
        let slot_ptr = emit_storage_ptr(&root.sym_name, 0, 8, block, prog_ctx, state, loc);
        let _ignored = block.append_operation(llvm::store(
            state.ctx.raw(),
            ext_ptr,
            slot_ptr,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    finish_ok((), state)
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
    state: &ModuleLowerState<'_, '_>,
) -> Result<()> {
    let sym = format!("__cobol_cancel_pending_{canon_sym}");
    let op = crate::ops::unwrap_built_op(
        CobolStorageOp {
            sym_name: &sym,
            storage_kind: StorageKind::Working,
            byte_size: 1,
            alignment: 1,
            init_bytes: &[0],
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = state.module.body().append_operation(op);
    finish_ok((), state)
}

/// Strongly-typed set tracking live, parented MLIR `Operation` raw addresses already rewritten
/// by `visit_and_rewrite_block_ops`.
///
/// Operations detached and destroyed via `remove_from_parent` MUST go through
/// [`Self::evict_and_remove`] so their freed C++ heap addresses are removed before destruction
/// and cannot collide with later allocations (allocator ABA).
#[derive(Default)]
struct PatchedOpSet {
    /// Raw `MlirOperation.ptr` addresses of currently live, parented operations.
    live_addrs: std::collections::BTreeSet<usize>,
}

impl PatchedOpSet {
    /// Clears all tracked live operation addresses when switching to a new compilation unit.
    fn clear(&mut self) {
        self.live_addrs.clear();
    }

    /// Marks `op` as patched, returning `true` if `op` had not previously been recorded.
    ///
    /// # Arguments
    ///
    /// * `op` - Live MLIR operation handle being visited.
    fn mark_if_new<'c, 'a, T: OperationLike<'c, 'a>>(&mut self, op: &T) -> bool {
        self.live_addrs.insert(op.to_raw().ptr as usize)
    }

    /// Evicts `op`'s address from the live set and detaches/destroys `op` from its parent block.
    ///
    /// # Arguments
    ///
    /// * `op` - Mutably borrowed MLIR operation to remove and destroy.
    fn evict_and_remove(&mut self, op: melior::ir::operation::OperationRefMut<'_, '_>) {
        let _ignored = self.live_addrs.remove(&(op.to_raw().ptr as usize));
        let _ignored = op.remove_from_parent();
    }
}

/// Compile-time metadata tracked per [`ModuleLowerState`] for nested visibility, `AS` aliases,
/// `INITIAL`/`CHAINING` markers, and post-lowering `ANY LENGTH` / `POINTER` / `NARG` IR fixups.
#[derive(Default)]
pub(crate) struct ModuleM11UnitRules {
    /// Active `ProgramUnitId` whose SSA fixup maps are currently populated.
    active_unit_id: Option<u32>,
    /// Map of `child_canon_sym -> (parent_canon_sym, is_common)` for all nested programs in tree.
    contained: std::collections::BTreeMap<String, (String, bool)>,
    /// Exact-case `(parent_canon_opt, external_or_orig_name) -> canon_sym` for `AS "..."` / nested resolution.
    scoped_names: Vec<(Option<String>, String, String, bool)>,
    /// Canonical symbols of non-recursive `IS INITIAL` programs or `CHAINING` programs.
    guarded_targets: std::collections::BTreeSet<String>,
    /// Emitted marker symbol names to avoid duplicate `CobolProgramOp` wrappers.
    emitted_markers: std::collections::BTreeSet<String>,
    /// Registered `(prog_id, item_id)` pairs declared `ANY LENGTH` / `ANY NUMERIC`.
    any_len_items: std::collections::BTreeSet<(u32, u32)>,
    /// Recorded SSA pointer key -> `DataItemId` raw index for `ANY LENGTH` items.
    any_len_ssa_ptrs: std::collections::BTreeMap<usize, u32>,
    /// Recorded SSA pointer keys of unsubscripted `POINTER` / `PROGRAM-POINTER` items.
    pointer_ssa_ptrs: std::collections::BTreeSet<usize>,
    /// Recorded SSA pointer keys of `NUMBER-OF-CALL-PARAMETERS` special-register views.
    narg_ssa_ptrs: std::collections::BTreeSet<usize>,
    /// Live MLIR `Operation` handles already rewritten by `visit_and_rewrite_block_ops`.
    patched_ops: PatchedOpSet,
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
    let my_canon = state
        .program_symbols
        .get(&prog.id)
        .map_or("", |(c, _)| c.as_str())
        .to_owned();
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
    let orig_name = extract_program_id_raw_name(prog, state).unwrap_or_else(|| {
        state
            .interner
            .resolve_original(prog.name)
            .unwrap_or("PROG")
            .trim()
            .to_owned()
    });
    let as_alias = extract_program_id_as_literal(prog, state);
    let effective_name = as_alias.clone().unwrap_or_else(|| orig_name.clone());
    let rec_tuple = (
        parent_canon.map(str::to_owned),
        effective_name,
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
///
/// # Errors
///
/// Returns `CoblangError` if `build` or a downstream fallible operation fails.
fn emit_exported_marker_or_alias_stub(
    stub_tag: &str,
    exported_sym: &str,
    forward_to: Option<&str>,
    rc_slot_sym: &str,
    state: &ModuleLowerState<'_, '_>,
    loc: Location<'_>,
) -> Result<()> {
    let region = Region::new();
    let blk = region.append_block(Block::new(&[]));
    if let Some(target_sym) = forward_to {
        let call_op = crate::ops::unwrap_built_op(
            CobolCallOp {
                dispatch: CallDispatchKind::StaticSymbol,
                callee: target_sym,
                args: &[],
                exception_branches: ExceptionBranches::None,
            }
            .build(state.ctx, loc),
            loc,
        );
        let _ignored = blk.append_operation(call_op);
    }
    let gb = crate::ops::unwrap_built_op(
        CobolGobackOp {
            mode: GobackMode::ExitProgram,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = blk.append_operation(gb);
    let priv_sym = format!("__cobol_proc_m11_{stub_tag}");
    let op = crate::ops::unwrap_built_op(
        CobolProgramOp {
            sym_name: priv_sym,
            raw_c_alias: exported_sym.to_owned(),
            rc_slot_sym: rc_slot_sym.to_owned(),
            initial_state: InitialStateMode::Retained,
            recursivity: RecursivityMode::Recursive,
            entry_convention: EntryConventionMode::Cobol,
            body: region,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = state.module.body().append_operation(op);
    finish_ok((), state)
}

/// Records nested program containment and `INITIAL`/`CHAINING`/`PRIMARY` markers for `prog_ctx.prog`.
///
/// # Arguments
///
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
fn register_program_m11_markers_and_tree(
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    state: &ModuleLowerState<'_, '_>,
    loc: Location<'_>,
) -> Result<()> {
    let is_nonrec_init = prog_ctx.prog.initial_state == HirInitialState::ResetInitial
        && prog_ctx.prog.recursivity != HirRecursivity::Recursive;
    let has_chaining = prog_ctx
        .prog
        .using_params
        .iter()
        .any(|p| p.source == HirParamSource::Chaining);
    let prog_u32 = prog_ctx.prog.id.as_u32();
    let any_ids = collect_prog_any_length_item_ids(prog_ctx.prog);

    let mut new_markers: Vec<String> = Vec::new();
    let mut new_anylen_globals: Vec<String> = Vec::new();
    let mut alias_wrappers: Vec<(String, String)> = Vec::new();
    {
        let mut entry = state.m11_rules.borrow_mut();
        if entry.active_unit_id != Some(prog_u32) {
            entry.active_unit_id = Some(prog_u32);
            entry.any_len_ssa_ptrs.clear();
            entry.pointer_ssa_ptrs.clear();
            entry.narg_ssa_ptrs.clear();
            entry.patched_ops.clear();
        }
        for &aid in &any_ids {
            let _ignored = entry.any_len_items.insert((prog_u32, aid));
            let gsym = any_len_global_sym(prog_u32, aid);
            if entry.emitted_markers.insert(gsym.clone()) {
                new_anylen_globals.push(gsym);
            }
        }
        let is_top_level = !entry.contained.contains_key(&prog_ctx.canon_sym);
        let parent_c = entry
            .contained
            .get(&prog_ctx.canon_sym)
            .map(|(p, _)| p.clone());
        collect_containment_subtree(
            prog_ctx.prog,
            parent_c.as_deref(),
            state,
            &mut entry,
            &mut alias_wrappers,
        );
        if is_nonrec_init || has_chaining {
            let _ignored = entry.guarded_targets.insert(prog_ctx.canon_sym.clone());
        }
        for (cond, prefix) in [
            (
                is_top_level && !prog_ctx.is_udf_unit(),
                "__coblang_primary_",
            ),
            (is_nonrec_init, "__coblang_nonrec_init_"),
            (has_chaining, "__coblang_chaining_"),
        ] {
            if cond {
                let m = format!("{prefix}{}", prog_ctx.canon_sym);
                if entry.emitted_markers.insert(m.clone()) {
                    new_markers.push(m);
                }
            }
        }
    }

    emit_registered_anylen_and_marker_stubs(
        &new_anylen_globals,
        &new_markers,
        &alias_wrappers,
        prog_ctx,
        state,
        loc,
    )
}

/// Emits newly discovered `ANY LENGTH` size globals, marker stubs, and `AS` alias wrappers.
///
/// # Arguments
///
/// * `new_anylen_globals` - Newly discovered `__cobol_anylen_*` symbol names.
/// * `new_markers` - Newly discovered exported marker stub names.
/// * `alias_wrappers` - Newly discovered `(target_canon, alias_sym)` pairs.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `build`, `emit_exported_marker_or_alias_stub` or a downstream fallible operation fails.
fn emit_registered_anylen_and_marker_stubs(
    new_anylen_globals: &[String],
    new_markers: &[String],
    alias_wrappers: &[(String, String)],
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    state: &ModuleLowerState<'_, '_>,
    loc: Location<'_>,
) -> Result<()> {
    for gsym in new_anylen_globals {
        let op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: gsym,
                storage_kind: StorageKind::Working,
                byte_size: 8,
                alignment: 8,
                init_bytes: &[0; 8],
            }
            .build(state.ctx, loc),
            loc,
        );
        let _ignored = state.module.body().append_operation(op);
    }
    let stem: String = prog_ctx
        .canon_sym
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    for (idx, sym) in new_markers.iter().enumerate() {
        let tag = format!("mk_{stem}_{}_{idx}", prog_ctx.prog.id.as_u32());
        keep_unit(
            emit_exported_marker_or_alias_stub(&tag, sym, None, "__coblang_rc_0", state, loc),
            state,
        );
    }
    for (idx, (target_c, alias_sym)) in alias_wrappers.iter().enumerate() {
        let tag = format!("as_{stem}_{}_{idx}", prog_ctx.prog.id.as_u32());
        keep_unit(
            emit_exported_marker_or_alias_stub(
                &tag,
                alias_sym,
                Some(target_c),
                "__coblang_rc_0",
                state,
                loc,
            ),
            state,
        );
    }
    finish_ok((), state)
}

/// Finds the byte index of the first unquoted `.` in `text`, or `text.len()` if absent.
///
/// # Arguments
///
/// * `text` - Source slice starting at `PROGRAM-ID`.
#[must_use]
fn find_unquoted_period(text: &str) -> usize {
    let mut active_quote: Option<u8> = None;
    for (idx, b) in text.bytes().enumerate() {
        if let Some(q) = active_quote {
            if b == q {
                active_quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            active_quote = Some(b);
        } else if b == b'.' {
            return idx;
        }
    }
    text.len()
}

/// Extracts the case-preserved `PROGRAM-ID` identifier or literal at `prog.span` when present.
///
/// # Arguments
///
/// * `prog` - Inspected [`HirProgram`].
/// * `state` - Module lowering state.
#[must_use]
fn extract_program_id_raw_name(
    prog: &HirProgram,
    state: &ModuleLowerState<'_, '_>,
) -> Option<String> {
    state
        .source_map
        .get_file(prog.span.file_id)
        .ok()
        .and_then(|file| {
            let start = usize::try_from(prog.span.start.as_u32()).unwrap_or(0);
            let src = file.content();
            let window_end = start.saturating_add(512).min(src.len());
            let raw_head = src.get(start..window_end).unwrap_or("");
            let raw_upper = raw_head.to_ascii_uppercase();
            raw_upper.find("PROGRAM-ID").and_then(|pid_off| {
                let after_kw = raw_head.get(pid_off + "PROGRAM-ID".len()..).unwrap_or("");
                let trimmed_kw = after_kw.trim_start();
                let after_pid_dot = trimmed_kw
                    .strip_prefix('.')
                    .unwrap_or(trimmed_kw)
                    .trim_start();
                let first = after_pid_dot.chars().next().unwrap_or(' ');
                if first == '"' || first == '\'' {
                    let inner = after_pid_dot.get(1..).unwrap_or("");
                    return inner.find(first).map(|end_q| {
                        let unq = inner.get(..end_q).unwrap_or("");
                        let trimmed = unq.trim_matches(' ');
                        (if trimmed.is_empty() { unq } else { trimmed }).to_owned()
                    });
                }
                let end_w = after_pid_dot
                    .find(|c: char| c.is_ascii_whitespace() || c == '.')
                    .unwrap_or(after_pid_dot.len());
                let tok = after_pid_dot.get(..end_w).unwrap_or("");
                (!tok.is_empty()).then(|| tok.to_owned())
            })
        })
}

/// Inspects source text at `prog.span` for an explicit `PROGRAM-ID. name AS "literal"` alias.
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
    state
        .source_map
        .get_file(prog.span.file_id)
        .ok()
        .and_then(|file| {
            let start = usize::try_from(prog.span.start.as_u32()).unwrap_or(0);
            let src = file.content();
            let window_end = start.saturating_add(512).min(src.len());
            let raw_head = src.get(start..window_end).unwrap_or("");
            let raw_upper = raw_head.to_ascii_uppercase();
            let pid_off = raw_upper.find("PROGRAM-ID").unwrap_or(0);
            let after_kw = raw_head.get(pid_off + "PROGRAM-ID".len()..).unwrap_or("");
            let trimmed_kw = after_kw.trim_start();
            let after_pid_dot = trimmed_kw.strip_prefix('.').unwrap_or(trimmed_kw);
            let period_end = find_unquoted_period(after_pid_dot);
            let clause = after_pid_dot.get(..period_end).unwrap_or("");
            let upper = clause.to_ascii_uppercase();
            let mut search_from = 0_usize;
            while let Some(rel) = upper.get(search_from..).unwrap_or("").find("AS") {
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
                    let rest = clause.get(after..).unwrap_or("").trim_start();
                    if let Some(quote) = rest.chars().next()
                        && (quote == '"' || quote == '\'')
                    {
                        let inner = rest.get(1..).unwrap_or("");
                        if let Some(end_q) = inner.find(quote) {
                            return Some(inner.get(..end_q).unwrap_or("").to_owned());
                        }
                    }
                }
                search_from = after;
            }
            None
        })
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
    if prog_ctx.is_udf_unit() || prog_ctx.prog.recursivity == HirRecursivity::Recursive {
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
    keep_unit(
        register_program_m11_markers_and_tree(prog_ctx, state, loc),
        state,
    );
    keep_unit(
        emit_storage_reinit_and_cancel_check(block, prog_ctx, state, loc),
        state,
    );
    keep_unit(
        emit_narg_special_register_sync(block, prog_ctx, state, loc),
        state,
    );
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
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call`, `apply_based_root_value_image` or a downstream fallible operation fails.
fn emit_storage_reinit_and_cancel_check<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let is_initial = prog_ctx.prog.initial_state == HirInitialState::ResetInitial
        || (prog_ctx.prog.formatting.display_style == coblang_hir::HirDisplayStyle::IsoPicWidth
            && prog_ctx.prog.formatting.default_byte.is_some());
    let save_local = has_saved_direct_local_storage(prog_ctx);
    if save_local {
        let _ignored = emit_rt_call(
            RtDispatchTarget::M13RecFrameBegin,
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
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
            );
            if save_local && is_ls {
                let sz_v = emit_i64(
                    i64::from(root.byte_size.max(1)),
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
                let _ignored = emit_rt_call(
                    RtDispatchTarget::M13RecFrameSave,
                    &[r_ptr, sz_v],
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
            }
            keep_unit(
                apply_based_root_value_image(r_ptr, root, block, prog_ctx, state, loc),
                state,
            );
        } else if sec == Some(HirStorageSection::WorkingStorage) {
            cancel_ws_roots.push(root);
        }
    }
    if cancel_ws_roots.is_empty() {
        return finish_ok((), state);
    }
    emit_cancel_pending_ws_restore(&cancel_ws_roots, block, prog_ctx, state, loc)
}

/// Checks `@__cobol_cancel_pending_<canon_sym>` at program entry and restores `cancel_ws_roots` when set.
///
/// # Arguments
///
/// * `cancel_ws_roots` - Direct `WORKING-STORAGE` roots to reinitialize after `CANCEL`.
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_storage_ptr`, `apply_based_root_value_image` or a downstream fallible operation fails.
fn emit_cancel_pending_ws_restore<'ctx, 'b, 'e: 'b>(
    cancel_ws_roots: &[&RootStorageRecord],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let flag_sym = format!("__cobol_cancel_pending_{}", prog_ctx.canon_sym);
    let flag_ptr = emit_storage_ptr(&flag_sym, 0, 1, block, prog_ctx, state, loc);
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
    let _ignored = then_blk.append_operation(llvm::store(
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
        );
        keep_unit(
            apply_based_root_value_image(r_ptr, root, &then_blk, prog_ctx, state, loc),
            state,
        );
    }
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));
    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(is_cancelled, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}

/// Populates the `NUMBER-OF-CALL-PARAMETERS` special register at program entry when declared.
///
/// # Arguments
///
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_storage_ptr`, `emit_rt_call` or a downstream fallible operation fails.
fn emit_narg_special_register_sync<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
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
        .and_then(|id| prog_ctx.storage.items.get(id.as_u32() as usize))
        .and_then(Option::as_ref);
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
    );
    let narg_i32 = emit_rt_call(
        RtDispatchTarget::CurrentNarg,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        narg_i32,
        reg_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    finish_ok((), state)
}

/// Initializes the `RETURNING` slot at call-frame ordinal `0` on entry to a `FUNCTION-ID` unit.
///
/// # Arguments
///
/// * `null_ptr` - Zero `!llvm.ptr` SSA constant.
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_udf_returning_prologue<'ctx, 'b, 'e: 'b>(
    null_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    if prog_ctx.is_udf_unit()
        && let Some(ret_id) = prog_ctx.prog.returning_item
        && let Some(Some(ret_loc)) = prog_ctx.storage.items.get(ret_id.as_u32() as usize)
    {
        let raw = state.ctx.raw();
        let zero_idx = emit_i64(0, block, prog_ctx, state, loc);
        let ret_ptr = emit_rt_call(
            RtDispatchTarget::GetCallParam,
            &[zero_idx, null_ptr],
            block,
            prog_ctx,
            state,
            loc,
        );
        let slot_ptr =
            emit_storage_ptr(&ret_loc.root_storage_sym, 0, 8, block, prog_ctx, state, loc);
        let _ignored = block.append_operation(llvm::store(
            raw,
            ret_ptr,
            slot_ptr,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let init_img = prog_ctx
            .storage
            .roots
            .get(ret_loc.root_idx)
            .map_or(&[][..], |r| r.init.static_image_slice());
        let root_byte_size = prog_ctx
            .storage
            .roots
            .get(ret_loc.root_idx)
            .map_or(1, |r| r.byte_size.max(1));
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
            let fill_len = usize::try_from(root_byte_size).unwrap_or(1);
            let fill_vec = vec![fill_byte; fill_len];
            let (fp, fl) = emit_const_slice(&fill_vec, block, prog_ctx, state, loc);
            keep_unit(
                emit_raw_memcpy(ret_ptr, fp, fl, block, prog_ctx, state, loc),
                state,
            );
        } else {
            let (ip, il) = emit_const_slice(init_img, block, prog_ctx, state, loc);
            keep_unit(
                emit_raw_memcpy(ret_ptr, ip, il, block, prog_ctx, state, loc),
                state,
            );
        }
    }
}

/// Queries `@coblang_rt_get_call_param` (selector `-7`) for an `ANY NUMERIC` formal `(arg_ptr, got_sz)`.
///
/// # Arguments
///
/// * `idx_v` - Zero-based formal ordinal `i64` SSA value.
/// * `one64` - Constant `1_i64` SSA value.
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn fetch_any_numeric_formal_ptr_and_size<'ctx, 'b, 'e: 'b>(
    idx_v: Value<'ctx, 'b>,
    one64: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let two64 = emit_i64(2, block, prog_ctx, state, loc);
    let pkt2 = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            two64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        raw,
        idx_v,
        pkt2,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let s1 = append_val(
        block,
        llvm::get_element_ptr_dynamic(raw, pkt2, &[one64], i64_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let _ignored = block.append_operation(llvm::store(
        raw,
        z64,
        s1,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let sel7 = emit_i64(-7, block, prog_ctx, state, loc);
    let p_res = emit_rt_call(
        RtDispatchTarget::GetCallParam,
        &[sel7, pkt2],
        block,
        prog_ctx,
        state,
        loc,
    );
    let sz_res = append_val(
        block,
        llvm::load(raw, s1, i64_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    (p_res, sz_res)
}

/// Queries `@coblang_rt_get_call_param` for a single `USING` formal parameter `(arg_ptr, got_sz)`.
///
/// # Arguments
///
/// * `raw_ord` - Zero-based call-frame slot ordinal.
/// * `formal` - `(HirUsingParam, ResolvedItemStorage)` pair.
/// * `slots` - `(one64, sz_slot)` pre-allocated entry SSA values.
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn fetch_using_formal_param_ptr_and_size<'ctx, 'b, 'e: 'b>(
    raw_ord: usize,
    formal: (&coblang_hir::HirUsingParam, &ResolvedItemStorage),
    slots: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (up, item_loc) = formal;
    let (one64, sz_slot) = slots;
    let idx_v = emit_i64(
        i64::try_from(raw_ord).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let is_any_len = up.length_mode == coblang_hir::HirParamLengthMode::AnyLength;
    let is_any_numeric = is_any_len
        && matches!(
            item_loc.field_spec.desc.ty.category(),
            DataCategory::Numeric
        );
    if is_any_numeric {
        fetch_any_numeric_formal_ptr_and_size(idx_v, one64, block, prog_ctx, state, loc)
    } else {
        let raw = state.ctx.raw();
        let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
        let seed_sz = emit_i64(if is_any_len { -1 } else { 0 }, block, prog_ctx, state, loc);
        let _ignored = block.append_operation(llvm::store(
            raw,
            seed_sz,
            sz_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let p_res = emit_rt_call(
            RtDispatchTarget::GetCallParam,
            &[idx_v, sz_slot],
            block,
            prog_ctx,
            state,
            loc,
        );
        let sz_res = append_val(
            block,
            llvm::load(raw, sz_slot, i64_ty, loc, llvm::LoadStoreOptions::new()),
            prog_ctx.fallback_val,
        );
        (p_res, sz_res)
    }
}

/// Binds a single `PROCEDURE DIVISION USING` formal parameter in the entry prologue.
///
/// # Arguments
///
/// * `raw_ord` - Zero-based call-frame slot ordinal.
/// * `formal` - `(HirUsingParam, ResolvedItemStorage)` pair.
/// * `slots` - `(one64, sz_slot)` pre-allocated entry SSA values.
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn bind_using_formal_param<'ctx, 'b, 'e: 'b>(
    raw_ord: usize,
    formal: (&coblang_hir::HirUsingParam, &ResolvedItemStorage),
    slots: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (up, item_loc) = formal;
    let raw = state.ctx.raw();
    let is_any_len = up.length_mode == coblang_hir::HirParamLengthMode::AnyLength;
    let (arg_ptr, got_sz) =
        fetch_using_formal_param_ptr_and_size(raw_ord, formal, slots, block, prog_ctx, state, loc);
    let slot_ptr = emit_storage_ptr(
        &item_loc.root_storage_sym,
        0,
        8,
        block,
        prog_ctx,
        state,
        loc,
    );
    let is_by_val = up.mode == HirPassingMode::ByValue && !is_any_len;
    let bound_ptr = if is_by_val {
        keep_ok(
            materialize_by_value_formal(
                (arg_ptr, got_sz),
                raw_ord,
                item_loc,
                block,
                prog_ctx,
                state,
                loc,
            ),
            prog_ctx.fallback_val,
            state,
        )
    } else if is_any_len {
        let gsym = any_len_global_sym(prog_ctx.prog.id.as_u32(), up.item.as_u32());
        let gptr = emit_storage_ptr(&gsym, 0, 8, block, prog_ctx, state, loc);
        let z64 = emit_i64(0, block, prog_ctx, state, loc);
        let ge0 = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Sge, got_sz, z64, loc),
            prog_ctx.fallback_val,
        );
        let clamped_sz = append_val(
            block,
            arith::select(ge0, got_sz, z64, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            clamped_sz,
            gptr,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        arg_ptr
    } else {
        arg_ptr
    };
    let _ignored = block.append_operation(llvm::store(
        raw,
        bound_ptr,
        slot_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
}

/// Binds a single `PROCEDURE DIVISION CHAINING` formal parameter from process CLI arguments.
///
/// # Arguments
///
/// * `raw_chain_ord` - One-based `CHAINING` argument ordinal.
/// * `formal` - `(HirUsingParam, ResolvedItemStorage)` pair.
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn bind_chaining_formal_param<'ctx, 'b, 'e: 'b>(
    raw_chain_ord: usize,
    formal: (&coblang_hir::HirUsingParam, &ResolvedItemStorage),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (up, item_loc) = formal;
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let cap = i64::from(item_loc.elem_byte_len.max(256));
    let cap_v = emit_i64(cap, block, prog_ctx, state, loc);
    let idx_v = emit_i64(
        i64::try_from(raw_chain_ord).unwrap_or(1),
        block,
        prog_ctx,
        state,
        loc,
    );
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
    );
    let ch_place = HirPlace {
        item: up.item,
        static_offset: ByteOffset::new(item_loc.base_byte_offset),
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: item_loc.field_spec.desc.ty.clone(),
        check_mask: ExceptionCheckMask::NONE,
        span: up.span,
    };
    keep_unit(
        emit_chaining_move_if_present(&ch_place, buf_ptr, got_len, block, prog_ctx, state, loc),
        state,
    );
}

/// Binds all `PROCEDURE DIVISION USING` and `CHAINING` formal parameters at program entry.
///
/// # Arguments
///
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call`, `emit_storage_ptr` or a downstream fallible operation fails.
fn emit_formal_params_prologue<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let null_ptr = append_val(block, llvm::zero(ptr_ty, loc), prog_ctx.fallback_val);
    let mut using_idx = usize::from(prog_ctx.is_udf_unit());
    let mut chain_idx = 1_usize;

    emit_udf_returning_prologue(null_ptr, block, prog_ctx, state, loc);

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
                let raw_ord = using_idx;
                using_idx += 1;
                bind_using_formal_param(
                    raw_ord,
                    (up, item_loc),
                    (one64, sz_slot),
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
            }
            HirParamSource::Chaining => {
                let raw_chain_ord = chain_idx;
                chain_idx += 1;
                bind_chaining_formal_param(
                    raw_chain_ord,
                    (up, item_loc),
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
            }
        }
    }
    if !prog_ctx.is_udf_unit() {
        keep_unit(
            emit_live_symbol_table_registration(block, prog_ctx, state, loc),
            state,
        );
    }
    finish_ok((), state)
}

/// Formats `(ancestors_csv, occ_and_type_tail)` for one `HirDataItem` in the live-symbol wire table.
///
/// # Arguments
///
/// * `di` - Inspected `HirDataItem`.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
fn format_live_symbol_hierarchy_and_type(
    di: &coblang_hir::HirDataItem,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    state: &ModuleLowerState<'_, '_>,
) -> (String, String) {
    let mut ancestors = Vec::new();
    let mut cur_parent = di.parent;
    while let Some(pid) = cur_parent {
        let Some(pdi) = prog_ctx.prog.data_items.get(pid.as_u32() as usize) else {
            break;
        };
        if let Some(pns) = pdi.name
            && let Ok(pn) = state.interner.resolve_original(pns)
        {
            let pt = pn.trim();
            if !pt.is_empty() && !pt.eq_ignore_ascii_case("FILLER") {
                ancestors.push(pt.to_ascii_uppercase());
            }
        }
        cur_parent = pdi.parent;
    }
    let occ_str: String = di
        .dimensions
        .iter()
        .map(|d| format!("{}:{}", d.max, d.element_byte_stride.max(1)))
        .collect::<Vec<_>>()
        .join(",");
    let is_grp = !di.children.is_empty();
    let (mut ftype, digits, scale, signed, sep_sign, lead_sign, just, be, real_bin) =
        classify_explicit_attr_fields(&di.ty);
    if is_grp {
        ftype = 0x01;
    }
    let mut flags: u8 = 0;
    if signed {
        flags |= 0x01;
    }
    if sep_sign {
        flags |= 0x02;
    }
    if lead_sign {
        flags |= 0x04;
    }
    if be {
        flags |= 0x20;
    }
    if just {
        flags |= 0x10;
    }
    if real_bin {
        flags |= 0x40;
    }
    (
        ancestors.join(","),
        format!("{occ_str}\t{ftype}\t{digits}\t{scale}\t{flags}"),
    )
}

/// Serializes the program's live data-division symbol wire text and deduplicated root symbol table.
///
/// # Arguments
///
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
fn build_live_symbol_wire_and_table(
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    state: &ModuleLowerState<'_, '_>,
) -> (String, Vec<String>) {
    use std::fmt::Write as _;

    let orig_mod = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("PROG")
        .trim()
        .to_owned();
    let any_set = collect_prog_any_length_item_ids(prog_ctx.prog);
    let mut sym_indices: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    let mut ordered_syms: Vec<String> = Vec::new();
    let mut intern_sym = |s: &str| -> usize {
        if let Some(&idx) = sym_indices.get(s) {
            idx
        } else {
            let idx = ordered_syms.len();
            ordered_syms.push(s.to_owned());
            let _ignored = sym_indices.insert(s.to_owned(), idx);
            idx
        }
    };
    let mut wire = String::new();
    let _ignored = writeln!(wire, "{orig_mod}");
    for (raw_idx, di) in prog_ctx.prog.data_items.iter().enumerate() {
        if di.section == HirStorageSection::SpecialRegister {
            continue;
        }
        let Some(name_sym) = di.name else {
            continue;
        };
        let Ok(item_name) = state.interner.resolve_original(name_sym) else {
            continue;
        };
        let trimmed_name = item_name.trim();
        if trimmed_name.is_empty() || trimmed_name.eq_ignore_ascii_case("FILLER") {
            continue;
        }
        let Some(Some(item_entry)) = prog_ctx.storage.items.get(raw_idx) else {
            continue;
        };
        let root_backing = prog_ctx
            .storage
            .roots
            .get(item_entry.root_idx)
            .map_or(RootBackingKind::DirectBuffer, |r| r.backing);
        let root_kind: u8 = u8::from(matches!(
            root_backing,
            RootBackingKind::IndirectBasePointer | RootBackingKind::ExternalPointer
        ));
        let addr_idx = intern_sym(&item_entry.root_storage_sym);
        let item_u32 = u32::try_from(raw_idx).unwrap_or(0);
        let anylen_idx: isize = if any_set.contains(&item_u32) {
            let gsym = any_len_global_sym(prog_ctx.prog.id.as_u32(), item_u32);
            isize::try_from(intern_sym(&gsym)).unwrap_or(-1)
        } else {
            -1
        };
        let (ancestors_csv, type_tail) = format_live_symbol_hierarchy_and_type(di, prog_ctx, state);
        let _ignored = writeln!(
            wire,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            trimmed_name.to_ascii_uppercase(),
            ancestors_csv,
            root_kind,
            addr_idx,
            item_entry.base_byte_offset,
            item_entry.elem_byte_len,
            anylen_idx,
            type_tail
        );
    }
    (wire, ordered_syms)
}

/// Allocates and populates the `i64` root-symbol address array for live-symbol registration.
///
/// # Arguments
///
/// * `ordered_syms` - Deduplicated storage symbol names in wire-index order.
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_live_symbol_addr_table<'ctx, 'b, 'e: 'b>(
    ordered_syms: &[String],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let cnt64 = emit_i64(
        i64::try_from(ordered_syms.len()).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let tbl_ptr = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            cnt64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );
    for (idx, sym_name) in ordered_syms.iter().enumerate() {
        let sp = emit_storage_ptr(sym_name, 0, 8, block, prog_ctx, state, loc);
        let sp_i64 = emit_ptr_to_i64(sp, block, prog_ctx, state, loc);
        let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
        let slot = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, tbl_ptr, &[idx_v], i64_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            sp_i64,
            slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    (tbl_ptr, cnt64)
}

/// Emits runtime live-symbol metadata registration (selector `-8`) for `cob_get_field_value` / `cob_put_field_value`.
///
/// # Arguments
///
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_storage_ptr`, `emit_rt_call` or a downstream fallible operation fails.
fn emit_live_symbol_table_registration<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (wire, ordered_syms) = build_live_symbol_wire_and_table(prog_ctx, state);
    if ordered_syms.is_empty() {
        return Ok(());
    }
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let (tbl_ptr, cnt64) = emit_live_symbol_addr_table(&ordered_syms, block, prog_ctx, state, loc);
    let (w_ptr, w_len) = emit_const_slice(wire.as_bytes(), block, prog_ctx, state, loc);
    let wp_i64 = emit_ptr_to_i64(w_ptr, block, prog_ctx, state, loc);
    let tp_i64 = emit_ptr_to_i64(tbl_ptr, block, prog_ctx, state, loc);
    let four64 = emit_i64(4, block, prog_ctx, state, loc);
    let pkt4 = append_val(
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
    for (idx, w_val) in [wp_i64, w_len, tp_i64, cnt64].into_iter().enumerate() {
        let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
        let slot = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, pkt4, &[idx_v], i64_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            w_val,
            slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    let sel8 = emit_i64(-8, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::GetCallParam,
        &[sel8, pkt4],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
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
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
fn alloc_by_value_formal_buf<'ctx, 'b, 'e: 'b>(
    item_loc: &ResolvedItemStorage,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    if prog_ctx.prog.recursivity == HirRecursivity::NonRecursive && item_loc.elem_byte_len <= 40 {
        Ok(emit_storage_ptr(
            &item_loc.root_storage_sym,
            8,
            item_loc.elem_byte_len.max(8),
            block,
            prog_ctx,
            state,
            loc,
        ))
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
        finish_ok(
            append_val(
                prog_ctx.entry_block,
                llvm::alloca(
                    raw,
                    alloc_sz,
                    ptr_ty,
                    loc,
                    llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
                ),
                prog_ctx.fallback_val,
            ),
            state,
        )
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
///
/// # Errors
///
/// Returns `CoblangError` if `emit_spec_slice`, `emit_rt_call` or a downstream fallible operation fails.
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
    let _ignored = block.append_operation(llvm::store(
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
    let (src_sp_p, src_sp_l) = emit_spec_slice(&src_spec, block, prog_ctx, state, loc);
    let (dst_sp_p, dst_sp_l) = emit_spec_slice(&item_loc.field_spec, block, prog_ctx, state, loc);
    let kind_v = emit_i32(
        RuntimeMoveSourceKind::Field.to_abi_code(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::MoveDesc,
        &[
            kind_v, src_slot, eight64, src_sp_p, src_sp_l, local_buf, dst_len, dst_sp_p, dst_sp_l,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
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
        let _ignored = block.append_operation(llvm::store(
            raw,
            b_val,
            dst_b,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
}

/// Decodes a buffer-backed incoming parameter (`got_sz > 0`) into `local_buf` for a `BY VALUE` formal.
///
/// # Arguments
///
/// * `buf_triple` - `(arg_ptr, got_sz, local_buf)` SSA handles.
/// * `param_ord` - Zero-based formal parameter index.
/// * `item_loc` - Resolved formal parameter storage entry.
/// * `buf_blk` - `scf.if` true-branch block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call` or a downstream fallible operation fails.
fn decode_by_value_buffer_formal<'ctx, 'b, 'e: 'b>(
    buf_triple: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>),
    param_ord: usize,
    item_loc: &ResolvedItemStorage,
    buf_blk: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (arg_ptr, got_sz, local_buf) = buf_triple;
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    if let HirType::BinaryInt {
        byte_width,
        scale,
        endian,
        ..
    } = &item_loc.field_spec.desc.ty
        && *scale == ScaleFactor::ZERO
    {
        let z64 = emit_i64(0, buf_blk, prog_ctx, state, loc);
        let one64 = emit_i64(1, buf_blk, prog_ctx, state, loc);
        let pkt2 = emit_entry_seed_alloca(2, i64_ty, prog_ctx, state, loc);
        let ord_v = emit_i64(
            i64::try_from(param_ord).unwrap_or(0),
            buf_blk,
            prog_ctx,
            state,
            loc,
        );
        let _ignored = buf_blk.append_operation(llvm::store(
            raw,
            ord_v,
            pkt2,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let s1 = append_val(
            buf_blk,
            llvm::get_element_ptr_dynamic(raw, pkt2, &[one64], i64_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = buf_blk.append_operation(llvm::store(
            raw,
            z64,
            s1,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let sel6 = emit_i64(-6, buf_blk, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::GetCallParam,
            &[sel6, pkt2],
            buf_blk,
            prog_ctx,
            state,
            loc,
        );
        let decoded64 = append_val(
            buf_blk,
            llvm::load(raw, s1, i64_ty, loc, llvm::LoadStoreOptions::new()),
            prog_ctx.fallback_val,
        );
        if *endian == BinaryEndianness::BigEndian || state.target_endianness.is_big_endian() {
            store_by_value_big_endian_formal(
                decoded64,
                local_buf,
                *byte_width,
                buf_blk,
                prog_ctx,
                state,
                loc,
            );
        } else {
            let _ignored = buf_blk.append_operation(llvm::store(
                raw,
                decoded64,
                local_buf,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
        return finish_ok((), state);
    }
    let cap64 = emit_i64(
        i64::from(item_loc.elem_byte_len.max(1)),
        buf_blk,
        prog_ctx,
        state,
        loc,
    );
    let is_smaller = append_val(
        buf_blk,
        arith::cmpi(raw, CmpiPredicate::Ult, got_sz, cap64, loc),
        prog_ctx.fallback_val,
    );
    let copy_n = append_val(
        buf_blk,
        arith::select(is_smaller, got_sz, cap64, loc),
        prog_ctx.fallback_val,
    );
    emit_raw_memcpy(local_buf, arg_ptr, copy_n, buf_blk, prog_ctx, state, loc)
}

/// Materializes an incoming `BY VALUE` call argument into local addressable storage matching `item_loc`.
///
/// # Arguments
///
/// * `arg_pair` - `(arg_ptr, got_sz)` returned by `coblang_rt_get_call_param`.
/// * `param_ord` - Zero-based formal parameter index on active call frame.
/// * `item_loc` - Resolved formal parameter storage entry.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `alloc_by_value_formal_buf`, `store_by_value_decimal_formal` or a downstream fallible operation fails.
fn materialize_by_value_formal<'ctx, 'b, 'e: 'b>(
    arg_pair: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    param_ord: usize,
    item_loc: &ResolvedItemStorage,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let (arg_ptr, got_sz) = arg_pair;
    let raw = state.ctx.raw();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let local_buf = keep_ok(
        alloc_by_value_formal_buf(item_loc, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let has_buf = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Sgt, got_sz, z64, loc),
        prog_ctx.fallback_val,
    );
    let buf_reg = Region::new();
    let buf_blk = buf_reg.append_block(Block::new(&[]));
    keep_unit(
        decode_by_value_buffer_formal(
            (arg_ptr, got_sz, local_buf),
            param_ord,
            item_loc,
            &buf_blk,
            prog_ctx,
            state,
            loc,
        ),
        state,
    );
    let _ignored = buf_blk.append_operation(scf::r#yield(&[], loc));

    let reg_reg = Region::new();
    let reg_blk = reg_reg.append_block(Block::new(&[]));
    let word64 = emit_ptr_to_i64(arg_ptr, &reg_blk, prog_ctx, state, loc);
    match &item_loc.field_spec.desc.ty {
        HirType::BinaryInt {
            byte_width, endian, ..
        } if *endian == BinaryEndianness::BigEndian || state.target_endianness.is_big_endian() => {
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
            let _ignored = reg_blk.append_operation(llvm::store(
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
            keep_unit(
                store_by_value_decimal_formal(
                    word64, local_buf, item_loc, &reg_blk, prog_ctx, state, loc,
                ),
                state,
            );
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
            let _ignored = reg_blk.append_operation(llvm::store(
                raw,
                word64,
                local_buf,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
    }
    let _ignored = reg_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(has_buf, &[], buf_reg, reg_reg, loc));
    finish_ok(local_buf, state)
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
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (arg_ptr, got_sz, word64) = incoming;
    let raw = state.ctx.raw();
    let ptr_int_bits = state.pointer_width.as_u32() * 8;
    let ptr_int_ty: Type<'ctx> = IntegerType::new(raw, ptr_int_bits).into();
    let ptr_sz64 = emit_i64(
        i64::from(state.pointer_width.as_u32()),
        block,
        prog_ctx,
        state,
        loc,
    );
    let is_ref_slot = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, got_sz, ptr_sz64, loc),
        prog_ctx.fallback_val,
    );
    let then_reg = Region::new();
    let tb = then_reg.append_block(Block::new(&[]));
    let deref_w = append_val(
        &tb,
        llvm::load(raw, arg_ptr, ptr_int_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let _ignored = tb.append_operation(llvm::store(
        raw,
        deref_w,
        local_buf,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let _ignored = tb.append_operation(scf::r#yield(&[], loc));
    let else_reg = Region::new();
    let eb = else_reg.append_block(Block::new(&[]));
    let word_ptr_int = if ptr_int_bits == 32 {
        append_val(
            &eb,
            arith::trunci(word64, ptr_int_ty, loc),
            prog_ctx.fallback_val,
        )
    } else {
        word64
    };
    let _ignored = eb.append_operation(llvm::store(
        raw,
        word_ptr_int,
        local_buf,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let _ignored = eb.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(is_ref_slot, &[], then_reg, else_reg, loc));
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
///
/// # Errors
///
/// Returns `CoblangError` if `lower_place_view`, `emit_const_slice` or a downstream fallible operation fails.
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
    let dst_view = lower_place_view_ok(place, &then_blk, prog_ctx, state);
    let (empty_ptr, empty_len) = emit_const_slice(&[], &then_blk, prog_ctx, state, loc);
    let kind_v = emit_i32(
        RuntimeMoveSourceKind::AlphanumericLiteral.to_abi_code(),
        &then_blk,
        prog_ctx,
        state,
        loc,
    );
    let (dst_spec_ptr, dst_spec_len) =
        emit_spec_slice(&dst_view.spec, &then_blk, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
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
    );
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));
    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(has_arg, &[], then_reg, else_reg, loc));
    finish_ok((), state)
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
        let v = lower_place_view_ok(&ret_place, block, prog_ctx, state);
        let (sp_p, sp_l) = if matches!(v.spec.desc.ty, HirType::Pointer | HirType::ProgramPointer) {
            let null_p = append_val(block, llvm::zero(ptr_ty, loc), prog_ctx.fallback_val);
            let z64 = emit_i64(0, block, prog_ctx, state, loc);
            (null_p, z64)
        } else {
            emit_spec_slice(&v.spec, block, prog_ctx, state, loc)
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
            let _ignored = block.append_operation(llvm::store(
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
        );
        let ret_i64 = emit_ptr_to_i64(ret_ptr, block, prog_ctx, state, loc);
        let cval = append_val(
            block,
            arith::trunci(ret_i64, i32_ty, loc),
            prog_ctx.fallback_val,
        );
        let set_op = crate::ops::unwrap_built_op(
            CobolSetReturnCodeOp { code: cval }.build(state.ctx, loc),
            loc,
        );
        let _ignored = block.append_operation(set_op);
    }
    keep_unit(
        rewrite_m11_special_ops_in_block(prog_ctx.entry_block, prog_ctx, state, loc),
        state,
    );
    if has_saved_direct_local_storage(prog_ctx) {
        let _ignored = emit_rt_call(
            RtDispatchTarget::M13RecFrameRestore,
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Latches the runtime active byte length of a `FUNCTION-ID` `RETURNING` item when it contains
/// a dynamic `OCCURS DEPENDING ON` table (`run_fundamental/0030`).
///
/// # Arguments
///
/// * `block` - Target insertion block prior to `CobolGobackOp`.
/// * `prog_ctx` - Active UDF program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if resolving the `RETURNING` view fails.
pub(crate) fn emit_udf_returning_len_sync<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if let Some(ret_id) = prog_ctx.prog.returning_item
        && let Some(ret_place) = make_direct_item_place(ret_id, prog_ctx.prog.span, prog_ctx.prog)
        && (matches!(
            ret_place.effective_ty,
            HirType::Group {
                odo_presence: coblang_hir::DynamicOdoPresence::HasDynamicOdo,
                ..
            }
        ) || ret_place
            .effective_ty
            .static_byte_size_for_target(state.pointer_width)
            == 0)
    {
        let raw = state.ctx.raw();
        let ptr_ty = llvm_ptr_type(state.ctx);
        let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
        let v = lower_place_view_ok(&ret_place, block, prog_ctx, state);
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
        let z64 = emit_i64(0, block, prog_ctx, state, loc);
        for (idx, word) in [vp_i64, v.len_i64, z64, z64].into_iter().enumerate() {
            let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
            let slot = append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, pkt_ptr, &[idx_v], i64_ty, ptr_ty, loc),
                prog_ctx.fallback_val,
            );
            let _ignored = block.append_operation(llvm::store(
                raw,
                word,
                slot,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
        let sel_save = emit_i64(-2, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::GetCallParam,
            &[sel_save, pkt_ptr],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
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

/// Allocates `count` stack elements of `elem_ty` right after `prog_ctx.seed_anchor` in `entry_block`
/// so the resulting `!llvm.ptr` strictly dominates every operation in the function.
///
/// # Arguments
///
/// * `count` - Positive static element count (`>= 1`).
/// * `elem_ty` - Element [`Type`] for `llvm::alloca`.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_entry_seed_alloca<'ctx, 'b: 'e, 'e>(
    count: i64,
    elem_ty: Type<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'e> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let cnt_op = arith::constant(raw, IntegerAttribute::new(i64_ty, count.max(1)).into(), loc);
    prog_ctx
        .entry_block
        .first_operation()
        .map_or(prog_ctx.fallback_val, |mut seed_cur| {
            let cnt_v = insert_after_cursor(
                prog_ctx.entry_block,
                &mut seed_cur,
                cnt_op,
                prog_ctx.fallback_val,
            );
            insert_after_cursor(
                prog_ctx.entry_block,
                &mut seed_cur,
                llvm::alloca(
                    raw,
                    cnt_v,
                    ptr_ty,
                    loc,
                    llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(elem_ty))),
                ),
                prog_ctx.fallback_val,
            )
        })
}

/// Loads the dynamic byte length (`>= 0`) of `ANY LENGTH` item `item_u32` after `anchor`.
///
/// # Arguments
///
/// * `item_u32` - `DataItemId` raw index.
/// * `blk` - Enclosing block.
/// * `anchor` - Mutable insertion cursor.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `build` or a downstream fallible operation fails.
fn insert_any_len_runtime_size<'ctx, 'b, 'e: 'b>(
    item_u32: u32,
    blk: &'b Block<'ctx>,
    anchor: &mut OperationRef<'ctx, 'b>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let gsym = any_len_global_sym(prog_ctx.prog.id.as_u32(), item_u32);
    let fv = crate::ops::unwrap_built_op(
        CobolFieldViewOp {
            storage_sym: &gsym,
            byte_offset: 0,
            byte_len: 8,
            attr: FieldAttrDesc {
                kind_tag: 0,
                digits: 0,
                scale: 0,
            },
        }
        .build(state.ctx, loc),
        loc,
    );
    let gptr = insert_after_cursor(blk, anchor, fv, prog_ctx.fallback_val);
    finish_ok(
        insert_after_cursor(
            blk,
            anchor,
            llvm::load(raw, gptr, i64_ty, loc, llvm::LoadStoreOptions::new()),
            prog_ctx.fallback_val,
        ),
        state,
    )
}

/// Inserts a dynamic byte fill of `dst_slice.0[0..dst_slice.1]` with `fill_byte` right after `anchor`.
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
///
/// # Errors
///
/// Returns `CoblangError` if `build` or a downstream fallible operation fails.
fn insert_dynamic_byte_fill_loop<'ctx, 'b, 'e: 'b>(
    dst_slice: (Value<'ctx, '_>, Value<'ctx, 'b>),
    fill_byte: u8,
    blk: &'b Block<'ctx>,
    anchor: &mut OperationRef<'ctx, 'b>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (dst_ptr, len_i64) = dst_slice;
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let fb_slot = emit_entry_seed_alloca(1, i8_ty, prog_ctx, state, loc);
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
    let _ignored = insert_after_cursor(
        blk,
        anchor,
        llvm::store(raw, fb_val, fb_slot, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let z64 = insert_i64_after(0, blk, anchor, prog_ctx, state, loc);
    let neg_len = insert_after_cursor(
        blk,
        anchor,
        arith::subi(z64, len_i64, loc),
        prog_ctx.fallback_val,
    );
    let fill_op = crate::ops::unwrap_built_op(
        CobolRtDispatchOp {
            target: RtDispatchTarget::RawCopy,
            operands: &[dst_ptr, fb_slot, neg_len],
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = insert_after_cursor(blk, anchor, fill_op, prog_ctx.fallback_val);
    finish_ok((), state)
}

/// Pair of optional `(narg_spec, alpha_spec)` static constant descriptor `(sym_name, byte_len)` handles.
type FixupSpecPair<'a> = (Option<&'a (String, u32)>, Option<&'a (String, u32)>);

/// Emits a deduplicated `StaticConst` field-spec global `sym` for `ty` and returns `(sym, byte_len)`.
///
/// # Arguments
///
/// * `sym` - Global symbol name.
/// * `ty` - Encoded [`HirType`].
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `Err(u32))` when validation, decoding, or execution fails.
fn emit_static_const_spec_once(
    sym: String,
    ty: HirType,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    state: &ModuleLowerState<'_, '_>,
    loc: Location<'_>,
) -> Result<(String, u32)> {
    let spec = make_runtime_field_spec(ty, prog_ctx.prog.formatting);
    let encoded = coblang_rt_core::desc_codec::encode_field_spec(&spec);
    let len_u32 = u32::try_from(encoded.len().max(1)).unwrap_or(1);
    let need_emit = state
        .m11_rules
        .borrow_mut()
        .emitted_markers
        .insert(sym.clone());
    if need_emit {
        let st_op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &sym,
                storage_kind: StorageKind::StaticConst,
                byte_size: len_u32,
                alignment: 1,
                init_bytes: &encoded,
            }
            .build(state.ctx, loc),
            loc,
        );
        let _ignored = state.module.body().append_operation(st_op);
    }
    finish_ok((sym, u32::try_from(encoded.len()).unwrap_or(1)), state)
}

/// Rewrites `ANY LENGTH` fast `cobol.init`/`cobol.move`, elementary `POINTER` `INITIALIZE`,
///
/// `STOP RUN` return-code sync, `SET ENVIRONMENT` stdio rescan, and `NUMBER-OF-CALL-PARAMETERS`
/// `DISPLAY` operations inside `block` (and nested `scf` regions).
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
/// Returns `CoblangError` if `emit_static_const_spec_once` or a downstream fallible operation fails.
fn rewrite_m11_special_ops_in_block<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (any_map, ptr_set, narg_set) = {
        let r = state.m11_rules.borrow();
        (
            r.any_len_ssa_ptrs.clone(),
            r.pointer_ssa_ptrs.clone(),
            r.narg_ssa_ptrs.clone(),
        )
    };
    let alpha_spec_sym_len = if any_map.is_empty() {
        None
    } else {
        let sym = format!("__cobol_anynum_alpha_spec_{}", prog_ctx.prog.id.as_u32());
        Some(keep_ok(
            emit_static_const_spec_once(
                sym,
                HirType::Alphanumeric {
                    byte_len: 1,
                    justified: coblang_hir::JustifiedSpec::Left,
                },
                prog_ctx,
                state,
                loc,
            ),
            (String::new(), 0),
            state,
        ))
    };
    let narg_spec_sym_len = if narg_set.is_empty() {
        None
    } else {
        let stem: String = prog_ctx
            .canon_sym
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let sym = format!("__cobol_narg_spec_{stem}_{}", prog_ctx.prog.id.as_u32());
        Some(keep_ok(
            emit_static_const_spec_once(
                sym,
                HirType::BinaryInt {
                    byte_width: 4,
                    digits: DigitCount::try_new(9).unwrap_or(DigitCount::ONE),
                    scale: ScaleFactor::ZERO,
                    sign: Signedness::Signed,
                    endian: BinaryEndianness::Native,
                    trunc: TruncationPolicy::TruncateToPic,
                },
                prog_ctx,
                state,
                loc,
            ),
            (String::new(), 0),
            state,
        ))
    };
    visit_and_rewrite_block_ops(
        block,
        (&any_map, &ptr_set, &narg_set),
        (narg_spec_sym_len.as_ref(), alpha_spec_sym_len.as_ref()),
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
/// * `spec_infos` - `(narg_spec_info, alpha_spec_info)` descriptor symbols.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `visit_and_rewrite_block_ops`, `apply_single_op_m11_fixup` or a downstream fallible operation fails.
fn visit_and_rewrite_block_ops<'ctx, 'b, 'e: 'b>(
    cur_blk: &'b Block<'ctx>,
    tables: (
        &std::collections::BTreeMap<usize, u32>,
        &std::collections::BTreeSet<usize>,
        &std::collections::BTreeSet<usize>,
    ),
    spec_infos: FixupSpecPair<'_>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let mut scan_op = cur_blk.first_operation();
    while let Some(op) = scan_op {
        let next = op.next_in_block();
        for reg in (0..op.region_count()).filter_map(|i| op.region(i).ok()) {
            let mut blk_opt = reg.first_block();
            while let Some(sub_blk) = blk_opt {
                keep_unit(
                    visit_and_rewrite_block_ops(&sub_blk, tables, spec_infos, prog_ctx, state, loc),
                    state,
                );
                blk_opt = sub_blk.next_in_region();
            }
        }
        keep_unit(
            apply_single_op_m11_fixup(cur_blk, op, tables, spec_infos, prog_ctx, state, loc),
            state,
        );
        scan_op = next;
    }
    let (any_map, _, narg_set) = tables;
    if spec_infos.0.is_some() || !any_map.is_empty() {
        let mut rules = state.m11_rules.borrow_mut();
        while drop_one_unpatched_disp(
            cur_blk.first_operation_mut(),
            spec_infos.0.is_some(),
            narg_set,
            any_map,
            &mut rules.patched_ops,
        ) {}
    }
    finish_ok((), state)
}

/// Removes at most one unpatched `DispPushField` or `DispPushRaw` operation referencing `narg_set`
/// or `any_map`, evicting its address from `patched_ops` prior to destruction, and returning `true`
/// if removed.
///
/// # Arguments
///
/// * `cur` - Current mutable operation cursor.
/// * `drop_narg` - Whether `narg_spec_info` was active.
/// * `narg_set` - Recorded `NUMBER-OF-CALL-PARAMETERS` SSA pointer keys.
/// * `any_map` - Recorded `ANY LENGTH` SSA pointer keys.
/// * `patched_ops` - Live patched-operation tracker evicted before removing `cur`.
fn drop_one_unpatched_disp(
    cur: Option<melior::ir::operation::OperationRefMut<'_, '_>>,
    drop_narg: bool,
    narg_set: &std::collections::BTreeSet<usize>,
    any_map: &std::collections::BTreeMap<usize, u32>,
    patched_ops: &mut PatchedOpSet,
) -> bool {
    let Some(mut op) = cur else {
        return false;
    };
    let should_drop = {
        let name_id = op.name();
        let is_rt = name_id.as_string_ref().as_str() == Ok("cobol.rt_dispatch");
        let callee_opt = if is_rt {
            op.attribute("callee")
                .ok()
                .and_then(|a| StringAttribute::try_from(a).ok())
                .map(|sa| sa.value().to_owned())
        } else {
            None
        };
        let is_push_field =
            callee_opt.as_deref() == Some(RtDispatchTarget::DispPushField.symbol_name());
        let is_push_raw =
            callee_opt.as_deref() == Some(RtDispatchTarget::DispPushRaw.symbol_name());
        let drop_for_narg = is_push_field
            && drop_narg
            && !op.has_attribute("m11_narg_fixed")
            && op
                .operand(0)
                .is_ok_and(|p0| narg_set.contains(&(p0.to_raw().ptr as usize)));
        let drop_for_any = (is_push_field || is_push_raw)
            && !op.has_attribute("m11_any_fixed")
            && op
                .operand(0)
                .is_ok_and(|p0| any_map.contains_key(&(p0.to_raw().ptr as usize)));
        drop_for_narg || drop_for_any
    };
    if should_drop {
        patched_ops.evict_and_remove(op);
        true
    } else {
        drop_one_unpatched_disp(
            op.next_in_block_mut(),
            drop_narg,
            narg_set,
            any_map,
            patched_ops,
        )
    }
}

/// Returns operand `idx` of `op` (or `fallback` when out of bounds).
///
/// # Arguments
///
/// * `op` - Inspected MLIR operation.
/// * `idx` - Zero-based operand index.
/// * `fallback` - Fallback SSA value.
fn op_operand_or<'ctx, 'b>(
    op: OperationRef<'ctx, 'b>,
    idx: usize,
    fallback: Value<'ctx, 'b>,
) -> Value<'ctx, 'b> {
    op.operand(idx).unwrap_or(fallback)
}

/// Inserts `RETURN-CODE` synchronization (selector `-9`) right before a `cobol.stop_run` op.
///
/// # Arguments
///
/// * `cur_blk` - Enclosing block.
/// * `op` - Target `cobol.stop_run` operation.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn fixup_m11_stop_run_op<'ctx, 'b, 'e: 'b>(
    cur_blk: &'b Block<'ctx>,
    op: OperationRef<'ctx, 'b>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let fb_v = prog_ctx.fallback_val;
    let st_val = op_operand_or(op, 0, fb_v);
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let sel9 = arith::constant(raw, IntegerAttribute::new(i64_ty, -9).into(), loc);
    let sel9_ref = cur_blk.insert_operation_before(op, sel9);
    let sel9_v: Value<'ctx, 'b> = sel9_ref.result(0).map_or(fb_v, Into::into);
    let ext_op = arith::extsi(st_val, i64_ty, loc);
    let ext_ref = cur_blk.insert_operation_before(op, ext_op);
    let ext_v: Value<'ctx, 'b> = ext_ref.result(0).map_or(fb_v, Into::into);
    let i2p_op = crate::ops::unwrap_built_op(
        OperationBuilder::new("llvm.inttoptr", loc)
            .add_operands(&[ext_v])
            .add_results(&[llvm_ptr_type(state.ctx)])
            .build(),
        loc,
    );
    let p_ref = cur_blk.insert_operation_before(op, i2p_op);
    let p_v: Value<'ctx, 'b> = p_ref.result(0).map_or(fb_v, Into::into);
    let sync_rc = crate::ops::unwrap_built_op(
        CobolRtDispatchOp {
            target: RtDispatchTarget::GetCallParam,
            operands: &[sel9_v, p_v],
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = cur_blk.insert_operation_before(op, sync_rc);
}

/// Inserts a `CobolFieldViewOp` and `i64` byte-length constant after `cursor` for `spec_info`.
///
/// # Arguments
///
/// * `spec_info` - Optional `(storage_sym, byte_len)` static field descriptor symbol.
/// * `cur_blk` - Enclosing block.
/// * `cursor` - Mutable insertion cursor updated in place.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn insert_spec_field_view_after<'ctx, 'b, 'e: 'b>(
    spec_info: Option<&(String, u32)>,
    cur_blk: &'b Block<'ctx>,
    cursor: &mut OperationRef<'ctx, 'b>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (sym, len) = spec_info.map_or(("", 1), |(s, l)| (s.as_str(), *l));
    let fv = crate::ops::unwrap_built_op(
        CobolFieldViewOp {
            storage_sym: sym,
            byte_offset: 0,
            byte_len: len.max(1),
            attr: FieldAttrDesc {
                kind_tag: 0,
                digits: 0,
                scale: 0,
            },
        }
        .build(state.ctx, loc),
        loc,
    );
    let sp_p = insert_after_cursor(cur_blk, cursor, fv, prog_ctx.fallback_val);
    let sp_l = insert_i64_after(i64::from(len), cur_blk, cursor, prog_ctx, state, loc);
    (sp_p, sp_l)
}

/// Rewrites `DispPushField` operations referencing `NUMBER-OF-CALL-PARAMETERS` or `ANY LENGTH` items.
///
/// # Arguments
///
/// * `cur_blk` - Enclosing block.
/// * `op` - Inspected `DispPushField` operation.
/// * `disp_tables` - `(any_len_ssa_ptrs, narg_ssa_ptrs)` lookup tables.
/// * `spec_infos` - `(narg_spec_info, alpha_spec_info)` descriptor symbols.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn fixup_m11_disp_push_field_op<'ctx, 'b, 'e: 'b>(
    cur_blk: &'b Block<'ctx>,
    op: OperationRef<'ctx, 'b>,
    disp_tables: (
        &std::collections::BTreeMap<usize, u32>,
        &std::collections::BTreeSet<usize>,
    ),
    spec_infos: FixupSpecPair<'_>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (any_map, narg_set) = disp_tables;
    let (narg_spec_info, alpha_spec_info) = spec_infos;
    let fb_v = prog_ctx.fallback_val;
    let p0 = op_operand_or(op, 0, fb_v);
    let p0_key = p0.to_raw().ptr as usize;
    let mut cursor = op;
    if !op.has_attribute("m11_narg_fixed") && narg_set.contains(&p0_key) {
        let p1 = op_operand_or(op, 1, fb_v);
        let (sp_p, sp_l) = insert_spec_field_view_after(
            narg_spec_info,
            cur_blk,
            &mut cursor,
            prog_ctx,
            state,
            loc,
        );
        let mut new_disp = crate::ops::unwrap_built_op(
            CobolRtDispatchOp {
                target: RtDispatchTarget::DispPushField,
                operands: &[p0, p1, sp_p, sp_l],
            }
            .build(state.ctx, loc),
            loc,
        );
        new_disp.set_attribute(
            "m11_narg_fixed",
            IntegerAttribute::new(IntegerType::new(state.ctx.raw(), 1).into(), 1).into(),
        );
        let _ignored = insert_after_cursor(cur_blk, &mut cursor, new_disp, fb_v);
    } else if !op.has_attribute("m11_any_fixed")
        && let Some(&item_u32) = any_map.get(&p0_key)
    {
        let p2 = op_operand_or(op, 2, fb_v);
        let p3 = op_operand_or(op, 3, fb_v);
        let dyn_len = keep_ok(
            insert_any_len_runtime_size(item_u32, cur_blk, &mut cursor, prog_ctx, state, loc),
            prog_ctx.fallback_val,
            state,
        );
        let is_any_numeric = prog_ctx
            .prog
            .data_items
            .get(item_u32 as usize)
            .is_some_and(|di| matches!(di.ty.category(), DataCategory::Numeric));
        let (eff_p2, eff_p3) = if is_any_numeric {
            insert_spec_field_view_after(
                alpha_spec_info,
                cur_blk,
                &mut cursor,
                prog_ctx,
                state,
                loc,
            )
        } else {
            (p2, p3)
        };
        let mut new_disp = crate::ops::unwrap_built_op(
            CobolRtDispatchOp {
                target: RtDispatchTarget::DispPushField,
                operands: &[p0, dyn_len, eff_p2, eff_p3],
            }
            .build(state.ctx, loc),
            loc,
        );
        new_disp.set_attribute(
            "m11_any_fixed",
            IntegerAttribute::new(IntegerType::new(state.ctx.raw(), 1).into(), 1).into(),
        );
        let _ignored = insert_after_cursor(cur_blk, &mut cursor, new_disp, fb_v);
    }
}

/// Applies M11 post-lowering fixups to a `cobol.rt_dispatch` operation.
///
/// # Arguments
///
/// * `cur_blk` - Enclosing block.
/// * `op` - Inspected `cobol.rt_dispatch` operation.
/// * `tables` - `(any_len_ssa_ptrs, pointer_ssa_ptrs, narg_ssa_ptrs)` lookup tables.
/// * `spec_infos` - `(narg_spec_info, alpha_spec_info)` descriptor symbols.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn fixup_m11_rt_dispatch_op<'ctx, 'b, 'e: 'b>(
    cur_blk: &'b Block<'ctx>,
    op: OperationRef<'ctx, 'b>,
    tables: (
        &std::collections::BTreeMap<usize, u32>,
        &std::collections::BTreeSet<usize>,
        &std::collections::BTreeSet<usize>,
    ),
    spec_infos: FixupSpecPair<'_>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (any_map, ptr_set, narg_set) = tables;
    let fb_v = prog_ctx.fallback_val;
    let mut cursor = op;
    let callee_s = op
        .attribute("callee")
        .ok()
        .and_then(|a| StringAttribute::try_from(a).ok())
        .map_or("", |sa| sa.value());
    let p0 = op_operand_or(op, 0, fb_v);
    let p0_key = p0.to_raw().ptr as usize;
    if callee_s == RtDispatchTarget::DispFlushEnv.symbol_name()
        || callee_s == RtDispatchTarget::FileRead.symbol_name()
    {
        let sel5 = insert_i64_after(-5, cur_blk, &mut cursor, prog_ctx, state, loc);
        let z64 = insert_i64_after(0, cur_blk, &mut cursor, prog_ctx, state, loc);
        let i2p_op = crate::ops::unwrap_built_op(
            OperationBuilder::new("llvm.inttoptr", loc)
                .add_operands(&[z64])
                .add_results(&[llvm_ptr_type(state.ctx)])
                .build(),
            loc,
        );
        let null_p = insert_after_cursor(cur_blk, &mut cursor, i2p_op, fb_v);
        let rescan = crate::ops::unwrap_built_op(
            CobolRtDispatchOp {
                target: RtDispatchTarget::GetCallParam,
                operands: &[sel5, null_p],
            }
            .build(state.ctx, loc),
            loc,
        );
        let _ignored = insert_after_cursor(cur_blk, &mut cursor, rescan, fb_v);
    } else if callee_s == RtDispatchTarget::DispPushRaw.symbol_name()
        && !op.has_attribute("m11_any_fixed")
        && let Some(&item_u32) = any_map.get(&p0_key)
    {
        let dyn_len = keep_ok(
            insert_any_len_runtime_size(item_u32, cur_blk, &mut cursor, prog_ctx, state, loc),
            prog_ctx.fallback_val,
            state,
        );
        let mut new_raw = crate::ops::unwrap_built_op(
            CobolRtDispatchOp {
                target: RtDispatchTarget::DispPushRaw,
                operands: &[p0, dyn_len],
            }
            .build(state.ctx, loc),
            loc,
        );
        new_raw.set_attribute(
            "m11_any_fixed",
            IntegerAttribute::new(IntegerType::new(state.ctx.raw(), 1).into(), 1).into(),
        );
        let _ignored = insert_after_cursor(cur_blk, &mut cursor, new_raw, fb_v);
    } else if callee_s == RtDispatchTarget::DispPushField.symbol_name() {
        fixup_m11_disp_push_field_op(
            cur_blk,
            op,
            (any_map, narg_set),
            spec_infos,
            prog_ctx,
            state,
            loc,
        );
    } else if callee_s == RtDispatchTarget::InitExec.symbol_name() && ptr_set.contains(&p0_key) {
        let z64 = insert_i64_after(0, cur_blk, &mut cursor, prog_ctx, state, loc);
        let _ignored = insert_after_cursor(
            cur_blk,
            &mut cursor,
            llvm::store(state.ctx.raw(), z64, p0, loc, llvm::LoadStoreOptions::new()),
            fb_v,
        );
    }
}

/// Inserts runtime-sized space fill and byte copy after a `cobol.move` involving `ANY LENGTH` operands.
///
/// # Arguments
///
/// * `cur_blk` - Enclosing block.
/// * `op` - Inspected `cobol.move` operation.
/// * `any_map` - Recorded `ANY LENGTH` SSA pointer keys.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn fixup_m11_any_len_move_op<'ctx, 'b, 'e: 'b>(
    cur_blk: &'b Block<'ctx>,
    op: OperationRef<'ctx, 'b>,
    any_map: &std::collections::BTreeMap<usize, u32>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let fb_v = prog_ctx.fallback_val;
    let mut cursor = op;
    let src_v = op_operand_or(op, 0, fb_v);
    let dst_v = op_operand_or(op, 1, fb_v);
    let src_slot = any_map.get(&(src_v.to_raw().ptr as usize)).copied();
    let dst_slot = any_map.get(&(dst_v.to_raw().ptr as usize)).copied();
    if src_slot.is_some() || dst_slot.is_some() {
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
            keep_ok(
                insert_any_len_runtime_size(si, cur_blk, &mut cursor, prog_ctx, state, loc),
                prog_ctx.fallback_val,
                state,
            )
        } else {
            insert_i64_after(static_s, cur_blk, &mut cursor, prog_ctx, state, loc)
        };
        let d_len = if let Some(di) = dst_slot {
            keep_ok(
                insert_any_len_runtime_size(di, cur_blk, &mut cursor, prog_ctx, state, loc),
                prog_ctx.fallback_val,
                state,
            )
        } else {
            insert_i64_after(static_d, cur_blk, &mut cursor, prog_ctx, state, loc)
        };
        keep_unit(
            insert_dynamic_byte_fill_loop(
                (dst_v, d_len),
                b' ',
                cur_blk,
                &mut cursor,
                prog_ctx,
                state,
                loc,
            ),
            state,
        );
        let lt = insert_after_cursor(
            cur_blk,
            &mut cursor,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Ult, s_len, d_len, loc),
            fb_v,
        );
        let copy_n = insert_after_cursor(
            cur_blk,
            &mut cursor,
            arith::select(lt, s_len, d_len, loc),
            fb_v,
        );
        let raw_cp = crate::ops::unwrap_built_op(
            CobolRtDispatchOp {
                target: RtDispatchTarget::RawCopy,
                operands: &[dst_v, src_v, copy_n],
            }
            .build(state.ctx, loc),
            loc,
        );
        let _ignored = insert_after_cursor(cur_blk, &mut cursor, raw_cp, fb_v);
    }
}

/// Applies M11 post-lowering fixup right after `op` inside `cur_blk` when matched.
///
/// # Arguments
///
/// * `cur_blk` - Enclosing block.
/// * `op` - Inspected immutable `OperationRef`.
/// * `tables` - `(any_len_ssa_ptrs, pointer_ssa_ptrs, narg_ssa_ptrs)` lookup tables.
/// * `spec_infos` - `(narg_spec_info, alpha_spec_info)`.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `build`, `insert_any_len_runtime_size` or a downstream fallible operation fails.
fn apply_single_op_m11_fixup<'ctx, 'b, 'e: 'b>(
    cur_blk: &'b Block<'ctx>,
    op: OperationRef<'ctx, 'b>,
    tables: (
        &std::collections::BTreeMap<usize, u32>,
        &std::collections::BTreeSet<usize>,
        &std::collections::BTreeSet<usize>,
    ),
    spec_infos: FixupSpecPair<'_>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let already_patched = !state.m11_rules.borrow_mut().patched_ops.mark_if_new(&op);
    if already_patched {
        return Ok(());
    }
    let any_map = tables.0;
    let fb_v = prog_ctx.fallback_val;
    let name_id = op.name();
    let op_name = name_id.as_string_ref().as_str().unwrap_or("");
    let mut cursor = op;
    if op_name == "cobol.stop_run" {
        fixup_m11_stop_run_op(cur_blk, op, prog_ctx, state, loc);
        return Ok(());
    }
    if op_name == "cobol.rt_dispatch" {
        fixup_m11_rt_dispatch_op(cur_blk, op, tables, spec_infos, prog_ctx, state, loc);
    } else if op_name == "cobol.init"
        && let dst_v = op_operand_or(op, 0, fb_v)
        && let Some(&slot_idx) = any_map.get(&(dst_v.to_raw().ptr as usize))
    {
        let fb = op
            .attribute("fill_byte")
            .ok()
            .and_then(|a| IntegerAttribute::try_from(a).ok())
            .and_then(|ia| u8::try_from(ia.value()).ok())
            .unwrap_or(b' ');
        let dyn_len = keep_ok(
            insert_any_len_runtime_size(slot_idx, cur_blk, &mut cursor, prog_ctx, state, loc),
            prog_ctx.fallback_val,
            state,
        );
        keep_unit(
            insert_dynamic_byte_fill_loop(
                (dst_v, dyn_len),
                fb,
                cur_blk,
                &mut cursor,
                prog_ctx,
                state,
                loc,
            ),
            state,
        );
    } else if op_name == "cobol.move" {
        fixup_m11_any_len_move_op(cur_blk, op, any_map, prog_ctx, state, loc);
    }
    finish_ok((), state)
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
    state: &ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let loc = state.loc_or_unknown(span);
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
    );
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
    finish_ok(
        append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, addr, z64, loc),
            prog_ctx.fallback_val,
        ),
        state,
    )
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
    let loc = state.loc_or_unknown(span);
    for tgt in targets {
        let (ptr, len) = match tgt {
            HirExpr::Const { value, .. } => {
                let bytes = const_to_display_bytes(value, state.interner);
                emit_const_slice(&bytes, block, prog_ctx, state, loc)
            }
            HirExpr::Place(pl) => {
                let v = lower_place_view_ok(pl, block, prog_ctx, state);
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
        let (file_path, line_no) =
            crate::lower_from_hir::resolve_span_or_unknown(span, state.source_map);
        let mut loc_nul = format!("{file_path}:{line_no}").into_bytes();
        loc_nul.push(0);
        let (loc_ptr, _) = emit_const_slice(&loc_nul, block, prog_ctx, state, loc);
        let sel_loc = emit_i64(-4, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::GetCallParam,
            &[sel_loc, loc_ptr],
            block,
            prog_ctx,
            state,
            loc,
        );
        let _ignored = emit_rt_call(
            RtDispatchTarget::CancelBySlice,
            &<[_; 2]>::from((ptr, len)),
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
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
    let loc = state.loc_or_unknown(spec.span);
    let caller_orig = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("MAIN");
    let caller_tag = if prog_ctx.has_ec_tracking {
        let (file_path, line_no) =
            crate::lower_from_hir::resolve_span_or_unknown(spec.span, state.source_map);
        format!(
            "{caller_orig}\t{file_path}:{line_no}\t{}",
            prog_ctx.active_proc_label.as_deref().unwrap_or("")
        )
    } else {
        caller_orig.to_owned()
    };
    let mut caller_nul = Vec::with_capacity(caller_tag.len() + 1);
    caller_nul.extend_from_slice(caller_tag.as_bytes());
    caller_nul.push(0);
    let (caller_cstr, _) = emit_const_slice(&caller_nul, block, prog_ctx, state, loc);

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
    let _ignored = block.append_operation(llvm::store(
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
    if prog_ctx.has_ec_tracking {
        crate::lower_m13::emit_arm_stmt_location("CALL", spec.span, block, prog_ctx, state, loc);
    }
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
    );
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
///
/// # Errors
///
/// Returns `CoblangError` if `build`, `emit_const_slice` or a downstream fallible operation fails.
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
        let get_op = crate::ops::unwrap_built_op(CobolGetReturnCodeOp.build(state.ctx, loc), loc);
        Some(append_val(block, get_op, prog_ctx.fallback_val))
    };
    let mut target_nul = Vec::with_capacity(target_orig.len() + 1);
    target_nul.extend_from_slice(target_orig.as_bytes());
    target_nul.push(0);
    let (target_cstr, _) = emit_const_slice(&target_nul, block, prog_ctx, state, loc);
    let saved_rc = emit_rt_call(
        RtDispatchTarget::PushCallFrame,
        &[caller_cstr, target_cstr, argc_v, meta_ptr],
        block,
        prog_ctx,
        state,
        loc,
    );
    let call_op = crate::ops::unwrap_built_op(
        CobolCallOp {
            dispatch: CallDispatchKind::StaticSymbol,
            callee: canon_sym,
            args: &[],
            exception_branches: ExceptionBranches::None,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = block.append_operation(call_op);
    let pres_v = emit_i32(preserve_rc, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::PopCallFrame,
        &[saved_rc, pres_v],
        block,
        prog_ctx,
        state,
        loc,
    );
    let get_after = crate::ops::unwrap_built_op(CobolGetReturnCodeOp.build(state.ctx, loc), loc);
    let callee_rc = append_val(block, get_after, prog_ctx.fallback_val);
    if let Some(prev_rc) = saved_mod_rc {
        let restore_op = crate::ops::unwrap_built_op(
            CobolSetReturnCodeOp { code: prev_rc }.build(state.ctx, loc),
            loc,
        );
        let _ignored = block.append_operation(restore_op);
    }
    keep_unit(
        store_call_returning(&spec.returning, callee_rc, block, prog_ctx, state, loc),
        state,
    );
    for st in &spec.not_on_exception {
        lower_stmt_ok(st, block, prog_ctx, state);
    }
    finish_ok((), state)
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
pub(crate) enum InModuleCallResolution {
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
pub(crate) fn resolve_in_module_callee(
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
    let caller_sym = prog_ctx.canon_sym.as_str();
    let rules = state.m11_rules.borrow();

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
            if is_in_module_target_callable(&rules, state, caller_sym, cand_canon) {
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
        if is_in_module_target_callable(&rules, state, caller_sym, canon) {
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
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>))` when validation, decoding, or execution fails.
pub(crate) fn lower_dynamic_call_target<'ctx, 'b, 'e: 'b>(
    callee: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    match callee {
        HirExpr::Const { value, .. } => {
            let bytes = const_to_display_bytes(value, state.interner);
            Ok(emit_const_slice(&bytes, block, prog_ctx, state, loc))
        }
        HirExpr::Place(pl) => {
            let v = lower_place_view_ok(pl, block, prog_ctx, state);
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
                finish_ok((v.ptr, v.len_i64), state)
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
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>))` when validation, decoding, or execution fails.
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
    let arr_ptr = emit_entry_seed_alloca(argc_i64.saturating_mul(2), i64_ty, prog_ctx, state, loc);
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
        let _ignored =
            block.append_operation(llvm::store(raw, pw, p0, loc, llvm::LoadStoreOptions::new()));
        let _ignored =
            block.append_operation(llvm::store(raw, mw, p1, loc, llvm::LoadStoreOptions::new()));
    }
    let argc_v = emit_i64(argc_i64, block, prog_ctx, state, loc);
    finish_ok((argc_v, arr_ptr), state)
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
    use coblang_hir::JustifiedSpec;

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
        other => classify_numeric_explicit_attr(other),
    }
}

/// Extracts [`RawExplicitAttrTuple`] for numeric and edited [`HirType`] variants.
///
/// # Arguments
///
/// * `ty` - Numeric or fallback [`HirType`].
#[must_use]
fn classify_numeric_explicit_attr(ty: &HirType) -> RawExplicitAttrTuple {
    use coblang_hir::NumericSignSpec;

    match ty {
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

/// Whether a `BY VALUE` call parameter passes a direct machine scalar or a temporary copy buffer pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ByValCopyMode {
    /// Direct pointer/scalar word (no temporary copy pointer bit).
    DirectWord,
    /// Temporary copy buffer pointer passed in the call argument slot (`bit 57`).
    CopyBufferPtr,
}

/// Packs upper 32 attribute bits (`META_EXPLICIT_ATTR_BIT`) for [`HirType`] and `const_kind`.
///
/// # Arguments
///
/// * `ty` - Parameter [`HirType`].
/// * `is_group_item` - Whether the source place is a group item (`!children.is_empty()`).
/// * `const_kind` - `0` = `BY REFERENCE`, `1` = `LITERAL`, `2` = `BY VALUE`, `3` = `BY CONTENT`.
/// * `by_val_mode` - Whether `BY VALUE` passes a temporary copy buffer pointer in `pw`.
#[must_use]
fn pack_explicit_attr_hi_bits(
    ty: &HirType,
    is_group_item: bool,
    const_kind: u8,
    by_val_mode: ByValCopyMode,
) -> u64 {
    let by_val_copy_ptr = matches!(by_val_mode, ByValCopyMode::CopyBufferPtr);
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
    state: &ModuleLowerState<'_, 'ctx>,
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

/// Returns `true` when `item_id` or any descendant group member has an `OCCURS DEPENDING ON` clause.
///
/// # Arguments
///
/// * `item_id` - Root or group [`DataItemId`].
/// * `items` - Program data-item arena.
#[must_use]
pub(crate) fn place_has_dynamic_odo(
    item_id: DataItemId,
    items: &[coblang_hir::HirDataItem],
) -> bool {
    let Some(it) = items.get(item_id.as_u32() as usize) else {
        return false;
    };
    if matches!(
        it.ty,
        HirType::Group {
            odo_presence: coblang_hir::DynamicOdoPresence::HasDynamicOdo,
            ..
        }
    ) {
        return true;
    }
    it.children.iter().any(|&cid| {
        items.get(cid.as_u32() as usize).is_some_and(|ch| {
            ch.dimensions.iter().any(|d| d.depending_on.is_some())
                || place_has_dynamic_odo(cid, items)
        })
    })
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

/// Materializes a target-sized `CobField` (`12` bytes on `ILP32`, `24` bytes on `LP64`) on the entry stack frame.
///
/// # Arguments
///
/// * `size_v` - `i64` byte size word.
/// * `data_ptr` - `!llvm.ptr` data buffer pointer.
/// * `attr_ptr` - `!llvm.ptr` `CobFieldAttr` pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_stack_cob_field<'ctx, 'b, 'e: 'b>(
    size_v: Value<'ctx, 'b>,
    data_ptr: Value<'ctx, 'b>,
    attr_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'e> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let words64 = [
        size_v,
        emit_ptr_to_i64(data_ptr, block, prog_ctx, state, loc),
        emit_ptr_to_i64(attr_ptr, block, prog_ctx, state, loc),
    ];
    if state.pointer_width == coblang_common::PointerByteWidth::Bytes4 {
        let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
        let fld_ptr = emit_entry_seed_alloca(3, i32_ty, prog_ctx, state, loc);
        for (idx, w64) in words64.into_iter().enumerate() {
            let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
            let w32 = append_val(
                block,
                arith::trunci(w64, i32_ty, loc),
                prog_ctx.fallback_val,
            );
            let slot = append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, fld_ptr, &[idx_v], i32_ty, ptr_ty, loc),
                prog_ctx.fallback_val,
            );
            let _ignored = block.append_operation(llvm::store(
                raw,
                w32,
                slot,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
        return fld_ptr;
    }
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let fld_ptr = emit_entry_seed_alloca(3, i64_ty, prog_ctx, state, loc);
    for (idx, w) in words64.into_iter().enumerate() {
        let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
        let slot = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, fld_ptr, &[idx_v], i64_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            w,
            slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    fld_ptr
}

/// Common SSA pointers, record bounds, and organization flags for an `FD` `X"91"` bridge descriptor.
struct FdX91BridgeCommon<'ctx, 'b> {
    /// Two-byte `FILE STATUS` storage pointer.
    status_ptr: Value<'ctx, 'b>,
    /// Encoded file connector `(spec_ptr, spec_len)` slice.
    spec_slice: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    /// Dynamic `ASSIGN` `(ptr, len)` slice.
    dyn_assign: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    /// NUL-terminated `SELECT` name pointer.
    sel_ptr: Value<'ctx, 'b>,
    /// Stack `CobField` pointer for the `ASSIGN` target.
    assign_fld_ptr: Value<'ctx, 'b>,
    /// Stack `CobField` pointer for the `FD` record area.
    rec_fld_ptr: Value<'ctx, 'b>,
    /// `(min_record_bytes, max_record_bytes)` `i64` SSA pair.
    rec_bounds: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    /// Zero `i64` SSA constant.
    z64: Value<'ctx, 'b>,
    /// Encoded `(org_code, acc_code, opt_word)` file mode tuple.
    mode_codes: (u64, u64, u64),
    /// `1` when `fc.organization` is `LineSequential`, else `0`.
    is_line_seq: i64,
}

/// Encodes `(org_code, acc_code, opt_word)` and `is_line_seq` ABI flags for `fc`.
///
/// # Arguments
///
/// * `fc` - Target `HirFileConnector`.
fn encode_fd_x91_mode_codes(fc: &coblang_hir::HirFileConnector) -> ((u64, u64, u64), i64) {
    let org_code: u64 = match fc.organization {
        coblang_hir::HirFileOrganization::Sequential => 0,
        coblang_hir::HirFileOrganization::LineSequential => 1,
        coblang_hir::HirFileOrganization::Relative => 2,
        coblang_hir::HirFileOrganization::Indexed => 3,
    };
    let acc_code: u64 = match fc.access_mode {
        coblang_hir::HirFileAccessMode::Sequential => 1,
        coblang_hir::HirFileAccessMode::Random => 2,
        coblang_hir::HirFileAccessMode::Dynamic => 3,
    };
    let opt_word: u64 = u64::from(fc.optionality == coblang_hir::HirFileOptionality::Optional);
    let is_line_seq =
        i64::from(fc.organization == coblang_hir::HirFileOrganization::LineSequential);
    ((org_code, acc_code, opt_word), is_line_seq)
}

/// Evaluates target-independent handles and companion `CobField` descriptors for an `FD` `X"91"` bridge.
///
/// # Arguments
///
/// * `fc` - Target `HirFileConnector`.
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn build_fd_x91_bridge_common<'ctx, 'b, 'e: 'b>(
    fc: &coblang_hir::HirFileConnector,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> FdX91BridgeCommon<'ctx, 'b> {
    let h = crate::lower_m14::emit_connector_handles(fc, span, block, prog_ctx, state, loc);
    let (dyn_ptr, dyn_len) = keep_ok(
        crate::lower_m14::emit_dynamic_assign_slice(fc, span, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();

    let mut sel_nul = state
        .interner
        .resolve_original(fc.name)
        .unwrap_or("FILE")
        .as_bytes()
        .to_vec();
    sel_nul.push(0);
    let (sel_ptr, _) = emit_const_slice(&sel_nul, block, prog_ctx, state, loc);
    let mut alnum_attr = [0_u8; 16];
    alnum_attr[0] = 0x21;
    let (attr_ptr, _) = emit_const_slice(&alnum_attr, block, prog_ctx, state, loc);

    let fallback_assign = emit_entry_seed_alloca(256, i8_ty, prog_ctx, state, loc);
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let cap256 = emit_i64(256, block, prog_ctx, state, loc);
    let has_dyn = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Sgt, dyn_len, z64, loc),
        prog_ctx.fallback_val,
    );
    let eff_assign_ptr = append_val(
        block,
        arith::select(has_dyn, dyn_ptr, fallback_assign, loc),
        prog_ctx.fallback_val,
    );
    let eff_assign_len = append_val(
        block,
        arith::select(has_dyn, dyn_len, cap256, loc),
        prog_ctx.fallback_val,
    );
    let assign_fld_ptr = emit_stack_cob_field(
        eff_assign_len,
        eff_assign_ptr,
        attr_ptr,
        block,
        prog_ctx,
        state,
        loc,
    );
    let rec_max_v = emit_i64(
        i64::from(fc.max_record_bytes.max(1)),
        block,
        prog_ctx,
        state,
        loc,
    );
    let rec_min_v = emit_i64(
        i64::from(fc.min_record_bytes.max(1)),
        block,
        prog_ctx,
        state,
        loc,
    );
    let rec_fld_ptr =
        emit_stack_cob_field(rec_max_v, h.rec_ptr, attr_ptr, block, prog_ctx, state, loc);
    let (mode_codes, is_line_seq) = encode_fd_x91_mode_codes(fc);

    FdX91BridgeCommon {
        status_ptr: h.status_ptr,
        spec_slice: (h.spec_ptr, h.spec_len),
        dyn_assign: (dyn_ptr, dyn_len),
        sel_ptr,
        assign_fld_ptr,
        rec_fld_ptr,
        rec_bounds: (rec_min_v, rec_max_v),
        z64,
        mode_codes,
        is_line_seq,
    }
}

/// Emits the `80`-byte `ILP32` `CobFile` + `CobX91FileBridge` stack descriptor.
///
/// # Arguments
///
/// * `common` - Pre-built `FdX91BridgeCommon` handles.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_fd_x91_bridge_ilp32<'ctx, 'b, 'e: 'b>(
    common: &FdX91BridgeCommon<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let bridge_ptr = emit_entry_seed_alloca(10, i64_ty, prog_ctx, state, loc);
    let (org_code, acc_code, opt_word) = common.mode_codes;
    let flags32: u64 = org_code | (acc_code << 8);
    let words64_for_32 = [
        emit_ptr_to_i64(common.sel_ptr, block, prog_ctx, state, loc),
        emit_ptr_to_i64(common.status_ptr, block, prog_ctx, state, loc),
        emit_ptr_to_i64(common.assign_fld_ptr, block, prog_ctx, state, loc),
        emit_ptr_to_i64(common.rec_fld_ptr, block, prog_ctx, state, loc),
        common.z64,
        common.rec_bounds.0,
        common.rec_bounds.1,
        emit_i64(-1, block, prog_ctx, state, loc),
        emit_i64(flags32.cast_signed(), block, prog_ctx, state, loc),
        emit_i64(opt_word.cast_signed(), block, prog_ctx, state, loc),
        emit_i64(0x4252_4447, block, prog_ctx, state, loc),
        emit_i64(0x5839_3146, block, prog_ctx, state, loc),
        emit_i64(common.is_line_seq, block, prog_ctx, state, loc),
        common.z64,
        emit_ptr_to_i64(common.spec_slice.0, block, prog_ctx, state, loc),
        common.spec_slice.1,
        emit_ptr_to_i64(common.dyn_assign.0, block, prog_ctx, state, loc),
        common.dyn_assign.1,
        emit_ptr_to_i64(common.status_ptr, block, prog_ctx, state, loc),
        common.z64,
    ];
    for (idx, w64) in words64_for_32.into_iter().enumerate() {
        let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
        let w32 = append_val(
            block,
            arith::trunci(w64, i32_ty, loc),
            prog_ctx.fallback_val,
        );
        let slot = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, bridge_ptr, &[idx_v], i32_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            w32,
            slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    let bridge_bytes = emit_i64(80, block, prog_ctx, state, loc);
    let alpha_ty = HirType::Alphanumeric {
        byte_len: 80,
        justified: coblang_hir::JustifiedSpec::Left,
    };
    let hi = pack_explicit_attr_hi_bits(&alpha_ty, true, 0, ByValCopyMode::DirectWord);
    let mw = combine_meta_len_and_hi(bridge_bytes, hi, block, prog_ctx, state, loc);
    (emit_ptr_to_i64(bridge_ptr, block, prog_ctx, state, loc), mw)
}

/// Emits the `128`-byte `LP64` `CobFile` + `CobX91FileBridge` stack descriptor.
///
/// # Arguments
///
/// * `common` - Pre-built `FdX91BridgeCommon` handles.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_fd_x91_bridge_lp64<'ctx, 'b, 'e: 'b>(
    common: &FdX91BridgeCommon<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let (org_code, acc_code, opt_word) = common.mode_codes;
    let fd_and_flags: u64 = 0xFFFF_FFFF_u64 | (org_code << 32) | (acc_code << 40);
    let bridge_ptr = emit_entry_seed_alloca(16, i64_ty, prog_ctx, state, loc);
    let magic = emit_i64(
        0x5839_3146_4252_4447_u64.cast_signed(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let is_ls = emit_i64(common.is_line_seq, block, prog_ctx, state, loc);
    let words = [
        emit_ptr_to_i64(common.sel_ptr, block, prog_ctx, state, loc),
        emit_ptr_to_i64(common.status_ptr, block, prog_ctx, state, loc),
        emit_ptr_to_i64(common.assign_fld_ptr, block, prog_ctx, state, loc),
        emit_ptr_to_i64(common.rec_fld_ptr, block, prog_ctx, state, loc),
        common.z64,
        common.rec_bounds.0,
        common.rec_bounds.1,
        emit_i64(fd_and_flags.cast_signed(), block, prog_ctx, state, loc),
        emit_i64(opt_word.cast_signed(), block, prog_ctx, state, loc),
        magic,
        is_ls,
        emit_ptr_to_i64(common.spec_slice.0, block, prog_ctx, state, loc),
        common.spec_slice.1,
        emit_ptr_to_i64(common.dyn_assign.0, block, prog_ctx, state, loc),
        common.dyn_assign.1,
        emit_ptr_to_i64(common.status_ptr, block, prog_ctx, state, loc),
    ];
    for (idx, w) in words.into_iter().enumerate() {
        let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
        let slot = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, bridge_ptr, &[idx_v], i64_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            w,
            slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    let bridge_bytes = emit_i64(128, block, prog_ctx, state, loc);
    let alpha_ty = HirType::Alphanumeric {
        byte_len: 128,
        justified: coblang_hir::JustifiedSpec::Left,
    };
    let hi = pack_explicit_attr_hi_bits(&alpha_ty, true, 0, ByValCopyMode::DirectWord);
    let mw = combine_meta_len_and_hi(bridge_bytes, hi, block, prog_ctx, state, loc);
    (emit_ptr_to_i64(bridge_ptr, block, prog_ctx, state, loc), mw)
}

/// Materializes a target-ABI `CobFile` + `CobX91FileBridge` (`80` bytes on `ILP32`, `128` bytes on `LP64`)
///
/// descriptor on stack so `CALL ... USING file-name` satisfies both C `cob_file *` routines
/// (`0030_call_using_file_name`) and `X"91"` functions `46`–`49` (`0083`, `0084`).
///
/// # Arguments
///
/// * `fid_idx` - File-connector index in `prog_ctx.prog.files`.
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if dynamic `ASSIGN` slice lowering fails.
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
    let common = build_fd_x91_bridge_common(fc, span, block, prog_ctx, state, loc);
    if state.pointer_width == coblang_common::PointerByteWidth::Bytes4 {
        return Ok(emit_fd_x91_bridge_ilp32(
            &common, block, prog_ctx, state, loc,
        ));
    }
    finish_ok(
        emit_fd_x91_bridge_lp64(&common, block, prog_ctx, state, loc),
        state,
    )
}

/// Resolves the dynamic `ANY LENGTH` byte size when `pl` is an unsubscripted `ANY LENGTH` formal
/// parameter, or returns `default_len` otherwise.
///
/// # Arguments
///
/// * `pl` - Inspected [`HirPlace`].
/// * `default_len` - Static/ODO length SSA value.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if resolving the `ANY LENGTH` global storage pointer fails.
pub(crate) fn effective_place_call_len<'ctx, 'b, 'e: 'b>(
    pl: &HirPlace,
    default_len: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    if !pl.subscripts.is_empty() || pl.refmod.is_some() {
        return Ok(default_len);
    }
    let item_u32 = pl.item.as_u32();
    if !collect_prog_any_length_item_ids(prog_ctx.prog).contains(&item_u32) {
        return Ok(default_len);
    }
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let gsym = any_len_global_sym(prog_ctx.prog.id.as_u32(), item_u32);
    let gptr = emit_storage_ptr(&gsym, 0, 8, block, prog_ctx, state, loc);
    finish_ok(
        append_val(
            block,
            llvm::load(raw, gptr, i64_ty, loc, llvm::LoadStoreOptions::new()),
            prog_ctx.fallback_val,
        ),
        state,
    )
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
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if argument expression, place view, or temporary buffer lowering fails.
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
            let v = lower_place_view_allow_null_ok(pl, block, prog_ctx, state);
            let eff_len = keep_ok(
                effective_place_call_len(pl, v.len_i64, block, prog_ctx, state, loc),
                prog_ctx.fallback_val,
                state,
            );
            let pw = emit_ptr_to_i64(v.ptr, block, prog_ctx, state, loc);
            let hi = pack_explicit_attr_hi_bits(
                &v.spec.desc.ty,
                is_group_place(pl, prog_ctx),
                0,
                ByValCopyMode::DirectWord,
            );
            let mw = combine_meta_len_and_hi(eff_len, hi, block, prog_ctx, state, loc);
            finish_ok((pw, mw), state)
        }
        HirCallArg::ByContent(expr) => lower_by_content_call_arg(expr, block, prog_ctx, state, loc),
        HirCallArg::ByValue(expr) => lower_by_value_call_arg(expr, block, prog_ctx, state, loc),
    }
}

/// Allocates an `(len + 1)`-byte temporary stack buffer and copies `src_slice` with a trailing NUL byte.
///
/// # Arguments
///
/// * `src_slice` - Source `(ptr, len_i64)` byte slice.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn alloc_and_copy_by_content_nul_slice<'ctx, 'b, 'e: 'b>(
    src_slice: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let one64 = emit_i64(1, block, prog_ctx, state, loc);
    let alloc_len = append_val(
        block,
        arith::addi(src_slice.1, one64, loc),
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
    keep_unit(
        emit_memcpy_with_trailing_nul(tmp, src_slice.0, src_slice.1, block, prog_ctx, state, loc),
        state,
    );
    tmp
}

/// Returns `true` when `name` resolves to a string-producing legacy `HirExpr::CallFunction` intrinsic.
///
/// # Arguments
///
/// * `name` - Canonical intrinsic symbol id.
/// * `state` - Module lowering state.
fn is_by_content_str_intrinsic(
    name: coblang_common::SymbolId,
    state: &ModuleLowerState<'_, '_>,
) -> bool {
    state.interner.resolve_canonical(name).is_ok_and(|fn_name| {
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
    })
}

/// Lowers a `BY CONTENT` byte-string literal or synthetic `__COBLANG_FD_ARG__` file-connector bridge.
///
/// # Arguments
///
/// * `raw_b` - Raw literal bytes.
/// * `span` - Literal source span.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `FD` bridge lowering fails.
fn lower_by_content_bytes_const_arg<'ctx, 'b, 'e: 'b>(
    raw_b: &[u8],
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    if let Some(tail) = raw_b.strip_prefix(b"__COBLANG_FD_ARG__\0")
        && let Ok(le4) = <[u8; 4]>::try_from(tail)
    {
        let fid_idx = u32::from_le_bytes(le4) as usize;
        return lower_fd_x91_bridge_arg(fid_idx, span, block, prog_ctx, state, loc);
    }
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let mut nul_b = Vec::with_capacity(raw_b.len() + 1);
    nul_b.extend_from_slice(raw_b);
    nul_b.push(0);
    let (c_ptr, c_len) = emit_const_slice(&nul_b, block, prog_ctx, state, loc);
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
    keep_unit(
        emit_raw_memcpy(tmp, c_ptr, c_len, block, prog_ctx, state, loc),
        state,
    );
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
    let hi = pack_explicit_attr_hi_bits(&alpha_ty, false, 3 | 4, ByValCopyMode::DirectWord);
    let mw = combine_meta_len_and_hi(logical_len, hi, block, prog_ctx, state, loc);
    Ok((emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw))
}

/// Lowers a `BY CONTENT ADDRESS OF place` call argument into `(temp_ptr_word, meta_word)`.
///
/// # Arguments
///
/// * `place` - Target `HirPlace` of `ADDRESS OF`.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn lower_by_content_address_of_arg<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let v = lower_place_view_allow_null_ok(place, block, prog_ctx, state);
    let one64 = emit_i64(1, block, prog_ctx, state, loc);
    let ptr_bytes = emit_i64(
        i64::from(state.pointer_width.as_u32()),
        block,
        prog_ctx,
        state,
        loc,
    );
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
    let _ignored = block.append_operation(llvm::store(
        raw,
        v.ptr,
        tmp,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let hi = pack_explicit_attr_hi_bits(&HirType::Pointer, false, 1 | 4, ByValCopyMode::DirectWord);
    let mw = combine_meta_len_and_hi(ptr_bytes, hi, block, prog_ctx, state, loc);
    (emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw)
}

/// Lowers a numeric or arithmetic `BY CONTENT` expression into a 4-byte binary temporary slot.
///
/// # Arguments
///
/// * `expr` - Numeric or arithmetic `HirExpr`.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if integer expression evaluation fails.
fn lower_by_content_numeric_expr_arg<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let use_be = prog_uses_big_endian_binary(prog_ctx) && !state.target_endianness.is_big_endian();
    let (val32, is_unsigned_len) = if let HirExpr::Const {
        value: HirConstValue::Decimal { text, .. },
        ..
    } = expr
    {
        let (mant, _, _) = parse_decimal_const_mantissa(*text, state);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "Intentional 32-bit modular binary literal representation (`0006` / `0043`)."
        )]
        let raw32 = mant as i32;
        let encoded = if use_be { raw32.swap_bytes() } else { raw32 };
        (emit_i32(encoded, block, prog_ctx, state, loc), false)
    } else {
        let val64 = eval_expr_as_i64(expr, block, prog_ctx, state)?;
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
        (
            encoded,
            matches!(expr, HirExpr::LengthOf(pl) if place_has_dynamic_odo(pl.item, &prog_ctx.prog.data_items)),
        )
    };
    let four64 = emit_i64(4, block, prog_ctx, state, loc);
    let tmp = emit_entry_seed_alloca(4, i8_ty, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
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
    let hi = pack_explicit_attr_hi_bits(&lit_ty, false, 1 | 4, ByValCopyMode::DirectWord);
    let mw = combine_meta_len_and_hi(four64, hi, block, prog_ctx, state, loc);
    finish_ok(
        (emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw),
        state,
    )
}

/// Lowers a `BY CONTENT` `HirPlace` call argument into `(temp_buf_ptr_word, meta_word)`.
///
/// # Arguments
///
/// * `pl` - Source `HirPlace`.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn lower_by_content_place_arg<'ctx, 'b, 'e: 'b>(
    pl: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let v = lower_place_view_ok(pl, block, prog_ctx, state);
    let eff_len = keep_ok(
        effective_place_call_len(pl, v.len_i64, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let tmp = alloc_and_copy_by_content_nul_slice((v.ptr, eff_len), block, prog_ctx, state, loc);
    let hi = pack_explicit_attr_hi_bits(
        &v.spec.desc.ty,
        is_group_place(pl, prog_ctx),
        3,
        ByValCopyMode::DirectWord,
    );
    let mw = combine_meta_len_and_hi(eff_len, hi, block, prog_ctx, state, loc);
    (emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw)
}

/// Lowers a `BY CONTENT` call argument expression into `(temp_buf_ptr_word, byte_len)`.
///
/// # Arguments
///
/// * `expr` - `BY CONTENT` `HirExpr`.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `FD` bridge or numeric expression lowering fails.
fn lower_by_content_call_arg<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let fb = prog_ctx.fallback_val;
    let fb5 = (fb, fb, fb, fb, fb);
    match expr {
        HirExpr::Place(pl) => Ok(lower_by_content_place_arg(pl, block, prog_ctx, state, loc)),
        HirExpr::Const {
            value: HirConstValue::Bytes(raw_b),
            span,
        } => lower_by_content_bytes_const_arg(raw_b, *span, block, prog_ctx, state, loc),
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
        } if is_by_content_str_intrinsic(*name, state) => {
            let (_, ptr, len_i64, _, _) = keep_ok(
                lower_intrinsic_as_move_source(*name, args, *fn_sp, block, prog_ctx, state, loc),
                fb5,
                state,
            );
            let tmp =
                alloc_and_copy_by_content_nul_slice((ptr, len_i64), block, prog_ctx, state, loc);
            let alpha_ty = HirType::Alphanumeric {
                byte_len: 1,
                justified: coblang_hir::JustifiedSpec::Left,
            };
            let hi = pack_explicit_attr_hi_bits(&alpha_ty, false, 3, ByValCopyMode::DirectWord);
            let mw = combine_meta_len_and_hi(len_i64, hi, block, prog_ctx, state, loc);
            Ok((emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw))
        }
        HirExpr::M12Call(c)
            if !matches!(
                c.return_ty.category(),
                DataCategory::Numeric | DataCategory::Index
            ) =>
        {
            let (_, ptr, len_i64, _, _) = keep_ok(
                crate::lower_m12::lower_m12_call_move_source(c, block, prog_ctx, state, loc),
                fb5,
                state,
            );
            let tmp =
                alloc_and_copy_by_content_nul_slice((ptr, len_i64), block, prog_ctx, state, loc);
            let hi = pack_explicit_attr_hi_bits(&c.return_ty, false, 0, ByValCopyMode::DirectWord);
            let mw = combine_meta_len_and_hi(len_i64, hi, block, prog_ctx, state, loc);
            Ok((emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw))
        }
        HirExpr::AddressOf(place) => Ok(lower_by_content_address_of_arg(
            place, block, prog_ctx, state, loc,
        )),
        other => lower_by_content_numeric_expr_arg(other, block, prog_ctx, state, loc),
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
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>))` when validation, decoding, or execution fails.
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
    let v = lower_place_view_ok(pl, block, prog_ctx, state);
    if matches!(v.spec.desc.ty, HirType::Pointer | HirType::ProgramPointer) {
        let p_val = append_val(
            block,
            llvm::load(raw, v.ptr, ptr_ty, loc, llvm::LoadStoreOptions::new()),
            prog_ctx.fallback_val,
        );
        let ptr_bytes = emit_i64(
            i64::from(state.pointer_width.as_u8()),
            block,
            prog_ctx,
            state,
            loc,
        );
        let hi = pack_explicit_attr_hi_bits(&v.spec.desc.ty, false, 2, ByValCopyMode::DirectWord);
        let mw = combine_meta_len_and_hi(ptr_bytes, hi, block, prog_ctx, state, loc);
        return Ok((emit_ptr_to_i64(p_val, block, prog_ctx, state, loc), mw));
    }
    if v.spec.desc.ty == HirType::Index {
        let n64 = eval_expr_as_i64_ok(expr, block, prog_ctx, state);
        let pw_u8 = state.pointer_width.as_u8();
        let val_ty = HirType::BinaryInt {
            byte_width: pw_u8,
            digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        };
        let ptr_bytes = emit_i64(i64::from(pw_u8), block, prog_ctx, state, loc);
        let hi = pack_explicit_attr_hi_bits(&val_ty, false, 2, ByValCopyMode::DirectWord);
        let mw = combine_meta_len_and_hi(ptr_bytes, hi, block, prog_ctx, state, loc);
        return Ok((n64, mw));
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
        let n64 = eval_expr_as_i64_ok(expr, block, prog_ctx, state);
        let val_ty = HirType::BinaryInt {
            byte_width,
            digits,
            scale,
            sign,
            endian,
            trunc,
        };
        let hi = pack_explicit_attr_hi_bits(&val_ty, false, 2, ByValCopyMode::DirectWord);
        let mw = combine_meta_len_and_hi(v.len_i64, hi, block, prog_ctx, state, loc);
        return Ok((n64, mw));
    }
    let eff_len = keep_ok(
        effective_place_call_len(pl, v.len_i64, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let tmp = append_val(
        block,
        llvm::alloca(
            raw,
            eff_len,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
        ),
        prog_ctx.fallback_val,
    );
    keep_unit(
        emit_raw_memcpy(tmp, v.ptr, eff_len, block, prog_ctx, state, loc),
        state,
    );
    let hi = pack_explicit_attr_hi_bits(
        &v.spec.desc.ty,
        is_group_place(pl, prog_ctx),
        2,
        ByValCopyMode::CopyBufferPtr,
    );
    let mw = combine_meta_len_and_hi(eff_len, hi, block, prog_ctx, state, loc);
    finish_ok(
        (emit_ptr_to_i64(tmp, block, prog_ctx, state, loc), mw),
        state,
    )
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
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>))` when validation, decoding, or execution fails.
fn lower_by_value_call_arg<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    match expr {
        HirExpr::AddressOf(place) => {
            let v = lower_place_view_allow_null_ok(place, block, prog_ctx, state);
            let ptr_bytes = emit_i64(
                i64::from(state.pointer_width.as_u8()),
                block,
                prog_ctx,
                state,
                loc,
            );
            let hi = pack_explicit_attr_hi_bits(
                &HirType::Pointer,
                false,
                2 | 4,
                ByValCopyMode::DirectWord,
            );
            let mw = combine_meta_len_and_hi(ptr_bytes, hi, block, prog_ctx, state, loc);
            Ok((emit_ptr_to_i64(v.ptr, block, prog_ctx, state, loc), mw))
        }
        HirExpr::Place(pl) => lower_by_value_place_arg(expr, pl, block, prog_ctx, state, loc),
        HirExpr::Const {
            value: HirConstValue::Decimal { text, scale, .. },
            ..
        } => {
            let n64 = eval_expr_as_i64_ok(expr, block, prog_ctx, state);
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
            let hi = pack_explicit_attr_hi_bits(&disp_ty, false, 2 | 4, ByValCopyMode::DirectWord);
            let mw = combine_meta_len_and_hi(four, hi, block, prog_ctx, state, loc);
            Ok((n64, mw))
        }
        HirExpr::LengthOf(pl) if !place_has_dynamic_odo(pl.item, &prog_ctx.prog.data_items) => {
            let n64 = eval_expr_as_i64_ok(expr, block, prog_ctx, state);
            let static_bytes = prog_ctx
                .storage
                .items
                .get(pl.item.as_u32() as usize)
                .and_then(Option::as_ref)
                .map_or(1_u32, |it| it.elem_byte_len.max(1));
            let mag_len = u8::try_from(static_bytes.to_string().len().clamp(1, 38)).unwrap_or(9);
            let disp_ty = HirType::ZonedDecimal {
                digits: DigitCount::try_new(mag_len).unwrap_or(DigitCount::ONE),
                scale: ScaleFactor::ZERO,
                sign: coblang_hir::NumericSignSpec::Unsigned,
                blank_zero: coblang_hir::BlankZeroSpec::RetainZero,
            };
            let four = emit_i64(4, block, prog_ctx, state, loc);
            let hi = pack_explicit_attr_hi_bits(&disp_ty, false, 2 | 4, ByValCopyMode::DirectWord);
            let mw = combine_meta_len_and_hi(four, hi, block, prog_ctx, state, loc);
            Ok((n64, mw))
        }
        other => {
            let n64 = eval_expr_as_i64_ok(other, block, prog_ctx, state);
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
            let hi = pack_explicit_attr_hi_bits(&val_ty, false, 2, ByValCopyMode::DirectWord);
            let mw = combine_meta_len_and_hi(four, hi, block, prog_ctx, state, loc);
            finish_ok((n64, mw), state)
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
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call` or a downstream fallible operation fails.
fn emit_raw_memcpy<'ctx, 'b, 'e: 'b>(
    dst: Value<'ctx, 'b>,
    src: Value<'ctx, 'b>,
    len: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let _ignored = emit_rt_call(
        RtDispatchTarget::RawCopy,
        &[dst, src, len],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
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
///
/// # Errors
///
/// Returns `CoblangError` if `emit_raw_memcpy` or a downstream fallible operation fails.
fn emit_memcpy_with_trailing_nul<'ctx, 'b, 'e: 'b>(
    dst: Value<'ctx, 'b>,
    src: Value<'ctx, 'b>,
    len: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    keep_unit(
        emit_raw_memcpy(dst, src, len, block, prog_ctx, state, loc),
        state,
    );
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
    let _ignored = block.append_operation(llvm::store(
        raw,
        z8,
        end_p,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    finish_ok((), state)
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
///
/// # Errors
///
/// Returns `CoblangError` if `build`, `lower_place_view` or a downstream fallible operation fails.
fn store_call_returning<'ctx, 'b, 'e: 'b>(
    returning: &HirCallReturning,
    callee_rc: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let dst = match returning {
        HirCallReturning::Omitted => return Ok(()),
        HirCallReturning::ImplicitReturnCode => {
            let set_op = crate::ops::unwrap_built_op(
                CobolSetReturnCodeOp { code: callee_rc }.build(state.ctx, loc),
                loc,
            );
            let _ignored = block.append_operation(set_op);
            return Ok(());
        }
        HirCallReturning::Place(dst) => dst,
    };
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let dst_view = lower_place_view_ok(dst, block, prog_ctx, state);
    let (dst_sp_p, dst_sp_l) = if matches!(
        dst_view.spec.desc.ty,
        HirType::Pointer | HirType::ProgramPointer
    ) {
        let null_p = append_val(block, llvm::zero(ptr_ty, loc), prog_ctx.fallback_val);
        let z64 = emit_i64(0, block, prog_ctx, state, loc);
        (null_p, z64)
    } else {
        emit_spec_slice(&dst_view.spec, block, prog_ctx, state, loc)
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
        let _ignored = block.append_operation(llvm::store(
            raw,
            word,
            slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    let sel_apply = emit_i64(-3, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::GetCallParam,
        &[sel_apply, pkt_ptr],
        block,
        prog_ctx,
        state,
        loc,
    );
    _ = (
        ByteLength::ZERO,
        ByteOffset::ZERO,
        RuntimeMoveSourceKind::Field,
    );
    finish_ok((), state)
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
///
/// # Errors
///
/// Returns `CoblangError` if `lower_stmt`, `store_call_returning` or a downstream fallible operation fails.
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
    state.last_emitted_stmt_trace = None;
    for st in &spec.on_exception {
        lower_stmt_ok(st, &exc_blk, prog_ctx, state);
    }
    let _ignored = exc_blk.append_operation(scf::r#yield(&[], loc));

    let ok_reg = Region::new();
    let ok_blk = ok_reg.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    keep_unit(
        store_call_returning(&spec.returning, callee_rc, &ok_blk, prog_ctx, state, loc),
        state,
    );
    for st in &spec.not_on_exception {
        lower_stmt_ok(st, &ok_blk, prog_ctx, state);
    }
    let _ignored = ok_blk.append_operation(scf::r#yield(&[], loc));

    state.last_emitted_stmt_trace = None;
    let _ignored = block.append_operation(scf::r#if(is_exc, &[], exc_reg, ok_reg, loc));
    finish_ok((), state)
}

#[cfg(test)]
/// Unit tests covering Milestone M11 HIR-to-`cobol` MLIR lowering (`CALL`, `CANCEL`, `ENTRY`,
///
/// `CHAINING`, `ANY LENGTH`, `ANY NUMERIC`, `LOCAL-STORAGE`, `IS INITIAL`, `COMMON`, `AS`,
/// `BASED`/`ALLOCATE`/`FREE`, `FD` bridges, `NUMBER-OF-CALL-PARAMETERS`, and live symbol wire).
mod tests {
    use std::path::Path;

    use coblang_common::{
        ByteLength, ByteOffset, DataItemId, Dialect, ExpansionId, FileId, OptimizationLevel,
        SourceFormat, SourceSpan,
    };
    use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
    use coblang_hir::{
        Comp6Mode, FloatBinaryWidth, HirAltEntrySpec, HirBinOp, HirCallArg, HirCallReturning,
        HirConstValue, HirExpr, HirFigurative, HirFreeTarget, HirParamLengthMode, HirParamSource,
        HirPassingMode, HirPlace, HirPointerTarget, HirPointerValue, HirStmt, HirType,
        JustifiedSpec, NumericSignSpec, ResolvedHirModule, Signedness,
    };
    use coblang_pp::{
        DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
    };
    use coblang_sema::lower_compilation_group;
    use coblang_syntax::parse_preprocessed_unit;

    use super::*;
    use crate::{
        CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_hir_to_cobol_mlir,
    };

    /// Asserts `cond` without introducing an untaken branch inside `mod tests`.
    ///
    /// # Arguments
    ///
    /// * `cond` - Condition that must hold.
    fn must(cond: bool) {
        let _ignored = 1_usize / usize::from(cond);
    }

    /// Parses and semantically lowers `src` under `dcfg` into `(ResolvedHirModule, SourceMap, SymbolInterner)`.
    ///
    /// # Arguments
    ///
    /// * `src` - Free-format COBOL source text.
    /// * `dcfg` - Dialect configuration.
    fn build_hir(
        src: &str,
        dcfg: &DialectConfig,
    ) -> Option<(ResolvedHirModule, SourceMap, SymbolInterner)> {
        let resolver = InMemoryCopybookResolver::new();
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: dcfg,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &resolver,
        };
        let mut sm = SourceMap::new();
        let mut interner = SymbolInterner::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 500);
        preprocess_source_file(
            "m11_unit.cob",
            Path::new("m11_unit.cob"),
            src,
            &pp_cfg,
            &mut sm,
            &mut sink,
        )
        .ok()
        .and_then(|pp| parse_preprocessed_unit(&pp, dcfg, &mut interner, &mut sink).ok())
        .and_then(|grp| lower_compilation_group(&grp, dcfg, &mut interner, &mut sink).ok())
        .map(|h| (h, sm, interner))
    }

    /// Compiles `src` under `dcfg` all the way through `lower_hir_to_cobol_mlir` and `lower_cobol_to_llvm_mlir`.
    ///
    /// # Arguments
    ///
    /// * `src` - Free-format COBOL source text.
    /// * `dcfg` - Dialect configuration.
    fn lower_full(src: &str, dcfg: &DialectConfig) -> bool {
        build_hir(src, dcfg).is_some_and(|(h, sm, interner)| {
            let ctx = CobolMlirContext::new();
            lower_hir_to_cobol_mlir(&ctx, &h, &sm, &interner)
                .and_then(|cm| {
                    lower_cobol_to_llvm_mlir(
                        &ctx,
                        &cm,
                        OptimizationLevel::O0,
                        MainEntryMode::EmitMain,
                    )
                })
                .is_ok()
        })
    }

    /// Exercises `find_unquoted_period`, `is_pointer_compare_pair`, `is_contained_ancestor`, and `classify_explicit_attr_fields`.
    #[test]
    fn pure_helper_classifiers_and_attr_packing_branches() {
        must(find_unquoted_period("PROG AS 'a.b' IS INITIAL.") == 24);
        must(find_unquoted_period("PROG AS \"x.y\"") == 13);

        let sp = SourceSpan::new(
            FileId::new(0),
            ByteOffset::ZERO,
            ByteLength::new(1),
            ExpansionId::ROOT,
        );
        let mk_pl = |ty: HirType| {
            HirExpr::Place(HirPlace {
                item: DataItemId::new(0),
                static_offset: ByteOffset::ZERO,
                subscripts: Vec::new(),
                refmod: None,
                effective_ty: ty,
                check_mask: ExceptionCheckMask::NONE,
                span: sp,
            })
        };
        let alpha_e = mk_pl(HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        });
        let ptr_e = mk_pl(HirType::Pointer);
        let prog_ptr_e = mk_pl(HirType::ProgramPointer);
        let addr_e = HirExpr::AddressOf(HirPlace {
            item: DataItemId::new(0),
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty: HirType::Pointer,
            check_mask: ExceptionCheckMask::NONE,
            span: sp,
        });
        let null_e = HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Null),
            span: sp,
        };
        let zero_e = HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            span: sp,
        };

        must(!is_pointer_compare_pair(&alpha_e, &zero_e));
        must(!is_pointer_compare_pair(&null_e, &zero_e));
        must(is_pointer_compare_pair(&null_e, &null_e));
        must(is_pointer_compare_pair(&ptr_e, &alpha_e));
        must(is_pointer_compare_pair(&alpha_e, &prog_ptr_e));
        must(is_pointer_compare_pair(&addr_e, &null_e));

        let mut tree = std::collections::BTreeMap::new();
        let _ignored = tree.insert(String::from("C"), (String::from("B"), true));
        let _ignored = tree.insert(String::from("B"), (String::from("A"), false));
        must(is_contained_ancestor(&tree, "A", "C"));
        must(!is_contained_ancestor(&tree, "X", "C"));
        must(!place_has_dynamic_odo(DataItemId::new(9999), &[]));

        for ty in [
            HirType::Alphanumeric {
                byte_len: 4,
                justified: JustifiedSpec::Right,
            },
            HirType::National {
                char_len: 2,
                justified: JustifiedSpec::Right,
            },
            HirType::ZonedDecimal {
                digits: DigitCount::ONE,
                scale: ScaleFactor::try_new(-2).unwrap_or(ScaleFactor::ZERO),
                sign: NumericSignSpec::SeparateLeading,
                blank_zero: coblang_hir::BlankZeroSpec::RetainZero,
            },
            HirType::PackedDecimal {
                digits: DigitCount::ONE,
                scale: ScaleFactor::try_new(2).unwrap_or(ScaleFactor::ZERO),
                sign: Signedness::Signed,
                unsigned_comp6: Comp6Mode::StandardComp3,
            },
            HirType::NumericEdited {
                byte_len: 4,
                digits: DigitCount::ONE,
                scale: ScaleFactor::ZERO,
                sign_capability: Signedness::Signed,
                blank_zero: coblang_hir::BlankZeroSpec::RetainZero,
                edit_ops: Vec::new(),
            },
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits32,
            },
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits128,
            },
            HirType::Pointer,
        ] {
            let _ignored = pack_explicit_attr_hi_bits(&ty, false, 2, ByValCopyMode::CopyBufferPtr);
            let _ignored = pack_explicit_attr_hi_bits(&ty, true, 0, ByValCopyMode::DirectWord);
        }
    }

    /// Exercises `FUNCTION-ID` `RETURNING` prologues across alphanumeric, binary, pointer, and `> 64 KiB`
    /// buffers alongside a `RECURSIVE` `BY VALUE` / `RETURNING` subprogram.
    #[test]
    fn udf_returning_variants_and_recursive_by_value_formal() {
        let src = r"
IDENTIFICATION DIVISION.
FUNCTION-ID. F-AL.
DATA DIVISION.
LINKAGE SECTION.
01 R-AL PIC X(4).
PROCEDURE DIVISION RETURNING R-AL.
    MOVE 'OKAY' TO R-AL.
    GOBACK.
END FUNCTION F-AL.

IDENTIFICATION DIVISION.
FUNCTION-ID. F-NM.
DATA DIVISION.
LINKAGE SECTION.
01 R-NM PIC S9(4) COMP-5.
PROCEDURE DIVISION RETURNING R-NM.
    MOVE 42 TO R-NM.
    GOBACK.
END FUNCTION F-NM.

IDENTIFICATION DIVISION.
FUNCTION-ID. F-PT.
DATA DIVISION.
LINKAGE SECTION.
01 R-PT USAGE POINTER.
PROCEDURE DIVISION RETURNING R-PT.
    SET R-PT TO NULL.
    GOBACK.
END FUNCTION F-PT.

IDENTIFICATION DIVISION.
FUNCTION-ID. F-BIG-X.
DATA DIVISION.
LINKAGE SECTION.
01 R-BIG-X PIC X(65537).
PROCEDURE DIVISION RETURNING R-BIG-X.
    GOBACK.
END FUNCTION F-BIG-X.

IDENTIFICATION DIVISION.
FUNCTION-ID. F-BIG-N.
DATA DIVISION.
LINKAGE SECTION.
01 R-BIG-N PIC N(33000) USAGE NATIONAL.
PROCEDURE DIVISION RETURNING R-BIG-N.
    GOBACK.
END FUNCTION F-BIG-N.

IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-REC IS RECURSIVE.
DATA DIVISION.
LINKAGE SECTION.
01 R-BV PIC S9(4) COMP.
01 R-PT USAGE POINTER.
PROCEDURE DIVISION USING BY VALUE R-BV RETURNING R-PT.
    SET R-PT TO NULL.
    GOBACK.
END PROGRAM SUB-REC.
";
        let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        must(lower_full(src, &dcfg));
    }

    /// Exercises `BY VALUE` formals across all storage categories, `ANY LENGTH` / `ANY NUMERIC` forwarding,
    /// `ENTRY`, and live-symbol wire registration.
    #[test]
    fn by_value_storage_categories_and_live_symbol_wire() {
        let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-ANY.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-FIXED PIC X(8) VALUE 'HELLO   '.
01 WS-LEN   PIC 9(4) COMP-5 VALUE 0.
01 WS-PTR   USAGE POINTER.
01 GRP-SYM.
   05 FILLER.
      10 NAMED-LEAF PIC S9(4) SIGN LEADING SEPARATE VALUE -12.
   05 JUST-LEAF PIC X(4) JUSTIFIED RIGHT VALUE 'Z'.
   05 TBL-LEAF  PIC X(2) OCCURS 2.
LINKAGE SECTION.
01 LK-AX  PIC X ANY LENGTH.
01 LK-AX2 PIC X ANY LENGTH.
01 LK-AN  PIC 9 ANY NUMERIC.
01 BV-BE  PIC S9(4) COMP.
01 BV-SB  PIC S9(4)V99 COMP.
01 BV-C5  PIC S9(4) COMP-5.
01 BV-C1  COMP-1.
01 BV-C2  COMP-2.
01 BV-ZD  PIC S9(4)V99.
01 BV-PK  PIC S9(5) COMP-3.
01 BV-ED  PIC +999.99.
01 BV-PT  USAGE POINTER.
01 BV-BIG PIC X(48).
01 LK-OM  PIC X(4).
01 LK-FIXED PIC X(8).
PROCEDURE DIVISION USING
    BY REFERENCE LK-AX LK-AX2 LK-AN
    BY VALUE BV-BE BV-SB BV-C5 BV-C1 BV-C2 BV-ZD BV-PK BV-ED BV-PT BV-BIG
    BY REFERENCE LK-OM.
    CALL 'EXT_PASS' USING BY REFERENCE TBL-LEAF(1) LK-AX LK-AX(1:1) BY CONTENT LK-AX BY VALUE LK-AN.
    ENTRY 'ALT-ANY' USING LK-AX LK-FIXED.
    GOBACK.
END PROGRAM SUB-ANY.
";
        let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        must(lower_full(src, &dcfg));
    }

    /// Exercises `NUMBER-OF-CALL-PARAMETERS`, `ANY LENGTH` / `ANY NUMERIC` `DISPLAY`, `LENGTH OF`,
    /// `INITIALIZE`, `MOVE`, `SET ENVIRONMENT`, `IS OMITTED`, `STOP RUN`, and `ENTRY`-only `ANY LENGTH`.
    #[test]
    fn any_length_narg_and_post_lowering_op_fixups() {
        let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-ANY-INLINE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-FIXED PIC X(8) VALUE 'HELLO   '.
01 WS-LEN   PIC 9(4) COMP-5 VALUE 0.
01 WS-ZD    PIC S9(4)V99 VALUE 0.
01 WS-PTR   USAGE POINTER.
01 GRP-SYM.
   05 SUB-LEAF PIC X(4) VALUE 'ABCD'.
LINKAGE SECTION.
01 LK-AX   PIC X ANY LENGTH.
01 LK-AX2  PIC X ANY LENGTH.
01 LK-AN   PIC 9 ANY NUMERIC.
01 LK-ANAT PIC N ANY LENGTH.
01 LK-OM   PIC X(4).
PROCEDURE DIVISION USING BY REFERENCE LK-AX LK-AX2 LK-AN LK-ANAT LK-OM.
    DISPLAY NUMBER-OF-CALL-PARAMETERS.
    DISPLAY WS-LEN.
    DISPLAY WS-FIXED.
    DISPLAY LK-AX.
    DISPLAY LK-AN.
    DISPLAY LK-ANAT.
    DISPLAY LENGTH OF LK-AX.
    COMPUTE WS-ZD = LENGTH OF LK-AX + 1.5.
    MOVE SPACE TO LK-AX.
    MOVE SPACE TO WS-FIXED.
    MOVE 1 TO WS-LEN.
    INITIALIZE LK-AX WS-FIXED WS-PTR GRP-SYM.
    MOVE LK-AX TO WS-FIXED.
    MOVE WS-FIXED TO LK-AX.
    MOVE LK-AX TO LK-AX2.
    SET ENVIRONMENT 'M11_K' TO 'M11_V'.
    IF LK-OM IS OMITTED
        STOP RUN RETURNING 0
    END-IF.
    GOBACK.
END PROGRAM SUB-ANY-INLINE.

IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-ANY-NO-NARG.
DATA DIVISION.
LINKAGE SECTION.
01 LK-AN PIC 9 ANY NUMERIC.
PROCEDURE DIVISION USING BY REFERENCE LK-AN.
    DISPLAY LK-AN.
    GOBACK.
END PROGRAM SUB-ANY-NO-NARG.

IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-ENTRY-ONLY-ANY.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-FIXED PIC X(8) VALUE 'HELLO   '.
LINKAGE SECTION.
01 LK-EAX PIC X ANY LENGTH.
PROCEDURE DIVISION.
    ENTRY 'ALT-EAX' USING BY REFERENCE LK-EAX.
    DISPLAY LENGTH OF LK-EAX.
    MOVE LK-EAX TO WS-FIXED.
    GOBACK.
END PROGRAM SUB-ENTRY-ONLY-ANY.
";
        let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        must(lower_full(src, &dcfg));
    }

    /// Exercises `CHAINING`, `LOCAL-STORAGE` with `INDEXED BY`, `EXTERNAL`, `AS "..."`, and nested
    /// `COMMON`/private containment visibility across top-level and nested callers.
    #[test]
    fn chaining_nested_containment_visibility_and_as_aliases() {
        let src = r#"
      >>TURN EC-ALL CHECKING ON
IDENTIFICATION DIVISION. PROGRAM-ID. CH-PROG.
DATA DIVISION. WORKING-STORAGE SECTION.
01 CH-A PIC X(16). 01 CH-BASED PIC X(4) BASED.
PROCEDURE DIVISION CHAINING CH-A. DISPLAY CH-BASED. GOBACK.
END PROGRAM CH-PROG.
IDENTIFICATION DIVISION. PROGRAM-ID. PLAIN-TOP.
PROCEDURE DIVISION. GOBACK. END PROGRAM PLAIN-TOP.
IDENTIFICATION DIVISION. PROGRAM-ID. INIT-AS AS 'init.alias' IS INITIAL.
PROCEDURE DIVISION. GOBACK. END PROGRAM INIT-AS.
IDENTIFICATION DIVISION. PROGRAM-ID. OUTER-M11 AS 'outer.alias'.
DATA DIVISION. WORKING-STORAGE SECTION.
01 EXT-SHARED PIC X(8) IS EXTERNAL VALUE 'EXT12345'.
01 WS-ALP PIC X(8) VALUE 'ABCDEFGH'. 01 WS-C5 PIC S9(8) COMP-5 VALUE 99.
01 ODO-CNT PIC 9(2) COMP-5 VALUE 2.
01 ODO-GRP. 05 ODO-EL PIC X(2) OCCURS 1 TO 4 DEPENDING ON ODO-CNT.
LOCAL-STORAGE SECTION.
01 LS-TBL. 05 LS-ROW OCCURS 2 INDEXED BY LS-IX PIC X(4).
LINKAGE SECTION.
01 LK-ROOT. 05 LK-CHILD PIC X(4). 05 LK-CHILD2 PIC X(4).
PROCEDURE DIVISION USING LK-ROOT.
    DISPLAY EXT-SHARED LK-ROOT LK-CHILD LK-CHILD2. CALL 'SIB-PRIV'.
    CALL 'CHILD-COMM' USING BY REFERENCE ODO-GRP WS-ALP RETURNING WS-C5
        NOT ON EXCEPTION CONTINUE END-CALL.
    CALL 'CHILD-INIT' ON EXCEPTION CONTINUE NOT ON EXCEPTION CONTINUE END-CALL.
    GOBACK.
IDENTIFICATION DIVISION. PROGRAM-ID. CHILD-COMM IS COMMON RECURSIVE.
DATA DIVISION. WORKING-STORAGE SECTION. 01 CC-X PIC X(4).
PROCEDURE DIVISION USING CC-X.
    CALL 'CHILD-COMM'. CALL 'SIB-PRIV' ON EXCEPTION CONTINUE END-CALL.
    ENTRY 'CC-ALT'. GOBACK.
END PROGRAM CHILD-COMM.
IDENTIFICATION DIVISION. PROGRAM-ID. CHILD-INIT IS INITIAL.
DATA DIVISION. WORKING-STORAGE SECTION. 01 CI-WS PIC X(4).
LOCAL-STORAGE SECTION. 01 CI-LS PIC X(4).
PROCEDURE DIVISION. CALL 'CHILD-COMM'. GOBACK.
END PROGRAM CHILD-INIT.
IDENTIFICATION DIVISION. PROGRAM-ID. SIB-PRIV AS "sib_priv_alias".
PROCEDURE DIVISION. GOBACK. END PROGRAM SIB-PRIV.
IDENTIFICATION DIVISION. PROGRAM-ID. NEST-DUP AS 'PLAIN-TOP'.
PROCEDURE DIVISION. GOBACK. END PROGRAM NEST-DUP.
END PROGRAM OUTER-M11.
IDENTIFICATION DIVISION. PROGRAM-ID. SAME-AS AS 'SAME-AS'.
PROCEDURE DIVISION.
    CALL 'PLAIN-TOP'. CALL 'PLAIN-TOP' ON EXCEPTION CONTINUE END-CALL.
    CALL 'OUTER-M11'. CALL 'OUTER-M11' ON EXCEPTION CONTINUE END-CALL.
    CALL 'INIT-AS'. CALL 'CH-PROG'.
    CALL 'CHILD-COMM' ON EXCEPTION CONTINUE END-CALL.
    CALL 'SAME-AS' ON EXCEPTION CONTINUE END-CALL. GOBACK.
END PROGRAM SAME-AS.
"#;
        let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        must(lower_full(src, &dcfg));
    }

    /// Exercises `SET` pointer/address/`ENTRY` forms, pointer relational operators, `ALLOCATE`
    /// initialization variants, `FREE`, and `CANCEL`.
    #[test]
    fn pointer_set_compare_allocate_free_and_cancel_modes() {
        let src = r"
      >>TURN EC-ALL CHECKING ON
IDENTIFICATION DIVISION.
FUNCTION-ID. F-STR.
DATA DIVISION.
LINKAGE SECTION.
01 R-S PIC X(4) VALUE 'INIT'.
PROCEDURE DIVISION RETURNING R-S.
    GOBACK.
END FUNCTION F-STR.

IDENTIFICATION DIVISION.
PROGRAM-ID. PTR-M11.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    FUNCTION F-STR
    FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 DYN-CALLEE PIC X(16) VALUE 'EXT_MOD'.
01 PROG-PTR USAGE PROGRAM-POINTER.
01 DATA-PTR USAGE POINTER.
01 WS-ALP   PIC X(8) VALUE 'ABCDEFGH'.
01 B-REC BASED.
   05 B-P0  USAGE POINTER.
   05 B-SUB PIC X(4).
   05 B-P8  USAGE POINTER.
LINKAGE SECTION.
01 LK-ROOT.
   05 LK-CHILD PIC X(4).
PROCEDURE DIVISION USING LK-ROOT.
    SET DATA-PTR TO ADDRESS OF LK-CHILD.
    SET DATA-PTR TO DATA-PTR.
    SET ADDRESS OF B-REC TO DATA-PTR.
    SET DATA-PTR UP BY 1.
    SET DATA-PTR DOWN BY 1.
    SET PROG-PTR TO ENTRY 'EXT_ENTRY'.
    SET PROG-PTR TO ENTRY WS-ALP.
    SET PROG-PTR TO ENTRY FUNCTION TRIM(WS-ALP).
    SET PROG-PTR TO ENTRY FUNCTION F-STR().
    IF DATA-PTR = NULL OR DATA-PTR NOT = ADDRESS OF WS-ALP OR DATA-PTR < ZERO OR DATA-PTR <= LOW-VALUE OR DATA-PTR > 1 OR DATA-PTR >= DATA-PTR
        CONTINUE
    END-IF.
    ALLOCATE 16 CHARACTERS RETURNING DATA-PTR.
    ALLOCATE 16 CHARACTERS INITIALIZED TO ZERO RETURNING DATA-PTR.
    ALLOCATE 16 CHARACTERS INITIALIZED TO SPACE RETURNING DATA-PTR.
    ALLOCATE 16 CHARACTERS INITIALIZED TO HIGH-VALUE RETURNING DATA-PTR.
    ALLOCATE 16 CHARACTERS INITIALIZED TO LOW-VALUE RETURNING DATA-PTR.
    ALLOCATE 16 CHARACTERS INITIALIZED TO QUOTE RETURNING DATA-PTR.
    ALLOCATE 16 CHARACTERS INITIALIZED TO ALL 'XY' RETURNING DATA-PTR.
    ALLOCATE 16 CHARACTERS INITIALIZED TO WS-ALP RETURNING DATA-PTR.
    ALLOCATE B-REC.
    ALLOCATE B-REC INITIALIZED RETURNING DATA-PTR.
    FREE B-REC DATA-PTR.
    CANCEL 'EXT_MOD' DYN-CALLEE.
    GOBACK.
END PROGRAM PTR-M11.
";
        let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        must(lower_full(src, &dcfg));
    }

    /// Exercises dynamic and `PROGRAM-POINTER` `CALL` marshalling across `OMITTED`, `BY CONTENT`,
    /// `BY VALUE`, and `RETURNING` operands.
    #[test]
    fn dynamic_and_program_pointer_call_argument_marshalling() {
        let src = r"
      >>TURN EC-ALL CHECKING ON
IDENTIFICATION DIVISION.
FUNCTION-ID. F-STR.
DATA DIVISION.
LINKAGE SECTION.
01 R-S PIC X(4) VALUE 'INIT'.
PROCEDURE DIVISION RETURNING R-S.
    GOBACK.
END FUNCTION F-STR.

IDENTIFICATION DIVISION.
PROGRAM-ID. CALL-M11.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    FUNCTION F-STR
    FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 DYN-CALLEE PIC X(16) VALUE 'EXT_MOD'.
01 PROG-PTR USAGE PROGRAM-POINTER.
01 DATA-PTR USAGE POINTER.
01 WS-ALP   PIC X(8) VALUE 'ABCDEFGH'.
01 WS-COMP  PIC S9(8) COMP VALUE -42.
01 WS-ZD    PIC S9(4)V99 VALUE -12.34.
01 WS-PK    PIC S9(5) COMP-3 VALUE 123.
01 WS-C1    COMP-1 VALUE 1.5.
01 WS-C2    COMP-2 VALUE 2.5.
01 WS-NAT   PIC N(2) VALUE N'AB'.
01 ODO-CNT  PIC 9(2) COMP-5 VALUE 2.
01 ODO-GRP.
   05 ODO-EL PIC X(2) OCCURS 1 TO 4 DEPENDING ON ODO-CNT.
PROCEDURE DIVISION.
    CALL DYN-CALLEE USING
        OMITTED
        BY CONTENT WS-ALP 'LIT' NULL FUNCTION TRIM(WS-ALP) FUNCTION F-STR() FUNCTION ORD('A') ADDRESS OF WS-ALP 123 -45 0 1.25 -0.00 LENGTH OF ODO-GRP
        BY VALUE ADDRESS OF WS-ALP DATA-PTR WS-COMP WS-ZD WS-PK WS-C1 WS-C2 WS-NAT 77 -9 1.25 -1.25 LENGTH OF WS-ALP LENGTH OF ODO-GRP
        RETURNING DATA-PTR
    END-CALL.
    CALL PROG-PTR RETURNING OMITTED ON EXCEPTION CONTINUE END-CALL.
    GOBACK.
END PROGRAM CALL-M11.
";
        let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        must(lower_full(src, &dcfg));
    }

    /// Exercises `FD` `X"91"` file-connector bridge descriptors across sequential, line-sequential,
    /// optional relative/random, and indexed/dynamic organizations.
    #[test]
    fn fd_x91_bridge_call_organizations_and_access_modes() {
        let src = r"
      >>TURN EC-ALL CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. FD-M11.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-SEQ ASSIGN 's.dat' ORGANIZATION SEQUENTIAL FILE STATUS IS FS-CODE.
    SELECT F-LS  ASSIGN 'l.dat' ORGANIZATION LINE SEQUENTIAL.
    SELECT OPTIONAL F-REL ASSIGN 'r.dat' ORGANIZATION RELATIVE ACCESS RANDOM RELATIVE KEY IS REL-K.
    SELECT F-IDX ASSIGN 'i.dat' ORGANIZATION INDEXED ACCESS DYNAMIC RECORD KEY IS IDX-K.
DATA DIVISION.
FILE SECTION.
FD F-SEQ.
01 R-SEQ PIC X(8).
FD F-LS.
01 R-LS  PIC X(8).
FD F-REL.
01 R-REL PIC X(8).
FD F-IDX.
01 R-IDX.
   05 IDX-K PIC X(4).
WORKING-STORAGE SECTION.
01 FS-CODE PIC XX.
01 REL-K   PIC 9(4) COMP VALUE 1.
01 WS-C5   PIC S9(8) COMP-5 VALUE 99.
PROCEDURE DIVISION.
    DISPLAY FS-CODE.
    CALL X'91' USING WS-C5 WS-C5 F-SEQ.
    CALL X'91' USING WS-C5 WS-C5 F-LS.
    CALL X'91' USING WS-C5 WS-C5 F-REL.
    CALL X'91' USING WS-C5 WS-C5 F-IDX.
    GOBACK.
END PROGRAM FD-M11.
";
        let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        must(lower_full(src, &dcfg));
    }

    /// Builds the shared `COMP-5` / `ASBESTOS` HIR fixture used by synthetic guard tests.
    fn build_comp5_synthetic_fixture() -> Option<(ResolvedHirModule, SourceMap, SymbolInterner)> {
        let src_c5 = r"
IDENTIFICATION DIVISION.
FUNCTION-ID. F-SYNTH.
DATA DIVISION.
LINKAGE SECTION.
01 FS-RET PIC X(4).
PROCEDURE DIVISION RETURNING FS-RET.
    GOBACK.
END FUNCTION F-SYNTH.

IDENTIFICATION DIVISION.
PROGRAM-ID. EMPTY-SYMS.
PROCEDURE DIVISION.
    GOBACK.
END PROGRAM EMPTY-SYMS.

IDENTIFICATION DIVISION.
PROGRAM-ID. ASBESTOS.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 N5 PIC S9(8) COMP-5 VALUE 5.
01 EXT-S PIC X(4) IS EXTERNAL.
01 P-SLOT USAGE PROGRAM-POINTER.
01 GRP-SYN.
   05 P-UNRES PIC X(2).
   05 P-BLANK PIC X(2).
   05 P-FILL  PIC X(2).
   05 C-LEAF  PIC X(2).
01 B-PTRS BASED.
   05 BP0 USAGE POINTER.
   05 BPX PIC X(4).
   05 BP8 USAGE POINTER.
PROCEDURE DIVISION.
    ALLOCATE B-PTRS.
    CALL 'EXT_C5' USING BY CONTENT 1.25 -0.00 42 LENGTH OF N5 BY VALUE FUNCTION ORD('A') LENGTH OF N5
        NOT ON EXCEPTION CONTINUE
    END-CALL.
    GOBACK.

IDENTIFICATION DIVISION.
PROGRAM-ID. CHILD-SYN.
PROCEDURE DIVISION.
    GOBACK.
END PROGRAM CHILD-SYN.
END PROGRAM ASBESTOS.
";
        let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        build_hir(src_c5, &dcfg)
    }

    /// Exercises `default_byte != 0` pointer-leaf zeroing, native-endian `TruncateToPic`,
    /// `extract_program_id_as_literal` edge headers, and UDF `returning_item` missing/invalid ids.
    #[test]
    fn comp5_default_byte_native_trunc_as_headers_and_udf_returning_edges() {
        let built = build_comp5_synthetic_fixture();
        must(built.is_some());
        let _ignored = built.map(|(mut h, mut sm, interner)| {
            let ctx = CobolMlirContext::new();
            let bad_id = DataItemId::new(9999);

            h.0.programs.iter_mut().for_each(|p| {
                p.formatting.default_byte = Some(b'X');
            });
            must(lower_hir_to_cobol_mlir(&ctx, &h, &sm, &interner).is_ok());

            let mut h_nat = h.clone();
            h_nat
                .0
                .programs
                .iter_mut()
                .flat_map(|p| p.data_items.iter_mut())
                .for_each(|it| {
                    if let HirType::BinaryInt { trunc, .. } = &mut it.ty {
                        *trunc = TruncationPolicy::TruncateToPic;
                    }
                });
            must(lower_hir_to_cobol_mlir(&ctx, &h_nat, &sm, &interner).is_ok());

            for hdr_txt in [
                "IDENTIFICATION DIVISION.\nPROGRAM-ID. P1 XAS 'no'.\n",
                "IDENTIFICATION DIVISION.\nPROGRAM-ID. P2 AS 123.\n",
                "IDENTIFICATION DIVISION.\nPROGRAM-ID. P3 AS 'unclosed.\n",
                "IDENTIFICATION DIVISION.\nPROGRAM-ID. P4 AS 'single.alias'.\n",
                "PROGRAM-ID.AS\"q1\".\n",
                "IDENTIFICATION DIVISION.\nPROGRAM-ID. P5 AS'q2'.\n",
            ] {
                let fid = sm
                    .add_file(String::from("hdr_edge.cob"), String::from(hdr_txt))
                    .unwrap_or(FileId::new(0));
                let mut h_hdr = h.clone();
                h_hdr.0.programs.get_mut(0).into_iter().for_each(|p| {
                    p.data_items.clear();
                    p.span = SourceSpan::new(
                        fid,
                        ByteOffset::ZERO,
                        ByteLength::new(40),
                        ExpansionId::ROOT,
                    );
                });
                must(lower_hir_to_cobol_mlir(&ctx, &h_hdr, &sm, &interner).is_ok());
            }

            for udf_ret in [None, Some(bad_id)] {
                let mut h_udf = h.clone();
                h_udf.0.functions.first_mut().into_iter().for_each(|f| {
                    f.body.returning_item = udf_ret;
                });
                must(lower_hir_to_cobol_mlir(&ctx, &h_udf, &sm, &interner).is_ok());
            }
        });
    }

    /// Constructs a synthetic `HirDataItem` for `LOCAL-STORAGE` / dynamic-ODO unit tests.
    ///
    /// # Arguments
    ///
    /// * `id_num` - Raw `DataItemId` index.
    /// * `level_num` - Hierarchy level number.
    /// * `parent` - Optional parent `DataItemId`.
    /// * `section` - Owning `HirStorageSection`.
    /// * `ty` - Data item `HirType`.
    /// * `span` - Source span.
    fn mk_test_data_item(
        id_num: u32,
        level_num: u8,
        parent: Option<DataItemId>,
        section: HirStorageSection,
        ty: HirType,
        span: SourceSpan,
    ) -> coblang_hir::HirDataItem {
        let total_byte_size = match ty {
            HirType::Group {
                static_byte_len, ..
            } => static_byte_len,
            _ => 8,
        };
        coblang_hir::HirDataItem {
            id: DataItemId::new(id_num),
            scope: coblang_common::ScopeId::new(0),
            name: None,
            level: coblang_common::LevelNumber::Hierarchy(level_num),
            parent,
            children: Vec::new(),
            section,
            ty,
            byte_offset: ByteOffset::ZERO,
            total_byte_size,
            dimensions: Vec::new(),
            redefines: None,
            strong_typedef: None,
            initial_value: None,
            span,
        }
    }

    /// Builds the 6 synthetic `HirDataItem`s exercising `LOCAL-STORAGE`, `INDEXED BY`, and nested ODO.
    ///
    /// # Arguments
    ///
    /// * `ok_sp` - Valid `SourceSpan` for synthetic items.
    fn build_synthetic_ls_and_odo_items(ok_sp: SourceSpan) -> Vec<coblang_hir::HirDataItem> {
        let ls = HirStorageSection::LocalStorage;
        let ws = HirStorageSection::WorkingStorage;
        let grp_static = |sz| HirType::Group {
            static_byte_len: sz,
            odo_presence: coblang_hir::DynamicOdoPresence::StaticSize,
        };
        let mut d2 = mk_test_data_item(2, 1, None, ls, grp_static(8), ok_sp);
        d2.children = vec![DataItemId::new(3), DataItemId::new(4)];
        d2.dimensions = vec![coblang_hir::HirOccursDim {
            min: 1,
            max: 2,
            element_byte_stride: 4,
            depending_on: None,
            keys: Vec::new(),
            indexed_by: vec![DataItemId::new(0)],
        }];
        let mut d3 = mk_test_data_item(3, 5, Some(DataItemId::new(2)), ls, grp_static(4), ok_sp);
        d3.children = vec![DataItemId::new(4)];
        let mut d4 = mk_test_data_item(4, 10, Some(DataItemId::new(3)), ls, HirType::Index, ok_sp);
        d4.dimensions = vec![coblang_hir::HirOccursDim {
            min: 1,
            max: 2,
            element_byte_stride: 8,
            depending_on: Some(DataItemId::new(1)),
            keys: Vec::new(),
            indexed_by: Vec::new(),
        }];
        let dyn_grp = HirType::Group {
            static_byte_len: 8,
            odo_presence: coblang_hir::DynamicOdoPresence::HasDynamicOdo,
        };
        vec![
            mk_test_data_item(0, 77, None, ws, HirType::Index, ok_sp),
            mk_test_data_item(1, 1, None, ls, HirType::Index, ok_sp),
            d2,
            d3,
            d4,
            mk_test_data_item(5, 1, None, ws, dyn_grp, ok_sp),
        ]
    }

    /// Exercises `is_local_storage_or_index_root` and `place_has_dynamic_odo` across synthetic
    /// hierarchy items, `INDEXED BY` references, and nested `depending_on` dimensions.
    #[test]
    fn local_storage_index_root_and_dynamic_odo_synthetic_classifiers() {
        let built = build_comp5_synthetic_fixture();
        must(built.is_some());
        let _ignored = built.map(|(h, _, _)| {
            let bad_id = DataItemId::new(9999);
            h.0.programs.last().into_iter().for_each(|p| {
                must(!is_local_storage_or_index_root(bad_id, p));
                let mut ls_prog = p.clone();
                ls_prog.data_items = build_synthetic_ls_and_odo_items(p.span);
                must(is_local_storage_or_index_root(DataItemId::new(0), &ls_prog));
                must(is_local_storage_or_index_root(DataItemId::new(1), &ls_prog));
                must(!place_has_dynamic_odo(bad_id, &ls_prog.data_items));
                must(!place_has_dynamic_odo(
                    DataItemId::new(0),
                    &ls_prog.data_items,
                ));
                must(place_has_dynamic_odo(
                    DataItemId::new(2),
                    &ls_prog.data_items,
                ));
                must(place_has_dynamic_odo(
                    DataItemId::new(5),
                    &ls_prog.data_items,
                ));
            });
        });
    }

    /// Mutates `ASBESTOS` data items and formal parameter lists to exercise unresolved symbols,
    /// blank/`FILLER` ancestor names, broken parent links, and missing `EXTERNAL` file spans.
    ///
    /// # Arguments
    ///
    /// * `p` - Target `HirProgram` to mutate.
    /// * `interner` - Shared `SymbolInterner`.
    /// * `bad_sp` - Unmapped synthetic `SourceSpan`.
    /// * `bad_id` - Out-of-bounds `DataItemId`.
    fn mutate_asbestos_live_symbol_items(
        p: &mut HirProgram,
        interner: &mut SymbolInterner,
        bad_sp: SourceSpan,
        bad_id: DataItemId,
    ) {
        let blank_sym = interner
            .intern("   ")
            .unwrap_or(coblang_common::SymbolId::new(0));
        let filler_sym = interner
            .intern("FILLER")
            .unwrap_or(coblang_common::SymbolId::new(0));
        let bad_sym = coblang_common::SymbolId::new(99_999);
        let ok_sp = p.span;
        p.returning_item = Some(bad_id);
        p.using_params.push(coblang_hir::HirUsingParam {
            source: HirParamSource::Using,
            mode: HirPassingMode::ByReference,
            optionality: coblang_hir::HirParamOptionality::Optional,
            length_mode: HirParamLengthMode::Fixed,
            item: bad_id,
            span: ok_sp,
        });
        let mut parent_chain: Vec<DataItemId> = Vec::new();
        for di in &mut p.data_items {
            if matches!(di.section, HirStorageSection::ExternalWorkingStorage { .. }) {
                di.span = bad_sp;
            }
            let orig = di
                .name
                .and_then(|s| interner.resolve_original(s).ok())
                .unwrap_or("");
            match orig {
                "P-UNRES" => {
                    di.name = Some(bad_sym);
                    parent_chain.push(di.id);
                }
                "P-BLANK" => {
                    di.name = Some(blank_sym);
                    di.parent = parent_chain.first().copied();
                    parent_chain.push(di.id);
                }
                "P-FILL" => {
                    di.name = Some(filler_sym);
                    di.parent = parent_chain.get(1).copied();
                    parent_chain.push(di.id);
                }
                "C-LEAF" => {
                    di.parent = parent_chain.get(2).copied();
                }
                "BPX" => {
                    di.parent = Some(bad_id);
                }
                _ => {}
            }
        }
    }

    /// Appends synthetic `SetPointer` (`Entry(TRIM)`) and `Call` (`FD` sentinels + signed decimals) statements to `p`.
    ///
    /// # Arguments
    ///
    /// * `p` - Target `HirProgram` to extend.
    /// * `interner` - Shared `SymbolInterner`.
    fn append_asbestos_synthetic_entry_calls(p: &mut HirProgram, interner: &mut SymbolInterner) {
        let z_sym = coblang_common::SymbolId::new(0);
        let trim_sym = interner.intern("TRIM").unwrap_or(z_sym);
        let neg_dec_sym = interner.intern("-12").unwrap_or(z_sym);
        let pos_dec_sym = interner.intern("+12").unwrap_or(z_sym);
        let ok_sp = p.span;
        let p_slot_id = p
            .data_items
            .iter()
            .find(|d| d.ty == HirType::ProgramPointer)
            .map_or(DataItemId::new(0), |d| d.id);
        let mk_pl = |item, effective_ty| HirPlace {
            item,
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty,
            check_mask: ExceptionCheckMask::NONE,
            span: ok_sp,
        };
        let n5_pl = mk_pl(
            DataItemId::new(0),
            HirType::Alphanumeric {
                byte_len: 4,
                justified: JustifiedSpec::Left,
            },
        );
        let p_slot_pl = mk_pl(p_slot_id, HirType::ProgramPointer);
        let mk_bytes = |b: &[u8]| HirExpr::Const {
            value: HirConstValue::Bytes(b.to_vec()),
            span: ok_sp,
        };
        let mk_dec = |text, sign| HirExpr::Const {
            value: HirConstValue::Decimal {
                text,
                scale: ScaleFactor::ZERO,
                sign,
            },
            span: ok_sp,
        };
        let trim_call = HirExpr::CallFunction {
            name: trim_sym,
            args: vec![mk_bytes(b" HI ")],
            span: ok_sp,
        };
        p.entry_statements
            .push(HirStmt::SetPointer(Box::new(HirSetPointerSpec {
                targets: vec![HirPointerTarget::PointerPlace(p_slot_pl)],
                value: HirPointerValue::Entry(trim_call.clone()),
                span: ok_sp,
            })));
        let mut bad_sentinel = b"__COBLANG_FD_ARG__\0".to_vec();
        bad_sentinel.extend_from_slice(&999_u32.to_le_bytes());
        p.entry_statements.push(HirStmt::Call(Box::new(HirCallSpec {
            callee: mk_bytes(b"   "),
            args: vec![
                HirCallArg::ByContent(mk_bytes(&bad_sentinel)),
                HirCallArg::ByContent(mk_bytes(b"__COBLANG_FD_ARG__\0\x01")),
                HirCallArg::ByContent(trim_call),
                HirCallArg::ByContent(HirExpr::LengthOf(n5_pl.clone())),
                HirCallArg::ByValue(HirExpr::LengthOf(n5_pl)),
                HirCallArg::ByValue(mk_dec(neg_dec_sym, coblang_hir::HirDecimalSign::Negative)),
                HirCallArg::ByValue(mk_dec(pos_dec_sym, coblang_hir::HirDecimalSign::Positive)),
            ],
            returning: HirCallReturning::ImplicitReturnCode,
            on_exception: Vec::new(),
            not_on_exception: Vec::new(),
            span: ok_sp,
        })));
    }

    /// Appends a synthetic `Sentence`-wrapped `AltEntry` paragraph to `p`.
    ///
    /// # Arguments
    ///
    /// * `p` - Target `HirProgram` to extend.
    /// * `bad_id` - Out-of-bounds `DataItemId`.
    fn append_asbestos_synthetic_alt_entry_para(p: &mut HirProgram, bad_id: DataItemId) {
        let ok_sp = p.span;
        let mk_up = |length_mode, item| coblang_hir::HirUsingParam {
            source: HirParamSource::Using,
            mode: HirPassingMode::ByReference,
            optionality: coblang_hir::HirParamOptionality::Optional,
            length_mode,
            item,
            span: ok_sp,
        };
        let alt = HirStmt::AltEntry(Box::new(HirAltEntrySpec {
            entry_name: p.name,
            using_params: vec![
                mk_up(HirParamLengthMode::AnyLength, DataItemId::new(0)),
                mk_up(HirParamLengthMode::Fixed, bad_id),
            ],
            span: ok_sp,
        }));
        p.procedures.push(coblang_hir::HirParagraph {
            id: coblang_common::ProcedureId::new(0),
            name: p.name,
            kind: coblang_hir::HirProcKind::Paragraph,
            segment_priority: 0,
            section_end: coblang_common::ProcedureId::new(0),
            statements: vec![HirStmt::Sentence {
                body: vec![alt],
                span: ok_sp,
            }],
            span: ok_sp,
        });
    }

    /// Exercises valid-span synthetic program mutations (`CallFunction` `TRIM`, `FD` sentinels,
    /// live-symbol wire edge items, `Sentence`-wrapped `AltEntry`, and unresolved formal ids).
    #[test]
    fn synthetic_valid_span_call_alt_entry_and_live_symbol_edges() {
        let built = build_comp5_synthetic_fixture();
        must(built.is_some());
        let _ignored = built.map(|(mut h_syn, sm, mut interner)| {
            let ctx = CobolMlirContext::new();
            let bad_sp = SourceSpan::new(
                FileId::new(999),
                ByteOffset::ZERO,
                ByteLength::new(1),
                ExpansionId::ROOT,
            );
            let bad_id = DataItemId::new(9999);
            h_syn.0.programs.iter_mut().for_each(|p| {
                p.formatting.default_byte = Some(b'X');
            });
            h_syn.0.programs.last_mut().into_iter().for_each(|p| {
                mutate_asbestos_live_symbol_items(p, &mut interner, bad_sp, bad_id);
                append_asbestos_synthetic_entry_calls(p, &mut interner);
                append_asbestos_synthetic_alt_entry_para(p, bad_id);
            });
            must(lower_hir_to_cobol_mlir(&ctx, &h_syn, &sm, &interner).is_ok());
        });
    }

    /// Builds the 7 unsupported synthetic `HirStmt` cases exercising defensive `Err(unimpl(...))` guards.
    ///
    /// # Arguments
    ///
    /// * `ok_sp` - Valid `SourceSpan`.
    /// * `ord_sym` - Interned `"ORD"` symbol id.
    /// * `bad_id` - Out-of-bounds `DataItemId`.
    fn build_unsupported_synthetic_hir_stmts(
        ok_sp: SourceSpan,
        ord_sym: coblang_common::SymbolId,
        bad_id: DataItemId,
    ) -> [HirStmt; 7] {
        let zero_lit = HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            span: ok_sp,
        };
        let bad_bin = HirExpr::Binary {
            op: HirBinOp::Add,
            lhs: Box::new(zero_lit.clone()),
            rhs: Box::new(zero_lit),
            span: ok_sp,
        };
        let ord_call = HirExpr::CallFunction {
            name: ord_sym,
            args: vec![HirExpr::Const {
                value: HirConstValue::Bytes(b"A".to_vec()),
                span: ok_sp,
            }],
            span: ok_sp,
        };
        let mk_call = |callee, args| {
            HirStmt::Call(Box::new(HirCallSpec {
                callee,
                args,
                returning: HirCallReturning::Omitted,
                on_exception: Vec::new(),
                not_on_exception: Vec::new(),
                span: ok_sp,
            }))
        };
        let mk_set_base = |value| {
            HirStmt::SetPointer(Box::new(HirSetPointerSpec {
                targets: vec![HirPointerTarget::BaseAddressOf(bad_id)],
                value,
                span: ok_sp,
            }))
        };
        let ext_callee = HirExpr::Const {
            value: HirConstValue::Bytes(b"EXT".to_vec()),
            span: ok_sp,
        };
        [
            mk_call(ext_callee, vec![HirCallArg::ByContent(ord_call)]),
            mk_set_base(HirPointerValue::Null),
            mk_set_base(HirPointerValue::Entry(bad_bin.clone())),
            HirStmt::Free {
                targets: vec![HirFreeTarget::BasedItem(bad_id)],
                span: ok_sp,
            },
            HirStmt::Cancel {
                targets: vec![bad_bin.clone()],
                span: ok_sp,
            },
            mk_call(bad_bin, Vec::new()),
            HirStmt::If {
                cond: coblang_hir::HirCondition::Omitted { item: bad_id },
                then_body: Vec::new(),
                else_body: Vec::new(),
                span: ok_sp,
            },
        ]
    }

    /// Exercises unmapped child span errors and unsupported synthetic HIR operand diagnostics across
    /// `Call`, `SetPointer`, `Free`, `Cancel`, and `HirCondition::Omitted`.
    #[test]
    fn synthetic_invalid_span_and_unsupported_hir_stmt_error_guards() {
        let built = build_comp5_synthetic_fixture();
        must(built.is_some());
        let _ignored = built.map(|(mut h, sm, mut interner)| {
            let ctx = CobolMlirContext::new();
            let ord_sym = interner
                .intern("ORD")
                .unwrap_or(coblang_common::SymbolId::new(0));
            let bad_sp = SourceSpan::new(
                FileId::new(999),
                ByteOffset::ZERO,
                ByteLength::new(1),
                ExpansionId::ROOT,
            );
            let bad_id = DataItemId::new(9999);
            h.0.programs.iter_mut().for_each(|p| {
                p.formatting.default_byte = Some(b'X');
            });

            let mut h_bad_child = h.clone();
            h_bad_child.0.programs.last_mut().into_iter().for_each(|p| {
                p.nested.first_mut().into_iter().for_each(|ch| {
                    ch.span = bad_sp;
                });
            });
            must(lower_hir_to_cobol_mlir(&ctx, &h_bad_child, &sm, &interner).is_err());

            let ok_sp = h.0.programs.first().map_or(bad_sp, |p| p.span);
            for bad_stmt in build_unsupported_synthetic_hir_stmts(ok_sp, ord_sym, bad_id) {
                let mut h_err = h.clone();
                h_err.0.programs.first_mut().into_iter().for_each(|p| {
                    p.entry_statements.push(bad_stmt.clone());
                });
                must(lower_hir_to_cobol_mlir(&ctx, &h_err, &sm, &interner).is_err());
            }
        });
    }

    /// Verifies that `drop_one_unpatched_disp` evicts destroyed operation addresses from
    /// [`PatchedOpSet`] prior to removal so recycled heap allocations cannot collide (ABA).
    #[test]
    fn drop_unpatched_disp_evicts_patched_ops_before_destruction() {
        let ctx = CobolMlirContext::new();
        let raw = ctx.raw();
        let loc = Location::unknown(raw);
        let region = Region::new();
        let block = region.append_block(Block::new(&[]));

        let ptr_ty = llvm_ptr_type(&ctx);
        let i64_ty: Type<'_> = IntegerType::new(raw, 64).into();
        let p0_op = block.append_operation(llvm::zero(ptr_ty, loc));
        let len_op = block.append_operation(arith::constant(
            raw,
            IntegerAttribute::new(i64_ty, 1).into(),
            loc,
        ));
        let checked_evict =
            p0_op
                .result(0)
                .ok()
                .zip(len_op.result(0).ok())
                .is_some_and(|(p0_res, len_res)| {
                    let p0_val: Value<'_, '_> = p0_res.into();
                    let len_val: Value<'_, '_> = len_res.into();
                    (CobolRtDispatchOp {
                        target: RtDispatchTarget::DispPushRaw,
                        operands: &[p0_val, len_val],
                    })
                    .build(&ctx, loc)
                    .is_ok_and(|raw_disp| {
                        let disp_ref = block.append_operation(raw_disp);
                        let disp_addr = disp_ref.to_raw().ptr as usize;

                        let mut patched = PatchedOpSet::default();
                        must(patched.mark_if_new(&disp_ref));
                        must(!patched.mark_if_new(&disp_ref));
                        must(patched.live_addrs.contains(&disp_addr));

                        let narg_set = std::collections::BTreeSet::new();
                        let mut any_map = std::collections::BTreeMap::new();
                        let _ignored = any_map.insert(p0_val.to_raw().ptr as usize, 39_u32);

                        must(drop_one_unpatched_disp(
                            block.first_operation_mut(),
                            false,
                            &narg_set,
                            &any_map,
                            &mut patched,
                        ));
                        must(!patched.live_addrs.contains(&disp_addr));
                        must(!drop_one_unpatched_disp(
                            block.first_operation_mut(),
                            false,
                            &narg_set,
                            &any_map,
                            &mut patched,
                        ));
                        true
                    })
                });
        must(checked_evict);
    }

    /// Verifies that multi-`ENTRY` subprograms displaying `ANY LENGTH` parameters retain their
    /// rewritten `coblang_rt_disp_push_raw` call in every entry body (regression for `0193`).
    #[test]
    fn multi_entry_any_length_preserves_display_in_all_bodies() {
        let ctx = CobolMlirContext::new();
        let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. SUB.
DATA DIVISION.
LINKAGE SECTION.
01 N PIC 9(8).
01 X PIC X ANY LENGTH.
01 Z PIC X ANY LENGTH.
01 CN PIC 9(9) COMP-5.
PROCEDURE DIVISION USING BY VALUE N, BY REFERENCE X.
    DISPLAY N X.
    EXIT PROGRAM.
ENTRY 'SUB2' USING Z, BY VALUE N.
    DISPLAY N Z.
    EXIT PROGRAM.
ENTRY 'CSUB5' USING BY VALUE CN, BY REFERENCE Z.
    DISPLAY CN Z.
    EXIT PROGRAM.
END PROGRAM SUB.
";
        let dcfg = DialectConfig::for_dialect(Dialect::Ibm);
        let checked_multi_entry = build_hir(src, &dcfg).is_some_and(|(h, sm, interner)| {
            lower_hir_to_cobol_mlir(&ctx, &h, &sm, &interner).is_ok_and(|vm| {
                let rendered = vm.as_module().as_operation().to_string();
                must(rendered.matches("m11_any_fixed").count() == 3);
                lower_cobol_to_llvm_mlir(&ctx, &vm, OptimizationLevel::O0, MainEntryMode::EmitMain)
                    .is_ok_and(|lm| {
                        let ll = lm.as_module().as_operation().to_string();
                        ll.matches("coblang_rt_disp_push_raw").count() >= 3
                    })
            })
        });
        must(checked_multi_entry);
    }
}
