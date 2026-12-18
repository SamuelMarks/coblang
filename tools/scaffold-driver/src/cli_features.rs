//! CLI informational queries, Makefile dependency generation, C header validation, and caret rendering.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};

use coblang_common::{CobolExitCode, Dialect, DriverFlavor, FileId, Result};
use coblang_diag::ebcdic_table::generate_translation_table;
use coblang_diag::{DiagnosticCode, DiagnosticSink, DialectConfig, SourceMap};
use coblang_pp::{CopybookResolver, FilesystemCopybookResolver, PpToken, PpTokenKind};

use crate::{
    DependencyEmissionMode, DependencyOutputSpec, DependencyTarget, DriverQuery, LinkBindingMode,
    ParsedDriverInvocation,
};

/// Line-feed character (`0x0A`).
const LF: char = '\u{000a}';
/// Carriage-return character (`0x0D`).
const CR: char = '\u{000d}';
/// Tab character (`0x09`).
const TAB: char = '\u{0009}';
/// Backslash character (`0x5C`).
const BS: char = '\u{005c}';
/// Single-quote character (`0x27`).
const SQ: char = '\u{0027}';

/// Renders `--version`, `--dumpversion`, `--help`, `--info`, `--list-*`, or `--gentable=` queries.
///
/// # Arguments
///
/// * `label` - Driver binary display name (`cobc`, `coblang`, `gcobol`).
/// * `dialect` - Active COBOL dialect (used by `--list-reserved` / `--list-intrinsics`).
/// * `query` - Parsed [`DriverQuery`] variant.
/// * `stdout` - Standard output stream.
/// * `stderr` - Standard error stream.
pub fn render_driver_query(
    label: &str,
    dialect: Dialect,
    query: &DriverQuery,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> CobolExitCode {
    match query {
        DriverQuery::Version => {
            let banner = coblang_codegen::active_llvm_toolchain_version().version_banner_tag();
            let _ignored = write!(
                stdout,
                "{label} (coblang compiler) 0.0.2 {banner}{LF}Built     Nov 24 2026{LF}"
            );
            CobolExitCode::SUCCESS
        }
        DriverQuery::DumpVersion => {
            let _ignored = write!(stdout, "0.0.2{LF}");
            CobolExitCode::SUCCESS
        }
        DriverQuery::Help => {
            write_compiler_help(label, stdout);
            CobolExitCode::SUCCESS
        }
        DriverQuery::Info => {
            write_compiler_info(label, stdout);
            CobolExitCode::SUCCESS
        }
        DriverQuery::GenerateEbcdicTable(spec) => match generate_translation_table(spec) {
            Ok(gen_tbl) => {
                let _ignored = stdout.write_all(gen_tbl.table_text.as_bytes());
                if let Some(note) = &gen_tbl.stderr_note {
                    let _ignored = write!(stderr, "{note}{LF}");
                }
                CobolExitCode::SUCCESS
            }
            Err(err) => {
                let msg = err.to_string();
                let clean = msg.strip_prefix("invalid CLI usage: ").unwrap_or(&msg);
                let _ignored = write!(stderr, "{clean}{LF}");
                CobolExitCode::ERROR
            }
        },
        list_q => {
            write_driver_catalog_list(dialect, list_q, stdout);
            CobolExitCode::SUCCESS
        }
    }
}

/// Writes `--list-reserved`, `--list-registers`, `--list-intrinsics`, `--list-mnemonics`,
/// `--list-system`, or `--list-exceptions` catalog output to `stdout`.
///
/// # Arguments
///
/// * `dialect` - Active [`Dialect`] for `--list-reserved`.
/// * `query` - Catalog [`DriverQuery`] variant.
/// * `stdout` - Output stream.
fn write_driver_catalog_list(dialect: Dialect, query: &DriverQuery, stdout: &mut dyn Write) {
    let entries: &[&str] = match query {
        DriverQuery::ListReserved => {
            let cfg = DialectConfig::for_dialect(dialect);
            let _ignored = write!(
                stdout,
                "Reserved Words (dialect: {}):{LF}",
                dialect.as_str()
            );
            for word in &cfg.reserved_words {
                let _ignored = write!(stdout, "{word}{LF}");
            }
            return;
        }
        DriverQuery::ListRegisters => &[
            "RETURN-CODE",
            "SORT-RETURN",
            "NUMBER-OF-CALL-PARAMETERS",
            "COB-CRT-STATUS",
            "TALLY",
            "WHEN-COMPILED",
            "XML-CODE",
            "XML-EVENT",
            "JSON-CODE",
            "JSON-STATUS",
        ],
        DriverQuery::ListIntrinsics => &[
            "ABS",
            "CHAR",
            "CONCATENATE",
            "CURRENT-DATE",
            "INTEGER-OF-DATE",
            "LENGTH",
            "LOWER-CASE",
            "MAX",
            "MIN",
            "MOD",
            "NUMVAL",
            "ORD",
            "REVERSE",
            "TRIM",
            "UPPER-CASE",
        ],
        DriverQuery::ListMnemonics => &[
            "CONSOLE",
            "SYSIN",
            "SYSOUT",
            "SYSERR",
            "ARGUMENT-NUMBER",
            "ARGUMENT-VALUE",
            "ENVIRONMENT-NAME",
            "ENVIRONMENT-VALUE",
            "SWITCH-0",
            "SWITCH-1",
        ],
        DriverQuery::ListSystem => &[
            "SYSTEM",
            "C$NARG",
            "C$PARAMSIZE",
            "C$CALLEDBY",
            "C$CHDIR",
            "C$SLEEP",
            "CBL_CHECK_FILE_EXIST",
            "CBL_OPEN_FILE",
            "CBL_READ_FILE",
            "CBL_WRITE_FILE",
            "CBL_CLOSE_FILE",
        ],
        DriverQuery::ListExceptions
        | DriverQuery::Version
        | DriverQuery::DumpVersion
        | DriverQuery::Help
        | DriverQuery::Info
        | DriverQuery::GenerateEbcdicTable(_) => &[
            "EC-ALL",
            "EC-ARGUMENT",
            "EC-BOUND",
            "EC-BOUND-SUBSCRIPT",
            "EC-BOUND-REF-MOD",
            "EC-DATA",
            "EC-I-O",
            "EC-PROGRAM",
            "EC-SIZE",
            "EC-SIZE-ZERO-DIVIDE",
        ],
    };
    for item in entries {
        let _ignored = write!(stdout, "{item}{LF}");
    }
}

/// Writes a multi-line `--help` usage banner (>= 20 lines so piped `head` exercises `BrokenPipe` cleanly).
///
/// # Arguments
///
/// * `label` - Driver binary display name.
/// * `stdout` - Output stream.
fn write_compiler_help(label: &str, stdout: &mut dyn Write) {
    let lines = [
        format!("Usage: {label} [options] <file...>"),
        String::new(),
        String::from("Options:"),
        String::from("  -h, --help                display this help and exit"),
        String::from("  -V, --version             display compiler version and exit"),
        String::from("  -i, --info                display compiler build information and exit"),
        String::from("  -v                        verbose compilation output"),
        String::from("  -q                        brief error diagnostics without binary prefix"),
        String::from("  -x                        build an executable program"),
        String::from("  -m                        build a dynamically loadable module (default)"),
        String::from("  -b                        combine all input files into a single module"),
        String::from("  -c                        compile and assemble, do not link"),
        String::from("  -C                        translate to intermediate C representation"),
        String::from("  -S                        compile only; do not assemble or link"),
        String::from(
            "  -E                        preprocess only; do not compile, assemble, or link",
        ),
        String::from("  -o <file>                 place the output into <file>"),
        String::from("  -I <directory>            add <directory> to copy/include search path"),
        String::from("  -L <directory>            add <directory> to library search path"),
        String::from("  -l <lib>                  link with library <lib>"),
        String::from("  -A <options>              add <options> to the C compile phase"),
        String::from("  -Q <options>              add <options> to the C link phase"),
        String::from("  -D <define>               define symbol for Compiler Directing Facility"),
        String::from("  -K <entry>                generate static CALL to <entry>"),
        String::from("  -M, -MD, -MF, -MT, -MP    generate Makefile dependency rules"),
        String::from("  --gentable=<ebcdic,ascii> generate EBCDIC/ASCII translation table"),
    ];
    for line in &lines {
        let _ignored = write!(stdout, "{line}{LF}");
    }
}

/// Writes `--info` build, runtime, and capability details.
///
/// # Arguments
///
/// * `label` - Driver binary display name.
/// * `stdout` - Output stream.
fn write_compiler_info(label: &str, stdout: &mut dyn Write) {
    let tc = coblang_codegen::active_llvm_toolchain_version();
    let info_lines = [
        format!("{label} ({}) 0.0.2", tc.info_compiler_label()),
        String::from("build environment"),
        String::from(tc.info_backend_line()),
        String::from("  C compiler       : cc"),
        String::from("  dynamic loading  : POSIX dlopen/dlsym"),
        String::from("  indexed file I/O : built-in transactional B+Tree ISAM"),
        String::from("  XML / JSON       : built-in streaming parser & generator"),
        String::from("  screen I/O       : built-in ANSI/VT100 terminal & PTY engine"),
        String::from("  math / decimal   : built-in 128-bit exact fixed-point decimal"),
    ];
    for line in &info_lines {
        let _ignored = write!(stdout, "{line}{LF}");
    }
}

/// Copybook resolver wrapper implementing `-MG` (treat missing copybooks as empty generated files).
#[derive(Debug)]
pub struct MgFallbackResolver<'a> {
    /// Underlying filesystem resolver.
    pub inner: &'a FilesystemCopybookResolver,
    /// Whether `-MG` fallback synthesis is enabled.
    pub assume_missing_generated: bool,
}

