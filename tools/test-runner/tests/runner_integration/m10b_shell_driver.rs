//! Unit and integration tests for `shell_driver` and embedded shim dispatch.

use std::path::PathBuf;

use coblang_common::{
    CompilationMode, CompileCobolSpec, Dialect, OptimizationLevel, OutputMatcher, Provenance,
    Result, SourceFormat, SuiteId, TestManifest, TestOutcome, TestStep, TextEncoding,
    WorkspaceFile,
};
use coblang_test_runner::capabilities::HostCapabilities;
use coblang_test_runner::cli::try_run_embedded_shim;
use coblang_test_runner::engine::{
    CompilerBackend, RawStepDisposition, RunnerConfig, SandboxRetention, execute_single_test,
    execute_single_test_with_at_cache,
};
use coblang_test_runner::process::ProcessOutput;
use coblang_test_runner::shell_driver::{
    ShellDriverOutcome, classify_shell_driver_output, detect_runtime_lib_dir_from,
    extract_at_setup_body, is_shell_driver_candidate, parse_m4_call_args,
    resolve_embedded_shims_from, resolve_shim_exec_lines, resolve_upstream_at_path,
    shell_single_quote, try_execute_shell_driver, try_execute_shell_driver_with_rt,
    unquote_m4_value,
};

/// Line-feed character (`0x0A`).
const LF: char = '\u{000a}';
/// Single-quote character (`0x27`).
const SQ: char = '\u{0027}';
/// Backslash character (`0x5C`).
const BS: char = '\u{005c}';

