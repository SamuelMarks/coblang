//! Audited `coblang-mlir-ffi` MLIR 20/23 -> LLVM 20/23 translation and `TargetMachine` artifact emission.

use std::borrow::Cow;
use std::ffi::{CStr, CString, c_char};
use std::sync::Once;
use std::{ptr, slice};

use coblang_common::{
    CoblangError, LlvmPassPipelinePreset, LtoMode, OptimizationLevel, Result, RuntimeLinkStrategy,
    SanitizerKind, SanitizerSet, TargetCpuSpec, TargetObjectFormat, WasmFeatureProfile,
    WasmFeatureSet, WasmTargetTripleKind,
};
use coblang_mlir::LoweredLlvmMlirModule;
use coblang_mlir_ffi::llvm_c::bit_writer::LLVMWriteBitcodeToMemoryBuffer;
use coblang_mlir_ffi::llvm_c::comdat::{
    LLVMComdatSelectionKind, LLVMGetOrInsertComdat, LLVMSetComdat, LLVMSetComdatSelectionKind,
};
use coblang_mlir_ffi::llvm_c::core::{
    LLVMAddAttributeAtIndex, LLVMAttributeFunctionIndex, LLVMContextCreate, LLVMContextDispose,
    LLVMContextSetDiagnosticHandler, LLVMCreateEnumAttribute, LLVMDisposeMemoryBuffer,
    LLVMDisposeMessage, LLVMDisposeModule, LLVMGetBufferSize, LLVMGetBufferStart,
    LLVMGetDiagInfoDescription, LLVMGetEnumAttributeKindForName, LLVMGetFirstFunction,
    LLVMGetFirstGlobal, LLVMGetModuleContext, LLVMGetNextFunction, LLVMGetNextGlobal,
    LLVMGetValueName2, LLVMIsDeclaration, LLVMIsGlobalConstant, LLVMModuleCreateWithNameInContext,
    LLVMPrintModuleToString, LLVMSetDLLStorageClass, LLVMSetDataLayout, LLVMSetLinkage,
    LLVMSetModuleInlineAsm2, LLVMSetTarget, LLVMSetUnnamedAddress, coblang_llvm_set_dso_local,
};
use coblang_mlir_ffi::llvm_c::error_handling::{
    LLVMDisposeErrorMessage, LLVMErrorRef, LLVMGetErrorMessage,
};
use coblang_mlir_ffi::llvm_c::prelude::{
    LLVMContextRef, LLVMDiagnosticInfoRef, LLVMMemoryBufferRef, LLVMModuleRef, LLVMValueRef,
};
use coblang_mlir_ffi::llvm_c::target::{
    LLVMCopyStringRepOfTargetData, LLVMDisposeTargetData, coblang_llvm_initialize_all_targets,
};
use coblang_mlir_ffi::llvm_c::target_machine::{
    LLVMCodeGenFileType, LLVMCodeGenOptLevel, LLVMCodeModel, LLVMCreateTargetDataLayout,
    LLVMCreateTargetMachine, LLVMDisposeTargetMachine, LLVMGetDefaultTargetTriple,
    LLVMGetHostCPUFeatures, LLVMGetHostCPUName, LLVMGetTargetFromTriple, LLVMRelocMode,
    LLVMTargetMachineEmitToMemoryBuffer, LLVMTargetMachineRef, LLVMTargetRef,
};
use coblang_mlir_ffi::llvm_c::transforms::{
    LLVMCreatePassBuilderOptions, LLVMDisposePassBuilderOptions, LLVMPassBuilderOptionsRef,
    LLVMPassBuilderOptionsSetLoopUnrolling, LLVMPassBuilderOptionsSetLoopVectorization,
    LLVMPassBuilderOptionsSetSLPVectorization, LLVMRunPasses,
};
use coblang_mlir_ffi::llvm_c::{self, LLVMDLLStorageClass, LLVMLinkage, LLVMUnnamedAddr};
use coblang_mlir_ffi::mlir_c::{self, mlirTranslateModuleToLLVMIR};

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

impl Default for CodegenEmissionOptions {
    /// Returns baseline CPU, dynamic runtime linkage, native non-LTO object emission, auto WebAssembly features, and no sanitizers.
    fn default() -> Self {
        Self {
            cpu_spec: TargetCpuSpec::BaselineForTriple,
            runtime_link: RuntimeLinkStrategy::DynamicRuntime,
            lto_mode: LtoMode::Disabled,
            wasm_features: None,
            sanitizers: SanitizerSet::NONE,
        }
    }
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

impl CompiledObjectArtifact {
    /// Returns the raw `.o` object file bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Consumes the artifact and returns the owned `.o` byte vector.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// Returns the target triple string.
    #[must_use]
    pub fn target_triple(&self) -> &str {
        &self.target_triple
    }
}

/// RAII owner of a per-invocation `LLVMContextRef` and translated `LLVMModuleRef`.
#[derive(Debug)]
pub struct OwnedLlvmModule {
    /// Dedicated thread-isolated LLVM context.
    llvm_ctx: LLVMContextRef,
    /// Translated LLVM IR module owned by `llvm_ctx`.
    llvm_mod: LLVMModuleRef,
}

impl OwnedLlvmModule {
    /// Constructs an [`OwnedLlvmModule`] from dedicated context and module handles.
    ///
    /// # Arguments
    ///
    /// * `llvm_ctx` - Owning `LLVMContextRef`.
    /// * `llvm_mod` - Module allocated inside `llvm_ctx`.
    ///
    /// # Safety
    ///
    /// `llvm_ctx` and `llvm_mod` must be valid, uniquely owned handles created together so `Drop` can dispose both.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Audited transfer of raw `LLVMContextRef` + `LLVMModuleRef` ownership into RAII `OwnedLlvmModule`."
    )]
    pub const unsafe fn from_raw_parts(llvm_ctx: LLVMContextRef, llvm_mod: LLVMModuleRef) -> Self {
        Self { llvm_ctx, llvm_mod }
    }

    /// Returns the crate-internal `(LLVMContextRef, LLVMModuleRef)` handles for DWARF debug emission.
    #[must_use]
    pub(crate) const fn raw_parts(&self) -> (LLVMContextRef, LLVMModuleRef) {
        (self.llvm_ctx, self.llvm_mod)
    }
}

impl Drop for OwnedLlvmModule {
    /// Disposes `llvm_mod` followed by `llvm_ctx`.
    fn drop(&mut self) {
        #[expect(
            unsafe_code,
            reason = "Audited RAII disposal of `LLVMModuleRef` before its owning `LLVMContextRef`."
        )]
        // SAFETY: `self.llvm_mod` and `self.llvm_ctx` were created together in `translate_to_llvm_module` and are disposed once here in reverse order.
        unsafe {
            LLVMDisposeModule(self.llvm_mod);
            LLVMContextDispose(self.llvm_ctx);
        }
    }
}

/// RAII owner of an `LLVMTargetMachineRef`.
struct OwnedTargetMachine {
    /// Non-null target machine pointer.
    raw: LLVMTargetMachineRef,
}

impl Drop for OwnedTargetMachine {
    /// Disposes the underlying `LLVMTargetMachineRef`.
    fn drop(&mut self) {
        #[expect(
            unsafe_code,
            reason = "Audited RAII disposal of `LLVMTargetMachineRef`."
        )]
        // SAFETY: `self.raw` is a valid non-null `LLVMTargetMachineRef` created by `LLVMCreateTargetMachine`.
        unsafe {
            LLVMDisposeTargetMachine(self.raw);
        }
    }
}

/// RAII owner of an `LLVMPassBuilderOptionsRef`.
struct OwnedPassBuilderOptions {
    /// Non-null `PassBuilder` options pointer.
    raw: LLVMPassBuilderOptionsRef,
}

impl Drop for OwnedPassBuilderOptions {
    /// Disposes the underlying `LLVMPassBuilderOptionsRef`.
    fn drop(&mut self) {
        #[expect(
            unsafe_code,
            reason = "Audited RAII disposal of `LLVMPassBuilderOptionsRef`."
        )]
        // SAFETY: `self.raw` is a valid non-null `LLVMPassBuilderOptionsRef` created by `LLVMCreatePassBuilderOptions`.
        unsafe {
            LLVMDisposePassBuilderOptions(self.raw);
        }
    }
}

/// Initializes all compiled-in LLVM 20/23 target infos, MC layers, asm parsers, and asm printers once per process.
pub fn ensure_llvm_targets_initialized() {
    /// Process-wide one-time guard preventing concurrent target-registry initialization races.
    static INIT_TARGETS: Once = Once::new();
    INIT_TARGETS.call_once(|| {
        #[expect(
            unsafe_code,
            reason = "Audited one-time LLVM 20/23 global target registry initialization."
        )]
        // SAFETY: Protected by `Once`, so global LLVM target registries are initialized at most once across all threads.
        unsafe {
            coblang_llvm_initialize_all_targets();
        }
    });
}

/// Queries LLVM 20/23's default host target triple (e.g. `arm64-apple-darwin...` or `x86_64-unknown-linux-gnu`).
#[must_use]
pub fn host_default_target_triple() -> String {
    ensure_llvm_targets_initialized();
    #[expect(
        unsafe_code,
        reason = "Audited `LLVMGetDefaultTargetTriple` + `LLVMDisposeMessage` FFI call."
    )]
    // SAFETY: `LLVMGetDefaultTargetTriple` allocates a NUL-terminated C string owned by caller until `LLVMDisposeMessage`.
    unsafe {
        let raw_ptr = LLVMGetDefaultTargetTriple();
        let triple = CStr::from_ptr(raw_ptr).to_string_lossy().into_owned();
        LLVMDisposeMessage(raw_ptr);
        triple
    }
}

