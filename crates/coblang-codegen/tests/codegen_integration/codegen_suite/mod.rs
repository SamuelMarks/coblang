//! Modularized integration tests for `codegen_suite`.

use coblang_codegen::linker::has_runtime_lib;
use coblang_codegen::llvm_bridge::{
    check_emit_buffer_result, consume_llvm_error_message, is_module_private_helper_symbol,
    map_codegen_opt_level, maybe_internalize_value, select_baseline_cpu_for_triple,
    translate_raw_mlir_op,
};
use coblang_codegen::{
    LinkArtifactKind, LinkerInvocationSpec, active_llvm_toolchain_version, emit_llvm_ir_text,
    emit_target_assembly, emit_target_object, host_default_target_triple, invoke_system_linker,
    locate_runtime_lib_dir, normalize_target_assembly_for_gnu_as, resolve_output_path,
    translate_to_llvm_module,
};
use coblang_common::{CoblangError, Dialect, OptimizationLevel, Result, SourceFormat};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_mlir::{
    CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_hir_to_cobol_mlir,
};
use coblang_mlir_ffi::llvm_c::core::{
    LLVMCreateMemoryBufferWithMemoryRangeCopy, LLVMCreateMessage,
};
use coblang_mlir_ffi::llvm_c::target_machine::LLVMCodeGenOptLevel;
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
/// Force Cargo to link `coblang-rt-abi` (`libcoblang_rt`) when building this test suite.
use coblang_rt as _;
use coblang_rt_core as _;
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

/// Child test slice `msvc_sdk_and_dwarf_cu`.
mod msvc_sdk_and_dwarf_cu;
/// Child test slice `msvc_sdk_and_dwarf_cu_ext1`.
mod msvc_sdk_and_dwarf_cu_ext1;

/// Monotonic counter for isolated test directories.
static CG_SEQ: AtomicU64 = AtomicU64::new(1);

/// Creates an isolated temporary directory for codegen/linker tests.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
fn make_temp_dir() -> Result<PathBuf> {
    let n = CG_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-codegen-test-{}-{n}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Compiles `src` through `coblang-mlir` and translates to `OwnedLlvmModule`.
///
/// # Arguments
///
/// * `src` - COBOL source text.
/// * `main_mode` - Whether to synthesize `@main`.
///
/// # Errors
///
/// Returns `CoblangError` if `parse_preprocessed_unit`, `lower_compilation_group` or a downstream fallible operation fails.
fn compile_cobol_to_llvm_mod(
    src: &str,
    main_mode: MainEntryMode,
) -> Result<coblang_codegen::OwnedLlvmModule> {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit = preprocess_source_file(
        "prog.cob",
        std::path::Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let grp = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink)?;

    let ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let lowered = lower_cobol_to_llvm_mlir(&ctx, &verified, OptimizationLevel::O2, main_mode)?;
    translate_to_llvm_module(&lowered)
}

/// Verifies `translate_raw_mlir_op` cleanly returns `CoblangError::CodegenTarget` on unlowered `cobol.*` ops.
///
/// # Arguments
///
/// * `src` - Valid COBOL source text.
///
/// # Errors
///
/// Returns `CoblangError::CodegenTarget` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn test_unlowered_mlir_translation_rejection(src: &str) -> Result<()> {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit = preprocess_source_file(
        "u.cob",
        std::path::Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let grp = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink)?;

    let ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let raw_op = verified.as_module().as_operation().to_raw();
    assert!(matches!(
        translate_raw_mlir_op(raw_op),
        Err(CoblangError::CodegenTarget { .. })
    ));
    Ok(())
}

/// Exercises `consume_llvm_error_message` and `check_emit_buffer_result` boundary branches.
///
/// # Errors
///
/// Returns `CoblangError::CodegenTarget` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn test_low_level_buffer_and_message_helpers() -> Result<()> {
    #[expect(
        unsafe_code,
        reason = "Testing null/non-null LLVM error message and zero-length memory buffer branches."
    )]
    // SAFETY: `LLVMCreateMessage` and `LLVMCreateMemoryBufferWithMemoryRangeCopy` allocate valid LLVM handles disposed by the functions under test.
    unsafe {
        assert_eq!(
            consume_llvm_error_message(core::ptr::null_mut()),
            "unknown LLVM target error"
        );
        let msg = LLVMCreateMessage(c"custom llvm msg".as_ptr());
        assert_eq!(consume_llvm_error_message(msg), "custom llvm msg");

        let err_res =
            check_emit_buffer_result(1, core::ptr::null_mut(), core::ptr::null_mut(), "t");
        assert!(matches!(err_res, Err(CoblangError::CodegenTarget { .. })));

        let empty_buf =
            LLVMCreateMemoryBufferWithMemoryRangeCopy(c"".as_ptr(), 0, c"empty".as_ptr());
        let empty_vec = check_emit_buffer_result(0, core::ptr::null_mut(), empty_buf, "t")?;
        assert_eq!(empty_vec.len(), 0);

        let ctx = coblang_mlir_ffi::llvm_c::core::LLVMContextCreate();
        let m = coblang_mlir_ffi::llvm_c::core::LLVMModuleCreateWithNameInContext(
            c"anon_test".as_ptr(),
            ctx,
        );
        let i8_ty = coblang_mlir_ffi::llvm_c::core::LLVMInt8TypeInContext(ctx);
        let anon_g = coblang_mlir_ffi::llvm_c::core::LLVMAddGlobal(m, i8_ty, c"".as_ptr());
        coblang_mlir_ffi::llvm_c::core::LLVMSetInitializer(
            anon_g,
            coblang_mlir_ffi::llvm_c::core::LLVMConstInt(i8_ty, 0, 0),
        );
        maybe_internalize_value(anon_g);
        coblang_mlir_ffi::llvm_c::core::LLVMDisposeModule(m);
        coblang_mlir_ffi::llvm_c::core::LLVMContextDispose(ctx);
    }
    Ok(())
}

