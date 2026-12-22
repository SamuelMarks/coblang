//! Incremental compiler pipeline execution for `coblang` (`-E` preprocessor & `-t`/`-T` listings).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use coblang_codegen::{
    CodegenEmissionOptions, DebugInfoEmissionConfig, HostWasmFsProbe, LinkArtifactKind,
    WasmLinkerSpec, WasmOptRunRequest, build_dwarf_compile_unit_spec,
    collect_llvm_module_wasm_exports, discover_wasm_ld, discover_wasm_sysroot,
    emit_debug_info_for_format, emit_llvm_ir_text, emit_target_assembly,
    emit_target_object_with_options, format_combined_command_error, host_default_target_triple,
    invoke_wasm_linker, locate_runtime_lib_dir, maybe_run_wasm_opt, resolve_output_path,
    translate_to_llvm_module,
};
#[cfg(not(windows))]
use coblang_codegen::{LinkerInvocationSpec, UnixLinkerSpec, invoke_unix_linker};
use coblang_common::{
    CoblangError, CobolExitCode, CompilationMode, DebugInfoFormat, DriverFlavor, LtoMode,
    OptimizationLevel, Result, RuntimeLinkStrategy, TargetObjectFormat, TextEncoding,
    WasmExecutionModel, WasmFeatureProfile, WasmFeatureSet, WasmTargetTripleKind,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, SourceMap, SymbolInterner,
    WarningPolicy,
};
use coblang_dynload::{CobcrunExecSpec, execute_cobcrun_session};
use coblang_hir::ResolvedHirModule;
use coblang_mlir::{
    CobolMlirContext, FastDecimalLoweringPolicy, MainEntryMode,
    lower_cobol_to_llvm_mlir_for_target, lower_hir_to_cobol_mlir_with_policy, run_cobol_opt_passes,
};
use coblang_pp::{
    CdfValue, DebugLinePolicy, FilesystemCopybookResolver, HeaderVisibility, ListingOptions,
    ListingSymbols, ListingWidth, MessageVisibility, PreprocessConfig, PreprocessLimits,
    PreprocessSourceInput, emit_preprocessed_source, preprocess_source_file_with_env,
    render_compiler_listing_with_sources,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

use crate::cli_features::{
    MgFallbackResolver, collect_ordered_copybooks, ensure_parent_dir, format_makefile_rule,
    render_diagnostics_with_caret, render_driver_query, strip_return_path_wrapper,
    validate_c_include_headers, write_dependency_rules,
};
use crate::runtime_conf::{
    EvaluatedRuntimeConfig, evaluate_runtime_config, is_known_compiler_conf_key,
    prevalidate_compiler_conf, write_runtime_conf_report,
};
use crate::wasm_runtime::{
    WasmtimeInvocationPlan, emit_wasm_interface_sidecars_if_requested,
    execute_wasm_command_inherited, execute_wasm_via_wasmtime, find_wasm_module_for_cobcrun,
    has_wasm_magic_header, maybe_package_wasm_component,
};
use crate::{
    DependencyEmissionMode, DependencyOutputSpec, EXIT_CLI_USAGE, EXIT_INPUT_ERROR, JobRunSpec,
    ParsedDriverInvocation, flavor_label, parse_driver_args,
};

/// Line-feed character (`0x0A`).
const LF: char = '\u{000a}';
/// Horizontal tab character (`0x09`).
const TAB: char = '\u{0009}';
/// Backslash character (`0x5C`).
const BS: char = '\u{005c}';
/// Single-quote character (`0x27`).
const SQ: char = '\u{0027}';
/// Sentinel header written to intermediate `.c` files emitted by `cobc -C`.
const C_INTERMEDIATE_HEADER: &str = "/* COBLANG_C_INTERMEDIATE */";

/// Executes the full `coblang` MLIR/LLVM 20 compiler pipeline with an empty `stdin` stream,
/// returning a strongly-typed [`CobolExitCode`].
///
/// # Arguments
///
/// * `flavor` - CLI personality (`Coblang`, `Cobc`, or `Gcobol`).
/// * `args` - Command-line arguments excluding `argv[0]`.
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides (`COB_COPY_DIR`, `COB_COPY_LIB_*`).
/// * `cwd` - Working directory used to resolve relative source, copybook, and output paths.
/// * `stdout` - Output stream receiving `--version`, `--help`, or `-E` stdout output.
/// * `stderr` - Error stream receiving compiler diagnostics.
///
/// # Errors
///
/// Propagates [`CoblangError`] if CLI parsing, configuration loading, or compilation fails prior to
/// top-level CLI error rendering.
pub fn execute_compiler_driver_typed(
    flavor: DriverFlavor,
    args: &[String],
    env_vars: &[(String, String)],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<CobolExitCode> {
    let mut empty_in = std::io::empty();
    execute_compiler_driver_typed_with_stdin(
        flavor,
        args,
        env_vars,
        cwd,
        &mut empty_in,
        stdout,
        stderr,
    )
}

/// Executes the full `coblang` MLIR/LLVM 20 compiler pipeline with an explicit `stdin` reader
/// (used when `-` is passed as an input source file).
///
/// # Arguments
///
/// * `flavor` - CLI personality (`Coblang`, `Cobc`, or `Gcobol`).
/// * `args` - Command-line arguments excluding `argv[0]`.
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Working directory used to resolve relative source, copybook, and output paths.
/// * `stdin` - Standard input stream read when `-` is passed as an input file.
/// * `stdout` - Output stream receiving banners, `-E`, or `-M` output.
/// * `stderr` - Error stream receiving compiler diagnostics.
///
/// # Errors
///
/// Propagates [`CoblangError`] on CLI or configuration errors.
pub fn execute_compiler_driver_typed_with_stdin(
    flavor: DriverFlavor,
    args: &[String],
    env_vars: &[(String, String)],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<CobolExitCode> {
    if args.first().map(String::as_str) == Some("--wasm-shell-wrapper") {
        return execute_wasm_shell_cobc_wrapper(args, env_vars, cwd, stdin, stdout, stderr);
    }
    let label = flavor_label(flavor);
    let mut parsed = parse_driver_args(flavor, args)?;

    if let Some(query) = &parsed.query {
        return Ok(render_driver_query(
            label,
            parsed.dialect,
            query,
            stdout,
            stderr,
        ));
    }

    for inp in &mut parsed.inputs {
        if inp != "-" {
            *inp = clean_test_output_arg(inp);
        }
    }

    if !prevalidate_all_conf_flags(flavor, &parsed, env_vars, cwd, stderr) {
        return Ok(CobolExitCode::ERROR);
    }

    let stdin_buf = match validate_and_read_inputs(&parsed, cwd, label, stdin, stderr)? {
        ValidatedInputOutcome::ValidationFailed => return Ok(CobolExitCode::ERROR),
        ValidatedInputOutcome::Ready(buf) => buf,
    };

    let Some(configs) = build_driver_configs(&parsed, env_vars, cwd, label, stderr)? else {
        return Ok(CobolExitCode::ERROR);
    };

    if let Some(dep_spec) = &parsed.dependency_spec
        && dep_spec.mode == DependencyEmissionMode::PreprocessOnlyM
    {
        let code = run_dependency_only_mode(
            &parsed,
            dep_spec,
            &configs,
            env_vars,
            cwd,
            stdin_buf.as_deref(),
            (stdout, stderr),
        )?;
        return Ok(CobolExitCode::new(code));
    }

    if parsed.emit_c_intermediate.is_enabled() {
        let code = run_emit_c_intermediate_mode(
            &parsed,
            &configs,
            env_vars,
            cwd,
            stdin_buf.as_deref(),
            stdout,
            stderr,
        )?;
        return Ok(CobolExitCode::new(code));
    }

    let raw_code_res = match parsed.mode {
        CompilationMode::PreprocessOnly => run_preprocess_mode(
            &parsed,
            &configs,
            env_vars,
            cwd,
            stdin_buf.as_deref(),
            stdout,
            stderr,
        ),
        CompilationMode::SyntaxOnly => run_syntax_only_mode(
            &parsed,
            &configs,
            env_vars,
            cwd,
            stdin_buf.as_deref(),
            stdout,
            stderr,
        ),
        CompilationMode::EmitLlvmIr
        | CompilationMode::EmitAssembly
        | CompilationMode::CompileObject
        | CompilationMode::CompileModule
        | CompilationMode::BuildExecutable => run_codegen_mode(
            &parsed,
            &configs,
            env_vars,
            cwd,
            stdin_buf.as_deref(),
            stdout,
            stderr,
        ),
    };
    let raw_code = raw_code_res?;
    Ok(CobolExitCode::new(raw_code))
}

/// Pre-validates all `-conf=` / `--conf=` CLI flags before input probing.
///
/// # Arguments
///
/// * `flavor` - Active [`DriverFlavor`].
/// * `parsed` - Parsed driver CLI options.
/// * `env_vars` - Ambient environment overrides (`COB_CONFIG_DIR`).
/// * `cwd` - Working directory.
/// * `stderr` - Diagnostic error stream.
fn prevalidate_all_conf_flags(
    flavor: DriverFlavor,
    parsed: &ParsedDriverInvocation,
    env_vars: &[(String, String)],
    cwd: &Path,
    stderr: &mut dyn Write,
) -> bool {
    let cfg_dir_override = env_vars
        .iter()
        .rfind(|(k, _)| k == "COB_CONFIG_DIR")
        .filter(|(_, v)| !v.is_empty())
        .map(|(_, v)| cwd.join(v));
    let require_complete_conf = flavor == DriverFlavor::Cobc;
    for flag in &parsed.extra_flags {
        if let Some(conf_rel) = flag
            .strip_prefix("-conf=")
            .or_else(|| flag.strip_prefix("--conf="))
            && !prevalidate_compiler_conf(
                conf_rel,
                cwd,
                cfg_dir_override.as_deref(),
                require_complete_conf,
                stderr,
            )
        {
            return false;
        }
    }
    true
}

/// Outcome of validating input paths and reading optional `stdin` bytes.
enum ValidatedInputOutcome {
    /// Input validation failed (diagnostic already written to `stderr`).
    ValidationFailed,
    /// All input paths validated; holds `Some(bytes)` if `stdin` (`-`) was read.
    Ready(Option<Vec<u8>>),
}

/// Validates input filenames (`-`, wildcards/quotes, existence) and reads `stdin` if `-` was passed.
///
/// # Arguments
///
/// * `parsed` - Parsed invocation.
/// * `cwd` - Working directory.
/// * `label` - Driver binary label.
/// * `stdin` - Standard input stream.
/// * `stderr` - Diagnostic error writer.
///
/// # Errors
///
/// Propagates `stdin` read errors.
fn validate_and_read_inputs(
    parsed: &ParsedDriverInvocation,
    cwd: &Path,
    label: &str,
    stdin: &mut dyn Read,
    stderr: &mut dyn Write,
) -> Result<ValidatedInputOutcome> {
    let cli_lbl = effective_cli_label(parsed, label);
    let stdin_count = parsed.inputs.iter().filter(|s| s.as_str() == "-").count();
    if stdin_count > 1 {
        let _ignored = write!(stderr, "{cli_lbl}: only one stdin input allowed{LF}");
        return Ok(ValidatedInputOutcome::ValidationFailed);
    }

    let mut stdin_bytes = None;
    for input in &parsed.inputs {
        if input == "-" {
            let mut buf = Vec::new();
            let limit = u64::from(MAX_DRIVER_SOURCE_BYTES).saturating_add(1);
            let _ignored = stdin.take(limit).read_to_end(&mut buf)?;
            stdin_bytes = Some(buf);
            continue;
        }
        for bad_ch in ['*', '?', '"', SQ] {
            if input.contains(bad_ch) {
                let _ignored = write!(
                    stderr,
                    "{cli_lbl}: file name may not contain '{bad_ch}'{LF}"
                );
                return Ok(ValidatedInputOutcome::ValidationFailed);
            }
        }
        let candidate = if Path::new(input).is_absolute() {
            PathBuf::from(input)
        } else {
            cwd.join(input)
        };
        if !candidate.exists() {
            if parsed.flavor == DriverFlavor::Cobc {
                let _ignored = write!(stderr, "cobc: {input}: No such file or directory{LF}");
            } else {
                let _ignored = write!(
                    stderr,
                    "{label}: error: {input}: No such file or directory{LF}"
                );
            }
            return Ok(ValidatedInputOutcome::ValidationFailed);
        }
        if input == "_driver_stub.cob" {
            let _ignored = write!(
                stderr,
                "{label}: error: {input}: external shell driver test stub requires host shell{LF}"
            );
            return Ok(ValidatedInputOutcome::ValidationFailed);
        }
    }
    Ok(ValidatedInputOutcome::Ready(stdin_bytes))
}

/// Executes the `coblang` MLIR/LLVM 20 compiler pipeline with an empty `stdin` stream and returns `u8`.
///
/// # Arguments
///
/// * `flavor` - CLI personality (`Coblang`, `Cobc`, or `Gcobol`).
/// * `args` - Command-line arguments excluding `argv[0]`.
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides (`COB_COPY_DIR`, `COB_COPY_LIB_*`).
/// * `cwd` - Working directory used to resolve relative source, copybook, and output paths.
/// * `stdout` - Output stream receiving `--version`, `--help`, or `-E` stdout output.
/// * `stderr` - Error stream receiving compiler diagnostics.
#[must_use]
pub fn execute_compiler_driver(
    flavor: DriverFlavor,
    args: &[String],
    env_vars: &[(String, String)],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    let mut empty_in = std::io::empty();
    execute_compiler_driver_with_stdin(flavor, args, env_vars, cwd, &mut empty_in, stdout, stderr)
}

/// Executes the `coblang` MLIR/LLVM 20 compiler pipeline with an explicit `stdin` reader and
/// formats top-level [`CoblangError`]s onto `stderr`, returning the raw `u8` exit status.
///
/// # Arguments
///
/// * `flavor` - CLI personality (`Coblang`, `Cobc`, or `Gcobol`).
/// * `args` - Command-line arguments excluding `argv[0]`.
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Working directory.
/// * `stdin` - Standard input stream read when `-` is passed as an input file.
/// * `stdout` - Output stream.
/// * `stderr` - Error stream.
#[must_use]
pub fn execute_compiler_driver_with_stdin(
    flavor: DriverFlavor,
    args: &[String],
    env_vars: &[(String, String)],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    let label = flavor_label(flavor);
    let first_arg = args.first().map(String::as_str);
    if first_arg == Some("--wasm-shell-wrapper") {
        let user_args = args.get(4..).unwrap_or(&[]);
        if let Err(err) = parse_driver_args(flavor, user_args) {
            return format_top_level_cli_error(flavor, label, &err, stderr);
        }
    } else if first_arg != Some("--wasm-run-cmd")
        && let Err(err) = parse_driver_args(flavor, args)
    {
        return format_top_level_cli_error(flavor, label, &err, stderr);
    }
    match execute_compiler_driver_typed_with_stdin(
        flavor, args, env_vars, cwd, stdin, stdout, stderr,
    ) {
        Ok(code) => code.as_u8(),
        Err(err) => format_top_level_pipeline_error(flavor, label, &err, stderr),
    }
}

/// Formats top-level `parse_driver_args` failures according to `flavor` (`cobc` exits `1`, `coblang` exits `2`).
///
/// # Arguments
///
/// * `flavor` - Driver personality.
/// * `label` - Driver binary label.
/// * `err` - CLI error returned by `parse_driver_args`.
/// * `stderr` - Error output stream.
#[must_use]
fn format_top_level_cli_error(
    flavor: DriverFlavor,
    label: &str,
    err: &CoblangError,
    stderr: &mut dyn Write,
) -> u8 {
    if flavor == DriverFlavor::Cobc {
        let raw = err.to_string();
        let clean = raw.strip_prefix("invalid CLI usage: ").unwrap_or(&raw);
        if clean == "no input files supplied" {
            let _ignored = write!(stderr, "cobc: no input files{LF}");
        } else {
            let _ignored = write!(stderr, "cobc: {clean}{LF}");
        }
        EXIT_INPUT_ERROR
    } else {
        let _ignored = write!(stderr, "{label}: error: {err}{LF}");
        EXIT_CLI_USAGE
    }
}

/// Formats runtime/config/codegen [`CoblangError`]s surfaced from `execute_compiler_driver_typed_with_stdin`.
///
/// # Arguments
///
/// * `flavor` - Driver personality.
/// * `label` - Driver binary label.
/// * `err` - Error returned by the pipeline.
/// * `stderr` - Error output stream.
#[must_use]
fn format_top_level_pipeline_error(
    flavor: DriverFlavor,
    label: &str,
    err: &CoblangError,
    stderr: &mut dyn Write,
) -> u8 {
    match err {
        CoblangError::InvalidCli { message } if flavor == DriverFlavor::Cobc => {
            let _ignored = write!(stderr, "cobc: {message}{LF}");
        }
        CoblangError::ConfigLoad {
            path,
            line,
            message,
        } => {
            if path == "<cli>" {
                let _ignored = write!(stderr, "configuration error:{LF}{message}{LF}");
            } else {
                let _ignored = write!(
                    stderr,
                    "configuration error:{LF}{path}:{line}: {message}{LF}"
                );
            }
        }
        _ => {
            let _ignored = write!(stderr, "{label}: error: {err}{LF}");
        }
    }
    EXIT_INPUT_ERROR
}

/// Active `-t` / `-T` listing file destination and options.
struct ListingRequest {
    /// Destination path relative to `cwd`.
    path: PathBuf,
    /// Listing formatting options.
    options: ListingOptions,
}

/// Resolved dialect, warning, listing, `-D`, debug-line, and `EXEC` precompiler configurations for a driver run.
struct ResolvedDriverConfigs {
    /// Active dialect configuration.
    dialect_cfg: DialectConfig,
    /// Active warning policy.
    warning_policy: WarningPolicy,
    /// Optional `-t` / `-T` listing request.
    listing_req: Option<ListingRequest>,
    /// Pre-populated `-D` CDF definitions.
    defines: Vec<(String, CdfValue)>,
    /// Policy governing column-7 `'D'` lines.
    debug_policy: DebugLinePolicy,
    /// Clean-room `EXEC SQL` precompiler backend (`-fexec-sql=`).
    sql_backend: coblang_pp::exec_block::ExecSqlBackend,
    /// Clean-room `EXEC CICS` precompiler backend (`-fexec-cics=`).
    cics_backend: coblang_pp::exec_block::ExecCicsBackend,
}

/// Emits `libcob` warnings when the highest-priority non-empty `TMPDIR`/`TMP`/`TEMP` variable is invalid.
///
/// # Arguments
///
/// * `env_vars` - Ambient environment pairs.
/// * `cwd` - Working directory.
/// * `stderr` - Diagnostic error writer.
fn warn_invalid_temp_env(env_vars: &[(String, String)], cwd: &Path, stderr: &mut dyn Write) {
    for key in ["TMPDIR", "TMP", "TEMP"] {
        if let Some((_, v)) = env_vars.iter().rfind(|(k, _)| k.eq_ignore_ascii_case(key))
            && !v.is_empty()
        {
            if !cwd.join(v).is_dir() {
                let _ignored = write!(
                    stderr,
                    "libcob: warning: Temporary directory {key} is invalid, adjust TMPDIR!{LF}"
                );
            }
            return;
        }
    }
}

/// Inserts the default `CHARSET` CDF variable (`ASCII` or `EBCDIC`) when not explicitly defined via `-D`.
///
/// # Arguments
///
/// * `defines` - Mutable CDF variable definitions.
/// * `dialect_cfg` - Resolved [`DialectConfig`].
fn ensure_default_charset_define(
    defines: &mut Vec<(String, CdfValue)>,
    dialect_cfg: &DialectConfig,
) {
    if !defines
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("CHARSET"))
    {
        let cs = match dialect_cfg.internal_charset {
            coblang_diag::InternalCharsetMode::Ebcdic => "EBCDIC",
            coblang_diag::InternalCharsetMode::Ascii => "ASCII",
        };
        defines.insert(
            0,
            (String::from("CHARSET"), CdfValue::Text(String::from(cs))),
        );
    }
}

/// Builds the resolved dialect, warning, listing, and CDF configurations for `parsed`.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `env_vars` - Ambient environment pairs.
/// * `cwd` - Working directory.
/// * `label` - Driver binary label.
/// * `stderr` - Diagnostic error writer.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on invalid `-conf=` / `-cb_conf=` or `-W` flags.
fn build_driver_configs(
    parsed: &ParsedDriverInvocation,
    env_vars: &[(String, String)],
    cwd: &Path,
    label: &str,
    stderr: &mut dyn Write,
) -> Result<Option<ResolvedDriverConfigs>> {
    let mut dialect_cfg = DialectConfig::for_dialect(parsed.dialect);
    if parsed.flavor == DriverFlavor::Gcobol {
        dialect_cfg.enable_gcobol_flavor();
    } else if parsed.flavor == DriverFlavor::Cobc {
        dialect_cfg
            .driver_flags
            .set(coblang_diag::DriverDialectFlag::CobcFlavor, true);
    }
    apply_invocation_encoding(&mut dialect_cfg, &parsed.encoding)?;
    let mut warning_policy = WarningPolicy::new();
    let mut listing_opts = ListingOptions::default();
    let mut listing_path: Option<PathBuf> = None;
    let mut defines = Vec::new();
    let mut debug_policy = DebugLinePolicy::StripDebugLines;
    let mut sql_backend = coblang_pp::exec_block::ExecSqlBackend::Disabled;
    let mut cics_backend = coblang_pp::exec_block::ExecCicsBackend::Disabled;

    let cfg_dir_override = env_vars
        .iter()
        .rfind(|(k, _)| k == "COB_CONFIG_DIR")
        .filter(|(_, v)| !v.is_empty())
        .map(|(_, v)| cwd.join(v));
    for flag in &parsed.extra_flags {
        if let Some(conf_rel) = flag
            .strip_prefix("-conf=")
            .or_else(|| flag.strip_prefix("--conf="))
        {
            apply_conf_flag(
                &mut dialect_cfg,
                &strip_return_path_wrapper(conf_rel),
                cwd,
                cfg_dir_override.as_deref(),
            )?;
        }
    }
    warn_invalid_temp_env(env_vars, cwd, stderr);

    for flag in &parsed.extra_flags {
        if flag.starts_with("-conf=") || flag.starts_with("--conf=") || flag == "-q" {
            continue;
        }
        let mut accum = DriverFlagAccum {
            dialect_cfg: &mut dialect_cfg,
            warning_policy: &mut warning_policy,
            listing_opts: &mut listing_opts,
            listing_path: &mut listing_path,
            defines: &mut defines,
            debug_policy: &mut debug_policy,
            sql_backend: &mut sql_backend,
            cics_backend: &mut cics_backend,
        };
        if !apply_single_extra_driver_flag(flag, parsed, cwd, label, stderr, &mut accum)? {
            return Ok(None);
        }
    }

    ensure_default_charset_define(&mut defines, &dialect_cfg);
    if !probe_pre_copybooks(&dialect_cfg, parsed, env_vars, cwd, label, stderr) {
        return Ok(None);
    }

    let listing_req = listing_path.map(|path| ListingRequest {
        path,
        options: listing_opts,
    });
    Ok(Some(ResolvedDriverConfigs {
        dialect_cfg,
        warning_policy,
        listing_req,
        defines,
        debug_policy,
        sql_backend,
        cics_backend,
    }))
}

/// Mutable references updated while folding `parsed.extra_flags` into [`ResolvedDriverConfigs`].
struct DriverFlagAccum<'a> {
    /// Dialect configuration accumulator.
    dialect_cfg: &'a mut DialectConfig,
    /// Warning policy accumulator.
    warning_policy: &'a mut WarningPolicy,
    /// Listing options accumulator.
    listing_opts: &'a mut ListingOptions,
    /// Optional listing destination path.
    listing_path: &'a mut Option<PathBuf>,
    /// CDF `-D` variable definitions.
    defines: &'a mut Vec<(String, CdfValue)>,
    /// Debug-line policy.
    debug_policy: &'a mut DebugLinePolicy,
    /// `EXEC SQL` precompiler backend accumulator.
    sql_backend: &'a mut coblang_pp::exec_block::ExecSqlBackend,
    /// `EXEC CICS` precompiler backend accumulator.
    cics_backend: &'a mut coblang_pp::exec_block::ExecCicsBackend,
}

/// Applies a `-w` or `-W...` warning CLI switch to `accum.dialect_cfg` and `accum.warning_policy`.
///
/// # Arguments
///
/// * `flag` - Raw warning CLI flag (`-w` or `-W...`).
/// * `flavor` - Active [`DriverFlavor`] governing error wording on unknown flags.
/// * `accum` - Mutable configuration accumulators.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] when `flag` names an unrecognized warning option.
fn apply_warning_cli_driver_flag(
    flag: &str,
    flavor: DriverFlavor,
    accum: &mut DriverFlagAccum<'_>,
) -> Result<()> {
    if flag == "-Wno-dialect" || flag == "-w" || flag == "-Wno-all" {
        accum.dialect_cfg.driver_flags.set(
            coblang_diag::DriverDialectFlag::SuppressDialectWarnings,
            true,
        );
    } else if matches!(flag, "-Wdialect" | "-Wall" | "-Wextra" | "-W") {
        accum.dialect_cfg.driver_flags.set(
            coblang_diag::DriverDialectFlag::SuppressDialectWarnings,
            false,
        );
    }
    if matches!(flag, "-Wunsupported" | "-Werror=unsupported") {
        accum.dialect_cfg.driver_flags.set(
            coblang_diag::DriverDialectFlag::ExplicitWarnUnsupported,
            true,
        );
    } else if flag == "-Wno-unsupported" {
        accum.dialect_cfg.driver_flags.set(
            coblang_diag::DriverDialectFlag::ExplicitWarnUnsupported,
            false,
        );
    }
    accum.warning_policy.apply_cli_flag(flag).map_err(|err| {
        if flavor == DriverFlavor::Cobc {
            CoblangError::InvalidCli {
                message: format!("unrecognized option '{flag}'"),
            }
        } else {
            err
        }
    })
}

/// Applies infallible debugging, `-fec=`, `-fodoslide`, `-frelax-syntax-checks`, `-fdiagnostics-show-option`,
/// and `--copy=` flags to `accum`, returning `true` when `flag` was handled.
///
/// # Arguments
///
/// * `flag` - Raw CLI flag string.
/// * `accum` - Mutable configuration accumulators.
fn try_apply_ec_or_debug_driver_flag(flag: &str, accum: &mut DriverFlagAccum<'_>) -> bool {
    if flag == "-fdebugging-line" {
        *accum.debug_policy = DebugLinePolicy::CompileDebugLines;
    } else if flag == "-debug" || flag == "-d" || flag == "--debug" {
        accum
            .dialect_cfg
            .bounds_checks
            .apply_ec_cli_flag(coblang_diag::BoundCheckToggle::EnabledFatal, "bound");
        let _ignored = accum.dialect_cfg.feature_rules.insert(
            coblang_diag::FeatureRuleKey::StackCheck,
            coblang_diag::FeatureDisposition::Ok,
        );
    } else if let Some(ec_spec) = flag.strip_prefix("-fec=") {
        accum
            .dialect_cfg
            .bounds_checks
            .apply_ec_cli_flag(coblang_diag::BoundCheckToggle::EnabledFatal, ec_spec);
        apply_ec_size_cli_rules(
            accum.dialect_cfg,
            ec_spec,
            coblang_diag::FeatureDisposition::Ok,
        );
    } else if let Some(ec_spec) = flag.strip_prefix("-fno-ec=") {
        accum
            .dialect_cfg
            .bounds_checks
            .apply_ec_cli_flag(coblang_diag::BoundCheckToggle::Disabled, ec_spec);
        apply_ec_size_cli_rules(
            accum.dialect_cfg,
            ec_spec,
            coblang_diag::FeatureDisposition::Ignore,
        );
    } else if flag == "-fodoslide" {
        let _ignored = accum
            .dialect_cfg
            .apply_conf_key_value("odoslide", "yes", "<cli>", 1);
    } else if flag == "-fno-odoslide" {
        let _ignored = accum
            .dialect_cfg
            .apply_conf_key_value("odoslide", "no", "<cli>", 1);
    } else if flag == "-frelax-syntax-checks" {
        let _ignored =
            accum
                .dialect_cfg
                .apply_conf_key_value("relax-syntax-checks", "yes", "<cli>", 1);
    } else if flag == "-fdiagnostics-show-option" {
        accum
            .dialect_cfg
            .driver_flags
            .set(coblang_diag::DriverDialectFlag::DiagShowOption, true);
        let _ignored = accum
            .warning_policy
            .apply_cli_flag("-Wconstant-numlit-expression");
        let _ignored = accum.warning_policy.apply_cli_flag("-Wadditional");
    } else if let Some(book) = flag.strip_prefix("--copy=") {
        accum
            .dialect_cfg
            .pre_copybooks
            .push(String::from(book.trim()));
    } else {
        return false;
    }
    true
}

/// Applies one extra `-W*`, `-D*`, `-f*`, `-t*`, `--copy=`, or `-cb_conf=` flag to `accum`.
///
/// # Arguments
///
/// * `flag` - Raw CLI flag string.
/// * `parsed` - Parsed driver CLI options.
/// * `cwd` - Working directory.
/// * `label` - Driver binary label.
/// * `stderr` - Diagnostic error writer.
/// * `accum` - Mutable configuration accumulators.
///
/// # Errors
///
/// Propagates dialect configuration validation or I/O errors.
fn apply_single_extra_driver_flag(
    flag: &str,
    parsed: &ParsedDriverInvocation,
    cwd: &Path,
    label: &str,
    stderr: &mut dyn Write,
    accum: &mut DriverFlagAccum<'_>,
) -> Result<bool> {
    if let Some(kv) = flag.strip_prefix("-cb_conf=")
        && let Some((k, v)) = kv.split_once(':').or_else(|| kv.split_once('='))
    {
        accum
            .dialect_cfg
            .apply_conf_key_value(k.trim(), v.trim(), "<cli>", 1)?;
    } else if flag == "-w" || flag.starts_with("-W") {
        apply_warning_cli_driver_flag(flag, parsed.flavor, accum)?;
    } else if let Some(def) = flag.strip_prefix("-D") {
        accum.defines.push(parse_cli_define(def));
    } else if try_apply_ec_or_debug_driver_flag(flag, accum) {
        // Handled debugging, exception-checking, or pre-copybook flag.
    } else if let Some(cs_val) = flag.strip_prefix("-fdefault-colseq=") {
        accum
            .dialect_cfg
            .apply_conf_key_value("default-colseq", cs_val.trim(), "<cli>", 1)?;
    } else if let Some(fcs_val) = flag.strip_prefix("-fdefault-file-colseq=") {
        accum.dialect_cfg.apply_conf_key_value(
            "default-file-colseq",
            fcs_val.trim(),
            "<cli>",
            1,
        )?;
    } else if apply_listing_flag(
        flag,
        parsed,
        label,
        accum.listing_opts,
        accum.listing_path,
        stderr,
    ) {
        // Handled listing option.
    } else if let Some(tbl_spec) = flag.strip_prefix("-febcdic-table=") {
        let ebcdic_lbl = effective_cli_label(parsed, label);
        if !apply_ebcdic_table_cli_flag(accum.dialect_cfg, tbl_spec, cwd, ebcdic_lbl, stderr) {
            return Ok(false);
        }
    } else if let Some(sql_val) = flag.strip_prefix("-fexec-sql=") {
        *accum.sql_backend = coblang_pp::exec_block::ExecSqlBackend::parse_cli_value(sql_val)?;
    } else if let Some(cics_val) = flag.strip_prefix("-fexec-cics=") {
        *accum.cics_backend = coblang_pp::exec_block::ExecCicsBackend::parse_cli_value(cics_val)?;
    } else if try_apply_wasm_or_codegen_extra_flag(flag, parsed, accum.dialect_cfg)? {
        // Handled by WASM/codegen/linker emission options.
    } else {
        apply_extra_dialect_flag(accum.dialect_cfg, flag, cwd)?;
    }
    Ok(true)
}

/// Validates and applies codegen, LTO, and WebAssembly CLI flags in `apply_single_extra_flag`.
///
/// # Arguments
///
/// * `flag` - Normalized extra CLI flag token.
/// * `parsed` - Full [`ParsedDriverInvocation`].
/// * `cfg` - Mutable [`DialectConfig`] updated when `--target=` is present.
///
/// # Errors
///
/// Propagates validation errors from `-mwasm-profile=`, `--wasm-stack-size=`, or `--wasm-*-memory=`.
fn try_apply_wasm_or_codegen_extra_flag(
    flag: &str,
    parsed: &ParsedDriverInvocation,
    cfg: &mut DialectConfig,
) -> Result<bool> {
    if let Some(triple) = flag.strip_prefix("--target=") {
        cfg.apply_target_triple(triple.trim());
        return Ok(true);
    }
    if let Some(raw_prof) = flag.strip_prefix("-mwasm-profile=") {
        let _ignored = WasmFeatureProfile::parse_cli_value(raw_prof)?;
        return Ok(true);
    }
    if flag.starts_with("--wasm-stack-size=") {
        let _ignored = parsed.resolve_wasm_stack_reserve()?;
        return Ok(true);
    }
    if flag.starts_with("--wasm-initial-memory=") || flag.starts_with("--wasm-max-memory=") {
        let is_mem64 = parsed
            .target_triple_override()
            .and_then(|t| WasmTargetTripleKind::parse_triple(t).ok())
            .is_some_and(WasmTargetTripleKind::is_memory64);
        let _ignored = parsed.resolve_wasm_memory_pages(is_mem64)?;
        return Ok(true);
    }
    if flag.starts_with("-fsanitize=") || flag.starts_with("-fno-sanitize=") {
        let _ignored = parsed.resolve_sanitizers()?;
        return Ok(true);
    }
    Ok(matches!(
        flag,
        "-flto"
            | "-flto=thin"
            | "-flto=full"
            | "-fno-lto"
            | "-fwasm-opt"
            | "-fno-wasm-opt"
            | "-fwasm-preinit"
            | "-fno-wasm-preinit"
            | "--wasm-component"
            | "-fno-wasm-component"
            | "--emit-wit"
            | "--emit-js-glue"
            | "-gdwarf"
            | "-gdwarf-4"
            | "-gdwarf-5"
            | "-gcodeview"
            | "-pthread"
    ) || flag.starts_with("-march=")
        || flag.starts_with("-mcpu=")
        || flag.starts_with("-fuse-ld=")
        || flag.starts_with("--sysroot=")
        || flag.starts_with("--wasm-sysroot=")
        || flag.starts_with("--wasm-ld=")
        || flag.starts_with("--emit-wit=")
        || flag.starts_with("--emit-js-glue=")
        || WasmFeatureSet::empty().apply_cli_toggle(flag))
}

/// Updates `ec-size-*` entries in `cfg.feature_rules` for CLI `-fec=<spec>` and `-fno-ec=<spec>`.
///
/// # Arguments
///
/// * `cfg` - Mutable [`coblang_diag::DialectConfig`].
/// * `raw_spec` - Exception selector stem (`all`, `size`, `size-overflow`, `size-truncation`, `size-zero-divide`, `size-exponentiation`).
/// * `disp` - Target [`coblang_diag::FeatureDisposition`] (`Ok` for `-fec=`, `Ignore` for `-fno-ec=`).
fn apply_ec_size_cli_rules(
    cfg: &mut DialectConfig,
    raw_spec: &str,
    disp: coblang_diag::FeatureDisposition,
) {
    let lower = raw_spec.trim().to_ascii_lowercase();
    let norm = lower.strip_prefix("ec-").unwrap_or(&lower);
    match norm {
        "all" => {
            for k in [
                coblang_diag::FeatureRuleKey::EcSizeOverflow,
                coblang_diag::FeatureRuleKey::EcSizeTruncation,
                coblang_diag::FeatureRuleKey::EcSizeZeroDivide,
                coblang_diag::FeatureRuleKey::EcSizeExponentiation,
                coblang_diag::FeatureRuleKey::EcDataIncompatible,
            ] {
                let _ignored = cfg.feature_rules.insert(k, disp);
            }
        }
        "size" => {
            for k in [
                coblang_diag::FeatureRuleKey::EcSizeOverflow,
                coblang_diag::FeatureRuleKey::EcSizeTruncation,
                coblang_diag::FeatureRuleKey::EcSizeZeroDivide,
                coblang_diag::FeatureRuleKey::EcSizeExponentiation,
            ] {
                let _ignored = cfg.feature_rules.insert(k, disp);
            }
        }
        "data" | "data-incompatible" => {
            let _ignored = cfg
                .feature_rules
                .insert(coblang_diag::FeatureRuleKey::EcDataIncompatible, disp);
        }
        "size-overflow" => {
            let _ignored = cfg
                .feature_rules
                .insert(coblang_diag::FeatureRuleKey::EcSizeOverflow, disp);
        }
        "size-truncation" => {
            let _ignored = cfg
                .feature_rules
                .insert(coblang_diag::FeatureRuleKey::EcSizeTruncation, disp);
        }
        "size-zero-divide" => {
            let _ignored = cfg
                .feature_rules
                .insert(coblang_diag::FeatureRuleKey::EcSizeZeroDivide, disp);
        }
        "size-exponentiation" => {
            let _ignored = cfg
                .feature_rules
                .insert(coblang_diag::FeatureRuleKey::EcSizeExponentiation, disp);
        }
        _ => {}
    }
}

/// Returns `"cobc"` when running under `GnuCOBOL` flavor/dialect, otherwise `label`.
///
/// # Arguments
///
/// * `parsed` - Parsed CLI invocation.
/// * `label` - Fallback driver binary label.
#[must_use]
fn effective_cli_label<'a>(parsed: &ParsedDriverInvocation, label: &'a str) -> &'a str {
    if parsed.flavor == DriverFlavor::Cobc || parsed.dialect == coblang_common::Dialect::Gnu {
        "cobc"
    } else {
        label
    }
}

