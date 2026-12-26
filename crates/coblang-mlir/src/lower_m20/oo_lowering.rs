//! Cohesive `oo_lowering` submodule for `lower_m20`.

use super::eval_inline_invoke_to_buf;
use super::json_lowering::eval_byte_slice_expr;
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_storage_ptr, eval_expr_as_i64, eval_expr_as_i64_ok, finish_ok, keep_ok,
    keep_unit, lower_place_view_ok,
};
use crate::lower_m14::emit_null_ptr;
use crate::ops::RtDispatchTarget;
use crate::storage_init::{RootInitStrategy, build_program_storage_plan};
use coblang_common::{DataItemId, Result, SourceSpan};
use coblang_diag::SymbolInterner;
use coblang_hir::{
    HirCallArg, HirConstValue, HirExpr, HirFigurative, HirM20Expr, HirOoClassSpec, HirOoInvokeStmt,
    HirOoReceiver, HirProgram, HirStorageSection, HirType, JustifiedSpec,
};
use melior::dialect::{arith, llvm};
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Type, Value};

/// Maps elementary [`HirType`] to schema `cat_tag` (`0` = `Alpha`, `1` = `AlphaRight`, `2` = `Numeric`, `3` = `NumericEdited`).
///
/// # Arguments
///
/// * `ty` - Elementary [`HirType`] to classify.
pub(super) const fn classify_leaf_cat_tag(ty: &HirType) -> u8 {
    match ty {
        HirType::Alphanumeric {
            justified: JustifiedSpec::Right,
            ..
        }
        | HirType::Alphabetic {
            justified: JustifiedSpec::Right,
            ..
        } => 1,
        HirType::ZonedDecimal { .. }
        | HirType::PackedDecimal { .. }
        | HirType::BinaryInt { .. }
        | HirType::FloatBinary { .. }
        | HirType::FloatDecimal { .. }
        | HirType::Index => 2,
        HirType::NumericEdited { .. } => 3,
        _ => 0,
    }
}

