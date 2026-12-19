//! Clean-room `libgcobol` (`__gg__*`) compatibility entrypoints and portable POSIX C-ABI shims
//! (`posix_errno`, `posix_exit`, `posix_open`, `posix_read`, `posix_write`, `posix_close`, `posix_stat`).

use std::collections::BTreeMap;
#[cfg(any(unix, windows))]
use std::ffi::c_int;
use std::ffi::{CStr, c_char, c_void};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::fd::IntoRawFd;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::cob_field_decimal_abi::{
    cob_cmp, cob_decimal_add, cob_decimal_div, cob_decimal_get_field, cob_decimal_mul,
    cob_decimal_set_field, cob_decimal_sub, cob_move,
};
use crate::cob_lifecycle_abi::{cob_call, with_c_abi_state};
use crate::cob_types::{CobDecimal, CobField};

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "Audited POSIX `read`, `write`, and `close` declarations from system `libc`."
)]
unsafe extern "C" {
    /// Reads up to `nbyte` bytes from POSIX file descriptor `fd` into `buf`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open POSIX file descriptor.
    /// * `buf` - Destination buffer pointer.
    /// * `nbyte` - Maximum byte count to read.
    fn read(fd: c_int, buf: *mut c_void, nbyte: usize) -> isize;
    /// Writes up to `nbyte` bytes from `buf` to POSIX file descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open POSIX file descriptor.
    /// * `buf` - Source buffer pointer.
    /// * `nbyte` - Byte count to write.
    fn write(fd: c_int, buf: *const c_void, nbyte: usize) -> isize;
    /// Closes POSIX file descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open POSIX file descriptor to release.
    fn close(fd: c_int) -> c_int;
}

#[cfg(windows)]
/// UCRT `_invalid_parameter_handler` C-ABI callback signature (`<stdlib.h>`).
type UcrtInvalidParamHandler = unsafe extern "C" fn(*const u16, *const u16, *const u16, u32, usize);

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "Audited MSVC Universal CRT (`ucrtbase`) file-descriptor, `errno`, `stdio`, and timezone declarations."
)]
unsafe extern "C" {
    /// Installs a thread-local UCRT invalid-parameter callback, returning the previous callback.
    ///
    /// # Arguments
    ///
    /// * `pNew` - Replacement callback (`None` restores global behavior).
    fn _set_thread_local_invalid_parameter_handler(
        pNew: Option<UcrtInvalidParamHandler>,
    ) -> Option<UcrtInvalidParamHandler>;
    /// Reads up to `cnt` bytes from UCRT file descriptor `fd` into `buf`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open UCRT file descriptor.
    /// * `buf` - Destination buffer pointer.
    /// * `cnt` - Maximum byte count to read.
    fn _read(fd: c_int, buf: *mut c_void, cnt: core::ffi::c_uint) -> c_int;
    /// Writes up to `cnt` bytes from `buf` to UCRT file descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open UCRT file descriptor.
    /// * `buf` - Source buffer pointer.
    /// * `cnt` - Byte count to write.
    fn _write(fd: c_int, buf: *const c_void, cnt: core::ffi::c_uint) -> c_int;
    /// Closes UCRT file descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open UCRT file descriptor to release.
    fn _close(fd: c_int) -> c_int;
    /// Associates a UCRT C file descriptor with an existing Win32 OS `HANDLE`.
    ///
    /// # Arguments
    ///
    /// * `osfhandle` - Raw Win32 OS file handle.
    /// * `flags` - UCRT open flags (`0` for binary read/write).
    fn _open_osfhandle(osfhandle: isize, flags: c_int) -> c_int;
    /// Returns the calling thread's UCRT `errno` pointer.
    fn _errno() -> *mut c_int;
    /// Returns the UCRT `FILE *` pointer for stream index `ix` (`0=stdin`, `1=stdout`, `2=stderr`).
    ///
    /// # Arguments
    ///
    /// * `ix` - Standard stream index (`0..=2`).
    fn __acrt_iob_func(ix: core::ffi::c_uint) -> *mut c_void;
    /// Initializes UCRT timezone globals from `TZ` or Windows system timezone.
    fn _tzset();
    /// Returns pointer to the 2-element UCRT `_tzname` array.
    fn __tzname() -> *mut *mut c_char;
    /// Returns pointer to UCRT `_timezone` seconds west of UTC.
    fn __timezone() -> *mut core::ffi::c_long;
    /// Returns pointer to UCRT `_daylight` non-zero DST indicator.
    fn __daylight() -> *mut c_int;
    /// Flushes `stream` (or all open UCRT output streams when null).
    ///
    /// # Arguments
    ///
    /// * `stream` - Target `FILE *` pointer, or null for all streams.
    fn fflush(stream: *mut c_void) -> c_int;
}

#[cfg(windows)]
/// No-op UCRT invalid-parameter callback converting invalid file-descriptor probes into `-1` (`EBADF`)
/// instead of terminating the process with `STATUS_INVALID_CRUNTIME_PARAMETER` (`0xC0000417`).
///
/// # Arguments
///
/// * `_expr` - Ignored wide expression string.
/// * `_func` - Ignored wide function string.
/// * `_file` - Ignored wide source path string.
/// * `_line` - Ignored source line number.
/// * `_reserved` - Ignored reserved word.
///
/// # Safety
///
/// Invoked exclusively by the Windows UCRT invalid-parameter dispatcher; does not dereference any pointer argument.
#[expect(
    unsafe_code,
    reason = "Audited stateless no-op UCRT `_invalid_parameter_handler` C-ABI callback."
)]
const unsafe extern "C" fn noop_ucrt_invalid_param(
    _expr: *const u16,
    _func: *const u16,
    _file: *const u16,
    _line: u32,
    _reserved: usize,
) {
}

#[cfg(windows)]
/// Executes `op` with a thread-local no-op UCRT invalid-parameter handler installed and restored.
///
/// # Arguments
///
/// * `op` - Closure invoking UCRT file-descriptor operations (`_read`, `_write`, `_close`, `_dup`, `_isatty`).
pub(crate) fn with_suppressed_ucrt_invalid_param<R>(op: impl FnOnce() -> R) -> R {
    #[expect(
        unsafe_code,
        reason = "Audited UCRT `_set_thread_local_invalid_parameter_handler` guard."
    )]
    // SAFETY: Installs a stateless `extern "C"` callback on the current thread and restores `prev` immediately.
    unsafe {
        let prev = _set_thread_local_invalid_parameter_handler(Some(noop_ucrt_invalid_param));
        let out = op();
        let _ignored = _set_thread_local_invalid_parameter_handler(prev);
        out
    }
}

