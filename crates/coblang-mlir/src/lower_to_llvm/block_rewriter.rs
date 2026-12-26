//! Cohesive `block_rewriter` submodule for `lower_to_llvm`.

use super::entry_and_globals::{
    emit_zero_arg_c_alias, populate_c_alias_param_slots, resolve_c_alias_param_types,
};
use super::op_lowering::{
    lower_call_op, lower_display_op, lower_goback_op, lower_refmod_op, lower_rt_dispatch_op,
    lower_stop_run_op, lower_subscript_op,
};
use super::runtime_decls::{build_op, record_ssa_results};
use super::{
    BlockTermination, FnCursor, LlvmRewriteState, ScratchSlotRole, append_res0, emit_addressof,
    op_in, read_i64_attr, read_str_attr, rewrite_cobol_block,
};
use crate::cfg_perform::{
    lower_alter_cfg, lower_flow_exit_cfg, lower_goto_cfg, lower_loop_cfg, lower_perform_range_cfg,
    lower_sentence_cfg,
};
use crate::ops::{CobolOpKind, llvm_ptr_type};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::llvm::{AllocaOptions, LoadStoreOptions};
use melior::dialect::{arith, cf, func, llvm};
use melior::ir::attribute::{
    BoolAttribute, DenseI32ArrayAttribute, FlatSymbolRefAttribute, IntegerAttribute,
    StringAttribute, TypeAttribute,
};
use melior::ir::block::BlockLike;
use melior::ir::operation::{OperationBuilder, OperationLike};
use melior::ir::r#type::{FunctionType, IntegerType};
use melior::ir::{
    Block, BlockRef, Identifier, Location, OperationRef, Region, RegionLike, Type, Value, ValueLike,
};

