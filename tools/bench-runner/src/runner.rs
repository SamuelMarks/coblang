//! Differential behavioral parity gate and `hyperfine` benchmark orchestration engine.

use std::path::{Path, PathBuf};

use coblang_common::{CoblangError, Result, SpeedupRatioCeiling, TargetOsFamily};

use crate::domain::{
    BenchmarkSuiteReport, BenchmarkTimeoutMs, BenchmarkWorkloadRow, ByteSize, CoblangOptSlot,
    CompilerAvailabilityMode, CompilerModeMetrics, GnuOracleKind, MeasuredRunCount, Microseconds,
    O3SlowdownTolerancePct, OracleSlotState, SampleStats, TableUpdateMode, WarmupCount,
    WorkloadStem,
};
use crate::hyperfine_json::parse_hyperfine_json;
use crate::markdown::{
    render_benchmark_json, render_benchmark_table, upsert_benchmark_table_in_markdown,
};
use crate::ports::{
    BenchCommandSpec, BenchmarkFsPort, BenchmarkProcessPort, ProcessTimeoutState, ToolSearchEnv,
};

/// Complete strongly-typed configuration for a `coblang-bench` execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchmarkCliArgs {
    /// Directory containing clean-room `.cob` / `.cbl` benchmark workloads.
    pub suite_dir: PathBuf,
    /// Path to `BENCHMARKS.md` read or updated according to `update_mode`.
    pub markdown_out: PathBuf,
    /// Optional output file path for RFC 8259 JSON telemetry export.
    pub json_out: Option<PathBuf>,
    /// Isolated scratch directory for per-workload sandboxes, binaries, and `hyperfine` JSON files.
    pub work_dir: PathBuf,
    /// `hyperfine --warmup <N>` iteration count.
    pub warmup_runs: WarmupCount,
    /// `hyperfine --runs <N>` sample count (`>= 1`).
    pub measured_runs: MeasuredRunCount,
    /// Optional substring filter matched against `.cob` filename stems.
    pub suite_filter: Option<String>,
    /// Per-subprocess timeout ceiling in milliseconds.
    pub timeout: BenchmarkTimeoutMs,
    /// Optional explicit `coblang` compiler binary path.
    pub coblang_bin: Option<PathBuf>,
    /// Optional explicit `GnuCOBOL` (`cobc`) compiler binary path.
    pub cobc_bin: Option<PathBuf>,
    /// Optional explicit `GCC COBOL` (`gcobol`) compiler binary path.
    pub gcobol_bin: Option<PathBuf>,
    /// Optional explicit `hyperfine` binary path.
    pub hyperfine_bin: Option<PathBuf>,
    /// Optional explicit directory containing `libcoblang_rt` (`COBLANG_RT_LIB_DIR`).
    pub rt_lib_dir: Option<PathBuf>,
    /// Availability policy for `GnuCOBOL` (`cobc`).
    pub cobc_mode: CompilerAvailabilityMode,
    /// Availability policy for `GCC COBOL` (`gcobol`).
    pub gcobol_mode: CompilerAvailabilityMode,
    /// Policy governing how `markdown_out` is updated or checked.
    pub update_mode: TableUpdateMode,
    /// Optional per-workload `coblang / oracle` execution ratio ceiling (`--max-workload-ratio`).
    pub max_workload_ratio: Option<SpeedupRatioCeiling>,
    /// Optional suite-wide total `coblang / oracle` execution ratio ceiling (`--max-total-ratio`).
    pub max_total_ratio: Option<SpeedupRatioCeiling>,
    /// Optional tolerance ceiling for `coblang -O3` vs `coblang -O2` (`--require-o3-not-slower-than-o2-pct`).
    pub o3_vs_o2_tolerance: Option<O3SlowdownTolerancePct>,
}

/// Calibrated active or inactive state of one GNU COBOL oracle compiler.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ResolvedOracle {
    /// Compiler binary was located and calibrated via `--version`.
    Active {
        /// Verified executable path.
        bin_path: PathBuf,
        /// Short table header label (e.g. `"cobc 3.2.0"`).
        header_label: String,
    },
    /// Compiler was skipped (`Disabled`) or absent (`AutoDetect`).
    Inactive {
        /// Short per-cell unavailability reason.
        reason: String,
        /// Short table header label (e.g. `"cobc N/A"`).
        header_label: String,
    },
}

/// Pre-validated Markdown destination target loaded before benchmark execution starts.
enum LoadedMarkdownTarget {
    /// Replace the marker-delimited table in place and write back to `markdown_out`.
    UpdateInPlace(String),
    /// Verify that `markdown_out` already matches the newly rendered table.
    CheckSynchronized(String),
    /// Skip reading or modifying `markdown_out`.
    PrintOnly,
}

/// Per-workload parity probe outcome for one GNU COBOL oracle compiler.
enum ProbedOracleSlot<'a> {
    /// Compiler succeeded and passed stdout parity against `coblang -O2`.
    Active {
        /// Verified compiler binary path.
        bin_path: &'a Path,
        /// Compiler CLI arguments used for `hyperfine` warm compile timing.
        compile_args: Vec<String>,
        /// Measured compiled binary size in bytes.
        binary_size: ByteSize,
    },
    /// Compiler was inactive (`AutoDetect` absent or `Disabled`).
    Inactive {
        /// Short per-cell unavailability reason.
        reason: &'a str,
    },
}

