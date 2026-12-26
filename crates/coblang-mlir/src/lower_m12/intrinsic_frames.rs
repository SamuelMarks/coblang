//! Cohesive `intrinsic_frames` submodule for `lower_m12`.

use super::udf_dispatch::{
    alloc_ptr_len_slots, bytes_cat_code, emit_format_top_decimal, eval_udf_call_raw,
    expr_bytes_cat_code, intrinsic_abi_code, is_numeric_m12_expr, load_ptr_len_slots,
    push_i64_onto_decimal_stack,
};
use super::{
    M12DisplayPreEval, M12RefModSpec, TableSliceLoopCtx, UdfOrFnPtrCallee, emit_m12_call_decimal,
};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, append_val_pair, emit_const_slice,
    emit_decimal_expr, emit_i32, emit_i64, emit_rt_call, emit_spec_slice, eval_expr_as_i64_ok,
    finish_ok, keep_ok, keep_unit, lower_move_source_args_ok, lower_place_view_ok,
};
use crate::ops::{CobolTrimOp, RtDispatchTarget, llvm_ptr_type};
use crate::storage_init::make_runtime_field_spec;
use coblang_common::Result;
use coblang_hir::{
    DataCategory, HirExpr, HirInternalCharset, HirM12Arg, HirM12Callee, HirM12FunctionCall,
    HirPlace, HirSliceBound, HirTableSlice, HirType, Signedness,
};
use coblang_intrinsics::IntrinsicId;
use coblang_rt_core::TrimDirection;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::TypeAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

/// Appends `\t<nested_program_id>` entries for all transitive nested programs under `nested`.
///
/// # Arguments
///
/// * `nested` - Nested [`coblang_hir::HirProgram`] slice.
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
/// * `out` - Destination tab-delimited registration string.
pub(super) fn collect_nested_program_names(
    nested: &[coblang_hir::HirProgram],
    interner: &coblang_diag::SymbolInterner,
    out: &mut String,
) {
    for child in nested {
        if let Ok(orig) = interner.resolve_original(child.name) {
            out.push('\t');
            out.push_str(orig);
        }
        collect_nested_program_names(&child.nested, interner, out);
    }
}

impl UdfOrFnPtrCallee<'_> {
    /// Extracts the `FUNCTION-ID` external symbol when directly named or prototyped.
    pub(super) const fn proto_or_udf_external(self) -> Option<coblang_common::SymbolId> {
        match self {
            Self::UserDefined(ext) => Some(ext),
            Self::FunctionPointer { proto_external, .. } => proto_external,
        }
    }
}

/// Narrows `callee` into [`UdfOrFnPtrCallee`] when not a built-in intrinsic.
///
/// # Arguments
///
/// * `callee` - Candidate [`HirM12Callee`].
pub(super) const fn as_udf_or_fn_ptr(callee: &HirM12Callee) -> Option<UdfOrFnPtrCallee<'_>> {
    match callee {
        HirM12Callee::UserDefined { external_name } => {
            Some(UdfOrFnPtrCallee::UserDefined(*external_name))
        }
        HirM12Callee::FunctionPointer {
            ptr_place,
            proto_external,
        } => Some(UdfOrFnPtrCallee::FunctionPointer {
            ptr_place,
            proto_external: *proto_external,
        }),
        HirM12Callee::Intrinsic { .. } | HirM12Callee::ExtIntrinsic(_) => None,
    }
}

