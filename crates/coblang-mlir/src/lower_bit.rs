//! Arbitrary-length ISO/IEC 1989:2002 `PIC 1(n)` (`USAGE BIT`) bit-string algebra MLIR lowering.

#![forbid(unsafe_code)]

use coblang_common::Result;
use coblang_hir::{
    HirBitBinOp, HirBitExpr, HirConstValue, HirExpr, HirFigurative, HirM20Expr, HirPlace, HirRelOp,
    HirType,
};
use coblang_rt_core::field_ops::{RelCmpOp, RuntimeMoveSourceKind};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::IntegerAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_storage_ptr, finish_ok, keep_ok, keep_unit, lower_place_view_ok,
};
use crate::ops::{RtDispatchTarget, llvm_ptr_type};

/// Evaluates `bit_expr` (left-aligned and right-padded with `'0'` bits to `target_bits`) into a
/// packed `HirType::Bit` scratch buffer, returning `(packed_ptr, byte_len_i64, HirType::Bit)`.
///
/// # Arguments
///
/// * `bit_expr` - Lowered [`HirBitExpr`] tree.
/// * `target_bits` - Logical output bit width (`>= 1`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if scratch global allocation or place view lowering fails.
pub(crate) fn eval_bit_expr_to_packed_buf<'ctx, 'b, 'e: 'b>(
    bit_expr: &HirBitExpr,
    target_bits: u32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>, HirType)> {
    let eff_bits = target_bits.max(1);
    let unpacked_sym = state.alloc_m20_scratch_global(eff_bits, loc);
    let unpacked_ptr = emit_storage_ptr(&unpacked_sym, 0, eff_bits, block, prog_ctx, state, loc);
    keep_unit(
        eval_bit_expr_unpacked(
            bit_expr,
            eff_bits,
            unpacked_ptr,
            block,
            prog_ctx,
            state,
            loc,
        ),
        state,
    );

    let packed_bytes = eff_bits.div_ceil(8).max(1);
    let packed_sym = state.alloc_m20_scratch_global(packed_bytes, loc);
    let packed_ptr = emit_storage_ptr(&packed_sym, 0, packed_bytes, block, prog_ctx, state, loc);
    let pack_buffers = BitPackBuffers {
        unpacked_ptr,
        bit_len: eff_bits,
        packed_ptr,
        packed_bytes,
    };
    pack_unpacked_bits_to_storage(&pack_buffers, block, prog_ctx, state, loc);
    let len_v = emit_i64(i64::from(packed_bytes), block, prog_ctx, state, loc);
    finish_ok(
        (packed_ptr, len_v, HirType::Bit { bit_len: eff_bits }),
        state,
    )
}

