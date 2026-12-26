//! Preopen PAL, console/screen, builtins, `X"91"`, and POSIX/WASI C compatibility guest cases.

use super::*;

/// Exercises `coblang_common`, `coblang_sort`, `coblang_fileio::storage`, and `coblang_dynload`.
pub(super) fn test_common_sort_storage_dynload() {
    for profile in [
        WasmFeatureProfile::Mvp,
        WasmFeatureProfile::ModernBaseline,
        WasmFeatureProfile::HighPerfSimdTailCall,
        WasmFeatureProfile::ThreadsSharedMem,
        WasmFeatureProfile::Memory64Simd,
    ] {
        let _fs = WasmFeatureSet::from_profile(profile);
    }

    let _pid = coblang_common::current_process_id_or_sandbox();
    set_guest_env("TMPDIR", "/tmp");
    check(
        coblang_common::temp_dir_or_wasi_fallback() == Path::new("/tmp"),
        "tmpdir_override",
    );
    unset_guest_env("TMPDIR");
    let _fallback_tmp = coblang_common::temp_dir_or_wasi_fallback();

    let _ts1 = coblang_common::current_unix_timestamp_utc();
    #[cfg(target_os = "unknown")]
    {
        coblang_common::register_host_unix_clock(None);
        let (sec_fb, _) = coblang_common::current_unix_timestamp_utc();
        check(sec_fb >= 0, "freestanding_fallback_clock");
        coblang_common::register_host_unix_clock(Some(
            coblang_rt::wasi_pal::clock_realtime_unix_timestamp,
        ));
    }

    if let Ok(bounds) = RecordLengthBounds::try_new(16, 16) {
        let sort_cfg = SortSessionConfig::new(bounds);
        check(sort_cfg.max_merge_fan_in() == 64, "sort_cfg");
    }

    test_wasip2_file_seek();
    test_dynload_wasm_paths();
}

/// Exercises `std::fs::File::seek_pos` on `wasm32-wasip2` (including `Start`, `End`, `Current`, and error paths).
#[cfg_attr(
    target_os = "unknown",
    expect(
        clippy::missing_const_for_fn,
        reason = "Performs `std::fs::File` I/O on WASI targets."
    )
)]
pub(super) fn test_wasip2_file_seek() {
    #[cfg(target_os = "wasi")]
    {
        use coblang_fileio::RandomAccessStream as _;
        let p = Path::new("storage_seek_test.bin");
        if let Ok(mut stream) = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(p)
        {
            let _ignored = stream.write_bytes(b"0123456789");
            let _ignored = stream.flush_bytes();
            check(
                stream.seek_pos(SeekFrom::Start(3)).ok() == Some(3),
                "seek_start",
            );
            check(
                stream.seek_pos(SeekFrom::Current(2)).ok() == Some(5),
                "seek_cur",
            );
            check(
                stream.seek_pos(SeekFrom::End(-2)).ok() == Some(8),
                "seek_end",
            );
        }
        let _ignored = rt_pal::rt_fs_remove_file(p);
    }

    #[cfg(all(target_os = "wasi", target_env = "p2"))]
    {
        use coblang_fileio::RandomAccessStream as _;
        use std::mem::ManuallyDrop;
        use std::os::fd::FromRawFd as _;

        // SAFETY: Wrapped in `ManuallyDrop` so `fd_close(9999)` is never invoked on drop.
        let mut bad_file = ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(9999) });
        check(
            bad_file.seek_pos(SeekFrom::Start(0)).is_err(),
            "p2_bad_seek_start",
        );
        check(
            bad_file.seek_pos(SeekFrom::End(0)).is_err(),
            "p2_bad_seek_end",
        );
        check(
            bad_file.seek_pos(SeekFrom::Current(0)).is_err(),
            "p2_bad_seek_cur",
        );
    }
}

/// Exercises `coblang_dynload` WebAssembly static TU resolution, `open_shared_object`, and `process_sandbox`.
pub(super) fn test_dynload_wasm_paths() {
    let mut cmd = Command::new("echo");
    process_sandbox::configure_isolated_command(&mut cmd);
    process_sandbox::send_group_sigkill_for_pid(42);
    process_sandbox::send_group_sigkill_for_pid(0);

    let cands = candidate_library_filenames("MYMOD");
    check(!cands.is_empty(), "candidate_library_filenames");

    register_static_tu_entry(
        "WASM_COV_STATIC_PROG",
        ResolvedEntrySymbol::from_fn(dummy_static_cobol_prog),
    );
    if let Some((handle, entry)) = resolve_in_current_process("WASM_COV_STATIC_PROG") {
        check(entry.call() == 7, "static_tu_call");
        check(
            handle.lookup_entry("WASM_COV_STATIC_PROG").is_none(),
            "lookup_entry_none",
        );
        check(
            handle.lookup_entry("BAD NAME!").is_none(),
            "lookup_entry_bad",
        );
        check(
            handle.lookup_cobol_entry("WASM_COV_STATIC_PROG").is_none(),
            "lookup_cobol_none",
        );
        check(
            handle.lookup_raw_c_symbol(c"cob_init").is_err(),
            "lookup_raw_c_symbol_err",
        );
        drop(handle);
    } else {
        check(false, "resolve_in_current_process_static");
    }

    let existing_so = Path::new("existing_dummy_mod.wasm");
    let _ignored = rt_pal::rt_fs_write(existing_so, b"\0asm\x01\x00\x00\x00");
    check(
        open_shared_object_global(existing_so).is_err(),
        "open_shared_existing_err",
    );
    check(
        open_shared_object_global(Path::new("missing_dummy_mod.wasm")).is_err(),
        "open_shared_missing_err",
    );
    check(
        preload_module_with_scope(
            "$PWD/existing_dummy_mod.$COB_MODULE_EXT",
            &[PathBuf::from(".")],
            SymbolVisibilityScope::Local,
        )
        .is_err(),
        "preload_placeholders",
    );
    let _ignored = rt_pal::rt_fs_remove_file(existing_so);
}