/// Converts an owned LLVM diagnostic `*mut c_char` message into a Rust `String` and disposes it.
///
/// # Arguments
///
/// * `err_ptr` - Nullable LLVM message pointer allocated via `LLVMCreateMessage`.
///
/// # Safety
///
/// When non-null, `err_ptr` must have been allocated by LLVM message APIs so `LLVMDisposeMessage` is valid.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Audited conversion and `LLVMDisposeMessage` cleanup of LLVM diagnostic string."
)]
pub unsafe fn consume_llvm_error_message(err_ptr: *mut c_char) -> String {
    if err_ptr.is_null() {
        String::from("unknown LLVM target error")
    } else {
        // SAFETY: Caller guarantees non-null `err_ptr` is a valid LLVM-allocated NUL-terminated string.
        unsafe {
            let msg = CStr::from_ptr(err_ptr).to_string_lossy().into_owned();
            LLVMDisposeMessage(err_ptr);
            msg
        }
    }
}

/// Translates a [`LoweredLlvmMlirModule`] into an [`OwnedLlvmModule`] via `mlirTranslateModuleToLLVMIR`.
///
/// # Arguments
///
/// * `lowered` - Verified `llvm`-dialect MLIR module.
///
/// # Errors
///
/// Returns [`CoblangError::CodegenTarget`] if `mlirTranslateModuleToLLVMIR` returns a null module.
pub fn translate_to_llvm_module(lowered: &LoweredLlvmMlirModule<'_>) -> Result<OwnedLlvmModule> {
    let raw_op = lowered.as_module().as_operation().to_raw();
    translate_raw_mlir_op(raw_op)
}

/// Translates a raw `MlirOperation` into an [`OwnedLlvmModule`], exposed in-crate for negative error-path testing.
///
/// # Arguments
///
/// * `raw_op` - Raw `MlirOperation` handle of a module operation.
///
/// # Errors
///
/// Returns [`CoblangError::CodegenTarget`] if MLIR-to-LLVM-IR translation fails.
pub fn translate_raw_mlir_op(raw_op: mlir_c::MlirOperation) -> Result<OwnedLlvmModule> {
    ensure_llvm_targets_initialized();
    #[expect(
        unsafe_code,
        reason = "Audited `LLVMContextCreate` + `mlirTranslateModuleToLLVMIR` FFI translation."
    )]
    // SAFETY: `LLVMContextCreate` creates a dedicated context; `raw_op` is a live `MlirOperation`. On failure `llvm_ctx` is disposed immediately.
    unsafe {
        let llvm_ctx = LLVMContextCreate();
        let mlir_llvm_ctx = llvm_ctx.cast::<mlir_c::LLVMOpaqueContext>();
        let raw_mod = mlirTranslateModuleToLLVMIR(raw_op, mlir_llvm_ctx);
        let llvm_mod = raw_mod.cast::<llvm_c::LLVMModule>();
        if llvm_mod.is_null() {
            LLVMContextDispose(llvm_ctx);
            return Err(CoblangError::CodegenTarget {
                triple: String::from("<mlir-translate>"),
                message: String::from("`mlirTranslateModuleToLLVMIR` rejected module"),
            });
        }
        internalize_module_private_symbols(llvm_ctx, llvm_mod);
        Ok(OwnedLlvmModule { llvm_ctx, llvm_mod })
    }
}

/// Returns `true` when `sym_bytes` names an external `coblang_rt` / `libcob` / `gcobol` runtime symbol.
///
/// # Arguments
///
/// * `sym_bytes` - Raw ASCII/UTF-8 LLVM IR symbol name bytes.
#[must_use]
pub fn is_runtime_abi_symbol(sym_bytes: &[u8]) -> bool {
    sym_bytes.starts_with(b"coblang_rt_")
        || sym_bytes.starts_with(b"cob_")
        || sym_bytes.starts_with(b"CBL_")
        || sym_bytes.starts_with(b"C$")
        || sym_bytes.starts_with(b"__gg__")
        || sym_bytes == b"EXTFH"
}

/// Classifies the PE/COFF `LLVMDLLStorageClass` and `dso_local` flag for a symbol in a COFF module.
///
/// Returns `None` for anonymous globals (`""`) and LLVM intrinsics (`"llvm.*"`).
///
/// # Arguments
///
/// * `sym_bytes` - Raw LLVM IR symbol name bytes.
/// * `is_declaration` - `true` if the symbol is an undefined external declaration.
/// * `rt_strategy` - Active [`RuntimeLinkStrategy`] (`DynamicRuntime` uses `dllimport` for `coblang_rt`).
#[must_use]
pub fn classify_coff_symbol_visibility(
    sym_bytes: &[u8],
    is_declaration: bool,
    rt_strategy: RuntimeLinkStrategy,
) -> Option<CoffSymbolBinding> {
    if sym_bytes.is_empty() || sym_bytes.starts_with(b"llvm.") {
        return None;
    }
    if is_declaration {
        if is_runtime_abi_symbol(sym_bytes) {
            return match rt_strategy {
                RuntimeLinkStrategy::DynamicRuntime => Some(CoffSymbolBinding {
                    storage_class: LLVMDLLStorageClass::LLVMDLLImportStorageClass,
                    dso_local: false,
                }),
                RuntimeLinkStrategy::StaticRuntime | RuntimeLinkStrategy::CrossLangThinLto => {
                    Some(CoffSymbolBinding {
                        storage_class: LLVMDLLStorageClass::LLVMDefaultStorageClass,
                        dso_local: true,
                    })
                }
            };
        }
        return Some(CoffSymbolBinding {
            storage_class: LLVMDLLStorageClass::LLVMDefaultStorageClass,
            dso_local: false,
        });
    }
    if is_module_private_helper_symbol(sym_bytes) || sym_bytes == b"main" {
        Some(CoffSymbolBinding {
            storage_class: LLVMDLLStorageClass::LLVMDefaultStorageClass,
            dso_local: true,
        })
    } else {
        Some(CoffSymbolBinding {
            storage_class: LLVMDLLStorageClass::LLVMDLLExportStorageClass,
            dso_local: true,
        })
    }
}

/// Applies PE/COFF `dllexport`/`dllimport`, `dso_local`, constant `unnamed_addr`/COMDATs, and Win64/ARM64 `uwtable`
/// attributes across all globals and functions in `module`.
///
/// # Arguments
///
/// * `module` - Target [`OwnedLlvmModule`] mutated in place.
/// * `rt_strategy` - Active [`RuntimeLinkStrategy`].
pub fn apply_coff_module_attributes(module: &OwnedLlvmModule, rt_strategy: RuntimeLinkStrategy) {
    #[expect(
        unsafe_code,
        reason = "Audited COFF `DLLStorageClass`, `dso_local`, `unnamed_addr`, `Comdat`, and `uwtable` annotation."
    )]
    // SAFETY: `module.llvm_ctx` and `module.llvm_mod` are live handles owned exclusively by `module`.
    unsafe {
        let mut g = LLVMGetFirstGlobal(module.llvm_mod);
        while !g.is_null() {
            apply_coff_global_attrs(module.llvm_mod, g, rt_strategy);
            g = LLVMGetNextGlobal(g);
        }

        let uwtable_id = LLVMGetEnumAttributeKindForName(c"uwtable".as_ptr(), 7);
        let uwtable_attr = LLVMCreateEnumAttribute(module.llvm_ctx, uwtable_id, 2);
        let mut f = LLVMGetFirstFunction(module.llvm_mod);
        while !f.is_null() {
            let is_decl = LLVMIsDeclaration(f) != 0;
            let (_name_ptr, sym_bytes) = borrow_llvm_value_name(f);
            if let Some(binding) = classify_coff_symbol_visibility(sym_bytes, is_decl, rt_strategy)
            {
                LLVMSetDLLStorageClass(f, binding.storage_class);
                coblang_llvm_set_dso_local(f, i32::from(binding.dso_local));
            }
            if !is_decl {
                if sym_bytes != b"wizer.initialize" && !is_module_private_helper_symbol(sym_bytes) {
                    LLVMSetLinkage(f, LLVMLinkage::LLVMExternalLinkage);
                }
                LLVMAddAttributeAtIndex(f, LLVMAttributeFunctionIndex, uwtable_attr);
            }
            f = LLVMGetNextFunction(f);
        }
    }
}

/// Borrows `(c_ptr, bytes)` for an LLVM `Value` name via `LLVMGetValueName2`.
///
/// # Arguments
///
/// * `val` - Valid global or function `LLVMValueRef`.
///
/// # Safety
///
/// `val` must be a valid, non-null `LLVMValueRef` that outlives `'a`.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMGetValueName2` borrow for global/function symbol names."
)]
unsafe fn borrow_llvm_value_name<'a>(val: LLVMValueRef) -> (*const c_char, &'a [u8]) {
    // SAFETY: `LLVMGetValueName2` returns a NUL-terminated `StringMapEntry` buffer of `name_len` bytes.
    unsafe {
        let mut name_len: usize = 0;
        let name_ptr = LLVMGetValueName2(val, &raw mut name_len);
        let bytes = if name_len == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(name_ptr.cast::<u8>(), name_len)
        };
        (name_ptr, bytes)
    }
}

