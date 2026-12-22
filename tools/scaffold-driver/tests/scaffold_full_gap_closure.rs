//! Complete function, line, branch, and region gap-closure tests for `coblang-scaffold-driver`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use coblang_common::{
    ByteLength, ByteOffset, DriverFlavor, ExpansionId, Result, SourceSpan, WasmTargetTripleKind,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, SourceMap, SymbolInterner, WarningPolicy,
};
use coblang_hir::{HirModule, ResolvedHirModule};
use coblang_scaffold_driver::cli_features::{
    render_diagnostics_with_caret, write_dependency_rules,
};
use coblang_scaffold_driver::pipeline::read_bounded_source_bytes;
use coblang_scaffold_driver::runtime_conf::evaluate_runtime_config;
use coblang_scaffold_driver::wasm_runtime::{
    WasmHostRpcGuard, WasmHostRpcSpec, WasmtimeInvocationPlan,
    build_wasmtime_run_args_with_ambient, collect_wasmtime_cache_dirs,
    emit_wasm_interface_sidecars_if_requested, execute_wasm_command_inherited,
    execute_wasm_via_wasmtime, host_shell_command_args, maybe_package_wasm_component,
    probe_wasmtime_shared_memory_flag, rewrite_wasm_shell_command, rpc_hex_decode, rpc_hex_encode,
    should_forward_env_to_wasm_guest,
};
use coblang_scaffold_driver::{
    DependencyEmissionMode, DependencyOutputSpec, execute_cobcrun_driver, execute_compiler_driver,
    execute_compiler_driver_typed, execute_compiler_driver_with_stdin, parse_driver_args,
};

/// Minimal valid COBOL source program used across driver pipeline tests.
const MIN_COB: &str = "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. GAPPROG.\n       PROCEDURE DIVISION.\n           STOP RUN.\n";

/// Minimal valid 30-byte WebAssembly core command module exporting `_start() -> ()`.
const MIN_CMD_WASM: &[u8] = b"\0asm\x01\x00\x00\x00\x01\x04\x01\x60\x00\x00\x03\x02\x01\x00\x07\x0a\x01\x06_start\x00\x00\x0a\x04\x01\x02\x00\x0b";

/// Minimal valid 29-byte WebAssembly core reactor module exporting `MOD1() -> i32`.
const MIN_REACTOR_WASM: &[u8] = b"\0asm\x01\x00\x00\x00\x01\x05\x01\x60\x00\x01\x7f\x03\x02\x01\x00\x07\x08\x01\x04MOD1\x00\x00\x0a\x06\x01\x04\x00\x41\x00\x0b";

/// Minimal valid WebAssembly core module carrying `shared` + `memory64` linear memory flags (`0x07`).
const SHARED_MEM64_WASM: &[u8] = b"\0asm\x01\x00\x00\x00\x05\x04\x01\x07\x01\x02";

/// Writer implementation that unconditionally fails with `std::io::ErrorKind::BrokenPipe`.
struct FailingWriter;

impl Write for FailingWriter {
    /// Simulates a write failure on every call.
    ///
    /// # Arguments
    ///
    /// * `_buf` - Ignored byte buffer.
    ///
    /// # Errors
    ///
    /// Always returns `std::io::ErrorKind::BrokenPipe`.
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "simulated broken pipe",
        ))
    }

    /// Simulates a flush failure on every call.
    ///
    /// # Errors
    ///
    /// Always returns `std::io::ErrorKind::BrokenPipe`.
    fn flush(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "simulated broken pipe",
        ))
    }
}

/// Reader implementation that unconditionally fails with `std::io::ErrorKind::InvalidData`.
struct FailingReader;

impl Read for FailingReader {
    /// Simulates a standard input read failure on every call.
    ///
    /// # Arguments
    ///
    /// * `_buf` - Ignored destination buffer.
    ///
    /// # Errors
    ///
    /// Always returns `std::io::ErrorKind::InvalidData`.
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "simulated stdin read failure",
        ))
    }
}

/// Converts a slice of `&str` items into an owned `Vec<String>`.
///
/// # Arguments
///
/// * `items` - Borrowed string slice items.
#[must_use]
fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| String::from(*s)).collect()
}

/// Converts `(key, value)` string tuples into owned `(String, String)` environment pairs.
///
/// # Arguments
///
/// * `pairs` - Borrowed `(key, value)` environment pairs.
#[must_use]
fn evec(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (String::from(*k), String::from(*v)))
        .collect()
}

/// Creates a clean temporary directory under `std::env::temp_dir()` for an isolated test case.
///
/// # Arguments
///
/// * `tag` - Unique directory suffix identifying the test case.
///
/// # Errors
///
/// Returns `CoblangError::Io` if creating the temporary directory fails.
fn make_temp_dir(tag: &str) -> Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("coblang-scaf-fgc-{tag}-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Writes `body` to `path` and sets Unix executable mode `0o755`.
///
/// # Arguments
///
/// * `path` - Target script path.
/// * `body` - Full script contents including `#!` header.
///
/// # Errors
///
/// Returns `CoblangError::Io` if writing or setting executable permissions fails.
fn write_exec_script(path: &Path, body: &str) -> Result<()> {
    std::fs::write(path, body.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms)?;
    }
    Ok(())
}

/// Updates Unix permissions on `path` (no-op on non-Unix hosts).
///
/// # Arguments
///
/// * `path` - Filesystem path to update.
/// * `mode` - Octal Unix permission bits.
///
/// # Errors
///
/// Returns `CoblangError::Io` if reading metadata or updating permissions fails.
fn set_unix_mode(path: &Path, mode: u32) -> Result<()> {
    let meta = std::fs::metadata(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = meta.permissions();
        perms.set_mode(mode);
        std::fs::set_permissions(path, perms)?;
    }
    #[cfg(not(unix))]
    {
        _ = mode;
        std::fs::set_permissions(path, meta.permissions())?;
    }
    Ok(())
}

