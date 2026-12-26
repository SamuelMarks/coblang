//! Freestanding VFS storage backend, directory listing, C stdio, and heap guest cases.

use super::*;

/// Exercises `fs_read_dir` pagination/edge cases and fault-injected `fs_read`, `wasi_fd_write_all`, and `fs_set_len`.
pub(super) fn test_readdir_and_mock_fs_edges() {
    let _ignored = wasi_pal::fs_create_dir(Path::new("wp_rdir"));
    let _ignored = wasi_pal::fs_write(Path::new("wp_rdir/a.txt"), b"a");
    check(wasi_pal::fs_read_dir(Path::new(".")).is_ok(), "readdir_dot");
    check(
        wasi_pal::fs_read_dir(Path::new("wp_rdir")).is_ok(),
        "readdir_sub",
    );
    check(
        wasi_pal::fs_read_dir(Path::new("wp_no_such_dir")).is_err(),
        "readdir_open_err",
    );
    let _ignored = wasi_pal::fs_remove_file(Path::new("wp_rdir/a.txt"));
    let _ignored = wasi_pal::fs_remove_dir(Path::new("wp_rdir"));

    let _ignored = wasi_pal::fs_create_dir(Path::new("wp_mock_dir"));
    MOCK_STEP.store(0, Ordering::SeqCst);
    let mut vt = default_wasi_syscall_vtable();
    vt.fd_readdir = mock_readdir;
    with_wasi_syscall_vtable(vt, &mut || {
        let list = wasi_pal::fs_read_dir(Path::new(".")).unwrap_or_default();
        check(list.len() == 1, "mock_readdir_multipage");
        let list2 = wasi_pal::fs_read_dir(Path::new(".")).unwrap_or_default();
        check(list2.is_empty(), "mock_readdir_short_end");
        check(
            wasi_pal::fs_read_dir(Path::new("wp_mock_dir")).is_err(),
            "mock_readdir_err_close_after",
        );
    });
    let _ignored = wasi_pal::fs_remove_dir(Path::new("wp_mock_dir"));

    MOCK_STEP.store(0, Ordering::SeqCst);
    let mut wvt = default_wasi_syscall_vtable();
    wvt.fd_write = mock_short_write;
    with_wasi_syscall_vtable(wvt, &mut || {
        check(
            wasi_pal::wasi_fd_write_all(1, b"ABCD").is_ok(),
            "short_write_ok",
        );
        check(
            wasi_pal::wasi_fd_write_all(1, b"XY").is_err(),
            "write_zero_err",
        );
    });

    let tmp_f = Path::new("wp_mid_read.bin");
    let _ignored = wasi_pal::fs_write(tmp_f, b"hello");
    let mut ovt = default_wasi_syscall_vtable();
    ovt.path_open = mock_open_err;
    with_wasi_syscall_vtable(ovt, &mut || {
        check(
            (coblang_rt::rt_pal::rt_pal_dynload_fs_probe().read_prefix4)(tmp_f).is_none(),
            "prefix4_open_err",
        );
    });
    MOCK_STEP.store(0, Ordering::SeqCst);
    let mut rvt = default_wasi_syscall_vtable();
    rvt.fd_filestat_get = mock_fstat_fail;
    rvt.fd_read = mock_read_then_err;
    rvt.fd_filestat_set_size = mock_set_size_err;
    with_wasi_syscall_vtable(rvt, &mut || {
        check(wasi_pal::fs_read(tmp_f).is_err(), "fs_read_mid_err");
        check(
            wasi_pal::fs_set_len(tmp_f, 32).is_err(),
            "fs_set_len_syscall_err",
        );
    });
    let _ignored = wasi_pal::fs_remove_file(tmp_f);
}

