//! Split test slice `track10g_x91_and_getopt` for `track_10g_rt_abi_suite`.

use super::*;

/// Single-threaded worker entrypoint executing `fork()` and `std::process::exit` branches safely.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[ignore = "invoked via --ignored in isolated single-threaded subprocess"]
#[expect(
    unsafe_code,
    reason = "Executes single-threaded `fork()` and `COB_SIGNAL_REGIME` tests when `TRACK_10G_WORKER_MODE` is set."
)]
fn isolated_fork_and_exit_worker() -> coblang_common::Result<()> {
    let _serial = serial_lock();
    let Ok(mode) = std::env::var("TRACK_10G_WORKER_MODE") else {
        return core::hint::black_box(Ok(()));
    };
    match mode.as_str() {
        "posix_fork" => {
            let pid = posix_fork_flushed();
            #[cfg(unix)]
            {
                if pid == 0 {
                    std::process::exit(17);
                }
                assert_eq!(posix_waitpid_status(pid), 17);
            }
            #[cfg(windows)]
            {
                assert_eq!(pid, -1);
                assert_eq!(posix_waitpid_status(1234), -1);
            }
        }
        "cbl_fork" => {
            // SAFETY: Zero-argument `CBL_GC_FORK` dispatch in single-threaded worker.
            let pid = unsafe { try_dispatch_builtin_with_meta("CBL_GC_FORK", &[], &[], &[]) }
                .unwrap_or(-1);
            #[cfg(unix)]
            {
                if pid == 0 {
                    std::process::exit(23);
                }
                let pid_bytes = pid.to_ne_bytes();
                // SAFETY: Validated 4-byte `pid_bytes`.
                let rc_wait = unsafe { CBL_GC_WAITPID(pid_bytes.as_ptr()) };
                assert_eq!(rc_wait, 23);
            }
            #[cfg(windows)]
            {
                assert_eq!(pid, -1);
                let pid_bytes = 1234_i32.to_ne_bytes();
                // SAFETY: Validated 4-byte `pid_bytes`.
                let rc_wait = unsafe { CBL_GC_WAITPID(pid_bytes.as_ptr()) };
                assert_eq!(rc_wait, -1);
            }
        }
        "sig_regime" => {
            // SAFETY: Single-threaded worker process.
            unsafe {
                std::env::set_var("COB_SIGNAL_REGIME", "0");
            }
            with_c_abi_state(|st| {
                st.stop_run_exit_enabled = false;
            });
            // SAFETY: Ignores `SIGSEGV` (`11`) while exercising `raise(11)`.
            unsafe {
                let _ignored = signal(11, 1);
                let rc = coblang_rt_check_based(
                    core::ptr::null(),
                    b"t.cob:4".as_ptr(),
                    7,
                    b"R".as_ptr(),
                    1,
                    b"I".as_ptr(),
                    1,
                );
                assert_eq!(rc, 1);
            }
        }
        "ext_fatal" => {
            let init = *b"12345678";
            // SAFETY: Valid 8-byte external creation followed by fatal larger request.
            unsafe {
                let _ignored =
                    coblang_rt_resolve_external(b"M11_EXT_SZ\t".as_ptr(), 11, 8, init.as_ptr(), 8);
            }
            with_c_abi_state(|st| {
                st.stop_run_exit_enabled = true;
                st.set_c_host_active();
            });
            // SAFETY: Exits worker with status `1` on external size mismatch.
            unsafe {
                let _ignored = coblang_rt_resolve_external(
                    b"M11_EXT_SZ".as_ptr(),
                    10,
                    16,
                    core::ptr::null(),
                    0,
                );
            }
        }
        _ => {}
    }
    core::hint::black_box(Ok(()))
}

/// Runs all Track 10G `coblang-rt-abi` builtin, POSIX, `CobFieldAttr`, and `m11_abi` scenarios sequentially.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn track_10g_rt_abi_all_scenarios() -> coblang_common::Result<()> {
    hosted_globals_and_fork_waitpid_branches();
    cob_field_attr_defaults_and_real_binary_branches();
    check_based_x91_status_offset_branches();
    check_based_signal_regime_child_branch();
    resolve_entry_and_external_size_mismatch_branches();
    hosted_and_sized_integer_codec_coverage();
    invoke_scalar_and_fork_waitpid_coverage();
    getopt_short_and_long_coverage();
    exit_error_proc_and_x91_coverage();
    additional_10g_dispatch_sleep_and_hosted_branches();
    additional_10g_meta_dispatch_and_proc_branches();
    additional_10g_getopt_branches();
    additional_10g_live_x91_branches();
    remaining_10g_builtins_edge_and_getopt_branches();
    remaining_10g_x91_reopen_and_instab_branches();
    core::hint::black_box(Ok(()))
}
