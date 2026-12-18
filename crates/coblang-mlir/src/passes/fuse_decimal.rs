//! Redundant pack/unpack decimal round-trip fusion pass (`Milestone M21`).
//!
//! Eliminates redundant BCD (`COMP-3` / `COMP-6`) and zoned decimal pack/unpack round-trips within
//! basic blocks while preserving exact ISO COBOL scale, rounding, and sign semantics:
//! 1. **Pack -> Unpack Arithmetic Forwarding (`MoveDesc` -> `DecPushField`)**:
//!    When a `MOVE` packs a constant `DecimalAscii` literal or a non-aliasing lossless decimal
//!    field into a static `PackedDecimal` / `ZonedDecimal` carrier `TMP`, any subsequent
//!    `coblang_rt_dec_push_field(TMP)` in the same block (before `TMP` or its source is modified)
//!    is fused directly into `coblang_rt_dec_push_ascii` or `coblang_rt_dec_push_field(SRC)`,
//!    bypassing redundant BCD/zoned unpacking.
//! 2. **Pack -> Unpack `MOVE` Forwarding (`MoveDesc` -> `MoveDesc`)**:
//!    When `MOVE X TO TMP` packs `X` into a lossless `PackedDecimal` / `ZonedDecimal` carrier `TMP`
//!    and a subsequent `MOVE TMP TO DST` unpacks `TMP` into `DST`, the source is forwarded directly
//!    from `X` (`MOVE X TO DST`), and canonical self-moves (`DST == SRC` with identical layout) are
//!    folded to a zero status constant.

use std::collections::BTreeMap;

use coblang_common::Result;
use coblang_decimal::FixedDecimal;
use coblang_hir::{BlankZeroSpec, HirType, NumericSignSpec, Signedness};
use coblang_pic::decode_numeric_field;
use coblang_rt_core::desc_codec::{RuntimeFieldSpec, decode_field_spec};
use coblang_rt_core::field_ops::{RuntimeMoveSourceKind, runtime_execute_move};
use melior::dialect::arith;
use melior::ir::attribute::IntegerAttribute;
use melior::ir::block::BlockLike;
use melior::ir::operation::{OperationBuilder, OperationLike};
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, BlockRef, Module, OperationRef, Region, RegionLike, Type, Value};

use crate::context::CobolMlirContext;
use crate::ops::{CobolOpKind, CobolRtDispatchOp, RtDispatchTarget, StorageKind, unwrap_built_op};
use crate::passes::{
    ReadOnlyConstPool, SsaOriginMap, SsaRemap, SsaValueOrigin, bind_cloned_results, build_safe_op,
    clone_op_into_block, emit_cloned_op_shell, finish_pass_module, read_op_str_attr,
    record_ssa_origin, region_blocks, resolve_const_int, val_key,
};
use crate::verifier::VerifiedCobolMlirModule;

/// Canonical static Working/Local-Storage byte interval `(storage_sym, byte_offset, byte_len)`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct StaticSliceKey {
    /// Backing `cobol.storage` global symbol (`working` or `local`, never `external`).
    storage_sym: String,
    /// Starting byte offset inside `storage_sym`.
    byte_offset: u32,
    /// Byte length (`>= 1`).
    byte_len: u32,
}

impl StaticSliceKey {
    /// Returns `true` when `self` and `other` reference overlapping byte ranges of the same global.
    ///
    /// # Arguments
    ///
    /// * `other` - Other [`StaticSliceKey`] to test for byte-range overlap.
    #[must_use]
    fn overlaps(&self, other: &Self) -> bool {
        if self.storage_sym != other.storage_sym {
            return false;
        }
        let a_end = u64::from(self.byte_offset) + u64::from(self.byte_len);
        let b_end = u64::from(other.byte_offset) + u64::from(other.byte_len);
        u64::from(self.byte_offset) < b_end && u64::from(other.byte_offset) < a_end
    }
}

/// Forwardable decimal value provenance recorded when a value is losslessly packed into `TMP`.
#[derive(Debug, Clone)]
enum ForwardedDecimalSource<'ctx, 'a> {
    /// Exact ASCII decimal literal (`coblang_rt_dec_push_ascii` / `RuntimeMoveSourceKind::DecimalAscii`).
    AsciiLiteral {
        /// Cloned `kind` (`i32`) operand for `MoveDesc`.
        kind_val: Value<'ctx, 'a>,
        /// Cloned literal pointer (`!llvm.ptr`).
        lit_ptr: Value<'ctx, 'a>,
        /// Cloned literal length (`i64`).
        lit_len: Value<'ctx, 'a>,
        /// Cloned empty spec pointer (`!llvm.ptr`).
        empty_spec_ptr: Value<'ctx, 'a>,
        /// Cloned zero spec length (`i64`).
        empty_spec_len: Value<'ctx, 'a>,
    },
    /// Lossless stored decimal field (`coblang_rt_dec_push_field` / `RuntimeMoveSourceKind::Field`).
    DecimalField {
        /// Static storage interval of the source field (used for alias invalidation).
        src_slice: StaticSliceKey,
        /// Decoded [`RuntimeFieldSpec`] of the source field.
        src_spec: RuntimeFieldSpec,
        /// Cloned `kind` (`i32 = 0`) operand for `MoveDesc`.
        kind_val: Value<'ctx, 'a>,
        /// Cloned source field pointer (`!llvm.ptr`).
        src_ptr: Value<'ctx, 'a>,
        /// Cloned source field byte length (`i64`).
        src_len: Value<'ctx, 'a>,
        /// Cloned source spec pointer (`!llvm.ptr`).
        src_spec_ptr: Value<'ctx, 'a>,
        /// Cloned source spec length (`i64`).
        src_spec_len: Value<'ctx, 'a>,
    },
}