/// Applies `-t=`, `-T=`, `--tlines=`, `-ftsymbols`, `-fno-theader`, and `-fno-tmessages` switches.
///
/// # Arguments
///
/// * `flag` - Raw CLI flag.
/// * `parsed` - Parsed invocation.
/// * `label` - Driver binary label.
/// * `listing_opts` - Mutable listing options.
/// * `listing_path` - Mutable listing output path.
/// * `stderr` - Diagnostic error writer.
fn apply_listing_flag(
    flag: &str,
    parsed: &ParsedDriverInvocation,
    label: &str,
    listing_opts: &mut ListingOptions,
    listing_path: &mut Option<PathBuf>,
    stderr: &mut dyn Write,
) -> bool {
    if let Some(p) = flag.strip_prefix("-t=") {
        listing_opts.width = ListingWidth::Narrow80;
        *listing_path = Some(PathBuf::from(p));
        true
    } else if let Some(p) = flag.strip_prefix("-T=") {
        listing_opts.width = ListingWidth::Wide120;
        *listing_path = Some(PathBuf::from(p));
        true
    } else if let Some(n_str) = flag
        .strip_prefix("--tlines=")
        .or_else(|| flag.strip_prefix("-tlines="))
        && let Ok(n) = n_str.parse::<u32>()
    {
        if (1..20).contains(&n) {
            let cli_lbl = effective_cli_label(parsed, label);
            let _ignored = write!(
                stderr,
                "{cli_lbl}: warning: {n} lines per listing page specified, using 20{LF}"
            );
            listing_opts.lines_per_page = 20;
        } else {
            listing_opts.lines_per_page = n;
        }
        true
    } else if flag == "-ftsymbols" {
        listing_opts.symbols = ListingSymbols::IncludeSymbols;
        true
    } else if matches!(flag, "-fno-theader" | "-fno-theaders") {
        listing_opts.header = HeaderVisibility::HideHeader;
        true
    } else if matches!(flag, "-fno-tmessage" | "-fno-tmessages") {
        listing_opts.messages = MessageVisibility::HideMessages;
        true
    } else {
        false
    }
}

/// Verifies that every `--copy=<book>` pre-copybook resolves on disk, emitting a fatal error if missing.
///
/// # Arguments
///
/// * `dialect_cfg` - Active [`DialectConfig`].
/// * `parsed` - Parsed CLI invocation.
/// * `env_vars` - Process environment pairs.
/// * `cwd` - Working directory.
/// * `label` - Driver binary label.
/// * `stderr` - Diagnostic error writer.
fn probe_pre_copybooks(
    dialect_cfg: &DialectConfig,
    parsed: &ParsedDriverInvocation,
    env_vars: &[(String, String)],
    cwd: &Path,
    label: &str,
    stderr: &mut dyn Write,
) -> bool {
    if dialect_cfg.pre_copybooks.is_empty() {
        return true;
    }
    let probe_resolver = build_fs_resolver(parsed, env_vars, cwd);
    let cli_lbl = effective_cli_label(parsed, label);
    for book in &dialect_cfg.pre_copybooks {
        if coblang_pp::CopybookResolver::resolve_copybook(&probe_resolver, book, None, cwd).is_err()
        {
            let _ignored = write!(
                stderr,
                "{cli_lbl}: error: fatal error: could not find --copy argument {book}{LF}"
            );
            return false;
        }
    }
    true
}

/// Applies remaining `-f*` dialect configuration switches to `dialect_cfg`.
///
/// # Arguments
///
/// * `dialect_cfg` - Mutable [`DialectConfig`] updated in place.
/// * `flag` - Raw command-line flag string.
/// * `cwd` - Working directory used to check custom `.words` files.
///
/// # Errors
///
/// Returns [`CoblangError`] on invalid `-f*` configuration values or unsupported `-fmemory-check`.
fn apply_extra_dialect_flag(dialect_cfg: &mut DialectConfig, flag: &str, cwd: &Path) -> Result<()> {
    if flag == "-fnotrunc" || flag == "-fno-trunc" {
        let _ignored = dialect_cfg.apply_conf_key_value("binary-truncate", "no", "<cli>", 1);
        let _ignored = dialect_cfg.apply_conf_key_value("pretty-display", "no", "<cli>", 1);
    } else if flag == "-fno-binary-truncate" {
        let _ignored = dialect_cfg.apply_conf_key_value("binary-truncate", "no", "<cli>", 1);
    } else if flag == "-fbinary-truncate" {
        let _ignored = dialect_cfg.apply_conf_key_value("binary-truncate", "yes", "<cli>", 1);
    } else if flag == "-fmemory-check"
        || (flag.starts_with("-fmemory-check=") && flag != "-fmemory-check=none")
    {
        dialect_cfg.memory_check_policy = if flag == "-fmemory-check=pointer" {
            coblang_diag::MemoryCheckPolicy::PointerOnly
        } else {
            coblang_diag::MemoryCheckPolicy::AllStorage
        };
    } else if flag == "-fno-memory-check" || flag == "-fmemory-check=none" {
        dialect_cfg.memory_check_policy = coblang_diag::MemoryCheckPolicy::Disabled;
    } else if flag == "-fdump"
        || flag.starts_with("-fdump=")
        || flag == "-fno-dump"
        || flag.starts_with("-fno-dump=")
    {
        apply_fdump_cli_flag(dialect_cfg, flag);
    } else if flag.starts_with("-fmax-errors=") {
        // Accepted diagnostic limit switch.
    } else if let Some(tw_val) = flag.strip_prefix("-ftab-width=") {
        dialect_cfg.apply_conf_key_value("tab-width", tw_val.trim(), "<cli>", 1)?;
    } else if let Some(fmt_val) = flag
        .strip_prefix("-fformat=")
        .or_else(|| flag.strip_prefix("-fsource-format="))
    {
        dialect_cfg.apply_conf_key_value("source-format", fmt_val.trim(), "<cli>", 1)?;
    } else if let Some(tc_val) = flag.strip_prefix("-ftext-column=") {
        dialect_cfg.apply_conf_key_value("text-column", tc_val.trim(), "<cli>", 1)?;
    } else if flag == "-fareacheck" {
        let _ignored = dialect_cfg.apply_conf_key_value("areacheck", "yes", "<cli>", 1);
    } else if flag == "-fno-areacheck" {
        let _ignored = dialect_cfg.apply_conf_key_value("areacheck", "no", "<cli>", 1);
    } else if let Some(ssr_val) = flag.strip_prefix("-fscreen-section-rules=") {
        dialect_cfg.apply_conf_key_value("screen-section-rules", ssr_val.trim(), "<cli>", 1)?;
    } else if let Some(ade_val) = flag.strip_prefix("-faccept-display-extensions=") {
        dialect_cfg.apply_conf_key_value(
            "accept-display-extensions",
            ade_val.trim(),
            "<cli>",
            1,
        )?;
    } else if let Some(aed_val) = flag.strip_prefix("-fassign-ext-dyn=") {
        dialect_cfg.apply_conf_key_value("assign-ext-dyn", aed_val.trim(), "<cli>", 1)?;
    } else if let Some(reg_val) = flag.strip_prefix("-fregister=") {
        dialect_cfg.apply_register_cli_flag(reg_val);
    } else if let Some(sign_val) = flag.strip_prefix("-fsign=") {
        dialect_cfg.apply_conf_key_value("display-sign", sign_val.trim(), "<cli>", 1)?;
    } else if let Some(bo_val) = flag.strip_prefix("-fbinary-byteorder=") {
        dialect_cfg.apply_conf_key_value("binary-byteorder", bo_val.trim(), "<cli>", 1)?;
    } else if let Some(bs_val) = flag.strip_prefix("-fbinary-size=") {
        dialect_cfg.apply_conf_key_value("binary-size", bs_val.trim(), "<cli>", 1)?;
    } else if flag == "-fpretty-display" {
        let _ignored = dialect_cfg.apply_conf_key_value("pretty-display", "yes", "<cli>", 1);
    } else if flag == "-fno-pretty-display" {
        let _ignored = dialect_cfg.apply_conf_key_value("pretty-display", "no", "<cli>", 1);
    } else if flag == "-fconstant-folding" {
        let _ignored = dialect_cfg.apply_conf_key_value("constant-folding", "yes", "<cli>", 1);
    } else if flag == "-fno-constant-folding" {
        let _ignored = dialect_cfg.apply_conf_key_value("constant-folding", "no", "<cli>", 1);
    } else if let Some(db_val) = flag.strip_prefix("-fdefaultbyte=") {
        dialect_cfg.apply_conf_key_value("defaultbyte", db_val.trim(), "<cli>", 1)?;
    } else if let Some(dpc_val) = flag.strip_prefix("-fdpc-in-data=") {
        dialect_cfg.apply_conf_key_value("dpc-in-data", dpc_val.trim(), "<cli>", 1)?;
    } else if let Some(nr_val) = flag.strip_prefix("-fnot-reserved=") {
        for word in nr_val.split(',') {
            let _ignored =
                dialect_cfg.apply_conf_key_value("not-reserved", word.trim(), "<cli>", 1);
        }
    } else if let Some(r_val) = flag.strip_prefix("-freserved=") {
        for word in r_val.split(',') {
            let _ignored = dialect_cfg.apply_conf_key_value("reserved", word.trim(), "<cli>", 1);
        }
    } else if flag == "-fxml-parse-xmlss" {
        let _ignored = dialect_cfg.apply_conf_key_value("xml-parse-xmlss", "yes", "<cli>", 1);
    } else if flag == "-fno-xml-parse-xmlss" {
        let _ignored = dialect_cfg.apply_conf_key_value("xml-parse-xmlss", "no", "<cli>", 1);
    } else if let Some(in_cp) = flag.strip_prefix("-finput-charset=") {
        dialect_cfg.input_codepage = coblang_diag::resolve_codepage_or_err(in_cp.trim())?;
    } else if let Some(nat_cp) = flag.strip_prefix("-fexec-national-charset=") {
        dialect_cfg.exec_national_codepage = coblang_diag::resolve_codepage_or_err(nat_cp.trim())?;
    } else if let Some(intr_spec) = flag.strip_prefix("-fintrinsics=") {
        dialect_cfg.apply_intrinsics_cli_flag(intr_spec);
    } else if let Some(not_intr_spec) = flag.strip_prefix("-fnot-intrinsic=") {
        dialect_cfg.apply_not_intrinsic_cli_flag(not_intr_spec);
    } else if let Some(rest) = flag.strip_prefix("-f") {
        apply_generic_f_flag(dialect_cfg, rest, cwd)?;
    }
    Ok(())
}

