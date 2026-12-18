//! Exhaustive 100% function, line, and branch coverage suite for `coblang-bench-runner`.

#![forbid(
    unsafe_code,
    missing_docs,
    clippy::unwrap_used,
    clippy::unwrap_in_result,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro,
    clippy::indexing_slicing
)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsStr;
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::process::Command;

use coblang_bench_runner::cli::{
    BenchmarkCliCommand, bench_usage_text, parse_benchmark_cli, run_bench_cli,
};
use coblang_bench_runner::domain::{
    BenchmarkHostPlatform, BenchmarkSuiteReport, BenchmarkSuiteTier, BenchmarkTimeoutMs,
    BenchmarkWorkloadRow, ByteSize, CoblangOptSlot, CompilerAvailabilityMode, CompilerModeMetrics,
    GeometricMeanStats, GnuOracleKind, MAX_MEASURED_RUNS, MAX_TIMEOUT_MS, MAX_WARMUP_RUNS,
    MIN_TIMEOUT_MS, MeasuredRunCount, MergeReportsCliArgs, Microseconds, O3SlowdownTolerancePct,
    OracleSlotState, ReleaseTagName, RequiredPlatformSet, RunnerHardwareMetadata, SampleStats,
    TableUpdateMode, WarmupCount, WasmWorkloadMetrics, WorkloadStem, parse_ratio_ceiling_str,
};
use coblang_bench_runner::enterprise::{
    ENTERPRISE_SORT_MEMORY_BYTES, EnterpriseLocTarget, MAX_ENTERPRISE_LOC_TARGET,
    MIN_ENTERPRISE_LOC_TARGET, STRESS_01_STEM, STRESS_02_STEM, STRESS_03_STEM,
    compute_loc_per_second, format_peak_rss_cell, format_self_exe_env_value,
    generate_stress_01_copybook_batch, generate_stress_02_multiprocess_isam_wal,
    generate_stress_03_external_sort_spill, materialize_enterprise_suite,
    render_enterprise_telemetry_markdown,
};
use coblang_bench_runner::gzip_size::{
    compute_gzip_crc32, gzip_compress_bytes, measure_gzip_compressed_size,
};
use coblang_bench_runner::hyperfine_json::{parse_hyperfine_json, parse_scaled_u64};
use coblang_bench_runner::markdown::{
    BENCHMARK_TABLE_END, BENCHMARK_TABLE_START, BenchmarkTableMeta, render_benchmark_json,
    render_benchmark_table, render_benchmark_table_with_meta, render_multi_platform_summary_table,
    render_release_benchmark_section, upsert_benchmark_table_in_markdown,
};
use coblang_bench_runner::ports::{
    BenchCommandOutput, BenchCommandSpec, BenchmarkFsPort, BenchmarkProcessPort,
    ExecutablePresence, ProcessTimeoutState, StdBenchmarkFs, StdBenchmarkProcessRunner,
    ToolSearchEnv, candidate_tool_filenames, drain_bounded_pipe, is_cobol_source_extension,
    is_windows_executable_extension,
};
use coblang_bench_runner::report_io::{
    MergedBenchmarkOutput, execute_merge_reports, parse_benchmark_report_json,
    render_combined_matrix_json, validate_aligned_platform_reports,
};
use coblang_bench_runner::runner::{
    BenchmarkCliArgs, build_oracle_subprocess_env_for_os, build_subprocess_env_for_os,
    detect_ambient_hardware_metadata, extract_llvm_version_from_banner, format_hyperfine_command,
    format_sandbox_run_command, run_benchmark_suite, shell_quote_posix, summarize_version_banner,
    verify_regression_ratchets,
};
use coblang_bench_runner::wasm_bench::{
    ResolvedWasmToolchain, WasmBenchContext, build_wasmtime_bench_run_args, effective_wasm_mode,
    measure_wasm_workload, resolve_wasm_toolchain,
};
use coblang_common::{CoblangError, Result, SpeedupRatioCeiling, TargetOsFamily};

/// Sample `hyperfine` v2 JSON payload used by virtual filesystem seeds.
const SAMPLE_HF_V2_JSON: &[u8] = br#"{"results":[{"summary":{"time_wall_clock":{"median":0.020,"stddev":0.001},"memory_peak_resident":{"median":3145728.0}}}]}"#;

/// Verifies `cond`, returning a descriptive [`CoblangError::RunnerExecution`] on `false`.
///
/// # Arguments
///
/// * `cond` - Boolean invariant that must hold.
/// * `msg` - Diagnostic explanation when `cond` is `false`.
///
/// # Errors
///
/// Returns [`CoblangError::RunnerExecution`] if `!cond`.
fn check(cond: bool, msg: &str) -> Result<()> {
    if cond {
        Ok(())
    } else {
        Err(CoblangError::RunnerExecution {
            test_id: String::from("bench_coverage"),
            message: msg.to_owned(),
        })
    }
}

/// Exercises `Clone`, `PartialEq`, `Eq`, and `Debug` on two distinct values `left` and `right`.
///
/// # Arguments
///
/// * `left` - First sample value.
/// * `right` - Distinct second sample value (`left != right`).
///
/// # Errors
///
/// Returns [`CoblangError`] if clone equality, inequality, or `Debug` formatting fails.
fn assert_value_traits<T: Clone + Eq + Debug>(left: &T, right: &T) -> Result<()> {
    let cloned = left.clone();
    check(
        *left == cloned && *left != *right && !format!("{left:?}{right:?}").is_empty(),
        "derived Clone/Eq/Debug traits",
    )
}

/// Converts a slice of `&str` tokens into owned `Vec<String>` CLI arguments.
///
/// # Arguments
///
/// * `raw` - Borrowed CLI flag/value tokens.
fn cli_vec(raw: &[&str]) -> Vec<String> {
    raw.iter().map(|s| (*s).to_owned()).collect()
}

/// Deterministic in-memory [`BenchmarkFsPort`] supporting targeted path fault injection.
#[derive(Debug, Default)]
struct InMemoryBenchmarkFs {
    /// Stored virtual files (`path -> raw_bytes`).
    files: RefCell<BTreeMap<PathBuf, Vec<u8>>>,
    /// Paths marked executable (`ExecutablePresence::Executable`).
    executables: RefCell<BTreeSet<PathBuf>>,
    /// Paths configured to fail with `ErrorKind::PermissionDenied`.
    faults: RefCell<BTreeSet<PathBuf>>,
    /// Paths configured to succeed on reads and fail only on `write_bytes`.
    write_faults: RefCell<BTreeSet<PathBuf>>,
}

impl InMemoryBenchmarkFs {
    /// Constructs an empty [`InMemoryBenchmarkFs`].
    fn new() -> Self {
        Self::default()
    }

    /// Registers an executable binary file at `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual executable path.
    fn add_executable(&self, path: &str) {
        let pb = PathBuf::from(path);
        self.files.borrow_mut().insert(pb.clone(), b"BIN".to_vec());
        self.executables.borrow_mut().insert(pb);
    }

    /// Stores a regular non-executable virtual file at `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    /// * `data` - File contents.
    fn put_file(&self, path: &Path, data: &[u8]) {
        self.files
            .borrow_mut()
            .insert(path.to_path_buf(), data.to_vec());
    }

    /// Injects an `io::Error` whenever `path` is accessed by any [`BenchmarkFsPort`] method.
    ///
    /// # Arguments
    ///
    /// * `path` - Fault target path.
    fn inject_fault(&self, path: &Path) {
        self.faults.borrow_mut().insert(path.to_path_buf());
    }

    /// Injects an `io::Error` only when `write_bytes` targets `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - Write-only fault target path.
    fn inject_write_fault(&self, path: &Path) {
        self.write_faults.borrow_mut().insert(path.to_path_buf());
    }

    /// Returns `Err(CoblangError::Io)` if `path` has an active fault injection.
    ///
    /// # Arguments
    ///
    /// * `path` - Accessed virtual path.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError::Io` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
    fn check_fault(&self, path: &Path) -> Result<()> {
        if self.faults.borrow().contains(path) {
            return Err(CoblangError::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("injected fault on {}", path.display()),
            )));
        }
        Ok(())
    }
}

impl BenchmarkFsPort for InMemoryBenchmarkFs {
    /// Reads a UTF-8 file from the virtual map.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn read_to_string(&self, path: &Path) -> Result<String> {
        let raw = self.read_bytes(path)?;
        String::from_utf8(raw).map_err(|err| {
            CoblangError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err))
        })
    }

    /// Reads raw bytes from the virtual map.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>> {
        self.check_fault(path)?;
        self.files.borrow().get(path).cloned().ok_or_else(|| {
            CoblangError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("missing virtual file {}", path.display()),
            ))
        })
    }

    /// Writes raw bytes into the virtual map.
    ///
    /// # Arguments
    ///
    /// * `path` - Destination virtual path.
    /// * `bytes` - Byte slice to store.
    fn write_bytes(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        self.check_fault(path)?;
        if self.write_faults.borrow().contains(path) {
            return Err(CoblangError::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("injected write fault on {}", path.display()),
            )));
        }
        self.files
            .borrow_mut()
            .insert(path.to_path_buf(), bytes.to_vec());
        Ok(())
    }

    /// Validates fault injection on virtual directory creation.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual directory path.
    fn create_dir_all(&self, path: &Path) -> Result<()> {
        self.check_fault(path)
    }

    /// Checks whether `path` is marked executable in `self.executables`.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate executable path.
    fn check_executable(&self, path: &Path) -> ExecutablePresence {
        if self.executables.borrow().contains(path) {
            ExecutablePresence::Executable
        } else {
            ExecutablePresence::MissingOrNonExecutable
        }
    }

    /// Lists direct child `.cob`/`.cbl` files under `dir` in sorted order.
    ///
    /// # Arguments
    ///
    /// * `dir` - Virtual suite directory.
    fn list_cob_files_sorted(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        self.check_fault(dir)?;
        let mut out: Vec<PathBuf> = self
            .files
            .borrow()
            .keys()
            .filter(|p| p.parent() == Some(dir) && is_cobol_source_extension(p))
            .cloned()
            .collect();
        out.sort();
        Ok(out)
    }
}

/// Queue-driven deterministic [`BenchmarkProcessPort`] test double.
#[derive(Debug, Default)]
struct RecordedProcessRunner {
    /// Queued FIFO subprocess results popped on each `run_command` call.
    queue: RefCell<VecDeque<Result<BenchCommandOutput>>>,
}

impl RecordedProcessRunner {
    /// Constructs an empty [`RecordedProcessRunner`].
    fn new() -> Self {
        Self::default()
    }

    /// Clears any unconsumed responses remaining in the queue after an early-exit error test.
    fn clear(&self) {
        self.queue.borrow_mut().clear();
    }

    /// Appends a successful `exit 0` output with `stdout` bytes.
    ///
    /// # Arguments
    ///
    /// * `stdout` - Simulated standard output bytes.
    fn push_ok(&self, stdout: &[u8]) {
        self.queue.borrow_mut().push_back(Ok(BenchCommandOutput {
            exit_code: Some(0),
            stdout: stdout.to_vec(),
            stderr: Vec::new(),
            timeout_state: ProcessTimeoutState::CompletedWithinLimit,
        }));
    }

    /// Appends an arbitrary queued [`BenchCommandOutput`] or [`CoblangError`].
    ///
    /// # Arguments
    ///
    /// * `item` - Queued result to return on the next `run_command` call.
    fn push_raw(&self, item: Result<BenchCommandOutput>) {
        self.queue.borrow_mut().push_back(item);
    }
}

impl BenchmarkProcessPort for RecordedProcessRunner {
    /// Pops and returns the next queued subprocess response (or a queue-exhausted error).
    ///
    /// # Arguments
    ///
    /// * `spec` - Invoked [`BenchCommandSpec`].
    fn run_command(&self, spec: &BenchCommandSpec) -> Result<BenchCommandOutput> {
        self.queue.borrow_mut().pop_front().unwrap_or_else(|| {
            Err(CoblangError::RunnerExecution {
                test_id: spec.program.display().to_string(),
                message: String::from("mock subprocess queue exhausted"),
            })
        })
    }
}

/// Tests all domain newtypes, smart constructors, formatters, and enums in `domain.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn domain_types_and_formatters_cover_all_branches() -> Result<()> {
    let w0 = WarmupCount::new(0)?;
    let w_def = WarmupCount::DEFAULT;
    check(
        w0.get() == 0 && w_def.get() == 2 && WarmupCount::parse_str("5")?.get() == 5,
        "warmup valid",
    )?;
    assert_value_traits(&w0, &w_def)?;
    check(
        WarmupCount::new(MAX_WARMUP_RUNS + 1).is_err()
            && WarmupCount::parse_str("bad").is_err()
            && WarmupCount::parse_str("9999").is_err(),
        "warmup invalid",
    )?;

    let r1 = MeasuredRunCount::new(1)?;
    let r_def = MeasuredRunCount::DEFAULT;
    check(
        r1.get() == 1 && r_def.get() == 7 && MeasuredRunCount::parse_str("3")?.get() == 3,
        "runs valid",
    )?;
    assert_value_traits(&r1, &r_def)?;
    check(
        MeasuredRunCount::new(0).is_err()
            && MeasuredRunCount::new(MAX_MEASURED_RUNS + 1).is_err()
            && MeasuredRunCount::parse_str("bad").is_err()
            && MeasuredRunCount::parse_str("0").is_err(),
        "runs invalid",
    )?;

    let t_min = BenchmarkTimeoutMs::new(MIN_TIMEOUT_MS)?;
    let t_def = BenchmarkTimeoutMs::TWO_MINUTES;
    check(
        t_min.get() == MIN_TIMEOUT_MS
            && BenchmarkTimeoutMs::TEN_SECONDS.get() == 10_000
            && t_def.get() == 120_000
            && BenchmarkTimeoutMs::parse_str("500")?.get() == 500,
        "timeout valid",
    )?;
    assert_value_traits(&t_min, &t_def)?;
    check(
        BenchmarkTimeoutMs::new(0).is_err()
            && BenchmarkTimeoutMs::new(MIN_TIMEOUT_MS - 1).is_err()
            && BenchmarkTimeoutMs::new(MAX_TIMEOUT_MS + 1).is_err()
            && BenchmarkTimeoutMs::parse_str("nope").is_err()
            && BenchmarkTimeoutMs::parse_str("10").is_err(),
        "timeout invalid",
    )?;

    exercise_units_and_enums()
}

/// Exercises `Microseconds`, `ByteSize`, `WorkloadStem`, compiler slots, and mode enums.
///
/// # Errors
///
/// Returns [`CoblangError`] if any unit conversion or enum check fails.
fn exercise_units_and_enums() -> Result<()> {
    let us_a = Microseconds::ZERO.saturating_add(Microseconds::from_raw(12_345));
    let us_b = Microseconds::from_raw(10_000);
    assert_value_traits(&us_a, &us_b)?;
    check(
        us_a.as_u64() == 12_345
            && us_a.format_ms() == "12.35 ms"
            && Microseconds::from_raw(75).format_speed_ratio(Microseconds::from_raw(100))
                == "0.75x"
            && Microseconds::from_raw(100).format_speed_ratio(Microseconds::ZERO) == "100.00x",
        "microsecond formatting",
    )?;

    let b_small = ByteSize::ZERO.saturating_add(ByteSize::from_raw(4_096));
    let b_large = ByteSize::from_raw(2_621_440);
    assert_value_traits(&b_small, &b_large)?;
    check(
        b_small.as_u64() == 4_096
            && b_small.max_with(b_large) == b_large
            && b_large.max_with(b_small) == b_large
            && b_large.average_over(0) == b_large
            && b_large.average_over(2) == ByteSize::from_raw(1_310_720)
            && b_large.format_mib() == "2.5 MiB"
            && b_small.format_kib() == "4 KiB",
        "bytesize helpers",
    )?;

    let s1 = WorkloadStem::new("bench_01_loop")?;
    let s2 = WorkloadStem::new("custom-2")?;
    assert_value_traits(&s1, &s2)?;
    check(
        s1.as_str() == "bench_01_loop"
            && s1.display_label() == "01_loop"
            && s2.display_label() == "custom-2"
            && WorkloadStem::new("").is_err()
            && WorkloadStem::new("bad stem!").is_err(),
        "workload stem validation",
    )?;

    assert_value_traits(&GnuOracleKind::Cobc, &GnuOracleKind::Gcobol)?;
    check(
        GnuOracleKind::Cobc.binary_name() == "cobc"
            && GnuOracleKind::Gcobol.binary_name() == "gcobol"
            && GnuOracleKind::Cobc.compile_json_name() == "compile_cobc_o2.json"
            && GnuOracleKind::Gcobol.compile_json_name() == "compile_gcobol_o2.json"
            && GnuOracleKind::Cobc.run_json_name() == "run_cobc_o2.json"
            && GnuOracleKind::Gcobol.run_json_name() == "run_gcobol_o2.json"
            && GnuOracleKind::Cobc
                .compile_args("a.cob")
                .contains(&String::from("-x"))
            && GnuOracleKind::Gcobol
                .compile_args("a.cob")
                .contains(&String::from("-ffree-form")),
        "gnu oracle slots",
    )?;

    assert_value_traits(&CoblangOptSlot::O2, &CoblangOptSlot::O3)?;
    check(
        CoblangOptSlot::O2.opt_flag() == "-O2"
            && CoblangOptSlot::O3.opt_flag() == "-O3"
            && CoblangOptSlot::O2.compile_json_name() == "compile_coblang_o2.json"
            && CoblangOptSlot::O3.run_json_name() == "run_coblang_o3.json"
            && CoblangOptSlot::O2.sandbox_subdir_name() == "slot_coblang_o2"
            && CoblangOptSlot::O3.sandbox_subdir_name() == "slot_coblang_o3"
            && GnuOracleKind::Cobc.sandbox_subdir_name() == "slot_cobc"
            && GnuOracleKind::Gcobol.sandbox_subdir_name() == "slot_gcobol"
            && CoblangOptSlot::O3
                .compile_args("a.cob")
                .contains(&String::from("-O3")),
        "coblang opt slots",
    )?;

    exercise_platform_and_geomean_domain()?;

    for mode in [
        CompilerAvailabilityMode::AutoDetect,
        CompilerAvailabilityMode::Required,
        CompilerAvailabilityMode::Disabled,
    ] {
        check(
            CompilerAvailabilityMode::parse_token(mode.as_str())? == mode,
            "availability mode roundtrip",
        )?;
    }
    assert_value_traits(
        &CompilerAvailabilityMode::AutoDetect,
        &CompilerAvailabilityMode::Required,
    )?;
    check(
        CompilerAvailabilityMode::parse_token("nope").is_err(),
        "invalid availability mode",
    )?;

    for um in [
        TableUpdateMode::UpdateInPlace,
        TableUpdateMode::PrintOnly,
        TableUpdateMode::CheckSynchronized,
    ] {
        check(
            TableUpdateMode::parse_token(um.as_str())? == um,
            "update mode roundtrip",
        )?;
    }
    assert_value_traits(&TableUpdateMode::UpdateInPlace, &TableUpdateMode::PrintOnly)?;
    check(
        TableUpdateMode::parse_token("nope").is_err(),
        "invalid update mode",
    )
}

/// Exercises all variants and methods of [`BenchmarkHostPlatform`] and [`GeometricMeanStats`].
///
/// # Errors
///
/// Returns [`CoblangError`] if any platform or geometric-mean assertion fails.
fn exercise_platform_and_geomean_domain() -> Result<()> {
    let cases = [
        ("macos", "aarch64", BenchmarkHostPlatform::MacOsAarch64),
        ("macos", "x86_64", BenchmarkHostPlatform::MacOsX86_64),
        ("linux", "x86_64", BenchmarkHostPlatform::LinuxX86_64),
        ("linux", "aarch64", BenchmarkHostPlatform::LinuxAarch64),
        ("windows", "x86_64", BenchmarkHostPlatform::WindowsX86_64),
        ("windows", "aarch64", BenchmarkHostPlatform::WindowsArm64),
        ("freebsd", "riscv64", BenchmarkHostPlatform::Other),
    ];
    let mut seen_set = BTreeSet::new();
    for (os_name, arch, expected) in cases {
        let detected = BenchmarkHostPlatform::detect(os_name, arch);
        let parsed = BenchmarkHostPlatform::parse_token(expected.slug())?;
        seen_set.insert(detected);
        check(
            detected == expected
                && parsed == expected
                && !expected.display_name().is_empty()
                && !expected.target_triple().is_empty(),
            "platform detect/slug/display/triple roundtrip",
        )?;
    }
    assert_value_traits(
        &BenchmarkHostPlatform::MacOsAarch64,
        &BenchmarkHostPlatform::WindowsX86_64,
    )?;
    check(
        seen_set.len() == 7
            && !BenchmarkHostPlatform::current_host().slug().is_empty()
            && BenchmarkHostPlatform::parse_token("unknown-platform").is_err(),
        "platform current_host and invalid token",
    )?;

    let mut gm = GeometricMeanStats::ZERO;
    check(
        gm.sample_count() == 0
            && gm.faster_count() == 0
            && gm.geomean_ratio().is_none()
            && gm.format_geomean_with_wins() == "N/A"
            && gm.format_geomean_only() == "N/A",
        "empty GeometricMeanStats",
    )?;
    gm.record_pair(Microseconds::from_raw(50), Microseconds::from_raw(100));
    gm.record_pair(Microseconds::from_raw(200), Microseconds::from_raw(100));
    let gm_copy = gm;
    check(
        gm == gm_copy
            && !format!("{gm:?}").is_empty()
            && gm.sample_count() == 2
            && gm.faster_count() == 1
            && gm.format_geomean_with_wins() == "1.00x [1/2]"
            && gm.format_geomean_only() == "1.00x",
        "populated GeometricMeanStats",
    )
}

