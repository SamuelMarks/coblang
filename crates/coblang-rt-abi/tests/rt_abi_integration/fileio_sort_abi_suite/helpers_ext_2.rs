//! Shared test helper functions `helpers_ext_2` for `fileio_sort_abi_suite`.

use super::*;

/// Exercises corrupt wire specs and unopened connectors during bulk `SORT` pump and drain phases.
///
/// # Arguments
///
/// * `plan` - Encoded sort plan.
/// * `sp_in` - Input wire spec.
/// * `sp_out_fix` - Fixed output wire spec.
/// * `sp_unopen` - Unopened connector wire spec.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
pub(super) fn exercise_phase7_corrupt_and_unopened_pump_drain(
    plan: &[u8],
    sp_in: &[u8],
    sp_out_fix: &[u8],
    sp_unopen: &[u8],
) {
    exercise_phase7_premature_drain_before_finish(plan, sp_out_fix);
    let mut fd = [b' '; 8];
    let mut st = *b"00";
    // SAFETY: All slices and stack buffers remain valid throughout these synchronous C-ABI calls.
    unsafe {
        assert_eq!(
            coblang_rt_sort_begin(
                plan.as_ptr(),
                plan.len(),
                2,
                8,
                SORT_FLAG_DUPLICATES_IN_ORDER
            ),
            0
        );
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                b"BAD".as_ptr(),
                3,
                fd.as_mut_ptr(),
                8,
                st.as_mut_ptr(),
                0
            ),
            -1
        );
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp_unopen.as_ptr(),
                sp_unopen.len(),
                fd.as_mut_ptr(),
                8,
                st.as_mut_ptr(),
                0
            ),
            0
        );
        assert_eq!(&st, b"47");
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp_unopen.as_ptr(),
                sp_unopen.len(),
                fd.as_mut_ptr(),
                8,
                ptr::null_mut(),
                0
            ),
            -1
        );

        let _ignored = coblang_rt_file_open(
            sp_in.as_ptr(),
            sp_in.len(),
            ptr::null(),
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp_in.as_ptr(),
                sp_in.len(),
                fd.as_mut_ptr(),
                8,
                st.as_mut_ptr(),
                0
            ),
            0
        );
        let _ignored = coblang_rt_file_close(sp_in.as_ptr(), sp_in.len(), 0, st.as_mut_ptr(), 0);
        assert_eq!(coblang_rt_sort_finish_input(0), 0);
    }
    exercise_phase7_corrupt_and_unopened_drain(sp_unopen);
}

/// Exercises corrupt wire spec (`-1`) and unopened connector (`"48"`) paths on `coblang_rt_sort_drain_giving_connector`.
///
/// # Arguments
///
/// * `sp_unopen` - Unopened connector wire spec.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
pub(super) fn exercise_phase7_corrupt_and_unopened_drain(sp_unopen: &[u8]) {
    let mut sd = [b' '; 8];
    let mut fd = [b' '; 8];
    let mut st = *b"00";
    // SAFETY: Stack buffers and encoded wire specs remain valid across synchronous C-ABI calls.
    unsafe {
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                b"BAD".as_ptr(),
                3,
                sd.as_mut_ptr(),
                8,
                0x20,
                fd.as_mut_ptr(),
                8,
                8,
                0,
                st.as_mut_ptr(),
                0
            ),
            -1
        );
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp_unopen.as_ptr(),
                sp_unopen.len(),
                ptr::null_mut(),
                0,
                0x20,
                fd.as_mut_ptr(),
                2,
                8,
                1,
                st.as_mut_ptr(),
                0
            ),
            0
        );
        assert_eq!(&st, b"48");
        assert_eq!(coblang_rt_sort_end(), 0);
    }
}

