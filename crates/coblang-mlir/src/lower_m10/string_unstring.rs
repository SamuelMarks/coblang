//! Cohesive `string_unstring` submodule for `lower_m10`.

use super::env_and_console::emit_m10_cond_branches;
use super::inspect_and_transform::{
    classify_fast_string_pieces, emit_fast_string_copies, is_plain_left_alpha_or_static_group,
    is_raw_sbcs_source_type, resolve_place_root_id, try_const_single_byte_expr,
};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_i32, emit_i64, emit_rt_call, finish_ok,
    keep_unit, lower_place_view_ok, lower_stmt_ok,
};
use crate::ops::{RtDispatchTarget, llvm_ptr_type};
use coblang_common::Result;
use coblang_hir::{
    BinaryEndianness, HirInspectAction, HirInspectQualifier, HirInspectReplaceClause,
    HirInspectSpec, HirInspectTallyClause, HirInternalCharset, HirPlace, HirStringSpec, HirType,
    HirUnstringMode, HirUnstringSpec, Signedness, TruncationPolicy,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::{BoolAttribute, IntegerAttribute};
use melior::ir::block::BlockLike;
use melior::ir::operation::OperationBuilder;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Identifier, Location, Region, RegionLike, Type, Value};

/// Lowers `STRING ... DELIMITED BY SIZE ... INTO dst` directly into inline `llvm.intr.memcpy` / `i8` stores
/// when all source pieces and `into` have static single-byte lengths without source/target aliasing.
///
/// # Arguments
///
/// * `spec` - Resolved [`HirStringSpec`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if place view or overflow handler lowering fails.
pub(super) fn try_lower_fast_string_delimited_by_size<'ctx, 'b, 'e: 'b>(
    spec: &HirStringSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<bool> {
    let Some((classified, dst_len, total_src_len)) = classify_fast_string_pieces(spec, prog_ctx)
    else {
        return Ok(false);
    };
    let into_pv = lower_place_view_ok(&spec.into, block, prog_ctx, state);
    emit_fast_string_copies(
        into_pv.ptr,
        dst_len,
        &classified,
        block,
        prog_ctx,
        state,
        loc,
    );

    let chosen_branch = if total_src_len > dst_len {
        &spec.on_overflow
    } else {
        &spec.not_on_overflow
    };
    for st in chosen_branch {
        lower_stmt_ok(st, block, prog_ctx, state);
    }
    finish_ok(true, state)
}

/// Appends an `llvm.intr.memcpy(dst_ptr, src_ptr, len_i64, isVolatile=false)` operation to `block`.
///
/// # Arguments
///
/// * `dst_ptr` - Destination `!llvm.ptr`.
/// * `src_ptr` - Source `!llvm.ptr`.
/// * `len_i64` - Copy byte length (`i64`).
/// * `block` - Target insertion block.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_inline_memcpy<'ctx, 'b>(
    dst_ptr: Value<'ctx, 'b>,
    src_ptr: Value<'ctx, 'b>,
    len_i64: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let _ignored = OperationBuilder::new("llvm.intr.memcpy", loc)
        .add_operands(&[dst_ptr, src_ptr, len_i64])
        .add_attributes(&[(
            Identifier::new(raw, "isVolatile"),
            BoolAttribute::new(raw, false).into(),
        )])
        .build()
        .map(|op| block.append_operation(op));
}

/// Returns `true` when `place` is an unscaled native `BinaryInt` (`1`/`2`/`4`/`8` bytes) or `Index` counter.
///
/// # Arguments
///
/// * `place` - Candidate counter [`HirPlace`].
#[must_use]
pub(super) const fn can_emit_fast_counter_add(place: &HirPlace) -> bool {
    match &place.effective_ty {
        HirType::Index => true,
        HirType::BinaryInt {
            byte_width: 1 | 2 | 4 | 8,
            scale,
            endian: BinaryEndianness::Native,
            ..
        } => scale.get() == 0,
        _ => false,
    }
}

/// Computes `10^digits` in `i64` (`1..=18`).
///
/// # Arguments
///
/// * `digits` - Decimal digit count (`1..=18`).
#[must_use]
pub(super) const fn pow10_i64(digits: u8) -> i64 {
    let mut acc = 1_i64;
    let mut i = 0_u8;
    while i < digits {
        acc = acc.saturating_mul(10);
        i += 1;
    }
    acc
}

