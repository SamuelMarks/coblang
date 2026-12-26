//! Cohesive `driver_ext` submodule for `lower_from_hir`.

use super::driver_ext_part2::{
    compute_root_group_remaining_extent, eval_pic_l_depending_len, find_any_length_using_slot,
    load_any_length_param_size,
};
use super::fast_edit_display::prog_has_marker_item;
use super::fast_moves::compute_dynamic_elem_len;
use super::place_views::try_const_in_bounds_sbcs_refmod;
use super::program_entry::try_compile_dst_numeric_edit_template;
use super::state::compute_raw_c_alias;
use super::{
    BodyExecContext, CmpClass, FastAlphaCmpOperand, FastMoveOutcome, IfStmtSpec,
    LoweredAlphaCmpOperand, MAX_FAST_ALPHA_EQ_BYTES, ModuleLowerState, ProgramLowerCtx,
    ProgramSymbolTables, RtEditI128FastCallSpec, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, eval_expr_as_i64, eval_expr_as_i64_ok, finish_ok, is_static_sbcs_item, keep_ok,
    keep_unit, lower_condition, lower_move_source_args_ok, lower_place_view_ok,
    lower_stmt_slice_ok,
};
use crate::fast_decimal::{
    CachedFastDecimal, FastDecimalBlockCache, FastDecimalExpr, FastNumericEditedMoveReq,
    FastNumericWidth, classify_fast_decimal_expr, emit_fast_decimal_cmp, eval_fast_decimal_expr,
    try_classify_fast_decimal_cmp,
};
use crate::ops::{
    CobolGetReturnCodeOp, CobolGobackOp, CobolSetReturnCodeOp, CobolStopRunOp, GobackMode,
    RtDispatchTarget, llvm_ptr_type,
};
use crate::opt_fastpath::try_classify_fast_int_cmp_for_target;
use coblang_common::{PointerByteWidth, ProgramUnitId, Result, SourceSpan};
use coblang_diag::SymbolInterner;
use coblang_dynload::{SymbolMangleStyle, mangle_program_symbol};
use coblang_hir::{
    DataCategory, DynamicOdoPresence, ExceptionCheckMask, HirCondition, HirConstValue, HirDataItem,
    HirExpr, HirFigurative, HirPlace, HirProgram, HirRelOp, HirReturnMode, HirType,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::{IntegerAttribute, TypeAttribute};
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Splits `req.src_val` into `(lo_i64, hi_i64)` and emits `RtDispatchTarget::EditI128Fast`.
///
/// # Arguments
///
/// * `req` - Source SSA value, width, scale delta, destination place, and compiled template.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_rt_edit_i128_fast_call<'ctx, 'b, 'e: 'b>(
    req: &RtEditI128FastCallSpec<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let (val_lo, val_hi) = if req.eval_w == FastNumericWidth::Bits64 {
        let z64 = emit_i64(0, block, prog_ctx, state, loc);
        let neg1_64 = emit_i64(-1, block, prog_ctx, state, loc);
        let is_neg = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Slt, req.src_val, z64, loc),
            prog_ctx.fallback_val,
        );
        let hi = append_val(block, arith::select(is_neg, neg1_64, z64, loc), z64);
        (req.src_val, hi)
    } else {
        let lo = append_val(
            block,
            arith::trunci(req.src_val, i64_ty, loc),
            prog_ctx.fallback_val,
        );
        let i128_ty: Type<'ctx> = IntegerType::new(raw, 128).into();
        let c64 = append_val(
            block,
            arith::extui(emit_i64(64, block, prog_ctx, state, loc), i128_ty, loc),
            prog_ctx.fallback_val,
        );
        let sh = append_val(
            block,
            arith::shrui(req.src_val, c64, loc),
            prog_ctx.fallback_val,
        );
        let hi = append_val(block, arith::trunci(sh, i64_ty, loc), prog_ctx.fallback_val);
        (lo, hi)
    };
    let scale_diff_v = emit_i32(req.scale_diff, block, prog_ctx, state, loc);
    let dst_view = lower_place_view_ok(req.dst, block, prog_ctx, state);
    let wire = req.tpl.encode_wire();
    let (tpl_ptr, tpl_len) = emit_const_slice(&wire, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::EditI128Fast,
        &[
            val_lo,
            val_hi,
            scale_diff_v,
            dst_view.ptr,
            dst_view.len_i64,
            tpl_ptr,
            tpl_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
}

/// Attempts to lower `MOVE <fast_decimal_expr> TO <FastNumericEditTemplate>` directly to inline SIMD or `coblang_rt_edit_i128_fast`.
///
/// # Arguments
///
/// * `src` - Source numeric expression.
/// * `dst` - Destination `HirPlace`.
/// * `span` - Statement source span.
/// * `bb_cache` - Mutable basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates `CoblangError` if source evaluation, constant interning, or `EditI128Fast` dispatch fails.
pub(super) fn try_lower_fast_numeric_edited_move<'ctx, 'b, 'e: 'b>(
    src: &HirExpr,
    dst: &HirPlace,
    span: SourceSpan,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<FastMoveOutcome> {
    let Some((tpl, dst_scale)) = try_compile_dst_numeric_edit_template(dst, prog_ctx.prog) else {
        return Ok(FastMoveOutcome::FallbackToRuntime);
    };
    let Some(fast_src) = classify_fast_decimal_expr(src, prog_ctx.prog, state.interner) else {
        return Ok(FastMoveOutcome::FallbackToRuntime);
    };
    let (src_scale, src_digits) = fast_src.scale_and_digits();
    let eval_w = if src_digits <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    };
    let loc = state.loc_or_unknown(span);
    let src_val = keep_ok(
        eval_fast_decimal_expr(&fast_src, eval_w, bb_cache, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    if let FastDecimalExpr::Load {
        place: sp,
        scale: ss,
        ..
    } = &fast_src
        && sp.subscripts.is_empty()
        && prog_ctx.non_aliased_fast_items.contains(&sp.item)
        && bb_cache.get_matching(sp.item, *ss).is_none()
    {
        bb_cache.insert(
            sp.item,
            CachedFastDecimal {
                signed_val: src_val,
                width: eval_w,
                scale: *ss,
            },
        );
    }
    let scale_diff = dst_scale - i32::from(src_scale);
    if eval_w == FastNumericWidth::Bits64
        && (state.pointer_width == PointerByteWidth::Bytes4
            || matches!(
                state.decimal_policy.opt_level,
                coblang_common::OptimizationLevel::O3
            ))
        && crate::fast_decimal::is_inline_simd_scatter_eligible(&tpl)
    {
        let dst_view = lower_place_view_ok(dst, block, prog_ctx, state);
        crate::fast_decimal::emit_inline_fast_numeric_edited_move(
            &FastNumericEditedMoveReq {
                src_val,
                scale_diff,
                tpl: &tpl,
                dst_ptr: dst_view.ptr,
            },
            block,
            prog_ctx,
            state,
            loc,
        );
    } else {
        emit_rt_edit_i128_fast_call(
            &RtEditI128FastCallSpec {
                src_val,
                eval_w,
                scale_diff,
                dst,
                tpl: &tpl,
            },
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    if prog_ctx.non_aliased_fast_items.contains(&dst.item) {
        bb_cache.remove(dst.item);
    } else {
        bb_cache.clear();
    }
    finish_ok(FastMoveOutcome::Emitted, state)
}

impl FastAlphaCmpOperand<'_> {
    /// Returns the static byte length (`1..=64`) of this operand before extension.
    #[must_use]
    pub(super) const fn byte_len(&self) -> usize {
        match self {
            Self::ConstBytes { bytes, .. } => bytes.len(),
            Self::StaticPlace { static_len, .. } => *static_len,
        }
    }
}

/// Classifies `expr` into a [`FastAlphaCmpOperand`] when its ASCII byte length is a compile-time constant in `1..=64`.
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
pub(super) fn classify_fast_alpha_cmp_operand<'a>(
    expr: &'a HirExpr,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Option<FastAlphaCmpOperand<'a>> {
    match expr {
        HirExpr::Const { value, .. } => match value {
            HirConstValue::Bytes(b) if (1..=MAX_FAST_ALPHA_EQ_BYTES).contains(&b.len()) => {
                Some(FastAlphaCmpOperand::ConstBytes {
                    bytes: b.clone(),
                    pad_byte: b' ',
                })
            }
            HirConstValue::Figurative(fig) => {
                let rep_b = match fig {
                    HirFigurative::Space => Some(b' '),
                    HirFigurative::LowValue | HirFigurative::Null => Some(0x00),
                    HirFigurative::HighValue => Some(0xFF),
                    HirFigurative::Quote => Some(b'"'),
                    HirFigurative::Zero => Some(b'0'),
                    HirFigurative::All(pat) => match pat.as_slice() {
                        [single] => Some(*single),
                        _ => None,
                    },
                }?;
                Some(FastAlphaCmpOperand::ConstBytes {
                    bytes: vec![rep_b],
                    pad_byte: rep_b,
                })
            }
            _ => None,
        },
        HirExpr::Place(pl) => {
            let check_rm = pl.check_mask.contains(ExceptionCheckMask::BOUND_REF_MOD);
            let hir_item = prog.data_items.get(pl.item.as_u32() as usize);
            let base_ty = hir_item.map_or(&pl.effective_ty, |it| &it.ty);
            if !is_static_sbcs_item(pl.item, base_ty, prog) {
                return None;
            }
            if let Some(rm) = &pl.refmod {
                if check_rm {
                    return None;
                }
                let (_, const_len) =
                    try_const_in_bounds_sbcs_refmod(pl, rm, base_ty, prog, interner)?;
                let len_usz = usize::try_from(const_len).unwrap_or(0);
                if !(1..=MAX_FAST_ALPHA_EQ_BYTES).contains(&len_usz) {
                    return None;
                }
                return Some(FastAlphaCmpOperand::StaticPlace {
                    place: pl,
                    static_len: len_usz,
                });
            }
            if !matches!(
                pl.effective_ty,
                HirType::Alphabetic { .. }
                    | HirType::Alphanumeric { .. }
                    | HirType::AlphanumericEdited { .. }
                    | HirType::NumericEdited { .. }
                    | HirType::Group {
                        odo_presence: DynamicOdoPresence::StaticSize,
                        ..
                    }
            ) {
                return None;
            }
            let len_usz = usize::try_from(pl.effective_ty.static_byte_size()).unwrap_or(0);
            if !(1..=MAX_FAST_ALPHA_EQ_BYTES).contains(&len_usz) {
                return None;
            }
            Some(FastAlphaCmpOperand::StaticPlace {
                place: pl,
                static_len: len_usz,
            })
        }
        _ => None,
    }
}

impl LoweredAlphaCmpOperand<'_, '_, '_> {
    /// Returns `true` when reading `chunk_sz` bytes at `offset` stays wholly in-bounds or wholly in trailing padding.
    ///
    /// # Arguments
    ///
    /// * `offset` - Zero-based byte offset into the comparison window.
    /// * `chunk_sz` - Power-of-two load size (`1`, `2`, `4`, or `8`).
    #[must_use]
    pub(super) const fn chunk_fits(&self, offset: usize, chunk_sz: usize) -> bool {
        match self {
            Self::StaticSlice { static_len, .. } => {
                offset >= *static_len || offset + chunk_sz <= *static_len
            }
            Self::ConstBytes { .. } => true,
        }
    }
}

/// Lowers a classified [`FastAlphaCmpOperand`] into a [`LoweredAlphaCmpOperand`].
///
/// # Arguments
///
/// * `op` - Classified fast alphanumeric operand.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
pub(super) fn lower_fast_alpha_operand<'a, 'ctx, 'b, 'e: 'b>(
    op: &'a FastAlphaCmpOperand<'_>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> LoweredAlphaCmpOperand<'a, 'ctx, 'b> {
    match op {
        FastAlphaCmpOperand::StaticPlace { place, static_len } => {
            let base_ptr = lower_place_view_ok(place, block, prog_ctx, state).ptr;
            LoweredAlphaCmpOperand::StaticSlice {
                base_ptr,
                static_len: *static_len,
            }
        }
        FastAlphaCmpOperand::ConstBytes { bytes, pad_byte } => LoweredAlphaCmpOperand::ConstBytes {
            bytes: bytes.as_slice(),
            pad_byte: *pad_byte,
        },
    }
}

/// Emits an unaligned (`align 1`) load or compile-time space-padded integer constant for `chunk_sz` (`1`, `2`, `4`, or `8`)
/// starting at `offset` within `opnd`.
///
/// # Arguments
///
/// * `opnd` - Lowered fast alphanumeric comparison operand.
/// * `offset` - Byte offset from the start of the comparison (`offset + chunk_sz <= opnd.len()` or `offset >= opnd.len()`).
/// * `chunk_sz` - Power-of-two chunk byte count (`1`, `2`, `4`, or `8`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_alpha_eq_chunk_val<'ctx, 'b, 'e: 'b>(
    opnd: &LoweredAlphaCmpOperand<'_, 'ctx, 'b>,
    offset: usize,
    chunk_sz: usize,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let bits = u32::try_from(chunk_sz * 8).unwrap_or(8);
    let int_ty: Type<'ctx> = IntegerType::new(raw, bits).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    if let LoweredAlphaCmpOperand::StaticSlice {
        base_ptr,
        static_len,
    } = opnd
        && offset < *static_len
    {
        let c_ptr = if offset == 0 {
            *base_ptr
        } else {
            let off_v = emit_i64(
                i64::try_from(offset).unwrap_or(0),
                block,
                prog_ctx,
                state,
                loc,
            );
            append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, *base_ptr, &[off_v], i8_ty, ptr_ty, loc),
                *base_ptr,
            )
        };
        let opts = llvm::LoadStoreOptions::new().align(Some(IntegerAttribute::new(i64_ty, 1)));
        return append_val(
            block,
            llvm::load(raw, c_ptr, int_ty, loc, opts),
            prog_ctx.fallback_val,
        );
    }
    let mut word_bytes = [b' '; 8];
    if let LoweredAlphaCmpOperand::ConstBytes { bytes, pad_byte } = opnd {
        word_bytes.fill(*pad_byte);
        for (idx, dst_b) in word_bytes.iter_mut().take(chunk_sz).enumerate() {
            *dst_b = bytes.get(offset + idx).copied().unwrap_or(*pad_byte);
        }
    }
    let [b0, b1, b2, b3, _, _, _, _] = word_bytes;
    let packed_word = if state.target_endianness.is_big_endian() {
        match chunk_sz {
            1 => u64::from(b0),
            2 => u64::from(u16::from_be_bytes([b0, b1])),
            4 => u64::from(u32::from_be_bytes([b0, b1, b2, b3])),
            _ => u64::from_be_bytes(word_bytes),
        }
    } else {
        match chunk_sz {
            1 => u64::from(b0),
            2 => u64::from(u16::from_le_bytes([b0, b1])),
            4 => u64::from(u32::from_le_bytes([b0, b1, b2, b3])),
            _ => u64::from_le_bytes(word_bytes),
        }
    };
    let signed_word = i64::from_ne_bytes(packed_word.to_ne_bytes());
    if chunk_sz == 8 {
        emit_i64(signed_word, block, prog_ctx, state, loc)
    } else {
        append_val(
            block,
            arith::constant(raw, IntegerAttribute::new(int_ty, signed_word).into(), loc),
            prog_ctx.fallback_val,
        )
    }
}