/// Exercises full `SORT` + `MERGE` bulk pump/drain lifecycles, `-fcallfh`, unlinked metadata fallback, and error/abort paths.
///
/// # Arguments
///
/// * `dir` - Isolated scratch directory.
///
/// # Errors
///
/// Returns `CoblangError` if `write`, `exercise_phase7_clean_merge_callfh_and_varying` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_phase7_bulk_pump_and_drain_lifecycles(dir: &std::path::Path) -> Result<()> {
    use coblang_rt::fileio_abi::test_support::set_callfh_to_extfh;

    let plan = encode_table_sort_plan(&DecodedTableSortPlan {
        stride: 8,
        collating_ranks: None,
        keys: Vec::new(),
    });
    let in_p = dir.join("bulk_in.txt");
    let out_fix_p = dir.join("bulk_out_fix.txt");
    let out_var_p = dir.join("bulk_out_var.txt");
    fs::write(&in_p, b"CC000003\nAA000001\nBB000002\n")?;

    let sp_in = encode_file_connector_spec(&base_spec(
        912,
        1,
        HirFileOrganization::LineSequential,
        &in_p.to_string_lossy(),
    ));
    let sp_out_fix = encode_file_connector_spec(&base_spec(
        912,
        2,
        HirFileOrganization::LineSequential,
        &out_fix_p.to_string_lossy(),
    ));
    let mut var_wire = base_spec(
        912,
        3,
        HirFileOrganization::LineSequential,
        &out_var_p.to_string_lossy(),
    );
    var_wire.record_format = HirRecordFormat::Varying;
    var_wire.min_record_bytes = 2;
    let sp_out_var = encode_file_connector_spec(&var_wire);
    let sp_unopen = encode_file_connector_spec(&base_spec(
        912,
        4,
        HirFileOrganization::LineSequential,
        &dir.join("unopen.txt").to_string_lossy(),
    ));

    exercise_phase7_corrupt_and_unopened_pump_drain(&plan, &sp_in, &sp_out_fix, &sp_unopen);
    exercise_phase7_clean_merge_callfh_and_varying(
        dir,
        &plan,
        &in_p,
        &sp_in,
        &sp_out_fix,
        &sp_out_var,
        &sp_unopen,
    )?;
    set_callfh_to_extfh(false);
    assert_eq!(
        fs::read_to_string(&out_fix_p)?,
        "AA000001\nBB000002\nCC000003\n"
    );
    Ok(())
}

/// Exercises Fixed `GIVING` drain and post-finish `pump` rejection (`return 16`).
///
/// # Arguments
///
/// * `plan` - Encoded sort plan.
/// * `sp_in` - Input wire spec.
/// * `sp_out_fix` - Fixed output wire spec.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
pub(super) fn exercise_phase7_fixed_sort_and_late_pump(
    plan: &[u8],
    sp_in: &[u8],
    sp_out_fix: &[u8],
) {
    let mut sd = [b' '; 8];
    let mut fd = [b' '; 8];
    let mut st = *b"00";
    // SAFETY: Stack buffers and encoded wire specs remain valid across synchronous C-ABI calls.
    unsafe {
        assert_eq!(coblang_rt_sort_begin(plan.as_ptr(), plan.len(), 2, 8, 0), 0);
        let _ignored = coblang_rt_file_open(
            sp_in.as_ptr(),
            sp_in.len(),
            ptr::null(),
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp_in.as_ptr(),
                sp_in.len(),
                fd.as_mut_ptr(),
                8,
                st.as_mut_ptr(),
                0
            ),
            0
        );
        let _ignored = coblang_rt_file_close(sp_in.as_ptr(), sp_in.len(), 0, st.as_mut_ptr(), 0);
        assert_eq!(coblang_rt_sort_finish_input(0), 0);
        let _ignored = coblang_rt_file_open(
            sp_in.as_ptr(),
            sp_in.len(),
            ptr::null(),
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_open(
            sp_out_fix.as_ptr(),
            sp_out_fix.len(),
            ptr::null(),
            0,
            1,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp_out_fix.as_ptr(),
                sp_out_fix.len(),
                sd.as_mut_ptr(),
                8,
                0x20,
                fd.as_mut_ptr(),
                8,
                8,
                0,
                st.as_mut_ptr(),
                0
            ),
            0
        );
        let _ignored =
            coblang_rt_file_close(sp_out_fix.as_ptr(), sp_out_fix.len(), 0, st.as_mut_ptr(), 0);
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp_in.as_ptr(),
                sp_in.len(),
                fd.as_mut_ptr(),
                8,
                st.as_mut_ptr(),
                0
            ),
            16
        );
        let _ignored = coblang_rt_file_close(sp_in.as_ptr(), sp_in.len(), 0, st.as_mut_ptr(), 0);
        assert_eq!(coblang_rt_sort_end(), 16);
    }
}

