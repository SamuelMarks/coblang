//! Pure-safe WebAssembly (`wasm-ld` / `rust-lld -flavor wasm`) linker and sysroot discovery & invocation builder.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::{Path, PathBuf};
use std::process::Command;

use coblang_common::{
    CoblangError, LtoMode, OptimizationLevel, Result, StackReserveBytes, TargetOsFamily,
    WasmExecutionModel, WasmMemoryPages, WasmTargetTripleKind,
};

use crate::linker::format_combined_command_error;

/// Filesystem and `rustc --print sysroot` probe trait enabling 100% deterministic unit testing on all hosts.
pub trait WasmFsProbe {
    /// Returns `true` if `path` exists and is a regular file.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate file path.
    fn is_file(&self, path: &Path) -> bool;

    /// Returns `true` if `path` exists and is a directory.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate directory path.
    fn is_dir(&self, path: &Path) -> bool;

    /// Lists sorted child entry names inside `dir` (returning an empty vector if unreadable).
    ///
    /// # Arguments
    ///
    /// * `dir` - Directory path to enumerate.
    fn list_dir_names(&self, dir: &Path) -> Vec<String>;

    /// Queries `rustc --print sysroot` for bundled `gcc-ld/wasm-ld` or `rust-lld` discovery.
    fn query_rustc_sysroot(&self) -> Option<PathBuf>;
}

/// Production [`WasmFsProbe`] backed by `std::fs` and `rustc --print sysroot`.
#[derive(Debug, Clone, Default)]
pub struct HostWasmFsProbe;

impl WasmFsProbe for HostWasmFsProbe {
    /// Checks `path.is_file()` on the host filesystem.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate file path.
    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    /// Checks `path.is_dir()` on the host filesystem.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate directory path.
    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    /// Reads sorted child entry names from `dir` on the host filesystem.
    ///
    /// # Arguments
    ///
    /// * `dir` - Directory path to enumerate.
    fn list_dir_names(&self, dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir).map_or_default(|entries| {
            entries
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        });
        names.sort();
        names
    }

    /// Queries `rustc --print sysroot` and returns the trimmed path when successful.
    fn query_rustc_sysroot(&self) -> Option<PathBuf> {
        query_rustc_sysroot_from_bin(Path::new("rustc"), &["--print", "sysroot"])
    }
}

/// Runs `(rustc_bin, args)` and returns its trimmed `stdout` as a [`PathBuf`] when non-empty and exit status is `0`.
///
/// # Arguments
///
/// * `rustc_bin` - Path or binary name of `rustc`.
/// * `args` - Command-line arguments (typically `&["--print", "sysroot"]`).
#[must_use]
pub fn query_rustc_sysroot_from_bin(rustc_bin: &Path, args: &[&str]) -> Option<PathBuf> {
    let out = Command::new(rustc_bin).args(args).output().ok()?;
    let trimmed = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

/// Command-line personality of a discovered WebAssembly linker executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WasmLdDriverKind {
    /// Standalone `wasm-ld` / `wasm-ld.exe` binary accepting WebAssembly linker flags directly.
    DirectWasmLd,
    /// Multi-flavor `rust-lld` / `lld` binary requiring leading `["-flavor", "wasm"]` arguments.
    RustLldFlavorWasm,
}

/// Resolved WebAssembly linker executable path and invocation personality.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredWasmLd {
    /// Executable path to `wasm-ld` or `rust-lld`.
    pub path: PathBuf,
    /// Direct `wasm-ld` vs `rust-lld -flavor wasm` argument prefix mode.
    pub driver_kind: WasmLdDriverKind,
}

/// Resolved WebAssembly `libcoblang_rt` archive and optional WASI C runtime sysroot directories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredWasmSysroot {
    /// Path to `libcoblang_rt.a` (or LLVM bitcode `libcoblang_rt_lto.a` under LTO).
    pub runtime_archive: PathBuf,
    /// Optional WASI sysroot library directory containing `libc.a` and `crt1-command.o` / `crt1-reactor.o`.
    pub wasi_lib_dir: Option<PathBuf>,
    /// Optional separate WASI emulation library stems present in `wasi_lib_dir` (e.g. `"wasi-emulated-signal"`).
    pub wasi_emulated_libs: Vec<String>,
    /// Optional `crt1-command.o` or `crt1.o` startup object inside `wasi_lib_dir`.
    pub crt1_command_obj: Option<PathBuf>,
    /// Optional `crt1-reactor.o` startup object inside `wasi_lib_dir`.
    pub crt1_reactor_obj: Option<PathBuf>,
    /// Optional `libclang_rt.builtins-wasm32.a` compiler-rt soft-float/i128 builtins archive.
    pub clang_builtins_archive: Option<PathBuf>,
}

