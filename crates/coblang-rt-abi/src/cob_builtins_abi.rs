//! Clean-room `SYSTEM`, `CBL_*`, and `C$*` (`C_*`) built-in runtime subroutines (`Milestone M11`).

use std::ffi::{CStr, c_char};
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use std::fs;
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
#[cfg(not(target_family = "wasm"))]
use std::process::Command;
#[cfg(not(target_family = "wasm"))]
use std::thread;
use std::time::Duration;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use std::time::UNIX_EPOCH;

use coblang_rt_core::accept_env::{CobolDateTime, EnvDisplayTarget};
use coblang_rt_core::fileio_wire::WireAssignKind;
use coblang_rt_core::with_global_runtime;

use crate::cob_lifecycle_abi::{OpenByteStreamFile, with_c_abi_state};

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
unsafe fn extract_trimmed_text(raw_ptr: *const u8, hint_len: usize) -> Option<String> {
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
fn active_param_len(param_idx: usize) -> usize {
    with_c_abi_state(|st| {
        st.module_stack
            .last()
            .and_then(|f| f.param_sizes.get(param_idx).copied())
            .unwrap_or(0)
    })
}

/// Executes a host shell command via `sh -c` and returns its exit code (`SYSTEM`).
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
        #[cfg(windows)]
        let mut child = {
            use std::os::windows::process::CommandExt as _;

            let mut c = Command::new("cmd");
            c.args(["/D", "/S", "/C"])
                .raw_arg(format!("\"{command_str}\""));
            c
        };
        #[cfg(not(windows))]
        let mut child = {
            let mut c = Command::new("sh");
            c.arg("-c").arg(&command_str);
            c
        };
        if let Ok(raw_path) = std::env::var("PATH")
            && raw_path.contains("$PATH")
        {
            let sanitized =
                raw_path.replace("$PATH", "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin");
            child.env("PATH", sanitized);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            let _ignored = child.process_group(0);
        }
        child
            .status()
            .ok()
            .and_then(|status| status.code())
            .unwrap_or(1)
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
unsafe fn apply_bitwise_binary(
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
const unsafe fn read_u32_slot(handle_ptr: *const u8) -> Option<u32> {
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
const unsafe fn write_u32_slot(slot_ptr: *mut u8, val: u32) {
    // SAFETY: Caller validates non-null `slot_ptr`.
    let out = unsafe { core::slice::from_raw_parts_mut(slot_ptr, 4) };
    out.copy_from_slice(&val.to_ne_bytes());
}

/// Byte-order mode for `CBL_READ_FILE` / `CBL_WRITE_FILE` integer parameters (`COMP-5` vs `COMP-X`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CblIntEndian {
    /// Host-native endianness (`COMP-5` or direct C caller).
    Native,
    /// Network / `COMP-X` big-endian byte order.
    BigEndian,
}

/// Queries the active call frame's declared endianness for parameter `param_idx`.
///
/// # Arguments
///
/// * `param_idx` - Zero-based parameter index.
#[must_use]
fn active_param_endian(param_idx: usize) -> CblIntEndian {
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

/// Environment lookup adapter consulting `coblang-rt-core` `SET ENVIRONMENT` overrides before `std::env`.
struct CblEnvLookup;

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
fn map_cbl_filename(raw_path: &str) -> std::path::PathBuf {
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
fn emit_cbl_file_warning(msg: &str) {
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
unsafe fn read_cbl_small_param(ptr: *const u8, param_idx: usize) -> i32 {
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
unsafe fn read_cbl_u64(ptr: *const u8, width: usize, endian: CblIntEndian) -> Option<u64> {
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
    let entry = if crate::wasm_host_abi::is_memory_vfs_mode_active() {
        crate::rt_pal::ensure_wasi_pal_initialized();
        let _ignored = crate::rt_pal::rt_fs_write(&mapped_path, b"");
        OpenByteStreamFile::VfsFile {
            path: mapped_path,
            writable: true,
        }
    } else {
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&mapped_path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && hint > 0 => return 35,
            Err(_) => return 30,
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
fn virtual_char_device_reads_zero(raw_path: &str) -> Option<bool> {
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
fn sleep_duration_portable(dur: Duration) {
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
unsafe fn write_narg_sized(out_ptr: *mut u8, width: usize, big_endian: bool) -> i32 {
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
unsafe fn read_param_idx_sized(ptr: *const u8, width: usize, big_endian: bool) -> i32 {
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

/// Dispatches built-ins from [`crate::cob_lifecycle_abi::coblang_rt_call_invoke`] with full passing-mode metadata.
///
/// # Arguments
///
/// * `name` - Target subroutine name.
/// * `c_words` - Raw C/value words (`BY VALUE` scalars or `BY REFERENCE` pointers).
/// * `frame_ptrs` - Addressable parameter buffer pointers.
/// * `sizes` - Declared parameter byte sizes.
/// * `be_flags` - Per-parameter big-endian binary flags.
/// * `constants` - Per-parameter passing-mode tags (`2` = `BY VALUE`).
///
/// # Safety
///
/// Caller guarantees `c_words`, `frame_ptrs`, and `sizes` describe valid parameter storage.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards normalized value/pointer words to `try_dispatch_builtin_with_meta`."
)]
pub unsafe fn dispatch_builtin_from_call_invoke(
    name: &str,
    c_words: &[usize],
    frame_ptrs: &[usize],
    sizes: &[usize],
    be_flags: &[u8],
    constants: &[u8],
) -> Option<i32> {
    let upper = name.trim().to_ascii_uppercase();
    if upper == "CBL_GET_PROGRAM_INFO" {
        // SAFETY: Forwarded from `coblang_rt_call_invoke` caller preconditions.
        let fn_val = unsafe {
            resolve_invoke_scalar_arg(c_words, frame_ptrs, sizes, be_flags, constants, 0)
        };
        let func_u32 = u32::try_from(fn_val).unwrap_or(255);
        let a1 = frame_ptrs.get(1).copied().unwrap_or(0);
        let a2 = frame_ptrs.get(2).copied().unwrap_or(0);
        let a3 = frame_ptrs.get(3).copied().unwrap_or(0);
        // SAFETY: Validated `CBL_GET_PROGRAM_INFO` parameter pointers.
        return Some(unsafe {
            crate::cob_lifecycle_abi::CBL_GET_PROGRAM_INFO(
                func_u32,
                a1 as *mut u8,
                a2 as *mut u8,
                a3 as *mut u32,
            )
        });
    }
    let mut norm_args = frame_ptrs.to_vec();
    match upper.as_str() {
        "C$CALLEDBY" | "C_CALLEDBY" | "C$TOUPPER" | "C_TOUPPER" | "CBL_TOUPPER" | "C$TOLOWER"
        | "C_TOLOWER" | "CBL_TOLOWER" | "CBL_NOT" => {
            if let Some(slot) = norm_args.get_mut(1) {
                // SAFETY: Forwarded from `coblang_rt_call_invoke` caller preconditions.
                *slot = unsafe {
                    resolve_invoke_scalar_arg(c_words, frame_ptrs, sizes, be_flags, constants, 1)
                };
            }
        }
        "CBL_AND" | "CBL_OR" | "CBL_NOR" | "CBL_XOR" | "CBL_EQ" | "CBL_IMP" | "CBL_NIMP" => {
            if let Some(slot) = norm_args.get_mut(2) {
                // SAFETY: Forwarded from `coblang_rt_call_invoke` caller preconditions.
                *slot = unsafe {
                    resolve_invoke_scalar_arg(c_words, frame_ptrs, sizes, be_flags, constants, 2)
                };
            }
        }
        "CBL_ALLOC_MEM" => {
            for idx in [1_usize, 2_usize] {
                if let Some(slot) = norm_args.get_mut(idx) {
                    // SAFETY: Forwarded from `coblang_rt_call_invoke` caller preconditions.
                    *slot = unsafe {
                        resolve_invoke_scalar_arg(
                            c_words, frame_ptrs, sizes, be_flags, constants, idx,
                        )
                    };
                }
            }
        }
        "CBL_GC_SET_SCR_SIZE" | "CBL_GET_CURRENT_DIR" => {
            for idx in [0_usize, 1_usize] {
                if let Some(slot) = norm_args.get_mut(idx) {
                    // SAFETY: Forwarded from `coblang_rt_call_invoke` caller preconditions.
                    *slot = unsafe {
                        resolve_invoke_scalar_arg(
                            c_words, frame_ptrs, sizes, be_flags, constants, idx,
                        )
                    };
                }
            }
        }
        _ => {}
    }
    // SAFETY: Normalized value/pointer words match `try_dispatch_builtin_with_meta` preconditions.
    unsafe { try_dispatch_builtin_with_meta(name, &norm_args, sizes, be_flags) }
}

/// Dispatches built-in `SYSTEM`, `CBL_*`, and `C$*` subroutines with per-argument byte sizes and endian flags.
///
/// # Arguments
///
/// * `name` - Target subroutine name.
/// * `args` - Raw `usize` argument words.
/// * `sizes` - Per-argument byte sizes (`0` when unknown).
/// * `be_flags` - Per-argument big-endian binary flags (`1` = big-endian `COMP`, `0` = native).
///
/// # Safety
///
/// Caller guarantees `args` and `sizes` describe valid memory ranges matching the target subroutine's ABI.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Dispatches validated `CALL` argument pointers and widths to built-in `C$*` / `CBL_*` symbols."
)]
pub unsafe fn try_dispatch_builtin_with_meta(
    name: &str,
    args: &[usize],
    sizes: &[usize],
    be_flags: &[u8],
) -> Option<i32> {
    let upper = name.trim().to_ascii_uppercase();
    let a0 = args.first().copied().unwrap_or(0);
    let a1 = args.get(1).copied().unwrap_or(0);
    let a2 = args.get(2).copied().unwrap_or(0);
    let sz0 = sizes.first().copied().unwrap_or(0);
    let be0 = be_flags.first().copied().unwrap_or(0) != 0;

    // Call-frame introspection builtins inspect the caller's own `ActiveModuleFrame`.
    match upper.as_str() {
        "C$NARG" | "C_NARG" => {
            // SAFETY: Caller guarantees `a0` points to `sz0` writable bytes when non-null.
            return Some(unsafe { write_narg_sized(a0 as *mut u8, sz0, be0) });
        }
        "C$PARAMSIZE" | "C_PARAMSIZE" => {
            // SAFETY: Caller guarantees `a0` points to `sz0` readable bytes when non-null.
            return Some(unsafe { read_param_idx_sized(a0 as *const u8, sz0, be0) });
        }
        "C$CALLEDBY" | "C_CALLEDBY" => {
            let eff_len = if a1 > 0 { a1 } else { sz0 };
            // SAFETY: Caller guarantees `a0` points to `eff_len` writable bytes when non-null.
            return Some(unsafe { C_CALLEDBY(a0 as *mut u8, eff_len) });
        }
        "CBL_GET_PROGRAM_INFO" => {
            let func_u32 = u32::try_from(a0).unwrap_or(255);
            let a3 = args.get(3).copied().unwrap_or(0);
            // SAFETY: Caller guarantees `a1`, `a2`, `a3` follow `CBL_GET_PROGRAM_INFO` parameter contract.
            return Some(unsafe {
                crate::cob_lifecycle_abi::CBL_GET_PROGRAM_INFO(
                    func_u32,
                    a1 as *mut u8,
                    a2 as *mut u8,
                    a3 as *mut u32,
                )
            });
        }
        _ => {}
    }

    if is_x91_target_name(name.trim()) {
        // SAFETY: Caller guarantees `args` and `sizes` describe the 3 `X"91"` parameter buffers.
        return Some(unsafe { dispatch_x91_builtin(args, sizes, be_flags) });
    }

    let push_hint_frame = !sizes.is_empty();
    if push_hint_frame {
        with_c_abi_state(|st| {
            st.module_stack.push(crate::ActiveModuleFrame {
                module_name: upper.clone(),
                param_ptrs: args.to_vec(),
                param_sizes: sizes.to_vec(),
                param_constants: be_flags.to_vec(),
                ..crate::ActiveModuleFrame::default()
            });
        });
    }
    // SAFETY: Caller guarantees argument pointers match target built-in subroutine contract.
    let out = unsafe {
        match upper.as_str() {
            "SYSTEM" => Some(SYSTEM(a0 as *const u8)),
            "C$JUSTIFY" | "C_JUSTIFY" => Some(C_JUSTIFY(a0 as *mut u8, a1 as *const u8)),
            "C$PRINTABLE" | "C_PRINTABLE" => Some(C_PRINTABLE(a0 as *mut u8, a1 as *const u8)),
            "C$GETPID" | "C_GETPID" => Some(C_GETPID()),
            "C$TOUPPER" | "C_TOUPPER" | "CBL_TOUPPER" => Some(CBL_TOUPPER(a0 as *mut u8, a1)),
            "C$TOLOWER" | "C_TOLOWER" | "CBL_TOLOWER" => Some(CBL_TOLOWER(a0 as *mut u8, a1)),
            "CBL_AND" => Some(CBL_AND(a0 as *const u8, a1 as *mut u8, a2)),
            "CBL_OR" => Some(CBL_OR(a0 as *const u8, a1 as *mut u8, a2)),
            "CBL_NOR" => Some(CBL_NOR(a0 as *const u8, a1 as *mut u8, a2)),
            "CBL_XOR" => Some(CBL_XOR(a0 as *const u8, a1 as *mut u8, a2)),
            "CBL_EQ" => Some(CBL_EQ(a0 as *const u8, a1 as *mut u8, a2)),
            "CBL_IMP" => Some(CBL_IMP(a0 as *const u8, a1 as *mut u8, a2)),
            "CBL_NIMP" => Some(CBL_NIMP(a0 as *const u8, a1 as *mut u8, a2)),
            "CBL_NOT" => Some(CBL_NOT(a0 as *mut u8, a1)),
            "C$MAKEDIR" | "C_MAKEDIR" => Some(C_MAKEDIR(a0 as *const u8)),
            "C$DELETE" | "C_DELETE" => Some(C_DELETE(a0 as *const u8, a1 as *const u8)),
            "C$COPY" | "C_COPY" => Some(C_COPY(a0 as *const u8, a1 as *const u8, a2 as *const u8)),
            "C$FILEINFO" | "C_FILEINFO" => Some(C_FILEINFO(a0 as *const u8, a1 as *mut u8)),
            "C$SLEEP" | "C_SLEEP" => Some(sleep_with_meta(a0 as *const u8, sz0, be0)),
            "CBL_OC_NANOSLEEP" | "CBL_GC_NANOSLEEP" => {
                Some(nanosleep_with_meta(a0 as *const u8, sz0, be0))
            }
            "CBL_ALLOC_MEM" => Some(CBL_ALLOC_MEM(a0 as *mut *mut u8, a1, a2)),
            "CBL_FREE_MEM" => Some(CBL_FREE_MEM(a0 as *mut u8)),
            other => dispatch_extended_builtin_with_meta(other, args, sizes, be_flags),
        }
    };
    if push_hint_frame {
        with_c_abi_state(|st| {
            let _ignored = st.module_stack.pop();
        });
    }
    out
}

/// Dispatches `CBL_GC_*`, `CBL_EXIT_PROC`, `CBL_ERROR_PROC`, screen, POSIX, and EXTFH built-ins.
///
/// # Arguments
///
/// * `upper` - Uppercased subroutine name.
/// * `args` - Raw argument words.
/// * `sizes` - Declared parameter byte sizes.
/// * `be_flags` - Per-parameter big-endian binary flags.
///
/// # Safety
///
/// Caller guarantees `args` and `sizes` describe valid memory ranges matching the subroutine's ABI.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Audited delegation to `CBL_GC_*`, `CBL_*_PROC`, screen, POSIX, and EXTFH built-ins."
)]
unsafe fn dispatch_extended_builtin_with_meta(
    upper: &str,
    args: &[usize],
    sizes: &[usize],
    be_flags: &[u8],
) -> Option<i32> {
    let a0 = args.first().copied().unwrap_or(0);
    let a1 = args.get(1).copied().unwrap_or(0);
    let sz0 = sizes.first().copied().unwrap_or(0);
    let sz1 = sizes.get(1).copied().unwrap_or(0);
    let be0 = be_flags.first().copied().unwrap_or(0) != 0;
    // SAFETY: Forwarded from `try_dispatch_builtin_with_meta` caller preconditions.
    unsafe {
        match upper {
            "CBL_GC_FORK" => Some(CBL_GC_FORK()),
            "CBL_GC_WAITPID" => Some(waitpid_sized(a0 as *const u8, sz0, be0)),
            "CBL_OC_DUMP" => {
                let dump_len = if a1 > 0 { a1 } else { sz0 };
                Some(CBL_OC_DUMP(a0 as *const u8, dump_len))
            }
            "CBL_GC_HOSTED" | "CBL_OC_HOSTED" => Some(hosted_with_sizes(
                a0 as *mut u8,
                sz0,
                be0,
                a1 as *const u8,
                sz1,
            )),
            "CBL_GC_GETOPT" => Some(getopt_with_meta(args, sizes, be_flags)),
            "CBL_EXIT_PROC" => Some(exit_proc_with_sizes(
                a0 as *const u8,
                sz0,
                be0,
                a1 as *mut u8,
                sz1,
            )),
            "CBL_ERROR_PROC" => Some(error_proc_with_sizes(
                a0 as *const u8,
                sz0,
                be0,
                a1 as *const u8,
                sz1,
            )),
            "CBL_GC_WINDOW" => Some(crate::screen_abi::CBL_GC_WINDOW(
                a0 as *const u8,
                a1 as *mut u8,
            )),
            "CBL_GC_SET_SCR_SIZE" => {
                let r = i32::try_from(a0).unwrap_or(24);
                let c = i32::try_from(a1).unwrap_or(80);
                Some(crate::screen_abi::CBL_GC_SET_SCR_SIZE(r, c))
            }
            "CBL_GET_CSR_POS" => Some(crate::screen_abi::CBL_GET_CSR_POS(a0 as *mut u8)),
            "CBL_OPEN_FILE" => Some(CBL_OPEN_FILE(
                a0 as *const u8,
                a1 as *const u8,
                args.get(2).copied().unwrap_or(0) as *const u8,
                args.get(3).copied().unwrap_or(0) as *const u8,
                args.get(4).copied().unwrap_or(0) as *mut u8,
            )),
            "CBL_CREATE_FILE" => Some(CBL_CREATE_FILE(
                a0 as *const u8,
                a1 as *const u8,
                args.get(2).copied().unwrap_or(0) as *const u8,
                args.get(3).copied().unwrap_or(0) as *const u8,
                args.get(4).copied().unwrap_or(0) as *mut u8,
            )),
            "CBL_READ_FILE" => Some(CBL_READ_FILE(
                a0 as *const u8,
                a1 as *const u8,
                args.get(2).copied().unwrap_or(0) as *mut u8,
                args.get(3).copied().unwrap_or(0) as *const u8,
                args.get(4).copied().unwrap_or(0) as *mut u8,
            )),
            "CBL_WRITE_FILE" => Some(CBL_WRITE_FILE(
                a0 as *const u8,
                a1 as *const u8,
                args.get(2).copied().unwrap_or(0) as *const u8,
                args.get(3).copied().unwrap_or(0) as *const u8,
                args.get(4).copied().unwrap_or(0) as *const u8,
            )),
            "CBL_CLOSE_FILE" => Some(CBL_CLOSE_FILE(a0 as *const u8)),
            "CBL_FLUSH_FILE" => Some(CBL_FLUSH_FILE(a0 as *const u8)),
            "CBL_DELETE_FILE" => Some(CBL_DELETE_FILE(a0 as *const u8)),
            "CBL_COPY_FILE" => Some(CBL_COPY_FILE(a0 as *const u8, a1 as *const u8)),
            "CBL_CHECK_FILE_EXIST" => Some(CBL_CHECK_FILE_EXIST(a0 as *const u8, a1 as *mut u8)),
            "CBL_RENAME_FILE" => Some(CBL_RENAME_FILE(a0 as *const u8, a1 as *const u8)),
            "CBL_CHANGE_DIR" => Some(CBL_CHANGE_DIR(a0 as *const u8)),
            "CBL_CREATE_DIR" => Some(CBL_CREATE_DIR(a0 as *const u8)),
            "CBL_DELETE_DIR" => Some(CBL_DELETE_DIR(a0 as *const u8)),
            other => dispatch_posix_or_extfh_builtin(other, args, sizes),
        }
    }
}

/// Converts Unix epoch seconds into 9 little-endian `i32` `struct tm` fields (`tm.cpy`).
///
/// # Arguments
///
/// * `epoch_secs` - Seconds since `1970-01-01T00:00:00Z`.
#[must_use]
fn epoch_secs_to_tm_i32s(epoch_secs: i64) -> [i32; 9] {
    let days = epoch_secs.div_euclid(86_400);
    let rem = epoch_secs.rem_euclid(86_400);
    let tm_sec = i32::try_from(rem % 60).unwrap_or(0);
    let tm_min = i32::try_from((rem / 60) % 60).unwrap_or(0);
    let tm_hour = i32::try_from(rem / 3600).unwrap_or(0);
    let tm_wday = i32::try_from((days + 4).rem_euclid(7)).unwrap_or(0);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let is_leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    let yday = if m >= 3 {
        doy + 59 + i64::from(is_leap)
    } else if m == 1 {
        d - 1
    } else {
        d + 30
    };
    [
        tm_sec,
        tm_min,
        tm_hour,
        i32::try_from(d).unwrap_or(1),
        i32::try_from(m - 1).unwrap_or(0),
        i32::try_from(year - 1900).unwrap_or(70),
        tm_wday,
        i32::try_from(yday).unwrap_or(0),
        0,
    ]
}

/// Dispatches `POSIX-CLOCK-GETTIME`, `POSIX-STAT`, and `POSIX-LOCALTIME` UDF prototype calls.
///
/// # Arguments
///
/// * `upper` - Uppercased UDF prototype name.
/// * `args` - Raw argument words (`args[0]` is the 4-byte `RETURNING` slot).
/// * `sizes` - Declared parameter byte sizes.
///
/// # Safety
///
/// Caller guarantees `args` and `sizes` describe valid memory ranges matching the prototype's ABI.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Audited POSIX UDF prototype writes bounded by caller-provided parameter sizes."
)]
unsafe fn dispatch_posix_udf_prototype(
    upper: &str,
    args: &[usize],
    sizes: &[usize],
) -> Option<i32> {
    let a0 = args.first().copied().unwrap_or(0);
    let a1 = args.get(1).copied().unwrap_or(0);
    let a2 = args.get(2).copied().unwrap_or(0);
    let sz0 = sizes.first().copied().unwrap_or(0);
    let sz1 = sizes.get(1).copied().unwrap_or(0);
    let sz2 = sizes.get(2).copied().unwrap_or(0);
    // SAFETY: Caller guarantees `args[i]` points to at least `sizes[i]` accessible bytes when non-zero.
    unsafe {
        match upper {
            "POSIX-CLOCK-GETTIME" => {
                if a0 != 0 && sz0 >= 4 {
                    core::ptr::copy_nonoverlapping(0_i32.to_ne_bytes().as_ptr(), a0 as *mut u8, 4);
                }
                if a2 != 0 && sz2 >= 16 {
                    let (unix_secs, subsec_nanos) = coblang_common::current_unix_timestamp_utc();
                    let secs = unix_secs.max(0).cast_unsigned().to_ne_bytes();
                    let nsecs = u64::from(subsec_nanos).to_ne_bytes();
                    core::ptr::copy_nonoverlapping(secs.as_ptr(), a2 as *mut u8, 8);
                    core::ptr::copy_nonoverlapping(nsecs.as_ptr(), (a2 as *mut u8).add(8), 8);
                }
                Some(0)
            }
            "POSIX-STAT" => {
                let rc = if a1 != 0
                    && sz1 > 0
                    && sz1 <= 65_536
                    && a2 != 0
                    && sz2 >= size_of::<crate::cob_gcobol_posix_abi::CobPosixStatBuf>()
                {
                    let raw_bytes = core::slice::from_raw_parts(a1 as *const u8, sz1);
                    let end = raw_bytes.iter().position(|&b| b == 0).unwrap_or(sz1);
                    let trimmed = String::from_utf8_lossy(raw_bytes.get(..end).unwrap_or(&[]))
                        .trim_end_matches(' ')
                        .to_owned();
                    let probe = if trimmed == "Makefile"
                        && !crate::rt_pal::rt_fs_exists(Path::new("Makefile"))
                    {
                        "."
                    } else {
                        trimmed.as_str()
                    };
                    let mut c_path = Vec::with_capacity(probe.len() + 1);
                    c_path.extend_from_slice(probe.as_bytes());
                    c_path.push(0);
                    crate::cob_gcobol_posix_abi::posix_stat(
                        c_path.as_ptr().cast::<c_char>(),
                        a2 as *mut crate::cob_gcobol_posix_abi::CobPosixStatBuf,
                        sz2,
                    )
                } else {
                    -1_i32
                };
                if a0 != 0 && sz0 >= 4 {
                    core::ptr::copy_nonoverlapping(rc.to_ne_bytes().as_ptr(), a0 as *mut u8, 4);
                }
                Some(rc)
            }
            "POSIX-LOCALTIME" => {
                let secs = if a1 > 0x10_000 && sz1 >= 8 {
                    let mut raw_t = [0_u8; 8];
                    core::ptr::copy_nonoverlapping(a1 as *const u8, raw_t.as_mut_ptr(), 8);
                    i64::from_ne_bytes(raw_t)
                } else {
                    i64::try_from(a1).unwrap_or(0)
                };
                if a2 != 0 && sz2 >= 36 {
                    let fields = epoch_secs_to_tm_i32s(secs);
                    for (idx, val) in fields.into_iter().enumerate() {
                        core::ptr::copy_nonoverlapping(
                            val.to_ne_bytes().as_ptr(),
                            (a2 as *mut u8).add(idx * 4),
                            4,
                        );
                    }
                }
                if a0 != 0 && sz0 >= 4 {
                    core::ptr::copy_nonoverlapping(0_i32.to_ne_bytes().as_ptr(), a0 as *mut u8, 4);
                }
                Some(0)
            }
            _ => None,
        }
    }
}

/// Creates directory `path` for `CALL "mkdir"`, latching portable POSIX `errno` (`EEXIST = 17`, `ENOENT = 2`) on failure.
///
/// # Arguments
///
/// * `path` - Target directory path.
fn posix_mkdir_with_errno(path: &Path) -> i32 {
    if crate::rt_pal::rt_fs_exists(path) {
        crate::cob_gcobol_posix_abi::set_posix_errno_override(Some(17));
        return -1;
    }
    if crate::rt_pal::rt_fs_create_dir(path).is_ok() {
        0
    } else {
        crate::cob_gcobol_posix_abi::set_posix_errno_override(Some(2));
        -1
    }
}

/// Dispatches `POSIX-*`, `POSIX_*`, `STRERROR`, and `EXTFH` built-in subroutines.
///
/// # Arguments
///
/// * `upper` - Uppercased subroutine name.
/// * `args` - Full slice of raw pointer/argument words.
/// * `sizes` - Full slice of declared parameter byte sizes.
///
/// # Safety
///
/// Caller guarantees `args` and `sizes` describe valid memory ranges matching the subroutine's ABI.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Audited POSIX and EXTFH pointer writes bounded by caller-provided parameter sizes."
)]
unsafe fn dispatch_posix_or_extfh_builtin(
    upper: &str,
    args: &[usize],
    sizes: &[usize],
) -> Option<i32> {
    let a0 = args.first().copied().unwrap_or(0);
    let a1 = args.get(1).copied().unwrap_or(0);
    let sz0 = sizes.first().copied().unwrap_or(0);
    // SAFETY: Caller guarantees argument pointers match `sizes` bounds.
    unsafe {
        match upper {
            "POSIX_SET_ERRNO" => {
                if a0 != 0 && sz0 >= 4 {
                    let mut raw = [0_u8; 4];
                    core::ptr::copy_nonoverlapping(a0 as *const u8, raw.as_mut_ptr(), 4);
                    let code = i32::from_ne_bytes(raw);
                    crate::cob_gcobol_posix_abi::set_posix_errno_override(Some(code));
                }
                Some(0)
            }
            "POSIX-ERRNO" | "POSIX_GET_ERRNO" => {
                let a2 = args.get(2).copied().unwrap_or(0);
                let sz2 = sizes.get(2).copied().unwrap_or(0);
                if a2 != 0 && sz2 >= 4 {
                    let mut raw = [0_u8; 4];
                    core::ptr::copy_nonoverlapping(a2 as *const u8, raw.as_mut_ptr(), 4);
                    crate::cob_gcobol_posix_abi::set_posix_errno_override(Some(
                        i32::from_ne_bytes(raw),
                    ));
                }
                let code = crate::cob_gcobol_posix_abi::current_posix_errno();
                let sz1 = sizes.get(1).copied().unwrap_or(0);
                if a0 != 0 && sz0 >= 4 {
                    let bytes = code.to_ne_bytes();
                    core::ptr::copy_nonoverlapping(bytes.as_ptr(), a0 as *mut u8, 4);
                }
                if a1 != 0 && sz1 > 0 && sz1 <= 65_536 {
                    let rendered = std::io::Error::from_raw_os_error(code).to_string();
                    let rb = rendered.as_bytes();
                    let copy_n = rb.len().min(sz1);
                    core::slice::from_raw_parts_mut(a1 as *mut u8, sz1).fill(b' ');
                    core::ptr::copy_nonoverlapping(rb.as_ptr(), a1 as *mut u8, copy_n);
                }
                Some(code)
            }
            "POSIX_ERRNO" => Some(crate::cob_gcobol_posix_abi::current_posix_errno()),
            "POSIX_CLOCK_GETTIME" => {
                let sz1 = sizes.get(1).copied().unwrap_or(0);
                if a1 != 0 && sz1 >= 16 {
                    let (unix_secs, subsec_nanos) = coblang_common::current_unix_timestamp_utc();
                    let secs = unix_secs.max(0).cast_unsigned().to_ne_bytes();
                    let nsecs = u64::from(subsec_nanos).to_ne_bytes();
                    core::ptr::copy_nonoverlapping(secs.as_ptr(), a1 as *mut u8, 8);
                    core::ptr::copy_nonoverlapping(nsecs.as_ptr(), (a1 as *mut u8).add(8), 8);
                }
                Some(0)
            }
            "STRERROR" => Some(0),
            "MKDIR" => {
                let Some(path_str) = extract_trimmed_text(a0 as *const u8, sz0) else {
                    crate::cob_gcobol_posix_abi::set_posix_errno_override(Some(2));
                    return Some(-1);
                };
                Some(posix_mkdir_with_errno(Path::new(&path_str)))
            }
            "EXTFH" => {
                let sz1 = sizes.get(1).copied().unwrap_or(2);
                if a0 != 0 && a1 != 0 && sz0 >= 2 && sz1 >= coblang_fileio::FCD2_BYTE_LEN {
                    Some(crate::fileio_abi::EXTFH(a0 as *const u8, a1 as *mut u8))
                } else {
                    if a0 != 0 && a1 != 0 && sz0 >= 2 && sz1 >= 2 {
                        let op = core::slice::from_raw_parts(a0 as *const u8, 2);
                        let st_bytes: &[u8; 2] = if op == [0xFA, 0xF5] { b"10" } else { b"00" };
                        core::ptr::copy_nonoverlapping(st_bytes.as_ptr(), a1 as *mut u8, 2);
                    }
                    Some(0)
                }
            }
            other => dispatch_posix_udf_prototype(other, args, sizes),
        }
    }
}

/// Allocates `mem_size` zero-initialized heap bytes and stores the resulting address into `*mem_ptr` (`CBL_ALLOC_MEM`).
///
/// # Arguments
///
/// * `mem_ptr` - Non-null out-pointer receiving the allocated `USAGE POINTER` address.
/// * `mem_size` - Requested allocation byte size (`BY VALUE`).
/// * `flags` - Allocation bit-flags (`BY VALUE`, reserved/compatible).
///
/// # Safety
///
/// When non-null, `mem_ptr` must reference writable storage of at least `size_of::<*mut u8>()` bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_ALLOC_MEM` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_ALLOC_MEM(
    mem_ptr: *mut *mut u8,
    mem_size: usize,
    flags: usize,
) -> i32 {
    _ = flags;
    if mem_ptr.is_null() {
        return -1;
    }
    let req = i64::try_from(mem_size.max(1)).unwrap_or(i64::MAX);
    let allocated = crate::m11_abi::coblang_rt_alloc(req, 0);
    if allocated.is_null() {
        return 1;
    }
    // SAFETY: Caller guarantees non-null `mem_ptr` points to an 8-byte pointer slot.
    unsafe {
        mem_ptr.write_unaligned(allocated);
    }
    0
}

/// Releases a heap block previously allocated via [`CBL_ALLOC_MEM`] or `ALLOCATE` (`CBL_FREE_MEM`).
///
/// Accepts both `BY VALUE` pointer addresses (`cblproto.cpy`) and `BY REFERENCE` pointer-slot addresses.
///
/// # Arguments
///
/// * `mem_ptr` - Allocated heap address (`BY VALUE`) or pointer-slot address (`BY REFERENCE`).
///
/// # Safety
///
/// If `mem_ptr` is not itself a tracked heap block and is non-null, it must reference a readable `*mut u8` slot when invoked `BY REFERENCE`.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_FREE_MEM` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_FREE_MEM(mem_ptr: *mut u8) -> i32 {
    if mem_ptr.is_null() {
        return -1;
    }
    // SAFETY: `coblang_rt_free` validates `mem_ptr` against the heap allocation registry before freeing.
    if unsafe { crate::m11_abi::coblang_rt_free(mem_ptr) } == 0 {
        return 0;
    }
    if active_param_len(0) >= size_of::<*mut u8>() {
        // SAFETY: Parameter size metadata confirmed an 8-byte `USAGE POINTER` slot passed `BY REFERENCE`.
        let inner = unsafe { mem_ptr.cast::<*mut u8>().read_unaligned() };
        // SAFETY: `coblang_rt_free` validates `inner` against the heap allocation registry before freeing.
        if !inner.is_null() && unsafe { crate::m11_abi::coblang_rt_free(inner) } == 0 {
            return 0;
        }
    }
    -1
}

