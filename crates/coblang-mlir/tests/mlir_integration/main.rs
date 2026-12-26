//! Unified integration test binary for `coblang-mlir`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Integration test submodule `hir_cov_suite`.
mod hir_cov_suite;
/// Integration test submodule `m12_m13_mlir_suite`.
mod m12_m13_mlir_suite;
/// Integration test submodule `m14_m16_mlir_suite`.
mod m14_m16_mlir_suite;
/// Integration test submodule `m17_m19_mlir_suite`.
mod m17_m19_mlir_suite;
/// Integration test submodule `m20_mlir_suite`.
mod m20_mlir_suite;
/// Integration test submodule `m21_passes_suite`.
mod m21_passes_suite;
/// Integration test submodule `milestone_cov_suite`.
mod milestone_cov_suite;
/// Integration test submodule `mlir_100_cov_suite`.
mod mlir_100_cov_suite;
/// Integration test submodule `mlir_gap_closure_11`.
mod mlir_gap_closure_11;
/// Integration test submodule `mlir_suite`.
mod mlir_suite;
/// Integration test submodule `region_100_cov_suite`.
mod region_100_cov_suite;
/// Integration test submodule `stage11_mlir_cov_suite`.
mod stage11_mlir_cov_suite;
/// Integration test submodule `stage11_mlir_subsystems_cov_suite`.
mod stage11_mlir_subsystems_cov_suite;
/// Integration test submodule `wasm_w5_optimizations_suite`.
mod wasm_w5_optimizations_suite;
