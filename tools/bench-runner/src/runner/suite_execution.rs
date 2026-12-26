//! Cohesive `suite_execution` submodule for `runner`.

use super::compiler_probes::{
    benchmark_single_workload, build_subprocess_env, calibrate_compiler_version,
    collect_suite_workloads, finish_gnu_oracle_slot, probe_gnu_oracle_slot, resolve_gnu_oracle,
};
use super::{
    BenchmarkCliArgs, LoadedMarkdownTarget, OracleProbeInput, OracleResolveRequest, ResolvedOracle,
    SuiteExecContext, build_oracle_subprocess_env_for_os,
};
use crate::domain::{
    BenchmarkHostPlatform, BenchmarkSuiteReport, BenchmarkSuiteTier, BenchmarkWorkloadRow,
    CoblangOptSlot, CompilerAvailabilityMode, CompilerModeMetrics, GeometricMeanStats,
    GnuOracleKind, Microseconds, OracleSlotState, RunnerHardwareMetadata, TableUpdateMode,
    WorkloadStem,
};
use crate::enterprise::{
    EnterpriseLocTarget, materialize_enterprise_suite, render_enterprise_telemetry_markdown,
};
use crate::markdown::{
    BenchmarkTableMeta, render_benchmark_json, render_benchmark_table_with_meta,
    upsert_benchmark_table_in_markdown,
};
use crate::ports::{BenchmarkFsPort, BenchmarkProcessPort, ToolSearchEnv};
use crate::wasm_bench::{
    ResolvedWasmToolchain, WasmBenchContext, measure_wasm_workload, resolve_wasm_toolchain,
};
use coblang_common::{CoblangError, Result, SpeedupRatioCeiling};
use std::path::Path;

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
pub(super) fn maybe_measure_companion_wasm(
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
pub(super) fn benchmark_wasm_primary_workload(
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
pub(super) fn oracle_header_label(oracle: &ResolvedOracle) -> &str {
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
pub(super) fn load_markdown_target(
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
pub(super) fn persist_benchmark_outputs(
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
                            path: std::path::PathBuf::from(md_label),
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
pub(super) fn check_observed_ratio_ceiling(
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
pub(super) fn check_ratio_ceiling(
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
pub(super) fn geomean_oracle_execution_if_complete(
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
pub(super) fn sum_oracle_execution_if_complete(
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
pub(super) fn verify_wasm_regression_ratchets(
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
pub(super) fn prepare_suite_exec_context<'a>(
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
