//! End-to-end canary bundle generator, driver CLI builder, and compiled/in-process backend tests.

use super::canary_prov_and_subprocesses::{
    base_cobol_spec, canary_prov, mark_exec_permissions, write_mock_compiler,
};
use coblang_common::{
    Capability, CompilationMode, CompileCSpec, DiagnosticSeverity, Dialect, DriverFlavor,
    ExpectedDiagnostic, FeatureTag, OptimizationLevel, OutputMatcher, Result, RunBinarySpec,
    SourceFormat, SuiteId, TestManifest, TestOutcome, TestStep, TextEncoding, WorkspaceFile,
    encode_manifest_bundle,
};
use coblang_test_runner::capabilities::HostCapabilities;
#[cfg(not(windows))]
use coblang_test_runner::cli::resolve_oracle_backend;
use coblang_test_runner::engine::{
    CompilerBackend, RunnerConfig, SandboxRetention, build_driver_cli_args, execute_single_test,
    execute_suite_parallel,
};
use coblang_test_runner::matcher::DiagnosticMessagePolicy;
use coblang_test_runner::process::compile_c_companion;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;

/// Exercises all Phase 1.3 canary scenarios against the mock compiler and real `cobc` oracle.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn canary_suite_end_to_end_and_real_cobc_oracle() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-canary-{}", std::process::id()));
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp)?;
    }
    std::fs::create_dir_all(&tmp)?;
    let (mock_comp, mock_cobcrun) = write_mock_compiler(&tmp)?;

    let manifests = build_canary_manifests();
    let cfg = RunnerConfig {
        backend: CompilerBackend::External {
            compiler_bin: mock_comp,
            cobcrun_bin: Some(mock_cobcrun),
            flavor: DriverFlavor::Coblang,
            diagnostic_policy: DiagnosticMessagePolicy::VerifyMessagePattern,
            compile_timeout_ms: 8_000,
        },
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::PreserveOnFailure,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 4,
    };

    assert_eq!(execute_suite_parallel(&[], &cfg)?, Vec::new());
    let records = execute_suite_parallel(&manifests, &cfg)?;
    let by_id: BTreeMap<String, TestOutcome> =
        records.iter().map(|r| (r.id.clone(), r.outcome)).collect();

    for (id, expected) in [
        ("canary/syntax-ok", TestOutcome::Pass),
        ("canary/syntax-err", TestOutcome::Pass),
        ("canary/env-file-io", TestOutcome::Pass),
        ("canary/c-companion", TestOutcome::Pass),
        ("canary/cobcrun-mod", TestOutcome::Pass),
        ("canary/skip-explicit", TestOutcome::Skip),
        ("canary/skip-cap", TestOutcome::Skip),
        ("canary/unimpl", TestOutcome::XFail),
        ("canary/xfail-expected", TestOutcome::XFail),
        ("canary/xpass-detected", TestOutcome::XPass),
        ("canary/runtime-timeout", TestOutcome::Fail),
        ("canary/runtime_crash", TestOutcome::Fail),
        ("canary/compile-timeout", TestOutcome::Fail),
        ("canary/compile-crash", TestOutcome::Fail),
    ] {
        assert_eq!(by_id.get(id), Some(&expected), "mismatch on {id}");
    }

    exercise_driver_cli_builder();
    exercise_scaffold_engine_branches(&tmp)?;
    exercise_external_mismatch_branches(&cfg)?;
    #[cfg(unix)]
    exercise_real_cobc_oracle(&tmp)?;
    write_committed_canary_bundle()?;

    let _ignored = std::fs::remove_dir_all(&tmp);
    Ok(())
}

