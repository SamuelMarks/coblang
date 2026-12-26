//! Unified integration test binary for `coblang-fileio`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Integration submodule `conformance_policies_suite`.
mod conformance_policies_suite;
/// Integration submodule `engines_suite`.
mod engines_suite;
/// Integration submodule `extfh_vfile_suite`.
mod extfh_vfile_suite;
/// Integration submodule `storage_linage_suite`.
mod storage_linage_suite;
/// Integration submodule `types_assign_status_suite`.
mod types_assign_status_suite;
/// Integration submodule `wasm_memory_vfs_suite`.
mod wasm_memory_vfs_suite;
