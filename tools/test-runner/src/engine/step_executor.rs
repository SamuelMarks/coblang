//! In-process and external COBOL, C companion, and WebAssembly compile/run step executors.

use std::path::{Path, PathBuf};

use coblang_common::{
    Capability, CoblangError, CompilationMode, CompileCSpec, CompileCobolSpec, Dialect,
    DriverFlavor, OptimizationLevel, Result, RunBinarySpec, SourceFormat, TestManifest, TestStep,
    TextEncoding, WasmTargetTripleKind,
};
use coblang_scaffold_driver::wasm_runtime::{
    WasmHostRpcGuard, WasmHostRpcSpec, WasmtimeInvocationPlan, build_wasmtime_run_args,
    find_wasm_module_for_cobcrun, has_wasm_magic_header, resolve_wasm_reactor_invoke_export,
    resolve_wasmtime_binary, strip_wasmtime_invoke_return_line,
};
use coblang_scaffold_driver::{
    EXIT_UNIMPLEMENTED, execute_cobcrun, execute_compiler_driver, execute_driver,
};

use super::oracle_comparison::{evaluate_external_compile, evaluate_run_binary_output};
use super::scheduler::materialize_files;
use super::{CompilerBackend, RawStepDisposition, RunnerConfig};
use crate::matcher::DiagnosticMessagePolicy;
use crate::process::{
    CommandSpec, ProcessOutput, compile_c_companion_for_target, run_command_with_timeout,
};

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
pub(super) fn execute_step(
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
pub(super) fn is_wasm_c_executable_spec(cc: &CompileCSpec) -> bool {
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

/// Prepends `backend`'s `RunnerWrapper` when executing a cross-compiled native guest executable.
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

/// Prepends `backend`'s `RunnerWrapper` when executing a cross-compiled native guest executable,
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
            runtime_bin: PathBuf::from("wasmtime"),
            module_path: wasm_file.clone(),
            exit_code: coblang_common::ProcessExitStatus::Unavailable,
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
/// cross-ISA native `RunnerWrapper` without overwriting explicit test overrides.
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
/// runtime path adjustments with cross-ISA `RunnerWrapper` environment variables.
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
