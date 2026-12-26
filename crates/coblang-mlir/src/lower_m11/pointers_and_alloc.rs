//! Cohesive `pointers_and_alloc` submodule for `lower_m11`.

use super::NullPtrPolicy;
use super::anylen_and_wire::lower_raw_bytes_expr;
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_storage_ptr, eval_expr_as_i64, eval_expr_as_i64_ok, finish_ok, keep_ok,
    keep_unit, lower_place_view_allow_null, lower_place_view_ok, unimpl,
};
use crate::ops::{CobolMoveOp, MoveEncodingKind, RtDispatchTarget, llvm_ptr_type};
use crate::storage_init::{
    ResolvedItemStorage, RootBackingKind, RootInitStrategy, RootStorageRecord,
};
use coblang_common::{DataItemId, FeatureTag, Result, SourceSpan};
use coblang_hir::{
    HirAllocateInit, HirAllocateSize, HirAllocateSpec, HirConstValue, HirExpr, HirFigurative,
    HirParamSource, HirPlace, HirPointerTarget, HirPointerValue, HirProgram, HirRelOp,
    HirSetPointerSpec, HirStepDir, HirStorageSection, HirType,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm};
use melior::ir::block::BlockLike;
use melior::ir::operation::OperationBuilder;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Value, ValueLike};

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
pub(super) fn collect_prog_any_length_item_ids(
    prog: &HirProgram,
) -> std::collections::BTreeSet<u32> {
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
pub(super) fn any_len_global_sym(prog_id: u32, item_id: u32) -> String {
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
pub(super) fn record_special_place_ssa_ptr(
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
pub(super) fn emit_null_based_guard<'ctx, 'b, 'e: 'b>(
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
pub(super) fn resolve_item_original_name(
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
pub(super) fn eval_ptr_expr_as_i64<'ctx, 'b, 'e: 'b>(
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
pub(super) fn eval_pointer_rhs<'ctx, 'b, 'e: 'b>(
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
pub(super) fn resolve_target_slot_ptr<'ctx, 'b, 'e: 'b>(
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
pub(super) fn store_ptr_to_slot<'ctx, 'b>(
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
pub(super) fn find_storage_root<'p>(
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
pub(super) fn lower_char_count_alloc<'ctx, 'b, 'e: 'b>(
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
pub(super) fn lower_based_item_alloc<'ctx, 'b, 'e: 'b>(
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
pub(super) fn zero_pointer_leaves<'ctx, 'b, 'e: 'b>(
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
