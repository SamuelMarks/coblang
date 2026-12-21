//! Exhaustive unit, FFI error-guard, and native execution tests for `coblang-codegen`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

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
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

use coblang_rt_core as _;

/// Force Cargo to link `coblang-rt-abi` (`libcoblang_rt`) when building this test suite.
use coblang_rt as _;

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
            exit_code: None,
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
            exit_code: Some(_),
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
            exit_code: None,
            ..
        })
    ));
    assert!(matches!(
        invoke_system_linker(&LinkerInvocationSpec {
            linker_bin: sys_fail.display().to_string(),
            ..sys_base
        }),
        Err(CoblangError::LinkerInvocation {
            exit_code: Some(_),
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
#[test]
fn coff_symbol_visibility_classifier_coverage() {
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

/// Emits Windows x64 and ARM64 COFF `.obj`, `.s`, external constant COMDATs, and LTO bitcode artifacts.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn coff_object_and_lto_bitcode_emission_coverage() -> Result<()> {
    use coblang_codegen::{
        CodegenEmissionOptions, OwnedLlvmModule, apply_coff_module_attributes,
        emit_target_object_with_options, run_lto_pre_link_passes, select_lto_pre_link_pipeline,
    };
    use coblang_common::{LtoMode, RuntimeLinkStrategy, TargetCpuSpec};

    let src = "IDENTIFICATION DIVISION.\nPROGRAM-ID. WINMOD.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 WS-BIG PIC S9(35) COMP-5 VALUE 12345.\nPROCEDURE DIVISION.\nDISPLAY 'WIN-COFF'.\nSTOP RUN 0.\n";
    let x64_mod = compile_cobol_to_llvm_mod(src, MainEntryMode::EmitMain)?;
    let x64_asm = emit_target_assembly(&x64_mod, "x86_64-pc-windows-msvc", OptimizationLevel::O2)?;
    assert_ne!(x64_asm, "");
    let x64_ir = emit_llvm_ir_text(&x64_mod);
    assert!(x64_ir.contains("dllexport"));
    assert!(x64_ir.contains("dllimport"));
    assert!(x64_ir.contains("uwtable"));

    let x64_obj = emit_target_object(&x64_mod, "x86_64-pc-windows-msvc", OptimizationLevel::O2)?;
    assert_eq!(x64_obj.as_bytes().get(..2), Some(&[0x64, 0x86][..]));
    let arm64_mod = compile_cobol_to_llvm_mod(src, MainEntryMode::OmitMain)?;
    let arm64_obj =
        emit_target_object(&arm64_mod, "aarch64-pc-windows-msvc", OptimizationLevel::O2)?;
    assert_eq!(arm64_obj.as_bytes().get(..2), Some(&[0x64, 0xAA][..]));

    #[expect(
        unsafe_code,
        reason = "Audited synthetic LLVM globals/functions exercising anonymous & external-constant COMDAT branches."
    )]
    // SAFETY: Isolated `LLVMContext` and `LLVMModule` transferred immediately to RAII `OwnedLlvmModule`.
    let synth_coff = unsafe {
        let ctx = coblang_mlir_ffi::llvm_c::core::LLVMContextCreate();
        let raw_m = coblang_mlir_ffi::llvm_c::core::LLVMModuleCreateWithNameInContext(
            c"coff_comdat".as_ptr(),
            ctx,
        );
        let i32_ty = coblang_mlir_ffi::llvm_c::core::LLVMInt32TypeInContext(ctx);
        let anon_g = coblang_mlir_ffi::llvm_c::core::LLVMAddGlobal(raw_m, i32_ty, c"".as_ptr());
        let _ext_rt_g = coblang_mlir_ffi::llvm_c::core::LLVMAddGlobal(
            raw_m,
            i32_ty,
            c"cob_call_params".as_ptr(),
        );
        let pub_const =
            coblang_mlir_ffi::llvm_c::core::LLVMAddGlobal(raw_m, i32_ty, c"SHARED_CONST".as_ptr());
        let zero = coblang_mlir_ffi::llvm_c::core::LLVMConstInt(i32_ty, 7, 0);
        coblang_mlir_ffi::llvm_c::core::LLVMSetInitializer(anon_g, zero);
        coblang_mlir_ffi::llvm_c::core::LLVMSetGlobalConstant(anon_g, 1);
        coblang_mlir_ffi::llvm_c::core::LLVMSetInitializer(pub_const, zero);
        coblang_mlir_ffi::llvm_c::core::LLVMSetGlobalConstant(pub_const, 1);
        let fn_ty =
            coblang_mlir_ffi::llvm_c::core::LLVMFunctionType(i32_ty, core::ptr::null_mut(), 0, 0);
        let _ignored = coblang_mlir_ffi::llvm_c::core::LLVMAddFunction(raw_m, c"".as_ptr(), fn_ty);
        OwnedLlvmModule::from_raw_parts(ctx, raw_m)
    };
    apply_coff_module_attributes(&synth_coff, RuntimeLinkStrategy::StaticRuntime);
    assert!(emit_llvm_ir_text(&synth_coff).contains("comdat"));

    assert_eq!(
        select_lto_pre_link_pipeline(LtoMode::Disabled, OptimizationLevel::O2),
        None
    );
    for mode in [LtoMode::Thin, LtoMode::Fat] {
        for opt in [
            OptimizationLevel::O0,
            OptimizationLevel::O1,
            OptimizationLevel::O2,
            OptimizationLevel::O3,
            OptimizationLevel::Os,
        ] {
            let _ignored = select_lto_pre_link_pipeline(mode, opt);
        }
    }
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let lto_mod = compile_cobol_to_llvm_mod(src, MainEntryMode::EmitMain)?;
        let bc = emit_target_object_with_options(
            &lto_mod,
            "x86_64-pc-windows-msvc",
            opt,
            &CodegenEmissionOptions {
                cpu_spec: TargetCpuSpec::BaselineForTriple,
                runtime_link: RuntimeLinkStrategy::CrossLangThinLto,
                lto_mode: LtoMode::Thin,
                wasm_features: None,
                sanitizers: coblang_common::SanitizerSet::NONE,
            },
        )?;
        assert_eq!(bc.as_bytes().get(..2), Some(&b"BC"[..]));
    }
    let err_mod = compile_cobol_to_llvm_mod(src, MainEntryMode::EmitMain)?;
    for mode in [LtoMode::Thin, LtoMode::Fat] {
        assert!(matches!(
            run_lto_pre_link_passes(
                &err_mod,
                "x86_64-pc-windows-msvc",
                mode,
                "bad-lto-pass-xyz",
                OptimizationLevel::O2,
                &TargetCpuSpec::BaselineForTriple,
            ),
            Err(CoblangError::LtoPipeline { .. })
        ));
    }
    Ok(())
}

/// Verifies `CodeView`/PDB debug info synthesis (`.debug$S`/`.debug$T`), path normalization, and error guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn codeview_pdb_debug_sections_and_error_coverage() -> Result<()> {
    use coblang_codegen::debug_info::new_synthetic_dwarf_test_module;
    use coblang_codegen::{
        DebugInfoEmissionConfig, build_dwarf_compile_unit_spec, emit_debug_info_for_format,
        normalize_debug_path_for_format,
    };
    use coblang_common::DebugInfoFormat;

    assert_eq!(
        normalize_debug_path_for_format("C:/repos/coblang", DebugInfoFormat::CodeViewPdb),
        r"C:\repos\coblang"
    );
    assert_eq!(
        normalize_debug_path_for_format("prog.cob", DebugInfoFormat::CodeViewPdb),
        "prog.cob"
    );
    assert_eq!(
        normalize_debug_path_for_format("/repos/coblang", DebugInfoFormat::DwarfV4),
        "/repos/coblang"
    );

    let cv_cfg = DebugInfoEmissionConfig::for_target_triple("x86_64-pc-windows-msvc");
    assert_eq!(cv_cfg.format, DebugInfoFormat::CodeViewPdb);
    let dwarf_cfg = DebugInfoEmissionConfig::for_target_triple("x86_64-unknown-linux-gnu");
    assert_eq!(dwarf_cfg.format, DebugInfoFormat::DwarfV4);

    let src = "IDENTIFICATION DIVISION.\nPROGRAM-ID. CVDBG.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 WS-I128 PIC S9(35) COMP-5 VALUE 99.\n01 WS-TXT PIC X(12) VALUE 'CODEVIEW'.\nLOCAL-STORAGE SECTION.\n01 LS-CNT PIC 9(4) COMP-5 VALUE 1.\nPROCEDURE DIVISION.\nMAIN-PARA.\n    ADD 1 TO WS-I128.\n    STOP RUN 0.\n";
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
        "C:/src/cvdbg.cob",
        std::path::Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let grp = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink)?;
    let spec = build_dwarf_compile_unit_spec(
        &hir.0,
        &sm,
        &interner,
        std::path::Path::new("C:/src/cvdbg.cob"),
        OptimizationLevel::O0,
    );

    let ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let lowered = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified,
        OptimizationLevel::O0,
        MainEntryMode::EmitMain,
    )?;
    let cv_mod = translate_to_llvm_module(&lowered)?;

    emit_debug_info_for_format(
        &cv_mod,
        &spec,
        &DebugInfoEmissionConfig {
            format: DebugInfoFormat::None,
            target_triple: String::from("x86_64-pc-windows-msvc"),
        },
    )?;
    emit_debug_info_for_format(&cv_mod, &spec, &cv_cfg)?;
    emit_debug_info_for_format(&cv_mod, &spec, &cv_cfg)?;
    assert!(emit_llvm_ir_text(&cv_mod).contains("!\"CodeView\""));

    for win_triple in ["x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc"] {
        let obj = emit_target_object(&cv_mod, win_triple, OptimizationLevel::O0)?;
        let raw = obj.as_bytes();
        assert!(raw.windows(8).any(|w| w == b".debug$S"));
        assert!(raw.windows(8).any(|w| w == b".debug$T"));
    }

    let synth_ok = new_synthetic_dwarf_test_module(false);
    emit_debug_info_for_format(&synth_ok, &spec, &cv_cfg)?;
    let synth_ok_dw = new_synthetic_dwarf_test_module(false);
    emit_debug_info_for_format(&synth_ok_dw, &spec, &dwarf_cfg)?;

    for cfg in [&cv_cfg, &dwarf_cfg] {
        let bad = new_synthetic_dwarf_test_module(true);
        assert!(matches!(
            emit_debug_info_for_format(&bad, &spec, cfg),
            Err(CoblangError::DebugInfoEmission { .. })
        ));
    }
    Ok(())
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