/// Compiles, links, and executes a shared module (`-m`) + standalone executable (`-x`), plus linker error cases.
///
/// # Arguments
///
/// * `dir` - Temporary working directory.
/// * `rt_dir` - Directory containing compiled `libcoblang_rt`.
///
/// # Errors
///
/// Returns `CoblangError::LinkerInvocation` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[cfg(not(windows))]
fn link_and_run_native_artifacts(dir: &std::path::Path, rt_dir: &std::path::Path) -> Result<()> {
    let triple = host_default_target_triple();

    // 1. Build shared module `submod.so`.
    let mod_src = "IDENTIFICATION DIVISION.
PROGRAM-ID. SUBMOD.
PROCEDURE DIVISION.
MOVE 7 TO RETURN-CODE.
EXIT PROGRAM.
";
    let mod_llvm = compile_cobol_to_llvm_mod(mod_src, MainEntryMode::OmitMain)?;
    let mod_obj = emit_target_object(&mod_llvm, &triple, OptimizationLevel::O1)?;
    let mod_o_path = dir.join("submod.o");
    let mod_so_path = dir.join("submod.so");
    fs::write(&mod_o_path, mod_obj.as_bytes())?;

    let mod_spec = LinkerInvocationSpec {
        linker_bin: String::from("cc"),
        kind: LinkArtifactKind::SharedModule,
        object_inputs: vec![mod_o_path],
        output_path: mod_so_path.clone(),
        runtime_lib_dir: rt_dir.to_path_buf(),
        extra_lib_dirs: vec![dir.to_path_buf()],
        extra_libs: vec![String::from("m")],
    };
    invoke_system_linker(&mod_spec)?;
    assert!(mod_so_path.is_file());

    // 2. Build executable `mainprog` calling `"SUBMOD"` dynamically and printing `"OK"`.
    let exe_src = "IDENTIFICATION DIVISION.
PROGRAM-ID. MAINPROG.
PROCEDURE DIVISION.
CALL 'SUBMOD'.
DISPLAY 'OK'.
STOP RUN.
";
    let exe_llvm = compile_cobol_to_llvm_mod(exe_src, MainEntryMode::EmitMain)?;
    let exe_obj = emit_target_object(&exe_llvm, &triple, OptimizationLevel::O2)?;
    let exe_o_path = dir.join("mainprog.o");
    let exe_bin_path = dir.join("mainprog");
    fs::write(&exe_o_path, exe_obj.as_bytes())?;

    let exe_spec = LinkerInvocationSpec {
        linker_bin: String::from("cc"),
        kind: LinkArtifactKind::Executable,
        object_inputs: vec![exe_o_path],
        output_path: exe_bin_path.clone(),
        runtime_lib_dir: rt_dir.to_path_buf(),
        extra_lib_dirs: Vec::new(),
        extra_libs: Vec::new(),
    };
    invoke_system_linker(&exe_spec)?;

    let run_out = Command::new(&exe_bin_path).current_dir(dir).output()?;
    assert_eq!(run_out.status.code(), Some(7));
    assert_eq!(run_out.stdout, [b'O', b'K', 0x0A]);

    // 3. Missing linker binary + failing linker exit code branches.
    let bad_bin = LinkerInvocationSpec {
        linker_bin: String::from("/definitely/missing/linker-xyz"),
        ..exe_spec.clone()
    };
    assert!(matches!(
        invoke_system_linker(&bad_bin),
        Err(CoblangError::LinkerInvocation {
            exit_code: coblang_common::ProcessExitStatus::Unavailable,
            ..
        })
    ));

    let bad_obj = dir.join("invalid.o");
    fs::write(&bad_obj, b"not an object file")?;
    let bad_link = LinkerInvocationSpec {
        object_inputs: vec![bad_obj],
        output_path: dir.join("fail.bin"),
        ..exe_spec
    };
    assert!(matches!(
        invoke_system_linker(&bad_link),
        Err(CoblangError::LinkerInvocation {
            exit_code: coblang_common::ProcessExitStatus::Code(_),
            ..
        })
    ));
    Ok(())
}

/// Compiles, links, and executes a shared module (`.dll`) + standalone executable (`.exe`) on Windows MSVC,
/// plus both `invoke_msvc_linker` and `invoke_system_linker` success/error branches.
///
/// # Arguments
///
/// * `dir` - Temporary working directory.
/// * `rt_dir` - Directory containing compiled `coblang_rt.dll` and `coblang_rt.dll.lib`.
///
/// # Errors
///
/// Returns `CoblangError` if compilation, MSVC linker discovery, linking, or execution fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[cfg(windows)]
fn link_and_run_native_artifacts(dir: &std::path::Path, rt_dir: &std::path::Path) -> Result<()> {
    use coblang_codegen::{
        HostMsvcFsProbe, MsvcLinkerSpec, discover_msvc_environment, invoke_msvc_linker,
    };
    use coblang_common::{RuntimeLinkStrategy, StackReserveBytes, TargetArch};

    let triple = host_default_target_triple();
    let arch = TargetArch::from_target_triple(&triple);
    let msvc = discover_msvc_environment(
        arch,
        true,
        &|k| std::env::var(k).ok(),
        &HostMsvcFsProbe::default(),
    )?;
    let lib_dirs = msvc.all_lib_dirs();

    let mod_src = "IDENTIFICATION DIVISION.
PROGRAM-ID. SUBMOD.
PROCEDURE DIVISION.
MOVE 7 TO RETURN-CODE.
EXIT PROGRAM.
";
    let mod_llvm = compile_cobol_to_llvm_mod(mod_src, MainEntryMode::OmitMain)?;
    let mod_obj = emit_target_object(&mod_llvm, &triple, OptimizationLevel::O1)?;
    let mod_o_path = dir.join("submod.obj");
    let mod_dll_path = dir.join("submod.dll");
    fs::write(&mod_o_path, mod_obj.as_bytes())?;

    let mod_spec = MsvcLinkerSpec {
        flavor: msvc.linker_flavor,
        linker_bin: msvc.linker_path.display().to_string(),
        arch,
        kind: LinkArtifactKind::SharedModule,
        object_inputs: vec![mod_o_path],
        output_path: mod_dll_path.clone(),
        runtime_lib_dir: rt_dir.to_path_buf(),
        extra_lib_dirs: lib_dirs,
        extra_libs: Vec::new(),
        runtime_strategy: RuntimeLinkStrategy::DynamicRuntime,
        debug_pdb_path: None,
        opt_level: OptimizationLevel::O1,
        stack_reserve: StackReserveBytes::DEFAULT_8_MIB,
        exported_symbols: Vec::new(),
    };
    invoke_msvc_linker(&mod_spec)?;
    assert!(mod_dll_path.is_file());

    let exe_src = "IDENTIFICATION DIVISION.
PROGRAM-ID. MAINPROG.
PROCEDURE DIVISION.
CALL 'SUBMOD'.
DISPLAY 'OK'.
STOP RUN.
";
    let exe_llvm = compile_cobol_to_llvm_mod(exe_src, MainEntryMode::EmitMain)?;
    let exe_obj = emit_target_object(&exe_llvm, &triple, OptimizationLevel::O2)?;
    let exe_o_path = dir.join("mainprog.obj");
    let exe_bin_path = dir.join("mainprog.exe");
    fs::write(&exe_o_path, exe_obj.as_bytes())?;

    let exe_spec = MsvcLinkerSpec {
        kind: LinkArtifactKind::Executable,
        object_inputs: vec![exe_o_path],
        output_path: exe_bin_path.clone(),
        opt_level: OptimizationLevel::O2,
        ..mod_spec
    };
    invoke_msvc_linker(&exe_spec)?;

    let path_env = std::env::var("PATH").map_or_else(
        |_| rt_dir.display().to_string(),
        |p| format!("{};{p}", rt_dir.display()),
    );
    let run_out = Command::new(&exe_bin_path)
        .current_dir(dir)
        .env("PATH", path_env)
        .output()?;
    assert_eq!(run_out.status.code(), Some(7));
    assert_eq!(run_out.stdout, [b'O', b'K', 0x0A]);
    verify_system_linker_on_windows(dir, rt_dir)
}

