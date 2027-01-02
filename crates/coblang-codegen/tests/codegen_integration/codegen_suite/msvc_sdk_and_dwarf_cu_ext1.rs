//! Split test slice `msvc_sdk_and_dwarf_cu_ext1` for `codegen_suite`.

use super::*;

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

/// Verifies link-time vs dynamic-load-time runtime locator resolution for split Windows SDKs.
///
/// Exercises `<sdk>/bin/coblang_rt.dll` + `<sdk>/lib/coblang_rt.dll.lib` sibling discovery,
/// SDK root overrides, zero-config `current_exe` discovery, and non-escaping negative paths.
///
/// # Errors
///
/// Returns [`CoblangError`] if temporary directory creation or expected runtime resolution fails.
///
/// # Panics
///
/// Panics if any locator assertion fails.
#[test]
fn split_windows_sdk_bin_lib_runtime_locator_parity() -> Result<()> {
    use coblang_codegen::{
        has_runtime_dso, has_runtime_lib, locate_runtime_dso_dir, locate_runtime_lib_dir,
    };

    let dir = make_temp_dir()?;
    let sdk_root = dir.join("coblang-v0.0.2-x86_64-pc-windows-msvc");
    let sdk_bin = sdk_root.join("bin");
    let sdk_lib = sdk_root.join("lib");
    fs::create_dir_all(&sdk_bin)?;
    fs::create_dir_all(&sdk_lib)?;
    fs::write(sdk_bin.join("coblang.exe"), b"MZ")?;
    fs::write(sdk_bin.join("cobcrun-shim.exe"), b"MZ")?;
    fs::write(sdk_bin.join("coblang_rt.dll"), b"MZ_DLL")?;
    fs::write(sdk_lib.join("coblang_rt.dll.lib"), b"IMPLIB")?;
    fs::write(sdk_lib.join("coblang_rt.lib"), b"STATICLIB")?;

    assert!(!has_runtime_lib(&sdk_bin));
    assert!(has_runtime_dso(&sdk_bin));
    assert!(has_runtime_lib(&sdk_lib));
    assert!(!has_runtime_dso(&sdk_lib));

    // Explicit `COBLANG_RT_LIB_DIR` pointing at `<sdk>/lib`, `<sdk>/bin`, or `<sdk>` root:
    assert_eq!(locate_runtime_lib_dir(Some(&sdk_lib), None, &[])?, sdk_lib);
    assert_eq!(locate_runtime_dso_dir(Some(&sdk_lib), None, &[])?, sdk_bin);
    assert_eq!(locate_runtime_lib_dir(Some(&sdk_bin), None, &[])?, sdk_lib);
    assert_eq!(locate_runtime_dso_dir(Some(&sdk_bin), None, &[])?, sdk_bin);
    assert_eq!(locate_runtime_lib_dir(Some(&sdk_root), None, &[])?, sdk_lib);
    assert_eq!(locate_runtime_dso_dir(Some(&sdk_root), None, &[])?, sdk_bin);

    // Zero-config unpacked SDK auto-discovery from `<sdk>/bin/coblang.exe` & `cobcrun-shim.exe`:
    assert_eq!(
        locate_runtime_lib_dir(None, Some(&sdk_bin.join("coblang.exe")), &[])?,
        sdk_lib
    );
    assert_eq!(
        locate_runtime_dso_dir(None, Some(&sdk_bin.join("cobcrun-shim.exe")), &[])?,
        sdk_bin
    );

    // Negative cases: empty path (`file_name() == None`) and non-`bin`/`lib` sibling directory:
    assert!(locate_runtime_lib_dir(Some(std::path::Path::new("")), None, &[]).is_err());
    assert!(locate_runtime_dso_dir(Some(&sdk_root.join("nonexistent_sub")), None, &[]).is_err());

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}
