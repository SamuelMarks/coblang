//! Parallel work-stealing suite executor and SHA-256 content-addressed `TestExecutionRecord` cache.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use coblang_common::{
    CompilationMode, OptimizationLevel, PointerByteWidth, Result, TargetEndianness, TestManifest,
    TestOutcome, TestStep, WasmTargetTripleKind, encode_manifest_bundle,
};

use super::oracle_comparison::{
    classify_disposition, normalize_upstream_draft_manifest_for_target_abi,
};
use super::step_executor::{execute_step, is_wasm_c_executable_spec};
use super::{
    CompilerBackend, MAX_RUNNER_JOBS, RawStepDisposition, RunnerConfig, SandboxRetention,
    TestExecutionRecord,
};

/// FIPS 180-4 / RFC 6234 SHA-256 round constants.
const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

/// Lowercase hexadecimal digit lookup table.
const HEX_DIGITS: [char; 16] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f',
];

/// Streaming pure-Rust SHA-256 hasher (`#![forbid(unsafe_code)]`, zero indexing panics).
#[derive(Debug, Clone)]
struct Sha256Hasher {
    /// Intermediate 256-bit state words (`H0..H7`).
    state: [u32; 8],
    /// Pending message bytes (`0..64` bytes prior to compression).
    pending: Vec<u8>,
    /// Total message bytes absorbed so far.
    total_bytes: u64,
}

impl Sha256Hasher {
    /// Creates a new [`Sha256Hasher`] initialized with FIPS 180-4 IV words.
    #[must_use]
    fn new() -> Self {
        Self {
            state: [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ],
            pending: Vec::with_capacity(64),
            total_bytes: 0,
        }
    }

    /// Copies the 64-byte `self.pending` buffer into a fixed `[u8; 64]` block and compresses it.
    fn flush_pending_block(&mut self) {
        let mut full = [0_u8; 64];
        for (dst, &src) in full.iter_mut().zip(&self.pending) {
            *dst = src;
        }
        self.compress_block(&full);
        self.pending.clear();
    }

    /// Absorbs `data` into the SHA-256 sponge, streaming 64-byte blocks without heap allocation.
    ///
    /// # Arguments
    ///
    /// * `data` - Arbitrary byte slice to hash.
    fn update(&mut self, data: &[u8]) {
        self.total_bytes = self
            .total_bytes
            .wrapping_add(u64::try_from(data.len()).unwrap_or(u64::MAX));
        let mut rest = data;
        if !self.pending.is_empty() {
            let need = 64_usize.saturating_sub(self.pending.len());
            let take = rest.len().min(need);
            let (head, tail) = rest.split_at(take);
            self.pending.extend_from_slice(head);
            rest = tail;
            if self.pending.len() == 64 {
                self.flush_pending_block();
            }
        }
        let (blocks, rem) = rest.as_chunks::<64>();
        for block in blocks {
            self.compress_block(block);
        }
        self.pending.extend_from_slice(rem);
    }

    /// Compresses one 64-byte big-endian block into `self.state` using a stack 16-word message ring.
    ///
    /// # Arguments
    ///
    /// * `chunk` - Full 64-byte message block.
    fn compress_block(&mut self, chunk: &[u8; 64]) {
        let mut ring = [0_u32; 16];
        for (dst, word_bytes) in ring.iter_mut().zip(chunk.as_chunks::<4>().0) {
            *dst = u32::from_be_bytes(*word_bytes);
        }

        let [
            mut wa,
            mut wb,
            mut wc,
            mut wd,
            mut we,
            mut wf,
            mut wg,
            mut wh,
        ] = self.state;
        for &k_word in &SHA256_K {
            let [
                w0,
                w1,
                w2,
                w3,
                w4,
                w5,
                w6,
                w7,
                w8,
                w9,
                w10,
                w11,
                w12,
                w13,
                w14,
                w15,
            ] = ring;
            let s0_sched = w1.rotate_right(7) ^ w1.rotate_right(18) ^ (w1 >> 3);
            let s1_sched = w14.rotate_right(17) ^ w14.rotate_right(19) ^ (w14 >> 10);
            let next_w = w0
                .wrapping_add(s0_sched)
                .wrapping_add(w9)
                .wrapping_add(s1_sched);
            ring = [
                w1, w2, w3, w4, w5, w6, w7, w8, w9, w10, w11, w12, w13, w14, w15, next_w,
            ];

            let s1 = we.rotate_right(6) ^ we.rotate_right(11) ^ we.rotate_right(25);
            let ch = (we & wf) ^ ((!we) & wg);
            let temp1 = wh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k_word)
                .wrapping_add(w0);
            let s0 = wa.rotate_right(2) ^ wa.rotate_right(13) ^ wa.rotate_right(22);
            let maj = (wa & wb) ^ (wa & wc) ^ (wb & wc);
            let temp2 = s0.wrapping_add(maj);

            wh = wg;
            wg = wf;
            wf = we;
            we = wd.wrapping_add(temp1);
            wd = wc;
            wc = wb;
            wb = wa;
            wa = temp1.wrapping_add(temp2);
        }

