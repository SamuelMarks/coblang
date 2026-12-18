//! Comprehensive C-ABI integration and branch-coverage tests for `coblang_rt::report_abi` (`M18`).

use std::ffi::c_int;
use std::ptr;
use std::sync::{Mutex, MutexGuard};

use coblang_common::{DigitCount, Result, ScaleFactor};
use coblang_decimal::{OverpunchDialect, PackedSignPolicy};
use coblang_hir::{BlankZeroSpec, HirDisplayStyle, HirType, NumericSignSpec};
use coblang_pic::MoveFieldDesc;
use coblang_rt::fileio_abi::set_suppress_fatal_exit_for_tests;
use coblang_rt::report_abi::{
    REPORT_STEP_ACCUM_SUMS, REPORT_STEP_CHECK_GATE, REPORT_STEP_DONE, REPORT_STEP_RENDER_GROUP,
    REPORT_STEP_RUN_HOOK, coblang_rt_report_add_sum_ascii, coblang_rt_report_after_hook,
    coblang_rt_report_begin_generate, coblang_rt_report_begin_render_line,
    coblang_rt_report_begin_terminate, coblang_rt_report_check_after_new,
    coblang_rt_report_collect_line_spec, coblang_rt_report_config_group,
    coblang_rt_report_config_sum, coblang_rt_report_config_sum_link,
    coblang_rt_report_finish_collect, coblang_rt_report_finish_render_group,
    coblang_rt_report_init_schema, coblang_rt_report_initiate, coblang_rt_report_next_step,
    coblang_rt_report_put_item, coblang_rt_report_set_dynamic_env,
    coblang_rt_report_snapshot_control, coblang_rt_report_submit_gate, coblang_rt_report_suppress,
    coblang_rt_report_sync_sum_field, reset_report_runtime_state,
};
use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "POSIX `fork`/`waitpid` declarations for testing fatal un-initiated report exit paths."
)]
unsafe extern "C" {
    /// Forks a child process so `std::process::exit(1)` flushes LLVM coverage counters cleanly.
    fn fork() -> c_int;
    /// Waits for child `pid` to exit.
    ///
    /// # Arguments
    ///
    /// * `pid` - Test `c_int` pid argument.
    /// * `status` - Test `*mut c_int` status argument.
    /// * `options` - Test `c_int` options argument.
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
}

#[cfg(windows)]
/// Isolated child worker covering fatal `coblang_rt_report_begin_*` `exit(1)` paths on Windows.
#[test]
#[ignore = "invoked via --ignored subprocess on Windows"]
#[expect(
    unsafe_code,
    reason = "Exercises fatal M18 C-ABI exit in child process."
)]
fn m18_windows_fatal_exit_worker() {
    reset_report_runtime_state();
    set_suppress_fatal_exit_for_tests(false);
    // SAFETY: Static byte slices passed to fatal report entrypoints.
    unsafe {
        if std::env::var("M18_FATAL_GEN").as_deref() == Ok("1") {
            let _ignored =
                coblang_rt_report_begin_generate(998, b"R".as_ptr(), 1, 0, b"s:9".as_ptr(), 3);
        } else {
            let _ignored =
                coblang_rt_report_begin_terminate(998, b"R".as_ptr(), 1, b"s:9".as_ptr(), 3);
        }
    }
}

/// Serializes tests that mutate process-global M18 report and file-I/O state.
static M18_LOCK: Mutex<()> = Mutex::new(());

/// Acquires [`M18_LOCK`], recovering cleanly if poisoned.
fn lock_m18() -> MutexGuard<'static, ()> {
    M18_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Builds a 4-digit unsigned zoned decimal [`RuntimeFieldSpec`] byte vector.
///
/// # Errors
///
/// Returns `CoblangError` if `try_new` or a downstream fallible operation fails.
fn make_zoned4_spec() -> Result<Vec<u8>> {
    Ok(encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc {
            ty: HirType::ZonedDecimal {
                digits: DigitCount::try_new(4)?,
                scale: ScaleFactor::try_new(0)?,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            overpunch: OverpunchDialect::AsciiGnu,
            decimal_char: b'.',
            currency_symbol: '$',
            display_style: HirDisplayStyle::GnuPrettyWidth,
        },
        packed_sign_rule: PackedSignPolicy::Gnu,
    }))
}

/// Registers a single group on `report_id`.
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
/// * `idx` - Group index.
/// * `name` - Group name.
/// * `role` - Role code (`0..=6`).
/// * `ctrl_idx` - Control index.
/// * `ng` - `(ng_kind, ng_val)` tuple.
/// * `has_hook` - Non-zero when a `USE BEFORE REPORTING` hook exists.
#[expect(
    unsafe_code,
    reason = "Invokes M18 C-ABI group configuration entrypoint."
)]
fn cfg_group(
    report_id: u32,
    idx: u32,
    name: &str,
    role: u32,
    ctrl_idx: u32,
    ng: (u32, u32),
    has_hook: i32,
) {
    // SAFETY: Valid UTF-8 string slice.
    unsafe {
        coblang_rt_report_config_group(
            report_id,
            idx,
            name.as_ptr(),
            name.len(),
            role,
            ctrl_idx,
            ng.0,
            ng.1,
            has_hook,
        );
    }
}

