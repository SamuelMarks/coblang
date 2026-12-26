//! Command-line interface for `coblang-test` (`run`, `run-one`, `summary`, `emit-lit`, `benchmark`).

use std::io::Write;
use std::path::{Path, PathBuf};

use coblang_bench_runner::cli::{BenchmarkCliCommand, bench_usage_text, parse_benchmark_cli};
use coblang_bench_runner::ports::{StdBenchmarkFs, StdBenchmarkProcessRunner, ToolSearchEnv};
use coblang_bench_runner::report_io::execute_merge_reports;
use coblang_bench_runner::runner::run_benchmark_suite;
use coblang_common::{
    CoblangError, DriverFlavor, FeatureTag, Result, TestManifest, decode_manifest_bundle,
};

use crate::capabilities::HostCapabilities;
use crate::engine::{
    CompilerBackend, RunnerConfig, RunnerWrapper, SandboxRetention, SuiteResultCache,
    WasmRunnerMode, execute_suite_parallel, execute_suite_parallel_cached,
};
use crate::matcher::DiagnosticMessagePolicy;
use crate::ratchet::{
    CompletenessPolicy, NonPassTolerance, RatchetPolicy, decode_expectations, emit_lit_wrappers,
    encode_expectations, render_summary_json, render_summary_markdown, snapshot_expectations,
    verify_ratchet, verify_ratchet_with_policy,
};

/// Line-feed character (`0x0A`).
const LF: char = '\u{000a}';

/// Optional test-selection predicate applied to loaded [`TestManifest`] slices.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManifestFilter {
    /// Optional substring required in `TestManifest::id`.
    pub id_substring: Option<String>,
    /// Optional taxonomy [`FeatureTag`] required on `TestManifest::feature_tags`.
    pub required_tag: Option<FeatureTag>,
}

impl ManifestFilter {
    /// Returns `true` when `manifest` satisfies all configured filter predicates.
    ///
    /// # Arguments
    ///
    /// * `manifest` - Candidate test manifest.
    #[must_use]
    pub fn matches(&self, manifest: &TestManifest) -> bool {
        if let Some(sub) = &self.id_substring
            && !manifest.id.contains(sub.as_str())
        {
            return false;
        }
        if let Some(tag) = self.required_tag
            && !manifest.feature_tags.contains(&tag)
        {
            return false;
        }
        true
    }

    /// Returns `true` when neither `--filter` nor `--tag` is active.
    #[must_use]
    pub const fn is_unfiltered(&self) -> bool {
        self.id_substring.is_none() && self.required_tag.is_none()
    }

    /// Filters `manifests` in order, retaining only entries matching [`Self::matches`].
    ///
    /// # Arguments
    ///
    /// * `manifests` - Unfiltered manifest vector.
    #[must_use]
    pub fn retain_matching(&self, manifests: Vec<TestManifest>) -> Vec<TestManifest> {
        manifests.into_iter().filter(|m| self.matches(m)).collect()
    }
}

/// Cross-target compilation and execution CLI flags shared by `run`, `run-one`, and `summary`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CrossTargetCliOptions {
    /// Optional cross-compilation target triple (`--target <triple>`).
    pub target_triple: Option<String>,
    /// WebAssembly execution runtime mode (`--wasm-runner <auto|wasmtime>`).
    pub wasm_runner: WasmRunnerMode,
    /// Optional explicit `--wasm-sysroot` directory forwarded to the compiler driver.
    pub wasm_sysroot: Option<PathBuf>,
    /// Optional user-mode execution wrapper (`--runner-wrapper <cmd>`, e.g. `qemu-s390x`).
    pub runner_wrapper: Option<RunnerWrapper>,
}

/// Parsed subcommand for the `coblang-test` runner CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerCommand {
    /// Print CLI usage and exit `0`.
    Help,
    /// Execute all manifests in one or more bundle files.
    Run {
        /// Bundle file paths to load and execute.
        bundles: Vec<PathBuf>,
        /// Optional expectation baseline file path to verify against when `ratchet` is `true`.
        baseline: Option<PathBuf>,
        /// Optional path where a fresh baseline snapshot should be written.
        write_baseline: Option<PathBuf>,
        /// Enforce ratchet (`FAIL`/`XPASS`/regression returns non-zero).
        ratchet: bool,
        /// Zero-tolerance policy forbidding `XFAIL` and/or `SKIP` outcomes.
        tolerance: NonPassTolerance,
        /// Optional oracle compiler (`"cobc"` or `"gcobol"`).
        oracle: Option<String>,
        /// Worker thread count.
        jobs: usize,
        /// Optional test ID and feature-tag filter.
        filter: ManifestFilter,
        /// Optional cross-compilation target triple (`--target <triple>`).
        target_triple: Option<String>,
        /// WebAssembly execution runtime mode (`--wasm-runner <auto|wasmtime>`).
        wasm_runner: WasmRunnerMode,
        /// Optional explicit `--wasm-sysroot` directory forwarded to the compiler driver.
        wasm_sysroot: Option<PathBuf>,
        /// Optional user-mode execution wrapper (`--runner-wrapper <cmd>`).
        runner_wrapper: Option<RunnerWrapper>,
    },
    /// Execute a single test by ID from a bundle (used by `llvm-lit`).
    RunOne {
        /// Bundle file path.
        bundle: PathBuf,
        /// Canonical test identifier to execute.
        test_id: String,
        /// Optional cross-compilation target triple (`--target <triple>`).
        target_triple: Option<String>,
        /// WebAssembly execution runtime mode (`--wasm-runner <auto|wasmtime>`).
        wasm_runner: WasmRunnerMode,
        /// Optional explicit `--wasm-sysroot` directory forwarded to the compiler driver.
        wasm_sysroot: Option<PathBuf>,
        /// Optional user-mode execution wrapper (`--runner-wrapper <cmd>`).
        runner_wrapper: Option<RunnerWrapper>,
    },
    /// Execute bounds-checked or full-tree bundles and print the Markdown/JSON conformance scoreboard.
    Summary {
        /// Bundle file paths to execute and summarize.
        bundles: Vec<PathBuf>,
        /// Optional output Markdown file path.
        output: Option<PathBuf>,
        /// Optional output JSON file path.
        json_output: Option<PathBuf>,
        /// Optional path where a fresh baseline snapshot should also be written.
        write_baseline: Option<PathBuf>,
        /// Worker thread count.
        jobs: usize,
        /// Optional test ID and feature-tag filter.
        filter: ManifestFilter,
        /// Optional cross-compilation target triple (`--target <triple>`).
        target_triple: Option<String>,
        /// WebAssembly execution runtime mode (`--wasm-runner <auto|wasmtime>`).
        wasm_runner: WasmRunnerMode,
        /// Optional explicit `--wasm-sysroot` directory forwarded to the compiler driver.
        wasm_sysroot: Option<PathBuf>,
        /// Optional user-mode execution wrapper (`--runner-wrapper <cmd>`).
        runner_wrapper: Option<RunnerWrapper>,
    },
    /// Emit `llvm-lit` `.lit.test` wrapper files for a bundle.
    EmitLit {
        /// Input manifest bundle path.
        bundle: PathBuf,
        /// Destination directory for `.lit.test` files.
        out_dir: PathBuf,
    },
    /// Execute differential compiler & runtime benchmarks (`coblang` vs. `cobc` & `gcobol`).
    Benchmark(BenchmarkCliCommand),
}