/// Emits a C-ABI wrapper function forwarding native C calls into a COBOL program/entry symbol.
///
/// # Arguments
///
/// * `rw` - Rewrite state.
/// * `names` - `(sym_name, raw_c_alias, c_abi_params)` tuple.
/// * `fn_ty` - `() -> i32` function type for zero-argument aliases.
/// * `i32_ty` - `i32` MLIR type.
/// * `loc` - Source location.
pub(super) fn emit_c_alias_wrapper<'ctx>(
    rw: &LlvmRewriteState<'ctx>,
    names: (&str, &str, &str),
    fn_ty: FunctionType<'ctx>,
    i32_ty: Type<'ctx>,
    loc: Location<'ctx>,
) -> FunctionType<'ctx> {
    let (sym_name, raw_c_alias, c_abi_params) = names;
    if c_abi_params.is_empty() {
        emit_zero_arg_c_alias(rw, sym_name, raw_c_alias, fn_ty, i32_ty, loc);
        return fn_ty;
    }

    let raw = rw.ctx.raw();
    let specs: Vec<&str> = c_abi_params.split(',').collect();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let i64_ty: Type<'_> = IntegerType::new(raw, 64).into();
    let param_tys = resolve_c_alias_param_types(raw, &specs, i32_ty, i64_ty, ptr_ty);
    let block_args: Vec<(Type<'_>, Location<'_>)> = param_tys.iter().map(|&t| (t, loc)).collect();
    let alias_region = Region::new();
    let alias_blk = alias_region.append_block(Block::new(&block_args));

    let z32_op = alias_blk.append_operation(arith::constant(
        raw,
        IntegerAttribute::new(i32_ty, 0).into(),
        loc,
    ));
    for fb32 in (0..1).filter_map(|i| z32_op.result(i).ok().map(Into::into)) {
        let argc = i64::try_from(specs.len()).unwrap_or(0);
        let usize_ty = rw.usize_ty();
        let argc_v = append_res0(
            alias_blk,
            arith::constant(raw, IntegerAttribute::new(usize_ty, argc).into(), loc),
            fb32,
        );
        let slots_v = append_res0(
            alias_blk,
            arith::constant(raw, IntegerAttribute::new(i64_ty, argc * 2).into(), loc),
            fb32,
        );
        let arr_ptr = append_res0(
            alias_blk,
            llvm::alloca(
                raw,
                slots_v,
                ptr_ty,
                loc,
                AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
            ),
            fb32,
        );
        populate_c_alias_param_slots(
            alias_blk,
            raw,
            (i32_ty, i64_ty, ptr_ty),
            &specs,
            arr_ptr,
            fb32,
            loc,
        );

        let null_p = append_res0(alias_blk, llvm::zero(ptr_ty, loc), fb32);
        let saved_rc = append_res0(
            alias_blk,
            func::call(
                raw,
                FlatSymbolRefAttribute::new(raw, "coblang_rt_push_call_frame"),
                &[null_p, null_p, argc_v, arr_ptr],
                &[i32_ty],
                loc,
            ),
            fb32,
        );
        let _ignored = alias_blk.append_operation(func::call(
            raw,
            FlatSymbolRefAttribute::new(raw, sym_name),
            &[],
            &[i32_ty],
            loc,
        ));
        let rc_out = append_res0(
            alias_blk,
            func::call(
                raw,
                FlatSymbolRefAttribute::new(raw, "coblang_rt_pop_call_frame"),
                &[saved_rc, fb32],
                &[i32_ty],
                loc,
            ),
            fb32,
        );
        let _ignored = alias_blk.append_operation(func::r#return(&[rc_out], loc));
    }
    let c_fn_ty = FunctionType::new(raw, &param_tys, &[i32_ty]);
    let alias_fn = func::func(
        raw,
        StringAttribute::new(raw, raw_c_alias),
        TypeAttribute::new(c_fn_ty.into()),
        alias_region,
        &[],
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(alias_fn);
    c_fn_ty
}

/// Converts one C ABI argument into `(ptr_word_i64, meta_word_i64)` for `coblang_rt_push_call_frame`.
///
/// # Arguments
///
/// * `blk` - Wrapper entry block.
/// * `raw` - Raw MLIR context.
/// * `tys` - `(i32, i64, !llvm.ptr)` MLIR types.
/// * `spec` - Parameter descriptor (`val_i32`, `val_u32`, `val_i64`, `val_f32`, `val_f64`, `ref_cstr`, `ref_<N>`).
/// * `arg_val` - Incoming C ABI block argument.
/// * `fb` - Fallback SSA value.
/// * `loc` - Source location.
pub(super) fn marshal_c_alias_param<'ctx, 'b>(
    blk: BlockRef<'ctx, 'b>,
    raw: &'ctx melior::Context,
    tys: (Type<'ctx>, Type<'ctx>, Type<'ctx>),
    spec: &str,
    arg_val: Value<'ctx, 'b>,
    fb: Value<'ctx, 'b>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (i32_ty, i64_ty, _ptr_ty) = tys;
    let z64 = append_res0(
        blk,
        arith::constant(raw, IntegerAttribute::new(i64_ty, 0).into(), loc),
        fb,
    );
    match spec {
        "val_i32" => (
            append_res0(blk, arith::extsi(arg_val, i64_ty, loc), fb),
            z64,
        ),
        "val_u32" => (
            append_res0(blk, arith::extui(arg_val, i64_ty, loc), fb),
            z64,
        ),
        "val_i64" => (arg_val, z64),
        "val_f32" => {
            let b32 = append_res0(blk, arith::bitcast(arg_val, i32_ty, loc), fb);
            (append_res0(blk, arith::extui(b32, i64_ty, loc), fb), z64)
        }
        "val_f64" => (
            append_res0(blk, arith::bitcast(arg_val, i64_ty, loc), fb),
            z64,
        ),
        "val_dec64" | "val_dec128" => marshal_c_alias_dec_float_param(
            blk,
            raw,
            (i64_ty, tys.2),
            spec == "val_dec128",
            arg_val,
            fb,
            loc,
        ),
        "ref_cstr" => {
            let p2i = build_op(
                OperationBuilder::new("llvm.ptrtoint", loc)
                    .add_operands(&[arg_val])
                    .add_results(&[i64_ty]),
                loc,
            );
            let pw = append_res0(blk, p2i, fb);
            let mw = append_res0(
                blk,
                arith::constant(raw, IntegerAttribute::new(i64_ty, 2_i64 << 56).into(), loc),
                fb,
            );
            (pw, mw)
        }
        other => {
            let sz = other
                .strip_prefix("ref_")
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            let p2i = build_op(
                OperationBuilder::new("llvm.ptrtoint", loc)
                    .add_operands(&[arg_val])
                    .add_results(&[i64_ty]),
                loc,
            );
            let pw = append_res0(blk, p2i, fb);
            let mw = append_res0(
                blk,
                arith::constant(raw, IntegerAttribute::new(i64_ty, sz).into(), loc),
                fb,
            );
            (pw, mw)
        }
    }
}

/// Marshals an IEEE 754-2008 `Decimal64Bid` (`i64`) or `Decimal128Bid` (`i128`) C-ABI `BY VALUE` argument
/// into a stack buffer `(ptr_word_i64, byte_len_i64)`.
///
/// # Arguments
///
/// * `blk` - Wrapper entry block.
/// * `raw` - Raw MLIR context.
/// * `tys` - `(i64, !llvm.ptr)` MLIR types.
/// * `is_dec128` - `true` for 16-byte `FLOAT-DECIMAL-34`, `false` for 8-byte `FLOAT-DECIMAL-16`.
/// * `arg_val` - Incoming `i64` or `i128` block argument.
/// * `fb` - Fallback SSA value.
/// * `loc` - Source location.
pub(super) fn marshal_c_alias_dec_float_param<'ctx, 'b>(
    blk: BlockRef<'ctx, 'b>,
    raw: &'ctx melior::Context,
    tys: (Type<'ctx>, Type<'ctx>),
    is_dec128: bool,
    arg_val: Value<'ctx, 'b>,
    fb: Value<'ctx, 'b>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (i64_ty, ptr_ty) = tys;
    let elem_ty = if is_dec128 {
        IntegerType::new(raw, 128).into()
    } else {
        i64_ty
    };
    let byte_sz = if is_dec128 { 16_i64 } else { 8_i64 };
    let one64 = append_res0(
        blk,
        arith::constant(raw, IntegerAttribute::new(i64_ty, 1).into(), loc),
        fb,
    );
    let slot = append_res0(
        blk,
        llvm::alloca(
            raw,
            one64,
            ptr_ty,
            loc,
            AllocaOptions::new().elem_type(Some(TypeAttribute::new(elem_ty))),
        ),
        fb,
    );
    let _ignored = blk.append_operation(llvm::store(
        raw,
        arg_val,
        slot,
        loc,
        LoadStoreOptions::new(),
    ));
    let p2i = build_op(
        OperationBuilder::new("llvm.ptrtoint", loc)
            .add_operands(&[slot])
            .add_results(&[i64_ty]),
        loc,
    );
    let pw = append_res0(blk, p2i, fb);
    let mw = append_res0(
        blk,
        arith::constant(raw, IntegerAttribute::new(i64_ty, byte_sz).into(), loc),
        fb,
    );
    (pw, mw)
}

/// Rewrites a single operation from a `cobol.program` region into `func`/`arith`/`cf`/`llvm` ops.
///
/// # Arguments
///
/// * `op` - Source operation.
/// * `cursor` - Active function cursor.
/// * `rw` - Module rewrite state.
pub(super) fn rewrite_single_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &mut LlvmRewriteState<'ctx>,
) {
    let name_id = op.name();
    let op_name = name_id.as_string_ref().as_str().unwrap_or("");
    if op_name == "scf.yield" {
        cursor.pending_scf_yield.clear();
        for idx in 0..op.operand_count() {
            cursor
                .pending_scf_yield
                .push(op_in(op, idx, cursor, cursor.zero_i32));
        }
        return;
    }
    let loc = op.location();

    if op_name == "scf.if" {
        rewrite_scf_if(op, cursor, rw, loc);
        return;
    }

    if op_name == "scf.for" {
        rewrite_scf_for(op, cursor, rw, loc);
        return;
    }

    if let Some(cobol_kind) = CobolOpKind::from_op_name(op_name) {
        rewrite_cobol_dialect_op(cobol_kind, op, cursor, rw, loc);
        return;
    }

    clone_standard_op(op, op_name, cursor, rw, loc);
}

/// Rewrites an `scf.if` operation into `cf.cond_br` + `then`/`else`/`merge` basic blocks.
///
/// # Arguments
///
/// * `op` - `scf.if` operation reference.
/// * `cursor` - Active function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn rewrite_scf_if<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &mut LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let cond_val = op_in(op, 0, cursor, cursor.zero_i32);
    let merge_sig: Vec<(Type<'ctx>, Location<'ctx>)> = (0..op.result_count())
        .filter_map(|i| op.result(i).ok().map(|r| (Value::from(r).r#type(), loc)))
        .collect();
    let then_blk = cursor.region.append_block(Block::new(&[]));
    let else_blk = cursor.region.append_block(Block::new(&[]));
    let merge_blk = cursor.region.append_block(Block::new(&merge_sig));

    let _ignored = cursor.current_block.append_operation(cf::cond_br(
        rw.ctx.raw(),
        cond_val,
        &then_blk,
        &else_blk,
        &[],
        &[],
        loc,
    ));

    let outer_yield = core::mem::take(&mut cursor.pending_scf_yield);
    for (r_idx, reg) in (0..op.region_count()).filter_map(|i| op.region(i).ok().map(|r| (i, r))) {
        let target_blk = if r_idx == 0 { then_blk } else { else_blk };
        cursor.current_block = target_blk;
        cursor.termination = BlockTermination::Open;
        cursor.pending_scf_yield.clear();
        let mut b_cur = reg.first_block();
        while let Some(b_src) = b_cur {
            rewrite_cobol_block(b_src, cursor, rw);
            b_cur = b_src.next_in_region();
        }
        if cursor.termination == BlockTermination::Open {
            let _ignored = cursor.current_block.append_operation(cf::br(
                &merge_blk,
                &cursor.pending_scf_yield,
                loc,
            ));
        }
    }
    cursor.pending_scf_yield = outer_yield;

    let merge_vals: Vec<Value<'ctx, '_>> = (0..merge_sig.len())
        .filter_map(|i| merge_blk.argument(i).ok().map(Into::into))
        .collect();
    record_ssa_results(op, &merge_vals, cursor);
    cursor.current_block = merge_blk;
    cursor.termination = BlockTermination::Open;
}

/// Rewrites an `scf.for` counted loop (with optional `iter_args`) into `header`/`body`/`exit` `cf` blocks.
///
/// # Arguments
///
/// * `op` - `scf.for` operation reference.
/// * `cursor` - Active function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn rewrite_scf_for<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &mut LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let lb = op_in(op, 0, cursor, cursor.zero_i32);
    let ub = op_in(op, 1, cursor, cursor.zero_i32);
    let step = op_in(op, 2, cursor, cursor.zero_i32);
    let init_args: Vec<Value<'ctx, 'a>> = (3..op.operand_count())
        .map(|i| op_in(op, i, cursor, cursor.zero_i32))
        .collect();

    let mut header_sig: Vec<(Type<'ctx>, Location<'ctx>)> = Vec::with_capacity(1 + init_args.len());
    header_sig.push((lb.r#type(), loc));
    for v in &init_args {
        header_sig.push((v.r#type(), loc));
    }

    let header_blk = cursor.region.append_block(Block::new(&header_sig));
    let body_blk = cursor.region.append_block(Block::new(&[]));
    let exit_blk = cursor.region.append_block(Block::new(&[]));

    let mut entry_args = Vec::with_capacity(1 + init_args.len());
    entry_args.push(lb);
    entry_args.extend_from_slice(&init_args);
    let _ignored = cursor
        .current_block
        .append_operation(cf::br(&header_blk, &entry_args, loc));

    let iv_arg: Value<'ctx, 'a> = header_blk.argument(0).map_or(lb, Into::into);
    let iter_vals: Vec<Value<'ctx, 'a>> = (1..header_sig.len())
        .filter_map(|i| header_blk.argument(i).ok().map(Into::into))
        .collect();
    let cond = append_res0(
        header_blk,
        arith::cmpi(rw.ctx.raw(), CmpiPredicate::Slt, iv_arg, ub, loc),
        cursor.zero_i32,
    );
    let _ignored = header_blk.append_operation(cf::cond_br(
        rw.ctx.raw(),
        cond,
        &body_blk,
        &exit_blk,
        &[],
        &[],
        loc,
    ));

    let outer_yield = core::mem::take(&mut cursor.pending_scf_yield);
    let _ignored = op
        .region(0)
        .ok()
        .and_then(|reg| reg.first_block())
        .map(|src_blk| {
            let _ignored = src_blk.argument(0).map(|src_iv| {
                cursor
                    .ssa_values
                    .insert(Value::from(src_iv).to_raw().ptr as usize, iv_arg);
            });
            for (idx, dst_v) in iter_vals.iter().copied().enumerate() {
                let _ignored = src_blk.argument(idx + 1).map(|src_acc| {
                    cursor
                        .ssa_values
                        .insert(Value::from(src_acc).to_raw().ptr as usize, dst_v);
                });
            }
            cursor.current_block = body_blk;
            cursor.termination = BlockTermination::Open;
            cursor.pending_scf_yield.clear();
            rewrite_cobol_block(src_blk, cursor, rw);
        });

    let next_iv = append_res0(cursor.current_block, arith::addi(iv_arg, step, loc), iv_arg);
    let mut back_args = Vec::with_capacity(1 + cursor.pending_scf_yield.len());
    back_args.push(next_iv);
    back_args.extend_from_slice(&cursor.pending_scf_yield);
    let _ignored = cursor
        .current_block
        .append_operation(cf::br(&header_blk, &back_args, loc));
    cursor.pending_scf_yield = outer_yield;

    record_ssa_results(op, &iter_vals, cursor);
    cursor.current_block = exit_blk;
    cursor.termination = BlockTermination::Open;
}

/// Clones a standard `arith.*`, `llvm.*`, or `func.call` operation with remapped operands and results.
///
/// # Arguments
///
/// * `op` - Source operation.
/// * `op_name` - Operation name string.
/// * `cursor` - Active function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn clone_standard_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    op_name: &str,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let mut mapped_ops = Vec::with_capacity(op.operand_count());
    for idx in 0..op.operand_count() {
        mapped_ops.push(op_in(op, idx, cursor, cursor.zero_i32));
    }
    let res_tys: Vec<_> = (0..op.result_count())
        .filter_map(|r_idx| op.result(r_idx).ok().map(|r| r.r#type()))
        .collect();
    if op_name == "cobol_dec.call" {
        let callee = read_str_attr(op, "callee");
        let call_op = func::call(
            rw.ctx.raw(),
            FlatSymbolRefAttribute::new(rw.ctx.raw(), &callee),
            &mapped_ops,
            &res_tys,
            loc,
        );
        let appended = cursor.current_block.append_operation(call_op);
        let new_vals: Vec<_> = (0..res_tys.len())
            .map(|r_idx| appended.result(r_idx).map_or(cursor.zero_i32, Value::from))
            .collect();
        record_ssa_results(op, &new_vals, cursor);
        return;
    }
    let mut attrs = Vec::new();
    for key in [
        "value",
        "predicate",
        "overflowFlags",
        "ordering",
        "alignment",
        "elem_type",
        "rawConstantIndices",
        "isVolatile",
        "mask",
        "callee",
    ] {
        if let Ok(a) = op.attribute(key) {
            attrs.push((Identifier::new(rw.ctx.raw(), key), a));
        }
    }

    let cloned = build_op(
        OperationBuilder::new(op_name, loc)
            .add_operands(&mapped_ops)
            .add_attributes(&attrs)
            .add_results(&res_tys),
        loc,
    );
    if res_tys.is_empty() {
        let _ignored = cursor.current_block.append_operation(cloned);
    } else if op_name == "arith.constant"
        || (op_name == "llvm.alloca"
            && mapped_ops
                .first()
                .is_some_and(|v| cursor.entry_constants.contains(&(v.to_raw().ptr as usize))))
    {
        let inserted = cursor
            .entry_block
            .insert_operation_after(cursor.last_entry_insert, cloned);
        cursor.last_entry_insert = inserted;
        let new_val = inserted.result(0).map_or(cursor.zero_i32, Value::from);
        if op_name == "arith.constant" {
            let _ignored = cursor.entry_constants.insert(new_val.to_raw().ptr as usize);
        }
        record_ssa_results(op, &[new_val], cursor);
    } else {
        let appended = cursor.current_block.append_operation(cloned);
        let new_vals: Vec<_> = (0..res_tys.len())
            .map(|r_idx| appended.result(r_idx).map_or(cursor.zero_i32, Value::from))
            .collect();
        record_ssa_results(op, &new_vals, cursor);
    }
}

/// Rewrites a `cobol.*` dialect operation into `func`/`arith`/`cf`/`llvm` operations.
///
/// # Arguments
///
/// * `kind` - Classified [`CobolOpKind`].
/// * `op` - Source operation reference.
/// * `cursor` - Active function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn rewrite_cobol_dialect_op<'a, 'ctx>(
    kind: CobolOpKind,
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &mut LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    match kind {
        CobolOpKind::FieldView => lower_field_view(op, cursor, rw, loc),
        CobolOpKind::Subscript => lower_subscript_op(op, cursor, rw, loc),
        CobolOpKind::RefMod => lower_refmod_op(op, cursor, rw, loc),
        CobolOpKind::PerformRange => {
            if let Some(callee_sym) = crate::passes::promote_perform::promoted_callee_attr(op) {
                let is_tail = crate::passes::promote_perform::is_tail_perform_attr(op);
                crate::passes::promote_perform::emit_promoted_perform_func_call(
                    &callee_sym,
                    is_tail,
                    cursor,
                    rw,
                    loc,
                );
            } else {
                lower_perform_range_cfg(op, cursor, rw, loc);
            }
        }
        CobolOpKind::Alter => lower_alter_cfg(op, cursor, rw, loc),
        CobolOpKind::Loop => lower_loop_cfg(op, cursor, rw, loc),
        CobolOpKind::Sentence => lower_sentence_cfg(op, cursor, rw, loc),
        CobolOpKind::FlowExit => lower_flow_exit_cfg(op, cursor, rw, loc),
        CobolOpKind::Goto => lower_goto_cfg(op, cursor, rw, loc),
        CobolOpKind::RtDispatch => lower_rt_dispatch_op(op, cursor, rw, loc),
        CobolOpKind::GetReturnCode => lower_get_rc(op, cursor, rw, loc),
        CobolOpKind::SetReturnCode => lower_set_rc(op, cursor, rw, loc),
        CobolOpKind::Init => lower_init_op(op, cursor, rw, loc),
        CobolOpKind::Move => lower_move_op(op, cursor, rw, loc),
        CobolOpKind::Arith => lower_arith_op(op, cursor, loc),
        CobolOpKind::Cmp => lower_cmp_op(op, cursor, rw, loc),
        CobolOpKind::Trim => lower_trim_op(op, cursor, rw, loc),
        CobolOpKind::Display => lower_display_op(op, cursor, rw, loc),
        CobolOpKind::Call => lower_call_op(op, cursor, rw, loc),
        CobolOpKind::StopRun => lower_stop_run_op(op, cursor, rw, loc),
        CobolOpKind::Goback => lower_goback_op(op, cursor, rw, loc),
        _ => {}
    }
}

/// Lowers `cobol.field_view` to `llvm.mlir.addressof` (+ `llvm.getelementptr` when `byte_offset > 0`).
///
/// # Arguments
///
/// * `op` - `cobol.field_view` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn lower_field_view<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let storage_sym = read_str_attr(op, "storage_sym");
    if let Some(fn_sym) = storage_sym.strip_prefix("__func_addr:") {
        let i32_ty = IntegerType::new(rw.ctx.raw(), 32).into();
        let fn_ty = FunctionType::new(rw.ctx.raw(), &[], &[i32_ty]);
        let ptr_ty = llvm_ptr_type(rw.ctx);
        let fn_val = append_res0(
            cursor.current_block,
            func::constant(
                rw.ctx.raw(),
                FlatSymbolRefAttribute::new(rw.ctx.raw(), fn_sym),
                fn_ty,
                loc,
            ),
            cursor.null_ptr,
        );
        let cast_op = build_op(
            OperationBuilder::new("builtin.unrealized_conversion_cast", loc)
                .add_operands(&[fn_val])
                .add_results(&[ptr_ty]),
            loc,
        );
        let ptr_val = append_res0(cursor.current_block, cast_op, cursor.null_ptr);
        record_ssa_results(op, &[ptr_val], cursor);
        return;
    }
    let byte_offset = read_i64_attr(op, "byte_offset");
    let base_ptr = emit_addressof(
        rw.ctx,
        cursor.current_block,
        &storage_sym,
        cursor.null_ptr,
        loc,
    );
    let final_ptr = if byte_offset > 0 {
        let i8_ty = IntegerType::new(rw.ctx.raw(), 8).into();
        let ptr_ty = llvm_ptr_type(rw.ctx);
        let idx = i32::try_from(byte_offset).unwrap_or(0);
        let gep = llvm::get_element_ptr(
            rw.ctx.raw(),
            base_ptr,
            DenseI32ArrayAttribute::new(rw.ctx.raw(), &[idx]),
            i8_ty,
            ptr_ty,
            loc,
        );
        append_res0(cursor.current_block, gep, base_ptr)
    } else {
        base_ptr
    };
    record_ssa_results(op, &[final_ptr], cursor);
}

/// Lowers `cobol.get_return_code` to an `i32` load from `@<rc_slot_sym>`.
///
/// # Arguments
///
/// * `op` - `cobol.get_return_code` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn lower_get_rc<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let i32_ty = IntegerType::new(rw.ctx.raw(), 32).into();
    let ptr = emit_addressof(
        rw.ctx,
        cursor.current_block,
        &cursor.rc_slot_sym,
        cursor.null_ptr,
        loc,
    );
    let loaded = append_res0(
        cursor.current_block,
        llvm::load(rw.ctx.raw(), ptr, i32_ty, loc, LoadStoreOptions::new()),
        cursor.zero_i32,
    );
    record_ssa_results(op, &[loaded], cursor);
}

/// Lowers `cobol.set_return_code` to an `i32` store into `@<rc_slot_sym>`.
///
/// # Arguments
///
/// * `op` - `cobol.set_return_code` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn lower_set_rc<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let val = op_in(op, 0, cursor, cursor.zero_i32);
    let ptr = emit_addressof(
        rw.ctx,
        cursor.current_block,
        &cursor.rc_slot_sym,
        cursor.null_ptr,
        loc,
    );
    let _ignored = cursor.current_block.append_operation(llvm::store(
        rw.ctx.raw(),
        val,
        ptr,
        loc,
        LoadStoreOptions::new(),
    ));
}

/// Emits `llvm.intr.memset(dst, fill_byte, byte_len, isVolatile=false)`.
///
/// # Arguments
///
/// * `rw` - Module rewrite state.
/// * `block` - Target block.
/// * `dst_ptr` - Destination `!llvm.ptr`.
/// * `fill_i64` - Fill byte value (`0..=255`).
/// * `byte_len` - Byte length (`i64`).
/// * `fallback` - Fallback value.
/// * `loc` - Source location.
pub(super) fn emit_memset<'a, 'ctx>(
    rw: &LlvmRewriteState<'ctx>,
    block: BlockRef<'ctx, 'a>,
    dst_ptr: Value<'ctx, 'a>,
    fill_i64: i64,
    byte_len: i64,
    fallback: Value<'ctx, 'a>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let i8_ty = IntegerType::new(raw, 8).into();
    let i64_ty = IntegerType::new(raw, 64).into();
    let fill_val = append_res0(
        block,
        arith::constant(
            raw,
            IntegerAttribute::new(i8_ty, fill_i64 & 0xFF).into(),
            loc,
        ),
        fallback,
    );
    let len_val = append_res0(
        block,
        arith::constant(raw, IntegerAttribute::new(i64_ty, byte_len).into(), loc),
        fallback,
    );
    let op = build_op(
        OperationBuilder::new("llvm.intr.memset", loc)
            .add_operands(&[dst_ptr, fill_val, len_val])
            .add_attributes(&[(
                Identifier::new(raw, "isVolatile"),
                BoolAttribute::new(raw, false).into(),
            )]),
        loc,
    );
    let _ignored = block.append_operation(op);
}

/// Lowers `cobol.init` to `llvm.intr.memset`.
///
/// # Arguments
///
/// * `op` - `cobol.init` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn lower_init_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let dst_ptr = op_in(op, 0, cursor, cursor.null_ptr);
    let byte_len = read_i64_attr(op, "byte_len").max(1);
    let fill_val = read_i64_attr(op, "fill_byte") & 0xFF;
    emit_memset(
        rw,
        cursor.current_block,
        dst_ptr,
        fill_val,
        byte_len,
        cursor.zero_i32,
        loc,
    );
}

/// Lowers `cobol.move` (`i32_to_be`, `i32_to_ne`, or `bytes_copy_pad`).
///
/// # Arguments
///
/// * `op` - `cobol.move` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn lower_move_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let encoding = read_str_attr(op, "encoding");
    let src_len = read_i64_attr(op, "src_byte_len");
    let dst_len = read_i64_attr(op, "dst_byte_len").max(1);
    let dst_ptr = op_in(op, 1, cursor, cursor.null_ptr);

    if encoding == "bytes_copy_pad" {
        let src_ptr = op_in(op, 0, cursor, cursor.null_ptr);
        emit_memset(
            rw,
            cursor.current_block,
            dst_ptr,
            i64::from(b' '),
            dst_len,
            cursor.zero_i32,
            loc,
        );
        let copy_len = src_len.min(dst_len);
        if copy_len > 0 {
            let i64_ty = IntegerType::new(raw, 64).into();
            let len_val = append_res0(
                cursor.current_block,
                arith::constant(raw, IntegerAttribute::new(i64_ty, copy_len).into(), loc),
                cursor.zero_i32,
            );
            let memcpy_op = build_op(
                OperationBuilder::new("llvm.intr.memcpy", loc)
                    .add_operands(&[dst_ptr, src_ptr, len_val])
                    .add_attributes(&[(
                        Identifier::new(raw, "isVolatile"),
                        BoolAttribute::new(raw, false).into(),
                    )]),
                loc,
            );
            let _ignored = cursor.current_block.append_operation(memcpy_op);
        }
        return;
    }

    let src_i32 = op_in(op, 0, cursor, cursor.zero_i32);
    let bits = u32::try_from(dst_len.saturating_mul(8)).unwrap_or(32);
    let target_int_ty: Type<'_> = IntegerType::new(raw, bits).into();

    let narrowed = if dst_len < 4 {
        append_res0(
            cursor.current_block,
            arith::trunci(src_i32, target_int_ty, loc),
            src_i32,
        )
    } else {
        src_i32
    };

    let stored_val =
        if !rw.target_endianness.is_big_endian() && encoding == "i32_to_be" && dst_len > 1 {
            append_res0(
                cursor.current_block,
                llvm::intr_bswap(narrowed, target_int_ty, loc),
                narrowed,
            )
        } else {
            narrowed
        };

    let _ignored = cursor.current_block.append_operation(llvm::store(
        raw,
        stored_val,
        dst_ptr,
        loc,
        LoadStoreOptions::new(),
    ));
}

/// Lowers `cobol.arith` to `arith.addi` / `arith.subi` / `arith.muli` / `arith.divsi`.
///
/// # Arguments
///
/// * `op` - `cobol.arith` operation.
/// * `cursor` - Function cursor.
/// * `loc` - Source location.
pub(super) fn lower_arith_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    loc: Location<'ctx>,
) {
    let lhs = op_in(op, 0, cursor, cursor.zero_i32);
    let rhs = op_in(op, 1, cursor, cursor.zero_i32);
    let kind = read_str_attr(op, "arith_kind");
    let arith_op = match kind.as_str() {
        "sub" => arith::subi(lhs, rhs, loc),
        "mul" => arith::muli(lhs, rhs, loc),
        "div" => arith::divsi(lhs, rhs, loc),
        _ => arith::addi(lhs, rhs, loc),
    };
    let res = append_res0(cursor.current_block, arith_op, cursor.zero_i32);
    record_ssa_results(op, &[res], cursor);
}

