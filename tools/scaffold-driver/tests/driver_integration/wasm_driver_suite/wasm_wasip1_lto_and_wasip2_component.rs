//! Split test slice `wasm_wasip1_lto_and_wasip2_component` for `wasm_driver_suite`.

use super::*;

/// Verifies that `-fwasm-preinit` links and exports `wizer.initialize` in the emitted `.wasm` module.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_preinit_wizer_initialize_export_link() -> Result<()> {
    let tmp = make_temp_dir()?;
    fs::write(
        tmp.join("pre.cob"),
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. PREW.\nPROCEDURE DIVISION.\nGOBACK.\n",
    )?;
    let stub_asm = build_freestanding_rt_stub_asm("i32");
    let stub_obj =
        assemble_inline_asm_to_object(&stub_asm, "wasm32-unknown-unknown", OptimizationLevel::O2)?;
    let sys_dir = tmp.join("sys_pre");
    fs::create_dir_all(&sys_dir)?;
    fs::write(
        sys_dir.join("libcoblang_rt.a"),
        build_minimal_ar_archive("rt.o", stub_obj.as_bytes()),
    )?;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-m",
                "-free",
                "--target=wasm32-unknown-unknown",
                "--wasm-sysroot",
                &sys_dir.display().to_string(),
                "-fwasm-preinit",
                "-O2",
                "-fno-wasm-opt",
                "pre.cob",
                "-o",
                "pre.wasm",
            ]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    let wasm_bytes = fs::read(tmp.join("pre.wasm"))?;
    assert!(
        wasm_bytes
            .windows(b"wizer.initialize".len())
            .any(|w| w == b"wizer.initialize"),
        "expected `wizer.initialize` export in -fwasm-preinit binary"
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Verifies whole-program cross-language `ThinLTO` (`-O3 -flto=thin`) against `libcoblang_rt_lto.a`
/// on `wasm32-wasip1` and executes the resulting dead-stripped `.wasm` binary under `wasmtime`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm32_wasip1_cross_language_lto_link_and_wasmtime_execution() -> Result<()> {
    let lto_sysroot = coblang_codegen::discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32Wasip1,
        coblang_common::LtoMode::Thin,
        None,
        std::env::current_exe().ok().as_deref(),
        &|k| std::env::var(k).ok(),
        &coblang_codegen::HostWasmFsProbe,
    );
    let (Ok(sys), Some(wasmtime_bin)) = (lto_sysroot, find_host_wasmtime()) else {
        return Ok(());
    };
    if sys
        .runtime_archive
        .file_name()
        .is_none_or(|n| n != "libcoblang_rt_lto.a")
    {
        return Ok(());
    }
    let tmp = make_temp_dir()?;
    fs::write(
        tmp.join("lto_app.cob"),
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. LTO-APP.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 WS-X PIC S9(7)V99 COMP-3 VALUE +314.15.\nPROCEDURE DIVISION.\nADD 85.85 TO WS-X.\nDISPLAY 'LTO=' WS-X.\nSTOP RUN.\n",
    )?;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-x",
                "-free",
                "--target=wasm32-wasip1",
                "-O3",
                "-flto=thin",
                "-fno-wasm-opt",
                "lto_app.cob",
                "-o",
                "lto_app.wasm"
            ]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    let run_out = std::process::Command::new(&wasmtime_bin)
        .args(["run", "-W", "tail-call=y", "-W", "simd=y"])
        .arg(tmp.join("lto_app.wasm"))
        .output()?;
    assert!(run_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run_out.stdout).trim(),
        "LTO=+0000400.00"
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers `\0asm` header detection, `wasmtime` binary probing, and `cobcrun` `.wasm` module lookup.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_runtime_magic_wasmtime_and_cobcrun_discovery_coverage() -> Result<()> {
    use coblang_scaffold_driver::wasm_runtime::{
        has_wasm_magic_header, resolve_wasmtime_binary, resolve_wasmtime_with_candidates,
    };

    let tmp = make_temp_dir()?;
    assert!(!has_wasm_magic_header(&tmp.join("missing.wasm")));
    fs::write(tmp.join("short.bin"), b"\0a")?;
    assert!(!has_wasm_magic_header(&tmp.join("short.bin")));
    fs::write(tmp.join("elf.bin"), b"\x7fELF0000")?;
    assert!(!has_wasm_magic_header(&tmp.join("elf.bin")));
    fs::write(tmp.join("valid_hdr.wasm"), b"\0asm\x01\x00\x00\x00")?;
    assert!(has_wasm_magic_header(&tmp.join("valid_hdr.wasm")));

    let dir_a = tmp.join("bin_a");
    let dir_b = tmp.join("bin_b");
    fs::create_dir_all(&dir_a)?;
    fs::create_dir_all(&dir_b)?;
    let fake_wt = dir_a.join("wasmtime");
    let fake_wt_exe = dir_b.join("wasmtime.exe");
    fs::write(&fake_wt, b"stub")?;
    fs::write(&fake_wt_exe, b"stub")?;

    let padded = format!("  {}  ", fake_wt.display());
    assert_eq!(
        resolve_wasmtime_with_candidates(Some(&padded), &[]),
        Some(fake_wt.clone())
    );
    assert_eq!(
        resolve_wasmtime_with_candidates(
            Some("/no/such/wasmtime_bin"),
            core::slice::from_ref(&dir_a)
        ),
        None
    );
    assert_eq!(
        resolve_wasmtime_with_candidates(Some("   "), &[tmp.join("empty"), dir_a.clone()]),
        Some(fake_wt.clone())
    );
    assert_eq!(
        resolve_wasmtime_with_candidates(None, core::slice::from_ref(&dir_b)),
        Some(fake_wt_exe)
    );
    assert_eq!(resolve_wasmtime_with_candidates(None, &[]), None);

    assert_eq!(
        resolve_wasmtime_binary(&[(
            String::from("COBLANG_WASMTIME"),
            fake_wt.display().to_string(),
        )]),
        Some(fake_wt)
    );
    assert_eq!(
        resolve_wasmtime_binary(&[
            (
                String::from("COBLANG_WASMTIME"),
                String::from("/no/such/wasmtime"),
            ),
            (String::from("PATH"), dir_a.display().to_string()),
        ]),
        None
    );
    assert!(
        resolve_wasmtime_binary(&[
            (String::from("COBLANG_WASMTIME"), String::new()),
            (String::from("PATH"), dir_a.display().to_string()),
        ])
        .is_some()
    );

    assert_home_wasmtime_and_cobcrun_lookup(&tmp)?;
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Verifies `HOME`-based `.wasmtime/bin` discovery and `find_wasm_module_for_cobcrun` probing.
///
/// # Arguments
///
/// * `tmp` - Scratch directory containing `valid_hdr.wasm`.
///
/// # Errors
///
/// Propagates filesystem setup errors.
///
/// # Panics
///
/// Panics if `HOME` `wasmtime` discovery or `cobcrun` `.wasm` lookup mismatches expectations.
fn assert_home_wasmtime_and_cobcrun_lookup(tmp: &std::path::Path) -> Result<()> {
    use coblang_scaffold_driver::wasm_runtime::{
        find_wasm_module_for_cobcrun, resolve_wasmtime_binary,
    };

    let home_root = tmp.join("fake_home");
    let home_wt_dir = home_root.join(".wasmtime").join("bin");
    fs::create_dir_all(&home_wt_dir)?;
    let home_wt_bin = home_wt_dir.join(if cfg!(windows) {
        "wasmtime.exe"
    } else {
        "wasmtime"
    });
    fs::write(&home_wt_bin, b"stub")?;
    let resolved_home_wt = resolve_wasmtime_binary(&[
        (String::from("COBLANG_WASMTIME"), String::new()),
        (String::from("HOME"), home_root.display().to_string()),
        (String::from("PATH"), String::new()),
    ]);
    assert!(
        resolved_home_wt
            .as_deref()
            .is_some_and(std::path::Path::is_file)
    );
    assert_eq!(
        find_wasm_module_for_cobcrun("valid_hdr.wasm", &[], tmp),
        Some(tmp.join("valid_hdr.wasm"))
    );
    let mod_dir = tmp.join("mods");
    fs::create_dir_all(&mod_dir)?;
    fs::write(mod_dir.join("SUBMOD.so"), b"\0asm\x01\x00\x00\x00")?;
    fs::write(mod_dir.join("notwasm.wasm"), b"TEXT")?;
    let found_sub = find_wasm_module_for_cobcrun("submod", core::slice::from_ref(&mod_dir), tmp);
    assert!(found_sub.as_deref().is_some_and(|p| {
        p.parent() == Some(mod_dir.as_path())
            && p.file_name()
                .and_then(std::ffi::OsStr::to_str)
                .is_some_and(|n| n.eq_ignore_ascii_case("SUBMOD.so"))
    }));
    assert_eq!(
        find_wasm_module_for_cobcrun("notwasm", core::slice::from_ref(&mod_dir), tmp),
        None
    );
    Ok(())
}

/// Covers reactor `--invoke` export resolution across components, commands, and reactors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn wasm_runtime_reactor_export_resolution_coverage() -> Result<()> {
    use coblang_scaffold_driver::wasm_runtime::resolve_wasm_reactor_invoke_export;
    use coblang_wasm::{
        WasmArtifactFormat, WasmExportEntry, WasmExternalKind, WasmFuncSignature, WasmValType,
    };

    let mk_exp = |name: &str,
                  kind: WasmExternalKind,
                  index: u32,
                  signature: Option<WasmFuncSignature>| WasmExportEntry {
        name: String::from(name),
        kind,
        index,
        signature,
    };
    let i32_sig = Some(WasmFuncSignature {
        params: Vec::new(),
        results: vec![WasmValType::I32],
    });
    let void_sig = Some(WasmFuncSignature {
        params: Vec::new(),
        results: Vec::new(),
    });
    let comp = sample_wasm_summary(WasmArtifactFormat::ComponentModel, Vec::new());
    assert_eq!(resolve_wasm_reactor_invoke_export(&comp, Some("APP")), None);

    let cmd_mod = sample_wasm_summary(
        WasmArtifactFormat::CoreModule,
        vec![mk_exp(
            "_start",
            WasmExternalKind::Func,
            0,
            void_sig.clone(),
        )],
    );
    assert_eq!(
        resolve_wasm_reactor_invoke_export(&cmd_mod, Some("APP")),
        None
    );

    let reactor = sample_wasm_summary(
        WasmArtifactFormat::CoreModule,
        vec![
            mk_exp("memory", WasmExternalKind::Memory, 0, None),
            mk_exp("_initialize", WasmExternalKind::Func, 1, void_sig),
            mk_exp("__wasm_call_ctors", WasmExternalKind::Func, 2, None),
            mk_exp("wizer.initialize", WasmExternalKind::Func, 3, None),
            mk_exp("cob_init", WasmExternalKind::Func, 4, None),
            mk_exp("coblang_rt_helper", WasmExternalKind::Func, 5, None),
            mk_exp("SUB_MOD", WasmExternalKind::Func, 6, i32_sig),
            mk_exp("VOID_MOD", WasmExternalKind::Func, 7, None),
        ],
    );
    assert_eq!(
        resolve_wasm_reactor_invoke_export(&reactor, Some("dir/sub-mod.wasm")),
        Some((String::from("SUB_MOD"), true))
    );
    assert_eq!(
        resolve_wasm_reactor_invoke_export(&reactor, Some("void-mod")),
        Some((String::from("VOID_MOD"), false))
    );
    assert_eq!(
        resolve_wasm_reactor_invoke_export(&reactor, Some("")),
        Some((String::from("SUB_MOD"), true))
    );
    let empty_reactor = sample_wasm_summary(
        WasmArtifactFormat::CoreModule,
        vec![mk_exp("_initialize", WasmExternalKind::Func, 0, None)],
    );
    assert_eq!(
        resolve_wasm_reactor_invoke_export(&empty_reactor, None),
        None
    );
    core::hint::black_box(Ok(()))
}