/// Applies `-fdump`, `-fdump=<scopes>`, `-fno-dump`, and `-fno-dump=<scopes>` CLI switches.
///
/// # Arguments
///
/// * `dialect_cfg` - Mutable [`DialectConfig`] updated in place.
/// * `flag` - Raw CLI `-fdump*` / `-fno-dump*` switch.
fn apply_fdump_cli_flag(dialect_cfg: &mut DialectConfig, flag: &str) {
    let lower = flag.to_ascii_lowercase();
    if lower == "-fdump" || lower == "-fdump=all" {
        dialect_cfg.dump_divisions_mask.enable_all();
    } else if lower == "-fno-dump" || lower == "-fdump=none" || lower == "-fno-dump=all" {
        dialect_cfg.dump_divisions_mask.clear_all();
    } else if let Some(csv) = lower.strip_prefix("-fdump=") {
        for tok in csv.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            if tok == "all" {
                dialect_cfg.dump_divisions_mask.enable_all();
            } else if let Some(scope) = coblang_diag::DumpDivisionScope::from_token(tok) {
                dialect_cfg.dump_divisions_mask.enable_scope(scope);
            }
        }
    } else {
        let csv = lower.strip_prefix("-fno-dump=").unwrap_or("");
        for tok in csv.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            if let Some(scope) = coblang_diag::DumpDivisionScope::from_token(tok) {
                dialect_cfg.dump_divisions_mask.disable_scope(scope);
            }
        }
    }
}

/// Applies generic `-f<key>=<val>`, `-fno-<key>`, and `-f<key>` switches after dedicated handlers.
///
/// # Arguments
///
/// * `dialect_cfg` - Mutable [`DialectConfig`] updated in place.
/// * `rest` - Suffix of the flag following `-f`.
/// * `cwd` - Working directory used to check custom `.words` files.
///
/// # Errors
///
/// Propagates [`CoblangError`] on invalid `-f<key>=<val>` values or unrecognized `-f` options.
fn apply_generic_f_flag(dialect_cfg: &mut DialectConfig, rest: &str, cwd: &Path) -> Result<()> {
    if let Some((k, v)) = rest.split_once('=') {
        let kt = k.trim();
        let vt = v.trim();
        if kt == "callfh" && !vt.is_empty() {
            dialect_cfg
                .driver_flags
                .set(coblang_diag::DriverDialectFlag::HasCallfh, true);
        }
        if validate_cli_f_key_value(kt, vt, cwd)? {
            return Ok(());
        }
        if !matches!(
            kt,
            "ttitle"
                | "serial-variable"
                | "callfh"
                | "initcall"
                | "indicator-column"
                | "source-location"
                | "stack-check"
        ) && !kt.starts_with("diagnostics-")
            && !kt.starts_with("fixed-line-length")
        {
            dialect_cfg.apply_conf_key_value(kt, vt, "<cli>", 1)?;
        }
        return Ok(());
    }
    if rest == "comment-paragraphs" || rest == "author-paragraph" {
        return dialect_cfg.apply_conf_key_value(rest, "ok", "<cli>", 1);
    }
    let (raw_key, bool_val) = rest
        .strip_prefix("no-")
        .map_or_else(|| (rest.trim(), "yes"), |no_k| (no_k.trim(), "no"));
    let candidate_key = if raw_key == "relax-syntax-check" {
        "relax-syntax-checks"
    } else {
        raw_key
    };
    if is_known_driver_bool_f_switch(candidate_key) {
        if candidate_key == "remove-unreachable" {
            dialect_cfg.dead_code_policy = if bool_val == "no" {
                coblang_diag::DeadCodePolicy::RetainUnreachable
            } else {
                coblang_diag::DeadCodePolicy::RemoveUnreachable
            };
        }
        if candidate_key == "fast-compare" {
            dialect_cfg.fast_compare_policy = if bool_val == "no" {
                coblang_diag::FastComparePolicy::Disabled
            } else {
                coblang_diag::FastComparePolicy::Enabled
            };
        }
        if dialect_cfg
            .apply_conf_key_value(candidate_key, bool_val, "<cli>", 1)
            .is_err()
            && let Some(fkey) = coblang_diag::FeatureRuleKey::from_tag(candidate_key)
        {
            if bool_val == "yes" {
                let _ignored = dialect_cfg
                    .feature_rules
                    .insert(fkey, coblang_diag::FeatureDisposition::Ok);
            } else {
                let _ignored = dialect_cfg.feature_rules.remove(&fkey);
            }
        }
        return Ok(());
    }
    if !is_known_compiler_conf_key(candidate_key) {
        return Err(CoblangError::InvalidCli {
            message: format!("unrecognized option '-f{rest}'"),
        });
    }
    dialect_cfg
        .apply_conf_key_value(candidate_key, bool_val, "<cli>", 1)
        .map_err(|_err| CoblangError::InvalidCli {
            message: format!("unrecognized option '-f{rest}'"),
        })
}

/// Validates `-freserved-words=<val>` and `-fstandard-define=<val>` CLI constraints, returning
/// `Ok(true)` when `<val>` is a custom `.words` file that should bypass preset lookup.
///
/// # Arguments
///
/// * `key` - Trimmed configuration key.
/// * `val` - Trimmed configuration value.
/// * `cwd` - Working directory used to probe `.words` files.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `val` is out of range or names a missing `.words` list.
fn validate_cli_f_key_value(key: &str, val: &str, cwd: &Path) -> Result<bool> {
    if key == "standard-define" {
        let ok = val.parse::<u8>().is_ok_and(|n| n <= 9);
        if !ok {
            return Err(CoblangError::InvalidCli {
                message: format!(
                    "configuration error:{LF}-fstandard-define={val}: invalid value '{val}' for configuration tag 'standard-define';{LF}{TAB}maximum value: 9"
                ),
            });
        }
    } else if key == "reserved-words" {
        let low = val.to_ascii_lowercase();
        let known_preset = matches!(
            low.as_str(),
            "default"
                | "cobol85"
                | "cobol2002"
                | "cobol2014"
                | "ibm"
                | "mf"
                | "bs2000"
                | "acu"
                | "xopen"
                | "rm"
                | "mvs"
                | "strict"
                | "gc-strict"
                | "none"
                | "off"
        );
        if !known_preset {
            if !cwd.join(val).is_file() && !cwd.join(format!("{val}.words")).is_file() {
                return Err(CoblangError::InvalidCli {
                    message: format!(
                        "configuration error:{LF}-freserved-words={val}: Could not access word list for '{val}'{LF}{val}.words: No such file or directory"
                    ),
                });
            }
            return Ok(true);
        }
    }
    Ok(false)
}

/// Checks whether `-f[no-]<name>` is a valid driver/codegen boolean switch outside `.conf` keys.
///
/// # Arguments
///
/// * `name` - Switch suffix stripped of `-f` and optional `no-`.
#[must_use]
fn is_known_driver_bool_f_switch(name: &str) -> bool {
    matches!(
        name,
        "static-call"
            | "dynamic-call"
            | "gen-c-line-directives"
            | "gen-c-labels"
            | "gen-c-decl-static-call"
            | "tsymbols"
            | "ttimestamp"
            | "theader"
            | "theaders"
            | "tmessages"
            | "tsource"
            | "tcmd"
            | "fast-compare"
            | "ref-mod-group-bounds"
            | "section-exit-check"
            | "implicit-goback-check"
            | "mf-files"
            | "sql"
            | "remove-unreachable"
            | "ibmcomp"
            | "lto"
            | "diagnostics-plain-output"
            | "diagnostics-show-caret"
            | "diagnostics-show-line-numbers"
            | "diagnostics-show-option"
            | "diagnostics-absolute-paths"
            | "exceptions-check"
            | "cobol-exceptions"
            | "stack-check"
            | "source-location"
            | "trace"
            | "traceall"
            | "syntax-only"
            | "debugging-line"
            | "odoslide"
            | "notrunc"
            | "binary-truncate"
            | "pretty-display"
            | "constant-folding"
            | "xml-parse-xmlss"
            | "areacheck"
            | "relax-syntax-checks"
            | "complex-odo"
            | "implicit-init"
            | "correct-numeric"
            | "sign-ebcdic"
            | "sign-ascii"
            | "internal-ebcdic"
            | "copybook-deps"
            | "prof"
            | "fold-copy-lower"
            | "fold-copy-upper"
            | "fold-call-lower"
            | "fold-call-upper"
            | "recursive-check"
            | "optional-file"
            | "write-after"
            | "mfcomment"
            | "acucomment"
            | "single-quote"
    )
}

/// Applies `parsed.encoding` (`-finternal-ebcdic` / `-fexec-charset=...`) to `dialect_cfg`.
///
/// # Arguments
///
/// * `dialect_cfg` - Mutable [`DialectConfig`].
/// * `encoding` - Requested [`TextEncoding`].
///
/// # Errors
///
/// Returns [`CoblangError::UnsupportedCodepage`] on unrecognized charset aliases or CCSIDs.
fn apply_invocation_encoding(
    dialect_cfg: &mut DialectConfig,
    encoding: &TextEncoding,
) -> Result<()> {
    match encoding {
        TextEncoding::Ascii => Ok(()),
        TextEncoding::Ebcdic => {
            dialect_cfg.exec_codepage = coblang_common::CodepageId::Ibm1140;
            let _ignored = dialect_cfg.apply_conf_key_value("internal-ebcdic", "yes", "<cli>", 1);
            Ok(())
        }
        TextEncoding::Codepage(cp) => {
            let trimmed = cp.trim();
            let cp_id = coblang_diag::resolve_codepage_or_err(trimmed)?;
            dialect_cfg.exec_codepage = cp_id;
            if cp_id.is_ebcdic() {
                let _ignored =
                    dialect_cfg.apply_conf_key_value("internal-ebcdic", "yes", "<cli>", 1);
                let low = trimmed.to_ascii_lowercase();
                dialect_cfg.ebcdic_tables =
                    coblang_diag::EbcdicTranslationTables::from_builtin_name(&low)
                        .unwrap_or(dialect_cfg.ebcdic_tables);
            }
            Ok(())
        }
    }
}

/// Resolves `-febcdic-table=<spec>` from built-in presets or a `.ttbl` file in `cwd`.
///
/// Emits `libcob:` and `<label>: error: invalid parameter: -febcdic-table` diagnostics on failure.
///
/// # Arguments
///
/// * `dialect_cfg` - Mutable [`DialectConfig`].
/// * `spec` - Table preset name or `.ttbl` path.
/// * `cwd` - Working directory.
/// * `label` - Driver binary label.
/// * `stderr` - Error stream.
fn apply_ebcdic_table_cli_flag(
    dialect_cfg: &mut DialectConfig,
    spec: &str,
    cwd: &Path,
    label: &str,
    stderr: &mut dyn Write,
) -> bool {
    if let Some(builtin) = coblang_diag::EbcdicTranslationTables::from_builtin_name(spec) {
        dialect_cfg.ebcdic_tables = builtin;
        return true;
    }
    let direct = cwd.join(spec);
    let with_ext = cwd.join(format!("{spec}.ttbl"));
    let path_to_read = if direct.is_file() {
        Some(direct)
    } else if with_ext.is_file() {
        Some(with_ext)
    } else {
        None
    };
    let Some(path) = path_to_read else {
        let _ignored = write!(
            stderr,
            "libcob: error: can't open translation table '{spec}'{LF}"
        );
        let _ignored = write!(
            stderr,
            "{label}: error: invalid parameter: -febcdic-table{LF}"
        );
        return false;
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        let _ignored = write!(
            stderr,
            "libcob: error: can't open translation table '{spec}'{LF}"
        );
        let _ignored = write!(
            stderr,
            "{label}: error: invalid parameter: -febcdic-table{LF}"
        );
        return false;
    };
    match coblang_diag::EbcdicTranslationTables::parse_ttbl_text(&text, spec) {
        Ok(tbl) => {
            dialect_cfg.ebcdic_tables = tbl;
            true
        }
        Err(lines) => {
            for ln in lines {
                let _ignored = write!(stderr, "{ln}{LF}");
            }
            let _ignored = write!(
                stderr,
                "{label}: error: invalid parameter: -febcdic-table{LF}"
            );
            false
        }
    }
}

/// Applies a `-conf=<path_or_builtin>` option onto `dialect_cfg`.
///
/// Loads a `-conf=<file>` configuration file or built-in dialect preset into `dialect_cfg`.
///
/// # Arguments
///
/// * `dialect_cfg` - Mutable dialect configuration.
/// * `conf_rel` - Relative path or built-in `.conf` name.
/// * `cwd` - Working directory.
/// * `config_dir` - Optional `COB_CONFIG_DIR` fallback directory.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if the configuration file is malformed.
fn apply_conf_flag(
    dialect_cfg: &mut DialectConfig,
    conf_rel: &str,
    cwd: &Path,
    config_dir: Option<&Path>,
) -> Result<()> {
    let cwd_conf = cwd.join(conf_rel);
    let resolved = if cwd_conf.is_file() {
        Some(cwd_conf)
    } else {
        config_dir.map(|d| d.join(conf_rel)).filter(|p| p.is_file())
    };
    let Some(full_conf) = resolved else {
        let builtin =
            DialectConfig::builtin_from_conf_filename(conf_rel).unwrap_or(dialect_cfg.base_dialect);
        let saved_driver_flags = dialect_cfg.driver_flags;
        *dialect_cfg = DialectConfig::for_dialect(builtin);
        dialect_cfg.driver_flags = saved_driver_flags;
        return Ok(());
    };
    let conf_dir = full_conf.parent().unwrap_or(cwd).to_path_buf();
    std::fs::read_to_string(&full_conf)
        .map_err(CoblangError::from)
        .and_then(|conf_text| {
            dialect_cfg.load_conf_text(&conf_text, conf_rel, &mut |inc| {
                let inc_path = conf_dir.join(inc);
                if inc_path.is_file() {
                    return std::fs::read_to_string(inc_path).map_err(CoblangError::from);
                }
                if let Some(cfg_d) = config_dir {
                    let alt = cfg_d.join(inc);
                    if alt.is_file() {
                        return std::fs::read_to_string(alt).map_err(CoblangError::from);
                    }
                }
                Ok(String::new())
            })
        })
}

/// Parses `-DNAME` or `-DNAME=VALUE` into `(String, CdfValue)`.
///
/// # Arguments
///
/// * `raw` - Slice immediately following `-D`.
#[must_use]
fn parse_cli_define(raw: &str) -> (String, CdfValue) {
    let Some((name, val_str)) = raw.split_once('=') else {
        return (String::from(raw), CdfValue::DefinedUnit);
    };
    let val = val_str
        .parse::<i128>()
        .map_or_else(|_| CdfValue::Text(String::from(val_str)), CdfValue::Integer);
    (String::from(name), val)
}

/// Maximum bytes read from a single COBOL source input (`16 MiB`).
const MAX_DRIVER_SOURCE_BYTES: u32 = 16 * 1024 * 1024;

/// Maximum files tracked in a single driver [`SourceMap`] (`512`).
const MAX_DRIVER_FILES: u32 = 512;

/// Maximum preprocessor expansion frames tracked in a single driver [`SourceMap`] (`4_096`).
const MAX_DRIVER_EXPANSIONS: u32 = 4_096;

/// Maximum distinct symbols interned per compilation invocation (`250_000`).
const MAX_DRIVER_SYMBOLS: u32 = 250_000;

/// Reads up to `max_bytes` from `path` without allocating unbounded buffers on oversized files.
///
/// # Arguments
///
/// * `path` - Filesystem path to open and read.
/// * `max_bytes` - Maximum allowed byte size.
///
/// # Errors
///
/// Returns [`CoblangError::Io`] on filesystem failure or [`CoblangError::InvalidDomainValue`] if
/// the file exceeds `max_bytes`.
pub fn read_bounded_source_bytes(path: &Path, max_bytes: u32) -> Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let limit = u64::from(max_bytes).saturating_add(1);
    let mut buf = Vec::new();
    let _ignored = file.take(limit).read_to_end(&mut buf)?;
    if buf.len() > max_bytes as usize {
        return Err(CoblangError::InvalidDomainValue {
            domain_type: "SourceFile",
            value: buf.len().to_string(),
            reason: format!("source file exceeds byte limit {max_bytes}"),
        });
    }
    Ok(buf)
}

/// Decodes `raw_bytes` into UTF-8 using `input_cp` (`-finput-charset=`), substituting `'?'` for unmapped bytes.
///
/// # Arguments
///
/// * `raw_bytes` - Raw source file or stdin bytes.
/// * `input_cp` - Configured input [`coblang_common::CodepageId`].
#[must_use]
fn decode_source_bytes_for_codepage(
    raw_bytes: &[u8],
    input_cp: coblang_common::CodepageId,
) -> String {
    if matches!(
        input_cp,
        coblang_common::CodepageId::Utf8 | coblang_common::CodepageId::Ascii
    ) {
        String::from_utf8_lossy(raw_bytes).into_owned()
    } else {
        let fallback = String::new();
        coblang_diag::decode_codepage_to_utf8(
            input_cp,
            raw_bytes,
            coblang_diag::UnmappedCodepagePolicy::Substitute('?'),
        )
        .unwrap_or(fallback)
    }
}

/// Lowers `EXEC SQL ... END-EXEC` / `EXEC CICS ... END-EXEC` token spans inside `unit` when `-fexec-sql=` or `-fexec-cics=` is active.
///
/// # Arguments
///
/// * `unit` - Mutable preprocessed unit.
/// * `configs` - Resolved driver configs holding SQL/CICS backends.
/// * `source_map` - Mutable [`SourceMap`] recording synthetic expansion provenance.
///
/// # Errors
///
/// Propagates [`CoblangError::ExecPreprocess`] if `EXEC` block translation fails.
fn maybe_lower_unit_exec_blocks(
    unit: &mut coblang_pp::PreprocessedUnit,
    configs: &ResolvedDriverConfigs,
    source_map: &mut SourceMap,
) -> Result<()> {
    let exec_cfg = coblang_pp::exec_block::ExecPreprocessConfig {
        sql_backend: &configs.sql_backend,
        cics_backend: &configs.cics_backend,
        external_port: &coblang_pp::exec_block::NoExternalSqlPreprocessor,
    };
    unit.tokens =
        coblang_pp::exec_block::lower_exec_blocks_in_tokens(&unit.tokens, &exec_cfg, source_map)?;
    Ok(())
}

/// Loads COBOL source text from `input` (supporting `-` stdin, `-finput-charset=`, `.i` `#line` stripping, and `-C` `.c` units).
///
/// # Arguments
///
/// * `input` - Input path or `"-"` for standard input.
/// * `cwd` - Working directory.
/// * `stdin_buf` - Buffered `stdin` bytes when `input == "-"`.
/// * `input_cp` - Source input codepage (`-finput-charset=`).
///
/// # Errors
///
/// Propagates file read, byte-bound, or codepage decoding errors.
fn load_cobol_unit_source(
    input: &str,
    cwd: &Path,
    stdin_buf: Option<&[u8]>,
    input_cp: coblang_common::CodepageId,
) -> Result<(String, PathBuf, String)> {
    if input == "-" {
        let bytes = stdin_buf.unwrap_or(&[]);
        let text = decode_source_bytes_for_codepage(bytes, input_cp);
        return Ok((String::from("<stdin>"), cwd.to_path_buf(), text));
    }
    let full_in = if Path::new(input).is_absolute() {
        PathBuf::from(input)
    } else {
        cwd.join(input)
    };
    let raw_bytes = read_bounded_source_bytes(&full_in, MAX_DRIVER_SOURCE_BYTES)?;
    let raw_text = decode_source_bytes_for_codepage(&raw_bytes, input_cp);
    let caller_dir = full_in.parent().unwrap_or(cwd).to_path_buf();

    if let Some(embedded) = extract_c_intermediate_cobol(&raw_text) {
        return Ok((String::from(input), caller_dir, embedded));
    }
    if Path::new(input)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("i"))
    {
        let stripped = strip_preprocessed_hash_lines(&raw_text);
        return Ok((String::from(input), caller_dir, stripped));
    }
    Ok((String::from(input), caller_dir, raw_text))
}

/// Strips `#line ...` directives from preprocessed `.i` files while preserving line numbering where possible.
///
/// # Arguments
///
/// * `raw` - Raw `.i` file text.
#[must_use]
fn strip_preprocessed_hash_lines(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for (idx, line) in raw.lines().enumerate() {
        if line.trim_start().starts_with("#line ") || line.trim_start().starts_with("# ") {
            if idx > 0 {
                out.push(LF);
            }
            continue;
        }
        out.push_str(line);
        out.push(LF);
    }
    out
}

