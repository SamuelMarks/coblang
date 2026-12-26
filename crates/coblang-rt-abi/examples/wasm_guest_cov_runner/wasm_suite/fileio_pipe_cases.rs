//! File I/O unidirectional/bidirectional pipes, ISAM locks, and lifecycle signal guest cases.

use super::*;

/// Exercises `fileio_abi` WASM pipes (`<`, `>`, `|`), `KEYBOARD`, ISAM tuning policies, WAL locks, and record/file locks.
pub(super) fn test_fileio_wasm_pipes_and_locks() {
    coblang_rt::fileio_abi::test_support::exercise_builtin_thunks();
    set_guest_env("COBLANG_WASM_HOST_RPC_DIR", ".coblang_host_rpc");
    test_fileio_unidirectional_pipes();
    test_fileio_bidi_and_keyboard();
    test_fileio_isam_policies();
    test_fileio_lock_contention();
}

/// Exercises `< cmd`, `> cmd`, and `| cmd` unidirectional `OPEN`/`CLOSE` modes and temp-write error paths.
pub(super) fn test_fileio_unidirectional_pipes() {
    let specs = [
        (10_u32, "< echo_in", 1_i32, false),
        (11, "< echo_in", 0, false),
        (12, "< echo_in", 0, true),
        (13, "> echo_out", 0, false),
        (14, "> ./no_such_local_cmd", 1, false),
        (15, "> echo_out", 1, true),
        (16, "| echo_bi_in", 0, false),
        (17, "| echo_bi_in", 0, true),
        (18, "| echo_bi_out", 1, true),
    ];
    let mut fstat = *b"00";
    // SAFETY: All wire specs and buffers are valid stack allocations.
    unsafe {
        for (id, target, mode, stage_ok) in specs {
            let raw = encode_file_connector_spec(&make_wire_spec(
                id,
                HirFileOrganization::LineSequential,
                WireAssignKind::Literal(String::from(target)),
                HirFileLockMode::Default,
                None,
            ));
            if (id == 12 || id == 17) && stage_ok {
                stage_next_rpc_done(0, b"PIPEIN\n", b"");
            } else if id == 11 || id == 16 {
                advance_rpc_seq_for_timeout();
            }
            let _ignored = coblang_rt_file_open(
                raw.as_ptr(),
                raw.len(),
                core::ptr::null(),
                0,
                mode,
                0,
                0,
                0,
                0,
                0,
                fstat.as_mut_ptr(),
                0,
            );
            if id == 15 || id == 18 {
                stage_next_rpc_done(0, b"", b"");
            }
            let _ignored = coblang_rt_file_close(raw.as_ptr(), raw.len(), 0, fstat.as_mut_ptr(), 0);
        }

        set_guest_env("TMPDIR", "/nonexistent_pipe_dir_999/sub");
        for (id, target, mode, needs_rpc) in [
            (19_u32, "< echo_e1", 0_i32, true),
            (20, "> echo_e2", 1, false),
            (21, "| echo_e3", 0, true),
            (22, "| echo_e4", 1, false),
        ] {
            if needs_rpc {
                stage_next_rpc_done(0, b"X\n", b"");
            }
            let raw = encode_file_connector_spec(&make_wire_spec(
                id,
                HirFileOrganization::LineSequential,
                WireAssignKind::Literal(String::from(target)),
                HirFileLockMode::Default,
                None,
            ));
            let _ignored = coblang_rt_file_open(
                raw.as_ptr(),
                raw.len(),
                core::ptr::null(),
                0,
                mode,
                0,
                0,
                0,
                0,
                0,
                fstat.as_mut_ptr(),
                0,
            );
        }
        unset_guest_env("TMPDIR");
    }
}

