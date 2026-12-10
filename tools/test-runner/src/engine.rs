//! Parallel sandbox test execution engine supporting scaffold and external oracle backends.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use coblang_common::{
    CompilationMode, CompileCobolSpec, Dialect, DriverFlavor, FeatureTag, OptimizationLevel,
    OutputMatcher, Result, RunBinarySpec, SourceFormat, SuiteId, TestManifest, TestOutcome,
    TestStep, TextEncoding,
};
use coblang_scaffold_driver::{
    EXIT_UNIMPLEMENTED, execute_cobcrun, execute_compiler_driver, execute_driver,
};

use crate::capabilities::HostCapabilities;
use crate::matcher::{
    DiagnosticMessagePolicy, ExcessErrorPolicy, verify_compile_diagnostics, verify_output,
};
use crate::process::{CommandSpec, ProcessOutput, compile_c_companion, run_command_with_timeout};

/// Policy controlling temporary sandbox cleanup after test execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxRetention {
    /// Remove the per-test temporary sandbox directory unconditionally after classification.
    CleanAlways,
    /// Retain the per-test sandbox directory on disk when the test ends in [`TestOutcome::Fail`].
    PreserveOnFailure,
}

/// Compiler backend used to execute COBOL compilation and `cobcrun` steps.
#[derive(Debug, Clone)]
pub enum CompilerBackend {
    /// Fast in-process zero-compiler dry-run scaffold driver (`execute_driver`).
    InProcessScaffold,
    /// In-process incremental `coblang` compiler pipeline (`execute_compiler_driver`).
    InProcessCompiler,
    /// Out-of-process compiled `coblang` + `cobcrun-shim` binaries supporting incremental `XFAIL`s (`78`).
    CoblangCompiled {
        /// Path to the compiled `coblang` binary.
        compiler_bin: PathBuf,
        /// Path to the compiled `cobcrun` / `cobcrun-shim` binary.
        cobcrun_bin: PathBuf,
        /// Timeout in milliseconds per compiler invocation.
        compile_timeout_ms: u64,
    },
    /// External compiler executable (`coblang`, `cobc`, `gcobol`, or canary mock compiler).
    External {
        /// Path to the COBOL compiler binary.
        compiler_bin: PathBuf,
        /// Optional path to `cobcrun` binary for dynamic module steps.
        cobcrun_bin: Option<PathBuf>,
        /// CLI flag convention spoken by `compiler_bin`.
        flavor: DriverFlavor,
        /// Policy governing whether `ExpectedDiagnostic::message_pattern` regexes must match verbatim.
        diagnostic_policy: DiagnosticMessagePolicy,
        /// Timeout in milliseconds per compiler invocation.
        compile_timeout_ms: u64,
    },
}

/// Configuration controlling sandbox creation, parallelism, capabilities, and backend selection.
#[derive(Debug, Clone)]
pub struct RunnerConfig {
    /// Selected COBOL compiler backend.
    pub backend: CompilerBackend,
    /// Root directory under which per-test temporary sandboxes are created.
    pub sandbox_root: PathBuf,
    /// Sandbox directory cleanup policy after test completion.
    pub sandbox_retention: SandboxRetention,
    /// Host C compiler path/name used for [`TestStep::CompileC`] steps.
    pub c_compiler: PathBuf,
    /// Host/target capability set used to evaluate `required_capabilities`.
    pub capabilities: HostCapabilities,
    /// Number of parallel worker threads (`1` runs sequentially).
    pub jobs: usize,
}

/// Final execution result record for a single [`TestManifest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestExecutionRecord {
    /// Canonical test identifier.
    pub id: String,
    /// Suite namespace.
    pub suite: SuiteId,
    /// Final classified [`TestOutcome`].
    pub outcome: TestOutcome,
    /// Human-readable explanation when `outcome != Pass`.
    pub detail: String,
    /// Copy of taxonomy tags from the manifest for summary aggregation.
    pub feature_tags: Vec<FeatureTag>,
}

/// Internal outcome of running all pipeline steps prior to `XFAIL` classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawStepDisposition {
    /// All compile and runtime steps satisfied their assertions.
    Passed,
    /// Step signaled GNU Autotest runtime skip (`exit 77`).
    Skipped(String),
    /// Driver returned deterministic `EXIT_UNIMPLEMENTED` (`78`).
    Unimplemented(String),
    /// Normal compile or runtime assertion mismatch (eligible for `XFAIL` if marked).
    AssertionFailed(String),
    /// Hard failure (signal crash or timeout) that MUST always report `FAIL` even if marked `XFAIL`.
    HardCrashOrTimeout(String),
}