/// Creates mock `wasm-ld`, `clang`, and `wasmtime` shell scripts plus WASI and freestanding sysroots.
///
/// # Arguments
///
/// * `root` - Base temporary directory in which `_mocks` and sysroots are staged.
///
/// # Errors
///
/// Returns `CoblangError::Io` if staging any mock script or sysroot file fails.
fn stage_mock_wasm_toolchain(root: &Path) -> Result<(PathBuf, PathBuf, PathBuf, PathBuf, PathBuf)> {
    let mocks = root.join("_mocks");
    std::fs::create_dir_all(&mocks)?;

    let valid_blob = mocks.join("valid_stub.wasm");
    std::fs::write(&valid_blob, MIN_CMD_WASM)?;
    let blob_s = valid_blob.display().to_string();

    let mock_ld = mocks.join("mock-wasm-ld");
    write_exec_script(
        &mock_ld,
        &format!(
            "#!/bin/sh\nif [ \"$MOCK_LD_FAIL\" = \"1\" ]; then exit 1; fi\nout=\"\"\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then shift; out=\"$1\"; fi\n  shift\ndone\ncase \"$out\" in\n  *nonwasm*) printf 'not_wasm_text\\n' > \"$out\" ;;\n  *) cat '{blob_s}' > \"$out\" ;;\nesac\nexit 0\n"
        ),
    )?;

    let mock_clang = mocks.join("mock-clang");
    write_exec_script(
        &mock_clang,
        &format!(
            "#!/bin/sh\nif [ \"$MOCK_CLANG_FAIL\" = \"1\" ]; then exit 1; fi\nout=\"\"\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then shift; out=\"$1\"; fi\n  shift\ndone\ncat '{blob_s}' > \"$out\"\nexit 0\n"
        ),
    )?;

    let mock_wt = mocks.join("mock-wasmtime");
    write_exec_script(
        &mock_wt,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"--env\" ]; then\n    shift\n    case \"$1\" in\n      MOCK_WT_SLEEP_MS=*) MOCK_WT_SLEEP_MS=$(printf '%s' \"$1\" | cut -d= -f2-) ;;\n      MOCK_WT_OUT=*) MOCK_WT_OUT=$(printf '%s' \"$1\" | cut -d= -f2-) ;;\n      MOCK_WT_ERR=*) MOCK_WT_ERR=$(printf '%s' \"$1\" | cut -d= -f2-) ;;\n      MOCK_WT_RC=*) MOCK_WT_RC=$(printf '%s' \"$1\" | cut -d= -f2-) ;;\n    esac\n  fi\n  shift\ndone\nif [ -n \"$MOCK_WT_SLEEP_MS\" ] && [ \"$MOCK_WT_SLEEP_MS\" != \"0\" ]; then sleep 0.04; fi\nif [ -n \"$MOCK_WT_OUT\" ]; then printf '%s' \"$MOCK_WT_OUT\"; fi\nif [ -n \"$MOCK_WT_ERR\" ]; then printf '%s' \"$MOCK_WT_ERR\" >&2; fi\nif [ -n \"$MOCK_WT_RC\" ]; then exit \"$MOCK_WT_RC\"; fi\nexit 0\n",
    )?;

    let wasi_sys = root.join("fake_wasi_sysroot");
    std::fs::create_dir_all(wasi_sys.join("include").join("wasm32-wasip1"))?;
    std::fs::write(wasi_sys.join("libcoblang_rt.a"), b"!<arch>\n")?;
    std::fs::write(wasi_sys.join("libc.a"), b"!<arch>\n")?;
    std::fs::write(wasi_sys.join("libarc1.a"), b"!<arch>\n")?;
    std::fs::write(wasi_sys.join("include").join("signal.h"), b"/* sig */\n")?;

    let free_sys = root.join("fake_free_sysroot");
    let free_lib = free_sys.join("lib").join("wasm32-unknown-unknown");
    let free_inc = free_sys.join("include").join("wasm32-unknown-unknown");
    std::fs::create_dir_all(&free_lib)?;
    std::fs::create_dir_all(&free_inc)?;
    std::fs::write(free_sys.join("libcoblang_rt.a"), b"!<arch>\n")?;
    std::fs::write(free_lib.join("libc.a"), b"!<arch>\n")?;
    std::fs::write(free_lib.join("crt1-command.o"), MIN_CMD_WASM)?;
    std::fs::write(free_inc.join("signal.h"), b"/* free sig */\n")?;

    Ok((mock_ld, mock_clang, mock_wt, wasi_sys, free_sys))
}

/// Polls `done_path` up to 3 seconds until the host RPC watcher writes the response file.
///
/// # Arguments
///
/// * `done_path` - Expected `.coblang_host_rpc/<stem>.done` response path.
///
/// # Errors
///
/// Returns `CoblangError::Io` if `done_path` does not appear within the timeout window.
fn wait_for_rpc_done(done_path: &Path) -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Ok(txt) = std::fs::read_to_string(done_path) {
            return Ok(txt);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    Err(coblang_common::CoblangError::Io(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        format!("timed out waiting for {}", done_path.display()),
    )))
}