/// Exercises `LinkerInvocationSpec` / `invoke_system_linker` success, missing-binary, and non-zero exit branches on Windows.
///
/// # Arguments
///
/// * `dir` - Temporary working directory.
/// * `rt_dir` - Runtime library directory.
///
/// # Errors
///
/// Returns `CoblangError` if script file creation or expected success linker invocations fail.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[cfg(windows)]
fn verify_system_linker_on_windows(dir: &std::path::Path, rt_dir: &std::path::Path) -> Result<()> {
    let sys_ok = dir.join("sys_ok.cmd");
    let sys_fail = dir.join("sys_fail.cmd");
    fs::write(&sys_ok, b"@exit /b 0\r\n")?;
    fs::write(&sys_fail, b"@exit /b 1\r\n")?;
    let sys_base = LinkerInvocationSpec {
        linker_bin: sys_ok.display().to_string(),
        kind: LinkArtifactKind::SharedModule,
        object_inputs: vec![dir.join("in.obj")],
        output_path: dir.join("sys_ok.tmp"),
        runtime_lib_dir: rt_dir.to_path_buf(),
        extra_lib_dirs: vec![dir.to_path_buf()],
        extra_libs: vec![String::from("m")],
    };
    invoke_system_linker(&sys_base)?;
    invoke_system_linker(&LinkerInvocationSpec {
        kind: LinkArtifactKind::Executable,
        extra_lib_dirs: Vec::new(),
        extra_libs: Vec::new(),
        ..sys_base.clone()
    })?;
    assert!(matches!(
        invoke_system_linker(&LinkerInvocationSpec {
            linker_bin: String::from("C:/definitely/missing/linker-xyz.exe"),
            ..sys_base.clone()
        }),
        Err(CoblangError::LinkerInvocation {
            exit_code: coblang_common::ProcessExitStatus::Unavailable,
            ..
        })
    ));
    assert!(matches!(
        invoke_system_linker(&LinkerInvocationSpec {
            linker_bin: sys_fail.display().to_string(),
            ..sys_base
        }),
        Err(CoblangError::LinkerInvocation {
            exit_code: coblang_common::ProcessExitStatus::Code(_),
            ..
        })
    ));
    Ok(())
}

/// Lowers free-form COBOL `src` into `(SourceMap, SymbolInterner, ResolvedHirModule)`.
///
/// # Arguments
///
/// * `src` - Free-form COBOL source text.
///
/// # Errors
///
/// Returns `Err(SymbolInterner, coblang_hir::ResolvedHirModule))` when validation, decoding, or execution fails.
fn lower_cobol_hir(
    src: &str,
) -> Result<(SourceMap, SymbolInterner, coblang_hir::ResolvedHirModule)> {
    let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let _prev = dcfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::EntryStatement,
        coblang_diag::FeatureDisposition::Ok,
    );
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let pp = preprocess_source_file(
        "dwarf_test.cob",
        std::path::Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let group = parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&group, &dcfg, &mut interner, &mut sink)?;
    Ok((sm, interner, hir))
}

/// Multi-unit COBOL source exercising UDFs, OO classes, nested programs, and all storage sections for DWARF tests.
const RICH_DWARF_COBOL: &str = "
IDENTIFICATION DIVISION.
FUNCTION-ID. DBL-FN.
DATA DIVISION.
LINKAGE SECTION.
01 LK-IN PIC 9(4) COMP-5.
01 LK-OUT PIC 9(4) COMP-5.
PROCEDURE DIVISION USING LK-IN RETURNING LK-OUT.
    MOVE LK-IN TO LK-OUT.
    GOBACK.
END FUNCTION DBL-FN.

IDENTIFICATION DIVISION.
CLASS-ID. DEMO-CLS.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
OBJECT.
PROCEDURE DIVISION.
METHOD-ID. PING-M.
PROCEDURE DIVISION.
    EXIT METHOD.
END METHOD PING-M.
END OBJECT.
END CLASS DEMO-CLS.

IDENTIFICATION DIVISION.
PROGRAM-ID. MAIN-DBG.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-GRP.
   05 WS-ALPHA PIC X(6) VALUE 'HELLO '.
   05 FILLER PIC X(2) VALUE '!!'.
   05 WS-DEC PIC S9(5)V99 COMP-3 VALUE -12.34.
01 WS-UBIN PIC 9(4) COMP-5 VALUE 9.
01 WS-FLT COMP-2 VALUE 1.5.
01 WS-PTR USAGE POINTER.
01 WS-IDX USAGE INDEX.
LOCAL-STORAGE SECTION.
01 LS-GRP.
   05 LS-A PIC S9(4) COMP-5 VALUE -3.
   05 LS-B PIC X(4) VALUE 'ABCD'.
LINKAGE SECTION.
01 LK-BUF PIC X(4).
PROCEDURE DIVISION.
P-START.
    PERFORM P-WORK.
    STOP RUN.
P-WORK.
    DISPLAY WS-ALPHA.

IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-DBG.
PROCEDURE DIVISION.
    EXIT PROGRAM.
END PROGRAM SUB-DBG.
END PROGRAM MAIN-DBG.

IDENTIFICATION DIVISION.
PROGRAM-ID. AUX-DBG.
PROCEDURE DIVISION.
    STOP RUN.
IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-DBG.
PROCEDURE DIVISION.
    EXIT PROGRAM.
END PROGRAM SUB-DBG.
END PROGRAM AUX-DBG.
";

/// Appends duplicate/missing/declaration symbol entries to `cu_spec` to exercise all FFI guard branches.
///
/// # Arguments
///
/// * `cu_spec` - Mutable [`coblang_codegen::DwarfCompileUnitSpec`].
fn augment_spec_with_guard_entries(cu_spec: &mut coblang_codegen::DwarfCompileUnitSpec) {
    use coblang_codegen::debug_info::{
        DwarfDataTypeKind, DwarfGlobalVarSpec, DwarfLocalVarSpec, DwarfSubprogramSpec,
    };
    if let Some(first_g) = cu_spec.global_variables.first().cloned() {
        cu_spec.global_variables.push(DwarfGlobalVarSpec {
            name: String::from("RAW-GROUP-FALLBACK"),
            byte_offset: 0,
            type_kind: DwarfDataTypeKind::Group,
            type_tree: None,
            ..first_g.clone()
        });
        cu_spec.global_variables.push(DwarfGlobalVarSpec {
            name: String::from("DUP-ROOT"),
            byte_offset: 0,
            ..first_g
        });
    }
    cu_spec.global_variables.push(DwarfGlobalVarSpec {
        name: String::from("MISSING-GLOB"),
        global_symbol: String::from("__definitely_missing_global"),
        line: 1,
        byte_offset: 0,
        byte_size: 4,
        type_kind: DwarfDataTypeKind::UnsignedInteger,
        type_tree: None,
    });
    for (nm, lnk) in [
        ("MISSING-FN", "__definitely_missing_fn"),
        ("EXT-DECL-FN", "coblang_rt_init"),
    ] {
        cu_spec.subprograms.push(DwarfSubprogramSpec {
            name: String::from(nm),
            linkage_name: String::from(lnk),
            line: 1,
            is_local_to_unit: false,
            local_variables: Vec::new(),
        });
    }
    if let Some(first_sp) = cu_spec.subprograms.first_mut() {
        first_sp.local_variables.push(DwarfLocalVarSpec {
            name: String::from("MISSING-BACKING-LOCAL"),
            storage_symbol: String::from("__definitely_missing_local_backing"),
            line: 1,
            byte_offset: 0,
            byte_size: 4,
            type_kind: DwarfDataTypeKind::SignedInteger,
            type_tree: None,
        });
    }
}

