//! Clean-room WASI Preview 1 Platform Abstraction Layer (`wasi_pal`).
//!
//! Supports freestanding `wasm32-unknown-unknown` and 64-bit `Memory64` `wasm64-unknown-unknown` targets.
//!
//! Bridges `wasi_snapshot_preview1` host imports through a static low-memory (`< 4 GiB`) `.bss`
//! bounce buffer so 32-bit WASI pointers remain sound even when `wasm64` linear memory grows past
//! 4 GiB, while auto-detecting at startup whether a preopened host directory (`wasmtime --dir=.`)
//! is present versus pure in-memory browser/Node.js execution (`instantiateCoblangModule`).

#![expect(
    unsafe_code,
    reason = "Audited WASI Preview 1 WITX host import calls through static low-memory bounce buffers."
)]

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::{self, ErrorKind, Read, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use coblang_common::{CoblangError, Result};
use coblang_fileio::{
    BackendWriteBuffering, FilePresence, HostFsDelegate, RandomAccessStream, StorageBackend,
    StorageOpenRequest, VirtualFsBackend,
};

/// WASI `CLOCKID_REALTIME` (`0`).
const WASI_CLOCK_REALTIME: u32 = 0;
/// WASI `CLOCKID_MONOTONIC` (`1`).
const WASI_CLOCK_MONOTONIC: u32 = 1;
/// WASI `LOOKUPFLAGS_SYMLINK_FOLLOW` (`1`).
const WASI_LOOKUP_SYMLINK_FOLLOW: u32 = 1;
/// WASI `OFLAGS_CREAT` (`1`).
const WASI_OFLAGS_CREAT: u32 = 1;
/// WASI `OFLAGS_DIRECTORY` (`2`).
const WASI_OFLAGS_DIRECTORY: u32 = 2;
/// WASI `OFLAGS_EXCL` (`4`).
const WASI_OFLAGS_EXCL: u32 = 4;
/// WASI `OFLAGS_TRUNC` (`8`).
const WASI_OFLAGS_TRUNC: u32 = 8;
/// WASI `FDFLAGS_APPEND` (`1`).
const WASI_FDFLAGS_APPEND: u32 = 1;
/// WASI `WHENCE_SET` (`0`).
const WASI_WHENCE_SET: u32 = 0;
/// WASI `WHENCE_CUR` (`1`).
const WASI_WHENCE_CUR: u32 = 1;
/// WASI `WHENCE_END` (`2`).
const WASI_WHENCE_END: u32 = 2;
/// WASI `FILETYPE_DIRECTORY` (`3`).
const WASI_FILETYPE_DIRECTORY: u8 = 3;
/// WASI `EVENTTYPE_CLOCK` (`0`).
const WASI_EVENTTYPE_CLOCK: u8 = 0;
/// WASI `EVENTTYPE_FD_READ` (`1`).
const WASI_EVENTTYPE_FD_READ: u8 = 1;
/// Full WASI Preview 1 base/inheriting rights mask (`0x1FFF_FFFF`).
const WASI_RIGHTS_ALL: u64 = 0x1FFF_FFFF;
/// WASI `RIGHTS_FD_DATASYNC` (`1 << 0`).
const WASI_RIGHTS_FD_DATASYNC: u64 = 1_u64 << 0;
/// WASI `RIGHTS_FD_READ` (`1 << 1`).
const WASI_RIGHTS_FD_READ: u64 = 1_u64 << 1;
/// WASI `RIGHTS_FD_SEEK` (`1 << 2`).
const WASI_RIGHTS_FD_SEEK: u64 = 1_u64 << 2;
/// WASI `RIGHTS_FD_TELL` (`1 << 5`).
const WASI_RIGHTS_FD_TELL: u64 = 1_u64 << 5;
/// WASI `RIGHTS_FD_WRITE` (`1 << 6`).
const WASI_RIGHTS_FD_WRITE: u64 = 1_u64 << 6;
/// WASI `RIGHTS_FD_ALLOCATE` (`1 << 8`).
const WASI_RIGHTS_FD_ALLOCATE: u64 = 1_u64 << 8;
/// WASI `RIGHTS_FD_FILESTAT_SET_SIZE` (`1 << 22`).
const WASI_RIGHTS_FD_FILESTAT_SET_SIZE: u64 = 1_u64 << 22;
/// Read-only WASI file rights mask (omits write/resize bits so `0444` files open cleanly).
const WASI_RIGHTS_READ_ONLY: u64 = WASI_RIGHTS_ALL
    & !(WASI_RIGHTS_FD_DATASYNC
        | WASI_RIGHTS_FD_WRITE
        | WASI_RIGHTS_FD_ALLOCATE
        | WASI_RIGHTS_FD_FILESTAT_SET_SIZE);
/// Directory WASI base rights mask (omits file-stream read/write/seek bits so `OFLAGS_DIRECTORY` opens cleanly).
const WASI_RIGHTS_DIR: u64 =
    WASI_RIGHTS_READ_ONLY & !(WASI_RIGHTS_FD_READ | WASI_RIGHTS_FD_SEEK | WASI_RIGHTS_FD_TELL);
/// Byte capacity of the static low-memory I/O bounce buffer (`64 KiB`).
const LOW_IO_BUF_CAP: usize = 65_536;
/// Byte capacity of each static low-memory path buffer (`4 KiB`).
const LOW_PATH_BUF_CAP: usize = 4_096;

#[expect(
    unsafe_code,
    reason = "Audited `wasi_snapshot_preview1` WITX host import declarations."
)]
#[link(wasm_import_module = "wasi_snapshot_preview1")]
unsafe extern "C" {
    /// Queries argument count and cumulative UTF-8 buffer byte size.
    ///
    /// # Arguments
    ///
    /// * `argc_ptr` - 32-bit linear-memory address receiving `u32` argument count.
    /// * `argv_buf_size_ptr` - 32-bit linear-memory address receiving `u32` byte size.
    fn args_sizes_get(argc_ptr: u32, argv_buf_size_ptr: u32) -> i32;

    /// Copies NUL-terminated `argv` strings and 32-bit pointer table into linear memory.
    ///
    /// # Arguments
    ///
    /// * `argv_ptr` - 32-bit linear-memory address of `u32` pointer array.
    /// * `argv_buf_ptr` - 32-bit linear-memory address of byte buffer.
    fn args_get(argv_ptr: u32, argv_buf_ptr: u32) -> i32;

    /// Queries environment variable count and cumulative `KEY=VALUE\0` byte size.
    ///
    /// # Arguments
    ///
    /// * `count_ptr` - 32-bit linear-memory address receiving `u32` entry count.
    /// * `buf_size_ptr` - 32-bit linear-memory address receiving `u32` byte size.
    fn environ_sizes_get(count_ptr: u32, buf_size_ptr: u32) -> i32;

    /// Copies NUL-terminated `KEY=VALUE` strings and 32-bit pointer table into linear memory.
    ///
    /// # Arguments
    ///
    /// * `environ_ptr` - 32-bit linear-memory address of `u32` pointer array.
    /// * `environ_buf_ptr` - 32-bit linear-memory address of byte buffer.
    fn environ_get(environ_ptr: u32, environ_buf_ptr: u32) -> i32;

    /// Reads clock `id` in nanoseconds into `time_out_ptr`.
    ///
    /// # Arguments
    ///
    /// * `id` - WASI clock identifier (`0` = realtime, `1` = monotonic).
    /// * `precision` - Requested precision in nanoseconds.
    /// * `time_out_ptr` - 32-bit linear-memory address receiving `u64` nanoseconds.
    fn clock_time_get(id: u32, precision: u64, time_out_ptr: u32) -> i32;

    /// Writes `ciovec` buffers to `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open WASI file descriptor.
    /// * `iovs_ptr` - 32-bit linear-memory address of `(ptr: u32, len: u32)` array.
    /// * `iovs_len` - Number of `ciovec` entries.
    /// * `nwritten_ptr` - 32-bit linear-memory address receiving `u32` bytes written.
    fn fd_write(fd: i32, iovs_ptr: u32, iovs_len: u32, nwritten_ptr: u32) -> i32;

    /// Reads from `fd` into `iovec` buffers.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open WASI file descriptor.
    /// * `iovs_ptr` - 32-bit linear-memory address of `(ptr: u32, len: u32)` array.
    /// * `iovs_len` - Number of `iovec` entries.
    /// * `nread_ptr` - 32-bit linear-memory address receiving `u32` bytes read.
    fn fd_read(fd: i32, iovs_ptr: u32, iovs_len: u32, nread_ptr: u32) -> i32;

    /// Closes open WASI file descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open WASI file descriptor.
    fn fd_close(fd: i32) -> i32;

    /// Queries preopen metadata (`tag` + `pr_name_len`) for `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Candidate preopened WASI directory descriptor.
    /// * `buf_ptr` - 32-bit linear-memory address of 8-byte `prestat` struct.
    fn fd_prestat_get(fd: i32, buf_ptr: u32) -> i32;

    /// Copies the preopened directory path name of `fd` into `path_ptr[0..path_len]`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Preopened WASI directory descriptor.
    /// * `path_ptr` - 32-bit linear-memory destination buffer address.
    /// * `path_len` - Expected byte length from `fd_prestat_get`.
    fn fd_prestat_dir_name(fd: i32, path_ptr: u32, path_len: u32) -> i32;

    /// Repositions file cursor of `fd` by `(offset, whence)`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open WASI file descriptor.
    /// * `offset` - Signed 64-bit byte delta.
    /// * `whence` - Base (`0` = SET, `1` = CUR, `2` = END).
    /// * `newoffset_ptr` - 32-bit linear-memory address receiving `u64` new offset.
    fn fd_seek(fd: i32, offset: i64, whence: u32, newoffset_ptr: u32) -> i32;

    /// Flushes data and metadata of `fd` to durable storage.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open WASI file descriptor.
    fn fd_sync(fd: i32) -> i32;

    /// Reads 64-byte `filestat_t` metadata for open `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open WASI file descriptor.
    /// * `buf_ptr` - 32-bit linear-memory address of 64-byte `filestat_t`.
    fn fd_filestat_get(fd: i32, buf_ptr: u32) -> i32;

    /// Adjusts file byte size of open `fd` to `size`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open WASI file descriptor.
    /// * `size` - Target logical byte size.
    fn fd_filestat_set_size(fd: i32, size: u64) -> i32;

    /// Reads 24-byte `dirent_t` directory entries starting at `cookie` from open directory `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open WASI directory descriptor.
    /// * `buf_ptr` - 32-bit linear-memory destination buffer address.
    /// * `buf_len` - Capacity of `buf_ptr` in bytes.
    /// * `cookie` - Directory cursor (`0` at start, `d_next` on continuation).
    /// * `bufused_ptr` - 32-bit linear-memory address receiving `u32` bytes populated.
    fn fd_readdir(fd: i32, buf_ptr: u32, buf_len: u32, cookie: u64, bufused_ptr: u32) -> i32;

    /// Opens or creates a file relative to preopened directory `dirfd`.
    ///
    /// # Arguments
    ///
    /// * `dirfd` - Base preopened directory descriptor.
    /// * `dirflags` - Lookup flags (`WASI_LOOKUP_SYMLINK_FOLLOW`).
    /// * `path_ptr` - 32-bit linear-memory address of UTF-8 relative path.
    /// * `path_len` - Byte length of UTF-8 relative path.
    /// * `oflags` - Creation/truncation flags (`WASI_OFLAGS_*`).
    /// * `fs_rights_base` - Base rights bitmask.
    /// * `fs_rights_inheriting` - Inheriting rights bitmask.
    /// * `fdflags` - Descriptor flags (`WASI_FDFLAGS_*`).
    /// * `opened_fd_ptr` - 32-bit linear-memory address receiving opened `i32` fd.
    fn path_open(
        dirfd: i32,
        dirflags: u32,
        path_ptr: u32,
        path_len: u32,
        oflags: u32,
        fs_rights_base: u64,
        fs_rights_inheriting: u64,
        fdflags: u32,
        opened_fd_ptr: u32,
    ) -> i32;

    /// Reads 64-byte `filestat_t` metadata for `path` relative to `dirfd`.
    ///
    /// # Arguments
    ///
    /// * `dirfd` - Base preopened directory descriptor.
    /// * `flags` - Lookup flags (`WASI_LOOKUP_SYMLINK_FOLLOW`).
    /// * `path_ptr` - 32-bit linear-memory address of UTF-8 relative path.
    /// * `path_len` - Byte length of UTF-8 relative path.
    /// * `buf_ptr` - 32-bit linear-memory address of 64-byte `filestat_t`.
    fn path_filestat_get(dirfd: i32, flags: u32, path_ptr: u32, path_len: u32, buf_ptr: u32)
    -> i32;

    /// Unlinks a non-directory entry relative to `dirfd`.
    ///
    /// # Arguments
    ///
    /// * `dirfd` - Base preopened directory descriptor.
    /// * `path_ptr` - 32-bit linear-memory address of UTF-8 relative path.
    /// * `path_len` - Byte length of UTF-8 relative path.
    fn path_unlink_file(dirfd: i32, path_ptr: u32, path_len: u32) -> i32;

    /// Atomically renames `(old_fd, old_path)` to `(new_fd, new_path)`.
    ///
    /// # Arguments
    ///
    /// * `old_fd` - Source directory descriptor.
    /// * `old_path_ptr` - 32-bit linear-memory address of source relative path.
    /// * `old_path_len` - Byte length of source relative path.
    /// * `new_fd` - Destination directory descriptor.
    /// * `new_path_ptr` - 32-bit linear-memory address of destination relative path.
    /// * `new_path_len` - Byte length of destination relative path.
    fn path_rename(
        old_fd: i32,
        old_path_ptr: u32,
        old_path_len: u32,
        new_fd: i32,
        new_path_ptr: u32,
        new_path_len: u32,
    ) -> i32;

    /// Creates a directory relative to `dirfd`.
    ///
    /// # Arguments
    ///
    /// * `dirfd` - Base preopened directory descriptor.
    /// * `path_ptr` - 32-bit linear-memory address of UTF-8 relative path.
    /// * `path_len` - Byte length of UTF-8 relative path.
    fn path_create_directory(dirfd: i32, path_ptr: u32, path_len: u32) -> i32;

    /// Removes an empty directory relative to `dirfd`.
    ///
    /// # Arguments
    ///
    /// * `dirfd` - Base preopened directory descriptor.
    /// * `path_ptr` - 32-bit linear-memory address of UTF-8 relative path.
    /// * `path_len` - Byte length of UTF-8 relative path.
    fn path_remove_directory(dirfd: i32, path_ptr: u32, path_len: u32) -> i32;

    /// Concurrently polls `nsubscriptions` clock / FD readiness subscriptions.
    ///
    /// # Arguments
    ///
    /// * `in_ptr` - 32-bit linear-memory address of `48`-byte `subscription_t` array.
    /// * `out_ptr` - 32-bit linear-memory address of `32`-byte `event_t` array.
    /// * `nsubscriptions` - Number of input subscriptions.
    /// * `nevents_ptr` - 32-bit linear-memory address receiving `u32` event count.
    fn poll_oneoff(in_ptr: u32, out_ptr: u32, nsubscriptions: u32, nevents_ptr: u32) -> i32;

    /// Terminates the WASI guest instance immediately with exit status `rval`.
    ///
    /// # Arguments
    ///
    /// * `rval` - Process exit code.
    fn proc_exit(rval: i32) -> !;
}

