//! Targeted 100.00% function, line, and branch gap-closure tests for `coblang_test_runner::shell_driver`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::PathBuf;

use coblang_common::{
    CompilationMode, CompileCobolSpec, Dialect, OptimizationLevel, Provenance, Result,
    SourceFormat, SuiteId, TestManifest, TestStep, TextEncoding, WorkspaceFile,
};
use coblang_test_runner::capabilities::HostCapabilities;
use coblang_test_runner::engine::{CompilerBackend, RunnerConfig, SandboxRetention};
use coblang_test_runner::shell_driver::{
    resolve_shim_exec_lines, try_execute_shell_driver_with_rt,
};

/// Line-feed character (`0x0A`).
const LF: char = '\u{000a}';

/// Builds a synthetic `used_binaries.at` [`TestManifest`] for shell-driver error-path tests.
#[must_use]
fn gap11_manifest() -> TestManifest {
    TestManifest {
        id: String::from("gnucobol/used_binaries/0099_gap11"),
        suite: SuiteId::GnuCobol,
        provenance: Provenance {
            upstream_repo: String::from("https://example.invalid/gnucobol"),
            upstream_commit: String::from("02294c68"),
            source_file: String::from("tests/testsuite.src/used_binaries.at"),
            source_line: 1,
            original_test_name: String::from("gap11 setup"),
            spdx_license: String::from("GPL-3.0-or-later"),
        },
        feature_tags: Vec::new(),
        required_capabilities: Vec::new(),
        equivalent_tests: Vec::new(),
        xfail_reason: None,
        skip_reason: None,
        torture_optimizations: Vec::new(),
        files: vec![WorkspaceFile {
            relative_path: String::from("_driver_stub.cob"),
            contents: format!("       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. STUB.{LF}")
                .into_bytes(),
        }],
        steps: vec![TestStep::CompileCobol(CompileCobolSpec {
            mode: CompilationMode::SyntaxOnly,
            format: SourceFormat::Fixed,
            dialect: Dialect::Gnu,
            optimization: OptimizationLevel::O0,
            encoding: TextEncoding::Ascii,
            sources: vec![String::from("_driver_stub.cob")],
            include_dirs: Vec::new(),
            copy_exts: Vec::new(),
            library_dirs: Vec::new(),
            libraries: Vec::new(),
            raw_flags: Vec::new(),
            env: Vec::new(),
            output: String::from("stub.o"),
            expected_success: true,
            expected_diagnostics: Vec::new(),
            bogus_patterns: Vec::new(),
            allow_excess_errors: false,
            prune_patterns: Vec::new(),
        })],
    }
}

/// Closes remaining `?` error branches (`write_executable_script` for `cobc`/`cobcrun` and
/// `run_command_with_timeout` spawn failure) and `CoblangCompiled` shim fallback in `shell_driver.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn close_shell_driver_shim_io_and_spawn_error_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-sd-gap11-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    let cache_dir = tmp.join("cache/tests/testsuite.src");
    std::fs::create_dir_all(&cache_dir)?;
    std::fs::write(
        cache_dir.join("used_binaries.at"),
        format!(
            "AT_SETUP([gap11 setup]){LF}AT_CHECK([echo \"kill -15 check\"], [0], [ignore], [ignore]){LF}AT_CLEANUP{LF}"
        ),
    )?;

    let manifest = gap11_manifest();
    let cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCompiler,
        sandbox_root: tmp.join("sbx_root"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };

    let sbx_ok = tmp.join("sbx_ok");
    std::fs::create_dir_all(&sbx_ok)?;
    let ok_outcome =
        try_execute_shell_driver_with_rt(&manifest, &cfg, &sbx_ok, Some(&tmp.join("cache")), None)?;
    assert_eq!(
        ok_outcome,
        coblang_test_runner::shell_driver::ShellDriverOutcome::Completed(
            coblang_test_runner::engine::RawStepDisposition::Passed
        )
    );

    let sbx_cobc_dir = tmp.join("sbx_cobc_dir");
    std::fs::create_dir_all(sbx_cobc_dir.join("_coblang_bin/cobc"))?;
    assert!(
        try_execute_shell_driver_with_rt(
            &manifest,
            &cfg,
            &sbx_cobc_dir,
            Some(&tmp.join("cache")),
            None,
        )
        .is_err()
    );

    let sbx_crun_dir = tmp.join("sbx_crun_dir");
    std::fs::create_dir_all(sbx_crun_dir.join("_coblang_bin/cobcrun"))?;
    assert!(
        try_execute_shell_driver_with_rt(
            &manifest,
            &cfg,
            &sbx_crun_dir,
            Some(&tmp.join("cache")),
            None,
        )
        .is_err()
    );

    let sbx_e2big = tmp.join("sbx_e2big");
    std::fs::create_dir_all(&sbx_e2big)?;
    let huge_rt = PathBuf::from("bad\0rt");
    assert!(
        try_execute_shell_driver_with_rt(
            &manifest,
            &cfg,
            &sbx_e2big,
            Some(&tmp.join("cache")),
            Some(&huge_rt),
        )
        .is_err()
    );

    let partial_bin = tmp.join("partial_bin");
    std::fs::create_dir_all(&partial_bin)?;
    std::fs::write(partial_bin.join("cobc-shim"), b"")?;
    let _ignored = resolve_shim_exec_lines(&CompilerBackend::CoblangCompiled {
        compiler_bin: partial_bin.join("coblang"),
        cobcrun_bin: partial_bin.join("cobcrun-shim"),
        compile_timeout_ms: 1_000,
    });

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}