/// Hard upper bound on concurrent runner worker threads to prevent host memory exhaustion.
pub const MAX_RUNNER_JOBS: usize = 16;

/// Executes a slice of [`TestManifest`] items across `config.jobs` parallel worker threads.
///
/// # Arguments
///
/// * `manifests` - Slice of test manifests to execute.
/// * `config` - Runner configuration.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if sandbox directory setup or subprocess spawning fails.
pub fn execute_suite_parallel(
    manifests: &[TestManifest],
    config: &RunnerConfig,
) -> Result<Vec<TestExecutionRecord>> {
    std::fs::create_dir_all(&config.sandbox_root)?;
    if manifests.is_empty() {
        return Ok(Vec::new());
    }

    let worker_count = config.jobs.clamp(1, MAX_RUNNER_JOBS).min(manifests.len());
    let next_idx = AtomicUsize::new(0);
    let mut buckets: Vec<Vec<(usize, Result<TestExecutionRecord>)>> =
        (0..worker_count).map(|_| Vec::new()).collect();

    std::thread::scope(|scope| {
        for bucket in &mut buckets {
            let idx_ref = &next_idx;
            let _ = std::thread::Builder::new()
                .stack_size(32 * 1024 * 1024)
                .spawn_scoped(scope, move || {
                    let mut i = idx_ref.fetch_add(1, Ordering::Relaxed);
                    while let Some(manifest) = manifests.get(i) {
                        bucket.push((i, execute_single_test(manifest, config, i)));
                        i = idx_ref.fetch_add(1, Ordering::Relaxed);
                    }
                });
        }
    });

    let mut indexed = Vec::with_capacity(manifests.len());
    for bucket in buckets {
        for (idx, res) in bucket {
            indexed.push((idx, res?));
        }
    }
    indexed.sort_by_key(|(idx, _)| *idx);
    Ok(indexed.into_iter().map(|(_, rec)| rec).collect())
}

/// Executes a single [`TestManifest`] inside its own isolated sandbox directory.
///
/// # Arguments
///
/// * `manifest` - Declarative test manifest to execute.
/// * `config` - Runner configuration.
/// * `slot` - Unique numeric index disambiguating sandbox folder names.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if filesystem sandbox operations or process spawning fail.
pub fn execute_single_test(
    manifest: &TestManifest,
    config: &RunnerConfig,
    slot: usize,
) -> Result<TestExecutionRecord> {
    execute_single_test_with_at_cache(manifest, config, slot, None)
}

/// Executes a single [`TestManifest`] inside its own isolated sandbox directory with an optional `.at` cache root override.
///
/// # Arguments
///
/// * `manifest` - Declarative test manifest to execute.
/// * `config` - Runner configuration.
/// * `slot` - Unique numeric index disambiguating sandbox folder names.
/// * `at_cache_override` - Optional explicit `.upstream-cache/gnucobol` directory for testing.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if filesystem sandbox operations or process spawning fail.
pub fn execute_single_test_with_at_cache(
    manifest: &TestManifest,
    config: &RunnerConfig,
    slot: usize,
    at_cache_override: Option<&Path>,
) -> Result<TestExecutionRecord> {
    if let Some(reason) = &manifest.skip_reason {
        return Ok(TestExecutionRecord {
            id: manifest.id.clone(),
            suite: manifest.suite,
            outcome: TestOutcome::Skip,
            detail: reason.clone(),
            feature_tags: manifest.feature_tags.clone(),
        });
    }
    if let Some(missing) = config
        .capabilities
        .first_missing(&manifest.required_capabilities)
    {
        return Ok(TestExecutionRecord {
            id: manifest.id.clone(),
            suite: manifest.suite,
            outcome: TestOutcome::Skip,
            detail: format!("missing capability `{}`", missing.to_token()),
            feature_tags: manifest.feature_tags.clone(),
        });
    }

    let safe_name: String = manifest
        .id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let sandbox = config
        .sandbox_root
        .join(format!("sbx-{}-{slot}-{safe_name}", std::process::id()));
    if sandbox.exists() {
        std::fs::remove_dir_all(&sandbox)?;
    }
    std::fs::create_dir_all(&sandbox)?;

    let (outcome, detail) = match crate::shell_driver::try_execute_shell_driver(
        manifest,
        config,
        &sandbox,
        at_cache_override,
    )? {
        crate::shell_driver::ShellDriverOutcome::Skipped(reason) => (TestOutcome::Skip, reason),
        crate::shell_driver::ShellDriverOutcome::Completed(disp) => {
            classify_disposition(disp, manifest.xfail_reason.as_deref(), &config.backend)
        }
        crate::shell_driver::ShellDriverOutcome::NotApplicable => {
            let disposition = run_torture_iterations(manifest, config, &sandbox)?;
            classify_disposition(
                disposition,
                manifest.xfail_reason.as_deref(),
                &config.backend,
            )
        }
    };

    if !(outcome == TestOutcome::Fail
        && config.sandbox_retention == SandboxRetention::PreserveOnFailure)
    {
        let _ = std::fs::remove_dir_all(&sandbox);
    }

    Ok(TestExecutionRecord {
        id: manifest.id.clone(),
        suite: manifest.suite,
        outcome,
        detail,
        feature_tags: manifest.feature_tags.clone(),
    })
}

