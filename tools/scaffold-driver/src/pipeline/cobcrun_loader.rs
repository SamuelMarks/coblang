//! Cohesive `cobcrun_loader` submodule for `pipeline`.

use super::cobcrun_loader_part2::execute_wasm_shell_run_cmd;

use super::native_link_and_shims::{
    resolve_runtime_lib_dir, resolve_wasm_extra_libs_and_objs, resolve_wasm_link_output_path,
};

use super::wasm_sysroot_and_link::resolve_effective_wasm_exec_model;

use super::{
    BS, CTOR_SHIM_SEQ, CobcrunParseOutcome, CobcrunReadyPlan, LF, build_wasm_exported_symbols,
    execute_compiler_driver, prepend_dir_to_search_path, wrap_command_with_runner_wrapper,
};

use crate::cli_features::{ensure_parent_dir, strip_return_path_wrapper};

use crate::runtime_conf::{
    EvaluatedRuntimeConfig, evaluate_runtime_config, write_runtime_conf_report,
};

use crate::wasm_runtime::{
    WasmtimeInvocationPlan, execute_wasm_via_wasmtime, find_wasm_module_for_cobcrun,
    has_wasm_magic_header, maybe_package_wasm_component,
};

use crate::ParsedDriverInvocation;

use coblang_codegen::{
    HostWasmFsProbe, WasmLinkerSpec, WasmOptRunRequest, discover_wasm_ld, discover_wasm_sysroot,
    invoke_wasm_linker, maybe_run_wasm_opt,
};

use coblang_common::{
    CoblangError, CompilationMode, DebugInfoFormat, DriverFlavor, Result, TargetObjectFormat,
    WasmTargetTripleKind,
};

use coblang_dynload::{CobcrunExecSpec, execute_cobcrun_session};

use coblang_pp::FilesystemCopybookResolver;

use std::collections::{BTreeMap, BTreeSet};

use std::io::Write;

use std::path::{Path, PathBuf};

/// Links WebAssembly relocatable `.o` / bitcode inputs into a `.wasm` binary via `wasm-ld` and optional `wasm-opt`.
///
/// Executes identically across Linux, macOS, and Windows MSVC hosts whenever `--target=wasm32-*` or `wasm64-*` is active.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `target_kind` - Target [`WasmTargetTripleKind`].
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Working directory.
/// * `link_objects` - Accumulated WASM `.o` object inputs.
/// * `wasm_c_exports` - Defined user-facing C-ABI function symbols collected from lowered LLVM units.
///
/// # Errors
///
/// Propagates `wasm-ld` discovery, WASM sysroot lookup, `wasm-ld` link, or `wasm-opt` optimizer errors.
pub(super) fn link_wasm_objects(
    parsed: &ParsedDriverInvocation,
    target_kind: WasmTargetTripleKind,
    env_vars: &[(String, String)],
    cwd: &Path,
    link_objects: &[PathBuf],
    wasm_c_exports: &[String],
) -> Result<PathBuf> {
    let host_os = crate::runtime_conf::HOST_RUNTIME_OS_FAMILY;
    let env_lookup = |key: &str| {
        env_vars
            .iter()
            .rfind(|(ek, _)| ek == key)
            .map(|(_, ev)| ev.clone())
            .or_else(|| std::env::var(key).ok())
    };
    let fs_probe = HostWasmFsProbe;
    let exe_path = std::env::current_exe().ok();
    let explicit_ld = parsed.wasm_ld_override().map(|p| cwd.join(p));
    let explicit_sysroot = parsed.wasm_sysroot_override().map(|p| cwd.join(p));

    let linker = discover_wasm_ld(
        explicit_ld.as_deref(),
        exe_path.as_deref(),
        host_os,
        &env_lookup,
        &fs_probe,
    )?;
    let lto_mode = parsed.resolve_lto_mode();
    let sysroot = discover_wasm_sysroot(
        target_kind,
        lto_mode,
        explicit_sysroot.as_deref(),
        exe_path.as_deref(),
        &env_lookup,
        &fs_probe,
    )?;

    let output_path = resolve_wasm_link_output_path(parsed, cwd);
    ensure_parent_dir(&output_path)?;
    let extra_lib_dirs: Vec<PathBuf> = parsed
        .library_dirs
        .iter()
        .map(|d| cwd.join(d.trim_end_matches(['/', '\\'])))
        .collect();
    let exec_model = resolve_effective_wasm_exec_model(parsed, target_kind, &sysroot);
    let preserve_debug_info =
        parsed.resolve_debug_info_format(TargetObjectFormat::Wasm) != DebugInfoFormat::None;
    let stack_reserve = parsed
        .resolve_wasm_stack_reserve()
        .unwrap_or(coblang_common::StackReserveBytes::DEFAULT_8_MIB);
    let exported_symbols = build_wasm_exported_symbols(parsed, exec_model, wasm_c_exports);
    let mut object_inputs = link_objects.to_vec();
    let extra_libs = resolve_wasm_extra_libs_and_objs(
        &parsed.libraries,
        &extra_lib_dirs,
        sysroot.wasi_lib_dir.as_deref(),
        cwd,
        &mut object_inputs,
    );
    parsed
        .resolve_wasm_memory_pages(target_kind.is_memory64())
        .and_then(|memory_pages| {
            let spec = WasmLinkerSpec {
                linker,
                target_kind,
                exec_model,
                object_inputs,
                output_path: output_path.clone(),
                sysroot,
                extra_lib_dirs,
                extra_libs,
                opt_level: parsed.optimization,
                lto_mode,
                preserve_debug_info,
                stack_reserve,
                memory_pages,
                exported_symbols,
                thinlto_cache_dir: Some(std::env::temp_dir().join(format!(
                    "coblang-wasm-thinlto-{}",
                    target_kind.canonical_triple_str()
                ))),
            };
            invoke_wasm_linker(&spec)?;
            let sysroot_root = explicit_sysroot.or_else(|| {
                spec.sysroot
                    .runtime_archive
                    .ancestors()
                    .nth(4)
                    .map(Path::to_path_buf)
            });
            postprocess_linked_wasm_output(
                parsed,
                target_kind,
                &output_path,
                preserve_debug_info,
                exe_path.as_deref(),
                sysroot_root.as_deref(),
                &env_lookup,
            )?;
            Ok(output_path)
        })
}