/// Constructs the canary [`TestManifest`] suite covering all Phase 1.3 scenarios.
fn build_canary_manifests() -> Vec<TestManifest> {
    let mut err_spec = base_cobol_spec(CompilationMode::SyntaxOnly, "prog.cob", "bad.o");
    err_spec.expected_success = false;
    err_spec.expected_diagnostics.push(ExpectedDiagnostic {
        file: String::from("prog.cob"),
        line: Some(2),
        severity: DiagnosticSeverity::Error,
        message_pattern: String::from("invalid verb"),
    });

    let mut list = vec![
        simple_canary(
            "canary/syntax-ok",
            "OK\u{000a}",
            None,
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::SyntaxOnly,
                "prog.cob",
                "p.o",
            ))],
        ),
        simple_canary(
            "canary/syntax-err",
            "ID.\u{000a}TRIGGER_SYNTAX_ERR\u{000a}",
            None,
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(err_spec)],
        ),
        build_env_file_io_canary(),
        build_c_companion_canary(),
        build_cobcrun_canary(),
    ];
    list.extend(build_outcome_and_hazard_canaries());
    list
}

/// Builds the `cobcrun` dynamic module canary.
fn build_cobcrun_canary() -> TestManifest {
    simple_canary(
        "canary/cobcrun-mod",
        "OK\u{000a}",
        None,
        Vec::new(),
        None,
        vec![
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::CompileModule,
                "prog.cob",
                "M.so",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("M"),
                via_cobcrun: true,
                args: vec![String::from("A1")],
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Exact(String::from("MOD:M:A1\u{000a}")),
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms: 60_000,
            }),
        ],
    )
}

/// Builds skip, `XFAIL`, `XPASS`, timeout, and crash canaries.
fn build_outcome_and_hazard_canaries() -> Vec<TestManifest> {
    let mut explicit_skip = simple_canary(
        "canary/skip-explicit",
        "OK",
        None,
        Vec::new(),
        None,
        Vec::new(),
    );
    explicit_skip.skip_reason = Some(String::from("interactive TUI"));

    vec![
        explicit_skip,
        simple_canary(
            "canary/skip-cap",
            "OK",
            None,
            vec![Capability::IconvCodepage(String::from("NO_SUCH_CP_XYZ"))],
            None,
            Vec::new(),
        ),
        simple_canary(
            "canary/unimpl",
            "TRIGGER_UNIMPL\u{000a}",
            None,
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::BuildExecutable,
                "prog.cob",
                "a.out",
            ))],
        ),
        simple_canary(
            "canary/xfail-expected",
            "TRIGGER_SILENT_FAIL\u{000a}",
            Some("known bug"),
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::SyntaxOnly,
                "prog.cob",
                "p.o",
            ))],
        ),
        simple_canary(
            "canary/xpass-detected",
            "OK\u{000a}",
            Some("fixed!"),
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::SyntaxOnly,
                "prog.cob",
                "p.o",
            ))],
        ),
        build_run_hazard_canary("canary/runtime-timeout", "TRIGGER_RUNTIME_LOOP\u{000a}", 80),
        build_run_hazard_canary(
            "canary/runtime_crash",
            "TRIGGER_RUNTIME_CRASH\u{000a}",
            60_000,
        ),
        simple_canary(
            "canary/compile-timeout",
            "TRIGGER_TIMEOUT_COMPILE\u{000a}",
            Some("must FAIL"),
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::SyntaxOnly,
                "prog.cob",
                "p.o",
            ))],
        ),
        simple_canary(
            "canary/compile-crash",
            "TRIGGER_CRASH_COMPILE\u{000a}",
            Some("must FAIL"),
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::SyntaxOnly,
                "prog.cob",
                "p.o",
            ))],
        ),
    ]
}

/// Helper building a concise single-file canary [`TestManifest`].
///
/// # Arguments
///
/// * `id` - Test `&str` id argument.
/// * `src_text` - Test `&str` src text argument.
/// * `xfail` - Test `Option<&str>` xfail argument.
/// * `caps` - Test `Vec<Capability>` caps argument.
/// * `torture` - Test `Option<Vec<OptimizationLevel>>` torture argument.
/// * `steps` - Test `Vec<TestStep>` steps argument.
pub(crate) fn simple_canary(
    id: &str,
    src_text: &str,
    xfail: Option<&str>,
    caps: Vec<Capability>,
    torture: Option<Vec<OptimizationLevel>>,
    steps: Vec<TestStep>,
) -> TestManifest {
    TestManifest {
        id: String::from(id),
        suite: SuiteId::Canary,
        provenance: canary_prov(id),
        files: vec![WorkspaceFile {
            relative_path: String::from("prog.cob"),
            contents: src_text.as_bytes().to_vec(),
        }],
        steps,
        torture_optimizations: torture.unwrap_or_default(),
        required_capabilities: caps,
        xfail_reason: xfail.map(String::from),
        skip_reason: None,
        feature_tags: vec![FeatureTag::StageParseSema],
        equivalent_tests: Vec::new(),
    }
}