/// Complete specification for invoking `wasm-ld` (or `rust-lld -flavor wasm`) to produce a `.wasm` binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmLinkerSpec {
    /// Discovered `wasm-ld` or `rust-lld` executable.
    pub linker: DiscoveredWasmLd,
    /// Canonical WebAssembly target triple classification.
    pub target_kind: WasmTargetTripleKind,
    /// Execution lifecycle model (`WasiCommand`, `WasiReactor`, `WasiP2Component`, or `FreestandingReactor`).
    pub exec_model: WasmExecutionModel,
    /// Input relocatable WASM `.o` or LLVM bitcode `.o` files.
    pub object_inputs: Vec<PathBuf>,
    /// Final linked `.wasm` output path.
    pub output_path: PathBuf,
    /// Discovered `libcoblang_rt` and WASI sysroot archives.
    pub sysroot: DiscoveredWasmSysroot,
    /// Additional `-L` library search directories.
    pub extra_lib_dirs: Vec<PathBuf>,
    /// Additional `-l` library stems.
    pub extra_libs: Vec<String>,
    /// Optimization level (`-O0`..`-Oz`).
    pub opt_level: OptimizationLevel,
    /// LTO mode (`Disabled`, `Thin`, or `Fat`).
    pub lto_mode: LtoMode,
    /// Preserve DWARF `.debug_*` and `name` sections (`-g`).
    pub preserve_debug_info: bool,
    /// Validated `--stack-first` shadow stack byte size (`-z stack-size=<bytes>`).
    pub stack_reserve: StackReserveBytes,
    /// Validated initial and maximum `64 KiB` WebAssembly linear-memory pages.
    pub memory_pages: WasmMemoryPages,
    /// Explicit `--export=<symbol>` names for COBOL `PROGRAM-ID` and `ENTRY` symbols.
    pub exported_symbols: Vec<String>,
    /// Optional directory for LLVM `ThinLTO` incremental object caching (`--thinlto-cache-dir=<dir>`).
    pub thinlto_cache_dir: Option<PathBuf>,
}

impl WasmLinkerSpec {
    /// Builds the complete, deterministic `wasm-ld` argument vector.
    #[must_use]
    pub fn build_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if self.linker.driver_kind == WasmLdDriverKind::RustLldFlavorWasm {
            args.push(String::from("-flavor"));
            args.push(String::from("wasm"));
        }
        if self.target_kind.is_memory64() {
            args.push(String::from("-mwasm64"));
        }

        // Place the downward-growing shadow stack at `[0 .. stack_size]` below `.data`/`.bss` so
        // stack overflow traps deterministically at `< 0` instead of corrupting COBOL WORKING-STORAGE.
        args.push(String::from("--stack-first"));
        args.push(String::from("-z"));
        args.push(self.stack_reserve.to_wasm_ld_z_arg());
        let default_pages = if self.target_kind.is_memory64() {
            WasmMemoryPages::DEFAULT_WASM64
        } else {
            WasmMemoryPages::DEFAULT_WASM32
        };
        if self.memory_pages != default_pages {
            args.push(format!(
                "--initial-memory={}",
                self.memory_pages.initial_bytes()
            ));
        }
        args.push(format!("--max-memory={}", self.memory_pages.max_bytes()));

        if self.target_kind.is_threaded() {
            args.extend([
                String::from("--shared-memory"),
                String::from("--import-memory"),
                String::from("--export-memory"),
            ]);
        }
        if self.target_kind == WasmTargetTripleKind::Wasm32Wasip2 {
            args.extend([
                String::from("--undefined=cabi_realloc"),
                String::from("--export-if-defined=cabi_realloc"),
            ]);
        }

        self.append_entry_and_lifecycle_exports(&mut args);
        for sym in &self.exported_symbols {
            args.push(format!("--export={sym}"));
        }

        args.push(String::from("--gc-sections"));
        if !self.preserve_debug_info {
            args.push(String::from("--strip-debug"));
        }
        if self.lto_mode != LtoMode::Disabled {
            let lto_flag = if self.opt_level == OptimizationLevel::O3 {
                "--lto-O3"
            } else {
                "--lto-O2"
            };
            args.push(String::from(lto_flag));
            if self.lto_mode == LtoMode::Thin
                && let Some(cache_dir) = &self.thinlto_cache_dir
            {
                args.push(format!("--thinlto-cache-dir={}", cache_dir.display()));
            }
        }