/// Parses `coblang-test` command-line arguments into a [`RunnerCommand`].
///
/// # Arguments
///
/// * `args` - CLI arguments excluding `argv[0]`.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if subcommand or flag syntax is invalid.
pub fn parse_runner_cli(args: &[String]) -> Result<RunnerCommand> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err(CoblangError::InvalidCli {
            message: String::from("missing subcommand (expected run|run-one|summary|emit-lit)"),
        });
    };
    match sub {
        "--help" | "-h" | "help" => Ok(RunnerCommand::Help),
        "run" => parse_run_subcommand(args.get(1..).unwrap_or(&[])),
        "run-one" => parse_run_one_subcommand(args.get(1..).unwrap_or(&[])),
        "summary" => parse_summary_subcommand(args.get(1..).unwrap_or(&[])),
        "emit-lit" => parse_emit_lit_subcommand(args.get(1..).unwrap_or(&[])),
        "benchmark" => {
            let dot = PathBuf::from(".");
            let cwd = std::env::current_dir().unwrap_or(dot);
            Ok(RunnerCommand::Benchmark(parse_benchmark_cli(
                args.get(1..).unwrap_or(&[]),
                &cwd,
            )?))
        }
        other => Err(CoblangError::InvalidCli {
            message: format!("unknown coblang-test subcommand `{other}`"),
        }),
    }
}

/// Parses `coblang-test run` options.
///
/// # Arguments
///
/// * `args` - Arguments following `run`.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] on missing values or empty bundle list.
fn parse_run_subcommand(args: &[String]) -> Result<RunnerCommand> {
    let mut bundles = Vec::new();
    let mut baseline = None;
    let mut write_baseline = None;
    let mut ratchet = false;
    let mut tolerance = NonPassTolerance::BaselineAllowed;
    let mut oracle = None;
    let mut jobs = 8_usize;
    let mut filter = ManifestFilter::default();
    let mut cross = CrossTargetCliOptions::default();

    let mut i = 0;
    while let Some(arg) = args.get(i).map(String::as_str) {
        match arg {
            "--bundle" => {
                i += 1;
                bundles.push(PathBuf::from(req_arg(args, i, "--bundle")?));
            }
            "--bundle-dir" => {
                i += 1;
                let dir = PathBuf::from(req_arg(args, i, "--bundle-dir")?);
                collect_bundles_recursive(&dir, &mut bundles)?;
            }
            "--baseline" => {
                i += 1;
                baseline = Some(PathBuf::from(req_arg(args, i, "--baseline")?));
            }
            "--write-baseline" => {
                i += 1;
                write_baseline = Some(PathBuf::from(req_arg(args, i, "--write-baseline")?));
            }
            "--oracle" => {
                i += 1;
                oracle = Some(req_arg(args, i, "--oracle")?);
            }
            "--filter" => {
                i += 1;
                filter.id_substring = Some(req_arg(args, i, "--filter")?);
            }
            "--tag" => {
                i += 1;
                let raw = req_arg(args, i, "--tag")?;
                filter.required_tag = Some(parse_cli_feature_tag(&raw)?);
            }
            "--jobs" | "-j" => {
                i += 1;
                let raw = req_arg(args, i, "--jobs")?;
                jobs = raw
                    .parse::<usize>()
                    .map_err(|_err| CoblangError::InvalidCli {
                        message: format!("invalid --jobs count `{raw}`"),
                    })?;
            }
            flag => {
                if !try_parse_cross_target_flag(flag, args, &mut i, &mut cross)?
                    && !try_apply_ratchet_flag(flag, &mut ratchet, &mut tolerance)
                {
                    return Err(CoblangError::InvalidCli {
                        message: format!("unknown run option `{flag}`"),
                    });
                }
            }
        }
        i += 1;
    }
    if bundles.is_empty() {
        return Err(CoblangError::InvalidCli {
            message: String::from("at least one --bundle is required"),
        });
    }
    Ok(RunnerCommand::Run {
        bundles,
        baseline,
        write_baseline,
        ratchet,
        tolerance,
        oracle,
        jobs,
        filter,
        target_triple: cross.target_triple,
        wasm_runner: cross.wasm_runner,
        wasm_sysroot: cross.wasm_sysroot,
        runner_wrapper: cross.runner_wrapper,
    })
}