/// Exercises bidirectional `| cmd` `OPEN I-O` (`WRITE` + `READ`) and `KEYBOARD` standard input `READ`.
pub(super) fn test_fileio_bidi_and_keyboard() {
    let mut fstat = *b"00";
    let mut rbuf = [b' '; 8];
    let bidi_spec = encode_file_connector_spec(&make_wire_spec(
        23,
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(String::from("| tr_cmd")),
        HirFileLockMode::Default,
        None,
    ));
    open_wire(&bidi_spec, 2, 0, &mut fstat);
    write_wire(&bidi_spec, b"HELLO   ", &mut fstat);
    write_wire(&bidi_spec, b"        ", &mut fstat);
    stage_next_rpc_done(0, b"OUT1\nOUT2\n", b"");
    read_wire(&bidi_spec, &mut rbuf, 0, Some(&mut fstat));
    read_wire(&bidi_spec, &mut rbuf, 0, Some(&mut fstat));
    close_wire(&bidi_spec, &mut fstat);

    set_virtual_stdio_enabled(true);
    feed_virtual_stdin_bytes(b"KEYLINE\n");
    let kb_spec = encode_file_connector_spec(&make_wire_spec(
        24,
        HirFileOrganization::LineSequential,
        WireAssignKind::KeyboardDevice,
        HirFileLockMode::Default,
        None,
    ));
    open_wire(&kb_spec, 0, 0, &mut fstat);
    read_wire(&kb_spec, &mut rbuf, 0, Some(&mut fstat));
    close_wire(&kb_spec, &mut fstat);
    set_virtual_stdio_enabled(false);
}

/// Returns the 7 `(file_id, lock_mode, sharing, batch_hint, open_mode, optionality)` ISAM policy test tuples.
const fn isam_policy_test_combos() -> [(
    u32,
    HirFileLockMode,
    Option<HirFileSharingMode>,
    FileLockBatchHint,
    i32,
    i32,
); 7] {
    [
        (
            30,
            HirFileLockMode::Default,
            None,
            FileLockBatchHint::None,
            1,
            0,
        ),
        (
            31,
            HirFileLockMode::Default,
            None,
            FileLockBatchHint::None,
            2,
            0,
        ),
        (
            32,
            HirFileLockMode::Automatic,
            None,
            FileLockBatchHint::None,
            2,
            0,
        ),
        (
            33,
            HirFileLockMode::Manual,
            Some(HirFileSharingMode::AllOther),
            FileLockBatchHint::None,
            2,
            0,
        ),
        (
            34,
            HirFileLockMode::Exclusive,
            None,
            FileLockBatchHint::MassUpdate,
            2,
            0,
        ),
        (
            35,
            HirFileLockMode::Manual,
            None,
            FileLockBatchHint::BulkAddition,
            2,
            0,
        ),
        (
            36,
            HirFileLockMode::Default,
            Some(HirFileSharingMode::ReadOnly),
            FileLockBatchHint::None,
            0,
            6,
        ),
    ]
}