/// Exercises `host_args`, `load_host_environ_map`, `set_env`/`unset_env`, clocks, sleeps, and `poll_fd_read_ready`.
pub(super) fn test_args_env_clock_and_poll() {
    let mut vt = default_wasi_syscall_vtable();
    vt.args_sizes_get = mock_sizes;
    vt.args_get = mock_get;
    MOCK_STEP.store(0, Ordering::SeqCst);
    with_wasi_syscall_vtable(vt, &mut || {
        for _ in 0..5 {
            let _a = wasi_pal::host_args();
        }
    });

    vt = default_wasi_syscall_vtable();
    vt.environ_sizes_get = mock_sizes;
    vt.environ_get = mock_get;
    MOCK_STEP.store(0, Ordering::SeqCst);
    with_wasi_syscall_vtable(vt, &mut || {
        for _ in 0..4 {
            let _m = wasi_pal::probe_host_environ_for_test();
        }
        let m = wasi_pal::probe_host_environ_for_test();
        check(m.get("A") == Some(&Some(String::from("1"))), "mock_env_a");
    });

    wasi_pal::set_env("", "x");
    wasi_pal::set_env("BAD=KEY", "x");
    wasi_pal::set_env("BAD\0KEY", "x");
    wasi_pal::set_env("GOOD_WASI_KEY", "val");
    check(
        wasi_pal::env_var("GOOD_WASI_KEY").as_deref() == Some("val"),
        "env_set_ok",
    );
    wasi_pal::unset_env("GOOD_WASI_KEY");
    check(wasi_pal::env_var("GOOD_WASI_KEY").is_none(), "env_unset_ok");

    wasi_pal::sleep_ms(0);
    let _rt = wasi_pal::clock_realtime_unix_timestamp();
    let _mm = wasi_pal::monotonic_ms();

    let mut cvt = default_wasi_syscall_vtable();
    cvt.clock_time_get = mock_clock_err;
    cvt.poll_oneoff = mock_poll_all;
    MOCK_STEP.store(0, Ordering::SeqCst);
    with_wasi_syscall_vtable(cvt, &mut || {
        check(wasi_pal::clock_ns(0) == 0, "clock_err_zero");
        check(!wasi_pal::poll_fd_read_ready(0, 5), "poll_rc_err");
        check(!wasi_pal::poll_fd_read_ready(0, 5), "poll_timer_ev");
        check(!wasi_pal::poll_fd_read_ready(0, -1), "poll_fd_err_ev");
        check(wasi_pal::poll_fd_read_ready(0, 0), "poll_fd_ready_ok");
    });
}

/// Exercises `WasiStdoutWriter`, `WasiStderrWriter`, `WasiStdinReader`, `WasiPalVfs`, `HostFsDelegate`, and `StorageBackend`.
pub(super) fn test_vfs_and_storage_backend() {
    let _ignored = WasiStdoutWriter.write(b"");
    let _ignored = WasiStdoutWriter.flush();
    let _ignored = WasiStderrWriter.write(b"");
    let _ignored = WasiStderrWriter.flush();
    let mut z = [];
    let _ignored = WasiStdinReader.read(&mut z);

    let mut vfs = WasiPalVfs;
    core::hint::black_box(
        <WasiPalVfs as coblang_fileio::VirtualFsBackend>::reset_all as fn(&WasiPalVfs),
    )(&vfs);
    let _wb = core::hint::black_box(
        <WasiPalVfs as coblang_fileio::StorageBackend>::default_write_buffering
            as fn(&WasiPalVfs) -> coblang_fileio::BackendWriteBuffering,
    )(&vfs);
    vfs.mount_file(Path::new(""), b"");
    vfs.mount_file(Path::new("vfs_root_f.bin"), b"012345");
    vfs.mount_file(Path::new("vfs_sub_d/nested.bin"), b"ABCDEF");
    check(vfs.file_exists(Path::new("vfs_root_f.bin")), "vfs_exists");
    check(
        vfs.path_exists(Path::new("vfs_root_f.bin")) == FilePresence::Present,
        "sb_pres",
    );
    check(
        vfs.path_exists(Path::new("vfs_absent.bin")) == FilePresence::Absent,
        "sb_abs",
    );
    check(
        vfs.file_len(Path::new("vfs_root_f.bin")) == Some(6),
        "vfs_len",
    );
    check(
        vfs.read_file(Path::new("vfs_root_f.bin")).is_some(),
        "vfs_read",
    );

    let mut at_buf = [0_u8; 8];
    check(
        vfs.read_at(Path::new("vfs_root_f.bin"), 2, &mut at_buf)
            .ok()
            == Some(4),
        "read_at_eof",
    );
    let mut exact2 = [0_u8; 2];
    check(
        vfs.read_at(Path::new("vfs_root_f.bin"), 1, &mut exact2)
            .ok()
            == Some(2),
        "read_at_full",
    );
    check(
        vfs.read_at(Path::new("vfs_absent.bin"), 0, &mut exact2)
            .is_err(),
        "read_at_open_err",
    );
    check(
        vfs.read_at(Path::new("vfs_root_f.bin"), u64::MAX, &mut exact2)
            .is_err(),
        "read_at_seek_err",
    );

    let mut evt =
        core::hint::black_box(default_wasi_syscall_vtable as fn() -> wasi_pal::WasiSyscallVtable)();
    evt.fd_read = mock_read_eio;
    with_wasi_syscall_vtable(evt, &mut || {
        check(
            vfs.read_at(Path::new("vfs_root_f.bin"), 0, &mut exact2)
                .is_err(),
            "read_at_read_err",
        );
    });

    test_vfs_mutation_and_listing(vfs);
    test_storage_backend_open_streams(&mut vfs);
}

