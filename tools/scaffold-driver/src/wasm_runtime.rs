//! WebAssembly WIT/ESM host-glue sidecar emission, WASI Preview 2 component packaging, `\0asm`
//! binary detection, and `wasmtime` CLI execution for `coblang`, `cobc-shim`, and `cobcrun-shim`.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use coblang_common::{CoblangError, CompilationMode, Result, WasmTargetTripleKind};
use coblang_diag::SymbolInterner;
use coblang_hir::ResolvedHirModule;
use coblang_wasm::{
    ComponentAdapterFlavor, ComponentPackageSpec, ProcessWasmComponentToolRunner,
    ValidatedWasmArtifactSummary, WasmArtifactFormat, WasmExternalKind, WitDocumentOptions,
    discover_wasi_p2_adapter, discover_wasm_tools, generate_js_ts_glue_for_hir,
    generate_wit_for_hir, package_wasip2_component, validate_and_profile_wasm_file,
    write_js_ts_glue_files,
};

use crate::ParsedDriverInvocation;
use crate::cli_features::ensure_parent_dir;

/// Returns `true` when `path` is an existing regular file beginning with the 4-byte `\0asm` magic header.
///
/// # Arguments
///
/// * `path` - Candidate filesystem path to inspect.
#[must_use]
pub fn has_wasm_magic_header(path: &Path) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut header = [0_u8; 4];
    file.read_exact(&mut header).is_ok() && header == *b"\0asm"
}