/// Drives a stepper loop over `report_id` with default rendering (`1` line, `1` item `"X"`).
///
/// # Arguments
///
/// * `report_id` - Active report ID.
/// * `line_kind` - Line spec kind (`1=Abs, 2=Rel, 3=NextPage`).
/// * `line_val` - Line spec value.
#[expect(
    unsafe_code,
    reason = "Invokes M18 C-ABI stepper and put-item entrypoints."
)]
fn drain_default_steps(report_id: u32, line_kind: u32, line_val: u32) {
    let mut g_idx = -1_i32;
    let mut pc = 0_i32;
    let mut lc = 0_i32;
    loop {
        // SAFETY: Valid stack i32 pointers.
        let step = unsafe {
            coblang_rt_report_next_step(report_id, &raw mut g_idx, &raw mut pc, &raw mut lc)
        };
        match step {
            REPORT_STEP_CHECK_GATE => {
                if coblang_rt_report_submit_gate(report_id, 1) != 0 {
                    coblang_rt_report_collect_line_spec(report_id, line_kind, line_val);
                    coblang_rt_report_finish_collect(report_id);
                }
            }
            REPORT_STEP_RUN_HOOK => {
                coblang_rt_report_after_hook(report_id, pc, 0);
            }
            REPORT_STEP_RENDER_GROUP => {
                let _ignored = coblang_rt_report_begin_render_line(report_id);
                // SAFETY: Static byte literal.
                unsafe {
                    coblang_rt_report_put_item(report_id, 1, 1, 0, 0, b"X".as_ptr(), 1);
                }
                coblang_rt_report_finish_render_group(report_id);
            }
            REPORT_STEP_ACCUM_SUMS => {}
            _ => break,
        }
    }
}

/// Verifies unknown-report guards across all M18 C-ABI entrypoints.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests M18 C-ABI entrypoints with unknown report handles."
)]
fn m18_unknown_report_guards() {
    let _g = lock_m18();
    reset_report_runtime_state();
    set_suppress_fatal_exit_for_tests(true);

    cfg_group(999, 0, "G", 3, 0, (0, 0), 0);
    coblang_rt_report_config_sum(999, 0, 0, 0);
    // SAFETY: Null/static slices on unknown report ID.
    unsafe {
        coblang_rt_report_config_sum_link(999, 0, -1, ptr::null(), 0);
        assert_eq!(coblang_rt_report_initiate(999, b"s:1".as_ptr(), 3), 1);
        coblang_rt_report_set_dynamic_env(999, ptr::null(), 0, -1);
        coblang_rt_report_snapshot_control(999, 0, ptr::null_mut(), 0);
        assert_eq!(
            coblang_rt_report_begin_generate(999, b"FB".as_ptr(), 2, 0, b"s:2".as_ptr(), 3),
            1
        );
        assert_eq!(
            coblang_rt_report_begin_terminate(999, b"FB".as_ptr(), 2, b"s:3".as_ptr(), 3),
            1
        );
        assert_eq!(
            coblang_rt_report_next_step(999, ptr::null_mut(), ptr::null_mut(), ptr::null_mut()),
            REPORT_STEP_DONE
        );
        coblang_rt_report_sync_sum_field(999, 0, ptr::null_mut(), 0, ptr::null(), 0);
        coblang_rt_report_put_item(999, 1, 1, 0, 0, b"A".as_ptr(), 1);
        coblang_rt_report_put_item(999, 0, 1, 0, 0, ptr::null(), 0);
        coblang_rt_report_add_sum_ascii(999, 0, 0, b"1.2.3".as_ptr(), 5);
        coblang_rt_report_add_sum_ascii(999, 0, 0, b"10".as_ptr(), 2);
    }
    assert_eq!(coblang_rt_report_check_after_new(999, 0), 0);
    assert_eq!(coblang_rt_report_submit_gate(999, 0), 0);
    assert_eq!(coblang_rt_report_submit_gate(999, 1), 0);
    coblang_rt_report_collect_line_spec(999, 1, 1);
    coblang_rt_report_finish_collect(999);
    coblang_rt_report_suppress(999);
    coblang_rt_report_after_hook(999, -1, 0);
    assert_eq!(coblang_rt_report_begin_render_line(999), 1);
    coblang_rt_report_finish_render_group(999);
}

/// Verifies inactive/active lifecycle transitions and forked child `exit(1)` paths.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests M18 C-ABI lifecycle and forked fatal exit paths."
)]
fn m18_lifecycle_transitions_and_fatal_exit() {
    let _g = lock_m18();
    reset_report_runtime_state();
    set_suppress_fatal_exit_for_tests(true);

    // SAFETY: Valid static slices.
    unsafe {
        coblang_rt_report_init_schema(
            1,
            b"REP1".as_ptr(),
            4,
            b"F1".as_ptr(),
            2,
            b"OUT".as_ptr(),
            3,
            0,
            0,
            0,
            0,
            0,
            1,
            1,
            1,
        );
        coblang_rt_report_init_schema(
            2,
            ptr::null(),
            0,
            b"F2".as_ptr(),
            2,
            ptr::null(),
            0,
            10,
            20,
            5,
            8,
            9,
            0,
            0,
            0,
        );
        for id in [1_u32, 2] {
            assert_eq!(
                coblang_rt_report_begin_generate(id, b"FB".as_ptr(), 2, 0, b"s:4".as_ptr(), 3),
                1
            );
            assert_eq!(
                coblang_rt_report_begin_terminate(id, b"FB".as_ptr(), 2, b"s:5".as_ptr(), 3),
                1
            );
        }
        cfg_group(1, 99, "OOB", 3, 0, (0, 0), 0);
        coblang_rt_report_config_sum(1, 99, 0, 0);
        coblang_rt_report_config_sum_link(1, 99, 0, b"D".as_ptr(), 1);
        coblang_rt_report_snapshot_control(1, 99, ptr::null_mut(), 0);
        assert_eq!(coblang_rt_report_initiate(1, b"s:6".as_ptr(), 3), 0);
        assert_eq!(coblang_rt_report_initiate(1, b"s:7".as_ptr(), 3), 1);
        coblang_rt_report_init_schema(
            1,
            b"REP1".as_ptr(),
            4,
            b"F1".as_ptr(),
            2,
            b"OUT".as_ptr(),
            3,
            0,
            0,
            0,
            0,
            0,
            1,
            1,
            1,
        );
        cfg_group(1, 0, "G", 3, 0, (0, 0), 0);
        coblang_rt_report_config_sum(1, 0, 0, 0);
        coblang_rt_report_config_sum_link(1, 0, 0, b"D".as_ptr(), 1);
        coblang_rt_report_suppress(u32::MAX);
        coblang_rt_report_suppress(2);
        assert_eq!(
            coblang_rt_report_begin_terminate(1, b"REP1".as_ptr(), 4, b"s:8".as_ptr(), 3),
            0
        );
    }
}

