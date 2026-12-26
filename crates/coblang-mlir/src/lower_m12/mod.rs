//! Milestone M12 (~120 ISO/`GnuCOBOL`/`gcobol` intrinsics, `ALL` table-slice expansion,
//! `MODULE-*` call-stack tracking, `FUNCTION-ID` User-Defined Function invocation, and
//! function-result reference modification) HIR-to-`cobol` MLIR lowering.

#![forbid(unsafe_code)]

/// Submodule `intrinsic_frames` of `lower_m12`.
mod intrinsic_frames;
/// Submodule `udf_dispatch` of `lower_m12`.
mod udf_dispatch;

use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, emit_const_slice, emit_i32, emit_rt_call, emit_spec_slice,
    finish_ok, keep_ok, keep_unit,
};
use crate::ops::RtDispatchTarget;
use crate::storage_init::make_runtime_field_spec;
use coblang_common::Result;
use coblang_hir::{
    DataCategory, HirInternalCharset, HirM12Arg, HirM12Callee, HirM12FunctionCall, HirPlace,
    HirRefMod, HirSliceBound, HirType,
};
use coblang_intrinsics::IntrinsicId;
use coblang_rt_core::field_ops::RuntimeMoveSourceKind;
use melior::ir::{Block, Location, Value};

use self::intrinsic_frames::{
    apply_m12_refmod, as_udf_or_fn_ptr, collect_nested_program_names,
    eval_intrinsic_bytes_with_refmod, pre_eval_udf_for_display, stage_intrinsic_frame,
};
use self::udf_dispatch::{emit_format_top_decimal, eval_udf_call_raw, intrinsic_abi_code};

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