/// Tracked lossless decimal carrier entry inside a basic block.
#[derive(Debug, Clone)]
struct LivePackedEntry<'ctx, 'a> {
    /// Raw serialized `RuntimeFieldSpec` bytes of the carrier `TMP` (ensuring identical interpretation).
    carrier_spec_bytes: Vec<u8>,
    /// Forwardable source value packed into `TMP`.
    source: ForwardedDecimalSource<'ctx, 'a>,
}

/// Per-block active map of packed decimal carriers.
type LivePackMap<'a, 'ctx> = BTreeMap<StaticSliceKey, LivePackedEntry<'ctx, 'a>>;

/// Runs the redundant pack/unpack decimal round-trip fusion pass across `verified`.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `verified` - Input [`VerifiedCobolMlirModule`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::MlirVerification`] if post-pass verification fails.
pub fn run_fuse_decimal_pass<'ctx>(
    ctx: &'ctx CobolMlirContext,
    verified: VerifiedCobolMlirModule<'ctx>,
) -> Result<VerifiedCobolMlirModule<'ctx>> {
    let pool = ReadOnlyConstPool::from_module(verified.as_module());
    let out_module = Module::new(ctx.unknown_location());
    let mut top_remap = SsaRemap::new();
    let mut fused_count = 0_usize;

    let mut cur = verified.as_module().body().first_operation();
    while let Some(op) = cur {
        let name_id = op.name();
        if name_id.as_string_ref().as_str().unwrap_or("") == CobolOpKind::Program.op_name() {
            let (prog_op, cnt) = fuse_program_decimals(ctx, op, &pool);
            fused_count = fused_count.saturating_add(cnt);
            let _ignored = out_module.body().append_operation(prog_op);
        } else {
            clone_op_into_block(op, out_module.body(), &mut top_remap, &[]);
        }
        cur = op.next_in_block();
    }

    if fused_count == 0 {
        return Ok(verified);
    }
    finish_pass_module(out_module)
}