/// Exercises `resolve_isam_tuning_policies` and WAL owner lock acquisition/release across sharing & batch hints.
pub(super) fn test_fileio_isam_policies() {
    let isam_path = "wasm_cov_isam.dat";
    let _ignored = rt_pal::rt_fs_remove_file(Path::new(isam_path));
    let _ignored = rt_pal::rt_fs_remove_file(Path::new("wasm_cov_isam.dat.wal.own"));
    let mut fstat = *b"00";
    let combos = isam_policy_test_combos();
    // SAFETY: All wire specs and record buffers are valid stack allocations.
    unsafe {
        let wal_own = Path::new("wasm_cov_isam.dat.wal.own");
        let wal_w_key = format!(
            "w:{}",
            coblang_rt::wasm_host_abi::normalize_wasm_lock_key(wal_own)
        );
        for (id, lmode, share, hint, open_mode, opt) in combos {
            let wf_name = format!("WF{id}");
            if matches!(id, 31..=33) {
                coblang_rt_tx_enroll_file(wf_name.as_ptr(), wf_name.len(), fstat.as_mut_ptr());
            }
            let blocked_tok = if id == 33 {
                set_wasm_guest_pid_override(9902);
                let t = coblang_rt::wasm_host_abi::acquire_wasm_fs_flock_in(
                    Path::new(".coblang_locks"),
                    &wal_w_key,
                    true,
                );
                set_wasm_guest_pid_override(TEST_RPC_PID);
                t
            } else {
                None
            };
            if id == 32 {
                let _ignored = rt_pal::rt_fs_write(wal_own, b"");
            }
            let mut raw = encode_file_connector_spec(&make_wire_spec(
                id,
                HirFileOrganization::Indexed,
                WireAssignKind::Literal(String::from(isam_path)),
                lmode,
                share,
            ));
            append_wire_lock_batch_hint(&mut raw, hint);
            let _ignored = coblang_rt_file_open(
                raw.as_ptr(),
                raw.len(),
                core::ptr::null(),
                0,
                open_mode,
                opt,
                0,
                0,
                0,
                0,
                fstat.as_mut_ptr(),
                0,
            );
            if id == 30 {
                write_wire(&raw, b"K001DATA", &mut fstat);
                let _ignored = CBL_OC_COMMIT();
            } else if id == 32 {
                let mut rbuf = [b' '; 8];
                read_wire(&raw, &mut rbuf, 1, Some(&mut fstat));
            }
            close_wire(&raw, &mut fstat);
            if let Some(t) = blocked_tok {
                coblang_rt::wasm_host_abi::release_wasm_fs_flock_in(Path::new(".coblang_locks"), t);
            }
            if matches!(id, 30..=33) {
                cob_tidy();
                set_wasm_guest_pid_override(TEST_RPC_PID);
                with_c_abi_state(|st| st.stop_run_exit_enabled = false);
            }
        }
    }
    for p in [
        isam_path,
        "wasm_cov_isam.dat.wal",
        "wasm_cov_isam.dat.wal.own",
    ] {
        let _ignored = rt_pal::rt_fs_remove_file(Path::new(p));
    }
}

/// Exercises cross-PID `.coblang_locks` record-lock contention (`51`) and primary/write-gate `flock` contention (`61`).
pub(super) fn test_fileio_lock_contention() {
    let rel_path = "wasm_cov_rel.dat";
    let mut fstat = *b"00";
    let mut rbuf = [b' '; 8];
    let man_spec = encode_file_connector_spec(&make_wire_spec(
        37,
        HirFileOrganization::Relative,
        WireAssignKind::Literal(String::from(rel_path)),
        HirFileLockMode::Manual,
        Some(HirFileSharingMode::AllOther),
    ));
    open_wire(&man_spec, 1, 0, &mut fstat);
    write_wire(&man_spec, b"RELREC01", &mut fstat);
    close_wire(&man_spec, &mut fstat);

    let slot = coblang_common::RecordLockSlotOffset::from_key_bytes(b"WASM-RLOCK-0001");
    set_wasm_guest_pid_override(9901);
    let reg1 = new_os_byte_range_lock_registry(PathBuf::from(".coblang_locks"));
    let _g1 = reg1.acquire_record_lock_slot(
        Path::new(rel_path),
        coblang_common::FileConnectorId::new(1),
        slot,
    );
    set_wasm_guest_pid_override(TEST_RPC_PID);
    let reg2 = new_os_byte_range_lock_registry(PathBuf::from(".coblang_locks"));
    let denied = reg2.acquire_record_lock_slot(
        Path::new(rel_path),
        coblang_common::FileConnectorId::new(2),
        slot,
    );
    check(
        denied
            == coblang_fileio::LockOutcome::Denied(coblang_common::FileStatusKind::RecordLocked51),
        "record_lock_51",
    );
    open_wire(&man_spec, 2, 0, &mut fstat);
    read_wire(&man_spec, &mut rbuf, 1, Some(&mut fstat));
    close_wire(&man_spec, &mut fstat);

    let norm_key = coblang_rt::wasm_host_abi::normalize_wasm_lock_key(Path::new(rel_path));
    for prefix in ["p", "g"] {
        set_wasm_guest_pid_override(9902);
        let tok = coblang_rt::wasm_host_abi::acquire_wasm_fs_flock_in(
            Path::new(".coblang_locks"),
            &format!("{prefix}:{norm_key}"),
            true,
        );
        set_wasm_guest_pid_override(TEST_RPC_PID);
        open_wire(&man_spec, 2, 0, &mut fstat);
        check(&fstat == b"61", "flock_conflict_61");
        if let Some(t) = tok {
            coblang_rt::wasm_host_abi::release_wasm_fs_flock_in(Path::new(".coblang_locks"), t);
        }
    }
    set_wasm_guest_pid_override(9901);
    coblang_rt::wasm_host_abi::purge_current_pid_wasm_fs_locks_in(Path::new(".coblang_locks"));
    set_wasm_guest_pid_override(TEST_RPC_PID);
    let _ignored = rt_pal::rt_fs_remove_file(Path::new(rel_path));
}