/// Exercises `WasiPalVfs` `write_at`, `append_bytes`, `truncate_file`, `rename_file`, and `list_dir`.
///
/// # Arguments
///
/// * `vfs` - `WasiPalVfs` backend instance.
pub(super) fn test_vfs_mutation_and_listing(vfs: WasiPalVfs) {
    check(
        vfs.write_at(Path::new("vfs_root_f.bin"), 1, b"XY").is_ok(),
        "write_at_ok",
    );
    check(
        vfs.write_at(Path::new("/no_dir_999/f"), 0, b"X").is_err(),
        "write_at_open_err",
    );
    check(
        vfs.write_at(Path::new("vfs_root_f.bin"), u64::MAX, b"X")
            .is_err(),
        "write_at_seek_err",
    );
    check(
        vfs.append_bytes(Path::new("vfs_root_f.bin"), b"!").is_ok(),
        "vfs_append",
    );
    check(
        vfs.truncate_file(Path::new("vfs_root_f.bin"), 3).is_ok(),
        "vfs_trunc",
    );
    check(
        vfs.rename_file(Path::new("vfs_root_f.bin"), Path::new("vfs_ren_f.bin"))
            .is_ok(),
        "vfs_ren",
    );
    check(
        !vfs.list_dir(Path::new("vfs_sub_d")).is_empty(),
        "vfs_list_ok",
    );
    check(
        vfs.list_dir(Path::new("vfs_no_such_dir")).is_empty(),
        "vfs_list_err",
    );
}

/// Exercises `WasiPalVfs` `HostFsDelegate::open_host_stream`, `StorageBackend::open_stream`, and cleanup.
///
/// # Arguments
///
/// * `vfs` - Mutable `WasiPalVfs` backend instance.
pub(super) fn test_storage_backend_open_streams(vfs: &mut WasiPalVfs) {
    check(
        vfs.open_stream(Path::new("vfs_sub_d"), StorageOpenRequest::ReadOnly)
            .is_err(),
        "open_stream_isdir",
    );
    check(
        vfs.open_stream(Path::new("vfs_no_file_999"), StorageOpenRequest::ReadOnly)
            .is_err(),
        "open_stream_missing",
    );
    for req in [
        StorageOpenRequest::CreateTruncateWrite,
        StorageOpenRequest::CreateTruncateReadWrite,
        StorageOpenRequest::ReadWriteCreate,
        StorageOpenRequest::ReadWriteExisting,
        StorageOpenRequest::ReadOnly,
        StorageOpenRequest::AppendExisting,
        StorageOpenRequest::AppendCreate,
    ] {
        if let Ok(mut s) = vfs.open_host_stream(Path::new("vfs_ren_f.bin"), req) {
            if !matches!(req, StorageOpenRequest::ReadOnly) {
                let _ignored = s.write_bytes(b"Z");
            }
            let mut b1 = [0_u8; 1];
            let _ignored = s.seek_pos(SeekFrom::Start(0));
            let _ignored = s.read_bytes(&mut b1);
            let _ignored = s.flush_bytes();
        }
    }
    check(
        vfs.unlink_file(Path::new("vfs_sub_d/nested.bin")).is_ok(),
        "vfs_unlink",
    );
    let _ignored = wasi_pal::fs_remove_dir(Path::new("vfs_sub_d"));
    check(
        vfs.remove_path(Path::new("vfs_ren_f.bin")).is_ok(),
        "sb_remove",
    );
}