/// Pure path-probing helper resolving the `wasmtime` executable from an optional explicit override
/// or ordered `search_dirs`.
///
/// # Arguments
///
/// * `explicit_env` - Optional `COBLANG_WASMTIME` path string. When non-empty, only this path is
///   accepted so callers can deterministically test missing-runtime diagnostics.
/// * `search_dirs` - Ordered directories searched for `wasmtime` or `wasmtime.exe`.
#[must_use]
pub fn resolve_wasmtime_with_candidates(
    explicit_env: Option<&str>,
    search_dirs: &[PathBuf],
) -> Option<PathBuf> {
    if let Some(raw) = explicit_env.map(str::trim).filter(|s| !s.is_empty()) {
        let candidate = PathBuf::from(raw);
        return candidate.is_file().then_some(candidate);
    }
    for dir in search_dirs {
        for name in ["wasmtime", "wasmtime.exe"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Collects `.wasm-cache/bin`, `target/wasm-cache/bin`, and `.wasm-cache/wasmtime/*` search
/// directories across all ancestor directories of `roots`.
///
/// # Arguments
///
/// * `roots` - Starting directories (such as `current_dir` and the crate manifest directory) whose
///   ancestor chains are probed for `.wasm-cache`.
#[must_use]
pub fn collect_wasmtime_cache_dirs(roots: &[&Path]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for anc in roots.iter().copied().flat_map(Path::ancestors) {
        let cache_root = anc.join(".wasm-cache");
        dirs.push(cache_root.join("bin"));
        dirs.push(anc.join("target").join("wasm-cache").join("bin"));
        if let Ok(entries) = fs::read_dir(cache_root.join("wasmtime")) {
            dirs.extend(entries.flatten().flat_map(|e| {
                let sub = e.path();
                [sub.join("bin"), sub]
            }));
        }
    }
    dirs.push(PathBuf::from(".wasm-cache").join("bin"));
    dirs.push(PathBuf::from("target").join("wasm-cache").join("bin"));
    dirs
}

/// Returns `true` when `wasmtime_bin` advertises the `-W shared-memory[=y|n]` CLI option (Wasmtime 30+).
///
/// Wasmtime <= 29 enables shared linear memory via `-W threads=y` alone and rejects `-W shared-memory=y`,
/// whereas Wasmtime 30+ requires `-W shared-memory=y` in addition to `-W threads=y`.
///
/// # Arguments
///
/// * `wasmtime_bin` - Resolved `wasmtime` executable path queried via `run -W help`.
#[must_use]
pub fn probe_wasmtime_shared_memory_flag(wasmtime_bin: &Path) -> bool {
    let needle = b"shared-memory";
    Command::new(wasmtime_bin)
        .args(["run", "-W", "help"])
        .output()
        .is_ok_and(|out| out.stdout.windows(needle.len()).any(|w| w == needle))
}

/// Locates the `wasmtime` CLI executable using `env_vars` (`COBLANG_WASMTIME`, `PATH`),
/// `.wasm-cache`, `target/wasm-cache/bin`, and `~/.wasmtime/bin`.
///
/// # Arguments
///
/// * `env_vars` - Per-invocation `(KEY, VALUE)` environment overrides.
#[must_use]
pub fn resolve_wasmtime_binary(env_vars: &[(String, String)]) -> Option<PathBuf> {
    let explicit = env_vars
        .iter()
        .rfind(|(k, _)| k == "COBLANG_WASMTIME")
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var("COBLANG_WASMTIME").ok());

    let cwd = std::env::current_dir().ok();
    let mut roots: Vec<&Path> = cwd.as_deref().into_iter().collect();
    roots.push(Path::new(env!("CARGO_MANIFEST_DIR")));
    let mut dirs = collect_wasmtime_cache_dirs(&roots);
    let home_os = env_vars
        .iter()
        .rfind(|(k, _)| k.eq_ignore_ascii_case("HOME"))
        .map(|(_, v)| std::ffi::OsString::from(v))
        .or_else(|| std::env::var_os("HOME"));
    dirs.extend(home_os.map(|home| PathBuf::from(home).join(".wasmtime").join("bin")));
    let path_os = env_vars
        .iter()
        .rfind(|(k, _)| k.eq_ignore_ascii_case("PATH"))
        .map(|(_, v)| std::ffi::OsString::from(v))
        .or_else(|| std::env::var_os("PATH"));
    dirs.extend(path_os.iter().flat_map(|p| std::env::split_paths(p)));
    resolve_wasmtime_with_candidates(explicit.as_deref(), &dirs)
}

/// Searches `cwd` and `search_dirs` for a WebAssembly module (`\0asm`) matching `target`
/// (`<target>`, `<target>.wasm`, `<target>.so`, and case-folded variants) for `cobcrun-shim`.
///
/// # Arguments
///
/// * `target` - Target program name or path supplied to `cobcrun`.
/// * `search_dirs` - Ordered `-M` / `COB_LIBRARY_PATH` module search directories.
/// * `cwd` - Working directory for relative `target` paths.
#[must_use]
pub fn find_wasm_module_for_cobcrun(
    target: &str,
    search_dirs: &[PathBuf],
    cwd: &Path,
) -> Option<PathBuf> {
    let direct = cwd.join(target);
    if has_wasm_magic_header(&direct) {
        return Some(direct);
    }
    let upper = target.to_ascii_uppercase();
    let lower = target.to_ascii_lowercase();
    let candidates = [
        String::from(target),
        format!("{target}.wasm"),
        format!("{target}.so"),
        format!("{upper}.wasm"),
        format!("{upper}.so"),
        format!("{lower}.wasm"),
        format!("{lower}.so"),
    ];
    for dir in search_dirs {
        for cand_name in &candidates {
            let cand = dir.join(cand_name);
            if has_wasm_magic_header(&cand) {
                return Some(cand);
            }
        }
    }
    None
}

/// Resolves the exported function name to pass to `wasmtime run --invoke <FN>` when executing a
/// reactor `.wasm` module (`-m`) that does not export `_start`.
///
/// Returns `None` for WASI Preview 2 components or core modules exporting `_start`, and
/// `Some((export_name, has_return_value))` for reactor modules.
///
/// # Arguments
///
/// * `summary` - Validated WebAssembly binary summary from [`validate_and_profile_wasm_file`].
/// * `requested_entry` - Optional COBOL target/module name requested by `cobcrun`.
#[must_use]
pub fn resolve_wasm_reactor_invoke_export(
    summary: &ValidatedWasmArtifactSummary,
    requested_entry: Option<&str>,
) -> Option<(String, bool)> {
    if summary.format == WasmArtifactFormat::ComponentModel
        || summary.exports.iter().any(|e| e.name == "_start")
    {
        return None;
    }
    let normalized_req = requested_entry.map(|raw| {
        Path::new(raw)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(raw)
            .replace('-', "_")
            .to_ascii_uppercase()
    });
    if let Some(req) = normalized_req.as_deref()
        && let Some(hit) = summary.exports.iter().find(|e| {
            e.kind == WasmExternalKind::Func && e.name.replace('-', "_").eq_ignore_ascii_case(req)
        })
    {
        let has_ret = hit
            .signature
            .as_ref()
            .is_some_and(|sig| !sig.results.is_empty());
        return Some((hit.name.clone(), has_ret));
    }
    let fallback = summary.exports.iter().find(|e| {
        e.kind == WasmExternalKind::Func
            && !matches!(
                e.name.as_str(),
                "_initialize" | "__wasm_call_ctors" | "wizer.initialize"
            )
            && !e.name.starts_with("cob_")
            && !e.name.starts_with("coblang_rt_")
    })?;
    let has_ret = fallback
        .signature
        .as_ref()
        .is_some_and(|sig| !sig.results.is_empty());
    Some((fallback.name.clone(), has_ret))
}

/// Complete specification for constructing a `wasmtime run` command line.
#[derive(Debug, Clone)]
pub struct WasmtimeInvocationPlan<'a> {
    /// Filesystem path to the `.wasm` executable, reactor module, or WASI P2 component.
    pub wasm_path: &'a Path,
    /// Optional `argv[0]` override passed via `--argv0` on command invocations.
    pub argv0: Option<&'a str>,
    /// Guest CLI arguments forwarded after `-- <wasm_path>`.
    pub guest_args: &'a [String],
    /// Explicit `(KEY, VALUE)` environment overrides forwarded via `--env KEY=VALUE`.
    pub env_vars: &'a [(String, String)],
    /// Working directory preopened via `--dir=.` (and `--dir=<cwd>`).
    pub cwd: &'a Path,
    /// Optional reactor export name passed via `--invoke <FN>`.
    pub invoke_export: Option<&'a str>,
}

/// Appends `--dir=<dir>` (and optional `--dir=<dir>::<guest_alias>`) onto `args` when `dir` is a
/// non-`.` path free of `::` separators.
///
/// # Arguments
///
/// * `args` - Mutable `wasmtime` CLI argument vector.
/// * `dir` - Host directory path to preopen.
/// * `guest_alias` - Optional guest alias (e.g. `Some("/tmp")`) mounted when `dir != alias`.
pub fn append_preopen_dir_arg(args: &mut Vec<String>, dir: &Path, guest_alias: Option<&str>) {
    let dir_s = dir.to_string_lossy();
    if dir_s.is_empty() || dir_s == "." || dir_s.contains("::") {
        return;
    }
    args.push(format!("--dir={dir_s}"));
    if let Some(alias) = guest_alias
        && dir != Path::new(alias)
    {
        args.push(format!("--dir={dir_s}::{alias}"));
    }
}

/// Builds deterministic `wasmtime run` CLI arguments enabling `tail-call`, `simd`, and
/// `relaxed-simd`, preopening `.`, `cwd`, and `/tmp`, and forwarding `COB_*` / `DD_*` environment
/// variables.
///
/// # Arguments
///
/// * `plan` - Strongly-typed [`WasmtimeInvocationPlan`].
#[must_use]
pub fn build_wasmtime_run_args(plan: &WasmtimeInvocationPlan<'_>) -> Vec<String> {
    let ambient: Vec<(String, String)> = std::env::vars().collect();
    build_wasmtime_run_args_with_ambient(plan, &ambient)
}

/// Returns `true` when ambient host environment variable `key` should be inherited by a WASI guest.
///
/// # Arguments
///
/// * `key` - Host environment variable name.
#[must_use]
pub fn should_forward_env_to_wasm_guest(key: &str) -> bool {
    key.starts_with("COB_")
        || key.starts_with("COBLANG_")
        || key.starts_with("DD_")
        || key.starts_with("dd_")
        || matches!(
            key,
            "TMPDIR"
                | "TZ"
                | "LANG"
                | "USER"
                | "LOGNAME"
                | "USERNAME"
                | "TERM"
                | "SOURCE_DATE_EPOCH"
        )
}

/// Builds deterministic `wasmtime run` CLI arguments using an explicit `ambient_vars` slice.
///
/// Forwards inherited `COB_*`, `COBLANG_*`, `DD_*`, `dd_*`, `TMPDIR`, `TZ`, `LANG`, `USER`, and `TERM`
/// host environment variables, plus `+atomics` / `memory64` flags when present on `plan.wasm_path`.
///
/// # Arguments
///
/// * `plan` - Strongly-typed [`WasmtimeInvocationPlan`].
/// * `ambient_vars` - Ambient `(KEY, VALUE)` host environment pairs.
#[must_use]
pub fn build_wasmtime_run_args_with_ambient(
    plan: &WasmtimeInvocationPlan<'_>,
    ambient_vars: &[(String, String)],
) -> Vec<String> {
    let mut args = vec![
        String::from("run"),
        String::from("-C"),
        String::from("cache=n"),
        String::from("-O"),
        String::from("opt-level=0"),
        String::from("-O"),
        String::from("regalloc-algorithm=single-pass"),
        String::from("-W"),
        String::from("tail-call=y"),
        String::from("-W"),
        String::from("simd=y"),
        String::from("-W"),
        String::from("relaxed-simd=y"),
    ];
    if plan.wasm_path.is_file()
        && let Ok(summary) = validate_and_profile_wasm_file(plan.wasm_path)
    {
        if summary.format == WasmArtifactFormat::ComponentModel {
            args.extend([String::from("-S"), String::from("cli-exit-with-code=y")]);
        }
        if let Some(mem) = summary.memory {
            if mem.shared {
                args.extend([
                    String::from("-S"),
                    String::from("threads=y"),
                    String::from("-W"),
                    String::from("threads=y"),
                ]);
                if resolve_wasmtime_binary(plan.env_vars)
                    .as_deref()
                    .is_some_and(probe_wasmtime_shared_memory_flag)
                {
                    args.extend([String::from("-W"), String::from("shared-memory=y")]);
                }
            }
            if mem.memory64 {
                args.extend([String::from("-W"), String::from("memory64=y")]);
            }
        }
    }
    args.push(String::from("--dir=."));
    append_preopen_dir_arg(&mut args, plan.cwd, None);
    let host_tmp = std::env::temp_dir();
    append_preopen_dir_arg(&mut args, &host_tmp, Some("/tmp"));

    let mut saw_user = false;
    for (k, v) in plan.env_vars {
        if !k.is_empty() && !k.contains('=') && !k.contains('\0') {
            if k == "USER" && !v.is_empty() {
                saw_user = true;
            }
            args.push(String::from("--env"));
            args.push(format!("{k}={v}"));
        }
    }
    for (ak, av) in ambient_vars {
        if should_forward_env_to_wasm_guest(ak) && !plan.env_vars.iter().any(|(ek, _)| ek == ak) {
            if ak == "USER" && !av.is_empty() {
                saw_user = true;
            }
            args.push(String::from("--env"));
            args.push(format!("{ak}={av}"));
        }
    }
    if !saw_user {
        args.push(String::from("--env"));
        args.push(String::from("USER=coblang"));
    }

    if let Some(export_fn) = plan.invoke_export {
        args.push(String::from("--invoke"));
        args.push(String::from(export_fn));
        args.push(plan.wasm_path.display().to_string());
    } else {
        if let Some(a0) = plan.argv0 {
            args.push(String::from("--argv0"));
            args.push(String::from(a0));
        }
        args.push(String::from("--"));
        args.push(plan.wasm_path.display().to_string());
        args.extend(plan.guest_args.iter().cloned());
    }
    args
}

/// Strips Wasmtime's trailing return-value line (e.g. `"0\n"` or `"42\n"`) from `raw_stdout` when
/// `--invoke <FN>` executed a reactor function returning an integer status code.
///
/// # Arguments
///
/// * `raw_stdout` - Captured `stdout` bytes from `wasmtime run --invoke <FN>`.
#[must_use]
pub fn strip_wasmtime_invoke_return_line(raw_stdout: &[u8]) -> (&[u8], Option<u8>) {
    let trimmed = raw_stdout.strip_suffix(b"\n").unwrap_or(raw_stdout);
    let trimmed = trimmed.strip_suffix(b"\r").unwrap_or(trimmed);
    let line_start = trimmed
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |idx| idx + 1);
    let last_line = trimmed.get(line_start..).unwrap_or(&[]);
    let Ok(line_str) = core::str::from_utf8(last_line) else {
        return (raw_stdout, None);
    };
    let Ok(parsed_i32) = line_str.trim().parse::<i32>() else {
        return (raw_stdout, None);
    };
    let body = raw_stdout.get(..line_start).unwrap_or(&[]);
    let [exit_u8, ..] = parsed_i32.to_le_bytes();
    (body, Some(exit_u8))
}

