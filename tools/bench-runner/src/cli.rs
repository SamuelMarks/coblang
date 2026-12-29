//! Command-line parser and output dispatcher for `coblang-bench` and `coblang-test benchmark`.

use std::io::Write;
use std::path::{Path, PathBuf};

use coblang_common::{CoblangError, Result};

use crate::domain::{
    BenchmarkHostPlatform, BenchmarkSuiteTier, BenchmarkTimeoutMs, ByteSize,
    CompilerAvailabilityMode, MeasuredRunCount, MergeReportsCliArgs, O3SlowdownTolerancePct,
    ReleaseTagName, RequiredPlatformSet, TableUpdateMode, WarmupCount, parse_ratio_ceiling_str,
};
use crate::ports::{BenchmarkFsPort, BenchmarkProcessPort, ToolSearchEnv};
use crate::report_io::execute_merge_reports;
use crate::runner::{BenchmarkCliArgs, run_benchmark_suite};

/// Parsed action requested from the `coblang-bench` CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BenchmarkCliCommand {
    /// Display usage summary and exit `0`.
    Help,
    /// Execute the benchmark suite (`run-suite` or default flags) with validated options.
    Execute(Box<BenchmarkCliArgs>),
    /// Merge per-platform JSON benchmark reports into GitHub Release & CI summary Markdown (`merge-reports`).
    MergeReports(Box<MergeReportsCliArgs>),
}

/// Returns the static `--help` usage banner for `coblang-bench`.
#[must_use]
pub const fn bench_usage_text() -> &'static str {
    "Usage:\n\
       coblang-bench [run-suite] [options]\n\
       coblang-bench merge-reports --report <file>... [merge-options]\n\
     \n\
     Compares coblang (-O2, -O3) against GnuCOBOL (cobc -O2) and GCC COBOL (gcobol -O2),\n\
     or aggregates multi-platform JSON reports into GitHub Release Markdown.\n\
     \n\
     Suite Options:\n\
       --suite-dir <dir>         Directory of .cob/.cbl workloads (default: benchmarks/suite)\n\
       --tier <tier>             Suite tier: standard|enterprise (default: standard; also --tier=<tier>)\n\
       --markdown-out <file>     BENCHMARKS.md path to update/check (default: BENCHMARKS.md)\n\
       --json-out <file>         Optional JSON summary output path\n\
       --work-dir <dir>          Scratch sandbox directory (default: target/benchmarks-work)\n\
       --warmup <N>              hyperfine warmup runs (default: 2)\n\
       --runs <N>                hyperfine measured runs >= 1 (default: 7)\n\
       --filter <substr>         Only run workloads whose stem contains <substr>\n\
       --timeout-ms <ms>         Per-command timeout in ms (default: 120000)\n\
       --coblang-bin <path>      Explicit coblang compiler executable\n\
       --cobc-bin <path>         Explicit GnuCOBOL cobc executable\n\
       --gcobol-bin <path>       Explicit GCC gcobol executable\n\
       --hyperfine-bin <path>    Explicit hyperfine executable\n\
       --rt-lib-dir <dir>        Explicit COBLANG_RT_LIB_DIR path\n\
       --cobc-mode <mode>        cobc availability: auto|required|disabled (default: auto)\n\
       --gcobol-mode <mode>      gcobol availability: auto|required|disabled (default: auto)\n\
       --wasm-mode <mode>        WASM benchmark mode: auto|required|disabled (default: disabled)\n\
       --wasmtime-bin <path>     Explicit wasmtime CLI executable\n\
       --platform <slug>         Override host platform slug (macos-aarch64|linux-x86_64|wasm32-wasip1|...)\n\
       --update-mode <mode>      Markdown mode: in-place|print-only|check (default: in-place)\n\
       --max-workload-ratio <R>  Fail if any active coblang/oracle workload ratio exceeds <R>\n\
       --max-geomean-ratio <R>   Fail if suite geometric-mean coblang/oracle ratio exceeds <R>\n\
       --max-total-ratio <R>     Fail if total suite coblang/oracle ratio exceeds <R>\n\
       --require-o3-not-slower-than-o2-pct <P>\n\
                                 Fail if coblang -O3 exceeds coblang -O2 by more than <P>%\n\
       --require-wasm-o3-not-slower-than-o2-pct <P>\n\
                                 Fail if WASM -O3 JIT/AOT exceeds WASM -O2 JIT by more than <P>%\n\
       --max-wasm-oz-bytes <B>   Fail if any WASM -Oz raw .wasm exceeds <B> bytes\n\
     \n\
     Merge-Reports Options:\n\
       --report <file>           Per-platform JSON report (repeatable, >= 1 required)\n\
       --require-platforms <csv> Required platform slugs or `all-five` / `all-six`\n\
       --tag <tag>               Release tag header (default: v0.0.2)\n\
       --release-markdown-out <f> Write GitHub Release benchmark Markdown section\n\
       --step-summary-out <file> Write CI $GITHUB_STEP_SUMMARY Markdown section\n\
       --combined-json-out <f>   Write combined multi-platform JSON matrix bundle\n\
       -h, --help                Print this help text\n"
}