/// Maps [`RawStepDisposition`], optional `xfail_reason`, and [`CompilerBackend`] to final `(TestOutcome, detail)`.
///
/// # Arguments
///
/// * `disp` - Raw pipeline execution disposition.
/// * `xfail_reason` - Static `XFAIL` annotation on the test manifest, if present.
/// * `backend` - Active [`CompilerBackend`] (`InProcessCompiler` / `CoblangCompiled` use incremental baseline ratcheting).
#[must_use]
fn classify_disposition(
    disp: RawStepDisposition,
    xfail_reason: Option<&str>,
    backend: &CompilerBackend,
) -> (TestOutcome, String) {
    let incremental = matches!(
        backend,
        CompilerBackend::InProcessCompiler | CompilerBackend::CoblangCompiled { .. }
    );
    match disp {
        RawStepDisposition::HardCrashOrTimeout(msg) => (TestOutcome::Fail, msg),
        RawStepDisposition::Skipped(msg) => (TestOutcome::Skip, msg),
        RawStepDisposition::Unimplemented(msg) => (TestOutcome::XFail, msg),
        RawStepDisposition::Passed => {
            if incremental {
                (TestOutcome::Pass, String::new())
            } else if let Some(reason) = xfail_reason {
                (TestOutcome::XPass, format!("unexpected pass ({reason})"))
            } else {
                (TestOutcome::Pass, String::new())
            }
        }
        RawStepDisposition::AssertionFailed(msg) => {
            if let Some(reason) = xfail_reason {
                (TestOutcome::XFail, format!("{reason}: {msg}"))
            } else if incremental {
                (TestOutcome::XFail, msg)
            } else {
                (TestOutcome::Fail, msg)
            }
        }
    }
}

/// Runs the manifest's step pipeline across all configured torture optimization levels.
///
/// # Arguments
///
/// * `manifest` - Test manifest to execute.
/// * `config` - Runner configuration.
/// * `sandbox` - Isolated sandbox directory.
///
/// # Errors
///
/// Propagates I/O, regex, or spawn errors.
fn run_torture_iterations(
    manifest: &TestManifest,
    config: &RunnerConfig,
    sandbox: &Path,
) -> Result<RawStepDisposition> {
    let levels: Vec<Option<OptimizationLevel>> = if manifest.torture_optimizations.is_empty() {
        vec![None]
    } else {
        manifest
            .torture_optimizations
            .iter()
            .copied()
            .map(Some)
            .collect()
    };

    for opt_override in levels {
        materialize_files(&manifest.files, sandbox)?;
        for step in &manifest.steps {
            let disp = execute_step(step, opt_override, manifest, config, sandbox)?;
            if disp != RawStepDisposition::Passed {
                return Ok(disp);
            }
        }
    }
    Ok(RawStepDisposition::Passed)
}

/// Writes workspace files into `sandbox`, creating parent subdirectories as needed.
///
/// # Arguments
///
/// * `files` - Slice of workspace files to materialize.
/// * `sandbox` - Sandbox root directory.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::Io`] if writing fails.
fn materialize_files(files: &[coblang_common::WorkspaceFile], sandbox: &Path) -> Result<()> {
    for wf in files {
        if let Some((dir, _)) = wf.relative_path.rsplit_once('/') {
            std::fs::create_dir_all(sandbox.join(dir))?;
        }
        std::fs::write(sandbox.join(&wf.relative_path), &wf.contents)?;
    }
    Ok(())
}