/// Exercises `coblang-rt-abi::lib` and `rt_pal` in preopened-directory mode.
pub(super) fn test_lib_and_rt_pal_preopen() {
    register_wasm_pre_exit_flush_hook(None);
    coblang_rt::run_wasm_pre_exit_flush_hook();
    register_wasm_pre_exit_flush_hook(Some(dummy_pre_exit_hook));

    // SAFETY: Valid single-element `argv` array and null `argv` call.
    unsafe {
        cob_init(0, core::ptr::null());
        let arg0 = c"wasm_cov_prog";
        let ptrs = [arg0.as_ptr()];
        cob_init(0, ptrs.as_ptr());
        cob_init(1, ptrs.as_ptr());
        cob_init(1, core::ptr::null());
    }
    set_wasm_guest_pid_override(TEST_RPC_PID);
    with_c_abi_state(|st| {
        st.stop_run_exit_enabled = false;
    });

    check(rt_pal::has_host_filesystem(), "has_host_fs_preopen");
    let probe = rt_pal::rt_pal_dynload_fs_probe();
    let p_short = Path::new("rt_pal_short.bin");
    let p_long = Path::new("rt_pal_long.bin");
    let p_bad_utf8 = Path::new("rt_pal_bad_utf8.bin");
    let _ignored = rt_pal::rt_fs_write(p_short, b"ab");
    let _ignored = rt_pal::rt_fs_write(p_long, b"abcd1234");
    let _ignored = rt_pal::rt_fs_write(p_bad_utf8, &[0xFF, 0xFE]);
    let _ignored = rt_pal::rt_fs_append(p_short, b"c");
    check(rt_pal::rt_fs_exists(p_short), "rt_fs_exists");
    check((probe.is_file)(p_short), "probe_is_file");
    check((probe.is_dir)(Path::new(".")), "probe_is_dir");
    check((probe.read_dir)(Path::new(".")).is_some(), "probe_read_dir");
    check((probe.read_prefix4)(p_short).is_none(), "prefix4_short");
    check(
        (probe.read_prefix4)(p_long) == Some(*b"abcd"),
        "prefix4_long",
    );
    check(
        (probe.read_prefix4)(Path::new("no_such_prefix4.bin")).is_none(),
        "prefix4_missing",
    );
    let _cwd = (probe.current_dir)();
    check(rt_pal::rt_fs_file_len(p_long) == Some(8), "rt_fs_file_len");
    check(
        rt_pal::rt_fs_read_to_string(p_long).is_ok(),
        "read_to_str_ok",
    );
    check(
        rt_pal::rt_fs_read_to_string(p_bad_utf8).is_err(),
        "read_to_str_bad",
    );
    let _ignored = rt_pal::rt_fs_set_len(p_long, 4);
    let p_ren = Path::new("rt_pal_renamed.bin");
    let p_cp = Path::new("rt_pal_copied.bin");
    let _ignored = rt_pal::rt_fs_rename(p_long, p_ren);
    let _ignored = rt_pal::rt_fs_copy(p_ren, p_cp);
    let _ignored = rt_pal::rt_fs_create_dir(Path::new("rt_pal_d1"));
    let _ignored = rt_pal::rt_fs_create_dir_all(Path::new("rt_pal_d1/sub"));
    let _ignored = rt_pal::rt_fs_remove_dir(Path::new("rt_pal_d1/sub"));
    let _ignored = rt_pal::rt_fs_remove_dir(Path::new("rt_pal_d1"));
    let _ignored = rt_pal::rt_fs_canonicalize_or_normalize(Path::new("rel_norm.txt"));
    let _ignored = rt_pal::rt_fs_canonicalize_or_normalize(Path::new("/abs_norm.txt"));
    let orig_cwd = rt_pal::rt_current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let _ignored = rt_pal::rt_set_current_dir(&orig_cwd);
    let _ms = rt_pal::rt_monotonic_ms();
    rt_pal::rt_sleep_ms(0);
    set_guest_env("COBLANG_RT_PAL_TMP_KEY", "1");
    check(
        rt_pal::rt_env_is_set("COBLANG_RT_PAL_TMP_KEY"),
        "rt_env_is_set_t",
    );
    unset_guest_env("COBLANG_RT_PAL_TMP_KEY");
    check(
        !rt_pal::rt_env_is_set("COBLANG_RT_PAL_TMP_KEY"),
        "rt_env_is_set_f",
    );
    let _args = rt_pal::rt_args();
    let _ignored = rt_pal::rt_fs_remove_file(p_short);
    let _ignored = rt_pal::rt_fs_remove_file(p_bad_utf8);
    let _ignored = rt_pal::rt_fs_remove_file(p_ren);
    let _ignored = rt_pal::rt_fs_remove_file(p_cp);
    test_rt_pal_stdio_streams();
}

/// Exercises `RtStdout`, `RtStderr`, `RtStdin`, and `RtLineStdinBufReader` across virtual and WASI stdio.
pub(super) fn test_rt_pal_stdio_streams() {
    set_virtual_stdio_enabled(true);
    feed_virtual_stdin_bytes(b"line1\nline2\n");
    let _ignored = rt_pal::rt_stdout().write(b"v_out");
    let _ignored = rt_pal::rt_stdout().flush();
    let _ignored = rt_pal::rt_stderr().write(b"v_err");
    let _ignored = rt_pal::rt_stderr().flush();
    check(
        rt_pal::rt_stdin().read(&mut []).ok() == Some(0),
        "stdin_empty",
    );
    let mut line_rdr = rt_pal::RtLineStdinBufReader::default();
    check(line_rdr.read(&mut []).ok() == Some(0), "line_rdr_empty");
    let mut two = [0_u8; 2];
    check(line_rdr.read(&mut two).ok() == Some(2), "line_rdr_partial");
    let rest_len = line_rdr.fill_buf().map_or(0, <[u8]>::len);
    line_rdr.consume(rest_len);
    let mut next_buf = [0_u8; 8];
    check(
        line_rdr.read(&mut next_buf).ok() == Some(6),
        "line_rdr_next",
    );

    set_virtual_stdio_enabled(false);
    let _ignored = rt_pal::rt_stdout().write(b"");
    let _ignored = rt_pal::rt_stdout().flush();
    let _ignored = rt_pal::rt_stderr().write(b"");
    let _ignored = rt_pal::rt_stderr().flush();
    let mut host_in_byte = [0_u8; 1];
    let _ignored = rt_pal::rt_stdin().read(&mut host_in_byte);
}