/// Covers `MsvcLinkerSpec::build_args`, `invoke_msvc_linker`, and `format_combined_command_error` across all branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn msvc_linker_spec_and_combined_diagnostics_coverage() -> Result<()> {
    use coblang_codegen::{MsvcLinkerSpec, invoke_msvc_linker};
    use coblang_common::{LinkerFlavor, RuntimeLinkStrategy, StackReserveBytes, TargetArch};

    verify_combined_command_error_cases();
    let dir = make_temp_dir()?;
    let (ok_linker_bin, fail_linker_bin) = prepare_mock_msvc_linker_bins(&dir)?;
    let exe_spec = MsvcLinkerSpec {
        flavor: LinkerFlavor::LldLink,
        linker_bin: ok_linker_bin,
        arch: TargetArch::X86_64,
        kind: LinkArtifactKind::Executable,
        object_inputs: vec![dir.join("a.obj")],
        output_path: dir.join("app.exe"),
        runtime_lib_dir: dir.clone(),
        extra_lib_dirs: vec![dir.join("vc")],
        extra_libs: vec![String::from("user32"), String::from("gdi32.lib")],
        runtime_strategy: RuntimeLinkStrategy::DynamicRuntime,
        debug_pdb_path: Some(dir.join("app.pdb")),
        opt_level: OptimizationLevel::O2,
        stack_reserve: StackReserveBytes::DEFAULT_8_MIB,
        exported_symbols: vec![String::from("__coblang_prog_APP")],
    };
    let exe_args = exe_spec.build_args();
    assert!(exe_args.iter().any(|a| a == "/MACHINE:X64"));
    assert!(exe_args.iter().any(|a| a == "/CETCOMPAT"));
    assert!(exe_args.iter().any(|a| a == "/DEBUG:FULL"));
    assert!(exe_args.iter().any(|a| a == "coblang_rt.dll.lib"));
    assert!(exe_args.iter().any(|a| a == "user32.lib"));
    assert!(exe_args.iter().any(|a| a == "gdi32.lib"));
    invoke_msvc_linker(&exe_spec)?;

    let dll_lto_spec = MsvcLinkerSpec {
        flavor: LinkerFlavor::LldLink,
        linker_bin: fail_linker_bin,
        arch: TargetArch::Aarch64,
        kind: LinkArtifactKind::SharedModule,
        object_inputs: vec![dir.join("m.obj")],
        output_path: dir.join("mod.dll"),
        runtime_lib_dir: dir.clone(),
        extra_lib_dirs: Vec::new(),
        extra_libs: Vec::new(),
        runtime_strategy: RuntimeLinkStrategy::CrossLangThinLto,
        debug_pdb_path: None,
        opt_level: OptimizationLevel::O3,
        stack_reserve: StackReserveBytes::DEFAULT_8_MIB,
        exported_symbols: Vec::new(),
    };
    let dll_args = dll_lto_spec.build_args();
    let exp_dll_implib = format!("/IMPLIB:{}", dir.join("mod.lib").display());
    assert!(dll_args.iter().any(|a| a == "/DLL"));
    assert!(dll_args.iter().any(|a| a == &exp_dll_implib));
    assert!(dll_args.iter().any(|a| a == "/opt:lldlto=3"));
    assert!(dll_args.iter().any(|a| a == "coblang_rt_lto.lib"));
    assert!(matches!(
        invoke_msvc_linker(&dll_lto_spec),
        Err(CoblangError::LinkerInvocation {
            exit_code: Some(_),
            ..
        })
    ));

    let stat_spec = MsvcLinkerSpec {
        flavor: LinkerFlavor::MsvcLink,
        linker_bin: String::from("/definitely-missing-msvc-linker-bin"),
        arch: TargetArch::Other,
        runtime_strategy: RuntimeLinkStrategy::StaticRuntime,
        opt_level: OptimizationLevel::O0,
        exported_symbols: Vec::new(),
        ..exe_spec
    };
    let stat_args = stat_spec.build_args();
    assert!(stat_args.iter().any(|a| a == "coblang_rt.lib"));
    assert!(matches!(
        invoke_msvc_linker(&stat_spec),
        Err(CoblangError::LinkerInvocation {
            exit_code: None,
            ..
        })
    ));
    let lto_o2 = MsvcLinkerSpec {
        flavor: LinkerFlavor::LldLink,
        runtime_strategy: RuntimeLinkStrategy::CrossLangThinLto,
        opt_level: OptimizationLevel::O2,
        ..stat_spec.clone()
    };
    assert!(lto_o2.build_args().iter().any(|a| a == "/opt:lldlto=2"));
    let lto_msvc_link = MsvcLinkerSpec {
        flavor: LinkerFlavor::MsvcLink,
        runtime_strategy: RuntimeLinkStrategy::CrossLangThinLto,
        opt_level: OptimizationLevel::O2,
        ..stat_spec
    };
    assert!(
        !lto_msvc_link
            .build_args()
            .iter()
            .any(|a| a.starts_with("/opt:lldlto"))
    );
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Covers `HostMsvcFsProbe`, `run_vswhere_install_query`, and `discover_msvc_environment` positive & error tiers.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn msvc_sdk_discovery_tiers_and_host_probe_coverage() -> Result<()> {
    use std::collections::{BTreeMap, BTreeSet};

    use coblang_codegen::{
        HostMsvcFsProbe, MsvcFsProbe, discover_msvc_environment, run_vswhere_install_query,
    };
    use coblang_common::{CCompilerFlavor, LinkerFlavor, TargetArch};

    let dir = make_temp_dir()?;
    let dummy_file = dir.join("f.txt");
    fs::write(&dummy_file, b"ok")?;
    let host_probe = HostMsvcFsProbe::default();
    assert!(host_probe.is_dir(&dir));
    assert!(host_probe.is_file(&dummy_file));
    assert_eq!(host_probe.list_dir_names(&dir), vec!["f.txt"]);
    assert_eq!(
        host_probe.list_dir_names(&dir.join("missing")),
        Vec::<String>::new()
    );
    let host_vswhere = host_probe.query_vswhere_install_path();
    #[cfg(not(windows))]
    assert_eq!(host_vswhere, None);
    #[cfg(windows)]
    let _ignored = core::hint::black_box(&(host_vswhere));
    assert_eq!(
        run_vswhere_install_query(std::path::Path::new("/definitely-missing-vswhere-xyz")),
        None
    );
    #[cfg(windows)]
    let (vsw_fail, vsw_empty, vsw_ok) = {
        let f_cmd = dir.join("vsw_fail.cmd");
        let e_cmd = dir.join("vsw_empty.cmd");
        let o_cmd = dir.join("vsw_ok.cmd");
        fs::write(&f_cmd, b"@exit /b 1\r\n")?;
        fs::write(&e_cmd, b"@exit /b 0\r\n")?;
        fs::write(&o_cmd, b"@echo C:\\VS2022\r\n")?;
        (f_cmd, e_cmd, o_cmd)
    };
    #[cfg(not(windows))]
    let (vsw_fail, vsw_empty, vsw_ok) = (
        PathBuf::from("/usr/bin/false"),
        PathBuf::from("/usr/bin/true"),
        PathBuf::from("/bin/echo"),
    );
    assert_eq!(run_vswhere_install_query(&vsw_fail), None);
    assert_eq!(run_vswhere_install_query(&vsw_empty), None);
    assert!(run_vswhere_install_query(&vsw_ok).is_some());
    let _ignored = fs::remove_dir_all(&dir);

    let empty_probe = MockMsvcProbe {
        files: BTreeSet::new(),
        dirs: BTreeSet::new(),
        listings: BTreeMap::new(),
        vswhere_root: None,
    };
    assert!(matches!(
        discover_msvc_environment(TargetArch::Other, true, &|_| None, &empty_probe),
        Err(CoblangError::MsvcToolchainDiscovery {
            component: coblang_common::MsvcDiscoveryComponent::Arch,
            ..
        })
    ));
    assert!(matches!(
        discover_msvc_environment(TargetArch::X86_64, true, &|_| None, &empty_probe),
        Err(CoblangError::MsvcToolchainDiscovery {
            component: coblang_common::MsvcDiscoveryComponent::WindowsSdkUcrt,
            ..
        })
    ));

    // Tier 1: Ambient `LIB` + `INCLUDE` + `PATH` (`lld-link.exe` + `clang-cl.exe`).
    let mut t1_files = BTreeSet::new();
    let _ignored = t1_files.insert(PathBuf::from("C:/llvm/bin/lld-link.exe"));
    let _ignored = t1_files.insert(PathBuf::from("C:/llvm/bin/clang-cl.exe"));
    let t1_probe = MockMsvcProbe {
        files: t1_files,
        dirs: BTreeSet::new(),
        listings: BTreeMap::new(),
        vswhere_root: None,
    };
    let t1 = discover_msvc_environment(
        TargetArch::X86_64,
        true,
        &|k| match k {
            "LIB" => Some(String::from("C:/vc/lib/x64;C:/sdk/um/x64;C:/sdk/ucrt/x64")),
            "INCLUDE" => Some(String::from("C:/vc/include;C:/sdk/include/ucrt")),
            "PATH" => Some(String::from("C:/llvm/bin")),
            _ => None,
        },
        &t1_probe,
    )?;
    assert_eq!(t1.linker_flavor, LinkerFlavor::LldLink);
    assert_eq!(t1.c_compiler_flavor, CCompilerFlavor::ClangCl);
    assert_eq!(t1.all_lib_dirs().len(), 3);
    let mut dup_env = t1;
    dup_env.vc_lib_dirs = dup_env.all_lib_dirs();
    assert_eq!(dup_env.all_lib_dirs().len(), 3);
    dup_env.sdk_um_lib_dir = None;
    dup_env.sdk_ucrt_lib_dir = None;
    assert_eq!(dup_env.all_lib_dirs().len(), 3);
    Ok(())
}

