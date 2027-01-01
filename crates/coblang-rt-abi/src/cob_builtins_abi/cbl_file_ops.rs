//! Cohesive `cbl_file_ops` submodule for `cob_builtins_abi`.

use super::cbl_mem_bit_str::virtual_char_device_reads_zero;

use super::{CblEnvLookup, CblIntEndian, read_signed_int_sized};

use crate::cob_lifecycle_abi::{OpenByteStreamFile, with_c_abi_state};

use coblang_rt_core::with_global_runtime;

use std::ffi::{CStr, c_char};

use std::fs::OpenOptions;

use std::io::{Read, Seek, SeekFrom, Write};

#[cfg(not(target_family = "wasm"))]
use std::process::Command;

/// Extracts a trimmed filesystem path or shell command string from `raw_ptr`, honoring `hint_len`
/// when `> 0` (COBOL fixed-width `PIC X(n)` field) or NUL-termination when `hint_len == 0` (C caller).
///
/// # Arguments
///
/// * `raw_ptr` - Candidate byte pointer, or null.
/// * `hint_len` - Known COBOL parameter byte length (`0` when unknown / C caller).
///
/// # Safety
///
/// When non-null, `raw_ptr` must reference either `hint_len` readable bytes (if `hint_len > 0`)
/// or a NUL-terminated C string (if `hint_len == 0`).
#[must_use]
#[expect(
    unsafe_code,
    reason = "Audited string extraction for `SYSTEM`, `CBL_*`, and `C$*` path/command arguments."
)]
pub(super) unsafe fn extract_trimmed_text(raw_ptr: *const u8, hint_len: usize) -> Option<String> {
    if raw_ptr.is_null() {
        return None;
    }
    let raw_slice = if hint_len > 0 {
        // SAFETY: Caller guarantees `hint_len` readable bytes at `raw_ptr`.
        let full = unsafe { core::slice::from_raw_parts(raw_ptr, hint_len) };
        let nul_pos = full.iter().position(|&b| b == 0).unwrap_or(full.len());
        full.get(..nul_pos).unwrap_or(full)
    } else {
        // SAFETY: Caller guarantees NUL-terminated C string when `hint_len == 0`.
        unsafe { CStr::from_ptr(raw_ptr.cast::<c_char>()) }.to_bytes()
    };
    let text = String::from_utf8_lossy(raw_slice);
    let trimmed = text.trim_end_matches(' ');
    if trimmed.is_empty() {
        None
    } else {
        Some(String::from(trimmed))
    }
}

/// Queries the active call frame's declared byte length for parameter `param_idx` (`0` if absent).
///
/// # Arguments
///
/// * `param_idx` - Zero-based parameter index.
#[must_use]
pub(super) fn active_param_len(param_idx: usize) -> usize {
    with_c_abi_state(|st| {
        st.module_stack
            .last()
            .and_then(|f| f.param_sizes.get(param_idx).copied())
            .unwrap_or(0)
    })
}

/// Execution scheduling mode classified for a native `CALL "SYSTEM"` shell command.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemExecMode {
    /// Run synchronously in the foreground and return the child exit status.
    Foreground,
    /// Spawn detached in the background (trailing single `&`) and reap on run-unit teardown.
    Background,
}

/// Normalizes a native `CALL "SYSTEM"` command string across POSIX and Windows (`cmd.exe`)
/// and classifies whether a trailing single `&` requests asynchronous background execution.
///
/// # Arguments
///
/// * `command_str` - Trimmed command text passed to [`SYSTEM`].
/// * `is_windows` - `true` to normalize leading `./prog` relative executable paths for `cmd.exe`.
/// * `is_file_fn` - Filesystem probe testing whether a candidate executable path exists.
#[cfg(not(target_family = "wasm"))]
#[must_use]
pub fn prepare_native_system_command(
    command_str: &str,
    is_windows: bool,
    is_file_fn: &dyn Fn(&std::path::Path) -> bool,
) -> (String, SystemExecMode) {
    let trimmed = command_str.trim_end();
    let (core_cmd, mode) = match trimmed.strip_suffix('&') {
        Some(prefix) if !prefix.ends_with('&') => (prefix.trim_end(), SystemExecMode::Background),
        _ => (trimmed, SystemExecMode::Foreground),
    };
    let normalized = if is_windows {
        crate::fileio_abi::normalize_windows_pipe_command_with_probe(core_cmd, is_file_fn)
    } else {
        String::from(core_cmd)
    };
    (normalized, mode)
}