/// Resolves `raw_path` relative to `cwd` when `raw_path` is not already absolute.
///
/// # Arguments
///
/// * `cwd` - Base working directory.
/// * `raw_path` - User-supplied path token.
/// * `flag` - Option flag name for empty-path rejection.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `raw_path` is empty.
fn resolve_cli_path(cwd: &Path, raw_path: &str, flag: &str) -> Result<PathBuf> {
    if raw_path.trim().is_empty() {
        return Err(CoblangError::InvalidCli {
            message: format!("empty path passed to `{flag}`"),
        });
    }
    let candidate = Path::new(raw_path);
    if candidate.is_absolute() {
        Ok(candidate.to_path_buf())
    } else {
        Ok(cwd.join(candidate))
    }
}

/// Extracts the required value token following `flag` at index `val_idx`.
///
/// # Arguments
///
/// * `args` - Full CLI argument slice.
/// * `val_idx` - Index of the expected value argument.
/// * `flag` - Option flag name reported on missing value.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `val_idx` is out of bounds.
fn require_flag_value<'a>(args: &'a [String], val_idx: usize, flag: &str) -> Result<&'a str> {
    let Some(val) = args.get(val_idx) else {
        return Err(CoblangError::InvalidCli {
            message: format!("missing value after `{flag}`"),
        });
    };
    Ok(val.as_str())
}

/// Strongly-typed representation of every valued `coblang-bench` CLI option flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ValuedBenchFlag {
    /// `--suite-dir <dir>`
    SuiteDir,
    /// `--tier <standard|enterprise>`
    Tier,
    /// `--markdown-out <file>`
    MarkdownOut,
    /// `--json-out <file>`
    JsonOut,
    /// `--work-dir <dir>`
    WorkDir,
    /// `--warmup <N>`
    Warmup,
    /// `--runs <N>`
    Runs,
    /// `--filter <substr>`
    Filter,
    /// `--timeout-ms <ms>`
    TimeoutMs,
    /// `--coblang-bin <path>`
    CoblangBin,
    /// `--cobc-bin <path>`
    CobcBin,
    /// `--gcobol-bin <path>`
    GcobolBin,
    /// `--hyperfine-bin <path>`
    HyperfineBin,
    /// `--rt-lib-dir <dir>`
    RtLibDir,
    /// `--cobc-mode <mode>`
    CobcMode,
    /// `--gcobol-mode <mode>`
    GcobolMode,
    /// `--wasm-mode <mode>`
    WasmMode,
    /// `--wasmtime-bin <path>`
    WasmtimeBin,
    /// `--platform <slug>`
    Platform,
    /// `--update-mode <mode>`
    UpdateMode,
    /// `--max-workload-ratio <f64>`
    MaxWorkloadRatio,
    /// `--max-geomean-ratio <f64>`
    MaxGeomeanRatio,
    /// `--max-total-ratio <f64>`
    MaxTotalRatio,
    /// `--require-o3-not-slower-than-o2-pct <f64>`
    RequireO3NotSlowerThanO2Pct,
    /// `--require-wasm-o3-not-slower-than-o2-pct <f64>`
    RequireWasmO3NotSlowerThanO2Pct,
    /// `--max-wasm-oz-bytes <u64>`
    MaxWasmOzBytes,
}