/// Exercises `cob_lifecycle_abi` stdio redirections, signal regimes, `BrokenPipe`, stderr tee, preload override, and live symbols.
pub(super) fn test_lifecycle_wasm_paths() {
    let _ignored = rt_pal::rt_fs_write(Path::new("lc_in.txt"), b"L1\nL2");
    with_c_abi_state(|st| {
        st.apply_argv_stderr_redirection_from_args(&[
            String::from("prog"),
            String::from("2>"),
            String::from("lc_argv_err1.txt"),
        ]);
        st.apply_argv_stderr_redirection_from_args(&[
            String::from("prog"),
            String::from("2>lc_argv_err2.txt"),
        ]);
        st.apply_argv_stderr_redirection_from_args(&[
            String::from("prog"),
            String::from("2>/nonexistent_redir_dir_999/err.txt"),
        ]);
        st.restore_redirected_stdio();
    });

    for (in_v, out_v, err_v) in [
        ("lc_in.txt", "lc_out.txt", "lc_err.txt"),
        ("/no_such_dir_999/in.txt", "+lc_out.txt", "+lc_err.txt"),
        (
            "lc_in.txt",
            "/no_such_dir_999/out.txt",
            "/no_such_dir_999/err.txt",
        ),
    ] {
        set_guest_env("COB_STDIN_FILE", in_v);
        set_guest_env("COB_STDOUT_FILE", out_v);
        set_guest_env("COB_STDERR_FILE", err_v);
        with_c_abi_state(coblang_rt::CAbiRuntimeState::apply_env_stdio_redirections);
        if in_v == "lc_in.txt" && out_v == "lc_out.txt" {
            let _l1 = try_read_wasi_redirected_stdin_line();
            let _l2 = try_read_wasi_redirected_stdin_line();
            let _ignored = HostStdoutWriter.write(b"OUT");
            let _ignored = HostStdoutWriter.flush();
            let _ignored = HostStderrWriter.write(b"ERR");
            let _ignored = HostStderrWriter.flush();
        }
    }
    unset_guest_env("COB_STDIN_FILE");
    unset_guest_env("COB_STDOUT_FILE");
    unset_guest_env("COB_STDERR_FILE");

    test_lifecycle_c_file_redirection_and_signals();
    test_lifecycle_broken_pipe_and_symbols();

    for p in [
        "lc_argv_err1.txt",
        "lc_argv_err2.txt",
        "lc_in.txt",
        "lc_out.txt",
        "lc_err.txt",
    ] {
        let _ignored = rt_pal::rt_fs_remove_file(Path::new(p));
    }
}