/// Executes a WebAssembly binary (`.wasm` WASI command, reactor module, or WASI P2 component)
/// under `wasmtime`, forwarding streams and returning the COBOL exit status (`0..=255`).
///
/// # Arguments
///
/// * `plan` - Base [`WasmtimeInvocationPlan`] (`invoke_export` is auto-resolved when `None`).
/// * `requested_entry` - Optional COBOL entry name used when `plan.wasm_path` is a `-m` reactor.
/// * `stdout` - Output stream receiving guest `DISPLAY` output.
/// * `stderr` - Error stream receiving guest/runtime diagnostics.
///
/// # Errors
///
/// Returns [`CoblangError::WasmRuntimeExecution`] when `wasmtime` is unavailable,
/// [`CoblangError::WasmBinaryValidation`] if `plan.wasm_path` is malformed, or
/// [`CoblangError::Io`] on process spawn failure.
pub fn execute_wasm_via_wasmtime(
    plan: &WasmtimeInvocationPlan<'_>,
    requested_entry: Option<&str>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<u8> {
    let wasmtime_bin =
        resolve_wasmtime_binary(plan.env_vars).ok_or_else(|| CoblangError::WasmRuntimeExecution {
            runtime_bin: PathBuf::from("wasmtime"),
            module_path: plan.wasm_path.to_path_buf(),
            exit_code: coblang_common::ProcessExitStatus::Unavailable,
            stderr: String::from(
                "`wasmtime` executable not found in COBLANG_WASMTIME, .wasm-cache/bin, target/wasm-cache/bin, ~/.wasmtime/bin, or PATH",
            ),
        })?;
    let summary = validate_and_profile_wasm_file(plan.wasm_path)?;
    let auto_invoke = resolve_wasm_reactor_invoke_export(&summary, requested_entry);
    let eff_invoke = plan
        .invoke_export
        .or_else(|| auto_invoke.as_ref().map(|(name, _)| name.as_str()));
    let rpc_guard = WasmHostRpcGuard::start(WasmHostRpcSpec {
        wasmtime_bin: wasmtime_bin.clone(),
        wasm_path: plan.wasm_path.to_path_buf(),
        argv0: plan.argv0.map(String::from),
        guest_args: plan.guest_args.to_vec(),
        base_env: plan.env_vars.to_vec(),
        cwd: plan.cwd.to_path_buf(),
        invoke_export: eff_invoke.map(String::from),
    })?;
    let rpc_env = rpc_guard.inject_guest_env(plan.env_vars);
    let eff_plan = WasmtimeInvocationPlan {
        invoke_export: eff_invoke,
        env_vars: &rpc_env,
        ..plan.clone()
    };
    let cli_args = build_wasmtime_run_args(&eff_plan);
    let out = Command::new(&wasmtime_bin)
        .current_dir(plan.cwd)
        .args(&cli_args)
        .stdin(Stdio::inherit())
        .output()?;
    drop(rpc_guard);
    let _ignored = stderr.write_all(&out.stderr);

    if out.status.success() && auto_invoke.as_ref().is_some_and(|(_, has_ret)| *has_ret) {
        let (clean_stdout, ret_code) = strip_wasmtime_invoke_return_line(&out.stdout);
        let _ignored = stdout.write_all(clean_stdout);
        return Ok(ret_code.unwrap_or(0));
    }

    let _ignored = stdout.write_all(&out.stdout);
    let [code, ..] = out.status.code().unwrap_or(1).to_le_bytes();
    Ok(code)
}

/// Executes a `-x` WebAssembly command binary under `wasmtime` inheriting host stdio streams.
///
/// Inherits `stdin`, `stdout`, and `stderr` directly so streaming pipelines (`| head -n 2` `SIGPIPE`)
/// and backgrounded jobs (`2>stderr1 &` `SIGTERM`) behave identically to native OS executables.
///
/// # Arguments
///
/// * `plan` - [`WasmtimeInvocationPlan`] describing the target `.wasm` binary and arguments.
///
/// # Errors
///
/// Returns [`CoblangError::WasmRuntimeExecution`] when `wasmtime` cannot be found, or
/// [`CoblangError::Io`] on process spawn failure.
pub fn execute_wasm_command_inherited(plan: &WasmtimeInvocationPlan<'_>) -> Result<u8> {
    let wasmtime_bin =
        resolve_wasmtime_binary(plan.env_vars).ok_or_else(|| CoblangError::WasmRuntimeExecution {
            runtime_bin: PathBuf::from("wasmtime"),
            module_path: plan.wasm_path.to_path_buf(),
            exit_code: coblang_common::ProcessExitStatus::Unavailable,
            stderr: String::from(
                "`wasmtime` executable not found in COBLANG_WASMTIME, .wasm-cache/bin, target/wasm-cache/bin, ~/.wasmtime/bin, or PATH",
            ),
        })?;
    let summary = validate_and_profile_wasm_file(plan.wasm_path)?;
    let auto_invoke = resolve_wasm_reactor_invoke_export(&summary, plan.argv0);
    let eff_invoke = plan
        .invoke_export
        .or_else(|| auto_invoke.as_ref().map(|(name, _)| name.as_str()));
    let rpc_guard = WasmHostRpcGuard::start(WasmHostRpcSpec {
        wasmtime_bin: wasmtime_bin.clone(),
        wasm_path: plan.wasm_path.to_path_buf(),
        argv0: plan.argv0.map(String::from),
        guest_args: plan.guest_args.to_vec(),
        base_env: plan.env_vars.to_vec(),
        cwd: plan.cwd.to_path_buf(),
        invoke_export: eff_invoke.map(String::from),
    })?;
    let rpc_env = rpc_guard.inject_guest_env(plan.env_vars);
    let eff_plan = WasmtimeInvocationPlan {
        invoke_export: eff_invoke,
        env_vars: &rpc_env,
        ..plan.clone()
    };
    let cli_args = build_wasmtime_run_args(&eff_plan);
    let status = Command::new(&wasmtime_bin)
        .current_dir(plan.cwd)
        .args(&cli_args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()?;
    drop(rpc_guard);
    let [code, ..] = status.code().unwrap_or(1).to_le_bytes();
    Ok(code)
}

/// Emits `--emit-wit[=<path>]` and/or `--emit-js-glue[=<dir>]` sidecars from `hir` when requested
/// on `parsed`.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `hir` - Semantic-verified COBOL [`ResolvedHirModule`].
/// * `interner` - [`SymbolInterner`] resolving `PROGRAM-ID`, `ENTRY`, and `FUNCTION-ID` symbols.
/// * `primary_input` - Primary COBOL input path (or `"-"` for stdin).
/// * `cleaned_output` - Optional cleaned `-o` path string.
/// * `cwd` - Working directory.
///
/// # Errors
///
/// Propagates WIT identifier, JS glue stem, or filesystem write errors.
pub fn emit_wasm_interface_sidecars_if_requested(
    parsed: &ParsedDriverInvocation,
    hir: &ResolvedHirModule,
    interner: &SymbolInterner,
    primary_input: &str,
    cleaned_output: Option<&str>,
    cwd: &Path,
) -> Result<()> {
    let wit_req = parsed.emit_wit_request();
    let glue_req = parsed.emit_js_glue_request();
    if wit_req.is_none() && glue_req.is_none() {
        return Ok(());
    }

    let (base_dir, stem) = cleaned_output
        .filter(|s| !s.is_empty() && *s != "-")
        .map_or_else(
            || {
                let st = if primary_input == "-" {
                    String::from("a")
                } else {
                    Path::new(primary_input)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("a")
                        .to_owned()
                };
                (cwd.to_path_buf(), st)
            },
            |out_s| {
                let out_p = cwd.join(out_s);
                let dir = out_p.parent().unwrap_or(cwd).to_path_buf();
                let st = out_p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("a")
                    .to_owned();
                (dir, st)
            },
        );

    if let Some(opt_wit_path) = wit_req {
        let wit_text = generate_wit_for_hir(hir, interner, &WitDocumentOptions::default())?;
        let wit_path = opt_wit_path.map_or_else(
            || base_dir.join(format!("{stem}.wit")),
            |explicit| cwd.join(explicit),
        );
        ensure_parent_dir(&wit_path)?;
        fs::write(&wit_path, wit_text.as_bytes())?;
    }

    if let Some(opt_glue_dir) = glue_req {
        let glue_dir = opt_glue_dir.map_or(base_dir, |explicit_dir| cwd.join(explicit_dir));
        let glue =
            generate_js_ts_glue_for_hir(hir, interner, &stem, parsed.is_wasm_preinit_enabled())?;
        let _ignored = write_js_ts_glue_files(&glue, &glue_dir)?;
    }
    Ok(())
}

/// Wraps `wasm_path` in-place into a WASI Preview 2 Component Model binary (`\0asm\x0d\x00\x01\x00`)
/// when `--wasm-component` is active or when targeting `wasm32-wasip2` with `wasm-tools` + adapter available.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `target_kind` - Target [`WasmTargetTripleKind`].
/// * `wasm_path` - Path to the linked core `.wasm` artifact to wrap in-place.
/// * `sysroot_root` - Optional root `wasm-sysroot` directory containing `lib/coblang/wasm32-wasip2/adapters/`.
/// * `env_lookup` - Environment variable lookup callback (`COBLANG_WASM_TOOLS`, `COBLANG_WASI_P2_ADAPTER`).
///
/// # Errors
///
/// Propagates [`CoblangError::WasmComponentPackaging`] or [`CoblangError::Io`] when componentization fails.
pub fn maybe_package_wasm_component(
    parsed: &ParsedDriverInvocation,
    target_kind: WasmTargetTripleKind,
    wasm_path: &Path,
    sysroot_root: Option<&Path>,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<()> {
    let force_component = parsed.is_wasm_component_requested();
    let disable_component = parsed
        .extra_flags
        .iter()
        .any(|f| f == "-fno-wasm-component");
    if !force_component && (target_kind != WasmTargetTripleKind::Wasm32Wasip2 || disable_component)
    {
        return Ok(());
    }

    let force_main = parsed.extra_flags.iter().any(|f| f == "-main") || parsed.job_run.is_some();
    let adapter_flavor = if parsed.mode == CompilationMode::CompileModule && !force_main {
        if !force_component {
            return Ok(());
        }
        ComponentAdapterFlavor::Reactor
    } else {
        ComponentAdapterFlavor::Command
    };
    let explicit_wasm_tools_bin = env_lookup("COBLANG_WASM_TOOLS")
        .filter(|v| !v.trim().is_empty())
        .map(|v| PathBuf::from(v.trim()));
    let explicit_adapter_path = env_lookup("COBLANG_WASI_P2_ADAPTER")
        .filter(|v| !v.trim().is_empty())
        .map(|v| PathBuf::from(v.trim()));

    if !force_component
        && (discover_wasm_tools(explicit_wasm_tools_bin.as_deref()).is_err()
            || discover_wasi_p2_adapter(
                adapter_flavor,
                explicit_adapter_path.as_deref(),
                sysroot_root,
            )
            .is_err())
    {
        return Ok(());
    }

    let core_tmp = wasm_path.with_extension("core.tmp.wasm");
    fs::copy(wasm_path, &core_tmp)?;
    let spec = ComponentPackageSpec {
        core_wasm_path: core_tmp.clone(),
        output_component_path: wasm_path.to_path_buf(),
        wit_path: None,
        wit_world: None,
        adapter_flavor,
        explicit_adapter_path,
        explicit_wasm_tools_bin,
        wasm_sysroot_dir: sysroot_root.map(Path::to_path_buf),
    };
    let pkg_res = package_wasip2_component(&spec, &ProcessWasmComponentToolRunner);
    let _ignored = fs::remove_file(&core_tmp);
    let _ignored = pkg_res?;
    Ok(())
}

/// Monotonic allocator assigning distinct virtual PIDs (`>= 20_000`) to concurrent WebAssembly guests.
static NEXT_WASM_GUEST_PID: AtomicU32 = AtomicU32::new(20_000);

/// Allocates a fresh non-zero virtual process identifier for a WebAssembly guest instance.
#[must_use]
pub fn allocate_wasm_guest_pid() -> u32 {
    NEXT_WASM_GUEST_PID.fetch_add(1, Ordering::Relaxed)
}

/// Encodes `bytes` as lowercase hexadecimal ASCII for `.coblang_host_rpc` responses.
///
/// # Arguments
///
/// * `bytes` - Raw byte slice to encode.
#[must_use]
pub fn rpc_hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let hi = b >> 4;
        let lo = b & 0x0F;
        out.push(char::from(if hi < 10 {
            b'0' + hi
        } else {
            b'a' + (hi - 10)
        }));
        out.push(char::from(if lo < 10 {
            b'0' + lo
        } else {
            b'a' + (lo - 10)
        }));
    }
    out
}

/// Decodes a hexadecimal ASCII string into raw bytes (`None` on odd length or invalid hex digit).
///
/// # Arguments
///
/// * `hex` - Hexadecimal ASCII slice.
#[must_use]
pub fn rpc_hex_decode(hex: &str) -> Option<Vec<u8>> {
    let bytes = hex.trim().as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let nibble = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut idx = 0_usize;
    while let Some(&[hi, lo, ..]) = bytes.get(idx..) {
        out.push((nibble(hi)? << 4) | nibble(lo)?);
        idx += 2;
    }
    Some(out)
}

/// Quotes `token` in POSIX single quotes (`'...'`), escaping embedded single quotes.
///
/// # Arguments
///
/// * `token` - Argument string to quote for `sh -c`.
#[must_use]
fn sh_single_quote(token: &str) -> String {
    format!("'{}'", token.replace('\'', "'\\''"))
}

/// Quotes `token` in Windows `cmd.exe` double quotes (`"..."`), escaping embedded double quotes.
///
/// # Arguments
///
/// * `token` - Argument string to quote for `cmd /D /S /C`.
#[must_use]
fn cmd_double_quote(token: &str) -> String {
    format!("\"{}\"", token.replace('"', "\\\""))
}

/// Quotes `token` for either Windows `cmd.exe` (`use_cmd_quotes == true`) or POSIX `sh` (`false`).
///
/// # Arguments
///
/// * `token` - Argument string to quote.
/// * `use_cmd_quotes` - `true` for `"..."` double-quoting (`cmd.exe`), `false` for `'...'` single-quoting (`sh`).
#[must_use]
fn quote_shell_arg(token: &str, use_cmd_quotes: bool) -> String {
    if use_cmd_quotes {
        cmd_double_quote(token)
    } else {
        sh_single_quote(token)
    }
}

/// Overrides or appends `(key, value)` inside `env_list`.
///
/// # Arguments
///
/// * `env_list` - Mutable `(KEY, VALUE)` environment pair vector.
/// * `key` - Environment variable name.
/// * `value` - Environment variable value.
fn upsert_env_pair(env_list: &mut Vec<(String, String)>, key: &str, value: String) {
    if let Some((_, slot)) = env_list.iter_mut().find(|(k, _)| k == key) {
        *slot = value;
    } else {
        env_list.push((String::from(key), value));
    }
}

/// Rewrites `\0asm` command tokens inside a single shell pipeline/list segment to invoke `wasmtime run`.
///
/// # Arguments
///
/// * `segment` - Single shell command segment (between `;`, `|`, `&&`, or `||`).
/// * `cwd` - Sandbox working directory.
/// * `wasmtime_bin` - Host `wasmtime` executable path.
/// * `base_env` - Inherited `(KEY, VALUE)` environment overrides.
/// * `use_cmd_quotes` - `true` to emit `"..."` double quotes for `cmd.exe`, `false` for POSIX `'...'` quotes.
#[must_use]
fn rewrite_wasm_shell_segment(
    segment: &str,
    cwd: &Path,
    wasmtime_bin: &Path,
    base_env: &[(String, String)],
    use_cmd_quotes: bool,
) -> String {
    let bytes = segment.as_bytes();
    let mut i = 0_usize;
    let mut seg_env = base_env.to_vec();
    loop {
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        let tok_start = i;
        let mut single_quoted = false;
        let mut double_quoted = false;
        while let Some(&b) = bytes.get(i) {
            if b == b'\'' && !double_quoted {
                single_quoted = !single_quoted;
            } else if b == b'"' && !single_quoted {
                double_quoted = !double_quoted;
            } else if !single_quoted
                && !double_quoted
                && (b.is_ascii_whitespace() || matches!(b, b'<' | b'>' | b'&'))
            {
                break;
            }
            i += 1;
        }
        let raw_tok = segment.get(tok_start..i).unwrap_or("");
        if raw_tok.is_empty() {
            return String::from(segment);
        }
        let unquoted = raw_tok.trim_matches(|c| c == '\'' || c == '"');
        if let Some((ek, ev)) = unquoted.split_once('=')
            && !ek.is_empty()
            && !ek.contains(['/', '\\'])
            && ek.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            upsert_env_pair(&mut seg_env, ek, String::from(ev));
            continue;
        }
        let norm_rel = unquoted.replace('\\', "/");
        let cand_path = cwd.join(&norm_rel);
        if !has_wasm_magic_header(&cand_path) {
            return String::from(segment);
        }
        let child_pid = allocate_wasm_guest_pid();
        upsert_env_pair(
            &mut seg_env,
            "COBLANG_WASM_HOST_RPC_DIR",
            String::from(".coblang_host_rpc"),
        );
        upsert_env_pair(&mut seg_env, "COBLANG_WASM_PID", child_pid.to_string());
        let auto_inv = validate_and_profile_wasm_file(&cand_path)
            .ok()
            .and_then(|sum| resolve_wasm_reactor_invoke_export(&sum, Some(&norm_rel)));
        let plan = WasmtimeInvocationPlan {
            wasm_path: &cand_path,
            argv0: Some(unquoted),
            guest_args: &[],
            env_vars: &seg_env,
            cwd,
            invoke_export: auto_inv.as_ref().map(|(n, _)| n.as_str()),
        };
        let wt_args = build_wasmtime_run_args(&plan);
        let mut replacement = quote_shell_arg(&wasmtime_bin.to_string_lossy(), use_cmd_quotes);
        for a in &wt_args {
            replacement.push(' ');
            replacement.push_str(&quote_shell_arg(a, use_cmd_quotes));
        }
        let prefix = segment.get(..tok_start).unwrap_or("");
        let suffix = segment.get(i..).unwrap_or("");
        return format!("{prefix}{replacement}{suffix}");
    }
}