        for obj in &self.object_inputs {
            args.push(obj.to_string_lossy().into_owned());
        }
        args.push(self.sysroot.runtime_archive.to_string_lossy().into_owned());

        if let Some(wasi_lib) = &self.sysroot.wasi_lib_dir {
            args.push(format!("-L{}", wasi_lib.display()));
        }
        for dir in &self.extra_lib_dirs {
            args.push(format!("-L{}", dir.display()));
        }
        if self.sysroot.wasi_lib_dir.is_some() {
            if matches!(
                self.target_kind,
                WasmTargetTripleKind::Wasm32Wasip1
                    | WasmTargetTripleKind::Wasm32Wasip1Threads
                    | WasmTargetTripleKind::Wasm32Wasip2
            ) {
                args.push(String::from("--wrap=fopen"));
            }
            args.push(String::from("-lc"));
            for stem in &self.sysroot.wasi_emulated_libs {
                args.push(format!("-l{stem}"));
            }
        }
        if let Some(builtins) = &self.sysroot.clang_builtins_archive {
            args.push(builtins.to_string_lossy().into_owned());
        }
        for lib in &self.extra_libs {
            args.push(format!("-l{lib}"));
        }
        args.push(String::from("-o"));
        args.push(self.output_path.to_string_lossy().into_owned());
        args
    }

    /// Appends startup CRT objects, `--entry` / `--no-entry`, and standard runtime exports for `self.exec_model`.
    ///
    /// # Arguments
    ///
    /// * `args` - Mutable linker argument list.
    fn append_entry_and_lifecycle_exports(&self, args: &mut Vec<String>) {
        match self.exec_model {
            WasmExecutionModel::WasiCommand | WasmExecutionModel::WasiP2Component => {
                if let Some(crt1) = &self.sysroot.crt1_command_obj {
                    args.push(crt1.to_string_lossy().into_owned());
                }
                args.push(String::from("--entry=_start"));
            }
            WasmExecutionModel::WasiReactor => {
                if let Some(crt_reactor) = &self.sysroot.crt1_reactor_obj {
                    args.push(crt_reactor.to_string_lossy().into_owned());
                    args.push(String::from("--entry=_initialize"));
                } else {
                    args.push(String::from("--no-entry"));
                }
                for sym in [
                    "__wasm_call_ctors",
                    "cob_init",
                    "cob_init_nomain",
                    "cob_tidy",
                    "cob_malloc",
                    "cob_free",
                ] {
                    args.push(format!("--export={sym}"));
                }
            }
            WasmExecutionModel::FreestandingReactor => {
                args.push(String::from("--no-entry"));
                for sym in [
                    "__wasm_call_ctors",
                    "cob_init_nomain",
                    "cob_tidy",
                    "cob_malloc",
                    "cob_free",
                ] {
                    args.push(format!("--export={sym}"));
                }
            }
        }
    }
}