impl ValuedBenchFlag {
    /// Parses a CLI flag string into a [`ValuedBenchFlag`], returning `None` for unknown flags.
    ///
    /// # Arguments
    ///
    /// * `raw` - Candidate option flag string.
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "--suite-dir" => Some(Self::SuiteDir),
            "--tier" => Some(Self::Tier),
            "--markdown-out" => Some(Self::MarkdownOut),
            "--json-out" => Some(Self::JsonOut),
            "--work-dir" => Some(Self::WorkDir),
            "--warmup" => Some(Self::Warmup),
            "--runs" => Some(Self::Runs),
            "--filter" => Some(Self::Filter),
            "--timeout-ms" => Some(Self::TimeoutMs),
            "--coblang-bin" => Some(Self::CoblangBin),
            "--cobc-bin" => Some(Self::CobcBin),
            "--gcobol-bin" => Some(Self::GcobolBin),
            "--hyperfine-bin" => Some(Self::HyperfineBin),
            "--rt-lib-dir" => Some(Self::RtLibDir),
            "--cobc-mode" => Some(Self::CobcMode),
            "--gcobol-mode" => Some(Self::GcobolMode),
            "--wasm-mode" => Some(Self::WasmMode),
            "--wasmtime-bin" => Some(Self::WasmtimeBin),
            "--platform" => Some(Self::Platform),
            "--update-mode" => Some(Self::UpdateMode),
            "--max-workload-ratio" => Some(Self::MaxWorkloadRatio),
            "--max-geomean-ratio" => Some(Self::MaxGeomeanRatio),
            "--max-total-ratio" => Some(Self::MaxTotalRatio),
            "--require-o3-not-slower-than-o2-pct" => Some(Self::RequireO3NotSlowerThanO2Pct),
            "--require-wasm-o3-not-slower-than-o2-pct" => {
                Some(Self::RequireWasmO3NotSlowerThanO2Pct)
            }
            "--max-wasm-oz-bytes" => Some(Self::MaxWasmOzBytes),
            _ => None,
        }
    }
}