/// Executes a host shell command (`sh -c` on Unix, `cmd.exe /D /S /C` on Windows) and returns its exit code (`SYSTEM`).
///
/// # Arguments
///
/// * `cmd` - Command text pointer (NUL-terminated or space-padded COBOL field).
///
/// # Safety
///
/// When non-null, `cmd` must point to a NUL-terminated string or active COBOL parameter buffer.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `SYSTEM` C-ABI subroutine with null guard."
)]
pub unsafe extern "C" fn SYSTEM(cmd: *const u8) -> i32 {
    let hint = active_param_len(0);
    // SAFETY: Forwarded with audited null check and `hint` length.
    let Some(command_str) = (unsafe { extract_trimmed_text(cmd, hint) }) else {
        return -1;
    };
    if let Some(hook_rc) = crate::wasm_host_abi::invoke_wasm_system_command(&command_str) {
        return hook_rc;
    }
    #[cfg(target_family = "wasm")]
    {
        crate::wasm_host_abi::try_wasm_host_rpc_exec(&command_str, None, false)
            .map_or(-1, |(rc, _)| rc)
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let (prepared_cmd, exec_mode) =
            prepare_native_system_command(&command_str, cfg!(windows), &std::path::Path::is_file);
        #[cfg(windows)]
        let mut child = {
            use std::os::windows::process::CommandExt as _;

            let mut c = Command::new("cmd");
            c.args(["/D", "/S", "/C"])
                .raw_arg(format!("\"{prepared_cmd}\""));
            c
        };
        #[cfg(not(windows))]
        let mut child = {
            let mut c = Command::new("sh");
            c.arg("-c").arg(&prepared_cmd);
            c
        };
        if let Ok(raw_path) = std::env::var("PATH")
            && raw_path.contains("$PATH")
        {
            let sanitized =
                raw_path.replace("$PATH", "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin");
            child.env("PATH", sanitized);
        }
        let overrides: Vec<(String, String)> = with_global_runtime(|rt| {
            rt.env_overrides()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        });
        for (k, v) in overrides {
            child.env(k, v);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            let _ignored = child.process_group(0);
        }
        match exec_mode {
            SystemExecMode::Background => {
                child
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                child.spawn().map_or(1, |spawned| {
                    crate::wasm_host_abi::register_native_background_child(spawned);
                    0
                })
            }
            SystemExecMode::Foreground => child
                .status()
                .ok()
                .and_then(|status| status.code())
                .unwrap_or(1),
        }
    }
}

/// Applies binary bitwise operator `op(src_byte, dst_byte)` across `length` bytes (`CBL_AND`, `CBL_OR`, etc.).
///
/// # Arguments
///
/// * `src` - Read-only source byte buffer.
/// * `dst` - In-place destination byte buffer.
/// * `length` - Byte count to transform.
/// * `op` - Pure byte-wise combiner `(src_byte, dst_byte) -> new_dst_byte`.
///
/// # Safety
///
/// When `length > 0`, non-null `src` and `dst` must point to `length` readable/writable bytes (`src` and `dst` may alias).
#[expect(
    unsafe_code,
    reason = "Shared null-guarded bitwise buffer combinator for `CBL_*` routines."
)]
pub(super) unsafe fn apply_bitwise_binary(
    src: *const u8,
    dst: *mut u8,
    length: usize,
    op: fn(u8, u8) -> u8,
) -> i32 {
    if length == 0 {
        return 0;
    }
    if src.is_null() || dst.is_null() {
        return -1;
    }
    // SAFETY: Copy `src` first so aliasing `src == dst` is 100% sound.
    let src_copy = unsafe { core::slice::from_raw_parts(src, length) }.to_vec();
    // SAFETY: Validated non-null `dst` and `length > 0` after dropping shared borrow.
    let dst_slice = unsafe { core::slice::from_raw_parts_mut(dst, length) };
    for (d, &s) in dst_slice.iter_mut().zip(src_copy.iter()) {
        *d = op(s, *d);
    }
    0
}

/// Bitwise `dst[i] &= src[i]` across `length` bytes (`CBL_AND`).
///
/// # Arguments
///
/// * `src` - Source byte pointer.
/// * `dst` - Destination byte pointer.
/// * `length` - Byte length.
///
/// # Safety
///
/// Upholds `apply_bitwise_binary` pointer invariants.
#[unsafe(no_mangle)]
#[expect(unsafe_code, reason = "Exported clean-room `CBL_AND` C-ABI symbol.")]
pub unsafe extern "C" fn CBL_AND(src: *const u8, dst: *mut u8, length: usize) -> i32 {
    // SAFETY: Forwarded to null-guarded `apply_bitwise_binary`.
    unsafe { apply_bitwise_binary(src, dst, length, |s, d| s & d) }
}

/// Bitwise `dst[i] |= src[i]` across `length` bytes (`CBL_OR`).
///
/// # Arguments
///
/// * `src` - Source byte pointer.
/// * `dst` - Destination byte pointer.
/// * `length` - Byte length.
///
/// # Safety
///
/// Upholds `apply_bitwise_binary` pointer invariants.
#[unsafe(no_mangle)]
#[expect(unsafe_code, reason = "Exported clean-room `CBL_OR` C-ABI symbol.")]
pub unsafe extern "C" fn CBL_OR(src: *const u8, dst: *mut u8, length: usize) -> i32 {
    // SAFETY: Forwarded to null-guarded `apply_bitwise_binary`.
    unsafe { apply_bitwise_binary(src, dst, length, |s, d| s | d) }
}

/// Bitwise NOR `dst[i] = !(src[i] | dst[i])` across `length` bytes (`CBL_NOR`).
///
/// # Arguments
///
/// * `src` - Source byte pointer.
/// * `dst` - Destination byte pointer.
/// * `length` - Byte length.
///
/// # Safety
///
/// Upholds `apply_bitwise_binary` pointer invariants.
#[unsafe(no_mangle)]
#[expect(unsafe_code, reason = "Exported clean-room `CBL_NOR` C-ABI symbol.")]
pub unsafe extern "C" fn CBL_NOR(src: *const u8, dst: *mut u8, length: usize) -> i32 {
    // SAFETY: Forwarded to null-guarded `apply_bitwise_binary`.
    unsafe { apply_bitwise_binary(src, dst, length, |s, d| !(s | d)) }
}

