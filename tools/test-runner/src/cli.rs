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
    CompilerBackend, RunnerConfig, SandboxRetention, WasmRunnerMode, execute_suite_parallel,
};
use crate::matcher::DiagnosticMessagePolicy;
use crate::ratchet::{
    decode_expectations, emit_lit_wrappers, encode_expectations, render_summary_json,
    render_summary_markdown, snapshot_expectations, verify_ratchet,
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
            let cwd = std::env::current_dir().unwrap_or(PathBuf::from("."));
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
    let mut oracle = None;
    let mut jobs = 8_usize;
    let mut filter = ManifestFilter::default();
    let mut target_triple = None;
    let mut wasm_runner = WasmRunnerMode::Auto;
    let mut wasm_sysroot = None;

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
            "--ratchet" => ratchet = true,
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
                jobs = raw.parse::<usize>().map_err(|_| CoblangError::InvalidCli {
                    message: format!("invalid --jobs count `{raw}`"),
                })?;
            }
            "--target" => {
                i += 1;
                target_triple = Some(req_arg(args, i, "--target")?);
            }
            "--wasm-runner" => {
                i += 1;
                wasm_runner = WasmRunnerMode::parse_cli_value(&req_arg(args, i, "--wasm-runner")?)?;
            }
            "--wasm-sysroot" => {
                i += 1;
                wasm_sysroot = Some(PathBuf::from(req_arg(args, i, "--wasm-sysroot")?));
            }
            flag => {
                if !try_parse_attached_target_flag(
                    flag,
                    &mut target_triple,
                    &mut wasm_runner,
                    &mut wasm_sysroot,
                )? {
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
        oracle,
        jobs,
        filter,
        target_triple,
        wasm_runner,
        wasm_sysroot,
    })
}

