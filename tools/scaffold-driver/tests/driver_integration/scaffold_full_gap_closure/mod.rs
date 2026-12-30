//! Modularized integration tests for `scaffold_full_gap_closure`.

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
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Shared helper slice `helpers_ext`.
mod helpers_ext;
use self::helpers_ext::*;
/// Child test slice `gap_readonly_wasm_and_cobcrun`.
mod gap_readonly_wasm_and_cobcrun;

/// Minimal valid COBOL source program used across driver pipeline tests.
const MIN_COB: &str = "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. GAPPROG.\n       PROCEDURE DIVISION.\n           STOP RUN.\n";

/// Minimal valid 30-byte WebAssembly core command module exporting `_start() -> ()`.
const MIN_CMD_WASM: &[u8] = b"\0asm\x01\x00\x00\x00\x01\x04\x01\x60\x00\x00\x03\x02\x01\x00\x07\x0a\x01\x06_start\x00\x00\x0a\x04\x01\x02\x00\x0b";

/// Minimal valid 29-byte WebAssembly core reactor module exporting `MOD1() -> i32`.
const MIN_REACTOR_WASM: &[u8] = b"\0asm\x01\x00\x00\x00\x01\x05\x01\x60\x00\x01\x7f\x03\x02\x01\x00\x07\x08\x01\x04MOD1\x00\x00\x0a\x06\x01\x04\x00\x41\x00\x0b";

/// Minimal valid WebAssembly core module carrying `shared` + `memory64` linear memory flags (`0x07`).
const SHARED_MEM64_WASM: &[u8] = b"\0asm\x01\x00\x00\x00\x05\x04\x01\x07\x01\x02";

/// Cached compiled cross-platform mock WebAssembly tool dispatcher executable path.
static MOCK_WASM_STUB_BIN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Mutex serializing one-time `rustc` compilation of [`MOCK_WASM_STUB_BIN`].
static MOCK_WASM_STUB_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Standalone Rust source compiled once into [`MOCK_WASM_STUB_BIN`] to emulate `wasm-ld`, `clang`,
/// `wasmtime`, and failing tool stubs portably across Windows (`CreateProcessW` PE `.exe`) and POSIX.
const MOCK_WASM_STUB_RS: &str = concat!(
    "use std::io::Write as _;\n",
    "const MIN_CMD: &[u8] = b\"\\0asm\\x01\\x00\\x00\\x00\\x01\\x04\\x01\\x60\\x00\\x00\\x03\\x02\\x01\\x00\\x07\\x0a\\x01\\x06_start\\x00\\x00\\x0a\\x04\\x01\\x02\\x00\\x0b\";\n",
    "fn last_dash_o(args: &[String]) -> Option<&str> {\n",
    "    let mut out = None;\n",
    "    let mut idx = 0;\n",
    "    while idx < args.len() {\n",
    "        if args.get(idx).map(String::as_str) == Some(\"-o\") {\n",
    "            idx += 1;\n",
    "            if let Some(val) = args.get(idx) {\n",
    "                out = Some(val.as_str());\n",
    "            }\n",
    "        }\n",
    "        idx += 1;\n",
    "    }\n",
    "    out\n",
    "}\n",
    "fn main() {\n",
    "    let stem = std::env::current_exe()\n",
    "        .ok()\n",
    "        .or_else(|| std::env::args_os().next().map(std::path::PathBuf::from))\n",
    "        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()))\n",
    "        .unwrap_or_default();\n",
    "    if stem.contains(\"fail\") {\n",
    "        std::process::exit(1);\n",
    "    }\n",
    "    let args: Vec<String> = std::env::args().skip(1).collect();\n",
    "    if stem.contains(\"wasm-ld\") {\n",
    "        if std::env::var(\"MOCK_LD_FAIL\").as_deref() == Ok(\"1\") {\n",
    "            std::process::exit(1);\n",
    "        }\n",
    "        if let Some(dst) = last_dash_o(&args) {\n",
    "            let body: &[u8] = if dst.contains(\"nonwasm\") { b\"not_wasm_text\\n\" } else { MIN_CMD };\n",
    "            if std::fs::write(dst, body).is_err() {\n",
    "                std::process::exit(1);\n",
    "            }\n",
    "        }\n",
    "        std::process::exit(0);\n",
    "    }\n",
    "    if stem.contains(\"clang\") {\n",
    "        if std::env::var(\"MOCK_CLANG_FAIL\").as_deref() == Ok(\"1\") {\n",
    "            std::process::exit(1);\n",
    "        }\n",
    "        if let Some(dst) = last_dash_o(&args) {\n",
    "            if std::fs::write(dst, MIN_CMD).is_err() {\n",
    "                std::process::exit(1);\n",
    "            }\n",
    "        }\n",
    "        std::process::exit(0);\n",
    "    }\n",
    "    let mut sleep_ms = std::env::var(\"MOCK_WT_SLEEP_MS\").unwrap_or_default();\n",
    "    let mut out_s = std::env::var(\"MOCK_WT_OUT\").unwrap_or_default();\n",
    "    let mut err_s = std::env::var(\"MOCK_WT_ERR\").unwrap_or_default();\n",
    "    let mut rc_s = std::env::var(\"MOCK_WT_RC\").unwrap_or_default();\n",
    "    let mut idx = 0;\n",
    "    while idx < args.len() {\n",
    "        if args.get(idx).map(String::as_str) == Some(\"--env\") {\n",
    "            idx += 1;\n",
    "            if let Some(kv) = args.get(idx) {\n",
    "                if let Some(v) = kv.strip_prefix(\"MOCK_WT_SLEEP_MS=\") {\n",
    "                    sleep_ms = String::from(v);\n",
    "                } else if let Some(v) = kv.strip_prefix(\"MOCK_WT_OUT=\") {\n",
    "                    out_s = String::from(v);\n",
    "                } else if let Some(v) = kv.strip_prefix(\"MOCK_WT_ERR=\") {\n",
    "                    err_s = String::from(v);\n",
    "                } else if let Some(v) = kv.strip_prefix(\"MOCK_WT_RC=\") {\n",
    "                    rc_s = String::from(v);\n",
    "                }\n",
    "            }\n",
    "        }\n",
    "        idx += 1;\n",
    "    }\n",
    "    if !sleep_ms.is_empty() && sleep_ms != \"0\" {\n",
    "        std::thread::sleep(std::time::Duration::from_millis(40));\n",
    "    }\n",
    "    if !out_s.is_empty() {\n",
    "        let _ = std::io::stdout().write_all(out_s.as_bytes());\n",
    "        let _ = std::io::stdout().flush();\n",
    "    }\n",
    "    if !err_s.is_empty() {\n",
    "        let _ = std::io::stderr().write_all(err_s.as_bytes());\n",
    "        let _ = std::io::stderr().flush();\n",
    "    }\n",
    "    std::process::exit(rc_s.parse::<i32>().unwrap_or(0));\n",
    "}\n",
);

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

