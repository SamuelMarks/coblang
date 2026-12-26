//! Submodule `test_support` of `fileio_abi`.

use crate::fileio_abi::extfh_bridge::thunk_cbl_close_vfile;

use crate::fileio_abi::extfh_bridge::thunk_cbl_gc_read_vfile64;

use crate::fileio_abi::extfh_bridge::thunk_cbl_gc_write_vfile64;

use crate::fileio_abi::extfh_bridge::thunk_cbl_oc_commit;

use crate::fileio_abi::extfh_bridge::thunk_cbl_oc_rollback;

use crate::fileio_abi::extfh_bridge::thunk_cbl_open_vfile;

use crate::fileio_abi::extfh_bridge::thunk_cbl_read_vfile;

use crate::fileio_abi::extfh_bridge::thunk_cbl_write_vfile;

use crate::fileio_abi::extfh_bridge::thunk_extfh;

use crate::fileio_abi::extfh_bridge::zero_arg_noop;

use crate::fileio_abi::fh_registers_abi::record_fatal_error;

#[cfg(not(target_family = "wasm"))]
use crate::fileio_abi::indexed_ops_abi::acquire_os_flock;

use crate::fileio_abi::indexed_ops_abi::acquire_os_locks_for_path;

#[cfg(not(target_family = "wasm"))]
use crate::fileio_abi::indexed_ops_abi::acquire_write_gate_flock_in;

use crate::fileio_abi::indexed_ops_abi::classify_isam_open_error;

#[cfg(not(target_family = "wasm"))]
use crate::fileio_abi::indexed_ops_abi::finish_bidi_pipe_open;

use crate::fileio_abi::indexed_ops_abi::finish_pipe_attachment;

use crate::fileio_abi::indexed_ops_abi::make_temp_pipe_path;

use crate::fileio_abi::indexed_ops_abi::read_pipe_line_into_fd;

use crate::fileio_abi::indexed_ops_abi::release_held_os_locks;

#[cfg(not(target_family = "wasm"))]
use crate::fileio_abi::indexed_ops_abi::release_os_flock;

#[cfg(not(target_family = "wasm"))]
use crate::fileio_abi::seq_rel_ops_abi::build_pipe_shell_command;

use crate::fileio_abi::seq_rel_ops_abi::resolve_write_gate_mode;

use crate::fileio_abi::sort_file_abi::dispatch_raw_extfh_slice;

use crate::fileio_abi::tx_and_wal::fatal_file_status_description;

use crate::fileio_abi::tx_and_wal::replay_closed_isam_wal;

use crate::fileio_abi::tx_and_wal::rollback_all_active_connectors;

#[cfg(any(unix, windows))]
use core::ffi::c_int;

#[cfg(unix)]
use core::ffi::c_void;

use core::ptr;

#[cfg(not(target_family = "wasm"))]
use std::fs::File;

use std::io;

use std::path::Path;

#[cfg(windows)]
use std::process::Command;

#[cfg(not(target_family = "wasm"))]
use std::process::Stdio;

use coblang_common::{FileStatusCode, FileStatusKind};

use coblang_rt_core::exceptions::{ExceptionCode, ExceptionRecord};

use coblang_rt_core::with_global_runtime;

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "POSIX `fork`/`waitpid`/`pipe`/`dup`/`dup2`/`close`/`write` bindings for testing file-I/O."
)]
unsafe extern "C" {
    /// Forks a child process so `std::process::exit(1)` flushes coverage counters cleanly.
    fn fork() -> c_int;

    /// Waits for child `pid` to terminate.
    ///
    /// # Arguments
    ///
    /// * `pid` - Child process identifier.
    /// * `status` - Output wait-status pointer.
    /// * `options` - `waitpid` option flags.
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;

    /// Creates a unidirectional POSIX pipe `[read_fd, write_fd]`.
    ///
    /// # Arguments
    ///
    /// * `fds` - Two-element `[read_fd, write_fd]` output pointer.
    fn pipe(fds: *mut c_int) -> c_int;

    /// Duplicates file descriptor `oldfd`.
    ///
    /// # Arguments
    ///
    /// * `oldfd` - Source file descriptor.
    fn dup(oldfd: c_int) -> c_int;

    /// Duplicates `oldfd` onto `newfd`.
    ///
    /// # Arguments
    ///
    /// * `oldfd` - Source file descriptor.
    /// * `newfd` - Destination file descriptor.
    fn dup2(oldfd: c_int, newfd: c_int) -> c_int;

    /// Closes file descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - File descriptor to close.
    fn close(fd: c_int) -> c_int;

    /// Writes `count` bytes from `buf` to `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Destination file descriptor.
    /// * `buf` - Source byte buffer pointer.
    /// * `count` - Number of bytes to write.
    fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
}

/// Reader stub whose `read` and `fill_buf` methods deterministically fail with an I/O error.
struct FailingPipeReader;

impl io::Read for FailingPipeReader {
    /// Deterministically returns an injected pipe `read` error.
    ///
    /// # Arguments
    ///
    /// * `_buf` - Ignored destination byte buffer.
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("injected pipe read failure"))
    }
}

impl io::BufRead for FailingPipeReader {
    /// Deterministically returns an injected pipe `fill_buf` error.
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        Err(io::Error::other("injected pipe fill_buf failure"))
    }

    /// No-op buffer consumption on [`FailingPipeReader`].
    ///
    /// # Arguments
    ///
    /// * `_amt` - Ignored byte count.
    fn consume(&mut self, _amt: usize) {}
}

/// Converts `Option<&[u8]>` into `(*const u8, usize)`, using `(null, null_len)` for `None`.
///
/// # Arguments
///
/// * `opt` - Optional byte slice.
/// * `null_len` - Length passed alongside a null pointer when `opt` is `None`.
const fn raw_in_ptr_len(opt: Option<&[u8]>, null_len: usize) -> (*const u8, usize) {
    match opt {
        Some(s) => (s.as_ptr(), s.len()),
        None => (ptr::null(), null_len),
    }
}

