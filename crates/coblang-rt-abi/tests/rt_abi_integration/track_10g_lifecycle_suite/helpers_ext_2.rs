//! Shared test helper functions `helpers_ext_2` for `track_10g_lifecycle_suite`.

use super::*;

/// Exercises unregistered raw code pointers, `< 4096` guards, `COB_PROF_ENABLE` default path, and `.dylib` missing-entry errors.
///
/// # Arguments
///
/// * `tmp_dir` - Test `&std::path::Path` tmp dir argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises unregistered/dangling code pointer guards and dynamic `.dylib` probes."
)]
pub(super) fn run_edge_raw_fn_prof_and_dylib_checks(tmp_dir: &std::path::Path) {
    let ca0 = CobFieldAttr::default_alphanumeric();
    let spa = ScalarParamAttr::from_cob_attr(ca0);
    assert_eq!(spa.to_cob_attr().field_type, COB_TYPE_ALPHANUMERIC);
    assert!(open_stderr_tee_pipe_with(-1, std::io::pipe).is_none());
    assert!(open_stderr_tee_pipe_with(2, failing_pipe_factory).is_none());
    start_exception_check_stderr_tee_with(failing_pipe_factory);
    record_signal_stmt_location(&"x".repeat(260));
    cob_sig_handler(13);
    assert_eq!(cob_leave_exception_check(99), -3);
    with_c_abi_state(CAbiRuntimeState::reset);

    // SAFETY: `unregistered_raw_fn` is a valid C-ABI fn; dangling pointers (`< 4096`) are rejected before dereferencing.
    unsafe {
        assert_eq!(
            cob_call_entry_vec(
                (unregistered_raw_fn as *const ()).cast(),
                0,
                core::ptr::null()
            ),
            41
        );
        let seven_words = [0_usize; 7];
        assert_eq!(
            cob_call_entry_vec(
                (unregistered_raw_fn as *const ()).cast(),
                7,
                seven_words.as_ptr()
            ),
            -1
        );
        assert_eq!(
            cob_call_entry_vec(std::ptr::dangling::<c_void>(), 0, core::ptr::null()),
            -1
        );
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                (unregistered_raw_fn as *const ()).cast::<u8>(),
                -1,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            0
        );
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                std::ptr::dangling::<u8>(),
                -1,
                1,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        with_c_abi_state(|st| {
            st.exit_procs.push((100, 10));
            st.error_procs
                .push((unregistered_raw_fn as *const ()).expose_provenance());
        });
        run_registered_exit_procs_once();
        assert!(!run_registered_error_procs("unreg"));

        std::env::remove_var("COB_IS_RUNNING_IN_TESTMODE");
        std::env::remove_var("COB_PROF_FILE");
        std::env::set_var("COB_PROF_ENABLE", "YES");
        let prev_cwd = std::env::current_dir().ok();
        let _ignored = std::env::set_current_dir(tmp_dir);
        assert_eq!(cob_tidy_c_abi(), 0);
        if let Some(d) = prev_cwd {
            let _ignored = std::env::set_current_dir(d);
        }
        std::env::remove_var("COB_PROF_ENABLE");

        with_global_runtime(|rt| {
            rt.display_staging_mut().clear();
            rt.display_staging_mut().push_raw(b"COB_NUL_VAL_10G");
            rt.flush_display_to_env_target(
                coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentName,
            );
            rt.display_staging_mut().push_raw(b"A\0B");
            rt.flush_display_to_env_target(
                coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentValue,
            );
        });
        assert!(cob_getenv(c"COB_NUL_VAL_10G".as_ptr().cast()).is_null());
    }
    run_edge_compiled_dylib_call_checks(tmp_dir);
}

