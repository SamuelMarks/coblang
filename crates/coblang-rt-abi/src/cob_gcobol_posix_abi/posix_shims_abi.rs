//! Cohesive `posix_shims_abi` submodule for `cob_gcobol_posix_abi`.

#[cfg(windows)]
use super::{
    __acrt_iob_func, __daylight, __timezone, __tzname, _close, _errno, _tzset, _write,
    with_suppressed_ucrt_invalid_param,
};
#[cfg(any(all(unix, not(target_os = "macos")), target_os = "wasi"))]
use super::{__errno_location, stderr, stdin, stdout};

use super::{CobPosixStatBuf, HostedStdioKind, virtual_posix_fd_table};

#[cfg(unix)]
#[cfg(target_os = "macos")]
use crate::cob_gcobol_posix_abi::__error;

#[cfg(all(unix, target_os = "macos"))]
use crate::cob_gcobol_posix_abi::__stderrp;

#[cfg(all(unix, target_os = "macos"))]
use crate::cob_gcobol_posix_abi::__stdinp;

#[cfg(all(unix, target_os = "macos"))]
use crate::cob_gcobol_posix_abi::__stdoutp;

#[cfg(unix)]
use crate::cob_gcobol_posix_abi::close;

#[cfg(unix)]
use crate::cob_gcobol_posix_abi::write;

#[cfg(unix)]
use crate::cob_gcobol_posix_abi::daylight;

#[cfg(any(windows, unix))]
use crate::cob_gcobol_posix_abi::fflush;

#[cfg(unix)]
use crate::cob_gcobol_posix_abi::fork;

#[cfg(unix)]
use crate::cob_gcobol_posix_abi::timezone;

#[cfg(unix)]
use crate::cob_gcobol_posix_abi::tzname;

#[cfg(unix)]
use crate::cob_gcobol_posix_abi::tzset;

#[cfg(unix)]
use crate::cob_gcobol_posix_abi::waitpid;

#[cfg(unix)]
use std::ffi::c_int;

use std::ffi::{CStr, c_char, c_void};

use std::fs::{self};

use std::io::Write;

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use std::path::Path;

/// Writes up to `count` bytes from `buf` to POSIX/UCRT file descriptor `fd` (`posix_write`).
///
/// # Arguments
///
/// * `fd` - Open POSIX/UCRT file descriptor.
/// * `buf` - Source byte pointer.
/// * `count` - Byte count to write.
///
/// # Safety
///
/// When `count > 0`, non-null `buf` must point to `count` readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `posix_write` C-ABI symbol."
)]
pub unsafe extern "C" fn posix_write(fd: i32, buf: *const u8, count: usize) -> isize {
    if count == 0 {
        return 0;
    }
    if fd < 0 || buf.is_null() {
        return -1;
    }
    if fd >= 1000 && crate::wasm_host_abi::is_memory_vfs_mode_active() {
        // SAFETY: Validated non-null `buf` and `count > 0`.
        let src = unsafe { core::slice::from_raw_parts(buf, count) };
        return virtual_posix_fd_table()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .write_fd(fd, src);
    }
    #[cfg(unix)]
    // SAFETY: Validated `fd >= 0`, non-null `buf`, and `count > 0`.
    unsafe {
        write(fd, buf.cast::<c_void>(), count)
    }
    #[cfg(windows)]
    {
        let clamped = core::ffi::c_uint::try_from(count).unwrap_or(core::ffi::c_uint::MAX);
        with_suppressed_ucrt_invalid_param(|| {
            // SAFETY: Validated `fd >= 0`, non-null `buf`, clamped `c_uint` byte count, and suppressed UCRT fastfail.
            let n = unsafe { _write(fd, buf.cast::<c_void>(), clamped) };
            isize::try_from(n).unwrap_or(-1)
        })
    }
    #[cfg(target_family = "wasm")]
    {
        // SAFETY: Validated non-null `buf` and `count > 0`.
        let src = unsafe { core::slice::from_raw_parts(buf, count) };
        if fd == 1 {
            let res = crate::rt_pal::rt_stdout().write_all(src);
            if res.is_ok() {
                isize::try_from(count).unwrap_or(-1)
            } else {
                -1
            }
        } else if fd == 2 {
            let res = crate::rt_pal::rt_stderr().write_all(src);
            if res.is_ok() {
                isize::try_from(count).unwrap_or(-1)
            } else {
                -1
            }
        } else {
            virtual_posix_fd_table()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .write_fd(fd, src)
        }
    }
}

