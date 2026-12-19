//! Zero-dependency ESM `.mjs` and strict `.d.ts` TypeScript host glue generator for Browser,
//! Node.js, Deno, Bun, and Cloudflare Workers (`WebAssembly.instantiate`, `MemoryVfs`, virtual
//! UTF-8 `stdin`/`stdout`/`stderr`, `24x80` `VirtualGridBackend` snapshots, and typed COBOL exports).

#![forbid(unsafe_code)]

use std::collections::{BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use coblang_common::{CoblangError, Result, SymbolId};
use coblang_diag::SymbolInterner;
use coblang_hir::{HirProgram, HirStmt, ResolvedHirModule};

/// Exported COBOL `PROGRAM-ID`, `ENTRY`, or `FUNCTION-ID` callable bound into the generated JS/TS host wrapper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsGlueExportedEntry {
    /// Raw WebAssembly export symbol name (e.g. `"CALC_TAX"` or `"PROG1"`).
    pub wasm_export_name: String,
    /// Sanitized camelCase JavaScript/TypeScript wrapper method name (e.g. `"calcTax"` or `"prog1"`).
    pub js_method_name: String,
    /// Number of formal pointer/value parameters (`0..`).
    pub arity: usize,
}

/// Configuration controlling `.mjs` and `.d.ts` host glue generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsGlueGenOptions {
    /// Output filename stem (`<stem>.mjs` and `<stem>.d.ts`).
    pub module_stem: String,
    /// Default relative `.wasm` URL/filename (`"<stem>.wasm"`).
    pub default_wasm_filename: String,
    /// Ordered exported COBOL entrypoints wrapped with typed methods on `CoblangWasmInstance`.
    pub exported_entries: Vec<JsGlueExportedEntry>,
    /// Whether the module exports `wizer.initialize` (`-fwasm-preinit`).
    pub has_wizer_initialize: bool,
}

impl JsGlueGenOptions {
    /// Constructs default [`JsGlueGenOptions`] for `module_stem` (`<stem>.wasm`, no preinit).
    ///
    /// # Arguments
    ///
    /// * `module_stem` - Base stem used for `<stem>.mjs`, `<stem>.d.ts`, and `<stem>.wasm`.
    #[must_use]
    pub fn for_stem(module_stem: &str) -> Self {
        Self {
            module_stem: String::from(module_stem),
            default_wasm_filename: format!("{module_stem}.wasm"),
            exported_entries: Vec::new(),
            has_wizer_initialize: false,
        }
    }
}

/// Pair of generated zero-dependency ESM JavaScript and TypeScript declaration artifacts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedJsTsGlue {
    /// Basename of the ESM module (`"<stem>.mjs"`).
    pub mjs_filename: String,
    /// Full ESM JavaScript source code.
    pub mjs_source: String,
    /// Basename of the TypeScript declaration file (`"<stem>.d.ts"`).
    pub dts_filename: String,
    /// Full strict TypeScript `.d.ts` source code.
    pub dts_source: String,
}

/// Reserved method names already defined on `CoblangWasmInstance` (preventing collision with COBOL `PROGRAM-ID`s).
const RESERVED_INSTANCE_METHODS: &[&str] = &[
    "alloc",
    "constructor",
    "dealloc",
    "exports",
    "feedStdin",
    "getScreenSnapshot",
    "instance",
    "memory",
    "mountFile",
    "readFile",
    "resetVfs",
    "runMain",
    "setUnixClock",
    "takeStderr",
    "takeStdout",
    "unlinkFile",
    "vfs",
    "wizerInitialize",
];