/// Exercises freestanding C `errno`, `stdio`, `invoke_main`, `open/read/write/seek/close`, `rename/unlink`, and `getenv`.
pub(super) fn test_freestanding_c_stdio_and_fs() {
    check(!wasi_pal::__errno_location().is_null(), "c_errno_loc");
    for idx in [0, 1, 2, 99] {
        let ptr = wasi_pal::coblang_rt_freestanding_stdio_stream(idx);
        check((idx <= 2) != ptr.is_null(), "c_stdio_stream");
    }
    // SAFETY: All pointers and C strings obey C-ABI contracts.
    unsafe {
        check(
            wasi_pal::coblang_rt_freestanding_invoke_main(None) == 0,
            "invoke_none",
        );
        check(
            wasi_pal::coblang_rt_freestanding_invoke_main(Some(dummy_c_main)) == 42,
            "invoke_real_args",
        );
        let mut vt = default_wasi_syscall_vtable();
        vt.args_sizes_get = mock_no_args;
        with_wasi_syscall_vtable(vt, &mut || {
            check(
                wasi_pal::coblang_rt_freestanding_invoke_main(Some(dummy_c_main)) == 42,
                "invoke_empty_args",
            );
        });

        check(
            wasi_pal::coblang_rt_freestanding_open(core::ptr::null(), c"r".as_ptr()) == -1,
            "c_open_null_path",
        );
        check(
            wasi_pal::coblang_rt_freestanding_open(c"x".as_ptr(), core::ptr::null()) == -1,
            "c_open_null_mode",
        );
        for m in [c"w", c"a", c"r+", c"r"] {
            let fd = wasi_pal::coblang_rt_freestanding_open(c"c_ffi_f.bin".as_ptr(), m.as_ptr());
            check(fd >= 3, "c_open_modes");
            if m.to_bytes() == b"w" {
                check(
                    wasi_pal::coblang_rt_freestanding_write(fd, b"HELLO".as_ptr(), 5) == 5,
                    "c_write_file",
                );
            }
            check(
                wasi_pal::coblang_rt_freestanding_seek(fd, 0, 0) >= 0,
                "c_seek_set",
            );
            check(
                wasi_pal::coblang_rt_freestanding_seek(fd, 0, 1) >= 0,
                "c_seek_cur",
            );
            check(
                wasi_pal::coblang_rt_freestanding_seek(fd, 0, 2) >= 0,
                "c_seek_end",
            );
            check(
                wasi_pal::coblang_rt_freestanding_seek(fd, -1, 0) == -1,
                "c_seek_neg",
            );
            check(
                wasi_pal::coblang_rt_freestanding_seek(fd, 0, 99) == -1,
                "c_seek_bad_w",
            );
            let mut rb = [0_u8; 2];
            let _ignored = wasi_pal::coblang_rt_freestanding_seek(fd, 0, 0);
            let _ignored = wasi_pal::coblang_rt_freestanding_read(fd, rb.as_mut_ptr(), 2);
            let _ignored = wasi_pal::coblang_rt_freestanding_close(fd);
        }
        check(
            wasi_pal::coblang_rt_freestanding_open(c"c_no_file_999".as_ptr(), c"r".as_ptr()) == -1,
            "c_open_missing",
        );
        check(
            wasi_pal::coblang_rt_freestanding_seek(9999, 0, 1) == -1,
            "c_seek_bad_fd",
        );
    }
    test_freestanding_c_rw_and_env();
}