/// Rewrites any `\0asm` executable invocations across top-level shell segments (`;`, `|`, `&&`, `||`)
/// in `command` to execute through `wasmtime run` using POSIX single quotes.
///
/// # Arguments
///
/// * `command` - Raw shell command string from `CALL "SYSTEM"` or pipe `ASSIGN`.
/// * `cwd` - Sandbox working directory.
/// * `wasmtime_bin` - Host `wasmtime` executable path.
/// * `base_env` - Inherited `(KEY, VALUE)` environment overrides.
#[must_use]
pub fn rewrite_wasm_shell_command(
    command: &str,
    cwd: &Path,
    wasmtime_bin: &Path,
    base_env: &[(String, String)],
) -> String {
    rewrite_wasm_shell_command_for_shell(command, cwd, wasmtime_bin, base_env, false)
}

/// Rewrites any `\0asm` executable invocations across top-level shell segments (`;`, `|`, `&&`, `||`)
/// in `command` to execute through `wasmtime run`, quoting arguments for POSIX `sh` or Windows `cmd.exe`.
///
/// # Arguments
///
/// * `command` - Raw shell command string from `CALL "SYSTEM"` or pipe `ASSIGN`.
/// * `cwd` - Sandbox working directory.
/// * `wasmtime_bin` - Host `wasmtime` executable path.
/// * `base_env` - Inherited `(KEY, VALUE)` environment overrides.
/// * `use_cmd_quotes` - `true` for Windows `cmd.exe` `"..."` quoting, `false` for POSIX `'...'` quoting.
#[must_use]
pub fn rewrite_wasm_shell_command_for_shell(
    command: &str,
    cwd: &Path,
    wasmtime_bin: &Path,
    base_env: &[(String, String)],
    use_cmd_quotes: bool,
) -> String {
    let bytes = command.as_bytes();
    let mut out = String::with_capacity(command.len() + 128);
    let mut seg_start = 0_usize;
    let mut i = 0_usize;
    let mut single_quoted = false;
    let mut double_quoted = false;
    while let Some(&b) = bytes.get(i) {
        if b == b'\'' && !double_quoted {
            single_quoted = !single_quoted;
            i += 1;
        } else if b == b'"' && !single_quoted {
            double_quoted = !double_quoted;
            i += 1;
        } else if !single_quoted && !double_quoted && b == b';' {
            let seg = command.get(seg_start..i).unwrap_or("");
            out.push_str(&rewrite_wasm_shell_segment(
                seg,
                cwd,
                wasmtime_bin,
                base_env,
                use_cmd_quotes,
            ));
            out.push(';');
            i += 1;
            seg_start = i;
        } else if !single_quoted
            && !double_quoted
            && (b == b'|' || (b == b'&' && bytes.get(i + 1) == Some(&b'&')))
        {
            let sep_len = if bytes.get(i + 1) == Some(&b) { 2 } else { 1 };
            let seg = command.get(seg_start..i).unwrap_or("");
            out.push_str(&rewrite_wasm_shell_segment(
                seg,
                cwd,
                wasmtime_bin,
                base_env,
                use_cmd_quotes,
            ));
            out.push_str(command.get(i..i + sep_len).unwrap_or(""));
            i += sep_len;
            seg_start = i;
        } else {
            i += 1;
        }
    }
    let tail = command.get(seg_start..).unwrap_or("");
    out.push_str(&rewrite_wasm_shell_segment(
        tail,
        cwd,
        wasmtime_bin,
        base_env,
        use_cmd_quotes,
    ));
    out
}