/// Mock [`coblang_codegen::MsvcFsProbe`] backed by deterministic file/directory sets for cross-platform SDK tests.
struct MockMsvcProbe {
    /// Simulated existing file paths.
    files: std::collections::BTreeSet<PathBuf>,
    /// Simulated existing directory paths.
    dirs: std::collections::BTreeSet<PathBuf>,
    /// Simulated directory child listings.
    listings: std::collections::BTreeMap<PathBuf, Vec<String>>,
    /// Simulated `vswhere.exe` installation path.
    vswhere_root: Option<PathBuf>,
}

impl coblang_codegen::MsvcFsProbe for MockMsvcProbe {
    /// Checks simulated file existence.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate file path.
    fn is_file(&self, path: &std::path::Path) -> bool {
        self.files.contains(path)
    }

    /// Checks simulated directory existence.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate directory path.
    fn is_dir(&self, path: &std::path::Path) -> bool {
        self.dirs.contains(path)
    }

    /// Returns simulated directory entries.
    ///
    /// # Arguments
    ///
    /// * `dir` - Directory path to list.
    fn list_dir_names(&self, dir: &std::path::Path) -> Vec<String> {
        self.listings.get(dir).cloned().unwrap_or_default()
    }

    /// Returns simulated `vswhere` installation root.
    fn query_vswhere_install_path(&self) -> Option<PathBuf> {
        self.vswhere_root.clone()
    }
}

/// Returns `(ok_linker_bin, fail_linker_bin)` commands for `invoke_msvc_linker` tests on the active host OS.
///
/// # Arguments
///
/// * `dir` - Temporary directory for Windows `.cmd` scripts.
///
/// # Errors
///
/// Propagates temporary script or directory metadata I/O errors.
fn prepare_mock_msvc_linker_bins(dir: &std::path::Path) -> Result<(String, String)> {
    #[cfg(windows)]
    {
        let ok_cmd = dir.join("ok_link.cmd");
        let fail_cmd = dir.join("fail_link.cmd");
        fs::write(&ok_cmd, b"@exit /b 0\r\n")?;
        fs::write(&fail_cmd, b"@echo LNK2019>&2\r\n@exit /b 1\r\n")?;
        Ok((ok_cmd.display().to_string(), fail_cmd.display().to_string()))
    }
    #[cfg(not(windows))]
    {
        let _ignored = fs::metadata(dir)?;
        Ok((
            String::from("/usr/bin/true"),
            String::from("/usr/bin/false"),
        ))
    }
}

/// Verifies `format_combined_command_error` across stderr-only, stdout-only, and combined outputs.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_combined_command_error_cases() {
    use coblang_codegen::format_combined_command_error;

    assert_eq!(format_combined_command_error(b"", b"err-only"), "err-only");
    assert_eq!(
        format_combined_command_error(b"out-only", b"  "),
        "out-only"
    );
    assert_eq!(
        format_combined_command_error(b"LNK2019\n", b"fatal\n"),
        "LNK2019\nfatal"
    );
}

/// Appends one 18-byte COFF symbol record to `buf`.
///
/// # Arguments
///
/// * `buf` - Mutable COFF buffer receiving the 18-byte symbol entry.
/// * `name` - Raw 8-byte COFF symbol name or `[0, 0, 0, 0, off..]` string-table pointer.
/// * `section` - 1-based COFF section index (`0` = undefined).
/// * `sym_type` - COFF symbol `Type` (`0x0020` = function).
/// * `storage_class` - COFF `StorageClass` (`2` = external).
/// * `num_aux` - Number of trailing 18-byte auxiliary records.
fn push_coff_sym(
    buf: &mut Vec<u8>,
    name: [u8; 8],
    section: i16,
    sym_type: u16,
    storage_class: u8,
    num_aux: u8,
) {
    buf.extend_from_slice(&name);
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&section.to_le_bytes());
    buf.extend_from_slice(&sym_type.to_le_bytes());
    buf.push(storage_class);
    buf.push(num_aux);
}

/// COBOL source exercising hierarchical `01..49` structs, `REDEFINES` unions, `66 RENAMES`,
/// 1-based `OCCURS` / `ODO` arrays, Level-88 conditions, and every scaled decimal & string flavor (`Phase G3`).
const HIERARCHICAL_PHASE_G3_COBOL: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. G3-DBG.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-CNT PIC 9(4) COMP-5 VALUE 2.
01 CUST-RECORD.
   88 REC-BLANK VALUE SPACES.
   05 CUST-ID PIC X(6) VALUE 'C00001'.
      88 CUST-ACTIVE VALUE 'C00001' THRU 'C99999'.
   05 CUST-RAW PIC X(4) VALUE '1234'.
   05 CUST-NUM REDEFINES CUST-RAW PIC 9(4).
   05 CUST-ADDR.
      10 CITY-NAME PIC A(8) VALUE 'WELLINGT'.
      10 POST-EDIT PIC XX/XX.
   05 ACCT-BALANCE PIC S9(9)V99 COMP-3 VALUE -123.45.
      88 BAL-ZERO VALUE 0.
   05 ACCT-COMP6 PIC 9(5) COMP-6 VALUE 42.
   05 ACCT-P-SCALE PIC S9(4)PP COMP-3 VALUE 100.
   05 Z-LEAD PIC S9(4)V9 SIGN IS LEADING.
   05 Z-SEP-TRAIL PIC S9(4)V9 SIGN IS TRAILING SEPARATE.
   05 Z-SEP-LEAD PIC S9(4)V9 SIGN IS LEADING SEPARATE.
   05 NUM-ED PIC $$$,$$9.99CR.
   05 FIXED-TAGS PIC X(3) OCCURS 3 TIMES.
   05 ODO-ITEMS PIC X(2) OCCURS 1 TO 4 TIMES DEPENDING ON WS-CNT.