/// Exercises `m10_abi::coblang_rt_accept`, `cob_io_string_abi::cob_accept`, and `field_abi::flush_printer_payload`.
pub(super) fn test_accept_and_display_printer() {
    set_virtual_stdio_enabled(false);
    let redir_in = Path::new("accept_redir_in.txt");
    let _ignored = rt_pal::rt_fs_write(redir_in, b"HELLO\nWORLD\n");
    set_guest_env("COB_STDIN_FILE", "accept_redir_in.txt");
    // SAFETY: Valid local stack buffers for `CobField` and destination bytes.
    unsafe {
        cob_set_runtime_option(COB_SET_RUNTIME_RESCAN_ENV, core::ptr::null_mut());
        let rc1 = coblang_rt_accept(0, 1, core::ptr::null_mut(), 0, core::ptr::null(), 0);
        check(rc1 == 0, "m10_accept_redir");

        let attr = CobFieldAttr {
            field_type: COB_TYPE_ALPHANUMERIC,
            digits: 0,
            scale: 0,
            flags: 0,
            pic_ptr: core::ptr::null(),
        };
        let mut f_buf = [b' '; 8];
        let mut fld = CobField {
            size: f_buf.len(),
            data: f_buf.as_mut_ptr(),
            attr: &raw const attr,
        };
        cob_accept(&raw mut fld);
        with_c_abi_state(coblang_rt::CAbiRuntimeState::restore_redirected_stdio);
        unset_guest_env("COB_STDIN_FILE");

        let rc_date = coblang_rt_accept(1, 1, core::ptr::null_mut(), 0, core::ptr::null(), 0);
        check(rc_date == 0, "m10_accept_date");
        let rc_stdin = coblang_rt_accept(0, 1, core::ptr::null_mut(), 0, core::ptr::null(), 0);
        check(rc_stdin == 0, "m10_accept_host_stdin");
        cob_accept(&raw mut fld);
    }
    let _ignored = rt_pal::rt_fs_remove_file(redir_in);

    set_guest_env("COBLANG_WASM_HOST_RPC_DIR", ".coblang_host_rpc");
    set_guest_env("COB_DISPLAY_PRINT_PIPE", "lpr");
    // SAFETY: `b"PRN"` is a valid 3-byte slice.
    unsafe {
        stage_next_rpc_done(0, b"", b"");
        coblang_rt_disp_begin();
        coblang_rt_disp_push_raw(b"PRN".as_ptr(), 3);
        check(coblang_rt_disp_flush(2, 1) == 0, "printer_pipe_ok");

        stage_next_rpc_done(1, b"", b"");
        coblang_rt_disp_begin();
        coblang_rt_disp_push_raw(b"PRN".as_ptr(), 3);
        check(coblang_rt_disp_flush(2, 1) != 0, "printer_pipe_fail");

        advance_rpc_seq_for_timeout();
        coblang_rt_disp_begin();
        coblang_rt_disp_push_raw(b"PRN".as_ptr(), 3);
        let _ignored = coblang_rt_disp_flush(2, 1);
    }
    unset_guest_env("COB_DISPLAY_PRINT_PIPE");
    // SAFETY: `b"P"` is a valid 1-byte slice.
    unsafe {
        coblang_rt_disp_begin();
        coblang_rt_disp_push_raw(b"P".as_ptr(), 1);
        let _ignored = coblang_rt_disp_flush(2, 1);
    }
}

/// Exercises `m11_abi`, `m13_abi`, `cobol2023_abi`, and `screen_abi` WASM-specific paths.
pub(super) fn test_m11_m13_cobol2023_screen() {
    let local_byte = 42_u8;
    let valid_ptr = &raw const local_byte;
    let oob_ptr = core::ptr::with_exposed_provenance::<u8>(usize::MAX - 16);
    check(
        is_readable_memory_range(valid_ptr.addr(), 1),
        "m13_readable_valid",
    );
    check(
        !is_readable_memory_range(usize::MAX - 8, 4),
        "m13_readable_oob",
    );

    // SAFETY: Metadata slices are valid static literals; fatal signal exit is intercepted by `cob_enter_exception_check`.
    unsafe {
        let rc_ok = coblang_rt_check_based(
            valid_ptr,
            b"t.cob:1".as_ptr(),
            7,
            b"R".as_ptr(),
            1,
            b"I".as_ptr(),
            1,
        );
        check(rc_ok == 0, "check_based_ok");

        cob_enter_exception_check(core::ptr::null_mut(), None);
        let rc_oob = coblang_rt_check_based(
            oob_ptr,
            b"t.cob:2".as_ptr(),
            7,
            b"R".as_ptr(),
            1,
            b"I".as_ptr(),
            1,
        );
        check(rc_oob == 1, "check_based_oob");

        set_guest_env("COB_SIGNAL_REGIME", "0");
        let _prev = wasi_c_compat::signal(11, (cob_sig_handler as *const ()).cast_mut());
        cob_enter_exception_check(core::ptr::null_mut(), None);
        let rc_null_sig = coblang_rt_check_based(
            core::ptr::null(),
            b"t.cob:3".as_ptr(),
            7,
            b"R".as_ptr(),
            1,
            b"I".as_ptr(),
            1,
        );
        check(rc_null_sig == 1, "check_based_null_sig");

        let _prev2 = wasi_c_compat::signal(11, (wasi_c_compat::__SIG_IGN as *const ()).cast_mut());
        with_c_abi_state(|st| st.stop_run_exit_enabled = false);
        let rc_null_ign = coblang_rt_check_based(
            core::ptr::null(),
            b"t.cob:4".as_ptr(),
            7,
            b"R".as_ptr(),
            1,
            b"I".as_ptr(),
            1,
        );
        check(rc_null_ign == 1, "check_based_null_ign");
        unset_guest_env("COB_SIGNAL_REGIME");
    }

    // SAFETY: `dummy_async_task` is a valid zero-arg C-ABI function, and `h_join`/`done_cnt` are valid stack slots.
    unsafe {
        let h_det = coblang_rt_async_spawn_fn(Some(dummy_async_task), 1);
        check(h_det == 0, "async_detached");
        let h_join = coblang_rt_async_spawn_fn(Some(dummy_async_task), 0);
        let mut done_cnt = 0_i64;
        check(
            coblang_rt_async_wait(&raw const h_join, 1, 0, &raw mut done_cnt) == 0,
            "async_wait",
        );
        let _h_pending = coblang_rt_async_spawn_fn(Some(dummy_async_task), 0);
    }
    reset_cobol2023_runtime_state();
    test_screen_tty_and_poll();
}