/// Exercises malformed BCD/frame edge branches, recursive `INITIAL` with `m12`, and `CobFile` bridge skip guards.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises malformed BCD/frame edge branches and `CobFile` bridge skip guards."
)]
pub(super) fn run_edge_bcd_recursive_and_bridge_skip_checks() {
    let bad_bcd = [0xFF_u8, 0xFF];
    // SAFETY: Valid stack buffers.
    unsafe {
        let mut s6 = [0_u64, 0];
        let mut s7 = [0_u64, 0];
        let _ignored = coblang_rt_get_call_param((-6_i64).cast_unsigned(), s6.as_mut_ptr());
        let _ignored = coblang_rt_get_call_param((-7_i64).cast_unsigned(), s7.as_mut_ptr());

        let meta_bcd = [
            bad_bcd.as_ptr() as u64,
            pack_explicit_meta(
                2,
                COB_TYPE_NUMERIC_PACKED,
                3,
                0,
                0,
                ExplicitMetaFlags::NONE,
                1,
            ),
            bad_bcd.as_ptr() as u64,
            pack_explicit_meta(2, 0, 0, 0, 0, ExplicitMetaFlags::NONE, 0),
        ];
        let sv_bcd = coblang_rt_push_call_frame(
            c"CALLER\tno_colon_loc".as_ptr(),
            c"CALLEE".as_ptr(),
            2,
            meta_bcd.as_ptr(),
        );
        let _ignored = coblang_rt_get_call_param((-6_i64).cast_unsigned(), s6.as_mut_ptr());
        let _ignored = coblang_rt_get_call_param((-7_i64).cast_unsigned(), s7.as_mut_ptr());
        let _ignored = coblang_rt_pop_call_frame(sv_bcd, 0);

        with_c_abi_state(|st| {
            st.module_stack
                .push(coblang_rt::cob_lifecycle_abi::ActiveModuleFrame {
                    module_name: String::from("RAWF"),
                    param_ptrs: vec![1, 0],
                    param_sizes: vec![usize::MAX - 8, 0],
                    ..Default::default()
                });
        });
        let _ignored = coblang_rt_get_call_param((-6_i64).cast_unsigned(), s6.as_mut_ptr());
        let _ignored = coblang_rt_get_call_param((-7_i64).cast_unsigned(), s7.as_mut_ptr());
        assert!(cob_get_picx_param(1, core::ptr::null_mut(), 0).is_null());
        assert!(cob_get_grp_param(1, core::ptr::null_mut(), 0).is_null());
        assert!(cob_get_grp_param(2, core::ptr::null_mut(), 0).is_null());
        assert!(!cob_get_picx_param(2, core::ptr::null_mut(), 0).is_null());
        assert_eq!(cob_get_s64_param(2), 0);
        with_c_abi_state(|st| {
            let _ignored = st.module_stack.pop();
        });
    }

    register_in_binary_module(
        "INIT_NONREC_10G",
        ResolvedEntrySymbol::from_thunk(target_ret77, thunk_ret77, None)
            .with_program_flags(coblang_dynload::EntryProgramFlags::NONREC_INITIAL),
    );
    register_in_binary_module(
        "CHAIN_NO_LOC_10G",
        ResolvedEntrySymbol::from_fn(target_ret77)
            .with_program_flags(coblang_dynload::EntryProgramFlags::CHAINING),
    );
    // SAFETY: Valid UTF-8 slices and C strings.
    unsafe {
        with_global_runtime(|rt| rt.exceptions_mut().clear_last_exception());
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                b" CHAIN_NO_LOC_10G".as_ptr(),
                17,
                2,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_enter_module(
            b"INIT_NONREC_10G".as_ptr(),
            15,
            b"init.cob".as_ptr(),
            8,
        );
        assert_eq!(
            coblang_rt_call_invoke(
                c"INIT_NONREC_10G\tinit.cob:3".as_ptr(),
                b"INIT_NONREC_10G".as_ptr(),
                15,
                1,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_leave_module();
    }
    run_edge_cobfile_bridge_skips();
}

/// Exercises `CobFile + CobX91FileBridge` edge skips (bad magic, null `assign`, null `assign.data`, `DisplayDevice`).
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `CobFile + CobX91FileBridge` stack descriptor edge skips."
)]
pub(super) fn run_edge_cobfile_bridge_skips() {
    let disp_wire = make_lifecycle_ls_wire_spec(76, "FDISP", WireAssignKind::DisplayDevice);
    let mut assign_txt = *b"dev.txt\0";
    let def_a = CobFieldAttr::default_alphanumeric();
    let mut null_d_fld = CobField {
        size: 0,
        data: core::ptr::null_mut(),
        attr: &raw const def_a,
    };
    let mut ok_a_fld = CobField {
        size: assign_txt.len(),
        data: assign_txt.as_mut_ptr(),
        attr: &raw const def_a,
    };
    let mut br_bad_magic = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
    let mut br_null_asg = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
    let mut br_null_dat = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
    let mut br_disp = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
    let base_cf = CobFile {
        select_name: core::ptr::null(),
        file_status: core::ptr::null_mut(),
        assign: core::ptr::null_mut(),
        record: core::ptr::null_mut(),
        variable_record: core::ptr::null_mut(),
        record_min: 10,
        record_max: 10,
        fd: -1,
        organization: 1,
        access_mode: 1,
        lock_mode: 0,
        open_mode: 0,
        flag_optional: 0,
    };
    let ok_tr = CobX91FileBridge {
        magic: COB_X91_FILE_BRIDGE_MAGIC,
        is_line_sequential: 1,
        spec_ptr: disp_wire.as_ptr(),
        spec_len: disp_wire.len(),
        dyn_ptr: core::ptr::null(),
        dyn_len: 0,
        status_ptr: core::ptr::null_mut(),
    };
    write_cob_file_x91_bridge_pair(&mut br_null_asg, base_cf, ok_tr);
    write_cob_file_x91_bridge_pair(
        &mut br_null_dat,
        CobFile {
            assign: &raw mut null_d_fld,
            ..base_cf
        },
        ok_tr,
    );
    write_cob_file_x91_bridge_pair(
        &mut br_disp,
        CobFile {
            assign: &raw mut ok_a_fld,
            ..base_cf
        },
        ok_tr,
    );
    let b_len = br_disp.len() as u64;
    let br_meta = [
        br_bad_magic.as_mut_ptr() as u64,
        b_len,
        br_null_asg.as_ptr() as u64,
        b_len,
        br_null_dat.as_ptr() as u64,
        b_len,
        br_disp.as_ptr() as u64,
        b_len,
    ];
    register_in_binary_module(
        "EXIT_COB_10G",
        ResolvedEntrySymbol::from_thunk(target_ret77, thunk_ret77, None),
    );
    // SAFETY: Stack buffers of exact `CobFile + CobX91FileBridge` size.
    unsafe {
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                b"EXIT_COB_10G".as_ptr(),
                12,
                0,
                4,
                br_meta.as_ptr(),
                core::ptr::null_mut()
            ),
            0
        );
    }
}