/// Generates `<stem>.mjs` and `<stem>.d.ts` directly from a [`ResolvedHirModule`].
///
/// # Arguments
///
/// * `hir` - Semantic-verified COBOL [`ResolvedHirModule`].
/// * `interner` - [`SymbolInterner`] resolving `PROGRAM-ID`, `ENTRY`, and `FUNCTION-ID` symbols.
/// * `module_stem` - Base stem for `<stem>.mjs` and `<stem>.d.ts`.
/// * `has_wizer_initialize` - Whether `wizer.initialize` is exported (`-fwasm-preinit`).
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `module_stem` is empty after trimming.
pub fn generate_js_ts_glue_for_hir(
    hir: &ResolvedHirModule,
    interner: &SymbolInterner,
    module_stem: &str,
    has_wizer_initialize: bool,
) -> Result<GeneratedJsTsGlue> {
    let mut opts = JsGlueGenOptions::for_stem(module_stem);
    opts.has_wizer_initialize = has_wizer_initialize;

    let mut used_js_names: BTreeSet<String> = RESERVED_INSTANCE_METHODS
        .iter()
        .copied()
        .map(String::from)
        .collect();
    let mut seen_wasm_exports = BTreeSet::new();

    for prog in &hir.0.programs {
        collect_program_js_entries(
            prog,
            interner,
            &mut used_js_names,
            &mut seen_wasm_exports,
            &mut opts.exported_entries,
        );
    }
    for func in &hir.0.functions {
        let raw_sym = interner
            .resolve_canonical(func.external_name)
            .unwrap_or("UDF");
        let wasm_export = sanitize_wasm_c_symbol(raw_sym);
        if seen_wasm_exports.insert(wasm_export.clone()) {
            let js_name = unique_camel_method_name(raw_sym, &mut used_js_names);
            opts.exported_entries.push(JsGlueExportedEntry {
                wasm_export_name: wasm_export,
                js_method_name: js_name,
                arity: func.body.using_params.len(),
            });
        }
    }

    generate_js_ts_glue(&opts)
}

/// Checks whether `ident` is a valid non-empty ECMAScript identifier (`[A-Za-z_$][A-Za-z0-9_$]*`).
///
/// # Arguments
///
/// * `ident` - Candidate JavaScript method name.
#[must_use]
fn is_valid_js_identifier(ident: &str) -> bool {
    let mut chars = ident.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// Escapes `raw` for safe embedding inside double-quoted JavaScript/TypeScript string literals.
///
/// # Arguments
///
/// * `raw` - Raw string value to escape.
#[must_use]
fn escape_js_string_literal(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// Generates `<stem>.mjs` and `<stem>.d.ts` host glue from explicit [`JsGlueGenOptions`].
///
/// # Arguments
///
/// * `opts` - Module stem, default `.wasm` filename, and exported COBOL entry descriptors.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `opts.module_stem` is empty or any exported entry has
/// an invalid `js_method_name` or empty/NUL `wasm_export_name`.
pub fn generate_js_ts_glue(opts: &JsGlueGenOptions) -> Result<GeneratedJsTsGlue> {
    let stem = opts.module_stem.trim();
    if stem.is_empty() {
        return Err(CoblangError::InvalidCli {
            message: String::from("JS/TS glue module_stem must not be empty"),
        });
    }
    for entry in &opts.exported_entries {
        if !is_valid_js_identifier(&entry.js_method_name) {
            return Err(CoblangError::InvalidCli {
                message: format!(
                    "invalid JS wrapper method identifier `{}`",
                    entry.js_method_name
                ),
            });
        }
        if entry.wasm_export_name.trim().is_empty() || entry.wasm_export_name.contains('\0') {
            return Err(CoblangError::InvalidCli {
                message: format!(
                    "invalid WebAssembly export name `{}`",
                    entry.wasm_export_name
                ),
            });
        }
    }
    Ok(GeneratedJsTsGlue {
        mjs_filename: format!("{stem}.mjs"),
        mjs_source: render_mjs_source(opts),
        dts_filename: format!("{stem}.d.ts"),
        dts_source: render_dts_source(opts),
    })
}

/// Writes `glue.mjs_source` and `glue.dts_source` into `output_dir`, creating parent directories as needed.
///
/// # Arguments
///
/// * `glue` - Generated `.mjs` and `.d.ts` bundle.
/// * `output_dir` - Target directory path.
///
/// # Errors
///
/// Returns [`CoblangError::Io`] if directory creation or file writing fails.
pub fn write_js_ts_glue_files(
    glue: &GeneratedJsTsGlue,
    output_dir: &Path,
) -> Result<(PathBuf, PathBuf)> {
    fs::create_dir_all(output_dir)?;
    let mjs_path = output_dir.join(&glue.mjs_filename);
    let dts_path = output_dir.join(&glue.dts_filename);
    fs::write(&mjs_path, glue.mjs_source.as_bytes())?;
    fs::write(&dts_path, glue.dts_source.as_bytes())?;
    Ok((mjs_path, dts_path))
}

/// Collects `JsGlueExportedEntry` descriptors for a `PROGRAM-ID` and any nested `ENTRY` statements.
///
/// # Arguments
///
/// * `prog` - Resolved [`HirProgram`].
/// * `interner` - Symbol interner.
/// * `used_js_names` - Claimed camelCase JS method identifiers.
/// * `seen_wasm_exports` - Claimed WASM export symbol names.
/// * `out` - Output list of [`JsGlueExportedEntry`] descriptors.
fn collect_program_js_entries(
    prog: &HirProgram,
    interner: &SymbolInterner,
    used_js_names: &mut BTreeSet<String>,
    seen_wasm_exports: &mut BTreeSet<String>,
    out: &mut Vec<JsGlueExportedEntry>,
) {
    let raw_prog = interner.resolve_canonical(prog.name).unwrap_or("PROGRAM");
    let wasm_prog = sanitize_wasm_c_symbol(raw_prog);
    if seen_wasm_exports.insert(wasm_prog.clone()) {
        let js_name = unique_camel_method_name(raw_prog, used_js_names);
        out.push(JsGlueExportedEntry {
            wasm_export_name: wasm_prog,
            js_method_name: js_name,
            arity: prog.using_params.len(),
        });
    }

    let mut alt_entries: Vec<(SymbolId, usize)> = Vec::new();
    collect_entry_arities(&prog.entry_statements, &mut alt_entries);
    for para in &prog.procedures {
        collect_entry_arities(&para.statements, &mut alt_entries);
    }
    for (entry_sym, arity) in alt_entries {
        let raw_entry = interner.resolve_original(entry_sym).unwrap_or("ENTRY");
        let wasm_entry = sanitize_wasm_c_symbol(raw_entry);
        if seen_wasm_exports.insert(wasm_entry.clone()) {
            let js_name = unique_camel_method_name(raw_entry, used_js_names);
            out.push(JsGlueExportedEntry {
                wasm_export_name: wasm_entry,
                js_method_name: js_name,
                arity,
            });
        }
    }
}

/// Scans `stmts` (including nested `If`/`Loop` bodies) for `HirStmt::AltEntry` arities.
///
/// # Arguments
///
/// * `stmts` - Statement slice.
/// * `out` - Destination `(entry_name_symbol, arity)` pairs.
fn collect_entry_arities(stmts: &[HirStmt], out: &mut Vec<(SymbolId, usize)>) {
    let mut queue: VecDeque<&[HirStmt]> = VecDeque::new();
    queue.push_back(stmts);
    while let Some(batch) = queue.pop_front() {
        for stmt in batch {
            match stmt {
                HirStmt::AltEntry(spec) => {
                    out.push((spec.entry_name, spec.using_params.len()));
                }
                HirStmt::If {
                    then_body,
                    else_body,
                    ..
                } => {
                    queue.push_back(then_body);
                    queue.push_back(else_body);
                }
                HirStmt::Loop { body, .. } | HirStmt::Sentence { body, .. } => {
                    queue.push_back(body);
                }
                _ => {}
            }
        }
    }
}

/// Maps a COBOL program/entry identifier to its C-ABI / WASM symbol spelling (`'-'` -> `'_'`).
///
/// # Arguments
///
/// * `raw` - Raw COBOL program or entry identifier.
fn sanitize_wasm_c_symbol(raw: &str) -> String {
    let mut sym = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            sym.push(ch);
        } else {
            sym.push('_');
        }
    }
    if sym.is_empty() {
        String::from("COBOL_ENTRY")
    } else {
        sym
    }
}