/// Exercises `screen_abi::should_write_live_tty` and `screen_abi::poll_stdin_byte`.
pub(super) fn test_screen_tty_and_poll() {
    unset_guest_env("COBLANG_HEADLESS_PTY");
    unset_guest_env("TERM");
    let _t0 = should_write_live_tty(1, 0);
    set_guest_env("TERM", "   ");
    let _t1 = should_write_live_tty(1, 0);
    set_guest_env("TERM", "dumb");
    let _t2 = should_write_live_tty(1, 0);
    set_guest_env("TERM", "xterm-256color");
    check(should_write_live_tty(1, 0), "tty_xterm");
    unset_guest_env("TERM");

    set_virtual_stdio_enabled(false);
    let mut la = VecDeque::new();
    let _r_ok = poll_stdin_byte(0, &mut la, 0);
    while la.pop_front().is_some() {}
    let mut drain = [0_u8; 256];
    let _ignored = rt_pal::rt_stdin().read(&mut drain);
    let r_eof = poll_stdin_byte(0, &mut la, -1);
    check(matches!(r_eof, Some(Err(_))), "poll_stdin_eof");
    let r_err = poll_stdin_byte(9999, &mut la, -1);
    check(matches!(r_err, Some(Err(_))), "poll_stdin_bad_fd");

    #[cfg(target_os = "wasi")]
    {
        use std::os::fd::AsRawFd as _;
        let p_in = Path::new("wasi_poll_fd.txt");
        let _ignored = rt_pal::rt_fs_write(p_in, b"XY\n");
        if let Ok(f) = std::fs::File::open(p_in) {
            let mut f_la = VecDeque::new();
            let r_fd = poll_stdin_byte(f.as_raw_fd(), &mut f_la, -1);
            check(matches!(r_fd, Some(Ok(b'X'))), "poll_stdin_wasi_file_fd");
        }
        let _ignored = rt_pal::rt_fs_remove_file(p_in);
    }

    #[cfg(target_os = "unknown")]
    {
        let mut vt = coblang_rt::wasi_pal::default_wasi_syscall_vtable();
        vt.poll_oneoff = mock_poll_timeout;
        coblang_rt::wasi_pal::with_wasi_syscall_vtable(vt, &mut || {
            let mut empty_la = VecDeque::new();
            check(
                poll_stdin_byte(0, &mut empty_la, 1).is_none(),
                "poll_stdin_timeout",
            );
        });
    }
}

/// Exercises `cob_builtins_abi` (`SYSTEM`, `CBL_CHECK_FILE_EXIST`, `C_FILEINFO`, `sleep_duration_portable`, and `X"91"`).
pub(super) fn test_builtins_and_x91() {
    set_guest_env("COBLANG_WASM_HOST_RPC_DIR", ".coblang_host_rpc");
    // SAFETY: All pointer arguments reference valid NUL-terminated or fixed-size stack buffers.
    unsafe {
        stage_next_rpc_done(0, b"ok\n", b"err\n");
        check(SYSTEM(c"echo hi".as_ptr().cast()) == 0, "system_rpc_ok");
        advance_rpc_seq_for_timeout();
        check(
            SYSTEM(c"echo fail".as_ptr().cast()) == -1,
            "system_rpc_timeout",
        );

        let f_exist = Path::new("cbl_exist_test.dat");
        let _ignored = rt_pal::rt_fs_write(f_exist, b"12345");
        let mut details = [0_u8; 24];
        let mut info16 = [0_u8; 16];
        check(
            CBL_CHECK_FILE_EXIST(c"cbl_exist_test.dat".as_ptr().cast(), details.as_mut_ptr()) == 0,
            "cbl_exist_ok",
        );
        check(
            CBL_CHECK_FILE_EXIST(c"cbl_missing_999.dat".as_ptr().cast(), details.as_mut_ptr())
                == 35,
            "cbl_exist_missing",
        );
        check(
            C_FILEINFO(c"cbl_exist_test.dat".as_ptr().cast(), info16.as_mut_ptr()) == 0,
            "c_fileinfo_ok",
        );
        check(
            C_FILEINFO(c"cbl_missing_999.dat".as_ptr().cast(), info16.as_mut_ptr()) == 1,
            "c_fileinfo_missing",
        );
        let _ignored = rt_pal::rt_fs_remove_file(f_exist);

        unset_guest_env("COBLANG_SLEEP_SCALE_MS");
        set_guest_env("COB_SIGNAL_REGIME", "2");
        let _ignored = rt_pal::rt_fs_write(Path::new("_coblang_sigterm.req"), b"1");
        let zero_ns = 0_i64.to_be_bytes();
        let _ignored = coblang_rt::cob_builtins_abi::nanosleep_with_meta(zero_ns.as_ptr(), 8, true);
        let sub_ns = 500_i64.to_be_bytes();
        let _ignored = coblang_rt::cob_builtins_abi::nanosleep_with_meta(sub_ns.as_ptr(), 8, true);
        let two_ms_ns = 2_000_000_i64.to_be_bytes();
        let _ignored =
            coblang_rt::cob_builtins_abi::nanosleep_with_meta(two_ms_ns.as_ptr(), 8, true);
        let _ignored = C_SLEEP(b"0000".as_ptr());
        let _ignored = CBL_OC_NANOSLEEP(zero_ns.as_ptr());

        #[cfg(target_os = "unknown")]
        {
            SIGTERM_UNLINK_CALLS.store(0, Ordering::SeqCst);
            let mut vt = coblang_rt::wasi_pal::default_wasi_syscall_vtable();
            vt.path_unlink_file = mock_unlink_second;
            coblang_rt::wasi_pal::with_wasi_syscall_vtable(vt, &mut || {
                let _ignored =
                    coblang_rt::cob_builtins_abi::nanosleep_with_meta(zero_ns.as_ptr(), 8, true);
            });
        }
        unset_guest_env("COB_SIGNAL_REGIME");
    }
    test_x91_output_refresh();
    test_x91_input_armed_fstat();
}

