//! Audited `coblang-mlir-ffi` MLIR 20/23 -> LLVM 20/23 translation and `TargetMachine` artifact emission.

use std::ffi::{CStr, CString, c_char};
use std::sync::Once;
use std::{ptr, slice};

use coblang_common::{CoblangError, OptimizationLevel, Result};
use coblang_mlir::LoweredLlvmMlirModule;
use coblang_mlir_ffi::llvm_c::core::{
    LLVMContextCreate, LLVMContextDispose, LLVMDisposeMemoryBuffer, LLVMDisposeMessage,
    LLVMDisposeModule, LLVMGetBufferSize, LLVMGetBufferStart, LLVMGetFirstFunction,
    LLVMGetFirstGlobal, LLVMGetNextFunction, LLVMGetNextGlobal, LLVMGetValueName2,
    LLVMIsDeclaration, LLVMPrintModuleToString, LLVMSetDataLayout, LLVMSetLinkage, LLVMSetTarget,
};
use coblang_mlir_ffi::llvm_c::prelude::{
    LLVMContextRef, LLVMMemoryBufferRef, LLVMModuleRef, LLVMValueRef,
};
use coblang_mlir_ffi::llvm_c::target::{
    LLVMCopyStringRepOfTargetData, LLVMDisposeTargetData, coblang_llvm_initialize_all_targets,
};
use coblang_mlir_ffi::llvm_c::target_machine::{
    LLVMCodeGenFileType, LLVMCodeGenOptLevel, LLVMCodeModel, LLVMCreateTargetDataLayout,
    LLVMCreateTargetMachine, LLVMDisposeTargetMachine, LLVMGetDefaultTargetTriple,
    LLVMGetTargetFromTriple, LLVMRelocMode, LLVMTargetMachineEmitToMemoryBuffer,
    LLVMTargetMachineRef, LLVMTargetRef,
};
use coblang_mlir_ffi::llvm_c::{self, LLVMLinkage};
use coblang_mlir_ffi::mlir_c::{self, mlirTranslateModuleToLLVMIR};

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
    #[must_use]
    pub(crate) const fn from_raw_parts(llvm_ctx: LLVMContextRef, llvm_mod: LLVMModuleRef) -> Self {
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
        internalize_module_private_symbols(llvm_mod);
        Ok(OwnedLlvmModule { llvm_ctx, llvm_mod })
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
        || sym_bytes == b"__coblang_idx_scratch"
        || sym_bytes == b"__coblang_m20_oo_guard"
        || sym_bytes.starts_with(b"__coblang_rc_")
        || sym_bytes.starts_with(b"__coblang_const_")
        || sym_bytes.starts_with(b"__coblang_call_name_")
        || sym_bytes.starts_with(b"__coblang_m20_scratch_")
}

/// Marks defined module-private helper functions and globals in `llvm_mod` with `LLVMInternalLinkage`.
///
/// # Arguments
///
/// * `llvm_mod` - Live `LLVMModuleRef` produced by MLIR translation.
///
/// # Safety
///
/// `llvm_mod` must be a valid, non-null `LLVMModuleRef` owned by the caller.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMGetFirstGlobal`/`LLVMGetFirstFunction` + `LLVMSetLinkage` walk."
)]
unsafe fn internalize_module_private_symbols(llvm_mod: LLVMModuleRef) {
    // SAFETY: `llvm_mod` is valid; `LLVMGetNextGlobal` advances until null.
    unsafe {
        let mut g = LLVMGetFirstGlobal(llvm_mod);
        while !g.is_null() {
            maybe_internalize_value(g);
            g = LLVMGetNextGlobal(g);
        }
        let mut f = LLVMGetFirstFunction(llvm_mod);
        while !f.is_null() {
            maybe_internalize_value(f);
            f = LLVMGetNextFunction(f);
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
        OptimizationLevel::O2 | OptimizationLevel::Os => {
            LLVMCodeGenOptLevel::LLVMCodeGenLevelDefault
        }
        OptimizationLevel::O3 => LLVMCodeGenOptLevel::LLVMCodeGenLevelAggressive,
    }
}

/// Rewrites LLVM 23+ ELF `.prefalign <pow2>, <end_sym>, <fill>` directives into portable
/// `.p2align <pow2>` directives accepted by GNU `as` and older Clang assemblers.
///
/// # Arguments
///
/// * `raw_asm` - Target assembly text emitted by `LLVMTargetMachineEmitToMemoryBuffer`.
#[must_use]
pub fn normalize_target_assembly_for_gnu_as(raw_asm: &str) -> String {
    if !raw_asm.contains(".prefalign") {
        return String::from(raw_asm);
    }
    let mut out = String::with_capacity(raw_asm.len());
    for line in raw_asm.split_inclusive('\n') {
        let (body, nl) = match line.strip_suffix('\n') {
            Some(stripped) => (stripped, "\n"),
            None => (line, ""),
        };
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
    let bytes = emit_machine_buffer(module, triple, opt, LLVMCodeGenFileType::LLVMObjectFile)?;
    Ok(CompiledObjectArtifact {
        bytes,
        target_triple: String::from(triple),
    })
}

/// Configures an `LLVMTargetMachineRef` for `triple` and emits `file_type` into a `Vec<u8>`.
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
/// Returns [`CoblangError::CodegenTarget`] if `triple` is invalid/unsupported or LLVM target emission fails.
fn emit_machine_buffer(
    module: &OwnedLlvmModule,
    triple: &str,
    opt: OptimizationLevel,
    file_type: LLVMCodeGenFileType,
) -> Result<Vec<u8>> {
    ensure_llvm_targets_initialized();
    let c_triple = CString::new(triple).map_err(|_| CoblangError::CodegenTarget {
        triple: String::from(triple),
        message: String::from("target triple contains interior NUL byte"),
    })?;

    #[expect(
        unsafe_code,
        reason = "Audited LLVM 20 `TargetMachine` lookup, data-layout assignment, and memory-buffer codegen."
    )]
    // SAFETY: All C strings are NUL-terminated; `OwnedTargetMachine` and `LLVMDisposeMemoryBuffer` ensure deterministic cleanup on all paths.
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
            c"generic".as_ptr(),
            c"".as_ptr(),
            map_codegen_opt_level(opt),
            LLVMRelocMode::LLVMRelocPIC,
            LLVMCodeModel::LLVMCodeModelDefault,
        );
        let tm = OwnedTargetMachine { raw: tm_raw };

        LLVMSetTarget(module.llvm_mod, c_triple.as_ptr());
        let data_layout = LLVMCreateTargetDataLayout(tm.raw);
        let dl_str = LLVMCopyStringRepOfTargetData(data_layout);
        LLVMSetDataLayout(module.llvm_mod, dl_str);
        LLVMDisposeMessage(dl_str);
        LLVMDisposeTargetData(data_layout);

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