/// Configuration for [`WasmHostRpcGuard::start`] supporting `CALL "SYSTEM"`, pipes, `CBL_GC_FORK`, and `CBL_GC_WAITPID`.
#[derive(Debug, Clone)]
pub struct WasmHostRpcSpec {
    /// Host `wasmtime` executable path.
    pub wasmtime_bin: PathBuf,
    /// Primary `.wasm` binary executed by the parent guest.
    pub wasm_path: PathBuf,
    /// Optional `argv[0]` string passed to the parent guest.
    pub argv0: Option<String>,
    /// Guest CLI arguments passed to the parent guest.
    pub guest_args: Vec<String>,
    /// Parent `(KEY, VALUE)` environment overrides.
    pub base_env: Vec<(String, String)>,
    /// Preopened working directory containing `.coblang_host_rpc/`.
    pub cwd: PathBuf,
    /// Optional `--invoke` export name when running a reactor module.
    pub invoke_export: Option<String>,
}

/// Parsed `.coblang_host_rpc/req_<pid>_<seq>.req` request envelope.
struct ParsedRpcRequest {
    /// Operation verb (`"EXEC"`, `"FORK"`, or `"WAITPID"`).
    op: String,
    /// Decoded primary string operand.
    arg: String,
    /// Whether child stdout bytes must be captured into the response.
    capture_stdout: bool,
    /// Optional stdin payload piped into `"EXEC"`.
    stdin_bytes: Option<Vec<u8>>,
    /// Merged parent + guest `SET ENVIRONMENT` `(KEY, VALUE)` pairs.
    merged_env: Vec<(String, String)>,
}

