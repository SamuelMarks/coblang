//! Cohesive `fd_io_and_clock` submodule for `wasi_pal`.

use super::{
    C_HEAP_HEADER_BYTES, SHARED_C_ERRNO, SHARED_C_STDERR, SHARED_C_STDIN, SHARED_C_STDOUT,
    SingleThreadCell, WASI_FDFLAGS_APPEND, WASI_OFLAGS_CREAT, WASI_OFLAGS_TRUNC, WASI_RIGHTS_ALL,
    WASI_RIGHTS_READ_ONLY, WasiPalStream, WasiPalVfs, WasiStderrWriter, WasiStdinReader, env_var,
    fs_append, fs_create_dir_all, fs_exists, fs_is_dir, fs_read, fs_read_dir, fs_remove_file,
    fs_rename, fs_set_len, fs_stat, fs_write, host_args, wasi_close_fd, wasi_fd_read, wasi_fd_seek,
    wasi_fd_sync, wasi_fd_write_all, wasi_open_path, wasi_open_path_with_rights,
};
use coblang_common::{CoblangError, Result};
use coblang_fileio::{
    BackendWriteBuffering, FilePresence, HostFsDelegate, RandomAccessStream, StorageBackend,
    StorageOpenRequest, VirtualFsBackend,
};
use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::{self, ErrorKind, Read, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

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

#[expect(
    unsafe_code,
    reason = "Freestanding `wasm*-unknown-unknown` has no threads (`!target_feature = \"atomics\"`)."
)]
// SAFETY: `wasm32-unknown-unknown` and `wasm64-unknown-unknown` are single-threaded targets.
unsafe impl<T> Sync for SingleThreadCell<T> {}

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