/// Converts a COBOL identifier (`"CALC-TAX-2026"`) into a unique camelCase JavaScript method name (`"calcTax2026"`).
///
/// # Arguments
///
/// * `raw` - Raw COBOL identifier.
/// * `used` - Set of method names already claimed on `CoblangWasmInstance`.
fn unique_camel_method_name(raw: &str, used: &mut BTreeSet<String>) -> String {
    let mut camel = String::with_capacity(raw.len());
    let mut upper_next = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            if camel.is_empty() {
                if ch.is_ascii_digit() {
                    camel.push_str("call");
                    camel.push(ch);
                } else {
                    camel.push(ch.to_ascii_lowercase());
                }
            } else if upper_next {
                camel.push(ch.to_ascii_uppercase());
            } else {
                camel.push(ch.to_ascii_lowercase());
            }
            upper_next = false;
        } else if !camel.is_empty() {
            upper_next = true;
        }
    }
    if camel.is_empty() {
        camel.push_str("cobolEntry");
    }
    if used.insert(camel.clone()) {
        return camel;
    }
    let mut idx = 2_u32;
    loop {
        let candidate = format!("{camel}{idx}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        idx = idx.saturating_add(1);
    }
}

/// Static zero-dependency ESM runtime preamble (`MemoryVfs`, `WasiProcExit`, and WASI P1 shim).
const MJS_RUNTIME_PREAMBLE: &str = include_str!("js_runtime_preamble.mjs.txt");