/// Bitwise `dst[i] ^= src[i]` across `length` bytes (`CBL_XOR`).
///
/// # Arguments
///
/// * `src` - Source byte pointer.
/// * `dst` - Destination byte pointer.
/// * `length` - Byte length.
///
/// # Safety
///
/// Upholds `apply_bitwise_binary` pointer invariants.
#[unsafe(no_mangle)]
#[expect(unsafe_code, reason = "Exported clean-room `CBL_XOR` C-ABI symbol.")]
pub unsafe extern "C" fn CBL_XOR(src: *const u8, dst: *mut u8, length: usize) -> i32 {
    // SAFETY: Forwarded to null-guarded `apply_bitwise_binary`.
    unsafe { apply_bitwise_binary(src, dst, length, |s, d| s ^ d) }
}

/// Bitwise equivalence `dst[i] = !(src[i] ^ dst[i])` across `length` bytes (`CBL_EQ`).
///
/// # Arguments
///
/// * `src` - Source byte pointer.
/// * `dst` - Destination byte pointer.
/// * `length` - Byte length.
///
/// # Safety
///
/// Upholds `apply_bitwise_binary` pointer invariants.
#[unsafe(no_mangle)]
#[expect(unsafe_code, reason = "Exported clean-room `CBL_EQ` C-ABI symbol.")]
pub unsafe extern "C" fn CBL_EQ(src: *const u8, dst: *mut u8, length: usize) -> i32 {
    // SAFETY: Forwarded to null-guarded `apply_bitwise_binary`.
    unsafe { apply_bitwise_binary(src, dst, length, |s, d| !(s ^ d)) }
}

/// Bitwise implication `dst[i] = (!src[i]) | dst[i]` across `length` bytes (`CBL_IMP`).
///
/// # Arguments
///
/// * `src` - Source byte pointer.
/// * `dst` - Destination byte pointer.
/// * `length` - Byte length.
///
/// # Safety
///
/// Upholds `apply_bitwise_binary` pointer invariants.
#[unsafe(no_mangle)]
#[expect(unsafe_code, reason = "Exported clean-room `CBL_IMP` C-ABI symbol.")]
pub unsafe extern "C" fn CBL_IMP(src: *const u8, dst: *mut u8, length: usize) -> i32 {
    // SAFETY: Forwarded to null-guarded `apply_bitwise_binary`.
    unsafe { apply_bitwise_binary(src, dst, length, |s, d| (!s) | d) }
}

/// Bitwise non-implication `dst[i] = src[i] & (!dst[i])` across `length` bytes (`CBL_NIMP`).
///
/// # Arguments
///
/// * `src` - Source byte pointer.
/// * `dst` - Destination byte pointer.
/// * `length` - Byte length.
///
/// # Safety
///
/// Upholds `apply_bitwise_binary` pointer invariants.
#[unsafe(no_mangle)]
#[expect(unsafe_code, reason = "Exported clean-room `CBL_NIMP` C-ABI symbol.")]
pub unsafe extern "C" fn CBL_NIMP(src: *const u8, dst: *mut u8, length: usize) -> i32 {
    // SAFETY: Forwarded to null-guarded `apply_bitwise_binary`.
    unsafe { apply_bitwise_binary(src, dst, length, |s, d| s & (!d)) }
}

/// Bitwise complement `dst[i] = !dst[i]` across `length` bytes (`CBL_NOT`).
///
/// # Arguments
///
/// * `dst` - Target byte pointer.
/// * `length` - Byte length.
///
/// # Safety
///
/// When `length > 0`, non-null `dst` must point to `length` writable bytes.
#[unsafe(no_mangle)]
#[expect(unsafe_code, reason = "Exported clean-room `CBL_NOT` C-ABI symbol.")]
pub unsafe extern "C" fn CBL_NOT(dst: *mut u8, length: usize) -> i32 {
    if length == 0 {
        return 0;
    }
    if dst.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `dst` and `length > 0`.
    let slice = unsafe { core::slice::from_raw_parts_mut(dst, length) };
    for b in slice {
        *b = !*b;
    }
    0
}

/// Converts `length` ASCII bytes at `buf` to uppercase in place (`CBL_TOUPPER`).
///
/// # Arguments
///
/// * `buf` - Mutable character buffer pointer.
/// * `length` - Byte count to uppercase.
///
/// # Safety
///
/// When `length > 0`, non-null `buf` must point to `length` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_TOUPPER` C-ABI symbol."
)]
pub const unsafe extern "C" fn CBL_TOUPPER(buf: *mut u8, length: usize) -> i32 {
    if length == 0 {
        return 0;
    }
    if buf.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `buf` and `length > 0`.
    unsafe { core::slice::from_raw_parts_mut(buf, length) }.make_ascii_uppercase();
    0
}

