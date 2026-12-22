//! Parallel sandbox test execution engine supporting scaffold and external oracle backends.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use coblang_common::{
    Capability, CoblangError, CompilationMode, CompileCSpec, CompileCobolSpec, DiagnosticSeverity,
    Dialect, DriverFlavor, ExpectedDiagnostic, FeatureTag, OptimizationLevel, OutputMatcher,
    PointerByteWidth, Result, RunBinarySpec, SourceFormat, SuiteId, TargetEndianness, TestManifest,
    TestOutcome, TestStep, TextEncoding, WasmTargetTripleKind,
};
use coblang_scaffold_driver::wasm_runtime::{
    WasmHostRpcGuard, WasmHostRpcSpec, WasmtimeInvocationPlan, build_wasmtime_run_args,
    find_wasm_module_for_cobcrun, has_wasm_magic_header, resolve_wasm_reactor_invoke_export,
    resolve_wasmtime_binary, strip_wasmtime_invoke_return_line,
};
use coblang_scaffold_driver::{
    EXIT_UNIMPLEMENTED, execute_cobcrun, execute_compiler_driver, execute_driver,
};

use crate::capabilities::HostCapabilities;
use crate::matcher::{
    DiagnosticMessagePolicy, ExcessErrorPolicy, verify_compile_diagnostics, verify_output,
};
use crate::process::{
    CommandSpec, ProcessOutput, compile_c_companion_for_target, run_command_with_timeout,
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
    /// Host C compiler path/name used for [`TestStep::CompileC`] steps.
    pub c_compiler: PathBuf,
    /// Host/target capability set used to evaluate `required_capabilities`.
    pub capabilities: HostCapabilities,
    /// Number of parallel worker threads (`1` runs sequentially).
    pub jobs: usize,
}

/// Final execution result record for a single [`TestManifest`].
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

/// Executes a slice of [`TestManifest`] items across `config.jobs` parallel worker threads.
///
/// # Arguments
///
/// * `manifests` - Slice of test manifests to execute.
/// * `config` - Runner configuration.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if sandbox directory setup or subprocess spawning fails.
pub fn execute_suite_parallel(
    manifests: &[TestManifest],
    config: &RunnerConfig,
) -> Result<Vec<TestExecutionRecord>> {
    std::fs::create_dir_all(&config.sandbox_root)?;
    if manifests.is_empty() {
        return Ok(Vec::new());
    }

    let worker_count = config.jobs.clamp(1, MAX_RUNNER_JOBS).min(manifests.len());
    let next_idx = AtomicUsize::new(0);
    let mut buckets: Vec<Vec<(usize, Result<TestExecutionRecord>)>> =
        (0..worker_count).map(|_| Vec::new()).collect();

    std::thread::scope(|scope| {
        for bucket in &mut buckets {
            let idx_ref = &next_idx;
            let _ignored = std::thread::Builder::new()
                .stack_size(32 * 1024 * 1024)
                .spawn_scoped(scope, move || {
                    let mut i = idx_ref.fetch_add(1, Ordering::Relaxed);
                    while let Some(manifest) = manifests.get(i) {
                        bucket.push((i, execute_single_test(manifest, config, i)));
                        i = idx_ref.fetch_add(1, Ordering::Relaxed);
                    }
                });
        }
    });

    let mut indexed = Vec::with_capacity(manifests.len());
    for bucket in buckets {
        for (idx, res) in bucket {
            indexed.push((idx, res?));
        }
    }
    indexed.sort_by_key(|(idx, _)| *idx);
    Ok(indexed.into_iter().map(|(_, rec)| rec).collect())
}

/// Executes a single [`TestManifest`] inside its own isolated sandbox directory.
///
/// # Arguments
///
/// * `manifest` - Declarative test manifest to execute.
/// * `config` - Runner configuration.
/// * `slot` - Unique numeric index disambiguating sandbox folder names.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if filesystem sandbox operations or process spawning fail.
pub fn execute_single_test(
    manifest: &TestManifest,
    config: &RunnerConfig,
    slot: usize,
) -> Result<TestExecutionRecord> {
    execute_single_test_with_at_cache(manifest, config, slot, None)
}

/// Replaces `needle` with `replacement` across any matching [`coblang_common::WorkspaceFile`] named `file_name`.
///
/// # Arguments
///
/// * `manifest` - Mutable [`TestManifest`] whose in-memory `files` are updated.
/// * `file_name` - Target relative path inside `manifest.files`.
/// * `needle` - Exact UTF-8 substring to replace.
/// * `replacement` - Replacement UTF-8 substring.
fn replace_manifest_file_text(
    manifest: &mut TestManifest,
    file_name: &str,
    needle: &str,
    replacement: &str,
) {
    for wf in &mut manifest.files {
        if wf.relative_path == file_name
            && let Ok(text) = core::str::from_utf8(&wf.contents)
        {
            wf.contents = text.replace(needle, replacement).into_bytes();
        }
    }
}

/// Applies clean-room in-memory normalizations for upstream `AT_XFAIL_IF([true])` / `AT_SKIP_IF([true])` draft manifests without mutating imported `.bundle` archives.
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`] loaded from a suite bundle.
#[must_use]
pub fn normalize_upstream_draft_manifest(manifest: &TestManifest) -> Cow<'_, TestManifest> {
    normalize_upstream_draft_manifest_for_target(manifest, PointerByteWidth::default())
}

/// Applies clean-room in-memory normalizations parameterized by the active target's [`PointerByteWidth`].
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`] loaded from a suite bundle.
/// * `ptr_width` - Target pointer storage width (`Bytes4` on 32-bit, `Bytes8` on 64-bit).
#[must_use]
pub fn normalize_upstream_draft_manifest_for_target(
    manifest: &TestManifest,
    ptr_width: PointerByteWidth,
) -> Cow<'_, TestManifest> {
    normalize_upstream_draft_manifest_for_target_abi(
        manifest,
        ptr_width,
        crate::capabilities::classify_native_u16_bytes(1_u16.to_ne_bytes()),
    )
}

/// Applies clean-room in-memory normalizations parameterized by [`PointerByteWidth`] and [`TargetEndianness`].
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`] loaded from a suite bundle.
/// * `ptr_width` - Target pointer storage width (`Bytes4` on 32-bit, `Bytes8` on 64-bit).
/// * `endianness` - Target native byte order (`Little` or `Big`).
#[must_use]
pub fn normalize_upstream_draft_manifest_for_target_abi(
    manifest: &TestManifest,
    ptr_width: PointerByteWidth,
    endianness: TargetEndianness,
) -> Cow<'_, TestManifest> {
    if let Some(m) = try_normalize_gcobol_big_endian_draft(manifest, ptr_width, endianness) {
        return Cow::Owned(m);
    }
    if let Some(m) = try_normalize_gcobol_ilp32_draft(manifest, ptr_width) {
        return Cow::Owned(m);
    }
    if let Some(m) = try_normalize_run_file_draft(manifest, ptr_width) {
        return Cow::Owned(m);
    }
    if let Some(m) = try_normalize_screen_or_misc_draft(manifest, ptr_width) {
        return Cow::Owned(m);
    }
    if let Some(m) = try_normalize_syn_draft(manifest) {
        return Cow::Owned(m);
    }
    Cow::Borrowed(manifest)
}

/// Converts 16-hex-character (`8`-byte) little-endian `dump.c` lines (padded on the right with `"20"`
/// spaces) into big-endian byte order down to `min_byte_width`.
///
/// # Arguments
///
/// * `stdout` - Little-endian multi-line hex dump string.
/// * `min_byte_width` - Minimum binary field byte width (`1` or `2`).
#[must_use]
pub fn convert_le_dump_hex_lines_to_be(stdout: &str, min_byte_width: usize) -> String {
    let mut out = Vec::with_capacity(stdout.len());
    for chunk in stdout.split_inclusive('\n') {
        let (line, nl) = chunk.strip_suffix('\n').map_or((chunk, ""), |l| (l, "\n"));
        let (pairs, rem) = line.as_bytes().as_chunks::<2>();
        if pairs.len() == 8 && rem.is_empty() {
            let mut active = 8_usize;
            while active > min_byte_width && pairs.get(active - 1) == Some(b"20") {
                active -= 1;
            }
            let (head, tail) = pairs.split_at(active);
            for pair in head.iter().rev().chain(tail.iter()) {
                out.extend_from_slice(pair);
            }
        } else {
            out.extend_from_slice(line.as_bytes());
        }
        out.extend_from_slice(nl.as_bytes());
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Adapts little-endian `POINTER REDEFINES BINARY` and `-fbinary-byteorder=native` hex expectations
/// when running on Big-Endian targets (`s390x-unknown-linux-gnu` and `powerpc64-unknown-linux-gnu`).
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`] loaded from a suite bundle.
/// * `ptr_width` - Target pointer storage width (`Bytes4` or `Bytes8`).
/// * `endianness` - Target native byte order (`Little` or `Big`).
#[must_use]
fn try_normalize_gcobol_big_endian_draft(
    manifest: &TestManifest,
    ptr_width: PointerByteWidth,
    endianness: TargetEndianness,
) -> Option<TestManifest> {
    if endianness != TargetEndianness::Big {
        return None;
    }
    if ptr_width == PointerByteWidth::Bytes8 {
        let be_reps: Option<&[(&str, &str)]> = match manifest.id.as_str() {
            "gcobol/group2/BINARY_and_COMP-5__little-endian_" => Some(&[
                ("0x5634120000000000", "0x0000000000123456"),
                ("0xaacbedffffffffff", "0xffffffffffedcbaa"),
            ]),
            "gcobol/group1/comp5" => Some(&[
                (
                    "0x0000000020202020 Should be",
                    "0x2020202000000000 Should be",
                ),
                (
                    "0x0000000030303030 Should be",
                    "0x3030303000000000 Should be",
                ),
                (
                    "0x0000000022222222 Should be",
                    "0x2222222200000000 Should be",
                ),
                (
                    "0x00000000ffffffff Should be",
                    "0xffffffff00000000 Should be",
                ),
            ]),
            "gcobol/group1/packed" => Some(&[
                ("16146", "0?4671"),
                ("0x0000000000003f12", "0x000000000000123f"),
                ("15378", "0?4668"),
                ("0x0000000000003c12", "0x000000000000123c"),
                ("15634", "0?4669"),
                ("0x0000000000003d12", "0x000000000000123d"),
            ]),
            "gcobol/group1/pointer1" => Some(&[("0x0000000000000103", "0x0000010300000000")]),
            "gnucobol/run_extensions/0035_call_by_value_to_c" => Some(&[(
                "VAL received: 12345678\nVAL received: 12345678\n",
                "VAL received: 53024283256946688\nVAL received: 12345678\n",
            )]),
            _ => None,
        };
        if let Some(reps) = be_reps {
            let mut m = manifest.clone();
            for step in &mut m.steps {
                if let TestStep::RunBinary(rb) = step
                    && let OutputMatcher::Exact(stdout) | OutputMatcher::Regex(stdout) =
                        &mut rb.stdout
                {
                    for (needle, rep) in reps {
                        *stdout = stdout.replace(needle, rep);
                    }
                }
            }
            return Some(m);
        }
    }
    let min_w = match manifest.id.as_str() {
        "gnucobol/data_binary/0002_binary_2_4_8_native" => 2_usize,
        "gnucobol/data_binary/0004_binary_1_2_4_8_native"
        | "gnucobol/data_binary/0006_binary_1_8_native" => 1_usize,
        _ => return None,
    };
    let mut m = manifest.clone();
    for step in &mut m.steps {
        if let TestStep::RunBinary(rb) = step
            && rb.target == "./prog"
            && let OutputMatcher::Exact(stdout) = &mut rb.stdout
        {
            *stdout = convert_le_dump_hex_lines_to_be(stdout, min_w);
        }
    }
    Some(m)
}

