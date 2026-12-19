//! Self-hosted multi-dialect COBOL compiler frontend SDK (`check`, `preprocess`, `layout-json`,
//! `emit-wit`, `emit-js-glue`, `inspect-wasm`) linking only pure-safe Rust workspace crates so
//! `crates/coblang-wasm` compiles cleanly to native hosts, `wasm32-wasip1` (`coblang-wasm.wasm` CLI),
//! and `wasm32-unknown-unknown`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::fmt::Write as _;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use coblang_common::{
    ByteOffset, CoblangError, ColumnNumber, DiagnosticSeverity, Dialect, LineNumber,
    OptimizationLevel, PointerByteWidth, Result, SourceFormat, SourceSpan,
};
use coblang_diag::{
    Diagnostic, DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy,
};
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

/// Explicit compiler configuration for in-memory COBOL preprocessing, checking, and HIR lowering
/// across all 17 supported [`Dialect`] profiles, [`OptimizationLevel`] tiers, and [`SourceFormat`] layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrontendCompileOptions {
    /// Active COBOL standard or vendor dialect (`Cobol60`..=`Cobol2023`, `Ibm`, `MicroFocus`, `Gnu`, etc.).
    pub dialect: Dialect,
    /// Requested codegen/showcase optimization level (`O0`..=`O3`, `Os`, `Oz`).
    pub opt_level: OptimizationLevel,
    /// Source reference format (`Auto`, `Fixed`, or `Free`).
    pub format: SourceFormat,
    /// Target machine pointer byte width (`Bytes4` for `wasm32-*` `ILP32`, `Bytes8` for 64-bit).
    pub pointer_width: PointerByteWidth,
}

impl Default for FrontendCompileOptions {
    /// Returns default WebAssembly frontend settings (`Dialect::Default`, `OptimizationLevel::O0`,
    /// `SourceFormat::Auto`, `PointerByteWidth::Bytes4`).
    fn default() -> Self {
        Self::new(
            Dialect::Default,
            OptimizationLevel::O0,
            SourceFormat::Auto,
            PointerByteWidth::Bytes4,
        )
    }
}

impl FrontendCompileOptions {
    /// Constructs explicit [`FrontendCompileOptions`].
    ///
    /// # Arguments
    ///
    /// * `dialect` - Target COBOL standard or vendor [`Dialect`].
    /// * `opt_level` - Requested [`OptimizationLevel`].
    /// * `format` - Initial [`SourceFormat`] (`Auto`, `Fixed`, or `Free`).
    /// * `pointer_width` - Target [`PointerByteWidth`] (`Bytes4` or `Bytes8`).
    #[must_use]
    pub const fn new(
        dialect: Dialect,
        opt_level: OptimizationLevel,
        format: SourceFormat,
        pointer_width: PointerByteWidth,
    ) -> Self {
        Self {
            dialect,
            opt_level,
            format,
            pointer_width,
        }
    }
}

/// Structured compiler diagnostic with exact 1-based start and end coordinates for editor squiggles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructuredDiagnostic {
    /// Resolved display filename (`""` when spanless).
    pub file: String,
    /// Validated 1-based start line number.
    pub line: LineNumber,
    /// Validated 1-based start column number.
    pub column: ColumnNumber,
    /// Validated 1-based end line number (`>= line`).
    pub end_line: LineNumber,
    /// Validated 1-based end column number (`> column` when `end_line == line`).
    pub end_column: ColumnNumber,
    /// Effective diagnostic severity (`Error`, `Warning`, or `Note`).
    pub severity: DiagnosticSeverity,
    /// Canonical alphanumeric diagnostic code (e.g. `"E0003"`, `"W0006"`).
    pub code: String,
    /// Primary human-readable diagnostic message.
    pub message: String,
}

/// Complete lowered in-memory HIR artifact bundle preserving [`SourceMap`], [`SymbolInterner`],
/// and non-fatal warning [`StructuredDiagnostic`] records for IR showcase lowering and step-debugging.
#[derive(Debug)]
pub struct LoweredFrontendUnit {
    /// Semantic-verified [`ResolvedHirModule`].
    pub resolved: ResolvedHirModule,
    /// Populated [`SymbolInterner`] resolving program, paragraph, and data-item symbols.
    pub interner: SymbolInterner,
    /// Populated [`SourceMap`] resolving byte spans into 1-based line/column coordinates.
    pub source_map: SourceMap,
    /// Structured warning/note diagnostics collected during compilation.
    pub diagnostics: Vec<StructuredDiagnostic>,
    /// GCC/`cobc`-formatted diagnostic text (`""` when zero warnings/notes were emitted).
    pub rendered_diagnostics: String,
    /// Dialect profile used to compile this unit.
    pub dialect: Dialect,
    /// Optimization level requested for downstream IR showcase lowering.
    pub opt_level: OptimizationLevel,
}