/// Tests `parse_scaled_u64` and `parse_hyperfine_json` across v1, v2, and invalid inputs.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn hyperfine_json_parser_covers_all_branches() -> Result<()> {
    for bad in ["", "   ", "-1.0", "1eX", ".", "+.", "12a.3", "1.2b"] {
        check(
            parse_scaled_u64(bad, 6, "ctx").is_err(),
            "invalid scaled decimal rejected",
        )?;
    }
    check(
        parse_scaled_u64("0", 0, "c")? == 0
            && parse_scaled_u64("+1.5", 6, "c")? == 1_500_000
            && parse_scaled_u64(".5", 6, "c")? == 500_000
            && parse_scaled_u64("5.", 6, "c")? == 5_000_000
            && parse_scaled_u64("0.0100306", 6, "c")? == 10_031
            && parse_scaled_u64("0.0100302", 6, "c")? == 10_030
            && parse_scaled_u64("1.987", 0, "c")? == 2
            && parse_scaled_u64("4.8e-5", 6, "c")? == 48
            && parse_scaled_u64("1.2E+2", 0, "c")? == 120
            && parse_scaled_u64("9999999999999999999999999999", 6, "c")? == u64::MAX,
        "scaled decimal rounding and saturation",
    )?;

    for bad_json in [
        "not json",
        "[]",
        "{}",
        r#"{"results": 1}"#,
        r#"{"results": []}"#,
        r#"{"results": [123]}"#,
        r#"{"results": [{"summary": 1}]}"#,
        r#"{"results": [{"summary": {}}]}"#,
        r#"{"results": [{"summary": {"time_wall_clock": {}}}]}"#,
        r#"{"results": [{"summary": {"time_wall_clock": {"median": "x"}}}]}"#,
        r#"{"results": [{"summary": {"time_wall_clock": {"median": -1}}}]}"#,
        r#"{"results": [{"summary": {"time_wall_clock": {"median": 0.1, "stddev": true}}}]}"#,
        r#"{"results": [{"summary": {"time_wall_clock": {"median": 0.1, "stddev": "s"}}}]}"#,
        r#"{"results": [{"summary": {"time_wall_clock": {"median": 0.1, "stddev": []}}}]}"#,
        r#"{"results": [{"summary": {"time_wall_clock": {"median": 0.1, "stddev": {}}}}]}"#,
        r#"{"results": [{"summary": {"time_wall_clock": {"median": 0.1, "stddev": -1}}}]}"#,
        r#"{"results": [{"summary": {"time_wall_clock": {"median": 0.1}, "memory_peak_resident": {"median": -1}}}]}"#,
        r#"{"results": [{}]}"#,
        r#"{"results": [{"median": -1}]}"#,
        r#"{"results": [{"median": 0.1, "stddev": -1}]}"#,
        r#"{"results": [{"median": 0.1, "memory_bytes": -1}]}"#,
    ] {
        check(
            parse_hyperfine_json("hf.json", bad_json).is_err(),
            "malformed hyperfine json rejected",
        )?;
    }

    let v2 = parse_hyperfine_json("v2", std::str::from_utf8(SAMPLE_HF_V2_JSON).unwrap_or(""))?;
    let v2_nomem = parse_hyperfine_json(
        "v2n",
        r#"{"results":[{"summary":{"time_wall_clock":{"median":0.010,"stddev":null}}}]}"#,
    )?;
    let v1 = parse_hyperfine_json(
        "v1",
        r#"{"results":[{"median":0.050,"stddev":null,"memory_bytes":1048576}]}"#,
    )?;
    assert_value_traits(&v2, &v2_nomem)?;
    check(
        v2.median.as_u64() == 20_000
            && v2.stddev.as_u64() == 1_000
            && v2.peak_rss.as_u64() == 3_145_728
            && v2_nomem.peak_rss.as_u64() == 0
            && v1.median.as_u64() == 50_000
            && v1.peak_rss.as_u64() == 1_048_576,
        "hyperfine v1 and v2 valid",
    )
}

/// Tests `render_benchmark_table`, `upsert_benchmark_table_in_markdown`, and `render_benchmark_json`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn markdown_and_json_renderers_cover_all_branches() -> Result<()> {
    let stats_a = SampleStats {
        median: Microseconds::from_raw(20_000),
        stddev: Microseconds::from_raw(1_000),
        peak_rss: ByteSize::from_raw(2_097_152),
    };
    let mode_a = CompilerModeMetrics {
        compile: stats_a,
        execution: stats_a,
        binary_size: ByteSize::from_raw(65_536),
    };
    let mut mode_b = mode_a;
    mode_b.binary_size = ByteSize::from_raw(131_072);
    assert_value_traits(&mode_a, &mode_b)?;

    let meas = OracleSlotState::Measured(mode_a);
    let unav = OracleSlotState::Unavailable {
        reason: String::from("not installed"),
    };
    assert_value_traits(&meas, &unav)?;

    let row_both = BenchmarkWorkloadRow {
        stem: WorkloadStem::new("bench_01_both")?,
        cobc: meas.clone(),
        gcobol: meas,
        coblang_o2: mode_a,
        coblang_o3: mode_b,
        wasm: None,
    };
    let row_none = BenchmarkWorkloadRow {
        stem: WorkloadStem::new("02_none")?,
        cobc: unav.clone(),
        gcobol: unav,
        coblang_o2: mode_a,
        coblang_o3: mode_a,
        wasm: None,
    };
    assert_value_traits(&row_both, &row_none)?;

    let empty_tbl = render_benchmark_table(&[], "cobc N/A", "gcobol N/A");
    let full_tbl = render_benchmark_table(
        &[row_both.clone(), row_none.clone()],
        "cobc 3.2.0",
        "gcobol 16.0",
    );
    check(
        empty_tbl.contains("| **N/A** | **N/A** |")
            && full_tbl.contains("`01_both`")
            && full_tbl.contains("`02_none`")
            && full_tbl.contains("N/A (not installed)"),
        "table rendering combinations",
    )?;

    check(
        upsert_benchmark_table_in_markdown("m.md", "no markers", "| t |").is_err()
            && upsert_benchmark_table_in_markdown("m.md", BENCHMARK_TABLE_START, "| t |").is_err()
            && upsert_benchmark_table_in_markdown(
                "m.md",
                &format!("{BENCHMARK_TABLE_END}\n{BENCHMARK_TABLE_START}"),
                "| t |",
            )
            .is_err(),
        "markdown marker errors",
    )?;

    let md_src = format!(
        "# H\nInline `{BENCHMARK_TABLE_START}` ok.\n{BENCHMARK_TABLE_START}\nold\n{BENCHMARK_TABLE_END}\nFooter\n"
    );
    let md_new = upsert_benchmark_table_in_markdown("m.md", &md_src, "| Col |")?;
    check(
        md_new.contains("Inline `<!-- BENCHMARK_TABLE_START -->` ok.")
            && md_new.contains("| Col |")
            && !md_new.contains("old")
            && md_new.ends_with("Footer\n"),
        "surgical marker replacement",
    )?;

    exercise_meta_multi_platform_and_json_export(row_both, row_none, full_tbl)
}

/// Exercises [`BenchmarkTableMeta`], [`render_multi_platform_summary_table`], and [`render_benchmark_json`].
///
/// # Arguments
///
/// * `row_both` - Workload row with measured `cobc` and `gcobol` slots.
/// * `row_none` - Workload row with unavailable `cobc` and `gcobol` slots.
/// * `full_tbl` - Rendered Markdown table string.
///
/// # Errors
///
/// Returns [`CoblangError`] if any table or JSON export assertion fails.
fn exercise_meta_multi_platform_and_json_export(
    row_both: BenchmarkWorkloadRow,
    row_none: BenchmarkWorkloadRow,
    full_tbl: String,
) -> Result<()> {
    let meta_a = BenchmarkTableMeta {
        platform: BenchmarkHostPlatform::LinuxX86_64,
        coblang_version: "coblang 0.0.2",
        cobc_header: "cobc 3.2.0",
        gcobol_header: "gcobol 16.0",
    };
    let meta_b = BenchmarkTableMeta {
        platform: BenchmarkHostPlatform::WindowsArm64,
        coblang_version: "coblang 0.0.2",
        cobc_header: "cobc N/A",
        gcobol_header: "gcobol N/A",
    };
    assert_value_traits(&meta_a, &meta_b)?;
    let meta_tbl = render_benchmark_table_with_meta(core::slice::from_ref(&row_both), &meta_a);
    check(
        meta_tbl.contains("Linux (x86_64)") && meta_tbl.contains("GEOMEAN / WINS"),
        "render_benchmark_table_with_meta provenance and geomean",
    )?;

    let hw = RunnerHardwareMetadata::try_new("Ubuntu 24.04", "AMD EPYC", 4, "20", "2.0.0")?;
    let rep_a = BenchmarkSuiteReport {
        platform: BenchmarkHostPlatform::LinuxX86_64,
        hardware: Some(hw),
        coblang_version: String::from("coblang \"0.0.2\""),
        cobc_header: String::from("cobc 3.2.0"),
        gcobol_header: String::from("gcobol N/A"),
        rows: vec![row_both, row_none],
        rendered_table: full_tbl,
    };
    let mut rep_b = rep_a.clone();
    rep_b.platform = BenchmarkHostPlatform::WindowsX86_64;
    rep_b.hardware = None;
    rep_b.rows.clear();
    assert_value_traits(&rep_a, &rep_b)?;
    let multi_empty = render_multi_platform_summary_table(&[]);
    let multi_tbl = render_multi_platform_summary_table(&[rep_a.clone(), rep_b.clone()]);
    let json_a = render_benchmark_json(&rep_a);
    let json_b = render_benchmark_json(&rep_b);
    let _parsed_a = coblang_xml_json::parse_json_document(&json_a)?;
    let _parsed_b = coblang_xml_json::parse_json_document(&json_b)?;
    check(
        multi_empty.contains("| Platform |")
            && multi_tbl.contains("**Linux (x86_64)**")
            && multi_tbl.contains("**Windows (x86_64)**")
            && json_a.contains("\"bench_01_both\"")
            && json_a.contains("\"platform_slug\": \"linux-x86_64\"")
            && json_a.contains("null")
            && json_b.contains("\"geomean_o2_vs_cobc\":null")
            && json_b.contains("\"workloads\": [\n  ]"),
        "multi-platform table and json report export",
    )
}

/// Tests `parse_benchmark_cli` and helper functions across all valid and invalid flag combinations.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn cli_parser_and_quoting_helpers_cover_all_branches() -> Result<()> {
    let cwd = Path::new("/repo");
    for help_tok in ["-h", "--help", "help"] {
        check(
            parse_benchmark_cli(&cli_vec(&[help_tok]), cwd)? == BenchmarkCliCommand::Help,
            "help flags",
        )?;
    }

    let def_cmd = parse_benchmark_cli(&[], cwd)?;
    let full_cmd = parse_benchmark_cli(
        &cli_vec(&[
            "--suite-dir",
            "rel_suite",
            "--markdown-out",
            "/abs/BENCH.md",
            "--json-out",
            "out.json",
            "--work-dir",
            "/abs/work",
            "--warmup",
            "1",
            "--runs",
            "3",
            "--filter",
            "01",
            "--timeout-ms",
            "500",
            "--coblang-bin",
            "/bin/coblang",
            "--cobc-bin",
            "bin/cobc",
            "--gcobol-bin",
            "/bin/gcobol",
            "--hyperfine-bin",
            "/bin/hyperfine",
            "--rt-lib-dir",
            "/lib/rt",
            "--cobc-mode",
            "required",
            "--gcobol-mode",
            "disabled",
            "--platform",
            "linux-x86_64",
            "--update-mode",
            "print-only",
            "--max-workload-ratio",
            "1.0",
            "--max-geomean-ratio",
            "0.98",
            "--max-total-ratio",
            "0.95",
            "--require-o3-not-slower-than-o2-pct",
            "5.0",
        ]),
        cwd,
    )?;
    assert_value_traits(&def_cmd, &full_cmd)?;
    assert_value_traits(&BenchmarkCliCommand::Help, &def_cmd)?;
    check(
        bench_usage_text().contains("--gcobol-mode")
            && bench_usage_text().contains("--platform")
            && bench_usage_text().contains("--max-geomean-ratio"),
        "usage banner text",
    )?;

    for bad in [
        &["--unknown"][..],
        &["--suite-dir"],
        &["--suite-dir", "  "],
        &["--markdown-out", ""],
        &["--json-out", ""],
        &["--work-dir", ""],
        &["--warmup", "bad"],
        &["--runs", "0"],
        &["--filter", ""],
        &["--timeout-ms", "1"],
        &["--coblang-bin", ""],
        &["--cobc-bin", ""],
        &["--gcobol-bin", ""],
        &["--hyperfine-bin", ""],
        &["--rt-lib-dir", ""],
        &["--cobc-mode", "bad"],
        &["--gcobol-mode", "bad"],
        &["--platform", "bad"],
        &["--update-mode", "bad"],
        &["--max-workload-ratio", "bad"],
        &["--max-workload-ratio", "0.0"],
        &["--max-geomean-ratio", "bad"],
        &["--max-geomean-ratio", "0.0"],
        &["--max-total-ratio", "bad"],
        &["--max-total-ratio", "-1.0"],
        &["--require-o3-not-slower-than-o2-pct", "bad"],
        &["--require-o3-not-slower-than-o2-pct", "-0.5"],
    ] {
        check(
            parse_benchmark_cli(&cli_vec(bad), cwd).is_err(),
            "invalid cli flag rejected",
        )?;
    }

    exercise_quoting_and_version_banners()
}

/// Verifies `shell_quote_posix`, `format_hyperfine_command`, and `summarize_version_banner` edge cases.
///
/// # Errors
///
/// Returns [`CoblangError`] if any quoting or banner assertion fails.
fn exercise_quoting_and_version_banners() -> Result<()> {
    check(
        shell_quote_posix("abc/def-1.cob") == "abc/def-1.cob"
            && shell_quote_posix("") == "''"
            && shell_quote_posix("a'b c") == "'a'\\''b c'"
            && format_hyperfine_command(Path::new("/my dir/cobc"), &[String::from("-O2")])
                == "'/my dir/cobc' -O2"
            && summarize_version_banner("cobc", "") == "cobc"
            && summarize_version_banner("coblang", "coblang 0.0.2 [MLIR/LLVM 20]\n")
                == "coblang 0.0.2 [MLIR/LLVM 20]"
            && summarize_version_banner("cobc", "cobc (GnuCOBOL) 3.2.0\nCopyright") == "cobc 3.2.0"
            && summarize_version_banner("cobc", "cobc custom-dev") == "cobc custom-dev",
        "shell quoting and version banner summaries",
    )
}

/// Seeds a complete 4-compiler (`cobc`, `gcobol`, `coblang -O2`, `coblang -O3`) virtual benchmark workspace.
///
/// # Arguments
///
/// * `vfs` - Target [`InMemoryBenchmarkFs`].
fn seed_four_way_vfs(vfs: &InMemoryBenchmarkFs) {
    for bin in ["/bin/coblang", "/bin/cobc", "/bin/gcobol", "/bin/hyperfine"] {
        vfs.add_executable(bin);
    }
    let md = format!("# Bench\n{BENCHMARK_TABLE_START}\nold\n{BENCHMARK_TABLE_END}\nTail\n");
    vfs.put_file(Path::new("/repo/BENCHMARKS.md"), md.as_bytes());
    vfs.put_file(Path::new("/repo/suite/ignore.txt"), b"txt");
    vfs.put_file(Path::new("/repo/suite/bench_01.cob"), b"IDENTIFICATION.\n");
    vfs.put_file(Path::new("/repo/suite/bench_02.cbl"), b"IDENTIFICATION.\n");

    let sb = Path::new("/work/bench_01");
    for (sub, exe, cmp_json, run_json) in [
        (
            CoblangOptSlot::O2.sandbox_subdir_name(),
            CoblangOptSlot::O2.exe_name(),
            CoblangOptSlot::O2.compile_json_name(),
            CoblangOptSlot::O2.run_json_name(),
        ),
        (
            CoblangOptSlot::O3.sandbox_subdir_name(),
            CoblangOptSlot::O3.exe_name(),
            CoblangOptSlot::O3.compile_json_name(),
            CoblangOptSlot::O3.run_json_name(),
        ),
        (
            GnuOracleKind::Cobc.sandbox_subdir_name(),
            GnuOracleKind::Cobc.exe_name(),
            GnuOracleKind::Cobc.compile_json_name(),
            GnuOracleKind::Cobc.run_json_name(),
        ),
        (
            GnuOracleKind::Gcobol.sandbox_subdir_name(),
            GnuOracleKind::Gcobol.exe_name(),
            GnuOracleKind::Gcobol.compile_json_name(),
            GnuOracleKind::Gcobol.run_json_name(),
        ),
    ] {
        let slot_dir = sb.join(sub);
        vfs.put_file(&slot_dir.join(exe), &[0_u8; 4_096]);
        vfs.put_file(&slot_dir.join(cmp_json), SAMPLE_HF_V2_JSON);
        vfs.put_file(&slot_dir.join(run_json), SAMPLE_HF_V2_JSON);
    }
}

/// Builds a baseline [`BenchmarkCliArgs`] filtered to `"01"` inside `/repo` and `/work`.
///
/// # Errors
///
/// Returns [`CoblangError`] if default domain construction fails.
fn sample_bench_args() -> Result<BenchmarkCliArgs> {
    Ok(BenchmarkCliArgs {
        suite_dir: PathBuf::from("/repo/suite"),
        tier: BenchmarkSuiteTier::Standard,
        markdown_out: PathBuf::from("/repo/BENCHMARKS.md"),
        json_out: Some(PathBuf::from("/repo/bench.json")),
        work_dir: PathBuf::from("/work"),
        warmup_runs: WarmupCount::new(1)?,
        measured_runs: MeasuredRunCount::new(2)?,
        suite_filter: Some(String::from("01")),
        timeout: BenchmarkTimeoutMs::TEN_SECONDS,
        coblang_bin: None,
        cobc_bin: None,
        gcobol_bin: None,
        hyperfine_bin: None,
        rt_lib_dir: None,
        cobc_mode: CompilerAvailabilityMode::AutoDetect,
        gcobol_mode: CompilerAvailabilityMode::AutoDetect,
        wasm_mode: CompilerAvailabilityMode::Disabled,
        wasmtime_bin: None,
        platform_override: None,
        update_mode: TableUpdateMode::UpdateInPlace,
        max_workload_ratio: None,
        max_geomean_ratio: None,
        max_total_ratio: None,
        o3_vs_o2_tolerance: None,
        wasm_o3_vs_o2_tolerance: None,
        max_wasm_oz_bytes: None,
    })
}

/// Enqueues subprocess responses for a 4-way (`coblang`, `cobc`, `gcobol`) workload run.
///
/// # Arguments
///
/// * `runner` - Target [`RecordedProcessRunner`].
/// * `o2_out` - `coblang -O2` stdout.
/// * `o3_out` - `coblang -O3` stdout.
/// * `cobc_out` - `cobc -O2` stdout.
/// * `gcob_out` - `gcobol -O2` stdout.
/// * `hf_ok_count` - Number of trailing `hyperfine` invocations (`0..=8`) that succeed.
fn push_four_way_responses(
    runner: &RecordedProcessRunner,
    o2_out: &[u8],
    o3_out: &[u8],
    cobc_out: &[u8],
    gcob_out: &[u8],
    hf_ok_count: usize,
) {
    runner.clear();
    runner.push_ok(b"coblang 0.0.2 [MLIR/LLVM 20]\n");
    runner.push_ok(b"cobc (GnuCOBOL) 3.2.0\n");
    runner.push_ok(b"gcobol (GCC) 16.0.0\n");
    for probe_out in [o2_out, o3_out, cobc_out, gcob_out] {
        runner.push_ok(b"");
        runner.push_ok(probe_out);
    }
    for _ in 0..hf_ok_count {
        runner.push_ok(b"");
    }
}

/// Tests prerequisite discovery, `--version` calibration, and availability modes in `run_benchmark_suite`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn runner_discovery_and_oracle_modes_cover_all_branches() -> Result<()> {
    let env = ToolSearchEnv::from_raw_parts(
        Some(PathBuf::from("/sib/coblang-bench")),
        Some(OsStr::new("/bin")),
        vec![(String::from("PATH"), String::from("/bin"))],
    );
    let empty_env = ToolSearchEnv::from_raw_parts(None, None, Vec::new());
    assert_value_traits(&env, &empty_env)?;
    check(
        env.get_env("PATH") == Some("/bin") && empty_env.get_env("MISSING").is_none(),
        "env lookup",
    )?;

    let args = sample_bench_args()?;
    let empty_fs = InMemoryBenchmarkFs::new();
    let runner = RecordedProcessRunner::new();

    // Missing markdown & invalid markers in UpdateInPlace and CheckSynchronized
    check(
        run_benchmark_suite(&args, &env, &empty_fs, &runner).is_err(),
        "missing markdown fails",
    )?;
    let mut check_args = args.clone();
    check_args.update_mode = TableUpdateMode::CheckSynchronized;
    check(
        run_benchmark_suite(&check_args, &env, &empty_fs, &runner).is_err(),
        "check mode missing markdown fails",
    )?;
    empty_fs.put_file(Path::new("/repo/BENCHMARKS.md"), b"no markers");
    check(
        run_benchmark_suite(&args, &env, &empty_fs, &runner).is_err()
            && run_benchmark_suite(&check_args, &env, &empty_fs, &runner).is_err(),
        "invalid markers fail early",
    )?;

    // Workdir fault, missing coblang, missing hyperfine, explicit binary hit/miss, sibling hit
    let md_ok = format!("{BENCHMARK_TABLE_START}\n{BENCHMARK_TABLE_END}");
    empty_fs.put_file(Path::new("/repo/BENCHMARKS.md"), md_ok.as_bytes());
    empty_fs.inject_fault(Path::new("/work"));
    check(
        run_benchmark_suite(&args, &env, &empty_fs, &runner).is_err(),
        "work_dir create fault",
    )?;

    let fs2 = InMemoryBenchmarkFs::new();
    fs2.put_file(Path::new("/repo/BENCHMARKS.md"), md_ok.as_bytes());
    check(
        run_benchmark_suite(&args, &empty_env, &fs2, &runner).is_err(),
        "missing coblang",
    )?;
    fs2.add_executable("/sib/coblang");
    check(
        run_benchmark_suite(&args, &env, &fs2, &runner).is_err(),
        "sibling coblang found, missing hyperfine",
    )?;
    let mut bad_exp = args.clone();
    bad_exp.coblang_bin = Some(PathBuf::from("/nope/coblang"));
    check(
        run_benchmark_suite(&bad_exp, &env, &fs2, &runner).is_err(),
        "explicit missing coblang rejected",
    )?;

    exercise_version_and_oracle_mode_branches(&args, &env, &md_ok)
}