/// Exercises `cob_get_field_str_buffered`, `cob_put_field_str`, watchpoint guards, `CBL_GET_PROGRAM_INFO` flags, and empty `-8` headers.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `cob_get_field_str_buffered`, `cob_put_field_str`, watchpoints, and `CBL_GET_PROGRAM_INFO`."
)]
pub(super) fn run_remaining_field_str_watch_and_gpi_edge_checks() {
    let mut vbuf = [0 as c_char; 32];
    // SAFETY: Valid stack buffers.
    unsafe {
        let empty_fld = CobField {
            size: 0,
            data: core::ptr::null_mut(),
            attr: core::ptr::null(),
        };
        assert!(!cob_get_field_str_buffered(&raw const empty_fld).is_null());
        assert_eq!(cob_put_field_str(&raw const empty_fld, c"X".as_ptr()), -1);
        let mut bad_bcd_mut = [0xFF_u8, 0xFF];
        let bcd_attr = CobFieldAttr {
            field_type: COB_TYPE_NUMERIC_PACKED,
            digits: 3,
            scale: 0,
            flags: COB_FLAG_HAVE_SIGN,
            pic_ptr: core::ptr::null(),
        };
        let bad_bcd_fld = CobField {
            size: 2,
            data: bad_bcd_mut.as_mut_ptr(),
            attr: &raw const bcd_attr,
        };
        assert!(!cob_get_field_str_buffered(&raw const bad_bcd_fld).is_null());
        let mut small_u8 = [0_u8; 1];
        let u1_attr = CobFieldAttr {
            field_type: COB_TYPE_NUMERIC_DISPLAY,
            digits: 1,
            scale: 0,
            flags: 0,
            pic_ptr: core::ptr::null(),
        };
        let u1_fld = CobField {
            size: 1,
            data: small_u8.as_mut_ptr(),
            attr: &raw const u1_attr,
        };
        let _ignored = cob_put_field_str(
            &raw const u1_fld,
            c"99999999999999999999999999999999999999999".as_ptr(),
        );

        assert_eq!(
            cob_watch_field_value(c"UNDEF_MOD_10G".as_ptr(), c"X".as_ptr()),
            0
        );
        assert_eq!(
            cob_watch_check(core::ptr::null_mut(), core::ptr::null_mut()),
            0
        );

        let mut pblk = [0_u8; 28];
        assert_eq!(
            CBL_GET_PROGRAM_INFO(
                0,
                pblk.as_mut_ptr(),
                core::ptr::null_mut(),
                core::ptr::null_mut()
            ),
            0
        );
        let sv_gpi =
            coblang_rt_push_call_frame(c"G1".as_ptr(), c"G2".as_ptr(), 0, core::ptr::null());
        core::ptr::write_unaligned(pblk.as_mut_ptr().add(4).cast::<u32>(), 1);
        assert_eq!(
            CBL_GET_PROGRAM_INFO(
                0,
                pblk.as_mut_ptr(),
                core::ptr::null_mut(),
                core::ptr::null_mut()
            ),
            0
        );
        core::ptr::write_unaligned(pblk.as_mut_ptr().add(4).cast::<u32>(), 0);
        assert_eq!(
            CBL_GET_PROGRAM_INFO(
                2,
                pblk.as_mut_ptr(),
                core::ptr::null_mut(),
                core::ptr::null_mut()
            ),
            0
        );
        let _ignored = coblang_rt_pop_call_frame(sv_gpi, 0);

        assert_eq!(
            cob_get_field_value(core::ptr::null(), c"X".as_ptr(), 32, vbuf.as_mut_ptr()),
            1
        );
        cob_get_field_value(core::ptr::null(), c"X".as_ptr(), 0, core::ptr::null_mut());
        let mut empty_hdr = ["\n".as_ptr() as u64, 1, 0, 0];
        let _ignored = coblang_rt_get_call_param((-8_i64).cast_unsigned(), empty_hdr.as_mut_ptr());
    }
}

/// Covers remaining closures, error branches, and boundary cases in `cob_lifecycle_abi.rs`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `cob_get_name_line`, `cob_get_field_str_buffered`, watchpoints, and `CBL_GET_PROGRAM_INFO` flags."
)]
pub(super) fn lifecycle_remaining_edge_branches_coverage() {
    let _serial = serial_lock();
    with_c_abi_state(|st| {
        st.stop_run_exit_enabled = false;
        st.reset();
    });
    let tmp_dir = std::env::temp_dir().join("coblang_10g_lc_edge");
    let _ignored = fs::create_dir_all(&tmp_dir);
    run_edge_raw_fn_prof_and_dylib_checks(&tmp_dir);
    run_edge_bcd_recursive_and_bridge_skip_checks();

    // SAFETY: Valid stack buffers.
    unsafe {
        with_c_abi_state(|st| st.module_stack.clear());
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_enter_module(
            b"SYMMOD10G".as_ptr(),
            9,
            b"s.cob".as_ptr(),
            5,
        );
        with_global_runtime(|rt| rt.exceptions_mut().clear_last_exception());
        let mut p_out = [0 as c_char; 32];
        let mut l_out = 0_i32;
        assert_eq!(cob_get_name_line(p_out.as_mut_ptr(), &raw mut l_out), 0);
        let mut vbuf = [0 as c_char; 32];
        let _ignored = cob_get_field_value(
            core::ptr::null(),
            c"NO_SUCH".as_ptr(),
            32,
            vbuf.as_mut_ptr(),
        );
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_leave_module();

        with_global_runtime(|rt| {
            rt.exceptions_mut().raise(ExceptionRecord {
                code: ExceptionCode::EcProgramNotFound,
                statement: String::from("CALL"),
                location: String::from("EXC_PROG; PARA; 91"),
                file_name: String::new(),
            });
        });
        assert_eq!(cob_get_name_line(p_out.as_mut_ptr(), &raw mut l_out), 91);
        assert_eq!(
            cob_get_name_line(core::ptr::null_mut(), core::ptr::null_mut()),
            91
        );
    }
    run_remaining_field_str_watch_and_gpi_edge_checks();
    run_strict_100_branch_closure_part1(&tmp_dir);
    run_strict_100_branch_closure_part2();
    run_strict_100_branch_closure_part3();
    let _ignored = fs::remove_dir_all(&tmp_dir);
}