/// Converts `Option<&mut [u8; 2]>` into a nullable status buffer pointer.
///
/// # Arguments
///
/// * `opt` - Optional 2-byte status buffer.
const fn status_mut_ptr(opt: Option<&mut [u8; 2]>) -> *mut u8 {
    match opt {
        Some(s) => s.as_mut_ptr(),
        None => ptr::null_mut(),
    }
}

/// Safe wrapper around [`super::coblang_rt_file_set_linage`].
///
/// # Arguments
///
/// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
/// * `lin` - `(body, footing, top, bottom)` `LINAGE` parameters.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards slice or null test pointers to C-ABI entrypoint."
)]
pub fn file_set_linage(spec: Option<&[u8]>, lin: (i64, i64, i64, i64)) -> i32 {
    let (sp, sl) = raw_in_ptr_len(spec, 4);
    // SAFETY: `sp` is either derived from `spec` with exact `sl` or null (handled by `read_raw_slice`).
    unsafe { super::coblang_rt_file_set_linage(sp, sl, lin.0, lin.1, lin.2, lin.3) }
}

/// Safe wrapper around [`super::coblang_rt_file_open`].
///
/// # Arguments
///
/// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
/// * `dyn_path` - Optional dynamic `ASSIGN` buffer (`None` passes `(null, 0)`).
/// * `mode_opt` - `(mode_code, opt_code)` pair.
/// * `lin` - `(body, footing, top, bottom)` `LINAGE` values.
/// * `status` - Optional 2-byte `FILE STATUS` output buffer.
/// * `decl_mask` - `DECL_MASK_*` bitmask.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards slice or null test pointers to C-ABI entrypoint."
)]
pub fn file_open(
    spec: Option<&[u8]>,
    dyn_path: Option<&[u8]>,
    mode_opt: (i32, i32),
    lin: (i64, i64, i64, i64),
    status: Option<&mut [u8; 2]>,
    decl_mask: i32,
) -> i32 {
    let (sp, sl) = raw_in_ptr_len(spec, 4);
    let (dp, dl) = raw_in_ptr_len(dyn_path, 0);
    let st_ptr = status_mut_ptr(status);
    // SAFETY: All non-null pointers span their exact slice lengths; null pointers test guard paths.
    unsafe {
        super::coblang_rt_file_open(
            sp, sl, dp, dl, mode_opt.0, mode_opt.1, lin.0, lin.1, lin.2, lin.3, st_ptr, decl_mask,
        )
    }
}

/// Safe wrapper around [`super::coblang_rt_file_close`].
///
/// # Arguments
///
/// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
/// * `disp_code` - Close disposition code (`0..=4`).
/// * `status` - Optional 2-byte `FILE STATUS` output buffer.
/// * `decl_mask` - `DECL_MASK_*` bitmask.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards slice or null test pointers to C-ABI entrypoint."
)]
pub fn file_close(
    spec: Option<&[u8]>,
    disp_code: i32,
    status: Option<&mut [u8; 2]>,
    decl_mask: i32,
) -> i32 {
    let (sp, sl) = raw_in_ptr_len(spec, 4);
    let st_ptr = status_mut_ptr(status);
    // SAFETY: Validated slice or null guard pointers.
    unsafe { super::coblang_rt_file_close(sp, sl, disp_code, st_ptr, decl_mask) }
}

/// Safe wrapper around [`super::coblang_rt_file_read`].
///
/// # Arguments
///
/// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
/// * `rec` - Optional destination record buffer (`None` passes `(null, null_rec_len)`).
/// * `null_rec_len` - Byte length passed when `rec` is `None`.
/// * `kind_key_rel` - `(read_kind, key_idx, rel_key_in)` tuple.
/// * `key` - Optional explicit `KEY IS` slice.
/// * `lock_flags` - `(lock_code, inline_flags, decl_mask)` tuple.
/// * `status` - Optional 2-byte `FILE STATUS` output buffer.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards slice or null test pointers to C-ABI entrypoint."
)]
pub fn file_read(
    spec: Option<&[u8]>,
    rec: Option<&mut [u8]>,
    null_rec_len: usize,
    kind_key_rel: (i32, i32, i64),
    key: Option<&[u8]>,
    lock_flags: (i32, i32, i32),
    status: Option<&mut [u8; 2]>,
) -> i32 {
    let (sp, sl) = raw_in_ptr_len(spec, 4);
    let (rp, rl) = rec.map_or((ptr::null_mut(), null_rec_len), |b| {
        (b.as_mut_ptr(), b.len())
    });
    let (kp, kl) = raw_in_ptr_len(key, 0);
    let st_ptr = status_mut_ptr(status);
    // SAFETY: Validated slice or null guard pointers.
    unsafe {
        super::coblang_rt_file_read(
            sp,
            sl,
            rp,
            rl,
            kind_key_rel.0,
            kind_key_rel.1,
            kp,
            kl,
            kind_key_rel.2,
            lock_flags.0,
            lock_flags.1,
            st_ptr,
            lock_flags.2,
        )
    }
}

