//! Zero-dependency ESM `.mjs` and strict `.d.ts` TypeScript host glue generator for Browser,
//! Node.js, Deno, Bun, and Cloudflare Workers (`WebAssembly.instantiate`, `MemoryVfs`, virtual
//! UTF-8 `stdin`/`stdout`/`stderr`, `24x80` `VirtualGridBackend` snapshots, and typed COBOL exports).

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

/// Generates `<stem>.mjs` and `<stem>.d.ts` host glue from explicit [`JsGlueGenOptions`].
///
/// # Arguments
///
/// * `opts` - Module stem, default `.wasm` filename, and exported COBOL entry descriptors.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `opts.module_stem` is empty.
pub fn generate_js_ts_glue(opts: &JsGlueGenOptions) -> Result<GeneratedJsTsGlue> {
    let stem = opts.module_stem.trim();
    if stem.is_empty() {
        return Err(CoblangError::InvalidCli {
            message: String::from("JS/TS glue module_stem must not be empty"),
        });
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
        String::with_capacity(MJS_RUNTIME_PREAMBLE.len() + MJS_INSTANTIATE_BODY.len() + 512);
    let _ = writeln!(
        out,
        "// Auto-generated by coblang --emit-js-glue (`{}`)",
        opts.default_wasm_filename
    );
    out.push_str(MJS_RUNTIME_PREAMBLE);
    out.push('\n');
    out.push_str(MJS_INSTANTIATE_BODY);

    if opts.has_wizer_initialize {
        out.push_str(
            "    wizerInitialize() {\n      if (typeof exports[\"wizer.initialize\"] === \"function\") exports[\"wizer.initialize\"]();\n    },\n",
        );
    }

    for entry in &opts.exported_entries {
        let params: Vec<String> = (0..entry.arity).map(|i| format!("arg{i}")).collect();
        let joined = params.join(", ");
        let _ = writeln!(
            out,
            "    {}({joined}) {{\n      if (typeof exports._initialize === \"function\" && !state._reactorInit) {{\n        state._reactorInit = true;\n        exports._initialize();\n      }}\n      const fn = exports[\"{}\"];\n      if (typeof fn !== \"function\") throw new Error(\"Missing COBOL WASM export `{}`\");\n      return fn({joined}) | 0;\n    }},",
            entry.js_method_name, entry.wasm_export_name, entry.wasm_export_name
        );
    }

    out.push_str(
        "  };\n  for (const [p, b] of vfs.entries()) api.mountFile(p, b);\n  return api;\n}\n",
    );
    out
}

/// Renders the strict TypeScript `<stem>.d.ts` declaration file matching `render_mjs_source`.
///
/// # Arguments
///
/// * `opts` - [`JsGlueGenOptions`] describing exported COBOL wrapper methods.
fn render_dts_source(opts: &JsGlueGenOptions) -> String {
    let mut out = String::with_capacity(2048);
    let _ = writeln!(
        out,
        "// Auto-generated strict TypeScript declarations for `{}`",
        opts.default_wasm_filename
    );
    out.push_str(
        r"export declare class MemoryVfs {
  constructor();
  mountFile(path: string, data: Uint8Array | string): void;
  readFile(path: string): Uint8Array | null;
  unlinkFile(path: string): boolean;
  reset(): void;
  entries(): IterableIterator<[string, Uint8Array]>;
}

export interface CoblangInstantiateOptions {
  vfs?: MemoryVfs;
  args?: readonly string[];
  env?: Readonly<Record<string, string>>;
  imports?: WebAssembly.Imports;
}

export interface CoblangWasmInstance {
  readonly instance: WebAssembly.Instance;
  readonly exports: WebAssembly.Exports;
  readonly memory: WebAssembly.Memory;
  readonly vfs: MemoryVfs;
  alloc(byteLength: number): number;
  dealloc(ptr: number, byteLength: number): void;
  mountFile(path: string, data: Uint8Array | string): void;
  readFile(path: string): Uint8Array | null;
  unlinkFile(path: string): boolean;
  resetVfs(): void;
  feedStdin(data: Uint8Array | string): void;
  takeStdout(): string;
  takeStderr(): string;
  setUnixClock(epochSecs: bigint | number, subsecNanos?: number): void;
  getScreenSnapshot(): string;
  runMain(): number;
",
    );

    if opts.has_wizer_initialize {
        out.push_str("  wizerInitialize(): void;\n");
    }
    for entry in &opts.exported_entries {
        let params: Vec<String> = (0..entry.arity)
            .map(|i| format!("arg{i}: number"))
            .collect();
        let _ = writeln!(
            out,
            "  {}({}): number;",
            entry.js_method_name,
            params.join(", ")
        );
    }

    out.push_str(
        r"}

export type CoblangWasmSource =
  | BufferSource
  | WebAssembly.Module
  | Response
  | PromiseLike<Response>;

export declare function instantiateCoblangModule(
  wasmSource: CoblangWasmSource,
  options?: CoblangInstantiateOptions
): Promise<CoblangWasmInstance>;
",
    );
    out
}
