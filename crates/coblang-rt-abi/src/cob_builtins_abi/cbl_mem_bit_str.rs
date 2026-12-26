//! Cohesive `cbl_mem_bit_str` submodule for `cob_builtins_abi`.

use super::cbl_file_ops::{
    active_param_len, extract_trimmed_text, map_cbl_filename, read_u32_slot,
};

use super::read_signed_int_sized;

use crate::cob_lifecycle_abi::{OpenByteStreamFile, with_c_abi_state};

use coblang_rt_core::accept_env::CobolDateTime;

use coblang_rt_core::with_global_runtime;

use std::ffi::{CStr, c_char};

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use std::fs;

use std::io::Write;

use std::path::Path;

#[cfg(not(target_family = "wasm"))]
use std::thread;

use std::time::Duration;

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use std::time::UNIX_EPOCH;

/// Maps a `CBL_FLUSH_FILE` `io::Result<()>` into CBL byte-stream status (`0` on success, `30` on I/O error).
///
/// # Arguments
///
/// * `res` - Flush outcome returned by the underlying stream.
#[doc(hidden)]
#[must_use]
pub const fn cbl_flush_result_to_status(res: &std::io::Result<()>) -> i32 {
    if res.is_ok() { 0 } else { 30 }
}

/// Flushes an open byte-stream handle to disk (`CBL_FLUSH_FILE`).
///
/// # Arguments
///
/// * `file_handle` - Pointer to 4-byte handle ID.
///
/// # Safety
///
/// Non-null `file_handle` must point to 4 readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_FLUSH_FILE` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_FLUSH_FILE(file_handle: *const u8) -> i32 {
    // SAFETY: Validated via `read_u32_slot`.
    let Some(hid) = (unsafe { read_u32_slot(file_handle) }) else {
        return -1;
    };
    with_c_abi_state(|st| {
        let Some(entry) = st.byte_files.get_mut(&hid) else {
            return -1;
        };
        match entry {
            OpenByteStreamFile::OsFile(file) => cbl_flush_result_to_status(&file.flush()),
            OpenByteStreamFile::VfsFile { .. } | OpenByteStreamFile::VirtualDevice { .. } => 0,
        }
    })
}

/// Deletes `file_name` from the filesystem (`CBL_DELETE_FILE`).
///
/// # Arguments
///
/// * `file_name` - Path byte pointer.
///
/// # Safety
///
/// Non-null `file_name` must point to a NUL-terminated or active COBOL path buffer.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_DELETE_FILE` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_DELETE_FILE(file_name: *const u8) -> i32 {
    let hint = active_param_len(0);
    // SAFETY: Validated via `extract_trimmed_text`.
    let Some(path_str) = (unsafe { extract_trimmed_text(file_name, hint) }) else {
        return -1;
    };
    let mapped_path = map_cbl_filename(&path_str);
    match crate::rt_pal::rt_fs_remove_file(&mapped_path) {
        Ok(()) => 0,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && hint > 0 => {
            i32::from(u16::from_ne_bytes([b'9', 13]))
        }
        Err(_) => -1,
    }
}

/// Copies `src_name` to `dst_name` (`CBL_COPY_FILE`).
///
/// # Arguments
///
/// * `src_name` - Source path byte pointer.
/// * `dst_name` - Destination path byte pointer.
///
/// # Safety
///
/// Non-null pointers must reference NUL-terminated or active COBOL path buffers.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_COPY_FILE` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_COPY_FILE(src_name: *const u8, dst_name: *const u8) -> i32 {
    let h0 = active_param_len(0);
    let h1 = active_param_len(1);
    // SAFETY: Validated via `extract_trimmed_text`.
    let (Some(src), Some(dst)) = (unsafe {
        (
            extract_trimmed_text(src_name, h0),
            extract_trimmed_text(dst_name, h1),
        )
    }) else {
        return -1;
    };
    let m_src = map_cbl_filename(&src);
    let m_dst = map_cbl_filename(&dst);
    if crate::rt_pal::rt_fs_copy(&m_src, &m_dst).is_ok() {
        0
    } else {
        -1
    }
}

/// Classifies POSIX/Windows pseudo-character device paths (`"/dev/null"`, `"NUL"`, `"\\\\.\\NUL"`, `"/dev/zero"`).
///
/// Returns `Some(false)` for null sink devices and `Some(true)` for `"/dev/zero"`.
///
/// # Arguments
///
/// * `raw_path` - Trimmed path candidate.
#[must_use]
pub(super) fn virtual_char_device_reads_zero(raw_path: &str) -> Option<bool> {
    if coblang_fileio::is_null_device_path(raw_path) {
        Some(false)
    } else if raw_path == "/dev/zero" {
        Some(true)
    } else {
        None
    }
}

