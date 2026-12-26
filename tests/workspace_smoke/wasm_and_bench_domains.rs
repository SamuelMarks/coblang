//! LLVM 20/23 toolchains, optimization/benchmark bounds, target triples, and WASM tests.

use coblang_common::{
    CCompilerFlavor, DebugInfoFormat, IoSlabCapacity, LinkerFlavor, LlvmPassPipelinePreset,
    LlvmToolchainVersion, LtoMode, MsvcCrtLinkage, OptimizationLevel, PackedByteLen,
    PointerByteWidth, Result, RuntimeLinkStrategy, SpeedupRatioCeiling, StackReserveBytes,
    StorageLinkageScope, TargetArch, TargetCpuSpec, TargetDataModel, TargetObjectFormat,
    TargetOsFamily, WasmExecutionModel, WasmFeatureProfile, WasmFeatureSet, WasmMemoryPages,
    WasmOptMode, WasmSubtargetFeature, WasmTargetTripleKind,
};

/// Exercises all [`LlvmToolchainVersion`] accessors, banners, and env-var keys.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn llvm_toolchain_version_domain_accessors() -> Result<()> {
    assert_eq!(
        LlvmToolchainVersion::ALL,
        &[LlvmToolchainVersion::V20, LlvmToolchainVersion::V23]
    );
    assert_eq!(LlvmToolchainVersion::V20.major(), 20);
    assert_eq!(LlvmToolchainVersion::V23.major(), 23);
    assert_eq!(LlvmToolchainVersion::V20.as_str(), "20");
    assert_eq!(LlvmToolchainVersion::V23.as_str(), "23");
    assert_eq!(LlvmToolchainVersion::V20.feature_flag(), "llvm-20");
    assert_eq!(LlvmToolchainVersion::V23.feature_flag(), "llvm-23");
    assert_eq!(
        LlvmToolchainVersion::V20.mlir_prefix_env_var(),
        "MLIR_SYS_200_PREFIX"
    );
    assert_eq!(
        LlvmToolchainVersion::V23.mlir_prefix_env_var(),
        "MLIR_SYS_230_PREFIX"
    );
    assert_eq!(
        LlvmToolchainVersion::V20.llvm_prefix_env_var(),
        "LLVM_SYS_201_PREFIX"
    );
    assert_eq!(
        LlvmToolchainVersion::V23.llvm_prefix_env_var(),
        "LLVM_SYS_231_PREFIX"
    );
    assert_eq!(
        LlvmToolchainVersion::V20.tablegen_prefix_env_var(),
        "TABLEGEN_200_PREFIX"
    );
    assert_eq!(
        LlvmToolchainVersion::V23.tablegen_prefix_env_var(),
        "TABLEGEN_230_PREFIX"
    );
    assert_eq!(
        LlvmToolchainVersion::V20.version_banner_tag(),
        "[MLIR/LLVM 20]"
    );
    assert_eq!(
        LlvmToolchainVersion::V23.version_banner_tag(),
        "[MLIR/LLVM 23]"
    );
    assert_eq!(
        LlvmToolchainVersion::V20.dwarf_producer(),
        "coblang 0.0.2 [MLIR/LLVM 20]"
    );
    assert_eq!(
        LlvmToolchainVersion::V23.dwarf_producer(),
        "coblang 0.0.2 [MLIR/LLVM 23]"
    );
    assert_eq!(
        LlvmToolchainVersion::V20.info_compiler_label(),
        "coblang MLIR/LLVM 20 COBOL compiler"
    );
    assert_eq!(
        LlvmToolchainVersion::V23.info_compiler_label(),
        "coblang MLIR/LLVM 23 COBOL compiler"
    );
    assert_eq!(
        LlvmToolchainVersion::V20.func_passthrough_attr_key(),
        "passthrough"
    );
    assert_eq!(
        LlvmToolchainVersion::V23.func_passthrough_attr_key(),
        "llvm.passthrough"
    );
    assert_eq!(
        LlvmToolchainVersion::V20.info_backend_line(),
        "  backend          : MLIR + LLVM 20 native codegen"
    );
    assert_eq!(
        LlvmToolchainVersion::V23.info_backend_line(),
        "  backend          : MLIR + LLVM 23 native codegen"
    );
    core::hint::black_box(Ok(()))
}