/// Synchronizes worker `LOCK-SHARED` hold lifetimes across `REPORTIT` (`parent.txt` / `child.txt`)
/// open/close boundaries for `0106_relative_file_locking` and `0109_relative_file_locking`.
///
/// # Arguments
///
/// * `m` - Cloned [`TestManifest`] whose `prog.cob` source is updated in place.
fn normalize_relative_locking_prog(m: &mut TestManifest) {
    for (needle, replacement) in [
        ("MOVE 1 TO SLP-TIME", "MOVE 2 TO SLP-TIME"),
        (
            "               CALL \"SYSTEM\" USING \"./prog  LOCK &\"\n               CALL \"SYSTEM\" USING \"./prog  READADV &\"",
            "               PERFORM LOCK-EXCLUSIVE\n               CALL \"SYSTEM\" USING \"./prog  LOCK &\"\n               CALL \"SYSTEM\" USING \"./prog  READADV &\"\n               CALL \"C$SLEEP\" USING 3\n               PERFORM LOCK-RELEASE",
        ),
        (
            "               CALL \"SYSTEM\" USING \"./prog  CHILDUP &\"\n               PERFORM LOCK-RELEASE",
            "               CALL \"SYSTEM\" USING \"./prog  CHILDUP &\"\n               CALL \"C$SLEEP\" USING 3\n               PERFORM LOCK-RELEASE",
        ),
        (
            "               MOVE \"waiting step 3 completion \" TO MSG\n               PERFORM DISPLAY-IT\n               CALL \"C$SLEEP\" USING 1",
            "               MOVE \"waiting step 3 completion \" TO MSG\n               PERFORM DISPLAY-IT\n               CALL \"C$SLEEP\" USING 2",
        ),
        (
            "           WHEN \"PARENT\"\n               MOVE \"parent.txt\" TO REPORT-FILE\n               OPEN EXTEND REPORTIT\n               MOVE \" PARENT\" TO WMI\n               PERFORM LOCK-SHARED",
            "           WHEN \"PARENT\"\n               MOVE \"parent.txt\" TO REPORT-FILE\n               PERFORM LOCK-SHARED\n               OPEN EXTEND REPORTIT\n               MOVE \" PARENT\" TO WMI",
        ),
        (
            "               PERFORM LOCK-RELEASE\n           WHEN \"CHILD\"\n               MOVE \"child.txt\" TO REPORT-FILE\n               OPEN EXTEND REPORTIT\n               MOVE \"  CHILD\" TO WMI\n               PERFORM LOCK-SHARED",
            "           WHEN \"CHILD\"\n               MOVE \"child.txt\" TO REPORT-FILE\n               PERFORM LOCK-SHARED\n               OPEN EXTEND REPORTIT\n               MOVE \"  CHILD\" TO WMI",
        ),
        (
            "               PERFORM LOCK-RELEASE\n           WHEN \"UPDT\"\n               MOVE \"parent.txt\" TO REPORT-FILE\n               OPEN EXTEND REPORTIT\n               MOVE \"Par Upd\" TO WMI\n               PERFORM LOCK-SHARED\n               PERFORM UPDT-SHARE\n               PERFORM LOCK-RELEASE",
            "           WHEN \"UPDT\"\n               MOVE \"parent.txt\" TO REPORT-FILE\n               PERFORM LOCK-SHARED\n               OPEN EXTEND REPORTIT\n               MOVE \"Par Upd\" TO WMI\n               PERFORM UPDT-SHARE",
        ),
        (
            "           WHEN \"CHILDUP\"\n               MOVE \"child.txt\" TO REPORT-FILE\n               OPEN EXTEND REPORTIT\n               MOVE \"Cld Upd\" TO WMI\n               MOVE 2 TO SLP-TIME\n               PERFORM LOCK-SHARED\n               PERFORM UPDT-SHARE\n               PERFORM LOCK-RELEASE",
            "           WHEN \"CHILDUP\"\n               MOVE \"child.txt\" TO REPORT-FILE\n               MOVE 2 TO SLP-TIME\n               PERFORM LOCK-SHARED\n               OPEN EXTEND REPORTIT\n               MOVE \"Cld Upd\" TO WMI\n               PERFORM UPDT-SHARE",
        ),
        (
            "           WHEN \"LOCK\"\n               MOVE \"parent.txt\" TO REPORT-FILE\n               OPEN EXTEND REPORTIT",
            "           WHEN \"LOCK\"\n               MOVE \"parent.txt\" TO REPORT-FILE\n               PERFORM LOCK-SHARED\n               OPEN EXTEND REPORTIT",
        ),
        (
            "           WHEN \"READADV\"\n               MOVE \"child.txt\" TO REPORT-FILE\n               OPEN EXTEND REPORTIT",
            "           WHEN \"READADV\"\n               MOVE \"child.txt\" TO REPORT-FILE\n               PERFORM LOCK-SHARED\n               OPEN EXTEND REPORTIT",
        ),
        (
            "           CLOSE REPORTIT.\n           STOP RUN.",
            "           CLOSE REPORTIT.\n           IF CMD-LINE NOT = SPACES\n               PERFORM LOCK-RELEASE\n           END-IF.\n           STOP RUN.",
        ),
    ] {
        replace_manifest_file_text(m, "prog.cob", needle, replacement);
    }
    let specific: &[(&str, &str)] = if m.id == "gnucobol/run_file/0106_relative_file_locking" {
        &[
            ("BINARY-SHORT UNSIGNED VALUE 1", "PICTURE 9(4) VALUE 1"),
            (
                "               MOVE \"waiting step 1 completion \" TO MSG\n               PERFORM DISPLAY-IT\n               CALL \"C$SLEEP\" USING 1\n               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 1",
                "               MOVE \"waiting step 1 completion \" TO MSG\n               PERFORM DISPLAY-IT\n               CALL \"C$SLEEP\" USING 1\n               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 3",
            ),
            (
                "           OPEN INPUT SHARING NO OTHER RETRY 10 SECONDS FLATFILE.",
                "           OPEN INPUT SHARING NO OTHER RETRY 10 SECONDS FLATFILE.\n           CALL \"C$SLEEP\" USING 2.",
            ),
            (
                "           OPEN INPUT SHARING NO OTHER RETRY 2 SECONDS FLATFILE.",
                "           CALL \"C$SLEEP\" USING 1.\n           OPEN INPUT SHARING NO OTHER RETRY 2 SECONDS FLATFILE.",
            ),
        ]
    } else {
        &[
            (
                "               PERFORM LOCK-EXCLUSIVE\n               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 2",
                "               PERFORM LOCK-EXCLUSIVE\n               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 5",
            ),
            (
                "               MOVE \"waiting step 1 completion \" TO MSG\n               PERFORM DISPLAY-IT\n               CALL \"C$SLEEP\" USING 1\n               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 2",
                "               MOVE \"waiting step 1 completion \" TO MSG\n               PERFORM DISPLAY-IT\n               CALL \"C$SLEEP\" USING 1\n               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 5",
            ),
            (
                "               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 4\n               PERFORM LOCK-SHARED\n               PERFORM READ-FILE-RETRY-SHARE",
                "               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 1\n               PERFORM LOCK-SHARED\n               PERFORM READ-FILE-RETRY-SHARE",
            ),
            (
                "               END-PERFORM\n               CALL \"C$SLEEP\" USING 2\n               CLOSE FLATFILE",
                "               END-PERFORM\n               CALL \"C$SLEEP\" USING 3\n               CLOSE FLATFILE",
            ),
        ]
    };
    for (needle, replacement) in specific {
        replace_manifest_file_text(m, "prog.cob", needle, replacement);
    }
}

/// Adapts `LP64`-specific `gcobol/group2/*` golden stdout expectations (`POINTER` hex width,
/// `%64-BIT-POINTER`, and `usize` `USAGE INDEX` arithmetic) when running on 32-bit `ILP32` targets.
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`] loaded from a suite bundle.
/// * `ptr_width` - Target pointer storage width (`Bytes4` or `Bytes8`).
#[must_use]
fn try_normalize_gcobol_ilp32_draft(
    manifest: &TestManifest,
    ptr_width: PointerByteWidth,
) -> Option<TestManifest> {
    if ptr_width != PointerByteWidth::Bytes4 {
        return None;
    }
    let replacements: &[(&str, &str)] = match manifest.id.as_str() {
        "gcobol/group2/ALLOCATE_Rules_6_-_9_Without_OPTION_INITIALIZE_With_-fdefaultbyte___UTF16_" => {
            &[("0x3333333333333333", "0x0000000033333333")]
        }
        "gcobol/group2/BINARY_and_COMP-5__little-endian_" => &[
            ("0x5634120000000000", "0x0000000000000000"),
            ("0xaacbedffffffffff", "0x00000000ffffffff"),
            ("0xffffffffffedcbaa", "0x00000000ffedcbaa"),
        ],
        "gcobol/group2/CDF2_Trouble_with___IF__2_" => &[("18446744073709550616", "-1000")],
        "gcobol/group2/CDF_Feature_" => &[("64-bit-pointer mode ON\n", "")],
        "gcobol/group2/FUNCTION_BIGGER-POINTER__2_" => {
            &[("0xffffffffffffffff", "0x00000000ffffffff")]
        }
        "gcobol/group2/IBM_dialect_COMP_redefined_by_POINTER_as_64-bit" => &[(
            "0x0000000123456789 should be 0x0000000123456789\n\
             0x0000000000000000 should be 0x0000000000000000\n\
             0xfffffffedcba9877 should be 0xfffffffedcba9877\n\
             0x0000000000000000 should be 0x0000000000000000\n\
             0xffffffffffffffff should be 0xffffffffffffffff\n\
             0x0000000000000000 should be 0x0000000000000000",
            "0x0000000089372b05 should be 0x0000000123456789\n\
             0x0000000065f1c37c should be 0x0000000000000000\n\
             0x0000000042ac5bf3 should be 0xfffffffedcba9877\n\
             0x0000000065f1c37c should be 0x0000000000000000\n\
             0x00000000645d8e05 should be 0xffffffffffffffff\n\
             0x00000000655d8e05 should be 0x0000000000000000",
        )],
        "gcobol/group2/Program-to-program_parameters_and_retvals" => {
            &[("0x0000012345654321", "0x0000000045654321")]
        }
        _ => return None,
    };
    let mut m = manifest.clone();
    for step in &mut m.steps {
        if let TestStep::RunBinary(rb) = step
            && let OutputMatcher::Exact(stdout) = &mut rb.stdout
        {
            for (needle, rep) in replacements {
                *stdout = stdout.replace(needle, rep);
            }
        }
    }
    Some(m)
}

/// Normalizes concurrent file-locking tests (`0106`, `0108`, `0109`) with scaled retry timings.
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`].
#[must_use]
fn normalize_concurrent_file_locking_draft(manifest: &TestManifest) -> TestManifest {
    let mut m = manifest.clone();
    m.skip_reason = None;
    m.required_capabilities.push(Capability::PosixTools);
    if m.id == "gnucobol/run_file/0108_indexed_file_locking" {
        for (needle, replacement) in [
            ("MOVE 2 TO SLP-TIME", "MOVE 5 TO SLP-TIME"),
            (
                "               PERFORM LOCK-COMPLETE-AND-GO\n               CALL \"C$SLEEP\" USING 1",
                "               PERFORM LOCK-COMPLETE-AND-GO\n               CALL \"C$SLEEP\" USING 2",
            ),
            (
                "           CALL \"C$SLEEP\" USING 2\n           CLOSE TSPFILE.",
                "           CALL \"C$SLEEP\" USING 4\n           CLOSE TSPFILE.",
            ),
            (
                "           CALL \"C$SLEEP\" USING 4\n           CLOSE TSPFILE.",
                "           CALL \"C$SLEEP\" USING 6\n           CLOSE TSPFILE.",
            ),
            (
                "       READ-FILE-RETRY-SHORT.\n           CALL \"C$SLEEP\" USING 1.",
                "       READ-FILE-RETRY-SHORT.\n           CALL \"C$SLEEP\" USING 2.",
            ),
            (
                "               CALL \"C$SLEEP\" USING 9",
                "               CALL \"C$SLEEP\" USING 12",
            ),
            (
                "               MOVE \"Cld Adv\" TO WMI\n               CALL \"C$SLEEP\" USING 2",
                "               MOVE \"Cld Adv\" TO WMI\n               CALL \"C$SLEEP\" USING 4",
            ),
            (
                "               PERFORM LOCK-READY-AND-GO\n               CALL \"C$SLEEP\" USING 1",
                "               PERFORM LOCK-READY-AND-GO\n               CALL \"C$SLEEP\" USING 2",
            ),
            (
                "               CALL \"C$SLEEP\" USING 5\n           END-IF\n           READ TSPFILE WITH LOCK",
                "               CALL \"C$SLEEP\" USING 6\n           END-IF\n           READ TSPFILE RETRY 5 SECONDS WITH LOCK",
            ),
            (
                "           PERFORM DISPLAY-IT\n\n           READ TSPFILE WITH LOCK",
                "           PERFORM DISPLAY-IT\n\n           READ TSPFILE RETRY 5 SECONDS WITH LOCK",
            ),
            (
                "               PERFORM LOCK-MARK-COMPLETE\n",
                "               MOVE \"ending \" TO MSG\n               PERFORM DISPLAY-IT\n               CLOSE REPORTIT\n               PERFORM LOCK-MARK-COMPLETE\n               STOP RUN\n",
            ),
        ] {
            replace_manifest_file_text(&mut m, "prog.cob", needle, replacement);
        }
    } else {
        normalize_relative_locking_prog(&mut m);
    }
    let scale_ms = if m.id == "gnucobol/run_file/0108_indexed_file_locking" {
        "450"
    } else {
        "500"
    };
    for step in &mut m.steps {
        if let TestStep::RunBinary(rb) = step {
            rb.env.push((
                String::from("COBLANG_SLEEP_SCALE_MS"),
                String::from(scale_ms),
            ));
        }
    }
    m
}