/// Extracts embedded COBOL source from an intermediate `.c` file generated by `cobc -C`.
///
/// # Arguments
///
/// * `raw` - Raw `.c` file text.
#[must_use]
fn extract_c_intermediate_cobol(raw: &str) -> Option<String> {
    let rest = raw.strip_prefix(C_INTERMEDIATE_HEADER)?.trim_start();
    let body = rest.strip_prefix("/*\n")?;
    let (hex_cobol, _) = body.split_once("\n*/")?;
    decode_ascii_hex_lines(hex_cobol)
}

/// Encodes `bytes` as lowercase hex lines for lossless embedding inside a C block comment.
///
/// # Arguments
///
/// * `bytes` - Raw source bytes to encode.
#[must_use]
fn encode_ascii_hex_lines(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2 + 16);
    for chunk in bytes.chunks(32) {
        for &b in chunk {
            let _ignored = write!(out, "{b:02x}");
        }
        out.push(LF);
    }
    out
}

/// Decodes hex lines produced by [`encode_ascii_hex_lines`].
///
/// # Arguments
///
/// * `hex_text` - Hex-encoded block text.
#[must_use]
fn decode_ascii_hex_lines(hex_text: &str) -> Option<String> {
    let compact: Vec<u8> = hex_text
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    let mut decoded = Vec::with_capacity(compact.len() / 2);
    for pair in compact.chunks(2) {
        let s = std::str::from_utf8(pair).ok()?;
        let val = u8::from_str_radix(s, 16).ok()?;
        decoded.push(val);
    }
    Some(String::from_utf8_lossy(&decoded).into_owned())
}

/// Executes `-M` preprocess-only Makefile dependency rule generation across `parsed.inputs`.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `dep_spec` - [`DependencyOutputSpec`] (`-M`, `-MF`, `-MT`, `-MQ`, `-MP`, `-MG`).
/// * `configs` - Resolved driver configs.
/// * `env_vars` - Environment variable pairs.
/// * `cwd` - Working directory.
/// * `stdin_buf` - Optional `stdin` bytes.
/// * `streams` - `(stdout, stderr)` output streams.
///
/// # Errors
///
/// Propagates source loading, preprocessing, diagnostic formatting, or dependency file write errors.
fn run_dependency_only_mode(
    parsed: &ParsedDriverInvocation,
    dep_spec: &DependencyOutputSpec,
    configs: &ResolvedDriverConfigs,
    env_vars: &[(String, String)],
    cwd: &Path,
    stdin_buf: Option<&[u8]>,
    streams: (&mut dyn Write, &mut dyn Write),
) -> Result<u8> {
    let (stdout, stderr) = streams;
    let fs_resolver = build_fs_resolver(parsed, env_vars, cwd);
    let mg_resolver = MgFallbackResolver {
        inner: &fs_resolver,
        assume_missing_generated: dep_spec.assume_missing_generated,
    };
    let pp_cfg = PreprocessConfig {
        initial_format: effective_initial_format(parsed),
        dialect_config: &configs.dialect_cfg,
        debug_policy: configs.debug_policy,
        initial_defines: &configs.defines,
        copybook_resolver: &mg_resolver,
    };

    let mut source_map = SourceMap::with_limits(
        MAX_DRIVER_FILES,
        MAX_DRIVER_SOURCE_BYTES,
        MAX_DRIVER_EXPANSIONS,
    );
    let mut sink = DiagnosticSink::new(configs.warning_policy.clone(), 100);
    let mut all_rules = String::new();

    let units_res = parsed.inputs.iter().try_for_each(|input| {
        let (disp_name, caller_dir, src_text) =
            load_cobol_unit_source(input, cwd, stdin_buf, configs.dialect_cfg.input_codepage)?;
        preprocess_source_file_with_env(
            PreprocessSourceInput::new(&disp_name, &caller_dir, &src_text),
            &pp_cfg,
            env_vars,
            PreprocessLimits::default(),
            &mut source_map,
            &mut sink,
        )
        .map(|unit| {
            let copybooks = collect_ordered_copybooks(&source_map, unit.root_file_id.as_u32(), cwd);
            all_rules.push_str(&format_makefile_rule(dep_spec, &disp_name, &copybooks));
        })
    });

    units_res.and_then(|()| {
        let cleaned_out = parsed.output_path.as_deref().map(clean_test_output_arg);
        write_dependency_rules(
            dep_spec,
            cleaned_out.as_deref(),
            parsed.inputs.first().map(String::as_str),
            &all_rules,
            cwd,
            stdout,
        )?;
        render_diagnostics_with_caret(parsed, &source_map, &sink, cwd, None).map(|diag_text| {
            if !diag_text.is_empty() {
                let _ignored = stderr.write_all(diag_text.as_bytes());
            }
            if sink.has_errors() {
                EXIT_INPUT_ERROR
            } else {
                0
            }
        })
    })
}

/// Resolves the optional directory targeted by `-save-temps` / `--save-temps` / `-save-temps=<dir>`.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `cwd` - Working directory.
#[must_use]
fn extract_save_temps_dir(parsed: &ParsedDriverInvocation, cwd: &Path) -> Option<PathBuf> {
    let mut result = None;
    for flag in &parsed.extra_flags {
        if flag == "-save-temps" || flag == "--save-temps" {
            result = Some(cwd.to_path_buf());
        } else if let Some(dir) = flag
            .strip_prefix("-save-temps=")
            .or_else(|| flag.strip_prefix("--save-temps="))
        {
            let trimmed = dir.trim_end_matches(['/', BS]);
            result = Some(if trimmed.is_empty() {
                cwd.to_path_buf()
            } else {
                cwd.join(trimmed)
            });
        }
    }
    result
}

/// Formats C label comments (`ENTRY_<PROG>:`, `SECTION_<SEC>:`, `PARAGRAPH_<PARA>_l_<ID>:`)
/// when `-fgen-c-labels` is requested (`used_binaries/0004`).
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `group` - Parsed [`coblang_syntax::ast::CompilationGroup`].
/// * `interner` - [`SymbolInterner`] resolving AST identifiers.
#[must_use]
fn format_gen_c_labels_comment(
    parsed: &ParsedDriverInvocation,
    group: &coblang_syntax::ast::CompilationGroup,
    interner: &SymbolInterner,
) -> String {
    if !parsed.extra_flags.iter().any(|f| f == "-fgen-c-labels") {
        return String::new();
    }
    let mut out = String::new();
    for unit in &group.units {
        let coblang_syntax::ast::CompilationUnit::Program(prog) = unit else {
            continue;
        };
        let p_name = interner
            .resolve_canonical(prog.identification.program_id.name)
            .unwrap_or("PROG")
            .replace('-', "__");
        let _ignored = write!(out, "/* ENTRY_{p_name}: */{LF}");
        let mut lbl_id = 3_usize;
        for para in &prog.procedure.paragraphs {
            let name = interner
                .resolve_canonical(para.name)
                .unwrap_or("PARA")
                .replace('-', "__");
            let _ignored = write!(out, "/* PARAGRAPH_{name}_l_{lbl_id}: */{LF}");
            lbl_id += 1;
        }
        for (sec_idx, sec) in prog.procedure.sections.iter().enumerate() {
            if sec_idx > 0 {
                lbl_id += 1;
            }
            let s_name = interner
                .resolve_canonical(sec.name)
                .unwrap_or("SEC")
                .replace('-', "__");
            let _ignored = write!(out, "/* SECTION_{s_name}: */{LF}");
            lbl_id += 1;
            for para in &sec.paragraphs {
                let name = interner
                    .resolve_canonical(para.name)
                    .unwrap_or("PARA")
                    .replace('-', "__");
                let _ignored = write!(out, "/* PARAGRAPH_{name}_l_{lbl_id}: */{LF}");
                lbl_id += 1;
            }
        }
    }
    out
}

/// Writes `<dir>/<stem>.{i,c,c.h,c.l.h}` intermediate files when `-save-temps` is enabled.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `cwd` - Working directory.
/// * `disp_name` - Input display filename.
/// * `tokens` - Preprocessed COBOL token stream.
/// * `c_labels` - Optional `-fgen-c-labels` comment block.
/// * `write_c_files` - Whether `.c`, `.c.h`, and `.c.l.h` sidecars should also be emitted.
///
/// # Errors
///
/// Propagates directory creation or sidecar file write errors.
fn emit_save_temps_sidecars(
    parsed: &ParsedDriverInvocation,
    cwd: &Path,
    disp_name: &str,
    tokens: &[coblang_pp::PpToken],
    c_labels: &str,
    write_c_files: bool,
) -> Result<()> {
    let Some(st_dir) = extract_save_temps_dir(parsed, cwd) else {
        return Ok(());
    };
    std::fs::create_dir_all(&st_dir)?;
    let stem = if disp_name == "<stdin>" {
        "a"
    } else {
        Path::new(disp_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("a")
    };
    let emitted_i = emit_preprocessed_source(disp_name, tokens);
    let i_path = st_dir.join(format!("{stem}.i"));
    let in_path = cwd.join(disp_name);
    if i_path != in_path {
        std::fs::write(&i_path, emitted_i.as_bytes())?;
    }
    if write_c_files {
        let expanded_cobol = strip_preprocessed_hash_lines(&emitted_i);
        let hex_payload = encode_ascii_hex_lines(expanded_cobol.as_bytes());
        let c_text = format!(
            "{C_INTERMEDIATE_HEADER}{LF}/*{LF}{hex_payload}*/{LF}/* Source: {disp_name} */{LF}{c_labels}int __coblang_c_intermediate_unit = 0;{LF}"
        );
        let c_path = st_dir.join(format!("{stem}.c"));
        std::fs::write(&c_path, c_text.as_bytes())?;
        std::fs::write(st_dir.join(format!("{stem}.c.h")), b"/* coblang c.h */\n")?;
        let clh_path = st_dir.join(format!("{stem}.c.l.h"));
        std::fs::write(clh_path, b"/* coblang c.l.h */\n")?;
    }
    Ok(())
}

/// Executes `-C` intermediate C representation output (`.c`, `.c.h`, `.c.l.h`).
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `configs` - Resolved driver configs.
/// * `env_vars` - Environment variable pairs.
/// * `cwd` - Working directory.
/// * `stdin_buf` - Optional `stdin` bytes.
/// * `stdout` - Output stream receiving `>>DISPLAY` compile-time messages.
/// * `stderr` - Diagnostic error writer.
///
/// # Errors
///
/// Propagates preprocessing, parsing, diagnostic rendering, or `.c` output write errors.
fn run_emit_c_intermediate_mode(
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

    let mut source_map = SourceMap::with_limits(
        MAX_DRIVER_FILES,
        MAX_DRIVER_SOURCE_BYTES,
        MAX_DRIVER_EXPANSIONS,
    );
    let mut interner = SymbolInterner::with_limit(MAX_DRIVER_SYMBOLS);
    let mut sink = DiagnosticSink::new(configs.warning_policy.clone(), 100);
    let cleaned_out = parsed.output_path.as_deref().map(clean_test_output_arg);

    let units_res = parsed.inputs.iter().try_for_each(|input| {
        let (disp_name, caller_dir, src_text) =
            load_cobol_unit_source(input, cwd, stdin_buf, configs.dialect_cfg.input_codepage)?;
        preprocess_source_file_with_env(
            PreprocessSourceInput::new(&disp_name, &caller_dir, &src_text),
            &pp_cfg,
            env_vars,
            PreprocessLimits::default(),
            &mut source_map,
            &mut sink,
        )
        .and_then(|mut unit| {
            maybe_lower_unit_exec_blocks(&mut unit, configs, &mut source_map)?;
            for msg in &unit.cdf_env.display_messages {
                let _ignored = writeln!(stdout, "{msg}");
            }
            parse_preprocessed_unit(&unit, &configs.dialect_cfg, &mut interner, &mut sink).and_then(
                |group| {
                    let _ignored = lower_compilation_group(
                        &group,
                        &configs.dialect_cfg,
                        &mut interner,
                        &mut sink,
                    );
                    if sink.has_errors() {
                        return Ok(());
                    }
                    let c_labels = format_gen_c_labels_comment(parsed, &group, &interner);
                    emit_save_temps_sidecars(
                        parsed,
                        cwd,
                        &disp_name,
                        &unit.tokens,
                        &c_labels,
                        false,
                    )?;
                    let expanded_cobol = strip_preprocessed_hash_lines(&emit_preprocessed_source(
                        &disp_name,
                        &unit.tokens,
                    ));
                    let hex_payload = encode_ascii_hex_lines(expanded_cobol.as_bytes());
                    let c_text = format!(
                        "{C_INTERMEDIATE_HEADER}{LF}/*{LF}{hex_payload}*/{LF}/* Source: {disp_name} */{LF}{c_labels}int __coblang_c_intermediate_unit = 0;{LF}"
                    );
                    let out_c = resolve_stage_output_path(cwd, input, cleaned_out.as_deref(), "c");
                    ensure_parent_dir(&out_c)?;
                    std::fs::write(&out_c, c_text.as_bytes())?;
                    let hdr_base = out_c.to_string_lossy();
                    std::fs::write(format!("{hdr_base}.h"), b"/* coblang c.h */\n")?;
                    std::fs::write(format!("{hdr_base}.l.h"), b"/* coblang c.l.h */\n")?;
                    Ok(())
                },
            )
        })
    });

    units_res
        .and_then(|()| render_diagnostics_with_caret(parsed, &source_map, &sink, cwd, None))
        .map(|diag_text| {
            if !diag_text.is_empty() {
                let _ignored = stderr.write_all(diag_text.as_bytes());
            }
            if sink.has_errors() {
                EXIT_INPUT_ERROR
            } else {
                0
            }
        })
}

/// Executes `CompilationMode::PreprocessOnly` (`-E`) across all `parsed.inputs`.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `configs` - Resolved dialect, warning, listing, and CDF configurations.
/// * `env_vars` - Environment variable pairs.
/// * `cwd` - Working directory.
/// * `stdin_buf` - Optional `stdin` bytes.
/// * `stdout` - Output stream.
/// * `stderr` - Error stream.
///
/// # Errors
///
/// Propagates source loading, preprocessing, listing/output write, or diagnostic rendering errors.
fn run_preprocess_mode(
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

    let mut source_map = SourceMap::with_limits(
        MAX_DRIVER_FILES,
        MAX_DRIVER_SOURCE_BYTES,
        MAX_DRIVER_EXPANSIONS,
    );
    let mut sink = DiagnosticSink::new(configs.warning_policy.clone(), 100);
    let mut combined_pp = String::new();
    let mut combined_cobc_stdout = String::new();

    let units_res = parsed.inputs.iter().try_for_each(|input| {
        let (disp_name, caller_dir, src_text) =
            load_cobol_unit_source(input, cwd, stdin_buf, configs.dialect_cfg.input_codepage)?;
        preprocess_source_file_with_env(
            PreprocessSourceInput::new(&disp_name, &caller_dir, &src_text),
            &pp_cfg,
            env_vars,
            PreprocessLimits::default(),
            &mut source_map,
            &mut sink,
        )
        .and_then(|mut unit| {
            maybe_lower_unit_exec_blocks(&mut unit, configs, &mut source_map)?;
            for msg in &unit.cdf_env.display_messages {
                let _ignored = writeln!(stdout, "{msg}");
            }
            if let Some(req) = &configs.listing_req {
                let rendered_lst = render_compiler_listing_with_sources(
                    &disp_name,
                    &unit.root_lines,
                    &unit.tokens,
                    Some(&source_map),
                    configs.dialect_cfg.tab_width,
                    &sink,
                    req.options,
                );
                std::fs::write(cwd.join(&req.path), rendered_lst)?;
            }
            let emitted = emit_preprocessed_source(&disp_name, &unit.tokens);
            combined_pp.push_str(&emitted);
            combined_cobc_stdout.push_str(&format_cobc_stdout_preprocess(
                &disp_name, &src_text, &emitted,
            ));
            Ok(())
        })
    });

    units_res
        .and_then(|()| render_diagnostics_with_caret(parsed, &source_map, &sink, cwd, None))
        .and_then(|diag_text| {
            if !diag_text.is_empty() {
                let _ignored = stderr.write_all(diag_text.as_bytes());
            }
            if sink.has_errors() {
                return Ok(EXIT_INPUT_ERROR);
            }
            let cleaned_out = parsed.output_path.as_deref().map(clean_test_output_arg);
            match cleaned_out.as_deref() {
                None | Some("-") => {
                    let text = if parsed.flavor == DriverFlavor::Cobc {
                        &combined_cobc_stdout
                    } else {
                        &combined_pp
                    };
                    stdout.write_all(text.as_bytes())?;
                }
                Some(out_arg) => {
                    let target =
                        resolve_preprocess_output_path(cwd, out_arg, parsed.inputs.first());
                    std::fs::write(&target, combined_pp.as_bytes())?;
                }
            }
            Ok(0)
        })
}

/// Formats `cobc -E` stdout output preserving leading empty source lines and collapsing Area A/B indent to a single space.
///
/// # Arguments
///
/// * `disp_name` - Display source filename for `#line 1 "..."`.
/// * `raw_src` - Original input source text.
/// * `emitted_pp` - Output of [`emit_preprocessed_source`].
#[must_use]
fn format_cobc_stdout_preprocess(disp_name: &str, raw_src: &str, emitted_pp: &str) -> String {
    let mut out = format!("#line 1 \"{disp_name}\"{LF}");
    for raw_ln in raw_src.lines() {
        if raw_ln.trim().is_empty() {
            out.push(LF);
        } else {
            break;
        }
    }
    for line in emitted_pp.lines().skip(1) {
        if line.starts_with(' ') {
            out.push(' ');
        }
        out.push_str(line.trim());
        out.push(LF);
    }
    out
}

/// Mutable accumulators shared across single-unit `-fsyntax-only` analysis.
struct SyntaxOnlyAccum<'a> {
    /// Active preprocessor configuration.
    pp_cfg: &'a PreprocessConfig<'a>,
    /// Shared [`SourceMap`] across input units.
    source_map: &'a mut SourceMap,
    /// Shared [`SymbolInterner`] across input units.
    interner: &'a mut SymbolInterner,
    /// Shared [`DiagnosticSink`] across input units.
    sink: &'a mut DiagnosticSink,
    /// Optional `(file_path, eof_line)` recorded for an empty/comment-only input.
    empty_eof: &'a mut Option<(String, u32)>,
}

/// Ambient environment variables, working directory, and optional `stdin` bytes for `-fsyntax-only`.
#[derive(Debug, Clone, Copy)]
struct SyntaxOnlyEnv<'a> {
    /// Ambient `(KEY, VALUE)` environment overrides.
    env_vars: &'a [(String, String)],
    /// Working directory.
    cwd: &'a Path,
    /// Optional `stdin` buffer.
    stdin_buf: Option<&'a [u8]>,
}

/// Runs `-fsyntax-only` preprocessing, `--include` checking, parsing, and HIR lowering on one input,
/// returning `Ok(false)` when `--include` header validation rejects the unit.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `configs` - Resolved dialect, warning, listing, and CDF configurations.
/// * `unit_in` - `(unit_idx, input)` 0-based unit ordinal and input path.
/// * `env_cwd` - [`SyntaxOnlyEnv`] environment and working directory context.
/// * `accum` - Mutable [`SyntaxOnlyAccum`] state.
/// * `streams` - `(stdout, stderr)` output streams.
///
/// # Errors
///
/// Propagates source loading, `EXEC` block lowering, WIT/JS sidecar, or listing write errors.
fn analyze_syntax_only_unit(
    parsed: &ParsedDriverInvocation,
    configs: &ResolvedDriverConfigs,
    unit_in: (usize, &str),
    env_cwd: SyntaxOnlyEnv<'_>,
    accum: &mut SyntaxOnlyAccum<'_>,
    streams: (&mut dyn Write, &mut dyn Write),
) -> Result<bool> {
    let (unit_idx, input) = unit_in;
    let SyntaxOnlyEnv {
        env_vars,
        cwd,
        stdin_buf,
    } = env_cwd;
    let (stdout, stderr) = streams;
    let (disp_name, caller_dir, src_text) =
        load_cobol_unit_source(input, cwd, stdin_buf, configs.dialect_cfg.input_codepage)?;
    preprocess_source_file_with_env(
        PreprocessSourceInput::new(&disp_name, &caller_dir, &src_text),
        accum.pp_cfg,
        env_vars,
        PreprocessLimits::default(),
        accum.source_map,
        accum.sink,
    )
    .and_then(|mut unit| {
        maybe_lower_unit_exec_blocks(&mut unit, configs, accum.source_map)?;
        emit_cobc_missing_newline_if_needed(parsed, &src_text, unit.root_file_id, accum.sink);
        for msg in &unit.cdf_env.display_messages {
            let _ignored = writeln!(stdout, "{msg}");
        }
        if unit.tokens.is_empty() {
            let line_count = u32::try_from(src_text.lines().count()).unwrap_or(0);
            *accum.empty_eof = Some((disp_name.clone(), line_count.saturating_add(1)));
            let only_lexical_errors = accum
                .sink
                .diagnostics()
                .iter()
                .filter(|d| d.severity == coblang_common::DiagnosticSeverity::Error)
                .all(|d| d.code == DiagnosticCode::E0002Lexical);
            if !accum.sink.has_errors() || only_lexical_errors {
                accum.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0003Syntax,
                    None,
                    String::from("PROGRAM-ID header missing"),
                ));
            }
        }
        let cli_lbl = effective_cli_label(parsed, flavor_label(parsed.flavor));
        if !validate_c_include_headers(parsed, &unit.tokens, cwd, cli_lbl, stderr) {
            return Ok(false);
        }
        parse_preprocessed_unit(&unit, &configs.dialect_cfg, accum.interner, accum.sink).and_then(
            |group| {
                let hir_result = lower_compilation_group(
                    &group,
                    &configs.dialect_cfg,
                    accum.interner,
                    accum.sink,
                );
                if let Ok(hir) = &hir_result
                    && unit_idx == 0
                {
                    let cleaned_out = parsed.output_path.as_deref().map(clean_test_output_arg);
                    emit_wasm_interface_sidecars_if_requested(
                        parsed,
                        hir,
                        accum.interner,
                        input,
                        cleaned_out.as_deref(),
                        cwd,
                    )?;
                }
                if let Some(req) = &configs.listing_req {
                    let rendered_lst = render_compiler_listing_with_sources(
                        &disp_name,
                        &unit.root_lines,
                        &unit.tokens,
                        Some(accum.source_map),
                        configs.dialect_cfg.tab_width,
                        accum.sink,
                        req.options,
                    );
                    std::fs::write(cwd.join(&req.path), rendered_lst)?;
                }
                Ok(true)
            },
        )
    })
}