/// Shared execution context passed across all workloads in a suite run.
struct SuiteExecContext<'a> {
    /// Validated benchmark CLI options.
    args: &'a BenchmarkCliArgs,
    /// Verified `coblang` native compiler path.
    coblang_bin: PathBuf,
    /// Verified `hyperfine` timing harness path.
    hyperfine_bin: PathBuf,
    /// Resolved `GnuCOBOL` (`cobc`) state.
    cobc: ResolvedOracle,
    /// Resolved `GCC COBOL` (`gcobol`) state.
    gcobol: ResolvedOracle,
    /// Sanitized subprocess environment variables.
    subproc_env: Vec<(String, String)>,
    /// Filesystem boundary port.
    fs: &'a dyn BenchmarkFsPort,
    /// Process execution boundary port.
    runner: &'a dyn BenchmarkProcessPort,
}

/// Quotes `token` for safe single-word interpolation inside a POSIX shell command string.
///
/// # Arguments
///
/// * `token` - Raw path or CLI flag string.
#[must_use]
pub fn shell_quote_posix(token: &str) -> String {
    if !token.is_empty()
        && token.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b':' | b'=')
        })
    {
        return token.to_owned();
    }
    let escaped = token.replace('\'', "'\\''");
    format!("'{escaped}'")
}

/// Joins a binary path and argument list into a POSIX-quoted command string for `hyperfine`.
///
/// # Arguments
///
/// * `program` - Compiler or executable path.
/// * `args` - Command-line arguments passed after `program`.
#[must_use]
pub fn format_hyperfine_command(program: &Path, args: &[String]) -> String {
    let mut parts = Vec::with_capacity(args.len().saturating_add(1));
    parts.push(shell_quote_posix(&program.display().to_string()));
    for arg in args {
        parts.push(shell_quote_posix(arg));
    }
    parts.join(" ")
}

/// Executes `spec` via `runner`, failing if it times out or exits with a non-zero code.
///
/// # Arguments
///
/// * `spec` - Command specification.
/// * `context` - Diagnostic label for error reporting.
/// * `runner` - [`BenchmarkProcessPort`] implementation.
///
/// # Errors
///
/// Returns [`CoblangError::RunnerExecution`] on spawn failure, timeout, invalid UTF-8, or non-zero exit.
fn run_checked_stdout(
    spec: &BenchCommandSpec,
    context: &str,
    runner: &dyn BenchmarkProcessPort,
) -> Result<String> {
    let out = runner.run_command(spec)?;
    if out.timeout_state == ProcessTimeoutState::TimedOut {
        return Err(CoblangError::RunnerExecution {
            test_id: context.to_owned(),
            message: format!("command timed out after {} ms", spec.timeout.get()),
        });
    }
    if out.exit_code != Some(0) {
        return Err(CoblangError::RunnerExecution {
            test_id: context.to_owned(),
            message: format!(
                "command `{}` exited with {:?}: {}",
                spec.program.display(),
                out.exit_code,
                out.stderr_trimmed_lossy()
            ),
        });
    }
    out.stdout_utf8(context)
}

/// Extracts a concise single-line compiler version label from `<compiler> --version` output.
///
/// # Arguments
///
/// * `default_prefix` - Short compiler name (`"coblang"`, `"cobc"`, or `"gcobol"`).
/// * `raw_banner` - Full stdout returned by `--version`.
#[must_use]
pub fn summarize_version_banner(default_prefix: &str, raw_banner: &str) -> String {
    let first_line = raw_banner
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if first_line.is_empty() {
        return default_prefix.to_owned();
    }
    let last_token = first_line.split_whitespace().last().unwrap_or("");
    if default_prefix != "coblang"
        && last_token
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_digit())
    {
        return format!("{default_prefix} {last_token}");
    }
    first_line.to_owned()
}