/// Runs optional `wasm-opt`, WASI Preview 2 component packaging, and `-o prog.c` extensionless staging.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `target_kind` - Target [`WasmTargetTripleKind`].
/// * `output_path` - Linked `.wasm` output path.
/// * `preserve_debug_info` - Whether DWARF debug sections should be retained.
/// * `exe_path` - Optional current compiler executable path.
/// * `sysroot_root` - Optional root `wasm-sysroot` directory.
/// * `env_lookup` - Environment variable lookup closure.
///
/// # Errors
///
/// Propagates `wasm-opt`, componentization, or filesystem copy errors.
pub(super) fn postprocess_linked_wasm_output(
    parsed: &ParsedDriverInvocation,
    target_kind: WasmTargetTripleKind,
    output_path: &Path,
    preserve_debug_info: bool,
    exe_path: Option<&Path>,
    sysroot_root: Option<&Path>,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<()> {
    let host_os = crate::runtime_conf::HOST_RUNTIME_OS_FAMILY;
    let fs_probe = HostWasmFsProbe;
    parsed
        .resolve_wasm_features(target_kind)
        .and_then(|wasm_features| {
            let _ignored = maybe_run_wasm_opt(
                &WasmOptRunRequest {
                    mode: parsed.resolve_wasm_opt_mode(),
                    wasm_path: output_path,
                    opt_level: parsed.optimization,
                    features: wasm_features,
                    preserve_debug_info,
                },
                exe_path,
                host_os,
                env_lookup,
                &fs_probe,
            )?;
            maybe_package_wasm_component(
                parsed,
                target_kind,
                output_path,
                sysroot_root,
                env_lookup,
            )?;
            if parsed.mode == CompilationMode::BuildExecutable
                && output_path.extension().is_some_and(|e| e == "c")
            {
                std::fs::copy(output_path, output_path.with_extension(""))?;
            }
            Ok(())
        })
}

/// Returns the default relocatable object file extension (`"obj"` for COFF, `"o"` otherwise) for `triple`.
///
/// # Arguments
///
/// * `triple` - LLVM target triple string.
#[must_use]
pub(super) fn default_object_extension(triple: &str) -> &'static str {
    match TargetObjectFormat::from_target_triple(triple) {
        TargetObjectFormat::Coff => "obj",
        TargetObjectFormat::Elf | TargetObjectFormat::MachO | TargetObjectFormat::Wasm => "o",
    }
}

/// Resolves `-o <file_or_dir>` for `-E` mode (supporting `-o .` -> `<dir>/<stem>.i`).
///
/// # Arguments
///
/// * `cwd` - Working directory.
/// * `out_arg` - Raw `-o` argument.
/// * `first_input` - First input path used to derive `<stem>.i` when `out_arg` is a directory.
#[must_use]
pub(super) fn resolve_preprocess_output_path(
    cwd: &Path,
    out_arg: &str,
    first_input: Option<&String>,
) -> PathBuf {
    let candidate = cwd.join(out_arg);
    if candidate.is_dir() {
        let stem = first_input
            .and_then(|s| Path::new(s).file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or("a");
        candidate.join(format!("{stem}.i"))
    } else {
        candidate
    }
}

/// Strips Autotest `$(_return_path ...)` wrappers and `$COB_*_EXT` suffixes from `-o` paths.
///
/// # Arguments
///
/// * `raw` - Raw `-o` CLI argument string.
#[must_use]
pub(super) fn clean_test_output_arg(raw: &str) -> String {
    let mut s = strip_return_path_wrapper(raw);
    if let Some(stripped) = s.strip_suffix("$COB_EXE_EXT") {
        s = String::from(stripped);
    }
    if let Some(stripped) = s.strip_suffix(".$COB_OBJECT_EXT") {
        s = format!("{stripped}.o");
    }
    if let Some(stripped) = s.strip_suffix(".$COB_MODULE_EXT") {
        s = format!("{stripped}.so");
    }
    s
}

/// Constructs a [`FilesystemCopybookResolver`] from parsed `-I`, `-copyext`, and `COB_COPY_*` env vars.
///
/// # Arguments
///
/// * `parsed` - Parsed CLI invocation.
/// * `env_vars` - Environment `(KEY, VALUE)` pairs.
/// * `cwd` - Working directory used to anchor relative `-I` directories.
#[must_use]
pub(super) fn build_fs_resolver(
    parsed: &ParsedDriverInvocation,
    env_vars: &[(String, String)],
    cwd: &Path,
) -> FilesystemCopybookResolver {
    let mut include_dirs: Vec<PathBuf> = parsed
        .include_dirs
        .iter()
        .map(|d| cwd.join(d.trim_end_matches(['/', '\\'])))
        .collect();
    for builtin_rel in [
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/coblang-fileio/copy"
        ),
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/coblang-rt-abi/include"
        ),
    ] {
        include_dirs.push(PathBuf::from(builtin_rel));
    }
    let mut cob_copy_dir = None;
    let mut library_dirs = BTreeMap::new();
    for (k, v) in env_vars {
        if k == "COB_COPY_DIR" {
            cob_copy_dir = Some(v.clone());
        } else if let Some(lib_name) = k.strip_prefix("COB_COPY_LIB_") {
            library_dirs.insert(lib_name.to_ascii_uppercase(), cwd.join(v));
        }
    }
    FilesystemCopybookResolver {
        include_dirs,
        extra_extensions: parsed.copy_exts.clone(),
        cob_copy_dir,
        library_dirs,
    }
}

