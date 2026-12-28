//! Cohesive `preopens_and_fs` submodule for `wasi_pal`.

use super::raw_syscalls::{
    low_ptr_u32, preopen_state, resolve_preopen_target, resolve_preopen_with_default,
    stage_low_path, wasi_errno_to_io_error, wasi_errno_to_posix, wasi_sys, with_bounce,
};
use super::{
    LOW_IO_BUF_CAP, WASI_CLOCK_MONOTONIC, WASI_CLOCK_REALTIME, WASI_EVENTTYPE_CLOCK,
    WASI_EVENTTYPE_FD_READ, WASI_FDFLAGS_APPEND, WASI_OFLAGS_CREAT, WASI_OFLAGS_DIRECTORY,
    WASI_OFLAGS_EXCL, WASI_OFLAGS_TRUNC, WASI_RIGHTS_READ_ONLY, WasiStdoutWriter, fd_stat, fs_stat,
    set_freestanding_errno, wasi_close_fd, wasi_fd_read, wasi_fd_write_all, wasi_open_path,
    wasi_open_path_with_rights,
};
use crate::wasi_pal::proc_exit;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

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
pub(super) fn decode_nul_terminated_strings(raw: &[u8], max_count: usize) -> Vec<String> {
    let mut out = Vec::with_capacity(max_count);
    for seg in raw.split(|&c| c == 0) {
        if out.len() >= max_count {
            break;
        }
        out.push(String::from_utf8_lossy(seg).into_owned());
    }
    out
}

/// Loads initial `KEY=VALUE` host environment variables via the active [`super::WasiSyscallVtable`].
pub(super) fn load_host_environ_map() -> BTreeMap<String, Option<String>> {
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
pub(super) fn env_overlay_slot() -> &'static Mutex<BTreeMap<String, Option<String>>> {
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
