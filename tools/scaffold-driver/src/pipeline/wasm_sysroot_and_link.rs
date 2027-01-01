//! Cohesive `wasm_sysroot_and_link` submodule for `pipeline`.

use super::cli_flags::effective_cli_label;

use super::cobcrun_loader::clean_test_output_arg;

use super::compile_units::{compile_wasm_c_companion_object, is_c_or_asm_companion_input};

#[cfg(not(windows))]
use super::compile_units::has_explicit_c_std_flag;

use super::native_link_and_shims::{is_force_main_requested, resolve_runtime_link_strategy};

use super::preprocess_and_listing::{
    emit_save_temps_sidecars, extract_save_temps_dir, format_gen_c_labels_comment,
    load_cobol_unit_source, maybe_lower_unit_exec_blocks,
};

use super::{
    BS, CTOR_SHIM_SEQ, CompanionCcLanguage, FrontendLoweringEnv, FrontendUnitBundle,
    ImplicitInitRegistration, MAX_DRIVER_EXPANSIONS, MAX_DRIVER_FILES, MAX_DRIVER_SOURCE_BYTES,
    MAX_DRIVER_SYMBOLS, ResolvedDriverConfigs, SIGTERM_SHIM_C_CORE, SIGTERM_SHIM_C_PREFIX,
};

#[cfg(not(windows))]
use super::resolve_unix_cross_cc;

use crate::cli_features::{
    collect_ordered_copybooks, ensure_parent_dir, render_diagnostics_with_caret,
    validate_c_include_headers,
};

use crate::{ParsedDriverInvocation, flavor_label};

use coblang_codegen::{
    HostWasmFsProbe, discover_wasm_sysroot, format_combined_command_error, resolve_output_path,
};

#[cfg(windows)]
use coblang_codegen::host_default_target_triple;

use coblang_common::{
    CoblangError, CompilationMode, DriverFlavor, OptimizationLevel, Result, RuntimeLinkStrategy,
    WasmExecutionModel, WasmTargetTripleKind,
};

#[cfg(not(windows))]
use coblang_common::LtoMode;

use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, SourceMap, SymbolInterner};

use coblang_hir::ResolvedHirModule;

use coblang_pp::{
    PreprocessLimits, PreprocessSourceInput, preprocess_source_file_with_env,
    render_compiler_listing_with_sources,
};

use coblang_sema::lower_compilation_group;

use coblang_syntax::parse_preprocessed_unit;

use std::collections::BTreeSet;

use std::fmt::Write as _;

use std::io::Write;

use std::path::{Path, PathBuf};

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
pub(super) fn compile_c_companion_object(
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
            linker_bin: PathBuf::from("cc"),
            exit_code: coblang_common::ProcessExitStatus::from_option(output.status.code()),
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
pub(super) fn compile_c_companion_object(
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
            linker_bin: msvc.c_compiler_path,
            exit_code: coblang_common::ProcessExitStatus::from_option(output.status.code()),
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
pub(super) fn is_known_gnu_companion_cflag(tok: &str) -> bool {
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
                args.push(String::from("/FI__coblang_invalid_cflag__.h"));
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
pub(super) fn stage_c_companion_input(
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
pub(super) fn any_c_companion_defines_main(inputs: &[String], cwd: &Path) -> bool {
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
pub(super) fn c_source_defines_main(src: &str) -> bool {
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

/// Resolves the default [`coblang_common::SourceFormat`] for `parsed`, defaulting `cobc` and pre-2002 standards to `Fixed`.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
#[must_use]
pub(super) const fn effective_initial_format(
    parsed: &ParsedDriverInvocation,
) -> coblang_common::SourceFormat {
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
pub(super) fn emit_cobc_missing_newline_if_needed(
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
pub(super) fn collect_continue_after_lines(disp_name: &str, src_text: &str) -> Vec<(String, u32)> {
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
pub(super) fn stage_runtime_ctor_shim_if_needed(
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
        && wasm_kind_opt.is_none()
        && resolve_runtime_link_strategy(parsed) == RuntimeLinkStrategy::DynamicRuntime;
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
pub(super) fn resolve_stage_output_path(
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
pub(super) fn write_textual_ir_output(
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
pub(super) fn frontend_source_to_hir(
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
pub(super) fn lower_parsed_frontend_unit(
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
pub(super) fn disambiguate_multi_unit_entries(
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

/// Probes whether `parsed` targets freestanding `wasm{32,64}-unknown-unknown` (without `--emit-js-glue`)
/// and has `crt1-command.o` available in the discovered WebAssembly sysroot.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Working directory.
#[must_use]
pub(super) fn probe_freestanding_crt1_command(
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
pub(super) fn resolve_effective_wasm_exec_model(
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