/// Structured semantic verification report produced by [`coblang_wasm_check_source`] and
/// [`coblang_wasm_check_source_with_options`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontendCheckReport {
    /// `true` when zero lexical, syntactic, or semantic hard errors were emitted.
    pub ok: bool,
    /// Number of `Error`-severity diagnostics recorded.
    pub error_count: usize,
    /// Number of `Warning`-severity diagnostics recorded.
    pub warning_count: usize,
    /// Ordered top-level `PROGRAM-ID`, `FUNCTION-ID`, `CLASS-ID`, and `INTERFACE-ID` canonical names discovered.
    pub unit_names: Vec<String>,
    /// Structured per-diagnostic 1-based span coordinates (`line`, `column`, `end_line`, `end_column`).
    pub diagnostics: Vec<StructuredDiagnostic>,
    /// GCC/`cobc`-formatted single-line diagnostic output (`""` when clean).
    pub rendered_diagnostics: String,
}

/// Extracts structured 1-based start/end line and column coordinates for every diagnostic in `sink`.
///
/// # Arguments
///
/// * `sink` - Populated [`DiagnosticSink`].
/// * `source_map` - [`SourceMap`] resolving file IDs and byte offsets.
#[must_use]
pub fn collect_structured_diagnostics(
    sink: &DiagnosticSink,
    source_map: &SourceMap,
) -> Vec<StructuredDiagnostic> {
    sink.diagnostics()
        .iter()
        .map(|diag| resolve_single_structured_diagnostic(diag, source_map))
        .collect()
}

/// Resolves one [`Diagnostic`] against `source_map` into a [`StructuredDiagnostic`].
///
/// # Arguments
///
/// * `diag` - Compiler [`Diagnostic`] entry.
/// * `source_map` - [`SourceMap`] containing registered source buffers.
fn resolve_single_structured_diagnostic(
    diag: &Diagnostic,
    source_map: &SourceMap,
) -> StructuredDiagnostic {
    let (file, line, column, end_line, end_column) = diag
        .primary_span
        .and_then(|span| resolve_span_coordinates(span, source_map))
        .unwrap_or_else(|| {
            (
                String::new(),
                LineNumber::ONE,
                ColumnNumber::ONE,
                LineNumber::ONE,
                ColumnNumber::from_one_based_u32_clamped(2),
            )
        });
    StructuredDiagnostic {
        file,
        line,
        column,
        end_line,
        end_column,
        severity: diag.severity,
        code: String::from(diag.code.as_str()),
        message: diag.message.clone(),
    }
}

/// Resolves a [`SourceSpan`] to `(file_path, start_line, start_col, end_line, end_col)` in `source_map`.
///
/// # Arguments
///
/// * `span` - Byte span to resolve.
/// * `source_map` - [`SourceMap`] containing the owning [`coblang_diag::SourceFile`].
fn resolve_span_coordinates(
    span: SourceSpan,
    source_map: &SourceMap,
) -> Option<(String, LineNumber, ColumnNumber, LineNumber, ColumnNumber)> {
    let file = source_map.get_file(span.file_id).ok()?;
    let max_off = u32::try_from(file.content().len()).unwrap_or(u32::MAX);
    let clamped_start = ByteOffset::new(span.start.as_u32().min(max_off));
    let clamped_end = ByteOffset::new(span.end_saturating().as_u32().min(max_off));
    let (line, column) = file
        .resolve_line_col(clamped_start)
        .unwrap_or((LineNumber::ONE, ColumnNumber::ONE));
    let (end_line, raw_end_col) = file.resolve_line_col(clamped_end).unwrap_or((line, column));
    let end_column = if end_line == line && raw_end_col <= column {
        ColumnNumber::from_one_based_u32_clamped(column.get().saturating_add(1))
    } else {
        raw_end_col
    };
    Some((
        String::from(file.path()),
        line,
        column,
        end_line,
        end_column,
    ))
}

/// Runs the COBOL preprocessor (`CDF`, `REPLACE`, reference-format normalization) in memory using
/// default `COBOL-2023` / `GnuCOBOL` dialect options and returns the expanded `-E` COBOL source text.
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
    let options = FrontendCompileOptions::new(
        Dialect::Default,
        OptimizationLevel::O0,
        format,
        pointer_width,
    );
    coblang_wasm_preprocess_with_options(virtual_filename, source_text, &options)
}

