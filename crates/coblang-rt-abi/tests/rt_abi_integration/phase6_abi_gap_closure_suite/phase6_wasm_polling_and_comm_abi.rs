//! Split test slice `phase6_wasm_polling_and_comm_abi` for `phase6_abi_gap_closure_suite`.

use super::*;

/// Exercises OO `FACTORY-OBJECT` (with and without `RETURNING`), `recv_kind == -1` handle checks, and diamond inheritance.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_m20_oo_*` C-ABI class registration and dispatch entrypoints."
)]
fn xml_json_oo_factory_object_and_diamond_typecheck_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    // SAFETY: All class/method slices and 8-byte `RETURNING` buffers are valid stack allocations.
    unsafe {
        let p_a = b"UNREG_IFACE";
        let p_child = b"PARENT_A\0UNREG_IFACE";
        coblang_rt_m20_oo_reg_class(b"PARENT_A".as_ptr(), 8, p_a.as_ptr(), 11, ptr::null(), 0);
        coblang_rt_m20_oo_reg_class(
            b"DIAMOND_CHILD".as_ptr(),
            13,
            p_child.as_ptr(),
            20,
            ptr::null(),
            0,
        );

        let mut fac_bytes = [0_u8; 8];
        coblang_rt_m20_oo_begin_invoke(fac_bytes.as_mut_ptr(), 8);
        assert_eq!(
            coblang_rt_m20_oo_invoke(
                0,
                0,
                b"DIAMOND_CHILD".as_ptr(),
                13,
                b"FACTORY-OBJECT".as_ptr(),
                14
            ),
            0
        );
        let fac_h = i64::from_le_bytes(fac_bytes);
        assert_ne!(fac_h, 0);

        coblang_rt_m20_oo_begin_invoke(ptr::null_mut(), 0);
        assert_eq!(
            coblang_rt_m20_oo_invoke(
                0,
                0,
                b"DIAMOND_CHILD".as_ptr(),
                13,
                b"FACTORY-OBJECT".as_ptr(),
                14
            ),
            0
        );

        let mut inst_bytes = [0_u8; 8];
        coblang_rt_m20_oo_begin_invoke(inst_bytes.as_mut_ptr(), 8);
        assert_eq!(
            coblang_rt_m20_oo_invoke(0, 0, b"DIAMOND_CHILD".as_ptr(), 13, b"NEW".as_ptr(), 3),
            0
        );
        let inst_h = i64::from_le_bytes(inst_bytes);
        assert_eq!(
            coblang_rt_m20_oo_invoke(-1, inst_h, b"UNREG_IFACE".as_ptr(), 11, b"".as_ptr(), 0),
            1
        );
        assert_eq!(
            coblang_rt_m20_oo_invoke(-1, inst_h, b"UNRELATED_CLS".as_ptr(), 13, b"".as_ptr(), 0),
            0
        );
    }
    reset_m20_state();
    core::hint::black_box(Ok(()))
}

/// Exercises `coblang_rt_dyntbl_control` across `op 0`, `op 1`, and `op 5` null guards, OOM cap, and bound exceptions.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_dyntbl_control` null guards and valid stack slots."
)]
fn m11_dyntbl_control_all_ops_and_bounds_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    let mut h_slot: *mut u8 = ptr::null_mut();
    let mut cap_slot = [0_u8; 8];
    // SAFETY: Intentional null-guard calls pass null handle or null capacity pointers.
    unsafe {
        assert!(
            coblang_rt_dyntbl_control(
                0,
                ptr::null_mut(),
                cap_slot.as_mut_ptr(),
                0,
                0,
                ptr::null(),
                0
            )
            .is_null()
        );
        assert!(
            coblang_rt_dyntbl_control(0, &raw mut h_slot, ptr::null_mut(), 0, 0, ptr::null(), 0)
                .is_null()
        );
    }

    let op_init4 = 4_i64 << 8;
    assert!(dyntbl_call(op_init4, &mut h_slot, &mut cap_slot, 0, 0, None).is_null());

    let p2 = dyntbl_call(op_init4, &mut h_slot, &mut cap_slot, 0, 2, None);
    assert!(!p2.is_null());
    let huge_elem_set = (((1_i64 << 40) + 32) << 8) | 3;
    assert_eq!(
        dyntbl_call(huge_elem_set, &mut h_slot, &mut cap_slot, 1, 1, None),
        p2
    );

    let op_read4 = (4_i64 << 8) | 1;
    assert!(!dyntbl_call(op_read4, &mut h_slot, &mut cap_slot, 0, 2, None).is_null());
    assert!(!dyntbl_call(op_read4, &mut h_slot, &mut cap_slot, 9, 2, None).is_null());

    let op_free4 = (4_i64 << 8) | 5;
    assert!(dyntbl_call(op_free4, &mut h_slot, &mut cap_slot, 0, 0, None).is_null());
    cap_slot.copy_from_slice(&2_i64.to_ne_bytes());
    assert!(!dyntbl_call(op_read4, &mut h_slot, &mut cap_slot, 1, 0, None).is_null());
    cap_slot.copy_from_slice(&0_i64.to_ne_bytes());
    // Also exercise empty-queue `op 1` (`KEEPING`) second receive after `cobol2023_mcs_conversation_keeping_and_ending_coverage`:
    cob_tidy();
    core::hint::black_box(Ok(()))
}