/// Portable `O_ACCMODE` mask (`0x0003`) for [`posix_open`].
pub const COB_POSIX_O_ACCMODE: i32 = 0x0003;
/// Portable `O_RDONLY` flag (`0x0000`) for [`posix_open`].
pub const COB_POSIX_O_RDONLY: i32 = 0x0000;
/// Portable `O_WRONLY` flag (`0x0001`) for [`posix_open`].
pub const COB_POSIX_O_WRONLY: i32 = 0x0001;
/// Portable `O_RDWR` flag (`0x0002`) for [`posix_open`].
pub const COB_POSIX_O_RDWR: i32 = 0x0002;
/// Portable `O_CREAT` flag (`0x0200` on macOS, `0x0040` on Linux).
#[cfg(target_os = "macos")]
pub const COB_POSIX_O_CREAT: i32 = 0x0200;
/// Portable `O_CREAT` flag (`0x0040` on Linux/ELF).
#[cfg(not(target_os = "macos"))]
pub const COB_POSIX_O_CREAT: i32 = 0x0040;
/// Portable `O_TRUNC` flag (`0x0400` on macOS, `0x0200` on Linux).
#[cfg(target_os = "macos")]
pub const COB_POSIX_O_TRUNC: i32 = 0x0400;
/// Portable `O_TRUNC` flag (`0x0200` on Linux/ELF).
#[cfg(not(target_os = "macos"))]
pub const COB_POSIX_O_TRUNC: i32 = 0x0200;
/// Portable `O_APPEND` flag (`0x0008` on macOS, `0x0400` on Linux).
#[cfg(target_os = "macos")]
pub const COB_POSIX_O_APPEND: i32 = 0x0008;
/// Portable `O_APPEND` flag (`0x0400` on Linux/ELF).
#[cfg(not(target_os = "macos"))]
pub const COB_POSIX_O_APPEND: i32 = 0x0400;

/// Portable 13-field `#[repr(C)]` POSIX `stat` buffer matching `statbuf.cpy` (`104` bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CobPosixStatBuf {
    /// Device ID containing the file.
    pub st_dev: u64,
    /// Inode number.
    pub st_ino: u64,
    /// File type and permission mode bits.
    pub st_mode: u64,
    /// Hard-link count.
    pub st_nlink: u64,
    /// Owner user ID.
    pub st_uid: u64,
    /// Owner group ID.
    pub st_gid: u64,
    /// Device ID (if special file).
    pub st_rdev: u64,
    /// File size in bytes.
    pub st_size: i64,
    /// Preferred filesystem I/O block size.
    pub st_blksize: i64,
    /// Number of 512B blocks allocated.
    pub st_blocks: i64,
    /// Last access timestamp (seconds since Unix epoch).
    pub st_atime: i64,
    /// Last modification timestamp (seconds since Unix epoch).
    pub st_mtime: i64,
    /// Last status-change timestamp (seconds since Unix epoch).
    pub st_ctime: i64,
}

/// Writes `len` bytes at `ptr` (plus optional newline) to `writer` (`__gg__display` helper).
///
/// # Arguments
///
/// * `ptr` - Byte buffer pointer, or null.
/// * `len` - Byte length.
/// * `newline` - Non-zero to append `0x0A`.
/// * `writer` - Destination output stream.
///
/// # Safety
///
/// When `len > 0` and `ptr` is non-null, `ptr` must reference `len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited `__gg__display` writer helper shared with unit tests."
)]
pub unsafe fn gg_display_to_writer(
    ptr: *const u8,
    len: usize,
    newline: i32,
    writer: &mut dyn Write,
) {
    if len > 0 && !ptr.is_null() {
        // SAFETY: Validated `len > 0` and non-null `ptr`.
        let bytes = unsafe { core::slice::from_raw_parts(ptr, len) };
        let _ignored = writer.write_all(bytes);
    }
    if newline != 0 {
        let _ignored = writer.write_all(&[0x0A]);
    }
    let _ignored = writer.flush();
}

/// `libgcobol` compatibility `DISPLAY` shim (`__gg__display`).
///
/// # Arguments
///
/// * `ptr` - Byte buffer pointer, or null.
/// * `len` - Byte count.
/// * `newline` - Non-zero to append `0x0A`.
///
/// # Safety
///
/// When `len > 0` and `ptr` is non-null, `ptr` must reference `len` readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `__gg__display` C-ABI symbol."
)]
pub unsafe extern "C" fn __gg__display(ptr: *const u8, len: usize, newline: i32) {
    let mut out = io::stdout();
    // SAFETY: Forwarded to null-guarded `gg_display_to_writer`.
    unsafe {
        gg_display_to_writer(ptr, len, newline, &mut out);
    }
}

/// `libgcobol` compatibility `MOVE` shim (`__gg__move`).
///
/// # Arguments
///
/// * `dst` - Destination [`CobField`] pointer.
/// * `src` - Source [`CobField`] pointer.
///
/// # Safety
///
/// Upholds [`cob_move`] pointer invariants.
#[unsafe(no_mangle)]
#[expect(unsafe_code, reason = "Exported clean-room `__gg__move` C-ABI symbol.")]
pub unsafe extern "C" fn __gg__move(dst: *mut CobField, src: *const CobField) {
    // SAFETY: Forwarded to null-guarded `cob_move`.
    unsafe {
        cob_move(src, dst);
    }
}

/// Shared binary arithmetic helper for `__gg__add`, `__gg__subtract`, `__gg__multiply`, and `__gg__divide`.
///
/// # Arguments
///
/// * `dst` - In/out accumulator [`CobField`].
/// * `src` - Right-hand operand [`CobField`].
/// * `store_opt` - `COB_STORE_*` rounding/overflow bitmask.
/// * `op` - Decimal binary operator (`cob_decimal_add`, `cob_decimal_sub`, etc.).
///
/// # Safety
///
/// Non-null `dst` and `src` must reference valid [`CobField`] descriptors.
#[expect(
    unsafe_code,
    reason = "Shared null-guarded decimal binary helper for `__gg__*` arithmetic shims."
)]
unsafe fn gg_apply_field_arith(
    dst: *mut CobField,
    src: *const CobField,
    store_opt: i32,
    op: unsafe extern "C" fn(*mut CobDecimal, *const CobDecimal),
) -> i32 {
    if dst.is_null() || src.is_null() {
        return 1;
    }
    let mut d_acc = CobDecimal::default();
    let mut d_rhs = CobDecimal::default();
    // SAFETY: Stack-allocated `CobDecimal` registers and non-null `dst`/`src`.
    unsafe {
        cob_decimal_set_field(&raw mut d_acc, dst.cast_const());
        cob_decimal_set_field(&raw mut d_rhs, src);
        op(&raw mut d_acc, &raw const d_rhs);
        cob_decimal_get_field(&raw const d_acc, dst, store_opt)
    }
}