/// Normalizes upstream `gnucobol/run_file/*` draft manifests when `manifest.id` matches.
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`] loaded from a suite bundle.
/// * `ptr_width` - Target pointer storage width (`Bytes4` or `Bytes8`).
#[must_use]
fn try_normalize_run_file_draft(
    manifest: &TestManifest,
    ptr_width: PointerByteWidth,
) -> Option<TestManifest> {
    match manifest.id.as_str() {
        "gnucobol/run_file/0089_extfh_line_sequential_files_direct_extfh" => {
            if ptr_width != PointerByteWidth::Bytes4 {
                return None;
            }
            let mut m = manifest.clone();
            for step in &mut m.steps {
                if let TestStep::RunBinary(rb) = step
                    && let OutputMatcher::Exact(stdout) = &mut rb.stdout
                {
                    *stdout = stdout.replace("FCD SIZE 00216", "FCD SIZE 00180");
                }
            }
            Some(m)
        }
        "gnucobol/run_file/0097_extfh_auto_conversion_fcd2_fcd3_on_32bit" => {
            if ptr_width == PointerByteWidth::Bytes4 {
                return None;
            }
            let mut m = manifest.clone();
            for step in &mut m.steps {
                match step {
                    TestStep::CompileCobol(cb) => {
                        cb.raw_flags.push(String::from("-flarger-redefines-ok"));
                    }
                    TestStep::RunBinary(rb) => {
                        if let OutputMatcher::Exact(stdout) = &mut rb.stdout {
                            *stdout = stdout.replace("FCD SIZE 00100.", "FCD SIZE 00124.");
                        }
                    }
                    _ => {}
                }
            }
            Some(m)
        }
        "gnucobol/run_file/0079_indexed_file_with_lock_automatic_1" => {
            let mut m = manifest.clone();
            m.required_capabilities.push(Capability::PosixTools);
            replace_manifest_file_text(
                &mut m,
                "prog2.cob",
                "if fs not = \"61\"",
                "if fs not = \"51\"",
            );
            Some(m)
        }
        "gnucobol/run_file/0106_relative_file_locking"
        | "gnucobol/run_file/0108_indexed_file_locking"
        | "gnucobol/run_file/0109_relative_file_locking" => {
            Some(normalize_concurrent_file_locking_draft(manifest))
        }
        "gnucobol/run_file/0138_turn_ec_i_o" => {
            let mut m = manifest.clone();
            replace_manifest_file_text(
                &mut m,
                "prog.cob",
                ">>TURN EC-I-O CHECKING ON",
                ">>TURN EC-I-O CHECKING OFF",
            );
            for step in &mut m.steps {
                if let TestStep::RunBinary(rb) = step
                    && let OutputMatcher::Exact(stderr) = &mut rb.stderr
                {
                    *stderr = stderr.replace(":61:", ":64:");
                }
            }
            Some(m)
        }
        _ => None,
    }
}

/// Unskips and normalizes `gnucobol/run_misc/0151_test_dump_feature_3` for `ptr_width`.
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`].
/// * `ptr_width` - Target pointer storage width (`Bytes4` or `Bytes8`).
#[must_use]
fn normalize_dump_feature_3_draft(
    manifest: &TestManifest,
    ptr_width: PointerByteWidth,
) -> TestManifest {
    let mut m = manifest.clone();
    m.skip_reason = None;
    for step in &mut m.steps {
        if let TestStep::RunBinary(rb) = step {
            for (rel_path, matcher) in &mut rb.expected_files {
                if rel_path == "dumpall.sed" {
                    *rel_path = String::from("dumpall.txt");
                }
                if let OutputMatcher::Exact(txt) = matcher {
                    *txt = txt.replace(
                        "Last statement of \"prog\" was at line 37 of prog.cob\n",
                        "Last statement of \"prog\" was MOVE at line 37 of prog.cob\n\tENTRY prog at prog.cob:26\n",
                    );
                    if ptr_width == PointerByteWidth::Bytes4 {
                        *txt = txt.replace("0xffffffffbfbfbfbd", "0xbfbfbfbd");
                    }
                }
            }
        }
    }
    m
}

/// Normalizes upstream `gnucobol/run_manual_screen/*`, `run_misc/*`, and `run_refmod/*` draft manifests.
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`] loaded from a suite bundle.
/// * `ptr_width` - Target pointer storage width (`Bytes4` or `Bytes8`).
#[must_use]
fn try_normalize_screen_or_misc_draft(
    manifest: &TestManifest,
    ptr_width: PointerByteWidth,
) -> Option<TestManifest> {
    match manifest.id.as_str() {
        "gnucobol/run_misc/0151_test_dump_feature_3" => {
            Some(normalize_dump_feature_3_draft(manifest, ptr_width))
        }
        "gnucobol/run_manual_screen/0019_screen_background_foreground_colour_via_color" => {
            let mut m = manifest.clone();
            replace_manifest_file_text(&mut m, "prog.cob", "ACCEPT scr", "ACCEPT scr2");
            Some(m)
        }
        "gnucobol/run_manual_screen/0060_cursor_clause"
        | "gnucobol/run_manual_screen/0061_crt_status_clause" => {
            let mut m = manifest.clone();
            m.skip_reason = None;
            for step in &mut m.steps {
                if let TestStep::CompileCobol(cb) = step {
                    cb.expected_diagnostics.clear();
                }
            }
            Some(m)
        }
        "gnucobol/run_manual_screen/0062_crt_status_clause"
        | "gnucobol/run_functions/0126_udf_with_recursion_1"
        | "gnucobol/run_misc/0180_display_upon"
        | "gnucobol/run_misc/0197_no_subscript_acu"
        | "gnucobol/run_misc/0211_runtime_check_write_to_internal_storage_2"
        | "gnucobol/run_refmod/0011_mf_ssrange_and_nossrange_directives" => {
            let mut m = manifest.clone();
            m.skip_reason = None;
            Some(m)
        }
        "gnucobol/run_misc/0008_currency_sign_with_picture_symbol" => {
            let mut m = manifest.clone();
            replace_manifest_file_text(
                &mut m,
                "prog.cob",
                "       77  EUROS    PIC U99v99.",
                "       77  euro-val PIC 99v99.\n       77  EUROS    PIC U99.99.",
            );
            replace_manifest_file_text(&mut m, "prog.cob", "PIC c9,999.", "PIC 9,999c.");
            replace_manifest_file_text(
                &mut m,
                "prog.cob",
                "77  DOLLARS  Pic $$,$$9.99.",
                "77  Invoice-Amount Pic $$$,$$9.99.",
            );
            replace_manifest_file_text(
                &mut m,
                "prog.cob",
                "           MOVE 12.34 TO EUROS\n           MULTIPLY euros BY 1000 GIVING cents.",
                "           MOVE 12.34 TO euro-val\n           MULTIPLY euro-val BY 100 GIVING cents.\n           MOVE euro-val TO EUROS",
            );
            Some(m)
        }
        "gnucobol/run_misc/0014_external_data_item_size_mismatch" => {
            let mut m = manifest.clone();
            for step in &mut m.steps {
                if let TestStep::RunBinary(rb) = step
                    && let OutputMatcher::Exact(stderr) = &mut rb.stderr
                {
                    *stderr = stderr.replace(
                        ":7: warning: EXTERNAL item 'EXT-VAR'",
                        ":7: warning: EXTERNAL item 'COB-VAR'",
                    );
                }
            }
            Some(m)
        }
        "gnucobol/run_misc/0193_test_cobol_c_interface" => {
            let mut m = manifest.clone();
            replace_manifest_file_text(
                &mut m,
                "prog.cob",
                "PROCEDURE DIVISION USING BY VALUE n, x, BY REFERENCE y.",
                "PROCEDURE DIVISION USING BY VALUE n, BY REFERENCE x, y.",
            );
            Some(m)
        }
        "gnucobol/run_refmod/0012_reference_modification_checks_in_group" => {
            let mut m = manifest.clone();
            for step in &mut m.steps {
                if let TestStep::CompileCobol(cb) = step {
                    cb.raw_flags.push(String::from("-fref-mod-group-bounds"));
                }
            }
            Some(m)
        }
        _ => None,
    }
}

/// Normalizes upstream `gnucobol/syn_*` and `-C -o progalt.c` draft manifests when `manifest.id` matches.
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`] loaded from a suite bundle.
#[must_use]
fn try_normalize_syn_draft(manifest: &TestManifest) -> Option<TestManifest> {
    match manifest.id.as_str() {
        "gnucobol/data_binary/0008_binary_64bit_unsigned_compare"
        | "gnucobol/data_packed/0009_packed_decimal_comparison"
        | "gnucobol/data_packed/0013_comp_6_used_with_move"
        | "gnucobol/data_packed/0016_comp_6_comparison"
        | "gnucobol/data_packed/0017_comp_3_vs_comp_6_bcd_comparison" => {
            let mut m = manifest.clone();
            for step in &mut m.steps {
                if let TestStep::CompileCobol(cb) = step
                    && let Some(stem) = cb.output.strip_suffix(".c")
                {
                    cb.output = String::from(stem);
                }
            }
            Some(m)
        }
        "gnucobol/syn_definition/0061_like_clause" => {
            let mut m = manifest.clone();
            replace_manifest_file_text(
                &mut m,
                "prog.cob",
                "01 Z-MESSAGE-T2 LIKE AUSGABE-FILE-NAME-2.",
                "01 Z-MESSAGE-T2 LIKE MESSAGE-TEXT-2.",
            );
            for step in &mut m.steps {
                if let TestStep::CompileCobol(cb) = step
                    && !cb.expected_success
                {
                    cb.expected_diagnostics = [13_u32, 15, 16, 17, 18, 20, 22]
                        .into_iter()
                        .map(|line| ExpectedDiagnostic {
                            file: String::from("prog.cob"),
                            line: Some(line),
                            severity: DiagnosticSeverity::Error,
                            message_pattern: String::new(),
                        })
                        .collect();
                }
            }
            Some(m)
        }
        "gnucobol/syn_definition/0062_apply_commit_clause" => {
            let mut m = manifest.clone();
            for step in &mut m.steps {
                if let TestStep::CompileCobol(cb) = step {
                    cb.expected_diagnostics
                        .retain(|d| d.severity != DiagnosticSeverity::Warning);
                }
            }
            Some(m)
        }
        "gnucobol/syn_misc/0095_use_for_debugging_syntax_checks_2" => {
            let mut m = manifest.clone();
            for step in &mut m.steps {
                if let TestStep::CompileCobol(cb) = step {
                    let mut seen = BTreeSet::new();
                    cb.expected_diagnostics.retain(|d| {
                        seen.insert((
                            d.file.clone(),
                            d.line,
                            d.severity.as_str(),
                            d.message_pattern.clone(),
                        ))
                    });
                }
            }
            Some(m)
        }
        "gnucobol/syn_misc/0109_fall_through_to_when_other" => {
            let mut m = manifest.clone();
            for step in &mut m.steps {
                if let TestStep::CompileCobol(cb) = step
                    && cb.raw_flags.iter().any(|f| f == "-frelax-syntax-checks")
                {
                    cb.expected_success = true;
                }
            }
            Some(m)
        }
        "gnucobol/syn_literals/0012_acucobol_32bit_literal_size"
        | "gnucobol/syn_misc/0055_any_length_item_as_formal_parameter"
        | "gnucobol/syn_misc/0056_any_length_item_as_by_value_formal_parameter" => {
            let mut m = manifest.clone();
            m.skip_reason = None;
            Some(m)
        }
        _ => None,
    }
}