        let deltas = [wa, wb, wc, wd, we, wf, wg, wh];
        for (st, delta) in self.state.iter_mut().zip(deltas) {
            *st = st.wrapping_add(delta);
        }
    }

    /// Finalizes padding and returns the 64-character lowercase hexadecimal SHA-256 digest.
    #[must_use]
    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_bytes.wrapping_mul(8);
        self.pending.push(0x80);
        if self.pending.len() > 56 {
            self.pending.resize(64, 0);
            self.flush_pending_block();
        }
        self.pending.resize(56, 0);
        self.pending.extend_from_slice(&bit_len.to_be_bytes());
        self.flush_pending_block();

        let mut out = String::with_capacity(64);
        for word in self.state {
            for byte in word.to_be_bytes() {
                out.push(
                    HEX_DIGITS
                        .get(usize::from(byte >> 4))
                        .copied()
                        .unwrap_or('0'),
                );
                out.push(
                    HEX_DIGITS
                        .get(usize::from(byte & 0x0f))
                        .copied()
                        .unwrap_or('0'),
                );
            }
        }
        out
    }
}

/// Computes the 64-character lowercase hexadecimal SHA-256 digest of `bytes`.
///
/// # Arguments
///
/// * `bytes` - Arbitrary byte slice to hash.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256Hasher::new();
    hasher.update(bytes);
    hasher.finalize_hex()
}

/// Absorbs an optional binary file's contents (or an explicit absence marker) into `hasher`.
///
/// # Arguments
///
/// * `hasher` - Destination [`Sha256Hasher`].
/// * `tag` - Domain separation tag identifying the artifact slot.
/// * `path` - Optional filesystem path to read and hash.
fn absorb_optional_artifact(hasher: &mut Sha256Hasher, tag: &str, path: Option<&Path>) {
    hasher.update(tag.as_bytes());
    if let Some(p) = path
        && let Ok(bytes) = std::fs::read(p)
    {
        hasher.update(b":present:");
        hasher.update(&bytes);
    } else {
        hasher.update(b":absent:");
    }
}

/// Content-addressed on-disk cache storing verified [`TestOutcome::Pass`] execution records.
///
/// Every entry is keyed by the SHA-256 digest of the runner/compiler/shim/runtime binary bytes,
/// target triple, dialect/environment epoch, and canonical encoded [`TestManifest`] payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuiteResultCache {
    /// Root cache directory (e.g. `target/.coblang-test-cache`).
    cache_dir: PathBuf,
    /// Precomputed 64-char SHA-256 digest of the active compiler/runtime/target/env epoch.
    toolchain_digest: String,
}

impl SuiteResultCache {
    /// Creates a [`SuiteResultCache`] with an explicit precomputed `toolchain_digest`.
    ///
    /// # Arguments
    ///
    /// * `cache_dir` - Directory where sharded `.pass` records are persisted.
    /// * `toolchain_digest` - Hexadecimal SHA-256 fingerprint of the active compiler and runtime.
    #[must_use]
    pub const fn new(cache_dir: PathBuf, toolchain_digest: String) -> Self {
        Self {
            cache_dir,
            toolchain_digest,
        }
    }

