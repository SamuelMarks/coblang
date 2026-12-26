//! Cohesive `op_lowering` submodule for `lower_to_llvm`.

use super::block_rewriter::{emit_reusable_entry_alloca, store_array_elem};
use super::entry_and_globals::emit_raw_byte_global;
use super::runtime_decls::{build_op, record_ssa_results};
use super::{
    BlockTermination, DisplayStackArrays, FnCursor, GlobalMutability, LlvmRewriteState,
    ScratchSlotRole, append_res0, emit_addressof, op_in, read_i32_array_attr, read_i64_attr,
    read_str_attr,
};
use crate::cfg_perform::ACTION_GOBACK;
use crate::ops::llvm_ptr_type;
use coblang_common::TargetOsFamily;
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::llvm::LoadStoreOptions;
use melior::dialect::{arith, cf, func, llvm};
use melior::ir::attribute::{
    FlatSymbolRefAttribute, IntegerAttribute, StringAttribute, TypeAttribute,
};
use melior::ir::block::BlockLike;
use melior::ir::operation::{OperationBuilder, OperationLike};
use melior::ir::r#type::{FunctionType, IntegerType};
use melior::ir::{
    Block, BlockRef, Location, OperationRef, Region, RegionLike, Type, Value, ValueLike,
};

/// Populates element `idx` across all four `DisplayStackArrays` for `op`.
///
/// # Arguments
///
/// * `op` - Source `cobol.display` operation.
/// * `idx` - Zero-based operand item index.
/// * `meta` - Tuple `(kind_tag, scale_val)` for item `idx`.
/// * `arrays` - Destination [`DisplayStackArrays`].
/// * `cursor` - Active function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn populate_display_slot<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    idx: usize,
    meta: (i64, i64),
    arrays: &DisplayStackArrays<'ctx, 'a>,
    cursor: &FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let i8_ty: Type<'_> = IntegerType::new(raw, 8).into();
    let i16_ty: Type<'_> = IntegerType::new(raw, 16).into();
    let usize_ty = rw.usize_ty();

    let p_val = op_in(op, idx * 2, cursor, cursor.null_ptr);
    let l_val = op_in(op, idx * 2 + 1, cursor, cursor.zero_i32);
    let l_usize = rw.coerce_to_usize(l_val, cursor.current_block, cursor.zero_i32, loc);
    let idx_i32 = i32::try_from(idx).unwrap_or(0);

    let k_val = append_res0(
        cursor.current_block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, meta.0).into(), loc),
        cursor.zero_i32,
    );
    let s_val = append_res0(
        cursor.current_block,
        arith::constant(raw, IntegerAttribute::new(i16_ty, meta.1).into(), loc),
        cursor.zero_i32,
    );

    let blk = cursor.current_block;
    store_array_elem(rw, blk, arrays.ptrs, idx_i32, ptr_ty, p_val, loc);
    store_array_elem(rw, blk, arrays.lens, idx_i32, usize_ty, l_usize, loc);
    store_array_elem(rw, blk, arrays.kinds, idx_i32, i8_ty, k_val, loc);
    store_array_elem(rw, blk, arrays.scales, idx_i32, i16_ty, s_val, loc);
}