/// Partitions `0..max_len` into non-straddling `(offset, chunk_sz)` power-of-two windows (`8`, `4`, `2`, `1`)
/// for [`try_lower_fast_alpha_cmp`].
///
/// # Arguments
///
/// * `l_low` - Lowered left operand.
/// * `r_low` - Lowered right operand.
/// * `max_len` - Padded comparison byte length (`1..=64`).
pub(super) fn collect_alpha_cmp_chunks(
    l_low: &LoweredAlphaCmpOperand<'_, '_, '_>,
    r_low: &LoweredAlphaCmpOperand<'_, '_, '_>,
    max_len: usize,
) -> Vec<(usize, usize)> {
    let mut chunks = Vec::with_capacity(max_len.div_ceil(8).max(1));
    let mut offset = 0_usize;
    while offset < max_len {
        let rem = max_len - offset;
        let chunk_sz = [8_usize, 4, 2, 1]
            .into_iter()
            .find(|&csz| {
                csz <= rem && l_low.chunk_fits(offset, csz) && r_low.chunk_fits(offset, csz)
            })
            .unwrap_or(1);
        chunks.push((offset, chunk_sz));
        offset += chunk_sz;
    }
    chunks
}

/// Emits a big-endian unsigned integer (`i8`, `i16`, `i32`, or `i64`) for the `(offset, chunk_sz)`
///
/// window of `opnd`, using unaligned `llvm.load` + `llvm.intr.bswap` for in-bounds memory slices and
/// compile-time big-endian constants for literals / trailing space padding.
///
/// # Arguments
///
/// * `opnd` - Lowered fast alphanumeric comparison operand.
/// * `offset` - Zero-based byte offset within the comparison window.
/// * `chunk_sz` - Power-of-two chunk byte count (`1`, `2`, `4`, or `8`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_alpha_be_chunk_val<'ctx, 'b, 'e: 'b>(
    opnd: &LoweredAlphaCmpOperand<'_, 'ctx, 'b>,
    offset: usize,
    chunk_sz: usize,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let bits = u32::try_from(chunk_sz * 8).unwrap_or(8);
    let word_ty: Type<'ctx> = IntegerType::new(raw, bits).into();
    if let LoweredAlphaCmpOperand::StaticSlice { static_len, .. } = opnd
        && offset < *static_len
    {
        let loaded = emit_alpha_eq_chunk_val(opnd, offset, chunk_sz, block, prog_ctx, state, loc);
        if chunk_sz == 1 || state.target_endianness.is_big_endian() {
            return loaded;
        }
        return append_val(
            block,
            llvm::intr_bswap(loaded, word_ty, loc),
            prog_ctx.fallback_val,
        );
    }
    let mut be_val = 0_u64;
    for idx in 0..chunk_sz {
        let b = match opnd {
            LoweredAlphaCmpOperand::ConstBytes { bytes, pad_byte } => {
                bytes.get(offset + idx).copied().unwrap_or(*pad_byte)
            }
            LoweredAlphaCmpOperand::StaticSlice { .. } => b' ',
        };
        be_val = (be_val << 8) | u64::from(b);
    }
    let imm_i64 = i64::from_ne_bytes(be_val.to_ne_bytes());
    if chunk_sz == 8 {
        emit_i64(imm_i64, block, prog_ctx, state, loc)
    } else {
        append_val(
            block,
            arith::constant(raw, IntegerAttribute::new(word_ty, imm_i64).into(), loc),
            prog_ctx.fallback_val,
        )
    }
}

