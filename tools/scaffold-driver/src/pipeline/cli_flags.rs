//! Cohesive `cli_flags` submodule for `pipeline`.

use super::cobcrun_loader::{build_fs_resolver, clean_test_output_arg};

use super::cobcrun_loader_part2::execute_wasm_shell_cobc_wrapper;

use super::compile_units::run_syntax_only_mode;

use super::native_link_and_shims::run_codegen_mode;

use super::preprocess_and_listing::{
    apply_conf_flag, apply_ebcdic_table_cli_flag, apply_fdump_cli_flag, apply_generic_f_flag,
    apply_invocation_encoding, parse_cli_define, run_dependency_only_mode,
    run_emit_c_intermediate_mode, run_preprocess_mode,
};

use super::{
    DriverFlagAccum, LF, ListingRequest, MAX_DRIVER_SOURCE_BYTES, ResolvedDriverConfigs, SQ,
    ValidatedInputOutcome,
};

use crate::cli_features::{render_driver_query, strip_return_path_wrapper};

use crate::runtime_conf::prevalidate_compiler_conf;

use crate::{
    DependencyEmissionMode, EXIT_CLI_USAGE, EXIT_INPUT_ERROR, ParsedDriverInvocation, flavor_label,
    parse_driver_args,
};

use coblang_common::{
    CoblangError, CobolExitCode, CompilationMode, DriverFlavor, Result, WasmFeatureProfile,
    WasmFeatureSet, WasmTargetTripleKind,
};

use coblang_diag::{DialectConfig, WarningPolicy};

use coblang_pp::{
    CdfValue, DebugLinePolicy, HeaderVisibility, ListingOptions, ListingSymbols, ListingWidth,
    MessageVisibility,
};

use std::io::{Read, Write};

use std::path::{Path, PathBuf};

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
pub(super) fn prevalidate_all_conf_flags(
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
pub(super) fn validate_and_read_inputs(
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
pub(super) fn format_top_level_cli_error(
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
pub(super) fn format_top_level_pipeline_error(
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
            if path == Path::new("<cli>") {
                let _ignored = write!(stderr, "configuration error:{LF}{message}{LF}");
            } else {
                let _ignored = write!(
                    stderr,
                    "configuration error:{LF}{}:{line}: {message}{LF}",
                    path.display()
                );
            }
        }
        _ => {
            let _ignored = write!(stderr, "{label}: error: {err}{LF}");
        }
    }
    EXIT_INPUT_ERROR
}

/// Emits `libcob` warnings when the highest-priority non-empty `TMPDIR`/`TMP`/`TEMP` variable is invalid.
///
/// # Arguments
///
/// * `env_vars` - Ambient environment pairs.
/// * `cwd` - Working directory.
/// * `stderr` - Diagnostic error writer.
pub(super) fn warn_invalid_temp_env(
    env_vars: &[(String, String)],
    cwd: &Path,
    stderr: &mut dyn Write,
) {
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
pub(super) fn ensure_default_charset_define(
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
pub(super) fn build_driver_configs(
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
pub(super) fn apply_warning_cli_driver_flag(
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
pub(super) fn try_apply_ec_or_debug_driver_flag(
    flag: &str,
    accum: &mut DriverFlagAccum<'_>,
) -> bool {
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
pub(super) fn apply_single_extra_driver_flag(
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
pub(super) fn try_apply_wasm_or_codegen_extra_flag(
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
pub(super) fn apply_ec_size_cli_rules(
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
pub(super) fn effective_cli_label<'a>(parsed: &ParsedDriverInvocation, label: &'a str) -> &'a str {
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
pub(super) fn apply_listing_flag(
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
pub(super) fn probe_pre_copybooks(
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
pub(super) fn apply_extra_dialect_flag(
    dialect_cfg: &mut DialectConfig,
    flag: &str,
    cwd: &Path,
) -> Result<()> {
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
