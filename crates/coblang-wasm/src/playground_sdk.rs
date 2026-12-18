//! Self-hosted COBOL-2023 compiler frontend SDK (`check`, `preprocess`, `layout-json`, `emit-wit`,
//! `emit-js-glue`, `inspect-wasm`) linking only pure-safe Rust frontend crates (`coblang-diag`,
//! `coblang-pp`, `coblang-syntax`, `coblang-hir`, `coblang-sema`) so `crates/coblang-wasm` compiles
//! cleanly to native hosts, `wasm32-wasip1` (`coblang-wasm.wasm` CLI), and `wasm32-unknown-unknown`.

use std::fmt::Write as _;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use coblang_common::{CoblangError, Dialect, PointerByteWidth, Result, SourceFormat};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_hir::{HirProgram, HirStorageSection, ResolvedHirModule};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, emit_preprocessed_source,
    preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::{CompilationUnit, parse_preprocessed_unit};

use crate::ts_bindgen::{generate_js_ts_glue_for_hir, write_js_ts_glue_files};
use crate::wasm_binary::validate_and_profile_wasm_file;
use crate::wit_gen::{WitDocumentOptions, generate_wit_for_hir};

/// Structured semantic verification report produced by [`coblang_wasm_check_source`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontendCheckReport {
    /// `true` when zero lexical, syntactic, or semantic hard errors were emitted.
    pub ok: bool,
    /// Number of `Error`-severity diagnostics recorded.
    pub error_count: usize,
    /// Number of `Warning`-severity diagnostics recorded.
    pub warning_count: usize,
    /// Ordered top-level `PROGRAM-ID`, `FUNCTION-ID`, and `CLASS-ID` canonical names discovered.
    pub unit_names: Vec<String>,
    /// GCC/`cobc`-formatted single-line diagnostic output (`""` when clean).
    pub rendered_diagnostics: String,
}