/// Lowers fixed-length ASCII alphanumeric equality and relational comparisons (`1..=64` bytes,
/// including `8`, `16`, `32`, and `64` bytes) directly to inline unaligned integer loads (`i64.load`
/// + `llvm.intr.bswap` + branchless `arith.select` on WASM/x86-64/ARM64) with `0` FFI calls.
///
/// # Arguments
///
/// * `op` - Relational operator.
/// * `lhs` - Left operand expression.
/// * `rhs` - Right operand expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if place view lowering fails.
pub(super) fn try_lower_fast_alpha_cmp<'ctx, 'b, 'e: 'b>(
    op: HirRelOp,
    lhs: &HirExpr,
    rhs: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Option<Value<'ctx, 'b>>> {
    if prog_ctx.has_ec_tracking
        || prog_ctx.prog.collating_sequence.is_some()
        || prog_ctx.prog.formatting.internal_charset != coblang_hir::HirInternalCharset::Ascii
    {
        return Ok(None);
    }
    let Some(l_op) = classify_fast_alpha_cmp_operand(lhs, prog_ctx.prog, state.interner) else {
        return Ok(None);
    };
    let Some(r_op) = classify_fast_alpha_cmp_operand(rhs, prog_ctx.prog, state.interner) else {
        return Ok(None);
    };
    let max_len = l_op.byte_len().max(r_op.byte_len());
    let l_low = lower_fast_alpha_operand(&l_op, block, prog_ctx, state);
    let r_low = lower_fast_alpha_operand(&r_op, block, prog_ctx, state);
    let chunks = collect_alpha_cmp_chunks(&l_low, &r_low, max_len);
    let raw = state.ctx.raw();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let true_i1 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 1).into(), loc),
        prog_ctx.fallback_val,
    );

    if matches!(op, HirRelOp::Eq | HirRelOp::Ne) {
        let mut all_eq_opt: Option<Value<'ctx, 'b>> = None;
        for &(offset, chunk_sz) in &chunks {
            let lv = emit_alpha_eq_chunk_val(&l_low, offset, chunk_sz, block, prog_ctx, state, loc);
            let rv = emit_alpha_eq_chunk_val(&r_low, offset, chunk_sz, block, prog_ctx, state, loc);
            let eq_i1 = append_val(
                block,
                arith::cmpi(raw, CmpiPredicate::Eq, lv, rv, loc),
                prog_ctx.fallback_val,
            );
            all_eq_opt = Some(all_eq_opt.map_or(eq_i1, |prev| {
                append_val(block, arith::andi(prev, eq_i1, loc), prog_ctx.fallback_val)
            }));
        }
        let all_eq = all_eq_opt.unwrap_or(true_i1);
        let out = if op == HirRelOp::Ne {
            append_val(
                block,
                arith::xori(all_eq, true_i1, loc),
                prog_ctx.fallback_val,
            )
        } else {
            all_eq
        };
        return finish_ok(Some(out), state);
    }

    let (strict_pred, last_pred) = match op {
        HirRelOp::Lt => (CmpiPredicate::Ult, CmpiPredicate::Ult),
        HirRelOp::Le => (CmpiPredicate::Ult, CmpiPredicate::Ule),
        HirRelOp::Gt => (CmpiPredicate::Ugt, CmpiPredicate::Ugt),
        _ => (CmpiPredicate::Ugt, CmpiPredicate::Uge),
    };
    let mut rel_acc_opt: Option<Value<'ctx, 'b>> = None;
    for &(offset, chunk_sz) in chunks.iter().rev() {
        let lv = emit_alpha_be_chunk_val(&l_low, offset, chunk_sz, block, prog_ctx, state, loc);
        let rv = emit_alpha_be_chunk_val(&r_low, offset, chunk_sz, block, prog_ctx, state, loc);
        rel_acc_opt = Some(rel_acc_opt.map_or_else(
            || {
                append_val(
                    block,
                    arith::cmpi(raw, last_pred, lv, rv, loc),
                    prog_ctx.fallback_val,
                )
            },
            |tail_cmp| {
                let word_eq = append_val(
                    block,
                    arith::cmpi(raw, CmpiPredicate::Eq, lv, rv, loc),
                    prog_ctx.fallback_val,
                );
                let word_strict = append_val(
                    block,
                    arith::cmpi(raw, strict_pred, lv, rv, loc),
                    prog_ctx.fallback_val,
                );
                append_val(
                    block,
                    arith::select(word_eq, tail_cmp, word_strict, loc),
                    prog_ctx.fallback_val,
                )
            },
        ));
    }
    finish_ok(Some(rel_acc_opt.unwrap_or(true_i1)), state)
}

