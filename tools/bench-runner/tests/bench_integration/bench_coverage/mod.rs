//! Modularized integration tests for `bench_coverage`.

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
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsStr;
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Shared helper slice `helpers_ext_1`.
mod helpers_ext_1;
use self::helpers_ext_1::*;
/// Shared helper slice `helpers_ext_2`.
mod helpers_ext_2;
use self::helpers_ext_2::*;
/// Child test slice `probes_and_mock_compilers`.
mod probes_and_mock_compilers;
/// Child test slice `report_schema_and_merge`.
mod report_schema_and_merge;
/// Child test slice `wasm_calibration_and_ratchets`.
mod wasm_calibration_and_ratchets;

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
