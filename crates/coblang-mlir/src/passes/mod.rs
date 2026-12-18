//! Domain-specific `cobol.*` MLIR 20 optimization passes (`Milestone M21`).
//!
//! Provides pure-safe, typestate-preserving COBOL MLIR transformations executed at `-O1`..`-Os`:
//! - [`crate::passes::const_fold_move`]: Compile-time constant `MOVE` & `PICTURE` formatting fold pass.
//! - [`crate::passes::fuse_decimal`]: Redundant pack/unpack decimal round-trip fusion pass.
//! - [`crate::passes::promote_perform`]: Static single-exit `PERFORM` -> structured `func.call` promotion pass.

/// Compile-time constant `MOVE` and `PICTURE` formatting fold pass.
pub mod const_fold_move;
/// Redundant decimal pack/unpack round-trip fusion pass.
pub mod fuse_decimal;
/// Static single-exit `PERFORM` to structured `func.call` promotion pass.
pub mod promote_perform;

use std::collections::BTreeMap;

use coblang_common::{OptimizationLevel, Result, TargetEndianness};
use melior::ir::attribute::{IntegerAttribute, StringAttribute};
use melior::ir::block::BlockLike;
use melior::ir::operation::{OperationBuilder, OperationLike};
use melior::ir::{
    Attribute, Block, BlockRef, Identifier, Location, Module, Operation, OperationRef, Region,
    RegionLike, Value, ValueLike,
};

use crate::context::CobolMlirContext;
use crate::ops::{
    CobolOpKind, CobolStorageOp, StorageKind, decode_hex_bytes, encode_hex_bytes, unwrap_built_op,
};
use crate::verifier::{VerifiedCobolMlirModule, verify_cobol_module};

pub use const_fold_move::{run_const_fold_move_pass, run_const_fold_move_pass_for_target};
pub use fuse_decimal::run_fuse_decimal_pass;
pub use promote_perform::{
    PromotablePerformPlan, analyze_promotable_performs, run_promote_perform_pass,
};

/// Provenance of a tracked SSA value inside a `cobol.program` region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SsaValueOrigin {
    /// Compile-time integer constant (`arith.constant`).
    IntConst(i64),
    /// Static byte window inside a `cobol.storage` global (`cobol.field_view`).
    FieldSlice {
        /// Referenced `cobol.storage` symbol name.
        storage_sym: String,
        /// Static byte offset from the start of `storage_sym`.
        byte_offset: u32,
        /// Declared byte length of the view.
        byte_len: u32,
    },
}

/// Dominance-ordered map from raw `MlirValue` pointer keys (`usize`) to [`SsaValueOrigin`].
pub(crate) type SsaOriginMap = BTreeMap<usize, SsaValueOrigin>;

/// Dominance-ordered map from source `MlirValue` pointer keys (`usize`) to cloned [`Value`]s.
pub(crate) type SsaRemap<'a, 'ctx> = BTreeMap<usize, Value<'ctx, 'a>>;

/// Deduplicated pool of `storage_kind == "static_const"` read-only byte globals in a module.
#[derive(Debug, Default)]
pub(crate) struct ReadOnlyConstPool {
    /// Map from `sym_name` to decoded raw initializer bytes.
    by_sym: BTreeMap<String, Vec<u8>>,
    /// Reverse deduplication map from hex-encoded payload to `sym_name`.
    by_hex: BTreeMap<String, String>,
    /// All global symbol names defined in the module (`working`, `local`, `external`, `static_const`).
    defined_syms: BTreeMap<String, String>,
    /// Monotonic counter for newly synthesized `@__cobol_const_move_<n>` globals.
    next_id: u32,
    /// Newly materialized `(sym_name, bytes)` globals to emit at the top of the rewritten module.
    pending_globals: Vec<(String, Vec<u8>)>,
    /// Target CPU native byte order used when folding target-native scalars (`COMP-5`, `COMP-1`, `COMP-2`, `FLOAT-EXTENDED`, `FLOAT-DECIMAL-*`).
    pub(crate) target_endianness: TargetEndianness,
}

