//! Cohesive `call_resolution` submodule for `lower_m11`.

use super::anylen_and_wire::has_saved_direct_local_storage;
use super::arg_marshaling::apply_single_op_m11_fixup;
use super::pointers_and_alloc::any_len_global_sym;
use super::{FixupSpecPair, PatchedOpSet, emit_ptr_to_i64};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_spec_slice, finish_ok, keep_ok, keep_unit, lower_place_view_ok,
};
use crate::ops::{
    CobolFieldViewOp, CobolRtDispatchOp, CobolSetReturnCodeOp, CobolStorageOp, FieldAttrDesc,
    RtDispatchTarget, StorageKind, llvm_ptr_type,
};
use crate::storage_init::make_runtime_field_spec;
use coblang_common::{DataItemId, DigitCount, Result, ScaleFactor, SourceSpan};
use coblang_hir::{
    BinaryEndianness, DataCategory, ExceptionCheckMask, HirPlace, HirProgram, HirType, Signedness,
    TruncationPolicy,
};
use coblang_rt_core::field_ops::RuntimeMoveSourceKind;
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::{IntegerAttribute, StringAttribute, TypeAttribute};
use melior::ir::block::BlockLike;
use melior::ir::operation::{OperationBuilder, OperationLike, OperationMutLike};
use melior::ir::r#type::{IntegerType, Type};
use melior::ir::{Block, Location, Operation, OperationRef, Region, RegionLike, Value, ValueLike};