/// Exercises freestanding C `read`/`write` edge cases, `rename`, `unlink`, and `getenv`.
pub(super) fn test_freestanding_c_rw_and_env() {
    // SAFETY: All pointers and C strings obey C-ABI contracts.
    unsafe {
        check(
            wasi_pal::coblang_rt_freestanding_read(0, core::ptr::null_mut(), 0) == 0,
            "c_read_zero",
        );
        check(
            wasi_pal::coblang_rt_freestanding_read(0, core::ptr::null_mut(), 4) == -1,
            "c_read_null",
        );
        let mut b1 = [0_u8; 1];
        check(
            wasi_pal::coblang_rt_freestanding_read(9999, b1.as_mut_ptr(), 1) == -1,
            "c_read_bad_fd",
        );
        check(
            wasi_pal::coblang_rt_freestanding_write(1, core::ptr::null(), 0) == 0,
            "c_write_zero",
        );
        check(
            wasi_pal::coblang_rt_freestanding_write(1, core::ptr::null(), 4) == -1,
            "c_write_null",
        );
        check(
            wasi_pal::coblang_rt_freestanding_write(9999, b"X".as_ptr(), 1) == -1,
            "c_write_bad_fd",
        );

        coblang_rt::set_virtual_stdio_enabled(true);
        coblang_rt::feed_virtual_stdin_bytes(b"Q");
        check(
            wasi_pal::coblang_rt_freestanding_read(0, b1.as_mut_ptr(), 1) == 1,
            "c_read_virt",
        );
        check(
            wasi_pal::coblang_rt_freestanding_write(1, b"A".as_ptr(), 1) == 1,
            "c_write_virt_1",
        );
        check(
            wasi_pal::coblang_rt_freestanding_write(2, b"B".as_ptr(), 1) == 1,
            "c_write_virt_2",
        );
        check(
            wasi_pal::coblang_rt_freestanding_write(9999, b"C".as_ptr(), 1) == -1,
            "c_write_virt_other",
        );
        coblang_rt::set_virtual_stdio_enabled(false);
        let mut r0_vt = default_wasi_syscall_vtable();
        r0_vt.fd_read = mock_read_eio;
        with_wasi_syscall_vtable(r0_vt, &mut || {
            check(
                wasi_pal::coblang_rt_freestanding_read(0, b1.as_mut_ptr(), 1) == -1,
                "c_read_0_host_err",
            );
        });
    }
    test_freestanding_c_rename_unlink_getenv();
}

/// Exercises freestanding C `rename`, `unlink`, and `getenv` entrypoints.
pub(super) fn test_freestanding_c_rename_unlink_getenv() {
    // SAFETY: All pointers and C strings obey C-ABI contracts.
    unsafe {
        check(
            wasi_pal::coblang_rt_freestanding_rename(core::ptr::null(), c"b".as_ptr()) == -1,
            "c_ren_null1",
        );
        check(
            wasi_pal::coblang_rt_freestanding_rename(c"a".as_ptr(), core::ptr::null()) == -1,
            "c_ren_null2",
        );
        check(
            wasi_pal::coblang_rt_freestanding_rename(
                c"c_ffi_f.bin".as_ptr(),
                c"c_ffi_f2.bin".as_ptr(),
            ) == 0,
            "c_ren_ok",
        );
        check(
            wasi_pal::coblang_rt_freestanding_rename(c"c_no_src_999".as_ptr(), c"c_dst".as_ptr())
                == -1,
            "c_ren_err",
        );

        check(
            wasi_pal::coblang_rt_freestanding_unlink(core::ptr::null()) == -1,
            "c_unlink_null",
        );
        check(
            wasi_pal::coblang_rt_freestanding_unlink(c"c_ffi_f2.bin".as_ptr()) == 0,
            "c_unlink_ok",
        );
        check(
            wasi_pal::coblang_rt_freestanding_unlink(c"c_ffi_f2.bin".as_ptr()) == -1,
            "c_unlink_err",
        );

        check(
            wasi_pal::coblang_rt_freestanding_getenv(core::ptr::null()).is_null(),
            "c_getenv_null",
        );
        check(
            wasi_pal::coblang_rt_freestanding_getenv(c"NO_SUCH_C_ENV_999".as_ptr()).is_null(),
            "c_getenv_miss",
        );
        wasi_pal::set_env("C_GETENV_KEY", "hello_c");
        let p1 = wasi_pal::coblang_rt_freestanding_getenv(c"C_GETENV_KEY".as_ptr());
        let p2 = wasi_pal::coblang_rt_freestanding_getenv(c"C_GETENV_KEY".as_ptr());
        check(!p1.is_null() && p1 == p2, "c_getenv_cached");
    }
}