/// Exercises `cob_set_runtime_option` C `FILE *` redirections and `install_one_signal` / `restore_signal_handlers`.
pub(super) fn test_lifecycle_c_file_redirection_and_signals() {
    let _ignored = rt_pal::rt_fs_write(Path::new("lc_c_in.txt"), b"C1\nC2");
    #[cfg(target_os = "wasi")]
    // SAFETY: Opens and closes valid `wasi-libc` `FILE *` streams around `cob_set_runtime_option`.
    unsafe {
        unsafe extern "C" {
            /// Closes an open `wasi-libc` `FILE *`.
            ///
            /// # Arguments
            ///
            /// * `stream` - Open C stdio `FILE *` stream handle.
            fn fclose(stream: *mut c_void) -> c_int;
        }
        let fp_in = wasi_c_compat::__wrap_fopen(c"lc_c_in.txt".as_ptr(), c"r".as_ptr());
        let fp_out = wasi_c_compat::__wrap_fopen(c"lc_c_out.txt".as_ptr(), c"w".as_ptr());
        let fp_err = wasi_c_compat::__wrap_fopen(c"lc_c_err.txt".as_ptr(), c"w".as_ptr());
        cob_set_runtime_option(COB_SET_RUNTIME_STDIN_FILE, fp_in);
        cob_set_runtime_option(COB_SET_RUNTIME_STDOUT_FILE, fp_out);
        cob_set_runtime_option(COB_SET_RUNTIME_STDERR_FILE, fp_err);
        let _c1 = try_read_wasi_redirected_stdin_line();
        let _c2 = try_read_wasi_redirected_stdin_line();
        let _ignored = HostStdoutWriter.write(b"COUT");
        let _ignored = HostStdoutWriter.flush();
        let _ignored = HostStderrWriter.write(b"CERR");
        let _ignored = HostStderrWriter.flush();
        with_c_abi_state(coblang_rt::CAbiRuntimeState::restore_redirected_stdio);
        for fp in [fp_in, fp_out, fp_err] {
            if !fp.is_null() {
                let _ignored = fclose(fp);
            }
        }
    }
    #[cfg(target_os = "unknown")]
    // SAFETY: `FreestandingCFile` stack instances wrap live WASI file descriptors until `restore_redirected_stdio`.
    unsafe {
        set_guest_env("COB_STDIN_FILE", "lc_c_in.txt");
        set_guest_env("COB_STDOUT_FILE", "lc_c_out.txt");
        set_guest_env("COB_STDERR_FILE", "lc_c_err.txt");
        with_c_abi_state(coblang_rt::CAbiRuntimeState::apply_env_stdio_redirections);
        unset_guest_env("COB_STDIN_FILE");
        unset_guest_env("COB_STDOUT_FILE");
        unset_guest_env("COB_STDERR_FILE");

        let fd_in = coblang_rt::wasi_pal::coblang_rt_freestanding_open(
            c"lc_c_in.txt".as_ptr(),
            c"r".as_ptr(),
        );
        let fd_out = coblang_rt::wasi_pal::coblang_rt_freestanding_open(
            c"lc_c_out.txt".as_ptr(),
            c"w".as_ptr(),
        );
        let fd_err = coblang_rt::wasi_pal::coblang_rt_freestanding_open(
            c"lc_c_err.txt".as_ptr(),
            c"w".as_ptr(),
        );
        let mut cf_in = coblang_rt::wasi_pal::FreestandingCFile {
            fd: fd_in,
            eof_flag: 0,
            err_flag: 0,
            unget_byte: -1,
        };
        let mut cf_out = coblang_rt::wasi_pal::FreestandingCFile {
            fd: fd_out,
            eof_flag: 0,
            err_flag: 0,
            unget_byte: -1,
        };
        let mut cf_err = coblang_rt::wasi_pal::FreestandingCFile {
            fd: fd_err,
            eof_flag: 0,
            err_flag: 0,
            unget_byte: -1,
        };
        cob_set_runtime_option(COB_SET_RUNTIME_STDIN_FILE, (&raw mut cf_in).cast());
        cob_set_runtime_option(COB_SET_RUNTIME_STDOUT_FILE, (&raw mut cf_out).cast());
        cob_set_runtime_option(COB_SET_RUNTIME_STDERR_FILE, (&raw mut cf_err).cast());
        let _c1 = try_read_wasi_redirected_stdin_line();
        let _c2 = try_read_wasi_redirected_stdin_line();
        let _ignored = HostStdoutWriter.write(b"COUT");
        let _ignored = HostStdoutWriter.flush();
        let _ignored = HostStderrWriter.write(b"CERR");
        let _ignored = HostStderrWriter.flush();
        with_c_abi_state(coblang_rt::CAbiRuntimeState::restore_redirected_stdio);
        cob_set_runtime_option(COB_SET_RUNTIME_STDIN_FILE, (&raw mut cf_in).cast());
        with_c_abi_state(coblang_rt::CAbiRuntimeState::restore_redirected_stdio);
        let _ignored = coblang_rt::wasi_pal::coblang_rt_freestanding_close(fd_in);
        let _ignored = coblang_rt::wasi_pal::coblang_rt_freestanding_close(fd_out);
        let _ignored = coblang_rt::wasi_pal::coblang_rt_freestanding_close(fd_err);
    }
    for p in ["lc_c_in.txt", "lc_c_out.txt", "lc_c_err.txt"] {
        let _ignored = rt_pal::rt_fs_remove_file(Path::new(p));
    }

    let h_addr = cob_sig_handler as *const () as usize;
    with_c_abi_state(|st| {
        st.install_one_signal(-1, h_addr, 0);
        let _ignored = wasi_c_compat::signal(11, core::ptr::null_mut());
        st.install_one_signal(11, h_addr, 1);
        let _ignored = wasi_c_compat::signal(11, core::ptr::null_mut());
        st.install_one_signal(11, h_addr, 0);
        st.install_one_signal(11, h_addr, 0);
        st.install_one_signal(11, h_addr, 1);
        let _ignored = wasi_c_compat::signal(11, (dummy_user_sig_handler as *const ()).cast_mut());
        st.install_one_signal(11, h_addr, 1);
        st.restore_signal_handlers();
    });
}