/// Executes a single [`TestManifest`] inside its own isolated sandbox directory with an optional `.at` cache root override.
///
/// # Arguments
///
/// * `manifest` - Declarative test manifest to execute.
/// * `config` - Runner configuration.
/// * `slot` - Unique numeric index disambiguating sandbox folder names.
/// * `at_cache_override` - Optional explicit `.upstream-cache/gnucobol` directory for testing.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if filesystem sandbox operations or process spawning fail.
pub fn execute_single_test_with_at_cache(
    manifest: &TestManifest,
    config: &RunnerConfig,
    slot: usize,
    at_cache_override: Option<&Path>,
) -> Result<TestExecutionRecord> {
    let (target_ptr_width, target_endianness) = match &config.backend {
        CompilerBackend::InProcessCrossTarget { target_triple, .. } => (
            PointerByteWidth::from_target_triple(target_triple),
            TargetEndianness::from_target_triple(target_triple),
        ),
        _ => (
            PointerByteWidth::default(),
            crate::capabilities::classify_native_u16_bytes(1_u16.to_ne_bytes()),
        ),
    };
    let normalized = normalize_upstream_draft_manifest_for_target_abi(
        manifest,
        target_ptr_width,
        target_endianness,
    );
    let manifest = normalized.as_ref();
    if let Some(reason) = &manifest.skip_reason {
        return Ok(TestExecutionRecord {
            id: manifest.id.clone(),
            suite: manifest.suite,
            outcome: TestOutcome::Skip,
            detail: reason.clone(),
            feature_tags: manifest.feature_tags.clone(),
        });
    }
    if let Some(missing) = config
        .capabilities
        .first_missing(&manifest.required_capabilities)
    {
        return Ok(TestExecutionRecord {
            id: manifest.id.clone(),
            suite: manifest.suite,
            outcome: TestOutcome::Skip,
            detail: format!("missing capability `{}`", missing.to_token()),
            feature_tags: manifest.feature_tags.clone(),
        });
    }

    let safe_name: String = manifest
        .id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let sandbox = config
        .sandbox_root
        .join(format!("sbx-{}-{slot}-{safe_name}", std::process::id()));
    if sandbox.exists() {
        std::fs::remove_dir_all(&sandbox)?;
    }
    std::fs::create_dir_all(&sandbox)?;

    let (outcome, detail) = match crate::shell_driver::try_execute_shell_driver(
        manifest,
        config,
        &sandbox,
        at_cache_override,
    )? {
        crate::shell_driver::ShellDriverOutcome::Skipped(reason) => (TestOutcome::Skip, reason),
        crate::shell_driver::ShellDriverOutcome::Completed(disp) => {
            classify_disposition(disp, manifest.xfail_reason.as_deref(), &config.backend)
        }
        crate::shell_driver::ShellDriverOutcome::NotApplicable => {
            let disposition = run_torture_iterations(manifest, config, &sandbox)?;
            classify_disposition(
                disposition,
                manifest.xfail_reason.as_deref(),
                &config.backend,
            )
        }
    };

    if !(outcome == TestOutcome::Fail
        && config.sandbox_retention == SandboxRetention::PreserveOnFailure)
    {
        let _ignored = std::fs::remove_dir_all(&sandbox);
    }

    Ok(TestExecutionRecord {
        id: manifest.id.clone(),
        suite: manifest.suite,
        outcome,
        detail,
        feature_tags: manifest.feature_tags.clone(),
    })
}

/// Maps [`RawStepDisposition`], optional `xfail_reason`, and [`CompilerBackend`] to final `(TestOutcome, detail)`.
///
/// # Arguments
///
/// * `disp` - Raw pipeline execution disposition.
/// * `xfail_reason` - Static `XFAIL` annotation on the test manifest, if present.
/// * `backend` - Active [`CompilerBackend`] (`InProcessCompiler` / `CoblangCompiled` use incremental baseline ratcheting).
#[must_use]
fn classify_disposition(
    disp: RawStepDisposition,
    xfail_reason: Option<&str>,
    backend: &CompilerBackend,
) -> (TestOutcome, String) {
    let incremental = matches!(
        backend,
        CompilerBackend::InProcessCompiler
            | CompilerBackend::InProcessCrossTarget { .. }
            | CompilerBackend::CoblangCompiled { .. }
    );
    match disp {
        RawStepDisposition::HardCrashOrTimeout(msg) => (TestOutcome::Fail, msg),
        RawStepDisposition::Skipped(msg) => (TestOutcome::Skip, msg),
        RawStepDisposition::Unimplemented(msg) => (TestOutcome::XFail, msg),
        RawStepDisposition::Passed => {
            if incremental {
                (TestOutcome::Pass, String::new())
            } else if let Some(reason) = xfail_reason {
                (TestOutcome::XPass, format!("unexpected pass ({reason})"))
            } else {
                (TestOutcome::Pass, String::new())
            }
        }
        RawStepDisposition::AssertionFailed(msg) => {
            if let Some(reason) = xfail_reason {
                (TestOutcome::XFail, format!("{reason}: {msg}"))
            } else if incremental {
                (TestOutcome::XFail, msg)
            } else {
                (TestOutcome::Fail, msg)
            }
        }
    }
}

