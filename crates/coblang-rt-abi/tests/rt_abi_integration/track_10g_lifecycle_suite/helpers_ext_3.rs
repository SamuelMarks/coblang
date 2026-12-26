//! Shared test helper functions `helpers_ext_3` for `track_10g_lifecycle_suite`.

use super::*;

/// Exercises `DynamicModuleRegistry::cancel_module_with_policy`, `COB_PHYSICAL_CANCEL`, and directory `CALL` cache clearing.
///
/// # Arguments
///
/// * `dir` - Temporary scratch root directory.
/// * `sub_dir` - Nested module subdirectory (`dir/sub`).
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Tests C-ABI `coblang_rt_call_invoke` and `cob_cancel` with directory DSOs."
)]
pub(super) fn verify_cancel_policy_and_dir_call(dir: &std::path::Path, sub_dir: &std::path::Path) {
    use coblang_dynload::{CancelOutcome, DynamicModuleRegistry};

    let c1 = dir.join("subpol.c");
    let so1 = sub_dir.join(if cfg!(windows) {
        "subpol.dll"
    } else {
        "subpol.so"
    });
    let _ignored = fs::write(
        &c1,
        "#ifdef _WIN32\n#define T_EXP __declspec(dllexport)\n#else\n#define T_EXP\n#endif\n\
         T_EXP int __coblang_prog_SUBPOL(void) { return 42; }\n\
         T_EXP void __coblang_cancel_SUBPOL(void) {}\n",
    );
    let _ignored = compile_test_c_shared(&c1, &so1);

    let c2 = dir.join("conly.c");
    let so2 = sub_dir.join(if cfg!(windows) {
        "conly.dll"
    } else {
        "conly.so"
    });
    let _ignored = fs::write(
        &c2,
        "#ifdef _WIN32\n__declspec(dllexport)\n#endif\nint conly(void) { return 7; }\n",
    );
    let _ignored = compile_test_c_shared(&c2, &so2);

    let mut reg = DynamicModuleRegistry::new();
    assert_eq!(
        reg.cancel_module_with_policy("  ", false),
        CancelOutcome::NotActive
    );
    reg.register_entry_owner("ALT_POL", "OWNER_POL");
    assert_eq!(
        reg.cancel_module_with_policy("ALT_POL", false),
        CancelOutcome::NotActive
    );
    reg.register_in_binary("INBIN_POL", ResolvedEntrySymbol::from_fn(target_ret77));
    assert_eq!(
        reg.cancel_module_with_policy("INBIN_POL", false),
        CancelOutcome::ResetInBinary
    );

    let sub_pol_rel = sub_dir.join("subpol").to_string_lossy().into_owned();
    let conly_rel = sub_dir.join("conly").to_string_lossy().into_owned();
    let _ignored = reg.resolve_module(&sub_pol_rel, None);
    let _ignored = reg.resolve_module(&conly_rel, None);
    assert_eq!(
        reg.cancel_module_with_policy("NO_SUCH_POL", false),
        CancelOutcome::NotActive
    );
    assert_eq!(
        reg.cancel_module_with_policy("SUBPOL", false),
        CancelOutcome::ResetInBinary
    );
    assert_eq!(
        reg.cancel_module_with_policy(&conly_rel, false),
        CancelOutcome::ResetInBinary
    );
    assert_eq!(
        reg.cancel_module_with_policy("SUBPOL", true),
        CancelOutcome::UnloadedDynamic
    );
    assert_eq!(
        reg.cancel_module_with_policy(&conly_rel, true),
        CancelOutcome::UnloadedDynamic
    );

    // Exercise `unresolved_cache.clear()` on path-qualified `CALL` and `COB_PHYSICAL_CANCEL` (`N` vs `Y`).
    let mut rc_out = 0_i32;
    let sub_pol_len_i64 = i64::try_from(sub_pol_rel.len()).unwrap_or(0);
    // SAFETY: Valid caller C string, target byte slices, and `rc_out` stack pointer.
    unsafe {
        let _ignored = coblang_rt_call_invoke(
            c"M\tp.cob:1".as_ptr(),
            b"SUBPOL".as_ptr(),
            6,
            1,
            0,
            core::ptr::null(),
            &raw mut rc_out,
        );
        let _ignored = coblang_rt_call_invoke(
            c"M\tp.cob:2".as_ptr(),
            sub_pol_rel.as_ptr(),
            sub_pol_len_i64,
            1,
            0,
            core::ptr::null(),
            &raw mut rc_out,
        );
        set_rt_env_10g("COB_PHYSICAL_CANCEL", "N");
        cob_cancel(c"SUBPOL".as_ptr());
        set_rt_env_10g("COB_PHYSICAL_CANCEL", "Y");
        cob_cancel(c"SUBPOL".as_ptr());
        set_rt_env_10g("COB_PHYSICAL_CANCEL", "");
        coblang_rt::cob_tidy();
    }
}