/// Lowers `cobol.display` into stack descriptor arrays + `@coblang_rt_display` call.
///
/// # Arguments
///
/// * `op` - `cobol.display` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn lower_display_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let i8_ty: Type<'_> = IntegerType::new(raw, 8).into();
    let i16_ty: Type<'_> = IntegerType::new(raw, 16).into();
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let usize_ty = rw.usize_ty();

    let device = read_i64_attr(op, "device");
    let advancing = read_i64_attr(op, "advancing");
    let kinds = read_i32_array_attr(op, "item_kinds");
    let scales = read_i32_array_attr(op, "item_scales");
    let count = op.operand_count() / 2;
    let alloc_count = i64::try_from(count.max(1)).unwrap_or(1);

    let arrays = DisplayStackArrays {
        ptrs: emit_reusable_entry_alloca(
            rw,
            cursor,
            ScratchSlotRole::DisplayPtrs,
            alloc_count,
            ptr_ty,
            loc,
        ),
        lens: emit_reusable_entry_alloca(
            rw,
            cursor,
            ScratchSlotRole::DisplayLens,
            alloc_count,
            usize_ty,
            loc,
        ),
        kinds: emit_reusable_entry_alloca(
            rw,
            cursor,
            ScratchSlotRole::DisplayKinds,
            alloc_count,
            i8_ty,
            loc,
        ),
        scales: emit_reusable_entry_alloca(
            rw,
            cursor,
            ScratchSlotRole::DisplayScales,
            alloc_count,
            i16_ty,
            loc,
        ),
    };

    for idx in 0..count {
        let k_raw = i64::from(kinds.get(idx).copied().unwrap_or(0));
        let s_raw = i64::from(scales.get(idx).copied().unwrap_or(0));
        populate_display_slot(op, idx, (k_raw, s_raw), &arrays, cursor, rw, loc);
    }

    let dev_val = append_res0(
        cursor.current_block,
        arith::constant(raw, IntegerAttribute::new(i32_ty, device).into(), loc),
        cursor.zero_i32,
    );
    let adv_val = append_res0(
        cursor.current_block,
        arith::constant(raw, IntegerAttribute::new(i32_ty, advancing).into(), loc),
        cursor.zero_i32,
    );
    let cnt_val = append_res0(
        cursor.current_block,
        arith::constant(
            raw,
            IntegerAttribute::new(usize_ty, i64::try_from(count).unwrap_or(0)).into(),
            loc,
        ),
        cursor.zero_i32,
    );

    let _ignored = cursor.current_block.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, "coblang_rt_display"),
        &[
            dev_val,
            adv_val,
            arrays.ptrs,
            arrays.lens,
            arrays.kinds,
            arrays.scales,
            cnt_val,
        ],
        &[i32_ty],
        loc,
    ));
}

/// Lowers `cobol.call` (static intra-module call or dynamic `coblang_rt_call_dynamic` call).
///
/// # Arguments
///
/// * `op` - `cobol.call` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn lower_call_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &FnCursor<'a, 'ctx>,
    rw: &mut LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let usize_ty = rw.usize_ty();

    let dispatch = read_str_attr(op, "dispatch");
    let callee = read_str_attr(op, "callee");
    let rc_ptr = emit_addressof(
        rw.ctx,
        cursor.current_block,
        &cursor.rc_slot_sym,
        cursor.null_ptr,
        loc,
    );

    if dispatch == "static" {
        let _ignored = cursor.current_block.append_operation(func::call(
            raw,
            FlatSymbolRefAttribute::new(raw, "coblang_rt_enter_call"),
            &[],
            &[],
            loc,
        ));
        let callee_rc = append_res0(
            cursor.current_block,
            func::call(
                raw,
                FlatSymbolRefAttribute::new(raw, &callee),
                &[],
                &[i32_ty],
                loc,
            ),
            cursor.zero_i32,
        );
        let _ignored = cursor.current_block.append_operation(func::call(
            raw,
            FlatSymbolRefAttribute::new(raw, "coblang_rt_leave_call"),
            &[],
            &[],
            loc,
        ));
        let _ignored = cursor.current_block.append_operation(llvm::store(
            raw,
            callee_rc,
            rc_ptr,
            loc,
            LoadStoreOptions::new(),
        ));
    } else {
        let id = rw.dyn_name_counter;
        rw.dyn_name_counter = rw.dyn_name_counter.saturating_add(1);
        let name_sym = format!("__coblang_call_name_{id}");
        let name_bytes = callee.as_bytes();
        let backing = if name_bytes.is_empty() {
            b" "
        } else {
            name_bytes
        };
        emit_raw_byte_global(
            rw,
            &name_sym,
            backing,
            1,
            1,
            GlobalMutability::ReadOnly,
            loc,
        );

        let name_ptr = emit_addressof(
            rw.ctx,
            cursor.current_block,
            &name_sym,
            cursor.null_ptr,
            loc,
        );
        let name_len = append_res0(
            cursor.current_block,
            arith::constant(
                raw,
                IntegerAttribute::new(usize_ty, i64::try_from(name_bytes.len()).unwrap_or(0))
                    .into(),
                loc,
            ),
            cursor.zero_i32,
        );
        let _ignored = cursor.current_block.append_operation(func::call(
            raw,
            FlatSymbolRefAttribute::new(raw, "coblang_rt_call_dynamic"),
            &[name_ptr, name_len, rc_ptr],
            &[i32_ty],
            loc,
        ));
    }
}