/// Builds a minimal [`FileConnectorWireSpec`] for `fileio_abi` and `X"91"` tests.
///
/// # Arguments
///
/// * `fc_id` - Unique unit connector index.
/// * `org` - File organization.
/// * `assign` - Static/dynamic `ASSIGN TO` kind.
/// * `lock_mode` - Connector `LOCK MODE`.
/// * `sharing` - Optional connector `SHARING WITH` mode.
pub(super) fn make_wire_spec(
    fc_id: u32,
    org: HirFileOrganization,
    assign: WireAssignKind,
    lock_mode: HirFileLockMode,
    sharing: Option<HirFileSharingMode>,
) -> FileConnectorWireSpec {
    let pk = if org == HirFileOrganization::Indexed {
        vec![HirKeySegment {
            offset: 0,
            length: 4,
        }]
    } else {
        Vec::new()
    };
    FileConnectorWireSpec {
        identity: WireConnectorIdentity::UnitOwned {
            owner_unit: 99,
            owner_fc: fc_id,
        },
        file_name: format!("WF{fc_id}"),
        organization: org,
        access_mode: HirFileAccessMode::Sequential,
        optionality: HirFileOptionality::Optional,
        assign,
        record_format: HirRecordFormat::Fixed,
        min_record_bytes: 8,
        max_record_bytes: 8,
        relative_key_digits: 0,
        lock_mode,
        sharing_mode: sharing,
        padding_byte: b' ',
        print_mode: HirPrintAdvancingMode::RawBinary,
        collating_ranks: None,
        primary_key_segments: pk,
        alternate_keys: Vec::new(),
    }
}

/// Invokes `dispatch_x91_builtin` with `fun_code` against a `LINE SEQUENTIAL` `spec`.
///
/// # Arguments
///
/// * `fun_code` - `X"91"` function code (`46` or `47`).
/// * `spec` - Encoded connector wire spec.
/// * `fstat` - 2-byte `FILE STATUS` buffer.
pub(super) fn invoke_x91_ls_bridge(fun_code: u8, spec: &[u8], fstat: &mut [u8; 2]) {
    // SAFETY: `spec`, `fstat`, and `br` are valid stack allocations.
    unsafe {
        let mut res_b = 0_u8;
        let br = coblang_rt::cob_builtins_abi::CobX91FileBridge {
            magic: coblang_rt::cob_builtins_abi::COB_X91_FILE_BRIDGE_MAGIC,
            spec_ptr: spec.as_ptr(),
            spec_len: spec.len(),
            dyn_ptr: core::ptr::null(),
            dyn_len: 0,
            status_ptr: fstat.as_mut_ptr(),
            is_line_sequential: 1,
        };
        let args = [
            (&raw mut res_b).addr(),
            (&raw const fun_code).addr(),
            (&raw const br).addr(),
        ];
        let _ignored = dispatch_x91_builtin(&args, &[1, 1, size_of_val(&br)], &[1, 1, 0]);
    }
}

/// Exercises `inspect_open_x91_connector` across non-LS, closed-LS, `OUTPUT` offset 0, and `OUTPUT` offset > 0 connectors.
pub(super) fn test_x91_output_refresh() {
    let seq_spec = encode_file_connector_spec(&make_wire_spec(
        1,
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(String::from("x91_seq_other.dat")),
        HirFileLockMode::Default,
        None,
    ));
    let ls_other_spec = encode_file_connector_spec(&make_wire_spec(
        2,
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(String::from("x91_ls_other.txt")),
        HirFileLockMode::Default,
        None,
    ));
    let ls_out0 = encode_file_connector_spec(&make_wire_spec(
        3,
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(String::from("x91_ls_out0.txt")),
        HirFileLockMode::Default,
        None,
    ));
    let ls_out1 = encode_file_connector_spec(&make_wire_spec(
        4,
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(String::from("x91_ls_out1.txt")),
        HirFileLockMode::Default,
        None,
    ));
    let mut fstat = *b"00";
    for sp in [&seq_spec, &ls_other_spec, &ls_out0] {
        open_wire(sp, 1, 0, &mut fstat);
    }
    close_wire(&ls_other_spec, &mut fstat);
    // SAFETY: `fstat` and literal metadata slices are valid stack/static buffers.
    unsafe {
        arm_x91_bad_char_fstat(fstat.as_mut_ptr().addr(), -9999, 0);
        let _ignored = coblang_rt_check_based(
            fstat.as_ptr(),
            b"x:a".as_ptr(),
            3,
            b"S".as_ptr(),
            1,
            b"S".as_ptr(),
            1,
        );
    }
    fstat = *b"00";
    invoke_x91_ls_bridge(47, &ls_other_spec, &mut fstat);
    invoke_x91_ls_bridge(47, &ls_out0, &mut fstat);
    close_wire(&ls_out0, &mut fstat);

    open_wire(&ls_out1, 1, 0, &mut fstat);
    write_wire(&ls_out1, b"ABCDEFGH", &mut fstat);
    invoke_x91_ls_bridge(47, &ls_out1, &mut fstat);
    for sp in [&seq_spec, &ls_out1] {
        close_wire(sp, &mut fstat);
    }
    for p in [
        "x91_seq_other.dat",
        "x91_ls_other.txt",
        "x91_ls_out0.txt",
        "x91_ls_out1.txt",
    ] {
        let _ignored = rt_pal::rt_fs_remove_file(Path::new(p));
    }
}