/// Safe wrapper around [`super::coblang_rt_file_write`].
///
/// # Arguments
///
/// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
/// * `rec` - Optional source record slice (`None` passes `(null, 4)`).
/// * `adv` - `(adv_kind, adv_count)` pair.
/// * `rel_handler_flags` - `(rel_key_in, handler_kind, inline_flags)` tuple.
/// * `status` - Optional 2-byte `FILE STATUS` output buffer.
/// * `decl_mask` - `DECL_MASK_*` bitmask.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards slice or null test pointers to C-ABI entrypoint."
)]
pub fn file_write(
    spec: Option<&[u8]>,
    rec: Option<&[u8]>,
    adv: (i32, i64),
    rel_handler_flags: (i64, i32, i32),
    status: Option<&mut [u8; 2]>,
    decl_mask: i32,
) -> i32 {
    let (sp, sl) = raw_in_ptr_len(spec, 4);
    let (rp, rl) = raw_in_ptr_len(rec, 4);
    let st_ptr = status_mut_ptr(status);
    // SAFETY: Validated slice or null guard pointers.
    unsafe {
        super::coblang_rt_file_write(
            sp,
            sl,
            rp,
            rl,
            adv.0,
            adv.1,
            rel_handler_flags.0,
            rel_handler_flags.1,
            rel_handler_flags.2,
            st_ptr,
            decl_mask,
        )
    }
}

/// Safe wrapper around [`super::coblang_rt_file_rewrite`].
///
/// # Arguments
///
/// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
/// * `rec` - Optional replacement record slice (`None` passes `(null, 4)`).
/// * `rel_key_in` - 1-based `RELATIVE KEY`.
/// * `inline_flags` - Inline clause bitmask.
/// * `status` - Optional 2-byte `FILE STATUS` output buffer.
/// * `decl_mask` - `DECL_MASK_*` bitmask.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards slice or null test pointers to C-ABI entrypoint."
)]
pub fn file_rewrite(
    spec: Option<&[u8]>,
    rec: Option<&[u8]>,
    rel_key_in: i64,
    inline_flags: i32,
    status: Option<&mut [u8; 2]>,
    decl_mask: i32,
) -> i32 {
    let (sp, sl) = raw_in_ptr_len(spec, 4);
    let (rp, rl) = raw_in_ptr_len(rec, 4);
    let st_ptr = status_mut_ptr(status);
    // SAFETY: Validated slice or null guard pointers.
    unsafe {
        super::coblang_rt_file_rewrite(sp, sl, rp, rl, rel_key_in, inline_flags, st_ptr, decl_mask)
    }
}

/// Safe wrapper around [`super::coblang_rt_file_delete`].
///
/// # Arguments
///
/// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
/// * `rec` - Optional current record slice (`None` passes `(null, 4)`).
/// * `rel_key_in` - 1-based `RELATIVE KEY`.
/// * `inline_flags` - Inline clause bitmask.
/// * `status` - Optional 2-byte `FILE STATUS` output buffer.
/// * `decl_mask` - `DECL_MASK_*` bitmask.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards slice or null test pointers to C-ABI entrypoint."
)]
pub fn file_delete(
    spec: Option<&[u8]>,
    rec: Option<&[u8]>,
    rel_key_in: i64,
    inline_flags: i32,
    status: Option<&mut [u8; 2]>,
    decl_mask: i32,
) -> i32 {
    let (sp, sl) = raw_in_ptr_len(spec, 4);
    let (rp, rl) = raw_in_ptr_len(rec, 4);
    let st_ptr = status_mut_ptr(status);
    // SAFETY: Validated slice or null guard pointers.
    unsafe {
        super::coblang_rt_file_delete(sp, sl, rp, rl, rel_key_in, inline_flags, st_ptr, decl_mask)
    }
}

/// Safe wrapper around [`super::coblang_rt_file_delete_physical`].
///
/// # Arguments
///
/// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
/// * `dyn_path` - Optional dynamic `ASSIGN` buffer (`None` passes `(null, 0)`).
/// * `inline_flags` - Inline clause bitmask.
/// * `status` - Optional 2-byte `FILE STATUS` output buffer.
/// * `decl_mask` - `DECL_MASK_*` bitmask.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards slice or null test pointers to C-ABI entrypoint."
)]
pub fn file_delete_physical(
    spec: Option<&[u8]>,
    dyn_path: Option<&[u8]>,
    inline_flags: i32,
    status: Option<&mut [u8; 2]>,
    decl_mask: i32,
) -> i32 {
    let (sp, sl) = raw_in_ptr_len(spec, 4);
    let (dp, dl) = raw_in_ptr_len(dyn_path, 0);
    let st_ptr = status_mut_ptr(status);
    // SAFETY: Validated slice or null guard pointers.
    unsafe {
        super::coblang_rt_file_delete_physical(sp, sl, dp, dl, inline_flags, st_ptr, decl_mask)
    }
}

/// Safe wrapper around [`super::coblang_rt_file_start`].
///
/// # Arguments
///
/// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
/// * `rec` - Optional record buffer (`None` passes `(null, 4)`).
/// * `start_key_rel` - `(start_kind, key_idx, rel_key_in)` tuple.
/// * `key` - Optional explicit key prefix (`None` passes `(null, req_key_len)`).
/// * `req_key_len` - Explicit key length passed when `key` is `None`.
/// * `flags_decl` - `(inline_flags, decl_mask)` pair.
/// * `status` - Optional 2-byte `FILE STATUS` output buffer.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards slice or null test pointers to C-ABI entrypoint."
)]
pub fn file_start(
    spec: Option<&[u8]>,
    rec: Option<&[u8]>,
    start_key_rel: (i32, i32, i64),
    key: Option<&[u8]>,
    req_key_len: usize,
    flags_decl: (i32, i32),
    status: Option<&mut [u8; 2]>,
) -> i32 {
    let (sp, sl) = raw_in_ptr_len(spec, 4);
    let (rp, rl) = raw_in_ptr_len(rec, 4);
    let (kp, kl) = raw_in_ptr_len(key, req_key_len);
    let st_ptr = status_mut_ptr(status);
    // SAFETY: Validated slice or null guard pointers.
    unsafe {
        super::coblang_rt_file_start(
            sp,
            sl,
            rp,
            rl,
            start_key_rel.0,
            start_key_rel.1,
            kp,
            kl,
            start_key_rel.2,
            flags_decl.0,
            st_ptr,
            flags_decl.1,
        )
    }
}

