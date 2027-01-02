//! Cohesive `native_link_and_shims` submodule for `pipeline`.

use super::cobcrun_loader::{
    build_fs_resolver, clean_test_output_arg, default_object_extension, link_wasm_objects,
};

use super::compile_units::is_c_or_asm_companion_input;

use super::preprocess_and_listing::extract_save_temps_dir;

use super::wasm_sysroot_and_link::{
    any_c_companion_defines_main, disambiguate_multi_unit_entries, effective_initial_format,
    frontend_source_to_hir, probe_freestanding_crt1_command, resolve_stage_output_path,
    stage_c_companion_input, stage_runtime_ctor_shim_if_needed, write_textual_ir_output,
};

use super::{
    BS, FrontendLoweringEnv, FrontendUnitBundle, LinkStagingState, LlvmArtifactUnitCtx,
    ResolvedDriverConfigs, execute_cobcrun_driver, is_prebuilt_link_input,
    wrap_command_with_runner_wrapper,
};

#[cfg(not(windows))]
use super::resolve_unix_cross_cc;

use crate::cli_features::{
    ensure_parent_dir, format_makefile_rule_for_target, write_dependency_rules,
};

use crate::wasm_runtime::{
    WasmtimeInvocationPlan, emit_wasm_interface_sidecars_if_requested, execute_wasm_via_wasmtime,
    has_wasm_magic_header,
};

use crate::{EXIT_INPUT_ERROR, JobRunSpec, ParsedDriverInvocation};

use coblang_codegen::{
    CodegenEmissionOptions, DebugInfoEmissionConfig, LinkArtifactKind,
    build_dwarf_compile_unit_spec, collect_llvm_module_wasm_exports, emit_debug_info_for_format,
    emit_llvm_ir_text, emit_target_assembly, emit_target_object_with_options,
    host_default_target_triple, locate_runtime_dso_dir, locate_runtime_lib_dir,
    resolve_output_path, translate_to_llvm_module,
};

#[cfg(not(windows))]
use coblang_codegen::{LinkerInvocationSpec, UnixLinkerSpec, invoke_unix_linker};

use coblang_common::{
    CompilationMode, DebugInfoFormat, LtoMode, Result, RuntimeLinkStrategy, TargetObjectFormat,
    WasmExecutionModel, WasmTargetTripleKind,
};

use coblang_diag::{SourceMap, SymbolInterner};

use coblang_mlir::{
    CobolMlirContext, FastDecimalLoweringPolicy, MainEntryMode,
    lower_cobol_to_llvm_mlir_for_target, lower_hir_to_cobol_mlir_with_policy, run_cobol_opt_passes,
};

use coblang_pp::PreprocessConfig;

use std::collections::BTreeSet;

use std::io::Write;

use std::path::{Path, PathBuf};

/// Returns `true` when `-main` was explicitly passed or `--job` (`-j`) is executing on a command-capable WASM target.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `has_freestanding_crt1_cmd` - Whether freestanding `crt1-command.o` is staged.
#[must_use]
pub(super) fn is_force_main_requested(
    parsed: &ParsedDriverInvocation,
    has_freestanding_crt1_cmd: bool,
) -> bool {
    parsed.extra_flags.iter().any(|f| f == "-main")
        || (parsed.job_run.is_some()
            && parsed
                .target_triple_override()
                .and_then(|t| WasmTargetTripleKind::parse_triple(t).ok())
                .is_some_and(|wk| {
                    has_freestanding_crt1_cmd
                        || matches!(
                            wk,
                            WasmTargetTripleKind::Wasm32Wasip1
                                | WasmTargetTripleKind::Wasm32Wasip1Threads
                                | WasmTargetTripleKind::Wasm32Wasip2
                        )
                }))
}