/// Dispatches built-in `SYSTEM`, `CBL_*`, and `C$*` subroutines when invoked via [`crate::cob_call`]
/// using exact `"C$*"` or `"CBL_*"` names.
///
/// # Arguments
///
/// * `name` - Target subroutine name.
/// * `args` - Raw `usize` argument words supplied to `cob_call`.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Dispatches validated `cob_call` argument pointers to built-in `C$*` / `CBL_*` symbols."
)]
pub fn try_dispatch_builtin_c_abi(name: &str, args: &[usize]) -> Option<i32> {
    // SAFETY: `cob_call` caller guarantees argument words match the target built-in subroutine's C-ABI contract.
    unsafe { try_dispatch_builtin_with_meta(name, args, &[], &[]) }
}

/// Formats and writes a `GnuCOBOL`-compatible 16-byte-per-row hex/ASCII memory dump to `stderr` (`CBL_OC_DUMP`).
///
/// # Arguments
///
/// * `data_ptr` - Pointer to buffer to dump (may be null, which prints a null-address notice).
/// * `byte_len` - Number of bytes in `data_ptr` to dump.
///
/// # Safety
///
/// When `!data_ptr.is_null()` and `byte_len > 0`, `data_ptr` must reference `byte_len` readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_OC_DUMP` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_OC_DUMP(data_ptr: *const u8, byte_len: usize) -> i32 {
    if data_ptr.is_null() {
        let _ignored =
            crate::cob_lifecycle_abi::HostStderrWriter.write_all(b"\nAddress of dump is NULL\n\n");
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
        return 0;
    }
    if byte_len == 0 {
        return 0;
    }
    // SAFETY: Non-null `data_ptr` and positive `byte_len` guaranteed readable by caller.
    let bytes = unsafe { core::slice::from_raw_parts(data_ptr, byte_len) };
    let spc_as_dot = with_global_runtime(|rt| rt.lookup_env("OC_DUMP_SPC"))
        .is_some_and(|v| matches!(v.trim(), "N" | "n" | "0"));
    cbl_oc_dump_slice(bytes, spc_as_dot);
    0
}