/// Closes POSIX/UCRT file descriptor `fd` (`posix_close`).
///
/// # Arguments
///
/// * `fd` - Open POSIX/UCRT file descriptor.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `posix_close` C-ABI symbol."
)]
pub extern "C" fn posix_close(fd: i32) -> i32 {
    if fd < 0 {
        return -1;
    }
    if fd >= 1000 && crate::wasm_host_abi::is_memory_vfs_mode_active() {
        return virtual_posix_fd_table()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .close_fd(fd);
    }
    #[cfg(unix)]
    // SAFETY: Validated `fd >= 0`; OS `close` handles invalid descriptors by returning `-1`.
    unsafe {
        close(fd)
    }
    #[cfg(windows)]
    {
        with_suppressed_ucrt_invalid_param(|| {
            // SAFETY: Validated `fd >= 0`; UCRT `_close` returns `-1` cleanly with invalid-param handler suppressed.
            unsafe { _close(fd) }
        })
    }
    #[cfg(target_family = "wasm")]
    {
        virtual_posix_fd_table()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .close_fd(fd)
    }
}

/// Converts a Windows `FILETIME` (`100 ns` ticks since `1601-01-01`) into Unix epoch seconds.
///
/// # Arguments
///
/// * `ticks_100ns` - Raw 64-bit Windows `FILETIME` counter.
#[must_use]
pub const fn windows_filetime_to_unix_secs(ticks_100ns: u64) -> i64 {
    /// `100 ns` intervals between `1601-01-01T00:00:00Z` and `1970-01-01T00:00:00Z`.
    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
    if ticks_100ns >= EPOCH_DIFF_100NS {
        ((ticks_100ns - EPOCH_DIFF_100NS) / 10_000_000).cast_signed()
    } else {
        0
    }
}

/// Synthesizes POSIX-style `st_mode` bits from Win32 `dwFileAttributes` (`FILE_ATTRIBUTE_READONLY = 0x1`).
///
/// # Arguments
///
/// * `file_attrs` - Win32 `dwFileAttributes` bitmask.
/// * `is_dir` - `true` when the metadata represents a directory.
#[must_use]
pub const fn synthesize_windows_stat_mode(file_attrs: u32, is_dir: bool) -> u64 {
    let readonly = (file_attrs & 0x0001) != 0;
    match (is_dir, readonly) {
        (true, false) => 0o040_755,
        (true, true) => 0o040_555,
        (false, false) => 0o100_644,
        (false, true) => 0o100_444,
    }
}

/// Synthesizes a [`CobPosixStatBuf`] for a virtual file inside [`coblang_fileio::global_memory_vfs`].
///
/// # Arguments
///
/// * `path` - Virtual file path.
#[must_use]
pub(super) fn stat_buf_from_memory_vfs(path: &Path) -> Option<CobPosixStatBuf> {
    crate::rt_pal::ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    if crate::wasi_pal::has_preopened_host_dir() {
        let st = crate::wasi_pal::fs_stat(path).ok()?;
        let fsize = i64::try_from(st.size).unwrap_or(i64::MAX);
        let mtime = i64::try_from(st.mtime_ns / 1_000_000_000).unwrap_or(0);
        return Some(CobPosixStatBuf {
            st_dev: 0,
            st_ino: 0,
            st_mode: synthesize_windows_stat_mode(0, st.is_dir),
            st_nlink: 1,
            st_uid: 0,
            st_gid: 0,
            st_rdev: 0,
            st_size: fsize,
            st_blksize: 4096,
            st_blocks: (fsize.saturating_add(511)) / 512,
            st_atime: mtime,
            st_mtime: mtime,
            st_ctime: mtime,
        });
    }
    let len = {
        use coblang_fileio::VirtualFsBackend as _;
        coblang_fileio::global_memory_vfs().file_len(path)?
    };
    let fsize = i64::try_from(len).unwrap_or(i64::MAX);
    let (ts, _) = coblang_common::current_unix_timestamp_utc();
    Some(CobPosixStatBuf {
        st_dev: 0,
        st_ino: 0,
        st_mode: 0o100_644,
        st_nlink: 1,
        st_uid: 0,
        st_gid: 0,
        st_rdev: 0,
        st_size: fsize,
        st_blksize: 4096,
        st_blocks: (fsize.saturating_add(511)) / 512,
        st_atime: ts,
        st_mtime: ts,
        st_ctime: ts,
    })
}