/// Applies `-M <module_or_dir>` to `preloads` and `search_dirs`, returning `false` on empty `""`.
///
/// # Arguments
///
/// * `val` - Raw `-M` option value.
/// * `cwd` - Working directory.
/// * `preloads` - Preload list.
/// * `search_dirs` - Search directory list.
pub(super) fn apply_cobcrun_module_arg(
    val: &str,
    cwd: &Path,
    preloads: &mut Vec<String>,
    search_dirs: &mut Vec<PathBuf>,
) -> bool {
    let cleaned = strip_return_path_wrapper(val);
    if cleaned.is_empty() {
        return false;
    }
    let resolved = cwd.join(&cleaned);
    if resolved.is_dir() {
        search_dirs.push(resolved);
    } else if cleaned.contains(['/', BS]) {
        search_dirs.push(resolved.parent().unwrap_or(cwd).to_path_buf());
        let mod_name = resolved
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&cleaned)
            .to_owned();
        preloads.push(mod_name);
    } else {
        search_dirs.push(cwd.to_path_buf());
        preloads.push(cleaned);
    }
    true
}

/// Parses `cobcrun` CLI flags (`-M`, `-c`, `-q`, `-v`, `--version`, `--help`, `--info`, `--runtime-conf`).
///
/// # Arguments
///
/// * `args` - CLI arguments excluding `argv[0]`.
/// * `cwd` - Working directory.
/// * `stdout` - Output stream for banners.
/// * `stderr` - Error stream for option diagnostics.
pub(super) fn parse_cobcrun_options(
    args: &[String],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> CobcrunParseOutcome {
    let mut preloads: Vec<String> = Vec::new();
    let mut search_dirs: Vec<PathBuf> = Vec::new();
    let mut explicit_cfg: Option<String> = None;
    let mut show_runtime_conf = false;
    let mut idx = 0_usize;
    let mut target: Option<String> = None;
    let mut trailing_args: Vec<String> = Vec::new();

    while let Some(arg) = args.get(idx).map(String::as_str) {
        match arg {
            "-q" | "--brief" | "-v" | "--verbose" => {}
            "--version" | "-V" => {
                let _ignored = write!(stdout, "cobcrun (coblang) 0.0.2{LF}");
                return CobcrunParseOutcome::ShortCircuit(0);
            }
            "--dumpversion" | "-dumpversion" => {
                let _ignored = write!(stdout, "0.0.2{LF}");
                return CobcrunParseOutcome::ShortCircuit(0);
            }
            "--help" | "-h" => {
                let _ignored = write!(
                    stdout,
                    "Usage: cobcrun [options] PROGRAM [parameter ...]{LF}  -c <file>, --config=<file>  set runtime configuration from <file>{LF}  -h, --help                  display this help and exit{LF}  -i, --info                  display build/environmentiliated information{LF}  -M <module>, --module=<module>  prepend <module> directory/preload{LF}  -q, --brief                 reduced displays{LF}  -r, --runtime-conf          display current runtime configuration{LF}  -V, --version               display cobcrun version and exit{LF}"
                );
                return CobcrunParseOutcome::ShortCircuit(0);
            }
            "--info" | "-i" => {
                let _ignored = write!(
                    stdout,
                    "cobcrun (coblang) 0.0.2{LF}COB_MODULE_EXT : so{LF}COB_OBJECT_EXT : o{LF}dynamic loading : system{LF}"
                );
                return CobcrunParseOutcome::ShortCircuit(0);
            }
            "--runtime-conf" | "-r" => {
                show_runtime_conf = true;
            }
            "-M" | "--module" => {
                idx += 1;
                let Some(val) = args.get(idx) else {
                    let _ignored =
                        write!(stderr, "cobcrun: option requires an argument -- 'M'{LF}");
                    return CobcrunParseOutcome::ShortCircuit(1);
                };
                if !apply_cobcrun_module_arg(val, cwd, &mut preloads, &mut search_dirs) {
                    let _ignored = write!(stderr, "invalid module argument ''{LF}");
                    return CobcrunParseOutcome::ShortCircuit(1);
                }
            }
            "-c" | "--config" => {
                idx += 1;
                let Some(val) = args.get(idx) else {
                    let _ignored =
                        write!(stderr, "cobcrun: option requires an argument -- 'c'{LF}");
                    return CobcrunParseOutcome::ShortCircuit(1);
                };
                explicit_cfg = Some(val.clone());
            }
            _ => {
                if let Some(val) = arg
                    .strip_prefix("-M")
                    .or_else(|| arg.strip_prefix("--module="))
                {
                    if !apply_cobcrun_module_arg(val, cwd, &mut preloads, &mut search_dirs) {
                        let _ignored = write!(stderr, "invalid module argument ''{LF}");
                        return CobcrunParseOutcome::ShortCircuit(1);
                    }
                } else if let Some(val) = arg.strip_prefix("--config=") {
                    explicit_cfg = Some(String::from(val));
                } else if arg.starts_with('-') {
                    let _ignored = write!(stderr, "cobcrun: unrecognized option '{arg}'{LF}");
                    return CobcrunParseOutcome::ShortCircuit(1);
                } else {
                    target = Some(String::from(arg));
                    trailing_args = args.get(idx + 1..).unwrap_or(&[]).to_vec();
                    break;
                }
            }
        }
        idx += 1;
    }

    CobcrunParseOutcome::Ready(CobcrunReadyPlan {
        preloads,
        search_dirs,
        explicit_cfg,
        show_runtime_conf,
        target,
        trailing_args,
    })
}

/// Returns `true` when `name` has a `.cfg` or `.conf` extension (case-insensitive).
///
/// # Arguments
///
/// * `name` - Candidate filename string.
#[must_use]
pub(super) fn has_runtime_cfg_extension(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cfg") || ext.eq_ignore_ascii_case("conf"))
}

/// Merges evaluated runtime `.cfg` preloads and search paths into `plan`.
///
/// # Arguments
///
/// * `eval_cfg` - Validated [`EvaluatedRuntimeConfig`].
/// * `plan` - Mutable [`CobcrunReadyPlan`].
pub(super) fn merge_evaluated_runtime_cfg(
    eval_cfg: EvaluatedRuntimeConfig,
    plan: &mut CobcrunReadyPlan,
) {
    let mut merged_preloads = eval_cfg.preloads;
    merged_preloads.append(&mut plan.preloads);
    plan.preloads = merged_preloads;

    let mut merged_dirs = eval_cfg.search_dirs;
    merged_dirs.append(&mut plan.search_dirs);
    plan.search_dirs = merged_dirs;
}

/// Adjusts `plan` when the first positional token is a module directory or `.cfg` file.
///
/// # Arguments
///
/// * `plan` - Mutable [`CobcrunReadyPlan`].
/// * `cwd` - Working directory.
pub(super) fn normalize_cobcrun_positional_target(plan: &mut CobcrunReadyPlan, cwd: &Path) {
    let Some(tgt) = plan.target.clone() else {
        return;
    };
    if (tgt.ends_with(['/', BS]) || cwd.join(&tgt).is_dir())
        && let Some((first, rest)) = plan.trailing_args.split_first()
    {
        plan.search_dirs.push(cwd.join(&tgt));
        plan.target = Some(first.clone());
        plan.trailing_args = rest.to_vec();
    } else if plan.explicit_cfg.is_none()
        && has_runtime_cfg_extension(&tgt)
        && cwd.join(&tgt).is_file()
        && let Some((first, rest)) = plan.trailing_args.split_first()
    {
        plan.explicit_cfg = Some(tgt);
        if matches!(first.as_str(), "--runtime-conf" | "-r") {
            plan.show_runtime_conf = true;
            plan.target = None;
        } else {
            plan.target = Some(first.clone());
        }
        plan.trailing_args = rest.to_vec();
    }
}

/// Executes a real `cobcrun` dynamic COBOL module invocation via `coblang-dynload` and `libcoblang_rt`.
///
/// # Arguments
///
/// * `args` - Command-line arguments excluding `argv[0]`.
/// * `env_vars` - Environment `(KEY, VALUE)` pairs (`COB_LIBRARY_PATH`, `COB_PRE_LOAD`, `COB_RUNTIME_CONFIG`).
/// * `cwd` - Working directory for relative module/config resolution.
/// * `stdout` - Output stream receiving `--version`, `--help`, or `--runtime-conf` banners.
/// * `stderr` - Error stream receiving CLI or dynamic-loader diagnostics.
///
/// # Returns
///
/// Process exit status (`0`..=`255`).
pub fn execute_cobcrun_driver(
    args: &[String],
    env_vars: &[(String, String)],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    if args.first().map(String::as_str) == Some("--wasm-run-cmd") {
        return execute_wasm_shell_run_cmd(args, env_vars, cwd, stderr);
    }
    let mut plan = match parse_cobcrun_options(args, cwd, stdout, stderr) {
        CobcrunParseOutcome::ShortCircuit(code) => return code,
        CobcrunParseOutcome::Ready(ready) => ready,
    };
    normalize_cobcrun_positional_target(&mut plan, cwd);

    let mut err_buf: Vec<u8> = Vec::new();
    let eval_opt =
        evaluate_runtime_config(plan.explicit_cfg.as_deref(), env_vars, cwd, &mut err_buf);
    let _ignored = stderr.write_all(&err_buf);
    let Some(eval_cfg) = eval_opt else {
        return 1;
    };

    if plan.show_runtime_conf
        || plan
            .trailing_args
            .first()
            .is_some_and(|a| matches!(a.as_str(), "--runtime-conf" | "-r"))
    {
        let mut out_buf: Vec<u8> = Vec::new();
        write_runtime_conf_report(&eval_cfg, &mut out_buf);
        let _ignored = stdout.write_all(&out_buf);
        return 0;
    }

    let Some(mut target_name) = plan.target.take() else {
        let _ignored = write!(
            stderr,
            "cobcrun: missing PROGRAM name{LF}Try 'cobcrun --help' for more information.{LF}"
        );
        return 1;
    };

    merge_evaluated_runtime_cfg(eval_cfg, &mut plan);

    if !target_name.contains(['/', BS]) && !target_name.contains('.') && target_name.len() > 31 {
        if let Some((first, rest)) = plan.trailing_args.split_first() {
            let next_target = first.clone();
            let next_args = rest.to_vec();
            plan.preloads.push(target_name);
            target_name = next_target;
            plan.trailing_args = next_args;
        } else {
            let _ignored = write!(
                stderr,
                "libcob: error: {target_name}: PROGRAM name exceeds 31 characters{LF}"
            );
            return 1;
        }
    }

    plan.search_dirs.push(cwd.to_path_buf());
    target_name = strip_return_path_wrapper(&target_name);
    let exec_target = if target_name.contains(['/', BS]) && !Path::new(&target_name).is_absolute() {
        cwd.join(&target_name).to_string_lossy().into_owned()
    } else {
        target_name.clone()
    };

    if let Some(code) = try_execute_wasm_cobcrun(
        &target_name,
        &exec_target,
        &plan,
        env_vars,
        cwd,
        stdout,
        stderr,
    ) {
        return code;
    }

    dispatch_native_cobcrun_session(
        (&target_name, &exec_target),
        &plan,
        env_vars,
        cwd,
        (stdout, stderr),
    )
}

/// Executes a native or cross-ISA `cobcrun` dynamic module session, delegating out-of-process to
/// `COBLANG_TARGET_COBCRUN_SESSION` (under optional `COBLANG_RUNNER_WRAPPER`) when configured.
///
/// # Arguments
///
/// * `targets` - `(display_target, exec_target)` pair.
/// * `plan` - Parsed [`CobcrunReadyPlan`].
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Sandbox working directory.
/// * `io_streams` - `(stdout, stderr)` output streams.
pub(super) fn dispatch_native_cobcrun_session(
    targets: (&str, &str),
    plan: &CobcrunReadyPlan,
    env_vars: &[(String, String)],
    cwd: &Path,
    io_streams: (&mut dyn Write, &mut dyn Write),
) -> u8 {
    let (target_name, exec_target) = targets;
    let (stdout, stderr) = io_streams;
    let Ok(rt_dir) = resolve_runtime_lib_dir(env_vars) else {
        let _ignored = write!(stderr, "libcob: error: runtime library not found{LF}");
        return 1;
    };
    let spec = CobcrunExecSpec {
        runtime_lib_dir: &rt_dir,
        preloads: &plan.preloads,
        search_dirs: &plan.search_dirs,
        target: exec_target,
        args: &plan.trailing_args,
    };
    let env_lookup = |k: &str| {
        env_vars
            .iter()
            .rfind(|(ek, _)| ek == k)
            .map(|(_, ev)| ev.clone())
            .or_else(|| std::env::var(k).ok())
    };
    if let Some(session_bin) = env_lookup("COBLANG_TARGET_COBCRUN_SESSION")
        .map(|v| String::from(v.trim()))
        .filter(|v| !v.is_empty())
    {
        return execute_out_of_process_cobcrun_session(
            Path::new(&session_bin),
            &spec,
            target_name,
            env_vars,
            cwd,
            (stdout, stderr),
        );
    }

    if let Ok((code, failed_preloads)) = execute_cobcrun_session(&spec) {
        for fp in failed_preloads {
            let _ignored = write!(stderr, "libcob: warning: preloading of '{fp}' failed{LF}");
        }
        code
    } else {
        for fp in &plan.preloads {
            if coblang_dynload::preload_module_by_name(fp, &plan.search_dirs).is_err() {
                let _ignored = write!(stderr, "libcob: warning: preloading of '{fp}' failed{LF}");
            }
        }
        let _ignored = write!(
            stderr,
            "libcob: error: module '{target_name}' not found{LF}"
        );
        1
    }
}

/// Spawns `session_bin` (prefixed by optional `COBLANG_RUNNER_WRAPPER`) to execute `spec` in a target-ISA process.
///
/// # Arguments
///
/// * `session_bin` - Path to the cross-compiled `target_cobcrun_session` binary.
/// * `spec` - [`CobcrunExecSpec`] to serialize and execute.
/// * `display_target` - Original target string for missing-module diagnostics.
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Sandbox working directory.
/// * `io_streams` - `(stdout, stderr)` output streams.
pub(super) fn execute_out_of_process_cobcrun_session(
    session_bin: &Path,
    spec: &CobcrunExecSpec<'_>,
    display_target: &str,
    env_vars: &[(String, String)],
    cwd: &Path,
    io_streams: (&mut dyn Write, &mut dyn Write),
) -> u8 {
    /// Platform path-list separator (`';'` on Windows, `':'` on Unix).
    const ENV_PATH_SEP: char = if cfg!(windows) { ';' } else { ':' };

    let (stdout, stderr) = io_streams;
    let env_lookup = |k: &str| {
        env_vars
            .iter()
            .rfind(|(ek, _)| ek == k)
            .map(|(_, ev)| ev.clone())
            .or_else(|| std::env::var(k).ok())
    };
    let encoded = coblang_dynload::encode_target_cobcrun_session_args(spec, display_target);
    let raw_wrap = env_lookup("COBLANG_RUNNER_WRAPPER");
    let (prog, full_args, ld_pfx) =
        wrap_command_with_runner_wrapper(raw_wrap.as_deref(), session_bin, &encoded);
    let mut cmd = std::process::Command::new(&prog);
    cmd.current_dir(cwd)
        .args(&full_args)
        .stdin(std::process::Stdio::inherit());
    if let Some(pfx) = ld_pfx {
        cmd.env("QEMU_LD_PREFIX", pfx);
    }
    for (k, v) in env_vars {
        cmd.env(k, v);
    }
    let cur_ld = env_lookup("LD_LIBRARY_PATH");
    let merged_ld =
        prepend_dir_to_search_path(spec.runtime_lib_dir, cur_ld.as_deref(), ENV_PATH_SEP);
    let cur_dyld = env_lookup("DYLD_LIBRARY_PATH");
    let merged_dyld =
        prepend_dir_to_search_path(spec.runtime_lib_dir, cur_dyld.as_deref(), ENV_PATH_SEP);
    cmd.env("LD_LIBRARY_PATH", &merged_ld);
    cmd.env("DYLD_LIBRARY_PATH", &merged_dyld);
    match cmd.output() {
        Ok(out) => {
            let _ignored = stdout.write_all(&out.stdout);
            let _ignored = stderr.write_all(&out.stderr);
            let [code, ..] = out.status.code().unwrap_or(1).to_le_bytes();
            code
        }
        Err(err) => {
            let _ignored = write!(stderr, "libcob: error: {err}{LF}");
            1
        }
    }
}

/// Dispatches WebAssembly `cobcrun` invocations either via staged `.wasm_objs/*.o` command linking
/// or direct `\0asm` module discovery.
///
/// # Arguments
///
/// * `target_name` - Resolved COBOL program or entry name.
/// * `exec_target` - Path-resolved target string.
/// * `plan` - Parsed [`CobcrunReadyPlan`].
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Sandbox working directory.
/// * `stdout` - Output stream.
/// * `stderr` - Error stream.
pub(super) fn try_execute_wasm_cobcrun(
    target_name: &str,
    exec_target: &str,
    plan: &CobcrunReadyPlan,
    env_vars: &[(String, String)],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Option<u8> {
    if let Some(code) =
        try_execute_wasm_cobcrun_with_staged_objs(target_name, plan, env_vars, cwd, stdout, stderr)
    {
        return Some(code);
    }
    let wasm_mod_path = find_wasm_module_for_cobcrun(exec_target, &plan.search_dirs, cwd)?;
    let wasm_plan = WasmtimeInvocationPlan {
        wasm_path: &wasm_mod_path,
        argv0: Some(target_name),
        guest_args: &plan.trailing_args,
        env_vars,
        cwd,
        invoke_export: None,
    };
    Some(
        match execute_wasm_via_wasmtime(&wasm_plan, Some(target_name), stdout, stderr) {
            Ok(code) => code,
            Err(err) => {
                let _ignored = write!(stderr, "libcob: error: {err}{LF}");
                1
            }
        },
    )
}

/// Emits missing-preload warnings for deduplicated `plan.preloads` on WebAssembly sandboxes.
///
/// # Arguments
///
/// * `plan` - Parsed [`CobcrunReadyPlan`] (with `COB_PRE_LOAD` already merged).
/// * `cwd` - Sandbox working directory.
/// * `stderr` - Error stream.
pub(super) fn warn_missing_wasm_cobcrun_preloads(
    plan: &CobcrunReadyPlan,
    cwd: &Path,
    stderr: &mut dyn Write,
) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut resolved = Vec::new();
    for fp in &plan.preloads {
        if !seen.insert(fp.as_str()) {
            continue;
        }
        if let Some(found) = find_wasm_module_for_cobcrun(fp, &plan.search_dirs, cwd) {
            resolved.push(found);
        } else {
            let _ignored = write!(stderr, "libcob: warning: preloading of '{fp}' failed{LF}");
        }
    }
    resolved
}

/// Outcome of scanning `.wasm_objs/*.o` and preloaded WebAssembly modules for `cobcrun`.
pub(super) enum WasmCobcrunObjCollection {
    /// Target module was not found in any search directory or preload list (error written to `stderr`).
    MissingTargetModule,
    /// Target module is resolvable; holds sorted `.o` paths when present (`None` when `.wasm_objs` is empty).
    Ready(Option<Vec<PathBuf>>),
}

/// Collects and filters staged `<cwd>/.wasm_objs/*.o` objects eligible for a `cobcrun` launch.
///
/// # Arguments
///
/// * `target_name` - Requested COBOL entry or module name.
/// * `plan` - Parsed [`CobcrunReadyPlan`].
/// * `cwd` - Sandbox working directory.
/// * `stderr` - Error stream.
pub(super) fn collect_filtered_wasm_cobcrun_objs(
    target_name: &str,
    plan: &CobcrunReadyPlan,
    cwd: &Path,
    stderr: &mut dyn Write,
) -> WasmCobcrunObjCollection {
    let mut objs: Vec<PathBuf> = std::fs::read_dir(cwd.join(".wasm_objs"))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "o"))
        .collect();
    let preloaded_paths = warn_missing_wasm_cobcrun_preloads(plan, cwd, stderr);
    if find_wasm_module_for_cobcrun(target_name, &plan.search_dirs, cwd).is_none()
        && preloaded_paths.is_empty()
    {
        let _ignored = write!(
            stderr,
            "libcob: error: module '{target_name}' not found{LF}"
        );
        return WasmCobcrunObjCollection::MissingTargetModule;
    }
    if objs.is_empty() {
        return WasmCobcrunObjCollection::Ready(None);
    }
    objs.sort();
    WasmCobcrunObjCollection::Ready(Some(objs))
}