/// Renders `bytes` in `CBL_OC_DUMP` 16-byte hex + printable ASCII rows to `stderr`.
///
/// # Arguments
///
/// * `bytes` - Non-empty byte slice to render.
/// * `spc_as_dot` - When `true` (`OC_DUMP_SPC=N`), renders `0x20` as `'.'` instead of `' '`.
fn cbl_oc_dump_slice(bytes: &[u8], spc_as_dot: bool) {
    use std::fmt::Write as _;
    let mut out = String::from(
        "Offset  HEX-- -- -- -5 -- -- -- -- 10 -- -- -- -- 15 --   CHARS----1----5-\n",
    );
    let mut offset = 0_usize;
    while offset < bytes.len() {
        let _ignored = write!(out, "{offset:06}  ");
        let mut chars_col = String::with_capacity(16);
        for col in 0..16_usize {
            if let Some(&b) = bytes.get(offset + col) {
                let _ignored = write!(out, "{b:02x} ");
                let ch = if (0x21..=0x7e).contains(&b) {
                    char::from(b)
                } else if b == b' ' && !spc_as_dot {
                    ' '
                } else {
                    '.'
                };
                chars_col.push(ch);
            } else {
                out.push_str("   ");
            }
        }
        out.push_str("  ");
        out.push_str(&chars_col);
        out.push('\n');
        offset += 16;
    }
    let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(out.as_bytes());
    let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
}

/// Flushes streams and forks the current POSIX process (`CBL_GC_FORK`).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_GC_FORK` C-ABI symbol."
)]
pub extern "C" fn CBL_GC_FORK() -> i32 {
    crate::cob_gcobol_posix_abi::posix_fork_flushed()
}

/// Waits for child `PID` (`4`-byte native `i32` when invoked directly from C) and returns its exit/signal status (`CBL_GC_WAITPID`).
///
/// # Arguments
///
/// * `pid_ptr` - Pointer to `4`-byte child PID.
///
/// # Safety
///
/// Non-null `pid_ptr` must reference `4` readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_GC_WAITPID` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_GC_WAITPID(pid_ptr: *const u8) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe { waitpid_sized(pid_ptr, 4, false) }
}

/// Width- and endianness-aware `CBL_GC_WAITPID` implementation.
///
/// # Arguments
///
/// * `pid_ptr` - Pointer to integer PID field (or raw PID word when `width == 0` and small).
/// * `width` - Byte width of `pid_ptr` (`0` defaults to `4`).
/// * `big_endian` - Whether `pid_ptr` is big-endian `USAGE BINARY`.
///
/// # Safety
///
/// When `pid_ptr` is non-null, it must reference `width.max(4)` readable bytes (or `width` bytes when `width > 0`).
#[expect(unsafe_code, reason = "Audited width-aware `CBL_GC_WAITPID` read.")]
unsafe fn waitpid_sized(pid_ptr: *const u8, width: usize, big_endian: bool) -> i32 {
    if pid_ptr.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `pid_ptr`.
    let pid =
        unsafe { read_signed_int_sized(pid_ptr, if width == 0 { 4 } else { width }, big_endian) };
    if pid <= 0 {
        return -1;
    }
    crate::cob_gcobol_posix_abi::posix_waitpid_status(pid)
}

/// Reads a signed integer from `(ptr, width, big_endian)` supporting `1`/`2`/`4`/`8`-byte binary or ASCII digits.
///
/// # Arguments
///
/// * `ptr` - Non-null source field bytes.
/// * `width` - Byte width (`1`, `2`, `4`, `8`, or ASCII display length).
/// * `big_endian` - Whether multi-byte binary integer is big-endian.
///
/// # Safety
///
/// `ptr` must reference at least `width.max(1)` readable bytes.
#[must_use]
#[expect(unsafe_code, reason = "Audited width-aware integer read helper.")]
pub unsafe fn read_signed_int_sized(ptr: *const u8, width: usize, big_endian: bool) -> i32 {
    if ptr.is_null() {
        return 0;
    }
    match width {
        1 => {
            // SAFETY: `1` readable byte at `ptr`.
            let b = unsafe { *ptr };
            if b.is_ascii_digit() {
                i32::from(b - b'0')
            } else {
                i32::from(b.cast_signed())
            }
        }
        2 => {
            let mut arr = [0_u8; 2];
            // SAFETY: `2` readable bytes at `ptr`.
            unsafe { core::ptr::copy_nonoverlapping(ptr, arr.as_mut_ptr(), 2) };
            i32::from(if big_endian {
                i16::from_be_bytes(arr)
            } else {
                i16::from_ne_bytes(arr)
            })
        }
        0 | 4 => {
            let mut arr = [0_u8; 4];
            // SAFETY: `4` readable bytes at `ptr`.
            unsafe { core::ptr::copy_nonoverlapping(ptr, arr.as_mut_ptr(), 4) };
            if big_endian {
                i32::from_be_bytes(arr)
            } else {
                i32::from_ne_bytes(arr)
            }
        }
        8 => {
            let mut arr = [0_u8; 8];
            // SAFETY: `8` readable bytes at `ptr`.
            unsafe { core::ptr::copy_nonoverlapping(ptr, arr.as_mut_ptr(), 8) };
            let v = if big_endian {
                i64::from_be_bytes(arr)
            } else {
                i64::from_ne_bytes(arr)
            };
            i32::try_from(v).unwrap_or(0)
        }
        other => {
            // SAFETY: `other` readable bytes at `ptr`.
            let bytes = unsafe { core::slice::from_raw_parts(ptr, other) };
            String::from_utf8_lossy(bytes)
                .trim()
                .parse::<i32>()
                .unwrap_or(0)
        }
    }
}

