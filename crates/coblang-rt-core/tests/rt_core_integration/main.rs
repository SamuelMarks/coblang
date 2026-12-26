//! Unified integration test binary for `coblang-rt-core`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Integration test submodule `exceptions_suite`.
mod exceptions_suite;
/// Integration test submodule `fileio_wire_suite`.
mod fileio_wire_suite;
/// Integration test submodule `m17_unicode_suite`.
mod m17_unicode_suite;
/// Integration test submodule `phase6_rt_core_gap_closure_suite`.
mod phase6_rt_core_gap_closure_suite;
/// Integration test submodule `rt_core_suite`.
mod rt_core_suite;
/// Integration test submodule `stage11_rt_core_cov_suite`.
mod stage11_rt_core_cov_suite;
/// Integration test submodule `track_10h_rt_core_suite`.
mod track_10h_rt_core_suite;