/// Stores `val_i64` into fast native counter `place` inline without `DecimalEvalStack` FFI calls.
///
/// # Arguments
///
/// * `val_i64` - `i64` pointer or count value.
/// * `place` - Destination [`HirPlace`] verified via [`can_emit_fast_counter_add`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_place_view` or a downstream fallible operation fails.
pub(super) fn emit_fast_counter_store<'ctx, 'b, 'e: 'b>(
    val_i64: Value<'ctx, 'b>,
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let pv = lower_place_view_ok(place, block, prog_ctx, state);
    let idx_bw = state.pointer_width.as_u8();
    let idx_digits: u8 = if idx_bw == 4 { 9 } else { 18 };
    let (byte_width, sign, trunc, digits) = match &place.effective_ty {
        HirType::BinaryInt {
            byte_width,
            sign,
            trunc,
            digits,
            ..
        } => (*byte_width, *sign, *trunc, digits.get()),
        _ => (
            idx_bw,
            Signedness::Signed,
            TruncationPolicy::FullBinaryRange,
            idx_digits,
        ),
    };
    let mut v = if sign == Signedness::Unsigned {
        let z64 = emit_i64(0, block, prog_ctx, state, loc);
        let is_neg = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Slt, val_i64, z64, loc),
            prog_ctx.fallback_val,
        );
        let neg_v = append_val(block, arith::subi(z64, val_i64, loc), prog_ctx.fallback_val);
        append_val(
            block,
            arith::select(is_neg, neg_v, val_i64, loc),
            prog_ctx.fallback_val,
        )
    } else {
        val_i64
    };
    if trunc == TruncationPolicy::TruncateToPic {
        let mod_v = emit_i64(pow10_i64(digits), block, prog_ctx, state, loc);
        v = append_val(block, arith::remsi(v, mod_v, loc), prog_ctx.fallback_val);
    }
    let narrow_ty: Type<'ctx> = IntegerType::new(raw, u32::from(byte_width) * 8).into();
    let stored = if byte_width < 8 {
        append_val(
            block,
            arith::trunci(v, narrow_ty, loc),
            prog_ctx.fallback_val,
        )
    } else {
        v
    };
    let align_opts = llvm::LoadStoreOptions::new().align(Some(IntegerAttribute::new(i64_ty, 1)));
    let _ignored = block.append_operation(llvm::store(raw, stored, pv.ptr, loc, align_opts));
    finish_ok((), state)
}

/// Adds non-negative `delta_i64` onto fast native counter `place` inline without FFI calls.
///
/// # Arguments
///
/// * `delta_i64` - `i64` match count increment.
/// * `place` - Counter [`HirPlace`] verified via [`can_emit_fast_counter_add`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_place_view` or a downstream fallible operation fails.
pub(super) fn emit_fast_counter_add<'ctx, 'b, 'e: 'b>(
    delta_i64: Value<'ctx, 'b>,
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let pv = lower_place_view_ok(place, block, prog_ctx, state);
    let idx_bw = state.pointer_width.as_u8();
    let idx_digits: u8 = if idx_bw == 4 { 9 } else { 18 };
    let (byte_width, sign, trunc, digits) = match &place.effective_ty {
        HirType::BinaryInt {
            byte_width,
            sign,
            trunc,
            digits,
            ..
        } => (*byte_width, *sign, *trunc, digits.get()),
        _ => (
            idx_bw,
            Signedness::Signed,
            TruncationPolicy::FullBinaryRange,
            idx_digits,
        ),
    };
    let narrow_ty: Type<'ctx> = IntegerType::new(raw, u32::from(byte_width) * 8).into();
    let align_opts = llvm::LoadStoreOptions::new().align(Some(IntegerAttribute::new(i64_ty, 1)));
    let loaded = append_val(
        block,
        llvm::load(raw, pv.ptr, narrow_ty, loc, align_opts),
        prog_ctx.fallback_val,
    );
    let cur_i64 = if byte_width < 8 {
        let ext_op = match sign {
            Signedness::Signed => arith::extsi(loaded, i64_ty, loc),
            Signedness::Unsigned => arith::extui(loaded, i64_ty, loc),
        };
        append_val(block, ext_op, prog_ctx.fallback_val)
    } else {
        loaded
    };
    let mut sum_i64 = append_val(
        block,
        arith::addi(cur_i64, delta_i64, loc),
        prog_ctx.fallback_val,
    );
    if trunc == TruncationPolicy::TruncateToPic {
        let mod_v = emit_i64(pow10_i64(digits), block, prog_ctx, state, loc);
        sum_i64 = append_val(
            block,
            arith::remsi(sum_i64, mod_v, loc),
            prog_ctx.fallback_val,
        );
    }
    let stored = if byte_width < 8 {
        append_val(
            block,
            arith::trunci(sum_i64, narrow_ty, loc),
            prog_ctx.fallback_val,
        )
    } else {
        sum_i64
    };
    let _ignored = block.append_operation(llvm::store(raw, stored, pv.ptr, loc, align_opts));
    finish_ok((), state)
}