/// Rewrites a single `cobol.program`, fusing redundant decimal pack/unpack round-trips.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `prog_op` - Source `cobol.program` [`OperationRef`].
/// * `pool` - Read-only constant storage pool.
fn fuse_program_decimals<'ctx>(
    ctx: &'ctx CobolMlirContext,
    prog_op: OperationRef<'ctx, '_>,
    pool: &ReadOnlyConstPool,
) -> (melior::ir::Operation<'ctx>, usize) {
    let loc = prog_op.location();
    let attrs: Vec<_> = prog_op.attributes().collect();
    let new_reg = Region::new();
    let mut origins = SsaOriginMap::new();
    let mut remap = SsaRemap::new();
    let mut count = 0_usize;

    for src_blk in region_blocks(prog_op, 0) {
        let dst_blk = new_reg.append_block(Block::new(&[]));
        count = count.saturating_add(fuse_block_decimals(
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

/// Fuses redundant decimal pack/unpack operations across a basic block and nested structured regions.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `src_blk` - Source [`BlockRef`].
/// * `dst_blk` - Destination [`BlockRef`].
/// * `pool` - Read-only constant storage pool.
/// * `origins` - Dominance-ordered [`SsaOriginMap`].
/// * `remap` - Active [`SsaRemap`].
fn fuse_block_decimals<'a, 'ctx>(
    ctx: &'ctx CobolMlirContext,
    src_blk: BlockRef<'ctx, '_>,
    dst_blk: BlockRef<'ctx, 'a>,
    pool: &ReadOnlyConstPool,
    origins: &mut SsaOriginMap,
    remap: &mut SsaRemap<'a, 'ctx>,
) -> usize {
    let mut live = LivePackMap::new();
    fuse_block_decimals_with_live(ctx, src_blk, dst_blk, pool, origins, remap, &mut live)
}

/// Fuses redundant decimal pack/unpack operations across `src_blk` seeded with loop-invariant `live` carriers.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `src_blk` - Source [`BlockRef`].
/// * `dst_blk` - Destination [`BlockRef`].
/// * `pool` - Read-only constant storage pool.
/// * `origins` - Dominance-ordered [`SsaOriginMap`].
/// * `remap` - Active [`SsaRemap`].
/// * `live` - Mutable [`LivePackMap`] preserving loop-invariant decimal carriers across `cobol.loop` / `scf.if`.
fn fuse_block_decimals_with_live<'a, 'ctx>(
    ctx: &'ctx CobolMlirContext,
    src_blk: BlockRef<'ctx, '_>,
    dst_blk: BlockRef<'ctx, 'a>,
    pool: &ReadOnlyConstPool,
    origins: &mut SsaOriginMap,
    remap: &mut SsaRemap<'a, 'ctx>,
    live: &mut LivePackMap<'a, 'ctx>,
) -> usize {
    let mut count = 0_usize;
    let mut cur = src_blk.first_operation();

    while let Some(op) = cur {
        record_ssa_origin(op, origins);
        if try_fuse_dec_push_field(ctx, op, dst_blk, pool, origins, remap, live) {
            count = count.saturating_add(1);
        } else if let Some(did_fuse) =
            try_fuse_or_record_move_desc(ctx, op, dst_blk, pool, origins, remap, live)
        {
            if did_fuse {
                count = count.saturating_add(1);
            }
        } else if op.region_count() > 0 {
            invalidate_region_clobbers(op, pool, origins, live);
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
                    let mut child_live = live.clone();
                    count = count.saturating_add(fuse_block_decimals_with_live(
                        ctx,
                        s_b,
                        d_b,
                        pool,
                        &mut scoped_origins,
                        &mut child_remap,
                        &mut child_live,
                    ));
                }
                regions.push(sub_reg);
            }
            emit_cloned_op_shell(op, dst_blk, remap, &[], regions);
        } else {
            invalidate_live_on_op(op, pool, origins, live);
            clone_op_into_block(op, dst_blk, remap, &[]);
        }
        cur = op.next_in_block();
    }
    count
}

/// Rewrites `coblang_rt_dec_push_field(TMP)` when `TMP` holds a live lossless packed decimal source.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `op` - Candidate [`OperationRef`].
/// * `dst_blk` - Destination [`BlockRef`].
/// * `pool` - Read-only constant storage pool.
/// * `origins` - Active [`SsaOriginMap`].
/// * `remap` - Active [`SsaRemap`].
/// * `live` - Active [`LivePackMap`].
fn try_fuse_dec_push_field<'a, 'ctx>(
    ctx: &'ctx CobolMlirContext,
    op: OperationRef<'ctx, '_>,
    dst_blk: BlockRef<'ctx, 'a>,
    pool: &ReadOnlyConstPool,
    origins: &SsaOriginMap,
    remap: &mut SsaRemap<'a, 'ctx>,
    live: &LivePackMap<'a, 'ctx>,
) -> bool {
    let Some(entry) = match_fusable_dec_push(op, pool, origins, live) else {
        return false;
    };
    let loc = op.location();
    let fused_op = match &entry.source {
        ForwardedDecimalSource::AsciiLiteral {
            lit_ptr, lit_len, ..
        } => unwrap_built_op(
            CobolRtDispatchOp {
                target: RtDispatchTarget::DecPushAscii,
                operands: &[*lit_ptr, *lit_len],
            }
            .build(ctx, loc),
            loc,
        ),
        ForwardedDecimalSource::DecimalField {
            src_ptr,
            src_len,
            src_spec_ptr,
            src_spec_len,
            ..
        } => unwrap_built_op(
            CobolRtDispatchOp {
                target: RtDispatchTarget::DecPushField,
                operands: &[*src_ptr, *src_len, *src_spec_ptr, *src_spec_len],
            }
            .build(ctx, loc),
            loc,
        ),
    };
    let appended = dst_blk.append_operation(fused_op);
    bind_cloned_results(op, appended, remap);
    true
}

/// Matches a `coblang_rt_dec_push_field` against `live`.
///
/// # Arguments
///
/// * `op` - Candidate [`OperationRef`].
/// * `pool` - Read-only constant storage pool.
/// * `origins` - Active [`SsaOriginMap`].
/// * `live` - Active [`LivePackMap`].
fn match_fusable_dec_push<'b, 'a, 'ctx>(
    op: OperationRef<'ctx, '_>,
    pool: &ReadOnlyConstPool,
    origins: &SsaOriginMap,
    live: &'b LivePackMap<'a, 'ctx>,
) -> Option<&'b LivePackedEntry<'ctx, 'a>> {
    let name_id = op.name();
    if name_id.as_string_ref().as_str().unwrap_or("") != CobolOpKind::RtDispatch.op_name()
        || read_op_str_attr(op, "callee") != RtDispatchTarget::DecPushField.symbol_name()
    {
        return None;
    }
    let raw_ops: Vec<_> = (0..4).filter_map(|i| op.operand(i).ok()).collect();
    <[Value<'ctx, '_>; 4]>::try_from(raw_ops)
        .ok()
        .and_then(|[ptr_v, len_v, spec_ptr_v, spec_len_v]| {
            resolve_local_static_slice(ptr_v, len_v, pool, origins)
                .zip(pool.resolve_const_bytes(spec_ptr_v, spec_len_v, origins))
        })
        .and_then(|(slice_key, spec_bytes)| {
            live.get(&slice_key)
                .filter(|entry| entry.carrier_spec_bytes == spec_bytes)
        })
}

/// Resolved operands and constant metadata of a `coblang_rt_move_desc` dispatch operation.
struct ResolvedMoveDesc<'ctx, 'op, 'a> {
    /// Resolved `RuntimeMoveSourceKind` of operand `0` when constant and in `0..=11`.
    src_kind_opt: Option<RuntimeMoveSourceKind>,
    /// Optional local/working `StaticSliceKey` of the source operand.
    src_slice_opt: Option<StaticSliceKey>,
    /// Raw `(src_ptr, src_len)` operands in the source block.
    src_raw_pair: (Value<'ctx, 'op>, Value<'ctx, 'op>),
    /// Optional constant `RuntimeFieldSpec` bytes of the source operand.
    src_spec_bytes_opt: Option<Vec<u8>>,
    /// Optional local/working `StaticSliceKey` of the destination operand.
    dst_slice_opt: Option<StaticSliceKey>,
    /// Optional constant `RuntimeFieldSpec` bytes of the destination operand.
    dst_spec_bytes_opt: Option<Vec<u8>>,
    /// Remapped 9-operand array in the destination block.
    mapped_arr: [Value<'ctx, 'a>; 9],
}