/// Exercises `m13_abi::flush_prof_on_run_unit_exit` and `0x104` deferred flushing while `is_run_unit_initialized()`.
///
/// # Arguments
///
/// * `dir` - Temporary scratch directory for CSV output files.
#[expect(
    unsafe_code,
    reason = "Calls `cob_init` and `coblang_rt_m13_debug_prepare` with valid stack slices."
)]
pub(super) fn verify_prof_flush_on_run_unit_exit(dir: &std::path::Path) {
    use coblang_rt_core::exceptions::{ProfileFrameSpec, ProfileNodeKind, RuntimeProfiler};

    let csv1 = dir.join("tidy1.csv").to_string_lossy().into_owned();
    let csv2 = dir.join("tidy2.csv").to_string_lossy().into_owned();
    let csv3 = dir.join("tidy3.csv").to_string_lossy().into_owned();

    // SAFETY: Null `argv` and stack byte slices satisfy `cob_init` and `coblang_rt_m13_debug_prepare`.
    unsafe {
        // Case A: empty `prof_default_stem` and `prof_default_src`.
        coblang_rt::cob_init(0, core::ptr::null());
        set_rt_env_10g("COB_PROF_ENABLE", "1");
        set_rt_env_10g("COB_PROF_FILE", &csv1);
        with_global_runtime(|rt| {
            let p = rt.exceptions_mut().profiler_mut();
            *p = RuntimeProfiler::new();
            let fid = p.register_full_frame(ProfileFrameSpec {
                module_id: "M",
                section_name: "",
                paragraph_name: "",
                entry_name: "",
                source_file: "m.cob",
                line: 1,
                kind: ProfileNodeKind::Module,
            });
            let _ignored = p.enter_frame_tick(fid, "m.cob", 1);
        });
        coblang_rt::cob_tidy();

        // Case B: non-empty `prof_default_stem` + empty `prof_default_src` (`"MSTEM\t"`), plus `0x104` while initialized.
        coblang_rt::cob_init(0, core::ptr::null());
        set_rt_env_10g("COB_PROF_ENABLE", "1");
        set_rt_env_10g("COB_PROF_FILE", &csv2);
        let _ignored = coblang_rt::coblang_rt_m13_debug_prepare(
            core::ptr::null_mut(),
            0,
            1,
            b"MSTEM\t".as_ptr(),
            6,
            0x103,
            1,
            0,
            0,
            b"\t\t".as_ptr(),
            2,
        );
        let _ignored = coblang_rt::coblang_rt_m13_debug_prepare(
            core::ptr::null_mut(),
            0,
            2,
            b"MSTEM\t".as_ptr(),
            6,
            0x104,
            1,
            0,
            1,
            b"\t\t".as_ptr(),
            2,
        );
        coblang_rt::cob_tidy();

        // Case C: non-empty `prof_default_stem` and non-empty `prof_default_src`.
        coblang_rt::cob_init(0, core::ptr::null());
        set_rt_env_10g("COB_PROF_ENABLE", "1");
        set_rt_env_10g("COB_PROF_FILE", &csv3);
        let _ignored = coblang_rt::coblang_rt_m13_debug_prepare(
            core::ptr::null_mut(),
            0,
            1,
            b"MSTEM\tmsrc.cob".as_ptr(),
            14,
            0x103,
            1,
            0,
            0,
            b"\t\t".as_ptr(),
            2,
        );
        let _ignored = coblang_rt::coblang_rt_prepare_stop_run(0);
        coblang_rt::cob_tidy();
    }
}