/// Runs the COBOL preprocessor (`CDF`, `REPLACE`, reference-format normalization) in memory and
/// returns the expanded `-E` COBOL source text.
///
/// # Arguments
///
/// * `virtual_filename` - Virtual display filename used in `#line` headers and diagnostics.
/// * `source_text` - Raw UTF-8 COBOL source text.
/// * `format` - Source reference format (`Fixed`, `Free`, or `Auto`).
/// * `pointer_width` - Target pointer width (`Bytes4` -> `ILP32` WASM CDF, `Bytes8` -> `LP64`).
///
/// # Errors
///
/// Returns [`CoblangError::SemanticError`] if preprocessor errors occur, or propagates resource limit errors.
pub fn coblang_wasm_preprocess(
    virtual_filename: &str,
    source_text: &str,
    format: SourceFormat,
    pointer_width: PointerByteWidth,
) -> Result<String> {
    let dialect = build_target_dialect(pointer_width);
    let resolver = InMemoryCopybookResolver::default();
    let mut source_map = SourceMap::default();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let cfg = PreprocessConfig {
        initial_format: format,
        dialect_config: &dialect,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let unit = preprocess_source_file(
        virtual_filename,
        Path::new("."),
        source_text,
        &cfg,
        &mut source_map,
        &mut sink,
    )?;
    if sink.has_errors() {
        let diag_cnt = sink.error_count();
        return sink.render_all(&source_map).and_then(|rendered| {
            Err(CoblangError::SemanticError {
                diagnostic_count: diag_cnt,
                first_message: rendered,
            })
        });
    }
    Ok(emit_preprocessed_source(virtual_filename, &unit.tokens))
}

/// Runs lexing, parsing, symbol resolution, Data Division layout, and typechecking on `source_text`
/// in memory, returning a [`FrontendCheckReport`].
///
/// # Arguments
///
/// * `virtual_filename` - Virtual display filename for spans and diagnostic lines.
/// * `source_text` - Raw UTF-8 COBOL source text.
/// * `format` - Source reference format (`Fixed`, `Free`, or `Auto`).
/// * `pointer_width` - Target pointer width (`Bytes4` for `wasm32-*` `ILP32`, `Bytes8` for 64-bit).
///
/// # Errors
///
/// Propagates internal resource-limit or span-formatting errors while returning ordinary COBOL
/// syntax/semantic errors cleanly inside [`FrontendCheckReport`].
pub fn coblang_wasm_check_source(
    virtual_filename: &str,
    source_text: &str,
    format: SourceFormat,
    pointer_width: PointerByteWidth,
) -> Result<FrontendCheckReport> {
    let dialect = build_target_dialect(pointer_width);
    let resolver = InMemoryCopybookResolver::default();
    let mut source_map = SourceMap::default();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let mut interner = SymbolInterner::default();
    let cfg = PreprocessConfig {
        initial_format: format,
        dialect_config: &dialect,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let pp_unit = preprocess_source_file(
        virtual_filename,
        Path::new("."),
        source_text,
        &cfg,
        &mut source_map,
        &mut sink,
    )?;
    parse_preprocessed_unit(&pp_unit, &dialect, &mut interner, &mut sink).and_then(|group| {
        let unit_names = collect_ast_unit_names(&group.units, &interner);

        if !sink.has_errors() {
            let _ignored = lower_compilation_group(&group, &dialect, &mut interner, &mut sink);
        }

        let ok = !sink.has_errors();
        let error_count = sink.error_count();
        let warning_count = sink.warning_count();
        sink.render_all(&source_map)
            .map(|rendered| FrontendCheckReport {
                ok,
                error_count,
                warning_count,
                unit_names,
                rendered_diagnostics: rendered,
            })
    })
}

/// Compiles `source_text` through `coblang-sema` and emits a deterministic JSON report of every
/// resolved Data Division item's byte offset, single/total byte size, storage section, and category.
///
/// # Arguments
///
/// * `virtual_filename` - Virtual display filename for diagnostics.
/// * `source_text` - Raw UTF-8 COBOL source text.
/// * `format` - Source reference format (`Fixed`, `Free`, or `Auto`).
/// * `pointer_width` - Target pointer width (`Bytes4` for `wasm32-*`, `Bytes8` for 64-bit).
///
/// # Errors
///
/// Returns [`CoblangError::SemanticError`] if `source_text` has lexical, syntax, or semantic errors.
pub fn coblang_wasm_inspect_layout_json(
    virtual_filename: &str,
    source_text: &str,
    format: SourceFormat,
    pointer_width: PointerByteWidth,
) -> Result<String> {
    let (resolved, interner) =
        lower_in_memory_to_hir(virtual_filename, source_text, format, pointer_width)?;
    Ok(render_hir_layout_json(&resolved, &interner))
}

/// Compiles `source_text` through `coblang-sema` and synthesizes a WASI Preview 2 `.wit` document.
///
/// # Arguments
///
/// * `virtual_filename` - Virtual display filename for diagnostics.
/// * `source_text` - Raw UTF-8 COBOL source text.
/// * `format` - Source reference format (`Fixed`, `Free`, or `Auto`).
/// * `pointer_width` - Target pointer width (`Bytes4` for `wasm32-*`, `Bytes8` for 64-bit).
/// * `opts` - WIT package and world options.
///
/// # Errors
///
/// Returns [`CoblangError::SemanticError`] on COBOL compilation errors or [`CoblangError::WitGeneration`]
/// if WIT interface synthesis fails.
pub fn coblang_wasm_emit_wit(
    virtual_filename: &str,
    source_text: &str,
    format: SourceFormat,
    pointer_width: PointerByteWidth,
    opts: &WitDocumentOptions,
) -> Result<String> {
    let (resolved, interner) =
        lower_in_memory_to_hir(virtual_filename, source_text, format, pointer_width)?;
    generate_wit_for_hir(&resolved, &interner, opts)
}

/// Executes the `coblang-wasm` CLI driver over `args`, writing output to `stdout` / `stderr` and
/// returning an OS exit status (`0` on success, `1` on diagnostic/runtime failure, `2` on CLI usage error).
///
/// # Arguments
///
/// * `args` - Command-line arguments excluding `argv[0]`.
/// * `stdout` - Standard output stream writer.
/// * `stderr` - Standard error stream writer.
pub fn run_coblang_wasm_cli(
    args: &[String],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let Some(subcmd) = args.first().map(String::as_str) else {
        let _ignored = write!(stderr, "{}", cli_usage_text());
        return 2;
    };
    match subcmd {
        "--help" | "-h" | "help" => {
            let _ignored = write!(stdout, "{}", cli_usage_text());
            0
        }
        "--version" | "-V" | "version" => {
            let _ignored = writeln!(stdout, "coblang-wasm {}", env!("CARGO_PKG_VERSION"));
            0
        }
        "check" | "preprocess" | "layout-json" | "emit-wit" | "emit-js-glue" => {
            let tail = args.get(1..).unwrap_or(&[]);
            dispatch_frontend_subcommand(subcmd, tail, stdout, stderr)
        }
        "inspect-wasm" => {
            let tail = args.get(1..).unwrap_or(&[]);
            dispatch_inspect_wasm_subcommand(tail, stdout, stderr)
        }
        other => {
            let _ignored = writeln!(
                stderr,
                "coblang-wasm: unknown subcommand `{other}` (try `--help`)"
            );
            2
        }
    }
}

/// Entrypoint invoked by `src/bin/coblang-wasm.rs`.
pub fn main_entry() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run_coblang_wasm_cli(&args, &mut std::io::stdout(), &mut std::io::stderr());
    let clamped = u8::try_from(code.clamp(0, 255)).unwrap_or(1);
    ExitCode::from(clamped)
}

/// Parsed flags for source-consuming `coblang-wasm` subcommands.
struct CliFrontendFlags {
    /// Source reference format (`Auto` by default).
    format: SourceFormat,
    /// Target pointer byte width (`Bytes4` `ILP32` by default for WASM tooling).
    pointer_width: PointerByteWidth,
    /// Optional `-o <file>` or `--out-dir <dir>` destination path.
    output_path: Option<PathBuf>,
    /// Positional COBOL input file path.
    input_path: PathBuf,
}

/// Parses `--free`, `--fixed`, `--ilp32`, `--lp64`, `-o <path>`, `--out-dir <dir>`, and `<input.cob>`.
///
/// # Arguments
///
/// * `tail` - Subcommand arguments after the subcommand verb.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] on missing arguments or unknown flags.
fn parse_frontend_cli_flags(tail: &[String]) -> Result<CliFrontendFlags> {
    let mut format = SourceFormat::Auto;
    let mut pointer_width = PointerByteWidth::Bytes4;
    let mut output_path: Option<PathBuf> = None;
    let mut input_path: Option<PathBuf> = None;
    let mut idx = 0;

    while let Some(arg) = tail.get(idx) {
        match arg.as_str() {
            "--free" | "-free" => format = SourceFormat::Free,
            "--fixed" | "-fixed" => format = SourceFormat::Fixed,
            "--ilp32" => pointer_width = PointerByteWidth::Bytes4,
            "--lp64" => pointer_width = PointerByteWidth::Bytes8,
            "-o" | "--out-dir" => {
                idx += 1;
                let val = tail.get(idx).ok_or_else(|| CoblangError::InvalidCli {
                    message: format!("flag `{arg}` requires a path argument"),
                })?;
                output_path = Some(PathBuf::from(val));
            }
            flag if flag.starts_with('-') => {
                return Err(CoblangError::InvalidCli {
                    message: format!("unrecognized flag `{flag}`"),
                });
            }
            pos => input_path = Some(PathBuf::from(pos)),
        }
        idx += 1;
    }

    let resolved_input = input_path.ok_or_else(|| CoblangError::InvalidCli {
        message: String::from("missing COBOL input file path"),
    })?;
    Ok(CliFrontendFlags {
        format,
        pointer_width,
        output_path,
        input_path: resolved_input,
    })
}

/// Dispatches `check`, `preprocess`, `layout-json`, `emit-wit`, and `emit-js-glue`.
///
/// # Arguments
///
/// * `subcmd` - Matched subcommand name.
/// * `tail` - Remaining CLI tokens.
/// * `stdout` - Standard output stream.
/// * `stderr` - Standard error stream.
fn dispatch_frontend_subcommand(
    subcmd: &str,
    tail: &[String],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let flags = match parse_frontend_cli_flags(tail) {
        Ok(parsed) => parsed,
        Err(err) => {
            let _ignored = writeln!(stderr, "coblang-wasm: {err}");
            return 2;
        }
    };
    let source_text = match fs::read_to_string(&flags.input_path) {
        Ok(s) => s,
        Err(err) => {
            let _ignored = writeln!(
                stderr,
                "coblang-wasm: failed to read `{}`: {err}",
                flags.input_path.display()
            );
            return 1;
        }
    };
    let display_name = flags.input_path.display().to_string();
    execute_loaded_frontend_action(subcmd, &display_name, &source_text, &flags, stdout, stderr)
}

/// Runs the requested frontend operation once `source_text` has been read into memory.
///
/// # Arguments
///
/// * `subcmd` - Subcommand verb.
/// * `display_name` - Input file display path.
/// * `source_text` - Loaded COBOL UTF-8 source.
/// * `flags` - Parsed CLI flags.
/// * `stdout` - Standard output stream.
/// * `stderr` - Standard error stream.
fn execute_loaded_frontend_action(
    subcmd: &str,
    display_name: &str,
    source_text: &str,
    flags: &CliFrontendFlags,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    match subcmd {
        "check" => match coblang_wasm_check_source(
            display_name,
            source_text,
            flags.format,
            flags.pointer_width,
        ) {
            Ok(rep) if rep.ok => {
                let _ignored = writeln!(
                    stdout,
                    "OK: {} unit(s) verified ({} warning(s))",
                    rep.unit_names.len(),
                    rep.warning_count
                );
                0
            }
            Ok(rep) => {
                let _ignored = write!(stderr, "{}", rep.rendered_diagnostics);
                1
            }
            Err(err) => {
                let _ignored = writeln!(stderr, "coblang-wasm: {err}");
                1
            }
        },
        "preprocess" => write_or_print_result(
            coblang_wasm_preprocess(display_name, source_text, flags.format, flags.pointer_width),
            flags.output_path.as_deref(),
            stdout,
            stderr,
        ),
        "layout-json" => write_or_print_result(
            coblang_wasm_inspect_layout_json(
                display_name,
                source_text,
                flags.format,
                flags.pointer_width,
            ),
            flags.output_path.as_deref(),
            stdout,
            stderr,
        ),
        "emit-wit" => write_or_print_result(
            coblang_wasm_emit_wit(
                display_name,
                source_text,
                flags.format,
                flags.pointer_width,
                &WitDocumentOptions::default(),
            ),
            flags.output_path.as_deref(),
            stdout,
            stderr,
        ),
        _ => emit_js_glue_cli_action(display_name, source_text, flags, stdout, stderr),
    }
}

/// Handles `coblang-wasm emit-js-glue` writing `<stem>.mjs` and `<stem>.d.ts`.
///
/// # Arguments
///
/// * `display_name` - Input file display path.
/// * `source_text` - Loaded COBOL UTF-8 source.
/// * `flags` - Parsed CLI flags.
/// * `stdout` - Standard output stream.
/// * `stderr` - Standard error stream.
fn emit_js_glue_cli_action(
    display_name: &str,
    source_text: &str,
    flags: &CliFrontendFlags,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let stem = flags
        .input_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("cobol_module");
    let out_dir = flags.output_path.as_ref().map_or_else(
        || match flags.input_path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        },
        Clone::clone,
    );
    let result =
        lower_in_memory_to_hir(display_name, source_text, flags.format, flags.pointer_width)
            .and_then(|(hir, interner)| generate_js_ts_glue_for_hir(&hir, &interner, stem, false))
            .and_then(|glue| write_js_ts_glue_files(&glue, &out_dir));
    match result {
        Ok((mjs_path, dts_path)) => {
            let _ignored = writeln!(
                stdout,
                "wrote `{}` and `{}`",
                mjs_path.display(),
                dts_path.display()
            );
            0
        }
        Err(err) => {
            let _ignored = writeln!(stderr, "coblang-wasm: {err}");
            1
        }
    }
}