/// Exercises [`LlvmToolchainVersion`] major-number, `llvm-config --version`, and selector parsers.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn llvm_toolchain_version_domain_roundtrip() -> Result<()> {
    assert_eq!(
        LlvmToolchainVersion::from_major(20)?,
        LlvmToolchainVersion::V20
    );
    assert_eq!(
        LlvmToolchainVersion::from_major(23)?,
        LlvmToolchainVersion::V23
    );
    assert!(LlvmToolchainVersion::from_major(21).is_err());
    assert_eq!(
        LlvmToolchainVersion::parse_llvm_config_version("20.1.8\n")?,
        LlvmToolchainVersion::V20
    );
    assert_eq!(
        LlvmToolchainVersion::parse_llvm_config_version("23.1.6git")?,
        LlvmToolchainVersion::V23
    );
    assert!(LlvmToolchainVersion::parse_llvm_config_version("20").is_err());
    assert!(LlvmToolchainVersion::parse_llvm_config_version("xx.1.0").is_err());
    assert!(LlvmToolchainVersion::parse_llvm_config_version("22.1.8").is_err());
    for sel20 in ["20", "llvm-20", "LLVM20", "mlir-20", "mlir20"] {
        assert_eq!(
            LlvmToolchainVersion::parse_selector(sel20)?,
            LlvmToolchainVersion::V20
        );
    }
    for sel23 in [" 23 ", "llvm-23", "LLVM23", "mlir-23", "mlir23"] {
        assert_eq!(
            LlvmToolchainVersion::parse_selector(sel23)?,
            LlvmToolchainVersion::V23
        );
    }
    assert!(LlvmToolchainVersion::parse_selector("llvm-19").is_err());

    Ok(())
}

/// Exercises Phase 1 optimization domain types (`IoSlabCapacity`, `PackedByteLen`,
/// `SpeedupRatioCeiling`, `LlvmPassPipelinePreset`, and `StorageLinkageScope`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn optimization_and_benchmark_domain_types_roundtrip() -> Result<()> {
    assert_eq!(IoSlabCapacity::DEFAULT_64_KIB.get(), 65_536);
    assert_eq!(IoSlabCapacity::try_new(64)?.get(), 64);
    assert_eq!(IoSlabCapacity::try_new(1_048_576)?.get(), 1_048_576);
    assert!(IoSlabCapacity::try_new(63).is_err());
    assert!(IoSlabCapacity::try_new(1_048_577).is_err());

    let p1 = PackedByteLen::try_new(1)?;
    assert_eq!(p1.get(), 1);
    assert_eq!(p1.max_decimal_digits(), 1);
    assert!(p1.fits_in_i128());

    let p19 = PackedByteLen::try_new(19)?;
    assert_eq!(p19.max_decimal_digits(), 37);
    assert!(p19.fits_in_i128());

    let p20 = PackedByteLen::try_new(20)?;
    assert_eq!(p20.max_decimal_digits(), 39);
    assert!(!p20.fits_in_i128());
    assert_eq!(PackedByteLen::try_new(32)?.get(), 32);
    assert!(PackedByteLen::try_new(0).is_err());
    assert!(PackedByteLen::try_new(33).is_err());

    let ceil = SpeedupRatioCeiling::try_new(1.0)?;
    assert!((ceil.get() - 1.0).abs() < f64::EPSILON);
    assert!(!ceil.is_exceeded_by(0.85));
    assert!(!ceil.is_exceeded_by(1.0));
    assert!(ceil.is_exceeded_by(1.01));
    assert!(ceil.is_exceeded_by(f64::NAN));
    assert!(ceil.is_exceeded_by(f64::INFINITY));
    assert!(SpeedupRatioCeiling::try_new(0.0).is_err());
    assert!(SpeedupRatioCeiling::try_new(-0.5).is_err());
    assert!(SpeedupRatioCeiling::try_new(f64::NAN).is_err());
    assert!(SpeedupRatioCeiling::try_new(f64::INFINITY).is_err());

    assert_eq!(
        LlvmPassPipelinePreset::from_opt_level(OptimizationLevel::O0).pipeline_str(),
        None
    );
    assert_eq!(
        LlvmPassPipelinePreset::from_opt_level(OptimizationLevel::O1).pipeline_str(),
        Some("default<O1>")
    );
    assert_eq!(
        LlvmPassPipelinePreset::from_opt_level(OptimizationLevel::O2).pipeline_str(),
        Some("default<O2>")
    );
    assert_eq!(
        LlvmPassPipelinePreset::from_opt_level(OptimizationLevel::O3).pipeline_str(),
        Some("default<O3>")
    );
    assert_eq!(
        LlvmPassPipelinePreset::from_opt_level(OptimizationLevel::Os).pipeline_str(),
        Some("default<O2>")
    );
    assert!(!LlvmPassPipelinePreset::DefaultO2.requires_optsize_attr());
    assert!(LlvmPassPipelinePreset::DefaultOs.requires_optsize_attr());

    assert!(StorageLinkageScope::ModuleInternalSingleImage.is_module_internal());
    assert!(!StorageLinkageScope::ExternallyVisibleShared.is_module_internal());
    Ok(())
}

