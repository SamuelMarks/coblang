//! Audited `coblang-mlir-ffi` MLIR 20/23 -> LLVM 20/23 translation and `TargetMachine` artifact emission.

/// Submodule `module_and_target` of `llvm_bridge`.
mod module_and_target;
/// Submodule `pass_pipeline_and_emit` of `llvm_bridge`.
mod pass_pipeline_and_emit;

use coblang_common::{LtoMode, RuntimeLinkStrategy, SanitizerSet, TargetCpuSpec, WasmFeatureSet};
use coblang_mlir_ffi::llvm_c::LLVMDLLStorageClass;
use coblang_mlir_ffi::llvm_c::prelude::{LLVMContextRef, LLVMModuleRef};
use coblang_mlir_ffi::llvm_c::target_machine::LLVMTargetMachineRef;
use coblang_mlir_ffi::llvm_c::transforms::LLVMPassBuilderOptionsRef;

pub use self::module_and_target::{
    apply_coff_module_attributes, classify_coff_symbol_visibility,
    collect_llvm_module_wasm_exports, consume_llvm_error_message, emit_llvm_ir_text,
    emit_target_assembly, emit_target_object, ensure_llvm_targets_initialized,
    host_default_target_triple, is_auto_exportable_wasm_c_function,
    is_module_private_helper_symbol, is_runtime_abi_symbol, map_codegen_opt_level,
    maybe_internalize_value, normalize_target_assembly_for_gnu_as, strip_coff_feat00_directives,
    strip_wasm_custom_metadata_sections, translate_raw_mlir_op, translate_to_llvm_module,
};
pub use self::pass_pipeline_and_emit::{
    apply_sanitizer_passes_to_module, assemble_inline_asm_to_object, check_emit_buffer_result,
    consume_llvm_error_ref, emit_target_object_with_options, normalize_llvm_target_triple,
    optimize_llvm_module, resolve_target_cpu_and_features, resolve_target_cpu_and_features_for_opt,
    run_llvm_pass_pipeline, run_lto_pre_link_passes, select_baseline_cpu_for_triple,
    select_baseline_features_for_triple, select_lto_pre_link_pipeline,
    select_sanitizer_pass_pipeline,
};

/// Target CPU, runtime DLL linkage, LTO bitcode emission, sanitizer, and WebAssembly ISA feature options for `llvm_bridge`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodegenEmissionOptions {
    /// Target CPU selection policy (`BaselineForTriple`, `NativeHost`, or `ExplicitCpu`).
    pub cpu_spec: TargetCpuSpec,
    /// Runtime linkage strategy (`DynamicRuntime`, `StaticRuntime`, `CrossLangThinLto`).
    pub runtime_link: RuntimeLinkStrategy,
    /// LTO bitcode serialization mode (`Disabled`, `Thin`, `Fat`).
    pub lto_mode: LtoMode,
    /// Optional explicit WebAssembly ISA subtarget feature set (`None` selects the curated target/opt-level profile).
    pub wasm_features: Option<WasmFeatureSet>,
    /// Active LLVM middle-end sanitizer instrumentation set (`-fsanitize=address,undefined`).
    pub sanitizers: SanitizerSet,
}

/// Resolved PE/COFF DLL storage class and `dso_local` placement for a global or function symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoffSymbolBinding {
    /// PE/COFF storage class (`Default`, `DLLImport`, or `DLLExport`).
    pub storage_class: LLVMDLLStorageClass,
    /// Whether the symbol resides in the local PE image (`dso_local`).
    pub dso_local: bool,
}

/// Typestate-verified native relocatable object file artifact emitted by LLVM 20 or LLVM 23.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledObjectArtifact {
    /// Raw ELF / Mach-O / COFF `.o` bytes.
    bytes: Vec<u8>,
    /// Target triple used to generate `bytes`.
    target_triple: String,
}

/// RAII owner of a per-invocation `LLVMContextRef` and translated `LLVMModuleRef`.
#[derive(Debug)]
pub struct OwnedLlvmModule {
    /// Dedicated thread-isolated LLVM context.
    llvm_ctx: LLVMContextRef,
    /// Translated LLVM IR module owned by `llvm_ctx`.
    llvm_mod: LLVMModuleRef,
}

/// RAII owner of an `LLVMTargetMachineRef`.
struct OwnedTargetMachine {
    /// Non-null target machine pointer.
    raw: LLVMTargetMachineRef,
}

/// RAII owner of an `LLVMPassBuilderOptionsRef`.
struct OwnedPassBuilderOptions {
    /// Non-null `PassBuilder` options pointer.
    raw: LLVMPassBuilderOptionsRef,
}