/// Lowers `cobol.cmp` to `arith.cmpi`.
///
/// # Arguments
///
/// * `op` - `cobol.cmp` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn lower_cmp_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let lhs = op_in(op, 0, cursor, cursor.zero_i32);
    let rhs = op_in(op, 1, cursor, cursor.zero_i32);
    let rel = read_str_attr(op, "rel_op");
    let pred = match rel.as_str() {
        "ne" => CmpiPredicate::Ne,
        "lt" => CmpiPredicate::Slt,
        "le" => CmpiPredicate::Sle,
        "gt" => CmpiPredicate::Sgt,
        "ge" => CmpiPredicate::Sge,
        _ => CmpiPredicate::Eq,
    };
    let cmp_op = arith::cmpi(rw.ctx.raw(), pred, lhs, rhs, loc);
    let res = append_res0(cursor.current_block, cmp_op, cursor.zero_i32);
    record_ssa_results(op, &[res], cursor);
}

/// Lowers `cobol.trim` into stack slots + `@coblang_rt_trim` call.
///
/// # Arguments
///
/// * `op` - `cobol.trim` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
pub(super) fn lower_trim_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let i64_ty: Type<'_> = IntegerType::new(raw, 64).into();

    let src_ptr = op_in(op, 0, cursor, cursor.null_ptr);
    let src_len = op_in(op, 1, cursor, cursor.zero_i32);
    let dir = i32::try_from(read_i64_attr(op, "direction")).unwrap_or(0);

    let mode_val = append_res0(
        cursor.current_block,
        arith::constant(
            raw,
            IntegerAttribute::new(i32_ty, i64::from(dir)).into(),
            loc,
        ),
        cursor.zero_i32,
    );

    let usize_ty = rw.usize_ty();
    let src_len_usize = rw.coerce_to_usize(src_len, cursor.current_block, cursor.zero_i32, loc);

    let out_ptr_slot =
        emit_reusable_entry_alloca(rw, cursor, ScratchSlotRole::TrimOutPtr, 1, ptr_ty, loc);
    let out_len_slot =
        emit_reusable_entry_alloca(rw, cursor, ScratchSlotRole::TrimOutLen, 1, usize_ty, loc);

    let _ignored = cursor.current_block.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, "coblang_rt_trim"),
        &[src_ptr, src_len_usize, mode_val, out_ptr_slot, out_len_slot],
        &[i32_ty],
        loc,
    ));

    let trimmed_ptr = append_res0(
        cursor.current_block,
        llvm::load(raw, out_ptr_slot, ptr_ty, loc, LoadStoreOptions::new()),
        cursor.null_ptr,
    );
    let raw_trimmed_len = append_res0(
        cursor.current_block,
        llvm::load(raw, out_len_slot, usize_ty, loc, LoadStoreOptions::new()),
        cursor.zero_i32,
    );
    let trimmed_len = if usize_ty == i64_ty {
        raw_trimmed_len
    } else {
        append_res0(
            cursor.current_block,
            arith::extui(raw_trimmed_len, i64_ty, loc),
            cursor.zero_i32,
        )
    };
    record_ssa_results(op, &[trimmed_ptr, trimmed_len], cursor);
}

