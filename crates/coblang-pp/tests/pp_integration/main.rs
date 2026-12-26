//! Unified integration test binary for `coblang-pp`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Integration test submodule `conformance_10a_suite`.
mod conformance_10a_suite;
/// Integration test submodule `dialect_conf_suite`.
mod dialect_conf_suite;
/// Integration test submodule `exec_and_era_pp_suite`.
mod exec_and_era_pp_suite;
/// Integration test submodule `pp_suite`.
mod pp_suite;