/// Probes `<bin_path> --version` and returns a concise calibrated banner string.
///
/// # Arguments
///
/// * `role` - Logical compiler name (`"coblang"`, `"cobc"`, or `"gcobol"`).
/// * `bin_path` - Resolved compiler executable path.
/// * `cwd` - Working directory for the `--version` probe.
/// * `subproc_env` - Sanitized subprocess environment pairs.
/// * `runner` - [`BenchmarkProcessPort`] implementation.
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkToolMissing`] if `--version` fails or emits an empty banner.
fn calibrate_compiler_version(
    role: &str,
    bin_path: &Path,
    cwd: &Path,
    subproc_env: &[(String, String)],
    runner: &dyn BenchmarkProcessPort,
) -> Result<String> {
    let spec = BenchCommandSpec {
        program: bin_path.to_path_buf(),
        args: vec![String::from("--version")],
        cwd: cwd.to_path_buf(),
        env: subproc_env.to_vec(),
        timeout: BenchmarkTimeoutMs::TEN_SECONDS,
    };
    let Ok(stdout) = run_checked_stdout(&spec, role, runner) else {
        return Err(CoblangError::BenchmarkToolMissing {
            tool: role.to_owned(),
            reason: format!("failed to execute `{} --version`", bin_path.display()),
        });
    };
    if stdout.trim().is_empty() {
        return Err(CoblangError::BenchmarkToolMissing {
            tool: role.to_owned(),
            reason: format!("`{} --version` produced empty output", bin_path.display()),
        });
    }
    Ok(summarize_version_banner(role, &stdout))
}

/// Resolves and calibrates one GNU COBOL compiler (`cobc` or `gcobol`) according to `mode`.
///
/// # Arguments
///
/// * `kind` - Which GNU COBOL compiler to resolve.
/// * `mode` - Availability policy (`AutoDetect`, `Required`, or `Disabled`).
/// * `explicit` - Optional user-supplied binary override path.
/// * `cwd` - Working directory for `--version` calibration.
/// * `subproc_env` - Sanitized subprocess environment.
/// * `env` - [`ToolSearchEnv`] search paths.
/// * `fs` - [`BenchmarkFsPort`] implementation.
/// * `runner` - [`BenchmarkProcessPort`] implementation.
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkToolMissing`] if `Required` (or `explicit` is given) and lookup/calibration fails.
#[allow(clippy::too_many_arguments)]
fn resolve_gnu_oracle(
    kind: GnuOracleKind,
    mode: CompilerAvailabilityMode,
    explicit: Option<&Path>,
    cwd: &Path,
    subproc_env: &[(String, String)],
    env: &ToolSearchEnv,
    fs: &dyn BenchmarkFsPort,
    runner: &dyn BenchmarkProcessPort,
) -> Result<ResolvedOracle> {
    let name = kind.binary_name();
    match mode {
        CompilerAvailabilityMode::Disabled => Ok(ResolvedOracle::Inactive {
            reason: String::from("disabled"),
            header_label: format!("{name} disabled"),
        }),
        CompilerAvailabilityMode::Required => {
            let bin_path = env.resolve_binary(name, name, explicit, fs)?;
            let header_label =
                calibrate_compiler_version(name, &bin_path, cwd, subproc_env, runner)?;
            Ok(ResolvedOracle::Active {
                bin_path,
                header_label,
            })
        }
        CompilerAvailabilityMode::AutoDetect => {
            if explicit.is_some() {
                let bin_path = env.resolve_binary(name, name, explicit, fs)?;
                let header_label =
                    calibrate_compiler_version(name, &bin_path, cwd, subproc_env, runner)?;
                return Ok(ResolvedOracle::Active {
                    bin_path,
                    header_label,
                });
            }
            let Ok(bin_path) = env.resolve_binary(name, name, None, fs) else {
                return Ok(ResolvedOracle::Inactive {
                    reason: String::from("not installed"),
                    header_label: format!("{name} N/A"),
                });
            };
            let header_label =
                calibrate_compiler_version(name, &bin_path, cwd, subproc_env, runner)?;
            Ok(ResolvedOracle::Active {
                bin_path,
                header_label,
            })
        }
    }
}

/// Builds a deterministic subprocess environment forwarding linker/PATH variables and `COBLANG_RT_LIB_DIR`.
///
/// # Arguments
///
/// * `args` - Benchmark CLI configuration.
/// * `coblang_bin` - Resolved `coblang` executable path.
/// * `env` - Ambient [`ToolSearchEnv`].
fn build_subprocess_env(
    args: &BenchmarkCliArgs,
    coblang_bin: &Path,
    env: &ToolSearchEnv,
) -> Vec<(String, String)> {
    build_subprocess_env_for_os(args, coblang_bin, env, crate::HOST_OS_FAMILY)
}

/// Builds a deterministic subprocess environment forwarding Unix/Windows/MSVC toolchain variables
/// and `COBLANG_RT_LIB_DIR` (prepending `rt_dir` to `PATH` on Windows so `coblang_rt.dll` resolves).
///
/// # Arguments
///
/// * `args` - Benchmark CLI configuration.
/// * `coblang_bin` - Resolved `coblang` executable path.
/// * `env` - Ambient [`ToolSearchEnv`].
/// * `host_os` - Target [`TargetOsFamily`].
#[must_use]
pub fn build_subprocess_env_for_os(
    args: &BenchmarkCliArgs,
    coblang_bin: &Path,
    env: &ToolSearchEnv,
    host_os: TargetOsFamily,
) -> Vec<(String, String)> {
    let rt_dir = if let Some(explicit_rt) = &args.rt_lib_dir {
        Some(explicit_rt.display().to_string())
    } else if let Some(ambient_rt) = env.get_env_for_os("COBLANG_RT_LIB_DIR", host_os) {
        Some(ambient_rt.to_owned())
    } else {
        coblang_bin
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(|dir| dir.display().to_string())
    };

    let mut pairs = Vec::new();
    for key in [
        "PATH",
        "HOME",
        "TMPDIR",
        "SDKROOT",
        "DEVELOPER_DIR",
        "LIBRARY_PATH",
        "LD_LIBRARY_PATH",
        "DYLD_LIBRARY_PATH",
        "CC",
        "CFLAGS",
        "SystemRoot",
        "WINDIR",
        "COMSPEC",
        "PATHEXT",
        "TEMP",
        "TMP",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "LIB",
        "LIBPATH",
        "INCLUDE",
        "VCINSTALLDIR",
        "VCToolsInstallDir",
        "WindowsSdkDir",
        "WindowsSdkVersion",
        "UniversalCRTSdkDir",
        "UCRTVersion",
    ] {
        if let Some(val) = env.get_env_for_os(key, host_os) {
            if key == "PATH"
                && host_os == TargetOsFamily::Windows
                && let Some(rt_val) = &rt_dir
            {
                pairs.push((String::from("PATH"), format!("{rt_val};{val}")));
            } else {
                pairs.push((String::from(key), val.to_owned()));
            }
        }
    }

    if let Some(dir_val) = rt_dir {
        if host_os == TargetOsFamily::Windows && !pairs.iter().any(|(k, _)| k == "PATH") {
            pairs.push((String::from("PATH"), dir_val.clone()));
        }
        pairs.push((String::from("COBLANG_RT_LIB_DIR"), dir_val));
    }
    pairs
}