/// Lowers `cobol.stop_run` into `@coblang_rt_prepare_stop_run` + `@exit` + `cf.br ^exit`.
///
/// # Arguments
///
/// * `op` - `cobol.stop_run` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn lower_stop_run_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let status = op_in(op, 0, cursor, cursor.zero_i32);

    let prepared = append_res0(
        cursor.current_block,
        func::call(
            raw,
            FlatSymbolRefAttribute::new(raw, "coblang_rt_prepare_stop_run"),
            &[status],
            &[i32_ty],
            loc,
        ),
        status,
    );
    let _ignored = cursor.current_block.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, rw.exit_fn_sym()),
        &[prepared],
        &[],
        loc,
    ));
    let _ignored = cursor
        .current_block
        .append_operation(cf::br(&cursor.exit_block, &[], loc));
    cursor.termination = BlockTermination::Terminated;
}

/// Sign-extends `val` to `i64` if its integer bitwidth is smaller than 64 bits.
///
/// # Arguments
///
/// * `raw` - MLIR context.
/// * `val` - Integer SSA value (`i32` or `i64`).
/// * `i64_ty` - Target `i64` type.
/// * `block` - Current insertion block.
/// * `fallback` - Dominated `i64` fallback.
/// * `loc` - Source location.
pub(super) fn coerce_to_i64<'a, 'ctx>(
    val: Value<'ctx, 'a>,
    i64_ty: Type<'ctx>,
    block: BlockRef<'ctx, 'a>,
    fallback: Value<'ctx, 'a>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'a> {
    if val.r#type() == i64_ty {
        val
    } else {
        append_res0(block, arith::extsi(val, i64_ty, loc), fallback)
    }
}

/// Lowers `cobol.subscript` to 1-based stride offset calculation + `llvm.getelementptr`.
///
/// # Arguments
///
/// * `op` - `cobol.subscript` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn lower_subscript_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let i64_ty: Type<'_> = IntegerType::new(raw, 64).into();
    let i8_ty: Type<'_> = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(rw.ctx);

    let base_ptr = op_in(op, 0, cursor, cursor.null_ptr);
    let strides = read_i32_array_attr(op, "strides");
    let one_64 = append_res0(
        cursor.current_block,
        arith::constant(raw, IntegerAttribute::new(i64_ty, 1).into(), loc),
        cursor.zero_i32,
    );
    let mut total_off = append_res0(
        cursor.current_block,
        arith::constant(raw, IntegerAttribute::new(i64_ty, 0).into(), loc),
        cursor.zero_i32,
    );

    for (dim_idx, &stride_i32) in strides.iter().enumerate() {
        let raw_idx = op_in(op, dim_idx + 1, cursor, one_64);
        let idx_val = coerce_to_i64(raw_idx, i64_ty, cursor.current_block, one_64, loc);
        let zero_based = append_res0(
            cursor.current_block,
            arith::subi(idx_val, one_64, loc),
            one_64,
        );
        let stride_64 = append_res0(
            cursor.current_block,
            arith::constant(
                raw,
                IntegerAttribute::new(i64_ty, i64::from(stride_i32)).into(),
                loc,
            ),
            one_64,
        );
        let scaled = append_res0(
            cursor.current_block,
            arith::muli(zero_based, stride_64, loc),
            one_64,
        );
        total_off = append_res0(
            cursor.current_block,
            arith::addi(total_off, scaled, loc),
            one_64,
        );
    }

    let gep = llvm::get_element_ptr_dynamic(raw, base_ptr, &[total_off], i8_ty, ptr_ty, loc);
    let elem_ptr = append_res0(cursor.current_block, gep, base_ptr);
    record_ssa_results(op, &[elem_ptr], cursor);
}

