//! WebAssembly tooling, multi-dialect IR showcase compiler, deterministic HIR step-debugger,
//! and arena-managed `passglass_*` linear-memory SDK for `coblang`:
//! - [`wasm_binary`]: WebAssembly Core (`0x01`) & WASI Preview 2 Component (`0x0d`) binary parser,
//!   structural validator, export/import signature inspector, and per-section byte-size profiler.
//! - [`wit_gen`]: Automatic COBOL `PROGRAM-ID` / `ENTRY` / `FUNCTION-ID` / `LINKAGE SECTION` to
//!   WASI Preview 2 WebAssembly Interface Types (`.wit`) generator.
//! - [`ts_bindgen`]: Zero-dependency ESM `.mjs` and strict `.d.ts` TypeScript host glue generator
//!   for Browser, Node.js, Deno, Bun, and Cloudflare Workers (`MemoryVfs`, virtual stdio, `24x80` screen).
//! - [`component`]: WASI Preview 2 Component Model packager driving `wasm-tools component embed`
//!   and `wasm-tools component new --adapt` behind a mockable tool-runner port.
//! - [`playground_sdk`]: Self-hosted 17-dialect COBOL compiler frontend (`check`, `preprocess`,
//!   `layout-json`, `emit-wit`, `emit-js-glue`, `inspect-wasm`) with structured 1-based spans.
//! - [`ir_showcase`]: Pure-Rust HIR -> `cobol.*` MLIR -> opaque-pointer LLVM IR -> `.wat`/`.wasm`,
//!   `x86_64`, and `AArch64` assembly emitter with `-O0`..`-O3` optimization passes.
//! - [`hir_debugger`]: Deterministic `512`-step `CoW` checkpointing COBOL HIR execution & step-debugger.
//! - [`passglass_abi`]: Arena-managed `passglass_*` linear-memory C-ABI & JSON protocol entrypoints.

#![deny(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// WASI Preview 2 Component Model packaging via
///
/// `wasm-tools`.
pub mod component;
/// Deterministic `512`-step copy-on-write checkpointing COBOL HIR execution
///
/// and step-debugger.
pub mod hir_debugger;
/// Pure-Rust HIR -> `cobol.*` MLIR -> LLVM IR -> `.wat`/`x86_64`/`AArch64` showcase
///
/// compiler.
pub mod ir_showcase;
/// Arena-managed `passglass_*` WebAssembly linear-memory C-ABI and JSON
///
/// protocol endpoints.
pub mod passglass_abi;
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
pub use hir_debugger::{
    Breakpoint, CHECKPOINT_INTERVAL_STEPS, CobolExecutionReport, DEFAULT_MAX_DEBUG_STEPS,
    DebugAction, DebugStopReason, DebuggerSnapshot, HirDebugSession, PerformStackFrame,
    WatchVariable, compile_cobol_showcase, run_hir_program_to_completion,
};
pub use ir_showcase::{
    FieldSlabEntry, IrLineRange, IrSourceLoc, LineCorrelation, ProgramSlabPlan, ShowcaseAsmTarget,
    ShowcaseCompileOutput, SlabSectionKind, X86AsmSyntax, compile_hir_showcase,
    compute_split64_pow10_magic, describe_hir_type, encode_base64, format_hex_preview,
    make_move_desc, sanitize_ir_symbol, select_primary_program, split_data_and_bss_tail,
};
pub use passglass_abi::{
    passglass_abi_version, passglass_alloc, passglass_compile_json, passglass_compile_json_str,
    passglass_debug_json, passglass_debug_json_str, passglass_free, passglass_read_result,
    passglass_reset_state, passglass_result_len, passglass_result_ptr, passglass_run_json,
    passglass_run_json_str, passglass_write_input,
};
pub use playground_sdk::{
    FrontendCheckReport, FrontendCompileOptions, LoweredFrontendUnit, StructuredDiagnostic,
    build_dialect_config, coblang_wasm_check_source, coblang_wasm_check_source_with_options,
    coblang_wasm_emit_wit, coblang_wasm_emit_wit_with_options, coblang_wasm_inspect_layout_json,
    coblang_wasm_inspect_layout_json_with_options, coblang_wasm_lower_hir_with_options,
    coblang_wasm_preprocess, coblang_wasm_preprocess_with_options, collect_structured_diagnostics,
    escape_json_str, main_entry, render_hir_layout_json, run_coblang_wasm_cli,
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
