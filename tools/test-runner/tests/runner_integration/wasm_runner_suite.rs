//! Cross-target WebAssembly compilation and `wasmtime` runner integration tests.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use coblang_common::{
    Capability, CobolExitCode, CompilationMode, CompileCSpec, CompileCobolSpec, Dialect,
    DriverFlavor, OptimizationLevel, OutputMatcher, PointerByteWidth, Provenance, Result,
    RunBinarySpec, SourceFormat, SuiteId, TargetEndianness, TestManifest, TestOutcome, TestStep,
    TextEncoding, WorkspaceFile, encode_manifest_bundle,
};
use coblang_scaffold_driver::execute_compiler_driver_typed;
use coblang_test_runner::capabilities::HostCapabilities;
use coblang_test_runner::cli::{
    ManifestFilter, RunnerCommand, parse_runner_cli, resolve_runner_backend,
    resolve_runner_backend_with_wrapper, run_cli,
};
use coblang_test_runner::engine::{
    CompilerBackend, RunnerConfig, RunnerWrapper, SandboxRetention, WasmRunnerMode,
    build_cross_target_driver_cli_args, execute_single_test,
    normalize_upstream_draft_manifest_for_target_abi,
};
use coblang_test_runner::ratchet::NonPassTolerance;
use coblang_test_runner::shell_driver::{ShellDriverOutcome, try_execute_shell_driver_with_rt};

/// Monotonic counter for isolated temporary test directories.
static WASM_RUN_SEQ: AtomicU64 = AtomicU64::new(1);

/// Creates a fresh isolated temporary directory for WebAssembly test-runner tests.
///
/// # Errors
///
/// Propagates directory creation failures.
fn make_temp_dir() -> Result<PathBuf> {
    let seq = WASM_RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "coblang-wasm-test-runner-{}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Converts a slice of string literals into an owned `Vec<String>`.
///
/// # Arguments
///
/// * `items` - Borrowed string slice.
fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| String::from(*s)).collect()
}

/// Builds a synthetic [`Provenance`] record for test manifests.
///
/// # Arguments
///
/// * `source_file` - Provenance `source_file` path.
fn make_prov(source_file: &str) -> Provenance {
    Provenance {
        upstream_repo: String::from("coblang-wasm-canary"),
        upstream_commit: String::from("HEAD"),
        source_file: String::from(source_file),
        source_line: 1,
        original_test_name: String::from("wasm_test"),
        spdx_license: String::from("Apache-2.0 WITH LLVM-exception"),
    }
}