/// Resolves original field name (`"FILLER"` when unnamed).
///
/// # Arguments
///
/// * `item_id` - Target [`DataItemId`].
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
pub(super) fn item_orig_name(
    item_id: DataItemId,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> String {
    prog.data_items
        .get(item_id.as_u32() as usize)
        .and_then(|i| i.name)
        .and_then(|s| interner.resolve_original(s).ok())
        .filter(|s| !s.is_empty())
        .unwrap_or("FILLER")
        .to_owned()
}

/// Appends little-endian `u32`.
///
/// # Arguments
///
/// * `out` - Output byte buffer.
/// * `v` - `u32` value to append.
pub(super) fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// Appends `u16`-length-prefixed UTF-8 string.
///
/// # Arguments
///
/// * `out` - Output byte buffer.
/// * `s` - UTF-8 string slice to append.
pub(super) fn push_str16(out: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    let len = u16::try_from(bytes.len()).unwrap_or(u16::MAX);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend(bytes.iter().copied().take(usize::from(len)));
}

/// Binds an `OBJECT` method's synthesized `BasedStorage` `01 __OO_INSTANCE_SELF` root to `M20OoSelfDataPtr`.
///
/// # Arguments
///
/// * `based_root` - Synthesized `BASED` root [`DataItemId`].
/// * `span` - Method span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if emitting `M20OoSelfDataPtr` fails.
pub(super) fn lower_oo_bind_self_storage<'ctx, 'b, 'e: 'b>(
    based_root: DataItemId,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let Some(root_entry) = prog_ctx
        .storage
        .items
        .get(based_root.as_u32() as usize)
        .and_then(Option::as_ref)
        .and_then(|iloc| {
            prog_ctx
                .storage
                .roots
                .iter()
                .find(|r| r.root_id == iloc.root_id)
        })
    else {
        return Ok(());
    };
    let self_ptr = emit_rt_call(
        RtDispatchTarget::M20OoSelfDataPtr,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );
    let slot_ptr = emit_storage_ptr(&root_entry.sym_name, 0, 8, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        self_ptr,
        slot_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    finish_ok((), state)
}

/// Lowers `HirM20Stmt::OoInvoke`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirOoInvokeStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if lowering the OO invocation fails.
pub(super) fn lower_oo_invoke_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirOoInvokeStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let ret_pair = spec.returning.as_ref().map(|rpl| {
        let rv = lower_place_view_ok(rpl, block, prog_ctx, state);
        (rv.ptr, rv.len_i64)
    });
    emit_oo_invoke_common(
        (&spec.receiver, &spec.method_name, &spec.args),
        ret_pair,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Shared OO invocation emitter for both `INVOKE` statements and inline `::` expressions.
///
/// # Arguments
///
/// * `call_target` - `(receiver, method_name, args)` invocation triple.
/// * `ret_pair` - Optional `(ret_ptr, ret_len)` return buffer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if argument or dispatch emission fails.
pub(super) fn emit_oo_invoke_common<'ctx, 'b, 'e: 'b>(
    call_target: (&HirOoReceiver, &HirExpr, &[HirCallArg]),
    ret_pair: Option<(Value<'ctx, 'b>, Value<'ctx, 'b>)>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (receiver, method_name, args) = call_target;
    let (ret_ptr, ret_len) = ret_pair.unwrap_or_else(|| {
        (
            emit_null_ptr(block, prog_ctx, state, loc),
            emit_i64(0, block, prog_ctx, state, loc),
        )
    });
    let _ignored = emit_rt_call(
        RtDispatchTarget::M20OoBeginInvoke,
        &<[_; 2]>::from((ret_ptr, ret_len)),
        block,
        prog_ctx,
        state,
        loc,
    );

    for arg in args {
        keep_unit(emit_one_oo_arg(arg, block, prog_ctx, state, loc), state);
    }

    let (recv_kind, recv_handle, cls_bytes) = match receiver {
        HirOoReceiver::FactoryClass(ext) => (
            0_i32,
            emit_i64(0, block, prog_ctx, state, loc),
            ext.as_bytes(),
        ),
        HirOoReceiver::SelfRef => {
            let h = emit_rt_call(
                RtDispatchTarget::M20OoSelfHandle,
                &[],
                block,
                prog_ctx,
                state,
                loc,
            );
            (1_i32, h, &[][..])
        }
        HirOoReceiver::SuperRef { parent_external } => {
            let h = emit_rt_call(
                RtDispatchTarget::M20OoSelfHandle,
                &[],
                block,
                prog_ctx,
                state,
                loc,
            );
            (2_i32, h, parent_external.as_bytes())
        }
        HirOoReceiver::ObjectExpr(e) => {
            let h = keep_ok(
                eval_object_handle_expr(e, block, prog_ctx, state, loc),
                prog_ctx.fallback_val,
                state,
            );
            (1_i32, h, &[][..])
        }
    };
    let rk_val = emit_i32(recv_kind, block, prog_ctx, state, loc);
    let (c_ptr, c_len) = emit_const_slice(cls_bytes, block, prog_ctx, state, loc);
    let (m_ptr, m_len) = keep_ok(
        eval_byte_slice_expr(method_name, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::M20OoInvoke,
        &[rk_val, recv_handle, c_ptr, c_len, m_ptr, m_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Evaluates an 8-byte `OBJECT REFERENCE` expression to an `i64` handle.
///
/// # Arguments
///
/// * `expr` - Object handle expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if expression lowering fails.
pub(super) fn eval_object_handle_expr<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    match expr {
        HirExpr::Place(pl) => {
            let pv = lower_place_view_ok(pl, block, prog_ctx, state);
            let i64_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 64).into();
            if state.pointer_width == coblang_common::PointerByteWidth::Bytes4 {
                let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
                let loaded32 = append_val(
                    block,
                    llvm::load(
                        state.ctx.raw(),
                        pv.ptr,
                        i32_ty,
                        loc,
                        llvm::LoadStoreOptions::new(),
                    ),
                    prog_ctx.fallback_val,
                );
                return Ok(append_val(
                    block,
                    arith::extui(loaded32, i64_ty, loc),
                    prog_ctx.fallback_val,
                ));
            }
            Ok(append_val(
                block,
                llvm::load(
                    state.ctx.raw(),
                    pv.ptr,
                    i64_ty,
                    loc,
                    llvm::LoadStoreOptions::new(),
                ),
                prog_ctx.fallback_val,
            ))
        }
        HirExpr::M20(m) => match m.as_ref() {
            HirM20Expr::OoSelf { .. } => Ok(emit_rt_call(
                RtDispatchTarget::M20OoSelfHandle,
                &[],
                block,
                prog_ctx,
                state,
                loc,
            )),
            HirM20Expr::OoInlineInvoke(inv) => {
                let (buf_ptr, _, _) = keep_ok(
                    eval_inline_invoke_to_buf(inv, block, prog_ctx, state, loc),
                    (prog_ctx.fallback_val, prog_ctx.fallback_val, HirType::Index),
                    state,
                );
                let i64_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 64).into();
                if state.pointer_width == coblang_common::PointerByteWidth::Bytes4 {
                    let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
                    let loaded32 = append_val(
                        block,
                        llvm::load(
                            state.ctx.raw(),
                            buf_ptr,
                            i32_ty,
                            loc,
                            llvm::LoadStoreOptions::new(),
                        ),
                        prog_ctx.fallback_val,
                    );
                    return Ok(append_val(
                        block,
                        arith::extui(loaded32, i64_ty, loc),
                        prog_ctx.fallback_val,
                    ));
                }
                Ok(append_val(
                    block,
                    llvm::load(
                        state.ctx.raw(),
                        buf_ptr,
                        i64_ty,
                        loc,
                        llvm::LoadStoreOptions::new(),
                    ),
                    prog_ctx.fallback_val,
                ))
            }
            HirM20Expr::Bit(_) => finish_ok(emit_i64(0, block, prog_ctx, state, loc), state),
        },
        other => eval_expr_as_i64(other, block, prog_ctx, state),
    }
}

/// Pushes one [`HirCallArg`] via `M20OoPushArg`.
///
/// # Arguments
///
/// * `arg` - Call argument specification.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if materializing or pushing the argument fails.
pub(super) fn emit_one_oo_arg<'ctx, 'b, 'e: 'b>(
    arg: &HirCallArg,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    match arg {
        HirCallArg::Omitted => {
            let null_p = emit_null_ptr(block, prog_ctx, state, loc);
            let z = emit_i64(0, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::M20OoPushArg,
                &[null_p, z],
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        HirCallArg::ByReference(pl) => {
            let pv = lower_place_view_ok(pl, block, prog_ctx, state);
            let _ignored = emit_rt_call(
                RtDispatchTarget::M20OoPushArg,
                &[pv.ptr, pv.len_i64],
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        HirCallArg::ByContent(e) | HirCallArg::ByValue(e) => {
            let (ptr, len) = keep_ok(
                materialize_temp_arg_copy(e, block, prog_ctx, state, loc),
                (prog_ctx.fallback_val, prog_ctx.fallback_val),
                state,
            );
            let _ignored = emit_rt_call(
                RtDispatchTarget::M20OoPushArg,
                &<[_; 2]>::from((ptr, len)),
                block,
                prog_ctx,
                state,
                loc,
            );
        }
    }
    finish_ok((), state)
}

/// Copies a `BY CONTENT` / `BY VALUE` argument expression into a dedicated module scratch slot.
///
/// # Arguments
///
/// * `expr` - Argument expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if scratch allocation or evaluation fails.
pub(super) fn materialize_temp_arg_copy<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    if let HirExpr::Place(pl) = expr {
        let pv = lower_place_view_ok(pl, block, prog_ctx, state);
        let sz = pl
            .effective_ty
            .static_byte_size_for_target(state.pointer_width)
            .max(1);
        let sym = state.alloc_m20_scratch_global(sz, loc);
        let dst_ptr = emit_storage_ptr(&sym, 0, sz, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::RawCopy,
            &[dst_ptr, pv.ptr, pv.len_i64],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok((dst_ptr, pv.len_i64));
    }
    if let HirExpr::Const {
        value: HirConstValue::Bytes(b),
        ..
    } = expr
    {
        let sz = u32::try_from(b.len().max(1)).unwrap_or(u32::MAX);
        let sym = state.alloc_m20_scratch_global(sz, loc);
        let dst_ptr = emit_storage_ptr(&sym, 0, sz, block, prog_ctx, state, loc);
        let (src_ptr, src_len) = emit_const_slice(b, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::RawCopy,
            &[dst_ptr, src_ptr, src_len],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok((dst_ptr, src_len));
    }
    let val = eval_expr_as_i64_ok(expr, block, prog_ctx, state);
    let sym = state.alloc_m20_scratch_global(8, loc);
    let dst_ptr = emit_storage_ptr(&sym, 0, 8, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        val,
        dst_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let eight = emit_i64(8, block, prog_ctx, state, loc);
    finish_ok((dst_ptr, eight), state)
}

/// Computes initial `VALUE` bytes for an OO class's `instance_template_items`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirOoClassSpec`].
/// * `span` - Class definition span.
/// * `source_map` - Source map.
/// * `interner` - Symbol interner.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if building the storage template plan fails.
pub(super) fn compute_oo_template_bytes(
    spec: &HirOoClassSpec,
    span: SourceSpan,
    source_map: &coblang_diag::SourceMap,
    interner: &SymbolInterner,
) -> Result<Vec<u8>> {
    let size = usize::try_from(spec.instance_byte_size.max(8)).unwrap_or(8);
    if spec.instance_template_items.is_empty() {
        return Ok(vec![0_u8; size]);
    }
    let dummy_prog = HirProgram {
        id: coblang_common::ProgramUnitId::new(0),
        scope: coblang_common::ScopeId::new(0),
        name: coblang_common::SymbolId::new(0),
        formatting: coblang_hir::HirProgramFormatting::default(),
        arithmetic_mode: coblang_hir::HirArithmeticMode::Native,
        perform_style: coblang_hir::HirPerformStyle::IsoStack,
        segment_limit: 50,
        odo_slide: coblang_hir::HirOdoSlideMode::FixedOffsets,
        recursivity: coblang_hir::HirRecursivity::NonRecursive,
        initial_state: coblang_hir::HirInitialState::RetainStorage,
        alphabets: Vec::new(),
        collating_sequence: None,
        custom_classes: Vec::new(),
        switches: Vec::new(),
        files: Vec::new(),
        data_items: spec.instance_template_items.clone(),
        table_init_values: std::collections::BTreeMap::new(),
        pic_l_depending: std::collections::BTreeMap::new(),
        conditions_88: Vec::new(),
        reports: Vec::new(),
        comm_cds: Vec::new(),
        report_plans: Vec::new(),
        screen_plans: Vec::new(),
        screen_special_regs: coblang_hir::HirScreenSpecialRegs::default(),
        using_params: Vec::new(),
        returning_item: None,
        entry_statements: Vec::new(),
        procedures: Vec::new(),
        fallthrough_limit_pid: None,
        declaratives: Vec::new(),
        nested: Vec::new(),
        span,
    };
    let plan = build_program_storage_plan(&dummy_prog, "__oo_tmpl", source_map, interner)?;
    for root in plan.roots {
        let is_tmpl = dummy_prog
            .data_items
            .get(root.root_id.as_u32() as usize)
            .is_some_and(|it| {
                it.section == HirStorageSection::WorkingStorage
                    && it.name.and_then(|s| interner.resolve_canonical(s).ok())
                        == Some("__OO_INSTANCE_TEMPLATE")
            });
        if is_tmpl {
            match root.init {
                RootInitStrategy::StaticImage(mut bytes) => {
                    bytes.resize(size.max(bytes.len()), b' ');
                    return Ok(bytes);
                }
                RootInitStrategy::UniformFillBss {
                    byte_size,
                    fill_byte,
                } => {
                    let mut bytes = vec![fill_byte; byte_size as usize];
                    bytes.resize(size.max(bytes.len()), b' ');
                    return Ok(bytes);
                }
                RootInitStrategy::DeferredBss { .. } => {}
            }
        }
    }
    Ok(vec![b' '; size])
}

/// Returns `true` when `e` produces an 8-byte `OBJECT REFERENCE` handle.
///
/// # Arguments
///
/// * `e` - Candidate HIR expression.
pub(super) fn is_obj_ref_expr(e: &HirExpr) -> bool {
    match e {
        HirExpr::Place(pl) => matches!(pl.effective_ty, HirType::ObjectRef { .. }),
        HirExpr::M20(m) => match m.as_ref() {
            HirM20Expr::OoSelf { .. } => true,
            HirM20Expr::OoInlineInvoke(inv) => matches!(inv.return_ty, HirType::ObjectRef { .. }),
            HirM20Expr::Bit(_) => false,
        },
        _ => false,
    }
}

/// Evaluates an `OBJECT REFERENCE` or `NULL` operand to an `i64` handle (`0` for `NULL`).
///
/// # Arguments
///
/// * `e` - Object reference or `NULL` expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if handle evaluation fails.
pub(super) fn eval_obj_or_null_i64<'ctx, 'b, 'e: 'b>(
    e: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    if matches!(
        e,
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Null | HirFigurative::Zero),
            ..
        }
    ) {
        return finish_ok(emit_i64(0, block, prog_ctx, state, loc), state);
    }
    eval_object_handle_expr(e, block, prog_ctx, state, loc)
}