/// `libgcobol` compatibility `ADD` shim (`dst += src`) (`__gg__add`).
///
/// # Arguments
///
/// * `dst` - In/out accumulator [`CobField`].
/// * `src` - Addend [`CobField`].
/// * `round_opt` - `COB_STORE_*` option bitmask.
///
/// # Safety
///
/// Non-null `dst` and `src` must reference valid [`CobField`] descriptors.
#[unsafe(no_mangle)]
#[expect(unsafe_code, reason = "Exported clean-room `__gg__add` C-ABI symbol.")]
pub unsafe extern "C" fn __gg__add(
    dst: *mut CobField,
    src: *const CobField,
    round_opt: i32,
) -> i32 {
    // SAFETY: Forwarded to null-guarded `gg_apply_field_arith`.
    unsafe { gg_apply_field_arith(dst, src, round_opt, cob_decimal_add) }
}

/// `libgcobol` compatibility `SUBTRACT` shim (`dst -= src`) (`__gg__subtract`).
///
/// # Arguments
///
/// * `dst` - In/out accumulator [`CobField`].
/// * `src` - Subtrahend [`CobField`].
/// * `round_opt` - `COB_STORE_*` option bitmask.
///
/// # Safety
///
/// Non-null `dst` and `src` must reference valid [`CobField`] descriptors.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `__gg__subtract` C-ABI symbol."
)]
pub unsafe extern "C" fn __gg__subtract(
    dst: *mut CobField,
    src: *const CobField,
    round_opt: i32,
) -> i32 {
    // SAFETY: Forwarded to null-guarded `gg_apply_field_arith`.
    unsafe { gg_apply_field_arith(dst, src, round_opt, cob_decimal_sub) }
}

/// `libgcobol` compatibility `MULTIPLY` shim (`dst *= src`) (`__gg__multiply`).
///
/// # Arguments
///
/// * `dst` - In/out accumulator [`CobField`].
/// * `src` - Multiplier [`CobField`].
/// * `round_opt` - `COB_STORE_*` option bitmask.
///
/// # Safety
///
/// Non-null `dst` and `src` must reference valid [`CobField`] descriptors.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `__gg__multiply` C-ABI symbol."
)]
pub unsafe extern "C" fn __gg__multiply(
    dst: *mut CobField,
    src: *const CobField,
    round_opt: i32,
) -> i32 {
    // SAFETY: Forwarded to null-guarded `gg_apply_field_arith`.
    unsafe { gg_apply_field_arith(dst, src, round_opt, cob_decimal_mul) }
}

/// `libgcobol` compatibility `DIVIDE` shim (`dst /= src`) (`__gg__divide`).
///
/// # Arguments
///
/// * `dst` - In/out dividend/quotient [`CobField`].
/// * `src` - Divisor [`CobField`].
/// * `round_opt` - `COB_STORE_*` option bitmask.
///
/// # Safety
///
/// Non-null `dst` and `src` must reference valid [`CobField`] descriptors.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `__gg__divide` C-ABI symbol."
)]
pub unsafe extern "C" fn __gg__divide(
    dst: *mut CobField,
    src: *const CobField,
    round_opt: i32,
) -> i32 {
    // SAFETY: Forwarded to null-guarded `gg_apply_field_arith`.
    unsafe { gg_apply_field_arith(dst, src, round_opt, cob_decimal_div) }
}

/// `libgcobol` compatibility relational compare shim (`__gg__compare`).
///
/// # Arguments
///
/// * `lhs` - Left-hand [`CobField`].
/// * `rhs` - Right-hand [`CobField`].
///
/// # Safety
///
/// Non-null `lhs` and `rhs` must reference readable [`CobField`] descriptors.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `__gg__compare` C-ABI symbol."
)]
pub unsafe extern "C" fn __gg__compare(lhs: *const CobField, rhs: *const CobField) -> i32 {
    // SAFETY: Forwarded to null-guarded `cob_cmp`.
    unsafe { cob_cmp(lhs, rhs) }
}

/// `libgcobol` compatibility dynamic subprogram `CALL` shim (`__gg__call`).
///
/// # Arguments
///
/// * `name` - Nullable NUL-terminated subprogram name.
/// * `arg_count` - Argument count.
/// * `arg_values` - Pointer to `arg_count` `*mut c_void` arguments, or null.
///
/// # Safety
///
/// Upholds [`cob_call`] pointer invariants.
#[unsafe(no_mangle)]
#[expect(unsafe_code, reason = "Exported clean-room `__gg__call` C-ABI symbol.")]
pub unsafe extern "C" fn __gg__call(
    name: *const c_char,
    arg_count: i32,
    arg_values: *const *mut c_void,
) -> i32 {
    // SAFETY: Forwarded to null-guarded `cob_call`.
    unsafe { cob_call(name, arg_count, arg_values) }
}

thread_local! {
    /// Explicit thread-local POSIX `errno` override set via `FUNCTION POSIX-ERRNO(msg, new-errno)`.
    static OVERRIDDEN_POSIX_ERRNO: std::cell::Cell<Option<i32>> = const { std::cell::Cell::new(None) };
}

/// Sets or clears the thread-local POSIX `errno` override (`Some(code)` or `None`).
///
/// # Arguments
///
/// * `val` - Explicit `errno` override, or `None` to fall back to OS `errno`.
pub(crate) fn set_posix_errno_override(val: Option<i32>) {
    OVERRIDDEN_POSIX_ERRNO.with(|slot| slot.set(val));
}

/// Returns the active POSIX `errno` (preferring an explicit `POSIX-ERRNO` override over OS `errno`).
#[must_use]
pub(crate) fn current_posix_errno() -> i32 {
    OVERRIDDEN_POSIX_ERRNO
        .with(std::cell::Cell::get)
        .unwrap_or_else(|| io::Error::last_os_error().raw_os_error().unwrap_or(0))
}