/// Formats the relative sandbox execution command passed to `hyperfine --shell=none` for `host_os`.
///
/// # Arguments
///
/// * `exe_name` - Compiled binary filename inside `sandbox`.
/// * `host_os` - Target [`TargetOsFamily`].
#[must_use]
pub fn format_sandbox_run_command(exe_name: &str, host_os: TargetOsFamily) -> String {
    if host_os == TargetOsFamily::Windows {
        format!(".\\{exe_name}")
    } else {
        format!("./{exe_name}")
    }
}

/// Discovers and filters `.cob` / `.cbl` workloads in `suite_dir`.
///
/// # Arguments
///
/// * `suite_dir` - Directory containing benchmark `.cob` files.
/// * `filter` - Optional substring matched against workload stems.
/// * `fs` - [`BenchmarkFsPort`] implementation.
///
/// # Errors
///
/// Returns [`CoblangError`] if listing `suite_dir` fails, a filename stem is invalid, or zero files match.
fn collect_suite_workloads(
    suite_dir: &Path,
    filter: Option<&str>,
    fs: &dyn BenchmarkFsPort,
) -> Result<Vec<(PathBuf, WorkloadStem)>> {
    let raw_files = fs.list_cob_files_sorted(suite_dir)?;
    let mut selected = Vec::new();
    for path in raw_files {
        let raw_stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let stem = WorkloadStem::new(raw_stem)?;
        if let Some(sub) = filter
            && !stem.as_str().contains(sub)
        {
            continue;
        }
        selected.push((path, stem));
    }
    if selected.is_empty() {
        return Err(CoblangError::InvalidCli {
            message: format!(
                "no matching .cob/.cbl benchmark workloads found in `{}`",
                suite_dir.display()
            ),
        });
    }
    Ok(selected)
}

/// Compiles a staged `.cob` file once, executes the resulting binary once, and returns `(stdout, binary_size)`.
///
/// # Arguments
///
/// * `compiler_bin` - Compiler executable path.
/// * `compile_args` - Compiler CLI arguments producing `exe_name`.
/// * `exe_name` - Output binary filename inside `sandbox`.
/// * `sandbox` - Per-workload scratch directory.
/// * `ctx` - Suite execution context.
///
/// # Errors
///
/// Returns [`CoblangError`] on compile failure, missing output binary, or non-zero runtime exit.
fn compile_and_probe_once(
    compiler_bin: &Path,
    compile_args: Vec<String>,
    exe_name: &str,
    sandbox: &Path,
    ctx: &SuiteExecContext<'_>,
) -> Result<(String, ByteSize)> {
    let compile_spec = BenchCommandSpec {
        program: compiler_bin.to_path_buf(),
        args: compile_args,
        cwd: sandbox.to_path_buf(),
        env: ctx.subproc_env.clone(),
        timeout: ctx.args.timeout,
    };
    let _ = run_checked_stdout(&compile_spec, exe_name, ctx.runner)?;

    let exe_path = sandbox.join(exe_name);
    let raw_bytes = ctx.fs.read_bytes(&exe_path)?;
    let bin_size = ByteSize::from_raw(u64::try_from(raw_bytes.len()).unwrap_or(u64::MAX));

    let run_spec = BenchCommandSpec {
        program: exe_path,
        args: Vec::new(),
        cwd: sandbox.to_path_buf(),
        env: ctx.subproc_env.clone(),
        timeout: ctx.args.timeout,
    };
    let stdout = run_checked_stdout(&run_spec, exe_name, ctx.runner)?;
    Ok((stdout, bin_size))
}

/// Runs `hyperfine` over `command_str` in `sandbox` and parses the exported JSON telemetry file.
///
/// # Arguments
///
/// * `json_name` - Output JSON filename inside `sandbox`.
/// * `command_str` - Shell command string timed by `hyperfine`.
/// * `sandbox` - Per-workload scratch directory.
/// * `ctx` - Suite execution context.
///
/// # Errors
///
/// Returns [`CoblangError`] if `hyperfine` fails, the JSON file cannot be read, or JSON parsing fails.
fn measure_with_hyperfine(
    json_name: &str,
    command_str: &str,
    sandbox: &Path,
    ctx: &SuiteExecContext<'_>,
) -> Result<SampleStats> {
    let json_path = sandbox.join(json_name);
    let spec = BenchCommandSpec {
        program: ctx.hyperfine_bin.clone(),
        args: vec![
            String::from("--shell=none"),
            String::from("--warmup"),
            ctx.args.warmup_runs.get().to_string(),
            String::from("--runs"),
            ctx.args.measured_runs.get().to_string(),
            String::from("--export-json"),
            json_path.display().to_string(),
            command_str.to_owned(),
        ],
        cwd: sandbox.to_path_buf(),
        env: ctx.subproc_env.clone(),
        timeout: ctx.args.timeout,
    };
    let _ = run_checked_stdout(&spec, json_name, ctx.runner)?;
    let raw_json = ctx.fs.read_to_string(&json_path)?;
    parse_hyperfine_json(&json_path.display().to_string(), &raw_json)
}