/// Converts `length` ASCII bytes at `buf` to lowercase in place (`CBL_TOLOWER`).
///
/// # Arguments
///
/// * `buf` - Mutable character buffer pointer.
/// * `length` - Byte count to lowercase.
///
/// # Safety
///
/// When `length > 0`, non-null `buf` must point to `length` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_TOLOWER` C-ABI symbol."
)]
pub const unsafe extern "C" fn CBL_TOLOWER(buf: *mut u8, length: usize) -> i32 {
    if length == 0 {
        return 0;
    }
    if buf.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `buf` and `length > 0`.
    unsafe { core::slice::from_raw_parts_mut(buf, length) }.make_ascii_lowercase();
    0
}

/// `C$TOUPPER` alias (`C_TOUPPER`) forwarding to [`CBL_TOUPPER`].
///
/// # Arguments
///
/// * `buf` - Mutable character buffer pointer.
/// * `length` - Byte count to uppercase.
///
/// # Safety
///
/// Upholds [`CBL_TOUPPER`] pointer invariants.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `C_TOUPPER` (`C$TOUPPER`) C-ABI symbol."
)]
pub const unsafe extern "C" fn C_TOUPPER(buf: *mut u8, length: usize) -> i32 {
    // SAFETY: Same preconditions as `CBL_TOUPPER`.
    unsafe { CBL_TOUPPER(buf, length) }
}

/// `C$TOLOWER` alias (`C_TOLOWER`) forwarding to [`CBL_TOLOWER`].
///
/// # Arguments
///
/// * `buf` - Mutable character buffer pointer.
/// * `length` - Byte count to lowercase.
///
/// # Safety
///
/// Upholds [`CBL_TOLOWER`] pointer invariants.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `C_TOLOWER` (`C$TOLOWER`) C-ABI symbol."
)]
pub const unsafe extern "C" fn C_TOLOWER(buf: *mut u8, length: usize) -> i32 {
    // SAFETY: Same preconditions as `CBL_TOLOWER`.
    unsafe { CBL_TOLOWER(buf, length) }
}

/// Justifies ASCII text in `buf` (`'L'` left, `'C'` center, default/`'R'` right) (`C$JUSTIFY` / `C_JUSTIFY`).
///
/// # Arguments
///
/// * `buf` - Mutable character buffer (uses active frame's parameter 0 size if `> 0`, else NUL-terminated length).
/// * `mode_ptr` - Optional 1-byte mode pointer (`b'L'`, `b'R'`, `b'C'`), or null for `'R'`.
///
/// # Safety
///
/// Non-null `buf` must reference writable character bytes; non-null `mode_ptr` must point to 1 readable byte.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `C_JUSTIFY` (`C$JUSTIFY`) C-ABI symbol."
)]
pub unsafe extern "C" fn C_JUSTIFY(buf: *mut u8, mode_ptr: *const u8) -> i32 {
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
    if len == 0 {
        return 0;
    }
    let mode = if mode_ptr.is_null() {
        b'R'
    } else {
        // SAFETY: Validated non-null `mode_ptr`.
        (unsafe { *mode_ptr }).to_ascii_uppercase()
    };
    // SAFETY: Validated non-null `buf` and `len > 0`.
    let slice = unsafe { core::slice::from_raw_parts_mut(buf, len) };
    let first_non_space = slice.iter().position(|&b| b != b' ');
    let Some(start) = first_non_space else {
        return 0;
    };
    let end = slice
        .iter()
        .rposition(|&b| b != b' ')
        .map_or(len, |idx| idx.saturating_add(1));
    let core_bytes = slice.get(start..end).unwrap_or(&[]).to_vec();
    let pad_total = len.saturating_sub(core_bytes.len());
    let left_pad = match mode {
        b'L' => 0,
        b'C' => pad_total / 2,
        _ => pad_total,
    };
    slice.fill(b' ');
    // SAFETY: `left_pad + core_bytes.len() <= len` holds by construction (`pad_total = len - core_bytes.len()`).
    unsafe {
        core::ptr::copy_nonoverlapping(core_bytes.as_ptr(), buf.add(left_pad), core_bytes.len());
    }
    0
}

/// Reads a 4-byte native `u32` handle from `handle_ptr`.
///
/// # Arguments
///
/// * `handle_ptr` - Pointer to 4-byte `u32` handle slot.
///
/// # Safety
///
/// Non-null `handle_ptr` must reference 4 readable bytes.
#[expect(unsafe_code, reason = "Audited 4-byte file handle read helper.")]
pub(super) const unsafe fn read_u32_slot(handle_ptr: *const u8) -> Option<u32> {
    if handle_ptr.is_null() {
        return None;
    }
    // SAFETY: Validated non-null `handle_ptr` with 4-byte width (`read_unaligned` handles arbitrary byte alignment).
    Some(unsafe { core::ptr::read_unaligned(handle_ptr.cast::<u32>()) })
}

/// Writes a 4-byte native `u32` value into `slot_ptr`.
///
/// # Arguments
///
/// * `slot_ptr` - Pointer to 4-byte writable slot.
/// * `val` - `u32` value to store.
///
/// # Safety
///
/// Non-null `slot_ptr` must reference 4 writable bytes.
#[expect(unsafe_code, reason = "Audited 4-byte file handle write helper.")]
pub(super) const unsafe fn write_u32_slot(slot_ptr: *mut u8, val: u32) {
    // SAFETY: Caller validates non-null `slot_ptr`.
    let out = unsafe { core::slice::from_raw_parts_mut(slot_ptr, 4) };
    out.copy_from_slice(&val.to_ne_bytes());
}