/// Target MLIR emission site and remapped operands for a forwarded `MoveDesc` operation.
struct ForwardedMoveEmitSite<'ctx, 'op, 'a> {
    /// Owning `CobolMlirContext`.
    ctx: &'ctx CobolMlirContext,
    /// Original `MoveDesc` `OperationRef`.
    op: OperationRef<'ctx, 'op>,
    /// Destination `BlockRef`.
    dst_blk: BlockRef<'ctx, 'a>,
    /// Remapped 9-operand array of `op`.
    mapped_arr: [Value<'ctx, 'a>; 9],
}

/// Resolves constant source kinds, static storage slices, and field descriptors from a 9-operand `MoveDesc` array.
///
/// # Arguments
///
/// * `pair_arr` - Paired `(raw_val, mapped_val)` 9-operand array of `MoveDesc`.
/// * `pool` - Read-only constant storage pool.
/// * `origins` - Active `SsaOriginMap`.
fn resolve_move_desc_operands<'ctx, 'op, 'a>(
    pair_arr: &[(Value<'ctx, 'op>, Value<'ctx, 'a>); 9],
    pool: &ReadOnlyConstPool,
    origins: &SsaOriginMap,
) -> ResolvedMoveDesc<'ctx, 'op, 'a> {
    let [
        (kind_raw, _),
        (src_ptr_raw, _),
        (src_len_raw, _),
        (src_spec_ptr_raw, _),
        (src_spec_len_raw, _),
        (dst_ptr_raw, _),
        (dst_len_raw, _),
        (dst_spec_ptr_raw, _),
        (dst_spec_len_raw, _),
    ] = *pair_arr;
    let mapped_arr = pair_arr.map(|(_, mv)| mv);
    let src_kind_opt = resolve_const_int(kind_raw, origins)
        .and_then(|c| i32::try_from(c).ok())
        .filter(|&c| (0..=11).contains(&c))
        .map(RuntimeMoveSourceKind::from_abi_code);
    let src_slice_opt = resolve_local_static_slice(src_ptr_raw, src_len_raw, pool, origins);
    let dst_slice_opt = resolve_local_static_slice(dst_ptr_raw, dst_len_raw, pool, origins);
    let src_spec_bytes_opt = pool.resolve_const_bytes(src_spec_ptr_raw, src_spec_len_raw, origins);
    let dst_spec_bytes_opt = pool.resolve_const_bytes(dst_spec_ptr_raw, dst_spec_len_raw, origins);
    ResolvedMoveDesc {
        src_kind_opt,
        src_slice_opt,
        src_raw_pair: (src_ptr_raw, src_len_raw),
        src_spec_bytes_opt,
        dst_slice_opt,
        dst_spec_bytes_opt,
        mapped_arr,
    }
}

/// Fuses `MOVE TMP TO DST` (when `TMP` is in `live`) and records lossless decimal packs into `live`.
///
/// Returns `None` when `op` is not `coblang_rt_move_desc`, or `Some(did_fuse)` when handled.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `op` - Candidate [`OperationRef`].
/// * `dst_blk` - Destination [`BlockRef`].
/// * `pool` - Read-only constant storage pool.
/// * `origins` - Active [`SsaOriginMap`].
/// * `remap` - Active [`SsaRemap`].
/// * `live` - Mutable [`LivePackMap`].
fn try_fuse_or_record_move_desc<'a, 'ctx>(
    ctx: &'ctx CobolMlirContext,
    op: OperationRef<'ctx, '_>,
    dst_blk: BlockRef<'ctx, 'a>,
    pool: &ReadOnlyConstPool,
    origins: &SsaOriginMap,
    remap: &mut SsaRemap<'a, 'ctx>,
    live: &mut LivePackMap<'a, 'ctx>,
) -> Option<bool> {
    let name_id = op.name();
    if name_id.as_string_ref().as_str().unwrap_or("") != CobolOpKind::RtDispatch.op_name()
        || read_op_str_attr(op, "callee") != RtDispatchTarget::MoveDesc.symbol_name()
    {
        return None;
    }

    let paired_ops: Vec<(Value<'ctx, '_>, Value<'ctx, 'a>)> = (0..9)
        .filter_map(|i| op.operand(i).ok())
        .filter_map(|v| remap.get(&val_key(v)).copied().map(|mv| (v, mv)))
        .collect();
    <[(Value<'ctx, '_>, Value<'ctx, 'a>); 9]>::try_from(paired_ops)
        .ok()
        .map(|pair_arr| {
            let mut resolved = resolve_move_desc_operands(&pair_arr, pool, origins);
            let forwarded = resolved
                .src_slice_opt
                .as_ref()
                .zip(resolved.src_spec_bytes_opt.as_ref())
                .filter(|_| resolved.src_kind_opt == Some(RuntimeMoveSourceKind::Field))
                .and_then(|(s_slice, s_spec_b)| {
                    live.get(s_slice)
                        .filter(|entry| &entry.carrier_spec_bytes == s_spec_b)
                        .map(|entry| entry.source.clone())
                });

            if let Some(d_slice) = &resolved.dst_slice_opt {
                invalidate_overlapping(d_slice, live);
            } else {
                live.clear();
            }

            if let Some(fwd) = forwarded {
                let site = ForwardedMoveEmitSite {
                    ctx,
                    op,
                    dst_blk,
                    mapped_arr: resolved.mapped_arr,
                };
                emit_forwarded_move_desc(
                    &site,
                    (resolved.dst_slice_opt, resolved.dst_spec_bytes_opt),
                    fwd,
                    remap,
                    live,
                );
                return true;
            }

            clone_op_into_block(op, dst_blk, remap, &[]);
            let candidate_fwd = build_direct_forward_source(&mut resolved, pool, origins);
            record_carrier_if_lossless(
                resolved.dst_slice_opt,
                resolved.dst_spec_bytes_opt,
                candidate_fwd,
                live,
            );
            false
        })
}