/// Pre-evaluates a UDF or `FUNCTION-POINTER` [`HirM12FunctionCall`] for `DISPLAY` staging.
///
/// # Arguments
///
/// * `udf_callee` - Narrowed non-intrinsic callee.
/// * `call` - Enclosing [`HirM12FunctionCall`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn pre_eval_udf_for_display<'ctx, 'b, 'e: 'b>(
    udf_callee: UdfOrFnPtrCallee<'_>,
    call: &HirM12FunctionCall,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> M12DisplayPreEval<'ctx, 'b> {
    let fb2 = (prog_ctx.fallback_val, prog_ctx.fallback_val);
    if call.refmod.is_none() && matches!(call.return_ty, HirType::BinaryInt { .. }) {
        let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
        keep_unit(
            emit_m12_call_decimal(call, block, prog_ctx, state, loc),
            state,
        );
        let (p, l) = keep_ok(
            emit_format_top_decimal(1, 0, &call.return_ty, block, prog_ctx, state, loc),
            fb2,
            state,
        );
        return (p, l, None);
    }
    let (raw_ptr, raw_len) = keep_ok(
        eval_udf_call_raw(udf_callee, call, block, prog_ctx, state, loc),
        fb2,
        state,
    );
    if let Some(rm) = &call.refmod {
        let is_nat = matches!(call.return_ty, HirType::National { .. });
        let rm_spec = M12RefModSpec {
            in_slice: (raw_ptr, raw_len),
            is_national: is_nat,
            rm,
            call,
        };
        let (sp, sl) = keep_ok(
            apply_m12_refmod(&rm_spec, block, prog_ctx, state, loc),
            fb2,
            state,
        );
        if is_nat {
            let spec = make_runtime_field_spec(call.return_ty.clone(), prog_ctx.prog.formatting);
            let spec_pair = emit_spec_slice(&spec, block, prog_ctx, state, loc);
            return (sp, sl, Some(spec_pair));
        }
        return (sp, sl, None);
    }
    let spec = make_runtime_field_spec(call.return_ty.clone(), prog_ctx.prog.formatting);
    let spec_pair = emit_spec_slice(&spec, block, prog_ctx, state, loc);
    (raw_ptr, raw_len, Some(spec_pair))
}