/// Checks whether `file_name` exists and populates optional 24-byte `file_details` (`CBL_CHECK_FILE_EXIST`).
///
/// # Arguments
///
/// * `file_name` - Path byte pointer.
/// * `file_details` - Optional 24-byte `cblt-fileexist-buf` out-pointer, or null.
///
/// # Safety
///
/// Non-null `file_name` must be readable; non-null `file_details` must point to 24 writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_CHECK_FILE_EXIST` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_CHECK_FILE_EXIST(file_name: *const u8, file_details: *mut u8) -> i32 {
    let hint = active_param_len(0);
    // SAFETY: Validated via `extract_trimmed_text`.
    let Some(path_str) = (unsafe { extract_trimmed_text(file_name, hint) }) else {
        return 35;
    };
    let (file_len, mtime) = if virtual_char_device_reads_zero(&path_str).is_some() {
        (0_u64, Duration::ZERO)
    } else {
        let mapped_path = map_cbl_filename(&path_str);
        #[cfg(all(target_family = "wasm", target_os = "unknown"))]
        let (flen, mt) = {
            crate::rt_pal::ensure_wasi_pal_initialized();
            if crate::wasi_pal::has_preopened_host_dir() {
                let Ok(st) = crate::wasi_pal::fs_stat(&mapped_path) else {
                    return 35;
                };
                (st.size, Duration::from_nanos(st.mtime_ns))
            } else {
                let Some(l) = crate::rt_pal::rt_fs_file_len(&mapped_path) else {
                    return 35;
                };
                (l, Duration::ZERO)
            }
        };
        #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
        let (flen, mt) = {
            let Ok(meta) = fs::metadata(&mapped_path) else {
                return 35;
            };
            let mt = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .unwrap_or_default();
            (meta.len(), mt)
        };
        (flen, mt)
    };
    if !file_details.is_null() {
        let dt = CobolDateTime::from_unix_timestamp(
            i64::try_from(mtime.as_secs()).unwrap_or(0),
            mtime.subsec_micros(),
        );
        let [sz0, sz1, sz2, sz3, sz4, sz5, sz6, sz7] = file_len.to_be_bytes();
        let [yr0, yr1] = dt.year.to_be_bytes();
        let packet: [u8; 24] = [
            sz0, sz1, sz2, sz3, sz4, sz5, sz6, sz7, dt.day, dt.month, yr0, yr1, dt.hour, dt.minute,
            dt.second, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        // SAFETY: Caller guarantees 24 writable bytes at `file_details`.
        unsafe {
            core::ptr::copy_nonoverlapping(packet.as_ptr(), file_details, 24);
        }
    }
    0
}

/// Renames `old_name` to `new_name` (`CBL_RENAME_FILE`).
///
/// # Arguments
///
/// * `old_name` - Existing path byte pointer.
/// * `new_name` - Target path byte pointer.
///
/// # Safety
///
/// Non-null pointers must reference NUL-terminated or active COBOL path buffers.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_RENAME_FILE` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_RENAME_FILE(old_name: *const u8, new_name: *const u8) -> i32 {
    let h0 = active_param_len(0);
    let h1 = active_param_len(1);
    // SAFETY: Validated via `extract_trimmed_text`.
    let (Some(old_p), Some(new_p)) = (unsafe {
        (
            extract_trimmed_text(old_name, h0),
            extract_trimmed_text(new_name, h1),
        )
    }) else {
        return -1;
    };
    let m_old = map_cbl_filename(&old_p);
    let m_new = map_cbl_filename(&new_p);
    if crate::rt_pal::rt_fs_rename(&m_old, &m_new).is_ok() {
        0
    } else {
        -1
    }
}

/// Deletes a file or empty directory (`C$DELETE` / `C_DELETE`).
///
/// # Arguments
///
/// * `file_name` - Path byte pointer.
/// * `flags` - Optional mode byte (`b'D'`/`b'd'` deletes directory, else file).
///
/// # Safety
///
/// Non-null pointers must reference readable storage.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `C_DELETE` (`C$DELETE`) C-ABI symbol."
)]
pub unsafe extern "C" fn C_DELETE(file_name: *const u8, flags: *const u8) -> i32 {
    let hint = active_param_len(0);
    // SAFETY: Validated via `extract_trimmed_text`.
    let Some(path_str) = (unsafe { extract_trimmed_text(file_name, hint) }) else {
        return 1;
    };
    let is_dir = !flags.is_null() && {
        // SAFETY: Validated non-null `flags`.
        let ch = unsafe { *flags };
        ch == b'D' || ch == b'd'
    };
    let ok = if is_dir {
        crate::rt_pal::rt_fs_remove_dir(Path::new(&path_str)).is_ok()
    } else {
        crate::rt_pal::rt_fs_remove_file(Path::new(&path_str)).is_ok()
    };
    i32::from(!ok)
}