/// Safe wrapper around [`super::coblang_rt_file_unlock`].
///
/// # Arguments
///
/// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
/// * `status` - Optional 2-byte `FILE STATUS` output buffer.
/// * `decl_mask` - `DECL_MASK_*` bitmask.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards slice or null test pointers to C-ABI entrypoint."
)]
pub fn file_unlock(spec: Option<&[u8]>, status: Option<&mut [u8; 2]>, decl_mask: i32) -> i32 {
    let (sp, sl) = raw_in_ptr_len(spec, 4);
    let st_ptr = status_mut_ptr(status);
    // SAFETY: Validated slice or null guard pointers.
    unsafe { super::coblang_rt_file_unlock(sp, sl, st_ptr, decl_mask) }
}

/// Safe wrapper around [`super::coblang_rt_file_fatal_abort`] when process exit is suppressed.
///
/// # Arguments
///
/// * `spec` - Optional fallback wire spec (`None` passes `(null, 4)`).
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards slice or null test pointers to C-ABI entrypoint."
)]
pub fn file_fatal_abort(spec: Option<&[u8]>) -> i32 {
    let (sp, sl) = raw_in_ptr_len(spec, 4);
    // SAFETY: Validated slice or null guard pointers with `suppress_exit_for_tests` set by caller.
    unsafe { super::coblang_rt_file_fatal_abort(sp, sl) }
}

/// Redirects POSIX `STDIN_FILENO` (`0`) to a pipe containing `input` for the duration of `f`.
///
/// # Arguments
///
/// * `input` - Bytes written to the pipe before calling `f`.
/// * `f` - Callback reading from standard input.
#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "Audited POSIX `pipe`/`dup`/`dup2` redirection under test lock."
)]
pub fn with_stdin_bytes(input: &[u8], f: impl FnOnce()) {
    let mut fds: [c_int; 2] = [0; 2];
    // SAFETY: `fds` is a 2-element stack array; caller holds `FILEIO_ABI_LOCK`.
    unsafe {
        let _ignored = pipe(fds.as_mut_ptr());
        let [rfd, wfd] = fds;
        let _ignored = write(wfd, input.as_ptr().cast::<c_void>(), input.len());
        let _ignored = close(wfd);
        let saved = dup(0);
        let _ignored = dup2(rfd, 0);
        let _ignored = close(rfd);
        f();
        let _ignored = dup2(saved, 0);
        let _ignored = close(saved);
    }
}

/// Forks a child process that runs [`super::coblang_rt_file_fatal_abort`] with `suppress = false`,
/// returning the `waitpid` status word.
///
/// # Arguments
///
/// * `spec` - Fallback wire spec slice.
#[cfg(unix)]
#[must_use]
#[expect(
    unsafe_code,
    reason = "Audited POSIX `fork`/`waitpid` around fatal exit path."
)]
pub fn run_forked_fatal_abort(spec: &[u8]) -> i32 {
    // SAFETY: Standard POSIX `fork` in single-threaded test lock scope.
    let pid = unsafe { fork() };
    if pid == 0 {
        super::set_suppress_fatal_exit_for_tests(false);
        // SAFETY: `spec` is a valid slice; child terminates via `std::process::exit(1)`.
        unsafe { super::coblang_rt_file_fatal_abort(spec.as_ptr(), spec.len()) }
    } else {
        let mut wstatus: c_int = 0;
        // SAFETY: `pid` is the positive child PID and `wstatus` is a valid stack `c_int`.
        let _ignored = unsafe { waitpid(pid, &raw mut wstatus, 0) };
        wstatus
    }
}

/// Redirects Windows UCRT `stdin` (`fd 0`) to a pipe containing `input` for the duration of `f`.
///
/// # Arguments
///
/// * `input` - Bytes written to the pipe before calling `f`.
/// * `f` - Callback reading from standard input.
#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "Audited UCRT `_open_osfhandle`/`_dup`/`_dup2`/`_close` stdin redirection under test lock."
)]
pub fn with_stdin_bytes(input: &[u8], f: impl FnOnce()) {
    use std::io::Write as _;
    use std::os::windows::io::IntoRawHandle as _;

    unsafe extern "C" {
        /// Associates a UCRT descriptor with a Win32 OS `HANDLE`.
        ///
        /// # Arguments
        ///
        /// * `osfhandle` - Raw Win32 handle.
        /// * `flags` - UCRT open flags (`0`).
        fn _open_osfhandle(osfhandle: isize, flags: c_int) -> c_int;
        /// Duplicates open UCRT descriptor `oldfd`.
        ///
        /// # Arguments
        ///
        /// * `oldfd` - Source descriptor.
        fn _dup(oldfd: c_int) -> c_int;
        /// Duplicates `oldfd` onto target descriptor `newfd`.
        ///
        /// # Arguments
        ///
        /// * `oldfd` - Source descriptor.
        /// * `newfd` - Target descriptor.
        fn _dup2(oldfd: c_int, newfd: c_int) -> c_int;
        /// Closes UCRT descriptor `fd`.
        ///
        /// # Arguments
        ///
        /// * `fd` - Descriptor to close.
        fn _close(fd: c_int) -> c_int;
    }

    let _ignored = io::pipe().ok().map(|(reader, mut writer)| {
        let _ignored = writer.write_all(input);
        drop(writer);
        // SAFETY: Transfers `reader` exclusively to UCRT `_open_osfhandle` and restores fd `0` around `f()`.
        crate::cob_gcobol_posix_abi::with_suppressed_ucrt_invalid_param(|| unsafe {
            let rfd = _open_osfhandle(reader.into_raw_handle() as isize, 0);
            let saved = _dup(0);
            let _ignored = _dup2(rfd, 0);
            let _ignored = _close(rfd);
            f();
            let _ignored = _dup2(saved, 0);
            let _ignored = _close(saved);
        });
    });
}

