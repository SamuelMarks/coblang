//! Compile-time constant `MOVE` & `PICTURE` formatting fold pass (`Milestone M21`).
//!
//! Evaluates `cobol.rt_dispatch` calls targeting `coblang_rt_move_desc` at compile time whenever:
//! 1. `src_kind` (`operand(0)`) is a compile-time constant literal or figurative constant (`!= Field`);
//! 2. `(src_ptr, src_len)` (`operands(1..=2)`) resolves to a read-only `cobol.storage` byte slice;
//! 3. `dst_len` (`operand(6)`) is a positive compile-time constant in `1..=4096`;
//! 4. `(dst_spec_ptr, dst_spec_len)` (`operands(7..=8)`) resolves to a read-only `RuntimeFieldSpec` slice.
//!
//! Using `coblang_rt_core::field_ops::runtime_execute_move` (`coblang-pic` + `coblang-decimal`),
//! the pass formats the exact `PICTURE` edited (`Z`, `*`, `$$`, `CR`, `DB`, `,`, `.`, `/`, `B`, `0`),
//! packed BCD (`COMP-3`/`COMP-6`), zoned overpunch, binary, `NATIONAL`, or `UTF-8` byte image into
//! a deduplicated read-only `cobol.storage` global `@__cobol_const_move_<k>` and replaces the runtime
//! `MOVE` dispatch with a direct `cobol.move` (`bytes_copy_pad` -> `llvm.intr.memcpy`).

use coblang_common::{Result, TargetEndianness};
use coblang_rt_core::desc_codec::decode_field_spec;
use coblang_rt_core::field_ops::{RuntimeMoveSourceKind, runtime_execute_move};
use melior::dialect::arith;
use melior::ir::attribute::IntegerAttribute;
use melior::ir::block::BlockLike;
use melior::ir::operation::{OperationBuilder, OperationLike};
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, BlockRef, Module, OperationRef, Region, RegionLike, Type, Value};

use crate::context::CobolMlirContext;
use crate::ops::{
    CobolFieldViewOp, CobolMoveOp, CobolOpKind, FieldAttrDesc, MoveEncodingKind, RtDispatchTarget,
    unwrap_built_op,
};
use crate::passes::{
    ReadOnlyConstPool, SsaOriginMap, SsaRemap, bind_cloned_results, build_safe_op,
    clone_op_into_block, emit_cloned_op_shell, finish_pass_module, read_op_str_attr,
    record_ssa_origin, region_blocks, resolve_const_int, val_key,
};
use crate::verifier::VerifiedCobolMlirModule;

/// Maximum destination byte length eligible for static constant-pool folding (`4 KiB`).
const MAX_FOLDABLE_MOVE_BYTES: usize = 4096;

/// Executes compile-time constant `MOVE` & `PICTURE` formatting folding across `verified`.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `verified` - Input [`VerifiedCobolMlirModule`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::MlirVerification`] if post-pass verification fails.
pub fn run_const_fold_move_pass<'ctx>(
    ctx: &'ctx CobolMlirContext,
    verified: VerifiedCobolMlirModule<'ctx>,
) -> Result<VerifiedCobolMlirModule<'ctx>> {
    run_const_fold_move_pass_for_target(ctx, verified, TargetEndianness::default())
}

/// Executes compile-time constant `MOVE` & `PICTURE` formatting folding parameterized by `target_endianness`.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `verified` - Input [`VerifiedCobolMlirModule`].
/// * `target_endianness` - Target CPU native byte order for native scalar destinations.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::MlirVerification`] if post-pass verification fails.
pub fn run_const_fold_move_pass_for_target<'ctx>(
    ctx: &'ctx CobolMlirContext,
    verified: VerifiedCobolMlirModule<'ctx>,
    target_endianness: TargetEndianness,
) -> Result<VerifiedCobolMlirModule<'ctx>> {
    let mut pool =
        ReadOnlyConstPool::from_module_for_target(verified.as_module(), target_endianness);
    let mut rewritten_programs = Vec::new();
    let mut folded_any = false;

    let mut scan = verified.as_module().body().first_operation();
    while let Some(op) = scan {
        let name_id = op.name();
        if name_id.as_string_ref().as_str().unwrap_or("") == CobolOpKind::Program.op_name() {
            let (prog_op, count) = fold_program_const_moves(ctx, op, &mut pool);
            if count > 0 {
                folded_any = true;
            }
            rewritten_programs.push(prog_op);
        }
        scan = op.next_in_block();
    }

    if !folded_any {
        return Ok(verified);
    }

    let out_module = Module::new(ctx.unknown_location());
    let mut top_remap = SsaRemap::new();

    let mut cur = verified.as_module().body().first_operation();
    while let Some(op) = cur {
        let name_id = op.name();
        if name_id.as_string_ref().as_str().unwrap_or("") != CobolOpKind::Program.op_name() {
            clone_op_into_block(op, out_module.body(), &mut top_remap, &[]);
        }
        cur = op.next_in_block();
    }

    pool.emit_pending_into(ctx, &out_module);

    for prog_op in rewritten_programs {
        let _ignored = out_module.body().append_operation(prog_op);
    }

    finish_pass_module(out_module)
}