/// Applies `--ratchet`, `--require-zero-xfail`, `--require-zero-skip`, or `--require-all-pass` when matched.
///
/// # Arguments
///
/// * `flag` - Raw CLI flag token.
/// * `ratchet` - Destination ratchet activation slot.
/// * `tolerance` - Destination [`NonPassTolerance`] slot.
fn try_apply_ratchet_flag(
    flag: &str,
    ratchet: &mut bool,
    tolerance: &mut NonPassTolerance,
) -> bool {
    match flag {
        "--ratchet" => *ratchet = true,
        "--require-zero-xfail" => {
            *ratchet = true;
            *tolerance = tolerance.with_forbid_xfail();
        }
        "--require-zero-skip" => {
            *ratchet = true;
            *tolerance = tolerance.with_forbid_skip();
        }
        "--require-all-pass" => {
            *ratchet = true;
            *tolerance = NonPassTolerance::RequireAllPass;
        }
        _ => return false,
    }
    true
}

/// Parses separate or attached `--target`, `--wasm-runner`, `--wasm-sysroot`, and `--runner-wrapper` CLI flags.
///
/// # Arguments
///
/// * `flag` - Current CLI flag token at `*idx`.
/// * `args` - Full subcommand argument slice.
/// * `idx` - Current token index (advanced by `1` when a separate option value is consumed).
/// * `cross` - Destination [`CrossTargetCliOptions`] slot.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if an option value is missing, empty, or invalid.
fn try_parse_cross_target_flag(
    flag: &str,
    args: &[String],
    idx: &mut usize,
    cross: &mut CrossTargetCliOptions,
) -> Result<bool> {
    match flag {
        "--target" => {
            *idx += 1;
            cross.target_triple = Some(req_arg(args, *idx, "--target")?);
            return Ok(true);
        }
        "--wasm-runner" => {
            *idx += 1;
            cross.wasm_runner =
                WasmRunnerMode::parse_cli_value(&req_arg(args, *idx, "--wasm-runner")?)?;
            return Ok(true);
        }
        "--wasm-sysroot" => {
            *idx += 1;
            cross.wasm_sysroot = Some(PathBuf::from(req_arg(args, *idx, "--wasm-sysroot")?));
            return Ok(true);
        }
        "--runner-wrapper" => {
            *idx += 1;
            cross.runner_wrapper = Some(RunnerWrapper::parse_cli_value(&req_arg(
                args,
                *idx,
                "--runner-wrapper",
            )?)?);
            return Ok(true);
        }
        _ => {}
    }
    if let Some(val) = flag.strip_prefix("--target=") {
        let trimmed = val.trim();
        if trimmed.is_empty() {
            return Err(CoblangError::InvalidCli {
                message: String::from("empty value in `--target=`"),
            });
        }
        cross.target_triple = Some(String::from(trimmed));
        return Ok(true);
    }
    if let Some(val) = flag.strip_prefix("--wasm-runner=") {
        cross.wasm_runner = WasmRunnerMode::parse_cli_value(val)?;
        return Ok(true);
    }
    if let Some(val) = flag.strip_prefix("--wasm-sysroot=") {
        let trimmed = val.trim();
        if trimmed.is_empty() {
            return Err(CoblangError::InvalidCli {
                message: String::from("empty value in `--wasm-sysroot=`"),
            });
        }
        cross.wasm_sysroot = Some(PathBuf::from(trimmed));
        return Ok(true);
    }
    if let Some(val) = flag.strip_prefix("--runner-wrapper=") {
        cross.runner_wrapper = Some(RunnerWrapper::parse_cli_value(val)?);
        return Ok(true);
    }
    Ok(false)
}

/// Parses `coblang-test run-one --bundle <path> --id <id>`.
///
/// # Arguments
///
/// * `args` - Arguments following `run-one`.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `--bundle` or `--id` is missing.
fn parse_run_one_subcommand(args: &[String]) -> Result<RunnerCommand> {
    let mut bundle = None;
    let mut test_id = None;
    let mut cross = CrossTargetCliOptions::default();
    let mut i = 0;
    while let Some(arg) = args.get(i).map(String::as_str) {
        match arg {
            "--bundle" => {
                i += 1;
                bundle = Some(PathBuf::from(req_arg(args, i, "--bundle")?));
            }
            "--id" => {
                i += 1;
                test_id = Some(req_arg(args, i, "--id")?);
            }
            flag => {
                if !try_parse_cross_target_flag(flag, args, &mut i, &mut cross)? {
                    return Err(CoblangError::InvalidCli {
                        message: format!("unknown run-one option `{flag}`"),
                    });
                }
            }
        }
        i += 1;
    }
    let (Some(bundle), Some(test_id)) = (bundle, test_id) else {
        return Err(CoblangError::InvalidCli {
            message: String::from("run-one requires both --bundle and --id"),
        });
    };
    Ok(RunnerCommand::RunOne {
        bundle,
        test_id,
        target_triple: cross.target_triple,
        wasm_runner: cross.wasm_runner,
        wasm_sysroot: cross.wasm_sysroot,
        runner_wrapper: cross.runner_wrapper,
    })
}