/// Emits a fused `coblang_rt_move_desc` (or canonical self-move zero constant) for a forwarded decimal source.
///
/// # Arguments
///
/// * `site` - Target MLIR emission site and remapped operands of the original `MoveDesc`.
/// * `dst_meta` - Destination `(Option<StaticSliceKey>, Option<Vec<u8>>)`.
/// * `fwd` - Forwarded `ForwardedDecimalSource`.
/// * `remap` - Active `SsaRemap`.
/// * `live` - Mutable `LivePackMap`.
fn emit_forwarded_move_desc<'a, 'ctx>(
    site: &ForwardedMoveEmitSite<'ctx, '_, 'a>,
    dst_meta: (Option<StaticSliceKey>, Option<Vec<u8>>),
    fwd: ForwardedDecimalSource<'ctx, 'a>,
    remap: &mut SsaRemap<'a, 'ctx>,
    live: &mut LivePackMap<'a, 'ctx>,
) {
    let (dst_slice_opt, dst_spec_bytes_opt) = dst_meta;
    let loc = site.op.location();
    if is_packed_self_roundtrip(&fwd, dst_slice_opt.as_ref(), dst_spec_bytes_opt.as_deref()) {
        let i32_ty: Type<'ctx> = IntegerType::new(site.ctx.raw(), 32).into();
        let z_op = arith::constant(site.ctx.raw(), IntegerAttribute::new(i32_ty, 0).into(), loc);
        let appended = site.dst_blk.append_operation(z_op);
        bind_cloned_results(site.op, appended, remap);
        return;
    }

    let (fwd_kind, fwd_ptr, fwd_len, fwd_spec_ptr, fwd_spec_len) = match &fwd {
        ForwardedDecimalSource::AsciiLiteral {
            kind_val,
            lit_ptr,
            lit_len,
            empty_spec_ptr,
            empty_spec_len,
        } => (
            *kind_val,
            *lit_ptr,
            *lit_len,
            *empty_spec_ptr,
            *empty_spec_len,
        ),
        ForwardedDecimalSource::DecimalField {
            kind_val,
            src_ptr,
            src_len,
            src_spec_ptr,
            src_spec_len,
            ..
        } => (*kind_val, *src_ptr, *src_len, *src_spec_ptr, *src_spec_len),
    };
    let [
        _,
        _,
        _,
        _,
        _,
        target_buf_ptr,
        target_buf_len,
        target_desc_ptr,
        target_desc_len,
    ] = site.mapped_arr;
    let new_move = unwrap_built_op(
        CobolRtDispatchOp {
            target: RtDispatchTarget::MoveDesc,
            operands: &[
                fwd_kind,
                fwd_ptr,
                fwd_len,
                fwd_spec_ptr,
                fwd_spec_len,
                target_buf_ptr,
                target_buf_len,
                target_desc_ptr,
                target_desc_len,
            ],
        }
        .build(site.ctx, loc),
        loc,
    );
    let appended = site.dst_blk.append_operation(new_move);
    bind_cloned_results(site.op, appended, remap);
    record_carrier_if_lossless(dst_slice_opt, dst_spec_bytes_opt, Some(fwd), live);
}

/// Returns `true` when `fwd` is a `PackedDecimal` field moving back into its exact original slice and spec.
///
/// # Arguments
///
/// * `fwd` - Forwarded `ForwardedDecimalSource`.
/// * `dst_slice_opt` - Destination static slice.
/// * `dst_spec_bytes_opt` - Destination serialized `RuntimeFieldSpec`.
fn is_packed_self_roundtrip(
    fwd: &ForwardedDecimalSource<'_, '_>,
    dst_slice_opt: Option<&StaticSliceKey>,
    dst_spec_bytes_opt: Option<&[u8]>,
) -> bool {
    let ForwardedDecimalSource::DecimalField {
        src_slice: orig_slice,
        src_spec: orig_spec,
        ..
    } = fwd
    else {
        return false;
    };
    matches!(orig_spec.desc.ty, HirType::PackedDecimal { .. })
        && dst_slice_opt == Some(orig_slice)
        && dst_spec_bytes_opt
            .and_then(|b| decode_field_spec(b).ok())
            .as_ref()
            == Some(orig_spec)
}