/// Executes `CompilationMode::SyntaxOnly` (`-fsyntax-only`) across all `parsed.inputs`.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `configs` - Resolved dialect, warning, listing, and CDF configurations.
/// * `env_vars` - Environment variable pairs.
/// * `cwd` - Working directory.
/// * `stdin_buf` - Optional `stdin` bytes.
/// * `stdout` - Output stream receiving `>>DISPLAY` compile-time messages.
/// * `stderr` - Error stream receiving compiler diagnostics.
///
/// # Errors
///
/// Propagates preprocessing, parsing, listing file write, or diagnostic rendering errors.
fn run_syntax_only_mode(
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
    let mut source_map = SourceMap::with_limits(
        MAX_DRIVER_FILES,
        MAX_DRIVER_SOURCE_BYTES,
        MAX_DRIVER_EXPANSIONS,
    );
    let mut interner = SymbolInterner::with_limit(MAX_DRIVER_SYMBOLS);
    let mut sink = DiagnosticSink::new(configs.warning_policy.clone(), 100);
    let mut empty_eof: Option<(String, u32)> = None;
    {
        let mut accum = SyntaxOnlyAccum {
            pp_cfg: &pp_cfg,
            source_map: &mut source_map,
            interner: &mut interner,
            sink: &mut sink,
            empty_eof: &mut empty_eof,
        };
        let syn_env = SyntaxOnlyEnv {
            env_vars,
            cwd,
            stdin_buf,
        };
        for (unit_idx, input) in parsed.inputs.iter().enumerate() {
            if !analyze_syntax_only_unit(
                parsed,
                configs,
                (unit_idx, input),
                syn_env,
                &mut accum,
                (stdout, stderr),
            )? {
                return Ok(EXIT_INPUT_ERROR);
            }
        }
    }
    let eof_ref = empty_eof.as_ref().map(|(f, l)| (f.as_str(), *l));
    render_diagnostics_with_caret(parsed, &source_map, &sink, cwd, eof_ref).map(|diag_text| {
        if !diag_text.is_empty() {
            let _ignored = stderr.write_all(diag_text.as_bytes());
        }
        if sink.has_errors() {
            EXIT_INPUT_ERROR
        } else {
            0
        }
    })
}

/// Checks whether an input file extension represents a precompiled `.o`/`.obj`/`.a`/`.lib`/`.so`/`.dylib`/`.dll` link input.
///
/// # Arguments
///
/// * `input` - Input path string.
#[must_use]
pub fn is_prebuilt_link_input(input: &str) -> bool {
    Path::new(input)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "o" | "obj" | "a" | "lib" | "so" | "dylib" | "dll"
            )
        })
}

/// Explicit `-x <lang>` and C-standard policy for companion `.c` / `.s` / `.asm` compilation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompanionCcLanguage {
    /// Companion C source (`.c`): defaults to `-std=gnu17` unless `-std=...` is supplied so
    /// legacy K&R unprototyped declarations (`extern int FOO();`) compile under GCC 15+ (C23 default).
    CSource,
    /// Portable assembly source (`.s`, `.S`) inferred from its filename suffix without `-std=`.
    AssemblyInferred,
    /// Force preprocessed assembly (`-x assembler-with-cpp`) for `.asm` inputs,
    /// which GCC otherwise treats as unused linker inputs under `-c`.
    AssemblerWithCpp,
}

impl CompanionCcLanguage {
    /// Selects the `cc` frontend language mode for `source_path`.
    ///
    /// # Arguments
    ///
    /// * `source_path` - Path to the companion `.c`, `.s`, `.S`, or `.asm` file.
    #[must_use]
    fn from_source_path(source_path: &Path) -> Self {
        let ext = source_path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("");
        if ext.eq_ignore_ascii_case("asm") {
            Self::AssemblerWithCpp
        } else if ext.eq_ignore_ascii_case("s") {
            Self::AssemblyInferred
        } else {
            Self::CSource
        }
    }
}

/// Returns `true` when any user-supplied C compiler flag explicitly selects a `-std=...` dialect.
///
/// # Arguments
///
/// * `c_compiler_flags` - Raw C compiler flag strings collected from `-A` / `-Q` options.
#[must_use]
fn has_explicit_c_std_flag(c_compiler_flags: &[String]) -> bool {
    c_compiler_flags.iter().any(|cflag| {
        cflag
            .split_whitespace()
            .any(|tok| tok.starts_with("-std=") || tok.starts_with("--std="))
    })
}

/// Checks whether `input` is a native C (`.c` not produced by `cobc -C`) or assembly (`.s`/`.S`/`.asm`) file.
///
/// # Arguments
///
/// * `input` - Input path string.
/// * `cwd` - Working directory used to inspect `.c` file headers.
#[must_use]
fn is_c_or_asm_companion_input(input: &str, cwd: &Path) -> bool {
    let Some(ext) = Path::new(input).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    if ext.eq_ignore_ascii_case("s") || ext.eq_ignore_ascii_case("asm") {
        return true;
    }
    if ext.eq_ignore_ascii_case("c") {
        let full = if Path::new(input).is_absolute() {
            PathBuf::from(input)
        } else {
            cwd.join(input)
        };
        let is_coblang_c =
            std::fs::read_to_string(full).is_ok_and(|txt| txt.starts_with(C_INTERMEDIATE_HEADER));
        return !is_coblang_c;
    }
    false
}

/// Resolves a `clang` executable capable of `--target=wasm32-*` cross-compilation.
///
/// # Arguments
///
/// * `env_lookup` - Environment variable lookup callback.
/// * `is_windows_host` - `true` when running on a Windows host (`clang.exe`).
#[must_use]
pub fn resolve_wasm_companion_clang_bin(
    env_lookup: &dyn Fn(&str) -> Option<String>,
    is_windows_host: bool,
) -> PathBuf {
    if let Some(explicit) = env_lookup("COBLANG_CLANG").filter(|v| !v.trim().is_empty()) {
        return PathBuf::from(explicit.trim());
    }
    let clang_name = if is_windows_host {
        "clang.exe"
    } else {
        "clang"
    };
    for var in [
        "WASI_SDK_PATH",
        "MLIR_SYS_200_PREFIX",
        "LLVM_SYS_201_PREFIX",
        "MLIR_SYS_230_PREFIX",
        "LLVM_SYS_231_PREFIX",
    ] {
        if let Some(prefix) = env_lookup(var).filter(|v| !v.trim().is_empty()) {
            let cand = Path::new(prefix.trim()).join("bin").join(clang_name);
            if cand.is_file() {
                return cand;
            }
        }
    }
    PathBuf::from(clang_name)
}

/// Returns `true` when `dir` contains WASI C headers under either `include/signal.h` or
/// multiarch `include/wasm32-wasip1/signal.h`.
///
/// # Arguments
///
/// * `dir` - Candidate WASI sysroot directory.
#[must_use]
fn has_wasi_c_sysroot_headers(dir: &Path) -> bool {
    dir.join("include").join("signal.h").is_file()
        || dir
            .join("include")
            .join("wasm32-wasip1")
            .join("signal.h")
            .is_file()
}

/// Locates an optional WASI C sysroot directory containing `include/[wasm32-wasip1/]signal.h` for `clang --sysroot=...`.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `cwd` - Working directory.
/// * `env_lookup` - Environment variable lookup callback.
#[must_use]
pub fn resolve_wasi_c_sysroot_with_headers(
    parsed: &ParsedDriverInvocation,
    cwd: &Path,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    resolve_wasi_c_sysroot_with_headers_from(parsed, cwd, env_lookup, exe.as_deref())
}

/// Locates an optional WASI C sysroot directory containing `include/[wasm32-wasip1/]signal.h`
/// using an explicit optional executable path for ancestor probing.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `cwd` - Working directory.
/// * `env_lookup` - Environment variable lookup callback.
/// * `current_exe` - Optional host executable path whose ancestors are probed when `COBLANG_WASM_SYSROOT` is unset.
#[must_use]
pub fn resolve_wasi_c_sysroot_with_headers_from(
    parsed: &ParsedDriverInvocation,
    cwd: &Path,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    current_exe: Option<&Path>,
) -> Option<PathBuf> {
    let mut cands = Vec::new();
    let push_sysroot_layouts = |cands: &mut Vec<PathBuf>, p: PathBuf| {
        cands.push(
            p.join("lib")
                .join("coblang")
                .join("wasm32-wasip1")
                .join("sysroot"),
        );
        cands.push(p.join("sysroot"));
        cands.push(p.join("share").join("wasi-sysroot"));
        cands.push(p);
    };
    if let Some(exp) = parsed.wasm_sysroot_override() {
        let joined = if Path::new(exp).is_absolute() {
            PathBuf::from(exp)
        } else {
            cwd.join(exp)
        };
        push_sysroot_layouts(&mut cands, joined);
    }
    let coblang_sys_env = env_lookup("COBLANG_WASM_SYSROOT");
    for val in [&coblang_sys_env, &env_lookup("WASI_SDK_PATH")]
        .into_iter()
        .flatten()
    {
        if !val.trim().is_empty() {
            push_sysroot_layouts(&mut cands, PathBuf::from(val.trim()));
        }
    }
    if coblang_sys_env.is_none()
        && let Some(exe) = current_exe
    {
        for anc in exe.ancestors().skip(1).take(6) {
            push_sysroot_layouts(&mut cands, anc.join("wasm-sysroot"));
            push_sysroot_layouts(&mut cands, anc.to_path_buf());
        }
        push_sysroot_layouts(
            &mut cands,
            PathBuf::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../target/wasm-sysroot"
            )),
        );
    }
    cands
        .into_iter()
        .find(|dir| has_wasi_c_sysroot_headers(dir))
}

/// Scalar argument marshaling class for a WebAssembly companion-C function parameter (`Phase G7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WasmCParamKind {
    /// 32-bit pointer, `int`, `long`, `short`, `char`, or `size_t` on `wasm32` (`__UINTPTR_TYPE__`).
    Word32,
    /// 64-bit integer (`long long`, `int64_t`, `uint64_t`, `cob_s64_t`, `cob_u64_t`).
    I64,
    /// 32-bit IEEE `float`.
    F32,
    /// 64-bit IEEE `double`.
    F64,
}

/// Strips C comments, string/character literals, and `#` preprocessor directives while preserving
/// top-level function declaration tokens, parentheses, and braces.
///
/// # Arguments
///
/// * `c_src` - Raw companion C source text.
#[must_use]
fn strip_c_comments_strings_and_pp(c_src: &str) -> String {
    let bytes = c_src.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0_usize;
    let mut at_line_start = true;
    while let Some(&b) = bytes.get(i) {
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while bytes.get(i).is_some_and(|&c| c != b'\n') {
                i += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while let Some(&c) = bytes.get(i) {
                if c == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    i += 2;
                    break;
                }
                i += 1;
            }
            out.push(' ');
            continue;
        }
        if at_line_start && b == b'#' {
            while let Some(&c) = bytes.get(i) {
                i += 1;
                if c == b'\n' && i.checked_sub(2).and_then(|p| bytes.get(p)) != Some(&b'\\') {
                    break;
                }
            }
            out.push('\n');
            at_line_start = true;
            continue;
        }
        if b == b'"' || b == b'\'' {
            let quote = b;
            i += 1;
            while let Some(&c) = bytes.get(i) {
                i += 1;
                if c == b'\\' {
                    i += 1;
                } else if c == quote {
                    break;
                }
            }
            out.push(' ');
            at_line_start = false;
            continue;
        }
        out.push(char::from(b));
        if b == b'\n' {
            at_line_start = true;
        } else if !b.is_ascii_whitespace() {
            at_line_start = false;
        }
        i += 1;
    }
    out
}

/// Classifies one C parameter declaration slice into its [`WasmCParamKind`].
///
/// # Arguments
///
/// * `param_decl` - Single comma-delimited C parameter declaration.
#[must_use]
fn classify_wasm_c_param(param_decl: &str) -> WasmCParamKind {
    if param_decl.contains('*') || param_decl.contains('[') {
        return WasmCParamKind::Word32;
    }
    let words: Vec<&str> = param_decl
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .collect();
    if words.contains(&"double") {
        WasmCParamKind::F64
    } else if words.contains(&"float") {
        WasmCParamKind::F32
    } else if words.iter().any(|w| {
        matches!(
            *w,
            "int64_t"
                | "uint64_t"
                | "cob_s64_t"
                | "cob_u64_t"
                | "__INT64_TYPE__"
                | "__UINT64_TYPE__"
        )
    }) || words.windows(2).any(|pair| pair == ["long", "long"])
    {
        WasmCParamKind::I64
    } else {
        WasmCParamKind::Word32
    }
}

/// Return-value marshaling class for a WebAssembly companion-C function (`Phase G7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WasmCReturnKind {
    /// `void` return (`f(...); return 0;`).
    Void,
    /// Pointer return (`void *`, `char *`, etc.) zero-extended via `__UINTPTR_TYPE__`.
    Pointer,
    /// Signed or unsigned integer / scalar (`int`, `long`, `int64_t`, `size_t`) widened directly to `__INT64_TYPE__`.
    Scalar,
}

/// Parses a top-level C parameter list inside `(...)`, returning `(fixed_params, is_variadic)`.
///
/// # Arguments
///
/// * `params_raw` - Raw text between outer `(` and `)`.
#[must_use]
fn parse_wasm_c_param_list(params_raw: &str) -> (Vec<WasmCParamKind>, bool) {
    let trimmed = params_raw.trim();
    if trimmed.is_empty() || trimmed == "void" {
        return (Vec::new(), false);
    }
    let mut kinds = Vec::new();
    let mut is_variadic = false;
    let mut depth = 0_usize;
    let mut seg_start = 0_usize;
    for (idx, ch) in trimmed.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                let seg = trimmed.get(seg_start..idx).unwrap_or("").trim();
                if seg == "..." {
                    is_variadic = true;
                } else if !seg.is_empty() {
                    kinds.push(classify_wasm_c_param(seg));
                }
                seg_start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = trimmed.get(seg_start..).unwrap_or("").trim();
    if tail == "..." {
        is_variadic = true;
    } else if !tail.is_empty() {
        kinds.push(classify_wasm_c_param(tail));
    }
    (kinds, is_variadic)
}

/// Extracts non-`static` top-level C function definitions `(fn_name, ret_kind, params, is_variadic)` from `c_src`.
///
/// # Arguments
///
/// * `c_src` - Raw companion C source text.
#[must_use]
fn extract_wasm_c_function_signatures(
    c_src: &str,
) -> Vec<(String, WasmCReturnKind, Vec<WasmCParamKind>, bool)> {
    let cleaned = strip_c_comments_strings_and_pp(c_src);
    let bytes = cleaned.as_bytes();
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut brace_depth = 0_usize;
    let mut decl_start = 0_usize;
    let mut i = 0_usize;

    while let Some(&b) = bytes.get(i) {
        match b {
            b'{' => {
                brace_depth += 1;
                i += 1;
                if brace_depth == 1 {
                    decl_start = i;
                }
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
                if brace_depth == 0 {
                    decl_start = i;
                }
            }
            b';' if brace_depth == 0 => {
                i += 1;
                decl_start = i;
            }
            b'(' if brace_depth == 0 => {
                let header = cleaned.get(decl_start..i).unwrap_or("").trim();
                let mut p_depth = 1_usize;
                let p_start = i + 1;
                i += 1;
                while let Some(&pb) = bytes.get(i) {
                    if pb == b'(' {
                        p_depth += 1;
                    } else if pb == b')' {
                        p_depth -= 1;
                        if p_depth == 0 {
                            break;
                        }
                    }
                    i += 1;
                }
                let p_end = i;
                i = (i + 1).min(bytes.len());
                while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
                    i += 1;
                }
                if bytes.get(i) == Some(&b'{') {
                    maybe_push_wasm_c_fn(
                        header,
                        cleaned.get(p_start..p_end).unwrap_or(""),
                        &mut seen,
                        &mut out,
                    );
                }
            }
            _ => i += 1,
        }
    }
    out
}

/// Validates and records a candidate C function header + parameter slice when externally callable.
///
/// # Arguments
///
/// * `header` - Declaration tokens preceding `(`.
/// * `params_raw` - Parameter tokens inside `(...)`.
/// * `seen` - Deduplication set of function names.
/// * `out` - Output `(fn_name, ret_kind, params, is_variadic)` list.
fn maybe_push_wasm_c_fn(
    header: &str,
    params_raw: &str,
    seen: &mut BTreeSet<String>,
    out: &mut Vec<(String, WasmCReturnKind, Vec<WasmCParamKind>, bool)>,
) {
    let words: Vec<&str> = header
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .collect();
    let Some(&fn_name) = words.last() else {
        return;
    };
    let prefix = words.get(..words.len().saturating_sub(1)).unwrap_or(&[]);
    let first_ch = fn_name.as_bytes().first().copied().unwrap_or(b'0');
    if first_ch.is_ascii_digit()
        || matches!(
            fn_name,
            "main" | "if" | "for" | "while" | "switch" | "DllMain"
        )
        || fn_name.starts_with("__coblang_")
        || prefix.is_empty()
        || prefix.iter().any(|w| {
            matches!(
                *w,
                "static" | "inline" | "__inline" | "__inline__" | "typedef"
            )
        })
    {
        return;
    }
    let (params, is_variadic) = parse_wasm_c_param_list(params_raw);
    let ret_kind = if header.contains('*') {
        WasmCReturnKind::Pointer
    } else if prefix.last().copied() == Some("void") {
        WasmCReturnKind::Void
    } else {
        WasmCReturnKind::Scalar
    };
    if seen.insert(String::from(fn_name)) {
        out.push((String::from(fn_name), ret_kind, params, is_variadic));
    }
}

/// Synthesizes a clean-room WebAssembly `__attribute__((constructor))` tail registering uniform
/// `CobolThunkFn` wrappers for all externally visible C functions in `c_src` (`Phase G7`).
///
/// # Arguments
///
/// * `c_src` - Companion C translation unit text.
#[must_use]
pub fn synthesize_wasm_c_companion_registration_tail(c_src: &str) -> String {
    if c_src.contains("coblang_rt_register_static_entry") || c_src.contains("__coblang_ctor_shim") {
        return String::new();
    }
    let sigs = extract_wasm_c_function_signatures(c_src);
    if sigs.is_empty() {
        return String::new();
    }
    let mut tail = String::with_capacity(512 + sigs.len() * 256);
    tail.push_str(concat!(
        "\n#if defined(__clang__)\n",
        "#pragma clang diagnostic push\n",
        "#pragma clang diagnostic ignored \"-Wint-conversion\"\n",
        "#pragma clang diagnostic ignored \"-Wincompatible-pointer-types\"\n",
        "#endif\n",
        "extern void coblang_rt_register_static_entry(\n",
        "    const unsigned char *name_ptr,\n",
        "    __SIZE_TYPE__ name_len,\n",
        "    int (*entry_fn)(void),\n",
        "    __INT64_TYPE__ (*thunk_fn)(__INT32_TYPE__, const __UINT64_TYPE__ *),\n",
        "    void (*cancel_fn)(void)\n",
        ");\n",
    ));
    for (idx, (name, ret_kind, params, is_variadic)) in sigs.iter().enumerate() {
        emit_wasm_c_companion_thunk(&mut tail, idx, name, *ret_kind, params, *is_variadic);
    }
    tail.push_str("__attribute__((constructor)) static void __coblang_wasm_reg_c_tu(void) {\n");
    for (idx, (name, _, _, _)) in sigs.iter().enumerate() {
        let tagged_len = name.len() + 2;
        let _ignored = writeln!(
            tail,
            "    coblang_rt_register_static_entry((const unsigned char *)\"{name}\\t4\", {tagged_len}, __coblang_wce_{idx}, __coblang_wct_{idx}, (void (*)(void))0);"
        );
    }
    tail.push_str("}\n#if defined(__clang__)\n#pragma clang diagnostic pop\n#endif\n");
    tail
}

/// Emits one `__coblang_wct_<idx>` uniform `u64`-word thunk and `__coblang_wce_<idx>` entry stub.
///
/// # Arguments
///
/// * `tail` - Output C source buffer.
/// * `idx` - Ordinal index of the C function in the translation unit.
/// * `name` - Exported C function identifier.
/// * `ret_kind` - Classified return category.
/// * `params` - Classified parameter types.
/// * `is_variadic` - Whether the C signature ends with `...`.
fn emit_wasm_c_companion_thunk(
    tail: &mut String,
    idx: usize,
    name: &str,
    ret_kind: WasmCReturnKind,
    params: &[WasmCParamKind],
    is_variadic: bool,
) {
    let _ignored = writeln!(
        tail,
        "static __INT64_TYPE__ __coblang_wct_{idx}(__INT32_TYPE__ _ac, const __UINT64_TYPE__ *_av) {{"
    );
    let extra_var_words = if is_variadic { 7_usize } else { 0_usize };
    let mut call_args = Vec::with_capacity(params.len() + extra_var_words);
    for (p_idx, kind) in params.iter().enumerate() {
        let raw_expr = format!("(_ac > {p_idx} && _av ? _av[{p_idx}] : (__UINT64_TYPE__)0)");
        match kind {
            WasmCParamKind::Word32 => {
                let _ignored = writeln!(
                    tail,
                    "    __UINTPTR_TYPE__ _p{p_idx} = (__UINTPTR_TYPE__){raw_expr};"
                );
            }
            WasmCParamKind::I64 => {
                let _ignored = writeln!(
                    tail,
                    "    __INT64_TYPE__ _p{p_idx} = (__INT64_TYPE__){raw_expr};"
                );
            }
            WasmCParamKind::F32 => {
                let _ignored = writeln!(
                    tail,
                    "    __UINT32_TYPE__ _u{p_idx} = (__UINT32_TYPE__){raw_expr}; float _p{p_idx}; __builtin_memcpy(&_p{p_idx}, &_u{p_idx}, 4);"
                );
            }
            WasmCParamKind::F64 => {
                let _ignored = writeln!(
                    tail,
                    "    __UINT64_TYPE__ _u{p_idx} = {raw_expr}; double _p{p_idx}; __builtin_memcpy(&_p{p_idx}, &_u{p_idx}, 8);"
                );
            }
        }
        call_args.push(format!("_p{p_idx}"));
    }
    for v_off in 0..extra_var_words {
        let p_idx = params.len() + v_off;
        let raw_expr = format!("(_ac > {p_idx} && _av ? _av[{p_idx}] : (__UINT64_TYPE__)0)");
        let _ignored = writeln!(
            tail,
            "    __UINTPTR_TYPE__ _p{p_idx} = (__UINTPTR_TYPE__){raw_expr};"
        );
        call_args.push(format!("_p{p_idx}"));
    }
    let joined_args = call_args.join(", ");
    match ret_kind {
        WasmCReturnKind::Void => {
            let _ignored = writeln!(
                tail,
                "    {name}({joined_args});\n    return (__INT64_TYPE__)0;\n}}"
            );
        }
        WasmCReturnKind::Pointer => {
            let _ignored = writeln!(
                tail,
                "    return (__INT64_TYPE__)(__UINTPTR_TYPE__)({name}({joined_args}));\n}}"
            );
        }
        WasmCReturnKind::Scalar => {
            let _ignored = writeln!(
                tail,
                "    return (__INT64_TYPE__)({name}({joined_args}));\n}}"
            );
        }
    }
    let _ignored = writeln!(
        tail,
        "static int __coblang_wce_{idx}(void) {{ return (int)__coblang_wct_{idx}(0, (const __UINT64_TYPE__ *)0); }}"
    );
}