/// Lowers `cobol.refmod` to `(ptr + max(0, off - 1), opt_len.unwrap_or(max(0, base_len - (off - 1))))`.
///
/// # Arguments
///
/// * `op` - `cobol.refmod` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn lower_refmod_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let i64_ty: Type<'_> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(rw.ctx);

    let z64 = append_res0(
        cursor.current_block,
        arith::constant(raw, IntegerAttribute::new(i64_ty, 0).into(), loc),
        cursor.zero_i32,
    );
    let one_64 = append_res0(
        cursor.current_block,
        arith::constant(raw, IntegerAttribute::new(i64_ty, 1).into(), loc),
        cursor.zero_i32,
    );

    let view_ptr = op_in(op, 0, cursor, cursor.null_ptr);
    let base_len_raw = op_in(op, 1, cursor, z64);
    let base_len = coerce_to_i64(base_len_raw, i64_ty, cursor.current_block, z64, loc);
    let one_based_raw = op_in(op, 2, cursor, one_64);
    let one_based = coerce_to_i64(one_based_raw, i64_ty, cursor.current_block, one_64, loc);
    let has_len = op.operand_count() >= 4;
    let char_width = read_str_attr(op, "char_width");

    if char_width == "2" {
        let opt_char_len = has_len.then(|| {
            let len_raw = op_in(op, 3, cursor, z64);
            coerce_to_i64(len_raw, i64_ty, cursor.current_block, z64, loc)
        });
        let (sliced_ptr, final_len) = crate::lower_m17::lower_utf16_refmod_llvm(
            raw,
            cursor.current_block,
            (view_ptr, base_len, one_based, opt_char_len),
            rw.ctx,
            z64,
            loc,
        );
        record_ssa_results(op, &<[_; 2]>::from((sliced_ptr, final_len)), cursor);
        return;
    }

    if char_width == "utf8" {
        let opt_char_cnt = has_len.then(|| {
            let len_raw = op_in(op, 3, cursor, z64);
            coerce_to_i64(len_raw, i64_ty, cursor.current_block, z64, loc)
        });
        let (sliced_ptr, final_len) = lower_utf8_refmod_llvm(
            rw,
            cursor.current_block,
            (view_ptr, base_len, one_based, opt_char_cnt),
            ptr_ty,
            z64,
            loc,
        );
        record_ssa_results(op, &<[_; 2]>::from((sliced_ptr, final_len)), cursor);
        return;
    }

    let req_len_opt = has_len.then(|| {
        let len_raw = op_in(op, 3, cursor, z64);
        coerce_to_i64(len_raw, i64_ty, cursor.current_block, z64, loc)
    });
    let is_checked = read_str_attr(op, "bounds_mode") == "checked";
    let (sliced_ptr, final_len) = if is_checked {
        clamp_byte_refmod_slice_llvm(
            raw,
            cursor.current_block,
            (view_ptr, base_len, one_based, req_len_opt),
            ptr_ty,
            z64,
            loc,
        )
    } else {
        unchecked_byte_refmod_slice_llvm(
            raw,
            cursor.current_block,
            (view_ptr, base_len, one_based, req_len_opt),
            ptr_ty,
            z64,
            loc,
        )
    };
    record_ssa_results(op, &<[_; 2]>::from((sliced_ptr, final_len)), cursor);
}

/// Computes unchecked 1-based byte-offset reference modification `(ptr + max(0, off - 1), req_len.unwrap_or(max(0, base_len - off)))`.
///
/// # Arguments
///
/// * `raw` - Raw Melior MLIR [`melior::Context`].
/// * `block` - Target LLVM block.
/// * `slice_args` - `(view_ptr, base_len, one_based, req_len_opt)` operands.
/// * `ptr_ty` - Opaque `!llvm.ptr` type.
/// * `z64` - Fallback zero `i64` SSA value.
/// * `loc` - Source location.
pub(super) fn unchecked_byte_refmod_slice_llvm<'ctx, 'a>(
    raw: &'ctx melior::Context,
    block: BlockRef<'ctx, 'a>,
    slice_args: (
        Value<'ctx, 'a>,
        Value<'ctx, 'a>,
        Value<'ctx, 'a>,
        Option<Value<'ctx, 'a>>,
    ),
    ptr_ty: Type<'ctx>,
    z64: Value<'ctx, 'a>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'a>, Value<'ctx, 'a>) {
    let (view_ptr, base_len, one_based, req_len_opt) = slice_args;
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let one_64 = append_res0(
        block,
        arith::constant(raw, IntegerAttribute::new(i64_ty, 1).into(), loc),
        z64,
    );
    let raw_off = append_res0(block, arith::subi(one_based, one_64, loc), z64);
    let is_neg = append_res0(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, raw_off, z64, loc),
        z64,
    );
    let non_neg_off = append_res0(block, arith::select(is_neg, z64, raw_off, loc), z64);
    let gep = llvm::get_element_ptr_dynamic(raw, view_ptr, &[non_neg_off], i8_ty, ptr_ty, loc);
    let sliced_ptr = append_res0(block, gep, view_ptr);
    let final_len = req_len_opt.map_or_else(
        || {
            let rem = append_res0(block, arith::subi(base_len, non_neg_off, loc), z64);
            let rem_neg = append_res0(
                block,
                arith::cmpi(raw, CmpiPredicate::Slt, rem, z64, loc),
                z64,
            );
            append_res0(block, arith::select(rem_neg, z64, rem, loc), z64)
        },
        |req_len| {
            let len_neg = append_res0(
                block,
                arith::cmpi(raw, CmpiPredicate::Slt, req_len, z64, loc),
                z64,
            );
            append_res0(block, arith::select(len_neg, z64, req_len, loc), z64)
        },
    );
    (sliced_ptr, final_len)
}

