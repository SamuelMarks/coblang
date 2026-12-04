//! Audited LLVM 20 & LLVM 23 `TargetMachine` artifact emission (`.ll`, `.s`, `.o`), `-g` DWARF debug info, and native executable/module linking.

/// Audited `LLVMDIBuilder` DWARF v4 debug info emitter (`DICompileUnit`, `DISubprogram`, `DILocalVariable`, `DIGlobalVariableExpression`).
pub mod debug_info;
/// Pure-safe system linker invocation builder for `-x` executables and `-m` shared modules.
pub mod linker;
/// Audited `coblang-mlir-ffi` MLIR 20/23 -> LLVM 20/23 translation and `TargetMachine` emission bridge.
pub mod llvm_bridge;

pub use coblang_mlir_ffi::active_llvm_toolchain_version;
pub use debug_info::{
    DwarfCompileUnitSpec, DwarfDataTypeKind, DwarfGlobalVarSpec, DwarfLocalVarSpec,
    DwarfSubprogramSpec, build_dwarf_compile_unit_spec, emit_dwarf_debug_info,
};
pub use linker::{
    LinkArtifactKind, LinkerInvocationSpec, invoke_system_linker, locate_runtime_lib_dir,
    resolve_output_path,
};
pub use llvm_bridge::{
    CompiledObjectArtifact, OwnedLlvmModule, emit_llvm_ir_text, emit_target_assembly,
    emit_target_object, host_default_target_triple, normalize_target_assembly_for_gnu_as,
    optimize_llvm_module, run_llvm_pass_pipeline, translate_to_llvm_module,
};