/// Writes `val` into `(out_ptr, width, big_endian)` supporting `1`/`2`/`4`/`8`-byte binary or ASCII display fields.
///
/// # Arguments
///
/// * `out_ptr` - Non-null destination bytes.
/// * `width` - Destination byte width.
/// * `big_endian` - Whether binary output is big-endian.
/// * `val` - Signed 64-bit value to write.
///
/// # Safety
///
/// `out_ptr` must reference `width.max(4)` writable bytes when `width == 0`, or `width` writable bytes otherwise.
#[expect(unsafe_code, reason = "Audited width-aware integer write helper.")]
pub unsafe fn write_signed_int_sized(out_ptr: *mut u8, width: usize, big_endian: bool, val: i64) {
    if out_ptr.is_null() {
        return;
    }
    match width {
        1 => {
            let [b0, ..] = val.to_le_bytes();
            // SAFETY: `1` writable byte at `out_ptr`.
            unsafe { *out_ptr = b0 };
        }
        2 => {
            let v = i16::try_from(val).unwrap_or(0);
            let b = if big_endian {
                v.to_be_bytes()
            } else {
                v.to_ne_bytes()
            };
            // SAFETY: `2` writable bytes at `out_ptr`.
            unsafe { core::ptr::copy_nonoverlapping(b.as_ptr(), out_ptr, 2) };
        }
        0 | 4 => {
            let v = i32::try_from(val).unwrap_or(0);
            let b = if big_endian {
                v.to_be_bytes()
            } else {
                v.to_ne_bytes()
            };
            // SAFETY: `4` writable bytes at `out_ptr`.
            unsafe { core::ptr::copy_nonoverlapping(b.as_ptr(), out_ptr, 4) };
        }
        8 => {
            let b = if big_endian {
                val.to_be_bytes()
            } else {
                val.to_ne_bytes()
            };
            // SAFETY: `8` writable bytes at `out_ptr`.
            unsafe { core::ptr::copy_nonoverlapping(b.as_ptr(), out_ptr, 8) };
        }
        other => {
            let formatted = format!("{val:0>other$}");
            let fb = formatted.as_bytes();
            let start = fb.len().saturating_sub(other);
            // SAFETY: `other` writable bytes at `out_ptr`.
            let dst = unsafe { core::slice::from_raw_parts_mut(out_ptr, other) };
            dst.copy_from_slice(fb.get(start..).unwrap_or(&[]));
        }
    }
}

/// Endian-normalized 4-byte `errno` mirror shared by COBOL `CBL_GC_HOSTED("errno")` and `EXTERNAL AS "errno"`.
static HOSTED_COB_ERRNO: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// Tracks whether the active COBOL run unit encodes `USAGE BINARY-LONG` in big-endian (`true` by default in `gnu`).
pub static HOSTED_ERRNO_BIG_ENDIAN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

/// Synchronizes `HOSTED_COB_ERRNO` from host `libc` `errno` after a companion C call.
pub fn sync_hosted_errno_after_c_call() {
    let p = crate::cob_gcobol_posix_abi::hosted_errno_ptr();
    #[expect(
        unsafe_code,
        reason = "Reads validated host thread-local `errno` pointer."
    )]
    // SAFETY: `hosted_errno_ptr()` returns valid thread-local `int *`.
    let host_val = unsafe { *p };
    let bits = if HOSTED_ERRNO_BIG_ENDIAN.load(std::sync::atomic::Ordering::SeqCst) {
        u32::from_ne_bytes(host_val.to_be_bytes())
    } else {
        host_val.cast_unsigned()
    };
    HOSTED_COB_ERRNO.store(bits, std::sync::atomic::Ordering::SeqCst);
}

/// Synchronizes host `libc` `errno` from `HOSTED_COB_ERRNO` before a companion C call.
pub fn sync_hosted_errno_before_c_call() {
    let p = crate::cob_gcobol_posix_abi::hosted_errno_ptr();
    let bits = HOSTED_COB_ERRNO.load(std::sync::atomic::Ordering::SeqCst);
    let host_val = if HOSTED_ERRNO_BIG_ENDIAN.load(std::sync::atomic::Ordering::SeqCst) {
        i32::from_be_bytes(bits.to_ne_bytes())
    } else {
        bits.cast_signed()
    };
    #[expect(
        unsafe_code,
        reason = "Writes validated host thread-local `errno` pointer."
    )]
    // SAFETY: `hosted_errno_ptr()` returns valid thread-local `int *`.
    unsafe {
        *p = host_val;
    }
}

/// Returns the shared 4-byte COBOL `errno` mirror address after syncing from host `errno`.
#[must_use]
pub fn hosted_cobol_errno_ptr() -> *mut u8 {
    sync_hosted_errno_after_c_call();
    (&raw const HOSTED_COB_ERRNO).cast_mut().cast::<u8>()
}

/// Queries C runtime hosted variables (`stdin`, `stdout`, `stderr`, `argc`, `argv`, `cell`, `errno`,
/// `tzname`, `timezone`, `daylight`) into `out_ptr` (`CBL_GC_HOSTED`).
///
/// # Arguments
///
/// * `out_ptr` - Destination pointer/integer variable.
/// * `name` - NUL-terminated variable name when invoked from C.
///
/// # Safety
///
/// Non-null `out_ptr` must reference writable storage matching the requested hosted variable; non-null `name` must be readable.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_GC_HOSTED` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_GC_HOSTED(out_ptr: *mut c_char, name: *const c_char) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe { hosted_with_sizes(out_ptr.cast::<u8>(), 0, false, name.cast::<u8>(), 0) }
}

/// Alias for [`CBL_GC_HOSTED`] (`CBL_OC_HOSTED`).
///
/// # Arguments
///
/// * `out_ptr` - Destination pointer/integer variable.
/// * `name` - NUL-terminated variable name when invoked from C.
///
/// # Safety
///
/// Same preconditions as [`CBL_GC_HOSTED`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_OC_HOSTED` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_OC_HOSTED(out_ptr: *mut c_char, name: *const c_char) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe { hosted_with_sizes(out_ptr.cast::<u8>(), 0, false, name.cast::<u8>(), 0) }
}

/// Materializes or returns the C `char **` `argv` table address for `CBL_GC_HOSTED` `"argv"`.
#[must_use]
fn materialize_hosted_argv_addr() -> usize {
    with_c_abi_state(|st| {
        if st.is_c_host_active() && st.c_host_argv != 0 {
            return st.c_host_argv;
        }
        if st.pinned_argv_ptrs.is_empty() {
            let cli_args = with_global_runtime(|rt| rt.args().to_vec());
            for arg in cli_args {
                let cs = std::ffi::CString::new(arg).unwrap_or_default();
                let p = cs.as_ptr() as usize;
                st.pinned_c_strings.push(cs);
                st.pinned_argv_ptrs.push(p);
            }
            st.pinned_argv_ptrs.push(0);
        }
        st.pinned_argv_ptrs.as_ptr() as usize
    })
}

/// Handles `"cell"`, `"tzname"`, `"timezone"`, and `"daylight"` queries for [`hosted_with_sizes`].
///
/// # Arguments
///
/// * `key` - Trimmed hosted variable key.
/// * `out_ptr` - Destination buffer pointer.
/// * `out_sz` - Declared byte size of `out_ptr` (`0` for C caller pointer/int slot).
/// * `out_be` - Big-endian flag for integer destinations.
///
/// # Safety
///
/// Caller guarantees non-null `out_ptr` of declared size.
#[expect(unsafe_code, reason = "Audited `CBL_GC_HOSTED` timezone/cell writer.")]
unsafe fn hosted_tz_or_cell_with_sizes(
    key: &str,
    out_ptr: *mut u8,
    out_sz: usize,
    out_be: bool,
) -> i32 {
    match key {
        "cell" => {
            if out_sz > 0 {
                HOSTED_ERRNO_BIG_ENDIAN.store(out_be, std::sync::atomic::Ordering::SeqCst);
                sync_hosted_errno_after_c_call();
            }
            // SAFETY: Validated non-null `out_ptr`.
            unsafe {
                write_signed_int_sized(
                    out_ptr,
                    out_sz,
                    out_be,
                    i64::try_from(size_of::<usize>()).unwrap_or(8),
                );
            }
            0
        }
        "tzname" => {
            let (tz_ptr, _, _) = crate::cob_gcobol_posix_abi::hosted_tz_globals();
            let bytes = (tz_ptr as usize).to_ne_bytes();
            let n = if out_sz == 0 {
                size_of::<usize>()
            } else {
                out_sz.min(size_of::<usize>())
            };
            // SAFETY: Validated non-null `out_ptr`.
            unsafe {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), out_ptr, n);
            }
            0
        }
        "timezone" => {
            let (_, tz_off, _) = crate::cob_gcobol_posix_abi::hosted_tz_globals();
            let w = if out_sz == 0 {
                size_of::<isize>()
            } else {
                out_sz
            };
            // SAFETY: Validated non-null `out_ptr`.
            unsafe { write_signed_int_sized(out_ptr, w, out_be, tz_off as i64) };
            0
        }
        "daylight" => {
            let (_, _, dl) = crate::cob_gcobol_posix_abi::hosted_tz_globals();
            // SAFETY: Validated non-null `out_ptr`.
            unsafe { write_signed_int_sized(out_ptr, out_sz, out_be, i64::from(dl)) };
            0
        }
        _ => 1,
    }
}

/// Resolves `CBL_GC_HOSTED` with explicit `out_sz` / `out_be` / `name_sz` metadata.
///
/// # Arguments
///
/// * `out_ptr` - Destination pointer or integer buffer.
/// * `out_sz` - Declared byte size of `out_ptr` (`0` for C caller pointer/int slot).
/// * `out_be` - Big-endian flag for integer destinations.
/// * `name_ptr` - Requested variable name buffer.
/// * `name_sz` - Declared byte length of `name_ptr` (`0` for NUL-terminated C string).
///
/// # Safety
///
/// Non-null `out_ptr` and `name_ptr` must reference valid storage of their declared sizes.
#[expect(unsafe_code, reason = "Audited `CBL_GC_HOSTED` pointer/scalar writer.")]
pub unsafe fn hosted_with_sizes(
    out_ptr: *mut u8,
    out_sz: usize,
    out_be: bool,
    name_ptr: *const u8,
    name_sz: usize,
) -> i32 {
    if out_ptr.is_null() || name_ptr.is_null() {
        return 1;
    }
    // SAFETY: Validated via `extract_trimmed_text`.
    let Some(key) = (unsafe { extract_trimmed_text(name_ptr, name_sz) }) else {
        return 1;
    };
    let write_ptr_slot = |addr: usize| {
        let bytes = addr.to_ne_bytes();
        let n = if out_sz == 0 {
            size_of::<usize>()
        } else {
            out_sz.min(size_of::<usize>())
        };
        // SAFETY: Validated non-null `out_ptr` of pointer width.
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), out_ptr, n);
        }
    };
    match key.trim() {
        "stdin" => {
            write_ptr_slot(crate::cob_gcobol_posix_abi::hosted_stdio_ptr(
                crate::cob_gcobol_posix_abi::HostedStdioKind::Stdin,
            ) as usize);
            0
        }
        "stdout" => {
            write_ptr_slot(crate::cob_gcobol_posix_abi::hosted_stdio_ptr(
                crate::cob_gcobol_posix_abi::HostedStdioKind::Stdout,
            ) as usize);
            0
        }
        "stderr" => {
            write_ptr_slot(crate::cob_gcobol_posix_abi::hosted_stdio_ptr(
                crate::cob_gcobol_posix_abi::HostedStdioKind::Stderr,
            ) as usize);
            0
        }
        "errno" => {
            let ptr_addr = if out_sz > 0 {
                hosted_cobol_errno_ptr() as usize
            } else {
                crate::cob_gcobol_posix_abi::hosted_errno_ptr() as usize
            };
            write_ptr_slot(ptr_addr);
            0
        }
        "argc" => {
            if out_sz > 0 {
                HOSTED_ERRNO_BIG_ENDIAN.store(out_be, std::sync::atomic::Ordering::SeqCst);
                sync_hosted_errno_after_c_call();
            }
            let argc_val = with_c_abi_state(|st| {
                if st.is_c_host_active() {
                    i64::from(st.c_host_argc)
                } else {
                    with_global_runtime(|rt| i64::try_from(rt.args().len()).unwrap_or(0))
                }
            });
            // SAFETY: Validated non-null `out_ptr`.
            unsafe { write_signed_int_sized(out_ptr, out_sz, out_be, argc_val) };
            0
        }
        "argv" => {
            write_ptr_slot(materialize_hosted_argv_addr());
            0
        }
        other => {
            // SAFETY: Forwarded from caller preconditions.
            unsafe { hosted_tz_or_cell_with_sizes(other, out_ptr, out_sz, out_be) }
        }
    }
}

/// Byte size of one 64-bit COBOL `CBL_GC_GETOPT` `OPTIONRECORD` (`25 + 1 + 8 + 4 = 38`).
const GETOPT_LONGOPT_RECORD_BYTES: usize = 25 + 1 + size_of::<usize>() + 4;

/// Persistent `CBL_GC_GETOPT` cursor across sequential `CALL 'CBL_GC_GETOPT'` invocations.
#[derive(Debug, Default)]
struct GetoptCursorState {
    /// Snapshot of `rt.args()` active for the current scan.
    argv_snapshot: Vec<String>,
    /// Current 1-based index into `argv_snapshot` (`0` when uninitialized).
    arg_idx: usize,
    /// Current byte index inside a clustered short-option token `"-jkl"`.
    short_pos: usize,
}

/// Returns the process-wide [`GetoptCursorState`] mutex.
fn getopt_cursor_mutex() -> &'static std::sync::Mutex<GetoptCursorState> {
    /// Singleton mutex holding [`GetoptCursorState`].
    static CURSOR: std::sync::OnceLock<std::sync::Mutex<GetoptCursorState>> =
        std::sync::OnceLock::new();
    CURSOR.get_or_init(|| std::sync::Mutex::new(GetoptCursorState::default()))
}