/// Measures warm compilation and native execution via `hyperfine` for a compiler slot.
///
/// # Arguments
///
/// * `compiler_bin` - Compiler executable path.
/// * `compile_args` - Compiler arguments used for warm compilation timing.
/// * `exe_name` - Compiled executable filename inside `sandbox`.
/// * `compile_json` - JSON export filename for compilation timing.
/// * `run_json` - JSON export filename for execution timing.
/// * `binary_size` - Previously recorded native executable size.
/// * `sandbox` - Per-workload scratch directory.
/// * `ctx` - Suite execution context.
///
/// # Errors
///
/// Propagates `hyperfine` execution or JSON telemetry errors.
#[allow(clippy::too_many_arguments)]
fn measure_compiler_slot(
    compiler_bin: &Path,
    compile_args: &[String],
    exe_name: &str,
    compile_json: &str,
    run_json: &str,
    binary_size: ByteSize,
    sandbox: &Path,
    ctx: &SuiteExecContext<'_>,
) -> Result<CompilerModeMetrics> {
    let compile_cmd = format_hyperfine_command(compiler_bin, compile_args);
    let compile_stats = measure_with_hyperfine(compile_json, &compile_cmd, sandbox, ctx)?;
    let run_cmd = format_sandbox_run_command(exe_name, crate::HOST_OS_FAMILY);
    let run_stats = measure_with_hyperfine(run_json, &run_cmd, sandbox, ctx)?;
    Ok(CompilerModeMetrics {
        compile: compile_stats,
        execution: run_stats,
        binary_size,
    })
}

/// Runs a single-shot compile + stdout parity probe for one GNU COBOL oracle slot.
///
/// # Arguments
///
/// * `kind` - Which GNU COBOL compiler (`cobc` or `gcobol`) is being probed.
/// * `resolved` - Calibrated active or inactive state for `kind`.
/// * `staged_cob` - Staged `.cob` filename inside `sandbox`.
/// * `expected_stdout` - Reference `stdout` produced by `coblang -O2`.
/// * `stem` - Workload stem for parity-error reporting.
/// * `sandbox` - Per-workload scratch directory.
/// * `ctx` - Suite execution context.
///
/// # Errors
///
/// Returns [`CoblangError`] on compile/run failure or [`CoblangError::BenchmarkParityMismatch`] if `stdout` diverges.
fn probe_gnu_oracle_slot<'a>(
    kind: GnuOracleKind,
    resolved: &'a ResolvedOracle,
    staged_cob: &str,
    expected_stdout: &str,
    stem: &WorkloadStem,
    sandbox: &Path,
    ctx: &SuiteExecContext<'_>,
) -> Result<ProbedOracleSlot<'a>> {
    match resolved {
        ResolvedOracle::Active { bin_path, .. } => {
            let compile_args = kind.compile_args(staged_cob);
            let (out, binary_size) = compile_and_probe_once(
                bin_path,
                compile_args.clone(),
                kind.exe_name(),
                sandbox,
                ctx,
            )?;
            if out != expected_stdout {
                return Err(CoblangError::BenchmarkParityMismatch {
                    workload: stem.as_str().to_owned(),
                    details: format!(
                        "{} stdout `{}` != coblang stdout `{}`",
                        kind.binary_name(),
                        out.trim(),
                        expected_stdout.trim()
                    ),
                });
            }
            Ok(ProbedOracleSlot::Active {
                bin_path,
                compile_args,
                binary_size,
            })
        }
        ResolvedOracle::Inactive { reason, .. } => Ok(ProbedOracleSlot::Inactive { reason }),
    }
}

/// Measures `hyperfine` telemetry for a [`ProbedOracleSlot`] or converts [`ProbedOracleSlot::Inactive`] to [`OracleSlotState::Unavailable`].
///
/// # Arguments
///
/// * `kind` - Which GNU COBOL compiler is being measured.
/// * `probed` - Previously parity-verified [`ProbedOracleSlot`].
/// * `sandbox` - Per-workload scratch directory.
/// * `ctx` - Suite execution context.
///
/// # Errors
///
/// Propagates `hyperfine` execution or JSON parse failures.
fn finish_gnu_oracle_slot(
    kind: GnuOracleKind,
    probed: &ProbedOracleSlot<'_>,
    sandbox: &Path,
    ctx: &SuiteExecContext<'_>,
) -> Result<OracleSlotState> {
    match probed {
        ProbedOracleSlot::Active {
            bin_path,
            compile_args,
            binary_size,
        } => Ok(OracleSlotState::Measured(measure_compiler_slot(
            bin_path,
            compile_args,
            kind.exe_name(),
            kind.compile_json_name(),
            kind.run_json_name(),
            *binary_size,
            sandbox,
            ctx,
        )?)),
        ProbedOracleSlot::Inactive { reason } => Ok(OracleSlotState::Unavailable {
            reason: (*reason).to_owned(),
        }),
    }
}