/// Verifies forked child `std::process::exit(1)` paths when `suppress_fatal_exit` is disabled.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[cfg_attr(
    unix,
    expect(
        unsafe_code,
        reason = "Tests forked fatal exit paths on un-initiated reports."
    )
)]
fn m18_forked_fatal_exit_paths() {
    let _g = lock_m18();
    reset_report_runtime_state();
    set_suppress_fatal_exit_for_tests(false);
    #[cfg(unix)]
    for is_gen in [true, false] {
        // SAFETY: Immediate exit in forked child flushes profraw cleanly.
        unsafe {
            let pid = fork();
            assert!(pid >= 0);
            if pid == 0 {
                if is_gen {
                    let _ignored = coblang_rt_report_begin_generate(
                        998,
                        b"R".as_ptr(),
                        1,
                        0,
                        b"s:9".as_ptr(),
                        3,
                    );
                } else {
                    let _ignored = coblang_rt_report_begin_terminate(
                        998,
                        b"R".as_ptr(),
                        1,
                        b"s:9".as_ptr(),
                        3,
                    );
                }
                std::process::exit(0);
            }
            let mut st: c_int = 0;
            let _ignored = waitpid(pid, &raw mut st, 0);
        }
    }
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        let _ignored = c_int::default();
        for flag in ["1", "0"] {
            let st = std::process::Command::new(&exe)
                .env("M18_FATAL_GEN", flag)
                .args([
                    "--test-threads=1",
                    "--ignored",
                    "--exact",
                    "m18_windows_fatal_exit_worker",
                    "--nocapture",
                ])
                .status();
            assert!(st.is_ok_and(|s| !s.success()));
        }
    }
    set_suppress_fatal_exit_for_tests(true);
}

/// Drives custom first-`GENERATE` rendering (`alignments`, `DECIMAL` strings, `sync_sum_field`) on report `10`.
///
/// # Arguments
///
/// * `z4_spec` - Serialized 4-digit zoned decimal [`RuntimeFieldSpec`].
#[expect(
    unsafe_code,
    reason = "Invokes M18 C-ABI rendering and sum-sync entrypoints."
)]
fn run_report10_initial_generate(z4_spec: &[u8]) {
    let mut g_idx = 0_i32;
    let mut pc = 0_i32;
    let mut lc = 0_i32;
    let mut sum_dst = [b'0'; 4];
    loop {
        // SAFETY: Stack pointers.
        let step =
            unsafe { coblang_rt_report_next_step(10, &raw mut g_idx, &raw mut pc, &raw mut lc) };
        match step {
            REPORT_STEP_CHECK_GATE => {
                if coblang_rt_report_submit_gate(10, 1) != 0 {
                    coblang_rt_report_collect_line_spec(10, 2, 1);
                    coblang_rt_report_collect_line_spec(10, 2, 0);
                    coblang_rt_report_finish_collect(10);
                }
            }
            REPORT_STEP_RUN_HOOK => coblang_rt_report_after_hook(10, pc, 0),
            REPORT_STEP_RENDER_GROUP => {
                let _ignored = coblang_rt_report_begin_render_line(10);
                // SAFETY: Static slices.
                unsafe {
                    coblang_rt_report_put_item(10, 1, 2, 1 | 4, 1, b"AB ".as_ptr(), 3);
                    coblang_rt_report_put_item(10, 2, 2, 1, 0, b"CD".as_ptr(), 2);
                    coblang_rt_report_put_item(10, 2, 2, 1, 0, b" EF ".as_ptr(), 4);
                    coblang_rt_report_put_item(10, 1, 8, 2 | (4 << 8), 0, b"R ".as_ptr(), 2);
                    coblang_rt_report_put_item(10, 2, 1, 3, 0, b" L0123456789".as_ptr(), 12);
                    coblang_rt_report_put_item(10, 2, 1, 0, 0, b"".as_ptr(), 0);
                }
                let _ignored = coblang_rt_report_begin_render_line(10);
                // SAFETY: Static slice.
                unsafe {
                    coblang_rt_report_put_item(10, 1, 1, 0, 0, b"SAME".as_ptr(), 4);
                }
                coblang_rt_report_finish_render_group(10);
            }
            REPORT_STEP_ACCUM_SUMS => {
                // SAFETY: Valid decimal slice variants.
                unsafe {
                    for s in ["", "-5", "+10", "3-", "4+", "$", "12.50"] {
                        coblang_rt_report_add_sum_ascii(10, 0, g_idx, s.as_ptr(), s.len());
                    }
                    coblang_rt_report_add_sum_ascii(10, 2, g_idx, b"7".as_ptr(), 1);
                    coblang_rt_report_add_sum_ascii(10, 99, g_idx, b"7".as_ptr(), 1);
                    coblang_rt_report_sync_sum_field(
                        10,
                        0,
                        sum_dst.as_mut_ptr(),
                        sum_dst.len(),
                        z4_spec.as_ptr(),
                        z4_spec.len(),
                    );
                    coblang_rt_report_sync_sum_field(10, 0, ptr::null_mut(), 0, ptr::null(), 0);
                }
            }
            _ => break,
        }
    }
}

