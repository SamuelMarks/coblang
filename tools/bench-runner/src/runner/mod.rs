//! Differential behavioral parity gate and `hyperfine` benchmark orchestration engine.

/// Submodule `compiler_probes` of `runner`.
mod compiler_probes;
/// Submodule `suite_execution` of `runner`.
mod suite_execution;

use crate::domain::{
    BenchmarkHostPlatform, BenchmarkSuiteTier, BenchmarkTimeoutMs, ByteSize,
    CompilerAvailabilityMode, GnuOracleKind, MeasuredRunCount, O3SlowdownTolerancePct,
    TableUpdateMode, WarmupCount, WorkloadStem,
};
use crate::enterprise::EnterpriseCompanionFile;
use crate::ports::{BenchCommandSpec, BenchmarkFsPort, BenchmarkProcessPort, ProcessTimeoutState};
use crate::wasm_bench::ResolvedWasmToolchain;
use coblang_common::{CoblangError, Result, SpeedupRatioCeiling};
use std::path::{Path, PathBuf};

pub use self::compiler_probes::{
    build_oracle_subprocess_env_for_os, build_subprocess_env_for_os, format_hyperfine_command,
    format_sandbox_run_command, shell_quote_posix, summarize_version_banner,
};
pub use self::suite_execution::{
    detect_ambient_hardware_metadata, extract_llvm_version_from_banner, run_benchmark_suite,
    verify_regression_ratchets,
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

/// Workload source and reference output bundle passed to `probe_gnu_oracle_slot`.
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
