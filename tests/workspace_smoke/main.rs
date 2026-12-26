//! Comprehensive tests for `coblang-common` error types, domain enums, and manifest bundle codec.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Validated IDs, source spans, numeric/page bounds, codepages, sanitizers, and host clock tests.
mod bounds_and_status;
/// Exhaustive `CoblangError` variant formatting and domain enum round-trip tests.
mod error_variants;
/// Manifest bundle encoder/decoder round-trip and malformed-record rejection tests.
mod manifest_bundle;
/// LLVM 20/23 toolchains, optimization/benchmark bounds, target triples, and WASM domain tests.
mod wasm_and_bench_domains;