impl ReadOnlyConstPool {
    /// Scans top-level `cobol.storage` operations in `module` using host default [`TargetEndianness`].
    ///
    /// # Arguments
    ///
    /// * `module` - Verified `cobol` MLIR [`Module`] to inspect.
    #[must_use]
    pub(crate) fn from_module(module: &Module<'_>) -> Self {
        Self::from_module_for_target(module, TargetEndianness::default())
    }

    /// Scans top-level `cobol.storage` operations in `module` with explicit `target_endianness`.
    ///
    /// # Arguments
    ///
    /// * `module` - Verified `cobol` MLIR [`Module`] to inspect.
    /// * `target_endianness` - Target CPU native byte order.
    #[must_use]
    pub(crate) fn from_module_for_target(
        module: &Module<'_>,
        target_endianness: TargetEndianness,
    ) -> Self {
        let mut pool = Self {
            target_endianness,
            ..Self::default()
        };
        let mut cur = module.body().first_operation();
        while let Some(op) = cur {
            let name_id = op.name();
            if name_id.as_string_ref().as_str().unwrap_or("") == CobolOpKind::Storage.op_name() {
                let sym = read_op_str_attr(op, "sym_name");
                let kind = read_op_str_attr(op, "storage_kind");
                let _ignored = pool.defined_syms.insert(sym.clone(), kind.clone());
                if kind == StorageKind::StaticConst.as_str() {
                    let bytes =
                        decode_hex_bytes(&read_op_str_attr(op, "init_hex")).unwrap_or_default();
                    let _ignored = pool.by_hex.insert(encode_hex_bytes(&bytes), sym.clone());
                    let _ignored = pool.by_sym.insert(sym, bytes);
                }
            }
            cur = op.next_in_block();
        }
        pool
    }

    /// Returns the storage kind string (`"working"`, `"local"`, `"external"`, `"static_const"`) of `sym`.
    ///
    /// # Arguments
    ///
    /// * `sym` - `cobol.storage` symbol name.
    #[must_use]
    pub(crate) fn storage_kind_of(&self, sym: &str) -> Option<&str> {
        self.defined_syms.get(sym).map(String::as_str)
    }

    /// Resolves `(ptr_val, len_val)` operands against `origins` into an exact read-only byte slice.
    ///
    /// # Arguments
    ///
    /// * `ptr_val` - Pointer SSA operand (`!llvm.ptr`).
    /// * `len_val` - Byte-length SSA operand (`i64`).
    /// * `origins` - Active [`SsaOriginMap`].
    #[must_use]
    pub(crate) fn resolve_const_bytes(
        &self,
        ptr_val: Value<'_, '_>,
        len_val: Value<'_, '_>,
        origins: &SsaOriginMap,
    ) -> Option<Vec<u8>> {
        resolve_const_int(len_val, origins)
            .and_then(|raw_len| usize::try_from(raw_len).ok())
            .and_then(|len| {
                if len == 0 {
                    return Some(Vec::new());
                }
                match origins.get(&val_key(ptr_val)) {
                    Some(SsaValueOrigin::FieldSlice {
                        storage_sym,
                        byte_offset,
                        ..
                    }) => self.by_sym.get(storage_sym).and_then(|backing| {
                        let start = *byte_offset as usize;
                        let end = start.saturating_add(len);
                        backing.get(start..end).map(<[u8]>::to_vec)
                    }),
                    _ => None,
                }
            })
    }