/// Closes `-conf` CLI parsing, runtime byte-size parsing, and `write_dependency_rules` error arms.
///
/// # Errors
///
/// Returns `CoblangError` if temporary filesystem setup fails.
///
/// # Panics
///
/// Panics if any expected error arm fails to trigger.
#[test]
fn close_lib_runtime_conf_and_dep_rules_errors() -> Result<()> {
    let tmp = make_temp_dir("lib-rt-dep")?;
    assert!(parse_driver_args(DriverFlavor::Cobc, &svec(&["-conf"])).is_err());

    let mut err_b = Vec::new();
    let _bad_rt1 = evaluate_runtime_config(
        None,
        &evec(&[("COB_SORT_MEMORY", "NOT_A_NUM_K")]),
        &tmp,
        &mut err_b,
    );
    let _bad_rt2 = evaluate_runtime_config(
        None,
        &evec(&[("COB_SORT_MEMORY", "99999999999999999999G")]),
        &tmp,
        &mut err_b,
    );
    assert!(
        evaluate_runtime_config(None, &evec(&[("COB_SORT_MEMORY", "64M")]), &tmp, &mut err_b)
            .is_some()
    );

    std::fs::create_dir_all(tmp.join("dir_mf"))?;
    std::fs::write(tmp.join("file_blk"), b"x")?;
    std::fs::create_dir_all(tmp.join("dir_dep.d"))?;
    let mut ok_out = Vec::new();
    let mf_dep_spec = DependencyOutputSpec {
        mode: DependencyEmissionMode::PreprocessOnlyM,
        output_file: Some(String::from("dir_mf")),
        targets: Vec::new(),
        emit_phony_targets: false,
        assume_missing_generated: false,
    };
    assert!(write_dependency_rules(&mf_dep_spec, None, None, "a: b\n", &tmp, &mut ok_out).is_err());

    let side_dep_spec = DependencyOutputSpec {
        mode: DependencyEmissionMode::SideEffectMd,
        output_file: None,
        targets: Vec::new(),
        emit_phony_targets: false,
        assume_missing_generated: false,
    };
    assert!(
        write_dependency_rules(
            &side_dep_spec,
            Some("file_blk/out.o"),
            None,
            "a: b\n",
            &tmp,
            &mut ok_out
        )
        .is_err()
    );
    assert!(
        write_dependency_rules(
            &side_dep_spec,
            Some("dir_dep.o"),
            None,
            "a: b\n",
            &tmp,
            &mut ok_out
        )
        .is_err()
    );

    let spec_stdout = DependencyOutputSpec {
        mode: DependencyEmissionMode::PreprocessOnlyM,
        output_file: None,
        targets: Vec::new(),
        emit_phony_targets: false,
        assume_missing_generated: false,
    };
    assert!(
        write_dependency_rules(&spec_stdout, None, None, "a: b\n", &tmp, &mut FailingWriter)
            .is_err()
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes `render_diagnostics_with_caret` expansion-unwind error and missing-`cwd` fallback paths.
///
/// # Errors
///
/// Returns `CoblangError` if temporary filesystem setup fails.
///
/// # Panics
///
/// Panics if diagnostic expansion unwinding or absolute path fallback assertions fail.
#[test]
fn close_cli_features_caret_expansion_and_cwd_fallback() -> Result<()> {
    let tmp = make_temp_dir("clifeat-caret")?;
    let parsed_abs = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&[
            "-fsyntax-only",
            "-fdiagnostics-absolute-paths",
            "-fdiagnostics-show-caret",
            "rel.cob",
        ]),
    )?;
    let mut sm = SourceMap::with_limits(8, 4096, 8);
    let fid = sm.add_file(String::from("rel.cob"), String::from("line1\n"))?;
    let mut bad_exp_sink = DiagnosticSink::new(WarningPolicy::new(), 8);
    bad_exp_sink.emit(Diagnostic::error(
        DiagnosticCode::E0003Syntax,
        Some(SourceSpan::new(
            fid,
            ByteOffset::new(0),
            ByteLength::new(1),
            ExpansionId::new(99),
        )),
        String::from("bad expansion"),
    ));
    assert!(render_diagnostics_with_caret(&parsed_abs, &sm, &bad_exp_sink, &tmp, None).is_err());

    let mut ok_sink = DiagnosticSink::new(WarningPolicy::new(), 8);
    ok_sink.emit(Diagnostic::error(
        DiagnosticCode::E0003Syntax,
        Some(SourceSpan::new(
            fid,
            ByteOffset::new(0),
            ByteLength::new(1),
            ExpansionId::ROOT,
        )),
        String::from("ok span"),
    ));
    let missing_cwd = tmp.join("nonexistent_subdir");
    let rendered = render_diagnostics_with_caret(&parsed_abs, &sm, &ok_sink, &missing_cwd, None)?;
    assert!(rendered.contains("rel.cob"));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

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

/// Atomically writes `payload` to `<stem>.req_tmp` and renames it to `<stem>.req` inside `rpc_dir`.
///
/// # Arguments
///
/// * `rpc_dir` - `.coblang_host_rpc` directory path.
/// * `stem` - Request filename stem.
/// * `payload` - Raw request envelope bytes.
///
/// # Errors
///
/// Returns `CoblangError::Io` if writing or renaming the request file fails.
fn write_rpc_req_atomic(rpc_dir: &Path, stem: &str, payload: &[u8]) -> Result<()> {
    let tmp_p = rpc_dir.join(format!("{stem}.req_tmp"));
    let fin_p = rpc_dir.join(format!("{stem}.req"));
    std::fs::write(&tmp_p, payload)?;
    std::fs::rename(&tmp_p, &fin_p)?;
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

/// Sends foreground, background, `$PATH`-interpolated, and NUL-env failing `EXEC` RPC payloads.
///
/// # Arguments
///
/// * `rpc_dir` - Active `.coblang_host_rpc` directory path.
///
/// # Errors
///
/// Returns `CoblangError::Io` if writing `.req` files or polling `.done` responses fails.
///
/// # Panics
///
/// Panics if any `EXEC` response status or echoed stdout differs from expectations.
fn exercise_rpc_exec_variants(rpc_dir: &Path) -> Result<()> {
    let cat_hex = rpc_hex_encode(b"cat");
    let hi_hex = rpc_hex_encode(b"hello_stdin");
    let path_k = rpc_hex_encode(b"PATH");
    let path_v = rpc_hex_encode(b"/custom:$PATH");
    let base_k = rpc_hex_encode(b"BASE_K");
    let new_v = rpc_hex_encode(b"overridden");
    let exec_fg = format!(
        "EXEC\n{cat_hex}\n1\n{hi_hex}\nENV\t{path_k}\t{path_v}\nENV\t{base_k}\t{new_v}\nENV\tno_tab\nENV\tzz\t31\nOTHER\n"
    );
    write_rpc_req_atomic(rpc_dir, "fg", exec_fg.as_bytes())?;
    assert!(wait_for_rpc_done(&rpc_dir.join("fg.done"))?.starts_with(&format!("0\n{hi_hex}\n")));

    let plain_path_v = rpc_hex_encode(
        std::env::var("PATH")
            .unwrap_or_else(|_| String::from("/usr/bin:/bin"))
            .as_bytes(),
    );
    let true_hex = rpc_hex_encode(b"true");
    write_rpc_req_atomic(
        rpc_dir,
        "fg_nostdin",
        format!("EXEC\n{true_hex}\n1\n-\nENV\t{path_k}\t{plain_path_v}\n").as_bytes(),
    )?;
    assert!(wait_for_rpc_done(&rpc_dir.join("fg_nostdin.done"))?.starts_with("0\n"));

    let bg_cmd = rpc_hex_encode(b"true &");
    for (stem, cap, sin) in [
        ("bg_ok", "0", "-"),
        ("bg_stdin", "0", hi_hex.as_str()),
        ("bg_cap", "1", "-"),
    ] {
        write_rpc_req_atomic(
            rpc_dir,
            stem,
            format!("EXEC\n{bg_cmd}\n{cap}\n{sin}\n").as_bytes(),
        )?;
        assert!(wait_for_rpc_done(&rpc_dir.join(format!("{stem}.done")))?.starts_with("0\n"));
    }

    let nul_k = rpc_hex_encode(b"BAD\0KEY");
    let one_v = rpc_hex_encode(b"1");
    write_rpc_req_atomic(
        rpc_dir,
        "bg_err",
        format!("EXEC\n{bg_cmd}\n0\n-\nENV\t{nul_k}\t{one_v}\n").as_bytes(),
    )?;
    assert!(wait_for_rpc_done(&rpc_dir.join("bg_err.done"))?.starts_with("127\n"));

    write_rpc_req_atomic(
        rpc_dir,
        "fg_err",
        format!("EXEC\n{cat_hex}\n1\n-\nENV\t{nul_k}\t{one_v}\n").as_bytes(),
    )?;
    assert!(wait_for_rpc_done(&rpc_dir.join("fg_err.done"))?.starts_with("127\n"));
    Ok(())
}

/// Sends a single `FORK` or `WAITPID` request to `.coblang_host_rpc` and returns the `.done` payload.
///
/// # Arguments
///
/// * `rpc_dir` - `.coblang_host_rpc` directory path.
/// * `stem` - Request filename stem.
/// * `op` - `"FORK"` or `"WAITPID"`.
/// * `arg` - Plaintext operand encoded as hex in line 2.
/// * `extra_env` - Optional `(KEY, VALUE)` pairs appended as `ENV\t...` lines.
///
/// # Errors
///
/// Returns `CoblangError::Io` if writing `.req` or polling `.done` fails.
fn send_rpc_op(
    rpc_dir: &Path,
    stem: &str,
    op: &str,
    arg: &str,
    extra_env: &[(&str, &str)],
) -> Result<String> {
    use std::fmt::Write as _;
    let mut body = format!("{op}\n{}\n0\n-\n", rpc_hex_encode(arg.as_bytes()));
    for (k, v) in extra_env {
        let _ignored = writeln!(
            body,
            "ENV\t{}\t{}",
            rpc_hex_encode(k.as_bytes()),
            rpc_hex_encode(v.as_bytes())
        );
    }
    let tmp_req = rpc_dir.join(format!("{stem}.req_tmp"));
    let fin_req = rpc_dir.join(format!("{stem}.req"));
    std::fs::write(&tmp_req, body.as_bytes())?;
    std::fs::rename(&tmp_req, &fin_req)?;
    wait_for_rpc_done(&rpc_dir.join(format!("{stem}.done")))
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

/// Exercises `fork_stdio` write/rename failures, silent children, unknown PIDs, and `rpc_dir` removal.
///
/// # Arguments
///
/// * `rpc_dir` - Active `.coblang_host_rpc` directory path.
///
/// # Errors
///
/// Returns `CoblangError::Io` if staging directory blockers or polling `.done` files fails.
///
/// # Panics
///
/// Panics if any `WAITPID` response differs from expected status or output.
fn exercise_fork_sidecar_blockers_and_teardown(rpc_dir: &Path) -> Result<()> {
    let f4 = send_rpc_op(
        rpc_dir,
        "f4",
        "FORK",
        "4:100",
        &[("MOCK_WT_SLEEP_MS", "200"), ("MOCK_WT_ERR", "eonly")],
    )?;
    let pid4 = f4.lines().next().unwrap_or("0").trim().to_owned();
    let fin4 = rpc_dir.join(format!("fork_stdio_{pid4}.done"));
    std::fs::create_dir_all(&fin4)?;
    std::fs::write(fin4.join("keep"), b"1")?;
    assert!(send_rpc_op(rpc_dir, "w4", "WAITPID", &pid4, &[])?.contains(&rpc_hex_encode(b"eonly")));

    let f5 = send_rpc_op(
        rpc_dir,
        "f5",
        "FORK",
        "5:100",
        &[("MOCK_WT_SLEEP_MS", "200"), ("MOCK_WT_OUT", "tmp_blk")],
    )?;
    let pid5 = f5.lines().next().unwrap_or("0").trim().to_owned();
    std::fs::create_dir_all(rpc_dir.join(format!("fork_stdio_{pid5}.tmp")))?;
    assert!(
        send_rpc_op(rpc_dir, "w5", "WAITPID", &pid5, &[])?.contains(&rpc_hex_encode(b"tmp_blk"))
    );

    let f6 = send_rpc_op(rpc_dir, "f6", "FORK", "6:100", &[])?;
    let pid6 = f6.lines().next().unwrap_or("0").trim().to_owned();
    assert_eq!(
        send_rpc_op(rpc_dir, "w6", "WAITPID", &pid6, &[])?,
        "0\n\n\n"
    );

    assert!(send_rpc_op(rpc_dir, "w_unk", "WAITPID", "999999", &[])?.starts_with("-1\n"));
    assert!(send_rpc_op(rpc_dir, "w_bad", "WAITPID", "not_int", &[])?.starts_with("-1\n"));

    let _f_unwaited = send_rpc_op(rpc_dir, "f_unw", "FORK", "7:100", &[])?;
    std::fs::remove_dir_all(rpc_dir)?;
    std::thread::sleep(Duration::from_millis(80));
    Ok(())
}

/// Verifies `-conf=` `include` resolution across local, `COB_CONFIG_DIR`, and missing `.inc` files.
///
/// # Arguments
///
/// * `tmp` - Temporary workspace directory containing `p.cob`.
///
/// # Errors
///
/// Returns `CoblangError::Io` if staging `.conf` or `.inc` fixtures fails.
///
/// # Panics
///
/// Panics if missing `.inc` succeeds or valid `.conf` compilation fails.
fn assert_conf_include_resolution(tmp: &Path) -> Result<()> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let cfg_dir = tmp.join("alt_cfg");
    std::fs::create_dir_all(&cfg_dir)?;
    std::fs::write(tmp.join("local.inc"), b"name: \"local\"\n")?;
    std::fs::write(cfg_dir.join("alt.inc"), b"name: \"alt\"\n")?;
    std::fs::write(
        tmp.join("test.conf"),
        b"include \"local.inc\"\ninclude \"alt.inc\"\n",
    )?;
    std::fs::write(tmp.join("bad_inc.conf"), b"include \"missing.inc\"\n")?;
    assert_ne!(
        execute_compiler_driver(
            DriverFlavor::Coblang,
            &svec(&["-fsyntax-only", "-conf=bad_inc.conf", "p.cob"]),
            &evec(&[("COB_CONFIG_DIR", "alt_cfg")]),
            tmp,
            &mut out,
            &mut err,
        ),
        0
    );
    let mut cp_in = std::io::Cursor::new(MIN_COB.as_bytes());
    assert_eq!(
        execute_compiler_driver_with_stdin(
            DriverFlavor::Coblang,
            &svec(&[
                "-fsyntax-only",
                "-conf=test.conf",
                "-fdump=unknown_scope",
                "-fno-dump=unknown_scope",
                "-finput-charset=CP1252",
                "-",
            ]),
            &evec(&[("COB_CONFIG_DIR", "alt_cfg")]),
            tmp,
            &mut cp_in,
            &mut out,
            &mut err,
        ),
        0
    );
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
        "out_blk.c/p.c",
        "out_h.c.h",
        "out_lh.c.l.h",
        "dir_blk.mlir/p.mlir",
        "dir_blk.s/p.s",
        "dir_blk.o/p.o",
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
    std::fs::write(tmp.join("comp.c"), b"int comp_helper(void) { return 0; }\n")?;
    let mut out = Vec::new();
    let mut err = Vec::new();

    assert!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&["-c", "-flto", "comp.c", "-o", "comp.o"]),
            &evec(&[("COBLANG_CLANG", "/nonexistent_coblang_clang_xyz")]),
            &tmp,
            &mut out,
            &mut err,
        )
        .is_err()
    );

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