/// Queries filesystem metadata of `path` into portable [`CobPosixStatBuf`] (`posix_stat`).
///
/// # Arguments
///
/// * `path` - NUL-terminated filesystem path pointer.
/// * `stat_out` - Destination [`CobPosixStatBuf`] pointer.
/// * `buf_size` - Byte capacity at `stat_out` (must be `>= size_of::<CobPosixStatBuf>()`).
///
/// # Safety
///
/// Non-null `path` must be NUL-terminated; non-null `stat_out` with `buf_size >= size_of::<CobPosixStatBuf>()`
/// must reference writable aligned [`CobPosixStatBuf`] storage.
#[unsafe(no_mangle)]
#[expect(unsafe_code, reason = "Exported clean-room `posix_stat` C-ABI symbol.")]
pub unsafe extern "C" fn posix_stat(
    path: *const c_char,
    stat_out: *mut CobPosixStatBuf,
    buf_size: usize,
) -> i32 {
    if path.is_null() || stat_out.is_null() || buf_size < size_of::<CobPosixStatBuf>() {
        return -1;
    }
    // SAFETY: Validated non-null `path`.
    let path_str = unsafe { CStr::from_ptr(path) }.to_string_lossy();
    if crate::wasm_host_abi::is_memory_vfs_mode_active() {
        let Some(vfs_stat) = stat_buf_from_memory_vfs(Path::new(path_str.as_ref())) else {
            return -1;
        };
        // SAFETY: Validated non-null `stat_out` and `buf_size >= size_of::<CobPosixStatBuf>()`.
        unsafe {
            *stat_out = vfs_stat;
        }
        return 0;
    }
    let Ok(meta) = fs::metadata(path_str.as_ref()) else {
        return -1;
    };
    #[cfg(unix)]
    let populated = CobPosixStatBuf {
        st_dev: meta.dev(),
        st_ino: meta.ino(),
        st_mode: u64::from(meta.mode()),
        st_nlink: meta.nlink(),
        st_uid: u64::from(meta.uid()),
        st_gid: u64::from(meta.gid()),
        st_rdev: meta.rdev(),
        st_size: i64::try_from(meta.size()).unwrap_or(i64::MAX),
        st_blksize: i64::try_from(meta.blksize()).unwrap_or(4096),
        st_blocks: i64::try_from(meta.blocks()).unwrap_or(i64::MAX),
        st_atime: meta.atime(),
        st_mtime: meta.mtime(),
        st_ctime: meta.ctime(),
    };
    #[cfg(windows)]
    let populated = {
        use std::os::windows::fs::MetadataExt as _;
        let fsize = i64::try_from(meta.file_size()).unwrap_or(i64::MAX);
        CobPosixStatBuf {
            st_dev: 0,
            st_ino: 0,
            st_mode: synthesize_windows_stat_mode(meta.file_attributes(), meta.is_dir()),
            st_nlink: 1,
            st_uid: 0,
            st_gid: 0,
            st_rdev: 0,
            st_size: fsize,
            st_blksize: 4096,
            st_blocks: (fsize.saturating_add(511)) / 512,
            st_atime: windows_filetime_to_unix_secs(meta.last_access_time()),
            st_mtime: windows_filetime_to_unix_secs(meta.last_write_time()),
            st_ctime: windows_filetime_to_unix_secs(meta.creation_time()),
        }
    };
    #[cfg(target_family = "wasm")]
    let populated = {
        let fsize = i64::try_from(meta.len()).unwrap_or(i64::MAX);
        let ro_bit = u32::from(meta.permissions().readonly());
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|d| i64::try_from(d.as_secs()).ok())
            .unwrap_or(0);
        CobPosixStatBuf {
            st_dev: 0,
            st_ino: 0,
            st_mode: synthesize_windows_stat_mode(ro_bit, meta.is_dir()),
            st_nlink: 1,
            st_uid: 0,
            st_gid: 0,
            st_rdev: 0,
            st_size: fsize,
            st_blksize: 4096,
            st_blocks: (fsize.saturating_add(511)) / 512,
            st_atime: mtime,
            st_mtime: mtime,
            st_ctime: mtime,
        }
    };
    // SAFETY: Validated non-null `stat_out` and `buf_size >= size_of::<CobPosixStatBuf>()`.
    unsafe {
        *stat_out = populated;
    }
    0
}

