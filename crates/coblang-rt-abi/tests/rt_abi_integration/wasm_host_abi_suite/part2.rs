//! Split test slice `part2` for `wasm_host_abi_suite`.

use super::*;

/// Exercises `init_wasm_fork_replay_from_env`, `try_wasm_host_rpc_fork`, and fork-replay I/O suppression.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_rpc_fork_replay_and_parent_coverage() -> Result<()> {
    use coblang_rt::field_abi::flush_staged_display_to;
    use coblang_rt::wasm_host_abi::{
        active_wasm_guest_pid, drain_completed_wasm_fork_stdio, init_wasm_fork_replay_from_env,
        is_wasm_fork_replay_io_suppressed, set_wasm_guest_pid_override, try_wasm_host_rpc_fork,
    };

    let _guard = lock_wasm_host_test();
    set_force_memory_vfs_mode(false);
    MOCK_HOST_ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    coblang_common::register_host_env_lookup(Some(lookup_mock_host_env));

    let dir = make_wasm_suite_temp_dir("rpc_fork")?;
    let bad_file = dir.join("bad_rpc_file");
    std::fs::write(&bad_file, b"x")?;
    let bad_file_s = bad_file.to_string_lossy().into_owned();
    let rpc_dir = dir.join("rpc");
    std::fs::create_dir_all(&rpc_dir)?;
    let rpc_dir_s = rpc_dir.to_string_lossy().into_owned();

    assert!(try_wasm_host_rpc_fork().is_none());
    set_mock_host_env("COBLANG_WASM_HOST_RPC_DIR", Some("   "));
    assert!(try_wasm_host_rpc_fork().is_none());
    set_mock_host_env("COBLANG_WASM_HOST_RPC_DIR", Some(&bad_file_s));
    assert!(try_wasm_host_rpc_fork().is_none());

    set_mock_host_env("COBLANG_WASM_HOST_RPC_DIR", Some(&rpc_dir_s));
    let worker = spawn_mock_rpc_responder(
        rpc_dir,
        vec![
            b"0\n\n\n".to_vec(),
            b"444\n\n\n".to_vec(),
            b"555\n\n\n".to_vec(),
        ],
    );
    init_wasm_fork_replay_from_env();
    assert!(!is_wasm_fork_replay_io_suppressed());
    assert_eq!(try_wasm_host_rpc_fork(), None);
    assert_eq!(try_wasm_host_rpc_fork(), Some(444));

    set_mock_host_env("COBLANG_WASM_FORK_TARGET_SEQ", Some("2"));
    set_mock_host_env("COBLANG_WASM_FORK_PARENT_PID", Some("0"));
    init_wasm_fork_replay_from_env();
    assert!(is_wasm_fork_replay_io_suppressed());

    set_mock_host_env("COBLANG_WASM_FORK_PARENT_PID", Some("888"));
    init_wasm_fork_replay_from_env();
    assert_eq!(active_wasm_guest_pid(), 888);
    let (mut out_w, mut err_w) = (Vec::new(), Vec::new());
    assert_eq!(flush_staged_display_to(0, 1, &mut out_w, &mut err_w), 0);
    drain_completed_wasm_fork_stdio();
    assert_eq!(try_wasm_host_rpc_fork(), Some(555));
    assert_eq!(try_wasm_host_rpc_fork(), Some(0));
    assert!(!is_wasm_fork_replay_io_suppressed());
    let _ignored = worker.join();

    coblang_common::register_host_env_lookup(None);
    set_wasm_guest_pid_override(0);
    let _ignored = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `drain_completed_wasm_fork_stdio` sidecar discovery, rename failure, malformed payloads, and draining.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Reads drained virtual stdout/stderr via `coblang_rt_wasm_take_*`."
)]
fn wasm_drain_completed_fork_stdio_coverage() -> Result<()> {
    use coblang_rt::wasm_host_abi::drain_completed_wasm_fork_stdio;

    let _guard = lock_wasm_host_test();
    set_force_memory_vfs_mode(false);
    reset_virtual_stdio_buffers();
    set_virtual_stdio_enabled(true);
    MOCK_HOST_ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    coblang_common::register_host_env_lookup(Some(lookup_mock_host_env));

    drain_completed_wasm_fork_stdio();
    set_mock_host_env("COBLANG_WASM_HOST_RPC_DIR", Some("   "));
    drain_completed_wasm_fork_stdio();
    set_mock_host_env(
        "COBLANG_WASM_HOST_RPC_DIR",
        Some("/definitely/missing/rpc_drain_999"),
    );
    drain_completed_wasm_fork_stdio();

    let dir = make_wasm_suite_temp_dir("drain_stdio")?;
    std::fs::write(dir.join("other.done"), b"61\n62\n")?;
    std::fs::write(dir.join("fork_stdio_1.txt"), b"61\n62\n")?;
    std::fs::write(dir.join("fork_stdio_2.done"), b"61\n62\n")?;
    let blocking_claim = dir.join("fork_stdio_2.drain");
    std::fs::create_dir_all(&blocking_claim)?;
    std::fs::write(blocking_claim.join("keep"), b"x")?;
    std::fs::write(dir.join("fork_stdio_3.done"), [0xFF_u8, 0xFE_u8])?;
    std::fs::write(dir.join("fork_stdio_4.done"), b"\n\n")?;
    std::fs::write(dir.join("fork_stdio_5.done"), b"zz\nzz\n")?;
    std::fs::write(dir.join("fork_stdio_6.done"), b"6f7574\n657272\n")?;

    let dir_s = dir.to_string_lossy().into_owned();
    set_mock_host_env("COBLANG_WASM_HOST_RPC_DIR", Some(&dir_s));
    drain_completed_wasm_fork_stdio();

    let mut out_buf = [0_u8; 16];
    let mut err_buf = [0_u8; 16];
    let (mut out_n, mut err_n) = (0_u64, 0_u64);
    // SAFETY: Stack buffers and length slots are valid writable storage.
    unsafe {
        assert_eq!(
            coblang_rt_wasm_take_stdout(out_buf.as_mut_ptr(), 16, &raw mut out_n),
            0
        );
        assert_eq!(
            coblang_rt_wasm_take_stderr(err_buf.as_mut_ptr(), 16, &raw mut err_n),
            0
        );
    }
    assert_eq!(out_buf.get(..3), Some(b"out".as_slice()));
    assert_eq!(err_buf.get(..3), Some(b"err".as_slice()));

    coblang_common::register_host_env_lookup(None);
    set_virtual_stdio_enabled(false);
    reset_virtual_stdio_buffers();
    let _ignored = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `with_wasm_fs_lock_table`, `acquire_wasm_fs_flock_in`, `try_acquire_wasm_fs_record_lock_in`, and lock purging.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_fs_lock_table_flock_and_record_locks_coverage() -> Result<()> {
    use coblang_rt::wasm_host_abi::{
        acquire_wasm_fs_flock_in, normalize_wasm_lock_key, purge_current_pid_wasm_fs_locks_in,
        release_wasm_fs_flock_in, release_wasm_fs_record_lock_in, set_wasm_host_spin_limits,
        try_acquire_wasm_fs_record_lock_in,
    };
    use std::path::Path;

    let _guard = lock_wasm_host_test();
    set_force_memory_vfs_mode(false);
    assert_eq!(
        normalize_wasm_lock_key(Path::new("./rec.dat")),
        normalize_wasm_lock_key(Path::new("rec.dat"))
    );

    let dir = make_wasm_suite_temp_dir("fs_locks")?;
    let bad_root = dir.join("bad_root_file");
    std::fs::write(&bad_root, b"x")?;
    assert!(acquire_wasm_fs_flock_in(&bad_root, "k", true).is_none());

    let lock_root = dir.join("locks");
    std::fs::create_dir_all(lock_root.join(".mtx"))?;
    let malformed = "\nF\tk1\nF\tk1\tbadpid\t1\t1\nF\tk1\t99\nF\tk1\t99\tbadtok\t1\nF\tk1\t99\t1\n";
    std::fs::write(lock_root.join("locks.tsv"), malformed)?;

    set_wasm_host_spin_limits(2, 2);
    coblang_rt::wasm_host_abi::set_wasm_guest_pid_override(101);
    let t_sh1 = acquire_wasm_fs_flock_in(&lock_root, "k_sh", false);
    assert!(t_sh1.is_some());
    let t_sh2 = acquire_wasm_fs_flock_in(&lock_root, "k_sh", false);
    assert!(t_sh2.is_some());
    assert!(acquire_wasm_fs_flock_in(&lock_root, "k_sh", true).is_none());
    let t_ex = acquire_wasm_fs_flock_in(&lock_root, "k_ex", true);
    assert!(t_ex.is_some());
    assert!(acquire_wasm_fs_flock_in(&lock_root, "k_ex", false).is_none());

    release_wasm_fs_flock_in(&lock_root, 0);
    release_wasm_fs_flock_in(&lock_root, t_sh1.unwrap_or(0));

    let data_p = Path::new("table.dat");
    assert!(try_acquire_wasm_fs_record_lock_in(
        &lock_root, data_p, 10, false
    ));
    assert!(try_acquire_wasm_fs_record_lock_in(
        &lock_root, data_p, 10, false
    ));
    assert!(try_acquire_wasm_fs_record_lock_in(
        &lock_root, data_p, 10, true
    ));

    coblang_rt::wasm_host_abi::set_wasm_guest_pid_override(202);
    assert!(!try_acquire_wasm_fs_record_lock_in(
        &lock_root, data_p, 10, false
    ));
    assert!(try_acquire_wasm_fs_record_lock_in(
        &lock_root, data_p, 20, false
    ));

    coblang_rt::wasm_host_abi::set_wasm_guest_pid_override(101);
    assert!(try_acquire_wasm_fs_record_lock_in(
        &lock_root, data_p, 20, false
    ));
    assert!(!try_acquire_wasm_fs_record_lock_in(
        &lock_root, data_p, 20, true
    ));
    release_wasm_fs_record_lock_in(&lock_root, data_p, 10);
    release_wasm_fs_flock_in(&lock_root, t_sh2.unwrap_or(0));

    purge_current_pid_wasm_fs_locks_in(Path::new("/definitely/missing/lock_dir_999"));
    purge_current_pid_wasm_fs_locks_in(&lock_root);
    coblang_rt::wasm_host_abi::set_wasm_guest_pid_override(202);
    assert!(try_acquire_wasm_fs_record_lock_in(
        &lock_root, data_p, 10, true
    ));
    purge_current_pid_wasm_fs_locks_in(&lock_root);

    coblang_rt::wasm_host_abi::set_wasm_guest_pid_override(0);
    set_wasm_host_spin_limits(60_000, 5_000);
    let _ignored = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `rt_pal` virtual stdio, `MemoryVfs` & native filesystem helpers, and `notify_headless_pty_accept_ready`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary filesystem operations fail.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn rt_pal_virtual_stdio_vfs_and_screen_headless_coverage() -> Result<()> {
    use coblang_rt::rt_pal::{
        rt_fs_append, rt_fs_canonicalize_or_normalize, rt_fs_copy, rt_fs_create_dir,
        rt_fs_create_dir_all, rt_fs_file_len, rt_fs_is_dir, rt_fs_read_dir, rt_fs_read_to_string,
        rt_fs_remove_dir, rt_fs_remove_file, rt_fs_rename, rt_fs_set_len, rt_fs_write, rt_stderr,
        rt_stdin, rt_stdout,
    };
    use coblang_rt::screen_abi::notify_headless_pty_accept_ready;
    use std::path::Path;

    let _guard = lock_wasm_host_test();
    set_virtual_stdio_enabled(false);
    assert_eq!(rt_stdin().read(&mut [])?, 0);

    reset_virtual_stdio_buffers();
    set_virtual_stdio_enabled(true);
    assert_eq!(rt_stdout().write(b"vo")?, 2);
    rt_stdout().flush()?;
    assert_eq!(rt_stderr().write(b"ve")?, 2);
    rt_stderr().flush()?;

    MOCK_HOST_ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    coblang_common::register_host_env_lookup(Some(lookup_mock_host_env));
    set_mock_host_env("COBLANG_HEADLESS_PTY", Some("1"));
    let mut lookahead = std::collections::VecDeque::from(*b"A");
    notify_headless_pty_accept_ready(-1, &mut lookahead);
    lookahead.clear();
    notify_headless_pty_accept_ready(-1, &mut lookahead);
    assert_eq!(lookahead, std::collections::VecDeque::new());
    coblang_rt::feed_virtual_stdin_bytes(b"Z");
    notify_headless_pty_accept_ready(-1, &mut lookahead);
    assert_eq!(lookahead.pop_front(), Some(b'Z'));
    coblang_common::register_host_env_lookup(None);
    set_virtual_stdio_enabled(false);
    reset_virtual_stdio_buffers();

    coblang_rt_vfs_reset();
    set_force_memory_vfs_mode(true);
    let dir = make_wasm_suite_temp_dir("rt_pal_vfs")?;
    assert!(rt_fs_is_dir(Path::new(".")));
    assert!(rt_fs_is_dir(&dir));
    assert!(!rt_fs_is_dir(Path::new("no_such_vfs_dir_999")));
    rt_fs_create_dir(Path::new("vdir"))?;
    rt_fs_create_dir_all(Path::new("vdir/a/b"))?;
    rt_fs_remove_dir(Path::new("vdir/a/b"))?;
    rt_fs_write(Path::new("vf.txt"), b"hi")?;
    rt_fs_append(Path::new("vf.txt"), b"!")?;
    assert_eq!(rt_fs_file_len(Path::new("vf.txt")), Some(3));
    rt_fs_set_len(Path::new("vf.txt"), 2)?;
    assert_eq!(rt_fs_copy(Path::new("vf.txt"), Path::new("vf2.txt"))?, 2);
    assert!(rt_fs_copy(Path::new("missing_vfs"), Path::new("vf3.txt")).is_err());
    rt_fs_rename(Path::new("vf2.txt"), Path::new("vf_ren.txt"))?;
    assert!(rt_fs_rename(Path::new("missing_vfs"), Path::new("x")).is_err());
    rt_fs_remove_file(Path::new("vf_ren.txt"))?;
    assert!(rt_fs_remove_file(Path::new("missing_vfs")).is_err());
    assert!(rt_fs_append(Path::new("vf.txt/child"), b"x").is_err());
    assert!(rt_fs_set_len(Path::new("vf.txt/child"), 4).is_err());
    rt_fs_write(Path::new("bad_utf8.bin"), &[0xFF, 0xFE])?;
    assert!(rt_fs_read_to_string(Path::new("bad_utf8.bin")).is_err());

    set_force_memory_vfs_mode(false);
    coblang_rt_vfs_reset();
    let nested = dir.join("a/b");
    rt_fs_create_dir_all(&nested)?;
    std::fs::write(dir.join("child.txt"), b"ok")?;
    assert_ne!(rt_fs_read_dir(&dir)?.len(), 0);
    assert!(rt_fs_read_dir(&dir.join("missing_sub")).is_err());
    assert!(!rt_fs_canonicalize_or_normalize(&dir).as_os_str().is_empty());
    assert!(
        !rt_fs_canonicalize_or_normalize(Path::new("/definitely/missing/canon_999"))
            .as_os_str()
            .is_empty()
    );
    let _ignored = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `CBL_OPEN_FILE` missing-file hints and `CBL_CREATE_FILE`/`CBL_WRITE_FILE`/`CBL_READ_FILE` in `MemoryVfs` mode.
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
    reason = "Exercises `CBL_*_FILE` C-ABI byte-stream entrypoints in `MemoryVfs` mode."
)]
fn cbl_byte_stream_memory_vfs_rw_coverage() -> Result<()> {
    use coblang_rt::CBL_OPEN_FILE;

    let _guard = lock_wasm_host_test();
    coblang_rt_vfs_reset();
    set_force_memory_vfs_mode(true);
    // SAFETY: Stack buffers and NUL-terminated filenames remain valid throughout every call.
    unsafe {
        let mut h = [0_u8; 4];
        let (read_only_mode, zero) = (1_u8, 0_u8);
        let miss = c"missing_vfs_cbl.dat";
        assert_eq!(
            CBL_OPEN_FILE(
                miss.as_ptr().cast(),
                &raw const read_only_mode,
                &raw const zero,
                &raw const zero,
                h.as_mut_ptr()
            ),
            35
        );
        let miss_b = b"missing_vfs_cbl.dat";
        let args = [
            miss_b.as_ptr() as usize,
            (&raw const read_only_mode) as usize,
            (&raw const zero) as usize,
            (&raw const zero) as usize,
            h.as_mut_ptr() as usize,
        ];
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "CBL_OPEN_FILE",
                &args,
                &[miss_b.len(), 1, 1, 1, 4],
                &[0, 0, 0, 0, 0],
            ),
            Some(0x0d39)
        );
    }
    set_force_memory_vfs_mode(false);
    coblang_rt_vfs_reset();
    core::hint::black_box(Ok(()))
}