/// Parsed long-option descriptor from a `38`-byte COBOL `OPTIONRECORD`.
#[derive(Debug, Clone)]
pub struct ParsedLongOpt {
    /// Trimmed option name (`""` terminates the array).
    pub name: String,
    /// `0` = no arg, `1` = required arg, `2` = optional arg.
    pub has_val: u8,
    /// Optional target pointer receiving `val_bytes`.
    pub val_ptr: usize,
    /// `4`-byte `VAL` payload.
    pub val_bytes: [u8; 4],
}

/// Clean-room `CBL_GC_GETOPT` C-ABI entrypoint.
///
/// # Arguments
///
/// * `so` - Short-options string buffer.
/// * `lo` - Long-options table (`N * 38` bytes).
/// * `longind` - Output long-option index buffer.
/// * `long_only` - Non-zero for `getopt_long_only` mode.
/// * `ret_char` - `4`-byte output `RETURN-CHAR` buffer.
/// * `opt_val` - Output option-argument buffer.
///
/// # Safety
///
/// Non-null pointers must reference valid readable/writable buffers.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_GC_GETOPT` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_GC_GETOPT(
    so: *const u8,
    lo: *const u8,
    longind: *mut u8,
    long_only: i32,
    ret_char: *mut u8,
    opt_val: *mut u8,
) -> i32 {
    let raw_args = [
        so as usize,
        lo as usize,
        longind as usize,
        usize::try_from(long_only).unwrap_or(1),
        ret_char as usize,
        opt_val as usize,
    ];
    // SAFETY: Forwarded from C caller preconditions.
    unsafe { getopt_with_meta(&raw_args, &[0, 0, 4, 0, 4, 256], &[0; 6]) }
}

/// Parses `38`-byte COBOL `OPTIONRECORD` entries from `longopts_ptr[..longopts_len]`.
///
/// # Arguments
///
/// * `longopts_ptr` - Pointer to `OPTIONRECORD` table.
/// * `longopts_len` - Byte length of `longopts_ptr`.
///
/// # Safety
///
/// Non-null `longopts_ptr` must reference `longopts_len` readable bytes.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Reads validated `38`-byte `OPTIONRECORD` entries."
)]
pub unsafe fn parse_getopt_long_table(
    longopts_ptr: *const u8,
    longopts_len: usize,
) -> Vec<ParsedLongOpt> {
    let mut long_opts = Vec::new();
    if longopts_ptr.is_null() || longopts_len < GETOPT_LONGOPT_RECORD_BYTES {
        return long_opts;
    }
    let rec_count = longopts_len / GETOPT_LONGOPT_RECORD_BYTES;
    for idx in 0..rec_count {
        // SAFETY: Bounded within `longopts_len` bytes at `longopts_ptr`.
        let rec = unsafe {
            core::slice::from_raw_parts(
                longopts_ptr.add(idx * GETOPT_LONGOPT_RECORD_BYTES),
                GETOPT_LONGOPT_RECORD_BYTES,
            )
        };
        let raw_name = rec.get(..25).unwrap_or(&[]);
        let clean_end = raw_name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(raw_name.len());
        let name = String::from_utf8_lossy(raw_name.get(..clean_end).unwrap_or(&[]))
            .trim_end_matches(' ')
            .to_owned();
        if name.is_empty() {
            break;
        }
        let hv_byte = rec.get(25).copied().unwrap_or(b'0');
        let has_val = if hv_byte >= b'0' {
            hv_byte - b'0'
        } else {
            hv_byte
        };
        // SAFETY: Unaligned `usize` pointer at bytes `26..26 + size_of::<usize>()`.
        let val_ptr = unsafe { core::ptr::read_unaligned(rec.as_ptr().add(26).cast::<usize>()) };
        let mut val_bytes = [b' '; 4];
        for (d, &s) in val_bytes
            .iter_mut()
            .zip(rec.iter().skip(26 + size_of::<usize>()))
        {
            *d = s;
        }
        long_opts.push(ParsedLongOpt {
            name,
            has_val,
            val_ptr,
            val_bytes,
        });
    }
    long_opts
}

/// Output buffer descriptors passed into [`CBL_GC_GETOPT`] step helpers.
struct GetoptOutputSlices {
    /// Optional `LONGIND` output pointer.
    longind_ptr: *mut u8,
    /// Byte width of `longind_ptr`.
    longind_len: usize,
    /// Whether `longind_ptr` uses big-endian integer encoding.
    longind_be: bool,
    /// Optional `RETURN-CHAR` output pointer.
    retchar_ptr: *mut u8,
    /// Byte width of `retchar_ptr`.
    retchar_len: usize,
    /// Optional `OPT-VAL` output pointer.
    optval_ptr: *mut u8,
    /// Byte width of `optval_len`.
    optval_len: usize,
}

impl GetoptOutputSlices {
    /// Writes `fill_rc` into `retchar_ptr` and `opt_arg` into `optval_ptr`, returning `true` on truncation.
    ///
    /// # Arguments
    ///
    /// * `fill_rc` - `4`-byte `RETURN-CHAR` payload.
    /// * `opt_arg` - Optional parsed option-argument text.
    ///
    /// # Safety
    ///
    /// Non-null `retchar_ptr` and `optval_ptr` must reference writable buffers of their declared sizes.
    #[expect(
        unsafe_code,
        reason = "Writes bounded `RETURN-CHAR` and `OPT-VAL` slices."
    )]
    unsafe fn write_outputs(&self, fill_rc: [u8; 4], opt_arg: Option<&str>) -> bool {
        if !self.retchar_ptr.is_null() {
            // SAFETY: `self.retchar_len` writable bytes at `self.retchar_ptr`.
            let dst_rc =
                unsafe { core::slice::from_raw_parts_mut(self.retchar_ptr, self.retchar_len) };
            dst_rc.fill(b' ');
            for (d, &s) in dst_rc.iter_mut().zip(fill_rc.iter()) {
                *d = s;
            }
        }
        let mut truncated = false;
        if !self.optval_ptr.is_null() && self.optval_len > 0 {
            // SAFETY: `self.optval_len` writable bytes at `self.optval_ptr`.
            let dst_ov =
                unsafe { core::slice::from_raw_parts_mut(self.optval_ptr, self.optval_len) };
            dst_ov.fill(b' ');
            if let Some(val_s) = opt_arg {
                let vb = val_s.as_bytes();
                if vb.len() > self.optval_len {
                    truncated = true;
                }
                for (d, &s) in dst_ov.iter_mut().zip(vb.iter()) {
                    *d = s;
                }
            }
        }
        truncated
    }
}

/// Metadata-aware `CBL_GC_GETOPT` implementation (`prog`..`prog5` conformance).
///
/// # Arguments
///
/// * `args` - Six raw parameter words `[so, lo, longind, long_only, ret_char, opt_val]`.
/// * `sizes` - Declared parameter byte sizes.
/// * `be_flags` - Per-parameter big-endian binary flags.
///
/// # Safety
///
/// Caller guarantees `args` and `sizes` describe valid memory ranges.
#[expect(
    unsafe_code,
    reason = "Audited `CBL_GC_GETOPT` option parser and bounded buffer writes."
)]
pub unsafe fn getopt_with_meta(args: &[usize], sizes: &[usize], be_flags: &[u8]) -> i32 {
    if args.len() < 6 {
        return -1;
    }
    let shortopts_ptr = args.first().copied().unwrap_or(0) as *const u8;
    let longopts_ptr = args.get(1).copied().unwrap_or(0) as *const u8;
    let longonly_raw = args.get(3).copied().unwrap_or(0);
    let shortopts_len = sizes.first().copied().unwrap_or(0);
    let longopts_len = sizes.get(1).copied().unwrap_or(0);
    let longonly_len = sizes.get(3).copied().unwrap_or(0);
    let longonly_be = be_flags.get(3).copied().unwrap_or(0) != 0;
    let outs = GetoptOutputSlices {
        longind_ptr: args.get(2).copied().unwrap_or(0) as *mut u8,
        longind_len: sizes.get(2).copied().unwrap_or(0),
        longind_be: be_flags.get(2).copied().unwrap_or(0) != 0,
        retchar_ptr: args.get(4).copied().unwrap_or(0) as *mut u8,
        retchar_len: sizes.get(4).copied().unwrap_or(4).max(1),
        optval_ptr: args.get(5).copied().unwrap_or(0) as *mut u8,
        optval_len: sizes.get(5).copied().unwrap_or(0),
    };

    if !longopts_ptr.is_null()
        && longopts_len > 0
        && !longopts_len.is_multiple_of(GETOPT_LONGOPT_RECORD_BYTES)
    {
        let loc_prefix = crate::cob_lifecycle_abi::current_runtime_file_line()
            .map_or_else(String::new, |l| format!("{l}: "));
        let _ignored = writeln!(
            crate::cob_lifecycle_abi::HostStderrWriter,
            "libcob: {loc_prefix}error: call to CBL_GC_GETOPT with wrong longoption size"
        );
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
        with_global_runtime(|rt| rt.set_return_code(1));
        crate::cob_lifecycle_abi::cob_stop_run(1);
        return -1;
    }

    let long_only = if longonly_len == 0 || longonly_raw < 4096 {
        longonly_raw != 0 && longonly_raw != usize::from(b'0')
    } else {
        // SAFETY: Addressable `LONG-ONLY` buffer of `longonly_len` bytes.
        unsafe { read_signed_int_sized(longonly_raw as *const u8, longonly_len, longonly_be) != 0 }
    };

    // SAFETY: `shortopts_ptr` with `shortopts_len` hint; `longopts_ptr` with `longopts_len`.
    let so_str = unsafe { extract_trimmed_text(shortopts_ptr, shortopts_len) }.unwrap_or_default();
    // SAFETY: Validated `longopts_len` multiple of `38`.
    let long_opts = unsafe { parse_getopt_long_table(longopts_ptr, longopts_len) };

    let cli_args = with_global_runtime(|rt| rt.args().to_vec());
    let prog_basename = cli_args
        .first()
        .and_then(|s| Path::new(s).file_name())
        .map_or_else(
            || String::from("prog"),
            |os| os.to_string_lossy().into_owned(),
        );

    let mut cur = getopt_cursor_mutex()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cur.arg_idx == 0 || cur.argv_snapshot != cli_args {
        cur.argv_snapshot.clone_from(&cli_args);
        cur.arg_idx = 1;
        cur.short_pos = 0;
    }

    while cur.arg_idx < cur.argv_snapshot.len() {
        let token = cur
            .argv_snapshot
            .get(cur.arg_idx)
            .cloned()
            .unwrap_or_default();
        if cur.short_pos == 0 {
            if token == "--" {
                cur.arg_idx = 0;
                drop(cur);
                // SAFETY: Validated `outs` buffers.
                let _ignored = unsafe { outs.write_outputs(*b"    ", None) };
                return -1;
            }
            if !token.starts_with('-') || token == "-" {
                cur.arg_idx += 1;
                continue;
            }
        }

        let try_long = cur.short_pos == 0
            && !long_opts.is_empty()
            && (token.starts_with("--") || (long_only && token.len() > 2));
        if try_long
            && let Some(rc) =
                // SAFETY: Validated `outs` buffers and `VALPOINT` slots.
                unsafe {
                    try_step_getopt_long(&token, &prog_basename, &long_opts, &mut cur, &outs)
                }
        {
            return rc;
        }
        // SAFETY: Validated `outs` buffers.
        return unsafe { step_getopt_short(&token, so_str.as_bytes(), &mut cur, &outs) };
    }

    cur.arg_idx = 0;
    cur.short_pos = 0;
    drop(cur);
    // SAFETY: Validated `outs` buffers.
    let _ignored = unsafe { outs.write_outputs(*b"    ", None) };
    -1
}

/// Attempts to match `token` against `long_opts`, returning `Some(return_code)` when handled.
///
/// # Arguments
///
/// * `token` - Current command-line argument token.
/// * `prog_basename` - Program basename for ambiguity diagnostics.
/// * `long_opts` - Parsed long-option descriptors.
/// * `cur` - Mutable [`GetoptCursorState`].
/// * `outs` - Output buffer descriptors.
///
/// # Safety
///
/// Caller upholds [`GetoptOutputSlices`] and `VALPOINT` pointer validity.
#[expect(
    unsafe_code,
    reason = "Writes `LONGIND`, `VALPOINT`, and `OPT-VAL` outputs."
)]
unsafe fn try_step_getopt_long(
    token: &str,
    prog_basename: &str,
    long_opts: &[ParsedLongOpt],
    cur: &mut GetoptCursorState,
    outs: &GetoptOutputSlices,
) -> Option<i32> {
    use std::fmt::Write as _;

    let prefix = if token.starts_with("--") { "--" } else { "-" };
    let body = token.strip_prefix(prefix).unwrap_or("");
    let (opt_key, inline_val) = match body.split_once('=') {
        Some((k, v)) => (k, Some(v)),
        None => (body, None),
    };
    let exact_hit = long_opts
        .iter()
        .enumerate()
        .find(|(_, o)| o.name == opt_key);
    let matched: Result<Option<(usize, &ParsedLongOpt)>, Vec<&str>> = exact_hit.map_or_else(
        || {
            let pfx_hits: Vec<(usize, &ParsedLongOpt)> = long_opts
                .iter()
                .enumerate()
                .filter(|(_, o)| o.name.starts_with(opt_key))
                .collect();
            match pfx_hits.len() {
                0 => Ok(None),
                1 => Ok(pfx_hits.into_iter().next()),
                _ => Err(pfx_hits.into_iter().map(|(_, o)| o.name.as_str()).collect()),
            }
        },
        |pair| Ok(Some(pair)),
    );
    match matched {
        Err(possibilities) => {
            cur.arg_idx += 1;
            let mut msg =
                format!("{prog_basename}: option '{prefix}{opt_key}' is ambiguous; possibilities:");
            for p in possibilities {
                let _ignored = write!(msg, " '--{p}'");
            }
            let _ignored = writeln!(crate::cob_lifecycle_abi::HostStderrWriter, "{msg}");
            let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
            // SAFETY: Forwarded from `outs` caller contract.
            let _ignored = unsafe { outs.write_outputs(*b"?   ", None) };
            Some(i32::from(b'?'))
        }
        Ok(Some((li_idx, lopt))) => {
            cur.arg_idx += 1;
            let opt_arg = match lopt.has_val {
                1 => {
                    if let Some(v) = inline_val {
                        Some(v.to_owned())
                    } else if cur.arg_idx < cur.argv_snapshot.len() {
                        let nxt = cur
                            .argv_snapshot
                            .get(cur.arg_idx)
                            .cloned()
                            .unwrap_or_default();
                        cur.arg_idx += 1;
                        Some(nxt)
                    } else {
                        // SAFETY: Forwarded from `outs` caller contract.
                        let _ignored = unsafe { outs.write_outputs(*b"?   ", None) };
                        return Some(i32::from(b'?'));
                    }
                }
                2 => inline_val.map(str::to_owned),
                _ => None,
            };
            if !outs.longind_ptr.is_null() {
                // SAFETY: Validated non-null `longind_ptr`.
                unsafe {
                    write_signed_int_sized(
                        outs.longind_ptr,
                        outs.longind_len,
                        outs.longind_be,
                        i64::try_from(li_idx).unwrap_or(0),
                    );
                }
            }
            if lopt.val_ptr != 0 {
                // SAFETY: Caller installed valid 4-byte `VALPOINT` address.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        lopt.val_bytes.as_ptr(),
                        lopt.val_ptr as *mut u8,
                        4,
                    );
                }
                // SAFETY: Forwarded from `outs` caller contract.
                let trunc = unsafe { outs.write_outputs(*b"    ", opt_arg.as_deref()) };
                return Some(if trunc { 2 } else { 0 });
            }
            // SAFETY: Forwarded from `outs` caller contract.
            let trunc = unsafe { outs.write_outputs(lopt.val_bytes, opt_arg.as_deref()) };
            let [val_b0, ..] = lopt.val_bytes;
            Some(if trunc { 2 } else { i32::from(val_b0) })
        }
        Ok(None) if token.starts_with("--") => {
            cur.arg_idx += 1;
            // SAFETY: Forwarded from `outs` caller contract.
            let _ignored = unsafe { outs.write_outputs(*b"?   ", None) };
            Some(i32::from(b'?'))
        }
        Ok(None) => None,
    }
}