/// Builds a multi-step canary exercising nested workspace dirs, `WriteFile`, `stdin`, `env`, torture opts, and output files.
fn build_env_file_io_canary() -> TestManifest {
    let mut m = simple_canary(
        "canary/env-file-io",
        "TRIGGER_FILE_ENV\u{000a}",
        None,
        Vec::new(),
        Some(vec![OptimizationLevel::O0, OptimizationLevel::O2]),
        vec![
            TestStep::WriteFile(WorkspaceFile {
                relative_path: String::from("sub/extra.txt"),
                contents: b"seed".to_vec(),
            }),
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::BuildExecutable,
                "prog.cob",
                "app.bin",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("./app.bin"),
                via_cobcrun: false,
                args: Vec::new(),
                stdin: b"STDIN_VAL\n".to_vec(),
                env: vec![
                    (String::from("MY_VAR"), String::from("ENV_VAL")),
                    (String::from("DD_OUT"), String::from("produced.txt")),
                ],
                expected_exit_code: 0,
                stdout: OutputMatcher::Regex(String::from("GOT:STDIN_VAL:ENV_VAL")),
                stderr: OutputMatcher::Exact(String::new()),
                expected_files: vec![
                    (
                        String::from("produced.txt"),
                        OutputMatcher::NormalizedLines(String::from("WRITTEN")),
                    ),
                    (
                        String::from("dumpall.txt"),
                        OutputMatcher::Exact(String::from("ok\n")),
                    ),
                ],
                timeout_ms: 60_000,
            }),
        ],
    );
    m.files.push(WorkspaceFile {
        relative_path: String::from("inc/copy.cpy"),
        contents: b"*> copybook".to_vec(),
    });
    m.files.push(WorkspaceFile {
        relative_path: String::from("dumpall.txt"),
        contents: b"ok\n".to_vec(),
    });
    m
}

/// Builds a canary compiling a companion `.c` helper with `clang` before compiling COBOL.
fn build_c_companion_canary() -> TestManifest {
    let mut m = simple_canary(
        "canary/c-companion",
        "OK\u{000a}",
        None,
        vec![Capability::CCompiler],
        None,
        vec![
            TestStep::CompileC(CompileCSpec {
                sources: vec![String::from("helper.c")],
                shared: false,
                output: String::from("helper.o"),
            }),
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::BuildExecutable,
                "prog.cob",
                "app.bin",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("./app.bin"),
                via_cobcrun: false,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Exact(String::from("HELLO CANARY\u{000a}")),
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms: 60_000,
            }),
        ],
    );
    m.files.push(WorkspaceFile {
        relative_path: String::from("helper.c"),
        contents: "int c_helper(void) { return 7; }\u{000a}"
            .as_bytes()
            .to_vec(),
    });
    m
}

/// Builds a canary whose compiled executable either loops past timeout or aborts with a signal.
///
/// # Arguments
///
/// * `id` - Test `&str` id argument.
/// * `trigger` - Test `&str` trigger argument.
/// * `timeout_ms` - Test `u64` timeout ms argument.
fn build_run_hazard_canary(id: &str, trigger: &str, timeout_ms: u64) -> TestManifest {
    simple_canary(
        id,
        trigger,
        Some("hazards must still FAIL"),
        Vec::new(),
        None,
        vec![
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::BuildExecutable,
                "prog.cob",
                "haz.bin",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("./haz.bin"),
                via_cobcrun: false,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Ignore,
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms,
            }),
        ],
    )
}