/// Conditionally executes an alphanumeric `MOVE` of `buf_ptr[..got_len]` into `place` when `got_len >= 0`.
///
/// # Arguments
///
/// * `place` - Target `CHAINING` [`HirPlace`].
/// * `buf_ptr` - Copied CLI argument buffer.
/// * `got_len` - Copied byte count (`-1` when omitted).
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_place_view`, `emit_const_slice` or a downstream fallible operation fails.
pub(super) fn emit_chaining_move_if_present<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    buf_ptr: Value<'ctx, 'b>,
    got_len: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let has_arg = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Sge, got_len, z64, loc),
        prog_ctx.fallback_val,
    );
    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    let dst_view = lower_place_view_ok(place, &then_blk, prog_ctx, state);
    let (empty_ptr, empty_len) = emit_const_slice(&[], &then_blk, prog_ctx, state, loc);
    let kind_v = emit_i32(
        RuntimeMoveSourceKind::AlphanumericLiteral.to_abi_code(),
        &then_blk,
        prog_ctx,
        state,
        loc,
    );
    let (dst_spec_ptr, dst_spec_len) =
        emit_spec_slice(&dst_view.spec, &then_blk, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::MoveDesc,
        &[
            kind_v,
            buf_ptr,
            got_len,
            empty_ptr,
            empty_len,
            dst_view.ptr,
            dst_view.len_i64,
            dst_spec_ptr,
            dst_spec_len,
        ],
        &then_blk,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));
    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(has_arg, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}

/// Builds an unsubscripted [`HirPlace`] for `item` from `prog.data_items`.
///
/// # Arguments
///
/// * `item` - Target [`DataItemId`].
/// * `span` - Source span.
/// * `prog` - Enclosing [`HirProgram`].
pub(super) fn make_direct_item_place(
    item: DataItemId,
    span: SourceSpan,
    prog: &HirProgram,
) -> Option<HirPlace> {
    let di = prog.data_items.get(item.as_u32() as usize)?;
    Some(HirPlace {
        item,
        static_offset: di.byte_offset,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: di.ty.clone(),
        check_mask: ExceptionCheckMask::NONE,
        span,
    })
}

/// Copies `prog.returning_item` (when declared on `PROCEDURE DIVISION RETURNING`) into `RETURN-CODE`
/// prior to `GOBACK`, `EXIT PROGRAM`, or program fallthrough.
///
/// # Arguments
///
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if expression evaluation fails.
pub(crate) fn emit_returning_item_sync<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if let Some(ret_id) = prog_ctx.prog.returning_item
        && let Some(ret_place) = make_direct_item_place(ret_id, prog_ctx.prog.span, prog_ctx.prog)
    {
        let raw = state.ctx.raw();
        let ptr_ty = llvm_ptr_type(state.ctx);
        let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
        let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
        let v = lower_place_view_ok(&ret_place, block, prog_ctx, state);
        let (sp_p, sp_l) = if matches!(v.spec.desc.ty, HirType::Pointer | HirType::ProgramPointer) {
            let null_p = append_val(block, llvm::zero(ptr_ty, loc), prog_ctx.fallback_val);
            let z64 = emit_i64(0, block, prog_ctx, state, loc);
            (null_p, z64)
        } else {
            emit_spec_slice(&v.spec, block, prog_ctx, state, loc)
        };
        let four64 = emit_i64(4, block, prog_ctx, state, loc);
        let pkt_ptr = append_val(
            prog_ctx.entry_block,
            llvm::alloca(
                raw,
                four64,
                ptr_ty,
                loc,
                llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
            ),
            prog_ctx.fallback_val,
        );
        let vp_i64 = emit_ptr_to_i64(v.ptr, block, prog_ctx, state, loc);
        let sp_i64 = emit_ptr_to_i64(sp_p, block, prog_ctx, state, loc);
        for (idx, word) in [vp_i64, v.len_i64, sp_i64, sp_l].into_iter().enumerate() {
            let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
            let slot = append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, pkt_ptr, &[idx_v], i64_ty, ptr_ty, loc),
                prog_ctx.fallback_val,
            );
            let _ignored = block.append_operation(llvm::store(
                raw,
                word,
                slot,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
        let sel_save = emit_i64(-2, block, prog_ctx, state, loc);
        let ret_ptr = emit_rt_call(
            RtDispatchTarget::GetCallParam,
            &[sel_save, pkt_ptr],
            block,
            prog_ctx,
            state,
            loc,
        );
        let ret_i64 = emit_ptr_to_i64(ret_ptr, block, prog_ctx, state, loc);
        let cval = append_val(
            block,
            arith::trunci(ret_i64, i32_ty, loc),
            prog_ctx.fallback_val,
        );
        let set_op = crate::ops::unwrap_built_op(
            CobolSetReturnCodeOp { code: cval }.build(state.ctx, loc),
            loc,
        );
        let _ignored = block.append_operation(set_op);
    }
    keep_unit(
        rewrite_m11_special_ops_in_block(prog_ctx.entry_block, prog_ctx, state, loc),
        state,
    );
    if has_saved_direct_local_storage(prog_ctx) {
        let _ignored = emit_rt_call(
            RtDispatchTarget::M13RecFrameRestore,
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Latches the runtime active byte length of a `FUNCTION-ID` `RETURNING` item when it contains
/// a dynamic `OCCURS DEPENDING ON` table (`run_fundamental/0030`).
///
/// # Arguments
///
/// * `block` - Target insertion block prior to `CobolGobackOp`.
/// * `prog_ctx` - Active UDF program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if resolving the `RETURNING` view fails.
pub(crate) fn emit_udf_returning_len_sync<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if let Some(ret_id) = prog_ctx.prog.returning_item
        && let Some(ret_place) = make_direct_item_place(ret_id, prog_ctx.prog.span, prog_ctx.prog)
        && (matches!(
            ret_place.effective_ty,
            HirType::Group {
                odo_presence: coblang_hir::DynamicOdoPresence::HasDynamicOdo,
                ..
            }
        ) || ret_place
            .effective_ty
            .static_byte_size_for_target(state.pointer_width)
            == 0)
    {
        let raw = state.ctx.raw();
        let ptr_ty = llvm_ptr_type(state.ctx);
        let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
        let v = lower_place_view_ok(&ret_place, block, prog_ctx, state);
        let four64 = emit_i64(4, block, prog_ctx, state, loc);
        let pkt_ptr = append_val(
            prog_ctx.entry_block,
            llvm::alloca(
                raw,
                four64,
                ptr_ty,
                loc,
                llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
            ),
            prog_ctx.fallback_val,
        );
        let vp_i64 = emit_ptr_to_i64(v.ptr, block, prog_ctx, state, loc);
        let z64 = emit_i64(0, block, prog_ctx, state, loc);
        for (idx, word) in [vp_i64, v.len_i64, z64, z64].into_iter().enumerate() {
            let idx_v = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
            let slot = append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, pkt_ptr, &[idx_v], i64_ty, ptr_ty, loc),
                prog_ctx.fallback_val,
            );
            let _ignored = block.append_operation(llvm::store(
                raw,
                word,
                slot,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
        let sel_save = emit_i64(-2, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::GetCallParam,
            &[sel_save, pkt_ptr],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Inserts `op` right after `anchor` inside `blk`, updating `anchor` and returning result `0` (or `fallback`).
///
/// # Arguments
///
/// * `blk` - Enclosing block.
/// * `anchor` - Mutable insertion cursor (`OperationRef`).
/// * `op` - Newly built [`Operation`].
/// * `fallback` - Fallback SSA [`Value`] for zero-result operations.
pub(super) fn insert_after_cursor<'ctx, 'b>(
    blk: &'b Block<'ctx>,
    anchor: &mut OperationRef<'ctx, 'b>,
    op: Operation<'ctx>,
    fallback: Value<'ctx, 'b>,
) -> Value<'ctx, 'b> {
    let inserted = blk.insert_operation_after(*anchor, op);
    *anchor = inserted;
    inserted.result(0).map_or(fallback, Into::into)
}

/// Inserts an `i64` constant right after `anchor` inside `blk`.
///
/// # Arguments
///
/// * `val` - Constant signed 64-bit integer.
/// * `blk` - Enclosing block.
/// * `anchor` - Mutable insertion cursor.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn insert_i64_after<'ctx, 'b, 'e: 'b>(
    val: i64,
    blk: &'b Block<'ctx>,
    anchor: &mut OperationRef<'ctx, 'b>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    insert_after_cursor(
        blk,
        anchor,
        arith::constant(raw, IntegerAttribute::new(i64_ty, val).into(), loc),
        prog_ctx.fallback_val,
    )
}

/// Allocates `count` stack elements of `elem_ty` right after `prog_ctx.seed_anchor` in `entry_block`
/// so the resulting `!llvm.ptr` strictly dominates every operation in the function.
///
/// # Arguments
///
/// * `count` - Positive static element count (`>= 1`).
/// * `elem_ty` - Element [`Type`] for `llvm::alloca`.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_entry_seed_alloca<'ctx, 'b: 'e, 'e>(
    count: i64,
    elem_ty: Type<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'e> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let cnt_op = arith::constant(raw, IntegerAttribute::new(i64_ty, count.max(1)).into(), loc);
    prog_ctx
        .entry_block
        .first_operation()
        .map_or(prog_ctx.fallback_val, |mut seed_cur| {
            let cnt_v = insert_after_cursor(
                prog_ctx.entry_block,
                &mut seed_cur,
                cnt_op,
                prog_ctx.fallback_val,
            );
            insert_after_cursor(
                prog_ctx.entry_block,
                &mut seed_cur,
                llvm::alloca(
                    raw,
                    cnt_v,
                    ptr_ty,
                    loc,
                    llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(elem_ty))),
                ),
                prog_ctx.fallback_val,
            )
        })
}

/// Loads the dynamic byte length (`>= 0`) of `ANY LENGTH` item `item_u32` after `anchor`.
///
/// # Arguments
///
/// * `item_u32` - `DataItemId` raw index.
/// * `blk` - Enclosing block.
/// * `anchor` - Mutable insertion cursor.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `build` or a downstream fallible operation fails.
pub(super) fn insert_any_len_runtime_size<'ctx, 'b, 'e: 'b>(
    item_u32: u32,
    blk: &'b Block<'ctx>,
    anchor: &mut OperationRef<'ctx, 'b>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let gsym = any_len_global_sym(prog_ctx.prog.id.as_u32(), item_u32);
    let fv = crate::ops::unwrap_built_op(
        CobolFieldViewOp {
            storage_sym: &gsym,
            byte_offset: 0,
            byte_len: 8,
            attr: FieldAttrDesc {
                kind_tag: 0,
                digits: 0,
                scale: 0,
            },
        }
        .build(state.ctx, loc),
        loc,
    );
    let gptr = insert_after_cursor(blk, anchor, fv, prog_ctx.fallback_val);
    finish_ok(
        insert_after_cursor(
            blk,
            anchor,
            llvm::load(raw, gptr, i64_ty, loc, llvm::LoadStoreOptions::new()),
            prog_ctx.fallback_val,
        ),
        state,
    )
}

/// Inserts a dynamic byte fill of `dst_slice.0[0..dst_slice.1]` with `fill_byte` right after `anchor`.
///
/// # Arguments
///
/// * `dst_slice` - `(dst_ptr, len_i64)` target byte buffer and dynamic byte count.
/// * `fill_byte` - Fill byte (`0x00..=0xFF`).
/// * `blk` - Enclosing block.
/// * `anchor` - Mutable insertion cursor.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `build` or a downstream fallible operation fails.
pub(super) fn insert_dynamic_byte_fill_loop<'ctx, 'b, 'e: 'b>(
    dst_slice: (Value<'ctx, '_>, Value<'ctx, 'b>),
    fill_byte: u8,
    blk: &'b Block<'ctx>,
    anchor: &mut OperationRef<'ctx, 'b>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (dst_ptr, len_i64) = dst_slice;
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let fb_slot = emit_entry_seed_alloca(1, i8_ty, prog_ctx, state, loc);
    let fb_val = insert_after_cursor(
        blk,
        anchor,
        arith::constant(
            raw,
            IntegerAttribute::new(i8_ty, i64::from(fill_byte)).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let _ignored = insert_after_cursor(
        blk,
        anchor,
        llvm::store(raw, fb_val, fb_slot, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let z64 = insert_i64_after(0, blk, anchor, prog_ctx, state, loc);
    let neg_len = insert_after_cursor(
        blk,
        anchor,
        arith::subi(z64, len_i64, loc),
        prog_ctx.fallback_val,
    );
    let fill_op = crate::ops::unwrap_built_op(
        CobolRtDispatchOp {
            target: RtDispatchTarget::RawCopy,
            operands: &[dst_ptr, fb_slot, neg_len],
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = insert_after_cursor(blk, anchor, fill_op, prog_ctx.fallback_val);
    finish_ok((), state)
}

/// Emits a deduplicated `StaticConst` field-spec global `sym` for `ty` and returns `(sym, byte_len)`.
///
/// # Arguments
///
/// * `sym` - Global symbol name.
/// * `ty` - Encoded [`HirType`].
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `Err(u32))` when validation, decoding, or execution fails.
pub(super) fn emit_static_const_spec_once(
    sym: String,
    ty: HirType,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    state: &ModuleLowerState<'_, '_>,
    loc: Location<'_>,
) -> Result<(String, u32)> {
    let spec = make_runtime_field_spec(ty, prog_ctx.prog.formatting);
    let encoded = coblang_rt_core::desc_codec::encode_field_spec(&spec);
    let len_u32 = u32::try_from(encoded.len().max(1)).unwrap_or(1);
    let need_emit = state
        .m11_rules
        .borrow_mut()
        .emitted_markers
        .insert(sym.clone());
    if need_emit {
        let st_op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &sym,
                storage_kind: StorageKind::StaticConst,
                byte_size: len_u32,
                alignment: 1,
                init_bytes: &encoded,
            }
            .build(state.ctx, loc),
            loc,
        );
        let _ignored = state.module.body().append_operation(st_op);
    }
    finish_ok((sym, u32::try_from(encoded.len()).unwrap_or(1)), state)
}

/// Rewrites `ANY LENGTH` fast `cobol.init`/`cobol.move`, elementary `POINTER` `INITIALIZE`,
///
/// `STOP RUN` return-code sync, `SET ENVIRONMENT` stdio rescan, and `NUMBER-OF-CALL-PARAMETERS`
/// `DISPLAY` operations inside `block` (and nested `scf` regions).
///
/// # Arguments
///
/// * `block` - Program entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_static_const_spec_once` or a downstream fallible operation fails.
pub(super) fn rewrite_m11_special_ops_in_block<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (any_map, ptr_set, narg_set) = {
        let r = state.m11_rules.borrow();
        (
            r.any_len_ssa_ptrs.clone(),
            r.pointer_ssa_ptrs.clone(),
            r.narg_ssa_ptrs.clone(),
        )
    };
    let alpha_spec_sym_len = if any_map.is_empty() {
        None
    } else {
        let sym = format!("__cobol_anynum_alpha_spec_{}", prog_ctx.prog.id.as_u32());
        Some(keep_ok(
            emit_static_const_spec_once(
                sym,
                HirType::Alphanumeric {
                    byte_len: 1,
                    justified: coblang_hir::JustifiedSpec::Left,
                },
                prog_ctx,
                state,
                loc,
            ),
            (String::new(), 0),
            state,
        ))
    };
    let narg_spec_sym_len = if narg_set.is_empty() {
        None
    } else {
        let stem: String = prog_ctx
            .canon_sym
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let sym = format!("__cobol_narg_spec_{stem}_{}", prog_ctx.prog.id.as_u32());
        Some(keep_ok(
            emit_static_const_spec_once(
                sym,
                HirType::BinaryInt {
                    byte_width: 4,
                    digits: DigitCount::try_new(9).unwrap_or(DigitCount::ONE),
                    scale: ScaleFactor::ZERO,
                    sign: Signedness::Signed,
                    endian: BinaryEndianness::Native,
                    trunc: TruncationPolicy::TruncateToPic,
                },
                prog_ctx,
                state,
                loc,
            ),
            (String::new(), 0),
            state,
        ))
    };
    visit_and_rewrite_block_ops(
        block,
        (&any_map, &ptr_set, &narg_set),
        (narg_spec_sym_len.as_ref(), alpha_spec_sym_len.as_ref()),
        prog_ctx,
        state,
        loc,
    )
}

