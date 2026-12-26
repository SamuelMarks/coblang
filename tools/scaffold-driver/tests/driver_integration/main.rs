//! Unified integration test binary for `scaffold-driver`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Integration test submodule `driver_cli`.
mod driver_cli;
/// Integration test submodule `m09a_dialects_modes_e2e`.
mod m09a_dialects_modes_e2e;
/// Integration test submodule `m09a_usages_e2e`.
mod m09a_usages_e2e;
/// Integration test submodule `m09a_verbs_e2e`.
mod m09a_verbs_e2e;
/// Integration test submodule `m10b_branch_closure`.
mod m10b_branch_closure;
/// Integration test submodule `m10b_cli_conformance`.
mod m10b_cli_conformance;
/// Integration test submodule `m10b_full_coverage`.
mod m10b_full_coverage;
/// Integration test submodule `m20_e2e`.
mod m20_e2e;
/// Integration test submodule `msvc_driver_suite`.
mod msvc_driver_suite;
/// Integration test submodule `scaffold_branch_100`.
mod scaffold_branch_100;
/// Integration test submodule `scaffold_full_gap_closure`.
mod scaffold_full_gap_closure;
/// Integration test submodule `scaffold_gap_closure_11`.
mod scaffold_gap_closure_11;
/// Integration test submodule `ten_standards_suite`.
mod ten_standards_suite;
/// Integration test submodule `wasm_driver_suite`.
mod wasm_driver_suite;