/// Exercises `build_driver_cli_args` across all `DriverFlavor`, `CompilationMode`, `Dialect`, and `TextEncoding` variants.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_driver_cli_builder() {
    for flavor in [
        DriverFlavor::Gcobol,
        DriverFlavor::Cobc,
        DriverFlavor::Coblang,
    ] {
        for mode in [
            CompilationMode::PreprocessOnly,
            CompilationMode::SyntaxOnly,
            CompilationMode::EmitAssembly,
            CompilationMode::EmitLlvmIr,
            CompilationMode::CompileObject,
            CompilationMode::CompileModule,
            CompilationMode::BuildExecutable,
        ] {
            for dialect in [
                Dialect::Default,
                Dialect::Ibm,
                Dialect::MicroFocus,
                Dialect::Gnu,
                Dialect::Cobol2023,
                Dialect::Cobol85,
            ] {
                let mut spec = base_cobol_spec(mode, "a.cob", "out");
                spec.dialect = dialect;
                spec.format = match mode {
                    CompilationMode::SyntaxOnly => SourceFormat::Fixed,
                    CompilationMode::PreprocessOnly => SourceFormat::Auto,
                    _ => SourceFormat::Free,
                };
                spec.encoding = match mode {
                    CompilationMode::EmitAssembly => TextEncoding::Ebcdic,
                    CompilationMode::EmitLlvmIr => TextEncoding::Codepage(String::from("CP1140")),
                    _ => TextEncoding::Ascii,
                };
                spec.include_dirs = vec![String::from("inc")];
                spec.copy_exts = vec![String::from(".cpy")];
                spec.library_dirs = vec![String::from("lib")];
                spec.libraries = vec![String::from("m")];
                if mode == CompilationMode::CompileObject {
                    spec.output.clear();
                }
                let built = build_driver_cli_args(flavor, &spec, OptimizationLevel::Os);
                assert_ne!(built, Vec::<String>::new());
            }
        }
    }
}

/// Exercises `InProcessScaffold` execution paths (`XFAIL`, missing file `FAIL`, and `cobcrun` `XFAIL`).
///
/// # Arguments
///
/// * `tmp` - Test `&Path` tmp argument.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_scaffold_engine_branches(tmp: &Path) -> Result<()> {
    let scaf_cfg = RunnerConfig {
        backend: CompilerBackend::InProcessScaffold,
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };
    let pre_existing = scaf_cfg
        .sandbox_root
        .join(format!("sbx-{}-0-canary_pre", std::process::id()));
    std::fs::create_dir_all(&pre_existing)?;

    let r_unimpl = execute_single_test(
        &simple_canary(
            "canary/pre",
            "OK",
            None,
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::SyntaxOnly,
                "prog.cob",
                "a.o",
            ))],
        ),
        &scaf_cfg,
        0,
    )?;
    assert_eq!(r_unimpl.outcome, TestOutcome::XFail);

    let r_missing = execute_single_test(
        &simple_canary(
            "canary/missing-src",
            "OK",
            None,
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::SyntaxOnly,
                "nope.cob",
                "a.o",
            ))],
        ),
        &scaf_cfg,
        1,
    )?;
    assert_eq!(r_missing.outcome, TestOutcome::Fail);

    let r_cobcrun = execute_single_test(
        &simple_canary(
            "canary/scaf-cobcrun",
            "OK",
            None,
            Vec::new(),
            None,
            vec![TestStep::RunBinary(RunBinarySpec {
                target: String::from("MOD"),
                via_cobcrun: true,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Ignore,
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms: 1_000,
            })],
        ),
        &scaf_cfg,
        2,
    )?;
    assert_eq!(r_cobcrun.outcome, TestOutcome::XFail);
    Ok(())
}

