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

/// Submodule `fd_io_and_clock` of `wasi_pal`.
mod fd_io_and_clock;
/// Submodule `preopens_and_fs` of `wasi_pal`.
mod preopens_and_fs;
/// Submodule `raw_syscalls` of `wasi_pal`.
mod raw_syscalls;

use std::ffi::c_int;
use std::sync::Mutex;

pub use self::fd_io_and_clock::{
    __errno_location, coblang_rt_freestanding_c_calloc, coblang_rt_freestanding_c_free,
    coblang_rt_freestanding_c_malloc, coblang_rt_freestanding_c_realloc,
    coblang_rt_freestanding_close, coblang_rt_freestanding_exit, coblang_rt_freestanding_getenv,
    coblang_rt_freestanding_invoke_main, coblang_rt_freestanding_open,
    coblang_rt_freestanding_read, coblang_rt_freestanding_rename, coblang_rt_freestanding_seek,
    coblang_rt_freestanding_stdio_stream, coblang_rt_freestanding_unlink,
    coblang_rt_freestanding_write, set_freestanding_errno,
};
pub use self::preopens_and_fs::{
    clock_ns, clock_realtime_unix_timestamp, env_var, exit_guest, fs_append, fs_copy,
    fs_create_dir, fs_create_dir_all, fs_exists, fs_is_dir, fs_is_file, fs_read, fs_read_dir,
    fs_read_to_string, fs_remove_dir, fs_remove_file, fs_rename, fs_set_len, fs_write,
    fs_write_create_new, host_args, monotonic_ms, poll_fd_read_ready, probe_host_environ_for_test,
    set_env, sleep_ms, sleep_ns, unset_env,
};
use self::raw_syscalls::real_wasi_path_open;
pub use self::raw_syscalls::{
    current_dir, default_wasi_syscall_vtable, fd_stat, fs_stat, has_preopened_host_dir,
    probe_preopens_for_test, resolve_initial_cwd_for_test, set_current_dir, wasi_close_fd,
    wasi_fd_read, wasi_fd_seek, wasi_fd_sync, wasi_fd_write_all, wasi_open_path,
    wasi_open_path_with_rights, with_wasi_syscall_vtable,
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

/// [`std::io::Write`] adapter writing directly to WASI file descriptor `1` (`stdout`).
#[derive(Debug, Default, Clone, Copy)]
pub struct WasiStdoutWriter;

/// [`std::io::Write`] adapter writing directly to WASI file descriptor `2` (`stderr`).
#[derive(Debug, Default, Clone, Copy)]
pub struct WasiStderrWriter;

/// [`std::io::Read`] adapter reading directly from WASI file descriptor `0` (`stdin`).
#[derive(Debug, Default, Clone, Copy)]
pub struct WasiStdinReader;

/// Random-access file stream backed by a live WASI file descriptor (`>= 3`).
#[derive(Debug)]
pub struct WasiPalStream {
    /// Owned WASI file descriptor closed on drop.
    fd: i32,
}

/// [`coblang_fileio::VirtualFsBackend`] and [`coblang_fileio::StorageBackend`] backed by WASI Preview 1 preopened host directories.
#[derive(Debug, Default, Clone, Copy)]
pub struct WasiPalVfs;

/// Single-threaded linear-memory cell sharing C `errno` and `FILE` sentinels with companion `.c` objects.
#[repr(transparent)]
struct SingleThreadCell<T>(
    /// Interior cell accessed solely on the single freestanding WebAssembly execution thread.
    core::cell::UnsafeCell<T>,
);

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

/// Byte alignment and header size (`16` bytes) of C `malloc`/`calloc`/`realloc` allocations.
const C_HEAP_HEADER_BYTES: usize = 16;