/// Applies one validated [`ValuedBenchFlag`] and its value `val` onto `cfg`.
///
/// # Arguments
///
/// * `cfg` - Mutable [`BenchmarkCliArgs`] accumulator.
/// * `flag` - Parsed option flag variant.
/// * `raw_flag` - Original flag token for diagnostic messages.
/// * `val` - Value token following `raw_flag`.
/// * `cwd` - Base working directory.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] or [`CoblangError::InvalidDomainValue`] if `val` is invalid.
fn apply_valued_flag(
    cfg: &mut BenchmarkCliArgs,
    flag: ValuedBenchFlag,
    raw_flag: &str,
    val: &str,
    cwd: &Path,
) -> Result<()> {
    match flag {
        ValuedBenchFlag::SuiteDir => cfg.suite_dir = resolve_cli_path(cwd, val, raw_flag)?,
        ValuedBenchFlag::Tier => cfg.tier = BenchmarkSuiteTier::parse_token(val)?,
        ValuedBenchFlag::MarkdownOut => cfg.markdown_out = resolve_cli_path(cwd, val, raw_flag)?,
        ValuedBenchFlag::JsonOut => cfg.json_out = Some(resolve_cli_path(cwd, val, raw_flag)?),
        ValuedBenchFlag::WorkDir => cfg.work_dir = resolve_cli_path(cwd, val, raw_flag)?,
        ValuedBenchFlag::Warmup => cfg.warmup_runs = WarmupCount::parse_str(val)?,
        ValuedBenchFlag::Runs => cfg.measured_runs = MeasuredRunCount::parse_str(val)?,
        ValuedBenchFlag::Filter => {
            if val.is_empty() {
                return Err(CoblangError::InvalidCli {
                    message: String::from("--filter value must not be empty"),
                });
            }
            cfg.suite_filter = Some(val.to_owned());
        }
        ValuedBenchFlag::TimeoutMs => cfg.timeout = BenchmarkTimeoutMs::parse_str(val)?,
        ValuedBenchFlag::CoblangBin => {
            cfg.coblang_bin = Some(resolve_cli_path(cwd, val, raw_flag)?);
        }
        ValuedBenchFlag::CobcBin => cfg.cobc_bin = Some(resolve_cli_path(cwd, val, raw_flag)?),
        ValuedBenchFlag::GcobolBin => cfg.gcobol_bin = Some(resolve_cli_path(cwd, val, raw_flag)?),
        ValuedBenchFlag::HyperfineBin => {
            cfg.hyperfine_bin = Some(resolve_cli_path(cwd, val, raw_flag)?);
        }
        ValuedBenchFlag::RtLibDir => cfg.rt_lib_dir = Some(resolve_cli_path(cwd, val, raw_flag)?),
        ValuedBenchFlag::CobcMode => cfg.cobc_mode = CompilerAvailabilityMode::parse_token(val)?,
        ValuedBenchFlag::GcobolMode => {
            cfg.gcobol_mode = CompilerAvailabilityMode::parse_token(val)?;
        }
        ValuedBenchFlag::WasmMode => {
            cfg.wasm_mode = CompilerAvailabilityMode::parse_token(val)?;
        }
        ValuedBenchFlag::WasmtimeBin => {
            cfg.wasmtime_bin = Some(resolve_cli_path(cwd, val, raw_flag)?);
        }
        ValuedBenchFlag::Platform => {
            cfg.platform_override = Some(BenchmarkHostPlatform::parse_token(val)?);
        }
        ValuedBenchFlag::UpdateMode => cfg.update_mode = TableUpdateMode::parse_token(val)?,
        ValuedBenchFlag::MaxWorkloadRatio => {
            cfg.max_workload_ratio = Some(parse_ratio_ceiling_str(val, raw_flag)?);
        }
        ValuedBenchFlag::MaxGeomeanRatio => {
            cfg.max_geomean_ratio = Some(parse_ratio_ceiling_str(val, raw_flag)?);
        }
        ValuedBenchFlag::MaxTotalRatio => {
            cfg.max_total_ratio = Some(parse_ratio_ceiling_str(val, raw_flag)?);
        }
        ValuedBenchFlag::RequireO3NotSlowerThanO2Pct => {
            cfg.o3_vs_o2_tolerance = Some(O3SlowdownTolerancePct::parse_str(val)?);
        }
        ValuedBenchFlag::RequireWasmO3NotSlowerThanO2Pct => {
            cfg.wasm_o3_vs_o2_tolerance = Some(O3SlowdownTolerancePct::parse_str(val)?);
        }
        ValuedBenchFlag::MaxWasmOzBytes => {
            cfg.max_wasm_oz_bytes = Some(ByteSize::parse_positive_str(val, raw_flag)?);
        }
    }
    Ok(())
}

/// Known CLI option flags for `coblang-bench merge-reports` that require a following value argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ValuedMergeFlag {
    /// `--report <file>`
    Report,
    /// `--require-platforms <csv>`
    RequirePlatforms,
    /// `--tag <tag>`
    Tag,
    /// `--release-markdown-out <file>`
    ReleaseMarkdownOut,
    /// `--step-summary-out <file>`
    StepSummaryOut,
    /// `--combined-json-out <file>`
    CombinedJsonOut,
}

