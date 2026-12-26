//! Cohesive `arg_marshaling` submodule for `lower_m11`.

use super::call_resolution::{
    fixup_m11_any_len_move_op, fixup_m11_rt_dispatch_op, fixup_m11_stop_run_op,
    insert_any_len_runtime_size, insert_dynamic_byte_fill_loop, op_operand_or,
};
use super::cancel_and_chain::{emit_post_call_branches, store_call_returning};
use super::{
    ByValCopyMode, FdX91BridgeCommon, FixupSpecPair, InModuleCallResolution, ModuleM11UnitRules,
    RawExplicitAttrTuple, emit_entry_seed_alloca, emit_ptr_to_i64, lower_single_call_arg,
};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, const_to_display_bytes, emit_const_slice,
    emit_i32, emit_i64, emit_rt_call, emit_storage_ptr, expr_span, finish_ok, keep_ok, keep_unit,
    lower_place_view_ok, lower_stmt_ok, unimpl,
};
use crate::ops::{
    CallDispatchKind, CobolCallOp, CobolGetReturnCodeOp, CobolSetReturnCodeOp, ExceptionBranches,
    RtDispatchTarget, llvm_ptr_type,
};
use coblang_common::{DataItemId, FeatureTag, Result, SourceSpan};
use coblang_hir::{
    BinaryEndianness, HirCallArg, HirCallReturning, HirCallSpec, HirConstValue, HirExpr, HirPlace,
    HirStorageSection, HirType, Signedness, TruncationPolicy,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm};
use melior::ir::attribute::{IntegerAttribute, TypeAttribute};
use melior::ir::block::BlockLike;
use melior::ir::operation::OperationLike;
use melior::ir::r#type::{IntegerType, Type};
use melior::ir::{Block, Location, OperationRef, Value, ValueLike};

/// Applies M11 post-lowering fixup right after `op` inside `cur_blk` when matched.
///
/// # Arguments
///
/// * `cur_blk` - Enclosing block.
/// * `op` - Inspected immutable `OperationRef`.
/// * `tables` - `(any_len_ssa_ptrs, pointer_ssa_ptrs, narg_ssa_ptrs)` lookup tables.
/// * `spec_infos` - `(narg_spec_info, alpha_spec_info)`.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `build`, `insert_any_len_runtime_size` or a downstream fallible operation fails.
pub(super) fn apply_single_op_m11_fixup<'ctx, 'b, 'e: 'b>(
    cur_blk: &'b Block<'ctx>,
    op: OperationRef<'ctx, 'b>,
    tables: (
        &std::collections::BTreeMap<usize, u32>,
        &std::collections::BTreeSet<usize>,
        &std::collections::BTreeSet<usize>,
    ),
    spec_infos: FixupSpecPair<'_>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let already_patched = !state.m11_rules.borrow_mut().patched_ops.mark_if_new(&op);
    if already_patched {
        return Ok(());
    }
    let any_map = tables.0;
    let fb_v = prog_ctx.fallback_val;
    let name_id = op.name();
    let op_name = name_id.as_string_ref().as_str().unwrap_or("");
    let mut cursor = op;
    if op_name == "cobol.stop_run" {
        fixup_m11_stop_run_op(cur_blk, op, prog_ctx, state, loc);
        return Ok(());
    }
    if op_name == "cobol.rt_dispatch" {
        fixup_m11_rt_dispatch_op(cur_blk, op, tables, spec_infos, prog_ctx, state, loc);
    } else if op_name == "cobol.init"
        && let dst_v = op_operand_or(op, 0, fb_v)
        && let Some(&slot_idx) = any_map.get(&(dst_v.to_raw().ptr as usize))
    {
        let fb = op
            .attribute("fill_byte")
            .ok()
            .and_then(|a| IntegerAttribute::try_from(a).ok())
            .and_then(|ia| u8::try_from(ia.value()).ok())
            .unwrap_or(b' ');
        let dyn_len = keep_ok(
            insert_any_len_runtime_size(slot_idx, cur_blk, &mut cursor, prog_ctx, state, loc),
            prog_ctx.fallback_val,
            state,
        );
        keep_unit(
            insert_dynamic_byte_fill_loop(
                (dst_v, dyn_len),
                fb,
                cur_blk,
                &mut cursor,
                prog_ctx,
                state,
                loc,
            ),
            state,
        );
    } else if op_name == "cobol.move" {
        fixup_m11_any_len_move_op(cur_blk, op, any_map, prog_ctx, state, loc);
    }
    finish_ok((), state)
}