/// Spawns an isolated single-threaded child worker on Windows that runs
/// [`super::coblang_rt_file_fatal_abort`] with `suppress = false`, returning its non-zero exit code.
///
/// # Arguments
///
/// * `spec` - Fallback wire spec slice.
#[cfg(windows)]
#[must_use]
pub fn run_forked_fatal_abort(spec: &[u8]) -> i32 {
    let _ignored = core::hint::black_box(&(spec));
    std::env::current_exe()
        .ok()
        .and_then(|exe| {
            Command::new(exe)
                .args([
                    "--test-threads=1",
                    "--ignored",
                    "--exact",
                    "isolated_windows_fatal_abort_worker",
                    "--nocapture",
                ])
                .status()
                .ok()
        })
        .and_then(|st| st.code())
        .unwrap_or(1)
}

/// Exposes `super::write_report_line_to_open_file` for integration tests.
///
/// # Arguments
///
/// * `file_name` - Logical COBOL `FD` name.
/// * `line_bytes` - Formatted report line bytes.
/// * `adv_kind` - Advancing mode (`2` = lines, `4` = page).
/// * `adv_count` - Line advance count.
pub fn write_report_line(file_name: &str, line_bytes: &[u8], adv_kind: u32, adv_count: i64) {
    super::write_report_line_to_open_file(file_name, line_bytes, adv_kind, adv_count);
}

/// Exposes `super::implicit_close_open_files_with_warning` for integration tests.
///
/// # Arguments
///
/// * `site_label` - Source `<file>:<line>` site string.
#[must_use]
pub fn implicit_close_warning(site_label: &str) -> bool {
    super::implicit_close_open_files_with_warning(site_label)
}

/// Exposes `fatal_file_status_description` for integration tests.
///
/// # Arguments
///
/// * `code` - 2-byte [`FileStatusCode`].
#[must_use]
pub const fn status_description(code: FileStatusCode) -> &'static str {
    fatal_file_status_description(code)
}

/// Safe wrapper around [`super::EXTFH`].
///
/// # Arguments
///
/// * `opcode` - Optional 2-byte `[hi, lo]` opcode (`None` passes null).
/// * `fcd` - Optional mutable FCD byte buffer (`None` passes null).
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards validated FCD and opcode buffers to `EXTFH`."
)]
pub fn extfh_call(opcode: Option<&[u8; 2]>, fcd: Option<&mut [u8]>) -> i32 {
    let op_ptr = opcode.map_or(ptr::null(), |op| op.as_ptr());
    let fcd_ptr = fcd.map_or(ptr::null_mut(), <[u8]>::as_mut_ptr);
    // SAFETY: Caller supplies full `FCD2`/`FCD3` buffers with exposed-provenance stack addresses, or null for guard checks.
    unsafe { super::EXTFH(op_ptr, fcd_ptr) }
}

/// Installs or clears [`super::EXTFH`] as the active `-fcallfh` callback for integration tests.
///
/// # Arguments
///
/// * `enable` - `true` to route file verbs through `EXTFH`, `false` to clear `callfh`.
pub fn set_callfh_to_extfh(enable: bool) {
    let cb: Option<super::CallfhCallbackFn> = if enable { Some(super::EXTFH) } else { None };
    super::coblang_rt_register_callfh(cb);
}

/// Safe wrapper around [`super::CBL_OPEN_VFILE`].
///
/// # Arguments
///
/// * `hid` - Optional output `u16` heap handle.
/// * `status` - Optional 2-byte status buffer.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards stack or null pointers to `CBL_OPEN_VFILE`."
)]
pub fn vfile_open(hid: Option<&mut u16>, status: Option<&mut [u8; 2]>) -> i32 {
    let hp = hid.map_or(ptr::null_mut(), ptr::from_mut::<u16>);
    let sp = status_mut_ptr(status);
    // SAFETY: Valid stack pointers or null guard pointers.
    unsafe { super::CBL_OPEN_VFILE(hp, sp) }
}

/// Safe wrapper around [`super::CBL_WRITE_VFILE`] and [`super::CBL_GC_WRITE_VFILE64`].
///
/// # Arguments
///
/// * `is_64` - `true` for `CBL_GC_WRITE_VFILE64`, `false` for `CBL_WRITE_VFILE`.
/// * `hid` - 1-based heap ID.
/// * `off` - Byte offset.
/// * `buf` - Optional source payload (`None` passes `(null, null_len)`).
/// * `null_len` - Length passed when `buf` is `None`.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards slice or null pointers to VFILE write entrypoints."
)]
pub fn vfile_write(is_64: bool, hid: u32, off: u64, buf: Option<&[u8]>, null_len: u32) -> i32 {
    let (bp, bl) = buf.map_or((ptr::null(), null_len), |b| {
        (b.as_ptr(), u32::try_from(b.len()).unwrap_or(0))
    });
    // SAFETY: `bp` spans `bl` readable bytes when non-null.
    unsafe {
        if is_64 {
            super::CBL_GC_WRITE_VFILE64(hid, off, bl, bp)
        } else {
            super::CBL_WRITE_VFILE(hid, u32::try_from(off).unwrap_or(0), bl, bp)
        }
    }
}

