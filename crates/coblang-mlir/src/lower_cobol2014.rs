//! ISO/IEC 1989:2014 (`OCCURS DYNAMIC`, `PROCEDURE DIVISION ... RAISING ...`, `USAGE FUNCTION-POINTER`) MLIR lowering.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use coblang_common::{DataItemId, DigitCount, Result, ScaleFactor, SourceSpan};
use coblang_hir::{
    BinaryEndianness, ExceptionCheckMask, HirDataItem, HirDeclRef, HirDynTableResizeMode,
    HirDynTableResizeStmt, HirDynamicTableSpec, HirEcDeclarativeRule, HirExpr, HirGlobalFlag,
    HirM20Stmt, HirPlace, HirProgram, HirRaisingSpec, HirStmt, HirType, Signedness,
    TruncationPolicy,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

use crate::lower_from_hir::{
    LoweredPlaceView, ModuleLowerState, ProgramLowerCtx, RefModBaseView, append_val,
    dummy_place_view, emit_const_slice, emit_i32, emit_i64, emit_rt_call, emit_spec_slice,
    emit_storage_ptr, eval_expr_as_i64_ok, finish_ok, keep_ok, keep_unit,
    lower_move_source_args_ok, lower_place_refmod, lower_place_view_ok,
};
use crate::ops::{
    CobolGobackOp, CobolStorageOp, GobackMode, RtDispatchTarget, StorageKind, llvm_ptr_type,
};
use crate::storage_init::make_runtime_field_spec;

/// Per-unit ISO-2014 lowering metadata extracted from [`HirProgram::entry_statements`].
#[derive(Debug, Clone, Default)]
pub(crate) struct UnitCobol2014Plan {
    /// Dynamic-capacity table specifications keyed by `table_item` [`DataItemId`].
    pub(crate) dyn_tables: BTreeMap<DataItemId, HirDynamicTableSpec>,
    /// Maps each dynamic table [`DataItemId`] and all subordinate descendant [`DataItemId`]s to the owning `table_item`.
    pub(crate) dyn_table_owner: BTreeMap<DataItemId, DataItemId>,
    /// Maps a single-child wrapper group [`DataItemId`] directly enclosing a dynamic table at offset `0` to `table_item`.
    pub(crate) dyn_wrapper_groups: BTreeMap<DataItemId, DataItemId>,
    /// Optional unit-level `PROCEDURE DIVISION ... RAISING ...` propagation contract.
    pub(crate) raising_spec: Option<HirRaisingSpec>,
}

impl UnitCobol2014Plan {
    /// Extracts [`UnitCobol2014Plan`] from `prog.entry_statements` and `prog.data_items`.
    ///
    /// # Arguments
    ///
    /// * `prog` - Enclosing [`HirProgram`].
    #[must_use]
    pub(crate) fn from_program(prog: &HirProgram) -> Self {
        let mut plan = Self::default();
        for stmt in &prog.entry_statements {
            if let HirStmt::M20(m) = stmt {
                match m.as_ref() {
                    HirM20Stmt::DynTableInit(spec) => {
                        let tid = spec.table_item;
                        let _ignored = plan.dyn_tables.insert(tid, (**spec).clone());
                        let _ignored = plan.dyn_table_owner.insert(tid, tid);
                    }
                    HirM20Stmt::UnitRaisingContract(rspec) => {
                        plan.raising_spec = Some((**rspec).clone());
                    }
                    _ => {}
                }
            }
        }
        if !plan.dyn_tables.is_empty() {
            for item in &prog.data_items {
                if let Some(pid) = item.parent
                    && let Some(&owner_tid) = plan.dyn_table_owner.get(&pid)
                {
                    let _ignored = plan.dyn_table_owner.insert(item.id, owner_tid);
                }
            }
            for &tid in plan.dyn_tables.keys() {
                if let Some(tbl_item) = prog.data_items.get(tid.as_u32() as usize)
                    && let Some(pid) = tbl_item.parent
                    && let Some(p_item) = prog.data_items.get(pid.as_u32() as usize)
                    && p_item.children.as_slice() == [tid]
                    && tbl_item.byte_offset == p_item.byte_offset
                {
                    let _ignored = plan.dyn_wrapper_groups.insert(pid, tid);
                }
            }
        }
        plan
    }
}

/// Emits 16-byte `[heap_ptr: !llvm.ptr, cur_cap: i64]` storage globals for every `OCCURS DYNAMIC` table in `plan`.
///
/// # Arguments
///
/// * `plan` - Extracted [`UnitCobol2014Plan`].
/// * `canon_sym` - Canonical mangled program symbol.
/// * `prog_loc` - Program MLIR [`Location`].
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `CobolStorageOp` construction fails.
pub(crate) fn emit_unit_dyntbl_globals(
    plan: &UnitCobol2014Plan,
    canon_sym: &str,
    prog_loc: Location<'_>,
    state: &ModuleLowerState<'_, '_>,
) -> Result<()> {
    for &tid in plan.dyn_tables.keys() {
        let sym = dyntbl_global_sym(canon_sym, tid);
        let op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &sym,
                storage_kind: StorageKind::Working,
                byte_size: 16,
                alignment: 8,
                init_bytes: &[0; 16],
            }
            .build(state.ctx, prog_loc),
            prog_loc,
        );
        let _ignored = state.module.body().append_operation(op);
    }
    finish_ok((), state)
}