/// Returns the current thread's C runtime `errno` pointer (`int *`).
#[must_use]
pub fn hosted_errno_ptr() -> *mut i32 {
    #[cfg(any(unix, windows, target_os = "wasi"))]
    #[expect(
        unsafe_code,
        reason = "Queries thread-local `errno` slot from system `libc`."
    )]
    // SAFETY: `__error` / `__errno_location` / `_errno` always returns the calling thread's valid `int *` `errno` slot.
    unsafe {
        #[cfg(target_os = "macos")]
        {
            __error()
        }
        #[cfg(any(all(unix, not(target_os = "macos")), target_os = "wasi"))]
        {
            __errno_location()
        }
        #[cfg(windows)]
        {
            _errno()
        }
    }
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        crate::wasi_pal::__errno_location()
    }
    #[cfg(all(
        target_family = "wasm",
        not(target_os = "wasi"),
        not(target_os = "unknown")
    ))]
    {
        WASM_THREAD_ERRNO.with(core::cell::UnsafeCell::get)
    }
}

/// Returns the active C `<stdio.h>` `FILE *` pointer for `kind`.
///
/// # Arguments
///
/// * `kind` - Which standard stream to query.
#[must_use]
pub fn hosted_stdio_ptr(kind: HostedStdioKind) -> *mut c_void {
    #[cfg(any(unix, windows, target_os = "wasi"))]
    #[expect(
        unsafe_code,
        reason = "Reads standard C runtime `FILE *` stream globals."
    )]
    // SAFETY: Standard `libc` stream pointers are initialized prior to `main`.
    unsafe {
        #[cfg(target_os = "macos")]
        {
            match kind {
                HostedStdioKind::Stdin => __stdinp,
                HostedStdioKind::Stdout => __stdoutp,
                HostedStdioKind::Stderr => __stderrp,
            }
        }
        #[cfg(any(all(unix, not(target_os = "macos")), target_os = "wasi"))]
        {
            match kind {
                HostedStdioKind::Stdin => stdin,
                HostedStdioKind::Stdout => stdout,
                HostedStdioKind::Stderr => stderr,
            }
        }
        #[cfg(windows)]
        {
            let ix = match kind {
                HostedStdioKind::Stdin => 0,
                HostedStdioKind::Stdout => 1,
                HostedStdioKind::Stderr => 2,
            };
            __acrt_iob_func(ix)
        }
    }
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        let idx = match kind {
            HostedStdioKind::Stdin => 0,
            HostedStdioKind::Stdout => 1,
            HostedStdioKind::Stderr => 2,
        };
        crate::wasi_pal::coblang_rt_freestanding_stdio_stream(idx)
    }
    #[cfg(all(
        target_family = "wasm",
        not(target_os = "wasi"),
        not(target_os = "unknown")
    ))]
    {
        /// Static sentinel tokens representing `stdin`, `stdout`, and `stderr` handles on freestanding WASM.
        static WASM_STDIO_TOKENS: [u8; 3] = [0, 1, 2];
        let idx: usize = match kind {
            HostedStdioKind::Stdin => 0,
            HostedStdioKind::Stdout => 1,
            HostedStdioKind::Stderr => 2,
        };
        WASM_STDIO_TOKENS
            .get(idx)
            .map_or(core::ptr::null_mut(), |p| {
                core::ptr::from_ref(p).cast_mut().cast::<c_void>()
            })
    }
}

