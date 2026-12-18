//! Pure-safe (`#![forbid(unsafe_code)]`) WebAssembly tooling & self-hosted frontend SDK for `coblang`:
//! - [`wasm_binary`]: WebAssembly Core (`0x01`) & WASI Preview 2 Component (`0x0d`) binary parser,
//!   structural validator, export/import signature inspector, and per-section byte-size profiler.
//! - [`wit_gen`]: Automatic COBOL `PROGRAM-ID` / `ENTRY` / `FUNCTION-ID` / `LINKAGE SECTION` to
//!   WASI Preview 2 WebAssembly Interface Types (`.wit`) generator.
//! - [`ts_bindgen`]: Zero-dependency ESM `.mjs` and strict `.d.ts` TypeScript host glue generator
//!   for Browser, Node.js, Deno, Bun, and Cloudflare Workers (`MemoryVfs`, virtual stdio, `24x80` screen).
//! - [`component`]: WASI Preview 2 Component Model packager driving `wasm-tools component embed`
//!   and `wasm-tools component new --adapt` behind a mockable tool-runner port.
//! - [`playground_sdk`]: Self-hosted COBOL-2023 compiler frontend (`check`, `preprocess`, `layout-json`,
//!   `emit-wit`, `emit-js-glue`, `inspect-wasm`) compiling cleanly to `wasm32-wasip1` & `wasm32-unknown-unknown`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// WASI Preview 2 Component Model packaging via
///
/// `wasm-tools`.
pub mod component;
/// Self-hosted compiler frontend SDK and `coblang-wasm` CLI
///
/// implementation.
pub mod playground_sdk;
/// Zero-dependency ESM `.mjs` and strict `.d.ts` TypeScript host glue
///
/// generator.
pub mod ts_bindgen;
/// Pure-Rust WebAssembly Core & Component binary parser, validator,
///
/// and section size profiler.
pub mod wasm_binary;
/// Automatic COBOL `LINKAGE SECTION` -> WASI Preview 2 `.wit` interface
///
/// generator.
pub mod wit_gen;

pub use component::{
    ComponentAdapterFlavor, ComponentPackageSpec, ProcessWasmComponentToolRunner,
    WasmComponentToolExit, WasmComponentToolPort, collect_wasm_tools_cache_dirs,
    discover_wasi_p2_adapter, discover_wasm_tools, discover_wasm_tools_with_candidates,
    package_wasip2_component,
};
pub use playground_sdk::{
    FrontendCheckReport, coblang_wasm_check_source, coblang_wasm_emit_wit,
    coblang_wasm_inspect_layout_json, coblang_wasm_preprocess, main_entry, render_hir_layout_json,
    run_coblang_wasm_cli,
};
pub use ts_bindgen::{
    GeneratedJsTsGlue, JsGlueExportedEntry, JsGlueGenOptions, generate_js_ts_glue,
    generate_js_ts_glue_for_hir, write_js_ts_glue_files,
};
pub use wasm_binary::{
    ValidatedWasmArtifactSummary, WasmArtifactFormat, WasmExportEntry, WasmExternalKind,
    WasmFuncSignature, WasmImportEntry, WasmLinearMemorySummary, WasmSectionKind,
    WasmSectionMetric, WasmValType, validate_and_profile_wasm_bytes,
    validate_and_profile_wasm_file,
};
pub use wit_gen::{WitDocumentOptions, generate_wit_for_hir, sanitize_cobol_ident_to_wit};