/// Queries the current thread's OS `errno` and writes a space-padded human-readable message
/// into `msg_buf[..msg_len]` when `msg_buf` is non-null (`posix_errno`).
///
/// # Arguments
///
/// * `msg_buf` - Optional message buffer pointer, or null.
/// * `msg_len` - Capacity of `msg_buf` in bytes.
///
/// # Safety
///
/// When `msg_len > 0` and `msg_buf` is non-null, `msg_buf` must reference `msg_len` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `posix_errno` C-ABI symbol."
)]
pub unsafe extern "C" fn posix_errno(msg_buf: *mut u8, msg_len: usize) -> i32 {
    let code = current_posix_errno();
    if msg_len > 0 && !msg_buf.is_null() {
        let rendered = io::Error::from_raw_os_error(code).to_string();
        let bytes = rendered.as_bytes();
        let copy_n = bytes.len().min(msg_len);
        // SAFETY: Validated `msg_len > 0`, non-null `msg_buf`, and `copy_n <= bytes.len().min(msg_len)`.
        unsafe {
            core::slice::from_raw_parts_mut(msg_buf, msg_len).fill(b' ');
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), msg_buf, copy_n);
        }
    }
    code
}

/// Backing stream for a virtual POSIX file descriptor on WebAssembly targets.
#[derive(Debug)]
enum VirtualPosixEntry {
    /// OS / WASI [`File`] handle.
    OsFile(File),
    /// Virtual file cursor inside [`coblang_fileio::MemoryVfs`].
    Vfs {
        /// Target virtual file path.
        path: PathBuf,
        /// Current byte cursor.
        cursor: u64,
        /// Whether reads are allowed.
        readable: bool,
        /// Whether writes are allowed.
        writable: bool,
        /// Whether writes always append at EOF.
        append: bool,
    },
}

/// Pure-Rust virtual POSIX file-descriptor table (`fd >= 1000`) used on WebAssembly targets.
#[derive(Debug)]
pub struct VirtualPosixFdTable {
    /// Monotonically increasing virtual descriptor counter (`>= 1000`).
    next_fd: i32,
    /// Open virtual descriptors.
    entries: BTreeMap<i32, VirtualPosixEntry>,
}

impl Default for VirtualPosixFdTable {
    /// Constructs an empty [`VirtualPosixFdTable`] starting at descriptor `1000`.
    fn default() -> Self {
        Self {
            next_fd: 1000,
            entries: BTreeMap::new(),
        }
    }
}

impl VirtualPosixFdTable {
    /// Allocates the next virtual descriptor and inserts `entry`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Newly opened [`VirtualPosixEntry`] to bind to the allocated descriptor.
    fn insert_entry(&mut self, entry: VirtualPosixEntry) -> i32 {
        let fd = self.next_fd;
        self.next_fd = self.next_fd.saturating_add(1).max(1000);
        self.entries.insert(fd, entry);
        fd
    }

    /// Opens `path_str` inside [`coblang_fileio::global_memory_vfs`] with `COB_POSIX_O_*` `flags`.
    ///
    /// # Arguments
    ///
    /// * `path_str` - Virtual file path string.
    /// * `flags` - Bitmask of `COB_POSIX_O_*` flags.
    pub fn open_vfs(&mut self, path_str: &str, flags: i32) -> i32 {
        use coblang_fileio::VirtualFsBackend as _;

        let vfs = coblang_fileio::global_memory_vfs();
        let path = Path::new(path_str);
        let acc = flags & COB_POSIX_O_ACCMODE;
        let (readable, writable) = match acc {
            COB_POSIX_O_WRONLY => (false, true),
            COB_POSIX_O_RDWR => (true, true),
            _ => (true, false),
        };
        let create = (flags & COB_POSIX_O_CREAT) != 0;
        let trunc = (flags & COB_POSIX_O_TRUNC) != 0;
        let append = (flags & COB_POSIX_O_APPEND) != 0;
        if !vfs.file_exists(path) {
            if !create || !writable {
                return -1;
            }
            vfs.mount_file(path, &[]);
        } else if trunc && writable {
            let _ignored = vfs.truncate_file(path, 0);
        }
        let cursor = if append {
            vfs.file_len(path).unwrap_or(0)
        } else {
            0
        };
        self.insert_entry(VirtualPosixEntry::Vfs {
            path: path.to_path_buf(),
            cursor,
            readable,
            writable,
            append,
        })
    }

    /// Wraps an opened OS/WASI [`File`] in a virtual file descriptor.
    ///
    /// # Arguments
    ///
    /// * `file` - Newly opened [`File`].
    pub fn register_os_file(&mut self, file: File) -> i32 {
        self.insert_entry(VirtualPosixEntry::OsFile(file))
    }

    /// Reads up to `dst.len()` bytes from virtual `fd` (`-1` on unknown or write-only descriptor).
    ///
    /// # Arguments
    ///
    /// * `fd` - Virtual file descriptor.
    /// * `dst` - Destination buffer.
    pub fn read_fd(&mut self, fd: i32, dst: &mut [u8]) -> isize {
        use coblang_fileio::VirtualFsBackend as _;

        let Some(entry) = self.entries.get_mut(&fd) else {
            return -1;
        };
        match entry {
            VirtualPosixEntry::OsFile(f) => f
                .read(dst)
                .ok()
                .and_then(|n| isize::try_from(n).ok())
                .unwrap_or(-1),
            VirtualPosixEntry::Vfs {
                path,
                cursor,
                readable,
                ..
            } => {
                if !*readable {
                    return -1;
                }
                let Ok(n) = coblang_fileio::global_memory_vfs().read_at(path, *cursor, dst) else {
                    return -1;
                };
                *cursor = cursor.saturating_add(n as u64);
                isize::try_from(n).unwrap_or(-1)
            }
        }
    }

    /// Writes `src` to virtual `fd` (`-1` on unknown or read-only descriptor).
    ///
    /// # Arguments
    ///
    /// * `fd` - Virtual file descriptor.
    /// * `src` - Source bytes.
    pub fn write_fd(&mut self, fd: i32, src: &[u8]) -> isize {
        use coblang_fileio::VirtualFsBackend as _;

        let Some(entry) = self.entries.get_mut(&fd) else {
            return -1;
        };
        match entry {
            VirtualPosixEntry::OsFile(f) => f
                .write_all(src)
                .ok()
                .and_then(|()| isize::try_from(src.len()).ok())
                .unwrap_or(-1),
            VirtualPosixEntry::Vfs {
                path,
                cursor,
                writable,
                append,
                ..
            } => {
                if !*writable {
                    return -1;
                }
                let vfs = coblang_fileio::global_memory_vfs();
                let res = if *append {
                    vfs.append_bytes(path, src)
                } else {
                    vfs.write_at(path, *cursor, src)
                        .map(|()| cursor.saturating_add(src.len() as u64))
                };
                res.ok()
                    .and_then(|end| {
                        *cursor = end;
                        isize::try_from(src.len()).ok()
                    })
                    .unwrap_or(-1)
            }
        }
    }