/// Writes `res` to `out_file` (when `Some`) or prints it to `stdout`, emitting errors to `stderr`.
///
/// # Arguments
///
/// * `res` - Computed text payload or [`CoblangError`].
/// * `out_file` - Optional `-o` output path.
/// * `stdout` - Standard output stream.
/// * `stderr` - Standard error stream.
fn write_or_print_result(
    res: Result<String>,
    out_file: Option<&Path>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    match res {
        Ok(text) => {
            if let Some(dest) = out_file {
                if let Err(err) = fs::write(dest, text.as_bytes()) {
                    let _ignored = writeln!(
                        stderr,
                        "coblang-wasm: failed to write `{}`: {err}",
                        dest.display()
                    );
                    return 1;
                }
            } else {
                let _ignored = write!(stdout, "{text}");
            }
            0
        }
        Err(err) => {
            let _ignored = writeln!(stderr, "coblang-wasm: {err}");
            1
        }
    }
}

/// Dispatches `coblang-wasm inspect-wasm <artifact.wasm>`.
///
/// # Arguments
///
/// * `tail` - Subcommand arguments after `inspect-wasm`.
/// * `stdout` - Standard output stream.
/// * `stderr` - Standard error stream.
fn dispatch_inspect_wasm_subcommand(
    tail: &[String],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let Some(wasm_arg) = tail.first() else {
        let _ignored = writeln!(stderr, "coblang-wasm: inspect-wasm requires a `.wasm` path");
        return 2;
    };
    match validate_and_profile_wasm_file(Path::new(wasm_arg)) {
        Ok(summary) => {
            let _ignored = writeln!(
                stdout,
                "format: {:?}\ntotal_bytes: {}\nsections: {}\nimports: {}\nexports: {}\ndwarf_debug: {}",
                summary.format,
                summary.total_bytes,
                summary.sections.len(),
                summary.imports.len(),
                summary.exports.len(),
                summary.has_dwarf_debug_info
            );
            0
        }
        Err(err) => {
            let _ignored = writeln!(stderr, "coblang-wasm: {err}");
            1
        }
    }
}