/// Covers `vswhere`/VS2022 manual SDK scanning, `VCToolsInstallDir`, linker/cl fallback, and missing-tool errors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn msvc_sdk_vswhere_manual_scan_and_missing_tool_errors() -> Result<()> {
    use std::collections::{BTreeMap, BTreeSet};

    use coblang_codegen::discover_msvc_environment;
    use coblang_common::{CCompilerFlavor, LinkerFlavor, TargetArch};

    let vs_root = PathBuf::from("C:/Program Files/Microsoft Visual Studio/2022/BuildTools");
    let msvc_parent = vs_root.join("VC/Tools/MSVC");
    let vc_dir = msvc_parent.join("14.42.34433");
    let sdk_root = PathBuf::from("C:/Program Files (x86)/Windows Kits/10");

    let mut dirs = BTreeSet::new();
    for d in [
        vc_dir.clone(),
        vc_dir.join("lib/arm64"),
        vc_dir.join("include"),
        sdk_root.join("Lib/10.0.22621.0/um/arm64"),
        sdk_root.join("Lib/10.0.22621.0/ucrt/arm64"),
        sdk_root.join("Include/10.0.22621.0/ucrt"),
        sdk_root.join("Include/10.0.22621.0/um"),
        sdk_root.join("Include/10.0.22621.0/shared"),
    ] {
        let _ignored = dirs.insert(d);
    }
    let mut listings = BTreeMap::new();
    let _ignored = listings.insert(msvc_parent, vec![String::from("14.42.34433")]);
    let _ignored = listings.insert(
        sdk_root.join("Lib"),
        vec![String::from("10.0.22621.0"), String::from("other")],
    );

    // Missing linker error when VC + SDK libs exist but no `link.exe`/`lld-link.exe`.
    let no_linker_probe = MockMsvcProbe {
        files: BTreeSet::new(),
        dirs: dirs.clone(),
        listings: listings.clone(),
        vswhere_root: Some(PathBuf::from("C:/stale-vswhere")),
    };
    assert!(matches!(
        discover_msvc_environment(TargetArch::Aarch64, false, &|_| None, &no_linker_probe),
        Err(CoblangError::MsvcToolchainDiscovery {
            component: coblang_common::MsvcDiscoveryComponent::Linker,
            ..
        })
    ));

    // Linker in `C:/llvm-mlir-20/bin/lld-link.exe` (fallback when `prefer_lld == false`), missing `cl.exe`.
    let mut lld_only_files = BTreeSet::new();
    let _ignored = lld_only_files.insert(PathBuf::from("C:/llvm-mlir-20/bin/lld-link.exe"));
    let no_cl_probe = MockMsvcProbe {
        files: lld_only_files.clone(),
        dirs: dirs.clone(),
        listings: listings.clone(),
        vswhere_root: None,
    };
    assert!(matches!(
        discover_msvc_environment(
            TargetArch::Aarch64,
            false,
            &|k| match k {
                "VCToolsInstallDir" => Some(vc_dir.to_string_lossy().into_owned()),
                "WindowsSdkDir" => Some(sdk_root.to_string_lossy().into_owned()),
                "WindowsSdkVersion" => Some(String::from("10.0.22621.0\\")),
                "LIB" | "INCLUDE" => Some(String::new()),
                _ => None,
            },
            &no_cl_probe,
        ),
        Err(CoblangError::MsvcToolchainDiscovery {
            component: coblang_common::MsvcDiscoveryComponent::Cl,
            ..
        })
    ));

    // Full VC `link.exe` + `cl.exe` in `Hostx64/arm64` AND `PATH` fallback for `link.exe` + `cl.exe`.
    let mut full_files = lld_only_files;
    let _ignored = full_files.insert(vc_dir.join("bin/Hostx64/arm64/link.exe"));
    let _ignored = full_files.insert(vc_dir.join("bin/Hostx64/arm64/cl.exe"));
    let full_probe = MockMsvcProbe {
        files: full_files,
        dirs,
        listings,
        vswhere_root: Some(vs_root),
    };
    let resolved = discover_msvc_environment(TargetArch::Aarch64, false, &|_| None, &full_probe)?;
    assert_eq!(resolved.linker_flavor, LinkerFlavor::MsvcLink);
    assert_eq!(resolved.c_compiler_flavor, CCompilerFlavor::MsvcCl);
    assert_eq!(resolved.include_dirs.len(), 4);
    Ok(())
}