/// Executes a single [`TestStep`] inside `sandbox`.
///
/// # Arguments
///
/// * `step` - Step to run.
/// * `opt_override` - Torture optimization override, if active.
/// * `manifest` - Owning test manifest.
/// * `config` - Runner configuration.
/// * `sandbox` - Sandbox root directory.
///
/// # Errors
///
/// Propagates I/O, regex, or spawn errors.
fn execute_step(
    step: &TestStep,
    opt_override: Option<OptimizationLevel>,
    manifest: &TestManifest,
    config: &RunnerConfig,
    sandbox: &Path,
) -> Result<RawStepDisposition> {
    match step {
        TestStep::WriteFile(wf) => {
            materialize_files(core::slice::from_ref(wf), sandbox)?;
            Ok(RawStepDisposition::Passed)
        }
        TestStep::CompileC(cc) => {
            if let Some(err) =
                compile_c_companion(cc, sandbox, &config.c_compiler, 15_000, &manifest.id)?
            {
                return Ok(RawStepDisposition::AssertionFailed(err));
            }
            Ok(RawStepDisposition::Passed)
        }
        TestStep::CompileCobol(cb) => {
            execute_cobol_compile(cb, opt_override, &manifest.id, &config.backend, sandbox)
        }
        TestStep::RunBinary(rb) => execute_run_binary(
            rb,
            &manifest.id,
            &config.backend,
            sandbox,
            manifest
                .required_capabilities
                .contains(&coblang_common::Capability::CursesPty),
        ),
    }
}

/// Invokes the COBOL compiler backend and checks exit status and diagnostics.
///
/// # Arguments
///
/// * `spec` - COBOL compilation specification.
/// * `opt_override` - Optional torture optimization level override.
/// * `test_id` - Test identifier.
/// * `backend` - Selected compiler backend.
/// * `sandbox` - Sandbox directory.
///
/// # Errors
///
/// Propagates regex or subprocess launch errors.
fn execute_cobol_compile(
    spec: &CompileCobolSpec,
    opt_override: Option<OptimizationLevel>,
    test_id: &str,
    backend: &CompilerBackend,
    sandbox: &Path,
) -> Result<RawStepDisposition> {
    let opt = opt_override.unwrap_or(spec.optimization);
    match backend {
        CompilerBackend::InProcessScaffold => {
            let args = build_driver_cli_args(DriverFlavor::Coblang, spec, opt);
            let mut out = Vec::new();
            let mut err = Vec::new();
            let code = execute_driver(DriverFlavor::Coblang, &args, sandbox, &mut out, &mut err);
            if code == EXIT_UNIMPLEMENTED {
                return Ok(RawStepDisposition::Unimplemented(
                    String::from_utf8_lossy(&err).trim().to_string(),
                ));
            }
            Ok(RawStepDisposition::AssertionFailed(format!(
                "scaffold driver returned exit {code}: {}",
                String::from_utf8_lossy(&err).trim()
            )))
        }
        CompilerBackend::InProcessCompiler => {
            let flavor = if test_id.starts_with("gcobol/") {
                DriverFlavor::Gcobol
            } else {
                DriverFlavor::Coblang
            };
            let args = build_driver_cli_args(flavor, spec, opt);
            let mut out = Vec::new();
            let mut err = Vec::new();
            let code =
                execute_compiler_driver(flavor, &args, &spec.env, sandbox, &mut out, &mut err);
            let proc_out = ProcessOutput {
                exit_code: Some(i32::from(code)),
                signal: None,
                timed_out: false,
                stdout: out,
                stderr: err,
            };
            evaluate_external_compile(
                spec,
                &proc_out,
                DiagnosticMessagePolicy::IgnoreMessagePattern,
            )
        }
        CompilerBackend::CoblangCompiled {
            compiler_bin,
            compile_timeout_ms,
            ..
        } => {
            let args = build_driver_cli_args(DriverFlavor::Coblang, spec, opt);
            let proc_out = run_command_with_timeout(
                &CommandSpec {
                    program: compiler_bin,
                    args: &args,
                    cwd: sandbox,
                    env: &spec.env,
                    stdin_bytes: &[],
                    timeout_ms: *compile_timeout_ms,
                    use_pty: false,
                },
                test_id,
            )?;
            evaluate_external_compile(
                spec,
                &proc_out,
                DiagnosticMessagePolicy::IgnoreMessagePattern,
            )
        }
        CompilerBackend::External {
            compiler_bin,
            flavor,
            diagnostic_policy,
            compile_timeout_ms,
            ..
        } => {
            let args = build_driver_cli_args(*flavor, spec, opt);
            let proc_out = run_command_with_timeout(
                &CommandSpec {
                    program: compiler_bin,
                    args: &args,
                    cwd: sandbox,
                    env: &spec.env,
                    stdin_bytes: &[],
                    timeout_ms: *compile_timeout_ms,
                    use_pty: false,
                },
                test_id,
            )?;
            evaluate_external_compile(spec, &proc_out, *diagnostic_policy)
        }
    }
}