/// Clamps 1-based byte-offset reference modification `(view_ptr, base_len, one_based, req_len_opt)`.
///
/// # Arguments
///
/// * `raw` - Raw Melior MLIR [`melior::Context`].
/// * `block` - Target LLVM block.
/// * `slice_args` - `(view_ptr, base_len, one_based, req_len_opt)` operands.
/// * `ptr_ty` - Opaque `!llvm.ptr` type.
/// * `z64` - Fallback zero `i64` SSA value.
/// * `loc` - Source location.
pub(super) fn clamp_byte_refmod_slice_llvm<'ctx, 'a>(
    raw: &'ctx melior::Context,
    block: BlockRef<'ctx, 'a>,
    slice_args: (
        Value<'ctx, 'a>,
        Value<'ctx, 'a>,
        Value<'ctx, 'a>,
        Option<Value<'ctx, 'a>>,
    ),
    ptr_ty: Type<'ctx>,
    z64: Value<'ctx, 'a>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'a>, Value<'ctx, 'a>) {
    let (view_ptr, base_len, one_based, req_len_opt) = slice_args;
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let one_64 = append_res0(
        block,
        arith::constant(raw, IntegerAttribute::new(i64_ty, 1).into(), loc),
        z64,
    );
    let raw_off = append_res0(block, arith::subi(one_based, one_64, loc), z64);
    let is_neg = append_res0(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, raw_off, z64, loc),
        z64,
    );
    let non_neg_off = append_res0(block, arith::select(is_neg, z64, raw_off, loc), z64);
    let over_base = append_res0(
        block,
        arith::cmpi(raw, CmpiPredicate::Sgt, non_neg_off, base_len, loc),
        z64,
    );
    let clamped_off = append_res0(
        block,
        arith::select(over_base, base_len, non_neg_off, loc),
        z64,
    );
    let gep = llvm::get_element_ptr_dynamic(raw, view_ptr, &[clamped_off], i8_ty, ptr_ty, loc);
    let sliced_ptr = append_res0(block, gep, view_ptr);

    let rem = append_res0(block, arith::subi(base_len, clamped_off, loc), z64);
    let rem_neg = append_res0(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, rem, z64, loc),
        z64,
    );
    let max_rem = append_res0(block, arith::select(rem_neg, z64, rem, loc), z64);
    let final_len = req_len_opt.map_or(max_rem, |req_len| {
        let len_neg = append_res0(
            block,
            arith::cmpi(raw, CmpiPredicate::Slt, req_len, z64, loc),
            z64,
        );
        let non_neg_len = append_res0(block, arith::select(len_neg, z64, req_len, loc), z64);
        let len_over = append_res0(
            block,
            arith::cmpi(raw, CmpiPredicate::Sgt, non_neg_len, max_rem, loc),
            z64,
        );
        append_res0(
            block,
            arith::select(len_over, max_rem, non_neg_len, loc),
            z64,
        )
    });
    (sliced_ptr, final_len)
}

/// Lowers `PIC U` (`UTF-8` character-indexed) reference modification to runtime C-ABI calls.
///
/// # Arguments
///
/// * `rw` - Module rewrite state.
/// * `block` - Target LLVM block.
/// * `slice_args` - `(view_ptr, base_len, one_based, opt_char_cnt)` operands.
/// * `ptr_ty` - Opaque `!llvm.ptr` type.
/// * `z64` - Fallback zero `i64` SSA value.
/// * `loc` - Source location.
pub(super) fn lower_utf8_refmod_llvm<'ctx, 'a>(
    rw: &LlvmRewriteState<'ctx>,
    block: BlockRef<'ctx, 'a>,
    slice_args: (
        Value<'ctx, 'a>,
        Value<'ctx, 'a>,
        Value<'ctx, 'a>,
        Option<Value<'ctx, 'a>>,
    ),
    ptr_ty: Type<'ctx>,
    z64: Value<'ctx, 'a>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'a>, Value<'ctx, 'a>) {
    let raw = rw.ctx.raw();
    let (view_ptr, base_len, one_based, opt_char_cnt) = slice_args;
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let base_len_usize = rw.coerce_to_usize(base_len, block, z64, loc);
    let off_call = func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, "coblang_rt_utf8_refmod_off"),
        &[view_ptr, base_len_usize, one_based],
        &[i64_ty],
        loc,
    );
    let byte_off = append_res0(block, off_call, z64);
    let gep = llvm::get_element_ptr_dynamic(raw, view_ptr, &[byte_off], i8_ty, ptr_ty, loc);
    let sliced_ptr = append_res0(block, gep, view_ptr);
    let char_cnt = opt_char_cnt.unwrap_or_else(|| {
        append_res0(
            block,
            arith::constant(raw, IntegerAttribute::new(i64_ty, -1).into(), loc),
            z64,
        )
    });
    let len_call = func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, "coblang_rt_utf8_refmod_len"),
        &[view_ptr, base_len_usize, byte_off, char_cnt],
        &[i64_ty],
        loc,
    );
    let final_len = append_res0(block, len_call, z64);
    (sliced_ptr, final_len)
}

