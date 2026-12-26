//! Lowering pass from `VerifiedCobolMlirModule` to `LoweredLlvmMlirModule` (`llvm` MLIR 20 dialect).

/// Submodule `block_rewriter` of `lower_to_llvm`.
mod block_rewriter;
/// Submodule `entry_and_globals` of `lower_to_llvm`.
mod entry_and_globals;
/// Submodule `op_lowering` of `lower_to_llvm`.
mod op_lowering;
/// Submodule `op_lowering_part2` of `lower_to_llvm`.
mod op_lowering_part2;
/// Submodule `runtime_decls` of `lower_to_llvm`.
mod runtime_decls;

use crate::cfg_perform::ProgramPerformPlan;
use crate::context::CobolMlirContext;
use crate::ops::llvm_ptr_type;
use coblang_common::{PointerByteWidth, TargetEndianness, TargetOsFamily};
use melior::ir::attribute::{FlatSymbolRefAttribute, StringAttribute};
use melior::ir::block::BlockLike;
use melior::ir::operation::{OperationBuilder, OperationLike};
use melior::ir::r#type::FunctionType;
use melior::ir::{
    Attribute, BlockRef, Identifier, Location, Module, Operation, OperationRef, Region, Type,
    Value, ValueLike,
};

use self::block_rewriter::rewrite_single_op;
pub use self::entry_and_globals::classify_storage_linkage_scope;
pub use self::op_lowering::{decode_mangled_cobol_prog_suffix, decode_upper_hex_nibble};
pub use self::op_lowering_part2::build_global_ctors_attrs;
use self::runtime_decls::build_op;
pub use self::runtime_decls::{
    lower_cobol_to_llvm_mlir, lower_cobol_to_llvm_mlir_for_target, run_llvm_lowering_pipeline,
};

/// Controls whether `@main(i32 %arg_count, !llvm.ptr %arg_values) -> i32` is synthesized in the lowered module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MainEntryMode {
    /// Emit C `@main` entrypoint initializing runtime, calling primary COBOL program, and tidying up (`-x`).
    EmitMain,
    /// Omit `@main` (`-c`, `-S`, `-m`, `-shared`).
    OmitMain,
}

/// Typestate-verified MLIR module lowered completely into the `llvm` dialect, ready for `mlirTranslateModuleToLLVMIR`.
#[derive(Debug)]
pub struct LoweredLlvmMlirModule<'ctx> {
    /// Verified `llvm`-dialect `melior` module.
    module: Module<'ctx>,
}

/// Mutable state while lowering `cobol.*` operations into standard + `llvm` MLIR dialects.
#[derive(Debug)]
pub struct LlvmRewriteState<'ctx> {
    /// Owning MLIR context.
    pub(crate) ctx: &'ctx CobolMlirContext,
    /// Output module receiving `llvm.mlir.global` and `func.func` operations.
    pub(crate) out_module: Module<'ctx>,
    /// Target pointer and `usize` / `size_t` byte width (`Bytes4` on `wasm32-*`, `Bytes8` on 64-bit).
    pub(crate) target_ptr_width: PointerByteWidth,
    /// Target OS family (`Wasi`, `WasmFreestanding`, `Linux`, `MacOs`, `Windows`, or `OtherUnix`).
    pub(crate) target_os: TargetOsFamily,
    /// Target memory byte order (`Little` vs `Big`).
    pub(crate) target_endianness: TargetEndianness,
    /// Declared external runtime function input parameter types keyed by symbol name.
    pub(crate) rt_fn_sigs: std::collections::BTreeMap<String, Vec<Type<'ctx>>>,
    /// Pending `(symbol_name, param_types, result_types)` external runtime declarations materialized on demand.
    pub(crate) rt_fn_decls: Vec<(String, Vec<Type<'ctx>>, Vec<Type<'ctx>>)>,
    /// Counter for dynamic-call module-name constant globals.
    dyn_name_counter: u32,
    /// Set of `cobol.storage` symbol names present in the verified input module.
    pub(crate) defined_globals: std::collections::BTreeSet<String>,
    /// Per-program `PERFORM ... THRU` / paragraph dispatcher plans.
    pub(crate) perform_plans: std::collections::BTreeMap<String, ProgramPerformPlan>,
    /// Statically compiled `(prog_sym, raw_c_alias, has_cancel_hook)` entries registered in `@__coblang_register_tu`.
    pub(crate) registered_tu_progs: Vec<(String, String, bool)>,
    /// Canonical program symbols marked non-recursive `IS INITIAL` (`__coblang_nonrec_init_*`).
    pub(crate) nonrec_init_syms: std::collections::BTreeSet<String>,
    /// Canonical program symbols marked `PROCEDURE DIVISION CHAINING` (`__coblang_chaining_*`).
    pub(crate) chaining_syms: std::collections::BTreeSet<String>,
    /// Set of public `__coblang_prog_<ENC>` / `__coblang_cancel_<ENC>` symbols already defined in `out_module`.
    pub(crate) defined_prog_wrappers: std::collections::BTreeSet<String>,
    /// Emitted C-ABI alias function signatures keyed by `raw_c_alias` for `@__coblang_register_tu`.
    pub(crate) c_alias_fn_types: std::collections::BTreeMap<String, FunctionType<'ctx>>,
}