/// Executes valid C companion and freestanding WebAssembly driver invocations against mock toolchains.
///
/// # Arguments
///
/// * `tmp` - Temporary workspace directory.
/// * `env` - Mock toolchain environment variables.
/// * `wasi_sys` - Fake WASI sysroot directory.
/// * `free_sys` - Fake freestanding sysroot directory.
///
/// # Panics
///
/// Panics if any driver invocation returns a non-zero exit code.
fn assert_wasm_companion_and_freestanding_cases(
    tmp: &Path,
    env: &[(String, String)],
    wasi_sys: &Path,
    free_sys: &Path,
) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let abs_free_flag = format!("--wasm-sysroot={}", free_sys.display());
    let wasi_flag = format!("--wasm-sysroot={}", wasi_sys.display());
    for ok_c_args in [
        &[
            "-c",
            "--target=wasm32-unknown-unknown",
            "--wasm-sysroot=rel_free_sys",
            "dlm.c",
            "-o",
            "d1.o",
        ] as &[&str],
        &[
            "-c",
            "--target=wasm32-unknown-unknown",
            &abs_free_flag,
            "dlm.c",
            "-o",
            "d2.o",
        ],
        &[
            "-c",
            "--target=wasm32-unknown-unknown",
            "dlm.c",
            "-o",
            "d3.o",
        ],
        &[
            "-c",
            "--target=wasm32-wasip1-threads",
            &wasi_flag,
            "dlm.c",
            "-o",
            "d4.o",
        ],
        &[
            "--target=wasm32-unknown-unknown",
            &abs_free_flag,
            "-x",
            "p.cob",
            "-o",
            "fc.wasm",
        ],
        &[
            "--target=wasm32-unknown-unknown",
            &abs_free_flag,
            "-m",
            "p.cob",
            "-o",
            "fm.wasm",
        ],
        &[
            "--target=wasm32-unknown-unknown",
            &abs_free_flag,
            "-m",
            "-j",
            "p.cob",
            "-o",
            "fj.wasm",
        ],
        &[
            "--target=wasm32-unknown-unknown",
            &abs_free_flag,
            "--emit-js-glue=fg_d",
            "-m",
            "p.cob",
            "-o",
            "fg.wasm",
        ],
    ] {
        assert_eq!(
            execute_compiler_driver(
                DriverFlavor::Coblang,
                &svec(ok_c_args),
                env,
                tmp,
                &mut out,
                &mut err
            ),
            0
        );
    }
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
    std::fs::write(tmp.join("valid.s"), b".text\n")?;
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