/// Constructs a [`DialectConfig`] configured for `pointer_width` (`wasm32-wasip1` vs `x86_64-unknown-linux-gnu`).
///
/// # Arguments
///
/// * `pointer_width` - Requested target pointer byte width.
fn build_target_dialect(pointer_width: PointerByteWidth) -> DialectConfig {
    let mut cfg = DialectConfig::for_dialect(Dialect::Default);
    match pointer_width {
        PointerByteWidth::Bytes4 => cfg.apply_target_triple("wasm32-wasip1"),
        PointerByteWidth::Bytes8 => cfg.apply_target_triple("x86_64-unknown-linux-gnu"),
    }
    cfg
}

/// Lowers `source_text` in memory through preprocessing, parsing, and `coblang-sema` HIR resolution.
///
/// # Arguments
///
/// * `virtual_filename` - Display filename for spans and diagnostics.
/// * `source_text` - Raw UTF-8 COBOL source text.
/// * `format` - Source reference format (`Fixed`, `Free`, or `Auto`).
/// * `pointer_width` - Target pointer byte width.
///
/// # Errors
///
/// Returns [`CoblangError::SemanticError`] if any frontend errors are recorded.
fn lower_in_memory_to_hir(
    virtual_filename: &str,
    source_text: &str,
    format: SourceFormat,
    pointer_width: PointerByteWidth,
) -> Result<(ResolvedHirModule, SymbolInterner)> {
    let dialect = build_target_dialect(pointer_width);
    let resolver = InMemoryCopybookResolver::default();
    let mut source_map = SourceMap::default();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let mut interner = SymbolInterner::default();
    let cfg = PreprocessConfig {
        initial_format: format,
        dialect_config: &dialect,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let pp_unit = preprocess_source_file(
        virtual_filename,
        Path::new("."),
        source_text,
        &cfg,
        &mut source_map,
        &mut sink,
    )?;
    parse_preprocessed_unit(&pp_unit, &dialect, &mut interner, &mut sink).and_then(|group| {
        if sink.has_errors() {
            let diag_cnt = sink.error_count();
            return sink.render_all(&source_map).and_then(|rendered| {
                Err(CoblangError::SemanticError {
                    diagnostic_count: diag_cnt,
                    first_message: rendered,
                })
            });
        }
        lower_compilation_group(&group, &dialect, &mut interner, &mut sink).map_or_else(
            |_| {
                let diag_cnt = sink.error_count().max(1);
                sink.render_all(&source_map).and_then(|rendered| {
                    Err(CoblangError::SemanticError {
                        diagnostic_count: diag_cnt,
                        first_message: rendered,
                    })
                })
            },
            |hir_mod| Ok((hir_mod, interner)),
        )
    })
}

/// Collects canonical names of top-level `PROGRAM-ID`, `FUNCTION-ID`, `CLASS-ID`, and `INTERFACE-ID` AST units.
///
/// # Arguments
///
/// * `units` - Parsed top-level [`CompilationUnit`] slice.
/// * `interner` - [`SymbolInterner`] resolving unit symbols.
fn collect_ast_unit_names(units: &[CompilationUnit], interner: &SymbolInterner) -> Vec<String> {
    let mut names = Vec::with_capacity(units.len());
    for unit in units {
        let sym = match unit {
            CompilationUnit::Program(p) => p.identification.program_id.name,
            CompilationUnit::Function(f) => f.function_id.name,
            CompilationUnit::Class(c) => c.class_id.name,
            CompilationUnit::Interface(i) => i.interface_id.name,
        };
        names.push(String::from(interner.resolve_canonical(sym).unwrap_or("")));
    }
    names
}

/// Serializes a deterministic JSON layout document for `resolved` (including contained nested programs).
///
/// # Arguments
///
/// * `resolved` - Lowered [`ResolvedHirModule`].
/// * `interner` - [`SymbolInterner`] resolving program and data-item names.
#[must_use]
pub fn render_hir_layout_json(resolved: &ResolvedHirModule, interner: &SymbolInterner) -> String {
    let ptr_width = resolved.0.pointer_width;
    let mut flat_progs = Vec::new();
    for prog in &resolved.0.programs {
        collect_programs_depth_first(prog, &mut flat_progs);
    }
    let mut out = String::with_capacity(1024);
    let _ignored = writeln!(
        out,
        "{{\n  \"pointer_width_bytes\": {},\n  \"programs\": [",
        ptr_width.as_u32()
    );
    for (p_idx, prog) in flat_progs.iter().enumerate() {
        render_program_layout_json(&mut out, prog, ptr_width, interner);
        if p_idx + 1 < flat_progs.len() {
            out.push_str(",\n");
        } else {
            out.push('\n');
        }
    }
    out.push_str("  ]\n}\n");
    out
}

/// Flattens `prog` and its contained `nested` subprograms in pre-order.
///
/// # Arguments
///
/// * `prog` - Root or nested [`HirProgram`].
/// * `out` - Destination flattened slice.
fn collect_programs_depth_first<'a>(prog: &'a HirProgram, out: &mut Vec<&'a HirProgram>) {
    out.push(prog);
    for child in &prog.nested {
        collect_programs_depth_first(child, out);
    }
}