/// Evaluates an alphanumeric/national intrinsic and applies optional `(offset : [length])` reference modification.
///
/// # Arguments
///
/// * `call` - Lowered [`HirM12FunctionCall`].
/// * `display_nat_le` - Whether to request UTF-16LE output byte order via `__DISPLAY_NAT_LE__`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>))` when validation, decoding, or execution fails.
pub(super) fn eval_intrinsic_bytes_with_refmod<'ctx, 'b, 'e: 'b>(
    call: &HirM12FunctionCall,
    display_nat_le: bool,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    if let Some(fast_pair) = keep_ok(
        try_eval_fast_ascii_trim(call, display_nat_le, block, prog_ctx, state, loc),
        None,
        state,
    ) {
        return Ok(fast_pair);
    }
    keep_unit(
        stage_intrinsic_frame(call, block, prog_ctx, state, loc),
        state,
    );
    if display_nat_le {
        let (kp, kl) = emit_const_slice(b"__DISPLAY_NAT_LE__", block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M12PushKeywordArg,
            &<[_; 2]>::from((kp, kl)),
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    let (out_ptr_slot, out_len_slot) = alloc_ptr_len_slots(prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M12EvalBytes,
        &[out_ptr_slot, out_len_slot],
        block,
        prog_ctx,
        state,
        loc,
    );
    let (p, l) = load_ptr_len_slots((out_ptr_slot, out_len_slot), block, prog_ctx, state, loc);
    if let Some(rm) = &call.refmod {
        let is_nat = matches!(call.return_ty, HirType::National { .. });
        let rm_spec = M12RefModSpec {
            in_slice: (p, l),
            is_national: is_nat,
            rm,
            call,
        };
        return apply_m12_refmod(&rm_spec, block, prog_ctx, state, loc);
    }
    finish_ok((p, l), state)
}

/// Lowers ASCII default-space `FUNCTION TRIM(place [, LEADING|TRAILING|BOTH])` directly via
/// `cobol.trim` without staging an M12 C-ABI frame or allocating arena memory.
///
/// # Arguments
///
/// * `call` - Lowered [`HirM12FunctionCall`].
/// * `display_nat_le` - Whether UTF-16LE display conversion was requested.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_place_view`, `build` or a downstream fallible operation fails.
pub(super) fn try_eval_fast_ascii_trim<'ctx, 'b, 'e: 'b>(
    call: &HirM12FunctionCall,
    display_nat_le: bool,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Option<(Value<'ctx, 'b>, Value<'ctx, 'b>)>> {
    if display_nat_le
        || prog_ctx.prog.formatting.internal_charset != HirInternalCharset::Ascii
        || matches!(call.return_ty, HirType::National { .. })
        || call.args.len() > 2
    {
        return Ok(None);
    }
    let HirM12Callee::Intrinsic { abi_code } = call.callee else {
        return Ok(None);
    };
    if !matches!(IntrinsicId::from_abi_code(abi_code), Ok(IntrinsicId::Trim)) {
        return Ok(None);
    }
    let Some(HirM12Arg::Expr(HirExpr::Place(pl)) | HirM12Arg::RawStoragePlace(pl)) =
        call.args.first()
    else {
        return Ok(None);
    };
    if matches!(pl.effective_ty, HirType::National { .. }) {
        return Ok(None);
    }
    let dir = match call.args.get(1) {
        None | Some(HirM12Arg::Omitted) => TrimDirection::Both,
        Some(HirM12Arg::Keyword(sym)) => {
            match state.interner.resolve_canonical(*sym).unwrap_or("BOTH") {
                "LEADING" => TrimDirection::Leading,
                "TRAILING" => TrimDirection::Trailing,
                _ => TrimDirection::Both,
            }
        }
        _ => return Ok(None),
    };
    let pv = lower_place_view_ok(pl, block, prog_ctx, state);
    let trim_op = crate::ops::unwrap_built_op(
        CobolTrimOp {
            src_ptr: pv.ptr,
            src_len: pv.len_i64,
            direction: dir,
        }
        .build(state.ctx, loc),
        loc,
    );
    let (p, l) = append_val_pair(block, trim_op, prog_ctx.fallback_val);
    if let Some(rm) = &call.refmod {
        let rm_spec = M12RefModSpec {
            in_slice: (p, l),
            is_national: false,
            rm,
            call,
        };
        return apply_m12_refmod(&rm_spec, block, prog_ctx, state, loc).map(Some);
    }
    finish_ok(Some((p, l)), state)
}

/// Applies `coblang_rt_m12_apply_refmod` to `spec.in_slice`.
///
/// # Arguments
///
/// * `spec` - Bundled `M12RefModSpec` slice, encoding flag, and refmod AST.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if reference-modification expression evaluation fails.
pub(super) fn apply_m12_refmod<'ctx, 'b, 'e: 'b>(
    spec: &M12RefModSpec<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let off_v = eval_expr_as_i64_ok(&spec.rm.offset, block, prog_ctx, state);
    let (len_v, has_len_v) = if let Some(le) = &spec.rm.length {
        (
            eval_expr_as_i64_ok(le, block, prog_ctx, state),
            emit_i32(1, block, prog_ctx, state, loc),
        )
    } else {
        (
            emit_i64(0, block, prog_ctx, state, loc),
            emit_i32(0, block, prog_ctx, state, loc),
        )
    };
    let is_nat_v = emit_i32(i32::from(spec.is_national), block, prog_ctx, state, loc);
    let check_en = emit_i32(
        i32::from(prog_ctx.has_ec_tracking),
        block,
        prog_ctx,
        state,
        loc,
    );
    let is_fat = emit_i32(0, block, prog_ctx, state, loc);
    let loc_prefix = state
        .interner
        .resolve_original(spec.call.location_sym)
        .unwrap_or("");
    let line_num = state
        .source_map
        .resolve_span(spec.call.span)
        .map_or(1, |sl| sl.line.get());
    let full_loc = format!("{loc_prefix}; {line_num}");
    let (lp, ll) = emit_const_slice(full_loc.as_bytes(), block, prog_ctx, state, loc);
    let (out_ptr_slot, out_len_slot) = alloc_ptr_len_slots(prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M12ApplyRefMod,
        &[
            spec.in_slice.0,
            spec.in_slice.1,
            is_nat_v,
            off_v,
            len_v,
            has_len_v,
            check_en,
            is_fat,
            lp,
            ll,
            out_ptr_slot,
            out_len_slot,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    let (sp, sl) = load_ptr_len_slots((out_ptr_slot, out_len_slot), block, prog_ctx, state, loc);
    let two = emit_i32(2, block, prog_ctx, state, loc);
    _ = two;
    finish_ok((sp, sl), state)
}

/// Stages `M12Begin`, `M12SetContext`, and all `HirM12Arg` items for `call`.
///
/// # Arguments
///
/// * `call` - Lowered [`HirM12FunctionCall`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call`, `emit_const_slice` or a downstream fallible operation fails.
pub(super) fn stage_intrinsic_frame<'ctx, 'b, 'e: 'b>(
    call: &HirM12FunctionCall,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let abi_code = intrinsic_abi_code(&call.callee);
    let code_v = emit_i32(abi_code, block, prog_ctx, state, loc);
    let comma_v = emit_i32(
        i32::from(prog_ctx.prog.formatting.decimal_char == b','),
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::M12Begin,
        &[code_v, comma_v],
        block,
        prog_ctx,
        state,
        loc,
    );

    let needs_context = prog_ctx.has_ec_tracking
        || prog_ctx.prog.formatting.currency_symbol != '$'
        || prog_ctx.prog.collating_sequence.is_some();
    if needs_context {
        let mut curr_utf8 = [0_u8; 4];
        let curr_b = prog_ctx
            .prog
            .formatting
            .currency_symbol
            .encode_utf8(&mut curr_utf8)
            .as_bytes();
        let (cp, cl) = emit_const_slice(curr_b, block, prog_ctx, state, loc);
        let (coll_p, coll_l) = if let Some(alpha) = prog_ctx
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
        let loc_prefix = state
            .interner
            .resolve_original(call.location_sym)
            .unwrap_or("");
        let line_num = state
            .source_map
            .resolve_span(call.span)
            .map_or(1, |sl| sl.line.get());
        let full_loc = format!("{loc_prefix}; {line_num}");
        let (lp, ll) = emit_const_slice(full_loc.as_bytes(), block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M12SetContext,
            &[cp, cl, coll_p, coll_l, lp, ll],
            block,
            prog_ctx,
            state,
            loc,
        );
    }

    for arg in &call.args {
        keep_unit(
            stage_single_m12_arg(arg, block, prog_ctx, state, loc),
            state,
        );
    }
    finish_ok((), state)
}

/// Lowers one [`HirM12Arg`] onto the active M12 evaluation frame.
///
/// # Arguments
///
/// * `arg` - Lowered [`HirM12Arg`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call`, `push_i64_onto_decimal_stack` or a downstream fallible operation fails.
pub(super) fn stage_single_m12_arg<'ctx, 'b, 'e: 'b>(
    arg: &HirM12Arg,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    match arg {
        HirM12Arg::Omitted => {
            let _ignored = emit_rt_call(
                RtDispatchTarget::M12PushOmittedArg,
                &[],
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        HirM12Arg::Keyword(sym) => {
            let kw = state.interner.resolve_canonical(*sym).unwrap_or("");
            let (kp, kl) = emit_const_slice(kw.as_bytes(), block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::M12PushKeywordArg,
                &<[_; 2]>::from((kp, kl)),
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        HirM12Arg::AlgebraicProbe(spec) => {
            let d = emit_i32(i32::from(spec.digits), block, prog_ctx, state, loc);
            let s = emit_i32(i32::from(spec.scale), block, prog_ctx, state, loc);
            let sg = emit_i32(
                i32::from(spec.signedness == Signedness::Signed),
                block,
                prog_ctx,
                state,
                loc,
            );
            let _ignored = emit_rt_call(
                RtDispatchTarget::M12PushAlgProbe,
                &[d, s, sg],
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        HirM12Arg::OdoLengthProbe {
            base_bytes,
            odo_place,
            elem_stride,
        } => {
            stage_odo_length_probe_arg(
                (*base_bytes, odo_place, *elem_stride),
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        HirM12Arg::RawStoragePlace(pl) => {
            let view = lower_place_view_ok(pl, block, prog_ctx, state);
            let cat = if matches!(pl.effective_ty, HirType::Pointer | HirType::ProgramPointer) {
                3
            } else {
                bytes_cat_code(&pl.effective_ty)
            };
            let cv = emit_i32(cat, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::M12PushBytesArg,
                &[view.ptr, view.len_i64, cv],
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        HirM12Arg::Expr(expr) => {
            keep_unit(stage_expr_m12_arg(expr, block, prog_ctx, state, loc), state);
        }
        HirM12Arg::TableSlice(slice) => {
            keep_unit(
                stage_table_slice_m12_arg(slice, block, prog_ctx, state, loc),
                state,
            );
        }
    }
    finish_ok((), state)
}

/// Stages an `OdoLengthProbe` runtime byte-length argument onto the active M12 frame.
///
/// # Arguments
///
/// * `probe` - `(base_bytes, odo_place, elem_stride)` tuple.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn stage_odo_length_probe_arg<'ctx, 'b, 'e: 'b>(
    probe: (u32, &HirPlace, u32),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (base_bytes, odo_place, elem_stride) = probe;
    let base_v = emit_i64(i64::from(base_bytes), block, prog_ctx, state, loc);
    let tot = if elem_stride == 0 {
        base_v
    } else {
        let odo_v = eval_expr_as_i64_ok(&HirExpr::Place(odo_place.clone()), block, prog_ctx, state);
        let stride_v = emit_i64(i64::from(elem_stride), block, prog_ctx, state, loc);
        let prod = append_val(
            block,
            arith::muli(odo_v, stride_v, loc),
            prog_ctx.fallback_val,
        );
        append_val(block, arith::addi(base_v, prod, loc), prog_ctx.fallback_val)
    };
    keep_unit(
        push_i64_onto_decimal_stack(tot, block, prog_ctx, state, loc),
        state,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::M12PopDecArg,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );
}

/// Stages a scalar [`HirExpr`] argument (pointer, numeric, or byte string) onto the active M12 frame.
///
/// # Arguments
///
/// * `expr` - Argument [`HirExpr`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `eval_address_of_place`, `emit_rt_call` or a downstream fallible operation fails.
pub(super) fn stage_expr_m12_arg<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if let HirExpr::AddressOf(pl) = expr {
        let p = keep_ok(
            crate::lower_m11::eval_address_of_place(pl, block, prog_ctx, state),
            prog_ctx.fallback_val,
            state,
        );
        let raw = state.ctx.raw();
        let ptr_ty = llvm_ptr_type(state.ctx);
        let one_64 = emit_i64(1, block, prog_ctx, state, loc);
        let slot = append_val(
            prog_ctx.entry_block,
            llvm::alloca(
                raw,
                one_64,
                ptr_ty,
                loc,
                llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(ptr_ty))),
            ),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            p,
            slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let eight = emit_i64(8, block, prog_ctx, state, loc);
        let three = emit_i32(3, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M12PushBytesArg,
            &[slot, eight, three],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok(());
    }

    if is_numeric_m12_expr(expr) {
        keep_unit(emit_decimal_expr(expr, block, prog_ctx, state), state);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M12PopDecArg,
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
    } else if let HirExpr::Const {
        value: coblang_hir::HirConstValue::Figurative(fig),
        ..
    } = expr
    {
        let (sp_b, qt_b) = match prog_ctx.prog.formatting.internal_charset {
            HirInternalCharset::Ebcdic => (0x40_u8, 0x7F_u8),
            HirInternalCharset::Ascii => (b' ', b'"'),
        };
        let fig_bytes: &[u8] = match fig {
            coblang_hir::HirFigurative::Space | coblang_hir::HirFigurative::Zero => {
                core::slice::from_ref(&sp_b)
            }
            coblang_hir::HirFigurative::Quote => core::slice::from_ref(&qt_b),
            coblang_hir::HirFigurative::HighValue => &[0xFF],
            coblang_hir::HirFigurative::LowValue | coblang_hir::HirFigurative::Null => &[0x00],
            coblang_hir::HirFigurative::All(pat) => pat.as_slice(),
        };
        let (ptr, len_i64) = emit_const_slice(fig_bytes, block, prog_ctx, state, loc);
        let z0 = emit_i32(0, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M12PushBytesArg,
            &[ptr, len_i64, z0],
            block,
            prog_ctx,
            state,
            loc,
        );
    } else {
        let (_, ptr, len_i64, _, _) = lower_move_source_args_ok(expr, block, prog_ctx, state, loc);
        let cat = expr_bytes_cat_code(expr);
        let cv = emit_i32(cat, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M12PushBytesArg,
            &[ptr, len_i64, cv],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Expands a multi-dimensional `ALL` [`HirTableSlice`] via nested `scf.for` loops.
///
/// # Arguments
///
/// * `slice` - Lowered `ALL` [`HirTableSlice`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call`, `lower_place_view` or a downstream fallible operation fails.
pub(super) fn stage_table_slice_m12_arg<'ctx, 'b, 'e: 'b>(
    slice: &HirTableSlice,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let is_num = matches!(
        slice.base_place.effective_ty.category(),
        DataCategory::Numeric | DataCategory::Index
    );
    let is_num_v = emit_i32(i32::from(is_num), block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M12SeriesBegin,
        &[is_num_v],
        block,
        prog_ctx,
        state,
        loc,
    );

    let mut unmod_place = slice.base_place.clone();
    let saved_refmod = unmod_place.refmod.take();
    let base_view = lower_place_view_ok(&unmod_place, block, prog_ctx, state);
    let spec_pair = if is_num {
        Some(emit_spec_slice(
            &base_view.spec,
            block,
            prog_ctx,
            state,
            loc,
        ))
    } else {
        None
    };

    let loop_ctx = TableSliceLoopCtx {
        varying_dims: &slice.varying_dims,
        orig_refmod: saved_refmod.as_ref(),
        orig_place: &slice.base_place,
        spec_pair,
    };
    keep_unit(
        emit_slice_dim_loop(
            0,
            (base_view.ptr, base_view.len_i64),
            &loop_ctx,
            block,
            prog_ctx,
            state,
            loc,
        ),
        state,
    );

    let _ignored = emit_rt_call(
        RtDispatchTarget::M12SeriesEnd,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Pushes a leaf element of an `ALL` table slice onto the active M12 series frame.
///
/// # Arguments
///
/// * `cur_slice` - Current `(ptr, len_i64)` element slice.
/// * `loop_ctx` - Invariant `TableSliceLoopCtx` descriptor.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_slice_dim_leaf<'ctx, 'b, 'v: 'b, 'e: 'b>(
    cur_slice: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    loop_ctx: &TableSliceLoopCtx<'_, 'ctx, 'v>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (mut elem_ptr, mut elem_len) = cur_slice;
    if let Some(rm) = loop_ctx.orig_refmod {
        let base_v = crate::lower_from_hir::RefModBaseView {
            ptr: elem_ptr,
            byte_len: elem_len,
        };
        (elem_ptr, elem_len) = keep_ok(
            crate::lower_from_hir::lower_place_refmod(
                loop_ctx.orig_place,
                rm,
                &base_v,
                block,
                prog_ctx,
                state,
                loc,
            ),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        );
    }
    if let Some((sp, sl)) = loop_ctx.spec_pair {
        let _ignored = emit_rt_call(
            RtDispatchTarget::DecPushField,
            &[elem_ptr, elem_len, sp, sl],
            block,
            prog_ctx,
            state,
            loc,
        );
        let _ignored = emit_rt_call(
            RtDispatchTarget::M12PopDecArg,
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
    } else {
        let cv = emit_i32(
            bytes_cat_code(&loop_ctx.orig_place.effective_ty),
            block,
            prog_ctx,
            state,
            loc,
        );
        let _ignored = emit_rt_call(
            RtDispatchTarget::M12PushBytesArg,
            &[elem_ptr, elem_len, cv],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
}

/// Evaluates the clamped element count of a single `HirSliceBound` dimension as `i64`.
///
/// # Arguments
///
/// * `bound` - Static or dynamic ODO slice bound.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn eval_slice_bound_count<'ctx, 'b, 'e: 'b>(
    bound: &HirSliceBound,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    match bound {
        HirSliceBound::StaticCount(c) => emit_i64(i64::from(*c), block, prog_ctx, state, loc),
        HirSliceBound::DynamicOdo {
            dep_place,
            max_occurs,
        } => {
            let raw_c =
                eval_expr_as_i64_ok(&HirExpr::Place(dep_place.clone()), block, prog_ctx, state);
            let z = emit_i64(0, block, prog_ctx, state, loc);
            let mx = emit_i64(i64::from(*max_occurs), block, prog_ctx, state, loc);
            let ge0 = append_val(block, arith::maxsi(raw_c, z, loc), prog_ctx.fallback_val);
            append_val(block, arith::minsi(ge0, mx, loc), prog_ctx.fallback_val)
        }
    }
}

/// Recursively emits nested `scf.for` loops across `loop_ctx.varying_dims[dim_idx..]`.
///
/// # Arguments
///
/// * `dim_idx` - Current varying dimension index.
/// * `cur_slice` - Current `(ptr, len_i64)` element slice.
/// * `loop_ctx` - Invariant `TableSliceLoopCtx` descriptor.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if element refmod lowering or a downstream fallible operation fails.
pub(super) fn emit_slice_dim_loop<'ctx, 'b, 'v: 'b, 'e: 'b>(
    dim_idx: usize,
    cur_slice: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    loop_ctx: &TableSliceLoopCtx<'_, 'ctx, 'v>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let Some((bound, stride)) = loop_ctx.varying_dims.get(dim_idx) else {
        emit_slice_dim_leaf(cur_slice, loop_ctx, block, prog_ctx, state, loc);
        return Ok(());
    };

    let raw = state.ctx.raw();
    let idx_ty = Type::index(raw);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();

    let count_i64 = eval_slice_bound_count(bound, block, prog_ctx, state, loc);
    let zero_idx = append_val(
        block,
        arith::index_cast(emit_i64(0, block, prog_ctx, state, loc), idx_ty, loc),
        prog_ctx.fallback_val,
    );
    let one_idx = append_val(
        block,
        arith::index_cast(emit_i64(1, block, prog_ctx, state, loc), idx_ty, loc),
        prog_ctx.fallback_val,
    );
    let upper_idx = append_val(
        block,
        arith::index_cast(count_i64, idx_ty, loc),
        prog_ctx.fallback_val,
    );

    let body_reg = Region::new();
    let body_blk = body_reg.append_block(Block::new(&[(idx_ty, loc)]));
    let iv = body_blk
        .argument(0)
        .map_or(prog_ctx.fallback_val, Into::into);
    let iv_i64 = append_val(
        &body_blk,
        arith::index_cast(iv, i64_ty, loc),
        prog_ctx.fallback_val,
    );
    let stride_v = emit_i64(i64::from(*stride), &body_blk, prog_ctx, state, loc);
    let byte_off = append_val(
        &body_blk,
        arith::muli(iv_i64, stride_v, loc),
        prog_ctx.fallback_val,
    );
    let next_ptr = append_val(
        &body_blk,
        llvm::get_element_ptr_dynamic(raw, cur_slice.0, &[byte_off], i8_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );

    keep_unit(
        emit_slice_dim_loop(
            dim_idx + 1,
            (next_ptr, cur_slice.1),
            loop_ctx,
            &body_blk,
            prog_ctx,
            state,
            loc,
        ),
        state,
    );
    let _ignored = body_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#for(zero_idx, upper_idx, one_idx, body_reg, loc));
    finish_ok((), state)
}
