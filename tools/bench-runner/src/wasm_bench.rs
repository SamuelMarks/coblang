//! WebAssembly (`wasm32-wasip1`) JIT, Cranelift `.cwasm` AOT, and `-Oz` `.wasm` / `.wasm.gz`
//! binary-size differential benchmark orchestration for `coblang-bench`.

use std::path::{Path, PathBuf};

use coblang_common::{CoblangError, Result};

use crate::domain::{
    BenchmarkHostPlatform, ByteSize, CompilerAvailabilityMode, CompilerModeMetrics, SampleStats,
    WasmWorkloadMetrics, WorkloadStem,
};
use crate::gzip_size::measure_gzip_compressed_size;
use crate::hyperfine_json::parse_hyperfine_json;
use crate::ports::{BenchCommandSpec, BenchmarkFsPort, BenchmarkProcessPort, ToolSearchEnv};
use crate::runner::{BenchmarkCliArgs, format_hyperfine_command, run_checked_stdout};

/// Resolved active or inactive state of the host WebAssembly benchmark runtime (`wasmtime` + optional `wasm-opt`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedWasmToolchain {
    /// `wasmtime` was resolved and calibrated via `wasmtime --version`.
    Active {
        /// Verified `wasmtime` executable path.
        wasmtime_bin: PathBuf,
        /// `true` when Binaryen `wasm-opt` is available on `PATH` or `COBLANG_WASM_OPT`.
        has_wasm_opt: bool,
    },
    /// WebAssembly benchmarking is inactive (`Disabled` or `AutoDetect` without `wasmtime`).
    Inactive,
}

/// Computes the effective [`CompilerAvailabilityMode`] for WebAssembly benchmarking, promoting
/// `--platform wasm32-wasip1` to `Required` unless `--wasm-mode disabled` was explicitly passed.
///
/// # Arguments
///
/// * `args` - Parsed [`BenchmarkCliArgs`].
/// * `platform` - Target [`BenchmarkHostPlatform`].
#[must_use]
pub fn effective_wasm_mode(
    args: &BenchmarkCliArgs,
    platform: BenchmarkHostPlatform,
) -> CompilerAvailabilityMode {
    if platform == BenchmarkHostPlatform::Wasm32Wasip1
        && args.wasm_mode != CompilerAvailabilityMode::Disabled
    {
        CompilerAvailabilityMode::Required
    } else {
        args.wasm_mode
    }
}