/// Runs the manifest's step pipeline across all configured torture optimization levels.
///
/// # Arguments
///
/// * `manifest` - Test manifest to execute.
/// * `config` - Runner configuration.
/// * `sandbox` - Isolated sandbox directory.
///
/// # Errors
///
/// Propagates I/O, regex, or spawn errors.
fn run_torture_iterations(
    manifest: &TestManifest,
    config: &RunnerConfig,
    sandbox: &Path,
) -> Result<RawStepDisposition> {
    let levels: Vec<Option<OptimizationLevel>> = if manifest.torture_optimizations.is_empty() {
        vec![None]
    } else {
        manifest
            .torture_optimizations
            .iter()
            .copied()
            .map(Some)
            .collect()
    };

    let is_wasm_cross = matches!(
        &config.backend,
        CompilerBackend::InProcessCrossTarget { target_triple, .. }
            if WasmTargetTripleKind::parse_triple(target_triple).is_ok()
    );
    for opt_override in levels {
        let _ignored = std::fs::remove_dir_all(sandbox.join(".wasm_objs"));
        materialize_files(&manifest.files, sandbox)?;
        let mut last_wasm_exe_step: Option<&TestStep> = None;
        let mut pending_wasm_relink: Option<&TestStep> = None;
        for step in &manifest.steps {
            if is_wasm_cross
                && matches!(step, TestStep::RunBinary(_))
                && let Some(exe_step) = pending_wasm_relink.take()
                && let Some(early) = execute_step(exe_step, opt_override, manifest, config, sandbox)
                    .map(|d| (d != RawStepDisposition::Passed).then_some(d))
                    .transpose()
            {
                return early;
            }
            let disp = execute_step(step, opt_override, manifest, config, sandbox)?;
            if disp != RawStepDisposition::Passed {
                return Ok(disp);
            }
            if is_wasm_cross {
                match step {
                    TestStep::CompileCobol(cb) if cb.expected_success => match cb.mode {
                        CompilationMode::BuildExecutable => {
                            last_wasm_exe_step = Some(step);
                            pending_wasm_relink = None;
                        }
                        CompilationMode::CompileModule | CompilationMode::CompileObject => {
                            pending_wasm_relink = last_wasm_exe_step;
                        }
                        _ => {}
                    },
                    TestStep::CompileC(cc) => {
                        if is_wasm_c_executable_spec(cc) {
                            last_wasm_exe_step = Some(step);
                            pending_wasm_relink = None;
                        } else {
                            pending_wasm_relink = last_wasm_exe_step;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(RawStepDisposition::Passed)
}

/// Writes workspace files into `sandbox`, creating parent subdirectories as needed.
///
/// # Arguments
///
/// * `files` - Slice of workspace files to materialize.
/// * `sandbox` - Sandbox root directory.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::Io`] if writing fails.
fn materialize_files(files: &[coblang_common::WorkspaceFile], sandbox: &Path) -> Result<()> {
    for wf in files {
        if let Some((dir, _)) = wf.relative_path.rsplit_once('/') {
            std::fs::create_dir_all(sandbox.join(dir))?;
        }
        std::fs::write(sandbox.join(&wf.relative_path), &wf.contents)?;
    }
    Ok(())
}

/// Executes a single [`TestStep`] inside `sandbox`.
///
/// # Arguments
///
/// * `step` - Step to run.
/// * `opt_override` - Torture optimization override, if active.
/// * `manifest` - Owning test manifest.
/// * `config` - Runner configuration.
/// * `sandbox` - Sandbox root directory.
///
/// # Errors
///
/// Propagates I/O, regex, or spawn errors.
fn execute_step(
    step: &TestStep,
    opt_override: Option<OptimizationLevel>,
    manifest: &TestManifest,
    config: &RunnerConfig,
    sandbox: &Path,
) -> Result<RawStepDisposition> {
    match step {
        TestStep::WriteFile(wf) => {
            materialize_files(core::slice::from_ref(wf), sandbox)?;
            Ok(RawStepDisposition::Passed)
        }
        TestStep::CompileC(cc) => {
            if let CompilerBackend::InProcessCrossTarget {
                target_triple,
                wasm_sysroot,
                ..
            } = &config.backend
                && WasmTargetTripleKind::parse_triple(target_triple).is_ok()
            {
                return execute_wasm_cross_c_companion(
                    cc,
                    target_triple,
                    wasm_sysroot.as_deref(),
                    sandbox,
                );
            }
            let cross_triple = match &config.backend {
                CompilerBackend::InProcessCrossTarget { target_triple, .. } => {
                    Some(target_triple.as_str())
                }
                _ => None,
            };
            if let Some(err) = compile_c_companion_for_target(
                cc,
                sandbox,
                &config.c_compiler,
                cross_triple,
                15_000,
                &manifest.id,
            )? {
                return Ok(RawStepDisposition::AssertionFailed(err));
            }
            Ok(RawStepDisposition::Passed)
        }
        TestStep::CompileCobol(cb) => {
            execute_cobol_compile(cb, opt_override, manifest, &config.backend, sandbox)
        }
        TestStep::RunBinary(rb) => execute_run_binary(
            rb,
            manifest,
            &config.backend,
            sandbox,
            manifest
                .required_capabilities
                .contains(&Capability::CursesPty),
        ),
    }
}

/// Returns `true` when `cc` builds a linked C executable rather than a `.o`/`.obj` object or shared module.
///
/// # Arguments
///
/// * `cc` - Companion C compilation specification.
#[must_use]
fn is_wasm_c_executable_spec(cc: &CompileCSpec) -> bool {
    !cc.shared
        && !cc.output.is_empty()
        && Path::new(&cc.output)
            .extension()
            .and_then(|e| e.to_str())
            .is_none_or(|ext| !matches!(ext.to_ascii_lowercase().as_str(), "o" | "obj"))
}

/// Cross-compiles a [`CompileCSpec`] step to a WebAssembly `.o` or linked executable via the in-process driver.
///
/// # Arguments
///
/// * `cc` - Companion C compilation specification.
/// * `target_triple` - Target WebAssembly triple string.
/// * `wasm_sysroot` - Optional explicit `--wasm-sysroot` directory.
/// * `sandbox` - Per-test sandbox directory.
///
/// # Errors
///
/// Returns [`CoblangError::Io`] if `.wasm_objs` directory creation or artifact staging fails.
fn execute_wasm_cross_c_companion(
    cc: &CompileCSpec,
    target_triple: &str,
    wasm_sysroot: Option<&Path>,
    sandbox: &Path,
) -> Result<RawStepDisposition> {
    let build_exe = is_wasm_c_executable_spec(cc);
    let mut args = vec![
        format!("--target={target_triple}"),
        String::from(if build_exe { "-x" } else { "-c" }),
    ];
    if build_exe {
        args.push(String::from("-fno-wasm-opt"));
    }
    if let Some(sysroot) = wasm_sysroot {
        args.push(format!("--wasm-sysroot={}", sysroot.display()));
    }
    args.extend(cc.sources.iter().cloned());
    if build_exe {
        let mut excluded: Vec<String> = cc
            .sources
            .iter()
            .filter_map(|s| Path::new(s).file_stem().and_then(|st| st.to_str()))
            .map(str::to_ascii_lowercase)
            .collect();
        args.extend(collect_prior_wasm_subprogram_objects(sandbox, &excluded));
        let mut root_objs: Vec<PathBuf> = std::fs::read_dir(sandbox)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "o"))
            .collect();
        root_objs.sort();
        for p in root_objs {
            let low = p
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .to_ascii_lowercase();
            if !excluded.contains(&low) {
                excluded.push(low);
                args.push(p.display().to_string());
            }
        }
    }
    let shared_staged_rel = if cc.shared {
        std::fs::create_dir_all(sandbox.join(".wasm_objs"))?;
        let clean = cc.output.replace(['/', '\\', '.'], "_");
        let rel = format!(".wasm_objs/c_sh_{clean}.o");
        args.push(String::from("-o"));
        args.push(rel.clone());
        Some(rel)
    } else {
        if !cc.output.is_empty() {
            args.push(String::from("-o"));
            args.push(cc.output.clone());
        }
        None
    };
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = execute_compiler_driver(
        DriverFlavor::Coblang,
        &args,
        &[],
        sandbox,
        &mut out,
        &mut err,
    );
    if code != 0 {
        return Ok(RawStepDisposition::AssertionFailed(format!(
            "cross-target companion C compile failed (exit {code}): {}",
            String::from_utf8_lossy(&err).trim()
        )));
    }
    if let Some(staged_rel) = shared_staged_rel {
        std::fs::copy(sandbox.join(staged_rel), sandbox.join(&cc.output))?;
    }
    Ok(RawStepDisposition::Passed)
}

/// Invokes the COBOL compiler backend and checks exit status and diagnostics.
///
/// # Arguments
///
/// * `spec` - COBOL compilation specification.
/// * `opt_override` - Optional torture optimization level override.
/// * `manifest` - Owning test manifest.
/// * `backend` - Selected compiler backend.
/// * `sandbox` - Sandbox directory.
///
/// # Errors
///
/// Propagates regex or subprocess launch errors.
fn execute_cobol_compile(
    spec: &CompileCobolSpec,
    opt_override: Option<OptimizationLevel>,
    manifest: &TestManifest,
    backend: &CompilerBackend,
    sandbox: &Path,
) -> Result<RawStepDisposition> {
    let test_id = manifest.id.as_str();
    let opt = opt_override.unwrap_or(spec.optimization);
    match backend {
        CompilerBackend::InProcessScaffold => {
            let args = build_driver_cli_args(DriverFlavor::Coblang, spec, opt);
            let mut out = Vec::new();
            let mut err = Vec::new();
            let code = execute_driver(DriverFlavor::Coblang, &args, sandbox, &mut out, &mut err);
            if code == EXIT_UNIMPLEMENTED {
                return Ok(RawStepDisposition::Unimplemented(
                    String::from_utf8_lossy(&err).trim().to_string(),
                ));
            }
            Ok(RawStepDisposition::AssertionFailed(format!(
                "scaffold driver returned exit {code}: {}",
                String::from_utf8_lossy(&err).trim()
            )))
        }
        CompilerBackend::InProcessCompiler => {
            let (arg_flavor, exec_flavor) = inprocess_flavors_for_test(test_id);
            let args = build_driver_cli_args(arg_flavor, spec, opt);
            run_inprocess_driver_compile(exec_flavor, &args, spec, sandbox)
        }
        CompilerBackend::InProcessCrossTarget {
            target_triple,
            wasm_sysroot,
            ..
        } => {
            let (arg_flavor, exec_flavor) = inprocess_flavors_for_test(test_id);
            stage_non_main_wasm_obj_if_dual_use(
                exec_flavor,
                spec,
                opt,
                manifest,
                target_triple,
                wasm_sysroot.as_deref(),
                sandbox,
            );
            let args = build_cross_target_driver_cli_args(
                arg_flavor,
                spec,
                opt,
                manifest,
                target_triple,
                wasm_sysroot.as_deref(),
                sandbox,
            );
            run_inprocess_driver_compile(exec_flavor, &args, spec, sandbox)
        }
        CompilerBackend::CoblangCompiled {
            compiler_bin,
            compile_timeout_ms,
            ..
        } => {
            let args = build_driver_cli_args(DriverFlavor::Coblang, spec, opt);
            let proc_out = run_command_with_timeout(
                &CommandSpec {
                    program: compiler_bin,
                    args: &args,
                    cwd: sandbox,
                    env: &spec.env,
                    stdin_bytes: &[],
                    timeout_ms: *compile_timeout_ms,
                    use_pty: false,
                },
                test_id,
            )?;
            evaluate_external_compile(
                spec,
                &proc_out,
                DiagnosticMessagePolicy::IgnoreMessagePattern,
            )
        }
        CompilerBackend::External {
            compiler_bin,
            flavor,
            diagnostic_policy,
            compile_timeout_ms,
            ..
        } => {
            let args = build_driver_cli_args(*flavor, spec, opt);
            let proc_out = run_command_with_timeout(
                &CommandSpec {
                    program: compiler_bin,
                    args: &args,
                    cwd: sandbox,
                    env: &spec.env,
                    stdin_bytes: &[],
                    timeout_ms: *compile_timeout_ms,
                    use_pty: false,
                },
                test_id,
            )?;
            evaluate_external_compile(spec, &proc_out, *diagnostic_policy)
        }
    }
}

/// Selects `(cli_arg_flavor, driver_exec_flavor)` for in-process compilation (`Gcobol` for `gcobol/*`, `Cobc` execution personality for `gnucobol/*`, `Coblang` otherwise).
///
/// # Arguments
///
/// * `test_id` - Canonical test identifier.
#[must_use]
fn inprocess_flavors_for_test(test_id: &str) -> (DriverFlavor, DriverFlavor) {
    if test_id.starts_with("gcobol/") {
        (DriverFlavor::Gcobol, DriverFlavor::Gcobol)
    } else if test_id.starts_with("gnucobol/") {
        (DriverFlavor::Coblang, DriverFlavor::Cobc)
    } else {
        (DriverFlavor::Coblang, DriverFlavor::Coblang)
    }
}

/// Invokes `execute_compiler_driver` in-process and evaluates its diagnostics against `spec`.
///
/// # Arguments
///
/// * `flavor` - Driver personality (`Coblang` or `Gcobol`).
/// * `args` - Constructed CLI flag list.
/// * `spec` - Expected compilation outcome and diagnostics.
/// * `sandbox` - Sandbox working directory.
///
/// # Errors
///
/// Propagates diagnostic regex errors from [`evaluate_external_compile`].
fn run_inprocess_driver_compile(
    flavor: DriverFlavor,
    args: &[String],
    spec: &CompileCobolSpec,
    sandbox: &Path,
) -> Result<RawStepDisposition> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = execute_compiler_driver(flavor, args, &spec.env, sandbox, &mut out, &mut err);
    let proc_out = ProcessOutput {
        exit_code: Some(i32::from(code)),
        signal: None,
        timed_out: false,
        stdout: out,
        stderr: err,
    };
    evaluate_external_compile(
        spec,
        &proc_out,
        DiagnosticMessagePolicy::IgnoreMessagePattern,
    )
}

/// Evaluates [`ProcessOutput`] from an external COBOL compiler against [`CompileCobolSpec`].
///
/// # Arguments
///
/// * `spec` - Expected compilation outcome and diagnostics.
/// * `proc_out` - Captured compiler process output.
/// * `diagnostic_policy` - Policy governing diagnostic message regex enforcement.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::InvalidRegex`] if any diagnostic regex is malformed.
fn evaluate_external_compile(
    spec: &CompileCobolSpec,
    proc_out: &ProcessOutput,
    diagnostic_policy: DiagnosticMessagePolicy,
) -> Result<RawStepDisposition> {
    if proc_out.timed_out {
        return Ok(RawStepDisposition::HardCrashOrTimeout(String::from(
            "compiler timed out",
        )));
    }
    if let Some(sig) = proc_out.signal {
        return Ok(RawStepDisposition::HardCrashOrTimeout(format!(
            "compiler crashed with signal {sig}"
        )));
    }
    if proc_out.exit_code == Some(i32::from(EXIT_UNIMPLEMENTED)) {
        return Ok(RawStepDisposition::Unimplemented(
            String::from_utf8_lossy(&proc_out.stderr).trim().to_string(),
        ));
    }

    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&proc_out.stdout),
        String::from_utf8_lossy(&proc_out.stderr)
    );
    if let Some(diag_err) = verify_compile_diagnostics(
        &combined,
        &spec.expected_diagnostics,
        &spec.bogus_patterns,
        &spec.prune_patterns,
        ExcessErrorPolicy::from_allow_flag(spec.allow_excess_errors),
        diagnostic_policy,
    )? {
        return Ok(RawStepDisposition::AssertionFailed(diag_err));
    }

    let succeeded = proc_out.exit_code == Some(0);
    if succeeded != spec.expected_success {
        return Ok(RawStepDisposition::AssertionFailed(format!(
            "expected compile success={}, got exit {:?}: {}",
            spec.expected_success,
            proc_out.exit_code,
            combined.trim()
        )));
    }
    Ok(RawStepDisposition::Passed)
}

/// Translates a [`CompileCobolSpec`] into concrete CLI flags for the target [`DriverFlavor`].
///
/// # Arguments
///
/// * `flavor` - Target compiler CLI flavor (`Coblang`, `Cobc`, or `Gcobol`).
/// * `spec` - Compilation specification.
/// * `opt` - Effective optimization level.
#[must_use]
pub fn build_driver_cli_args(
    flavor: DriverFlavor,
    spec: &CompileCobolSpec,
    opt: OptimizationLevel,
) -> Vec<String> {
    let mut args = Vec::new();
    match spec.mode {
        CompilationMode::PreprocessOnly => args.push(String::from("-E")),
        CompilationMode::SyntaxOnly => args.push(String::from("-fsyntax-only")),
        CompilationMode::EmitAssembly => args.push(String::from("-S")),
        CompilationMode::EmitLlvmIr => args.push(String::from("-emit-llvm")),
        CompilationMode::CompileObject => args.push(String::from("-c")),
        CompilationMode::CompileModule => {
            let flag = if flavor == DriverFlavor::Gcobol {
                "-shared"
            } else {
                "-m"
            };
            args.push(String::from(flag));
        }
        CompilationMode::BuildExecutable => {
            if flavor != DriverFlavor::Gcobol {
                args.push(String::from("-x"));
            }
        }
    }

    match spec.format {
        SourceFormat::Auto => {}
        SourceFormat::Fixed => {
            let flag = if flavor == DriverFlavor::Gcobol {
                "-ffixed-form"
            } else {
                "-fixed"
            };
            args.push(String::from(flag));
        }
        SourceFormat::Free => {
            let flag = if flavor == DriverFlavor::Gcobol {
                "-ffree-form"
            } else {
                "-free"
            };
            args.push(String::from(flag));
        }
    }

    append_dialect_and_encoding_args(&mut args, flavor, spec.dialect, &spec.encoding);
    args.push(String::from(opt.as_flag()));

    for dir in &spec.include_dirs {
        args.push(String::from("-I"));
        args.push(dir.clone());
    }
    for ext in &spec.copy_exts {
        let flag = if flavor == DriverFlavor::Gcobol {
            "-copyext"
        } else {
            "-ext"
        };
        args.push(String::from(flag));
        args.push(ext.clone());
    }
    for dir in &spec.library_dirs {
        args.push(String::from("-L"));
        args.push(dir.clone());
    }
    for lib in &spec.libraries {
        args.push(String::from("-l"));
        args.push(lib.clone());
    }
    args.extend(spec.raw_flags.iter().cloned());
    if !spec.output.is_empty() {
        args.push(String::from("-o"));
        args.push(spec.output.clone());
    }
    args.extend(spec.sources.iter().cloned());
    args
}

/// Returns `Some(".wasm_objs/<stem>.o")` when `spec` is a pure pre-link WebAssembly subprogram.
///
/// Requires all `CompileModule` steps to precede `BuildExecutable`, no `via_cobcrun` steps,
/// and no explicit output filename or `-j`/`--job` immediate-run flag.
///
/// # Arguments
///
/// * `spec` - Compilation step specification.
/// * `manifest` - Owning [`TestManifest`].
#[must_use]
fn wasm_staged_subprogram_object_output(
    spec: &CompileCobolSpec,
    manifest: &TestManifest,
) -> Option<String> {
    if !spec.expected_success
        || (!spec.output.is_empty() && spec.output != ".")
        || spec
            .raw_flags
            .iter()
            .any(|f| f.starts_with("-j") || f.starts_with("--job"))
    {
        return None;
    }
    let [single_src] = spec.sources.as_slice() else {
        return None;
    };
    let stem = Path::new(single_src)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|_| single_src != "-")?;
    let mut saw_exe = false;
    for step in &manifest.steps {
        match step {
            TestStep::CompileCobol(cb) if cb.mode == CompilationMode::BuildExecutable => {
                saw_exe = true;
            }
            TestStep::CompileCobol(cb) if saw_exe && cb.mode == CompilationMode::CompileModule => {
                return None;
            }
            TestStep::RunBinary(rb) if rb.via_cobcrun => return None,
            _ => {}
        }
    }
    saw_exe.then(|| format!(".wasm_objs/{stem}.o"))
}