/// Returns `true` when executing `MOVE lit_bytes TO dst` round-trips back to the exact `orig_dec` value.
///
/// # Arguments
///
/// * `lit_bytes` - Raw ASCII decimal literal bytes.
/// * `orig_dec` - Parsed `FixedDecimal` value of `lit_bytes`.
/// * `dst_byte_len` - Destination carrier byte size.
/// * `dst_spec_bytes` - Serialized `RuntimeFieldSpec` bytes of the destination carrier.
/// * `dst_spec` - Decoded `RuntimeFieldSpec` of the destination carrier.
fn is_lossless_ascii_pack(
    lit_bytes: &[u8],
    orig_dec: &FixedDecimal,
    dst_byte_len: u32,
    dst_spec_bytes: &[u8],
    dst_spec: &RuntimeFieldSpec,
) -> bool {
    let mut tmp_buf = vec![0_u8; dst_byte_len as usize];
    runtime_execute_move(
        RuntimeMoveSourceKind::DecimalAscii,
        lit_bytes,
        &[],
        &mut tmp_buf,
        dst_spec_bytes,
    )
    .ok()
    .and_then(|()| decode_numeric_field(&tmp_buf, &dst_spec.desc).ok())
    .is_some_and(|roundtrip| roundtrip == *orig_dec)
}

/// Builds a `ForwardedDecimalSource` when a `MoveDesc` packs a literal or field losslessly into `dst`.
///
/// # Arguments
///
/// * `resolved` - Resolved operands and constant metadata of the `MoveDesc` operation.
/// * `pool` - Read-only constant storage pool.
/// * `origins` - Active `SsaOriginMap`.
fn build_direct_forward_source<'ctx, 'a>(
    resolved: &mut ResolvedMoveDesc<'ctx, '_, 'a>,
    pool: &ReadOnlyConstPool,
    origins: &SsaOriginMap,
) -> Option<ForwardedDecimalSource<'ctx, 'a>> {
    let src_slice_opt = resolved.src_slice_opt.take();
    let src_spec_bytes_opt = resolved.src_spec_bytes_opt.as_deref();
    let src_raw_pair = resolved.src_raw_pair;
    let mapped_arr = resolved.mapped_arr;
    resolved
        .dst_slice_opt
        .as_ref()
        .zip(resolved.dst_spec_bytes_opt.as_deref())
        .zip(resolved.src_kind_opt)
        .and_then(|((dst_slice, dst_spec_bytes), src_kind)| {
            let dst_spec = decode_field_spec(dst_spec_bytes)
                .ok()
                .filter(|sp| is_exact_decimal_carrier(&sp.desc.ty));
            dst_spec.and_then(|dst_spec| {
                let [
                    kind_val,
                    payload_ptr,
                    payload_len,
                    spec_ptr,
                    spec_len,
                    _,
                    _,
                    _,
                    _,
                ] = mapped_arr;
                match src_kind {
                    RuntimeMoveSourceKind::DecimalAscii => pool
                        .resolve_const_bytes(src_raw_pair.0, src_raw_pair.1, origins)
                        .and_then(|b| {
                            core::str::from_utf8(&b)
                                .ok()
                                .and_then(|s| FixedDecimal::parse_str(s).ok())
                                .map(|dec| (b, dec))
                        })
                        .filter(|(lit_bytes, orig_dec)| {
                            is_lossless_ascii_pack(
                                lit_bytes,
                                orig_dec,
                                dst_slice.byte_len,
                                dst_spec_bytes,
                                &dst_spec,
                            )
                        })
                        .map(|_| ForwardedDecimalSource::AsciiLiteral {
                            kind_val,
                            lit_ptr: payload_ptr,
                            lit_len: payload_len,
                            empty_spec_ptr: spec_ptr,
                            empty_spec_len: spec_len,
                        }),
                    RuntimeMoveSourceKind::Field => src_slice_opt
                        .zip(src_spec_bytes_opt)
                        .and_then(|(sl, sb)| decode_field_spec(sb).ok().map(|sp| (sl, sp)))
                        .filter(|(src_slice, src_spec)| {
                            !src_slice.overlaps(dst_slice)
                                && is_lossless_field_carrier(&src_spec.desc.ty, &dst_spec.desc.ty)
                        })
                        .map(
                            |(src_slice, src_spec)| ForwardedDecimalSource::DecimalField {
                                src_slice,
                                src_spec,
                                kind_val,
                                src_ptr: payload_ptr,
                                src_len: payload_len,
                                src_spec_ptr: spec_ptr,
                                src_spec_len: spec_len,
                            },
                        ),
                    _ => None,
                }
            })
        })
}