/// Bundled WASI `path_open` parameters passed through [`WasiSyscallVtable::path_open`].
#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub struct WasiPathOpenReq {
    /// Base preopened directory descriptor.
    pub dirfd: i32,
    /// Lookup flags (`WASI_LOOKUP_SYMLINK_FOLLOW`).
    pub dirflags: u32,
    /// 32-bit linear-memory address of UTF-8 relative path.
    pub path_ptr: u32,
    /// Byte length of UTF-8 relative path.
    pub path_len: u32,
    /// Creation/truncation flags (`WASI_OFLAGS_*`).
    pub oflags: u32,
    /// Base capability rights bitmask.
    pub fs_rights_base: u64,
    /// Inheriting capability rights bitmask.
    pub fs_rights_inheriting: u64,
    /// Descriptor flags (`WASI_FDFLAGS_*`).
    pub fdflags: u32,
    /// 32-bit linear-memory address receiving opened `i32` descriptor.
    pub opened_fd_ptr: u32,
}

/// Forwards a [`WasiPathOpenReq`] to `wasi_snapshot_preview1::path_open`.
///
/// # Arguments
///
/// * `req` - Bundled WASI `path_open` parameters.
///
/// # Safety
///
/// `req.path_ptr` and `req.opened_fd_ptr` must reference valid low-memory buffers.
unsafe fn real_wasi_path_open(req: WasiPathOpenReq) -> i32 {
    // SAFETY: Caller guarantees `req.path_ptr` and `req.opened_fd_ptr` reside in `WASI_BOUNCE`.
    unsafe {
        path_open(
            req.dirfd,
            req.dirflags,
            req.path_ptr,
            req.path_len,
            req.oflags,
            req.fs_rights_base,
            req.fs_rights_inheriting,
            req.fdflags,
            req.opened_fd_ptr,
        )
    }
}

/// Pluggable WASI Preview 1 syscall table enabling deterministic fault-injection testing.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct WasiSyscallVtable {
    /// WASI `args_sizes_get` import hook.
    pub args_sizes_get: unsafe extern "C" fn(u32, u32) -> i32,
    /// WASI `args_get` import hook.
    pub args_get: unsafe extern "C" fn(u32, u32) -> i32,
    /// WASI `environ_sizes_get` import hook.
    pub environ_sizes_get: unsafe extern "C" fn(u32, u32) -> i32,
    /// WASI `environ_get` import hook.
    pub environ_get: unsafe extern "C" fn(u32, u32) -> i32,
    /// WASI `clock_time_get` import hook.
    pub clock_time_get: unsafe extern "C" fn(u32, u64, u32) -> i32,
    /// WASI `fd_write` import hook.
    pub fd_write: unsafe extern "C" fn(i32, u32, u32, u32) -> i32,
    /// WASI `fd_read` import hook.
    pub fd_read: unsafe extern "C" fn(i32, u32, u32, u32) -> i32,
    /// WASI `fd_close` import hook.
    pub fd_close: unsafe extern "C" fn(i32) -> i32,
    /// WASI `fd_prestat_get` import hook.
    pub fd_prestat_get: unsafe extern "C" fn(i32, u32) -> i32,
    /// WASI `fd_prestat_dir_name` import hook.
    pub fd_prestat_dir_name: unsafe extern "C" fn(i32, u32, u32) -> i32,
    /// WASI `fd_seek` import hook.
    pub fd_seek: unsafe extern "C" fn(i32, i64, u32, u32) -> i32,
    /// WASI `fd_sync` import hook.
    pub fd_sync: unsafe extern "C" fn(i32) -> i32,
    /// WASI `fd_filestat_get` import hook.
    pub fd_filestat_get: unsafe extern "C" fn(i32, u32) -> i32,
    /// WASI `fd_filestat_set_size` import hook.
    pub fd_filestat_set_size: unsafe extern "C" fn(i32, u64) -> i32,
    /// WASI `fd_readdir` import hook.
    pub fd_readdir: unsafe extern "C" fn(i32, u32, u32, u64, u32) -> i32,
    /// WASI `path_open` import hook accepting [`WasiPathOpenReq`].
    pub path_open: unsafe fn(WasiPathOpenReq) -> i32,
    /// WASI `path_filestat_get` import hook.
    pub path_filestat_get: unsafe extern "C" fn(i32, u32, u32, u32, u32) -> i32,
    /// WASI `path_unlink_file` import hook.
    pub path_unlink_file: unsafe extern "C" fn(i32, u32, u32) -> i32,
    /// WASI `path_rename` import hook.
    pub path_rename: unsafe extern "C" fn(i32, u32, u32, i32, u32, u32) -> i32,
    /// WASI `path_create_directory` import hook.
    pub path_create_directory: unsafe extern "C" fn(i32, u32, u32) -> i32,
    /// WASI `path_remove_directory` import hook.
    pub path_remove_directory: unsafe extern "C" fn(i32, u32, u32) -> i32,
    /// WASI `poll_oneoff` import hook.
    pub poll_oneoff: unsafe extern "C" fn(u32, u32, u32, u32) -> i32,
}

impl core::fmt::Debug for WasiSyscallVtable {
    /// Formats an opaque summary of [`WasiSyscallVtable`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("WasiSyscallVtable")
    }
}

/// Default production [`WasiSyscallVtable`] backed by `wasi_snapshot_preview1` host imports.
const REAL_WASI_VTABLE: WasiSyscallVtable = WasiSyscallVtable {
    args_sizes_get,
    args_get,
    environ_sizes_get,
    environ_get,
    clock_time_get,
    fd_write,
    fd_read,
    fd_close,
    fd_prestat_get,
    fd_prestat_dir_name,
    fd_seek,
    fd_sync,
    fd_filestat_get,
    fd_filestat_set_size,
    fd_readdir,
    path_open: real_wasi_path_open,
    path_filestat_get,
    path_unlink_file,
    path_rename,
    path_create_directory,
    path_remove_directory,
    poll_oneoff,
};

/// Process-wide active [`WasiSyscallVtable`] slot.
static ACTIVE_WASI_VTABLE: Mutex<WasiSyscallVtable> = Mutex::new(REAL_WASI_VTABLE);

/// Returns the default production [`WasiSyscallVtable`].
#[doc(hidden)]
#[must_use]
pub const fn default_wasi_syscall_vtable() -> WasiSyscallVtable {
    REAL_WASI_VTABLE
}

/// Snapshots the currently active [`WasiSyscallVtable`].
#[inline]
fn wasi_sys() -> WasiSyscallVtable {
    *ACTIVE_WASI_VTABLE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Temporarily overrides [`ACTIVE_WASI_VTABLE`] with `vtable` for the duration of `op`.
///
/// # Arguments
///
/// * `vtable` - Replacement WASI syscall table.
/// * `op` - Closure executed while `vtable` is active.
#[doc(hidden)]
pub fn with_wasi_syscall_vtable(vtable: WasiSyscallVtable, op: &mut dyn FnMut()) {
    let prev = {
        let mut guard = ACTIVE_WASI_VTABLE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        core::mem::replace(&mut *guard, vtable)
    };
    op();
    *ACTIVE_WASI_VTABLE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = prev;
}

/// Static `.bss` bounce buffer keeping all WASI Preview 1 linear-memory addresses `< 4 GiB`
/// on both `wasm32-unknown-unknown` and 64-bit `wasm64-unknown-unknown`.
#[repr(C, align(8))]
struct WasiLowBounceBuffer {
    /// 64 KiB bulk data transfer buffer.
    bytes: [u8; LOW_IO_BUF_CAP],
    /// Primary 4 KiB relative path scratch buffer.
    path_a: [u8; LOW_PATH_BUF_CAP],
    /// Secondary 4 KiB relative path scratch buffer (for `path_rename`).
    path_b: [u8; LOW_PATH_BUF_CAP],
    /// 32-bit `(buf_ptr, buf_len)` `iovec` / `ciovec` slots.
    iovs: [u32; 4],
    /// Two 48-byte `subscription_t` slots (`96` bytes, 8-byte aligned).
    subs: [u8; 96],
    /// Two 32-byte `event_t` slots (`64` bytes, 8-byte aligned).
    events: [u8; 64],
    /// 64-byte `filestat_t` buffer.
    filestat: [u8; 64],
    /// 32-byte scalar out-parameter scratch (`nread`, `nwritten`, `newoffset`, `opened_fd`, `prestat`).
    scalars: [u8; 32],
}

/// Singleton `.bss`-allocated low-memory WASI bounce buffer.
static WASI_BOUNCE: Mutex<WasiLowBounceBuffer> = Mutex::new(WasiLowBounceBuffer {
    bytes: [0; LOW_IO_BUF_CAP],
    path_a: [0; LOW_PATH_BUF_CAP],
    path_b: [0; LOW_PATH_BUF_CAP],
    iovs: [0; 4],
    subs: [0; 96],
    events: [0; 64],
    filestat: [0; 64],
    scalars: [0; 32],
});

/// Executes `op` with exclusive access to [`WASI_BOUNCE`], recovering cleanly if poisoned.
///
/// # Arguments
///
/// * `op` - Closure operating on the low-memory bounce buffer.
fn with_bounce<R>(op: impl FnOnce(&mut WasiLowBounceBuffer) -> R) -> R {
    let mut guard = WASI_BOUNCE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    op(&mut guard)
}

/// Converts a guest pointer inside [`WASI_BOUNCE`] to a 32-bit WASI linear-memory offset.
///
/// # Arguments
///
/// * `ptr` - Pointer residing in static `.bss` low memory (`< 4 GiB`).
#[inline]
fn low_ptr_u32<T>(ptr: *const T) -> u32 {
    u32::try_from(ptr.addr()).unwrap_or(0)
}

/// Converts a raw WASI errno integer into an [`io::Error`].
///
/// # Arguments
///
/// * `errno` - Non-zero WASI `errno` code.
fn wasi_errno_to_io_error(errno: i32) -> io::Error {
    let kind = match errno {
        2 | 63 | 76 => ErrorKind::PermissionDenied,
        6 => ErrorKind::WouldBlock,
        8 | 28 => ErrorKind::InvalidInput,
        17 | 20 => ErrorKind::AlreadyExists,
        24 => ErrorKind::FileTooLarge,
        27 => ErrorKind::Interrupted,
        31 => ErrorKind::IsADirectory,
        44 => ErrorKind::NotFound,
        51 => ErrorKind::StorageFull,
        52 => ErrorKind::Unsupported,
        54 => ErrorKind::NotADirectory,
        55 => ErrorKind::DirectoryNotEmpty,
        64 => ErrorKind::BrokenPipe,
        66 => ErrorKind::ReadOnlyFilesystem,
        73 => ErrorKind::TimedOut,
        _ => ErrorKind::Other,
    };
    io::Error::new(kind, format!("WASI errno {errno}"))
}

/// Maps a WASI errno code to standard POSIX `errno` numbering for C companion compatibility.
///
/// # Arguments
///
/// * `wasi_err` - Raw WASI Preview 1 error code.
const fn wasi_errno_to_posix(wasi_err: i32) -> c_int {
    match wasi_err {
        2 | 63 | 76 => 13, // EACCES
        6 => 11,           // EAGAIN
        8 => 9,            // EBADF
        20 => 17,          // EEXIST
        28 => 22,          // EINVAL
        31 => 21,          // EISDIR
        44 => 2,           // ENOENT
        52 => 38,          // ENOSYS
        54 => 20,          // ENOTDIR
        55 => 39,          // ENOTEMPTY
        64 => 32,          // EPIPE
        _ => 5,            // EIO
    }
}

/// Discovered preopened host directories from `fd_prestat_get` (`fd = 3..16`).
#[derive(Debug)]
struct PreopenState {
    /// Primary working-directory preopen FD (`"."` or first preopen).
    dot_fd: Option<i32>,
    /// Absolute host directory preopens `(clean_prefix, fd)` sorted longest-prefix first.
    abs_preopens: Vec<(String, i32)>,
    /// Initial absolute host working directory path discovered from preopens, if any.
    initial_host_cwd: String,
}

/// Probes `fd = 3..16` against the active [`WasiSyscallVtable`] to discover preopened directories.
fn discover_preopen_state() -> PreopenState {
    let sys = wasi_sys();
    with_bounce(|b| {
        let mut dot_fd = None;
        let mut abs_preopens: Vec<(String, i32)> = Vec::new();
        let mut initial_host_cwd = None;

        for fd in 3..16 {
            b.scalars[..8].fill(0);
            let prestat_ptr = low_ptr_u32(b.scalars.as_ptr());
            // SAFETY: `prestat_ptr` points to 8 writable bytes inside `.bss` `WASI_BOUNCE`.
            let rc = unsafe { (sys.fd_prestat_get)(fd, prestat_ptr) };
            if rc != 0 || b.scalars[0] != 0 {
                continue;
            }
            let name_len =
                u32::from_le_bytes([b.scalars[4], b.scalars[5], b.scalars[6], b.scalars[7]]);
            let cap = usize::try_from(name_len).unwrap_or(0).min(LOW_PATH_BUF_CAP);
            let path_ptr = low_ptr_u32(b.path_a.as_ptr());
            // SAFETY: `path_ptr` points to `LOW_PATH_BUF_CAP` bytes inside `.bss` `WASI_BOUNCE`.
            if unsafe { (sys.fd_prestat_dir_name)(fd, path_ptr, u32::try_from(cap).unwrap_or(0)) }
                != 0
            {
                continue;
            }
            let raw_slice = b.path_a.get(..cap).unwrap_or(&[]);
            let trimmed = raw_slice.strip_suffix(b"\0").unwrap_or(raw_slice);
            let dir_name = String::from_utf8_lossy(trimmed).into_owned();
            if dir_name == "." || dir_name.is_empty() {
                if dot_fd.is_none() {
                    dot_fd = Some(fd);
                }
            } else if dir_name == "/tmp" {
                abs_preopens.push((String::from("/tmp"), fd));
            } else {
                let clean = dir_name.trim_end_matches('/').to_string();
                if initial_host_cwd.is_none() && !clean.is_empty() {
                    initial_host_cwd = Some(clean.clone());
                }
                if !clean.is_empty() {
                    abs_preopens.push((clean, fd));
                }
                if dot_fd.is_none() {
                    dot_fd = Some(fd);
                }
            }
        }
        abs_preopens.sort_by_key(|a| core::cmp::Reverse(a.0.len()));
        PreopenState {
            dot_fd,
            abs_preopens,
            initial_host_cwd: initial_host_cwd.unwrap_or_else(|| String::from("/")),
        }
    })
}

/// Executes [`discover_preopen_state`] directly for deterministic preopen-discovery unit tests.
#[doc(hidden)]
#[must_use]
pub fn probe_preopens_for_test() -> (Option<i32>, Vec<(String, i32)>, String) {
    let st = discover_preopen_state();
    (st.dot_fd, st.abs_preopens, st.initial_host_cwd)
}

/// Probes `fd = 3..16` once to discover Wasmtime preopened directories (`--dir=.`, `--dir=/tmp`, etc.).
fn preopen_state() -> &'static PreopenState {
    /// Cached startup preopen table.
    static STATE: OnceLock<PreopenState> = OnceLock::new();
    STATE.get_or_init(discover_preopen_state)
}