    /// Builds a [`SuiteResultCache`] by hashing active compiler/shim/runtime binaries, target config, and `COB*` env vars.
    ///
    /// # Arguments
    ///
    /// * `cache_dir` - Directory where sharded `.pass` records are persisted.
    /// * `config` - Active [`RunnerConfig`] describing backend, C compiler, and capabilities.
    /// * `env_vars` - Ambient `(KEY, VALUE)` environment pairs inspected for `COB*` / `COBLANG*` overrides.
    /// * `runner_exe` - Optional path to the running `coblang-test` binary (`std::env::current_exe()`).
    #[must_use]
    pub fn from_environment(
        cache_dir: PathBuf,
        config: &RunnerConfig,
        env_vars: &[(String, String)],
        runner_exe: Option<&Path>,
    ) -> Self {
        let mut hasher = Sha256Hasher::new();
        hasher.update(b"coblang-test-cache-v1\n");
        absorb_optional_artifact(&mut hasher, "runner_exe", runner_exe);

        let bin_dir = runner_exe.and_then(Path::parent);
        for stem in [
            "coblang",
            "coblang.exe",
            "cobc-shim",
            "cobc-shim.exe",
            "cobcrun-shim",
            "cobcrun-shim.exe",
            "libcoblang_rt.a",
            "libcoblang_rt.dylib",
            "libcoblang_rt.so",
            "coblang_rt.dll",
            "coblang_rt.lib",
        ] {
            let candidate = bin_dir.map(|d| d.join(stem));
            absorb_optional_artifact(&mut hasher, stem, candidate.as_deref());
        }

        match &config.backend {
            CompilerBackend::InProcessScaffold => hasher.update(b"backend:scaffold\n"),
            CompilerBackend::InProcessCompiler => hasher.update(b"backend:inproc\n"),
            CompilerBackend::InProcessCrossTarget {
                target_triple,
                wasm_runner,
                wasm_sysroot,
                runner_wrapper,
            } => {
                hasher.update(
                    format!(
                        "backend:cross:{target_triple}:{wasm_runner:?}:{wasm_sysroot:?}:{runner_wrapper:?}\n"
                    )
                    .as_bytes(),
                );
            }
            CompilerBackend::CoblangCompiled {
                compiler_bin,
                cobcrun_bin,
                compile_timeout_ms,
            } => {
                hasher.update(format!("backend:compiled:{compile_timeout_ms}\n").as_bytes());
                absorb_optional_artifact(&mut hasher, "compiled_coblang", Some(compiler_bin));
                absorb_optional_artifact(&mut hasher, "compiled_cobcrun", Some(cobcrun_bin));
            }
            CompilerBackend::External {
                compiler_bin,
                cobcrun_bin,
                flavor,
                diagnostic_policy,
                compile_timeout_ms,
            } => {
                hasher.update(
                    format!("backend:ext:{flavor:?}:{diagnostic_policy:?}:{compile_timeout_ms}\n")
                        .as_bytes(),
                );
                absorb_optional_artifact(&mut hasher, "ext_compiler", Some(compiler_bin));
                absorb_optional_artifact(&mut hasher, "ext_cobcrun", cobcrun_bin.as_deref());
            }
        }

        hasher.update(
            format!(
                "cc:{}:caps:{:?}\n",
                config.c_compiler.display(),
                config.capabilities
            )
            .as_bytes(),
        );

        let mut relevant_env: Vec<(&str, &str)> = env_vars
            .iter()
            .filter(|(k, _)| k.starts_with("COB"))
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        relevant_env.sort_unstable();
        for (k, v) in relevant_env {
            hasher.update(k.as_bytes());
            hasher.update(b"=");
            hasher.update(v.as_bytes());
            hasher.update(b"\n");
        }

        Self {
            cache_dir,
            toolchain_digest: hasher.finalize_hex(),
        }
    }

    /// Returns the root directory backing this cache.
    #[must_use]
    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// Returns the precomputed 64-char SHA-256 toolchain & environment digest.
    #[must_use]
    pub fn toolchain_digest(&self) -> &str {
        &self.toolchain_digest
    }

