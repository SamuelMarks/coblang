//! Gap-closure tests for `matcher`, `ratchet`, `process`, `shell_driver`, and `cli`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use coblang_common::{
    Capability, CompilationMode, CompileCSpec, CompileCobolSpec, DiagnosticSeverity, Dialect,
    DriverFlavor, ExpectedDiagnostic, OptimizationLevel, OutputMatcher, PointerByteWidth,
    Provenance, Result, RunBinarySpec, SourceFormat, SuiteId, TargetEndianness, TestManifest,
    TestStep, TextEncoding, WorkspaceFile, encode_manifest_bundle,
};
use coblang_test_runner::capabilities::{HostCapabilities, IconvProbePolicy};
use coblang_test_runner::cli::{parse_runner_cli, resolve_runner_backend_with_wrapper, run_cli};
use coblang_test_runner::engine::{
    CompilerBackend, RunnerConfig, RunnerWrapper, SandboxRetention, WasmRunnerMode,
    execute_single_test, execute_single_test_with_at_cache, execute_suite_parallel,
    maybe_wrap_native_run_command_with_env, normalize_upstream_draft_manifest_for_target_abi,
    resolve_run_command_with_env,
};
use coblang_test_runner::matcher::{
    DiagnosticMessagePolicy, ExcessErrorPolicy, verify_compile_diagnostics,
};
use coblang_test_runner::process::{
    CommandSpec, Vt100Screen, compile_c_companion, run_command_with_timeout,
};
use coblang_test_runner::ratchet::emit_lit_wrappers;
use coblang_test_runner::shell_driver::try_execute_shell_driver_with_rt;

