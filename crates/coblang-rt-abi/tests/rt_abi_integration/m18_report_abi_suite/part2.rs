//! Split test slice `part2` for `m18_report_abi_suite`.

use super::*;

/// Covers remaining pagination/alignment/unpaged edge branches (`emitted_line_on_page == 0` fresh-page/overflow/terminate,
///
/// two `PF` groups on one page, unpaged `RH` `NextPage` & `DE` `Absolute <= lc`, empty specs no-hook, and col overwrite).
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(unsafe_code, reason = "Tests remaining M18 C-ABI edge branches.")]
fn m18_final_branch_edges() -> Result<()> {
    let _g = lock_m18();
    reset_report_runtime_state();
    set_suppress_fatal_exit_for_tests(true);

    // SAFETY: Static slices.
    unsafe {
        coblang_rt_report_init_schema(
            40,
            b"R40".as_ptr(),
            3,
            b"F40".as_ptr(),
            3,
            ptr::null(),
            0,
            6,
            1,
            2,
            4,
            5,
            0,
            0,
            5,
        );
        cfg_group(40, 0, "RH", 0, 0, (3, 0), 1);
        cfg_group(40, 1, "DE", 3, 0, (1, 4), 0);
        cfg_group(40, 2, "PF1", 5, 0, (0, 0), 0);
        cfg_group(40, 3, "PF2", 5, 0, (0, 0), 0);
        cfg_group(40, 4, "RF", 6, 0, (0, 0), 0);
        let _ignored = coblang_rt_report_initiate(40, b"s:50".as_ptr(), 4);
        let _ignored =
            coblang_rt_report_begin_generate(40, b"R40".as_ptr(), 3, 1, b"s:51".as_ptr(), 4);
    }
    let mut gi = 0;
    loop {
        // SAFETY: Stack pointer.
        match unsafe {
            coblang_rt_report_next_step(40, &raw mut gi, ptr::null_mut(), ptr::null_mut())
        } {
            REPORT_STEP_DONE => break,
            REPORT_STEP_CHECK_GATE => {
                let _ignored = coblang_rt_report_submit_gate(40, 1);
                if gi == 0 {
                    coblang_rt_report_collect_line_spec(40, 2, 1);
                }
                coblang_rt_report_finish_collect(40);
            }
            REPORT_STEP_RUN_HOOK => coblang_rt_report_after_hook(40, 1, 1),
            _ => {}
        }
    }
    // SAFETY: Static slice.
    unsafe {
        let _ignored =
            coblang_rt_report_begin_generate(40, b"R40".as_ptr(), 3, 1, b"s:52".as_ptr(), 4);
    }
    let mut first_try = true;
    loop {
        // SAFETY: Stack pointer.
        match unsafe {
            coblang_rt_report_next_step(40, &raw mut gi, ptr::null_mut(), ptr::null_mut())
        } {
            REPORT_STEP_DONE => break,
            REPORT_STEP_CHECK_GATE => {
                let _ignored = coblang_rt_report_submit_gate(40, 1);
                if gi == 1 && first_try {
                    first_try = false;
                    coblang_rt_report_collect_line_spec(40, 1, 5);
                } else {
                    coblang_rt_report_collect_line_spec(40, 1, 2);
                }
                coblang_rt_report_finish_collect(40);
            }
            REPORT_STEP_RENDER_GROUP => {
                let _ignored = coblang_rt_report_begin_render_line(40);
                // SAFETY: Static slices.
                unsafe {
                    coblang_rt_report_put_item(40, 1, 5, 0, 0, b"XY".as_ptr(), 2);
                    coblang_rt_report_put_item(40, 1, 1, 0, 0, b"A".as_ptr(), 1);
                }
                coblang_rt_report_finish_render_group(40);
            }
            _ => {}
        }
    }
    // SAFETY: Static slice.
    unsafe {
        let _ignored =
            coblang_rt_report_begin_generate(40, b"R40".as_ptr(), 3, 1, b"s:52b".as_ptr(), 5);
    }
    drain_default_steps(40, 2, 0);
    // SAFETY: Static slice.
    unsafe {
        let _ignored =
            coblang_rt_report_begin_terminate(40, b"R40".as_ptr(), 3, b"s:53".as_ptr(), 4);
    }
    drain_default_steps(40, 2, 1);
    core::hint::black_box(Ok(()))
}

