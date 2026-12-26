//! Parallel sandbox test execution engine, content-addressed cache, and oracle comparators.

use std::path::{Path, PathBuf};

use coblang_common::{CoblangError, DriverFlavor, FeatureTag, Result, SuiteId, TestOutcome};

use crate::capabilities::HostCapabilities;
use crate::matcher::DiagnosticMessagePolicy;

/// Upstream draft normalization, big-endian/ILP32 adaptation, and output/diagnostic comparators.
pub mod oracle_comparison;
/// Work-stealing parallel suite scheduler and SHA-256 content-addressed result cache.
pub mod scheduler;
/// In-process and external COBOL/C/WASM compile and binary execution step runner.
pub mod step_executor;

pub use oracle_comparison::{
    convert_le_dump_hex_lines_to_be, normalize_dump_file_started_by,
    normalize_upstream_draft_manifest, normalize_upstream_draft_manifest_for_target,
    normalize_upstream_draft_manifest_for_target_abi,
};
pub use scheduler::{
    SuiteResultCache, execute_single_test, execute_single_test_with_at_cache,
    execute_suite_parallel, execute_suite_parallel_cached, sha256_hex,
};
pub use step_executor::{
    build_cross_target_driver_cli_args, build_driver_cli_args, build_windows_run_env_from,
    enrich_cross_run_env, locate_cobcrun_shim, maybe_wrap_native_run_command_with_env,
    resolve_run_command_with_env,
};

/// Policy controlling temporary sandbox cleanup after test execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxRetention {
    /// Remove the per-test temporary sandbox directory unconditionally after classification.
    CleanAlways,
    /// Retain the per-test sandbox directory on disk when the test ends in [`TestOutcome::Fail`].
    PreserveOnFailure,
}

/// Runtime selector for executing WebAssembly artifacts during cross-target conformance runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WasmRunnerMode {
    /// Automatically detect `\0asm` binaries and execute them via `wasmtime`.
    #[default]
    Auto,
    /// Explicitly execute compiled WebAssembly artifacts via `wasmtime`.
    Wasmtime,
}

impl WasmRunnerMode {
    /// Parses `--wasm-runner <auto|wasmtime>` from a CLI string.
    ///
    /// # Arguments
    ///
    /// * `raw` - Raw `--wasm-runner` option value.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `raw` is not `"auto"` or `"wasmtime"`.
    pub fn parse_cli_value(raw: &str) -> Result<Self> {
        match raw.trim() {
            "auto" => Ok(Self::Auto),
            "wasmtime" => Ok(Self::Wasmtime),
            other => Err(CoblangError::InvalidCli {
                message: format!("unsupported --wasm-runner `{other}` (expected auto or wasmtime)"),
            }),
        }
    }
}

/// User-mode emulator or execution wrapper command (e.g. `qemu-s390x -L /usr/s390x-linux-gnu`)
/// prepended when launching cross-compiled native guest binaries (`--runner-wrapper`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerWrapper {
    /// Wrapper executable path or program name in `PATH` (e.g. `"qemu-i386"`).
    program: PathBuf,
    /// Fixed prefix flags forwarded before the guest executable path.
    prefix_args: Vec<String>,
}

impl RunnerWrapper {
    /// Parses a whitespace-delimited `--runner-wrapper` command specification.
    ///
    /// # Arguments
    ///
    /// * `raw` - Non-empty wrapper command string (e.g. `"qemu-s390x -L /usr/s390x-linux-gnu"`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] when `raw` contains no executable token.
    pub fn parse_cli_value(raw: &str) -> Result<Self> {
        let mut parts = raw.split_whitespace();
        let Some(first) = parts.next() else {
            return Err(CoblangError::InvalidCli {
                message: String::from("empty `--runner-wrapper` command"),
            });
        };
        Ok(Self {
            program: PathBuf::from(first),
            prefix_args: parts.map(String::from).collect(),
        })
    }

    /// Returns the wrapper executable path or binary name.
    #[must_use]
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// Returns fixed prefix arguments forwarded before the guest binary path.
    #[must_use]
    pub fn prefix_args(&self) -> &[String] {
        &self.prefix_args
    }

    /// Prepends `self` ahead of `(guest_bin, guest_args)` to produce `(wrapper_prog, wrapped_args)`.
    ///
    /// # Arguments
    ///
    /// * `guest_bin` - Cross-compiled target executable path.
    /// * `guest_args` - Command-line arguments forwarded to `guest_bin`.
    #[must_use]
    pub fn wrap_invocation(
        &self,
        guest_bin: &Path,
        guest_args: &[String],
    ) -> (PathBuf, Vec<String>) {
        let mut args = Vec::with_capacity(self.prefix_args.len() + 1 + guest_args.len());
        args.extend(self.prefix_args.iter().cloned());
        args.push(guest_bin.display().to_string());
        args.extend(guest_args.iter().cloned());
        (self.program.clone(), args)
    }

    /// Formats `self` back into a whitespace-joined command prefix string (e.g. `"qemu-s390x -L /usr/s390x-linux-gnu"`).
    #[must_use]
    pub fn to_command_string(&self) -> String {
        let mut out = self.program.display().to_string();
        for arg in &self.prefix_args {
            out.push(' ');
            out.push_str(arg);
        }
        out
    }

