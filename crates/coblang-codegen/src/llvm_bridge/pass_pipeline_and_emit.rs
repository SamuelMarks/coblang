//! Cohesive `pass_pipeline_and_emit` submodule for `llvm_bridge`.

use super::module_and_target::capture_llvm_context_diagnostic;
use super::{
    CodegenEmissionOptions, CompiledObjectArtifact, OwnedLlvmModule, OwnedPassBuilderOptions,
    OwnedTargetMachine, apply_coff_module_attributes, consume_llvm_error_message,
    emit_target_object, ensure_llvm_targets_initialized, map_codegen_opt_level,
    strip_coff_feat00_directives, strip_wasm_custom_metadata_sections,
};
use coblang_common::{
    CoblangError, LlvmPassPipelinePreset, LtoMode, OptimizationLevel, Result, RuntimeLinkStrategy,
    SanitizerKind, SanitizerSet, TargetCpuSpec, TargetObjectFormat, WasmFeatureProfile,
    WasmFeatureSet, WasmTargetTripleKind,
};
use coblang_mlir_ffi::llvm_c::bit_writer::LLVMWriteBitcodeToMemoryBuffer;
use coblang_mlir_ffi::llvm_c::core::{
    LLVMAddAttributeAtIndex, LLVMAttributeFunctionIndex, LLVMContextCreate,
    LLVMContextSetDiagnosticHandler, LLVMCreateEnumAttribute, LLVMDisposeMemoryBuffer,
    LLVMDisposeMessage, LLVMGetBufferSize, LLVMGetBufferStart, LLVMGetEnumAttributeKindForName,
    LLVMGetFirstFunction, LLVMGetModuleContext, LLVMGetNextFunction, LLVMIsDeclaration,
    LLVMModuleCreateWithNameInContext, LLVMSetDataLayout, LLVMSetModuleInlineAsm2, LLVMSetTarget,
};
use coblang_mlir_ffi::llvm_c::error_handling::{
    LLVMDisposeErrorMessage, LLVMErrorRef, LLVMGetErrorMessage,
};
use coblang_mlir_ffi::llvm_c::prelude::{LLVMMemoryBufferRef, LLVMModuleRef};
use coblang_mlir_ffi::llvm_c::target::{LLVMCopyStringRepOfTargetData, LLVMDisposeTargetData};
use coblang_mlir_ffi::llvm_c::target_machine::{
    LLVMCodeGenFileType, LLVMCodeGenOptLevel, LLVMCodeModel, LLVMCreateTargetDataLayout,
    LLVMCreateTargetMachine, LLVMGetHostCPUFeatures, LLVMGetHostCPUName, LLVMGetTargetFromTriple,
    LLVMRelocMode, LLVMTargetMachineEmitToMemoryBuffer, LLVMTargetMachineRef, LLVMTargetRef,
};
use coblang_mlir_ffi::llvm_c::transforms::{
    LLVMCreatePassBuilderOptions, LLVMPassBuilderOptionsSetLoopUnrolling,
    LLVMPassBuilderOptionsSetLoopVectorization, LLVMPassBuilderOptionsSetSLPVectorization,
    LLVMRunPasses,
};
use std::borrow::Cow;
use std::ffi::{CStr, CString, c_char};
use std::{ptr, slice};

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
            triple: coblang_common::TargetTriple::from(triple),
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
pub(super) fn run_lto_pre_link_passes_with_wasm(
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
pub(super) fn emit_lto_bitcode_object(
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
pub(super) fn serialize_llvm_bitcode_to_vec(llvm_mod: LLVMModuleRef) -> Vec<u8> {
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
            triple
                .strip_prefix("riscv64gc-")
                .map_or(Cow::Borrowed(triple), |rest| {
                    Cow::Owned(format!("riscv64-{rest}"))
                })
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
                    triple: coblang_common::TargetTriple::from(triple),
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
pub(super) fn create_configured_target_machine(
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
pub(super) fn create_configured_target_machine_with_cpu(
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
pub(super) fn create_configured_target_machine_with_options(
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
            triple: coblang_common::TargetTriple::from(triple),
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
    let cg_opt = if is_wasm && opt == OptimizationLevel::O0 {
        LLVMCodeGenOptLevel::LLVMCodeGenLevelLess
    } else {
        map_codegen_opt_level(opt)
    };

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
                triple: coblang_common::TargetTriple::from(triple),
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
pub(super) fn run_passes_on_configured_tm(
    llvm_mod: LLVMModuleRef,
    tm_raw: LLVMTargetMachineRef,
    triple: &str,
    pipeline: &str,
    opt: OptimizationLevel,
) -> Result<()> {
    let c_passes = CString::new(pipeline).map_err(|_err| CoblangError::LlvmPassBuilderFailure {
        pipeline: String::from(pipeline),
        triple: coblang_common::TargetTriple::from(triple),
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
                triple: coblang_common::TargetTriple::from(triple),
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
pub(super) unsafe fn mark_defined_functions_size_attrs(
    llvm_mod: LLVMModuleRef,
    include_minsize: bool,
) {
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
pub(super) fn emit_machine_buffer(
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
pub(super) fn emit_machine_buffer_with_options(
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
            triple: coblang_common::TargetTriple::from(triple),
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