/// Walks `cur_blk` (and nested `scf` blocks) applying M11 post-lowering fixups.
///
/// # Arguments
///
/// * `cur_blk` - Current block.
/// * `tables` - `(any_len_ssa_ptrs, pointer_ssa_ptrs, narg_ssa_ptrs)` lookup tables.
/// * `spec_infos` - `(narg_spec_info, alpha_spec_info)` descriptor symbols.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `visit_and_rewrite_block_ops`, `apply_single_op_m11_fixup` or a downstream fallible operation fails.
pub(super) fn visit_and_rewrite_block_ops<'ctx, 'b, 'e: 'b>(
    cur_blk: &'b Block<'ctx>,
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
    let mut scan_op = cur_blk.first_operation();
    while let Some(op) = scan_op {
        let next = op.next_in_block();
        for reg in (0..op.region_count()).filter_map(|i| op.region(i).ok()) {
            let mut blk_opt = reg.first_block();
            while let Some(sub_blk) = blk_opt {
                keep_unit(
                    visit_and_rewrite_block_ops(&sub_blk, tables, spec_infos, prog_ctx, state, loc),
                    state,
                );
                blk_opt = sub_blk.next_in_region();
            }
        }
        keep_unit(
            apply_single_op_m11_fixup(cur_blk, op, tables, spec_infos, prog_ctx, state, loc),
            state,
        );
        scan_op = next;
    }
    let (any_map, _, narg_set) = tables;
    if spec_infos.0.is_some() || !any_map.is_empty() {
        let mut rules = state.m11_rules.borrow_mut();
        while drop_one_unpatched_disp(
            cur_blk.first_operation_mut(),
            spec_infos.0.is_some(),
            narg_set,
            any_map,
            &mut rules.patched_ops,
        ) {}
    }
    finish_ok((), state)
}