/// Exercises `coblang_rt_dyntbl_control` `op 2` (`write`), `op 3` (`SET`), and `op 6` (`whole-table`) resize and bound errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m11_dyntbl_control_write_set_and_whole_ops_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    let mut h_slot: *mut u8 = ptr::null_mut();
    let mut cap_slot = [0_u8; 8];
    let op_init4 = 4_i64 << 8;
    let op_write4 = (4_i64 << 8) | 2;
    let bounds_1_to_3 = (3_i64 << 32) | 1;
    let _ignored = dyntbl_call(
        op_init4,
        &mut h_slot,
        &mut cap_slot,
        0,
        bounds_1_to_3,
        Some(b"XXXX"),
    );
    assert!(
        !dyntbl_call(
            op_write4,
            &mut h_slot,
            &mut cap_slot,
            0,
            bounds_1_to_3,
            None
        )
        .is_null()
    );
    assert!(!dyntbl_call(op_write4, &mut h_slot, &mut cap_slot, 1, 1, None).is_null());
    assert!(
        !dyntbl_call(
            op_write4,
            &mut h_slot,
            &mut cap_slot,
            5,
            bounds_1_to_3,
            None
        )
        .is_null()
    );

    let op_set4 = (4_i64 << 8) | 3;
    let bounds_2_to_4 = (4_i64 << 32) | 2;
    assert!(!dyntbl_call(op_set4, &mut h_slot, &mut cap_slot, 3, 2, None).is_null());
    assert!(!dyntbl_call(op_set4, &mut h_slot, &mut cap_slot, 1, bounds_2_to_4, None).is_null());
    assert!(!dyntbl_call(op_set4, &mut h_slot, &mut cap_slot, 8, bounds_2_to_4, None).is_null());

    let op_whole4 = (4_i64 << 8) | 6;
    assert!(!dyntbl_call(op_whole4, &mut h_slot, &mut cap_slot, 0, 0, None).is_null());
    assert!(
        !dyntbl_call(
            op_whole4,
            &mut h_slot,
            &mut cap_slot,
            8,
            bounds_1_to_3,
            Some(b"ZZZZ")
        )
        .is_null()
    );
    assert!(
        !dyntbl_call(
            op_whole4,
            &mut h_slot,
            &mut cap_slot,
            24,
            bounds_1_to_3,
            Some(b"ZZZZ")
        )
        .is_null()
    );
    cob_tidy();
    core::hint::black_box(Ok(()))
}

/// Mock environment callback returning `"2"` for `COBLANG_WASM_FORK_TARGET_SEQ`.
///
/// # Arguments
///
/// * `key` - Environment variable name queried by the runtime.
fn mock_fork_target_seq_two(key: &str) -> Option<String> {
    (key == "COBLANG_WASM_FORK_TARGET_SEQ").then(|| String::from("2"))
}

/// Exercises `retry_transient_rpc_io`, `try_native_replay_fork_with`, and `try_native_replay_waitpid`.
///
/// # Panics
///
/// Panics if any retry or native fork-replay assertion fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn rpc_retry_and_native_fork_replay_helpers_coverage() -> Result<()> {
    use coblang_rt::wasm_host_abi::{
        init_wasm_fork_replay_from_env, reap_unwaited_native_fork_children, retry_transient_rpc_io,
        try_native_replay_fork_with, try_native_replay_waitpid,
    };
    use std::io;

    let _g = lock_phase6_suite();
    let mut unit_attempts = 0_u32;
    assert!(
        retry_transient_rpc_io(2, 0, &mut || {
            unit_attempts += 1;
            if unit_attempts < 2 {
                Err(io::Error::other("transient_unit"))
            } else {
                Ok(())
            }
        })
        .is_ok()
    );
    assert!(
        retry_transient_rpc_io::<()>(1, 0, &mut || Err(io::Error::other("perm_unit"))).is_err()
    );

    let mut str_attempts = 0_u32;
    assert_eq!(
        retry_transient_rpc_io(2, 0, &mut || {
            str_attempts += 1;
            if str_attempts < 2 {
                Err(io::Error::other("transient_str"))
            } else {
                Ok(String::from("ok"))
            }
        })
        .ok(),
        Some(String::from("ok"))
    );
    assert!(
        retry_transient_rpc_io::<String>(1, 0, &mut || Err(io::Error::other("perm_str"))).is_err()
    );

    assert_eq!(try_native_replay_fork_with(false, None), None);
    assert_eq!(try_native_replay_fork_with(true, None), None);
    assert_eq!(
        try_native_replay_fork_with(true, Some(Path::new("/nonexistent_coblang_fork_exe"))),
        None
    );
    assert_eq!(try_native_replay_waitpid(999_999), None);
    reap_unwaited_native_fork_children();

    register_host_env_lookup(Some(mock_fork_target_seq_two));
    init_wasm_fork_replay_from_env();
    assert_eq!(try_native_replay_fork_with(true, None), None);
    assert_eq!(try_native_replay_fork_with(true, None), Some(0));
    register_host_env_lookup(None);
    init_wasm_fork_replay_from_env();
    core::hint::black_box(Ok(()))
}