/// Exercises `CBL_CREATE_FILE`, `CBL_WRITE_FILE`, and `CBL_READ_FILE` append, size query, and EOF paths in `MemoryVfs` mode.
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
    reason = "Exercises `CBL_*_FILE` C-ABI byte-stream entrypoints in `MemoryVfs` mode."
)]
fn cbl_byte_stream_memory_vfs_create_write_read_coverage() -> Result<()> {
    use coblang_rt::{CBL_CLOSE_FILE, CBL_CREATE_FILE, CBL_READ_FILE, CBL_WRITE_FILE};

    let _guard = lock_wasm_host_test();
    coblang_rt_vfs_reset();
    set_force_memory_vfs_mode(true);
    // SAFETY: Stack buffers and NUL-terminated filenames remain valid throughout every call.
    unsafe {
        let mut h = [0_u8; 4];
        let (mode_rw, zero, f128) = (3_u8, 0_u8, 128_u8);
        let vname = c"vfs_cbl_ok.dat";
        assert_eq!(
            CBL_CREATE_FILE(
                vname.as_ptr().cast(),
                &raw const mode_rw,
                &raw const zero,
                &raw const zero,
                h.as_mut_ptr()
            ),
            0
        );
        let (off0, off_eof) = (0_u64.to_ne_bytes(), 16_u64.to_ne_bytes());
        let (cnt4, cnt0) = (4_u32.to_ne_bytes(), 0_u32.to_ne_bytes());
        assert_eq!(
            CBL_WRITE_FILE(
                h.as_ptr(),
                off0.as_ptr(),
                cnt4.as_ptr(),
                &raw const zero,
                b"ABCD".as_ptr()
            ),
            0
        );
        assert_eq!(
            CBL_WRITE_FILE(
                h.as_ptr(),
                off0.as_ptr(),
                cnt4.as_ptr(),
                &raw const f128,
                b"EFGH".as_ptr()
            ),
            0
        );
        let (mut sz_out, mut rcnt, mut rbuf) = ([0_u8; 8], cnt4, [0_u8; 4]);
        assert_eq!(
            CBL_READ_FILE(
                h.as_ptr(),
                sz_out.as_mut_ptr(),
                rcnt.as_mut_ptr(),
                &raw const f128,
                ptr::null_mut()
            ),
            0
        );
        assert_eq!(u64::from_ne_bytes(sz_out), 8);
        assert_eq!(
            CBL_READ_FILE(
                h.as_ptr(),
                off0.as_ptr(),
                rcnt.as_mut_ptr(),
                &raw const zero,
                rbuf.as_mut_ptr()
            ),
            0
        );
        assert_eq!(
            CBL_READ_FILE(
                h.as_ptr(),
                off_eof.as_ptr(),
                rcnt.as_mut_ptr(),
                &raw const zero,
                rbuf.as_mut_ptr()
            ),
            10
        );
        assert_eq!(
            CBL_WRITE_FILE(
                h.as_ptr(),
                off0.as_ptr(),
                cnt0.as_ptr(),
                &raw const zero,
                ptr::null()
            ),
            0
        );
        assert_eq!(CBL_CLOSE_FILE(h.as_ptr()), 0);
    }
    set_force_memory_vfs_mode(false);
    coblang_rt_vfs_reset();
    core::hint::black_box(Ok(()))
}