    /// Computes the per-test SHA-256 cache key combining `self.toolchain_digest` and `manifest`.
    ///
    /// # Arguments
    ///
    /// * `manifest` - Candidate [`TestManifest`].
    #[must_use]
    pub fn manifest_key(&self, manifest: &TestManifest) -> String {
        let mut hasher = Sha256Hasher::new();
        hasher.update(self.toolchain_digest.as_bytes());
        hasher.update(b"\n---manifest---\n");
        let encoded = encode_manifest_bundle(core::slice::from_ref(manifest));
        hasher.update(encoded.as_bytes());
        hasher.finalize_hex()
    }

    /// Resolves the sharded `.pass` marker path for `key`.
    ///
    /// # Arguments
    ///
    /// * `key` - 64-character hexadecimal SHA-256 key.
    #[must_use]
    fn record_path(&self, key: &str) -> PathBuf {
        let shard = key.get(0..2).unwrap_or("00");
        self.cache_dir.join(shard).join(format!("{key}.pass"))
    }

    /// Looks up a previously verified [`TestOutcome::Pass`] record for `manifest`.
    ///
    /// # Arguments
    ///
    /// * `manifest` - Candidate [`TestManifest`].
    #[must_use]
    pub fn lookup_pass(&self, manifest: &TestManifest) -> Option<TestExecutionRecord> {
        let key = self.manifest_key(manifest);
        let raw = std::fs::read_to_string(self.record_path(&key)).ok()?;
        if raw.trim() != manifest.id {
            return None;
        }
        Some(TestExecutionRecord {
            id: manifest.id.clone(),
            suite: manifest.suite,
            outcome: TestOutcome::Pass,
            detail: String::new(),
            feature_tags: manifest.feature_tags.clone(),
        })
    }

    /// Persists a verified [`TestOutcome::Pass`] marker for `manifest` (no-op for non-`Pass` outcomes).
    ///
    /// # Arguments
    ///
    /// * `manifest` - Executed [`TestManifest`].
    /// * `record` - Resulting [`TestExecutionRecord`].
    pub fn store_if_pass(&self, manifest: &TestManifest, record: &TestExecutionRecord) {
        if record.outcome != TestOutcome::Pass {
            return;
        }
        let key = self.manifest_key(manifest);
        let shard_dir = self.cache_dir.join(key.get(0..2).unwrap_or("00"));
        let _ignored = std::fs::create_dir_all(&shard_dir);
        let _ignored = std::fs::write(
            shard_dir.join(format!("{key}.pass")),
            format!("{}\n", manifest.id),
        );
    }
}

/// Executes a slice of [`TestManifest`] items across `config.jobs` parallel worker threads without caching.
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
    execute_suite_parallel_cached(manifests, config, None)
}

/// Executes a slice of [`TestManifest`] items across `config.jobs` parallel worker threads with an optional [`SuiteResultCache`].
///
/// # Arguments
///
/// * `manifests` - Slice of test manifests to execute.
/// * `config` - Runner configuration.
/// * `cache` - Optional content-addressed [`SuiteResultCache`] replaying verified `Pass` outcomes.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if sandbox directory setup or subprocess spawning fails.
pub fn execute_suite_parallel_cached(
    manifests: &[TestManifest],
    config: &RunnerConfig,
    cache: Option<&SuiteResultCache>,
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
                        if let Some(hit) = cache.and_then(|c| c.lookup_pass(manifest)) {
                            bucket.push((i, Ok(hit)));
                        } else {
                            let res = execute_single_test(manifest, config, i);
                            if let (Some(c), Ok(rec)) = (cache, &res) {
                                c.store_if_pass(manifest, rec);
                            }
                            bucket.push((i, res));
                        }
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
pub(super) fn materialize_files(
    files: &[coblang_common::WorkspaceFile],
    sandbox: &Path,
) -> Result<()> {
    for wf in files {
        if let Some((dir, _)) = wf.relative_path.rsplit_once('/') {
            std::fs::create_dir_all(sandbox.join(dir))?;
        }
        std::fs::write(sandbox.join(&wf.relative_path), &wf.contents)?;
    }
    Ok(())
}
