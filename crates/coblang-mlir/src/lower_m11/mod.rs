//! Lowering of Milestone M11 pointers (`USAGE POINTER` / `PROGRAM-POINTER`), `ADDRESS OF`,
//! `BASED` / `LINKAGE` indirect base pointers, `SET` pointer/address/entry operations,
//! `ALLOCATE`, and `FREE` from HIR to `cobol` MLIR.

#![forbid(unsafe_code)]

/// Submodule `anylen_and_wire` of `lower_m11`.
pub mod anylen_and_wire;
/// Submodule `arg_marshaling` of `lower_m11`.
pub mod arg_marshaling;
/// Submodule `call_resolution` of `lower_m11`.
pub mod call_resolution;
/// Submodule `cancel_and_chain` of `lower_m11`.
pub mod cancel_and_chain;
/// Submodule `pointers_and_alloc` of `lower_m11`.
pub mod pointers_and_alloc;
/// Submodule `static_consts` of `lower_m11`.
mod static_consts;

use melior::ir::Value;

pub(crate) use self::anylen_and_wire::{
    emit_cancel_pending_global, emit_external_roots_startup, emit_m11_program_entry_prologue,
    lower_free_stmt,
};
#[cfg(test)]
use self::anylen_and_wire::{find_unquoted_period, is_local_storage_or_index_root};
#[cfg(test)]
use self::arg_marshaling::{is_contained_ancestor, pack_explicit_attr_hi_bits};
pub(crate) use self::arg_marshaling::{
    lower_dynamic_call_target, lower_m11_call_stmt, lower_m11_cancel_stmt,
    lower_m11_omitted_condition, place_has_dynamic_odo, resolve_in_module_callee,
};
#[cfg(test)]
use self::call_resolution::drop_one_unpatched_disp;
pub(crate) use self::call_resolution::{
    emit_entry_seed_alloca, emit_returning_item_sync, emit_udf_returning_len_sync,
};
pub(crate) use self::cancel_and_chain::{effective_place_call_len, lower_single_call_arg};
pub(crate) use self::pointers_and_alloc::{
    apply_based_root_value_image, emit_item_base_ptr, emit_ptr_to_i64, eval_address_of_place,
    is_pointer_compare_pair, lower_allocate_stmt, lower_pointer_compare_cond,
    lower_set_pointer_stmt, select_null_if_base_null,
};

/// Null-pointer check policy when resolving an `RootBackingKind::IndirectBasePointer` item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum NullPtrPolicy {
    /// Emit `@coblang_rt_check_based` before dereference (`EC-DATA-PTR-NULL`).
    CheckNonNull,
    /// Allow `NULL` base pointer when computing `ADDRESS OF item` (ISO 2023 `NULL` propagation).
    AllowNullForAddressOf,
}

/// Strongly-typed set tracking live, parented MLIR `Operation` raw addresses already rewritten
/// by `visit_and_rewrite_block_ops`.
///
/// Operations detached and destroyed via `remove_from_parent` MUST go through
/// [`Self::evict_and_remove`] so their freed C++ heap addresses are removed before destruction
/// and cannot collide with later allocations (allocator ABA).
#[derive(Default)]
struct PatchedOpSet {
    /// Raw `MlirOperation.ptr` addresses of currently live, parented operations.
    live_addrs: std::collections::BTreeSet<usize>,
}

