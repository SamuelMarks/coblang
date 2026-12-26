//! Unified integration test binary for `coblang-codegen`.

#![deny(clippy::indexing_slicing)]

/// Integration test submodule `codegen_suite`.
mod codegen_suite;
/// Integration test submodule `cross_target_suite`.
mod cross_target_suite;
/// Integration test submodule `track_10h_abi_suite`.
mod track_10h_abi_suite;
/// Integration test submodule `track_10h_e2e_suite`.
mod track_10h_e2e_suite;
/// Integration test submodule `track_10h_rt_core_suite`.
mod track_10h_rt_core_suite;
/// Integration test submodule `track_10h_sema_deep_suite`.
mod track_10h_sema_deep_suite;
/// Integration test submodule `track_10h_sema_mlir_suite`.
mod track_10h_sema_mlir_suite;
/// Integration test submodule `wasm_abi_signature_parity`.
mod wasm_abi_signature_parity;
/// Integration test submodule `wasm_codegen_linker_suite`.
mod wasm_codegen_linker_suite;