/// Checks whether `dir` provides companion C headers (`signal.h`) for `wasm_kind`.
///
/// # Arguments
///
/// * `dir` - Candidate sysroot directory.
/// * `wasm_kind` - Target [`WasmTargetTripleKind`].
#[must_use]
fn has_wasm_c_sysroot_headers(dir: &Path, wasm_kind: WasmTargetTripleKind) -> bool {
    let triple = wasm_kind.canonical_triple_str();
    dir.join("include").join(triple).join("signal.h").is_file()
        || dir.join("include").join("signal.h").is_file()
}

/// Locates an optional companion C sysroot directory for `wasm_kind` (`wasi-sdk` for WASI targets,
/// or staged `freestanding_c_sysroot` for `wasm32-unknown-unknown` / `wasm64-unknown-unknown`).
///
/// # Arguments
///
/// * `wasm_kind` - Target [`WasmTargetTripleKind`].
/// * `parsed` - Parsed driver CLI options.
/// * `cwd` - Working directory.
/// * `env_lookup` - Environment variable lookup callback.
#[must_use]
fn resolve_wasm_c_sysroot_for_target(
    wasm_kind: WasmTargetTripleKind,
    parsed: &ParsedDriverInvocation,
    cwd: &Path,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    if matches!(
        wasm_kind,
        WasmTargetTripleKind::Wasm32Wasip1
            | WasmTargetTripleKind::Wasm32Wasip1Threads
            | WasmTargetTripleKind::Wasm32Wasip2
    ) {
        return resolve_wasi_c_sysroot_with_headers(parsed, cwd, env_lookup);
    }
    let triple = wasm_kind.canonical_triple_str();
    let exe = std::env::current_exe().ok();
    let mut cands = Vec::new();
    let push_layouts = |cands: &mut Vec<PathBuf>, p: PathBuf| {
        cands.push(p.join("lib").join("coblang").join(triple).join("sysroot"));
        cands.push(
            p.join("wasm-sysroot")
                .join("lib")
                .join("coblang")
                .join(triple)
                .join("sysroot"),
        );
        cands.push(p.join("sysroot"));
        cands.push(p);
    };
    if let Some(exp) = parsed.wasm_sysroot_override() {
        let joined = if Path::new(exp).is_absolute() {
            PathBuf::from(exp)
        } else {
            cwd.join(exp)
        };
        push_layouts(&mut cands, joined);
    } else {
        let coblang_sys_env = env_lookup("COBLANG_WASM_SYSROOT");
        for val in [&coblang_sys_env, &env_lookup("CARGO_TARGET_DIR")]
            .into_iter()
            .flatten()
        {
            if !val.trim().is_empty() {
                push_layouts(&mut cands, PathBuf::from(val.trim()));
            }
        }
        if coblang_sys_env.is_none() {
            for anc in exe.iter().flat_map(|p| p.ancestors().skip(1).take(6)) {
                push_layouts(&mut cands, anc.to_path_buf());
            }
            push_layouts(
                &mut cands,
                PathBuf::from(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../target/wasm-sysroot"
                )),
            );
        }
    }
    cands
        .into_iter()
        .find(|dir| has_wasm_c_sysroot_headers(dir, wasm_kind))
}

/// Appends `--sysroot`, emulated signal/pthread defines, thread ISA flags, and `-isystem` headers
/// onto `cmd` when cross-compiling a companion `.c` file for a WASI or freestanding WASM target.
///
/// # Arguments
///
/// * `cmd` - Mutable `clang` [`std::process::Command`].
/// * `wasm_kind` - Target [`WasmTargetTripleKind`].
/// * `parsed` - Parsed driver CLI options.
/// * `cwd` - Working directory.
/// * `env_lookup` - Environment variable lookup callback.
fn append_wasi_c_sysroot_flags(
    cmd: &mut std::process::Command,
    wasm_kind: WasmTargetTripleKind,
    parsed: &ParsedDriverInvocation,
    cwd: &Path,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) {
    let Some(sysroot_dir) = resolve_wasm_c_sysroot_for_target(wasm_kind, parsed, cwd, env_lookup)
    else {
        return;
    };
    let triple_inc = sysroot_dir
        .join("include")
        .join(wasm_kind.canonical_triple_str());
    if matches!(
        wasm_kind,
        WasmTargetTripleKind::Wasm32UnknownUnknown | WasmTargetTripleKind::Wasm64UnknownUnknown
    ) {
        cmd.arg("-ffreestanding");
        if triple_inc.is_dir() {
            cmd.arg("-isystem").arg(triple_inc);
        } else {
            cmd.arg("-isystem").arg(sysroot_dir.join("include"));
        }
        return;
    }
    cmd.arg(format!("--sysroot={}", sysroot_dir.display()))
        .arg("-D_WASI_EMULATED_SIGNAL");
    if wasm_kind == WasmTargetTripleKind::Wasm32Wasip1Threads {
        cmd.args([
            "-pthread",
            "-matomics",
            "-mbulk-memory",
            "-mmutable-globals",
        ]);
    } else {
        cmd.arg("-D_WASI_EMULATED_PTHREAD");
    }
    let wasip1_inc = sysroot_dir.join("include").join("wasm32-wasip1");
    if triple_inc.is_dir() {
        cmd.arg("-isystem").arg(triple_inc);
    } else if wasip1_inc.is_dir() {
        cmd.arg("-isystem").arg(wasip1_inc);
    }
}

/// Cross-compiles a companion `.c` or `.s` input to a WebAssembly relocatable `.o` object file.
///
/// # Arguments
///
/// * `c_path` - Source `.c` or `.s` file path.
/// * `obj_out` - Destination WebAssembly `.o` path.
/// * `wasm_kind` - Target [`WasmTargetTripleKind`].
/// * `parsed` - Parsed driver CLI options.
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Working directory.
///
/// # Errors
///
/// Returns [`CoblangError`] if MC assembly or `clang --target=<wasm_triple>` fails.
fn compile_wasm_c_companion_object(
    c_path: &Path,
    obj_out: &Path,
    wasm_kind: WasmTargetTripleKind,
    parsed: &ParsedDriverInvocation,
    env_vars: &[(String, String)],
    cwd: &Path,
) -> Result<()> {
    ensure_parent_dir(obj_out)?;
    let llvm_triple = wasm_kind.llvm_target_triple_str();
    if CompanionCcLanguage::from_source_path(c_path) != CompanionCcLanguage::CSource {
        let asm_src = std::fs::read_to_string(c_path)?;
        let obj = coblang_codegen::assemble_inline_asm_to_object(
            &asm_src,
            wasm_kind.canonical_triple_str(),
            parsed.optimization,
        )?;
        std::fs::write(obj_out, obj.as_bytes())?;
        return Ok(());
    }
    let env_lookup = |k: &str| {
        env_vars
            .iter()
            .rfind(|(ek, _)| ek == k)
            .map(|(_, ev)| ev.clone())
            .or_else(|| std::env::var(k).ok())
    };
    let clang_bin = resolve_wasm_companion_clang_bin(&env_lookup, cfg!(windows));
    let mut cmd = std::process::Command::new(&clang_bin);
    cmd.arg(format!("--target={llvm_triple}"))
        .arg("-O2")
        .arg("-c")
        .arg("-I")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/coblang-rt-abi/include"
        ));
    append_wasi_c_sysroot_flags(&mut cmd, wasm_kind, parsed, cwd, &env_lookup);
    let dot = Path::new(".");
    let c_dir = c_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(dot);
    cmd.arg("-I").arg(c_dir);
    for dir in &parsed.include_dirs {
        cmd.arg("-I").arg(cwd.join(dir.trim_end_matches(['/', BS])));
    }
    if !has_explicit_c_std_flag(&parsed.c_compiler_flags) {
        cmd.arg("-std=gnu17");
    }
    for cflag in &parsed.c_compiler_flags {
        for tok in cflag.split_whitespace() {
            cmd.arg(tok);
        }
    }
    let temp_aug_c = maybe_write_augmented_wasm_c_companion(c_path, obj_out)?;
    cmd.arg(temp_aug_c.as_deref().unwrap_or(c_path))
        .arg("-o")
        .arg(obj_out);
    let output = cmd.output();
    if let Some(tmp_p) = &temp_aug_c {
        let _ignored = std::fs::remove_file(tmp_p);
    }
    let output = output.map_err(|err| CoblangError::LinkerInvocation {
        linker_bin: clang_bin.display().to_string(),
        exit_code: None,
        stderr: err.to_string(),
    })?;
    if !output.status.success() {
        return Err(CoblangError::LinkerInvocation {
            linker_bin: clang_bin.display().to_string(),
            exit_code: output.status.code(),
            stderr: format_combined_command_error(&output.stdout, &output.stderr),
        });
    }
    Ok(())
}

/// Writes an ephemeral `#line 1`-preserving C file with static-entry registration tail when needed.
///
/// # Arguments
///
/// * `c_path` - Original companion C file path.
/// * `obj_out` - Target `.o` path used to co-locate the ephemeral `.c` file.
///
/// # Errors
///
/// Propagates filesystem write errors when staging the augmented `.c` source.
fn maybe_write_augmented_wasm_c_companion(
    c_path: &Path,
    obj_out: &Path,
) -> Result<Option<PathBuf>> {
    let Ok(orig_src) = std::fs::read_to_string(c_path) else {
        return Ok(None);
    };
    let dlm_pre = if orig_src.contains("dlmopen") {
        "#ifndef LM_ID_NEWLM\n#define LM_ID_NEWLM 0L\n#endif\nvoid *dlmopen(long, const char *, int);\n"
    } else {
        ""
    };
    let reg_tail = synthesize_wasm_c_companion_registration_tail(&orig_src);
    if dlm_pre.is_empty() && reg_tail.is_empty() {
        return Ok(None);
    }
    let esc_path = c_path
        .display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let aug = format!("{dlm_pre}#line 1 \"{esc_path}\"\n{orig_src}\n{reg_tail}");
    let seq = CTOR_SHIM_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let aug_path = obj_out.with_file_name(format!("__coblang_wc_{}_{seq}.c", std::process::id()));
    std::fs::write(&aug_path, aug.as_bytes())?;
    Ok(Some(aug_path))
}

/// Resolved Unix C compiler / linker executable and target flags for native or cross-ISA compilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedUnixCrossCc {
    /// Compiler or linker driver executable (`"cc"`, `clang`, or `COBLANG_TARGET_CC`).
    pub bin: PathBuf,
    /// Optional `--target=<triple>` value (set for `clang` cross builds; omitted for `*-gcc` cross drivers).
    pub clang_target: Option<String>,
    /// Effective [`LtoMode`] forwarded to the C compiler / linker (`Disabled` for `*-gcc` cross drivers).
    pub effective_lto: LtoMode,
}

/// Resolves the Unix C compiler / linker driver, `--target=<triple>` flag, and [`LtoMode`]
/// for host or cross-ISA native builds (`COBLANG_TARGET_CC` or LLVM `clang`).
///
/// # Arguments
///
/// * `target_triple` - Optional explicit `--target=<triple>` override.
/// * `sanitizers_active` - Whether any sanitizer (`-fsanitize=...`) is active.
/// * `lto_mode` - Requested [`LtoMode`].
/// * `env_lookup` - Environment variable lookup callback.
#[must_use]
pub fn resolve_unix_cross_cc(
    target_triple: Option<&str>,
    sanitizers_active: bool,
    lto_mode: LtoMode,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> ResolvedUnixCrossCc {
    if let Some(triple) = target_triple {
        if let Some(tcc) = env_lookup("COBLANG_TARGET_CC")
            .map(|v| String::from(v.trim()))
            .filter(|v| !v.is_empty())
        {
            let lower_base = tcc
                .rsplit_once(['/', BS])
                .map_or(tcc.as_str(), |(_, base)| base)
                .to_ascii_lowercase();
            let (clang_target, effective_lto) = if lower_base.contains("clang") {
                (
                    Some(coblang_codegen::normalize_llvm_target_triple(triple).into_owned()),
                    lto_mode,
                )
            } else {
                (None, LtoMode::Disabled)
            };
            return ResolvedUnixCrossCc {
                bin: PathBuf::from(tcc),
                clang_target,
                effective_lto,
            };
        }
        return ResolvedUnixCrossCc {
            bin: resolve_wasm_companion_clang_bin(env_lookup, false),
            clang_target: Some(coblang_codegen::normalize_llvm_target_triple(triple).into_owned()),
            effective_lto: lto_mode,
        };
    }
    let bin = if sanitizers_active || lto_mode != LtoMode::Disabled {
        resolve_wasm_companion_clang_bin(env_lookup, false)
    } else {
        PathBuf::from("cc")
    };
    ResolvedUnixCrossCc {
        bin,
        clang_target: None,
        effective_lto: lto_mode,
    }
}

/// Prepends an optional whitespace-delimited `COBLANG_RUNNER_WRAPPER` command ahead of `(guest_bin, guest_args)`
/// and extracts any `-L <sysroot>` `QEMU_LD_PREFIX` directory.
///
/// # Arguments
///
/// * `raw_wrapper` - Optional `COBLANG_RUNNER_WRAPPER` string (e.g. `"qemu-s390x -L /usr/s390x-linux-gnu"`).
/// * `guest_bin` - Guest executable path.
/// * `guest_args` - Arguments forwarded to `guest_bin`.
#[must_use]
pub fn wrap_command_with_runner_wrapper(
    raw_wrapper: Option<&str>,
    guest_bin: &Path,
    guest_args: &[String],
) -> (PathBuf, Vec<String>, Option<String>) {
    let mut parts = raw_wrapper.unwrap_or("").split_whitespace();
    let Some(first) = parts.next() else {
        return (guest_bin.to_path_buf(), guest_args.to_vec(), None);
    };
    let prefix: Vec<String> = parts.map(String::from).collect();
    let mut ld_prefix = None;
    let mut i = 0_usize;
    while let Some(tok) = prefix.get(i) {
        if tok == "-L" {
            if let Some(dir) = prefix.get(i + 1) {
                ld_prefix = Some(dir.clone());
            }
            i += 2;
        } else {
            if let Some(rest) = tok.strip_prefix("-L").filter(|s| !s.is_empty()) {
                ld_prefix = Some(String::from(rest));
            }
            i += 1;
        }
    }
    let mut full_args = Vec::with_capacity(prefix.len() + 1 + guest_args.len());
    full_args.extend(prefix);
    full_args.push(guest_bin.display().to_string());
    full_args.extend(guest_args.iter().cloned());
    (PathBuf::from(first), full_args, ld_prefix)
}

/// Compiles a companion `.c`, `.s`, `.S`, or `.asm` source file into a native PIC `.o` object file using `cc`.
///
/// # Arguments
///
/// * `c_path` - Full path to the `.c`, `.s`, `.S`, or `.asm` source file.
/// * `obj_out` - Destination `.o` object file path.
/// * `parsed` - Parsed CLI invocation (`include_dirs`, `c_compiler_flags`).
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Working directory.
///
/// # Errors
///
/// Returns [`CoblangError::Io`] or [`CoblangError::LinkerInvocation`] when `cc` fails.
#[cfg(not(windows))]
fn compile_c_companion_object(
    c_path: &Path,
    obj_out: &Path,
    parsed: &ParsedDriverInvocation,
    env_vars: &[(String, String)],
    cwd: &Path,
) -> Result<()> {
    if let Some(wasm_kind) = parsed
        .target_triple_override()
        .and_then(|t| WasmTargetTripleKind::parse_triple(t).ok())
    {
        return compile_wasm_c_companion_object(c_path, obj_out, wasm_kind, parsed, env_vars, cwd);
    }
    ensure_parent_dir(obj_out)?;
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
    let mut cmd = std::process::Command::new(&resolved_cc.bin);
    coblang_codegen::ensure_valid_child_temp_env_with(&mut cmd, cwd, &env_lookup);
    if let Some(triple) = &resolved_cc.clang_target {
        cmd.arg(format!("--target={triple}"));
    }
    if let Some(sysroot) = parsed.sysroot_override() {
        cmd.arg(format!("--sysroot={sysroot}"));
    }
    match resolved_cc.effective_lto {
        LtoMode::Disabled => {}
        LtoMode::Thin => {
            cmd.arg("-flto=thin");
        }
        LtoMode::Fat => {
            cmd.arg("-flto");
        }
    }
    let has_asan = sanitizers.contains(coblang_common::SanitizerKind::Address);
    let has_ubsan = sanitizers.contains(coblang_common::SanitizerKind::Undefined);
    match (has_asan, has_ubsan) {
        (true, true) => {
            cmd.arg("-fsanitize=address,undefined");
        }
        (true, false) => {
            cmd.arg("-fsanitize=address");
        }
        (false, true) => {
            cmd.arg("-fsanitize=undefined");
        }
        (false, false) => {}
    }
    cmd.arg("-c").arg("-fPIC").arg("-I").arg(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../crates/coblang-rt-abi/include"
    ));
    for dir in &parsed.include_dirs {
        cmd.arg("-I").arg(cwd.join(dir.trim_end_matches(['/', BS])));
    }
    let lang = CompanionCcLanguage::from_source_path(c_path);
    if lang == CompanionCcLanguage::CSource && !has_explicit_c_std_flag(&parsed.c_compiler_flags) {
        cmd.arg("-std=gnu17");
    }
    if parsed.extra_flags.iter().any(|f| f == "-pthread") {
        cmd.arg("-pthread");
    }
    for cflag in &parsed.c_compiler_flags {
        for tok in cflag.split_whitespace() {
            cmd.arg(tok);
        }
    }
    match lang {
        CompanionCcLanguage::AssemblerWithCpp => {
            cmd.arg("-x")
                .arg("assembler-with-cpp")
                .arg(c_path)
                .arg("-x")
                .arg("none");
        }
        CompanionCcLanguage::CSource | CompanionCcLanguage::AssemblyInferred => {
            cmd.arg(c_path);
        }
    }
    cmd.arg("-o").arg(obj_out);
    let output = cmd.output()?;
    if !output.status.success() {
        return Err(CoblangError::LinkerInvocation {
            linker_bin: String::from("cc"),
            exit_code: output.status.code(),
            stderr: format_combined_command_error(&output.stdout, &output.stderr),
        });
    }
    Ok(())
}

/// Compiles a companion `.c`, `.s`, or `.asm` source file into a COFF `.obj`/`.o` on Windows
/// using LLVM's integrated MC assembler for assembly inputs and `cl.exe` / `clang-cl.exe` for C inputs.
///
/// # Arguments
///
/// * `c_path` - Full path to the `.c`, `.s`, or `.asm` source file.
/// * `obj_out` - Destination `.obj` / `.o` file path.
/// * `parsed` - Parsed CLI invocation.
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Working directory.
///
/// # Errors
///
/// Returns [`CoblangError`] if MC assembly fails, MSVC discovery fails, or `cl.exe` / `clang-cl.exe` exits non-zero.
#[cfg(windows)]
fn compile_c_companion_object(
    c_path: &Path,
    obj_out: &Path,
    parsed: &ParsedDriverInvocation,
    env_vars: &[(String, String)],
    cwd: &Path,
) -> Result<()> {
    use coblang_codegen::{
        HostMsvcFsProbe, assemble_inline_asm_to_object, discover_msvc_environment,
    };
    use coblang_common::TargetArch;

    if let Some(wasm_kind) = parsed
        .target_triple_override()
        .and_then(|t| WasmTargetTripleKind::parse_triple(t).ok())
    {
        return compile_wasm_c_companion_object(c_path, obj_out, wasm_kind, parsed, env_vars, cwd);
    }
    ensure_parent_dir(obj_out)?;
    let triple = parsed
        .target_triple_override()
        .map_or_else(host_default_target_triple, String::from);
    if CompanionCcLanguage::from_source_path(c_path) != CompanionCcLanguage::CSource {
        let asm_src = std::fs::read_to_string(c_path)?;
        let obj = assemble_inline_asm_to_object(&asm_src, &triple, parsed.optimization)?;
        std::fs::write(obj_out, obj.as_bytes())?;
        return Ok(());
    }
    let arch = TargetArch::from_target_triple(&triple);
    let msvc = discover_msvc_environment(
        arch,
        parsed.prefer_lld_linker(),
        &|k| std::env::var(k).ok(),
        &HostMsvcFsProbe::default(),
    )?;
    let args = build_msvc_cl_companion_args(c_path, obj_out, parsed, cwd, &msvc.include_dirs);
    let mut cmd = std::process::Command::new(&msvc.c_compiler_path);
    cmd.args(&args);
    coblang_codegen::ensure_valid_child_temp_env_with(&mut cmd, cwd, &|k| {
        env_vars
            .iter()
            .rfind(|(ek, _)| ek.eq_ignore_ascii_case(k))
            .map(|(_, ev)| ev.clone())
            .or_else(|| std::env::var(k).ok())
    });
    let output = cmd.output()?;
    if !output.status.success() {
        return Err(CoblangError::LinkerInvocation {
            linker_bin: msvc.c_compiler_path.display().to_string(),
            exit_code: output.status.code(),
            stderr: format_combined_command_error(&output.stdout, &output.stderr),
        });
    }
    Ok(())
}

/// Returns `true` when `tok` is a standard GCC/Clang companion C flag handled or benignly ignored under MSVC `cl.exe`.
///
/// # Arguments
///
/// * `tok` - Whitespace-delimited token from `-A <cflags>`.
#[must_use]
fn is_known_gnu_companion_cflag(tok: &str) -> bool {
    /// Portable GCC/Clang C companion flag prefixes tolerated when translating `-A` flags for `cl.exe`.
    const KNOWN_PREFIXES: &[&str] = &[
        "-W",
        "-O",
        "-g",
        "-f",
        "-std=",
        "--std=",
        "-m",
        "-pipe",
        "-pthread",
        "-pedantic",
        "-ansi",
    ];
    KNOWN_PREFIXES.iter().any(|pfx| tok.starts_with(pfx))
}