/// Inserts `(dst_slice -> LivePackedEntry)` into `live` when `fwd_opt` is `Some` and lossless for `dst_spec`.
///
/// # Arguments
///
/// * `dst_slice_opt` - Optional destination [`StaticSliceKey`].
/// * `dst_spec_bytes_opt` - Optional destination `RuntimeFieldSpec` bytes.
/// * `fwd_opt` - Optional [`ForwardedDecimalSource`].
/// * `live` - Mutable [`LivePackMap`].
fn record_carrier_if_lossless<'a, 'ctx>(
    dst_slice_opt: Option<StaticSliceKey>,
    dst_spec_bytes_opt: Option<Vec<u8>>,
    fwd_opt: Option<ForwardedDecimalSource<'ctx, 'a>>,
    live: &mut LivePackMap<'a, 'ctx>,
) {
    let Some(((dst_slice, dst_spec_bytes), fwd)) =
        dst_slice_opt.zip(dst_spec_bytes_opt).zip(fwd_opt)
    else {
        return;
    };
    let Some(dst_spec) = decode_field_spec(&dst_spec_bytes)
        .ok()
        .filter(|sp| is_exact_decimal_carrier(&sp.desc.ty))
    else {
        return;
    };
    let can_record = match &fwd {
        ForwardedDecimalSource::AsciiLiteral { .. } => true,
        ForwardedDecimalSource::DecimalField {
            src_slice,
            src_spec,
            ..
        } => {
            !src_slice.overlaps(&dst_slice)
                && is_lossless_field_carrier(&src_spec.desc.ty, &dst_spec.desc.ty)
        }
    };
    if can_record {
        let _ignored = live.insert(
            dst_slice,
            LivePackedEntry {
                carrier_spec_bytes: dst_spec_bytes,
                source: fwd,
            },
        );
    }
}

/// Returns `true` when `ty` is a `PackedDecimal` or `ZonedDecimal` without `BLANK WHEN ZERO`.
///
/// # Arguments
///
/// * `ty` - Candidate [`HirType`].
fn is_exact_decimal_carrier(ty: &HirType) -> bool {
    match ty {
        HirType::PackedDecimal { .. } => true,
        HirType::ZonedDecimal { blank_zero, .. } => *blank_zero == BlankZeroSpec::RetainZero,
        _ => false,
    }
}

/// Extracts `(digits, scale, is_signed)` for standard `0 <= scale <= digits` zoned/packed decimals.
///
/// # Arguments
///
/// * `ty` - Candidate [`HirType`].
fn decimal_shape(ty: &HirType) -> Option<(u8, i16, bool)> {
    let (d, s, is_signed) = match ty {
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            ..
        } => (digits.get(), scale.get(), *sign == Signedness::Signed),
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            blank_zero: BlankZeroSpec::RetainZero,
        } => (
            digits.get(),
            scale.get(),
            *sign != NumericSignSpec::Unsigned,
        ),
        _ => return None,
    };
    if (0..=i16::from(d)).contains(&s) {
        Some((d, s, is_signed))
    } else {
        None
    }
}

/// Returns `true` when `carrier` preserves every integer digit, fractional digit, and sign of `src`.
///
/// # Arguments
///
/// * `src` - Source [`HirType`].
/// * `carrier` - Intermediate carrier [`HirType`].
fn is_lossless_field_carrier(src: &HirType, carrier: &HirType) -> bool {
    let Some(((s_dig, s_scl, s_sgn), (c_dig, c_scl, c_sgn))) =
        decimal_shape(src).zip(decimal_shape(carrier))
    else {
        return false;
    };
    (!s_sgn || c_sgn) && (i16::from(c_dig) - c_scl >= i16::from(s_dig) - s_scl) && c_scl >= s_scl
}

/// Resolves `(ptr_val, len_val)` into a non-`EXTERNAL` [`StaticSliceKey`] (`working` or `local`).
///
/// # Arguments
///
/// * `ptr_val` - Pointer SSA [`Value`].
/// * `len_val` - Byte-length SSA [`Value`].
/// * `pool` - Module [`ReadOnlyConstPool`].
/// * `origins` - Active [`SsaOriginMap`].
fn resolve_local_static_slice(
    ptr_val: Value<'_, '_>,
    len_val: Value<'_, '_>,
    pool: &ReadOnlyConstPool,
    origins: &SsaOriginMap,
) -> Option<StaticSliceKey> {
    resolve_const_int(len_val, origins)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&b| b > 0)
        .zip(origins.get(&val_key(ptr_val)))
        .and_then(|(byte_len, origin)| match origin {
            SsaValueOrigin::FieldSlice {
                storage_sym,
                byte_offset,
                ..
            } => pool
                .storage_kind_of(storage_sym)
                .filter(|&kind| {
                    kind == StorageKind::Working.as_str() || kind == StorageKind::Local.as_str()
                })
                .map(|_| StaticSliceKey {
                    storage_sym: storage_sym.clone(),
                    byte_offset: *byte_offset,
                    byte_len,
                }),
            SsaValueOrigin::IntConst(_) => None,
        })
}

/// Removes any tracked entry in `live` whose carrier or source overlaps `written`.
///
/// # Arguments
///
/// * `written` - Modified [`StaticSliceKey`].
/// * `live` - Mutable [`LivePackMap`].
fn invalidate_overlapping(written: &StaticSliceKey, live: &mut LivePackMap<'_, '_>) {
    live.retain(|carrier_key, entry| {
        if carrier_key.overlaps(written) {
            return false;
        }
        match &entry.source {
            ForwardedDecimalSource::AsciiLiteral { .. } => true,
            ForwardedDecimalSource::DecimalField { src_slice, .. } => !src_slice.overlaps(written),
        }
    });
}