/// Covers partial VC/SDK directory probes (`missing_vc_lib`, `missing_ucrt`) and `PATH`-based tool fallback.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn msvc_sdk_partial_dirs_and_path_fallback_coverage() {
    use std::collections::{BTreeMap, BTreeSet};

    use coblang_codegen::discover_msvc_environment;
    use coblang_common::TargetArch;

    let vs_root = PathBuf::from("C:/Program Files/Microsoft Visual Studio/2022/BuildTools");
    let msvc_parent = vs_root.join("VC/Tools/MSVC");
    let vc_dir = msvc_parent.join("14.42.34433");
    let sdk_root = PathBuf::from("C:/Program Files (x86)/Windows Kits/10");

    // Partial VC/SDK probe: stale `14.99` non-dir entry, `vc_dir` missing `lib/x64` vs missing `ucrt/x64`.
    let mut partial_dirs = BTreeSet::new();
    let _ignored = partial_dirs.insert(vc_dir.clone());
    let mut partial_listings = BTreeMap::new();
    let _ignored = partial_listings.insert(msvc_parent, vec![String::from("14.99.not_a_dir")]);
    let _ignored =
        partial_listings.insert(sdk_root.join("Lib"), vec![String::from("10.0.22621.0")]);
    let missing_vc_lib_probe = MockMsvcProbe {
        files: BTreeSet::new(),
        dirs: partial_dirs.clone(),
        listings: partial_listings.clone(),
        vswhere_root: Some(vs_root),
    };
    assert!(
        discover_msvc_environment(
            TargetArch::X86_64,
            false,
            &|k| match k {
                "VCToolsInstallDir" => Some(vc_dir.to_string_lossy().into_owned()),
                "WindowsSdkVersion" => Some(String::from("\\")),
                _ => None,
            },
            &missing_vc_lib_probe,
        )
        .is_err()
    );

    let _ignored = partial_dirs.insert(vc_dir.join("lib/x64"));
    let missing_ucrt_probe = MockMsvcProbe {
        files: BTreeSet::new(),
        dirs: partial_dirs,
        listings: partial_listings,
        vswhere_root: None,
    };
    assert!(
        discover_msvc_environment(
            TargetArch::X86_64,
            false,
            &|k| (k == "VCToolsInstallDir").then(|| vc_dir.to_string_lossy().into_owned()),
            &missing_ucrt_probe,
        )
        .is_err()
    );
}

