//! Lowering pass from `VerifiedCobolMlirModule` to `LoweredLlvmMlirModule` (`llvm` MLIR 20 dialect).

use coblang_common::{
    CoblangError, LlvmToolchainVersion, OptimizationLevel, PointerByteWidth, Result,
    StorageLinkageScope, TargetArch, TargetEndianness, TargetOsFamily,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::llvm::attributes::{Linkage, linkage};
use melior::dialect::llvm::{AllocaOptions, LoadStoreOptions};
use melior::dialect::{arith, cf, func, llvm};
use melior::ir::attribute::{
    BoolAttribute, DenseElementsAttribute, DenseI32ArrayAttribute, FlatSymbolRefAttribute,
    IntegerAttribute, StringAttribute, TypeAttribute,
};
use melior::ir::block::BlockLike;
use melior::ir::operation::{OperationBuilder, OperationLike};
use melior::ir::r#type::{FunctionType, IntegerType, RankedTensorType};
use melior::ir::{
    Attribute, Block, BlockRef, Identifier, Location, Module, Operation, OperationRef, Region,
    RegionLike, Type, Value, ValueLike,
};
use melior::pass::{PassManager, conversion, transform};

use crate::cfg_perform::{
    ACTION_GOBACK, ProgramPerformPlan, collect_program_perform_plans, emit_all_perform_dispatchers,
    lower_alter_cfg, lower_flow_exit_cfg, lower_goto_cfg, lower_loop_cfg, lower_perform_range_cfg,
    lower_sentence_cfg,
};
use crate::context::CobolMlirContext;
use crate::ops::{CobolOpKind, decode_hex_bytes, llvm_ptr_type};
use crate::verifier::VerifiedCobolMlirModule;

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

impl<'ctx> LoweredLlvmMlirModule<'ctx> {
    /// Borrows the lowered [`Module`].
    #[must_use]
    pub const fn as_module(&self) -> &Module<'ctx> {
        &self.module
    }

    /// Formats the lowered `llvm` MLIR module as textual MLIR IR (`--emit-mlir-llvm`).
    #[must_use]
    pub fn to_mlir_text(&self) -> String {
        self.module.as_operation().to_string()
    }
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

impl<'ctx> LlvmRewriteState<'ctx> {
    /// Returns the MLIR integer type corresponding to target `usize` / `size_t` (`i32` on `wasm32-*`, `i64` on 64-bit).
    #[must_use]
    pub(crate) fn usize_ty(&self) -> Type<'ctx> {
        IntegerType::new(self.ctx.raw(), self.target_ptr_width.bit_width()).into()
    }

    /// Returns the process-exit runtime symbol name (`"posix_exit"` on WebAssembly targets, `"exit"` elsewhere).
    #[must_use]
    pub(crate) const fn exit_fn_sym(&self) -> &'static str {
        if matches!(
            self.target_os,
            TargetOsFamily::Wasi | TargetOsFamily::WasmFreestanding
        ) {
            "posix_exit"
        } else {
            "exit"
        }
    }

    /// Coerces an integer SSA value (`i32` or `i64`) to target `usize_ty` (`i32` on `Bytes4`, `i64` on `Bytes8`).
    ///
    /// # Arguments
    ///
    /// * `val` - Source integer SSA value.
    /// * `block` - Target insertion block.
    /// * `fallback` - Dominated fallback SSA value.
    /// * `loc` - Source location.
    pub(crate) fn coerce_to_usize<'a>(
        &self,
        val: Value<'ctx, 'a>,
        block: BlockRef<'ctx, 'a>,
        fallback: Value<'ctx, 'a>,
        loc: Location<'ctx>,
    ) -> Value<'ctx, 'a> {
        let uty = self.usize_ty();
        if val.r#type() == uty {
            val
        } else {
            append_res0(block, arith::trunci(val, uty, loc), fallback)
        }
    }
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

/// Records remapped SSA results of `op` into `cursor.ssa_values`.
///
/// # Arguments
///
/// * `op` - Source operation.
/// * `new_vals` - Lowered SSA values corresponding to `op`'s results.
/// * `cursor` - Active function cursor.
fn record_ssa_results<'ctx, 'a>(
    op: OperationRef<'ctx, 'a>,
    new_vals: &[Value<'ctx, 'a>],
    cursor: &mut FnCursor<'a, 'ctx>,
) {
    for (idx, old_r) in (0..op.result_count()).filter_map(|i| op.result(i).ok().map(|r| (i, r))) {
        let mapped = new_vals.get(idx).copied().unwrap_or(cursor.zero_i32);
        let raw_v: Value<'ctx, 'a> = old_r.into();
        let _ignored = cursor
            .ssa_values
            .insert(raw_v.to_raw().ptr as usize, mapped);
    }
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

/// Lowers a [`VerifiedCobolMlirModule`] into a [`LoweredLlvmMlirModule`] at `opt_level` for the host target.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `verified` - Verified `cobol`-dialect module.
/// * `opt_level` - Optimization level (`O0`..`Oz`).
/// * `main_mode` - Whether to emit `@main`.
///
/// # Errors
///
/// Returns [`CoblangError::MlirPassExecution`] if the MLIR pass pipeline fails, or
/// [`CoblangError::MlirVerification`] if post-lowering `llvm` verification fails.
pub fn lower_cobol_to_llvm_mlir<'ctx>(
    ctx: &'ctx CobolMlirContext,
    verified: &VerifiedCobolMlirModule<'ctx>,
    opt_level: OptimizationLevel,
    main_mode: MainEntryMode,
) -> Result<LoweredLlvmMlirModule<'ctx>> {
    lower_cobol_to_llvm_mlir_for_target(ctx, verified, opt_level, main_mode, None)
}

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

/// Scans top-level `cobol.storage` and `cobol.program` operations in `module`.
///
/// # Arguments
///
/// * `module` - Verified `cobol`-dialect [`Module`] to scan.
fn scan_cobol_module_symbols(module: &Module<'_>) -> ScannedModuleSymbols {
    let mut defined_globals = std::collections::BTreeSet::new();
    let mut registered_tu_progs = Vec::new();
    let mut nonrec_init_syms = std::collections::BTreeSet::new();
    let mut chaining_syms = std::collections::BTreeSet::new();
    let mut scan = module.body().first_operation();
    while let Some(op) = scan {
        let op_name = op.name().as_string_ref().as_str().unwrap_or("").to_owned();
        if op_name == CobolOpKind::Storage.op_name() {
            defined_globals.insert(read_str_attr(op, "sym_name"));
        } else if op_name == CobolOpKind::Program.op_name() {
            let sym_n = read_str_attr(op, "sym_name");
            let raw_alias = read_str_attr(op, "raw_c_alias");
            if let Some(c) = raw_alias.strip_prefix("__coblang_nonrec_init_") {
                nonrec_init_syms.insert(c.to_owned());
            } else if let Some(c) = raw_alias.strip_prefix("__coblang_chaining_") {
                chaining_syms.insert(c.to_owned());
            } else if sym_n.starts_with("__coblang_prog_") || sym_n.starts_with("__coblang_alt_") {
                registered_tu_progs.push((sym_n, raw_alias, true));
            } else if raw_alias.starts_with("__coblang_prog_")
                || raw_alias.starts_with("__coblang_alt_")
            {
                registered_tu_progs.push((raw_alias, String::new(), false));
            }
        }
        scan = op.next_in_block();
    }
    ScannedModuleSymbols {
        defined_globals,
        registered_tu_progs,
        nonrec_init_syms,
        chaining_syms,
    }
}

/// Lowers a [`VerifiedCobolMlirModule`] into a [`LoweredLlvmMlirModule`] parameterized by optional `target_triple`.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `verified` - Verified `cobol`-dialect module.
/// * `opt_level` - Optimization level (`O0`..`Oz`).
/// * `main_mode` - Whether to emit `@main`.
/// * `target_triple` - Optional target triple (e.g. `Some("wasm32-wasip1")`, `Some("wasm32-unknown-unknown")`, or `None` for host).
///
/// # Errors
///
/// Returns [`CoblangError::MlirPassExecution`] if the MLIR pass pipeline fails, or
/// [`CoblangError::MlirVerification`] if post-lowering `llvm` verification fails.
pub fn lower_cobol_to_llvm_mlir_for_target<'ctx>(
    ctx: &'ctx CobolMlirContext,
    verified: &VerifiedCobolMlirModule<'ctx>,
    opt_level: OptimizationLevel,
    main_mode: MainEntryMode,
    target_triple: Option<&str>,
) -> Result<LoweredLlvmMlirModule<'ctx>> {
    let (target_ptr_width, target_os, target_endianness) = target_triple.map_or_else(
        || {
            (
                PointerByteWidth::default(),
                HOST_TARGET_OS_FAMILY,
                TargetEndianness::default(),
            )
        },
        |triple| {
            (
                PointerByteWidth::from_target_triple(triple),
                TargetOsFamily::from_target_triple(triple),
                TargetArch::from_target_triple(triple).endianness(),
            )
        },
    );
    let opt_storage = maybe_optimize_cobol_module(ctx, verified, opt_level, target_endianness);
    let active_verified = opt_storage.as_ref().unwrap_or(verified);

    let scanned = scan_cobol_module_symbols(active_verified.as_module());
    let perform_plans = collect_program_perform_plans(active_verified.as_module());

    let defined_prog_wrappers = scanned
        .registered_tu_progs
        .iter()
        .filter(|(s, _, _)| s.starts_with("__coblang_prog_"))
        .map(|(s, _, _)| s.clone())
        .collect();
    let mut rw = LlvmRewriteState {
        ctx,
        out_module: Module::new(ctx.unknown_location()),
        target_ptr_width,
        target_os,
        target_endianness,
        rt_fn_sigs: std::collections::BTreeMap::new(),
        rt_fn_decls: Vec::new(),
        dyn_name_counter: 0,
        defined_globals: scanned.defined_globals,
        perform_plans,
        registered_tu_progs: scanned.registered_tu_progs,
        nonrec_init_syms: scanned.nonrec_init_syms,
        chaining_syms: scanned.chaining_syms,
        defined_prog_wrappers,
        c_alias_fn_types: std::collections::BTreeMap::new(),
    };

    emit_runtime_declarations(&mut rw);
    emit_all_perform_dispatchers(&rw.perform_plans, &rw);

    let mut primary_prog_sym: Option<String> = None;
    let mut cursor = active_verified.as_module().body().first_operation();
    while let Some(op) = cursor {
        let name_id = op.name();
        let name = name_id.as_string_ref().as_str().unwrap_or("");
        if name == CobolOpKind::Storage.op_name() {
            lower_storage_global(op, &rw);
        } else if name == CobolOpKind::Program.op_name() {
            let rc_attr = read_str_attr(op, "rc_slot_sym");
            let sym = lower_program_func(op, &mut rw);
            if primary_prog_sym.is_none()
                && !sym.starts_with("__cobol_proc_")
                && !rc_attr.starts_with("__coblang_rc_udf_")
            {
                primary_prog_sym = Some(sym);
            }
        } else if name == "func.func" {
            let mut fn_remap = crate::passes::SsaRemap::new();
            crate::passes::clone_op_into_block(op, rw.out_module.body(), &mut fn_remap, &[]);
        }
        cursor = op.next_in_block();
    }

    if main_mode == MainEntryMode::EmitMain
        && let Some(primary) = primary_prog_sym
    {
        emit_main_wrapper(&rw, &primary);
    }

    let emitted_tu_ctor = emit_tu_registration_ctor_func(&rw);
    if matches!(
        target_os,
        TargetOsFamily::Wasi | TargetOsFamily::WasmFreestanding
    ) {
        emit_wizer_initialize_func(&mut rw);
    }

    materialize_referenced_runtime_declarations(&rw, opt_level);
    run_llvm_lowering_pipeline(ctx, &mut rw.out_module, opt_level).map(|()| {
        if emitted_tu_ctor {
            append_global_ctors_op(
                ctx,
                &rw.out_module,
                "__coblang_register_tu",
                melior::active_llvm_toolchain_version(),
            );
        }
        LoweredLlvmMlirModule {
            module: rw.out_module,
        }
    })
}

/// Clones and runs high-level `cobol.*` optimization passes when `opt_level != O0`.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `verified` - Input verified `cobol.*` module.
/// * `opt_level` - Requested optimization level.
/// * `target_endianness` - Target CPU native byte order.
fn maybe_optimize_cobol_module<'ctx>(
    ctx: &'ctx CobolMlirContext,
    verified: &VerifiedCobolMlirModule<'ctx>,
    opt_level: OptimizationLevel,
    target_endianness: TargetEndianness,
) -> Option<VerifiedCobolMlirModule<'ctx>> {
    if opt_level == OptimizationLevel::O0 {
        return None;
    }
    let cloned_mod = Module::new(ctx.unknown_location());
    let mut top_remap = crate::passes::SsaRemap::new();
    let mut cur_op = verified.as_module().body().first_operation();
    while let Some(op) = cur_op {
        crate::passes::clone_op_into_block(op, cloned_mod.body(), &mut top_remap, &[]);
        cur_op = op.next_in_block();
    }
    crate::verifier::verify_cobol_module(cloned_mod)
        .and_then(|re_verified| {
            crate::passes::run_cobol_opt_passes_for_target(
                ctx,
                re_verified,
                opt_level,
                target_endianness,
            )
        })
        .ok()
}

/// Runs canonicalization/CSE/SCCP (when `opt_level != O0`) and converts `scf`/`arith`/`cf`/`func` to `llvm`.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `module` - Mutable MLIR module to transform in place.
/// * `opt_level` - Requested [`OptimizationLevel`].
///
/// # Errors
///
/// Returns [`CoblangError::MlirPassExecution`] if any MLIR conversion or canonicalization pass fails.
pub fn run_llvm_lowering_pipeline<'ctx>(
    ctx: &'ctx CobolMlirContext,
    module: &mut Module<'ctx>,
    opt_level: OptimizationLevel,
) -> Result<()> {
    let pm = PassManager::new(ctx.raw());
    pm.enable_verifier(true);

    if opt_level != OptimizationLevel::O0 {
        pm.add_pass(transform::create_canonicalizer());
        pm.add_pass(transform::create_cse());
        pm.add_pass(transform::create_sccp());
    }

    pm.add_pass(conversion::create_scf_to_control_flow());
    pm.add_pass(transform::create_canonicalizer());
    pm.nested_under("func.func")
        .add_pass(conversion::create_arith_to_llvm());
    pm.add_pass(conversion::create_control_flow_to_llvm());
    pm.add_pass(conversion::create_func_to_llvm());
    pm.add_pass(conversion::create_finalize_mem_ref_to_llvm());
    pm.add_pass(conversion::create_reconcile_unrealized_casts());

    pm.run(module)
        .map_err(|err| CoblangError::MlirPassExecution {
            pass_pipeline: format!("cobol-to-llvm({opt_level:?})"),
            message: err.to_string(),
        })
}

/// Builds an operation infallibly, falling back to `llvm.unreachable` if needed without panicking.
///
/// # Arguments
///
/// * `builder` - Configured [`OperationBuilder`].
/// * `loc` - Fallback location.
fn build_op<'c>(builder: OperationBuilder<'c>, loc: Location<'c>) -> Operation<'c> {
    crate::ops::unwrap_built_op(builder.build(), loc)
}

