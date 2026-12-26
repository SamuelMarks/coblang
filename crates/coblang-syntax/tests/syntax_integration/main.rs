//! Unified integration test binary for `coblang-syntax`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Integration test submodule `data_coverage`.
mod data_coverage;
/// Integration test submodule `expr_cond_coverage`.
mod expr_cond_coverage;
/// Integration test submodule `ident_env_coverage`.
mod ident_env_coverage;
/// Integration test submodule `lexer_coverage`.
mod lexer_coverage;
/// Integration test submodule `limits_and_regressions`.
mod limits_and_regressions;
/// Integration test submodule `m10c_diag_conformance`.
mod m10c_diag_conformance;
/// Integration test submodule `m10c_dialect_conf_bridge`.
mod m10c_dialect_conf_bridge;
/// Integration test submodule `m10c_divisions_branch_coverage`.
mod m10c_divisions_branch_coverage;
/// Integration test submodule `m10c_final_branch_closure`.
mod m10c_final_branch_closure;
/// Integration test submodule `m10c_hundred_percent_closure`.
mod m10c_hundred_percent_closure;
/// Integration test submodule `m10c_lexer_expr_env_coverage`.
mod m10c_lexer_expr_env_coverage;
/// Integration test submodule `m10c_quality_signoff`.
mod m10c_quality_signoff;
/// Integration test submodule `m10c_zero_gap_closure`.
mod m10c_zero_gap_closure;
/// Integration test submodule `phase6_syntax_gap_closure_suite`.
mod phase6_syntax_gap_closure_suite;
/// Integration test submodule `stage11_syntax_cov_suite`.
mod stage11_syntax_cov_suite;
/// Integration test submodule `stage11_syntax_stmt_cov_suite`.
mod stage11_syntax_stmt_cov_suite;
/// Integration test submodule `stmt_coverage`.
mod stmt_coverage;
/// Integration test submodule `syntax_full_coverage_part1`.
mod syntax_full_coverage_part1;
/// Integration test submodule `syntax_full_coverage_part2`.
mod syntax_full_coverage_part2;
/// Integration test submodule `syntax_full_coverage_part3`.
mod syntax_full_coverage_part3;
/// Integration test submodule `syntax_gap_closure_11`.
mod syntax_gap_closure_11;
/// Integration test submodule `syntax_region_closure_suite`.
mod syntax_region_closure_suite;
/// Integration test submodule `syntax_retry_xml_gap_closure`.
mod syntax_retry_xml_gap_closure;