/// Splits a host `PATH` string using `';'` on Windows and `':'` on Unix/other hosts.
///
/// # Arguments
///
/// * `raw_path` - Raw `PATH` environment variable value.
/// * `host_os` - Host [`TargetOsFamily`].
#[must_use]
pub fn split_host_path_list(raw_path: &str, host_os: TargetOsFamily) -> Vec<PathBuf> {
    let sep = if host_os == TargetOsFamily::Windows {
        ';'
    } else {
        ':'
    };
    raw_path
        .split(sep)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// Classifies a candidate WebAssembly linker path as [`WasmLdDriverKind::RustLldFlavorWasm`] when its
/// filename stem is `rust-lld` or `lld`, and [`WasmLdDriverKind::DirectWasmLd`] otherwise.
///
/// # Arguments
///
/// * `path` - Candidate linker binary path.
#[must_use]
pub fn classify_wasm_ld_driver_kind(path: &Path) -> WasmLdDriverKind {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(stem.as_str(), "rust-lld" | "lld") {
        WasmLdDriverKind::RustLldFlavorWasm
    } else {
        WasmLdDriverKind::DirectWasmLd
    }
}

/// Discovers a usable `wasm-ld` (or `rust-lld -flavor wasm`) executable across CLI overrides,
/// `COBLANG_WASM_LD`, sibling SDK `bin/`, LLVM/MLIR prefixes, `rustc --print sysroot`, and `PATH`.
///
/// # Arguments
///
/// * `explicit_override` - Optional `--wasm-ld=<path>` CLI override.
/// * `coblang_exe` - Optional running `coblang` binary path for sibling SDK `bin/` lookup.
/// * `host_os` - Host [`TargetOsFamily`] (`Windows` appends `.exe`).
/// * `env_lookup` - Environment variable reader callback.
/// * `fs_probe` - Filesystem probe implementation.
///
/// # Errors
///
/// Returns [`CoblangError::LinkerInvocation`] if an explicit override is missing or no `wasm-ld` / `rust-lld` exists.
pub fn discover_wasm_ld(
    explicit_override: Option<&Path>,
    coblang_exe: Option<&Path>,
    host_os: TargetOsFamily,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    fs_probe: &dyn WasmFsProbe,
) -> Result<DiscoveredWasmLd> {
    if let Some(explicit) = explicit_override {
        if fs_probe.is_file(explicit) {
            return Ok(DiscoveredWasmLd {
                path: explicit.to_path_buf(),
                driver_kind: classify_wasm_ld_driver_kind(explicit),
            });
        }
        return Err(CoblangError::LinkerInvocation {
            linker_bin: explicit.to_path_buf(),
            exit_code: coblang_common::ProcessExitStatus::Unavailable,
            stderr: format!(
                "explicit `--wasm-ld` binary `{}` does not exist",
                explicit.display()
            ),
        });
    }

    if let Some(env_ld) = env_lookup("COBLANG_WASM_LD").filter(|v| !v.trim().is_empty()) {
        let p = PathBuf::from(env_ld.trim());
        if fs_probe.is_file(&p) {
            return Ok(DiscoveredWasmLd {
                driver_kind: classify_wasm_ld_driver_kind(&p),
                path: p,
            });
        }
    }

    let wasm_ld_name = if host_os == TargetOsFamily::Windows {
        "wasm-ld.exe"
    } else {
        "wasm-ld"
    };
    for (cand, driver_kind) in
        collect_wasm_ld_candidates(coblang_exe, host_os, env_lookup, fs_probe)
    {
        if fs_probe.is_file(&cand) {
            return Ok(DiscoveredWasmLd {
                path: cand,
                driver_kind,
            });
        }
    }

    Err(CoblangError::LinkerInvocation {
        linker_bin: PathBuf::from(wasm_ld_name),
        exit_code: coblang_common::ProcessExitStatus::Unavailable,
        stderr: String::from(
            "could not locate `wasm-ld` or `rust-lld`; install `lld` / `rustup` or set `COBLANG_WASM_LD`",
        ),
    })
}

/// Builds the ordered candidate path list for `wasm-ld` / `rust-lld` discovery.
///
/// # Arguments
///
/// * `coblang_exe` - Optional running `coblang` binary path for sibling SDK `bin/` lookup.
/// * `host_os` - Host [`TargetOsFamily`] (`Windows` appends `.exe`).
/// * `env_lookup` - Environment variable reader callback.
/// * `fs_probe` - Filesystem probe implementation.
fn collect_wasm_ld_candidates(
    coblang_exe: Option<&Path>,
    host_os: TargetOsFamily,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    fs_probe: &dyn WasmFsProbe,
) -> Vec<(PathBuf, WasmLdDriverKind)> {
    let (wasm_ld_name, rust_lld_name) = if host_os == TargetOsFamily::Windows {
        ("wasm-ld.exe", "rust-lld.exe")
    } else {
        ("wasm-ld", "rust-lld")
    };
    let mut candidates: Vec<(PathBuf, WasmLdDriverKind)> = Vec::new();
    if let Some(exe) = coblang_exe
        && let Some(bin_dir) = exe.parent()
    {
        candidates.push((bin_dir.join(wasm_ld_name), WasmLdDriverKind::DirectWasmLd));
    }
    if let Some(sysroot) = fs_probe.query_rustc_sysroot() {
        let rustlib = sysroot.join("lib").join("rustlib");
        for host_dir in fs_probe.list_dir_names(&rustlib) {
            let bin_dir = rustlib.join(&host_dir).join("bin");
            candidates.push((
                bin_dir.join("gcc-ld").join(wasm_ld_name),
                WasmLdDriverKind::DirectWasmLd,
            ));
            candidates.push((
                bin_dir.join(rust_lld_name),
                WasmLdDriverKind::RustLldFlavorWasm,
            ));
        }
    }
    for var in [
        "WASI_SDK_PATH",
        "MLIR_SYS_230_PREFIX",
        "LLVM_SYS_231_PREFIX",
        "MLIR_SYS_200_PREFIX",
        "LLVM_SYS_201_PREFIX",
    ] {
        if let Some(prefix) = env_lookup(var).filter(|v| !v.trim().is_empty()) {
            candidates.push((
                Path::new(prefix.trim()).join("bin").join(wasm_ld_name),
                WasmLdDriverKind::DirectWasmLd,
            ));
        }
    }
    if let Some(raw_path) = env_lookup("PATH") {
        let path_names: &[(&str, WasmLdDriverKind)] = if host_os == TargetOsFamily::Windows {
            &[
                ("wasm-ld.exe", WasmLdDriverKind::DirectWasmLd),
                ("rust-lld.exe", WasmLdDriverKind::RustLldFlavorWasm),
            ]
        } else {
            &[
                ("wasm-ld", WasmLdDriverKind::DirectWasmLd),
                ("wasm-ld-20", WasmLdDriverKind::DirectWasmLd),
                ("wasm-ld-23", WasmLdDriverKind::DirectWasmLd),
                ("rust-lld", WasmLdDriverKind::RustLldFlavorWasm),
            ]
        };
        for dir in split_host_path_list(&raw_path, host_os) {
            for &(bin_name, kind) in path_names {
                candidates.push((dir.join(bin_name), kind));
            }
        }
    }
    candidates
}

/// Discovers `libcoblang_rt.a` (or `libcoblang_rt_lto.a`) and optional WASI C sysroot libraries for `target_kind`.
///
/// # Arguments
///
/// * `target_kind` - Requested [`WasmTargetTripleKind`].
/// * `lto_mode` - Active [`LtoMode`] (prefers `libcoblang_rt_lto.a` when enabled).
/// * `explicit_sysroot` - Optional `--wasm-sysroot=<dir>` CLI override.
/// * `coblang_exe` - Optional running `coblang` binary path for SDK & workspace `target/` discovery.
/// * `env_lookup` - Environment variable reader callback.
/// * `fs_probe` - Filesystem probe implementation.
///
/// # Errors
///
/// Returns [`CoblangError::WasmSysrootMissing`] if `libcoblang_rt.a` (or required WASI `libc.a`) cannot be found.
pub fn discover_wasm_sysroot(
    target_kind: WasmTargetTripleKind,
    lto_mode: LtoMode,
    explicit_sysroot: Option<&Path>,
    coblang_exe: Option<&Path>,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    fs_probe: &dyn WasmFsProbe,
) -> Result<DiscoveredWasmSysroot> {
    let triple = target_kind.canonical_triple_str();
    let rt_roots = collect_wasm_rt_search_roots(triple, explicit_sysroot, coblang_exe, env_lookup);

    let archive_candidates: &[&str] = if lto_mode == LtoMode::Disabled {
        &["libcoblang_rt.a"]
    } else {
        &["libcoblang_rt_lto.a", "libcoblang_rt.a"]
    };

    let mut found_rt: Option<(PathBuf, PathBuf)> = None;
    for dir in &rt_roots {
        for &arc_name in archive_candidates {
            let cand = dir.join(arc_name);
            if fs_probe.is_file(&cand) {
                found_rt = Some((dir.clone(), cand));
                break;
            }
        }
        if found_rt.is_some() {
            break;
        }
    }

    let searched_summary = if rt_roots.is_empty() {
        String::from("<none>")
    } else {
        rt_roots
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };

    let Some((rt_dir, runtime_archive)) = found_rt else {
        return Err(CoblangError::WasmSysrootMissing {
            triple: target_kind,
            searched_paths: searched_summary,
            reason: format!(
                "`libcoblang_rt.a` not found; build it with `cargo build --release --target {triple} -p coblang-rt-abi` or pass `--wasm-sysroot=<dir>`"
            ),
        });
    };

    let needs_wasi_libc = matches!(
        target_kind,
        WasmTargetTripleKind::Wasm32Wasip1
            | WasmTargetTripleKind::Wasm32Wasip1Threads
            | WasmTargetTripleKind::Wasm32Wasip2
    );
    if !needs_wasi_libc {
        return Ok(build_freestanding_sysroot(
            target_kind,
            &rt_dir,
            runtime_archive,
            explicit_sysroot,
            env_lookup,
            fs_probe,
        ));
    }

    let Some(wasi_lib_dir) =
        locate_wasi_libc_dir(target_kind, &rt_dir, explicit_sysroot, env_lookup, fs_probe)
    else {
        return Err(CoblangError::WasmSysrootMissing {
            triple: target_kind,
            searched_paths: searched_summary,
            reason: format!(
                "WASI `libc.a` not found for `{triple}`; install `wasi-sdk` (`WASI_SDK_PATH`) or provide `--wasm-sysroot=<dir>`"
            ),
        });
    };

    let wasi_emulated_libs = [
        "wasi-emulated-signal",
        "wasi-emulated-process-clocks",
        "wasi-emulated-getpid",
    ]
    .into_iter()
    .filter(|stem| fs_probe.is_file(&wasi_lib_dir.join(format!("lib{stem}.a"))))
    .map(String::from)
    .collect();
    let crt1_command_obj = ["crt1-command.o", "crt1.o"]
        .into_iter()
        .map(|n| wasi_lib_dir.join(n))
        .find(|p| fs_probe.is_file(p));
    let crt1_reactor_obj =
        Some(wasi_lib_dir.join("crt1-reactor.o")).filter(|p| fs_probe.is_file(p));
    let clang_builtins_archive =
        locate_clang_builtins(target_kind, &wasi_lib_dir, env_lookup, fs_probe)
            .or_else(|| locate_clang_builtins(target_kind, &rt_dir, env_lookup, fs_probe));

    Ok(DiscoveredWasmSysroot {
        runtime_archive,
        wasi_lib_dir: Some(wasi_lib_dir),
        wasi_emulated_libs,
        crt1_command_obj,
        crt1_reactor_obj,
        clang_builtins_archive,
    })
}

/// Collects candidate directories searched for `libcoblang_rt.a` and `libcoblang_rt_lto.a`.
///
/// # Arguments
///
/// * `triple` - Canonical WebAssembly target triple string.
/// * `explicit_sysroot` - Optional `--wasm-sysroot=<dir>` CLI override.
/// * `coblang_exe` - Optional running `coblang` binary path.
/// * `env_lookup` - Environment variable reader callback.
fn collect_wasm_rt_search_roots(
    triple: &str,
    explicit_sysroot: Option<&Path>,
    coblang_exe: Option<&Path>,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> Vec<PathBuf> {
    let mut rt_roots: Vec<PathBuf> = Vec::new();
    if let Some(exp) = explicit_sysroot {
        rt_roots.push(exp.to_path_buf());
        rt_roots.push(exp.join("lib").join("coblang").join(triple));
        rt_roots.push(exp.join("lib"));
        return rt_roots;
    }
    for var in [
        "COBLANG_WASM_RT_LIB_DIR",
        "COBLANG_WASM_SYSROOT",
        "CARGO_TARGET_DIR",
    ] {
        if let Some(val) = env_lookup(var).filter(|v| !v.trim().is_empty()) {
            let p = PathBuf::from(val.trim());
            rt_roots.push(p.clone());
            rt_roots.push(p.join("lib").join("coblang").join(triple));
            rt_roots.push(
                p.join("wasm-sysroot")
                    .join("lib")
                    .join("coblang")
                    .join(triple),
            );
            rt_roots.push(p.join(triple).join("release"));
            rt_roots.push(p.join(triple).join("debug"));
            rt_roots.push(p.join(triple));
        }
    }
    if let Some(exe) = coblang_exe {
        for anc in exe.ancestors().skip(1).take(7) {
            rt_roots.push(anc.join("lib").join("coblang").join(triple));
            rt_roots.push(
                anc.join("wasm-sysroot")
                    .join("lib")
                    .join("coblang")
                    .join(triple),
            );
            rt_roots.push(anc.join(triple).join("release"));
            rt_roots.push(anc.join(triple).join("debug"));
            rt_roots.push(anc.join("target").join(triple).join("release"));
            rt_roots.push(anc.join("target").join(triple).join("debug"));
        }
        let ws_target = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../target"));
        rt_roots.push(
            ws_target
                .join("wasm-sysroot")
                .join("lib")
                .join("coblang")
                .join(triple),
        );
        rt_roots.push(ws_target.join(triple).join("release"));
        rt_roots.push(ws_target.join(triple).join("debug"));
    }
    rt_roots
}

/// Searches candidate sysroot and `WASI_SDK_PATH` directories for WASI `libc.a`.
///
/// # Arguments
///
/// * `target_kind` - Active WASI [`WasmTargetTripleKind`].
/// * `rt_dir` - Directory where `libcoblang_rt.a` was located.
/// * `explicit_sysroot` - Optional `--wasm-sysroot` path.
/// * `env_lookup` - Environment variable reader callback.
/// * `fs_probe` - Filesystem probe implementation.
fn locate_wasi_libc_dir(
    target_kind: WasmTargetTripleKind,
    rt_dir: &Path,
    explicit_sysroot: Option<&Path>,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    fs_probe: &dyn WasmFsProbe,
) -> Option<PathBuf> {
    let triple = target_kind.canonical_triple_str();
    let subdirs = [triple, "wasm32-wasip1", "wasm32-wasi"];
    let mut bases: Vec<PathBuf> = vec![rt_dir.to_path_buf(), rt_dir.join("sysroot")];
    if let Some(exp) = explicit_sysroot {
        bases.push(exp.join("lib").join("coblang").join(triple).join("sysroot"));
        bases.push(exp.join("sysroot"));
        bases.push(exp.to_path_buf());
        bases.push(exp.join("share").join("wasi-sysroot"));
    }
    let coblang_sys_env = env_lookup("COBLANG_WASM_SYSROOT");
    for val in [&coblang_sys_env, &env_lookup("WASI_SDK_PATH")]
        .into_iter()
        .flatten()
    {
        if !val.trim().is_empty() {
            let p = PathBuf::from(val.trim());
            bases.push(p.join("lib").join("coblang").join(triple).join("sysroot"));
            bases.push(p.join("sysroot"));
            bases.push(p.clone());
            bases.push(p.join("share").join("wasi-sysroot"));
        }
    }
    if coblang_sys_env.is_none() {
        let ws_sys = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../target/wasm-sysroot"
        ));
        bases.push(
            ws_sys
                .join("lib")
                .join("coblang")
                .join(triple)
                .join("sysroot"),
        );
    }

    for base in bases {
        if fs_probe.is_file(&base.join("libc.a")) {
            return Some(base);
        }
        for sub in subdirs {
            let cand = base.join("lib").join(sub);
            if fs_probe.is_file(&cand.join("libc.a")) {
                return Some(cand);
            }
        }
    }
    if let Some(rustc_sysroot) = fs_probe.query_rustc_sysroot() {
        let rustlib = rustc_sysroot.join("lib").join("rustlib");
        for sub in subdirs {
            let sc = rustlib.join(sub).join("lib").join("self-contained");
            if fs_probe.is_file(&sc.join("libc.a")) {
                return Some(sc);
            }
        }
    }
    None
}