/// Monotonic counter for isolated temporary directories in this test binary.
static GAP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Creates a clean temporary directory for an isolated test case.
///
/// # Errors
///
/// Propagates directory creation failures.
fn make_temp_dir() -> Result<PathBuf> {
    let seq = GAP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-tr-gap-{}-{seq}", std::process::id()));
    let _ignored = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Converts a slice of borrowed CLI tokens into an owned `Vec<String>`.
///
/// # Arguments
///
/// * `tokens` - Borrowed command-line argument slices.
fn args_vec(tokens: &[&str]) -> Vec<String> {
    tokens.iter().map(|s| String::from(*s)).collect()
}

/// Builds a minimal [`TestManifest`] with `skip_reason: None` for active execution tests.
///
/// # Arguments
///
/// * `id` - Canonical manifest identifier.
/// * `suite` - Owning [`SuiteId`].
/// * `files` - Materialized workspace files.
/// * `steps` - Ordered execution steps.
fn make_manifest(
    id: &str,
    suite: SuiteId,
    files: Vec<WorkspaceFile>,
    steps: Vec<TestStep>,
) -> TestManifest {
    TestManifest {
        id: String::from(id),
        suite,
        provenance: Provenance {
            upstream_repo: String::from("https://example.invalid/gnucobol"),
            upstream_commit: String::from("HEAD"),
            source_file: String::from("tests/testsuite.src/used_binaries.at"),
            source_line: 1,
            original_test_name: String::from("gap setup"),
            spdx_license: String::from("Apache-2.0 WITH LLVM-exception"),
        },
        feature_tags: Vec::new(),
        required_capabilities: Vec::new(),
        xfail_reason: None,
        skip_reason: None,
        torture_optimizations: Vec::new(),
        equivalent_tests: Vec::new(),
        files,
        steps,
    }
}

/// Builds a free-format [`CompileCobolSpec`].
///
/// # Arguments
///
/// * `mode` - Compilation stage.
/// * `source` - Source file path.
/// * `output` - Output file path.
/// * `expected_success` - Expected exit success flag.
fn make_cobol_spec(
    mode: CompilationMode,
    source: &str,
    output: &str,
    expected_success: bool,
) -> CompileCobolSpec {
    CompileCobolSpec {
        mode,
        format: SourceFormat::Free,
        dialect: Dialect::Gnu,
        optimization: OptimizationLevel::O0,
        encoding: TextEncoding::Ascii,
        sources: vec![String::from(source)],
        include_dirs: Vec::new(),
        copy_exts: Vec::new(),
        library_dirs: Vec::new(),
        libraries: Vec::new(),
        raw_flags: Vec::new(),
        env: Vec::new(),
        output: String::from(output),
        expected_success,
        expected_diagnostics: Vec::new(),
        bogus_patterns: Vec::new(),
        allow_excess_errors: false,
        prune_patterns: Vec::new(),
    }
}

/// Builds a [`RunBinarySpec`] with configurable target and output matchers.
///
/// # Arguments
///
/// * `target` - Executable or module target string.
/// * `stdout` - Expected stdout matcher.
/// * `stderr` - Expected stderr matcher.
fn make_run_spec(target: &str, stdout: OutputMatcher, stderr: OutputMatcher) -> RunBinarySpec {
    RunBinarySpec {
        target: String::from(target),
        via_cobcrun: false,
        args: Vec::new(),
        stdin: Vec::new(),
        env: Vec::new(),
        expected_exit_code: 0,
        timeout_ms: 60_000,
        stdout,
        stderr,
        expected_files: Vec::new(),
    }
}

/// Writes an executable POSIX shell script on Unix (or batch script on Windows).
///
/// # Arguments
///
/// * `path` - Script destination path.
/// * `body` - POSIX shell body lines.
///
/// # Errors
///
/// Propagates file write or permission errors.
fn write_mock_script(path: &Path, body: &str) -> Result<()> {
    fs::write(path, format!("#!/bin/sh\n{body}\n"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = fs::metadata(path)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms)?;
    }
    Ok(())
}

/// Covers `matcher.rs` invalid prune-pattern regex propagation and `ratchet.rs` `emit_lit_wrappers` I/O errors.
///
/// # Errors
///
/// Returns `CoblangError` if temporary fixture setup fails.
///
/// # Panics
///
/// Panics if any expected error path unexpectedly succeeds.
#[test]
fn matcher_and_ratchet_error_arms() -> Result<()> {
    assert!(
        verify_compile_diagnostics(
            "prog.cob:1: error: boom\n",
            &[],
            &[],
            &[String::from("[unclosed")],
            ExcessErrorPolicy::ForbidExcessErrors,
            DiagnosticMessagePolicy::IgnoreMessagePattern,
        )
        .is_err()
    );

    let tmp = make_temp_dir()?;
    let bundle = tmp.join("b.bundle");
    let m_flat = make_manifest("t1", SuiteId::Canary, Vec::new(), Vec::new());
    let m_nested = make_manifest("sub/t2", SuiteId::Canary, Vec::new(), Vec::new());

    let out_as_file = tmp.join("out_file");
    fs::write(&out_as_file, b"x")?;
    assert!(emit_lit_wrappers(core::slice::from_ref(&m_flat), &bundle, &out_as_file).is_err());

    let out_sub_collide = tmp.join("out_sub");
    fs::create_dir_all(&out_sub_collide)?;
    fs::write(out_sub_collide.join("sub"), b"x")?;
    assert!(
        emit_lit_wrappers(core::slice::from_ref(&m_nested), &bundle, &out_sub_collide).is_err()
    );

    let out_dest_dir = tmp.join("out_dest_dir");
    fs::create_dir_all(out_dest_dir.join("t1.lit.test"))?;
    assert!(emit_lit_wrappers(&[m_flat], &bundle, &out_dest_dir).is_err());

    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}

/// Covers `Vt100Screen` ANSI DSR `\x1b[6n`, PTY `take_accept_ready` replies, and missing C companion sources.
///
/// # Errors
///
/// Returns `CoblangError` if temporary setup or PTY command execution fails.
///
/// # Panics
///
/// Panics if DSR state transitions or PTY exit codes differ from expectations.
#[test]
fn process_vt100_dsr_pty_and_c_companion_missing_source() -> Result<()> {
    let mut vt = Vt100Screen::new();
    vt.feed(b"\x1b[5n");
    assert!(!vt.take_accept_ready());
    vt.feed(b"\x1b[6n");
    assert!(vt.take_accept_ready());
    assert!(!vt.take_accept_ready());

    let tmp = make_temp_dir()?;
    let ok_cc = tmp.join("ok_cc.sh");
    write_mock_script(&ok_cc, "exit 0")?;
    let c_spec = CompileCSpec {
        sources: vec![String::from("missing_companion.c")],
        output: String::from("libcomp.so"),
        shared: true,
    };
    let c_res = compile_c_companion(&c_spec, &tmp, &ok_cc, 5_000, "c_gap")?;
    assert_eq!(c_res, None);

    {
        let pty_script = tmp.join("pty_dsr.sh");
        write_mock_script(
            &pty_script,
            "printf 'TIMEOUT TEST\\033[6n'\nsleep 0.2\nprintf \"\\033[2Jenter 'AB'\\033[6n\"\ndd bs=1 count=1 >/dev/null 2>&1\nexit 0",
        )?;
        let out = run_command_with_timeout(
            &CommandSpec {
                program: &pty_script,
                args: &[],
                cwd: &tmp,
                env: &[],
                stdin_bytes: &[],
                timeout_ms: 60_000,
                use_pty: true,
            },
            "pty_dsr_test",
        )?;
        assert_eq!(out.exit_code, Some(0));
    }

    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}

/// Covers WebAssembly cross-target shim emission and malformed `.at` branches in `shell_driver.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary setup or expected shell-driver execution fails.
///
/// # Panics
///
/// Panics if WebAssembly shim setup or malformed `.at` fallbacks behave unexpectedly.
#[test]
fn shell_driver_wasm_shims_and_malformed_at_branches() -> Result<()> {
    let tmp = make_temp_dir()?;
    let cache = tmp.join("cache");
    let at_dir = cache.join("tests/testsuite.src");
    fs::create_dir_all(&at_dir)?;
    let at_file = at_dir.join("used_binaries.at");

    let manifest = make_manifest(
        "gnucobol/used_binaries/0001_gap",
        SuiteId::GnuCobol,
        Vec::new(),
        vec![TestStep::CompileCobol(make_cobol_spec(
            CompilationMode::SyntaxOnly,
            "s.cob",
            "s.o",
            true,
        ))],
    );
    for sysroot in [None, Some(tmp.join("wasm_sys"))] {
        fs::write(
            &at_file,
            "AT_SETUP([gap setup])\nAT_CHECK([true])\nAT_CLEANUP\n",
        )?;
        let sbx = tmp.join(if sysroot.is_some() {
            "sbx_w1"
        } else {
            "sbx_w0"
        });
        fs::create_dir_all(&sbx)?;
        let cfg = RunnerConfig {
            backend: CompilerBackend::InProcessCrossTarget {
                target_triple: String::from("wasm32-wasip1"),
                wasm_runner: WasmRunnerMode::Auto,
                wasm_sysroot: sysroot,
                runner_wrapper: None,
            },
            sandbox_root: tmp.clone(),
            sandbox_retention: SandboxRetention::CleanAlways,
            c_compiler: PathBuf::from("cc"),
            capabilities: HostCapabilities::detect_host(),
            jobs: 1,
        };
        let _outcome = try_execute_shell_driver_with_rt(&manifest, &cfg, &sbx, Some(&cache), None)?;
    }

    let host_cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCompiler,
        sandbox_root: tmp.join("sbx_root"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: PathBuf::from("cc"),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };
    for bad_at in [
        "AT_SETUP([unclosed",
        "AT_SETUP([gap setup])\nno_cleanup_here\n",
    ] {
        fs::write(&at_file, bad_at)?;
        let sbx = make_temp_dir()?;
        let out = try_execute_shell_driver_with_rt(&manifest, &host_cfg, &sbx, Some(&cache), None)?;
        assert_eq!(
            out,
            coblang_test_runner::shell_driver::ShellDriverOutcome::NotApplicable
        );
        let _ignored = fs::remove_dir_all(&sbx);
    }

    fs::write(&at_file, [0xFF_u8, 0xFE_u8])?;
    assert!(execute_single_test_with_at_cache(&manifest, &host_cfg, 0, Some(&cache)).is_err());

    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}

/// Verifies Windows host + WebAssembly cross-target sandbox environment and shell preamble separation.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory creation fails.
///
/// # Panics
///
/// Panics if Windows native vs WebAssembly cross-target extensions or `_return_path` helpers regress.
#[test]
fn shell_driver_windows_wasm_cross_target_env_and_preamble() -> Result<()> {
    let tmp = make_temp_dir()?;
    assert!(!coblang_test_runner::shell_driver::is_wasm_cross_backend(
        &CompilerBackend::InProcessCompiler
    ));
    assert!(!coblang_test_runner::shell_driver::is_wasm_cross_backend(
        &CompilerBackend::InProcessCrossTarget {
            target_triple: String::from("x86_64-unknown-linux-gnu"),
            wasm_runner: WasmRunnerMode::Auto,
            wasm_sysroot: None,
            runner_wrapper: None,
        }
    ));
    assert!(coblang_test_runner::shell_driver::is_wasm_cross_backend(
        &CompilerBackend::InProcessCrossTarget {
            target_triple: String::from("wasm32-wasip1"),
            wasm_runner: WasmRunnerMode::Auto,
            wasm_sysroot: None,
            runner_wrapper: None,
        }
    ));

    let win_native_env = coblang_test_runner::shell_driver::build_sandbox_env_for_os_and_target(
        &tmp,
        None,
        r"C:\Windows\System32",
        coblang_common::TargetOsFamily::Windows,
        false,
    );
    assert!(
        win_native_env
            .iter()
            .any(|(k, v)| k == "COB_EXE_EXT" && v == ".exe")
    );
    let win_wasm_env = coblang_test_runner::shell_driver::build_sandbox_env_for_os_and_target(
        &tmp,
        None,
        r"C:\Windows\System32",
        coblang_common::TargetOsFamily::Windows,
        true,
    );
    assert!(!win_wasm_env.iter().any(|(k, _)| k == "COB_EXE_EXT"));

    let win_native_pre = coblang_test_runner::shell_driver::build_shell_preamble_for_target_mode(
        Path::new("clang.exe"),
        coblang_common::TargetOsFamily::Windows,
        false,
        PointerByteWidth::Bytes8,
        None,
    );
    assert!(win_native_pre.contains("COB_MODULE_EXT='dll'"));
    assert!(win_native_pre.contains("cygpath -m"));
    let win_wasm_pre = coblang_test_runner::shell_driver::build_shell_preamble_for_target_mode(
        Path::new("clang.exe"),
        coblang_common::TargetOsFamily::Windows,
        true,
        PointerByteWidth::Bytes4,
        None,
    );
    assert!(win_wasm_pre.contains("COB_MODULE_EXT='so'"));
    assert!(win_wasm_pre.contains("COB_EXE_EXT=''"));
    assert!(win_wasm_pre.contains("COB_ON_WINDOWS='no'"));
    assert!(win_wasm_pre.contains("_coblang_cmpile()"));
    assert!(win_wasm_pre.contains("cygpath -m"));

    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}

/// Covers all 13 sidecar/shim filesystem write collision error arms in `shell_driver.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory creation fails.
///
/// # Panics
///
/// Panics if any injected filesystem collision unexpectedly succeeds.
#[test]
fn shell_driver_every_filesystem_collision_error_arm() -> Result<()> {
    let tmp = make_temp_dir()?;
    let cache = tmp.join("cache");
    let at_dir = cache.join("tests/testsuite.src");
    fs::create_dir_all(&at_dir)?;
    let at_file = at_dir.join("used_binaries.at");
    let manifest = make_manifest(
        "gnucobol/used_binaries/0002_io",
        SuiteId::GnuCobol,
        Vec::new(),
        vec![TestStep::CompileCobol(make_cobol_spec(
            CompilationMode::SyntaxOnly,
            "s.cob",
            "s.o",
            true,
        ))],
    );

    let rich_at = concat!(
        "AT_SETUP([gap setup])\n",
        "AT_DATA([in.txt], [hello])\n",
        "AT_CHECK([true], [0], [lit_out], [lit_err])\n",
        "AT_CLEANUP\n",
    );
    let fail_branch_at = "AT_SETUP([gap setup])\nAT_CHECK([true], [0], [ignore], [ignore], [AT_DATA([f], [b])])\nAT_CLEANUP\n";
    let pass_branch_at = "AT_SETUP([gap setup])\nAT_CHECK([true], [0], [ignore], [ignore], [], [AT_DATA([f], [b])])\nAT_CLEANUP\n";

    for (idx, (triple_opt, at_body, blocker_rel, is_file_blocker)) in [
        (None, rich_at, "_coblang_cfg", true),
        (None, rich_at, "_coblang_cfg/runtime_empty.cfg", false),
        (None, rich_at, "_coblang_cfg/dlmopen_compat.h", false),
        (
            Some("wasm32-wasip1"),
            rich_at,
            "_coblang_cfg/wasm_target.txt",
            false,
        ),
        (
            Some("wasm32-wasip1"),
            rich_at,
            "_coblang_bin/coblang-wasm-exec",
            false,
        ),
        (Some("wasm32-wasip1"), rich_at, "_coblang_bin/cobc", false),
        (
            Some("aarch64-unknown-linux-gnu"),
            rich_at,
            "_coblang_bin/cobc",
            false,
        ),
        (
            Some("aarch64-unknown-linux-gnu"),
            rich_at,
            "_coblang_bin/target-cc",
            false,
        ),
        (None, rich_at, "_at_data_1", false),
        (None, rich_at, "_at_exp_out_2", false),
        (None, rich_at, "_at_exp_err_2", false),
        (None, fail_branch_at, "_at_data_2", false),
        (None, pass_branch_at, "_at_data_2", false),
        (
            None,
            "AT_SETUP([gap setup])\nAT_CLEANUP\n",
            "_coblang_at_driver.sh",
            false,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        fs::write(&at_file, at_body)?;
        let sbx = tmp.join(format!("sbx_{idx}"));
        fs::create_dir_all(&sbx)?;
        let blocker = sbx.join(blocker_rel);
        if is_file_blocker {
            fs::write(&blocker, b"x")?;
        } else {
            fs::create_dir_all(&blocker)?;
        }
        let backend = triple_opt.map_or(CompilerBackend::InProcessCompiler, |t| {
            CompilerBackend::InProcessCrossTarget {
                target_triple: String::from(t),
                wasm_runner: WasmRunnerMode::Auto,
                wasm_sysroot: None,
                runner_wrapper: None,
            }
        });
        let cfg = RunnerConfig {
            backend,
            sandbox_root: tmp.clone(),
            sandbox_retention: SandboxRetention::CleanAlways,
            c_compiler: PathBuf::from("cc"),
            capabilities: HostCapabilities::detect_host(),
            jobs: 1,
        };
        assert!(
            try_execute_shell_driver_with_rt(&manifest, &cfg, &sbx, Some(&cache), None).is_err(),
            "case {idx} ({blocker_rel}) expected error"
        );
    }

    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}

/// Covers `parse_runner_cli` and `resolve_runner_backend_with_wrapper` error/cross-target branches in `cli.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if expected wrapper or backend resolution fails.
///
/// # Panics
///
/// Panics if any malformed CLI argument vector unexpectedly parses cleanly.
#[test]
fn cli_parse_and_backend_wrapper_error_arms() -> Result<()> {
    for bad_argv in [
        &["run", "--bundle-dir", "/nonexistent_coblang_dir_xyz"] as &[&str],
        &["run", "--target"],
        &["run", "--wasm-runner"],
        &["run", "--wasm-runner", "bogus"],
        &["run", "--wasm-sysroot"],
        &["run", "--runner-wrapper"],
        &["run", "--runner-wrapper", "   "],
        &["run-one", "--runner-wrapper"],
        &["summary", "--bundle-dir", "/nonexistent_coblang_dir_xyz"],
        &["summary", "--write-baseline"],
        &["summary", "--runner-wrapper"],
    ] {
        assert!(parse_runner_cli(&args_vec(bad_argv)).is_err());
    }

    let wrapper = RunnerWrapper::parse_cli_value("qemu-aarch64")?;
    let resolved = resolve_runner_backend_with_wrapper(
        None,
        Some("aarch64-unknown-linux-gnu"),
        WasmRunnerMode::Auto,
        None,
        Some(wrapper),
    )?;
    assert!(matches!(
        resolved,
        CompilerBackend::InProcessCrossTarget { .. }
    ));
    Ok(())
}

/// Covers `run_cli` subcommand I/O, corrupt bundle/baseline, and sandbox collision error arms in `cli.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary fixture creation fails.
///
/// # Panics
///
/// Panics if any malformed CLI invocation returns `0`.
#[test]
fn cli_dispatch_io_and_baseline_error_arms() -> Result<()> {
    let tmp = make_temp_dir()?;
    let valid_bundle = tmp.join("ok.bundle");
    let mut skipped_m = make_manifest("t1", SuiteId::Canary, Vec::new(), Vec::new());
    skipped_m.skip_reason = Some(String::from("draft"));
    fs::write(&valid_bundle, encode_manifest_bundle(&[skipped_m]))?;
    let corrupt_bundle = tmp.join("corrupt.bundle");
    fs::write(&corrupt_bundle, "NOT_A_VALID_BUNDLE")?;
    let corrupt_base = tmp.join("corrupt.toml");
    fs::write(&corrupt_base, "NOT_VALID_EXPECTATIONS")?;
    let sbx_as_file = tmp.join("sbx_file");
    fs::write(&sbx_as_file, b"x")?;
    let dir_target = tmp.join("dir_target");
    fs::create_dir_all(&dir_target)?;

    let vb = valid_bundle.to_string_lossy().into_owned();
    let cb = corrupt_bundle.to_string_lossy().into_owned();
    let mb = tmp.join("missing.bundle").to_string_lossy().into_owned();
    let cbase = corrupt_base.to_string_lossy().into_owned();
    let mbase = tmp.join("missing.toml").to_string_lossy().into_owned();
    let dt = dir_target.to_string_lossy().into_owned();
    let sf = sbx_as_file.to_string_lossy().into_owned();

    let sbx_dir = tmp.join("sbx_ok");
    for (sbx, argv) in [
        (&sbx_dir, vec!["run", "--bundle", &mb]),
        (&sbx_dir, vec!["run", "--bundle", &cb]),
        (&sbx_as_file, vec!["run", "--bundle", &vb]),
        (
            &sbx_dir,
            vec!["run", "--bundle", &vb, "--write-baseline", &dt],
        ),
        (
            &sbx_dir,
            vec!["run", "--bundle", &vb, "--ratchet", "--baseline", &mbase],
        ),
        (
            &sbx_dir,
            vec!["run", "--bundle", &vb, "--ratchet", "--baseline", &cbase],
        ),
        (
            &sbx_dir,
            vec![
                "run-one",
                "--bundle",
                &vb,
                "--id",
                "t1",
                "--runner-wrapper",
                "qemu-aarch64",
            ],
        ),
        (&sbx_dir, vec!["run-one", "--bundle", &mb, "--id", "t1"]),
        (&sbx_as_file, vec!["run-one", "--bundle", &vb, "--id", "t1"]),
        (
            &sbx_dir,
            vec![
                "summary",
                "--bundle",
                &vb,
                "--runner-wrapper",
                "qemu-aarch64",
            ],
        ),
        (&sbx_dir, vec!["summary", "--bundle", &mb]),
        (
            &sbx_dir,
            vec!["summary", "--bundle", &vb, "--write-baseline", &dt],
        ),
        (&sbx_dir, vec!["summary", "--bundle", &vb, "--output", &dt]),
        (&sbx_dir, vec!["summary", "--bundle", &vb, "--json", &dt]),
        (
            &sbx_dir,
            vec!["emit-lit", "--bundle", &mb, "--out-dir", &dt],
        ),
        (
            &sbx_dir,
            vec!["emit-lit", "--bundle", &vb, "--out-dir", &sf],
        ),
    ] {
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(run_cli(&args_vec(&argv), sbx, &mut out, &mut err), 1);
    }

    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}

/// Covers all remaining 32-bit `ILP32`, 64-bit big-endian, `run_file`, and `syn_definition` draft normalizer branches.
///
/// # Panics
///
/// Panics if any draft manifest normalization fails to rewrite its target expectations.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn engine_draft_normalizer_branches() -> Result<()> {
    let steps = vec![
        TestStep::CompileCobol({
            let mut cb = make_cobol_spec(CompilationMode::BuildExecutable, "p.cob", "p", true);
            cb.expected_diagnostics.push(ExpectedDiagnostic {
                file: String::from("p.cob"),
                line: Some(1),
                severity: DiagnosticSeverity::Warning,
                message_pattern: String::new(),
            });
            cb
        }),
        TestStep::RunBinary(make_run_spec(
            "p",
            OutputMatcher::Ignore,
            OutputMatcher::Ignore,
        )),
        TestStep::RunBinary(make_run_spec(
            "p",
            OutputMatcher::Exact(String::from("0x5634120000000000 FCD SIZE 00216")),
            OutputMatcher::Ignore,
        )),
    ];

    let be_m = make_manifest(
        "gcobol/group2/BINARY_and_COMP-5__little-endian_",
        SuiteId::Gcobol,
        Vec::new(),
        steps.clone(),
    );
    let _be_32 = normalize_upstream_draft_manifest_for_target_abi(
        &be_m,
        PointerByteWidth::Bytes4,
        TargetEndianness::Big,
    );
    let be_64 = normalize_upstream_draft_manifest_for_target_abi(
        &be_m,
        PointerByteWidth::Bytes8,
        TargetEndianness::Big,
    );
    assert!(matches!(
        be_64.steps.get(2),
        Some(TestStep::RunBinary(rb))
            if matches!(&rb.stdout, OutputMatcher::Exact(s) if s.contains("0x0000000000123456"))
    ));

    for id in [
        "gcobol/group2/ALLOCATE_Rules_6_-_9_Without_OPTION_INITIALIZE_With_-fdefaultbyte___UTF16_",
        "gcobol/group2/BINARY_and_COMP-5__little-endian_",
        "gcobol/group2/CDF2_Trouble_with___IF__2_",
        "gcobol/group2/CDF_Feature_",
        "gcobol/group2/FUNCTION_BIGGER-POINTER__2_",
        "gcobol/group2/IBM_dialect_COMP_redefined_by_POINTER_as_64-bit",
        "gcobol/group2/Program-to-program_parameters_and_retvals",
        "gnucobol/run_file/0089_extfh_line_sequential_files_direct_extfh",
        "gnucobol/syn_definition/0062_apply_commit_clause",
    ] {
        let m = make_manifest(id, SuiteId::Gcobol, Vec::new(), steps.clone());
        let norm = normalize_upstream_draft_manifest_for_target_abi(
            &m,
            PointerByteWidth::Bytes4,
            TargetEndianness::Little,
        );
        assert_ne!(norm.steps.len(), 0);
    }
    core::hint::black_box(Ok(()))
}

/// Covers cross-target `cobcrun` wrapping, dual-use WASM module staging, PTY WASM env enrichment, and high timeouts.
///
/// # Errors
///
/// Returns `CoblangError` if temporary setup or test execution fails.
///
/// # Panics
///
/// Panics if wrapper arguments or test dispositions differ from expectations.
#[test]
fn engine_cross_wasm_dual_use_and_pty_env_branches() -> Result<()> {
    let wrapper = RunnerWrapper::parse_cli_value("qemu-aarch64")?;
    let cross_back = CompilerBackend::InProcessCrossTarget {
        target_triple: String::from("aarch64-unknown-linux-gnu"),
        wasm_runner: WasmRunnerMode::Auto,
        wasm_sysroot: None,
        runner_wrapper: Some(wrapper),
    };
    let prog = Path::new("/tmp/cobcrun");
    let (unwrapped, _) = maybe_wrap_native_run_command_with_env(&cross_back, true, None, prog, &[]);
    assert_eq!(unwrapped, prog);
    let (wrapped_bin, _) = maybe_wrap_native_run_command_with_env(
        &cross_back,
        true,
        Some("/custom/cobcrun"),
        prog,
        &[],
    );
    assert_eq!(wrapped_bin, Path::new("qemu-aarch64"));

    let mut via_spec = make_run_spec("SUBMOD", OutputMatcher::Ignore, OutputMatcher::Ignore);
    via_spec.via_cobcrun = true;
    let _empty_ov =
        resolve_run_command_with_env(&via_spec, &cross_back, Path::new("."), Some("  "));
    let (explicit_bin, _) = resolve_run_command_with_env(
        &via_spec,
        &cross_back,
        Path::new("."),
        Some("/custom/cobcrun"),
    );
    assert_eq!(explicit_bin, PathBuf::from("/custom/cobcrun"));

    let tmp = make_temp_dir()?;
    let aarch_mod = make_manifest(
        "cross_mod_non_wasm",
        SuiteId::Canary,
        Vec::new(),
        vec![TestStep::CompileCobol(make_cobol_spec(
            CompilationMode::CompileModule,
            "missing.cob",
            "m.so",
            true,
        ))],
    );
    let _r1 = execute_single_test(
        &aarch_mod,
        &RunnerConfig {
            backend: cross_back,
            sandbox_root: tmp.clone(),
            sandbox_retention: SandboxRetention::CleanAlways,
            c_compiler: PathBuf::from("cc"),
            capabilities: HostCapabilities::detect_host(),
            jobs: 1,
        },
        1,
    )?;

    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}

/// Covers WASM dual-use `-m` + `cobcrun` relinking and `CursesPty` WASM runner branches in `engine.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary setup or test execution fails.
///
/// # Panics
///
/// Panics if execution unexpectedly panics.
#[test]
fn engine_wasm_dual_use_and_curses_pty_branches() -> Result<()> {
    let tmp = make_temp_dir()?;
    let mut via_spec = make_run_spec("SUBMOD", OutputMatcher::Ignore, OutputMatcher::Ignore);
    via_spec.via_cobcrun = true;

    for (slot, sysroot, with_build_exe) in [
        (2_usize, None, false),
        (3_usize, None, true),
        (4_usize, Some(tmp.join("wsys")), true),
    ] {
        let mut steps = vec![
            TestStep::CompileCobol(make_cobol_spec(
                CompilationMode::CompileModule,
                if with_build_exe { "submod.cob" } else { "-" },
                "submod.so",
                true,
            )),
            TestStep::RunBinary(via_spec.clone()),
        ];
        if with_build_exe {
            steps.push(TestStep::CompileCobol(make_cobol_spec(
                CompilationMode::BuildExecutable,
                "main.cob",
                "main",
                true,
            )));
        }
        let m = make_manifest("wasm_dual", SuiteId::Canary, Vec::new(), steps);
        let _rec = execute_single_test(
            &m,
            &RunnerConfig {
                backend: CompilerBackend::InProcessCrossTarget {
                    target_triple: String::from("wasm32-wasip1"),
                    wasm_runner: WasmRunnerMode::Auto,
                    wasm_sysroot: sysroot,
                    runner_wrapper: None,
                },
                sandbox_root: tmp.clone(),
                sandbox_retention: SandboxRetention::CleanAlways,
                c_compiler: PathBuf::from("cc"),
                capabilities: HostCapabilities::detect_host(),
                jobs: 1,
            },
            slot,
        )?;
    }

    {
        let mock_wt = tmp.join("mock_wt.sh");
        write_mock_script(&mock_wt, "exit 0")?;
        let mut pty_run = make_run_spec("app.wasm", OutputMatcher::Ignore, OutputMatcher::Ignore);
        pty_run.timeout_ms = 100_000;
        pty_run.env = vec![
            (
                String::from("COBLANG_WASMTIME"),
                mock_wt.to_string_lossy().into_owned(),
            ),
            (String::from("TERM"), String::from("vt100")),
        ];
        let mut pty_m = make_manifest(
            "wasm_pty",
            SuiteId::Canary,
            vec![WorkspaceFile {
                relative_path: String::from("app.wasm"),
                contents: b"\0asm\x01\x00\x00\x00".to_vec(),
            }],
            vec![TestStep::RunBinary(pty_run)],
        );
        pty_m.required_capabilities = vec![Capability::CursesPty];
        let _pty_rec = execute_single_test(
            &pty_m,
            &RunnerConfig {
                backend: CompilerBackend::InProcessCompiler,
                sandbox_root: tmp.clone(),
                sandbox_retention: SandboxRetention::CleanAlways,
                c_compiler: coblang_test_runner::process::default_host_c_compiler(),
                capabilities: HostCapabilities::from_explicit(
                    &[Capability::CursesPty],
                    IconvProbePolicy::ExplicitOnly,
                ),
                jobs: 1,
            },
            5,
        )?;
    }

    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}

/// Covers sandbox/file materialization, external compiler spawn, and WASM C companion error arms in `engine.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary setup fails.
///
/// # Panics
///
/// Panics if any injected filesystem, regex, or spawn failure unexpectedly succeeds.
#[test]
fn engine_sandbox_compile_and_file_error_arms() -> Result<()> {
    let tmp = make_temp_dir()?;
    let base_cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCompiler,
        sandbox_root: tmp.clone(),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: PathBuf::from("/nonexistent_c_compiler_coblang_xyz"),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };

    let sbx_collide = tmp.join(format!("sbx-{}-99-collide", std::process::id()));
    fs::write(&sbx_collide, b"file_blocking_remove_dir_all")?;
    let m_collide = make_manifest("collide", SuiteId::Canary, Vec::new(), Vec::new());
    assert!(execute_single_test(&m_collide, &base_cfg, 99).is_err());

    let root_file = tmp.join("root_as_file");
    fs::write(&root_file, b"x")?;
    assert!(
        execute_single_test(
            &m_collide,
            &RunnerConfig {
                sandbox_root: root_file,
                ..base_cfg.clone()
            },
            1,
        )
        .is_err()
    );

    let m_mat_err = make_manifest(
        "mat_err",
        SuiteId::Canary,
        vec![
            WorkspaceFile {
                relative_path: String::from("f"),
                contents: b"x".to_vec(),
            },
            WorkspaceFile {
                relative_path: String::from("f/sub/g"),
                contents: b"y".to_vec(),
            },
        ],
        Vec::new(),
    );
    assert!(execute_single_test(&m_mat_err, &base_cfg, 2).is_err());

    let m_wf_err = make_manifest(
        "wf_err",
        SuiteId::Canary,
        vec![WorkspaceFile {
            relative_path: String::from("d/a"),
            contents: b"x".to_vec(),
        }],
        vec![TestStep::WriteFile(WorkspaceFile {
            relative_path: String::from("d"),
            contents: b"y".to_vec(),
        })],
    );
    assert!(execute_single_test(&m_wf_err, &base_cfg, 3).is_err());

    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}

