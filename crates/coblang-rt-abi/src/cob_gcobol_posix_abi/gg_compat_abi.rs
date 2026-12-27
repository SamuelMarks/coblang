//! Cohesive `gg_compat_abi` submodule for `cob_gcobol_posix_abi`.

#[cfg(windows)]
use super::{_open_osfhandle, _read, with_suppressed_ucrt_invalid_param};

use super::{
    COB_POSIX_O_ACCMODE, COB_POSIX_O_APPEND, COB_POSIX_O_CREAT, COB_POSIX_O_RDWR,
    COB_POSIX_O_TRUNC, COB_POSIX_O_WRONLY, VirtualPosixEntry, VirtualPosixFdTable,
    current_posix_errno,
};

#[cfg(unix)]
use crate::cob_gcobol_posix_abi::read;

use crate::cob_field_decimal_abi::{
    cob_cmp, cob_decimal_add, cob_decimal_div, cob_decimal_get_field, cob_decimal_mul,
    cob_decimal_set_field, cob_decimal_sub, cob_move,
};

use crate::cob_lifecycle_abi::{cob_call, with_c_abi_state};

use crate::cob_types::{CobDecimal, CobField};

use std::collections::BTreeMap;

use std::ffi::{CStr, c_char, c_void};

use std::fs::{File, OpenOptions};

use std::io::{self, Read, Write};

#[cfg(unix)]
use std::os::fd::IntoRawFd;

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

use std::path::Path;

use std::sync::{Mutex, OnceLock};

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
pub(super) const unsafe extern "C" fn noop_ucrt_invalid_param(
    _expr: *const u16,
    _func: *const u16,
    _file: *const u16,
    _line: u32,
    _reserved: usize,
) {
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
pub(super) unsafe fn gg_apply_field_arith(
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
    pub(super) fn insert_entry(&mut self, entry: VirtualPosixEntry) -> i32 {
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
pub(super) fn file_to_posix_or_virtual_fd(file: File) -> i32 {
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