/// Builds a synthetic [`TestManifest`] with `id`, `suite`, `source_file`, `files`, and `steps`.
///
/// # Arguments
///
/// * `id` - Canonical test ID.
/// * `suite` - Owning [`SuiteId`].
/// * `source_file` - Provenance `source_file`.
/// * `files` - Materialized workspace files.
/// * `steps` - Ordered [`TestStep`] pipeline.
fn make_manifest(
    id: &str,
    suite: SuiteId,
    source_file: &str,
    files: Vec<WorkspaceFile>,
    steps: Vec<TestStep>,
) -> TestManifest {
    TestManifest {
        id: String::from(id),
        suite,
        provenance: make_prov(source_file),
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

/// Builds a default [`CompileCobolSpec`] for `mode`, `sources`, and `output`.
///
/// # Arguments
///
/// * `mode` - Compilation pipeline stage.
/// * `sources` - Source file paths relative to sandbox.
/// * `output` - Output path string (or `""`).
fn make_compile_spec(mode: CompilationMode, sources: &[&str], output: &str) -> CompileCobolSpec {
    CompileCobolSpec {
        sources: svec(sources),
        mode,
        dialect: Dialect::Default,
        format: SourceFormat::Free,
        optimization: OptimizationLevel::O2,
        encoding: TextEncoding::Ascii,
        include_dirs: Vec::new(),
        copy_exts: Vec::new(),
        library_dirs: Vec::new(),
        libraries: Vec::new(),
        raw_flags: Vec::new(),
        output: String::from(output),
        env: Vec::new(),
        expected_success: true,
        expected_diagnostics: Vec::new(),
        bogus_patterns: Vec::new(),
        prune_patterns: Vec::new(),
        allow_excess_errors: true,
    }
}

/// Locates `(wasm_sysroot_root, wasmtime_bin)` if provisioned on the host.
///
/// Searches `../../target/wasm-sysroot`, `CARGO_TARGET_DIR`, and `current_exe()` ancestors,
/// staging minimal WASI C headers under `tmp` when only `libcoblang_rt.a` is present.
///
/// # Arguments
///
/// * `tmp` - Per-test scratch directory for staging minimal WASI C headers when needed.
#[must_use]
fn find_host_wasm_env(tmp: &std::path::Path) -> Option<(PathBuf, PathBuf)> {
    let wt_bin = coblang_scaffold_driver::wasm_runtime::resolve_wasmtime_binary(&[])?;
    let cand = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm-sysroot");
    if cand
        .join("lib/coblang/wasm32-wasip1/libcoblang_rt.a")
        .is_file()
    {
        return Some((cand, wt_bin));
    }
    let mut rt_archive: Option<PathBuf> = None;
    if let Ok(tdir) = std::env::var("CARGO_TARGET_DIR") {
        let p = PathBuf::from(tdir);
        let sys_cand = p.join("wasm-sysroot");
        if sys_cand
            .join("lib/coblang/wasm32-wasip1/libcoblang_rt.a")
            .is_file()
        {
            return Some((sys_cand, wt_bin));
        }
        let rel_rt = p.join("wasm32-wasip1/release/libcoblang_rt.a");
        if rel_rt.is_file() {
            rt_archive = Some(rel_rt);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().skip(1).take(7) {
            let sys_cand = anc.join("wasm-sysroot");
            if sys_cand
                .join("lib/coblang/wasm32-wasip1/libcoblang_rt.a")
                .is_file()
            {
                return Some((sys_cand, wt_bin));
            }
            if rt_archive.is_none() {
                let rel_rt = anc.join("wasm32-wasip1/release/libcoblang_rt.a");
                if rel_rt.is_file() {
                    rt_archive = Some(rel_rt);
                }
            }
        }
    }
    let rt_src = rt_archive?;
    let mini = tmp.join("mini_wasi_headers");
    let inc = mini.join("include");
    let rt_dst_dir = mini.join("lib/coblang/wasm32-wasip1");
    fs::create_dir_all(&inc).ok()?;
    fs::create_dir_all(&rt_dst_dir).ok()?;
    fs::copy(&rt_src, rt_dst_dir.join("libcoblang_rt.a")).ok()?;
    fs::write(
        inc.join("signal.h"),
        "/* clean-room WASI signal.h stub */\n",
    )
    .ok()?;
    fs::write(
        inc.join("stdio.h"),
        "#ifndef _MINI_WASI_STDIO_H\n#define _MINI_WASI_STDIO_H\ntypedef struct _IO_FILE FILE;\nint vsnprintf(char *restrict, __SIZE_TYPE__, const char *restrict, __builtin_va_list);\n#endif\n",
    )
    .ok()?;
    Some((mini, wt_bin))
}

/// Verifies [`HostCapabilities::detect_for_target`] across native, WASI, and freestanding WebAssembly triples.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn capabilities_detect_for_target_covers_native_wasi_and_freestanding() -> Result<()> {
    let host_none = HostCapabilities::detect_for_target(None);
    assert!(host_none.supports(&Capability::SharedLibraries));
    assert!(host_none.supports(&Capability::PosixTools));

    let host_linux = HostCapabilities::detect_for_target(Some("x86_64-unknown-linux-gnu"));
    assert!(host_linux.supports(&Capability::SharedLibraries));

    for wasi_triple in ["wasm32-wasip1", "wasm32-wasip1-threads", "wasm32-wasip2"] {
        let caps = HostCapabilities::detect_for_target(Some(wasi_triple));
        assert!(caps.supports(&Capability::CCompiler));
        assert!(caps.supports(&Capability::Int128));
        assert!(caps.supports(&Capability::Isam));
        assert!(caps.supports(&Capability::Xml));
        assert!(caps.supports(&Capability::Json));
        assert!(caps.supports(&Capability::LittleEndian));
        assert!(!caps.supports(&Capability::SharedLibraries));
        assert!(caps.supports(&Capability::PosixTools));
        assert!(caps.supports(&Capability::CursesPty));
    }

    for free_triple in ["wasm32-unknown-unknown", "wasm64-unknown-unknown"] {
        let caps = HostCapabilities::detect_for_target(Some(free_triple));
        assert!(caps.supports(&Capability::CCompiler));
        assert!(caps.supports(&Capability::Isam));
        assert!(!caps.supports(&Capability::SharedLibraries));
        assert!(caps.supports(&Capability::PosixTools));
        assert!(caps.supports(&Capability::CursesPty));
    }
    core::hint::black_box(Ok(()))
}

/// Verifies [`try_execute_shell_driver_with_rt`] WebAssembly cross-target `.at` lookup and fallback behavior.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn shell_driver_wasm_cross_target_skip_and_fallback_coverage() -> Result<()> {
    let tmp = make_temp_dir()?;
    let wasm_cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCrossTarget {
            target_triple: String::from("wasm32-wasip1"),
            wasm_runner: WasmRunnerMode::Wasmtime,
            wasm_sysroot: None,
            runner_wrapper: None,
        },
        sandbox_root: tmp.clone(),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: PathBuf::from("clang"),
        capabilities: HostCapabilities::detect_for_target(Some("wasm32-wasip1")),
        jobs: 1,
    };

    let stub_manifest = make_manifest(
        "gnucobol/run_misc/9999_stub",
        SuiteId::GnuCobol,
        "tests/testsuite.src/run_misc.at",
        vec![WorkspaceFile {
            relative_path: String::from("_driver_stub.cob"),
            contents: b"IDENTIFICATION DIVISION.\n".to_vec(),
        }],
        Vec::new(),
    );
    assert_eq!(
        try_execute_shell_driver_with_rt(&stub_manifest, &wasm_cfg, &tmp, Some(&tmp), None)?,
        ShellDriverOutcome::NotApplicable
    );

    let used_bin_manifest = make_manifest(
        "gnucobol/used_binaries/0001_cobc",
        SuiteId::GnuCobol,
        "tests/testsuite.src/used_binaries.at",
        Vec::new(),
        Vec::new(),
    );
    assert_eq!(
        try_execute_shell_driver_with_rt(&used_bin_manifest, &wasm_cfg, &tmp, Some(&tmp), None)?,
        ShellDriverOutcome::NotApplicable
    );

    let step_backed_manifest = make_manifest(
        "gnucobol/run_misc/0032_dynamic_call_with_static_linking",
        SuiteId::GnuCobol,
        "tests/testsuite.src/run_misc.at",
        Vec::new(),
        Vec::new(),
    );
    assert_eq!(
        try_execute_shell_driver_with_rt(&step_backed_manifest, &wasm_cfg, &tmp, Some(&tmp), None)?,
        ShellDriverOutcome::NotApplicable
    );

    let native_cross_cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCrossTarget {
            target_triple: String::from("x86_64-unknown-linux-gnu"),
            wasm_runner: WasmRunnerMode::Auto,
            wasm_sysroot: None,
            runner_wrapper: None,
        },
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        ..wasm_cfg
    };
    assert_eq!(
        try_execute_shell_driver_with_rt(
            &stub_manifest,
            &native_cross_cfg,
            &tmp,
            Some(&tmp),
            None
        )?,
        ShellDriverOutcome::NotApplicable
    );
    let native_cross_c = make_manifest(
        "gnucobol/native_cross_c_step",
        SuiteId::GnuCobol,
        "tests/canary/nc.cob",
        vec![WorkspaceFile {
            relative_path: String::from("bad_nc.c"),
            contents: b"#error intentional companion C failure\nint = ;\n".to_vec(),
        }],
        vec![TestStep::CompileC(CompileCSpec {
            sources: vec![String::from("bad_nc.c")],
            shared: false,
            output: String::from("bad_nc.o"),
        })],
    );
    assert_eq!(
        execute_single_test(&native_cross_c, &native_cross_cfg, 0)?.outcome,
        TestOutcome::XFail
    );

    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers [`WasmRunnerMode::parse_cli_value`] and [`parse_runner_cli`] WASM flags across `run` and `run-one`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cli_wasm_flags_run_and_run_one_coverage() -> Result<()> {
    assert_eq!(
        WasmRunnerMode::parse_cli_value("auto")?,
        WasmRunnerMode::Auto
    );
    assert_eq!(
        WasmRunnerMode::parse_cli_value(" wasmtime ")?,
        WasmRunnerMode::Wasmtime
    );
    assert!(WasmRunnerMode::parse_cli_value("bogus").is_err());

    let run_cmd = parse_runner_cli(&svec(&[
        "run",
        "--bundle",
        "a.bundle",
        "--target",
        "wasm32-wasip1",
        "--wasm-runner",
        "wasmtime",
        "--wasm-sysroot",
        "/opt/sys",
    ]))?;
    assert_eq!(
        run_cmd,
        RunnerCommand::Run {
            bundles: vec![PathBuf::from("a.bundle")],
            baseline: None,
            write_baseline: None,
            ratchet: false,
            tolerance: NonPassTolerance::BaselineAllowed,
            oracle: None,
            jobs: 8,
            filter: ManifestFilter::default(),
            target_triple: Some(String::from("wasm32-wasip1")),
            wasm_runner: WasmRunnerMode::Wasmtime,
            wasm_sysroot: Some(PathBuf::from("/opt/sys")),
            runner_wrapper: None,
        }
    );

    let one_cmd = parse_runner_cli(&svec(&[
        "run-one",
        "--bundle",
        "b.bundle",
        "--id",
        "canary/t1",
        "--target",
        "wasm32-wasip1",
        "--wasm-runner",
        "auto",
        "--wasm-sysroot",
        "/opt/s1",
        "--target=wasm32-wasip2",
        "--wasm-runner=wasmtime",
        "--wasm-sysroot=/opt/s2",
    ]))?;
    assert_eq!(
        one_cmd,
        RunnerCommand::RunOne {
            bundle: PathBuf::from("b.bundle"),
            test_id: String::from("canary/t1"),
            target_triple: Some(String::from("wasm32-wasip2")),
            wasm_runner: WasmRunnerMode::Wasmtime,
            wasm_sysroot: Some(PathBuf::from("/opt/s2")),
            runner_wrapper: None,
        }
    );
    let run_eq_cmd = parse_runner_cli(&svec(&[
        "run",
        "--bundle",
        "a.bundle",
        "--target=wasm32-wasip1",
    ]))?;
    assert!(matches!(run_eq_cmd, RunnerCommand::Run { .. }));
    assert!(parse_runner_cli(&svec(&["run", "--bogus"])).is_err());
    Ok(())
}