/// Removes at most one unpatched `DispPushField` or `DispPushRaw` operation referencing `narg_set`
/// or `any_map`, evicting its address from `patched_ops` prior to destruction, and returning `true`
/// if removed.
///
/// # Arguments
///
/// * `cur` - Current mutable operation cursor.
/// * `drop_narg` - Whether `narg_spec_info` was active.
/// * `narg_set` - Recorded `NUMBER-OF-CALL-PARAMETERS` SSA pointer keys.
/// * `any_map` - Recorded `ANY LENGTH` SSA pointer keys.
/// * `patched_ops` - Live patched-operation tracker evicted before removing `cur`.
pub(super) fn drop_one_unpatched_disp(
    cur: Option<melior::ir::operation::OperationRefMut<'_, '_>>,
    drop_narg: bool,
    narg_set: &std::collections::BTreeSet<usize>,
    any_map: &std::collections::BTreeMap<usize, u32>,
    patched_ops: &mut PatchedOpSet,
) -> bool {
    let Some(mut op) = cur else {
        return false;
    };
    let should_drop = {
        let name_id = op.name();
        let is_rt = name_id.as_string_ref().as_str() == Ok("cobol.rt_dispatch");
        let callee_opt = if is_rt {
            op.attribute("callee")
                .ok()
                .and_then(|a| StringAttribute::try_from(a).ok())
                .map(|sa| sa.value().to_owned())
        } else {
            None
        };
        let is_push_field =
            callee_opt.as_deref() == Some(RtDispatchTarget::DispPushField.symbol_name());
        let is_push_raw =
            callee_opt.as_deref() == Some(RtDispatchTarget::DispPushRaw.symbol_name());
        let drop_for_narg = is_push_field
            && drop_narg
            && !op.has_attribute("m11_narg_fixed")
            && op
                .operand(0)
                .is_ok_and(|p0| narg_set.contains(&(p0.to_raw().ptr as usize)));
        let drop_for_any = (is_push_field || is_push_raw)
            && !op.has_attribute("m11_any_fixed")
            && op
                .operand(0)
                .is_ok_and(|p0| any_map.contains_key(&(p0.to_raw().ptr as usize)));
        drop_for_narg || drop_for_any
    };
    if should_drop {
        patched_ops.evict_and_remove(op);
        true
    } else {
        drop_one_unpatched_disp(
            op.next_in_block_mut(),
            drop_narg,
            narg_set,
            any_map,
            patched_ops,
        )
    }
}