/// Exercises `m12_abi` module-path fallbacks, invalid `COB_CURRENT_DATE`, and numeric intrinsic `i64_at` / domain error regions.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m12_abi_module_path_and_numeric_overflow_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    assert_eq!(resolve_module_path_from_arg0_with_cwd(None, None), None);
    assert_eq!(resolve_module_path_from_arg0_with_cwd(Some(""), None), None);
    let host_abs_mod = std::env::temp_dir().join("coblang_abs_mod_test");
    let host_abs_str = host_abs_mod.to_string_lossy().into_owned();
    assert_eq!(
        resolve_module_path_from_arg0_with_cwd(Some(&host_abs_str), None),
        Some(host_abs_mod)
    );
    assert!(resolve_module_path_from_arg0_with_cwd(Some("/abs/mod"), None).is_some());
    assert_eq!(
        resolve_module_path_from_arg0_with_cwd(Some("rel/mod"), None),
        Some(PathBuf::from("/rel/mod"))
    );
    assert_eq!(
        resolve_module_path_from_arg0_with_cwd(Some("rel/mod"), Some(Path::new("/base"))),
        Some(PathBuf::from("/base/rel/mod"))
    );
    with_global_runtime(|rt| rt.initialize(vec![String::from("rel_prog")]));
    assert!(resolve_module_path_from_runtime_arg0().is_some());

    with_global_runtime(|rt| {
        rt.display_staging_mut().push_raw(b"COB_CURRENT_DATE");
        rt.flush_display_to_env_target(
            coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentName,
        );
        rt.display_staging_mut().push_raw(b"BOGUS_CLOCK");
        rt.flush_display_to_env_target(
            coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentValue,
        );
    });
    eval_m12_num(IntrinsicId::SecondsPastMidnight, &[]);
    eval_m12_num(IntrinsicId::YearToYyyy, &["25"]);
    with_global_runtime(coblang_rt_core::CobolRuntimeContext::tidy);

    let huge = "99999999999999999999999999";
    for (id, args) in [
        (IntrinsicId::DateOfInteger, [huge].as_slice()),
        (IntrinsicId::IntegerOfDay, [huge].as_slice()),
        (IntrinsicId::DayOfInteger, [huge].as_slice()),
        (IntrinsicId::YearToYyyy, [huge].as_slice()),
        (IntrinsicId::YearToYyyy, ["25", huge].as_slice()),
        (IntrinsicId::YearToYyyy, ["25", "0", huge].as_slice()),
        (IntrinsicId::YearToYyyy, ["-5", "0", "2026"].as_slice()),
        (IntrinsicId::DateToYyyymmdd, ["-5", "0", "2026"].as_slice()),
        (IntrinsicId::DayToYyyyddd, ["-5", "0", "2026"].as_slice()),
        (IntrinsicId::CombinedDatetime, [huge, "0"].as_slice()),
        (IntrinsicId::TestDateYyyymmdd, [huge].as_slice()),
        (IntrinsicId::TestDayYyyyddd, [huge].as_slice()),
    ] {
        eval_m12_num(id, args);
    }
    let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::ByteLength.to_abi_code()), 0);
    let _ignored = coblang_rt_m12_push_omitted_arg();
    let _ignored = coblang_rt_m12_eval_to_dec();
    with_global_runtime(|rt| {
        let _ignored = rt.decimal_stack_mut().pop_decimal();
    });
    core::hint::black_box(Ok(()))
}

/// Exercises `m12_abi` `Utf8FixedChars` staging and byte-returning intrinsic `i64_at`/`usize_at` overflow error regions.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_m12_push_bytes_arg` and `coblang_rt_m12_eval_bytes`."
)]
fn m12_abi_utf8fixed_and_bytes_overflow_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    let huge = "99999999999999999999999999";
    // SAFETY: All byte slices and output slots `(out_p, out_l)` are valid stack variables.
    unsafe {
        let mut out_p: *const u8 = ptr::null();
        let mut out_l = 0_i64;
        for id in [IntrinsicId::Upos, IntrinsicId::Uwidth] {
            let _ignored = coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
            let _ignored = coblang_rt_m12_push_bytes_arg(b"ABCD".as_ptr(), 4, -3);
            push_m12_dec(huge);
            let _ignored = coblang_rt_m12_eval_to_dec();
            with_global_runtime(|rt| {
                let _ignored = rt.decimal_stack_mut().pop_decimal();
            });
        }
        let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::LowerCase.to_abi_code()), 0);
        let _ignored = coblang_rt_m12_push_bytes_arg(b"ABC ".as_ptr(), 4, -3);
        let _ignored = coblang_rt_m12_eval_bytes(&raw mut out_p, &raw mut out_l);

        for (id, prefix_bytes, decs) in [
            (
                IntrinsicId::ContentOf,
                [b"hi".as_slice()].as_slice(),
                [huge].as_slice(),
            ),
            (IntrinsicId::Char, &[], [huge].as_slice()),
            (IntrinsicId::CharNational, &[], [huge].as_slice()),
            (
                IntrinsicId::BaseConvert,
                [b"10".as_slice()].as_slice(),
                [huge, "10"].as_slice(),
            ),
            (
                IntrinsicId::BaseConvert,
                [b"10".as_slice()].as_slice(),
                ["10", huge].as_slice(),
            ),
            (IntrinsicId::BooleanOfInteger, &[], ["1", "-1"].as_slice()),
            (
                IntrinsicId::StandardCompare,
                [b"a".as_slice(), b"b".as_slice(), b"NATIVE".as_slice()].as_slice(),
                [huge].as_slice(),
            ),
            (
                IntrinsicId::FormattedTime,
                [b"hh:mm:ss".as_slice()].as_slice(),
                ["0", huge].as_slice(),
            ),
            (
                IntrinsicId::FormattedDatetime,
                [b"YYYY-MM-DDThh:mm:ss".as_slice()].as_slice(),
                [huge, "0"].as_slice(),
            ),
            (
                IntrinsicId::Usubstr,
                [b"abc".as_slice()].as_slice(),
                ["-1", "1"].as_slice(),
            ),
            (
                IntrinsicId::Usubstr,
                [b"abc".as_slice()].as_slice(),
                ["1", "-1"].as_slice(),
            ),
        ] {
            let _ignored = coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
            for b in prefix_bytes {
                let _ignored = coblang_rt_m12_push_bytes_arg(b.as_ptr(), b.len(), -3);
            }
            for &d in decs {
                push_m12_dec(d);
            }
            let _ignored = coblang_rt_m12_eval_bytes(&raw mut out_p, &raw mut out_l);
        }
    }
    core::hint::black_box(Ok(()))
}