/// Asserts WebAssembly linker, sysroot, `wasm-opt`, and component packaging error branches.
///
/// # Arguments
///
/// * `tmp` - Temporary workspace directory.
/// * `base_env` - Baseline mock toolchain environment variables.
/// * `wasi_flag` - `--wasm-sysroot=...` flag pointing to the fake WASI sysroot.
///
/// # Errors
///
/// Returns `CoblangError` if staging the failing mock `wasm-ld` script fails.
///
/// # Panics
///
/// Panics if any malformed WebAssembly linker or postprocessor invocation unexpectedly succeeds.
fn assert_wasm_linker_and_postprocess_errors(
    tmp: &Path,
    base_env: &[(String, String)],
    wasi_flag: &str,
) -> Result<()> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let fail_ld = tmp.join("fail-wasm-ld");
    write_exec_script(&fail_ld, "#!/bin/sh\nexit 1\n")?;
    let fail_tool_s = fail_ld.display().to_string();
    let fail_ld_flag = format!("--wasm-ld={fail_tool_s}");
    for (bad_w_args, extra_kv) in [
        (
            &[
                "--target=wasm32-wasip1",
                "--wasm-ld=/no_such_ld",
                "-x",
                "p.cob",
            ] as &[&str],
            None,
        ),
        (
            &[
                "--target=wasm64-unknown-unknown",
                "--wasm-sysroot=/no_such_wasm64_sysroot",
                "-x",
                "p.cob",
            ],
            None,
        ),
        (
            &[
                "--target=wasm32-wasip1",
                wasi_flag,
                "-x",
                "p.cob",
                "-o",
                "file_blk/w.wasm",
            ],
            None,
        ),
        (
            &[
                "--target=wasm32-wasip1",
                wasi_flag,
                &fail_ld_flag,
                "-x",
                "p.cob",
                "-o",
                "lf.wasm",
            ],
            None,
        ),
        (
            &[
                "--target=wasm32-wasip1",
                wasi_flag,
                "-O2",
                "-fwasm-opt",
                "-x",
                "p.cob",
            ],
            Some(("COBLANG_WASM_OPT", fail_tool_s.as_str())),
        ),
        (
            &[
                "--target=wasm32-wasip1",
                wasi_flag,
                "--wasm-component",
                "-x",
                "p.cob",
            ],
            Some(("COBLANG_WASM_TOOLS", fail_tool_s.as_str())),
        ),
        (
            &[
                "--target=wasm32-wasip1",
                wasi_flag,
                "-x",
                "p.cob",
                "-o",
                "w_blk_dir.c",
            ],
            None,
        ),
    ] {
        let mut env = base_env.to_vec();
        if let Some((k, v)) = extra_kv {
            env.push((String::from(k), String::from(v)));
        }
        assert!(
            execute_compiler_driver_typed(
                DriverFlavor::Coblang,
                &svec(bad_w_args),
                &env,
                tmp,
                &mut out,
                &mut err
            )
            .is_err(),
            "expected Err for {bad_w_args:?}"
        );
    }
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