/// Opens `spec` with `(mode, opt)` and zero `LINAGE` / `DECLARATIVES`.
///
/// # Arguments
///
/// * `spec` - Encoded connector wire spec.
/// * `mode` - Open mode (`0=Input`, `1=Output`, `2=Io`, `3=Extend`).
/// * `opt` - Open option code.
/// * `fstat` - 2-byte `FILE STATUS` buffer.
pub(super) fn open_wire(spec: &[u8], mode: i32, opt: i32, fstat: &mut [u8; 2]) {
    // SAFETY: `spec` and `fstat` are valid slices.
    unsafe {
        let _ignored = coblang_rt_file_open(
            spec.as_ptr(),
            spec.len(),
            core::ptr::null(),
            0,
            mode,
            opt,
            0,
            0,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
    }
}

/// Closes `spec` with standard disposition `0`.
///
/// # Arguments
///
/// * `spec` - Encoded connector wire spec.
/// * `fstat` - 2-byte `FILE STATUS` buffer.
pub(super) fn close_wire(spec: &[u8], fstat: &mut [u8; 2]) {
    // SAFETY: `spec` and `fstat` are valid slices.
    unsafe {
        let _ignored = coblang_rt_file_close(spec.as_ptr(), spec.len(), 0, fstat.as_mut_ptr(), 0);
    }
}

/// Writes `rec` to open `spec` (`rel_key = 1`).
///
/// # Arguments
///
/// * `spec` - Encoded connector wire spec.
/// * `rec` - Record payload bytes.
/// * `fstat` - 2-byte `FILE STATUS` buffer.
pub(super) fn write_wire(spec: &[u8], rec: &[u8], fstat: &mut [u8; 2]) {
    // SAFETY: `spec`, `rec`, and `fstat` are valid slices.
    unsafe {
        let _ignored = coblang_rt_file_write(
            spec.as_ptr(),
            spec.len(),
            rec.as_ptr(),
            rec.len(),
            0,
            0,
            1,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
    }
}

/// Reads next sequential record from open `spec` into `rec` with `lock_code`.
///
/// # Arguments
///
/// * `spec` - Encoded connector wire spec.
/// * `rec` - Mutable destination record slice.
/// * `lock_code` - Read lock policy (`0=Default`, `1=WithLock`).
/// * `fstat` - Optional 2-byte `FILE STATUS` buffer.
pub(super) fn read_wire(spec: &[u8], rec: &mut [u8], lock_code: i32, fstat: Option<&mut [u8; 2]>) {
    let st_ptr = fstat.map_or(core::ptr::null_mut(), |s| s.as_mut_ptr());
    // SAFETY: `spec`, `rec`, and `st_ptr` are valid slices/null.
    unsafe {
        let _ignored = coblang_rt_file_read(
            spec.as_ptr(),
            spec.len(),
            rec.as_mut_ptr(),
            rec.len(),
            0,
            0,
            core::ptr::null(),
            0,
            0,
            lock_code,
            0,
            st_ptr,
            0,
        );
    }
}

/// Exercises `X"91"` function 46 `INPUT` seek reopen (`cur_off > 0`) and `poll_armed_x91_bad_char_fstat`.
pub(super) fn test_x91_input_armed_fstat() {
    let ls_path = "x91_ls_test.txt";
    let _ignored = rt_pal::rt_fs_write(Path::new(ls_path), b"\x01BADLINE\n");
    let ls_spec = encode_file_connector_spec(&make_wire_spec(
        5,
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(String::from(ls_path)),
        HirFileLockMode::Default,
        None,
    ));
    let mut fstat = *b"00";
    let mut rec = [b' '; 8];
    open_wire(&ls_spec, 0, 0, &mut fstat);
    // SAFETY: All wire specs, record buffers, and `CobX91FileBridge` pointers are valid stack allocations.
    unsafe {
        let bridge = coblang_rt::cob_builtins_abi::CobX91FileBridge {
            magic: coblang_rt::cob_builtins_abi::COB_X91_FILE_BRIDGE_MAGIC,
            spec_ptr: ls_spec.as_ptr(),
            spec_len: ls_spec.len(),
            dyn_ptr: core::ptr::null(),
            dyn_len: 0,
            status_ptr: fstat.as_mut_ptr(),
            is_line_sequential: 1,
        };
        let mut res_code = 0_u8;
        let fun_46 = 46_u8;
        let x91_args = [
            (&raw mut res_code).addr(),
            (&raw const fun_46).addr(),
            (&raw const bridge).addr(),
        ];
        fstat = *b"00";
        let _ignored = dispatch_x91_builtin(&x91_args, &[1, 1, size_of_val(&bridge)], &[1, 1, 0]);
        let _ignored = coblang_rt_check_based(
            fstat.as_ptr(),
            b"x:0".as_ptr(),
            3,
            b"S".as_ptr(),
            1,
            b"S".as_ptr(),
            1,
        );
        check(&fstat == b"00", "x91_armed_not_yet");

        let _ignored = rt_pal::rt_fs_write(Path::new(ls_path), b"GOODLINE\nSECOND\n");
        read_wire(&ls_spec, &mut rec, 0, None);
        let _ignored = coblang_rt_check_based(
            fstat.as_ptr(),
            b"x:1".as_ptr(),
            3,
            b"S".as_ptr(),
            1,
            b"S".as_ptr(),
            1,
        );
        check(&fstat == b"71", "x91_armed_71_advance");

        let _ignored = dispatch_x91_builtin(&x91_args, &[1, 1, size_of_val(&bridge)], &[1, 1, 0]);

        fstat = *b"00";
        arm_x91_bad_char_fstat(fstat.as_mut_ptr().addr(), -9999, 0);
        let _ignored = coblang_rt_check_based(
            fstat.as_ptr(),
            b"x:3".as_ptr(),
            3,
            b"S".as_ptr(),
            1,
            b"S".as_ptr(),
            1,
        );
        check(&fstat == b"71", "x91_armed_71_closed");
    }
    close_wire(&ls_spec, &mut fstat);
    let _ignored = rt_pal::rt_fs_remove_file(Path::new(ls_path));
}

/// Exercises `cob_gcobol_posix_abi` and `wasi_c_compat` across WASI and freestanding targets.
pub(super) fn test_posix_and_wasi_c_compat() {
    let prev_vfs = coblang_rt::wasm_host_abi::is_memory_vfs_mode_active();
    set_force_memory_vfs_mode(true);
    coblang_fileio::global_memory_vfs().mount_file(Path::new("vfs_posix.txt"), b"hello");
    // SAFETY: All C strings and `CobPosixStatBuf` out-pointers are valid stack objects.
    unsafe {
        let mut st_buf = CobPosixStatBuf::default();
        check(
            posix_stat(
                c"vfs_posix.txt".as_ptr(),
                &raw mut st_buf,
                size_of::<CobPosixStatBuf>(),
            ) == 0,
            "posix_stat_vfs",
        );
        check(
            posix_stat(
                c"vfs_missing_999.txt".as_ptr(),
                &raw mut st_buf,
                size_of::<CobPosixStatBuf>(),
            ) == -1,
            "posix_stat_vfs_missing",
        );
        set_force_memory_vfs_mode(prev_vfs);

        #[cfg(not(target_os = "unknown"))]
        {
            let fd = posix_open(
                c"wasi_posix_io.txt".as_ptr(),
                COB_POSIX_O_CREAT | COB_POSIX_O_TRUNC | COB_POSIX_O_RDWR,
                0o644,
            );
            check(fd >= 1000, "posix_open_wasi");
            check(posix_write(fd, b"ABCD".as_ptr(), 4) == 4, "posix_write_vfd");
            check(posix_close(fd) == 0, "posix_close_vfd");
            let rfd = posix_open(c"wasi_posix_io.txt".as_ptr(), COB_POSIX_O_RDONLY, 0);
            let mut rbuf = [0_u8; 4];
            check(posix_read(rfd, rbuf.as_mut_ptr(), 4) == 4, "posix_read_vfd");
            check(posix_close(rfd) == 0, "posix_close_rfd");
            check(
                posix_stat(
                    c"wasi_posix_io.txt".as_ptr(),
                    &raw mut st_buf,
                    size_of::<CobPosixStatBuf>(),
                ) == 0,
                "posix_stat_wasi",
            );
            let _ignored = rt_pal::rt_fs_remove_file(Path::new("wasi_posix_io.txt"));
        }

        set_virtual_stdio_enabled(true);
        feed_virtual_stdin_bytes(b"Z");
        let mut one = [0_u8; 1];
        check(posix_read(0, one.as_mut_ptr(), 1) == 1, "posix_read_stdin");
        check(
            posix_read(9999, one.as_mut_ptr(), 1) == -1,
            "posix_read_bad",
        );
        check(posix_write(1, b"O".as_ptr(), 1) == 1, "posix_write_out");
        check(posix_write(2, b"E".as_ptr(), 1) == 1, "posix_write_err");
        check(posix_write(9999, b"X".as_ptr(), 1) == -1, "posix_write_bad");
        check(posix_close(9999) == -1, "posix_close_bad");
        set_virtual_stdio_enabled(false);

        #[cfg(target_os = "unknown")]
        {
            let mut vt = coblang_rt::wasi_pal::default_wasi_syscall_vtable();
            vt.fd_read = mock_rw_fail;
            vt.fd_write = mock_rw_fail;
            coblang_rt::wasi_pal::with_wasi_syscall_vtable(vt, &mut || {
                check(posix_read(0, one.as_mut_ptr(), 1) == -1, "posix_read_0_err");
                check(posix_write(1, b"O".as_ptr(), 1) == -1, "posix_write_1_err");
                check(posix_write(2, b"E".as_ptr(), 1) == -1, "posix_write_2_err");
            });
        }
    }

    test_hosted_globals_and_fork_rpc();
    test_wasi_c_compat_symbols();
}

/// Exercises hosted `errno`, stdio pointers, `TZ` globals, and `fork`/`waitpid` host RPC bridges.
pub(super) fn test_hosted_globals_and_fork_rpc() {
    check(!hosted_errno_ptr().is_null(), "hosted_errno_ptr");
    let stdio_fn = core::hint::black_box(hosted_stdio_ptr as fn(HostedStdioKind) -> *mut c_void);
    check(!stdio_fn(HostedStdioKind::Stdin).is_null(), "stdio_in");
    check(!stdio_fn(HostedStdioKind::Stdout).is_null(), "stdio_out");
    check(!stdio_fn(HostedStdioKind::Stderr).is_null(), "stdio_err");
    unset_guest_env("TZ");
    let _tz_unset = hosted_tz_globals();
    set_guest_env("TZ", "EST5EDT");
    let (tz_ptr, tz_sec, dst) = hosted_tz_globals();
    check(
        !tz_ptr.is_null() && tz_sec == 18_000 && dst == 1,
        "hosted_tz",
    );
    unset_guest_env("TZ");

    set_guest_env("COBLANG_WASM_HOST_RPC_DIR", ".coblang_host_rpc");
    stage_next_rpc_done(123, b"", b"");
    check(posix_fork_flushed() == 123, "fork_rpc_ok");
    stage_next_rpc_done(7 << 8, b"", b"");
    check(posix_waitpid_status(123) == 7, "waitpid_rpc_ok");
    stage_next_rpc_done(-1, b"", b"");
    check(posix_waitpid_status(123) == -1, "waitpid_rpc_neg");
    unset_guest_env("COBLANG_WASM_HOST_RPC_DIR");
    check(posix_fork_flushed() == -1, "fork_enosys");
    check(posix_waitpid_status(123) == -1, "waitpid_enosys");
    set_guest_env("COBLANG_WASM_HOST_RPC_DIR", ".coblang_host_rpc");
}

/// Exercises every function and branch in `cob_gcobol_posix_abi::wasi_c_compat`.
pub(super) fn test_wasi_c_compat_symbols() {
    wasi_c_compat::__SIG_IGN(15);
    wasi_c_compat::__SIG_ERR(15);
    let err_p = (wasi_c_compat::__SIG_ERR as *const ()).cast_mut();
    let ign_p = (wasi_c_compat::__SIG_IGN as *const ()).cast_mut();
    let max_p = core::ptr::with_exposed_provenance_mut::<()>(usize::MAX);
    check(
        core::ptr::eq(wasi_c_compat::signal(0, core::ptr::null_mut()), err_p),
        "sig_0",
    );
    check(
        core::ptr::eq(wasi_c_compat::signal(65, core::ptr::null_mut()), err_p),
        "sig_65",
    );
    check(
        core::ptr::eq(wasi_c_compat::signal(15, err_p), err_p),
        "sig_err_in",
    );
    check(
        core::ptr::eq(wasi_c_compat::signal(15, max_p), err_p),
        "sig_max_in",
    );

    let _old1 = wasi_c_compat::signal(15, ign_p);
    check(wasi_c_compat::raise(0) == -1, "raise_0");
    check(wasi_c_compat::raise(65) == -1, "raise_65");
    check(wasi_c_compat::raise(15) == 0, "raise_ign");

    let user_p = (dummy_user_sig_handler as *const ()).cast_mut();
    let _old2 = wasi_c_compat::signal(15, user_p);
    check(wasi_c_compat::raise(15) == 0, "raise_custom");

    with_c_abi_state(|st| st.stop_run_exit_enabled = false);
    let _old3 = wasi_c_compat::signal(15, core::ptr::null_mut());
    check(wasi_c_compat::raise(15) == 0, "raise_dfl_nonexit");
    posix_exit(0);

    let open_handle = wasi_c_compat::dlopen(core::ptr::null(), 0);
    let ns_open_handle = wasi_c_compat::dlmopen(0, core::ptr::null(), 0);
    check(
        !open_handle.is_null() && !ns_open_handle.is_null(),
        "dlopen_dlmopen",
    );
    check(wasi_c_compat::dlerror().is_null(), "dlerror");
    // SAFETY: All symbol pointers are NUL-terminated literals; thread pointers are valid stack slots.
    unsafe {
        check(
            wasi_c_compat::dlsym(open_handle, core::ptr::null()).is_null(),
            "dlsym_null",
        );
        for sym in [
            c"cob_init",
            c"cob_init_nomain",
            c"cob_resolve",
            c"cob_tidy",
            c"cob_stop_run",
            c"cob_call",
            c"SYSTEM",
            c"NO_SUCH_SYM_999",
        ] {
            let _p = wasi_c_compat::dlsym(open_handle, sym.as_ptr());
        }
        check(wasi_c_compat::dlclose(open_handle) == 0, "dlclose");

        let mut tid = 0_usize;
        let token = 0x1234_usize as *mut c_void;
        check(
            wasi_c_compat::pthread_create(
                core::ptr::null_mut(),
                core::ptr::null(),
                Some(dummy_pthread_start),
                token,
            ) == 22,
            "pthread_null_out",
        );
        check(
            wasi_c_compat::pthread_create(&raw mut tid, core::ptr::null(), None, token) == 22,
            "pthread_none_fn",
        );
        check(
            wasi_c_compat::pthread_create(
                &raw mut tid,
                core::ptr::null(),
                Some(dummy_pthread_start),
                token,
            ) == 0,
            "pthread_ok",
        );
        let mut joined: *mut c_void = core::ptr::null_mut();
        check(
            wasi_c_compat::pthread_join(tid, &raw mut joined) == 0,
            "pthread_join_out",
        );
        check(joined == token, "pthread_retval");
        check(
            wasi_c_compat::pthread_join(99999, core::ptr::null_mut()) == 0,
            "pthread_join_null",
        );

        #[cfg(target_os = "wasi")]
        test_wasi_wrap_fopen();
    }
}

/// Exercises `wasi_c_compat::__wrap_fopen` across read/write/append and error mappings on `target_os = "wasi"`.
///
/// # Safety
///
/// Invokes `wasi-libc` `fclose` only on non-null streams opened by `__wrap_fopen`.
#[cfg(target_os = "wasi")]
pub(super) unsafe fn test_wasi_wrap_fopen() {
    unsafe extern "C" {
        /// Closes an open `wasi-libc` `FILE *`.
        ///
        /// # Arguments
        ///
        /// * `stream` - Open C stdio `FILE *` stream handle.
        fn fclose(stream: *mut c_void) -> c_int;
    }
    // SAFETY: Validated C strings and `fclose` on non-null `FILE *` handles.
    unsafe {
        check(
            wasi_c_compat::__wrap_fopen(core::ptr::null(), c"r".as_ptr()).is_null(),
            "fopen_null_path",
        );
        check(
            wasi_c_compat::__wrap_fopen(c"f.txt".as_ptr(), core::ptr::null()).is_null(),
            "fopen_null_mode",
        );
        for mode in [c"w", c"w+", c"a", c"r", c"r+"] {
            let fp = wasi_c_compat::__wrap_fopen(c"wrap_fopen_test.txt".as_ptr(), mode.as_ptr());
            check(!fp.is_null(), "fopen_ok");
            if !fp.is_null() {
                let _ignored = fclose(fp);
            }
        }
        check(
            wasi_c_compat::__wrap_fopen(c"wrap_missing_999.txt".as_ptr(), c"r".as_ptr()).is_null(),
            "fopen_enoent",
        );
        let _ignored = rt_pal::rt_fs_create_dir(Path::new("wrap_dir_tmp"));
        let _ignored = wasi_c_compat::__wrap_fopen(c"wrap_dir_tmp".as_ptr(), c"w".as_ptr());
        let _ignored = rt_pal::rt_fs_remove_dir(Path::new("wrap_dir_tmp"));
        let _ignored = rt_pal::rt_fs_remove_file(Path::new("wrap_fopen_test.txt"));
    }
}