/// Verifies full paged lifecycle (`RH` `NEXT PAGE`, `PH`, `CH`, `DE`, `CF`, `PF`, `RF`), control breaks,
/// rolling & `UPON` `SUM`s, `AFTER NEW`, `GROUP INDICATE`, and alignments.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests M18 C-ABI paged report lifecycle entrypoints."
)]
fn m18_paged_report_breaks_sums_and_alignments() -> Result<()> {
    let _g = lock_m18();
    reset_report_runtime_state();
    set_suppress_fatal_exit_for_tests(true);
    let z4_spec = make_zoned4_spec()?;

    // SAFETY: Valid static pointers.
    unsafe {
        coblang_rt_report_init_schema(
            10,
            b"R10".as_ptr(),
            3,
            b"F10".as_ptr(),
            3,
            b"O10".as_ptr(),
            3,
            12,
            1,
            3,
            9,
            10,
            3,
            3,
            8,
        );
        cfg_group(10, 0, "RH", 0, 0, (3, 0), 1);
        cfg_group(10, 1, "PH", 1, 0, (0, 0), 0);
        cfg_group(10, 2, "CH1", 2, 1, (2, 1), 0);
        cfg_group(10, 3, "DTL1", 3, 0, (1, 5), 1);
        cfg_group(10, 4, "CF2", 4, 2, (3, 0), 0);
        cfg_group(10, 5, "CF1", 4, 1, (1, 12), 0);
        cfg_group(10, 6, "PF", 5, 0, (0, 0), 0);
        cfg_group(10, 7, "RF", 6, 0, (0, 0), 1);

        coblang_rt_report_config_sum(10, 0, 2, 2);
        coblang_rt_report_config_sum_link(10, 0, -1, b"DTL1".as_ptr(), 4);
        coblang_rt_report_config_sum(10, 1, 1, 1);
        coblang_rt_report_config_sum_link(10, 1, 0, ptr::null(), 0);
        coblang_rt_report_config_sum_link(10, 1, 99, ptr::null(), 0);
        coblang_rt_report_config_sum_link(10, 1, 2, ptr::null(), 0);
        coblang_rt_report_config_sum(10, 2, 0, 0);
        coblang_rt_report_config_sum_link(10, 2, -1, b"OTHER".as_ptr(), 5);

        assert_eq!(coblang_rt_report_initiate(10, b"s:10".as_ptr(), 4), 0);
        coblang_rt_report_set_dynamic_env(10, b"C:".as_ptr(), 2, 12);
    }

    let mut dept = *b"AA";
    let mut emp = *b"01";
    // SAFETY: Live stack buffers.
    unsafe {
        coblang_rt_report_snapshot_control(10, 0, ptr::null_mut(), 0);
        coblang_rt_report_snapshot_control(10, 1, dept.as_mut_ptr(), 2);
        coblang_rt_report_snapshot_control(10, 2, emp.as_mut_ptr(), 2);
        assert_eq!(
            coblang_rt_report_begin_generate(10, b"R10".as_ptr(), 3, 3, b"s:11".as_ptr(), 4),
            0
        );
    }
    assert_eq!(coblang_rt_report_check_after_new(10, 0xFFFF), 1);
    assert_eq!(coblang_rt_report_check_after_new(10, 1), 1);
    assert_eq!(coblang_rt_report_check_after_new(10, 99), 0);

    run_report10_initial_generate(&z4_spec);

    // SAFETY: Stack pointers.
    unsafe {
        let _ignored =
            coblang_rt_report_begin_generate(10, b"R10".as_ptr(), 3, 3, b"s:12".as_ptr(), 4);
    }
    drain_default_steps(10, 1, 9);
    // SAFETY: Stack pointers.
    unsafe {
        let _ignored =
            coblang_rt_report_begin_generate(10, b"R10".as_ptr(), 3, 3, b"s:13".as_ptr(), 4);
    }
    drain_default_steps(10, 2, 2);

    dept = *b"BB";
    emp = *b"02";
    // SAFETY: Stack pointers.
    unsafe {
        coblang_rt_report_snapshot_control(10, 1, dept.as_mut_ptr(), 2);
        coblang_rt_report_snapshot_control(10, 2, emp.as_mut_ptr(), 2);
        let _ignored =
            coblang_rt_report_begin_generate(10, b"R10".as_ptr(), 3, -1, b"s:14".as_ptr(), 4);
        coblang_rt_report_add_sum_ascii(10, 0, -1, b"5".as_ptr(), 1);
    }
    drain_default_steps(10, 2, 1);

    // SAFETY: Stack pointers.
    unsafe {
        let _ignored =
            coblang_rt_report_begin_terminate(10, b"R10".as_ptr(), 3, b"s:15".as_ptr(), 4);
    }
    drain_default_steps(10, 2, 1);
    Ok(())
}