/// Exercises argv stderr redirection, `cob_tidy_c_abi` profiler outputs, exception-check edges, and `cob_call_error_to_writer`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI profiler tidy, exception-check guards, and call-error writers."
)]
pub(super) fn run_strict_100_prof_tidy_and_call_error_edges() {
    // SAFETY: Serialized under `serial_lock` with valid C strings and stack pointers.
    unsafe {
        with_c_abi_state(|st| {
            st.apply_argv_stderr_redirection_from_args(&[String::from("p"), String::from("2>/")]);
            let tmp_argv_err = std::env::temp_dir().join("coblang_10g_argv_err.log");
            st.apply_argv_stderr_redirection_from_args(&[
                String::from("p"),
                String::from("2>"),
                tmp_argv_err.to_string_lossy().into_owned(),
            ]);
            st.restore_redirected_stdio();
            let _ignored = fs::remove_file(&tmp_argv_err);
        });
        cob_set_location(
            c"f.cob".as_ptr(),
            0,
            core::ptr::null(),
            core::ptr::null(),
            core::ptr::null(),
        );

        let tmp_prof_csv = std::env::temp_dir().join("coblang_10g_edge_prof.csv");
        std::env::set_var("COB_PROF_FILE", &tmp_prof_csv);
        std::env::remove_var("COB_PROF_ENABLE");
        with_global_runtime(|rt| {
            let prof = rt.exceptions_mut().profiler_mut();
            let fid = prof.register_frame("M", "P", "s.cob", 1, ProfileNodeKind::Paragraph);
            prof.record_hit(fid);
        });
        assert_eq!(cob_tidy_c_abi(), 0);
        let _ignored = fs::remove_file(&tmp_prof_csv);
        with_c_abi_state(|st| st.stop_run_exit_enabled = false);
        std::env::set_var("COB_IS_RUNNING_IN_TESTMODE", "1");
        assert_eq!(cob_tidy_c_abi(), 0);
        std::env::remove_var("COB_IS_RUNNING_IN_TESTMODE");
        std::env::remove_var("COB_PROF_ENABLE");
        assert_eq!(cob_tidy_c_abi(), 0);
        std::env::set_var("COB_PROF_ENABLE", "1");
        let missing_prof_csv = std::env::temp_dir()
            .join("coblang_10g_nonexistent_prof_dir")
            .join("unwritable_prof.csv");
        std::env::set_var("COB_PROF_FILE", &missing_prof_csv);
        assert_eq!(cob_tidy_c_abi(), 0);
        std::env::remove_var("COB_PROF_ENABLE");
        std::env::remove_var("COB_PROF_FILE");

        let mut dummy_env = 0_usize;
        cob_enter_exception_check((&raw mut dummy_env).cast(), None);
        try_intercept_stop_run_or_fatal(Some(0));
        cob_enter_exception_check((&raw mut dummy_env).cast(), None);
        cob_sig_handler(11);
        cob_enter_exception_check(core::ptr::null_mut(), None);
        assert_eq!(cob_leave_exception_check(4), -3);

        with_c_abi_state(|st| st.module_stack.clear());
        cob_module_leave(core::ptr::null_mut());
        register_in_binary_module(
            "POP_STACK_10G",
            ResolvedEntrySymbol::from_fn(callee_pops_module_stack),
        );
        assert_eq!(
            cob_call(c"POP_STACK_10G".as_ptr(), 0, core::ptr::null()),
            13
        );
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                b"POP_STACK_10G".as_ptr(),
                13,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            0
        );

        with_c_abi_state(|st| st.last_unresolved_call.clear());
        assert_eq!(cob_call_error(), -1);
        let mut wbuf = Vec::new();
        assert_eq!(cob_call_error_to_writer(&mut wbuf), -1);
        with_c_abi_state(|st| st.last_unresolved_call = String::from("SOME_MISS"));
        assert_eq!(cob_call_error(), -1);
        assert_eq!(cob_call_error_to_writer(&mut wbuf), -1);
    }
}