impl CopybookResolver for MgFallbackResolver<'_> {
    /// Resolves `name` via `self.inner`, or synthesizes a placeholder path when `-MG` is active.
    ///
    /// # Arguments
    ///
    /// * `name` - Requested copybook name.
    /// * `library` - Optional `IN <library>` directory/library name.
    /// * `caller_dir` - Directory containing the including source file.
    ///
    /// # Errors
    ///
    /// Propagates the underlying [`CopybookResolver`] error when `-MG` fallback synthesis is disabled.
    fn resolve_copybook(
        &self,
        name: &str,
        library: Option<&str>,
        caller_dir: &Path,
    ) -> Result<(PathBuf, String)> {
        match self.inner.resolve_copybook(name, library, caller_dir) {
            Ok(found) => Ok(found),
            Err(err) => {
                if self.assume_missing_generated {
                    let filename = if Path::new(name).extension().is_some() {
                        String::from(name)
                    } else {
                        format!("{name}.CPY")
                    };
                    let synth = match library {
                        Some(lib) => {
                            let clean_lib = lib.trim_matches('"').trim_matches(SQ);
                            Path::new(clean_lib).join(filename)
                        }
                        None => PathBuf::from(filename),
                    };
                    Ok((synth, String::new()))
                } else {
                    Err(err)
                }
            }
        }
    }
}

/// Collects ordered, deduplicated copybook relative paths registered in `source_map` since `start_file_idx`.
///
/// # Arguments
///
/// * `source_map` - [`SourceMap`] populated by preprocessing one source unit.
/// * `start_file_idx` - Raw `FileId` assigned to the root source file.
/// * `cwd` - Working directory stripped from absolute copybook paths.
#[must_use]
pub fn collect_ordered_copybooks(
    source_map: &SourceMap,
    start_file_idx: u32,
    cwd: &Path,
) -> Vec<String> {
    let canon_cwd = std::fs::canonicalize(cwd).ok();
    let mut seen = BTreeSet::new();
    let mut ordered = Vec::new();
    let mut idx = start_file_idx.saturating_add(1);
    while let Ok(sf) = source_map.get_file(FileId::new(idx)) {
        let raw_path = Path::new(sf.path());
        let resolved_path = if raw_path.is_relative() {
            cwd.join(raw_path)
        } else {
            raw_path.to_path_buf()
        };
        let canon_file = std::fs::canonicalize(&resolved_path);
        let rel_buf = if let (Ok(cf), Some(cc)) = (&canon_file, &canon_cwd)
            && let Ok(stripped) = cf.strip_prefix(cc)
        {
            stripped.to_path_buf()
        } else {
            raw_path.strip_prefix(cwd).unwrap_or(raw_path).to_path_buf()
        };
        let clean = rel_buf
            .to_string_lossy()
            .replace(BS, "/")
            .trim_start_matches("./")
            .to_owned();
        if !clean.is_empty() && seen.insert(clean.clone()) {
            ordered.push(clean);
        }
        idx = idx.saturating_add(1);
    }
    ordered
}