/// Executes MLIR 20 -> LLVM 20 compilation and optional native linking (`-emit-llvm`, `-S`, `-c`, `-m`, `-x`).
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `configs` - Resolved dialect, warning, listing, and CDF configurations.
/// * `env_vars` - Environment variable overrides.
/// * `cwd` - Working directory.
/// * `stdin_buf` - Optional `stdin` bytes.
/// * `stdout` - Output stream.
/// * `stderr` - Error stream.
///
/// # Errors
///
/// Propagates frontend, MLIR/LLVM lowering, object emission, linker, or job execution errors.
pub(super) fn run_codegen_mode(
    parsed: &ParsedDriverInvocation,
    configs: &ResolvedDriverConfigs,
    env_vars: &[(String, String)],
    cwd: &Path,
    stdin_buf: Option<&[u8]>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<u8> {
    let resolver = build_fs_resolver(parsed, env_vars, cwd);
    let pp_cfg = PreprocessConfig {
        initial_format: effective_initial_format(parsed),
        dialect_config: &configs.dialect_cfg,
        debug_policy: configs.debug_policy,
        initial_defines: &configs.defines,
        copybook_resolver: &resolver,
    };

    let mut staging = LinkStagingState {
        has_freestanding_crt1_cmd: probe_freestanding_crt1_command(parsed, env_vars, cwd),
        ..LinkStagingState::default()
    };
    let mut continue_after_lines: Vec<(String, u32)> = Vec::new();
    let mut seen_entries: BTreeSet<String> = BTreeSet::new();
    let mut md_rules = String::new();
    let mut cobol_idx: usize = 0;
    let mut had_frontend_error = false;
    let force_main = is_force_main_requested(parsed, staging.has_freestanding_crt1_cmd);
    let has_c_main = !force_main && any_c_companion_defines_main(&parsed.inputs, cwd);

    for (input_idx, input) in parsed.inputs.iter().enumerate() {
        if is_prebuilt_link_input(input) {
            let p = if Path::new(input).is_absolute() {
                PathBuf::from(input)
            } else {
                cwd.join(input)
            };
            staging.link_objects.push(p);
            continue;
        }
        if is_c_or_asm_companion_input(input, cwd) {
            stage_c_companion_input(
                parsed,
                input,
                input_idx,
                env_vars,
                cwd,
                &mut staging.link_objects,
                &mut staging.scratch_objects,
            )?;
            continue;
        }
        let is_primary_main =
            cobol_idx == 0 && !has_c_main && parsed.mode == CompilationMode::BuildExecutable;
        let frontend_env = FrontendLoweringEnv {
            parsed,
            pp_cfg: &pp_cfg,
            configs,
            env_vars,
            cwd,
            stdin_buf,
        };
        let Some(bundle) =
            frontend_source_to_hir(&frontend_env, input, is_primary_main, stdout, stderr)?
        else {
            had_frontend_error = true;
            cobol_idx = cobol_idx.saturating_add(1);
            continue;
        };
        append_codegen_makefile_rule(&mut md_rules, parsed, input, &bundle.copybooks);
        if had_frontend_error {
            cobol_idx = cobol_idx.saturating_add(1);
            continue;
        }
        continue_after_lines.extend(bundle.continue_after_lines.iter().cloned());

        if lower_and_stage_unit(
            bundle,
            parsed,
            cwd,
            input,
            &mut cobol_idx,
            &mut seen_entries,
            (stdout, &mut staging),
        )? {
            return Ok(0);
        }
    }

    if had_frontend_error {
        for tmp_o in &staging.scratch_objects {
            let _ignored = std::fs::remove_file(tmp_o);
        }
        return Ok(EXIT_INPUT_ERROR);
    }

    emit_codegen_dependency_rules_if_needed(parsed, &md_rules, cwd, stdout)?;
    stage_runtime_ctor_shim_if_needed(
        parsed,
        env_vars,
        cwd,
        &continue_after_lines,
        &mut staging.link_objects,
        &mut staging.scratch_objects,
    )?;

    let linked_artifact = finalize_link_if_needed(parsed, env_vars, cwd, &staging)?;
    if let (Some(job), Some(artifact_path)) = (&parsed.job_run, linked_artifact.as_deref()) {
        return run_compiled_job(parsed, job, artifact_path, env_vars, cwd, stdout, stderr);
    }
    Ok(0)
}

/// Appends a target-aware `-MD` Makefile dependency rule when `parsed.dependency_spec` is set.
///
/// # Arguments
///
/// * `md_rules` - Mutable Makefile rule accumulator.
/// * `parsed` - Parsed driver CLI options.
/// * `input` - Root COBOL source path displayed as the first prerequisite.
/// * `copybooks` - Ordered list of copybook prerequisites.
fn append_codegen_makefile_rule(
    md_rules: &mut String,
    parsed: &ParsedDriverInvocation,
    input: &str,
    copybooks: &[String],
) {
    if let Some(dep_spec) = &parsed.dependency_spec {
        md_rules.push_str(&format_makefile_rule_for_target(
            dep_spec,
            input,
            copybooks,
            parsed.target_triple_override(),
        ));
    }
}

/// Writes `-MD` / `-MMD` Makefile dependency sidecars when `parsed.dependency_spec` is present.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `md_rules` - Accumulated Makefile rule lines.
/// * `cwd` - Working directory.
/// * `stdout` - Output stream when `-MF -` is used.
///
/// # Errors
///
/// Propagates dependency sidecar write errors.
pub(super) fn emit_codegen_dependency_rules_if_needed(
    parsed: &ParsedDriverInvocation,
    md_rules: &str,
    cwd: &Path,
    stdout: &mut dyn Write,
) -> Result<()> {
    if let Some(dep_spec) = &parsed.dependency_spec {
        let cleaned_out = parsed.output_path.as_deref().map(clean_test_output_arg);
        write_dependency_rules(
            dep_spec,
            cleaned_out.as_deref(),
            parsed.inputs.first().map(String::as_str),
            md_rules,
            cwd,
            stdout,
        )?;
    }
    Ok(())
}

/// Selects [`MainEntryMode::EmitMain`] vs [`MainEntryMode::OmitMain`] for a lowered COBOL unit.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `cwd` - Working directory.
/// * `has_freestanding_crt1_cmd` - Whether freestanding `crt1-command.o` is staged.
/// * `cobol_idx` - 0-based COBOL unit index.
#[must_use]
pub(super) fn select_unit_main_entry_mode(
    parsed: &ParsedDriverInvocation,
    cwd: &Path,
    has_freestanding_crt1_cmd: bool,
    cobol_idx: usize,
) -> MainEntryMode {
    let force_main = is_force_main_requested(parsed, has_freestanding_crt1_cmd);
    let has_c_main = !force_main && any_c_companion_defines_main(&parsed.inputs, cwd);
    let is_module = parsed.mode == CompilationMode::CompileModule && !force_main;
    let target_uses_c_main = parsed
        .target_triple_override()
        .and_then(|t| WasmTargetTripleKind::parse_triple(t).ok())
        .is_none_or(|wk| {
            if matches!(
                wk,
                WasmTargetTripleKind::Wasm32UnknownUnknown
                    | WasmTargetTripleKind::Wasm64UnknownUnknown
            ) && has_freestanding_crt1_cmd
            {
                !is_module
            } else {
                WasmExecutionModel::default_for_target(wk, is_module).requires_command_main()
            }
        });
    if ((parsed.mode == CompilationMode::BuildExecutable || parsed.executable_requested)
        && target_uses_c_main
        && !has_c_main
        && cobol_idx == 0)
        || (force_main && cobol_idx == 0)
    {
        MainEntryMode::EmitMain
    } else {
        MainEntryMode::OmitMain
    }
}

/// Lowers one validated [`FrontendUnitBundle`] through MLIR/LLVM and returns `Ok(true)` if an
/// `--emit-mlir*` textual IR dump short-circuited the compilation.
///
/// # Arguments
///
/// * `bundle` - Validated frontend HIR bundle.
/// * `parsed` - Parsed driver CLI options.
/// * `cwd` - Working directory.
/// * `input` - Input source path.
/// * `cobol_idx` - Mutable 0-based COBOL unit counter.
/// * `seen_entries` - Seen `PROGRAM-ID` names across multi-file units.
/// * `stage_io` - `(stdout, staging)` output sinks.
///
/// # Errors
///
/// Propagates MLIR lowering, pass execution, IR emission, or LLVM object staging errors.
pub(super) fn lower_and_stage_unit(
    mut bundle: FrontendUnitBundle,
    parsed: &ParsedDriverInvocation,
    cwd: &Path,
    input: &str,
    cobol_idx: &mut usize,
    seen_entries: &mut BTreeSet<String>,
    stage_io: (&mut dyn Write, &mut LinkStagingState),
) -> Result<bool> {
    let (stdout, staging) = stage_io;
    let emit_cobol_mlir = parsed.extra_flags.iter().any(|f| f == "--emit-mlir");
    let emit_llvm_mlir = parsed.extra_flags.iter().any(|f| f == "--emit-mlir-llvm");

    let (hir, syms) = (&mut bundle.resolved_hir, &mut bundle.interner);
    let disambig_res = disambiguate_multi_unit_entries(hir, syms, seen_entries, *cobol_idx);
    disambig_res.and_then(|()| {
        if *cobol_idx == 0 {
            let cleaned_out = parsed.output_path.as_deref().map(clean_test_output_arg);
            emit_wasm_interface_sidecars_if_requested(
                parsed,
                &bundle.resolved_hir,
                &bundle.interner,
                input,
                cleaned_out.as_deref(),
                cwd,
            )?;
        }

        let llvm_mod_res: Result<Option<coblang_codegen::OwnedLlvmModule>> = {
            let mlir_ctx = CobolMlirContext::new();
            let decimal_policy = FastDecimalLoweringPolicy::for_opt_level(parsed.optimization);
            lower_hir_to_cobol_mlir_with_policy(
                &mlir_ctx,
                &bundle.resolved_hir,
                &bundle.source_map,
                &bundle.interner,
                decimal_policy,
            )
            .and_then(|verified_cobol| {
                if emit_cobol_mlir {
                    return run_cobol_opt_passes(&mlir_ctx, verified_cobol, parsed.optimization)
                        .and_then(|optimized_cobol| {
                            write_textual_ir_output(
                                cwd,
                                input,
                                parsed.output_path.as_deref(),
                                "mlir",
                                &optimized_cobol.to_mlir_text(),
                                stdout,
                            )
                            .map(|()| None)
                        });
                }
                let main_mode = select_unit_main_entry_mode(
                    parsed,
                    cwd,
                    staging.has_freestanding_crt1_cmd,
                    *cobol_idx,
                );
                *cobol_idx = cobol_idx.saturating_add(1);
                lower_cobol_to_llvm_mlir_for_target(
                    &mlir_ctx,
                    &verified_cobol,
                    parsed.optimization,
                    main_mode,
                    parsed.target_triple_override(),
                )
                .and_then(|lowered_llvm| {
                    if emit_llvm_mlir {
                        return write_textual_ir_output(
                            cwd,
                            input,
                            parsed.output_path.as_deref(),
                            "mlir",
                            &lowered_llvm.to_mlir_text(),
                            stdout,
                        )
                        .map(|()| None);
                    }
                    translate_to_llvm_module(&lowered_llvm).map(Some)
                })
            })
        };
        let Some(llvm_mod) = llvm_mod_res? else {
            return Ok(true);
        };
        stage_translated_llvm_unit(
            &llvm_mod,
            (&bundle.resolved_hir.0, &bundle.source_map, &bundle.interner),
            parsed,
            cwd,
            input,
            *cobol_idx,
            (stdout, staging),
        )
        .map(|()| false)
    })
}

/// Executes `-j` / `-jd` / `--job=<args>` immediately after compiling an executable or module.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `job` - [`JobRunSpec`] containing optional CLI arguments.
/// * `artifact_path` - Path to the linked executable or `.so` module.
/// * `env_vars` - Environment overrides.
/// * `cwd` - Working directory.
/// * `stdout` - Output stream.
/// * `stderr` - Error stream.
///
/// # Errors
///
/// Propagates runtime library lookup or child process execution errors.
pub(super) fn run_compiled_job(
    parsed: &ParsedDriverInvocation,
    job: &JobRunSpec,
    artifact_path: &Path,
    env_vars: &[(String, String)],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<u8> {
    let split_args: Vec<String> = job.raw_args.as_deref().map_or_else(Vec::new, |s| {
        s.split_whitespace().map(String::from).collect()
    });

    if has_wasm_magic_header(artifact_path) {
        let argv0_str = artifact_path.display().to_string();
        let plan = WasmtimeInvocationPlan {
            wasm_path: artifact_path,
            argv0: Some(&argv0_str),
            guest_args: &split_args,
            env_vars,
            cwd,
            invoke_export: None,
        };
        let req_entry = artifact_path.file_stem().and_then(std::ffi::OsStr::to_str);
        return execute_wasm_via_wasmtime(&plan, req_entry, stdout, stderr);
    }

    if parsed.mode == CompilationMode::BuildExecutable {
        return resolve_runtime_dso_dir(env_vars).and_then(|rt_dir| {
            let env_lookup = |k: &str| {
                env_vars
                    .iter()
                    .rfind(|(ek, _)| ek == k)
                    .map(|(_, ev)| ev.clone())
                    .or_else(|| std::env::var(k).ok())
            };
            let raw_wrap = env_lookup("COBLANG_RUNNER_WRAPPER");
            let (prog, full_args, ld_pfx) =
                wrap_command_with_runner_wrapper(raw_wrap.as_deref(), artifact_path, &split_args);
            let mut cmd = std::process::Command::new(&prog);
            cmd.current_dir(cwd).args(&full_args);
            let rt_s = rt_dir.to_string_lossy().into_owned();
            cmd.env("DYLD_LIBRARY_PATH", &rt_s);
            cmd.env("LD_LIBRARY_PATH", &rt_s);
            if let Some(pfx) = ld_pfx {
                cmd.env("QEMU_LD_PREFIX", pfx);
            }
            for (k, v) in env_vars {
                cmd.env(k, v);
            }
            #[cfg(windows)]
            {
                let cur_path = env_vars
                    .iter()
                    .rfind(|(k, _)| k.eq_ignore_ascii_case("PATH"))
                    .map(|(_, v)| v.clone())
                    .or_else(|| std::env::var("PATH").ok());
                cmd.env(
                    "PATH",
                    prepend_dir_to_search_path(&rt_dir, cur_path.as_deref(), ';'),
                );
            }
            let out = cmd.output()?;
            let _ignored = stdout.write_all(&out.stdout);
            let _ignored = stderr.write_all(&out.stderr);
            let code = out
                .status
                .code()
                .and_then(|c| u8::try_from(c & 0xFF).ok())
                .unwrap_or(1);
            Ok(code)
        });
    }

    let mod_dir = artifact_path
        .parent()
        .unwrap_or(cwd)
        .to_string_lossy()
        .into_owned();
    let mod_stem = artifact_path
        .file_stem()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or("a")
        .to_owned();
    let mut cr_args = vec![String::from("-M"), mod_dir, mod_stem];
    cr_args.extend(split_args);
    Ok(execute_cobcrun_driver(
        &cr_args, env_vars, cwd, stdout, stderr,
    ))
}

/// Attaches optional DWARF/CodeView debug info to `llvm_mod` and emits or stages the target artifact.
///
/// # Arguments
///
/// * `llvm_mod` - Translated [`coblang_codegen::OwnedLlvmModule`].
/// * `hir_meta` - `(hir_module, source_map, interner)` tuple for DWARF emission.
/// * `parsed` - Parsed driver CLI options.
/// * `cwd` - Working directory.
/// * `input` - Input source path.
/// * `cobol_idx` - 1-based COBOL unit ordinal.
/// * `outputs` - `(stdout, staging)` output sinks.
///
/// # Errors
///
/// Propagates DWARF attachment or artifact emission errors.
pub(super) fn stage_translated_llvm_unit(
    llvm_mod: &coblang_codegen::OwnedLlvmModule,
    hir_meta: (&coblang_hir::HirModule, &SourceMap, &SymbolInterner),
    parsed: &ParsedDriverInvocation,
    cwd: &Path,
    input: &str,
    cobol_idx: usize,
    outputs: (&mut dyn Write, &mut LinkStagingState),
) -> Result<()> {
    let (stdout, staging) = outputs;
    let (hir_mod, source_map, interner) = hir_meta;
    let triple = parsed
        .target_triple_override()
        .map_or_else(host_default_target_triple, String::from);
    let obj_fmt = TargetObjectFormat::from_target_triple(&triple);
    let dbg_fmt = parsed.resolve_debug_info_format(obj_fmt);
    staging
        .wasm_c_exports
        .extend(collect_llvm_module_wasm_exports(llvm_mod));
    let dbg_res = if dbg_fmt == DebugInfoFormat::None {
        Ok(())
    } else {
        let src_path = cwd.join(input);
        let cu_spec = build_dwarf_compile_unit_spec(
            hir_mod,
            source_map,
            interner,
            &src_path,
            parsed.optimization,
        );
        emit_debug_info_for_format(
            llvm_mod,
            &cu_spec,
            &DebugInfoEmissionConfig {
                format: dbg_fmt,
                target_triple: triple.clone(),
            },
        )
    };
    dbg_res.and_then(|()| {
        emit_or_stage_llvm_artifact(
            parsed,
            &LlvmArtifactUnitCtx {
                cwd,
                input,
                cobol_idx,
                triple: &triple,
            },
            llvm_mod,
            stdout,
            staging,
        )
    })
}

/// Prepends `dir` ahead of `existing` using `sep` (`';'` on Windows, `':'` on Unix).
///
/// # Arguments
///
/// * `dir` - Directory path to prepend.
/// * `existing` - Optional existing `PATH` / `LD_LIBRARY_PATH` value.
/// * `sep` - Platform path-list delimiter (`';'` or `':'`).
#[must_use]
pub fn prepend_dir_to_search_path(dir: &Path, existing: Option<&str>, sep: char) -> String {
    existing.filter(|s| !s.is_empty()).map_or_else(
        || dir.display().to_string(),
        |rest| format!("{}{sep}{rest}", dir.display()),
    )
}

/// Resolves [`RuntimeLinkStrategy`] from `parsed` (`CrossLangThinLto` under `-flto=thin`, `StaticRuntime` under `-static`, else `DynamicRuntime`).
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
#[must_use]
pub fn resolve_runtime_link_strategy(parsed: &ParsedDriverInvocation) -> RuntimeLinkStrategy {
    if parsed.resolve_lto_mode() == LtoMode::Thin
        && parsed.link_binding == crate::LinkBindingMode::ForceStaticAll
    {
        RuntimeLinkStrategy::CrossLangThinLto
    } else if parsed.link_binding == crate::LinkBindingMode::ForceStaticAll {
        RuntimeLinkStrategy::StaticRuntime
    } else {
        RuntimeLinkStrategy::DynamicRuntime
    }
}

/// Invokes the system linker for module/executable modes and cleans up temporary `.o` files.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `env_vars` - Ambient environment pairs.
/// * `cwd` - Working directory.
/// * `staging` - Accumulated linker objects, scratch `.o` paths, and WASM C-ABI export names.
///
/// # Errors
///
/// Propagates system linker invocation errors from [`link_compiled_objects`].
pub(super) fn finalize_link_if_needed(
    parsed: &ParsedDriverInvocation,
    env_vars: &[(String, String)],
    cwd: &Path,
    staging: &LinkStagingState,
) -> Result<Option<PathBuf>> {
    if matches!(
        parsed.mode,
        CompilationMode::CompileModule | CompilationMode::BuildExecutable
    ) {
        let save_temps = extract_save_temps_dir(parsed, cwd).is_some();
        let link_res = parsed
            .target_triple_override()
            .and_then(|t| WasmTargetTripleKind::parse_triple(t).ok())
            .map_or_else(
                || link_compiled_objects(parsed, env_vars, cwd, &staging.link_objects),
                |wasm_kind| {
                    link_wasm_objects(
                        parsed,
                        wasm_kind,
                        env_vars,
                        cwd,
                        &staging.link_objects,
                        &staging.wasm_c_exports,
                    )
                },
            );
        if !save_temps {
            for tmp_o in &staging.scratch_objects {
                let _ignored = std::fs::remove_file(tmp_o);
            }
        }
        return link_res.map(Some);
    }
    Ok(None)
}

/// Emits `.ll`, `.s`, `.o`, or stages a temporary `.o` for linking.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `unit_ctx` - Per-unit [`LlvmArtifactUnitCtx`] path, ordinal, and target triple.
/// * `llvm_mod` - Translated LLVM module.
/// * `stdout` - Output stream.
/// * `staging` - Mutable [`LinkStagingState`] accumulating staged and temporary `.o` files.
///
/// # Errors
///
/// Propagates assembly/object target codegen or disk write errors.
pub(super) fn emit_or_stage_llvm_artifact(
    parsed: &ParsedDriverInvocation,
    unit_ctx: &LlvmArtifactUnitCtx<'_>,
    llvm_mod: &coblang_codegen::OwnedLlvmModule,
    stdout: &mut dyn Write,
    staging: &mut LinkStagingState,
) -> Result<()> {
    let LlvmArtifactUnitCtx {
        cwd,
        input,
        cobol_idx,
        triple,
    } = *unit_ctx;
    let link_objects = &mut staging.link_objects;
    let scratch_objects = &mut staging.scratch_objects;
    let cleaned_out = parsed.output_path.as_deref().map(clean_test_output_arg);
    match parsed.mode {
        CompilationMode::EmitLlvmIr => {
            let ll_text = emit_llvm_ir_text(llvm_mod);
            let ll_res = write_textual_ir_output(
                cwd,
                input,
                parsed.output_path.as_deref(),
                "ll",
                &ll_text,
                stdout,
            );
            ll_res?;
        }
        CompilationMode::EmitAssembly => {
            let asm_text = emit_target_assembly(llvm_mod, triple, parsed.optimization)?;
            let out_path = resolve_stage_output_path(cwd, input, cleaned_out.as_deref(), "s");
            ensure_parent_dir(&out_path)?;
            std::fs::write(out_path, asm_text.as_bytes())?;
        }
        CompilationMode::CompileObject => {
            let wasm_features = WasmTargetTripleKind::parse_triple(triple)
                .ok()
                .and_then(|wk| parsed.resolve_wasm_features(wk).ok());
            let emit_opts = CodegenEmissionOptions {
                cpu_spec: parsed.resolve_target_cpu_spec(),
                runtime_link: resolve_runtime_link_strategy(parsed),
                lto_mode: parsed.resolve_lto_mode(),
                wasm_features,
                sanitizers: parsed
                    .resolve_sanitizers()
                    .unwrap_or(coblang_common::SanitizerSet::NONE),
            };
            let obj =
                emit_target_object_with_options(llvm_mod, triple, parsed.optimization, &emit_opts)?;
            let def_ext = default_object_extension(triple);
            let out_path = resolve_stage_output_path(cwd, input, cleaned_out.as_deref(), def_ext);
            ensure_parent_dir(&out_path)?;
            std::fs::write(out_path, obj.as_bytes())?;
        }
        CompilationMode::CompileModule
        | CompilationMode::BuildExecutable
        | CompilationMode::PreprocessOnly
        | CompilationMode::SyntaxOnly => {
            let wasm_features = WasmTargetTripleKind::parse_triple(triple)
                .ok()
                .and_then(|wk| parsed.resolve_wasm_features(wk).ok());
            let emit_opts = CodegenEmissionOptions {
                cpu_spec: parsed.resolve_target_cpu_spec(),
                runtime_link: resolve_runtime_link_strategy(parsed),
                lto_mode: parsed.resolve_lto_mode(),
                wasm_features,
                sanitizers: parsed
                    .resolve_sanitizers()
                    .unwrap_or(coblang_common::SanitizerSet::NONE),
            };
            let obj =
                emit_target_object_with_options(llvm_mod, triple, parsed.optimization, &emit_opts)?;
            if let Some(st_dir) = extract_save_temps_dir(parsed, cwd) {
                let stem = if input == "-" {
                    "a"
                } else {
                    Path::new(input)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("a")
                };
                let obj_ext = default_object_extension(triple);
                let kept_obj = st_dir.join(format!("{stem}.{obj_ext}"));
                std::fs::create_dir_all(&st_dir)
                    .and_then(|()| std::fs::write(&kept_obj, obj.as_bytes()))?;
                link_objects.push(kept_obj);
            } else {
                let tmp_obj = cwd.join(format!(
                    "__coblang_tmp_{}_{cobol_idx}.o",
                    std::process::id()
                ));
                std::fs::write(&tmp_obj, obj.as_bytes())?;
                link_objects.push(tmp_obj.clone());
                scratch_objects.push(tmp_obj);
            }
        }
    }
    Ok(())
}

/// Distinguishes link-time (`-L` / `/LIBPATH:`) vs dynamic-load-time (`dlopen` / `LoadLibraryExW` / `PATH`)
/// `coblang_rt` directory queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RuntimeDirQuery {
    /// Directory containing `libcoblang_rt.{dylib,so,a}` or `coblang_rt{.dll,}.lib` for linking.
    LinkLibrary,
    /// Directory containing `libcoblang_rt.{dylib,so}` or `coblang_rt.dll` for runtime execution.
    DynamicLibrary,
}

/// Resolves the `coblang_rt` directory matching `query` from `env_vars`, `current_exe`, and workspace target paths.
///
/// # Arguments
///
/// * `env_vars` - Environment `(KEY, VALUE)` pairs (`COBLANG_RT_LIB_DIR`).
/// * `query` - [`RuntimeDirQuery::LinkLibrary`] vs [`RuntimeDirQuery::DynamicLibrary`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::LinkerInvocation`] when `coblang_rt` cannot be located.
fn resolve_runtime_dir_for(
    env_vars: &[(String, String)],
    query: RuntimeDirQuery,
) -> Result<PathBuf> {
    let locator = match query {
        RuntimeDirQuery::LinkLibrary => locate_runtime_lib_dir,
        RuntimeDirQuery::DynamicLibrary => locate_runtime_dso_dir,
    };
    let raw_override = match env_vars.iter().find(|(k, _)| k == "COBLANG_RT_LIB_DIR") {
        Some((_, v)) => Some(v.clone()),
        None => std::env::var("COBLANG_RT_LIB_DIR").ok(),
    };
    if let Some(ov) = raw_override.as_deref().filter(|v| !v.is_empty()) {
        return locator(Some(Path::new(ov)), None, &[]);
    }
    let exe_path = std::env::current_exe().ok();
    let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
    let workspace_target = vec![
        root.join("target/debug"),
        root.join("target/release"),
        root.join("target/llvm-cov-target/debug"),
    ];

    locator(None, exe_path.as_deref(), &workspace_target)
}

/// Resolves the link-time directory containing `libcoblang_rt.{dylib,so,a}` or `coblang_rt{.dll,}.lib`.
///
/// # Arguments
///
/// * `env_vars` - Environment `(KEY, VALUE)` pairs (`COBLANG_RT_LIB_DIR`).
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::LinkerInvocation`] when `libcoblang_rt` cannot be located.
pub(super) fn resolve_runtime_lib_dir(env_vars: &[(String, String)]) -> Result<PathBuf> {
    resolve_runtime_dir_for(env_vars, RuntimeDirQuery::LinkLibrary)
}

/// Resolves the runtime directory containing `libcoblang_rt.{dylib,so}` or `coblang_rt.dll`.
///
/// # Arguments
///
/// * `env_vars` - Environment `(KEY, VALUE)` pairs (`COBLANG_RT_LIB_DIR`).
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::LinkerInvocation`] when loadable `coblang_rt` cannot be located.
pub(super) fn resolve_runtime_dso_dir(env_vars: &[(String, String)]) -> Result<PathBuf> {
    resolve_runtime_dir_for(env_vars, RuntimeDirQuery::DynamicLibrary)
}