/// Benchmarks one `.cob` workload across `coblang -O2`, `coblang -O3`, and active GNU COBOL compilers.
///
/// # Arguments
///
/// * `source_path` - Path to the `.cob` / `.cbl` workload file.
/// * `stem` - Validated [`WorkloadStem`].
/// * `ctx` - Suite execution context.
///
/// # Errors
///
/// Returns [`CoblangError`] on staging failure, compile/run failure, stdout parity mismatch, or `hyperfine` error.
fn benchmark_single_workload(
    source_path: &Path,
    stem: &WorkloadStem,
    ctx: &SuiteExecContext<'_>,
) -> Result<BenchmarkWorkloadRow> {
    let sandbox = ctx.args.work_dir.join(stem.as_str());
    ctx.fs.create_dir_all(&sandbox)?;

    let staged_cob = String::from("workload.cob");
    let src_bytes = ctx.fs.read_bytes(source_path)?;
    ctx.fs.write_bytes(&sandbox.join(&staged_cob), &src_bytes)?;

    let o2_args = CoblangOptSlot::O2.compile_args(&staged_cob);
    let (o2_out, o2_size) = compile_and_probe_once(
        &ctx.coblang_bin,
        o2_args.clone(),
        CoblangOptSlot::O2.exe_name(),
        &sandbox,
        ctx,
    )?;

    let o3_args = CoblangOptSlot::O3.compile_args(&staged_cob);
    let (o3_out, o3_size) = compile_and_probe_once(
        &ctx.coblang_bin,
        o3_args.clone(),
        CoblangOptSlot::O3.exe_name(),
        &sandbox,
        ctx,
    )?;

    if o2_out != o3_out {
        return Err(CoblangError::BenchmarkParityMismatch {
            workload: stem.as_str().to_owned(),
            details: format!(
                "coblang -O2 stdout `{}` != coblang -O3 stdout `{}`",
                o2_out.trim(),
                o3_out.trim()
            ),
        });
    }

    let cobc_probe = probe_gnu_oracle_slot(
        GnuOracleKind::Cobc,
        &ctx.cobc,
        &staged_cob,
        &o2_out,
        stem,
        &sandbox,
        ctx,
    )?;
    let gcob_probe = probe_gnu_oracle_slot(
        GnuOracleKind::Gcobol,
        &ctx.gcobol,
        &staged_cob,
        &o2_out,
        stem,
        &sandbox,
        ctx,
    )?;

    let cobc_state = finish_gnu_oracle_slot(GnuOracleKind::Cobc, &cobc_probe, &sandbox, ctx)?;
    let gcobol_state = finish_gnu_oracle_slot(GnuOracleKind::Gcobol, &gcob_probe, &sandbox, ctx)?;

    let coblang_o2 = measure_compiler_slot(
        &ctx.coblang_bin,
        &o2_args,
        CoblangOptSlot::O2.exe_name(),
        CoblangOptSlot::O2.compile_json_name(),
        CoblangOptSlot::O2.run_json_name(),
        o2_size,
        &sandbox,
        ctx,
    )?;
    let coblang_o3 = measure_compiler_slot(
        &ctx.coblang_bin,
        &o3_args,
        CoblangOptSlot::O3.exe_name(),
        CoblangOptSlot::O3.compile_json_name(),
        CoblangOptSlot::O3.run_json_name(),
        o3_size,
        &sandbox,
        ctx,
    )?;

    Ok(BenchmarkWorkloadRow {
        stem: stem.clone(),
        cobc: cobc_state,
        gcobol: gcobol_state,
        coblang_o2,
        coblang_o3,
    })
}

/// Extracts the header label from a [`ResolvedOracle`].
///
/// # Arguments
///
/// * `oracle` - Calibrated active or inactive GNU compiler record.
fn oracle_header_label(oracle: &ResolvedOracle) -> &str {
    match oracle {
        ResolvedOracle::Active { header_label, .. }
        | ResolvedOracle::Inactive { header_label, .. } => header_label,
    }
}

/// Pre-loads and marker-validates `args.markdown_out` according to `args.update_mode`.
///
/// # Arguments
///
/// * `args` - Validated benchmark CLI options.
/// * `md_label` - Display path of `args.markdown_out`.
/// * `fs` - [`BenchmarkFsPort`] implementation.
///
/// # Errors
///
/// Returns [`CoblangError`] if `markdown_out` cannot be read or lacks valid table markers.
fn load_markdown_target(
    args: &BenchmarkCliArgs,
    md_label: &str,
    fs: &dyn BenchmarkFsPort,
) -> Result<LoadedMarkdownTarget> {
    match args.update_mode {
        TableUpdateMode::UpdateInPlace => {
            let text = fs.read_to_string(&args.markdown_out)?;
            let _ = upsert_benchmark_table_in_markdown(md_label, &text, "| check |")?;
            Ok(LoadedMarkdownTarget::UpdateInPlace(text))
        }
        TableUpdateMode::CheckSynchronized => {
            let text = fs.read_to_string(&args.markdown_out)?;
            let _ = upsert_benchmark_table_in_markdown(md_label, &text, "| check |")?;
            Ok(LoadedMarkdownTarget::CheckSynchronized(text))
        }
        TableUpdateMode::PrintOnly => Ok(LoadedMarkdownTarget::PrintOnly),
    }
}