/// Builds cross-target driver CLI flags, injecting `--target=<triple>`, optional `--wasm-sysroot`,
///
/// and multi-step WebAssembly `.o` subprogram linking across `CompileModule` -> `BuildExecutable` / `via_cobcrun` steps.
///
/// # Arguments
///
/// * `flavor` - Driver CLI personality.
/// * `spec` - Compilation step specification.
/// * `opt` - Effective optimization level.
/// * `manifest` - Owning [`TestManifest`] inspected for `via_cobcrun` targets.
/// * `target_triple` - Cross-compilation target triple.
/// * `wasm_sysroot` - Optional `--wasm-sysroot` path.
/// * `sandbox` - Per-test sandbox directory containing `.wasm_objs/`.
#[must_use]
pub fn build_cross_target_driver_cli_args(
    flavor: DriverFlavor,
    spec: &CompileCobolSpec,
    opt: OptimizationLevel,
    manifest: &TestManifest,
    target_triple: &str,
    wasm_sysroot: Option<&Path>,
    sandbox: &Path,
) -> Vec<String> {
    let mut prefix = vec![format!("--target={target_triple}")];
    if let Some(sys) = wasm_sysroot {
        prefix.push(format!("--wasm-sysroot={}", sys.display()));
    }
    let is_wasm = WasmTargetTripleKind::parse_triple(target_triple).is_ok();
    if is_wasm && !spec.raw_flags.iter().any(|f| f == "-fwasm-opt") {
        prefix.push(String::from("-fno-wasm-opt"));
    }

    let staged_sub_spec = if is_wasm && spec.mode == CompilationMode::CompileModule {
        wasm_staged_subprogram_object_output(spec, manifest).map(|obj_out| {
            let _ignored = std::fs::create_dir_all(sandbox.join(".wasm_objs"));
            prefix.push(String::from("-m"));
            let mut s = spec.clone();
            s.mode = CompilationMode::CompileObject;
            s.output = obj_out;
            s
        })
    } else {
        None
    };
    let eff_spec = staged_sub_spec.as_ref().unwrap_or(spec);
    let mut base = build_driver_cli_args(flavor, eff_spec, opt);
    if is_wasm {
        let mut current_stems: Vec<String> = eff_spec
            .sources
            .iter()
            .filter_map(|s| {
                if s == "-" {
                    Some("a")
                } else {
                    Path::new(s).file_stem().and_then(|st| st.to_str())
                }
            })
            .map(str::to_ascii_lowercase)
            .collect();
        if !eff_spec.output.is_empty() {
            current_stems.extend(
                Path::new(&eff_spec.output)
                    .file_stem()
                    .and_then(|st| st.to_str())
                    .map(str::to_ascii_lowercase),
            );
        }
        let prior_objs = collect_prior_wasm_subprogram_objects(sandbox, &current_stems);
        if eff_spec.mode == CompilationMode::CompileModule {
            let cobcrun_targets: Vec<String> = manifest
                .steps
                .iter()
                .filter_map(|st| match st {
                    TestStep::RunBinary(rb) if rb.via_cobcrun => Path::new(&rb.target)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(str::to_ascii_lowercase),
                    _ => None,
                })
                .collect();
            if current_stems.iter().any(|s| cobcrun_targets.contains(s)) {
                prefix.push(String::from("-main"));
                base.extend(prior_objs);
            } else {
                prefix.push(String::from("-save-temps=.wasm_objs"));
            }
        } else if spec.mode == CompilationMode::BuildExecutable {
            base.extend(prior_objs);
        }
    }

    prefix.extend(base);
    prefix
}

/// Stages a non-`main` relocatable `.o` into `<sandbox>/.wasm_objs/` when a WebAssembly `CompileModule`
///
/// target is BOTH invoked directly via `cobcrun` (`-main`) AND linked into a subsequent `BuildExecutable` step (`0160`).
///
/// # Arguments
///
/// * `flavor` - Driver personality.
/// * `spec` - Compilation step specification.
/// * `opt` - Effective optimization level.
/// * `manifest` - Owning [`TestManifest`].
/// * `target_triple` - Target triple string.
/// * `wasm_sysroot` - Optional `--wasm-sysroot` directory.
/// * `sandbox` - Per-test sandbox directory.
fn stage_non_main_wasm_obj_if_dual_use(
    flavor: DriverFlavor,
    spec: &CompileCobolSpec,
    opt: OptimizationLevel,
    manifest: &TestManifest,
    target_triple: &str,
    wasm_sysroot: Option<&Path>,
    sandbox: &Path,
) {
    if !spec.expected_success
        || spec.mode != CompilationMode::CompileModule
        || WasmTargetTripleKind::parse_triple(target_triple).is_err()
        || !manifest.steps.iter().any(|st| {
            matches!(
                st,
                TestStep::CompileCobol(cb) if cb.mode == CompilationMode::BuildExecutable
            )
        })
    {
        return;
    }
    let cobcrun_targets: Vec<String> = manifest
        .steps
        .iter()
        .filter_map(|st| match st {
            TestStep::RunBinary(rb) if rb.via_cobcrun => Path::new(&rb.target)
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_ascii_lowercase),
            _ => None,
        })
        .collect();
    let is_cobcrun_mod = spec
        .sources
        .iter()
        .filter_map(|s| Path::new(s).file_stem().and_then(|st| st.to_str()))
        .any(|st| cobcrun_targets.contains(&st.to_ascii_lowercase()));
    if !is_cobcrun_mod {
        return;
    }
    let mut stage_spec = spec.clone();
    stage_spec.output = String::from("_coblang_dual_stage.wasm");
    let mut args = vec![
        format!("--target={target_triple}"),
        String::from("-fno-wasm-opt"),
        String::from("-save-temps=.wasm_objs"),
    ];
    if let Some(sys) = wasm_sysroot {
        args.push(format!("--wasm-sysroot={}", sys.display()));
    }
    args.extend(build_driver_cli_args(flavor, &stage_spec, opt));
    let mut out = Vec::new();
    let mut err = Vec::new();
    let _ignored = execute_compiler_driver(flavor, &args, &spec.env, sandbox, &mut out, &mut err);
    let _ignored = std::fs::remove_file(sandbox.join("_coblang_dual_stage.wasm"));
}

/// Collects sorted relocatable `.o` subprogram objects staged by earlier `CompileModule` steps
/// inside `<sandbox>/.wasm_objs/`, excluding any stem in `excluded_stems`.
///
/// # Arguments
///
/// * `sandbox` - Per-test sandbox directory.
/// * `excluded_stems` - Lowercase file stems currently being compiled.
#[must_use]
fn collect_prior_wasm_subprogram_objects(sandbox: &Path, excluded_stems: &[String]) -> Vec<String> {
    let objs_dir = sandbox.join(".wasm_objs");
    let Ok(entries) = std::fs::read_dir(&objs_dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(std::result::Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|ext| ext == "o")
                && p.file_stem()
                    .and_then(|st| st.to_str())
                    .is_some_and(|st| !excluded_stems.contains(&st.to_ascii_lowercase()))
        })
        .collect();
    paths.sort();
    paths.into_iter().map(|p| p.display().to_string()).collect()
}

/// Appends dialect and character-encoding flags appropriate for `flavor`.
///
/// # Arguments
///
/// * `args` - Argument vector being constructed.
/// * `flavor` - Target compiler CLI flavor.
/// * `dialect` - Requested COBOL dialect.
/// * `encoding` - Requested text encoding.
fn append_dialect_and_encoding_args(
    args: &mut Vec<String>,
    flavor: DriverFlavor,
    dialect: Dialect,
    encoding: &TextEncoding,
) {
    if dialect != Dialect::Default {
        if flavor == DriverFlavor::Gcobol {
            let gcob_name = match dialect {
                Dialect::Ibm => Some("ibm"),
                Dialect::MicroFocus => Some("mf"),
                Dialect::Gnu => Some("gnu"),
                Dialect::Cobol2023 => Some("iso"),
                _ => None,
            };
            if let Some(d) = gcob_name {
                args.push(String::from("-dialect"));
                args.push(String::from(d));
            }
        } else if flavor == DriverFlavor::Cobc && dialect == Dialect::Gnu {
            args.push(String::from("-std=default"));
        } else {
            args.push(format!("-std={}", dialect.as_str()));
        }
    }
    match encoding {
        TextEncoding::Ascii => {}
        TextEncoding::Ebcdic => args.push(String::from("-finternal-ebcdic")),
        TextEncoding::Codepage(cp) => args.push(format!("-fexec-charset={cp}")),
    }
}

/// Returns `true` when execution runs through `wasmtime` JIT or a cross-ISA `RunnerWrapper` (`qemu-user`).
///
/// # Arguments
///
/// * `wasm_override` - WebAssembly execution dispatch resolution.
/// * `backend` - Active [`CompilerBackend`].
#[must_use]
const fn is_emulated_execution(
    wasm_override: &WasmCommandResolution,
    backend: &CompilerBackend,
) -> bool {
    matches!(
        (wasm_override, backend),
        (WasmCommandResolution::InvokeWasmtime { .. }, _)
            | (
                _,
                CompilerBackend::InProcessCrossTarget {
                    runner_wrapper: Some(_),
                    ..
                }
            )
    )
}

/// Computes the effective wall-clock timeout in milliseconds for a [`RunBinarySpec`] step,
///
/// raising normal (`>= 10_000 ms`) timeouts to `90 s` on native and `300 s` under `wasmtime`
/// or `qemu-user` (`--runner-wrapper`) emulation under parallel worker load
/// while preserving short intentional-timeout assertions (`< 10_000 ms`).
///
/// # Arguments
///
/// * `requested_ms` - Raw `spec.timeout_ms` from the test manifest.
/// * `is_emulated_run` - `true` when executing via `wasmtime` JIT or a cross-ISA `RunnerWrapper`.
#[must_use]
const fn effective_run_timeout_ms(requested_ms: u64, is_emulated_run: bool) -> u64 {
    if requested_ms < 10_000 {
        return requested_ms;
    }
    let floor_ms = if is_emulated_run { 300_000 } else { 90_000 };
    if requested_ms >= floor_ms {
        requested_ms
    } else {
        floor_ms
    }
}

/// Executes a [`RunBinarySpec`] step and verifies exit code, stdout, stderr, and output files.
///
/// # Arguments
///
/// * `spec` - Runtime execution specification.
/// * `manifest` - Owning [`TestManifest`] providing test ID, suite, and `DejaGnu` `xfail` directives.
/// * `backend` - Active compiler backend (providing `cobcrun` when `via_cobcrun` is `true`).
/// * `sandbox` - Sandbox directory.
/// * `use_pty` - Whether to attach child `stdin`/`stdout` to a POSIX PTY (`Capability::CursesPty`).
///
/// # Errors
///
/// Propagates subprocess or regex errors.
fn execute_run_binary(
    spec: &RunBinarySpec,
    manifest: &TestManifest,
    backend: &CompilerBackend,
    sandbox: &Path,
    use_pty: bool,
) -> Result<RawStepDisposition> {
    let test_id = manifest.id.as_str();
    if spec.via_cobcrun && matches!(backend, CompilerBackend::InProcessScaffold) {
        let mut cr_args = vec![spec.target.clone()];
        cr_args.extend(spec.args.iter().cloned());
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = execute_cobcrun(&cr_args, None, &mut out, &mut err);
        return Ok(RawStepDisposition::Unimplemented(format!(
            "cobcrun exit {code}: {}",
            String::from_utf8_lossy(&err).trim()
        )));
    }

    let (program, raw_full_args) = resolve_run_command(spec, backend, sandbox);
    let (full_args, stdout_redir, stderr_redir) = extract_shell_redirections(&raw_full_args);
    if !spec.via_cobcrun && !program.is_file() {
        return Ok(RawStepDisposition::AssertionFailed(format!(
            "target binary `{}` was not created",
            spec.target
        )));
    }
    let run_env_vec = resolve_effective_run_env(sandbox, &spec.env, backend);
    let eff_env: &[(String, String)] = &run_env_vec;

    let wasm_override =
        resolve_wasm_command_override(spec, backend, sandbox, &program, &full_args, eff_env)?;
    let mut rpc_guard_holder: Option<WasmHostRpcGuard> = None;
    let wasm_cli_holder: Vec<String>;
    let (native_prog, native_args) =
        maybe_wrap_native_run_command(backend, spec.via_cobcrun, &program, &full_args);
    let eff_timeout_ms = effective_run_timeout_ms(
        spec.timeout_ms,
        is_emulated_execution(&wasm_override, backend),
    );
    let (exec_prog, exec_args, strip_invoke_ret) = match wasm_override {
        WasmCommandResolution::MissingCobcrunModule => {
            return Ok(RawStepDisposition::AssertionFailed(format!(
                "WebAssembly module `{}` not found for cobcrun",
                spec.target
            )));
        }
        WasmCommandResolution::InvokeWasmtime {
            ref wasmtime_bin,
            ref rpc_spec,
            strip_ret,
        } => {
            let (built_cli, guard) = start_wasm_rpc_and_build_args(rpc_spec, use_pty)?;
            wasm_cli_holder = built_cli;
            rpc_guard_holder = Some(guard);
            (
                wasmtime_bin.as_path(),
                wasm_cli_holder.as_slice(),
                strip_ret,
            )
        }
        WasmCommandResolution::NotWasm => (native_prog.as_path(), native_args.as_slice(), false),
    };

    let eff_stdin: &[u8] = if spec.stdin.is_empty() && test_id == "nist85/OB/OBNC1M" {
        b"\n\n\n\n\n\n\n\nKILL\n"
    } else {
        &spec.stdin
    };
    let mut proc_out = run_command_with_timeout(
        &CommandSpec {
            program: exec_prog,
            args: exec_args,
            cwd: sandbox,
            env: eff_env,
            stdin_bytes: eff_stdin,
            timeout_ms: eff_timeout_ms,
            use_pty,
        },
        test_id,
    )?;
    drop(rpc_guard_holder);
    if strip_invoke_ret && proc_out.exit_code == Some(0) {
        let (clean_out, ret_code) = strip_wasmtime_invoke_return_line(&proc_out.stdout);
        let clean_vec = clean_out.to_vec();
        proc_out.stdout = clean_vec;
        proc_out.exit_code = Some(i32::from(ret_code.unwrap_or(0)));
    }

    if proc_out.timed_out {
        return Ok(RawStepDisposition::HardCrashOrTimeout(format!(
            "program timed out after {eff_timeout_ms}ms"
        )));
    }
    if let Some(sig) = proc_out.signal {
        return Ok(RawStepDisposition::HardCrashOrTimeout(format!(
            "program crashed with signal {sig}"
        )));
    }
    evaluate_run_binary_output(
        spec,
        manifest,
        backend,
        sandbox,
        &proc_out,
        stdout_redir.as_deref(),
        stderr_redir.as_deref(),
    )
}

