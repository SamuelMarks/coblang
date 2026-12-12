//! WebAssembly WIT/ESM host-glue sidecar emission, WASI Preview 2 component packaging, `\0asm`
//! binary detection, and `wasmtime` CLI execution for `coblang`, `cobc-shim`, and `cobcrun-shim`.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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

/// Locates the `wasmtime` CLI executable using `env_vars` (`COBLANG_WASMTIME`, `PATH`),
/// `.wasm-cache/bin`, `target/wasm-cache/bin`, and `~/.wasmtime/bin`.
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

    let mut dirs = vec![
        PathBuf::from(".wasm-cache").join("bin"),
        PathBuf::from("target").join("wasm-cache").join("bin"),
    ];
    dirs.extend(
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".wasmtime").join("bin")),
    );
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

/// Builds deterministic `wasmtime run` CLI arguments using an explicit `ambient_vars` slice for
/// inherited `COB_*`, `DD_*`, `dd_*`, `TMPDIR`, `TZ`, and `LANG` host environment variables.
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
        String::from("-W"),
        String::from("tail-call=y"),
        String::from("-W"),
        String::from("simd=y"),
        String::from("-W"),
        String::from("relaxed-simd=y"),
        String::from("--dir=."),
    ];
    append_preopen_dir_arg(&mut args, plan.cwd, None);
    let host_tmp = std::env::temp_dir();
    append_preopen_dir_arg(&mut args, &host_tmp, Some("/tmp"));

    for (k, v) in plan.env_vars {
        if !k.is_empty() && !k.contains('=') && !k.contains('\0') {
            args.push(String::from("--env"));
            args.push(format!("{k}={v}"));
        }
    }
    for (ak, av) in ambient_vars {
        let should_inherit = ak.starts_with("COB_")
            || ak.starts_with("DD_")
            || ak.starts_with("dd_")
            || matches!(ak.as_str(), "TMPDIR" | "TZ" | "LANG");
        if should_inherit && !plan.env_vars.iter().any(|(ek, _)| ek == ak) {
            args.push(String::from("--env"));
            args.push(format!("{ak}={av}"));
        }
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
            runtime_bin: String::from("wasmtime"),
            module_path: plan.wasm_path.display().to_string(),
            exit_code: None,
            stderr: String::from(
                "`wasmtime` executable not found in COBLANG_WASMTIME, .wasm-cache/bin, target/wasm-cache/bin, ~/.wasmtime/bin, or PATH",
            ),
        })?;
    let summary = validate_and_profile_wasm_file(plan.wasm_path)?;
    let auto_invoke = resolve_wasm_reactor_invoke_export(&summary, requested_entry);
    let eff_invoke = plan
        .invoke_export
        .or_else(|| auto_invoke.as_ref().map(|(name, _)| name.as_str()));
    let eff_plan = WasmtimeInvocationPlan {
        invoke_export: eff_invoke,
        ..plan.clone()
    };
    let cli_args = build_wasmtime_run_args(&eff_plan);
    let out = Command::new(&wasmtime_bin)
        .current_dir(plan.cwd)
        .args(&cli_args)
        .stdin(Stdio::inherit())
        .output()?;
    let _ = stderr.write_all(&out.stderr);

    if out.status.success() && auto_invoke.as_ref().is_some_and(|(_, has_ret)| *has_ret) {
        let (clean_stdout, ret_code) = strip_wasmtime_invoke_return_line(&out.stdout);
        let _ = stdout.write_all(clean_stdout);
        return Ok(ret_code.unwrap_or(0));
    }

    let _ = stdout.write_all(&out.stdout);
    let [code, ..] = out.status.code().unwrap_or(1).to_le_bytes();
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

    let (base_dir, stem) =
        if let Some(out_s) = cleaned_output.filter(|s| !s.is_empty() && *s != "-") {
            let out_p = cwd.join(out_s);
            let dir = out_p.parent().unwrap_or(cwd).to_path_buf();
            let st = out_p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("a")
                .to_owned();
            (dir, st)
        } else {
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
        };

    if let Some(opt_wit_path) = wit_req {
        let wit_text = generate_wit_for_hir(hir, interner, &WitDocumentOptions::default())?;
        let wit_path = match opt_wit_path {
            Some(explicit) => cwd.join(explicit),
            None => base_dir.join(format!("{stem}.wit")),
        };
        ensure_parent_dir(&wit_path);
        fs::write(&wit_path, wit_text.as_bytes())?;
    }

    if let Some(opt_glue_dir) = glue_req {
        let glue_dir = match opt_glue_dir {
            Some(explicit_dir) => cwd.join(explicit_dir),
            None => base_dir,
        };
        let glue =
            generate_js_ts_glue_for_hir(hir, interner, &stem, parsed.is_wasm_preinit_enabled())?;
        let _ = write_js_ts_glue_files(&glue, &glue_dir)?;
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

    let force_main = parsed.extra_flags.iter().any(|f| f == "-main");
    let adapter_flavor = if parsed.mode == CompilationMode::CompileModule && !force_main {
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
    let _ = fs::remove_file(&core_tmp);
    let _ = pkg_res?;
    Ok(())
}