/// Parses a raw `.req` file payload into a [`ParsedRpcRequest`].
///
/// # Arguments
///
/// * `raw_text` - UTF-8 contents of `<stem>.work`.
/// * `base_env` - Parent `(KEY, VALUE)` environment slice.
#[must_use]
fn parse_rpc_request_payload(
    raw_text: &str,
    base_env: &[(String, String)],
) -> Option<ParsedRpcRequest> {
    let mut lines = raw_text.lines();
    let op = String::from(lines.next()?.trim());
    let arg_bytes = rpc_hex_decode(lines.next()?)?;
    let arg = String::from_utf8_lossy(&arg_bytes).into_owned();
    let capture_stdout = lines.next()?.trim() == "1";
    let stdin_line = lines.next()?.trim();
    let stdin_bytes = if stdin_line == "-" {
        None
    } else {
        Some(rpc_hex_decode(stdin_line)?)
    };
    let mut merged_env = base_env.to_vec();
    for line in lines {
        if let Some(rest) = line.strip_prefix("ENV\t")
            && let Some((hk, hv)) = rest.split_once('\t')
            && let (Some(kb), Some(vb)) = (rpc_hex_decode(hk), rpc_hex_decode(hv))
        {
            let k = String::from_utf8_lossy(&kb);
            let v = String::from_utf8_lossy(&vb).into_owned();
            upsert_env_pair(&mut merged_env, &k, v);
        }
    }
    Some(ParsedRpcRequest {
        op,
        arg,
        capture_stdout,
        stdin_bytes,
        merged_env,
    })
}

/// Retries a transient host `.coblang_host_rpc` filesystem operation up to `retries` times.
///
/// # Arguments
///
/// * `retries` - Maximum retry count after an initial `io::Error`.
/// * `sleep_ms` - Backoff delay in milliseconds between retry attempts.
/// * `op` - Fallible filesystem operation to attempt.
///
/// # Errors
///
/// Propagates the final [`std::io::Error`] when all retry attempts are exhausted.
pub fn retry_host_rpc_io<T>(
    retries: u32,
    sleep_ms: u64,
    op: &mut dyn FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    let mut remaining = retries;
    loop {
        match op() {
            Ok(val) => return Ok(val),
            Err(err) if remaining == 0 => return Err(err),
            Err(_) => {
                remaining -= 1;
                std::thread::sleep(Duration::from_millis(sleep_ms));
            }
        }
    }
}

/// Atomically writes an `(rc, stdout_bytes, stderr_bytes)` RPC response to `<done_path>`.
///
/// # Arguments
///
/// * `done_path` - Target `<stem>.done` path polled by the WebAssembly guest.
/// * `rc` - Signed 32-bit status/PID result.
/// * `stdout_bytes` - Captured child stdout payload.
/// * `stderr_bytes` - Captured child stderr payload.
fn write_rpc_done_atomic(done_path: &Path, rc: i32, stdout_bytes: &[u8], stderr_bytes: &[u8]) {
    let tmp_done = done_path.with_extension("done.tmp");
    let body = format!(
        "{rc}\n{}\n{}\n",
        rpc_hex_encode(stdout_bytes),
        rpc_hex_encode(stderr_bytes)
    );
    if fs::write(&tmp_done, body.as_bytes()).is_ok() {
        let _ignored = retry_host_rpc_io(40, 2, &mut || fs::rename(&tmp_done, done_path));
    }
}

/// Completed forked WebAssembly child process exit status and captured standard streams.
struct ForkedWasmChildResult {
    /// POSIX-encoded wait status (`(exit_code & 0xFF) << 8`).
    status: i32,
    /// Captured child `stdout` bytes.
    stdout: Vec<u8>,
    /// Captured child `stderr` bytes.
    stderr: Vec<u8>,
    /// Whether `fork_stdio_<pid>.done` was written into `.coblang_host_rpc/`.
    wrote_sidecar: bool,
}

/// Selects the host shell executable and arguments (`cmd /D /S /C` on Windows, `sh -c` on POSIX).
///
/// # Arguments
///
/// * `is_windows` - Whether the host OS uses Windows `cmd.exe`.
/// * `command` - Rewritten shell command string to execute.
#[must_use]
pub fn host_shell_command_args(is_windows: bool, command: &str) -> (&'static str, Vec<&str>) {
    if is_windows {
        ("cmd", vec!["/D", "/S", "/C", command])
    } else {
        ("sh", vec!["-c", command])
    }
}

/// Resolves a POSIX `sh` executable for WebAssembly `"EXEC"` RPC requests (`"sh"` on Unix,
/// or `COBLANG_SH_BIN` / Git for Windows / MSYS2 `sh.exe` on Windows when installed).
///
/// Returns `None` on Windows only when no POSIX `sh.exe` installation is found.
///
/// # Arguments
///
/// * `sh_override` - Optional `COBLANG_SH_BIN` environment override.
/// * `path_var` - Host `PATH` string searched (`';'`-delimited on Windows).
/// * `is_windows` - `true` when running on a Windows host.
/// * `is_file_fn` - File-existence predicate injected for deterministic testing.
#[must_use]
pub fn resolve_rpc_posix_shell_from(
    sh_override: Option<&str>,
    path_var: &str,
    is_windows: bool,
    is_file_fn: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if !is_windows {
        return Some(PathBuf::from("sh"));
    }
    if let Some(ov) = sh_override.filter(|s| !s.is_empty()) {
        let cand = PathBuf::from(ov);
        if is_file_fn(&cand) {
            return Some(cand);
        }
    }
    for fixed in [
        r"C:\Program Files\Git\usr\bin\sh.exe",
        r"C:\Program Files\Git\bin\sh.exe",
        r"C:\Program Files (x86)\Git\usr\bin\sh.exe",
        r"C:\Program Files (x86)\Git\bin\sh.exe",
        r"C:\msys64\usr\bin\sh.exe",
    ] {
        let cand = PathBuf::from(fixed);
        if is_file_fn(&cand) {
            return Some(cand);
        }
    }
    for dir in path_var.split(';').filter(|d| !d.is_empty()) {
        let cand = Path::new(dir).join("sh.exe");
        if is_file_fn(&cand) {
            return Some(cand);
        }
    }
    None
}

/// Borrowed inputs for [`plan_wasm_rpc_shell_exec`] describing a guest `"EXEC"` command and host environment.
#[derive(Debug, Clone, Copy)]
pub struct WasmRpcShellExecInput<'a> {
    /// Raw shell command string (with trailing `&` stripped when backgrounded).
    pub cmd_src: &'a str,
    /// Preopened guest/sandbox working directory.
    pub cwd: &'a Path,
    /// Host `wasmtime` executable path.
    pub wasmtime_bin: &'a Path,
    /// Merged `(KEY, VALUE)` guest environment variables.
    pub merged_env: &'a [(String, String)],
    /// Optional `COBLANG_SH_BIN` override string.
    pub sh_override: Option<&'a str>,
    /// Host `PATH` string.
    pub host_path: &'a str,
    /// `true` when running on a Windows host.
    pub is_windows: bool,
}