/// Returns `true` when the WASI host provided at least one preopened filesystem directory (`wasmtime --dir=.`).
#[must_use]
pub fn has_preopened_host_dir() -> bool {
    preopen_state().dot_fd.is_some()
}

/// Resolves the initial virtual working directory from `$PWD` or discovered preopens.
#[must_use]
fn resolve_initial_virtual_cwd() -> PathBuf {
    let init = env_var("PWD")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| preopen_state().initial_host_cwd.clone());
    PathBuf::from(init)
}

/// Exposes [`resolve_initial_virtual_cwd`] for deterministic `$PWD` fallback unit tests.
#[doc(hidden)]
#[must_use]
pub fn resolve_initial_cwd_for_test() -> PathBuf {
    resolve_initial_virtual_cwd()
}

/// Mutable virtual current-working-directory state (`CBL_GET_CURRENT_DIR` / `CBL_CHANGE_DIR`).
fn virtual_cwd_slot() -> &'static Mutex<PathBuf> {
    /// Lazily initialized virtual working directory.
    static CWD: OnceLock<Mutex<PathBuf>> = OnceLock::new();
    CWD.get_or_init(|| Mutex::new(resolve_initial_virtual_cwd()))
}

/// Returns the current virtual working directory path.
#[must_use]
pub fn current_dir() -> PathBuf {
    virtual_cwd_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Updates the virtual working directory after validating that `target` exists as a directory.
///
/// # Arguments
///
/// * `target` - Candidate new working directory path.
///
/// # Errors
///
/// Returns [`io::Error`] (`NotFound`) when `target` is not an existing directory.
pub fn set_current_dir(target: &Path) -> io::Result<()> {
    let candidate = if target.has_root() {
        normalize_lexical_path(target)
    } else {
        normalize_lexical_path(&current_dir().join(target))
    };
    if has_preopened_host_dir() && !fs_is_dir(&candidate) {
        return Err(io::Error::new(
            ErrorKind::NotFound,
            format!("directory not found: `{}`", candidate.display()),
        ));
    }
    {
        let mut guard = virtual_cwd_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = candidate;
    }
    Ok(())
}

/// Normalizes `.` and `..` path components lexically without host syscalls.
///
/// # Arguments
///
/// * `path` - Input path to normalize.
#[must_use]
fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut is_abs = false;
    for comp in path.components() {
        match comp {
            Component::RootDir => {
                is_abs = true;
                out = PathBuf::from("/");
            }
            Component::CurDir | Component::Prefix(_) => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    let _ignored = out.pop();
                } else if !is_abs {
                    out.push("..");
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Resolves `path` against an already-validated `(default_fd, st)` preopen state.
///
/// # Arguments
///
/// * `default_fd` - Default `"."` preopen descriptor.
/// * `st` - Discovered [`PreopenState`].
/// * `path` - Relative or rooted guest filesystem path.
fn resolve_preopen_with_default(default_fd: i32, st: &PreopenState, path: &Path) -> (i32, String) {
    let effective = if path.has_root() {
        normalize_lexical_path(path)
    } else {
        let cwd = current_dir();
        let base_init = Path::new(&st.initial_host_cwd);
        if cwd == base_init {
            normalize_lexical_path(path)
        } else {
            normalize_lexical_path(&cwd.join(path))
        }
    };
    let raw = effective.to_string_lossy().replace('\\', "/");
    if raw.starts_with('/') {
        for (prefix, fd) in &st.abs_preopens {
            if &raw == prefix {
                return (*fd, String::from("."));
            }
            if let Some(rest) = raw.strip_prefix(prefix)
                && let Some(rel) = rest.strip_prefix('/')
            {
                return (*fd, String::from(rel.trim_matches('/')));
            }
        }
        let stripped = raw.trim_start_matches('/');
        return (
            default_fd,
            if stripped.is_empty() {
                String::from(".")
            } else {
                String::from(stripped)
            },
        );
    }
    (default_fd, raw)
}

/// Resolves a guest path into `(dir_fd, relative_wasi_path)` against discovered preopens and virtual CWD.
///
/// # Arguments
///
/// * `path` - Relative or absolute guest filesystem path.
///
/// # Errors
///
/// Returns [`io::Error`] (`Unsupported`) if no preopened directory matches.
fn resolve_preopen_target(path: &Path) -> io::Result<(i32, String)> {
    let st = preopen_state();
    let Some(default_fd) = st.dot_fd else {
        return Err(io::Error::new(
            ErrorKind::Unsupported,
            "no WASI preopened directory available",
        ));
    };
    Ok(resolve_preopen_with_default(default_fd, st, path))
}

/// Copies `rel` into `dst[..rel.len()]` and returns `(ptr_u32, len_u32)`.
///
/// # Arguments
///
/// * `dst` - Low-memory path buffer (`LOW_PATH_BUF_CAP` bytes).
/// * `rel` - Relative UTF-8 path string.
///
/// # Errors
///
/// Returns [`io::Error`] (`InvalidInput`) if `rel.len() > dst.len()`.
fn stage_low_path(dst: &mut [u8; LOW_PATH_BUF_CAP], rel: &str) -> io::Result<(u32, u32)> {
    let bytes = rel.as_bytes();
    let Some(target) = dst.get_mut(..bytes.len()) else {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "WASI path too long",
        ));
    };
    target.copy_from_slice(bytes);
    Ok((
        low_ptr_u32(dst.as_ptr()),
        u32::try_from(bytes.len()).unwrap_or(0),
    ))
}

/// Opens a WASI file descriptor relative to preopened directories using default rights for `oflags`.
///
/// # Arguments
///
/// * `path` - Guest path to open.
/// * `oflags` - `WASI_OFLAGS_*` creation/directory/truncation mask.
/// * `fdflags` - `WASI_FDFLAGS_*` append/sync mask.
///
/// # Errors
///
/// Returns [`io::Error`] mapped from the WASI `path_open` return code.
pub fn wasi_open_path(path: &Path, oflags: u32, fdflags: u32) -> io::Result<i32> {
    let rights_base = if (oflags & WASI_OFLAGS_DIRECTORY) != 0 {
        WASI_RIGHTS_DIR
    } else {
        WASI_RIGHTS_ALL
    };
    wasi_open_path_with_rights(path, oflags, fdflags, rights_base)
}

/// Opens a WASI file descriptor relative to preopened directories with explicit `rights_base`.
///
/// # Arguments
///
/// * `path` - Guest path to open.
/// * `oflags` - `WASI_OFLAGS_*` creation/directory/truncation mask.
/// * `fdflags` - `WASI_FDFLAGS_*` append/sync mask.
/// * `rights_base` - WASI base capability rights mask for the opened descriptor.
///
/// # Errors
///
/// Returns [`io::Error`] mapped from the WASI `path_open` return code.
pub fn wasi_open_path_with_rights(
    path: &Path,
    oflags: u32,
    fdflags: u32,
    rights_base: u64,
) -> io::Result<i32> {
    let (dirfd, rel) = resolve_preopen_target(path)?;
    let sys = wasi_sys();
    with_bounce(|b| {
        let (path_ptr, path_len) = stage_low_path(&mut b.path_a, &rel)?;
        b.scalars[..4].fill(0);
        let out_fd_ptr = low_ptr_u32(b.scalars.as_ptr());
        // SAFETY: `path_ptr` and `out_fd_ptr` lie inside `.bss` `WASI_BOUNCE`.
        let rc = unsafe {
            (sys.path_open)(WasiPathOpenReq {
                dirfd,
                dirflags: WASI_LOOKUP_SYMLINK_FOLLOW,
                path_ptr,
                path_len,
                oflags,
                fs_rights_base: rights_base,
                fs_rights_inheriting: WASI_RIGHTS_ALL,
                fdflags,
                opened_fd_ptr: out_fd_ptr,
            })
        };
        if rc != 0 {
            set_freestanding_errno(wasi_errno_to_posix(rc));
            return Err(wasi_errno_to_io_error(rc));
        }
        Ok(i32::from_le_bytes([
            b.scalars[0],
            b.scalars[1],
            b.scalars[2],
            b.scalars[3],
        ]))
    })
}

/// Closes an open WASI file descriptor (`>= 3`).
///
/// # Arguments
///
/// * `fd` - Open WASI file descriptor.
pub fn wasi_close_fd(fd: i32) {
    if fd >= 3 {
        let sys = wasi_sys();
        // SAFETY: Closing a caller-owned WASI descriptor `>= 3` takes no pointers.
        let _ignored = unsafe { (sys.fd_close)(fd) };
    }
}

/// Reads up to `dst.len()` bytes from open WASI descriptor `fd` through `WASI_BOUNCE`.
///
/// # Arguments
///
/// * `fd` - Open WASI file descriptor (`0` for `stdin`, `>= 3` for files).
/// * `dst` - Destination byte slice (safe even at `> 4 GiB` addresses on `wasm64`).
///
/// # Errors
///
/// Returns [`io::Error`] if `fd_read` returns a non-zero WASI errno.
pub fn wasi_fd_read(fd: i32, dst: &mut [u8]) -> io::Result<usize> {
    if dst.is_empty() {
        return Ok(0);
    }
    let sys = wasi_sys();
    with_bounce(|b| {
        let chunk_len = dst.len().min(LOW_IO_BUF_CAP);
        b.iovs[0] = low_ptr_u32(b.bytes.as_ptr());
        b.iovs[1] = u32::try_from(chunk_len).unwrap_or(0);
        b.scalars[..4].fill(0);
        let iovs_ptr = low_ptr_u32(b.iovs.as_ptr());
        let nread_ptr = low_ptr_u32(b.scalars.as_ptr());
        // SAFETY: `iovs_ptr`, `b.bytes`, and `nread_ptr` reside in `.bss` `WASI_BOUNCE`.
        let rc = unsafe { (sys.fd_read)(fd, iovs_ptr, 1, nread_ptr) };
        if rc != 0 {
            set_freestanding_errno(wasi_errno_to_posix(rc));
            return Err(wasi_errno_to_io_error(rc));
        }
        let n = usize::try_from(u32::from_le_bytes([
            b.scalars[0],
            b.scalars[1],
            b.scalars[2],
            b.scalars[3],
        ]))
        .unwrap_or(0)
        .min(chunk_len);
        let _copied = dst
            .get_mut(..n)
            .zip(b.bytes.get(..n))
            .map(|(out_s, in_s)| out_s.copy_from_slice(in_s));
        Ok(n)
    })
}

/// Writes all bytes of `src` to open WASI descriptor `fd` in 64 KiB low-memory chunks.
///
/// # Arguments
///
/// * `fd` - Open WASI file descriptor (`1` for `stdout`, `2` for `stderr`, `>= 3` for files).
/// * `src` - Source byte slice (safe even at `> 4 GiB` addresses on `wasm64`).
///
/// # Errors
///
/// Returns [`io::Error`] if `fd_write` fails or makes zero progress.
pub fn wasi_fd_write_all(fd: i32, src: &[u8]) -> io::Result<()> {
    let sys = wasi_sys();
    let mut written = 0_usize;
    while written < src.len() {
        let rem = src.get(written..).unwrap_or(&[]);
        let step = with_bounce(|b| {
            let chunk_len = rem.len().min(LOW_IO_BUF_CAP);
            let _copied = b
                .bytes
                .get_mut(..chunk_len)
                .zip(rem.get(..chunk_len))
                .map(|(dst_s, src_s)| dst_s.copy_from_slice(src_s));
            b.iovs[0] = low_ptr_u32(b.bytes.as_ptr());
            b.iovs[1] = u32::try_from(chunk_len).unwrap_or(0);
            b.scalars[..4].fill(0);
            let iovs_ptr = low_ptr_u32(b.iovs.as_ptr());
            let nwritten_ptr = low_ptr_u32(b.scalars.as_ptr());
            // SAFETY: `iovs_ptr`, `b.bytes`, and `nwritten_ptr` reside in `.bss` `WASI_BOUNCE`.
            let rc = unsafe { (sys.fd_write)(fd, iovs_ptr, 1, nwritten_ptr) };
            if rc != 0 {
                set_freestanding_errno(wasi_errno_to_posix(rc));
                return Err(wasi_errno_to_io_error(rc));
            }
            Ok(usize::try_from(u32::from_le_bytes([
                b.scalars[0],
                b.scalars[1],
                b.scalars[2],
                b.scalars[3],
            ]))
            .unwrap_or(0)
            .min(chunk_len))
        })?;
        if step == 0 {
            return Err(io::Error::new(
                ErrorKind::WriteZero,
                "WASI fd_write wrote 0 bytes",
            ));
        }
        written = written.saturating_add(step);
    }
    Ok(())
}

/// Seeks open WASI descriptor `fd` according to `pos` and returns the new 64-bit byte offset.
///
/// # Arguments
///
/// * `fd` - Open WASI file descriptor.
/// * `pos` - Standard [`SeekFrom`] target.
///
/// # Errors
///
/// Returns [`io::Error`] if `pos` overflows `i64` or `fd_seek` fails.
pub fn wasi_fd_seek(fd: i32, pos: SeekFrom) -> io::Result<u64> {
    let (delta, whence) = match pos {
        SeekFrom::Start(off) => {
            let signed = i64::try_from(off).map_err(|_err| {
                io::Error::new(ErrorKind::InvalidInput, "seek offset > i64::MAX")
            })?;
            (signed, WASI_WHENCE_SET)
        }
        SeekFrom::Current(d) => (d, WASI_WHENCE_CUR),
        SeekFrom::End(d) => (d, WASI_WHENCE_END),
    };
    let sys = wasi_sys();
    with_bounce(|b| {
        b.scalars[..8].fill(0);
        let out_ptr = low_ptr_u32(b.scalars.as_ptr());
        // SAFETY: `out_ptr` points to 8 writable bytes in `.bss` `WASI_BOUNCE`.
        let rc = unsafe { (sys.fd_seek)(fd, delta, whence, out_ptr) };
        if rc != 0 {
            set_freestanding_errno(wasi_errno_to_posix(rc));
            return Err(wasi_errno_to_io_error(rc));
        }
        Ok(u64::from_le_bytes([
            b.scalars[0],
            b.scalars[1],
            b.scalars[2],
            b.scalars[3],
            b.scalars[4],
            b.scalars[5],
            b.scalars[6],
            b.scalars[7],
        ]))
    })
}

/// Flushes open WASI descriptor `fd` via `fd_sync`.
///
/// # Arguments
///
/// * `fd` - Open WASI file descriptor.
///
/// # Errors
///
/// Returns [`io::Error`] if `fd_sync` fails.
pub fn wasi_fd_sync(fd: i32) -> io::Result<()> {
    let sys = wasi_sys();
    // SAFETY: `fd_sync` takes no linear-memory pointers.
    let rc = unsafe { (sys.fd_sync)(fd) };
    if rc == 0 {
        Ok(())
    } else {
        Err(wasi_errno_to_io_error(rc))
    }
}

/// Metadata summary extracted from a 64-byte WASI `filestat_t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WasiStatSummary {
    /// Logical byte size (`filestat.size` at offset `32..40`).
    pub size: u64,
    /// Modification timestamp in nanoseconds since Unix epoch (`filestat.mtim` at offset `48..56`).
    pub mtime_ns: u64,
    /// Access timestamp in nanoseconds since Unix epoch (`filestat.atim` at offset `40..48`).
    pub atime_ns: u64,
    /// Change timestamp in nanoseconds since Unix epoch (`filestat.ctim` at offset `56..64`).
    pub ctime_ns: u64,
    /// Inode number (`filestat.ino` at offset `8..16`).
    pub ino: u64,
    /// Device ID (`filestat.dev` at offset `0..8`).
    pub dev: u64,
    /// Hard-link count (`filestat.nlink` at offset `24..32`).
    pub nlink: u64,
    /// `true` when `filestat.filetype == WASI_FILETYPE_DIRECTORY`.
    pub is_dir: bool,
}