/// Exercises compiler `--version` failures and `AutoDetect` / `Required` / `Disabled` oracle combinations.
///
/// # Arguments
///
/// * `base_args` - Baseline [`BenchmarkCliArgs`].
/// * `env` - Shared [`ToolSearchEnv`].
/// * `md_ok` - Minimal valid marker-delimited Markdown string.
///
/// # Errors
///
/// Returns [`CoblangError`] on unexpected test outcomes.
fn exercise_version_and_oracle_mode_branches(
    base_args: &BenchmarkCliArgs,
    env: &ToolSearchEnv,
    md_ok: &str,
) -> Result<()> {
    let fs = InMemoryBenchmarkFs::new();
    fs.put_file(Path::new("/repo/BENCHMARKS.md"), md_ok.as_bytes());
    fs.add_executable("/bin/coblang");
    fs.add_executable("/bin/hyperfine");
    let runner = RecordedProcessRunner::new();

    // coblang --version spawn err and empty banner err
    check(
        run_benchmark_suite(base_args, env, &fs, &runner).is_err(),
        "coblang --version queue err",
    )?;
    runner.push_ok(b"   \n");
    check(
        run_benchmark_suite(base_args, env, &fs, &runner).is_err(),
        "coblang --version empty banner",
    )?;

    // Both AutoDetect and neither cobc nor gcobol installed -> BenchmarkToolMissing
    runner.push_ok(b"coblang 0.0.2\n");
    check(
        run_benchmark_suite(base_args, env, &fs, &runner).is_err(),
        "both gnu compilers missing in AutoDetect",
    )?;

    // Required mode missing binary & Required mode --version failure
    let mut req_args = base_args.clone();
    req_args.cobc_mode = CompilerAvailabilityMode::Required;
    runner.push_ok(b"coblang 0.0.2\n");
    check(
        run_benchmark_suite(&req_args, env, &fs, &runner).is_err(),
        "required cobc missing",
    )?;
    fs.add_executable("/bin/cobc");
    runner.push_ok(b"coblang 0.0.2\n");
    check(
        run_benchmark_suite(&req_args, env, &fs, &runner).is_err(),
        "required cobc --version fail",
    )?;

    // AutoDetect with explicit --gcobol-bin (missing, version fail, and success -> empty suite error)
    let mut exp_gcob = base_args.clone();
    exp_gcob.cobc_mode = CompilerAvailabilityMode::Disabled;
    exp_gcob.gcobol_bin = Some(PathBuf::from("/bin/gcobol"));
    runner.push_ok(b"coblang 0.0.2\n");
    check(
        run_benchmark_suite(&exp_gcob, env, &fs, &runner).is_err(),
        "explicit --gcobol-bin missing",
    )?;
    fs.add_executable("/bin/gcobol");
    runner.push_ok(b"coblang 0.0.2\n");
    check(
        run_benchmark_suite(&exp_gcob, env, &fs, &runner).is_err(),
        "explicit --gcobol-bin version fail",
    )?;
    runner.push_ok(b"coblang 0.0.2\n");
    runner.push_ok(b"gcobol 16.0.0\n");
    check(
        run_benchmark_suite(&exp_gcob, env, &fs, &runner).is_err(),
        "explicit --gcobol-bin calibrated, empty suite rejected",
    )?;

    // AutoDetect without explicit where cobc exists but cobc --version fails
    runner.push_ok(b"coblang 0.0.2\n");
    check(
        run_benchmark_suite(base_args, env, &fs, &runner).is_err(),
        "autodetect cobc --version failure",
    )?;

    // AutoDetect cobc + Disabled gcobol where cobc is calibrated (covers cobc=AutoDetect && gcobol!=AutoDetect)
    let mut auto_cobc_only = base_args.clone();
    auto_cobc_only.cobc_mode = CompilerAvailabilityMode::AutoDetect;
    auto_cobc_only.gcobol_mode = CompilerAvailabilityMode::Disabled;
    runner.clear();
    runner.push_ok(b"coblang 0.0.2\n");
    runner.push_ok(b"cobc 3.2.0\n");
    check(
        run_benchmark_suite(&auto_cobc_only, env, &fs, &runner).is_err(),
        "auto cobc + disabled gcobol reaches suite check",
    )?;

    // Required mode calibration success + bare `coblang` binary name (rt_dir == None)
    fs.add_executable("coblang");
    let empty_rt_env = ToolSearchEnv::from_raw_parts(None, Some(OsStr::new("/bin")), Vec::new());
    let mut req_ok = req_args;
    req_ok.coblang_bin = Some(PathBuf::from("coblang"));
    req_ok.gcobol_mode = CompilerAvailabilityMode::Disabled;
    runner.clear();
    runner.push_ok(b"coblang 0.0.2\n");
    runner.push_ok(b"cobc 3.2.0\n");
    check(
        run_benchmark_suite(&req_ok, &empty_rt_env, &fs, &runner).is_err(),
        "required cobc calibrated, empty suite rejected",
    )
}

/// Tests workload staging faults, subprocess failures, parity mismatches, `hyperfine` errors, and green runs.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn runner_workload_faults_parity_and_modes_cover_all_branches() -> Result<()> {
    let env = ToolSearchEnv::from_raw_parts(
        None,
        Some(OsStr::new("/bin")),
        vec![
            (String::from("PATH"), String::from("/bin")),
            (String::from("COBLANG_RT_LIB_DIR"), String::from("/rt_env")),
        ],
    );
    let base = sample_bench_args()?;
    let runner = RecordedProcessRunner::new();

    // Suite directory fault & invalid workload stem
    let bad_suite_fs = InMemoryBenchmarkFs::new();
    seed_four_way_vfs(&bad_suite_fs);
    bad_suite_fs.inject_fault(Path::new("/repo/suite"));
    runner.push_ok(b"coblang 0.0.2\n");
    runner.push_ok(b"cobc 3.2.0\n");
    runner.push_ok(b"gcobol 16.0.0\n");
    check(
        run_benchmark_suite(&base, &env, &bad_suite_fs, &runner).is_err(),
        "suite_dir list fault",
    )?;

    let bad_stem_fs = InMemoryBenchmarkFs::new();
    seed_four_way_vfs(&bad_stem_fs);
    bad_stem_fs.put_file(Path::new("/repo/suite/bad stem.cob"), b"X");
    runner.push_ok(b"coblang 0.0.2\n");
    runner.push_ok(b"cobc 3.2.0\n");
    runner.push_ok(b"gcobol 16.0.0\n");
    check(
        run_benchmark_suite(&base, &env, &bad_stem_fs, &runner).is_err(),
        "invalid stem filename rejected",
    )?;

    // Staging faults: sandbox mkdir, source read, o2/o3/cobc/gcobol slot staging, missing compiled binary
    for (fault_target, pre_oks) in [
        ("/work/bench_01", 3_usize),
        ("/repo/suite/bench_01.cob", 3),
        ("/work/bench_01/slot_coblang_o2", 3),
        ("/work/bench_01/slot_coblang_o2/workload.cob", 3),
        ("/work/bench_01/slot_coblang_o3", 5),
        ("/work/bench_01/slot_cobc", 7),
        ("/work/bench_01/slot_gcobol", 9),
    ] {
        let ffs = InMemoryBenchmarkFs::new();
        seed_four_way_vfs(&ffs);
        ffs.inject_fault(Path::new(fault_target));
        runner.push_ok(b"coblang 0.0.2\n");
        runner.push_ok(b"cobc 3.2.0\n");
        runner.push_ok(b"gcobol 16.0.0\n");
        for _ in 3..pre_oks {
            runner.push_ok(b"OK\n");
        }
        check(
            run_benchmark_suite(&base, &env, &ffs, &runner).is_err(),
            "staging fault",
        )?;
    }

    let miss_exe_fs = InMemoryBenchmarkFs::new();
    seed_four_way_vfs(&miss_exe_fs);
    miss_exe_fs.inject_fault(
        &Path::new("/work/bench_01/slot_coblang_o2").join(CoblangOptSlot::O2.exe_name()),
    );
    runner.push_ok(b"coblang 0.0.2\n");
    runner.push_ok(b"cobc 3.2.0\n");
    runner.push_ok(b"gcobol 16.0.0\n");
    runner.push_ok(b"");
    check(
        run_benchmark_suite(&base, &env, &miss_exe_fs, &runner).is_err(),
        "missing compiled exe",
    )?;

    exercise_probe_and_hyperfine_failures(&base, &env)?;
    exercise_successful_update_check_and_print_modes(&base, &env)
}

/// Exercises subprocess timeout/exit/UTF-8 errors, parity mismatches, and `hyperfine` step errors.
///
/// # Arguments
///
/// * `base` - Baseline [`BenchmarkCliArgs`].
/// * `env` - Shared [`ToolSearchEnv`].
///
/// # Errors
///
/// Returns [`CoblangError`] on unexpected test outcomes.
fn exercise_probe_and_hyperfine_failures(
    base: &BenchmarkCliArgs,
    env: &ToolSearchEnv,
) -> Result<()> {
    let vfs = InMemoryBenchmarkFs::new();
    seed_four_way_vfs(&vfs);
    let runner = RecordedProcessRunner::new();

    // Timeout, non-zero exit, and invalid UTF-8 stdout during probe
    for bad_out in [
        BenchCommandOutput {
            exit_code: None,
            stdout: Vec::new(),
            stderr: b"killed".to_vec(),
            timeout_state: ProcessTimeoutState::TimedOut,
        },
        BenchCommandOutput {
            exit_code: Some(1),
            stdout: Vec::new(),
            stderr: b"compile failed\n".to_vec(),
            timeout_state: ProcessTimeoutState::CompletedWithinLimit,
        },
        BenchCommandOutput {
            exit_code: Some(0),
            stdout: vec![0xFF_u8],
            stderr: Vec::new(),
            timeout_state: ProcessTimeoutState::CompletedWithinLimit,
        },
    ] {
        runner.push_ok(b"coblang 0.0.2\n");
        runner.push_ok(b"cobc 3.2.0\n");
        runner.push_ok(b"gcobol 16.0.0\n");
        runner.push_raw(Ok(bad_out));
        check(
            run_benchmark_suite(base, env, &vfs, &runner).is_err(),
            "bad subprocess output rejected",
        )?;
    }

    // Queue exhaustion at o2 run, o3 compile, cobc compile, gcobol compile
    for pre_oks in [4_usize, 5, 7, 9] {
        for _ in 0..pre_oks {
            runner.push_ok(b"v 1.0\n");
        }
        check(
            run_benchmark_suite(base, env, &vfs, &runner).is_err(),
            "probe step failure",
        )?;
    }

    // Parity mismatches: o2 != o3, cobc != o2, gcobol != o2
    push_four_way_responses(&runner, b"A\n", b"B\n", b"A\n", b"A\n", 0);
    check(
        run_benchmark_suite(base, env, &vfs, &runner).is_err(),
        "o2 != o3 mismatch",
    )?;
    push_four_way_responses(&runner, b"A\n", b"A\n", b"B\n", b"A\n", 0);
    check(
        run_benchmark_suite(base, env, &vfs, &runner).is_err(),
        "cobc != o2 mismatch",
    )?;
    push_four_way_responses(&runner, b"A\n", b"A\n", b"A\n", b"B\n", 0);
    check(
        run_benchmark_suite(base, env, &vfs, &runner).is_err(),
        "gcobol != o2 mismatch",
    )?;

    // Failure at each of the 8 hyperfine steps (cobc cmp/run, gcobol cmp/run, o2 cmp/run, o3 cmp/run)
    for hf_ok in 0..8_usize {
        push_four_way_responses(&runner, b"42\n", b"42\n", b"42\n", b"42\n", hf_ok);
        check(
            run_benchmark_suite(base, env, &vfs, &runner).is_err(),
            "hyperfine step failure",
        )?;
    }

    // Missing and corrupt hyperfine JSON export
    let miss_json_fs = InMemoryBenchmarkFs::new();
    seed_four_way_vfs(&miss_json_fs);
    miss_json_fs.inject_fault(Path::new("/work/bench_01/slot_cobc/compile_cobc_o2.json"));
    push_four_way_responses(&runner, b"42\n", b"42\n", b"42\n", b"42\n", 1);
    check(
        run_benchmark_suite(base, env, &miss_json_fs, &runner).is_err(),
        "missing hyperfine json",
    )?;

    let bad_json_fs = InMemoryBenchmarkFs::new();
    seed_four_way_vfs(&bad_json_fs);
    bad_json_fs.put_file(
        Path::new("/work/bench_01/slot_cobc/compile_cobc_o2.json"),
        b"{bad",
    );
    push_four_way_responses(&runner, b"42\n", b"42\n", b"42\n", b"42\n", 1);
    check(
        run_benchmark_suite(base, env, &bad_json_fs, &runner).is_err(),
        "corrupt hyperfine json",
    )
}

/// Exercises `Default`, `Clone`, `PartialEq`, and `Debug` on zero-sized unit structs `val`.
///
/// # Arguments
///
/// * `val` - Sample default-constructible value.
///
/// # Errors
///
/// Returns [`CoblangError`] if clone/default equality or `Debug` formatting fails.
fn assert_unit_struct_traits<T: Clone + Default + Eq + Debug>(val: &T) -> Result<()> {
    let cloned = val.clone();
    let def = T::default();
    check(
        *val == cloned && *val == def && !format!("{val:?}").is_empty(),
        "unit struct Clone/Default/Eq/Debug traits",
    )
}

/// Exercises full green 4-way `UpdateInPlace`, `CheckSynchronized`, `--json-out`, and write faults.
///
/// # Arguments
///
/// * `base` - Baseline [`BenchmarkCliArgs`].
/// * `env` - Shared [`ToolSearchEnv`].
///
/// # Errors
///
/// Returns [`CoblangError`] on unexpected test outcomes.
fn exercise_successful_update_check_and_print_modes(
    base: &BenchmarkCliArgs,
    env: &ToolSearchEnv,
) -> Result<()> {
    let vfs = InMemoryBenchmarkFs::new();
    seed_four_way_vfs(&vfs);
    let runner = RecordedProcessRunner::new();

    push_four_way_responses(&runner, b"42\r\n", b"42\n", b"42\n", b"42\n", 8);
    let rep = run_benchmark_suite(base, env, &vfs, &runner)?;
    let synced_md = vfs.read_to_string(Path::new("/repo/BENCHMARKS.md"))?;
    let exported_json = vfs.read_to_string(Path::new("/repo/bench.json"))?;
    check(
        rep.rows.len() == 1 && synced_md.contains("`01`") && exported_json.contains("\"bench_01\""),
        "4-way update-in-place and json export",
    )?;

    let mut check_cfg = base.clone();
    check_cfg.update_mode = TableUpdateMode::CheckSynchronized;
    check_cfg.json_out = None;
    check_cfg.rt_lib_dir = Some(PathBuf::from("/explicit_rt"));
    push_four_way_responses(&runner, b"42\n", b"42\n", b"42\n", b"42\n", 8);
    check(
        run_benchmark_suite(&check_cfg, env, &vfs, &runner).is_ok(),
        "check mode passes when synchronized",
    )?;

    vfs.put_file(
        Path::new("/repo/BENCHMARKS.md"),
        format!("{BENCHMARK_TABLE_START}\nstale\n{BENCHMARK_TABLE_END}").as_bytes(),
    );
    push_four_way_responses(&runner, b"42\n", b"42\n", b"42\n", b"42\n", 8);
    check(
        run_benchmark_suite(&check_cfg, env, &vfs, &runner).is_err(),
        "check mode rejects stale markdown",
    )?;

    let ro_md_fs = InMemoryBenchmarkFs::new();
    seed_four_way_vfs(&ro_md_fs);
    ro_md_fs.inject_write_fault(Path::new("/repo/BENCHMARKS.md"));
    push_four_way_responses(&runner, b"42\n", b"42\n", b"42\n", b"42\n", 8);
    check(
        run_benchmark_suite(base, env, &ro_md_fs, &runner).is_err(),
        "markdown_out write fault",
    )?;

    let json_fault_fs = InMemoryBenchmarkFs::new();
    seed_four_way_vfs(&json_fault_fs);
    json_fault_fs.inject_fault(Path::new("/repo/bench.json"));
    push_four_way_responses(&runner, b"42\n", b"42\n", b"42\n", b"42\n", 8);
    check(
        run_benchmark_suite(base, env, &json_fault_fs, &runner).is_err(),
        "json_out write fault",
    )?;

    exercise_print_only_and_cli_runner(&runner)
}

/// Exercises `PrintOnly` mode with both GNU oracles disabled and `run_bench_cli` exit codes.
///
/// # Arguments
///
/// * `runner` - Shared [`RecordedProcessRunner`].
///
/// # Errors
///
/// Returns [`CoblangError`] on unexpected test outcomes.
fn exercise_print_only_and_cli_runner(runner: &RecordedProcessRunner) -> Result<()> {
    runner.clear();
    let env_no_rt = ToolSearchEnv::from_raw_parts(None, Some(OsStr::new("/bin")), Vec::new());
    let single_fs = InMemoryBenchmarkFs::new();
    single_fs.add_executable("/bin/coblang");
    single_fs.add_executable("/bin/hyperfine");
    single_fs.put_file(Path::new("/repo/suite/bench_01.cob"), b"ID.\n");
    let sb = Path::new("/work/bench_01");
    for slot in [CoblangOptSlot::O2, CoblangOptSlot::O3] {
        let sdir = sb.join(slot.sandbox_subdir_name());
        single_fs.put_file(&sdir.join(slot.exe_name()), &[0_u8; 2_048]);
        single_fs.put_file(&sdir.join(slot.compile_json_name()), SAMPLE_HF_V2_JSON);
        single_fs.put_file(&sdir.join(slot.run_json_name()), SAMPLE_HF_V2_JSON);
    }
    let mut out_buf = Vec::new();
    let mut err_buf = Vec::new();
    check(
        run_bench_cli(
            &cli_vec(&["--help"]),
            Path::new("/repo"),
            &env_no_rt,
            &single_fs,
            runner,
            &mut out_buf,
            &mut err_buf,
        ) == 0
            && run_bench_cli(
                &cli_vec(&["--bad"]),
                Path::new("/repo"),
                &env_no_rt,
                &single_fs,
                runner,
                &mut out_buf,
                &mut err_buf,
            ) == 2
            && run_bench_cli(
                &cli_vec(&["--update-mode", "print-only"]),
                Path::new("/repo"),
                &env_no_rt,
                &single_fs,
                runner,
                &mut out_buf,
                &mut err_buf,
            ) == 1,
        "run_bench_cli help, invalid flag, and error exit codes",
    )?;

    runner.push_ok(b"coblang 0.0.2\n");
    runner.push_ok(b"");
    runner.push_ok(b"OK\n");
    runner.push_ok(b"");
    runner.push_ok(b"OK\n");
    for _ in 0..4 {
        runner.push_ok(b"");
    }
    out_buf.clear();
    let ok_code = run_bench_cli(
        &cli_vec(&[
            "--suite-dir",
            "/repo/suite",
            "--work-dir",
            "/work",
            "--cobc-mode",
            "disabled",
            "--gcobol-mode",
            "disabled",
            "--update-mode",
            "print-only",
        ]),
        Path::new("/repo"),
        &env_no_rt,
        &single_fs,
        runner,
        &mut out_buf,
        &mut err_buf,
    );
    check(
        ok_code == 0 && String::from_utf8_lossy(&out_buf).contains("completed 1 workload(s)"),
        "run_bench_cli print-only success",
    )
}