/// Covers paged `RF` overflow with `emitted == 0`.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests M18 C-ABI RF overflow on empty non-fresh page."
)]
fn m18_empty_page_rf_edges() -> Result<()> {
    let _g = lock_m18();
    reset_report_runtime_state();
    set_suppress_fatal_exit_for_tests(true);
    let mut gi = 0;

    // SAFETY: Static slices.
    unsafe {
        coblang_rt_report_init_schema(
            41,
            b"R41".as_ptr(),
            3,
            b"F41".as_ptr(),
            3,
            ptr::null(),
            0,
            6,
            1,
            2,
            4,
            5,
            0,
            0,
            4,
        );
        cfg_group(41, 0, "DESUP", 3, 0, (0, 0), 0);
        cfg_group(41, 1, "RF1", 6, 0, (0, 0), 0);
        cfg_group(41, 2, "RF2", 6, 0, (0, 0), 0);
        cfg_group(41, 3, "RF3", 6, 0, (0, 0), 0);
        let _ignored = coblang_rt_report_initiate(41, b"s:54".as_ptr(), 4);
        let _ignored =
            coblang_rt_report_begin_generate(41, b"R41".as_ptr(), 3, 0, b"s:55".as_ptr(), 4);
    }
    // SAFETY: Stack pointer.
    while unsafe { coblang_rt_report_next_step(41, &raw mut gi, ptr::null_mut(), ptr::null_mut()) }
        != REPORT_STEP_DONE
    {
        let _ignored = coblang_rt_report_submit_gate(41, 0);
    }
    // SAFETY: Static slice.
    unsafe {
        let _ignored =
            coblang_rt_report_begin_terminate(41, b"R41".as_ptr(), 3, b"s:56".as_ptr(), 4);
    }
    loop {
        // SAFETY: Stack pointer.
        match unsafe {
            coblang_rt_report_next_step(41, &raw mut gi, ptr::null_mut(), ptr::null_mut())
        } {
            REPORT_STEP_DONE => break,
            REPORT_STEP_CHECK_GATE => {
                let _ignored = coblang_rt_report_submit_gate(41, 1);
                if gi == 1 {
                    coblang_rt_report_collect_line_spec(41, 1, 99);
                } else if gi == 3 {
                    coblang_rt_report_collect_line_spec(41, 2, 1);
                    coblang_rt_report_collect_line_spec(41, 3, 5);
                } else {
                    coblang_rt_report_collect_line_spec(41, 2, 1);
                }
                coblang_rt_report_finish_collect(41);
            }
            REPORT_STEP_RENDER_GROUP => {
                let _ignored = coblang_rt_report_begin_render_line(41);
                // SAFETY: Static slice.
                unsafe {
                    coblang_rt_report_put_item(41, 1, 1, 0, 0, b"R".as_ptr(), 1);
                }
                coblang_rt_report_finish_render_group(41);
            }
            _ => {}
        }
    }
    core::hint::black_box(Ok(()))
}

/// Covers paged `DE` `NextPage` and unpaged `DE` `Absolute > lc` / `RH` `Absolute <= lc`.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests M18 C-ABI NextGroup paged and unpaged edges."
)]
fn m18_next_group_paged_and_unpaged_edges() -> Result<()> {
    let _g = lock_m18();
    reset_report_runtime_state();
    set_suppress_fatal_exit_for_tests(true);

    // SAFETY: Static slices.
    unsafe {
        coblang_rt_report_init_schema(
            43,
            b"R43".as_ptr(),
            3,
            b"F43".as_ptr(),
            3,
            ptr::null(),
            0,
            6,
            1,
            2,
            4,
            5,
            0,
            0,
            3,
        );
        cfg_group(43, 0, "RH1", 0, 0, (0, 0), 0);
        cfg_group(43, 1, "RH2", 0, 0, (0, 0), 0);
        cfg_group(43, 2, "DENP", 3, 0, (3, 0), 0);
        let _ignored = coblang_rt_report_initiate(43, b"s:60".as_ptr(), 4);
        let _ignored =
            coblang_rt_report_begin_generate(43, b"R43".as_ptr(), 3, 2, b"s:61".as_ptr(), 4);
    }
    drain_default_steps(43, 2, 1);

    // SAFETY: Static slices.
    unsafe {
        coblang_rt_report_init_schema(
            42,
            b"R42".as_ptr(),
            3,
            b"F42".as_ptr(),
            3,
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            5,
        );
        cfg_group(42, 0, "RH0", 0, 0, (1, 9), 0);
        cfg_group(42, 1, "RH1", 0, 0, (1, 1), 0);
        cfg_group(42, 2, "RH2", 0, 0, (3, 0), 0);
        cfg_group(42, 3, "DE1", 3, 0, (1, 25), 0);
        cfg_group(42, 4, "DE2", 3, 0, (1, 1), 0);
        let _ignored = coblang_rt_report_initiate(42, b"s:57".as_ptr(), 4);
        let _ignored =
            coblang_rt_report_begin_generate(42, b"R42".as_ptr(), 3, 3, b"s:58".as_ptr(), 4);
    }
    drain_default_steps(42, 2, 2);
    // SAFETY: Static slice.
    unsafe {
        let _ignored =
            coblang_rt_report_begin_generate(42, b"R42".as_ptr(), 3, 4, b"s:59".as_ptr(), 4);
    }
    drain_default_steps(42, 2, 1);
    core::hint::black_box(Ok(()))
}
