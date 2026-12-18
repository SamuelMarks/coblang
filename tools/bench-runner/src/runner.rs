//! Differential behavioral parity gate and `hyperfine` benchmark orchestration engine.

use std::path::{Path, PathBuf};

use coblang_common::{CoblangError, Result, SpeedupRatioCeiling, TargetOsFamily};

use crate::domain::{
    BenchmarkHostPlatform, BenchmarkSuiteReport, BenchmarkSuiteTier, BenchmarkTimeoutMs,
    BenchmarkWorkloadRow, ByteSize, CoblangOptSlot, CompilerAvailabilityMode, CompilerModeMetrics,
    GeometricMeanStats, GnuOracleKind, MeasuredRunCount, Microseconds, O3SlowdownTolerancePct,
    OracleSlotState, RunnerHardwareMetadata, SampleStats, TableUpdateMode, WarmupCount,
    WorkloadStem,
};
use crate::enterprise::{
    ENTERPRISE_SORT_MEMORY_BYTES, EnterpriseCompanionFile, EnterpriseLocTarget, STRESS_03_STEM,
    format_self_exe_env_value, materialize_enterprise_suite, render_enterprise_telemetry_markdown,
};
use crate::hyperfine_json::parse_hyperfine_json;
use crate::markdown::{
    BenchmarkTableMeta, render_benchmark_json, render_benchmark_table_with_meta,
    upsert_benchmark_table_in_markdown,
};
use crate::ports::{
    BenchCommandSpec, BenchmarkFsPort, BenchmarkProcessPort, ProcessTimeoutState, ToolSearchEnv,
};
use crate::wasm_bench::{
    ResolvedWasmToolchain, WasmBenchContext, measure_wasm_workload, resolve_wasm_toolchain,
};

/// Complete strongly-typed configuration for a `coblang-bench` execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchmarkCliArgs {
    /// Directory containing clean-room `.cob` / `.cbl` benchmark workloads.
    pub suite_dir: PathBuf,
    /// Selected benchmark suite scale tier (`standard` or `enterprise`).
    pub tier: BenchmarkSuiteTier,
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
    /// Availability policy for WebAssembly (`wasm32-wasip1` / `wasmtime`) benchmarking.
    pub wasm_mode: CompilerAvailabilityMode,
    /// Optional explicit `wasmtime` CLI executable path.
    pub wasmtime_bin: Option<PathBuf>,
    /// Optional explicit host platform override (`--platform`).
    pub platform_override: Option<BenchmarkHostPlatform>,
    /// Policy governing how `markdown_out` is updated or checked.
    pub update_mode: TableUpdateMode,
    /// Optional per-workload `coblang / oracle` execution ratio ceiling (`--max-workload-ratio`).
    pub max_workload_ratio: Option<SpeedupRatioCeiling>,
    /// Optional suite-wide geometric-mean `coblang / oracle` execution ratio ceiling (`--max-geomean-ratio`).
    pub max_geomean_ratio: Option<SpeedupRatioCeiling>,
    /// Optional suite-wide total `coblang / oracle` execution ratio ceiling (`--max-total-ratio`).
    pub max_total_ratio: Option<SpeedupRatioCeiling>,
    /// Optional tolerance ceiling for `coblang -O3` vs `coblang -O2` (`--require-o3-not-slower-than-o2-pct`).
    pub o3_vs_o2_tolerance: Option<O3SlowdownTolerancePct>,
    /// Optional tolerance ceiling for WASM `-O3` JIT/AOT vs WASM `-O2` JIT (`--require-wasm-o3-not-slower-than-o2-pct`).
    pub wasm_o3_vs_o2_tolerance: Option<O3SlowdownTolerancePct>,
    /// Optional byte-size ceiling for WASM `-Oz -flto` raw `.wasm` artifacts (`--max-wasm-oz-bytes`).
    pub max_wasm_oz_bytes: Option<ByteSize>,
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
        /// Isolated per-compiler slot sandbox directory.
        slot_dir: PathBuf,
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
    /// Resolved WebAssembly (`wasmtime` + optional `wasm-opt`) state.
    wasm: ResolvedWasmToolchain,
    /// Active target platform for this suite run.
    platform: BenchmarkHostPlatform,
    /// Sanitized subprocess environment variables for `coblang` (`-O2` / `-O3`).
    subproc_env: Vec<(String, String)>,
    /// Isolated subprocess environment variables for `GnuCOBOL` (`cobc`).
    cobc_env: Vec<(String, String)>,
    /// Isolated subprocess environment variables for `GCC COBOL` (`gcobol`).
    gcobol_env: Vec<(String, String)>,
    /// Companion copybook files staged into every compiler slot sandbox (`--tier=enterprise`).
    companion_files: Vec<EnterpriseCompanionFile>,
    /// Filesystem boundary port.
    fs: &'a dyn BenchmarkFsPort,
    /// Process execution boundary port.
    runner: &'a dyn BenchmarkProcessPort,
}

impl SuiteExecContext<'_> {
    /// Returns the isolated subprocess environment vector corresponding to `kind`.
    ///
    /// # Arguments
    ///
    /// * `kind` - Target [`GnuOracleKind`].
    fn oracle_env(&self, kind: GnuOracleKind) -> &[(String, String)] {
        match kind {
            GnuOracleKind::Cobc => &self.cobc_env,
            GnuOracleKind::Gcobol => &self.gcobol_env,
        }
    }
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
pub(crate) fn run_checked_stdout(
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
    role: coblang_common::BenchmarkToolRole,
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
    let Ok(stdout) = run_checked_stdout(&spec, role.as_str(), runner) else {
        return Err(CoblangError::BenchmarkToolMissing {
            tool: role,
            reason: format!("failed to execute `{} --version`", bin_path.display()),
        });
    };
    if stdout.trim().is_empty() {
        return Err(CoblangError::BenchmarkToolMissing {
            tool: role,
            reason: format!("`{} --version` produced empty output", bin_path.display()),
        });
    }
    Ok(summarize_version_banner(role.as_str(), &stdout))
}