/// Exercises `HostStdoutWriter` `BrokenPipe`/`SIGPIPE`, stderr tee no-ops, `COB_PRE_LOAD`, and `resolve_live_symbol_root_addr`.
pub(super) fn test_lifecycle_broken_pipe_and_symbols() {
    check(
        open_stderr_tee_pipe_with(2, std::io::pipe).is_none(),
        "stderr_tee_none",
    );
    start_exception_check_stderr_tee_with(std::io::pipe);

    // SAFETY: Valid NUL-terminated literals; `cob_enter_exception_check` intercepts unresolved call failure.
    unsafe {
        with_c_abi_state(|st| st.stop_run_exit_enabled = false);
        unset_guest_env("COB_PRE_LOAD");
        let _r0 = cob_resolve(c"UNRESOLVED_MOD_A".as_ptr());
        cob_enter_exception_check(core::ptr::null_mut(), None);
        let _c0 = cob_call_checked_inner(c"UNRESOLVED_MOD_A".as_ptr(), 0, core::ptr::null());

        set_guest_env("COB_PRE_LOAD", "   ");
        cob_enter_exception_check(core::ptr::null_mut(), None);
        let _c1 = cob_call_checked_inner(c"UNRESOLVED_MOD_B".as_ptr(), 0, core::ptr::null());

        set_guest_env("COB_PRE_LOAD", "some_preload");
        cob_enter_exception_check(core::ptr::null_mut(), None);
        let _c2 = cob_call_checked_inner(c"UNRESOLVED_MOD_C".as_ptr(), 0, core::ptr::null());

        coblang_rt_core::with_global_runtime(|rt| {
            rt.display_staging_mut().clear();
            rt.display_staging_mut().push_raw(b"COB_PRE_LOAD");
            rt.flush_display_to_env_target(
                coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentName,
            );
            rt.display_staging_mut().push_raw(b"rt_preload");
            rt.flush_display_to_env_target(
                coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentValue,
            );
        });
        cob_enter_exception_check(core::ptr::null_mut(), None);
        let _c3 = cob_call_checked_inner(c"UNRESOLVED_MOD_D".as_ptr(), 0, core::ptr::null());
        coblang_rt_core::with_global_runtime(|rt| {
            rt.display_staging_mut().clear();
            rt.display_staging_mut().push_raw(b"COB_PRE_LOAD");
            rt.flush_display_to_env_target(
                coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentName,
            );
            rt.flush_display_to_env_target(
                coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentValue,
            );
        });
        unset_guest_env("COB_PRE_LOAD");
    }

    let target_val = *b"1234";
    let valid_slot: usize = (&raw const target_val).addr();
    let null_slot: usize = 0;
    let oob_aligned = (usize::MAX - 15) & !(size_of::<usize>() - 1);
    with_c_abi_state(|st| {
        let mk_ent = |name: &str, kind: u8, base: usize| LiveSymbolEntry {
            name: String::from(name),
            ancestors: Vec::new(),
            root_kind: kind,
            base_addr: base,
            byte_offset: 0,
            elem_len: 4,
            anylen_addr: 0,
            occurs: Vec::new(),
            attr_meta: (COB_TYPE_NUMERIC_DISPLAY, 4, 0, 0),
        };
        st.registered_symbols.insert(
            String::from("WASM_SYM_MOD"),
            vec![
                mk_ent("VALID_PTR", 1, (&raw const valid_slot).addr()),
                mk_ent("NULL_PTR", 1, (&raw const null_slot).addr()),
                mk_ent("OOB_PTR", 1, oob_aligned),
                mk_ent("MISALIGNED_PTR", 1, 3),
                mk_ent("ZERO_BASE", 1, 0),
                mk_ent("STATIC_ITEM", 0, (&raw const target_val).addr() + 64),
            ],
        );
    });
    check(
        lookup_live_symbol_name_by_addr((&raw const target_val).addr(), 4).as_deref()
            == Some("VALID_PTR"),
        "live_sym_valid_ptr",
    );

    #[cfg(target_os = "unknown")]
    test_host_stdout_broken_pipe_vtable();
}