/// Invalidates only those entries in `live` that may be modified inside `op`'s nested regions (`cobol.loop` / `scf.if`),
/// keeping loop-invariant decimal carriers live across and inside `PERFORM VARYING` loops!
///
/// # Arguments
///
/// * `op` - Region-bearing operation (`cobol.loop`, `scf.if`, `cobol.sentence`, `cobol.div_rem`).
/// * `pool` - Module [`ReadOnlyConstPool`].
/// * `origins` - Enclosing [`SsaOriginMap`].
/// * `live` - Mutable [`LivePackMap`].
fn invalidate_region_clobbers(
    op: OperationRef<'_, '_>,
    pool: &ReadOnlyConstPool,
    origins: &SsaOriginMap,
    live: &mut LivePackMap<'_, '_>,
) {
    if live.is_empty() {
        return;
    }
    for r_idx in 0..op.region_count() {
        for blk in region_blocks(op, r_idx) {
            let mut local_origins = origins.clone();
            let mut child_cur = blk.first_operation();
            while let Some(child) = child_cur {
                record_ssa_origin(child, &mut local_origins);
                if child.region_count() > 0 {
                    invalidate_region_clobbers(child, pool, &local_origins, live);
                } else {
                    invalidate_live_on_op(child, pool, &local_origins, live);
                }
                if live.is_empty() {
                    return;
                }
                child_cur = child.next_in_block();
            }
        }
    }
}

/// Conservatively invalidates `live` entries when `op` may mutate Working/Local-Storage memory.
///
/// # Arguments
///
/// * `op` - Non-`MoveDesc` [`OperationRef`] being cloned.
/// * `pool` - Module [`ReadOnlyConstPool`].
/// * `origins` - Active [`SsaOriginMap`].
/// * `live` - Mutable [`LivePackMap`].
fn invalidate_live_on_op(
    op: OperationRef<'_, '_>,
    pool: &ReadOnlyConstPool,
    origins: &SsaOriginMap,
    live: &mut LivePackMap<'_, '_>,
) {
    if live.is_empty() {
        return;
    }
    let name_id = op.name();
    let op_name = name_id.as_string_ref().as_str().unwrap_or("");
    if is_memory_readonly_op_name(op_name) {
        return;
    }

    if op_name == CobolOpKind::Move.op_name() || op_name == "llvm.store" {
        if let Some(SsaValueOrigin::FieldSlice {
            storage_sym,
            byte_offset,
            byte_len,
        }) = op
            .operand(1)
            .ok()
            .and_then(|dst_ptr| origins.get(&val_key(dst_ptr)))
        {
            let slice = StaticSliceKey {
                storage_sym: storage_sym.clone(),
                byte_offset: *byte_offset,
                byte_len: (*byte_len).max(1),
            };
            invalidate_overlapping(&slice, live);
        } else {
            live.clear();
        }
        return;
    }

    if op_name == CobolOpKind::RtDispatch.op_name() {
        let callee = read_op_str_attr(op, "callee");
        if is_readonly_rt_callee(&callee) {
            return;
        }
        if callee == RtDispatchTarget::MoveDesc.symbol_name() {
            if let Some(d_slice) = op
                .operand(5)
                .ok()
                .zip(op.operand(6).ok())
                .and_then(|(dp, dl)| resolve_local_static_slice(dp, dl, pool, origins))
            {
                invalidate_overlapping(&d_slice, live);
                return;
            }
        } else if callee == RtDispatchTarget::DecStore.symbol_name()
            && let Some(slice) = op
                .operand(0)
                .ok()
                .zip(op.operand(1).ok())
                .and_then(|(dp, dl)| resolve_local_static_slice(dp, dl, pool, origins))
        {
            invalidate_overlapping(&slice, live);
            return;
        }
    }

    live.clear();
}

/// Returns `true` for pure SSA or read-only `cobol.*` operations that never mutate Working-Storage.
///
/// # Arguments
///
/// * `op_name` - MLIR operation name.
fn is_memory_readonly_op_name(op_name: &str) -> bool {
    op_name.starts_with("arith.")
        || matches!(
            op_name,
            "cobol.field_view"
                | "cobol.subscript"
                | "cobol.cmp"
                | "cobol.class_check"
                | "cobol.sign_check"
                | "cobol.display"
                | "cobol.yield"
                | "scf.yield"
                | "llvm.load"
                | "llvm.getelementptr"
        )
}

/// Returns `true` for runtime dispatch callees that only stage or inspect values without mutating user fields.
///
/// # Arguments
///
/// * `callee` - `coblang_rt_*` C ABI symbol name.
fn is_readonly_rt_callee(callee: &str) -> bool {
    matches!(
        callee,
        "coblang_rt_dec_begin"
            | "coblang_rt_dec_push_ascii"
            | "coblang_rt_dec_push_field"
            | "coblang_rt_dec_neg"
            | "coblang_rt_dec_binop"
            | "coblang_rt_dec_cmp"
            | "coblang_rt_disp_begin"
            | "coblang_rt_disp_push_raw"
            | "coblang_rt_disp_push_field"
            | "coblang_rt_disp_push_hex"
            | "coblang_rt_disp_flush"
            | "coblang_rt_cmp_alpha"
            | "coblang_rt_cmp_alpha_ex"
            | "coblang_rt_class_check"
            | "coblang_rt_class_custom"
    )
}