/// Runs the COBOL preprocessor (`CDF`, `REPLACE`, reference-format normalization) in memory using
/// explicit [`FrontendCompileOptions`] and returns the expanded `-E` COBOL source text.
///
/// # Arguments
///
/// * `virtual_filename` - Virtual display filename used in `#line` headers and diagnostics.
/// * `source_text` - Raw UTF-8 COBOL source text.
/// * `options` - Explicit [`Dialect`], [`OptimizationLevel`], [`SourceFormat`], and [`PointerByteWidth`].
///
/// # Errors
///
/// Returns [`CoblangError::SemanticError`] if preprocessor errors occur, or propagates resource limit errors.
pub fn coblang_wasm_preprocess_with_options(
    virtual_filename: &str,
    source_text: &str,
    options: &FrontendCompileOptions,
) -> Result<String> {
    let dialect_cfg = build_dialect_config(options.dialect, options.pointer_width);
    let resolver = InMemoryCopybookResolver::default();
    let mut source_map = SourceMap::default();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let cfg = PreprocessConfig {
        initial_format: options.format,
        dialect_config: &dialect_cfg,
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
/// in memory under the default dialect profile, returning a [`FrontendCheckReport`].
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
    let options = FrontendCompileOptions::new(
        Dialect::Default,
        OptimizationLevel::O0,
        format,
        pointer_width,
    );
    coblang_wasm_check_source_with_options(virtual_filename, source_text, &options)
}

/// Checks `source_text` in memory under explicit [`FrontendCompileOptions`].
///
/// Runs lexing, parsing, symbol resolution, Data Division layout, and typechecking, returning a
/// [`FrontendCheckReport`] with structured 1-based diagnostic spans.
///
/// # Arguments
///
/// * `virtual_filename` - Virtual display filename for spans and diagnostic lines.
/// * `source_text` - Raw UTF-8 COBOL source text.
/// * `options` - Explicit [`Dialect`], [`OptimizationLevel`], [`SourceFormat`], and [`PointerByteWidth`].
///
/// # Errors
///
/// Propagates internal resource-limit or span-formatting errors while returning ordinary COBOL
/// syntax/semantic errors cleanly inside [`FrontendCheckReport`].
pub fn coblang_wasm_check_source_with_options(
    virtual_filename: &str,
    source_text: &str,
    options: &FrontendCompileOptions,
) -> Result<FrontendCheckReport> {
    let dialect_cfg = build_dialect_config(options.dialect, options.pointer_width);
    let resolver = InMemoryCopybookResolver::default();
    let mut source_map = SourceMap::default();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let mut interner = SymbolInterner::default();
    let cfg = PreprocessConfig {
        initial_format: options.format,
        dialect_config: &dialect_cfg,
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
    parse_preprocessed_unit(&pp_unit, &dialect_cfg, &mut interner, &mut sink).and_then(|group| {
        let unit_names = collect_ast_unit_names(&group.units, &interner);

        if !sink.has_errors() {
            let _ignored = lower_compilation_group(&group, &dialect_cfg, &mut interner, &mut sink);
        }

        let ok = !sink.has_errors();
        let error_count = sink.error_count();
        let warning_count = sink.warning_count();
        let diagnostics = collect_structured_diagnostics(&sink, &source_map);
        sink.render_all(&source_map)
            .map(|rendered| FrontendCheckReport {
                ok,
                error_count,
                warning_count,
                unit_names,
                diagnostics,
                rendered_diagnostics: rendered,
            })
    })
}

/// Compiles `source_text` through `coblang-sema` under the default dialect and emits a deterministic
/// JSON report of every resolved Data Division item's byte offset, byte size, section, and category.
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
    let options = FrontendCompileOptions::new(
        Dialect::Default,
        OptimizationLevel::O0,
        format,
        pointer_width,
    );
    coblang_wasm_inspect_layout_json_with_options(virtual_filename, source_text, &options)
}

/// Compiles `source_text` through `coblang-sema` under explicit [`FrontendCompileOptions`] and emits
/// a deterministic JSON report of every resolved Data Division item.
///
/// # Arguments
///
/// * `virtual_filename` - Virtual display filename for diagnostics.
/// * `source_text` - Raw UTF-8 COBOL source text.
/// * `options` - Explicit [`Dialect`], [`OptimizationLevel`], [`SourceFormat`], and [`PointerByteWidth`].
///
/// # Errors
///
/// Returns [`CoblangError::SemanticError`] if `source_text` has lexical, syntax, or semantic errors.
pub fn coblang_wasm_inspect_layout_json_with_options(
    virtual_filename: &str,
    source_text: &str,
    options: &FrontendCompileOptions,
) -> Result<String> {
    let unit = coblang_wasm_lower_hir_with_options(virtual_filename, source_text, options)?;
    Ok(render_hir_layout_json(&unit.resolved, &unit.interner))
}

/// Compiles `source_text` through `coblang-sema` under the default dialect and synthesizes a WASI
/// Preview 2 `.wit` document.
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
    let options = FrontendCompileOptions::new(
        Dialect::Default,
        OptimizationLevel::O0,
        format,
        pointer_width,
    );
    coblang_wasm_emit_wit_with_options(virtual_filename, source_text, &options, opts)
}