/// Safe wrapper around [`super::CBL_READ_VFILE`] and [`super::CBL_GC_READ_VFILE64`].
///
/// # Arguments
///
/// * `is_64` - `true` for `CBL_GC_READ_VFILE64`, `false` for `CBL_READ_VFILE`.
/// * `hid` - 1-based heap ID.
/// * `off` - Byte offset.
/// * `buf` - Optional destination buffer (`None` passes `(null, null_len)`).
/// * `null_len` - Length passed when `buf` is `None`.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards slice or null pointers to VFILE read entrypoints."
)]
pub fn vfile_read(is_64: bool, hid: u32, off: u64, buf: Option<&mut [u8]>, null_len: u32) -> i32 {
    let (bp, bl) = buf.map_or((ptr::null_mut(), null_len), |b| {
        (b.as_mut_ptr(), u32::try_from(b.len()).unwrap_or(0))
    });
    // SAFETY: `bp` spans `bl` writable bytes when non-null.
    unsafe {
        if is_64 {
            super::CBL_GC_READ_VFILE64(hid, off, bl, bp)
        } else {
            super::CBL_READ_VFILE(hid, u32::try_from(off).unwrap_or(0), bl, bp)
        }
    }
}

/// Exercises `init_fileio_builtin_symbols`, `zero_arg_noop`, `thunk_arg_word`, and all dynamic `CALL` thunks.
#[expect(
    unsafe_code,
    reason = "Exercises `CobolThunkFn` VFILE/EXTFH/COMMIT/ROLLBACK adapters on stack-backed slices."
)]
pub fn exercise_builtin_thunks() {
    #[cfg(not(target_family = "wasm"))]
    super::init_fileio_builtin_symbols();
    #[cfg(target_family = "wasm")]
    super::register_fileio_builtin_symbols();
    let _ignored = zero_arg_noop();
    let mut hid: u16 = 0;
    let mut vst = [0_u8; 2];
    let open_w = [
        (&raw mut hid).expose_provenance() as u64,
        vst.as_mut_ptr().expose_provenance() as u64,
    ];
    // SAFETY: All `*_w` arrays reference valid live stack buffers with matching `param_count`.
    unsafe {
        let _ignored = thunk_cbl_oc_commit(0, ptr::null());
        let _ignored = thunk_cbl_oc_rollback(0, ptr::null());
        let _ignored = thunk_extfh(0, ptr::null());
        let _ignored = thunk_cbl_open_vfile(2, open_w.as_ptr());
    }
    let payload = *b"THUNK64!";
    let write_w = [
        u64::from(hid),
        8,
        8,
        payload.as_ptr().expose_provenance() as u64,
    ];
    let mut rbuf = [0_u8; 8];
    let read_w = [
        u64::from(hid),
        8,
        8,
        rbuf.as_mut_ptr().expose_provenance() as u64,
    ];
    let close_w = [u64::from(hid)];
    // SAFETY: `write_w`, `read_w`, and `close_w` reference valid live stack buffers.
    unsafe {
        let _ignored = thunk_cbl_write_vfile(4, write_w.as_ptr());
        let _ignored = thunk_cbl_gc_write_vfile64(4, write_w.as_ptr());
        let _ignored = thunk_cbl_read_vfile(4, read_w.as_ptr());
        let _ignored = thunk_cbl_gc_read_vfile64(4, read_w.as_ptr());
        let _ignored = thunk_cbl_close_vfile(1, close_w.as_ptr());
        let _ignored = thunk_cbl_close_vfile(0, close_w.as_ptr());
    }
}

/// Sets OS environment variable `key = val` under the serialized File I/O test mutex.
///
/// # Arguments
///
/// * `key` - Environment variable name.
/// * `val` - Value string.
#[expect(unsafe_code, reason = "Serialized test-only OS environment setter.")]
pub fn set_os_env(key: &str, val: &str) {
    // SAFETY: Caller holds the global File I/O test mutex serializing environment access.
    unsafe { std::env::set_var(key, val) };
    super::bump_fileio_env_epoch();
}

/// Removes OS environment variable `key` under the serialized File I/O test mutex.
///
/// # Arguments
///
/// * `key` - Environment variable name.
#[expect(unsafe_code, reason = "Serialized test-only OS environment remover.")]
pub fn unset_os_env(key: &str) {
    // SAFETY: Caller holds the global File I/O test mutex serializing environment access.
    unsafe { std::env::remove_var(key) };
    super::bump_fileio_env_epoch();
}

/// Temporarily sets OS environment variable `key = val` while running `f`, then restores the prior value.
///
/// # Arguments
///
/// * `key` - Environment variable name (`"TMPDIR"`, `"PATH"`, etc.).
/// * `val` - Temporary value.
/// * `f` - Callback executed while `key` is overridden.
#[expect(
    unsafe_code,
    reason = "Serialized test-only OS environment override for `std::env::temp_dir` / `Command`."
)]
pub fn with_os_env_override(key: &str, val: &str, f: &mut dyn FnMut()) {
    let prev = std::env::var_os(key);
    // SAFETY: Caller holds the global File I/O test mutex serializing environment access.
    unsafe { std::env::set_var(key, val) };
    super::bump_fileio_env_epoch();
    f();
    match prev {
        Some(old) => {
            // SAFETY: Restores previous variable under the serialized test mutex.
            unsafe { std::env::set_var(key, old) };
        }
        None => {
            // SAFETY: Removes temporary variable under the serialized test mutex.
            unsafe { std::env::remove_var(key) };
        }
    }
    super::bump_fileio_env_epoch();
}