/// Updates directory/file write permissions on `path` (`chmod` on Unix, `icacls` DACL on Windows directories).
///
/// # Arguments
///
/// * `path` - Filesystem path to update.
/// * `mode` - Octal permission bits (`0o555` denies directory file creation; `0o755` restores write access).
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
        let writable = (mode & 0o200) != 0;
        std::fs::set_permissions(path, meta.permissions())?;
        if meta.is_dir() {
            let icacls_args: [&str; 2] = if writable {
                ["/remove:d", "*S-1-1-0"]
            } else {
                ["/deny", "*S-1-1-0:(WD,AD)"]
            };
            let _ignored = std::process::Command::new("icacls")
                .arg(path)
                .args(icacls_args)
                .output();
        }
    }
    Ok(())
}

/// Compiles [`MOCK_WASM_STUB_RS`] once per test process and copies it to `<dst_dir>/<stem>[.exe]`.
///
/// # Arguments
///
/// * `dst_dir` - Directory into which the mock tool binary is copied.
/// * `stem` - Executable stem determining dispatch behavior (`mock-wasm-ld`, `mock-clang`, `mock-wasmtime`, `*fail*`).
///
/// # Errors
///
/// Returns `CoblangError` if invoking `rustc`, copying the binary, or updating permissions fails.
fn stage_mock_wasm_tool_bin(dst_dir: &Path, stem: &str) -> Result<PathBuf> {
    let master = if let Some(cached) = MOCK_WASM_STUB_BIN.get() {
        cached.clone()
    } else {
        let _guard = MOCK_WASM_STUB_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cached) = MOCK_WASM_STUB_BIN.get() {
            cached.clone()
        } else {
            let build_dir =
                std::env::temp_dir().join(format!("coblang-scaf-mock-stub-{}", std::process::id()));
            std::fs::create_dir_all(&build_dir)?;
            let src_path = build_dir.join("mock_wasm_stub.rs");
            let bin_name = if cfg!(windows) {
                "mock_wasm_stub.exe"
            } else {
                "mock_wasm_stub"
            };
            let bin_path = build_dir.join(bin_name);
            std::fs::write(&src_path, MOCK_WASM_STUB_RS)?;
            let status = std::process::Command::new("rustc")
                .arg(&src_path)
                .arg("-o")
                .arg(&bin_path)
                .status()?;
            if !status.success() {
                return Err(coblang_common::CoblangError::Io(std::io::Error::other(
                    "rustc failed to compile mock_wasm_stub.rs",
                )));
            }
            let _stored = MOCK_WASM_STUB_BIN.set(bin_path.clone());
            bin_path
        }
    };
    let file_name = if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        String::from(stem)
    };
    let dst = dst_dir.join(file_name);
    let _copied = std::fs::copy(&master, &dst)?;
    set_unix_mode(&dst, 0o755)?;
    Ok(dst)
}

/// Creates mock `wasm-ld`, `clang`, and `wasmtime` executables plus WASI and freestanding sysroots.
///
/// # Arguments
///
/// * `root` - Base temporary directory in which `_mocks` and sysroots are staged.
///
/// # Errors
///
/// Returns `CoblangError::Io` if staging any mock executable or sysroot file fails.
fn stage_mock_wasm_toolchain(root: &Path) -> Result<(PathBuf, PathBuf, PathBuf, PathBuf, PathBuf)> {
    let mocks = root.join("_mocks");
    std::fs::create_dir_all(&mocks)?;

    let mock_ld = stage_mock_wasm_tool_bin(&mocks, "mock-wasm-ld")?;
    let mock_clang = stage_mock_wasm_tool_bin(&mocks, "mock-clang")?;
    let mock_wt = stage_mock_wasm_tool_bin(&mocks, "mock-wasmtime")?;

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
    let fail_ld = stage_mock_wasm_tool_bin(tmp, "fail-wasm-ld")?;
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