/// Covers failed C step and compile diagnostic miss on external backend.
///
/// # Arguments
///
/// * `ext_cfg` - Test `&RunnerConfig` ext cfg argument.
///
/// # Errors
///
/// Returns `CoblangError` if `execute_single_test` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_compile_mismatch_branches(ext_cfg: &RunnerConfig) -> Result<()> {
    let bad_c = simple_canary(
        "canary/bad-c",
        "OK",
        None,
        Vec::new(),
        None,
        vec![TestStep::CompileC(CompileCSpec {
            sources: vec![String::from("missing.c")],
            shared: false,
            output: String::from("m.o"),
        })],
    );
    assert_eq!(
        execute_single_test(&bad_c, ext_cfg, 10)?.outcome,
        TestOutcome::Fail
    );

    let mut diag_spec = base_cobol_spec(CompilationMode::SyntaxOnly, "prog.cob", "a.o");
    diag_spec.expected_diagnostics.push(ExpectedDiagnostic {
        file: String::from("prog.cob"),
        line: Some(1),
        severity: DiagnosticSeverity::Warning,
        message_pattern: String::from("never"),
    });
    let diag_miss = simple_canary(
        "canary/diag-miss",
        "OK",
        None,
        Vec::new(),
        None,
        vec![TestStep::CompileCobol(diag_spec)],
    );
    assert_eq!(
        execute_single_test(&diag_miss, ext_cfg, 11)?.outcome,
        TestOutcome::Fail
    );
    Ok(())
}

/// Covers runtime exit, stdout, stderr, and expected-file mismatches.
///
/// # Arguments
///
/// * `ext_cfg` - Test `&RunnerConfig` ext cfg argument.
///
/// # Errors
///
/// Returns `CoblangError` if `exercise_compile_mismatch_branches`, `execute_single_test` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_external_mismatch_branches(ext_cfg: &RunnerConfig) -> Result<()> {
    exercise_compile_mismatch_branches(ext_cfg)?;

    for (slot, code, so, se, files) in [
        (
            12,
            99,
            OutputMatcher::Ignore,
            OutputMatcher::Ignore,
            Vec::new(),
        ),
        (
            13,
            0,
            OutputMatcher::Exact(String::from("NOPE")),
            OutputMatcher::Ignore,
            Vec::new(),
        ),
        (
            14,
            0,
            OutputMatcher::Ignore,
            OutputMatcher::Exact(String::from("NOPE")),
            Vec::new(),
        ),
        (
            15,
            0,
            OutputMatcher::Ignore,
            OutputMatcher::Ignore,
            vec![(String::from("missing.txt"), OutputMatcher::Ignore)],
        ),
        (
            16,
            0,
            OutputMatcher::Ignore,
            OutputMatcher::Ignore,
            vec![(
                String::from("prog.cob"),
                OutputMatcher::Exact(String::from("WRONG")),
            )],
        ),
    ] {
        let m = simple_canary(
            "canary/mismatch",
            "OK\u{000a}",
            None,
            Vec::new(),
            None,
            vec![
                TestStep::CompileCobol(base_cobol_spec(
                    CompilationMode::BuildExecutable,
                    "prog.cob",
                    "a.out",
                )),
                TestStep::RunBinary(RunBinarySpec {
                    target: String::from("./a.out"),
                    via_cobcrun: false,
                    args: Vec::new(),
                    stdin: Vec::new(),
                    env: Vec::new(),
                    expected_exit_code: code,
                    stdout: so,
                    stderr: se,
                    expected_files: files,
                    timeout_ms: 1_000,
                }),
            ],
        );
        assert_eq!(
            execute_single_test(&m, ext_cfg, slot)?.outcome,
            TestOutcome::Fail
        );
    }

    exercise_cobcrun_path_fallback(ext_cfg)
}