/// Exercises `-fcallfh` `MERGE` input pump and Varying `GIVING` drain.
///
/// # Arguments
///
/// * `plan` - Encoded sort plan.
/// * `sp_out_fix` - Existing sorted file wire spec used as `MERGE` input.
/// * `sp_out_var` - Varying output wire spec.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
pub(super) fn exercise_phase7_callfh_merge_and_varying_drain(
    plan: &[u8],
    sp_out_fix: &[u8],
    sp_out_var: &[u8],
) {
    use coblang_rt::fileio_abi::test_support::set_callfh_to_extfh;

    let mut fd = [b' '; 8];
    let mut st = *b"00";
    // SAFETY: Stack buffers and encoded wire specs remain valid across synchronous C-ABI calls.
    unsafe {
        set_callfh_to_extfh(true);
        assert_eq!(
            coblang_rt_sort_begin(plan.as_ptr(), plan.len(), 2, 8, SORT_FLAG_IS_MERGE),
            0
        );
        assert_eq!(coblang_rt_sort_begin_merge_stream(), 0);
        let _ignored = coblang_rt_file_open(
            sp_out_fix.as_ptr(),
            sp_out_fix.len(),
            ptr::null(),
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp_out_fix.as_ptr(),
                sp_out_fix.len(),
                fd.as_mut_ptr(),
                8,
                st.as_mut_ptr(),
                0
            ),
            0
        );
        let _ignored =
            coblang_rt_file_close(sp_out_fix.as_ptr(), sp_out_fix.len(), 0, st.as_mut_ptr(), 0);
        assert_eq!(coblang_rt_sort_finish_input(0), 0);
        let _ignored = coblang_rt_file_open(
            sp_out_var.as_ptr(),
            sp_out_var.len(),
            ptr::null(),
            0,
            1,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp_out_var.as_ptr(),
                sp_out_var.len(),
                ptr::null_mut(),
                0,
                0x20,
                fd.as_mut_ptr(),
                2,
                8,
                1,
                st.as_mut_ptr(),
                0
            ),
            0
        );
        let _ignored =
            coblang_rt_file_close(sp_out_var.as_ptr(), sp_out_var.len(), 0, st.as_mut_ptr(), 0);
        assert_eq!(coblang_rt_sort_end(), 0);
    }
}