/// Parses `coblang-test summary --bundle <path>... [--output <md>] [--jobs <n>]`.
///
/// # Arguments
///
/// * `args` - Arguments following `summary`.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if no `--bundle` is supplied or options are malformed.
fn parse_summary_subcommand(args: &[String]) -> Result<RunnerCommand> {
    let mut bundles = Vec::new();
    let mut output = None;
    let mut json_output = None;
    let mut write_baseline = None;
    let mut jobs = 8_usize;
    let mut filter = ManifestFilter::default();
    let mut cross = CrossTargetCliOptions::default();
    let mut i = 0;
    while let Some(arg) = args.get(i).map(String::as_str) {
        match arg {
            "--bundle" => {
                i += 1;
                bundles.push(PathBuf::from(req_arg(args, i, "--bundle")?));
            }
            "--bundle-dir" => {
                i += 1;
                let dir = PathBuf::from(req_arg(args, i, "--bundle-dir")?);
                collect_bundles_recursive(&dir, &mut bundles)?;
            }
            "--output" => {
                i += 1;
                output = Some(PathBuf::from(req_arg(args, i, "--output")?));
            }
            "--json" => {
                i += 1;
                json_output = Some(PathBuf::from(req_arg(args, i, "--json")?));
            }
            "--write-baseline" => {
                i += 1;
                write_baseline = Some(PathBuf::from(req_arg(args, i, "--write-baseline")?));
            }
            "--filter" => {
                i += 1;
                filter.id_substring = Some(req_arg(args, i, "--filter")?);
            }
            "--tag" => {
                i += 1;
                let raw = req_arg(args, i, "--tag")?;
                filter.required_tag = Some(parse_cli_feature_tag(&raw)?);
            }
            "--jobs" | "-j" => {
                i += 1;
                let raw = req_arg(args, i, "--jobs")?;
                jobs = raw
                    .parse::<usize>()
                    .map_err(|_err| CoblangError::InvalidCli {
                        message: format!("invalid --jobs count `{raw}`"),
                    })?;
            }
            flag => {
                if !try_parse_cross_target_flag(flag, args, &mut i, &mut cross)? {
                    return Err(CoblangError::InvalidCli {
                        message: format!("unknown summary option `{flag}`"),
                    });
                }
            }
        }
        i += 1;
    }
    if bundles.is_empty() {
        return Err(CoblangError::InvalidCli {
            message: String::from("summary requires at least one --bundle"),
        });
    }
    Ok(RunnerCommand::Summary {
        bundles,
        output,
        json_output,
        write_baseline,
        jobs,
        filter,
        target_triple: cross.target_triple,
        wasm_runner: cross.wasm_runner,
        wasm_sysroot: cross.wasm_sysroot,
        runner_wrapper: cross.runner_wrapper,
    })
}

/// Parses a [`FeatureTag`] from a `--tag` CLI argument.
///
/// # Arguments
///
/// * `raw` - Raw taxonomy tag string (e.g. `"stage:preprocess"`).
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `raw` is not a recognized [`FeatureTag`].
fn parse_cli_feature_tag(raw: &str) -> Result<FeatureTag> {
    FeatureTag::parse_token(raw, 0).map_err(|_err| CoblangError::InvalidCli {
        message: format!("unknown --tag `{raw}`"),
    })
}

/// Recursively collects sorted `*.bundle` paths under `dir`.
///
/// # Arguments
///
/// * `dir` - Root directory to traverse.
/// * `out` - Destination path vector.
///
/// # Errors
///
/// Returns [`CoblangError::Io`] if reading `dir` fails.
pub fn collect_bundles_recursive(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&cur)
            .and_then(Iterator::collect::<std::io::Result<Vec<_>>>)?
            .into_iter()
            .map(|e| e.path())
            .collect();
        entries.sort();
        for p in entries.into_iter().rev() {
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|e| e == "bundle") {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(())
}

/// Parses `coblang-test emit-lit --bundle <path> --out-dir <dir>`.
///
/// # Arguments
///
/// * `args` - Arguments following `emit-lit`.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `--bundle` or `--out-dir` is missing.
fn parse_emit_lit_subcommand(args: &[String]) -> Result<RunnerCommand> {
    let mut bundle = None;
    let mut out_dir = None;
    let mut i = 0;
    while let Some(arg) = args.get(i).map(String::as_str) {
        match arg {
            "--bundle" => {
                i += 1;
                bundle = Some(PathBuf::from(req_arg(args, i, "--bundle")?));
            }
            "--out-dir" => {
                i += 1;
                out_dir = Some(PathBuf::from(req_arg(args, i, "--out-dir")?));
            }
            flag => {
                return Err(CoblangError::InvalidCli {
                    message: format!("unknown emit-lit option `{flag}`"),
                });
            }
        }
        i += 1;
    }
    let (Some(bundle), Some(out_dir)) = (bundle, out_dir) else {
        return Err(CoblangError::InvalidCli {
            message: String::from("emit-lit requires both --bundle and --out-dir"),
        });
    };
    Ok(RunnerCommand::EmitLit { bundle, out_dir })
}

/// Extracts a required option argument at `idx`.
///
/// # Arguments
///
/// * `args` - Full option slice.
/// * `idx` - Value index.
/// * `flag` - Option flag name.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `idx >= args.len()`.
fn req_arg(args: &[String], idx: usize, flag: &str) -> Result<String> {
    args.get(idx)
        .cloned()
        .ok_or_else(|| CoblangError::InvalidCli {
            message: format!("missing value after `{flag}`"),
        })
}