/// Covers [`parse_runner_cli`] `summary` WASM flags, invalid flag diagnostics, and [`resolve_runner_backend`].
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cli_wasm_flags_summary_errors_and_backend_resolution_coverage() -> Result<()> {
    let sum_cmd = parse_runner_cli(&svec(&[
        "summary",
        "--bundle",
        "c.bundle",
        "--write-baseline",
        "base.toml",
        "--target",
        "wasm32-wasip1",
        "--wasm-runner",
        "wasmtime",
        "--wasm-sysroot",
        "/opt/s1",
        "--target=wasm32-wasip1",
        "--wasm-runner=auto",
        "--wasm-sysroot=/opt/s3",
    ]))?;
    assert_eq!(
        sum_cmd,
        RunnerCommand::Summary {
            bundles: vec![PathBuf::from("c.bundle")],
            output: None,
            json_output: None,
            write_baseline: Some(PathBuf::from("base.toml")),
            jobs: 8,
            filter: ManifestFilter::default(),
            target_triple: Some(String::from("wasm32-wasip1")),
            wasm_runner: WasmRunnerMode::Auto,
            wasm_sysroot: Some(PathBuf::from("/opt/s3")),
            runner_wrapper: None,
        }
    );

    for bad_cli in [
        &["run", "--bundle", "a.bundle", "--target="][..],
        &["run", "--bundle", "a.bundle", "--wasm-sysroot="],
        &["run", "--bundle", "a.bundle", "--wasm-runner=nope"],
        &["run", "--bundle", "a.bundle", "--unknown-opt"],
        &[
            "run-one",
            "--bundle",
            "a.bundle",
            "--id",
            "t1",
            "--unknown-opt",
        ],
        &["summary", "--bundle", "a.bundle", "--unknown-opt"],
    ] {
        assert!(parse_runner_cli(&svec(bad_cli)).is_err());
    }

    assert!(
        resolve_runner_backend(
            Some("cobc"),
            Some("wasm32-wasip1"),
            WasmRunnerMode::Auto,
            None
        )
        .is_err()
    );
    assert!(matches!(
        resolve_runner_backend(
            None,
            Some("wasm32-wasip1"),
            WasmRunnerMode::Wasmtime,
            Some(PathBuf::from("/s"))
        )?,
        CompilerBackend::InProcessCrossTarget { .. }
    ));
    assert!(matches!(
        resolve_runner_backend(None, None, WasmRunnerMode::Auto, None)?,
        CompilerBackend::InProcessCompiler
    ));
    Ok(())
}

/// Builds a [`RunBinarySpec`] ignoring `stdout`/`stderr` for cross-target argument tests.
///
/// # Arguments
///
/// * `target` - Executable or module name.
/// * `via_cobcrun` - Whether `cobcrun` execution is requested.
fn make_noop_run_spec(target: &str, via_cobcrun: bool) -> TestStep {
    TestStep::RunBinary(RunBinarySpec {
        target: String::from(target),
        args: Vec::new(),
        stdin: Vec::new(),
        env: Vec::new(),
        timeout_ms: 60_000,
        via_cobcrun,
        expected_exit_code: 0,
        stdout: OutputMatcher::Ignore,
        stderr: OutputMatcher::Ignore,
        expected_files: Vec::new(),
    })
}