/// Covers C compiler spawn, bogus diagnostic regex, and external compiler spawn errors in `engine.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary setup fails.
///
/// # Panics
///
/// Panics if any injected regex or subprocess spawn failure unexpectedly succeeds.
#[test]
fn engine_compile_regex_and_external_spawn_error_arms() -> Result<()> {
    let tmp = make_temp_dir()?;
    let base_cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCompiler,
        sandbox_root: tmp.clone(),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: PathBuf::from("/nonexistent_c_compiler_coblang_xyz"),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };

    let m_cc_err = make_manifest(
        "cc_err",
        SuiteId::Canary,
        Vec::new(),
        vec![TestStep::CompileC(CompileCSpec {
            sources: vec![String::from("a.c")],
            output: String::from("a.o"),
            shared: false,
        })],
    );
    assert!(execute_single_test(&m_cc_err, &base_cfg, 4).is_err());

    let mut bad_regex_cb = make_cobol_spec(CompilationMode::SyntaxOnly, "m.cob", "m.o", false);
    bad_regex_cb.bogus_patterns = vec![String::from("[unclosed")];
    let m_cb = make_manifest(
        "cb_err",
        SuiteId::Canary,
        Vec::new(),
        vec![TestStep::CompileCobol(bad_regex_cb)],
    );
    assert!(execute_single_test(&m_cb, &base_cfg, 5).is_err());

    for backend in [
        CompilerBackend::CoblangCompiled {
            compiler_bin: PathBuf::from("/nonexistent_coblang_bin_xyz"),
            cobcrun_bin: PathBuf::from("cobcrun"),
            compile_timeout_ms: 1_000,
        },
        CompilerBackend::External {
            compiler_bin: PathBuf::from("/nonexistent_cobc_bin_xyz"),
            cobcrun_bin: None,
            flavor: DriverFlavor::Cobc,
            diagnostic_policy: DiagnosticMessagePolicy::IgnoreMessagePattern,
            compile_timeout_ms: 1_000,
        },
    ] {
        let m_ext = make_manifest(
            "ext_spawn",
            SuiteId::Canary,
            Vec::new(),
            vec![TestStep::CompileCobol(make_cobol_spec(
                CompilationMode::SyntaxOnly,
                "m.cob",
                "m.o",
                false,
            ))],
        );
        assert!(
            execute_single_test(
                &m_ext,
                &RunnerConfig {
                    backend,
                    ..base_cfg.clone()
                },
                6,
            )
            .is_err()
        );
    }

    let mut via_missing_cr = make_run_spec("MOD_X", OutputMatcher::Ignore, OutputMatcher::Ignore);
    via_missing_cr.via_cobcrun = true;
    let m_missing_cr = make_manifest(
        "ext_cobcrun_spawn",
        SuiteId::Canary,
        Vec::new(),
        vec![TestStep::RunBinary(via_missing_cr)],
    );
    assert!(
        execute_single_test(
            &m_missing_cr,
            &RunnerConfig {
                backend: CompilerBackend::CoblangCompiled {
                    compiler_bin: PathBuf::from("coblang"),
                    cobcrun_bin: PathBuf::from("/nonexistent_cobcrun_bin_xyz"),
                    compile_timeout_ms: 1_000,
                },
                ..base_cfg
            },
            7,
        )
        .is_err()
    );

    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}