/// Lowers `cobol.rt_dispatch` directly to `func.call @<callee>(operands...)`, coercing `usize` scalar parameters and branching to `@exit(1)` / `@posix_exit(1)` on fatal bound traps.
///
/// # Arguments
///
/// * `op` - `cobol.rt_dispatch` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn lower_rt_dispatch_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let callee = read_str_attr(op, "callee");
    let usize_ty = rw.usize_ty();
    let sig_opt = rw.rt_fn_sigs.get(&callee);
    let mut mapped_ops = Vec::with_capacity(op.operand_count());
    for idx in 0..op.operand_count() {
        let mut val = op_in(op, idx, cursor, cursor.zero_i32);
        if sig_opt
            .and_then(|sig| sig.get(idx))
            .is_some_and(|&expected_ty| expected_ty == usize_ty && val.r#type() != usize_ty)
        {
            val = rw.coerce_to_usize(val, cursor.current_block, cursor.zero_i32, loc);
        }
        mapped_ops.push(val);
    }
    let res_tys: Vec<_> = (0..op.result_count())
        .filter_map(|r_idx| op.result(r_idx).ok().map(|r| r.r#type()))
        .collect();
    let call_op = func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, &callee),
        &mapped_ops,
        &res_tys,
        loc,
    );
    if res_tys.is_empty() {
        let _ignored = cursor.current_block.append_operation(call_op);
    } else {
        let rv = append_res0(cursor.current_block, call_op, cursor.zero_i32);
        record_ssa_results(op, &[rv], cursor);
        if matches!(
            callee.as_str(),
            "coblang_rt_check_odo"
                | "coblang_rt_check_sub"
                | "coblang_rt_check_refmod"
                | "coblang_rt_check_based"
        ) {
            let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
            let one_i32 = append_res0(
                cursor.current_block,
                arith::constant(raw, IntegerAttribute::new(i32_ty, 1).into(), loc),
                cursor.zero_i32,
            );
            let is_fatal_exit = append_res0(
                cursor.current_block,
                arith::cmpi(raw, CmpiPredicate::Eq, rv, one_i32, loc),
                cursor.zero_i32,
            );
            let abort_blk = cursor.region.append_block(Block::new(&[]));
            let cont_blk = cursor.region.append_block(Block::new(&[]));
            let _ignored = cursor.current_block.append_operation(cf::cond_br(
                raw,
                is_fatal_exit,
                &abort_blk,
                &cont_blk,
                &[],
                &[],
                loc,
            ));
            let _ignored = abort_blk.append_operation(func::call(
                raw,
                FlatSymbolRefAttribute::new(raw, rw.exit_fn_sym()),
                &[one_i32],
                &[],
                loc,
            ));
            let _ignored = abort_blk.append_operation(cf::br(&cursor.exit_block, &[], loc));
            cursor.current_block = cont_blk;
        }
    }
}