/// Decodes a 64-byte WASI `filestat_t` array into [`WasiStatSummary`].
///
/// # Arguments
///
/// * `raw` - Raw 64-byte little-endian `filestat_t` buffer.
fn decode_filestat(raw: &[u8; 64]) -> WasiStatSummary {
    let u64_at = |off: usize| -> u64 {
        let mut buf = [0_u8; 8];
        let _copied = raw
            .get(off..off.saturating_add(8))
            .map(|src| buf.copy_from_slice(src));
        u64::from_le_bytes(buf)
    };
    WasiStatSummary {
        dev: u64_at(0),
        ino: u64_at(8),
        is_dir: raw[16] == WASI_FILETYPE_DIRECTORY,
        nlink: u64_at(24),
        size: u64_at(32),
        atime_ns: u64_at(40),
        mtime_ns: u64_at(48),
        ctime_ns: u64_at(56),
    }
}

/// Queries [`WasiStatSummary`] for `path` via `path_filestat_get`.
///
/// # Arguments
///
/// * `path` - Guest path to stat.
///
/// # Errors
///
/// Returns [`io::Error`] if `path` does not exist or preopens are unavailable.
pub fn fs_stat(path: &Path) -> io::Result<WasiStatSummary> {
    let (dirfd, rel) = resolve_preopen_target(path)?;
    let sys = wasi_sys();
    with_bounce(|b| {
        let (path_ptr, path_len) = stage_low_path(&mut b.path_a, &rel)?;
        b.filestat.fill(0);
        let stat_ptr = low_ptr_u32(b.filestat.as_ptr());
        // SAFETY: `path_ptr` and `stat_ptr` reside in `.bss` `WASI_BOUNCE`.
        let rc = unsafe {
            (sys.path_filestat_get)(
                dirfd,
                WASI_LOOKUP_SYMLINK_FOLLOW,
                path_ptr,
                path_len,
                stat_ptr,
            )
        };
        if rc != 0 {
            set_freestanding_errno(wasi_errno_to_posix(rc));
            return Err(wasi_errno_to_io_error(rc));
        }
        Ok(decode_filestat(&b.filestat))
    })
}

/// Queries [`WasiStatSummary`] for open WASI descriptor `fd` via `fd_filestat_get`.
///
/// # Arguments
///
/// * `fd` - Open WASI file descriptor.
///
/// # Errors
///
/// Returns [`io::Error`] if `fd` is invalid.
pub fn fd_stat(fd: i32) -> io::Result<WasiStatSummary> {
    let sys = wasi_sys();
    with_bounce(|b| {
        b.filestat.fill(0);
        let stat_ptr = low_ptr_u32(b.filestat.as_ptr());
        // SAFETY: `stat_ptr` points to 64 writable bytes in `.bss` `WASI_BOUNCE`.
        let rc = unsafe { (sys.fd_filestat_get)(fd, stat_ptr) };
        if rc != 0 {
            set_freestanding_errno(wasi_errno_to_posix(rc));
            return Err(wasi_errno_to_io_error(rc));
        }
        Ok(decode_filestat(&b.filestat))
    })
}

/// Returns `true` when `path` exists on the WASI preopened host filesystem.
///
/// # Arguments
///
/// * `path` - Guest path to check.
#[must_use]
pub fn fs_exists(path: &Path) -> bool {
    fs_stat(path).is_ok()
}

/// Returns `true` when `path` exists and is a directory on the WASI preopened host filesystem.
///
/// # Arguments
///
/// * `path` - Guest path to check.
#[must_use]
pub fn fs_is_dir(path: &Path) -> bool {
    fs_stat(path).is_ok_and(|s| s.is_dir)
}

/// Returns `true` when `path` exists and is a regular non-directory file.
///
/// # Arguments
///
/// * `path` - Guest path to check.
#[must_use]
pub fn fs_is_file(path: &Path) -> bool {
    fs_stat(path).is_ok_and(|s| !s.is_dir)
}

/// Reads the entire contents of `path` from the WASI preopened host filesystem.
///
/// # Arguments
///
/// * `path` - Guest file path.
///
/// # Errors
///
/// Returns [`io::Error`] if opening or reading `path` fails.
pub fn fs_read(path: &Path) -> io::Result<Vec<u8>> {
    let fd = wasi_open_path_with_rights(path, 0, 0, WASI_RIGHTS_READ_ONLY)?;
    let hint = fd_stat(fd)
        .ok()
        .and_then(|s| usize::try_from(s.size).ok())
        .unwrap_or(0);
    let mut out = Vec::with_capacity(hint);
    let mut chunk = [0_u8; 16_384];
    loop {
        match wasi_fd_read(fd, &mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let _appended = chunk.get(..n).map(|s| out.extend_from_slice(s));
            }
            Err(e) => {
                wasi_close_fd(fd);
                return Err(e);
            }
        }
    }
    wasi_close_fd(fd);
    Ok(out)
}

/// Reads `path` as UTF-8 text from the WASI preopened host filesystem.
///
/// # Arguments
///
/// * `path` - Guest file path.
///
/// # Errors
///
/// Returns [`io::Error`] if reading fails or `path` is not valid UTF-8.
pub fn fs_read_to_string(path: &Path) -> io::Result<String> {
    let bytes = fs_read(path)?;
    String::from_utf8(bytes).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))
}

/// Creates or truncates `path` and writes `contents` in full.
///
/// # Arguments
///
/// * `path` - Guest file path.
/// * `contents` - Raw byte payload.
///
/// # Errors
///
/// Returns [`io::Error`] if opening or writing fails.
pub fn fs_write(path: &Path, contents: &[u8]) -> io::Result<()> {
    let fd = wasi_open_path(path, WASI_OFLAGS_CREAT | WASI_OFLAGS_TRUNC, 0)?;
    let res = wasi_fd_write_all(fd, contents);
    wasi_close_fd(fd);
    res
}

/// Creates `path` exclusively (`O_CREAT | O_EXCL`) and writes `contents` (for atomic `.coblang_locks`).
///
/// # Arguments
///
/// * `path` - Lock file path.
/// * `contents` - Lock metadata payload.
///
/// # Errors
///
/// Returns [`io::Error`] (`AlreadyExists`) if `path` already exists.
pub fn fs_write_create_new(path: &Path, contents: &[u8]) -> io::Result<()> {
    let fd = wasi_open_path(path, WASI_OFLAGS_CREAT | WASI_OFLAGS_EXCL, 0)?;
    let res = wasi_fd_write_all(fd, contents);
    wasi_close_fd(fd);
    res
}

/// Appends `contents` to `path` (creating `path` if absent).
///
/// # Arguments
///
/// * `path` - Guest file path.
/// * `contents` - Bytes to append.
///
/// # Errors
///
/// Returns [`io::Error`] on open or write failure.
pub fn fs_append(path: &Path, contents: &[u8]) -> io::Result<u64> {
    let fd = wasi_open_path(path, WASI_OFLAGS_CREAT, WASI_FDFLAGS_APPEND)?;
    let res = wasi_fd_write_all(fd, contents);
    let end = fd_stat(fd).map_or(0, |s| s.size);
    wasi_close_fd(fd);
    res.map(|()| end)
}

/// Creates a single directory `path` on the WASI preopened host filesystem.
///
/// # Arguments
///
/// * `path` - Directory path to create.
///
/// # Errors
///
/// Returns [`io::Error`] if directory creation fails.
pub fn fs_create_dir(path: &Path) -> io::Result<()> {
    let (dirfd, rel) = resolve_preopen_target(path)?;
    if rel == "." {
        return Ok(());
    }
    let sys = wasi_sys();
    with_bounce(|b| {
        let (path_ptr, path_len) = stage_low_path(&mut b.path_a, &rel)?;
        // SAFETY: `path_ptr` resides in `.bss` `WASI_BOUNCE`.
        let rc = unsafe { (sys.path_create_directory)(dirfd, path_ptr, path_len) };
        if rc == 0 {
            Ok(())
        } else {
            set_freestanding_errno(wasi_errno_to_posix(rc));
            Err(wasi_errno_to_io_error(rc))
        }
    })
}

