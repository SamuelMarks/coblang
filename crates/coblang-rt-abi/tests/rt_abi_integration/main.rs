//! Unified integration test binary for `coblang-rt-abi`.

#![deny(clippy::indexing_slicing)]

/// Integration test submodule `c_abi_surface_suite`.
mod c_abi_surface_suite;
/// Integration test submodule `fileio_sort_abi_suite`.
mod fileio_sort_abi_suite;
/// Integration test submodule `m12_m13_abi_suite`.
mod m12_m13_abi_suite;
/// Integration test submodule `m18_report_abi_suite`.
mod m18_report_abi_suite;
/// Integration test submodule `m19_screen_abi_suite`.
mod m19_screen_abi_suite;
/// Integration test submodule `m20_abi_suite`.
mod m20_abi_suite;
/// Integration test submodule `os_record_lock_wal_suite`.
mod os_record_lock_wal_suite;
/// Integration test submodule `phase6_abi_gap_closure_suite`.
mod phase6_abi_gap_closure_suite;
/// Integration test submodule `rt_abi_gap_closure_suite`.
mod rt_abi_gap_closure_suite;
/// Integration test submodule `rt_abi_suite`.
mod rt_abi_suite;
/// Integration test submodule `slice4_full_branch_closure_suite`.
mod slice4_full_branch_closure_suite;
/// Integration test submodule `stage11_rt_abi_cov_suite`.
mod stage11_rt_abi_cov_suite;
/// Integration test submodule `track_10f_fileio_abi_suite`.
mod track_10f_fileio_abi_suite;
/// Integration test submodule `track_10f_xml_json_oo_abi_suite`.
mod track_10f_xml_json_oo_abi_suite;
/// Integration test submodule `track_10g_lifecycle_suite`.
mod track_10g_lifecycle_suite;
/// Integration test submodule `track_10g_rt_abi_suite`.
mod track_10g_rt_abi_suite;
/// Integration test submodule `track_10h_abi_suite`.
mod track_10h_abi_suite;
/// Integration test submodule `wasm_host_abi_suite`.
mod wasm_host_abi_suite;

/// Shared process-global C-ABI and environment serialization mutex.
pub mod common_locks;