/// Applies PE/COFF storage class, `dso_local`, `unnamed_addr`, and `COMDAT` attributes to one global variable.
///
/// # Arguments
///
/// * `llvm_mod` - Parent `LLVMModuleRef`.
/// * `global_val` - Target global variable `LLVMValueRef`.
/// * `rt_strategy` - Active [`RuntimeLinkStrategy`].
///
/// # Safety
///
/// `llvm_mod` and `global_val` must be valid, non-null handles belonging to the same module.
#[expect(
    unsafe_code,
    reason = "Audited per-global COFF storage class, `unnamed_addr`, and `Comdat` annotation."
)]
unsafe fn apply_coff_global_attrs(
    llvm_mod: LLVMModuleRef,
    global_val: LLVMValueRef,
    rt_strategy: RuntimeLinkStrategy,
) {
    // SAFETY: Caller guarantees `llvm_mod` and `global_val` are valid handles in the same module.
    unsafe {
        let is_decl = LLVMIsDeclaration(global_val) != 0;
        let (name_ptr, sym_bytes) = borrow_llvm_value_name(global_val);
        if let Some(binding) = classify_coff_symbol_visibility(sym_bytes, is_decl, rt_strategy) {
            LLVMSetDLLStorageClass(global_val, binding.storage_class);
            coblang_llvm_set_dso_local(global_val, i32::from(binding.dso_local));
        }
        if !is_decl && LLVMIsGlobalConstant(global_val) != 0 {
            LLVMSetUnnamedAddress(global_val, LLVMUnnamedAddr::LLVMGlobalUnnamedAddr);
            if !sym_bytes.is_empty() && !is_module_private_helper_symbol(sym_bytes) {
                let comdat = LLVMGetOrInsertComdat(llvm_mod, name_ptr);
                LLVMSetComdatSelectionKind(
                    comdat,
                    LLVMComdatSelectionKind::LLVMComdatSelectionKindAny,
                );
                LLVMSetComdat(global_val, comdat);
                LLVMSetDLLStorageClass(global_val, LLVMDLLStorageClass::LLVMDefaultStorageClass);
            }
        }
    }
}

/// Returns `true` when `sym_bytes` names a translation-unit-private helper function or scratch global
/// that must receive `LLVMInternalLinkage` so multi-object links never collide.
///
/// # Arguments
///
/// * `sym_bytes` - Raw ASCII/UTF-8 LLVM IR symbol name bytes.
#[must_use]
pub fn is_module_private_helper_symbol(sym_bytes: &[u8]) -> bool {
    sym_bytes.starts_with(b"__cobol_")
        || sym_bytes == b"__coblang_register_tu"
        || sym_bytes == b"__coblang_idx_scratch"
        || sym_bytes == b"__coblang_m20_oo_guard"
        || sym_bytes.starts_with(b"__coblang_rc_")
        || sym_bytes.starts_with(b"__coblang_const_")
        || sym_bytes.starts_with(b"__coblang_call_name_")
        || sym_bytes.starts_with(b"__coblang_m20_scratch_")
}

/// Returns `true` when `sym_bytes` names a user-facing C-ABI function eligible for WebAssembly reactor `--export`.
///
/// # Arguments
///
/// * `sym_bytes` - Raw ASCII/UTF-8 LLVM IR symbol name bytes.
#[must_use]
pub fn is_auto_exportable_wasm_c_function(sym_bytes: &[u8]) -> bool {
    !sym_bytes.is_empty()
        && !sym_bytes.starts_with(b"llvm.")
        && !sym_bytes.starts_with(b"__")
        && !is_runtime_abi_symbol(sym_bytes)
        && !matches!(
            sym_bytes,
            b"main" | b"_start" | b"_initialize" | b"wizer.initialize"
        )
}

/// Collects sorted, deduplicated user-facing C-ABI function names defined in `module` for WebAssembly reactor `--export`.
///
/// # Arguments
///
/// * `module` - Translated [`OwnedLlvmModule`] to inspect.
#[must_use]
pub fn collect_llvm_module_wasm_exports(module: &OwnedLlvmModule) -> Vec<String> {
    let mut exports = std::collections::BTreeSet::new();
    #[expect(
        unsafe_code,
        reason = "Audited read-only walk over `LLVMGetFirstFunction`/`LLVMGetNextFunction`."
    )]
    // SAFETY: `module.llvm_mod` is a live handle owned exclusively by `module`.
    unsafe {
        let mut f = LLVMGetFirstFunction(module.llvm_mod);
        while !f.is_null() {
            if LLVMIsDeclaration(f) == 0 {
                let (_name_ptr, sym_bytes) = borrow_llvm_value_name(f);
                if is_auto_exportable_wasm_c_function(sym_bytes) {
                    let _ignored = exports.insert(String::from_utf8_lossy(sym_bytes).into_owned());
                }
            }
            f = LLVMGetNextFunction(f);
        }
    }
    exports.into_iter().collect()
}

/// Marks defined module-private helper functions and globals in `llvm_mod` with `LLVMInternalLinkage`,
/// and attaches `nounwind` to promoted `__cobol_proc_*` paragraph helpers and `extern "C"` runtime declarations.
///
/// # Arguments
///
/// * `llvm_ctx` - Owning `LLVMContextRef` used to construct enum attributes.
/// * `llvm_mod` - Live `LLVMModuleRef` produced by MLIR translation.
///
/// # Safety
///
/// `llvm_ctx` and `llvm_mod` must be valid, non-null handles owned by the caller.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMGetFirstGlobal`/`LLVMGetFirstFunction` + `LLVMSetLinkage` + `nounwind` walk."
)]
unsafe fn internalize_module_private_symbols(llvm_ctx: LLVMContextRef, llvm_mod: LLVMModuleRef) {
    // SAFETY: `llvm_ctx` and `llvm_mod` are valid; iterators advance until null.
    unsafe {
        let mut g = LLVMGetFirstGlobal(llvm_mod);
        while !g.is_null() {
            maybe_internalize_value(g);
            g = LLVMGetNextGlobal(g);
        }
        let nounwind_id = LLVMGetEnumAttributeKindForName(c"nounwind".as_ptr(), 8);
        let nounwind_attr = LLVMCreateEnumAttribute(llvm_ctx, nounwind_id, 0);
        let mut alt_entry_suffixes: std::collections::BTreeSet<Vec<u8>> =
            std::collections::BTreeSet::new();
        let mut scan_f = LLVMGetFirstFunction(llvm_mod);
        while !scan_f.is_null() {
            if LLVMIsDeclaration(scan_f) == 0 {
                let (_np, sb) = borrow_llvm_value_name(scan_f);
                if let Some(rest) = sb.strip_prefix(b"__coblang_alt_")
                    && let Some(pos) = rest.windows(2).position(|w| w == b"__")
                {
                    let alt_enc: Vec<u8> = rest.iter().copied().skip(pos + 2).collect();
                    let _ignored = alt_entry_suffixes.insert(alt_enc);
                }
            }
            scan_f = LLVMGetNextFunction(scan_f);
        }
        let mut f = LLVMGetFirstFunction(llvm_mod);
        while !f.is_null() {
            maybe_internalize_value(f);
            let (_name_ptr, sym_bytes) = borrow_llvm_value_name(f);
            if sym_bytes.starts_with(b"__cobol_proc_")
                || sym_bytes.starts_with(b"__cobol_dec_")
                || is_runtime_abi_symbol(sym_bytes)
            {
                LLVMAddAttributeAtIndex(f, LLVMAttributeFunctionIndex, nounwind_attr);
            }
            if LLVMIsDeclaration(f) == 0 {
                let is_alt_fwd = sym_bytes
                    .strip_prefix(b"__coblang_prog_")
                    .or_else(|| sym_bytes.strip_prefix(b"__coblang_cancel_"))
                    .is_some_and(|enc| alt_entry_suffixes.contains(enc));
                if sym_bytes == b"wizer.initialize"
                    || is_auto_exportable_wasm_c_function(sym_bytes)
                    || is_alt_fwd
                {
                    LLVMSetLinkage(f, LLVMLinkage::LLVMWeakAnyLinkage);
                }
                mark_zero_arg_tail_calls_in_function(f);
            }
            f = LLVMGetNextFunction(f);
        }
    }
}

/// Annotates zero-argument `call` instructions immediately followed by `ret` (`ret void` or
///
/// `ret <ty> %call_res`) with `LLVMSetTailCall(inst, 1)` so LLVM's WebAssembly `+tail-call`
/// backend lowers tail-position `__cobol_proc_*` `PERFORM` chains and C-ABI wrappers to `return_call`.
///
/// # Arguments
///
/// * `func_val` - Defined function `LLVMValueRef` in an `LLVMModule`.
///
/// # Safety
///
/// `func_val` must be a valid, non-null defined function `LLVMValueRef`.
#[expect(
    unsafe_code,
    reason = "Audited basic-block walk marking zero-argument tail-position CallInsts with `LLVMSetTailCall`."
)]
unsafe fn mark_zero_arg_tail_calls_in_function(func_val: LLVMValueRef) {
    use coblang_mlir_ffi::llvm_c::core::{
        LLVMGetFirstBasicBlock, LLVMGetFirstInstruction, LLVMGetNextBasicBlock,
        LLVMGetNextInstruction, LLVMGetNumArgOperands, LLVMGetNumOperands, LLVMGetOperand,
        LLVMIsACallInst, LLVMIsAReturnInst, LLVMSetTailCall,
    };

    // SAFETY: `func_val` is a valid defined function; block and instruction iterators terminate on null.
    unsafe {
        let mut bb = LLVMGetFirstBasicBlock(func_val);
        while !bb.is_null() {
            let mut inst = LLVMGetFirstInstruction(bb);
            while !inst.is_null() {
                let next = LLVMGetNextInstruction(inst);
                if !next.is_null()
                    && !LLVMIsACallInst(inst).is_null()
                    && LLVMGetNumArgOperands(inst) == 0
                    && !LLVMIsAReturnInst(next).is_null()
                {
                    let ret_ops = LLVMGetNumOperands(next);
                    let is_tail = if ret_ops == 0 {
                        true
                    } else {
                        LLVMGetOperand(next, 0) == inst
                    };
                    if is_tail {
                        LLVMSetTailCall(inst, 1);
                    }
                }
                inst = next;
            }
            bb = LLVMGetNextBasicBlock(bb);
        }
    }
}