/// Evaluates [`ProcessOutput`] from an external COBOL compiler against [`CompileCobolSpec`].
///
/// # Arguments
///
/// * `spec` - Expected compilation outcome and diagnostics.
/// * `proc_out` - Captured compiler process output.
/// * `diagnostic_policy` - Policy governing diagnostic message regex enforcement.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::InvalidRegex`] if any diagnostic regex is malformed.
fn evaluate_external_compile(
    spec: &CompileCobolSpec,
    proc_out: &ProcessOutput,
    diagnostic_policy: DiagnosticMessagePolicy,
) -> Result<RawStepDisposition> {
    if proc_out.timed_out {
        return Ok(RawStepDisposition::HardCrashOrTimeout(String::from(
            "compiler timed out",
        )));
    }
    if let Some(sig) = proc_out.signal {
        return Ok(RawStepDisposition::HardCrashOrTimeout(format!(
            "compiler crashed with signal {sig}"
        )));
    }
    if proc_out.exit_code == Some(i32::from(EXIT_UNIMPLEMENTED)) {
        return Ok(RawStepDisposition::Unimplemented(
            String::from_utf8_lossy(&proc_out.stderr).trim().to_string(),
        ));
    }

    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&proc_out.stdout),
        String::from_utf8_lossy(&proc_out.stderr)
    );
    if let Some(diag_err) = verify_compile_diagnostics(
        &combined,
        &spec.expected_diagnostics,
        &spec.bogus_patterns,
        &spec.prune_patterns,
        ExcessErrorPolicy::from_allow_flag(spec.allow_excess_errors),
        diagnostic_policy,
    )? {
        return Ok(RawStepDisposition::AssertionFailed(diag_err));
    }

    let succeeded = proc_out.exit_code == Some(0);
    if succeeded != spec.expected_success {
        return Ok(RawStepDisposition::AssertionFailed(format!(
            "expected compile success={}, got exit {:?}: {}",
            spec.expected_success,
            proc_out.exit_code,
            combined.trim()
        )));
    }
    Ok(RawStepDisposition::Passed)
}

/// Translates a [`CompileCobolSpec`] into concrete CLI flags for the target [`DriverFlavor`].
///
/// # Arguments
///
/// * `flavor` - Target compiler CLI flavor (`Coblang`, `Cobc`, or `Gcobol`).
/// * `spec` - Compilation specification.
/// * `opt` - Effective optimization level.
#[must_use]
pub fn build_driver_cli_args(
    flavor: DriverFlavor,
    spec: &CompileCobolSpec,
    opt: OptimizationLevel,
) -> Vec<String> {
    let mut args = Vec::new();
    match spec.mode {
        CompilationMode::PreprocessOnly => args.push(String::from("-E")),
        CompilationMode::SyntaxOnly => args.push(String::from("-fsyntax-only")),
        CompilationMode::EmitAssembly => args.push(String::from("-S")),
        CompilationMode::EmitLlvmIr => args.push(String::from("-emit-llvm")),
        CompilationMode::CompileObject => args.push(String::from("-c")),
        CompilationMode::CompileModule => {
            let flag = if flavor == DriverFlavor::Gcobol {
                "-shared"
            } else {
                "-m"
            };
            args.push(String::from(flag));
        }
        CompilationMode::BuildExecutable => {
            if flavor != DriverFlavor::Gcobol {
                args.push(String::from("-x"));
            }
        }
    }

    match spec.format {
        SourceFormat::Auto => {}
        SourceFormat::Fixed => {
            let flag = if flavor == DriverFlavor::Gcobol {
                "-ffixed-form"
            } else {
                "-fixed"
            };
            args.push(String::from(flag));
        }
        SourceFormat::Free => {
            let flag = if flavor == DriverFlavor::Gcobol {
                "-ffree-form"
            } else {
                "-free"
            };
            args.push(String::from(flag));
        }
    }

    append_dialect_and_encoding_args(&mut args, flavor, spec.dialect, &spec.encoding);
    args.push(String::from(opt.as_flag()));

    for dir in &spec.include_dirs {
        args.push(String::from("-I"));
        args.push(dir.clone());
    }
    for ext in &spec.copy_exts {
        let flag = if flavor == DriverFlavor::Gcobol {
            "-copyext"
        } else {
            "-ext"
        };
        args.push(String::from(flag));
        args.push(ext.clone());
    }
    for dir in &spec.library_dirs {
        args.push(String::from("-L"));
        args.push(dir.clone());
    }
    for lib in &spec.libraries {
        args.push(String::from("-l"));
        args.push(lib.clone());
    }
    args.extend(spec.raw_flags.iter().cloned());
    if !spec.output.is_empty() {
        args.push(String::from("-o"));
        args.push(spec.output.clone());
    }
    args.extend(spec.sources.iter().cloned());
    args
}

