//! Split test slice `lifecycle_call_and_chaining` for `track_10g_lifecycle_suite`.

use super::*;

/// Worker test executed inside isolated single-threaded child processes.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[ignore = "invoked via --ignored in isolated single-threaded subprocess"]
#[expect(
    unsafe_code,
    reason = "Executes single-threaded exit, signal, and `setjmp`/`longjmp` tests."
)]
fn lifecycle_isolated_worker() -> coblang_common::Result<()> {
    let _serial = serial_lock();
    let Ok(mode) = std::env::var("TRACK_10G_LIFECYCLE_WORKER") else {
        return core::hint::black_box(Ok(()));
    };
    match mode.as_str() {
        "argv_redir" => with_c_abi_state(|st| {
            st.apply_argv_stderr_redirection_if_present();
            st.restore_redirected_stdio();
        }),
        "check_ver_exit" => {
            with_c_abi_state(|st| st.stop_run_exit_enabled = true);
            // SAFETY: Valid C strings; exits with code 1.
            unsafe {
                let _ignored = cob_check_version(c"badprog.cob".as_ptr(), c"3.1.2".as_ptr(), 0);
            }
        }
        "sigpipe_exit" | "sigsegv_exit" => {
            with_c_abi_state(|st| {
                st.stop_run_exit_enabled = true;
                st.reset();
            });
            if mode == "sigpipe_exit" {
                record_signal_stmt_location("sig.cob:7");
                cob_sig_handler(13);
            } else {
                cob_sig_handler(11);
            }
        }
        "stop_run_exit" => {
            with_c_abi_state(|st| st.stop_run_exit_enabled = true);
            cob_stop_run(19);
        }
        "c_entry_uninit_exit" => run_c_entry_uninit_exit_worker(),
        "c_host_unres_exit" => {
            // SAFETY: Valid null argv init; exits with code 1 on missing module.
            unsafe {
                cob_init_c_abi(0, core::ptr::null());
                let _ignored = cob_call_c_host(c"NO_SUCH_MOD_10G".as_ptr(), 0, core::ptr::null());
            }
        }
        "copy_cli_chaining_exit" => {
            with_c_abi_state(|st| {
                st.stop_run_exit_enabled = true;
                st.set_c_host_active();
            });
            coblang_rt::coblang_rt_enter_call();
            // SAFETY: Exits with status 1 because `call_depth > 0`.
            unsafe {
                let _ignored = coblang_rt_copy_cli_arg(1, core::ptr::null_mut(), 0);
            }
        }
        "cancel_active_exit" => {
            with_c_abi_state(|st| {
                st.stop_run_exit_enabled = true;
                st.set_c_host_active();
            });
            register_in_binary_module("ACT_CANCEL_10G", ResolvedEntrySymbol::from_fn(target_ret77));
            // SAFETY: Push active frame then cancel active module -> exits with status 1.
            unsafe {
                let _ignored = coblang_rt_push_call_frame(
                    c"CALLER".as_ptr(),
                    c"ACT_CANCEL_10G".as_ptr(),
                    0,
                    core::ptr::null(),
                );
                coblang_rt_cancel_by_slice(b"ACT_CANCEL_10G".as_ptr(), 14);
            }
        }
        "unres_invoke_exit" | "chaining_invoke_exit" => {
            with_c_abi_state(|st| {
                st.stop_run_exit_enabled = true;
                st.set_c_host_active();
            });
            let (name, len) = if mode == "unres_invoke_exit" {
                (b"MISSING_10G".as_ptr(), 11)
            } else {
                register_in_binary_module(
                    "CHAIN_EXIT_10G",
                    ResolvedEntrySymbol::from_fn(target_ret77)
                        .with_program_flags(coblang_dynload::EntryProgramFlags::CHAINING),
                );
                (b"CHAIN_EXIT_10G".as_ptr(), 14)
            };
            // SAFETY: Valid caller C string and target byte slice; exits with status 1.
            unsafe {
                let _ignored = coblang_rt_call_invoke(
                    c"MAIN\tt.cob:3".as_ptr(),
                    name,
                    len,
                    0,
                    0,
                    core::ptr::null(),
                    core::ptr::null_mut(),
                );
            }
        }
        "longjmp_checks" => run_longjmp_checks_worker(),
        _ => {}
    }
    core::hint::black_box(Ok(()))
}

/// Runs all Track 10G `cob_lifecycle_abi` scenario groups sequentially on a single thread.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn track_10g_lifecycle_all_scenarios() -> coblang_common::Result<()> {
    lifecycle_init_tidy_stdio_signals_and_env_coverage();
    lifecycle_module_frames_calls_and_special_selectors_coverage();
    lifecycle_call_invoke_cancel_chaining_and_bridge_coverage();
    lifecycle_param_field_accessors_symbols_watch_and_gpi_coverage();
    lifecycle_remaining_edge_branches_coverage();
    verify_c_entry_init_cancel_policy_and_prof_tidy();
    verify_phase_g7_threads_libcob_surface_and_posix_tz();
    verify_inspect_stdout_io_error_branches();
    #[cfg(windows)]
    verify_win32_fiber_exception_check_coverage();
    core::hint::black_box(Ok(()))
}