/// Static ESM `instantiateCoblangModule` body prefix up to dynamic COBOL export bindings.
const MJS_INSTANTIATE_BODY: &str = include_str!("js_instantiate_body.mjs.txt");

/// Renders the zero-dependency ESM `<stem>.mjs` runtime wrapper.
///
/// # Arguments
///
/// * `opts` - [`JsGlueGenOptions`] describing default `.wasm` URL and exported COBOL methods.
fn render_mjs_source(opts: &JsGlueGenOptions) -> String {
    let mut out =
        String::with_capacity(MJS_RUNTIME_PREAMBLE.len() + MJS_INSTANTIATE_BODY.len() + 1024);
    let esc_wasm = escape_js_string_literal(&opts.default_wasm_filename);
    let _ignored = writeln!(
        out,
        "/**\n * @fileoverview Zero-dependency ESM WebAssembly host glue for `{esc_wasm}`.\n */"
    );
    out.push_str(MJS_RUNTIME_PREAMBLE);
    out.push('\n');
    out.push_str(MJS_INSTANTIATE_BODY);

    if opts.has_wizer_initialize {
        out.push_str(
            "    /**\n     * Invokes the `wizer.initialize` build-time pre-initialization export if present.\n     * @returns {void}\n     */\n    wizerInitialize() {\n      const wiz = exports[\"wizer.initialize\"];\n      if (typeof wiz === \"function\") wiz();\n    },\n",
        );
    }

    for entry in &opts.exported_entries {
        let esc_exp = escape_js_string_literal(&entry.wasm_export_name);
        let params: Vec<String> = (0..entry.arity).map(|i| format!("arg{i}")).collect();
        let joined = params.join(", ");
        let _ignored = writeln!(out, "    /**");
        let _ignored = writeln!(out, "     * Invokes exported COBOL entrypoint `{esc_exp}`.");
        for p in &params {
            let _ignored = writeln!(
                out,
                "     * @param {{number}} {p} - Guest pointer or scalar `BY VALUE` argument."
            );
        }
        let _ignored = writeln!(
            out,
            "     * @returns {{number}} Signed 32-bit `RETURN-CODE`."
        );
        let _ignored = writeln!(out, "     */");
        let _ignored = writeln!(
            out,
            "    {}({joined}) {{\n      if (typeof exports._initialize === \"function\" && !state.reactorInit) {{\n        state.reactorInit = true;\n        exports._initialize();\n      }}\n      const fn = exports[\"{esc_exp}\"];\n      if (typeof fn !== \"function\") throw new Error(\"Missing COBOL WASM export `{esc_exp}`\");\n      return Number(fn({joined})) | 0;\n    }},",
            entry.js_method_name
        );
    }

    out.push_str(
        "  };\n  for (const [p, b] of vfs.entries()) api.mountFile(p, b);\n  return api;\n}\n",
    );
    out
}

/// Static `TSDoc` declarations for `CoblangGuestPtr`, `MemoryVfs`, `CoblangInstantiateOptions`, and `CoblangWasmExports` header.
const DTS_HEADER_TYPES: &str = r#"/**
 * Branded unsigned 32-bit/64-bit linear-memory address allocated inside a `coblang` WebAssembly guest.
 */
export type CoblangGuestPtr = number & { readonly __coblangGuestPtrBrand?: unique symbol };

/**
 * In-memory virtual filesystem backing freestanding COBOL `SEQUENTIAL`, `RELATIVE`, and `INDEXED` files.
 */
export declare class MemoryVfs {
  /**
   * Constructs an empty `MemoryVfs`.
   */
  constructor();
  /**
   * Mounts or overwrites `path` with UTF-8 string or raw byte `data`.
   * @param path - Virtual filesystem path.
   * @param data - File payload as UTF-8 text or raw bytes.
   * @returns Nothing.
   */
  mountFile(path: string, data: Uint8Array | string): void;
  /**
   * Reads a defensive copy of `path`, or returns `null` when absent.
   * @param path - Virtual filesystem path.
   * @returns Cloned file contents or `null`.
   */
  readFile(path: string): Uint8Array | null;
  /**
   * Removes `path` from the virtual filesystem.
   * @param path - Virtual filesystem path.
   * @returns `true` if `path` existed and was deleted.
   */
  unlinkFile(path: string): boolean;
  /**
   * Clears all mounted virtual files.
   * @returns Nothing.
   */
  reset(): void;
  /**
   * Returns an iterator over `[path, bytes]` pairs currently mounted.
   * @returns Virtual file entries iterator.
   */
  entries(): IterableIterator<[string, Uint8Array]>;
}