    /// Interns `bytes` (`len >= 1`) into a deduplicated read-only `cobol.storage` symbol.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Pre-formatted constant byte image (`!bytes.is_empty()`).
    pub(crate) fn intern_bytes(&mut self, bytes: &[u8]) -> String {
        let hex = encode_hex_bytes(bytes);
        if let Some(existing) = self.by_hex.get(&hex) {
            return existing.clone();
        }
        loop {
            let candidate = format!("__cobol_const_move_{}", self.next_id);
            self.next_id = self.next_id.saturating_add(1);
            if !self.defined_syms.contains_key(&candidate) {
                let owned = bytes.to_vec();
                let _ignored = self.defined_syms.insert(
                    candidate.clone(),
                    String::from(StorageKind::StaticConst.as_str()),
                );
                let _ignored = self.by_hex.insert(hex, candidate.clone());
                let _ignored = self.by_sym.insert(candidate.clone(), owned.clone());
                self.pending_globals.push((candidate.clone(), owned));
                return candidate;
            }
        }
    }

    /// Appends all newly interned `cobol.storage` constant globals into `out_module`.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `out_module` - Destination MLIR [`Module`].
    pub(crate) fn emit_pending_into<'c>(&self, ctx: &'c CobolMlirContext, out_module: &Module<'c>) {
        let loc = ctx.unknown_location();
        for (sym, bytes) in &self.pending_globals {
            let byte_size = u32::try_from(bytes.len()).unwrap_or(1).max(1);
            let op = unwrap_built_op(
                CobolStorageOp {
                    sym_name: sym,
                    storage_kind: StorageKind::StaticConst,
                    byte_size,
                    alignment: 1,
                    init_bytes: bytes,
                }
                .build(ctx, loc),
                loc,
            );
            let _ignored = out_module.body().append_operation(op);
        }
    }
}

/// Runs all Milestone M21 `cobol.*` MLIR optimization passes when `opt_level != OptimizationLevel::O0`.
///
/// At `-O0`, returns `verified` unchanged so unoptimized builds preserve a direct 1:1 lowering baseline.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `verified` - Verified `cobol.*` MLIR module produced from HIR.
/// * `opt_level` - Requested compiler optimization level (`-O0`..`-Os`).
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if post-pass dialect verification fails.
pub fn run_cobol_opt_passes<'ctx>(
    ctx: &'ctx CobolMlirContext,
    verified: VerifiedCobolMlirModule<'ctx>,
    opt_level: OptimizationLevel,
) -> Result<VerifiedCobolMlirModule<'ctx>> {
    run_cobol_opt_passes_for_target(ctx, verified, opt_level, TargetEndianness::default())
}

/// Runs all Milestone M21 `cobol.*` MLIR optimization passes parameterized by `target_endianness`.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `verified` - Verified `cobol.*` MLIR module produced from HIR.
/// * `opt_level` - Requested compiler optimization level (`-O0`..`-Os`).
/// * `target_endianness` - Target CPU native byte order.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if post-pass dialect verification fails.
pub fn run_cobol_opt_passes_for_target<'ctx>(
    ctx: &'ctx CobolMlirContext,
    verified: VerifiedCobolMlirModule<'ctx>,
    opt_level: OptimizationLevel,
    target_endianness: TargetEndianness,
) -> Result<VerifiedCobolMlirModule<'ctx>> {
    if opt_level == OptimizationLevel::O0 {
        return Ok(verified);
    }
    run_const_fold_move_pass_for_target(ctx, verified, target_endianness)
        .and_then(|folded| run_fuse_decimal_pass(ctx, folded))
        .and_then(|fused| run_promote_perform_pass(ctx, fused))
}

/// Returns the pointer identity (`usize`) of an MLIR [`Value`].
///
/// # Arguments
///
/// * `val` - MLIR [`Value`] handle.
#[must_use]
pub(crate) fn val_key(val: Value<'_, '_>) -> usize {
    val.to_raw().ptr as usize
}