/// Emits (or reuses) a coalesced static `llvm.alloca` of `elem_ty[count]` in `cursor.entry_block`.
///
/// # Arguments
///
/// * `rw` - Module rewrite state.
/// * `cursor` - Mutable function cursor owning `entry_block` and `reusable_allocas`.
/// * `role` - Logical [`ScratchSlotRole`].
/// * `count` - Positive static element count (`>= 1`).
/// * `elem_ty` - Element MLIR [`Type`].
/// * `loc` - Source location.
pub(super) fn emit_reusable_entry_alloca<'a, 'ctx>(
    rw: &LlvmRewriteState<'ctx>,
    cursor: &mut FnCursor<'a, 'ctx>,
    role: ScratchSlotRole,
    count: i64,
    elem_ty: Type<'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'a> {
    let entry_blk = cursor.entry_block;
    let fallback = cursor.null_ptr;
    *cursor
        .reusable_allocas
        .entry((role, count))
        .or_insert_with(|| {
            let raw = rw.ctx.raw();
            let ptr_ty = llvm_ptr_type(rw.ctx);
            let i64_ty: Type<'_> = IntegerType::new(raw, 64).into();
            entry_blk.first_operation().map_or(fallback, |anchor| {
                let cnt_ref = entry_blk.insert_operation_after(
                    anchor,
                    arith::constant(raw, IntegerAttribute::new(i64_ty, count).into(), loc),
                );
                let cnt_val = cnt_ref.result(0).map_or(fallback, Value::from);
                let alloca_ref = entry_blk.insert_operation_after(
                    cnt_ref,
                    llvm::alloca(
                        raw,
                        cnt_val,
                        ptr_ty,
                        loc,
                        AllocaOptions::new().elem_type(Some(TypeAttribute::new(elem_ty))),
                    ),
                );
                alloca_ref.result(0).map_or(fallback, Value::from)
            })
        })
}

/// Stores `val` at `arr_base[idx]` with element type `elem_ty`.
///
/// # Arguments
///
/// * `rw` - Module rewrite state.
/// * `block` - Target block.
/// * `arr_base` - Array base `!llvm.ptr`.
/// * `idx` - Constant element index.
/// * `elem_ty` - Element MLIR [`Type`].
/// * `val` - Value to store.
/// * `loc` - Source location.
pub(super) fn store_array_elem<'a, 'ctx>(
    rw: &LlvmRewriteState<'ctx>,
    block: BlockRef<'ctx, 'a>,
    arr_base: Value<'ctx, 'a>,
    idx: i32,
    elem_ty: Type<'ctx>,
    val: Value<'ctx, 'a>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let idx_attr = DenseI32ArrayAttribute::new(raw, &[idx]);
    let slot = append_res0(
        block,
        llvm::get_element_ptr(raw, arr_base, idx_attr, elem_ty, ptr_ty, loc),
        arr_base,
    );
    let _ignored =
        block.append_operation(llvm::store(raw, val, slot, loc, LoadStoreOptions::new()));
}