/**
 * Host options configuring `instantiateCoblangModule`.
 */
export interface CoblangInstantiateOptions {
  /** Optional pre-populated virtual filesystem mounted at startup. */
  vfs?: MemoryVfs | undefined;
  /** Optional guest CLI `argv` tokens (defaults to `["coblang.wasm"]`). */
  args?: readonly string[] | undefined;
  /** Optional guest environment map (`undefined` values are filtered automatically). */
  env?: Readonly<Record<string, string | undefined>> | undefined;
  /** Optional additional WebAssembly import namespaces merged with `wasi_snapshot_preview1`. */
  imports?: WebAssembly.Imports | undefined;
}

/**
 * Strongly-typed WebAssembly export table exposed by a `coblang`-compiled guest module.
 */
export interface CoblangWasmExports {
  /** Dynamic fallback index signature for auxiliary WebAssembly exports. */
  readonly [exportName: string]: WebAssembly.ExportValue | undefined;
  /** Guest linear memory instance. */
  readonly memory: WebAssembly.Memory;
  /** Optional WASI command entrypoint. */
  readonly _start?: (() => void) | undefined;
  /** Optional WASI reactor initialization entrypoint. */
  readonly _initialize?: (() => void) | undefined;
  /** Optional C `main(argc, argv)` entrypoint. */
  readonly main?: ((argc: number, argv: number) => number) | undefined;
  /** Optional guest bump/heap allocator export. */
  readonly coblang_wasm_alloc?: ((byteLength: number) => CoblangGuestPtr) | undefined;
  /** Optional guest heap deallocator export. */
  readonly coblang_wasm_dealloc?: ((ptr: CoblangGuestPtr | number, byteLength: number) => void) | undefined;
"#;

/// Renders the strict TypeScript `<stem>.d.ts` declaration file matching `render_mjs_source`.
///
/// # Arguments
///
/// * `opts` - [`JsGlueGenOptions`] describing exported COBOL wrapper methods.
fn render_dts_source(opts: &JsGlueGenOptions) -> String {
    let mut out = String::with_capacity(4096);
    let esc_wasm = escape_js_string_literal(&opts.default_wasm_filename);
    let _ignored = writeln!(
        out,
        "/**\n * @fileoverview Strict TypeScript host declarations for `{esc_wasm}`.\n */"
    );
    out.push_str(DTS_HEADER_TYPES);
    if opts.has_wizer_initialize {
        out.push_str(
            "  /** Build-time Wizer pre-initialization export. */\n  readonly \"wizer.initialize\"?: (() => void) | undefined;\n",
        );
    }
    for entry in &opts.exported_entries {
        let esc_exp = escape_js_string_literal(&entry.wasm_export_name);
        let params: Vec<String> = (0..entry.arity)
            .map(|i| format!("arg{i}: CoblangGuestPtr | number"))
            .collect();
        let _ignored = writeln!(
            out,
            "  /** Raw WebAssembly export `{esc_exp}`. */\n  readonly \"{esc_exp}\"?: (({}) => number) | undefined;",
            params.join(", ")
        );
    }
    out.push_str(
        r"}

/**
 * Instantiated `coblang` WebAssembly guest handle with virtual VFS, stdio, clock, screen, and COBOL methods.
 */
export interface CoblangWasmInstance {
  /** Underlying `WebAssembly.Instance`. */
  readonly instance: WebAssembly.Instance;
  /** Strongly-typed WebAssembly export table. */
  readonly exports: CoblangWasmExports;
  /** Guest linear memory (`exports.memory`). */
  readonly memory: WebAssembly.Memory;
  /** Bound in-memory virtual filesystem. */
  readonly vfs: MemoryVfs;
  /**
   * Allocates `byteLength` bytes in guest linear memory.
   * @param byteLength - Number of bytes to allocate.
   * @returns Branded guest pointer address.
   */
  alloc(byteLength: number): CoblangGuestPtr;
  /**
   * Frees `byteLength` bytes previously allocated at `ptr`.
   * @param ptr - Guest pointer returned by `alloc`.
   * @param byteLength - Byte length originally allocated.
   * @returns Nothing.
   */
  dealloc(ptr: CoblangGuestPtr | number, byteLength: number): void;
  /**
   * Mounts `data` at virtual `path` in both host `MemoryVfs` and guest runtime VFS.
   * @param path - Virtual file path.
   * @param data - UTF-8 text or raw byte payload.
   * @returns Nothing.
   */
  mountFile(path: string, data: Uint8Array | string): void;
  /**
   * Reads virtual `path` from guest runtime VFS or host `MemoryVfs`.
   * @param path - Virtual file path.
   * @returns File bytes or `null` when missing.
   */
  readFile(path: string): Uint8Array | null;
  /**
   * Unlinks virtual `path` from both host `MemoryVfs` and guest runtime VFS.
   * @param path - Virtual file path.
   * @returns `true` if the file existed and was deleted.
   */
  unlinkFile(path: string): boolean;
  /**
   * Clears all files in both host `MemoryVfs` and guest runtime VFS.
   * @returns Nothing.
   */
  resetVfs(): void;
  /**
   * Appends UTF-8 text or raw bytes to the guest's virtual `stdin` stream.
   * @param data - Input payload to enqueue.
   * @returns Nothing.
   */
  feedStdin(data: Uint8Array | string): void;
  /**
   * Drains and UTF-8 decodes all buffered guest `stdout` output.
   * @returns Drained `stdout` text.
   */
  takeStdout(): string;
  /**
   * Drains and UTF-8 decodes all buffered guest `stderr` output.
   * @returns Drained `stderr` text.
   */
  takeStderr(): string;
  /**
   * Pins the guest UTC wall clock used by `ACCEPT FROM DATE/TIME` and `FUNCTION CURRENT-DATE`.
   * @param epochSecs - Seconds since `1970-01-01T00:00:00Z`.
   * @param subsecNanos - Optional subsecond nanoseconds (`0..999_999_999`).
   * @returns Nothing.
   */
  setUnixClock(epochSecs: bigint | number, subsecNanos?: number | undefined): void;
  /**
   * Captures the current `24x80` `SCREEN SECTION` UTF-8 framebuffer snapshot.
   * @returns 24 newline-separated 80-column rows.
   */
  getScreenSnapshot(): string;
  /**
   * Executes `_start` (WASI command) or `_initialize` + `main` (reactor), catching `WasiProcExit`.
   * @returns Guest exit status code.
   */
  runMain(): number;
",
    );

    if opts.has_wizer_initialize {
        out.push_str(
            "  /**\n   * Invokes the `wizer.initialize` pre-initialization export if present.\n   * @returns Nothing.\n   */\n  wizerInitialize(): void;\n",
        );
    }
    for entry in &opts.exported_entries {
        let esc_exp = escape_js_string_literal(&entry.wasm_export_name);
        let params: Vec<String> = (0..entry.arity)
            .map(|i| format!("arg{i}: CoblangGuestPtr | number"))
            .collect();
        let _ignored = writeln!(out, "  /**");
        let _ignored = writeln!(out, "   * Invokes exported COBOL entrypoint `{esc_exp}`.");
        for i in 0..entry.arity {
            let _ignored = writeln!(
                out,
                "   * @param arg{i} - Guest pointer or scalar `BY VALUE` argument."
            );
        }
        let _ignored = writeln!(out, "   * @returns Signed 32-bit `RETURN-CODE`.");
        let _ignored = writeln!(out, "   */");
        let _ignored = writeln!(
            out,
            "  {}({}): number;",
            entry.js_method_name,
            params.join(", ")
        );
    }

    out.push_str(
        r"}

/**
 * Accepted binary, pre-compiled module, or streaming `fetch` source for `instantiateCoblangModule`.
 */
export type CoblangWasmSource =
  | BufferSource
  | WebAssembly.Module
  | Response
  | PromiseLike<Response>;

/**
 * Instantiates a `coblang`-compiled WebAssembly module with `MemoryVfs`, virtual stdio, and typed COBOL entrypoints.
 * @param wasmSource - WASM bytes, compiled `WebAssembly.Module`, or streaming `Response`.
 * @param options - Optional VFS, CLI args, environment, and extra imports.
 * @returns Resolved `CoblangWasmInstance` handle.
 */
export declare function instantiateCoblangModule(
  wasmSource: CoblangWasmSource,
  options?: CoblangInstantiateOptions | undefined
): Promise<CoblangWasmInstance>;
",
    );
    out
}