    /// Closes virtual `fd`, returning `0` on success or `-1` if `fd` was not open.
    ///
    /// # Arguments
    ///
    /// * `fd` - Virtual file descriptor to close.
    pub fn close_fd(&mut self, fd: i32) -> i32 {
        if self.entries.remove(&fd).is_some() {
            0
        } else {
            -1
        }
    }
}

/// Returns the process-wide [`VirtualPosixFdTable`] mutex.
#[must_use]
pub fn virtual_posix_fd_table() -> &'static Mutex<VirtualPosixFdTable> {
    /// Lazily initialized virtual POSIX file-descriptor table.
    static TABLE: OnceLock<Mutex<VirtualPosixFdTable>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(VirtualPosixFdTable::default()))
}

/// Terminates the process with `status` when `stop_run_exit_enabled` is active (`posix_exit`).
///
/// # Arguments
///
/// * `status` - Exit status code.
#[unsafe(no_mangle)]
#[expect(unsafe_code, reason = "Exported clean-room `posix_exit` C-ABI symbol.")]
pub extern "C" fn posix_exit(status: i32) {
    if crate::cob_lifecycle_abi::has_pending_wasm_exception_jump() {
        return;
    }
    let should_exit = with_c_abi_state(|st| st.stop_run_exit_enabled);
    if should_exit {
        crate::exit_process_flushing_coverage(status);
    }
}

/// Opens `path` using portable POSIX `flags` and `mode`, returning a raw file descriptor or `-1` (`posix_open`).
///
/// # Arguments
///
/// * `path` - NUL-terminated filesystem path pointer.
/// * `flags` - Bitmask of `COB_POSIX_O_*` flags.
/// * `mode` - Creation permission mode (e.g. `0o644`).
///
/// # Safety
///
/// When non-null, `path` must reference a valid NUL-terminated C string.
#[unsafe(no_mangle)]
#[expect(unsafe_code, reason = "Exported clean-room `posix_open` C-ABI symbol.")]
pub unsafe extern "C" fn posix_open(path: *const c_char, flags: i32, mode: u32) -> i32 {
    if path.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `path`.
    let path_str = unsafe { CStr::from_ptr(path) }.to_string_lossy();
    if crate::wasm_host_abi::is_memory_vfs_mode_active() {
        _ = mode;
        let mut guard = virtual_posix_fd_table()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        return guard.open_vfs(path_str.as_ref(), flags);
    }
    let acc = flags & COB_POSIX_O_ACCMODE;
    let mut opts = OpenOptions::new();
    match acc {
        COB_POSIX_O_WRONLY => {
            opts.write(true);
        }
        COB_POSIX_O_RDWR => {
            opts.read(true).write(true);
        }
        _ => {
            opts.read(true);
        }
    }
    if (flags & COB_POSIX_O_CREAT) != 0 {
        opts.create(true);
    }
    if (flags & COB_POSIX_O_TRUNC) != 0 {
        opts.truncate(true);
    }
    if (flags & COB_POSIX_O_APPEND) != 0 {
        opts.append(true);
    }
    #[cfg(unix)]
    if mode != 0 {
        opts.mode(mode);
    }
    #[cfg(not(unix))]
    {
        _ = mode;
    }
    opts.open(path_str.as_ref())
        .map_or(-1, file_to_posix_or_virtual_fd)
}

/// Converts an opened [`File`] into a raw POSIX/UCRT file descriptor or virtual WASM descriptor.
///
/// # Arguments
///
/// * `file` - Newly opened [`File`] handle.
fn file_to_posix_or_virtual_fd(file: File) -> i32 {
    #[cfg(unix)]
    {
        file.into_raw_fd()
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::IntoRawHandle as _;
        let raw_h = file.into_raw_handle() as isize;
        #[expect(
            unsafe_code,
            reason = "Transfers newly opened Win32 `HANDLE` ownership to UCRT `_open_osfhandle`."
        )]
        // SAFETY: `raw_h` is a newly opened Win32 `HANDLE` transferred exclusively to UCRT `_open_osfhandle`.
        unsafe {
            _open_osfhandle(raw_h, 0)
        }
    }
    #[cfg(target_family = "wasm")]
    {
        virtual_posix_fd_table()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .register_os_file(file)
    }
}