/// Exercises `m13_abi` `coblang_rt_m13_propagate_raising` empty-record path, `format_sigterm_termination_report`, and `SIGTERM` exit.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_m13_debug_prepare` and forked `handle_sigterm_request_in_continue_after`."
)]
fn m13_sigterm_report_and_propagate_raising_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    let _ignored = coblang_rt_m13_clear_last_exception();
    assert_eq!(coblang_rt_m13_propagate_raising(0, 0), -2);

    // Empty dump stack + `COB_STACKTRACE=0`:
    assert!(format_sigterm_termination_report("CONTINUE AFTER").contains("SIGTERM"));
    with_global_runtime(|rt| {
        rt.display_staging_mut().push_raw(b"COB_STACKTRACE");
        rt.flush_display_to_env_target(
            coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentName,
        );
        rt.display_staging_mut().push_raw(b"0");
        rt.flush_display_to_env_target(
            coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentValue,
        );
    });
    assert!(format_sigterm_termination_report("CONTINUE AFTER").contains("SIGTERM"));
    with_global_runtime(coblang_rt_core::CobolRuntimeContext::tidy);

    PHASE6_ENV_MAP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    register_host_env_lookup(Some(lookup_phase6_env));
    set_phase6_env("COB_STACKTRACE", Some("1"));

    // Push a dump module frame (`0x109`) with line 0 first, then valid location (`0x10A`), exercising all `started_by` variants:
    let mod_src = b"MAIN\tprog.cob";
    let proc_verb = b"MAIN-PARA\tDISPLAY";
    // SAFETY: Static byte slices are valid for `coblang_rt_m13_debug_prepare`.
    unsafe {
        let _ignored = coblang_rt_m13_debug_prepare(
            ptr::null_mut(),
            0,
            0,
            mod_src.as_ptr(),
            mod_src.len(),
            0x109,
            0,
            0,
            0,
            ptr::null(),
            0,
        );
        let _ignored = coblang_rt_m13_debug_prepare(
            ptr::null_mut(),
            0,
            0,
            b"MAIN\t".as_ptr(),
            5,
            0x10A,
            0,
            0,
            0,
            ptr::null(),
            0,
        );
        let _ignored = format_sigterm_termination_report("");
        let _ignored = coblang_rt_m13_debug_prepare(
            ptr::null_mut(),
            0,
            42,
            mod_src.as_ptr(),
            mod_src.len(),
            0x10A,
            0,
            0,
            0,
            proc_verb.as_ptr(),
            proc_verb.len(),
        );
    }
    with_global_runtime(|rt| rt.initialize(Vec::new()));
    assert!(format_sigterm_termination_report("CONTINUE AFTER").contains("prog.cob:42:"));
    for arg0 in [
        "",
        "custom_bin",
        "/tmp/prog",
        r"C:\dir\prog",
        "/tmp/prog.exe",
        r"C:\dir\prog.exe",
    ] {
        with_global_runtime(|rt| {
            rt.initialize(vec![String::from(arg0), String::from("--flag")]);
        });
        let rep = format_sigterm_termination_report("CONTINUE AFTER");
        assert!(rep.contains("termination (signal SIGTERM)"));
    }

    set_phase6_env("COB_SIGNAL_REGIME", Some("2"));
    handle_sigterm_request_in_continue_after();
    set_phase6_env("COB_SIGNAL_REGIME", None);
    register_host_env_lookup(None);
    reset_m13_state();
    core::hint::black_box(Ok(()))
}

/// Isolated single-threaded child worker exercising `handle_sigterm_request_in_continue_after` exit (`143`) on Windows.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[cfg(windows)]
#[test]
#[ignore = "invoked via --ignored subprocess by m13_sigterm_forked_continue_after_exit_coverage on Windows"]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_check_based` and `handle_sigterm_request_in_continue_after` exit `143` in isolated child."
)]
fn phase6_windows_sigterm_continue_after_worker() -> Result<()> {
    PHASE6_ENV_MAP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    register_host_env_lookup(Some(lookup_phase6_env));
    set_phase6_env("COB_SIGNAL_REGIME", Some("0"));
    set_force_memory_vfs_mode(true);
    with_c_abi_state(|st| st.install_signal_regime_handlers(true));
    // SAFETY: Valid stack/literal pointers in isolated single-threaded child process.
    unsafe {
        cob_enter_exception_check(ptr::null_mut(), None);
        let rc_based = coblang_rt_check_based(
            ptr::null(),
            b"p.cob:9".as_ptr(),
            7,
            b"ROOT".as_ptr(),
            4,
            b"ITEM".as_ptr(),
            4,
        );
        let _ignored = cob_finish_exception_check(rc_based);
    }
    set_force_memory_vfs_mode(false);
    set_phase6_env("COB_SIGNAL_REGIME", None);
    handle_sigterm_request_in_continue_after();
    core::hint::black_box(Ok(()))
}

/// Exercises child-process `handle_sigterm_request_in_continue_after` exit (`143`) and `MemoryVfs` signal/exception checks.
///
/// # Panics
///
/// Panics if the child process does not exit with status `143`.
///
/// # Errors
///
/// Returns `CoblangError` if spawning the child process or any invariant check under test fails.
#[test]
#[cfg_attr(
    unix,
    expect(
        unsafe_code,
        reason = "Forks an isolated child process to verify `SIGTERM` status `143` exit."
    )
)]
fn m13_sigterm_forked_continue_after_exit_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    PHASE6_ENV_MAP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    register_host_env_lookup(Some(lookup_phase6_env));

    #[cfg(unix)]
    // SAFETY: `fork()` + `waitpid()` isolates child `exit_process_flushing_coverage(143)` and `raise(SIGSEGV)`.
    unsafe {
        let pid = fork();
        if pid == 0 {
            set_phase6_env("COB_SIGNAL_REGIME", Some("0"));
            set_force_memory_vfs_mode(true);
            with_c_abi_state(|st| st.install_signal_regime_handlers(true));
            cob_enter_exception_check(ptr::null_mut(), None);
            let rc_based = coblang_rt_check_based(
                ptr::null(),
                b"p.cob:9".as_ptr(),
                7,
                b"ROOT".as_ptr(),
                4,
                b"ITEM".as_ptr(),
                4,
            );
            let _ignored = cob_finish_exception_check(rc_based);
            set_force_memory_vfs_mode(false);
            set_phase6_env("COB_SIGNAL_REGIME", None);
            handle_sigterm_request_in_continue_after();
        }
        assert!(pid > 0);
        let mut status: c_int = 0;
        let _ignored = waitpid(pid, &raw mut status, 0);
        assert_eq!((status >> 8) & 0xFF, 143);
    }

    #[cfg(windows)]
    {
        let exe = std::env::current_exe()?;
        let status = std::process::Command::new(exe)
            .args([
                "--test-threads=1",
                "--ignored",
                "phase6_windows_sigterm_continue_after_worker",
                "--nocapture",
            ])
            .status()?;
        assert_eq!(status.code(), Some(143));
    }

    register_host_env_lookup(None);
    reset_m13_state();
    core::hint::black_box(Ok(()))
}