/// Appends one `HirProgram`'s JSON object (`program_id` and `data_items` array) into `out`.
///
/// # Arguments
///
/// * `out` - Destination JSON buffer.
/// * `prog` - Resolved [`HirProgram`].
/// * `ptr_width` - Active target pointer byte width.
/// * `interner` - Symbol interner.
fn render_program_layout_json(
    out: &mut String,
    prog: &HirProgram,
    ptr_width: PointerByteWidth,
    interner: &SymbolInterner,
) {
    let prog_name = interner.resolve_canonical(prog.name).unwrap_or("UNNAMED");
    let _ignored = writeln!(
        out,
        "    {{\n      \"program_id\": \"{}\",\n      \"data_items\": [",
        escape_json_str(prog_name)
    );
    let user_items: Vec<_> = prog
        .data_items
        .iter()
        .filter_map(|d| user_storage_section_label(d.section).map(|sec| (d, sec)))
        .collect();
    for (idx, (item, sec_label)) in user_items.iter().enumerate() {
        let name = item
            .name
            .and_then(|s| interner.resolve_canonical(s).ok())
            .unwrap_or("FILLER");
        let single_bytes = item.ty.static_byte_size_for_target(ptr_width);
        let comma = if idx + 1 < user_items.len() { "," } else { "" };
        let _ignored = writeln!(
            out,
            "        {{\"name\": \"{}\", \"level\": {}, \"section\": \"{sec_label}\", \"byte_offset\": {}, \"single_byte_size\": {}, \"total_byte_size\": {}, \"category\": \"{:?}\"}}{comma}",
            escape_json_str(name),
            item.level.as_u8(),
            item.byte_offset.as_u32(),
            single_bytes,
            item.total_byte_size,
            item.ty.category()
        );
    }
    out.push_str("      ]\n    }");
}