    /// Extracts any `-L <sysroot>` or `-L<sysroot>` guest dynamic-linker prefix directory from `self.prefix_args`.
    #[must_use]
    pub fn qemu_ld_prefix(&self) -> Option<&str> {
        let mut found = None;
        let mut i = 0_usize;
        while let Some(tok) = self.prefix_args.get(i) {
            if tok == "-L" {
                if let Some(dir) = self.prefix_args.get(i + 1) {
                    found = Some(dir.as_str());
                }
                i += 2;
            } else {
                if let Some(rest) = tok.strip_prefix("-L").filter(|s| !s.is_empty()) {
                    found = Some(rest);
                }
                i += 1;
            }
        }
        found
    }
}

/// Compiler backend used to execute COBOL compilation and `cobcrun` steps.
#[derive(Debug, Clone)]
pub enum CompilerBackend {
    /// Fast in-process zero-compiler dry-run scaffold driver (`execute_driver`).
    InProcessScaffold,
    /// In-process incremental `coblang` compiler pipeline (`execute_compiler_driver`).
    InProcessCompiler,
    /// In-process cross-target `coblang` compilation paired with target-dispatched execution (`wasmtime` or `--runner-wrapper`).
    InProcessCrossTarget {
        /// Cross-compilation target triple (e.g. `"wasm32-wasip1"` or `"s390x-unknown-linux-gnu"`).
        target_triple: String,
        /// WebAssembly runtime execution mode (`auto` or `wasmtime`).
        wasm_runner: WasmRunnerMode,
        /// Optional explicit `--wasm-sysroot` directory forwarded to the compiler driver.
        wasm_sysroot: Option<PathBuf>,
        /// Optional user-mode execution wrapper (`qemu-i386`, `qemu-s390x`, etc.) for cross-ISA native binaries.
        runner_wrapper: Option<RunnerWrapper>,
    },
    /// Out-of-process compiled `coblang` + `cobcrun-shim` binaries supporting incremental `XFAIL`s (`78`).
    CoblangCompiled {
        /// Path to the compiled `coblang` binary.
        compiler_bin: PathBuf,
        /// Path to the compiled `cobcrun` / `cobcrun-shim` binary.
        cobcrun_bin: PathBuf,
        /// Timeout in milliseconds per compiler invocation.
        compile_timeout_ms: u64,
    },
    /// External compiler executable (`coblang`, `cobc`, `gcobol`, or canary mock compiler).
    External {
        /// Path to the COBOL compiler binary.
        compiler_bin: PathBuf,
        /// Optional path to `cobcrun` binary for dynamic module steps.
        cobcrun_bin: Option<PathBuf>,
        /// CLI flag convention spoken by `compiler_bin`.
        flavor: DriverFlavor,
        /// Policy governing whether `ExpectedDiagnostic::message_pattern` regexes must match verbatim.
        diagnostic_policy: DiagnosticMessagePolicy,
        /// Timeout in milliseconds per compiler invocation.
        compile_timeout_ms: u64,
    },
}

/// Configuration controlling sandbox creation, parallelism, capabilities, and backend selection.
#[derive(Debug, Clone)]
pub struct RunnerConfig {
    /// Selected COBOL compiler backend.
    pub backend: CompilerBackend,
    /// Root directory under which per-test temporary sandboxes are created.
    pub sandbox_root: PathBuf,
    /// Sandbox directory cleanup policy after test completion.
    pub sandbox_retention: SandboxRetention,
    /// Host C compiler path/name used for `TestStep::CompileC` steps.
    pub c_compiler: PathBuf,
    /// Host/target capability set used to evaluate `required_capabilities`.
    pub capabilities: HostCapabilities,
    /// Number of parallel worker threads (`1` runs sequentially).
    pub jobs: usize,
}

/// Final execution result record for a single `TestManifest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestExecutionRecord {
    /// Canonical test identifier.
    pub id: String,
    /// Suite namespace.
    pub suite: SuiteId,
    /// Final classified [`TestOutcome`].
    pub outcome: TestOutcome,
    /// Human-readable explanation when `outcome != Pass`.
    pub detail: String,
    /// Copy of taxonomy tags from the manifest for summary aggregation.
    pub feature_tags: Vec<FeatureTag>,
}

/// Internal outcome of running all pipeline steps prior to `XFAIL` classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawStepDisposition {
    /// All compile and runtime steps satisfied their assertions.
    Passed,
    /// Step signaled GNU Autotest runtime skip (`exit 77`).
    Skipped(String),
    /// Driver returned deterministic `EXIT_UNIMPLEMENTED` (`78`).
    Unimplemented(String),
    /// Normal compile or runtime assertion mismatch (eligible for `XFAIL` if marked).
    AssertionFailed(String),
    /// Hard failure (signal crash or timeout) that MUST always report `FAIL` even if marked `XFAIL`.
    HardCrashOrTimeout(String),
}

/// Hard upper bound on concurrent runner worker threads to prevent host memory exhaustion.
pub const MAX_RUNNER_JOBS: usize = 16;