/// Copies `src_name` to `dst_name` (`C$COPY` / `C_COPY`).
///
/// # Arguments
///
/// * `src_name` - Source path byte pointer.
/// * `dst_name` - Destination path byte pointer.
/// * `flags` - Optional flags pointer (unused/nullable).
///
/// # Safety
///
/// Non-null pointers must reference readable path storage.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `C_COPY` (`C$COPY`) C-ABI symbol."
)]
pub unsafe extern "C" fn C_COPY(src_name: *const u8, dst_name: *const u8, flags: *const u8) -> i32 {
    _ = flags;
    // SAFETY: Forwarded to `CBL_COPY_FILE`.
    i32::from(unsafe { CBL_COPY_FILE(src_name, dst_name) } != 0)
}

/// Populates 16-byte `file_info` (`u64` BE size + `u32` BE `YYYYMMDD` + `u32` BE `HHMMSS00`) (`C$FILEINFO` / `C_FILEINFO`).
///
/// # Arguments
///
/// * `file_name` - Path byte pointer.
/// * `file_info` - 16-byte out-buffer pointer.
///
/// # Safety
///
/// Non-null `file_name` must be readable; non-null `file_info` must reference 16 writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `C_FILEINFO` (`C$FILEINFO`) C-ABI symbol."
)]
pub unsafe extern "C" fn C_FILEINFO(file_name: *const u8, file_info: *mut u8) -> i32 {
    if file_info.is_null() {
        return 1;
    }
    let hint = active_param_len(0);
    // SAFETY: Validated via `extract_trimmed_text`.
    let Some(path_str) = (unsafe { extract_trimmed_text(file_name, hint) }) else {
        return 1;
    };
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    let (file_len, mtime) = {
        crate::rt_pal::ensure_wasi_pal_initialized();
        let p = Path::new(&path_str);
        if crate::wasi_pal::has_preopened_host_dir() {
            let Ok(st) = crate::wasi_pal::fs_stat(p) else {
                return 1;
            };
            (st.size, Duration::from_nanos(st.mtime_ns))
        } else {
            let Some(l) = crate::rt_pal::rt_fs_file_len(p) else {
                return 1;
            };
            (l, Duration::ZERO)
        }
    };
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    let (file_len, mtime) = {
        let Ok(meta) = fs::metadata(&path_str) else {
            return 1;
        };
        let mt = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .unwrap_or_default();
        (meta.len(), mt)
    };
    let dt = CobolDateTime::from_unix_timestamp(
        i64::try_from(mtime.as_secs()).unwrap_or(0),
        mtime.subsec_micros(),
    );
    let yyyymmdd = u32::from(dt.year) * 10_000 + u32::from(dt.month) * 100 + u32::from(dt.day);
    let hhmmsscc = u32::from(dt.hour) * 1_000_000
        + u32::from(dt.minute) * 10_000
        + u32::from(dt.second) * 100
        + (dt.microsecond / 10_000);
    let [s0, s1, s2, s3, s4, s5, s6, s7] = file_len.to_be_bytes();
    let [d0, d1, d2, d3] = yyyymmdd.to_be_bytes();
    let [t0, t1, t2, t3] = hhmmsscc.to_be_bytes();
    let packet: [u8; 16] = [
        s0, s1, s2, s3, s4, s5, s6, s7, d0, d1, d2, d3, t0, t1, t2, t3,
    ];
    // SAFETY: Validated non-null `file_info` with 16-byte `FILE-INFO` group layout.
    unsafe {
        core::ptr::copy_nonoverlapping(packet.as_ptr(), file_info, 16);
    }
    0
}

/// Writes the current working directory into `dir_buf[..dir_len]` (`CBL_GET_CURRENT_DIR`).
///
/// # Arguments
///
/// * `flags` - Reserved flags (`0`).
/// * `dir_len` - Capacity of `dir_buf` in bytes.
/// * `dir_buf` - Destination byte buffer.
///
/// # Safety
///
/// When `dir_len > 0`, non-null `dir_buf` must point to `dir_len` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_GET_CURRENT_DIR` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_GET_CURRENT_DIR(flags: i32, dir_len: i32, dir_buf: *mut u8) -> i32 {
    _ = flags;
    let Ok(cap) = usize::try_from(dir_len) else {
        return -1;
    };
    if cap == 0 || dir_buf.is_null() {
        return -1;
    }
    let cwd = crate::rt_pal::rt_current_dir().unwrap_or_default();
    let cwd_str = cwd.to_string_lossy();
    let cwd_bytes = cwd_str.as_bytes();
    if cwd_bytes.len() > cap {
        return 1;
    }
    // SAFETY: Validated `cap > 0`, non-null `dir_buf`, and `cwd_bytes.len() <= cap`.
    unsafe {
        core::slice::from_raw_parts_mut(dir_buf, cap).fill(b' ');
        core::ptr::copy_nonoverlapping(cwd_bytes.as_ptr(), dir_buf, cwd_bytes.len());
    }
    0
}