/// Parses a POSIX `TZ` specification (`std[+/-]hh[:mm[:ss]][dst]`) into `(std_name, dst_name, timezone_secs, daylight)`.
///
/// # Arguments
///
/// * `raw_tz` - Raw `TZ` environment variable string (leading `:` stripped if present).
#[must_use]
pub fn parse_posix_tz_spec(raw_tz: &str) -> (String, String, isize, i32) {
    let s = raw_tz
        .trim()
        .strip_prefix(':')
        .unwrap_or_else(|| raw_tz.trim());
    if s.is_empty() {
        return (String::from("UTC"), String::from("UTC"), 0, 0);
    }
    let bytes = s.as_bytes();
    let mut i = 0_usize;
    let std_name = if bytes.first() == Some(&b'<') {
        i = 1;
        while bytes.get(i).is_some_and(|&c| c != b'>') {
            i += 1;
        }
        let name = s.get(1..i).unwrap_or("UTC");
        if bytes.get(i) == Some(&b'>') {
            i += 1;
        }
        name
    } else {
        while bytes
            .get(i)
            .is_some_and(|&c| !c.is_ascii_digit() && c != b'+' && c != b'-' && c != b',')
        {
            i += 1;
        }
        s.get(..i).unwrap_or("UTC")
    };
    if std_name.is_empty() {
        return (String::from("UTC"), String::from("UTC"), 0, 0);
    }
    let mut sign: isize = 1;
    if bytes.get(i) == Some(&b'-') {
        sign = -1;
        i += 1;
    } else if bytes.get(i) == Some(&b'+') {
        i += 1;
    }
    let mut parts = [0_isize; 3];
    for (p_idx, slot) in parts.iter_mut().enumerate() {
        if p_idx > 0 {
            if bytes.get(i) == Some(&b':') {
                i += 1;
            } else {
                break;
            }
        }
        let start = i;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i > start {
            *slot = s.get(start..i).and_then(|d| d.parse().ok()).unwrap_or(0);
        }
    }
    let [hh, mm, ss] = parts;
    let tz_secs = sign.saturating_mul(hh * 3600 + mm * 60 + ss);
    let rem = s.get(i..).unwrap_or("");
    let dst_raw = rem.strip_prefix('<').map_or_else(
        || {
            let end = rem
                .find(|c: char| c.is_ascii_digit() || matches!(c, '+' | '-' | ','))
                .unwrap_or(rem.len());
            rem.get(..end).unwrap_or("")
        },
        |rest| rest.split('>').next().unwrap_or(""),
    );
    if dst_raw.is_empty() {
        (String::from(std_name), String::from(std_name), tz_secs, 0)
    } else {
        (String::from(std_name), String::from(dst_raw), tz_secs, 1)
    }
}

/// Initializes C timezone globals via `tzset()` and returns `(tzname_ptr, timezone_secs, daylight_flag)`.
#[must_use]
pub fn hosted_tz_globals() -> (*mut *mut c_char, isize, i32) {
    #[cfg(unix)]
    #[expect(
        unsafe_code,
        reason = "Calls POSIX `tzset()` and inspects `tzname`, `timezone`, and `daylight`."
    )]
    // SAFETY: POSIX `tzset` populates process-global `tzname`, `timezone`, and `daylight`.
    unsafe {
        tzset();
        ((&raw mut tzname).cast::<*mut c_char>(), timezone, daylight)
    }
    #[cfg(windows)]
    #[expect(
        unsafe_code,
        reason = "Calls UCRT `_tzset()` and queries `__tzname()`, `__timezone()`, and `__daylight()`."
    )]
    // SAFETY: UCRT `_tzset` initializes internal timezone slots returned by `__tzname`/`__timezone`/`__daylight`.
    unsafe {
        _tzset();
        let tz_sec = (*__timezone()) as isize;
        let dst = *__daylight();
        (__tzname(), tz_sec, dst)
    }
    #[cfg(target_family = "wasm")]
    {
        use std::cell::{RefCell, UnsafeCell};
        use std::ffi::CString;
        thread_local! {
            /// Thread-local pinned `CString` storage for `[std_name, dst_name]` on WebAssembly.
            static WASM_TZ_STRS: RefCell<(CString, CString)> = RefCell::new((
                CString::from(c"UTC"),
                CString::from(c"UTC"),
            ));
            /// Thread-local 2-element `tzname` pointer pair on WebAssembly.
            static WASM_TZNAME: UnsafeCell<[*mut c_char; 2]> = const {
                let utc = c"UTC".as_ptr().cast_mut();
                UnsafeCell::new([utc, utc])
            };
        }
        let raw_tz = crate::with_global_runtime(|rt| rt.lookup_env("TZ"))
            .or_else(|| crate::rt_pal::rt_env_var("TZ"))
            .unwrap_or_default();
        let (std_s, dst_s, tz_sec, dst_flag) = parse_posix_tz_spec(&raw_tz);
        let ptr = WASM_TZ_STRS.with(|strs| {
            let mut guard = strs.borrow_mut();
            guard.0 = CString::new(std_s).unwrap_or_default();
            guard.1 = CString::new(dst_s).unwrap_or_default();
            let p0 = guard.0.as_ptr().cast_mut();
            let p1 = guard.1.as_ptr().cast_mut();
            WASM_TZNAME.with(|slot| {
                #[expect(
                    unsafe_code,
                    reason = "Updates thread-local `tzname` 2-pointer array from pinned thread-local `CString`s."
                )]
                // SAFETY: Single-threaded access to thread-local `WASM_TZNAME`.
                unsafe {
                    *slot.get() = [p0, p1];
                }
                slot.get().cast::<*mut c_char>()
            })
        });
        (ptr, tz_sec, dst_flag)
    }
}