/// Invokes the system linker for `CompileModule` (`-m`) or `BuildExecutable` (`-x`), returning the output path.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `env_vars` - Environment overrides (`COBLANG_RT_LIB_DIR`).
/// * `cwd` - Working directory.
/// * `link_objects` - Object files to link.
///
/// # Errors
///
/// Propagates runtime library lookup or native system linker invocation errors.
#[cfg(not(windows))]
pub(super) fn link_compiled_objects(
    parsed: &ParsedDriverInvocation,
    env_vars: &[(String, String)],
    cwd: &Path,
    link_objects: &[PathBuf],
) -> Result<PathBuf> {
    let rt_dir = resolve_runtime_lib_dir(env_vars)?;

    let (kind, default_ext) = if parsed.mode == CompilationMode::CompileModule {
        (LinkArtifactKind::SharedModule, "so")
    } else {
        (LinkArtifactKind::Executable, "")
    };
    let primary_in = parsed.inputs.first().map_or("a.out", String::as_str);
    let stem_path = if primary_in == "-" {
        Path::new("a.cob")
    } else {
        Path::new(primary_in)
    };
    let cleaned_out = parsed.output_path.as_deref().map(clean_test_output_arg);
    if let Some(out_s) = cleaned_out.as_deref()
        && out_s.ends_with(['/', BS])
    {
        let dir = cwd.join(out_s.trim_end_matches(['/', BS]));
        std::fs::create_dir_all(&dir)?;
    }
    let mut output_path =
        if primary_in == "-" && cleaned_out.is_none() && kind == LinkArtifactKind::Executable {
            cwd.join("a.out")
        } else {
            resolve_output_path(cwd, stem_path, cleaned_out.as_deref(), default_ext)
        };
    if kind == LinkArtifactKind::SharedModule && output_path.extension().is_none() {
        let _ignored = output_path.set_extension("so");
    }
    ensure_parent_dir(&output_path)?;
    let extra_lib_dirs = parsed
        .library_dirs
        .iter()
        .map(|d| cwd.join(d.trim_end_matches(['/', '\\'])))
        .collect();

    let mut object_inputs = link_objects.to_vec();
    #[cfg(not(target_os = "macos"))]
    if kind == LinkArtifactKind::Executable {
        object_inputs.push(PathBuf::from("-Wl,--export-dynamic"));
    }
    for lflag in &parsed.linker_flags {
        for tok in lflag.split_whitespace() {
            object_inputs.push(PathBuf::from(tok));
        }
    }

    let sanitizers = parsed
        .resolve_sanitizers()
        .unwrap_or(coblang_common::SanitizerSet::NONE);
    let env_lookup = |k: &str| {
        env_vars
            .iter()
            .rfind(|(ek, _)| ek == k)
            .map(|(_, ev)| ev.clone())
            .or_else(|| std::env::var(k).ok())
    };
    let resolved_cc = resolve_unix_cross_cc(
        parsed.target_triple_override(),
        !sanitizers.is_empty(),
        parsed.resolve_lto_mode(),
        &env_lookup,
    );
    let spec = LinkerInvocationSpec {
        linker_bin: resolved_cc.bin.to_string_lossy().into_owned(),
        kind,
        object_inputs,
        output_path: output_path.clone(),
        runtime_lib_dir: rt_dir,
        extra_lib_dirs,
        extra_libs: parsed.libraries.clone(),
    };
    let unix_spec = UnixLinkerSpec {
        base: spec,
        target_triple: resolved_cc.clang_target,
        sysroot: parsed.sysroot_override().map(PathBuf::from),
        fuse_ld: parsed.fuse_ld_override().map(String::from),
        sanitizers,
        lto_mode: resolved_cc.effective_lto,
    };
    invoke_unix_linker(&unix_spec)?;
    if kind == LinkArtifactKind::Executable
        && output_path.extension().and_then(|e| e.to_str()) == Some("c")
    {
        let _copied_bytes: u64 = std::fs::copy(&output_path, output_path.with_extension(""))?;
    }
    Ok(output_path)
}