66 CUST-HEADER RENAMES CUST-ID THRU CUST-RAW.
01 OTHER-GROUP.
   05 OTHER-FLD PIC X(4) VALUE 'OTHR'.
01 ROOT-ANCHOR PIC X(8) VALUE 'ROOTVIEW'.
01 ROOT-ALT REDEFINES ROOT-ANCHOR PIC 9(8).
01 WS-NAT PIC N(4) USAGE NATIONAL.
   88 NAT-A VALUE N'ABCD'.
01 WS-NAT-ED PIC NN/NN USAGE NATIONAL.
01 WS-UTF8 PIC U(6) VALUE U'UTF8OK'.
   88 UTF8-OK VALUE U'UTF8OK'.
01 WS-DFP USAGE FLOAT-DECIMAL-16.
   88 DFP-ONE VALUE 1.5E0.
LOCAL-STORAGE SECTION.
01 LS-REC.
   05 LS-ITEM PIC S9(5)V99 COMP-3 VALUE 1.25.
PROCEDURE DIVISION.
    DISPLAY CUST-ID.
    STOP RUN 0.
";

/// Constructs the Phase G3 [`coblang_codegen::DwarfCompileUnitSpec`] fixture.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_cobol_hir`, `intern` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn build_g3_hierarchical_cu_spec() -> Result<coblang_codegen::DwarfCompileUnitSpec> {
    use coblang_codegen::debug_info::{DebugTypeTree, build_dwarf_compile_unit_spec};
    use coblang_common::{ByteLength, ByteOffset, DataItemId, SourceSpan};
    use coblang_hir::{HirCondition88, HirConstValue, HirOccursDim};

    let (sm, mut interner, mut resolved) = lower_cobol_hir(HIERARCHICAL_PHASE_G3_COBOL)?;
    let flt_sym = interner.intern("1.5")?;
    let c88_utf = interner.intern("COND-UTF8-BYTES")?;
    let c88_flt = interner.intern("COND-FLOAT-LIT")?;
    if let Some(prog) = resolved.0.programs.first_mut() {
        let sp = SourceSpan::new(
            coblang_common::FileId::new(1),
            ByteOffset::ZERO,
            ByteLength::new(1),
            coblang_common::ExpansionId::ROOT,
        );
        if let Some(other_it) = prog.data_items.iter_mut().find(|it| {
            it.name
                .and_then(|s| interner.resolve_original(s).ok())
                .is_some_and(|n| n == "OTHER-FLD")
        }) {
            let oid = other_it.id;
            other_it.dimensions.push(HirOccursDim {
                min: 0,
                max: u32::MAX,
                element_byte_stride: 4,
                depending_on: None,
                keys: Vec::new(),
                indexed_by: Vec::new(),
            });
            for (nm, val) in [
                (c88_utf, HirConstValue::Utf8Bytes(b"UTF8".to_vec())),
                (c88_flt, HirConstValue::Float(flt_sym)),
            ] {
                prog.conditions_88.push(HirCondition88 {
                    name: nm,
                    parent_item: oid,
                    ranges: vec![(val, None)],
                    false_value: None,
                    span: sp,
                });
            }
        }
        if let Some(sample) = prog.data_items.first().cloned() {
            let mut extra = sample;
            extra.id = DataItemId::new(88_888);
            extra.parent = Some(DataItemId::new(1));
            prog.data_items.push(extra);
        }
    }

    let cu_spec = build_dwarf_compile_unit_spec(
        &resolved.0,
        &sm,
        &interner,
        std::path::Path::new("/workspace/g3_dbg.cob"),
        OptimizationLevel::O1,
    );
    assert!(cu_spec.global_variables.iter().any(|g| {
        g.name == "CUST-RECORD" && matches!(g.type_tree, Some(DebugTypeTree::GroupStruct { .. }))
    }));
    assert!(cu_spec.global_variables.iter().any(|g| {
        g.name == "ROOT-ANCHOR" && matches!(g.type_tree, Some(DebugTypeTree::RedefinesUnion { .. }))
    }));
    Ok(cu_spec)
}

/// Verifies `.ll`, `.s`, `.o` emission, `OptimizationLevel` mapping, and `llvm_bridge` error guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn llvm_bridge_ir_asm_object_and_error_guards() -> Result<()> {
    assert_eq!(
        map_codegen_opt_level(OptimizationLevel::O0),
        LLVMCodeGenOptLevel::LLVMCodeGenLevelNone
    );
    assert_eq!(
        map_codegen_opt_level(OptimizationLevel::O1),
        LLVMCodeGenOptLevel::LLVMCodeGenLevelLess
    );
    assert_eq!(
        map_codegen_opt_level(OptimizationLevel::O2),
        LLVMCodeGenOptLevel::LLVMCodeGenLevelDefault
    );
    assert_eq!(
        map_codegen_opt_level(OptimizationLevel::Os),
        LLVMCodeGenOptLevel::LLVMCodeGenLevelDefault
    );
    assert_eq!(
        map_codegen_opt_level(OptimizationLevel::O3),
        LLVMCodeGenOptLevel::LLVMCodeGenLevelAggressive
    );
    assert_eq!(
        select_baseline_cpu_for_triple("arm64-apple-darwin24.0.0"),
        c"apple-m1"
    );
    assert_eq!(
        select_baseline_cpu_for_triple("aarch64-apple-darwin"),
        c"apple-m1"
    );
    assert_eq!(
        select_baseline_cpu_for_triple("x86_64-unknown-linux-gnu"),
        c"generic"
    );

    assert!(is_module_private_helper_symbol(b"__cobol_proc_m11_mk_0_0"));
    assert!(is_module_private_helper_symbol(b"__coblang_idx_scratch"));
    assert!(is_module_private_helper_symbol(b"__coblang_m20_oo_guard"));
    assert!(is_module_private_helper_symbol(b"__coblang_rc_0"));
    assert!(is_module_private_helper_symbol(b"__coblang_const_0"));
    assert!(is_module_private_helper_symbol(b"__coblang_call_name_0"));
    assert!(is_module_private_helper_symbol(b"__coblang_m20_scratch_0"));
    assert!(!is_module_private_helper_symbol(b"main"));
    assert!(!is_module_private_helper_symbol(b"__coblang_prog_MAIN"));
    assert!(!is_module_private_helper_symbol(b"__coblang_cancel_MAIN"));
    assert!(!is_module_private_helper_symbol(b"__coblang_primary_MAIN"));

    let src = "IDENTIFICATION DIVISION.