/// Marks `val` as `LLVMInternalLinkage` if it is a definition (not an external declaration) and
/// [`is_module_private_helper_symbol`] returns `true`.
///
/// # Arguments
///
/// * `val` - Live `LLVMValueRef` representing a global variable or function in an `LLVMModule`.
///
/// # Safety
///
/// `val` must be a valid, non-null global or function `LLVMValueRef`.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMIsDeclaration`, `LLVMGetValueName2`, and `LLVMSetLinkage` FFI calls."
)]
pub unsafe fn maybe_internalize_value(val: LLVMValueRef) {
    // SAFETY: `val` is a valid global/function value; `LLVMGetValueName2` returns a valid pointer and byte length.
    unsafe {
        if LLVMIsDeclaration(val) != 0 {
            return;
        }
        let mut name_len: usize = 0;
        let name_ptr = LLVMGetValueName2(val, &raw mut name_len);
        let bytes = if name_len == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(name_ptr.cast::<u8>(), name_len)
        };
        if is_module_private_helper_symbol(bytes) {
            LLVMSetLinkage(val, LLVMLinkage::LLVMInternalLinkage);
        }
    }
}

/// Renders textual LLVM 20 IR (`.ll` / `-emit-llvm`) from `module`.
///
/// # Arguments
///
/// * `module` - Translated [`OwnedLlvmModule`].
#[must_use]
pub fn emit_llvm_ir_text(module: &OwnedLlvmModule) -> String {
    #[expect(
        unsafe_code,
        reason = "Audited `LLVMPrintModuleToString` + `LLVMDisposeMessage` FFI call."
    )]
    // SAFETY: `module.llvm_mod` is a valid live `LLVMModuleRef`; returned C string is disposed before returning.
    unsafe {
        let raw = LLVMPrintModuleToString(module.llvm_mod);
        let text = CStr::from_ptr(raw).to_string_lossy().into_owned();
        LLVMDisposeMessage(raw);
        text
    }
}

/// Maps [`OptimizationLevel`] to `LLVMCodeGenOptLevel`.
///
/// # Arguments
///
/// * `opt` - Workspace optimization level.
#[must_use]
pub const fn map_codegen_opt_level(opt: OptimizationLevel) -> LLVMCodeGenOptLevel {
    match opt {
        OptimizationLevel::O0 => LLVMCodeGenOptLevel::LLVMCodeGenLevelNone,
        OptimizationLevel::O1 => LLVMCodeGenOptLevel::LLVMCodeGenLevelLess,
        OptimizationLevel::O2 | OptimizationLevel::Os | OptimizationLevel::Oz => {
            LLVMCodeGenOptLevel::LLVMCodeGenLevelDefault
        }
        OptimizationLevel::O3 => LLVMCodeGenOptLevel::LLVMCodeGenLevelAggressive,
    }
}

/// Normalizes LLVM 19+/23+ target assembly directives for GNU `as` compatibility.
///
/// Rewrites `.prefalign <pow2>, <end_sym>, <fill>` into `.p2align <pow2>` and strips implied
/// RISC-V `.attribute 5` sub-extensions (`_zaamo1p0`, `_zalrsc1p0`, `_zca1p0`, `_zcd1p0`).
///
/// # Arguments
///
/// * `raw_asm` - Target assembly text emitted by `LLVMTargetMachineEmitToMemoryBuffer`.
#[must_use]
pub fn normalize_target_assembly_for_gnu_as(raw_asm: &str) -> String {
    if !raw_asm.contains(".prefalign") && !raw_asm.contains("_zaamo") {
        return String::from(raw_asm);
    }
    let mut out = String::with_capacity(raw_asm.len());
    for line in raw_asm.split_inclusive('\n') {
        let (body, nl) = line
            .strip_suffix('\n')
            .map_or((line, ""), |stripped| (stripped, "\n"));
        let trimmed = body.trim_start();
        if let Some(after_dir) = trimmed.strip_prefix(".prefalign")
            && let Some(arg_head) = after_dir.strip_prefix(|c: char| c.is_ascii_whitespace())
            && let Some(pow2) = arg_head
                .trim_start()
                .split(',')
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let indent_len = body.len().saturating_sub(trimmed.len());
            let indent = body.get(..indent_len).unwrap_or("");
            out.push_str(indent);
            out.push_str(".p2align\t");
            out.push_str(pow2);
            out.push_str(nl);
        } else if trimmed.starts_with(".attribute") && line.contains("_zaamo") {
            let cleaned = line
                .replace("_zaamo1p0", "")
                .replace("_zalrsc1p0", "")
                .replace("_zca1p0", "")
                .replace("_zcd1p0", "");
            out.push_str(&cleaned);
        } else {
            out.push_str(line);
        }
    }
    out
}

/// Emits target assembly (`.s` / `-S`) for `triple` at `opt`.
///
/// # Arguments
///
/// * `module` - Translated [`OwnedLlvmModule`].
/// * `triple` - Target triple string.
/// * `opt` - Codegen optimization level.
///
/// # Errors
///
/// Returns [`CoblangError::CodegenTarget`] if `triple` is invalid or assembly emission fails.
pub fn emit_target_assembly(
    module: &OwnedLlvmModule,
    triple: &str,
    opt: OptimizationLevel,
) -> Result<String> {
    let bytes = emit_machine_buffer(module, triple, opt, LLVMCodeGenFileType::LLVMAssemblyFile)?;
    let raw_asm = String::from_utf8_lossy(&bytes);
    Ok(normalize_target_assembly_for_gnu_as(&raw_asm))
}

/// Emits native relocatable object code (`.o` / `-c`) for `triple` at `opt`.
///
/// # Arguments
///
/// * `module` - Translated [`OwnedLlvmModule`].
/// * `triple` - Target triple string.
/// * `opt` - Codegen optimization level.
///
/// # Errors
///
/// Returns [`CoblangError::CodegenTarget`] if `triple` is invalid or object emission fails.
pub fn emit_target_object(
    module: &OwnedLlvmModule,
    triple: &str,
    opt: OptimizationLevel,
) -> Result<CompiledObjectArtifact> {
    emit_target_object_with_options(module, triple, opt, &CodegenEmissionOptions::default())
}

/// LLVM context diagnostic callback recording assembly/MC diagnostics into `ctx_ptr` (`*mut Option<String>`).
///
/// # Arguments
///
/// * `diag_info` - Borrowed `LLVMDiagnosticInfoRef` supplied by LLVM's `MCContext`.
/// * `ctx_ptr` - Non-null pointer to stack `Option<String>` diagnostic slot.
///
/// # Safety
///
/// `diag_info` must be a valid `LLVMDiagnosticInfoRef` and `ctx_ptr` must point to a live `Option<String>`.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMDiagnosticHandler` callback capturing `MCAsmParser` diagnostic text."
)]
unsafe extern "C" fn capture_llvm_context_diagnostic(
    diag_info: LLVMDiagnosticInfoRef,
    ctx_ptr: *mut core::ffi::c_void,
) {
    // SAFETY: `diag_info` is supplied by LLVM and `ctx_ptr` points to `diag_slot` in `assemble_inline_asm_to_object`.
    unsafe {
        let msg = consume_llvm_error_message(LLVMGetDiagInfoDescription(diag_info));
        *ctx_ptr.cast::<Option<String>>() = Some(msg);
    }
}