/// Exercises stdio redirection errors, signal regime arms, version/prof/exit predicates, and exception-check edges.
///
/// # Arguments
///
/// * `tmp_dir` - Scratch directory for temporary files.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI signal, stdio, version, profiler, and exception-check edge branches."
)]
pub(super) fn run_strict_100_branch_closure_part1(tmp_dir: &std::path::Path) {
    _ = tmp_dir;
    assert_eq!(
        run_lifecycle_worker(
            "argv_redir",
            &["lifecycle_isolated_worker", "--skip", "2>"],
            None,
        ),
        0
    );
    assert_eq!(
        run_lifecycle_worker(
            "argv_redir",
            &["lifecycle_isolated_worker", "--skip", "2>/"],
            None,
        ),
        0
    );
    run_longjmp_checks_worker();

    // SAFETY: Serialized under `serial_lock` with valid C strings and stack pointers.
    unsafe {
        // Stdio env open failure branches (`File::open` Err on missing stdin, `OpenOptions::open` Err on `/`).
        std::env::set_var("COB_STDIN_FILE", "/nonexistent_10g_stdin_path_xyz");
        std::env::set_var("COB_STDOUT_FILE", "/");
        with_c_abi_state(CAbiRuntimeState::apply_env_stdio_redirections);
        std::env::remove_var("COB_STDIN_FILE");
        std::env::remove_var("COB_STDOUT_FILE");

        // Signal regime: `include_sigsegv == false && regime.is_some()`, `SIG_ERR`, and `mode == 1` arms.
        std::env::set_var("COB_SIGNAL_REGIME", "0");
        with_c_abi_state(|st| {
            st.stop_run_exit_enabled = false;
            st.reset();
            st.install_one_signal(-1, 0, 0);
        });
        std::env::set_var("COB_SIGNAL_REGIME", "1");
        let prev_dfl = signal(11, 0);
        with_c_abi_state(|st| {
            st.install_signal_regime_handlers(false);
            st.install_one_signal(11, cob_sig_handler as *const () as usize, 1);
            st.restore_signal_handlers();
        });
        let _ignored = signal(11, prev_dfl);
        std::env::remove_var("COB_SIGNAL_REGIME");

        // `should_exit_on_unhandled_call_error` short-circuit arms.
        with_c_abi_state(|st| {
            st.reset();
            st.stop_run_exit_enabled = true;
        });
        with_global_runtime(|rt| rt.initialize(Vec::new()));
        assert!(!should_exit_on_unhandled_call_error());
        with_global_runtime(|rt| rt.initialize(vec![String::from("p")]));
        assert!(should_exit_on_unhandled_call_error());
        with_global_runtime(|rt| rt.initialize(Vec::new()));
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_enter_module(
            b"EXM".as_ptr(),
            3,
            b"e.cob".as_ptr(),
            5,
        );
        assert!(should_exit_on_unhandled_call_error());
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_leave_module();
        with_c_abi_state(|st| {
            st.set_c_host_active();
        });
        assert!(should_exit_on_unhandled_call_error());
        with_c_abi_state(|st| {
            st.stop_run_exit_enabled = false;
            st.reset();
        });

        // `cob_current_module_ptr` null fallback guard (`saved` and restored).
        let saved_fb = with_c_abi_state(|st| {
            let prev = st.fallback_module_addr;
            st.fallback_module_addr = 0;
            prev
        });
        assert!(cob_current_module_ptr().is_null());
        with_c_abi_state(|st| st.fallback_module_addr = saved_fb);

        // `cob_check_version` `pat <= 0` False (`4.0.1`), `patchlev <= 0` False (`patchlev = 1`), `min == 0` False (`4.1.0`), and malformed packver strings.
        assert_eq!(
            cob_check_version(c"p.cob".as_ptr(), c"4.0.1".as_ptr(), 0),
            1
        );
        assert_eq!(
            cob_check_version(c"p.cob".as_ptr(), c"4.0.0".as_ptr(), 1),
            1
        );
        assert_eq!(
            cob_check_version(c"p.cob".as_ptr(), c"4.1.0".as_ptr(), 0),
            1
        );
        assert_eq!(cob_check_version(c"p.cob".as_ptr(), c"4".as_ptr(), 0), 1);
        assert_eq!(cob_check_version(c"p.cob".as_ptr(), c"4.x".as_ptr(), 0), 1);
        assert_eq!(
            cob_check_version(c"p.cob".as_ptr(), c"4.0.x".as_ptr(), 0),
            1
        );
    }
    run_strict_100_prof_tidy_and_call_error_edges();
}

/// Exercises `cob_call_c_host`, `cob_call_entry_vec`, selectors `-2`..`-8`, `current_runtime_file_line`, and call metadata/invoke edges.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI call dispatch, special negative selectors, and `CobFile` bridge sync edges."
)]
pub(super) fn run_strict_100_branch_closure_part2() {
    let alias_addr = (unregistered_raw_fn as *const ()).expose_provenance();
    register_in_binary_module(
        "ALIAS_COB_10G",
        ResolvedEntrySymbol::from_cobol_in_binary(target_ret77, Some(alias_addr), None),
    );
    // SAFETY: Valid stack buffers and registered function pointers.
    unsafe {
        // `cob_call_c_host` builtin hit + suppressed error-proc hit.
        assert!(cob_call_c_host(c"C$GETPID".as_ptr(), 0, core::ptr::null()) >= 0);
        register_in_binary_module(
            "ERR_CONSUME_10G",
            ResolvedEntrySymbol::from_fn(err_proc_consume),
        );
        with_c_abi_state(|st| {
            st.error_procs
                .push((err_proc_consume as *const ()).expose_provenance());
        });
        assert_eq!(
            cob_call_c_host(c"NO_SUCH_HOST_10G".as_ptr(), 0, core::ptr::null()),
            -1
        );

        // `cob_call_entry_vec` negative `arg_count`, null `arg_words` with `n > 0`, and `c_alias_addr == Some(code_addr)`.
        let fn_p = (target_ret77 as *const ()).cast::<c_void>();
        assert_eq!(cob_call_entry_vec(fn_p, -1, core::ptr::null()), 77);
        assert_eq!(cob_call_entry_vec(fn_p, 2, core::ptr::null()), 77);
        assert_eq!(
            cob_call_entry_vec(
                core::ptr::with_exposed_provenance::<c_void>(alias_addr),
                0,
                core::ptr::null()
            ),
            41
        );

        // Selector `-2` (`latch_cobol_returning_packet`) & `-3` (`apply_returning_packet_writeback`) edge arms.
        let mut v4 = 7_i32.to_ne_bytes();
        let bad_spec = [0xFF_u8, 0xFF];
        let mut latch_empty_value = [v4.as_mut_ptr() as u64, 0, 0, 0];
        let _ignored =
            coblang_rt_get_call_param((-2_i64).cast_unsigned(), latch_empty_value.as_mut_ptr());
        let mut latch_empty_spec = [v4.as_mut_ptr() as u64, 4, bad_spec.as_ptr() as u64, 0];
        let _ignored =
            coblang_rt_get_call_param((-2_i64).cast_unsigned(), latch_empty_spec.as_mut_ptr());
        let mut p2_bad = [v4.as_mut_ptr() as u64, 4, bad_spec.as_ptr() as u64, 2];
        let _ignored = coblang_rt_get_call_param((-2_i64).cast_unsigned(), p2_bad.as_mut_ptr());

        let mut dst8 = [0_u8; 8];
        let mut wb_dlen_zero = [dst8.as_mut_ptr() as u64, 0, 0, 0, 0];
        let _ignored =
            coblang_rt_get_call_param((-3_i64).cast_unsigned(), wb_dlen_zero.as_mut_ptr());
        with_c_abi_state(|st| st.last_cobol_return = Some((vec![1, 2], Vec::new())));
        let mut p3_nospec = [dst8.as_mut_ptr() as u64, 8, bad_spec.as_ptr() as u64, 2, 0];
        let _ignored = coblang_rt_get_call_param((-3_i64).cast_unsigned(), p3_nospec.as_mut_ptr());
        with_c_abi_state(|st| {
            st.last_cobol_return = None;
            st.last_raw_ret64 = 0;
        });
        let mut p3_ptr_rc = [dst8.as_mut_ptr() as u64, 8, 0, 0, 55];
        let _ignored = coblang_rt_get_call_param((-3_i64).cast_unsigned(), p3_ptr_rc.as_mut_ptr());
        let mut p3_fall1 = [dst8.as_mut_ptr() as u64, 4, 0, 0, 55];
        let _ignored = coblang_rt_get_call_param((-3_i64).cast_unsigned(), p3_fall1.as_mut_ptr());
        let mut p3_fall2 = [dst8.as_mut_ptr() as u64, 4, 0, 4, 55];
        let _ignored = coblang_rt_get_call_param((-3_i64).cast_unsigned(), p3_fall2.as_mut_ptr());

        // Selector `-4` & `-8` edge arms.
        let sv_loc = coblang_rt_push_call_frame(
            c"CALLER\t   ".as_ptr(),
            c"CALLEE".as_ptr(),
            0,
            core::ptr::null(),
        );
        for s in [
            c"nocolon".as_ptr(),
            c"f.cob:abc".as_ptr(),
            c"f.cob:0".as_ptr(),
        ] {
            let _ignored = coblang_rt_get_call_param((-4_i64).cast_unsigned(), s.cast_mut().cast());
        }
        let _ignored = coblang_rt_pop_call_frame(sv_loc, 0);
        let _ignored = coblang_rt_get_call_param((-8_i64).cast_unsigned(), core::ptr::null_mut());
        let mut wire_ptr_zero = [0_u64, 4, 0, 0];
        let _ignored =
            coblang_rt_get_call_param((-8_i64).cast_unsigned(), wire_ptr_zero.as_mut_ptr());
        let mut wire_len_zero = [1_u64, 0, 0, 0];
        let _ignored =
            coblang_rt_get_call_param((-8_i64).cast_unsigned(), wire_len_zero.as_mut_ptr());
        let mut dummy_addr = 0_u64;
        let mut p8_ac0 = [
            "MODONLY\n".as_ptr() as u64,
            8,
            (&raw mut dummy_addr) as u64,
            0,
        ];
        let _ignored = coblang_rt_get_call_param((-8_i64).cast_unsigned(), p8_ac0.as_mut_ptr());

        run_strict_100_selectors_67_edges();
        run_strict_100_m12_caller_and_cli_edges();
        run_meta_invoke_and_bridge_edge_arms();
    }
}

