//! Milestone M12 (~120 ISO/`GnuCOBOL`/`gcobol` intrinsics, `ALL` table-slice expansion,
//! `MODULE-*` call-stack tracking, `FUNCTION-ID` User-Defined Function invocation, and
//! function-result reference modification) HIR-to-`cobol` MLIR lowering.

#![forbid(unsafe_code)]

use coblang_common::Result;
use coblang_hir::{
    DataCategory, HirCallArg, HirExpr, HirExtIntrinsic, HirInternalCharset, HirM12Arg,
    HirM12Callee, HirM12FunctionCall, HirPlace, HirRefMod, HirSliceBound, HirTableSlice, HirType,
    Signedness,
};
use coblang_intrinsics::IntrinsicId;
use coblang_rt_core::TrimDirection;
use coblang_rt_core::field_ops::RuntimeMoveSourceKind;
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::TypeAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, append_val_pair, emit_const_slice,
    emit_decimal_expr, emit_i32, emit_i64, emit_rt_call, emit_spec_slice, eval_expr_as_i64_ok,
    finish_ok, keep_ok, keep_unit, lower_move_source_args_ok, lower_place_view_ok,
};
use crate::lower_m11::{emit_ptr_to_i64, lower_single_call_arg};
use crate::ops::{
    CallDispatchKind, CobolCallOp, CobolGetReturnCodeOp, CobolSetReturnCodeOp, CobolTrimOp,
    ExceptionBranches, RtDispatchTarget, llvm_ptr_type,
};
use crate::storage_init::make_runtime_field_spec;