/// Covers Wasmtime preopen/CLI argument building and `--invoke` trailing return-line stripping.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn wasm_runtime_preopen_args_and_return_strip_coverage() -> Result<()> {
    use coblang_scaffold_driver::wasm_runtime::{
        WasmtimeInvocationPlan, append_preopen_dir_arg, build_wasmtime_run_args,
        build_wasmtime_run_args_with_ambient, strip_wasmtime_invoke_return_line,
    };

    let mut d_args = Vec::new();
    append_preopen_dir_arg(&mut d_args, std::path::Path::new(""), None);
    append_preopen_dir_arg(&mut d_args, std::path::Path::new("."), None);
    append_preopen_dir_arg(&mut d_args, std::path::Path::new("bad::dir"), Some("/tmp"));
    assert_eq!(d_args, [] as [String; 0]);
    append_preopen_dir_arg(&mut d_args, std::path::Path::new("/tmp"), Some("/tmp"));
    assert_eq!(d_args, vec![String::from("--dir=/tmp")]);
    append_preopen_dir_arg(&mut d_args, std::path::Path::new("/var/tmp"), Some("/tmp"));
    assert_eq!(d_args.len(), 3);

    let env_list = vec![
        (String::from("COB_FOO"), String::from("1")),
        (String::from("LANG"), String::from("C")),
        (String::new(), String::from("skip")),
        (String::from("BAD=KEY"), String::from("skip")),
        (String::from("BAD\0KEY"), String::from("skip")),
    ];
    let g_args = vec![String::from("arg1")];
    let cmd_plan = WasmtimeInvocationPlan {
        wasm_path: std::path::Path::new("prog.wasm"),
        argv0: Some("PROG"),
        guest_args: &g_args,
        env_vars: &env_list,
        cwd: std::path::Path::new("/work"),
        invoke_export: None,
    };
    let ambient = vec![
        (String::from("COB_BAR"), String::from("2")),
        (String::from("DD_IN"), String::from("in.dat")),
        (String::from("dd_out"), String::from("out.dat")),
        (String::from("TZ"), String::from("UTC")),
        (String::from("LANG"), String::from("OVERRIDDEN")),
        (String::from("IGNORED_HOST_VAR"), String::from("nope")),
    ];
    let built_amb = build_wasmtime_run_args_with_ambient(&cmd_plan, &ambient);
    assert!(built_amb.contains(&String::from("COB_BAR=2")));
    assert!(built_amb.contains(&String::from("DD_IN=in.dat")));
    assert!(built_amb.contains(&String::from("dd_out=out.dat")));
    assert!(built_amb.contains(&String::from("TZ=UTC")));
    assert!(!built_amb.contains(&String::from("LANG=OVERRIDDEN")));
    assert!(!built_amb.contains(&String::from("IGNORED_HOST_VAR=nope")));
    let built_cmd = build_wasmtime_run_args(&cmd_plan);
    assert!(built_cmd.contains(&String::from("--argv0")));
    assert!(built_cmd.contains(&String::from("COB_FOO=1")));
    let no_a0_plan = WasmtimeInvocationPlan {
        argv0: None,
        ..cmd_plan.clone()
    };
    assert!(!build_wasmtime_run_args(&no_a0_plan).contains(&String::from("--argv0")));
    let inv_plan = WasmtimeInvocationPlan {
        invoke_export: Some("SUB_MOD"),
        ..cmd_plan.clone()
    };
    assert!(build_wasmtime_run_args(&inv_plan).contains(&String::from("--invoke")));
    if let Ok(tmp_comp_dir) = make_temp_dir() {
        let comp_path = tmp_comp_dir.join("p2_comp.wasm");
        let _ignored = fs::write(&comp_path, b"\0asm\x0d\x00\x01\x00");
        let comp_plan = WasmtimeInvocationPlan {
            wasm_path: &comp_path,
            ..cmd_plan
        };
        let comp_args = build_wasmtime_run_args(&comp_plan);
        assert!(comp_args.contains(&String::from("cli-exit-with-code=y")));
        let _ignored = fs::remove_dir_all(&tmp_comp_dir);
    }

    assert_eq!(
        strip_wasmtime_invoke_return_line(b"0\n"),
        (b"".as_slice(), Some(0))
    );
    assert_eq!(
        strip_wasmtime_invoke_return_line(b"HI\r\n42\r\n"),
        (b"HI\r\n".as_slice(), Some(42))
    );
    assert_eq!(
        strip_wasmtime_invoke_return_line(b"7"),
        (b"".as_slice(), Some(7))
    );
    assert_eq!(
        strip_wasmtime_invoke_return_line(b"HI\n\xFF\n"),
        (b"HI\n\xFF\n".as_slice(), None)
    );
    assert_eq!(
        strip_wasmtime_invoke_return_line(b"NOT_INT\n"),
        (b"NOT_INT\n".as_slice(), None)
    );
    core::hint::black_box(Ok(()))
}