/// Verifies `via_cobcrun` falls back to invoking `"cobcrun"` from `PATH` when `cobcrun_bin` is `None`.
///
/// # Arguments
///
/// * `ext_cfg` - Test `&RunnerConfig` ext cfg argument.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all`, `status` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_cobcrun_path_fallback(ext_cfg: &RunnerConfig) -> Result<()> {
    let mut no_cr_cfg = ext_cfg.clone();
    if let CompilerBackend::External { cobcrun_bin, .. } = &mut no_cr_cfg.backend {
        *cobcrun_bin = None;
    }
    #[cfg(windows)]
    let cr_env = {
        let cr_dir = ext_cfg.sandbox_root.join("mock_cr_path_bin");
        std::fs::create_dir_all(&cr_dir)?;
        let cr_c = cr_dir.join("cobcrun_mock.c");
        let cr_exe = cr_dir.join("cobcrun.exe");
        std::fs::write(
            &cr_c,
            "#include <stdio.h>\nint main(void) { puts(\"cobcrun mock 1.0\"); return 0; }\n",
        )?;
        let st = Command::new("cl.exe")
            .current_dir(&cr_dir)
            .args(["/nologo", "/MD"])
            .arg(&cr_c)
            .arg(format!("/Fe:{}", cr_exe.display()))
            .status()?;
        assert!(st.success());
        let base_path = std::env::var("PATH").unwrap_or_default();
        vec![(
            String::from("PATH"),
            format!("{};{base_path}", cr_dir.display()),
        )]
    };
    #[cfg(not(windows))]
    let cr_env = Vec::new();
    let cr_default = simple_canary(
        "canary/cr-path",
        "OK",
        None,
        Vec::new(),
        None,
        vec![TestStep::RunBinary(RunBinarySpec {
            target: String::from("--version"),
            via_cobcrun: true,
            args: Vec::new(),
            stdin: Vec::new(),
            env: cr_env,
            expected_exit_code: 0,
            stdout: OutputMatcher::Regex(String::from("cobcrun")),
            stderr: OutputMatcher::Ignore,
            expected_files: Vec::new(),
            timeout_ms: 60_000,
        })],
    );
    assert_eq!(
        execute_single_test(&cr_default, &no_cr_cfg, 17)?.outcome,
        TestOutcome::Pass
    );
    Ok(())
}

/// Validates a real free-form COBOL program against the host `cobc` 3.2.0 oracle!
///
/// # Arguments
///
/// * `tmp` - Test `&Path` tmp argument.
///
/// # Errors
///
/// Returns `CoblangError` if `execute_single_test` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[cfg(unix)]
fn exercise_real_cobc_oracle(tmp: &Path) -> Result<()> {
    let cobol_hello = concat!(
        "IDENTIFICATION DIVISION.
",
        "PROGRAM-ID. HELLO-ORACLE.
",
        "PROCEDURE DIVISION.
",
        "    DISPLAY 'HELLO FROM COBC ORACLE'.
",
        "    STOP RUN.
"
    );
    let m = simple_canary(
        "canary/oracle-hello",
        cobol_hello,
        None,
        Vec::new(),
        None,
        vec![
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::BuildExecutable,
                "prog.cob",
                "hello_oracle",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("./hello_oracle"),
                via_cobcrun: false,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Exact(String::from("HELLO FROM COBC ORACLE\u{000a}")),
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms: 60_000,
            }),
        ],
    );
    let cfg = RunnerConfig {
        backend: resolve_oracle_backend(Some("cobc"))?,
        sandbox_root: tmp.join("oracle-sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };
    let rec = execute_single_test(&m, &cfg, 0)?;
    assert_eq!(
        rec.outcome,
        TestOutcome::Pass,
        "oracle detail: {}",
        rec.detail
    );
    Ok(())
}

/// Materializes `tests/canary/canary.bundle` in the workspace for CLI and `llvm-lit` usage.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
fn write_committed_canary_bundle() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let canary_dir = root.join("tests/canary");
    std::fs::create_dir_all(&canary_dir)?;
    let run_case = simple_canary(
        "canary/scaffold-run",
        "IDENTIFICATION DIVISION.\u{000a}PROGRAM-ID. C2.\u{000a}PROCEDURE DIVISION.\u{000a}    DISPLAY \"CANARY-OK\".\u{000a}    STOP RUN.\u{000a}",
        None,
        Vec::new(),
        None,
        vec![
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::BuildExecutable,
                "prog.cob",
                "c2",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("./c2"),
                via_cobcrun: false,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Exact(String::from("CANARY-OK\u{000a}")),
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms: 60_000,
            }),
        ],
    );
    let manifests = vec![
        simple_canary(
            "canary/scaffold-syntax",
            "IDENTIFICATION DIVISION.\u{000a}PROGRAM-ID. C1.\u{000a}",
            None,
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::SyntaxOnly,
                "prog.cob",
                "c1.o",
            ))],
        ),
        run_case,
    ];
    std::fs::write(
        canary_dir.join("canary.bundle"),
        encode_manifest_bundle(&manifests),
    )?;
    Ok(())
}