/// Lowers an alphanumeric/group relational comparison (`CmpAlphaEx`) to an `i1` `Value`.
///
/// # Arguments
///
/// * `lhs` - Left-hand expression.
/// * `rhs` - Right-hand expression.
/// * `rel_v` - Encoded `RelCmpOp` `i32` value.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if operand lowering, collation table interning, or `CmpAlphaEx` dispatch fails.
pub(super) fn lower_alpha_compare_cond<'ctx, 'b, 'e: 'b>(
    lhs: &HirExpr,
    rhs: &HirExpr,
    rel_v: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let (lk, lp, ll, lsp, lsl) = lower_move_source_args_ok(lhs, block, prog_ctx, state, loc);
    let (rk, rp, rl, rsp, rsl) = lower_move_source_args_ok(rhs, block, prog_ctx, state, loc);
    let (coll_ptr, coll_len) = if let Some(alpha) = prog_ctx
        .prog
        .collating_sequence
        .and_then(|idx| prog_ctx.prog.alphabets.get(idx))
    {
        emit_const_slice(&alpha.ranks, block, prog_ctx, state, loc)
    } else {
        let null_p = append_val(
            block,
            llvm::zero(llvm_ptr_type(state.ctx), loc),
            prog_ctx.fallback_val,
        );
        (null_p, emit_i64(0, block, prog_ctx, state, loc))
    };
    let res = emit_rt_call(
        RtDispatchTarget::CmpAlphaEx,
        &[
            lk, lp, ll, lsp, lsl, rk, rp, rl, rsp, rsl, rel_v, coll_ptr, coll_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    let one = emit_i32(1, block, prog_ctx, state, loc);
    finish_ok(
        append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, res, one, loc),
            prog_ctx.fallback_val,
        ),
        state,
    )
}

