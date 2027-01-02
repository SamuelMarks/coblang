//! Audited LLVM 20 & LLVM 23 `TargetMachine` artifact emission (`.ll`, `.s`, `.o`), `-g` DWARF debug info, and native executable/module linking.

/// Pure-safe native library search-path directive planner for `coblang-codegen/build.rs`.
pub mod build_directives;
/// Audited `LLVMDIBuilder` DWARF v4 debug info emitter (`DICompileUnit`, `DISubprogram`, `DILocalVariable`,
///
/// `DIGlobalVariableExpression`).
pub mod debug_info;
/// Pure-safe system linker invocation builder for `-x` executables and `-m` shared modules.
pub mod linker;
/// Audited `coblang-mlir-ffi` MLIR 20/23 -> LLVM 20/23 translation and `TargetMachine` emission bridge.
pub mod llvm_bridge;
/// Pure-safe Visual Studio Build Tools and Windows 10/11 SDK discovery (`cl.exe`, `link.exe`, `lld-link.exe`, `ucrt`,
///
/// `um`).
pub mod msvc_sdk;
/// Pure-safe WebAssembly (`wasm-ld` / `rust-lld -flavor wasm`) linker and sysroot discovery & invocation
///
/// builder.
pub mod wasm_linker;
/// Pure-safe Binaryen `wasm-opt` post-link WebAssembly binary optimizer discovery and invocation
///
/// builder.
pub mod wasm_opt;

pub use coblang_mlir_ffi::active_llvm_toolchain_version;
pub use debug_info::{
    DebugInfoEmissionConfig, DebugLevel88Spec, DebugMemberSpec, DebugTypeTree,
    DwarfCompileUnitSpec, DwarfDataTypeKind, DwarfDecimalEncoding, DwarfGlobalVarSpec,
    DwarfLocalVarSpec, DwarfSubprogramSpec, build_dwarf_compile_unit_spec,
    emit_debug_info_for_format, emit_dwarf_debug_info, normalize_debug_path_for_format,
};
pub use linker::{
    LinkArtifactKind, LinkerInvocationSpec, MsvcLinkerSpec, UnixLinkerSpec,
    collect_coff_object_c_exports, ensure_valid_child_temp_env, ensure_valid_child_temp_env_with,
    extract_coff_defined_c_exports, format_combined_command_error, has_runtime_dso,
    has_runtime_lib, invoke_msvc_linker, invoke_system_linker, invoke_unix_linker,
    locate_runtime_dso_dir, locate_runtime_lib_dir, resolve_output_path,
};
pub use llvm_bridge::{
    CodegenEmissionOptions, CoffSymbolBinding, CompiledObjectArtifact, OwnedLlvmModule,
    apply_coff_module_attributes, apply_sanitizer_passes_to_module, assemble_inline_asm_to_object,
    classify_coff_symbol_visibility, collect_llvm_module_wasm_exports, emit_llvm_ir_text,
    emit_target_assembly, emit_target_object, emit_target_object_with_options,
    host_default_target_triple, is_auto_exportable_wasm_c_function, is_runtime_abi_symbol,
    normalize_llvm_target_triple, normalize_target_assembly_for_gnu_as, optimize_llvm_module,
    resolve_target_cpu_and_features, resolve_target_cpu_and_features_for_opt,
    run_llvm_pass_pipeline, run_lto_pre_link_passes, select_baseline_cpu_for_triple,
    select_baseline_features_for_triple, select_lto_pre_link_pipeline,
    select_sanitizer_pass_pipeline, strip_coff_feat00_directives, translate_to_llvm_module,
};
pub use msvc_sdk::{
    HostMsvcFsProbe, MsvcEnvironmentSpec, MsvcFsProbe, discover_msvc_environment,
    is_posix_coreutils_usr_bin, run_vswhere_install_query, split_semicolon_paths,
};
pub use wasm_linker::{
    DiscoveredWasmLd, DiscoveredWasmSysroot, HostWasmFsProbe, WasmFsProbe, WasmLdDriverKind,
    WasmLinkerSpec, classify_wasm_ld_driver_kind, discover_wasm_ld, discover_wasm_sysroot,
    invoke_wasm_linker, query_rustc_sysroot_from_bin, split_host_path_list,
};
pub use wasm_opt::{
    WasmOptRunRequest, WasmOptSpec, discover_wasm_opt, invoke_wasm_opt, maybe_run_wasm_opt,
};