/// Changes the process working directory to `dir_name` (`CBL_CHANGE_DIR`).
///
/// # Arguments
///
/// * `dir_name` - Target directory path pointer.
///
/// # Safety
///
/// Non-null `dir_name` must reference a readable path string.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_CHANGE_DIR` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_CHANGE_DIR(dir_name: *const u8) -> i32 {
    let hint = active_param_len(0);
    // SAFETY: Validated via `extract_trimmed_text`.
    let Some(path_str) = (unsafe { extract_trimmed_text(dir_name, hint) }) else {
        return -1;
    };
    if crate::rt_pal::rt_set_current_dir(Path::new(&path_str)).is_ok() {
        0
    } else {
        -1
    }
}

/// Creates directory `dir_name` (`CBL_CREATE_DIR`).
///
/// # Arguments
///
/// * `dir_name` - Directory path byte pointer.
///
/// # Safety
///
/// Non-null `dir_name` must reference a readable path string.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_CREATE_DIR` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_CREATE_DIR(dir_name: *const u8) -> i32 {
    let hint = active_param_len(0);
    // SAFETY: Validated via `extract_trimmed_text`.
    let Some(path_str) = (unsafe { extract_trimmed_text(dir_name, hint) }) else {
        return -1;
    };
    if crate::rt_pal::rt_fs_create_dir(Path::new(&path_str)).is_ok() {
        0
    } else {
        -1
    }
}

/// Removes empty directory `dir_name` (`CBL_DELETE_DIR`).
///
/// # Arguments
///
/// * `dir_name` - Directory path byte pointer.
///
/// # Safety
///
/// Non-null `dir_name` must reference a readable path string.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_DELETE_DIR` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_DELETE_DIR(dir_name: *const u8) -> i32 {
    let hint = active_param_len(0);
    // SAFETY: Validated via `extract_trimmed_text`.
    let Some(path_str) = (unsafe { extract_trimmed_text(dir_name, hint) }) else {
        return -1;
    };
    if crate::rt_pal::rt_fs_remove_dir(Path::new(&path_str)).is_ok() {
        0
    } else {
        -1
    }
}

/// Creates directory `dir_name` (`C$MAKEDIR` / `C_MAKEDIR`), returning `0` on success or `1` on failure.
///
/// # Arguments
///
/// * `dir_name` - Directory path byte pointer.
///
/// # Safety
///
/// Non-null `dir_name` must reference a readable path string.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `C_MAKEDIR` (`C$MAKEDIR`) C-ABI symbol."
)]
pub unsafe extern "C" fn C_MAKEDIR(dir_name: *const u8) -> i32 {
    // SAFETY: Forwarded to `CBL_CREATE_DIR`.
    i32::from(unsafe { CBL_CREATE_DIR(dir_name) } != 0)
}

/// Decodes a non-negative integer duration from `raw` honoring `big_endian`, `min_bin_bytes`, and packed `COMP-3` nibbles.
///
/// # Arguments
///
/// * `raw` - Source parameter byte slice.
/// * `big_endian` - `true` when `raw` stores a big-endian `USAGE BINARY` (`COMP`) integer.
/// * `min_bin_bytes` - Minimum binary integer byte width (`4` for `C$SLEEP`, `8` for `CBL_OC_NANOSLEEP`).
#[must_use]
pub fn decode_sleep_u64(raw: &[u8], big_endian: bool, min_bin_bytes: usize) -> u64 {
    if raw.is_empty() {
        return 0;
    }
    if raw.iter().all(|b| b.is_ascii_digit() || *b == b' ') {
        return String::from_utf8_lossy(raw)
            .trim()
            .parse::<u64>()
            .unwrap_or(0);
    }
    let last = raw.last().copied().unwrap_or(0);
    if !big_endian
        && matches!(last & 0x0F, 0x0A..=0x0E)
        && raw.iter().enumerate().all(|(i, &b)| {
            let hi = b >> 4;
            let lo = b & 0x0F;
            hi <= 9 && (i + 1 == raw.len() || lo <= 9)
        })
    {
        if matches!(last & 0x0F, 0x0B | 0x0D) {
            return 0;
        }
        let mut acc = 0_u64;
        for (i, &b) in raw.iter().enumerate() {
            acc = acc.saturating_mul(10).saturating_add(u64::from(b >> 4));
            if i + 1 < raw.len() {
                acc = acc.saturating_mul(10).saturating_add(u64::from(b & 0x0F));
            }
        }
        return acc;
    }
    if raw.len() < min_bin_bytes {
        return 0;
    }
    if let [b0, b1, b2, b3, b4, b5, b6, b7, ..] = raw {
        let v = if big_endian {
            i64::from_be_bytes([*b0, *b1, *b2, *b3, *b4, *b5, *b6, *b7])
        } else {
            i64::from_ne_bytes([*b0, *b1, *b2, *b3, *b4, *b5, *b6, *b7])
        };
        u64::try_from(v.max(0)).unwrap_or(0)
    } else if let [b0, b1, b2, b3, ..] = raw {
        let v = if big_endian {
            i32::from_be_bytes([*b0, *b1, *b2, *b3])
        } else {
            i32::from_ne_bytes([*b0, *b1, *b2, *b3])
        };
        u64::try_from(v.max(0)).unwrap_or(0)
    } else {
        0
    }
}