/// Writes an executable shell script at `dir.join(name)` and returns its path.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `name` - Test `&str` name argument.
/// * `body` - Test `&str` body argument.
///
/// # Errors
///
/// Returns `CoblangError` if `write`, `mark_exec_permissions` or a downstream fallible operation fails.
pub(crate) fn write_exec_script(dir: &Path, name: &str, body: &str) -> Result<PathBuf> {
    let path = dir.join(name);
    std::fs::write(&path, body)?;
    mark_exec_permissions(&path)?;
    Ok(path)
}

/// Builds synthetic `UNIMPL`, standalone `./a.out`, and `via_cobcrun` manifests for `CoblangCompiled` testing.
fn build_compiled_backend_manifests() -> (TestManifest, TestManifest, TestManifest) {
    let unimpl_m = simple_canary(
        "comp/unimpl",
        "UNIMPL",
        None,
        Vec::new(),
        None,
        vec![TestStep::CompileCobol(base_cobol_spec(
            CompilationMode::SyntaxOnly,
            "prog.cob",
            "a.o",
        ))],
    );
    let exe_m = simple_canary(
        "comp/exe",
        "STANDALONE",
        None,
        Vec::new(),
        None,
        vec![
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::BuildExecutable,
                "prog.cob",
                "a.out",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("./a.out"),
                via_cobcrun: false,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Exact(String::from("EXE_OK")),
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms: 60_000,
            }),
        ],
    );
    let mod_m = simple_canary(
        "comp/mod",
        "OK",
        None,
        Vec::new(),
        None,
        vec![
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::CompileModule,
                "prog.cob",
                "MOD.so",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("MOD"),
                via_cobcrun: true,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Exact(String::from("MOD_OK")),
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms: 60_000,
            }),
        ],
    );
    (unimpl_m, exe_m, mod_m)
}