/// Terminator emission state of the active LLVM basic block inside [`FnCursor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum BlockTermination {
    /// Active block does not yet end with a control-flow terminator.
    Open,
    /// Active block already ends with a control-flow terminator (`cf.br` / `cf.cond_br`).
    Terminated,
}

/// Logical role of a coalesced entry-block scratch `llvm.alloca` slot inside [`FnCursor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ScratchSlotRole {
    /// Output pointer slot for `coblang_rt_trim`.
    TrimOutPtr,
    /// Output byte-length slot for `coblang_rt_trim`.
    TrimOutLen,
    /// Operand pointer array for `coblang_rt_display`.
    DisplayPtrs,
    /// Operand byte-length array for `coblang_rt_display`.
    DisplayLens,
    /// Operand kind-tag array for `coblang_rt_display`.
    DisplayKinds,
    /// Operand scale array for `coblang_rt_display`.
    DisplayScales,
}

/// Active per-function rewrite cursor tracking SSA value remapping and control-flow blocks.
#[derive(Debug)]
pub struct FnCursor<'a, 'ctx> {
    /// Function body region owning all basic blocks.
    pub(crate) region: &'a Region<'ctx>,
    /// Function entry block hosting coalesced static `llvm.alloca` slots (avoiding dynamic `__chkstk`).
    entry_block: BlockRef<'ctx, 'a>,
    /// Chronological insertion cursor inside `entry_block` preserving SSA dominance for hoisted constants/allocas.
    last_entry_insert: OperationRef<'ctx, 'a>,
    /// Dedicated function exit block (`load @rc_slot` + `func.return`).
    pub(crate) exit_block: BlockRef<'ctx, 'a>,
    /// Current insertion block.
    pub(crate) current_block: BlockRef<'ctx, 'a>,
    /// Whether `current_block` is still open or already ends with a control-flow terminator.
    pub(crate) termination: BlockTermination,
    /// Owning `RETURN-CODE` global symbol name.
    rc_slot_sym: String,
    /// Remapped `MlirValue.ptr -> lowered_ssa_val` table (`O(1)` lookup on large programs).
    ssa_values: std::collections::HashMap<usize, Value<'ctx, 'a>>,
    /// Coalesced entry-block scratch `llvm.alloca` pool keyed by `(role, element_count)`.
    reusable_allocas: std::collections::BTreeMap<(ScratchSlotRole, i64), Value<'ctx, 'a>>,
    /// Set of lowered SSA value pointers emitted as `arith.constant` inside `entry_block`.
    entry_constants: std::collections::BTreeSet<usize>,
    /// Fallback `i32` zero value in the entry block for infallible result unwrapping.
    pub(crate) zero_i32: Value<'ctx, 'a>,
    /// Fallback `!llvm.ptr` null value in the entry block for infallible result unwrapping.
    pub(crate) null_ptr: Value<'ctx, 'a>,
    /// Base program symbol prefix (`"cobol_entry_PROG"`) used by `cobol.perform_range`.
    pub(crate) prog_base_sym: String,
    /// Optional 4-byte `i32` stack slot (`0` fallthrough, `-1` `GOBACK`, `>=1` `GO TO`, `<=-2` `EXIT SECTION`).
    pub(crate) para_goback_slot: Option<Value<'ctx, 'a>>,
    /// Active break block for `EXIT PERFORM`.
    pub(crate) perform_break_block: Option<BlockRef<'ctx, 'a>>,
    /// Active latch/step block for `EXIT PERFORM CYCLE`.
    pub(crate) perform_cycle_block: Option<BlockRef<'ctx, 'a>>,
    /// Active sentence-end block for `NEXT SENTENCE`.
    pub(crate) sentence_exit_block: Option<BlockRef<'ctx, 'a>>,
    /// Remapped operands captured from the most recently lowered `scf.yield` inside an `scf.if` branch.
    pending_scf_yield: Vec<Value<'ctx, 'a>>,
}