/// Builds a [`DiscoveredWasmSysroot`] for `wasm32-unknown-unknown` or `wasm64-unknown-unknown`,
/// attaching optional staged freestanding `libc.a` and `crt1-*.o` artifacts when present.
///
/// # Arguments
///
/// * `target_kind` - Freestanding [`WasmTargetTripleKind`].
/// * `rt_dir` - Directory where `runtime_archive` was located.
/// * `runtime_archive` - Resolved `libcoblang_rt.a` (or `libcoblang_rt_lto.a`) path.
/// * `explicit_sysroot` - Optional `--wasm-sysroot` path.
/// * `env_lookup` - Environment variable reader callback.
/// * `fs_probe` - Filesystem probe implementation.
fn build_freestanding_sysroot(
    target_kind: WasmTargetTripleKind,
    rt_dir: &Path,
    runtime_archive: PathBuf,
    explicit_sysroot: Option<&Path>,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    fs_probe: &dyn WasmFsProbe,
) -> DiscoveredWasmSysroot {
    let fs_lib_dir =
        locate_freestanding_libc_dir(target_kind, rt_dir, explicit_sysroot, env_lookup, fs_probe);
    let crt1_command_obj = fs_lib_dir.as_ref().and_then(|dir| {
        ["crt1-command.o", "crt1.o"]
            .into_iter()
            .map(|n| dir.join(n))
            .find(|p| fs_probe.is_file(p))
    });
    let crt1_reactor_obj = fs_lib_dir
        .as_ref()
        .map(|dir| dir.join("crt1-reactor.o"))
        .filter(|p| fs_probe.is_file(p));
    let builtins = fs_lib_dir
        .as_ref()
        .and_then(|dir| locate_clang_builtins(target_kind, dir, env_lookup, fs_probe))
        .or_else(|| locate_clang_builtins(target_kind, rt_dir, env_lookup, fs_probe));
    DiscoveredWasmSysroot {
        runtime_archive,
        wasi_lib_dir: fs_lib_dir,
        wasi_emulated_libs: Vec::new(),
        crt1_command_obj,
        crt1_reactor_obj,
        clang_builtins_archive: builtins,
    }
}