/// Sleeps for `dur` on OS/WASI targets (polling `_coblang_sigterm.req` on WebAssembly) and no-ops cleanly on freestanding `wasm*-unknown-unknown`.
///
/// # Arguments
///
/// * `dur` - Requested sleep [`Duration`].
pub(super) fn sleep_duration_portable(dur: Duration) {
    #[cfg(target_family = "wasm")]
    {
        if !crate::rt_pal::has_host_filesystem() {
            return;
        }
        let dur_ms = u64::try_from(dur.as_millis()).unwrap_or(u64::MAX);
        let start_ms = crate::rt_pal::rt_monotonic_ms();
        loop {
            if crate::rt_pal::rt_fs_remove_file(Path::new("_coblang_sigterm.req")).is_ok() {
                crate::m13_abi::handle_sigterm_request_in_continue_after();
            }
            let elapsed = crate::rt_pal::rt_monotonic_ms().saturating_sub(start_ms);
            if elapsed >= dur_ms {
                if dur_ms == 0 {
                    let sub_ms_nanos = u64::from(dur.subsec_nanos());
                    if sub_ms_nanos > 0 {
                        crate::rt_pal::rt_sleep(Duration::from_nanos(sub_ms_nanos));
                    }
                }
                break;
            }
            let rem_ms = dur_ms.saturating_sub(elapsed);
            crate::rt_pal::rt_sleep_ms(rem_ms.min(25));
        }
        if crate::rt_pal::rt_fs_remove_file(Path::new("_coblang_sigterm.req")).is_ok() {
            crate::m13_abi::handle_sigterm_request_in_continue_after();
        }
        crate::wasm_host_abi::drain_completed_wasm_fork_stdio();
    }
    #[cfg(not(target_family = "wasm"))]
    {
        thread::sleep(dur);
    }
}

/// Returns the wall-clock [`Duration`] corresponding to 1 COBOL sleep/retry second,
/// honoring `COBLANG_SLEEP_SCALE_MS` (and `COBLANG_FAST_SLEEP` fallback).
#[must_use]
pub fn cobol_sleep_second_duration() -> Duration {
    if let Some(ms) = crate::rt_pal::rt_env_var("COBLANG_SLEEP_SCALE_MS")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&ms| ms > 0)
    {
        return Duration::from_millis(ms);
    }
    if crate::rt_pal::rt_env_is_set("COBLANG_FAST_SLEEP") {
        return Duration::from_millis(1);
    }
    Duration::from_secs(1)
}

/// Sleeps for `nanos` nanoseconds parsed from `nanos_ptr` with explicit `(sz, big_endian)` metadata.
///
/// # Arguments
///
/// * `nanos_ptr` - Source parameter pointer.
/// * `sz` - Parameter byte length (`0` queries active frame or defaults to `8`).
/// * `big_endian` - Whether `nanos_ptr` is big-endian `USAGE BINARY`.
///
/// # Safety
///
/// When non-null, `nanos_ptr` must reference at least `sz` (or `8` when `sz == 0`) readable bytes.
#[must_use]
#[expect(unsafe_code, reason = "Audited `CBL_OC_NANOSLEEP` duration read.")]
pub unsafe fn nanosleep_with_meta(nanos_ptr: *const u8, sz: usize, big_endian: bool) -> i32 {
    if nanos_ptr.is_null() {
        return -1;
    }
    let hint = if sz > 0 { sz } else { active_param_len(0) };
    let len = if hint > 0 { hint } else { 8 };
    // SAFETY: Validated non-null `nanos_ptr` with `len` readable bytes.
    let raw = unsafe { core::slice::from_raw_parts(nanos_ptr, len) };
    let nanos = decode_sleep_u64(raw, big_endian, 8);
    let scaled_nanos = crate::rt_pal::rt_env_var("COBLANG_SLEEP_SCALE_MS")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&ms| ms > 0 && ms < 1000)
        .map_or(nanos, |ms| {
            (u128::from(nanos).saturating_mul(u128::from(ms)) / 1000)
                .try_into()
                .unwrap_or(u64::MAX)
        });
    sleep_duration_portable(Duration::from_nanos(scaled_nanos));
    0
}

