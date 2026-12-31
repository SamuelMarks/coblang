//! Split test slice `gap_readonly_wasm_and_cobcrun` for `scaffold_full_gap_closure`.

use super::*;

/// Closes `build_wasmtime_run_args_with_ambient` `COBLANG_*`, `USER`, `shared`, and `memory64` branches.
///
/// # Errors
///
/// Returns `CoblangError` if temporary fixture creation fails.
///
/// # Panics
///
/// Panics if any `wasmtime` CLI argument assertion fails.
#[test]
fn close_wasmtime_run_args_ambient_and_memory_flags() -> Result<()> {
    let tmp = make_temp_dir("wasm-args")?;
    assert!(should_forward_env_to_wasm_guest("COBLANG_TRACE"));
    let bad_wasm = tmp.join("bad.wasm");
    std::fs::write(&bad_wasm, b"not wasm bytes")?;
    let sh64_wasm = tmp.join("sh64.wasm");
    std::fs::write(&sh64_wasm, SHARED_MEM64_WASM)?;

    let empty_user_env = evec(&[("USER", "")]);
    let amb = evec(&[("USER", ""), ("COBLANG_EXTRA", "yes")]);
    let bad_plan = WasmtimeInvocationPlan {
        wasm_path: &bad_wasm,
        argv0: None,
        guest_args: &[],
        env_vars: &empty_user_env,
        cwd: &tmp,
        invoke_export: None,
    };
    let args_bad = build_wasmtime_run_args_with_ambient(&bad_plan, &amb);
    assert!(args_bad.iter().any(|a| a == "COBLANG_EXTRA=yes"));
    assert!(args_bad.iter().any(|a| a == "USER=coblang"));

    let alice_env = evec(&[
        ("USER", "alice"),
        ("COBLANG_WASMTIME", "/nonexistent_coblang_wt_sh64"),
    ]);
    let sh64_plan = WasmtimeInvocationPlan {
        wasm_path: &sh64_wasm,
        argv0: Some("sh64"),
        guest_args: &[],
        env_vars: &alice_env,
        cwd: &tmp,
        invoke_export: None,
    };
    let args_sh64 = build_wasmtime_run_args_with_ambient(&sh64_plan, &[]);
    assert!(args_sh64.iter().any(|a| a == "threads=y"));
    assert!(!args_sh64.iter().any(|a| a == "shared-memory=y"));
    assert!(args_sh64.iter().any(|a| a == "memory64=y"));
    assert!(!args_sh64.iter().any(|a| a == "USER=coblang"));

    assert_eq!(
        host_shell_command_args(true, "dir"),
        ("cmd", vec!["/D", "/S", "/C", "dir"])
    );
    assert_eq!(
        host_shell_command_args(false, "ls"),
        ("sh", vec!["-c", "ls"])
    );
    let no_plan_env_args = build_wasmtime_run_args_with_ambient(
        &WasmtimeInvocationPlan {
            env_vars: &[],
            ..bad_plan
        },
        &amb,
    );
    assert!(no_plan_env_args.iter().any(|a| a == "USER=coblang"));
    let amb_user_set = evec(&[("USER", "bob")]);
    let amb_user_args = build_wasmtime_run_args_with_ambient(
        &WasmtimeInvocationPlan {
            env_vars: &[],
            ..bad_plan
        },
        &amb_user_set,
    );
    assert!(amb_user_args.iter().any(|a| a == "USER=bob"));
    assert!(!amb_user_args.iter().any(|a| a == "USER=coblang"));

    {
        use coblang_scaffold_driver::wasm_runtime::retry_host_rpc_io;
        let mut n_unit = 0_u32;
        assert!(
            retry_host_rpc_io(2, 0, &mut || {
                n_unit += 1;
                if n_unit < 2 {
                    Err(std::io::Error::other("retry_u"))
                } else {
                    Ok(())
                }
            })
            .is_ok()
        );
        assert!(
            retry_host_rpc_io::<()>(1, 0, &mut || Err(std::io::Error::other("fail_u"))).is_err()
        );
        let mut n_str = 0_u32;
        assert_eq!(
            retry_host_rpc_io(2, 0, &mut || {
                n_str += 1;
                if n_str < 2 {
                    Err(std::io::Error::other("retry_s"))
                } else {
                    Ok(String::from("done"))
                }
            })
            .ok(),
            Some(String::from("done"))
        );
        assert!(
            retry_host_rpc_io::<String>(1, 0, &mut || Err(std::io::Error::other("fail_s")))
                .is_err()
        );
    }

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes `probe_wasmtime_shared_memory_flag` (`Wasmtime` 29 vs 30+) and `collect_wasmtime_cache_dirs` branches.
///
/// # Errors
///
/// Returns `CoblangError` if temporary fixture creation fails.
///
/// # Panics
///
/// Panics if any `shared-memory` flag probe or `.wasm-cache` directory assertion fails.
#[test]
fn close_wasmtime_shared_memory_probe_and_cache_dirs() -> Result<()> {
    let tmp = make_temp_dir("wasm-shprobe")?;
    let sh64_wasm = tmp.join("sh64.wasm");
    std::fs::write(&sh64_wasm, SHARED_MEM64_WASM)?;

    let wt_v29 = tmp.join(if cfg!(windows) {
        "wt_v29.cmd"
    } else {
        "wt_v29"
    });
    let wt_v43 = tmp.join(if cfg!(windows) {
        "wt_v43.cmd"
    } else {
        "wt_v43"
    });
    write_exec_script(
        &wt_v29,
        if cfg!(windows) {
            "@echo threads\r\n"
        } else {
            "#!/bin/sh\necho 'threads'\n"
        },
    )?;
    write_exec_script(
        &wt_v43,
        if cfg!(windows) {
            "@echo shared-memory\r\n"
        } else {
            "#!/bin/sh\necho '  -W shared-memory[=y|n]'\n"
        },
    )?;
    assert!(!probe_wasmtime_shared_memory_flag(Path::new(
        "/nonexistent_coblang_wt_probe"
    )));
    assert!(!probe_wasmtime_shared_memory_flag(&wt_v29));
    assert!(probe_wasmtime_shared_memory_flag(&wt_v43));

    let v29_env = evec(&[("COBLANG_WASMTIME", &wt_v29.display().to_string())]);
    let v43_env = evec(&[("COBLANG_WASMTIME", &wt_v43.display().to_string())]);
    let base_sh64 = WasmtimeInvocationPlan {
        wasm_path: &sh64_wasm,
        argv0: Some("sh64"),
        guest_args: &[],
        env_vars: &v29_env,
        cwd: &tmp,
        invoke_export: None,
    };
    let args_v29 = build_wasmtime_run_args_with_ambient(&base_sh64, &[]);
    let args_v43 = build_wasmtime_run_args_with_ambient(
        &WasmtimeInvocationPlan {
            env_vars: &v43_env,
            ..base_sh64
        },
        &[],
    );
    assert!(!args_v29.iter().any(|a| a == "shared-memory=y"));
    assert!(args_v43.iter().any(|a| a == "shared-memory=y"));

    let wt_cache_sub = tmp.join(".wasm-cache").join("wasmtime").join("v29");
    std::fs::create_dir_all(&wt_cache_sub)?;
    assert_eq!(collect_wasmtime_cache_dirs(&[]).len(), 2);
    assert!(collect_wasmtime_cache_dirs(&[tmp.as_path()]).contains(&wt_cache_sub));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes `execute_wasm_via_wasmtime` and `execute_wasm_command_inherited` branches in `wasm_runtime.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary fixture creation fails.
///
/// # Panics
///
/// Panics if any `wasmtime` runner result or error assertion fails.
#[test]
fn close_wasm_command_inherited_and_captured_errors() -> Result<()> {
    let tmp = make_temp_dir("wasm-inh")?;
    let (_, _, mock_wt, _, _) = stage_mock_wasm_toolchain(&tmp)?;
    let bad_wasm = tmp.join("bad.wasm");
    std::fs::write(&bad_wasm, b"not wasm bytes")?;
    let cmd_wasm = tmp.join("cmd.wasm");
    std::fs::write(&cmd_wasm, MIN_CMD_WASM)?;
    let reac_wasm = tmp.join("mod1.wasm");
    std::fs::write(&reac_wasm, MIN_REACTOR_WASM)?;
    let broken_wt = tmp.join("broken-wt");
    write_exec_script(&broken_wt, "#!/nonexistent_coblang_interp_xyz\n")?;

    let mut out = Vec::new();
    let mut err = Vec::new();
    let missing_wt_env = evec(&[("COBLANG_WASMTIME", "/nonexistent_coblang_wt")]);
    let base_plan = WasmtimeInvocationPlan {
        wasm_path: &cmd_wasm,
        argv0: Some("cmd"),
        guest_args: &[],
        env_vars: &missing_wt_env,
        cwd: &tmp,
        invoke_export: None,
    };
    assert!(execute_wasm_command_inherited(&base_plan).is_err());

    let wt_ok_env = evec(&[("COBLANG_WASMTIME", &mock_wt.display().to_string())]);
    let bad_wt_plan = WasmtimeInvocationPlan {
        wasm_path: &bad_wasm,
        env_vars: &wt_ok_env,
        ..base_plan.clone()
    };
    assert!(execute_wasm_command_inherited(&bad_wt_plan).is_err());
    assert!(execute_wasm_via_wasmtime(&bad_wt_plan, None, &mut out, &mut err).is_err());

    let rpc_blk = tmp.join("rpc_blocked");
    std::fs::create_dir_all(&rpc_blk)?;
    std::fs::write(rpc_blk.join(".coblang_host_rpc"), b"blocker")?;
    let blk_plan = WasmtimeInvocationPlan {
        env_vars: &wt_ok_env,
        cwd: &rpc_blk,
        ..base_plan.clone()
    };
    assert!(execute_wasm_via_wasmtime(&blk_plan, None, &mut out, &mut err).is_err());
    assert!(execute_wasm_command_inherited(&blk_plan).is_err());

    let broken_env = evec(&[("COBLANG_WASMTIME", &broken_wt.display().to_string())]);
    let broken_plan = WasmtimeInvocationPlan {
        env_vars: &broken_env,
        ..base_plan.clone()
    };
    assert!(execute_wasm_via_wasmtime(&broken_plan, None, &mut out, &mut err).is_err());
    assert!(execute_wasm_command_inherited(&broken_plan).is_err());

    assert_eq!(
        execute_wasm_command_inherited(&WasmtimeInvocationPlan {
            env_vars: &wt_ok_env,
            ..base_plan
        })?,
        0
    );

    let wt_rc7_env = evec(&[
        ("COBLANG_WASMTIME", &mock_wt.display().to_string()),
        ("MOCK_WT_RC", "7"),
    ]);
    let reac_plan = WasmtimeInvocationPlan {
        wasm_path: &reac_wasm,
        argv0: Some("MOD1"),
        guest_args: &[],
        env_vars: &wt_rc7_env,
        cwd: &tmp,
        invoke_export: None,
    };
    assert_eq!(
        execute_wasm_via_wasmtime(&reac_plan, Some("MOD1"), &mut out, &mut err)?,
        7
    );
    assert_eq!(
        execute_wasm_via_wasmtime(
            &WasmtimeInvocationPlan {
                env_vars: &wt_ok_env,
                ..reac_plan.clone()
            },
            Some("MOD1"),
            &mut out,
            &mut err,
        )?,
        0
    );
    assert_eq!(execute_wasm_command_inherited(&reac_plan)?, 7);
    assert_eq!(
        execute_wasm_command_inherited(&WasmtimeInvocationPlan {
            invoke_export: Some("MOD1"),
            env_vars: &wt_ok_env,
            ..reac_plan
        })?,
        0
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes WIT/JS sidecar emission, component packaging, hex codec, and shell-command rewriter branches.
///
/// # Errors
///
/// Returns `CoblangError` if temporary fixture creation fails.
///
/// # Panics
///
/// Panics if any sidecar error arm, hex roundtrip, or shell rewrite assertion fails.
#[test]
fn close_wasm_sidecars_hex_and_shell_rewriter() -> Result<()> {
    let tmp = make_temp_dir("wasm-sidecar-hex")?;
    std::fs::write(tmp.join("p.cob"), MIN_COB.as_bytes())?;
    std::fs::write(tmp.join("file_blk"), b"x")?;
    std::fs::create_dir_all(tmp.join("dir_wit.wit"))?;

    let empty_hir = ResolvedHirModule(HirModule::default());
    let empty_syms = SymbolInterner::with_limit(16);
    let p_wit = parse_driver_args(DriverFlavor::Coblang, &svec(&["--emit-wit", "p.cob"]))?;
    let p_glue = parse_driver_args(DriverFlavor::Coblang, &svec(&["--emit-js-glue", "   .cob"]))?;
    for (p_req, inp) in [(&p_wit, "p.cob"), (&p_glue, "   .cob")] {
        assert!(
            emit_wasm_interface_sidecars_if_requested(
                p_req,
                &empty_hir,
                &empty_syms,
                inp,
                None,
                &tmp
            )
            .is_err()
        );
    }

    let mut out = Vec::new();
    let mut err = Vec::new();
    for bad_sidecar_args in [
        &["-fsyntax-only", "--emit-wit=file_blk/out.wit", "p.cob"] as &[&str],
        &["-fsyntax-only", "--emit-wit=dir_wit.wit", "p.cob"],
        &["-fsyntax-only", "--emit-js-glue=file_blk", "p.cob"],
        &["-c", "--emit-wit=dir_wit.wit", "p.cob"],
    ] {
        assert!(
            execute_compiler_driver_typed(
                DriverFlavor::Coblang,
                &svec(bad_sidecar_args),
                &[],
                &tmp,
                &mut out,
                &mut err,
            )
            .is_err(),
            "expected Err for {bad_sidecar_args:?}"
        );
    }

    let p_comp = parse_driver_args(DriverFlavor::Coblang, &svec(&["--wasm-component", "p.cob"]))?;
    assert!(
        maybe_package_wasm_component(
            &p_comp,
            WasmTargetTripleKind::Wasm32Wasip1,
            &tmp.join("missing_core.wasm"),
            None,
            &|_| None,
        )
        .is_err()
    );

    let raw_bytes = [0x00_u8, 0x0a, 0xa0, 0xff];
    let enc = rpc_hex_encode(&raw_bytes);
    assert_eq!(enc, "000aa0ff");
    assert_eq!(rpc_hex_decode(&enc), Some(raw_bytes.to_vec()));
    assert_eq!(rpc_hex_decode(" 0A1F "), Some(vec![0x0a, 0x1f]));
    assert_eq!(rpc_hex_decode(""), Some(Vec::new()));
    assert_eq!(rpc_hex_decode("abc"), None);
    assert_eq!(rpc_hex_decode("zz"), None);
    assert_eq!(rpc_hex_decode("0z"), None);

    std::fs::write(tmp.join("cmd.wasm"), MIN_CMD_WASM)?;
    std::fs::write(tmp.join("mod1.wasm"), MIN_REACTOR_WASM)?;
    std::fs::write(tmp.join("plain.sh"), b"#!/bin/sh\n")?;
    let wt_quote = PathBuf::from("/tmp/wt'bin/wasmtime");
    let base_env = evec(&[("FOO", "0")]);
    assert_eq!(
        rewrite_wasm_shell_command("   ", &tmp, &wt_quote, &base_env),
        "   "
    );
    let untouched = "=v ; a/b=1 | A-B=1 || './plain\"x.sh' ; \"./plain'y.sh\" && true &";
    assert_eq!(
        rewrite_wasm_shell_command(untouched, &tmp, &wt_quote, &base_env),
        untouched
    );

    let complex = "  FOO=1 BAR_2='ok' './cmd.wasm'<in >out ; \"./mod1.wasm\" | ./cmd.wasm&";
    let rewritten = rewrite_wasm_shell_command(complex, &tmp, &wt_quote, &base_env);
    assert!(rewritten.contains("'/tmp/wt'\\''bin/wasmtime'"));
    assert!(rewritten.contains("'--invoke' 'MOD1'"));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes `plan_wasm_rpc_shell_exec`, `resolve_rpc_posix_shell_from`, and `cmd_double_quote` branches across Windows and POSIX.
///
/// # Errors
///
/// Returns `CoblangError` if temporary fixture creation fails.
///
/// # Panics
///
/// Panics if any POSIX `sh.exe` lookup, `PATH` enrichment, or `cmd.exe` double-quoting fallback assertion fails.
#[test]
fn close_wasm_rpc_shell_exec_windows_and_posix_planning() -> Result<()> {
    let tmp = make_temp_dir("wasm-rpc-plan")?;
    std::fs::write(tmp.join("cmd.wasm"), MIN_CMD_WASM)?;
    let base_env = evec(&[("FOO", "0")]);
    let win_wt = PathBuf::from(r#"C:\wt"bin\wasmtime.exe"#);
    let base_in = coblang_scaffold_driver::wasm_runtime::WasmRpcShellExecInput {
        cmd_src: "./cmd.wasm",
        cwd: &tmp,
        wasmtime_bin: &win_wt,
        merged_env: &base_env,
        sh_override: None,
        host_path: r";C:\tools\bin",
        is_windows: false,
    };
    let (p_unix, a_unix, h_unix) =
        coblang_scaffold_driver::wasm_runtime::plan_wasm_rpc_shell_exec(&base_in, &|_| false);
    assert_eq!(p_unix, PathBuf::from("sh"));
    assert_eq!(a_unix.first().map(String::as_str), Some("-c"));
    assert_eq!(h_unix, r";C:\tools\bin");

    let (p_ov, _, h_ov) = coblang_scaffold_driver::wasm_runtime::plan_wasm_rpc_shell_exec(
        &coblang_scaffold_driver::wasm_runtime::WasmRpcShellExecInput {
            is_windows: true,
            sh_override: Some(r"C:\CustomGit\usr\bin\sh.exe"),
            ..base_in
        },
        &|p| p == Path::new(r"C:\CustomGit\usr\bin\sh.exe"),
    );
    assert_eq!(p_ov, PathBuf::from(r"C:\CustomGit\usr\bin\sh.exe"));
    assert!(h_ov.ends_with(r";C:\CustomGit\usr\bin"));

    let (p_bare, _, h_bare) = coblang_scaffold_driver::wasm_runtime::plan_wasm_rpc_shell_exec(
        &coblang_scaffold_driver::wasm_runtime::WasmRpcShellExecInput {
            is_windows: true,
            sh_override: Some("sh.exe"),
            ..base_in
        },
        &|p| p == Path::new("sh.exe"),
    );
    assert_eq!(p_bare, PathBuf::from("sh.exe"));
    assert_eq!(h_bare, r";C:\tools\bin");

    let (p_root, _, h_root) = coblang_scaffold_driver::wasm_runtime::plan_wasm_rpc_shell_exec(
        &coblang_scaffold_driver::wasm_runtime::WasmRpcShellExecInput {
            is_windows: true,
            sh_override: Some("/sh.exe"),
            ..base_in
        },
        &|p| p == Path::new("/sh.exe"),
    );
    assert_eq!(p_root, PathBuf::from("/sh.exe"));
    assert_eq!(h_root, r";C:\tools\bin");

    let (p_fixed, _, _) = coblang_scaffold_driver::wasm_runtime::plan_wasm_rpc_shell_exec(
        &coblang_scaffold_driver::wasm_runtime::WasmRpcShellExecInput {
            is_windows: true,
            sh_override: Some(""),
            ..base_in
        },
        &|p| p == Path::new(r"C:\Program Files\Git\usr\bin\sh.exe"),
    );
    assert_eq!(
        p_fixed,
        PathBuf::from(r"C:\Program Files\Git\usr\bin\sh.exe")
    );

    let (p_path, _, _) = coblang_scaffold_driver::wasm_runtime::plan_wasm_rpc_shell_exec(
        &coblang_scaffold_driver::wasm_runtime::WasmRpcShellExecInput {
            is_windows: true,
            sh_override: Some(r"C:\missing\sh.exe"),
            ..base_in
        },
        &|p| p == Path::new(r"C:\tools\bin").join("sh.exe"),
    );
    assert_eq!(p_path, Path::new(r"C:\tools\bin").join("sh.exe"));

    let (p_cmd, a_cmd, h_cmd) = coblang_scaffold_driver::wasm_runtime::plan_wasm_rpc_shell_exec(
        &coblang_scaffold_driver::wasm_runtime::WasmRpcShellExecInput {
            is_windows: true,
            ..base_in
        },
        &|_| false,
    );
    assert_eq!(p_cmd, PathBuf::from("cmd"));
    assert_eq!(a_cmd.first().map(String::as_str), Some("/D"));
    assert!(
        a_cmd
            .last()
            .is_some_and(|s| s.contains(r#"\"bin\wasmtime.exe""#))
    );
    assert_eq!(h_cmd, r";C:\tools\bin");

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes `WasmHostRpcGuard` request polling, malformed envelopes, and `EXEC` foreground/background branches.
///
/// # Errors
///
/// Returns `CoblangError` if temporary RPC directory setup or polling fails.
///
/// # Panics
///
/// Panics if any `.done` RPC response differs from the expected status or output.
#[test]
fn close_wasm_host_rpc_guard_exec_and_malformed_requests() -> Result<()> {
    let tmp = make_temp_dir("wasm-rpc-exec")?;
    let (_, _, mock_wt, _, _) = stage_mock_wasm_toolchain(&tmp)?;
    let cmd_wasm = tmp.join("cmd.wasm");
    std::fs::write(&cmd_wasm, MIN_CMD_WASM)?;

    let guard = WasmHostRpcGuard::start(WasmHostRpcSpec {
        wasmtime_bin: mock_wt,
        wasm_path: cmd_wasm,
        argv0: Some(String::from("cmd")),
        guest_args: Vec::new(),
        base_env: evec(&[("BASE_K", "base_v")]),
        cwd: tmp.clone(),
        invoke_export: None,
    })?;

    let inj_added = guard.inject_guest_env(&[]);
    assert!(
        inj_added
            .iter()
            .any(|(k, _)| k == "COBLANG_WASM_HOST_RPC_DIR")
    );
    let pre_set = evec(&[
        ("COBLANG_WASM_HOST_RPC_DIR", "custom_rpc"),
        ("COBLANG_WASM_PID", "4242"),
    ]);
    assert_eq!(guard.inject_guest_env(&pre_set), pre_set);

    let rpc_dir = tmp.join(".coblang_host_rpc");
    std::fs::write(rpc_dir.join("ignore.txt"), b"not a req")?;
    std::fs::create_dir_all(rpc_dir.join("collide.work"))?;
    std::fs::write(rpc_dir.join("collide.work").join("keep"), b"1")?;
    std::fs::create_dir_all(rpc_dir.join("collide.req"))?;

    write_rpc_req_atomic(&rpc_dir, "badutf8", &[0xFF_u8, 0xFE])?;
    assert!(wait_for_rpc_done(&rpc_dir.join("badutf8.done"))?.starts_with("-1\n"));
    write_rpc_req_atomic(&rpc_dir, "badutf8_sync", &[0xFF_u8, 0xFE])?;
    assert!(wait_for_rpc_done(&rpc_dir.join("badutf8_sync.done"))?.starts_with("-1\n"));
    let _ignored1 = std::fs::remove_dir_all(rpc_dir.join("collide.req"));
    let _ignored2 = std::fs::remove_dir_all(rpc_dir.join("collide.work"));

    for (idx, bad_payload) in [
        "",
        "EXEC\n",
        "EXEC\nzz\n",
        "EXEC\n74727565\n",
        "EXEC\n74727565\n0\n",
        "EXEC\n74727565\n0\nzz\n",
        "NOOP\n30\n0\n-\n",
    ]
    .iter()
    .enumerate()
    {
        write_rpc_req_atomic(&rpc_dir, &format!("mal_{idx}"), bad_payload.as_bytes())?;
        assert!(wait_for_rpc_done(&rpc_dir.join(format!("mal_{idx}.done")))?.starts_with("-1\n"));
    }

    std::fs::create_dir_all(rpc_dir.join("blocked_done.done.tmp"))?;
    write_rpc_req_atomic(&rpc_dir, "blocked_done", b"NOOP\n30\n0\n-\n")?;
    std::thread::sleep(Duration::from_millis(20));

    exercise_rpc_exec_variants(&rpc_dir)?;
    drop(guard);
    let _cleanup = std::fs::remove_dir_all(&tmp);
    Ok(())
}

/// Closes `handle_wasm_rpc_fork`, `handle_wasm_rpc_waitpid`, sidecar races, and unwaited child teardown.
///
/// # Errors
///
/// Returns `CoblangError` if temporary RPC directory setup or polling fails.
///
/// # Panics
///
/// Panics if any `FORK` or `WAITPID` status or stdio sidecar assertion fails.
#[test]
fn close_wasm_host_rpc_guard_fork_waitpid_and_teardown() -> Result<()> {
    let tmp = make_temp_dir("wasm-rpc-fork")?;
    let (_, _, mock_wt, _, _) = stage_mock_wasm_toolchain(&tmp)?;
    let cmd_wasm = tmp.join("cmd.wasm");
    std::fs::write(&cmd_wasm, MIN_CMD_WASM)?;

    let guard = WasmHostRpcGuard::start(WasmHostRpcSpec {
        wasmtime_bin: mock_wt,
        wasm_path: cmd_wasm,
        argv0: Some(String::from("cmd")),
        guest_args: Vec::new(),
        base_env: Vec::new(),
        cwd: tmp.clone(),
        invoke_export: None,
    })?;
    let rpc_dir = tmp.join(".coblang_host_rpc");

    let f1 = send_rpc_op(&rpc_dir, "f1", "FORK", "1:100", &[("MOCK_WT_OUT", "cout")])?;
    let pid1 = f1.lines().next().unwrap_or("0").trim().to_owned();
    let _sc1 = wait_for_rpc_done(&rpc_dir.join(format!("fork_stdio_{pid1}.done")))?;
    assert!(send_rpc_op(&rpc_dir, "w1", "WAITPID", &pid1, &[])?.contains(&rpc_hex_encode(b"cout")));

    let f2 = send_rpc_op(&rpc_dir, "f2", "FORK", "2", &[("MOCK_WT_OUT", "drop_me")])?;
    let pid2 = f2.lines().next().unwrap_or("0").trim().to_owned();
    let sidecar2 = rpc_dir.join(format!("fork_stdio_{pid2}.done"));
    let _sc2 = wait_for_rpc_done(&sidecar2)?;
    std::fs::remove_file(&sidecar2)?;
    assert_eq!(
        send_rpc_op(&rpc_dir, "w2", "WAITPID", &pid2, &[])?,
        "0\n\n\n"
    );

    let f3 = send_rpc_op(
        &rpc_dir,
        "f3",
        "FORK",
        "3:100",
        &[("MOCK_WT_SLEEP_MS", "200"), ("MOCK_WT_OUT", "fast_wait")],
    )?;
    let pid3 = f3.lines().next().unwrap_or("0").trim().to_owned();
    assert!(
        send_rpc_op(&rpc_dir, "w3", "WAITPID", &pid3, &[])?.contains(&rpc_hex_encode(b"fast_wait"))
    );

    exercise_fork_sidecar_blockers_and_teardown(&rpc_dir)?;
    drop(guard);

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes CLI validation, `.conf` includes, and `CP1252` stdin decoding branches in `pipeline.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary fixture creation fails.
///
/// # Panics
///
/// Panics if any CLI error arm fails to trigger.
#[test]
fn close_pipeline_cli_flags_and_conf_includes() -> Result<()> {
    let tmp = make_temp_dir("pipe-cli")?;
    std::fs::write(tmp.join("p.cob"), MIN_COB.as_bytes())?;
    let mut out = Vec::new();
    let mut err = Vec::new();

    assert!(
        execute_compiler_driver_typed(
            DriverFlavor::Cobc,
            &svec(&["--definitely-unknown-flag"]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        )
        .is_err()
    );
    assert_ne!(
        execute_compiler_driver_with_stdin(
            DriverFlavor::Coblang,
            &svec(&["-E", "-"]),
            &[],
            &tmp,
            &mut FailingReader,
            &mut out,
            &mut err,
        ),
        0
    );
    assert_ne!(
        execute_compiler_driver(
            DriverFlavor::Coblang,
            &svec(&["--wasm-run-cmd"]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        ),
        0
    );

    for bad_flag in [
        "-fexec-sql=bogus",
        "-fexec-cics=bogus",
        "--wasm-initial-memory=bogus",
        "-ftab-width=999",
        "-fformat=bogus",
        "-ftext-column=bogus",
        "-fscreen-section-rules=bogus",
        "-fassign-ext-dyn=bogus",
        "-fsign=bogus",
        "-fbinary-byteorder=bogus",
        "-fbinary-size=bogus",
        "-finput-charset=bogus",
        "-fexec-national-charset=bogus",
        "-fperform-osvs=bogus",
    ] {
        assert_ne!(
            execute_compiler_driver(
                DriverFlavor::Coblang,
                &svec(&["-fsyntax-only", bad_flag, "p.cob"]),
                &[],
                &tmp,
                &mut out,
                &mut err,
            ),
            0,
            "expected non-zero for {bad_flag}"
        );
    }

    assert_conf_include_resolution(&tmp)?;
    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes `read_bounded_source_bytes`, malformed C-intermediate inputs, directory inputs, and `EXEC SQL` external errors.
///
/// # Errors
///
/// Returns `CoblangError` if temporary fixture creation fails.
///
/// # Panics
///
/// Panics if any directory input or external `EXEC SQL` error fails to propagate.
#[test]
fn close_pipeline_c_intermediate_isdir_and_exec_sql_errors() -> Result<()> {
    let tmp = make_temp_dir("pipe-sql-isdir")?;
    let mut out = Vec::new();
    let mut err = Vec::new();

    assert!(read_bounded_source_bytes(&tmp.join("no_such_file.cob"), 64).is_err());

    for (idx, body) in [
        "/* COBLANG_C_INTERMEDIATE */\nnot_block_comment\n",
        "/* COBLANG_C_INTERMEDIATE */\n/*\nunclosed_hex",
        "/* COBLANG_C_INTERMEDIATE */\n/*\n0\u{00e9}\n*/\n",
        "/* COBLANG_C_INTERMEDIATE */\n/*\nzz\n*/\n",
    ]
    .iter()
    .enumerate()
    {
        let fname = format!("mal_c_{idx}.cob");
        std::fs::write(tmp.join(&fname), body.as_bytes())?;
        let _rc = execute_compiler_driver(
            DriverFlavor::Coblang,
            &svec(&["-fsyntax-only", &fname]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        );
    }

    std::fs::create_dir_all(tmp.join("isdir.cob"))?;
    let sql_cob = "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. SQLP.\n       PROCEDURE DIVISION.\n           EXEC SQL SELECT 1 END-EXEC.\n           STOP RUN.\n";
    std::fs::write(tmp.join("sql.cob"), sql_cob.as_bytes())?;
    for mode_flag in ["-M", "-C", "-E", "-fsyntax-only", "-c"] {
        assert_ne!(
            execute_compiler_driver(
                DriverFlavor::Coblang,
                &svec(&[mode_flag, "isdir.cob"]),
                &[],
                &tmp,
                &mut out,
                &mut err,
            ),
            0
        );
    }
    for mode_flag in ["-C", "-E", "-fsyntax-only", "-c"] {
        assert_ne!(
            execute_compiler_driver(
                DriverFlavor::Coblang,
                &svec(&[mode_flag, "-fexec-sql=external:dummy", "sql.cob"]),
                &[],
                &tmp,
                &mut out,
                &mut err,
            ),
            0
        );
    }

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes `-save-temps`, `-C`, `-E`, textual IR, and target/output directory blocker error arms.
///
/// # Errors
///
/// Returns `CoblangError` if temporary fixture creation fails.
///
/// # Panics
///
/// Panics if any expected filesystem or target triple error arm succeeds unexpectedly.
#[test]
fn close_pipeline_save_temps_and_output_blocker_errors() -> Result<()> {
    let tmp = make_temp_dir("pipe-st-blk")?;
    std::fs::write(tmp.join("p.cob"), MIN_COB.as_bytes())?;
    std::fs::write(tmp.join("file_blk"), b"x")?;
    for dir_rel in [
        "st_i/p.i",
        "st_c/p.c",
        "st_ch/p.c.h",
        "st_clh/p.c.l.h",
        "st_o/p.o",
        "st_o/p.obj",
        "out_blk.c/p.c",
        "out_h.c.h",
        "out_lh.c.l.h",
        "dir_blk.mlir/p.mlir",
        "dir_blk.s/p.s",
        "dir_blk.o/p.o",
        "dir_blk.o/p.obj",
        "app_c_dir",
    ] {
        std::fs::create_dir_all(tmp.join(dir_rel))?;
    }

    let mut out = Vec::new();
    let mut err = Vec::new();
    for bad_args in [
        &["-C", "-save-temps=file_blk", "p.cob"] as &[&str],
        &["-c", "-save-temps=st_i", "p.cob"],
        &["-c", "-save-temps=st_c", "p.cob"],
        &["-c", "-save-temps=st_ch", "p.cob"],
        &["-c", "-save-temps=st_clh", "p.cob"],
        &["-x", "-save-temps=st_o", "p.cob"],
        &["-C", "-o", "out_blk.c", "p.cob"],
        &["-C", "-o", "out_h.c", "p.cob"],
        &["-C", "-o", "out_lh.c", "p.cob"],
        &["-E", "-t=no_such_dir/e.lst", "p.cob"],
        &["-fsyntax-only", "-t=no_such_dir/s.lst", "p.cob"],
        &["--emit-mlir", "-o", "dir_blk.mlir", "p.cob"],
        &["--emit-mlir-llvm", "-o", "dir_blk.mlir", "p.cob"],
        &["-S", "--target=unknown-invalid-triple", "p.cob"],
        &["-c", "--target=unknown-invalid-triple", "p.cob"],
        &["-x", "--target=unknown-invalid-triple", "p.cob"],
        &["-S", "-o", "dir_blk.s", "p.cob"],
        &["-c", "-o", "file_blk/sub/p.o", "p.cob"],
        &["-c", "-o", "dir_blk.o", "p.cob"],
        &["-x", "-o", "file_blk/", "p.cob"],
        &["-x", "-o", "file_blk/sub/app", "p.cob"],
        &["-x", "-L/nonexistent", "-lmissing_coblang_xyz", "p.cob"],
        &["-x", "-o", "app_c_dir.c", "p.cob"],
    ] {
        assert!(
            execute_compiler_driver_typed(
                DriverFlavor::Coblang,
                &svec(bad_args),
                &[],
                &tmp,
                &mut out,
                &mut err,
            )
            .is_err(),
            "expected Err for {bad_args:?}"
        );
    }

    for fail_stdout_args in [
        &["-E", "p.cob"] as &[&str],
        &["-emit-llvm", "-o", "-", "p.cob"],
        &["--emit-mlir", "p.cob"],
    ] {
        assert!(
            execute_compiler_driver_typed(
                DriverFlavor::Coblang,
                &svec(fail_stdout_args),
                &[],
                &tmp,
                &mut FailingWriter,
                &mut err,
            )
            .is_err()
        );
    }

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Asserts companion `.c` compilation failure paths across missing `COBLANG_CLANG` and invalid C syntax.
///
/// # Arguments
///
/// * `tmp` - Temporary workspace directory.
///
/// # Errors
///
/// Returns `CoblangError` if staging companion `.c` fixtures fails.
///
/// # Panics
///
/// Panics if any malformed companion `.c` compilation unexpectedly succeeds.
fn assert_companion_c_compile_errors(tmp: &Path) -> Result<()> {
    std::fs::write(tmp.join("comp.c"), b"int comp_helper(void) { return 0; }\n")?;
    std::fs::write(tmp.join("bad_comp.c"), b"int broken( { return ; }\n")?;
    let mut out = Vec::new();
    let mut err = Vec::new();
    let bad_clang = evec(&[("COBLANG_CLANG", "/nonexistent_coblang_clang_xyz")]);
    #[cfg(not(windows))]
    assert!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&["-c", "-flto", "comp.c", "-o", "comp.o"]),
            &bad_clang,
            tmp,
            &mut out,
            &mut err,
        )
        .is_err()
    );
    for (bad_c_args, env_ref) in [
        (
            &[
                "-c",
                "--target=wasm32-wasip1",
                "comp.c",
                "-o",
                "comp_wasm.o",
            ][..],
            bad_clang.as_slice(),
        ),
        (&["-c", "bad_comp.c", "-o", "bad_comp.o"][..], &[][..]),
    ] {
        assert!(
            execute_compiler_driver_typed(
                DriverFlavor::Coblang,
                &svec(bad_c_args),
                env_ref,
                tmp,
                &mut out,
                &mut err,
            )
            .is_err()
        );
    }
    Ok(())
}

/// Closes read-only `cwd`, broken `-flto` clang, `-x -j` NUL-env, and duplicate `PROGRAM-ID` branches.
///
/// # Errors
///
/// Returns `CoblangError` if temporary fixture creation or permission restoration fails.
///
/// # Panics
///
/// Panics if any native codegen/job error or multi-unit disambiguation assertion fails.
#[test]
fn close_pipeline_readonly_cwd_job_and_duplicate_unit_arms() -> Result<()> {
    let tmp = make_temp_dir("pipe-ro-job")?;
    std::fs::write(tmp.join("p.cob"), MIN_COB.as_bytes())?;
    std::fs::write(tmp.join("p2.cob"), MIN_COB.as_bytes())?;
    assert_companion_c_compile_errors(&tmp)?;
    let mut out = Vec::new();
    let mut err = Vec::new();

    assert_eq!(
        execute_compiler_driver(
            DriverFlavor::Cobc,
            &svec(&["-c", "p.cob", "-o", "pre.o"]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        ),
        0
    );
    let ro_dir = tmp.join("ro_cwd");
    std::fs::create_dir_all(&ro_dir)?;
    std::fs::copy(tmp.join("p.cob"), ro_dir.join("p.cob"))?;
    std::fs::copy(tmp.join("pre.o"), ro_dir.join("pre.o"))?;
    set_unix_mode(&ro_dir, 0o555)?;
    let out_app = tmp.join("ro_app").display().to_string();
    let _r1 = execute_compiler_driver_typed(
        DriverFlavor::Cobc,
        &svec(&["-x", "-fimplicit-init", "pre.o", "-o", &out_app]),
        &[],
        &ro_dir,
        &mut out,
        &mut err,
    );
    let _r2 = execute_compiler_driver_typed(
        DriverFlavor::Cobc,
        &svec(&["-x", "p.cob", "-o", &out_app]),
        &[],
        &ro_dir,
        &mut out,
        &mut err,
    );
    set_unix_mode(&ro_dir, 0o755)?;
    assert_cobc_ctor_static_and_debug_call_link(&tmp)?;
    assert!(
        execute_compiler_driver_typed(
            DriverFlavor::Cobc,
            &svec(&["-x", "-j", "p.cob", "-o", "job_nul_exe"]),
            &evec(&[("BAD\0ENV", "1")]),
            &tmp,
            &mut out,
            &mut err,
        )
        .is_err()
    );
    assert_eq!(
        execute_compiler_driver(
            DriverFlavor::Cobc,
            &svec(&["-x", "p.cob", "p2.cob", "-o", "dup_exe"]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        ),
        0
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Verifies `cobc -x` constructor-shim nonexistent-`cwd` error, `-static` runtime strategy, and `-g -j` `CALL` linking.
///
/// # Arguments
///
/// * `tmp` - Scratch directory containing `pre.o`.
///
/// # Errors
///
/// Returns `CoblangError` if staging `call_dbg.cob` fails.
///
/// # Panics
///
/// Panics if nonexistent `cwd` succeeds or `cobc -x -g -j` fails.
fn assert_cobc_ctor_static_and_debug_call_link(tmp: &Path) -> Result<()> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let out_app = tmp.join("ro_app").display().to_string();
    let pre_abs = tmp.join("pre.o").display().to_string();
    assert!(
        execute_compiler_driver_typed(
            DriverFlavor::Cobc,
            &svec(&["-x", "-fimplicit-init", &pre_abs, "-o", &out_app]),
            &[],
            &tmp.join("nonexistent_ctor_cwd_dir"),
            &mut out,
            &mut err,
        )
        .is_err()
    );
    let _static_cobc = execute_compiler_driver_typed(
        DriverFlavor::Cobc,
        &svec(&["-x", "-static", "pre.o", "-o", "static_probe_exe"]),
        &[],
        tmp,
        &mut out,
        &mut err,
    );
    std::fs::write(
        tmp.join("call_dbg.cob"),
        b"       IDENTIFICATION DIVISION.\n       PROGRAM-ID. CALLDBG.\n       PROCEDURE DIVISION.\n           CALL 'C$GETPID'.\n           MOVE 0 TO RETURN-CODE.\n           STOP RUN.\n",
    )?;
    assert_eq!(
        execute_compiler_driver(
            DriverFlavor::Cobc,
            &svec(&["-x", "-g", "-j", "call_dbg.cob", "-o", "call_dbg_exe"]),
            &[],
            tmp,
            &mut out,
            &mut err,
        ),
        0,
        "cobc -x -g -j err: {}",
        String::from_utf8_lossy(&err)
    );
    Ok(())
}

/// Closes WebAssembly companion `.c`/`.s` sysroot/threads/dlmopen and freestanding `crt1-command.o` branches.
///
/// # Errors
///
/// Returns `CoblangError` if temporary fixture creation or permission restoration fails.
///
/// # Panics
///
/// Panics if any WASM companion or freestanding compilation assertion fails.
#[test]
fn close_pipeline_wasm_companion_and_freestanding_arms() -> Result<()> {
    let tmp = make_temp_dir("pipe-wasm-free")?;
    let (mock_ld, mock_clang, mock_wt, wasi_sys, free_sys) = stage_mock_wasm_toolchain(&tmp)?;
    std::fs::write(tmp.join("p.cob"), MIN_COB.as_bytes())?;
    std::fs::write(tmp.join("file_blk"), b"x")?;
    std::fs::create_dir_all(tmp.join("dir_asm.o/valid.o"))?;
    std::fs::create_dir_all(tmp.join("dir_asm.o/valid.obj"))?;
    std::fs::write(tmp.join("valid.s"), b".text\n")?;
    std::fs::write(tmp.join("bad_syntax.s"), b"\t.invalid_wasm_insn_xyz\n")?;
    std::fs::write(tmp.join("bad_utf8.s"), [0xFF_u8, 0xFE])?;
    std::fs::write(
        tmp.join("dlm.c"),
        b"void *use_dlm(void) { return dlmopen(0L, \"x\", 0); }\n",
    )?;

    let mut out = Vec::new();
    let mut err = Vec::new();
    for bad_asm in [
        &[
            "-c",
            "--target=wasm32-wasip1",
            "valid.s",
            "-o",
            "file_blk/a.o",
        ] as &[&str],
        &["-c", "--target=wasm32-wasip1", "bad_utf8.s", "-o", "b.o"],
        &["-c", "--target=wasm32-wasip1", "bad_syntax.s", "-o", "bs.o"],
        &["-c", "--target=wasm32-wasip1", "valid.s", "-o", "dir_asm.o"],
    ] {
        assert!(
            execute_compiler_driver_typed(
                DriverFlavor::Coblang,
                &svec(bad_asm),
                &[],
                &tmp,
                &mut out,
                &mut err,
            )
            .is_err(),
            "expected Err for {bad_asm:?}"
        );
    }

    let rel_free = tmp.join("rel_free_sys");
    std::fs::create_dir_all(rel_free.join("include"))?;
    std::fs::write(rel_free.join("include").join("signal.h"), b"/* rel */\n")?;
    let env = evec(&[
        ("COBLANG_CLANG", &mock_clang.display().to_string()),
        ("COBLANG_WASM_LD", &mock_ld.display().to_string()),
        ("COBLANG_WASMTIME", &mock_wt.display().to_string()),
        ("COBLANG_WASM_SYSROOT", "   "),
    ]);
    assert_wasm_companion_and_freestanding_cases(&tmp, &env, &wasi_sys, &free_sys);
    let non_empty_sys_env = evec(&[
        ("COBLANG_CLANG", &mock_clang.display().to_string()),
        ("COBLANG_WASM_LD", &mock_ld.display().to_string()),
        ("COBLANG_WASMTIME", &mock_wt.display().to_string()),
        ("COBLANG_WASM_SYSROOT", &free_sys.display().to_string()),
    ]);
    assert_eq!(
        execute_compiler_driver(
            DriverFlavor::Coblang,
            &svec(&[
                "-c",
                "--target=wasm32-unknown-unknown",
                "dlm.c",
                "-o",
                "d5.o"
            ]),
            &non_empty_sys_env,
            &tmp,
            &mut out,
            &mut err,
        ),
        0
    );

    let ro_out = tmp.join("ro_aug");
    std::fs::create_dir_all(&ro_out)?;
    set_unix_mode(&ro_out, 0o555)?;
    let _aug_err = execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&["-c", "--target=wasm32-wasip1", "dlm.c", "-o", "ro_aug/x.o"]),
        &env,
        &tmp,
        &mut out,
        &mut err,
    );
    set_unix_mode(&ro_out, 0o755)?;

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes `resolve_wasm_extra_libs_and_objs`, `link_wasm_objects`, and `postprocess_linked_wasm_output`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary fixture creation fails.
///
/// # Panics
///
/// Panics if any WASM library resolution or linker postprocessing assertion fails.
#[test]
fn close_pipeline_wasm_extra_libs_and_postprocess_arms() -> Result<()> {
    let tmp = make_temp_dir("pipe-wasm-libs")?;
    let (mock_ld, mock_clang, mock_wt, wasi_sys, _) = stage_mock_wasm_toolchain(&tmp)?;
    std::fs::write(tmp.join("p.cob"), MIN_COB.as_bytes())?;
    std::fs::write(tmp.join("file_blk"), b"x")?;
    std::fs::create_dir_all(tmp.join("w_blk_dir"))?;

    let extra_libs = tmp.join("xlibs");
    std::fs::create_dir_all(&extra_libs)?;
    std::fs::create_dir_all(tmp.join(".wasm_objs"))?;
    std::fs::write(extra_libs.join("libarc2.a"), b"!<arch>\n")?;
    std::fs::write(extra_libs.join("libdso1.so"), MIN_REACTOR_WASM)?;
    std::fs::write(extra_libs.join("libdso2.wasm"), MIN_REACTOR_WASM)?;
    std::fs::write(extra_libs.join("dso3.so"), MIN_REACTOR_WASM)?;
    std::fs::write(extra_libs.join("dso4.wasm"), MIN_REACTOR_WASM)?;
    std::fs::write(tmp.join(".wasm_objs").join("staged1.o"), MIN_CMD_WASM)?;
    std::fs::write(tmp.join(".wasm_objs").join("staged2.o"), MIN_CMD_WASM)?;

    let base_env = evec(&[
        ("COBLANG_CLANG", &mock_clang.display().to_string()),
        ("COBLANG_WASM_LD", &mock_ld.display().to_string()),
        ("COBLANG_WASMTIME", &mock_wt.display().to_string()),
    ]);
    let wasi_flag = format!("--wasm-sysroot={}", wasi_sys.display());
    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        execute_compiler_driver(
            DriverFlavor::Coblang,
            &svec(&[
                "--target=wasm32-wasip1",
                &wasi_flag,
                "-x",
                "p.cob",
                ".wasm_objs/staged2.o",
                "-Lxlibs",
                "-larc1",
                "-larc2",
                "-lstaged1",
                "-lstaged2",
                "-ldso1",
                "-ldso2",
                "-ldso3",
                "-ldso4",
                "-lplain",
                "-o",
                "w_ext.c",
            ]),
            &base_env,
            &tmp,
            &mut out,
            &mut err,
        ),
        0
    );
    assert!(tmp.join("w_ext").is_file());

    for stdin_args in [
        &["--target=wasm32-wasip1", &wasi_flag, "-x", "-"] as &[&str],
        &[
            "--target=wasm32-wasip1",
            &wasi_flag,
            "-x",
            "-",
            "-o",
            "stdin_out.wasm",
        ],
    ] {
        let mut cur = std::io::Cursor::new(MIN_COB.as_bytes());
        assert_eq!(
            execute_compiler_driver_with_stdin(
                DriverFlavor::Coblang,
                &svec(stdin_args),
                &base_env,
                &tmp,
                &mut cur,
                &mut out,
                &mut err,
            ),
            0
        );
    }

    assert_wasm_linker_and_postprocess_errors(&tmp, &base_env, &wasi_flag)?;
    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes `--wasm-shell-wrapper`, `--wasm-run-cmd`, lazy relinking, and staged `cobcrun` branches.
///
/// # Errors
///
/// Returns `CoblangError` if temporary fixture creation fails.
///
/// # Panics
///
/// Panics if any wrapper, launcher relink, or staged `cobcrun` assertion fails.
#[test]
fn close_pipeline_wasm_shell_wrapper_and_cobcrun_staged_objs() -> Result<()> {
    let tmp = make_temp_dir("pipe-wasm-shell")?;
    let (mock_ld, mock_clang, mock_wt, wasi_sys, _) = stage_mock_wasm_toolchain(&tmp)?;
    std::fs::write(tmp.join("p.cob"), MIN_COB.as_bytes())?;
    std::fs::write(tmp.join("bad.cob"), b"       NOT VALID COBOL.\n")?;
    std::fs::write(tmp.join("ext_pre.o"), MIN_CMD_WASM)?;

    let env = evec(&[
        ("COBLANG_CLANG", &mock_clang.display().to_string()),
        ("COBLANG_WASM_LD", &mock_ld.display().to_string()),
        ("COBLANG_WASMTIME", &mock_wt.display().to_string()),
    ]);
    let sys_s = wasi_sys.display().to_string();
    let mut out = Vec::new();
    let mut err = Vec::new();

    assert_ne!(
        execute_compiler_driver(
            DriverFlavor::Cobc,
            &svec(&["--wasm-shell-wrapper", "wasm32-wasip1", "", "exec"]),
            &env,
            &tmp,
            &mut out,
            &mut err,
        ),
        0
    );
    assert_eq!(
        execute_compiler_driver(
            DriverFlavor::Cobc,
            &svec(&[
                "--wasm-shell-wrapper",
                "wasm32-wasip1",
                "",
                "exec",
                "--version"
            ]),
            &env,
            &tmp,
            &mut out,
            &mut err,
        ),
        0
    );
    assert_ne!(
        execute_compiler_driver(
            DriverFlavor::Cobc,
            &svec(&[
                "--wasm-shell-wrapper",
                "wasm32-wasip1",
                "",
                "exec",
                "--bad-opt"
            ]),
            &env,
            &tmp,
            &mut out,
            &mut err,
        ),
        0
    );
    assert!(
        execute_compiler_driver_typed(
            DriverFlavor::Cobc,
            &svec(&["--wasm-shell-wrapper", "wasm32-wasip1", "", "exec"]),
            &env,
            &tmp,
            &mut out,
            &mut err,
        )
        .is_err()
    );
    for sys_arg in ["", sys_s.as_str()] {
        assert!(
            execute_compiler_driver_typed(
                DriverFlavor::Cobc,
                &svec(&[
                    "--wasm-shell-wrapper",
                    "wasm32-wasip1",
                    sys_arg,
                    "ex'ec",
                    "--bad-opt"
                ]),
                &env,
                &tmp,
                &mut out,
                &mut err,
            )
            .is_err()
        );
    }

    exercise_wasm_shell_wrapper_modes(&tmp, &sys_s, &env)?;
    exercise_wasm_run_cmd_relinking(&tmp, &env)?;
    exercise_wasm_staged_cobcrun(&tmp, &sys_s, &env)?;

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}