/// Exercises `StdBenchmarkFs`, `StdBenchmarkProcessRunner`, `drain_bounded_pipe`, and `coblang-bench` binary.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn real_os_ports_and_binary_entrypoint_cover_all_branches() -> Result<()> {
    check(
        drain_bounded_pipe::<&[u8]>(None).is_empty()
            && drain_bounded_pipe(Some(&b"abc"[..])) == b"abc",
        "drain_bounded_pipe None and Some",
    )?;

    let std_fs = StdBenchmarkFs;
    let std_proc = StdBenchmarkProcessRunner;
    assert_value_traits(
        &ExecutablePresence::Executable,
        &ExecutablePresence::MissingOrNonExecutable,
    )?;
    assert_value_traits(
        &ProcessTimeoutState::CompletedWithinLimit,
        &ProcessTimeoutState::TimedOut,
    )?;
    assert_unit_struct_traits(&std_fs)?;
    assert_unit_struct_traits(&std_proc)?;

    let tmp = std::env::temp_dir().join(format!("coblang_bench_cov_{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std_fs.create_dir_all(&tmp)?;

    let cob_a = tmp.join("b02.cbl");
    let cob_b = tmp.join("b01.cob");
    let txt_f = tmp.join("notes.txt");
    std_fs.write_bytes(&cob_a, b"A")?;
    std_fs.write_bytes(&cob_b, b"B")?;
    std_fs.write_bytes(&txt_f, b"hello")?;
    check(
        std_fs.read_bytes(&txt_f)? == b"hello"
            && std_fs.read_to_string(&txt_f)? == "hello"
            && std_fs.read_bytes(&tmp.join("missing")).is_err()
            && std_fs.read_to_string(&tmp.join("missing")).is_err()
            && std_fs.write_bytes(&tmp, b"dir").is_err()
            && std_fs.create_dir_all(&txt_f.join("sub")).is_err(),
        "StdBenchmarkFs read/write/mkdir success and error branches",
    )?;

    let exe_probe = tmp.join("probe.cmd");
    std_fs.write_bytes(&exe_probe, b"@echo off\r\n")?;
    set_unix_mode(&txt_f, 0o644)?;
    set_unix_mode(&exe_probe, 0o755)?;
    check(
        std_fs.check_executable(&tmp.join("missing")) == ExecutablePresence::MissingOrNonExecutable
            && std_fs.check_executable(&tmp) == ExecutablePresence::MissingOrNonExecutable
            && std_fs.check_executable(&txt_f) == ExecutablePresence::MissingOrNonExecutable
            && std_fs.check_executable(&exe_probe) == ExecutablePresence::Executable,
        "StdBenchmarkFs check_executable cases",
    )?;

    let listed = std_fs.list_cob_files_sorted(&tmp)?;
    check(
        listed == vec![cob_b, cob_a] && std_fs.list_cob_files_sorted(&tmp.join("missing")).is_err(),
        "StdBenchmarkFs list_cob_files_sorted",
    )?;

    exercise_real_process_runner_and_binary(std_proc, &tmp)?;
    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Exercises `StdBenchmarkProcessRunner` subprocess lifecycles and the compiled `coblang-bench` binary.
///
/// # Arguments
///
/// * `std_proc` - Production [`StdBenchmarkProcessRunner`] adapter.
/// * `tmp` - Temporary working directory.
///
/// # Errors
///
/// Returns [`CoblangError`] on unexpected subprocess results.
fn exercise_real_process_runner_and_binary(
    std_proc: StdBenchmarkProcessRunner,
    tmp: &Path,
) -> Result<()> {
    #[cfg(not(windows))]
    let (shell_prog, ok_args, err_args, slow_args) = (
        PathBuf::from("/bin/sh"),
        cli_vec(&["-c", "printf 'hi'; printf 'warn' >&2; exit 0"]),
        cli_vec(&["-c", "exit 3"]),
        cli_vec(&["-c", "sleep 5"]),
    );
    #[cfg(windows)]
    let (shell_prog, ok_args, err_args, slow_args) = (
        PathBuf::from("cmd"),
        cli_vec(&["/C", "<nul set /p =hi& echo warn>&2& exit /b 0"]),
        cli_vec(&["/C", "exit /b 3"]),
        cli_vec(&["/C", "ping -n 6 127.0.0.1 >NUL"]),
    );
    let ok_spec = BenchCommandSpec {
        program: shell_prog.clone(),
        args: ok_args,
        cwd: tmp.to_path_buf(),
        env: vec![(String::from("FOO"), String::from("BAR"))],
        timeout: BenchmarkTimeoutMs::TEN_SECONDS,
    };
    let mut err_spec = ok_spec.clone();
    err_spec.args = err_args;
    assert_value_traits(&ok_spec, &err_spec)?;

    let out_ok = std_proc.run_command(&ok_spec)?;
    let out_nz = std_proc.run_command(&err_spec)?;
    assert_value_traits(&out_ok, &out_nz)?;
    check(
        out_ok.exit_code == Some(0)
            && out_ok.stdout_utf8("sh")?.trim_end() == "hi"
            && out_ok.stderr_trimmed_lossy() == "warn"
            && out_nz.exit_code == Some(3),
        "StdBenchmarkProcessRunner normal exits",
    )?;

    let bad_spawn = BenchCommandSpec {
        program: tmp.join("does_not_exist_bin"),
        args: Vec::new(),
        cwd: tmp.to_path_buf(),
        env: Vec::new(),
        timeout: BenchmarkTimeoutMs::TEN_SECONDS,
    };
    check(
        std_proc.run_command(&bad_spawn).is_err(),
        "StdBenchmarkProcessRunner spawn failure",
    )?;

    let mut slow_env = Vec::new();
    for key in ["PATH", "SystemRoot", "COMSPEC"] {
        if let Ok(val) = std::env::var(key) {
            slow_env.push((String::from(key), val));
        }
    }
    let slow_spec = BenchCommandSpec {
        program: shell_prog,
        args: slow_args,
        cwd: tmp.to_path_buf(),
        env: slow_env,
        timeout: BenchmarkTimeoutMs::new(60)?,
    };
    let timed_out = std_proc.run_command(&slow_spec)?;
    check(
        timed_out.timeout_state == ProcessTimeoutState::TimedOut,
        "StdBenchmarkProcessRunner timeout kill",
    )?;

    let bin_exe = Path::new(env!("CARGO_BIN_EXE_coblang-bench"));
    let st_help = Command::new(bin_exe).arg("--help").status()?;
    let st_bad = Command::new(bin_exe).arg("--unknown-opt").status()?;
    let bad_md_out = tmp.join("missing_parent_dir_xyz").join("BENCH.md");
    let st_err = Command::new(bin_exe)
        .arg("--markdown-out")
        .arg(&bad_md_out)
        .status()?;
    check(
        st_help.code() == Some(0)
            && st_bad.code() == Some(2)
            && st_err.code() == Some(1)
            && !ToolSearchEnv::from_process_env().ambient_env.is_empty(),
        "coblang-bench binary exit codes",
    )
}

/// Tests `SpeedupRatioCeiling`, `O3SlowdownTolerancePct`, `verify_regression_ratchets`, and mock `cobc`/`gcobol`/`hyperfine` binaries.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn regression_ratchets_and_mock_gnu_executables_cover_all_branches() -> Result<()> {
    let hi_us = Microseconds::from_raw((1_u64 << 33) + 500);
    check(
        Microseconds::from_raw(100).ratio_over(Microseconds::ZERO) > 99.0
            && hi_us.ratio_over(hi_us) > 0.999
            && parse_ratio_ceiling_str("1.25", "--max-workload-ratio")?.get() > 1.2
            && parse_ratio_ceiling_str("nope", "--max-workload-ratio").is_err()
            && parse_ratio_ceiling_str("0.0", "--max-workload-ratio").is_err(),
        "Microseconds::ratio_over and parse_ratio_ceiling_str",
    )?;

    let tol0 = O3SlowdownTolerancePct::try_new(0.0)?;
    let tol5 = O3SlowdownTolerancePct::parse_str("5.0")?;
    assert_value_traits(&tol0, &tol5)?;
    check(
        tol5.ceiling().get() > 1.04
            && O3SlowdownTolerancePct::try_new(-0.1).is_err()
            && O3SlowdownTolerancePct::try_new(f64::NAN).is_err()
            && O3SlowdownTolerancePct::try_new(f64::INFINITY).is_err()
            && O3SlowdownTolerancePct::parse_str("bad").is_err(),
        "O3SlowdownTolerancePct validation",
    )?;

    exercise_ratchet_ceiling_matrix(tol5)?;
    exercise_mock_gnu_binaries_auto_and_required()
}

/// Exercises pass and `CoblangError::BenchmarkRegressionExceeded` branches across workload, total, and `-O3 vs -O2` ratchets.
///
/// # Arguments
///
/// * `tol5` - Validated `5%` `-O3 vs -O2` tolerance.
///
/// # Errors
///
/// Returns [`CoblangError`] on unexpected test outcomes.
fn exercise_ratchet_ceiling_matrix(tol5: O3SlowdownTolerancePct) -> Result<()> {
    let mk_metrics = |exec_us: u64| CompilerModeMetrics {
        compile: SampleStats {
            median: Microseconds::from_raw(1_000),
            stddev: Microseconds::from_raw(10),
            peak_rss: ByteSize::from_raw(1_024),
        },
        execution: SampleStats {
            median: Microseconds::from_raw(exec_us),
            stddev: Microseconds::from_raw(5),
            peak_rss: ByteSize::from_raw(1_024),
        },
        binary_size: ByteSize::from_raw(4_096),
    };

    let row_measured = BenchmarkWorkloadRow {
        stem: WorkloadStem::new("bench_01")?,
        cobc: OracleSlotState::Measured(mk_metrics(100)),
        gcobol: OracleSlotState::Measured(mk_metrics(100)),
        coblang_o2: mk_metrics(80),
        coblang_o3: mk_metrics(82),
        wasm: None,
    };
    let row_unavail = BenchmarkWorkloadRow {
        stem: WorkloadStem::new("bench_02")?,
        cobc: OracleSlotState::Unavailable {
            reason: String::from("not installed"),
        },
        gcobol: OracleSlotState::Unavailable {
            reason: String::from("not installed"),
        },
        coblang_o2: mk_metrics(80),
        coblang_o3: mk_metrics(90),
        wasm: None,
    };

    let mut args = sample_bench_args()?;
    args.max_workload_ratio = Some(SpeedupRatioCeiling::try_new(1.0)?);
    args.max_geomean_ratio = Some(SpeedupRatioCeiling::try_new(1.0)?);
    args.max_total_ratio = Some(SpeedupRatioCeiling::try_new(1.0)?);
    args.o3_vs_o2_tolerance = Some(tol5);
    verify_regression_ratchets(&args, core::slice::from_ref(&row_measured))?;

    // Unavailable oracle slots skip oracle ratio checks; O3 90 vs O2 80 (+12.5%) fails 5% tolerance!
    check(
        matches!(
            verify_regression_ratchets(&args, &[row_measured.clone(), row_unavail]),
            Err(CoblangError::BenchmarkRegressionExceeded {
                metric: coblang_common::BenchmarkRegressionMetric::O3VsO2,
                ..
            })
        ),
        "o3-vs-o2 regression detected",
    )?;

    // Workload ceiling exceeded: 0.82 > 0.81 fails on O3; 0.80 > 0.70 fails on O2.
    args.max_workload_ratio = Some(SpeedupRatioCeiling::try_new(0.81)?);
    check(
        matches!(
            verify_regression_ratchets(&args, core::slice::from_ref(&row_measured)),
            Err(CoblangError::BenchmarkRegressionExceeded {
                metric: coblang_common::BenchmarkRegressionMetric::WorkloadRatio,
                ..
            })
        ),
        "workload-ratio O3 ceiling exceeded",
    )?;
    args.max_workload_ratio = None;
    args.max_geomean_ratio = Some(SpeedupRatioCeiling::try_new(0.81)?);
    check(
        matches!(
            verify_regression_ratchets(&args, core::slice::from_ref(&row_measured)),
            Err(CoblangError::BenchmarkRegressionExceeded {
                metric: coblang_common::BenchmarkRegressionMetric::GeomeanRatio,
                ..
            })
        ),
        "geomean-ratio ceiling exceeded",
    )?;
    args.max_geomean_ratio = None;
    args.max_total_ratio = Some(SpeedupRatioCeiling::try_new(0.81)?);
    check(
        matches!(
            verify_regression_ratchets(&args, core::slice::from_ref(&row_measured)),
            Err(CoblangError::BenchmarkRegressionExceeded {
                metric: coblang_common::BenchmarkRegressionMetric::TotalRatio,
                ..
            })
        ),
        "total-ratio ceiling exceeded",
    )
}

/// Exercises real mock `coblang`, `cobc`, `gcobol`, and `hyperfine` shell executables across `--gcobol-mode required` and `auto`.
/// Compiles a small C source string into `out_exe` using `cl.exe` on Windows MSVC.
///
/// # Arguments
///
/// * `work_dir` - Temporary working directory for `.c`/`.obj` scratch files.
/// * `c_name` - Scratch C filename inside `work_dir`.
/// * `out_exe` - Destination `.exe` path.
/// * `c_source` - ANSI C source code.
///
/// # Errors
///
/// Returns [`CoblangError`] if writing the C source or invoking `cl.exe` fails.
#[cfg(windows)]
fn compile_c_mock_with_msvc(
    work_dir: &Path,
    c_name: &str,
    out_exe: &Path,
    c_source: &str,
) -> Result<()> {
    let c_path = work_dir.join(c_name);
    std::fs::write(&c_path, c_source)?;
    let status = Command::new("cl.exe")
        .current_dir(work_dir)
        .args(["/nologo", "/MD"])
        .arg(&c_path)
        .arg(format!("/Fe:{}", out_exe.display()))
        .status()?;
    check(status.success(), "compiled mock binary with cl.exe")
}

/// Exercises real `StdBenchmarkProcessRunner` + `StdBenchmarkFs` with mock GNU binaries across `auto` and `required` modes.
///
/// Stages mock `coblang`, `cobc`, `gcobol`, and `hyperfine` executables into `bin_dir` and returns `gcobol`'s path.
///
/// # Arguments
///
/// * `tmp` - Scratch root directory for Windows `.c` compilations.
/// * `bin_dir` - Destination mock binary directory.
///
/// # Errors
///
/// Returns [`CoblangError`] on filesystem or mock compiler build errors.
fn stage_mock_gnu_and_hyperfine_binaries(tmp: &Path, bin_dir: &Path) -> Result<PathBuf> {
    #[cfg(not(windows))]
    {
        _ = tmp;
        let compiler_script = "#!/bin/sh\n\
if [ \"$1\" = \"--version\" ]; then echo \"${0##*/} 1.2.3\"; exit 0; fi\n\
out=\"\"\n\
while [ $# -gt 0 ]; do\n\
  if [ \"$1\" = \"-o\" ]; then shift; out=\"$1\"; fi\n\
  shift\n\
done\n\
printf '#!/bin/sh\\necho MOCK_OK\\n' > \"$out\"\n\
/bin/chmod +x \"$out\"\n";
        let hf_script = "#!/bin/sh\n\
json=\"\"\n\
while [ $# -gt 0 ]; do\n\
  if [ \"$1\" = \"--export-json\" ]; then shift; json=\"$1\"; fi\n\
  shift\n\
done\n\
printf '{\"results\":[{\"summary\":{\"time_wall_clock\":{\"median\":0.010,\"stddev\":0.001},\"memory_peak_resident\":{\"median\":2097152.0}}}]}' > \"$json\"\n";

        for name in ["coblang", "cobc", "gcobol"] {
            let p = bin_dir.join(name);
            std::fs::write(&p, compiler_script)?;
            set_unix_mode(&p, 0o755)?;
        }
        let hf_p = bin_dir.join("hyperfine");
        std::fs::write(&hf_p, hf_script)?;
        set_unix_mode(&hf_p, 0o755)?;
        Ok(bin_dir.join("gcobol"))
    }
    #[cfg(windows)]
    {
        let stub_exe = tmp.join("mock_ok.exe");
        compile_c_mock_with_msvc(
            tmp,
            "mock_ok.c",
            &stub_exe,
            "#include <stdio.h>\nint main(void) { puts(\"MOCK_OK\"); return 0; }\n",
        )?;
        let stub_posix = stub_exe.to_string_lossy().replace('\\', "/");
        let comp_exe = bin_dir.join("coblang.exe");
        compile_c_mock_with_msvc(
            tmp,
            "mock_compiler.c",
            &comp_exe,
            &format!(
                "#include <stdio.h>\n\
                 #include <string.h>\n\
                 int main(int argc, char **argv) {{\n\
                     char *out_path = NULL;\n\
                     int i;\n\
                     for (i = 1; i < argc; ++i) {{\n\
                         if (strcmp(argv[i], \"--version\") == 0) {{ puts(\"mock_compiler 1.2.3\"); return 0; }}\n\
                         if (strcmp(argv[i], \"-o\") == 0 && i + 1 < argc) {{ out_path = argv[++i]; }}\n\
                     }}\n\
                     if (out_path != NULL) {{\n\
                         FILE *src = fopen(\"{stub_posix}\", \"rb\");\n\
                         FILE *dst = fopen(out_path, \"wb\");\n\
                         char buf[4096];\n\
                         size_t n;\n\
                         if (src == NULL || dst == NULL) return 1;\n\
                         while ((n = fread(buf, 1, sizeof(buf), src)) > 0) {{ fwrite(buf, 1, n, dst); }}\n\
                         fclose(src);\n\
                         fclose(dst);\n\
                     }}\n\
                     return 0;\n\
                 }}\n"
            ),
        )?;
        std::fs::copy(&comp_exe, bin_dir.join("cobc.exe"))?;
        std::fs::copy(&comp_exe, bin_dir.join("gcobol.exe"))?;

        compile_c_mock_with_msvc(
            tmp,
            "mock_hyperfine.c",
            &bin_dir.join("hyperfine.exe"),
            "#include <stdio.h>\n\
             #include <string.h>\n\
             int main(int argc, char **argv) {\n\
                 char *jf = NULL;\n\
                 int i;\n\
                 for (i = 1; i + 1 < argc; ++i) {\n\
                     if (strcmp(argv[i], \"--export-json\") == 0) { jf = argv[++i]; }\n\
                 }\n\
                 if (jf != NULL) {\n\
                     FILE *f = fopen(jf, \"wb\");\n\
                     if (f == NULL) return 1;\n\
                     fputs(\"{\\\"results\\\":[{\\\"summary\\\":{\\\"time_wall_clock\\\":{\\\"median\\\":0.010,\\\"stddev\\\":0.001},\\\"memory_peak_resident\\\":{\\\"median\\\":2097152.0}}}]}\\n\", f);\n\
                     fclose(f);\n\
                 }\n\
                 return 0;\n\
             }\n",
        )?;
        Ok(bin_dir.join("gcobol.exe"))
    }
}

///
/// # Errors
///
/// Returns [`CoblangError`] on unexpected filesystem or subprocess errors.
fn exercise_mock_gnu_binaries_auto_and_required() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang_bench_mock_gnu_{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    let bin_dir = tmp.join("bin");
    let suite_dir = tmp.join("suite");
    let work_dir = tmp.join("work");
    std::fs::create_dir_all(&bin_dir)?;
    std::fs::create_dir_all(&suite_dir)?;
    std::fs::write(
        suite_dir.join("bench_01_mock.cob"),
        b"IDENTIFICATION DIVISION.\n",
    )?;
    let md_path = tmp.join("BENCHMARKS.md");
    std::fs::write(
        &md_path,
        format!("# Mock\n{BENCHMARK_TABLE_START}\nold\n{BENCHMARK_TABLE_END}\n"),
    )?;
    let gcobol_bin_path = stage_mock_gnu_and_hyperfine_binaries(&tmp, &bin_dir)?;

    let sys_path = std::env::var("PATH").unwrap_or_default();
    let sep = if cfg!(windows) { ";" } else { ":" };
    let combined_path = format!("{}{sep}{sys_path}", bin_dir.display());
    let mut mock_ambient = vec![(String::from("PATH"), combined_path)];
    for key in ["SystemRoot", "COMSPEC"] {
        if let Ok(val) = std::env::var(key) {
            mock_ambient.push((String::from(key), val));
        }
    }
    let env = ToolSearchEnv::from_raw_parts(None, Some(bin_dir.as_os_str()), mock_ambient);
    let fs = StdBenchmarkFs;
    let proc_runner = StdBenchmarkProcessRunner;

    // 1. Both `--cobc-mode required` and `--gcobol-mode required` -> all 4 columns populated + ratchets pass!
    let mut args = BenchmarkCliArgs {
        suite_dir,
        tier: BenchmarkSuiteTier::Standard,
        markdown_out: md_path,
        json_out: None,
        work_dir,
        warmup_runs: WarmupCount::new(0)?,
        measured_runs: MeasuredRunCount::new(1)?,
        suite_filter: None,
        timeout: BenchmarkTimeoutMs::TEN_SECONDS,
        coblang_bin: None,
        cobc_bin: None,
        gcobol_bin: None,
        hyperfine_bin: None,
        rt_lib_dir: None,
        cobc_mode: CompilerAvailabilityMode::Required,
        gcobol_mode: CompilerAvailabilityMode::Required,
        wasm_mode: CompilerAvailabilityMode::Disabled,
        wasmtime_bin: None,
        platform_override: Some(BenchmarkHostPlatform::LinuxX86_64),
        update_mode: TableUpdateMode::UpdateInPlace,
        max_workload_ratio: Some(SpeedupRatioCeiling::try_new(1.5)?),
        max_geomean_ratio: Some(SpeedupRatioCeiling::try_new(1.5)?),
        max_total_ratio: Some(SpeedupRatioCeiling::try_new(1.5)?),
        o3_vs_o2_tolerance: Some(O3SlowdownTolerancePct::try_new(10.0)?),
        wasm_o3_vs_o2_tolerance: None,
        max_wasm_oz_bytes: None,
    };
    let rep4 = run_benchmark_suite(&args, &env, &fs, &proc_runner)?;
    check(
        rep4.rendered_table.contains("cobc 1.2.3")
            && rep4.rendered_table.contains("gcobol 1.2.3")
            && !rep4.rendered_table.contains("N/A"),
        "4-way mock execution populated all 4 compiler columns",
    )?;

    // 2. Regression ceiling failure inside `run_benchmark_suite` (`1.000x > 0.500x`).
    args.max_workload_ratio = Some(SpeedupRatioCeiling::try_new(0.5)?);
    check(
        matches!(
            run_benchmark_suite(&args, &env, &fs, &proc_runner),
            Err(CoblangError::BenchmarkRegressionExceeded { .. })
        ),
        "run_benchmark_suite propagates BenchmarkRegressionExceeded",
    )?;

    // 3. Remove `gcobol`: `--gcobol-mode required` fails, while `--gcobol-mode auto` marks `gcobol` `N/A`!
    std::fs::remove_file(&gcobol_bin_path)?;
    args.max_workload_ratio = Some(SpeedupRatioCeiling::try_new(1.5)?);
    check(
        matches!(
            run_benchmark_suite(&args, &env, &fs, &proc_runner),
            Err(CoblangError::BenchmarkToolMissing { .. })
        ),
        "--gcobol-mode required rejects missing gcobol",
    )?;
    args.gcobol_mode = CompilerAvailabilityMode::AutoDetect;
    let rep_auto = run_benchmark_suite(&args, &env, &fs, &proc_runner)?;
    std::fs::remove_dir_all(&tmp)?;
    check(
        rep_auto.rendered_table.contains("N/A (not installed)"),
        "--gcobol-mode auto renders N/A when gcobol is absent",
    )
}

/// Sets Unix permission mode `mode` on `path` (no-op on Windows).
///
/// # Arguments
///
/// * `path` - File path to update.
/// * `mode` - Octal permission mask.
///
/// # Errors
///
/// Propagates `std::fs::set_permissions` or metadata errors.
fn set_unix_mode(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    {
        let _ignored = core::hint::black_box(&(mode));
        let _ignored = std::fs::metadata(path)?;
    }
    Ok(())
}

/// Exercises Windows MSVC `PATHEXT` binary resolution, `.exe` slot naming, and MSVC SDK environment forwarding.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn windows_msvc_ports_domain_and_env_forwarding_branches() -> Result<()> {
    check(
        is_windows_executable_extension(Path::new("coblang.EXE"))
            && is_windows_executable_extension(Path::new("wrap.cmd"))
            && is_windows_executable_extension(Path::new("wrap.bat"))
            && is_windows_executable_extension(Path::new("wrap.com"))
            && !is_windows_executable_extension(Path::new("readme.txt"))
            && !is_windows_executable_extension(Path::new("noext")),
        "is_windows_executable_extension classification",
    )?;
    check(
        candidate_tool_filenames("coblang", TargetOsFamily::Windows).len() == 4
            && candidate_tool_filenames("coblang.exe", TargetOsFamily::Windows)
                == vec![String::from("coblang.exe")]
            && candidate_tool_filenames("coblang", TargetOsFamily::Linux)
                == vec![String::from("coblang")],
        "candidate_tool_filenames Windows vs Unix",
    )?;
    check(
        GnuOracleKind::Cobc.exe_name_for_os(TargetOsFamily::Windows) == "cobc_o2_bin.exe"
            && GnuOracleKind::Gcobol.exe_name_for_os(TargetOsFamily::Windows)
                == "gcobol_o2_bin.exe"
            && CoblangOptSlot::O2.exe_name_for_os(TargetOsFamily::Windows) == "coblang_o2_bin.exe"
            && CoblangOptSlot::O3.exe_name_for_os(TargetOsFamily::Windows) == "coblang_o3_bin.exe"
            && GnuOracleKind::Cobc.exe_name_for_os(TargetOsFamily::Linux) == "cobc_o2_bin"
            && GnuOracleKind::Gcobol.exe_name_for_os(TargetOsFamily::Linux) == "gcobol_o2_bin"
            && CoblangOptSlot::O2.exe_name_for_os(TargetOsFamily::Linux) == "coblang_o2_bin"
            && CoblangOptSlot::O3.exe_name_for_os(TargetOsFamily::Linux) == "coblang_o3_bin"
            && format_sandbox_run_command("a.exe", TargetOsFamily::Windows) == "'.\\a.exe'"
            && format_sandbox_run_command("a", TargetOsFamily::Linux) == "./a",
        "exe_name_for_os and format_sandbox_run_command",
    )?;
    exercise_ambient_hardware_metadata()?;
    exercise_windows_resolve_and_env()
}

