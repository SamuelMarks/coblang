//! Unified integration test binary for `coblang-diag`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Integration test submodule `codepage_and_era_suite`.
mod codepage_and_era_suite;
/// Integration test submodule `diag_suite`.
mod diag_suite;
/// Integration test submodule `dialect_runtime_conf_suite`.
mod dialect_runtime_conf_suite;
/// Integration test submodule `ebcdic_table_suite`.
mod ebcdic_table_suite;