/// Appends `op` to `block` and returns its first SSA result (or `fallback`).
///
/// # Arguments
///
/// * `block` - Target block.
/// * `op` - Operation to append.
/// * `fallback` - Dominated fallback value.
pub(crate) fn append_res0<'ctx, 'a>(
    block: BlockRef<'ctx, 'a>,
    op: Operation<'ctx>,
    fallback: Value<'ctx, 'a>,
) -> Value<'ctx, 'a> {
    block
        .append_operation(op)
        .result(0)
        .map_or(fallback, Into::into)
}

/// Resolves operand `idx` of `op` through `cursor.ssa_values`.
///
/// # Arguments
///
/// * `op` - Source operation.
/// * `idx` - Zero-based operand index.
/// * `cursor` - Function cursor.
/// * `fallback` - Dominated fallback value.
pub(crate) fn op_in<'ctx, 'a>(
    op: OperationRef<'ctx, 'a>,
    idx: usize,
    cursor: &FnCursor<'a, 'ctx>,
    fallback: Value<'ctx, 'a>,
) -> Value<'ctx, 'a> {
    op.operand(idx)
        .map_or(fallback, |v| remap_val(cursor, v, fallback))
}

/// Host [`TargetOsFamily`] used when no explicit `--target=<triple>` override is supplied.
#[cfg(windows)]
const HOST_TARGET_OS_FAMILY: TargetOsFamily = TargetOsFamily::Windows;

/// Host [`TargetOsFamily`] used when no explicit `--target=<triple>` override is supplied.
#[cfg(target_os = "macos")]
const HOST_TARGET_OS_FAMILY: TargetOsFamily = TargetOsFamily::MacOs;

/// Host [`TargetOsFamily`] used when no explicit `--target=<triple>` override is supplied.
#[cfg(all(not(windows), not(target_os = "macos")))]
const HOST_TARGET_OS_FAMILY: TargetOsFamily = TargetOsFamily::Linux;

/// Top-level storage and program metadata collected prior to LLVM dialect rewriting.
struct ScannedModuleSymbols {
    /// Set of `cobol.storage` global symbol names defined in this module.
    defined_globals: std::collections::BTreeSet<String>,
    /// Collected `(prog_sym, raw_c_alias, is_top_program)` entries for `@__coblang_register_tu`.
    registered_tu_progs: Vec<(String, String, bool)>,
    /// Set of `__coblang_prog_*` symbols tagged `IS INITIAL` / non-recursive.
    nonrec_init_syms: std::collections::BTreeSet<String>,
    /// Set of `__coblang_prog_*` symbols tagged with `PROCEDURE DIVISION CHAINING`.
    chaining_syms: std::collections::BTreeSet<String>,
}

/// Reads a string attribute `key` from `op`, returning `""` if absent.
///
/// # Arguments
///
/// * `op` - Operation reference.
/// * `key` - Attribute name.
pub(crate) fn read_str_attr(op: OperationRef<'_, '_>, key: &str) -> String {
    let printed = op
        .attribute(key)
        .ok()
        .and_then(|a| StringAttribute::try_from(a).ok())
        .map_or_default(|s| Attribute::from(s).to_string());
    printed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(&printed)
        .to_owned()
}

/// Reads a signed integer attribute `key` from `op` by parsing its canonical decimal prefix.
///
/// # Arguments
///
/// * `op` - Operation reference.
/// * `key` - Attribute name.
pub(crate) fn read_i64_attr(op: OperationRef<'_, '_>, key: &str) -> i64 {
    let text = op.attribute(key).ok().map_or_default(|a| a.to_string());
    let num_part = text.split(':').next().unwrap_or("0").trim();
    num_part.parse::<i64>().unwrap_or(0)
}