/// Exercises all `--wasm-shell-wrapper` compilation modes (`-C`, `-c`, `-m`, `-m -j`, `-x -j`, `-x`) and launcher blockers.
///
/// # Arguments
///
/// * `tmp` - Active sandbox directory.
/// * `sys_s` - Fake WASI sysroot path string.
/// * `env` - Mock `(KEY, VALUE)` toolchain overrides.
///
/// # Errors
///
/// Returns `CoblangError::Io` if staging blocker directories fails.
///
/// # Panics
///
/// Panics if any wrapper mode return code differs from expectations.
fn exercise_wasm_shell_wrapper_modes(
    tmp: &Path,
    sys_s: &str,
    env: &[(String, String)],
) -> Result<()> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    for wrapper_tail in [
        &["-C", "p.cob"] as &[&str],
        &["-c", "p.cob", "-o", "only_obj.o"],
        &["-x", "p.cob"],
        &["-m", "p.cob", "ext_pre.o", "-o", "m1.so"],
        &["-m", "-j", "p.cob", "-o", "mj.so"],
        &["-x", "-j", "p.cob", "-o", "xj_exe"],
        &["-x", "p.cob", "-o", "wrap_app.c"],
        &["-x", "p.cob", "-o", "nonwasm_exe"],
    ] {
        let mut full = vec!["--wasm-shell-wrapper", "wasm32-wasip1", sys_s, "ex'ec"];
        full.extend_from_slice(wrapper_tail);
        assert_eq!(
            execute_compiler_driver(
                DriverFlavor::Cobc,
                &svec(&full),
                env,
                tmp,
                &mut out,
                &mut err
            ),
            0
        );
    }
    std::fs::write(tmp.join(".wasm_objs").join("notes.txt"), b"ignore")?;
    assert_ne!(
        execute_compiler_driver(
            DriverFlavor::Cobc,
            &svec(&[
                "--wasm-shell-wrapper",
                "wasm32-wasip1",
                sys_s,
                "exec",
                "-x",
                "bad.cob"
            ]),
            env,
            tmp,
            &mut out,
            &mut err,
        ),
        0
    );
    let mut stdin1 = std::io::Cursor::new(MIN_COB.as_bytes());
    assert_eq!(
        execute_compiler_driver_with_stdin(
            DriverFlavor::Cobc,
            &svec(&[
                "--wasm-shell-wrapper",
                "wasm32-wasip1",
                sys_s,
                "exec",
                "-x",
                "-"
            ]),
            env,
            tmp,
            &mut stdin1,
            &mut out,
            &mut err,
        ),
        0
    );

    for (blk_dir, out_name) in [
        ("blk1.__coblang.wasm", "blk1"),
        ("blk2.__coblang.relink", "blk2"),
    ] {
        std::fs::create_dir_all(tmp.join(blk_dir))?;
        std::fs::write(tmp.join(blk_dir).join("k"), b"1")?;
        let wrap_res = execute_compiler_driver_typed(
            DriverFlavor::Cobc,
            &svec(&[
                "--wasm-shell-wrapper",
                "wasm32-wasip1",
                sys_s,
                "exec",
                "-x",
                "p.cob",
                "-o",
                out_name,
            ]),
            env,
            tmp,
            &mut out,
            &mut err,
        );
        assert!(
            wrap_res.is_err(),
            "expected Err for {out_name}: got {wrap_res:?}, stderr={}",
            String::from_utf8_lossy(&err)
        );
    }
    Ok(())
}