/// Strips COFF `@feat.00` / `"@feat.00"` symbol definitions from standalone `.s` assembly
///
/// before feeding it into `LLVMSetModuleInlineAsm2`, preventing `@feat.00` redefinition errors
/// when `AsmPrinter::emitStartOfAsmFile` emits its own `@feat.00` symbol on LLVM 23+.
///
/// # Arguments
///
/// * `asm_source` - Standalone assembly text (`.s` or `.asm`).
#[must_use]
pub fn strip_coff_feat00_directives(asm_source: &str) -> String {
    if !asm_source.contains("@feat.00") {
        return String::from(asm_source);
    }
    let mut out = String::with_capacity(asm_source.len());
    let mut in_feat_def = false;
    for line in asm_source.lines() {
        let trimmed = line.trim();
        if in_feat_def {
            if trimmed.starts_with(".endef") {
                in_feat_def = false;
            }
            continue;
        }
        if trimmed.contains("@feat.00") {
            if trimmed.starts_with(".def") {
                in_feat_def = true;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Strips WebAssembly `.custom_section.target_features` and `.custom_section.producers` directives
///
/// from standalone `.s` assembly text before feeding it into `LLVMSetModuleInlineAsm2`, preventing
/// duplicate concatenated custom-section headers when `AsmPrinter::emitEndOfAsmFile` emits fresh metadata.
///
/// # Arguments
///
/// * `asm_source` - Standalone assembly text (`.s`).
#[must_use]
pub fn strip_wasm_custom_metadata_sections(asm_source: &str) -> String {
    if !asm_source.contains(".custom_section.target_features")
        && !asm_source.contains(".custom_section.producers")
    {
        return String::from(asm_source);
    }
    let mut out = String::with_capacity(asm_source.len());
    let mut skip_custom = false;
    for line in asm_source.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with(".section") {
            skip_custom = trimmed.contains(".custom_section.target_features")
                || trimmed.contains(".custom_section.producers");
            if skip_custom {
                continue;
            }
        } else if skip_custom
            && (trimmed.starts_with(".text")
                || trimmed.starts_with(".data")
                || trimmed.starts_with(".rodata")
                || trimmed.starts_with(".bss"))
        {
            skip_custom = false;
        }
        if !skip_custom {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Assembles standalone `.s` / `.asm` text into a native relocatable object file via LLVM's integrated MC assembler.
///
/// # Arguments
///
/// * `asm_source` - Standalone assembly text (`.s` or `.asm`).
/// * `triple` - Target triple string (e.g. `"x86_64-pc-windows-msvc"`).
/// * `opt` - Codegen optimization level.
///
/// # Errors
///
/// Returns [`CoblangError::CodegenTarget`] if `triple` is unsupported or LLVM's MC assembler reports an error.
pub fn assemble_inline_asm_to_object(
    asm_source: &str,
    triple: &str,
    opt: OptimizationLevel,
) -> Result<CompiledObjectArtifact> {
    ensure_llvm_targets_initialized();
    let coff_clean = strip_coff_feat00_directives(asm_source);
    let sanitized_asm = strip_wasm_custom_metadata_sections(&coff_clean);
    let mut diag_slot: Option<String> = None;
    #[expect(
        unsafe_code,
        reason = "Audited isolated `LLVMContext` + `LLVMSetModuleInlineAsm2` MC object assembly."
    )]
    // SAFETY: `llvm_ctx` and `llvm_mod` are owned by `module`; `diag_slot` outlives the diagnostic handler registration.
    let res = unsafe {
        let llvm_ctx = LLVMContextCreate();
        LLVMContextSetDiagnosticHandler(
            llvm_ctx,
            Some(capture_llvm_context_diagnostic),
            (&raw mut diag_slot).cast(),
        );
        let llvm_mod = LLVMModuleCreateWithNameInContext(c"coblang_asm".as_ptr(), llvm_ctx);
        LLVMSetModuleInlineAsm2(
            llvm_mod,
            sanitized_asm.as_ptr().cast::<c_char>(),
            sanitized_asm.len(),
        );
        let module = OwnedLlvmModule { llvm_ctx, llvm_mod };
        let emitted = emit_target_object(&module, triple, opt);
        LLVMContextSetDiagnosticHandler(module.llvm_ctx, None, ptr::null_mut());
        emitted
    };
    if let Some(message) = diag_slot {
        return Err(CoblangError::CodegenTarget {
            triple: String::from(triple),
            message,
        });
    }
    res
}

/// Emits either a native relocatable `.o`/`.obj` or an LLVM `ThinLTO`/`FatLTO` bitcode object for `triple`.
///
/// Automatically applies PE/COFF `dllexport`/`dllimport`, `dso_local`, `unnamed_addr`, COMDAT, and `uwtable`
/// attributes when `triple` targets COFF (`*-windows-msvc` / `*-windows-gnu`).
///
/// # Arguments
///
/// * `module` - Translated [`OwnedLlvmModule`].
/// * `triple` - Target triple string.
/// * `opt` - Codegen optimization level.
/// * `options` - CPU, runtime linkage, and LTO emission options.
///
/// # Errors
///
/// Returns [`CoblangError`] if `triple`/`cpu_spec` is invalid, optimization passes fail, or object/bitcode emission fails.
pub fn emit_target_object_with_options(
    module: &OwnedLlvmModule,
    triple: &str,
    opt: OptimizationLevel,
    options: &CodegenEmissionOptions,
) -> Result<CompiledObjectArtifact> {
    if TargetObjectFormat::from_target_triple(triple) == TargetObjectFormat::Coff {
        apply_coff_module_attributes(module, options.runtime_link);
    }
    apply_sanitizer_passes_to_module(module, triple, opt, options.sanitizers)?;
    match options.lto_mode {
        LtoMode::Disabled => {
            let bytes = emit_machine_buffer_with_options(
                module,
                triple,
                opt,
                &options.cpu_spec,
                options.wasm_features,
                LLVMCodeGenFileType::LLVMObjectFile,
            )?;
            Ok(CompiledObjectArtifact {
                bytes,
                target_triple: String::from(triple),
            })
        }
        LtoMode::Thin | LtoMode::Fat => emit_lto_bitcode_object(module, triple, opt, options),
    }
}

/// Selects the LLVM 20/23 New Pass Manager sanitizer pipeline string for `sanitizers` (`Phase G7`).
///
/// # Arguments
///
/// * `sanitizers` - Active [`SanitizerSet`] (`Address`, `Undefined`, or both).
#[must_use]
pub const fn select_sanitizer_pass_pipeline(sanitizers: SanitizerSet) -> Option<&'static str> {
    let has_asan = sanitizers.contains(SanitizerKind::Address);
    let has_ubsan = sanitizers.contains(SanitizerKind::Undefined);
    match (has_asan, has_ubsan) {
        (true, true) => Some("function(bounds-checking),asan"),
        (true, false) => Some("asan"),
        (false, true) => Some("function(bounds-checking)"),
        (false, false) => None,
    }
}

/// Attaches `sanitize_address` function attributes (when `Address` is active) and executes
/// the LLVM 20/23 `asan` / `function(bounds-checking)` pass pipeline on `module` (`Phase G7`).
///
/// # Arguments
///
/// * `module` - Target [`OwnedLlvmModule`] mutated in place.
/// * `triple` - Target triple string.
/// * `opt` - Active [`OptimizationLevel`].
/// * `sanitizers` - Requested [`SanitizerSet`].
///
/// # Errors
///
/// Returns [`CoblangError`] if `triple` is invalid or `LLVMRunPasses` reports a sanitizer pass error.
pub fn apply_sanitizer_passes_to_module(
    module: &OwnedLlvmModule,
    triple: &str,
    opt: OptimizationLevel,
    sanitizers: SanitizerSet,
) -> Result<()> {
    let Some(pipeline) = select_sanitizer_pass_pipeline(sanitizers) else {
        return Ok(());
    };
    if sanitizers.contains(SanitizerKind::Address) {
        #[expect(
            unsafe_code,
            reason = "Audited `sanitize_address` enum attribute attachment on defined LLVM functions."
        )]
        // SAFETY: `module.llvm_mod` is valid; `"sanitize_address"` is a built-in LLVM 20/23 enum attribute.
        unsafe {
            let ctx = LLVMGetModuleContext(module.llvm_mod);
            let asan_id = LLVMGetEnumAttributeKindForName(c"sanitize_address".as_ptr(), 16);
            let asan_attr = LLVMCreateEnumAttribute(ctx, asan_id, 0);
            let mut cur_fn = LLVMGetFirstFunction(module.llvm_mod);
            while !cur_fn.is_null() {
                if LLVMIsDeclaration(cur_fn) == 0 {
                    LLVMAddAttributeAtIndex(cur_fn, LLVMAttributeFunctionIndex, asan_attr);
                }
                cur_fn = LLVMGetNextFunction(cur_fn);
            }
        }
    }
    run_llvm_pass_pipeline(module, triple, pipeline, opt)
}

/// Selects the LLVM New Pass Manager pre-link LTO pipeline string for `(lto_mode, opt)`.
///
/// # Arguments
///
/// * `lto_mode` - Requested [`LtoMode`] (`Thin` or `Fat`).
/// * `opt` - Requested [`OptimizationLevel`].
#[must_use]
pub const fn select_lto_pre_link_pipeline(
    lto_mode: LtoMode,
    opt: OptimizationLevel,
) -> Option<&'static str> {
    match (lto_mode, opt) {
        (LtoMode::Disabled, _) | (_, OptimizationLevel::O0) => None,
        (LtoMode::Thin, OptimizationLevel::O1) => Some("thinlto-pre-link<O1>"),
        (LtoMode::Thin, OptimizationLevel::O2 | OptimizationLevel::Oz) => {
            Some("thinlto-pre-link<O2>")
        }
        (LtoMode::Thin, OptimizationLevel::O3) => Some("thinlto-pre-link<O3>"),
        (LtoMode::Thin, OptimizationLevel::Os) => Some("thinlto-pre-link<Os>"),
        (LtoMode::Fat, OptimizationLevel::O1) => Some("lto-pre-link<O1>"),
        (LtoMode::Fat, OptimizationLevel::O2 | OptimizationLevel::Oz) => Some("lto-pre-link<O2>"),
        (LtoMode::Fat, OptimizationLevel::O3) => Some("lto-pre-link<O3>"),
        (LtoMode::Fat, OptimizationLevel::Os) => Some("lto-pre-link<Os>"),
    }
}

/// Runs a pre-link LTO pass pipeline on `module` and maps pass failures to [`CoblangError::LtoPipeline`].
///
/// # Arguments
///
/// * `module` - Target [`OwnedLlvmModule`].
/// * `triple` - Target triple string.
/// * `lto_mode` - Active [`LtoMode`] (`Thin` or `Fat`).
/// * `pipeline` - Pre-link pass pipeline string (e.g. `"thinlto-pre-link<O2>"`).
/// * `opt` - Optimization level.
/// * `cpu_spec` - Requested [`TargetCpuSpec`].
///
/// # Errors
///
/// Returns [`CoblangError::CodegenTarget`] on invalid target/CPU or [`CoblangError::LtoPipeline`] on pass failure.
pub fn run_lto_pre_link_passes(
    module: &OwnedLlvmModule,
    triple: &str,
    lto_mode: LtoMode,
    pipeline: &str,
    opt: OptimizationLevel,
    cpu_spec: &TargetCpuSpec,
) -> Result<()> {
    run_lto_pre_link_passes_with_wasm(module, triple, lto_mode, pipeline, opt, cpu_spec, None)
}