/// Reads up to `count` bytes from POSIX/UCRT file descriptor `fd` into `buf` (`posix_read`).
///
/// # Arguments
///
/// * `fd` - Open POSIX/UCRT file descriptor.
/// * `buf` - Destination byte pointer.
/// * `count` - Maximum byte count to read.
///
/// # Safety
///
/// When `count > 0`, non-null `buf` must point to `count` writable bytes.
#[unsafe(no_mangle)]
#[expect(unsafe_code, reason = "Exported clean-room `posix_read` C-ABI symbol.")]
pub unsafe extern "C" fn posix_read(fd: i32, buf: *mut u8, count: usize) -> isize {
    if count == 0 {
        return 0;
    }
    if fd < 0 || buf.is_null() {
        return -1;
    }
    if fd >= 1000 && crate::wasm_host_abi::is_memory_vfs_mode_active() {
        // SAFETY: Validated non-null `buf` and `count > 0`.
        let dst = unsafe { core::slice::from_raw_parts_mut(buf, count) };
        return virtual_posix_fd_table()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .read_fd(fd, dst);
    }
    #[cfg(unix)]
    // SAFETY: Validated `fd >= 0`, non-null `buf`, and `count > 0`.
    unsafe {
        read(fd, buf.cast::<c_void>(), count)
    }
    #[cfg(windows)]
    {
        let clamped = core::ffi::c_uint::try_from(count).unwrap_or(core::ffi::c_uint::MAX);
        with_suppressed_ucrt_invalid_param(|| {
            // SAFETY: Validated `fd >= 0`, non-null `buf`, clamped `c_uint` byte count, and suppressed UCRT fastfail.
            let n = unsafe { _read(fd, buf.cast::<c_void>(), clamped) };
            isize::try_from(n).unwrap_or(-1)
        })
    }
    #[cfg(target_family = "wasm")]
    {
        // SAFETY: Validated non-null `buf` and `count > 0`.
        let dst = unsafe { core::slice::from_raw_parts_mut(buf, count) };
        if fd == 0 {
            crate::rt_pal::rt_stdin()
                .read(dst)
                .ok()
                .and_then(|n| isize::try_from(n).ok())
                .unwrap_or(-1)
        } else {
            virtual_posix_fd_table()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .read_fd(fd, dst)
        }
    }
}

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
fn stat_buf_from_memory_vfs(path: &Path) -> Option<CobPosixStatBuf> {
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

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "Audited POSIX C-runtime `errno`, `stdio`, `tzset`, `fork`, and `waitpid` declarations."
)]
unsafe extern "C" {
    /// Returns the macOS thread-local `errno` pointer.
    #[cfg(target_os = "macos")]
    fn __error() -> *mut c_int;
    /// Returns the Linux/BSD thread-local `errno` pointer.
    #[cfg(not(target_os = "macos"))]
    fn __errno_location() -> *mut c_int;

    /// macOS libc standard input `FILE *` pointer.
    #[cfg(target_os = "macos")]
    static mut __stdinp: *mut c_void;
    /// macOS libc standard output `FILE *` pointer.
    #[cfg(target_os = "macos")]
    static mut __stdoutp: *mut c_void;
    /// macOS libc standard error `FILE *` pointer.
    #[cfg(target_os = "macos")]
    static mut __stderrp: *mut c_void;

    /// POSIX libc standard input `FILE *` pointer.
    #[cfg(not(target_os = "macos"))]
    static mut stdin: *mut c_void;
    /// POSIX libc standard output `FILE *` pointer.
    #[cfg(not(target_os = "macos"))]
    static mut stdout: *mut c_void;
    /// POSIX libc standard error `FILE *` pointer.
    #[cfg(not(target_os = "macos"))]
    static mut stderr: *mut c_void;

    /// POSIX `tzname` standard/DST timezone abbreviation pointers.
    static mut tzname: [*mut c_char; 2];
    /// POSIX `timezone` seconds west of UTC.
    static mut timezone: isize;
    /// POSIX `daylight` non-zero DST indicator.
    static mut daylight: c_int;

    /// Initializes `tzname`, `timezone`, and `daylight` from `TZ`.
    fn tzset();
    /// Flushes `stream` (or all open output streams when null).
    ///
    /// # Arguments
    ///
    /// * `stream` - Target `FILE *` pointer, or null for all streams.
    fn fflush(stream: *mut c_void) -> c_int;
    /// Creates a child process by duplicating the calling process.
    fn fork() -> c_int;
    /// Waits for state change in child process `pid`.
    ///
    /// # Arguments
    ///
    /// * `pid` - Target child PID (`-1` for any child).
    /// * `stat_loc` - Output wait-status word pointer.
    /// * `options` - `WNOHANG` / `WUNTRACED` flags (`0` for blocking wait).
    fn waitpid(pid: c_int, stat_loc: *mut c_int, options: c_int) -> c_int;
}

#[cfg(target_os = "wasi")]
#[expect(
    unsafe_code,
    reason = "Audited `wasi-libc` C-runtime `errno` and `stdio` declarations."
)]
unsafe extern "C" {
    /// Returns the `wasi-libc` thread-local `errno` pointer.
    fn __errno_location() -> *mut i32;
    /// `wasi-libc` standard input `FILE *` pointer.
    static mut stdin: *mut c_void;
    /// `wasi-libc` standard output `FILE *` pointer.
    static mut stdout: *mut c_void;
    /// `wasi-libc` standard error `FILE *` pointer.
    static mut stderr: *mut c_void;
}