/// Queries the active call frame's declared endianness for parameter `param_idx`.
///
/// # Arguments
///
/// * `param_idx` - Zero-based parameter index.
#[must_use]
pub(super) fn active_param_endian(param_idx: usize) -> CblIntEndian {
    let is_be = with_c_abi_state(|st| {
        st.module_stack.last().is_some_and(|f| {
            if f.param_attrs.is_empty() {
                f.param_constants.get(param_idx).copied().unwrap_or(0) != 0
            } else {
                f.param_attrs
                    .get(param_idx)
                    .is_some_and(|a| (a.flags & crate::cob_types::COB_FLAG_BINARY_SWAP) != 0)
            }
        })
    });
    if is_be {
        CblIntEndian::BigEndian
    } else {
        CblIntEndian::Native
    }
}

impl coblang_fileio::EnvLookup for CblEnvLookup {
    /// Looks up `key` against active runtime overrides before falling back to `std::env::var`.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable name.
    fn get_var(&self, key: &str) -> Option<String> {
        with_global_runtime(|rt| rt.lookup_env(key))
    }
}

/// Maps `raw_path` through `DD_<name>` / `$VAR` / `COB_FILE_PATH` filename mapping (`COB_FILE_MAPPING`).
///
/// # Arguments
///
/// * `raw_path` - Trimmed COBOL path string.
#[must_use]
pub(super) fn map_cbl_filename(raw_path: &str) -> std::path::PathBuf {
    let allow_map = !coblang_fileio::env_flag_disabled(&CblEnvLookup, "COB_FILE_MAPPING");
    coblang_fileio::map_cobol_filename(
        raw_path,
        coblang_fileio::AssignPrefixPolicy::PreserveFull,
        allow_map,
        &CblEnvLookup,
    )
    .0
}

/// Emits a `libcob: [<file>:<line>: ]warning: <msg>` line to `stderr`.
///
/// # Arguments
///
/// * `msg` - Warning text following `warning: `.
pub(super) fn emit_cbl_file_warning(msg: &str) {
    let prefix = crate::cob_lifecycle_abi::current_runtime_file_line()
        .map_or_else(String::new, |loc| format!("{loc}: "));
    let _ignored = writeln!(
        crate::cob_lifecycle_abi::HostStderrWriter,
        "libcob: {prefix}warning: {msg}"
    );
    let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
}

/// Reads a small integer mode/lock/device parameter (`1`/`2`/`4`/`8` binary or ASCII numeric literal).
///
/// # Arguments
///
/// * `ptr` - Non-null parameter byte pointer.
/// * `param_idx` - Zero-based parameter index in the active call frame.
///
/// # Safety
///
/// `ptr` must reference readable bytes matching the active parameter width (or at least 1 byte when invoked from C).
#[must_use]
#[expect(
    unsafe_code,
    reason = "Audited CBL_OPEN_FILE / CBL_CREATE_FILE mode/lock/dev reader."
)]
pub(super) unsafe fn read_cbl_small_param(ptr: *const u8, param_idx: usize) -> i32 {
    let width = active_param_len(param_idx);
    if width == 0 {
        // SAFETY: C caller supplies a 1-byte mode/lock/dev value.
        let b = unsafe { *ptr };
        return if b.is_ascii_digit() {
            i32::from(b - b'0')
        } else {
            i32::from(b)
        };
    }
    // SAFETY: COBOL caller supplies `width` addressable bytes at `ptr`.
    let raw = unsafe { core::slice::from_raw_parts(ptr, width) };
    if raw.iter().all(|b| b.is_ascii_digit() || *b == b' ')
        && let Ok(parsed) = String::from_utf8_lossy(raw).trim().parse::<i32>()
    {
        return parsed;
    }
    let be = active_param_endian(param_idx) == CblIntEndian::BigEndian;
    // SAFETY: Validated `width` readable bytes at `ptr`.
    unsafe { read_signed_int_sized(ptr, width, be) }
}

/// Reads a 64-bit file offset or 32-bit count from `ptr` depending on `width` and `endian`.
///
/// # Arguments
///
/// * `ptr` - Pointer to integer storage.
/// * `width` - Byte width (`1`, `2`, `4`, or `8`).
/// * `endian` - Active [`CblIntEndian`] (`Native` vs `BigEndian`).
///
/// # Safety
///
/// Non-null `ptr` must reference `width` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited `COMP-5`/`COMP-X` offset/count integer reader."
)]
pub(super) unsafe fn read_cbl_u64(
    ptr: *const u8,
    width: usize,
    endian: CblIntEndian,
) -> Option<u64> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `width` readable bytes at `ptr`.
    let s = unsafe { core::slice::from_raw_parts(ptr, width) };
    match (s, endian) {
        (&[b0], _) => Some(u64::from(b0)),
        (&[b0, b1], CblIntEndian::BigEndian) => Some(u64::from(u16::from_be_bytes([b0, b1]))),
        (&[b0, b1], CblIntEndian::Native) => Some(u64::from(u16::from_ne_bytes([b0, b1]))),
        (&[b0, b1, b2, b3], CblIntEndian::BigEndian) => {
            Some(u64::from(u32::from_be_bytes([b0, b1, b2, b3])))
        }
        (&[b0, b1, b2, b3], CblIntEndian::Native) => {
            Some(u64::from(u32::from_ne_bytes([b0, b1, b2, b3])))
        }
        (&[b0, b1, b2, b3, b4, b5, b6, b7], CblIntEndian::BigEndian) => {
            Some(u64::from_be_bytes([b0, b1, b2, b3, b4, b5, b6, b7]))
        }
        (&[b0, b1, b2, b3, b4, b5, b6, b7], CblIntEndian::Native) => {
            Some(u64::from_ne_bytes([b0, b1, b2, b3, b4, b5, b6, b7]))
        }
        _ => None,
    }
}