/// Covers `PATH`-based `link.exe`/`cl.exe` fallback and stale `vswhere` MSVC listing handling.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn msvc_sdk_path_tool_fallback_and_stale_vs_listing_coverage() -> Result<()> {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    use coblang_codegen::discover_msvc_environment;
    use coblang_common::{CCompilerFlavor, LinkerFlavor, TargetArch};

    let vs_root = PathBuf::from("C:/Program Files/Microsoft Visual Studio/2022/BuildTools");
    let msvc_parent = vs_root.join("VC/Tools/MSVC");
    let vc_dir = msvc_parent.join("14.42.34433");
    let sdk_root = PathBuf::from("C:/Program Files (x86)/Windows Kits/10");
    let mut listings = BTreeMap::new();
    let _ignored = listings.insert(sdk_root.join("Lib"), vec![String::from("10.0.22621.0")]);

    // `PATH`-based `link.exe` + `cl.exe` with leading empty dir, Git/MSYS2 `/usr/bin/link.exe` shadow, and partial VC/SDK include dirs.
    assert!(coblang_codegen::is_posix_coreutils_usr_bin(Path::new(
        "/usr/bin"
    )));
    assert!(coblang_codegen::is_posix_coreutils_usr_bin(Path::new(
        r"C:\Program Files\Git\usr\bin\"
    )));
    assert!(coblang_codegen::is_posix_coreutils_usr_bin(Path::new(
        "C:/msys64/usr/bin"
    )));
    assert!(!coblang_codegen::is_posix_coreutils_usr_bin(Path::new(
        "C:/bin"
    )));
    let mut path_files = BTreeSet::new();
    let _ignored = path_files.insert(PathBuf::from("C:/Program Files/Git/usr/bin/link.exe"));
    let _ignored = path_files.insert(PathBuf::from("C:/bin/link.exe"));
    let _ignored = path_files.insert(PathBuf::from("C:/bin/cl.exe"));
    let mut path_dirs_set = BTreeSet::new();
    let _ignored = path_dirs_set.insert(vc_dir.clone());
    let path_probe = MockMsvcProbe {
        files: path_files,
        dirs: path_dirs_set,
        listings,
        vswhere_root: None,
    };
    let path_env = discover_msvc_environment(
        TargetArch::X86_64,
        false,
        &|k| match k {
            "VCToolsInstallDir" => Some(vc_dir.to_string_lossy().into_owned()),
            "LIB" => Some(String::from("C:/vc/lib/x64")),
            "PATH" => Some(String::from("C:/Program Files/Git/usr/bin;C:/empty;C:/bin")),
            _ => None,
        },
        &path_probe,
    )?;
    assert_eq!(path_env.linker_flavor, LinkerFlavor::MsvcLink);
    assert_eq!(path_env.linker_path, PathBuf::from("C:/bin/link.exe"));
    assert_eq!(path_env.c_compiler_flavor, CCompilerFlavor::MsvcCl);
    let _ignored = discover_msvc_environment(
        TargetArch::X86_64,
        true,
        &|k| match k {
            "VCToolsInstallDir" => Some(String::from("C:/missing-vc")),
            "LIB" => Some(String::from("C:/vc/lib/x64")),
            "PATH" => Some(String::from("C:/bin")),
            _ => None,
        },
        &path_probe,
    )?;
    let stale_vs_probe = MockMsvcProbe {
        files: path_probe.files,
        dirs: BTreeSet::new(),
        listings: BTreeMap::from([(msvc_parent, vec![String::from("14.99.not_a_dir")])]),
        vswhere_root: Some(vs_root),
    };
    let _ignored = discover_msvc_environment(
        TargetArch::X86_64,
        false,
        &|k| match k {
            "LIB" => Some(String::from("C:/vc/lib/x64")),
            "PATH" => Some(String::from("C:/bin")),
            _ => None,
        },
        &stale_vs_probe,
    )?;

    let ok_asm = coblang_codegen::assemble_inline_asm_to_object(
        ".text\n",
        "x86_64-pc-windows-msvc",
        OptimizationLevel::O0,
    )?;
    assert_ne!(ok_asm.as_bytes(), []);
    assert!(
        coblang_codegen::assemble_inline_asm_to_object(
            ".text\n",
            "bogus-triple-xyz",
            OptimizationLevel::O0,
        )
        .is_err()
    );
    assert!(
        coblang_codegen::assemble_inline_asm_to_object(
            "definitely_invalid_asm_mnemonic_xyz\n",
            "x86_64-pc-windows-msvc",
            OptimizationLevel::O0,
        )
        .is_err()
    );
    Ok(())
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