/// Builds a synthetic [`TestManifest`] for shell-driver unit testing.
///
/// # Arguments
///
/// * `id` - Test identifier.
/// * `suite` - Owning [`SuiteId`].
/// * `source_file` - Relative `.at` source file path.
/// * `source_line` - 1-based line hint.
/// * `title` - `AT_SETUP` title.
/// * `file_name` - Embedded file path (`"_driver_stub.cob"` or `"prog.cob"`).
fn make_manifest(
    id: &str,
    suite: SuiteId,
    source_file: &str,
    source_line: u32,
    title: &str,
    file_name: &str,
) -> TestManifest {
    TestManifest {
        id: String::from(id),
        suite,
        provenance: Provenance {
            upstream_repo: String::from("https://example.invalid/gnucobol"),
            upstream_commit: String::from("02294c68"),
            source_file: String::from(source_file),
            source_line,
            original_test_name: String::from(title),
            spdx_license: String::from("GPL-3.0-or-later"),
        },
        feature_tags: Vec::new(),
        required_capabilities: Vec::new(),
        equivalent_tests: Vec::new(),
        xfail_reason: None,
        skip_reason: None,
        torture_optimizations: Vec::new(),
        files: vec![WorkspaceFile {
            relative_path: String::from(file_name),
            contents: format!("       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. STUB.{LF}")
                .into_bytes(),
        }],
        steps: vec![TestStep::CompileCobol(CompileCobolSpec {
            mode: CompilationMode::SyntaxOnly,
            format: SourceFormat::Fixed,
            dialect: Dialect::Gnu,
            optimization: OptimizationLevel::O0,
            encoding: TextEncoding::Ascii,
            sources: vec![String::from(file_name)],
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

/// Verifies embedded `__cobc-shim` and `__cobcrun-shim` subcommand dispatch in `cli.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn embedded_shim_dispatch_covers_cobc_cobcrun_and_non_shim() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-emb-shim-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;
    let mut out = Vec::new();
    let mut err = Vec::new();

    assert_eq!(
        try_run_embedded_shim(&[], &tmp, &[], &mut &b""[..], &mut out, &mut err),
        None
    );
    assert_eq!(
        try_run_embedded_shim(
            &[String::from("run")],
            &tmp,
            &[],
            &mut &b""[..],
            &mut out,
            &mut err,
        ),
        None
    );

    let rc_cobc = try_run_embedded_shim(
        &[String::from("__cobc-shim"), String::from("--version")],
        &tmp,
        &[],
        &mut &b""[..],
        &mut out,
        &mut err,
    );
    assert_eq!(rc_cobc, Some(0));
    assert!(String::from_utf8_lossy(&out).contains("cobc"));

    out.clear();
    let rc_crun = try_run_embedded_shim(
        &[String::from("__cobcrun-shim"), String::from("--version")],
        &tmp,
        &[],
        &mut &b""[..],
        &mut out,
        &mut err,
    );
    assert_eq!(rc_crun, Some(0));
    assert!(String::from_utf8_lossy(&out).contains("cobcrun"));

    let bin_exe = env!("CARGO_BIN_EXE_coblang-test");
    assert!(
        std::process::Command::new(bin_exe)
            .args(["__cobc-shim", "--version"])
            .current_dir(&tmp)
            .output()?
            .status
            .success()
    );
    assert!(
        std::process::Command::new(bin_exe)
            .args(["__cobcrun-shim", "--version"])
            .current_dir(&tmp)
            .output()?
            .status
            .success()
    );

    std::fs::remove_dir_all(&tmp)?;
    _ = OutputMatcher::Ignore;
    Ok(())
}

/// Verifies M4 parsing, two-pass bracket unquoting, quadrigraphs, quoting, and candidate predicates.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m4_parser_unquoting_and_candidate_selection_branches() -> Result<()> {
    assert_eq!(
        shell_single_quote(&format!("a{SQ}b")),
        format!("{SQ}a{SQ}{BS}{SQ}{SQ}b{SQ}")
    );
    assert_eq!(
        unquote_m4_value("  [pthread_t t[[4]]; @%:@ @S|@ @<:@ @:>@ @&t@]  "),
        "pthread_t t[4]; # $ [ ] "
    );
    assert_eq!(unquote_m4_value("ignore"), "ignore");
    assert_eq!(unquote_m4_value("[a] [b]"), "a b");
    assert_eq!(
        unquote_m4_value("unbalanced ] bracket"),
        "unbalanced ] bracket"
    );
    assert_eq!(parse_m4_call_args("AT_CHECK[nope]", 8), None);
    assert_eq!(parse_m4_call_args("AT_CHECK([unclosed", 8), None);
    let parsed = parse_m4_call_args("AT_CHECK([(sub)], [0], [a,b])", 8);
    assert!(parsed.is_some());

    let non_gnu = make_manifest(
        "nist/x",
        SuiteId::Nist85,
        "a.at",
        1,
        "t",
        "_driver_stub.cob",
    );
    assert!(!is_shell_driver_candidate(&non_gnu));

    let stub_m = make_manifest(
        "gnucobol/configuration/0011_x",
        SuiteId::GnuCobol,
        "tests/testsuite.src/configuration.at",
        1,
        "t",
        "_driver_stub.cob",
    );
    assert!(is_shell_driver_candidate(&stub_m));

    let ub_warn = make_manifest(
        "gnucobol/used_binaries/0002_compiler_warnings",
        SuiteId::GnuCobol,
        "tests/testsuite.src/used_binaries.at",
        1,
        "t",
        "prog.cob",
    );
    assert!(!is_shell_driver_candidate(&ub_warn));

    let ub_cli = make_manifest(
        "gnucobol/used_binaries/0003_compiler_outputs_general",
        SuiteId::GnuCobol,
        "tests/testsuite.src/used_binaries.at",
        1,
        "t",
        "prog.cob",
    );
    assert!(is_shell_driver_candidate(&ub_cli));

    let rm_static = make_manifest(
        "gnucobol/run_misc/0032_dynamic_call_with_static_linking",
        SuiteId::GnuCobol,
        "tests/testsuite.src/run_misc.at",
        1,
        "t",
        "prog.cob",
    );
    assert!(is_shell_driver_candidate(&rm_static));

    let rm_dump = make_manifest(
        "gnucobol/run_misc/0149_stack_and_dump_feature",
        SuiteId::GnuCobol,
        "tests/testsuite.src/run_misc.at",
        1,
        "t",
        "prog.cob",
    );
    assert!(is_shell_driver_candidate(&rm_dump));

    let rm_other = make_manifest(
        "gnucobol/run_misc/0001_other",
        SuiteId::GnuCobol,
        "tests/testsuite.src/run_misc.at",
        1,
        "t",
        "prog.cob",
    );
    assert!(!is_shell_driver_candidate(&rm_other));
    core::hint::black_box(Ok(()))
}

/// Verifies `classify_shell_driver_output`, `resolve_shim_exec_lines`, and `extract_at_setup_body`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn output_classification_shim_resolution_and_setup_lookup_branches() -> Result<()> {
    assert_eq!(
        classify_shell_driver_output(&ProcessOutput {
            exit_code: None,
            signal: None,
            timed_out: true,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }),
        ShellDriverOutcome::Completed(RawStepDisposition::HardCrashOrTimeout(String::from(
            "CLI shell-driver timed out"
        )))
    );
    assert_eq!(
        classify_shell_driver_output(&ProcessOutput {
            exit_code: None,
            signal: Some(9),
            timed_out: false,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }),
        ShellDriverOutcome::Completed(RawStepDisposition::HardCrashOrTimeout(String::from(
            "CLI shell-driver terminated by signal 9"
        )))
    );
    assert_eq!(
        classify_shell_driver_output(&ProcessOutput {
            exit_code: Some(77),
            signal: None,
            timed_out: false,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }),
        ShellDriverOutcome::Skipped(String::from("Autotest group skipped (exit 77)"))
    );
    assert_eq!(
        classify_shell_driver_output(&ProcessOutput {
            exit_code: Some(77),
            signal: None,
            timed_out: false,
            stdout: b"custom skip".to_vec(),
            stderr: Vec::new(),
        }),
        ShellDriverOutcome::Skipped(String::from("custom skip"))
    );
    assert_eq!(
        classify_shell_driver_output(&ProcessOutput {
            exit_code: Some(2),
            signal: None,
            timed_out: false,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }),
        ShellDriverOutcome::Completed(RawStepDisposition::AssertionFailed(String::from(
            "CLI shell-driver failed with exit Some(2)"
        )))
    );

    let tmp = std::env::temp_dir().join(format!("coblang-shim-res-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    let _ignored = resolve_shim_exec_lines(&CompilerBackend::External {
        flavor: coblang_common::DriverFlavor::Cobc,
        compiler_bin: PathBuf::from("/usr/bin/cobc"),
        cobcrun_bin: None,
        diagnostic_policy:
            coblang_test_runner::matcher::DiagnosticMessagePolicy::IgnoreMessagePattern,
        compile_timeout_ms: 1_000,
    });
    let _ignored = resolve_shim_exec_lines(&CompilerBackend::External {
        flavor: coblang_common::DriverFlavor::Cobc,
        compiler_bin: PathBuf::from("/usr/bin/cobc"),
        cobcrun_bin: Some(PathBuf::from("/usr/bin/cobcrun")),
        diagnostic_policy:
            coblang_test_runner::matcher::DiagnosticMessagePolicy::IgnoreMessagePattern,
        compile_timeout_ms: 1_000,
    });
    let _ignored = resolve_shim_exec_lines(&CompilerBackend::CoblangCompiled {
        compiler_bin: tmp.join("coblang"),
        cobcrun_bin: tmp.join("cobcrun-shim"),
        compile_timeout_ms: 1_000,
    });
    std::fs::write(tmp.join("cobc-shim"), b"")?;
    std::fs::write(tmp.join("cobcrun-shim"), b"")?;
    let (cs, rs) = resolve_shim_exec_lines(&CompilerBackend::CoblangCompiled {
        compiler_bin: tmp.join("coblang"),
        cobcrun_bin: tmp.join("cobcrun-shim"),
        compile_timeout_ms: 1_000,
    });
    assert!(cs.contains("cobc-shim") && rs.contains("cobcrun-shim"));

    let dup_at = format!(
        "dnl header{LF}AT_SETUP([dup title]){LF}echo first{LF}AT_CLEANUP{LF}{LF}AT_SETUP([dup title]){LF}echo second{LF}AT_CLEANUP{LF}"
    );
    let picked = extract_at_setup_body(&dup_at, "dup title", 7);
    assert!(picked.is_some_and(|b| b.contains("second")));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Executes end-to-end `.at` transpilation (`AT_DATA`, `AT_CHECK`, `AT_SKIP_IF`, `stdout`/`stderr`,
/// `expout`/`experr`, and `run-if-fail`/`run-if-pass` branches).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn shell_driver_end_to_end_execution_pass_skip_and_fail_paths() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-at-e2e-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    let cache_dir = tmp.join("cache/tests/testsuite.src");
    std::fs::create_dir_all(&cache_dir)?;

    let at_file = cache_dir.join("used_binaries.at");
    let at_content = format!(
        "AT_SETUP([pass group]){LF}AT_KEYWORDS([cobc]){LF}AT_CAPTURE_FILE([cap.txt]){LF}AT_XFAIL_IF([false]){LF}AT_XFAIL_IF([test \"$COB_ON_WINDOWS\" = \"never\"]){LF}FOO_AT_BAR=1{LF}AT_OTHER{LF}AT_DATA([expout], [hello{LF}]){LF}AT_DATA([experr], [warn{LF}]){LF}AT_CHECK([printf {SQ}hello{BS}n{SQ} && printf {SQ}warn{BS}n{SQ} >&2], [], [expout], [experr]){LF}AT_CHECK([printf {SQ}cap{BS}n{SQ} && printf {SQ}caperr{BS}n{SQ} >&2], [ignore], [stdout], [stderr]){LF}AT_CHECK([false], [0], [], [], [AT_CHECK([true], [0], [], [])], [exit 1]){LF}AT_CHECK([true], [0], [ignore], [ignore], [exit 1], [AT_CHECK([true])]){LF}AT_CLEANUP{LF}{LF}AT_SETUP([skip group]){LF}AT_SKIP_IF([true]){LF}AT_CLEANUP{LF}{LF}AT_SETUP([fail group]){LF}AT_CHECK([printf {SQ}boom{BS}n{SQ} >&2; exit 3], [0], [], []){LF}AT_CLEANUP{LF}"
    );
    std::fs::write(&at_file, at_content.as_bytes())?;

    let cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCompiler,
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };

    let bad_src = make_manifest(
        "gnucobol/used_binaries/0001_x",
        SuiteId::GnuCobol,
        "not_an_at.txt",
        1,
        "pass group",
        "_driver_stub.cob",
    );
    assert_eq!(
        resolve_upstream_at_path(&bad_src, Some(&tmp.join("cache"))),
        None
    );
    let sbx0 = tmp.join("s0");
    std::fs::create_dir_all(&sbx0)?;
    assert_eq!(
        try_execute_shell_driver(&bad_src, &cfg, &sbx0, Some(&tmp.join("cache")))?,
        ShellDriverOutcome::NotApplicable
    );

    let missing_title = make_manifest(
        "gnucobol/used_binaries/0001_m",
        SuiteId::GnuCobol,
        "tests/testsuite.src/used_binaries.at",
        1,
        "no such setup",
        "_driver_stub.cob",
    );
    assert_eq!(
        try_execute_shell_driver(&missing_title, &cfg, &sbx0, Some(&tmp.join("cache")))?,
        ShellDriverOutcome::NotApplicable
    );

    let pass_m = make_manifest(
        "gnucobol/used_binaries/0001_p",
        SuiteId::GnuCobol,
        "tests/testsuite.src/used_binaries.at",
        1,
        "pass group",
        "_driver_stub.cob",
    );
    let sbx1 = tmp.join("s1");
    std::fs::create_dir_all(&sbx1)?;
    assert_eq!(
        try_execute_shell_driver(&pass_m, &cfg, &sbx1, Some(&tmp.join("cache")))?,
        ShellDriverOutcome::Completed(RawStepDisposition::Passed)
    );
    assert_eq!(
        execute_single_test_with_at_cache(&pass_m, &cfg, 11, Some(&tmp.join("cache")))?.outcome,
        TestOutcome::Pass
    );

    let skip_m = make_manifest(
        "gnucobol/used_binaries/0001_s",
        SuiteId::GnuCobol,
        "tests/testsuite.src/used_binaries.at",
        15,
        "skip group",
        "_driver_stub.cob",
    );
    let sbx2 = tmp.join("s2");
    std::fs::create_dir_all(&sbx2)?;
    assert!(matches!(
        try_execute_shell_driver(&skip_m, &cfg, &sbx2, Some(&tmp.join("cache")))?,
        ShellDriverOutcome::Skipped(_)
    ));
    assert_eq!(
        execute_single_test_with_at_cache(&skip_m, &cfg, 12, Some(&tmp.join("cache")))?.outcome,
        TestOutcome::Skip
    );

    let fail_m = make_manifest(
        "gnucobol/used_binaries/0001_f",
        SuiteId::GnuCobol,
        "tests/testsuite.src/used_binaries.at",
        20,
        "fail group",
        "_driver_stub.cob",
    );
    let sbx3 = tmp.join("s3");
    std::fs::create_dir_all(&sbx3)?;
    assert!(matches!(
        try_execute_shell_driver(&fail_m, &cfg, &sbx3, Some(&tmp.join("cache")))?,
        ShellDriverOutcome::Completed(RawStepDisposition::AssertionFailed(_))
    ));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Exercises `execute_single_test` integration against `.upstream-cache` when present.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn shell_driver_upstream_cache_single_test_integration() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-at-up-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    let cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCompiler,
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };

    let real_ub = make_manifest(
        "gnucobol/used_binaries/0007_source_file_not_found",
        SuiteId::GnuCobol,
        "tests/testsuite.src/used_binaries.at",
        380,
        "source file not found",
        "_driver_stub.cob",
    );
    if resolve_upstream_at_path(&real_ub, None).is_some() {
        let rec = execute_single_test(&real_ub, &cfg, 99)?;
        assert_eq!(rec.outcome, TestOutcome::Pass, "detail={}", rec.detail);
    }

    let real_skip = make_manifest(
        "gnucobol/run_misc/0101_resolve_execution_in_parallel_threads",
        SuiteId::GnuCobol,
        "tests/testsuite.src/run_misc.at",
        7000,
        "resolve / execution in parallel threads",
        "_driver_stub.cob",
    );
    if resolve_upstream_at_path(&real_skip, None).is_some() {
        let skip_rec = execute_single_test(&real_skip, &cfg, 98)?;
        assert!(
            matches!(skip_rec.outcome, TestOutcome::Skip | TestOutcome::Pass),
            "outcome={:?} detail={}",
            skip_rec.outcome,
            skip_rec.detail
        );
    }
    assert_eq!(coblang_test_runner::runner_smoke_check()?, 78);

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers shim resolution and runtime library directory probing branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn shell_driver_shim_and_runtime_probing_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-sdprobe-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let empty_src = make_manifest(
        "gnucobol/x",
        SuiteId::GnuCobol,
        "",
        1,
        "t",
        "_driver_stub.cob",
    );
    assert_eq!(resolve_upstream_at_path(&empty_src, Some(&tmp)), None);

    assert_eq!(
        resolve_embedded_shims_from(None),
        (String::from("cobc-shim"), String::from("cobcrun-shim"))
    );
    let deep = tmp.join("d1/d2/d3/d4/d5/d6/d7");
    let d_only_cobc = deep.join("only_cobc/sub");
    std::fs::create_dir_all(&d_only_cobc)?;
    std::fs::write(deep.join("only_cobc/cobc-shim"), b"")?;
    let fb = resolve_embedded_shims_from(Some(&d_only_cobc.join("exe")));
    assert!(fb.0.contains("__cobc-shim"));

    let d_runner = deep.join("with_runner/sub");
    std::fs::create_dir_all(&d_runner)?;
    std::fs::write(deep.join("with_runner/coblang-test"), b"")?;
    let r_shims = resolve_embedded_shims_from(Some(&d_runner.join("exe")));
    assert!(r_shims.0.contains("coblang-test"));

    let d_both = deep.join("with_both/sub");
    std::fs::create_dir_all(&d_both)?;
    std::fs::write(deep.join("with_both/cobc-shim"), b"")?;
    std::fs::write(deep.join("with_both/cobcrun-shim"), b"")?;
    let b_shims = resolve_embedded_shims_from(Some(&d_both.join("exe")));
    assert!(!b_shims.0.contains("__cobc-shim"));

    let _ignored = resolve_shim_exec_lines(&CompilerBackend::CoblangCompiled {
        compiler_bin: PathBuf::from(""),
        cobcrun_bin: tmp.join("cobcrun-shim"),
        compile_timeout_ms: 1_000,
    });
    let _ignored = resolve_shim_exec_lines(&CompilerBackend::CoblangCompiled {
        compiler_bin: tmp.join("only_cobc/coblang"),
        cobcrun_bin: tmp.join("only_cobc/cobcrun-shim"),
        compile_timeout_ms: 1_000,
    });
    let _ignored = resolve_shim_exec_lines(&CompilerBackend::CoblangCompiled {
        compiler_bin: deep.join("only_cobc/coblang"),
        cobcrun_bin: deep.join("only_cobc/cobcrun-shim"),
        compile_timeout_ms: 1_000,
    });

    assert_eq!(
        detect_runtime_lib_dir_from(Some(&tmp.to_string_lossy()), None, &tmp),
        Some(tmp.clone())
    );
    let miss_root = tmp.join("isolated_ws/crates/sub");
    std::fs::create_dir_all(&miss_root)?;
    assert_eq!(
        detect_runtime_lib_dir_from(Some("/no_such_rt_10b_dir"), None, &miss_root),
        None
    );
    let so_dir = tmp.join("so_anc/bin");
    std::fs::create_dir_all(&so_dir)?;
    std::fs::write(tmp.join("so_anc/libcoblang_rt.so"), b"")?;
    assert_eq!(
        detect_runtime_lib_dir_from(None, Some(&so_dir.join("exe")), &miss_root),
        Some(tmp.join("so_anc"))
    );
    let dylib_dir = tmp.join("dy_anc/bin");
    std::fs::create_dir_all(&dylib_dir)?;
    std::fs::write(tmp.join("dy_anc/libcoblang_rt.dylib"), b"")?;
    assert_eq!(
        detect_runtime_lib_dir_from(None, Some(&dylib_dir.join("exe")), &miss_root),
        Some(tmp.join("dy_anc"))
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers M4 comment/bracket edge cases, runtime symlink creation, and transpiler IO error paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn shell_driver_m4_comment_and_runtime_symlink_edges() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-sdedge-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let ml_at = format!("AT_SETUP([{LF}multi title{LF}]){LF}echo ok{LF}AT_CLEANUP{LF}");
    assert!(extract_at_setup_body(&ml_at, "multi title", 2).is_some());
    assert!(parse_m4_call_args(&format!("AT_CHECK([cmd], # cmt{LF}[0])"), 8).is_some());
    assert_eq!(
        parse_m4_call_args("AT_CHECK(foo(a, b), [0])", 8),
        Some((vec![String::from("foo(a, b)"), String::from(" [0]")], 24))
    );
    assert_eq!(parse_m4_call_args("AT_CHECK([cmd], # eof_cmt", 8), None);
    assert_eq!(unquote_m4_value("[unclosed"), "unclosed");
    assert_eq!(unquote_m4_value("[[unbalanced]"), "unbalanced");

    let cache = tmp.join("cache2/tests/testsuite.src");
    std::fs::create_dir_all(&cache)?;
    let dq = '"';
    std::fs::write(
        cache.join("edge.at"),
        format!(
            "AT_SETUP([edge case]){LF}# leading comment{LF}FOO_AT_BAR=1{LF}FOOAT_BAR=1{LF}AT_SKIP_IF(){LF}AT_SKIP_IF([test {dq}$COB_ON_WINDOWS{dq} = {dq}yes{dq}]){LF}AT_DATA([only_one]){LF}AT_CHECK([false], [0], [], [], [# cmt_no_lf]){LF}AT_CHECK([false], [0], [], [], [true || AT_EOF]){LF}true || AT_BARE{LF}echo {dq}AT_CHECK([unclosed{dq} >/dev/null{LF}AT_CLEANUP{LF}"
        ),
    )?;
    assert_eq!(
        extract_at_setup_body(
            &format!("AT_SETUP([no cleanup]){LF}echo orphan"),
            "no cleanup",
            1,
        ),
        None
    );
    let edge_m = make_manifest(
        "gnucobol/edge/0001",
        SuiteId::GnuCobol,
        "tests/testsuite.src/edge.at",
        1,
        "edge case",
        "_driver_stub.cob",
    );
    let cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCompiler,
        sandbox_root: tmp.join("sbx_root"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };
    let rt_only_dylib = tmp.join("rt_only_dylib");
    std::fs::create_dir_all(&rt_only_dylib)?;
    std::fs::write(rt_only_dylib.join("libcoblang_rt.dylib"), b"")?;

    let sbx_ok = tmp.join("sbx_ok");
    std::fs::create_dir_all(&sbx_ok)?;
    assert_eq!(
        try_execute_shell_driver_with_rt(
            &edge_m,
            &cfg,
            &sbx_ok,
            Some(&tmp.join("cache2")),
            Some(&rt_only_dylib)
        )?,
        ShellDriverOutcome::Completed(RawStepDisposition::Passed)
    );
    assert_eq!(
        try_execute_shell_driver_with_rt(
            &edge_m,
            &cfg,
            &sbx_ok,
            Some(&tmp.join("cache2")),
            Some(&rt_only_dylib)
        )?,
        ShellDriverOutcome::Completed(RawStepDisposition::Passed)
    );
    let sbx_no_rt = tmp.join("sbx_no_rt");
    std::fs::create_dir_all(&sbx_no_rt)?;
    assert_eq!(
        try_execute_shell_driver_with_rt(
            &edge_m,
            &cfg,
            &sbx_no_rt,
            Some(&tmp.join("cache2")),
            None
        )?,
        ShellDriverOutcome::Completed(RawStepDisposition::Passed)
    );
    let bad_sbx = tmp.join("not_a_dir");
    std::fs::write(&bad_sbx, b"file")?;
    assert!(
        try_execute_shell_driver_with_rt(&edge_m, &cfg, &bad_sbx, Some(&tmp.join("cache2")), None)
            .is_err()
    );
    verify_cross_32bit_shell_driver(&edge_m, &cfg, &tmp)?;

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Verifies `try_execute_shell_driver_with_rt` under a 32-bit `InProcessCrossTarget` backend (`PointerByteWidth::Bytes4`).
///
/// # Arguments
///
/// * `edge_m` - Passing `.at` test manifest.
/// * `cfg` - Base [`RunnerConfig`].
/// * `tmp` - Temporary directory containing `cache2/`.
///
/// # Errors
///
/// Propagates filesystem or shell-driver execution errors.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_cross_32bit_shell_driver(
    edge_m: &TestManifest,
    cfg: &RunnerConfig,
    tmp: &std::path::Path,
) -> Result<()> {
    let cross_32_cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCrossTarget {
            target_triple: String::from("i686-unknown-linux-gnu"),
            wasm_runner: coblang_test_runner::engine::WasmRunnerMode::Auto,
            wasm_sysroot: None,
            runner_wrapper: None,
        },
        ..cfg.clone()
    };
    let sbx_32 = tmp.join("s_cross32");
    std::fs::create_dir_all(&sbx_32)?;
    assert_eq!(
        try_execute_shell_driver_with_rt(
            edge_m,
            &cross_32_cfg,
            &sbx_32,
            Some(&tmp.join("cache2")),
            None,
        )?,
        ShellDriverOutcome::Completed(RawStepDisposition::Passed)
    );
    Ok(())
}