/// Exercises `coblang_rt_freestanding_c_{malloc,calloc,realloc,free}` across valid, zero, overflow, layout, and OOM paths.
pub(super) fn test_freestanding_c_heap() {
    let too_big_for_max_mem: usize = 256 * 1024 * 1024;
    let layout_overflow: usize = isize::MAX as usize;
    // SAFETY: Pointers passed to `realloc`/`free` were allocated by `coblang_rt_freestanding_c_*`.
    unsafe {
        wasi_pal::coblang_rt_freestanding_c_free(core::ptr::null_mut());

        check(
            wasi_pal::coblang_rt_freestanding_c_malloc(usize::MAX).is_null(),
            "malloc_add_ovf",
        );
        check(
            wasi_pal::coblang_rt_freestanding_c_malloc(layout_overflow).is_null(),
            "malloc_layout_err",
        );
        check(
            wasi_pal::coblang_rt_freestanding_c_malloc(too_big_for_max_mem).is_null(),
            "malloc_oom_null",
        );

        check(
            wasi_pal::coblang_rt_freestanding_c_calloc(usize::MAX, 2).is_null(),
            "calloc_mul_ovf",
        );
        check(
            wasi_pal::coblang_rt_freestanding_c_calloc(1, usize::MAX).is_null(),
            "calloc_add_ovf",
        );
        check(
            wasi_pal::coblang_rt_freestanding_c_calloc(1, layout_overflow).is_null(),
            "calloc_layout_err",
        );
        check(
            wasi_pal::coblang_rt_freestanding_c_calloc(1, too_big_for_max_mem).is_null(),
            "calloc_oom_null",
        );

        let m0 = wasi_pal::coblang_rt_freestanding_c_malloc(0);
        check(!m0.is_null(), "malloc_0");
        let r_ovf = wasi_pal::coblang_rt_freestanding_c_realloc(m0, usize::MAX);
        check(r_ovf.is_null(), "realloc_add_ovf");
        let r_oom = wasi_pal::coblang_rt_freestanding_c_realloc(m0, too_big_for_max_mem);
        check(r_oom.is_null(), "realloc_oom_null");
        let r_grow = wasi_pal::coblang_rt_freestanding_c_realloc(m0, 64);
        check(!r_grow.is_null(), "realloc_grow");
        let r_free = wasi_pal::coblang_rt_freestanding_c_realloc(r_grow, 0);
        check(r_free.is_null(), "realloc_zero_frees");

        let c_blk = wasi_pal::coblang_rt_freestanding_c_calloc(4, 8);
        check(!c_blk.is_null(), "calloc_ok");
        wasi_pal::coblang_rt_freestanding_c_free(c_blk);

        let r_from_null = wasi_pal::coblang_rt_freestanding_c_realloc(core::ptr::null_mut(), 32);
        check(!r_from_null.is_null(), "realloc_null");
        wasi_pal::coblang_rt_freestanding_c_free(r_from_null);
    }
}