/// Applies the requested `LoadedMarkdownTarget` action and optional `--json-out` file write.
///
/// # Arguments
///
/// * `args` - Validated benchmark CLI options.
/// * `md_label` - Display path of `args.markdown_out`.
/// * `md_target` - Pre-validated [`LoadedMarkdownTarget`].
/// * `report` - Completed [`BenchmarkSuiteReport`].
/// * `fs` - [`BenchmarkFsPort`] implementation.
///
/// # Errors
///
/// Returns [`CoblangError`] on `CheckSynchronized` mismatch or output file write error.
fn persist_benchmark_outputs(
    args: &BenchmarkCliArgs,
    md_label: &str,
    md_target: LoadedMarkdownTarget,
    report: &BenchmarkSuiteReport,
    fs: &dyn BenchmarkFsPort,
) -> Result<()> {
    match md_target {
        LoadedMarkdownTarget::UpdateInPlace(md_text) => {
            let updated =
                upsert_benchmark_table_in_markdown(md_label, &md_text, &report.rendered_table)?;
            fs.write_bytes(&args.markdown_out, updated.as_bytes())?;
        }
        LoadedMarkdownTarget::CheckSynchronized(md_text) => {
            let expected =
                upsert_benchmark_table_in_markdown(md_label, &md_text, &report.rendered_table)?;
            if expected != md_text {
                return Err(CoblangError::BenchmarkMarkdownMarkers {
                    path: md_label.to_owned(),
                    message: String::from(
                        "BENCHMARKS.md table differs from freshly measured results",
                    ),
                });
            }
        }
        LoadedMarkdownTarget::PrintOnly => {}
    }

    if let Some(json_path) = &args.json_out {
        let json_payload = render_benchmark_json(report);
        fs.write_bytes(json_path, json_payload.as_bytes())?;
    }
    Ok(())
}

/// Checks a single `(candidate / baseline)` latency pair against `ceiling`, returning
/// [`CoblangError::BenchmarkRegressionExceeded`] when violated.
///
/// # Arguments
///
/// * `metric` - Ratchet category (`"workload-ratio"`, `"total-ratio"`, or `"o3-vs-o2"`).
/// * `workload` - Workload stem or `"TOTAL"` label.
/// * `candidate` - Measured candidate duration.
/// * `baseline` - Reference compiler duration.
/// * `ceiling` - Configured [`SpeedupRatioCeiling`].
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkRegressionExceeded`] if `candidate / baseline` exceeds `ceiling`.
fn check_ratio_ceiling(
    metric: &'static str,
    workload: &str,
    candidate: Microseconds,
    baseline: Microseconds,
    ceiling: SpeedupRatioCeiling,
) -> Result<()> {
    let observed = candidate.ratio_over(baseline);
    if ceiling.is_exceeded_by(observed) {
        return Err(CoblangError::BenchmarkRegressionExceeded {
            metric,
            workload: workload.to_owned(),
            observed_ratio: format!("{observed:.3}x"),
            ceiling_ratio: format!("{:.3}x", ceiling.get()),
        });
    }
    Ok(())
}

/// Sums the execution median across `rows` for a single GNU oracle when every row is [`OracleSlotState::Measured`].
///
/// # Arguments
///
/// * `rows` - Measured workload rows.
/// * `oracle` - Target [`GnuOracleKind`].
#[must_use]
fn sum_oracle_execution_if_complete(
    rows: &[BenchmarkWorkloadRow],
    oracle: GnuOracleKind,
) -> Option<Microseconds> {
    let mut total = Microseconds::ZERO;
    for row in rows {
        let slot = match oracle {
            GnuOracleKind::Cobc => &row.cobc,
            GnuOracleKind::Gcobol => &row.gcobol,
        };
        match slot {
            OracleSlotState::Measured(m) => {
                total = total.saturating_add(m.execution.median);
            }
            OracleSlotState::Unavailable { .. } => return None,
        }
    }
    Some(total)
}

/// Evaluates all configured regression ratchets (`--max-workload-ratio`, `--max-total-ratio`,
/// and `--require-o3-not-slower-than-o2-pct`) against `rows`.
///
/// # Arguments
///
/// * `args` - Benchmark CLI configuration holding optional ceiling thresholds.
/// * `rows` - Measured [`BenchmarkWorkloadRow`] slice (`>= 1` element).
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkRegressionExceeded`] when any active ceiling is exceeded.
pub fn verify_regression_ratchets(
    args: &BenchmarkCliArgs,
    rows: &[BenchmarkWorkloadRow],
) -> Result<()> {
    if let Some(wl_ceiling) = args.max_workload_ratio {
        for row in rows {
            for (oracle_name, slot) in [("cobc", &row.cobc), ("gcobol", &row.gcobol)] {
                if let OracleSlotState::Measured(m) = slot {
                    for (opt, cand) in [
                        (CoblangOptSlot::O2, row.coblang_o2.execution.median),
                        (CoblangOptSlot::O3, row.coblang_o3.execution.median),
                    ] {
                        let label = format!(
                            "{} ({} vs {oracle_name})",
                            row.stem.as_str(),
                            opt.opt_flag()
                        );
                        check_ratio_ceiling(
                            "workload-ratio",
                            &label,
                            cand,
                            m.execution.median,
                            wl_ceiling,
                        )?;
                    }
                }
            }
        }
    }

    if let Some(tot_ceiling) = args.max_total_ratio {
        let mut tot_o2 = Microseconds::ZERO;
        let mut tot_o3 = Microseconds::ZERO;
        for row in rows {
            tot_o2 = tot_o2.saturating_add(row.coblang_o2.execution.median);
            tot_o3 = tot_o3.saturating_add(row.coblang_o3.execution.median);
        }
        for oracle in [GnuOracleKind::Cobc, GnuOracleKind::Gcobol] {
            if let Some(tot_oracle) = sum_oracle_execution_if_complete(rows, oracle) {
                for (opt, cand) in [(CoblangOptSlot::O2, tot_o2), (CoblangOptSlot::O3, tot_o3)] {
                    let label = format!("TOTAL ({} vs {})", opt.opt_flag(), oracle.binary_name());
                    check_ratio_ceiling("total-ratio", &label, cand, tot_oracle, tot_ceiling)?;
                }
            }
        }
    }

    if let Some(o3_tol) = args.o3_vs_o2_tolerance {
        let ceiling = o3_tol.ceiling();
        for row in rows {
            check_ratio_ceiling(
                "o3-vs-o2",
                row.stem.as_str(),
                row.coblang_o3.execution.median,
                row.coblang_o2.execution.median,
                ceiling,
            )?;
        }
    }
    Ok(())
}