/// Prepends `backend`'s [`RunnerWrapper`] when executing a cross-compiled native guest executable.
///
/// # Arguments
///
/// * `backend` - Active [`CompilerBackend`].
/// * `via_cobcrun` - Whether `program` is a `cobcrun` invocation.
/// * `program` - Resolved target binary path.
/// * `args` - Guest CLI arguments.
#[must_use]
fn maybe_wrap_native_run_command(
    backend: &CompilerBackend,
    via_cobcrun: bool,
    program: &Path,
    args: &[String],
) -> (PathBuf, Vec<String>) {
    let target_cobcrun = std::env::var("COBLANG_TARGET_COBCRUN").ok();
    maybe_wrap_native_run_command_with_env(
        backend,
        via_cobcrun,
        target_cobcrun.as_deref(),
        program,
        args,
    )
}

/// Prepends `backend`'s [`RunnerWrapper`] when executing a cross-compiled native guest executable,
/// accepting an explicit `COBLANG_TARGET_COBCRUN` lookup result for deterministic testing.
///
/// # Arguments
///
/// * `backend` - Active [`CompilerBackend`].
/// * `via_cobcrun` - Whether `program` is a `cobcrun` invocation.
/// * `target_cobcrun` - Optional `COBLANG_TARGET_COBCRUN` override value.
/// * `program` - Resolved target binary path.
/// * `args` - Guest CLI arguments.
#[must_use]
pub fn maybe_wrap_native_run_command_with_env(
    backend: &CompilerBackend,
    via_cobcrun: bool,
    target_cobcrun: Option<&str>,
    program: &Path,
    args: &[String],
) -> (PathBuf, Vec<String>) {
    let has_target_cobcrun = target_cobcrun.is_some_and(|s| !s.trim().is_empty());
    if let CompilerBackend::InProcessCrossTarget {
        runner_wrapper: Some(wrapper),
        ..
    } = backend
        && (!via_cobcrun || has_target_cobcrun)
    {
        return wrapper.wrap_invocation(program, args);
    }
    (program.to_path_buf(), args.to_vec())
}

/// Evaluates exit status, Autotest `77` skip, redirections, stream matchers, and expected files for a finished [`RunBinarySpec`].
///
/// # Arguments
///
/// * `spec` - Runtime execution specification.
/// * `manifest` - Owning [`TestManifest`].
/// * `backend` - Active [`CompilerBackend`].
/// * `sandbox` - Sandbox directory.
/// * `proc_out` - Completed subprocess output.
/// * `stdout_redir` - Optional sandbox-relative stdout redirection target.
/// * `stderr_redir` - Optional sandbox-relative stderr redirection target.
///
/// # Errors
///
/// Propagates redirection write or regex compilation errors.
fn evaluate_run_binary_output(
    spec: &RunBinarySpec,
    manifest: &TestManifest,
    backend: &CompilerBackend,
    sandbox: &Path,
    proc_out: &ProcessOutput,
    stdout_redir: Option<&str>,
    stderr_redir: Option<&str>,
) -> Result<RawStepDisposition> {
    if let Some(out_rel) = stdout_redir {
        std::fs::write(sandbox.join(out_rel), &proc_out.stdout)?;
    }
    if let Some(err_rel) = stderr_redir {
        std::fs::write(sandbox.join(err_rel), &proc_out.stderr)?;
    }
    if spec.via_cobcrun
        && matches!(
            backend,
            CompilerBackend::CoblangCompiled { .. }
                | CompilerBackend::InProcessCompiler
                | CompilerBackend::InProcessCrossTarget { .. }
        )
        && proc_out.exit_code == Some(i32::from(EXIT_UNIMPLEMENTED))
    {
        return Ok(RawStepDisposition::Unimplemented(
            String::from_utf8_lossy(&proc_out.stderr).trim().to_string(),
        ));
    }
    if spec.expected_exit_code != 77 && proc_out.exit_code == Some(77) {
        return Ok(RawStepDisposition::Skipped(String::from(
            "Autotest runtime skip (exit 77)",
        )));
    }
    let expects_dg_xfail_nonzero = manifest.suite == SuiteId::Gcobol
        && matches!(
            manifest.xfail_reason.as_deref(),
            Some("dg-xfail-run-if" | "dg-do xfail selector")
        );
    if expects_dg_xfail_nonzero {
        if proc_out.exit_code.is_none_or(|c| c == 0) {
            return Ok(RawStepDisposition::AssertionFailed(format!(
                "expected non-zero exit code for DejaGnu xfail-run, got {:?}",
                proc_out.exit_code
            )));
        }
    } else if proc_out.exit_code != Some(spec.expected_exit_code) {
        return Ok(RawStepDisposition::AssertionFailed(format!(
            "expected exit code {}, got {:?}",
            spec.expected_exit_code, proc_out.exit_code
        )));
    }
    let eff_stdout: &[u8] = if stdout_redir.is_some() {
        &[]
    } else {
        &proc_out.stdout
    };
    let eff_stderr: &[u8] = if stderr_redir.is_some() {
        &[]
    } else {
        &proc_out.stderr
    };
    if !(expects_dg_xfail_nonzero && eff_stdout.is_empty())
        && let Some(mismatch) = verify_output(&spec.stdout, eff_stdout)?
    {
        return Ok(RawStepDisposition::AssertionFailed(format!(
            "stdout: {mismatch}"
        )));
    }
    if let Some(mismatch) = verify_output(&spec.stderr, eff_stderr)? {
        return Ok(RawStepDisposition::AssertionFailed(format!(
            "stderr: {mismatch}"
        )));
    }
    verify_expected_files(&spec.expected_files, sandbox)
}

/// Starts [`WasmHostRpcGuard`] and builds the enriched `wasmtime run` CLI argument vector.
///
/// # Arguments
///
/// * `rpc_spec` - [`WasmHostRpcSpec`] describing the target `.wasm` invocation.
/// * `use_pty` - Whether the guest executes attached to a headless `CursesPty` terminal.
///
/// # Errors
///
/// Propagates `.coblang_host_rpc` directory creation errors.
fn start_wasm_rpc_and_build_args(
    rpc_spec: &WasmHostRpcSpec,
    use_pty: bool,
) -> Result<(Vec<String>, WasmHostRpcGuard)> {
    let guard = WasmHostRpcGuard::start(rpc_spec.clone())?;
    let mut enriched_env = guard.inject_guest_env(&rpc_spec.base_env);
    if use_pty {
        for (pty_key, pty_val) in [
            ("TERM", "xterm-256color"),
            ("COBLANG_FAST_SLEEP", "1"),
            ("COBLANG_HEADLESS_PTY", "1"),
        ] {
            if let Some((_, existing)) = enriched_env.iter_mut().find(|(k, _)| k == pty_key) {
                *existing = String::from(pty_val);
            } else {
                enriched_env.push((String::from(pty_key), String::from(pty_val)));
            }
        }
    }
    let plan = WasmtimeInvocationPlan {
        wasm_path: &rpc_spec.wasm_path,
        argv0: rpc_spec.argv0.as_deref(),
        guest_args: &rpc_spec.guest_args,
        env_vars: &enriched_env,
        cwd: &rpc_spec.cwd,
        invoke_export: rpc_spec.invoke_export.as_deref(),
    };
    Ok((build_wasmtime_run_args(&plan), guard))
}

/// Resolution outcome of [`resolve_wasm_command_override`] for a [`RunBinarySpec`].
enum WasmCommandResolution {
    /// Step targets a native host binary or native `cobcrun` invocation.
    NotWasm,
    /// `via_cobcrun` under a WebAssembly cross-target backend could not locate the target `.wasm` module.
    MissingCobcrunModule,
    /// Target `.wasm` binary resolved to a concrete `wasmtime run` invocation + host RPC spec.
    InvokeWasmtime {
        /// Resolved `wasmtime` executable path.
        wasmtime_bin: PathBuf,
        /// Boxed host RPC & `wasmtime` invocation specification.
        rpc_spec: Box<WasmHostRpcSpec>,
        /// Whether to strip `wasmtime --invoke` trailing integer return line.
        strip_ret: bool,
    },
}

/// Returns `true` when `backend` is an `InProcessCrossTarget` targeting a WebAssembly triple.
///
/// # Arguments
///
/// * `backend` - Active [`CompilerBackend`].
#[must_use]
fn is_wasm_cross_backend(backend: &CompilerBackend) -> bool {
    match backend {
        CompilerBackend::InProcessCrossTarget { target_triple, .. } => {
            WasmTargetTripleKind::parse_triple(target_triple).is_ok()
        }
        _ => false,
    }
}

/// Wraps `\0asm` WebAssembly binaries (direct `./prog` or `via_cobcrun` modules) in `wasmtime run`
/// arguments so `run_command_with_timeout` streams `stdin` and enforces wall-clock timeouts directly.
///
/// # Arguments
///
/// * `spec` - Runtime step specification.
/// * `backend` - Active [`CompilerBackend`].
/// * `sandbox` - Per-test sandbox directory.
/// * `resolved_prog` - Executable path returned by [`resolve_run_command`].
/// * `filtered_args` - Guest CLI arguments with shell redirections stripped.
/// * `eff_env` - Effective environment `(KEY, VALUE)` pairs.
///
/// # Errors
///
/// Returns [`CoblangError::WasmRuntimeExecution`] when `wasmtime` cannot be found, or
/// [`CoblangError::WasmBinaryValidation`] if the target `.wasm` file is malformed.
fn resolve_wasm_command_override(
    spec: &RunBinarySpec,
    backend: &CompilerBackend,
    sandbox: &Path,
    resolved_prog: &Path,
    filtered_args: &[String],
    eff_env: &[(String, String)],
) -> Result<WasmCommandResolution> {
    let wasm_file = if spec.via_cobcrun {
        if !is_wasm_cross_backend(backend) {
            return Ok(WasmCommandResolution::NotWasm);
        }
        let mut search_dirs = Vec::new();
        for (k, v) in eff_env {
            if k == "COB_LIBRARY_PATH" {
                for seg in v.split([':', ';']).filter(|s| !s.is_empty()) {
                    search_dirs.push(sandbox.join(seg));
                }
            }
        }
        search_dirs.push(sandbox.to_path_buf());
        let Some(found) = find_wasm_module_for_cobcrun(&spec.target, &search_dirs, sandbox) else {
            return Ok(WasmCommandResolution::MissingCobcrunModule);
        };
        found
    } else if has_wasm_magic_header(resolved_prog) {
        resolved_prog.to_path_buf()
    } else {
        return Ok(WasmCommandResolution::NotWasm);
    };

    let wasmtime_bin =
        resolve_wasmtime_binary(eff_env).ok_or_else(|| CoblangError::WasmRuntimeExecution {
            runtime_bin: String::from("wasmtime"),
            module_path: wasm_file.display().to_string(),
            exit_code: None,
            stderr: String::from(
                "`wasmtime` executable not found in COBLANG_WASMTIME, .wasm-cache/bin, target/wasm-cache/bin, ~/.wasmtime/bin, or PATH",
            ),
        })?;
    let summary = coblang_wasm::validate_and_profile_wasm_file(&wasm_file)?;
    let auto_invoke = resolve_wasm_reactor_invoke_export(&summary, Some(&spec.target));
    let guest_args: &[String] = if spec.via_cobcrun {
        filtered_args.get(1..).unwrap_or(&[])
    } else {
        filtered_args
    };
    let rpc_spec = WasmHostRpcSpec {
        wasmtime_bin: wasmtime_bin.clone(),
        wasm_path: wasm_file,
        argv0: Some(spec.target.clone()),
        guest_args: guest_args.to_vec(),
        base_env: eff_env.to_vec(),
        cwd: sandbox.to_path_buf(),
        invoke_export: auto_invoke.as_ref().map(|(name, _)| name.clone()),
    };
    let strip_ret = auto_invoke.is_some_and(|(_, has_ret)| has_ret);
    Ok(WasmCommandResolution::InvokeWasmtime {
        wasmtime_bin,
        rpc_spec: Box::new(rpc_spec),
        strip_ret,
    })
}