/// Plans `(shell_program, shell_args, effective_host_path)` for a WebAssembly `"EXEC"` RPC request.
///
/// Prefers POSIX `sh` / Git Bash `sh.exe` (`-c` with POSIX single-quoting) across all platforms,
/// appending `sh.exe`'s directory to `effective_host_path` on Windows so POSIX tools (`cat`, `sleep`,
/// `grep`) resolve under PowerShell CI, and falls back to `cmd /D /S /C` with double-quoting only
/// when no `sh.exe` exists on Windows.
///
/// # Arguments
///
/// * `input` - Borrowed [`WasmRpcShellExecInput`] command and host environment descriptor.
/// * `is_file_fn` - File-existence predicate injected for deterministic testing.
#[must_use]
pub fn plan_wasm_rpc_shell_exec(
    input: &WasmRpcShellExecInput<'_>,
    is_file_fn: &dyn Fn(&Path) -> bool,
) -> (PathBuf, Vec<String>, String) {
    resolve_rpc_posix_shell_from(
        input.sh_override,
        input.host_path,
        input.is_windows,
        is_file_fn,
    )
    .map_or_else(
        || {
            let rewritten = rewrite_wasm_shell_command_for_shell(
                input.cmd_src,
                input.cwd,
                input.wasmtime_bin,
                input.merged_env,
                true,
            );
            let (prog, args) = host_shell_command_args(true, &rewritten);
            (
                PathBuf::from(prog),
                args.into_iter().map(String::from).collect(),
                String::from(input.host_path),
            )
        },
        |sh_bin| {
            let rewritten = rewrite_wasm_shell_command_for_shell(
                input.cmd_src,
                input.cwd,
                input.wasmtime_bin,
                input.merged_env,
                false,
            );
            let eff_path = if input.is_windows {
                let raw = sh_bin.to_string_lossy();
                raw.rfind(['/', '\\'])
                    .and_then(|idx| raw.get(..idx))
                    .filter(|d| !d.is_empty())
                    .map_or_else(
                        || String::from(input.host_path),
                        |dir| format!("{};{dir}", input.host_path),
                    )
            } else {
                String::from(input.host_path)
            };
            (sh_bin, vec![String::from("-c"), rewritten], eff_path)
        },
    )
}