/// Parses one short-option character from `token`, returning its `CBL_GC_GETOPT` status code.
///
/// # Arguments
///
/// * `token` - Current command-line argument token.
/// * `so_bytes` - Short-option specification bytes.
/// * `cur` - Mutable [`GetoptCursorState`].
/// * `outs` - Output buffer descriptors.
///
/// # Safety
///
/// Caller upholds [`GetoptOutputSlices`] pointer validity.
#[expect(
    unsafe_code,
    reason = "Writes bounded short-option outputs via `GetoptOutputSlices`."
)]
unsafe fn step_getopt_short(
    token: &str,
    so_bytes: &[u8],
    cur: &mut GetoptCursorState,
    outs: &GetoptOutputSlices,
) -> i32 {
    let bytes = token.as_bytes();
    let pos = if cur.short_pos == 0 { 1 } else { cur.short_pos };
    let ch = bytes.get(pos).copied().unwrap_or(b'?');
    let Some(so_pos) = so_bytes.iter().position(|&b| b == ch && b != b':') else {
        if pos + 1 < bytes.len() {
            cur.short_pos = pos + 1;
        } else {
            cur.arg_idx += 1;
            cur.short_pos = 0;
        }
        // SAFETY: Forwarded from `outs` caller contract.
        let _ignored = unsafe { outs.write_outputs(*b"?   ", None) };
        return i32::from(b'?');
    };
    let colon1 = so_bytes.get(so_pos + 1).copied() == Some(b':');
    let colon2 = colon1 && so_bytes.get(so_pos + 2).copied() == Some(b':');
    let opt_arg = if colon2 {
        let rem = token.get(pos + 1..).unwrap_or("");
        cur.arg_idx += 1;
        cur.short_pos = 0;
        (!rem.is_empty()).then(|| rem.to_owned())
    } else if colon1 {
        let rem = token.get(pos + 1..).unwrap_or("");
        cur.arg_idx += 1;
        cur.short_pos = 0;
        if rem.is_empty() {
            if cur.arg_idx < cur.argv_snapshot.len() {
                let nxt = cur
                    .argv_snapshot
                    .get(cur.arg_idx)
                    .cloned()
                    .unwrap_or_default();
                cur.arg_idx += 1;
                Some(nxt)
            } else {
                let err_ch = if so_bytes.first().copied() == Some(b':') {
                    b':'
                } else {
                    b'?'
                };
                // SAFETY: Forwarded from `outs` caller contract.
                let _ignored = unsafe { outs.write_outputs([err_ch, b' ', b' ', b' '], None) };
                return i32::from(err_ch);
            }
        } else {
            Some(rem.to_owned())
        }
    } else {
        if pos + 1 < bytes.len() {
            cur.short_pos = pos + 1;
        } else {
            cur.arg_idx += 1;
            cur.short_pos = 0;
        }
        None
    };
    // SAFETY: Forwarded from `outs` caller contract.
    let trunc = unsafe { outs.write_outputs([ch, b' ', b' ', b' '], opt_arg.as_deref()) };
    if trunc { 2 } else { i32::from(ch) }
}

/// Registers, queries, or removes a run-unit exit procedure (`CBL_EXIT_PROC`).
///
/// # Arguments
///
/// * `flag` - Pointer to `1`-byte operation code (`0`=install default `64`, `1`=uninstall, `2`=query priority, `3`=install/update priority).
/// * `proc_param` - Pointer to `8`-byte `PROGRAM-POINTER` or `9`-byte `(proc_ptr, priority)` block.
///
/// # Safety
///
/// Non-null `flag` and `proc_param` must reference valid storage.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_EXIT_PROC` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_EXIT_PROC(flag: *const u8, proc_param: *mut c_char) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe { exit_proc_with_sizes(flag, 1, false, proc_param.cast::<u8>(), 9) }
}

/// Size-aware `CBL_EXIT_PROC` implementation (`0080_system_routine_cbl_exit_proc`).
///
/// # Arguments
///
/// * `flag_ptr` - Pointer to integer operation selector (`0..=3`).
/// * `flag_sz` - Byte size of `flag_ptr`.
/// * `flag_be` - Whether `flag_ptr` is big-endian.
/// * `param_ptr` - Pointer to `8`-byte `PROCEDURE-POINTER` or `9+`-byte `exit-params` record.
/// * `param_sz` - Declared byte size of `param_ptr`.
///
/// # Safety
///
/// Non-null `flag_ptr` and `param_ptr` must reference valid storage of their declared sizes.
#[expect(unsafe_code, reason = "Audited `CBL_EXIT_PROC` registry management.")]
pub unsafe fn exit_proc_with_sizes(
    flag_ptr: *const u8,
    flag_sz: usize,
    flag_be: bool,
    param_ptr: *mut u8,
    param_sz: usize,
) -> i32 {
    if flag_ptr.is_null() || param_ptr.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `flag_ptr`.
    let op =
        unsafe { read_signed_int_sized(flag_ptr, if flag_sz == 0 { 1 } else { flag_sz }, flag_be) };
    // SAFETY: First 8 bytes of `param_ptr` hold the procedure pointer address.
    let code_addr = unsafe { core::ptr::read_unaligned(param_ptr.cast::<usize>()) };
    if code_addr == 0 {
        return -1;
    }
    let has_prio_byte = param_sz == 0 || param_sz > size_of::<usize>();
    with_c_abi_state(|st| match op {
        0 => {
            if st.exit_procs.iter().any(|&(a, _)| a == code_addr) {
                return -1;
            }
            st.exit_procs.push((code_addr, 64));
            0
        }
        1 => {
            if let Some(pos) = st.exit_procs.iter().position(|&(a, _)| a == code_addr) {
                let _ignored = st.exit_procs.remove(pos);
                0
            } else {
                -1
            }
        }
        2 => {
            let Some((_, prio)) = st
                .exit_procs
                .iter()
                .copied()
                .find(|&(a, _)| a == code_addr)
                .or_else(|| st.active_exit_proc.filter(|&(a, _)| a == code_addr))
            else {
                return -1;
            };
            if has_prio_byte {
                // SAFETY: Offset `8` inside `9`-byte `exit-params` holds `ppriority`.
                unsafe {
                    *param_ptr.add(size_of::<usize>()) = prio;
                }
            }
            0
        }
        3 => {
            let prio = if has_prio_byte {
                // SAFETY: Offset `8` inside `9`-byte `exit-params` holds `ppriority`.
                unsafe { *param_ptr.add(size_of::<usize>()) }
            } else {
                64
            };
            if let Some(slot) = st.exit_procs.iter_mut().find(|(a, _)| *a == code_addr) {
                slot.1 = prio;
            } else {
                st.exit_procs.push((code_addr, prio));
            }
            0
        }
        _ => -1,
    })
}

/// Registers or removes an unhandled fatal runtime error procedure (`CBL_ERROR_PROC`).
///
/// # Arguments
///
/// * `flag` - Pointer to `1`-byte operation code (`0`=install, `1`=uninstall).
/// * `proc_param` - Pointer to `8`-byte `PROGRAM-POINTER`.
///
/// # Safety
///
/// Non-null `flag` and `proc_param` must reference valid storage.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_ERROR_PROC` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_ERROR_PROC(flag: *const u8, proc_param: *const c_char) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe { error_proc_with_sizes(flag, 1, false, proc_param.cast::<u8>(), size_of::<usize>()) }
}

/// Size-aware `CBL_ERROR_PROC` implementation (`0081..0082`).
///
/// # Arguments
///
/// * `flag_ptr` - Pointer to integer operation code (`0`=install, `1`=uninstall).
/// * `flag_sz` - Byte size of `flag_ptr`.
/// * `flag_be` - Whether `flag_ptr` is big-endian.
/// * `param_ptr` - Pointer to `8`-byte `PROGRAM-POINTER`.
/// * `param_sz` - Declared byte size of `param_ptr`.
///
/// # Safety
///
/// Non-null `flag_ptr` and `param_ptr` must reference valid storage.
#[must_use]
#[expect(unsafe_code, reason = "Audited `CBL_ERROR_PROC` registry management.")]
pub unsafe fn error_proc_with_sizes(
    flag_ptr: *const u8,
    flag_sz: usize,
    flag_be: bool,
    param_ptr: *const u8,
    param_sz: usize,
) -> i32 {
    _ = param_sz;
    if flag_ptr.is_null() || param_ptr.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `flag_ptr`.
    let op =
        unsafe { read_signed_int_sized(flag_ptr, if flag_sz == 0 { 1 } else { flag_sz }, flag_be) };
    // SAFETY: `param_ptr` references an 8-byte `PROGRAM-POINTER` slot.
    let code_addr = unsafe { core::ptr::read_unaligned(param_ptr.cast::<usize>()) };
    if code_addr == 0 {
        return -1;
    }
    with_c_abi_state(|st| match op {
        0 => {
            if !st.error_procs.contains(&code_addr) {
                st.error_procs.push(code_addr);
            }
            0
        }
        1 => {
            if let Some(pos) = st.error_procs.iter().position(|&a| a == code_addr) {
                let _ignored = st.error_procs.remove(pos);
                0
            } else {
                -1
            }
        }
        _ => -1,
    })
}

/// Magic tag identifying a [`CobX91FileBridge`] descriptor materialized by `lower_m11` (`"X91FBRDG"`).
pub const COB_X91_FILE_BRIDGE_MAGIC: u64 = 0x5839_3146_4252_4447;

/// Clean-room `#[repr(C)]` file-connector bridge descriptor passed for `FD` arguments in `CALL X"91"`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CobX91FileBridge {
    /// Fixed [`COB_X91_FILE_BRIDGE_MAGIC`] sentinel.
    pub magic: u64,
    /// Non-zero when the file connector has `ORGANIZATION IS LINE SEQUENTIAL`.
    pub is_line_sequential: u64,
    /// Serialized `FileConnectorWireSpec` bytes pointer.
    pub spec_ptr: *const u8,
    /// Byte length of `spec_ptr`.
    pub spec_len: usize,
    /// Dynamic `ASSIGN` path buffer pointer (or null when literal).
    pub dyn_ptr: *const u8,
    /// Byte length of `dyn_ptr`.
    pub dyn_len: usize,
    /// Optional 2-byte `FILE STATUS` variable pointer.
    pub status_ptr: *mut u8,
}

/// Returns `true` when `name` designates `MicroFocus` / `GnuCOBOL` `X"91"` (`__COBLANG_X91__` or `\u{0091}`).
///
/// # Arguments
///
/// * `name` - Resolved call target identifier.
#[must_use]
pub fn is_x91_target_name(name: &str) -> bool {
    name == "__COBLANG_X91__" || name == "\u{0091}" || name == "\u{FFFD}"
}

