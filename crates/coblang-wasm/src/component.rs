//! WASI Preview 2 Component Model packager driving `wasm-tools component embed` and
//! `wasm-tools component new --adapt wasi_snapshot_preview1=<adapter.wasm>` behind a mockable
//! [`WasmComponentToolPort`] boundary.

#![forbid(unsafe_code)]

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use coblang_common::{CoblangError, Result};

use crate::wasm_binary::{WasmArtifactFormat, validate_and_profile_wasm_file};

/// Selects between the WASI Preview 1 -> Preview 2 Command (`_start`) and Reactor (`_initialize`)
/// component adapter modules distributed with `wasi-sdk` / `wasmtime`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ComponentAdapterFlavor {
    /// Executable command adapter (`wasi_snapshot_preview1.command.wasm`).
    Command,
    /// Library/subprogram reactor adapter (`wasi_snapshot_preview1.reactor.wasm`).
    Reactor,
}

impl ComponentAdapterFlavor {
    /// Returns the canonical `wasi-sdk` / `wasmtime` adapter filename for this flavor.
    #[must_use]
    pub const fn canonical_filename(self) -> &'static str {
        match self {
            Self::Command => "wasi_snapshot_preview1.command.wasm",
            Self::Reactor => "wasi_snapshot_preview1.reactor.wasm",
        }
    }
}

/// Complete specification for wrapping a core `.wasm` module into a WASI Preview 2 component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentPackageSpec {
    /// Input core WebAssembly module path (`\0asm\x01\x00\x00\x00`).
    pub core_wasm_path: PathBuf,
    /// Output WASI Preview 2 component binary path (`\0asm\x0d\x00\x01\x00`).
    pub output_component_path: PathBuf,
    /// Optional `.wit` interface file embedded via `wasm-tools component embed` before componentization.
    pub wit_path: Option<PathBuf>,
    /// Optional explicit WIT `world` name passed as `--world <name>` during `component embed`.
    pub wit_world: Option<String>,
    /// Command vs Reactor WASI P1->P2 adapter flavor.
    pub adapter_flavor: ComponentAdapterFlavor,
    /// Optional explicit path to the WASI P1->P2 adapter `.wasm` file.
    pub explicit_adapter_path: Option<PathBuf>,
    /// Optional explicit path to the `wasm-tools` executable.
    pub explicit_wasm_tools_bin: Option<PathBuf>,
    /// Optional `wasm-sysroot` root directory searched for bundled WASI P2 adapters.
    pub wasm_sysroot_dir: Option<PathBuf>,
}

/// Captured exit status and standard stream output from a `wasm-tools` subprocess invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmComponentToolExit {
    /// Exit status code (`Some(0)` on success; `None` if terminated by signal).
    pub status_code: Option<i32>,
    /// Captured UTF-8 `stdout`.
    pub stdout: String,
    /// Captured UTF-8 `stderr`.
    pub stderr: String,
}

/// Dependency-inversion port executing `wasm-tools` subcommands (mockable for 100% deterministic unit tests).
pub trait WasmComponentToolPort {
    /// Invokes `bin` (`wasm-tools`) with `args` and returns its [`WasmComponentToolExit`].
    ///
    /// # Arguments
    ///
    /// * `bin` - Resolved `wasm-tools` executable path.
    /// * `args` - Ordered CLI arguments passed to `wasm-tools`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::WasmComponentPackaging`] if spawning the tool subprocess fails.
    fn run_wasm_tools(&self, bin: &Path, args: &[OsString]) -> Result<WasmComponentToolExit>;
}

/// Production [`WasmComponentToolPort`] spawning `wasm-tools` via [`std::process::Command`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessWasmComponentToolRunner;