/// Recursively creates `path` and all missing parent directories.
///
/// # Arguments
///
/// * `path` - Target directory path.
///
/// # Errors
///
/// Returns [`io::Error`] if a leaf creation fails and does not already exist as a directory.
pub fn fs_create_dir_all(path: &Path) -> io::Result<()> {
    let (dirfd, rel) = resolve_preopen_target(path)?;
    if rel == "." {
        return Ok(());
    }
    let sys = wasi_sys();
    let mut prefix = String::new();
    for seg in rel.split('/') {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(seg);
        let rc = with_bounce(|b| {
            let (path_ptr, path_len) = stage_low_path(&mut b.path_a, &prefix)?;
            // SAFETY: `path_ptr` resides in `.bss` `WASI_BOUNCE`.
            Ok::<i32, io::Error>(unsafe { (sys.path_create_directory)(dirfd, path_ptr, path_len) })
        })?;
        if rc != 0 && prefix == rel && !fs_is_dir(path) {
            return Err(wasi_errno_to_io_error(rc));
        }
    }
    Ok(())
}

/// Removes file `path` via `path_unlink_file`.
///
/// # Arguments
///
/// * `path` - File path to remove.
///
/// # Errors
///
/// Returns [`io::Error`] if `path` does not exist or cannot be unlinked.
pub fn fs_remove_file(path: &Path) -> io::Result<()> {
    let (dirfd, rel) = resolve_preopen_target(path)?;
    let sys = wasi_sys();
    with_bounce(|b| {
        let (path_ptr, path_len) = stage_low_path(&mut b.path_a, &rel)?;
        // SAFETY: `path_ptr` resides in `.bss` `WASI_BOUNCE`.
        let rc = unsafe { (sys.path_unlink_file)(dirfd, path_ptr, path_len) };
        if rc == 0 {
            Ok(())
        } else {
            set_freestanding_errno(wasi_errno_to_posix(rc));
            Err(wasi_errno_to_io_error(rc))
        }
    })
}

/// Removes empty directory `path` via `path_remove_directory`.
///
/// # Arguments
///
/// * `path` - Directory path to remove.
///
/// # Errors
///
/// Returns [`io::Error`] if `path` cannot be removed.
pub fn fs_remove_dir(path: &Path) -> io::Result<()> {
    let (dirfd, rel) = resolve_preopen_target(path)?;
    let sys = wasi_sys();
    with_bounce(|b| {
        let (path_ptr, path_len) = stage_low_path(&mut b.path_a, &rel)?;
        // SAFETY: `path_ptr` resides in `.bss` `WASI_BOUNCE`.
        let rc = unsafe { (sys.path_remove_directory)(dirfd, path_ptr, path_len) };
        if rc == 0 {
            Ok(())
        } else {
            set_freestanding_errno(wasi_errno_to_posix(rc));
            Err(wasi_errno_to_io_error(rc))
        }
    })
}

/// Atomically renames `from` to `to` via `path_rename`.
///
/// # Arguments
///
/// * `from` - Existing source path.
/// * `to` - Destination path.
///
/// # Errors
///
/// Returns [`io::Error`] if `path_rename` fails.
pub fn fs_rename(from: &Path, to: &Path) -> io::Result<()> {
    let st = preopen_state();
    let Some(default_fd) = st.dot_fd else {
        return Err(io::Error::new(
            ErrorKind::Unsupported,
            "no WASI preopened directory available",
        ));
    };
    let (old_fd, old_rel) = resolve_preopen_with_default(default_fd, st, from);
    let (new_fd, new_rel) = resolve_preopen_with_default(default_fd, st, to);
    let sys = wasi_sys();
    with_bounce(|b| {
        let (old_ptr, old_len) = stage_low_path(&mut b.path_a, &old_rel)?;
        let (new_ptr, new_len) = stage_low_path(&mut b.path_b, &new_rel)?;
        // SAFETY: Both `old_ptr` and `new_ptr` reside in disjoint arrays in `.bss` `WASI_BOUNCE`.
        let rc = unsafe { (sys.path_rename)(old_fd, old_ptr, old_len, new_fd, new_ptr, new_len) };
        if rc == 0 {
            Ok(())
        } else {
            set_freestanding_errno(wasi_errno_to_posix(rc));
            Err(wasi_errno_to_io_error(rc))
        }
    })
}

/// Enumerates direct child paths of directory `dir` via WASI `fd_readdir`, sorted lexically.
///
/// # Arguments
///
/// * `dir` - Directory path to enumerate.
///
/// # Errors
///
/// Returns [`io::Error`] if `dir` cannot be opened or read as a directory.
pub fn fs_read_dir(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let (preopen_fd, rel) = resolve_preopen_target(dir)?;
    let (target_fd, close_after) = if rel == "." {
        (preopen_fd, false)
    } else {
        (wasi_open_path(dir, WASI_OFLAGS_DIRECTORY, 0)?, true)
    };
    let sys = wasi_sys();
    let mut entries = Vec::new();
    let mut cookie = 0_u64;
    let read_res: io::Result<()> = (|| {
        loop {
            let (chunk, reached_end) = with_bounce(|b| {
                b.scalars[..4].fill(0);
                let cap_u32 = u32::try_from(LOW_IO_BUF_CAP).unwrap_or(0);
                // SAFETY: `b.bytes` and `b.scalars` reside in static `.bss` `WASI_BOUNCE`.
                let rc = unsafe {
                    (sys.fd_readdir)(
                        target_fd,
                        low_ptr_u32(b.bytes.as_ptr()),
                        cap_u32,
                        cookie,
                        low_ptr_u32(b.scalars.as_ptr()),
                    )
                };
                if rc != 0 {
                    set_freestanding_errno(wasi_errno_to_posix(rc));
                    return Err(wasi_errno_to_io_error(rc));
                }
                let used = usize::try_from(u32::from_le_bytes([
                    b.scalars[0],
                    b.scalars[1],
                    b.scalars[2],
                    b.scalars[3],
                ]))
                .unwrap_or(0)
                .min(LOW_IO_BUF_CAP);
                Ok((
                    b.bytes.get(..used).unwrap_or(&[]).to_vec(),
                    used < LOW_IO_BUF_CAP,
                ))
            })?;
            let mut off = 0_usize;
            let mut parsed_any = false;
            while let Some(hdr) = chunk.get(off..off.saturating_add(24)) {
                let mut next_bytes = [0_u8; 8];
                next_bytes.copy_from_slice(hdr.get(..8).unwrap_or(&[0; 8]));
                let d_next = u64::from_le_bytes(next_bytes);
                let mut len_bytes = [0_u8; 4];
                len_bytes.copy_from_slice(hdr.get(16..20).unwrap_or(&[0; 4]));
                let namlen = usize::try_from(u32::from_le_bytes(len_bytes)).unwrap_or(0);
                let name_start = off.saturating_add(24);
                let name_end = name_start.saturating_add(namlen);
                let Some(name_raw) = chunk.get(name_start..name_end) else {
                    break;
                };
                cookie = d_next;
                parsed_any = true;
                let name_str = String::from_utf8_lossy(name_raw);
                if name_str != "." && name_str != ".." && !name_str.is_empty() {
                    entries.push(dir.join(name_str.as_ref()));
                }
                off = name_end;
            }
            if reached_end || !parsed_any {
                break;
            }
        }
        Ok(())
    })();
    if close_after {
        wasi_close_fd(target_fd);
    }
    read_res?;
    entries.sort();
    Ok(entries)
}

/// Copies all bytes of `from` to `to`, returning total bytes copied.
///
/// # Arguments
///
/// * `from` - Source file path.
/// * `to` - Destination file path.
///
/// # Errors
///
/// Returns [`io::Error`] if opening, reading, or writing fails.
pub fn fs_copy(from: &Path, to: &Path) -> io::Result<u64> {
    let data = fs_read(from)?;
    fs_write(to, &data)?;
    Ok(u64::try_from(data.len()).unwrap_or(0))
}

/// Truncates or extends `path` to `new_len` bytes via `fd_filestat_set_size`.
///
/// # Arguments
///
/// * `path` - Target file path (created if absent).
/// * `new_len` - Desired logical byte length.
///
/// # Errors
///
/// Returns [`io::Error`] if opening or resizing fails.
pub fn fs_set_len(path: &Path, new_len: u64) -> io::Result<()> {
    let oflags = if new_len == 0 {
        WASI_OFLAGS_CREAT | WASI_OFLAGS_TRUNC
    } else {
        WASI_OFLAGS_CREAT
    };
    let fd = wasi_open_path(path, oflags, 0)?;
    let res = if new_len == 0 {
        Ok(())
    } else {
        let sys = wasi_sys();
        // SAFETY: `fd_filestat_set_size` takes no pointers.
        let rc = unsafe { (sys.fd_filestat_set_size)(fd, new_len) };
        if rc == 0 {
            Ok(())
        } else {
            Err(wasi_errno_to_io_error(rc))
        }
    };
    wasi_close_fd(fd);
    res
}

/// Reads command-line arguments from `wasi_snapshot_preview1::{args_sizes_get, args_get}`.
#[must_use]
pub fn host_args() -> Vec<String> {
    let sys = wasi_sys();
    with_bounce(|b| {
        b.scalars[..8].fill(0);
        let argc_ptr = low_ptr_u32(b.scalars.as_ptr());
        let sz_ptr = argc_ptr.saturating_add(4);
        // SAFETY: `argc_ptr` and `sz_ptr` point to 8 writable bytes inside `.bss` `WASI_BOUNCE`.
        if unsafe { (sys.args_sizes_get)(argc_ptr, sz_ptr) } != 0 {
            return Vec::new();
        }
        let argc = usize::try_from(u32::from_le_bytes([
            b.scalars[0],
            b.scalars[1],
            b.scalars[2],
            b.scalars[3],
        ]))
        .unwrap_or(0);
        let buf_sz = usize::try_from(u32::from_le_bytes([
            b.scalars[4],
            b.scalars[5],
            b.scalars[6],
            b.scalars[7],
        ]))
        .unwrap_or(0);
        let ptr_table_bytes = argc.saturating_mul(4);
        if argc == 0 || ptr_table_bytes.saturating_add(buf_sz) > LOW_IO_BUF_CAP {
            return Vec::new();
        }
        let ptr_table_addr = low_ptr_u32(b.bytes.as_ptr());
        let buf_ptr = ptr_table_addr.saturating_add(u32::try_from(ptr_table_bytes).unwrap_or(0));
        // SAFETY: `ptr_table_bytes + buf_sz <= LOW_IO_BUF_CAP` verified above.
        if unsafe { (sys.args_get)(ptr_table_addr, buf_ptr) } != 0 {
            return Vec::new();
        }
        let end = ptr_table_bytes.saturating_add(buf_sz);
        decode_nul_terminated_strings(b.bytes.get(ptr_table_bytes..end).unwrap_or(&[]), argc)
    })
}

/// Splits up to `max_count` NUL-terminated UTF-8 strings from `raw`.
///
/// # Arguments
///
/// * `raw` - Concatenated `NUL`-terminated string buffer.
/// * `max_count` - Expected entry count.
fn decode_nul_terminated_strings(raw: &[u8], max_count: usize) -> Vec<String> {
    let mut out = Vec::with_capacity(max_count);
    for seg in raw.split(|&c| c == 0) {
        if out.len() >= max_count {
            break;
        }
        out.push(String::from_utf8_lossy(seg).into_owned());
    }
    out
}

/// Loads initial `KEY=VALUE` host environment variables via the active [`WasiSyscallVtable`].
fn load_host_environ_map() -> BTreeMap<String, Option<String>> {
    let sys = wasi_sys();
    let mut map = BTreeMap::new();
    let entries = with_bounce(|b| {
        b.scalars[..8].fill(0);
        let cnt_ptr = low_ptr_u32(b.scalars.as_ptr());
        let sz_ptr = cnt_ptr.saturating_add(4);
        // SAFETY: `cnt_ptr` and `sz_ptr` reside in `.bss` `WASI_BOUNCE`.
        if unsafe { (sys.environ_sizes_get)(cnt_ptr, sz_ptr) } != 0 {
            return Vec::new();
        }
        let cnt = usize::try_from(u32::from_le_bytes([
            b.scalars[0],
            b.scalars[1],
            b.scalars[2],
            b.scalars[3],
        ]))
        .unwrap_or(0);
        let buf_sz = usize::try_from(u32::from_le_bytes([
            b.scalars[4],
            b.scalars[5],
            b.scalars[6],
            b.scalars[7],
        ]))
        .unwrap_or(0);
        let ptr_table_bytes = cnt.saturating_mul(4);
        if cnt == 0 || ptr_table_bytes.saturating_add(buf_sz) > LOW_IO_BUF_CAP {
            return Vec::new();
        }
        let env_ptr = low_ptr_u32(b.bytes.as_ptr());
        let buf_ptr = env_ptr.saturating_add(u32::try_from(ptr_table_bytes).unwrap_or(0));
        // SAFETY: `ptr_table_bytes + buf_sz <= LOW_IO_BUF_CAP` verified above.
        if unsafe { (sys.environ_get)(env_ptr, buf_ptr) } != 0 {
            return Vec::new();
        }
        let end = ptr_table_bytes.saturating_add(buf_sz);
        decode_nul_terminated_strings(b.bytes.get(ptr_table_bytes..end).unwrap_or(&[]), cnt)
    });
    for item in entries {
        if let Some((k, v)) = item.split_once('=')
            && !k.is_empty()
        {
            map.insert(String::from(k), Some(String::from(v)));
        }
    }
    map
}

/// Exposes [`load_host_environ_map`] for deterministic WASI environment-loading unit tests.
#[doc(hidden)]
#[must_use]
pub fn probe_host_environ_for_test() -> BTreeMap<String, Option<String>> {
    load_host_environ_map()
}