/// Lowers `IF param IS OMITTED` by testing whether the `LINKAGE` root's indirect base-pointer slot is `NULL`.
///
/// # Arguments
///
/// * `item` - Tested `LINKAGE` `DataItemId`.
/// * `span` - Condition span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `item` has no indirect base-pointer slot.
pub(crate) fn lower_m11_omitted_condition<'ctx, 'b, 'e: 'b>(
    item: DataItemId,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let loc = state.loc_or_unknown(span);
    let Some(Some(item_loc)) = prog_ctx.storage.items.get(item.as_u32() as usize) else {
        return Err(unimpl(
            FeatureTag::FeatureCallSubprog,
            "unresolved IS OMITTED item",
            state.source_map,
            span,
        ));
    };
    let slot_ptr = emit_storage_ptr(
        &item_loc.root_storage_sym,
        0,
        8,
        block,
        prog_ctx,
        state,
        loc,
    );
    let ptr_ty = llvm_ptr_type(state.ctx);
    let base_ptr = append_val(
        block,
        llvm::load(
            state.ctx.raw(),
            slot_ptr,
            ptr_ty,
            loc,
            llvm::LoadStoreOptions::new(),
        ),
        prog_ctx.fallback_val,
    );
    let addr = emit_ptr_to_i64(base_ptr, block, prog_ctx, state, loc);
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    finish_ok(
        append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, addr, z64, loc),
            prog_ctx.fallback_val,
        ),
        state,
    )
}