/// Returns `true` when `lhs` and `rhs` form an ISO COBOL algebraic numeric comparison.
///
/// # Arguments
///
/// * `lhs` - Left-hand operand expression.
/// * `rhs` - Right-hand operand expression.
pub(super) fn is_numeric_cmp_pair(lhs: &HirExpr, rhs: &HirExpr) -> bool {
    let lc = classify_cmp_operand(lhs);
    let rc = classify_cmp_operand(rhs);
    matches!(
        (lc, rc),
        (CmpClass::Numeric, CmpClass::Numeric | CmpClass::FigZero)
            | (CmpClass::FigZero, CmpClass::Numeric)
    )
}

/// Classifies `expr` for numeric vs alphanumeric relational comparison.
///
/// # Arguments
///
/// * `expr` - Operand expression.
pub(super) fn classify_cmp_operand(expr: &HirExpr) -> CmpClass {
    match expr {
        HirExpr::Place(pl) => match pl.effective_ty.category() {
            DataCategory::Numeric | DataCategory::Index | DataCategory::BooleanBit => {
                CmpClass::Numeric
            }
            _ => CmpClass::NonNumeric,
        },
        HirExpr::Const { value, .. } => match value {
            HirConstValue::Decimal { .. } | HirConstValue::Float(_) => CmpClass::Numeric,
            HirConstValue::Figurative(HirFigurative::Zero) => CmpClass::FigZero,
            _ => CmpClass::NonNumeric,
        },
        HirExpr::LengthOf(_) | HirExpr::Neg(_) | HirExpr::Binary { .. } => CmpClass::Numeric,
        HirExpr::M12Call(c) => match c.return_ty.category() {
            DataCategory::Numeric | DataCategory::Index => CmpClass::Numeric,
            _ => CmpClass::NonNumeric,
        },
        HirExpr::M20(m) => match m.as_ref() {
            coblang_hir::HirM20Expr::OoInlineInvoke(inv)
                if matches!(
                    inv.return_ty.category(),
                    DataCategory::Numeric | DataCategory::Index
                ) =>
            {
                CmpClass::Numeric
            }
            _ => CmpClass::NonNumeric,
        },
        HirExpr::AddressOf(_) | HirExpr::CallFunction { .. } => CmpClass::NonNumeric,
    }
}