/// Resolves an optional `--oracle` string into a [`CompilerBackend`].
///
/// # Arguments
///
/// * `oracle` - Optional oracle name (`None`, `Some("cobc")`, or `Some("gcobol")`).
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `oracle` is unrecognized.
pub fn resolve_oracle_backend(oracle: Option<&str>) -> Result<CompilerBackend> {
    let Some(name) = oracle else {
        return Ok(CompilerBackend::InProcessCompiler);
    };
    match name {
        "cobc" => Ok(CompilerBackend::External {
            compiler_bin: PathBuf::from("cobc"),
            cobcrun_bin: Some(PathBuf::from("cobcrun")),
            flavor: DriverFlavor::Cobc,
            diagnostic_policy: DiagnosticMessagePolicy::IgnoreMessagePattern,
            compile_timeout_ms: 30_000,
        }),
        "gcobol" => Ok(CompilerBackend::External {
            compiler_bin: PathBuf::from("gcobol"),
            cobcrun_bin: None,
            flavor: DriverFlavor::Gcobol,
            diagnostic_policy: DiagnosticMessagePolicy::IgnoreMessagePattern,
            compile_timeout_ms: 30_000,
        }),
        other => Err(CoblangError::InvalidCli {
            message: format!("unsupported --oracle `{other}` (expected cobc or gcobol)"),
        }),
    }
}

/// Policy controlling content-addressed [`SuiteResultCache`] reuse during CLI suite execution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CacheCliPolicy {
    /// Inspect `COBLANG_TEST_CACHE_DIR` when set; otherwise run uncached (default).
    #[default]
    AmbientEnv,
    /// Explicitly disable caching (`--no-cache`).
    Disabled,
    /// Enable content-addressed caching under the given directory (`--cache-dir <dir>`).
    Directory(PathBuf),
}

impl CacheCliPolicy {
    /// Resolves an active [`SuiteResultCache`] from `self`, `config`, `env_vars`, and `runner_exe`.
    ///
    /// # Arguments
    ///
    /// * `config` - Active [`RunnerConfig`].
    /// * `env_vars` - Ambient `(KEY, VALUE)` environment pairs.
    /// * `runner_exe` - Optional running `coblang-test` binary path.
    #[must_use]
    pub fn resolve_cache(
        &self,
        config: &RunnerConfig,
        env_vars: &[(String, String)],
        runner_exe: Option<&Path>,
    ) -> Option<SuiteResultCache> {
        let dir = match self {
            Self::Disabled => return None,
            Self::Directory(explicit) => explicit.clone(),
            Self::AmbientEnv => {
                let raw = env_vars
                    .iter()
                    .find(|(k, _)| k == "COBLANG_TEST_CACHE_DIR")
                    .map(|(_, v)| v.trim())
                    .filter(|v| !v.is_empty())?;
                PathBuf::from(raw)
            }
        };
        Some(SuiteResultCache::from_environment(
            dir, config, env_vars, runner_exe,
        ))
    }
}

/// Extracts `--no-cache` and `--cache-dir` / `--cache-dir=` flags from `args` prior to subcommand parsing.
///
/// Preserves non-cache flags verbatim (and stops stripping if the subcommand is `"benchmark"`).
///
/// # Arguments
///
/// * `args` - Raw CLI arguments excluding `argv[0]`.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `--cache-dir` lacks a non-empty directory value.
pub fn extract_cache_cli_policy(args: &[String]) -> Result<(Vec<String>, CacheCliPolicy)> {
    if args.first().is_some_and(|s| s == "benchmark") {
        return Ok((args.to_vec(), CacheCliPolicy::AmbientEnv));
    }
    let mut cleaned = Vec::with_capacity(args.len());
    let mut policy = CacheCliPolicy::AmbientEnv;
    let mut idx = 0_usize;
    while let Some(tok) = args.get(idx) {
        if tok == "--no-cache" {
            policy = CacheCliPolicy::Disabled;
        } else if tok == "--cache-dir" {
            idx += 1;
            let val = req_arg(args, idx, "--cache-dir")?;
            let trimmed = val.trim();
            if trimmed.is_empty() {
                return Err(CoblangError::InvalidCli {
                    message: String::from("empty value after `--cache-dir`"),
                });
            }
            policy = CacheCliPolicy::Directory(PathBuf::from(trimmed));
        } else if let Some(val) = tok.strip_prefix("--cache-dir=") {
            let trimmed = val.trim();
            if trimmed.is_empty() {
                return Err(CoblangError::InvalidCli {
                    message: String::from("empty value in `--cache-dir=`"),
                });
            }
            policy = CacheCliPolicy::Directory(PathBuf::from(trimmed));
        } else {
            cleaned.push(tok.clone());
        }
        idx += 1;
    }
    Ok((cleaned, policy))
}

/// Streams and executes `.bundle` files one at a time so decoded workspace file payloads are
/// dropped between bundles rather than retained across the entire multi-thousand-test suite.
///
/// # Arguments
///
/// * `paths` - Bundle file paths to read, filter, and execute sequentially per bundle.
/// * `filter` - Active [`ManifestFilter`].
/// * `cfg` - Active [`RunnerConfig`].
/// * `cache` - Optional content-addressed [`SuiteResultCache`].
///
/// # Errors
///
/// Propagates bundle I/O, manifest format, or runner execution errors.
fn execute_bundles_streaming(
    paths: &[PathBuf],
    filter: &ManifestFilter,
    cfg: &RunnerConfig,
    cache: Option<&SuiteResultCache>,
) -> Result<Vec<crate::engine::TestExecutionRecord>> {
    let mut records = Vec::new();
    for path in paths {
        let content = std::fs::read_to_string(path)?;
        let decoded = decode_manifest_bundle(&content)?;
        drop(content);
        let matching = filter.retain_matching(decoded);
        records.extend(execute_suite_parallel_cached(&matching, cfg, cache)?);
    }
    Ok(records)
}

