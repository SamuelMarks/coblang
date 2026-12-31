//! Cohesive `module_and_target` submodule for `llvm_bridge`.

use super::pass_pipeline_and_emit::emit_machine_buffer;
use super::{
    CodegenEmissionOptions, CoffSymbolBinding, CompiledObjectArtifact, OwnedLlvmModule,
    OwnedPassBuilderOptions, OwnedTargetMachine, emit_target_object_with_options,
};
use coblang_common::{
    CoblangError, LtoMode, OptimizationLevel, Result, RuntimeLinkStrategy, SanitizerSet,
    TargetCpuSpec,
};
use coblang_mlir::LoweredLlvmMlirModule;
use coblang_mlir_ffi::llvm_c::comdat::{
    LLVMComdatSelectionKind, LLVMGetOrInsertComdat, LLVMSetComdat, LLVMSetComdatSelectionKind,
};
use coblang_mlir_ffi::llvm_c::core::{
    LLVMAddAttributeAtIndex, LLVMAttributeFunctionIndex, LLVMContextCreate, LLVMContextDispose,
    LLVMCreateEnumAttribute, LLVMDisposeMessage, LLVMDisposeModule, LLVMGetDiagInfoDescription,
    LLVMGetEnumAttributeKindForName, LLVMGetFirstFunction, LLVMGetFirstGlobal, LLVMGetNextFunction,
    LLVMGetNextGlobal, LLVMGetValueName2, LLVMIsDeclaration, LLVMIsGlobalConstant,
    LLVMPrintModuleToString, LLVMSetDLLStorageClass, LLVMSetLinkage, LLVMSetUnnamedAddress,
    coblang_llvm_set_dso_local,
};
use coblang_mlir_ffi::llvm_c::prelude::{
    LLVMContextRef, LLVMDiagnosticInfoRef, LLVMModuleRef, LLVMValueRef,
};
use coblang_mlir_ffi::llvm_c::target::coblang_llvm_initialize_all_targets;
use coblang_mlir_ffi::llvm_c::target_machine::{
    LLVMCodeGenFileType, LLVMCodeGenOptLevel, LLVMDisposeTargetMachine, LLVMGetDefaultTargetTriple,
};
use coblang_mlir_ffi::llvm_c::transforms::LLVMDisposePassBuilderOptions;
use coblang_mlir_ffi::llvm_c::{self, LLVMDLLStorageClass, LLVMLinkage, LLVMUnnamedAddr};
use coblang_mlir_ffi::mlir_c::{self, mlirTranslateModuleToLLVMIR};
use std::ffi::{CStr, c_char};
use std::slice;
use std::sync::Once;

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
                triple: coblang_common::TargetTriple::from("<mlir-translate>"),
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
        if is_runtime_abi_symbol(sym_bytes) && sym_bytes != b"coblang_rt_m13_debug_prepare" {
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
        if sym_bytes == b"coblang_rt_m13_debug_prepare"
            && matches!(
                rt_strategy,
                RuntimeLinkStrategy::StaticRuntime | RuntimeLinkStrategy::CrossLangThinLto
            )
        {
            return Some(CoffSymbolBinding {
                storage_class: LLVMDLLStorageClass::LLVMDefaultStorageClass,
                dso_local: true,
            });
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
pub(super) unsafe fn borrow_llvm_value_name<'a>(val: LLVMValueRef) -> (*const c_char, &'a [u8]) {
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
pub(super) unsafe fn apply_coff_global_attrs(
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
pub(super) unsafe fn internalize_module_private_symbols(
    llvm_ctx: LLVMContextRef,
    llvm_mod: LLVMModuleRef,
) {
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
pub(super) unsafe fn mark_zero_arg_tail_calls_in_function(func_val: LLVMValueRef) {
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
pub(super) unsafe extern "C" fn capture_llvm_context_diagnostic(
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