impl ValuedMergeFlag {
    /// Parses a `merge-reports` option flag token into a [`ValuedMergeFlag`].
    ///
    /// # Arguments
    ///
    /// * `raw` - Candidate option flag string.
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "--report" => Some(Self::Report),
            "--require-platforms" => Some(Self::RequirePlatforms),
            "--tag" => Some(Self::Tag),
            "--release-markdown-out" => Some(Self::ReleaseMarkdownOut),
            "--step-summary-out" => Some(Self::StepSummaryOut),
            "--combined-json-out" => Some(Self::CombinedJsonOut),
            _ => None,
        }
    }
}

/// Parses `coblang-bench merge-reports` arguments after the `merge-reports` keyword.
///
/// # Arguments
///
/// * `args` - Arguments following `merge-reports`.
/// * `cwd` - Working directory used to resolve relative paths.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] or [`CoblangError::InvalidDomainValue`] on invalid flags/values.
fn parse_merge_reports_cli(args: &[String], cwd: &Path) -> Result<BenchmarkCliCommand> {
    ReleaseTagName::new("v0.0.2").and_then(|default_tag| {
        let mut cfg = MergeReportsCliArgs {
            report_paths: Vec::new(),
            required_platforms: RequiredPlatformSet::empty(),
            tag: default_tag,
            release_markdown_out: None,
            step_summary_out: None,
            combined_json_out: None,
        };

        let mut idx: usize = 0;
        while let Some(arg) = args.get(idx).map(String::as_str) {
            if matches!(arg, "-h" | "--help" | "help") {
                return Ok(BenchmarkCliCommand::Help);
            }
            let Some(flag) = ValuedMergeFlag::parse(arg) else {
                return Err(CoblangError::InvalidCli {
                    message: format!("unknown merge-reports option `{arg}`"),
                });
            };
            idx = idx.saturating_add(1);
            let val = require_flag_value(args, idx, arg)?;
            match flag {
                ValuedMergeFlag::Report => {
                    cfg.report_paths.push(resolve_cli_path(cwd, val, arg)?);
                }
                ValuedMergeFlag::RequirePlatforms => {
                    cfg.required_platforms = RequiredPlatformSet::parse_csv(val)?;
                }
                ValuedMergeFlag::Tag => {
                    cfg.tag = ReleaseTagName::new(val)?;
                }
                ValuedMergeFlag::ReleaseMarkdownOut => {
                    cfg.release_markdown_out = Some(resolve_cli_path(cwd, val, arg)?);
                }
                ValuedMergeFlag::StepSummaryOut => {
                    cfg.step_summary_out = Some(resolve_cli_path(cwd, val, arg)?);
                }
                ValuedMergeFlag::CombinedJsonOut => {
                    cfg.combined_json_out = Some(resolve_cli_path(cwd, val, arg)?);
                }
            }
            idx = idx.saturating_add(1);
        }

        if cfg.report_paths.is_empty() {
            return Err(CoblangError::InvalidCli {
                message: String::from("merge-reports requires at least one `--report <file>`"),
            });
        }
        Ok(BenchmarkCliCommand::MergeReports(Box::new(cfg)))
    })
}