/// Exercises `HostStdoutWriter` zero-write `BrokenPipe`, WASI `EPIPE` (`64`), other error, and `COB_SIGNAL_REGIME=2`.
#[cfg(target_os = "unknown")]
pub(super) fn test_host_stdout_broken_pipe_vtable() {
    with_c_abi_state(|st| {
        st.stop_run_exit_enabled = false;
        st.reset();
    });
    set_virtual_stdio_enabled(false);

    let mut vt = coblang_rt::wasi_pal::default_wasi_syscall_vtable();
    vt.fd_write = mock_write_zero;
    coblang_rt::wasi_pal::with_wasi_syscall_vtable(vt, &mut || {
        unset_guest_env("COB_SIGNAL_REGIME");
        let _ignored = HostStdoutWriter.write(b"");
        check(
            HostStdoutWriter.write(b"X").is_err(),
            "stdout_zero_broken_pipe",
        );
    });

    vt.fd_write = mock_write_epipe;
    coblang_rt::wasi_pal::with_wasi_syscall_vtable(vt, &mut || {
        unset_guest_env("COB_SIGNAL_REGIME");
        check(HostStdoutWriter.write(b"X").is_err(), "stdout_epipe");
        set_guest_env("COB_SIGNAL_REGIME", "2");
        check(HostStdoutWriter.write(b"X").is_err(), "stdout_epipe_reg2");
        unset_guest_env("COB_SIGNAL_REGIME");
    });

    vt.fd_write = mock_rw_fail;
    coblang_rt::wasi_pal::with_wasi_syscall_vtable(vt, &mut || {
        check(HostStdoutWriter.write(b"X").is_err(), "stdout_ebadf");
    });
}