/// Returns the mutable environment-variable overlay map (`Some(val)` = set, `None` = unset tombstone).
fn env_overlay_slot() -> &'static Mutex<BTreeMap<String, Option<String>>> {
    /// Lazily populated WASI environment table with in-guest mutation/unset support.
    static ENV_MAP: OnceLock<Mutex<BTreeMap<String, Option<String>>>> = OnceLock::new();
    ENV_MAP.get_or_init(|| Mutex::new(load_host_environ_map()))
}

/// Looks up environment variable `key` from the WASI host environment and in-guest overlay.
///
/// # Arguments
///
/// * `key` - Environment variable name.
#[must_use]
pub fn env_var(key: &str) -> Option<String> {
    env_overlay_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(key)
        .and_then(Clone::clone)
}

/// Sets environment variable `key = value` in the in-guest overlay (avoiding unsupported `std::env::set_var`).
///
/// # Arguments
///
/// * `key` - Environment variable name.
/// * `value` - Assigned value string.
pub fn set_env(key: &str, value: &str) {
    if key.is_empty() || key.contains('=') || key.contains('\0') {
        return;
    }
    env_overlay_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(String::from(key), Some(String::from(value)));
}

/// Unsets environment variable `key` in the in-guest overlay without panicking on `target_os = "unknown"`.
///
/// # Arguments
///
/// * `key` - Environment variable name to remove.
pub fn unset_env(key: &str) {
    env_overlay_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(String::from(key), None);
}

/// Reads WASI clock `clock_id` in nanoseconds.
///
/// # Arguments
///
/// * `clock_id` - `WASI_CLOCK_REALTIME` (`0`) or `WASI_CLOCK_MONOTONIC` (`1`).
#[must_use]
pub fn clock_ns(clock_id: u32) -> u64 {
    let sys = wasi_sys();
    with_bounce(|b| {
        b.scalars[..8].fill(0);
        let out_ptr = low_ptr_u32(b.scalars.as_ptr());
        // SAFETY: `out_ptr` points to 8 writable bytes inside `.bss` `WASI_BOUNCE`.
        if unsafe { (sys.clock_time_get)(clock_id, 1_000, out_ptr) } != 0 {
            return 0;
        }
        u64::from_le_bytes([
            b.scalars[0],
            b.scalars[1],
            b.scalars[2],
            b.scalars[3],
            b.scalars[4],
            b.scalars[5],
            b.scalars[6],
            b.scalars[7],
        ])
    })
}

/// Host wall-clock callback registered with [`coblang_common::register_host_unix_clock`].
#[must_use]
pub fn clock_realtime_unix_timestamp() -> (i64, u32) {
    let ns = clock_ns(WASI_CLOCK_REALTIME);
    let secs = i64::try_from(ns / 1_000_000_000).unwrap_or(0);
    let subsec = u32::try_from(ns % 1_000_000_000).unwrap_or(0);
    (secs, subsec)
}

/// Monotonic clock reading in milliseconds (panic-free replacement for `Instant::now()`).
#[must_use]
pub fn monotonic_ms() -> u64 {
    clock_ns(WASI_CLOCK_MONOTONIC) / 1_000_000
}

/// Sleeps for `nanos` nanoseconds via WASI `poll_oneoff` monotonic timer subscription.
///
/// # Arguments
///
/// * `nanos` - Relative sleep duration in nanoseconds.
pub fn sleep_ns(nanos: u64) {
    let sys = wasi_sys();
    with_bounce(|b| {
        b.subs[..48].fill(0);
        b.events[..32].fill(0);
        b.scalars[..4].fill(0);
        b.subs[8] = WASI_EVENTTYPE_CLOCK;
        b.subs[16..20].copy_from_slice(&WASI_CLOCK_MONOTONIC.to_le_bytes());
        b.subs[24..32].copy_from_slice(&nanos.to_le_bytes());
        b.subs[32..40].copy_from_slice(&1_000_000_u64.to_le_bytes());
        let in_ptr = low_ptr_u32(b.subs.as_ptr());
        let out_ptr = low_ptr_u32(b.events.as_ptr());
        let nev_ptr = low_ptr_u32(b.scalars.as_ptr());
        // SAFETY: `in_ptr`, `out_ptr`, and `nev_ptr` reside in 8-byte aligned `.bss` `WASI_BOUNCE`.
        let _ignored = unsafe { (sys.poll_oneoff)(in_ptr, out_ptr, 1, nev_ptr) };
    });
}

/// Sleeps for `ms` milliseconds via [`sleep_ns`].
///
/// # Arguments
///
/// * `ms` - Relative sleep duration in milliseconds.
pub fn sleep_ms(ms: u64) {
    sleep_ns(ms.saturating_mul(1_000_000));
}

/// Polls file descriptor `fd` (`0` = `stdin`) for read readiness up to `timeout_ms` (`< 0` = infinite).
///
/// # Arguments
///
/// * `fd` - WASI file descriptor to poll.
/// * `timeout_ms` - Timeout in milliseconds (`< 0` blocks until `fd` is readable).
#[must_use]
pub fn poll_fd_read_ready(fd: i32, timeout_ms: i32) -> bool {
    let sys = wasi_sys();
    with_bounce(|b| {
        b.subs.fill(0);
        b.events.fill(0);
        b.scalars[..4].fill(0);
        // Subscription 0: FD_READ (`userdata = 1`, `tag = 1`, `fd` at offset 16).
        b.subs[0..8].copy_from_slice(&1_u64.to_le_bytes());
        b.subs[8] = WASI_EVENTTYPE_FD_READ;
        b.subs[16..20].copy_from_slice(&fd.to_le_bytes());

        let nsubs: u32 = if let Ok(ms_u64) = u64::try_from(timeout_ms) {
            // Subscription 1 (`offset 48..96`): CLOCK timeout (`userdata = 2`, `tag = 0`).
            let deadline_nanos = ms_u64.saturating_mul(1_000_000);
            b.subs[48..56].copy_from_slice(&2_u64.to_le_bytes());
            b.subs[56] = WASI_EVENTTYPE_CLOCK;
            b.subs[64..68].copy_from_slice(&WASI_CLOCK_MONOTONIC.to_le_bytes());
            b.subs[72..80].copy_from_slice(&deadline_nanos.to_le_bytes());
            b.subs[80..88].copy_from_slice(&100_000_u64.to_le_bytes());
            2
        } else {
            1
        };
        let in_ptr = low_ptr_u32(b.subs.as_ptr());
        let out_ptr = low_ptr_u32(b.events.as_ptr());
        let nev_ptr = low_ptr_u32(b.scalars.as_ptr());
        // SAFETY: `in_ptr`, `out_ptr`, and `nev_ptr` reside in 8-byte aligned `.bss` `WASI_BOUNCE`.
        let rc = unsafe { (sys.poll_oneoff)(in_ptr, out_ptr, nsubs, nev_ptr) };
        if rc != 0 {
            return false;
        }
        let nev = usize::try_from(u32::from_le_bytes([
            b.scalars[0],
            b.scalars[1],
            b.scalars[2],
            b.scalars[3],
        ]))
        .unwrap_or(0)
        .min(2);
        for &[u0, u1, u2, u3, u4, u5, u6, u7, e0, e1, ..] in
            b.events.as_chunks::<32>().0.iter().take(nev)
        {
            if u64::from_le_bytes([u0, u1, u2, u3, u4, u5, u6, u7]) == 1
                && u16::from_le_bytes([e0, e1]) == 0
            {
                return true;
            }
        }
        false
    })
}

/// Terminates the WASI guest with exact status code `code`.
///
/// # Arguments
///
/// * `code` - Process exit status code.
pub fn exit_guest(code: i32) -> ! {
    crate::run_wasm_pre_exit_flush_hook();
    // SAFETY: `wasi_snapshot_preview1::proc_exit` diverges unconditionally.
    unsafe { proc_exit(code) }
}

/// [`Write`] adapter writing directly to WASI file descriptor `1` (`stdout`).
#[derive(Debug, Default, Clone, Copy)]
pub struct WasiStdoutWriter;

impl Write for WasiStdoutWriter {
    /// Writes `buf` to WASI descriptor `1`.
    ///
    /// # Arguments
    ///
    /// * `buf` - Bytes to write to `stdout`.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        wasi_fd_write_all(1, buf)?;
        Ok(buf.len())
    }

    /// No-op flush on unbuffered WASI descriptor `1`.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// [`Write`] adapter writing directly to WASI file descriptor `2` (`stderr`).
#[derive(Debug, Default, Clone, Copy)]
pub struct WasiStderrWriter;

impl Write for WasiStderrWriter {
    /// Writes `buf` to WASI descriptor `2`.
    ///
    /// # Arguments
    ///
    /// * `buf` - Bytes to write to `stderr`.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        wasi_fd_write_all(2, buf)?;
        Ok(buf.len())
    }

    /// No-op flush on unbuffered WASI descriptor `2`.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// [`Read`] adapter reading directly from WASI file descriptor `0` (`stdin`).
#[derive(Debug, Default, Clone, Copy)]
pub struct WasiStdinReader;

impl Read for WasiStdinReader {
    /// Reads up to `buf.len()` bytes from WASI descriptor `0`.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination buffer.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        wasi_fd_read(0, buf)
    }
}

/// Random-access file stream backed by a live WASI file descriptor (`>= 3`).
#[derive(Debug)]
pub struct WasiPalStream {
    /// Owned WASI file descriptor closed on drop.
    fd: i32,
}

impl Drop for WasiPalStream {
    /// Closes the underlying WASI file descriptor.
    fn drop(&mut self) {
        wasi_close_fd(self.fd);
    }
}

impl RandomAccessStream for WasiPalStream {
    /// Reads up to `buf.len()` bytes from `self.fd`.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination buffer.
    fn read_bytes(&mut self, buf: &mut [u8]) -> Result<usize> {
        wasi_fd_read(self.fd, buf).map_err(CoblangError::Io)
    }

    /// Writes all bytes of `buf` to `self.fd`.
    ///
    /// # Arguments
    ///
    /// * `buf` - Source byte slice.
    fn write_bytes(&mut self, buf: &[u8]) -> Result<()> {
        wasi_fd_write_all(self.fd, buf).map_err(CoblangError::Io)
    }

    /// Flushes `self.fd` via `fd_sync`.
    fn flush_bytes(&mut self) -> Result<()> {
        let _ignored = wasi_fd_sync(self.fd);
        Ok(())
    }

    /// Seeks `self.fd` to `pos`.
    ///
    /// # Arguments
    ///
    /// * `pos` - Target [`SeekFrom`].
    fn seek_pos(&mut self, pos: SeekFrom) -> Result<u64> {
        wasi_fd_seek(self.fd, pos).map_err(CoblangError::Io)
    }
}

/// [`VirtualFsBackend`] and [`StorageBackend`] backed by WASI Preview 1 preopened host directories.
#[derive(Debug, Default, Clone, Copy)]
pub struct WasiPalVfs;

impl VirtualFsBackend for WasiPalVfs {
    /// Writes or overwrites `path` on the host filesystem with `bytes`.
    ///
    /// # Arguments
    ///
    /// * `path` - Target file path.
    /// * `bytes` - Raw byte payload.
    fn mount_file(&self, path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ignored = fs_create_dir_all(parent);
        }
        let _ignored = fs_write(path, bytes);
    }

    /// Reads the complete byte contents of `path`, or `None` when absent.
    ///
    /// # Arguments
    ///
    /// * `path` - Source file path.
    fn read_file(&self, path: &Path) -> Option<Vec<u8>> {
        fs_read(path).ok()
    }

    /// Returns `true` when `path` exists on the host filesystem.
    ///
    /// # Arguments
    ///
    /// * `path` - Path to check.
    fn file_exists(&self, path: &Path) -> bool {
        fs_exists(path)
    }

    /// Returns the logical byte length of `path`, or `None` when absent.
    ///
    /// # Arguments
    ///
    /// * `path` - Path to stat.
    fn file_len(&self, path: &Path) -> Option<u64> {
        fs_stat(path).ok().map(|s| s.size)
    }

    /// Reads up to `dst.len()` bytes starting at `offset` from `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - Source file path.
    /// * `offset` - Zero-based byte offset.
    /// * `dst` - Destination buffer.
    fn read_at(&self, path: &Path, offset: u64, dst: &mut [u8]) -> Result<usize> {
        let fd = wasi_open_path_with_rights(path, 0, 0, WASI_RIGHTS_READ_ONLY)
            .map_err(CoblangError::Io)?;
        if let Err(e) = wasi_fd_seek(fd, SeekFrom::Start(offset)) {
            wasi_close_fd(fd);
            return Err(CoblangError::Io(e));
        }
        let mut total = 0_usize;
        while total < dst.len() {
            let rem = dst.get_mut(total..).unwrap_or(&mut []);
            match wasi_fd_read(fd, rem) {
                Ok(0) => break,
                Ok(n) => total = total.saturating_add(n),
                Err(e) => {
                    wasi_close_fd(fd);
                    return Err(CoblangError::Io(e));
                }
            }
        }
        wasi_close_fd(fd);
        Ok(total)
    }

    /// Writes `src` starting at `offset` into `path` (creating `path` if absent).
    ///
    /// # Arguments
    ///
    /// * `path` - Target file path.
    /// * `offset` - Zero-based byte offset.
    /// * `src` - Source bytes.
    fn write_at(&self, path: &Path, offset: u64, src: &[u8]) -> Result<()> {
        let fd = wasi_open_path(path, WASI_OFLAGS_CREAT, 0).map_err(CoblangError::Io)?;
        let res =
            wasi_fd_seek(fd, SeekFrom::Start(offset)).and_then(|_| wasi_fd_write_all(fd, src));
        wasi_close_fd(fd);
        res.map_err(CoblangError::Io)
    }

    /// Appends `src` to `path` and returns the updated byte length.
    ///
    /// # Arguments
    ///
    /// * `path` - Target file path.
    /// * `src` - Bytes to append.
    fn append_bytes(&self, path: &Path, src: &[u8]) -> Result<u64> {
        fs_append(path, src).map_err(CoblangError::Io)
    }

    /// Truncates or extends `path` to `new_len` bytes.
    ///
    /// # Arguments
    ///
    /// * `path` - Target file path.
    /// * `new_len` - Desired logical byte length.
    fn truncate_file(&self, path: &Path, new_len: u64) -> Result<()> {
        fs_set_len(path, new_len).map_err(CoblangError::Io)
    }

    /// Unlinks `path` from the host filesystem.
    ///
    /// # Arguments
    ///
    /// * `path` - File path to remove.
    fn unlink_file(&self, path: &Path) -> Result<()> {
        fs_remove_file(path).map_err(CoblangError::Io)
    }

    /// Atomically renames `from` to `to` on the host filesystem.
    ///
    /// # Arguments
    ///
    /// * `from` - Source file path.
    /// * `to` - Destination file path.
    fn rename_file(&self, from: &Path, to: &Path) -> Result<()> {
        fs_rename(from, to).map_err(CoblangError::Io)
    }

    /// Lists direct child paths of `dir` on the WASI preopened host filesystem.
    ///
    /// # Arguments
    ///
    /// * `dir` - Directory prefix.
    fn list_dir(&self, dir: &Path) -> Vec<PathBuf> {
        fs_read_dir(dir).unwrap_or_else(|_| Vec::new())
    }

    /// No-op reset on persistent host directories.
    fn reset_all(&self) {}
}