/// Parses attached `--target=<v>`, `--wasm-runner=<v>`, and `--wasm-sysroot=<v>` CLI tokens.
///
/// # Arguments
///
/// * `flag` - Raw CLI flag token.
/// * `target_triple` - Destination cross-target triple slot.
/// * `wasm_runner` - Destination [`WasmRunnerMode`] slot.
/// * `wasm_sysroot` - Destination `--wasm-sysroot` path slot.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if an attached value is empty or invalid.
fn try_parse_attached_target_flag(
    flag: &str,
    target_triple: &mut Option<String>,
    wasm_runner: &mut WasmRunnerMode,
    wasm_sysroot: &mut Option<PathBuf>,
) -> Result<bool> {
    if let Some(val) = flag.strip_prefix("--target=") {
        let trimmed = val.trim();
        if trimmed.is_empty() {
            return Err(CoblangError::InvalidCli {
                message: String::from("empty value in `--target=`"),
            });
        }
        *target_triple = Some(String::from(trimmed));
        return Ok(true);
    }
    if let Some(val) = flag.strip_prefix("--wasm-runner=") {
        *wasm_runner = WasmRunnerMode::parse_cli_value(val)?;
        return Ok(true);
    }
    if let Some(val) = flag.strip_prefix("--wasm-sysroot=") {
        let trimmed = val.trim();
        if trimmed.is_empty() {
            return Err(CoblangError::InvalidCli {
                message: String::from("empty value in `--wasm-sysroot=`"),
            });
        }
        *wasm_sysroot = Some(PathBuf::from(trimmed));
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
    let mut target_triple = None;
    let mut wasm_runner = WasmRunnerMode::Auto;
    let mut wasm_sysroot = None;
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
            "--target" => {
                i += 1;
                target_triple = Some(req_arg(args, i, "--target")?);
            }
            "--wasm-runner" => {
                i += 1;
                wasm_runner = WasmRunnerMode::parse_cli_value(&req_arg(args, i, "--wasm-runner")?)?;
            }
            "--wasm-sysroot" => {
                i += 1;
                wasm_sysroot = Some(PathBuf::from(req_arg(args, i, "--wasm-sysroot")?));
            }
            flag => {
                if !try_parse_attached_target_flag(
                    flag,
                    &mut target_triple,
                    &mut wasm_runner,
                    &mut wasm_sysroot,
                )? {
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
        target_triple,
        wasm_runner,
        wasm_sysroot,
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
    let mut target_triple = None;
    let mut wasm_runner = WasmRunnerMode::Auto;
    let mut wasm_sysroot = None;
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
                jobs = raw.parse::<usize>().map_err(|_| CoblangError::InvalidCli {
                    message: format!("invalid --jobs count `{raw}`"),
                })?;
            }
            "--target" => {
                i += 1;
                target_triple = Some(req_arg(args, i, "--target")?);
            }
            "--wasm-runner" => {
                i += 1;
                wasm_runner = WasmRunnerMode::parse_cli_value(&req_arg(args, i, "--wasm-runner")?)?;
            }
            "--wasm-sysroot" => {
                i += 1;
                wasm_sysroot = Some(PathBuf::from(req_arg(args, i, "--wasm-sysroot")?));
            }
            flag => {
                if !try_parse_attached_target_flag(
                    flag,
                    &mut target_triple,
                    &mut wasm_runner,
                    &mut wasm_sysroot,
                )? {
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
        target_triple,
        wasm_runner,
        wasm_sysroot,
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
    FeatureTag::parse_token(raw, 0).map_err(|_| CoblangError::InvalidCli {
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
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        entries.push(entry?.path());
    }
    entries.sort();
    for p in entries {
        if p.is_dir() {
            collect_bundles_recursive(&p, out)?;
        } else if p.extension().is_some_and(|e| e == "bundle") {
            out.push(p);
        }
    }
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

/// Streams and executes `.bundle` files one at a time so decoded workspace file payloads are
/// dropped between bundles rather than retained across the entire multi-thousand-test suite.
///
/// # Arguments
///
/// * `paths` - Bundle file paths to read, filter, and execute sequentially per bundle.
/// * `filter` - Active [`ManifestFilter`].
/// * `cfg` - Active [`RunnerConfig`].
///
/// # Errors
///
/// Propagates bundle I/O, manifest format, or runner execution errors.
fn execute_bundles_streaming(
    paths: &[PathBuf],
    filter: &ManifestFilter,
    cfg: &RunnerConfig,
) -> Result<Vec<crate::engine::TestExecutionRecord>> {
    let mut records = Vec::new();
    for path in paths {
        let content = std::fs::read_to_string(path)?;
        let decoded = decode_manifest_bundle(&content)?;
        drop(content);
        let matching = filter.retain_matching(decoded);
        records.extend(execute_suite_parallel(&matching, cfg)?);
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
            let _ = stdout.flush();
            let _ = stderr.flush();
            Some(code)
        }
        "__cobcrun-shim" => {
            let code = coblang_scaffold_driver::execute_cobcrun_driver(
                rest, env_vars, cwd, stdout, stderr,
            );
            let _ = stdout.flush();
            let _ = stderr.flush();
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
    let cmd = match parse_runner_cli(args) {
        Ok(c) => c,
        Err(err) => {
            let _ = write!(stderr, "coblang-test: error: {err}{LF}");
            return 2;
        }
    };
    match dispatch_command(cmd, sandbox_root, stdout) {
        Ok(()) => 0,
        Err(err) => {
            let _ = write!(stderr, "coblang-test: {err}{LF}");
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
/// * `stdout` - Standard output stream.
///
/// # Errors
///
/// Propagates execution, I/O, manifest, or ratchet errors.
fn dispatch_command<W: Write>(
    cmd: RunnerCommand,
    sandbox_root: &Path,
    stdout: &mut W,
) -> Result<()> {
    match cmd {
        RunnerCommand::Help => {
            let _ = write!(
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
            oracle,
            jobs,
            filter,
            target_triple,
            wasm_runner,
            wasm_sysroot,
        } => {
            let cfg = build_cli_runner_config(
                sandbox_root,
                oracle.as_deref(),
                target_triple.as_deref(),
                wasm_runner,
                wasm_sysroot,
                jobs,
            )?;
            let records = execute_bundles_streaming(&bundles, &filter, &cfg)?;
            if let Some(base_path) = &write_baseline {
                let snap = snapshot_expectations(&records);
                std::fs::write(base_path, encode_expectations(&snap))?;
            }
            if ratchet {
                let loaded = match &baseline {
                    Some(p) => Some(decode_expectations(&std::fs::read_to_string(p)?)?),
                    None => None,
                };
                verify_ratchet(&records, loaded.as_ref())?;
            }
            let _ = write!(stdout, "Executed {} test(s).{LF}", records.len());
            Ok(())
        }
        RunnerCommand::RunOne {
            bundle,
            test_id,
            target_triple,
            wasm_runner,
            wasm_sysroot,
        } => {
            let cfg = build_cli_runner_config(
                sandbox_root,
                None,
                target_triple.as_deref(),
                wasm_runner,
                wasm_sysroot,
                1,
            )?;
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
        } => {
            let cfg = build_cli_runner_config(
                sandbox_root,
                None,
                target_triple.as_deref(),
                wasm_runner,
                wasm_sysroot,
                jobs,
            )?;
            let records = execute_bundles_streaming(&bundles, &filter, &cfg)?;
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
            let _ = write!(stdout, "Emitted {count} llvm-lit test wrapper(s).{LF}");
            Ok(())
        }
        RunnerCommand::Benchmark(bench_cmd) => dispatch_benchmark_subcommand(bench_cmd, stdout),
    }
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
fn persist_summary_outputs<W: Write>(
    records: &[crate::engine::TestExecutionRecord],
    output: Option<&Path>,
    json_output: Option<&Path>,
    write_baseline: Option<&Path>,
    stdout: &mut W,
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
    let _ = write!(stdout, "{md}");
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
/// * `target_triple` - Optional cross-compilation target triple.
/// * `wasm_runner` - Selected [`WasmRunnerMode`].
/// * `wasm_sysroot` - Optional `--wasm-sysroot` directory.
/// * `jobs` - Worker thread count.
///
/// # Errors
///
/// Propagates backend resolution errors from [`resolve_runner_backend`].
fn build_cli_runner_config(
    sandbox_root: &Path,
    oracle: Option<&str>,
    target_triple: Option<&str>,
    wasm_runner: WasmRunnerMode,
    wasm_sysroot: Option<PathBuf>,
    jobs: usize,
) -> Result<RunnerConfig> {
    let backend = resolve_runner_backend(oracle, target_triple, wasm_runner, wasm_sysroot)?;
    Ok(RunnerConfig {
        backend,
        sandbox_root: sandbox_root.to_path_buf(),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: crate::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_for_target(target_triple),
        jobs,
    })
}

/// Resolves `--oracle` or `--target` into the active [`CompilerBackend`].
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
    if oracle.is_some() && target_triple.is_some() {
        return Err(CoblangError::InvalidCli {
            message: String::from("cannot combine `--oracle` with `--target`"),
        });
    }
    if let Some(triple) = target_triple {
        return Ok(CompilerBackend::InProcessCrossTarget {
            target_triple: String::from(triple),
            wasm_runner,
            wasm_sysroot,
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
fn dispatch_benchmark_subcommand<W: Write>(
    bench_cmd: BenchmarkCliCommand,
    stdout: &mut W,
) -> Result<()> {
    match bench_cmd {
        BenchmarkCliCommand::Help => {
            let _ = write!(stdout, "{}", bench_usage_text());
            Ok(())
        }
        BenchmarkCliCommand::Execute(bench_args) => {
            let env = ToolSearchEnv::from_process_env();
            let fs = StdBenchmarkFs;
            let runner = StdBenchmarkProcessRunner;
            let report = run_benchmark_suite(&bench_args, &env, &fs, &runner)?;
            let _ = write!(
                stdout,
                "coblang-test benchmark: completed {} workload(s){LF}{LF}{}",
                report.rows.len(),
                report.rendered_table
            );
            Ok(())
        }
        BenchmarkCliCommand::MergeReports(merge_args) => {
            let fs = StdBenchmarkFs;
            let merged = execute_merge_reports(&merge_args, &fs)?;
            let _ = write!(
                stdout,
                "coblang-test benchmark: merged {} platform report(s){LF}{LF}{}",
                merged.reports.len(),
                merged.release_markdown
            );
            Ok(())
        }
    }
}