PROGRAM-ID. CG1.
PROCEDURE DIVISION.
DISPLAY 'HELLO-CG'.
STOP RUN 0.
";
    let llvm_mod = compile_cobol_to_llvm_mod(src, MainEntryMode::EmitMain)?;

    let ll = emit_llvm_ir_text(&llvm_mod);
    assert!(ll.contains("@main"));

    let triple = host_default_target_triple();
    assert_ne!(triple, "");

    let asm = emit_target_assembly(&llvm_mod, &triple, OptimizationLevel::O1)?;
    assert_ne!(asm, "");
    assert!(!asm.contains(".prefalign"));

    // Cross-target x86_64 ELF assembly emission must never leak LLVM 23 `.prefalign` directives.
    let x86_asm =
        emit_target_assembly(&llvm_mod, "x86_64-unknown-linux-gnu", OptimizationLevel::O0)?;
    assert!(!x86_asm.contains(".prefalign"));

    // Unit-test every branch of `normalize_target_assembly_for_gnu_as`.
    assert_eq!(
        normalize_target_assembly_for_gnu_as("\t.text\n\t.p2align\t4\n"),
        "\t.text\n\t.p2align\t4\n"
    );
    assert_eq!(
        normalize_target_assembly_for_gnu_as(
            "\t.text\n\t.prefalign\t4, .Lfunc_end0, nop\n.prefalign_sym:\n\t.prefalign , nop\n\t.prefalign 5, .Lend, 0x90"
        ),
        "\t.text\n\t.p2align\t4\n.prefalign_sym:\n\t.prefalign , nop\n\t.p2align\t5"
    );
    assert_eq!(
        normalize_target_assembly_for_gnu_as(
            "\t.attribute\t4, 16\n\t.attribute\t5, \"rv64i2p1_m2p0_a2p1_f2p2_d2p2_c2p0_zicsr2p0_zmmul1p0_zaamo1p0_zalrsc1p0_zca1p0_zcd1p0\"\n\t.text\n"
        ),
        "\t.attribute\t4, 16\n\t.attribute\t5, \"rv64i2p1_m2p0_a2p1_f2p2_d2p2_c2p0_zicsr2p0_zmmul1p0\"\n\t.text\n"
    );

    let obj = emit_target_object(&llvm_mod, &triple, OptimizationLevel::O2)?;
    assert_eq!(obj.target_triple(), triple);
    assert_ne!(obj.as_bytes(), []);
    assert_ne!(obj.into_bytes(), [] as [u8; 0]);

    // Invalid target triple and interior NUL target triple errors.
    assert!(matches!(
        emit_target_assembly(&llvm_mod, "bogus-unknown-triple-xyz", OptimizationLevel::O0),
        Err(CoblangError::CodegenTarget { .. })
    ));
    assert!(matches!(
        emit_target_object(&llvm_mod, "bad\0triple", OptimizationLevel::O0),
        Err(CoblangError::CodegenTarget { .. })
    ));

    // Negative `translate_raw_mlir_op`: unlowered `cobol.program` cannot be translated to LLVM IR.
    test_unlowered_mlir_translation_rejection(src)?;
    test_low_level_buffer_and_message_helpers()
}

/// Verifies `linker.rs` path resolution, runtime locator, executable/module linking, and error branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn linker_executable_shared_module_and_error_paths() -> Result<()> {
    let dir = make_temp_dir()?;

    // Path resolution: default ext, explicit relative file, explicit directory, explicit absolute file.
    assert_eq!(
        resolve_output_path(&dir, std::path::Path::new("sub/prog.cob"), None, ""),
        dir.join("prog")
    );
    assert_eq!(
        resolve_output_path(&dir, std::path::Path::new("prog.cob"), None, "so"),
        dir.join("prog.so")
    );
    assert_eq!(
        resolve_output_path(&dir, std::path::Path::new("prog.cob"), Some("."), "so"),
        dir.join(".").join("prog.so")
    );
    let abs_out = dir.join("custom.bin");
    assert_eq!(
        resolve_output_path(&dir, std::path::Path::new("prog.cob"), abs_out.to_str(), ""),
        abs_out
    );
    assert_eq!(
        resolve_output_path(
            &dir,
            std::path::Path::new("rel_out.bin"),
            Some("rel_out.bin"),
            ""
        ),
        dir.join("rel_out.bin")
    );

    // Runtime locator failure vs directory-named-like-lib vs override hit vs current_exe hit.
    assert!(!has_runtime_lib(&dir));
    let dir_named_lib = dir.join("not_a_file");
    fs::create_dir_all(dir_named_lib.join("libcoblang_rt.a"))?;
    assert!(matches!(
        locate_runtime_lib_dir(Some(&dir_named_lib), None, &[]),
        Err(CoblangError::LinkerInvocation { .. })
    ));

    let fake_rt_dir = dir.join("fakert");
    fs::create_dir_all(&fake_rt_dir)?;
    fs::write(fake_rt_dir.join("libcoblang_rt.a"), b"stub")?;
    assert_eq!(
        locate_runtime_lib_dir(Some(&fake_rt_dir), None, &[])?,
        fake_rt_dir
    );

    let dist_prefix = dir.join("distpkg");
    fs::create_dir_all(dist_prefix.join("bin"))?;
    fs::create_dir_all(dist_prefix.join("lib"))?;
    fs::write(dist_prefix.join("lib/libcoblang_rt.a"), b"stub")?;
    assert_eq!(
        locate_runtime_lib_dir(None, Some(&dist_prefix.join("bin/coblang")), &[])?,
        dist_prefix.join("lib")
    );

    let exe_path = std::env::current_exe()?;
    let real_rt_dir = locate_runtime_lib_dir(None, Some(&exe_path), &[])?;

    link_and_run_native_artifacts(&dir, &real_rt_dir)?;

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exhaustively verifies DWARF debug info spec synthesis and LLVM IR/object emission across
/// programs, UDFs, OO classes, nested units, and all COBOL data categories.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn dwarf_debug_info_emission_and_hir_type_coverage() -> Result<()> {
    use coblang_codegen::debug_info::{
        DwarfDataTypeKind, build_dwarf_compile_unit_spec, classify_hir_dwarf_type,
        emit_dwarf_debug_info,
    };
    use coblang_common::{ByteLength, ByteOffset, DataItemId, SymbolId};
    use coblang_hir::HirType;

    let (sm, mut interner, mut resolved) = lower_cobol_hir(RICH_DWARF_COBOL)?;
    let filler_sym = interner.intern("FILLER")?;
    if let Some(first_prog) = resolved.0.programs.first_mut() {
        let synthetic_span = coblang_common::SourceSpan::new(
            coblang_common::FileId::new(999),
            ByteOffset::ZERO,
            ByteLength::new(1),
            coblang_common::ExpansionId::ROOT,
        );
        first_prog.span = synthetic_span;
        if let Some(base_item) = first_prog.data_items.first().cloned() {
            for (id_raw, sym_opt, ty) in [
                (9999, Some(SymbolId::new(99999)), HirType::Index),
                (9998, Some(filler_sym), HirType::Pointer),
                (9997, Some(first_prog.name), HirType::ProgramPointer),
            ] {
                let mut clone_it = base_item.clone();
                clone_it.id = DataItemId::new(id_raw);
                clone_it.name = sym_opt;
                clone_it.ty = ty;
                clone_it.span = synthetic_span;
                first_prog.data_items.push(clone_it);
            }
        }
    }
    assert_eq!(
        classify_hir_dwarf_type(&HirType::ObjectRef { class_sym: None }),
        DwarfDataTypeKind::Pointer
    );

    let mut cu_spec = build_dwarf_compile_unit_spec(
        &resolved.0,
        &sm,
        &interner,
        std::path::Path::new(""),
        OptimizationLevel::O0,
    );
    assert_eq!(cu_spec.source_filename, "stdin.cob");
    assert_eq!(
        cu_spec.producer,
        active_llvm_toolchain_version().dwarf_producer()
    );
    augment_spec_with_guard_entries(&mut cu_spec);

    let (sm_clean, int_clean, clean_hir) = lower_cobol_hir(RICH_DWARF_COBOL)?;
    let mlir_ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&mlir_ctx, &clean_hir, &sm_clean, &int_clean)?;
    let lowered = lower_cobol_to_llvm_mlir(
        &mlir_ctx,
        &verified,
        OptimizationLevel::O1,
        MainEntryMode::EmitMain,
    )?;
    let llvm_mod = translate_to_llvm_module(&lowered)?;
    emit_dwarf_debug_info(&llvm_mod, &cu_spec)?;
    emit_dwarf_debug_info(&llvm_mod, &cu_spec)?;

    let ir_txt = emit_llvm_ir_text(&llvm_mod);
    assert!(ir_txt.contains("!DICompileUnit("));
    assert!(ir_txt.contains("!DISubprogram("));
    assert!(ir_txt.contains("!DILocalVariable("));
    assert!(ir_txt.contains("!DIGlobalVariableExpression("));
    let obj = emit_target_object(
        &llvm_mod,
        &host_default_target_triple(),
        OptimizationLevel::O1,
    )?;
    assert_ne!(obj.as_bytes().len(), 0);
    Ok(())
}