/// Exercises `CBL_READ_FILE` and `CBL_WRITE_FILE` read-only, unlinked, and ancestor-conflict error branches in `MemoryVfs` mode.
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
    reason = "Exercises `CBL_*_FILE` error branches in `MemoryVfs` mode."
)]
fn cbl_byte_stream_memory_vfs_error_coverage() -> Result<()> {
    use coblang_rt::{
        CBL_CLOSE_FILE, CBL_CREATE_FILE, CBL_OPEN_FILE, CBL_READ_FILE, CBL_WRITE_FILE,
    };

    let _guard = lock_wasm_host_test();
    coblang_rt_vfs_reset();
    set_force_memory_vfs_mode(true);
    // SAFETY: Stack buffers and NUL-terminated filenames remain valid throughout every call.
    unsafe {
        let (mut h, mut h_ro) = ([0_u8; 4], [0_u8; 4]);
        let (read_only_mode, mode_rw, zero) = (1_u8, 3_u8, 0_u8);
        let off0 = 0_u64.to_ne_bytes();
        let (mut rcnt, cnt0) = (4_u32.to_ne_bytes(), 0_u32.to_ne_bytes());
        let mut rbuf = [0_u8; 4];
        let vname = c"vfs_cbl_ro.dat";
        assert_eq!(
            CBL_CREATE_FILE(
                vname.as_ptr().cast(),
                &raw const mode_rw,
                &raw const zero,
                &raw const zero,
                h.as_mut_ptr()
            ),
            0
        );
        assert_eq!(CBL_CLOSE_FILE(h.as_ptr()), 0);
        assert_eq!(
            CBL_OPEN_FILE(
                vname.as_ptr().cast(),
                &raw const read_only_mode,
                &raw const zero,
                &raw const zero,
                h_ro.as_mut_ptr()
            ),
            0
        );
        assert_eq!(
            CBL_WRITE_FILE(
                h_ro.as_ptr(),
                off0.as_ptr(),
                rcnt.as_ptr(),
                &raw const zero,
                b"WXYZ".as_ptr()
            ),
            30
        );
        assert_eq!(coblang_rt_vfs_unlink(b"vfs_cbl_ro.dat".as_ptr(), 14), 0);
        assert_eq!(
            CBL_READ_FILE(
                h_ro.as_ptr(),
                off0.as_ptr(),
                rcnt.as_mut_ptr(),
                &raw const zero,
                rbuf.as_mut_ptr()
            ),
            30
        );
        assert_eq!(CBL_CLOSE_FILE(h_ro.as_ptr()), 0);

        let anc_child = c"anc_cbl/sub.dat";
        assert_eq!(
            CBL_CREATE_FILE(
                anc_child.as_ptr().cast(),
                &raw const mode_rw,
                &raw const zero,
                &raw const zero,
                h.as_mut_ptr()
            ),
            0
        );
        assert_eq!(coblang_rt_vfs_unlink(b"anc_cbl/sub.dat".as_ptr(), 15), 0);
        assert_eq!(
            coblang_rt_vfs_mount_file(b"anc_cbl".as_ptr(), 7, b"x".as_ptr(), 1),
            0
        );
        assert_eq!(
            CBL_WRITE_FILE(
                h.as_ptr(),
                off0.as_ptr(),
                cnt0.as_ptr(),
                &raw const zero,
                ptr::null()
            ),
            30
        );
        assert_eq!(
            CBL_WRITE_FILE(
                h.as_ptr(),
                off0.as_ptr(),
                rcnt.as_ptr(),
                &raw const zero,
                b"ABCD".as_ptr()
            ),
            30
        );
        assert_eq!(CBL_CLOSE_FILE(h.as_ptr()), 0);
    }
    set_force_memory_vfs_mode(false);
    coblang_rt_vfs_reset();
    core::hint::black_box(Ok(()))
}