/// Sleeps for `seconds` parsed from `seconds_ptr` with explicit `(sz, big_endian)` metadata.
///
/// # Arguments
///
/// * `seconds_ptr` - Source parameter pointer.
/// * `sz` - Parameter byte length (`0` queries active frame or defaults to `4`).
/// * `big_endian` - Whether `seconds_ptr` is big-endian `USAGE BINARY`.
///
/// # Safety
///
/// When non-null, `seconds_ptr` must reference at least `sz` (or `4` when `sz == 0`) readable bytes.
#[must_use]
#[expect(unsafe_code, reason = "Audited `C_SLEEP` duration read.")]
pub unsafe fn sleep_with_meta(seconds_ptr: *const u8, sz: usize, big_endian: bool) -> i32 {
    if seconds_ptr.is_null() {
        return -1;
    }
    let hint = if sz > 0 { sz } else { active_param_len(0) };
    let len = if hint > 0 { hint } else { 4 };
    // SAFETY: Validated non-null `seconds_ptr` with `len` readable bytes.
    let raw = unsafe { core::slice::from_raw_parts(seconds_ptr, len) };
    let secs = decode_sleep_u64(raw, big_endian, 4);
    let unit = cobol_sleep_second_duration();
    if crate::rt_pal::rt_env_is_set("COBLANG_FAST_SLEEP")
        && !crate::rt_pal::rt_env_is_set("COBLANG_SLEEP_SCALE_MS")
    {
        sleep_duration_portable(Duration::from_millis(secs.min(1)));
    } else {
        let total_ms = u128::from(secs).saturating_mul(unit.as_millis());
        sleep_duration_portable(Duration::from_millis(
            u64::try_from(total_ms).unwrap_or(u64::MAX),
        ));
    }
    0
}

/// Non-null `nanos_ptr` must reference either an active COBOL parameter or 8 readable bytes.
///
/// # Arguments
///
/// * `nanos_ptr` - Pointer to ASCII nanoseconds or 8-byte native `u64`.
///
/// # Safety
///
/// Non-null `nanos_ptr` must reference either an active COBOL parameter or 8 readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_OC_NANOSLEEP` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_OC_NANOSLEEP(nanos_ptr: *const u8) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe { nanosleep_with_meta(nanos_ptr, 0, cfg!(target_endian = "big")) }
}

/// Alias for [`CBL_OC_NANOSLEEP`] (`CBL_GC_NANOSLEEP`).
///
/// # Arguments
///
/// * `nanos_ptr` - Pointer to ASCII nanoseconds or 8-byte native `u64`.
///
/// # Safety
///
/// Non-null `nanos_ptr` must reference either an active COBOL parameter or 8 readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_GC_NANOSLEEP` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_GC_NANOSLEEP(nanos_ptr: *const u8) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe { nanosleep_with_meta(nanos_ptr, 0, cfg!(target_endian = "big")) }
}

/// Sleeps for `seconds` parsed from ASCII digits or a 4-byte `u32` (`C$SLEEP` / `C_SLEEP`).
///
/// # Arguments
///
/// * `seconds_ptr` - Pointer to ASCII seconds or 4-byte native `u32`.
///
/// # Safety
///
/// Non-null `seconds_ptr` must reference an active COBOL parameter or 4 readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `C_SLEEP` (`C$SLEEP`) C-ABI symbol."
)]
pub unsafe extern "C" fn C_SLEEP(seconds_ptr: *const u8) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe { sleep_with_meta(seconds_ptr, 0, cfg!(target_endian = "big")) }
}

/// Writes the caller's parameter count (or main CLI `argc - 1` at root frame) into `out_count` (`C$NARG` / `C_NARG`).
///
/// # Arguments
///
/// * `out_count` - Pointer to 4-byte `i32` (or active COBOL parameter width `1`/`2`/`4`/`8`).
///
/// # Safety
///
/// Non-null `out_count` must point to writable integer storage.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `C_NARG` (`C$NARG`) C-ABI symbol."
)]
pub unsafe extern "C" fn C_NARG(out_count: *mut i32) -> i32 {
    if out_count.is_null() {
        return -1;
    }
    let count = with_c_abi_state(|st| {
        st.module_stack.last().map_or_else(
            || {
                with_global_runtime(|rt| {
                    i32::try_from(rt.args().len().saturating_sub(1)).unwrap_or(0)
                })
            },
            |top| i32::try_from(top.param_ptrs.len()).unwrap_or(0),
        )
    });
    // SAFETY: Validated non-null `out_count`.
    unsafe {
        *out_count = count;
    }
    0
}

/// Returns the byte size of 1-based parameter `*param_idx_ptr` in the active module frame (`C$PARAMSIZE` / `C_PARAMSIZE`).
///
/// # Arguments
///
/// * `param_idx_ptr` - Pointer to 1-based parameter index (`i32`).
///
/// # Safety
///
/// Non-null `param_idx_ptr` must point to a readable `i32`.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `C_PARAMSIZE` (`C$PARAMSIZE`) C-ABI symbol."
)]
pub unsafe extern "C" fn C_PARAMSIZE(param_idx_ptr: *const i32) -> i32 {
    if param_idx_ptr.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `param_idx_ptr`.
    let idx_1 = unsafe { *param_idx_ptr };
    if idx_1 <= 0 {
        return -1;
    }
    let idx0 = (idx_1 - 1).cast_unsigned() as usize;
    let sz = with_c_abi_state(|st| {
        st.module_stack
            .last()
            .and_then(|f| f.param_sizes.get(idx0).copied())
            .and_then(|n| i32::try_from(n).ok())
            .unwrap_or(-1)
    });
    with_global_runtime(|rt| rt.set_return_code(sz));
    sz
}