/// Verifies DWARF module-flag bootstrap, external global declaration handling, `USAGE BIT` fallback,
/// and `LLVMVerifyModule` error propagation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn dwarf_debug_info_synthetic_module_and_verifier_guards() -> Result<()> {
    use coblang_codegen::debug_info::{
        DwarfDataTypeKind, DwarfGlobalVarSpec, build_dwarf_compile_unit_spec,
        emit_dwarf_debug_info, new_synthetic_dwarf_test_module,
    };

    let (df_sm, df_int, df_hir) = lower_cobol_hir(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. DFP.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 WS-DF USAGE FLOAT-DECIMAL-16.\nPROCEDURE DIVISION.\nSTOP RUN.\n",
    )?;
    assert_eq!(df_hir.0.programs.len(), 1);
    let df_spec = build_dwarf_compile_unit_spec(
        &df_hir.0,
        &df_sm,
        &df_int,
        std::path::Path::new("df.cob"),
        OptimizationLevel::O0,
    );
    assert_eq!(df_spec.subprograms.len(), 1);

    let (sm_bit, mut int_bit, bit_hir) = lower_cobol_hir(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. BITP.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 B PIC 1 USAGE BIT.\nPROCEDURE DIVISION.\nSTOP RUN.\n",
    )?;
    let bad_float_sym = int_bit.intern("NOT_A_VALID_FLOAT")?;
    let mut bad_val_hir = bit_hir.0.clone();
    if let Some(p0) = bad_val_hir.programs.first_mut()
        && let Some(it0) = p0
            .data_items
            .iter_mut()
            .find(|it| matches!(it.ty, coblang_hir::HirType::Bit { .. }))
    {
        it0.initial_value = Some(coblang_hir::HirConstValue::Float(bad_float_sym));
    }
    let bad_val_spec = build_dwarf_compile_unit_spec(
        &bad_val_hir,
        &sm_bit,
        &int_bit,
        std::path::Path::new("/tmp/bad_val.cob"),
        OptimizationLevel::O0,
    );
    assert_eq!(bad_val_spec.global_variables.len(), 0);

    let mut synth_spec = build_dwarf_compile_unit_spec(
        &bit_hir.0,
        &sm_bit,
        &int_bit,
        std::path::Path::new("/tmp/bit.cob"),
        OptimizationLevel::O2,
    );
    assert!(synth_spec.is_optimized);
    synth_spec.global_variables.push(DwarfGlobalVarSpec {
        name: String::from("EXT-GLOB"),
        global_symbol: String::from("__ext_decl_global"),
        line: 1,
        byte_offset: 0,
        byte_size: 4,
        type_kind: DwarfDataTypeKind::SignedInteger,
        type_tree: None,
    });
    synth_spec
        .subprograms
        .push(coblang_codegen::DwarfSubprogramSpec {
            name: String::from("EXT-FN"),
            linkage_name: String::from("__ext_decl_fn"),
            line: 1,
            is_local_to_unit: false,
            local_variables: Vec::new(),
        });

    let synth_ok = new_synthetic_dwarf_test_module(false);
    emit_dwarf_debug_info(&synth_ok, &synth_spec)?;

    let synth_bad = new_synthetic_dwarf_test_module(true);
    assert!(matches!(
        emit_dwarf_debug_info(&synth_bad, &synth_spec),
        Err(CoblangError::CodegenTarget { .. })
    ));
    Ok(())
}

/// Exercises `optimize_llvm_module`, `run_llvm_pass_pipeline`, and `consume_llvm_error_ref` across all presets and failure branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn llvm_middle_end_pass_builder_presets_and_errors() -> Result<()> {
    use coblang_codegen::llvm_bridge::consume_llvm_error_ref;
    use coblang_codegen::{optimize_llvm_module, run_llvm_pass_pipeline};
    use coblang_mlir_ffi::llvm_c::error_handling::LLVMCreateStringError;

    let src = "IDENTIFICATION DIVISION.\nPROGRAM-ID. PBOPT.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 WS-X PIC S9(9) COMP-5 VALUE 41.\nPROCEDURE DIVISION.\nADD 1 TO WS-X.\nSTOP RUN 0.\n";
    let triple = host_default_target_triple();

    for opt in [
        OptimizationLevel::O0,
        OptimizationLevel::O1,
        OptimizationLevel::O2,
        OptimizationLevel::O3,
        OptimizationLevel::Os,
    ] {
        let m = compile_cobol_to_llvm_mod(src, MainEntryMode::EmitMain)?;
        optimize_llvm_module(&m, &triple, opt)?;
        if opt == OptimizationLevel::Os {
            assert!(emit_llvm_ir_text(&m).contains("optsize"));
        }
        let obj = emit_target_object(&m, &triple, opt)?;
        assert_ne!(obj.as_bytes(), []);
    }

    let err_mod = compile_cobol_to_llvm_mod(src, MainEntryMode::EmitMain)?;
    assert!(matches!(
        run_llvm_pass_pipeline(
            &err_mod,
            "bad\0triple",
            "default<O2>",
            OptimizationLevel::O2
        ),
        Err(CoblangError::CodegenTarget { .. })
    ));
    assert!(matches!(
        run_llvm_pass_pipeline(
            &err_mod,
            "unknown-bogus-triple",
            "default<O2>",
            OptimizationLevel::O2
        ),
        Err(CoblangError::CodegenTarget { .. })
    ));
    assert!(matches!(
        run_llvm_pass_pipeline(&err_mod, &triple, "bad\0pass", OptimizationLevel::O2),
        Err(CoblangError::LlvmPassBuilderFailure { .. })
    ));
    assert!(matches!(
        run_llvm_pass_pipeline(
            &err_mod,
            &triple,
            "nonexistent-pass-xyz",
            OptimizationLevel::O3
        ),
        Err(CoblangError::LlvmPassBuilderFailure { .. })
    ));

    #[expect(
        unsafe_code,
        reason = "Audited FFI test exercising `LLVMCreateStringError` + `consume_llvm_error_ref`."
    )]
    // SAFETY: `LLVMCreateStringError` creates a fresh `LLVMErrorRef` consumed immediately by `consume_llvm_error_ref`.
    let consumed = unsafe { consume_llvm_error_ref(LLVMCreateStringError(c"pb-err".as_ptr())) };
    assert!(consumed.contains("pb-err"));
    Ok(())
}