/// Rewrites a single `cobol.program` operation, folding constant `coblang_rt_move_desc` calls.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `prog_op` - Source `cobol.program` [`OperationRef`].
/// * `pool` - Mutable [`ReadOnlyConstPool`].
fn fold_program_const_moves<'ctx>(
    ctx: &'ctx CobolMlirContext,
    prog_op: OperationRef<'ctx, '_>,
    pool: &mut ReadOnlyConstPool,
) -> (melior::ir::Operation<'ctx>, usize) {
    let loc = prog_op.location();
    let attrs: Vec<_> = prog_op.attributes().collect();
    let new_reg = Region::new();
    let mut origins = SsaOriginMap::new();
    let mut remap = SsaRemap::new();
    let mut count = 0_usize;

    for src_blk in region_blocks(prog_op, 0) {
        let dst_blk = new_reg.append_block(Block::new(&[]));
        count = count.saturating_add(fold_block_const_moves(
            ctx,
            src_blk,
            dst_blk,
            pool,
            &mut origins,
            &mut remap,
        ));
    }

    let built = build_safe_op(
        OperationBuilder::new(CobolOpKind::Program.op_name(), loc)
            .add_attributes(&attrs)
            .add_regions([new_reg]),
        loc,
    );
    (built, count)
}

/// Recursively folds constant `MOVE` dispatches inside `src_blk` and nested structured regions.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `src_blk` - Source [`BlockRef`].
/// * `dst_blk` - Destination [`BlockRef`].
/// * `pool` - Mutable [`ReadOnlyConstPool`].
/// * `origins` - Dominance-ordered [`SsaOriginMap`].
/// * `remap` - Active [`SsaRemap`].
fn fold_block_const_moves<'a, 'ctx>(
    ctx: &'ctx CobolMlirContext,
    src_blk: BlockRef<'ctx, '_>,
    dst_blk: BlockRef<'ctx, 'a>,
    pool: &mut ReadOnlyConstPool,
    origins: &mut SsaOriginMap,
    remap: &mut SsaRemap<'a, 'ctx>,
) -> usize {
    let mut count = 0_usize;
    let mut cur = src_blk.first_operation();
    while let Some(op) = cur {
        record_ssa_origin(op, origins);
        if let Some((folded_bytes, dst_ptr_new)) = try_eval_const_move_desc(op, pool, origins)
            .and_then(|(b, old_ptr)| remap.get(&val_key(old_ptr)).copied().map(|np| (b, np)))
        {
            emit_folded_raw_move(ctx, op, &folded_bytes, dst_ptr_new, dst_blk, pool, remap);
            count = count.saturating_add(1);
        } else if op.region_count() > 0 {
            let mut regions = Vec::with_capacity(op.region_count());
            for r_idx in 0..op.region_count() {
                let sub_reg = Region::new();
                for s_b in region_blocks(op, r_idx) {
                    let (d_b, mut child_remap) = crate::passes::append_block_preserving_args(
                        &sub_reg,
                        s_b,
                        op.location(),
                        remap,
                    );
                    let mut scoped_origins = origins.clone();
                    count = count.saturating_add(fold_block_const_moves(
                        ctx,
                        s_b,
                        d_b,
                        pool,
                        &mut scoped_origins,
                        &mut child_remap,
                    ));
                }
                regions.push(sub_reg);
            }
            emit_cloned_op_shell(op, dst_blk, remap, &[], regions);
        } else {
            clone_op_into_block(op, dst_blk, remap, &[]);
        }
        cur = op.next_in_block();
    }
    count
}