/// Covers `extract_coff_defined_c_exports` and `collect_coff_object_c_exports` across all COFF header, symbol, and filter branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn coff_defined_c_exports_scanner_all_branches() -> Result<()> {
    use coblang_codegen::{collect_coff_object_c_exports, extract_coff_defined_c_exports};

    // Short (<20-byte), non-COFF bitcode, out-of-bounds `symtab_off`, and truncated `symtab` headers.
    let empty: Vec<String> = Vec::new();
    assert_eq!(extract_coff_defined_c_exports(b"short"), empty);
    assert_eq!(
        extract_coff_defined_c_exports(b"BC\xc0\xde0123456789abcdef"),
        empty
    );

    let make_hdr = |machine: u16, sym_off: u32, num_syms: u32| -> Vec<u8> {
        let mut h = Vec::with_capacity(20);
        h.extend_from_slice(&machine.to_le_bytes());
        h.extend_from_slice(&1u16.to_le_bytes());
        h.extend_from_slice(&0u32.to_le_bytes());
        h.extend_from_slice(&sym_off.to_le_bytes());
        h.extend_from_slice(&num_syms.to_le_bytes());
        h.extend_from_slice(&0u32.to_le_bytes());
        h
    };
    assert_eq!(
        extract_coff_defined_c_exports(&make_hdr(0x8664, 999, 1)),
        empty
    );
    assert_eq!(
        extract_coff_defined_c_exports(&make_hdr(0xAA64, 20, 2)),
        empty
    );

    // ARM64 COFF with `< 4`-byte tail (no string table) and pure-COBOL `main` + `__coblang_prog_P` symbols.
    let mut arm_obj = make_hdr(0xAA64, 20, 2);
    push_coff_sym(&mut arm_obj, *b"main\0\0\0\0", 1, 0x0020, 2, 0);
    push_coff_sym(&mut arm_obj, [0, 0, 0, 0, 4, 0, 0, 0], 1, 0x0020, 2, 0);
    arm_obj.extend_from_slice(&[1, 2]);
    assert_eq!(extract_coff_defined_c_exports(&arm_obj), empty);

    // x64 COFF exercising aux skipping, undefined/static/non-fn skips, invalid UTF-8, C++/internal/main filters,
    // inline 8-byte names, string-table names, OOB string-table offset, and oversized string-table length header.
    let mut strtab_payload = Vec::new();
    let off_long_fn = 4u32;
    strtab_payload.extend_from_slice(b"long_c_companion_fn\0");
    let off_internal = 4 + u32::try_from(strtab_payload.len()).unwrap_or(0);
    strtab_payload.extend_from_slice(b"__coblang_prog_WINPROG\0");
    let off_cpp = 4 + u32::try_from(strtab_payload.len()).unwrap_or(0);
    strtab_payload.extend_from_slice(b"?cpp_fn@@YAHXZ\0");

    let mut x64_obj = make_hdr(0x8664, 20, 11);
    // 1. Defined inline C function `"dump"` with 1 auxiliary record (record 2 is skipped aux garbage).
    push_coff_sym(&mut x64_obj, *b"dump\0\0\0\0", 1, 0x0020, 2, 1);
    push_coff_sym(&mut x64_obj, *b"AUX_SKIP", 1, 0x0020, 2, 0);
    // 3. Undefined external function (`section == 0`).
    push_coff_sym(&mut x64_obj, *b"ext_und\0", 0, 0x0020, 2, 0);
    // 4. Static internal function (`storage_class == 3`).
    push_coff_sym(&mut x64_obj, *b"stat_fn\0", 1, 0x0020, 3, 0);
    // 5. External data variable (`sym_type == 0x0000`).
    push_coff_sym(&mut x64_obj, *b"glob_v\0\0", 1, 0x0000, 2, 0);
    // 6. Invalid UTF-8 symbol name.
    push_coff_sym(
        &mut x64_obj,
        [0xFF, 0xFE, 0, 0, 0, 0, 0, 0],
        1,
        0x0020,
        2,
        0,
    );
    // 7. OOB string-table offset -> empty `""` name.
    push_coff_sym(&mut x64_obj, [0, 0, 0, 0, 250, 0, 0, 0], 1, 0x0020, 2, 0);
    // 8. C++ `?`-mangled function in string table.
    let [c0, c1, c2, c3] = off_cpp.to_le_bytes();
    push_coff_sym(&mut x64_obj, [0, 0, 0, 0, c0, c1, c2, c3], 1, 0x0020, 2, 0);
    // 9. `__coblang_prog_*` symbol in string table.
    let [i0, i1, i2, i3] = off_internal.to_le_bytes();
    push_coff_sym(&mut x64_obj, [0, 0, 0, 0, i0, i1, i2, i3], 1, 0x0020, 2, 0);
    // 10. Full 8-char inline C function `"callee88"`.
    push_coff_sym(&mut x64_obj, *b"callee88", 1, 0x0020, 2, 0);
    // 11. Long C function `"long_c_companion_fn"` in string table.
    let [l0, l1, l2, l3] = off_long_fn.to_le_bytes();
    push_coff_sym(&mut x64_obj, [0, 0, 0, 0, l0, l1, l2, l3], 1, 0x0020, 2, 0);

    // Oversized string-table size header (`9999 > actual`) exercises `.unwrap_or(tail)`.
    x64_obj.extend_from_slice(&9999u32.to_le_bytes());
    x64_obj.extend_from_slice(&strtab_payload);

    assert_eq!(
        extract_coff_defined_c_exports(&x64_obj),
        vec![
            String::from("callee88"),
            String::from("dump"),
            String::from("long_c_companion_fn"),
        ]
    );

    // Also exercise exact-size string table (`tail.get(..sz)` `Some` arm) and `collect_coff_object_c_exports` disk I/O.
    let mut exact_obj = make_hdr(0x8664, 20, 1);
    push_coff_sym(&mut exact_obj, *b"_my_fh1\0", 1, 0x0020, 2, 0);
    exact_obj.extend_from_slice(&4u32.to_le_bytes());

    let dir = std::env::temp_dir().join(format!("coblang-coff-exp-{}", std::process::id()));
    fs::create_dir_all(&dir)?;
    let p_arm = dir.join("pure_cobol.obj");
    let p_x64 = dir.join("c_comp.obj");
    let p_fh = dir.join("fh.obj");
    let p_missing = dir.join("nonexistent.obj");
    fs::write(&p_arm, &arm_obj)?;
    fs::write(&p_x64, &x64_obj)?;
    fs::write(&p_fh, &exact_obj)?;

    assert_eq!(
        collect_coff_object_c_exports(&[p_arm, p_x64, p_fh, p_missing]),
        vec![
            String::from("_my_fh1"),
            String::from("callee88"),
            String::from("dump"),
            String::from("long_c_companion_fn"),
        ]
    );
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies [`coblang_codegen::strip_coff_feat00_directives`] and COFF `.s` -> `.obj` MC round-trip assembly
///
/// across `x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc` (LLVM 20 `.set @feat.00` and LLVM 23 `@feat.00 = 0`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn coff_feat00_strip_and_cross_target_asm_roundtrip() -> Result<()> {
    use coblang_codegen::{
        assemble_inline_asm_to_object, emit_target_assembly, strip_coff_feat00_directives,
    };

    let unix_asm = "\t.text\n\t.globl\tfoo\nfoo:\n\tret\n";
    assert_eq!(strip_coff_feat00_directives(unix_asm), unix_asm);

    let coff_fixture = concat!(
        "\t.def\t@feat.00;\n",
        "\t.scl\t3;\n",
        "\t.type\t0;\n",
        "\t.endef\n",
        "\t.globl\t@feat.00\n",
        "@feat.00 = 0\n",
        ".set @feat.00, 0\n",
        "\t.text\n",
        "\t.globl\tmain\n",
        "main:\n",
        "\txorl\t%eax, %eax\n",
        "\tretq\n",
    );
    let stripped = strip_coff_feat00_directives(coff_fixture);
    assert!(!stripped.contains("@feat.00"));
    assert!(stripped.contains("main:"));
    let obj_from_fixture = assemble_inline_asm_to_object(
        coff_fixture,
        "x86_64-pc-windows-msvc",
        OptimizationLevel::O0,
    )?;
    assert_ne!(obj_from_fixture.as_bytes(), []);

    let src = "IDENTIFICATION DIVISION.\nPROGRAM-ID. CGF.\nPROCEDURE DIVISION.\nSTOP RUN 0.\n";
    for triple in ["x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc"] {
        let llvm_mod = compile_cobol_to_llvm_mod(src, MainEntryMode::EmitMain)?;
        let asm = emit_target_assembly(&llvm_mod, triple, OptimizationLevel::O2)?;
        let obj = assemble_inline_asm_to_object(&asm, triple, OptimizationLevel::O2)?;
        assert_ne!(obj.as_bytes(), []);
    }
    Ok(())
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

/// Verifies [`coblang_codegen::debug_info::DwarfDecimalEncoding::typedef_tag`] formatting across all encodings.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn dwarf_decimal_encoding_typedef_tags() {
    use coblang_codegen::debug_info::DwarfDecimalEncoding;

    for (enc, digits, signed, scale, bytes, expected) in [
        (
            DwarfDecimalEncoding::Comp3,
            13,
            true,
            2,
            7,
            "__cobol_comp3_s13v2",
        ),
        (
            DwarfDecimalEncoding::Comp3,
            5,
            false,
            -2,
            3,
            "__cobol_comp3_u5p2",
        ),
        (
            DwarfDecimalEncoding::Comp6,
            9,
            true,
            0,
            5,
            "__cobol_comp6_u9v0",
        ),
        (
            DwarfDecimalEncoding::ZonedTrailing,
            9,
            true,
            2,
            9,
            "__cobol_zoned_trail_s9v2",
        ),
        (
            DwarfDecimalEncoding::ZonedLeading,
            4,
            true,
            1,
            4,
            "__cobol_zoned_lead_s4v1",
        ),
        (
            DwarfDecimalEncoding::ZonedSeparateTrailing,
            4,
            true,
            1,
            5,
            "__cobol_zoned_sep_trail_s4v1",
        ),
        (
            DwarfDecimalEncoding::ZonedSeparateLeading,
            19,
            true,
            6,
            20,
            "__cobol_zoned_sep_lead_s19v6",
        ),
        (
            DwarfDecimalEncoding::PicEdited,
            8,
            true,
            2,
            12,
            "__cobol_pic_edited_12",
        ),
    ] {
        assert_eq!(enc.typedef_tag(digits, signed, scale, bytes), expected);
    }
}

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