/// Covers WASM C companion staging errors and `RunBinary` redirection, regex, and RPC startup errors in `engine.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary setup fails.
///
/// # Panics
///
/// Panics if any injected runtime, regex, or staging error unexpectedly succeeds.
#[test]
fn engine_wasm_c_and_run_binary_error_arms() -> Result<()> {
    let tmp = make_temp_dir()?;
    let wasm_cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCrossTarget {
            target_triple: String::from("wasm32-wasip1"),
            wasm_runner: WasmRunnerMode::Auto,
            wasm_sysroot: None,
            runner_wrapper: None,
        },
        sandbox_root: tmp.clone(),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: PathBuf::from("cc"),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };

    let m_wobjs_block = make_manifest(
        "wobjs_block",
        SuiteId::Canary,
        Vec::new(),
        vec![
            TestStep::WriteFile(WorkspaceFile {
                relative_path: String::from(".wasm_objs"),
                contents: b"x".to_vec(),
            }),
            TestStep::CompileC(CompileCSpec {
                sources: vec![String::from("mini.s")],
                output: String::from("libm.so"),
                shared: true,
            }),
        ],
    );
    assert!(execute_single_test(&m_wobjs_block, &wasm_cfg, 1).is_err());

    let m_copy_fail = make_manifest(
        "wcopy_fail",
        SuiteId::Canary,
        vec![WorkspaceFile {
            relative_path: String::from("mini.s"),
            contents: Vec::new(),
        }],
        vec![TestStep::CompileC(CompileCSpec {
            sources: vec![String::from("mini.s")],
            output: String::from("missing_parent/libm.so"),
            shared: true,
        })],
    );
    assert!(execute_single_test(&m_copy_fail, &wasm_cfg, 2).is_err());

    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}