/// Covers [`build_cross_target_driver_cli_args`] and `.wasm_objs` multi-step subprogram object collection.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn build_cross_target_driver_args_and_subprogram_objects_coverage() -> Result<()> {
    let tmp = make_temp_dir()?;
    let objs_dir = tmp.join(".wasm_objs");
    fs::create_dir_all(&objs_dir)?;
    fs::write(objs_dir.join("helper_a.o"), b"\0asm")?;
    fs::write(objs_dir.join("main_prog.o"), b"\0asm")?;
    fs::write(objs_dir.join("notes.txt"), b"ignore")?;

    let manifest = make_manifest(
        "canary/multi",
        SuiteId::Canary,
        "tests/canary/multi.cob",
        Vec::new(),
        vec![
            make_noop_run_spec("ENTRY_MOD", true),
            make_noop_run_spec("direct_bin", false),
        ],
    );

    let non_wasm = make_compile_spec(
        CompilationMode::BuildExecutable,
        &["main_prog.cob"],
        "main_prog",
    );
    let non_wasm_args = build_cross_target_driver_cli_args(
        DriverFlavor::Coblang,
        &non_wasm,
        OptimizationLevel::O2,
        &manifest,
        "x86_64-unknown-linux-gnu",
        Some(std::path::Path::new("/sysroot")),
        &tmp,
    );
    assert!(non_wasm_args.contains(&String::from("--target=x86_64-unknown-linux-gnu")));
    assert!(non_wasm_args.contains(&String::from("--wasm-sysroot=/sysroot")));

    let helper_mod = make_compile_spec(
        CompilationMode::CompileModule,
        &["helper_b.cob"],
        "helper_b.so",
    );
    let helper_args = build_cross_target_driver_cli_args(
        DriverFlavor::Coblang,
        &helper_mod,
        OptimizationLevel::O2,
        &manifest,
        "wasm32-wasip1",
        None,
        &tmp,
    );
    assert!(helper_args.contains(&String::from("-save-temps=.wasm_objs")));

    let entry_mod = make_compile_spec(
        CompilationMode::CompileModule,
        &["entry_mod.cob"],
        "ENTRY_MOD.so",
    );
    let entry_args = build_cross_target_driver_cli_args(
        DriverFlavor::Coblang,
        &entry_mod,
        OptimizationLevel::O2,
        &manifest,
        "wasm32-wasip1",
        None,
        &tmp,
    );
    assert!(entry_args.contains(&String::from("-main")));
    assert!(entry_args.iter().any(|a| a.ends_with("helper_a.o")));

    let exe_args = build_cross_target_driver_cli_args(
        DriverFlavor::Coblang,
        &non_wasm,
        OptimizationLevel::O2,
        &manifest,
        "wasm32-wasip1",
        None,
        &tmp,
    );
    assert!(exe_args.iter().any(|a| a.ends_with("helper_a.o")));
    assert!(!exe_args.iter().any(|a| a.ends_with("main_prog.o")));

    let syn_spec = make_compile_spec(CompilationMode::SyntaxOnly, &["main_prog.cob"], "");
    let syn_args = build_cross_target_driver_cli_args(
        DriverFlavor::Coblang,
        &syn_spec,
        OptimizationLevel::O0,
        &manifest,
        "wasm32-wasip1",
        None,
        &tmp.join("no_objs_yet"),
    );
    assert!(syn_args.contains(&String::from("-fsyntax-only")));
    let mut opt_syn = syn_spec;
    opt_syn.raw_flags = vec![String::from("-O2"), String::from("-fwasm-opt")];
    let opt_args = build_cross_target_driver_cli_args(
        DriverFlavor::Coblang,
        &opt_syn,
        OptimizationLevel::O2,
        &manifest,
        "wasm32-wasip1",
        None,
        &tmp.join("no_objs_yet"),
    );
    assert!(!opt_args.contains(&String::from("-fno-wasm-opt")));
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers every fast-path and fallback branch of pure pre-link WebAssembly subprogram `.o` staging.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory creation or cleanup fails.
///
/// # Panics
///
/// Panics if any staged `-c -o .wasm_objs/<stem>.o` or `-m -save-temps=.wasm_objs` assertion fails.
#[test]
fn build_cross_target_pure_subprogram_staging_branches() -> Result<()> {
    let tmp = make_temp_dir()?;
    let pure_sub = make_compile_spec(CompilationMode::CompileModule, &["sub_a.cob"], ".");
    let build_exe = make_compile_spec(CompilationMode::BuildExecutable, &["main_a.cob"], "");
    let pure_manifest = make_manifest(
        "canary/pure_sub",
        SuiteId::Canary,
        "tests/canary/pure_sub.cob",
        Vec::new(),
        vec![
            TestStep::CompileCobol(pure_sub.clone()),
            TestStep::CompileCobol(build_exe.clone()),
            make_noop_run_spec("main_a", false),
        ],
    );
    let empty_out_sub = make_compile_spec(CompilationMode::CompileModule, &["sub_b.cob"], "");
    for (spec_ref, expected_obj) in [
        (&pure_sub, ".wasm_objs/sub_a.o"),
        (&empty_out_sub, ".wasm_objs/sub_b.o"),
    ] {
        let staged = build_cross_target_driver_cli_args(
            DriverFlavor::Coblang,
            spec_ref,
            OptimizationLevel::O0,
            &pure_manifest,
            "wasm32-wasip1",
            None,
            &tmp,
        );
        assert!(staged.contains(&String::from("-c")));
        assert!(staged.contains(&String::from(expected_obj)));
    }
    assert!(tmp.join(".wasm_objs").is_dir());

    let mut fail_sub = pure_sub.clone();
    fail_sub.expected_success = false;
    let mut job_j_sub = pure_sub.clone();
    job_j_sub.raw_flags = vec![String::from("-O0"), String::from("-j")];
    let mut job_long_sub = pure_sub.clone();
    job_long_sub.raw_flags = vec![String::from("--job=x")];
    let multi_src_sub = make_compile_spec(CompilationMode::CompileModule, &["a.cob", "b.cob"], "");
    let stdin_sub = make_compile_spec(CompilationMode::CompileModule, &["-"], "");
    let root_sub = make_compile_spec(CompilationMode::CompileModule, &["/"], "");

    for fallback_spec in [
        &fail_sub,
        &job_j_sub,
        &job_long_sub,
        &multi_src_sub,
        &stdin_sub,
        &root_sub,
    ] {
        let fb_args = build_cross_target_driver_cli_args(
            DriverFlavor::Coblang,
            fallback_spec,
            OptimizationLevel::O0,
            &pure_manifest,
            "wasm32-wasip1",
            None,
            &tmp,
        );
        assert!(fb_args.contains(&String::from("-m")));
    }

    let chk_step = TestStep::CompileCobol(make_compile_spec(
        CompilationMode::SyntaxOnly,
        &["c.cob"],
        "",
    ));
    for fb_steps in [
        vec![TestStep::CompileCobol(pure_sub.clone())],
        vec![
            TestStep::CompileCobol(build_exe.clone()),
            chk_step,
            TestStep::CompileCobol(pure_sub.clone()),
        ],
        vec![
            TestStep::CompileCobol(pure_sub.clone()),
            TestStep::CompileCobol(build_exe),
            make_noop_run_spec("other_mod", true),
        ],
    ] {
        let fb_manifest =
            make_manifest("canary/fb", SuiteId::Canary, "fb.cob", Vec::new(), fb_steps);
        let fb_args = build_cross_target_driver_cli_args(
            DriverFlavor::Coblang,
            &pure_sub,
            OptimizationLevel::O0,
            &fb_manifest,
            "wasm32-wasip1",
            None,
            &tmp,
        );
        assert!(fb_args.contains(&String::from("-m")));
    }
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Executes end-to-end multi-step `InProcessCrossTarget` (`CompileModule` -> `BuildExecutable`)
/// plus `run_cli` `summary --write-baseline`, `run-one`, and conflict error handling.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn end_to_end_wasm_cross_target_execution_and_cli_summary_coverage() -> Result<()> {
    let tmp = make_temp_dir()?;
    let Some((_ws_root, _wt_bin)) = find_host_wasm_env(&tmp) else {
        let _ignored = fs::remove_dir_all(&tmp);
        return Ok(());
    };
    let multi_manifest = make_manifest(
        "gcobol/wasm_multi_link",
        SuiteId::Gcobol,
        "tests/canary/wasm_multi.cob",
        vec![
            WorkspaceFile {
                relative_path: String::from("sub_w.cob"),
                contents: b"IDENTIFICATION DIVISION.\nPROGRAM-ID. SUBW.\nPROCEDURE DIVISION.\nDISPLAY 'SUB-LINK-OK'.\nGOBACK.\n".to_vec(),
            },
            WorkspaceFile {
                relative_path: String::from("main_w.cob"),
                contents: b"IDENTIFICATION DIVISION.\nPROGRAM-ID. MAINW.\nPROCEDURE DIVISION.\nCALL 'SUBW'.\nSTOP RUN.\n".to_vec(),
            },
        ],
        vec![
            TestStep::CompileCobol(make_compile_spec(CompilationMode::CompileModule, &["sub_w.cob"], "sub_w.so")),
            TestStep::CompileCobol(make_compile_spec(CompilationMode::BuildExecutable, &["main_w.cob"], "main_w")),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("main_w"),
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                timeout_ms: 60_000,
                via_cobcrun: false,
                expected_exit_code: 0,
                stdout: OutputMatcher::Exact(String::from("SUB-LINK-OK\n")),
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
            }),
        ],
    );

    let bundle_path = tmp.join("wasm_e2e.bundle");
    let bundle_str = bundle_path.display().to_string();
    fs::write(
        &bundle_path,
        encode_manifest_bundle(core::slice::from_ref(&multi_manifest)),
    )?;

    let (mut out, mut err) = (Vec::new(), Vec::new());
    let sum_rc = run_cli(
        &svec(&[
            "summary",
            "--bundle",
            &bundle_str,
            "--target=wasm32-wasip1",
            "--wasm-runner=wasmtime",
            "--write-baseline",
            &tmp.join("base.toml").display().to_string(),
            "--output",
            &tmp.join("score.md").display().to_string(),
            "--json",
            &tmp.join("score.json").display().to_string(),
            "-j",
            "1",
        ]),
        &tmp.join("sbx"),
        &mut out,
        &mut err,
    );
    assert_eq!(
        sum_rc,
        0,
        "summary stderr: {}",
        String::from_utf8_lossy(&err)
    );
    assert!(tmp.join("base.toml").is_file());

    let one_ok = run_cli(
        &svec(&[
            "run-one",
            "--bundle",
            &bundle_str,
            "--id",
            "gcobol/wasm_multi_link",
            "--target",
            "wasm32-wasip1",
        ]),
        &tmp.join("sbx"),
        &mut out,
        &mut err,
    );
    assert_eq!(one_ok, 0);
    assert_cli_error_exits(&bundle_str, &tmp.join("sbx"));
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Verifies `run-one` unknown-ID and `run --oracle ... --target ...` conflict exit codes.
///
/// # Arguments
///
/// * `bundle_str` - Path string to a valid test bundle.
/// * `sbx` - Scratch sandbox directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn assert_cli_error_exits(bundle_str: &str, sbx: &std::path::Path) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let one_miss = run_cli(
        &svec(&[
            "run-one",
            "--bundle",
            bundle_str,
            "--id",
            "no/such/id",
            "--target",
            "wasm32-wasip1",
        ]),
        sbx,
        &mut out,
        &mut err,
    );
    assert_eq!(one_miss, 1);
    let conflict_rc = run_cli(
        &svec(&[
            "run",
            "--bundle",
            bundle_str,
            "--oracle",
            "cobc",
            "--target",
            "wasm32-wasip1",
        ]),
        sbx,
        &mut out,
        &mut err,
    );
    assert_eq!(conflict_rc, 1);
    let sum_stdout_only = run_cli(
        &svec(&["summary", "--bundle", bundle_str, "-j", "1"]),
        sbx,
        &mut out,
        &mut err,
    );
    assert_eq!(sum_stdout_only, 0);
}