/// Verifies PE/COFF `classify_coff_symbol_visibility` and `is_runtime_abi_symbol` permutations.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn coff_symbol_visibility_classifier_coverage() -> Result<()> {
    use coblang_codegen::{
        CoffSymbolBinding, classify_coff_symbol_visibility, is_runtime_abi_symbol,
    };
    use coblang_common::RuntimeLinkStrategy;
    use coblang_mlir_ffi::llvm_c::LLVMDLLStorageClass;

    for sym in [
        &b"coblang_rt_init"[..],
        b"cob_init",
        b"CBL_OPEN_FILE",
        b"C$SLEEP",
        b"__gg__clock",
        b"EXTFH",
    ] {
        assert!(is_runtime_abi_symbol(sym));
    }
    assert!(!is_runtime_abi_symbol(b"user_c_helper"));

    assert_eq!(
        classify_coff_symbol_visibility(b"", false, RuntimeLinkStrategy::DynamicRuntime),
        None
    );
    assert_eq!(
        classify_coff_symbol_visibility(
            b"llvm.memcpy.p0.p0.i64",
            true,
            RuntimeLinkStrategy::DynamicRuntime,
        ),
        None
    );
    assert_eq!(
        classify_coff_symbol_visibility(
            b"coblang_rt_display",
            true,
            RuntimeLinkStrategy::DynamicRuntime,
        ),
        Some(CoffSymbolBinding {
            storage_class: LLVMDLLStorageClass::LLVMDLLImportStorageClass,
            dso_local: false,
        })
    );
    assert_eq!(
        classify_coff_symbol_visibility(
            b"coblang_rt_m13_debug_prepare",
            true,
            RuntimeLinkStrategy::DynamicRuntime,
        ),
        Some(CoffSymbolBinding {
            storage_class: LLVMDLLStorageClass::LLVMDefaultStorageClass,
            dso_local: false,
        })
    );
    for stat_mode in [
        RuntimeLinkStrategy::StaticRuntime,
        RuntimeLinkStrategy::CrossLangThinLto,
    ] {
        assert_eq!(
            classify_coff_symbol_visibility(b"coblang_rt_display", true, stat_mode),
            Some(CoffSymbolBinding {
                storage_class: LLVMDLLStorageClass::LLVMDefaultStorageClass,
                dso_local: true,
            })
        );
        assert_eq!(
            classify_coff_symbol_visibility(b"coblang_rt_m13_debug_prepare", true, stat_mode),
            Some(CoffSymbolBinding {
                storage_class: LLVMDLLStorageClass::LLVMDefaultStorageClass,
                dso_local: true,
            })
        );
    }
    assert_eq!(
        classify_coff_symbol_visibility(b"ext_user_fn", true, RuntimeLinkStrategy::DynamicRuntime),
        Some(CoffSymbolBinding {
            storage_class: LLVMDLLStorageClass::LLVMDefaultStorageClass,
            dso_local: false,
        })
    );
    assert_eq!(
        classify_coff_symbol_visibility(b"main", false, RuntimeLinkStrategy::DynamicRuntime),
        Some(CoffSymbolBinding {
            storage_class: LLVMDLLStorageClass::LLVMDefaultStorageClass,
            dso_local: true,
        })
    );
    assert_eq!(
        classify_coff_symbol_visibility(
            b"__coblang_prog_SUB1",
            false,
            RuntimeLinkStrategy::DynamicRuntime,
        ),
        Some(CoffSymbolBinding {
            storage_class: LLVMDLLStorageClass::LLVMDLLExportStorageClass,
            dso_local: true,
        })
    );
    core::hint::black_box(Ok(()))
}

/// Verifies Windows CPU/feature baseline selectors and `resolve_target_cpu_and_features` modes.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn target_cpu_and_feature_resolution_coverage() -> Result<()> {
    use coblang_codegen::{
        CodegenEmissionOptions, resolve_target_cpu_and_features,
        select_baseline_features_for_triple,
    };
    use coblang_common::TargetCpuSpec;

    assert_eq!(
        select_baseline_cpu_for_triple("x86_64-pc-windows-msvc"),
        c"x86-64-v2"
    );
    assert_eq!(
        select_baseline_cpu_for_triple("x86_64-w64-windows-gnu"),
        c"x86-64-v2"
    );
    assert_eq!(
        select_baseline_features_for_triple("aarch64-pc-windows-msvc"),
        c"+neon,+crc,+lse"
    );
    assert_eq!(
        select_baseline_features_for_triple("arm64-pc-windows-msvc"),
        c"+neon,+crc,+lse"
    );
    assert_eq!(
        select_baseline_features_for_triple("x86_64-pc-windows-msvc"),
        c""
    );
    let _ignored =
        resolve_target_cpu_and_features("x86_64-pc-windows-msvc", &TargetCpuSpec::NativeHost)?;
    let (exp_cpu, _) = resolve_target_cpu_and_features(
        "x86_64-pc-windows-msvc",
        &TargetCpuSpec::ExplicitCpu(String::from("x86-64-v3")),
    )?;
    assert_eq!(exp_cpu.as_c_str(), c"x86-64-v3");
    assert!(matches!(
        resolve_target_cpu_and_features(
            "x86_64-pc-windows-msvc",
            &TargetCpuSpec::ExplicitCpu(String::from("bad\0cpu")),
        ),
        Err(CoblangError::CodegenTarget { .. })
    ));
    assert_eq!(
        CodegenEmissionOptions::default().cpu_spec,
        TargetCpuSpec::BaselineForTriple
    );
    Ok(())
}