/// Exercises WASM polling `cob_enter_exception_check`, `record_exception_check_diag_text`, `posix_exit`, misaligned live symbols, and VFILE `CALL`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `cob_enter_exception_check`, `cob_call_checked_inner`, and live symbol wire table registration."
)]
fn lifecycle_wasm_polling_exception_check_and_vfile_call_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    register_in_binary_module(
        "STOP_RUN_SUB_P6",
        ResolvedEntrySymbol::from_fn(callee_triggers_stop_run),
    );
    set_force_memory_vfs_mode(true);

    // SAFETY: All pointers and C strings passed to `cob_enter_exception_check` and `cob_call_checked_inner` are valid.
    unsafe {
        // 1. Missing module under WASM polling guard:
        cob_enter_exception_check(ptr::null_mut(), None);
        assert_eq!(
            cob_call_checked_inner(c"MISSING_P6_MOD_999".as_ptr(), 0, ptr::null()),
            -1
        );
        assert_eq!(cob_finish_exception_check(-1), -1);

        // 2. `record_exception_check_diag_text` + `cob_sig_handler(11)` + `posix_exit` + `cob_stop_run` under pending jump:
        cob_enter_exception_check(ptr::null_mut(), None);
        record_exception_check_diag_text(
            "plain line\nlibcob: error: \nlibcob: error: first\nlibcob: p.cob:2: error: second\n",
        );
        record_exception_check_diag_text("no prefix");
        cob_sig_handler(11);
        assert!(has_pending_wasm_exception_jump());
        try_intercept_stop_run_or_fatal(Some(1));
        posix_exit(9);
        cob_stop_run(9);
        assert_eq!(cob_finish_exception_check(0), -3);

        // 3. Non-null `jmp_env` with `jmp_fn == None` under WASM polling guard + fatal exception intercept:
        let mut dummy_env = 0_usize;
        cob_enter_exception_check((&raw mut dummy_env).cast(), None);
        let _ignored = coblang_rt_m13_raise(
            i32::from(ExceptionCode::EcDataPtrNull.to_abi_id()),
            ptr::null(),
            0,
            ptr::null(),
            0,
        );
        try_intercept_stop_run_or_fatal(None);
        assert!(has_pending_wasm_exception_jump());
        assert_eq!(cob_finish_exception_check(0), -1);

        // 4. `cob_call_checked_inner` where callee invokes `cob_stop_run(7)`:
        cob_enter_exception_check(ptr::null_mut(), None);
        assert_eq!(
            cob_call_checked_inner(c"STOP_RUN_SUB_P6".as_ptr(), 0, ptr::null()),
            0
        );
        assert_eq!(cob_finish_exception_check(0), 1);
    }
    set_force_memory_vfs_mode(false);

    // 5. Misaligned `root_kind = 1` live symbol (`base_addr = 3`) + `CBL_CLOSE_VFILE` via `coblang_rt_call_invoke`:
    let addrs = [3_u64];
    let wire = "MOD_MIS\nMIS_SYM\t\t1\t0\t0\t4\t-1\t\t16\t0\t0\t0\n";
    // SAFETY: Packet matches selector `-8`, and `CBL_CLOSE_VFILE` call args are valid.
    unsafe {
        let mut pkt: [u64; 4] = [
            wire.as_ptr().addr() as u64,
            wire.len() as u64,
            addrs.as_ptr().addr() as u64,
            1,
        ];
        let _ignored = coblang_rt_get_call_param((-8_i64).cast_unsigned(), pkt.as_mut_ptr());
        assert_eq!(lookup_live_symbol_name_by_addr(0x4000, 4), None);

        let mut rc_out = 0_i32;
        let pair_words = [0_u64, 4_u64];
        assert_eq!(
            coblang_rt_call_invoke(
                c"MAIN".as_ptr(),
                b"CBL_CLOSE_VFILE".as_ptr(),
                15,
                0,
                1,
                pair_words.as_ptr(),
                &raw mut rc_out
            ),
            0
        );
    }
    cob_tidy();
    core::hint::black_box(Ok(()))
}