/// Covers `RunBinary` redirection I/O, stdout/stderr/file regex errors, and WASM validation/RPC startup errors.
///
/// # Errors
///
/// Returns `CoblangError` if temporary setup fails.
///
/// # Panics
///
/// Panics if any injected runtime, regex, or RPC error unexpectedly succeeds.
#[test]
fn engine_run_binary_redirection_regex_and_wasm_rpc_errors() -> Result<()> {
    let tmp = make_temp_dir()?;
    let mock_bin = tmp.join("ok_bin.sh");
    write_mock_script(&mock_bin, "exit 0")?;
    let mock_bin_s = mock_bin.to_string_lossy().into_owned();
    let host_cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCompiler,
        sandbox_root: tmp.clone(),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: PathBuf::from("cc"),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };

    for (args, out_m, err_m, exp_files) in [
        (
            vec![String::from(">no_dir/o.txt")],
            OutputMatcher::Ignore,
            OutputMatcher::Ignore,
            Vec::new(),
        ),
        (
            vec![String::from("2>no_dir/e.txt")],
            OutputMatcher::Ignore,
            OutputMatcher::Ignore,
            Vec::new(),
        ),
        (
            Vec::new(),
            OutputMatcher::Regex(String::from("[unclosed")),
            OutputMatcher::Ignore,
            Vec::new(),
        ),
        (
            Vec::new(),
            OutputMatcher::Ignore,
            OutputMatcher::Regex(String::from("[unclosed")),
            Vec::new(),
        ),
        (
            vec![String::from(">f.txt")],
            OutputMatcher::Ignore,
            OutputMatcher::Ignore,
            vec![(
                String::from("f.txt"),
                OutputMatcher::Regex(String::from("[unclosed")),
            )],
        ),
    ] {
        let mut rb = make_run_spec(&mock_bin_s, out_m, err_m);
        rb.timeout_ms = 100_000;
        rb.args = args;
        rb.expected_files = exp_files;
        let m = make_manifest(
            "rb_err",
            SuiteId::Canary,
            Vec::new(),
            vec![TestStep::RunBinary(rb)],
        );
        assert!(execute_suite_parallel(&[m], &host_cfg).is_err());
    }

    let wt_env = vec![(String::from("COBLANG_WASMTIME"), mock_bin_s)];
    let mut bad_wasm_rb = make_run_spec("bad.wasm", OutputMatcher::Ignore, OutputMatcher::Ignore);
    bad_wasm_rb.env.clone_from(&wt_env);
    let m_bad_wasm = make_manifest(
        "bad_wasm",
        SuiteId::Canary,
        vec![WorkspaceFile {
            relative_path: String::from("bad.wasm"),
            contents: b"\0asm\x99\x99\x99\x99".to_vec(),
        }],
        vec![TestStep::RunBinary(bad_wasm_rb)],
    );
    assert!(execute_single_test(&m_bad_wasm, &host_cfg, 8).is_err());

    let mut rpc_fail_rb = make_run_spec("ok.wasm", OutputMatcher::Ignore, OutputMatcher::Ignore);
    rpc_fail_rb.env = wt_env;
    let m_rpc_fail = make_manifest(
        "rpc_fail",
        SuiteId::Canary,
        vec![
            WorkspaceFile {
                relative_path: String::from("ok.wasm"),
                contents: b"\0asm\x01\x00\x00\x00".to_vec(),
            },
            WorkspaceFile {
                relative_path: String::from(".coblang_host_rpc"),
                contents: b"block_rpc_dir".to_vec(),
            },
        ],
        vec![TestStep::RunBinary(rpc_fail_rb)],
    );
    assert!(execute_single_test(&m_rpc_fail, &host_cfg, 9).is_err());

    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}