/// Builds the 20-word `BY VALUE` and legacy-flag metadata edge array for `unpack_call_meta` tests.
///
/// # Arguments
///
/// * `val_ptr` - Address of a 4-byte numeric/alphanumeric buffer for `BY_VAL_COPY` probes.
pub(super) fn build_unpack_call_meta_edge_words(val_ptr: u64) -> [u64; 20] {
    [
        5_u64,
        pack_explicit_meta(
            2,
            COB_TYPE_NUMERIC_DISPLAY,
            2,
            0,
            2,
            ExplicitMetaFlags::NONE,
            0x00,
        ),
        5_u64,
        pack_explicit_meta(
            2,
            COB_TYPE_NUMERIC_DISPLAY,
            2,
            0,
            2,
            ExplicitMetaFlags::NONE,
            0x01,
        ),
        5_u64,
        pack_explicit_meta(
            4,
            COB_TYPE_NUMERIC_BINARY,
            9,
            0,
            2,
            ExplicitMetaFlags::NONE,
            0x01,
        ),
        5_u64,
        pack_explicit_meta(
            0,
            COB_TYPE_NUMERIC_BINARY,
            9,
            0,
            2,
            ExplicitMetaFlags::BIG_ENDIAN,
            0x01,
        ),
        5_u64,
        pack_explicit_meta(
            16,
            COB_TYPE_NUMERIC_BINARY,
            9,
            0,
            2,
            ExplicitMetaFlags::BIG_ENDIAN,
            0x01,
        ),
        5_u64,
        pack_explicit_meta(
            4,
            COB_TYPE_NUMERIC_FLOAT,
            0,
            0,
            2,
            ExplicitMetaFlags::NONE,
            0x01,
        ),
        0_u64,
        pack_explicit_meta(
            4,
            COB_TYPE_NUMERIC_DISPLAY,
            4,
            0,
            2,
            ExplicitMetaFlags::BY_VAL_COPY,
            0,
        ),
        val_ptr,
        pack_explicit_meta(
            0,
            COB_TYPE_NUMERIC_DISPLAY,
            4,
            0,
            2,
            ExplicitMetaFlags::BY_VAL_COPY,
            0,
        ),
        val_ptr,
        pack_explicit_meta(
            4,
            COB_TYPE_ALPHANUMERIC,
            0,
            0,
            2,
            ExplicitMetaFlags::BY_VAL_COPY,
            0,
        ),
        0_u64,
        2_u64 << 56,
    ]
}

/// Constructs a minimal line-sequential [`CobFile`] descriptor pointing at `assign_ptr`.
///
/// # Arguments
///
/// * `assign_ptr` - Mutable pointer to the `ASSIGN` [`CobField`] (or null).
pub(super) const fn make_test_ls_cob_file(assign_ptr: *mut CobField) -> CobFile {
    CobFile {
        select_name: core::ptr::null(),
        file_status: core::ptr::null_mut(),
        assign: assign_ptr,
        record: core::ptr::null_mut(),
        variable_record: core::ptr::null_mut(),
        record_min: 4,
        record_max: 4,
        fd: -1,
        organization: 1,
        access_mode: 1,
        lock_mode: 0,
        open_mode: 0,
        flag_optional: 0,
    }
}