/// Compiles `source_text` through `coblang-sema` under explicit [`FrontendCompileOptions`] and
/// synthesizes a WASI Preview 2 `.wit` document.
///
/// # Arguments
///
/// * `virtual_filename` - Virtual display filename for diagnostics.
/// * `source_text` - Raw UTF-8 COBOL source text.
/// * `options` - Explicit [`Dialect`], [`OptimizationLevel`], [`SourceFormat`], and [`PointerByteWidth`].
/// * `wit_opts` - WIT package and world options.
///
/// # Errors
///
/// Returns [`CoblangError::SemanticError`] on COBOL compilation errors or [`CoblangError::WitGeneration`]
/// if WIT interface synthesis fails.
pub fn coblang_wasm_emit_wit_with_options(
    virtual_filename: &str,
    source_text: &str,
    options: &FrontendCompileOptions,
    wit_opts: &WitDocumentOptions,
) -> Result<String> {
    let unit = coblang_wasm_lower_hir_with_options(virtual_filename, source_text, options)?;
    generate_wit_for_hir(&unit.resolved, &unit.interner, wit_opts)
}

/// Lowers `source_text` in memory through preprocessing, parsing, and `coblang-sema` HIR resolution
/// under explicit [`FrontendCompileOptions`], returning the full [`LoweredFrontendUnit`].
///
/// # Arguments
///
/// * `virtual_filename` - Display filename for spans and diagnostics.
/// * `source_text` - Raw UTF-8 COBOL source text.
/// * `options` - Explicit [`Dialect`], [`OptimizationLevel`], [`SourceFormat`], and [`PointerByteWidth`].
///
/// # Errors
///
/// Returns [`CoblangError::SemanticError`] if any frontend errors are recorded.
pub fn coblang_wasm_lower_hir_with_options(
    virtual_filename: &str,
    source_text: &str,
    options: &FrontendCompileOptions,
) -> Result<LoweredFrontendUnit> {
    let dialect_cfg = build_dialect_config(options.dialect, options.pointer_width);
    let resolver = InMemoryCopybookResolver::default();
    let mut source_map = SourceMap::default();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let mut interner = SymbolInterner::default();
    let cfg = PreprocessConfig {
        initial_format: options.format,
        dialect_config: &dialect_cfg,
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
    parse_preprocessed_unit(&pp_unit, &dialect_cfg, &mut interner, &mut sink).and_then(|group| {
        if sink.has_errors() {
            let diag_cnt = sink.error_count();
            return sink.render_all(&source_map).and_then(|rendered| {
                Err(CoblangError::SemanticError {
                    diagnostic_count: diag_cnt,
                    first_message: rendered,
                })
            });
        }
        match lower_compilation_group(&group, &dialect_cfg, &mut interner, &mut sink) {
            Err(_) => {
                let diag_cnt = sink.error_count().max(1);
                sink.render_all(&source_map).and_then(|rendered| {
                    Err(CoblangError::SemanticError {
                        diagnostic_count: diag_cnt,
                        first_message: rendered,
                    })
                })
            }
            Ok(hir_mod) => {
                let diagnostics = collect_structured_diagnostics(&sink, &source_map);
                sink.render_all(&source_map)
                    .map(|rendered_diagnostics| LoweredFrontendUnit {
                        resolved: hir_mod,
                        interner,
                        source_map,
                        diagnostics,
                        rendered_diagnostics,
                        dialect: options.dialect,
                        opt_level: options.opt_level,
                    })
            }
        }
    })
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
    /// Explicit frontend dialect, optimization level, source format, and pointer width.
    options: FrontendCompileOptions,
    /// Optional `-o <file>` or `--out-dir <dir>` destination path.
    output_path: Option<PathBuf>,
    /// Positional COBOL input file path.
    input_path: PathBuf,
}

/// Parses `--free`, `--fixed`, `--auto`, `--dialect <d>`, `-std=<d>`, `-O0..=-Oz`, `--ilp32`, `--lp64`,
/// `-o <path>`, `--out-dir <dir>`, and `<input.cob>`.
///
/// # Arguments
///
/// * `tail` - Subcommand arguments after the subcommand verb.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] on missing arguments, unknown flags, or invalid dialect names.
fn parse_frontend_cli_flags(tail: &[String]) -> Result<CliFrontendFlags> {
    let mut options = FrontendCompileOptions::default();
    let mut output_path: Option<PathBuf> = None;
    let mut input_path: Option<PathBuf> = None;
    let mut idx = 0;

    while let Some(arg) = tail.get(idx) {
        match arg.as_str() {
            "--free" | "-free" => options.format = SourceFormat::Free,
            "--fixed" | "-fixed" => options.format = SourceFormat::Fixed,
            "--auto" => options.format = SourceFormat::Auto,
            "--ilp32" => options.pointer_width = PointerByteWidth::Bytes4,
            "--lp64" => options.pointer_width = PointerByteWidth::Bytes8,
            "-O0" | "-O" | "-O1" | "-O2" | "-O3" | "-Ofast" | "-Os" | "-Oz" => {
                options.opt_level =
                    OptimizationLevel::parse_flag(arg, 1).unwrap_or(OptimizationLevel::O0);
            }
            "--dialect" => {
                idx += 1;
                let val = tail.get(idx).ok_or_else(|| CoblangError::InvalidCli {
                    message: String::from("flag `--dialect` requires a dialect name"),
                })?;
                options.dialect = Dialect::from_cli_name(val)?;
            }
            "-o" | "--out-dir" => {
                idx += 1;
                let val = tail.get(idx).ok_or_else(|| CoblangError::InvalidCli {
                    message: format!("flag `{arg}` requires a path argument"),
                })?;
                output_path = Some(PathBuf::from(val));
            }
            flag if flag.starts_with("-std=") => {
                let name = flag.trim_start_matches("-std=");
                options.dialect = Dialect::from_cli_name(name)?;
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
        options,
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
        "check" => {
            match coblang_wasm_check_source_with_options(display_name, source_text, &flags.options)
            {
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
            }
        }
        "preprocess" => write_or_print_result(
            coblang_wasm_preprocess_with_options(display_name, source_text, &flags.options),
            flags.output_path.as_deref(),
            stdout,
            stderr,
        ),
        "layout-json" => write_or_print_result(
            coblang_wasm_inspect_layout_json_with_options(
                display_name,
                source_text,
                &flags.options,
            ),
            flags.output_path.as_deref(),
            stdout,
            stderr,
        ),
        "emit-wit" => write_or_print_result(
            coblang_wasm_emit_wit_with_options(
                display_name,
                source_text,
                &flags.options,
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
    let result = coblang_wasm_lower_hir_with_options(display_name, source_text, &flags.options)
        .and_then(|unit| generate_js_ts_glue_for_hir(&unit.resolved, &unit.interner, stem, false))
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

/// Constructs a [`DialectConfig`] configured for `dialect` and `pointer_width`
/// (`wasm32-wasip1` vs `x86_64-unknown-linux-gnu`).
///
/// # Arguments
///
/// * `dialect` - Requested COBOL standard or vendor [`Dialect`].
/// * `pointer_width` - Requested target pointer byte width.
#[must_use]
pub fn build_dialect_config(dialect: Dialect, pointer_width: PointerByteWidth) -> DialectConfig {
    let mut cfg = DialectConfig::for_dialect(dialect);
    match pointer_width {
        PointerByteWidth::Bytes4 => cfg.apply_target_triple("wasm32-wasip1"),
        PointerByteWidth::Bytes8 => cfg.apply_target_triple("x86_64-unknown-linux-gnu"),
    }
    cfg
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
#[must_use]
pub fn escape_json_str(raw: &str) -> String {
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
  check        [--free|--fixed|--auto] [-std=<dialect>] [-O0..-Oz] [--ilp32|--lp64] <file.cob>\n  \
  preprocess   [--free|--fixed|--auto] [-std=<dialect>] [-O0..-Oz] [--ilp32|--lp64] [-o <out.i>] <file.cob>\n  \
  layout-json  [--free|--fixed|--auto] [-std=<dialect>] [-O0..-Oz] [--ilp32|--lp64] [-o <out.json>] <file.cob>\n  \
  emit-wit     [--free|--fixed|--auto] [-std=<dialect>] [-O0..-Oz] [--ilp32|--lp64] [-o <out.wit>] <file.cob>\n  \
  emit-js-glue [--free|--fixed|--auto] [-std=<dialect>] [-O0..-Oz] [--ilp32|--lp64] [--out-dir <dir>] <file.cob>\n  \
  inspect-wasm <artifact.wasm>\n"
}