/// Appends dialect and character-encoding flags appropriate for `flavor`.
///
/// # Arguments
///
/// * `args` - Argument vector being constructed.
/// * `flavor` - Target compiler CLI flavor.
/// * `dialect` - Requested COBOL dialect.
/// * `encoding` - Requested text encoding.
fn append_dialect_and_encoding_args(
    args: &mut Vec<String>,
    flavor: DriverFlavor,
    dialect: Dialect,
    encoding: &TextEncoding,
) {
    if dialect != Dialect::Default {
        if flavor == DriverFlavor::Gcobol {
            let gcob_name = match dialect {
                Dialect::Ibm => Some("ibm"),
                Dialect::MicroFocus => Some("mf"),
                Dialect::Gnu => Some("gnu"),
                Dialect::Cobol2023 => Some("iso"),
                _ => None,
            };
            if let Some(d) = gcob_name {
                args.push(String::from("-dialect"));
                args.push(String::from(d));
            }
        } else if flavor == DriverFlavor::Cobc && dialect == Dialect::Gnu {
            args.push(String::from("-std=default"));
        } else {
            args.push(format!("-std={}", dialect.as_str()));
        }
    }
    match encoding {
        TextEncoding::Ascii => {}
        TextEncoding::Ebcdic => args.push(String::from("-finternal-ebcdic")),
        TextEncoding::Codepage(cp) => args.push(format!("-fexec-charset={cp}")),
    }
}

/// Executes a [`RunBinarySpec`] step and verifies exit code, stdout, stderr, and output files.
///
/// # Arguments
///
/// * `spec` - Runtime execution specification.
/// * `test_id` - Test identifier.
/// * `backend` - Active compiler backend (providing `cobcrun` when `via_cobcrun` is `true`).
/// * `sandbox` - Sandbox directory.
/// * `use_pty` - Whether to attach child `stdin`/`stdout` to a POSIX PTY (`Capability::CursesPty`).
///
/// # Errors
///
/// Propagates subprocess or regex errors.
fn execute_run_binary(
    spec: &RunBinarySpec,
    test_id: &str,
    backend: &CompilerBackend,
    sandbox: &Path,
    use_pty: bool,
) -> Result<RawStepDisposition> {
    if spec.via_cobcrun && matches!(backend, CompilerBackend::InProcessScaffold) {
        let mut cr_args = vec![spec.target.clone()];
        cr_args.extend(spec.args.iter().cloned());
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = execute_cobcrun(&cr_args, None, &mut out, &mut err);
        return Ok(RawStepDisposition::Unimplemented(format!(
            "cobcrun exit {code}: {}",
            String::from_utf8_lossy(&err).trim()
        )));
    }

    let (program, raw_full_args) = resolve_run_command(spec, backend, sandbox);
    let (full_args, stdout_redir, stderr_redir) = extract_shell_redirections(&raw_full_args);
    if !spec.via_cobcrun && !program.is_file() {
        return Ok(RawStepDisposition::AssertionFailed(format!(
            "target binary `{}` was not created",
            spec.target
        )));
    }
    let eff_timeout_ms = if spec.timeout_ms >= 10_000 {
        spec.timeout_ms.max(30_000)
    } else {
        spec.timeout_ms
    };
    #[cfg(windows)]
    let win_env = build_windows_run_env(sandbox, &spec.env);
    #[cfg(windows)]
    let eff_env: &[(String, String)] = &win_env;
    #[cfg(not(windows))]
    let eff_env: &[(String, String)] = &spec.env;

    let proc_out = run_command_with_timeout(
        &CommandSpec {
            program: &program,
            args: &full_args,
            cwd: sandbox,
            env: eff_env,
            stdin_bytes: &spec.stdin,
            timeout_ms: eff_timeout_ms,
            use_pty,
        },
        test_id,
    )?;

    if proc_out.timed_out {
        return Ok(RawStepDisposition::HardCrashOrTimeout(format!(
            "program timed out after {eff_timeout_ms}ms"
        )));
    }
    if let Some(sig) = proc_out.signal {
        return Ok(RawStepDisposition::HardCrashOrTimeout(format!(
            "program crashed with signal {sig}"
        )));
    }
    evaluate_run_binary_output(
        spec,
        backend,
        sandbox,
        &proc_out,
        stdout_redir.as_deref(),
        stderr_redir.as_deref(),
    )
}