/// Exercises unlinked-file `fs::metadata` fallback, `MERGE` pump, and `-fcallfh` Varying `GIVING` drain.
///
/// # Arguments
///
/// * `dir` - Scratch directory.
/// * `plan` - Encoded sort plan.
/// * `in_p` - Input file path.
/// * `sp_in` - Input wire spec.
/// * `sp_out_fix` - Fixed output wire spec.
/// * `sp_out_var` - Varying output wire spec.
/// * `sp_unopen` - Unopened connector wire spec.
///
/// # Errors
///
/// Propagates scratch file I/O errors.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
pub(super) fn exercise_phase7_clean_merge_callfh_and_varying(
    dir: &std::path::Path,
    plan: &[u8],
    in_p: &std::path::Path,
    sp_in: &[u8],
    sp_out_fix: &[u8],
    sp_out_var: &[u8],
    sp_unopen: &[u8],
) -> Result<()> {
    exercise_phase7_fixed_sort_and_late_pump(plan, sp_in, sp_out_fix);
    _ = in_p;
    let mut fd = [b' '; 8];
    let mut st = *b"00";
    let unlinked_p = dir.join("unlinked_in.txt");
    fs::write(&unlinked_p, b"BB000002\nAA000001\n")?;
    let sp_unlink = encode_file_connector_spec(&base_spec(
        913,
        1,
        HirFileOrganization::LineSequential,
        &unlinked_p.to_string_lossy(),
    ));

    // SAFETY: Stack buffers and encoded wire specs remain valid across synchronous C-ABI calls.
    unsafe {
        assert_eq!(coblang_rt_sort_begin(plan.as_ptr(), plan.len(), 2, 8, 0), 0);
        let _ignored = coblang_rt_file_open(
            sp_unlink.as_ptr(),
            sp_unlink.len(),
            ptr::null(),
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        fs::remove_file(&unlinked_p)?;
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp_unlink.as_ptr(),
                sp_unlink.len(),
                fd.as_mut_ptr(),
                8,
                st.as_mut_ptr(),
                0
            ),
            0
        );
        let _ignored =
            coblang_rt_file_close(sp_unlink.as_ptr(), sp_unlink.len(), 0, st.as_mut_ptr(), 0);
        assert_eq!(coblang_rt_sort_finish_input(0), 0);
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp_unopen.as_ptr(),
                sp_unopen.len(),
                ptr::null_mut(),
                0,
                0x20,
                fd.as_mut_ptr(),
                2,
                8,
                1,
                ptr::null_mut(),
                0
            ),
            -1
        );
        assert_eq!(coblang_rt_sort_end(), 0);
    }

    exercise_phase7_shared_rollback_extend(dir)?;
    exercise_phase7_callfh_merge_and_varying_drain(plan, sp_out_fix, sp_out_var);
    Ok(())
}

/// Exercises two distinct rollback-enabled connectors extending the same backing file path.
///
/// # Arguments
///
/// * `dir` - Temporary test directory.
///
/// # Errors
///
/// Propagates scratch file I/O errors.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
pub(super) fn exercise_phase7_shared_rollback_extend(dir: &std::path::Path) -> Result<()> {
    let mut st = *b"00";
    let shared_tx_p = dir.join("shared_tx_ext.txt");
    fs::write(&shared_tx_p, b"INIT0000\n")?;
    let spec_first = encode_file_connector_spec(&base_spec(
        914,
        1,
        HirFileOrganization::LineSequential,
        &shared_tx_p.to_string_lossy(),
    ));
    let spec_second = encode_file_connector_spec(&base_spec(
        914,
        2,
        HirFileOrganization::LineSequential,
        &shared_tx_p.to_string_lossy(),
    ));
    // SAFETY: Stack buffers and encoded wire specs remain valid across synchronous C-ABI calls.
    unsafe {
        for sb_cur in [&spec_first, &spec_second, &spec_second] {
            let _ignored = coblang_rt_file_open(
                sb_cur.as_ptr(),
                sb_cur.len(),
                ptr::null(),
                0,
                3,
                0,
                1,
                0,
                0,
                0,
                st.as_mut_ptr(),
                0,
            );
            let _ignored = coblang_rt_file_write(
                sb_cur.as_ptr(),
                sb_cur.len(),
                b"REC00001".as_ptr(),
                8,
                0,
                0,
                0,
                1,
                0,
                st.as_mut_ptr(),
                0,
            );
            let _ignored =
                coblang_rt_file_close(sb_cur.as_ptr(), sb_cur.len(), 0, st.as_mut_ptr(), 0);
        }
    }
    Ok(())
}