/// Exhaustively verifies hierarchical `DebugTypeTree` synthesis (`GroupStruct`, `RedefinesUnion`,
///
/// `66 RENAMES`, `OccursArray` + ODO + dynamic capacity, `ScaledDecimal`, `DW_ATE_decimal_float`,
/// and Level-88 attachments) across `DwarfV4`, `DwarfV5`, `CodeViewPdb`, and `None` (`Phase G3`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn hierarchical_dwarf_v4_v5_and_codeview_type_trees() -> Result<()> {
    use coblang_codegen::debug_info::{
        DebugInfoEmissionConfig, emit_debug_info_for_format, new_synthetic_dwarf_test_module,
    };
    use coblang_common::DebugInfoFormat;

    let cu_spec = build_g3_hierarchical_cu_spec()?;
    let (sm_clean, int_clean, clean_hir) = lower_cobol_hir(HIERARCHICAL_PHASE_G3_COBOL)?;
    let mlir_ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&mlir_ctx, &clean_hir, &sm_clean, &int_clean)?;

    for (fmt, triple, expected_marker) in [
        (DebugInfoFormat::None, "x86_64-unknown-linux-gnu", "@main"),
        (
            DebugInfoFormat::DwarfV4,
            "x86_64-unknown-linux-gnu",
            "!\"Dwarf Version\", i32 4",
        ),
        (
            DebugInfoFormat::DwarfV5,
            "x86_64-unknown-linux-gnu",
            "!\"Dwarf Version\", i32 5",
        ),
        (
            DebugInfoFormat::CodeViewPdb,
            "x86_64-pc-windows-msvc",
            "!\"CodeView\", i32 1",
        ),
    ] {
        let lowered = lower_cobol_to_llvm_mlir(
            &mlir_ctx,
            &verified,
            OptimizationLevel::O1,
            MainEntryMode::EmitMain,
        )?;
        let llvm_mod = translate_to_llvm_module(&lowered)?;
        emit_debug_info_for_format(
            &llvm_mod,
            &cu_spec,
            &DebugInfoEmissionConfig {
                format: fmt,
                target_triple: String::from(triple),
            },
        )?;
        let ir = emit_llvm_ir_text(&llvm_mod);
        assert!(ir.contains(expected_marker));
        if matches!(fmt, DebugInfoFormat::DwarfV4 | DebugInfoFormat::DwarfV5) {
            assert!(ir.contains("DW_TAG_structure_type"));
            assert!(ir.contains("DW_TAG_union_type"));
            assert!(ir.contains("DW_ATE_decimal_float"));
            assert!(ir.contains("__cobol_comp3_s11v2"));
            assert!(ir.contains("__cobol_comp6_u5v0"));
            assert!(ir.contains("__cobol_comp3_s4p2"));
            assert!(ir.contains("__cobol_odo_WS-CNT"));
            assert!(ir.contains("__cobol_88_"));
            assert!(ir.contains("CUST-HEADER"));
        } else if fmt == DebugInfoFormat::CodeViewPdb {
            assert!(ir.contains("DW_TAG_structure_type"));
            assert!(!ir.contains("DW_ATE_decimal_float"));
        }
    }

    // Verify `CoblangError::DebugInfoEmission` propagation on broken synthetic module for `DwarfV5`.
    let bad_mod = new_synthetic_dwarf_test_module(true);
    assert!(matches!(
        emit_debug_info_for_format(
            &bad_mod,
            &cu_spec,
            &DebugInfoEmissionConfig {
                format: DebugInfoFormat::DwarfV5,
                target_triple: String::from("x86_64-unknown-linux-gnu"),
            },
        ),
        Err(CoblangError::DebugInfoEmission {
            format: DebugInfoFormat::DwarfV5,
            ..
        })
    ));
    Ok(())
}

/// Verifies `select_baseline_cpu_for_triple` aliases (`systemz-`, `ppc64le-`, `ppc64-`, `i586-`),
/// alternate `ENTRY` forwarding linkage internalization, and COFF `wizer.initialize` linkage preservation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn llvm_bridge_alt_entry_wizer_coff_and_cpu_alias_coverage() -> Result<()> {
    use coblang_codegen::{apply_coff_module_attributes, select_baseline_cpu_for_triple};
    use coblang_common::RuntimeLinkStrategy;
    use coblang_mlir::lower_cobol_to_llvm_mlir_for_target;

    assert_eq!(select_baseline_cpu_for_triple("systemz-ibm-zos"), c"z13");
    assert_eq!(
        select_baseline_cpu_for_triple("ppc64le-unknown-linux-gnu"),
        c"ppc64le"
    );
    assert_eq!(
        select_baseline_cpu_for_triple("ppc64-unknown-linux-gnu"),
        c"ppc64"
    );
    assert_eq!(
        select_baseline_cpu_for_triple("i586-unknown-linux-gnu"),
        c"i686"
    );

    let alt_cobol = concat!(
        "       IDENTIFICATION DIVISION.\n",
        "       PROGRAM-ID. ALTHOST.\n",
        "       PROCEDURE DIVISION.\n",
        "           ENTRY \"ALTENT\".\n",
        "           GOBACK.\n",
        "       END PROGRAM ALTHOST.\n",
        "       IDENTIFICATION DIVISION.\n",
        "       PROGRAM-ID. \"__coblang_alt_malformed\".\n",
        "       PROCEDURE DIVISION.\n",
        "           GOBACK.\n",
        "       END PROGRAM \"__coblang_alt_malformed\".\n",
    );
    let (sm, interner, resolved) = lower_cobol_hir(alt_cobol)?;
    let mlir_ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&mlir_ctx, &resolved, &sm, &interner)?;
    let wasi_lowered = lower_cobol_to_llvm_mlir_for_target(
        &mlir_ctx,
        &verified,
        OptimizationLevel::O1,
        MainEntryMode::EmitMain,
        Some("wasm32-wasip1"),
    )?;
    let llvm_mod = translate_to_llvm_module(&wasi_lowered)?;
    let ir_before = emit_llvm_ir_text(&llvm_mod);
    assert!(ir_before.contains("__coblang_alt_"));
    assert!(ir_before.contains("wizer.initialize"));

    apply_coff_module_attributes(&llvm_mod, RuntimeLinkStrategy::DynamicRuntime);
    let ir_after = emit_llvm_ir_text(&llvm_mod);
    assert!(ir_after.contains("wizer.initialize"));
    Ok(())
}