/// Lowers `HirStmt::If` into a structured `scf.if` operation.
///
/// # Arguments
///
/// * `spec` - Condition, `TRUE`/`FALSE` statement slices, and statement span.
/// * `bb_cache` - Active basic-block SSA register cache (read for `spec.cond`, then cleared across control flow).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates `CoblangError` if condition or branch body lowering fails.
pub(super) fn lower_if<'ctx, 'b, 'e: 'b>(
    spec: &IfStmtSpec<'_>,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let prev_cond_span = prog_ctx.cond_stmt_span.replace(Some(spec.span));
    let cond_res = if let HirCondition::Compare { op, lhs, rhs } = spec.cond
        && is_numeric_cmp_pair(lhs, rhs)
        && prog_ctx.prog.arithmetic_mode == coblang_hir::HirArithmeticMode::Native
        && !prog_ctx.has_ec_tracking
        && !prog_has_marker_item(prog_ctx.prog, state.interner, "__COBLANG_NO_FAST_COMPARE")
        && !prog_has_marker_item(prog_ctx.prog, state.interner, "__COBLANG_GNU_DEBUG_NUMERIC")
        && try_classify_fast_int_cmp_for_target(lhs, rhs, state.interner, state.pointer_width)
            .is_none()
        && let Some(dec_cmp) =
            try_classify_fast_decimal_cmp(lhs, rhs, prog_ctx.prog, state.interner)
    {
        emit_fast_decimal_cmp(*op, &dec_cmp, bb_cache, block, prog_ctx, state, loc)
    } else {
        lower_condition(spec.cond, spec.span, block, prog_ctx, state)
    };
    prog_ctx.cond_stmt_span.set(prev_cond_span);
    bb_cache.clear();
    let cond_val = cond_res?;

    let then_region = Region::new();
    let then_blk = then_region.append_block(Block::new(&[]));
    lower_stmt_slice_ok(spec.then_body, &then_blk, prog_ctx, state);
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

    let else_region = Region::new();
    let else_blk = else_region.append_block(Block::new(&[]));
    lower_stmt_slice_ok(spec.else_body, &else_blk, prog_ctx, state);
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));

    let _ignored = block.append_operation(scf::r#if(cond_val, &[], then_region, else_region, loc));
    finish_ok((), state)
}