/// Executes an `"EXEC"` host RPC request (`CALL "SYSTEM"`, pipe `ASSIGN`, or `COB_DISPLAY_PRINT_PIPE`).
///
/// # Arguments
///
/// * `req` - Parsed [`ParsedRpcRequest`].
/// * `spec` - Shared [`WasmHostRpcSpec`].
/// * `bg_children` - Guard-scoped background child process list reaped on [`WasmHostRpcGuard`] drop.
/// * `done_path` - Response `<stem>.done` path.
fn handle_wasm_rpc_exec(
    req: &ParsedRpcRequest,
    spec: &WasmHostRpcSpec,
    bg_children: &Arc<Mutex<Vec<std::process::Child>>>,
    done_path: &Path,
) {
    let is_bg =
        req.arg.trim_end().ends_with('&') && req.stdin_bytes.is_none() && !req.capture_stdout;
    let cmd_src = if is_bg {
        req.arg.trim_end().trim_end_matches('&').trim_end()
    } else {
        req.arg.as_str()
    };
    let default_path = String::from("/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin");
    let raw_host_path = std::env::var("PATH").unwrap_or(default_path);
    let sh_override = std::env::var("COBLANG_SH_BIN").ok();
    let (shell_prog, shell_args, host_path) = plan_wasm_rpc_shell_exec(
        &WasmRpcShellExecInput {
            cmd_src,
            cwd: &spec.cwd,
            wasmtime_bin: &spec.wasmtime_bin,
            merged_env: &req.merged_env,
            sh_override: sh_override.as_deref(),
            host_path: &raw_host_path,
            is_windows: cfg!(windows),
        },
        &Path::is_file,
    );
    let mut cmd = Command::new(shell_prog);
    cmd.args(shell_args);
    cmd.current_dir(&spec.cwd);
    cmd.env("PATH", &host_path);
    for (k, v) in &req.merged_env {
        if k == "PATH" && v.contains("$PATH") {
            cmd.env(k, v.replace("$PATH", &host_path));
        } else {
            cmd.env(k, v);
        }
    }
    if is_bg {
        coblang_dynload::configure_isolated_command(&mut cmd);
        let rc = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_or(127, |child| {
                let _pushed = bg_children.lock().ok().map(|mut v| v.push(child));
                0
            });
        write_rpc_done_atomic(done_path, rc, &[], &[]);
        return;
    }
    cmd.stdin(if req.stdin_bytes.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    let Ok(mut child) = cmd.spawn() else {
        write_rpc_done_atomic(done_path, 127, &[], &[]);
        return;
    };
    if let Some(input) = &req.stdin_bytes {
        let _piped = child.stdin.take().map(|mut sin| {
            coblang_dynload::write_all_ignoring_sigpipe(&mut sin, input);
        });
    }
    let (rc, out_b, err_b) = child
        .wait_with_output()
        .ok()
        .map_or((127, Vec::new(), Vec::new()), |out| {
            (out.status.code().unwrap_or(1), out.stdout, out.stderr)
        });
    write_rpc_done_atomic(done_path, rc, &out_b, &err_b);
}

/// Shared forked-child bookkeeping tables (`children` join handles + `waited_pids` claimed by `WAITPID`).
type ForkedChildRegistry = (
    Arc<Mutex<BTreeMap<i32, std::thread::JoinHandle<ForkedWasmChildResult>>>>,
    Arc<Mutex<std::collections::BTreeSet<i32>>>,
);

/// Executes a `"FORK"` host RPC request by launching a replay child `wasmtime` instance on a background thread.
///
/// # Arguments
///
/// * `req` - Parsed [`ParsedRpcRequest`] whose `arg` is `"<fork_seq>:<parent_pid>"`.
/// * `spec` - Shared [`WasmHostRpcSpec`].
/// * `rpc_dir` - Host `.coblang_host_rpc` directory path.
/// * `registry` - Shared `(children, waited_pids)` tables.
/// * `done_path` - Response `<stem>.done` path.
fn handle_wasm_rpc_fork(
    req: &ParsedRpcRequest,
    spec: &WasmHostRpcSpec,
    rpc_dir: &Path,
    registry: &ForkedChildRegistry,
    done_path: &Path,
) {
    let (seq_s, parent_s) = req.arg.split_once(':').unwrap_or((req.arg.as_str(), "1"));
    let child_pid = i32::try_from(allocate_wasm_guest_pid()).unwrap_or(25_000);
    let mut fork_env = req.merged_env.clone();
    upsert_env_pair(
        &mut fork_env,
        "COBLANG_WASM_HOST_RPC_DIR",
        String::from(".coblang_host_rpc"),
    );
    upsert_env_pair(&mut fork_env, "COBLANG_WASM_PID", child_pid.to_string());
    upsert_env_pair(
        &mut fork_env,
        "COBLANG_WASM_FORK_TARGET_SEQ",
        String::from(seq_s),
    );
    upsert_env_pair(
        &mut fork_env,
        "COBLANG_WASM_FORK_PARENT_PID",
        String::from(parent_s),
    );
    let wt_bin = spec.wasmtime_bin.clone();
    let cwd = spec.cwd.clone();
    let rpc_dir_owned = rpc_dir.to_path_buf();
    let waited_ref = Arc::clone(&registry.1);
    let plan = WasmtimeInvocationPlan {
        wasm_path: &spec.wasm_path,
        argv0: spec.argv0.as_deref(),
        guest_args: &spec.guest_args,
        env_vars: &fork_env,
        cwd: &spec.cwd,
        invoke_export: spec.invoke_export.as_deref(),
    };
    let cli_args = build_wasmtime_run_args(&plan);
    let handle = std::thread::spawn(move || {
        let (code, stdout, stderr) = Command::new(&wt_bin)
            .current_dir(&cwd)
            .args(&cli_args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .ok()
            .map_or((1, Vec::new(), Vec::new()), |o| {
                (o.status.code().unwrap_or(1), o.stdout, o.stderr)
            });
        let already_waited = waited_ref
            .lock()
            .is_ok_and(|waited| waited.contains(&child_pid));
        let wrote_sidecar = if (!stdout.is_empty() || !stderr.is_empty()) && !already_waited {
            let tmp_p = rpc_dir_owned.join(format!("fork_stdio_{child_pid}.tmp"));
            let fin_p = rpc_dir_owned.join(format!("fork_stdio_{child_pid}.done"));
            let body = format!("{}\n{}\n", rpc_hex_encode(&stdout), rpc_hex_encode(&stderr));
            fs::write(&tmp_p, body.as_bytes())
                .and_then(|()| retry_host_rpc_io(40, 2, &mut || fs::rename(&tmp_p, &fin_p)))
                .is_ok()
        } else {
            false
        };
        ForkedWasmChildResult {
            status: (code & 0xFF) << 8,
            stdout,
            stderr,
            wrote_sidecar,
        }
    });
    let _inserted = registry
        .0
        .lock()
        .ok()
        .map(|mut map| map.insert(child_pid, handle));
    write_rpc_done_atomic(done_path, child_pid, &[], &[]);
}

/// Executes a `"WAITPID"` host RPC request, joining `req.arg` and returning its status and unclaimed stdio.
///
/// # Arguments
///
/// * `req` - Parsed [`ParsedRpcRequest`] whose `arg` is `child_pid`.
/// * `rpc_dir` - Host `.coblang_host_rpc` directory path.
/// * `registry` - Shared `(children, waited_pids)` tables.
/// * `done_path` - Response `<stem>.done` path.
fn handle_wasm_rpc_waitpid(
    req: &ParsedRpcRequest,
    rpc_dir: &Path,
    registry: &ForkedChildRegistry,
    done_path: &Path,
) {
    let pid = req.arg.trim().parse::<i32>().unwrap_or(-1);
    let _recorded = registry.1.lock().ok().map(|mut waited| waited.insert(pid));
    let handle_opt = registry.0.lock().ok().and_then(|mut m| m.remove(&pid));
    let Some(res) = handle_opt.and_then(|h| h.join().ok()) else {
        write_rpc_done_atomic(done_path, -1, &[], &[]);
        return;
    };
    let sidecar = rpc_dir.join(format!("fork_stdio_{pid}.done"));
    let include_stdio = !res.wrote_sidecar || fs::remove_file(&sidecar).is_ok();
    if include_stdio {
        write_rpc_done_atomic(done_path, res.status, &res.stdout, &res.stderr);
    } else {
        write_rpc_done_atomic(done_path, res.status, &[], &[]);
    }
}

/// RAII host watcher servicing `.coblang_host_rpc/` requests during a WebAssembly guest execution.
#[derive(Debug)]
pub struct WasmHostRpcGuard {
    /// Shutdown signal polled by the background watcher thread.
    stop: Arc<AtomicBool>,
    /// Background `.coblang_host_rpc` watcher thread handle.
    worker: Option<std::thread::JoinHandle<()>>,
    /// Virtual guest PID assigned to the primary WebAssembly instance.
    assigned_pid: u32,
}

impl WasmHostRpcGuard {
    /// Creates `<spec.cwd>/.coblang_host_rpc` and launches the host RPC watcher thread.
    ///
    /// # Arguments
    ///
    /// * `spec` - Complete [`WasmHostRpcSpec`] describing the parent WebAssembly invocation.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if `<spec.cwd>/.coblang_host_rpc` cannot be created.
    pub fn start(spec: WasmHostRpcSpec) -> Result<Self> {
        let rpc_dir = spec.cwd.join(".coblang_host_rpc");
        fs::create_dir_all(&rpc_dir)?;
        let assigned_pid = allocate_wasm_guest_pid();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let worker = std::thread::spawn(move || {
            let spec_arc = Arc::new(spec);
            let registry: ForkedChildRegistry = (
                Arc::new(Mutex::new(BTreeMap::new())),
                Arc::new(Mutex::new(std::collections::BTreeSet::new())),
            );
            let bg_children: Arc<Mutex<Vec<std::process::Child>>> =
                Arc::new(Mutex::new(Vec::new()));
            let mut active_workers: Vec<std::thread::JoinHandle<()>> = Vec::new();
            while !stop_bg.load(Ordering::Relaxed) {
                if let Ok(entries) = fs::read_dir(&rpc_dir) {
                    for ent in entries.flatten() {
                        let path = ent.path();
                        if path.extension().and_then(|e| e.to_str()) != Some("req") {
                            continue;
                        }
                        let work_path = path.with_extension("work");
                        let done_path = path.with_extension("done");
                        if fs::rename(&path, &work_path).is_err() {
                            continue;
                        }
                        let raw_opt =
                            retry_host_rpc_io(40, 2, &mut || fs::read_to_string(&work_path)).ok();
                        let _cleanup: std::io::Result<()> = fs::remove_file(&work_path);
                        let Some(raw) = raw_opt else {
                            write_rpc_done_atomic(&done_path, -1, &[], &[]);
                            continue;
                        };
                        let spec_ref = Arc::clone(&spec_arc);
                        let reg_ref = (Arc::clone(&registry.0), Arc::clone(&registry.1));
                        let bg_ref = Arc::clone(&bg_children);
                        let rpc_dir_ref = rpc_dir.clone();
                        active_workers.push(std::thread::spawn(move || {
                            let Some(req) = parse_rpc_request_payload(&raw, &spec_ref.base_env)
                            else {
                                write_rpc_done_atomic(&done_path, -1, &[], &[]);
                                return;
                            };
                            match req.op.as_str() {
                                "EXEC" => {
                                    handle_wasm_rpc_exec(&req, &spec_ref, &bg_ref, &done_path);
                                }
                                "FORK" => handle_wasm_rpc_fork(
                                    &req,
                                    &spec_ref,
                                    &rpc_dir_ref,
                                    &reg_ref,
                                    &done_path,
                                ),
                                "WAITPID" => handle_wasm_rpc_waitpid(
                                    &req,
                                    &rpc_dir_ref,
                                    &reg_ref,
                                    &done_path,
                                ),
                                _ => write_rpc_done_atomic(&done_path, -1, &[], &[]),
                            }
                        }));
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            for h in active_workers {
                let _ignored = h.join();
            }
            let bg_procs: Vec<std::process::Child> = bg_children
                .lock()
                .ok()
                .map_or_default(|mut v| core::mem::take(&mut *v));
            for mut child in bg_procs {
                coblang_dynload::send_group_sigkill_for_pid(child.id());
                let _killed = child.kill();
                let _waited = child.wait();
            }
            let pending: Vec<std::thread::JoinHandle<ForkedWasmChildResult>> = registry
                .0
                .lock()
                .ok()
                .map_or_default(|mut map| core::mem::take(&mut *map).into_values().collect());
            for h in pending {
                let _ignored = h.join();
            }
        });
        Ok(Self {
            stop,
            worker: Some(worker),
            assigned_pid,
        })
    }

    /// Returns a copy of `base_env` enriched with `COBLANG_WASM_HOST_RPC_DIR` and `COBLANG_WASM_PID`.
    ///
    /// # Arguments
    ///
    /// * `base_env` - Caller-provided `(KEY, VALUE)` environment slice.
    #[must_use]
    pub fn inject_guest_env(&self, base_env: &[(String, String)]) -> Vec<(String, String)> {
        let mut out = base_env.to_vec();
        if !out.iter().any(|(k, _)| k == "COBLANG_WASM_HOST_RPC_DIR") {
            out.push((
                String::from("COBLANG_WASM_HOST_RPC_DIR"),
                String::from(".coblang_host_rpc"),
            ));
        }
        if !out.iter().any(|(k, _)| k == "COBLANG_WASM_PID") {
            out.push((
                String::from("COBLANG_WASM_PID"),
                self.assigned_pid.to_string(),
            ));
        }
        out
    }
}

impl Drop for WasmHostRpcGuard {
    /// Signals the `.coblang_host_rpc` watcher thread to stop and joins it cleanly.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _joined = self.worker.take().map(std::thread::JoinHandle::join);
    }
}