/// Exercises MSVC, target-triple, data-model, linker/compiler, debug-info, CPU, LTO, and stack-reserve types.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn msvc_target_and_lto_domain_types_roundtrip() -> Result<()> {
    assert_eq!(
        TargetOsFamily::from_target_triple("x86_64-pc-windows-msvc"),
        TargetOsFamily::Windows
    );
    assert_eq!(
        TargetOsFamily::from_target_triple("aarch64-apple-darwin"),
        TargetOsFamily::MacOs
    );
    assert_eq!(
        TargetOsFamily::from_target_triple("arm64-apple-macosx15.0.0"),
        TargetOsFamily::MacOs
    );
    assert_eq!(
        TargetOsFamily::from_target_triple("x86_64-unknown-linux-gnu"),
        TargetOsFamily::Linux
    );
    assert_eq!(
        TargetOsFamily::from_target_triple("x86_64-unknown-freebsd"),
        TargetOsFamily::OtherUnix
    );

    assert_eq!(TargetOsFamily::Windows.default_exe_extension(), "exe");
    assert_eq!(TargetOsFamily::Linux.default_exe_extension(), "");
    assert_eq!(TargetOsFamily::Windows.default_module_extension(), "dll");
    assert_eq!(TargetOsFamily::MacOs.default_module_extension(), "dylib");
    assert_eq!(TargetOsFamily::Linux.default_module_extension(), "so");
    assert_eq!(TargetOsFamily::Windows.default_object_extension(), "obj");
    assert_eq!(TargetOsFamily::MacOs.default_object_extension(), "o");

    assert_eq!(
        TargetObjectFormat::from_target_triple("x86_64-pc-windows-msvc"),
        TargetObjectFormat::Coff
    );
    assert_eq!(
        TargetObjectFormat::from_target_triple("aarch64-apple-darwin"),
        TargetObjectFormat::MachO
    );
    assert_eq!(
        TargetObjectFormat::from_target_triple("x86_64-unknown-linux-gnu"),
        TargetObjectFormat::Elf
    );
    assert!(TargetObjectFormat::Coff.is_coff());
    assert!(!TargetObjectFormat::Elf.is_coff());

    assert_eq!(
        TargetArch::from_target_triple("x86_64-pc-windows-msvc"),
        TargetArch::X86_64
    );
    assert_eq!(
        TargetArch::from_target_triple("amd64-unknown-freebsd"),
        TargetArch::X86_64
    );
    assert_eq!(
        TargetArch::from_target_triple("aarch64-pc-windows-msvc"),
        TargetArch::Aarch64
    );
    assert_eq!(
        TargetArch::from_target_triple("arm64-apple-darwin"),
        TargetArch::Aarch64
    );
    assert_eq!(
        TargetArch::from_target_triple("riscv64gc-unknown-linux-gnu"),
        TargetArch::Riscv64
    );
    assert_eq!(
        TargetArch::from_target_triple("sparc64-unknown-linux-gnu"),
        TargetArch::Other
    );
    assert_eq!(TargetArch::X86_64.msvc_machine_flag(), "/MACHINE:X64");
    assert_eq!(TargetArch::Other.msvc_machine_flag(), "/MACHINE:X64");
    assert_eq!(TargetArch::Aarch64.msvc_machine_flag(), "/MACHINE:ARM64");

    assert_eq!(
        TargetDataModel::from_target_triple("x86_64-pc-windows-msvc"),
        TargetDataModel::Llp64
    );
    assert_eq!(
        TargetDataModel::from_target_triple("x86_64-unknown-linux-gnu"),
        TargetDataModel::Lp64
    );
    assert_eq!(TargetDataModel::Llp64.c_long_byte_width(), 4);
    assert_eq!(TargetDataModel::Lp64.c_long_byte_width(), 8);

    assert!(!LinkerFlavor::UnixCc.is_msvc_style());
    assert!(LinkerFlavor::MsvcLink.is_msvc_style());
    assert!(LinkerFlavor::LldLink.is_msvc_style());

    assert!(!CCompilerFlavor::PosixCc.is_msvc_style());
    assert!(CCompilerFlavor::MsvcCl.is_msvc_style());
    assert!(CCompilerFlavor::ClangCl.is_msvc_style());
    core::hint::black_box(Ok(()))
}