/// Request bundle for resolving and calibrating a single GNU COBOL oracle binary.
struct OracleResolveRequest<'a> {
    /// Which GNU COBOL compiler (`cobc` or `gcobol`) is being resolved.
    kind: GnuOracleKind,
    /// Availability policy (`AutoDetect`, `Required`, or `Disabled`).
    mode: CompilerAvailabilityMode,
    /// Optional explicit CLI binary override (`--cobc-bin` / `--gcobol-bin`).
    explicit: Option<&'a Path>,
    /// Working directory used during `--version` calibration.
    cwd: &'a Path,
    /// Isolated subprocess environment for `kind`.
    oracle_env: &'a [(String, String)],
}

/// Resolves and calibrates one GNU COBOL oracle compiler (`cobc` or `gcobol`) according to `req`.
///
/// # Arguments
///
/// * `req` - [`OracleResolveRequest`] specifying `kind`, `mode`, `explicit`, `cwd`, and `oracle_env`.
/// * `env` - [`ToolSearchEnv`] binary search context.
/// * `fs` - [`BenchmarkFsPort`] implementation.
/// * `runner` - [`BenchmarkProcessPort`] implementation.
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkToolMissing`] if `Required` (or an explicit/env override is given) and lookup/calibration fails.
fn resolve_gnu_oracle(
    req: &OracleResolveRequest<'_>,
    env: &ToolSearchEnv,
    fs: &dyn BenchmarkFsPort,
    runner: &dyn BenchmarkProcessPort,
) -> Result<ResolvedOracle> {
    let name = req.kind.binary_name();
    let role = req.kind.tool_role();
    let effective_override = env.resolve_oracle_override_for_os(
        req.kind.override_env_var(),
        req.explicit,
        crate::HOST_OS_FAMILY,
    );
    match req.mode {
        CompilerAvailabilityMode::Disabled => Ok(ResolvedOracle::Inactive {
            reason: String::from("disabled"),
            header_label: format!("{name} disabled"),
        }),
        CompilerAvailabilityMode::Required => {
            let bin_path = env.resolve_binary(role, name, effective_override.as_deref(), fs)?;
            let header_label =
                calibrate_compiler_version(role, &bin_path, req.cwd, req.oracle_env, runner)?;
            Ok(ResolvedOracle::Active {
                bin_path,
                header_label,
            })
        }
        CompilerAvailabilityMode::AutoDetect => {
            if effective_override.is_some() {
                let bin_path = env.resolve_binary(role, name, effective_override.as_deref(), fs)?;
                let header_label =
                    calibrate_compiler_version(role, &bin_path, req.cwd, req.oracle_env, runner)?;
                return Ok(ResolvedOracle::Active {
                    bin_path,
                    header_label,
                });
            }
            let Ok(bin_path) = env.resolve_binary(role, name, None, fs) else {
                return Ok(ResolvedOracle::Inactive {
                    reason: String::from("not installed"),
                    header_label: format!("{name} N/A"),
                });
            };
            let header_label =
                calibrate_compiler_version(role, &bin_path, req.cwd, req.oracle_env, runner)?;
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
    let rt_dir = args.rt_lib_dir.as_ref().map_or_else(
        || {
            env.get_env_for_os("COBLANG_RT_LIB_DIR", host_os)
                .map_or_else(
                    || {
                        coblang_bin
                            .parent()
                            .filter(|dir| !dir.as_os_str().is_empty())
                            .map(|dir| dir.display().to_string())
                    },
                    |ambient_rt| Some(ambient_rt.to_owned()),
                )
        },
        |explicit_rt| Some(explicit_rt.display().to_string()),
    );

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
        "DYLD_FALLBACK_LIBRARY_PATH",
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
        "COBLANG_WASM_SYSROOT",
        "COBLANG_WASMTIME",
        "COBLANG_WASM_OPT",
        "COBLANG_WASM_TOOLS",
        "WASI_SDK_PATH",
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

/// Prepends `prefix` onto a separator-delimited environment entry `key` inside `pairs` (or inserts it if absent).
///
/// # Arguments
///
/// * `pairs` - Mutable `(KEY, VALUE)` environment vector.
/// * `key` - Environment variable name (`"PATH"` or `"LD_LIBRARY_PATH"`).
/// * `prefix` - Directory list to prepend.
/// * `sep` - OS path list separator (`';'` on Windows, `':'` on Unix).
fn prepend_env_list_var(pairs: &mut Vec<(String, String)>, key: &str, prefix: &str, sep: char) {
    if let Some((_, val)) = pairs.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key)) {
        *val = format!("{prefix}{sep}{val}");
    } else {
        pairs.push((key.to_owned(), prefix.to_owned()));
    }
}

/// Builds an isolated per-oracle subprocess environment extending `base_env` with `cobc` or `gcobol`
/// compiler/runtime paths without polluting `coblang`'s MSVC `link.exe` or LLVM toolchain environment.
///
/// # Arguments
///
/// * `base_env` - Sanitized base environment created by [`build_subprocess_env_for_os`].
/// * `kind` - Target [`GnuOracleKind`] (`Cobc` or `Gcobol`).
/// * `env` - Ambient [`ToolSearchEnv`].
/// * `host_os` - Target [`TargetOsFamily`].
#[must_use]
pub fn build_oracle_subprocess_env_for_os(
    base_env: &[(String, String)],
    kind: GnuOracleKind,
    env: &ToolSearchEnv,
    host_os: TargetOsFamily,
) -> Vec<(String, String)> {
    let mut pairs = base_env.to_vec();
    let path_sep = if host_os == TargetOsFamily::Windows {
        ';'
    } else {
        ':'
    };

    match kind {
        GnuOracleKind::Cobc => {
            if let Some(extra_path) = env
                .get_env_for_os("COBC_EXTRA_PATH", host_os)
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                prepend_env_list_var(&mut pairs, "PATH", extra_path, path_sep);
            }
            for cob_key in [
                "COB_CONFIG_DIR",
                "COB_COPY_DIR",
                "COB_LIBRARY_PATH",
                "COB_CFLAGS",
                "COB_LDFLAGS",
                "COB_LIBS",
                "COB_CC",
            ] {
                if let Some(val) = env.get_env_for_os(cob_key, host_os) {
                    pairs.push((String::from(cob_key), val.to_owned()));
                }
            }
        }
        GnuOracleKind::Gcobol => {
            if let Some(extra_path) = env
                .get_env_for_os("GCOBOL_EXTRA_PATH", host_os)
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                prepend_env_list_var(&mut pairs, "PATH", extra_path, path_sep);
            }
            if let Some(extra_ld) = env
                .get_env_for_os("GCOBOL_LD_LIBRARY_PATH", host_os)
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                prepend_env_list_var(&mut pairs, "LD_LIBRARY_PATH", extra_ld, ':');
            }
        }
    }
    pairs
}

/// Formats the relative sandbox execution command passed to `hyperfine --shell=none` for `host_os`.
///
/// `hyperfine --shell=none` splits command strings via POSIX `shell_words::split` on both Unix and
/// Windows, so Windows `.\<exe>` relative paths must be single-quoted via [`shell_quote_posix`] to
/// preserve the literal backslash separator.
///
/// # Arguments
///
/// * `exe_name` - Compiled binary filename inside `sandbox`.
/// * `host_os` - Target [`TargetOsFamily`].
#[must_use]
pub fn format_sandbox_run_command(exe_name: &str, host_os: TargetOsFamily) -> String {
    if host_os == TargetOsFamily::Windows {
        shell_quote_posix(&format!(".\\{exe_name}"))
    } else {
        shell_quote_posix(&format!("./{exe_name}"))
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
/// * `slot_env` - Isolated environment vector exported to compile and probe subprocesses.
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
    slot_env: &[(String, String)],
    ctx: &SuiteExecContext<'_>,
) -> Result<(String, ByteSize)> {
    let compile_spec = BenchCommandSpec {
        program: compiler_bin.to_path_buf(),
        args: compile_args,
        cwd: sandbox.to_path_buf(),
        env: slot_env.to_vec(),
        timeout: ctx.args.timeout,
    };
    let _ignored = run_checked_stdout(&compile_spec, exe_name, ctx.runner)?;

    let exe_path = sandbox.join(exe_name);
    let raw_bytes = ctx.fs.read_bytes(&exe_path)?;
    let bin_size = ByteSize::from_raw(u64::try_from(raw_bytes.len()).unwrap_or(u64::MAX));

    let mut run_env = slot_env.to_vec();
    run_env.push((
        String::from("COBLANG_BENCH_SELF_EXE"),
        format_self_exe_env_value(exe_name, crate::HOST_OS_FAMILY),
    ));
    let run_spec = BenchCommandSpec {
        program: exe_path,
        args: Vec::new(),
        cwd: sandbox.to_path_buf(),
        env: run_env,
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
/// * `slot_env` - Isolated environment vector exported to `hyperfine`.
/// * `ctx` - Suite execution context.
///
/// # Errors
///
/// Returns [`CoblangError`] if `hyperfine` fails, the JSON file cannot be read, or JSON parsing fails.
fn measure_with_hyperfine(
    json_name: &str,
    command_str: &str,
    sandbox: &Path,
    slot_env: &[(String, String)],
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
        env: slot_env.to_vec(),
        timeout: ctx.args.timeout,
    };
    let _ignored = run_checked_stdout(&spec, json_name, ctx.runner)?;
    let raw_json = ctx.fs.read_to_string(&json_path)?;
    parse_hyperfine_json(&json_path.display().to_string(), &raw_json)
}

/// Specification for timing warm compilation and native execution of one compiler slot.
struct SlotMeasureSpec<'a> {
    /// Compiler executable path.
    compiler_bin: &'a Path,
    /// Compiler arguments used for warm compilation timing.
    compile_args: &'a [String],
    /// Compiled executable filename inside `sandbox`.
    exe_name: &'a str,
    /// JSON export filename for compilation timing.
    compile_json: &'a str,
    /// JSON export filename for execution timing.
    run_json: &'a str,
    /// Previously recorded native executable size.
    binary_size: ByteSize,
    /// Isolated per-slot scratch directory.
    sandbox: &'a Path,
    /// Isolated environment vector exported to `hyperfine`.
    slot_env: &'a [(String, String)],
}

/// Measures warm compilation and native execution via `hyperfine` for `spec`.
///
/// # Arguments
///
/// * `spec` - [`SlotMeasureSpec`] describing compiler arguments, artifact names, and sandbox.
/// * `ctx` - Suite execution context.
///
/// # Errors
///
/// Propagates `hyperfine` execution or JSON telemetry errors.
fn measure_compiler_slot(
    spec: &SlotMeasureSpec<'_>,
    ctx: &SuiteExecContext<'_>,
) -> Result<CompilerModeMetrics> {
    let compile_cmd = format_hyperfine_command(spec.compiler_bin, spec.compile_args);
    let compile_stats = measure_with_hyperfine(
        spec.compile_json,
        &compile_cmd,
        spec.sandbox,
        spec.slot_env,
        ctx,
    )?;
    let run_cmd = format_sandbox_run_command(spec.exe_name, crate::HOST_OS_FAMILY);
    let mut run_env = spec.slot_env.to_vec();
    run_env.push((
        String::from("COBLANG_BENCH_SELF_EXE"),
        format_self_exe_env_value(spec.exe_name, crate::HOST_OS_FAMILY),
    ));
    let run_stats = measure_with_hyperfine(spec.run_json, &run_cmd, spec.sandbox, &run_env, ctx)?;
    Ok(CompilerModeMetrics {
        compile: compile_stats,
        execution: run_stats,
        binary_size: spec.binary_size,
    })
}

/// Creates an isolated per-compiler slot directory under `sandbox` and stages `staged_cob`.
///
/// Isolating each compiler slot prevents binary-incompatible runtime sidecar files (such as
/// `COBLISAM` vs. Berkeley DB / LMDB / `libgcobol` `ORGANIZATION IS INDEXED` tables) from
/// colliding across compilers during differential parity probing and `hyperfine` runs.
///
/// # Arguments
///
/// * `sandbox` - Per-workload root scratch directory.
/// * `subdir_name` - Slot subdirectory name (`"slot_coblang_o2"`, `"slot_cobc"`, etc.).
/// * `staged_cob` - Staged COBOL source filename (`"workload.cob"`).
/// * `src_bytes` - Raw workload source bytes.
/// * `companions` - Optional companion copybook files staged into the slot directory.
/// * `fs` - [`BenchmarkFsPort`] implementation.
///
/// # Errors
///
/// Returns [`CoblangError`] if directory creation or source staging fails.
fn stage_slot_sandbox(
    sandbox: &Path,
    subdir_name: &str,
    staged_cob: &str,
    src_bytes: &[u8],
    companions: &[EnterpriseCompanionFile],
    fs: &dyn BenchmarkFsPort,
) -> Result<PathBuf> {
    let slot_dir = sandbox.join(subdir_name);
    fs.create_dir_all(&slot_dir)?;
    for comp in companions {
        fs.write_bytes(&slot_dir.join(&comp.file_name), &comp.contents)?;
    }
    fs.write_bytes(&slot_dir.join(staged_cob), src_bytes)?;
    Ok(slot_dir)
}

/// Workload source and reference output bundle passed to [`probe_gnu_oracle_slot`].
struct OracleProbeInput<'a> {
    /// Staged `.cob` filename inside each slot sandbox.
    staged_cob: &'a str,
    /// Raw workload source bytes staged when `resolved` is active.
    src_bytes: &'a [u8],
    /// Reference `stdout` produced by `coblang -O2`.
    expected_stdout: &'a str,
    /// Workload stem for parity-error reporting.
    stem: &'a WorkloadStem,
    /// Per-workload root scratch directory.
    sandbox: &'a Path,
}

/// Extends `base_env` with workload-specific runtime bounds (`COB_SORT_MEMORY=4194304` on `stress_03`).
///
/// # Arguments
///
/// * `base_env` - Base per-compiler environment slice.
/// * `stem` - Active [`WorkloadStem`].
fn build_workload_slot_env(
    base_env: &[(String, String)],
    stem: &WorkloadStem,
) -> Vec<(String, String)> {
    let mut slot_env = base_env.to_vec();
    if stem.as_str() == STRESS_03_STEM {
        slot_env.push((
            String::from("COB_SORT_MEMORY"),
            String::from(ENTERPRISE_SORT_MEMORY_BYTES),
        ));
    }
    slot_env
}

/// Runs a single-shot compile + stdout parity probe for one GNU COBOL oracle slot.
///
/// # Arguments
///
/// * `kind` - Which GNU COBOL compiler (`cobc` or `gcobol`) is being probed.
/// * `resolved` - Calibrated active or inactive state for `kind`.
/// * `input` - Staged source bytes, reference stdout, and root sandbox directory.
/// * `ctx` - Suite execution context.
///
/// # Errors
///
/// Returns [`CoblangError`] on compile/run failure or [`CoblangError::BenchmarkParityMismatch`] if `stdout` diverges.
fn probe_gnu_oracle_slot<'a>(
    kind: GnuOracleKind,
    resolved: &'a ResolvedOracle,
    input: &OracleProbeInput<'_>,
    ctx: &SuiteExecContext<'_>,
) -> Result<ProbedOracleSlot<'a>> {
    match resolved {
        ResolvedOracle::Active { bin_path, .. } => {
            let slot_dir = stage_slot_sandbox(
                input.sandbox,
                kind.sandbox_subdir_name(),
                input.staged_cob,
                input.src_bytes,
                &ctx.companion_files,
                ctx.fs,
            )?;
            let compile_args = kind.compile_args(input.staged_cob);
            let oracle_slot_env = build_workload_slot_env(ctx.oracle_env(kind), input.stem);
            let (out, binary_size) = compile_and_probe_once(
                bin_path,
                compile_args.clone(),
                kind.exe_name(),
                &slot_dir,
                &oracle_slot_env,
                ctx,
            )?;
            if out != input.expected_stdout {
                return Err(CoblangError::BenchmarkParityMismatch {
                    workload: input.stem.as_str().to_owned(),
                    details: format!(
                        "{} stdout `{}` != coblang stdout `{}`",
                        kind.binary_name(),
                        out.trim(),
                        input.expected_stdout.trim()
                    ),
                });
            }
            Ok(ProbedOracleSlot::Active {
                bin_path,
                slot_dir,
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
/// * `stem` - Validated [`WorkloadStem`] of the active workload.
/// * `ctx` - Suite execution context.
///
/// # Errors
///
/// Propagates `hyperfine` execution or JSON parse failures.
fn finish_gnu_oracle_slot(
    kind: GnuOracleKind,
    probed: &ProbedOracleSlot<'_>,
    stem: &WorkloadStem,
    ctx: &SuiteExecContext<'_>,
) -> Result<OracleSlotState> {
    match probed {
        ProbedOracleSlot::Active {
            bin_path,
            slot_dir,
            compile_args,
            binary_size,
        } => {
            let oracle_slot_env = build_workload_slot_env(ctx.oracle_env(kind), stem);
            Ok(OracleSlotState::Measured(measure_compiler_slot(
                &SlotMeasureSpec {
                    compiler_bin: bin_path,
                    compile_args,
                    exe_name: kind.exe_name(),
                    compile_json: kind.compile_json_name(),
                    run_json: kind.run_json_name(),
                    binary_size: *binary_size,
                    sandbox: slot_dir,
                    slot_env: &oracle_slot_env,
                },
                ctx,
            )?))
        }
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

    if ctx.platform == BenchmarkHostPlatform::Wasm32Wasip1 {
        return benchmark_wasm_primary_workload(stem, &staged_cob, &src_bytes, &sandbox, ctx);
    }

    let coblang_slot_env = build_workload_slot_env(&ctx.subproc_env, stem);

    let o2_dir = stage_slot_sandbox(
        &sandbox,
        CoblangOptSlot::O2.sandbox_subdir_name(),
        &staged_cob,
        &src_bytes,
        &ctx.companion_files,
        ctx.fs,
    )?;
    let o2_args = CoblangOptSlot::O2.compile_args(&staged_cob);
    let (o2_out, o2_size) = compile_and_probe_once(
        &ctx.coblang_bin,
        o2_args.clone(),
        CoblangOptSlot::O2.exe_name(),
        &o2_dir,
        &coblang_slot_env,
        ctx,
    )?;

    let o3_dir = stage_slot_sandbox(
        &sandbox,
        CoblangOptSlot::O3.sandbox_subdir_name(),
        &staged_cob,
        &src_bytes,
        &ctx.companion_files,
        ctx.fs,
    )?;
    let o3_args = CoblangOptSlot::O3.compile_args(&staged_cob);
    let (o3_out, o3_size) = compile_and_probe_once(
        &ctx.coblang_bin,
        o3_args.clone(),
        CoblangOptSlot::O3.exe_name(),
        &o3_dir,
        &coblang_slot_env,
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

    let probe_input = OracleProbeInput {
        staged_cob: &staged_cob,
        src_bytes: &src_bytes,
        expected_stdout: &o2_out,
        stem,
        sandbox: &sandbox,
    };
    let cobc_probe = probe_gnu_oracle_slot(GnuOracleKind::Cobc, &ctx.cobc, &probe_input, ctx)?;
    let gcob_probe = probe_gnu_oracle_slot(GnuOracleKind::Gcobol, &ctx.gcobol, &probe_input, ctx)?;

    let cobc_state = finish_gnu_oracle_slot(GnuOracleKind::Cobc, &cobc_probe, stem, ctx)?;
    let gcobol_state = finish_gnu_oracle_slot(GnuOracleKind::Gcobol, &gcob_probe, stem, ctx)?;

    let coblang_o2 = measure_compiler_slot(
        &SlotMeasureSpec {
            compiler_bin: &ctx.coblang_bin,
            compile_args: &o2_args,
            exe_name: CoblangOptSlot::O2.exe_name(),
            compile_json: CoblangOptSlot::O2.compile_json_name(),
            run_json: CoblangOptSlot::O2.run_json_name(),
            binary_size: o2_size,
            sandbox: &o2_dir,
            slot_env: &coblang_slot_env,
        },
        ctx,
    )?;
    let coblang_o3 = measure_compiler_slot(
        &SlotMeasureSpec {
            compiler_bin: &ctx.coblang_bin,
            compile_args: &o3_args,
            exe_name: CoblangOptSlot::O3.exe_name(),
            compile_json: CoblangOptSlot::O3.compile_json_name(),
            run_json: CoblangOptSlot::O3.run_json_name(),
            binary_size: o3_size,
            sandbox: &o3_dir,
            slot_env: &coblang_slot_env,
        },
        ctx,
    )?;

    let wasm = maybe_measure_companion_wasm(stem, &staged_cob, &src_bytes, &o2_out, &sandbox, ctx)?;

    Ok(BenchmarkWorkloadRow {
        stem: stem.clone(),
        cobc: cobc_state,
        gcobol: gcobol_state,
        coblang_o2,
        coblang_o3,
        wasm,
    })
}

/// Runs companion WebAssembly JIT/AOT/size measurements when `--wasm-mode` is active on a native host run.
///
/// # Arguments
///
/// * `stem` - Validated [`WorkloadStem`].
/// * `staged_cob` - Staged COBOL source filename.
/// * `src_bytes` - Raw workload source bytes.
/// * `native_o2_stdout` - Reference `stdout` produced by native `coblang -O2`.
/// * `sandbox` - Per-workload scratch directory.
/// * `ctx` - Suite execution context.
///
/// # Errors
///
/// Propagates compile, `wasmtime`, parity, or `hyperfine` errors.
fn maybe_measure_companion_wasm(
    stem: &WorkloadStem,
    staged_cob: &str,
    src_bytes: &[u8],
    native_o2_stdout: &str,
    sandbox: &Path,
    ctx: &SuiteExecContext<'_>,
) -> Result<Option<crate::domain::WasmWorkloadMetrics>> {
    match &ctx.wasm {
        ResolvedWasmToolchain::Inactive => Ok(None),
        ResolvedWasmToolchain::Active {
            wasmtime_bin,
            has_wasm_opt,
        } => {
            let wctx = WasmBenchContext {
                args: ctx.args,
                coblang_bin: &ctx.coblang_bin,
                wasmtime_bin,
                has_wasm_opt: *has_wasm_opt,
                hyperfine_bin: &ctx.hyperfine_bin,
                subproc_env: &ctx.subproc_env,
                fs: ctx.fs,
                runner: ctx.runner,
            };
            let (_, wmetrics) = measure_wasm_workload(
                stem,
                staged_cob,
                src_bytes,
                Some(native_o2_stdout),
                sandbox,
                &wctx,
            )?;
            Ok(Some(wmetrics))
        }
    }
}

/// Benchmarks one `.cob` workload when `--platform wasm32-wasip1` is the primary target leg.
///
/// # Arguments
///
/// * `stem` - Validated [`WorkloadStem`].
/// * `staged_cob` - Staged COBOL source filename.
/// * `src_bytes` - Raw workload source bytes.
/// * `sandbox` - Per-workload scratch directory.
/// * `ctx` - Suite execution context.
///
/// # Errors
///
/// Propagates compile, `wasmtime`, parity, or `hyperfine` errors.
fn benchmark_wasm_primary_workload(
    stem: &WorkloadStem,
    staged_cob: &str,
    src_bytes: &[u8],
    sandbox: &Path,
    ctx: &SuiteExecContext<'_>,
) -> Result<BenchmarkWorkloadRow> {
    let ResolvedWasmToolchain::Active {
        wasmtime_bin,
        has_wasm_opt,
    } = &ctx.wasm
    else {
        return Err(CoblangError::BenchmarkToolMissing {
            tool: coblang_common::BenchmarkToolRole::Wasmtime,
            reason: String::from(
                "`--platform wasm32-wasip1` requires WebAssembly execution enabled",
            ),
        });
    };
    let wctx = WasmBenchContext {
        args: ctx.args,
        coblang_bin: &ctx.coblang_bin,
        wasmtime_bin,
        has_wasm_opt: *has_wasm_opt,
        hyperfine_bin: &ctx.hyperfine_bin,
        subproc_env: &ctx.subproc_env,
        fs: ctx.fs,
        runner: ctx.runner,
    };
    let (wasm_out, wmetrics) =
        measure_wasm_workload(stem, staged_cob, src_bytes, None, sandbox, &wctx)?;
    let probe_input = OracleProbeInput {
        staged_cob,
        src_bytes,
        expected_stdout: &wasm_out,
        stem,
        sandbox,
    };
    let cobc_probe = probe_gnu_oracle_slot(GnuOracleKind::Cobc, &ctx.cobc, &probe_input, ctx)?;
    let gcob_probe = probe_gnu_oracle_slot(GnuOracleKind::Gcobol, &ctx.gcobol, &probe_input, ctx)?;
    let cobc_state = finish_gnu_oracle_slot(GnuOracleKind::Cobc, &cobc_probe, stem, ctx)?;
    let gcobol_state = finish_gnu_oracle_slot(GnuOracleKind::Gcobol, &gcob_probe, stem, ctx)?;

    let coblang_o3 = CompilerModeMetrics {
        compile: wmetrics.o3_jit.compile,
        execution: wmetrics.o3_aot_execution,
        binary_size: wmetrics.oz_raw_bytes,
    };
    Ok(BenchmarkWorkloadRow {
        stem: stem.clone(),
        cobc: cobc_state,
        gcobol: gcobol_state,
        coblang_o2: wmetrics.o2_jit,
        coblang_o3,
        wasm: Some(wmetrics),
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
            let _ignored = upsert_benchmark_table_in_markdown(md_label, &text, "| check |")?;
            Ok(LoadedMarkdownTarget::UpdateInPlace(text))
        }
        TableUpdateMode::CheckSynchronized => {
            let text = fs.read_to_string(&args.markdown_out)?;
            let _ignored = upsert_benchmark_table_in_markdown(md_label, &text, "| check |")?;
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
            upsert_benchmark_table_in_markdown(md_label, &md_text, &report.rendered_table)
                .and_then(|updated| fs.write_bytes(&args.markdown_out, updated.as_bytes()))?;
        }
        LoadedMarkdownTarget::CheckSynchronized(md_text) => {
            upsert_benchmark_table_in_markdown(md_label, &md_text, &report.rendered_table)
                .and_then(|expected| {
                    if expected != md_text {
                        return Err(CoblangError::BenchmarkMarkdownMarkers {
                            path: md_label.to_owned(),
                            message: String::from(
                                "BENCHMARKS.md table differs from freshly measured results",
                            ),
                        });
                    }
                    Ok(())
                })?;
        }
        LoadedMarkdownTarget::PrintOnly => {}
    }

    if let Some(json_path) = &args.json_out {
        let json_payload = render_benchmark_json(report);
        fs.write_bytes(json_path, json_payload.as_bytes())?;
    }
    Ok(())
}

/// Checks one observed `f64` ratio against `ceiling`, returning
/// [`CoblangError::BenchmarkRegressionExceeded`] when violated.
///
/// # Arguments
///
/// * `metric` - Ratchet category (`"workload-ratio"`, `"geomean-ratio"`, `"total-ratio"`, or `"o3-vs-o2"`).
/// * `workload` - Workload stem or aggregate label.
/// * `observed` - Measured speed ratio (`candidate / baseline`).
/// * `ceiling` - Configured [`SpeedupRatioCeiling`].
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkRegressionExceeded`] if `observed` exceeds `ceiling`.
fn check_observed_ratio_ceiling(
    metric: coblang_common::BenchmarkRegressionMetric,
    workload: &str,
    observed: f64,
    ceiling: SpeedupRatioCeiling,
) -> Result<()> {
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

/// Checks one `(candidate, baseline)` duration ratio against `ceiling`, returning
/// [`CoblangError::BenchmarkRegressionExceeded`] when violated.
///
/// # Arguments
///
/// * `metric` - Ratchet category.
/// * `workload` - Workload stem or `"TOTAL"` label.
/// * `candidate` - Measured candidate duration.
/// * `baseline` - Reference compiler duration.
/// * `ceiling` - Configured [`SpeedupRatioCeiling`].
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkRegressionExceeded`] if `candidate / baseline` exceeds `ceiling`.
fn check_ratio_ceiling(
    metric: coblang_common::BenchmarkRegressionMetric,
    workload: &str,
    candidate: Microseconds,
    baseline: Microseconds,
    ceiling: SpeedupRatioCeiling,
) -> Result<()> {
    check_observed_ratio_ceiling(metric, workload, candidate.ratio_over(baseline), ceiling)
}

/// Computes the execution geometric mean across `rows` for `(opt, oracle)` when every row is [`OracleSlotState::Measured`].
///
/// # Arguments
///
/// * `rows` - Measured workload rows.
/// * `opt` - Target [`CoblangOptSlot`].
/// * `oracle` - Target [`GnuOracleKind`].
#[must_use]
fn geomean_oracle_execution_if_complete(
    rows: &[BenchmarkWorkloadRow],
    opt: CoblangOptSlot,
    oracle: GnuOracleKind,
) -> Option<f64> {
    let mut gm = GeometricMeanStats::ZERO;
    for row in rows {
        let slot = match oracle {
            GnuOracleKind::Cobc => &row.cobc,
            GnuOracleKind::Gcobol => &row.gcobol,
        };
        let cand = match opt {
            CoblangOptSlot::O2 => row.coblang_o2.execution.median,
            CoblangOptSlot::O3 => row.coblang_o3.execution.median,
        };
        match slot {
            OracleSlotState::Measured(m) => gm.record_pair(cand, m.execution.median),
            OracleSlotState::Unavailable { .. } => return None,
        }
    }
    gm.geomean_ratio()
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

/// Evaluates all configured regression ratchets (`--max-workload-ratio`, `--max-geomean-ratio`,
/// `--max-total-ratio`, and `--require-o3-not-slower-than-o2-pct`) against `rows`.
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
                            coblang_common::BenchmarkRegressionMetric::WorkloadRatio,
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

    if let Some(gm_ceiling) = args.max_geomean_ratio {
        for oracle in [GnuOracleKind::Cobc, GnuOracleKind::Gcobol] {
            for opt in [CoblangOptSlot::O2, CoblangOptSlot::O3] {
                if let Some(observed_gm) = geomean_oracle_execution_if_complete(rows, opt, oracle) {
                    let label = format!("GEOMEAN ({} vs {})", opt.opt_flag(), oracle.binary_name());
                    check_observed_ratio_ceiling(
                        coblang_common::BenchmarkRegressionMetric::GeomeanRatio,
                        &label,
                        observed_gm,
                        gm_ceiling,
                    )?;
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
                    check_ratio_ceiling(
                        coblang_common::BenchmarkRegressionMetric::TotalRatio,
                        &label,
                        cand,
                        tot_oracle,
                        tot_ceiling,
                    )?;
                }
            }
        }
    }

    if let Some(o3_tol) = args.o3_vs_o2_tolerance {
        let ceiling = o3_tol.ceiling();
        for row in rows {
            check_ratio_ceiling(
                coblang_common::BenchmarkRegressionMetric::O3VsO2,
                row.stem.as_str(),
                row.coblang_o3.execution.median,
                row.coblang_o2.execution.median,
                ceiling,
            )?;
        }
    }
    verify_wasm_regression_ratchets(args, rows)
}

/// Evaluates WebAssembly-specific regression ratchets (`--require-wasm-o3-not-slower-than-o2-pct`
/// and `--max-wasm-oz-bytes`) across `rows`.
///
/// # Arguments
///
/// * `args` - Benchmark CLI configuration.
/// * `rows` - Measured workload rows.
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkRegressionExceeded`] when a WASM speed or size ceiling is exceeded.
fn verify_wasm_regression_ratchets(
    args: &BenchmarkCliArgs,
    rows: &[BenchmarkWorkloadRow],
) -> Result<()> {
    if let Some(wasm_tol) = args.wasm_o3_vs_o2_tolerance {
        let ceiling = wasm_tol.ceiling();
        for row in rows {
            if let Some(w) = &row.wasm {
                check_ratio_ceiling(
                    coblang_common::BenchmarkRegressionMetric::WasmO3JitVsO2,
                    row.stem.as_str(),
                    w.o3_jit.execution.median,
                    w.o2_jit.execution.median,
                    ceiling,
                )?;
                check_ratio_ceiling(
                    coblang_common::BenchmarkRegressionMetric::WasmO3AotVsO2,
                    row.stem.as_str(),
                    w.o3_aot_execution.median,
                    w.o2_jit.execution.median,
                    ceiling,
                )?;
            }
        }
    }
    if let Some(max_oz) = args.max_wasm_oz_bytes {
        for row in rows {
            if let Some(w) = &row.wasm
                && w.oz_raw_bytes.as_u64() > max_oz.as_u64()
            {
                return Err(CoblangError::BenchmarkRegressionExceeded {
                    metric: coblang_common::BenchmarkRegressionMetric::WasmOzBytes,
                    workload: row.stem.as_str().to_owned(),
                    observed_ratio: format!("{} B", w.oz_raw_bytes.as_u64()),
                    ceiling_ratio: format!("{} B", max_oz.as_u64()),
                });
            }
        }
    }
    Ok(())
}