/// Runs pre-link LTO passes on `module` using an optional explicit [`WasmFeatureSet`] override.
///
/// # Arguments
///
/// * `module` - Target [`OwnedLlvmModule`].
/// * `triple` - Target triple string.
/// * `lto_mode` - Active [`LtoMode`] (`Thin` or `Fat`) for diagnostic tagging.
/// * `pipeline` - LLVM pass pipeline string.
/// * `opt` - Optimization level.
/// * `cpu_spec` - Requested [`TargetCpuSpec`].
/// * `wasm_features` - Optional WebAssembly ISA feature override.
///
/// # Errors
///
/// Returns [`CoblangError::CodegenTarget`] on invalid target/CPU or [`CoblangError::LtoPipeline`] on pass failure.
fn run_lto_pre_link_passes_with_wasm(
    module: &OwnedLlvmModule,
    triple: &str,
    lto_mode: LtoMode,
    pipeline: &str,
    opt: OptimizationLevel,
    cpu_spec: &TargetCpuSpec,
    wasm_features: Option<WasmFeatureSet>,
) -> Result<()> {
    let (_c_triple, tm) = create_configured_target_machine_with_options(
        module,
        triple,
        opt,
        cpu_spec,
        wasm_features,
    )?;
    run_passes_on_configured_tm(module.llvm_mod, tm.raw, triple, pipeline, opt).map_err(|err| {
        CoblangError::LtoPipeline {
            mode: lto_mode,
            stage: coblang_common::LtoPipelineStage::PreLinkPasses,
            message: err.to_string(),
        }
    })
}

/// Runs pre-link LTO passes and serializes LLVM bitcode (`BC\xC0\xDE`) into a [`CompiledObjectArtifact`].
///
/// # Arguments
///
/// * `module` - Translated [`OwnedLlvmModule`].
/// * `triple` - Target triple string.
/// * `opt` - Codegen optimization level.
/// * `options` - Active [`CodegenEmissionOptions`].
///
/// # Errors
///
/// Returns [`CoblangError::LtoPipeline`] or [`CoblangError::CodegenTarget`] on pre-link pass failure.
fn emit_lto_bitcode_object(
    module: &OwnedLlvmModule,
    triple: &str,
    opt: OptimizationLevel,
    options: &CodegenEmissionOptions,
) -> Result<CompiledObjectArtifact> {
    if let Some(pre_link_passes) = select_lto_pre_link_pipeline(options.lto_mode, opt) {
        run_lto_pre_link_passes_with_wasm(
            module,
            triple,
            options.lto_mode,
            pre_link_passes,
            opt,
            &options.cpu_spec,
            options.wasm_features,
        )?;
    } else {
        let _ignored = create_configured_target_machine_with_options(
            module,
            triple,
            opt,
            &options.cpu_spec,
            options.wasm_features,
        )?;
    }
    let bytes = serialize_llvm_bitcode_to_vec(module.llvm_mod);
    Ok(CompiledObjectArtifact {
        bytes,
        target_triple: String::from(triple),
    })
}

/// Serializes `llvm_mod` into an in-memory LLVM bitcode byte vector via `LLVMWriteBitcodeToMemoryBuffer`.
///
/// # Arguments
///
/// * `llvm_mod` - Configured `LLVMModuleRef`.
#[must_use]
fn serialize_llvm_bitcode_to_vec(llvm_mod: LLVMModuleRef) -> Vec<u8> {
    #[expect(
        unsafe_code,
        reason = "Audited `LLVMWriteBitcodeToMemoryBuffer` + `LLVMDisposeMemoryBuffer` serialization."
    )]
    // SAFETY: `llvm_mod` is a live `LLVMModuleRef`; `LLVMWriteBitcodeToMemoryBuffer` returns a valid non-empty buffer disposed before return.
    unsafe {
        let mem_buf = LLVMWriteBitcodeToMemoryBuffer(llvm_mod);
        let start = LLVMGetBufferStart(mem_buf).cast::<u8>();
        let len = LLVMGetBufferSize(mem_buf);
        let bytes = slice::from_raw_parts(start, len).to_vec();
        LLVMDisposeMemoryBuffer(mem_buf);
        bytes
    }
}

/// Consumes a non-null `LLVMErrorRef` via `LLVMGetErrorMessage` and disposes the message buffer.
///
/// # Arguments
///
/// * `err` - Non-null `LLVMErrorRef` returned by an LLVM C-API routine.
///
/// # Safety
///
/// `err` must be a valid non-null `LLVMErrorRef` not yet consumed by another error handler.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Audited `LLVMGetErrorMessage` + `LLVMDisposeErrorMessage` consumption."
)]
pub unsafe fn consume_llvm_error_ref(err: LLVMErrorRef) -> String {
    // SAFETY: Caller guarantees `err` is a live non-null `LLVMErrorRef`; `LLVMGetErrorMessage` consumes `err` and allocates a C string freed by `LLVMDisposeErrorMessage`.
    unsafe {
        let raw_msg = LLVMGetErrorMessage(err);
        let msg = CStr::from_ptr(raw_msg).to_string_lossy().into_owned();
        LLVMDisposeErrorMessage(raw_msg);
        msg
    }
}

/// Runs an explicit LLVM 20/23 New Pass Manager `pipeline` string on `module` for `triple`.
///
/// # Arguments
///
/// * `module` - Target [`OwnedLlvmModule`] mutated in place.
/// * `triple` - Target triple string used to configure `TargetMachine` and `DataLayout`.
/// * `pipeline` - Textual pass pipeline specification (e.g. `"default<O2>"`).
/// * `opt` - Optimization level governing vectorization and unrolling toggles.
///
/// # Errors
///
/// Returns [`CoblangError::CodegenTarget`] if `triple` is invalid or [`CoblangError::LlvmPassBuilderFailure`]
/// if `pipeline` contains an interior NUL byte or `LLVMRunPasses` fails.
pub fn run_llvm_pass_pipeline(
    module: &OwnedLlvmModule,
    triple: &str,
    pipeline: &str,
    opt: OptimizationLevel,
) -> Result<()> {
    let (_c_triple, tm) = create_configured_target_machine(module, triple, opt)?;
    run_passes_on_configured_tm(module.llvm_mod, tm.raw, triple, pipeline, opt)
}

/// Runs the canonical middle-end LLVM 20/23 `PassBuilder` pipeline corresponding to `opt` (`no-op` at `-O0`).
///
/// # Arguments
///
/// * `module` - Target [`OwnedLlvmModule`] mutated in place.
/// * `triple` - Target triple string.
/// * `opt` - Requested [`OptimizationLevel`].
///
/// # Errors
///
/// Returns [`CoblangError`] if target configuration or `LLVMRunPasses` fails.
pub fn optimize_llvm_module(
    module: &OwnedLlvmModule,
    triple: &str,
    opt: OptimizationLevel,
) -> Result<()> {
    let Some(passes) = LlvmPassPipelinePreset::from_opt_level(opt).pipeline_str() else {
        return Ok(());
    };
    run_llvm_pass_pipeline(module, triple, passes, opt)
}

/// Selects the baseline target CPU model for `triple` across `x86`/`x86_64`, `ARM`/`AArch64`, `SystemZ` `s390x`,
/// `PowerPC64` (`ppc64`/`ppc64le`), RISC-V (`generic-rv64`), and WebAssembly (`generic`).
///
/// # Arguments
///
/// * `triple` - Target triple string.
#[must_use]
pub fn select_baseline_cpu_for_triple(triple: &str) -> &'static CStr {
    if triple.starts_with("arm64-apple-") || triple.starts_with("aarch64-apple-") {
        c"apple-m1"
    } else if triple.starts_with("x86_64-pc-windows-") || triple.starts_with("x86_64-w64-") {
        c"x86-64-v2"
    } else if triple.starts_with("s390x-") || triple.starts_with("systemz-") {
        c"z13"
    } else if triple.starts_with("powerpc64le-") || triple.starts_with("ppc64le-") {
        c"ppc64le"
    } else if triple.starts_with("powerpc64-") || triple.starts_with("ppc64-") {
        c"ppc64"
    } else if triple.starts_with("riscv64") {
        c"generic-rv64"
    } else if triple.starts_with("i686-") || triple.starts_with("i586-") {
        c"i686"
    } else {
        c"generic"
    }
}

/// Normalizes Rust target triples into canonical LLVM 20/23 and `clang --target` triple strings.
///
/// Maps `wasm32-wasip1*` / `wasm32-wasip2` to `"wasm32-wasi"` and `riscv64gc-<rest>` to `"riscv64-<rest>"`.
///
/// # Arguments
///
/// * `triple` - User-requested target triple string.
#[must_use]
pub fn normalize_llvm_target_triple(triple: &str) -> Cow<'_, str> {
    WasmTargetTripleKind::parse_triple(triple).map_or_else(
        |_| {
            triple.strip_prefix("riscv64gc-").map_or_else(
                || Cow::Borrowed(triple),
                |rest| Cow::Owned(format!("riscv64-{rest}")),
            )
        },
        |kind| Cow::Borrowed(kind.llvm_target_triple_str()),
    )
}

/// Selects baseline target subtarget features for `triple` (`"+neon,+crc,+lse"` on Windows ARM64,
///
/// `"+m,+a,+f,+d,+c"` on `riscv64gc-*`, modern post-MVP WebAssembly features on `wasm32-*`/`wasm64-*`,
/// and `""` otherwise).
///
/// # Arguments
///
/// * `triple` - Target triple string.
#[must_use]
pub fn select_baseline_features_for_triple(triple: &str) -> &'static CStr {
    if triple.starts_with("aarch64-pc-windows-") || triple.starts_with("arm64-pc-windows-") {
        c"+neon,+crc,+lse"
    } else if triple.starts_with("riscv64gc-") {
        c"+m,+a,+f,+d,+c"
    } else if triple.starts_with("riscv64-") {
        c"+m,+a"
    } else if triple.starts_with("wasm64") {
        c"+bulk-memory,+sign-ext,+mutable-globals,+nontrapping-fptoint,+multivalue,+extended-const,+reference-types,+memory64"
    } else if triple.starts_with("wasm32") {
        c"+bulk-memory,+sign-ext,+mutable-globals,+nontrapping-fptoint,+multivalue,+extended-const,+reference-types"
    } else {
        c""
    }
}