/// Parses a `DenseI32ArrayAttribute` (`array<i32: ...>`) into `Vec<i32>`.
///
/// # Arguments
///
/// * `op` - Operation reference.
/// * `key` - Attribute name.
pub(crate) fn read_i32_array_attr(op: OperationRef<'_, '_>, key: &str) -> Vec<i32> {
    let text = op.attribute(key).ok().map_or_default(|a| a.to_string());
    let Some(after_colon) = text.split(':').nth(1) else {
        return Vec::new();
    };
    after_colon
        .trim()
        .trim_end_matches('>')
        .split(',')
        .map(|part| part.trim().parse::<i32>().unwrap_or(0))
        .collect()
}

/// Mutability mode of an emitted `[N x i8]` LLVM global storage buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum GlobalMutability {
    /// Mutable Working-Storage or Local-Storage buffer.
    Mutable,
    /// Read-only `StaticConst` literal / descriptor table (`constant` attribute attached).
    ReadOnly,
}

/// Emits `"llvm.mlir.addressof"` `@sym` into `block`, returning `!llvm.ptr`.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `block` - Target block.
/// * `sym` - Referenced global symbol.
/// * `fallback_ptr` - Fallback `!llvm.ptr` value.
/// * `loc` - Source location.
pub(crate) fn emit_addressof<'c, 'a>(
    ctx: &'c CobolMlirContext,
    block: BlockRef<'c, 'a>,
    sym: &str,
    fallback_ptr: Value<'c, 'a>,
    loc: Location<'c>,
) -> Value<'c, 'a> {
    let ptr_ty = llvm_ptr_type(ctx);
    let op = build_op(
        OperationBuilder::new("llvm.mlir.addressof", loc)
            .add_attributes(&[(
                Identifier::new(ctx.raw(), "global_name"),
                FlatSymbolRefAttribute::new(ctx.raw(), sym).into(),
            )])
            .add_results(&[ptr_ty]),
        loc,
    );
    append_res0(block, op, fallback_ptr)
}

/// Lookups a remapped SSA [`Value`] in `cursor.ssa_values`.
///
/// # Arguments
///
/// * `cursor` - Active function cursor.
/// * `old` - Source operation operand value.
/// * `fallback` - Fallback value.
pub(crate) fn remap_val<'ctx, 'a>(
    cursor: &FnCursor<'a, 'ctx>,
    old: Value<'ctx, '_>,
    fallback: Value<'ctx, 'a>,
) -> Value<'ctx, 'a> {
    cursor
        .ssa_values
        .get(&(old.to_raw().ptr as usize))
        .copied()
        .unwrap_or(fallback)
}

/// Rewrites every operation inside `src_block` into `cursor.current_block`, stopping at block termination.
///
/// # Arguments
///
/// * `src_block` - Source block inside `cobol.program` or `scf.if`.
/// * `cursor` - Active function cursor.
/// * `rw` - Module rewrite state.
pub(crate) fn rewrite_cobol_block<'a, 'ctx>(
    src_block: BlockRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &mut LlvmRewriteState<'ctx>,
) {
    let mut cur = src_block.first_operation();
    while let Some(op) = cur {
        if cursor.termination == BlockTermination::Terminated {
            break;
        }
        rewrite_single_op(op, cursor, rw);
        cur = op.next_in_block();
    }
}

/// Stack-allocated parallel arrays backing a `coblang_rt_display` invocation.
struct DisplayStackArrays<'ctx, 'a> {
    /// Stack array of operand `!llvm.ptr` pointers.
    ptrs: Value<'ctx, 'a>,
    /// Stack array of operand `i64` byte lengths.
    lens: Value<'ctx, 'a>,
    /// Stack array of operand `i8` display kind tags.
    kinds: Value<'ctx, 'a>,
    /// Stack array of operand `i16` decimal scales.
    scales: Value<'ctx, 'a>,
}

/// Static TU registration tuple `(wire_name_with_flags, prog_sym, optional_c_alias_sym, optional_cancel_sym)`.
type TuRegistrationSpec = (String, String, Option<String>, Option<String>);