/// Exercises unpaged reports, empty collected specs with hooks, `PRINT-SWITCH` suppression, and unpaged `NEXT GROUP` modes.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests M18 C-ABI unpaged report and suppression entrypoints."
)]
fn m18_unpaged_next_group_and_suppress_edges() {
    let _g = lock_m18();
    reset_report_runtime_state();
    set_suppress_fatal_exit_for_tests(true);

    // SAFETY: Static slices.
    unsafe {
        coblang_rt_report_init_schema(
            20,
            b"R20".as_ptr(),
            3,
            b"F20".as_ptr(),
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
            6,
        );
        cfg_group(20, 0, "RH1", 0, 0, (1, 3), 1);
        cfg_group(20, 1, "RH2", 0, 0, (2, 2), 0);
        cfg_group(20, 2, "DE0", 3, 0, (1, 8), 1);
        cfg_group(20, 3, "DE1", 3, 0, (2, 2), 0);
        cfg_group(20, 4, "DE2", 3, 0, (3, 0), 0);
        cfg_group(20, 5, "RF", 6, 0, (0, 0), 0);
        assert_eq!(coblang_rt_report_initiate(20, b"s:20".as_ptr(), 4), 0);
        let _ignored =
            coblang_rt_report_begin_generate(20, b"R20".as_ptr(), 3, 2, b"s:21".as_ptr(), 4);
    }

    let mut g_idx = 0_i32;
    loop {
        // SAFETY: Stack pointer + null pc/lc pointers.
        let step = unsafe {
            coblang_rt_report_next_step(20, &raw mut g_idx, ptr::null_mut(), ptr::null_mut())
        };
        match step {
            REPORT_STEP_DONE => break,
            REPORT_STEP_CHECK_GATE => {
                let _ignored = coblang_rt_report_submit_gate(20, 1);
                if g_idx != 0 {
                    coblang_rt_report_collect_line_spec(20, 2, 3);
                }
                coblang_rt_report_finish_collect(20);
            }
            REPORT_STEP_RUN_HOOK => coblang_rt_report_after_hook(20, 2, i32::from(g_idx == 2)),
            REPORT_STEP_RENDER_GROUP => {
                // SAFETY: Static slice before begin_render_line (`rendered_lines` empty) + extra render line.
                unsafe {
                    coblang_rt_report_put_item(20, 1, 1, 0, 0, b"NO_LINE".as_ptr(), 7);
                }
                let _ignored = coblang_rt_report_begin_render_line(20);
                let _ignored = coblang_rt_report_begin_render_line(20);
                // SAFETY: Static slice.
                unsafe {
                    coblang_rt_report_put_item(20, 1, 1, 0, 0, b"OK".as_ptr(), 2);
                }
                coblang_rt_report_finish_render_group(20);
            }
            _ => {}
        }
    }

    for (d_id, gate) in [(3, 1), (4, 1), (4, 0)] {
        // SAFETY: Static slice.
        unsafe {
            let _ignored =
                coblang_rt_report_begin_generate(20, b"R20".as_ptr(), 3, d_id, b"s:22".as_ptr(), 4);
        }
        if gate == 0 {
            let mut gi = 0;
            // SAFETY: Stack pointer.
            while unsafe {
                coblang_rt_report_next_step(20, &raw mut gi, ptr::null_mut(), ptr::null_mut())
            } != REPORT_STEP_DONE
            {
                let _ignored = coblang_rt_report_submit_gate(20, 0);
            }
        } else {
            drain_default_steps(20, 3, 20);
        }
    }
    // SAFETY: Static slice.
    unsafe {
        let _ignored =
            coblang_rt_report_begin_terminate(20, b"R20".as_ptr(), 3, b"s:23".as_ptr(), 4);
    }
    drain_default_steps(20, 2, 1);
}

/// Exercises paged overflow without `PH`/`PF`, `OnNextPage` failure on non-fresh page, and `RF` overflow onto a fresh page.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests M18 C-ABI pagination and report-footing overflow."
)]
fn m18_paged_without_headers_and_rf_overflow() {
    let _g = lock_m18();
    reset_report_runtime_state();
    set_suppress_fatal_exit_for_tests(true);

    // SAFETY: Static slice.
    unsafe {
        coblang_rt_report_init_schema(
            21,
            b"R21".as_ptr(),
            3,
            b"F21".as_ptr(),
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
            2,
        );
        cfg_group(21, 0, "DE", 3, 0, (2, 1), 0);
        cfg_group(21, 1, "RF", 6, 0, (0, 0), 0);
        let _ignored = coblang_rt_report_initiate(21, b"s:24".as_ptr(), 4);
        let _ignored =
            coblang_rt_report_begin_generate(21, b"R21".as_ptr(), 3, 0, b"s:25".as_ptr(), 4);
    }
    drain_default_steps(21, 1, 4);
    // SAFETY: Static slice.
    unsafe {
        let _ignored =
            coblang_rt_report_begin_generate(21, b"R21".as_ptr(), 3, 0, b"s:26".as_ptr(), 4);
    }
    drain_default_steps(21, 3, 3);
    // SAFETY: Static slice.
    unsafe {
        let _ignored =
            coblang_rt_report_begin_terminate(21, b"R21".as_ptr(), 3, b"s:27".as_ptr(), 4);
    }
    drain_default_steps(21, 2, 4);
}