/// Evaluates exit status, Autotest `77` skip, redirections, stream matchers, and expected files for a finished [`RunBinarySpec`].
///
/// # Arguments
///
/// * `spec` - Runtime execution specification.
/// * `backend` - Active [`CompilerBackend`].
/// * `sandbox` - Sandbox directory.
/// * `proc_out` - Completed subprocess output.
/// * `stdout_redir` - Optional sandbox-relative stdout redirection target.
/// * `stderr_redir` - Optional sandbox-relative stderr redirection target.
///
/// # Errors
///
/// Propagates redirection write or regex compilation errors.
fn evaluate_run_binary_output(
    spec: &RunBinarySpec,
    backend: &CompilerBackend,
    sandbox: &Path,
    proc_out: &ProcessOutput,
    stdout_redir: Option<&str>,
    stderr_redir: Option<&str>,
) -> Result<RawStepDisposition> {
    if let Some(out_rel) = stdout_redir {
        std::fs::write(sandbox.join(out_rel), &proc_out.stdout)?;
    }
    if let Some(err_rel) = stderr_redir {
        std::fs::write(sandbox.join(err_rel), &proc_out.stderr)?;
    }
    if spec.via_cobcrun
        && matches!(
            backend,
            CompilerBackend::CoblangCompiled { .. } | CompilerBackend::InProcessCompiler
        )
        && proc_out.exit_code == Some(i32::from(EXIT_UNIMPLEMENTED))
    {
        return Ok(RawStepDisposition::Unimplemented(
            String::from_utf8_lossy(&proc_out.stderr).trim().to_string(),
        ));
    }
    if spec.expected_exit_code != 77 && proc_out.exit_code == Some(77) {
        return Ok(RawStepDisposition::Skipped(String::from(
            "Autotest runtime skip (exit 77)",
        )));
    }
    if proc_out.exit_code != Some(spec.expected_exit_code) {
        return Ok(RawStepDisposition::AssertionFailed(format!(
            "expected exit code {}, got {:?}",
            spec.expected_exit_code, proc_out.exit_code
        )));
    }
    let eff_stdout: &[u8] = if stdout_redir.is_some() {
        &[]
    } else {
        &proc_out.stdout
    };
    let eff_stderr: &[u8] = if stderr_redir.is_some() {
        &[]
    } else {
        &proc_out.stderr
    };
    if let Some(mismatch) = verify_output(&spec.stdout, eff_stdout)? {
        return Ok(RawStepDisposition::AssertionFailed(format!(
            "stdout: {mismatch}"
        )));
    }
    if let Some(mismatch) = verify_output(&spec.stderr, eff_stderr)? {
        return Ok(RawStepDisposition::AssertionFailed(format!(
            "stderr: {mismatch}"
        )));
    }
    verify_expected_files(&spec.expected_files, sandbox)
}

/// Builds the Windows runtime environment prepending `sandbox` and `coblang_rt` to `PATH`.
///
/// # Arguments
///
/// * `sandbox` - Sandbox directory containing compiled `.dll`/`.exe` artifacts.
/// * `spec_env` - Explicit environment overrides from [`RunBinarySpec`].
#[cfg(windows)]
#[must_use]
fn build_windows_run_env(sandbox: &Path, spec_env: &[(String, String)]) -> Vec<(String, String)> {
    let rt_dir = crate::shell_driver::detect_workspace_runtime_lib_dir();
    let ambient_path = std::env::var("PATH").ok();
    build_windows_run_env_from(
        sandbox,
        rt_dir.as_deref(),
        ambient_path.as_deref(),
        spec_env,
    )
}

/// Pure helper merging `sandbox`, `rt_dir`, any `PATH` overrides in `spec_env`, and `ambient_path`
/// into a semicolon-delimited Windows `PATH` without letting `spec_env` clobber `rt_dir`.
///
/// # Arguments
///
/// * `sandbox` - Sandbox directory containing compiled `.dll`/`.exe` artifacts.
/// * `rt_dir` - Optional directory containing `coblang_rt.dll`.
/// * `ambient_path` - Optional ambient `PATH` value.
/// * `spec_env` - Explicit environment overrides from [`RunBinarySpec`].
#[must_use]
pub fn build_windows_run_env_from(
    sandbox: &Path,
    rt_dir: Option<&Path>,
    ambient_path: Option<&str>,
    spec_env: &[(String, String)],
) -> Vec<(String, String)> {
    let mut parts = vec![sandbox.display().to_string()];
    parts.extend(rt_dir.map(|d| d.display().to_string()));
    let mut merged = Vec::with_capacity(spec_env.len() + 1);
    for (k, v) in spec_env {
        if k.eq_ignore_ascii_case("PATH") {
            parts.push(v.clone());
        } else {
            merged.push((k.clone(), v.clone()));
        }
    }
    parts.extend(ambient_path.map(String::from));
    merged.insert(0, (String::from("PATH"), parts.join(";")));
    merged
}