/// Exercises `OsFile` `seek` failure (`u64::MAX`) and `CBL_FLUSH_FILE` in `CBL_READ_FILE` and `CBL_WRITE_FILE`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `CBL_*_FILE` OS seek failure branches."
)]
fn cbl_byte_stream_os_seek_error_coverage() -> Result<()> {
    use coblang_rt::{
        CBL_CLOSE_FILE, CBL_CREATE_FILE, CBL_FLUSH_FILE, CBL_READ_FILE, CBL_WRITE_FILE,
    };

    let _guard = lock_wasm_host_test();
    set_force_memory_vfs_mode(false);
    let dir = make_wasm_suite_temp_dir("cbl_os_seek")?;
    let os_file = dir.join("seek.dat");
    let mut os_nul = os_file.to_string_lossy().into_owned().into_bytes();
    os_nul.push(0);
    // SAFETY: Stack buffers and NUL-terminated path remain valid.
    unsafe {
        let mut h = [0_u8; 4];
        let (mode_rw, zero) = (3_u8, 0_u8);
        assert_eq!(
            CBL_CREATE_FILE(
                os_nul.as_ptr(),
                &raw const mode_rw,
                &raw const zero,
                &raw const zero,
                h.as_mut_ptr()
            ),
            0
        );
        let bad_off = u64::MAX.to_ne_bytes();
        let mut cnt4 = 4_u32.to_ne_bytes();
        let mut buf = [0_u8; 4];
        assert_eq!(
            CBL_READ_FILE(
                h.as_ptr(),
                bad_off.as_ptr(),
                cnt4.as_mut_ptr(),
                &raw const zero,
                buf.as_mut_ptr()
            ),
            30
        );
        assert_eq!(
            CBL_WRITE_FILE(
                h.as_ptr(),
                bad_off.as_ptr(),
                cnt4.as_ptr(),
                &raw const zero,
                buf.as_ptr()
            ),
            30
        );
        assert_eq!(CBL_FLUSH_FILE(h.as_ptr()), 0);
        assert_eq!(CBL_CLOSE_FILE(h.as_ptr()), 0);
    }
    assert_eq!(
        coblang_rt::cob_builtins_abi::cbl_flush_result_to_status(&Ok(())),
        0
    );
    assert_eq!(
        coblang_rt::cob_builtins_abi::cbl_flush_result_to_status(&Err(std::io::Error::other(
            "flush err"
        ))),
        30
    );
    let _ignored = std::fs::remove_dir_all(&dir);
    Ok(())
}