/// Lowers `HirStmt::Cancel` (`CANCEL target ...`) into `@coblang_rt_cancel_by_slice`.
///
/// # Arguments
///
/// * `targets` - Cancelled module expressions.
/// * `span` - Statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if target operand lowering fails.
pub(crate) fn lower_m11_cancel_stmt<'ctx, 'b, 'e: 'b>(
    targets: &[HirExpr],
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    for tgt in targets {
        let (ptr, len) = match tgt {
            HirExpr::Const { value, .. } => {
                let bytes = const_to_display_bytes(value, state.interner);
                emit_const_slice(&bytes, block, prog_ctx, state, loc)
            }
            HirExpr::Place(pl) => {
                let v = lower_place_view_ok(pl, block, prog_ctx, state);
                (v.ptr, v.len_i64)
            }
            other => {
                return Err(unimpl(
                    FeatureTag::FeatureCallSubprog,
                    "unsupported CANCEL operand",
                    state.source_map,
                    expr_span(other),
                ));
            }
        };
        let (file_path, line_no) =
            crate::lower_from_hir::resolve_span_or_unknown(span, state.source_map);
        let mut loc_nul = format!("{file_path}:{line_no}").into_bytes();
        loc_nul.push(0);
        let (loc_ptr, _) = emit_const_slice(&loc_nul, block, prog_ctx, state, loc);
        let sel_loc = emit_i64(-4, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::GetCallParam,
            &[sel_loc, loc_ptr],
            block,
            prog_ctx,
            state,
            loc,
        );
        let _ignored = emit_rt_call(
            RtDispatchTarget::CancelBySlice,
            &<[_; 2]>::from((ptr, len)),
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Lowers `HirStmt::Call` (`HirCallSpec`) supporting static/dynamic/pointer callees, `BY REFERENCE`,
/// `BY CONTENT`, `BY VALUE`, `OMITTED`, `RETURNING`, and `ON EXCEPTION` / `NOT ON EXCEPTION`.
///
/// # Arguments
///
/// * `spec` - Resolved [`HirCallSpec`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if argument or handler lowering fails.
pub(crate) fn lower_m11_call_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirCallSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let caller_orig = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("MAIN");
    let caller_tag = if prog_ctx.has_ec_tracking {
        let (file_path, line_no) =
            crate::lower_from_hir::resolve_span_or_unknown(spec.span, state.source_map);
        format!(
            "{caller_orig}\t{file_path}:{line_no}\t{}",
            prog_ctx.active_proc_label.as_deref().unwrap_or("")
        )
    } else {
        caller_orig.to_owned()
    };
    let mut caller_nul = Vec::with_capacity(caller_tag.len() + 1);
    caller_nul.extend_from_slice(caller_tag.as_bytes());
    caller_nul.push(0);
    let (caller_cstr, _) = emit_const_slice(&caller_nul, block, prog_ctx, state, loc);

    let (argc_v, meta_ptr) = pack_call_arguments(&spec.args, block, prog_ctx, state, loc)?;
    let preserve_rc = i32::from(!matches!(
        spec.returning,
        HirCallReturning::ImplicitReturnCode
    ));
    let has_on_exc = i32::from(!spec.on_exception.is_empty());

    // Static in-module COBOL subprogram fast path (enforces nested `COMMON` visibility & guards).
    let ext_only_flag =
        match resolve_in_module_callee(&spec.callee, has_on_exc != 0, prog_ctx, state) {
            InModuleCallResolution::StaticVisible(canon_sym, target_orig) => {
                return lower_static_in_module_call(
                    spec,
                    (&canon_sym, &target_orig),
                    (caller_cstr, argc_v, meta_ptr, preserve_rc),
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
            }
            InModuleCallResolution::HiddenContained => 4_i32,
            InModuleCallResolution::DynamicDispatch => 0_i32,
        };

    let (target_ptr, mode_i64) =
        lower_dynamic_call_target(&spec.callee, block, prog_ctx, state, loc)?;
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
    let z32 = emit_i32(0, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        raw,
        z32,
        rc_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let flags_v = emit_i32(
        has_on_exc | (preserve_rc << 1) | ext_only_flag,
        block,
        prog_ctx,
        state,
        loc,
    );
    if prog_ctx.has_ec_tracking {
        crate::lower_m13::emit_arm_stmt_location("CALL", spec.span, block, prog_ctx, state, loc);
    }
    let status = emit_rt_call(
        RtDispatchTarget::CallInvoke,
        &[
            caller_cstr,
            target_ptr,
            mode_i64,
            flags_v,
            argc_v,
            meta_ptr,
            rc_slot,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    let callee_rc = append_val(
        block,
        llvm::load(raw, rc_slot, i32_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    emit_post_call_branches(spec, status, callee_rc, block, prog_ctx, state, loc)
}

/// Lowers an in-module static COBOL subprogram `CALL` wrapped with `PushCallFrame` / `PopCallFrame`.
///
/// # Arguments
///
/// * `spec` - [`HirCallSpec`].
/// * `target_pair` - `(canonical_symbol, original_program_name)` of callee.
/// * `frame_ops` - `(caller_cstr, argc_v, meta_ptr, preserve_rc)` operands.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `build`, `emit_const_slice` or a downstream fallible operation fails.
pub(super) fn lower_static_in_module_call<'ctx, 'b, 'e: 'b>(
    spec: &HirCallSpec,
    target_pair: (&str, &str),
    frame_ops: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>, i32),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (canon_sym, target_orig) = target_pair;
    let (caller_cstr, argc_v, meta_ptr, preserve_rc) = frame_ops;
    let saved_mod_rc = if matches!(spec.returning, HirCallReturning::ImplicitReturnCode) {
        None
    } else {
        let get_op = crate::ops::unwrap_built_op(CobolGetReturnCodeOp.build(state.ctx, loc), loc);
        Some(append_val(block, get_op, prog_ctx.fallback_val))
    };
    let mut target_nul = Vec::with_capacity(target_orig.len() + 1);
    target_nul.extend_from_slice(target_orig.as_bytes());
    target_nul.push(0);
    let (target_cstr, _) = emit_const_slice(&target_nul, block, prog_ctx, state, loc);
    let saved_rc = emit_rt_call(
        RtDispatchTarget::PushCallFrame,
        &[caller_cstr, target_cstr, argc_v, meta_ptr],
        block,
        prog_ctx,
        state,
        loc,
    );
    let call_op = crate::ops::unwrap_built_op(
        CobolCallOp {
            dispatch: CallDispatchKind::StaticSymbol,
            callee: canon_sym,
            args: &[],
            exception_branches: ExceptionBranches::None,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = block.append_operation(call_op);
    let pres_v = emit_i32(preserve_rc, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::PopCallFrame,
        &[saved_rc, pres_v],
        block,
        prog_ctx,
        state,
        loc,
    );
    let get_after = crate::ops::unwrap_built_op(CobolGetReturnCodeOp.build(state.ctx, loc), loc);
    let callee_rc = append_val(block, get_after, prog_ctx.fallback_val);
    if let Some(prev_rc) = saved_mod_rc {
        let restore_op = crate::ops::unwrap_built_op(
            CobolSetReturnCodeOp { code: prev_rc }.build(state.ctx, loc),
            loc,
        );
        let _ignored = block.append_operation(restore_op);
    }
    keep_unit(
        store_call_returning(&spec.returning, callee_rc, block, prog_ctx, state, loc),
        state,
    );
    for st in &spec.not_on_exception {
        lower_stmt_ok(st, block, prog_ctx, state);
    }
    finish_ok((), state)
}

/// Checks whether `anc` is a strict ancestor of `desc` in `contained`.
///
/// # Arguments
///
/// * `contained` - `child_canon -> (parent_canon, is_common)` map.
/// * `anc` - Candidate ancestor symbol.
/// * `desc` - Candidate descendant symbol.
#[must_use]
pub(super) fn is_contained_ancestor(
    contained: &std::collections::BTreeMap<String, (String, bool)>,
    anc: &str,
    desc: &str,
) -> bool {
    let mut cur = desc;
    while let Some((parent, _)) = contained.get(cur) {
        if parent == anc {
            return true;
        }
        cur = parent.as_str();
    }
    false
}

/// Checks whether `target_canon` is callable from `caller_sym` under ISO COBOL containment rules.
///
/// # Arguments
///
/// * `rules` - Unit containment rules.
/// * `state` - Module lowering state.
/// * `caller_sym` - Caller canonical symbol.
/// * `target_canon` - Candidate callee canonical symbol.
#[must_use]
pub(super) fn is_in_module_target_callable(
    rules: &ModuleM11UnitRules,
    state: &ModuleLowerState<'_, '_>,
    caller_sym: &str,
    target_canon: &str,
) -> bool {
    let Some((parent_sym, is_comm)) = rules.contained.get(target_canon) else {
        return true;
    };
    if caller_sym == parent_sym.as_str() {
        let is_alt_entry = state
            .alt_entry_symbols
            .values()
            .any(|(alt_c, _)| alt_c == target_canon);
        return !is_alt_entry;
    }
    *is_comm
        && caller_sym != target_canon
        && is_contained_ancestor(&rules.contained, parent_sym, caller_sym)
        && !is_contained_ancestor(&rules.contained, target_canon, caller_sym)
}

/// Resolves whether `callee` is a string literal naming a visible or hidden in-module subprogram.
///
/// # Arguments
///
/// * `callee` - Callee [`HirExpr`].
/// * `has_on_exc` - Whether `CALL` specifies `ON EXCEPTION`.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
pub(crate) fn resolve_in_module_callee(
    callee: &HirExpr,
    has_on_exc: bool,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    state: &ModuleLowerState<'_, '_>,
) -> InModuleCallResolution {
    let HirExpr::Const {
        value: HirConstValue::Bytes(raw_b),
        ..
    } = callee
    else {
        return InModuleCallResolution::DynamicDispatch;
    };
    let orig = String::from_utf8_lossy(raw_b).trim().to_owned();
    if orig.is_empty() {
        return InModuleCallResolution::DynamicDispatch;
    }
    let upper = orig.to_ascii_uppercase();
    let caller_sym = prog_ctx.canon_sym.as_str();
    let rules = state.m11_rules.borrow();

    let mut matched_hidden = false;
    for exact_case in [true, false] {
        for (_, cand_name, cand_canon, cand_rec) in &rules.scoped_names {
            let name_matches = if exact_case {
                cand_name == &orig
            } else {
                cand_name.eq_ignore_ascii_case(&orig)
            };
            if !name_matches {
                continue;
            }
            if cand_canon == caller_sym && !*cand_rec {
                continue;
            }
            if is_in_module_target_callable(&rules, state, caller_sym, cand_canon) {
                if rules.guarded_targets.contains(cand_canon)
                    || (!rules.contained.contains_key(cand_canon) && has_on_exc)
                {
                    return InModuleCallResolution::DynamicDispatch;
                }
                return InModuleCallResolution::StaticVisible(cand_canon.clone(), orig);
            }
            matched_hidden = true;
        }
    }

    if let Some(canon) = prog_ctx
        .local_children
        .get(&upper)
        .or_else(|| state.in_module_programs.get(&upper))
    {
        if is_in_module_target_callable(&rules, state, caller_sym, canon) {
            if !rules.guarded_targets.contains(canon)
                && (rules.contained.contains_key(canon) || !has_on_exc)
            {
                return InModuleCallResolution::StaticVisible(canon.clone(), orig);
            }
            return InModuleCallResolution::DynamicDispatch;
        }
        matched_hidden = true;
    }

    if matched_hidden {
        InModuleCallResolution::HiddenContained
    } else {
        InModuleCallResolution::DynamicDispatch
    }
}

/// Lowers a dynamic literal, alphanumeric identifier, or `PROGRAM-POINTER` callee into `(target_ptr, mode_i64)`.
///
/// # Arguments
///
/// * `callee` - Callee [`HirExpr`].
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>))` when validation, decoding, or execution fails.
pub(crate) fn lower_dynamic_call_target<'ctx, 'b, 'e: 'b>(
    callee: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    match callee {
        HirExpr::Const { value, .. } => {
            let bytes = const_to_display_bytes(value, state.interner);
            Ok(emit_const_slice(&bytes, block, prog_ctx, state, loc))
        }
        HirExpr::Place(pl) => {
            let v = lower_place_view_ok(pl, block, prog_ctx, state);
            if matches!(v.spec.desc.ty, HirType::ProgramPointer | HirType::Pointer) {
                let raw = state.ctx.raw();
                let ptr_ty = llvm_ptr_type(state.ctx);
                let code_ptr = append_val(
                    block,
                    llvm::load(raw, v.ptr, ptr_ty, loc, llvm::LoadStoreOptions::new()),
                    prog_ctx.fallback_val,
                );
                let neg1 = emit_i64(-1, block, prog_ctx, state, loc);
                Ok((code_ptr, neg1))
            } else {
                finish_ok((v.ptr, v.len_i64), state)
            }
        }
        other => Err(unimpl(
            FeatureTag::FeatureCallSubprog,
            "unsupported CALL target expression",
            state.source_map,
            expr_span(other),
        )),
    }
}

/// Packs `args` into a stack `[2 * argc x i64]` array `[ptr_0, meta_0, ...]`, returning `(argc_i64, array_ptr)`.
///
/// # Arguments
///
/// * `args` - Ordered [`HirCallArg`] slice.
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>))` when validation, decoding, or execution fails.
pub(super) fn pack_call_arguments<'ctx, 'b, 'e: 'b>(
    args: &[HirCallArg],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    if args.is_empty() {
        let z = emit_i64(0, block, prog_ctx, state, loc);
        let null_p = append_val(block, llvm::zero(ptr_ty, loc), prog_ctx.fallback_val);
        return Ok((z, null_p));
    }
    let argc_i64 = i64::try_from(args.len()).unwrap_or(0);
    let arr_ptr = emit_entry_seed_alloca(argc_i64.saturating_mul(2), i64_ty, prog_ctx, state, loc);
    for (idx, arg) in args.iter().enumerate() {
        let (pw, mw) = lower_single_call_arg(arg, block, prog_ctx, state, loc)?;
        let base_slot = i64::try_from(idx.saturating_mul(2)).unwrap_or(0);
        let idx0 = emit_i64(base_slot, block, prog_ctx, state, loc);
        let idx1 = emit_i64(base_slot + 1, block, prog_ctx, state, loc);
        let p0 = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, arr_ptr, &[idx0], i64_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
        let p1 = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, arr_ptr, &[idx1], i64_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
        let _ignored =
            block.append_operation(llvm::store(raw, pw, p0, loc, llvm::LoadStoreOptions::new()));
        let _ignored =
            block.append_operation(llvm::store(raw, mw, p1, loc, llvm::LoadStoreOptions::new()));
    }
    let argc_v = emit_i64(argc_i64, block, prog_ctx, state, loc);
    finish_ok((argc_v, arr_ptr), state)
}

/// Extracts [`RawExplicitAttrTuple`] from `ty` for [`pack_explicit_attr_hi_bits`].
///
/// # Arguments
///
/// * `ty` - Parameter [`HirType`].
#[must_use]
pub(super) fn classify_explicit_attr_fields(ty: &HirType) -> RawExplicitAttrTuple {
    use coblang_hir::JustifiedSpec;

    match ty {
        HirType::Alphanumeric { justified, .. } | HirType::Alphabetic { justified, .. } => (
            0x21,
            0,
            0,
            false,
            false,
            false,
            *justified == JustifiedSpec::Right,
            false,
            false,
        ),
        HirType::National { justified, .. } => (
            0x40,
            0,
            0,
            false,
            false,
            false,
            *justified == JustifiedSpec::Right,
            false,
            false,
        ),
        other => classify_numeric_explicit_attr(other),
    }
}

/// Extracts [`RawExplicitAttrTuple`] for numeric and edited [`HirType`] variants.
///
/// # Arguments
///
/// * `ty` - Numeric or fallback [`HirType`].
#[must_use]
pub(super) fn classify_numeric_explicit_attr(ty: &HirType) -> RawExplicitAttrTuple {
    use coblang_hir::NumericSignSpec;

    match ty {
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            ..
        } => (
            0x10,
            digits.get().min(63),
            scale.get(),
            *sign != NumericSignSpec::Unsigned,
            matches!(
                sign,
                NumericSignSpec::SeparateLeading | NumericSignSpec::SeparateTrailing
            ),
            matches!(
                sign,
                NumericSignSpec::EmbeddedLeading | NumericSignSpec::SeparateLeading
            ),
            false,
            false,
            false,
        ),
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            ..
        } => (
            0x12,
            digits.get().min(63),
            scale.get(),
            *sign == Signedness::Signed,
            false,
            false,
            false,
            false,
            false,
        ),
        HirType::BinaryInt {
            digits,
            scale,
            sign,
            endian,
            trunc,
            ..
        } => (
            0x11,
            digits.get().min(63),
            scale.get(),
            *sign == Signedness::Signed,
            false,
            false,
            false,
            *endian == BinaryEndianness::BigEndian,
            *trunc == TruncationPolicy::FullBinaryRange,
        ),
        HirType::NumericEdited {
            digits,
            scale,
            sign_capability,
            ..
        } => (
            0x24,
            digits.get().min(63),
            scale.get(),
            *sign_capability == Signedness::Signed,
            false,
            false,
            false,
            false,
            false,
        ),
        HirType::FloatBinary { width } => {
            let code = match width {
                coblang_hir::FloatBinaryWidth::Bits32 => 0x13,
                coblang_hir::FloatBinaryWidth::Bits64 => 0x14,
                coblang_hir::FloatBinaryWidth::Bits128 => 0x15,
            };
            (code, 0, 0, true, false, false, false, false, false)
        }
        _ => (0x21, 0, 0, false, false, false, false, false, false),
    }
}

/// Packs upper 32 attribute bits (`META_EXPLICIT_ATTR_BIT`) for [`HirType`] and `const_kind`.
///
/// # Arguments
///
/// * `ty` - Parameter [`HirType`].
/// * `is_group_item` - Whether the source place is a group item (`!children.is_empty()`).
/// * `const_kind` - `0` = `BY REFERENCE`, `1` = `LITERAL`, `2` = `BY VALUE`, `3` = `BY CONTENT`.
/// * `by_val_mode` - Whether `BY VALUE` passes a temporary copy buffer pointer in `pw`.
#[must_use]
pub(super) fn pack_explicit_attr_hi_bits(
    ty: &HirType,
    is_group_item: bool,
    const_kind: u8,
    by_val_mode: ByValCopyMode,
) -> u64 {
    let by_val_copy_ptr = matches!(by_val_mode, ByValCopyMode::CopyBufferPtr);
    let (mut ftype, digits, scale, signed, sep_sign, lead_sign, just, be, real_bin) =
        classify_explicit_attr_fields(ty);
    if is_group_item {
        ftype = 0x01;
    }
    let biased_scale: u64 = if scale == 0 {
        0
    } else {
        u64::try_from((scale + 64).clamp(1, 127)).unwrap_or(0)
    };
    let mut hi: u64 = 1_u64 << 63;
    hi |= u64::from(ftype) << 32;
    hi |= u64::from(digits & 0x3F) << 40;
    hi |= (biased_scale & 0x7F) << 46;
    hi |= u64::from(const_kind & 0x07) << 53;
    for (flag, bit) in [
        (be, 56_u32),
        (by_val_copy_ptr, 57),
        (signed, 58),
        (sep_sign, 59),
        (lead_sign, 60),
        (just, 61),
        (real_bin, 62),
    ] {
        if flag {
            hi |= 1_u64 << bit;
        }
    }
    hi
}

/// Combines dynamic `len_i64` (`low 32 bits`) with `hi_bits` (`upper 32 bits`) into an `i64` metadata word.
///
/// # Arguments
///
/// * `len_i64` - Dynamic or static parameter byte length (`i64`).
/// * `hi_bits` - Packed upper 32 attribute bits (`META_EXPLICIT_ATTR_BIT`).
/// * `block` - Target block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn combine_meta_len_and_hi<'ctx, 'b, 'e: 'b>(
    len_i64: Value<'ctx, 'b>,
    hi_bits: u64,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let mask_lo = emit_i64(0xFFFF_FFFF, block, prog_ctx, state, loc);
    let masked_len = append_val(
        block,
        arith::andi(len_i64, mask_lo, loc),
        prog_ctx.fallback_val,
    );
    let hi_val = emit_i64(hi_bits.cast_signed(), block, prog_ctx, state, loc);
    append_val(
        block,
        arith::ori(masked_len, hi_val, loc),
        prog_ctx.fallback_val,
    )
}

/// Returns `true` when `pl` references a group data item (`!children.is_empty()`).
///
/// # Arguments
///
/// * `pl` - Candidate [`HirPlace`].
/// * `prog_ctx` - Program lowering context.
#[must_use]
pub(super) fn is_group_place(pl: &HirPlace, prog_ctx: &ProgramLowerCtx<'_, '_, '_>) -> bool {
    prog_ctx
        .prog
        .data_items
        .get(pl.item.as_u32() as usize)
        .is_some_and(|it| !it.children.is_empty())
}

/// Returns `true` when `item_id` or any descendant group member has an `OCCURS DEPENDING ON` clause.
///
/// # Arguments
///
/// * `item_id` - Root or group [`DataItemId`].
/// * `items` - Program data-item arena.
#[must_use]
pub(crate) fn place_has_dynamic_odo(
    item_id: DataItemId,
    items: &[coblang_hir::HirDataItem],
) -> bool {
    let Some(it) = items.get(item_id.as_u32() as usize) else {
        return false;
    };
    if matches!(
        it.ty,
        HirType::Group {
            odo_presence: coblang_hir::DynamicOdoPresence::HasDynamicOdo,
            ..
        }
    ) {
        return true;
    }
    it.children.iter().any(|&cid| {
        items.get(cid.as_u32() as usize).is_some_and(|ch| {
            ch.dimensions.iter().any(|d| d.depending_on.is_some())
                || place_has_dynamic_odo(cid, items)
        })
    })
}

/// Determines whether `prog_ctx` uses big-endian `USAGE BINARY` (`COMP` / `COMP-4`) storage.
///
/// # Arguments
///
/// * `prog_ctx` - Program lowering context.
#[must_use]
pub(super) fn prog_uses_big_endian_binary(prog_ctx: &ProgramLowerCtx<'_, '_, '_>) -> bool {
    for it in &prog_ctx.prog.data_items {
        if it.section != HirStorageSection::SpecialRegister
            && let HirType::BinaryInt { endian, trunc, .. } = it.ty
            && trunc != TruncationPolicy::FullBinaryRange
        {
            return endian == BinaryEndianness::BigEndian;
        }
    }
    true
}

/// Parses the unscaled integer mantissa and digit count of an interned `HirConstValue::Decimal`.
///
/// # Arguments
///
/// * `text_sym` - Interned decimal literal text [`coblang_common::SymbolId`].
/// * `state` - Module lowering state.
#[must_use]
pub(super) fn parse_decimal_const_mantissa(
    text_sym: coblang_common::SymbolId,
    state: &ModuleLowerState<'_, '_>,
) -> (i128, u8, bool) {
    let raw = state
        .interner
        .resolve_original(text_sym)
        .unwrap_or("0")
        .trim();
    let is_neg = raw.starts_with('-');
    let mut digits_only = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_digit() {
            digits_only.push(ch);
        }
    }
    let trimmed_digits = digits_only.trim_start_matches('0');
    let mag_digits = if trimmed_digits.is_empty() {
        1_u8
    } else {
        u8::try_from(trimmed_digits.len().clamp(1, 38)).unwrap_or(9)
    };
    let abs_val = digits_only.parse::<i128>().unwrap_or(0);
    let signed_val = if is_neg { -abs_val } else { abs_val };
    (signed_val, mag_digits, is_neg)
}

/// Materializes a target-sized `CobField` (`12` bytes on `ILP32`, `24` bytes on `LP64`) on the entry stack frame.
///
/// # Arguments
///
/// * `size_v` - `i64` byte size word.
/// * `data_ptr` - `!llvm.ptr` data buffer pointer.
/// * `attr_ptr` - `!llvm.ptr` `CobFieldAttr` pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_stack_cob_field<'ctx, 'b, 'e: 'b>(
    size_v: Value<'ctx, 'b>,
    data_ptr: Value<'ctx, 'b>,
    attr_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'e> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let words64 = [
        size_v,
        emit_ptr_to_i64(data_ptr, block, prog_ctx, state, loc),
        emit_ptr_to_i64(attr_ptr, block, prog_ctx, state, loc),
    ];
    if state.pointer_width == coblang_common::PointerByteWidth::Bytes4 {
        let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
        let fld_ptr = emit_entry_seed_alloca(3, i32_ty, prog_ctx, state, loc);
        for (idx, w64) in words64.into_iter().enumerate() {
            let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
            let w32 = append_val(
                block,
                arith::trunci(w64, i32_ty, loc),
                prog_ctx.fallback_val,
            );
            let slot = append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, fld_ptr, &[idx_v], i32_ty, ptr_ty, loc),
                prog_ctx.fallback_val,
            );
            let _ignored = block.append_operation(llvm::store(
                raw,
                w32,
                slot,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
        return fld_ptr;
    }
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let fld_ptr = emit_entry_seed_alloca(3, i64_ty, prog_ctx, state, loc);
    for (idx, w) in words64.into_iter().enumerate() {
        let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
        let slot = append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, fld_ptr, &[idx_v], i64_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            w,
            slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    fld_ptr
}

/// Encodes `(org_code, acc_code, opt_word)` and `is_line_seq` ABI flags for `fc`.
///
/// # Arguments
///
/// * `fc` - Target `HirFileConnector`.
pub(super) fn encode_fd_x91_mode_codes(
    fc: &coblang_hir::HirFileConnector,
) -> ((u64, u64, u64), i64) {
    let org_code: u64 = match fc.organization {
        coblang_hir::HirFileOrganization::Sequential => 0,
        coblang_hir::HirFileOrganization::LineSequential => 1,
        coblang_hir::HirFileOrganization::Relative => 2,
        coblang_hir::HirFileOrganization::Indexed => 3,
    };
    let acc_code: u64 = match fc.access_mode {
        coblang_hir::HirFileAccessMode::Sequential => 1,
        coblang_hir::HirFileAccessMode::Random => 2,
        coblang_hir::HirFileAccessMode::Dynamic => 3,
    };
    let opt_word: u64 = u64::from(fc.optionality == coblang_hir::HirFileOptionality::Optional);
    let is_line_seq =
        i64::from(fc.organization == coblang_hir::HirFileOrganization::LineSequential);
    ((org_code, acc_code, opt_word), is_line_seq)
}

/// Evaluates target-independent handles and companion `CobField` descriptors for an `FD` `X"91"` bridge.
///
/// # Arguments
///
/// * `fc` - Target `HirFileConnector`.
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn build_fd_x91_bridge_common<'ctx, 'b, 'e: 'b>(
    fc: &coblang_hir::HirFileConnector,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> FdX91BridgeCommon<'ctx, 'b> {
    let h = crate::lower_m14::emit_connector_handles(fc, span, block, prog_ctx, state, loc);
    let (dyn_ptr, dyn_len) = keep_ok(
        crate::lower_m14::emit_dynamic_assign_slice(fc, span, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();

    let mut sel_nul = state
        .interner
        .resolve_original(fc.name)
        .unwrap_or("FILE")
        .as_bytes()
        .to_vec();
    sel_nul.push(0);
    let (sel_ptr, _) = emit_const_slice(&sel_nul, block, prog_ctx, state, loc);
    let mut alnum_attr = [0_u8; 16];
    alnum_attr[0] = 0x21;
    let (attr_ptr, _) = emit_const_slice(&alnum_attr, block, prog_ctx, state, loc);

    let fallback_assign = emit_entry_seed_alloca(256, i8_ty, prog_ctx, state, loc);
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let cap256 = emit_i64(256, block, prog_ctx, state, loc);
    let has_dyn = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Sgt, dyn_len, z64, loc),
        prog_ctx.fallback_val,
    );
    let eff_assign_ptr = append_val(
        block,
        arith::select(has_dyn, dyn_ptr, fallback_assign, loc),
        prog_ctx.fallback_val,
    );
    let eff_assign_len = append_val(
        block,
        arith::select(has_dyn, dyn_len, cap256, loc),
        prog_ctx.fallback_val,
    );
    let assign_fld_ptr = emit_stack_cob_field(
        eff_assign_len,
        eff_assign_ptr,
        attr_ptr,
        block,
        prog_ctx,
        state,
        loc,
    );
    let rec_max_v = emit_i64(
        i64::from(fc.max_record_bytes.max(1)),
        block,
        prog_ctx,
        state,
        loc,
    );
    let rec_min_v = emit_i64(
        i64::from(fc.min_record_bytes.max(1)),
        block,
        prog_ctx,
        state,
        loc,
    );
    let rec_fld_ptr =
        emit_stack_cob_field(rec_max_v, h.rec_ptr, attr_ptr, block, prog_ctx, state, loc);
    let (mode_codes, is_line_seq) = encode_fd_x91_mode_codes(fc);

    FdX91BridgeCommon {
        status_ptr: h.status_ptr,
        spec_slice: (h.spec_ptr, h.spec_len),
        dyn_assign: (dyn_ptr, dyn_len),
        sel_ptr,
        assign_fld_ptr,
        rec_fld_ptr,
        rec_bounds: (rec_min_v, rec_max_v),
        z64,
        mode_codes,
        is_line_seq,
    }
}
