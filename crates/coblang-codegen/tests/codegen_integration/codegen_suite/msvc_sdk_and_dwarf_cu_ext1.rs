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