/// Exercises `--wasm-run-cmd` argument checks and `.wasm_objs` lazy relinking branches.
///
/// # Arguments
///
/// * `tmp` - Active sandbox directory containing wrapped executables.
/// * `env` - Mock `(KEY, VALUE)` toolchain overrides.
///
/// # Errors
///
/// Returns `CoblangError::Io` if writing `.relink` or `.wasm_objs` test files fails.
///
/// # Panics
///
/// Panics if any `execute_cobcrun_driver` return code assertion fails.
fn exercise_wasm_run_cmd_relinking(tmp: &Path, env: &[(String, String)]) -> Result<()> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        execute_cobcrun_driver(&svec(&["--wasm-run-cmd"]), env, tmp, &mut out, &mut err),
        1
    );
    assert_eq!(
        execute_cobcrun_driver(
            &svec(&["--wasm-run-cmd", "only1"]),
            env,
            tmp,
            &mut out,
            &mut err
        ),
        1
    );
    assert_eq!(
        execute_cobcrun_driver(
            &svec(&["--wasm-run-cmd", "no_relink.wasm", "no_relink"]),
            &[],
            tmp,
            &mut out,
            &mut err,
        ),
        1
    );

    std::fs::write(tmp.join("ghost.__coblang.relink"), b"00\n")?;
    let ghost_w = tmp.join("ghost.__coblang.wasm").display().to_string();
    assert_eq!(
        execute_cobcrun_driver(
            &svec(&["--wasm-run-cmd", &ghost_w, "ghost"]),
            env,
            tmp,
            &mut out,
            &mut err
        ),
        1
    );

    let emp_w = tmp.join("emp.__coblang.wasm");
    std::fs::write(&emp_w, MIN_CMD_WASM)?;
    std::fs::write(tmp.join("emp.__coblang.relink"), b"\n\n30\n")?;
    assert_eq!(
        execute_cobcrun_driver(
            &svec(&["--wasm-run-cmd", &emp_w.display().to_string(), "emp"]),
            env,
            tmp,
            &mut out,
            &mut err,
        ),
        0
    );

    let aout_wasm = tmp.join("a.out.__coblang.wasm").display().to_string();
    std::fs::write(tmp.join(".wasm_objs").join("added_later.o"), MIN_CMD_WASM)?;
    assert_eq!(
        execute_cobcrun_driver(
            &svec(&["--wasm-run-cmd", &aout_wasm, "a.out"]),
            env,
            tmp,
            &mut out,
            &mut err
        ),
        0
    );
    assert_eq!(
        execute_cobcrun_driver(
            &svec(&["--wasm-run-cmd", &aout_wasm, "a.out"]),
            env,
            tmp,
            &mut out,
            &mut err
        ),
        0
    );

    let p_wasm = tmp.join("p.__coblang.wasm").display().to_string();
    let no_sys_relink = format!(
        "{}\n\n{}\n{}\n{}\n",
        rpc_hex_encode(b"wasm32-wasip1"),
        rpc_hex_encode(b"99"),
        rpc_hex_encode(b"-x"),
        rpc_hex_encode(b"p.cob")
    );
    std::fs::write(tmp.join("p.__coblang.relink"), no_sys_relink.as_bytes())?;
    std::thread::sleep(Duration::from_millis(10));
    std::fs::write(tmp.join(".wasm_objs").join("newer.o"), MIN_CMD_WASM)?;
    assert_eq!(
        execute_cobcrun_driver(
            &svec(&["--wasm-run-cmd", &p_wasm, "p"]),
            env,
            tmp,
            &mut out,
            &mut err
        ),
        0
    );
    exercise_wasm_run_cmd_mtime_parity(tmp, env)
}

/// Exercises `maybe_relink_wasm_shell_executable` when no `.o` is newer than `<exe>.__coblang.wasm`.
///
/// # Arguments
///
/// * `tmp` - Active sandbox directory containing `.wasm_objs`.
/// * `env` - Mock `(KEY, VALUE)` toolchain overrides.
///
/// # Errors
///
/// Returns `CoblangError::Io` if reading `.wasm_objs` or writing `.relink` fixtures fails.
///
/// # Panics
///
/// Panics if `execute_cobcrun_driver` exits non-zero.
fn exercise_wasm_run_cmd_mtime_parity(tmp: &Path, env: &[(String, String)]) -> Result<()> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    std::thread::sleep(Duration::from_millis(25));
    let o_cnt = std::fs::read_dir(tmp.join(".wasm_objs"))?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "o"))
        .count();
    let up_w = tmp.join("uptodate.__coblang.wasm");
    for rec_cnt in [o_cnt, o_cnt + 5] {
        std::fs::write(&up_w, MIN_CMD_WASM)?;
        let relink_doc = format!(
            "{}\n\n{}\n{}\n{}\n",
            rpc_hex_encode(b"wasm32-wasip1"),
            rpc_hex_encode(rec_cnt.to_string().as_bytes()),
            rpc_hex_encode(b"-x"),
            rpc_hex_encode(b"p.cob")
        );
        std::fs::write(tmp.join("uptodate.__coblang.relink"), relink_doc.as_bytes())?;
        assert_eq!(
            execute_cobcrun_driver(
                &svec(&["--wasm-run-cmd", &up_w.display().to_string(), "uptodate"]),
                env,
                tmp,
                &mut out,
                &mut err,
            ),
            0
        );
    }
    Ok(())
}