/// Returns operand `idx` of `op` (or `fallback` when out of bounds).
///
/// # Arguments
///
/// * `op` - Inspected MLIR operation.
/// * `idx` - Zero-based operand index.
/// * `fallback` - Fallback SSA value.
pub(super) fn op_operand_or<'ctx, 'b>(
    op: OperationRef<'ctx, 'b>,
    idx: usize,
    fallback: Value<'ctx, 'b>,
) -> Value<'ctx, 'b> {
    op.operand(idx).unwrap_or(fallback)
}

/// Inserts `RETURN-CODE` synchronization (selector `-9`) right before a `cobol.stop_run` op.
///
/// # Arguments
///
/// * `cur_blk` - Enclosing block.
/// * `op` - Target `cobol.stop_run` operation.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn fixup_m11_stop_run_op<'ctx, 'b, 'e: 'b>(
    cur_blk: &'b Block<'ctx>,
    op: OperationRef<'ctx, 'b>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let fb_v = prog_ctx.fallback_val;
    let st_val = op_operand_or(op, 0, fb_v);
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let sel9 = arith::constant(raw, IntegerAttribute::new(i64_ty, -9).into(), loc);
    let sel9_ref = cur_blk.insert_operation_before(op, sel9);
    let sel9_v: Value<'ctx, 'b> = sel9_ref.result(0).map_or(fb_v, Into::into);
    let ext_op = arith::extsi(st_val, i64_ty, loc);
    let ext_ref = cur_blk.insert_operation_before(op, ext_op);
    let ext_v: Value<'ctx, 'b> = ext_ref.result(0).map_or(fb_v, Into::into);
    let i2p_op = crate::ops::unwrap_built_op(
        OperationBuilder::new("llvm.inttoptr", loc)
            .add_operands(&[ext_v])
            .add_results(&[llvm_ptr_type(state.ctx)])
            .build(),
        loc,
    );
    let p_ref = cur_blk.insert_operation_before(op, i2p_op);
    let p_v: Value<'ctx, 'b> = p_ref.result(0).map_or(fb_v, Into::into);
    let sync_rc = crate::ops::unwrap_built_op(
        CobolRtDispatchOp {
            target: RtDispatchTarget::GetCallParam,
            operands: &[sel9_v, p_v],
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = cur_blk.insert_operation_before(op, sync_rc);
}

/// Inserts a `CobolFieldViewOp` and `i64` byte-length constant after `cursor` for `spec_info`.
///
/// # Arguments
///
/// * `spec_info` - Optional `(storage_sym, byte_len)` static field descriptor symbol.
/// * `cur_blk` - Enclosing block.
/// * `cursor` - Mutable insertion cursor updated in place.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn insert_spec_field_view_after<'ctx, 'b, 'e: 'b>(
    spec_info: Option<&(String, u32)>,
    cur_blk: &'b Block<'ctx>,
    cursor: &mut OperationRef<'ctx, 'b>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (sym, len) = spec_info.map_or(("", 1), |(s, l)| (s.as_str(), *l));
    let fv = crate::ops::unwrap_built_op(
        CobolFieldViewOp {
            storage_sym: sym,
            byte_offset: 0,
            byte_len: len.max(1),
            attr: FieldAttrDesc {
                kind_tag: 0,
                digits: 0,
                scale: 0,
            },
        }
        .build(state.ctx, loc),
        loc,
    );
    let sp_p = insert_after_cursor(cur_blk, cursor, fv, prog_ctx.fallback_val);
    let sp_l = insert_i64_after(i64::from(len), cur_blk, cursor, prog_ctx, state, loc);
    (sp_p, sp_l)
}