/// Executes the complete `coblang-bench` suite and updates/checks `BENCHMARKS.md` + optional JSON output.
///
/// # Arguments
///
/// * `args` - Validated [`BenchmarkCliArgs`].
/// * `env` - [`ToolSearchEnv`] providing binary search paths and ambient environment variables.
/// * `fs` - [`BenchmarkFsPort`] implementation.
/// * `runner` - [`BenchmarkProcessPort`] implementation.
///
/// # Errors
///
/// Returns [`CoblangError`] on missing prerequisites, marker errors, parity mismatches, `hyperfine` failures, or I/O errors.
pub fn run_benchmark_suite(
    args: &BenchmarkCliArgs,
    env: &ToolSearchEnv,
    fs: &dyn BenchmarkFsPort,
    runner: &dyn BenchmarkProcessPort,
) -> Result<BenchmarkSuiteReport> {
    let md_label = args.markdown_out.display().to_string();
    let md_target = load_markdown_target(args, &md_label, fs)?;

    fs.create_dir_all(&args.work_dir)?;

    let coblang_bin = env.resolve_binary("coblang", "coblang", args.coblang_bin.as_deref(), fs)?;
    let hyperfine_bin =
        env.resolve_binary("hyperfine", "hyperfine", args.hyperfine_bin.as_deref(), fs)?;
    let subproc_env = build_subprocess_env(args, &coblang_bin, env);

    let coblang_version = calibrate_compiler_version(
        "coblang",
        &coblang_bin,
        &args.work_dir,
        &subproc_env,
        runner,
    )?;

    let cobc = resolve_gnu_oracle(
        GnuOracleKind::Cobc,
        args.cobc_mode,
        args.cobc_bin.as_deref(),
        &args.work_dir,
        &subproc_env,
        env,
        fs,
        runner,
    )?;
    let gcobol = resolve_gnu_oracle(
        GnuOracleKind::Gcobol,
        args.gcobol_mode,
        args.gcobol_bin.as_deref(),
        &args.work_dir,
        &subproc_env,
        env,
        fs,
        runner,
    )?;

    if args.cobc_mode == CompilerAvailabilityMode::AutoDetect
        && args.gcobol_mode == CompilerAvailabilityMode::AutoDetect
        && matches!(cobc, ResolvedOracle::Inactive { .. })
        && matches!(gcobol, ResolvedOracle::Inactive { .. })
    {
        return Err(CoblangError::BenchmarkToolMissing {
            tool: String::from("cobc|gcobol"),
            reason: String::from(
                "neither GnuCOBOL (`cobc`) nor GCC COBOL (`gcobol`) was found on PATH",
            ),
        });
    }

    let workloads = collect_suite_workloads(&args.suite_dir, args.suite_filter.as_deref(), fs)?;
    let cobc_header = oracle_header_label(&cobc).to_owned();
    let gcobol_header = oracle_header_label(&gcobol).to_owned();

    let ctx = SuiteExecContext {
        args,
        coblang_bin,
        hyperfine_bin,
        cobc,
        gcobol,
        subproc_env,
        fs,
        runner,
    };

    let mut rows = Vec::with_capacity(workloads.len());
    for (source_path, stem) in &workloads {
        rows.push(benchmark_single_workload(source_path, stem, &ctx)?);
    }

    verify_regression_ratchets(args, &rows)?;

    let rendered_table = render_benchmark_table(&rows, &cobc_header, &gcobol_header);
    let report = BenchmarkSuiteReport {
        coblang_version,
        cobc_header,
        gcobol_header,
        rows,
        rendered_table,
    };

    persist_benchmark_outputs(args, &md_label, md_target, &report, fs)?;
    Ok(report)
}