/// Exercises `active_path_or_empty`, `coblang_rt_tx_enroll_*`, `try_dispatch_vfile_from_call_invoke`, `EXTFH` bad-header fallback, and `MemoryVfs` tx I/O.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_tx_enroll_*` and `EXTFH` malformed header fallback."
)]
fn fileio_tx_enroll_vfile_dispatch_extfh_and_vfs_tx_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    assert_eq!(active_path_or_empty(None), Path::new(""));
    assert_eq!(active_path_or_empty(Some(Path::new("x"))), Path::new("x"));

    for verb in [
        "CBL_OPEN_VFILE",
        "CBL_WRITE_VFILE",
        "CBL_READ_VFILE",
        "CBL_GC_WRITE_VFILE64",
        "CBL_GC_READ_VFILE64",
        "CBL_CLOSE_VFILE",
    ] {
        assert!(try_dispatch_vfile_from_call_invoke(verb, &[0]).is_some());
    }

    // SAFETY: Valid stack buffers and intentional null/zero-length guard checks.
    unsafe {
        coblang_rt_tx_enroll_file(ptr::null(), 4, ptr::null_mut());
        coblang_rt_tx_enroll_file(b"   ".as_ptr(), 3, ptr::null_mut());
        coblang_rt_tx_enroll_file(b"F_NO_ST".as_ptr(), 7, ptr::null_mut());

        let mut ws = *b"INIT";
        coblang_rt_tx_enroll_ws(ptr::null_mut(), 4);
        coblang_rt_tx_enroll_ws(ws.as_mut_ptr(), 0);
        coblang_rt_tx_enroll_ws(ws.as_mut_ptr(), 4);
        ws = *b"NEXT";
        coblang_rt_tx_enroll_ws(ws.as_mut_ptr(), 4);

        let mut bogus_fcd = [0_u8; 256];
        assert_eq!(EXTFH([0xFA, 0x01].as_ptr(), bogus_fcd.as_mut_ptr()), 0);
        assert_eq!(bogus_fcd.get(..2), Some([b'9', 141].as_slice()));
    }
    cob_tidy();

    // `MemoryVfs` transactional ISAM & Sequential coverage (missing INPUT open, RemoveNewFile rollback, and commit flush failure):
    coblang_rt_vfs_reset();
    set_force_memory_vfs_mode(true);
    let mut st = [0_u8; 2];
    let w_miss = make_tx_wire_spec(
        (701, 0),
        "VFS_MISS_IX",
        HirFileOrganization::Indexed,
        Path::new("miss_vfs.idx"),
    );
    let _ignored = file_open(
        Some(&w_miss),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        INLINE_FLAG_HAS_ON,
    );
    assert_eq!(&st, b"35");

    let w_seq = make_tx_wire_spec(
        (702, 0),
        "VFS_NEW_SEQ",
        HirFileOrganization::Sequential,
        Path::new("new_vfs.seq"),
    );
    let _ignored = file_open(Some(&w_seq), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_seq),
        Some(b"REC00001"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(CBL_OC_ROLLBACK(), 0);

    let w_ix = make_tx_wire_spec(
        (703, 0),
        "VFS_ANC_IX",
        HirFileOrganization::Indexed,
        Path::new("anc_tx/f.idx"),
    );
    let _ignored = file_open(Some(&w_ix), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_ix),
        Some(b"K001DATA"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st),
        0,
    );
    // Unlink `anc_tx/f.idx` and mount regular file `anc_tx` so `flush_connector_buffers` fails during `CBL_OC_COMMIT`:
    // SAFETY: Static byte slices are valid for `coblang_rt_vfs_*`.
    unsafe {
        let _ignored = coblang_rt_vfs_unlink(b"anc_tx/f.idx".as_ptr(), 12);
        let _ignored = coblang_rt::rt_pal::rt_fs_remove_dir(Path::new("anc_tx"));
        let _ignored = coblang_rt_vfs_mount_file(b"anc_tx".as_ptr(), 6, b"x".as_ptr(), 1);
    }
    assert_eq!(CBL_OC_COMMIT(), 0);
    assert_eq!(CBL_OC_COMMIT(), 0);
    close_all_open_connectors();
    set_force_memory_vfs_mode(false);
    coblang_rt_vfs_reset();
    cob_tidy();
    core::hint::black_box(Ok(()))
}