/// Lowers `STOP RUN`, `GOBACK`, and `EXIT PROGRAM`.
///
/// # Arguments
///
/// * `mode` - Return/termination flavor.
/// * `code` - Optional explicit return-code expression.
/// * `span` - Statement source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if return-code evaluation or `cobol.stop_run` / `cobol.goback` construction fails.
pub(super) fn lower_return<'ctx, 'b, 'e: 'b>(
    mode: HirReturnMode,
    code: Option<&HirExpr>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
    let _ignored = TypeAttribute::new(i32_ty);
    match mode {
        HirReturnMode::StopRun => {
            let status_val = if let Some(expr) = code {
                let v64 = eval_expr_as_i64(expr, block, prog_ctx, state)?;
                append_val(
                    block,
                    arith::trunci(v64, i32_ty, loc),
                    prog_ctx.fallback_val,
                )
            } else {
                let get_op =
                    crate::ops::unwrap_built_op(CobolGetReturnCodeOp.build(state.ctx, loc), loc);
                append_val(block, get_op, prog_ctx.fallback_val)
            };
            let op = crate::ops::unwrap_built_op(
                CobolStopRunOp { status: status_val }.build(state.ctx, loc),
                loc,
            );
            let _ignored = block.append_operation(op);
            Ok(())
        }
        HirReturnMode::Goback | HirReturnMode::ExitProgram => {
            if let Some(expr) = code {
                let v64 = eval_expr_as_i64_ok(expr, block, prog_ctx, state);
                let cval = append_val(
                    block,
                    arith::trunci(v64, i32_ty, loc),
                    prog_ctx.fallback_val,
                );
                let set_op = crate::ops::unwrap_built_op(
                    CobolSetReturnCodeOp { code: cval }.build(state.ctx, loc),
                    loc,
                );
                let _ignored = block.append_operation(set_op);
            } else if prog_ctx.is_udf_unit() {
                keep_unit(
                    crate::lower_m11::emit_udf_returning_len_sync(block, prog_ctx, state, loc),
                    state,
                );
            } else {
                keep_unit(
                    crate::lower_m11::emit_returning_item_sync(block, prog_ctx, state, loc),
                    state,
                );
            }
            let gb_mode = match mode {
                HirReturnMode::ExitProgram => GobackMode::ExitProgram,
                HirReturnMode::Goback | HirReturnMode::StopRun => GobackMode::Goback,
            };
            let op = crate::ops::unwrap_built_op(
                CobolGobackOp { mode: gb_mode }.build(state.ctx, loc),
                loc,
            );
            let _ignored = block.append_operation(op);
            finish_ok((), state)
        }
    }
}

/// Registers `FUNCTION-ID` User-Defined Function units into module symbol and parameter tables.
///
/// # Arguments
///
/// * `functions` - Lowered HIR `FUNCTION-ID` units.
/// * `interner` - Symbol interner for external name lookup.
/// * `sym_tables` - Mutable symbol deduplication tables.
/// * `emitted_rc_roots` - Root `RETURN-CODE` storage slot list.
/// * `udf_unit_ids` - Set of UDF `ProgramUnitId`s.
/// * `udf_param_types` - Output map of `__UDF_<EXT>` formal parameter types and formatting.
/// * `flattened` - Flattened `(program, rc_sym)` emission queue.
pub(super) fn register_udf_units_m12<'a>(
    functions: &'a [coblang_hir::HirFunction],
    interner: &SymbolInterner,
    sym_tables: &mut ProgramSymbolTables,
    emitted_rc_roots: &mut Vec<(String, SourceSpan)>,
    udf_unit_ids: &mut BTreeSet<ProgramUnitId>,
    udf_param_types: &mut BTreeMap<
        String,
        (Vec<Option<HirType>>, coblang_hir::HirProgramFormatting),
    >,
    flattened: &mut Vec<(&'a HirProgram, String)>,
) {
    for (udf_idx, udf) in functions.iter().enumerate() {
        let rc_sym = format!("__coblang_rc_udf_{udf_idx}");
        emitted_rc_roots.push((rc_sym.clone(), udf.body.span));
        let ext_orig = interner
            .resolve_original(udf.external_name)
            .unwrap_or("UDF");
        let ext_upper = ext_orig.trim().to_ascii_uppercase();
        let udf_key = format!("__UDF_{ext_upper}");
        let param_tys: Vec<Option<HirType>> = udf
            .body
            .using_params
            .iter()
            .filter(|up| up.source == coblang_hir::HirParamSource::Using)
            .map(|up| {
                if up.length_mode == coblang_hir::HirParamLengthMode::AnyLength {
                    None
                } else {
                    udf.body
                        .data_items
                        .get(up.item.as_u32() as usize)
                        .map(|di| di.ty.clone())
                }
            })
            .collect();
        let _ignored = udf_param_types.insert(udf_key.clone(), (param_tys, udf.body.formatting));
        let base_canon = mangle_program_symbol(ext_orig, SymbolMangleStyle::CobolCanonical);
        let canon = if sym_tables.used_syms.insert(base_canon.clone()) {
            base_canon
        } else {
            let fallback_canon = mangle_program_symbol(&udf_key, SymbolMangleStyle::CobolCanonical);
            let _ignored = sym_tables.used_syms.insert(fallback_canon.clone());
            fallback_canon
        };
        let candidate_alias = compute_raw_c_alias(ext_orig);
        let raw_alias = if !candidate_alias.is_empty()
            && sym_tables.used_syms.insert(candidate_alias.clone())
        {
            candidate_alias
        } else {
            String::new()
        };
        sym_tables.in_module_programs.insert(udf_key, canon.clone());
        sym_tables
            .program_symbols
            .insert(udf.body.id, (canon, raw_alias));
        let _ignored = udf_unit_ids.insert(udf.body.id);
        flattened.push((&udf.body, rc_sym));
    }
}