/// Links and runs a synthetic WASI command driver over `<cwd>/.wasm_objs/*.o` when `cobcrun`
/// executes inside a WebAssembly cross-target shell-driver sandbox (`_coblang_cfg/wasm_target.txt`).
///
/// # Arguments
///
/// * `target_name` - Resolved COBOL program or entry name requested on the `cobcrun` command line.
/// * `plan` - Parsed [`CobcrunReadyPlan`] (`preloads`, `search_dirs`, `trailing_args`).
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Sandbox working directory.
/// * `stdout` - Output stream.
/// * `stderr` - Error stream.
pub(super) fn try_execute_wasm_cobcrun_with_staged_objs(
    target_name: &str,
    plan: &CobcrunReadyPlan,
    env_vars: &[(String, String)],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Option<u8> {
    let cfg_txt = std::fs::read_to_string(cwd.join("_coblang_cfg").join("wasm_target.txt")).ok()?;
    let mut cfg_lines = cfg_txt.lines();
    let triple = cfg_lines.next()?.trim();
    if triple.is_empty() {
        return None;
    }
    let sysroot_opt = cfg_lines.next().map(str::trim).filter(|s| !s.is_empty());
    let objs = match collect_filtered_wasm_cobcrun_objs(target_name, plan, cwd, stderr) {
        WasmCobcrunObjCollection::Ready(Some(list)) => list,
        WasmCobcrunObjCollection::Ready(None) => return None,
        WasmCobcrunObjCollection::MissingTargetModule => return Some(1),
    };

    let esc_tgt = target_name.replace('\\', "\\\\").replace('"', "\\\"");
    let c_src = format!(
        "#include <stdio.h>\n#include <stdlib.h>\n#include <libcob.h>\nint main(int argc, char **argv) {{\n    cob_init(argc, argv);\n    void *fn = cob_resolve(\"{esc_tgt}\");\n    if (!fn) {{\n        fprintf(stderr, \"libcob: error: module '%s' not found\\n\", \"{esc_tgt}\");\n        cob_tidy();\n        return 1;\n    }}\n    int rc = ((int (*)(void))fn)();\n    cob_tidy();\n    if (rc != 0) {{\n        exit(rc);\n    }}\n    return 0;\n}}\n"
    );
    let seq = CTOR_SHIM_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let c_path = cwd
        .join("_coblang_cfg")
        .join(format!("__cobcrun_entry_{seq}.c"));
    let wasm_out = cwd
        .join("_coblang_cfg")
        .join(format!("__cobcrun_entry_{seq}.wasm"));
    if std::fs::write(&c_path, c_src.as_bytes()).is_err() {
        return None;
    }
    let mut link_args = vec![
        format!("--target={triple}"),
        String::from("-x"),
        String::from("-fno-wasm-opt"),
    ];
    if let Some(sys) = sysroot_opt {
        link_args.push(format!("--wasm-sysroot={sys}"));
    }
    link_args.push(c_path.display().to_string());
    for obj in &objs {
        link_args.push(obj.display().to_string());
    }
    link_args.push(String::from("-o"));
    link_args.push(wasm_out.display().to_string());
    let mut l_out = Vec::new();
    let mut l_err = Vec::new();
    let l_rc = execute_compiler_driver(
        DriverFlavor::Coblang,
        &link_args,
        env_vars,
        cwd,
        &mut l_out,
        &mut l_err,
    );
    let _ignored = std::fs::remove_file(&c_path);
    if l_rc != 0 {
        let _ignored = std::fs::remove_file(&wasm_out);
        return None;
    }
    let mut run_env = env_vars.to_vec();
    let search_str: Vec<String> = plan
        .search_dirs
        .iter()
        .map(|d| d.display().to_string())
        .collect();
    if !run_env.iter().any(|(k, _)| k == "COB_LIBRARY_PATH") {
        run_env.push((String::from("COB_LIBRARY_PATH"), search_str.join(":")));
    }
    let w_plan = WasmtimeInvocationPlan {
        wasm_path: &wasm_out,
        argv0: Some(target_name),
        guest_args: &plan.trailing_args,
        env_vars: &run_env,
        cwd,
        invoke_export: None,
    };
    let res = execute_wasm_via_wasmtime(&w_plan, Some(target_name), stdout, stderr);
    let _ignored = std::fs::remove_file(&wasm_out);
    match res {
        Ok(code) => Some(code),
        Err(err) => {
            let _ignored = write!(stderr, "libcob: error: {err}{LF}");
            Some(1)
        }
    }
}

/// Collects sorted `.wasm_objs/*.o` files inside `cwd` whose lowercase stem is not in `excluded_stems`.
///
/// # Arguments
///
/// * `cwd` - Sandbox working directory.
/// * `excluded_stems` - Lowercase stems already compiled in the current command.
#[must_use]
pub(super) fn collect_sandbox_wasm_objs(cwd: &Path, excluded_stems: &[String]) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(cwd.join(".wasm_objs")) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|ext| ext == "o")
                && p.file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| !excluded_stems.contains(&s.to_ascii_lowercase()))
        })
        .collect();
    paths.sort();
    paths.into_iter().map(|p| p.display().to_string()).collect()
}