/// Lowers `cobol.goback` (`para_fallthrough` normal `0`, `goback` unconditional `-1`, and `exit_program` subprogram return).
///
/// # Arguments
///
/// * `op` - `cobol.goback` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn lower_goback_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let mode = read_str_attr(op, "mode");
    if mode == "para_fallthrough" {
        let _ignored = cursor
            .current_block
            .append_operation(cf::br(&cursor.exit_block, &[], loc));
        cursor.termination = BlockTermination::Terminated;
    } else if mode == "exit_program" {
        let is_sub_i32 = append_res0(
            cursor.current_block,
            func::call(
                raw,
                FlatSymbolRefAttribute::new(raw, "coblang_rt_is_subprogram"),
                &[],
                &[i32_ty],
                loc,
            ),
            cursor.zero_i32,
        );
        let is_sub_i1 = append_res0(
            cursor.current_block,
            arith::cmpi(raw, CmpiPredicate::Ne, is_sub_i32, cursor.zero_i32, loc),
            cursor.zero_i32,
        );
        let ret_sub_blk = cursor.region.append_block(Block::new(&[]));
        let cont_blk = cursor.region.append_block(Block::new(&[]));
        let _ignored = cursor.current_block.append_operation(cf::cond_br(
            raw,
            is_sub_i1,
            &ret_sub_blk,
            &cont_blk,
            &[],
            &[],
            loc,
        ));
        if let Some(slot) = cursor.para_goback_slot {
            let neg_one = append_res0(
                ret_sub_blk,
                arith::constant(
                    raw,
                    IntegerAttribute::new(i32_ty, i64::from(ACTION_GOBACK)).into(),
                    loc,
                ),
                cursor.zero_i32,
            );
            let _ignored = ret_sub_blk.append_operation(llvm::store(
                raw,
                neg_one,
                slot,
                loc,
                LoadStoreOptions::new(),
            ));
        }
        let _ignored = ret_sub_blk.append_operation(cf::br(&cursor.exit_block, &[], loc));
        cursor.current_block = cont_blk;
        cursor.termination = BlockTermination::Open;
    } else {
        if let Some(slot) = cursor.para_goback_slot {
            let neg_one = append_res0(
                cursor.current_block,
                arith::constant(
                    raw,
                    IntegerAttribute::new(i32_ty, i64::from(ACTION_GOBACK)).into(),
                    loc,
                ),
                cursor.zero_i32,
            );
            let _ignored = cursor.current_block.append_operation(llvm::store(
                raw,
                neg_one,
                slot,
                loc,
                LoadStoreOptions::new(),
            ));
        }
        let _ignored = cursor
            .current_block
            .append_operation(cf::br(&cursor.exit_block, &[], loc));
        cursor.termination = BlockTermination::Terminated;
    }
}