/// Lowers `MOVE <bit-source> TO <PIC 1(n) dst>` directly with ISO-2002 left-aligned, right-zero-padded semantics.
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
/// Returns [`coblang_common::CoblangError`] if bit evaluation or destination place view lowering fails.
pub(crate) fn try_lower_iso_bit_move<'ctx, 'b, 'e: 'b>(
    src: &HirExpr,
    dst: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<bool> {
    let HirType::Bit { bit_len: dst_bits } = dst.effective_ty else {
        return Ok(false);
    };
    let Some(bit_expr) = extract_bit_expr_for_move_or_cmp(src) else {
        return Ok(false);
    };
    let eff_bits = dst_bits.max(1);
    let unpacked_sym = state.alloc_m20_scratch_global(eff_bits, loc);
    let unpacked_ptr = emit_storage_ptr(&unpacked_sym, 0, eff_bits, block, prog_ctx, state, loc);
    keep_unit(
        eval_bit_expr_unpacked(
            &bit_expr,
            eff_bits,
            unpacked_ptr,
            block,
            prog_ctx,
            state,
            loc,
        ),
        state,
    );

    let dst_view = lower_place_view_ok(dst, block, prog_ctx, state);
    let dst_bytes = eff_bits.div_ceil(8).max(1);
    let pack_buffers = BitPackBuffers {
        unpacked_ptr,
        bit_len: eff_bits,
        packed_ptr: dst_view.ptr,
        packed_bytes: dst_bytes,
    };
    pack_unpacked_bits_to_storage(&pack_buffers, block, prog_ctx, state, loc);
    finish_ok(true, state)
}

/// Lowers relational comparisons (`=`, `<>`, `<`, `<=`, `>`, `>=`) on arbitrary-length ISO-2002 bit-strings,
/// right-padding the shorter operand with `'0'` bits before lexicographic bit comparison.
///
/// # Arguments
///
/// * `op` - Relational operator.
/// * `lhs` - Left operand [`HirExpr`].
/// * `rhs` - Right operand [`HirExpr`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if bit evaluation or `CmpAlphaEx` dispatch fails.
pub(crate) fn try_lower_iso_bit_compare<'ctx, 'b, 'e: 'b>(
    op: HirRelOp,
    lhs: &HirExpr,
    rhs: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Option<Value<'ctx, 'b>>> {
    let has_m20_bit = matches!(lhs, HirExpr::M20(m) if matches!(m.as_ref(), HirM20Expr::Bit(_)))
        || matches!(rhs, HirExpr::M20(m) if matches!(m.as_ref(), HirM20Expr::Bit(_)));
    let both_bit_places = matches!(lhs, HirExpr::Place(pl) if matches!(pl.effective_ty, HirType::Bit { .. }))
        && matches!(rhs, HirExpr::Place(pr) if matches!(pr.effective_ty, HirType::Bit { .. }));
    if !has_m20_bit && !both_bit_places {
        return Ok(None);
    }
    let (Some(lb), Some(rb)) = (
        extract_bit_expr_for_move_or_cmp(lhs),
        extract_bit_expr_for_move_or_cmp(rhs),
    ) else {
        return Ok(None);
    };
    let max_bits = lb.bit_len().max(rb.bit_len()).max(1);
    let (lp, ll, _) = keep_ok(
        eval_bit_expr_to_packed_buf(&lb, max_bits, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val, HirType::Index),
        state,
    );
    let (rp, rl, _) = keep_ok(
        eval_bit_expr_to_packed_buf(&rb, max_bits, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val, HirType::Index),
        state,
    );
    let raw_kind = emit_i32(
        RuntimeMoveSourceKind::AlphanumericLiteral.to_abi_code(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let null_p = append_val(
        block,
        llvm::zero(llvm_ptr_type(state.ctx), loc),
        prog_ctx.fallback_val,
    );
    let zero_len = emit_i64(0, block, prog_ctx, state, loc);
    let rel_code = match op {
        HirRelOp::Eq => RelCmpOp::Eq,
        HirRelOp::Ne => RelCmpOp::Ne,
        HirRelOp::Lt => RelCmpOp::Lt,
        HirRelOp::Le => RelCmpOp::Le,
        HirRelOp::Gt => RelCmpOp::Gt,
        HirRelOp::Ge => RelCmpOp::Ge,
    }
    .to_abi_code();
    let rel_v = emit_i32(rel_code, block, prog_ctx, state, loc);
    let res = emit_rt_call(
        RtDispatchTarget::CmpAlphaEx,
        &[
            raw_kind, lp, ll, null_p, zero_len, raw_kind, rp, rl, null_p, zero_len, rel_v, null_p,
            zero_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    let zero_32 = emit_i32(0, block, prog_ctx, state, loc);
    let cond = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, res, zero_32, loc),
        prog_ctx.fallback_val,
    );
    finish_ok(Some(cond), state)
}

/// Converts a bit-typed [`HirExpr`] (`HirM20Expr::Bit`, `HirType::Bit` place, or `ZERO`) into a [`HirBitExpr`].
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
fn extract_bit_expr_for_move_or_cmp(expr: &HirExpr) -> Option<HirBitExpr> {
    match expr {
        HirExpr::M20(m) => match m.as_ref() {
            HirM20Expr::Bit(b) => Some((**b).clone()),
            _ => None,
        },
        HirExpr::Place(pl) if matches!(pl.effective_ty, HirType::Bit { .. }) => {
            Some(HirBitExpr::Place(Box::new(pl.clone())))
        }
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            span,
        } => Some(HirBitExpr::Literal {
            bits: vec![b'0'],
            span: *span,
        }),
        _ => None,
    }
}

/// Evaluates `expr` into `out_ptr[0..target_bits]` as unpacked `0_u8` / `1_u8` bit bytes (right-padded with `0_u8`).
///
/// # Arguments
///
/// * `expr` - Bit expression tree.
/// * `target_bits` - Output buffer length in bits (`1` byte per bit).
/// * `out_ptr` - Destination unpacked buffer pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if child evaluation or scratch allocation fails.
fn eval_bit_expr_unpacked<'ctx, 'b, 'e: 'b>(
    expr: &HirBitExpr,
    target_bits: u32,
    out_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    match expr {
        HirBitExpr::Literal { bits, .. } => {
            let mut unpacked: Vec<u8> = bits.iter().map(|&c| u8::from(c == b'1')).collect();
            unpacked.resize(target_bits as usize, 0);
            let (src_ptr, _) = emit_const_slice(&unpacked, block, prog_ctx, state, loc);
            emit_copy_bytes_loop(src_ptr, out_ptr, target_bits, block, prog_ctx, state, loc);
            Ok(())
        }
        HirBitExpr::Place(pl) => {
            emit_unpack_place_bits(pl, target_bits, out_ptr, block, prog_ctx, state, loc)
        }
        HirBitExpr::Not { operand, .. } => {
            keep_unit(
                eval_bit_expr_unpacked(operand, target_bits, out_ptr, block, prog_ctx, state, loc),
                state,
            );
            let own_bits = operand.bit_len().min(target_bits);
            emit_invert_prefix_loop(out_ptr, own_bits, block, prog_ctx, state, loc);
            Ok(())
        }
        HirBitExpr::Binary { op, lhs, rhs, .. } => {
            keep_unit(
                eval_bit_expr_unpacked(lhs, target_bits, out_ptr, block, prog_ctx, state, loc),
                state,
            );
            let rhs_sym = state.alloc_m20_scratch_global(target_bits, loc);
            let rhs_ptr = emit_storage_ptr(&rhs_sym, 0, target_bits, block, prog_ctx, state, loc);
            keep_unit(
                eval_bit_expr_unpacked(rhs, target_bits, rhs_ptr, block, prog_ctx, state, loc),
                state,
            );
            let loop_spec = BinaryBitLoopSpec {
                op: *op,
                lhs_ptr: out_ptr,
                rhs_ptr,
                bit_count: target_bits,
            };
            emit_binary_bit_loop(&loop_spec, block, prog_ctx, state, loc);
            finish_ok((), state)
        }
    }
}

/// Unpacks a `HirType::Bit` storage place into `out_ptr[0..target_bits]` (right-padding beyond `src_bits` with `0_u8`).
///
/// # Arguments
///
/// * `pl` - Source bit [`HirPlace`].
/// * `target_bits` - Destination unpacked bit count.
/// * `out_ptr` - Unpacked `0_u8`/`1_u8` output pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `lower_place_view` fails.
fn emit_unpack_place_bits<'ctx, 'b, 'e: 'b>(
    pl: &HirPlace,
    target_bits: u32,
    out_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let pv = lower_place_view_ok(pl, block, prog_ctx, state);
    let src_bits = match pl.effective_ty {
        HirType::Bit { bit_len } => bit_len.max(1),
        _ => pl.effective_ty.static_byte_size().saturating_mul(8).max(1),
    };
    let src_bytes = src_bits.div_ceil(8).max(1);
    let pad = (src_bytes * 8).saturating_sub(src_bits);

    emit_zero_fill_loop(out_ptr, target_bits, block, prog_ctx, state, loc);
    let copy_bits = src_bits.min(target_bits);
    let raw = state.ctx.raw();
    let idx_ty = Type::index(raw);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let (z_idx, ub_idx, one_idx) = emit_for_bounds(copy_bits, block, prog_ctx, state, loc);

    let body_reg = Region::new();
    let b = body_reg.append_block(Block::new(&[(idx_ty, loc)]));
    let iv = b.argument(0).map_or(prog_ctx.fallback_val, Into::into);
    let iv64 = append_val(
        &b,
        arith::index_cast(iv, i64_ty, loc),
        prog_ctx.fallback_val,
    );
    let pad64 = emit_i64(i64::from(pad), &b, prog_ctx, state, loc);
    let eight64 = emit_i64(8, &b, prog_ctx, state, loc);
    let seven64 = emit_i64(7, &b, prog_ctx, state, loc);
    let pos = append_val(&b, arith::addi(pad64, iv64, loc), prog_ctx.fallback_val);
    let byte_idx = append_val(&b, arith::divui(pos, eight64, loc), prog_ctx.fallback_val);
    let rem = append_val(&b, arith::remui(pos, eight64, loc), prog_ctx.fallback_val);
    let sh64 = append_val(&b, arith::subi(seven64, rem, loc), prog_ctx.fallback_val);
    let sh8 = append_val(&b, arith::trunci(sh64, i8_ty, loc), prog_ctx.fallback_val);
    let s_ep = append_val(
        &b,
        llvm::get_element_ptr_dynamic(raw, pv.ptr, &[byte_idx], i8_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let loaded = append_val(
        &b,
        llvm::load(raw, s_ep, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let shifted = append_val(&b, arith::shrui(loaded, sh8, loc), prog_ctx.fallback_val);
    let one8 = append_val(
        &b,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 1).into(), loc),
        prog_ctx.fallback_val,
    );
    let bit_v = append_val(&b, arith::andi(shifted, one8, loc), prog_ctx.fallback_val);
    let d_ep = append_val(
        &b,
        llvm::get_element_ptr_dynamic(raw, out_ptr, &[iv64], i8_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let _ignored = b.append_operation(llvm::store(
        raw,
        bit_v,
        d_ep,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let _ignored = b.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#for(z_idx, ub_idx, one_idx, body_reg, loc));
    finish_ok((), state)
}

/// Unpacked source and packed destination buffer descriptors for bit-string storage packing.
struct BitPackBuffers<'ctx, 'b> {
    /// Source unpacked `0_u8`/`1_u8` buffer pointer.
    unpacked_ptr: Value<'ctx, 'b>,
    /// Logical bit count (`>= 1`).
    bit_len: u32,
    /// Destination packed storage pointer.
    packed_ptr: Value<'ctx, 'b>,
    /// Destination byte capacity (`bit_len.div_ceil(8)`).
    packed_bytes: u32,
}

/// Packs `buffers.unpacked_ptr[0..bit_len]` (`0_u8` / `1_u8`) into right-justified big-endian `buffers.packed_ptr[0..packed_bytes]`.
///
/// # Arguments
///
/// * `buffers` - Source unpacked and destination packed buffer descriptors.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn pack_unpacked_bits_to_storage<'ctx, 'b, 'e: 'b>(
    buffers: &BitPackBuffers<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    emit_zero_fill_loop(
        buffers.packed_ptr,
        buffers.packed_bytes,
        block,
        prog_ctx,
        state,
        loc,
    );
    let pad = (buffers.packed_bytes * 8).saturating_sub(buffers.bit_len);
    let raw = state.ctx.raw();
    let idx_ty = Type::index(raw);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let (z_idx, ub_idx, one_idx) = emit_for_bounds(buffers.bit_len, block, prog_ctx, state, loc);

    let body_reg = Region::new();
    let b = body_reg.append_block(Block::new(&[(idx_ty, loc)]));
    let iv = b.argument(0).map_or(prog_ctx.fallback_val, Into::into);
    let iv64 = append_val(
        &b,
        arith::index_cast(iv, i64_ty, loc),
        prog_ctx.fallback_val,
    );
    let u_ep = append_val(
        &b,
        llvm::get_element_ptr_dynamic(raw, buffers.unpacked_ptr, &[iv64], i8_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let u_bit = append_val(
        &b,
        llvm::load(raw, u_ep, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let pad64 = emit_i64(i64::from(pad), &b, prog_ctx, state, loc);
    let eight64 = emit_i64(8, &b, prog_ctx, state, loc);
    let seven64 = emit_i64(7, &b, prog_ctx, state, loc);
    let pos = append_val(&b, arith::addi(pad64, iv64, loc), prog_ctx.fallback_val);
    let byte_idx = append_val(&b, arith::divui(pos, eight64, loc), prog_ctx.fallback_val);
    let rem = append_val(&b, arith::remui(pos, eight64, loc), prog_ctx.fallback_val);
    let sh64 = append_val(&b, arith::subi(seven64, rem, loc), prog_ctx.fallback_val);
    let sh8 = append_val(&b, arith::trunci(sh64, i8_ty, loc), prog_ctx.fallback_val);
    let mask = append_val(&b, arith::shli(u_bit, sh8, loc), prog_ctx.fallback_val);
    let p_ep = append_val(
        &b,
        llvm::get_element_ptr_dynamic(raw, buffers.packed_ptr, &[byte_idx], i8_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let cur = append_val(
        &b,
        llvm::load(raw, p_ep, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let next = append_val(&b, arith::ori(cur, mask, loc), prog_ctx.fallback_val);
    let _ignored = b.append_operation(llvm::store(
        raw,
        next,
        p_ep,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let _ignored = b.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#for(z_idx, ub_idx, one_idx, body_reg, loc));
}

/// Emits `(0_index, count_index, 1_index)` bounds for `scf::for`.
///
/// # Arguments
///
/// * `count` - Upper bound iteration count.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_for_bounds<'ctx, 'b, 'e: 'b>(
    count: u32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let idx_ty = Type::index(state.ctx.raw());
    let z = append_val(
        block,
        arith::index_cast(emit_i64(0, block, prog_ctx, state, loc), idx_ty, loc),
        prog_ctx.fallback_val,
    );
    let ub = append_val(
        block,
        arith::index_cast(
            emit_i64(i64::from(count), block, prog_ctx, state, loc),
            idx_ty,
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let step = append_val(
        block,
        arith::index_cast(emit_i64(1, block, prog_ctx, state, loc), idx_ty, loc),
        prog_ctx.fallback_val,
    );
    (z, ub, step)
}

/// Zero-fills `dst_ptr[0..byte_count]` using an `scf::for` byte loop.
///
/// # Arguments
///
/// * `dst_ptr` - Target byte buffer pointer.
/// * `byte_count` - Number of bytes to clear.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_zero_fill_loop<'ctx, 'b, 'e: 'b>(
    dst_ptr: Value<'ctx, 'b>,
    byte_count: u32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let idx_ty = Type::index(raw);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let (z, ub, step) = emit_for_bounds(byte_count, block, prog_ctx, state, loc);
    let body_reg = Region::new();
    let b = body_reg.append_block(Block::new(&[(idx_ty, loc)]));
    let iv = b.argument(0).map_or(prog_ctx.fallback_val, Into::into);
    let iv64 = append_val(
        &b,
        arith::index_cast(iv, i64_ty, loc),
        prog_ctx.fallback_val,
    );
    let zero8 = append_val(
        &b,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    let ep = append_val(
        &b,
        llvm::get_element_ptr_dynamic(raw, dst_ptr, &[iv64], i8_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let _ignored = b.append_operation(llvm::store(
        raw,
        zero8,
        ep,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let _ignored = b.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#for(z, ub, step, body_reg, loc));
}

/// Copies `byte_count` bytes from `src_ptr` into `dst_ptr`.
///
/// # Arguments
///
/// * `src_ptr` - Source byte buffer pointer.
/// * `dst_ptr` - Destination byte buffer pointer.
/// * `byte_count` - Number of bytes to copy.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_copy_bytes_loop<'ctx, 'b, 'e: 'b>(
    src_ptr: Value<'ctx, 'b>,
    dst_ptr: Value<'ctx, 'b>,
    byte_count: u32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let idx_ty = Type::index(raw);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let (z, ub, step) = emit_for_bounds(byte_count, block, prog_ctx, state, loc);
    let body_reg = Region::new();
    let b = body_reg.append_block(Block::new(&[(idx_ty, loc)]));
    let iv = b.argument(0).map_or(prog_ctx.fallback_val, Into::into);
    let iv64 = append_val(
        &b,
        arith::index_cast(iv, i64_ty, loc),
        prog_ctx.fallback_val,
    );
    let src_byte_ptr = append_val(
        &b,
        llvm::get_element_ptr_dynamic(raw, src_ptr, &[iv64], i8_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let val = append_val(
        &b,
        llvm::load(raw, src_byte_ptr, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let dst_byte_ptr = append_val(
        &b,
        llvm::get_element_ptr_dynamic(raw, dst_ptr, &[iv64], i8_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let _ignored = b.append_operation(llvm::store(
        raw,
        val,
        dst_byte_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let _ignored = b.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#for(z, ub, step, body_reg, loc));
}

/// Inverts (`x ^= 1`) the first `prefix_bits` unpacked bytes of `buf_ptr`.
///
/// # Arguments
///
/// * `buf_ptr` - Unpacked `0_u8`/`1_u8` buffer pointer.
/// * `prefix_bits` - Number of leading bits to complement (`B-NOT`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_invert_prefix_loop<'ctx, 'b, 'e: 'b>(
    buf_ptr: Value<'ctx, 'b>,
    prefix_bits: u32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let idx_ty = Type::index(raw);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let (z, ub, step) = emit_for_bounds(prefix_bits, block, prog_ctx, state, loc);
    let body_reg = Region::new();
    let b = body_reg.append_block(Block::new(&[(idx_ty, loc)]));
    let iv = b.argument(0).map_or(prog_ctx.fallback_val, Into::into);
    let iv64 = append_val(
        &b,
        arith::index_cast(iv, i64_ty, loc),
        prog_ctx.fallback_val,
    );
    let ep = append_val(
        &b,
        llvm::get_element_ptr_dynamic(raw, buf_ptr, &[iv64], i8_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let cur = append_val(
        &b,
        llvm::load(raw, ep, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let one8 = append_val(
        &b,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 1).into(), loc),
        prog_ctx.fallback_val,
    );
    let inv = append_val(&b, arith::xori(cur, one8, loc), prog_ctx.fallback_val);
    let _ignored = b.append_operation(llvm::store(
        raw,
        inv,
        ep,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let _ignored = b.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#for(z, ub, step, body_reg, loc));
}

/// Operator, operand buffers, and bit width for an in-place binary boolean bit loop.
struct BinaryBitLoopSpec<'ctx, 'b> {
    /// Binary boolean operator (`And`, `Or`, `Xor`).
    op: HirBitBinOp,
    /// Left/destination unpacked bit buffer pointer.
    lhs_ptr: Value<'ctx, 'b>,
    /// Right unpacked bit buffer pointer.
    rhs_ptr: Value<'ctx, 'b>,
    /// Number of bits to combine.
    bit_count: u32,
}

/// Applies `B-AND`, `B-OR`, or `B-XOR` in-place across `spec.lhs_ptr[0..bit_count]` and `spec.rhs_ptr[0..bit_count]`.
///
/// # Arguments
///
/// * `spec` - Binary boolean operator, unpacked operand buffers, and bit count.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_binary_bit_loop<'ctx, 'b, 'e: 'b>(
    spec: &BinaryBitLoopSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let idx_ty = Type::index(raw);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let (z, ub, step) = emit_for_bounds(spec.bit_count, block, prog_ctx, state, loc);
    let body_reg = Region::new();
    let b = body_reg.append_block(Block::new(&[(idx_ty, loc)]));
    let iv = b.argument(0).map_or(prog_ctx.fallback_val, Into::into);
    let iv64 = append_val(
        &b,
        arith::index_cast(iv, i64_ty, loc),
        prog_ctx.fallback_val,
    );
    let l_ep = append_val(
        &b,
        llvm::get_element_ptr_dynamic(raw, spec.lhs_ptr, &[iv64], i8_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let r_ep = append_val(
        &b,
        llvm::get_element_ptr_dynamic(raw, spec.rhs_ptr, &[iv64], i8_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let lv = append_val(
        &b,
        llvm::load(raw, l_ep, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let rv = append_val(
        &b,
        llvm::load(raw, r_ep, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let comb_op = match spec.op {
        HirBitBinOp::And => arith::andi(lv, rv, loc),
        HirBitBinOp::Or => arith::ori(lv, rv, loc),
        HirBitBinOp::Xor => arith::xori(lv, rv, loc),
    };
    let comb = append_val(&b, comb_op, prog_ctx.fallback_val);
    let _ignored = b.append_operation(llvm::store(
        raw,
        comb,
        l_ep,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let _ignored = b.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#for(z, ub, step, body_reg, loc));
}