/// Declares external runtime ABI and process-exit (`@exit` or `@posix_exit`) functions in `rw.out_module`.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state recording declared input parameter types in `rw.rt_fn_sigs`.
fn emit_runtime_declarations<'c>(rw: &mut LlvmRewriteState<'c>) {
    let raw = rw.ctx.raw();
    let i8_ty: Type<'c> = IntegerType::new(raw, 8).into();
    let i32_ty: Type<'c> = IntegerType::new(raw, 32).into();
    let i64_ty: Type<'c> = IntegerType::new(raw, 64).into();
    let usize_ty: Type<'c> = rw.usize_ty();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let exit_sym = rw.exit_fn_sym();

    let decls: &[(&str, &[Type<'c>], &[Type<'c>])] = &[
        ("cob_init", &[i32_ty, ptr_ty], &[]),
        ("cob_tidy", &[], &[]),
        ("coblang_rt_prepare_stop_run", &[i32_ty], &[i32_ty]),
        (exit_sym, &[i32_ty], &[]),
        ("coblang_rt_enter_call", &[], &[]),
        ("coblang_rt_leave_call", &[], &[]),
        ("coblang_rt_is_subprogram", &[], &[i32_ty]),
        (
            "coblang_rt_display",
            &[i32_ty, i32_ty, ptr_ty, ptr_ty, ptr_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_trim",
            &[ptr_ty, usize_ty, i32_ty, ptr_ty, ptr_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_call_dynamic",
            &[ptr_ty, usize_ty, ptr_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_register_static_entry",
            &[ptr_ty, usize_ty, ptr_ty, ptr_ty, ptr_ty],
            &[],
        ),
    ];
    emit_decl_list(rw, decls);
    emit_part5_runtime_declarations(rw, (i8_ty, i32_ty, i64_ty, usize_ty, ptr_ty));
    emit_m10_runtime_declarations(rw, (i32_ty, i64_ty, usize_ty, ptr_ty));
    emit_m11_runtime_declarations(rw, (i32_ty, i64_ty, usize_ty, ptr_ty));
    emit_m12_m13_runtime_declarations(rw, (i32_ty, i64_ty, usize_ty, ptr_ty));
    emit_m14_m16_runtime_declarations(rw, (i32_ty, i64_ty, usize_ty, ptr_ty));
    emit_m18_m19_runtime_declarations(rw, (i32_ty, i64_ty, usize_ty, ptr_ty));
    emit_m20_runtime_declarations(rw, (i32_ty, i64_ty, ptr_ty));
}

/// Emits Milestones M18 (Report Writer) and M19 (`SCREEN SECTION`) runtime declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i32, i64, usize_ty, !llvm.ptr)` MLIR types.
fn emit_m18_m19_runtime_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>, Type<'c>),
) {
    let (i32_ty, _, usize_ty, ptr_ty) = tys;
    emit_m18_report_lifecycle_declarations(rw, tys);
    emit_m18_report_render_declarations(rw, (i32_ty, usize_ty, ptr_ty));
    emit_m19_screen_runtime_declarations(rw, tys);
}

/// Emits Milestone M18 Report Writer schema, lifecycle, and control-break runtime declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i32, i64, usize_ty, !llvm.ptr)` MLIR types.
fn emit_m18_report_lifecycle_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>, Type<'c>),
) {
    let (i32_ty, i64_ty, usize_ty, ptr_ty) = tys;
    let decls: &[(&str, &[Type<'c>], &[Type<'c>])] = &[
        (
            "coblang_rt_report_init_schema",
            &[
                i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty, ptr_ty, usize_ty, i64_ty, i64_ty,
                i64_ty, i64_ty, i64_ty, i32_ty, i32_ty, i32_ty,
            ],
            &[],
        ),
        (
            "coblang_rt_report_config_group",
            &[
                i32_ty, i32_ty, ptr_ty, usize_ty, i32_ty, i32_ty, i32_ty, i32_ty, i32_ty,
            ],
            &[],
        ),
        (
            "coblang_rt_report_config_sum",
            &[i32_ty, i32_ty, i32_ty, i32_ty],
            &[],
        ),
        (
            "coblang_rt_report_config_sum_link",
            &[i32_ty, i32_ty, i32_ty, ptr_ty, usize_ty],
            &[],
        ),
        (
            "coblang_rt_report_initiate",
            &[i32_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_report_set_dynamic_env",
            &[i32_ty, ptr_ty, usize_ty, i64_ty],
            &[],
        ),
        (
            "coblang_rt_report_snapshot_control",
            &[i32_ty, i32_ty, ptr_ty, usize_ty],
            &[],
        ),
        (
            "coblang_rt_report_begin_generate",
            &[i32_ty, ptr_ty, usize_ty, i32_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_report_begin_terminate",
            &[i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_report_next_step",
            &[i32_ty, ptr_ty, ptr_ty, ptr_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_report_check_after_new",
            &[i32_ty, i32_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_report_sync_sum_field",
            &[i32_ty, i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[],
        ),
    ];
    emit_decl_list(rw, decls);
}

/// Emits Milestone M18 Report Writer line-collection, suppression, and rendering declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i32, usize_ty, !llvm.ptr)` MLIR types.
fn emit_m18_report_render_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>),
) {
    let (i32_ty, usize_ty, ptr_ty) = tys;
    let decls: &[(&str, &[Type<'c>], &[Type<'c>])] = &[
        (
            "coblang_rt_report_submit_gate",
            &[i32_ty, i32_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_report_collect_line_spec",
            &[i32_ty, i32_ty, i32_ty],
            &[],
        ),
        ("coblang_rt_report_finish_collect", &[i32_ty], &[]),
        ("coblang_rt_report_suppress", &[i32_ty], &[]),
        (
            "coblang_rt_report_after_hook",
            &[i32_ty, i32_ty, i32_ty],
            &[],
        ),
        ("coblang_rt_report_begin_render_line", &[i32_ty], &[i32_ty]),
        (
            "coblang_rt_report_put_item",
            &[i32_ty, i32_ty, i32_ty, i32_ty, i32_ty, ptr_ty, usize_ty],
            &[],
        ),
        ("coblang_rt_report_finish_render_group", &[i32_ty], &[]),
        (
            "coblang_rt_report_add_sum_ascii",
            &[i32_ty, i32_ty, i32_ty, ptr_ty, usize_ty],
            &[],
        ),
    ];
    emit_decl_list(rw, decls);
}

/// Emits Milestone M19 (`SCREEN SECTION`) runtime declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i32, i64, usize_ty, !llvm.ptr)` MLIR types.
fn emit_m19_screen_runtime_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>, Type<'c>),
) {
    let (i32_ty, i64_ty, usize_ty, ptr_ty) = tys;
    let decls: &[(&str, &[Type<'c>], &[Type<'c>])] = &[
        ("coblang_rt_screen_begin_stmt", &[], &[]),
        ("coblang_rt_screen_set_attr", &[i32_ty, i32_ty, i32_ty], &[]),
        (
            "coblang_rt_screen_stage_display_item",
            &[
                i32_ty, i64_ty, i32_ty, i32_ty, i64_ty, i32_ty, i64_ty, i32_ty, i32_ty, i32_ty,
                i32_ty, i32_ty, i32_ty, ptr_ty, usize_ty,
            ],
            &[],
        ),
        (
            "coblang_rt_screen_stage_edit_item",
            &[
                i32_ty, i64_ty, i32_ty, i32_ty, i64_ty, i32_ty, i64_ty, i32_ty, i32_ty, i32_ty,
                i32_ty, i32_ty, i32_ty, i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty, ptr_ty,
                usize_ty,
            ],
            &[],
        ),
        (
            "coblang_rt_screen_execute_display",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty, ptr_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_screen_execute_accept",
            &[
                i64_ty, i64_ty, ptr_ty, ptr_ty, usize_ty, ptr_ty, usize_ty, ptr_ty,
            ],
            &[i32_ty],
        ),
    ];
    emit_decl_list(rw, decls);
}

/// Emits Milestones M12 (intrinsics, `MODULE-*` stack) and M13 (`>>TURN`, `RAISE`/`RESUME`, `DEBUG-ITEM`, recursive frame) runtime declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i32, i64, usize_ty, !llvm.ptr)` MLIR types.
fn emit_m12_m13_runtime_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>, Type<'c>),
) {
    let (i32_ty, i64_ty, usize_ty, ptr_ty) = tys;
    let decls: &[(&str, &[Type<'c>], &[Type<'c>])] = &[
        (
            "coblang_rt_m12_enter_module",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_m12_leave_module", &[], &[i32_ty]),
        ("coblang_rt_m12_begin", &[i32_ty, i32_ty], &[i32_ty]),
        (
            "coblang_rt_m12_set_context",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_m12_pop_dec_arg", &[], &[i32_ty]),
        (
            "coblang_rt_m12_push_bytes_arg",
            &[ptr_ty, usize_ty, i32_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_m12_push_keyword_arg",
            &[ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_m12_push_omitted_arg", &[], &[i32_ty]),
        (
            "coblang_rt_m12_push_alg_probe",
            &[i32_ty, i32_ty, i32_ty],
            &[i32_ty],
        ),
        ("coblang_rt_m12_series_begin", &[i32_ty], &[i32_ty]),
        ("coblang_rt_m12_series_end", &[], &[i32_ty]),
        ("coblang_rt_m12_eval_to_dec", &[], &[i32_ty]),
        ("coblang_rt_m12_eval_bytes", &[ptr_ty, ptr_ty], &[i32_ty]),
        (
            "coblang_rt_m12_format_display_dec",
            &[
                i32_ty, i32_ty, i32_ty, i32_ty, i32_ty, i32_ty, ptr_ty, ptr_ty,
            ],
            &[i32_ty],
        ),
        (
            "coblang_rt_m12_apply_refmod",
            &[
                ptr_ty, i64_ty, i32_ty, i64_ty, i64_ty, i32_ty, i32_ty, i32_ty, ptr_ty, usize_ty,
                ptr_ty, ptr_ty,
            ],
            &[i32_ty],
        ),
        ("coblang_rt_m13_set_turn", &[i32_ty, i32_ty], &[i32_ty]),
        ("coblang_rt_m13_last_exception_off", &[], &[i32_ty]),
        (
            "coblang_rt_m13_set_stmt_loc",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_m13_raise",
            &[i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_m13_take_pending_ec",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_m13_check_fatal_unhandled",
            &[i32_ty, i32_ty],
            &[i32_ty],
        ),
        ("coblang_rt_m13_enter_decl", &[], &[i32_ty]),
        ("coblang_rt_m13_set_resume", &[i32_ty, i32_ty], &[i32_ty]),
        ("coblang_rt_m13_finish_decl", &[i32_ty], &[i64_ty]),
        ("coblang_rt_m13_debug_set_suppress", &[i32_ty], &[i32_ty]),
        (
            "coblang_rt_m13_debug_prepare",
            &[
                ptr_ty, usize_ty, i32_ty, ptr_ty, usize_ty, i32_ty, i64_ty, i64_ty, i64_ty, ptr_ty,
                usize_ty,
            ],
            &[i32_ty],
        ),
        ("coblang_rt_m13_rec_frame_begin", &[], &[i32_ty]),
        (
            "coblang_rt_m13_rec_frame_save",
            &[ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_m13_rec_frame_restore", &[], &[i32_ty]),
    ];
    emit_decl_list(rw, decls);
    emit_cobol2014_runtime_declarations(rw, (i32_ty, i64_ty, ptr_ty));
}

/// Emits ISO-2014 `OCCURS DYNAMIC` and `RAISING` runtime function declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i32, i64, !llvm.ptr)` MLIR types.
fn emit_cobol2014_runtime_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>),
) {
    let (i32_ty, i64_ty, ptr_ty) = tys;
    let usize_ty = rw.usize_ty();
    let decls: &[(&str, &[Type<'c>], &[Type<'c>])] = &[
        (
            "coblang_rt_m13_propagate_raising",
            &[i32_ty, i32_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_dyntbl_control",
            &[i64_ty, ptr_ty, ptr_ty, i64_ty, i64_ty, ptr_ty, i64_ty],
            &[ptr_ty],
        ),
        ("coblang_rt_tx_begin_apply_scope", &[], &[]),
        (
            "coblang_rt_tx_enroll_file",
            &[ptr_ty, usize_ty, ptr_ty],
            &[],
        ),
        ("coblang_rt_tx_enroll_ws", &[ptr_ty, usize_ty], &[]),
        (
            "coblang_rt_mcs_send",
            &[
                ptr_ty, usize_ty, ptr_ty, usize_ty, ptr_ty, usize_ty, ptr_ty, usize_ty, i32_ty,
            ],
            &[i32_ty],
        ),
        (
            "coblang_rt_mcs_receive",
            &[
                ptr_ty, usize_ty, ptr_ty, usize_ty, ptr_ty, usize_ty, ptr_ty, usize_ty, ptr_ty,
                usize_ty, i64_ty, i32_ty,
            ],
            &[i32_ty],
        ),
        (
            "coblang_rt_async_probe_callee",
            &[ptr_ty, ptr_ty, i64_ty, i32_ty],
            &[ptr_ty],
        ),
        ("coblang_rt_async_spawn_fn", &[ptr_ty, i32_ty], &[i64_ty]),
        (
            "coblang_rt_async_wait",
            &[ptr_ty, usize_ty, i32_ty, ptr_ty],
            &[i32_ty],
        ),
    ];
    emit_decl_list(rw, decls);
}

/// Emits Milestone M20 `XML`/`JSON`, special-register, and OO COBOL runtime declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i32, i64, !llvm.ptr)` MLIR types.
fn emit_m20_runtime_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>),
) {
    let (i32_ty, i64_ty, ptr_ty) = tys;
    let decls: &[(&str, &[Type<'c>], &[Type<'c>])] = &[
        ("coblang_rt_m20_reg_ptr", &[i32_ty], &[ptr_ty]),
        ("coblang_rt_m20_reg_len", &[i32_ty], &[i64_ty]),
        (
            "coblang_rt_m20_set_ns",
            &[ptr_ty, i64_ty, ptr_ty, i64_ty],
            &[],
        ),
        (
            "coblang_rt_m20_set_count_dst",
            &[ptr_ty, i64_ty, ptr_ty, i64_ty],
            &[],
        ),
        ("coblang_rt_m20_push_odo", &[i32_ty, i64_ty], &[]),
        (
            "coblang_rt_m20_xml_gen",
            &[ptr_ty, i64_ty, ptr_ty, ptr_ty, i64_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_m20_json_gen",
            &[ptr_ty, i64_ty, ptr_ty, ptr_ty, i64_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_m20_json_parse",
            &[ptr_ty, i64_ty, ptr_ty, ptr_ty, i64_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_m20_xml_parse_begin",
            &[ptr_ty, i64_ty, i32_ty, i32_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_xml_parse_validated",
            &[i32_ty, i32_ty, i32_ty, ptr_ty, i64_ty],
            &[],
        ),
        (
            "coblang_rt_m20_xml_parse_feed",
            &[i32_ty, ptr_ty, i64_ty],
            &[],
        ),
        ("coblang_rt_m20_xml_parse_next", &[i32_ty], &[i32_ty]),
        ("coblang_rt_m20_xml_parse_after", &[i32_ty], &[i32_ty]),
        ("coblang_rt_m20_xml_parse_end", &[i32_ty], &[i32_ty]),
        (
            "coblang_rt_m20_oo_reg_class",
            &[ptr_ty, i64_ty, ptr_ty, i64_ty, ptr_ty, i64_ty],
            &[],
        ),
        (
            "coblang_rt_m20_oo_reg_method",
            &[ptr_ty, i64_ty, i32_ty, ptr_ty, i64_ty, ptr_ty],
            &[],
        ),
        ("coblang_rt_m20_oo_self_handle", &[], &[i64_ty]),
        ("coblang_rt_m20_oo_self_data_ptr", &[], &[ptr_ty]),
        ("coblang_rt_m20_oo_begin_invoke", &[ptr_ty, i64_ty], &[]),
        ("coblang_rt_m20_oo_push_arg", &[ptr_ty, i64_ty], &[]),
        (
            "coblang_rt_m20_oo_invoke",
            &[i32_ty, i64_ty, ptr_ty, i64_ty, ptr_ty, i64_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_m20_dec_push_numval",
            &[ptr_ty, i64_ty, i32_ty],
            &[i32_ty],
        ),
    ];
    emit_decl_list(rw, decls);
}

/// Emits Milestones M14–M16 File I/O, ISAM, `DECLARATIVES`, and `SORT`/`MERGE` runtime declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i32, i64, usize_ty, !llvm.ptr)` MLIR types.
fn emit_m14_m16_runtime_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>, Type<'c>),
) {
    emit_m14_file_record_io_declarations(rw, tys);
    emit_m14_m16_file_aux_and_sort_declarations(rw, tys);
}

/// Emits Milestone M14 primary file connector open/close/read/write/rewrite/delete/start/unlock declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i32, i64, usize_ty, !llvm.ptr)` MLIR types.
fn emit_m14_file_record_io_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>, Type<'c>),
) {
    let (i32_ty, i64_ty, usize_ty, ptr_ty) = tys;
    let decls: &[(&str, &[Type<'c>], &[Type<'c>])] = &[
        (
            "coblang_rt_file_open",
            &[
                ptr_ty, usize_ty, ptr_ty, usize_ty, i32_ty, i32_ty, i64_ty, i64_ty, i64_ty, i64_ty,
                ptr_ty, i32_ty,
            ],
            &[i32_ty],
        ),
        (
            "coblang_rt_file_close",
            &[ptr_ty, usize_ty, i32_ty, ptr_ty, i32_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_file_read",
            &[
                ptr_ty, usize_ty, ptr_ty, usize_ty, i32_ty, i32_ty, ptr_ty, usize_ty, i64_ty,
                i32_ty, i32_ty, ptr_ty, i32_ty,
            ],
            &[i32_ty],
        ),
        (
            "coblang_rt_file_write",
            &[
                ptr_ty, usize_ty, ptr_ty, usize_ty, i32_ty, i64_ty, i64_ty, i32_ty, i32_ty, ptr_ty,
                i32_ty,
            ],
            &[i32_ty],
        ),
        (
            "coblang_rt_file_rewrite",
            &[
                ptr_ty, usize_ty, ptr_ty, usize_ty, i64_ty, i32_ty, ptr_ty, i32_ty,
            ],
            &[i32_ty],
        ),
        (
            "coblang_rt_file_delete",
            &[
                ptr_ty, usize_ty, ptr_ty, usize_ty, i64_ty, i32_ty, ptr_ty, i32_ty,
            ],
            &[i32_ty],
        ),
        (
            "coblang_rt_file_delete_physical",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty, i32_ty, ptr_ty, i32_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_file_start",
            &[
                ptr_ty, usize_ty, ptr_ty, usize_ty, i32_ty, i32_ty, ptr_ty, usize_ty, i64_ty,
                i32_ty, ptr_ty, i32_ty,
            ],
            &[i32_ty],
        ),
        (
            "coblang_rt_file_unlock",
            &[ptr_ty, usize_ty, ptr_ty, i32_ty],
            &[i32_ty],
        ),
    ];
    emit_decl_list(rw, decls);
}

/// Emits Milestones M14–M16 file metadata, `LINAGE`, `EXTFH`, `DECLARATIVES`, and `SORT`/`MERGE` declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i32, i64, usize_ty, !llvm.ptr)` MLIR types.
fn emit_m14_m16_file_aux_and_sort_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>, Type<'c>),
) {
    let (i32_ty, i64_ty, usize_ty, ptr_ty) = tys;
    let decls: &[(&str, &[Type<'c>], &[Type<'c>])] = &[
        ("coblang_rt_file_last_rec_len", &[], &[i64_ty]),
        ("coblang_rt_file_last_rel_key", &[], &[i64_ty]),
        ("coblang_rt_file_last_linage_counter", &[], &[i64_ty]),
        (
            "coblang_rt_file_fatal_abort",
            &[ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_file_set_linage",
            &[ptr_ty, usize_ty, i64_ty, i64_ty, i64_ty, i64_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_file_fh_fcd_ptr",
            &[ptr_ty, usize_ty, ptr_ty],
            &[ptr_ty],
        ),
        (
            "coblang_rt_file_fh_keydef_ptr",
            &[ptr_ty, usize_ty, ptr_ty],
            &[ptr_ty],
        ),
        ("coblang_rt_decl_enter", &[i32_ty, i32_ty], &[i32_ty]),
        ("coblang_rt_decl_leave", &[i32_ty, i32_ty], &[i32_ty]),
        (
            "coblang_rt_sort_begin",
            &[ptr_ty, usize_ty, usize_ty, usize_ty, i32_ty],
            &[i32_ty],
        ),
        ("coblang_rt_sort_begin_merge_stream", &[], &[i32_ty]),
        (
            "coblang_rt_sort_release",
            &[ptr_ty, usize_ty, i64_ty],
            &[i32_ty],
        ),
        ("coblang_rt_sort_finish_input", &[i64_ty], &[i32_ty]),
        (
            "coblang_rt_sort_return",
            &[ptr_ty, usize_ty, i32_ty, i64_ty],
            &[i64_ty],
        ),
        ("coblang_rt_sort_end", &[], &[i32_ty]),
        (
            "coblang_rt_sort_pump_using_connector",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty, ptr_ty, i64_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_sort_drain_giving_connector",
            &[
                ptr_ty, usize_ty, ptr_ty, usize_ty, i32_ty, ptr_ty, usize_ty, usize_ty, i32_ty,
                ptr_ty, i64_ty,
            ],
            &[i32_ty],
        ),
    ];
    emit_decl_list(rw, decls);
}

/// Emits Milestone M11 (`ALLOCATE`, `FREE`, `BASED` guard, `SET ... TO ENTRY`) runtime declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i32, i64, usize_ty, !llvm.ptr)` MLIR types.
fn emit_m11_runtime_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>, Type<'c>),
) {
    let (i32_ty, i64_ty, usize_ty, ptr_ty) = tys;
    let decls: &[(&str, &[Type<'c>], &[Type<'c>])] = &[
        ("coblang_rt_alloc", &[i64_ty, i32_ty], &[ptr_ty]),
        (
            "coblang_rt_alloc_fill_pattern",
            &[i64_ty, ptr_ty, usize_ty, i32_ty],
            &[ptr_ty],
        ),
        ("coblang_rt_free", &[ptr_ty], &[i32_ty]),
        (
            "coblang_rt_check_based",
            &[ptr_ty, ptr_ty, usize_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_resolve_entry", &[ptr_ty, usize_ty], &[ptr_ty]),
        (
            "coblang_rt_resolve_external",
            &[ptr_ty, usize_ty, i64_ty, ptr_ty, usize_ty],
            &[ptr_ty],
        ),
        (
            "coblang_rt_call_invoke",
            &[ptr_ty, ptr_ty, i64_ty, i32_ty, usize_ty, ptr_ty, ptr_ty],
            &[i32_ty],
        ),
        ("coblang_rt_get_call_param", &[i64_ty, ptr_ty], &[ptr_ty]),
        ("coblang_rt_current_narg", &[], &[i32_ty]),
        ("coblang_rt_wasm_preinit", &[], &[]),
        (
            "coblang_rt_copy_cli_arg",
            &[usize_ty, ptr_ty, usize_ty],
            &[i64_ty],
        ),
        ("coblang_rt_cancel_by_slice", &[ptr_ty, usize_ty], &[]),
        (
            "coblang_rt_push_call_frame",
            &[ptr_ty, ptr_ty, usize_ty, ptr_ty],
            &[i32_ty],
        ),
        ("coblang_rt_pop_call_frame", &[i32_ty, i32_ty], &[i32_ty]),
        ("coblang_rt_raw_copy", &[ptr_ty, ptr_ty, usize_ty], &[]),
    ];
    emit_decl_list(rw, decls);
}

/// Emits Milestone M10 `STRING` / `UNSTRING` / `INSPECT` / `ACCEPT` / `DISPLAY UPON ENVIRONMENT-*` declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i32, i64, usize_ty, !llvm.ptr)` MLIR types.
fn emit_m10_runtime_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>, Type<'c>),
) {
    let (i32_ty, i64_ty, usize_ty, ptr_ty) = tys;
    let decls: &[(&str, &[Type<'c>], &[Type<'c>])] = &[
        ("coblang_rt_disp_flush_env", &[i32_ty], &[i32_ty]),
        (
            "coblang_rt_accept",
            &[i32_ty, i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_str_begin", &[], &[]),
        (
            "coblang_rt_str_set_delim",
            &[i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_str_push_src",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_str_exec",
            &[ptr_ty, usize_ty, i64_ty],
            &[i32_ty],
        ),
        ("coblang_rt_str_last_ptr", &[], &[i64_ty]),
        (
            "coblang_rt_unstr_begin",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty, i64_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_unstr_push_delim",
            &[i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_unstr_set_delim_spec",
            &[ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_unstr_step",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i64_ty],
        ),
        ("coblang_rt_unstr_finish", &[], &[i32_ty]),
        ("coblang_rt_unstr_tally_delta", &[], &[i64_ty]),
        (
            "coblang_rt_unstring_byte_fast",
            &[ptr_ty, usize_ty, i32_ty, ptr_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_insp_begin", &[i64_ty], &[]),
        ("coblang_rt_insp_clear_win", &[], &[]),
        (
            "coblang_rt_insp_set_win",
            &[i32_ty, i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_insp_set_op",
            &[i32_ty, i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_insp_push_tally", &[i64_ty, i32_ty], &[]),
        ("coblang_rt_insp_push_replace", &[i32_ty], &[]),
        (
            "coblang_rt_insp_exec",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_insp_get_delta", &[i64_ty], &[i64_ty]),
        (
            "coblang_rt_insp_convert",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_str_set_dst_spec",
            &[ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_utf8_refmod_off",
            &[ptr_ty, usize_ty, i64_ty],
            &[i64_ty],
        ),
        (
            "coblang_rt_utf8_refmod_len",
            &[ptr_ty, usize_ty, i64_ty, i64_ty],
            &[i64_ty],
        ),
    ];
    emit_decl_list(rw, decls);
}

/// Emits Part 5 runtime descriptor/decimal/initialize/display `func.func private` declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i8, i32, i64, usize_ty, !llvm.ptr)` MLIR types.
fn emit_part5_runtime_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>, Type<'c>, Type<'c>),
) {
    let (i8_ty, i32_ty, i64_ty, usize_ty, ptr_ty) = tys;
    emit_part5_move_disp_dec_declarations(rw, (i32_ty, i64_ty, usize_ty, ptr_ty));
    emit_part5_cmp_init_declarations(rw, (i8_ty, i32_ty, usize_ty, ptr_ty));
    emit_part5_check_and_comm_declarations(rw, (i32_ty, i64_ty, usize_ty, ptr_ty));
}

/// Emits Part 5 move, fast numeric-edit, staged `DISPLAY`, and `DecimalEvalStack` declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i32, i64, usize_ty, !llvm.ptr)` MLIR types.
fn emit_part5_move_disp_dec_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>, Type<'c>),
) {
    let (i32_ty, i64_ty, usize_ty, ptr_ty) = tys;
    let decls: &[(&str, &[Type<'c>], &[Type<'c>])] = &[
        (
            "coblang_rt_move_desc",
            &[
                i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty, ptr_ty, usize_ty, ptr_ty, usize_ty,
            ],
            &[i32_ty],
        ),
        (
            "coblang_rt_edit_i128_fast",
            &[i64_ty, i64_ty, i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_disp_begin", &[], &[]),
        ("coblang_rt_disp_push_raw", &[ptr_ty, usize_ty], &[i32_ty]),
        (
            "coblang_rt_disp_push_field",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_disp_push_hex", &[ptr_ty, usize_ty], &[i32_ty]),
        ("coblang_rt_disp_flush", &[i32_ty, i32_ty], &[i32_ty]),
        ("coblang_rt_dec_begin", &[], &[]),
        (
            "coblang_rt_dec_push_field",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_dec_push_ascii", &[ptr_ty, usize_ty], &[i32_ty]),
        ("coblang_rt_dec_neg", &[], &[]),
        ("coblang_rt_dec_binop", &[i32_ty], &[i32_ty]),
        (
            "coblang_rt_dec_store",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty, i32_ty, i32_ty, i32_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_dec_div_rem",
            &[
                ptr_ty, usize_ty, ptr_ty, usize_ty, i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty,
                i32_ty,
            ],
            &[i32_ty],
        ),
        ("coblang_rt_dec_cmp", &[i32_ty], &[i32_ty]),
    ];
    emit_decl_list(rw, decls);
}

/// Emits Part 5 alphanumeric comparison, class-condition, switch, and `INITIALIZE` declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i8, i32, usize_ty, !llvm.ptr)` MLIR types.
fn emit_part5_cmp_init_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>, Type<'c>),
) {
    let (i8_ty, i32_ty, usize_ty, ptr_ty) = tys;
    let decls: &[(&str, &[Type<'c>], &[Type<'c>])] = &[
        (
            "coblang_rt_cmp_alpha",
            &[i32_ty, ptr_ty, usize_ty, i32_ty, ptr_ty, usize_ty, i32_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_cmp_alpha_ex",
            &[
                i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty, i32_ty, ptr_ty, usize_ty, ptr_ty,
                usize_ty, i32_ty, ptr_ty, usize_ty,
            ],
            &[i32_ty],
        ),
        (
            "coblang_rt_class_check",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty, i32_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_class_custom",
            &[ptr_ty, usize_ty, ptr_ty],
            &[i32_ty],
        ),
        ("coblang_rt_get_switch", &[i32_ty], &[i32_ty]),
        ("coblang_rt_set_switch", &[i32_ty, i32_ty], &[i32_ty]),
        ("coblang_rt_init_begin", &[], &[]),
        (
            "coblang_rt_init_push_rep",
            &[i8_ty, i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_init_exec",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
    ];
    emit_decl_list(rw, decls);
}

/// Emits Part 5 runtime bounds-check, table `SORT`, and `COMMUNICATION SECTION` declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i32, i64, usize_ty, !llvm.ptr)` MLIR types.
fn emit_part5_check_and_comm_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>, Type<'c>),
) {
    let (i32_ty, i64_ty, usize_ty, ptr_ty) = tys;
    let decls: &[(&str, &[Type<'c>], &[Type<'c>])] = &[
        (
            "coblang_rt_check_odo",
            &[i64_ty, i64_ty, i64_ty, i32_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_check_sub",
            &[i64_ty, i64_ty, i32_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_check_refmod",
            &[i64_ty, i64_ty, i32_ty, i64_ty, i32_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_sort_table",
            &[ptr_ty, usize_ty, i64_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_comm_toggle",
            &[i64_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_comm_send",
            &[i64_ty, ptr_ty, usize_ty, ptr_ty, usize_ty, i32_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_comm_receive",
            &[i64_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_comm_purge",
            &[i64_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_comm_count",
            &[i32_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
    ];
    emit_decl_list(rw, decls);
}

/// Records runtime ABI signatures in `rw.rt_fn_sigs` and `rw.rt_fn_decls` for on-demand declaration emission.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `decls` - `(symbol_name, param_types, result_types)` slice.
fn emit_decl_list<'c>(rw: &mut LlvmRewriteState<'c>, decls: &[(&str, &[Type<'c>], &[Type<'c>])]) {
    for &(name, inputs, results) in decls {
        let _ignored = rw.rt_fn_sigs.insert(name.to_owned(), inputs.to_vec());
        rw.rt_fn_decls
            .push((name.to_owned(), inputs.to_vec(), results.to_vec()));
    }
}

/// Recursively collects every `@<sym>` callee referenced by `func.call` or `func.constant` inside `block`.
///
/// # Arguments
///
/// * `block` - MLIR block to scan.
/// * `used` - Output set of referenced external/internal function symbol names.
fn collect_referenced_func_symbols(
    block: BlockRef<'_, '_>,
    used: &mut std::collections::BTreeSet<String>,
) {
    let mut cur = block.first_operation();
    while let Some(op) = cur {
        let name_id = op.name();
        let op_name = name_id.as_string_ref().as_str().unwrap_or("");
        let attr_key = if op_name == "func.call" {
            Some("callee")
        } else if op_name == "func.constant" {
            Some("value")
        } else {
            None
        };
        if let Some(sym) = attr_key
            .and_then(|k| op.attribute(k).ok())
            .map(|attr| {
                attr.to_string()
                    .trim()
                    .trim_start_matches('@')
                    .trim_matches('"')
                    .to_owned()
            })
            .filter(|s| !s.is_empty())
        {
            let _ignored = used.insert(sym);
        }
        for reg in (0..op.region_count()).filter_map(|i| op.region(i).ok()) {
            let mut b_cur = reg.first_block();
            while let Some(child_blk) = b_cur {
                collect_referenced_func_symbols(child_blk, used);
                b_cur = child_blk.next_in_region();
            }
        }
        cur = op.next_in_block();
    }
}

/// Emits `func.func private` external declarations into `rw.out_module` (emitting all registered
/// declarations at `-O0` for full ABI verification and pruning unreferenced declarations at `-O1`..`-Oz`).
///
/// # Arguments
///
/// * `rw` - Rewrite state holding `out_module` and `rt_fn_decls`.
/// * `opt_level` - Active optimization level (`O0` keeps full table; `O1`..`Oz` prunes to referenced symbols).
fn materialize_referenced_runtime_declarations(
    rw: &LlvmRewriteState<'_>,
    opt_level: OptimizationLevel,
) {
    let mut used = std::collections::BTreeSet::new();
    if opt_level != OptimizationLevel::O0 {
        collect_referenced_func_symbols(rw.out_module.body(), &mut used);
    }
    let raw = rw.ctx.raw();
    let loc = rw.ctx.unknown_location();
    let priv_attr = [(
        Identifier::new(raw, "sym_visibility"),
        StringAttribute::new(raw, "private").into(),
    )];
    for (name, inputs, results) in &rw.rt_fn_decls {
        if opt_level == OptimizationLevel::O0 || used.contains(name) {
            let fn_ty = FunctionType::new(raw, inputs, results);
            let op = func::func(
                raw,
                StringAttribute::new(raw, name),
                TypeAttribute::new(fn_ty.into()),
                Region::new(),
                &priv_attr,
                loc,
            );
            let _ignored = rw.out_module.body().append_operation(op);
        }
    }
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

/// Classifies the whole-module visibility scope for a `cobol.storage` symbol.
///
/// # Arguments
///
/// * `storage_kind` - `cobol.storage` `"storage_kind"` attribute (`"working"`, `"local"`, `"external"`, or `"static_const"`).
/// * `main_mode` - Whether `@main` is emitted (`EmitMain` for standalone `-x` images).
/// * `program_count` - Number of top-level non-helper COBOL programs in the module.
#[must_use]
pub fn classify_storage_linkage_scope(
    storage_kind: &str,
    main_mode: MainEntryMode,
    program_count: usize,
) -> StorageLinkageScope {
    if main_mode == MainEntryMode::EmitMain && program_count <= 1 && storage_kind != "external" {
        StorageLinkageScope::ModuleInternalSingleImage
    } else {
        StorageLinkageScope::ExternallyVisibleShared
    }
}

/// Lowers a `cobol.storage` operation into an `llvm.mlir.global` byte array.
///
/// # Arguments
///
/// * `op` - Verified `cobol.storage` operation.
/// * `rw` - Rewrite state.
fn lower_storage_global(op: OperationRef<'_, '_>, rw: &LlvmRewriteState<'_>) {
    let sym_name = read_str_attr(op, "sym_name");
    let storage_kind = read_str_attr(op, "storage_kind");
    let _scope = classify_storage_linkage_scope(storage_kind.as_str(), MainEntryMode::EmitMain, 1);
    let alignment = read_i64_attr(op, "alignment").max(1);
    let declared_size = u32::try_from(read_i64_attr(op, "byte_size").max(1)).unwrap_or(1);
    let init_hex = read_str_attr(op, "init_hex");
    let bytes = decode_hex_bytes(&init_hex).unwrap_or_default();
    let mutability = if storage_kind == "static_const" {
        GlobalMutability::ReadOnly
    } else {
        GlobalMutability::Mutable
    };
    emit_raw_byte_global(
        rw,
        &sym_name,
        &bytes,
        declared_size,
        alignment,
        mutability,
        op.location(),
    );
}

/// Emits an internal `llvm.mlir.global` `[N x i8]` initialized with `bytes` (or `zeroinitializer` when all-zero / `.bss`).
///
/// # Arguments
///
/// * `rw` - Rewrite state.
/// * `sym_name` - Global symbol name.
/// * `bytes` - Initializer bytes (`len >= 1`).
/// * `declared_size` - Declared byte size (`> bytes.len()` for `.bss` tables).
/// * `alignment` - Byte alignment.
/// * `mutability` - [`GlobalMutability`] (`Mutable` vs `ReadOnly`).
/// * `loc` - Source location.
fn emit_raw_byte_global<'c>(
    rw: &LlvmRewriteState<'c>,
    sym_name: &str,
    bytes: &[u8],
    declared_size: u32,
    alignment: i64,
    mutability: GlobalMutability,
    loc: Location<'c>,
) {
    let raw = rw.ctx.raw();
    let i8_ty: Type<'_> = IntegerType::new(raw, 8).into();
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let i64_ty: Type<'_> = IntegerType::new(raw, 64).into();

    let count_u32 = u32::try_from(bytes.len())
        .unwrap_or(1)
        .max(declared_size)
        .max(1);
    let arr_ty = llvm::r#type::array(i8_ty, count_u32);
    let is_all_zero = (count_u32 as usize) > bytes.len() || bytes.iter().all(|&b| b == 0);

    let mut attrs = vec![
        (
            Identifier::new(raw, "sym_name"),
            StringAttribute::new(raw, sym_name).into(),
        ),
        (
            Identifier::new(raw, "global_type"),
            TypeAttribute::new(arr_ty).into(),
        ),
        (
            Identifier::new(raw, "linkage"),
            linkage(raw, Linkage::Internal),
        ),
        (
            Identifier::new(raw, "addr_space"),
            IntegerAttribute::new(i32_ty, 0).into(),
        ),
        (
            Identifier::new(raw, "alignment"),
            IntegerAttribute::new(i64_ty, alignment).into(),
        ),
    ];

    let init_reg = Region::new();
    if is_all_zero {
        let blk = init_reg.append_block(Block::new(&[]));
        let z_op = blk.append_operation(llvm::zero(arr_ty, loc));
        let z_val: Option<Value<'_, '_>> = z_op.result(0).ok().map(Into::into);
        let _ignored = blk.append_operation(llvm::r#return(z_val, loc));
    } else {
        let tensor_ty = RankedTensorType::new(&[u64::from(count_u32)], i8_ty, None);
        let elem_attrs: Vec<Attribute<'_>> = bytes
            .iter()
            .map(|&b| IntegerAttribute::new(i8_ty, i64::from(b.cast_signed())).into())
            .collect();
        attrs.extend(
            DenseElementsAttribute::new(tensor_ty.into(), &elem_attrs)
                .ok()
                .map(|dense| (Identifier::new(raw, "value"), dense.into())),
        );
    }
    if mutability == GlobalMutability::ReadOnly {
        attrs.push((Identifier::new(raw, "constant"), Attribute::unit(raw)));
    }

    let global_op = build_op(
        OperationBuilder::new("llvm.mlir.global", loc)
            .add_attributes(&attrs)
            .add_regions([init_reg]),
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(global_op);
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

/// Lowers a `cobol.program` operation into `func.func @<sym>() -> i32` (plus optional C alias) and returns `sym_name`.
///
/// # Arguments
///
/// * `prog_op` - Verified `cobol.program` operation.
/// * `rw` - Rewrite state.
fn lower_program_func<'ctx>(
    prog_op: OperationRef<'ctx, '_>,
    rw: &mut LlvmRewriteState<'ctx>,
) -> String {
    let raw = rw.ctx.raw();
    let loc = prog_op.location();
    let sym_name = read_str_attr(prog_op, "sym_name");
    let raw_c_alias = read_str_attr(prog_op, "raw_c_alias");
    let c_abi_params = read_str_attr(prog_op, "c_abi_params");
    let rc_slot_sym = read_str_attr(prog_op, "rc_slot_sym");
    let is_recursive = read_str_attr(prog_op, "recursivity") == "recursive";

    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let fn_ty = FunctionType::new(raw, &[], &[i32_ty]);

    let fn_region = Region::new();
    let entry_block = fn_region.append_block(Block::new(&[]));
    let exit_block = fn_region.append_block(Block::new(&[]));

    let zero_op = arith::constant(raw, IntegerAttribute::new(i32_ty, 0).into(), loc);
    let appended_zero = entry_block.append_operation(zero_op);
    let seed_vals: Vec<Value<'ctx, '_>> = (0..appended_zero.result_count())
        .filter_map(|z_idx| appended_zero.result(z_idx).ok().map(Into::into))
        .collect();
    for zero_i32 in seed_vals {
        let null_ptr = append_res0(entry_block, llvm::zero(ptr_ty, loc), zero_i32);
        let prog_base_sym = sym_name.strip_prefix("__cobol_proc_").map_or_else(
            || {
                if let Some((prog_part, _)) = sym_name
                    .strip_prefix("__coblang_alt_")
                    .and_then(|s| s.split_once("__"))
                {
                    let owner_enc = prog_part.split_once("_e").map_or(prog_part, |(p, _)| p);
                    format!("__coblang_prog_{owner_enc}")
                } else {
                    sym_name.clone()
                }
            },
            |rest| String::from(rest.rsplit_once('_').map_or(rest, |(b, _)| b)),
        );

        let para_goback_slot = setup_program_exit_block(
            rw,
            (entry_block, exit_block),
            (&sym_name, &rc_slot_sym, is_recursive),
            (zero_i32, null_ptr),
            loc,
        );

        let mut fn_cursor = FnCursor {
            region: &fn_region,
            entry_block,
            last_entry_insert: appended_zero,
            exit_block,
            current_block: entry_block,
            termination: BlockTermination::Open,
            rc_slot_sym: rc_slot_sym.clone(),
            ssa_values: std::collections::HashMap::new(),
            reusable_allocas: std::collections::BTreeMap::new(),
            entry_constants: std::collections::BTreeSet::new(),
            zero_i32,
            null_ptr,
            prog_base_sym,
            para_goback_slot,
            perform_break_block: None,
            perform_cycle_block: None,
            sentence_exit_block: None,
            pending_scf_yield: Vec::new(),
        };

        for src_region in (0..prog_op.region_count()).filter_map(|i| prog_op.region(i).ok()) {
            let mut b_cur = src_region.first_block();
            while let Some(src_entry) = b_cur {
                rewrite_cobol_block(src_entry, &mut fn_cursor, rw);
                b_cur = src_entry.next_in_region();
            }
        }

        if fn_cursor.termination == BlockTermination::Open {
            let _ignored =
                fn_cursor
                    .current_block
                    .append_operation(cf::br(&fn_cursor.exit_block, &[], loc));
        }
    }

    let fn_attrs = build_program_func_attrs(raw, &sym_name, prog_op);
    let fn_op = func::func(
        raw,
        StringAttribute::new(raw, &sym_name),
        TypeAttribute::new(fn_ty.into()),
        fn_region,
        &fn_attrs,
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(fn_op);

    emit_program_aliases_and_cancel_hooks(
        rw,
        (&sym_name, &raw_c_alias, &c_abi_params),
        fn_ty,
        i32_ty,
        loc,
    );

    sym_name
}

/// Emits C-ABI alias wrappers, `CANCEL` reset hooks, and deduplicated `ENTRY` public wrappers.
///
/// # Arguments
///
/// * `rw` - Mutable LLVM rewrite state.
/// * `names` - Tuple `(sym_name, raw_c_alias, c_abi_params)`.
/// * `fn_ty` - Zero-argument `() -> i32` program function type.
/// * `i32_ty` - MLIR `i32` integer type.
/// * `loc` - Source location for synthesized wrapper ops.
fn emit_program_aliases_and_cancel_hooks<'ctx>(
    rw: &mut LlvmRewriteState<'ctx>,
    names: (&str, &str, &str),
    fn_ty: FunctionType<'ctx>,
    i32_ty: Type<'ctx>,
    loc: Location<'ctx>,
) {
    let (sym_name, raw_c_alias, c_abi_params) = names;
    if !raw_c_alias.is_empty() {
        let alias_ty = emit_c_alias_wrapper(
            rw,
            (sym_name, raw_c_alias, c_abi_params),
            fn_ty,
            i32_ty,
            loc,
        );
        let _ignored = rw.c_alias_fn_types.insert(raw_c_alias.to_owned(), alias_ty);
    }
    if let Some(encoded) = sym_name.strip_prefix("__coblang_prog_") {
        emit_cancel_reset_hook(rw, sym_name, encoded, loc);
    } else if let Some((prog_part, alt_enc)) = sym_name
        .strip_prefix("__coblang_alt_")
        .and_then(|s| s.split_once("__"))
    {
        let owner_enc = prog_part.split_once("_e").map_or(prog_part, |(p, _)| p);
        let owner_prog_sym = format!("__coblang_prog_{owner_enc}");
        let alt_cancel_suffix = format!("alt_{prog_part}__{alt_enc}");
        emit_cancel_reset_hook(rw, &owner_prog_sym, &alt_cancel_suffix, loc);
        let pub_prog_sym = format!("__coblang_prog_{alt_enc}");
        if rw.defined_prog_wrappers.insert(pub_prog_sym.clone()) {
            emit_zero_arg_c_alias(rw, sym_name, &pub_prog_sym, fn_ty, i32_ty, loc);
            emit_void_cancel_forward_alias(
                rw,
                &format!("__coblang_cancel_{alt_cancel_suffix}"),
                &format!("__coblang_cancel_{alt_enc}"),
                loc,
            );
        }
    }
}

/// Builds `func.func` visibility and LLVM passthrough attributes for a lowered `cobol.program`.
///
/// # Arguments
///
/// * `raw` - Raw `melior::Context` reference.
/// * `sym_name` - Mangled function symbol name.
/// * `prog_op` - Source `cobol.program` operation.
fn build_program_func_attrs<'ctx>(
    raw: &'ctx melior::Context,
    sym_name: &str,
    prog_op: OperationRef<'ctx, '_>,
) -> Vec<(Identifier<'ctx>, Attribute<'ctx>)> {
    let mut fn_attrs = Vec::new();
    if sym_name.starts_with("__cobol_proc_") {
        fn_attrs.push((
            Identifier::new(raw, "sym_visibility"),
            StringAttribute::new(raw, "private").into(),
        ));
    }
    if read_str_attr(prog_op, "leaf_willreturn") == "true" {
        let fallback_attr: Attribute<'ctx> = StringAttribute::new(raw, "willreturn").into();
        let passthrough_arr = Attribute::parse(raw, "[\"willreturn\"]").unwrap_or(fallback_attr);
        let passthrough_key = melior::active_llvm_toolchain_version().func_passthrough_attr_key();
        fn_attrs.push((Identifier::new(raw, passthrough_key), passthrough_arr));
    }
    fn_attrs
}

/// Emits `@__coblang_cancel_<encoded>()` marking `@__cobol_cancel_pending_<sym_name> = 1` (and
/// resetting `@__cobol_bss_guard_<sym_name> = 0` when present) so the next `CALL` reinitializes Working-Storage.
///
/// # Arguments
///
/// * `rw` - Module rewrite state.
/// * `sym_name` - Canonical program symbol (`__coblang_prog_<encoded>`).
/// * `encoded` - Encoded suffix after `__coblang_prog_`.
/// * `loc` - Source location.
fn emit_cancel_reset_hook<'ctx>(
    rw: &LlvmRewriteState<'ctx>,
    sym_name: &str,
    encoded: &str,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let i8_ty: Type<'_> = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let cancel_sym = format!("__coblang_cancel_{encoded}");
    let region = Region::new();
    let blk = region.append_block(Block::new(&[]));
    let one_op = blk.append_operation(arith::constant(
        raw,
        IntegerAttribute::new(i8_ty, 1).into(),
        loc,
    ));
    for one_i8 in (0..1).filter_map(|i| one_op.result(i).ok().map(Into::into)) {
        let pend_sym = format!("__cobol_cancel_pending_{sym_name}");
        if rw.defined_globals.contains(&pend_sym) {
            let p_ptr = append_res0(
                blk,
                build_op(
                    OperationBuilder::new("llvm.mlir.addressof", loc)
                        .add_attributes(&[(
                            Identifier::new(raw, "global_name"),
                            FlatSymbolRefAttribute::new(raw, &pend_sym).into(),
                        )])
                        .add_results(&[ptr_ty]),
                    loc,
                ),
                one_i8,
            );
            let _ignored = blk.append_operation(llvm::store(
                raw,
                one_i8,
                p_ptr,
                loc,
                LoadStoreOptions::new(),
            ));
        }
        let bss_sym = format!("__cobol_bss_guard_{sym_name}");
        if rw.defined_globals.contains(&bss_sym) {
            let z_i8 = append_res0(
                blk,
                arith::constant(raw, IntegerAttribute::new(i8_ty, 0).into(), loc),
                one_i8,
            );
            let b_ptr = append_res0(
                blk,
                build_op(
                    OperationBuilder::new("llvm.mlir.addressof", loc)
                        .add_attributes(&[(
                            Identifier::new(raw, "global_name"),
                            FlatSymbolRefAttribute::new(raw, &bss_sym).into(),
                        )])
                        .add_results(&[ptr_ty]),
                    loc,
                ),
                one_i8,
            );
            let _ignored =
                blk.append_operation(llvm::store(raw, z_i8, b_ptr, loc, LoadStoreOptions::new()));
        }
    }
    let _ignored = blk.append_operation(func::r#return(&[], loc));
    let cancel_fn = func::func(
        raw,
        StringAttribute::new(raw, &cancel_sym),
        TypeAttribute::new(FunctionType::new(raw, &[], &[]).into()),
        region,
        &[],
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(cancel_fn);
}

/// Populates `exit_block` for either a `__cobol_proc_*` paragraph helper or a main/subprogram entry.
///
/// # Arguments
///
/// * `rw` - Module rewrite state.
/// * `blocks` - `(entry_block, exit_block)` pair.
/// * `syms` - `(sym_name, rc_slot_sym)` pair.
/// * `seeds` - `(zero_i32, null_ptr)` dominated fallback values.
/// * `loc` - Source location.
fn setup_program_exit_block<'a, 'ctx>(
    rw: &LlvmRewriteState<'ctx>,
    blocks: (BlockRef<'ctx, 'a>, BlockRef<'ctx, 'a>),
    syms: (&str, &str, bool),
    seeds: (Value<'ctx, 'a>, Value<'ctx, 'a>),
    loc: Location<'ctx>,
) -> Option<Value<'ctx, 'a>> {
    let raw = rw.ctx.raw();
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let (entry_block, exit_block) = blocks;
    let (sym_name, rc_slot_sym, is_recursive) = syms;
    let (zero_i32, null_ptr) = seeds;

    if sym_name.starts_with("__cobol_proc_") {
        let one_64 = append_res0(
            entry_block,
            arith::constant(
                raw,
                IntegerAttribute::new(IntegerType::new(raw, 64).into(), 1).into(),
                loc,
            ),
            zero_i32,
        );
        let slot = append_res0(
            entry_block,
            llvm::alloca(
                raw,
                one_64,
                ptr_ty,
                loc,
                AllocaOptions::new().elem_type(Some(TypeAttribute::new(i32_ty))),
            ),
            null_ptr,
        );
        let _ignored = entry_block.append_operation(llvm::store(
            raw,
            zero_i32,
            slot,
            loc,
            LoadStoreOptions::new(),
        ));
        let exit_flag = append_res0(
            exit_block,
            llvm::load(raw, slot, i32_ty, loc, LoadStoreOptions::new()),
            zero_i32,
        );
        let _ignored = exit_block.append_operation(func::r#return(&[exit_flag], loc));
        Some(slot)
    } else {
        if is_recursive {
            let _ignored = exit_block.append_operation(func::call(
                raw,
                FlatSymbolRefAttribute::new(raw, "coblang_rt_m13_rec_frame_restore"),
                &[],
                &[i32_ty],
                loc,
            ));
        }
        let _ignored = exit_block.append_operation(func::call(
            raw,
            FlatSymbolRefAttribute::new(raw, "coblang_rt_m12_leave_module"),
            &[],
            &[i32_ty],
            loc,
        ));
        let rc_exit_ptr = emit_addressof(rw.ctx, exit_block, rc_slot_sym, null_ptr, loc);
        let exit_rc = append_res0(
            exit_block,
            llvm::load(raw, rc_exit_ptr, i32_ty, loc, LoadStoreOptions::new()),
            zero_i32,
        );
        let _ignored = exit_block.append_operation(func::r#return(&[exit_rc], loc));
        None
    }
}

/// Emits a zero-parameter C-ABI alias function forwarding directly to `sym_name`.
///
/// # Arguments
///
/// * `rw` - Rewrite state.
/// * `sym_name` - Internal canonical MLIR symbol name.
/// * `raw_c_alias` - Unprefixed C-ABI symbol name.
/// * `fn_ty` - `() -> i32` function type.
/// * `i32_ty` - `i32` MLIR type.
/// * `loc` - Source location.
fn emit_zero_arg_c_alias<'ctx>(
    rw: &LlvmRewriteState<'ctx>,
    sym_name: &str,
    raw_c_alias: &str,
    fn_ty: FunctionType<'ctx>,
    i32_ty: Type<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let alias_region = Region::new();
    let alias_blk = alias_region.append_block(Block::new(&[]));
    let call_op = func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, sym_name),
        &[],
        &[i32_ty],
        loc,
    );
    let appended = alias_blk.append_operation(call_op);
    let ret_vals: Vec<Value<'ctx, '_>> = (0..appended.result_count())
        .filter_map(|idx| appended.result(idx).ok().map(Into::into))
        .collect();
    let _ignored = alias_blk.append_operation(func::r#return(&ret_vals, loc));
    let alias_fn = func::func(
        raw,
        StringAttribute::new(raw, raw_c_alias),
        TypeAttribute::new(fn_ty.into()),
        alias_region,
        &[],
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(alias_fn);
}

/// Emits a zero-parameter `() -> ()` cancel-hook alias forwarding directly to `target_cancel_sym`.
///
/// # Arguments
///
/// * `rw` - Rewrite state.
/// * `target_cancel_sym` - Owning cancel reset function symbol.
/// * `alias_cancel_sym` - Public `__coblang_cancel_<ENC>` forwarding symbol.
/// * `loc` - Source location.
fn emit_void_cancel_forward_alias<'ctx>(
    rw: &LlvmRewriteState<'ctx>,
    target_cancel_sym: &str,
    alias_cancel_sym: &str,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let region = Region::new();
    let blk = region.append_block(Block::new(&[]));
    let _ignored = blk.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, target_cancel_sym),
        &[],
        &[],
        loc,
    ));
    let _ignored = blk.append_operation(func::r#return(&[], loc));
    let void_fn_ty = FunctionType::new(raw, &[], &[]);
    let alias_fn = func::func(
        raw,
        StringAttribute::new(raw, alias_cancel_sym),
        TypeAttribute::new(void_fn_ty.into()),
        region,
        &[],
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(alias_fn);
}

/// Marshals all incoming C-ABI arguments of `alias_blk` into the `(ptr_word, meta_word)` array `arr_ptr`.
///
/// # Arguments
///
/// * `alias_blk` - Alias function entry block.
/// * `raw` - MLIR context reference.
/// * `tys` - `(i32_ty, i64_ty, ptr_ty)` MLIR types.
/// * `specs` - Parameter ABI kind strings.
/// * `arr_ptr` - Allocated `2 * argc` `i64` slot array.
/// * `fb32` - Fallback `i32` SSA value.
/// * `loc` - Source location.
fn populate_c_alias_param_slots<'ctx, 'b>(
    alias_blk: BlockRef<'ctx, 'b>,
    raw: &melior::Context,
    tys: (Type<'ctx>, Type<'ctx>, Type<'ctx>),
    specs: &[&str],
    arr_ptr: Value<'ctx, 'b>,
    fb32: Value<'ctx, 'b>,
    loc: Location<'ctx>,
) {
    let (_, i64_ty, ptr_ty) = tys;
    for (idx, (&spec, arg_val)) in specs
        .iter()
        .zip((0..specs.len()).filter_map(|i| alias_blk.argument(i).ok().map(Into::into)))
        .enumerate()
    {
        let (pw, mw) = marshal_c_alias_param(alias_blk, raw, tys, spec, arg_val, fb32, loc);
        let base_slot = i64::try_from(idx * 2).unwrap_or(0);
        let idx0 = append_res0(
            alias_blk,
            arith::constant(raw, IntegerAttribute::new(i64_ty, base_slot).into(), loc),
            fb32,
        );
        let idx1 = append_res0(
            alias_blk,
            arith::constant(
                raw,
                IntegerAttribute::new(i64_ty, base_slot + 1).into(),
                loc,
            ),
            fb32,
        );
        let p0 = append_res0(
            alias_blk,
            llvm::get_element_ptr_dynamic(raw, arr_ptr, &[idx0], i64_ty, ptr_ty, loc),
            fb32,
        );
        let p1 = append_res0(
            alias_blk,
            llvm::get_element_ptr_dynamic(raw, arr_ptr, &[idx1], i64_ty, ptr_ty, loc),
            fb32,
        );
        let _ignored =
            alias_blk.append_operation(llvm::store(raw, pw, p0, loc, LoadStoreOptions::new()));
        let _ignored =
            alias_blk.append_operation(llvm::store(raw, mw, p1, loc, LoadStoreOptions::new()));
    }
}

/// Maps comma-separated C-ABI parameter kind tags into MLIR [`Type`]s.
///
/// # Arguments
///
/// * `raw` - MLIR context reference.
/// * `specs` - Parameter ABI kind strings.
/// * `i32_ty` - `i32` MLIR type.
/// * `i64_ty` - `i64` MLIR type.
/// * `ptr_ty` - `!llvm.ptr` MLIR type.
fn resolve_c_alias_param_types<'ctx>(
    raw: &'ctx melior::Context,
    specs: &[&str],
    i32_ty: Type<'ctx>,
    i64_ty: Type<'ctx>,
    ptr_ty: Type<'ctx>,
) -> Vec<Type<'ctx>> {
    let f32_ty: Type<'ctx> = Type::float32(raw);
    let f64_ty: Type<'ctx> = Type::float64(raw);
    let i128_ty: Type<'ctx> = IntegerType::new(raw, 128).into();
    specs
        .iter()
        .map(|s| match *s {
            "val_i32" | "val_u32" => i32_ty,
            "val_i64" | "val_dec64" => i64_ty,
            "val_dec128" => i128_ty,
            "val_f32" => f32_ty,
            "val_f64" => f64_ty,
            _ => ptr_ty,
        })
        .collect()
}

/// Emits a C-ABI wrapper function forwarding native C calls into a COBOL program/entry symbol.
///
/// # Arguments
///
/// * `rw` - Rewrite state.
/// * `names` - `(sym_name, raw_c_alias, c_abi_params)` tuple.
/// * `fn_ty` - `() -> i32` function type for zero-argument aliases.
/// * `i32_ty` - `i32` MLIR type.
/// * `loc` - Source location.
fn emit_c_alias_wrapper<'ctx>(
    rw: &LlvmRewriteState<'ctx>,
    names: (&str, &str, &str),
    fn_ty: FunctionType<'ctx>,
    i32_ty: Type<'ctx>,
    loc: Location<'ctx>,
) -> FunctionType<'ctx> {
    let (sym_name, raw_c_alias, c_abi_params) = names;
    if c_abi_params.is_empty() {
        emit_zero_arg_c_alias(rw, sym_name, raw_c_alias, fn_ty, i32_ty, loc);
        return fn_ty;
    }

    let raw = rw.ctx.raw();
    let specs: Vec<&str> = c_abi_params.split(',').collect();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let i64_ty: Type<'_> = IntegerType::new(raw, 64).into();
    let param_tys = resolve_c_alias_param_types(raw, &specs, i32_ty, i64_ty, ptr_ty);
    let block_args: Vec<(Type<'_>, Location<'_>)> = param_tys.iter().map(|&t| (t, loc)).collect();
    let alias_region = Region::new();
    let alias_blk = alias_region.append_block(Block::new(&block_args));

    let z32_op = alias_blk.append_operation(arith::constant(
        raw,
        IntegerAttribute::new(i32_ty, 0).into(),
        loc,
    ));
    for fb32 in (0..1).filter_map(|i| z32_op.result(i).ok().map(Into::into)) {
        let argc = i64::try_from(specs.len()).unwrap_or(0);
        let usize_ty = rw.usize_ty();
        let argc_v = append_res0(
            alias_blk,
            arith::constant(raw, IntegerAttribute::new(usize_ty, argc).into(), loc),
            fb32,
        );
        let slots_v = append_res0(
            alias_blk,
            arith::constant(raw, IntegerAttribute::new(i64_ty, argc * 2).into(), loc),
            fb32,
        );
        let arr_ptr = append_res0(
            alias_blk,
            llvm::alloca(
                raw,
                slots_v,
                ptr_ty,
                loc,
                AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
            ),
            fb32,
        );
        populate_c_alias_param_slots(
            alias_blk,
            raw,
            (i32_ty, i64_ty, ptr_ty),
            &specs,
            arr_ptr,
            fb32,
            loc,
        );

        let null_p = append_res0(alias_blk, llvm::zero(ptr_ty, loc), fb32);
        let saved_rc = append_res0(
            alias_blk,
            func::call(
                raw,
                FlatSymbolRefAttribute::new(raw, "coblang_rt_push_call_frame"),
                &[null_p, null_p, argc_v, arr_ptr],
                &[i32_ty],
                loc,
            ),
            fb32,
        );
        let _ignored = alias_blk.append_operation(func::call(
            raw,
            FlatSymbolRefAttribute::new(raw, sym_name),
            &[],
            &[i32_ty],
            loc,
        ));
        let rc_out = append_res0(
            alias_blk,
            func::call(
                raw,
                FlatSymbolRefAttribute::new(raw, "coblang_rt_pop_call_frame"),
                &[saved_rc, fb32],
                &[i32_ty],
                loc,
            ),
            fb32,
        );
        let _ignored = alias_blk.append_operation(func::r#return(&[rc_out], loc));
    }
    let c_fn_ty = FunctionType::new(raw, &param_tys, &[i32_ty]);
    let alias_fn = func::func(
        raw,
        StringAttribute::new(raw, raw_c_alias),
        TypeAttribute::new(c_fn_ty.into()),
        alias_region,
        &[],
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(alias_fn);
    c_fn_ty
}

/// Converts one C ABI argument into `(ptr_word_i64, meta_word_i64)` for `coblang_rt_push_call_frame`.
///
/// # Arguments
///
/// * `blk` - Wrapper entry block.
/// * `raw` - Raw MLIR context.
/// * `tys` - `(i32, i64, !llvm.ptr)` MLIR types.
/// * `spec` - Parameter descriptor (`val_i32`, `val_u32`, `val_i64`, `val_f32`, `val_f64`, `ref_cstr`, `ref_<N>`).
/// * `arg_val` - Incoming C ABI block argument.
/// * `fb` - Fallback SSA value.
/// * `loc` - Source location.
fn marshal_c_alias_param<'ctx, 'b>(
    blk: BlockRef<'ctx, 'b>,
    raw: &'ctx melior::Context,
    tys: (Type<'ctx>, Type<'ctx>, Type<'ctx>),
    spec: &str,
    arg_val: Value<'ctx, 'b>,
    fb: Value<'ctx, 'b>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (i32_ty, i64_ty, _ptr_ty) = tys;
    let z64 = append_res0(
        blk,
        arith::constant(raw, IntegerAttribute::new(i64_ty, 0).into(), loc),
        fb,
    );
    match spec {
        "val_i32" => (
            append_res0(blk, arith::extsi(arg_val, i64_ty, loc), fb),
            z64,
        ),
        "val_u32" => (
            append_res0(blk, arith::extui(arg_val, i64_ty, loc), fb),
            z64,
        ),
        "val_i64" => (arg_val, z64),
        "val_f32" => {
            let b32 = append_res0(blk, arith::bitcast(arg_val, i32_ty, loc), fb);
            (append_res0(blk, arith::extui(b32, i64_ty, loc), fb), z64)
        }
        "val_f64" => (
            append_res0(blk, arith::bitcast(arg_val, i64_ty, loc), fb),
            z64,
        ),
        "val_dec64" | "val_dec128" => marshal_c_alias_dec_float_param(
            blk,
            raw,
            (i64_ty, tys.2),
            spec == "val_dec128",
            arg_val,
            fb,
            loc,
        ),
        "ref_cstr" => {
            let p2i = build_op(
                OperationBuilder::new("llvm.ptrtoint", loc)
                    .add_operands(&[arg_val])
                    .add_results(&[i64_ty]),
                loc,
            );
            let pw = append_res0(blk, p2i, fb);
            let mw = append_res0(
                blk,
                arith::constant(raw, IntegerAttribute::new(i64_ty, 2_i64 << 56).into(), loc),
                fb,
            );
            (pw, mw)
        }
        other => {
            let sz = other
                .strip_prefix("ref_")
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            let p2i = build_op(
                OperationBuilder::new("llvm.ptrtoint", loc)
                    .add_operands(&[arg_val])
                    .add_results(&[i64_ty]),
                loc,
            );
            let pw = append_res0(blk, p2i, fb);
            let mw = append_res0(
                blk,
                arith::constant(raw, IntegerAttribute::new(i64_ty, sz).into(), loc),
                fb,
            );
            (pw, mw)
        }
    }
}

/// Marshals an IEEE 754-2008 `Decimal64Bid` (`i64`) or `Decimal128Bid` (`i128`) C-ABI `BY VALUE` argument
/// into a stack buffer `(ptr_word_i64, byte_len_i64)`.
///
/// # Arguments
///
/// * `blk` - Wrapper entry block.
/// * `raw` - Raw MLIR context.
/// * `tys` - `(i64, !llvm.ptr)` MLIR types.
/// * `is_dec128` - `true` for 16-byte `FLOAT-DECIMAL-34`, `false` for 8-byte `FLOAT-DECIMAL-16`.
/// * `arg_val` - Incoming `i64` or `i128` block argument.
/// * `fb` - Fallback SSA value.
/// * `loc` - Source location.
fn marshal_c_alias_dec_float_param<'ctx, 'b>(
    blk: BlockRef<'ctx, 'b>,
    raw: &'ctx melior::Context,
    tys: (Type<'ctx>, Type<'ctx>),
    is_dec128: bool,
    arg_val: Value<'ctx, 'b>,
    fb: Value<'ctx, 'b>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (i64_ty, ptr_ty) = tys;
    let elem_ty = if is_dec128 {
        IntegerType::new(raw, 128).into()
    } else {
        i64_ty
    };
    let byte_sz = if is_dec128 { 16_i64 } else { 8_i64 };
    let one64 = append_res0(
        blk,
        arith::constant(raw, IntegerAttribute::new(i64_ty, 1).into(), loc),
        fb,
    );
    let slot = append_res0(
        blk,
        llvm::alloca(
            raw,
            one64,
            ptr_ty,
            loc,
            AllocaOptions::new().elem_type(Some(TypeAttribute::new(elem_ty))),
        ),
        fb,
    );
    let _ignored = blk.append_operation(llvm::store(
        raw,
        arg_val,
        slot,
        loc,
        LoadStoreOptions::new(),
    ));
    let p2i = build_op(
        OperationBuilder::new("llvm.ptrtoint", loc)
            .add_operands(&[slot])
            .add_results(&[i64_ty]),
        loc,
    );
    let pw = append_res0(blk, p2i, fb);
    let mw = append_res0(
        blk,
        arith::constant(raw, IntegerAttribute::new(i64_ty, byte_sz).into(), loc),
        fb,
    );
    (pw, mw)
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

/// Rewrites a single operation from a `cobol.program` region into `func`/`arith`/`cf`/`llvm` ops.
///
/// # Arguments
///
/// * `op` - Source operation.
/// * `cursor` - Active function cursor.
/// * `rw` - Module rewrite state.
fn rewrite_single_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &mut LlvmRewriteState<'ctx>,
) {
    let name_id = op.name();
    let op_name = name_id.as_string_ref().as_str().unwrap_or("");
    if op_name == "scf.yield" {
        cursor.pending_scf_yield.clear();
        for idx in 0..op.operand_count() {
            cursor
                .pending_scf_yield
                .push(op_in(op, idx, cursor, cursor.zero_i32));
        }
        return;
    }
    let loc = op.location();

    if op_name == "scf.if" {
        rewrite_scf_if(op, cursor, rw, loc);
        return;
    }

    if op_name == "scf.for" {
        rewrite_scf_for(op, cursor, rw, loc);
        return;
    }

    if let Some(cobol_kind) = CobolOpKind::from_op_name(op_name) {
        rewrite_cobol_dialect_op(cobol_kind, op, cursor, rw, loc);
        return;
    }

    clone_standard_op(op, op_name, cursor, rw, loc);
}

/// Rewrites an `scf.if` operation into `cf.cond_br` + `then`/`else`/`merge` basic blocks.
///
/// # Arguments
///
/// * `op` - `scf.if` operation reference.
/// * `cursor` - Active function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn rewrite_scf_if<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &mut LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let cond_val = op_in(op, 0, cursor, cursor.zero_i32);
    let merge_sig: Vec<(Type<'ctx>, Location<'ctx>)> = (0..op.result_count())
        .filter_map(|i| op.result(i).ok().map(|r| (Value::from(r).r#type(), loc)))
        .collect();
    let then_blk = cursor.region.append_block(Block::new(&[]));
    let else_blk = cursor.region.append_block(Block::new(&[]));
    let merge_blk = cursor.region.append_block(Block::new(&merge_sig));

    let _ignored = cursor.current_block.append_operation(cf::cond_br(
        rw.ctx.raw(),
        cond_val,
        &then_blk,
        &else_blk,
        &[],
        &[],
        loc,
    ));

    let outer_yield = core::mem::take(&mut cursor.pending_scf_yield);
    for (r_idx, reg) in (0..op.region_count()).filter_map(|i| op.region(i).ok().map(|r| (i, r))) {
        let target_blk = if r_idx == 0 { then_blk } else { else_blk };
        cursor.current_block = target_blk;
        cursor.termination = BlockTermination::Open;
        cursor.pending_scf_yield.clear();
        let mut b_cur = reg.first_block();
        while let Some(b_src) = b_cur {
            rewrite_cobol_block(b_src, cursor, rw);
            b_cur = b_src.next_in_region();
        }
        if cursor.termination == BlockTermination::Open {
            let _ignored = cursor.current_block.append_operation(cf::br(
                &merge_blk,
                &cursor.pending_scf_yield,
                loc,
            ));
        }
    }
    cursor.pending_scf_yield = outer_yield;

    let merge_vals: Vec<Value<'ctx, '_>> = (0..merge_sig.len())
        .filter_map(|i| merge_blk.argument(i).ok().map(Into::into))
        .collect();
    record_ssa_results(op, &merge_vals, cursor);
    cursor.current_block = merge_blk;
    cursor.termination = BlockTermination::Open;
}

/// Rewrites an `scf.for` counted loop (with optional `iter_args`) into `header`/`body`/`exit` `cf` blocks.
///
/// # Arguments
///
/// * `op` - `scf.for` operation reference.
/// * `cursor` - Active function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn rewrite_scf_for<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &mut LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let lb = op_in(op, 0, cursor, cursor.zero_i32);
    let ub = op_in(op, 1, cursor, cursor.zero_i32);
    let step = op_in(op, 2, cursor, cursor.zero_i32);
    let init_args: Vec<Value<'ctx, 'a>> = (3..op.operand_count())
        .map(|i| op_in(op, i, cursor, cursor.zero_i32))
        .collect();

    let mut header_sig: Vec<(Type<'ctx>, Location<'ctx>)> = Vec::with_capacity(1 + init_args.len());
    header_sig.push((lb.r#type(), loc));
    for v in &init_args {
        header_sig.push((v.r#type(), loc));
    }

    let header_blk = cursor.region.append_block(Block::new(&header_sig));
    let body_blk = cursor.region.append_block(Block::new(&[]));
    let exit_blk = cursor.region.append_block(Block::new(&[]));

    let mut entry_args = Vec::with_capacity(1 + init_args.len());
    entry_args.push(lb);
    entry_args.extend_from_slice(&init_args);
    let _ignored = cursor
        .current_block
        .append_operation(cf::br(&header_blk, &entry_args, loc));

    let iv_arg: Value<'ctx, 'a> = header_blk.argument(0).map_or(lb, Into::into);
    let iter_vals: Vec<Value<'ctx, 'a>> = (1..header_sig.len())
        .filter_map(|i| header_blk.argument(i).ok().map(Into::into))
        .collect();
    let cond = append_res0(
        header_blk,
        arith::cmpi(rw.ctx.raw(), CmpiPredicate::Slt, iv_arg, ub, loc),
        cursor.zero_i32,
    );
    let _ignored = header_blk.append_operation(cf::cond_br(
        rw.ctx.raw(),
        cond,
        &body_blk,
        &exit_blk,
        &[],
        &[],
        loc,
    ));

    let outer_yield = core::mem::take(&mut cursor.pending_scf_yield);
    let _ignored = op
        .region(0)
        .ok()
        .and_then(|reg| reg.first_block())
        .map(|src_blk| {
            let _ignored = src_blk.argument(0).map(|src_iv| {
                cursor
                    .ssa_values
                    .insert(Value::from(src_iv).to_raw().ptr as usize, iv_arg);
            });
            for (idx, dst_v) in iter_vals.iter().copied().enumerate() {
                let _ignored = src_blk.argument(idx + 1).map(|src_acc| {
                    cursor
                        .ssa_values
                        .insert(Value::from(src_acc).to_raw().ptr as usize, dst_v);
                });
            }
            cursor.current_block = body_blk;
            cursor.termination = BlockTermination::Open;
            cursor.pending_scf_yield.clear();
            rewrite_cobol_block(src_blk, cursor, rw);
        });

    let next_iv = append_res0(cursor.current_block, arith::addi(iv_arg, step, loc), iv_arg);
    let mut back_args = Vec::with_capacity(1 + cursor.pending_scf_yield.len());
    back_args.push(next_iv);
    back_args.extend_from_slice(&cursor.pending_scf_yield);
    let _ignored = cursor
        .current_block
        .append_operation(cf::br(&header_blk, &back_args, loc));
    cursor.pending_scf_yield = outer_yield;

    record_ssa_results(op, &iter_vals, cursor);
    cursor.current_block = exit_blk;
    cursor.termination = BlockTermination::Open;
}

/// Clones a standard `arith.*`, `llvm.*`, or `func.call` operation with remapped operands and results.
///
/// # Arguments
///
/// * `op` - Source operation.
/// * `op_name` - Operation name string.
/// * `cursor` - Active function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn clone_standard_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    op_name: &str,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let mut mapped_ops = Vec::with_capacity(op.operand_count());
    for idx in 0..op.operand_count() {
        mapped_ops.push(op_in(op, idx, cursor, cursor.zero_i32));
    }
    let res_tys: Vec<_> = (0..op.result_count())
        .filter_map(|r_idx| op.result(r_idx).ok().map(|r| r.r#type()))
        .collect();
    if op_name == "cobol_dec.call" {
        let callee = read_str_attr(op, "callee");
        let call_op = func::call(
            rw.ctx.raw(),
            FlatSymbolRefAttribute::new(rw.ctx.raw(), &callee),
            &mapped_ops,
            &res_tys,
            loc,
        );
        let appended = cursor.current_block.append_operation(call_op);
        let new_vals: Vec<_> = (0..res_tys.len())
            .map(|r_idx| appended.result(r_idx).map_or(cursor.zero_i32, Value::from))
            .collect();
        record_ssa_results(op, &new_vals, cursor);
        return;
    }
    let mut attrs = Vec::new();
    for key in [
        "value",
        "predicate",
        "overflowFlags",
        "ordering",
        "alignment",
        "elem_type",
        "rawConstantIndices",
        "isVolatile",
        "mask",
        "callee",
    ] {
        if let Ok(a) = op.attribute(key) {
            attrs.push((Identifier::new(rw.ctx.raw(), key), a));
        }
    }

    let cloned = build_op(
        OperationBuilder::new(op_name, loc)
            .add_operands(&mapped_ops)
            .add_attributes(&attrs)
            .add_results(&res_tys),
        loc,
    );
    if res_tys.is_empty() {
        let _ignored = cursor.current_block.append_operation(cloned);
    } else if op_name == "arith.constant"
        || (op_name == "llvm.alloca"
            && mapped_ops
                .first()
                .is_some_and(|v| cursor.entry_constants.contains(&(v.to_raw().ptr as usize))))
    {
        let inserted = cursor
            .entry_block
            .insert_operation_after(cursor.last_entry_insert, cloned);
        cursor.last_entry_insert = inserted;
        let new_val = inserted.result(0).map_or(cursor.zero_i32, Value::from);
        if op_name == "arith.constant" {
            let _ignored = cursor.entry_constants.insert(new_val.to_raw().ptr as usize);
        }
        record_ssa_results(op, &[new_val], cursor);
    } else {
        let appended = cursor.current_block.append_operation(cloned);
        let new_vals: Vec<_> = (0..res_tys.len())
            .map(|r_idx| appended.result(r_idx).map_or(cursor.zero_i32, Value::from))
            .collect();
        record_ssa_results(op, &new_vals, cursor);
    }
}

/// Rewrites a `cobol.*` dialect operation into `func`/`arith`/`cf`/`llvm` operations.
///
/// # Arguments
///
/// * `kind` - Classified [`CobolOpKind`].
/// * `op` - Source operation reference.
/// * `cursor` - Active function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn rewrite_cobol_dialect_op<'a, 'ctx>(
    kind: CobolOpKind,
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &mut LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    match kind {
        CobolOpKind::FieldView => lower_field_view(op, cursor, rw, loc),
        CobolOpKind::Subscript => lower_subscript_op(op, cursor, rw, loc),
        CobolOpKind::RefMod => lower_refmod_op(op, cursor, rw, loc),
        CobolOpKind::PerformRange => {
            if let Some(callee_sym) = crate::passes::promote_perform::promoted_callee_attr(op) {
                let is_tail = crate::passes::promote_perform::is_tail_perform_attr(op);
                crate::passes::promote_perform::emit_promoted_perform_func_call(
                    &callee_sym,
                    is_tail,
                    cursor,
                    rw,
                    loc,
                );
            } else {
                lower_perform_range_cfg(op, cursor, rw, loc);
            }
        }
        CobolOpKind::Alter => lower_alter_cfg(op, cursor, rw, loc),
        CobolOpKind::Loop => lower_loop_cfg(op, cursor, rw, loc),
        CobolOpKind::Sentence => lower_sentence_cfg(op, cursor, rw, loc),
        CobolOpKind::FlowExit => lower_flow_exit_cfg(op, cursor, rw, loc),
        CobolOpKind::Goto => lower_goto_cfg(op, cursor, rw, loc),
        CobolOpKind::RtDispatch => lower_rt_dispatch_op(op, cursor, rw, loc),
        CobolOpKind::GetReturnCode => lower_get_rc(op, cursor, rw, loc),
        CobolOpKind::SetReturnCode => lower_set_rc(op, cursor, rw, loc),
        CobolOpKind::Init => lower_init_op(op, cursor, rw, loc),
        CobolOpKind::Move => lower_move_op(op, cursor, rw, loc),
        CobolOpKind::Arith => lower_arith_op(op, cursor, loc),
        CobolOpKind::Cmp => lower_cmp_op(op, cursor, rw, loc),
        CobolOpKind::Trim => lower_trim_op(op, cursor, rw, loc),
        CobolOpKind::Display => lower_display_op(op, cursor, rw, loc),
        CobolOpKind::Call => lower_call_op(op, cursor, rw, loc),
        CobolOpKind::StopRun => lower_stop_run_op(op, cursor, rw, loc),
        CobolOpKind::Goback => lower_goback_op(op, cursor, rw, loc),
        _ => {}
    }
}

/// Lowers `cobol.field_view` to `llvm.mlir.addressof` (+ `llvm.getelementptr` when `byte_offset > 0`).
///
/// # Arguments
///
/// * `op` - `cobol.field_view` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn lower_field_view<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let storage_sym = read_str_attr(op, "storage_sym");
    if let Some(fn_sym) = storage_sym.strip_prefix("__func_addr:") {
        let i32_ty = IntegerType::new(rw.ctx.raw(), 32).into();
        let fn_ty = FunctionType::new(rw.ctx.raw(), &[], &[i32_ty]);
        let ptr_ty = llvm_ptr_type(rw.ctx);
        let fn_val = append_res0(
            cursor.current_block,
            func::constant(
                rw.ctx.raw(),
                FlatSymbolRefAttribute::new(rw.ctx.raw(), fn_sym),
                fn_ty,
                loc,
            ),
            cursor.null_ptr,
        );
        let cast_op = build_op(
            OperationBuilder::new("builtin.unrealized_conversion_cast", loc)
                .add_operands(&[fn_val])
                .add_results(&[ptr_ty]),
            loc,
        );
        let ptr_val = append_res0(cursor.current_block, cast_op, cursor.null_ptr);
        record_ssa_results(op, &[ptr_val], cursor);
        return;
    }
    let byte_offset = read_i64_attr(op, "byte_offset");
    let base_ptr = emit_addressof(
        rw.ctx,
        cursor.current_block,
        &storage_sym,
        cursor.null_ptr,
        loc,
    );
    let final_ptr = if byte_offset > 0 {
        let i8_ty = IntegerType::new(rw.ctx.raw(), 8).into();
        let ptr_ty = llvm_ptr_type(rw.ctx);
        let idx = i32::try_from(byte_offset).unwrap_or(0);
        let gep = llvm::get_element_ptr(
            rw.ctx.raw(),
            base_ptr,
            DenseI32ArrayAttribute::new(rw.ctx.raw(), &[idx]),
            i8_ty,
            ptr_ty,
            loc,
        );
        append_res0(cursor.current_block, gep, base_ptr)
    } else {
        base_ptr
    };
    record_ssa_results(op, &[final_ptr], cursor);
}

/// Lowers `cobol.get_return_code` to an `i32` load from `@<rc_slot_sym>`.
///
/// # Arguments
///
/// * `op` - `cobol.get_return_code` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn lower_get_rc<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let i32_ty = IntegerType::new(rw.ctx.raw(), 32).into();
    let ptr = emit_addressof(
        rw.ctx,
        cursor.current_block,
        &cursor.rc_slot_sym,
        cursor.null_ptr,
        loc,
    );
    let loaded = append_res0(
        cursor.current_block,
        llvm::load(rw.ctx.raw(), ptr, i32_ty, loc, LoadStoreOptions::new()),
        cursor.zero_i32,
    );
    record_ssa_results(op, &[loaded], cursor);
}

/// Lowers `cobol.set_return_code` to an `i32` store into `@<rc_slot_sym>`.
///
/// # Arguments
///
/// * `op` - `cobol.set_return_code` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn lower_set_rc<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let val = op_in(op, 0, cursor, cursor.zero_i32);
    let ptr = emit_addressof(
        rw.ctx,
        cursor.current_block,
        &cursor.rc_slot_sym,
        cursor.null_ptr,
        loc,
    );
    let _ignored = cursor.current_block.append_operation(llvm::store(
        rw.ctx.raw(),
        val,
        ptr,
        loc,
        LoadStoreOptions::new(),
    ));
}

/// Emits `llvm.intr.memset(dst, fill_byte, byte_len, isVolatile=false)`.
///
/// # Arguments
///
/// * `rw` - Module rewrite state.
/// * `block` - Target block.
/// * `dst_ptr` - Destination `!llvm.ptr`.
/// * `fill_i64` - Fill byte value (`0..=255`).
/// * `byte_len` - Byte length (`i64`).
/// * `fallback` - Fallback value.
/// * `loc` - Source location.
fn emit_memset<'a, 'ctx>(
    rw: &LlvmRewriteState<'ctx>,
    block: BlockRef<'ctx, 'a>,
    dst_ptr: Value<'ctx, 'a>,
    fill_i64: i64,
    byte_len: i64,
    fallback: Value<'ctx, 'a>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let i8_ty = IntegerType::new(raw, 8).into();
    let i64_ty = IntegerType::new(raw, 64).into();
    let fill_val = append_res0(
        block,
        arith::constant(
            raw,
            IntegerAttribute::new(i8_ty, fill_i64 & 0xFF).into(),
            loc,
        ),
        fallback,
    );
    let len_val = append_res0(
        block,
        arith::constant(raw, IntegerAttribute::new(i64_ty, byte_len).into(), loc),
        fallback,
    );
    let op = build_op(
        OperationBuilder::new("llvm.intr.memset", loc)
            .add_operands(&[dst_ptr, fill_val, len_val])
            .add_attributes(&[(
                Identifier::new(raw, "isVolatile"),
                BoolAttribute::new(raw, false).into(),
            )]),
        loc,
    );
    let _ignored = block.append_operation(op);
}

/// Lowers `cobol.init` to `llvm.intr.memset`.
///
/// # Arguments
///
/// * `op` - `cobol.init` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn lower_init_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let dst_ptr = op_in(op, 0, cursor, cursor.null_ptr);
    let byte_len = read_i64_attr(op, "byte_len").max(1);
    let fill_val = read_i64_attr(op, "fill_byte") & 0xFF;
    emit_memset(
        rw,
        cursor.current_block,
        dst_ptr,
        fill_val,
        byte_len,
        cursor.zero_i32,
        loc,
    );
}

/// Lowers `cobol.move` (`i32_to_be`, `i32_to_ne`, or `bytes_copy_pad`).
///
/// # Arguments
///
/// * `op` - `cobol.move` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn lower_move_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let encoding = read_str_attr(op, "encoding");
    let src_len = read_i64_attr(op, "src_byte_len");
    let dst_len = read_i64_attr(op, "dst_byte_len").max(1);
    let dst_ptr = op_in(op, 1, cursor, cursor.null_ptr);

    if encoding == "bytes_copy_pad" {
        let src_ptr = op_in(op, 0, cursor, cursor.null_ptr);
        emit_memset(
            rw,
            cursor.current_block,
            dst_ptr,
            i64::from(b' '),
            dst_len,
            cursor.zero_i32,
            loc,
        );
        let copy_len = src_len.min(dst_len);
        if copy_len > 0 {
            let i64_ty = IntegerType::new(raw, 64).into();
            let len_val = append_res0(
                cursor.current_block,
                arith::constant(raw, IntegerAttribute::new(i64_ty, copy_len).into(), loc),
                cursor.zero_i32,
            );
            let memcpy_op = build_op(
                OperationBuilder::new("llvm.intr.memcpy", loc)
                    .add_operands(&[dst_ptr, src_ptr, len_val])
                    .add_attributes(&[(
                        Identifier::new(raw, "isVolatile"),
                        BoolAttribute::new(raw, false).into(),
                    )]),
                loc,
            );
            let _ignored = cursor.current_block.append_operation(memcpy_op);
        }
        return;
    }

    let src_i32 = op_in(op, 0, cursor, cursor.zero_i32);
    let bits = u32::try_from(dst_len.saturating_mul(8)).unwrap_or(32);
    let target_int_ty: Type<'_> = IntegerType::new(raw, bits).into();

    let narrowed = if dst_len < 4 {
        append_res0(
            cursor.current_block,
            arith::trunci(src_i32, target_int_ty, loc),
            src_i32,
        )
    } else {
        src_i32
    };

    let stored_val =
        if !rw.target_endianness.is_big_endian() && encoding == "i32_to_be" && dst_len > 1 {
            append_res0(
                cursor.current_block,
                llvm::intr_bswap(narrowed, target_int_ty, loc),
                narrowed,
            )
        } else {
            narrowed
        };

    let _ignored = cursor.current_block.append_operation(llvm::store(
        raw,
        stored_val,
        dst_ptr,
        loc,
        LoadStoreOptions::new(),
    ));
}

/// Lowers `cobol.arith` to `arith.addi` / `arith.subi` / `arith.muli` / `arith.divsi`.
///
/// # Arguments
///
/// * `op` - `cobol.arith` operation.
/// * `cursor` - Function cursor.
/// * `loc` - Source location.
fn lower_arith_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    loc: Location<'ctx>,
) {
    let lhs = op_in(op, 0, cursor, cursor.zero_i32);
    let rhs = op_in(op, 1, cursor, cursor.zero_i32);
    let kind = read_str_attr(op, "arith_kind");
    let arith_op = match kind.as_str() {
        "sub" => arith::subi(lhs, rhs, loc),
        "mul" => arith::muli(lhs, rhs, loc),
        "div" => arith::divsi(lhs, rhs, loc),
        _ => arith::addi(lhs, rhs, loc),
    };
    let res = append_res0(cursor.current_block, arith_op, cursor.zero_i32);
    record_ssa_results(op, &[res], cursor);
}

/// Lowers `cobol.cmp` to `arith.cmpi`.
///
/// # Arguments
///
/// * `op` - `cobol.cmp` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn lower_cmp_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let lhs = op_in(op, 0, cursor, cursor.zero_i32);
    let rhs = op_in(op, 1, cursor, cursor.zero_i32);
    let rel = read_str_attr(op, "rel_op");
    let pred = match rel.as_str() {
        "ne" => CmpiPredicate::Ne,
        "lt" => CmpiPredicate::Slt,
        "le" => CmpiPredicate::Sle,
        "gt" => CmpiPredicate::Sgt,
        "ge" => CmpiPredicate::Sge,
        _ => CmpiPredicate::Eq,
    };
    let cmp_op = arith::cmpi(rw.ctx.raw(), pred, lhs, rhs, loc);
    let res = append_res0(cursor.current_block, cmp_op, cursor.zero_i32);
    record_ssa_results(op, &[res], cursor);
}

/// Lowers `cobol.trim` into stack slots + `@coblang_rt_trim` call.
///
/// # Arguments
///
/// * `op` - `cobol.trim` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn lower_trim_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let i64_ty: Type<'_> = IntegerType::new(raw, 64).into();

    let src_ptr = op_in(op, 0, cursor, cursor.null_ptr);
    let src_len = op_in(op, 1, cursor, cursor.zero_i32);
    let dir = i32::try_from(read_i64_attr(op, "direction")).unwrap_or(0);

    let mode_val = append_res0(
        cursor.current_block,
        arith::constant(
            raw,
            IntegerAttribute::new(i32_ty, i64::from(dir)).into(),
            loc,
        ),
        cursor.zero_i32,
    );

    let usize_ty = rw.usize_ty();
    let src_len_usize = rw.coerce_to_usize(src_len, cursor.current_block, cursor.zero_i32, loc);

    let out_ptr_slot =
        emit_reusable_entry_alloca(rw, cursor, ScratchSlotRole::TrimOutPtr, 1, ptr_ty, loc);
    let out_len_slot =
        emit_reusable_entry_alloca(rw, cursor, ScratchSlotRole::TrimOutLen, 1, usize_ty, loc);

    let _ignored = cursor.current_block.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, "coblang_rt_trim"),
        &[src_ptr, src_len_usize, mode_val, out_ptr_slot, out_len_slot],
        &[i32_ty],
        loc,
    ));

    let trimmed_ptr = append_res0(
        cursor.current_block,
        llvm::load(raw, out_ptr_slot, ptr_ty, loc, LoadStoreOptions::new()),
        cursor.null_ptr,
    );
    let raw_trimmed_len = append_res0(
        cursor.current_block,
        llvm::load(raw, out_len_slot, usize_ty, loc, LoadStoreOptions::new()),
        cursor.zero_i32,
    );
    let trimmed_len = if usize_ty == i64_ty {
        raw_trimmed_len
    } else {
        append_res0(
            cursor.current_block,
            arith::extui(raw_trimmed_len, i64_ty, loc),
            cursor.zero_i32,
        )
    };
    record_ssa_results(op, &[trimmed_ptr, trimmed_len], cursor);
}

/// Emits (or reuses) a coalesced static `llvm.alloca` of `elem_ty[count]` in `cursor.entry_block`.
///
/// # Arguments
///
/// * `rw` - Module rewrite state.
/// * `cursor` - Mutable function cursor owning `entry_block` and `reusable_allocas`.
/// * `role` - Logical [`ScratchSlotRole`].
/// * `count` - Positive static element count (`>= 1`).
/// * `elem_ty` - Element MLIR [`Type`].
/// * `loc` - Source location.
fn emit_reusable_entry_alloca<'a, 'ctx>(
    rw: &LlvmRewriteState<'ctx>,
    cursor: &mut FnCursor<'a, 'ctx>,
    role: ScratchSlotRole,
    count: i64,
    elem_ty: Type<'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'a> {
    let entry_blk = cursor.entry_block;
    let fallback = cursor.null_ptr;
    *cursor
        .reusable_allocas
        .entry((role, count))
        .or_insert_with(|| {
            let raw = rw.ctx.raw();
            let ptr_ty = llvm_ptr_type(rw.ctx);
            let i64_ty: Type<'_> = IntegerType::new(raw, 64).into();
            entry_blk.first_operation().map_or(fallback, |anchor| {
                let cnt_ref = entry_blk.insert_operation_after(
                    anchor,
                    arith::constant(raw, IntegerAttribute::new(i64_ty, count).into(), loc),
                );
                let cnt_val = cnt_ref.result(0).map_or(fallback, Value::from);
                let alloca_ref = entry_blk.insert_operation_after(
                    cnt_ref,
                    llvm::alloca(
                        raw,
                        cnt_val,
                        ptr_ty,
                        loc,
                        AllocaOptions::new().elem_type(Some(TypeAttribute::new(elem_ty))),
                    ),
                );
                alloca_ref.result(0).map_or(fallback, Value::from)
            })
        })
}

/// Stores `val` at `arr_base[idx]` with element type `elem_ty`.
///
/// # Arguments
///
/// * `rw` - Module rewrite state.
/// * `block` - Target block.
/// * `arr_base` - Array base `!llvm.ptr`.
/// * `idx` - Constant element index.
/// * `elem_ty` - Element MLIR [`Type`].
/// * `val` - Value to store.
/// * `loc` - Source location.
fn store_array_elem<'a, 'ctx>(
    rw: &LlvmRewriteState<'ctx>,
    block: BlockRef<'ctx, 'a>,
    arr_base: Value<'ctx, 'a>,
    idx: i32,
    elem_ty: Type<'ctx>,
    val: Value<'ctx, 'a>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let idx_attr = DenseI32ArrayAttribute::new(raw, &[idx]);
    let slot = append_res0(
        block,
        llvm::get_element_ptr(raw, arr_base, idx_attr, elem_ty, ptr_ty, loc),
        arr_base,
    );
    let _ignored =
        block.append_operation(llvm::store(raw, val, slot, loc, LoadStoreOptions::new()));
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

/// Populates element `idx` across all four `DisplayStackArrays` for `op`.
///
/// # Arguments
///
/// * `op` - Source `cobol.display` operation.
/// * `idx` - Zero-based operand item index.
/// * `meta` - Tuple `(kind_tag, scale_val)` for item `idx`.
/// * `arrays` - Destination [`DisplayStackArrays`].
/// * `cursor` - Active function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn populate_display_slot<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    idx: usize,
    meta: (i64, i64),
    arrays: &DisplayStackArrays<'ctx, 'a>,
    cursor: &FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let i8_ty: Type<'_> = IntegerType::new(raw, 8).into();
    let i16_ty: Type<'_> = IntegerType::new(raw, 16).into();
    let usize_ty = rw.usize_ty();

    let p_val = op_in(op, idx * 2, cursor, cursor.null_ptr);
    let l_val = op_in(op, idx * 2 + 1, cursor, cursor.zero_i32);
    let l_usize = rw.coerce_to_usize(l_val, cursor.current_block, cursor.zero_i32, loc);
    let idx_i32 = i32::try_from(idx).unwrap_or(0);

    let k_val = append_res0(
        cursor.current_block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, meta.0).into(), loc),
        cursor.zero_i32,
    );
    let s_val = append_res0(
        cursor.current_block,
        arith::constant(raw, IntegerAttribute::new(i16_ty, meta.1).into(), loc),
        cursor.zero_i32,
    );

    let blk = cursor.current_block;
    store_array_elem(rw, blk, arrays.ptrs, idx_i32, ptr_ty, p_val, loc);
    store_array_elem(rw, blk, arrays.lens, idx_i32, usize_ty, l_usize, loc);
    store_array_elem(rw, blk, arrays.kinds, idx_i32, i8_ty, k_val, loc);
    store_array_elem(rw, blk, arrays.scales, idx_i32, i16_ty, s_val, loc);
}

/// Lowers `cobol.display` into stack descriptor arrays + `@coblang_rt_display` call.
///
/// # Arguments
///
/// * `op` - `cobol.display` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn lower_display_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let i8_ty: Type<'_> = IntegerType::new(raw, 8).into();
    let i16_ty: Type<'_> = IntegerType::new(raw, 16).into();
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let usize_ty = rw.usize_ty();

    let device = read_i64_attr(op, "device");
    let advancing = read_i64_attr(op, "advancing");
    let kinds = read_i32_array_attr(op, "item_kinds");
    let scales = read_i32_array_attr(op, "item_scales");
    let count = op.operand_count() / 2;
    let alloc_count = i64::try_from(count.max(1)).unwrap_or(1);

    let arrays = DisplayStackArrays {
        ptrs: emit_reusable_entry_alloca(
            rw,
            cursor,
            ScratchSlotRole::DisplayPtrs,
            alloc_count,
            ptr_ty,
            loc,
        ),
        lens: emit_reusable_entry_alloca(
            rw,
            cursor,
            ScratchSlotRole::DisplayLens,
            alloc_count,
            usize_ty,
            loc,
        ),
        kinds: emit_reusable_entry_alloca(
            rw,
            cursor,
            ScratchSlotRole::DisplayKinds,
            alloc_count,
            i8_ty,
            loc,
        ),
        scales: emit_reusable_entry_alloca(
            rw,
            cursor,
            ScratchSlotRole::DisplayScales,
            alloc_count,
            i16_ty,
            loc,
        ),
    };

    for idx in 0..count {
        let k_raw = i64::from(kinds.get(idx).copied().unwrap_or(0));
        let s_raw = i64::from(scales.get(idx).copied().unwrap_or(0));
        populate_display_slot(op, idx, (k_raw, s_raw), &arrays, cursor, rw, loc);
    }

    let dev_val = append_res0(
        cursor.current_block,
        arith::constant(raw, IntegerAttribute::new(i32_ty, device).into(), loc),
        cursor.zero_i32,
    );
    let adv_val = append_res0(
        cursor.current_block,
        arith::constant(raw, IntegerAttribute::new(i32_ty, advancing).into(), loc),
        cursor.zero_i32,
    );
    let cnt_val = append_res0(
        cursor.current_block,
        arith::constant(
            raw,
            IntegerAttribute::new(usize_ty, i64::try_from(count).unwrap_or(0)).into(),
            loc,
        ),
        cursor.zero_i32,
    );

    let _ignored = cursor.current_block.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, "coblang_rt_display"),
        &[
            dev_val,
            adv_val,
            arrays.ptrs,
            arrays.lens,
            arrays.kinds,
            arrays.scales,
            cnt_val,
        ],
        &[i32_ty],
        loc,
    ));
}

/// Lowers `cobol.call` (static intra-module call or dynamic `coblang_rt_call_dynamic` call).
///
/// # Arguments
///
/// * `op` - `cobol.call` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn lower_call_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &FnCursor<'a, 'ctx>,
    rw: &mut LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let usize_ty = rw.usize_ty();

    let dispatch = read_str_attr(op, "dispatch");
    let callee = read_str_attr(op, "callee");
    let rc_ptr = emit_addressof(
        rw.ctx,
        cursor.current_block,
        &cursor.rc_slot_sym,
        cursor.null_ptr,
        loc,
    );

    if dispatch == "static" {
        let _ignored = cursor.current_block.append_operation(func::call(
            raw,
            FlatSymbolRefAttribute::new(raw, "coblang_rt_enter_call"),
            &[],
            &[],
            loc,
        ));
        let callee_rc = append_res0(
            cursor.current_block,
            func::call(
                raw,
                FlatSymbolRefAttribute::new(raw, &callee),
                &[],
                &[i32_ty],
                loc,
            ),
            cursor.zero_i32,
        );
        let _ignored = cursor.current_block.append_operation(func::call(
            raw,
            FlatSymbolRefAttribute::new(raw, "coblang_rt_leave_call"),
            &[],
            &[],
            loc,
        ));
        let _ignored = cursor.current_block.append_operation(llvm::store(
            raw,
            callee_rc,
            rc_ptr,
            loc,
            LoadStoreOptions::new(),
        ));
    } else {
        let id = rw.dyn_name_counter;
        rw.dyn_name_counter = rw.dyn_name_counter.saturating_add(1);
        let name_sym = format!("__coblang_call_name_{id}");
        let name_bytes = callee.as_bytes();
        let backing = if name_bytes.is_empty() {
            b" "
        } else {
            name_bytes
        };
        emit_raw_byte_global(
            rw,
            &name_sym,
            backing,
            1,
            1,
            GlobalMutability::ReadOnly,
            loc,
        );

        let name_ptr = emit_addressof(
            rw.ctx,
            cursor.current_block,
            &name_sym,
            cursor.null_ptr,
            loc,
        );
        let name_len = append_res0(
            cursor.current_block,
            arith::constant(
                raw,
                IntegerAttribute::new(usize_ty, i64::try_from(name_bytes.len()).unwrap_or(0))
                    .into(),
                loc,
            ),
            cursor.zero_i32,
        );
        let _ignored = cursor.current_block.append_operation(func::call(
            raw,
            FlatSymbolRefAttribute::new(raw, "coblang_rt_call_dynamic"),
            &[name_ptr, name_len, rc_ptr],
            &[i32_ty],
            loc,
        ));
    }
}

/// Lowers `cobol.stop_run` into `@coblang_rt_prepare_stop_run` + `@exit` + `cf.br ^exit`.
///
/// # Arguments
///
/// * `op` - `cobol.stop_run` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn lower_stop_run_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let status = op_in(op, 0, cursor, cursor.zero_i32);

    let prepared = append_res0(
        cursor.current_block,
        func::call(
            raw,
            FlatSymbolRefAttribute::new(raw, "coblang_rt_prepare_stop_run"),
            &[status],
            &[i32_ty],
            loc,
        ),
        status,
    );
    let _ignored = cursor.current_block.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, rw.exit_fn_sym()),
        &[prepared],
        &[],
        loc,
    ));
    let _ignored = cursor
        .current_block
        .append_operation(cf::br(&cursor.exit_block, &[], loc));
    cursor.termination = BlockTermination::Terminated;
}

/// Sign-extends `val` to `i64` if its integer bitwidth is smaller than 64 bits.
///
/// # Arguments
///
/// * `raw` - MLIR context.
/// * `val` - Integer SSA value (`i32` or `i64`).
/// * `i64_ty` - Target `i64` type.
/// * `block` - Current insertion block.
/// * `fallback` - Dominated `i64` fallback.
/// * `loc` - Source location.
fn coerce_to_i64<'a, 'ctx>(
    val: Value<'ctx, 'a>,
    i64_ty: Type<'ctx>,
    block: BlockRef<'ctx, 'a>,
    fallback: Value<'ctx, 'a>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'a> {
    if val.r#type() == i64_ty {
        val
    } else {
        append_res0(block, arith::extsi(val, i64_ty, loc), fallback)
    }
}

/// Lowers `cobol.subscript` to 1-based stride offset calculation + `llvm.getelementptr`.
///
/// # Arguments
///
/// * `op` - `cobol.subscript` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn lower_subscript_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let i64_ty: Type<'_> = IntegerType::new(raw, 64).into();
    let i8_ty: Type<'_> = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(rw.ctx);

    let base_ptr = op_in(op, 0, cursor, cursor.null_ptr);
    let strides = read_i32_array_attr(op, "strides");
    let one_64 = append_res0(
        cursor.current_block,
        arith::constant(raw, IntegerAttribute::new(i64_ty, 1).into(), loc),
        cursor.zero_i32,
    );
    let mut total_off = append_res0(
        cursor.current_block,
        arith::constant(raw, IntegerAttribute::new(i64_ty, 0).into(), loc),
        cursor.zero_i32,
    );

    for (dim_idx, &stride_i32) in strides.iter().enumerate() {
        let raw_idx = op_in(op, dim_idx + 1, cursor, one_64);
        let idx_val = coerce_to_i64(raw_idx, i64_ty, cursor.current_block, one_64, loc);
        let zero_based = append_res0(
            cursor.current_block,
            arith::subi(idx_val, one_64, loc),
            one_64,
        );
        let stride_64 = append_res0(
            cursor.current_block,
            arith::constant(
                raw,
                IntegerAttribute::new(i64_ty, i64::from(stride_i32)).into(),
                loc,
            ),
            one_64,
        );
        let scaled = append_res0(
            cursor.current_block,
            arith::muli(zero_based, stride_64, loc),
            one_64,
        );
        total_off = append_res0(
            cursor.current_block,
            arith::addi(total_off, scaled, loc),
            one_64,
        );
    }

    let gep = llvm::get_element_ptr_dynamic(raw, base_ptr, &[total_off], i8_ty, ptr_ty, loc);
    let elem_ptr = append_res0(cursor.current_block, gep, base_ptr);
    record_ssa_results(op, &[elem_ptr], cursor);
}

/// Lowers `cobol.refmod` to `(ptr + max(0, off - 1), opt_len.unwrap_or(max(0, base_len - (off - 1))))`.
///
/// # Arguments
///
/// * `op` - `cobol.refmod` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn lower_refmod_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let i64_ty: Type<'_> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(rw.ctx);

    let z64 = append_res0(
        cursor.current_block,
        arith::constant(raw, IntegerAttribute::new(i64_ty, 0).into(), loc),
        cursor.zero_i32,
    );
    let one_64 = append_res0(
        cursor.current_block,
        arith::constant(raw, IntegerAttribute::new(i64_ty, 1).into(), loc),
        cursor.zero_i32,
    );

    let view_ptr = op_in(op, 0, cursor, cursor.null_ptr);
    let base_len_raw = op_in(op, 1, cursor, z64);
    let base_len = coerce_to_i64(base_len_raw, i64_ty, cursor.current_block, z64, loc);
    let one_based_raw = op_in(op, 2, cursor, one_64);
    let one_based = coerce_to_i64(one_based_raw, i64_ty, cursor.current_block, one_64, loc);
    let has_len = op.operand_count() >= 4;
    let char_width = read_str_attr(op, "char_width");

    if char_width == "2" {
        let opt_char_len = has_len.then(|| {
            let len_raw = op_in(op, 3, cursor, z64);
            coerce_to_i64(len_raw, i64_ty, cursor.current_block, z64, loc)
        });
        let (sliced_ptr, final_len) = crate::lower_m17::lower_utf16_refmod_llvm(
            raw,
            cursor.current_block,
            (view_ptr, base_len, one_based, opt_char_len),
            rw.ctx,
            z64,
            loc,
        );
        record_ssa_results(op, &<[_; 2]>::from((sliced_ptr, final_len)), cursor);
        return;
    }

    if char_width == "utf8" {
        let opt_char_cnt = has_len.then(|| {
            let len_raw = op_in(op, 3, cursor, z64);
            coerce_to_i64(len_raw, i64_ty, cursor.current_block, z64, loc)
        });
        let (sliced_ptr, final_len) = lower_utf8_refmod_llvm(
            rw,
            cursor.current_block,
            (view_ptr, base_len, one_based, opt_char_cnt),
            ptr_ty,
            z64,
            loc,
        );
        record_ssa_results(op, &<[_; 2]>::from((sliced_ptr, final_len)), cursor);
        return;
    }

    let req_len_opt = has_len.then(|| {
        let len_raw = op_in(op, 3, cursor, z64);
        coerce_to_i64(len_raw, i64_ty, cursor.current_block, z64, loc)
    });
    let is_checked = read_str_attr(op, "bounds_mode") == "checked";
    let (sliced_ptr, final_len) = if is_checked {
        clamp_byte_refmod_slice_llvm(
            raw,
            cursor.current_block,
            (view_ptr, base_len, one_based, req_len_opt),
            ptr_ty,
            z64,
            loc,
        )
    } else {
        unchecked_byte_refmod_slice_llvm(
            raw,
            cursor.current_block,
            (view_ptr, base_len, one_based, req_len_opt),
            ptr_ty,
            z64,
            loc,
        )
    };
    record_ssa_results(op, &<[_; 2]>::from((sliced_ptr, final_len)), cursor);
}

/// Computes unchecked 1-based byte-offset reference modification `(ptr + max(0, off - 1), req_len.unwrap_or(max(0, base_len - off)))`.
///
/// # Arguments
///
/// * `raw` - Raw Melior MLIR [`melior::Context`].
/// * `block` - Target LLVM block.
/// * `slice_args` - `(view_ptr, base_len, one_based, req_len_opt)` operands.
/// * `ptr_ty` - Opaque `!llvm.ptr` type.
/// * `z64` - Fallback zero `i64` SSA value.
/// * `loc` - Source location.
fn unchecked_byte_refmod_slice_llvm<'ctx, 'a>(
    raw: &'ctx melior::Context,
    block: BlockRef<'ctx, 'a>,
    slice_args: (
        Value<'ctx, 'a>,
        Value<'ctx, 'a>,
        Value<'ctx, 'a>,
        Option<Value<'ctx, 'a>>,
    ),
    ptr_ty: Type<'ctx>,
    z64: Value<'ctx, 'a>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'a>, Value<'ctx, 'a>) {
    let (view_ptr, base_len, one_based, req_len_opt) = slice_args;
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let one_64 = append_res0(
        block,
        arith::constant(raw, IntegerAttribute::new(i64_ty, 1).into(), loc),
        z64,
    );
    let raw_off = append_res0(block, arith::subi(one_based, one_64, loc), z64);
    let is_neg = append_res0(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, raw_off, z64, loc),
        z64,
    );
    let non_neg_off = append_res0(block, arith::select(is_neg, z64, raw_off, loc), z64);
    let gep = llvm::get_element_ptr_dynamic(raw, view_ptr, &[non_neg_off], i8_ty, ptr_ty, loc);
    let sliced_ptr = append_res0(block, gep, view_ptr);
    let final_len = req_len_opt.map_or_else(
        || {
            let rem = append_res0(block, arith::subi(base_len, non_neg_off, loc), z64);
            let rem_neg = append_res0(
                block,
                arith::cmpi(raw, CmpiPredicate::Slt, rem, z64, loc),
                z64,
            );
            append_res0(block, arith::select(rem_neg, z64, rem, loc), z64)
        },
        |req_len| {
            let len_neg = append_res0(
                block,
                arith::cmpi(raw, CmpiPredicate::Slt, req_len, z64, loc),
                z64,
            );
            append_res0(block, arith::select(len_neg, z64, req_len, loc), z64)
        },
    );
    (sliced_ptr, final_len)
}

/// Clamps 1-based byte-offset reference modification `(view_ptr, base_len, one_based, req_len_opt)`.
///
/// # Arguments
///
/// * `raw` - Raw Melior MLIR [`melior::Context`].
/// * `block` - Target LLVM block.
/// * `slice_args` - `(view_ptr, base_len, one_based, req_len_opt)` operands.
/// * `ptr_ty` - Opaque `!llvm.ptr` type.
/// * `z64` - Fallback zero `i64` SSA value.
/// * `loc` - Source location.
fn clamp_byte_refmod_slice_llvm<'ctx, 'a>(
    raw: &'ctx melior::Context,
    block: BlockRef<'ctx, 'a>,
    slice_args: (
        Value<'ctx, 'a>,
        Value<'ctx, 'a>,
        Value<'ctx, 'a>,
        Option<Value<'ctx, 'a>>,
    ),
    ptr_ty: Type<'ctx>,
    z64: Value<'ctx, 'a>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'a>, Value<'ctx, 'a>) {
    let (view_ptr, base_len, one_based, req_len_opt) = slice_args;
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let one_64 = append_res0(
        block,
        arith::constant(raw, IntegerAttribute::new(i64_ty, 1).into(), loc),
        z64,
    );
    let raw_off = append_res0(block, arith::subi(one_based, one_64, loc), z64);
    let is_neg = append_res0(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, raw_off, z64, loc),
        z64,
    );
    let non_neg_off = append_res0(block, arith::select(is_neg, z64, raw_off, loc), z64);
    let over_base = append_res0(
        block,
        arith::cmpi(raw, CmpiPredicate::Sgt, non_neg_off, base_len, loc),
        z64,
    );
    let clamped_off = append_res0(
        block,
        arith::select(over_base, base_len, non_neg_off, loc),
        z64,
    );
    let gep = llvm::get_element_ptr_dynamic(raw, view_ptr, &[clamped_off], i8_ty, ptr_ty, loc);
    let sliced_ptr = append_res0(block, gep, view_ptr);

    let rem = append_res0(block, arith::subi(base_len, clamped_off, loc), z64);
    let rem_neg = append_res0(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, rem, z64, loc),
        z64,
    );
    let max_rem = append_res0(block, arith::select(rem_neg, z64, rem, loc), z64);
    let final_len = req_len_opt.map_or(max_rem, |req_len| {
        let len_neg = append_res0(
            block,
            arith::cmpi(raw, CmpiPredicate::Slt, req_len, z64, loc),
            z64,
        );
        let non_neg_len = append_res0(block, arith::select(len_neg, z64, req_len, loc), z64);
        let len_over = append_res0(
            block,
            arith::cmpi(raw, CmpiPredicate::Sgt, non_neg_len, max_rem, loc),
            z64,
        );
        append_res0(
            block,
            arith::select(len_over, max_rem, non_neg_len, loc),
            z64,
        )
    });
    (sliced_ptr, final_len)
}

/// Lowers `PIC U` (`UTF-8` character-indexed) reference modification to runtime C-ABI calls.
///
/// # Arguments
///
/// * `rw` - Module rewrite state.
/// * `block` - Target LLVM block.
/// * `slice_args` - `(view_ptr, base_len, one_based, opt_char_cnt)` operands.
/// * `ptr_ty` - Opaque `!llvm.ptr` type.
/// * `z64` - Fallback zero `i64` SSA value.
/// * `loc` - Source location.
fn lower_utf8_refmod_llvm<'ctx, 'a>(
    rw: &LlvmRewriteState<'ctx>,
    block: BlockRef<'ctx, 'a>,
    slice_args: (
        Value<'ctx, 'a>,
        Value<'ctx, 'a>,
        Value<'ctx, 'a>,
        Option<Value<'ctx, 'a>>,
    ),
    ptr_ty: Type<'ctx>,
    z64: Value<'ctx, 'a>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'a>, Value<'ctx, 'a>) {
    let raw = rw.ctx.raw();
    let (view_ptr, base_len, one_based, opt_char_cnt) = slice_args;
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let base_len_usize = rw.coerce_to_usize(base_len, block, z64, loc);
    let off_call = func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, "coblang_rt_utf8_refmod_off"),
        &[view_ptr, base_len_usize, one_based],
        &[i64_ty],
        loc,
    );
    let byte_off = append_res0(block, off_call, z64);
    let gep = llvm::get_element_ptr_dynamic(raw, view_ptr, &[byte_off], i8_ty, ptr_ty, loc);
    let sliced_ptr = append_res0(block, gep, view_ptr);
    let char_cnt = opt_char_cnt.unwrap_or_else(|| {
        append_res0(
            block,
            arith::constant(raw, IntegerAttribute::new(i64_ty, -1).into(), loc),
            z64,
        )
    });
    let len_call = func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, "coblang_rt_utf8_refmod_len"),
        &[view_ptr, base_len_usize, byte_off, char_cnt],
        &[i64_ty],
        loc,
    );
    let final_len = append_res0(block, len_call, z64);
    (sliced_ptr, final_len)
}

/// Lowers `cobol.rt_dispatch` directly to `func.call @<callee>(operands...)`, coercing `usize` scalar parameters and branching to `@exit(1)` / `@posix_exit(1)` on fatal bound traps.
///
/// # Arguments
///
/// * `op` - `cobol.rt_dispatch` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn lower_rt_dispatch_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let callee = read_str_attr(op, "callee");
    let usize_ty = rw.usize_ty();
    let sig_opt = rw.rt_fn_sigs.get(&callee);
    let mut mapped_ops = Vec::with_capacity(op.operand_count());
    for idx in 0..op.operand_count() {
        let mut val = op_in(op, idx, cursor, cursor.zero_i32);
        if sig_opt
            .and_then(|sig| sig.get(idx))
            .is_some_and(|&expected_ty| expected_ty == usize_ty && val.r#type() != usize_ty)
        {
            val = rw.coerce_to_usize(val, cursor.current_block, cursor.zero_i32, loc);
        }
        mapped_ops.push(val);
    }
    let res_tys: Vec<_> = (0..op.result_count())
        .filter_map(|r_idx| op.result(r_idx).ok().map(|r| r.r#type()))
        .collect();
    let call_op = func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, &callee),
        &mapped_ops,
        &res_tys,
        loc,
    );
    if res_tys.is_empty() {
        let _ignored = cursor.current_block.append_operation(call_op);
    } else {
        let rv = append_res0(cursor.current_block, call_op, cursor.zero_i32);
        record_ssa_results(op, &[rv], cursor);
        if matches!(
            callee.as_str(),
            "coblang_rt_check_odo"
                | "coblang_rt_check_sub"
                | "coblang_rt_check_refmod"
                | "coblang_rt_check_based"
        ) {
            let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
            let one_i32 = append_res0(
                cursor.current_block,
                arith::constant(raw, IntegerAttribute::new(i32_ty, 1).into(), loc),
                cursor.zero_i32,
            );
            let is_fatal_exit = append_res0(
                cursor.current_block,
                arith::cmpi(raw, CmpiPredicate::Eq, rv, one_i32, loc),
                cursor.zero_i32,
            );
            let abort_blk = cursor.region.append_block(Block::new(&[]));
            let cont_blk = cursor.region.append_block(Block::new(&[]));
            let _ignored = cursor.current_block.append_operation(cf::cond_br(
                raw,
                is_fatal_exit,
                &abort_blk,
                &cont_blk,
                &[],
                &[],
                loc,
            ));
            let _ignored = abort_blk.append_operation(func::call(
                raw,
                FlatSymbolRefAttribute::new(raw, rw.exit_fn_sym()),
                &[one_i32],
                &[],
                loc,
            ));
            let _ignored = abort_blk.append_operation(cf::br(&cursor.exit_block, &[], loc));
            cursor.current_block = cont_blk;
        }
    }
}

/// Lowers `cobol.goback` (`para_fallthrough` normal `0`, `goback` unconditional `-1`, and `exit_program` subprogram return).
///
/// # Arguments
///
/// * `op` - `cobol.goback` operation.
/// * `cursor` - Function cursor.
/// * `rw` - Module rewrite state.
/// * `loc` - Source location.
fn lower_goback_op<'a, 'ctx>(
    op: OperationRef<'ctx, 'a>,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let mode = read_str_attr(op, "mode");
    if mode == "para_fallthrough" {
        let _ignored = cursor
            .current_block
            .append_operation(cf::br(&cursor.exit_block, &[], loc));
        cursor.termination = BlockTermination::Terminated;
    } else if mode == "exit_program" {
        let is_sub_i32 = append_res0(
            cursor.current_block,
            func::call(
                raw,
                FlatSymbolRefAttribute::new(raw, "coblang_rt_is_subprogram"),
                &[],
                &[i32_ty],
                loc,
            ),
            cursor.zero_i32,
        );
        let is_sub_i1 = append_res0(
            cursor.current_block,
            arith::cmpi(raw, CmpiPredicate::Ne, is_sub_i32, cursor.zero_i32, loc),
            cursor.zero_i32,
        );
        let ret_sub_blk = cursor.region.append_block(Block::new(&[]));
        let cont_blk = cursor.region.append_block(Block::new(&[]));
        let _ignored = cursor.current_block.append_operation(cf::cond_br(
            raw,
            is_sub_i1,
            &ret_sub_blk,
            &cont_blk,
            &[],
            &[],
            loc,
        ));
        if let Some(slot) = cursor.para_goback_slot {
            let neg_one = append_res0(
                ret_sub_blk,
                arith::constant(
                    raw,
                    IntegerAttribute::new(i32_ty, i64::from(ACTION_GOBACK)).into(),
                    loc,
                ),
                cursor.zero_i32,
            );
            let _ignored = ret_sub_blk.append_operation(llvm::store(
                raw,
                neg_one,
                slot,
                loc,
                LoadStoreOptions::new(),
            ));
        }
        let _ignored = ret_sub_blk.append_operation(cf::br(&cursor.exit_block, &[], loc));
        cursor.current_block = cont_blk;
        cursor.termination = BlockTermination::Open;
    } else {
        if let Some(slot) = cursor.para_goback_slot {
            let neg_one = append_res0(
                cursor.current_block,
                arith::constant(
                    raw,
                    IntegerAttribute::new(i32_ty, i64::from(ACTION_GOBACK)).into(),
                    loc,
                ),
                cursor.zero_i32,
            );
            let _ignored = cursor.current_block.append_operation(llvm::store(
                raw,
                neg_one,
                slot,
                loc,
                LoadStoreOptions::new(),
            ));
        }
        let _ignored = cursor
            .current_block
            .append_operation(cf::br(&cursor.exit_block, &[], loc));
        cursor.termination = BlockTermination::Terminated;
    }
}

/// Emits C `@main(i32 %arg_count, !llvm.ptr %arg_values) -> i32` calling `@cob_init`, `@<primary_sym>`, and `@cob_tidy`.
///
/// # Arguments
///
/// * `rw` - Module rewrite state.
/// * `primary_sym` - Canonical mangled entrypoint of the first top-level COBOL program.
fn emit_main_wrapper(rw: &LlvmRewriteState<'_>, primary_sym: &str) {
    let raw = rw.ctx.raw();
    let loc = rw.ctx.unknown_location();
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let ptr_ty = llvm_ptr_type(rw.ctx);

    let main_ty = FunctionType::new(raw, &[i32_ty, ptr_ty], &[i32_ty]);
    let region = Region::new();
    let blk = region.append_block(Block::new(&[(i32_ty, loc), (ptr_ty, loc)]));

    let args_vec: Vec<Value<'_, '_>> = (0..blk.argument_count())
        .filter_map(|a_idx| blk.argument(a_idx).ok().map(Into::into))
        .collect();
    let _ignored = blk.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, "cob_init"),
        &args_vec,
        &[],
        loc,
    ));
    let call_prog = blk.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, primary_sym),
        &[],
        &[i32_ty],
        loc,
    ));
    let ret_vals: Vec<Value<'_, '_>> = (0..call_prog.result_count())
        .filter_map(|r_idx| call_prog.result(r_idx).ok().map(Into::into))
        .collect();
    let _ignored = blk.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, "cob_tidy"),
        &[],
        &[],
        loc,
    ));
    let _ignored = blk.append_operation(func::r#return(&ret_vals, loc));

    let main_fn = func::func(
        raw,
        StringAttribute::new(raw, "main"),
        TypeAttribute::new(main_ty.into()),
        region,
        &[],
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(main_fn);

    if rw.target_os == TargetOsFamily::Wasi {
        emit_wasi_main_argc_argv_wrapper(rw);
    }
}

/// Emits `@__main_argc_argv(i32 %argc, !llvm.ptr %argv) -> i32` forwarding to `@main` so
///
/// `wasi-libc`'s `crt1-command.o` (`_start -> __main_void -> __main_argc_argv`) invokes the
/// 2-argument COBOL `@main` entrypoint instead of trapping on `undefined_weak:main`.
///
/// # Arguments
///
/// * `rw` - Module rewrite state targeting `TargetOsFamily::Wasi`.
fn emit_wasi_main_argc_argv_wrapper(rw: &LlvmRewriteState<'_>) {
    let raw = rw.ctx.raw();
    let loc = rw.ctx.unknown_location();
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let fn_ty = FunctionType::new(raw, &[i32_ty, ptr_ty], &[i32_ty]);
    let region = Region::new();
    let blk = region.append_block(Block::new(&[(i32_ty, loc), (ptr_ty, loc)]));
    let args_vec: Vec<Value<'_, '_>> = (0..blk.argument_count())
        .filter_map(|a_idx| blk.argument(a_idx).ok().map(Into::into))
        .collect();
    let call_main = blk.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, "main"),
        &args_vec,
        &[i32_ty],
        loc,
    ));
    let zero_op = blk.append_operation(arith::constant(
        raw,
        IntegerAttribute::new(i32_ty, 0).into(),
        loc,
    ));
    for zero_i32 in (0..1).filter_map(|i| zero_op.result(i).ok().map(Into::into)) {
        let rc_val: Value<'_, '_> = call_main.result(0).map_or(zero_i32, Into::into);
        let is_nonzero = append_res0(
            blk,
            arith::cmpi(raw, CmpiPredicate::Ne, rc_val, zero_i32, loc),
            zero_i32,
        );
        let exit_blk = region.append_block(Block::new(&[]));
        let ret_blk = region.append_block(Block::new(&[]));
        let _ignored = blk.append_operation(cf::cond_br(
            raw,
            is_nonzero,
            &exit_blk,
            &ret_blk,
            &[],
            &[],
            loc,
        ));
        let _ignored = exit_blk.append_operation(func::call(
            raw,
            FlatSymbolRefAttribute::new(raw, rw.exit_fn_sym()),
            &[rc_val],
            &[],
            loc,
        ));
        let _ignored = exit_blk.append_operation(func::r#return(&[rc_val], loc));
        let _ignored = ret_blk.append_operation(func::r#return(&[rc_val], loc));
    }
    let wrapper_fn = func::func(
        raw,
        StringAttribute::new(raw, "__main_argc_argv"),
        TypeAttribute::new(fn_ty.into()),
        region,
        &[],
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(wrapper_fn);
}

/// Decodes an uppercase hex digit byte (`0-9` or `A-F`) into `0..=15`, returning `None` otherwise.
///
/// # Arguments
///
/// * `byte` - Candidate uppercase ASCII hex digit byte.
#[must_use]
pub const fn decode_upper_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decodes a canonical `__coblang_prog_<ENCODED>` suffix back into its logical COBOL `PROGRAM-ID` or `ENTRY` name.
///
/// Returns `None` for empty suffixes, malformed `_XX_` escapes, or disambiguated internal nested/duplicate
/// suffixes containing lowercase markers (`_u<id>`, `_e<id>_<pid>`).
///
/// # Arguments
///
/// * `encoded` - Mangled suffix following `"__coblang_prog_"`.
#[must_use]
pub fn decode_mangled_cobol_prog_suffix(encoded: &str) -> Option<String> {
    let bytes = encoded.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0_usize;
    while let Some(&b) = bytes.get(idx) {
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            out.push(b);
            idx += 1;
        } else if b == b'_' {
            let h1 = decode_upper_hex_nibble(*bytes.get(idx + 1)?)?;
            let h0 = decode_upper_hex_nibble(*bytes.get(idx + 2)?)?;
            if *bytes.get(idx + 3)? != b'_' {
                return None;
            }
            out.push((h1 << 4) | h0);
            idx += 4;
        } else {
            return None;
        }
    }
    String::from_utf8(out).ok()
}

/// Emits a `func.constant` + `builtin.unrealized_conversion_cast` taking `!llvm.ptr` of `@fn_sym`.
///
/// # Arguments
///
/// * `raw` - Raw `melior::Context` reference.
/// * `blk` - Target block.
/// * `fn_sym` - Referenced function symbol name.
/// * `fn_ty` - Exact MLIR [`FunctionType`] of `@fn_sym`.
/// * `ptr_ty` - Opaque `!llvm.ptr` type.
/// * `fallback` - Dominated fallback SSA value.
/// * `loc` - Source location.
fn emit_func_symbol_ptr<'ctx, 'a>(
    raw: &'ctx melior::Context,
    blk: BlockRef<'ctx, 'a>,
    fn_sym: &str,
    fn_ty: FunctionType<'ctx>,
    ptr_ty: Type<'ctx>,
    fallback: Value<'ctx, 'a>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'a> {
    let fn_val = append_res0(
        blk,
        func::constant(raw, FlatSymbolRefAttribute::new(raw, fn_sym), fn_ty, loc),
        fallback,
    );
    let cast_op = build_op(
        OperationBuilder::new("builtin.unrealized_conversion_cast", loc)
            .add_operands(&[fn_val])
            .add_results(&[ptr_ty]),
        loc,
    );
    append_res0(blk, cast_op, fallback)
}

/// Synthesizes `func.func private @__coblang_register_tu()` registering every externally callable
/// `PROGRAM-ID` and `ENTRY` in the translation unit via `@coblang_rt_register_static_entry`.
///
/// Returns `true` when `@__coblang_register_tu` was emitted (at least one entry decoded cleanly).
///
/// # Arguments
///
/// * `rw` - Module rewrite state.
fn emit_tu_registration_ctor_func(rw: &LlvmRewriteState<'_>) -> bool {
    let specs = collect_tu_registration_specs(rw);
    if specs.is_empty() {
        return false;
    }

    let raw = rw.ctx.raw();
    let loc = rw.ctx.unknown_location();
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let usize_ty = rw.usize_ty();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let entry_fn_ty = FunctionType::new(raw, &[], &[i32_ty]);
    let cancel_fn_ty = FunctionType::new(raw, &[], &[]);

    let region = Region::new();
    let blk = region.append_block(Block::new(&[]));
    let null_op = blk.append_operation(llvm::zero(ptr_ty, loc));
    for null_ptr in (0..1).filter_map(|i| null_op.result(i).ok().map(Into::into)) {
        for (idx, (wire_name, prog_sym, alias_opt, cancel_opt)) in specs.iter().enumerate() {
            let g_sym = format!("__coblang_tu_reg_name_{idx}");
            let name_bytes = wire_name.as_bytes();
            emit_raw_byte_global(
                rw,
                &g_sym,
                name_bytes,
                1,
                1,
                GlobalMutability::ReadOnly,
                loc,
            );
            let name_ptr = emit_addressof(rw.ctx, blk, &g_sym, null_ptr, loc);
            let name_len = append_res0(
                blk,
                arith::constant(
                    raw,
                    IntegerAttribute::new(usize_ty, i64::try_from(name_bytes.len()).unwrap_or(0))
                        .into(),
                    loc,
                ),
                null_ptr,
            );
            let entry_ptr =
                emit_func_symbol_ptr(raw, blk, prog_sym, entry_fn_ty, ptr_ty, null_ptr, loc);
            let alias_ptr = match alias_opt
                .as_deref()
                .and_then(|asym| rw.c_alias_fn_types.get(asym).copied().map(|ty| (asym, ty)))
            {
                Some((asym, alias_ty)) => {
                    emit_func_symbol_ptr(raw, blk, asym, alias_ty, ptr_ty, null_ptr, loc)
                }
                None => null_ptr,
            };
            let cancel_ptr = cancel_opt.as_ref().map_or(null_ptr, |csym| {
                emit_func_symbol_ptr(raw, blk, csym, cancel_fn_ty, ptr_ty, null_ptr, loc)
            });
            let _ignored = blk.append_operation(func::call(
                raw,
                FlatSymbolRefAttribute::new(raw, "coblang_rt_register_static_entry"),
                &[name_ptr, name_len, entry_ptr, alias_ptr, cancel_ptr],
                &[],
                loc,
            ));
        }
    }
    let _ignored = blk.append_operation(func::r#return(&[], loc));
    let priv_attr = [(
        Identifier::new(raw, "sym_visibility"),
        StringAttribute::new(raw, "private").into(),
    )];
    let ctor_fn = func::func(
        raw,
        StringAttribute::new(raw, "__coblang_register_tu"),
        TypeAttribute::new(FunctionType::new(raw, &[], &[]).into()),
        region,
        &priv_attr,
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(ctor_fn);
    true
}

/// Static TU registration tuple `(wire_name_with_flags, prog_sym, optional_c_alias_sym, optional_cancel_sym)`.
type TuRegistrationSpec = (String, String, Option<String>, Option<String>);

/// Collects `(wire_name_with_flags, prog_sym, optional_c_alias_sym, optional_cancel_sym)` tuples for `@__coblang_register_tu`.
///
/// # Arguments
///
/// * `rw` - Module rewrite state.
#[must_use]
fn collect_tu_registration_specs(rw: &LlvmRewriteState<'_>) -> Vec<TuRegistrationSpec> {
    let mut specs: Vec<TuRegistrationSpec> = Vec::new();
    for (prog_sym, raw_c_alias, has_cancel) in &rw.registered_tu_progs {
        let (encoded, is_alt_entry, cancel_suffix) = if let Some((prog_part, alt_enc)) = prog_sym
            .strip_prefix("__coblang_alt_")
            .and_then(|s| s.split_once("__"))
        {
            (alt_enc, true, format!("alt_{prog_part}__{alt_enc}"))
        } else {
            let enc = prog_sym.strip_prefix("__coblang_prog_").unwrap_or(prog_sym);
            (enc, false, String::from(enc))
        };
        let Some(logical_name) = decode_mangled_cobol_prog_suffix(encoded) else {
            continue;
        };
        if logical_name.starts_with("__OO_M_") || logical_name.starts_with("__UDF_") {
            continue;
        }
        let mut flags_bits = u8::from(rw.nonrec_init_syms.contains(prog_sym))
            | (u8::from(rw.chaining_syms.contains(prog_sym)) << 1);
        if is_alt_entry {
            flags_bits |= 8;
        }
        let alias_opt = (!raw_c_alias.is_empty() && rw.c_alias_fn_types.contains_key(raw_c_alias))
            .then(|| raw_c_alias.clone());
        if alias_opt.is_some() {
            flags_bits |= 16;
        }
        let cancel_opt = has_cancel.then(|| format!("__coblang_cancel_{cancel_suffix}"));
        specs.push((
            format!("{logical_name}\t{flags_bits}"),
            prog_sym.clone(),
            alias_opt.clone(),
            cancel_opt.clone(),
        ));
        if !raw_c_alias.is_empty() && !raw_c_alias.eq_ignore_ascii_case(&logical_name) {
            let alias_flags = flags_bits | 8;
            specs.push((
                format!("{raw_c_alias}\t{alias_flags}"),
                prog_sym.clone(),
                alias_opt,
                cancel_opt,
            ));
        }
    }
    specs
}

/// Emits `@"wizer.initialize"()` calling `@__wasm_call_ctors()` + `@coblang_rt_wasm_preinit()` on
///
/// WebAssembly targets so `-fwasm-preinit` (`--export=wizer.initialize`) snapshots pre-initialized
/// runtime tables while `wasm-ld --gc-sections` dead-strips it to `0` bytes when unexported.
///
/// # Arguments
///
/// * `rw` - Mutable module rewrite state.
fn emit_wizer_initialize_func(rw: &mut LlvmRewriteState<'_>) {
    emit_decl_list(rw, &[("__wasm_call_ctors", &[], &[])]);
    let raw = rw.ctx.raw();
    let loc = rw.ctx.unknown_location();
    let region = Region::new();
    let blk = region.append_block(Block::new(&[]));
    let _ignored = blk.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, "__wasm_call_ctors"),
        &[],
        &[],
        loc,
    ));
    let _ignored = blk.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, "coblang_rt_wasm_preinit"),
        &[],
        &[],
        loc,
    ));
    let _ignored = blk.append_operation(func::r#return(&[], loc));
    let wizer_fn = func::func(
        raw,
        StringAttribute::new(raw, "wizer.initialize"),
        TypeAttribute::new(FunctionType::new(raw, &[], &[]).into()),
        region,
        &[],
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(wizer_fn);
}

/// Builds the MLIR attribute list for `llvm.mlir.global_ctors` compatible with both MLIR 20 and MLIR 23.
///
/// # Arguments
///
/// * `raw` - Raw `melior::Context` reference.
/// * `ctor_sym` - Constructor function symbol name (e.g. `"__coblang_register_tu"`).
/// * `toolchain` - Target [`LlvmToolchainVersion`] (`V20` vs `V23`).
#[must_use]
pub fn build_global_ctors_attrs<'ctx>(
    raw: &'ctx melior::Context,
    ctor_sym: &str,
    toolchain: LlvmToolchainVersion,
) -> Vec<(Identifier<'ctx>, Attribute<'ctx>)> {
    let fb: Attribute<'ctx> = StringAttribute::new(raw, ctor_sym).into();
    let ctors_attr = Attribute::parse(raw, &format!("[@{ctor_sym}]")).unwrap_or(fb);
    let prio_attr = Attribute::parse(raw, "[65535 : i32]").unwrap_or(fb);
    let mut attrs = vec![
        (Identifier::new(raw, "ctors"), ctors_attr),
        (Identifier::new(raw, "priorities"), prio_attr),
    ];
    if toolchain == LlvmToolchainVersion::V23 {
        let data_attr = Attribute::parse(raw, "[#llvm.zero]").unwrap_or(fb);
        attrs.push((Identifier::new(raw, "data"), data_attr));
    }
    attrs
}

/// Appends an `llvm.mlir.global_ctors` operation invoking `@<ctor_sym>` at module initialization time.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `module` - Lowered `llvm`-dialect MLIR [`Module`].
/// * `ctor_sym` - Constructor function symbol name.
/// * `toolchain` - Active [`LlvmToolchainVersion`].
fn append_global_ctors_op<'ctx>(
    ctx: &'ctx CobolMlirContext,
    module: &Module<'ctx>,
    ctor_sym: &str,
    toolchain: LlvmToolchainVersion,
) {
    let loc = ctx.unknown_location();
    let attrs = build_global_ctors_attrs(ctx.raw(), ctor_sym, toolchain);
    let op = build_op(
        OperationBuilder::new("llvm.mlir.global_ctors", loc).add_attributes(&attrs),
        loc,
    );
    let _ignored = module.body().append_operation(op);
}