/// Maps a user-declared [`HirStorageSection`] to its JSON label, returning `None` for compiler-internal special registers.
///
/// # Arguments
///
/// * `section` - Data-item [`HirStorageSection`].
const fn user_storage_section_label(section: HirStorageSection) -> Option<&'static str> {
    match section {
        HirStorageSection::FileSection(_) => Some("FILE"),
        HirStorageSection::WorkingStorage => Some("WORKING-STORAGE"),
        HirStorageSection::ExternalWorkingStorage { .. } => Some("EXTERNAL-WORKING-STORAGE"),
        HirStorageSection::InheritedGlobal { .. } => Some("GLOBAL-WORKING-STORAGE"),
        HirStorageSection::BasedStorage => Some("BASED"),
        HirStorageSection::LocalStorage => Some("LOCAL-STORAGE"),
        HirStorageSection::Linkage => Some("LINKAGE"),
        HirStorageSection::CompileTimeConstant => Some("CONSTANT"),
        HirStorageSection::SpecialRegister => None,
    }
}

/// Escapes `\` and `"` characters for embedding an ASCII/UTF-8 identifier inside a JSON string literal.
///
/// # Arguments
///
/// * `raw` - Input string slice.
fn escape_json_str(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => {
                let _ignored = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

/// Returns the formatted `--help` usage banner for `coblang-wasm`.
const fn cli_usage_text() -> &'static str {
    "Usage: coblang-wasm <subcommand> [options] <file>\n\n\
Subcommands:\n  \
  check        [--free|--fixed] [--ilp32|--lp64] <file.cob>\n  \
  preprocess   [--free|--fixed] [--ilp32|--lp64] [-o <out.i>] <file.cob>\n  \
  layout-json  [--free|--fixed] [--ilp32|--lp64] [-o <out.json>] <file.cob>\n  \
  emit-wit     [--free|--fixed] [--ilp32|--lp64] [-o <out.wit>] <file.cob>\n  \
  emit-js-glue [--free|--fixed] [--ilp32|--lp64] [--out-dir <dir>] <file.cob>\n  \
  inspect-wasm <artifact.wasm>\n"
}