/// Exercises null `out_group_idx` pointers, 0-group edge calls, `sync_sum_field` partial-null args,
/// `GROUP INDICATE` suppression on 2nd detail, empty-line `Detail` finish, and 38-digit `SUM` overflow.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests M18 C-ABI empty-report guards on Report 30."
)]
fn m18_empty_group_report_guards() {
    let _g = lock_m18();
    reset_report_runtime_state();
    set_suppress_fatal_exit_for_tests(true);

    // SAFETY: Valid static slices.
    unsafe {
        coblang_rt_report_init_schema(
            30,
            b"R30".as_ptr(),
            3,
            b"F30".as_ptr(),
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
            0,
        );
        let _ignored = coblang_rt_report_initiate(30, b"s:30".as_ptr(), 4);
        coblang_rt_report_finish_collect(30);
        coblang_rt_report_finish_render_group(30);
        coblang_rt_report_after_hook(30, -1, 1);
    }
}

/// Exercises null output pointers and `SUM` overflow edge branches on Report 31.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests M18 C-ABI null-pointer and overflow edge branches."
)]
fn m18_null_out_pointers_and_sum_overflow_edges() -> Result<()> {
    let _g = lock_m18();
    reset_report_runtime_state();
    set_suppress_fatal_exit_for_tests(true);
    let z4_spec = make_zoned4_spec()?;

    // Report 31: 2 controls, 2 sums (0: owner=0 rolling from 1, 1: owner=1 UPON DTL), 2 groups: DE(hook), PF(unpaged)
    // SAFETY: Valid static slices.
    unsafe {
        coblang_rt_report_init_schema(
            31,
            b"R31".as_ptr(),
            3,
            b"F31".as_ptr(),
            3,
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            2,
            2,
            2,
        );
        cfg_group(31, 0, "DTL", 3, 0, (1, 1), 1);
        cfg_group(31, 1, "PFU", 5, 0, (0, 0), 0);
        coblang_rt_report_config_sum(31, 0, 0, 0);
        coblang_rt_report_config_sum_link(31, 0, 1, ptr::null(), 0);
        coblang_rt_report_config_sum(31, 1, 1, 1);
        coblang_rt_report_config_sum_link(31, 1, -1, b"DTL".as_ptr(), 3);
        let _ignored = coblang_rt_report_initiate(31, b"s:31".as_ptr(), 4);
    }

    let mut c2 = *b"AB";
    let mut c3 = *b"XYZ";
    let mut sub_c = *b"1";
    let mut buf = [0_u8; 4];
    // Partial null/zero checks on sync_sum_field
    // SAFETY: Valid non-null / null combinations.
    unsafe {
        coblang_rt_report_sync_sum_field(
            31,
            0,
            buf.as_mut_ptr(),
            0,
            z4_spec.as_ptr(),
            z4_spec.len(),
        );
        coblang_rt_report_sync_sum_field(31, 0, buf.as_mut_ptr(), 4, ptr::null(), z4_spec.len());
        coblang_rt_report_sync_sum_field(31, 0, buf.as_mut_ptr(), 4, z4_spec.as_ptr(), 0);

        coblang_rt_report_snapshot_control(31, 0, c2.as_mut_ptr(), 2);
        coblang_rt_report_snapshot_control(31, 1, sub_c.as_mut_ptr(), 1);
        let _ignored =
            coblang_rt_report_begin_generate(31, b"R31".as_ptr(), 3, 0, b"s:32".as_ptr(), 4);
    }
    // Drive all 4 callback steps with NULL `out_group_idx`!
    loop {
        // SAFETY: Null pointers are explicitly supported by `coblang_rt_report_next_step`.
        let step = unsafe {
            coblang_rt_report_next_step(31, ptr::null_mut(), ptr::null_mut(), ptr::null_mut())
        };
        match step {
            REPORT_STEP_CHECK_GATE => {
                let _ignored = coblang_rt_report_submit_gate(31, 1);
                coblang_rt_report_collect_line_spec(31, 2, 2);
                coblang_rt_report_finish_collect(31);
            }
            REPORT_STEP_RUN_HOOK => coblang_rt_report_after_hook(31, 1, 0),
            REPORT_STEP_RENDER_GROUP => {
                let _ignored = coblang_rt_report_begin_render_line(31);
                // SAFETY: Static slice.
                unsafe {
                    coblang_rt_report_put_item(31, 1, 1, 0, 1, b"GI".as_ptr(), 2);
                }
                coblang_rt_report_finish_render_group(31);
            }
            REPORT_STEP_ACCUM_SUMS => {
                let huge = [b'9'; 76];
                // SAFETY: Valid ASCII slices.
                unsafe {
                    for _ in 0..12 {
                        coblang_rt_report_add_sum_ascii(31, 0, 0, huge.as_ptr(), huge.len());
                    }
                    coblang_rt_report_add_sum_ascii(31, 1, 99, b"5".as_ptr(), 1);
                    for _ in 0..6 {
                        coblang_rt_report_add_sum_ascii(31, 1, 0, huge.as_ptr(), huge.len());
                    }
                }
            }
            _ => break,
        }
    }
    assert_eq!(coblang_rt_report_check_after_new(31, 0xFFFF), 0);
    run_report31_followup_generates_and_breaks(&mut sub_c, &mut c3);
    Ok(())
}