/// Compile-time metadata tracked per `ModuleLowerState` for nested visibility, `AS` aliases,
/// `INITIAL`/`CHAINING` markers, and post-lowering `ANY LENGTH` / `POINTER` / `NARG` IR fixups.
#[derive(Default)]
pub(crate) struct ModuleM11UnitRules {
    /// Active `ProgramUnitId` whose SSA fixup maps are currently populated.
    active_unit_id: Option<u32>,
    /// Map of `child_canon_sym -> (parent_canon_sym, is_common)` for all nested programs in tree.
    contained: std::collections::BTreeMap<String, (String, bool)>,
    /// Exact-case `(parent_canon_opt, external_or_orig_name) -> canon_sym` for `AS "..."` / nested resolution.
    scoped_names: Vec<(Option<String>, String, String, bool)>,
    /// Canonical symbols of non-recursive `IS INITIAL` programs or `CHAINING` programs.
    guarded_targets: std::collections::BTreeSet<String>,
    /// Emitted marker symbol names to avoid duplicate `CobolProgramOp` wrappers.
    emitted_markers: std::collections::BTreeSet<String>,
    /// Registered `(prog_id, item_id)` pairs declared `ANY LENGTH` / `ANY NUMERIC`.
    any_len_items: std::collections::BTreeSet<(u32, u32)>,
    /// Recorded SSA pointer key -> `DataItemId` raw index for `ANY LENGTH` items.
    any_len_ssa_ptrs: std::collections::BTreeMap<usize, u32>,
    /// Recorded SSA pointer keys of unsubscripted `POINTER` / `PROGRAM-POINTER` items.
    pointer_ssa_ptrs: std::collections::BTreeSet<usize>,
    /// Recorded SSA pointer keys of `NUMBER-OF-CALL-PARAMETERS` special-register views.
    narg_ssa_ptrs: std::collections::BTreeSet<usize>,
    /// Live MLIR `Operation` handles already rewritten by `visit_and_rewrite_block_ops`.
    patched_ops: PatchedOpSet,
}

/// Pair of optional `(narg_spec, alpha_spec)` static constant descriptor `(sym_name, byte_len)` handles.
type FixupSpecPair<'a> = (Option<&'a (String, u32)>, Option<&'a (String, u32)>);

/// Compile-time resolution outcome for a literal `CALL` target inside the active compilation unit.
pub(crate) enum InModuleCallResolution {
    /// Target is a visible, unguarded in-module COBOL program `(canon_sym, target_orig)`.
    StaticVisible(String, String),
    /// Target exists only as a hidden contained program in this compilation unit (`0033` / `0034`).
    HiddenContained,
    /// Route through standard dynamic `CallInvoke`.
    DynamicDispatch,
}

/// Unpacked field-attribute properties `(ftype, digits, scale, signed, sep, lead, just, be, real_bin)`.
type RawExplicitAttrTuple = (u8, u8, i16, bool, bool, bool, bool, bool, bool);

/// Whether a `BY VALUE` call parameter passes a direct machine scalar or a temporary copy buffer pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ByValCopyMode {
    /// Direct pointer/scalar word (no temporary copy pointer bit).
    DirectWord,
    /// Temporary copy buffer pointer passed in the call argument slot (`bit 57`).
    CopyBufferPtr,
}

/// Common SSA pointers, record bounds, and organization flags for an `FD` `X"91"` bridge descriptor.
struct FdX91BridgeCommon<'ctx, 'b> {
    /// Two-byte `FILE STATUS` storage pointer.
    status_ptr: Value<'ctx, 'b>,
    /// Encoded file connector `(spec_ptr, spec_len)` slice.
    spec_slice: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    /// Dynamic `ASSIGN` `(ptr, len)` slice.
    dyn_assign: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    /// NUL-terminated `SELECT` name pointer.
    sel_ptr: Value<'ctx, 'b>,
    /// Stack `CobField` pointer for the `ASSIGN` target.
    assign_fld_ptr: Value<'ctx, 'b>,
    /// Stack `CobField` pointer for the `FD` record area.
    rec_fld_ptr: Value<'ctx, 'b>,
    /// `(min_record_bytes, max_record_bytes)` `i64` SSA pair.
    rec_bounds: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    /// Zero `i64` SSA constant.
    z64: Value<'ctx, 'b>,
    /// Encoded `(org_code, acc_code, opt_word)` file mode tuple.
    mode_codes: (u64, u64, u64),
    /// `1` when `fc.organization` is `LineSequential`, else `0`.
    is_line_seq: i64,
}

/// Unit tests for `lower_m11`.
#[cfg(test)]
mod tests;