/// Exercises every branch of `extract_llvm_version_from_banner` and `detect_ambient_hardware_metadata`.
///
/// # Errors
///
/// Returns [`CoblangError`] if any hardware metadata extraction branch fails.
fn exercise_ambient_hardware_metadata() -> Result<()> {
    check(
        extract_llvm_version_from_banner("coblang 0.0.2 [MLIR/LLVM 20]") == "20"
            && extract_llvm_version_from_banner("coblang 0.0.2 [MLIR/LLVM ]") == "unknown"
            && extract_llvm_version_from_banner("coblang 0.0.2 [MLIR/LLVM 20") == "unknown"
            && extract_llvm_version_from_banner("coblang 0.0.2") == "unknown",
        "extract_llvm_version_from_banner branches",
    )?;

    let empty_env = ToolSearchEnv::from_raw_parts(None, None, Vec::new());
    check(
        detect_ambient_hardware_metadata(
            BenchmarkHostPlatform::LinuxX86_64,
            "coblang 0.0.2 [MLIR/LLVM 20]",
            &empty_env,
        )
        .is_none(),
        "empty ambient env yields None hardware metadata",
    )?;

    let full_env = ToolSearchEnv::from_raw_parts(
        None,
        None,
        vec![
            (
                String::from("COBLANG_BENCH_OS_VERSION"),
                String::from("macOS 15.4"),
            ),
            (
                String::from("COBLANG_BENCH_CPU_MODEL"),
                String::from("Apple M3 Max"),
            ),
            (
                String::from("COBLANG_BENCH_LOGICAL_CORES"),
                String::from("16"),
            ),
            (
                String::from("COBLANG_BENCH_HYPERFINE_VERSION"),
                String::from("hyperfine 2.0.0"),
            ),
        ],
    );
    let hw_full = detect_ambient_hardware_metadata(
        BenchmarkHostPlatform::MacOsAarch64,
        "coblang 0.0.2 [MLIR/LLVM 20]",
        &full_env,
    );
    check(
        hw_full.as_ref().map(|h| h.logical_cores.get()) == Some(16)
            && hw_full.as_ref().map(|h| h.llvm_version.as_str()) == Some("20"),
        "full ambient env populates RunnerHardwareMetadata",
    )?;

    let fallback_env = ToolSearchEnv::from_raw_parts(
        None,
        None,
        vec![
            (String::from("ImageOS"), String::from("ubuntu24")),
            (
                String::from("COBLANG_BENCH_LOGICAL_CORES"),
                String::from("invalid"),
            ),
        ],
    );
    let hw_fb = detect_ambient_hardware_metadata(
        BenchmarkHostPlatform::LinuxAarch64,
        "coblang 0.0.2",
        &fallback_env,
    );
    check(
        hw_fb.as_ref().map(|h| h.logical_cores.get()) == Some(1)
            && hw_fb.as_ref().map(|h| h.cpu_model.as_str()) == Some("aarch64-unknown-linux-gnu")
            && hw_fb.as_ref().map(|h| h.hyperfine_version.as_str()) == Some("hyperfine"),
        "ImageOS fallback populates defaults",
    )?;

    let blank_runner_env = ToolSearchEnv::from_raw_parts(
        None,
        None,
        vec![(String::from("RUNNER_OS"), String::from("   "))],
    );
    check(
        detect_ambient_hardware_metadata(
            BenchmarkHostPlatform::WindowsX86_64,
            "coblang 0.0.2",
            &blank_runner_env,
        )
        .is_none(),
        "blank RUNNER_OS rejected by RunnerHardwareMetadata::try_new",
    )
}

/// Exercises `resolve_binary_for_os` and `build_subprocess_env_for_os` across Windows `PATHEXT` and `PATH` states.
///
/// # Errors
///
/// Returns [`CoblangError`] if any Windows binary resolution or env assertion fails.
fn exercise_windows_resolve_and_env() -> Result<()> {
    use coblang_common::BenchmarkToolRole as Role;
    let vfs = InMemoryBenchmarkFs::default();
    vfs.add_executable("/sib/hyperfine.cmd");
    vfs.add_executable("/pdir/cobc.bat");
    let tenv = ToolSearchEnv {
        sibling_bin_dir: Some(PathBuf::from("/sib")),
        path_dirs: vec![PathBuf::from("/pdir")],
        ambient_env: vec![
            (String::from("Path"), String::from("C:\\Windows\\System32")),
            (String::from("SystemRoot"), String::from("C:\\Windows")),
            (String::from("LIB"), String::from("C:\\VC\\lib")),
        ],
    };
    let win = TargetOsFamily::Windows;
    check(
        tenv.resolve_binary_for_os(Role::Hyperfine, "hyperfine", None, &vfs, win)?
            == Path::new("/sib/hyperfine.cmd")
            && tenv.resolve_binary_for_os(Role::Cobc, "cobc", None, &vfs, win)?
                == Path::new("/pdir/cobc.bat")
            && tenv
                .resolve_binary_for_os(Role::Gcobol, "nope", None, &vfs, win)
                .is_err()
            && tenv.resolve_binary_for_os(
                Role::Hyperfine,
                "nope",
                Some(Path::new("/sib/hyperfine.cmd")),
                &vfs,
                win,
            )? == Path::new("/sib/hyperfine.cmd")
            && tenv
                .resolve_binary_for_os(
                    Role::Coblang,
                    "nope",
                    Some(Path::new("/missing.exe")),
                    &vfs,
                    win,
                )
                .is_err(),
        "resolve_binary_for_os Windows PATHEXT probing",
    )?;
    let dummy_args = sample_bench_args()?;
    let win_env = build_subprocess_env_for_os(
        &dummy_args,
        Path::new("C:/sdk/bin/coblang.exe"),
        &tenv,
        TargetOsFamily::Windows,
    );
    let no_path_tenv = ToolSearchEnv {
        sibling_bin_dir: None,
        path_dirs: Vec::new(),
        ambient_env: vec![
            (String::from("COBLANG_RT_LIB_DIR"), String::from("C:\\rt")),
            (String::from("SystemRoot"), String::from("C:\\Windows")),
        ],
    };
    let win_env_no_path = build_subprocess_env_for_os(
        &BenchmarkCliArgs {
            rt_lib_dir: None,
            ..dummy_args.clone()
        },
        Path::new("C:/sdk/bin/coblang.exe"),
        &no_path_tenv,
        TargetOsFamily::Windows,
    );
    let win_env_no_rt = build_subprocess_env_for_os(
        &BenchmarkCliArgs {
            rt_lib_dir: None,
            ..dummy_args.clone()
        },
        Path::new("coblang.exe"),
        &tenv,
        TargetOsFamily::Windows,
    );
    let posix_search = ToolSearchEnv {
        sibling_bin_dir: None,
        path_dirs: Vec::new(),
        ambient_env: vec![(String::from("PATH"), String::from("/usr/bin"))],
    };
    let posix_sub_env = build_subprocess_env_for_os(
        &dummy_args,
        Path::new("/sdk/bin/coblang"),
        &posix_search,
        TargetOsFamily::Linux,
    );
    check(
        win_env
            .iter()
            .any(|(k, v)| k == "PATH" && v.contains("C:\\Windows\\System32"))
            && win_env.iter().any(|(k, _)| k == "SystemRoot")
            && win_env.iter().any(|(k, _)| k == "LIB")
            && win_env_no_path.iter().any(|(k, _)| k == "PATH")
            && win_env_no_rt.iter().any(|(k, _)| k == "PATH")
            && posix_search.get_env_for_os("PATH", TargetOsFamily::Linux) == Some("/usr/bin")
            && posix_sub_env
                .iter()
                .any(|(k, v)| k == "PATH" && v == "/usr/bin"),
        "build_subprocess_env_for_os Windows PATH prepending and MSVC forwarding",
    )?;
    exercise_oracle_env_isolation_and_overrides()
}

/// Exercises `resolve_oracle_override_for_os`, `override_env_var`, and `build_oracle_subprocess_env_for_os`.
///
/// # Errors
///
/// Returns [`CoblangError`] if any oracle env isolation assertion fails.
fn exercise_oracle_env_isolation_and_overrides() -> Result<()> {
    check(
        GnuOracleKind::Cobc.override_env_var() == "COBC_BIN"
            && GnuOracleKind::Gcobol.override_env_var() == "GCOBOL_BIN",
        "override_env_var names",
    )?;

    let env_full = ToolSearchEnv {
        sibling_bin_dir: None,
        path_dirs: Vec::new(),
        ambient_env: vec![
            (String::from("COBC_BIN"), String::from(" C:/msys/cobc.exe ")),
            (String::from("GCOBOL_BIN"), String::from("   ")),
            (
                String::from("COBC_EXTRA_PATH"),
                String::from("C:\\msys\\bin"),
            ),
            (
                String::from("COB_CONFIG_DIR"),
                String::from("C:\\msys\\cfg"),
            ),
            (
                String::from("COB_LIBS"),
                String::from("-LC:/msys/lib -lcob"),
            ),
            (
                String::from("GCOBOL_EXTRA_PATH"),
                String::from("/opt/gcobol/bin"),
            ),
            (
                String::from("GCOBOL_LD_LIBRARY_PATH"),
                String::from("/opt/gcobol/lib64"),
            ),
        ],
    };
    check(
        env_full.resolve_oracle_override_for_os(
            "COBC_BIN",
            Some(Path::new("/cli/cobc")),
            TargetOsFamily::Windows,
        ) == Some(PathBuf::from("/cli/cobc"))
            && env_full.resolve_oracle_override_for_os("COBC_BIN", None, TargetOsFamily::Windows)
                == Some(PathBuf::from("C:/msys/cobc.exe"))
            && env_full
                .resolve_oracle_override_for_os("GCOBOL_BIN", None, TargetOsFamily::Linux)
                .is_none()
            && env_full
                .resolve_oracle_override_for_os("ABSENT", None, TargetOsFamily::Linux)
                .is_none(),
        "resolve_oracle_override_for_os branches",
    )?;
    exercise_oracle_subprocess_env_matrix(&env_full)
}

/// Exercises `build_oracle_subprocess_env_for_os` across Windows, Linux, populated, and bare environments.
///
/// # Arguments
///
/// * `env_full` - Populated [`ToolSearchEnv`] containing `COBC_*` and `GCOBOL_*` overrides.
///
/// # Errors
///
/// Returns [`CoblangError`] if any environment vector check fails.
fn exercise_oracle_subprocess_env_matrix(env_full: &ToolSearchEnv) -> Result<()> {
    let base_with_vars = vec![
        (String::from("PATH"), String::from("C:\\VC\\bin")),
        (String::from("LD_LIBRARY_PATH"), String::from("/usr/lib")),
    ];
    let cobc_win = build_oracle_subprocess_env_for_os(
        &base_with_vars,
        GnuOracleKind::Cobc,
        env_full,
        TargetOsFamily::Windows,
    );
    let cobc_empty = build_oracle_subprocess_env_for_os(
        &[],
        GnuOracleKind::Cobc,
        env_full,
        TargetOsFamily::Linux,
    );
    let gcob_linux = build_oracle_subprocess_env_for_os(
        &base_with_vars,
        GnuOracleKind::Gcobol,
        env_full,
        TargetOsFamily::Linux,
    );
    let gcob_empty = build_oracle_subprocess_env_for_os(
        &[],
        GnuOracleKind::Gcobol,
        env_full,
        TargetOsFamily::Windows,
    );
    let bare_env = ToolSearchEnv::from_raw_parts(None, None, Vec::new());
    let cobc_bare = build_oracle_subprocess_env_for_os(
        &[],
        GnuOracleKind::Cobc,
        &bare_env,
        TargetOsFamily::Linux,
    );
    let gcob_bare = build_oracle_subprocess_env_for_os(
        &[],
        GnuOracleKind::Gcobol,
        &bare_env,
        TargetOsFamily::Linux,
    );
    check(
        cobc_win
            .iter()
            .any(|(k, v)| k == "PATH" && v == "C:\\msys\\bin;C:\\VC\\bin")
            && cobc_win.iter().any(|(k, _)| k == "COB_CONFIG_DIR")
            && cobc_win.iter().any(|(k, _)| k == "COB_LIBS")
            && cobc_empty
                .iter()
                .any(|(k, v)| k == "PATH" && v == "C:\\msys\\bin")
            && gcob_linux
                .iter()
                .any(|(k, v)| k == "LD_LIBRARY_PATH" && v == "/opt/gcobol/lib64:/usr/lib")
            && gcob_empty
                .iter()
                .any(|(k, v)| k == "LD_LIBRARY_PATH" && v == "/opt/gcobol/lib64")
            && cobc_bare.is_empty()
            && gcob_bare.is_empty(),
        "build_oracle_subprocess_env_for_os isolation",
    )
}

/// Tests [`RunnerHardwareMetadata`], [`ReleaseTagName`], [`RequiredPlatformSet`], and `merge-reports` CLI parsing.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn merge_reports_domain_and_cli_cover_all_branches() -> Result<()> {
    let hw_a = RunnerHardwareMetadata::try_new("macOS 15", "Apple M3", 8, "20", "2.0.0")?;
    let hw_b = RunnerHardwareMetadata::try_new("Ubuntu 24.04", "ARM Neoverse", 4, "20", "2.0.0")?;
    assert_value_traits(&hw_a, &hw_b)?;
    check(
        RunnerHardwareMetadata::try_new("os", "cpu", 0, "20", "2.0").is_err()
            && RunnerHardwareMetadata::try_new("  ", "cpu", 2, "20", "2.0").is_err()
            && RunnerHardwareMetadata::try_new("os", "", 2, "20", "2.0").is_err()
            && RunnerHardwareMetadata::try_new("os", "cpu", 2, "", "2.0").is_err()
            && RunnerHardwareMetadata::try_new("os", "cpu", 2, "20", "").is_err(),
        "RunnerHardwareMetadata validation",
    )?;

    let tag_a = ReleaseTagName::new("v0.1.0")?;
    let tag_b = ReleaseTagName::new("v0.2.0-rc1")?;
    assert_value_traits(&tag_a, &tag_b)?;
    let mut tag_set = BTreeSet::new();
    tag_set.insert(tag_a.clone());
    check(
        tag_a.as_str() == "v0.1.0"
            && tag_set.contains(&tag_a)
            && ReleaseTagName::new("").is_err()
            && ReleaseTagName::new("v1 0").is_err()
            && ReleaseTagName::new("v1\x07").is_err(),
        "ReleaseTagName validation",
    )?;

    let empty_req = RequiredPlatformSet::empty();
    let five_req = RequiredPlatformSet::parse_csv("all-five")?;
    let csv_req = RequiredPlatformSet::parse_csv("macos-aarch64, linux-x86_64")?;
    assert_value_traits(&empty_req, &five_req)?;
    check(
        empty_req.is_empty()
            && !five_req.is_empty()
            && five_req.platforms().len() == 5
            && csv_req.platforms().len() == 2
            && RequiredPlatformSet::parse_csv("   ").is_err()
            && RequiredPlatformSet::parse_csv("macos-aarch64,nope").is_err(),
        "RequiredPlatformSet validation",
    )?;

    exercise_merge_reports_cli_parsing()
}

/// Exercises `parse_benchmark_cli` for `run-suite` and `merge-reports` subcommands.
///
/// # Errors
///
/// Returns [`CoblangError`] if any CLI parse assertion fails.
fn exercise_merge_reports_cli_parsing() -> Result<()> {
    let cwd = Path::new("/repo");
    let explicit_run = parse_benchmark_cli(&cli_vec(&["run-suite", "--warmup", "1"]), cwd)?;
    let merge_help = parse_benchmark_cli(&cli_vec(&["merge-reports", "--help"]), cwd)?;
    let merge_cmd = parse_benchmark_cli(
        &cli_vec(&[
            "merge-reports",
            "--report",
            "a.json",
            "--report",
            "/abs/b.json",
            "--require-platforms",
            "all-five",
            "--tag",
            "v1.0.0",
            "--release-markdown-out",
            "REL.md",
            "--step-summary-out",
            "/tmp/sum.md",
            "--combined-json-out",
            "matrix.json",
        ]),
        cwd,
    )?;
    assert_value_traits(&explicit_run, &merge_cmd)?;
    check(
        merge_help == BenchmarkCliCommand::Help,
        "merge-reports help",
    )?;
    if let BenchmarkCliCommand::MergeReports(margs) = &merge_cmd {
        let mut margs_b = (**margs).clone();
        margs_b.tag = ReleaseTagName::new("v2.0.0")?;
        assert_value_traits(&**margs, &margs_b)?;
    }

    for bad in [
        &["merge-reports"][..],
        &["merge-reports", "--unknown"],
        &["merge-reports", "--report"],
        &["merge-reports", "--report", ""],
        &["merge-reports", "--require-platforms", "bad"],
        &["merge-reports", "--tag", "bad tag"],
        &["merge-reports", "--release-markdown-out", ""],
        &["merge-reports", "--step-summary-out", ""],
        &["merge-reports", "--combined-json-out", ""],
    ] {
        check(
            parse_benchmark_cli(&cli_vec(bad), cwd).is_err(),
            "invalid merge-reports flags rejected",
        )?;
    }
    Ok(())
}

/// Builds a synthetic [`BenchmarkSuiteReport`] for `platform` and `stems`.
///
/// # Arguments
///
/// * `platform` - Target [`BenchmarkHostPlatform`].
/// * `hardware` - Optional [`RunnerHardwareMetadata`].
/// * `stems` - Workload stem strings.
/// * `custom_unavail` - Optional custom unavailability string for `gcobol`.
///
/// # Errors
///
/// Returns [`CoblangError`] if workload stem construction fails.
fn make_synthetic_report(
    platform: BenchmarkHostPlatform,
    hardware: Option<RunnerHardwareMetadata>,
    stems: &[&str],
    custom_unavail: Option<&str>,
) -> Result<BenchmarkSuiteReport> {
    let sample = SampleStats {
        median: Microseconds::from_raw(50_000),
        stddev: Microseconds::from_raw(1_000),
        peak_rss: ByteSize::from_raw(3_145_728),
    };
    let metrics = CompilerModeMetrics {
        compile: sample,
        execution: sample,
        binary_size: ByteSize::from_raw(51_200),
    };
    let mut rows = Vec::with_capacity(stems.len());
    for raw in stems {
        let gcobol = custom_unavail.map_or(OracleSlotState::Measured(metrics), |reason| {
            OracleSlotState::Unavailable {
                reason: reason.to_owned(),
            }
        });
        rows.push(BenchmarkWorkloadRow {
            stem: WorkloadStem::new(raw)?,
            cobc: OracleSlotState::Measured(metrics),
            gcobol,
            coblang_o2: metrics,
            coblang_o3: metrics,
            wasm: None,
        });
    }
    let meta = BenchmarkTableMeta {
        platform,
        coblang_version: "coblang 0.0.2",
        cobc_header: "cobc 3.2.0",
        gcobol_header: "gcobol 16.0",
    };
    let rendered_table = render_benchmark_table_with_meta(&rows, &meta);
    Ok(BenchmarkSuiteReport {
        platform,
        hardware,
        coblang_version: String::from("coblang 0.0.2"),
        cobc_header: String::from("cobc 3.2.0"),
        gcobol_header: String::from("gcobol 16.0"),
        rows,
        rendered_table,
    })
}