/// Rewrites `DispPushField` operations referencing `NUMBER-OF-CALL-PARAMETERS` or `ANY LENGTH` items.
///
/// # Arguments
///
/// * `cur_blk` - Enclosing block.
/// * `op` - Inspected `DispPushField` operation.
/// * `disp_tables` - `(any_len_ssa_ptrs, narg_ssa_ptrs)` lookup tables.
/// * `spec_infos` - `(narg_spec_info, alpha_spec_info)` descriptor symbols.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn fixup_m11_disp_push_field_op<'ctx, 'b, 'e: 'b>(
    cur_blk: &'b Block<'ctx>,
    op: OperationRef<'ctx, 'b>,
    disp_tables: (
        &std::collections::BTreeMap<usize, u32>,
        &std::collections::BTreeSet<usize>,
    ),
    spec_infos: FixupSpecPair<'_>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (any_map, narg_set) = disp_tables;
    let (narg_spec_info, alpha_spec_info) = spec_infos;
    let fb_v = prog_ctx.fallback_val;
    let p0 = op_operand_or(op, 0, fb_v);
    let p0_key = p0.to_raw().ptr as usize;
    let mut cursor = op;
    if !op.has_attribute("m11_narg_fixed") && narg_set.contains(&p0_key) {
        let p1 = op_operand_or(op, 1, fb_v);
        let (sp_p, sp_l) = insert_spec_field_view_after(
            narg_spec_info,
            cur_blk,
            &mut cursor,
            prog_ctx,
            state,
            loc,
        );
        let mut new_disp = crate::ops::unwrap_built_op(
            CobolRtDispatchOp {
                target: RtDispatchTarget::DispPushField,
                operands: &[p0, p1, sp_p, sp_l],
            }
            .build(state.ctx, loc),
            loc,
        );
        new_disp.set_attribute(
            "m11_narg_fixed",
            IntegerAttribute::new(IntegerType::new(state.ctx.raw(), 1).into(), 1).into(),
        );
        let _ignored = insert_after_cursor(cur_blk, &mut cursor, new_disp, fb_v);
    } else if !op.has_attribute("m11_any_fixed")
        && let Some(&item_u32) = any_map.get(&p0_key)
    {
        let p2 = op_operand_or(op, 2, fb_v);
        let p3 = op_operand_or(op, 3, fb_v);
        let dyn_len = keep_ok(
            insert_any_len_runtime_size(item_u32, cur_blk, &mut cursor, prog_ctx, state, loc),
            prog_ctx.fallback_val,
            state,
        );
        let is_any_numeric = prog_ctx
            .prog
            .data_items
            .get(item_u32 as usize)
            .is_some_and(|di| matches!(di.ty.category(), DataCategory::Numeric));
        let (eff_p2, eff_p3) = if is_any_numeric {
            insert_spec_field_view_after(
                alpha_spec_info,
                cur_blk,
                &mut cursor,
                prog_ctx,
                state,
                loc,
            )
        } else {
            (p2, p3)
        };
        let mut new_disp = crate::ops::unwrap_built_op(
            CobolRtDispatchOp {
                target: RtDispatchTarget::DispPushField,
                operands: &[p0, dyn_len, eff_p2, eff_p3],
            }
            .build(state.ctx, loc),
            loc,
        );
        new_disp.set_attribute(
            "m11_any_fixed",
            IntegerAttribute::new(IntegerType::new(state.ctx.raw(), 1).into(), 1).into(),
        );
        let _ignored = insert_after_cursor(cur_blk, &mut cursor, new_disp, fb_v);
    }
}