/// Exercises `CompilerBackend::CoblangCompiled` across compile, standalone `./a.out`, and `via_cobcrun` module execution.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn coblang_compiled_backend_coverage() -> Result<()> {
    assert_eq!(coblang_test_runner::runner_smoke_check()?, 78);
    let tmp = std::env::temp_dir().join(format!("coblang-comp-be-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;

    let mock_comp = write_exec_script(
        &tmp,
        "mock_coblang.sh",
        "#!/bin/sh\u{000a}BODY=\"\"; if [ -f prog.cob ]; then while IFS= read -r _ln || [ -n \"$_ln\" ]; do BODY=\"$BODY $_ln\"; done < prog.cob; fi\u{000a}case \"$BODY\" in *UNIMPL*) exit 78 ;; *STANDALONE*) printf '#!/bin/sh\\nprintf \"EXE_OK\"\\nexit 0\\n' > a.out; chmod +x a.out ;; esac\u{000a}exit 0\u{000a}",
    )?;
    let mock_cobcrun_78 = write_exec_script(
        &tmp,
        "mock_cobcrun_78.sh",
        "#!/bin/sh\u{000a}echo unimpl >&2; exit 78\u{000a}",
    )?;
    let mock_cobcrun_0 = write_exec_script(
        &tmp,
        "mock_cobcrun_0.sh",
        "#!/bin/sh\u{000a}printf 'MOD_OK'\u{000a}exit 0\u{000a}",
    )?;
    let mock_cobcrun_1 =
        write_exec_script(&tmp, "mock_cobcrun_1.sh", "#!/bin/sh\u{000a}exit 1\u{000a}")?;

    let (unimpl_m, exe_m, mod_m) = build_compiled_backend_manifests();

    let mk_cfg = |cobcrun_bin| RunnerConfig {
        backend: CompilerBackend::CoblangCompiled {
            compiler_bin: mock_comp.clone(),
            cobcrun_bin,
            compile_timeout_ms: 60_000,
        },
        sandbox_root: tmp.clone(),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };
    let cfg_78 = mk_cfg(mock_cobcrun_78);
    assert_eq!(
        execute_single_test(&unimpl_m, &cfg_78, 0)?.outcome,
        TestOutcome::XFail
    );
    assert_eq!(
        execute_single_test(&mod_m, &cfg_78, 1)?.outcome,
        TestOutcome::XFail
    );

    let cfg_0 = mk_cfg(mock_cobcrun_0);
    assert_eq!(
        execute_single_test(&exe_m, &cfg_0, 2)?.outcome,
        TestOutcome::Pass
    );
    assert_eq!(
        execute_single_test(&mod_m, &cfg_0, 3)?.outcome,
        TestOutcome::Pass
    );

    let cfg_1 = mk_cfg(mock_cobcrun_1);
    assert_eq!(
        execute_single_test(&mod_m, &cfg_1, 4)?.outcome,
        TestOutcome::XFail
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Exercises `read_optional_pipe_bounded` truncation and `InProcessCompiler` `XFail` paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn inprocess_backend_missing_bin_and_bounded_pipe_coverage() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-inproc-be-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;

    // Exercise `read_optional_pipe_bounded` truncation and draining when output exceeds `max_bytes`.
    let (capped, truncated) =
        coblang_test_runner::process::read_optional_pipe_bounded(Some(&b"0123456789ABCDEF"[..]), 4);
    assert!(truncated);
    assert_eq!(capped, b"0123");
    assert_eq!(
        coblang_test_runner::process::read_optional_pipe_bounded::<&[u8]>(None, 4),
        (Vec::new(), false)
    );
    assert!(
        compile_c_companion(
            &CompileCSpec {
                sources: vec![String::from("missing.c")],
                output: String::from("missing.o"),
                shared: false,
            },
            &tmp,
            Path::new("/nonexistent/coblang_missing_cc"),
            1_000,
            "comp/missing_cc",
        )
        .is_err()
    );

    // Exercise `InProcessCompiler` soft assertion mismatch -> `XFail` and missing target binary in `RunBinary`.
    let inproc_cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCompiler,
        sandbox_root: tmp.clone(),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };
    let missing_bin_m = simple_canary(
        "comp/missing_bin",
        "       IDENTIFICATION DIVISION.\u{000a}       PROGRAM-ID. MB.\u{000a}",
        None,
        Vec::new(),
        None,
        vec![
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::SyntaxOnly,
                "prog.cob",
                "mb.o",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("./does_not_exist"),
                via_cobcrun: false,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Ignore,
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms: 1_000,
            }),
        ],
    );
    assert_eq!(
        execute_single_test(&missing_bin_m, &inproc_cfg, 3)?.outcome,
        TestOutcome::XFail
    );
    let xfail_annot_m = simple_canary(
        "comp/xfail_annot",
        "       IDENTIFICATION DIVISION.\u{000a}       PROGRAM-ID. XF.\u{000a}       PROCEDURE DIVISION.\u{000a}       P1.\u{000a}           BOGUSVERB X.\u{000a}",
        Some("known"),
        Vec::new(),
        None,
        vec![TestStep::CompileCobol(base_cobol_spec(
            CompilationMode::SyntaxOnly,
            "prog.cob",
            "xf.o",
        ))],
    );
    assert_eq!(
        execute_single_test(&xfail_annot_m, &inproc_cfg, 4)?.outcome,
        TestOutcome::XFail
    );

    let cobcrun_inproc_m = simple_canary(
        "comp/inproc_cobcrun",
        "       IDENTIFICATION DIVISION.\u{000a}       PROGRAM-ID. IC.\u{000a}       PROCEDURE DIVISION.\u{000a}           STOP RUN.\u{000a}",
        None,
        Vec::new(),
        None,
        vec![TestStep::RunBinary(RunBinarySpec {
            target: String::from("NO_SUCH_MOD"),
            via_cobcrun: true,
            args: Vec::new(),
            stdin: Vec::new(),
            env: Vec::new(),
            expected_exit_code: 0,
            stdout: OutputMatcher::Ignore,
            stderr: OutputMatcher::Ignore,
            expected_files: Vec::new(),
            timeout_ms: 2_000,
        })],
    );
    let _ignored = execute_single_test(&cobcrun_inproc_m, &inproc_cfg, 5);

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}