/// Builds the 10-element [`ScalarParamAttr`] table used by [`run_param_accessor_edge_arms`].
pub(super) fn build_param_accessor_edge_attrs() -> Vec<ScalarParamAttr> {
    vec![
        ScalarParamAttr {
            field_type: COB_TYPE_NUMERIC_BINARY,
            digits: 9,
            scale: 0,
            flags: 0,
        },
        ScalarParamAttr {
            field_type: COB_TYPE_NUMERIC_BINARY,
            digits: 9,
            scale: 0,
            flags: 0,
        },
        ScalarParamAttr {
            field_type: COB_TYPE_NUMERIC_PACKED,
            digits: 3,
            scale: 0,
            flags: COB_FLAG_HAVE_SIGN,
        },
        ScalarParamAttr {
            field_type: COB_TYPE_NUMERIC_FLOAT,
            digits: 0,
            scale: 0,
            flags: COB_FLAG_HAVE_SIGN,
        },
        ScalarParamAttr {
            field_type: COB_TYPE_NUMERIC_EDITED,
            digits: 4,
            scale: 0,
            flags: COB_FLAG_HAVE_SIGN | 0x04,
        },
        ScalarParamAttr {
            field_type: COB_TYPE_NUMERIC_EDITED,
            digits: 5,
            scale: 2,
            flags: COB_FLAG_HAVE_SIGN,
        },
        ScalarParamAttr {
            field_type: COB_TYPE_NUMERIC_EDITED,
            digits: 4,
            scale: 0,
            flags: 0,
        },
        ScalarParamAttr {
            field_type: COB_TYPE_ALPHANUMERIC,
            digits: 0,
            scale: 0,
            flags: 0,
        },
        ScalarParamAttr {
            field_type: COB_TYPE_ALPHANUMERIC,
            digits: 0,
            scale: 0,
            flags: 0x10,
        },
        ScalarParamAttr {
            field_type: COB_TYPE_GROUP,
            digits: 0,
            scale: 0,
            flags: 0,
        },
    ]
}

/// Exercises remaining `cob_get/put_*_param`, `cob_get/put_field_*`, symbol-wire resolution, and `CBL_GET_PROGRAM_INFO` arms.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `libcob.h` parameter/field accessors, symbol-wire queries, and `CBL_GET_PROGRAM_INFO`."
)]
pub(super) fn run_strict_100_branch_closure_part3() {
    // SAFETY: Valid stack buffers and controlled `ActiveModuleFrame` entries.
    unsafe {
        // `cob_get_name_line` stack iteration & `last_loc` fallback arms + no-loc runtime warning.
        with_c_abi_state(|st| {
            st.reset();
            st.module_stack
                .push(coblang_rt::cob_lifecycle_abi::ActiveModuleFrame {
                    module_name: String::from("OUTER_N"),
                    line: 14,
                    ..Default::default()
                });
            st.module_stack
                .push(coblang_rt::cob_lifecycle_abi::ActiveModuleFrame {
                    module_name: String::from("MID_N"),
                    line: 0,
                    ..Default::default()
                });
            st.module_stack
                .push(coblang_rt::cob_lifecycle_abi::ActiveModuleFrame {
                    module_name: String::new(),
                    line: 0,
                    ..Default::default()
                });
            st.module_stack
                .push(coblang_rt::cob_lifecycle_abi::ActiveModuleFrame {
                    module_name: String::from("C_TOP"),
                    line: 0,
                    ..Default::default()
                });
        });
        let mut p_out = [0 as c_char; 32];
        let mut l_out = 0_i32;
        assert_eq!(cob_get_name_line(p_out.as_mut_ptr(), &raw mut l_out), 14);
        with_c_abi_state(|st| {
            st.module_stack.clear();
            st.module_stack
                .push(coblang_rt::cob_lifecycle_abi::ActiveModuleFrame {
                    module_name: String::from("KNOWN_P"),
                    line: 0,
                    ..Default::default()
                });
        });
        with_global_runtime(|rt| {
            rt.exceptions_mut().raise(ExceptionRecord {
                code: ExceptionCode::EcProgramNotFound,
                statement: String::new(),
                location: String::from("ONLY_ONE_SEG"),
                file_name: String::new(),
            });
        });
        assert_eq!(cob_get_name_line(p_out.as_mut_ptr(), &raw mut l_out), 0);
        with_c_abi_state(|st| st.module_stack.clear());
        with_global_runtime(|rt| rt.exceptions_mut().clear_last_exception());
        assert_eq!(cob_get_name_line(p_out.as_mut_ptr(), &raw mut l_out), 0);
        assert_eq!(cob_put_s64_param(99, 0), -1);

        run_param_accessor_edge_arms();
        run_field_symbol_and_gpi_edge_arms();
    }
}