#[cfg(windows)]
/// Exercises `cob_call_with_exception_check_win32` across normal return, missing module, `STOP RUN`,
/// direct `cob_sig_handler`, UCRT `raise(SIGSEGV)` FLS propagation (`0226` & `0227`), and nested fiber calls.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[expect(
    unsafe_code,
    reason = "Exercises `cob_call_with_exception_check_win32` and UCRT `signal` FFI on Windows."
)]
pub(super) fn verify_win32_fiber_exception_check_coverage() {
    let _serial = serial_lock();
    with_c_abi_state(CAbiRuntimeState::reset);
    register_in_binary_module(
        "WIN_FIBER_OK_10G",
        ResolvedEntrySymbol::from_fn(target_ret77),
    );
    register_in_binary_module(
        "WIN_FIBER_STOP_10G",
        ResolvedEntrySymbol::from_fn(win32_fiber_stop_run_callee),
    );
    register_in_binary_module(
        "WIN_FIBER_SIG_10G",
        ResolvedEntrySymbol::from_fn(win32_fiber_sigsegv_callee),
    );
    register_in_binary_module(
        "WIN_FIBER_RAISE_SIG_10G",
        ResolvedEntrySymbol::from_fn(win32_fiber_raise_sigsegv_callee),
    );
    register_in_binary_module(
        "WIN_FIBER_NESTED_10G",
        ResolvedEntrySymbol::from_fn(win32_fiber_nested_callee),
    );
    // SAFETY: NUL-terminated C literals, valid `extern "C"` signal handlers, and null 0-arg vectors.
    unsafe {
        assert_eq!(
            coblang_rt::cob_call_with_exception_check_win32(
                c"WIN_FIBER_OK_10G".as_ptr(),
                0,
                core::ptr::null(),
            ),
            0
        );
        assert_eq!(
            coblang_rt::cob_call_with_exception_check_win32(
                c"WIN_FIBER_NESTED_10G".as_ptr(),
                0,
                core::ptr::null(),
            ),
            0
        );
        assert_eq!(
            coblang_rt::cob_call_with_exception_check_win32(
                c"WIN_FIBER_MISSING_10G".as_ptr(),
                0,
                core::ptr::null(),
            ),
            -1
        );
        assert_eq!(
            coblang_rt::cob_call_with_exception_check_win32(
                c"WIN_FIBER_STOP_10G".as_ptr(),
                0,
                core::ptr::null(),
            ),
            1
        );
        assert_eq!(
            coblang_rt::cob_call_with_exception_check_win32(
                c"WIN_FIBER_SIG_10G".as_ptr(),
                0,
                core::ptr::null(),
            ),
            -3
        );

        // Verify UCRT FLS `SIGSEGV` propagation for runtime handler (`0226`) and C-host custom handler (`0227`).
        let prev_sig = signal(11, cob_sig_handler as *const () as usize);
        assert_eq!(
            coblang_rt::cob_call_with_exception_check_win32(
                c"WIN_FIBER_RAISE_SIG_10G".as_ptr(),
                0,
                core::ptr::null(),
            ),
            -3
        );
        WIN32_CUSTOM_SIG_HIT.store(false, Ordering::SeqCst);
        let _ignored = signal(11, win32_custom_sigsegv_wrapper as *const () as usize);
        assert_eq!(
            coblang_rt::cob_call_with_exception_check_win32(
                c"WIN_FIBER_RAISE_SIG_10G".as_ptr(),
                0,
                core::ptr::null(),
            ),
            -3
        );
        assert!(WIN32_CUSTOM_SIG_HIT.load(Ordering::SeqCst));
        let _ignored = signal(11, prev_sig);
    }
}