/// Pushes a module frame and arms an `EC-I-O` location/statement record for diagnostic tests.
///
/// # Arguments
///
/// * `mod_name` - Module identifier.
/// * `src_file` - Source filename (`"t.cob"` or `""`).
/// * `location` - Exception location (`"MAIN;42"`, `"MAIN;0"`, `"MAIN;bad"`, or `""`).
/// * `statement` - Active statement verb (`"OPEN"`, `""`, etc.).
#[expect(
    unsafe_code,
    reason = "Pushes test module frame via `coblang_rt_m12_enter_module`."
)]
pub fn enter_module_and_arm_io_site(
    mod_name: &str,
    src_file: &str,
    location: &str,
    statement: &str,
) {
    // SAFETY: Valid UTF-8 string slice pointers and byte lengths.
    let _ignored = unsafe {
        crate::m12_abi::coblang_rt_m12_enter_module(
            mod_name.as_ptr(),
            mod_name.len(),
            src_file.as_ptr(),
            src_file.len(),
        )
    };
    with_global_runtime(|rt| {
        rt.exceptions_mut().raise_io_verbatim(
            *b"30",
            ExceptionRecord {
                code: ExceptionCode::EcIoPermanentError,
                statement: String::from(statement),
                location: String::from(location),
                file_name: String::from("F"),
            },
        );
    });
}

/// Pops the module frame pushed by [`enter_module_and_arm_io_site`] and clears exception state.
pub fn leave_module_and_clear_io_site() {
    let _ignored = crate::m12_abi::coblang_rt_m12_leave_module();
    with_global_runtime(|rt| rt.exceptions_mut().clear_last_exception());
}

/// Exercises short-FCD, pipe-attachment, and failing-reader synthetic fallback paths.
#[expect(
    unsafe_code,
    reason = "Exercises short-slice guard of `dispatch_raw_extfh_slice`."
)]
fn exercise_pipe_and_reader_fallbacks() {
    #[cfg(unix)]
    with_stdin_bytes(b"", || {});
    let mut short_fcd = [0_u8; 8];
    // SAFETY: `short_fcd` has no embedded non-zero pointers; tests `DecodedFcd::decode` `Err` path.
    let _ignored = unsafe { dispatch_raw_extfh_slice([0xFA, 0x00], &mut short_fcd) };
    let _ignored = classify_isam_open_error(
        &coblang_common::CoblangError::Io(io::Error::other("x")),
        false,
    );
    #[cfg(not(target_family = "wasm"))]
    {
        let _ignored = build_pipe_shell_command("exit 0")
            .stdout(Stdio::null())
            .spawn()
            .map(finish_bidi_pipe_open);
        let _ignored = build_pipe_shell_command("exit 0")
            .stdin(Stdio::null())
            .spawn()
            .map(|child| {
                let otmp = make_temp_pipe_path("onull");
                let _ignored = std::fs::write(&otmp, b"x");
                finish_pipe_attachment(super::PipeAttachment::OutputCommand {
                    temp_path: otmp,
                    child,
                    forwarded_bytes: 0,
                });
            });
    }
    finish_pipe_attachment(super::PipeAttachment::InputTemp {
        temp_path: std::path::PathBuf::from("/nonexistent-coblang-concat-tmp"),
        concat_parts: vec![(
            std::path::PathBuf::from("/nonexistent-coblang-concat-part"),
            1,
        )],
    });

    let mut fail_r = FailingPipeReader;
    let mut buf = [0_u8; 8];
    let mut out_len = -1_i64;
    let _ignored = io::Read::read(&mut fail_r, &mut buf);
    let _ignored = read_pipe_line_into_fd(&mut fail_r, &mut buf, b' ', 0, &mut out_len);
    io::BufRead::consume(&mut fail_r, 0);
}

/// Exercises write-gate mode resolution and directory/contention fallbacks.
fn exercise_write_gate_fallbacks() {
    for (mode, lmode, sh) in [
        (
            super::OpenMode::Input,
            super::HirFileLockMode::Default,
            Some(super::LockSharingMode::ReadOnly),
        ),
        (
            super::OpenMode::Input,
            super::HirFileLockMode::Default,
            None,
        ),
        (
            super::OpenMode::Io,
            super::HirFileLockMode::Default,
            Some(super::LockSharingMode::ReadOnly),
        ),
        (super::OpenMode::Io, super::HirFileLockMode::Default, None),
        (super::OpenMode::Io, super::HirFileLockMode::Manual, None),
    ] {
        let _ignored = resolve_write_gate_mode(mode, lmode, sh);
    }
    #[cfg(not(target_family = "wasm"))]
    let _ignored = acquire_write_gate_flock_in(
        Path::new("/nonexistent-coblang-wgate-dir"),
        Path::new("/nonexistent-coblang-wgate-file"),
        false,
    );
    let wg_p = make_temp_pipe_path("wgate");
    let _ignored = std::fs::write(&wg_p, b"x");
    let _ignored =
        acquire_os_locks_for_path(&wg_p, false, super::WriteGateMode::Exclusive).map(|held_wg| {
            let _ignored = acquire_os_locks_for_path(&wg_p, false, super::WriteGateMode::Shared);
            release_held_os_locks(held_wg);
        });
    let _ignored = std::fs::remove_file(&wg_p);
}

/// Exercises orphan transaction-checkpoint rollback cleanup.
fn exercise_orphan_tx_rollback_fallback() {
    let orphan_tx = make_temp_pipe_path("orphan-tx");
    let orphan_wal = make_temp_pipe_path("orphan-wal");
    super::with_fileio_state_mut(|st| {
        st.tx_checkpoints.insert(
            orphan_tx.clone(),
            super::TxCheckpoint {
                baseline: super::TxBaselineKind::FullSnapshot(b"restored".to_vec()),
                dirty: true,
                dirty_file_name: Some(String::from("__ORPHAN_TX_FILE__")),
                dirty_mode: super::OpenMode::Io,
            },
        );
        st.tx_checkpoints.insert(
            orphan_wal.clone(),
            super::TxCheckpoint {
                baseline: super::TxBaselineKind::IsamWal {
                    owner_lock: None,
                    mem_wal: None,
                },
                dirty: true,
                dirty_file_name: Some(String::from("__ORPHAN_ISAM_WAL_FILE__")),
                dirty_mode: super::OpenMode::Io,
            },
        );
    });
    let _ignored = rollback_all_active_connectors();
    let _ignored = std::fs::remove_file(&orphan_tx);
    let _ignored = std::fs::remove_file(&orphan_wal);
}