/// Covers `resolve_wasm_command_override` reactor `via_cobcrun` (`COB_LIBRARY_PATH` + return-line
/// stripping), missing module fallback, and missing `wasmtime` error.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn engine_wasm_cobcrun_reactor_and_missing_runtime_branches() -> Result<()> {
    let tmp = make_temp_dir()?;
    let Some((_ws_root, _wt_bin)) = find_host_wasm_env(&tmp) else {
        let _ignored = fs::remove_dir_all(&tmp);
        return Ok(());
    };
    fs::write(
        tmp.join("rmod.cob"),
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. RMOD.\nPROCEDURE DIVISION.\nDISPLAY 'RMOD-HI'.\nMOVE 4 TO RETURN-CODE.\nGOBACK.\n",
    )?;
    let (mut dout, mut derr) = (Vec::new(), Vec::new());
    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-m",
                "-free",
                "--target=wasm32-wasip1",
                "-O2",
                "-fno-wasm-opt",
                "rmod.cob",
                "-o",
                "RMOD.wasm"
            ]),
            &[],
            &tmp,
            &mut dout,
            &mut derr,
        )?,
        CobolExitCode::SUCCESS
    );
    let reactor_bytes = fs::read(tmp.join("RMOD.wasm"))?;

    let wasm_cfg = RunnerConfig {
        backend: wasi1_wasmtime_backend(None),
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: PathBuf::from("clang"),
        capabilities: HostCapabilities::detect_for_target(Some("wasm32-wasip1")),
        jobs: 1,
    };
    let reactor_manifest = make_manifest(
        "gnucobol/wasm_reactor_cobcrun",
        SuiteId::GnuCobol,
        "tests/canary/rmod.cob",
        vec![WorkspaceFile {
            relative_path: String::from("mods/RMOD.wasm"),
            contents: reactor_bytes,
        }],
        vec![TestStep::RunBinary(RunBinarySpec {
            target: String::from("RMOD"),
            args: Vec::new(),
            stdin: Vec::new(),
            env: vec![
                (String::from("COB_LIBRARY_PATH"), String::from("mods:")),
                (String::from("UNRELATED_ENV"), String::from("1")),
            ],
            timeout_ms: 60_000,
            via_cobcrun: true,
            expected_exit_code: 4,
            stdout: OutputMatcher::Exact(String::from("RMOD-HI\n")),
            stderr: OutputMatcher::Ignore,
            expected_files: Vec::new(),
        })],
    );
    let rec = execute_single_test(&reactor_manifest, &wasm_cfg, 0)?;
    assert_eq!(rec.outcome, TestOutcome::Pass, "detail: {}", rec.detail);

    let miss_mod_manifest = TestManifest {
        id: String::from("gnucobol/wasm_missing_cobcrun_mod"),
        files: Vec::new(),
        ..reactor_manifest.clone()
    };
    assert_eq!(
        execute_single_test(&miss_mod_manifest, &wasm_cfg, 1)?.outcome,
        TestOutcome::XFail
    );

    let miss_wt_manifest = TestManifest {
        id: String::from("gnucobol/wasm_missing_wasmtime"),
        steps: vec![TestStep::RunBinary(RunBinarySpec {
            target: String::from("mods/RMOD.wasm"),
            args: Vec::new(),
            stdin: Vec::new(),
            env: vec![(
                String::from("COBLANG_WASMTIME"),
                String::from("/no/such/wasmtime"),
            )],
            timeout_ms: 60_000,
            via_cobcrun: false,
            expected_exit_code: 0,
            stdout: OutputMatcher::Ignore,
            stderr: OutputMatcher::Ignore,
            expected_files: Vec::new(),
        })],
        ..reactor_manifest
    };
    assert!(execute_single_test(&miss_wt_manifest, &wasm_cfg, 2).is_err());
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Constructs a `wasm32-wasip1` [`CompilerBackend::InProcessCrossTarget`] under `Wasmtime`.
///
/// # Arguments
///
/// * `wasm_sysroot` - Optional explicit `--wasm-sysroot` directory.
fn wasi1_wasmtime_backend(wasm_sysroot: Option<PathBuf>) -> CompilerBackend {
    CompilerBackend::InProcessCrossTarget {
        target_triple: String::from("wasm32-wasip1"),
        wasm_runner: WasmRunnerMode::Wasmtime,
        wasm_sysroot,
        runner_wrapper: None,
    }
}

