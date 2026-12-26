//! Unified integration test binary for `coblang-isam`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Integration test submodule `isam_conformance_coverage`.
mod isam_conformance_coverage;
/// Integration test submodule `isam_suite`.
mod isam_suite;
/// Integration test submodule `wal_multiprocess_suite`.
mod wal_multiprocess_suite;
/// Integration test submodule `wasm_vfs_isam_suite`.
mod wasm_vfs_isam_suite;