/// Loads and concatenates [`TestManifest`] entries from a single bundle file.
///
/// # Arguments
///
/// * `path` - Bundle file path to read and decode.
///
/// # Errors
///
/// Propagates I/O or manifest format errors.
fn load_single_bundle(path: &Path) -> Result<Vec<TestManifest>> {
    let content = std::fs::read_to_string(path)?;
    decode_manifest_bundle(&content)
}

/// Executes an embedded `__cobc-shim` or `__cobcrun-shim` invocation when `args[0]` matches.
///
/// # Arguments
///
/// * `args` - Command-line arguments excluding `argv[0]`.
/// * `cwd` - Working directory for relative source/module paths.
/// * `env_vars` - Ambient `(KEY, VALUE)` environment pairs.
/// * `stdin` - Standard input stream.
/// * `stdout` - Standard output stream.
/// * `stderr` - Standard error stream.
///
/// # Returns
///
/// `Some(exit_code)` when `args` starts with `"__cobc-shim"` or `"__cobcrun-shim"`, or `None`.
pub fn try_run_embedded_shim(
    args: &[String],
    cwd: &Path,
    env_vars: &[(String, String)],
    stdin: &mut dyn std::io::Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Option<u8> {
    let first = args.first()?.as_str();
    let rest = args.get(1..).unwrap_or(&[]);
    match first {
        "__cobc-shim" => {
            let code = coblang_scaffold_driver::execute_compiler_driver_with_stdin(
                DriverFlavor::Cobc,
                rest,
                env_vars,
                cwd,
                stdin,
                stdout,
                stderr,
            );
            let _ignored = stdout.flush();
            let _ignored = stderr.flush();
            Some(code)
        }
        "__cobcrun-shim" => {
            let code = coblang_scaffold_driver::execute_cobcrun_driver(
                rest, env_vars, cwd, stdout, stderr,
            );
            let _ignored = stdout.flush();
            let _ignored = stderr.flush();
            Some(code)
        }
        _ => None,
    }
}

/// Executes a [`RunnerCommand`] writing output to `stdout`/`stderr` and returning an exit code.
///
/// # Arguments
///
/// * `args` - Command-line arguments excluding `argv[0]`.
/// * `sandbox_root` - Directory where temporary per-test sandboxes are created.
/// * `stdout` - Standard output stream.
/// * `stderr` - Standard error stream.
///
/// # Returns
///
/// Exit code (`0` on success, `1` on test/ratchet/runtime failure, `2` on CLI usage error).
pub fn run_cli<W1: Write, W2: Write>(
    args: &[String],
    sandbox_root: &Path,
    stdout: &mut W1,
    stderr: &mut W2,
) -> u8 {
    run_cli_dyn(args, sandbox_root, stdout, stderr)
}

/// Non-generic dynamic-dispatch implementation of [`run_cli`].
///
/// # Arguments
///
/// * `args` - CLI tokens after `argv[0]`.
/// * `sandbox_root` - Default sandbox directory when not overridden.
/// * `stdout` - Output stream for reports and status lines.
/// * `stderr` - Error stream for diagnostics.
fn run_cli_dyn(
    args: &[String],
    sandbox_root: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    let (cleaned_args, cache_policy) = match extract_cache_cli_policy(args) {
        Ok(pair) => pair,
        Err(err) => {
            let _ignored = write!(stderr, "coblang-test: error: {err}{LF}");
            return 2;
        }
    };
    let cmd = match parse_runner_cli(&cleaned_args) {
        Ok(c) => c,
        Err(err) => {
            let _ignored = write!(stderr, "coblang-test: error: {err}{LF}");
            return 2;
        }
    };
    match dispatch_command(cmd, sandbox_root, &cache_policy, stdout) {
        Ok(()) => 0,
        Err(err) => {
            let _ignored = write!(stderr, "coblang-test: {err}{LF}");
            1
        }
    }
}

/// Dispatches a parsed [`RunnerCommand`].
///
/// # Arguments
///
/// * `cmd` - Parsed runner command.
/// * `sandbox_root` - Sandbox base directory.
/// * `cache_policy` - Active [`CacheCliPolicy`].
/// * `stdout` - Standard output stream.
///
/// # Errors
///
/// Propagates execution, I/O, manifest, or ratchet errors.
fn dispatch_command(
    cmd: RunnerCommand,
    sandbox_root: &Path,
    cache_policy: &CacheCliPolicy,
    stdout: &mut dyn Write,
) -> Result<()> {
    let env_vars: Vec<(String, String)> = std::env::vars().collect();
    let cur_exe = std::env::current_exe().ok();
    match cmd {
        RunnerCommand::Help => {
            let _ignored = write!(
                stdout,
                "Usage: coblang-test <run|run-one|summary|emit-lit|benchmark> [options]{LF}"
            );
            Ok(())
        }
        RunnerCommand::Run {
            bundles,
            baseline,
            write_baseline,
            ratchet,
            tolerance,
            oracle,
            jobs,
            filter,
            target_triple,
            wasm_runner,
            wasm_sysroot,
            runner_wrapper,
        } => {
            let cross = CrossTargetCliOptions {
                target_triple,
                wasm_runner,
                wasm_sysroot,
                runner_wrapper,
            };
            let cfg = build_cli_runner_config(sandbox_root, oracle.as_deref(), cross, jobs)?;
            let cache = cache_policy.resolve_cache(&cfg, &env_vars, cur_exe.as_deref());
            let records = execute_bundles_streaming(&bundles, &filter, &cfg, cache.as_ref())?;
            if let Some(base_path) = &write_baseline {
                let snap = snapshot_expectations(&records);
                std::fs::write(base_path, encode_expectations(&snap))?;
            }
            if ratchet {
                enforce_run_ratchet(&records, baseline.as_deref(), &filter, tolerance)?;
            }
            let _ignored = write!(stdout, "Executed {} test(s).{LF}", records.len());
            Ok(())
        }
        RunnerCommand::RunOne {
            bundle,
            test_id,
            target_triple,
            wasm_runner,
            wasm_sysroot,
            runner_wrapper,
        } => {
            let cross = CrossTargetCliOptions {
                target_triple,
                wasm_runner,
                wasm_sysroot,
                runner_wrapper,
            };
            let cfg = build_cli_runner_config(sandbox_root, None, cross, 1)?;
            dispatch_run_one(&bundle, test_id, &cfg)
        }
        RunnerCommand::Summary {
            bundles,
            output,
            json_output,
            write_baseline,
            jobs,
            filter,
            target_triple,
            wasm_runner,
            wasm_sysroot,
            runner_wrapper,
        } => {
            let cross = CrossTargetCliOptions {
                target_triple,
                wasm_runner,
                wasm_sysroot,
                runner_wrapper,
            };
            let cfg = build_cli_runner_config(sandbox_root, None, cross, jobs)?;
            let cache = cache_policy.resolve_cache(&cfg, &env_vars, cur_exe.as_deref());
            let records = execute_bundles_streaming(&bundles, &filter, &cfg, cache.as_ref())?;
            persist_summary_outputs(
                &records,
                output.as_deref(),
                json_output.as_deref(),
                write_baseline.as_deref(),
                stdout,
            )
        }
        RunnerCommand::EmitLit { bundle, out_dir } => {
            let manifests = load_single_bundle(&bundle)?;
            let count = emit_lit_wrappers(&manifests, &bundle, &out_dir)?;
            let _ignored = write!(stdout, "Emitted {count} llvm-lit test wrapper(s).{LF}");
            Ok(())
        }
        RunnerCommand::Benchmark(bench_cmd) => dispatch_benchmark_subcommand(bench_cmd, stdout),
    }
}

/// Loads an optional expectation baseline and enforces the configured [`RatchetPolicy`].
///
/// # Arguments
///
/// * `records` - Executed test records.
/// * `baseline` - Optional baseline expectation file path.
/// * `filter` - Active [`ManifestFilter`] determining exact vs. filtered completeness.
/// * `tolerance` - Active [`NonPassTolerance`] rule.
///
/// # Errors
///
/// Propagates baseline I/O, format, or ratchet violations.
fn enforce_run_ratchet(
    records: &[crate::engine::TestExecutionRecord],
    baseline: Option<&Path>,
    filter: &ManifestFilter,
    tolerance: NonPassTolerance,
) -> Result<()> {
    let loaded = match baseline {
        Some(p) => Some(decode_expectations(&std::fs::read_to_string(p)?)?),
        None => None,
    };
    let completeness = if filter.is_unfiltered() {
        CompletenessPolicy::ExactSetParity
    } else {
        CompletenessPolicy::FilteredSubsetAllowed
    };
    verify_ratchet_with_policy(
        records,
        loaded.as_ref(),
        RatchetPolicy {
            completeness,
            tolerance,
        },
    )
}

/// Writes Markdown, JSON, and optional baseline TOML outputs for `RunnerCommand::Summary`.
///
/// # Arguments
///
/// * `records` - Executed test records.
/// * `output` - Optional Markdown output path.
/// * `json_output` - Optional JSON output path.
/// * `write_baseline` - Optional baseline `.toml` snapshot path.
/// * `stdout` - Output stream receiving the rendered Markdown scoreboard.
///
/// # Errors
///
/// Propagates file write errors.
fn persist_summary_outputs(
    records: &[crate::engine::TestExecutionRecord],
    output: Option<&Path>,
    json_output: Option<&Path>,
    write_baseline: Option<&Path>,
    stdout: &mut dyn Write,
) -> Result<()> {
    if let Some(base_path) = write_baseline {
        let snap = snapshot_expectations(records);
        std::fs::write(base_path, encode_expectations(&snap))?;
    }
    let md = render_summary_markdown(records);
    if let Some(path) = output {
        std::fs::write(path, &md)?;
    }
    if let Some(jpath) = json_output {
        std::fs::write(jpath, render_summary_json(records))?;
    }
    let _ignored = write!(stdout, "{md}");
    Ok(())
}

/// Executes a single test ID from `bundle` under `cfg` and verifies its ratchet status.
///
/// # Arguments
///
/// * `bundle` - Manifest bundle file path.
/// * `test_id` - Canonical test identifier.
/// * `cfg` - Active [`RunnerConfig`].
///
/// # Errors
///
/// Returns [`CoblangError::RunnerExecution`] if `test_id` is absent or ratchet verification fails.
fn dispatch_run_one(bundle: &Path, test_id: String, cfg: &RunnerConfig) -> Result<()> {
    let manifests = load_single_bundle(bundle)?;
    let selected: Vec<TestManifest> = manifests.into_iter().filter(|m| m.id == test_id).collect();
    if selected.is_empty() {
        return Err(CoblangError::RunnerExecution {
            test_id,
            message: String::from("test ID not found in bundle"),
        });
    }
    let records = execute_suite_parallel(&selected, cfg)?;
    verify_ratchet(&records, None)
}

/// Builds a [`RunnerConfig`] from CLI subcommand target/oracle/parallelism options.
///
/// # Arguments
///
/// * `sandbox_root` - Sandbox base directory.
/// * `oracle` - Optional external oracle (`"cobc"` or `"gcobol"`).
/// * `cross` - Cross-compilation target, WASM runner/sysroot, and `--runner-wrapper` settings.
/// * `jobs` - Worker thread count.
///
/// # Errors
///
/// Propagates backend resolution errors from [`resolve_runner_backend_with_wrapper`].
fn build_cli_runner_config(
    sandbox_root: &Path,
    oracle: Option<&str>,
    cross: CrossTargetCliOptions,
    jobs: usize,
) -> Result<RunnerConfig> {
    let caps = HostCapabilities::detect_for_target(cross.target_triple.as_deref());
    let backend = resolve_runner_backend_with_wrapper(
        oracle,
        cross.target_triple.as_deref(),
        cross.wasm_runner,
        cross.wasm_sysroot,
        cross.runner_wrapper,
    )?;
    let target_cc = std::env::var("COBLANG_TARGET_CC").ok();
    Ok(RunnerConfig {
        backend,
        sandbox_root: sandbox_root.to_path_buf(),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: crate::process::resolve_c_compiler_from_env(target_cc.as_deref()),
        capabilities: caps,
        jobs,
    })
}

/// Resolves `--oracle` or `--target` into the active [`CompilerBackend`] without a native wrapper.
///
/// # Arguments
///
/// * `oracle` - Optional external oracle (`"cobc"` or `"gcobol"`).
/// * `target_triple` - Optional cross-target triple (`"wasm32-wasip1"`, etc.).
/// * `wasm_runner` - Selected [`WasmRunnerMode`].
/// * `wasm_sysroot` - Optional `--wasm-sysroot` path.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `--oracle` and `--target` are both specified or `oracle` is unknown.
pub fn resolve_runner_backend(
    oracle: Option<&str>,
    target_triple: Option<&str>,
    wasm_runner: WasmRunnerMode,
    wasm_sysroot: Option<PathBuf>,
) -> Result<CompilerBackend> {
    resolve_runner_backend_with_wrapper(oracle, target_triple, wasm_runner, wasm_sysroot, None)
}

/// Resolves `--oracle` or `--target` (plus optional `--runner-wrapper`) into the active [`CompilerBackend`].
///
/// # Arguments
///
/// * `oracle` - Optional external oracle (`"cobc"` or `"gcobol"`).
/// * `target_triple` - Optional cross-target triple (`"wasm32-wasip1"`, `"s390x-unknown-linux-gnu"`, etc.).
/// * `wasm_runner` - Selected [`WasmRunnerMode`].
/// * `wasm_sysroot` - Optional `--wasm-sysroot` path.
/// * `runner_wrapper` - Optional [`RunnerWrapper`] for cross-ISA native execution.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `--oracle` and `--target` are both specified, if
/// `--runner-wrapper` is supplied without `--target`, or if `oracle` is unknown.
pub fn resolve_runner_backend_with_wrapper(
    oracle: Option<&str>,
    target_triple: Option<&str>,
    wasm_runner: WasmRunnerMode,
    wasm_sysroot: Option<PathBuf>,
    runner_wrapper: Option<RunnerWrapper>,
) -> Result<CompilerBackend> {
    if oracle.is_some() && target_triple.is_some() {
        return Err(CoblangError::InvalidCli {
            message: String::from("cannot combine `--oracle` with `--target`"),
        });
    }
    if runner_wrapper.is_some() && target_triple.is_none() {
        return Err(CoblangError::InvalidCli {
            message: String::from("`--runner-wrapper` requires `--target <triple>`"),
        });
    }
    if let Some(triple) = target_triple {
        return Ok(CompilerBackend::InProcessCrossTarget {
            target_triple: String::from(triple),
            wasm_runner,
            wasm_sysroot,
            runner_wrapper,
        });
    }
    resolve_oracle_backend(oracle)
}

/// Dispatches `coblang-test benchmark` to [`coblang_bench_runner`].
///
/// # Arguments
///
/// * `bench_cmd` - Parsed benchmark CLI command (`Help` or `Execute`).
/// * `stdout` - Output stream receiving usage text or the rendered benchmark summary.
///
/// # Errors
///
/// Propagates benchmark prerequisite, parity, `hyperfine`, or I/O errors.
fn dispatch_benchmark_subcommand(
    bench_cmd: BenchmarkCliCommand,
    stdout: &mut dyn Write,
) -> Result<()> {
    match bench_cmd {
        BenchmarkCliCommand::Help => {
            let _ignored = write!(stdout, "{}", bench_usage_text());
        }
        BenchmarkCliCommand::Execute(bench_args) => {
            let env = ToolSearchEnv::from_process_env();
            let fs = StdBenchmarkFs;
            let runner = StdBenchmarkProcessRunner;
            let report = run_benchmark_suite(&bench_args, &env, &fs, &runner)?;
            let _ignored = write!(
                stdout,
                "coblang-test benchmark: completed {} workload(s){LF}{LF}{}",
                report.rows.len(),
                report.rendered_table
            );
        }
        BenchmarkCliCommand::MergeReports(merge_args) => {
            let fs = StdBenchmarkFs;
            let merged = execute_merge_reports(&merge_args, &fs)?;
            let _ignored = write!(
                stdout,
                "coblang-test benchmark: merged {} platform report(s){LF}{LF}{}",
                merged.reports.len(),
                merged.release_markdown
            );
        }
    }
    Ok(())
}