/// Strips shell stdout/stderr redirection tokens (`>file`, `1>file`, `2>file`, or split `[">", "file"]`)
/// from `args`, returning `(filtered_args, stdout_target, stderr_target)`.
///
/// # Arguments
///
/// * `args` - Raw argument list from [`RunBinarySpec`].
#[must_use]
fn extract_shell_redirections(args: &[String]) -> (Vec<String>, Option<String>, Option<String>) {
    let mut filtered = Vec::with_capacity(args.len());
    let mut stdout_file = None;
    let mut stderr_file = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if (arg == ">" || arg == "1>")
            && let Some(target) = iter.next()
        {
            stdout_file = Some(target.clone());
        } else if arg == "2>"
            && let Some(target) = iter.next()
        {
            stderr_file = Some(target.clone());
        } else if let Some(rest) = arg.strip_prefix("1>").or_else(|| arg.strip_prefix('>'))
            && !rest.is_empty()
        {
            stdout_file = Some(String::from(rest));
        } else if let Some(rest) = arg.strip_prefix("2>")
            && !rest.is_empty()
        {
            stderr_file = Some(String::from(rest));
        } else {
            filtered.push(arg.clone());
        }
    }
    (filtered, stdout_file, stderr_file)
}

/// Locates the sibling `cobcrun-shim` binary next to `exe_path` (or its parent when running from `deps/`).
///
/// # Arguments
///
/// * `exe_path` - Optional path to the currently running test/runner executable.
#[must_use]
pub fn locate_cobcrun_shim(exe_path: Option<&Path>) -> PathBuf {
    #[cfg(windows)]
    /// Platform filename for the `cobcrun-shim` executable on Windows.
    const SHIM_NAME: &str = "cobcrun-shim.exe";
    #[cfg(not(windows))]
    /// Platform filename for the `cobcrun-shim` executable on Unix.
    const SHIM_NAME: &str = "cobcrun-shim";

    if let Some(exe) = exe_path
        && let Some(dir) = exe.parent()
    {
        let direct = dir.join(SHIM_NAME);
        if direct.is_file() {
            return direct;
        }
        if let Some(parent_dir) = dir.parent() {
            let up = parent_dir.join(SHIM_NAME);
            if up.is_file() {
                return up;
            }
        }
    }
    PathBuf::from(SHIM_NAME)
}

/// Resolves executable path and arguments for direct binary vs `cobcrun` module execution.
///
/// # Arguments
///
/// * `spec` - Runtime execution specification.
/// * `backend` - Active compiler backend.
/// * `sandbox` - Sandbox directory.
#[must_use]
fn resolve_run_command(
    spec: &RunBinarySpec,
    backend: &CompilerBackend,
    sandbox: &Path,
) -> (PathBuf, Vec<String>) {
    if spec.via_cobcrun {
        let bin = match backend {
            CompilerBackend::CoblangCompiled { cobcrun_bin, .. } => cobcrun_bin.clone(),
            CompilerBackend::InProcessCompiler => {
                locate_cobcrun_shim(std::env::current_exe().ok().as_deref())
            }
            CompilerBackend::External {
                cobcrun_bin: Some(p),
                ..
            } => p.clone(),
            _ => PathBuf::from("cobcrun"),
        };
        let mut args = vec![spec.target.clone()];
        args.extend(spec.args.iter().cloned());
        (bin, args)
    } else {
        #[cfg(not(windows))]
        let bin = sandbox.join(&spec.target);
        #[cfg(windows)]
        let bin = {
            let mut cand = sandbox.join(&spec.target);
            if !cand.is_file() {
                let with_exe = cand.with_extension("exe");
                if with_exe.is_file() {
                    cand = with_exe;
                }
            }
            cand
        };
        (bin, spec.args.clone())
    }
}

/// Verifies all expected workspace output files declared on a [`RunBinarySpec`].
///
/// # Arguments
///
/// * `expected_files` - Pairs of `(relative_path, OutputMatcher)`.
/// * `sandbox` - Sandbox directory.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::InvalidRegex`] if a file regex matcher is malformed.
fn verify_expected_files(
    expected_files: &[(String, OutputMatcher)],
    sandbox: &Path,
) -> Result<RawStepDisposition> {
    for (rel_path, matcher) in expected_files {
        let full = sandbox.join(rel_path);
        let Ok(bytes) = std::fs::read(&full) else {
            return Ok(RawStepDisposition::AssertionFailed(format!(
                "expected output file `{rel_path}` was not created"
            )));
        };
        if let Some(mismatch) = verify_output(matcher, &bytes)? {
            return Ok(RawStepDisposition::AssertionFailed(format!(
                "file `{rel_path}`: {mismatch}"
            )));
        }
    }
    Ok(RawStepDisposition::Passed)
}