/// Exercises native multi-connector `COMMIT` WAL checkpoint failure (`!wal_ok`) and `ROLLBACK` truncation failure (`30`).
///
/// # Errors
///
/// Returns `CoblangError` if temporary filesystem setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Registers `FILE STATUS` buffers via `coblang_rt_tx_enroll_file`."
)]
fn fileio_native_commit_and_rollback_error_propagation_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    let dir = make_phase6_dir("tx_errors")?;
    let (mut st_a, mut st_b) = (*b"00", *b"00");

    // 1. Two open `Indexed` connectors whose `.wal` sidecars are replaced by directories before `CBL_OC_COMMIT()`:
    let p_ix_a = dir.join("ix_a.dat");
    let p_ix_b = dir.join("ix_b.dat");
    let w_ix_a = make_tx_wire_spec((710, 0), "TX_IX_A", HirFileOrganization::Indexed, &p_ix_a);
    let w_ix_b = make_tx_wire_spec((711, 0), "TX_IX_B", HirFileOrganization::Indexed, &p_ix_b);
    // SAFETY: Stack 2-byte status slots remain live until `cob_tidy()` clears `TX_APPLY_SCOPE`.
    unsafe {
        coblang_rt_tx_enroll_file(b"TX_IX_A".as_ptr(), 7, st_a.as_mut_ptr());
        coblang_rt_tx_enroll_file(b"TX_IX_B".as_ptr(), 7, st_b.as_mut_ptr());
    }
    let _ignored = file_open(
        Some(&w_ix_a),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st_a),
        0,
    );
    let _ignored = file_write(
        Some(&w_ix_a),
        Some(b"K001AAAA"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st_a),
        0,
    );
    let _ignored = file_open(
        Some(&w_ix_b),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st_b),
        0,
    );
    let _ignored = file_write(
        Some(&w_ix_b),
        Some(b"K001BBBB"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st_b),
        0,
    );

    assert_eq!(CBL_OC_COMMIT(), 0);
    let _ignored = file_write(
        Some(&w_ix_a),
        Some(b"K002AAAA"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st_a),
        0,
    );
    let _ignored = file_write(
        Some(&w_ix_b),
        Some(b"K002BBBB"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st_b),
        0,
    );
    for base in [&p_ix_a, &p_ix_b] {
        let wal_p = PathBuf::from(format!("{}.wal", base.to_string_lossy()));
        let _ignored = fs::remove_file(&wal_p);
        fs::create_dir_all(wal_p.join("keep"))?;
    }
    assert_eq!(CBL_OC_COMMIT(), 30);
    assert_eq!(&st_a, b"30");
    let _ignored = file_close(Some(&w_ix_a), 0, Some(&mut st_a), 0);
    let _ignored = file_close(Some(&w_ix_b), 0, Some(&mut st_b), 0);
    cob_tidy();
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `CBL_OC_ROLLBACK` error propagation (`30`) when `Sequential` `EXTEND` backing files are obstructed.
///
/// # Errors
///
/// Returns `CoblangError` if temporary filesystem setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Registers `FILE STATUS` buffers via `coblang_rt_tx_enroll_file`."
)]
fn fileio_native_rollback_error_propagation_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    let dir = make_phase6_dir("tx_rb_errors")?;
    let (mut st_a, mut st_b) = (*b"00", *b"00");

    // 2. Two `Sequential` `EXTEND` connectors whose backing files are replaced by directories before `CBL_OC_ROLLBACK()`:
    let p_sq_a = dir.join("sq_a.dat");
    let p_sq_b = dir.join("sq_b.dat");
    fs::write(&p_sq_a, b"BASE0001")?;
    fs::write(&p_sq_b, b"BASE0002")?;
    let w_sq_a = make_tx_wire_spec(
        (712, 0),
        "TX_SQ_A",
        HirFileOrganization::Sequential,
        &p_sq_a,
    );
    let w_sq_b = make_tx_wire_spec(
        (713, 0),
        "TX_SQ_B",
        HirFileOrganization::Sequential,
        &p_sq_b,
    );
    // SAFETY: Stack 2-byte status slots remain live until `cob_tidy()`.
    unsafe {
        coblang_rt_tx_enroll_file(b"TX_SQ_A".as_ptr(), 7, st_a.as_mut_ptr());
        coblang_rt_tx_enroll_file(b"TX_SQ_B".as_ptr(), 7, st_b.as_mut_ptr());
    }
    let _ignored = file_open(
        Some(&w_sq_a),
        None,
        (3, 0),
        (0, 0, 0, 0),
        Some(&mut st_a),
        0,
    );
    let _ignored = file_write(
        Some(&w_sq_a),
        Some(b"EXTD0001"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st_a),
        0,
    );
    let _ignored = file_close(Some(&w_sq_a), 0, Some(&mut st_a), 0);
    let _ignored = file_open(
        Some(&w_sq_b),
        None,
        (3, 0),
        (0, 0, 0, 0),
        Some(&mut st_b),
        0,
    );
    let _ignored = file_write(
        Some(&w_sq_b),
        Some(b"EXTD0002"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st_b),
        0,
    );
    let _ignored = file_close(Some(&w_sq_b), 0, Some(&mut st_b), 0);

    for p in [&p_sq_a, &p_sq_b] {
        let _ignored = fs::remove_file(p);
        fs::create_dir_all(p.join("keep"))?;
    }
    assert_eq!(CBL_OC_ROLLBACK(), 30);
    assert_eq!(&st_a, b"30");

    cob_tidy();
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Covers `cob_lifecycle_abi` (`L2481`, `L2714`, `L7824`), `field_abi` ISO `dec_binop` tags, `m12_abi` `Utf8FixedChars`, `m13_abi` permitted `RAISING`, and `xml_json_oo_abi` `MCS-STATUS` / `EXCEPTION-OBJECT`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI entrypoints across lifecycle, field, m12, m13, and m20 modules."
)]
fn rt_abi_lifecycle_field_m12_m13_and_m20_region_closure() -> Result<()> {
    use coblang_rt::{
        coblang_rt_dec_begin, coblang_rt_dec_binop, coblang_rt_dec_push_ascii,
        coblang_rt_register_static_entry,
        xml_json_oo_abi::{M20_REG_MCS_STATUS, coblang_rt_m20_reg_len, coblang_rt_m20_reg_ptr},
    };

    let _g = lock_phase6_suite();
    set_force_memory_vfs_mode(false);
    let mut dummy_env = 0_u64;
    let env_ptr = (&raw mut dummy_env).cast::<core::ffi::c_void>();
    // SAFETY: `env_ptr` points to a live stack variable cleared by `cob_finish_exception_check`.
    unsafe {
        cob_enter_exception_check(env_ptr, None);
        record_exception_check_diag_text("libcob: error: probe_diag\n");
        let _ignored = cob_finish_exception_check(0);

        set_force_memory_vfs_mode(true);
        cob_enter_exception_check(ptr::null_mut(), None);
        cob_enter_exception_check(env_ptr, Some(noop_siglongjmp_bridge));
        try_intercept_stop_run_or_fatal(Some(0));
        let _ignored = cob_finish_exception_check(0);
        set_force_memory_vfs_mode(false);

        let reg_name = b"STATIC_F16_ALIAS\t16";
        coblang_rt_register_static_entry(
            reg_name.as_ptr(),
            reg_name.len(),
            Some(async_callee_ok),
            Some(sample_flag16_thunk),
            None,
        );

        for iso_tag in [1_i32, 2, 3] {
            coblang_rt_dec_begin();
            assert_eq!(coblang_rt_dec_push_ascii(b"8".as_ptr(), 1), 0);
            assert_eq!(coblang_rt_dec_push_ascii(b"2".as_ptr(), 1), 0);
            assert_eq!(coblang_rt_dec_binop(iso_tag << 8), 0);
        }

        let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::Length.to_abi_code()), 0);
        let _ignored = coblang_rt_m12_push_bytes_arg(b"xy      ".as_ptr(), 8, -2);
        assert_eq!(coblang_rt_m12_eval_to_dec(), 0);
        assert_eq!(
            with_global_runtime(|rt| rt.decimal_stack_mut().pop_decimal()).ok(),
            Some(FixedDecimal::from_i64(2))
        );

        let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::Ulength.to_abi_code()), 0);
        let _ignored = coblang_rt_m12_push_bytes_arg(b"xy      ".as_ptr(), 8, -2);
        assert_eq!(coblang_rt_m12_eval_to_dec(), 0);
        let _ignored = with_global_runtime(|rt| rt.decimal_stack_mut().pop_decimal());

        let ec_id = i32::from(ExceptionCode::EcDataConversion.to_abi_id());
        let _ignored = coblang_rt_m13_raise(ec_id, b"p.cob:4".as_ptr(), 7, b"MOVE".as_ptr(), 4);
        assert_eq!(coblang_rt_m13_propagate_raising(ec_id, 1), -2);

        assert!(!coblang_rt_m20_reg_ptr(M20_REG_MCS_STATUS).is_null());
        assert_eq!(coblang_rt_m20_reg_len(M20_REG_MCS_STATUS), 2);
        assert_eq!(
            coblang_rt_m20_oo_invoke(-1, 0, b"CLS".as_ptr(), 3, b"M".as_ptr(), 1),
            0
        );
    }
    reset_m12_state();
    reset_m13_state();
    reset_m20_state();
    cob_tidy();
    core::hint::black_box(Ok(()))
}