/// Opens an existing byte-stream file (`CBL_OPEN_FILE`), writing a 4-byte handle into `file_handle`.
///
/// `access_mode`: `1` = input, `2` = output, `3` = read/write.
///
/// # Arguments
///
/// * `file_name` - Path byte pointer.
/// * `access_mode` - Pointer to 1-byte access mode (`1`, `2`, `3`).
/// * `deny_mode` - Unused lock-sharing mode pointer (nullable).
/// * `device` - Unused device byte pointer (nullable).
/// * `file_handle` - Out-pointer receiving 4-byte handle ID.
///
/// # Safety
///
/// Non-null pointers must reference readable/writable storage of their respective field widths.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_OPEN_FILE` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_OPEN_FILE(
    file_name: *const u8,
    access_mode: *const u8,
    deny_mode: *const u8,
    device: *const u8,
    file_handle: *mut u8,
) -> i32 {
    if access_mode.is_null() || file_handle.is_null() {
        return -1;
    }
    if !deny_mode.is_null() {
        // SAFETY: Validated non-null `deny_mode`.
        let lock_v = unsafe { read_cbl_small_param(deny_mode, 2) };
        if lock_v != 0 {
            emit_cbl_file_warning(&format!(
                "call to CBL_OPEN_FILE with wrong file_lock: {lock_v}"
            ));
        }
    }
    if !device.is_null() {
        // SAFETY: Validated non-null `device`.
        let dev_v = unsafe { read_cbl_small_param(device, 3) };
        if dev_v != 0 {
            emit_cbl_file_warning(&format!(
                "call to CBL_OPEN_FILE with wrong file_dev: {dev_v}"
            ));
        }
    }
    // SAFETY: Validated non-null `access_mode`.
    let mode = unsafe { read_cbl_small_param(access_mode, 1) };
    if !matches!(mode, 1..=3) {
        emit_cbl_file_warning(&format!(
            "call to CBL_OPEN_FILE with wrong access mode: {mode}"
        ));
        return -1;
    }
    let hint = active_param_len(0);
    // SAFETY: Validated non-null pointers above.
    let Some(path_str) = (unsafe { extract_trimmed_text(file_name, hint) }) else {
        return 35;
    };
    let entry = if let Some(reads_zero_bytes) = virtual_char_device_reads_zero(&path_str) {
        OpenByteStreamFile::VirtualDevice { reads_zero_bytes }
    } else if crate::wasm_host_abi::is_memory_vfs_mode_active() {
        crate::rt_pal::ensure_wasi_pal_initialized();
        let mapped_path = map_cbl_filename(&path_str);
        if !crate::rt_pal::rt_fs_is_file(&mapped_path) {
            return if hint > 0 {
                i32::from(u16::from_ne_bytes([b'9', 13]))
            } else {
                35
            };
        }
        OpenByteStreamFile::VfsFile {
            path: mapped_path,
            writable: mode != 1,
        }
    } else {
        let mapped_path = map_cbl_filename(&path_str);
        let mut opts = OpenOptions::new();
        match mode {
            1 => {
                opts.read(true);
            }
            2 => {
                opts.write(true);
            }
            _ => {
                opts.read(true).write(true);
            }
        }
        let file = match opts.open(&mapped_path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && hint > 0 => {
                return i32::from(u16::from_ne_bytes([b'9', 13]));
            }
            Err(_) => return 35,
        };
        OpenByteStreamFile::OsFile(file)
    };
    let handle_id = with_c_abi_state(|st| {
        let id = st.next_file_handle;
        st.next_file_handle = st.next_file_handle.wrapping_add(1).max(1);
        st.byte_files.insert(id, entry);
        id
    });
    // SAFETY: Validated non-null `file_handle`.
    unsafe {
        write_u32_slot(file_handle, handle_id);
    }
    0
}

