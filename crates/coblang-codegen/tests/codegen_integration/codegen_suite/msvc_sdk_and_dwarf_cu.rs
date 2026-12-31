//! Split test slice `msvc_sdk_and_dwarf_cu` for `codegen_suite`.

use super::*;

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
            exit_code: coblang_common::ProcessExitStatus::Code(_),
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
            exit_code: coblang_common::ProcessExitStatus::Unavailable,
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
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn msvc_sdk_partial_dirs_and_path_fallback_coverage() -> Result<()> {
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
    core::hint::black_box(Ok(()))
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
    let off_rt_shim = 4 + u32::try_from(strtab_payload.len()).unwrap_or(0);
    strtab_payload.extend_from_slice(b"coblang_rt_m13_debug_prepare\0");

    let mut x64_obj = make_hdr(0x8664, 20, 12);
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
    // 12. Internal runtime interposer `"coblang_rt_m13_debug_prepare"` excluded from auto-export.
    let [r0, r1, r2, r3] = off_rt_shim.to_le_bytes();
    push_coff_sym(&mut x64_obj, [0, 0, 0, 0, r0, r1, r2, r3], 1, 0x0020, 2, 0);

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

/// Verifies [`coblang_codegen::debug_info::DwarfDecimalEncoding::typedef_tag`] formatting across all encodings.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn dwarf_decimal_encoding_typedef_tags() -> Result<()> {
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
    core::hint::black_box(Ok(()))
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
            exit_code: coblang_common::ProcessExitStatus::Unavailable,
            ..
        })
    ));
    assert!(matches!(
        run_macos_codesign_with_bin(&fail_bin, &dummy_out),
        Err(CoblangError::LinkerInvocation {
            exit_code: coblang_common::ProcessExitStatus::Code(_),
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
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn strip_wasm_custom_metadata_sections_all_branches() -> Result<()> {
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
    core::hint::black_box(Ok(()))
}