/// Searches candidate staged sysroot directories for a freestanding `wasm32-unknown-unknown` or
/// `wasm64-unknown-unknown` `libc.a` archive without consulting `WASI_SDK_PATH`.
///
/// # Arguments
///
/// * `target_kind` - Freestanding [`WasmTargetTripleKind`].
/// * `rt_dir` - Directory where `libcoblang_rt.a` was located.
/// * `explicit_sysroot` - Optional `--wasm-sysroot` path.
/// * `env_lookup` - Environment variable reader callback.
/// * `fs_probe` - Filesystem probe implementation.
fn locate_freestanding_libc_dir(
    target_kind: WasmTargetTripleKind,
    rt_dir: &Path,
    explicit_sysroot: Option<&Path>,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    fs_probe: &dyn WasmFsProbe,
) -> Option<PathBuf> {
    let triple = target_kind.canonical_triple_str();
    let mut bases: Vec<PathBuf> = vec![rt_dir.join("sysroot"), rt_dir.to_path_buf()];
    if let Some(exp) = explicit_sysroot {
        bases.push(exp.join("lib").join("coblang").join(triple).join("sysroot"));
        bases.push(exp.join("sysroot"));
        bases.push(exp.to_path_buf());
    } else if let Some(val) = env_lookup("COBLANG_WASM_SYSROOT").filter(|v| !v.trim().is_empty()) {
        let p = PathBuf::from(val.trim());
        bases.push(p.join("lib").join("coblang").join(triple).join("sysroot"));
        bases.push(p.join("sysroot"));
        bases.push(p);
    }
    for base in bases {
        let triple_cand = base.join("lib").join(triple);
        if fs_probe.is_file(&triple_cand.join("libc.a")) {
            return Some(triple_cand);
        }
    }
    None
}