/// Yields all [`BlockRef`]s inside region `r_idx` of `op` in region order.
///
/// # Arguments
///
/// * `op` - Region-bearing [`OperationRef`].
/// * `r_idx` - Zero-based region index.
pub(crate) fn region_blocks<'ctx, 'a>(
    op: OperationRef<'ctx, 'a>,
    r_idx: usize,
) -> impl Iterator<Item = BlockRef<'ctx, 'a>> {
    let first = op.region(r_idx).ok().and_then(|r| r.first_block());
    std::iter::successors(first, BlockLike::next_in_region)
}

/// Resolves `val` as a compile-time `i64` constant if defined by `arith.constant`.
///
/// # Arguments
///
/// * `val` - Candidate integer SSA [`Value`].
/// * `origins` - Active [`SsaOriginMap`].
#[must_use]
pub(crate) fn resolve_const_int(val: Value<'_, '_>, origins: &SsaOriginMap) -> Option<i64> {
    match origins.get(&val_key(val)) {
        Some(SsaValueOrigin::IntConst(n)) => Some(*n),
        _ => None,
    }
}

/// Records `op`'s SSA provenance in `origins` when `op` is `arith.constant` or `cobol.field_view`.
///
/// # Arguments
///
/// * `op` - Source MLIR [`OperationRef`].
/// * `origins` - Mutable [`SsaOriginMap`] updated in place.
pub(crate) fn record_ssa_origin(op: OperationRef<'_, '_>, origins: &mut SsaOriginMap) {
    let name_id = op.name();
    let op_name = name_id.as_string_ref().as_str().unwrap_or("");
    if op_name == "arith.constant" {
        for (res, val) in (0..op.result_count())
            .filter_map(|i| op.result(i).ok())
            .zip(read_op_int_attr(op, "value"))
        {
            let v: Value<'_, '_> = res.into();
            let _ignored = origins.insert(val_key(v), SsaValueOrigin::IntConst(val));
        }
    } else if op_name == CobolOpKind::FieldView.op_name() {
        for res in (0..op.result_count()).filter_map(|i| op.result(i).ok()) {
            let sym = read_op_str_attr(op, "storage_sym");
            let off = u32::try_from(read_op_int_attr(op, "byte_offset").unwrap_or(0)).unwrap_or(0);
            let len = u32::try_from(read_op_int_attr(op, "byte_len").unwrap_or(0)).unwrap_or(0);
            let v: Value<'_, '_> = res.into();
            let _ignored = origins.insert(
                val_key(v),
                SsaValueOrigin::FieldSlice {
                    storage_sym: sym,
                    byte_offset: off,
                    byte_len: len,
                },
            );
        }
    }
}

/// Reads a string attribute `key` from `op`, returning empty string when absent or non-string.
///
/// # Arguments
///
/// * `op` - MLIR [`OperationRef`] to query.
/// * `key` - Attribute name.
#[must_use]
pub(crate) fn read_op_str_attr(op: OperationRef<'_, '_>, key: &str) -> String {
    op.attribute(key)
        .ok()
        .and_then(|a| StringAttribute::try_from(a).ok())
        .map_or_else(String::new, |sa| sa.value().to_owned())
}

/// Reads a signed 64-bit integer attribute `key` from `op` (`IntegerAttribute` printed text).
///
/// # Arguments
///
/// * `op` - MLIR [`OperationRef`] to query.
/// * `key` - Attribute name.
#[must_use]
pub(crate) fn read_op_int_attr(op: OperationRef<'_, '_>, key: &str) -> Option<i64> {
    op.attribute(key)
        .ok()
        .and_then(|attr| IntegerAttribute::try_from(attr).ok())
        .and_then(|int_attr| {
            let text = Attribute::from(int_attr).to_string();
            text.split(':')
                .next()
                .unwrap_or("")
                .trim()
                .parse::<i64>()
                .ok()
        })
}