/// Flushes Rust and C standard streams and invokes POSIX `fork()` (returns `-1` with `ENOSYS` on Windows/WASM).
#[must_use]
pub fn posix_fork_flushed() -> i32 {
    let _ignored = crate::rt_pal::rt_stdout().flush();
    let _ignored = crate::rt_pal::rt_stderr().flush();
    #[cfg(unix)]
    #[expect(
        unsafe_code,
        reason = "Flushes C stdio buffers via `fflush(NULL)` before `fork()`."
    )]
    // SAFETY: `fflush(NULL)` flushes all open C output streams; `fork()` duplicates the process.
    unsafe {
        let _ignored = fflush(core::ptr::null_mut());
        fork()
    }
    #[cfg(windows)]
    {
        #[expect(
            unsafe_code,
            reason = "Flushes UCRT stdio buffers before native replay fork or setting `*_errno() = ENOSYS` (`40`)."
        )]
        // SAFETY: `fflush(NULL)` is valid in UCRT.
        unsafe {
            let _ignored = fflush(core::ptr::null_mut());
        }
        if let Some(fork_rc) =
            crate::wasm_host_abi::try_native_replay_fork(crate::is_run_unit_initialized())
        {
            return fork_rc;
        }
        #[expect(
            unsafe_code,
            reason = "Sets UCRT `*_errno() = ENOSYS` (`40`) when `cob_init` is inactive."
        )]
        // SAFETY: `_errno()` returns the calling thread's writable `errno` slot.
        unsafe {
            *_errno() = 40;
        }
        -1
    }
    #[cfg(target_family = "wasm")]
    {
        if let Some(fork_rc) = crate::wasm_host_abi::try_wasm_host_rpc_fork() {
            return fork_rc;
        }
        #[expect(
            unsafe_code,
            reason = "Sets thread-local WASM `errno = ENOSYS` (`52` in WASI) when `fork` is unsupported."
        )]
        // SAFETY: `hosted_errno_ptr()` returns the active thread's valid `i32` slot.
        unsafe {
            *hosted_errno_ptr() = 52;
        }
        -1
    }
}

/// Waits for child `pid` via POSIX `waitpid(pid, &status, 0)` and decodes its exit code (`-1` on failure).
///
/// # Arguments
///
/// * `pid` - Positive child PID to wait for (`<= 0` rejected with `-1`).
#[must_use]
pub fn posix_waitpid_status(pid: i32) -> i32 {
    if pid <= 0 {
        return -1;
    }
    #[cfg(unix)]
    {
        let mut raw_status: c_int = 0;
        #[expect(
            unsafe_code,
            reason = "Calls POSIX `waitpid` with stack-local `raw_status`."
        )]
        // SAFETY: `&raw mut raw_status` is a valid aligned stack `c_int`.
        let waited = unsafe { waitpid(pid, &raw mut raw_status, 0) };
        if waited < 0 {
            return -1;
        }
        decode_wait_status(raw_status)
    }
    #[cfg(windows)]
    {
        if let Some(wait_rc) = crate::wasm_host_abi::try_native_replay_waitpid(pid) {
            return wait_rc;
        }
        #[expect(unsafe_code, reason = "Sets UCRT `errno = ENOSYS` (`40`) on Windows.")]
        // SAFETY: `_errno()` returns the calling thread's writable `errno` slot.
        unsafe {
            *_errno() = 40;
        }
        -1
    }
    #[cfg(target_family = "wasm")]
    {
        if let Some(wait_rc) = crate::wasm_host_abi::try_wasm_host_rpc_waitpid(pid) {
            return if wait_rc < 0 {
                -1
            } else {
                decode_wait_status(wait_rc)
            };
        }
        #[expect(
            unsafe_code,
            reason = "Sets thread-local WASM `errno = ENOSYS` (`52` in WASI) when `waitpid` is unsupported."
        )]
        // SAFETY: `hosted_errno_ptr()` returns the active thread's valid `i32` slot.
        unsafe {
            *hosted_errno_ptr() = 52;
        }
        -1
    }
}

/// Decodes a POSIX `waitpid` status word into exit status (`WEXITSTATUS`) or negative signal code.
///
/// # Arguments
///
/// * `raw_status` - Raw status integer populated by `waitpid`.
#[must_use]
pub const fn decode_wait_status(raw_status: i32) -> i32 {
    let sig = raw_status & 0x7F;
    if sig == 0 {
        (raw_status >> 8) & 0xFF
    } else {
        -sig
    }
}