/// Creates/truncates a byte-stream file for read/write (`CBL_CREATE_FILE`).
///
/// # Arguments
///
/// * `file_name` - Path byte pointer.
/// * `access_mode` - Optional 1-byte access mode pointer.
/// * `deny_mode` - Unused lock-sharing mode pointer.
/// * `device` - Unused device byte pointer.
/// * `file_handle` - Out-pointer receiving 4-byte handle ID.
///
/// # Safety
///
/// Non-null pointers must reference readable/writable storage of their respective field widths.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_CREATE_FILE` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_CREATE_FILE(
    file_name: *const u8,
    access_mode: *const u8,
    deny_mode: *const u8,
    device: *const u8,
    file_handle: *mut u8,
) -> i32 {
    if file_handle.is_null() {
        return -1;
    }
    if !deny_mode.is_null() {
        // SAFETY: Validated non-null `deny_mode`.
        let lock_v = unsafe { read_cbl_small_param(deny_mode, 2) };
        if lock_v != 0 {
            emit_cbl_file_warning(&format!(
                "call to CBL_CREATE_FILE with wrong file_lock: {lock_v}"
            ));
        }
    }
    if !device.is_null() {
        // SAFETY: Validated non-null `device`.
        let dev_v = unsafe { read_cbl_small_param(device, 3) };
        if dev_v != 0 {
            emit_cbl_file_warning(&format!(
                "call to CBL_CREATE_FILE with wrong file_dev: {dev_v}"
            ));
        }
    }
    if !access_mode.is_null() {
        // SAFETY: Validated non-null `access_mode`.
        let mode_v = unsafe { read_cbl_small_param(access_mode, 1) };
        if !matches!(mode_v, 1..=3) {
            emit_cbl_file_warning(&format!(
                "call to CBL_OPEN_FILE with wrong access mode: {mode_v}"
            ));
            return -1;
        }
    }
    let hint = active_param_len(0);
    // SAFETY: Validated via `extract_trimmed_text`.
    let Some(path_str) = (unsafe { extract_trimmed_text(file_name, hint) }) else {
        return 30;
    };
    let mapped_path = map_cbl_filename(&path_str);
    let open_res = if crate::wasm_host_abi::is_memory_vfs_mode_active() {
        crate::rt_pal::ensure_wasi_pal_initialized();
        crate::rt_pal::rt_fs_write(&mapped_path, b"").map(|()| OpenByteStreamFile::VfsFile {
            path: mapped_path,
            writable: true,
        })
    } else {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&mapped_path)
            .map(OpenByteStreamFile::OsFile)
    };
    let entry = match open_res {
        Ok(opened) => opened,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && hint > 0 => return 35,
        Err(_) => return 30,
    };
    let handle_id = with_c_abi_state(|st| {
        let id = st.next_file_handle;
        st.next_file_handle = st.next_file_handle.wrapping_add(1).max(1);
        st.byte_files.insert(id, entry);
        id
    });
    // SAFETY: Validated non-null `file_handle`.
    unsafe {
        write_u32_slot(file_handle, handle_id);
    }
    0
}

/// Reads bytes at `file_offset` from `file_handle` into `buffer` (`CBL_READ_FILE`).
///
/// When `*flags == 128`, stores the 64-bit file size into `file_offset` (`8` bytes) without reading `buffer`.
///
/// # Arguments
///
/// * `file_handle` - Pointer to 4-byte handle ID.
/// * `file_offset` - Pointer to 8-byte (or active param width) byte offset.
/// * `byte_count` - Pointer to 4-byte requested byte count.
/// * `flags` - Optional 1-byte flags pointer (`128` queries file size).
/// * `buffer` - Destination byte buffer.
///
/// # Safety
///
/// Non-null pointers must reference valid readable/writable buffers of the specified byte counts.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_READ_FILE` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_READ_FILE(
    file_handle: *const u8,
    file_offset: *const u8,
    byte_count: *mut u8,
    flags: *const u8,
    buffer: *mut u8,
) -> i32 {
    // SAFETY: Validated via `read_u32_slot`.
    let Some(hid) = (unsafe { read_u32_slot(file_handle) }) else {
        return -1;
    };
    let flag_val = if flags.is_null() {
        0_u8
    } else {
        // SAFETY: Validated non-null `flags`.
        let raw_f = unsafe { *flags };
        if raw_f == b'0' { 0_u8 } else { raw_f }
    };
    if flag_val == 128 {
        if file_offset.is_null() {
            return -1;
        }
        let size_opt = with_c_abi_state(|st| {
            st.byte_files.get(&hid).and_then(|entry| match entry {
                OpenByteStreamFile::OsFile(file) => file.metadata().ok().map(|m| m.len()),
                OpenByteStreamFile::VfsFile { path, .. } => crate::rt_pal::rt_fs_file_len(path),
                OpenByteStreamFile::VirtualDevice { .. } => Some(0),
            })
        });
        let Some(fsize) = size_opt else {
            return -1;
        };
        // SAFETY: In `flags == 128` mode, `file_offset` points to an 8-byte writable size buffer.
        let out = unsafe { core::slice::from_raw_parts_mut(file_offset.cast_mut(), 8) };
        if active_param_endian(1) == CblIntEndian::BigEndian {
            out.copy_from_slice(&fsize.to_be_bytes());
        } else {
            out.copy_from_slice(&fsize.to_ne_bytes());
        }
        return 0;
    }
    let off_w = active_param_len(1);
    let cnt_w = active_param_len(2);
    let off_e = active_param_endian(1);
    let cnt_e = active_param_endian(2);
    // SAFETY: Validated via `read_cbl_u64`.
    let Some(offset) =
        (unsafe { read_cbl_u64(file_offset, if off_w > 0 { off_w } else { 8 }, off_e) })
    else {
        return -1;
    };
    // SAFETY: Validated via `read_cbl_u64`.
    let Some(req_u64) = (unsafe {
        read_cbl_u64(
            byte_count.cast_const(),
            if cnt_w > 0 { cnt_w } else { 4 },
            cnt_e,
        )
    }) else {
        return -1;
    };
    let req_len = usize::try_from(req_u64).unwrap_or(0);
    if req_len == 0 {
        return 0;
    }
    if buffer.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `buffer` and `req_len > 0`.
    let dst = unsafe { core::slice::from_raw_parts_mut(buffer, req_len) };
    with_c_abi_state(|st| {
        let Some(entry) = st.byte_files.get_mut(&hid) else {
            return -1;
        };
        match entry {
            OpenByteStreamFile::OsFile(file) => {
                if file.seek(SeekFrom::Start(offset)).is_err() {
                    return 30;
                }
                match file.read(dst) {
                    Ok(0) => 10,
                    Ok(_) => 0,
                    Err(_) => 30,
                }
            }
            OpenByteStreamFile::VfsFile { path, .. } => {
                use coblang_fileio::VirtualFsBackend as _;
                match coblang_fileio::global_memory_vfs().read_at(path, offset, dst) {
                    Ok(0) => 10,
                    Ok(_) => 0,
                    Err(_) => 30,
                }
            }
            OpenByteStreamFile::VirtualDevice { reads_zero_bytes } => {
                if *reads_zero_bytes {
                    dst.fill(0);
                    0
                } else {
                    10
                }
            }
        }
    })
}