/// Exercises internal pipe/reader/fatal-note fallback paths that require synthetic fault injection.
///
/// # Arguments
///
/// * `note_conn_key` - Registered connector key (`"U:0:0"`) on which to stage `pending_diag_note`.
pub fn exercise_internal_fallbacks(note_conn_key: &str) {
    exercise_pipe_and_reader_fallbacks();
    exercise_write_gate_fallbacks();

    super::with_fileio_state_mut(|st| {
        if note_conn_key.is_empty() {
            let unmapped = super::ConnectorRegistryKey::Named(std::rc::Rc::from("__UNMAPPED__"));
            let _ignored = super::finalize_post_io(
                st,
                &unmapped,
                FileStatusKind::PermanentError30.code(),
                None,
                super::PostIoDispatchSpec::plain(ptr::null_mut(), 0),
            );
            return;
        }
        let parsed_key = note_conn_key
            .strip_prefix("U:")
            .and_then(|rest| rest.split_once(':'))
            .and_then(|(u_str, f_str)| {
                Some(super::ConnectorRegistryKey::UnitOwned {
                    owner_unit: u_str.parse().ok()?,
                    owner_fc: f_str.parse().ok()?,
                })
            })
            .unwrap_or_else(|| {
                super::ConnectorRegistryKey::Named(std::rc::Rc::from(note_conn_key))
            });
        let _ignored = st.connectors.get_mut(&parsed_key).map(|conn| {
            let orig_opt = conn.spec.optionality;
            conn.spec.optionality = super::HirFileOptionality::Optional;
            let mut dummy_lc = None;
            let _ignored = super::finalize_open_attempt(
                conn,
                FileStatusKind::Success00.code(),
                super::OpenAttemptCommit::synthetic_test(
                    super::OpenMode::Input,
                    false,
                    super::WriteGateMode::Bypass,
                    std::path::PathBuf::new(),
                    None,
                ),
                &mut dummy_lc,
            );
            conn.active_mode = None;
            conn.active_path = None;

            #[cfg(not(target_family = "wasm"))]
            {
                let flk_p = make_temp_pipe_path("flk");
                let _ignored = std::fs::write(&flk_p, b"x");
                let _ignored = acquire_os_flock(&flk_p, true).map(|held| {
                    let _ignored = super::finalize_open_attempt(
                        conn,
                        FileStatusKind::Success00.code(),
                        super::OpenAttemptCommit::synthetic_test(
                            super::OpenMode::Output,
                            true,
                            super::WriteGateMode::Exclusive,
                            flk_p.clone(),
                            None,
                        ),
                        &mut dummy_lc,
                    );
                    release_os_flock(held);
                });
                let _ignored = std::fs::remove_file(&flk_p);
            }

            let ptmp = make_temp_pipe_path("pfail");
            let _ignored = std::fs::write(&ptmp, b"");
            let _ignored = super::finalize_open_attempt(
                conn,
                FileStatusKind::PermanentError30.code(),
                super::OpenAttemptCommit::synthetic_test(
                    super::OpenMode::Input,
                    false,
                    super::WriteGateMode::Bypass,
                    ptmp.clone(),
                    Some(super::PipeAttachment::InputTemp {
                        temp_path: ptmp,
                        concat_parts: Vec::new(),
                    }),
                ),
                &mut dummy_lc,
            );
            conn.spec.optionality = orig_opt;
            conn.pending_diag_note = Some(String::from("libcob: synthetic pre-fatal note"));
        });
        record_fatal_error(st, &parsed_key, FileStatusKind::PermanentError30.code());
    });

    exercise_orphan_tx_rollback_fallback();
}

/// Acquires an OS advisory `flock` on `path` from an independent file description to test `"61"` contention.
///
/// # Arguments
///
/// * `path` - Existing file path to lock.
/// * `exclusive` - `true` for `LOCK_EX | LOCK_NB`.
#[cfg(not(target_family = "wasm"))]
#[must_use]
pub fn acquire_flock_for_test(path: &Path, exclusive: bool) -> Option<File> {
    acquire_os_flock(path, exclusive).ok()
}

/// Releases an OS advisory `flock` acquired by [`acquire_flock_for_test`].
///
/// # Arguments
///
/// * `file` - Held lock [`File`].
#[cfg(not(target_family = "wasm"))]
pub fn release_flock_for_test(file: File) {
    release_os_flock(file);
}

/// Registers an caller-supplied non-lockable `sidecar` descriptor for `path`
/// on `adapter` so tests can verify `fcntl(F_SETLK)` / `LockFileEx` kernel error propagation.
///
/// # Arguments
///
/// * `adapter` - Target [`super::OsByteRangeLockAdapter`].
/// * `path` - Logical data path to map to `sidecar`.
/// * `sidecar` - Non-lockable [`File`] (such as an anonymous pipe endpoint).
#[cfg(not(target_family = "wasm"))]
pub fn inject_pipe_sidecar_for_lock_error_test(
    adapter: &super::OsByteRangeLockAdapter,
    path: &Path,
    sidecar: File,
) {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut guard = adapter
        .sidecars
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.insert(canon, std::sync::Arc::new(sidecar));
}

/// Exposes `replay_closed_isam_wal` for missing/corrupt file error-branch testing.
///
/// # Arguments
///
/// * `path` - Candidate `COBLISAM` data file path.
#[must_use]
pub fn replay_closed_isam_wal_for_test(path: &Path) -> bool {
    replay_closed_isam_wal(path, None)
}
