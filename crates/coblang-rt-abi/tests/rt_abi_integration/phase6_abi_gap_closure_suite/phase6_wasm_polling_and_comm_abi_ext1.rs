//! Split test slice `phase6_wasm_polling_and_comm_abi_ext1` for `phase6_abi_gap_closure_suite`.

use super::*;

/// Covers `fileio_abi` ISO-2023 `APPLY COMMIT` scoping, `Cobol74` status mapping, `MemoryVfs` missing WAL replay, and broken-FIFO `COMMIT` flush failure.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory or file setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_tx_begin_apply_scope`, `coblang_rt_tx_enroll_*`, and POSIX `mkfifo`/`signal`."
)]
fn rt_abi_fileio_apply_commit_cobol74_and_fifo_flush_closure() -> Result<()> {
    use coblang_rt::coblang_rt_tx_begin_apply_scope;

    let _g = lock_phase6_suite();
    let dir = make_phase6_dir("apply_commit_c74")?;
    let (mut st_in, mut st_out) = (*b"00", *b"00");
    let mut ws_item = *b"ORIG";
    let w_allow = make_tx_wire_spec(
        (720, 0),
        "TX_ALLOW_F",
        HirFileOrganization::Sequential,
        &dir.join("allow.seq"),
    );
    let w_excl = make_tx_wire_spec(
        (721, 0),
        "TX_EXCL_F",
        HirFileOrganization::Sequential,
        &dir.join("excl.seq"),
    );
    // SAFETY: `ws_item` and `st_in` remain live on the stack until `cob_tidy()` clears `TX_APPLY_SCOPE`.
    unsafe {
        coblang_rt_tx_begin_apply_scope();
        coblang_rt_tx_enroll_ws(ws_item.as_mut_ptr(), 4);
        coblang_rt_tx_enroll_file(b"TX_ALLOW_F".as_ptr(), 10, st_in.as_mut_ptr());
    }
    let _ignored = file_open(
        Some(&w_allow),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st_in),
        0,
    );
    let _ignored = file_open(
        Some(&w_excl),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st_out),
        0,
    );
    let _ignored = file_write(
        Some(&w_allow),
        Some(b"REC_A001"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st_in),
        0,
    );
    let _ignored = file_write(
        Some(&w_excl),
        Some(b"REC_E001"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st_out),
        0,
    );
    ws_item.copy_from_slice(b"CMTD");
    assert_eq!(CBL_OC_COMMIT(), 0);
    ws_item.copy_from_slice(b"UNCM");
    let _ignored = file_write(
        Some(&w_allow),
        Some(b"REC_A002"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st_in),
        0,
    );
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    assert_eq!(&ws_item, b"CMTD");
    cob_tidy();

    exercise_cobol74_vfs_wal_and_fifo_commit_fault(&dir)?;
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Covers `rt_pal` (`has_host_filesystem` and native `RtStdin::read`), `screen_abi` (`poll_stdin_byte` `< 0` timeout), and `wasm_host_abi` shared flocks.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory or `/dev/null` open fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn rt_abi_pal_screen_poll_and_wasm_shared_flock_closure() -> Result<()> {
    use coblang_rt::{
        rt_pal::has_host_filesystem,
        wasm_host_abi::{
            acquire_wasm_fs_flock_in, release_wasm_fs_flock_in, release_wasm_fs_record_lock_in,
            try_acquire_wasm_fs_record_lock_in,
        },
    };

    let _g = lock_phase6_suite();
    set_force_memory_vfs_mode(false);
    set_virtual_stdio_enabled(false);
    assert!(has_host_filesystem());

    let dir = make_phase6_dir("wasm_sh_flocks")?;
    assert!(try_acquire_wasm_fs_record_lock_in(
        &dir,
        Path::new("r.dat"),
        0,
        true
    ));
    let t1 = acquire_wasm_fs_flock_in(&dir, "shared_key", false);
    let t2 = acquire_wasm_fs_flock_in(&dir, "shared_key", false);
    assert!(t1.is_some() && t2.is_some());
    release_wasm_fs_record_lock_in(&dir, Path::new("r.dat"), 0);
    if let Some(tok1) = t1 {
        release_wasm_fs_flock_in(&dir, tok1);
    }
    if let Some(tok2) = t2 {
        release_wasm_fs_flock_in(&dir, tok2);
    }
    let _ignored = fs::remove_dir_all(&dir);

    #[cfg(unix)]
    #[expect(
        unsafe_code,
        reason = "Uses POSIX `pipe`, `dup`, `dup2`, `write`, and `close` to exercise non-blocking fd reads."
    )]
    {
        use coblang_rt::{rt_pal::rt_stdin, screen_abi::poll_stdin_byte};
        use std::collections::VecDeque;
        use std::io::Read;
        use std::os::fd::AsRawFd;
        let mut fds = [0 as c_int; 2];
        // SAFETY: `fds` spans 2 writable `c_int` slots; we write 1 byte, close write end, read 1 byte, and close read end.
        let rfd = unsafe {
            assert_eq!(pipe(fds.as_mut_ptr()), 0);
            let [r, w] = fds;
            let b = b'K';
            assert_eq!(write(w, (&raw const b).cast(), 1), 1);
            let _ignored = close(w);
            r
        };
        let mut lookahead = VecDeque::new();
        assert_eq!(
            poll_stdin_byte(rfd, &mut lookahead, -1).and_then(Result::ok),
            Some(b'K')
        );
        // SAFETY: Closes the read end of our temporary pipe.
        unsafe {
            let _ignored = close(rfd);
        }

        let dev_null = fs::File::open("/dev/null")?;
        // SAFETY: Temporarily redirects `fd 0` to `/dev/null` while holding `lock_phase6_suite()`, then restores `saved_stdin`.
        unsafe {
            let saved_stdin = dup(0);
            assert!(saved_stdin >= 0);
            assert!(dup2(dev_null.as_raw_fd(), 0) >= 0);
            let mut one = [0_u8; 1];
            assert_eq!(rt_stdin().read(&mut one)?, 0);
            let _ignored = dup2(saved_stdin, 0);
            let _ignored = close(saved_stdin);
        }
    }

    #[cfg(windows)]
    #[expect(
        unsafe_code,
        reason = "Temporarily redirects Win32 `STD_INPUT_HANDLE` to `NUL` under `lock_phase6_suite()`."
    )]
    {
        use coblang_rt::rt_pal::rt_stdin;
        use core::ffi::c_void;
        use std::io::Read;
        use std::os::windows::io::AsRawHandle;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            /// Retrieves the active Win32 standard device handle.
            ///
            /// # Arguments
            ///
            /// * `n_std_handle` - Standard handle selector (`STD_INPUT_HANDLE`).
            fn GetStdHandle(n_std_handle: u32) -> *mut c_void;
            /// Replaces the active Win32 standard device handle.
            ///
            /// # Arguments
            ///
            /// * `n_std_handle` - Standard handle selector (`STD_INPUT_HANDLE`).
            /// * `h_handle` - Replacement OS handle.
            fn SetStdHandle(n_std_handle: u32, h_handle: *mut c_void) -> i32;
        }

        let std_input_handle = (-10_i32).cast_unsigned();
        let nul_file = fs::File::open("NUL")?;
        // SAFETY: Saves `STD_INPUT_HANDLE`, points it at valid `nul_file` handle, reads 0 bytes, and restores it.
        unsafe {
            let saved_stdin = GetStdHandle(std_input_handle);
            let _set = SetStdHandle(std_input_handle, nul_file.as_raw_handle().cast());
            let mut one = [0_u8; 1];
            assert_eq!(rt_stdin().read(&mut one)?, 0);
            let _restored = SetStdHandle(std_input_handle, saved_stdin);
        }
    }
    Ok(())
}