/// Resolves the ISO `EXCEPTION-LOCATION` paragraph or `para OF section` label for `body_ctx`.
///
/// # Arguments
///
/// * `body_ctx` - Active body execution context.
/// * `prog` - Enclosing HIR program.
/// * `interner` - Symbol interner.
pub(super) fn resolve_active_proc_label(
    body_ctx: BodyExecContext,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Option<String> {
    match body_ctx {
        BodyExecContext::Paragraph { pid, .. } => prog.procedures.get(pid as usize).and_then(|p| {
            interner.resolve_original(p.name).ok().map(|pname| {
                if p.kind == coblang_hir::HirProcKind::SectionHeader {
                    return pname.to_owned();
                }
                let enclosing_sec = prog
                    .procedures
                    .get(..pid as usize)
                    .and_then(|prefix| {
                        prefix.iter().rev().find(|cand| {
                            cand.kind == coblang_hir::HirProcKind::SectionHeader
                                && cand.section_end.as_u32() >= pid
                        })
                    })
                    .and_then(|sec| interner.resolve_original(sec.name).ok());
                enclosing_sec
                    .map_or_else(|| pname.to_owned(), |sname| format!("{pname} OF {sname}"))
            })
        }),
        BodyExecContext::ProgramEntry | BodyExecContext::EntryHelper => None,
    }
}

/// Computes `(base_item_len_val, effective_len_i64)` for a `HirPlace`, accounting for `ANY LENGTH` and dynamic `ODO`.
///
/// # Arguments
///
/// * `place` - Resolved HIR place expression.
/// * `hir_item` - Optional underlying [`HirDataItem`].
/// * `static_elem_len` - Static element byte length from storage layout.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if dynamic ODO or `ANY LENGTH` size emission fails.
pub(super) fn compute_place_item_lengths<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    hir_item: Option<&HirDataItem>,
    static_elem_len: u32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let any_len_slot = find_any_length_using_slot(place.item, prog_ctx);
    let pic_l_dep = (!place
        .check_mask
        .contains(ExceptionCheckMask::STATIC_PIC_L_LEN))
    .then(|| prog_ctx.prog.pic_l_depending.get(&place.item).copied())
    .flatten();

    let base_item_len_val = if let Some(slot_idx) = any_len_slot {
        keep_ok(
            load_any_length_param_size(slot_idx, block, prog_ctx, state, loc),
            prog_ctx.fallback_val,
            state,
        )
    } else if let Some(dep_pair) = pic_l_dep {
        eval_pic_l_depending_len(
            dep_pair,
            static_elem_len,
            place,
            block,
            prog_ctx,
            state,
            loc,
        )
    } else if !matches!(
        place.effective_ty,
        HirType::Group {
            odo_presence: DynamicOdoPresence::StaticSize,
            ..
        }
    ) && let Some(it) = hir_item.filter(|it| {
        matches!(
            it.ty,
            HirType::Group {
                odo_presence: DynamicOdoPresence::HasDynamicOdo,
                ..
            }
        )
    }) {
        keep_ok(
            compute_dynamic_elem_len(it, place.check_mask, place.span, block, prog_ctx, state),
            prog_ctx.fallback_val,
            state,
        )
    } else if place.refmod.is_some()
        && let Some(it) = hir_item.filter(|it| it.parent.is_some())
        && (!place.check_mask.contains(ExceptionCheckMask::BOUND_REF_MOD)
            || place
                .check_mask
                .contains(ExceptionCheckMask::REF_MOD_GROUP_BOUNDS)
            || prog_has_marker_item(
                prog_ctx.prog,
                state.interner,
                "__COBLANG_REFMOD_GROUP_BOUNDS",
            ))
    {
        let group_rem = compute_root_group_remaining_extent(it, prog_ctx.prog, static_elem_len);
        emit_i64(i64::from(group_rem.max(1)), block, prog_ctx, state, loc)
    } else {
        emit_i64(
            i64::from(static_elem_len.max(1)),
            block,
            prog_ctx,
            state,
            loc,
        )
    };

    let len_i64 = if any_len_slot.is_some()
        || pic_l_dep.is_some()
        || matches!(
            place.effective_ty,
            HirType::Group {
                odo_presence: DynamicOdoPresence::HasDynamicOdo,
                ..
            }
        ) {
        base_item_len_val
    } else {
        emit_i64(
            i64::from(
                place
                    .effective_ty
                    .static_byte_size_for_target(state.pointer_width)
                    .max(1),
            ),
            block,
            prog_ctx,
            state,
            loc,
        )
    };
    finish_ok((base_item_len_val, len_i64), state)
}