/// Exercises runtime link strategy, CRT linkage, debug-info format, CPU target, LTO, and stack-reserve types.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn msvc_crt_debug_cpu_lto_and_stack_roundtrip() -> Result<()> {
    assert_ne!(
        RuntimeLinkStrategy::DynamicRuntime,
        RuntimeLinkStrategy::StaticRuntime
    );
    assert_ne!(
        RuntimeLinkStrategy::StaticRuntime,
        RuntimeLinkStrategy::CrossLangThinLto
    );

    assert_eq!(MsvcCrtLinkage::DynamicMd.cl_flag(), "/MD");
    assert_eq!(MsvcCrtLinkage::StaticMt.cl_flag(), "/MT");

    assert_eq!(
        DebugInfoFormat::default_for_object_format(TargetObjectFormat::Coff),
        DebugInfoFormat::CodeViewPdb
    );
    assert_eq!(
        DebugInfoFormat::default_for_object_format(TargetObjectFormat::Elf),
        DebugInfoFormat::DwarfV4
    );
    assert_eq!(DebugInfoFormat::None.label(), "None");
    assert_eq!(DebugInfoFormat::DwarfV4.label(), "DWARF-v4");
    assert_eq!(DebugInfoFormat::DwarfV5.label(), "DWARF-v5");
    assert_eq!(DebugInfoFormat::CodeViewPdb.label(), "CodeView-PDB");

    assert_eq!(
        TargetCpuSpec::parse_cli_value("native")?,
        TargetCpuSpec::NativeHost
    );
    assert_eq!(
        TargetCpuSpec::parse_cli_value("baseline")?,
        TargetCpuSpec::BaselineForTriple
    );
    assert_eq!(
        TargetCpuSpec::parse_cli_value("default")?,
        TargetCpuSpec::BaselineForTriple
    );
    assert_eq!(
        TargetCpuSpec::parse_cli_value(" x86-64-v3 ")?,
        TargetCpuSpec::ExplicitCpu(String::from("x86-64-v3"))
    );
    assert!(TargetCpuSpec::parse_cli_value("   ").is_err());
    assert!(TargetCpuSpec::parse_cli_value("bad\0cpu").is_err());

    assert_eq!(LtoMode::parse_cli_flag("-fno-lto")?, LtoMode::Disabled);
    assert_eq!(LtoMode::parse_cli_flag("-flto=thin")?, LtoMode::Thin);
    assert_eq!(LtoMode::parse_cli_flag("-flto")?, LtoMode::Fat);
    assert_eq!(LtoMode::parse_cli_flag("-flto=full")?, LtoMode::Fat);
    assert_eq!(LtoMode::parse_cli_flag("-flto=fat")?, LtoMode::Fat);
    assert!(LtoMode::parse_cli_flag("-flto=bogus").is_err());
    assert_eq!(LtoMode::Disabled.label(), "NoLTO");
    assert_eq!(LtoMode::Thin.label(), "ThinLTO");
    assert_eq!(LtoMode::Fat.label(), "FatLTO");

    assert_eq!(StackReserveBytes::DEFAULT_8_MIB.get(), 8_388_608);
    assert_eq!(
        StackReserveBytes::DEFAULT_8_MIB.to_msvc_link_arg(),
        "/STACK:8388608"
    );
    assert_eq!(
        StackReserveBytes::DEFAULT_8_MIB.to_wasm_page_aligned_bytes(),
        8_388_608
    );
    assert_eq!(
        StackReserveBytes::DEFAULT_8_MIB.to_wasm_ld_z_arg(),
        "stack-size=8388608"
    );
    assert_eq!(
        StackReserveBytes::try_new(65_537)?.to_wasm_page_aligned_bytes(),
        131_072
    );
    assert_eq!(StackReserveBytes::try_new(65_536)?.get(), 65_536);
    assert_eq!(
        StackReserveBytes::try_new(1_073_741_824)?.get(),
        1_073_741_824
    );
    assert!(StackReserveBytes::try_new(65_535).is_err());
    assert!(StackReserveBytes::try_new(1_073_741_825).is_err());
    Ok(())
}