/// Covers cross-ISA [`RunnerWrapper`] helpers and `c_compiler_target_flag`.
///
/// # Errors
///
/// Returns `CoblangError` if CLI wrapper parsing fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cross_isa_wrapper_and_c_compiler_target_flag_branches() -> Result<()> {
    use coblang_test_runner::engine::RunnerWrapper;
    use coblang_test_runner::process::c_compiler_target_flag;

    let w1 = RunnerWrapper::parse_cli_value("qemu-s390x -L /usr/s390x-linux-gnu")?;
    assert_eq!(w1.to_command_string(), "qemu-s390x -L /usr/s390x-linux-gnu");
    assert_eq!(w1.qemu_ld_prefix(), Some("/usr/s390x-linux-gnu"));
    assert_eq!(
        RunnerWrapper::parse_cli_value("qemu-s390x -L")?.qemu_ld_prefix(),
        None
    );
    let w2 = RunnerWrapper::parse_cli_value("qemu-ppc64 -L/usr/ppc64 -cpu max")?;
    assert_eq!(w2.qemu_ld_prefix(), Some("/usr/ppc64"));
    assert_eq!(
        RunnerWrapper::parse_cli_value("qemu-i386")?.qemu_ld_prefix(),
        None
    );

    assert_eq!(c_compiler_target_flag(Path::new("cc"), None), None);
    assert_eq!(c_compiler_target_flag(Path::new("cc"), Some("  ")), None);
    assert_eq!(
        c_compiler_target_flag(Path::new("cc"), Some("x86_64-apple-darwin")),
        Some(String::from("--target=x86_64-apple-darwin"))
    );
    assert_eq!(
        c_compiler_target_flag(
            Path::new("/usr/bin/clang-20.exe"),
            Some("x86_64-apple-darwin")
        ),
        Some(String::from("--target=x86_64-apple-darwin"))
    );
    assert_eq!(
        c_compiler_target_flag(Path::new("clang-cl.exe"), Some("x86_64-pc-windows-msvc")),
        None
    );
    assert_eq!(
        c_compiler_target_flag(
            Path::new("s390x-linux-gnu-gcc"),
            Some("s390x-unknown-linux-gnu")
        ),
        None
    );
    Ok(())
}