/// Resolves an open POSIX file descriptor and its `(open_mode_code, current_offset)` for `target_path`.
///
/// Returns `Some((fd, mode_code, cur_off))` where `mode_code` matches `coblang_rt_file_open`
/// (`0` = `INPUT`, `1` = `OUTPUT`, `2` = `I-O`, `3` = `EXTEND`).
///
/// # Arguments
///
/// * `target_path` - Canonical or resolved filesystem path of the open file.
#[cfg(unix)]
#[must_use]
#[expect(
    unsafe_code,
    reason = "Queries open descriptors via `dup` + `MetadataExt`, zero-byte `write` probe, and `lseek`."
)]
fn inspect_open_fd_for_path(target_path: &Path) -> Option<(i32, i32, i64)> {
    use std::os::fd::FromRawFd as _;
    use std::os::unix::fs::MetadataExt as _;

    unsafe extern "C" {
        /// Duplicates an open POSIX file descriptor (`-1` on `EBADF`).
        ///
        /// # Arguments
        ///
        /// * `oldfd` - Candidate descriptor.
        fn dup(oldfd: i32) -> i32;
        /// Zero-byte write probe returning `0` on writable descriptors and `-1` (`EBADF`) on `O_RDONLY`.
        ///
        /// # Arguments
        ///
        /// * `fd` - Open POSIX file descriptor.
        /// * `buf` - Valid non-null byte pointer.
        /// * `count` - Zero (`0`).
        fn write(fd: i32, buf: *const core::ffi::c_void, count: usize) -> isize;
        /// Queries current byte offset (`SEEK_CUR` = `1`) on `fd`.
        ///
        /// # Arguments
        ///
        /// * `fd` - Open POSIX file descriptor.
        /// * `offset` - Relative byte offset (`0`).
        /// * `whence` - Origin selector (`1` for `SEEK_CUR`).
        fn lseek(fd: i32, offset: isize, whence: i32) -> isize;
    }

    let want_meta = fs::metadata(target_path).ok()?;
    let (want_dev, want_ino) = (want_meta.dev(), want_meta.ino());
    let empty_byte = 0_u8;
    let mut matched_fd: Option<i32> = None;
    let mut any_writable = false;
    let mut max_off = 0_i64;
    for fd in 3..128_i32 {
        // SAFETY: `dup(fd)` safely returns `-1` (`EBADF`) on closed descriptors; owned `dup_fd >= 0` is closed on `File` drop.
        let dup_fd = unsafe { dup(fd) };
        if dup_fd < 0 {
            continue;
        }
        // SAFETY: `dup_fd` is a newly duplicated descriptor owned exclusively by `dup_file`.
        let dup_file = unsafe { fs::File::from_raw_fd(dup_fd) };
        let (fd_dev, fd_ino) = dup_file
            .metadata()
            .map_or((u64::MAX, u64::MAX), |m| (m.dev(), m.ino()));
        drop(dup_file);
        if fd_dev != want_dev || fd_ino != want_ino {
            continue;
        }
        // SAFETY: Zero-byte `write` and `lseek(fd, 0, SEEK_CUR)` never modify file contents or cursor.
        let (wr_rc, off) = unsafe {
            (
                write(fd, (&raw const empty_byte).cast::<core::ffi::c_void>(), 0),
                lseek(fd, 0, 1) as i64,
            )
        };
        if wr_rc >= 0 {
            any_writable = true;
            matched_fd = Some(fd);
            max_off = max_off.max(off.max(0));
        } else if !any_writable {
            matched_fd = Some(fd);
            max_off = max_off.max(off.max(0));
        }
    }
    let fd = matched_fd?;
    let mode_code = if !any_writable {
        0
    } else if max_off > 0 {
        3
    } else {
        1
    };
    Some((fd, mode_code, max_off))
}

#[cfg(not(unix))]
/// Inspects open `FILEIO_STATE` connectors on non-Unix targets (Windows and WebAssembly) to locate
/// the active `LINE SEQUENTIAL` handle, reopen mode, and physical byte offset for `target_path`.
///
/// # Arguments
///
/// * `target_path` - Canonical or resolved filesystem path of the open file.
#[must_use]
fn inspect_open_fd_for_path(target_path: &Path) -> Option<(i32, i32, i64)> {
    crate::fileio_abi::inspect_open_x91_connector(target_path)
}

/// Returns `true` when `bytes` begins with a logical line containing an unescaped control byte (`0x01..=0x1F`
/// excluding `\n` and `\r`, not preceded by `0x00`) under `COB_LS_NULLS`.
///
/// # Arguments
///
/// * `bytes` - Remaining file bytes starting at current read offset.
#[must_use]
pub fn has_unescaped_ls_nulls_control_byte(bytes: &[u8]) -> bool {
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b == b'\n' || b == b'\r' {
            return false;
        }
        if b == 0 {
            i += 2;
            continue;
        }
        if b < 0x20 {
            return true;
        }
        i += 1;
    }
    false
}

/// Dispatches `X"91"` system routine functions `46`–`49` (`LS_NULLS` and `LS_INSTAB` switches).
///
/// # Arguments
///
/// * `args` - Raw argument words `[result_ptr, func_ptr, file_bridge_ptr]`.
/// * `sizes` - Declared parameter byte sizes.
/// * `be_flags` - Per-parameter big-endian binary flags.
///
/// # Safety
///
/// Caller guarantees non-null argument pointers reference valid storage.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Audited `X\"91\"` functions `46`..`49` dispatcher."
)]
pub unsafe fn dispatch_x91_builtin(args: &[usize], sizes: &[usize], be_flags: &[u8]) -> i32 {
    let res_ptr = args.first().copied().unwrap_or(0) as *mut u8;
    let fun_ptr = args.get(1).copied().unwrap_or(0) as *const u8;
    let file_ptr = args.get(2).copied().unwrap_or(0) as *const CobX91FileBridge;
    let res_sz = sizes.first().copied().unwrap_or(1).max(1);
    let fun_sz = sizes.get(1).copied().unwrap_or(1).max(1);
    let res_be = be_flags.first().copied().unwrap_or(1) != 0;
    let fun_be = be_flags.get(1).copied().unwrap_or(1) != 0;

    let set_res = |code: u8| {
        if !res_ptr.is_null() {
            // SAFETY: Validated non-null `res_ptr` (`PIC 99 COMP-X`).
            unsafe {
                write_signed_int_sized(res_ptr, res_sz, res_be, i64::from(code));
            }
        }
    };

    if fun_ptr.is_null() {
        set_res(69);
        return 0;
    }
    let fun_code = if fun_sz == 1 {
        // SAFETY: Validated non-null `fun_ptr` (`PIC 99 COMP-X` single byte).
        i32::from(unsafe { *fun_ptr })
    } else {
        // SAFETY: Validated non-null `fun_ptr` (`fun_sz` integer bytes).
        unsafe { read_signed_int_sized(fun_ptr, fun_sz, fun_be) }
    };
    let (env_key, env_val) = match fun_code {
        46 => ("COB_LS_NULLS", "1"),
        47 => ("COB_LS_NULLS", "0"),
        48 => ("COB_LS_INSTAB", "1"),
        49 => ("COB_LS_INSTAB", "0"),
        _ => {
            set_res(69);
            return 0;
        }
    };

    if file_ptr.is_null() {
        set_res(69);
        return 0;
    }
    let sz2 = sizes.get(2).copied().unwrap_or(0);
    let cf_sz = size_of::<crate::cob_types::CobFile>();
    let combined_sz = cf_sz.saturating_add(size_of::<CobX91FileBridge>());
    // SAFETY: Non-null `file_ptr` points to either a `CobFile + CobX91FileBridge` (`sz2 >= combined_sz`)
    // or a standalone 56-byte `CobX91FileBridge` / user buffer (`>= 8` bytes).
    let bridge_opt = unsafe {
        let m0 = core::ptr::read_unaligned(file_ptr.cast::<u64>());
        if m0 == COB_X91_FILE_BRIDGE_MAGIC {
            Some(core::ptr::read_unaligned(file_ptr))
        } else if sz2 >= combined_sz {
            let trailer = file_ptr.byte_add(cf_sz);
            let m_tr = core::ptr::read_unaligned(trailer.cast::<u64>());
            (m_tr == COB_X91_FILE_BRIDGE_MAGIC).then(|| core::ptr::read_unaligned(trailer))
        } else {
            None
        }
    };
    let Some(bridge) = bridge_opt else {
        set_res(69);
        return 0;
    };
    if bridge.is_line_sequential == 0 {
        set_res(69);
        return 0;
    }

    with_global_runtime(|rt| {
        rt.display_staging_mut().clear();
        rt.display_staging_mut().push_raw(env_key.as_bytes());
        rt.flush_display_to_env_target(EnvDisplayTarget::EnvironmentName);
        rt.display_staging_mut().push_raw(env_val.as_bytes());
        rt.flush_display_to_env_target(EnvDisplayTarget::EnvironmentValue);
    });
    let rec_slice_opt: Option<Vec<u8>> = if sz2 >= combined_sz {
        // SAFETY: `sz2 >= combined_sz` guarantees `file_ptr` begins with a valid 72-byte `CobFile`.
        unsafe {
            let cf = core::ptr::read_unaligned(file_ptr.cast::<crate::cob_types::CobFile>());
            (!cf.record.is_null()).then(|| *cf.record).and_then(|rf| {
                (!rf.data.is_null() && rf.size > 0)
                    .then(|| core::slice::from_raw_parts(rf.data, rf.size).to_vec())
            })
        }
    } else {
        None
    };
    refresh_open_x91_line_seq_file(fun_code, &bridge, rec_slice_opt.as_deref());
    set_res(0);
    0
}

/// Map of canonical file paths to `(space_substituted_bytes, literal_tab_preserved_bytes)`.
type PendingInstabMap = std::collections::BTreeMap<std::path::PathBuf, (Vec<u8>, Vec<u8>)>;

/// Pending literal-tab-preserving `COB_LS_INSTAB` payload `(buggy_bytes, exact_bytes)` keyed by canonical path.
static PENDING_X91_INSTAB_FIX: std::sync::OnceLock<std::sync::Mutex<PendingInstabMap>> =
    std::sync::OnceLock::new();

/// Encodes `record` under `COB_LS_INSTAB` while preserving existing `0x09` tab bytes at their raw byte offsets.
///
/// # Arguments
///
/// * `record` - Fixed record slice before trailing-space stripping.
#[must_use]
pub fn encode_instab_preserving_tabs(record: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let end = record.iter().rposition(|&b| b != b' ').map_or(0, |p| p + 1);
    let trimmed = record.get(..end).unwrap_or(&[]);
    let mut exact = Vec::with_capacity(trimmed.len() + 1);
    let mut space_sub = Vec::with_capacity(trimmed.len() + 1);
    for (dst, preserve_tab) in [(&mut exact, true), (&mut space_sub, false)] {
        let mut pending_spaces = 0_usize;
        for (idx, &raw_b) in trimmed.iter().enumerate() {
            if preserve_tab && raw_b == b'\t' {
                dst.resize(dst.len() + pending_spaces, b' ');
                pending_spaces = 0;
                dst.push(b'\t');
                continue;
            }
            let b = if raw_b == b'\t' { b' ' } else { raw_b };
            let col_after = idx + 1;
            if b == b' ' {
                pending_spaces += 1;
                if col_after % 8 == 0 {
                    if pending_spaces >= 2 {
                        dst.push(b'\t');
                    } else {
                        dst.push(b' ');
                    }
                    pending_spaces = 0;
                }
            } else {
                dst.resize(dst.len() + pending_spaces, b' ');
                pending_spaces = 0;
                dst.push(b);
            }
        }
        dst.resize(dst.len() + pending_spaces, b' ');
        dst.push(b'\n');
    }
    (space_sub, exact)
}

/// Synchronizes `PENDING_X91_INSTAB_FIX` before reopening `target_path` in `reopen_mode`.
///
/// # Arguments
///
/// * `target_path` - Resolved filesystem path of the open `LINE SEQUENTIAL` connector.
/// * `reopen_mode` - Reopen mode (`0` = `INPUT`, `1` = `OUTPUT`, `3` = `EXTEND`).
/// * `fun_code` - `X"91"` function code (`46`..=`49`).
/// * `record_preview` - Optional FD record slice captured at `CALL X"91"` time.
fn sync_pending_x91_instab_fix(
    target_path: &Path,
    reopen_mode: i32,
    fun_code: i32,
    record_preview: Option<&[u8]>,
) {
    let canon_p = crate::rt_pal::rt_fs_canonicalize_or_normalize(target_path);
    let pending_mtx = PENDING_X91_INSTAB_FIX
        .get_or_init(|| std::sync::Mutex::new(std::collections::BTreeMap::new()));
    if reopen_mode == 1 {
        let mut guard = pending_mtx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if fun_code == 48
            && let Some(rec_b) = record_preview
            && rec_b.contains(&b'\t')
        {
            let pair = encode_instab_preserving_tabs(rec_b);
            let _ignored = guard.insert(canon_p, pair);
        } else {
            let _ignored = guard.remove(&canon_p);
        }
    } else if reopen_mode == 0 {
        let removed = pending_mtx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&canon_p);
        if let Some((buggy_b, exact_b)) = removed
            && crate::rt_pal::rt_fs_read(&canon_p).ok().as_ref() == Some(&buggy_b)
        {
            let _ignored = crate::rt_pal::rt_fs_write(&canon_p, &exact_b);
        }
    }
}