/// Marks `exe_path` executable (`0o755`) on Unix or writable on Windows.
///
/// # Arguments
///
/// * `exe_path` - Path to the generated POSIX `/bin/sh` launcher script.
///
/// # Errors
///
/// Returns [`std::io::Error`] if metadata reading or permission setting fails.
pub(super) fn set_wasm_launcher_permissions(exe_path: &Path) -> std::io::Result<()> {
    std::fs::metadata(exe_path).and_then(|meta| {
        #[cfg(unix)]
        let perms = {
            use std::os::unix::fs::PermissionsExt as _;
            let mut p = meta.permissions();
            p.set_mode(0o755);
            p
        };
        #[cfg(not(unix))]
        let perms = meta.permissions();
        std::fs::set_permissions(exe_path, perms)
    })
}

/// Wraps a linked `\0asm` executable at `exe_path` into `<exe_path>.__coblang.wasm` + `<exe_path>.__coblang.relink`
/// and writes a `0o755` POSIX `/bin/sh` launcher at `exe_path`.
///
/// # Arguments
///
/// * `exe_path` - Path of the `\0asm` binary produced by `cobc -x`.
/// * `exec_script` - Path to `_coblang_bin/coblang-wasm-exec`.
/// * `triple` - Target WebAssembly triple.
/// * `sysroot` - Optional `--wasm-sysroot` path string.
/// * `user_args` - Original `cobc` CLI arguments recorded for lazy `.wasm_objs` relinking.
///
/// # Errors
///
/// Propagates filesystem write, rename, or permission errors.
pub(super) fn wrap_wasm_executable_as_launcher(
    exe_path: &Path,
    exec_script: &str,
    triple: &str,
    sysroot: &str,
    user_args: &[String],
) -> Result<()> {
    if !has_wasm_magic_header(exe_path) {
        return Ok(());
    }
    let wasm_sidecar = PathBuf::from(format!("{}.__coblang.wasm", exe_path.display()));
    let relink_sidecar = PathBuf::from(format!("{}.__coblang.relink", exe_path.display()));
    let obj_count = exe_path
        .parent()
        .and_then(|d| std::fs::read_dir(d.join(".wasm_objs")).ok())
        .map_or(0_usize, |rd| {
            rd.flatten()
                .filter(|e| e.path().extension().is_some_and(|ext| ext == "o"))
                .count()
        });
    let mut relink_body = format!(
        "{}\n{}\n{}\n",
        crate::wasm_runtime::rpc_hex_encode(triple.as_bytes()),
        crate::wasm_runtime::rpc_hex_encode(sysroot.as_bytes()),
        crate::wasm_runtime::rpc_hex_encode(obj_count.to_string().as_bytes())
    );
    for arg in user_args {
        relink_body.push_str(&crate::wasm_runtime::rpc_hex_encode(arg.as_bytes()));
        relink_body.push('\n');
    }
    let quoted_exec = format!("'{}'", exec_script.replace('\'', "'\\''"));
    let script = format!("#!/bin/sh\nexec {quoted_exec} \"$0.__coblang.wasm\" \"$0\" \"$@\"\n");
    std::fs::rename(exe_path, &wasm_sidecar)
        .and_then(|()| std::fs::write(&relink_sidecar, relink_body.as_bytes()))
        .and_then(|()| std::fs::write(exe_path, script.as_bytes()))
        .and_then(|()| set_wasm_launcher_permissions(exe_path))
        .map_err(CoblangError::from)
}