/// Exercises `_coblang_cfg/wasm_target.txt` `cobcrun` handling when `.wasm_objs` is empty.
///
/// # Arguments
///
/// * `tmp` - Parent sandbox directory.
/// * `env` - Mock `(KEY, VALUE)` toolchain overrides.
///
/// # Errors
///
/// Returns `CoblangError::Io` if creating the empty sandbox or files fails.
///
/// # Panics
///
/// Panics if missing-module diagnostics or direct `.wasm` fallback assertions fail.
fn exercise_wasm_empty_sandbox_cobcrun(tmp: &Path, env: &[(String, String)]) -> Result<()> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let empty_objs_dir = tmp.join("empty_sandbox");
    std::fs::create_dir_all(empty_objs_dir.join("_coblang_cfg"))?;
    let mut env_no_host_rt = env.to_vec();
    env_no_host_rt.push((
        String::from("COBLANG_RT_LIB_DIR"),
        empty_objs_dir.join("no_host_rt").display().to_string(),
    ));
    for cfg_body in ["", "   \n", "wasm32-wasip1\n"] {
        std::fs::write(
            empty_objs_dir.join("_coblang_cfg").join("wasm_target.txt"),
            cfg_body.as_bytes(),
        )?;
        err.clear();
        let rc = execute_cobcrun_driver(
            &svec(&["-M", "MISSING_PRELOAD_E", "MISSING_E"]),
            &env_no_host_rt,
            &empty_objs_dir,
            &mut out,
            &mut err,
        );
        if cfg_body.trim() == "wasm32-wasip1" {
            let err_s = String::from_utf8_lossy(&err);
            assert_eq!(rc, 1);
            assert!(err_s.contains("preloading of 'MISSING_PRELOAD_E' failed"));
            assert!(err_s.contains("module 'MISSING_E' not found"));
        }
    }
    std::fs::write(empty_objs_dir.join("DIRECT_E.so"), MIN_REACTOR_WASM)?;
    assert_eq!(
        execute_cobcrun_driver(
            &svec(&["DIRECT_E"]),
            env,
            &empty_objs_dir,
            &mut out,
            &mut err,
        ),
        0
    );
    Ok(())
}

/// Exercises `_coblang_cfg/wasm_target.txt` staged `.wasm_objs` `cobcrun` linking and execution branches.
///
/// # Arguments
///
/// * `tmp` - Active sandbox directory containing `.wasm_objs`.
/// * `sys_s` - Fake WASI sysroot path string.
/// * `env` - Mock `(KEY, VALUE)` toolchain overrides.
///
/// # Errors
///
/// Returns `CoblangError::Io` if staging `_coblang_cfg` files or permissions fails.
///
/// # Panics
///
/// Panics if any staged `cobcrun` exit code assertion fails.
fn exercise_wasm_staged_cobcrun(tmp: &Path, sys_s: &str, env: &[(String, String)]) -> Result<()> {
    exercise_wasm_empty_sandbox_cobcrun(tmp, env)?;
    let mut out = Vec::new();
    let mut err = Vec::new();

    std::fs::create_dir_all(tmp.join("_coblang_cfg"))?;
    std::fs::write(
        tmp.join("_coblang_cfg").join("wasm_target.txt"),
        b"wasm32-wasip1\n",
    )?;
    assert_eq!(
        execute_cobcrun_driver(&svec(&["NO_SUCH_MOD"]), env, tmp, &mut out, &mut err),
        1
    );

    std::fs::write(tmp.join("MOD1.so"), MIN_REACTOR_WASM)?;
    let mut env_pl = env.to_vec();
    env_pl.push((
        String::from("COB_PRE_LOAD"),
        String::from("MOD1::MISSING_PL;MOD1"),
    ));

    set_unix_mode(&tmp.join("_coblang_cfg"), 0o555)?;
    let _ro_rc = execute_cobcrun_driver(
        &svec(&["-M", "MOD1", "GAPPROG"]),
        &env_pl,
        tmp,
        &mut out,
        &mut err,
    );
    set_unix_mode(&tmp.join("_coblang_cfg"), 0o755)?;

    let fail_ld = tmp.join("fail_cobcrun_ld");
    write_exec_script(&fail_ld, "#!/bin/sh\nexit 1\n")?;
    let mut env_fail_ld = env_pl.clone();
    env_fail_ld.push((
        String::from("COBLANG_WASM_LD"),
        fail_ld.display().to_string(),
    ));
    let _fail_ld_rc =
        execute_cobcrun_driver(&svec(&["MOD1"]), &env_fail_ld, tmp, &mut out, &mut err);

    std::fs::write(
        tmp.join("_coblang_cfg").join("wasm_target.txt"),
        format!("wasm32-wasip1\n{sys_s}\n").as_bytes(),
    )?;
    assert_eq!(
        execute_cobcrun_driver(&svec(&["MOD1"]), env, tmp, &mut out, &mut err),
        0
    );
    assert_eq!(
        execute_cobcrun_driver(
            &svec(&["-M", ".", "GAPPROG"]),
            &env_pl,
            tmp,
            &mut out,
            &mut err
        ),
        0
    );

    let mut env_with_lib = env_pl.clone();
    env_with_lib.push((String::from("COB_LIBRARY_PATH"), String::from(".")));
    assert_eq!(
        execute_cobcrun_driver(
            &svec(&["-M", ".", "GAPPROG"]),
            &env_with_lib,
            tmp,
            &mut out,
            &mut err
        ),
        0
    );

    let mut env_no_wt = env_pl;
    env_no_wt.push((
        String::from("COBLANG_WASMTIME"),
        String::from("/nonexistent_wt_cobcrun"),
    ));
    assert_eq!(
        execute_cobcrun_driver(
            &svec(&["-M", ".", "GAPPROG"]),
            &env_no_wt,
            tmp,
            &mut out,
            &mut err
        ),
        1
    );
    Ok(())
}