impl HostFsDelegate for WasiPalVfs {
    /// Opens a [`WasiPalStream`] matching `request` on the preopened host directory.
    ///
    /// # Arguments
    ///
    /// * `path` - Target file path.
    /// * `request` - Low-level open disposition.
    fn open_host_stream(
        &self,
        path: &Path,
        request: StorageOpenRequest,
    ) -> Result<Box<dyn RandomAccessStream>> {
        let mut backend = *self;
        backend.open_stream(path, request)
    }
}

impl StorageBackend for WasiPalVfs {
    /// Checks whether `path` exists on the WASI preopened host filesystem.
    ///
    /// # Arguments
    ///
    /// * `path` - Target file path.
    fn path_exists(&self, path: &Path) -> FilePresence {
        if fs_exists(path) {
            FilePresence::Present
        } else {
            FilePresence::Absent
        }
    }

    /// Enables 64 KiB sequential write-slab batching to minimize WASI `fd_write` transitions.
    fn default_write_buffering(&self) -> BackendWriteBuffering {
        BackendWriteBuffering::SlabBuffered
    }

    /// Opens a live [`WasiPalStream`] matching `request`.
    ///
    /// # Arguments
    ///
    /// * `path` - Target file path.
    /// * `request` - Low-level open disposition.
    fn open_stream(
        &mut self,
        path: &Path,
        request: StorageOpenRequest,
    ) -> Result<Box<dyn RandomAccessStream>> {
        if fs_is_dir(path) {
            return Err(CoblangError::Io(io::Error::from(ErrorKind::IsADirectory)));
        }
        let (oflags, fdflags, rights) = match request {
            StorageOpenRequest::ReadOnly => (0, 0, WASI_RIGHTS_READ_ONLY),
            StorageOpenRequest::ReadWriteExisting => (0, 0, WASI_RIGHTS_ALL),
            StorageOpenRequest::CreateTruncateWrite
            | StorageOpenRequest::CreateTruncateReadWrite => {
                (WASI_OFLAGS_CREAT | WASI_OFLAGS_TRUNC, 0, WASI_RIGHTS_ALL)
            }
            StorageOpenRequest::ReadWriteCreate => (WASI_OFLAGS_CREAT, 0, WASI_RIGHTS_ALL),
            StorageOpenRequest::AppendExisting => (0, WASI_FDFLAGS_APPEND, WASI_RIGHTS_ALL),
            StorageOpenRequest::AppendCreate => {
                (WASI_OFLAGS_CREAT, WASI_FDFLAGS_APPEND, WASI_RIGHTS_ALL)
            }
        };
        let fd =
            wasi_open_path_with_rights(path, oflags, fdflags, rights).map_err(CoblangError::Io)?;
        if matches!(
            request,
            StorageOpenRequest::AppendExisting | StorageOpenRequest::AppendCreate
        ) {
            let _ignored = wasi_fd_seek(fd, SeekFrom::End(0));
        }
        Ok(Box::new(WasiPalStream { fd }))
    }

    /// Removes `path` from the WASI preopened host filesystem.
    ///
    /// # Arguments
    ///
    /// * `path` - File path to remove.
    fn remove_path(&mut self, path: &Path) -> Result<()> {
        fs_remove_file(path).map_err(CoblangError::Io)
    }
}

// ============================================================================
// Freestanding C Companion Runtime FFI (`libc.a` & `crt1-command.o` support)
// ============================================================================

/// Single-threaded linear-memory cell sharing C `errno` and `FILE` sentinels with companion `.c` objects.
#[repr(transparent)]
struct SingleThreadCell<T>(
    /// Interior cell accessed solely on the single freestanding WebAssembly execution thread.
    core::cell::UnsafeCell<T>,
);

#[expect(
    unsafe_code,
    reason = "Freestanding `wasm*-unknown-unknown` has no threads (`!target_feature = \"atomics\"`)."
)]
// SAFETY: `wasm32-unknown-unknown` and `wasm64-unknown-unknown` are single-threaded targets.
unsafe impl<T> Sync for SingleThreadCell<T> {}

/// Companion C `FILE` layout shared between `freestanding_libc.c` and `cob_set_runtime_option`.
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct FreestandingCFile {
    /// Underlying file descriptor (`0` = stdin, `1` = stdout, `2` = stderr, `>= 3` = open file).
    pub fd: c_int,
    /// Non-zero once end-of-file has been observed on `fd`.
    pub eof_flag: c_int,
    /// Non-zero once an I/O error has been observed on `fd`.
    pub err_flag: c_int,
    /// Pushback byte (`-1` when empty).
    pub unget_byte: c_int,
}

/// Shared C `errno` storage slot (`__errno_location()` & `CBL_GC_HOSTED` `"errno"`).
static SHARED_C_ERRNO: SingleThreadCell<c_int> = SingleThreadCell(core::cell::UnsafeCell::new(0));
/// Shared C `stdin` `FILE` sentinel (`fd = 0`).
static SHARED_C_STDIN: SingleThreadCell<FreestandingCFile> =
    SingleThreadCell(core::cell::UnsafeCell::new(FreestandingCFile {
        fd: 0,
        eof_flag: 0,
        err_flag: 0,
        unget_byte: -1,
    }));
/// Shared C `stdout` `FILE` sentinel (`fd = 1`).
static SHARED_C_STDOUT: SingleThreadCell<FreestandingCFile> =
    SingleThreadCell(core::cell::UnsafeCell::new(FreestandingCFile {
        fd: 1,
        eof_flag: 0,
        err_flag: 0,
        unget_byte: -1,
    }));
/// Shared C `stderr` `FILE` sentinel (`fd = 2`).
static SHARED_C_STDERR: SingleThreadCell<FreestandingCFile> =
    SingleThreadCell(core::cell::UnsafeCell::new(FreestandingCFile {
        fd: 2,
        eof_flag: 0,
        err_flag: 0,
        unget_byte: -1,
    }));

/// Updates the shared C `errno` variable to `err`.
///
/// # Arguments
///
/// * `err` - POSIX error number.
pub fn set_freestanding_errno(err: c_int) {
    #[expect(
        unsafe_code,
        reason = "Single-threaded write to `SHARED_C_ERRNO` on `wasm*-unknown-unknown`."
    )]
    // SAFETY: Single-threaded freestanding WebAssembly target.
    unsafe {
        *SHARED_C_ERRNO.0.get() = err;
    }
}

/// Returns the shared C `errno` pointer for `<errno.h>` and `CBL_GC_HOSTED` `"errno"`.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported C-ABI `__errno_location` symbol for freestanding WebAssembly C companions."
)]
pub extern "C" fn __errno_location() -> *mut c_int {
    SHARED_C_ERRNO.0.get()
}

/// Returns the shared C `FILE *` sentinel for `0` (`stdin`), `1` (`stdout`), or `2` (`stderr`).
///
/// # Arguments
///
/// * `which` - Stream selector (`0` = `stdin`, `1` = `stdout`, `2` = `stderr`).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported C-ABI standard stream accessor for freestanding `<stdio.h>` and `CBL_GC_HOSTED`."
)]
pub extern "C" fn coblang_rt_freestanding_stdio_stream(which: c_int) -> *mut c_void {
    match which {
        0 => SHARED_C_STDIN.0.get().cast(),
        1 => SHARED_C_STDOUT.0.get().cast(),
        2 => SHARED_C_STDERR.0.get().cast(),
        _ => core::ptr::null_mut(),
    }
}

/// Invokes C / COBOL `main_fn(argc, argv)` with heap-staged NUL-terminated arguments from [`host_args`].
///
/// # Arguments
///
/// * `main_fn` - Linked `int main(int argc, char **argv)` function pointer from `crt1-command.o`.
///
/// # Safety
///
/// `main_fn` must be a valid C-ABI `fn(c_int, *mut *mut c_char) -> c_int` entrypoint.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported `crt1-command.o` `_start` bridge invoking `main(argc, argv)`."
)]
pub unsafe extern "C" fn coblang_rt_freestanding_invoke_main(
    main_fn: Option<unsafe extern "C" fn(c_int, *mut *mut c_char) -> c_int>,
) -> c_int {
    let Some(entry) = main_fn else {
        return 0;
    };
    let args = host_args();
    let mut c_strings: Vec<CString> = args
        .into_iter()
        .map(|s| {
            let clean: Vec<u8> = s.into_bytes().into_iter().filter(|&b| b != 0).collect();
            CString::new(clean).unwrap_or_default()
        })
        .collect();
    if c_strings.is_empty() {
        c_strings.push(CString::default());
    }
    let mut raw_buffers: Vec<Vec<u8>> = c_strings
        .into_iter()
        .map(CString::into_bytes_with_nul)
        .collect();
    let mut argv_ptrs: Vec<*mut c_char> = raw_buffers
        .iter_mut()
        .map(|buf| buf.as_mut_ptr().cast::<c_char>())
        .collect();
    let arg_count = c_int::try_from(argv_ptrs.len()).unwrap_or(0);
    argv_ptrs.push(core::ptr::null_mut());
    // SAFETY: `argv_ptrs` holds `arg_count` valid NUL-terminated C strings followed by a trailing NULL.
    unsafe { entry(arg_count, argv_ptrs.as_mut_ptr()) }
}

/// Terminates the freestanding WebAssembly guest via `exit_process_flushing_coverage`.
///
/// # Arguments
///
/// * `code` - Exit status code passed to C `exit(code)`.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported C-ABI `exit` backend for `freestanding_libc.c` and `crt1-command.o`."
)]
pub extern "C" fn coblang_rt_freestanding_exit(code: c_int) -> ! {
    crate::exit_process_flushing_coverage(code)
}

/// Opens `pathname` with C stdio `mode` (`"r"`, `"w"`, `"a"`, `"r+"`, `"w+"`, `"a+"`), returning a file descriptor or `-1`.
///
/// # Arguments
///
/// * `pathname` - NUL-terminated file path string.
/// * `mode` - NUL-terminated stdio mode string.
///
/// # Safety
///
/// Non-null `pathname` and `mode` must point to valid NUL-terminated C strings.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported C-ABI `fopen` backend for `freestanding_libc.c`."
)]
pub unsafe extern "C" fn coblang_rt_freestanding_open(
    pathname: *const c_char,
    mode: *const c_char,
) -> c_int {
    if pathname.is_null() || mode.is_null() {
        set_freestanding_errno(22);
        return -1;
    }
    // SAFETY: Validated non-null C string pointers from C caller.
    let path_str = unsafe { CStr::from_ptr(pathname) }.to_string_lossy();
    // SAFETY: Validated non-null C mode pointer from C caller.
    let mode_str = unsafe { CStr::from_ptr(mode) }.to_string_lossy();
    let (oflags, fdflags, rights) = if mode_str.starts_with('w') {
        (WASI_OFLAGS_CREAT | WASI_OFLAGS_TRUNC, 0, WASI_RIGHTS_ALL)
    } else if mode_str.starts_with('a') {
        (WASI_OFLAGS_CREAT, WASI_FDFLAGS_APPEND, WASI_RIGHTS_ALL)
    } else if mode_str.contains('+') {
        (0, 0, WASI_RIGHTS_ALL)
    } else {
        (0, 0, WASI_RIGHTS_READ_ONLY)
    };
    wasi_open_path_with_rights(Path::new(path_str.as_ref()), oflags, fdflags, rights).unwrap_or(-1)
}

/// Reads up to `count` bytes from descriptor `fd` into `buf`, returning bytes read or `-1`.
///
/// # Arguments
///
/// * `fd` - Open WASI descriptor (`0` or `>= 3`).
/// * `buf` - Destination buffer pointer.
/// * `count` - Maximum byte count to read.
///
/// # Safety
///
/// When `count > 0`, `buf` must point to at least `count` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported C-ABI `read`/`fread` backend for `freestanding_libc.c`."
)]
pub unsafe extern "C" fn coblang_rt_freestanding_read(
    fd: c_int,
    buf: *mut u8,
    count: usize,
) -> isize {
    if count == 0 {
        return 0;
    }
    if buf.is_null() {
        set_freestanding_errno(22);
        return -1;
    }
    // SAFETY: Caller guarantees `buf[0..count]` is writable.
    let dst = unsafe { core::slice::from_raw_parts_mut(buf, count) };
    if fd == 0 && crate::wasm_host_abi::is_virtual_stdio_enabled() {
        let mut reader = crate::wasm_host_abi::VirtualStdinReader::default();
        return reader
            .read(dst)
            .ok()
            .and_then(|n| isize::try_from(n).ok())
            .unwrap_or(-1);
    }
    wasi_fd_read(fd, dst).map_or(-1, |n| isize::try_from(n).unwrap_or(0))
}