/// Emits `coblang_rt_m12_enter_module(mod_ptr, mod_len, src_ptr, src_len)` on unit entry so
/// `MODULE-ID`, `MODULE-NAME`, `MODULE-CALLER-ID`, and `MODULE-SOURCE` track active invocations.
///
/// # Arguments
///
/// * `block` - Entry block of `ProgramEntry`.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if constant-pool emission fails.
pub(crate) fn emit_m12_module_enter<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let mod_orig = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("MAIN");
    let mut mod_spec = String::from(mod_orig);
    collect_nested_program_names(&prog_ctx.prog.nested, state.interner, &mut mod_spec);
    let (file_path, _) =
        crate::lower_from_hir::resolve_span_or_unknown(prog_ctx.prog.span, state.source_map);
    let src_base = std::path::Path::new(&file_path)
        .file_name()
        .map_or(file_path.as_str(), |f| f.to_str().unwrap_or("source.cob"));
    let (mp, ml) = emit_const_slice(mod_spec.as_bytes(), block, prog_ctx, state, loc);
    let (sp, sl) = emit_const_slice(src_base.as_bytes(), block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M12EnterModule,
        &[mp, ml, sp, sl],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Appends `\t<nested_program_id>` entries for all transitive nested programs under `nested`.
///
/// # Arguments
///
/// * `nested` - Nested [`coblang_hir::HirProgram`] slice.
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
/// * `out` - Destination tab-delimited registration string.
fn collect_nested_program_names(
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

/// Lowers `HirM12FunctionCall` as a 5-value `MOVE` / comparison source tuple
/// `(src_kind_i32, src_ptr, src_len_i64, src_spec_ptr, src_spec_len_i64)`.
///
/// # Arguments
///
/// * `call` - Resolved M12 function call.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if argument or runtime dispatch lowering fails.
pub(crate) fn lower_m12_call_move_source<'ctx, 'b, 'e: 'b>(
    call: &HirM12FunctionCall,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
)> {
    let (empty_ptr, zero_i64) = emit_const_slice(b"", block, prog_ctx, state, loc);

    if let Some(udf_callee) = as_udf_or_fn_ptr(&call.callee) {
        let (raw_ptr, raw_len) = keep_ok(
            eval_udf_call_raw(udf_callee, call, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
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
                (prog_ctx.fallback_val, prog_ctx.fallback_val),
                state,
            );
            let kind = if is_nat {
                RuntimeMoveSourceKind::NationalLiteral
            } else {
                RuntimeMoveSourceKind::AlphanumericLiteral
            };
            let kv = emit_i32(kind.to_abi_code(), block, prog_ctx, state, loc);
            return Ok((kv, sp, sl, empty_ptr, zero_i64));
        }
        let spec = make_runtime_field_spec(call.return_ty.clone(), prog_ctx.prog.formatting);
        let (spec_ptr, spec_len) = emit_spec_slice(&spec, block, prog_ctx, state, loc);
        let kv = emit_i32(
            RuntimeMoveSourceKind::Field.to_abi_code(),
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok((kv, raw_ptr, raw_len, spec_ptr, spec_len));
    }

    if matches!(
        call.return_ty.category(),
        DataCategory::Numeric | DataCategory::Index
    ) {
        keep_unit(
            emit_m12_call_decimal(call, block, prog_ctx, state, loc),
            state,
        );
        let abi_code = intrinsic_abi_code(&call.callee);
        let (p, l) = keep_ok(
            emit_format_top_decimal(0, abi_code, &call.return_ty, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        );
        let kv = emit_i32(
            RuntimeMoveSourceKind::DecimalAscii.to_abi_code(),
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok((kv, p, l, empty_ptr, zero_i64));
    }

    let (ptr, len_i64) = keep_ok(
        eval_intrinsic_bytes_with_refmod(call, false, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let kind = if matches!(call.return_ty, HirType::National { .. }) {
        RuntimeMoveSourceKind::NationalLiteral
    } else {
        RuntimeMoveSourceKind::AlphanumericLiteral
    };
    let kv = emit_i32(kind.to_abi_code(), block, prog_ctx, state, loc);
    finish_ok((kv, ptr, len_i64, empty_ptr, zero_i64), state)
}

/// Evaluates `call` and pushes its exact `FixedDecimal` result onto `rt.decimal_stack_mut()`.
///
/// # Arguments
///
/// * `call` - Resolved numeric/integer M12 function call.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if argument lowering fails.
pub(crate) fn emit_m12_call_decimal<'ctx, 'b, 'e: 'b>(
    call: &HirM12FunctionCall,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if let Some(udf_callee) = as_udf_or_fn_ptr(&call.callee) {
        let (ret_ptr, ret_len) = keep_ok(
            eval_udf_call_raw(udf_callee, call, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        );
        let spec = make_runtime_field_spec(call.return_ty.clone(), prog_ctx.prog.formatting);
        let (spec_ptr, spec_len) = emit_spec_slice(&spec, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::DecPushField,
            &[ret_ptr, ret_len, spec_ptr, spec_len],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok(());
    }

    keep_unit(
        stage_intrinsic_frame(call, block, prog_ctx, state, loc),
        state,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::M12EvalToDec,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Pre-evaluated `(ptr, len, optional_field_spec)` tuple for `DISPLAY` staging of an `M12Call`.
pub(crate) type M12DisplayPreEval<'ctx, 'b> = (
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Option<(Value<'ctx, 'b>, Value<'ctx, 'b>)>,
);

/// Narrowed non-intrinsic M12 callee (`UserDefined` or `FunctionPointer`).
#[derive(Clone, Copy)]
enum UdfOrFnPtrCallee<'a> {
    /// Direct `FUNCTION-ID` call by external name symbol.
    UserDefined(coblang_common::SymbolId),
    /// Indirect `USAGE FUNCTION-POINTER` call with optional prototype symbol.
    FunctionPointer {
        /// Storage place holding the `FUNCTION-POINTER`.
        ptr_place: &'a HirPlace,
        /// Optional `FUNCTION-ID` prototype external name symbol.
        proto_external: Option<coblang_common::SymbolId>,
    },
}

impl UdfOrFnPtrCallee<'_> {
    /// Extracts the `FUNCTION-ID` external symbol when directly named or prototyped.
    const fn proto_or_udf_external(self) -> Option<coblang_common::SymbolId> {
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
const fn as_udf_or_fn_ptr(callee: &HirM12Callee) -> Option<UdfOrFnPtrCallee<'_>> {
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
fn pre_eval_udf_for_display<'ctx, 'b, 'e: 'b>(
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

/// Evaluates an `M12Call` prior to `coblang_rt_disp_begin` so nested `DISPLAY` statements inside UDFs
/// do not collide with the outer `DISPLAY` staging buffer.
///
/// # Arguments
///
/// * `call` - Target [`HirM12FunctionCall`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if evaluation lowering fails.
pub(crate) fn pre_eval_m12_for_display<'ctx, 'b, 'e: 'b>(
    call: &HirM12FunctionCall,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<M12DisplayPreEval<'ctx, 'b>> {
    if let Some(udf_callee) = as_udf_or_fn_ptr(&call.callee) {
        return Ok(pre_eval_udf_for_display(
            udf_callee, call, block, prog_ctx, state, loc,
        ));
    }

    if matches!(
        call.return_ty.category(),
        DataCategory::Numeric | DataCategory::Index
    ) {
        let is_iso_width = call.args.iter().any(|a| {
            matches!(
                a,
                HirM12Arg::Keyword(s)
                    if matches!(state.interner.resolve_canonical(*s), Ok("__ISO2023__"))
            )
        }) || prog_ctx.prog.formatting.display_style
            != coblang_hir::HirDisplayStyle::GnuPrettyWidth
            || prog_ctx.prog.formatting.sign_convention
                == coblang_hir::HirSignConvention::MicroFocus;
        let disp_mode = if is_iso_width { 3 } else { 1 };
        let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
        keep_unit(
            emit_m12_call_decimal(call, block, prog_ctx, state, loc),
            state,
        );
        let abi_code = intrinsic_abi_code(&call.callee);
        let (p, l) = keep_ok(
            emit_format_top_decimal(
                disp_mode,
                abi_code,
                &call.return_ty,
                block,
                prog_ctx,
                state,
                loc,
            ),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        );
        return Ok((p, l, None));
    }

    if matches!(call.return_ty, HirType::National { .. }) {
        let (ptr, len_i64) = keep_ok(
            eval_intrinsic_bytes_with_refmod(call, true, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        );
        let spec = make_runtime_field_spec(call.return_ty.clone(), prog_ctx.prog.formatting);
        let spec_pair = emit_spec_slice(&spec, block, prog_ctx, state, loc);
        return Ok((ptr, len_i64, Some(spec_pair)));
    }
    let (ptr, len_i64) = keep_ok(
        eval_intrinsic_bytes_with_refmod(call, false, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let is_ebcdic_internal_str = prog_ctx.prog.formatting.internal_charset
        == HirInternalCharset::Ebcdic
        && matches!(
            call.callee,
            HirM12Callee::Intrinsic { abi_code }
                if IntrinsicId::from_abi_code(abi_code).is_ok_and(|id| {
                    matches!(
                        id,
                        IntrinsicId::Char
                            | IntrinsicId::Concatenate
                            | IntrinsicId::Reverse
                            | IntrinsicId::Trim
                            | IntrinsicId::Substitute
                            | IntrinsicId::SubstituteCase
                            | IntrinsicId::UpperCase
                            | IntrinsicId::LowerCase
                    )
                })
        );
    if is_ebcdic_internal_str {
        let spec = make_runtime_field_spec(call.return_ty.clone(), prog_ctx.prog.formatting);
        let spec_pair = emit_spec_slice(&spec, block, prog_ctx, state, loc);
        return Ok((ptr, len_i64, Some(spec_pair)));
    }
    finish_ok((ptr, len_i64, None), state)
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
fn eval_intrinsic_bytes_with_refmod<'ctx, 'b, 'e: 'b>(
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
fn try_eval_fast_ascii_trim<'ctx, 'b, 'e: 'b>(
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

/// Input slice, encoding tag, and AST metadata for `coblang_rt_m12_apply_refmod`.
struct M12RefModSpec<'a, 'ctx, 'b> {
    /// Base `(ptr, len_i64)` byte slice before reference modification.
    in_slice: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    /// Whether `in_slice` uses UTF-16BE character units.
    is_national: bool,
    /// Reference-modification `(offset : [length])` spec.
    rm: &'a HirRefMod,
    /// Enclosing `HirM12FunctionCall` providing source location metadata.
    call: &'a HirM12FunctionCall,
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
fn apply_m12_refmod<'ctx, 'b, 'e: 'b>(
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
fn stage_intrinsic_frame<'ctx, 'b, 'e: 'b>(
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
fn stage_single_m12_arg<'ctx, 'b, 'e: 'b>(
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
fn stage_odo_length_probe_arg<'ctx, 'b, 'e: 'b>(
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
fn stage_expr_m12_arg<'ctx, 'b, 'e: 'b>(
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
fn stage_table_slice_m12_arg<'ctx, 'b, 'e: 'b>(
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

/// Loop-invariant slice parameters for `ALL` table-slice expansion.
struct TableSliceLoopCtx<'a, 'ctx, 'v> {
    /// Slice of `(HirSliceBound, byte_stride)` varying dimensions.
    varying_dims: &'a [(HirSliceBound, u32)],
    /// Optional per-element reference-modification spec detached from `orig_place`.
    orig_refmod: Option<&'a HirRefMod>,
    /// Originating table `HirPlace`.
    orig_place: &'a HirPlace,
    /// Optional numeric field descriptor `(spec_ptr, spec_len)`.
    spec_pair: Option<(Value<'ctx, 'v>, Value<'ctx, 'v>)>,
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
fn emit_slice_dim_leaf<'ctx, 'b, 'v: 'b, 'e: 'b>(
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
fn eval_slice_bound_count<'ctx, 'b, 'e: 'b>(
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
fn emit_slice_dim_loop<'ctx, 'b, 'v: 'b, 'e: 'b>(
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

/// Allocates and zero/space-initializes the `RETURNING` buffer for a UDF invocation.
///
/// # Arguments
///
/// * `call` - Enclosing `HirM12FunctionCall`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn alloc_and_init_udf_return_buf<'ctx, 'b, 'e: 'b>(
    call: &HirM12FunctionCall,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();

    let ret_bytes_u32 = call
        .return_ty
        .static_byte_size_for_target(state.pointer_width)
        .max(1);
    let ret_len_v = emit_i64(i64::from(ret_bytes_u32), block, prog_ctx, state, loc);
    let ret_buf = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            ret_len_v,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let init_byte: u8 = if matches!(
        call.return_ty,
        HirType::BinaryInt { .. }
            | HirType::FloatBinary { .. }
            | HirType::FloatDecimal { .. }
            | HirType::Index
    ) {
        0
    } else if call.return_ty.category() == DataCategory::Numeric {
        b'0'
    } else {
        b' '
    };
    let init_vec = vec![init_byte; usize::try_from(ret_bytes_u32).unwrap_or(1)];
    let (init_p, init_l) = emit_const_slice(&init_vec, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::RawCopy,
        &[ret_buf, init_p, init_l],
        block,
        prog_ctx,
        state,
        loc,
    );
    (ret_buf, ret_len_v)
}

/// Stores a `(ptr_word, meta_word)` `i64` pair into `arr_ptr[base_slot ..= base_slot + 1]`.
///
/// # Arguments
///
/// * `arr_ptr` - Base `!llvm.ptr` of the `i64` argument word array.
/// * `base_slot` - Even word index for the argument pair.
/// * `words` - `(ptr_word, meta_word)` `i64` SSA pair.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn store_udf_arg_pair<'ctx, 'b, 'e: 'b>(
    arr_ptr: Value<'ctx, 'b>,
    base_slot: i64,
    words: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let p_idx = emit_i64(base_slot, block, prog_ctx, state, loc);
    let m_idx = emit_i64(base_slot + 1, block, prog_ctx, state, loc);
    let p_slot = append_val(
        block,
        llvm::get_element_ptr_dynamic(raw, arr_ptr, &[p_idx], i64_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let m_slot = append_val(
        block,
        llvm::get_element_ptr_dynamic(raw, arr_ptr, &[m_idx], i64_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let _ignored = block.append_operation(llvm::store(
        raw,
        words.0,
        p_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let _ignored = block.append_operation(llvm::store(
        raw,
        words.1,
        m_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
}

/// Marshals a non-place `HirExpr` UDF argument into a temporary buffer typed as `formal_ty`.
///
/// # Arguments
///
/// * `expr` - Non-place argument `HirExpr`.
/// * `formal_ty` - Declared formal parameter `HirType`.
/// * `formal_fmt` - Callee program formatting specification.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn marshal_typed_udf_expr_arg<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    formal_ty: HirType,
    formal_fmt: coblang_hir::HirProgramFormatting,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let f_bytes = i64::from(
        formal_ty
            .static_byte_size_for_target(state.pointer_width)
            .max(1),
    );
    let f_len_v = emit_i64(f_bytes, block, prog_ctx, state, loc);
    let tmp_buf = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            f_len_v,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let dst_spec = make_runtime_field_spec(formal_ty, formal_fmt);
    let (dsp, dsl) = emit_spec_slice(&dst_spec, block, prog_ctx, state, loc);
    if matches!(expr, HirExpr::Binary { .. } | HirExpr::Neg(_)) {
        let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
        keep_unit(emit_decimal_expr(expr, block, prog_ctx, state), state);
        let z0 = emit_i32(0, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::DecStore,
            &[tmp_buf, f_len_v, dsp, dsl, z0, z0, z0],
            block,
            prog_ctx,
            state,
            loc,
        );
    } else {
        let (sk, sp, sl, ssp, ssl) = lower_move_source_args_ok(expr, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::MoveDesc,
            &[sk, sp, sl, ssp, ssl, tmp_buf, f_len_v, dsp, dsl],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    (
        emit_ptr_to_i64(tmp_buf, block, prog_ctx, state, loc),
        f_len_v,
    )
}

/// Marshals one `HirM12Arg` for a UDF call into `(ptr_word_i64, meta_word_i64)`.
///
/// # Arguments
///
/// * `m12_arg` - User argument at the current slot.
/// * `formal_ty_opt` - Optional `(formal_ty, formal_fmt)` prototype descriptor.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn marshal_single_udf_arg<'ctx, 'b, 'e: 'b>(
    m12_arg: &HirM12Arg,
    formal_ty_opt: Option<(HirType, coblang_hir::HirProgramFormatting)>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    if let (HirM12Arg::Expr(e), Some((formal_ty, formal_fmt))) = (m12_arg, formal_ty_opt)
        && !matches!(e, HirExpr::Place(_))
    {
        marshal_typed_udf_expr_arg(e, formal_ty, formal_fmt, block, prog_ctx, state, loc)
    } else {
        let call_arg = match m12_arg {
            HirM12Arg::RawStoragePlace(pl) | HirM12Arg::Expr(HirExpr::Place(pl)) => {
                HirCallArg::ByReference(pl.clone())
            }
            HirM12Arg::Expr(e) => HirCallArg::ByContent(e.clone()),
            HirM12Arg::Omitted
            | HirM12Arg::Keyword(_)
            | HirM12Arg::AlgebraicProbe(_)
            | HirM12Arg::OdoLengthProbe { .. }
            | HirM12Arg::TableSlice(_) => HirCallArg::Omitted,
        };
        keep_ok(
            lower_single_call_arg(&call_arg, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        )
    }
}

/// Allocates the UDF call argument array and marshals slot `0` (`RETURNING`) plus slots `1..=k`.
///
/// # Arguments
///
/// * `callee` - Narrowed `UdfOrFnPtrCallee`.
/// * `call` - Enclosing `HirM12FunctionCall`.
/// * `ret_slice` - Pre-allocated `(ret_buf, ret_len_v)` `RETURNING` buffer pair.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn marshal_udf_call_args<'ctx, 'b, 'e: 'b>(
    callee: UdfOrFnPtrCallee<'_>,
    call: &HirM12FunctionCall,
    ret_slice: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let total_argc = 1_usize.saturating_add(call.args.len());
    let slots_v = emit_i64(
        i64::try_from(total_argc.saturating_mul(2)).unwrap_or(2),
        block,
        prog_ctx,
        state,
        loc,
    );
    let arr_ptr = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            slots_v,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );

    let ret_ptr_word = emit_ptr_to_i64(ret_slice.0, block, prog_ctx, state, loc);
    store_udf_arg_pair(
        arr_ptr,
        0,
        (ret_ptr_word, ret_slice.1),
        block,
        prog_ctx,
        state,
        loc,
    );

    let formal_info = callee.proto_or_udf_external().and_then(|external_name| {
        let ext_orig = state.interner.resolve_original(external_name).unwrap_or("");
        let udf_key = format!("__UDF_{}", ext_orig.trim().to_ascii_uppercase());
        state.udf_param_types.get(&udf_key).cloned()
    });

    let _ignored = emit_rt_call(
        RtDispatchTarget::M13RecFrameBegin,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );

    for (idx, m12_arg) in call.args.iter().enumerate() {
        let formal_ty_opt = formal_info
            .as_ref()
            .and_then(|(tys, fmt)| tys.get(idx).and_then(Clone::clone).map(|t| (t, *fmt)));
        let words = marshal_single_udf_arg(m12_arg, formal_ty_opt, block, prog_ctx, state, loc);
        let base_slot = i64::try_from((idx + 1).saturating_mul(2)).unwrap_or(2);
        store_udf_arg_pair(arr_ptr, base_slot, words, block, prog_ctx, state, loc);
    }
    arr_ptr
}

/// Emits a dynamic or pointer-based `RtDispatchTarget::CallInvoke` call preserving `RETURN-CODE`.
///
/// # Arguments
///
/// * `caller_cstr` - NUL-terminated caller name pointer.
/// * `target_slice` - `(target_ptr, target_len_or_neg1)` callee target pair.
/// * `frame_args` - `(argc_v, arr_ptr)` frame descriptor pair.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_udf_call_invoke_rt<'ctx, 'b, 'e: 'b>(
    caller_cstr: Value<'ctx, 'b>,
    target_slice: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    frame_args: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let one_64 = emit_i64(1, block, prog_ctx, state, loc);
    let rc_slot = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            one_64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i32_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let zero_32 = emit_i32(0, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        raw,
        zero_32,
        rc_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let preserve_rc_flags = emit_i32(2, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::CallInvoke,
        &[
            caller_cstr,
            target_slice.0,
            target_slice.1,
            preserve_rc_flags,
            frame_args.0,
            frame_args.1,
            rc_slot,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
}

/// Emits direct in-module `CobolCallOp` or dynamic `CallInvoke` dispatch for a named UDF.
///
/// # Arguments
///
/// * `external_name` - External `FUNCTION-ID` name symbol.
/// * `caller_cstr` - NUL-terminated caller name pointer.
/// * `frame_args` - `(argc_v, arr_ptr)` frame descriptor pair.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn dispatch_direct_udf_callee<'ctx, 'b, 'e: 'b>(
    external_name: coblang_common::SymbolId,
    caller_cstr: Value<'ctx, 'b>,
    frame_args: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let ext_orig = state.interner.resolve_original(external_name).unwrap_or("");
    let ext_upper = ext_orig.to_ascii_uppercase();
    let udf_prog_key = format!("__UDF_{ext_upper}");
    let mut target_nul = Vec::with_capacity(ext_orig.len() + 1);
    target_nul.extend_from_slice(ext_orig.as_bytes());
    target_nul.push(0);
    let (target_cstr, _) = emit_const_slice(&target_nul, block, prog_ctx, state, loc);
    if let Some(canon_sym) = state.in_module_programs.get(&udf_prog_key).cloned() {
        let saved_rc = emit_rt_call(
            RtDispatchTarget::PushCallFrame,
            &[caller_cstr, target_cstr, frame_args.0, frame_args.1],
            block,
            prog_ctx,
            state,
            loc,
        );
        let call_op = crate::ops::unwrap_built_op(
            CobolCallOp {
                dispatch: CallDispatchKind::StaticSymbol,
                callee: &canon_sym,
                args: &[],
                exception_branches: ExceptionBranches::None,
            }
            .build(state.ctx, loc),
            loc,
        );
        let _ignored = block.append_operation(call_op);
        let one_32 = emit_i32(1, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::PopCallFrame,
            &[saved_rc, one_32],
            block,
            prog_ctx,
            state,
            loc,
        );
    } else {
        let ext_slice = emit_const_slice(ext_orig.as_bytes(), block, prog_ctx, state, loc);
        emit_udf_call_invoke_rt(
            caller_cstr,
            ext_slice,
            frame_args,
            block,
            prog_ctx,
            state,
            loc,
        );
    }
}

/// Dispatches `callee` (`UserDefined` or `FunctionPointer`) while preserving `RETURN-CODE`.
///
/// # Arguments
///
/// * `callee` - Direct or `FUNCTION-POINTER` UDF callee.
/// * `total_argc` - Total call-frame slots (`1 + call.args.len()`).
/// * `arr_ptr` - Marshalled `i64` word array pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn dispatch_udf_callee<'ctx, 'b, 'e: 'b>(
    callee: UdfOrFnPtrCallee<'_>,
    total_argc: usize,
    arr_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let caller_orig = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("MAIN");
    let mut caller_nul = Vec::with_capacity(caller_orig.len() + 1);
    caller_nul.extend_from_slice(caller_orig.as_bytes());
    caller_nul.push(0);
    let (caller_cstr, _) = emit_const_slice(&caller_nul, block, prog_ctx, state, loc);

    let saved_mod_rc = {
        let get_op = crate::ops::unwrap_built_op(CobolGetReturnCodeOp.build(state.ctx, loc), loc);
        append_val(block, get_op, prog_ctx.fallback_val)
    };
    let argc_v = emit_i64(
        i64::try_from(total_argc).unwrap_or(1),
        block,
        prog_ctx,
        state,
        loc,
    );

    match callee {
        UdfOrFnPtrCallee::FunctionPointer { ptr_place, .. } => {
            let fp_view = lower_place_view_ok(ptr_place, block, prog_ctx, state);
            let code_ptr = append_val(
                block,
                llvm::load(
                    state.ctx.raw(),
                    fp_view.ptr,
                    llvm_ptr_type(state.ctx),
                    loc,
                    llvm::LoadStoreOptions::new(),
                ),
                prog_ctx.fallback_val,
            );
            let neg1_64 = emit_i64(-1, block, prog_ctx, state, loc);
            emit_udf_call_invoke_rt(
                caller_cstr,
                (code_ptr, neg1_64),
                (argc_v, arr_ptr),
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        UdfOrFnPtrCallee::UserDefined(external_name) => {
            dispatch_direct_udf_callee(
                external_name,
                caller_cstr,
                (argc_v, arr_ptr),
                block,
                prog_ctx,
                state,
                loc,
            );
        }
    }

    let restore_op = crate::ops::unwrap_built_op(
        CobolSetReturnCodeOp { code: saved_mod_rc }.build(state.ctx, loc),
        loc,
    );
    let _ignored = block.append_operation(restore_op);
}

/// Resolves the active byte length of a UDF `RETURNING` value after dynamic ODO or `ANY LENGTH` return.
///
/// # Arguments
///
/// * `call` - Enclosing `HirM12FunctionCall`.
/// * `ret_len_v` - Static `RETURNING` buffer byte length.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn resolve_udf_final_ret_len<'ctx, 'b, 'e: 'b>(
    call: &HirM12FunctionCall,
    ret_len_v: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    if matches!(
        call.return_ty,
        HirType::Group {
            odo_presence: coblang_hir::DynamicOdoPresence::HasDynamicOdo,
            ..
        }
    ) || call
        .return_ty
        .static_byte_size_for_target(state.pointer_width)
        == 0
    {
        let raw = state.ctx.raw();
        let ptr_ty = llvm_ptr_type(state.ctx);
        let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
        let one_64 = emit_i64(1, block, prog_ctx, state, loc);
        let dyn_len_slot = append_val(
            prog_ctx.entry_block,
            llvm::alloca(
                raw,
                one_64,
                ptr_ty,
                loc,
                llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
            ),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            ret_len_v,
            dyn_len_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let sel_take_len = emit_i64(-10, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::GetCallParam,
            &[sel_take_len, dyn_len_slot],
            block,
            prog_ctx,
            state,
            loc,
        );
        append_val(
            block,
            llvm::load(
                raw,
                dyn_len_slot,
                i64_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            ret_len_v,
        )
    } else {
        ret_len_v
    }
}

/// Invokes a compiled User-Defined Function (`__UDF_<EXT_UPPER>`), passing the `RETURNING` buffer
/// at call-frame slot `0` and user arguments at slots `1..=k`, and returns `(ret_ptr, ret_len_i64)`.
///
/// # Arguments
///
/// * `callee` - Direct `HirM12Callee::UserDefined` or indirect `HirM12Callee::FunctionPointer` callee.
/// * `call` - Enclosing `HirM12FunctionCall`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if argument marshalling or callee place resolution fails.
fn eval_udf_call_raw<'ctx, 'b, 'e: 'b>(
    callee: UdfOrFnPtrCallee<'_>,
    call: &HirM12FunctionCall,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let (ret_buf, ret_len_v) = alloc_and_init_udf_return_buf(call, block, prog_ctx, state, loc);
    let arr_ptr = marshal_udf_call_args(
        callee,
        call,
        (ret_buf, ret_len_v),
        block,
        prog_ctx,
        state,
        loc,
    );
    let total_argc = 1_usize.saturating_add(call.args.len());
    dispatch_udf_callee(callee, total_argc, arr_ptr, block, prog_ctx, state, loc);

    let _ignored = emit_rt_call(
        RtDispatchTarget::M13RecFrameRestore,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );
    let final_ret_len_v = resolve_udf_final_ret_len(call, ret_len_v, block, prog_ctx, state, loc);
    _ = CmpiPredicate::Eq;

    finish_ok((ret_buf, final_ret_len_v), state)
}

/// Pushes a native `i64` SSA integer onto `rt.decimal_stack_mut()` using an 8-byte native binary descriptor.
///
/// # Arguments
///
/// * `val_i64` - Signed 64-bit integer SSA value.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_spec_slice`, `emit_rt_call` or a downstream fallible operation fails.
fn push_i64_onto_decimal_stack<'ctx, 'b, 'e: 'b>(
    val_i64: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let one_64 = emit_i64(1, block, prog_ctx, state, loc);
    let slot = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            one_64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let _ignored = block.append_operation(llvm::store(
        raw,
        val_i64,
        slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let i64_hir_ty = HirType::BinaryInt {
        byte_width: 8,
        digits: coblang_common::DigitCount::try_new(18).unwrap_or(coblang_common::DigitCount::ONE),
        scale: coblang_common::ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: coblang_hir::BinaryEndianness::Native,
        trunc: coblang_hir::TruncationPolicy::FullBinaryRange,
    };
    let spec = make_runtime_field_spec(i64_hir_ty, prog_ctx.prog.formatting);
    let (sp, sl) = emit_spec_slice(&spec, block, prog_ctx, state, loc);
    let eight = emit_i64(8, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecPushField,
        &[slot, eight, sp, sl],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Calls `coblang_rt_m12_format_display_dec` to pop the top decimal and return `(ptr, len_i64)`.
///
/// # Arguments
///
/// * `mode` - Formatting mode (`0` = canonical `MOVE` ASCII, `1` = `DISPLAY` format).
/// * `abi_code` - Intrinsic ABI code (`0` for UDFs).
/// * `ret_ty` - Declared return [`HirType`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>))` when validation, decoding, or execution fails.
fn emit_format_top_decimal<'ctx, 'b, 'e: 'b>(
    mode: i32,
    abi_code: i32,
    ret_ty: &HirType,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let (digits, scale, signed) = match *ret_ty {
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            ..
        } => (
            i32::from(digits.get()),
            i32::from(scale.get()),
            i32::from(sign != coblang_hir::NumericSignSpec::Unsigned),
        ),
        _ => (0, 0, 1),
    };
    let mode_v = emit_i32(mode, block, prog_ctx, state, loc);
    let code_v = emit_i32(abi_code, block, prog_ctx, state, loc);
    let dig_v = emit_i32(digits, block, prog_ctx, state, loc);
    let scl_v = emit_i32(scale, block, prog_ctx, state, loc);
    let sgn_v = emit_i32(signed, block, prog_ctx, state, loc);
    let comma_v = emit_i32(
        i32::from(prog_ctx.prog.formatting.decimal_char == b','),
        block,
        prog_ctx,
        state,
        loc,
    );
    let (out_ptr_slot, out_len_slot) = alloc_ptr_len_slots(prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M12FormatDisplayDec,
        &[
            mode_v,
            code_v,
            dig_v,
            scl_v,
            sgn_v,
            comma_v,
            out_ptr_slot,
            out_len_slot,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let p = append_val(
        block,
        llvm::load(
            raw,
            out_ptr_slot,
            ptr_ty,
            loc,
            llvm::LoadStoreOptions::new(),
        ),
        prog_ctx.fallback_val,
    );
    let l = append_val(
        block,
        llvm::load(
            raw,
            out_len_slot,
            i64_ty,
            loc,
            llvm::LoadStoreOptions::new(),
        ),
        prog_ctx.fallback_val,
    );
    finish_ok((p, l), state)
}

/// Allocates `(out_ptr_slot, out_len_slot)` in `prog_ctx.entry_block`.
///
/// # Arguments
///
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn alloc_ptr_len_slots<'ctx, 'e>(
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'e>, Value<'ctx, 'e>) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let one_64 = emit_i64(1, prog_ctx.entry_block, prog_ctx, state, loc);
    let p_slot = append_val(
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
    let l_slot = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            one_64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );
    (p_slot, l_slot)
}

/// Loads `(ptr, len_i64)` from `(out_ptr_slot, out_len_slot)` allocated by `alloc_ptr_len_slots`.
///
/// # Arguments
///
/// * `slots` - `(out_ptr_slot, out_len_slot)` stack slot pointers.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn load_ptr_len_slots<'ctx, 'b, 'v: 'b, 'e: 'b>(
    slots: (Value<'ctx, 'v>, Value<'ctx, 'v>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let p = append_val(
        block,
        llvm::load(raw, slots.0, ptr_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let l = append_val(
        block,
        llvm::load(raw, slots.1, i64_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    (p, l)
}

/// Maps `HirM12Callee` to its positive (`1..=116`) or negative (`-1..-5`) C-ABI integer code.
///
/// # Arguments
///
/// * `callee` - Target [`HirM12Callee`].
#[must_use]
const fn intrinsic_abi_code(callee: &HirM12Callee) -> i32 {
    match callee {
        HirM12Callee::Intrinsic { abi_code } => *abi_code as i32,
        HirM12Callee::ExtIntrinsic(HirExtIntrinsic::ContentLength) => -1,
        HirM12Callee::ExtIntrinsic(HirExtIntrinsic::NumericDecimalPoint) => -2,
        HirM12Callee::ExtIntrinsic(HirExtIntrinsic::NumericThousandsSeparator) => -3,
        HirM12Callee::ExtIntrinsic(HirExtIntrinsic::MonetaryDecimalPoint) => -4,
        HirM12Callee::ExtIntrinsic(HirExtIntrinsic::MonetaryThousandsSeparator)
        | HirM12Callee::UserDefined { .. }
        | HirM12Callee::FunctionPointer { .. } => -5,
    }
}

/// Returns `true` when `expr` evaluates to a numeric value for intrinsic argument staging.
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
#[must_use]
fn is_numeric_m12_expr(expr: &HirExpr) -> bool {
    matches!(
        expr,
        HirExpr::Neg(_)
            | HirExpr::Binary { .. }
            | HirExpr::LengthOf(_)
            | HirExpr::Const {
                value: coblang_hir::HirConstValue::Decimal { .. }
                    | coblang_hir::HirConstValue::Float(_)
                    | coblang_hir::HirConstValue::Figurative(coblang_hir::HirFigurative::Zero),
                ..
            }
    ) || matches!(
        expr,
        HirExpr::Place(pl)
            if matches!(pl.effective_ty.category(), DataCategory::Numeric | DataCategory::Index)
    ) || matches!(
        expr,
        HirExpr::M12Call(c)
            if matches!(c.return_ty.category(), DataCategory::Numeric | DataCategory::Index)
    ) || matches!(
        expr,
        HirExpr::M20(m)
            if matches!(
                m.as_ref(),
                coblang_hir::HirM20Expr::OoInlineInvoke(inv)
                    if matches!(inv.return_ty.category(), DataCategory::Numeric | DataCategory::Index)
            )
    )
}

/// Maps storage-backed `HirType` to the `cat_code` expected by `coblang_rt_m12_push_bytes_arg`.
///
/// # Arguments
///
/// * `ty` - Element [`HirType`].
#[must_use]
fn bytes_cat_code(ty: &HirType) -> i32 {
    match ty {
        HirType::National { .. } | HirType::NationalEdited { .. } => 4,
        HirType::Utf8Chars { max_chars, .. } => {
            if let Ok(mc) = i32::try_from(*max_chars)
                && mc > 0
            {
                -mc
            } else {
                2
            }
        }
        HirType::Utf8 { .. } => 2,
        _ => 0,
    }
}

/// Infers `bytes_cat_code` for an arbitrary byte-producing `HirExpr`.
///
/// # Arguments
///
/// * `expr` - Byte-producing [`HirExpr`].
#[must_use]
fn expr_bytes_cat_code(expr: &HirExpr) -> i32 {
    match expr {
        HirExpr::Place(pl) => bytes_cat_code(&pl.effective_ty),
        HirExpr::M12Call(c) => match c.return_ty {
            HirType::National { .. } | HirType::NationalEdited { .. } => 1,
            HirType::Utf8 { .. } | HirType::Utf8Chars { .. } => 2,
            _ => 0,
        },
        HirExpr::Const {
            value: coblang_hir::HirConstValue::NationalBytes(_),
            ..
        } => 1,
        _ => 0,
    }
}