/// Exercises WebAssembly target classification, `PointerByteWidth`, `Ilp32` data model, and `-Oz` pass presets.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn wasm_target_classification_and_oz_roundtrip() -> Result<()> {
    let oz_preset = LlvmPassPipelinePreset::from_opt_level(OptimizationLevel::Oz);
    assert_eq!(oz_preset, LlvmPassPipelinePreset::DefaultOz);
    assert_eq!(oz_preset.pipeline_str(), Some("default<O2>"));
    assert!(oz_preset.requires_optsize_attr());
    assert!(oz_preset.requires_minsize_attr());
    assert!(!LlvmPassPipelinePreset::DefaultOs.requires_minsize_attr());

    assert_eq!(
        PointerByteWidth::from_target_triple("wasm32-wasip1"),
        PointerByteWidth::Bytes4
    );
    assert_eq!(
        PointerByteWidth::from_target_triple("wasm64-unknown-unknown"),
        PointerByteWidth::Bytes8
    );
    assert_eq!(
        (
            PointerByteWidth::Bytes4.as_u8(),
            PointerByteWidth::Bytes4.as_u32(),
            PointerByteWidth::Bytes4.as_usize(),
            PointerByteWidth::Bytes4.bit_width()
        ),
        (4, 4, 4, 32)
    );
    assert_eq!(
        (
            PointerByteWidth::Bytes8.as_u8(),
            PointerByteWidth::Bytes8.as_u32(),
            PointerByteWidth::Bytes8.as_usize(),
            PointerByteWidth::Bytes8.bit_width()
        ),
        (8, 8, 8, 64)
    );

    assert_eq!(
        TargetOsFamily::from_target_triple("wasm32-wasip1"),
        TargetOsFamily::Wasi
    );
    assert_eq!(
        TargetOsFamily::from_target_triple("wasm32-wasip2"),
        TargetOsFamily::Wasi
    );
    assert_eq!(
        TargetOsFamily::from_target_triple("wasm32-unknown-unknown"),
        TargetOsFamily::WasmFreestanding
    );
    assert_eq!(
        TargetOsFamily::from_target_triple("wasm64-unknown-unknown"),
        TargetOsFamily::WasmFreestanding
    );
    for os in [TargetOsFamily::Wasi, TargetOsFamily::WasmFreestanding] {
        assert!(os.is_wasm_family());
        assert_eq!(os.default_exe_extension(), "wasm");
        assert_eq!(os.default_module_extension(), "wasm");
        assert_eq!(os.default_object_extension(), "o");
    }
    assert!(!TargetOsFamily::Linux.is_wasm_family());
    assert_eq!(
        TargetObjectFormat::from_target_triple("wasm32-wasip1"),
        TargetObjectFormat::Wasm
    );
    assert_eq!(
        TargetObjectFormat::from_target_triple("wasm32-unknown-unknown"),
        TargetObjectFormat::Wasm
    );
    assert!(TargetObjectFormat::Wasm.is_wasm());
    assert!(!TargetObjectFormat::Elf.is_wasm());
    assert_eq!(
        DebugInfoFormat::default_for_object_format(TargetObjectFormat::Wasm),
        DebugInfoFormat::DwarfV4
    );
    core::hint::black_box(Ok(()))
}