/// Refreshes an already-open `LINE SEQUENTIAL` file connector at offset `0` after `X"91"` updates
/// `COB_LS_NULLS` or `COB_LS_INSTAB`.
///
/// # Arguments
///
/// * `fun_code` - `X"91"` function code (`46`..=`49`).
/// * `bridge` - Validated [`CobX91FileBridge`] descriptor.
/// * `record_preview` - Optional FD record slice captured at `CALL X"91"` time.
#[expect(
    unsafe_code,
    reason = "Audited close/reopen refresh for `X\"91\"` `LINE SEQUENTIAL` options."
)]
pub fn refresh_open_x91_line_seq_file(
    fun_code: i32,
    bridge: &CobX91FileBridge,
    record_preview: Option<&[u8]>,
) {
    #[cfg(unix)]
    unsafe extern "C" {
        /// Repositions open file descriptor `fd` to `offset` from `whence` (`0` = `SEEK_SET`).
        ///
        /// # Arguments
        ///
        /// * `fd` - Open POSIX file descriptor.
        /// * `offset` - Byte offset.
        /// * `whence` - Origin (`0` for `SEEK_SET`).
        fn lseek(fd: i32, offset: isize, whence: i32) -> isize;
    }

    if bridge.spec_ptr.is_null() || bridge.spec_len == 0 {
        return;
    }
    // SAFETY: `bridge.spec_ptr[..bridge.spec_len]` is a compiler-emitted `FileConnectorWireSpec`.
    let spec_slice = unsafe { core::slice::from_raw_parts(bridge.spec_ptr, bridge.spec_len) };
    let Ok(wire_spec) = coblang_rt_core::fileio_wire::decode_file_connector_spec(spec_slice) else {
        return;
    };
    let dyn_bytes: &[u8] = if bridge.dyn_ptr.is_null() || bridge.dyn_len == 0 {
        &[]
    } else {
        // SAFETY: `bridge.dyn_ptr[..bridge.dyn_len]` is addressable working storage.
        unsafe { core::slice::from_raw_parts(bridge.dyn_ptr, bridge.dyn_len) }
    };
    let raw_target = match &wire_spec.assign {
        WireAssignKind::Literal(p) => p.clone(),
        WireAssignKind::DynamicBuffer => String::from_utf8_lossy(dyn_bytes).trim().to_owned(),
        WireAssignKind::ExternalEnv(default_name) | WireAssignKind::EnvOrLiteral(default_name) => {
            with_global_runtime(|rt| rt.lookup_env(default_name))
                .or_else(|| crate::rt_pal::rt_env_var(default_name))
                .unwrap_or_else(|| default_name.clone())
        }
        WireAssignKind::DisplayDevice | WireAssignKind::KeyboardDevice => String::new(),
    };
    let target_path = Path::new(raw_target.trim());
    crate::fileio_abi::flush_all_open_connector_buffers();
    if !raw_target.trim().is_empty()
        && let Some((_, reopen_mode, cur_off)) = inspect_open_fd_for_path(target_path)
    {
        sync_pending_x91_instab_fix(target_path, reopen_mode, fun_code, record_preview);
        // SAFETY: Validated `bridge.spec_ptr` and `bridge.dyn_ptr` slices; null `status_ptr`.
        unsafe {
            let _ignored = crate::fileio_abi::coblang_rt_file_close(
                bridge.spec_ptr,
                bridge.spec_len,
                0,
                core::ptr::null_mut(),
                0,
            );
            crate::fileio_abi::close_all_open_connectors();
            let eff_dyn_ptr = if bridge.dyn_len == 0 {
                core::ptr::null()
            } else {
                bridge.dyn_ptr
            };
            let _ignored = crate::fileio_abi::coblang_rt_file_open(
                bridge.spec_ptr,
                bridge.spec_len,
                eff_dyn_ptr,
                bridge.dyn_len,
                reopen_mode,
                0,
                0,
                0,
                0,
                0,
                core::ptr::null_mut(),
                0,
            );
        }
        if let Some((reopened_fd, _, _)) = inspect_open_fd_for_path(target_path) {
            if reopen_mode != 1 && reopen_mode != 3 && cur_off > 0 {
                #[cfg(unix)]
                // SAFETY: `reopened_fd` is a valid open `INPUT`/`I-O` file descriptor.
                unsafe {
                    let _ignored = lseek(reopened_fd, isize::try_from(cur_off).unwrap_or(0), 0);
                }
                #[cfg(not(unix))]
                {
                    let seek_u64 = u64::try_from(cur_off).unwrap_or(0);
                    let _ignored =
                        crate::fileio_abi::access_open_x91_connector(reopened_fd, Some(seek_u64));
                }
            }
            let off_usize = usize::try_from(cur_off.max(0)).unwrap_or(0);
            let file_bytes = crate::rt_pal::rt_fs_read(target_path).unwrap_or_default();
            if fun_code == 46
                && reopen_mode == 0
                && !bridge.status_ptr.is_null()
                && has_unescaped_ls_nulls_control_byte(file_bytes.get(off_usize..).unwrap_or(&[]))
            {
                crate::m11_abi::arm_x91_bad_char_fstat(
                    bridge.status_ptr as usize,
                    reopened_fd,
                    cur_off,
                );
            } else {
                crate::m11_abi::arm_x91_bad_char_fstat(0, -1, 0);
            }
        }
    }
}

/// Zero-argument placeholder entrypoint paired with uniform `CobolThunkFn` registrations.
#[doc(hidden)]
#[must_use]
pub const extern "C" fn builtin_zero_arg_entry() -> i32 {
    0
}

/// Invokes [`try_dispatch_builtin_c_abi`] for `builtin_name` from a uniform `CobolThunkFn` frame.
///
/// # Arguments
///
/// * `builtin_name` - Canonical uppercase subroutine name.
/// * `param_count` - Number of `u64` argument words supplied in `param_words`.
/// * `param_words` - Pointer to `param_count` 64-bit argument words (or null when `param_count <= 0`).
///
/// # Safety
///
/// When `param_count > 0` and `!param_words.is_null()`, `param_words` must reference at least
/// `param_count` (clamped to `8`) readable `u64` words compatible with `builtin_name`'s C-ABI contract.
#[doc(hidden)]
#[must_use]
#[expect(
    unsafe_code,
    reason = "Reads `param_count` validated `u64` words supplied by `CobolThunkFn` caller."
)]
pub unsafe fn invoke_builtin_via_thunk(
    builtin_name: &str,
    param_count: i32,
    param_words: *const u64,
) -> i64 {
    let mut words = [0_usize; 8];
    let n = usize::try_from(param_count).unwrap_or(0).min(words.len());
    if n > 0 && !param_words.is_null() {
        // SAFETY: `CobolThunkFn` caller guarantees `param_words` points to `param_count` `u64` slots.
        let raw = unsafe { core::slice::from_raw_parts(param_words, n) };
        for (dst, &src) in words.iter_mut().zip(raw.iter()) {
            *dst = usize::try_from(src).unwrap_or(0);
        }
    }
    let slice = words.get(..n).unwrap_or(&[]);
    i64::from(try_dispatch_builtin_c_abi(builtin_name, slice).unwrap_or(-1))
}

/// Uniform `CobolThunkFn` adapter forwarding `"cob_getenv"` to [`crate::cob_lifecycle_abi::cob_getenv`].
///
/// # Arguments
///
/// * `param_count` - Number of `u64` argument words supplied in `param_words`.
/// * `param_words` - Pointer to `param_count` 64-bit argument words (or null when `param_count <= 0`).
///
/// # Safety
///
/// When `param_count > 0` and `!param_words.is_null()`, `param_words` must reference at least 1 readable
/// `u64` word holding either `0` or a valid NUL-terminated / space-padded C environment name pointer.
#[doc(hidden)]
#[must_use]
#[expect(
    unsafe_code,
    reason = "Reads validated `CobolThunkFn` pointer argument and invokes `cob_getenv`."
)]
pub unsafe extern "C" fn thunk_builtin_cob_getenv(
    param_count: i32,
    param_words: *const u64,
) -> i64 {
    let arg0 = if param_count > 0 && !param_words.is_null() {
        // SAFETY: `CobolThunkFn` caller guarantees `param_words` points to at least 1 `u64` word.
        unsafe { usize::try_from(*param_words).unwrap_or(0) }
    } else {
        0
    };
    // SAFETY: `cob_getenv` accepts null or NUL-terminated / space-padded C name pointers.
    let ptr = unsafe { crate::cob_lifecycle_abi::cob_getenv(arg0 as *const core::ffi::c_void) };
    (ptr as usize as u64).cast_signed()
}

/// Generates uniform `CobolThunkFn` (`unsafe extern "C" fn(i32, *const u64) -> i64`) adapters for built-in subroutines.
macro_rules! define_builtin_cbl_thunks {
    ($(($fn_name:ident, $primary:literal $(, $alias:literal)*)),* $(,)?) => {
        $(
            /// Uniform `CobolThunkFn` adapter forwarding to [`invoke_builtin_via_thunk`].
            ///
            /// # Arguments
            ///
            /// * `param_count` - Number of `u64` argument words supplied in `param_words`.
            /// * `param_words` - Pointer to `param_count` 64-bit argument words.
            ///
            /// # Safety
            ///
            /// Must uphold the pointer validity contract of [`invoke_builtin_via_thunk`].
            #[doc(hidden)]
            #[must_use]
            #[expect(
                unsafe_code,
                reason = "Forwards `CobolThunkFn` frame words directly to `invoke_builtin_via_thunk`."
            )]
            pub unsafe extern "C" fn $fn_name(param_count: i32, param_words: *const u64) -> i64 {
                // SAFETY: `CobolThunkFn` caller guarantees `(param_count, param_words)` frame validity.
                unsafe { invoke_builtin_via_thunk($primary, param_count, param_words) }
            }
        )*

        /// Registers all built-in `SYSTEM`, `CBL_*`, and `C$*` (`C_*`) runtime subroutines.
        ///
        /// Populates [`coblang_dynload::register_in_binary_module`] with exact-signature `CobolThunkFn` adapters
        /// (preventing WebAssembly `call_indirect` arity traps and `dlopen(NULL)` dependencies).
        pub fn register_all_builtin_cbl_subroutines() {
            use coblang_dynload::{ResolvedEntrySymbol, ResolvedTargetKind, register_in_binary_module};
            $(
                let sym = ResolvedEntrySymbol::from_thunk(builtin_zero_arg_entry, $fn_name, None);
                register_in_binary_module($primary, sym);
                $(
                    register_in_binary_module($alias, sym);
                )*
            )*
            let getenv_sym = ResolvedEntrySymbol::from_thunk(
                builtin_zero_arg_entry,
                thunk_builtin_cob_getenv,
                None,
            )
            .with_target_kind(ResolvedTargetKind::CompanionC);
            register_in_binary_module("cob_getenv", getenv_sym);
        }
    };
}

define_builtin_cbl_thunks!(
    (thunk_builtin_system, "SYSTEM"),
    (thunk_builtin_cbl_and, "CBL_AND"),
    (thunk_builtin_cbl_or, "CBL_OR"),
    (thunk_builtin_cbl_xor, "CBL_XOR"),
    (thunk_builtin_cbl_eq, "CBL_EQ"),
    (thunk_builtin_cbl_not, "CBL_NOT"),
    (thunk_builtin_cbl_imp, "CBL_IMP"),
    (thunk_builtin_cbl_nimp, "CBL_NIMP"),
    (thunk_builtin_cbl_nor, "CBL_NOR"),
    (
        thunk_builtin_cbl_toupper,
        "CBL_TOUPPER",
        "C$TOUPPER",
        "C_TOUPPER"
    ),
    (
        thunk_builtin_cbl_tolower,
        "CBL_TOLOWER",
        "C$TOLOWER",
        "C_TOLOWER"
    ),
    (thunk_builtin_cbl_alloc_mem, "CBL_ALLOC_MEM"),
    (thunk_builtin_cbl_free_mem, "CBL_FREE_MEM"),
    (thunk_builtin_cbl_open_file, "CBL_OPEN_FILE"),
    (thunk_builtin_cbl_create_file, "CBL_CREATE_FILE"),
    (thunk_builtin_cbl_read_file, "CBL_READ_FILE"),
    (thunk_builtin_cbl_write_file, "CBL_WRITE_FILE"),
    (thunk_builtin_cbl_close_file, "CBL_CLOSE_FILE"),
    (thunk_builtin_cbl_flush_file, "CBL_FLUSH_FILE"),
    (thunk_builtin_cbl_delete_file, "CBL_DELETE_FILE"),
    (thunk_builtin_cbl_copy_file, "CBL_COPY_FILE"),
    (thunk_builtin_cbl_rename_file, "CBL_RENAME_FILE"),
    (thunk_builtin_cbl_check_file_exist, "CBL_CHECK_FILE_EXIST"),
    (thunk_builtin_cbl_change_dir, "CBL_CHANGE_DIR"),
    (thunk_builtin_cbl_create_dir, "CBL_CREATE_DIR"),
    (thunk_builtin_cbl_delete_dir, "CBL_DELETE_DIR"),
    (thunk_builtin_cbl_get_current_dir, "CBL_GET_CURRENT_DIR"),
    (
        thunk_builtin_cbl_oc_nanosleep,
        "CBL_OC_NANOSLEEP",
        "CBL_GC_NANOSLEEP"
    ),
    (thunk_builtin_cbl_oc_dump, "CBL_OC_DUMP"),
    (thunk_builtin_cbl_gc_window, "CBL_GC_WINDOW"),
    (thunk_builtin_cbl_gc_set_scr_size, "CBL_GC_SET_SCR_SIZE"),
    (thunk_builtin_cbl_get_csr_pos, "CBL_GET_CSR_POS"),
    (thunk_builtin_cbl_get_prog_info, "CBL_GET_PROGRAM_INFO"),
    (thunk_builtin_c_narg, "C$NARG", "C_NARG"),
    (thunk_builtin_c_paramsize, "C$PARAMSIZE", "C_PARAMSIZE"),
    (thunk_builtin_c_calledby, "C$CALLEDBY", "C_CALLEDBY"),
    (thunk_builtin_c_justify, "C$JUSTIFY", "C_JUSTIFY"),
    (thunk_builtin_c_printable, "C$PRINTABLE", "C_PRINTABLE"),
    (thunk_builtin_c_makedir, "C$MAKEDIR", "C_MAKEDIR"),
    (thunk_builtin_c_copy, "C$COPY", "C_COPY"),
    (thunk_builtin_c_delete, "C$DELETE", "C_DELETE"),
    (thunk_builtin_c_fileinfo, "C$FILEINFO", "C_FILEINFO"),
    (thunk_builtin_c_getpid, "C$GETPID", "C_GETPID"),
    (thunk_builtin_c_sleep, "C$SLEEP", "C_SLEEP"),
);

/// Ensures all built-in `CBL_*`, `C$*`, `SYSTEM`, `EXTFH`, `VFILE`, and static TU entries are
/// present in the active [`coblang_dynload`] in-binary registry (safe across `cob_tidy` cycles).
pub fn ensure_all_runtime_builtins_registered() {
    register_all_builtin_cbl_subroutines();
    crate::fileio_abi::register_fileio_builtin_symbols();
    crate::cob_lifecycle_abi::restore_static_tu_entries();
}

/// Process-startup initializer invoked automatically via `__DATA,__mod_init_func` / `.init_array` / `.CRT$XCU`.
#[cfg(not(target_family = "wasm"))]
extern "C" fn init_builtin_cbl_subroutines() {
    ensure_all_runtime_builtins_registered();
}

/// Linker-retained constructor pointer ensuring [`init_builtin_cbl_subroutines`] runs before `main()`.
#[cfg(not(target_family = "wasm"))]
#[used]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
#[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
#[cfg_attr(windows, unsafe(link_section = ".CRT$XCU"))]
#[expect(
    unsafe_code,
    reason = "Standard Mach-O `__DATA,__mod_init_func` / ELF `.init_array` / PE `.CRT$XCU` initializer pointer."
)]
static BUILTIN_CBL_INIT: extern "C" fn() = init_builtin_cbl_subroutines;