/// Resolves and calibrates `wasmtime` (and probes `wasm-opt`) according to [`effective_wasm_mode`].
///
/// # Arguments
///
/// * `args` - Validated benchmark CLI options.
/// * `platform` - Active [`BenchmarkHostPlatform`].
/// * `subproc_env` - Sanitized subprocess environment pairs.
/// * `env` - [`ToolSearchEnv`] binary search context.
/// * `fs` - [`BenchmarkFsPort`] filesystem adapter.
/// * `runner` - [`BenchmarkProcessPort`] process execution adapter.
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkToolMissing`] when `wasmtime` is required (or explicitly
/// overridden via `--wasmtime-bin` / `COBLANG_WASMTIME`) and missing or uncalibratable.
pub fn resolve_wasm_toolchain(
    args: &BenchmarkCliArgs,
    platform: BenchmarkHostPlatform,
    subproc_env: &[(String, String)],
    env: &ToolSearchEnv,
    fs: &dyn BenchmarkFsPort,
    runner: &dyn BenchmarkProcessPort,
) -> Result<ResolvedWasmToolchain> {
    let mode = effective_wasm_mode(args, platform);
    let wt_override = env.resolve_oracle_override_for_os(
        "COBLANG_WASMTIME",
        args.wasmtime_bin.as_deref(),
        crate::HOST_OS_FAMILY,
    );
    let wasmtime_bin = match mode {
        CompilerAvailabilityMode::Disabled => return Ok(ResolvedWasmToolchain::Inactive),
        CompilerAvailabilityMode::Required => env.resolve_binary(
            coblang_common::BenchmarkToolRole::Wasmtime,
            "wasmtime",
            wt_override.as_deref(),
            fs,
        )?,
        CompilerAvailabilityMode::AutoDetect => {
            if wt_override.is_some() {
                env.resolve_binary(
                    coblang_common::BenchmarkToolRole::Wasmtime,
                    "wasmtime",
                    wt_override.as_deref(),
                    fs,
                )?
            } else {
                let Ok(found) = env.resolve_binary(
                    coblang_common::BenchmarkToolRole::Wasmtime,
                    "wasmtime",
                    None,
                    fs,
                ) else {
                    return Ok(ResolvedWasmToolchain::Inactive);
                };
                found
            }
        }
    };

    let ver_spec = BenchCommandSpec {
        program: wasmtime_bin.clone(),
        args: vec![String::from("--version")],
        cwd: args.work_dir.clone(),
        env: subproc_env.to_vec(),
        timeout: crate::domain::BenchmarkTimeoutMs::TEN_SECONDS,
    };
    let Ok(banner) = run_checked_stdout(&ver_spec, "wasmtime", runner) else {
        return Err(CoblangError::BenchmarkToolMissing {
            tool: coblang_common::BenchmarkToolRole::Wasmtime,
            reason: format!("failed to execute `{} --version`", wasmtime_bin.display()),
        });
    };
    if banner.trim().is_empty() {
        return Err(CoblangError::BenchmarkToolMissing {
            tool: coblang_common::BenchmarkToolRole::Wasmtime,
            reason: format!(
                "`{} --version` produced empty output",
                wasmtime_bin.display()
            ),
        });
    }

    let opt_override =
        env.resolve_oracle_override_for_os("COBLANG_WASM_OPT", None, crate::HOST_OS_FAMILY);
    let has_wasm_opt = env
        .resolve_binary(
            coblang_common::BenchmarkToolRole::WasmOpt,
            "wasm-opt",
            opt_override.as_deref(),
            fs,
        )
        .is_ok();
    Ok(ResolvedWasmToolchain::Active {
        wasmtime_bin,
        has_wasm_opt,
    })
}

/// Builds `wasmtime run` CLI arguments for either JIT `.wasm` or `--allow-precompiled` `.cwasm` AOT execution.
///
/// # Arguments
///
/// * `artifact_name` - Filename inside the slot directory (`"coblang_wasm_o2.wasm"`, `"coblang_wasm_o3.cwasm"`, etc.).
/// * `precompiled_aot` - `true` when executing a Cranelift `.cwasm` AOT artifact (`--allow-precompiled`).
#[must_use]
pub fn build_wasmtime_bench_run_args(artifact_name: &str, precompiled_aot: bool) -> Vec<String> {
    let mut args = vec![
        String::from("run"),
        String::from("-C"),
        String::from("cache=n"),
    ];
    if precompiled_aot {
        args.push(String::from("--allow-precompiled"));
    }
    args.extend([
        String::from("-W"),
        String::from("tail-call=y"),
        String::from("-W"),
        String::from("simd=y"),
        String::from("-W"),
        String::from("relaxed-simd=y"),
        String::from("--dir=."),
        String::from("--"),
        artifact_name.to_owned(),
    ]);
    args
}

/// Shared execution inputs passed to [`measure_wasm_workload`].
#[derive(Debug)]
pub struct WasmBenchContext<'a> {
    /// Validated benchmark CLI options.
    pub args: &'a BenchmarkCliArgs,
    /// Verified `coblang` compiler binary path.
    pub coblang_bin: &'a Path,
    /// Verified `wasmtime` runtime binary path.
    pub wasmtime_bin: &'a Path,
    /// Whether `-fwasm-opt` is enabled (`wasm-opt` detected).
    pub has_wasm_opt: bool,
    /// Verified `hyperfine` timing harness path.
    pub hyperfine_bin: &'a Path,
    /// Sanitized subprocess environment pairs.
    pub subproc_env: &'a [(String, String)],
    /// Filesystem port.
    pub fs: &'a dyn BenchmarkFsPort,
    /// Process execution port.
    pub runner: &'a dyn BenchmarkProcessPort,
}

/// Compiles, parity-verifies, and `hyperfine`-benchmarks WASM `-O2` (JIT), WASM `-O3 +simd128 +lto`
/// (JIT & Cranelift `.cwasm` AOT), and WASM `-Oz +lto` (raw `.wasm` & gzip `.wasm.gz` sizes).
///
/// Returns `(verified_stdout, WasmWorkloadMetrics)`.
///
/// # Arguments
///
/// * `stem` - Workload identifier.
/// * `staged_cob` - Staged COBOL source filename (`"workload.cob"`).
/// * `src_bytes` - Raw COBOL workload bytes.
/// * `expected_stdout` - Optional native `coblang -O2` reference `stdout` for differential parity.
/// * `sandbox` - Per-workload root scratch directory.
/// * `wctx` - [`WasmBenchContext`] holding tool binaries and ports.
///
/// # Errors
///
/// Returns [`CoblangError`] on compile/AOT/run failure, `stdout` parity mismatch, or `hyperfine` error.
pub fn measure_wasm_workload(
    stem: &WorkloadStem,
    staged_cob: &str,
    src_bytes: &[u8],
    expected_stdout: Option<&str>,
    sandbox: &Path,
    wctx: &WasmBenchContext<'_>,
) -> Result<(String, WasmWorkloadMetrics)> {
    let opt_flag = if wctx.has_wasm_opt {
        "-fwasm-opt"
    } else {
        "-fno-wasm-opt"
    };
    let o2_dir = stage_wasm_slot(sandbox, "slot_wasm_o2", staged_cob, src_bytes, wctx.fs)?;
    let o2_cmp_args = vec![
        String::from("-x"),
        String::from("-free"),
        String::from("--target=wasm32-wasip1"),
        String::from("-O2"),
        String::from("-fno-wasm-opt"),
        staged_cob.to_owned(),
        String::from("-o"),
        String::from("coblang_wasm_o2.wasm"),
    ];
    let (o2_stdout, o2_raw) =
        compile_and_probe_wasm_jit(&o2_cmp_args, "coblang_wasm_o2.wasm", &o2_dir, wctx)?;
    let o2_size = ByteSize::from_raw(u64::try_from(o2_raw.len()).unwrap_or(u64::MAX));
    if let Some(exp) = expected_stdout
        && o2_stdout != exp
    {
        return Err(CoblangError::BenchmarkParityMismatch {
            workload: stem.as_str().to_owned(),
            details: format!(
                "wasm32-wasip1 -O2 stdout `{}` != native coblang stdout `{}`",
                o2_stdout.trim(),
                exp.trim()
            ),
        });
    }

    let (o3_dir, o3_cmp_args, o3_size, cwasm_bytes) = probe_wasm_o3_jit_and_aot(
        stem, staged_cob, src_bytes, opt_flag, &o2_stdout, sandbox, wctx,
    )?;
    let (oz_raw_bytes, oz_gzip_bytes) = probe_wasm_oz_sizes_and_parity(
        stem, staged_cob, src_bytes, opt_flag, &o2_stdout, sandbox, wctx,
    )?;

    let o2_jit = time_wasm_slot(
        &o2_cmp_args,
        "coblang_wasm_o2.wasm",
        false,
        ("compile_wasm_o2.json", "run_wasm_o2_jit.json"),
        o2_size,
        &o2_dir,
        wctx,
    )?;
    let o3_jit = time_wasm_slot(
        &o3_cmp_args,
        "coblang_wasm_o3.wasm",
        false,
        ("compile_wasm_o3.json", "run_wasm_o3_jit.json"),
        o3_size,
        &o3_dir,
        wctx,
    )?;
    let aot_run_cmd = format_hyperfine_command(
        wctx.wasmtime_bin,
        &build_wasmtime_bench_run_args("coblang_wasm_o3.cwasm", true),
    );
    let o3_aot_execution = run_wasm_hyperfine("run_wasm_o3_aot.json", &aot_run_cmd, &o3_dir, wctx)?;

    Ok((
        o2_stdout,
        WasmWorkloadMetrics {
            o2_jit,
            o3_jit,
            o3_aot_execution,
            cwasm_aot_bytes: cwasm_bytes,
            oz_raw_bytes,
            oz_gzip_bytes,
        },
    ))
}

/// Stages an isolated per-slot WebAssembly benchmark directory containing `staged_cob`.
///
/// # Arguments
///
/// * `sandbox` - Per-workload root directory.
/// * `subdir` - Slot subdirectory name.
/// * `staged_cob` - COBOL source filename.
/// * `src_bytes` - Raw COBOL source bytes.
/// * `fs` - Filesystem port.
///
/// # Errors
///
/// Propagates directory creation or file write errors.
fn stage_wasm_slot(
    sandbox: &Path,
    subdir: &str,
    staged_cob: &str,
    src_bytes: &[u8],
    fs: &dyn BenchmarkFsPort,
) -> Result<PathBuf> {
    let dir = sandbox.join(subdir);
    fs.create_dir_all(&dir)?;
    fs.write_bytes(&dir.join(staged_cob), src_bytes)?;
    Ok(dir)
}

/// Compiles one `.wasm` target and runs it once under `wasmtime run` (JIT), returning `(stdout, wasm_bytes)`.
///
/// # Arguments
///
/// * `compile_args` - `coblang` CLI arguments producing `wasm_name`.
/// * `wasm_name` - Emitted `.wasm` filename inside `slot_dir`.
/// * `slot_dir` - Isolated slot sandbox directory.
/// * `wctx` - [`WasmBenchContext`] holding tool binaries and ports.
///
/// # Errors
///
/// Propagates compilation, `.wasm` read, or `wasmtime run` execution errors.
fn compile_and_probe_wasm_jit(
    compile_args: &[String],
    wasm_name: &str,
    slot_dir: &Path,
    wctx: &WasmBenchContext<'_>,
) -> Result<(String, Vec<u8>)> {
    let cmp_spec = BenchCommandSpec {
        program: wctx.coblang_bin.to_path_buf(),
        args: compile_args.to_vec(),
        cwd: slot_dir.to_path_buf(),
        env: wctx.subproc_env.to_vec(),
        timeout: wctx.args.timeout,
    };
    let _ignored = run_checked_stdout(&cmp_spec, wasm_name, wctx.runner)?;
    let raw_bytes = wctx.fs.read_bytes(&slot_dir.join(wasm_name))?;
    let run_spec = BenchCommandSpec {
        program: wctx.wasmtime_bin.to_path_buf(),
        args: build_wasmtime_bench_run_args(wasm_name, false),
        cwd: slot_dir.to_path_buf(),
        env: wctx.subproc_env.to_vec(),
        timeout: wctx.args.timeout,
    };
    let stdout = run_checked_stdout(&run_spec, wasm_name, wctx.runner)?;
    Ok((stdout, raw_bytes))
}

/// Compiles `-O3 -msimd128 -mtail-call -flto=thin`, verifies JIT `stdout` parity, precompiles
/// Cranelift `.cwasm` AOT via `wasmtime compile`, and verifies AOT `stdout` parity.
///
/// # Arguments
///
/// * `stem` - Workload identifier.
/// * `staged_cob` - Staged COBOL source filename.
/// * `src_bytes` - Raw COBOL source bytes.
/// * `opt_flag` - `"-fwasm-opt"` or `"-fno-wasm-opt"`.
/// * `ref_stdout` - Reference `stdout` from WASM `-O2`.
/// * `sandbox` - Per-workload root directory.
/// * `wctx` - [`WasmBenchContext`] holding tool binaries and ports.
///
/// # Errors
///
/// Returns [`CoblangError`] on compile/AOT/run failure or `stdout` parity mismatch.
fn probe_wasm_o3_jit_and_aot(
    stem: &WorkloadStem,
    staged_cob: &str,
    src_bytes: &[u8],
    opt_flag: &str,
    ref_stdout: &str,
    sandbox: &Path,
    wctx: &WasmBenchContext<'_>,
) -> Result<(PathBuf, Vec<String>, ByteSize, ByteSize)> {
    let o3_dir = stage_wasm_slot(sandbox, "slot_wasm_o3", staged_cob, src_bytes, wctx.fs)?;
    let o3_cmp_args = vec![
        String::from("-x"),
        String::from("-free"),
        String::from("--target=wasm32-wasip1"),
        String::from("-O3"),
        String::from("-msimd128"),
        String::from("-mtail-call"),
        String::from("-flto=thin"),
        String::from(opt_flag),
        staged_cob.to_owned(),
        String::from("-o"),
        String::from("coblang_wasm_o3.wasm"),
    ];
    let (o3_jit_out, o3_raw) =
        compile_and_probe_wasm_jit(&o3_cmp_args, "coblang_wasm_o3.wasm", &o3_dir, wctx)?;
    if o3_jit_out != ref_stdout {
        return Err(CoblangError::BenchmarkParityMismatch {
            workload: stem.as_str().to_owned(),
            details: format!(
                "wasm32-wasip1 -O3 JIT stdout `{}` != reference stdout `{}`",
                o3_jit_out.trim(),
                ref_stdout.trim()
            ),
        });
    }
    let o3_size = ByteSize::from_raw(u64::try_from(o3_raw.len()).unwrap_or(u64::MAX));

    let aot_cmp = BenchCommandSpec {
        program: wctx.wasmtime_bin.to_path_buf(),
        args: vec![
            String::from("compile"),
            String::from("-W"),
            String::from("tail-call=y"),
            String::from("-W"),
            String::from("simd=y"),
            String::from("-W"),
            String::from("relaxed-simd=y"),
            String::from("coblang_wasm_o3.wasm"),
            String::from("-o"),
            String::from("coblang_wasm_o3.cwasm"),
        ],
        cwd: o3_dir.clone(),
        env: wctx.subproc_env.to_vec(),
        timeout: wctx.args.timeout,
    };
    let _ignored = run_checked_stdout(&aot_cmp, "coblang_wasm_o3.cwasm", wctx.runner)?;
    let cwasm_raw = wctx.fs.read_bytes(&o3_dir.join("coblang_wasm_o3.cwasm"))?;
    let cwasm_bytes = ByteSize::from_raw(u64::try_from(cwasm_raw.len()).unwrap_or(u64::MAX));

    let aot_run = BenchCommandSpec {
        program: wctx.wasmtime_bin.to_path_buf(),
        args: build_wasmtime_bench_run_args("coblang_wasm_o3.cwasm", true),
        cwd: o3_dir.clone(),
        env: wctx.subproc_env.to_vec(),
        timeout: wctx.args.timeout,
    };
    let aot_out = run_checked_stdout(&aot_run, "coblang_wasm_o3.cwasm", wctx.runner)?;
    if aot_out != ref_stdout {
        return Err(CoblangError::BenchmarkParityMismatch {
            workload: stem.as_str().to_owned(),
            details: format!(
                "wasm32-wasip1 .cwasm AOT stdout `{}` != reference stdout `{}`",
                aot_out.trim(),
                ref_stdout.trim()
            ),
        });
    }
    Ok((o3_dir, o3_cmp_args, o3_size, cwasm_bytes))
}

/// Compiles `-Oz -flto`, verifies `stdout` parity under `wasmtime`, and measures raw `.wasm` and
/// RFC 1952 gzip `.wasm.gz` byte sizes.
///
/// # Arguments
///
/// * `stem` - Workload identifier.
/// * `staged_cob` - Staged COBOL source filename.
/// * `src_bytes` - Raw COBOL source bytes.
/// * `opt_flag` - `"-fwasm-opt"` or `"-fno-wasm-opt"`.
/// * `ref_stdout` - Reference `stdout` from WASM `-O2`.
/// * `sandbox` - Per-workload root directory.
/// * `wctx` - [`WasmBenchContext`] holding tool binaries and ports.
///
/// # Errors
///
/// Returns [`CoblangError`] on compile/run failure or `stdout` parity mismatch.
fn probe_wasm_oz_sizes_and_parity(
    stem: &WorkloadStem,
    staged_cob: &str,
    src_bytes: &[u8],
    opt_flag: &str,
    ref_stdout: &str,
    sandbox: &Path,
    wctx: &WasmBenchContext<'_>,
) -> Result<(ByteSize, ByteSize)> {
    let oz_dir = stage_wasm_slot(sandbox, "slot_wasm_oz", staged_cob, src_bytes, wctx.fs)?;
    let oz_cmp_args = vec![
        String::from("-x"),
        String::from("-free"),
        String::from("--target=wasm32-wasip1"),
        String::from("-Oz"),
        String::from("-flto"),
        String::from(opt_flag),
        staged_cob.to_owned(),
        String::from("-o"),
        String::from("coblang_wasm_oz.wasm"),
    ];
    let (oz_out, oz_raw) =
        compile_and_probe_wasm_jit(&oz_cmp_args, "coblang_wasm_oz.wasm", &oz_dir, wctx)?;
    if oz_out != ref_stdout {
        return Err(CoblangError::BenchmarkParityMismatch {
            workload: stem.as_str().to_owned(),
            details: format!(
                "wasm32-wasip1 -Oz stdout `{}` != reference stdout `{}`",
                oz_out.trim(),
                ref_stdout.trim()
            ),
        });
    }
    let raw_sz = ByteSize::from_raw(u64::try_from(oz_raw.len()).unwrap_or(u64::MAX));
    let gz_sz = measure_gzip_compressed_size(&oz_raw);
    Ok((raw_sz, gz_sz))
}

/// Runs `hyperfine` over `command_str` in `slot_dir` and parses its exported JSON telemetry.
///
/// # Arguments
///
/// * `json_name` - Exported JSON filename inside `slot_dir`.
/// * `command_str` - Command string timed by `hyperfine --shell=none`.
/// * `slot_dir` - Slot working directory.
/// * `wctx` - [`WasmBenchContext`] holding tool binaries and ports.
///
/// # Errors
///
/// Propagates `hyperfine` execution or JSON parse failures.
fn run_wasm_hyperfine(
    json_name: &str,
    command_str: &str,
    slot_dir: &Path,
    wctx: &WasmBenchContext<'_>,
) -> Result<SampleStats> {
    let json_path = slot_dir.join(json_name);
    let spec = BenchCommandSpec {
        program: wctx.hyperfine_bin.to_path_buf(),
        args: vec![
            String::from("--shell=none"),
            String::from("--warmup"),
            wctx.args.warmup_runs.get().to_string(),
            String::from("--runs"),
            wctx.args.measured_runs.get().to_string(),
            String::from("--export-json"),
            json_path.display().to_string(),
            command_str.to_owned(),
        ],
        cwd: slot_dir.to_path_buf(),
        env: wctx.subproc_env.to_vec(),
        timeout: wctx
            .args
            .timeout
            .for_hyperfine_batch(wctx.args.warmup_runs, wctx.args.measured_runs),
    };
    let _ignored = run_checked_stdout(&spec, json_name, wctx.runner)?;
    let raw_json = wctx.fs.read_to_string(&json_path)?;
    parse_hyperfine_json(&json_path.display().to_string(), &raw_json)
}

/// Measures warm compilation and `wasmtime run` execution via `hyperfine` for one WASM slot.
///
/// # Arguments
///
/// * `compile_args` - `coblang` compilation arguments.
/// * `artifact_name` - Compiled `.wasm` or `.cwasm` filename inside `slot_dir`.
/// * `precompiled_aot` - `true` when `artifact_name` is `.cwasm`.
/// * `json_names` - `(compile_json_name, run_json_name)` pair.
/// * `binary_size` - Measured `.wasm` binary size.
/// * `slot_dir` - Slot working directory.
/// * `wctx` - [`WasmBenchContext`] holding tool binaries and ports.
///
/// # Errors
///
/// Propagates `hyperfine` execution or JSON parse errors.
fn time_wasm_slot(
    compile_args: &[String],
    artifact_name: &str,
    precompiled_aot: bool,
    json_names: (&str, &str),
    binary_size: ByteSize,
    slot_dir: &Path,
    wctx: &WasmBenchContext<'_>,
) -> Result<CompilerModeMetrics> {
    let cmp_cmd = format_hyperfine_command(wctx.coblang_bin, compile_args);
    let compile = run_wasm_hyperfine(json_names.0, &cmp_cmd, slot_dir, wctx)?;
    let run_cmd = format_hyperfine_command(
        wctx.wasmtime_bin,
        &build_wasmtime_bench_run_args(artifact_name, precompiled_aot),
    );
    let execution = run_wasm_hyperfine(json_names.1, &run_cmd, slot_dir, wctx)?;
    Ok(CompilerModeMetrics {
        compile,
        execution,
        binary_size,
    })
}