/// Writes `byte_count` bytes from `buffer` at `file_offset` into `file_handle` (`CBL_WRITE_FILE`).
///
/// # Arguments
///
/// * `file_handle` - Pointer to 4-byte handle ID.
/// * `file_offset` - Pointer to 8-byte (or active param width) byte offset.
/// * `byte_count` - Pointer to 4-byte byte count (`0` truncates file at `file_offset`).
/// * `flags` - Optional 1-byte flags (`128` appends at EOF).
/// * `buffer` - Source byte buffer.
///
/// # Safety
///
/// Non-null pointers must reference valid readable buffers of the specified byte counts.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_WRITE_FILE` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_WRITE_FILE(
    file_handle: *const u8,
    file_offset: *const u8,
    byte_count: *const u8,
    flags: *const u8,
    buffer: *const u8,
) -> i32 {
    // SAFETY: Validated via `read_u32_slot`.
    let Some(hid) = (unsafe { read_u32_slot(file_handle) }) else {
        return -1;
    };
    let off_w = active_param_len(1);
    let cnt_w = active_param_len(2);
    let off_e = active_param_endian(1);
    let cnt_e = active_param_endian(2);
    // SAFETY: Validated via `read_cbl_u64`.
    let Some(offset) =
        (unsafe { read_cbl_u64(file_offset, if off_w > 0 { off_w } else { 8 }, off_e) })
    else {
        return -1;
    };
    // SAFETY: Validated via `read_cbl_u64`.
    let Some(cnt_u64) =
        (unsafe { read_cbl_u64(byte_count, if cnt_w > 0 { cnt_w } else { 4 }, cnt_e) })
    else {
        return -1;
    };
    let flag_val = if flags.is_null() {
        0_u8
    } else {
        // SAFETY: Validated non-null `flags`.
        let raw_f = unsafe { *flags };
        if raw_f == b'0' { 0_u8 } else { raw_f }
    };
    let write_len = usize::try_from(cnt_u64).unwrap_or(0);
    if write_len > 0 && buffer.is_null() {
        return -1;
    }
    let src: &[u8] = if write_len == 0 {
        &[]
    } else {
        // SAFETY: Validated `write_len > 0` and non-null `buffer`.
        unsafe { core::slice::from_raw_parts(buffer, write_len) }
    };
    with_c_abi_state(|st| {
        let Some(entry) = st.byte_files.get_mut(&hid) else {
            return -1;
        };
        match entry {
            OpenByteStreamFile::OsFile(file) => {
                let target_pos = if flag_val == 128 {
                    SeekFrom::End(0)
                } else {
                    SeekFrom::Start(offset)
                };
                if file.seek(target_pos).is_err() {
                    return 30;
                }
                if write_len == 0 {
                    return if file.set_len(offset).is_ok() { 0 } else { 30 };
                }
                if file.write_all(src).and_then(|()| file.flush()).is_ok() {
                    0
                } else {
                    30
                }
            }
            OpenByteStreamFile::VfsFile { path, writable } => {
                use coblang_fileio::VirtualFsBackend as _;
                if !*writable {
                    return 30;
                }
                let vfs = coblang_fileio::global_memory_vfs();
                if write_len == 0 {
                    return if vfs.truncate_file(path, offset).is_ok() {
                        0
                    } else {
                        30
                    };
                }
                let res = if flag_val == 128 {
                    vfs.append_bytes(path, src).map(|_| ())
                } else {
                    vfs.write_at(path, offset, src)
                };
                if res.is_ok() { 0 } else { 30 }
            }
            OpenByteStreamFile::VirtualDevice { .. } => 0,
        }
    })
}

/// Closes an open byte-stream handle (`CBL_CLOSE_FILE`).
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
    reason = "Exported clean-room `CBL_CLOSE_FILE` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_CLOSE_FILE(file_handle: *const u8) -> i32 {
    // SAFETY: Validated via `read_u32_slot`.
    let Some(hid) = (unsafe { read_u32_slot(file_handle) }) else {
        return -1;
    };
    with_c_abi_state(|st| {
        if st.byte_files.remove(&hid).is_some() {
            0
        } else {
            -1
        }
    })
}
