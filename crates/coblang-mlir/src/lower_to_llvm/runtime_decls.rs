//! Cohesive `runtime_decls` submodule for `lower_to_llvm`.

use super::entry_and_globals::{
    emit_decl_list, emit_m10_runtime_declarations, emit_part5_runtime_declarations,
    lower_program_func, lower_storage_global, materialize_referenced_runtime_declarations,
};
use super::op_lowering::emit_main_wrapper;
use super::op_lowering_part2::{
    append_global_ctors_op, emit_tu_registration_ctor_func, emit_wizer_initialize_func,
};
use super::{
    FnCursor, HOST_TARGET_OS_FAMILY, LlvmRewriteState, LoweredLlvmMlirModule, MainEntryMode,
    ScannedModuleSymbols, append_res0, read_str_attr,
};
use crate::cfg_perform::{collect_program_perform_plans, emit_all_perform_dispatchers};
use crate::context::CobolMlirContext;
use crate::ops::{CobolOpKind, llvm_ptr_type};
use crate::verifier::VerifiedCobolMlirModule;
use coblang_common::{
    CoblangError, OptimizationLevel, PointerByteWidth, Result, TargetArch, TargetEndianness,
    TargetOsFamily,
};
use melior::dialect::arith;
use melior::ir::block::BlockLike;
use melior::ir::operation::{OperationBuilder, OperationLike};
use melior::ir::r#type::IntegerType;
use melior::ir::{BlockRef, Location, Module, Operation, OperationRef, Type, Value, ValueLike};
use melior::pass::{PassManager, conversion, transform};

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

/// Records remapped SSA results of `op` into `cursor.ssa_values`.
///
/// # Arguments
///
/// * `op` - Source operation.
/// * `new_vals` - Lowered SSA values corresponding to `op`'s results.
/// * `cursor` - Active function cursor.
pub(super) fn record_ssa_results<'ctx, 'a>(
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

/// Scans top-level `cobol.storage` and `cobol.program` operations in `module`.
///
/// # Arguments
///
/// * `module` - Verified `cobol`-dialect [`Module`] to scan.
pub(super) fn scan_cobol_module_symbols(module: &Module<'_>) -> ScannedModuleSymbols {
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
pub(super) fn maybe_optimize_cobol_module<'ctx>(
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
pub(super) fn build_op<'c>(builder: OperationBuilder<'c>, loc: Location<'c>) -> Operation<'c> {
    crate::ops::unwrap_built_op(builder.build(), loc)
}

/// Declares external runtime ABI and process-exit (`@exit` or `@posix_exit`) functions in `rw.out_module`.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state recording declared input parameter types in `rw.rt_fn_sigs`.
pub(super) fn emit_runtime_declarations<'c>(rw: &mut LlvmRewriteState<'c>) {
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
pub(super) fn emit_m18_m19_runtime_declarations<'c>(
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
pub(super) fn emit_m18_report_lifecycle_declarations<'c>(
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
pub(super) fn emit_m18_report_render_declarations<'c>(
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
pub(super) fn emit_m19_screen_runtime_declarations<'c>(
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
pub(super) fn emit_m12_m13_runtime_declarations<'c>(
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
pub(super) fn emit_cobol2014_runtime_declarations<'c>(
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
pub(super) fn emit_m20_runtime_declarations<'c>(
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
pub(super) fn emit_m14_m16_runtime_declarations<'c>(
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
pub(super) fn emit_m14_file_record_io_declarations<'c>(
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
pub(super) fn emit_m14_m16_file_aux_and_sort_declarations<'c>(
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
pub(super) fn emit_m11_runtime_declarations<'c>(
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