#[cfg(all(
    target_family = "wasm",
    not(target_os = "wasi"),
    not(target_os = "unknown")
))]
thread_local! {
    /// Thread-local virtual `errno` slot used on non-WASI/non-unknown WebAssembly targets.
    static WASM_THREAD_ERRNO: core::cell::UnsafeCell<i32> = const { core::cell::UnsafeCell::new(0) };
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

/// Selector for standard C `<stdio.h>` `FILE *` streams (`CBL_GC_HOSTED`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostedStdioKind {
    /// Standard input (`stdin`).
    Stdin,
    /// Standard output (`stdout`).
    Stdout,
    /// Standard error (`stderr`).
    Stderr,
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
    #[expect(
        unsafe_code,
        reason = "Flushes UCRT stdio buffers and sets `*_errno() = ENOSYS` (`40`) on Windows."
    )]
    // SAFETY: `fflush(NULL)` is valid in UCRT and `_errno()` returns the thread's writable `errno` slot.
    unsafe {
        let _ignored = fflush(core::ptr::null_mut());
        *_errno() = 40;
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

#[cfg(target_family = "wasm")]
/// Audited WebAssembly C runtime compatibility layer.
///
/// Provides `<stdio.h>` `--wrap=fopen` errno normalization (WASI), userspace `<signal.h>` (`signal`/`raise`),
/// static `<dlfcn.h>` compatibility, and cooperative single-threaded `<pthread.h>` shims (`0078`, `0101`, `0226`, `0227`).
pub mod wasi_c_compat {
    use core::ffi::{CStr, c_char, c_int, c_long, c_void};
    use std::collections::BTreeMap;
    #[cfg(target_os = "wasi")]
    use std::fs::OpenOptions;
    #[cfg(target_os = "wasi")]
    use std::io::ErrorKind;
    #[cfg(target_os = "wasi")]
    use std::os::fd::IntoRawFd as _;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

    /// Userspace WASI signal disposition table (`null = SIG_DFL`, `__SIG_IGN` pointer = `SIG_IGN`, else `extern "C" fn(c_int)` pointer).
    static WASI_SIGNAL_TABLE: [AtomicPtr<()>; 64] =
        [const { AtomicPtr::new(core::ptr::null_mut()) }; 64];

    /// Sentinel no-op handler exported for `wasi-sdk` `<signal.h>` `SIG_IGN` (`#define SIG_IGN (&__SIG_IGN)`).
    ///
    /// # Arguments
    ///
    /// * `_sig` - Ignored POSIX signal number.
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported `wasi-libc` `__SIG_IGN` sentinel symbol."
    )]
    pub const extern "C" fn __SIG_IGN(_sig: c_int) {}

    /// Sentinel error handler exported for `wasi-sdk` `<signal.h>` `SIG_ERR` (`#define SIG_ERR (&__SIG_ERR)`).
    ///
    /// # Arguments
    ///
    /// * `_sig` - Ignored POSIX signal number.
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported `wasi-libc` `__SIG_ERR` sentinel symbol."
    )]
    pub const extern "C" fn __SIG_ERR(_sig: c_int) {}

    /// Installs userspace emulated signal handler `handler` for `sig`, returning the previous disposition (`SIG_ERR` on invalid `sig`).
    ///
    /// # Arguments
    ///
    /// * `sig` - POSIX signal number (`1..64`).
    /// * `handler` - Handler function address (`0` for `SIG_DFL`, `__SIG_IGN` for `SIG_IGN`).
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported clean-room WASI `signal` C-ABI symbol."
    )]
    pub extern "C" fn signal(sig: c_int, handler: *mut ()) -> *mut () {
        let wasi_err_ptr = (__SIG_ERR as *const ()).cast_mut();
        if !(1..64).contains(&sig)
            || core::ptr::eq(handler, wasi_err_ptr)
            || handler.addr() == usize::MAX
        {
            return wasi_err_ptr;
        }
        let idx = usize::try_from(sig).unwrap_or(0);
        WASI_SIGNAL_TABLE
            .get(idx)
            .map_or(wasi_err_ptr, |slot| slot.swap(handler, Ordering::SeqCst))
    }

    /// Delivers userspace emulated signal `sig` (`1..64`) to the active handler in `WASI_SIGNAL_TABLE`.
    ///
    /// # Arguments
    ///
    /// * `sig` - POSIX signal number (`11` for `SIGSEGV`, etc.).
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported clean-room WASI `raise` C-ABI symbol invoking registered `extern \"C\" fn(c_int)`."
    )]
    pub extern "C" fn raise(sig: c_int) -> c_int {
        if !(1..64).contains(&sig) {
            return -1;
        }
        let idx = usize::try_from(sig).unwrap_or(0);
        let disp = WASI_SIGNAL_TABLE
            .get(idx)
            .map_or(core::ptr::null_mut(), |slot| slot.load(Ordering::SeqCst));
        let ign_ptr = (__SIG_IGN as *const ()).cast_mut();
        if core::ptr::eq(disp, ign_ptr) {
            return 0;
        }
        if disp.is_null() {
            super::posix_exit(128_i32.saturating_add(sig));
            return 0;
        }
        // SAFETY: Non-sentinel `disp` was registered via `signal(sig, fn_ptr)` with signature `extern "C" fn(c_int)`.
        let handler: extern "C" fn(c_int) =
            unsafe { core::mem::transmute::<*mut (), extern "C" fn(c_int)>(disp) };
        handler(sig);
        0
    }

    #[cfg(target_os = "wasi")]
    #[expect(
        unsafe_code,
        reason = "Audited `wasi-libc` `fdopen` and `__errno_location` declarations for `--wrap=fopen`."
    )]
    unsafe extern "C" {
        /// Associates a C `FILE *` stream with open WASI file descriptor `fd`.
        ///
        /// # Arguments
        ///
        /// * `fd` - Open WASI file descriptor.
        /// * `mode` - NUL-terminated stdio mode string.
        fn fdopen(fd: c_int, mode: *const c_char) -> *mut c_void;
        /// Returns the calling thread's `wasi-libc` `errno` pointer.
        fn __errno_location() -> *mut c_int;
    }

    /// Linker-wrapped `fopen` opening via `std::fs::OpenOptions` + `fdopen` and normalizing WASI `ENOENT` to POSIX `2`.
    ///
    /// # Arguments
    ///
    /// * `pathname` - NUL-terminated file path.
    /// * `mode` - NUL-terminated open mode string.
    ///
    /// # Safety
    ///
    /// Non-null `pathname` and `mode` must reference valid NUL-terminated C strings.
    #[cfg(target_os = "wasi")]
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported `wasm-ld --wrap=fopen` shim normalizing WASI `ENOENT` (`44` -> `2`)."
    )]
    pub unsafe extern "C" fn __wrap_fopen(
        pathname: *const c_char,
        mode: *const c_char,
    ) -> *mut c_void {
        if pathname.is_null() || mode.is_null() {
            return core::ptr::null_mut();
        }
        // SAFETY: Validated non-null C string pointers from C caller.
        let path_str = unsafe { CStr::from_ptr(pathname) }.to_string_lossy();
        // SAFETY: Validated non-null C mode string pointer from C caller.
        let mode_str = unsafe { CStr::from_ptr(mode) }.to_string_lossy();
        let plus = mode_str.contains('+');
        let mut opts = OpenOptions::new();
        if mode_str.starts_with('w') {
            opts.write(true).create(true).truncate(true).read(plus);
        } else if mode_str.starts_with('a') {
            opts.append(true).create(true).read(plus);
        } else {
            opts.read(true).write(plus);
        }
        match opts.open(path_str.as_ref()) {
            Ok(file) => {
                let fd = file.into_raw_fd();
                // SAFETY: `fd` is a valid newly opened descriptor and `mode` is a valid C string.
                unsafe { fdopen(fd, mode) }
            }
            Err(err) => {
                let posix_err: c_int = if err.kind() == ErrorKind::NotFound {
                    2
                } else {
                    err.raw_os_error().unwrap_or(5)
                };
                // SAFETY: `__errno_location()` returns the valid thread-local `errno` slot in `wasi-libc`.
                unsafe {
                    *__errno_location() = posix_err;
                }
                crate::cob_builtins_abi::sync_hosted_errno_after_c_call();
                core::ptr::null_mut()
            }
        }
    }

    /// Non-null opaque handle token returned by static WASI [`dlopen`] / [`dlmopen`].
    static STATIC_DL_HANDLE_TOKEN: u8 = 1;

    /// Clean-room WASI `dlopen` returning a valid handle to the linked runtime symbol table.
    ///
    /// # Arguments
    ///
    /// * `_filename` - Requested shared library path (ignored in static WASI image).
    /// * `_flags` - `RTLD_*` mode bitmask.
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported clean-room WASI `dlopen` C-ABI symbol."
    )]
    pub extern "C" fn dlopen(_filename: *const c_char, _flags: c_int) -> *mut c_void {
        core::ptr::from_ref(&STATIC_DL_HANDLE_TOKEN)
            .cast_mut()
            .cast::<c_void>()
    }

    /// Clean-room WASI `dlmopen` returning an isolated-semantics handle to the linked runtime symbol table.
    ///
    /// # Arguments
    ///
    /// * `_lmid` - Link-map namespace identifier (`LM_ID_NEWLM`).
    /// * `filename` - Requested shared library path.
    /// * `flags` - `RTLD_*` mode bitmask.
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported clean-room WASI `dlmopen` C-ABI symbol."
    )]
    pub extern "C" fn dlmopen(_lmid: c_long, filename: *const c_char, flags: c_int) -> *mut c_void {
        dlopen(filename, flags)
    }

    /// Clean-room WASI `dlsym` resolving `libcob` entrypoints and registered COBOL/C symbols.
    ///
    /// # Arguments
    ///
    /// * `_handle` - Handle returned by [`dlopen`] / [`dlmopen`].
    /// * `symbol` - NUL-terminated symbol name to resolve.
    ///
    /// # Safety
    ///
    /// When non-null, `symbol` must reference a valid NUL-terminated C string.
    #[unsafe(no_mangle)]
    #[expect(unsafe_code, reason = "Exported clean-room WASI `dlsym` C-ABI symbol.")]
    pub unsafe extern "C" fn dlsym(_handle: *mut c_void, symbol: *const c_char) -> *mut c_void {
        if symbol.is_null() {
            return core::ptr::null_mut();
        }
        // SAFETY: Validated non-null `symbol` C string.
        let name = unsafe { CStr::from_ptr(symbol) }.to_string_lossy();
        match name.as_ref() {
            "cob_init" => crate::cob_lifecycle_abi::cob_init_c_abi as *const () as *mut c_void,
            "cob_init_nomain" => crate::cob_init_nomain as *const () as *mut c_void,
            "cob_resolve" => crate::cob_lifecycle_abi::cob_resolve as *const () as *mut c_void,
            "cob_tidy" => crate::cob_tidy as *const () as *mut c_void,
            "cob_stop_run" => crate::cob_lifecycle_abi::cob_stop_run as *const () as *mut c_void,
            "cob_call" => crate::cob_lifecycle_abi::cob_call as *const () as *mut c_void,
            other => std::ffi::CString::new(other).map_or(core::ptr::null_mut(), |cs| {
                // SAFETY: `cs` is a valid NUL-terminated CString.
                unsafe { crate::cob_lifecycle_abi::cob_resolve(cs.as_ptr()) }
            }),
        }
    }

    /// Clean-room WASI `dlclose` resetting static in-binary module Working-Storage so subsequent
    /// `dlmopen` sessions observe freshly initialized state (`0101`).
    ///
    /// # Arguments
    ///
    /// * `_handle` - Handle returned by [`dlopen`] / [`dlmopen`].
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported clean-room WASI `dlclose` C-ABI symbol."
    )]
    pub extern "C" fn dlclose(_handle: *mut c_void) -> c_int {
        crate::cob_lifecycle_abi::reset_all_static_tu_entries();
        coblang_dynload::clear_dynamic_module_registry();
        crate::cob_lifecycle_abi::restore_static_tu_entries();
        crate::cob_builtins_abi::ensure_all_runtime_builtins_registered();
        0
    }

    /// Clean-room WASI `dlerror` returning null (no pending dynamic linker error).
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported clean-room WASI `dlerror` C-ABI symbol."
    )]
    pub const extern "C" fn dlerror() -> *mut c_char {
        core::ptr::null_mut()
    }

    #[cfg(not(target_feature = "atomics"))]
    /// Completed cooperative thread return pointers keyed by synthetic `pthread_t` ID on single-threaded `wasm32-wasip1`.
    static COOP_PTHREAD_RESULTS: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());
    #[cfg(not(target_feature = "atomics"))]
    /// Active cooperative `pthread_self()` identifier on single-threaded `wasm32-wasip1`.
    static ACTIVE_COOP_PTHREAD_ID: AtomicUsize = AtomicUsize::new(1);
    #[cfg(not(target_feature = "atomics"))]
    /// Monotonic counter allocating synthetic `pthread_t` handles on single-threaded `wasm32-wasip1`.
    static NEXT_COOP_PTHREAD_ID: AtomicUsize = AtomicUsize::new(2);

    /// Cooperative single-threaded `pthread_self` shim for `wasm32-wasip1`.
    #[cfg(not(target_feature = "atomics"))]
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported clean-room single-threaded WASI `pthread_self` C-ABI shim."
    )]
    pub extern "C" fn pthread_self() -> usize {
        ACTIVE_COOP_PTHREAD_ID.load(Ordering::SeqCst)
    }

    /// Cooperative single-threaded `pthread_create` shim executing `start_routine(arg)` deterministically
    /// on `wasm32-wasip1` and recording its return pointer for [`pthread_join`].
    ///
    /// # Arguments
    ///
    /// * `thread_out` - Non-null output `pthread_t` (`usize`) pointer.
    /// * `_attr` - Optional `pthread_attr_t` pointer (ignored).
    /// * `start_routine` - Thread entry callback `void *(*)(void *)`.
    /// * `arg` - Opaque argument forwarded to `start_routine`.
    ///
    /// # Safety
    ///
    /// `thread_out` must be writable and `start_routine` must be a valid C function pointer.
    #[cfg(not(target_feature = "atomics"))]
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported clean-room single-threaded WASI `pthread_create` C-ABI shim."
    )]
    pub unsafe extern "C" fn pthread_create(
        thread_out: *mut usize,
        _attr: *const c_void,
        start_routine: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
        arg: *mut c_void,
    ) -> c_int {
        let (Some(func), false) = (start_routine, thread_out.is_null()) else {
            return 22;
        };
        let tid = NEXT_COOP_PTHREAD_ID.fetch_add(1, Ordering::SeqCst);
        let prev = ACTIVE_COOP_PTHREAD_ID.swap(tid, Ordering::SeqCst);
        // SAFETY: Caller guarantees `func` is a valid `void *(*)(void *)` C callback.
        let ret = unsafe { func(arg) };
        ACTIVE_COOP_PTHREAD_ID.store(prev, Ordering::SeqCst);
        let _ignored = COOP_PTHREAD_RESULTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(tid, ret as usize);
        // SAFETY: Validated non-null `thread_out`.
        unsafe {
            *thread_out = tid;
        }
        0
    }

    /// Cooperative single-threaded `pthread_join` shim retrieving the result stored by [`pthread_create`].
    ///
    /// # Arguments
    ///
    /// * `thread` - Synthetic `pthread_t` handle returned by [`pthread_create`].
    /// * `retval` - Optional output `void **` receiving the thread's return value.
    ///
    /// # Safety
    ///
    /// When non-null, `retval` must reference a writable `*mut c_void` slot.
    #[cfg(not(target_feature = "atomics"))]
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported clean-room single-threaded WASI `pthread_join` C-ABI shim."
    )]
    pub unsafe extern "C" fn pthread_join(thread: usize, retval: *mut *mut c_void) -> c_int {
        let res = COOP_PTHREAD_RESULTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&thread)
            .unwrap_or(0);
        if !retval.is_null() {
            // SAFETY: Validated non-null `retval`.
            unsafe {
                *retval = res as *mut c_void;
            }
        }
        0
    }
}