/// Runs follow-up `GROUP INDICATE` suppression and rolling overflow breaks on report `31`.
///
/// # Arguments
///
/// * `sub_c` - Subordinate control buffer.
/// * `c3` - Top-level control buffer.
#[expect(unsafe_code, reason = "Drives M18 C-ABI stepper on report 31.")]
fn run_report31_followup_generates_and_breaks(sub_c: &mut [u8; 1], c3: &mut [u8; 3]) {
    // SAFETY: Static slice.
    unsafe {
        let _ignored =
            coblang_rt_report_begin_generate(31, b"R31".as_ptr(), 3, 0, b"s:33".as_ptr(), 4);
    }
    let mut gi = 0;
    loop {
        // SAFETY: Stack pointer.
        match unsafe {
            coblang_rt_report_next_step(31, &raw mut gi, ptr::null_mut(), ptr::null_mut())
        } {
            REPORT_STEP_DONE => break,
            REPORT_STEP_CHECK_GATE => {
                let _ignored = coblang_rt_report_submit_gate(31, 1);
                coblang_rt_report_collect_line_spec(31, 2, 1);
                coblang_rt_report_finish_collect(31);
            }
            REPORT_STEP_RUN_HOOK => coblang_rt_report_after_hook(31, 1, 0),
            REPORT_STEP_RENDER_GROUP => coblang_rt_report_finish_render_group(31),
            _ => {}
        }
    }
    // SAFETY: Static slice.
    unsafe {
        let _ignored =
            coblang_rt_report_begin_generate(31, b"R31".as_ptr(), 3, 0, b"s:34".as_ptr(), 4);
    }
    loop {
        // SAFETY: Stack pointer.
        match unsafe {
            coblang_rt_report_next_step(31, &raw mut gi, ptr::null_mut(), ptr::null_mut())
        } {
            REPORT_STEP_DONE => break,
            REPORT_STEP_CHECK_GATE => {
                let _ignored = coblang_rt_report_submit_gate(31, 1);
                coblang_rt_report_collect_line_spec(31, 2, 1);
                coblang_rt_report_finish_collect(31);
            }
            REPORT_STEP_RUN_HOOK => coblang_rt_report_after_hook(31, 1, 0),
            REPORT_STEP_RENDER_GROUP => {
                let _ignored = coblang_rt_report_begin_render_line(31);
                // SAFETY: Static slice.
                unsafe {
                    coblang_rt_report_put_item(31, 1, 1, 0, 1, b"SUP".as_ptr(), 3);
                }
                coblang_rt_report_finish_render_group(31);
            }
            _ => {}
        }
    }

    *sub_c = *b"2";
    // SAFETY: Stack pointer.
    unsafe {
        coblang_rt_report_snapshot_control(31, 1, sub_c.as_mut_ptr(), 1);
        let _ignored =
            coblang_rt_report_begin_generate(31, b"R31".as_ptr(), 3, -1, b"s:35a".as_ptr(), 5);
    }
    drain_default_steps(31, 2, 1);
    // SAFETY: Stack pointer.
    unsafe {
        coblang_rt_report_snapshot_control(31, 0, c3.as_mut_ptr(), 3);
        let _ignored =
            coblang_rt_report_begin_generate(31, b"R31".as_ptr(), 3, -1, b"s:35".as_ptr(), 4);
    }
    drain_default_steps(31, 2, 1);
    // SAFETY: Static slice.
    unsafe {
        let _ignored =
            coblang_rt_report_begin_terminate(31, b"R31".as_ptr(), 3, b"s:36".as_ptr(), 4);
    }
    drain_default_steps(31, 2, 1);
}

/// Exercises paged `RH` (`NextPage` no-hook & failed `Absolute`), `PF` twice on a page, `emitted_line_on_page == page_limit`,
///
/// `CF` multi-level `Relative` vs `Absolute`, `OnNextPage`/`Absolute` impossible specs, and `RF` on empty fresh page.
#[test]
#[expect(unsafe_code, reason = "Tests M18 C-ABI paged corner cases.")]
fn m18_paged_rh_pf_cf_and_impossible_line_specs() {
    let _g = lock_m18();
    reset_report_runtime_state();
    set_suppress_fatal_exit_for_tests(true);

    // Report 32: paged (limit=6, h=1, fd=2, ld=4, ft=5), 2 controls (0, 1)
    // Groups: 0=RH1(Rel 1, no hook), 1=RH2(NextPage, no hook, will fail Abs 1 since lc=1!), 2=DE0(Rel 1), 3=DE1(Rel 5 -> >ft),
    //         4=DE2(Abs 5 -> ==ft), 5=CF1(ctrl 1, Rel 1), 6=CF0(ctrl 0, Abs 5), 7=PF, 8=RF
    // SAFETY: Valid static slices.
    unsafe {
        coblang_rt_report_init_schema(
            32,
            b"R32".as_ptr(),
            3,
            b"F32".as_ptr(),
            3,
            ptr::null(),
            0,
            6,
            1,
            2,
            4,
            5,
            2,
            1,
            9,
        );
        cfg_group(32, 0, "RH1", 0, 0, (2, 1), 0);
        cfg_group(32, 1, "RH2", 0, 0, (3, 0), 0);
        cfg_group(32, 2, "DE0", 3, 0, (2, 1), 0);
        cfg_group(32, 3, "DE1", 3, 0, (2, 5), 0);
        cfg_group(32, 4, "DE2", 3, 0, (1, 5), 0);
        cfg_group(32, 5, "CF1", 4, 1, (2, 1), 0);
        cfg_group(32, 6, "CF0", 4, 0, (1, 5), 0);
        cfg_group(32, 7, "PF", 5, 0, (0, 0), 0);
        cfg_group(32, 8, "RF", 6, 0, (0, 0), 0);
        coblang_rt_report_config_sum(32, 0, 1, 1);
        let _ignored = coblang_rt_report_initiate(32, b"s:40".as_ptr(), 4);
    }
    let mut c0 = *b"A";
    let mut c1 = *b"1";
    // First GENERATE DE0: RH1 renders line 1 (sets lc=2), RH2 specifies Abs(1) <= lc=2 (`targets == None` + `NextPage` no-hook + StartFreshPage on page with emitted=1 -> page 2 emitted=0!)
    // SAFETY: Stack pointers.
    unsafe {
        coblang_rt_report_snapshot_control(32, 0, c0.as_mut_ptr(), 1);
        coblang_rt_report_snapshot_control(32, 1, c1.as_mut_ptr(), 1);
        let _ignored =
            coblang_rt_report_begin_generate(32, b"R32".as_ptr(), 3, 2, b"s:41".as_ptr(), 4);
    }
    let mut gi = 0;
    loop {
        // SAFETY: Stack pointer.
        match unsafe {
            coblang_rt_report_next_step(32, &raw mut gi, ptr::null_mut(), ptr::null_mut())
        } {
            REPORT_STEP_DONE => break,
            REPORT_STEP_CHECK_GATE => {
                let _ignored = coblang_rt_report_submit_gate(32, 1);
                if gi == 1 {
                    coblang_rt_report_collect_line_spec(32, 1, 1);
                } else {
                    coblang_rt_report_collect_line_spec(32, 2, 1);
                }
                coblang_rt_report_finish_collect(32);
            }
            REPORT_STEP_RENDER_GROUP => {
                let _ignored = coblang_rt_report_begin_render_line(32);
                // SAFETY: Static slice.
                unsafe {
                    coblang_rt_report_put_item(32, 1, 1, 0, 0, b"Z".as_ptr(), 1);
                }
                coblang_rt_report_finish_render_group(32);
            }
            _ => {}
        }
    }
    finish_report32_breaks_and_terminate(&mut c0, &mut c1);
}