/// Resolves and calibrates `coblang`, `hyperfine`, `cobc`, and `gcobol`, returning `(SuiteExecContext, coblang_version)`.
///
/// # Arguments
///
/// * `args` - Validated [`BenchmarkCliArgs`].
/// * `env` - [`ToolSearchEnv`] search paths and ambient environment.
/// * `fs` - [`BenchmarkFsPort`] implementation.
/// * `runner` - [`BenchmarkProcessPort`] implementation.
///
/// # Errors
///
/// Returns [`CoblangError`] if required tools are missing or `--version` calibration fails.
fn prepare_suite_exec_context<'a>(
    args: &'a BenchmarkCliArgs,
    env: &ToolSearchEnv,
    fs: &'a dyn BenchmarkFsPort,
    runner: &'a dyn BenchmarkProcessPort,
) -> Result<(SuiteExecContext<'a>, String)> {
    let coblang_bin = env.resolve_binary(
        coblang_common::BenchmarkToolRole::Coblang,
        "coblang",
        args.coblang_bin.as_deref(),
        fs,
    )?;
    let hyperfine_bin = env.resolve_binary(
        coblang_common::BenchmarkToolRole::Hyperfine,
        "hyperfine",
        args.hyperfine_bin.as_deref(),
        fs,
    )?;
    let subproc_env = build_subprocess_env(args, &coblang_bin, env);
    let cobc_env = build_oracle_subprocess_env_for_os(
        &subproc_env,
        GnuOracleKind::Cobc,
        env,
        crate::HOST_OS_FAMILY,
    );
    let gcobol_env = build_oracle_subprocess_env_for_os(
        &subproc_env,
        GnuOracleKind::Gcobol,
        env,
        crate::HOST_OS_FAMILY,
    );

    let coblang_version = calibrate_compiler_version(
        coblang_common::BenchmarkToolRole::Coblang,
        &coblang_bin,
        &args.work_dir,
        &subproc_env,
        runner,
    )?;

    let cobc = resolve_gnu_oracle(
        &OracleResolveRequest {
            kind: GnuOracleKind::Cobc,
            mode: args.cobc_mode,
            explicit: args.cobc_bin.as_deref(),
            cwd: &args.work_dir,
            oracle_env: &cobc_env,
        },
        env,
        fs,
        runner,
    )?;
    let gcobol = resolve_gnu_oracle(
        &OracleResolveRequest {
            kind: GnuOracleKind::Gcobol,
            mode: args.gcobol_mode,
            explicit: args.gcobol_bin.as_deref(),
            cwd: &args.work_dir,
            oracle_env: &gcobol_env,
        },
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
            tool: coblang_common::BenchmarkToolRole::CobcOrGcobol,
            reason: String::from(
                "neither GnuCOBOL (`cobc`) nor GCC COBOL (`gcobol`) was found on PATH",
            ),
        });
    }

    let platform = args
        .platform_override
        .unwrap_or_else(BenchmarkHostPlatform::current_host);
    let wasm = resolve_wasm_toolchain(args, platform, &subproc_env, env, fs, runner)?;

    Ok((
        SuiteExecContext {
            args,
            coblang_bin,
            hyperfine_bin,
            cobc,
            gcobol,
            wasm,
            platform,
            subproc_env,
            cobc_env,
            gcobol_env,
            companion_files: Vec::new(),
            fs,
            runner,
        },
        coblang_version,
    ))
}