/// Exercises `TargetArch`, `TargetDataModel::Ilp32`, `LinkerFlavor::WasmLd`, `WasmTargetTripleKind`, and `WasmExecutionModel`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_arch_data_model_and_execution_model_roundtrip() -> Result<()> {
    assert_eq!(
        TargetArch::from_target_triple("wasm32-wasip1"),
        TargetArch::Wasm32
    );
    assert_eq!(
        TargetArch::from_target_triple("wasm64-unknown-unknown"),
        TargetArch::Wasm64
    );
    assert!(TargetArch::Wasm32.is_wasm());
    assert!(TargetArch::Wasm64.is_wasm());
    assert!(!TargetArch::X86_64.is_wasm());
    assert_eq!(TargetArch::Wasm32.msvc_machine_flag(), "/MACHINE:X64");
    assert_eq!(TargetArch::Wasm64.msvc_machine_flag(), "/MACHINE:X64");

    assert_eq!(
        TargetDataModel::from_target_triple("wasm32-wasip1"),
        TargetDataModel::Ilp32
    );
    assert_eq!(
        TargetDataModel::from_target_triple("wasm64-unknown-unknown"),
        TargetDataModel::Lp64
    );
    assert_eq!(TargetDataModel::Ilp32.c_long_byte_width(), 4);
    assert_eq!(
        TargetDataModel::Ilp32.pointer_byte_width(),
        PointerByteWidth::Bytes4
    );
    assert_eq!(TargetDataModel::Ilp32.usize_bit_width(), 32);
    assert_eq!(
        TargetDataModel::Lp64.pointer_byte_width(),
        PointerByteWidth::Bytes8
    );
    assert_eq!(TargetDataModel::Llp64.usize_bit_width(), 64);
    assert!(LinkerFlavor::WasmLd.is_wasm_ld());
    assert!(!LinkerFlavor::WasmLd.is_msvc_style());
    assert!(!LinkerFlavor::UnixCc.is_wasm_ld());

    for &kind in WasmTargetTripleKind::ALL {
        assert_eq!(
            WasmTargetTripleKind::parse_triple(kind.canonical_triple_str())?,
            kind
        );
        assert_ne!(kind.llvm_target_triple_str(), "");
    }
    assert_eq!(
        WasmTargetTripleKind::parse_triple("wasm32-wasi")?,
        WasmTargetTripleKind::Wasm32Wasip1
    );
    assert_eq!(
        WasmTargetTripleKind::parse_triple("wasm32-wasi-threads")?,
        WasmTargetTripleKind::Wasm32Wasip1Threads
    );
    assert!(WasmTargetTripleKind::Wasm64UnknownUnknown.is_memory64());
    assert!(!WasmTargetTripleKind::Wasm32Wasip1.is_memory64());
    assert!(WasmTargetTripleKind::Wasm32Wasip1Threads.is_threaded());
    assert!(!WasmTargetTripleKind::Wasm32Wasip1.is_threaded());
    assert!(WasmTargetTripleKind::parse_triple("x86_64-unknown-linux-gnu").is_err());

    assert_eq!(
        WasmExecutionModel::default_for_target(WasmTargetTripleKind::Wasm32Wasip1, false),
        WasmExecutionModel::WasiCommand
    );
    assert_eq!(
        WasmExecutionModel::default_for_target(WasmTargetTripleKind::Wasm32Wasip1, true),
        WasmExecutionModel::WasiReactor
    );
    assert_eq!(
        WasmExecutionModel::default_for_target(WasmTargetTripleKind::Wasm32Wasip2, false),
        WasmExecutionModel::WasiP2Component
    );
    assert_eq!(
        WasmExecutionModel::default_for_target(WasmTargetTripleKind::Wasm32Wasip2, true),
        WasmExecutionModel::WasiReactor
    );
    assert_eq!(
        WasmExecutionModel::default_for_target(WasmTargetTripleKind::Wasm32UnknownUnknown, false),
        WasmExecutionModel::FreestandingReactor
    );
    assert!(WasmExecutionModel::WasiCommand.requires_command_main());
    assert!(WasmExecutionModel::WasiP2Component.requires_command_main());
    assert!(!WasmExecutionModel::WasiReactor.requires_command_main());
    assert!(!WasmExecutionModel::FreestandingReactor.requires_command_main());
    Ok(())
}