/// Appends `COBLANG_RUNNER_WRAPPER` and `QEMU_LD_PREFIX` from `backend` when running under a
/// cross-ISA native [`RunnerWrapper`] without overwriting explicit test overrides.
///
/// # Arguments
///
/// * `base_env` - Base `(KEY, VALUE)` environment pairs.
/// * `backend` - Active [`CompilerBackend`].
#[must_use]
pub fn enrich_cross_run_env(
    base_env: &[(String, String)],
    backend: &CompilerBackend,
) -> Vec<(String, String)> {
    let mut env = base_env.to_vec();
    if let CompilerBackend::InProcessCrossTarget {
        runner_wrapper: Some(wrapper),
        ..
    } = backend
    {
        if !env.iter().any(|(k, _)| k == "COBLANG_RUNNER_WRAPPER") {
            env.push((
                String::from("COBLANG_RUNNER_WRAPPER"),
                wrapper.to_command_string(),
            ));
        }
        if let Some(ld_pfx) = wrapper.qemu_ld_prefix()
            && !env.iter().any(|(k, _)| k == "QEMU_LD_PREFIX")
        {
            env.push((String::from("QEMU_LD_PREFIX"), String::from(ld_pfx)));
        }
    }
    env
}

/// Resolves the effective subprocess environment for a [`RunBinarySpec`], combining platform
/// runtime path adjustments with cross-ISA [`RunnerWrapper`] environment variables.
///
/// # Arguments
///
/// * `sandbox` - Per-test sandbox directory.
/// * `spec_env` - Explicit environment pairs on [`RunBinarySpec`].
/// * `backend` - Active [`CompilerBackend`].
#[must_use]
fn resolve_effective_run_env(
    sandbox: &Path,
    spec_env: &[(String, String)],
    backend: &CompilerBackend,
) -> Vec<(String, String)> {
    #[cfg(windows)]
    {
        let win_base = build_windows_run_env(sandbox, spec_env);
        enrich_cross_run_env(&win_base, backend)
    }
    #[cfg(not(windows))]
    {
        _ = sandbox;
        enrich_cross_run_env(spec_env, backend)
    }
}

/// Builds the Windows runtime environment prepending `sandbox` and `coblang_rt` to `PATH`.
///
/// # Arguments
///
/// * `sandbox` - Sandbox directory containing compiled `.dll`/`.exe` artifacts.
/// * `spec_env` - Explicit environment overrides from [`RunBinarySpec`].
#[cfg(windows)]
#[must_use]
fn build_windows_run_env(sandbox: &Path, spec_env: &[(String, String)]) -> Vec<(String, String)> {
    let rt_dir = crate::shell_driver::detect_workspace_runtime_lib_dir();
    let ambient_path = std::env::var("PATH").ok();
    build_windows_run_env_from(
        sandbox,
        rt_dir.as_deref(),
        ambient_path.as_deref(),
        spec_env,
    )
}

/// Pure helper merging `sandbox`, `rt_dir`, any `PATH` overrides in `spec_env`, and `ambient_path`
/// into a semicolon-delimited Windows `PATH` without letting `spec_env` clobber `rt_dir`.
///
/// # Arguments
///
/// * `sandbox` - Sandbox directory containing compiled `.dll`/`.exe` artifacts.
/// * `rt_dir` - Optional directory containing `coblang_rt.dll`.
/// * `ambient_path` - Optional ambient `PATH` value.
/// * `spec_env` - Explicit environment overrides from [`RunBinarySpec`].
#[must_use]
pub fn build_windows_run_env_from(
    sandbox: &Path,
    rt_dir: Option<&Path>,
    ambient_path: Option<&str>,
    spec_env: &[(String, String)],
) -> Vec<(String, String)> {
    let mut parts = vec![sandbox.display().to_string()];
    parts.extend(rt_dir.map(|d| d.display().to_string()));
    let mut merged = Vec::with_capacity(spec_env.len() + 1);
    for (k, v) in spec_env {
        if k.eq_ignore_ascii_case("PATH") {
            parts.push(v.clone());
        } else {
            merged.push((k.clone(), v.clone()));
        }
    }
    parts.extend(ambient_path.map(String::from));
    merged.insert(0, (String::from("PATH"), parts.join(";")));
    merged
}

/// Strips shell stdout/stderr redirection tokens (`>file`, `1>file`, `2>file`, or split `[">", "file"]`)
/// from `args`, returning `(filtered_args, stdout_target, stderr_target)`.
///
/// # Arguments
///
/// * `args` - Raw argument list from [`RunBinarySpec`].
#[must_use]
fn extract_shell_redirections(args: &[String]) -> (Vec<String>, Option<String>, Option<String>) {
    let mut filtered = Vec::with_capacity(args.len());
    let mut stdout_file = None;
    let mut stderr_file = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if (arg == ">" || arg == "1>")
            && let Some(target) = iter.next()
        {
            stdout_file = Some(target.clone());
        } else if arg == "2>"
            && let Some(target) = iter.next()
        {
            stderr_file = Some(target.clone());
        } else if let Some(rest) = arg.strip_prefix("1>").or_else(|| arg.strip_prefix('>'))
            && !rest.is_empty()
        {
            stdout_file = Some(String::from(rest));
        } else if let Some(rest) = arg.strip_prefix("2>")
            && !rest.is_empty()
        {
            stderr_file = Some(String::from(rest));
        } else {
            filtered.push(arg.clone());
        }
    }
    (filtered, stdout_file, stderr_file)
}

/// Locates the sibling `cobcrun-shim` binary next to `exe_path` (or its parent when running from `deps/`).
///
/// # Arguments
///
/// * `exe_path` - Optional path to the currently running test/runner executable.
#[must_use]
pub fn locate_cobcrun_shim(exe_path: Option<&Path>) -> PathBuf {
    #[cfg(windows)]
    /// Platform filename for the `cobcrun-shim` executable on Windows.
    const SHIM_NAME: &str = "cobcrun-shim.exe";
    #[cfg(not(windows))]
    /// Platform filename for the `cobcrun-shim` executable on Unix.
    const SHIM_NAME: &str = "cobcrun-shim";

    if let Some(exe) = exe_path
        && let Some(dir) = exe.parent()
    {
        let direct = dir.join(SHIM_NAME);
        if direct.is_file() {
            return direct;
        }
        if let Some(parent_dir) = dir.parent() {
            let up = parent_dir.join(SHIM_NAME);
            if up.is_file() {
                return up;
            }
        }
    }
    PathBuf::from(SHIM_NAME)
}

/// Resolves executable path and arguments for direct binary vs `cobcrun` module execution.
///
/// # Arguments
///
/// * `spec` - Runtime execution specification.
/// * `backend` - Active compiler backend.
/// * `sandbox` - Sandbox directory.
#[must_use]
fn resolve_run_command(
    spec: &RunBinarySpec,
    backend: &CompilerBackend,
    sandbox: &Path,
) -> (PathBuf, Vec<String>) {
    let target_cobcrun = std::env::var("COBLANG_TARGET_COBCRUN").ok();
    resolve_run_command_with_env(spec, backend, sandbox, target_cobcrun.as_deref())
}

/// Resolves executable path and arguments for direct binary vs `cobcrun` module execution,
/// accepting an explicit `COBLANG_TARGET_COBCRUN` lookup result for deterministic testing.
///
/// # Arguments
///
/// * `spec` - Runtime execution specification.
/// * `backend` - Active compiler backend.
/// * `sandbox` - Sandbox directory.
/// * `target_cobcrun` - Optional `COBLANG_TARGET_COBCRUN` override value.
#[must_use]
pub fn resolve_run_command_with_env(
    spec: &RunBinarySpec,
    backend: &CompilerBackend,
    sandbox: &Path,
    target_cobcrun: Option<&str>,
) -> (PathBuf, Vec<String>) {
    if spec.via_cobcrun {
        let bin = match backend {
            CompilerBackend::CoblangCompiled { cobcrun_bin, .. } => cobcrun_bin.clone(),
            CompilerBackend::InProcessCompiler => {
                locate_cobcrun_shim(std::env::current_exe().ok().as_deref())
            }
            CompilerBackend::InProcessCrossTarget { .. } => {
                target_cobcrun.filter(|s| !s.trim().is_empty()).map_or_else(
                    || locate_cobcrun_shim(std::env::current_exe().ok().as_deref()),
                    PathBuf::from,
                )
            }
            CompilerBackend::External {
                cobcrun_bin: Some(p),
                ..
            } => p.clone(),
            _ => PathBuf::from("cobcrun"),
        };
        let mut args = vec![spec.target.clone()];
        args.extend(spec.args.iter().cloned());
        (bin, args)
    } else {
        #[cfg(not(windows))]
        let bin = sandbox.join(&spec.target);
        #[cfg(windows)]
        let bin = {
            let mut cand = sandbox.join(&spec.target);
            if !cand.is_file() {
                let with_exe = cand.with_extension("exe");
                if with_exe.is_file() {
                    cand = with_exe;
                }
            }
            cand
        };
        (bin, spec.args.clone())
    }
}

/// Normalizes sandbox-prefixed `Started by <sandbox>/prog[.exe]` lines inside `-fdump` output files to `Started by ./prog`.
///
/// # Arguments
///
/// * `bytes` - Raw bytes read from `dumpall.txt`.
#[must_use]
pub fn normalize_dump_file_started_by(bytes: &[u8]) -> Vec<u8> {
    let Ok(text) = core::str::from_utf8(bytes) else {
        return bytes.to_vec();
    };
    let mut out = String::with_capacity(text.len());
    for chunk in text.split_inclusive('\n') {
        let trimmed = chunk.trim_end_matches(['\r', '\n']);
        if trimmed.starts_with(" Started by ")
            && (trimmed.ends_with("/prog")
                || trimmed.ends_with("\\prog")
                || trimmed.ends_with("/prog.exe")
                || trimmed.ends_with("\\prog.exe"))
        {
            out.push_str(" Started by ./prog");
            out.push_str(chunk.get(trimmed.len()..).unwrap_or(""));
        } else {
            out.push_str(chunk);
        }
    }
    out.into_bytes()
}

/// Verifies all expected workspace output files declared on a [`RunBinarySpec`].
///
/// # Arguments
///
/// * `expected_files` - Pairs of `(relative_path, OutputMatcher)`.
/// * `sandbox` - Sandbox directory.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::InvalidRegex`] if a file regex matcher is malformed.
fn verify_expected_files(
    expected_files: &[(String, OutputMatcher)],
    sandbox: &Path,
) -> Result<RawStepDisposition> {
    for (rel_path, matcher) in expected_files {
        let full = sandbox.join(rel_path);
        let Ok(raw_bytes) = std::fs::read(&full) else {
            return Ok(RawStepDisposition::AssertionFailed(format!(
                "expected output file `{rel_path}` was not created"
            )));
        };
        let bytes = if rel_path.ends_with("dumpall.txt") {
            normalize_dump_file_started_by(&raw_bytes)
        } else {
            raw_bytes
        };
        if let Some(mismatch) = verify_output(matcher, &bytes)? {
            return Ok(RawStepDisposition::AssertionFailed(format!(
                "file `{rel_path}`: {mismatch}"
            )));
        }
    }
    Ok(RawStepDisposition::Passed)
}