impl WasmComponentToolPort for ProcessWasmComponentToolRunner {
    /// Spawns `bin` (`wasm-tools`) with `args` via [`Command`] and captures stdout/stderr.
    ///
    /// # Arguments
    ///
    /// * `bin` - Resolved `wasm-tools` executable path.
    /// * `args` - CLI arguments passed to `wasm-tools`.
    fn run_wasm_tools(&self, bin: &Path, args: &[OsString]) -> Result<WasmComponentToolExit> {
        let out = Command::new(bin).args(args).output().map_err(|err| {
            CoblangError::WasmComponentPackaging {
                target: bin.display().to_string(),
                stage: coblang_common::WasmComponentStage::ToolSpawn,
                message: format!("failed to execute `{}`: {err}", bin.display()),
            }
        })?;
        Ok(WasmComponentToolExit {
            status_code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

/// Collects `.wasm-cache/bin`, `target/wasm-cache/bin`, and `.wasm-cache/wasm-tools/*` search
/// directories across all ancestor directories of `roots`.
///
/// # Arguments
///
/// * `roots` - Starting directories (such as `current_dir` and the crate manifest directory) whose
///   ancestor chains are probed for `.wasm-cache`.
#[must_use]
pub fn collect_wasm_tools_cache_dirs(roots: &[&Path]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for anc in roots.iter().copied().flat_map(Path::ancestors) {
        let cache_root = anc.join(".wasm-cache");
        dirs.push(cache_root.join("bin"));
        dirs.push(anc.join("target").join("wasm-cache").join("bin"));
        if let Ok(entries) = fs::read_dir(cache_root.join("wasm-tools")) {
            dirs.extend(entries.flatten().map(|e| e.path()));
        }
    }
    dirs.push(PathBuf::from(".wasm-cache").join("bin"));
    dirs.push(PathBuf::from("target").join("wasm-cache").join("bin"));
    dirs
}

/// Locates the `wasm-tools` binary from `explicit`, `COBLANG_WASM_TOOLS`, `.wasm-cache`, or `PATH`.
///
/// # Arguments
///
/// * `explicit` - Optional caller-supplied path to `wasm-tools`.
///
/// # Errors
///
/// Returns [`CoblangError::WasmComponentPackaging`] if no `wasm-tools` executable is found.
pub fn discover_wasm_tools(explicit: Option<&Path>) -> Result<PathBuf> {
    let env_override = env::var_os("COBLANG_WASM_TOOLS").map(PathBuf::from);
    let cwd = env::current_dir().ok();
    let mut roots: Vec<&Path> = cwd.as_deref().into_iter().collect();
    roots.push(Path::new(env!("CARGO_MANIFEST_DIR")));
    let mut dirs = collect_wasm_tools_cache_dirs(&roots);
    dirs.extend(env::var_os("PATH").iter().flat_map(|p| env::split_paths(p)));
    discover_wasm_tools_with_candidates(explicit, env_override.as_deref(), &dirs)
}

/// Pure path-probing helper backing [`discover_wasm_tools`].
///
/// # Arguments
///
/// * `explicit` - Optional explicit CLI override path.
/// * `env_override` - Optional `COBLANG_WASM_TOOLS` path.
/// * `search_dirs` - Ordered directories probed for `wasm-tools` / `wasm-tools.exe`.
///
/// # Errors
///
/// Returns [`CoblangError::WasmComponentPackaging`] if `explicit` does not exist or no candidate matches.
pub fn discover_wasm_tools_with_candidates(
    explicit: Option<&Path>,
    env_override: Option<&Path>,
    search_dirs: &[PathBuf],
) -> Result<PathBuf> {
    if let Some(exp) = explicit {
        if exp.is_file() {
            return Ok(exp.to_path_buf());
        }
        return Err(CoblangError::WasmComponentPackaging {
            target: exp.display().to_string(),
            stage: coblang_common::WasmComponentStage::ToolLocate,
            message: format!(
                "explicit wasm-tools binary `{}` does not exist",
                exp.display()
            ),
        });
    }
    if let Some(env_bin) = env_override
        && env_bin.is_file()
    {
        return Ok(env_bin.to_path_buf());
    }
    for dir in search_dirs {
        for name in ["wasm-tools", "wasm-tools.exe"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(CoblangError::WasmComponentPackaging {
        target: String::from("wasm32-wasip2"),
        stage: coblang_common::WasmComponentStage::ToolLocate,
        message: String::from(
            "`wasm-tools` executable not found in COBLANG_WASM_TOOLS, .wasm-cache/bin, or PATH",
        ),
    })
}

/// Locates the WASI Preview 1 -> Preview 2 component adapter `.wasm` for `flavor`.
///
/// # Arguments
///
/// * `flavor` - [`ComponentAdapterFlavor::Command`] or [`ComponentAdapterFlavor::Reactor`].
/// * `explicit` - Optional explicit adapter `.wasm` path.
/// * `sysroot` - Optional `wasm-sysroot` root directory.
///
/// # Errors
///
/// Returns [`CoblangError::WasmComponentPackaging`] (`stage: "adapter-locate"`) if no adapter exists.
pub fn discover_wasi_p2_adapter(
    flavor: ComponentAdapterFlavor,
    explicit: Option<&Path>,
    sysroot: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(exp) = explicit {
        if exp.is_file() {
            return Ok(exp.to_path_buf());
        }
        return Err(CoblangError::WasmComponentPackaging {
            target: String::from("wasm32-wasip2"),
            stage: coblang_common::WasmComponentStage::AdapterLocate,
            message: format!(
                "explicit WASI P2 adapter `{}` does not exist",
                exp.display()
            ),
        });
    }

    let filename = flavor.canonical_filename();
    let mut candidates = Vec::new();
    if let Some(root) = sysroot {
        candidates.push(
            root.join("lib")
                .join("coblang")
                .join("wasm32-wasip2")
                .join("adapters")
                .join(filename),
        );
        candidates.push(root.join("adapters").join(filename));
        candidates.push(
            root.join("share")
                .join("wasi-sysroot")
                .join("lib")
                .join("wasm32-wasip2")
                .join(filename),
        );
    }
    candidates.push(PathBuf::from(".wasm-cache").join("adapters").join(filename));
    candidates.push(
        PathBuf::from("target")
            .join("wasm-cache")
            .join("adapters")
            .join(filename),
    );
    candidates.push(
        PathBuf::from("target")
            .join("wasm-sysroot")
            .join("lib")
            .join("coblang")
            .join("wasm32-wasip2")
            .join("adapters")
            .join(filename),
    );

    for cand in &candidates {
        if cand.is_file() {
            return Ok(cand.clone());
        }
    }

    let searched: Vec<String> = candidates.iter().map(|p| p.display().to_string()).collect();
    Err(CoblangError::WasmComponentPackaging {
        target: String::from("wasm32-wasip2"),
        stage: coblang_common::WasmComponentStage::AdapterLocate,
        message: format!(
            "WASI Preview 2 adapter `{filename}` not found (searched: {})",
            searched.join(", ")
        ),
    })
}

/// Packages a core WebAssembly module into a WASI Preview 2 Component Model binary (`.wasm`),
/// optionally embedding `.wit` metadata first.
///
/// # Arguments
///
/// * `spec` - Component input/output, `.wit`, adapter, and tool discovery configuration.
/// * `runner` - [`WasmComponentToolPort`] executing `wasm-tools`.
///
/// # Errors
///
/// Returns [`CoblangError::WasmBinaryValidation`] if `spec.core_wasm_path` is malformed, or
/// [`CoblangError::WasmComponentPackaging`] if `wasm-tools`, the WASI P2 adapter, `component embed`,
/// or `component new` fails.
pub fn package_wasip2_component(
    spec: &ComponentPackageSpec,
    runner: &dyn WasmComponentToolPort,
) -> Result<PathBuf> {
    let summary = validate_and_profile_wasm_file(&spec.core_wasm_path)?;
    if summary.format == WasmArtifactFormat::ComponentModel && spec.wit_path.is_none() {
        if spec.core_wasm_path != spec.output_component_path {
            fs::copy(&spec.core_wasm_path, &spec.output_component_path)?;
        }
        return Ok(spec.output_component_path.clone());
    }

    let wasm_tools = discover_wasm_tools(spec.explicit_wasm_tools_bin.as_deref())?;
    let uses_wasi_p1 = summary
        .imports
        .iter()
        .any(|imp| imp.module == "wasi_snapshot_preview1");
    let has_native_wasi_p2_run = summary
        .exports
        .iter()
        .any(|exp| exp.name.starts_with("wasi:cli/run"));
    let effective_adapter_flavor = if has_native_wasi_p2_run && spec.explicit_adapter_path.is_none()
    {
        ComponentAdapterFlavor::Reactor
    } else {
        spec.adapter_flavor
    };
    let maybe_adapter = if uses_wasi_p1 || spec.explicit_adapter_path.is_some() {
        Some(discover_wasi_p2_adapter(
            effective_adapter_flavor,
            spec.explicit_adapter_path.as_deref(),
            spec.wasm_sysroot_dir.as_deref(),
        )?)
    } else {
        None
    };

    let (component_input, temp_embedded) = if let Some(wit_file) = &spec.wit_path {
        let embedded_path = spec
            .output_component_path
            .with_extension("embedded.tmp.wasm");
        run_wit_embed_stage(
            &wasm_tools,
            wit_file,
            spec.wit_world.as_deref(),
            &spec.core_wasm_path,
            &embedded_path,
            runner,
        )?;
        (embedded_path.clone(), Some(embedded_path))
    } else {
        (spec.core_wasm_path.clone(), None)
    };

    let new_res = run_component_new_stage(
        &wasm_tools,
        &component_input,
        maybe_adapter.as_deref(),
        &spec.output_component_path,
        runner,
    );
    if let Some(tmp) = temp_embedded {
        let _ignored = fs::remove_file(tmp);
    }
    new_res?;
    Ok(spec.output_component_path.clone())
}

/// Runs `wasm-tools component embed <wit> [--world <world>] <core.wasm> -o <embedded.wasm>`.
///
/// # Arguments
///
/// * `wasm_tools` - Path to `wasm-tools`.
/// * `wit_file` - `.wit` file or directory path.
/// * `wit_world` - Optional explicit WIT `world` identifier.
/// * `core_wasm` - Input core `.wasm` path.
/// * `embedded_out` - Temporary embedded `.wasm` output path.
/// * `runner` - Tool execution port.
///
/// # Errors
///
/// Returns [`CoblangError::WasmComponentPackaging`] (`stage: "wit-embed"`) if `wasm-tools` exits non-zero.
fn run_wit_embed_stage(
    wasm_tools: &Path,
    wit_file: &Path,
    wit_world: Option<&str>,
    core_wasm: &Path,
    embedded_out: &Path,
    runner: &dyn WasmComponentToolPort,
) -> Result<()> {
    let mut args: Vec<OsString> = vec![
        OsString::from("component"),
        OsString::from("embed"),
        wit_file.as_os_str().to_os_string(),
    ];
    if let Some(world) = wit_world {
        args.push(OsString::from("--world"));
        args.push(OsString::from(world));
    }
    args.push(core_wasm.as_os_str().to_os_string());
    args.push(OsString::from("-o"));
    args.push(embedded_out.as_os_str().to_os_string());

    let exit = runner.run_wasm_tools(wasm_tools, &args)?;
    if exit.status_code != Some(0) {
        let _ignored = fs::remove_file(embedded_out);
        return Err(CoblangError::WasmComponentPackaging {
            target: core_wasm.display().to_string(),
            stage: coblang_common::WasmComponentStage::WitEmbed,
            message: format!(
                "wasm-tools component embed failed (exit {:?}): {}",
                exit.status_code,
                exit.stderr.trim()
            ),
        });
    }
    Ok(())
}

/// Runs `wasm-tools component new <input.wasm> [--adapt wasi_snapshot_preview1=<adapter.wasm>] -o <out.wasm>`.
///
/// # Arguments
///
/// * `wasm_tools` - Path to `wasm-tools`.
/// * `input_wasm` - Core (or WIT-embedded) `.wasm` path.
/// * `adapter` - Optional WASI P1->P2 adapter `.wasm` path.
/// * `output_component` - Destination WASI Preview 2 component `.wasm` path.
/// * `runner` - Tool execution port.
///
/// # Errors
///
/// Returns [`CoblangError::WasmComponentPackaging`] (`stage: "component-new"`) if `wasm-tools` exits non-zero.
fn run_component_new_stage(
    wasm_tools: &Path,
    input_wasm: &Path,
    adapter: Option<&Path>,
    output_component: &Path,
    runner: &dyn WasmComponentToolPort,
) -> Result<()> {
    let mut args: Vec<OsString> = vec![
        OsString::from("component"),
        OsString::from("new"),
        input_wasm.as_os_str().to_os_string(),
    ];
    if let Some(ad) = adapter {
        let mut adapt_arg = OsString::from("wasi_snapshot_preview1=");
        adapt_arg.push(ad.as_os_str());
        args.push(OsString::from("--adapt"));
        args.push(adapt_arg);
    }
    args.push(OsString::from("-o"));
    args.push(output_component.as_os_str().to_os_string());

    let exit = runner.run_wasm_tools(wasm_tools, &args)?;
    if exit.status_code != Some(0) {
        return Err(CoblangError::WasmComponentPackaging {
            target: output_component.display().to_string(),
            stage: coblang_common::WasmComponentStage::ComponentNew,
            message: format!(
                "wasm-tools component new failed (exit {:?}): {}",
                exit.status_code,
                exit.stderr.trim()
            ),
        });
    }
    Ok(())
}
