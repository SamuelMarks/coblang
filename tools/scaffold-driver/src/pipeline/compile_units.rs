//! Cohesive `compile_units` submodule for `pipeline`.

use super::cli_flags::effective_cli_label;

use super::cobcrun_loader::{build_fs_resolver, clean_test_output_arg};

use super::preprocess_and_listing::{load_cobol_unit_source, maybe_lower_unit_exec_blocks};

use super::wasm_sysroot_and_link::{effective_initial_format, emit_cobc_missing_newline_if_needed};

use super::{
    BS, C_INTERMEDIATE_HEADER, CTOR_SHIM_SEQ, CompanionCcLanguage, MAX_DRIVER_EXPANSIONS,
    MAX_DRIVER_FILES, MAX_DRIVER_SOURCE_BYTES, MAX_DRIVER_SYMBOLS, ResolvedDriverConfigs,
    ResolvedUnixCrossCc, SyntaxOnlyAccum, SyntaxOnlyEnv, WasmCParamKind, WasmCReturnKind,
};

use crate::cli_features::{
    ensure_parent_dir, render_diagnostics_with_caret, validate_c_include_headers,
};

use crate::wasm_runtime::emit_wasm_interface_sidecars_if_requested;

use crate::{EXIT_INPUT_ERROR, ParsedDriverInvocation, flavor_label};

use coblang_codegen::format_combined_command_error;

use coblang_common::{CoblangError, LtoMode, Result, WasmTargetTripleKind};

use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, SourceMap, SymbolInterner};

use coblang_pp::{
    PreprocessConfig, PreprocessLimits, PreprocessSourceInput, preprocess_source_file_with_env,
    render_compiler_listing_with_sources,
};

use coblang_sema::lower_compilation_group;

use coblang_syntax::parse_preprocessed_unit;

use std::collections::BTreeSet;

use std::fmt::Write as _;

use std::io::Write;

use std::path::{Path, PathBuf};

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
pub(super) fn analyze_syntax_only_unit(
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
pub(super) fn run_syntax_only_mode(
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

impl CompanionCcLanguage {
    /// Selects the `cc` frontend language mode for `source_path`.
    ///
    /// # Arguments
    ///
    /// * `source_path` - Path to the companion `.c`, `.s`, `.S`, or `.asm` file.
    #[must_use]
    pub(super) fn from_source_path(source_path: &Path) -> Self {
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
pub(super) fn has_explicit_c_std_flag(c_compiler_flags: &[String]) -> bool {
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
pub(super) fn is_c_or_asm_companion_input(input: &str, cwd: &Path) -> bool {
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
pub(super) fn has_wasi_c_sysroot_headers(dir: &Path) -> bool {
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

/// Strips C comments, string/character literals, and `#` preprocessor directives while preserving
/// top-level function declaration tokens, parentheses, and braces.
///
/// # Arguments
///
/// * `c_src` - Raw companion C source text.
#[must_use]
pub(super) fn strip_c_comments_strings_and_pp(c_src: &str) -> String {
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
pub(super) fn classify_wasm_c_param(param_decl: &str) -> WasmCParamKind {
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

/// Parses a top-level C parameter list inside `(...)`, returning `(fixed_params, is_variadic)`.
///
/// # Arguments
///
/// * `params_raw` - Raw text between outer `(` and `)`.
#[must_use]
pub(super) fn parse_wasm_c_param_list(params_raw: &str) -> (Vec<WasmCParamKind>, bool) {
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
pub(super) fn extract_wasm_c_function_signatures(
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
pub(super) fn maybe_push_wasm_c_fn(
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
pub(super) fn emit_wasm_c_companion_thunk(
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
pub(super) fn has_wasm_c_sysroot_headers(dir: &Path, wasm_kind: WasmTargetTripleKind) -> bool {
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
pub(super) fn resolve_wasm_c_sysroot_for_target(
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
pub(super) fn append_wasi_c_sysroot_flags(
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
pub(super) fn compile_wasm_c_companion_object(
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
        linker_bin: clang_bin.clone(),
        exit_code: coblang_common::ProcessExitStatus::Unavailable,
        stderr: err.to_string(),
    })?;
    if !output.status.success() {
        return Err(CoblangError::LinkerInvocation {
            linker_bin: clang_bin,
            exit_code: coblang_common::ProcessExitStatus::from_option(output.status.code()),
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
pub(super) fn maybe_write_augmented_wasm_c_companion(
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