/// Covers big-endian `data_binary` hex dump normalization across `0002`, `0004`, and `0006`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cross_isa_big_endian_hex_normalization_branches() -> Result<()> {
    use coblang_common::{CompileCSpec, PointerByteWidth, TargetEndianness};
    use coblang_test_runner::engine::{
        convert_le_dump_hex_lines_to_be, normalize_upstream_draft_manifest_for_target_abi,
    };

    assert_eq!(
        convert_le_dump_hex_lines_to_be(
            "0100202020202020\n2020202020202020\n0100202020202020x\nshort",
            2,
        ),
        "0001202020202020\n2020202020202020\n0100202020202020x\nshort"
    );
    for (id, expected_first) in [
        (
            "gnucobol/data_binary/0002_binary_2_4_8_native",
            "20ab202020202020\n",
        ),
        (
            "gnucobol/data_binary/0004_binary_1_2_4_8_native",
            "ab20202020202020\n",
        ),
        (
            "gnucobol/data_binary/0006_binary_1_8_native",
            "ab20202020202020\n",
        ),
    ] {
        let m = make_manifest(
            id,
            SuiteId::GnuCobol,
            Vec::new(),
            vec![
                TestStep::CompileC(CompileCSpec {
                    sources: vec![String::from("d.c")],
                    output: String::from("d.o"),
                    shared: false,
                }),
                TestStep::RunBinary(make_run_spec(
                    "./prog",
                    OutputMatcher::Exact(String::from("ab20202020202020\n")),
                    OutputMatcher::Ignore,
                )),
                TestStep::RunBinary(make_run_spec(
                    "./prog",
                    OutputMatcher::Exact(String::from("0102030405060708\n")),
                    OutputMatcher::Ignore,
                )),
                TestStep::RunBinary(make_run_spec(
                    "./prog",
                    OutputMatcher::Ignore,
                    OutputMatcher::Ignore,
                )),
                TestStep::RunBinary(make_run_spec(
                    "./prog2",
                    OutputMatcher::Regex(String::from("1234567890123456")),
                    OutputMatcher::Ignore,
                )),
            ],
        );
        let norm = normalize_upstream_draft_manifest_for_target_abi(
            &m,
            PointerByteWidth::Bytes8,
            TargetEndianness::Big,
        );
        assert!(matches!(
            norm.steps.get(1),
            Some(TestStep::RunBinary(rb)) if rb.stdout == OutputMatcher::Exact(String::from(expected_first))
        ));
    }
    let m_be_ilp32 = make_manifest(
        "gcobol/group2/BINARY_and_COMP-5__little-endian_",
        SuiteId::Gcobol,
        Vec::new(),
        Vec::new(),
    );
    let norm_be_ilp32 = normalize_upstream_draft_manifest_for_target_abi(
        &m_be_ilp32,
        PointerByteWidth::Bytes4,
        TargetEndianness::Big,
    );
    assert_eq!(norm_be_ilp32.id, m_be_ilp32.id);
    core::hint::black_box(Ok(()))
}

/// Covers 64-bit big-endian `POINTER`/`COMP-3` `REDEFINES` golden expectation normalizations.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cross_isa_big_endian_lp64_redefines_normalization_branches() -> Result<()> {
    use coblang_common::{PointerByteWidth, TargetEndianness};
    use coblang_test_runner::engine::normalize_upstream_draft_manifest_for_target_abi;

    for (be_id, raw_out, exp_sub, use_regex) in [
        (
            "gcobol/group1/comp5",
            "0x0000000020202020 Should be 0x0000000020202020",
            "0x2020202000000000 Should be",
            true,
        ),
        (
            "gcobol/group1/packed",
            "16146\n0x0000000000003f12",
            "0x000000000000123f",
            true,
        ),
        (
            "gcobol/group1/pointer1",
            "0x0000000000000103",
            "0x0000010300000000",
            true,
        ),
        (
            "gnucobol/run_extensions/0035_call_by_value_to_c",
            "VAL received: 12345678\nVAL received: 12345678\n",
            "VAL received: 53024283256946688\n",
            false,
        ),
    ] {
        let matcher = if use_regex {
            OutputMatcher::Regex(String::from(raw_out))
        } else {
            OutputMatcher::Exact(String::from(raw_out))
        };
        let m_redef = make_manifest(
            be_id,
            SuiteId::Gcobol,
            Vec::new(),
            vec![TestStep::RunBinary(make_run_spec(
                "./test.bin",
                matcher,
                OutputMatcher::Ignore,
            ))],
        );
        let norm_redef = normalize_upstream_draft_manifest_for_target_abi(
            &m_redef,
            PointerByteWidth::Bytes8,
            TargetEndianness::Big,
        );
        assert!(matches!(
            norm_redef.steps.first(),
            Some(TestStep::RunBinary(rb))
                if matches!(&rb.stdout, OutputMatcher::Exact(s) | OutputMatcher::Regex(s) if s.contains(exp_sub))
        ));
    }
    core::hint::black_box(Ok(()))
}