/// Exercises Phase G7 multi-threaded `CAbiThreadState`, expanded `<libcob.h>` C-ABI symbols
///
/// (`cob_get_llint`, `cob_set_llint`, `cob_call_field`, `cob_cancel_field`, `cob_get_switch`,
/// `cob_set_switch`), `thunk_builtin_cob_getenv`, `HostStdoutWriter`/`HostStderrWriter`, and
/// `parse_posix_tz_spec`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises exported `<libcob.h>` C-ABI functions with stack `CobField` descriptors."
)]
pub(super) fn verify_phase_g7_threads_libcob_surface_and_posix_tz() {
    use coblang_rt::cob_builtins_abi::thunk_builtin_cob_getenv;
    use coblang_rt::cob_gcobol_posix_abi::parse_posix_tz_spec;
    use coblang_rt::cob_lifecycle_abi::{HostStderrWriter, HostStdoutWriter};
    use coblang_rt::{
        cob_call_field, cob_cancel_field, cob_get_llint, cob_get_switch, cob_set_llint,
        cob_set_switch,
    };
    use std::io::Write as _;

    let _serial = serial_lock();

    assert_eq!(
        parse_posix_tz_spec(""),
        (String::from("UTC"), String::from("UTC"), 0, 0)
    );
    assert_eq!(
        parse_posix_tz_spec(":+5"),
        (String::from("UTC"), String::from("UTC"), 0, 0)
    );
    assert_eq!(
        parse_posix_tz_spec("EST5EDT"),
        (String::from("EST"), String::from("EDT"), 18_000, 1)
    );
    assert_eq!(
        parse_posix_tz_spec("CET-1:30:15"),
        (String::from("CET"), String::from("CET"), -5_415, 0)
    );
    assert_eq!(
        parse_posix_tz_spec("<+05>+5<+06>"),
        (String::from("+05"), String::from("+06"), 18_000, 1)
    );
    assert_eq!(
        parse_posix_tz_spec("<UTC"),
        (String::from("UTC"), String::from("UTC"), 0, 0)
    );

    let _ignored = (HostStdoutWriter.write(b""), HostStdoutWriter.flush());
    let _ignored = (HostStderrWriter.write(b""), HostStderrWriter.flush());

    let env_name_word = c"PATH".as_ptr() as usize as u64;
    // SAFETY: Null pointer tests empty-frame guard; `env_name_word` holds a live NUL-terminated C string pointer.
    unsafe {
        assert_eq!(thunk_builtin_cob_getenv(0, core::ptr::null()), 0);
        let _ignored = thunk_builtin_cob_getenv(1, &raw const env_name_word);
    }

    cob_set_switch(-1, 1);
    assert_eq!(cob_get_switch(-1), 0);
    cob_set_switch(3, 1);
    assert_eq!(cob_get_switch(3), 1);
    cob_set_switch(3, 0);
    assert_eq!(cob_get_switch(3), 0);

    let num_attr = CobFieldAttr {
        field_type: COB_TYPE_NUMERIC_DISPLAY,
        digits: 12,
        scale: 0,
        flags: COB_FLAG_HAVE_SIGN,
        pic_ptr: core::ptr::null(),
    };
    let mut num_buf = [b'0'; 12];
    let mut num_fld = CobField {
        size: num_buf.len(),
        data: num_buf.as_mut_ptr(),
        attr: &raw const num_attr,
    };
    let alnum_attr = CobFieldAttr::default_alphanumeric();
    let mut alpha_buf = [b' '; 16];
    let mut alpha_fld = CobField {
        size: alpha_buf.len(),
        data: alpha_buf.as_mut_ptr(),
        attr: &raw const alnum_attr,
    };

    // SAFETY: Stack `CobField`s and null guards exercised cleanly.
    unsafe {
        assert_eq!(cob_get_llint(core::ptr::null()), 0);
        cob_set_llint(core::ptr::null_mut(), 42);
        cob_set_llint(&raw mut num_fld, 987_654_321_012);
        assert_eq!(cob_get_llint(&raw const num_fld), 987_654_321_012);
        cob_set_llint(&raw mut alpha_fld, 12345);
        assert!(alpha_buf.starts_with(b"12345"));

        assert_eq!(
            cob_call_field(core::ptr::null(), core::ptr::null(), 0, core::ptr::null()),
            -1
        );
        cob_cancel_field(core::ptr::null());

        let mut mod_bytes = *b"C$NARG  ";
        let mod_fld = CobField {
            size: mod_bytes.len(),
            data: mod_bytes.as_mut_ptr(),
            attr: &raw const alnum_attr,
        };
        let mut narg_out = 0_i32;
        let mut arg_p = (&raw mut narg_out).cast::<c_void>();
        assert_eq!(
            cob_call_field(&raw const mod_fld, core::ptr::null(), 1, &raw mut arg_p),
            0
        );
        cob_cancel_field(&raw const mod_fld);

        cob_init_c_abi(0, core::ptr::null());
    }

    let worker = std::thread::spawn(|| {
        // Foreign thread spawned outside `cob_init` exercises lazy `CAbiThreadState` auto-init.
        assert!(!cob_current_module_ptr().is_null());
        assert_eq!(cob_get_switch(3), 0);
    });
    assert!(worker.join().is_ok());
}

/// Exercises all broken-pipe and `COB_SIGNAL_REGIME` branches of [`coblang_rt::cob_lifecycle_abi::inspect_stdout_io_error`].
#[expect(
    unsafe_code,
    reason = "Temporarily toggles `COB_SIGNAL_REGIME` on the single-threaded lifecycle test runner."
)]
pub(super) fn verify_inspect_stdout_io_error_branches() {
    use coblang_rt::cob_lifecycle_abi::inspect_stdout_io_error;

    let _serial = serial_lock();

    with_c_abi_state(|st| {
        st.stop_run_exit_enabled = false;
        st.reset();
    });
    inspect_stdout_io_error(None);
    inspect_stdout_io_error(Some(&std::io::Error::other("non-pipe")));
    inspect_stdout_io_error(Some(&std::io::Error::from(std::io::ErrorKind::BrokenPipe)));
    inspect_stdout_io_error(Some(&std::io::Error::from_raw_os_error(109)));
    // SAFETY: Serialized on the single-threaded `track_10g_lifecycle_all_scenarios` test runner.
    unsafe {
        std::env::set_var("COB_SIGNAL_REGIME", "2");
    }
    inspect_stdout_io_error(Some(&std::io::Error::from_raw_os_error(109)));
    // SAFETY: Serialized on the single-threaded `track_10g_lifecycle_all_scenarios` test runner.
    unsafe {
        std::env::remove_var("COB_SIGNAL_REGIME");
    }
}