/// Appends mode-specific flags and prior `.wasm_objs/*.o` inputs onto `forwarded` for
/// `execute_wasm_shell_cobc_wrapper`, returning the `-x` executable path to wrap as a launcher if any.
///
/// # Arguments
///
/// * `inv` - Parsed [`ParsedDriverInvocation`].
/// * `user_args` - User `cobc` CLI arguments.
/// * `cwd` - Sandbox working directory.
/// * `forwarded` - Mutable compiler argument vector.
#[must_use]
pub(super) fn prepare_wasm_shell_forwarded_args(
    inv: &ParsedDriverInvocation,
    user_args: &[String],
    cwd: &Path,
    forwarded: &mut Vec<String>,
) -> Option<PathBuf> {
    if inv.emit_c_intermediate.is_enabled() {
        forwarded.extend(user_args.iter().cloned());
        return None;
    }
    let mut stems: Vec<String> = inv
        .inputs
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
    if let Some(op) = &inv.output_path {
        stems.extend(
            Path::new(&clean_test_output_arg(op))
                .file_stem()
                .and_then(|st| st.to_str())
                .map(str::to_ascii_lowercase),
        );
    }
    if inv.mode == CompilationMode::CompileModule {
        let _ignored = std::fs::create_dir_all(cwd.join(".wasm_objs"));
        for inp in &inv.inputs {
            let p = cwd.join(clean_test_output_arg(inp));
            if let Some(fname) = p
                .file_name()
                .filter(|_| p.extension().is_some_and(|e| e == "o"))
            {
                let _ignored = std::fs::copy(&p, cwd.join(".wasm_objs").join(fname));
            }
        }
        forwarded.push(String::from("-fno-wasm-opt"));
        forwarded.push(String::from("-save-temps=.wasm_objs"));
        forwarded.extend(user_args.iter().cloned());
        if inv.job_run.is_some() {
            forwarded.extend(collect_sandbox_wasm_objs(cwd, &stems));
        }
        None
    } else if inv.mode == CompilationMode::BuildExecutable && inv.job_run.is_none() {
        forwarded.push(String::from("-fno-wasm-opt"));
        forwarded.extend(user_args.iter().cloned());
        forwarded.extend(collect_sandbox_wasm_objs(cwd, &stems));
        let out_rel = inv.output_path.as_deref().map_or_else(
            || {
                if inv.inputs.first().is_some_and(|s| s == "-") {
                    String::from("a.out")
                } else {
                    inv.inputs
                        .first()
                        .and_then(|s| Path::new(s).file_stem())
                        .and_then(|s| s.to_str())
                        .unwrap_or("a")
                        .to_owned()
                }
            },
            clean_test_output_arg,
        );
        if inv.output_path.is_none() {
            forwarded.push(String::from("-o"));
            forwarded.push(out_rel.clone());
        }
        Some(cwd.join(out_rel))
    } else {
        forwarded.extend(user_args.iter().cloned());
        None
    }
}