/// Tests lossless JSON round-trip, schema error paths, 5-platform alignment, and `execute_merge_reports`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn report_io_roundtrip_schema_and_merge_cover_all_branches() -> Result<()> {
    let hw = RunnerHardwareMetadata::try_new("Ubuntu 24.04", "AMD EPYC", 4, "20", "2.0.0")?;
    let rep_full = make_synthetic_report(
        BenchmarkHostPlatform::LinuxX86_64,
        Some(hw),
        &["bench_01", "bench_02"],
        None,
    )?;
    let rep_custom_unavail = make_synthetic_report(
        BenchmarkHostPlatform::WindowsX86_64,
        None,
        &["bench_01", "bench_02"],
        Some("Linux ELF upstream"),
    )?;
    let rep_null_unavail = make_synthetic_report(
        BenchmarkHostPlatform::MacOsAarch64,
        None,
        &["bench_01", "bench_02"],
        Some("not installed"),
    )?;
    let rep_empty = make_synthetic_report(BenchmarkHostPlatform::Other, None, &[], None)?;

    for rep in [
        &rep_full,
        &rep_custom_unavail,
        &rep_null_unavail,
        &rep_empty,
    ] {
        let json = render_benchmark_json(rep);
        let parsed = parse_benchmark_report_json("rt.json", &json)?;
        check(
            &parsed == rep,
            "lossless BenchmarkSuiteReport JSON roundtrip",
        )?;
    }

    exercise_report_json_schema_errors()?;
    exercise_alignment_and_merge_execution()
}

/// Exercises every `CoblangError::BenchmarkReportSchema` rejection branch in `parse_benchmark_report_json`.
///
/// # Errors
///
/// Returns [`CoblangError`] if a malformed JSON input unexpectedly succeeds.
fn exercise_report_json_schema_errors() -> Result<()> {
    let valid_metrics = "{\"compile_median_us\":1,\"compile_stddev_us\":1,\"compile_peak_rss_bytes\":1,\"run_median_us\":1,\"run_stddev_us\":1,\"run_peak_rss_bytes\":1,\"binary_bytes\":1}";
    let cases = [
        "{bad",
        "[]",
        "{}",
        "{\"platform_slug\":1}",
        "{\"platform_slug\":\"nope\"}",
        "{\"platform_slug\":\"linux-x86_64\",\"hardware\":true}",
        "{\"platform_slug\":\"linux-x86_64\",\"hardware\":{}}",
        "{\"platform_slug\":\"linux-x86_64\",\"hardware\":{\"os_version\":\"x\",\"cpu_model\":\"c\",\"logical_cores\":\"bad\"}}",
        "{\"platform_slug\":\"linux-x86_64\",\"hardware\":{\"os_version\":\"x\",\"cpu_model\":\"c\",\"logical_cores\":-1}}",
        "{\"platform_slug\":\"linux-x86_64\",\"hardware\":{\"os_version\":\"x\",\"cpu_model\":\"c\",\"logical_cores\":5000000000}}",
        "{\"platform_slug\":\"linux-x86_64\",\"hardware\":{\"os_version\":\"x\",\"cpu_model\":\"c\",\"logical_cores\":0,\"llvm_version\":\"20\",\"hyperfine_version\":\"2.0\"}}",
        "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":true}",
        "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[1]}",
        "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{\"workload\":\"bad stem\"}]}",
        "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{\"workload\":\"b1\"}]}",
        "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{\"workload\":\"b1\",\"cobc\":true}]}",
        "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{\"workload\":\"b1\",\"cobc\":{\"unavailable_reason\":1}}]}",
        "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{\"workload\":\"b1\",\"cobc\":null,\"gcobol\":null}]}",
        "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{\"workload\":\"b1\",\"cobc\":null,\"gcobol\":null,\"coblang_o2\":1,\"coblang_o3\":1}]}",
        "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{\"workload\":\"b1\",\"cobc\":null,\"gcobol\":null,\"coblang_o2\":{}}]}",
    ];
    for bad in cases {
        check(
            matches!(
                parse_benchmark_report_json("bad.json", bad),
                Err(CoblangError::BenchmarkReportSchema { .. })
            ),
            "malformed report json rejected",
        )?;
    }

    for miss_metric in [
        "compile_median_us",
        "compile_stddev_us",
        "compile_peak_rss_bytes",
        "run_median_us",
        "run_stddev_us",
        "run_peak_rss_bytes",
        "binary_bytes",
    ] {
        let broken = valid_metrics.replace(&format!("\"{miss_metric}\":1"), "\"x\":1");
        let doc = format!(
            "{{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{{\"workload\":\"b1\",\"cobc\":null,\"gcobol\":null,\"coblang_o2\":{broken},\"coblang_o3\":{valid_metrics}}}]}}"
        );
        check(
            parse_benchmark_report_json("m.json", &doc).is_err(),
            "missing metric field rejected",
        )?;
    }
    for miss_hw in ["cpu_model", "llvm_version", "hyperfine_version"] {
        let hw_ok = "{\"os_version\":\"u\",\"cpu_model\":\"c\",\"logical_cores\":2,\"llvm_version\":\"20\",\"hyperfine_version\":\"2.0\"}";
        let broken_hw = hw_ok.replace(&format!("\"{miss_hw}\":"), "\"other\":");
        let doc = format!(
            "{{\"platform_slug\":\"linux-x86_64\",\"hardware\":{broken_hw},\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[]}}"
        );
        check(
            parse_benchmark_report_json("hw.json", &doc).is_err(),
            "missing hardware field rejected",
        )?;
    }
    for miss_root in ["coblang_version", "cobc_header", "gcobol_header"] {
        let base = "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[]}";
        let broken = base.replace(&format!("\"{miss_root}\":"), "\"other\":");
        check(
            parse_benchmark_report_json("r.json", &broken).is_err(),
            "missing root string field rejected",
        )?;
    }
    Ok(())
}

/// Exercises `validate_aligned_platform_reports`, `execute_merge_reports`, and `run_bench_cli` `merge-reports`.
///
/// # Errors
///
/// Returns [`CoblangError`] if any alignment or merge test fails.
fn exercise_alignment_and_merge_execution() -> Result<()> {
    check(
        matches!(
            validate_aligned_platform_reports(&[], &RequiredPlatformSet::empty()),
            Err(CoblangError::BenchmarkMatrixIncomplete { .. })
        ),
        "empty report list rejected",
    )?;

    let mut five_reports = Vec::new();
    for plat in BenchmarkHostPlatform::FIVE_CI_TARGETS.into_iter().rev() {
        five_reports.push(make_synthetic_report(
            plat,
            None,
            &["bench_01", "bench_02"],
            None,
        )?);
    }

    let sample_one = make_synthetic_report(
        BenchmarkHostPlatform::MacOsAarch64,
        None,
        &["bench_01", "bench_02"],
        None,
    )?;
    let dup = vec![sample_one.clone(), sample_one.clone()];
    check(
        matches!(
            validate_aligned_platform_reports(&dup, &RequiredPlatformSet::empty()),
            Err(CoblangError::BenchmarkMatrixIncomplete { .. })
        ),
        "duplicate platform rejected",
    )?;
    check(
        matches!(
            validate_aligned_platform_reports(
                five_reports.get(..2).unwrap_or(&[]),
                &RequiredPlatformSet::five_ci_targets()
            ),
            Err(CoblangError::BenchmarkMatrixIncomplete { .. })
        ),
        "missing required platform rejected",
    )?;

    let mismatch_rep = make_synthetic_report(
        BenchmarkHostPlatform::LinuxAarch64,
        None,
        &["bench_01"],
        None,
    )?;
    check(
        matches!(
            validate_aligned_platform_reports(
                &[sample_one, mismatch_rep],
                &RequiredPlatformSet::empty()
            ),
            Err(CoblangError::BenchmarkWorkloadSetMismatch { .. })
        ),
        "workload set mismatch rejected",
    )?;

    let aligned =
        validate_aligned_platform_reports(&five_reports, &RequiredPlatformSet::five_ci_targets())?;
    check(
        aligned.first().map(|r| r.platform) == Some(BenchmarkHostPlatform::MacOsAarch64)
            && aligned.last().map(|r| r.platform) == Some(BenchmarkHostPlatform::LinuxAarch64),
        "canonical 5-platform ordering",
    )?;

    exercise_merge_vfs_and_cli(&aligned)
}

/// Exercises `execute_merge_reports` VFS output files, write faults, and `run_bench_cli` exit codes.
///
/// # Arguments
///
/// * `aligned` - Canonical 5-platform report slice.
///
/// # Errors
///
/// Returns [`CoblangError`] if any merge VFS or CLI check fails.
fn exercise_merge_vfs_and_cli(aligned: &[BenchmarkSuiteReport]) -> Result<()> {
    let vfs = InMemoryBenchmarkFs::new();
    let mut report_paths = Vec::new();
    for rep in aligned {
        let p = PathBuf::from(format!("/in/{}.json", rep.platform.slug()));
        vfs.put_file(&p, render_benchmark_json(rep).as_bytes());
        report_paths.push(p);
    }

    let tag = ReleaseTagName::new("v0.1.0")?;
    let minimal_args = MergeReportsCliArgs {
        report_paths: report_paths.clone(),
        required_platforms: RequiredPlatformSet::five_ci_targets(),
        tag: tag.clone(),
        release_markdown_out: None,
        step_summary_out: None,
        combined_json_out: None,
    };
    let out_min: MergedBenchmarkOutput = execute_merge_reports(&minimal_args, &vfs)?;

    let full_args = MergeReportsCliArgs {
        report_paths,
        required_platforms: RequiredPlatformSet::five_ci_targets(),
        tag: ReleaseTagName::new("v0.2.0")?,
        release_markdown_out: Some(PathBuf::from("/out/REL.md")),
        step_summary_out: Some(PathBuf::from("/out/SUM.md")),
        combined_json_out: Some(PathBuf::from("/out/MATRIX.json")),
    };
    let out_full = execute_merge_reports(&full_args, &vfs)?;
    assert_value_traits(&out_min, &out_full)?;

    let matrix_raw = vfs.read_to_string(Path::new("/out/MATRIX.json"))?;
    let _parsed_matrix = coblang_xml_json::parse_json_document(&matrix_raw)?;
    let empty_matrix = render_combined_matrix_json(&tag, &[]);
    let _parsed_empty_matrix = coblang_xml_json::parse_json_document(&empty_matrix)?;
    let empty_sec = render_release_benchmark_section(&tag, &[]);
    check(
        out_full
            .release_markdown
            .contains("## Multi-Platform Compiler & Runtime Benchmarks (`v0.2.0`)")
            && out_full.release_markdown.contains("<details>")
            && empty_sec.contains("### Cross-Platform Executive Summary"),
        "release benchmark section contents",
    )?;

    for fault_path in [
        "/in/macos-aarch64.json",
        "/out/REL.md",
        "/out/SUM.md",
        "/out/MATRIX.json",
    ] {
        let ffs = InMemoryBenchmarkFs::new();
        for rep in aligned {
            let p = PathBuf::from(format!("/in/{}.json", rep.platform.slug()));
            ffs.put_file(&p, render_benchmark_json(rep).as_bytes());
        }
        ffs.inject_fault(Path::new(fault_path));
        check(
            execute_merge_reports(&full_args, &ffs).is_err(),
            "execute_merge_reports I/O fault",
        )?;
    }

    let env = ToolSearchEnv::from_raw_parts(None, None, Vec::new());
    let runner = RecordedProcessRunner::new();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let ok_code = run_bench_cli(
        &cli_vec(&[
            "merge-reports",
            "--report",
            "/in/macos-aarch64.json",
            "--tag",
            "v0.1.0",
        ]),
        Path::new("/"),
        &env,
        &vfs,
        &runner,
        &mut stdout,
        &mut stderr,
    );
    let err_code = run_bench_cli(
        &cli_vec(&["merge-reports", "--report", "/missing.json"]),
        Path::new("/"),
        &env,
        &vfs,
        &runner,
        &mut stdout,
        &mut stderr,
    );
    check(
        ok_code == 0 && err_code == 1,
        "run_bench_cli merge-reports exit codes",
    )
}

/// Audits all `.cob` files in `benchmarks/suite/` for clean-room SPDX headers and GCC `gcobol` (`<= 37`-digit) portability.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn benchmark_suite_dialect_portability_audit() -> Result<()> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let suite_dir = manifest_dir.join("../../benchmarks/suite");
    let fs = StdBenchmarkFs;
    let files = fs.list_cob_files_sorted(&suite_dir)?;
    check(files.len() == 12, "benchmarks/suite contains 12 workloads")?;

    for path in &files {
        let src = fs.read_to_string(path)?;
        check(
            src.contains("SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception")
                && src.contains("IDENTIFICATION DIVISION.")
                && src.contains("PROGRAM-ID.")
                && src.contains("STOP RUN.")
                && !src.contains("9(38)")
                && !src.contains("S9(30)V9(8)"),
            "workload clean-room header and <= 37-digit gcobol compatibility",
        )?;
    }
    Ok(())
}

/// Tests `gzip_size.rs` CRC-32, empty/byte-aligned bit flushing, high literals, and LZ77 distance/length buckets.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn gzip_size_compressor_and_crc32_cover_all_branches() -> Result<()> {
    check(
        compute_gzip_crc32(b"123456789") == 0xCBF4_3926,
        "IEEE 802.3 CRC-32 check value",
    )?;
    let empty_gz = gzip_compress_bytes(b"");
    check(
        empty_gz.get(..3) == Some(&[0x1F, 0x8B, 0x08][..]) && empty_gz.len() >= 18,
        "empty gzip header and non-zero bit_len flush",
    )?;

    // 3 block-header bits + 6 * 9-bit high literals (>= 144) + 7 EOB bits = 64 bits -> `bit_len == 0` in `finish_gzip`!
    let aligned_high = [0x90_u8, 0x91, 0x92, 0x93, 0x94, 0x95];
    let aligned_gz = gzip_compress_bytes(&aligned_high);
    check(
        aligned_gz.len() == 10 + 8 + 8,
        "exact 64-bit DEFLATE payload with bit_len == 0",
    )?;

    let mut payload = Vec::with_capacity(68_000);
    payload.extend_from_slice(b"DIST_FAR_");
    payload.extend(core::iter::repeat_n(0_u8, 33_000)); // zeroes only touch slot 0, preserving `head[slot("DIS")] == 0`
    payload.extend_from_slice(b"DIST_FAR_"); // same trigram at exact distance 33_009 > 32_768 (`dist <= 32_768` -> false!)
    payload.extend_from_slice(b"ABC1_ABC2_"); // 3-byte match (`mlen < 4`)
    payload.extend_from_slice(b"QUAD_1_QUAD_2_"); // 4-byte match (`extra_bits == 0` -> `write_lsb(_, 0)`)
    let pat200 = [b'X'; 200];
    payload.extend_from_slice(&pat200);
    payload.push(b'!');
    payload.extend_from_slice(&pat200); // 200-byte match (`sym >= 280` + `extra_bits == 5`)
    payload.push(b'?');
    payload.extend(core::iter::repeat_n(b'Z', 600)); // 258-byte max match cap
    for idx in 0_u32..32_900_u32 {
        let [b0, b1, ..] = idx.to_le_bytes();
        payload.push(b0.wrapping_add(1));
        payload.push(b1 ^ 0x5A);
        if payload.len() >= 33_500 {
            break;
        }
    }
    payload.extend_from_slice(b"DIST_FAR_"); // same trigram at distance > 32_768
    payload.extend_from_slice(b"TAIL_MATCH_TAIL_MATCH"); // 10-byte match right at EOF (`sub` hits `trigram_hash_slot == None`)
    let sz = measure_gzip_compressed_size(&payload);
    check(
        sz.as_u64() > 20 && sz.as_u64() < u64::try_from(payload.len()).unwrap_or(u64::MAX),
        "LZ77 gzip compression shrinks repetitive buffer",
    )
}

/// Builds a synthetic [`WasmWorkloadMetrics`] value with customizable `-O2`/`-O3` medians and `-Oz` size.
///
/// # Arguments
///
/// * `o2_us` - WASM `-O2` JIT median execution duration in microseconds.
/// * `o3_jit_us` - WASM `-O3` JIT median execution duration in microseconds.
/// * `o3_aot_us` - WASM `-O3` `.cwasm` AOT median execution duration in microseconds.
/// * `oz_bytes` - WASM `-Oz` raw `.wasm` byte size.
fn sample_wasm_metrics(
    o2_us: u64,
    o3_jit_us: u64,
    o3_aot_us: u64,
    oz_bytes: u64,
) -> WasmWorkloadMetrics {
    let mk_stats = |med: u64| SampleStats {
        median: Microseconds::from_raw(med),
        stddev: Microseconds::from_raw(500),
        peak_rss: ByteSize::from_raw(2_097_152),
    };
    WasmWorkloadMetrics {
        o2_jit: CompilerModeMetrics {
            compile: mk_stats(30_000),
            execution: mk_stats(o2_us),
            binary_size: ByteSize::from_raw(90_000),
        },
        o3_jit: CompilerModeMetrics {
            compile: mk_stats(40_000),
            execution: mk_stats(o3_jit_us),
            binary_size: ByteSize::from_raw(75_000),
        },
        o3_aot_execution: mk_stats(o3_aot_us),
        cwasm_aot_bytes: ByteSize::from_raw(140_000),
        oz_raw_bytes: ByteSize::from_raw(oz_bytes),
        oz_gzip_bytes: ByteSize::from_raw(oz_bytes / 2),
    }
}

/// Tests `Wasm32Wasip1` domain methods, `all-six`, WASM CLI flags, Markdown sub-table, and JSON schema branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn wasm_domain_cli_and_report_io_cover_all_branches() -> Result<()> {
    check(
        ByteSize::parse_positive_str("4096", "--max-wasm-oz-bytes")?.as_u64() == 4096
            && ByteSize::parse_positive_str("nope", "--max-wasm-oz-bytes").is_err()
            && ByteSize::parse_positive_str("0", "--max-wasm-oz-bytes").is_err(),
        "ByteSize::parse_positive_str branches",
    )?;
    let wp = BenchmarkHostPlatform::Wasm32Wasip1;
    check(
        BenchmarkHostPlatform::detect("wasi", "wasm32") == wp
            && BenchmarkHostPlatform::detect("wasm", "wasm32") == wp
            && BenchmarkHostPlatform::detect("wasi", "x86_64") == BenchmarkHostPlatform::Other
            && wp.slug() == "wasm32-wasip1"
            && wp.display_name() == "WebAssembly (WASI / Wasmtime)"
            && wp.target_triple() == "wasm32-wasip1"
            && BenchmarkHostPlatform::parse_token("wasm32-wasip1")? == wp
            && RequiredPlatformSet::parse_csv("all-six")? == RequiredPlatformSet::six_ci_targets()
            && RequiredPlatformSet::six_ci_targets().platforms().len() == 6,
        "Wasm32Wasip1 platform & all-six branches",
    )?;

    let cwd = Path::new("/repo");
    let parsed = parse_benchmark_cli(
        &cli_vec(&[
            "--wasm-mode",
            "required",
            "--wasmtime-bin",
            "bin/wasmtime",
            "--platform",
            "wasm32-wasip1",
            "--require-wasm-o3-not-slower-than-o2-pct",
            "5.0",
            "--max-wasm-oz-bytes",
            "524288",
        ]),
        cwd,
    )?;
    check(
        matches!(parsed, BenchmarkCliCommand::Execute(_)),
        "WASM CLI flags parse",
    )?;
    for bad in [
        &["--wasm-mode", "bogus"][..],
        &["--wasmtime-bin", ""],
        &["--require-wasm-o3-not-slower-than-o2-pct", "-1.0"],
        &["--max-wasm-oz-bytes", "0"],
        &["--max-wasm-oz-bytes", "abc"],
    ] {
        check(
            parse_benchmark_cli(&cli_vec(bad), cwd).is_err(),
            "bad WASM CLI rejected",
        )?;
    }

    let mut rep = make_synthetic_report(wp, None, &["bench_01", "bench_02"], None)?;
    if let Some(first_row) = rep.rows.first_mut() {
        first_row.wasm = Some(sample_wasm_metrics(20_000, 15_000, 10_000, 48_000));
    }
    let meta = BenchmarkTableMeta {
        platform: wp,
        coblang_version: &rep.coblang_version,
        cobc_header: &rep.cobc_header,
        gcobol_header: &rep.gcobol_header,
    };
    rep.rendered_table = render_benchmark_table_with_meta(&rep.rows, &meta);
    check(
        rep.rendered_table.contains("Cranelift AOT (`.cwasm`)"),
        "WASM sub-table rendered",
    )?;
    let json = render_benchmark_json(&rep);
    let roundtrip = parse_benchmark_report_json("wasm_rt.json", &json)?;
    check(
        roundtrip == rep,
        "lossless WASM BenchmarkSuiteReport roundtrip",
    )?;

    exercise_wasm_report_json_schema_errors()
}

/// Exercises `"wasm"` JSON deserialization `null` and schema error branches in `report_io.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if `parse_benchmark_report_json` or a downstream fallible operation fails.
fn exercise_wasm_report_json_schema_errors() -> Result<()> {
    let vm = "{\"compile_median_us\":1,\"compile_stddev_us\":1,\"compile_peak_rss_bytes\":1,\"run_median_us\":1,\"run_stddev_us\":1,\"run_peak_rss_bytes\":1,\"binary_bytes\":1}";
    let null_doc = format!(
        "{{\"platform_slug\":\"wasm32-wasip1\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{{\"workload\":\"b1\",\"cobc\":null,\"gcobol\":null,\"coblang_o2\":{vm},\"coblang_o3\":{vm},\"wasm\":null}}]}}"
    );
    let parsed_null = parse_benchmark_report_json("null_w.json", &null_doc)?;
    check(
        parsed_null.rows.first().is_some_and(|r| r.wasm.is_none()),
        "explicit wasm:null deserializes to None",
    )?;

    let full_wasm = format!(
        "{{\"o2_jit\":{vm},\"o3_jit\":{vm},\"o3_aot_median_us\":1,\"o3_aot_stddev_us\":1,\"o3_aot_peak_rss_bytes\":1,\"cwasm_bytes\":1,\"oz_raw_bytes\":1,\"oz_gzip_bytes\":1}}"
    );
    for bad_wasm in [
        String::from("true"),
        String::from("{}"),
        format!("{{\"o2_jit\":{vm}}}"),
        format!("{{\"o2_jit\":1,\"o3_jit\":{vm}}}"),
        format!("{{\"o2_jit\":{vm},\"o3_jit\":1}}"),
    ] {
        let doc = format!(
            "{{\"platform_slug\":\"wasm32-wasip1\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{{\"workload\":\"b1\",\"cobc\":null,\"gcobol\":null,\"coblang_o2\":{vm},\"coblang_o3\":{vm},\"wasm\":{bad_wasm}}}]}}"
        );
        check(
            parse_benchmark_report_json("bw.json", &doc).is_err(),
            "bad wasm object rejected",
        )?;
    }
    for miss_key in [
        "o3_aot_median_us",
        "o3_aot_stddev_us",
        "o3_aot_peak_rss_bytes",
        "cwasm_bytes",
        "oz_raw_bytes",
        "oz_gzip_bytes",
    ] {
        let broken = full_wasm.replace(&format!("\"{miss_key}\":1"), "\"other\":1");
        let doc = format!(
            "{{\"platform_slug\":\"wasm32-wasip1\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{{\"workload\":\"b1\",\"cobc\":null,\"gcobol\":null,\"coblang_o2\":{vm},\"coblang_o3\":{vm},\"wasm\":{broken}}}]}}"
        );
        check(
            parse_benchmark_report_json("mw.json", &doc).is_err(),
            "missing wasm u64 rejected",
        )?;
    }
    Ok(())
}