/// Extracts the LLVM/MLIR major version token from a `coblang --version` banner, or `"unknown"`.
///
/// # Arguments
///
/// * `coblang_version` - Calibrated `coblang --version` line (e.g. `"... [MLIR/LLVM 20]"`).
#[must_use]
pub fn extract_llvm_version_from_banner(coblang_version: &str) -> &str {
    coblang_version
        .split_once("[MLIR/LLVM ")
        .and_then(|(_, rest)| rest.split_once(']'))
        .map(|(ver, _)| ver.trim())
        .filter(|ver| !ver.is_empty())
        .unwrap_or("unknown")
}

/// Builds [`RunnerHardwareMetadata`] when ambient host or CI telemetry variables are present.
///
/// Recognizes `COBLANG_BENCH_OS_VERSION` (or GitHub Actions `ImageOS` / `RUNNER_OS`),
/// `COBLANG_BENCH_CPU_MODEL`, `COBLANG_BENCH_LOGICAL_CORES`, and `COBLANG_BENCH_HYPERFINE_VERSION`.
/// Returns `None` when none of the OS-identifying ambient variables are set.
///
/// # Arguments
///
/// * `platform` - Resolved [`BenchmarkHostPlatform`].
/// * `coblang_version` - Calibrated `coblang --version` banner.
/// * `env` - [`ToolSearchEnv`] holding ambient `(KEY, VALUE)` pairs.
#[must_use]
pub fn detect_ambient_hardware_metadata(
    platform: BenchmarkHostPlatform,
    coblang_version: &str,
    env: &ToolSearchEnv,
) -> Option<RunnerHardwareMetadata> {
    let os_raw = env
        .get_env("COBLANG_BENCH_OS_VERSION")
        .or_else(|| env.get_env("ImageOS"))
        .or_else(|| env.get_env("RUNNER_OS"))?;
    let cpu_raw = env
        .get_env("COBLANG_BENCH_CPU_MODEL")
        .unwrap_or_else(|| platform.target_triple());
    let cores = env
        .get_env("COBLANG_BENCH_LOGICAL_CORES")
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .unwrap_or(1);
    let hf_raw = env
        .get_env("COBLANG_BENCH_HYPERFINE_VERSION")
        .unwrap_or("hyperfine");
    let llvm_ver = extract_llvm_version_from_banner(coblang_version);
    RunnerHardwareMetadata::try_new(os_raw, cpu_raw, cores, llvm_ver, hf_raw).ok()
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

    let (mut ctx, coblang_version) = prepare_suite_exec_context(args, env, fs, runner)?;
    let (effective_suite_dir, enterprise_loc_opt) = match args.tier {
        BenchmarkSuiteTier::Standard => (args.suite_dir.clone(), None),
        BenchmarkSuiteTier::Enterprise => {
            let mat = materialize_enterprise_suite(
                &args.work_dir.join("enterprise-suite"),
                EnterpriseLocTarget::DEFAULT_250K,
                fs,
            )?;
            ctx.companion_files = mat.companion_files;
            (mat.suite_dir, Some(mat.expanded_stress_01_loc))
        }
    };
    let workloads =
        collect_suite_workloads(&effective_suite_dir, args.suite_filter.as_deref(), fs)?;
    let cobc_header = oracle_header_label(&ctx.cobc).to_owned();
    let gcobol_header = oracle_header_label(&ctx.gcobol).to_owned();

    let mut rows = Vec::with_capacity(workloads.len());
    for (source_path, stem) in &workloads {
        rows.push(benchmark_single_workload(source_path, stem, &ctx)?);
    }

    verify_regression_ratchets(args, &rows)?;

    let platform = ctx.platform;
    let hardware = detect_ambient_hardware_metadata(platform, &coblang_version, env);
    let table_meta = BenchmarkTableMeta {
        platform,
        coblang_version: &coblang_version,
        cobc_header: &cobc_header,
        gcobol_header: &gcobol_header,
    };
    let mut rendered_table = render_benchmark_table_with_meta(&rows, &table_meta);
    if let Some(exp_loc) = enterprise_loc_opt {
        rendered_table.push_str(&render_enterprise_telemetry_markdown(
            &rows,
            exp_loc,
            &cobc_header,
            &gcobol_header,
        ));
    }
    let report = BenchmarkSuiteReport {
        platform,
        hardware,
        coblang_version,
        cobc_header,
        gcobol_header,
        rows,
        rendered_table,
    };

    persist_benchmark_outputs(args, &md_label, md_target, &report, fs)?;
    Ok(report)
}