/// Covers `comm_abi` valid-buffer `ENABLE`/`SEND`/`COUNT`/`RECEIVE`/`PURGE` paths.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_comm_*` C-ABI entrypoints."
)]
fn rt_abi_comm_valid_buffers_closure() -> Result<()> {
    let _g = lock_phase6_suite();
    let send_present = CommSendWireMeta {
        cd_dir: CommCdDirKind::Output,
        payload: CommSendPayloadPresence::Present,
        ind_mode: CommSendIndWireMode::StaticCode,
        dest_occurs: 1,
    }
    .encode();

    // SAFETY: All stack buffers outlive their individual synchronous C-ABI calls.
    unsafe {
        let mut cd_out = [b' '; 99];
        cd_out
            .get_mut(..2)
            .unwrap_or(&mut [])
            .copy_from_slice(b"Q1");
        let mut cd_in = [b' '; 87];
        cd_in.get_mut(..2).unwrap_or(&mut []).copy_from_slice(b"Q1");
        assert_eq!(
            coblang_rt_comm_toggle(0, cd_in.as_mut_ptr(), 87, b"KEY1".as_ptr(), 4),
            0
        );
        assert_eq!(
            coblang_rt_comm_send(
                send_present,
                cd_out.as_mut_ptr(),
                99,
                b"PING".as_ptr(),
                4,
                1
            ),
            0
        );
        assert_eq!(coblang_rt_comm_count(0, cd_in.as_mut_ptr(), 87), 0);
        let mut into_buf = [0_u8; 4];
        let _ignored = coblang_rt_comm_receive(0, cd_in.as_mut_ptr(), 87, into_buf.as_mut_ptr(), 4);
        assert_eq!(coblang_rt_comm_purge(0, cd_in.as_mut_ptr(), 87), 0);
    }
    cob_tidy();
    core::hint::black_box(Ok(()))
}

/// Covers `cobol2023_abi` MCS handle codecs, typed destination `RECEIVE`, and open-conversation `NO WAIT` polling.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` and `coblang_rt_mcs_receive` C-ABI entrypoints."
)]
fn rt_abi_mcs_edge_branches_closure() -> Result<()> {
    let _g = lock_phase6_suite();
    reset_cobol2023_runtime_state();
    let alpha4_spec = encode_ty_spec(HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    });
    // SAFETY: All stack buffers outlive their individual synchronous C-ABI calls.
    unsafe {
        let (np, nmut) = (ptr::null(), ptr::null_mut());
        assert_eq!(
            coblang_rt_mcs_send(np, 0, b"X".as_ptr(), 1, nmut, 0, np, 0, 0),
            -1
        );
        let mut h_open = 0_u64.to_ne_bytes();
        assert_eq!(
            coblang_rt_mcs_send(
                b"EP_OP".as_ptr(),
                5,
                b"MSG1".as_ptr(),
                4,
                h_open.as_mut_ptr(),
                8,
                np,
                0,
                1
            ),
            0
        );
        let mut rcv_typed = [b' '; 4];
        assert_eq!(
            coblang_rt_mcs_receive(
                b"EP_OP".as_ptr(),
                5,
                rcv_typed.as_mut_ptr(),
                4,
                alpha4_spec.as_ptr(),
                alpha4_spec.len(),
                nmut,
                0,
                np,
                0,
                -1,
                0
            ),
            0
        );
        assert_eq!(&rcv_typed, b"MSG1");
        assert_eq!(
            coblang_rt_mcs_receive(
                np,
                0,
                rcv_typed.as_mut_ptr(),
                4,
                np,
                0,
                h_open.as_mut_ptr(),
                8,
                np,
                0,
                -1,
                0
            ),
            0
        );
        let mut h_ascii = *b"       0";
        let _ignored = coblang_rt_mcs_send(
            b"EP_AS".as_ptr(),
            5,
            b"Y".as_ptr(),
            1,
            h_ascii.as_mut_ptr(),
            8,
            np,
            0,
            0,
        );
        let mut h_short = [0_u8; 4];
        let _ignored = coblang_rt_mcs_send(
            b"EP_SH".as_ptr(),
            5,
            b"Z".as_ptr(),
            1,
            h_short.as_mut_ptr(),
            4,
            np,
            0,
            1,
        );
    }
    reset_cobol2023_runtime_state();
    cob_tidy();
    core::hint::black_box(Ok(()))
}

/// Covers `m11_abi` dynamic table valid read, bounded auto-expand write, prototype shrink, and step-up resize.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_dyntbl_control` C-ABI entrypoint."
)]
fn rt_abi_dyntbl_region_closure() -> Result<()> {
    let _g = lock_phase6_suite();
    let mut tbl_ptr: *mut u8 = ptr::null_mut();
    let mut tbl_cap = 0_i64;
    let cap_u8 = (&raw mut tbl_cap).cast::<u8>();
    let bounds = (4_i64 << 32) | 1;
    let proto = b"INIT";
    // SAFETY: `tbl_ptr`, `tbl_cap`, and `proto` remain valid for all `coblang_rt_dyntbl_control` calls through `op = 5` free.
    unsafe {
        let _ignored = coblang_rt_dyntbl_control(
            4 << 8,
            &raw mut tbl_ptr,
            cap_u8,
            0,
            bounds,
            proto.as_ptr(),
            4,
        );
        assert!(
            !coblang_rt_dyntbl_control(
                (4 << 8) | 1,
                &raw mut tbl_ptr,
                cap_u8,
                1,
                bounds,
                proto.as_ptr(),
                4
            )
            .is_null()
        );
        assert!(
            !coblang_rt_dyntbl_control(
                (4 << 8) | 2,
                &raw mut tbl_ptr,
                cap_u8,
                3,
                bounds,
                proto.as_ptr(),
                4
            )
            .is_null()
        );
        let _ignored = coblang_rt_dyntbl_control(
            (4 << 8) | 3,
            &raw mut tbl_ptr,
            cap_u8,
            2,
            bounds,
            proto.as_ptr(),
            4,
        );
        let _ignored = coblang_rt_dyntbl_control(
            (4 << 8) | 4,
            &raw mut tbl_ptr,
            cap_u8,
            1,
            bounds,
            proto.as_ptr(),
            4,
        );
        let _ignored =
            coblang_rt_dyntbl_control((4 << 8) | 5, &raw mut tbl_ptr, cap_u8, 0, 0, ptr::null(), 0);
    }
    cob_tidy();
    core::hint::black_box(Ok(()))
}