/// Builds MSVC `cl.exe` / `clang-cl.exe` command-line flags for compiling a companion `.c` source into `obj_out`.
///
/// # Arguments
///
/// * `c_path` - Full path to the companion `.c` source file.
/// * `obj_out` - Destination `.obj` path.
/// * `parsed` - Parsed CLI invocation (`include_dirs`, `c_compiler_flags`, `optimization`).
/// * `cwd` - Working directory.
/// * `msvc_includes` - Discovered VC and Windows SDK header directories.
#[must_use]
pub fn build_msvc_cl_companion_args(
    c_path: &Path,
    obj_out: &Path,
    parsed: &ParsedDriverInvocation,
    cwd: &Path,
    msvc_includes: &[PathBuf],
) -> Vec<String> {
    let mut args = vec![
        String::from("/nologo"),
        String::from("/c"),
        String::from("/std:c17"),
        String::from("/MD"),
        String::from("/Gy"),
        String::from("/Gw"),
        String::from("/Brepro"),
        String::from("/EHs-c-"),
    ];
    if parsed.optimization == OptimizationLevel::O0 {
        args.push(String::from("/Od"));
    } else {
        args.push(String::from("/O2"));
    }
    if parsed.debug_info_enabled() {
        args.push(String::from("/Z7"));
    }
    args.push(format!(
        "/I{}",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/coblang-rt-abi/include"
        )
    ));
    for dir in &parsed.include_dirs {
        args.push(format!(
            "/I{}",
            cwd.join(dir.trim_end_matches(['/', BS])).display()
        ));
    }
    for sys_inc in msvc_includes {
        args.push(format!("/I{}", sys_inc.display()));
    }
    for cflag in &parsed.c_compiler_flags {
        for tok in cflag.split_whitespace() {
            if let Some(def) = tok.strip_prefix("-D") {
                args.push(format!("/D{def}"));
            } else if let Some(inc) = tok.strip_prefix("-I") {
                args.push(format!("/I{inc}"));
            } else if tok.starts_with('/') {
                args.push(String::from(tok));
            } else if !is_known_gnu_companion_cflag(tok) {
                args.push(String::from("/D"));
            }
        }
    }
    args.push(format!("/Fo{}", obj_out.display()));
    args.push(c_path.to_string_lossy().into_owned());
    args
}

/// Resolves output `.o` path, compiles a companion `.c`/`.s` source file, and appends it to `link_objects`.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `input` - `.c` or `.s` input path string.
/// * `input_idx` - 0-based input ordinal.
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Working directory.
/// * `link_objects` - Accumulated linker object inputs.
/// * `scratch_objects` - Accumulated temporary `.o` files to remove after linking.
///
/// # Errors
///
/// Propagates C/assembly companion compilation errors from [`compile_c_companion_object`].
fn stage_c_companion_input(
    parsed: &ParsedDriverInvocation,
    input: &str,
    input_idx: usize,
    env_vars: &[(String, String)],
    cwd: &Path,
    link_objects: &mut Vec<PathBuf>,
    scratch_objects: &mut Vec<PathBuf>,
) -> Result<()> {
    let cleaned_out = parsed.output_path.as_deref().map(clean_test_output_arg);
    let out_obj = if parsed.mode == CompilationMode::CompileObject {
        resolve_stage_output_path(cwd, input, cleaned_out.as_deref(), "o")
    } else if let Some(st_dir) = extract_save_temps_dir(parsed, cwd) {
        std::fs::create_dir_all(&st_dir)?;
        let stem = Path::new(input)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("c_comp");
        st_dir.join(format!("{stem}.o"))
    } else {
        let tmp = cwd.join(format!(
            "__coblang_tmp_c_{}_{input_idx}.o",
            std::process::id()
        ));
        scratch_objects.push(tmp.clone());
        tmp
    };
    let full_in = if Path::new(input).is_absolute() {
        PathBuf::from(input)
    } else {
        cwd.join(input)
    };
    compile_c_companion_object(&full_in, &out_obj, parsed, env_vars, cwd)?;
    link_objects.push(out_obj);
    Ok(())
}

/// Checks whether any companion `.c` input in `inputs` defines a top-level `main(...)` function.
///
/// # Arguments
///
/// * `inputs` - Ordered CLI input paths.
/// * `cwd` - Working directory.
#[must_use]
fn any_c_companion_defines_main(inputs: &[String], cwd: &Path) -> bool {
    for input in inputs {
        if !is_c_or_asm_companion_input(input, cwd) {
            continue;
        }
        let full = if Path::new(input).is_absolute() {
            PathBuf::from(input)
        } else {
            cwd.join(input)
        };
        if std::fs::read_to_string(full).is_ok_and(|src| c_source_defines_main(&src)) {
            return true;
        }
    }
    false
}

/// Scans `src` outside comments and string/char literals for a top-level `main(...) {` definition.
///
/// # Arguments
///
/// * `src` - C companion source text.
#[must_use]
fn c_source_defines_main(src: &str) -> bool {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0_usize;
    let mut brace_depth = 0_usize;
    while let Some(&b) = bytes.get(i) {
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while bytes.get(i).is_some_and(|&c| c != b'\n') {
                i += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < len && !(bytes.get(i) == Some(&b'*') && bytes.get(i + 1) == Some(&b'/')) {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        if b == b'"' || b == b'\'' {
            let quote = b;
            i += 1;
            while let Some(&c) = bytes.get(i) {
                if c == b'\\' {
                    i = (i + 2).min(len);
                    continue;
                }
                i += 1;
                if c == quote {
                    break;
                }
            }
            continue;
        }
        if b == b'{' {
            brace_depth = brace_depth.saturating_add(1);
            i += 1;
            continue;
        }
        if b == b'}' {
            brace_depth = brace_depth.saturating_sub(1);
            i += 1;
            continue;
        }
        if brace_depth == 0 && (b.is_ascii_alphabetic() || b == b'_') {
            let start = i;
            while bytes
                .get(i)
                .is_some_and(|&c| c.is_ascii_alphanumeric() || c == b'_')
            {
                i += 1;
            }
            if src.get(start..i) == Some("main") {
                let mut k = i;
                while bytes.get(k).is_some_and(u8::is_ascii_whitespace) {
                    k += 1;
                }
                if bytes.get(k) == Some(&b'(') {
                    let mut pdepth = 1_usize;
                    k += 1;
                    while let Some(&pc) = bytes.get(k) {
                        if pc == b'(' {
                            pdepth += 1;
                        } else if pc == b')' {
                            pdepth -= 1;
                            if pdepth == 0 {
                                k += 1;
                                break;
                            }
                        }
                        k += 1;
                    }
                    while bytes.get(k).is_some_and(u8::is_ascii_whitespace) {
                        k += 1;
                    }
                    if bytes.get(k) == Some(&b'{') {
                        return true;
                    }
                }
            }
            continue;
        }
        i += 1;
    }
    false
}

/// C header and async-signal-safe `SIGTERM` / `COB_STACKTRACE` state declarations for `cobc -x` binaries.
const SIGTERM_SHIM_C_PREFIX: &str = include_str!("sigterm_shim_prefix.c");

/// C implementation of async-signal-safe `SIGTERM` handler and `coblang_rt_m13_debug_prepare` frame tracker.
const SIGTERM_SHIM_C_CORE: &str = include_str!("sigterm_shim_core.c");

/// Resolves the default [`coblang_common::SourceFormat`] for `parsed`, defaulting `cobc` and pre-2002 standards to `Fixed`.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
#[must_use]
const fn effective_initial_format(parsed: &ParsedDriverInvocation) -> coblang_common::SourceFormat {
    if (matches!(parsed.flavor, DriverFlavor::Cobc)
        || (matches!(parsed.flavor, DriverFlavor::Coblang)
            && parsed.dialect.is_cobol85_or_earlier()))
        && matches!(parsed.format, coblang_common::SourceFormat::Auto)
    {
        coblang_common::SourceFormat::Fixed
    } else {
        parsed.format
    }
}

/// Emits `cobc`'s default `-Wmissing-newline` warning when `src_text` is non-empty and lacks a trailing LF.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `src_text` - Raw source file text.
/// * `file_id` - Root [`coblang_common::FileId`] for the unit.
/// * `sink` - Mutable [`DiagnosticSink`].
fn emit_cobc_missing_newline_if_needed(
    parsed: &ParsedDriverInvocation,
    src_text: &str,
    file_id: coblang_common::FileId,
    sink: &mut DiagnosticSink,
) {
    let suppress_missing_nl = parsed
        .extra_flags
        .iter()
        .rev()
        .find_map(|f| match f.as_str() {
            "-Wno-missing-newline" => Some(true),
            "-Wmissing-newline" => Some(false),
            _ => None,
        })
        .unwrap_or(false);
    if parsed.flavor != DriverFlavor::Cobc
        || src_text.is_empty()
        || src_text.ends_with('\n')
        || suppress_missing_nl
        || sink
            .diagnostics()
            .iter()
            .any(|d| d.message == "line not terminated by a newline")
    {
        return;
    }
    let span = coblang_common::SourceSpan::new(
        file_id,
        coblang_common::ByteOffset::new(0),
        coblang_common::ByteLength::new(1),
        coblang_common::ExpansionId::ROOT,
    );
    sink.emit(Diagnostic::warning(
        DiagnosticCode::W0005SourceLayout,
        coblang_diag::WarningGroup::ColumnOverflow,
        Some(span),
        String::from("line not terminated by a newline"),
    ));
}

/// Collects `(file_basename, 1_based_line)` entries whose source text contains `CONTINUE` + `AFTER`.
///
/// # Arguments
///
/// * `disp_name` - Display source filename.
/// * `src_text` - Raw unit source text.
#[must_use]
fn collect_continue_after_lines(disp_name: &str, src_text: &str) -> Vec<(String, u32)> {
    let base = disp_name.rsplit(['/', BS]).next().unwrap_or(disp_name);
    let mut out = Vec::new();
    for (idx, line) in src_text.lines().enumerate() {
        let upper = line.to_ascii_uppercase();
        if upper.contains("CONTINUE") && upper.contains("AFTER") {
            let ln = u32::try_from(idx.saturating_add(1)).unwrap_or(1);
            out.push((String::from(base), ln));
        }
    }
    out
}

/// Monotonic counter disambiguating temporary C constructor shim files across parallel threads.
static CTOR_SHIM_SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Emits and compiles a tiny C constructor object when `-fcallfh=<handler>` (other than `EXTFH`),
/// `-fimplicit-init`, or `cobc -x` `SIGTERM` stacktrace handling is active.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Working directory.
/// * `continue_after_lines` - `(file_basename, line)` pairs for `CONTINUE AFTER` statements.
/// * `link_objects` - Accumulated linker object inputs.
/// * `scratch_objects` - Accumulated temporary `.o` files to remove after linking.
///
/// # Errors
///
/// Propagates temporary `.c` write or `cc` object compilation errors.
fn stage_runtime_ctor_shim_if_needed(
    parsed: &ParsedDriverInvocation,
    env_vars: &[(String, String)],
    cwd: &Path,
    continue_after_lines: &[(String, u32)],
    link_objects: &mut Vec<PathBuf>,
    scratch_objects: &mut Vec<PathBuf>,
) -> Result<()> {
    if !matches!(
        parsed.mode,
        CompilationMode::BuildExecutable | CompilationMode::CompileModule
    ) {
        return Ok(());
    }
    let wasm_kind_opt = parsed
        .target_triple_override()
        .and_then(|t| WasmTargetTripleKind::parse_triple(t).ok());
    let need_sigterm = parsed.flavor == DriverFlavor::Cobc
        && parsed.mode == CompilationMode::BuildExecutable
        && wasm_kind_opt.is_none();
    let mut callfh_sym: Option<&str> = None;
    let mut implicit_init = false;
    for flag in &parsed.extra_flags {
        if let Some(val) = flag.strip_prefix("-fcallfh=") {
            let vt = val.trim().trim_matches(|c| c == '"' || c == '\'');
            callfh_sym = (!vt.is_empty()).then_some(vt);
        } else if flag == "-fimplicit-init" {
            implicit_init = true;
        } else if flag == "-fno-implicit-init" {
            implicit_init = false;
        }
    }
    let custom_callfh = callfh_sym.filter(|sym| {
        !sym.eq_ignore_ascii_case("EXTFH")
            && !sym.eq_ignore_ascii_case("COB_EXTFH")
            && sym.bytes().enumerate().all(|(i, b)| {
                b == b'_'
                    || (if i == 0 {
                        b.is_ascii_alphabetic()
                    } else {
                        b.is_ascii_alphanumeric()
                    })
            })
    });
    if !need_sigterm && custom_callfh.is_none() && !implicit_init {
        return Ok(());
    }
    let c_code = format_portable_ctor_shim_c_source(
        need_sigterm,
        continue_after_lines,
        custom_callfh,
        ImplicitInitRegistration::from_bool(implicit_init),
    );

    let pid = std::process::id();
    let seq = CTOR_SHIM_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_c = cwd.join(format!("__coblang_ctor_{pid}_{seq}.c"));
    let tmp_o = cwd.join(format!("__coblang_ctor_{pid}_{seq}.o"));
    std::fs::write(&tmp_c, c_code.as_bytes())?;
    let compile_res = compile_c_companion_object(&tmp_c, &tmp_o, parsed, env_vars, cwd);
    let _ignored = std::fs::remove_file(&tmp_c);
    compile_res?;
    link_objects.push(tmp_o.clone());
    scratch_objects.push(tmp_o);
    Ok(())
}

/// Whether `-fimplicit-init` registration should be emitted into the portable constructor C shim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImplicitInitRegistration {
    /// Omit `coblang_rt_set_implicit_init(1)`.
    Disabled,
    /// Emit `coblang_rt_set_implicit_init(1)` in `__coblang_ctor_shim`.
    Enabled,
}

impl ImplicitInitRegistration {
    /// Classifies `-fimplicit-init` boolean flag into [`ImplicitInitRegistration`].
    ///
    /// # Arguments
    ///
    /// * `enabled` - `true` when `-fimplicit-init` is active.
    #[must_use]
    pub const fn from_bool(enabled: bool) -> Self {
        if enabled {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }
}

/// Renders portable C17 source registering `__coblang_ctor_shim` via `.CRT$XCU` on MSVC and `__attribute__((constructor))` on GCC/Clang.
///
/// # Arguments
///
/// * `need_sigterm` - Whether to include the `SIGTERM` / `SetConsoleCtrlHandler` stacktrace shim.
/// * `continue_after_lines` - `(file_basename, line)` pairs for `CONTINUE AFTER` statements.
/// * `custom_callfh` - Optional validated `-fcallfh=<sym>` identifier.
/// * `implicit_init` - Whether `-fimplicit-init` constructor registration is active.
#[must_use]
pub fn format_portable_ctor_shim_c_source(
    need_sigterm: bool,
    continue_after_lines: &[(String, u32)],
    custom_callfh: Option<&str>,
    implicit_init: ImplicitInitRegistration,
) -> String {
    let is_implicit_init = implicit_init == ImplicitInitRegistration::Enabled;
    let mut c_code = String::new();
    if need_sigterm {
        c_code.push_str(SIGTERM_SHIM_C_PREFIX);
        for (file, line) in continue_after_lines {
            let esc = file.replace('\\', "\\\\").replace('"', "\\\"");
            let _ignored = writeln!(c_code, "    {{\"{esc}\", {line}}},");
        }
        c_code.push_str(SIGTERM_SHIM_C_CORE);
    }
    if let Some(fh) = custom_callfh {
        c_code.push_str("extern int ");
        c_code.push_str(fh);
        c_code.push_str("(unsigned char *, void *);\nextern void coblang_rt_register_callfh(int (*)(unsigned char *, void *));\n");
    }
    if is_implicit_init {
        c_code.push_str("extern void coblang_rt_set_implicit_init(int);\n");
    }
    c_code.push_str("#ifdef _MSC_VER\nstatic void __cdecl __coblang_ctor_shim(void);\n#pragma section(\".CRT$XCU\", read)\n#ifdef _M_IX86\n__pragma(comment(linker, \"/include:___coblang_ctor_ptr\"))\n#else\n__pragma(comment(linker, \"/include:__coblang_ctor_ptr\"))\n#endif\n__declspec(allocate(\".CRT$XCU\")) void (__cdecl *__coblang_ctor_ptr)(void) = __coblang_ctor_shim;\nstatic void __cdecl __coblang_ctor_shim(void) {\n#else\n__attribute__((constructor)) static void __coblang_ctor_shim(void) {\n#endif\n");
    if need_sigterm {
        c_code.push_str("    __coblang_sigterm_init();\n");
    }
    if let Some(fh) = custom_callfh {
        c_code.push_str("    coblang_rt_register_callfh(");
        c_code.push_str(fh);
        c_code.push_str(");\n");
    }
    if is_implicit_init {
        c_code.push_str("    coblang_rt_set_implicit_init(1);\n");
    }
    c_code.push_str("}\n");
    c_code
}

/// Resolves single-file stage outputs (`.c`, `.s`, `.o`, `.ll`), mapping `"-"` to stem `"a"`.
///
/// # Arguments
///
/// * `cwd` - Working directory.
/// * `input` - Input file path or `"-"`.
/// * `explicit_out` - Cleaned `-o` CLI path if provided.
/// * `default_ext` - Default extension (`"c"`, `"s"`, `"o"`, `"ll"`).
#[must_use]
fn resolve_stage_output_path(
    cwd: &Path,
    input: &str,
    explicit_out: Option<&str>,
    default_ext: &str,
) -> PathBuf {
    let stem_path = if input == "-" {
        Path::new("a.cob")
    } else {
        Path::new(input)
    };
    if let Some(out_s) = explicit_out
        && out_s.ends_with(['/', BS])
    {
        let dir = cwd.join(out_s.trim_end_matches(['/', BS]));
        let _ignored = std::fs::create_dir_all(&dir);
    }
    resolve_output_path(cwd, stem_path, explicit_out, default_ext)
}

/// Writes textual IR (`--emit-mlir`, `--emit-mlir-llvm`, `-emit-llvm`) to `-o` or `stdout`.
///
/// # Arguments
///
/// * `cwd` - Working directory.
/// * `primary_input` - Primary COBOL source file.
/// * `output_arg` - Optional `-o` CLI value.
/// * `default_ext` - Default extension when writing a file (`"mlir"` or `"ll"`).
/// * `text` - Rendered IR text.
/// * `stdout` - Output stream when `-o -` or no `-o` on `--emit-mlir*`.
///
/// # Errors
///
/// Propagates file write errors when emitting IR to disk.
fn write_textual_ir_output(
    cwd: &Path,
    primary_input: &str,
    output_arg: Option<&str>,
    default_ext: &str,
    text: &str,
    stdout: &mut dyn Write,
) -> Result<()> {
    let cleaned = output_arg.map(clean_test_output_arg);
    match cleaned.as_deref() {
        Some("-") => {
            stdout.write_all(text.as_bytes())?;
        }
        None if default_ext == "mlir" => {
            stdout.write_all(text.as_bytes())?;
        }
        other => {
            let out_path = resolve_stage_output_path(cwd, primary_input, other, default_ext);
            ensure_parent_dir(&out_path)?;
            std::fs::write(out_path, text.as_bytes())?;
        }
    }
    Ok(())
}

/// Frontend bundle returned for one successfully analyzed COBOL compilation unit.
struct FrontendUnitBundle {
    /// Populated source map.
    source_map: SourceMap,
    /// Populated symbol interner.
    interner: SymbolInterner,
    /// Typechecked HIR module.
    resolved_hir: ResolvedHirModule,
    /// Ordered copybooks included during preprocessing (for `-MD`).
    copybooks: Vec<String>,
    /// `(file_basename, line)` pairs for `CONTINUE AFTER` statements.
    continue_after_lines: Vec<(String, u32)>,
}

/// Shared driver, preprocessor, and ambient environment context for lowering a COBOL unit to HIR.
#[derive(Clone, Copy)]
struct FrontendLoweringEnv<'a> {
    /// Parsed driver CLI options.
    parsed: &'a ParsedDriverInvocation,
    /// Preprocessor configuration.
    pp_cfg: &'a PreprocessConfig<'a>,
    /// Resolved driver configs.
    configs: &'a ResolvedDriverConfigs,
    /// Ambient `(KEY, VALUE)` environment variables for `>>DEFINE ... AS PARAMETER`.
    env_vars: &'a [(String, String)],
    /// Working directory.
    cwd: &'a Path,
    /// Optional `stdin` bytes.
    stdin_buf: Option<&'a [u8]>,
}

/// Runs preprocessor, `--include` validation, parser, listing emission, and semantic HIR lowering.
///
/// # Arguments
///
/// * `env` - Shared [`FrontendLoweringEnv`] driver, preprocessor, and ambient environment context.
/// * `input` - Source file path relative to `env.cwd` (or `"-"`).
/// * `is_primary_main` - Whether this unit is the primary executable entry point (`-x` first COBOL input).
/// * `stdout` - Output stream receiving `>>DISPLAY` compile-time messages.
/// * `stderr` - Diagnostic output writer.
///
/// # Errors
///
/// Propagates source loading, preprocessing, parsing, HIR lowering, listing, or sidecar write errors.
fn frontend_source_to_hir(
    env: &FrontendLoweringEnv<'_>,
    input: &str,
    is_primary_main: bool,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<Option<FrontendUnitBundle>> {
    let FrontendLoweringEnv {
        parsed,
        pp_cfg,
        configs,
        env_vars,
        cwd,
        stdin_buf,
    } = *env;
    let mut source_map = SourceMap::with_limits(
        MAX_DRIVER_FILES,
        MAX_DRIVER_SOURCE_BYTES,
        MAX_DRIVER_EXPANSIONS,
    );
    let interner = SymbolInterner::with_limit(MAX_DRIVER_SYMBOLS);
    let mut sink = DiagnosticSink::new(configs.warning_policy.clone(), 100);

    let (disp_name, caller_dir, src_text) =
        load_cobol_unit_source(input, cwd, stdin_buf, configs.dialect_cfg.input_codepage)?;
    preprocess_source_file_with_env(
        PreprocessSourceInput::new(&disp_name, &caller_dir, &src_text),
        pp_cfg,
        env_vars,
        PreprocessLimits::default(),
        &mut source_map,
        &mut sink,
    )
    .and_then(|mut unit| {
        maybe_lower_unit_exec_blocks(&mut unit, configs, &mut source_map)?;
        emit_cobc_missing_newline_if_needed(parsed, &src_text, unit.root_file_id, &mut sink);
        for msg in &unit.cdf_env.display_messages {
            let _ignored = writeln!(stdout, "{msg}");
        }
        let copybooks = collect_ordered_copybooks(&source_map, unit.root_file_id.as_u32(), cwd);
        let continue_after_lines = collect_continue_after_lines(&disp_name, &src_text);
        let line_count = u32::try_from(src_text.lines().count()).unwrap_or(0);
        let empty_eof = if unit.tokens.is_empty() {
            let only_lexical_errors = sink
                .diagnostics()
                .iter()
                .filter(|d| d.severity == coblang_common::DiagnosticSeverity::Error)
                .all(|d| d.code == DiagnosticCode::E0002Lexical);
            if !sink.has_errors() || only_lexical_errors {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0003Syntax,
                    None,
                    String::from("PROGRAM-ID header missing"),
                ));
            }
            Some((disp_name.as_str(), line_count.saturating_add(1)))
        } else {
            None
        };

        let cli_lbl = effective_cli_label(parsed, flavor_label(parsed.flavor));
        if !validate_c_include_headers(parsed, &unit.tokens, cwd, cli_lbl, stderr) {
            return Ok(None);
        }

        lower_parsed_frontend_unit(
            parsed,
            configs,
            is_primary_main,
            (&disp_name, empty_eof, &unit),
            (source_map, interner, sink),
            (copybooks, continue_after_lines),
            (cwd, stderr),
        )
    })
}