/// Emits `(target_ptr, zero_i64, zero_idx, ub_idx, one_idx)` bounds for an inline 1-byte `INSPECT` `scf.for` loop.
///
/// # Arguments
///
/// * `target` - Inspected target `HirPlace`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_fast_inspect_loop_bounds<'ctx, 'b, 'e: 'b>(
    target: &HirPlace,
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
    let idx_ty = Type::index(state.ctx.raw());
    let t_pv = lower_place_view_ok(target, block, prog_ctx, state);
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let one64 = emit_i64(1, block, prog_ctx, state, loc);
    let zero_idx = append_val(
        block,
        arith::index_cast(z64, idx_ty, loc),
        prog_ctx.fallback_val,
    );
    let one_idx = append_val(
        block,
        arith::index_cast(one64, idx_ty, loc),
        prog_ctx.fallback_val,
    );
    let ub_idx = append_val(
        block,
        arith::index_cast(t_pv.len_i64, idx_ty, loc),
        prog_ctx.fallback_val,
    );
    (t_pv.ptr, z64, zero_idx, ub_idx, one_idx)
}

/// Emits a vectorizable `scf.for` accumulator loop for a single 1-byte `INSPECT ... TALLYING ... FOR ALL` clause.
///
/// # Arguments
///
/// * `target` - Inspected target `HirPlace`.
/// * `c_pl` - Counter `HirPlace`.
/// * `tc` - Single `HirInspectTallyClause`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn try_emit_fast_single_byte_tally<'ctx, 'b, 'e: 'b>(
    target: &HirPlace,
    c_pl: &HirPlace,
    tc: &HirInspectTallyClause,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> bool {
    if tc.qualifier != HirInspectQualifier::All
        || tc.window.after.is_some()
        || tc.window.before.is_some()
        || !can_emit_fast_counter_add(c_pl)
    {
        return false;
    }
    let Some(pat_b) = tc
        .pattern
        .as_ref()
        .and_then(|e| try_const_single_byte_expr(e, prog_ctx.prog))
    else {
        return false;
    };
    let raw = state.ctx.raw();
    let idx_ty = Type::index(raw);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let (t_ptr, z64, zero_idx, ub_idx, one_idx) =
        emit_fast_inspect_loop_bounds(target, block, prog_ctx, state, loc);
    let pat_i8 = append_val(
        block,
        arith::constant(
            raw,
            IntegerAttribute::new(i8_ty, i64::from(pat_b)).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );

    let body_reg = Region::new();
    let body_blk = body_reg.append_block(Block::new(&[(idx_ty, loc), (i64_ty, loc)]));
    let iv = body_blk
        .argument(0)
        .map_or(prog_ctx.fallback_val, Into::into);
    let acc = body_blk.argument(1).map_or(z64, Into::into);
    let iv_i64 = append_val(&body_blk, arith::index_cast(iv, i64_ty, loc), z64);
    let elem_ptr = append_val(
        &body_blk,
        llvm::get_element_ptr_dynamic(raw, t_ptr, &[iv_i64], i8_ty, ptr_ty, loc),
        t_ptr,
    );
    let ch = append_val(
        &body_blk,
        llvm::load(raw, elem_ptr, i8_ty, loc, llvm::LoadStoreOptions::new()),
        pat_i8,
    );
    let hit = append_val(
        &body_blk,
        arith::cmpi(raw, CmpiPredicate::Eq, ch, pat_i8, loc),
        prog_ctx.fallback_val,
    );
    let hit_i64 = append_val(&body_blk, arith::extui(hit, i64_ty, loc), z64);
    let next_acc = append_val(&body_blk, arith::addi(acc, hit_i64, loc), z64);
    let _ignored = body_blk.append_operation(scf::r#yield(&[next_acc], loc));

    let total_hits = OperationBuilder::new("scf.for", loc)
        .add_operands(&[zero_idx, ub_idx, one_idx, z64])
        .add_results(&[i64_ty])
        .add_regions([body_reg])
        .build()
        .map_or(z64, |for_op| append_val(block, for_op, z64));
    keep_unit(
        emit_fast_counter_add(total_hits, c_pl, block, prog_ctx, state, loc),
        state,
    );
    true
}

/// Emits a vectorizable `scf.for` loop for a single 1-byte `INSPECT ... REPLACING ALL` clause.
///
/// # Arguments
///
/// * `target` - Inspected target `HirPlace`.
/// * `rc` - Single `HirInspectReplaceClause`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn try_emit_fast_single_byte_replace<'ctx, 'b, 'e: 'b>(
    target: &HirPlace,
    rc: &HirInspectReplaceClause,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> bool {
    if rc.qualifier != HirInspectQualifier::All
        || rc.window.after.is_some()
        || rc.window.before.is_some()
    {
        return false;
    }
    let (Some(from_b), Some(to_b)) = (
        rc.pattern
            .as_ref()
            .and_then(|e| try_const_single_byte_expr(e, prog_ctx.prog)),
        try_const_single_byte_expr(&rc.by, prog_ctx.prog),
    ) else {
        return false;
    };
    let raw = state.ctx.raw();
    let idx_ty = Type::index(raw);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let (t_ptr, z64, zero_idx, ub_idx, one_idx) =
        emit_fast_inspect_loop_bounds(target, block, prog_ctx, state, loc);
    let from_i8 = append_val(
        block,
        arith::constant(
            raw,
            IntegerAttribute::new(i8_ty, i64::from(from_b)).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let to_i8 = append_val(
        block,
        arith::constant(
            raw,
            IntegerAttribute::new(i8_ty, i64::from(to_b)).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );

    let body_reg = Region::new();
    let body_blk = body_reg.append_block(Block::new(&[(idx_ty, loc)]));
    let iv = body_blk
        .argument(0)
        .map_or(prog_ctx.fallback_val, Into::into);
    let iv_i64 = append_val(&body_blk, arith::index_cast(iv, i64_ty, loc), z64);
    let elem_ptr = append_val(
        &body_blk,
        llvm::get_element_ptr_dynamic(raw, t_ptr, &[iv_i64], i8_ty, ptr_ty, loc),
        t_ptr,
    );
    let ch = append_val(
        &body_blk,
        llvm::load(raw, elem_ptr, i8_ty, loc, llvm::LoadStoreOptions::new()),
        from_i8,
    );
    let hit = append_val(
        &body_blk,
        arith::cmpi(raw, CmpiPredicate::Eq, ch, from_i8, loc),
        prog_ctx.fallback_val,
    );
    let out_b = append_val(&body_blk, arith::select(hit, to_i8, ch, loc), ch);
    let _ignored = body_blk.append_operation(llvm::store(
        raw,
        out_b,
        elem_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let _ignored = body_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#for(zero_idx, ub_idx, one_idx, body_reg, loc));
    true
}

/// Lowers eligible forward single-clause 1-byte `INSPECT ... TALLYING` or `INSPECT ... REPLACING`
/// statements into SIMD-vectorizable inline `scf.for` loops (`0` runtime calls).
///
/// # Arguments
///
/// * `spec` - Resolved [`HirInspectSpec`].
/// * `is_backward` - `true` when `BACKWARD` was specified.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if target/counter place lowering fails.
pub(super) fn try_lower_fast_single_byte_inspect<'ctx, 'b, 'e: 'b>(
    spec: &HirInspectSpec,
    is_backward: bool,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<bool> {
    if prog_ctx.has_ec_tracking
        || is_backward
        || !is_raw_sbcs_source_type(&spec.target.effective_ty)
    {
        return Ok(false);
    }
    let HirInspectAction::TallyAndReplace {
        counters,
        tallies,
        replaces,
    } = &spec.action
    else {
        return Ok(false);
    };

    if let ([c_pl], [tc], []) = (counters.as_slice(), tallies.as_slice(), replaces.as_slice()) {
        return Ok(try_emit_fast_single_byte_tally(
            &spec.target,
            c_pl,
            tc,
            block,
            prog_ctx,
            state,
            loc,
        ));
    }

    if let ([], [], [rc]) = (counters.as_slice(), tallies.as_slice(), replaces.as_slice()) {
        return Ok(try_emit_fast_single_byte_replace(
            &spec.target,
            rc,
            block,
            prog_ctx,
            state,
            loc,
        ));
    }

    finish_ok(false, state)
}

/// Validates whether `spec` qualifies for single-call `coblang_rt_unstring_byte_fast` lowering,
/// returning `(mode, delimiter_byte)` when eligible.
///
/// # Arguments
///
/// * `spec` - Resolved [`HirUnstringSpec`].
/// * `prog_ctx` - Program lowering context.
pub(super) fn match_fast_unstring_byte_spec(
    spec: &HirUnstringSpec,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
) -> Option<(HirUnstringMode, u8)> {
    if prog_ctx.has_ec_tracking
        || spec.pointer.is_some()
        || spec.tallying.is_some()
        || !is_raw_sbcs_source_type(&spec.source.effective_ty)
    {
        return None;
    }
    let [(mode, pat_expr)] = spec.delimiters.as_slice() else {
        return None;
    };
    let delim_b = try_const_single_byte_expr(pat_expr, prog_ctx.prog)?;
    let src_root = resolve_place_root_id(&spec.source, prog_ctx);
    for tgt in &spec.targets {
        let non_alias = resolve_place_root_id(&tgt.into, prog_ctx)
            .zip(src_root)
            .is_some_and(|(tr, sr)| tr != sr);
        if tgt.delimiter_in.is_some()
            || tgt.count_in.is_some()
            || !non_alias
            || !is_plain_left_alpha_or_static_group(&tgt.into.effective_ty)
        {
            return None;
        }
    }
    Some((*mode, delim_b))
}

/// Lowers eligible 1-byte-delimited `UNSTRING` statements into stack-allocated `[K x ptr]` / `[K x i64]`
/// arrays and a single call to `coblang_rt_unstring_byte_fast`.
///
/// # Arguments
///
/// * `spec` - Resolved [`HirUnstringSpec`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if source/target place or overflow handler lowering fails.
pub(super) fn try_lower_fast_unstring_byte<'ctx, 'b, 'e: 'b>(
    spec: &HirUnstringSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<bool> {
    let Some((mode, delim_b)) = match_fast_unstring_byte_spec(spec, prog_ctx) else {
        return Ok(false);
    };

    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let k_i64 = i64::try_from(spec.targets.len()).unwrap_or(1);
    let ptrs_arr = crate::lower_m11::emit_entry_seed_alloca(k_i64, ptr_ty, prog_ctx, state, loc);
    let lens_arr = crate::lower_m11::emit_entry_seed_alloca(k_i64, i64_ty, prog_ctx, state, loc);
    let src_pv = lower_place_view_ok(&spec.source, block, prog_ctx, state);

    for (idx, tgt) in spec.targets.iter().enumerate() {
        let tv = lower_place_view_ok(&tgt.into, block, prog_ctx, state);
        let (slot_ptr_p, slot_len_p) = if idx == 0 {
            (ptrs_arr, lens_arr)
        } else {
            let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
            let pp = append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, ptrs_arr, &[idx_v], ptr_ty, ptr_ty, loc),
                ptrs_arr,
            );
            let lp = append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, lens_arr, &[idx_v], i64_ty, ptr_ty, loc),
                lens_arr,
            );
            (pp, lp)
        };
        let _ignored = block.append_operation(llvm::store(
            raw,
            tv.ptr,
            slot_ptr_p,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let _ignored = block.append_operation(llvm::store(
            raw,
            tv.len_i64,
            slot_len_p,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }

    let pad_byte = if prog_ctx.prog.formatting.internal_charset == HirInternalCharset::Ebcdic {
        0x40_u32
    } else {
        0x20_u32
    };
    let is_all = match mode {
        HirUnstringMode::Single => 0_u32,
        HirUnstringMode::AllRepeated => 1_u32,
    };
    let packed_flags = (u32::from(delim_b) | (pad_byte << 8) | (is_all << 16)).cast_signed();
    let flags_v = emit_i32(packed_flags, block, prog_ctx, state, loc);
    let k_v = emit_i64(k_i64, block, prog_ctx, state, loc);
    let st = emit_rt_call(
        RtDispatchTarget::UnstrByteFast,
        &[src_pv.ptr, src_pv.len_i64, flags_v, ptrs_arr, lens_arr, k_v],
        block,
        prog_ctx,
        state,
        loc,
    );

    if !spec.on_overflow.is_empty() || !spec.not_on_overflow.is_empty() {
        let zero_32 = emit_i32(0, block, prog_ctx, state, loc);
        let cond = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Ne, st, zero_32, loc),
            prog_ctx.fallback_val,
        );
        keep_unit(
            emit_m10_cond_branches(
                cond,
                &spec.on_overflow,
                &spec.not_on_overflow,
                loc,
                block,
                prog_ctx,
                state,
            ),
            state,
        );
    }
    finish_ok(true, state)
}