/// Companion C source registering `c_compute_thirty` (which calls `sh_helper.c`'s `c_mul_two`) via `<libcob.h>` + constructor.
const WASM_C_COMPANION_HELPER_SRC: &str = concat!(
    "#include <libcob.h>\n",
    "extern int c_mul_two(int x);\n",
    "extern void coblang_rt_register_static_entry(\n",
    "    const char *name_ptr,\n",
    "    size_t name_len,\n",
    "    int (*entry_fn)(void),\n",
    "    void *thunk_fn,\n",
    "    void (*cancel_fn)(void)\n",
    ");\n",
    "int c_compute_thirty(void) { return c_mul_two(15); }\n",
    "__attribute__((constructor)) static void reg_c_helpers(void) {\n",
    "    coblang_rt_register_static_entry(\"c_compute_thirty\", 16, c_compute_thirty, (void *)0, (void (*)(void))0);\n",
    "}\n",
);

/// Covers cross-target WebAssembly `TestStep::CompileC` (`shared: false` `.o`, `shared: true`
/// `.wasm_objs` staging with explicit `wasm_sysroot`, and C compile error reporting).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn engine_wasm_cross_target_c_companion_step_coverage() -> Result<()> {
    let tmp = make_temp_dir()?;
    let Some((ws_root, _wt_bin)) = find_host_wasm_env(&tmp) else {
        let _ignored = fs::remove_dir_all(&tmp);
        return Ok(());
    };
    let wasm_cfg = RunnerConfig {
        backend: wasi1_wasmtime_backend(Some(ws_root)),
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: PathBuf::from("clang"),
        capabilities: HostCapabilities::detect_for_target(Some("wasm32-wasip1")),
        jobs: 1,
    };
    let c_interop_manifest = make_manifest(
        "gnucobol/wasm_c_companion_steps",
        SuiteId::GnuCobol,
        "tests/canary/c_step.cob",
        vec![
            WorkspaceFile {
                relative_path: String::from("obj_helper.c"),
                contents: WASM_C_COMPANION_HELPER_SRC.as_bytes().to_vec(),
            },
            WorkspaceFile {
                relative_path: String::from("sh_helper.c"),
                contents: b"int c_mul_two(int x) { return x * 2; }\n".to_vec(),
            },
            WorkspaceFile {
                relative_path: String::from("main_c.cob"),
                contents: b"IDENTIFICATION DIVISION.\nPROGRAM-ID. MAINC.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 R PIC S9(9) COMP-5 VALUE 0.\nPROCEDURE DIVISION.\nCALL 'c_compute_thirty' RETURNING R.\nDISPLAY R.\nSTOP RUN.\n".to_vec(),
            },
        ],
        vec![
            TestStep::CompileC(CompileCSpec {
                sources: vec![String::from("obj_helper.c")],
                shared: false,
                output: String::from("obj_helper.o"),
            }),
            TestStep::CompileC(CompileCSpec {
                sources: vec![String::from("sh_helper.c")],
                shared: true,
                output: String::from("sh_helper.so"),
            }),
            TestStep::CompileCobol(make_compile_spec(
                CompilationMode::BuildExecutable,
                &["main_c.cob", "obj_helper.o"],
                "main_c",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("main_c"),
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                timeout_ms: 60_000,
                via_cobcrun: false,
                expected_exit_code: 0,
                stdout: OutputMatcher::Exact(String::from("+0000000030\n")),
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
            }),
        ],
    );
    let ok_rec = execute_single_test(&c_interop_manifest, &wasm_cfg, 0)?;
    assert_eq!(
        ok_rec.outcome,
        TestOutcome::Pass,
        "detail: {}",
        ok_rec.detail
    );

    let bad_c_manifest = TestManifest {
        id: String::from("gnucobol/wasm_bad_c_step"),
        files: vec![WorkspaceFile {
            relative_path: String::from("broken.c"),
            contents: b"this is not valid C syntax;\n".to_vec(),
        }],
        steps: vec![TestStep::CompileC(CompileCSpec {
            sources: vec![String::from("broken.c")],
            shared: false,
            output: String::new(),
        })],
        ..c_interop_manifest
    };
    let bad_cfg = RunnerConfig {
        backend: wasi1_wasmtime_backend(None),
        ..wasm_cfg
    };
    assert_eq!(
        execute_single_test(&bad_c_manifest, &bad_cfg, 1)?.outcome,
        TestOutcome::XFail
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers reactor `via_cobcrun` non-zero `wasmtime` exit (`strip_invoke_ret && exit != 0`) deterministically via stub.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_reactor_cobcrun_nonzero_runtime_exit_coverage() -> Result<()> {
    let tmp = make_temp_dir()?;
    let stub_rs = tmp.join("wt_fail.rs");
    let stub_bin = tmp.join(if cfg!(windows) {
        "wt_fail.exe"
    } else {
        "wt_fail"
    });
    fs::write(&stub_rs, "fn main() { std::process::exit(2); }\n")?;
    assert!(
        std::process::Command::new("rustc")
            .arg(&stub_rs)
            .arg("-o")
            .arg(&stub_bin)
            .status()?
            .success()
    );

    let reactor_wasm: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7F,
        0x03, 0x02, 0x01, 0x00, 0x07, 0x08, 0x01, 0x04, b'R', b'M', b'O', b'D', 0x00, 0x00, 0x0A,
        0x06, 0x01, 0x04, 0x00, 0x41, 0x00, 0x0B,
    ];
    let cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCrossTarget {
            target_triple: String::from("wasm32-wasip1"),
            wasm_runner: WasmRunnerMode::Wasmtime,
            wasm_sysroot: None,
            runner_wrapper: None,
        },
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: PathBuf::from("clang"),
        capabilities: HostCapabilities::detect_for_target(Some("wasm32-wasip1")),
        jobs: 1,
    };
    let manifest = make_manifest(
        "gnucobol/wasm_reactor_wt_fail",
        SuiteId::GnuCobol,
        "tests/canary/rmod_fail.cob",
        vec![WorkspaceFile {
            relative_path: String::from("RMOD.wasm"),
            contents: reactor_wasm.to_vec(),
        }],
        vec![TestStep::RunBinary(RunBinarySpec {
            target: String::from("RMOD"),
            args: Vec::new(),
            stdin: Vec::new(),
            env: vec![(
                String::from("COBLANG_WASMTIME"),
                stub_bin.display().to_string(),
            )],
            timeout_ms: 60_000,
            via_cobcrun: true,
            expected_exit_code: 0,
            stdout: OutputMatcher::Ignore,
            stderr: OutputMatcher::Ignore,
            expected_files: Vec::new(),
        })],
    );
    assert_eq!(
        execute_single_test(&manifest, &cfg, 0)?.outcome,
        TestOutcome::XFail
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Verifies that the checked-in native and all 5 WebAssembly expectation baselines decode cleanly and round-trip.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn checked_in_wasm_baseline_decodes_and_roundtrips_cleanly() -> Result<()> {
    use coblang_test_runner::ratchet::{decode_expectations, encode_expectations};

    let expectations_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/expectations");
    for filename in [
        "baseline.toml",
        "baseline-wasm32-wasip1.toml",
        "baseline-wasm32-wasip1-threads.toml",
        "baseline-wasm32-wasip2.toml",
        "baseline-wasm32-unknown-unknown.toml",
        "baseline-wasm64-unknown-unknown.toml",
    ] {
        let raw = fs::read_to_string(expectations_dir.join(filename))?;
        let parsed = decode_expectations(&raw)?;
        assert_eq!(parsed.len(), 2586);
        assert!(
            parsed
                .values()
                .all(|entry| entry.outcome == TestOutcome::Pass)
        );
        assert_eq!(encode_expectations(&parsed), raw);
    }
    Ok(())
}

/// Covers [`RunnerWrapper`], `--runner-wrapper` / `--runner-wrapper=` CLI parsing, cross-ISA
/// big-endian `HostCapabilities::detect_for_target`, and `resolve_c_compiler_from_env`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cross_isa_runner_wrapper_cli_and_capabilities_coverage() -> Result<()> {
    assert!(RunnerWrapper::parse_cli_value("   ").is_err());
    let wrap = RunnerWrapper::parse_cli_value("qemu-s390x -L /usr/s390x-linux-gnu")?;
    assert_eq!(wrap.program(), std::path::Path::new("qemu-s390x"));
    assert_eq!(wrap.prefix_args(), ["-L", "/usr/s390x-linux-gnu"]);
    let (wp, wa) = wrap.wrap_invocation(std::path::Path::new("/sbx/prog"), &[String::from("arg1")]);
    assert_eq!(wp, PathBuf::from("qemu-s390x"));
    assert_eq!(wa, ["-L", "/usr/s390x-linux-gnu", "/sbx/prog", "arg1"]);

    let parsed = parse_runner_cli(&svec(&[
        "run",
        "--bundle",
        "a.bundle",
        "--target",
        "s390x-unknown-linux-gnu",
        "--runner-wrapper",
        "qemu-s390x -L /usr/s390x-linux-gnu",
    ]))?;
    assert!(matches!(
        parsed,
        RunnerCommand::Run {
            runner_wrapper: Some(_),
            ..
        }
    ));
    let parsed_eq = parse_runner_cli(&svec(&[
        "run-one",
        "--bundle",
        "a.bundle",
        "--id",
        "t1",
        "--target=i686-unknown-linux-gnu",
        "--runner-wrapper=qemu-i386",
    ]))?;
    assert!(matches!(
        parsed_eq,
        RunnerCommand::RunOne {
            runner_wrapper: Some(_),
            ..
        }
    ));
    assert!(
        parse_runner_cli(&svec(&["run", "--bundle", "a.bundle", "--runner-wrapper="])).is_err()
    );
    assert!(
        resolve_runner_backend_with_wrapper(None, None, WasmRunnerMode::Auto, None, Some(wrap),)
            .is_err()
    );

    let s390_caps = HostCapabilities::detect_for_target(Some("s390x-unknown-linux-gnu"));
    assert!(s390_caps.supports(&Capability::BigEndian));
    assert!(!s390_caps.supports(&Capability::LittleEndian));
    let i686_caps = HostCapabilities::detect_for_target(Some("i686-unknown-linux-gnu"));
    assert!(i686_caps.supports(&Capability::LittleEndian));
    assert!(!i686_caps.supports(&Capability::BigEndian));

    assert_eq!(
        coblang_test_runner::process::resolve_c_compiler_from_env(Some(" s390x-linux-gnu-gcc ")),
        PathBuf::from("s390x-linux-gnu-gcc")
    );
    assert_eq!(
        coblang_test_runner::process::resolve_c_compiler_from_env(Some("  ")),
        coblang_test_runner::process::default_host_c_compiler()
    );
    Ok(())
}