/// Writes `count` bytes from `buf` to descriptor `fd` (`1`, `2`, or `>= 3`), returning bytes written or `-1`.
///
/// # Arguments
///
/// * `fd` - Open WASI descriptor (`1` = stdout, `2` = stderr, `>= 3` = file).
/// * `buf` - Source byte pointer.
/// * `count` - Byte count to write.
///
/// # Safety
///
/// When `count > 0`, `buf` must point to at least `count` readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported C-ABI `write`/`fwrite` backend for `freestanding_libc.c`."
)]
pub unsafe extern "C" fn coblang_rt_freestanding_write(
    fd: c_int,
    buf: *const u8,
    count: usize,
) -> isize {
    if count == 0 {
        return 0;
    }
    if buf.is_null() {
        set_freestanding_errno(22);
        return -1;
    }
    // SAFETY: Caller guarantees `buf[0..count]` is readable.
    let src = unsafe { core::slice::from_raw_parts(buf, count) };
    if crate::wasm_host_abi::is_virtual_stdio_enabled() {
        if fd == 1 {
            let _ignored = crate::wasm_host_abi::VirtualStdoutWriter.write_all(src);
            return isize::try_from(count).unwrap_or(0);
        }
        if fd == 2 {
            let _ignored = crate::wasm_host_abi::VirtualStderrWriter.write_all(src);
            return isize::try_from(count).unwrap_or(0);
        }
    }
    match wasi_fd_write_all(fd, src) {
        Ok(()) => isize::try_from(count).unwrap_or(0),
        Err(_) => -1,
    }
}

/// Closes descriptor `fd` (`>= 3`), returning `0`.
///
/// # Arguments
///
/// * `fd` - Open WASI descriptor.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported C-ABI `close`/`fclose` backend for `freestanding_libc.c`."
)]
pub extern "C" fn coblang_rt_freestanding_close(fd: c_int) -> c_int {
    wasi_close_fd(fd);
    0
}

/// Seeks descriptor `fd` according to `(offset, whence)` (`0`=SET, `1`=CUR, `2`=END), returning new offset or `-1`.
///
/// # Arguments
///
/// * `fd` - Open WASI descriptor (`>= 3`).
/// * `offset` - Signed 64-bit byte offset.
/// * `whence` - POSIX seek origin (`0` = `SEEK_SET`, `1` = `SEEK_CUR`, `2` = `SEEK_END`).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported C-ABI `fseek`/`ftell` backend for `freestanding_libc.c`."
)]
pub extern "C" fn coblang_rt_freestanding_seek(fd: c_int, offset: i64, whence: c_int) -> i64 {
    let pos = match whence {
        0 => {
            let Ok(u) = u64::try_from(offset) else {
                set_freestanding_errno(22);
                return -1;
            };
            SeekFrom::Start(u)
        }
        1 => SeekFrom::Current(offset),
        2 => SeekFrom::End(offset),
        _ => {
            set_freestanding_errno(22);
            return -1;
        }
    };
    wasi_fd_seek(fd, pos)
        .ok()
        .and_then(|u| i64::try_from(u).ok())
        .unwrap_or(-1)
}

/// Renames `oldpath` to `newpath`, returning `0` on success or `-1` on failure.
///
/// # Arguments
///
/// * `oldpath` - NUL-terminated source path string.
/// * `newpath` - NUL-terminated destination path string.
///
/// # Safety
///
/// Non-null `oldpath` and `newpath` must point to valid NUL-terminated C strings.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported C-ABI `rename` backend for `freestanding_libc.c`."
)]
pub unsafe extern "C" fn coblang_rt_freestanding_rename(
    oldpath: *const c_char,
    newpath: *const c_char,
) -> c_int {
    if oldpath.is_null() || newpath.is_null() {
        set_freestanding_errno(22);
        return -1;
    }
    // SAFETY: Caller guarantees non-null `oldpath` and `newpath` are NUL-terminated.
    let from = unsafe { CStr::from_ptr(oldpath) }.to_string_lossy();
    // SAFETY: Caller guarantees non-null `newpath` is NUL-terminated.
    let to = unsafe { CStr::from_ptr(newpath) }.to_string_lossy();
    if fs_rename(Path::new(from.as_ref()), Path::new(to.as_ref())).is_ok() {
        0
    } else {
        -1
    }
}

/// Byte alignment and header size (`16` bytes) of C `malloc`/`calloc`/`realloc` allocations.
const C_HEAP_HEADER_BYTES: usize = 16;

/// Allocates `size` bytes of 16-byte-aligned C heap memory independent of `cob_tidy` run-unit teardown.
///
/// # Arguments
///
/// * `size` - Requested allocation byte size (`0` allocates 1 byte).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported C-ABI `malloc` backend using `std::alloc::alloc` with 16-byte size header."
)]
pub extern "C" fn coblang_rt_freestanding_c_malloc(size: usize) -> *mut u8 {
    let payload = size.max(1);
    let Some(total) = payload.checked_add(C_HEAP_HEADER_BYTES) else {
        set_freestanding_errno(12);
        return core::ptr::null_mut();
    };
    let Ok(layout) = std::alloc::Layout::from_size_align(total, C_HEAP_HEADER_BYTES) else {
        set_freestanding_errno(12);
        return core::ptr::null_mut();
    };
    // SAFETY: `layout` has non-zero size (`>= 17`) and power-of-two alignment (`16`).
    let base = unsafe { std::alloc::alloc(layout) };
    if base.is_null() {
        set_freestanding_errno(12);
        return core::ptr::null_mut();
    }
    // SAFETY: `base` points to at least `C_HEAP_HEADER_BYTES` writable 16-byte-aligned bytes.
    unsafe {
        let hdr = payload.to_ne_bytes();
        core::ptr::copy_nonoverlapping(hdr.as_ptr(), base, hdr.len());
        base.add(C_HEAP_HEADER_BYTES)
    }
}

/// Allocates `nmemb * size` zero-initialized bytes of 16-byte-aligned C heap memory.
///
/// # Arguments
///
/// * `nmemb` - Element count.
/// * `size` - Byte size per element.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported C-ABI `calloc` backend using `std::alloc::alloc_zeroed`."
)]
pub extern "C" fn coblang_rt_freestanding_c_calloc(nmemb: usize, size: usize) -> *mut u8 {
    let Some(prod) = nmemb.checked_mul(size) else {
        set_freestanding_errno(12);
        return core::ptr::null_mut();
    };
    let payload = prod.max(1);
    let Some(total) = payload.checked_add(C_HEAP_HEADER_BYTES) else {
        set_freestanding_errno(12);
        return core::ptr::null_mut();
    };
    let Ok(layout) = std::alloc::Layout::from_size_align(total, C_HEAP_HEADER_BYTES) else {
        set_freestanding_errno(12);
        return core::ptr::null_mut();
    };
    // SAFETY: `layout` has non-zero size and 16-byte alignment.
    let base = unsafe { std::alloc::alloc_zeroed(layout) };
    if base.is_null() {
        set_freestanding_errno(12);
        return core::ptr::null_mut();
    }
    // SAFETY: `base` points to at least `C_HEAP_HEADER_BYTES` writable 16-byte-aligned bytes.
    unsafe {
        let hdr = payload.to_ne_bytes();
        core::ptr::copy_nonoverlapping(hdr.as_ptr(), base, hdr.len());
        base.add(C_HEAP_HEADER_BYTES)
    }
}

/// Resizes a block previously returned by [`coblang_rt_freestanding_c_malloc`] / `calloc` / `realloc`.
///
/// # Arguments
///
/// * `ptr` - Existing payload pointer (or NULL).
/// * `new_size` - Requested new byte size.
///
/// # Safety
///
/// Non-null `ptr` must have been returned by `coblang_rt_freestanding_c_{malloc,calloc,realloc}` and not yet freed.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported C-ABI `realloc` backend using `std::alloc::realloc`."
)]
pub unsafe extern "C" fn coblang_rt_freestanding_c_realloc(
    ptr: *mut u8,
    new_size: usize,
) -> *mut u8 {
    if ptr.is_null() {
        return coblang_rt_freestanding_c_malloc(new_size);
    }
    if new_size == 0 {
        // SAFETY: Caller guarantees `ptr` is a live freestanding C heap block.
        unsafe { coblang_rt_freestanding_c_free(ptr) };
        return core::ptr::null_mut();
    }
    let Some(new_total) = new_size.checked_add(C_HEAP_HEADER_BYTES) else {
        set_freestanding_errno(12);
        return core::ptr::null_mut();
    };
    // SAFETY: `ptr` was offset by `C_HEAP_HEADER_BYTES` from the allocation base storing `old_payload`.
    let base = unsafe { ptr.sub(C_HEAP_HEADER_BYTES) };
    let mut old_hdr = [0_u8; size_of::<usize>()];
    // SAFETY: Header bytes at `base` were written on allocation.
    unsafe { core::ptr::copy_nonoverlapping(base, old_hdr.as_mut_ptr(), old_hdr.len()) };
    let old_payload = usize::from_ne_bytes(old_hdr);
    std::alloc::Layout::from_size_align(
        old_payload.saturating_add(C_HEAP_HEADER_BYTES),
        C_HEAP_HEADER_BYTES,
    )
    .map_or(core::ptr::null_mut(), |old_layout| {
        // SAFETY: `base` was allocated with `old_layout`, and `new_total > 0`.
        let new_base = unsafe { std::alloc::realloc(base, old_layout, new_total) };
        if new_base.is_null() {
            set_freestanding_errno(12);
            return core::ptr::null_mut();
        }
        // SAFETY: `new_base` holds at least `C_HEAP_HEADER_BYTES` writable bytes.
        unsafe {
            let hdr = new_size.to_ne_bytes();
            core::ptr::copy_nonoverlapping(hdr.as_ptr(), new_base, hdr.len());
            new_base.add(C_HEAP_HEADER_BYTES)
        }
    })
}

/// Frees a block previously returned by [`coblang_rt_freestanding_c_malloc`] / `calloc` / `realloc`.
///
/// # Arguments
///
/// * `ptr` - Payload pointer to release (no-op when NULL).
///
/// # Safety
///
/// Non-null `ptr` must have been returned by `coblang_rt_freestanding_c_{malloc,calloc,realloc}` and not yet freed.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported C-ABI `free` backend using `std::alloc::dealloc`."
)]
pub unsafe extern "C" fn coblang_rt_freestanding_c_free(ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    // SAFETY: `ptr` was offset by `C_HEAP_HEADER_BYTES` from the allocation base storing `payload`.
    let base = unsafe { ptr.sub(C_HEAP_HEADER_BYTES) };
    let mut hdr = [0_u8; size_of::<usize>()];
    // SAFETY: Header bytes at `base` were written on allocation.
    unsafe { core::ptr::copy_nonoverlapping(base, hdr.as_mut_ptr(), hdr.len()) };
    let payload = usize::from_ne_bytes(hdr);
    let _deallocated = std::alloc::Layout::from_size_align(
        payload.saturating_add(C_HEAP_HEADER_BYTES),
        C_HEAP_HEADER_BYTES,
    )
    .ok()
    .map(|layout| {
        // SAFETY: `base` was allocated with `layout`.
        unsafe { std::alloc::dealloc(base, layout) };
    });
}

/// Unlinks `pathname`, returning `0` on success or `-1` on failure.
///
/// # Arguments
///
/// * `pathname` - NUL-terminated file path string.
///
/// # Safety
///
/// Non-null `pathname` must point to a valid NUL-terminated C string.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported C-ABI `unlink` backend for `freestanding_libc.c`."
)]
pub unsafe extern "C" fn coblang_rt_freestanding_unlink(pathname: *const c_char) -> c_int {
    if pathname.is_null() {
        set_freestanding_errno(22);
        return -1;
    }
    // SAFETY: Caller guarantees `pathname` is NUL-terminated.
    let s = unsafe { CStr::from_ptr(pathname) }.to_string_lossy();
    if fs_remove_file(Path::new(s.as_ref())).is_ok() {
        0
    } else {
        -1
    }
}

/// Looks up environment variable `name` for C `getenv(name)`, returning a stable NUL-terminated pointer or NULL.
///
/// # Arguments
///
/// * `name` - NUL-terminated variable name pointer.
///
/// # Safety
///
/// Non-null `name` must point to a valid NUL-terminated C string.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported C-ABI `getenv` backend for `freestanding_libc.c`."
)]
pub unsafe extern "C" fn coblang_rt_freestanding_getenv(name: *const c_char) -> *mut c_char {
    /// Interned C string cache keeping returned `getenv` pointers valid for the run unit's lifetime.
    static CACHE: OnceLock<Mutex<BTreeMap<String, Box<[u8]>>>> = OnceLock::new();
    if name.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: Caller guarantees `name` is NUL-terminated.
    let key = unsafe { CStr::from_ptr(name) }.to_string_lossy();
    let Some(val) = env_var(key.as_ref()) else {
        return core::ptr::null_mut();
    };
    let mutex = CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    let composite = format!("{key}={val}");
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(composite)
        .or_insert_with(|| {
            let mut bytes: Vec<u8> = val.into_bytes().into_iter().filter(|&b| b != 0).collect();
            bytes.push(0);
            bytes.into_boxed_slice()
        })
        .as_mut_ptr()
        .cast::<c_char>()
}