/// Builds an [`Operation`] infallibly in safe Rust, falling back to `llvm.unreachable` without panicking.
///
/// # Arguments
///
/// * `builder` - Configured `melior` [`OperationBuilder`].
/// * `loc` - Fallback [`Location`].
pub(crate) fn build_safe_op<'c>(builder: OperationBuilder<'c>, loc: Location<'c>) -> Operation<'c> {
    unwrap_built_op(builder.build(), loc)
}

/// Attaches up to 3 regions from `regions` onto `builder` (`cobol.program` / `scf.if` / `cobol.loop` / `cobol.div_rem`).
///
/// # Arguments
///
/// * `builder` - Partially constructed [`OperationBuilder`].
/// * `regions` - Owned [`Region`] list (`0..=3` entries).
pub(crate) fn attach_regions<'c>(
    builder: OperationBuilder<'c>,
    regions: Vec<Region<'c>>,
) -> OperationBuilder<'c> {
    let mut it = regions.into_iter();
    match (it.next(), it.next(), it.next()) {
        (Some(r0), None, None) => builder.add_regions([r0]),
        (Some(r0), Some(r1), None) => builder.add_regions([r0, r1]),
        (Some(r0), Some(r1), Some(r2)) => builder.add_regions([r0, r1, r2]),
        _ => builder,
    }
}