/// Emits C `@main(i32 %arg_count, !llvm.ptr %arg_values) -> i32` calling `@cob_init`, `@<primary_sym>`, and `@cob_tidy`.
///
/// # Arguments
///
/// * `rw` - Module rewrite state.
/// * `primary_sym` - Canonical mangled entrypoint of the first top-level COBOL program.
pub(super) fn emit_main_wrapper(rw: &LlvmRewriteState<'_>, primary_sym: &str) {
    let raw = rw.ctx.raw();
    let loc = rw.ctx.unknown_location();
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let ptr_ty = llvm_ptr_type(rw.ctx);

    let main_ty = FunctionType::new(raw, &[i32_ty, ptr_ty], &[i32_ty]);
    let region = Region::new();
    let blk = region.append_block(Block::new(&[(i32_ty, loc), (ptr_ty, loc)]));

    let args_vec: Vec<Value<'_, '_>> = (0..blk.argument_count())
        .filter_map(|a_idx| blk.argument(a_idx).ok().map(Into::into))
        .collect();
    let _ignored = blk.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, "cob_init"),
        &args_vec,
        &[],
        loc,
    ));
    let call_prog = blk.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, primary_sym),
        &[],
        &[i32_ty],
        loc,
    ));
    let ret_vals: Vec<Value<'_, '_>> = (0..call_prog.result_count())
        .filter_map(|r_idx| call_prog.result(r_idx).ok().map(Into::into))
        .collect();
    let _ignored = blk.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, "cob_tidy"),
        &[],
        &[],
        loc,
    ));
    let _ignored = blk.append_operation(func::r#return(&ret_vals, loc));

    let main_fn = func::func(
        raw,
        StringAttribute::new(raw, "main"),
        TypeAttribute::new(main_ty.into()),
        region,
        &[],
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(main_fn);

    if rw.target_os == TargetOsFamily::Wasi {
        emit_wasi_main_argc_argv_wrapper(rw);
    }
}

/// Emits `@__main_argc_argv(i32 %argc, !llvm.ptr %argv) -> i32` forwarding to `@main` so
///
/// `wasi-libc`'s `crt1-command.o` (`_start -> __main_void -> __main_argc_argv`) invokes the
/// 2-argument COBOL `@main` entrypoint instead of trapping on `undefined_weak:main`.
///
/// # Arguments
///
/// * `rw` - Module rewrite state targeting `TargetOsFamily::Wasi`.
pub(super) fn emit_wasi_main_argc_argv_wrapper(rw: &LlvmRewriteState<'_>) {
    let raw = rw.ctx.raw();
    let loc = rw.ctx.unknown_location();
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let fn_ty = FunctionType::new(raw, &[i32_ty, ptr_ty], &[i32_ty]);
    let region = Region::new();
    let blk = region.append_block(Block::new(&[(i32_ty, loc), (ptr_ty, loc)]));
    let args_vec: Vec<Value<'_, '_>> = (0..blk.argument_count())
        .filter_map(|a_idx| blk.argument(a_idx).ok().map(Into::into))
        .collect();
    let call_main = blk.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, "main"),
        &args_vec,
        &[i32_ty],
        loc,
    ));
    let zero_op = blk.append_operation(arith::constant(
        raw,
        IntegerAttribute::new(i32_ty, 0).into(),
        loc,
    ));
    for zero_i32 in (0..1).filter_map(|i| zero_op.result(i).ok().map(Into::into)) {
        let rc_val: Value<'_, '_> = call_main.result(0).map_or(zero_i32, Into::into);
        let is_nonzero = append_res0(
            blk,
            arith::cmpi(raw, CmpiPredicate::Ne, rc_val, zero_i32, loc),
            zero_i32,
        );
        let exit_blk = region.append_block(Block::new(&[]));
        let ret_blk = region.append_block(Block::new(&[]));
        let _ignored = blk.append_operation(cf::cond_br(
            raw,
            is_nonzero,
            &exit_blk,
            &ret_blk,
            &[],
            &[],
            loc,
        ));
        let _ignored = exit_blk.append_operation(func::call(
            raw,
            FlatSymbolRefAttribute::new(raw, rw.exit_fn_sym()),
            &[rc_val],
            &[],
            loc,
        ));
        let _ignored = exit_blk.append_operation(func::r#return(&[rc_val], loc));
        let _ignored = ret_blk.append_operation(func::r#return(&[rc_val], loc));
    }
    let wrapper_fn = func::func(
        raw,
        StringAttribute::new(raw, "__main_argc_argv"),
        TypeAttribute::new(fn_ty.into()),
        region,
        &[],
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(wrapper_fn);
}

/// Decodes an uppercase hex digit byte (`0-9` or `A-F`) into `0..=15`, returning `None` otherwise.
///
/// # Arguments
///
/// * `byte` - Candidate uppercase ASCII hex digit byte.
#[must_use]
pub const fn decode_upper_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decodes a canonical `__coblang_prog_<ENCODED>` suffix back into its logical COBOL `PROGRAM-ID` or `ENTRY` name.
///
/// Returns `None` for empty suffixes, malformed `_XX_` escapes, or disambiguated internal nested/duplicate
/// suffixes containing lowercase markers (`_u<id>`, `_e<id>_<pid>`).
///
/// # Arguments
///
/// * `encoded` - Mangled suffix following `"__coblang_prog_"`.
#[must_use]
pub fn decode_mangled_cobol_prog_suffix(encoded: &str) -> Option<String> {
    let bytes = encoded.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0_usize;
    while let Some(&b) = bytes.get(idx) {
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            out.push(b);
            idx += 1;
        } else if b == b'_' {
            let h1 = decode_upper_hex_nibble(*bytes.get(idx + 1)?)?;
            let h0 = decode_upper_hex_nibble(*bytes.get(idx + 2)?)?;
            if *bytes.get(idx + 3)? != b'_' {
                return None;
            }
            out.push((h1 << 4) | h0);
            idx += 4;
        } else {
            return None;
        }
    }
    String::from_utf8(out).ok()
}

/// Emits a `func.constant` + `builtin.unrealized_conversion_cast` taking `!llvm.ptr` of `@fn_sym`.
///
/// # Arguments
///
/// * `raw` - Raw `melior::Context` reference.
/// * `blk` - Target block.
/// * `fn_sym` - Referenced function symbol name.
/// * `fn_ty` - Exact MLIR [`FunctionType`] of `@fn_sym`.
/// * `ptr_ty` - Opaque `!llvm.ptr` type.
/// * `fallback` - Dominated fallback SSA value.
/// * `loc` - Source location.
pub(super) fn emit_func_symbol_ptr<'ctx, 'a>(
    raw: &'ctx melior::Context,
    blk: BlockRef<'ctx, 'a>,
    fn_sym: &str,
    fn_ty: FunctionType<'ctx>,
    ptr_ty: Type<'ctx>,
    fallback: Value<'ctx, 'a>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'a> {
    let fn_val = append_res0(
        blk,
        func::constant(raw, FlatSymbolRefAttribute::new(raw, fn_sym), fn_ty, loc),
        fallback,
    );
    let cast_op = build_op(
        OperationBuilder::new("builtin.unrealized_conversion_cast", loc)
            .add_operands(&[fn_val])
            .add_results(&[ptr_ty]),
        loc,
    );
    append_res0(blk, cast_op, fallback)
}