/// Host-default object extension emitted in Makefile dependency rules when no `-MT`/`-MQ` is specified.
#[cfg(windows)]
const DEFAULT_MAKEFILE_OBJ_EXT: &str = "obj";
/// Host-default object extension emitted in Makefile dependency rules when no `-MT`/`-MQ` is specified.
#[cfg(not(windows))]
const DEFAULT_MAKEFILE_OBJ_EXT: &str = "o";

/// Formats a single Makefile dependency rule (`<targets>:` + prerequisites + optional `-MP` phonies).
///
/// # Arguments
///
/// * `spec` - [`DependencyOutputSpec`] (`-MT`, `-MQ`, `-MP`).
/// * `input_display` - Root COBOL source path displayed as the first prerequisite.
/// * `copybooks` - Ordered list of copybook prerequisites.
#[must_use]
pub fn format_makefile_rule(
    spec: &DependencyOutputSpec,
    input_display: &str,
    copybooks: &[String],
) -> String {
    let target_header = if spec.targets.is_empty() {
        let stem = Path::new(input_display)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("a");
        format!("{stem}.{DEFAULT_MAKEFILE_OBJ_EXT}")
    } else {
        spec.targets
            .iter()
            .map(|t| match t {
                DependencyTarget::Literal(s) => s.clone(),
                DependencyTarget::Quoted(s) => quote_makefile_target(s),
            })
            .collect::<Vec<_>>()
            .join(" ")
    };

    let mut all_prereqs = Vec::with_capacity(1 + copybooks.len());
    all_prereqs.push(input_display.replace(BS, "/"));
    all_prereqs.extend(copybooks.iter().cloned());

    let mut out = format!("{target_header}:");
    for item in &all_prereqs {
        let _ignored = write!(out, " {BS}{LF} {item}");
    }
    out.push(LF);
    out.push(LF);

    if spec.emit_phony_targets {
        for dep in copybooks {
            let _ignored = write!(out, "{dep}:{LF}{LF}");
        }
    }
    out
}

/// Escapes `$`, `#`, and spaces in a Make target string (`-MQ`).
///
/// # Arguments
///
/// * `raw` - Raw `-MQ` target text.
#[must_use]
pub fn quote_makefile_target(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    for ch in raw.chars() {
        match ch {
            '$' => out.push_str("$$"),
            '#' => {
                out.push(BS);
                out.push('#');
            }
            ' ' => {
                out.push(BS);
                out.push(' ');
            }
            other => out.push(other),
        }
    }
    out
}

/// Creates the parent directory of `path` when `path` resides inside a non-empty directory.
///
/// # Arguments
///
/// * `path` - Output file path whose parent directory should exist.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError::Io`] if directory creation fails.
pub fn ensure_parent_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

/// Writes accumulated Makefile dependency rules to `-MF <file>`, `<output_or_stem>.d` (`-MD`), or `stdout` (`-M`).
///
/// # Arguments
///
/// * `spec` - [`DependencyOutputSpec`].
/// * `explicit_output_path` - Cleaned `-o` path if supplied on CLI.
/// * `primary_input` - First input source path.
/// * `rules_text` - Rendered Makefile rules text.
/// * `cwd` - Working directory.
/// * `stdout` - Standard output stream (used when `-M` has no `-MF`).
///
/// # Errors
///
/// Propagates filesystem write errors.
pub fn write_dependency_rules(
    spec: &DependencyOutputSpec,
    explicit_output_path: Option<&str>,
    primary_input: Option<&str>,
    rules_text: &str,
    cwd: &Path,
    stdout: &mut dyn Write,
) -> Result<()> {
    if let Some(mf) = &spec.output_file {
        let target = cwd.join(mf);
        ensure_parent_dir(&target)?;
        std::fs::write(target, rules_text.as_bytes())?;
        return Ok(());
    }
    if spec.mode == DependencyEmissionMode::SideEffectMd {
        let base_path = explicit_output_path.map_or_else(
            || {
                let stem = primary_input
                    .and_then(|s| Path::new(s).file_stem())
                    .and_then(|s| s.to_str())
                    .unwrap_or("a");
                cwd.join(format!("{stem}.o"))
            },
            |out_p| cwd.join(out_p),
        );
        let dep_path = base_path.with_extension("d");
        ensure_parent_dir(&dep_path)?;
        std::fs::write(dep_path, rules_text.as_bytes())?;
        return Ok(());
    }
    stdout.write_all(rules_text.as_bytes())?;
    Ok(())
}

/// C function parameter arity bounds parsed from an `--include <header.h>` prototype.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CPrototypeArity {
    /// Minimum required positional arguments.
    min_args: usize,
    /// Maximum allowed positional arguments (`usize::MAX` for variadic `...`).
    max_args: usize,
}

/// Validates static `CALL` statements in `tokens` against C prototypes declared in `--include <header.h>`.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options (`c_include_headers`, `include_dirs`, `link_binding`, `static_entries`).
/// * `tokens` - Preprocessed COBOL token stream for the current compilation unit.
/// * `cwd` - Working directory.
/// * `label` - Driver binary label for error diagnostics.
/// * `stderr` - Diagnostic error writer.
pub fn validate_c_include_headers(
    parsed: &ParsedDriverInvocation,
    tokens: &[PpToken],
    cwd: &Path,
    label: &str,
    stderr: &mut dyn Write,
) -> bool {
    if parsed.c_include_headers.is_empty() {
        return true;
    }
    let mut prototypes: BTreeMap<String, CPrototypeArity> = BTreeMap::new();
    for raw_hdr in &parsed.c_include_headers {
        let clean_hdr = strip_return_path_wrapper(raw_hdr);
        let Some(hdr_text) = read_c_header(&clean_hdr, &parsed.include_dirs, cwd) else {
            let _ignored = write!(
                stderr,
                "{label}: error: {clean_hdr}: No such file or directory{LF}"
            );
            return false;
        };
        if !has_balanced_c_header_delimiters(&hdr_text) {
            let _ignored = write!(
                stderr,
                "{label}: error: {clean_hdr}: invalid C header syntax{LF}"
            );
            return false;
        }
        extract_c_prototypes(&hdr_text, &mut prototypes);
    }

    for (callee, arg_count, explicit_static) in extract_literal_calls(tokens) {
        let is_static_call = explicit_static
            || parsed.link_binding == LinkBindingMode::ForceStaticAll
            || parsed.static_entries.iter().any(|s| s == &callee);
        if is_static_call
            && let Some(arity) = prototypes.get(&callee)
            && !(arg_count >= arity.min_args && arg_count <= arity.max_args)
        {
            let _ignored = write!(
                stderr,
                "{label}: error: conflicting types / argument count for static CALL '{callee}': passed {arg_count}, prototype expects {}{LF}",
                arity.min_args
            );
            return false;
        }
    }
    true
}