/// Attempts to evaluate a `cobol.rt_dispatch("coblang_rt_move_desc")` call at compile time.
///
/// # Arguments
///
/// * `op` - Candidate [`OperationRef`].
/// * `pool` - Read-only constant storage pool.
/// * `origins` - Active [`SsaOriginMap`].
fn try_eval_const_move_desc<'ctx, 'a>(
    op: OperationRef<'ctx, 'a>,
    pool: &ReadOnlyConstPool,
    origins: &SsaOriginMap,
) -> Option<(Vec<u8>, Value<'ctx, 'a>)> {
    let name_id = op.name();
    if name_id.as_string_ref().as_str().unwrap_or("") != CobolOpKind::RtDispatch.op_name()
        || read_op_str_attr(op, "callee") != RtDispatchTarget::MoveDesc.symbol_name()
    {
        return None;
    }

    let raw_ops: Vec<Value<'ctx, 'a>> = (0..9).filter_map(|i| op.operand(i).ok()).collect();
    <[Value<'ctx, 'a>; 9]>::try_from(raw_ops)
        .ok()
        .and_then(|ops| {
            let [
                kind_val,
                src_ptr,
                src_len,
                _,
                _,
                dst_ptr,
                dst_len_val,
                dst_spec_ptr,
                dst_spec_len,
            ] = ops;
            let kind_code =
                resolve_const_int(kind_val, origins).and_then(|v| i32::try_from(v).ok());
            let dst_len =
                resolve_const_int(dst_len_val, origins).and_then(|v| usize::try_from(v).ok());
            kind_code
                .filter(|c| (1..=11).contains(c))
                .zip(dst_len.filter(|d| (1..=MAX_FOLDABLE_MOVE_BYTES).contains(d)))
                .zip(pool.resolve_const_bytes(src_ptr, src_len, origins))
                .zip(
                    pool.resolve_const_bytes(dst_spec_ptr, dst_spec_len, origins)
                        .and_then(|raw_spec| {
                            decode_field_spec(&raw_spec)
                                .ok()
                                .map(|parsed| (raw_spec, parsed))
                        }),
                )
                .and_then(|(((kc, dl), src_bytes), (dst_spec_bytes, dst_spec))| {
                    let src_kind = RuntimeMoveSourceKind::from_abi_code(kc);
                    let mut folded = vec![0_u8; dl];
                    runtime_execute_move(src_kind, &src_bytes, &[], &mut folded, &dst_spec_bytes)
                        .ok()
                        .map(|()| {
                            crate::storage_init::adjust_host_encoded_native_scalar(
                                &mut folded,
                                &dst_spec.desc.ty,
                                pool.target_endianness,
                            );
                            (folded, dst_ptr)
                        })
                })
        })
}

/// Emits `cobol.field_view` + `cobol.move` (`bytes_copy_pad`) + `arith.constant 0 : i32` into `dst_blk`.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `orig_op` - Original `cobol.rt_dispatch` operation being replaced.
/// * `folded_bytes` - Pre-formatted destination byte slice (`!folded_bytes.is_empty()`).
/// * `dst_ptr` - Remapped destination `!llvm.ptr` [`Value`].
/// * `dst_blk` - Target [`BlockRef`].
/// * `pool` - Mutable [`ReadOnlyConstPool`].
/// * `remap` - Active [`SsaRemap`].
fn emit_folded_raw_move<'a, 'ctx>(
    ctx: &'ctx CobolMlirContext,
    orig_op: OperationRef<'ctx, '_>,
    folded_bytes: &[u8],
    dst_ptr: Value<'ctx, 'a>,
    dst_blk: BlockRef<'ctx, 'a>,
    pool: &mut ReadOnlyConstPool,
    remap: &mut SsaRemap<'a, 'ctx>,
) {
    let loc = orig_op.location();
    let const_sym = pool.intern_bytes(folded_bytes);
    let byte_len = u32::try_from(folded_bytes.len()).unwrap_or(1);

    let fv_op = unwrap_built_op(
        CobolFieldViewOp {
            storage_sym: &const_sym,
            byte_offset: 0,
            byte_len,
            attr: FieldAttrDesc {
                kind_tag: 0,
                digits: 0,
                scale: 0,
            },
        }
        .build(ctx, loc),
        loc,
    );
    let fv_appended = dst_blk.append_operation(fv_op);
    for fv_res in (0..fv_appended.result_count()).filter_map(|i| fv_appended.result(i).ok()) {
        let src_ptr: Value<'ctx, 'a> = fv_res.into();
        let move_op = unwrap_built_op(
            CobolMoveOp {
                src: src_ptr,
                dst_view: dst_ptr,
                encoding: MoveEncodingKind::RawBytesCopyPad,
                src_byte_len: byte_len,
                dst_byte_len: byte_len,
            }
            .build(ctx, loc),
            loc,
        );
        let _ignored = dst_blk.append_operation(move_op);
    }

    let i32_ty: Type<'ctx> = IntegerType::new(ctx.raw(), 32).into();
    let zero_op = arith::constant(ctx.raw(), IntegerAttribute::new(i32_ty, 0).into(), loc);
    let zero_appended = dst_blk.append_operation(zero_op);
    bind_cloned_results(orig_op, zero_appended, remap);
}
