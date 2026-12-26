//! Unified integration test binary for `coblang-sema`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Integration test submodule `layout_coverage`.
mod layout_coverage;
/// Integration test submodule `lower_hir_coverage`.
mod lower_hir_coverage;
/// Integration test submodule `m09a_verbs_coverage`.
mod m09a_verbs_coverage;
/// Integration test submodule `m12_m13_sema_coverage`.
mod m12_m13_sema_coverage;
/// Integration test submodule `m14_fileio_coverage`.
mod m14_fileio_coverage;
/// Integration test submodule `m17_m19_sema_coverage`.
mod m17_m19_sema_coverage;
/// Integration test submodule `phase6_sema_coverage`.
mod phase6_sema_coverage;
/// Integration test submodule `picture_coverage`.
mod picture_coverage;
/// Integration test submodule `sema_data_gap_closure_11`.
mod sema_data_gap_closure_11;
/// Integration test submodule `sema_data_typecheck_closure`.
mod sema_data_typecheck_closure;
/// Integration test submodule `sema_full_branch_closure`.
mod sema_full_branch_closure;
/// Integration test submodule `sema_oo_iso2002_closure_suite`.
mod sema_oo_iso2002_closure_suite;
/// Integration test submodule `sema_proc_gap_closure_11`.
mod sema_proc_gap_closure_11;
/// Integration test submodule `sema_region_closure_suite`.
mod sema_region_closure_suite;
/// Integration test submodule `sema_subsystems_closure`.
mod sema_subsystems_closure;
/// Integration test submodule `sema_verbs_hir_closure`.
mod sema_verbs_hir_closure;
/// Integration test submodule `stage11_data_typecheck_cov_part2`.
mod stage11_data_typecheck_cov_part2;
/// Integration test submodule `stage11_data_typecheck_cov_suite`.
mod stage11_data_typecheck_cov_suite;
/// Integration test submodule `stage11_hir_verbs_cov_suite`.
mod stage11_hir_verbs_cov_suite;
/// Integration test submodule `stage11_sema_subsystems_cov_suite`.
mod stage11_sema_subsystems_cov_suite;
/// Integration test submodule `symbols_typecheck_coverage`.
mod symbols_typecheck_coverage;
/// Integration test submodule `track_10h_sema_suite`.
mod track_10h_sema_suite;