/// Covers `normalize_upstream_draft_manifest_for_target_abi` on `s390x-unknown-linux-gnu` and
/// wrapped execution of a cross-ISA native guest binary via [`RunnerWrapper`].
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cross_isa_big_endian_normalization_and_wrapped_execution_coverage() -> Result<()> {
    let be_manifest = make_manifest(
        "gcobol/group2/BINARY_and_COMP-5__little-endian_",
        SuiteId::Gcobol,
        "group2/BINARY_and_COMP-5__little-endian_.cob",
        Vec::new(),
        vec![TestStep::RunBinary(RunBinarySpec {
            target: String::from("prog"),
            args: Vec::new(),
            stdin: Vec::new(),
            env: Vec::new(),
            timeout_ms: 60_000,
            via_cobcrun: false,
            expected_exit_code: 0,
            stdout: OutputMatcher::Exact(String::from(
                "0x5634120000000000\n0xaacbedffffffffff\n0xffffffffffedcbaa\n",
            )),
            stderr: OutputMatcher::Ignore,
            expected_files: Vec::new(),
        })],
    );
    let norm_be = normalize_upstream_draft_manifest_for_target_abi(
        &be_manifest,
        PointerByteWidth::Bytes8,
        TargetEndianness::Big,
    );
    if let Some(TestStep::RunBinary(rb)) = norm_be.steps.first() {
        assert_eq!(
            rb.stdout,
            OutputMatcher::Exact(String::from(
                "0x0000000000123456\n0xffffffffffedcbaa\n0xffffffffffedcbaa\n",
            ))
        );
    }

    let tmp = make_temp_dir()?;
    let wrapper_rs = tmp.join("fake_qemu.rs");
    let wrapper_bin = tmp.join(if cfg!(windows) {
        "fake_qemu.exe"
    } else {
        "fake_qemu"
    });
    fs::write(
        &wrapper_rs,
        "fn main() { let a: Vec<String> = std::env::args().skip(1).collect(); println!(\"WRAPPED:{}\", a.len()); }\n",
    )?;
    assert!(
        std::process::Command::new("rustc")
            .arg(&wrapper_rs)
            .arg("-o")
            .arg(&wrapper_bin)
            .status()?
            .success()
    );
    let wrap_cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCrossTarget {
            target_triple: String::from("s390x-unknown-linux-gnu"),
            wasm_runner: WasmRunnerMode::Auto,
            wasm_sysroot: None,
            runner_wrapper: Some(RunnerWrapper::parse_cli_value(&format!(
                "{} -L /sysroot",
                wrapper_bin.display()
            ))?),
        },
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: PathBuf::from("clang"),
        capabilities: HostCapabilities::detect_for_target(Some("s390x-unknown-linux-gnu")),
        jobs: 1,
    };
    let wrapped_run_manifest = make_manifest(
        "gnucobol/cross_isa_wrapped_exec",
        SuiteId::GnuCobol,
        "tests/canary/wrap.cob",
        vec![WorkspaceFile {
            relative_path: String::from("guest_bin"),
            contents: b"\x7fELF_FAKE".to_vec(),
        }],
        vec![TestStep::RunBinary(RunBinarySpec {
            target: String::from("guest_bin"),
            args: vec![String::from("g1")],
            stdin: Vec::new(),
            env: Vec::new(),
            timeout_ms: 60_000,
            via_cobcrun: false,
            expected_exit_code: 0,
            stdout: OutputMatcher::Exact(String::from("WRAPPED:4\n")),
            stderr: OutputMatcher::Ignore,
            expected_files: Vec::new(),
        })],
    );
    let wrapped_rec = execute_single_test(&wrapped_run_manifest, &wrap_cfg, 0)?;
    assert_eq!(
        wrapped_rec.outcome,
        TestOutcome::Pass,
        "{}",
        wrapped_rec.detail
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}