/// Applies M11 post-lowering fixups to a `cobol.rt_dispatch` operation.
///
/// # Arguments
///
/// * `cur_blk` - Enclosing block.
/// * `op` - Inspected `cobol.rt_dispatch` operation.
/// * `tables` - `(any_len_ssa_ptrs, pointer_ssa_ptrs, narg_ssa_ptrs)` lookup tables.
/// * `spec_infos` - `(narg_spec_info, alpha_spec_info)` descriptor symbols.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn fixup_m11_rt_dispatch_op<'ctx, 'b, 'e: 'b>(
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
) {
    let (any_map, ptr_set, narg_set) = tables;
    let fb_v = prog_ctx.fallback_val;
    let mut cursor = op;
    let callee_s = op
        .attribute("callee")
        .ok()
        .and_then(|a| StringAttribute::try_from(a).ok())
        .map_or("", |sa| sa.value());
    let p0 = op_operand_or(op, 0, fb_v);
    let p0_key = p0.to_raw().ptr as usize;
    if callee_s == RtDispatchTarget::DispFlushEnv.symbol_name()
        || callee_s == RtDispatchTarget::FileRead.symbol_name()
    {
        let sel5 = insert_i64_after(-5, cur_blk, &mut cursor, prog_ctx, state, loc);
        let z64 = insert_i64_after(0, cur_blk, &mut cursor, prog_ctx, state, loc);
        let i2p_op = crate::ops::unwrap_built_op(
            OperationBuilder::new("llvm.inttoptr", loc)
                .add_operands(&[z64])
                .add_results(&[llvm_ptr_type(state.ctx)])
                .build(),
            loc,
        );
        let null_p = insert_after_cursor(cur_blk, &mut cursor, i2p_op, fb_v);
        let rescan = crate::ops::unwrap_built_op(
            CobolRtDispatchOp {
                target: RtDispatchTarget::GetCallParam,
                operands: &[sel5, null_p],
            }
            .build(state.ctx, loc),
            loc,
        );
        let _ignored = insert_after_cursor(cur_blk, &mut cursor, rescan, fb_v);
    } else if callee_s == RtDispatchTarget::DispPushRaw.symbol_name()
        && !op.has_attribute("m11_any_fixed")
        && let Some(&item_u32) = any_map.get(&p0_key)
    {
        let dyn_len = keep_ok(
            insert_any_len_runtime_size(item_u32, cur_blk, &mut cursor, prog_ctx, state, loc),
            prog_ctx.fallback_val,
            state,
        );
        let mut new_raw = crate::ops::unwrap_built_op(
            CobolRtDispatchOp {
                target: RtDispatchTarget::DispPushRaw,
                operands: &[p0, dyn_len],
            }
            .build(state.ctx, loc),
            loc,
        );
        new_raw.set_attribute(
            "m11_any_fixed",
            IntegerAttribute::new(IntegerType::new(state.ctx.raw(), 1).into(), 1).into(),
        );
        let _ignored = insert_after_cursor(cur_blk, &mut cursor, new_raw, fb_v);
    } else if callee_s == RtDispatchTarget::DispPushField.symbol_name() {
        fixup_m11_disp_push_field_op(
            cur_blk,
            op,
            (any_map, narg_set),
            spec_infos,
            prog_ctx,
            state,
            loc,
        );
    } else if callee_s == RtDispatchTarget::InitExec.symbol_name() && ptr_set.contains(&p0_key) {
        let z64 = insert_i64_after(0, cur_blk, &mut cursor, prog_ctx, state, loc);
        let _ignored = insert_after_cursor(
            cur_blk,
            &mut cursor,
            llvm::store(state.ctx.raw(), z64, p0, loc, llvm::LoadStoreOptions::new()),
            fb_v,
        );
    }
}