/// Tests `effective_wasm_mode`, `build_wasmtime_bench_run_args`, and `resolve_wasm_toolchain` missing/inactive branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn wasm_toolchain_resolution_missing_and_inactive_branches() -> Result<()> {
    let BenchmarkCliCommand::Execute(mut base_args) = parse_benchmark_cli(
        &cli_vec(&["--update-mode", "print-only"]),
        Path::new("/repo"),
    )?
    else {
        return check(false, "expected Execute");
    };
    base_args.wasm_mode = CompilerAvailabilityMode::AutoDetect;
    check(
        effective_wasm_mode(&base_args, BenchmarkHostPlatform::Wasm32Wasip1)
            == CompilerAvailabilityMode::Required
            && effective_wasm_mode(&base_args, BenchmarkHostPlatform::LinuxX86_64)
                == CompilerAvailabilityMode::AutoDetect,
        "effective_wasm_mode auto promotion",
    )?;
    base_args.wasm_mode = CompilerAvailabilityMode::Disabled;
    check(
        effective_wasm_mode(&base_args, BenchmarkHostPlatform::Wasm32Wasip1)
            == CompilerAvailabilityMode::Disabled,
        "effective_wasm_mode respects Disabled",
    )?;
    check(
        !build_wasmtime_bench_run_args("a.wasm", false)
            .contains(&String::from("--allow-precompiled"))
            && build_wasmtime_bench_run_args("a.cwasm", true)
                .contains(&String::from("--allow-precompiled")),
        "build_wasmtime_bench_run_args precompiled flag",
    )?;

    let vfs = InMemoryBenchmarkFs::new();
    let runner = RecordedProcessRunner::new();
    let empty_env = ToolSearchEnv::from_raw_parts(None, Some(OsStr::new("/bin")), Vec::new());

    check(
        resolve_wasm_toolchain(
            &base_args,
            BenchmarkHostPlatform::LinuxX86_64,
            &[],
            &empty_env,
            &vfs,
            &runner,
        )? == ResolvedWasmToolchain::Inactive,
        "Disabled -> Inactive",
    )?;
    base_args.wasm_mode = CompilerAvailabilityMode::AutoDetect;
    check(
        resolve_wasm_toolchain(
            &base_args,
            BenchmarkHostPlatform::LinuxX86_64,
            &[],
            &empty_env,
            &vfs,
            &runner,
        )? == ResolvedWasmToolchain::Inactive,
        "AutoDetect missing -> Inactive",
    )?;
    base_args.wasm_mode = CompilerAvailabilityMode::Required;
    check(
        resolve_wasm_toolchain(
            &base_args,
            BenchmarkHostPlatform::LinuxX86_64,
            &[],
            &empty_env,
            &vfs,
            &runner,
        )
        .is_err(),
        "Required missing -> Err",
    )?;
    base_args.wasm_mode = CompilerAvailabilityMode::AutoDetect;
    base_args.wasmtime_bin = Some(PathBuf::from("/bin/missing_wt"));
    check(
        resolve_wasm_toolchain(
            &base_args,
            BenchmarkHostPlatform::LinuxX86_64,
            &[],
            &empty_env,
            &vfs,
            &runner,
        )
        .is_err(),
        "AutoDetect explicit missing -> Err",
    )
}

/// Tests `resolve_wasm_toolchain` version-calibration & `wasm-opt` probe branches plus `verify_regression_ratchets` WASM ceilings.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn wasm_toolchain_calibration_and_ratchets_cover_all_branches() -> Result<()> {
    let BenchmarkCliCommand::Execute(mut base_args) = parse_benchmark_cli(
        &cli_vec(&["--update-mode", "print-only"]),
        Path::new("/repo"),
    )?
    else {
        return check(false, "expected Execute");
    };
    base_args.wasm_mode = CompilerAvailabilityMode::AutoDetect;
    let vfs = InMemoryBenchmarkFs::new();
    let runner = RecordedProcessRunner::new();
    let empty_env = ToolSearchEnv::from_raw_parts(None, Some(OsStr::new("/bin")), Vec::new());

    vfs.add_executable("/bin/wasmtime");
    vfs.add_executable("/bin/wasmtime.exe");
    base_args.wasmtime_bin = Some(PathBuf::from("/bin/wasmtime"));
    runner.push_raw(Ok(BenchCommandOutput {
        exit_code: Some(1),
        stdout: Vec::new(),
        stderr: b"err".to_vec(),
        timeout_state: ProcessTimeoutState::CompletedWithinLimit,
    }));
    check(
        resolve_wasm_toolchain(
            &base_args,
            BenchmarkHostPlatform::LinuxX86_64,
            &[],
            &empty_env,
            &vfs,
            &runner,
        )
        .is_err(),
        "wasmtime --version exit 1 -> Err",
    )?;
    runner.push_ok(b"   \n");
    check(
        resolve_wasm_toolchain(
            &base_args,
            BenchmarkHostPlatform::LinuxX86_64,
            &[],
            &empty_env,
            &vfs,
            &runner,
        )
        .is_err(),
        "wasmtime --version empty -> Err",
    )?;
    base_args.wasmtime_bin = None;
    runner.push_ok(b"wasmtime 29.0.1\n");
    let act_no_opt = resolve_wasm_toolchain(
        &base_args,
        BenchmarkHostPlatform::LinuxX86_64,
        &[],
        &empty_env,
        &vfs,
        &runner,
    )?;
    check(
        matches!(
            act_no_opt,
            ResolvedWasmToolchain::Active {
                has_wasm_opt: false,
                ..
            }
        ),
        "Active without wasm-opt",
    )?;
    vfs.add_executable("/bin/wasm-opt");
    vfs.add_executable("/bin/wasm-opt.exe");
    runner.push_ok(b"wasmtime 29.0.1\n");
    let act_opt = resolve_wasm_toolchain(
        &base_args,
        BenchmarkHostPlatform::LinuxX86_64,
        &[],
        &empty_env,
        &vfs,
        &runner,
    )?;
    check(
        matches!(
            act_opt,
            ResolvedWasmToolchain::Active {
                has_wasm_opt: true,
                ..
            }
        ),
        "Active with wasm-opt",
    )?;

    exercise_wasm_ratchet_branches(&base_args)
}

/// Exercises all branches in `verify_wasm_regression_ratchets`.
///
/// # Arguments
///
/// * `template` - Base [`BenchmarkCliArgs`] cloned for ratchet configurations.
///
/// # Errors
///
/// Returns `CoblangError` if `make_synthetic_report`, `try_new` or a downstream fallible operation fails.
fn exercise_wasm_ratchet_branches(template: &BenchmarkCliArgs) -> Result<()> {
    let mut rep = make_synthetic_report(
        BenchmarkHostPlatform::LinuxX86_64,
        None,
        &["bench_01", "bench_02"],
        None,
    )?;
    if let Some(r0) = rep.rows.first_mut() {
        r0.wasm = Some(sample_wasm_metrics(20_000, 18_000, 15_000, 50_000));
    }
    let mut args = template.clone();
    args.wasm_o3_vs_o2_tolerance = Some(O3SlowdownTolerancePct::try_new(5.0)?);
    args.max_wasm_oz_bytes = Some(ByteSize::from_raw(60_000));
    verify_regression_ratchets(&args, &rep.rows)?;

    args.max_wasm_oz_bytes = Some(ByteSize::from_raw(40_000));
    check(
        verify_regression_ratchets(&args, &rep.rows).is_err(),
        "wasm-oz-bytes ceiling violation",
    )?;
    args.max_wasm_oz_bytes = None;

    if let Some(r0) = rep.rows.first_mut() {
        r0.wasm = Some(sample_wasm_metrics(20_000, 25_000, 15_000, 50_000));
    }
    check(
        verify_regression_ratchets(&args, &rep.rows).is_err(),
        "wasm-o3-jit-vs-o2 violation",
    )?;

    if let Some(r0) = rep.rows.first_mut() {
        r0.wasm = Some(sample_wasm_metrics(20_000, 18_000, 25_000, 50_000));
    }
    check(
        verify_regression_ratchets(&args, &rep.rows).is_err(),
        "wasm-o3-aot-vs-o2 violation",
    )
}

/// Seeds virtual `.wasm`, `.cwasm`, and `hyperfine` JSON artifacts under `work_stem_dir` for one WASM workload.
///
/// # Arguments
///
/// * `vfs` - Virtual filesystem to populate.
/// * `work_stem_dir` - Per-workload scratch directory (e.g. `"/work/w1"`).
fn seed_wasm_workload_vfs(vfs: &InMemoryBenchmarkFs, work_stem_dir: &Path) {
    let o2 = work_stem_dir.join("slot_wasm_o2");
    let o3 = work_stem_dir.join("slot_wasm_o3");
    let oz = work_stem_dir.join("slot_wasm_oz");
    vfs.put_file(
        &o2.join("coblang_wasm_o2.wasm"),
        b"\0asm\x01\x00\x00\x00O2PAYLOAD",
    );
    vfs.put_file(&o2.join("compile_wasm_o2.json"), SAMPLE_HF_V2_JSON);
    vfs.put_file(&o2.join("run_wasm_o2_jit.json"), SAMPLE_HF_V2_JSON);
    vfs.put_file(&o3.join("coblang_wasm_o3.wasm"), b"\0asm\x01\x00\x00\x00O3");
    vfs.put_file(&o3.join("coblang_wasm_o3.cwasm"), b"CRANELIFT_CWASM");
    vfs.put_file(&o3.join("compile_wasm_o3.json"), SAMPLE_HF_V2_JSON);
    vfs.put_file(&o3.join("run_wasm_o3_jit.json"), SAMPLE_HF_V2_JSON);
    vfs.put_file(&o3.join("run_wasm_o3_aot.json"), SAMPLE_HF_V2_JSON);
    vfs.put_file(&oz.join("coblang_wasm_oz.wasm"), b"\0asm\x01\x00\x00\x00OZ");
}

/// Exercises the 4 `stdout` parity mismatch error branches inside [`measure_wasm_workload`].
///
/// # Arguments
///
/// * `args` - Base [`BenchmarkCliArgs`] configuration.
/// * `vfs` - Pre-seeded [`InMemoryBenchmarkFs`].
/// * `runner` - Mock [`RecordedProcessRunner`].
///
/// # Errors
///
/// Returns [`CoblangError`] if any expected parity mismatch fails to trigger.
fn exercise_wasm_workload_parity_errors(
    args: &BenchmarkCliArgs,
    vfs: &InMemoryBenchmarkFs,
    runner: &RecordedProcessRunner,
) -> Result<()> {
    let stem = WorkloadStem::new("w1")?;
    let wctx = WasmBenchContext {
        args,
        coblang_bin: Path::new("/bin/coblang"),
        wasmtime_bin: Path::new("/bin/wasmtime"),
        has_wasm_opt: false,
        hyperfine_bin: Path::new("/bin/hyperfine"),
        subproc_env: &[],
        fs: vfs,
        runner,
    };
    runner.clear();
    runner.push_ok(b"");
    runner.push_ok(b"WASM_OUT\n");
    check(
        matches!(
            measure_wasm_workload(
                &stem,
                "workload.cob",
                b"SRC",
                Some("NATIVE_OUT\n"),
                Path::new("/repo/work/w1"),
                &wctx
            ),
            Err(CoblangError::BenchmarkParityMismatch { .. })
        ),
        "WASM -O2 vs native parity mismatch",
    )?;

    for seq in [
        &[&b""[..], b"OK\n", b"", b"BAD_O3\n"][..],
        &[&b""[..], b"OK\n", b"", b"OK\n", b"", b"BAD_AOT\n"][..],
        &[
            &b""[..],
            b"OK\n",
            b"",
            b"OK\n",
            b"",
            b"OK\n",
            b"",
            b"BAD_OZ\n",
        ][..],
    ] {
        runner.clear();
        for out in seq {
            runner.push_ok(out);
        }
        check(
            matches!(
                measure_wasm_workload(
                    &stem,
                    "workload.cob",
                    b"SRC",
                    None,
                    Path::new("/repo/work/w1"),
                    &wctx
                ),
                Err(CoblangError::BenchmarkParityMismatch { .. })
            ),
            "WASM slot parity mismatch",
        )?;
    }
    Ok(())
}

/// Tests `measure_wasm_workload` parity failures and primary (`wasm32-wasip1`) suite execution.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn wasm_benchmark_primary_suite_and_parity_errors_cover_all_branches() -> Result<()> {
    let vfs = InMemoryBenchmarkFs::new();
    for bin in [
        "/bin/coblang",
        "/bin/coblang.exe",
        "/bin/hyperfine",
        "/bin/hyperfine.exe",
        "/bin/wasmtime",
        "/bin/wasmtime.exe",
        "/bin/wasm-opt",
        "/bin/wasm-opt.exe",
    ] {
        vfs.add_executable(bin);
    }
    vfs.put_file(
        Path::new("/repo/suite/w1.cob"),
        b"IDENTIFICATION DIVISION.\nPROGRAM-ID. W1.\nSTOP RUN.\n",
    );
    seed_wasm_workload_vfs(&vfs, Path::new("/repo/work/w1"));

    let BenchmarkCliCommand::Execute(mut args) = parse_benchmark_cli(
        &cli_vec(&[
            "--suite-dir",
            "suite",
            "--work-dir",
            "work",
            "--update-mode",
            "print-only",
            "--cobc-mode",
            "disabled",
            "--gcobol-mode",
            "disabled",
            "--platform",
            "wasm32-wasip1",
            "--wasm-mode",
            "disabled",
        ]),
        Path::new("/repo"),
    )?
    else {
        return check(false, "expected Execute");
    };
    let env = ToolSearchEnv::from_raw_parts(None, Some(OsStr::new("/bin")), Vec::new());
    let runner = RecordedProcessRunner::new();

    runner.push_ok(b"coblang 0.0.2 [MLIR/LLVM 20]\n");
    check(
        matches!(
            run_benchmark_suite(&args, &env, &vfs, &runner),
            Err(CoblangError::BenchmarkToolMissing { .. })
        ),
        "wasm32-wasip1 with disabled wasm_mode rejected",
    )?;
    exercise_wasm_workload_parity_errors(&args, &vfs, &runner)?;

    args.wasm_mode = CompilerAvailabilityMode::Required;
    runner.clear();
    runner.push_ok(b"coblang 0.0.2 [MLIR/LLVM 20]\n");
    runner.push_ok(b"wasmtime 29.0.1\n");
    for _ in 0..4 {
        runner.push_ok(b"");
        runner.push_ok(b"OK\n");
    }
    for _ in 0..5 {
        runner.push_ok(b"");
    }
    let rep_primary = run_benchmark_suite(&args, &env, &vfs, &runner)?;
    check(
        rep_primary.rows.first().is_some_and(|r| r.wasm.is_some()),
        "primary wasm32-wasip1 suite succeeded",
    )
}

/// Tests companion `--wasm-mode` execution attached to a native host benchmark platform run.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn wasm_benchmark_companion_host_suite_execution_covers_all_branches() -> Result<()> {
    let vfs = InMemoryBenchmarkFs::new();
    for bin in [
        "/bin/coblang",
        "/bin/coblang.exe",
        "/bin/hyperfine",
        "/bin/hyperfine.exe",
        "/bin/wasmtime",
        "/bin/wasmtime.exe",
        "/bin/wasm-opt",
        "/bin/wasm-opt.exe",
    ] {
        vfs.add_executable(bin);
    }
    vfs.put_file(
        Path::new("/repo/suite/w1.cob"),
        b"IDENTIFICATION DIVISION.\nPROGRAM-ID. W1.\nSTOP RUN.\n",
    );
    seed_wasm_workload_vfs(&vfs, Path::new("/repo/work/w1"));
    let o2_native = Path::new("/repo/work/w1/slot_coblang_o2");
    let o3_native = Path::new("/repo/work/w1/slot_coblang_o3");
    vfs.put_file(&o2_native.join(CoblangOptSlot::O2.exe_name()), b"ELF_O2");
    vfs.put_file(
        &o2_native.join(CoblangOptSlot::O2.compile_json_name()),
        SAMPLE_HF_V2_JSON,
    );
    vfs.put_file(
        &o2_native.join(CoblangOptSlot::O2.run_json_name()),
        SAMPLE_HF_V2_JSON,
    );
    vfs.put_file(&o3_native.join(CoblangOptSlot::O3.exe_name()), b"ELF_O3");
    vfs.put_file(
        &o3_native.join(CoblangOptSlot::O3.compile_json_name()),
        SAMPLE_HF_V2_JSON,
    );
    vfs.put_file(
        &o3_native.join(CoblangOptSlot::O3.run_json_name()),
        SAMPLE_HF_V2_JSON,
    );

    let BenchmarkCliCommand::Execute(args) = parse_benchmark_cli(
        &cli_vec(&[
            "--suite-dir",
            "suite",
            "--work-dir",
            "work",
            "--update-mode",
            "print-only",
            "--cobc-mode",
            "disabled",
            "--gcobol-mode",
            "disabled",
            "--platform",
            "linux-x86_64",
            "--wasm-mode",
            "required",
        ]),
        Path::new("/repo"),
    )?
    else {
        return check(false, "expected Execute");
    };
    let env = ToolSearchEnv::from_raw_parts(None, Some(OsStr::new("/bin")), Vec::new());
    let runner = RecordedProcessRunner::new();
    runner.push_ok(b"coblang 0.0.2 [MLIR/LLVM 20]\n");
    runner.push_ok(b"wasmtime 29.0.1\n");
    for _ in 0..2 {
        runner.push_ok(b"");
        runner.push_ok(b"OK\n");
    }
    for _ in 0..4 {
        runner.push_ok(b"");
    }
    for _ in 0..4 {
        runner.push_ok(b"");
        runner.push_ok(b"OK\n");
    }
    for _ in 0..5 {
        runner.push_ok(b"");
    }
    let rep_comp = run_benchmark_suite(&args, &env, &vfs, &runner)?;
    check(
        rep_comp.rows.first().is_some_and(|r| r.wasm.is_some()),
        "companion wasm suite succeeded",
    )
}

/// Verifies `--tier=enterprise` CLI parsing, generator invariants (`250k`-LOC, `ISAM` WAL, `SORT` spill),
/// companion copybook staging, `COB_SORT_MEMORY=4194304` propagation, and telemetry Markdown rendering.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn enterprise_tier_stress_suite_and_telemetry_coverage() -> Result<()> {
    assert_value_traits(
        &BenchmarkSuiteTier::default(),
        &BenchmarkSuiteTier::Enterprise,
    )?;
    check(
        BenchmarkSuiteTier::Standard.as_str() == "standard"
            && BenchmarkSuiteTier::Enterprise.as_str() == "enterprise",
        "tier canonical tokens",
    )?;
    check(
        BenchmarkSuiteTier::parse_token(" STANDARD ")? == BenchmarkSuiteTier::Standard
            && BenchmarkSuiteTier::parse_token("Enterprise")? == BenchmarkSuiteTier::Enterprise
            && BenchmarkSuiteTier::parse_token("unknown").is_err(),
        "tier parse_token branches",
    )?;

    check(
        EnterpriseLocTarget::try_new(MIN_ENTERPRISE_LOC_TARGET - 1).is_err()
            && EnterpriseLocTarget::try_new(MAX_ENTERPRISE_LOC_TARGET + 1).is_err(),
        "EnterpriseLocTarget out-of-range rejection",
    )?;
    let small_loc = EnterpriseLocTarget::try_new(MIN_ENTERPRISE_LOC_TARGET)?;
    assert_value_traits(&small_loc, &EnterpriseLocTarget::DEFAULT_250K)?;
    check(
        EnterpriseLocTarget::DEFAULT_250K.get() == 250_000,
        "default 250k LOC target",
    )?;

    let (s01_cob, comps, exp_loc) =
        generate_stress_01_copybook_batch(EnterpriseLocTarget::DEFAULT_250K);
    check(
        exp_loc >= 250_000 && comps.len() == 2 && s01_cob.contains("COPY ent_mid REPLACING"),
        "250k LOC copybook generator",
    )?;
    if let (Some(c0), Some(c1)) = (comps.first(), comps.get(1)) {
        assert_value_traits(c0, c1)?;
    }

    let s02_cob = generate_stress_02_multiprocess_isam_wal();
    let s03_cob = generate_stress_03_external_sort_spill();
    check(
        s02_cob.contains("LOCK MODE IS AUTOMATIC")
            && s03_cob.contains("SORT WORK-SORT")
            && ENTERPRISE_SORT_MEMORY_BYTES == "4194304",
        "stress_02 and stress_03 generators",
    )?;

    check(
        compute_loc_per_second(250_000, Microseconds::from_raw(500_000)) == 500_000
            && compute_loc_per_second(1_000, Microseconds::ZERO) == 1_000_000_000,
        "compute_loc_per_second normal and zero-duration clamp",
    )?;
    check(
        format_self_exe_env_value("workload_o2.exe", TargetOsFamily::Windows)
            == ".\\workload_o2.exe"
            && format_self_exe_env_value("workload_o2", TargetOsFamily::Linux) == "./workload_o2"
            && format_self_exe_env_value("workload_o2", TargetOsFamily::MacOs) == "./workload_o2"
            && format_self_exe_env_value("workload_o2", TargetOsFamily::Wasi) == "./workload_o2"
            && format_self_exe_env_value("workload_o2", TargetOsFamily::WasmFreestanding)
                == "./workload_o2"
            && format_self_exe_env_value("workload_o2", TargetOsFamily::OtherUnix)
                == "./workload_o2",
        "format_self_exe_env_value OS branches",
    )?;
    check(
        format_peak_rss_cell(ByteSize::ZERO) == "N/A"
            && format_peak_rss_cell(ByteSize::from_raw(4 * 1024 * 1024)) == "4.0 MiB",
        "format_peak_rss_cell zero and non-zero branches",
    )?;

    let BenchmarkCliCommand::Execute(parsed_eq) = parse_benchmark_cli(
        &cli_vec(&["--tier=enterprise", "--update-mode", "print-only"]),
        Path::new("/repo"),
    )?
    else {
        return check(false, "expected Execute for --tier=enterprise");
    };
    let BenchmarkCliCommand::Execute(parsed_sp) = parse_benchmark_cli(
        &cli_vec(&["--tier", "standard", "--update-mode", "print-only"]),
        Path::new("/repo"),
    )?
    else {
        return check(false, "expected Execute for --tier standard");
    };
    check(
        parsed_eq.tier == BenchmarkSuiteTier::Enterprise
            && parsed_sp.tier == BenchmarkSuiteTier::Standard
            && parse_benchmark_cli(&cli_vec(&["--tier=invalid"]), Path::new("/repo")).is_err(),
        "CLI --tier flag parsing",
    )?;

    exercise_enterprise_materialize_faults(small_loc)?;
    exercise_enterprise_suite_runner_and_markdown()
}