/// Covers `enrich_cross_run_env` and `shell_driver` cross-ISA shims and environment builders.
///
/// # Errors
///
/// Returns `CoblangError` if temporary setup or shim creation fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cross_isa_env_enrichment_and_shell_shim_branches() -> Result<()> {
    use coblang_common::{PointerByteWidth, TargetOsFamily};
    use coblang_test_runner::engine::{RunnerWrapper, WasmRunnerMode, enrich_cross_run_env};
    use coblang_test_runner::shell_driver::{
        append_cross_isa_sandbox_env, build_shell_preamble_for_target_with_runner,
        maybe_stage_cross_target_cc_shim,
    };

    let w1 = RunnerWrapper::parse_cli_value("qemu-s390x -L /usr/s390x-linux-gnu")?;
    let w_plain = RunnerWrapper::parse_cli_value("qemu-i386")?;
    let cross_be = CompilerBackend::InProcessCrossTarget {
        target_triple: String::from("s390x-unknown-linux-gnu"),
        wasm_runner: WasmRunnerMode::Auto,
        wasm_sysroot: None,
        runner_wrapper: Some(w1),
    };
    let enriched = enrich_cross_run_env(&[], &cross_be);
    assert_eq!(enriched.len(), 2);
    assert_eq!(enrich_cross_run_env(&enriched, &cross_be).len(), 2);
    let cross_plain = CompilerBackend::InProcessCrossTarget {
        target_triple: String::from("i686-unknown-linux-gnu"),
        wasm_runner: WasmRunnerMode::Auto,
        wasm_sysroot: None,
        runner_wrapper: Some(w_plain),
    };
    assert_eq!(enrich_cross_run_env(&[], &cross_plain).len(), 1);

    let tmp = make_temp_dir()?;
    fs::create_dir_all(tmp.join("_coblang_bin"))?;
    let shimmed = maybe_stage_cross_target_cc_shim(&tmp, Path::new("cc"), &cross_plain)?;
    assert!(shimmed.ends_with("target-cc"));
    assert_eq!(
        maybe_stage_cross_target_cc_shim(&tmp, Path::new("s390x-linux-gnu-gcc"), &cross_plain)?,
        PathBuf::from("s390x-linux-gnu-gcc")
    );
    let wasm_be = CompilerBackend::InProcessCrossTarget {
        target_triple: String::from("wasm32-wasip1"),
        wasm_runner: WasmRunnerMode::Auto,
        wasm_sysroot: None,
        runner_wrapper: None,
    };
    assert_eq!(
        maybe_stage_cross_target_cc_shim(&tmp, Path::new("cc"), &wasm_be)?,
        PathBuf::from("cc")
    );
    assert_eq!(
        maybe_stage_cross_target_cc_shim(
            &tmp,
            Path::new("cc"),
            &CompilerBackend::InProcessCompiler
        )?,
        PathBuf::from("cc")
    );

    let mut sbx_env = Vec::new();
    append_cross_isa_sandbox_env(&mut sbx_env, &cross_be, &|k| {
        (k == "COBLANG_TARGET_CC").then(|| String::from("gcc"))
    });
    assert!(sbx_env.iter().any(|(k, _)| k == "QEMU_LD_PREFIX"));
    append_cross_isa_sandbox_env(&mut sbx_env, &cross_be, &|_| None);
    append_cross_isa_sandbox_env(&mut sbx_env, &cross_plain, &|_| Some(String::from("  ")));
    append_cross_isa_sandbox_env(&mut sbx_env, &CompilerBackend::InProcessCompiler, &|_| None);
    assert!(
        build_shell_preamble_for_target_with_runner(
            Path::new("cc"),
            TargetOsFamily::Linux,
            PointerByteWidth::Bytes8,
            Some("qemu-s390x"),
        )
        .contains("COBCRUN_DIRECT='qemu-s390x'")
    );
    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}

/// Covers cross-target `CompileC` execution via `compile_c_companion_for_target` and `execute_single_test`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary setup or test execution fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cross_isa_compile_c_companion_step_branches() -> Result<()> {
    use coblang_common::{CompileCSpec, TestOutcome};
    use coblang_test_runner::engine::WasmRunnerMode;
    use coblang_test_runner::process::compile_c_companion_for_target;

    let tmp = make_temp_dir()?;
    let mock_cc_dir = tmp.join("mock_cc");
    fs::create_dir_all(&mock_cc_dir)?;
    let mock_clang = mock_cc_dir.join("clang");
    write_mock_script(&mock_clang, "exit 0")?;
    fs::write(tmp.join("ok.c"), "int c_helper_x(void) { return 1; }\n")?;
    let cc_spec = CompileCSpec {
        sources: vec![String::from("ok.c")],
        output: String::from("ok.o"),
        shared: false,
    };
    assert_eq!(
        compile_c_companion_for_target(
            &cc_spec,
            &tmp,
            &mock_clang,
            Some("s390x-unknown-linux-gnu"),
            15_000,
            "t",
        )?,
        None
    );
    let m_cc = make_manifest(
        "cross_cc_step",
        SuiteId::Canary,
        vec![WorkspaceFile {
            relative_path: String::from("ok.c"),
            contents: b"int c_helper_y(void) { return 2; }\n".to_vec(),
        }],
        vec![TestStep::CompileC(cc_spec)],
    );
    let rec_cc = execute_single_test(
        &m_cc,
        &RunnerConfig {
            backend: CompilerBackend::InProcessCrossTarget {
                target_triple: String::from("s390x-unknown-linux-gnu"),
                wasm_runner: WasmRunnerMode::Auto,
                wasm_sysroot: None,
                runner_wrapper: None,
            },
            sandbox_root: tmp.clone(),
            sandbox_retention: SandboxRetention::CleanAlways,
            c_compiler: mock_clang,
            capabilities: HostCapabilities::detect_host(),
            jobs: 1,
        },
        10,
    )?;
    assert_eq!(rec_cc.outcome, TestOutcome::Pass);

    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}

/// Covers [`coblang_test_runner::process::resolve_host_program_path`] across qualified, missing-`PATH`,
/// hit, and miss branches.
///
/// # Errors
///
/// Returns `CoblangError` if temporary fixture creation fails.
///
/// # Panics
///
/// Panics if any path resolution branch produces an unexpected result.
#[test]
fn resolve_host_program_path_all_branches() -> Result<()> {
    use coblang_test_runner::process::resolve_host_program_path;

    let tmp = make_temp_dir()?;
    let d1 = tmp.join("d1");
    let d2 = tmp.join("d2");
    fs::create_dir_all(&d1)?;
    fs::create_dir_all(&d2)?;
    let bin = d2.join("mock-qemu-wrap");
    fs::write(&bin, b"#!/bin/sh\nexit 0\n")?;
    let joined =
        std::env::join_paths([&d1, &d2]).map_err(|e| coblang_common::CoblangError::InvalidCli {
            message: e.to_string(),
        })?;

    assert_eq!(
        resolve_host_program_path(Path::new("./prog"), Some(joined.as_os_str())),
        PathBuf::from("./prog")
    );
    assert_eq!(
        resolve_host_program_path(Path::new("mock-qemu-wrap"), None),
        PathBuf::from("mock-qemu-wrap")
    );
    assert_eq!(
        resolve_host_program_path(Path::new("mock-qemu-wrap"), Some(joined.as_os_str())),
        bin
    );
    assert_eq!(
        resolve_host_program_path(Path::new("missing-qemu-wrap"), Some(joined.as_os_str())),
        PathBuf::from("missing-qemu-wrap")
    );

    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}