/// Builds the synthetic `SYMEDGE` [`coblang_rt::cob_lifecycle_abi::LiveSymbolEntry`] list backed by caller stack addresses.
///
/// # Arguments
///
/// * `int_addr` - Stack address of a 4-byte numeric-display buffer.
/// * `arr_addr` - Stack address of an 8-byte 2x2 alphanumeric array buffer.
/// * `bcd_addr` - Stack address of a 2-byte malformed BCD buffer.
pub(super) fn build_symedge_live_entries(
    int_addr: usize,
    arr_addr: usize,
    bcd_addr: usize,
) -> Vec<coblang_rt::cob_lifecycle_abi::LiveSymbolEntry> {
    vec![
        coblang_rt::cob_lifecycle_abi::LiveSymbolEntry {
            name: String::from("ZEROBASE"),
            ancestors: Vec::new(),
            root_kind: 0,
            base_addr: 0,
            byte_offset: 0,
            elem_len: 4,
            anylen_addr: 0,
            occurs: Vec::new(),
            attr_meta: (COB_TYPE_ALPHANUMERIC, 0, 0, 0),
        },
        coblang_rt::cob_lifecycle_abi::LiveSymbolEntry {
            name: String::from("ZEROSUB"),
            ancestors: Vec::new(),
            root_kind: 0,
            base_addr: int_addr,
            byte_offset: 0,
            elem_len: 0,
            anylen_addr: 0,
            occurs: Vec::new(),
            attr_meta: (COB_TYPE_NUMERIC_DISPLAY, 4, 0, 0),
        },
        coblang_rt::cob_lifecycle_abi::LiveSymbolEntry {
            name: String::from("ARR2D"),
            ancestors: Vec::new(),
            root_kind: 0,
            base_addr: arr_addr,
            byte_offset: 0,
            elem_len: 2,
            anylen_addr: 0,
            occurs: vec![(2, 4), (2, 2)],
            attr_meta: (COB_TYPE_ALPHANUMERIC, 0, 0, 0),
        },
        coblang_rt::cob_lifecycle_abi::LiveSymbolEntry {
            name: String::from("BADBCD"),
            ancestors: Vec::new(),
            root_kind: 0,
            base_addr: bcd_addr,
            byte_offset: 0,
            elem_len: 2,
            anylen_addr: 0,
            occurs: Vec::new(),
            attr_meta: (COB_TYPE_NUMERIC_PACKED, 3, 0, COB_FLAG_HAVE_SIGN),
        },
        coblang_rt::cob_lifecycle_abi::LiveSymbolEntry {
            name: String::from("INT42"),
            ancestors: Vec::new(),
            root_kind: 0,
            base_addr: int_addr,
            byte_offset: 0,
            elem_len: 4,
            anylen_addr: 0,
            occurs: Vec::new(),
            attr_meta: (COB_TYPE_NUMERIC_DISPLAY, 4, 0, 0),
        },
    ]
}

/// Sets a runtime environment variable via `DISPLAY UPON ENVIRONMENT-NAME`/`ENVIRONMENT-VALUE`.
///
/// # Arguments
///
/// * `key` - Environment variable name.
/// * `val` - Environment variable value.
#[expect(unsafe_code, reason = "Stages UTF-8 slices into display env ABI.")]
pub(super) fn set_rt_env_10g(key: &str, val: &str) {
    // SAFETY: `key` and `val` are valid UTF-8 byte slices.
    unsafe {
        let _ignored = coblang_rt::coblang_rt_disp_push_raw(key.as_ptr(), key.len());
        let _ignored = coblang_rt::m10_abi::coblang_rt_disp_flush_env(0);
        let _ignored = coblang_rt::coblang_rt_disp_push_raw(val.as_ptr(), val.len());
        let _ignored = coblang_rt::m10_abi::coblang_rt_disp_flush_env(1);
    }
}

/// Exercises C-entry `verify_or_implicitly_init_for_c_entry` branches, `COB_PHYSICAL_CANCEL`,
/// directory-loaded `CALL`/`CANCEL` (`cancel_module_with_policy`), and `cob_tidy` profiler flush.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Tests C-ABI push/pop call frames, dynamic CALL/CANCEL, and profiler tidy flush."
)]
pub(super) fn verify_c_entry_init_cancel_policy_and_prof_tidy() {
    assert_eq!(
        run_lifecycle_worker("c_entry_uninit_exit", &["lifecycle_isolated_worker"], None),
        1
    );

    let _serial = serial_lock();
    let dir = std::env::temp_dir().join(format!("coblang_10g_cpol_{}", std::process::id()));
    let sub_dir = dir.join("sub");
    let _ignored = fs::create_dir_all(&sub_dir);

    // 1. C-entry init states: already initialized, implicit-init, and non-exiting uninitialized (empty vs non-empty stack).
    // SAFETY: Null C-entry sentinel pointers and valid stack frame cleanup.
    unsafe {
        coblang_rt::set_run_unit_initialized(true);
        assert!(coblang_rt::is_run_unit_initialized());
        let sv0 =
            coblang_rt_push_call_frame(core::ptr::null(), core::ptr::null(), 0, core::ptr::null());
        let _ignored = coblang_rt_pop_call_frame(sv0, 0);

        coblang_rt::set_run_unit_initialized(false);
        coblang_rt::coblang_rt_set_implicit_init(1);
        assert!(coblang_rt::is_implicit_init_enabled());
        let sv1 =
            coblang_rt_push_call_frame(core::ptr::null(), core::ptr::null(), 0, core::ptr::null());
        assert!(coblang_rt::is_run_unit_initialized());
        let _ignored = coblang_rt_pop_call_frame(sv1, 0);
        coblang_rt::coblang_rt_set_implicit_init(0);
        assert!(!coblang_rt::is_implicit_init_enabled());

        coblang_rt::set_run_unit_initialized(false);
        with_c_abi_state(|st| {
            st.reset();
            st.stop_run_exit_enabled = false;
        });
        let sv2 =
            coblang_rt_push_call_frame(core::ptr::null(), core::ptr::null(), 0, core::ptr::null());
        with_c_abi_state(|st| st.stop_run_exit_enabled = true);
        let sv3 =
            coblang_rt_push_call_frame(core::ptr::null(), core::ptr::null(), 0, core::ptr::null());
        let _ignored = coblang_rt_pop_call_frame(sv3, 0);
        let _ignored = coblang_rt_pop_call_frame(sv2, 0);
        with_c_abi_state(|st| st.stop_run_exit_enabled = false);
    }

    verify_cancel_policy_and_dir_call(&dir, &sub_dir);
    verify_prof_flush_on_run_unit_exit(&dir);
    let _ignored = fs::remove_dir_all(&dir);
}