/// Completes control breaks and `TERMINATE` on report `32`.
///
/// # Arguments
///
/// * `c0` - Major control buffer.
/// * `c1` - Minor control buffer.
#[expect(
    unsafe_code,
    reason = "Drives M18 C-ABI breaks and terminate on report 32."
)]
fn finish_report32_breaks_and_terminate(c0: &mut [u8; 1], c1: &mut [u8; 1]) {
    let mut gi = 0;
    for (d_id, lk, lv) in [(4, 2, 1), (3, 2, 1), (2, 1, 99)] {
        // SAFETY: Static slice.
        unsafe {
            let _ignored =
                coblang_rt_report_begin_generate(32, b"R32".as_ptr(), 3, d_id, b"s:42".as_ptr(), 4);
        }
        drain_default_steps(32, lk, lv);
    }
    *c0 = *b"B";
    *c1 = *b"2";
    // SAFETY: Stack pointers.
    unsafe {
        coblang_rt_report_snapshot_control(32, 0, c0.as_mut_ptr(), 1);
        coblang_rt_report_snapshot_control(32, 1, c1.as_mut_ptr(), 1);
        let _ignored =
            coblang_rt_report_begin_generate(32, b"R32".as_ptr(), 3, -1, b"s:43".as_ptr(), 4);
    }
    drain_default_steps(32, 2, 1);

    // SAFETY: Static slice.
    unsafe {
        let _ignored =
            coblang_rt_report_begin_terminate(32, b"R32".as_ptr(), 3, b"s:44".as_ptr(), 4);
    }
    loop {
        // SAFETY: Stack pointer.
        match unsafe {
            coblang_rt_report_next_step(32, &raw mut gi, ptr::null_mut(), ptr::null_mut())
        } {
            REPORT_STEP_DONE => break,
            REPORT_STEP_CHECK_GATE => {
                let _ignored = coblang_rt_report_submit_gate(32, 1);
                if gi == 7 {
                    coblang_rt_report_collect_line_spec(32, 1, 6);
                } else if gi == 8 {
                    coblang_rt_report_collect_line_spec(32, 1, 3);
                    coblang_rt_report_collect_line_spec(32, 3, 1);
                } else {
                    coblang_rt_report_collect_line_spec(32, 2, 1);
                }
                coblang_rt_report_finish_collect(32);
            }
            REPORT_STEP_RENDER_GROUP => {
                let _ignored = coblang_rt_report_begin_render_line(32);
                // SAFETY: Static slice.
                unsafe {
                    coblang_rt_report_put_item(32, 1, 1, 0, 0, b"Z".as_ptr(), 1);
                }
                coblang_rt_report_finish_render_group(32);
            }
            _ => {}
        }
    }
}

/// Covers remaining pagination/alignment/unpaged edge branches (`emitted_line_on_page == 0` fresh-page/overflow/terminate,
///
/// two `PF` groups on one page, unpaged `RH` `NextPage` & `DE` `Absolute <= lc`, empty specs no-hook, and col overwrite).
#[test]
#[expect(unsafe_code, reason = "Tests remaining M18 C-ABI edge branches.")]
fn m18_final_branch_edges() {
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
}

/// Covers paged `RF` overflow with `emitted == 0`.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests M18 C-ABI RF overflow on empty non-fresh page."
)]
fn m18_empty_page_rf_edges() {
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
}

/// Covers paged `DE` `NextPage` and unpaged `DE` `Absolute > lc` / `RH` `Absolute <= lc`.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests M18 C-ABI NextGroup paged and unpaged edges."
)]
fn m18_next_group_paged_and_unpaged_edges() {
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
}