/// Inserts runtime-sized space fill and byte copy after a `cobol.move` involving `ANY LENGTH` operands.
///
/// # Arguments
///
/// * `cur_blk` - Enclosing block.
/// * `op` - Inspected `cobol.move` operation.
/// * `any_map` - Recorded `ANY LENGTH` SSA pointer keys.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn fixup_m11_any_len_move_op<'ctx, 'b, 'e: 'b>(
    cur_blk: &'b Block<'ctx>,
    op: OperationRef<'ctx, 'b>,
    any_map: &std::collections::BTreeMap<usize, u32>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let fb_v = prog_ctx.fallback_val;
    let mut cursor = op;
    let src_v = op_operand_or(op, 0, fb_v);
    let dst_v = op_operand_or(op, 1, fb_v);
    let src_slot = any_map.get(&(src_v.to_raw().ptr as usize)).copied();
    let dst_slot = any_map.get(&(dst_v.to_raw().ptr as usize)).copied();
    if src_slot.is_some() || dst_slot.is_some() {
        let static_s = op
            .attribute("src_byte_len")
            .ok()
            .and_then(|a| IntegerAttribute::try_from(a).ok())
            .map_or(1, |ia| ia.value());
        let static_d = op
            .attribute("dst_byte_len")
            .ok()
            .and_then(|a| IntegerAttribute::try_from(a).ok())
            .map_or(1, |ia| ia.value());
        let s_len = if let Some(si) = src_slot {
            keep_ok(
                insert_any_len_runtime_size(si, cur_blk, &mut cursor, prog_ctx, state, loc),
                prog_ctx.fallback_val,
                state,
            )
        } else {
            insert_i64_after(static_s, cur_blk, &mut cursor, prog_ctx, state, loc)
        };
        let d_len = if let Some(di) = dst_slot {
            keep_ok(
                insert_any_len_runtime_size(di, cur_blk, &mut cursor, prog_ctx, state, loc),
                prog_ctx.fallback_val,
                state,
            )
        } else {
            insert_i64_after(static_d, cur_blk, &mut cursor, prog_ctx, state, loc)
        };
        keep_unit(
            insert_dynamic_byte_fill_loop(
                (dst_v, d_len),
                b' ',
                cur_blk,
                &mut cursor,
                prog_ctx,
                state,
                loc,
            ),
            state,
        );
        let lt = insert_after_cursor(
            cur_blk,
            &mut cursor,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Ult, s_len, d_len, loc),
            fb_v,
        );
        let copy_n = insert_after_cursor(
            cur_blk,
            &mut cursor,
            arith::select(lt, s_len, d_len, loc),
            fb_v,
        );
        let raw_cp = crate::ops::unwrap_built_op(
            CobolRtDispatchOp {
                target: RtDispatchTarget::RawCopy,
                operands: &[dst_v, src_v, copy_n],
            }
            .build(state.ctx, loc),
            loc,
        );
        let _ignored = insert_after_cursor(cur_blk, &mut cursor, raw_cp, fb_v);
    }
}