/// Invokes `lld-link.exe` or `link.exe` on Windows MSVC for `-m` (`.dll`) and `-x` (`.exe`) targets.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `env_vars` - Environment overrides (`COBLANG_RT_LIB_DIR`).
/// * `cwd` - Working directory.
/// * `link_objects` - COFF `.obj` / `.lib` files to link.
///
/// # Errors
///
/// Propagates runtime locator, MSVC SDK discovery, or `link.exe`/`lld-link.exe` invocation errors.
#[cfg(windows)]
pub(super) fn link_compiled_objects(
    parsed: &ParsedDriverInvocation,
    env_vars: &[(String, String)],
    cwd: &Path,
    link_objects: &[PathBuf],
) -> Result<PathBuf> {
    use coblang_codegen::{
        HostMsvcFsProbe, MsvcLinkerSpec, collect_coff_object_c_exports, discover_msvc_environment,
        invoke_msvc_linker,
    };
    use coblang_common::{StackReserveBytes, TargetArch};

    let rt_dir = resolve_runtime_lib_dir(env_vars)?;
    let (kind, default_ext) = if parsed.mode == CompilationMode::CompileModule {
        (LinkArtifactKind::SharedModule, "dll")
    } else {
        (LinkArtifactKind::Executable, "exe")
    };
    let primary_in = parsed.inputs.first().map_or("a", String::as_str);
    let stem_path = Path::new(if primary_in == "-" {
        "a.cob"
    } else {
        primary_in
    });
    let cleaned_out = parsed.output_path.as_deref().map(clean_test_output_arg);
    if let Some(out_s) = cleaned_out.as_deref()
        && out_s.ends_with(['/', BS])
    {
        let dir = cwd.join(out_s.trim_end_matches(['/', BS]));
        std::fs::create_dir_all(&dir)?;
    }
    let mut output_path = resolve_output_path(cwd, stem_path, cleaned_out.as_deref(), default_ext);
    if output_path.extension().is_none() {
        let _ignored = output_path.set_extension(default_ext);
    }
    ensure_parent_dir(&output_path)?;

    let triple = parsed
        .target_triple_override()
        .map_or_else(host_default_target_triple, String::from);
    let arch = TargetArch::from_target_triple(&triple);
    let msvc = discover_msvc_environment(
        arch,
        parsed.prefer_lld_linker(),
        &|k| {
            env_vars
                .iter()
                .rfind(|(ek, _)| ek == k)
                .map(|(_, ev)| ev.clone())
                .or_else(|| std::env::var(k).ok())
        },
        &HostMsvcFsProbe::default(),
    )?;
    let mut extra_lib_dirs: Vec<PathBuf> = parsed
        .library_dirs
        .iter()
        .map(|d| cwd.join(d.trim_end_matches(['/', '\\'])))
        .collect();
    extra_lib_dirs.extend(msvc.all_lib_dirs());

    let debug_pdb_path = parsed
        .debug_info_enabled()
        .then(|| output_path.with_extension("pdb"));
    let spec = MsvcLinkerSpec {
        flavor: msvc.linker_flavor,
        linker_bin: msvc.linker_path.display().to_string(),
        arch,
        kind,
        object_inputs: link_objects.to_vec(),
        output_path: output_path.clone(),
        runtime_lib_dir: rt_dir,
        extra_lib_dirs,
        extra_libs: parsed.libraries.clone(),
        runtime_strategy: resolve_runtime_link_strategy(parsed),
        debug_pdb_path,
        opt_level: parsed.optimization,
        stack_reserve: StackReserveBytes::DEFAULT_8_MIB,
        exported_symbols: collect_coff_object_c_exports(link_objects),
    };
    invoke_msvc_linker(&spec)?;
    if kind == LinkArtifactKind::Executable {
        if primary_in == "-" && cleaned_out.is_none() {
            let _copied_bytes: u64 = std::fs::copy(&output_path, cwd.join("a.out"))?;
        } else if output_path.extension().and_then(|e| e.to_str()) == Some("c") {
            let _copied_bytes: u64 = std::fs::copy(&output_path, output_path.with_extension(""))?;
        }
    }
    Ok(output_path)
}

