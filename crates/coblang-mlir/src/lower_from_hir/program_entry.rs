//! Cohesive `program_entry` submodule for `lower_from_hir`.

use super::decimal_and_divrem::eval_fast_int;
use super::driver_ext::{is_numeric_cmp_pair, lower_alpha_compare_cond, try_lower_fast_alpha_cmp};
use super::fast_edit_display::{
    emit_decimal_expr_osvs, expr_contains_div, osvs_max_leaf_scale, prog_has_arith_osvs,
    prog_has_marker_item,
};
use super::{
    LoweredPlaceView, ModuleLowerState, ProgramLowerCtx, ShortCircuitKind, append_val,
    emit_const_slice, emit_decimal_expr, emit_i32, emit_i64, emit_rt_call, emit_spec_slice,
    emit_storage_ptr, eval_expr_as_i64, finish_ok, keep_ok, keep_unit,
    lower_intrinsic_as_move_source, lower_move_source_args, lower_move_source_args_ok,
    lower_place_view_ok, unimpl,
};
use crate::fast_decimal::{
    FastDecimalBlockCache, emit_fast_decimal_cmp, try_classify_fast_decimal_cmp,
};
use crate::ops::{RtDispatchTarget, llvm_ptr_type};
use crate::opt_fastpath::{
    FastIntExpr, FastIntWidth, select_fast_cmp_width, try_classify_fast_int_cmp_for_target,
};
use crate::storage_init::{format_hir_decimal_ascii, make_runtime_field_spec};
use coblang_common::{DigitCount, FeatureTag, Result, ScaleFactor, SourceSpan};
use coblang_diag::SymbolInterner;
use coblang_hir::{
    BinaryEndianness, DynamicOdoPresence, HirBinOp, HirCondition, HirConstValue, HirExpr,
    HirFigurative, HirM12FunctionCall, HirPlace, HirProgram, HirRelOp, HirTruthValue, HirType,
    Signedness, TruncationPolicy,
};
use coblang_rt_core::field_ops::{ClassTestKind, RelCmpOp, RuntimeMoveSourceKind};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::{IntegerAttribute, TypeAttribute};
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

/// Emits IBM `-std=ibm` (`pretty-display: no`) numeric `DISPLAY` formatting for `COMP-3` (`+000068094`)
/// and embedded-trailing signed `ZonedDecimal` (`00180+`), returning `true` when handled (`run_misc/0173, 0174`).
///
/// # Arguments
///
/// * `pl` - Displayed [`HirPlace`].
/// * `pv` - Lowered [`LoweredPlaceView`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if descriptor interning or runtime display push dispatch fails.
pub(super) fn try_emit_ibm_display_place<'ctx, 'b, 'e: 'b>(
    pl: &HirPlace,
    pv: &LoweredPlaceView<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<bool> {
    match &pl.effective_ty {
        HirType::PackedDecimal { .. } => {
            let mut hw_spec = pv.spec.clone();
            hw_spec.desc.display_style = coblang_hir::HirDisplayStyle::GnuHardwareWidth;
            let (sp_ptr, sp_len) = emit_spec_slice(&hw_spec, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::DispPushField,
                &[pv.ptr, pv.len_i64, sp_ptr, sp_len],
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok(true)
        }
        HirType::ZonedDecimal {
            digits,
            scale,
            sign: coblang_hir::NumericSignSpec::EmbeddedTrailing,
            blank_zero,
        } => {
            let out_bytes = i64::from(digits.get()) + 1;
            let out_len = emit_i64(out_bytes, block, prog_ctx, state, loc);
            let i8_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 8).into();
            let ptr_ty = llvm_ptr_type(state.ctx);
            let tmp_ptr = append_val(
                prog_ctx.entry_block,
                llvm::alloca(
                    state.ctx.raw(),
                    out_len,
                    ptr_ty,
                    loc,
                    llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
                ),
                prog_ctx.fallback_val,
            );
            let (ss_ptr, ss_len) = emit_spec_slice(&pv.spec, block, prog_ctx, state, loc);
            let dst_spec = make_runtime_field_spec(
                HirType::ZonedDecimal {
                    digits: *digits,
                    scale: *scale,
                    sign: coblang_hir::NumericSignSpec::SeparateTrailing,
                    blank_zero: *blank_zero,
                },
                prog_ctx.prog.formatting,
            );
            let (ds_ptr, ds_len) = emit_spec_slice(&dst_spec, block, prog_ctx, state, loc);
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
                    kind_v, pv.ptr, pv.len_i64, ss_ptr, ss_len, tmp_ptr, out_len, ds_ptr, ds_len,
                ],
                block,
                prog_ctx,
                state,
                loc,
            );
            let _ignored = emit_rt_call(
                RtDispatchTarget::DispPushRaw,
                &[tmp_ptr, out_len],
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok(true)
        }
        _ => finish_ok(false, state),
    }
}