/// Covers `ensure_valid_child_temp_env` and `ensure_valid_child_temp_env_with` across valid, missing, empty, and unset temp variables.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn ensure_valid_child_temp_env_branch_coverage() -> Result<()> {
    use coblang_codegen::{ensure_valid_child_temp_env, ensure_valid_child_temp_env_with};
    use std::ffi::OsStr;

    let dir = make_temp_dir()?;
    let valid_s = dir.to_string_lossy().into_owned();

    let mut cmd_valid = Command::new("cc");
    ensure_valid_child_temp_env_with(&mut cmd_valid, &dir, &|k| match k {
        "TMPDIR" => Some(String::new()),
        "TMP" => Some(valid_s.clone()),
        _ => None,
    });
    assert_eq!(cmd_valid.get_envs().count(), 0);

    let mut cmd_invalid = Command::new("cc");
    ensure_valid_child_temp_env_with(&mut cmd_invalid, &dir, &|k| match k {
        "TMP" => Some(String::from("/nonexistent_coblang_tmp_dir_xyz")),
        _ => None,
    });
    assert!(
        cmd_invalid
            .get_envs()
            .any(|(k, v)| k == OsStr::new("TMP") && v == Some(dir.as_os_str()))
    );

    let mut cmd_none = Command::new("cc");
    ensure_valid_child_temp_env_with(&mut cmd_none, &dir, &|_| None);
    assert_eq!(cmd_none.get_envs().count(), 3);

    let mut cmd_ambient = Command::new("cc");
    ensure_valid_child_temp_env(&mut cmd_ambient, &dir);
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies [`coblang_codegen::linker::run_macos_codesign_with_bin`] across success, missing binary, and non-zero exit status.
///
/// # Errors
///
/// Returns [`CoblangError`] if temporary fixture setup or expected success invocation fails.
///
/// # Panics
///
/// Panics if missing-binary or non-zero exit status fails to return [`CoblangError::LinkerInvocation`].
#[test]
fn macos_codesign_helper_propagates_spawn_and_exit_errors() -> Result<()> {
    use coblang_codegen::linker::run_macos_codesign_with_bin;

    let dir = make_temp_dir()?;
    let dummy_out = dir.join("out.bin");
    fs::write(&dummy_out, b"bin")?;

    let (ok_bin, fail_bin) = prepare_mock_msvc_linker_bins(&dir)?;
    run_macos_codesign_with_bin(&ok_bin, &dummy_out)?;
    assert!(matches!(
        run_macos_codesign_with_bin("/nonexistent_codesign_coblang_xyz", &dummy_out),
        Err(CoblangError::LinkerInvocation {
            exit_code: None,
            ..
        })
    ));
    assert!(matches!(
        run_macos_codesign_with_bin(&fail_bin, &dummy_out),
        Err(CoblangError::LinkerInvocation {
            exit_code: Some(_),
            ..
        })
    ));

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Covers [`coblang_codegen::llvm_bridge::strip_wasm_custom_metadata_sections`] across all
/// `.custom_section.target_features` and `.custom_section.producers` state transitions.
///
/// # Panics
///
/// Panics if any stripped assembly assertion fails.
#[test]
fn strip_wasm_custom_metadata_sections_all_branches() {
    use coblang_codegen::llvm_bridge::strip_wasm_custom_metadata_sections;

    let plain = "\t.text\n\tnop\n";
    assert_eq!(strip_wasm_custom_metadata_sections(plain), plain);

    let with_features = concat!(
        "\tnop\n",
        "\t.section\t.rodata.cst,\"\",@\n",
        "\t.int8\t42\n",
        "\t.section\t.custom_section.target_features,\"\",@\n",
        "\t.int8\t1\n",
        "\t.text\n",
        "\treturn\n",
    );
    let stripped_feat = strip_wasm_custom_metadata_sections(with_features);
    assert!(stripped_feat.contains(".rodata.cst"));
    assert!(!stripped_feat.contains(".custom_section.target_features"));
    assert!(stripped_feat.contains("return"));

    let with_producers = concat!(
        "\t.section\t.custom_section.producers,\"\",@\n",
        "\t.ascii\t\"coblang\"\n",
        "\t.data\n",
        "\t.int32\t7\n",
        "\t.section\t.custom_section.producers,\"\",@\n",
        "\t.int8\t0\n",
        "\t.rodata\n",
        "\t.int8\t9\n",
        "\t.section\t.custom_section.producers,\"\",@\n",
        "\t.int8\t0\n",
        "\t.bss\n",
        "\t.int32\t0\n",
    );
    let stripped_prod = strip_wasm_custom_metadata_sections(with_producers);
    assert!(!stripped_prod.contains(".custom_section.producers"));
    assert!(stripped_prod.contains(".data"));
    assert!(stripped_prod.contains(".rodata"));
    assert!(stripped_prod.contains(".bss"));
}

/// Covers LTO/sanitizer/CPU error propagation in [`coblang_codegen::emit_target_object_with_options`]
/// and `COBLANG_WASM_SYSROOT` freestanding libc discovery in [`coblang_codegen::discover_wasm_sysroot`].
///
/// # Errors
///
/// Returns [`CoblangError`] if temporary fixture setup or expected success invocation fails.
///
/// # Panics
///
/// Panics if any expected error or sysroot path assertion fails.
#[test]
fn lto_sanitizer_cpu_error_guards_and_freestanding_sysroot_env() -> Result<()> {
    use coblang_codegen::{
        CodegenEmissionOptions, HostWasmFsProbe, discover_wasm_sysroot,
        emit_target_object_with_options,
    };
    use coblang_common::{
        LtoMode, RuntimeLinkStrategy, SanitizerKind, SanitizerSet, TargetCpuSpec,
        WasmTargetTripleKind,
    };

    let src = "IDENTIFICATION DIVISION.\nPROGRAM-ID. ERRCOV.\nPROCEDURE DIVISION.\nSTOP RUN 0.\n";
    let err_mod = compile_cobol_to_llvm_mod(src, MainEntryMode::EmitMain)?;
    let mut ubsan = SanitizerSet::NONE;
    ubsan.enable(SanitizerKind::Undefined);
    assert!(
        emit_target_object_with_options(
            &err_mod,
            "unknown-bogus-triple",
            OptimizationLevel::O1,
            &CodegenEmissionOptions {
                sanitizers: ubsan,
                ..CodegenEmissionOptions::default()
            },
        )
        .is_err()
    );

    let lto_opts = CodegenEmissionOptions {
        cpu_spec: TargetCpuSpec::BaselineForTriple,
        runtime_link: RuntimeLinkStrategy::CrossLangThinLto,
        lto_mode: LtoMode::Thin,
        wasm_features: None,
        sanitizers: SanitizerSet::NONE,
    };
    assert!(
        emit_target_object_with_options(
            &err_mod,
            "unknown-bogus-triple",
            OptimizationLevel::O2,
            &lto_opts
        )
        .is_err()
    );
    assert!(
        emit_target_object_with_options(
            &err_mod,
            "unknown-bogus-triple",
            OptimizationLevel::O0,
            &lto_opts
        )
        .is_err()
    );
    assert!(
        emit_target_object_with_options(
            &err_mod,
            "x86_64-pc-windows-msvc",
            OptimizationLevel::O0,
            &CodegenEmissionOptions {
                cpu_spec: TargetCpuSpec::ExplicitCpu(String::from("bad\0cpu")),
                ..CodegenEmissionOptions::default()
            },
        )
        .is_err()
    );

    let dir = make_temp_dir()?;
    let rt_dir = dir.join("rt_only");
    let sys_dir = dir.join("sys_env");
    let libc_dir = sys_dir.join("lib").join("wasm32-unknown-unknown");
    fs::create_dir_all(&rt_dir)?;
    fs::create_dir_all(&libc_dir)?;
    fs::write(rt_dir.join("libcoblang_rt.a"), b"!<arch>\n")?;
    fs::write(libc_dir.join("libc.a"), b"!<arch>\n")?;
    let rt_s = rt_dir.to_string_lossy().into_owned();
    let sys_s = sys_dir.to_string_lossy().into_owned();
    let found = discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32UnknownUnknown,
        LtoMode::Disabled,
        None,
        None,
        &|k| match k {
            "COBLANG_WASM_RT_LIB_DIR" => Some(rt_s.clone()),
            "COBLANG_WASM_SYSROOT" => Some(sys_s.clone()),
            _ => None,
        },
        &HostWasmFsProbe,
    )?;
    assert_eq!(found.wasi_lib_dir, Some(libc_dir));
    let empty_env = discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32UnknownUnknown,
        LtoMode::Disabled,
        None,
        None,
        &|k| match k {
            "COBLANG_WASM_RT_LIB_DIR" => Some(rt_s.clone()),
            "COBLANG_WASM_SYSROOT" => Some(String::from("   ")),
            _ => None,
        },
        &HostWasmFsProbe,
    )?;
    assert_eq!(empty_env.wasi_lib_dir, None);
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}
