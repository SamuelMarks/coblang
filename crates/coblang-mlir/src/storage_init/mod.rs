//! Compile-time Working-Storage / Local-Storage layout grouping, initial `VALUE` byte encoding,
//! `RuntimeFieldSpec` builders, and `INITIALIZE` plan construction for `coblang-mlir`.

/// Submodule `slab_planner` of `storage_init`.
mod slab_planner;
/// Submodule `value_encoder` of `storage_init`.
mod value_encoder;

use coblang_common::DataItemId;
use coblang_hir::HirType;
use coblang_rt_core::desc_codec::RuntimeFieldSpec;

pub use self::slab_planner::{
    build_program_storage_plan, build_program_storage_plan_with_owners, is_item_under_redefines,
    make_runtime_field_spec, required_type_alignment, resolved_item_elem_byte_size,
};
#[cfg(test)]
use self::slab_planner::{
    encode_default_category_bytes_for_endian, encode_target_index_bytes, is_udf_unit_in_source,
};
pub use self::value_encoder::{
    build_serialized_init_plan, build_serialized_table_sort_plan, encode_const_into_slice,
    enumerate_subscripted_init_plans, format_hir_decimal_ascii, parse_scientific_or_decimal,
    program_collation_extremes,
};
#[cfg(test)]
use self::value_encoder::{
    build_serialized_init_plan_for_outer, encode_const_for_program,
    encode_const_into_slice_for_endian, subtree_has_table_values,
};

/// Resolved storage location of a Data Division item inside its root `01` / `77` buffer.
#[derive(Debug, Clone)]
pub struct ResolvedItemStorage {
    /// Global `cobol.storage` symbol of the owning root `01` / `77` buffer.
    pub root_storage_sym: String,
    /// Root `DataItemId` (`REDEFINES` at `01`/`77` shares the primary root ID).
    pub root_id: DataItemId,
    /// Index into `ProgramStoragePlan::roots`.
    pub root_idx: usize,
    /// Static byte offset of element `(1, 1, ...)` from the start of `root_storage_sym`.
    pub base_byte_offset: u32,
    /// Static byte length of a single occurrence (`>= 1`).
    pub elem_byte_len: u32,
    /// Resolved `RuntimeFieldSpec` for this item.
    pub field_spec: RuntimeFieldSpec,
}

/// Threshold (`64 KiB`) above which root `01`/`77` buffers use `.bss` `zeroinitializer` + startup `InitExec`.
const MAX_INLINE_INIT_IMAGE_BYTES: u32 = 65_536;

/// Threshold (`1 KiB`) above which uniform-byte direct `01`/`77` buffers use `.bss` `zeroinitializer` + `llvm.intr.memset` (`memory.fill` on WASM).
pub const MIN_UNIFORM_FILL_BSS_BYTES: u32 = 1_024;

/// Compile-time vs startup-`.bss` initialization strategy for a [`RootStorageRecord`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootInitStrategy {
    /// Inline `.data` byte image (`<= 64 KiB`, or `<= 1 KiB` when uniform).
    StaticImage(Vec<u8>),
    /// Zero-initialized `.bss` array (`byte_size > 1 KiB`) filled with a single uniform `fill_byte` via `llvm.intr.memset`.
    UniformFillBss {
        /// Full root storage byte size.
        byte_size: u32,
        /// Uniform initialization byte (`0x00`, `0x20` `SPACES`, `0x30` `'0'`, etc.).
        fill_byte: u8,
    },
    /// Zero-initialized `.bss` array (`byte_size > 64 KiB`) initialized once at program entry via `plan_bytes`.
    DeferredBss {
        /// Full root storage byte size.
        byte_size: u32,
        /// Serialized `DecodedInitPlan` restoring all defaults and `VALUE` clauses.
        plan_bytes: Vec<u8>,
    },
}

/// Backing representation of a [`RootStorageRecord`] in generated MLIR/LLVM storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RootBackingKind {
    /// Direct `[byte_size x i8]` storage buffer (`WORKING-STORAGE` / `LOCAL-STORAGE`).
    DirectBuffer,
    /// Inherited `IS GLOBAL` storage buffer already emitted by an enclosing ancestor program.
    InheritedGlobalBuffer,
    /// 8-byte `!llvm.ptr` dynamic base-pointer slot (`BASED` / `LINKAGE SECTION`), initially `NULL`.
    IndirectBasePointer,
    /// 8-byte `!llvm.ptr` slot bound at program entry to a run-unit `IS EXTERNAL` segment.
    ExternalPointer,
}

/// Root `01` / `77` storage allocation emitted as a `cobol.storage` global.
#[derive(Debug, Clone)]
pub struct RootStorageRecord {
    /// Global symbol name (`__cobol_ws_<prog>_<id>`).
    pub sym_name: String,
    /// Primary `01` / `77` `DataItemId`.
    pub root_id: DataItemId,
    /// Direct buffer, inherited global, or 8-byte pointer slot.
    pub backing: RootBackingKind,
    /// Canonical or explicit `AS` segment name when `backing == RootBackingKind::ExternalPointer`.
    pub external_name: Option<String>,
    /// Required byte alignment (`1`, `2`, `4`, `8`, or `16`).
    pub alignment: u32,
    /// Total byte size of this root allocation (`>= 1`).
    pub byte_size: u32,
    /// Byte offsets of non-`REDEFINES` 8-byte pointer leaves (zeroed on ISO 2023 Rule 9 `ALLOCATE based-var`).
    pub pointer_zero_offsets: Vec<u32>,
    /// Static byte image or deferred `.bss` startup plan.
    pub init: RootInitStrategy,
}

/// Complete lowered storage map for one `HirProgram`.
#[derive(Debug, Default)]
pub struct ProgramStoragePlan {
    /// Root `01` / `77` `cobol.storage` allocations in declaration order.
    pub roots: Vec<RootStorageRecord>,
    /// Per-`DataItemId` resolved location (`index == item.id.as_u32() as usize`).
    pub items: Vec<Option<ResolvedItemStorage>>,
}

/// Reverses `slice` in place when `ty` uses target-native scalar endianness and `target_endianness` differs from the compiler host.
///
/// # Arguments
///
/// * `slice` - Encoded scalar bytes written in compiler-host endianness.
/// * `ty` - Target [`HirType`].
/// * `target_endianness` - Target CPU native byte order.
pub(crate) fn adjust_host_encoded_native_scalar(
    slice: &mut [u8],
    ty: &HirType,
    target_endianness: coblang_common::TargetEndianness,
) {
    if target_endianness != coblang_common::TargetEndianness::default()
        && matches!(
            ty,
            HirType::BinaryInt {
                endian: coblang_hir::BinaryEndianness::Native,
                ..
            } | HirType::FloatBinary { .. }
                | HirType::FloatDecimal { .. }
        )
    {
        slice.reverse();
    }
}

/// Pre-encoded `INITIALIZE ... TO VALUE` plan associated with one outer table element offset.
#[derive(Debug)]
pub struct SubscriptedInitPlan {
    /// Byte offset of the outer subscripted element relative to the unsubscripted table base.
    pub rel_offset: u32,
    /// Serialized `DecodedInitPlan` payload for that element coordinate.
    pub plan_bytes: Vec<u8>,
}

/// Unit tests for `storage_init`.
#[cfg(test)]
mod tests;