/// Builds the `wasm-ld` `--export=<sym>` symbol list for `parsed`.
///
/// Preserves explicit `-K` entries, auto-exports compiled COBOL C-ABI wrapper symbols on reactor
/// models (`WasiReactor`, `FreestandingReactor`), and appends `wizer.initialize` under `-fwasm-preinit`.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `exec_model` - Active [`WasmExecutionModel`].
/// * `wasm_c_exports` - Defined user-facing C-ABI function symbols collected from lowered LLVM units.
#[must_use]
pub fn build_wasm_exported_symbols(
    parsed: &ParsedDriverInvocation,
    exec_model: WasmExecutionModel,
    wasm_c_exports: &[String],
) -> Vec<String> {
    let mut exported_symbols = parsed.static_entries.clone();
    if !exec_model.requires_command_main() {
        for sym in wasm_c_exports {
            if !exported_symbols.contains(sym) {
                exported_symbols.push(sym.clone());
            }
        }
    }
    if parsed.is_wasm_preinit_enabled() && !exported_symbols.iter().any(|s| s == "wizer.initialize")
    {
        exported_symbols.push(String::from("wizer.initialize"));
    }
    exported_symbols
}

/// Resolves `-l<name>` library requests on WebAssembly targets, substituting staged `.wasm_objs/<name>.o`
/// objects when no static `lib<name>.a` archive exists in `extra_lib_dirs` or `wasi_lib_dir`.
///
/// # Arguments
///
/// * `libraries` - Requested `-l<name>` stems from CLI.
/// * `extra_lib_dirs` - `-L` search directories.
/// * `wasi_lib_dir` - Optional `wasi-sdk` sysroot `lib` directory.
/// * `cwd` - Sandbox working directory.
/// * `object_inputs` - Mutable list of `.o` inputs passed to `wasm-ld`.
#[must_use]
pub(super) fn resolve_wasm_extra_libs_and_objs(
    libraries: &[String],
    extra_lib_dirs: &[PathBuf],
    wasi_lib_dir: Option<&Path>,
    cwd: &Path,
    object_inputs: &mut Vec<PathBuf>,
) -> Vec<String> {
    let mut kept_libs = Vec::with_capacity(libraries.len());
    for lib in libraries {
        let archive_name = format!("lib{lib}.a");
        let has_archive = wasi_lib_dir.is_some_and(|d| d.join(&archive_name).is_file())
            || extra_lib_dirs
                .iter()
                .any(|d| d.join(&archive_name).is_file());
        if has_archive {
            kept_libs.push(lib.clone());
            continue;
        }
        let staged_obj = cwd.join(".wasm_objs").join(format!("{lib}.o"));
        let has_wasm_dso = extra_lib_dirs.iter().any(|d| {
            d.join(format!("lib{lib}.so")).is_file()
                || d.join(format!("lib{lib}.wasm")).is_file()
                || d.join(format!("{lib}.so")).is_file()
                || d.join(format!("{lib}.wasm")).is_file()
        });
        if staged_obj.is_file() {
            let already = object_inputs.iter().any(|p| {
                p.file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case(format!("{lib}.o")))
            });
            if !already {
                object_inputs.push(staged_obj);
            }
        } else if !has_wasm_dso {
            kept_libs.push(lib.clone());
        }
    }
    kept_libs
}

/// Computes the destination `.wasm` (or `a.out` when reading stdin without `-o`) output path for [`link_wasm_objects`].
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `cwd` - Working directory.
#[must_use]
pub(super) fn resolve_wasm_link_output_path(
    parsed: &ParsedDriverInvocation,
    cwd: &Path,
) -> PathBuf {
    let primary_in = parsed.inputs.first().map_or("a", String::as_str);
    let stem_path = Path::new(if primary_in == "-" {
        "a.cob"
    } else {
        primary_in
    });
    let cleaned_out = parsed.output_path.as_deref().map(clean_test_output_arg);
    if primary_in == "-" && cleaned_out.is_none() && parsed.mode == CompilationMode::BuildExecutable
    {
        cwd.join("a.out")
    } else {
        resolve_output_path(cwd, stem_path, cleaned_out.as_deref(), "wasm")
    }
}