/// Covers `--emit-wit[=<path>]` and `--emit-js-glue[=<dir>]` across `-fsyntax-only`, `-c -o`, and stdin `-`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_sidecar_wit_and_js_glue_emission_coverage() -> Result<()> {
    let tmp = make_temp_dir()?;
    fs::write(tmp.join("sidecar_prog.cob"), WASM_FULL_RUNTIME_COBOL_SRC)?;
    let (mut out, mut err) = (Vec::new(), Vec::new());

    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-fsyntax-only",
                "-free",
                "--emit-wit",
                "--emit-js-glue",
                "sidecar_prog.cob"
            ]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    assert!(tmp.join("sidecar_prog.wit").is_file());
    assert!(tmp.join("sidecar_prog.mjs").is_file());
    assert!(tmp.join("sidecar_prog.d.ts").is_file());

    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-fsyntax-only",
                "-free",
                "-fwasm-preinit",
                "--emit-wit=custom/iface.wit",
                "--emit-js-glue=custom_glue",
                "sidecar_prog.cob",
            ]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    assert!(tmp.join("custom").join("iface.wit").is_file());
    assert!(tmp.join("custom_glue").join("sidecar_prog.mjs").is_file());

    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-c",
                "-free",
                "--target=wasm32-unknown-unknown",
                "--emit-wit",
                "--emit-js-glue",
                "sidecar_prog.cob",
                "-o",
                "sub_out/named_mod.o",
            ]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    assert!(tmp.join("sub_out").join("named_mod.wit").is_file());
    assert!(tmp.join("sub_out").join("named_mod.mjs").is_file());

    let mut stdin_bytes = WASM_E2E_COBOL_SRC.as_bytes();
    assert_eq!(
        coblang_scaffold_driver::pipeline::execute_compiler_driver_typed_with_stdin(
            DriverFlavor::Coblang,
            &svec(&["-fsyntax-only", "-free", "--emit-wit", "-"]),
            &[],
            &tmp,
            &mut stdin_bytes,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    assert!(tmp.join("a.wit").is_file());

    let mut stdin_bytes2 = WASM_E2E_COBOL_SRC.as_bytes();
    assert_eq!(
        coblang_scaffold_driver::pipeline::execute_compiler_driver_typed_with_stdin(
            DriverFlavor::Coblang,
            &svec(&["-fsyntax-only", "-free", "--emit-js-glue", "-"]),
            &[],
            &tmp,
            &mut stdin_bytes2,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    assert!(tmp.join("a.mjs").is_file());

    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers `maybe_package_wasm_component` fallback and error branches deterministically across all hosts.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_component_packaging_fallback_and_error_branches() -> Result<()> {
    use coblang_scaffold_driver::wasm_runtime::maybe_package_wasm_component;

    let tmp = make_temp_dir()?;
    let dummy_wasm = tmp.join("dummy.wasm");
    fs::write(&dummy_wasm, b"\0asm\x01\x00\x00\x00")?;

    let p_p1 = parse_driver_args(DriverFlavor::Coblang, &svec(&["-x", "a.cob"]))?;
    maybe_package_wasm_component(
        &p_p1,
        WasmTargetTripleKind::Wasm32Wasip1,
        &dummy_wasm,
        None,
        &|_| None,
    )?;

    let p_disabled = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-x", "-fno-wasm-component", "a.cob"]),
    )?;
    maybe_package_wasm_component(
        &p_disabled,
        WasmTargetTripleKind::Wasm32Wasip2,
        &dummy_wasm,
        None,
        &|_| None,
    )?;

    let p_mod = parse_driver_args(DriverFlavor::Coblang, &svec(&["-m", "a.cob"]))?;
    maybe_package_wasm_component(
        &p_mod,
        WasmTargetTripleKind::Wasm32Wasip2,
        &dummy_wasm,
        None,
        &|k| (k == "COBLANG_WASM_TOOLS").then(|| String::from("/no/such/wasm-tools")),
    )?;
    maybe_package_wasm_component(
        &p_p1,
        WasmTargetTripleKind::Wasm32Wasip2,
        &dummy_wasm,
        None,
        &|k| (k == "COBLANG_WASM_TOOLS").then(|| String::from("/no/such/wasm-tools")),
    )?;
    maybe_package_wasm_component(
        &p_p1,
        WasmTargetTripleKind::Wasm32Wasip2,
        &dummy_wasm,
        None,
        &|k| match k {
            "COBLANG_WASM_TOOLS" => Some(dummy_wasm.display().to_string()),
            "COBLANG_WASI_P2_ADAPTER" => Some(String::from("/no/such/adapter.wasm")),
            _ => None,
        },
    )?;

    let p_forced_reactor = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-m", "--wasm-component", "a.cob"]),
    )?;
    assert!(
        maybe_package_wasm_component(
            &p_forced_reactor,
            WasmTargetTripleKind::Wasm32Wasip1,
            &dummy_wasm,
            None,
            &|k| (k == "COBLANG_WASM_TOOLS").then(|| String::from("/no/such/wasm-tools")),
        )
        .is_err()
    );

    let p_forced = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-m", "-main", "--wasm-component", "a.cob"]),
    )?;
    assert!(
        maybe_package_wasm_component(
            &p_forced,
            WasmTargetTripleKind::Wasm32Wasip1,
            &dummy_wasm,
            None,
            &|k| (k == "COBLANG_WASM_TOOLS").then(|| String::from("/no/such/wasm-tools")),
        )
        .is_err()
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers end-to-end `wasm32-wasip2` Component Model binary packaging when sysroot, `wasm-tools`, and adapter exist.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm32_wasip2_end_to_end_component_packaging_coverage() -> Result<()> {
    let p2_sysroot = coblang_codegen::discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32Wasip2,
        coblang_common::LtoMode::Disabled,
        None,
        std::env::current_exe().ok().as_deref(),
        &|k| std::env::var(k).ok(),
        &coblang_codegen::HostWasmFsProbe,
    );
    if p2_sysroot.is_ok()
        && coblang_wasm::discover_wasm_tools(None).is_ok()
        && coblang_wasm::discover_wasi_p2_adapter(
            coblang_wasm::ComponentAdapterFlavor::Command,
            None,
            None,
        )
        .is_ok()
    {
        let tmp = make_temp_dir()?;
        fs::write(tmp.join("p2_app.cob"), WASM_E2E_COBOL_SRC)?;
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            execute_compiler_driver_typed(
                DriverFlavor::Coblang,
                &svec(&[
                    "-x",
                    "-free",
                    "--target=wasm32-wasip2",
                    "-O2",
                    "-fno-wasm-opt",
                    "p2_app.cob",
                    "-o",
                    "p2_app.wasm"
                ]),
                &[],
                &tmp,
                &mut out,
                &mut err,
            )?,
            CobolExitCode::SUCCESS
        );
        let summary = coblang_wasm::validate_and_profile_wasm_file(&tmp.join("p2_app.wasm"))?;
        assert_eq!(
            summary.format,
            coblang_wasm::WasmArtifactFormat::ComponentModel
        );
        fs::remove_dir_all(&tmp)?;
    }
    Ok(())
}

/// Covers `--run` / `--run=<args>` Wasmtime job execution and missing-runtime / malformed-binary errors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_job_run_and_execute_via_wasmtime_coverage() -> Result<()> {
    use coblang_scaffold_driver::wasm_runtime::{
        WasmtimeInvocationPlan, execute_wasm_via_wasmtime,
    };

    let tmp = make_temp_dir()?;
    let bad_wasm = tmp.join("bad.wasm");
    fs::write(&bad_wasm, b"\0asm\x99\x00\x00\x00")?;

    let miss_env = vec![(
        String::from("COBLANG_WASMTIME"),
        String::from("/no/such/wasmtime"),
    )];
    let base_plan = WasmtimeInvocationPlan {
        wasm_path: &bad_wasm,
        argv0: None,
        guest_args: &[],
        env_vars: &miss_env,
        cwd: &tmp,
        invoke_export: None,
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert!(execute_wasm_via_wasmtime(&base_plan, None, &mut out, &mut err).is_err());

    let p_run = parse_driver_args(DriverFlavor::Coblang, &svec(&["-x", "--run", "a.cob"]))?;
    assert!(p_run.job_run.is_some());
    let p_run_eq = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-x", "--run=hello", "a.cob"]),
    )?;
    assert!(p_run_eq.job_run.is_some());

    let sysroot_res = coblang_codegen::discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32Wasip1,
        coblang_common::LtoMode::Disabled,
        None,
        std::env::current_exe().ok().as_deref(),
        &|k| std::env::var(k).ok(),
        &coblang_codegen::HostWasmFsProbe,
    );
    if let (Ok(_), Some(wt_bin)) = (sysroot_res, find_host_wasmtime()) {
        let wt_env = vec![(
            String::from("COBLANG_WASMTIME"),
            wt_bin.display().to_string(),
        )];
        let bad_plan = WasmtimeInvocationPlan {
            env_vars: &wt_env,
            ..base_plan
        };
        assert!(execute_wasm_via_wasmtime(&bad_plan, None, &mut out, &mut err).is_err());

        fs::write(
            tmp.join("job_wasm.cob"),
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. JOBW.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 A PIC X(12) VALUE SPACES.\nPROCEDURE DIVISION.\nACCEPT A FROM ARGUMENT-VALUE.\nDISPLAY 'JOB:' FUNCTION TRIM(A).\nMOVE 5 TO RETURN-CODE.\nSTOP RUN.\n",
        )?;
        out.clear();
        let rc_job = execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-x",
                "-free",
                "--target=wasm32-wasip1",
                "-O2",
                "-fno-wasm-opt",
                "--run=PING",
                "job_wasm.cob",
                "-o",
                "job_wasm.wasm",
            ]),
            &wt_env,
            &tmp,
            &mut out,
            &mut err,
        )?;
        assert_eq!(rc_job.as_u8(), 5);
        assert_eq!(String::from_utf8_lossy(&out).trim(), "JOB:PING");
    }

    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers `execute_cobcrun_driver` reactor `.wasm` execution (`--invoke` + return code) and missing runtime failure.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_cobcrun_driver_reactor_execution_coverage() -> Result<()> {
    use coblang_scaffold_driver::execute_cobcrun_driver;

    let p_exp = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-m", "-K", "REACTMOD", "-fwasm-preinit", "react_mod.cob"]),
    )?;
    let exp_syms = coblang_scaffold_driver::pipeline::build_wasm_exported_symbols(
        &p_exp,
        coblang_common::WasmExecutionModel::WasiReactor,
        &[String::from("REACTMOD"), String::from("ALT_ENTRY")],
    );
    assert_eq!(
        exp_syms,
        vec![
            String::from("REACTMOD"),
            String::from("ALT_ENTRY"),
            String::from("wizer.initialize"),
        ]
    );

    let tmp = make_temp_dir()?;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let miss_env = vec![(
        String::from("COBLANG_WASMTIME"),
        String::from("/no/such/wasmtime"),
    )];
    let min_reactor_wasm: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7F,
        0x03, 0x02, 0x01, 0x00, 0x07, 0x0C, 0x01, 0x08, b'R', b'E', b'A', b'C', b'T', b'M', b'O',
        b'D', 0x00, 0x00, 0x0A, 0x06, 0x01, 0x04, 0x00, 0x41, 0x03, 0x0B,
    ];
    fs::write(tmp.join("REACTMOD.wasm"), min_reactor_wasm)?;
    assert_eq!(
        execute_cobcrun_driver(&svec(&["REACTMOD"]), &miss_env, &tmp, &mut out, &mut err),
        1
    );
    assert!(String::from_utf8_lossy(&err).contains("libcob: error:"));

    let sysroot_res = coblang_codegen::discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32Wasip1,
        coblang_common::LtoMode::Disabled,
        None,
        std::env::current_exe().ok().as_deref(),
        &|k| std::env::var(k).ok(),
        &coblang_codegen::HostWasmFsProbe,
    );
    let (Ok(_), Some(wt_bin)) = (sysroot_res, find_host_wasmtime()) else {
        fs::remove_dir_all(&tmp)?;
        return Ok(());
    };
    let wt_env = vec![(
        String::from("COBLANG_WASMTIME"),
        wt_bin.display().to_string(),
    )];
    fs::write(
        tmp.join("react_mod.cob"),
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. REACTMOD.\nPROCEDURE DIVISION.\nDISPLAY 'REACT-OK'.\nMOVE 3 TO RETURN-CODE.\nGOBACK.\n",
    )?;
    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-m",
                "-free",
                "--target=wasm32-wasip1",
                "-O2",
                "-fno-wasm-opt",
                "react_mod.cob",
                "-o",
                "REACTMOD.wasm"
            ]),
            &wt_env,
            &tmp,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    out.clear();
    err.clear();
    let rc_cr = execute_cobcrun_driver(
        &svec(&["-M", ".", "REACTMOD"]),
        &wt_env,
        &tmp,
        &mut out,
        &mut err,
    );
    assert_eq!(
        rc_cr,
        3,
        "cobcrun stderr: {}",
        String::from_utf8_lossy(&err)
    );
    assert_eq!(String::from_utf8_lossy(&out).trim(), "REACT-OK");
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers multi-unit `-fsyntax-only` WASM flags (`-mwasm-profile`, `--wasm-*-memory`), `-o -` WIT sidecar,
/// and `-K wizer.initialize` deduplication in `build_wasm_exported_symbols`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_pipeline_multi_unit_flags_and_wizer_dedup_coverage() -> Result<()> {
    let tmp = make_temp_dir()?;
    fs::write(tmp.join("u1.cob"), WASM_E2E_COBOL_SRC)?;
    fs::write(tmp.join("u2.cob"), WASM_E2E_COBOL_SRC)?;
    let (mut out, mut err) = (Vec::new(), Vec::new());

    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-fsyntax-only",
                "-free",
                "--target=wasm64-unknown-unknown",
                "-mwasm-profile=max-perf",
                "--wasm-stack-size=1048576",
                "--wasm-initial-memory=2097152",
                "--wasm-max-memory=16777216",
                "--emit-wit",
                "-o",
                "-",
                "u1.cob",
                "u2.cob",
            ]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    assert!(tmp.join("u1.wit").is_file());
    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-fsyntax-only",
                "-free",
                "--wasm-max-memory=16777216",
                "--emit-wit",
                "-o",
                "",
                "u1.cob"
            ]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );

    let p_wiz_dup = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-m", "-K", "wizer.initialize", "-fwasm-preinit", "u1.cob"]),
    )?;
    assert_eq!(
        coblang_scaffold_driver::pipeline::build_wasm_exported_symbols(
            &p_wiz_dup,
            coblang_common::WasmExecutionModel::WasiReactor,
            &[],
        ),
        vec![String::from("wizer.initialize")]
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers deterministic stubbed `wasm-tools` component packaging (`Ok(())`) and command `.wasm` exit-0
/// execution under `execute_wasm_via_wasmtime`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_stubbed_component_and_command_execution_coverage() -> Result<()> {
    use coblang_scaffold_driver::wasm_runtime::{
        WasmtimeInvocationPlan, execute_wasm_via_wasmtime, maybe_package_wasm_component,
    };

    let tmp = make_temp_dir()?;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let stub_rs = tmp.join("wasm_stub.rs");
    let stub_bin = tmp.join(if cfg!(windows) {
        "wasm_stub.exe"
    } else {
        "wasm_stub"
    });
    fs::write(
        &stub_rs,
        "fn main() {\n    let args: Vec<String> = std::env::args().collect();\n    if let Some(pos) = args.iter().position(|a| a == \"-o\") {\n        if let Some(dst) = args.get(pos + 1) {\n            let _ = std::fs::write(dst, b\"\\0asm\\x0d\\x00\\x01\\x00\");\n        }\n    }\n    print!(\"CMD-OK\\n\");\n}\n",
    )?;
    assert!(
        std::process::Command::new("rustc")
            .arg(&stub_rs)
            .arg("-o")
            .arg(&stub_bin)
            .status()?
            .success()
    );

    // Minimal valid core `.wasm` exporting `_start: () -> ()`:
    // Type(1 function `() -> ()`), Function(1 -> type 0), Export("_start" -> func 0), Code(empty body `end`).
    let core_cmd_wasm: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x04, 0x01, 0x60, 0x00, 0x00, 0x03,
        0x02, 0x01, 0x00, 0x07, 0x0A, 0x01, 0x06, b'_', b's', b't', b'a', b'r', b't', 0x00, 0x00,
        0x0A, 0x04, 0x01, 0x02, 0x00, 0x0B,
    ];
    let cmd_wasm_path = tmp.join("cmd_min.wasm");
    fs::write(&cmd_wasm_path, core_cmd_wasm)?;
    let adapter_path = tmp.join("adapter.wasm");
    fs::write(&adapter_path, core_cmd_wasm)?;

    let stub_env = vec![(
        String::from("COBLANG_WASMTIME"),
        stub_bin.display().to_string(),
    )];
    let plan = WasmtimeInvocationPlan {
        wasm_path: &cmd_wasm_path,
        argv0: Some("cmd_min"),
        guest_args: &[],
        env_vars: &stub_env,
        cwd: &tmp,
        invoke_export: None,
    };
    out.clear();
    let rc_cmd = execute_wasm_via_wasmtime(&plan, None, &mut out, &mut err)?;
    assert_eq!(rc_cmd, 0);
    assert_eq!(String::from_utf8_lossy(&out), "CMD-OK\n");

    let p_p2 = parse_driver_args(DriverFlavor::Coblang, &svec(&["-x", "u1.cob"]))?;
    maybe_package_wasm_component(
        &p_p2,
        WasmTargetTripleKind::Wasm32Wasip2,
        &cmd_wasm_path,
        None,
        &|k| match k {
            "COBLANG_WASM_TOOLS" => Some(stub_bin.display().to_string()),
            "COBLANG_WASI_P2_ADAPTER" => Some(adapter_path.display().to_string()),
            _ => None,
        },
    )?;
    assert_eq!(
        fs::read(&cmd_wasm_path)?.get(..8),
        Some(b"\0asm\x0d\x00\x01\x00".as_slice())
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}