/// Parses and lowers a preprocessed unit to [`FrontendUnitBundle`], emitting listings and `-save-temps` sidecars.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `configs` - Resolved driver configs.
/// * `is_primary_main` - Whether this unit is the primary executable entry point.
/// * `unit_ctx` - `(disp_name, empty_eof, unit)` preprocessed unit metadata.
/// * `frontend_maps` - `(source_map, interner, sink)` owned frontend tables.
/// * `extra_meta` - `(copybooks, continue_after_lines)` collected preprocessor metadata.
/// * `cwd_err` - `(cwd, stderr)` working directory and diagnostic stream.
///
/// # Errors
///
/// Propagates listing write, `-save-temps` sidecar write, or interner capacity errors.
fn lower_parsed_frontend_unit(
    parsed: &ParsedDriverInvocation,
    configs: &ResolvedDriverConfigs,
    is_primary_main: bool,
    unit_ctx: (&str, Option<(&str, u32)>, &coblang_pp::PreprocessedUnit),
    frontend_maps: (SourceMap, SymbolInterner, DiagnosticSink),
    extra_meta: (Vec<String>, Vec<(String, u32)>),
    cwd_err: (&Path, &mut dyn Write),
) -> Result<Option<FrontendUnitBundle>> {
    let (disp_name, empty_eof, unit) = unit_ctx;
    let (source_map, mut interner, mut sink) = frontend_maps;
    let (copybooks, continue_after_lines) = extra_meta;
    let (cwd, stderr) = cwd_err;
    parse_preprocessed_unit(unit, &configs.dialect_cfg, &mut interner, &mut sink).and_then(
        |group| {
            if is_primary_main
                && let Some(coblang_syntax::ast::CompilationUnit::Program(prog)) =
                    group.units.first()
                && let Some(ret_sp) = prog.procedure.header.returning_omitted
            {
                coblang_sema::symbols::validate_main_program_returning_omitted(
                    coblang_sema::symbols::ProgramEntryRole::ExecutableMain,
                    coblang_sema::symbols::ReturningHeaderClause::Omitted,
                    ret_sp,
                    &mut sink,
                );
            }
            let hir_res = if is_primary_main {
                let mut main_dialect = configs.dialect_cfg.clone();
                main_dialect
                    .driver_flags
                    .set(coblang_diag::DriverDialectFlag::ExecutableMain, true);
                lower_compilation_group(&group, &main_dialect, &mut interner, &mut sink)
            } else {
                lower_compilation_group(&group, &configs.dialect_cfg, &mut interner, &mut sink)
            };

            if let Some(req) = &configs.listing_req {
                let rendered_lst = render_compiler_listing_with_sources(
                    disp_name,
                    &unit.root_lines,
                    &unit.tokens,
                    Some(&source_map),
                    configs.dialect_cfg.tab_width,
                    &sink,
                    req.options,
                );
                std::fs::write(cwd.join(&req.path), rendered_lst)?;
            }

            render_diagnostics_with_caret(parsed, &source_map, &sink, cwd, empty_eof).and_then(
                |diag_text| {
                    if !diag_text.is_empty() {
                        let _ignored = stderr.write_all(diag_text.as_bytes());
                    }
                    if sink.has_errors() {
                        return Ok(None);
                    }
                    let c_labels = format_gen_c_labels_comment(parsed, &group, &interner);
                    emit_save_temps_sidecars(
                        parsed,
                        cwd,
                        disp_name,
                        &unit.tokens,
                        &c_labels,
                        true,
                    )?;
                    hir_res.map(|resolved_hir| {
                        Some(FrontendUnitBundle {
                            source_map,
                            interner,
                            resolved_hir,
                            copybooks,
                            continue_after_lines,
                        })
                    })
                },
            )
        },
    )
}

/// Disambiguates duplicate `PROGRAM-ID` entry symbols across multi-file compilations (`syn_misc/0163`).
///
/// # Arguments
///
/// * `resolved_hir` - Mutable resolved HIR module.
/// * `interner` - Mutable symbol interner.
/// * `seen_entries` - Uppercase entry symbols already emitted by earlier input files.
/// * `unit_idx` - 0-based COBOL input index.
///
/// # Errors
///
/// Returns [`CoblangError`] if the symbol interner capacity is exceeded.
fn disambiguate_multi_unit_entries(
    resolved_hir: &mut ResolvedHirModule,
    interner: &mut SymbolInterner,
    seen_entries: &mut BTreeSet<String>,
    unit_idx: usize,
) -> Result<()> {
    resolved_hir.0.programs.iter_mut().try_for_each(|prog| {
        let upper = interner
            .resolve_canonical(prog.name)
            .unwrap_or("PROG")
            .to_ascii_uppercase();
        if seen_entries.insert(upper.clone()) {
            Ok(())
        } else {
            interner
                .intern(&format!("{upper}__UNIT{unit_idx}"))
                .map(|renamed| prog.name = renamed)
        }
    })
}

/// Staged object files, temporary scratch `.o` paths, and exported WASM C-ABI symbols accumulated across [`run_codegen_mode`].
#[derive(Default)]
struct LinkStagingState {
    /// Ordered linker object/archive inputs.
    link_objects: Vec<PathBuf>,
    /// Temporary `.o` paths removed after linking unless `-save-temps` is active.
    scratch_objects: Vec<PathBuf>,
    /// Defined user-facing C-ABI function symbols collected from translated LLVM modules for WASM reactor `--export`.
    wasm_c_exports: Vec<String>,
    /// Whether targeting `wasm{32,64}-unknown-unknown` (without `--emit-js-glue`) with `crt1-command.o` staged.
    has_freestanding_crt1_cmd: bool,
}

/// Probes whether `parsed` targets freestanding `wasm{32,64}-unknown-unknown` (without `--emit-js-glue`)
/// and has `crt1-command.o` available in the discovered WebAssembly sysroot.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Working directory.
#[must_use]
fn probe_freestanding_crt1_command(
    parsed: &ParsedDriverInvocation,
    env_vars: &[(String, String)],
    cwd: &Path,
) -> bool {
    if parsed.emit_js_glue_request().is_some() {
        return false;
    }
    let Some(wk) = parsed
        .target_triple_override()
        .and_then(|t| WasmTargetTripleKind::parse_triple(t).ok())
    else {
        return false;
    };
    if !matches!(
        wk,
        WasmTargetTripleKind::Wasm32UnknownUnknown | WasmTargetTripleKind::Wasm64UnknownUnknown
    ) {
        return false;
    }
    let env_lookup = |key: &str| {
        env_vars
            .iter()
            .rfind(|(ek, _)| ek == key)
            .map(|(_, ev)| ev.clone())
            .or_else(|| std::env::var(key).ok())
    };
    let explicit_sysroot = parsed.wasm_sysroot_override().map(|p| cwd.join(p));
    let exe_path = std::env::current_exe().ok();
    discover_wasm_sysroot(
        wk,
        parsed.resolve_lto_mode(),
        explicit_sysroot.as_deref(),
        exe_path.as_deref(),
        &env_lookup,
        &HostWasmFsProbe,
    )
    .is_ok_and(|sys| sys.crt1_command_obj.is_some())
}

/// Selects the effective [`WasmExecutionModel`] for `target_kind`, promoting freestanding `-x` / `--job`
/// builds to [`WasmExecutionModel::WasiCommand`] when `crt1-command.o` is staged and `--emit-js-glue` is absent.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `target_kind` - Target [`WasmTargetTripleKind`].
/// * `sysroot` - Discovered [`coblang_codegen::DiscoveredWasmSysroot`].
#[must_use]
fn resolve_effective_wasm_exec_model(
    parsed: &ParsedDriverInvocation,
    target_kind: WasmTargetTripleKind,
    sysroot: &coblang_codegen::DiscoveredWasmSysroot,
) -> WasmExecutionModel {
    let has_freestanding_crt1_cmd = matches!(
        target_kind,
        WasmTargetTripleKind::Wasm32UnknownUnknown | WasmTargetTripleKind::Wasm64UnknownUnknown
    ) && parsed.emit_js_glue_request().is_none()
        && sysroot.crt1_command_obj.is_some();
    let force_main = is_force_main_requested(parsed, has_freestanding_crt1_cmd);
    let is_module = parsed.mode == CompilationMode::CompileModule && !force_main;
    if has_freestanding_crt1_cmd && !is_module {
        WasmExecutionModel::WasiCommand
    } else {
        WasmExecutionModel::default_for_target(target_kind, is_module)
    }
}

/// Returns `true` when `-main` was explicitly passed or `--job` (`-j`) is executing on a command-capable WASM target.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `has_freestanding_crt1_cmd` - Whether freestanding `crt1-command.o` is staged.
#[must_use]
fn is_force_main_requested(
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
fn run_codegen_mode(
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
        if let Some(dep_spec) = &parsed.dependency_spec {
            md_rules.push_str(&format_makefile_rule(dep_spec, input, &bundle.copybooks));
        }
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
fn emit_codegen_dependency_rules_if_needed(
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
fn select_unit_main_entry_mode(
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
fn lower_and_stage_unit(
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
fn run_compiled_job(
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
        return resolve_runtime_lib_dir(env_vars).and_then(|rt_dir| {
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
fn stage_translated_llvm_unit(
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
fn finalize_link_if_needed(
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

/// Per-unit working directory, source path, ordinal, and target triple context for [`emit_or_stage_llvm_artifact`].
#[derive(Debug, Clone, Copy)]
struct LlvmArtifactUnitCtx<'a> {
    /// Working directory.
    cwd: &'a Path,
    /// Input file path.
    input: &'a str,
    /// 1-based COBOL unit ordinal.
    cobol_idx: usize,
    /// Target triple.
    triple: &'a str,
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
fn emit_or_stage_llvm_artifact(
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

/// Resolves the directory containing `libcoblang_rt.{dylib,so}` using `env_vars` and workspace target paths.
///
/// # Arguments
///
/// * `env_vars` - Environment `(KEY, VALUE)` pairs (`COBLANG_RT_LIB_DIR`).
///
/// # Errors
///
/// Returns [`CoblangError::LinkerInvocation`] when `libcoblang_rt` cannot be located.
fn resolve_runtime_lib_dir(env_vars: &[(String, String)]) -> Result<PathBuf> {
    let raw_override = match env_vars.iter().find(|(k, _)| k == "COBLANG_RT_LIB_DIR") {
        Some((_, v)) => Some(v.clone()),
        None => std::env::var("COBLANG_RT_LIB_DIR").ok(),
    };
    if let Some(ov) = raw_override.as_deref().filter(|v| !v.is_empty()) {
        return locate_runtime_lib_dir(Some(Path::new(ov)), None, &[]);
    }
    let exe_path = std::env::current_exe().ok();
    let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
    let workspace_target = vec![
        root.join("target/debug"),
        root.join("target/release"),
        root.join("target/llvm-cov-target/debug"),
    ];

    locate_runtime_lib_dir(None, exe_path.as_deref(), &workspace_target)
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
fn link_compiled_objects(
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
fn link_compiled_objects(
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
fn resolve_wasm_extra_libs_and_objs(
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
fn resolve_wasm_link_output_path(parsed: &ParsedDriverInvocation, cwd: &Path) -> PathBuf {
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
fn link_wasm_objects(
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
fn postprocess_linked_wasm_output(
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
fn default_object_extension(triple: &str) -> &'static str {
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
fn resolve_preprocess_output_path(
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
fn clean_test_output_arg(raw: &str) -> String {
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
fn build_fs_resolver(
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
fn apply_cobcrun_module_arg(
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

/// Parsed `cobcrun` configuration ready for dynamic execution.
struct CobcrunReadyPlan {
    /// Modules/DSOs to preload with `RTLD_GLOBAL`.
    preloads: Vec<String>,
    /// Ordered module search directories.
    search_dirs: Vec<PathBuf>,
    /// Explicit `-c <file>` / `--config=<file>` path if supplied on CLI.
    explicit_cfg: Option<String>,
    /// Whether `--runtime-conf` / `-r` was requested.
    show_runtime_conf: bool,
    /// Optional primary target program or DSO name.
    target: Option<String>,
    /// Trailing program arguments.
    trailing_args: Vec<String>,
}

/// Result of parsing `cobcrun` CLI flags.
enum CobcrunParseOutcome {
    /// Immediate short-circuit exit code (`0` for `--version`/`--help`/`--info`, `1` for CLI error).
    ShortCircuit(u8),
    /// Parsed options ready for runtime config validation and execution.
    Ready(CobcrunReadyPlan),
}

/// Parses `cobcrun` CLI flags (`-M`, `-c`, `-q`, `-v`, `--version`, `--help`, `--info`, `--runtime-conf`).
///
/// # Arguments
///
/// * `args` - CLI arguments excluding `argv[0]`.
/// * `cwd` - Working directory.
/// * `stdout` - Output stream for banners.
/// * `stderr` - Error stream for option diagnostics.
fn parse_cobcrun_options(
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
fn has_runtime_cfg_extension(name: &str) -> bool {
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
fn merge_evaluated_runtime_cfg(eval_cfg: EvaluatedRuntimeConfig, plan: &mut CobcrunReadyPlan) {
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
fn normalize_cobcrun_positional_target(plan: &mut CobcrunReadyPlan, cwd: &Path) {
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
fn dispatch_native_cobcrun_session(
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
fn execute_out_of_process_cobcrun_session(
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
fn try_execute_wasm_cobcrun(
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
fn warn_missing_wasm_cobcrun_preloads(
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

/// Collects and filters staged `<cwd>/.wasm_objs/*.o` objects eligible for a `cobcrun` launch.
///
/// Returns `Ok(None)` when no `.wasm_objs` objects exist at all, `Err(())` when `target_name` is
/// absent from both disk and configured preloads (after writing the standard error message), or
/// `Ok(Some(objs))` with sorted linkable `.o` paths.
///
/// # Arguments
///
/// * `target_name` - Requested COBOL entry or module name.
/// * `plan` - Parsed [`CobcrunReadyPlan`].
/// * `cwd` - Sandbox working directory.
/// * `stderr` - Error stream.
///
/// # Errors
///
/// Returns `Err(())` when validation, decoding, or execution fails.
fn collect_filtered_wasm_cobcrun_objs(
    target_name: &str,
    plan: &CobcrunReadyPlan,
    cwd: &Path,
    stderr: &mut dyn Write,
) -> std::result::Result<Option<Vec<PathBuf>>, ()> {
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
        return Err(());
    }
    if objs.is_empty() {
        return Ok(None);
    }
    objs.sort();
    Ok(Some(objs))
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
fn try_execute_wasm_cobcrun_with_staged_objs(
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
        Ok(Some(list)) => list,
        Ok(None) => return None,
        Err(()) => return Some(1),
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
fn collect_sandbox_wasm_objs(cwd: &Path, excluded_stems: &[String]) -> Vec<String> {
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
fn set_wasm_launcher_permissions(exe_path: &Path) -> std::io::Result<()> {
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
fn wrap_wasm_executable_as_launcher(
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
/// [`execute_wasm_shell_cobc_wrapper`], returning the `-x` executable path to wrap as a launcher if any.
///
/// # Arguments
///
/// * `inv` - Parsed [`ParsedDriverInvocation`].
/// * `user_args` - User `cobc` CLI arguments.
/// * `cwd` - Sandbox working directory.
/// * `forwarded` - Mutable compiler argument vector.
#[must_use]
fn prepare_wasm_shell_forwarded_args(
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

/// Handles `_coblang_bin/cobc` (`--wasm-shell-wrapper <triple> <sysroot> <exec_script> [args...]`)
/// inside WebAssembly cross-target Autotest `.at` shell-driver sandboxes.
///
/// # Arguments
///
/// * `args` - Full CLI vector starting with `"--wasm-shell-wrapper"`.
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Sandbox working directory.
/// * `stdin` - Standard input stream.
/// * `stdout` - Output stream.
/// * `stderr` - Error stream.
///
/// # Errors
///
/// Propagates CLI parse or filesystem wrapper errors.
fn execute_wasm_shell_cobc_wrapper(
    args: &[String],
    env_vars: &[(String, String)],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<CobolExitCode> {
    let triple = args.get(1).map_or("wasm32-wasip1", String::as_str);
    let sysroot = args.get(2).map_or("", String::as_str);
    let exec_script = args.get(3).map_or("coblang-wasm-exec", String::as_str);
    let user_args = args.get(4..).unwrap_or(&[]);

    let is_info_only = user_args.is_empty()
        || parse_driver_args(DriverFlavor::Cobc, user_args)
            .is_ok_and(|probed| probed.query.is_some());
    if is_info_only {
        return execute_compiler_driver_typed_with_stdin(
            DriverFlavor::Cobc,
            user_args,
            env_vars,
            cwd,
            stdin,
            stdout,
            stderr,
        );
    }

    let mut forwarded = vec![format!("--target={triple}")];
    if !sysroot.is_empty() {
        forwarded.push(format!("--wasm-sysroot={sysroot}"));
    }
    let wrap_target = if let Ok(inv) = parse_driver_args(DriverFlavor::Cobc, user_args) {
        prepare_wasm_shell_forwarded_args(&inv, user_args, cwd, &mut forwarded)
    } else {
        forwarded.extend(user_args.iter().cloned());
        None
    };

    let code = execute_compiler_driver_typed_with_stdin(
        DriverFlavor::Cobc,
        &forwarded,
        env_vars,
        cwd,
        stdin,
        stdout,
        stderr,
    )?;
    if code == CobolExitCode::SUCCESS
        && let Some(exe_p) = wrap_target
    {
        wrap_wasm_executable_as_launcher(&exe_p, exec_script, triple, sysroot, user_args)?;
    }
    Ok(code)
}

/// Lazily relinks `wasm_path` when newer or additional `.wasm_objs/*.o` modules were compiled after `-x`.
///
/// # Arguments
///
/// * `wasm_s` - String path to `<exe>.__coblang.wasm`.
/// * `wasm_path` - Path to `<exe>.__coblang.wasm`.
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Sandbox working directory.
fn maybe_relink_wasm_shell_executable(
    wasm_s: &str,
    wasm_path: &Path,
    env_vars: &[(String, String)],
    cwd: &Path,
) {
    let relink_path = PathBuf::from(wasm_s.strip_suffix(".__coblang.wasm").map_or_else(
        || format!("{wasm_s}.relink"),
        |b| format!("{b}.__coblang.relink"),
    ));
    let Ok(relink_txt) = std::fs::read_to_string(&relink_path) else {
        return;
    };
    let Ok(wasm_mtime) = std::fs::metadata(wasm_path).and_then(|m| m.modified()) else {
        return;
    };
    let mut lines = relink_txt.lines();
    let triple = lines
        .next()
        .and_then(crate::wasm_runtime::rpc_hex_decode)
        .map_or_default(|b| String::from_utf8_lossy(&b).into_owned());
    let sysroot = lines
        .next()
        .and_then(crate::wasm_runtime::rpc_hex_decode)
        .map_or_default(|b| String::from_utf8_lossy(&b).into_owned());
    let recorded_count = lines
        .next()
        .and_then(crate::wasm_runtime::rpc_hex_decode)
        .and_then(|b| String::from_utf8_lossy(&b).parse::<usize>().ok())
        .unwrap_or(0);
    let orig_args: Vec<String> = lines
        .filter_map(crate::wasm_runtime::rpc_hex_decode)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .collect();
    if triple.is_empty() {
        return;
    }
    let mut cur_count = 0_usize;
    let mut has_newer_obj = false;
    for entry in std::fs::read_dir(cwd.join(".wasm_objs"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let p = entry.path();
        if p.extension().is_some_and(|ext| ext == "o") {
            cur_count += 1;
            if std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .is_ok_and(|t| t >= wasm_mtime)
            {
                has_newer_obj = true;
            }
        }
    }
    if !has_newer_obj && cur_count == recorded_count {
        return;
    }
    let stems: Vec<String> = parse_driver_args(DriverFlavor::Cobc, &orig_args)
        .ok()
        .map_or_default(|inv| {
            inv.inputs
                .iter()
                .filter_map(|s| {
                    if s == "-" {
                        Some("a")
                    } else {
                        Path::new(s).file_stem().and_then(|st| st.to_str())
                    }
                })
                .map(str::to_ascii_lowercase)
                .collect()
        });
    let mut r_args = vec![format!("--target={triple}"), String::from("-fno-wasm-opt")];
    if !sysroot.is_empty() {
        r_args.push(format!("--wasm-sysroot={sysroot}"));
    }
    r_args.extend(orig_args.clone());
    r_args.extend(collect_sandbox_wasm_objs(cwd, &stems));
    r_args.push(String::from("-o"));
    r_args.push(String::from(wasm_s));
    let mut out_b = Vec::new();
    let mut err_b = Vec::new();
    let _ignored = execute_compiler_driver(
        DriverFlavor::Cobc,
        &r_args,
        env_vars,
        cwd,
        &mut out_b,
        &mut err_b,
    );
    let mut new_body = format!(
        "{}\n{}\n{}\n",
        crate::wasm_runtime::rpc_hex_encode(triple.as_bytes()),
        crate::wasm_runtime::rpc_hex_encode(sysroot.as_bytes()),
        crate::wasm_runtime::rpc_hex_encode(cur_count.to_string().as_bytes())
    );
    for arg in &orig_args {
        new_body.push_str(&crate::wasm_runtime::rpc_hex_encode(arg.as_bytes()));
        new_body.push('\n');
    }
    let _ignored = std::fs::write(&relink_path, new_body.as_bytes());
}

/// Handles `_coblang_bin/coblang-wasm-exec` (`--wasm-run-cmd <wasm_path> <argv0> [guest_args...]`),
/// lazily relinking `<wasm_path>` if newer `.wasm_objs/*.o` modules were compiled after `-x`.
///
/// # Arguments
///
/// * `args` - Full CLI vector starting with `"--wasm-run-cmd"`.
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Sandbox working directory.
/// * `stderr` - Error stream for runtime launch failures.
fn execute_wasm_shell_run_cmd(
    args: &[String],
    env_vars: &[(String, String)],
    cwd: &Path,
    stderr: &mut dyn Write,
) -> u8 {
    let (Some(wasm_s), Some(argv0_s)) = (args.get(1), args.get(2)) else {
        return 1;
    };
    let wasm_path = PathBuf::from(wasm_s);
    let guest_args = args.get(3..).unwrap_or(&[]);
    maybe_relink_wasm_shell_executable(wasm_s, &wasm_path, env_vars, cwd);

    let eff_env: Vec<(String, String)> = if env_vars.is_empty() {
        std::env::vars().collect()
    } else {
        env_vars.to_vec()
    };
    let plan = WasmtimeInvocationPlan {
        wasm_path: &wasm_path,
        argv0: Some(argv0_s),
        guest_args,
        env_vars: &eff_env,
        cwd,
        invoke_export: None,
    };
    match execute_wasm_command_inherited(&plan) {
        Ok(code) => code,
        Err(err) => {
            let _ignored = write!(stderr, "libcob: error: {err}{LF}");
            1
        }
    }
}