/// Appends a cloned operation shell around pre-rewritten `regions` into `dst_block` and updates `remap`.
///
/// # Arguments
///
/// * `op` - Source [`OperationRef`].
/// * `dst_block` - Destination [`BlockRef`].
/// * `remap` - Active [`SsaRemap`].
/// * `extra_attrs` - Additional or overriding `(Identifier, Attribute)` pairs.
/// * `regions` - Rewritten child [`Region`]s matching `op.region_count()`.
pub(crate) fn emit_cloned_op_shell<'a, 'ctx>(
    op: OperationRef<'ctx, '_>,
    dst_block: BlockRef<'ctx, 'a>,
    remap: &mut SsaRemap<'a, 'ctx>,
    extra_attrs: &[(Identifier<'ctx>, Attribute<'ctx>)],
    regions: Vec<Region<'ctx>>,
) {
    let name_id = op.name();
    let op_name = name_id.as_string_ref().as_str().unwrap_or("");
    let loc = op.location();

    let mapped_operands: Vec<_> = (0..op.operand_count())
        .filter_map(|idx| op.operand(idx).ok())
        .filter_map(|v| remap.get(&val_key(v)).copied())
        .collect();

    let result_types: Vec<_> = (0..op.result_count())
        .filter_map(|idx| op.result(idx).ok().map(|r| Value::from(r).r#type()))
        .collect();

    let mut attrs: Vec<(Identifier<'ctx>, Attribute<'ctx>)> = op
        .attributes()
        .filter(|(id, _)| !extra_attrs.iter().any(|(eid, _)| eid == id))
        .collect();
    attrs.extend_from_slice(extra_attrs);

    let builder = attach_regions(
        OperationBuilder::new(op_name, loc)
            .add_operands(&mapped_operands)
            .add_attributes(&attrs)
            .add_results(&result_types),
        regions,
    );
    let cloned = build_safe_op(builder, loc);
    let appended = dst_block.append_operation(cloned);
    bind_cloned_results(op, appended, remap);
}

/// Appends a new block to `dst_reg` matching `src_blk`'s block-argument signature and returns `(dst_blk, child_remap)`.
///
/// # Arguments
///
/// * `dst_reg` - Destination [`Region`].
/// * `src_blk` - Source [`BlockRef`] whose block arguments are mirrored.
/// * `loc` - Block argument [`Location`].
/// * `parent_remap` - Enclosing [`SsaRemap`] inherited by `dst_blk`.
pub(crate) fn append_block_preserving_args<'r, 'p: 'r, 'ctx>(
    dst_reg: &'r Region<'ctx>,
    src_blk: BlockRef<'ctx, '_>,
    loc: Location<'ctx>,
    parent_remap: &SsaRemap<'p, 'ctx>,
) -> (BlockRef<'ctx, 'r>, SsaRemap<'r, 'ctx>) {
    let mut child_remap: SsaRemap<'r, 'ctx> = parent_remap.iter().map(|(&k, &v)| (k, v)).collect();
    let arg_sig: Vec<(melior::ir::Type<'ctx>, Location<'ctx>)> = (0..src_blk.argument_count())
        .filter_map(|i| {
            src_blk
                .argument(i)
                .ok()
                .map(|a| (Value::from(a).r#type(), loc))
        })
        .collect();
    let dst_blk = dst_reg.append_block(Block::new(&arg_sig));
    for i in 0..arg_sig.len() {
        let _ignored = src_blk
            .argument(i)
            .ok()
            .zip(dst_blk.argument(i).ok())
            .map(|(sa, da)| child_remap.insert(val_key(Value::from(sa)), Value::from(da)));
    }
    (dst_blk, child_remap)
}

/// Clones `op` (including all attributes, operands, results, and nested single-block regions) into `dst_block`,
/// updating `remap` with newly produced SSA result values.
///
/// # Arguments
///
/// * `op` - Source [`OperationRef`] to clone.
/// * `dst_block` - Destination [`BlockRef`] receiving the cloned operation.
/// * `remap` - Active [`SsaRemap`] mapping source SSA values to cloned SSA values.
/// * `extra_attrs` - Additional `(Identifier, Attribute)` pairs appended or overriding existing keys.
pub(crate) fn clone_op_into_block<'a, 'ctx>(
    op: OperationRef<'ctx, '_>,
    dst_block: BlockRef<'ctx, 'a>,
    remap: &mut SsaRemap<'a, 'ctx>,
    extra_attrs: &[(Identifier<'ctx>, Attribute<'ctx>)],
) {
    let mut cloned_regions = Vec::with_capacity(op.region_count());
    for r_idx in 0..op.region_count() {
        let new_reg = Region::new();
        for src_blk in region_blocks(op, r_idx) {
            let (dst_blk, mut child_remap) =
                append_block_preserving_args(&new_reg, src_blk, op.location(), remap);
            let mut inner_op = src_blk.first_operation();
            while let Some(child) = inner_op {
                clone_op_into_block(child, dst_blk, &mut child_remap, &[]);
                inner_op = child.next_in_block();
            }
        }
        cloned_regions.push(new_reg);
    }
    emit_cloned_op_shell(op, dst_block, remap, extra_attrs, cloned_regions);
}

/// Records result-by-result SSA mappings from `src_op` to `appended_op` inside `remap`.
///
/// # Arguments
///
/// * `src_op` - Original source operation.
/// * `appended_op` - Newly appended destination operation.
/// * `remap` - Mutable [`SsaRemap`] updated in place.
pub(crate) fn bind_cloned_results<'a, 'ctx>(
    src_op: OperationRef<'ctx, '_>,
    appended_op: OperationRef<'ctx, 'a>,
    remap: &mut SsaRemap<'a, 'ctx>,
) {
    for (old_res, new_res) in (0..src_op.result_count())
        .filter_map(|idx| src_op.result(idx).ok().zip(appended_op.result(idx).ok()))
    {
        let old_v: Value<'ctx, '_> = old_res.into();
        let new_v: Value<'ctx, 'a> = new_res.into();
        let _ignored = remap.insert(val_key(old_v), new_v);
    }
}

/// Re-verifies a transformed `cobol.*` [`Module`] into [`VerifiedCobolMlirModule`].
///
/// # Arguments
///
/// * `module` - Rewritten `cobol` MLIR [`Module`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::MlirVerification`] if verification fails.
pub(crate) fn finish_pass_module(module: Module<'_>) -> Result<VerifiedCobolMlirModule<'_>> {
    verify_cobol_module(module)
}