/// Exercises `WasmFeatureProfile`, `WasmFeatureSet`, `WasmOptMode`, and `WasmMemoryPages` bounds.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_feature_profiles_and_memory_pages_roundtrip() -> Result<()> {
    for (cli, expected) in [
        ("mvp", WasmFeatureProfile::Mvp),
        ("modern", WasmFeatureProfile::ModernBaseline),
        ("max-perf", WasmFeatureProfile::HighPerfSimdTailCall),
        ("threads", WasmFeatureProfile::ThreadsSharedMem),
        ("memory64", WasmFeatureProfile::Memory64Simd),
    ] {
        assert_eq!(WasmFeatureProfile::parse_cli_value(cli)?, expected);
    }
    assert!(WasmFeatureProfile::parse_cli_value("invalid-profile").is_err());

    for (triple_kind, opt, expected) in [
        (
            WasmTargetTripleKind::Wasm64UnknownUnknown,
            OptimizationLevel::O0,
            WasmFeatureProfile::Memory64Simd,
        ),
        (
            WasmTargetTripleKind::Wasm32Wasip1Threads,
            OptimizationLevel::O0,
            WasmFeatureProfile::ThreadsSharedMem,
        ),
        (
            WasmTargetTripleKind::Wasm32Wasip1,
            OptimizationLevel::O3,
            WasmFeatureProfile::HighPerfSimdTailCall,
        ),
        (
            WasmTargetTripleKind::Wasm32Wasip1,
            OptimizationLevel::Oz,
            WasmFeatureProfile::ModernBaseline,
        ),
    ] {
        assert_eq!(
            WasmFeatureProfile::default_for_target(triple_kind, opt),
            expected
        );
    }

    let mvp_set = WasmFeatureSet::from_profile(WasmFeatureProfile::Mvp);
    assert_eq!(mvp_set.to_llvm_feature_csv(), "");
    assert_eq!(mvp_set.to_wasm_opt_flags(), Vec::<&str>::new());

    let mut set = WasmFeatureSet::from_profile(WasmFeatureProfile::ThreadsSharedMem);
    assert!(set.contains(WasmSubtargetFeature::Atomics));
    assert!(
        WasmFeatureSet::from_profile(WasmFeatureProfile::Memory64Simd)
            .contains(WasmSubtargetFeature::Memory64)
    );
    for flag in [
        "-mbulk-memory",
        "-mno-bulk-memory",
        "-msign-ext",
        "-mno-sign-ext",
        "-mmutable-globals",
        "-mno-mutable-globals",
        "-mnontrapping-fptoint",
        "-mno-nontrapping-fptoint",
        "-mmultivalue",
        "-mno-multivalue",
        "-mextended-const",
        "-mno-extended-const",
        "-mreference-types",
        "-mno-reference-types",
        "-msimd128",
        "-mno-simd128",
        "-mrelaxed-simd",
        "-mno-relaxed-simd",
        "-mtail-call",
        "-mno-tail-call",
        "-matomics",
        "-mno-atomics",
        "-mexception-handling",
        "-mno-exception-handling",
        "-mmemory64",
        "-mno-memory64",
    ] {
        assert!(set.apply_cli_toggle(flag));
    }
    assert!(!set.apply_cli_toggle("-mavx512f"));
    for &feat in WasmSubtargetFeature::ALL {
        set.enable(feat);
    }
    assert_eq!(
        set.to_wasm_opt_flags().len(),
        WasmSubtargetFeature::ALL.len()
    );
    assert!(set.to_llvm_feature_csv().contains("+relaxed-simd"));
    assert_ne!(WasmOptMode::Auto, WasmOptMode::Required);
    assert_ne!(WasmOptMode::Required, WasmOptMode::Disabled);
    Ok(())
}

/// Exercises `WasmMemoryPages` validation and byte calculations across `Wasm32` and `Wasm64`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_memory_pages_bounds_roundtrip() -> Result<()> {
    assert_eq!(WasmMemoryPages::DEFAULT_WASM32.initial_pages(), 256);
    assert_eq!(WasmMemoryPages::DEFAULT_WASM32.max_pages(), 16_384);
    assert_eq!(
        WasmMemoryPages::DEFAULT_WASM32.initial_bytes(),
        256 * 65_536
    );
    assert_eq!(WasmMemoryPages::DEFAULT_WASM32.max_bytes(), 16_384 * 65_536);
    assert!(!WasmMemoryPages::DEFAULT_WASM32.is_memory64());
    assert!(WasmMemoryPages::DEFAULT_WASM64.is_memory64());
    assert_eq!(
        WasmMemoryPages::try_new(1, 65_536, false)?.max_pages(),
        65_536
    );
    assert_eq!(
        WasmMemoryPages::try_new(1, 131_072, true)?.max_pages(),
        131_072
    );
    assert!(WasmMemoryPages::try_new(0, 16, false).is_err());
    assert!(WasmMemoryPages::try_new(32, 16, false).is_err());
    assert!(WasmMemoryPages::try_new(1, 65_537, false).is_err());
    assert!(WasmMemoryPages::try_new(1, 262_145, true).is_err());
    Ok(())
}