/// Parses `coblang-bench` command-line arguments (excluding `argv[0]`).
///
/// # Arguments
///
/// * `args` - Raw CLI arguments after the binary/subcommand name.
/// * `cwd` - Working directory used to anchor default and relative paths.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] or [`CoblangError::InvalidDomainValue`] on invalid flags/values.
pub fn parse_benchmark_cli(args: &[String], cwd: &Path) -> Result<BenchmarkCliCommand> {
    if args.first().map(String::as_str) == Some("merge-reports") {
        return parse_merge_reports_cli(args.get(1..).unwrap_or(&[]), cwd);
    }

    let mut cfg = BenchmarkCliArgs {
        suite_dir: cwd.join("benchmarks/suite"),
        tier: BenchmarkSuiteTier::Standard,
        markdown_out: cwd.join("BENCHMARKS.md"),
        json_out: None,
        work_dir: cwd.join("target/benchmarks-work"),
        warmup_runs: WarmupCount::DEFAULT,
        measured_runs: MeasuredRunCount::DEFAULT,
        suite_filter: None,
        timeout: BenchmarkTimeoutMs::TWO_MINUTES,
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
    };

    let mut explicit_wasm_mode = false;
    let mut idx: usize = usize::from(args.first().map(String::as_str) == Some("run-suite"));
    while let Some(arg) = args.get(idx).map(String::as_str) {
        if matches!(arg, "-h" | "--help" | "help") {
            return Ok(BenchmarkCliCommand::Help);
        }
        if let Some(attached_tier) = arg.strip_prefix("--tier=") {
            cfg.tier = BenchmarkSuiteTier::parse_token(attached_tier)?;
            idx = idx.saturating_add(1);
            continue;
        }
        let Some(flag) = ValuedBenchFlag::parse(arg) else {
            return Err(CoblangError::InvalidCli {
                message: format!("unknown benchmark option `{arg}`"),
            });
        };
        if flag == ValuedBenchFlag::WasmMode {
            explicit_wasm_mode = true;
        }
        idx = idx.saturating_add(1);
        let val = require_flag_value(args, idx, arg)?;
        apply_valued_flag(&mut cfg, flag, arg, val, cwd)?;
        idx = idx.saturating_add(1);
    }

    if !explicit_wasm_mode && cfg.platform_override == Some(BenchmarkHostPlatform::Wasm32Wasip1) {
        cfg.wasm_mode = CompilerAvailabilityMode::Required;
    }

    Ok(BenchmarkCliCommand::Execute(Box::new(cfg)))
}

/// Runs the benchmark CLI over injected ports, writing output to `stdout`/`stderr` and returning an exit code.
///
/// # Arguments
///
/// * `args` - CLI arguments excluding `argv[0]`.
/// * `cwd` - Base working directory.
/// * `env` - [`ToolSearchEnv`] binary search context.
/// * `fs` - [`BenchmarkFsPort`] implementation.
/// * `runner` - [`BenchmarkProcessPort`] implementation.
/// * `stdout` - Output stream receiving the rendered summary.
/// * `stderr` - Error stream receiving formatted [`CoblangError`] diagnostics.
///
/// # Returns
///
/// `0` on success, `1` on benchmark/parity/I/O error, or `2` on invalid CLI usage.
pub fn run_bench_cli<W1: Write, W2: Write>(
    args: &[String],
    cwd: &Path,
    env: &ToolSearchEnv,
    fs: &dyn BenchmarkFsPort,
    runner: &dyn BenchmarkProcessPort,
    stdout: &mut W1,
    stderr: &mut W2,
) -> u8 {
    let parsed = match parse_benchmark_cli(args, cwd) {
        Ok(cmd) => cmd,
        Err(err) => {
            let _ignored = writeln!(stderr, "coblang-bench: error: {err}");
            return 2;
        }
    };

    match parsed {
        BenchmarkCliCommand::Help => {
            let _ignored = write!(stdout, "{}", bench_usage_text());
            0
        }
        BenchmarkCliCommand::Execute(bench_args) => {
            match run_benchmark_suite(&bench_args, env, fs, runner) {
                Ok(report) => {
                    let _ignored = writeln!(
                        stdout,
                        "coblang-bench: completed {} workload(s) on {} ({} vs {} & {})\n\n{}",
                        report.rows.len(),
                        report.platform.display_name(),
                        report.coblang_version,
                        report.cobc_header,
                        report.gcobol_header,
                        report.rendered_table
                    );
                    0
                }
                Err(err) => {
                    let _ignored = writeln!(stderr, "coblang-bench: {err}");
                    1
                }
            }
        }
        BenchmarkCliCommand::MergeReports(merge_args) => {
            match execute_merge_reports(&merge_args, fs) {
                Ok(merged) => {
                    let _ignored = writeln!(
                        stdout,
                        "coblang-bench: merged {} platform report(s) for {}\n\n{}",
                        merged.reports.len(),
                        merged.tag.as_str(),
                        merged.release_markdown
                    );
                    0
                }
                Err(err) => {
                    let _ignored = writeln!(stderr, "coblang-bench: {err}");
                    1
                }
            }
        }
    }
}