/// Appends one `DISPLAY` operand (`Place`, `Const`, `Concat`, `FUNCTION TRIM`, `FUNCTION HEX-OF`, or expression).
///
/// # Arguments
///
/// * `op_expr` - Operand expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if operand lowering fails.
pub(crate) fn emit_display_operand<'ctx, 'b, 'e: 'b>(
    op_expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    match op_expr {
        HirExpr::Binary {
            op: HirBinOp::Concat,
            lhs,
            rhs,
            ..
        } => {
            keep_unit(
                emit_display_operand(lhs, block, prog_ctx, state, loc),
                state,
            );
            emit_display_operand(rhs, block, prog_ctx, state, loc)
        }
        HirExpr::Place(pl) => {
            let pv = lower_place_view_ok(pl, block, prog_ctx, state);
            if prog_ctx.prog.formatting.sign_convention
                == coblang_hir::HirSignConvention::IbmMainframe
                && prog_ctx.prog.formatting.display_style
                    != coblang_hir::HirDisplayStyle::GnuPrettyWidth
                && keep_ok(
                    try_emit_ibm_display_place(pl, &pv, block, prog_ctx, state, loc),
                    false,
                    state,
                )
            {
                return Ok(());
            }
            if crate::lower_m17::requires_formatted_display_push(
                &pl.effective_ty,
                prog_ctx.prog.formatting,
            ) {
                let (sp_ptr, sp_len) = emit_spec_slice(&pv.spec, block, prog_ctx, state, loc);
                let _ignored = emit_rt_call(
                    RtDispatchTarget::DispPushField,
                    &[pv.ptr, pv.len_i64, sp_ptr, sp_len],
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
            } else {
                let _ignored = emit_rt_call(
                    RtDispatchTarget::DispPushRaw,
                    &[pv.ptr, pv.len_i64],
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
            }
            Ok(())
        }
        HirExpr::Const { value, .. } => {
            let literal_bytes = if let HirConstValue::Figurative(fig) = value
                && matches!(fig, HirFigurative::LowValue | HirFigurative::HighValue)
            {
                vec![
                    crate::lower_m17::figurative_single_byte_for_program_m17(
                        fig,
                        prog_ctx.prog,
                        false,
                    )
                    .unwrap_or(0),
                ]
            } else {
                crate::lower_m17::const_to_display_bytes_m17(
                    value,
                    prog_ctx.prog.formatting,
                    state.interner,
                )
            };
            let (p, l) = emit_const_slice(&literal_bytes, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::DispPushRaw,
                &<[_; 2]>::from((p, l)),
                block,
                prog_ctx,
                state,
                loc,
            );
            finish_ok((), state)
        }
        HirExpr::AddressOf(pl) => emit_display_address_of(pl, block, prog_ctx, state, loc),
        HirExpr::CallFunction { name, args, span } => {
            emit_display_call_fn(*name, args, *span, block, prog_ctx, state, loc)
        }
        HirExpr::M12Call(c) => emit_display_m12_call(c, block, prog_ctx, state, loc),
        HirExpr::M20(m) => {
            crate::lower_m20::emit_m20_display_operand(m, block, prog_ctx, state, loc)
        }
        other => emit_display_scalar_expr(other, block, prog_ctx, state, loc),
    }
}

/// Evaluates an `M12` intrinsic/UDF call for `DISPLAY` and pushes its formatted result.
///
/// # Arguments
///
/// * `c` - Lowered [`coblang_hir::HirM12FunctionCall`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if `M12` call evaluation or display staging fails.
pub(super) fn emit_display_m12_call<'ctx, 'b, 'e: 'b>(
    c: &HirM12FunctionCall,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if c.refmod.is_none()
        && keep_ok(
            crate::lower_m20::try_emit_m12_display_hex_or_trim(c, block, prog_ctx, state, loc),
            false,
            state,
        )
    {
        return Ok(());
    }
    let (ptr, len_i64, opt_spec) = keep_ok(
        crate::lower_m12::pre_eval_m12_for_display(c, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val, None),
        state,
    );
    if let Some((sp_ptr, sp_len)) = opt_spec {
        let _ignored = emit_rt_call(
            RtDispatchTarget::DispPushField,
            &[ptr, len_i64, sp_ptr, sp_len],
            block,
            prog_ctx,
            state,
            loc,
        );
    } else {
        let _ignored = emit_rt_call(
            RtDispatchTarget::DispPushRaw,
            &[ptr, len_i64],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Evaluates an arithmetic/scalar `DISPLAY` operand via `idx_scratch_sym` and pushes it to display staging.
///
/// # Arguments
///
/// * `other` - Scalar HIR expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if scalar `i64` evaluation or `DispPushField` dispatch fails.
pub(super) fn emit_display_scalar_expr<'ctx, 'b, 'e: 'b>(
    other: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let v64 = eval_expr_as_i64(other, block, prog_ctx, state)?;
    let scratch_ptr =
        emit_storage_ptr(&prog_ctx.idx_scratch_sym, 0, 8, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        v64,
        scratch_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let ty = if let HirExpr::LengthOf(pl) = other {
        if matches!(
            prog_ctx.prog.formatting.sign_convention,
            coblang_hir::HirSignConvention::IbmMainframe
                | coblang_hir::HirSignConvention::EbcdicNative
        ) {
            HirType::BinaryInt {
                byte_width: 8,
                digits: DigitCount::try_new(10).unwrap_or(DigitCount::ONE),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                endian: BinaryEndianness::Native,
                trunc: TruncationPolicy::TruncateToPic,
            }
        } else if matches!(
            pl.effective_ty,
            HirType::Group {
                odo_presence: DynamicOdoPresence::HasDynamicOdo,
                ..
            }
        ) || prog_ctx.prog.pic_l_depending.contains_key(&pl.item)
            || prog_ctx.prog.using_params.iter().any(|p| {
                p.item == pl.item && p.length_mode == coblang_hir::HirParamLengthMode::AnyLength
            })
        {
            HirType::BinaryInt {
                byte_width: 8,
                digits: DigitCount::try_new(9).unwrap_or(DigitCount::ONE),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                endian: BinaryEndianness::Native,
                trunc: TruncationPolicy::TruncateToPic,
            }
        } else {
            HirType::Index
        }
    } else {
        HirType::BinaryInt {
            byte_width: 8,
            digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::TruncateToPic,
        }
    };
    let mut spec = make_runtime_field_spec(ty, prog_ctx.prog.formatting);
    if spec.desc.display_style == coblang_hir::HirDisplayStyle::GnuHardwareWidth {
        spec.desc.display_style = coblang_hir::HirDisplayStyle::IsoPicWidth;
    }
    let (sp_p, sp_l) = emit_spec_slice(&spec, block, prog_ctx, state, loc);
    let eight = emit_i64(8, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DispPushField,
        &[scratch_ptr, eight, sp_p, sp_l],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Emits `DISPLAY ADDRESS OF place` formatted as an 8-byte `USAGE POINTER`.
///
/// # Arguments
///
/// * `pl` - Target [`HirPlace`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if address resolution or `DispPushField` dispatch fails.
pub(super) fn emit_display_address_of<'ctx, 'b, 'e: 'b>(
    pl: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let p = crate::lower_m11::eval_address_of_place(pl, block, prog_ctx, state)?;
    let scratch_ptr =
        emit_storage_ptr(&prog_ctx.idx_scratch_sym, 0, 8, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        p,
        scratch_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let spec = make_runtime_field_spec(HirType::Pointer, prog_ctx.prog.formatting);
    let (sp_p, sp_l) = emit_spec_slice(&spec, block, prog_ctx, state, loc);
    let ptr_bytes = emit_i64(
        i64::from(state.pointer_width.as_u32()),
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::DispPushField,
        &[scratch_ptr, ptr_bytes, sp_p, sp_l],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Emits `DISPLAY` staging ops for `FUNCTION HEX-OF` or `FUNCTION TRIM`.
///
/// # Arguments
///
/// * `name` - Interned function identifier.
/// * `args` - Call arguments.
/// * `span` - Call source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if intrinsic argument lowering or display staging fails.
pub(super) fn emit_display_call_fn<'ctx, 'b, 'e: 'b>(
    name: coblang_common::SymbolId,
    args: &[HirExpr],
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let fname = state.interner.resolve_canonical(name).unwrap_or("");
    if fname == "HEX-OF"
        && let Some(first) = args.first()
    {
        let (_, p, l, _, _) = lower_move_source_args_ok(first, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::DispPushHex,
            &[p, l],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok(());
    }
    let (_, p, l, _, _) =
        lower_intrinsic_as_move_source(name, args, span, block, prog_ctx, state, loc)?;
    let _ignored = emit_rt_call(
        RtDispatchTarget::DispPushRaw,
        &[p, l],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Formats a compile-time [`HirConstValue`] into raw `DISPLAY` bytes.
///
/// # Arguments
///
/// * `value` - Constant HIR literal value.
/// * `interner` - Symbol interner.
pub(crate) fn const_to_display_bytes(value: &HirConstValue, interner: &SymbolInterner) -> Vec<u8> {
    match value {
        HirConstValue::Bytes(b) | HirConstValue::NationalBytes(b) | HirConstValue::Utf8Bytes(b) => {
            b.clone()
        }
        HirConstValue::Figurative(fig) => match fig {
            HirFigurative::Zero => vec![b'0'],
            HirFigurative::Space => vec![b' '],
            HirFigurative::HighValue => vec![0xFF],
            HirFigurative::LowValue | HirFigurative::Null => vec![0x00],
            HirFigurative::Quote => vec![b'"'],
            HirFigurative::All(p) => p.clone(),
        },
        HirConstValue::Decimal { text, scale, sign } => {
            let raw = interner.resolve_original(*text).unwrap_or("0");
            format_hir_decimal_ascii(raw, *scale, *sign).into_bytes()
        }
        HirConstValue::Float(sym) => interner
            .resolve_original(*sym)
            .unwrap_or("0")
            .as_bytes()
            .to_vec(),
    }
}

/// Lowers an [`HirCondition`] into a boolean `i1` SSA value.
///
/// # Arguments
///
/// * `cond` - Condition AST/HIR node.
/// * `span` - Enclosing statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if lowering `cond` or any nested operand fails.
pub(crate) fn lower_condition<'ctx, 'b, 'e: 'b>(
    cond: &HirCondition,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let loc = state.loc_or_unknown(span);
    let i1_ty = IntegerType::new(state.ctx.raw(), 1).into();
    match cond {
        HirCondition::BoolConst(tv) => {
            let b = i64::from(*tv == HirTruthValue::True);
            Ok(append_val(
                block,
                arith::constant(state.ctx.raw(), IntegerAttribute::new(i1_ty, b).into(), loc),
                prog_ctx.fallback_val,
            ))
        }
        HirCondition::Not(inner) => {
            let v = keep_ok(
                lower_condition(inner, span, block, prog_ctx, state),
                prog_ctx.fallback_val,
                state,
            );
            let one = append_val(
                block,
                arith::constant(state.ctx.raw(), IntegerAttribute::new(i1_ty, 1).into(), loc),
                prog_ctx.fallback_val,
            );
            Ok(append_val(
                block,
                arith::xori(v, one, loc),
                prog_ctx.fallback_val,
            ))
        }
        HirCondition::And(a, b) => {
            lower_short_circuit_logic(ShortCircuitKind::And, a, b, span, block, prog_ctx, state)
        }
        HirCondition::Xor(a, b) => {
            let va = keep_ok(
                lower_condition(a, span, block, prog_ctx, state),
                prog_ctx.fallback_val,
                state,
            );
            let vb = keep_ok(
                lower_condition(b, span, block, prog_ctx, state),
                prog_ctx.fallback_val,
                state,
            );
            Ok(append_val(
                block,
                arith::xori(va, vb, loc),
                prog_ctx.fallback_val,
            ))
        }
        HirCondition::Or(a, b) => {
            lower_short_circuit_logic(ShortCircuitKind::Or, a, b, span, block, prog_ctx, state)
        }
        HirCondition::ClassCheck { expr, class_name } => {
            lower_class_check(expr, *class_name, span, block, prog_ctx, state, loc)
        }
        HirCondition::Compare { op, lhs, rhs } => {
            lower_compare_cond(*op, lhs, rhs, block, prog_ctx, state, loc)
        }
        HirCondition::Switch {
            switch_index,
            expected,
        } => {
            let idx_v = emit_i32(i32::from(*switch_index), block, prog_ctx, state, loc);
            let cur_v = emit_rt_call(
                RtDispatchTarget::GetSwitch,
                &[idx_v],
                block,
                prog_ctx,
                state,
                loc,
            );
            let want = emit_i32(
                match expected {
                    HirTruthValue::True => 1,
                    HirTruthValue::False => 0,
                },
                block,
                prog_ctx,
                state,
                loc,
            );
            finish_ok(
                append_val(
                    block,
                    arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, cur_v, want, loc),
                    prog_ctx.fallback_val,
                ),
                state,
            )
        }
        HirCondition::Omitted { item } => {
            crate::lower_m11::lower_m11_omitted_condition(*item, span, block, prog_ctx, state)
        }
    }
}

/// Allocates a 1-byte `i8` stack slot in `prog_ctx.entry_block` for short-circuit boolean merging.
///
/// # Arguments
///
/// * `raw` - Raw MLIR [`melior::Context`].
/// * `i8_ty` - MLIR `i8` integer type.
/// * `i64_ty` - MLIR `i64` integer type.
/// * `ptr_ty` - Opaque `!llvm.ptr` type.
/// * `loc` - Source location.
/// * `prog_ctx` - Program lowering context.
pub(super) fn alloc_entry_u8_slot<'ctx, 'e>(
    raw: &'ctx melior::Context,
    i8_ty: Type<'ctx>,
    i64_ty: Type<'ctx>,
    ptr_ty: Type<'ctx>,
    loc: Location<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
) -> Value<'ctx, 'e> {
    let one_op = arith::constant(raw, IntegerAttribute::new(i64_ty, 1).into(), loc);
    let c_ref = prog_ctx
        .entry_block
        .insert_operation_after(prog_ctx.seed_anchor, one_op);
    let one_val: Value<'ctx, 'e> = c_ref.result(0).map_or(prog_ctx.fallback_val, Into::into);
    let slot_op = llvm::alloca(
        raw,
        one_val,
        ptr_ty,
        loc,
        llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
    );
    prog_ctx
        .entry_block
        .insert_operation_after(c_ref, slot_op)
        .result(0)
        .map_or(prog_ctx.fallback_val, Into::into)
}

/// Lowers `AND` / `OR` with short-circuit control flow (`scf.if`) so guarded subscripts and
/// reference modifications on `rhs` are not evaluated when `lhs` determines the result.
///
/// # Arguments
///
/// * `kind` - [`ShortCircuitKind`] (`And` or `Or`).
/// * `lhs` - Left-hand [`HirCondition`].
/// * `rhs` - Right-hand [`HirCondition`].
/// * `span` - Enclosing condition span.
/// * `block` - Current insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if lowering `lhs` or `rhs` fails.
pub(super) fn lower_short_circuit_logic<'ctx, 'b, 'e: 'b>(
    kind: ShortCircuitKind,
    lhs: &HirCondition,
    rhs: &HirCondition,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let loc = state.loc_or_unknown(span);
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);

    let av = keep_ok(
        lower_condition(lhs, span, block, prog_ctx, state),
        prog_ctx.fallback_val,
        state,
    );
    let slot_ptr = alloc_entry_u8_slot(raw, i8_ty, i64_ty, ptr_ty, loc, prog_ctx);

    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));

    match kind {
        ShortCircuitKind::And => {
            let bv = keep_ok(
                lower_condition(rhs, span, &then_blk, prog_ctx, state),
                prog_ctx.fallback_val,
                state,
            );
            let b_u8 = append_val(
                &then_blk,
                arith::extui(bv, i8_ty, loc),
                prog_ctx.fallback_val,
            );
            let _ignored = then_blk.append_operation(llvm::store(
                raw,
                b_u8,
                slot_ptr,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
            let z_u8 = append_val(
                &else_blk,
                arith::constant(raw, IntegerAttribute::new(i8_ty, 0).into(), loc),
                prog_ctx.fallback_val,
            );
            let _ignored = else_blk.append_operation(llvm::store(
                raw,
                z_u8,
                slot_ptr,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
        ShortCircuitKind::Or => {
            let one_u8 = append_val(
                &then_blk,
                arith::constant(raw, IntegerAttribute::new(i8_ty, 1).into(), loc),
                prog_ctx.fallback_val,
            );
            let _ignored = then_blk.append_operation(llvm::store(
                raw,
                one_u8,
                slot_ptr,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
            let bv = keep_ok(
                lower_condition(rhs, span, &else_blk, prog_ctx, state),
                prog_ctx.fallback_val,
                state,
            );
            let b_u8 = append_val(
                &else_blk,
                arith::extui(bv, i8_ty, loc),
                prog_ctx.fallback_val,
            );
            let _ignored = else_blk.append_operation(llvm::store(
                raw,
                b_u8,
                slot_ptr,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
    }
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(av, &[], then_reg, else_reg, loc));

    let loaded_u8 = append_val(
        block,
        llvm::load(raw, slot_ptr, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let zero_u8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    finish_ok(
        append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Ne, loaded_u8, zero_u8, loc),
            prog_ctx.fallback_val,
        ),
        state,
    )
}

/// Lowers `IS NUMERIC` / `IS ALPHABETIC*` / custom `SPECIAL-NAMES. CLASS` into `i1`.
///
/// # Arguments
///
/// * `subject` - Tested subject expression.
/// * `class_name` - Interned class name symbol.
/// * `span` - Enclosing condition span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if subject lowering fails or `class_name` is unrecognized.
pub(super) fn lower_class_check<'ctx, 'b, 'e: 'b>(
    subject: &HirExpr,
    class_name: coblang_common::SymbolId,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let (subj_ptr, subj_len, subj_spec) = if let HirExpr::Place(pl) = subject {
        let pv = lower_place_view_ok(pl, block, prog_ctx, state);
        (pv.ptr, pv.len_i64, pv.spec)
    } else {
        let (_, ptr, len, _, _) = lower_move_source_args(subject, block, prog_ctx, state, loc)?;
        let ty = match subject {
            HirExpr::M12Call(c) => c.return_ty.clone(),
            _ => HirType::Alphanumeric {
                byte_len: 1,
                justified: coblang_hir::JustifiedSpec::Left,
            },
        };
        (
            ptr,
            len,
            make_runtime_field_spec(ty, prog_ctx.prog.formatting),
        )
    };
    let z0 = emit_i32(0, block, prog_ctx, state, loc);

    let cname = state.interner.resolve_canonical(class_name).unwrap_or("");
    let builtin_kind = match cname {
        "NUMERIC" => Some(ClassTestKind::Numeric),
        "ALPHABETIC" => Some(ClassTestKind::Alphabetic),
        "ALPHABETIC-LOWER" => Some(ClassTestKind::AlphabeticLower),
        "ALPHABETIC-UPPER" => Some(ClassTestKind::AlphabeticUpper),
        "ALPHABETIC-PRE85" => Some(ClassTestKind::AlphabeticPre85),
        _ => None,
    };
    if let Some(ckind) = builtin_kind {
        let (sp_ptr, sp_len) = emit_spec_slice(&subj_spec, block, prog_ctx, state, loc);
        let ck_v = emit_i32(ckind.to_abi_code(), block, prog_ctx, state, loc);
        let res = emit_rt_call(
            RtDispatchTarget::ClassCheck,
            &[subj_ptr, subj_len, sp_ptr, sp_len, ck_v],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok(append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, res, z0, loc),
            prog_ctx.fallback_val,
        ));
    }

    if let Some(custom_cls) = prog_ctx
        .prog
        .custom_classes
        .iter()
        .find(|c| c.name == class_name)
    {
        let (bm_ptr, _) = emit_const_slice(&custom_cls.bitmap, block, prog_ctx, state, loc);
        let res = emit_rt_call(
            RtDispatchTarget::ClassCustom,
            &[subj_ptr, subj_len, bm_ptr],
            block,
            prog_ctx,
            state,
            loc,
        );
        return finish_ok(
            append_val(
                block,
                arith::cmpi(
                    state.ctx.raw(),
                    CmpiPredicate::Eq,
                    res,
                    emit_i32(1, block, prog_ctx, state, loc),
                    loc,
                ),
                prog_ctx.fallback_val,
            ),
            state,
        );
    }

    Err(unimpl(
        FeatureTag::FeaturePerformEvalIf,
        format!("custom CLASS `{cname}`"),
        state.source_map,
        span,
    ))
}

/// Evaluates a classified inline integer relational comparison `(fl, fr)` into `i1`.
///
/// # Arguments
///
/// * `op` - Relational comparison operator.
/// * `pair` - Classified `(lhs, rhs)` `FastIntExpr` pair.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_fast_int_cmp_pair<'ctx, 'b, 'e: 'b>(
    op: HirRelOp,
    pair: (&FastIntExpr<'_>, &FastIntExpr<'_>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let (fl, fr) = pair;
    let cmp_width = select_fast_cmp_width(fl, fr);
    let cmp_bits = match cmp_width {
        FastIntWidth::I64 => 64,
        FastIntWidth::I128 => 128,
    };
    let cmp_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), cmp_bits).into();
    let (lv, _) = keep_ok(
        eval_fast_int(fl, cmp_width, cmp_ty, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let (rv, _) = keep_ok(
        eval_fast_int(fr, cmp_width, cmp_ty, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let pred = match op {
        HirRelOp::Eq => CmpiPredicate::Eq,
        HirRelOp::Ne => CmpiPredicate::Ne,
        HirRelOp::Lt => CmpiPredicate::Slt,
        HirRelOp::Le => CmpiPredicate::Sle,
        HirRelOp::Gt => CmpiPredicate::Sgt,
        HirRelOp::Ge => CmpiPredicate::Sge,
    };
    append_val(
        block,
        arith::cmpi(state.ctx.raw(), pred, lv, rv, loc),
        prog_ctx.fallback_val,
    )
}

/// Lowers a numeric relational comparison `lhs <op> rhs` via fast-integer, fast-decimal, OS/VS, or RPN decimal paths.
///
/// # Arguments
///
/// * `op` - Relational comparison operator.
/// * `operands` - `(lhs, rhs)` numeric expressions.
/// * `rel_v` - Pre-emitted `RelCmpOp` ABI code (`i32`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if fast-decimal or runtime decimal comparison lowering fails.
pub(super) fn lower_numeric_compare_cond<'ctx, 'b, 'e: 'b>(
    op: HirRelOp,
    operands: (&HirExpr, &HirExpr),
    rel_v: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let (lhs, rhs) = operands;
    let is_iso_arith = prog_ctx.prog.arithmetic_mode != coblang_hir::HirArithmeticMode::Native;
    let is_osvs_div = prog_has_arith_osvs(prog_ctx.prog, state.interner)
        && (expr_contains_div(lhs) || expr_contains_div(rhs));
    let no_fast_cmp =
        prog_has_marker_item(prog_ctx.prog, state.interner, "__COBLANG_NO_FAST_COMPARE");
    if !no_fast_cmp
        && !is_osvs_div
        && !is_iso_arith
        && let Some((fl, fr)) =
            try_classify_fast_int_cmp_for_target(lhs, rhs, state.interner, state.pointer_width)
    {
        return Ok(emit_fast_int_cmp_pair(
            op,
            (&fl, &fr),
            block,
            prog_ctx,
            state,
            loc,
        ));
    }
    let check_gnu_num =
        prog_has_marker_item(prog_ctx.prog, state.interner, "__COBLANG_GNU_DEBUG_NUMERIC");
    if !no_fast_cmp
        && !is_osvs_div
        && !is_iso_arith
        && !prog_ctx.has_ec_tracking
        && !check_gnu_num
        && let Some(dec_cmp) =
            try_classify_fast_decimal_cmp(lhs, rhs, prog_ctx.prog, state.interner)
    {
        return emit_fast_decimal_cmp(
            op,
            &dec_cmp,
            &FastDecimalBlockCache::new(),
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
    if is_osvs_div {
        let l_dmax = osvs_max_leaf_scale(lhs).clamp(0, 20);
        let _ignored = keep_ok(
            emit_decimal_expr_osvs(lhs, l_dmax, block, prog_ctx, state),
            0,
            state,
        );
        let r_dmax = osvs_max_leaf_scale(rhs).clamp(0, 20);
        let _ignored = keep_ok(
            emit_decimal_expr_osvs(rhs, r_dmax, block, prog_ctx, state),
            0,
            state,
        );
    } else {
        keep_unit(emit_decimal_expr(lhs, block, prog_ctx, state), state);
        keep_unit(emit_decimal_expr(rhs, block, prog_ctx, state), state);
    }
    let res = emit_rt_call(
        RtDispatchTarget::DecCmp,
        &[rel_v],
        block,
        prog_ctx,
        state,
        loc,
    );
    Ok(append_val(
        block,
        arith::cmpi(
            state.ctx.raw(),
            CmpiPredicate::Eq,
            res,
            emit_i32(1, block, prog_ctx, state, loc),
            loc,
        ),
        prog_ctx.fallback_val,
    ))
}

/// Lowers numeric or alphanumeric relational comparison `lhs <op> rhs` into `i1`.
///
/// # Arguments
///
/// * `op` - Relational comparison operator.
/// * `lhs` - Left-hand expression.
/// * `rhs` - Right-hand expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if operand evaluation or comparison dispatch fails.
pub(super) fn lower_compare_cond<'ctx, 'b, 'e: 'b>(
    op: HirRelOp,
    lhs: &HirExpr,
    rhs: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    if crate::lower_m11::is_pointer_compare_pair(lhs, rhs) {
        return crate::lower_m11::lower_pointer_compare_cond(
            op, lhs, rhs, block, prog_ctx, state, loc,
        );
    }
    if let Some(obj_cmp) = keep_ok(
        crate::lower_m20::try_lower_object_ref_compare(op, lhs, rhs, block, prog_ctx, state, loc),
        None,
        state,
    ) {
        return Ok(obj_cmp);
    }
    if let Some(bit_cmp) = keep_ok(
        crate::lower_bit::try_lower_iso_bit_compare(op, lhs, rhs, block, prog_ctx, state, loc),
        None,
        state,
    ) {
        return Ok(bit_cmp);
    }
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

    if is_numeric_cmp_pair(lhs, rhs) {
        return lower_numeric_compare_cond(op, (lhs, rhs), rel_v, block, prog_ctx, state, loc);
    }

    if let Some(fast_alpha) = keep_ok(
        try_lower_fast_alpha_cmp(op, lhs, rhs, block, prog_ctx, state, loc),
        None,
        state,
    ) {
        return finish_ok(fast_alpha, state);
    }
    lower_alpha_compare_cond(lhs, rhs, rel_v, block, prog_ctx, state, loc)
}

/// Compiles `dst` into `(FastNumericEditTemplate, dst_scale_i32)` when eligible for fast ASCII numeric-edited `MOVE`.
///
/// # Arguments
///
/// * `dst` - Candidate destination `HirPlace`.
/// * `prog` - Enclosing `HirProgram`.
pub(super) fn try_compile_dst_numeric_edit_template(
    dst: &HirPlace,
    prog: &HirProgram,
) -> Option<(coblang_pic::FastNumericEditTemplate, i32)> {
    if dst.refmod.is_some()
        || prog.formatting.internal_charset != coblang_hir::HirInternalCharset::Ascii
    {
        return None;
    }
    let HirType::NumericEdited {
        byte_len,
        digits,
        scale,
        sign_capability,
        edit_ops,
        blank_zero,
    } = &dst.effective_ty
    else {
        return None;
    };
    let dec_ch = prog.formatting.decimal_char;
    let grp_ch = if dec_ch == b',' { b'.' } else { b',' };
    let cfg = coblang_pic::NumericEditConfig {
        digits: *digits,
        scale: *scale,
        sign_capability: *sign_capability,
        blank_zero: *blank_zero,
        decimal_char: dec_ch,
        group_sep_char: grp_ch,
    };
    let tpl = coblang_pic::FastNumericEditTemplate::try_compile(edit_ops, cfg)?;
    (u32::from(tpl.expected_byte_len) == *byte_len).then_some((tpl, i32::from(scale.get())))
}