/// Writes the caller's `PROGRAM-ID` into `out_buf[..buf_len]` (`C$CALLEDBY` / `C_CALLEDBY`),
/// returning `1` when called by a parent COBOL module or `0` at the top-level program.
///
/// # Arguments
///
/// * `out_buf` - Destination character buffer.
/// * `buf_len` - Buffer capacity (`0` falls back to active frame parameter 0 length).
///
/// # Safety
///
/// When effective length `> 0`, non-null `out_buf` must point to `eff_len` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `C_CALLEDBY` (`C$CALLEDBY`) C-ABI symbol."
)]
pub unsafe extern "C" fn C_CALLEDBY(out_buf: *mut u8, buf_len: usize) -> i32 {
    if out_buf.is_null() {
        return -1;
    }
    let eff_len = if buf_len > 0 {
        buf_len
    } else {
        active_param_len(0)
    };
    if eff_len == 0 {
        return 0;
    }
    let caller_opt = with_c_abi_state(|st| {
        if st.module_stack.len() >= 2 {
            st.module_stack
                .get(st.module_stack.len() - 2)
                .map(|f| f.module_name.clone())
                .filter(|s| !s.is_empty())
        } else {
            None
        }
    });
    // SAFETY: Validated non-null `out_buf` and `eff_len > 0`.
    unsafe {
        core::slice::from_raw_parts_mut(out_buf, eff_len).fill(b' ');
    }
    caller_opt.map_or(0, |caller| {
        let cb = caller.as_bytes();
        let n = cb.len().min(eff_len);
        // SAFETY: Validated non-null `out_buf` and `n <= cb.len().min(eff_len)`.
        unsafe {
            core::ptr::copy_nonoverlapping(cb.as_ptr(), out_buf, n);
        }
        1
    })
}

/// Returns the current OS process identifier (`C$GETPID` / `C_GETPID`).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `C_GETPID` (`C$GETPID`) C-ABI symbol."
)]
pub extern "C" fn C_GETPID() -> i32 {
    coblang_common::current_process_id_or_sandbox().cast_signed()
}

/// Replaces non-printable bytes outside `0x20..=0x7E` in `buf` with `*repl_ptr` (or `b'.'`) (`C$PRINTABLE` / `C_PRINTABLE`).
///
/// # Arguments
///
/// * `buf` - Mutable character buffer (uses active frame's parameter 0 size if `> 0`, else NUL-terminated length).
/// * `repl_ptr` - Optional 1-byte replacement character pointer, or null for `b'.'`.
///
/// # Safety
///
/// Non-null `buf` must reference writable bytes; non-null `repl_ptr` must point to 1 readable byte.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `C_PRINTABLE` (`C$PRINTABLE`) C-ABI symbol."
)]
pub unsafe extern "C" fn C_PRINTABLE(buf: *mut u8, repl_ptr: *const u8) -> i32 {
    if buf.is_null() {
        return -1;
    }
    let frame_len = active_param_len(0);
    let len = if frame_len > 0 {
        frame_len
    } else {
        // SAFETY: NUL-terminated fallback when invoked directly from C.
        unsafe { CStr::from_ptr(buf.cast::<c_char>()) }
            .to_bytes()
            .len()
    };
    let repl = if repl_ptr.is_null() {
        b'.'
    } else {
        // SAFETY: Validated non-null `repl_ptr`.
        unsafe { *repl_ptr }
    };
    // SAFETY: Validated non-null `buf` across `len` bytes.
    let slice = unsafe { core::slice::from_raw_parts_mut(buf, len) };
    for b in slice {
        if !matches!(*b, 0x20..=0x7E) {
            *b = repl;
        }
    }
    0
}

/// Writes active parameter count into `out_ptr` honoring COBOL integer byte width (`1`/`2`/`4`/`8`) and endianness.
///
/// # Arguments
///
/// * `out_ptr` - Destination integer buffer.
/// * `width` - Byte width (`1`, `2`, `8`, or default `4`).
/// * `big_endian` - `true` for big-endian `USAGE BINARY` / `COMP`, `false` for native `BINARY-LONG` / `COMP-5`.
///
/// # Safety
///
/// Non-null `out_ptr` must reference `width.max(1)` writable bytes.
#[expect(unsafe_code, reason = "Audited width-aware `C$NARG` output write.")]
pub(super) unsafe fn write_narg_sized(out_ptr: *mut u8, width: usize, big_endian: bool) -> i32 {
    if out_ptr.is_null() {
        return -1;
    }
    let count = crate::cob_lifecycle_abi::coblang_rt_current_narg().max(0);
    match width {
        1 => {
            let [b0, ..] = count.to_le_bytes();
            // SAFETY: Validated non-null `out_ptr` for 1 byte.
            unsafe { *out_ptr = b0 };
        }
        2 => {
            let v = i16::try_from(count).unwrap_or(0);
            let bytes = if big_endian {
                v.to_be_bytes()
            } else {
                v.to_ne_bytes()
            };
            // SAFETY: Validated non-null `out_ptr` for 2 bytes.
            unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), out_ptr, 2) };
        }
        8 => {
            let v = i64::from(count);
            let bytes = if big_endian {
                v.to_be_bytes()
            } else {
                v.to_ne_bytes()
            };
            // SAFETY: Validated non-null `out_ptr` for 8 bytes.
            unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), out_ptr, 8) };
        }
        _ => {
            let bytes = if big_endian {
                count.to_be_bytes()
            } else {
                count.to_ne_bytes()
            };
            // SAFETY: Validated non-null `out_ptr` for 4 bytes.
            unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), out_ptr, 4) };
        }
    }
    0
}