/// Verifies that stripped C header text has balanced `{}` and `()` delimiters.
///
/// # Arguments
///
/// * `hdr_text` - Raw C header contents.
#[must_use]
fn has_balanced_c_header_delimiters(hdr_text: &str) -> bool {
    let stripped = strip_c_comments(hdr_text);
    let mut brace_depth = 0_i32;
    let mut paren_depth = 0_i32;
    for ch in stripped.chars() {
        match ch {
            '{' => brace_depth += 1,
            '}' => {
                brace_depth -= 1;
                if brace_depth < 0 {
                    return false;
                }
            }
            '(' => paren_depth += 1,
            ')' => {
                paren_depth -= 1;
                if paren_depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    brace_depth == 0 && paren_depth == 0
}

/// Strips optional Autotest `$(_return_path ...)` wrappers around paths.
///
/// # Arguments
///
/// * `raw` - Raw path token.
#[must_use]
pub fn strip_return_path_wrapper(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed
        .strip_prefix("$(_return_path ")
        .and_then(|s| s.strip_suffix(')'))
    {
        return inner.trim().trim_matches('"').to_owned();
    }
    String::from(trimmed)
}

/// Searches `cwd` and `-I` include directories for a C header file and returns its contents.
///
/// # Arguments
///
/// * `hdr` - Header path or filename.
/// * `include_dirs` - `-I` search directories.
/// * `cwd` - Working directory.
#[must_use]
fn read_c_header(hdr: &str, include_dirs: &[String], cwd: &Path) -> Option<String> {
    let p = Path::new(hdr);
    if p.is_absolute() && p.is_file() {
        return std::fs::read_to_string(p).ok();
    }
    let rel_cwd = cwd.join(p);
    if rel_cwd.is_file() {
        return std::fs::read_to_string(rel_cwd).ok();
    }
    for dir in include_dirs {
        let candidate = cwd.join(dir.trim_end_matches(['/', BS])).join(p);
        if candidate.is_file() {
            return std::fs::read_to_string(candidate).ok();
        }
    }
    None
}

/// Parses top-level C function prototypes (`ret name(params);`) from `header_text`.
///
/// # Arguments
///
/// * `header_text` - Raw C header contents.
/// * `out` - Map populated with `(function_name, CPrototypeArity)`.
fn extract_c_prototypes(header_text: &str, out: &mut BTreeMap<String, CPrototypeArity>) {
    let uncommented = strip_c_comments(header_text);
    for decl in uncommented.split(';') {
        let clean: String = decl
            .lines()
            .filter(|ln| !ln.trim_start().starts_with('#'))
            .collect::<Vec<_>>()
            .join(" ");
        let trimmed = clean.trim();
        if trimmed.is_empty() || trimmed.starts_with("typedef ") {
            continue;
        }
        if let Some((before_paren, rest)) = trimmed.split_once('(')
            && let Some((params, _)) = rest.rsplit_once(')')
            && let Some(fn_name) = before_paren
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .rfind(|tok| !tok.is_empty())
        {
            let p_trim = params.trim();
            let arity = if p_trim.is_empty() || p_trim == "void" {
                CPrototypeArity {
                    min_args: 0,
                    max_args: 0,
                }
            } else {
                let parts: Vec<&str> = p_trim.split(',').map(str::trim).collect();
                if parts.last().copied() == Some("...") {
                    CPrototypeArity {
                        min_args: parts.len().saturating_sub(1),
                        max_args: usize::MAX,
                    }
                } else {
                    CPrototypeArity {
                        min_args: parts.len(),
                        max_args: parts.len(),
                    }
                }
            };
            out.insert(String::from(fn_name), arity);
        }
    }
}

/// Strips `/* ... */` block comments and `// ...` line comments from C header text.
///
/// # Arguments
///
/// * `src` - Raw C source text.
#[must_use]
fn strip_c_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '/' && chars.peek().copied() == Some('*') {
            let _ignored = chars.next();
            let mut prev_star = false;
            for inner in chars.by_ref() {
                if prev_star && inner == '/' {
                    break;
                }
                prev_star = inner == '*';
            }
            out.push(' ');
        } else if c == '/' && chars.peek().copied() == Some('/') {
            for inner in chars.by_ref() {
                if inner == LF {
                    out.push(LF);
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Scans preprocessed COBOL tokens for `CALL [STATIC] "<callee>" [USING ...]` and counts arguments.
///
/// # Arguments
///
/// * `tokens` - Preprocessed token slice.
#[must_use]
fn extract_literal_calls(tokens: &[PpToken]) -> Vec<(String, usize, bool)> {
    let mut calls = Vec::new();
    let mut idx = 0_usize;
    while let Some(tok) = tokens.get(idx) {
        if tok.text.eq_ignore_ascii_case("CALL") {
            let mut cur = idx + 1;
            let mut explicit_static = false;
            if let Some(modifier) = tokens.get(cur) {
                if modifier.text.eq_ignore_ascii_case("STATIC") {
                    explicit_static = true;
                    cur += 1;
                } else if modifier.text.eq_ignore_ascii_case("DYNAMIC") {
                    cur += 1;
                }
            }
            if let Some(callee_tok) = tokens.get(cur)
                && matches!(callee_tok.kind, PpTokenKind::StringLiteral)
            {
                let callee = trim_cobol_quotes(&callee_tok.text);
                let args = count_call_using_args(tokens, cur + 1);
                calls.push((callee, args, explicit_static));
            }
        }
        idx += 1;
    }
    calls
}

/// Strips outer single or double quotes from a COBOL alphanumeric literal token.
///
/// # Arguments
///
/// * `raw` - Raw literal token text (e.g. `"f"` or `'f'`).
#[must_use]
fn trim_cobol_quotes(raw: &str) -> String {
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with(SQ) && raw.ends_with(SQ)))
    {
        return raw.get(1..raw.len() - 1).unwrap_or_default().to_owned();
    }
    String::from(raw)
}

/// Counts positional `USING` arguments following a `CALL "<callee>"` token up to statement end.
///
/// # Arguments
///
/// * `tokens` - Preprocessed token stream.
/// * `start_idx` - Token index immediately after `<callee>`.
#[must_use]
fn count_call_using_args(tokens: &[PpToken], start_idx: usize) -> usize {
    let mut idx = start_idx;
    let mut in_using = false;
    let mut count = 0_usize;
    let mut paren_depth = 0_usize;

    while let Some(tok) = tokens.get(idx) {
        let up = tok.text.to_ascii_uppercase();
        if tok.text == "(" {
            paren_depth = paren_depth.saturating_add(1);
            idx += 1;
            continue;
        }
        if tok.text == ")" {
            paren_depth = paren_depth.saturating_sub(1);
            idx += 1;
            continue;
        }
        if paren_depth > 0 {
            idx += 1;
            continue;
        }
        if tok.text == "."
            || matches!(
                up.as_str(),
                "END-CALL" | "RETURNING" | "GIVING" | "ON" | "NOT" | "EXCEPTION" | "OVERFLOW"
            )
        {
            break;
        }
        if up == "USING" {
            in_using = true;
            idx += 1;
            continue;
        }
        if in_using {
            if matches!(
                up.as_str(),
                "BY" | "REFERENCE" | "CONTENT" | "VALUE" | "OPTIONAL" | "UNSIGNED" | "SIGNED"
            ) {
                idx += 1;
                continue;
            }
            if matches!(up.as_str(), "ADDRESS" | "LENGTH")
                && tokens
                    .get(idx + 1)
                    .is_some_and(|n| n.text.eq_ignore_ascii_case("OF"))
            {
                idx += 2;
                continue;
            }
            if matches!(up.as_str(), "OF" | "IN") {
                idx += 2;
                continue;
            }
            if up == "SIZE" {
                idx += 2;
                if tokens
                    .get(idx - 1)
                    .is_some_and(|n| n.text.eq_ignore_ascii_case("IS"))
                {
                    idx += 1;
                }
                continue;
            }
            count += 1;
        }
        idx += 1;
    }
    count
}

/// Renders diagnostics from `sink`, applying EOF empty-unit line normalization,
/// `-fdiagnostics-absolute-paths`, and `-fdiagnostics-show-caret`.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options (`extra_flags` inspected for `-fdiagnostics-*`).
/// * `source_map` - [`SourceMap`] containing loaded source files.
/// * `sink` - Collected [`DiagnosticSink`].
/// * `cwd` - Working directory used when `-fdiagnostics-absolute-paths` is active.
/// * `empty_unit_eof` - Optional `(file_path, eof_line)` when preprocessing yielded zero tokens.
///
/// # Errors
///
/// Propagates [`SourceMap`] span lookup errors.
pub fn render_diagnostics_with_caret(
    parsed: &ParsedDriverInvocation,
    source_map: &SourceMap,
    sink: &DiagnosticSink,
    cwd: &Path,
    empty_unit_eof: Option<(&str, u32)>,
) -> Result<String> {
    let mut show_caret = false;
    let mut show_line_nums = true;
    let mut abs_paths = false;
    let mut show_option = parsed.flavor == DriverFlavor::Cobc;
    for flag in &parsed.extra_flags {
        match flag.as_str() {
            "-fdiagnostics-plain-output" => {
                show_caret = false;
                show_line_nums = false;
            }
            "-fdiagnostics-show-caret" => show_caret = true,
            "-fno-diagnostics-show-caret" => show_caret = false,
            "-fdiagnostics-show-line-numbers" => show_line_nums = true,
            "-fno-diagnostics-show-line-numbers" => show_line_nums = false,
            "-fdiagnostics-absolute-paths" => abs_paths = true,
            "-fno-diagnostics-absolute-paths" => abs_paths = false,
            "-fdiagnostics-show-option" => show_option = true,
            "-fno-diagnostics-show-option" => show_option = false,
            _ => {}
        }
    }

    if parsed.flavor != DriverFlavor::Cobc
        && !show_caret
        && !abs_paths
        && !show_option
        && empty_unit_eof.is_none()
        && sink.diagnostics().iter().all(|d| d.primary_span.is_some())
    {
        return sink.render_all(source_map);
    }

    let ordered = order_diagnostics_for_rendering(sink.diagnostics(), parsed.flavor);
    let mut out = String::new();
    let mut last_caret: Option<(FileId, usize)> = None;
    for diag in ordered {
        let single_line = format_single_diagnostic(
            diag,
            source_map,
            parsed.flavor,
            abs_paths,
            OptionFlagVisibility::from_bool(show_option),
            cwd,
        )?;
        let (adjusted_header, target_line) = adjust_empty_eof_header(
            &single_line,
            diag,
            source_map,
            parsed.flavor,
            empty_unit_eof,
            abs_paths,
            cwd,
        );
        out.push_str(&adjusted_header);

        if show_caret {
            let caret_target = diag.primary_span.map_or_else(
                || {
                    if let Some(eof_ln) = target_line
                        && let Ok(sf) = source_map.get_file(FileId::new(0))
                    {
                        Some((FileId::new(0), sf.content(), eof_ln as usize))
                    } else {
                        None
                    }
                },
                |span| {
                    source_map
                        .get_file(span.file_id)
                        .and_then(|sf| {
                            source_map.resolve_span(span).map(|loc| {
                                (
                                    span.file_id,
                                    sf.content(),
                                    target_line.unwrap_or_else(|| loc.line.get()) as usize,
                                )
                            })
                        })
                        .ok()
                },
            );
            if let Some((fid, content, disp_line)) = caret_target {
                let min_start = match last_caret {
                    Some((prev_fid, prev_end)) if prev_fid == fid && disp_line > prev_end => {
                        prev_end.saturating_add(1)
                    }
                    _ => 1,
                };
                if let Some(printed_end) = append_caret_context(
                    &mut out,
                    content,
                    disp_line,
                    min_start,
                    CaretGutterStyle::from_line_nums(show_line_nums),
                    diag.code == DiagnosticCode::E0003Syntax,
                ) {
                    last_caret = Some((fid, printed_end));
                }
            }
        }
    }
    Ok(out)
}

/// Orders diagnostics for rendering, sorting post-preprocessor syntax/sema diagnostics by span in `cobc` mode.
///
/// # Arguments
///
/// * `diags` - Diagnostics slice from [`DiagnosticSink`].
/// * `flavor` - Active [`DriverFlavor`].
#[must_use]
fn order_diagnostics_for_rendering(
    diags: &[coblang_diag::Diagnostic],
    flavor: DriverFlavor,
) -> Vec<&coblang_diag::Diagnostic> {
    let mut refs: Vec<&coblang_diag::Diagnostic> = diags.iter().collect();
    if flavor == DriverFlavor::Cobc {
        let pp_prefix = refs
            .iter()
            .take_while(|d| {
                matches!(
                    d.code,
                    DiagnosticCode::E0001Preprocessor
                        | DiagnosticCode::E0002Lexical
                        | DiagnosticCode::W0005SourceLayout
                )
            })
            .count();
        let (_, post_pp) = refs.split_at_mut(pp_prefix);
        post_pp.sort_by_key(|d| {
            d.primary_span.map_or((u32::MAX, u32::MAX), |sp| {
                (sp.file_id.as_u32(), sp.start.as_u32())
            })
        });
    }
    refs
}

/// Whether `-fdiagnostics-show-option` suffixes (`[-W...]`) are appended to diagnostic messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OptionFlagVisibility {
    /// Omit `[-W...]` suffix.
    HideOption,
    /// Append `[-W...]` / `[-Werror=...]` suffix.
    ShowOption,
}

impl OptionFlagVisibility {
    /// Classifies `-fdiagnostics-show-option` flag into [`OptionFlagVisibility`].
    ///
    /// # Arguments
    ///
    /// * `enabled` - `true` when `-fdiagnostics-show-option` is active.
    #[must_use]
    const fn from_bool(enabled: bool) -> Self {
        if enabled {
            Self::ShowOption
        } else {
            Self::HideOption
        }
    }
}

/// Gutter width and line-number style for `-fdiagnostics-show-caret` source context lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaretGutterStyle {
    /// Compact 3-column gutter (`" > "` / `"   "`, 78 max source characters).
    Compact,
    /// 8-column line-numbered gutter (`"{ln:5} > "` / `"{ln:5} | "`, 73 max source characters).
    WithLineNumbers,
}

impl CaretGutterStyle {
    /// Classifies `-fdiagnostics-show-line-numbers` flag into [`CaretGutterStyle`].
    ///
    /// # Arguments
    ///
    /// * `show_line_nums` - `true` when `-fdiagnostics-show-line-numbers` is active.
    #[must_use]
    const fn from_line_nums(show_line_nums: bool) -> Self {
        if show_line_nums {
            Self::WithLineNumbers
        } else {
            Self::Compact
        }
    }
}

/// Formats a single [`coblang_diag::Diagnostic`] (plus expansion trace and notes) for driver output.
///
/// # Arguments
///
/// * `diag` - Diagnostic record to format.
/// * `source_map` - [`SourceMap`] used to resolve spans.
/// * `flavor` - Active [`DriverFlavor`].
/// * `abs_paths` - Whether `-fdiagnostics-absolute-paths` was requested.
/// * `option_vis` - Whether `-fdiagnostics-show-option` was requested.
/// * `cwd` - Working directory for resolving relative paths.
///
/// # Errors
///
/// Propagates [`SourceMap`] span resolution errors.
fn format_single_diagnostic(
    diag: &coblang_diag::Diagnostic,
    source_map: &SourceMap,
    flavor: DriverFlavor,
    abs_paths: bool,
    option_vis: OptionFlagVisibility,
    cwd: &Path,
) -> Result<String> {
    let mut buf = String::new();
    let msg_with_opt = if option_vis == OptionFlagVisibility::ShowOption
        && let Some(grp) = diag.warning_group
    {
        let stem = if diag.code == DiagnosticCode::W0005SourceLayout
            && diag.message == "line not terminated by a newline"
        {
            "missing-newline"
        } else {
            grp.flag_name()
        };
        if diag.severity == coblang_common::DiagnosticSeverity::Error {
            format!("{} [-Werror={stem}]", diag.message)
        } else {
            format!("{} [-W{stem}]", diag.message)
        }
    } else {
        diag.message.clone()
    };
    let hdr_ctx = DiagHeaderRenderCtx {
        source_map,
        flavor,
        abs_paths,
        cwd,
    };
    append_diag_header(
        &mut buf,
        &hdr_ctx,
        diag.primary_span,
        diag.severity,
        &msg_with_opt,
    )?;
    if let Some(span) = diag.primary_span {
        for (call_loc, kind) in source_map.unwind_expansion_chain(span)? {
            let f_disp = resolve_display_file_path(&call_loc.file_path, abs_paths, cwd);
            if flavor == DriverFlavor::Cobc {
                let _ignored = write!(
                    buf,
                    "{f_disp}:{}: note: {}{LF}",
                    call_loc.line.get(),
                    kind.diagnostic_note_text()
                );
            } else {
                let _ignored = write!(
                    buf,
                    "{f_disp}:{}:{}: note: {}{LF}",
                    call_loc.line.get(),
                    call_loc.column.get(),
                    kind.diagnostic_note_text()
                );
            }
        }
    }
    for note in &diag.notes {
        append_diag_header(
            &mut buf,
            &hdr_ctx,
            note.span,
            coblang_common::DiagnosticSeverity::Note,
            &note.message,
        )?;
    }
    Ok(buf)
}

/// Removes `STATIC` / `DYNAMIC` call-convention modifier tokens immediately following `CALL`
/// and returns any static callee names discovered from `CALL STATIC "<callee>"`.
///
/// # Arguments
///
/// * `tokens` - Mutable preprocessed token vector.
pub fn strip_call_convention_modifiers(tokens: &mut Vec<PpToken>) -> Vec<String> {
    let mut static_callees = Vec::new();
    let mut out = Vec::with_capacity(tokens.len());
    let mut idx = 0_usize;
    while let Some(tok) = tokens.get(idx) {
        out.push(tok.clone());
        if tok.text.eq_ignore_ascii_case("CALL")
            && let Some(next_tok) = tokens.get(idx + 1)
        {
            if next_tok.text.eq_ignore_ascii_case("STATIC") {
                if let Some(callee_tok) = tokens.get(idx + 2)
                    && matches!(callee_tok.kind, PpTokenKind::StringLiteral)
                {
                    static_callees.push(trim_cobol_quotes(&callee_tok.text));
                }
                idx += 2;
                continue;
            }
            if next_tok.text.eq_ignore_ascii_case("DYNAMIC") {
                idx += 2;
                continue;
            }
        }
        idx += 1;
    }
    *tokens = out;
    static_callees
}

/// Shared formatting options for rendering diagnostic headers and notes.
#[derive(Debug, Clone, Copy)]
struct DiagHeaderRenderCtx<'a> {
    /// [`SourceMap`] for span resolution.
    source_map: &'a SourceMap,
    /// Active [`DriverFlavor`].
    flavor: DriverFlavor,
    /// Whether `-fdiagnostics-absolute-paths` was requested.
    abs_paths: bool,
    /// Working directory for absolute path expansion.
    cwd: &'a Path,
}

/// Formats and appends a single diagnostic or note header line (`file:line: error: msg`).
///
/// # Arguments
///
/// * `buf` - Output accumulator.
/// * `ctx` - Shared [`DiagHeaderRenderCtx`] containing source map, flavor, and path options.
/// * `span` - Optional diagnostic span.
/// * `severity` - Diagnostic severity.
/// * `message` - Diagnostic message text.
///
/// # Errors
///
/// Propagates [`SourceMap`] span lookup errors.
fn append_diag_header(
    buf: &mut String,
    ctx: &DiagHeaderRenderCtx<'_>,
    span: Option<coblang_common::SourceSpan>,
    severity: coblang_common::DiagnosticSeverity,
    message: &str,
) -> Result<()> {
    let DiagHeaderRenderCtx {
        source_map,
        flavor,
        abs_paths,
        cwd,
    } = *ctx;
    let effective_msg = format_cobc_diagnostic_message(source_map, span, message, flavor);
    if let Some(sp) = span {
        let loc = source_map.resolve_span(sp)?;
        let f_disp = resolve_display_file_path(&loc.file_path, abs_paths, cwd);
        if flavor == DriverFlavor::Cobc {
            let _ignored = write!(
                buf,
                "{f_disp}:{}: {}: {effective_msg}{LF}",
                loc.line.get(),
                severity.as_str()
            );
        } else {
            let _ignored = write!(
                buf,
                "{f_disp}:{}:{}: {}: {effective_msg}{LF}",
                loc.line.get(),
                loc.column.get(),
                severity.as_str()
            );
        }
    } else if let Ok(sf) = source_map.get_file(FileId::new(0)) {
        let f_disp = resolve_display_file_path(sf.path(), abs_paths, cwd);
        let _ignored = write!(buf, "{f_disp}: {}: {effective_msg}{LF}", severity.as_str());
    } else {
        let _ignored = write!(buf, "coblang: {}: {effective_msg}{LF}", severity.as_str());
    }
    Ok(())
}

/// Normalizes `cobc`-flavored diagnostic messages for missing `COPY ... IN <lib>` and unexpected verb tokens.
///
/// # Arguments
///
/// * `source_map` - [`SourceMap`] used to inspect the originating `COPY` line.
/// * `span` - Optional diagnostic span.
/// * `message` - Raw internal diagnostic text.
/// * `flavor` - Active [`DriverFlavor`].
#[must_use]
fn format_cobc_diagnostic_message(
    source_map: &SourceMap,
    span: Option<coblang_common::SourceSpan>,
    message: &str,
    flavor: DriverFlavor,
) -> String {
    if flavor != DriverFlavor::Cobc {
        return String::from(message);
    }
    let copy_split = message
        .split_once("copybook `")
        .and_then(|(_, rest)| rest.split_once("`: "));
    if let Some((book, tail)) = copy_split {
        if let Some(sp) = span
            && let Ok(sf) = source_map.get_file(sp.file_id)
            && let Ok(loc) = source_map.resolve_span(sp)
            && let Some(src_line) = sf
                .content()
                .lines()
                .nth(loc.line.get().saturating_sub(1) as usize)
            && let Some(lib) = extract_copy_in_library(src_line)
        {
            return format!("{lib}/{book}: {tail}");
        }
        return format!("{book}: {tail}");
    }
    if message.starts_with("unknown or invalid COBOL verb `") {
        return String::from("syntax error, unexpected Identifier");
    }
    String::from(message)
}

/// Extracts an optional `IN <lib>` / `OF <lib>` directory token from a single `COPY` source line.
///
/// # Arguments
///
/// * `src_line` - Raw source line containing `COPY`.
#[must_use]
fn extract_copy_in_library(src_line: &str) -> Option<String> {
    let tokens: Vec<&str> = src_line.split_whitespace().collect();
    for (i, tok) in tokens.iter().enumerate() {
        if (tok.eq_ignore_ascii_case("IN") || tok.eq_ignore_ascii_case("OF"))
            && let Some(raw_lib) = tokens.get(i + 1)
        {
            let cleaned = raw_lib
                .trim_end_matches('.')
                .trim_matches('"')
                .trim_matches('\'');
            if !cleaned.is_empty() {
                return Some(String::from(cleaned));
            }
        }
    }
    None
}

/// Strips a Win32 verbatim extended-length prefix (`//?/` after forward-slash normalization) from `path`.
///
/// # Arguments
///
/// * `path` - Forward-slash normalized path string.
#[must_use]
pub fn strip_win32_verbatim_prefix(path: &str) -> &str {
    path.strip_prefix("//?/").unwrap_or(path)
}

/// Formats `raw_path` as an absolute forward-slash path when `abs_paths` is enabled.
///
/// # Arguments
///
/// * `raw_path` - File path recorded in [`SourceMap`].
/// * `abs_paths` - Whether `-fdiagnostics-absolute-paths` is active.
/// * `cwd` - Working directory.
#[must_use]
fn resolve_display_file_path(raw_path: &str, abs_paths: bool, cwd: &Path) -> String {
    if !abs_paths {
        return String::from(raw_path);
    }
    let p = Path::new(raw_path);
    let full = if p.is_absolute() {
        p.to_path_buf()
    } else {
        let fallback = cwd.to_path_buf();
        let base = cwd.canonicalize().unwrap_or(fallback);
        base.join(p)
    };
    let normalized = full.to_string_lossy().replace(BS, "/");
    String::from(strip_win32_verbatim_prefix(&normalized))
}

/// Rewrites `<file>:1:...` or spanless `coblang: error: ...` to `<file>:<eof>: error: PROGRAM-ID header missing`
/// when an input had 0 tokens, and normalizes `cobc` `-Wmissing-newline` line numbers.
///
/// # Arguments
///
/// * `rendered` - Base single-diagnostic text.
/// * `diag` - Originating [`coblang_diag::Diagnostic`].
/// * `source_map` - [`SourceMap`] containing loaded source files.
/// * `flavor` - Active [`DriverFlavor`].
/// * `empty_unit_eof` - Optional `(file_path, eof_line)` for an all-comment/empty file.
/// * `abs_paths` - Whether `-fdiagnostics-absolute-paths` was requested.
/// * `cwd` - Working directory for absolute path expansion.
#[must_use]
fn adjust_empty_eof_header(
    rendered: &str,
    diag: &coblang_diag::Diagnostic,
    source_map: &SourceMap,
    flavor: DriverFlavor,
    empty_unit_eof: Option<(&str, u32)>,
    abs_paths: bool,
    cwd: &Path,
) -> (String, Option<u32>) {
    if diag.code == DiagnosticCode::E0003Syntax
        && let Some((f_path, eof_line)) = empty_unit_eof
    {
        let disp_path = resolve_display_file_path(f_path, abs_paths, cwd);
        if rendered.starts_with(&format!("{disp_path}:1:"))
            || rendered.starts_with(&format!("{disp_path}: error:"))
            || rendered.starts_with("coblang: error:")
        {
            return (
                format!("{disp_path}:{eof_line}: error: PROGRAM-ID header missing{LF}"),
                Some(eof_line),
            );
        }
    }
    if flavor == DriverFlavor::Cobc
        && diag.code == DiagnosticCode::W0005SourceLayout
        && diag.message == "line not terminated by a newline"
    {
        let fid = diag.primary_span.map_or(FileId::new(0), |s| s.file_id);
        if let Ok(sf) = source_map.get_file(fid) {
            let raw_lines = u32::try_from(sf.content().lines().count()).unwrap_or(1);
            let target_ln = if empty_unit_eof.is_some() {
                raw_lines
            } else {
                raw_lines.saturating_add(1)
            };
            let disp_path = resolve_display_file_path(sf.path(), abs_paths, cwd);
            let sev_lbl = if diag.severity == coblang_common::DiagnosticSeverity::Error {
                "error: "
            } else {
                "warning: "
            };
            let tail = rendered.split_once(sev_lbl).map_or("", |(_, t)| t);
            return (
                format!("{disp_path}:{target_ln}: {sev_lbl}{tail}"),
                Some(target_ln),
            );
        }
    }
    (String::from(rendered), None)
}

/// Appends up to 2 context lines around `line_1based` starting no earlier than `min_start`.
///
/// # Arguments
///
/// * `out` - Destination string buffer.
/// * `content` - Full source file content.
/// * `line_1based` - 1-based line number of the diagnostic.
/// * `min_start` - Minimum 1-based line number not yet printed for this file.
/// * `gutter_style` - Compact vs line-numbered caret gutter style.
/// * `is_syntax_eof_diag` - Whether the diagnostic is an `E0003Syntax` EOF diagnostic.
fn append_caret_context(
    out: &mut String,
    content: &str,
    line_1based: usize,
    min_start: usize,
    gutter_style: CaretGutterStyle,
    is_syntax_eof_diag: bool,
) -> Option<usize> {
    let has_trailing_nl = content.is_empty() || content.ends_with(LF);
    let mut raw_lines: Vec<&str> = if content.is_empty() {
        Vec::new()
    } else {
        content
            .split(LF)
            .map(|l| l.strip_suffix(CR).unwrap_or(l))
            .collect()
    };
    if content.ends_with(LF) {
        let _ignored = raw_lines.pop();
    }
    let total = raw_lines.len();
    if is_syntax_eof_diag && !has_trailing_nl && line_1based > total {
        return None;
    }
    let max_line = if has_trailing_nl { total + 1 } else { total };
    let start = line_1based.saturating_sub(2).max(min_start);
    let end = (line_1based + 2).min(max_line);
    if start > end {
        return None;
    }

    for ln in start..=end {
        let is_focus = ln == line_1based;
        let text = raw_lines.get(ln - 1).map_or_else(
            || String::from("<EOF>"),
            |src_ln| format_caret_line(src_ln, gutter_style, !has_trailing_nl && ln == total),
        );
        let sep = if is_focus { '>' } else { '|' };
        if gutter_style == CaretGutterStyle::WithLineNumbers {
            let _ignored = write!(out, "{ln:5} {sep} {text}{LF}");
        } else if is_focus {
            let _ignored = write!(out, " > {text}{LF}");
        } else {
            let _ignored = write!(out, "   {text}{LF}");
        }
    }
    Some(end)
}

/// Trims trailing spaces/tabs, expands interior tabs, and truncates to `GnuCOBOL`'s 85-column caret width.
///
/// # Arguments
///
/// * `line` - Single source line without trailing CR/LF.
/// * `gutter_style` - 8-column line-number gutter (`73` max chars) vs 3-column gutter (`78` max chars).
/// * `append_inline_eof` - Whether `<EOF>` should be appended when the final line lacks a trailing newline and fits.
#[must_use]
fn format_caret_line(
    line: &str,
    gutter_style: CaretGutterStyle,
    append_inline_eof: bool,
) -> String {
    let trimmed = line.trim_end_matches([' ', TAB]);
    let expanded = trimmed.replace(TAB, "        ");
    let max_chars = if gutter_style == CaretGutterStyle::WithLineNumbers {
        73
    } else {
        78
    };
    if expanded.chars().count() > max_chars {
        let prefix: String = expanded.chars().take(max_chars).collect();
        format!("{prefix} ...")
    } else if append_inline_eof {
        format!("{expanded}<EOF>")
    } else {
        expanded
    }
}