/// Formats the 16-byte descriptor global symbol for dynamic table `tid` in `canon_sym`.
///
/// # Arguments
///
/// * `canon_sym` - Canonical mangled unit symbol.
/// * `tid` - Dynamic table [`DataItemId`].
#[must_use]
fn dyntbl_global_sym(canon_sym: &str, tid: DataItemId) -> String {
    format!("__cobol_dyntbl_{canon_sym}_{}", tid.as_u32())
}

/// Invokes `RtDispatchTarget::DynTblControl` (`op_code` `0..=6`) and optionally synchronizes `spec.capacity_item`.
///
/// # Arguments
///
/// * `spec` - Target [`HirDynamicTableSpec`].
/// * `op_and_sync` - `(op_code, sync_capacity_item)` pair.
/// * `arg_val` - `i64` operation argument.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if storage pointer, constant slice, or runtime dispatch emission fails.
pub(crate) fn emit_dyntbl_control_call<'ctx, 'b, 'e: 'b>(
    spec: &HirDynamicTableSpec,
    op_and_sync: (i32, bool),
    arg_val: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let (op_code, sync_cap) = op_and_sync;
    let sym = dyntbl_global_sym(&prog_ctx.canon_sym, spec.table_item);
    let handle_slot = emit_storage_ptr(&sym, 0, 8, block, prog_ctx, state, loc);
    let cap_slot = emit_storage_ptr(&sym, 8, 8, block, prog_ctx, state, loc);
    let packed_op = (i64::from(spec.elem_byte_len.max(1)) << 8) | i64::from(op_code & 0xFF);
    let packed_bounds = (i64::from(spec.max_to) << 32) | (i64::from(spec.min_from) & 0xFFFF_FFFF);
    let op_v = emit_i64(packed_op, block, prog_ctx, state, loc);
    let bounds_v = emit_i64(packed_bounds, block, prog_ctx, state, loc);
    let (proto_ptr, proto_len) =
        emit_const_slice(&spec.init_prototype_bytes, block, prog_ctx, state, loc);
    let res_ptr = emit_rt_call(
        RtDispatchTarget::DynTblControl,
        &[
            op_v,
            handle_slot,
            cap_slot,
            arg_val,
            bounds_v,
            proto_ptr,
            proto_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    if sync_cap {
        keep_unit(
            sync_dyntbl_capacity_item(spec, cap_slot, block, prog_ctx, state, loc),
            state,
        );
    }
    finish_ok(res_ptr, state)
}

/// Copies the updated 8-byte `i64` capacity from `cap_slot` into the user-visible `spec.capacity_item` data item.
///
/// # Arguments
///
/// * `spec` - Dynamic table specification.
/// * `cap_slot` - `!llvm.ptr` to the 8-byte `i64` capacity word inside `__cobol_dyntbl_*`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if place-view or decimal store emission fails.
fn sync_dyntbl_capacity_item<'ctx, 'b, 'e: 'b>(
    spec: &HirDynamicTableSpec,
    cap_slot: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let Some(cap_di) = prog_ctx
        .prog
        .data_items
        .get(spec.capacity_item.as_u32() as usize)
    else {
        return Ok(());
    };
    let cap_pl = HirPlace {
        item: spec.capacity_item,
        static_offset: cap_di.byte_offset,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: cap_di.ty.clone(),
        check_mask: ExceptionCheckMask::NONE,
        span: spec.span,
    };
    let cap_view = lower_place_view_ok(&cap_pl, block, prog_ctx, state);
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    if matches!(
        cap_di.ty,
        HirType::BinaryInt {
            byte_width: 8,
            scale: ScaleFactor::ZERO,
            endian: BinaryEndianness::Native,
            ..
        }
    ) && !state.target_endianness.is_big_endian()
    {
        let cur_cap = append_val(
            block,
            llvm::load(raw, cap_slot, i64_ty, loc, llvm::LoadStoreOptions::new()),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            cur_cap,
            cap_view.ptr,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        return Ok(());
    }
    let i64_ty_hir = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let src_spec = make_runtime_field_spec(i64_ty_hir, prog_ctx.prog.formatting);
    let (ssp, ssl) = emit_spec_slice(&src_spec, block, prog_ctx, state, loc);
    let (dsp, dsl) = emit_spec_slice(&cap_view.spec, block, prog_ctx, state, loc);
    let eight = emit_i64(8, block, prog_ctx, state, loc);
    let z0 = emit_i32(0, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecPushField,
        &[cap_slot, eight, ssp, ssl],
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecStore,
        &[cap_view.ptr, cap_view.len_i64, dsp, dsl, z0, z0, z0],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Lowers `HirM20Stmt::DynTableInit` (`op_code = 0`).
///
/// # Arguments
///
/// * `spec` - Lowered [`HirDynamicTableSpec`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR emission fails.
pub(crate) fn lower_dyntbl_init_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirDynamicTableSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let _ignored = keep_ok(
        emit_dyntbl_control_call(spec, (0, true), z64, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    finish_ok((), state)
}

/// Lowers `HirM20Stmt::DynTableResize` (`SET cap-name TO n` / `SET tbl UP/DOWN BY n`).
///
/// # Arguments
///
/// * `resize` - Lowered [`HirDynTableResizeStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if operand evaluation or runtime resize dispatch fails.
pub(crate) fn lower_dyntbl_resize_stmt<'ctx, 'b, 'e: 'b>(
    resize: &HirDynTableResizeStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let Some(spec) = prog_ctx
        .cobol2014
        .dyn_tables
        .get(&resize.table_item)
        .cloned()
    else {
        return Ok(());
    };
    let loc = state.loc_or_unknown(resize.span);
    let val_64 = eval_expr_as_i64_ok(&resize.operand, block, prog_ctx, state);
    let (op_code, arg_v) = match resize.mode {
        HirDynTableResizeMode::Absolute => (3, val_64),
        HirDynTableResizeMode::StepUp => (4, val_64),
        HirDynTableResizeMode::StepDown => {
            let z64 = emit_i64(0, block, prog_ctx, state, loc);
            let neg = append_val(block, arith::subi(z64, val_64, loc), prog_ctx.fallback_val);
            (4, neg)
        }
    };
    let _ignored = keep_ok(
        emit_dyntbl_control_call(&spec, (op_code, true), arg_v, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    finish_ok((), state)
}

/// Lowers `HirFreeTarget::DynamicTable` (`FREE dyn-tbl`, `op_code = 5`).
///
/// # Arguments
///
/// * `table_id` - Dynamic table [`DataItemId`].
/// * `span` - `FREE` statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR emission fails.
pub(crate) fn lower_dyntbl_free<'ctx, 'b, 'e: 'b>(
    table_id: DataItemId,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let Some(spec) = prog_ctx.cobol2014.dyn_tables.get(&table_id).cloned() else {
        return Ok(());
    };
    let loc = state.loc_or_unknown(span);
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let _ignored = keep_ok(
        emit_dyntbl_control_call(&spec, (5, true), z64, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    finish_ok((), state)
}

/// Intercepts [`HirPlace`] resolution in `lower_place_view_with_policy` when `place` references an `OCCURS DYNAMIC`
/// element, subordinate field, or single-child wrapper group.
///
/// # Arguments
///
/// * `place` - Candidate [`HirPlace`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if subscript evaluation, runtime table lookup, or `refmod` lowering fails.
pub(crate) fn try_lower_dyntbl_place_view<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Option<LoweredPlaceView<'ctx, 'b>>> {
    if prog_ctx.cobol2014.dyn_tables.is_empty() {
        return Ok(None);
    }
    if place.subscripts.is_empty()
        && let Some(spec) = prog_ctx
            .cobol2014
            .dyn_wrapper_groups
            .get(&place.item)
            .or(Some(&place.item))
            .and_then(|tbl_id| prog_ctx.cobol2014.dyn_tables.get(tbl_id).cloned())
    {
        return lower_dyntbl_whole_view(place, &spec, block, prog_ctx, state, loc).map(Some);
    }
    let Some((owner_tid, spec)) = prog_ctx
        .cobol2014
        .dyn_table_owner
        .get(&place.item)
        .and_then(|&tid| {
            prog_ctx
                .cobol2014
                .dyn_tables
                .get(&tid)
                .cloned()
                .map(|s| (tid, s))
        })
    else {
        return Ok(None);
    };
    let Some((sub_expr, _)) = place.subscripts.get(spec.dim_index) else {
        return Ok(None);
    };
    let sub_v = eval_expr_as_i64_ok(sub_expr, block, prog_ctx, state);
    let is_write = place
        .check_mask
        .contains(ExceptionCheckMask::DYN_TABLE_WRITE);
    let op_code = if is_write { 2 } else { 1 };
    let raw_ptr = keep_ok(
        emit_dyntbl_control_call(
            &spec,
            (op_code, is_write),
            sub_v,
            block,
            prog_ctx,
            state,
            loc,
        ),
        prog_ctx.fallback_val,
        state,
    );
    let elem_ptr = keep_ok(
        apply_dyntbl_subitem_and_inner_subscripts(
            place,
            (&spec, owner_tid),
            raw_ptr,
            block,
            prog_ctx,
            state,
            loc,
        ),
        prog_ctx.fallback_val,
        state,
    );
    let default_elem_bytes = spec.elem_byte_len.max(1);
    let elem_bytes = prog_ctx
        .storage
        .items
        .get(place.item.as_u32() as usize)
        .and_then(Option::as_ref)
        .map_or(default_elem_bytes, |it| it.elem_byte_len.max(1));
    let base_len = emit_i64(i64::from(elem_bytes), block, prog_ctx, state, loc);
    let (ptr, len_i64) = place.refmod.as_ref().map_or((elem_ptr, base_len), |rm| {
        let bv = RefModBaseView {
            ptr: elem_ptr,
            byte_len: base_len,
        };
        keep_ok(
            lower_place_refmod(place, rm, &bv, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        )
    });
    let root_id = prog_ctx
        .storage
        .items
        .get(place.item.as_u32() as usize)
        .and_then(Option::as_ref)
        .map(|it| it.root_id);
    finish_ok(
        Some(LoweredPlaceView {
            ptr,
            len_i64,
            spec: make_runtime_field_spec(place.effective_ty.clone(), prog_ctx.prog.formatting),
            root_id,
        }),
        state,
    )
}

/// Applies subordinate field byte offsets and any fixed inner dimensions beyond `spec.dim_index`.
///
/// # Arguments
///
/// * `place` - Subscripted [`HirPlace`].
/// * `tbl_meta` - `(spec, owner_tid)` pair.
/// * `elem_ptr` - Base `!llvm.ptr` of the resolved dynamic element.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if inner subscript expression evaluation fails.
fn apply_dyntbl_subitem_and_inner_subscripts<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    tbl_meta: (&HirDynamicTableSpec, DataItemId),
    mut elem_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let (spec, owner_tid) = tbl_meta;
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let tbl_off = prog_ctx
        .prog
        .data_items
        .get(owner_tid.as_u32() as usize)
        .map_or(0, |it: &HirDataItem| it.byte_offset.as_u32());
    let item_off = prog_ctx
        .prog
        .data_items
        .get(place.item.as_u32() as usize)
        .map_or(tbl_off, |it: &HirDataItem| it.byte_offset.as_u32());
    let rel_off = i64::from(item_off.saturating_sub(tbl_off));
    if rel_off > 0 {
        let off_v = emit_i64(rel_off, block, prog_ctx, state, loc);
        elem_ptr = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, elem_ptr, &[off_v], i8_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
    }
    let one64 = emit_i64(1, block, prog_ctx, state, loc);
    for (d_idx, (sub_e, stride)) in place.subscripts.iter().enumerate() {
        if d_idx == spec.dim_index {
            continue;
        }
        let iv = eval_expr_as_i64_ok(sub_e, block, prog_ctx, state);
        let zm = append_val(block, arith::subi(iv, one64, loc), prog_ctx.fallback_val);
        let st = emit_i64(i64::from((*stride).max(1)), block, prog_ctx, state, loc);
        let delta = append_val(block, arith::muli(zm, st, loc), prog_ctx.fallback_val);
        elem_ptr = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, elem_ptr, &[delta], i8_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
    }
    finish_ok(elem_ptr, state)
}

/// Builds a whole-table `(cur_ptr, cur_cap * elem_byte_len)` [`LoweredPlaceView`] for an unsubscripted dynamic table or wrapper group.
///
/// # Arguments
///
/// * `place` - Unsubscripted [`HirPlace`].
/// * `spec` - Dynamic table specification.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if descriptor loading or `refmod` lowering fails.
fn lower_dyntbl_whole_view<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    spec: &HirDynamicTableSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<LoweredPlaceView<'ctx, 'b>> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let sym = dyntbl_global_sym(&prog_ctx.canon_sym, spec.table_item);
    let handle_slot = emit_storage_ptr(&sym, 0, 8, block, prog_ctx, state, loc);
    let cap_slot = emit_storage_ptr(&sym, 8, 8, block, prog_ctx, state, loc);
    let raw_ptr = append_val(
        block,
        llvm::load(raw, handle_slot, ptr_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let cur_cap = append_val(
        block,
        llvm::load(raw, cap_slot, i64_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let (empty_ptr, _) = emit_const_slice(b"", block, prog_ctx, state, loc);
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let raw_i64 = crate::lower_m11::emit_ptr_to_i64(raw_ptr, block, prog_ctx, state, loc);
    let is_null = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, raw_i64, z64, loc),
        prog_ctx.fallback_val,
    );
    let base_ptr = append_val(
        block,
        arith::select(is_null, empty_ptr, raw_ptr, loc),
        prog_ctx.fallback_val,
    );
    let elem_v = emit_i64(
        i64::from(spec.elem_byte_len.max(1)),
        block,
        prog_ctx,
        state,
        loc,
    );
    let base_len = append_val(
        block,
        arith::muli(cur_cap, elem_v, loc),
        prog_ctx.fallback_val,
    );
    let (ptr, len_i64) = place.refmod.as_ref().map_or((base_ptr, base_len), |rm| {
        let bv = RefModBaseView {
            ptr: base_ptr,
            byte_len: base_len,
        };
        keep_ok(
            lower_place_refmod(place, rm, &bv, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        )
    });
    finish_ok(
        LoweredPlaceView {
            ptr,
            len_i64,
            spec: make_runtime_field_spec(place.effective_ty.clone(), prog_ctx.prog.formatting),
            root_id: None,
        },
        state,
    )
}

/// Resizes and copies into a whole dynamic-capacity wrapper group on `MOVE src TO dyn-grp` (`op_code = 6`).
///
/// # Arguments
///
/// * `src` - Source [`HirExpr`].
/// * `dst` - Destination [`HirPlace`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if source lowering, table resize, or `MoveDesc` emission fails.
pub(crate) fn try_lower_dyntbl_whole_group_move<'ctx, 'b, 'e: 'b>(
    src: &HirExpr,
    dst: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<bool> {
    if !dst.subscripts.is_empty() || dst.refmod.is_some() {
        return Ok(false);
    }
    let Some(spec) = prog_ctx
        .cobol2014
        .dyn_wrapper_groups
        .get(&dst.item)
        .or(Some(&dst.item))
        .and_then(|tbl_id| prog_ctx.cobol2014.dyn_tables.get(tbl_id).cloned())
    else {
        return Ok(false);
    };
    let (kind_v, payload_ptr, payload_len, spec_ptr, spec_len) =
        lower_move_source_args_ok(src, block, prog_ctx, state, loc);
    let _ignored = keep_ok(
        emit_dyntbl_control_call(&spec, (6, true), payload_len, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let dst_view = keep_ok(
        lower_dyntbl_whole_view(dst, &spec, block, prog_ctx, state, loc),
        dummy_place_view(prog_ctx),
        state,
    );
    let (dst_spec_ptr, dst_spec_len) = emit_spec_slice(&dst_view.spec, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::MoveDesc,
        &[
            kind_v,
            payload_ptr,
            payload_len,
            spec_ptr,
            spec_len,
            dst_view.ptr,
            dst_view.len_i64,
            dst_spec_ptr,
            dst_spec_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok(true, state)
}

/// Emits ISO-2014 `PROCEDURE DIVISION ... RAISING ...` unhandled-exception propagation into `resume_slot` (`-2`).
///
/// # Arguments
///
/// * `rspec` - Unit [`HirRaisingSpec`].
/// * `ec_id` - Raised `ExceptionCode::to_abi_id()` `i32` SSA value.
/// * `resume_slot` - Stack `i32` slot storing post-check disposition.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if predicate evaluation or runtime propagation call fails.
pub(crate) fn emit_raising_unhandled_fallback<'ctx, 'b, 'e: 'b>(
    rspec: &HirRaisingSpec,
    ec_id: Value<'ctx, 'b>,
    resume_slot: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let raw = state.ctx.raw();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let synth_rule = HirEcDeclarativeRule {
        target: HirDeclRef {
            owner_unit: prog_ctx.prog.id,
            proc_start: coblang_common::ProcedureId::new(0),
            proc_end: coblang_common::ProcedureId::new(0),
        },
        visibility: HirGlobalFlag::Local,
        ec_codes: rspec.ec_codes.clone(),
        oo_exception_classes: rspec.oo_classes.clone(),
    };
    let matched_i1 = keep_ok(
        crate::lower_m13::emit_rule_ec_match(&synth_rule, ec_id, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let permitted_i32 = append_val(
        block,
        arith::extui(matched_i1, i32_ty, loc),
        prog_ctx.fallback_val,
    );
    let prop_res = emit_rt_call(
        RtDispatchTarget::M13PropagateRaising,
        &[ec_id, permitted_i32],
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = block.append_operation(llvm::store(
        raw,
        prop_res,
        resume_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    finish_ok((), state)
}

/// Emits `scf.if (resume_val == -2) { cobol.goback { mode = "goback" } }` before fatal `CobolStopRunOp` handling.
///
/// # Arguments
///
/// * `resume_val` - Loaded `i32` disposition from `resume_slot`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `CobolGobackOp` construction fails.
pub(crate) fn emit_raising_goback_if_propagated<'ctx, 'b, 'e: 'b>(
    resume_val: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if prog_ctx.cobol2014.raising_spec.is_none() {
        return Ok(());
    }
    let raw = state.ctx.raw();
    let neg_two = emit_i32(-2, block, prog_ctx, state, loc);
    let is_prop = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, resume_val, neg_two, loc),
        prog_ctx.fallback_val,
    );
    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    let gb_op = crate::ops::unwrap_built_op(
        CobolGobackOp {
            mode: GobackMode::Goback,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = then_blk.append_operation(gb_op);
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));
    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(is_prop, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}
