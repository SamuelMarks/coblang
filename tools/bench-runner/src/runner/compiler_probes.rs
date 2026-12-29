//! Cohesive `compiler_probes` submodule for `runner`.

use super::suite_execution::{benchmark_wasm_primary_workload, maybe_measure_companion_wasm};
use super::{
    BenchmarkCliArgs, OracleProbeInput, OracleResolveRequest, ProbedOracleSlot, ResolvedOracle,
    SlotMeasureSpec, SuiteExecContext, run_checked_stdout,
};
use crate::domain::{
    BenchmarkHostPlatform, BenchmarkTimeoutMs, BenchmarkWorkloadRow, ByteSize, CoblangOptSlot,
    CompilerAvailabilityMode, CompilerModeMetrics, GnuOracleKind, OracleSlotState, SampleStats,
    WorkloadStem,
};
use crate::enterprise::{
    ENTERPRISE_SORT_MEMORY_BYTES, EnterpriseCompanionFile, STRESS_03_STEM,
    format_self_exe_env_value,
};
use crate::hyperfine_json::parse_hyperfine_json;
use crate::ports::{BenchCommandSpec, BenchmarkFsPort, BenchmarkProcessPort, ToolSearchEnv};
use coblang_common::{CoblangError, Result, TargetOsFamily};
use std::path::{Path, PathBuf};

impl SuiteExecContext<'_> {
    /// Returns the isolated subprocess environment vector corresponding to `kind`.
    ///
    /// # Arguments
    ///
    /// * `kind` - Target [`GnuOracleKind`].
    pub(super) fn oracle_env(&self, kind: GnuOracleKind) -> &[(String, String)] {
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
pub(super) fn calibrate_compiler_version(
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
pub(super) fn resolve_gnu_oracle(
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
pub(super) fn build_subprocess_env(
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
pub(super) fn prepend_env_list_var(
    pairs: &mut Vec<(String, String)>,
    key: &str,
    prefix: &str,
    sep: char,
) {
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
pub(super) fn collect_suite_workloads(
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
pub(super) fn compile_and_probe_once(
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
pub(super) fn measure_with_hyperfine(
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
        timeout: ctx
            .args
            .timeout
            .for_hyperfine_batch(ctx.args.warmup_runs, ctx.args.measured_runs),
    };
    let _ignored = run_checked_stdout(&spec, json_name, ctx.runner)?;
    let raw_json = ctx.fs.read_to_string(&json_path)?;
    parse_hyperfine_json(&json_path.display().to_string(), &raw_json)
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
pub(super) fn measure_compiler_slot(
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
pub(super) fn stage_slot_sandbox(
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

/// Extends `base_env` with workload-specific runtime bounds (`COB_SORT_MEMORY=4194304` on `stress_03`).
///
/// # Arguments
///
/// * `base_env` - Base per-compiler environment slice.
/// * `stem` - Active [`WorkloadStem`].
pub(super) fn build_workload_slot_env(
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
pub(super) fn probe_gnu_oracle_slot<'a>(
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
pub(super) fn finish_gnu_oracle_slot(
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
pub(super) fn benchmark_single_workload(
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
