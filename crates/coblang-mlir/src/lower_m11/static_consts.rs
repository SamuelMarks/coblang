//! Cohesive `static_consts` submodule for `lower_m11`.

use super::anylen_and_wire::emit_udf_returning_prologue;
use super::arg_marshaling::classify_explicit_attr_fields;
use super::call_resolution::emit_chaining_move_if_present;
use super::cancel_and_chain::emit_raw_memcpy;
use super::pointers_and_alloc::{any_len_global_sym, collect_prog_any_length_item_ids};
use super::{emit_entry_seed_alloca, emit_ptr_to_i64};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_spec_slice, emit_storage_ptr, finish_ok, keep_ok, keep_unit,
};
use crate::ops::{RtDispatchTarget, llvm_ptr_type};
use crate::storage_init::{ResolvedItemStorage, RootBackingKind, make_runtime_field_spec};
use coblang_common::{ByteOffset, DigitCount, Result, ScaleFactor};
use coblang_hir::{
    BinaryEndianness, DataCategory, ExceptionCheckMask, HirParamSource, HirPassingMode, HirPlace,
    HirRecursivity, HirStorageSection, HirType, Signedness, TruncationPolicy,
};
use coblang_rt_core::field_ops::RuntimeMoveSourceKind;
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::TypeAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::{IntegerType, Type};
use melior::ir::{Block, Location, Region, RegionLike, Value};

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
pub(super) fn fetch_any_numeric_formal_ptr_and_size<'ctx, 'b, 'e: 'b>(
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
pub(super) fn fetch_using_formal_param_ptr_and_size<'ctx, 'b, 'e: 'b>(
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
pub(super) fn bind_using_formal_param<'ctx, 'b, 'e: 'b>(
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
pub(super) fn bind_chaining_formal_param<'ctx, 'b, 'e: 'b>(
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
pub(super) fn emit_formal_params_prologue<'ctx, 'b, 'e: 'b>(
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
pub(super) fn format_live_symbol_hierarchy_and_type(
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
pub(super) fn build_live_symbol_wire_and_table(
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
pub(super) fn emit_live_symbol_addr_table<'ctx, 'b, 'e: 'b>(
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
pub(super) fn emit_live_symbol_table_registration<'ctx, 'b, 'e: 'b>(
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
pub(super) fn alloc_by_value_formal_buf<'ctx, 'b, 'e: 'b>(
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
pub(super) fn store_by_value_decimal_formal<'ctx, 'b, 'e: 'b>(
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
pub(super) fn store_by_value_big_endian_formal<'ctx, 'b, 'e: 'b>(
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
pub(super) fn decode_by_value_buffer_formal<'ctx, 'b, 'e: 'b>(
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
pub(super) fn materialize_by_value_formal<'ctx, 'b, 'e: 'b>(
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
pub(super) fn store_by_value_pointer_formal<'ctx, 'b, 'e: 'b>(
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