/// Reads a 1-based parameter index from `ptr` honoring COBOL integer byte width (`1`/`2`/`4`/`8`) and endianness.
///
/// # Arguments
///
/// * `ptr` - Source integer buffer.
/// * `width` - Byte width (`1`, `2`, `8`, or default `4`).
/// * `big_endian` - `true` for big-endian `USAGE BINARY` / `COMP`.
///
/// # Safety
///
/// Non-null `ptr` must reference `width.max(1)` readable bytes.
#[expect(unsafe_code, reason = "Audited width-aware `C$PARAMSIZE` index read.")]
pub(super) unsafe fn read_param_idx_sized(ptr: *const u8, width: usize, big_endian: bool) -> i32 {
    if ptr.is_null() {
        return -1;
    }
    let idx_val = match width {
        1 => {
            // SAFETY: Validated non-null `ptr` for 1 byte.
            i32::from(unsafe { *ptr })
        }
        2 => {
            let mut b = [0_u8; 2];
            // SAFETY: Validated non-null `ptr` for 2 bytes.
            unsafe { core::ptr::copy_nonoverlapping(ptr, b.as_mut_ptr(), 2) };
            i32::from(if big_endian {
                i16::from_be_bytes(b)
            } else {
                i16::from_ne_bytes(b)
            })
        }
        8 => {
            let mut b = [0_u8; 8];
            // SAFETY: Validated non-null `ptr` for 8 bytes.
            unsafe { core::ptr::copy_nonoverlapping(ptr, b.as_mut_ptr(), 8) };
            let v = if big_endian {
                i64::from_be_bytes(b)
            } else {
                i64::from_ne_bytes(b)
            };
            i32::try_from(v).unwrap_or(-1)
        }
        _ => {
            let mut b = [0_u8; 4];
            // SAFETY: Validated non-null `ptr` for 4 bytes.
            unsafe { core::ptr::copy_nonoverlapping(ptr, b.as_mut_ptr(), 4) };
            if big_endian {
                i32::from_be_bytes(b)
            } else {
                i32::from_ne_bytes(b)
            }
        }
    };
    // SAFETY: Stack `idx_val` is valid for 1 `i32` read.
    unsafe { C_PARAMSIZE(&raw const idx_val) }
}

/// Resolves an integer value parameter at `idx` from [`crate::cob_lifecycle_abi::coblang_rt_call_invoke`] metadata.
///
/// # Arguments
///
/// * `c_words` - Raw C/value words (`BY VALUE` scalars or `BY REFERENCE` pointers).
/// * `frame_ptrs` - Addressable parameter buffer pointers.
/// * `sizes` - Declared parameter byte sizes.
/// * `be_flags` - Per-parameter big-endian binary flags.
/// * `constants` - Passing-mode tags (`2` = `BY VALUE`).
/// * `idx` - Zero-based parameter index.
///
/// # Safety
///
/// When `constants[idx] != 2`, `sizes[idx] > 0`, and `frame_ptrs[idx] != 0`, `frame_ptrs[idx]`
/// must reference `sizes[idx]` readable bytes.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Reads validated COBOL `BY REFERENCE` scalar buffer."
)]
pub unsafe fn resolve_invoke_scalar_arg(
    c_words: &[usize],
    frame_ptrs: &[usize],
    sizes: &[usize],
    be_flags: &[u8],
    constants: &[u8],
    idx: usize,
) -> usize {
    let ck = constants.get(idx).copied().unwrap_or(0);
    let sz = sizes.get(idx).copied().unwrap_or(0);
    let raw_c = c_words.get(idx).copied().unwrap_or(0);
    if (ck & 0x03) == 2 || sz == 0 {
        return raw_c;
    }
    let ptr = frame_ptrs.get(idx).copied().unwrap_or(0);
    if ptr == 0 {
        return 0;
    }
    let be = be_flags.get(idx).copied().unwrap_or(0) != 0;
    // SAFETY: Validated non-null COBOL parameter buffer of `sz` bytes.
    let v = unsafe { read_signed_int_sized(ptr as *const u8, sz, be) };
    usize::try_from(v.max(0)).unwrap_or(0)
}
