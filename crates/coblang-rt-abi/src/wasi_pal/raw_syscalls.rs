//! Cohesive `raw_syscalls` submodule for `wasi_pal`.

use super::{
    ACTIVE_WASI_VTABLE, LOW_IO_BUF_CAP, LOW_PATH_BUF_CAP, PreopenState, REAL_WASI_VTABLE,
    WASI_BOUNCE, WASI_FILETYPE_DIRECTORY, WASI_LOOKUP_SYMLINK_FOLLOW, WASI_OFLAGS_DIRECTORY,
    WASI_RIGHTS_ALL, WASI_RIGHTS_DIR, WASI_WHENCE_CUR, WASI_WHENCE_END, WASI_WHENCE_SET,
    WasiLowBounceBuffer, WasiPathOpenReq, WasiStatSummary, WasiSyscallVtable, env_var, fs_is_dir,
    set_freestanding_errno,
};
use crate::wasi_pal::path_open;
use std::ffi::c_int;
use std::io::{self, ErrorKind, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Forwards a [`WasiPathOpenReq`] to `wasi_snapshot_preview1::path_open`.
///
/// # Arguments
///
/// * `req` - Bundled WASI `path_open` parameters.
///
/// # Safety
///
/// `req.path_ptr` and `req.opened_fd_ptr` must reference valid low-memory buffers.
pub(super) unsafe fn real_wasi_path_open(req: WasiPathOpenReq) -> i32 {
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

/// Returns the default production [`WasiSyscallVtable`].
#[doc(hidden)]
#[must_use]
pub const fn default_wasi_syscall_vtable() -> WasiSyscallVtable {
    REAL_WASI_VTABLE
}

/// Snapshots the currently active [`WasiSyscallVtable`].
#[inline]
pub(super) fn wasi_sys() -> WasiSyscallVtable {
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

/// Executes `op` with exclusive access to [`WASI_BOUNCE`], recovering cleanly if poisoned.
///
/// # Arguments
///
/// * `op` - Closure operating on the low-memory bounce buffer.
pub(super) fn with_bounce<R>(op: impl FnOnce(&mut WasiLowBounceBuffer) -> R) -> R {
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
pub(super) fn low_ptr_u32<T>(ptr: *const T) -> u32 {
    u32::try_from(ptr.addr()).unwrap_or(0)
}

/// Converts a raw WASI errno integer into an [`io::Error`].
///
/// # Arguments
///
/// * `errno` - Non-zero WASI `errno` code.
pub(super) fn wasi_errno_to_io_error(errno: i32) -> io::Error {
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
pub(super) const fn wasi_errno_to_posix(wasi_err: i32) -> c_int {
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

/// Probes `fd = 3..16` against the active [`WasiSyscallVtable`] to discover preopened directories.
pub(super) fn discover_preopen_state() -> PreopenState {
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
pub(super) fn preopen_state() -> &'static PreopenState {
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
pub(super) fn resolve_initial_virtual_cwd() -> PathBuf {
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
pub(super) fn virtual_cwd_slot() -> &'static Mutex<PathBuf> {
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
pub(super) fn normalize_lexical_path(path: &Path) -> PathBuf {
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
pub(super) fn resolve_preopen_with_default(
    default_fd: i32,
    st: &PreopenState,
    path: &Path,
) -> (i32, String) {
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
pub(super) fn resolve_preopen_target(path: &Path) -> io::Result<(i32, String)> {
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
pub(super) fn stage_low_path(
    dst: &mut [u8; LOW_PATH_BUF_CAP],
    rel: &str,
) -> io::Result<(u32, u32)> {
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

/// Decodes a 64-byte WASI `filestat_t` array into [`WasiStatSummary`].
///
/// # Arguments
///
/// * `raw` - Raw 64-byte little-endian `filestat_t` buffer.
pub(super) fn decode_filestat(raw: &[u8; 64]) -> WasiStatSummary {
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