/// Resolves `(cpu, features)` `CString` pairs for `LLVMCreateTargetMachine` from `(triple, cpu_spec)`.
///
/// # Arguments
///
/// * `triple` - Target triple string.
/// * `cpu_spec` - Requested [`TargetCpuSpec`].
///
/// # Errors
///
/// Returns [`CoblangError::CodegenTarget`] if an explicit CPU name contains an interior NUL byte.
pub fn resolve_target_cpu_and_features(
    triple: &str,
    cpu_spec: &TargetCpuSpec,
) -> Result<(CString, CString)> {
    resolve_target_cpu_and_features_for_opt(triple, cpu_spec, OptimizationLevel::O0, None)
}

/// Resolves `(cpu, features)` `CString` pairs for `LLVMCreateTargetMachine`, automatically activating
/// `+simd128` and `+tail-call` at `-O2`/`-O3` on WebAssembly targets unless `wasm_override` is supplied.
///
/// # Arguments
///
/// * `triple` - Target triple string.
/// * `cpu_spec` - Requested [`TargetCpuSpec`].
/// * `opt` - Active [`OptimizationLevel`].
/// * `wasm_override` - Optional explicit [`WasmFeatureSet`] override.
///
/// # Errors
///
/// Returns [`CoblangError::CodegenTarget`] if an explicit CPU name contains an interior NUL byte.
pub fn resolve_target_cpu_and_features_for_opt(
    triple: &str,
    cpu_spec: &TargetCpuSpec,
    opt: OptimizationLevel,
    wasm_override: Option<WasmFeatureSet>,
) -> Result<(CString, CString)> {
    let wasm_feat_cstr: Option<CString> = wasm_override.map_or_else(
        || {
            WasmTargetTripleKind::parse_triple(triple)
                .ok()
                .and_then(|kind| {
                    let prof = WasmFeatureProfile::default_for_target(kind, opt);
                    let mut ws = WasmFeatureSet::from_profile(prof);
                    ws.disable(coblang_common::WasmSubtargetFeature::Memory64);
                    CString::new(ws.to_llvm_feature_csv()).ok()
                })
        },
        |mut explicit_ws| {
            explicit_ws.disable(coblang_common::WasmSubtargetFeature::Memory64);
            CString::new(explicit_ws.to_llvm_feature_csv()).ok()
        },
    );

    match cpu_spec {
        TargetCpuSpec::BaselineForTriple => Ok((
            CString::from(select_baseline_cpu_for_triple(triple)),
            wasm_feat_cstr
                .unwrap_or_else(|| CString::from(select_baseline_features_for_triple(triple))),
        )),
        TargetCpuSpec::NativeHost => {
            #[expect(
                unsafe_code,
                reason = "Audited `LLVMGetHostCPUName` + `LLVMGetHostCPUFeatures` query and disposal."
            )]
            // SAFETY: Both LLVM queries return NUL-terminated heap strings disposed immediately via `LLVMDisposeMessage`.
            unsafe {
                let raw_cpu = LLVMGetHostCPUName();
                let cpu = CStr::from_ptr(raw_cpu).to_owned();
                LLVMDisposeMessage(raw_cpu);

                let raw_feat = LLVMGetHostCPUFeatures();
                let feat = CStr::from_ptr(raw_feat).to_owned();
                LLVMDisposeMessage(raw_feat);
                Ok((cpu, feat))
            }
        }
        TargetCpuSpec::ExplicitCpu(explicit) => {
            let cpu =
                CString::new(explicit.as_str()).map_err(|_err| CoblangError::CodegenTarget {
                    triple: String::from(triple),
                    message: String::from("explicit target CPU contains interior NUL byte"),
                })?;
            Ok((
                cpu,
                wasm_feat_cstr
                    .unwrap_or_else(|| CString::from(select_baseline_features_for_triple(triple))),
            ))
        }
    }
}

/// Looks up `triple`, creates an [`OwnedTargetMachine`], and assigns target + data-layout on `module`.
///
/// # Arguments
///
/// * `module` - Target [`OwnedLlvmModule`].
/// * `triple` - Target triple string.
/// * `opt` - Optimization level.
///
/// # Errors
///
/// Returns [`CoblangError::CodegenTarget`] if `triple` contains NUL or is unsupported by LLVM.
fn create_configured_target_machine(
    module: &OwnedLlvmModule,
    triple: &str,
    opt: OptimizationLevel,
) -> Result<(CString, OwnedTargetMachine)> {
    create_configured_target_machine_with_cpu(
        module,
        triple,
        opt,
        &TargetCpuSpec::BaselineForTriple,
    )
}

/// Looks up `triple`, resolves `cpu_spec`, creates an [`OwnedTargetMachine`], and assigns `DataLayout` on `module`.
///
/// # Arguments
///
/// * `module` - Target [`OwnedLlvmModule`].
/// * `triple` - Target triple string.
/// * `opt` - Optimization level.
/// * `cpu_spec` - Requested [`TargetCpuSpec`].
///
/// # Errors
///
/// Returns [`CoblangError::CodegenTarget`] if `triple` or `cpu_spec` contains NUL or is unsupported by LLVM.
fn create_configured_target_machine_with_cpu(
    module: &OwnedLlvmModule,
    triple: &str,
    opt: OptimizationLevel,
    cpu_spec: &TargetCpuSpec,
) -> Result<(CString, OwnedTargetMachine)> {
    create_configured_target_machine_with_options(module, triple, opt, cpu_spec, None)
}

/// Looks up `triple`, resolves `(cpu_spec, wasm_override)`, creates an [`OwnedTargetMachine`], and sets `DataLayout`.
///
/// # Arguments
///
/// * `module` - Target [`OwnedLlvmModule`].
/// * `triple` - Target triple string.
/// * `opt` - Optimization level.
/// * `cpu_spec` - Requested [`TargetCpuSpec`].
/// * `wasm_override` - Optional explicit [`WasmFeatureSet`].
///
/// # Errors
///
/// Returns [`CoblangError::CodegenTarget`] if `triple` or `cpu_spec` contains NUL or is unsupported by LLVM.
fn create_configured_target_machine_with_options(
    module: &OwnedLlvmModule,
    triple: &str,
    opt: OptimizationLevel,
    cpu_spec: &TargetCpuSpec,
    wasm_override: Option<WasmFeatureSet>,
) -> Result<(CString, OwnedTargetMachine)> {
    ensure_llvm_targets_initialized();
    let llvm_triple = normalize_llvm_target_triple(triple);
    let c_triple =
        CString::new(llvm_triple.as_ref()).map_err(|_err| CoblangError::CodegenTarget {
            triple: String::from(triple),
            message: String::from("target triple contains interior NUL byte"),
        })?;
    let (c_cpu, c_features) =
        resolve_target_cpu_and_features_for_opt(triple, cpu_spec, opt, wasm_override)?;
    let is_wasm = TargetObjectFormat::from_target_triple(triple).is_wasm();
    let reloc_mode = if is_wasm {
        LLVMRelocMode::LLVMRelocStatic
    } else {
        LLVMRelocMode::LLVMRelocPIC
    };
    let cg_opt = map_codegen_opt_level(opt);

    #[expect(
        unsafe_code,
        reason = "Audited LLVM 20/23 `TargetMachine` creation and `DataLayout` assignment."
    )]
    // SAFETY: `c_triple`, `c_cpu`, and `c_features` are NUL-terminated; `OwnedTargetMachine` and `LLVMDisposeTargetData` clean up all handles.
    unsafe {
        let mut target: LLVMTargetRef = ptr::null_mut();
        let mut err_msg: *mut c_char = ptr::null_mut();
        if LLVMGetTargetFromTriple(c_triple.as_ptr(), &raw mut target, &raw mut err_msg) != 0 {
            return Err(CoblangError::CodegenTarget {
                triple: String::from(triple),
                message: consume_llvm_error_message(err_msg),
            });
        }

        let tm_raw = LLVMCreateTargetMachine(
            target,
            c_triple.as_ptr(),
            c_cpu.as_ptr(),
            c_features.as_ptr(),
            cg_opt,
            reloc_mode,
            LLVMCodeModel::LLVMCodeModelDefault,
        );
        let tm = OwnedTargetMachine { raw: tm_raw };

        LLVMSetTarget(module.llvm_mod, c_triple.as_ptr());
        let data_layout = LLVMCreateTargetDataLayout(tm.raw);
        let dl_str = LLVMCopyStringRepOfTargetData(data_layout);
        LLVMSetDataLayout(module.llvm_mod, dl_str);
        LLVMDisposeMessage(dl_str);
        LLVMDisposeTargetData(data_layout);
        Ok((c_triple, tm))
    }
}

