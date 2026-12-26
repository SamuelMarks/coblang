//! Split test slice `gap_fileio_mf_gc_isam_abi` for `rt_abi_gap_closure_suite`.

use super::*;

/// Closes all remaining function, line, and branch gaps across `cob_builtins_abi`,
/// `cob_lifecycle_abi`, `fileio_abi`, `m12_abi`, and `m13_abi`.
///
/// # Errors
///
/// Returns an error if scratch directory creation fails.
#[test]
fn final_abi_branch_and_line_gap_closure() -> Result<()> {
    let _g = acquire_clean_guard();
    let dir = make_scratch_dir("final-gap")?;

    exercise_final_cbl_file_hint_and_dir_errors(&dir);
    exercise_final_any_numeric_writeback_edges();
    exercise_final_fileio_edges(&dir);
    exercise_final_fileio_sharing_rewrite_and_mf_rel_edges(&dir);
    exercise_final_m12_and_m13_prof_edges();

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}
