//! Unified integration test binary for `coblang-pic`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Integration test submodule `m10e_conformance_suite`.
mod m10e_conformance_suite;
/// Integration test submodule `m17_vm_matrix_suite`.
mod m17_vm_matrix_suite;
/// Integration test submodule `pic_suite`.
mod pic_suite;
/// Integration test submodule `stage11_pic_cov_suite`.
mod stage11_pic_cov_suite;
/// Integration test submodule `track_10e_rt_abi_suite`.
mod track_10e_rt_abi_suite;