/// Locates optional `libclang_rt.builtins-wasm{32,64}.a` adjacent to `base_dir` or (for 32-bit targets) inside `WASI_SDK_PATH`.
///
/// # Arguments
///
/// * `target_kind` - Target [`WasmTargetTripleKind`] determining 32-bit vs 64-bit archive naming.
/// * `base_dir` - Sysroot library directory to check first.
/// * `env_lookup` - Environment variable reader callback.
/// * `fs_probe` - Filesystem probe implementation.
fn locate_clang_builtins(
    target_kind: WasmTargetTripleKind,
    base_dir: &Path,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    fs_probe: &dyn WasmFsProbe,
) -> Option<PathBuf> {
    let builtins_name = if target_kind.is_memory64() {
        "libclang_rt.builtins-wasm64.a"
    } else {
        "libclang_rt.builtins-wasm32.a"
    };
    let direct = base_dir.join(builtins_name);
    if fs_probe.is_file(&direct) {
        return Some(direct);
    }
    if !target_kind.is_memory64()
        && let Some(sdk) = env_lookup("WASI_SDK_PATH").filter(|v| !v.trim().is_empty())
    {
        let clang_root = Path::new(sdk.trim()).join("lib").join("clang");
        for ver in fs_probe.list_dir_names(&clang_root) {
            for sub in ["wasi", "wasip1", "wasm32-unknown-wasip1"] {
                let cand = clang_root
                    .join(&ver)
                    .join("lib")
                    .join(sub)
                    .join(builtins_name);
                if fs_probe.is_file(&cand) {
                    return Some(cand);
                }
            }
        }
    }
    None
}

/// Executes a [`WasmLinkerSpec`] via `std::process::Command` and returns `Ok(())` on zero exit status.
///
/// # Arguments
///
/// * `spec` - Complete [`WasmLinkerSpec`].
///
/// # Errors
///
/// Returns [`CoblangError::LinkerInvocation`] if spawning `spec.linker.path` fails or exits non-zero.
pub fn invoke_wasm_linker(spec: &WasmLinkerSpec) -> Result<()> {
    let _ignored = std::fs::remove_file(&spec.output_path);
    let args = spec.build_args();
    let linker_disp = spec.linker.path.display().to_string();
    let output = Command::new(&spec.linker.path)
        .args(&args)
        .output()
        .map_err(|err| CoblangError::LinkerInvocation {
            linker_bin: PathBuf::from(linker_disp.clone()),
            exit_code: coblang_common::ProcessExitStatus::Unavailable,
            stderr: err.to_string(),
        })?;
    if !output.status.success() {
        return Err(CoblangError::LinkerInvocation {
            linker_bin: PathBuf::from(linker_disp),
            exit_code: coblang_common::ProcessExitStatus::from_option(output.status.code()),
            stderr: format_combined_command_error(&output.stdout, &output.stderr),
        });
    }
    Ok(())
}