/// Verifies `materialize_enterprise_suite` happy paths and per-file I/O error propagation.
///
/// # Arguments
///
/// * `small_loc` - Compact validated [`EnterpriseLocTarget`] used for fast virtual materialization.
///
/// # Errors
///
/// Returns `CoblangError` if `assert_value_traits` or a downstream fallible operation fails.
fn exercise_enterprise_materialize_faults(small_loc: EnterpriseLocTarget) -> Result<()> {
    let vfs = InMemoryBenchmarkFs::default();
    let mat_a = materialize_enterprise_suite(Path::new("/work/ent_a"), small_loc, &vfs)?;
    let mat_b = materialize_enterprise_suite(
        Path::new("/work/ent_b"),
        EnterpriseLocTarget::DEFAULT_250K,
        &vfs,
    )?;
    assert_value_traits(&mat_a, &mat_b)?;

    vfs.inject_fault(Path::new("/fail_ent"));
    check(
        materialize_enterprise_suite(Path::new("/fail_ent"), small_loc, &vfs).is_err(),
        "materialize_enterprise_suite create_dir_all error",
    )?;
    for fail_file in [
        "/work/fail_f/ent_leaf.cpy",
        "/work/fail_f/stress_01_250k_loc_copybook_batch.cob",
        "/work/fail_f/stress_02_multiprocess_isam_wal.cob",
        "/work/fail_f/stress_03_external_sort_spill.cob",
    ] {
        let f_vfs = InMemoryBenchmarkFs::default();
        f_vfs.inject_write_fault(Path::new(fail_file));
        check(
            materialize_enterprise_suite(Path::new("/work/fail_f"), small_loc, &f_vfs).is_err(),
            "materialize_enterprise_suite write_bytes error",
        )?;
    }
    Ok(())
}

/// Executes `run_benchmark_suite` under `--tier=enterprise` across all 3 stress workloads (measured + unavailable oracles) and companion write faults.
///
/// # Errors
///
/// Returns `CoblangError` if `sample_bench_args`, `run_benchmark_suite` or a downstream fallible operation fails.
fn exercise_enterprise_suite_runner_and_markdown() -> Result<()> {
    let vfs = InMemoryBenchmarkFs::default();
    for bin_name in ["coblang", "cobc", "gcobol", "hyperfine"] {
        vfs.add_executable(&format!("/bin/{bin_name}"));
    }
    for stem in [STRESS_01_STEM, STRESS_02_STEM, STRESS_03_STEM] {
        for (sub, exe, c_json, r_json) in [
            (
                CoblangOptSlot::O2.sandbox_subdir_name(),
                CoblangOptSlot::O2.exe_name(),
                CoblangOptSlot::O2.compile_json_name(),
                CoblangOptSlot::O2.run_json_name(),
            ),
            (
                CoblangOptSlot::O3.sandbox_subdir_name(),
                CoblangOptSlot::O3.exe_name(),
                CoblangOptSlot::O3.compile_json_name(),
                CoblangOptSlot::O3.run_json_name(),
            ),
            (
                GnuOracleKind::Cobc.sandbox_subdir_name(),
                GnuOracleKind::Cobc.exe_name(),
                GnuOracleKind::Cobc.compile_json_name(),
                GnuOracleKind::Cobc.run_json_name(),
            ),
            (
                GnuOracleKind::Gcobol.sandbox_subdir_name(),
                GnuOracleKind::Gcobol.exe_name(),
                GnuOracleKind::Gcobol.compile_json_name(),
                GnuOracleKind::Gcobol.run_json_name(),
            ),
        ] {
            let slot_dir = PathBuf::from(format!("/work/{stem}/{sub}"));
            vfs.put_file(&slot_dir.join(exe), b"ELF");
            vfs.put_file(&slot_dir.join(c_json), SAMPLE_HF_V2_JSON);
            vfs.put_file(&slot_dir.join(r_json), SAMPLE_HF_V2_JSON);
        }
    }

    let mut args = sample_bench_args()?;
    args.tier = BenchmarkSuiteTier::Enterprise;
    args.suite_filter = None;
    args.json_out = None;
    args.update_mode = TableUpdateMode::PrintOnly;
    args.cobc_mode = CompilerAvailabilityMode::Required;
    args.gcobol_mode = CompilerAvailabilityMode::Disabled;

    let env = ToolSearchEnv::from_raw_parts(None, Some(OsStr::new("/bin")), Vec::new());
    let runner = RecordedProcessRunner::new();
    runner.push_ok(b"coblang 0.0.2 [MLIR/LLVM 20]\n");
    runner.push_ok(b"hyperfine 1.19.0\n");
    runner.push_ok(b"cobc (GnuCOBOL) 3.2.0\n");
    for _ in 0..3 {
        for _ in 0..3 {
            runner.push_ok(b"");
            runner.push_ok(b"STRESS_OK\n");
        }
        for _ in 0..6 {
            runner.push_ok(b"");
        }
    }
    let report = run_benchmark_suite(&args, &env, &vfs, &runner)?;
    check(
        report.rows.len() == 3
            && report
                .rendered_table
                .contains("Enterprise Stress Telemetry (`--tier=enterprise`)")
            && report.rendered_table.contains("LOC/s"),
        "enterprise suite report contains all 3 stress rows and LOC/s",
    )?;

    // Also cover `gcobol` Measured + `cobc` Unavailable branch in `render_enterprise_telemetry_markdown`.
    let mut swapped_rows = report.rows;
    for r in &mut swapped_rows {
        core::mem::swap(&mut r.cobc, &mut r.gcobol);
    }
    let alt_md = render_enterprise_telemetry_markdown(
        &swapped_rows,
        250_000,
        "cobc disabled",
        "gcobol 15.1.0",
    );
    check(
        alt_md.contains("N/A (disabled)"),
        "enterprise markdown covers cobc unavailable + gcobol measured",
    )?;

    // Cover companion file write error inside `stage_slot_sandbox`.
    let fail_comp_vfs = InMemoryBenchmarkFs::default();
    for bin_name in ["coblang", "hyperfine"] {
        fail_comp_vfs.add_executable(&format!("/bin/{bin_name}"));
    }
    fail_comp_vfs.inject_write_fault(Path::new(
        "/work/stress_01_250k_loc_copybook_batch/slot_coblang_o2/ent_leaf.cpy",
    ));
    let mut fail_args = args;
    fail_args.cobc_mode = CompilerAvailabilityMode::Disabled;
    fail_args.suite_filter = Some(String::from("stress_01"));
    let fail_runner = RecordedProcessRunner::new();
    fail_runner.push_ok(b"coblang 0.0.2 [MLIR/LLVM 20]\n");
    fail_runner.push_ok(b"hyperfine 1.19.0\n");
    check(
        run_benchmark_suite(&fail_args, &env, &fail_comp_vfs, &fail_runner).is_err(),
        "companion copybook staging write error propagated",
    )
}

/// Covers `--tier` invalid CLI token, `report_io.rs` malformed slot/merge error arms, and
/// `runner.rs` `resolve_wasm_toolchain` / `materialize_enterprise_suite` error propagation.
///
/// # Errors
///
/// Returns [`CoblangError`] if any valid setup call or `check` assertion fails.
#[test]
fn cli_tier_report_io_and_runner_setup_error_arms_coverage() -> Result<()> {
    check(
        parse_benchmark_cli(&cli_vec(&["--tier", "bogus-tier"]), Path::new("/repo")).is_err(),
        "invalid --tier value rejected",
    )?;

    let vfs = InMemoryBenchmarkFs::new();
    for bin_name in ["coblang", "coblang.exe", "hyperfine", "hyperfine.exe"] {
        vfs.add_executable(&format!("/bin/{bin_name}"));
    }
    let env = ToolSearchEnv::from_raw_parts(None, Some(OsStr::new("/bin")), Vec::new());

    let mut wasm_missing_args = sample_bench_args()?;
    wasm_missing_args.update_mode = TableUpdateMode::PrintOnly;
    wasm_missing_args.cobc_mode = CompilerAvailabilityMode::Disabled;
    wasm_missing_args.gcobol_mode = CompilerAvailabilityMode::Disabled;
    wasm_missing_args.wasm_mode = CompilerAvailabilityMode::Required;
    let r1 = RecordedProcessRunner::new();
    r1.push_ok(b"coblang 0.0.2 [MLIR/LLVM 20]\n");
    r1.push_ok(b"hyperfine 1.19.0\n");
    check(
        run_benchmark_suite(&wasm_missing_args, &env, &vfs, &r1).is_err(),
        "missing wasmtime propagated through prepare_suite_exec_context",
    )?;

    let mut ent_fault_args = wasm_missing_args;
    ent_fault_args.wasm_mode = CompilerAvailabilityMode::Disabled;
    ent_fault_args.tier = BenchmarkSuiteTier::Enterprise;
    vfs.inject_fault(Path::new("/work/enterprise-suite"));
    let r2 = RecordedProcessRunner::new();
    r2.push_ok(b"coblang 0.0.2 [MLIR/LLVM 20]\n");
    r2.push_ok(b"hyperfine 1.19.0\n");
    check(
        run_benchmark_suite(&ent_fault_args, &env, &vfs, &r2).is_err(),
        "materialize_enterprise_suite fault propagated",
    )?;

    let sample_metric = r#"{"compile_median_us":10,"compile_stddev_us":1,"compile_peak_rss_bytes":100,"run_median_us":20,"run_stddev_us":2,"run_peak_rss_bytes":200,"binary_bytes":300}"#;
    let base_json = format!(
        r#"{{"schema_version":1,"platform_slug":"linux-x86_64","target_triple":"x86_64-unknown-linux-gnu","coblang_version":"0.0.2","cobc_header":"cobc","gcobol_header":"gcobol","workloads":[{{"workload":"w1","cobc":null,"gcobol":null,"coblang_o2":{sample_metric},"coblang_o3":{sample_metric}}}]}}"#
    );
    let _valid = parse_benchmark_report_json("ok.json", &base_json)?;
    let bad_gcobol = base_json.replace(r#""gcobol":null"#, r#""gcobol":123"#);
    let bad_o3 = base_json.replace(
        &format!(r#""coblang_o3":{sample_metric}"#),
        r#""coblang_o3":{}"#,
    );
    check(
        parse_benchmark_report_json("g.json", &bad_gcobol).is_err()
            && parse_benchmark_report_json("o3.json", &bad_o3).is_err(),
        "gcobol and coblang_o3 schema failures propagated",
    )?;

    let merge_vfs = InMemoryBenchmarkFs::new();
    merge_vfs.put_file(Path::new("/bad.json"), b"{not_json");
    let tag = ReleaseTagName::new("v0.0.2")?;
    check(
        execute_merge_reports(
            &MergeReportsCliArgs {
                report_paths: vec![PathBuf::from("/bad.json")],
                required_platforms: RequiredPlatformSet::empty(),
                tag: tag.clone(),
                release_markdown_out: None,
                step_summary_out: None,
                combined_json_out: None,
            },
            &merge_vfs,
        )
        .is_err(),
        "execute_merge_reports invalid JSON propagated",
    )?;
    check(
        execute_merge_reports(
            &MergeReportsCliArgs {
                report_paths: Vec::new(),
                required_platforms: RequiredPlatformSet::empty(),
                tag,
                release_markdown_out: None,
                step_summary_out: None,
                combined_json_out: None,
            },
            &merge_vfs,
        )
        .is_err(),
        "execute_merge_reports empty alignment failure propagated",
    )
}

/// Covers every subprocess failure step and VFS fault path across `wasm_bench.rs`.
///
/// # Errors
///
/// Returns [`CoblangError`] if valid setup calls or `check` assertions fail.
#[test]
fn wasm_bench_every_subprocess_and_vfs_error_arm_coverage() -> Result<()> {
    let mut args = sample_bench_args()?;
    args.work_dir = PathBuf::from("/repo/work");
    args.update_mode = TableUpdateMode::PrintOnly;
    let stem = WorkloadStem::new("w1")?;
    let full_seq: [&[u8]; 13] = [
        b"", b"OK\n", b"", b"OK\n", b"", b"OK\n", b"", b"OK\n", b"", b"", b"", b"", b"",
    ];

    let vfs = InMemoryBenchmarkFs::new();
    seed_wasm_workload_vfs(&vfs, Path::new("/repo/work/w1"));
    let runner = RecordedProcessRunner::new();
    for ok_prefix in 0..full_seq.len() {
        let wctx = WasmBenchContext {
            args: &args,
            coblang_bin: Path::new("/bin/coblang"),
            wasmtime_bin: Path::new("/bin/wasmtime"),
            has_wasm_opt: false,
            hyperfine_bin: Path::new("/bin/hyperfine"),
            subproc_env: &[],
            fs: &vfs,
            runner: &runner,
        };
        runner.clear();
        for out in full_seq.get(..ok_prefix).unwrap_or(&[]) {
            runner.push_ok(out);
        }
        check(
            measure_wasm_workload(
                &stem,
                "workload.cob",
                b"SRC",
                None,
                Path::new("/repo/work/w1"),
                &wctx,
            )
            .is_err(),
            "subprocess failure in measure_wasm_workload",
        )?;
    }

    for (fault_path, write_only) in [
        ("/repo/work/w1/slot_wasm_o2", false),
        ("/repo/work/w1/slot_wasm_o2/workload.cob", true),
        ("/repo/work/w1/slot_wasm_o2/coblang_wasm_o2.wasm", false),
        ("/repo/work/w1/slot_wasm_o3", false),
        ("/repo/work/w1/slot_wasm_o3/coblang_wasm_o3.cwasm", false),
        ("/repo/work/w1/slot_wasm_oz", false),
        ("/repo/work/w1/slot_wasm_o2/compile_wasm_o2.json", false),
    ] {
        let f_vfs = InMemoryBenchmarkFs::new();
        seed_wasm_workload_vfs(&f_vfs, Path::new("/repo/work/w1"));
        if write_only {
            f_vfs.inject_write_fault(Path::new(fault_path));
        } else {
            f_vfs.inject_fault(Path::new(fault_path));
        }
        let f_runner = RecordedProcessRunner::new();
        for out in full_seq {
            f_runner.push_ok(out);
        }
        let wctx = WasmBenchContext {
            args: &args,
            coblang_bin: Path::new("/bin/coblang"),
            wasmtime_bin: Path::new("/bin/wasmtime"),
            has_wasm_opt: false,
            hyperfine_bin: Path::new("/bin/hyperfine"),
            subproc_env: &[],
            fs: &f_vfs,
            runner: &f_runner,
        };
        check(
            measure_wasm_workload(
                &stem,
                "workload.cob",
                b"SRC",
                None,
                Path::new("/repo/work/w1"),
                &wctx,
            )
            .is_err(),
            "VFS fault in measure_wasm_workload",
        )?;
    }
    Ok(())
}

/// Seeds `vfs` with executables and slot artifacts for `/work/w1` companion and primary WASM tests.
///
/// # Arguments
///
/// * `vfs` - Target [`InMemoryBenchmarkFs`] to populate.
fn seed_companion_and_primary_wasm_vfs(vfs: &InMemoryBenchmarkFs) {
    for bin in [
        "/bin/coblang",
        "/bin/coblang.exe",
        "/bin/cobc",
        "/bin/cobc.exe",
        "/bin/gcobol",
        "/bin/gcobol.exe",
        "/bin/hyperfine",
        "/bin/hyperfine.exe",
        "/bin/wasmtime",
        "/bin/wasmtime.exe",
    ] {
        vfs.add_executable(bin);
    }
    vfs.put_file(
        Path::new("/repo/suite/w1.cob"),
        b"IDENTIFICATION DIVISION.\nPROGRAM-ID. W1.\nSTOP RUN.\n",
    );
    seed_wasm_workload_vfs(vfs, Path::new("/work/w1"));
    for (slot_sub, exe, c_json, r_json) in [
        (
            CoblangOptSlot::O2.sandbox_subdir_name(),
            CoblangOptSlot::O2.exe_name(),
            CoblangOptSlot::O2.compile_json_name(),
            CoblangOptSlot::O2.run_json_name(),
        ),
        (
            CoblangOptSlot::O3.sandbox_subdir_name(),
            CoblangOptSlot::O3.exe_name(),
            CoblangOptSlot::O3.compile_json_name(),
            CoblangOptSlot::O3.run_json_name(),
        ),
        (
            GnuOracleKind::Cobc.sandbox_subdir_name(),
            GnuOracleKind::Cobc.exe_name(),
            GnuOracleKind::Cobc.compile_json_name(),
            GnuOracleKind::Cobc.run_json_name(),
        ),
        (
            GnuOracleKind::Gcobol.sandbox_subdir_name(),
            GnuOracleKind::Gcobol.exe_name(),
            GnuOracleKind::Gcobol.compile_json_name(),
            GnuOracleKind::Gcobol.run_json_name(),
        ),
    ] {
        let dir = PathBuf::from(format!("/work/w1/{slot_sub}"));
        vfs.put_file(&dir.join(exe), b"ELF");
        vfs.put_file(&dir.join(c_json), SAMPLE_HF_V2_JSON);
        vfs.put_file(&dir.join(r_json), SAMPLE_HF_V2_JSON);
    }
}

/// Covers companion WASM failure (`L1084`/`L1141`) and primary `wasm32-wasip1` WASM + oracle
/// failure propagation (`L1190`, `L1198`..`L1201`) in `runner.rs`.
///
/// # Errors
///
/// Returns [`CoblangError`] if valid setup calls or `check` assertions fail.
#[test]
fn runner_companion_and_primary_wasm_oracle_error_arms_coverage() -> Result<()> {
    let vfs = InMemoryBenchmarkFs::new();
    seed_companion_and_primary_wasm_vfs(&vfs);

    let env = ToolSearchEnv::from_raw_parts(None, Some(OsStr::new("/bin")), Vec::new());
    let mut comp_args = sample_bench_args()?;
    comp_args.suite_filter = None;
    comp_args.json_out = None;
    comp_args.update_mode = TableUpdateMode::PrintOnly;
    comp_args.cobc_mode = CompilerAvailabilityMode::Disabled;
    comp_args.gcobol_mode = CompilerAvailabilityMode::Disabled;
    comp_args.platform_override = Some(BenchmarkHostPlatform::LinuxX86_64);
    comp_args.wasm_mode = CompilerAvailabilityMode::Required;

    let comp_runner = RecordedProcessRunner::new();
    for out in [
        &b"coblang 0.0.2 [MLIR/LLVM 20]\n"[..],
        b"wasmtime 29.0.1\n",
        b"",
        b"OK\n",
        b"",
        b"OK\n",
        b"",
        b"",
        b"",
        b"",
    ] {
        comp_runner.push_ok(out);
    }
    check(
        run_benchmark_suite(&comp_args, &env, &vfs, &comp_runner).is_err(),
        "companion wasm failure propagated through L1141 and L1084",
    )?;

    let mut prim_args = comp_args;
    prim_args.platform_override = Some(BenchmarkHostPlatform::Wasm32Wasip1);
    prim_args.cobc_mode = CompilerAvailabilityMode::Required;
    prim_args.gcobol_mode = CompilerAvailabilityMode::Required;
    let prim_steps: [&[u8]; 25] = [
        b"coblang 0.0.2 [MLIR/LLVM 20]\n",
        b"cobc (GnuCOBOL) 3.2.0\n",
        b"gcobol (GCC) 15.1.0\n",
        b"wasmtime 29.0.1\n",
        b"",
        b"OK\n",
        b"",
        b"OK\n",
        b"",
        b"OK\n",
        b"",
        b"OK\n",
        b"",
        b"",
        b"",
        b"",
        b"",
        b"",
        b"OK\n",
        b"",
        b"OK\n",
        b"",
        b"",
        b"",
        b"",
    ];
    for stop_at in [4_usize, 17, 19, 21, 23] {
        let r = RecordedProcessRunner::new();
        for out in prim_steps.get(..stop_at).unwrap_or(&[]) {
            r.push_ok(out);
        }
        check(
            run_benchmark_suite(&prim_args, &env, &vfs, &r).is_err(),
            "primary wasm32-wasip1 + oracle failure step propagated",
        )?;
    }
    let ok_r = RecordedProcessRunner::new();
    for out in prim_steps {
        ok_r.push_ok(out);
    }
    let _ok_rep = run_benchmark_suite(&prim_args, &env, &vfs, &ok_r)?;
    Ok(())
}