/// Executes `LLVMRunPasses` with an already-configured `LLVMTargetMachineRef`.
///
/// # Arguments
///
/// * `llvm_mod` - Target `LLVMModuleRef`.
/// * `tm_raw` - Active `LLVMTargetMachineRef`.
/// * `triple` - Target triple string for diagnostics.
/// * `pipeline` - Textual pass pipeline string.
/// * `opt` - Active [`OptimizationLevel`].
///
/// # Errors
///
/// Returns [`CoblangError::LlvmPassBuilderFailure`] if `pipeline` has an interior NUL or `LLVMRunPasses` fails.
fn run_passes_on_configured_tm(
    llvm_mod: LLVMModuleRef,
    tm_raw: LLVMTargetMachineRef,
    triple: &str,
    pipeline: &str,
    opt: OptimizationLevel,
) -> Result<()> {
    let c_passes = CString::new(pipeline).map_err(|_err| CoblangError::LlvmPassBuilderFailure {
        pipeline: String::from(pipeline),
        triple: String::from(triple),
        message: String::from("pass pipeline contains interior NUL byte"),
    })?;
    let enable_vec = i32::from(matches!(opt, OptimizationLevel::O2 | OptimizationLevel::O3));

    #[expect(
        unsafe_code,
        reason = "Audited `LLVMCreatePassBuilderOptions` + `LLVMRunPasses` execution."
    )]
    // SAFETY: `llvm_mod`, `tm_raw`, and `c_passes` are valid; `OwnedPassBuilderOptions` disposes options on exit.
    unsafe {
        let preset = LlvmPassPipelinePreset::from_opt_level(opt);
        if preset.requires_optsize_attr() {
            mark_defined_functions_size_attrs(llvm_mod, preset.requires_minsize_attr());
        }
        let opts = OwnedPassBuilderOptions {
            raw: LLVMCreatePassBuilderOptions(),
        };
        LLVMPassBuilderOptionsSetLoopVectorization(opts.raw, enable_vec);
        LLVMPassBuilderOptionsSetSLPVectorization(opts.raw, enable_vec);
        LLVMPassBuilderOptionsSetLoopUnrolling(opts.raw, enable_vec);

        let err_ref = LLVMRunPasses(llvm_mod, c_passes.as_ptr(), tm_raw, opts.raw);
        if !err_ref.is_null() {
            return Err(CoblangError::LlvmPassBuilderFailure {
                pipeline: String::from(pipeline),
                triple: String::from(triple),
                message: consume_llvm_error_ref(err_ref),
            });
        }
        Ok(())
    }
}

/// Annotates all defined (non-declaration) functions in `llvm_mod` with LLVM's `optsize` (`-Os`/`-Oz`)
/// and optionally `minsize` (`-Oz`) attributes.
///
/// # Arguments
///
/// * `llvm_mod` - Target `LLVMModuleRef` whose defined functions receive size-optimization attributes.
/// * `include_minsize` - `true` when `-Oz` (`DefaultOz`) also requires LLVM's `minsize` attribute.
///
/// # Safety
///
/// `llvm_mod` must be a valid non-null `LLVMModuleRef`.
#[expect(
    unsafe_code,
    reason = "Audited `optsize` and `minsize` function attribute attachment on defined functions for `-Os` / `-Oz`."
)]
unsafe fn mark_defined_functions_size_attrs(llvm_mod: LLVMModuleRef, include_minsize: bool) {
    // SAFETY: Caller guarantees `llvm_mod` is valid; `"optsize"` and `"minsize"` are built-in enum attributes in LLVM 20 and 23.
    unsafe {
        let ctx = LLVMGetModuleContext(llvm_mod);
        let optsize_id = LLVMGetEnumAttributeKindForName(c"optsize".as_ptr(), 7);
        let optsize_attr = LLVMCreateEnumAttribute(ctx, optsize_id, 0);
        let minsize_id = LLVMGetEnumAttributeKindForName(c"minsize".as_ptr(), 7);
        let minsize_attr = LLVMCreateEnumAttribute(ctx, minsize_id, 0);
        let mut cur_fn = LLVMGetFirstFunction(llvm_mod);
        while !cur_fn.is_null() {
            if LLVMIsDeclaration(cur_fn) == 0 {
                LLVMAddAttributeAtIndex(cur_fn, LLVMAttributeFunctionIndex, optsize_attr);
                if include_minsize {
                    LLVMAddAttributeAtIndex(cur_fn, LLVMAttributeFunctionIndex, minsize_attr);
                }
            }
            cur_fn = LLVMGetNextFunction(cur_fn);
        }
    }
}

/// Configures an `LLVMTargetMachineRef` for `triple`, runs middle-end LLVM passes at `O1..Os`, and emits `file_type`.
///
/// # Arguments
///
/// * `module` - Translated [`OwnedLlvmModule`].
/// * `triple` - Target triple string.
/// * `opt` - Optimization level.
/// * `file_type` - `LLVMAssemblyFile` or `LLVMObjectFile`.
///
/// # Errors
///
/// Returns [`CoblangError`] if `triple` is invalid, middle-end optimization fails, or target emission fails.
fn emit_machine_buffer(
    module: &OwnedLlvmModule,
    triple: &str,
    opt: OptimizationLevel,
    file_type: LLVMCodeGenFileType,
) -> Result<Vec<u8>> {
    if TargetObjectFormat::from_target_triple(triple) == TargetObjectFormat::Coff {
        apply_coff_module_attributes(module, RuntimeLinkStrategy::DynamicRuntime);
    }
    emit_machine_buffer_with_options(
        module,
        triple,
        opt,
        &TargetCpuSpec::BaselineForTriple,
        None,
        file_type,
    )
}

/// Configures an `LLVMTargetMachineRef` with `(cpu_spec, wasm_override)`, runs middle-end LLVM passes, and emits `file_type`.
///
/// # Arguments
///
/// * `module` - Translated [`OwnedLlvmModule`].
/// * `triple` - Target triple string.
/// * `opt` - Optimization level.
/// * `cpu_spec` - Requested [`TargetCpuSpec`].
/// * `wasm_override` - Optional explicit [`WasmFeatureSet`].
/// * `file_type` - `LLVMAssemblyFile` or `LLVMObjectFile`.
///
/// # Errors
///
/// Returns [`CoblangError`] if `triple`/`cpu_spec` is invalid, middle-end optimization fails, or target emission fails.
fn emit_machine_buffer_with_options(
    module: &OwnedLlvmModule,
    triple: &str,
    opt: OptimizationLevel,
    cpu_spec: &TargetCpuSpec,
    wasm_override: Option<WasmFeatureSet>,
    file_type: LLVMCodeGenFileType,
) -> Result<Vec<u8>> {
    let (_c_triple, tm) = create_configured_target_machine_with_options(
        module,
        triple,
        opt,
        cpu_spec,
        wasm_override,
    )?;
    let ok_unit: Result<()> = Ok(());
    let effective_passes = LlvmPassPipelinePreset::from_opt_level(opt)
        .pipeline_str()
        .or_else(|| {
            TargetObjectFormat::from_target_triple(triple)
                .is_wasm()
                .then_some("function(sroa,instcombine<no-verify-fixpoint>,simplifycfg)")
        });
    let pass_res = effective_passes.map_or(ok_unit, |passes| {
        run_passes_on_configured_tm(module.llvm_mod, tm.raw, triple, passes, opt)
    });

    pass_res.and_then(|()| {
        #[expect(
            unsafe_code,
            reason = "Audited LLVM 20/23 `TargetMachine` memory-buffer codegen."
        )]
        // SAFETY: `tm.raw` and `module.llvm_mod` are valid; `check_emit_buffer_result` disposes `mem_buf` or `emit_err`.
        unsafe {
            let mut mem_buf: LLVMMemoryBufferRef = ptr::null_mut();
            let mut emit_err: *mut c_char = ptr::null_mut();
            let emit_rc = LLVMTargetMachineEmitToMemoryBuffer(
                tm.raw,
                module.llvm_mod,
                file_type,
                &raw mut emit_err,
                &raw mut mem_buf,
            );
            check_emit_buffer_result(emit_rc, emit_err, mem_buf, triple)
        }
    })
}

/// Validates the return status of `LLVMTargetMachineEmitToMemoryBuffer` and extracts owned bytes.
///
/// # Arguments
///
/// * `emit_rc` - Return status (`0` on success, non-zero on failure).
/// * `emit_err` - Nullable LLVM error message pointer when `emit_rc != 0`.
/// * `mem_buf` - Valid `LLVMMemoryBufferRef` when `emit_rc == 0`.
/// * `triple` - Target triple for diagnostic attribution.
///
/// # Errors
///
/// Returns [`CoblangError::CodegenTarget`] when `emit_rc != 0`.
///
/// # Safety
///
/// When `emit_rc == 0`, `mem_buf` must be a valid non-null `LLVMMemoryBufferRef` to read and dispose;
/// when `emit_rc != 0`, `emit_err` must be either null or an LLVM-allocated message string.
#[expect(
    unsafe_code,
    reason = "Audited memory-buffer extraction for `LLVMTargetMachineEmitToMemoryBuffer`."
)]
pub unsafe fn check_emit_buffer_result(
    emit_rc: i32,
    emit_err: *mut c_char,
    mem_buf: LLVMMemoryBufferRef,
    triple: &str,
) -> Result<Vec<u8>> {
    if emit_rc != 0 {
        // SAFETY: Caller guarantees `emit_err` is either null or an LLVM-allocated message string when `emit_rc != 0`.
        let message = unsafe { consume_llvm_error_message(emit_err) };
        return Err(CoblangError::CodegenTarget {
            triple: String::from(triple),
            message,
        });
    }
    // SAFETY: Caller guarantees `mem_buf` is valid when `emit_rc == 0`.
    unsafe {
        let start = LLVMGetBufferStart(mem_buf).cast::<u8>();
        let len = LLVMGetBufferSize(mem_buf);
        let bytes = if len == 0 {
            Vec::new()
        } else {
            core::slice::from_raw_parts(start, len).to_vec()
        };
        LLVMDisposeMemoryBuffer(mem_buf);
        Ok(bytes)
    }
}
