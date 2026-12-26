//! Cohesive `move_and_display_abi` submodule for `field_abi`.

use super::{DISPLAY_UPON_STREAMS, DisplayUponStreams};

use coblang_common::{CoblangError, Result};

use coblang_decimal::HighOrderPolicy;

use coblang_rt_core::{
    LineAdvancing, OutputDevice,
    desc_codec::decode_field_spec,
    field_ops::{
        DecimalArithOp, NegZeroPolicy, RuntimeMoveSourceKind, format_non_numeric_error,
        rounding_from_abi_code, runtime_execute_move,
    },
    with_global_runtime,
};

use std::io::{self, Write as _};

use std::sync::Mutex;

/// Audited shared byte-slice boundary guard validated at a C-ABI entrypoint (`len == 0` permits null).
#[repr(transparent)]
#[derive(Debug, Clone, Copy)]
pub struct AbiReadSlice<'a>(
    /// Validated shared byte slice spanning caller memory (or `&[]` when `len == 0`).
    &'a [u8],
);

impl<'a> AbiReadSlice<'a> {
    /// Validates `(ptr, len)` as a shared C-ABI byte slice (`len == 0` permits null `ptr`).
    ///
    /// # Arguments
    ///
    /// * `ptr` - Raw byte pointer passed across the C-ABI boundary.
    /// * `len` - Byte length (`0` returns an empty slice even when `ptr.is_null()`).
    /// * `symbol` - Enclosing C-ABI symbol name for diagnostics.
    /// * `param_name` - Parameter name for diagnostics.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::AbiNullOrInvalidPointer`] when `len > 0 && ptr.is_null()`.
    ///
    /// # Safety
    ///
    /// When `len > 0` and `!ptr.is_null()`, `ptr` must reference `len` initialized readable bytes for `'a`.
    #[expect(
        unsafe_code,
        reason = "Audited shared-slice boundary guard constructor at C-ABI boundary."
    )]
    pub const unsafe fn from_raw(
        ptr: *const u8,
        len: usize,
        symbol: &'static str,
        param_name: &'static str,
    ) -> Result<Self> {
        if len == 0 {
            return Ok(Self(&[]));
        }
        if ptr.is_null() {
            return Err(CoblangError::AbiNullOrInvalidPointer { symbol, param_name });
        }
        // SAFETY: Caller guarantees non-null `ptr` references `len` readable bytes for `'a`.
        Ok(Self(unsafe { core::slice::from_raw_parts(ptr, len) }))
    }

    /// Returns the underlying validated `&'a [u8]` slice.
    #[must_use]
    pub const fn as_slice(self) -> &'a [u8] {
        self.0
    }
}

/// Audited exclusive mutable byte-slice boundary guard validated at a C-ABI entrypoint (`len == 0` permits null).
#[repr(transparent)]
#[derive(Debug)]
pub struct AbiWriteSlice<'a>(
    /// Validated exclusive mutable byte slice spanning caller memory (or `&mut []` when `len == 0`).
    &'a mut [u8],
);

impl<'a> AbiWriteSlice<'a> {
    /// Validates `(ptr, len)` as an exclusive mutable C-ABI byte slice (`len == 0` permits null `ptr`).
    ///
    /// # Arguments
    ///
    /// * `ptr` - Mutable raw byte pointer passed across the C-ABI boundary.
    /// * `len` - Byte length (`0` returns an empty mutable slice even when `ptr.is_null()`).
    /// * `symbol` - Enclosing C-ABI symbol name for diagnostics.
    /// * `param_name` - Parameter name for diagnostics.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::AbiNullOrInvalidPointer`] when `len > 0 && ptr.is_null()`.
    ///
    /// # Safety
    ///
    /// When `len > 0` and `!ptr.is_null()`, `ptr` must exclusively reference `len` writable bytes for `'a`.
    #[expect(
        unsafe_code,
        reason = "Audited mutable-slice boundary guard constructor at C-ABI boundary."
    )]
    pub const unsafe fn from_raw(
        ptr: *mut u8,
        len: usize,
        symbol: &'static str,
        param_name: &'static str,
    ) -> Result<Self> {
        if len == 0 {
            return Ok(Self(&mut []));
        }
        if ptr.is_null() {
            return Err(CoblangError::AbiNullOrInvalidPointer { symbol, param_name });
        }
        // SAFETY: Caller guarantees non-null `ptr` exclusively references `len` writable bytes for `'a`.
        Ok(Self(unsafe { core::slice::from_raw_parts_mut(ptr, len) }))
    }

    /// Consumes the guard and returns the underlying `&'a mut [u8]` slice.
    #[must_use]
    pub const fn into_mut_slice(self) -> &'a mut [u8] {
        self.0
    }
}

/// Validates `(ptr, len)` as a shared byte slice (`len == 0` permits null `ptr`).
///
/// # Arguments
///
/// * `ptr` - Raw byte pointer.
/// * `len` - Byte count.
/// * `symbol` - Enclosing C-ABI symbol name.
/// * `param_name` - Parameter name for error diagnostics.
///
/// # Errors
///
/// Returns [`CoblangError::AbiNullOrInvalidPointer`] if `len > 0 && ptr.is_null()`.
///
/// # Safety
///
/// When `len > 0` and `!ptr.is_null()`, `ptr` must point to `len` initialized readable bytes.
#[expect(
    unsafe_code,
    reason = "Delegates shared-slice validation to `AbiReadSlice::from_raw`."
)]
pub unsafe fn read_raw_slice<'a>(
    ptr: *const u8,
    len: usize,
    symbol: &'static str,
    param_name: &'static str,
) -> Result<&'a [u8]> {
    // SAFETY: Forwarded directly from caller preconditions.
    unsafe { AbiReadSlice::from_raw(ptr, len, symbol, param_name) }.map(AbiReadSlice::as_slice)
}

/// Validates `(ptr, len)` as an exclusive mutable byte slice (`len == 0` permits null `ptr`).
///
/// # Arguments
///
/// * `ptr` - Mutable raw byte pointer.
/// * `len` - Byte count.
/// * `symbol` - Enclosing C-ABI symbol name.
/// * `param_name` - Parameter name for error diagnostics.
///
/// # Errors
///
/// Returns [`CoblangError::AbiNullOrInvalidPointer`] if `len > 0 && ptr.is_null()`.
///
/// # Safety
///
/// When `len > 0` and `!ptr.is_null()`, `ptr` must point to `len` writable bytes with no active aliases.
#[expect(
    unsafe_code,
    reason = "Delegates mutable-slice validation to `AbiWriteSlice::from_raw`."
)]
pub unsafe fn write_raw_slice<'a>(
    ptr: *mut u8,
    len: usize,
    symbol: &'static str,
    param_name: &'static str,
) -> Result<&'a mut [u8]> {
    // SAFETY: Forwarded directly from caller preconditions.
    unsafe { AbiWriteSlice::from_raw(ptr, len, symbol, param_name) }
        .map(AbiWriteSlice::into_mut_slice)
}

/// Fast-paths left-justified ASCII alphanumeric `MOVE` directly across raw buffers (including IBM byte-by-byte overlap).
///
/// # Arguments
///
/// * `kind` - Decoded [`RuntimeMoveSourceKind`].
/// * `move_ibm` - Whether IBM byte-by-byte overlapping `MOVE` semantics are active.
/// * `src_raw` - `(src_ptr, src_len)` raw source slice pair.
/// * `src_spec_raw` - `(src_spec_ptr, src_spec_len)` serialized source descriptor pair.
/// * `dst_raw` - `(dst_ptr, dst_len)` raw destination slice pair.
/// * `dst_spec_raw` - `(dst_spec_ptr, dst_spec_len)` serialized destination descriptor pair.
///
/// # Safety
///
/// Every non-zero-length pointer/length pair must reference valid readable (or writable for `dst_raw`) bytes.
#[expect(
    unsafe_code,
    reason = "Audited fast-path non-overlapping and IBM overlapping raw pointer copy for ASCII alphanumeric MOVE."
)]
pub(super) unsafe fn try_fast_raw_alphanumeric_move(
    kind: RuntimeMoveSourceKind,
    move_ibm: bool,
    src_raw: (*const u8, usize),
    src_spec_raw: (*const u8, usize),
    dst_raw: (*mut u8, usize),
    dst_spec_raw: (*const u8, usize),
) -> bool {
    let (src_ptr, src_len) = src_raw;
    let (src_spec_ptr, src_spec_len) = src_spec_raw;
    let (dst_ptr, dst_len) = dst_raw;
    let (dst_spec_ptr, dst_spec_len) = dst_spec_raw;
    if !dst_ptr.is_null()
        && matches!(
            kind,
            RuntimeMoveSourceKind::Field | RuntimeMoveSourceKind::AlphanumericLiteral
        )
        && (!src_ptr.is_null() || src_len == 0)
        && let Ok(dst_spec) = (
            // SAFETY: Forwarded from caller preconditions (`StaticConst` destination descriptor).
            unsafe {
                read_raw_slice(
                    dst_spec_ptr,
                    dst_spec_len,
                    "coblang_rt_move_desc",
                    "dst_spec_ptr",
                )
            }
        )
        && coblang_rt_core::desc_codec::is_ascii_left_alphanumeric_spec(dst_spec)
    {
        let src_ok = if kind == RuntimeMoveSourceKind::AlphanumericLiteral {
            !move_ibm
        } else {
            // SAFETY: Forwarded from caller preconditions (`StaticConst` source descriptor).
            unsafe {
                read_raw_slice(
                    src_spec_ptr,
                    src_spec_len,
                    "coblang_rt_move_desc",
                    "src_spec_ptr",
                )
            }
            .is_ok_and(coblang_rt_core::desc_codec::is_ascii_alpha_or_group_spec)
        };
        if src_ok {
            let copy_n = src_len.min(dst_len);
            let s_addr = src_ptr.addr();
            let d_addr = dst_ptr.addr();
            let non_overlapping = src_len == 0
                || d_addr >= s_addr.saturating_add(src_len)
                || s_addr >= d_addr.saturating_add(dst_len);
            if !move_ibm && non_overlapping {
                if copy_n > 0 {
                    // SAFETY: `src_ptr` and `dst_ptr` are non-null, valid for `copy_n`, and non-overlapping.
                    unsafe { core::ptr::copy_nonoverlapping(src_ptr, dst_ptr, copy_n) };
                }
                if dst_len > copy_n {
                    // SAFETY: `dst_ptr.add(copy_n)` is valid for `dst_len - copy_n` writable bytes.
                    unsafe { core::ptr::write_bytes(dst_ptr.add(copy_n), b' ', dst_len - copy_n) };
                }
                return true;
            }
            if move_ibm && d_addr > s_addr && d_addr < s_addr.saturating_add(copy_n) {
                for i in 0..copy_n {
                    // SAFETY: `i < src_len` and `i < dst_len` within overlapping shared storage buffer.
                    unsafe { *dst_ptr.add(i) = *src_ptr.add(i) };
                }
                for i in copy_n..dst_len {
                    // SAFETY: `i < dst_len` within destination slice.
                    unsafe { *dst_ptr.add(i) = b' ' };
                }
                return true;
            }
        }
    }
    false
}

/// Emits the `GnuCOBOL` `-debug` incompatible-numeric-data diagnostic, closes open files, and aborts or returns `1`.
///
/// # Arguments
///
/// * `src_snap` - Snapshot of offending source field bytes.
/// * `src_spec` - Serialized source `RuntimeFieldSpec`.
/// * `src_addr` - Source buffer address for live symbol-name lookup.
/// * `src_len` - Source buffer byte length.
pub(super) fn abort_on_incompatible_numeric_move(
    src_snap: &[u8],
    src_spec: &[u8],
    src_addr: usize,
    src_len: usize,
) -> i32 {
    let sym_name = crate::cob_lifecycle_abi::lookup_live_symbol_name_by_addr(src_addr, src_len)
        .unwrap_or_else(|| String::from("?"));
    let file_line = crate::m13_abi::current_armed_source_and_line()
        .or_else(crate::cob_lifecycle_abi::current_runtime_file_line)
        .unwrap_or_else(|| String::from("prog.cob:1"));
    let loc_tag = format!("{file_line}\t{sym_name}");
    let diag = format_non_numeric_error(src_snap, src_spec, &loc_tag).unwrap_or_default();
    let _ignored = crate::cob_lifecycle_abi::HostStdoutWriter.flush();
    crate::cob_lifecycle_abi::record_exception_check_diag_text(&diag);
    let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(diag.as_bytes());
    crate::fileio_abi::implicit_close_open_files_with_warning(&file_line);
    let reason = diag
        .split_once(": error: ")
        .map_or("incompatible numeric data", |(_, r)| r.trim_end());
    crate::m13_abi::emit_runtime_abort_dump(reason);
    let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
    with_global_runtime(|rt| {
        rt.record_exception("EC-DATA-INCOMPATIBLE");
        rt.set_return_code(1);
    });
    crate::m11_abi::free_all_tracked_heap_blocks();
    if crate::cob_lifecycle_abi::with_c_abi_state(|st| st.stop_run_exit_enabled) {
        crate::exit_process_flushing_coverage(1);
    }
    1
}

/// Overlap-safe C-ABI `MOVE` entrypoint supporting all 28 COBOL `USAGE`s, `PICTURE` editing, and de-editing.
///
/// Returns `0` on success or `-1` on null-pointer / descriptor error.
///
/// # Arguments
///
/// * `src_kind` - [`RuntimeMoveSourceKind`] integer code (`0..=9`).
/// * `src_ptr` - Source payload bytes.
/// * `src_len` - Byte length of `src_ptr`.
/// * `src_spec_ptr` - Serialized source `RuntimeFieldSpec` (`null` when `src_spec_len == 0`).
/// * `src_spec_len` - Byte length of `src_spec_ptr`.
/// * `dst_ptr` - Mutable destination storage bytes (may alias `src_ptr`!).
/// * `dst_len` - Byte length of `dst_ptr`.
/// * `dst_spec_ptr` - Serialized destination `RuntimeFieldSpec`.
/// * `dst_spec_len` - Byte length of `dst_spec_ptr`.
///
/// # Safety
///
/// Every non-zero-length pointer/length pair must reference valid readable (or writable for `dst_ptr`) bytes.
#[expect(unsafe_code, reason = "Audited clean-room `MOVE` C-ABI entrypoint.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_move_desc(
    src_kind: i32,
    src_ptr: *const u8,
    src_len: usize,
    src_spec_ptr: *const u8,
    src_spec_len: usize,
    dst_ptr: *mut u8,
    dst_len: usize,
    dst_spec_ptr: *const u8,
    dst_spec_len: usize,
) -> i32 {
    let move_ibm = (src_kind & 0x100) != 0;
    let kind = RuntimeMoveSourceKind::from_abi_code(src_kind & 0xFF);
    // SAFETY: Forwarded from caller preconditions.
    if unsafe {
        try_fast_raw_alphanumeric_move(
            kind,
            move_ibm,
            (src_ptr, src_len),
            (src_spec_ptr, src_spec_len),
            (dst_ptr, dst_len),
            (dst_spec_ptr, dst_spec_len),
        )
    } {
        return 0;
    }
    // Snapshot `src` before creating `&mut` over `dst_ptr` so aliasing `REDEFINES` moves are UB-free,
    // using an inline 64-byte stack buffer for common scalars/strings to avoid heap allocation.
    let mut stack_src = [0_u8; 64];
    let mut heap_src = Vec::new();
    // SAFETY: Forwarded from caller preconditions; shared borrow ends immediately after copying.
    let Ok(raw_src) =
        (unsafe { read_raw_slice(src_ptr, src_len, "coblang_rt_move_desc", "src_ptr") })
    else {
        return -1;
    };
    let src_snap: &[u8] = stack_src.get_mut(..raw_src.len()).map_or_else(
        || {
            heap_src = raw_src.to_vec();
            heap_src.as_slice()
        },
        |slot| {
            slot.copy_from_slice(raw_src);
            &*slot
        },
    );
    // SAFETY: Forwarded from caller preconditions (`StaticConst` descriptor cannot alias `dst_ptr`).
    let Ok(src_spec) = (unsafe {
        read_raw_slice(
            src_spec_ptr,
            src_spec_len,
            "coblang_rt_move_desc",
            "src_spec_ptr",
        )
    }) else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions (`StaticConst` descriptor cannot alias `dst_ptr`).
    let Ok(dst_spec) = (unsafe {
        read_raw_slice(
            dst_spec_ptr,
            dst_spec_len,
            "coblang_rt_move_desc",
            "dst_spec_ptr",
        )
    }) else {
        return -1;
    };
    // SAFETY: Shared `src_ptr` borrow ended above; `dst_ptr` is now exclusively borrowed.
    let Ok(dst_slice) =
        (unsafe { write_raw_slice(dst_ptr, dst_len, "coblang_rt_move_desc", "dst_ptr") })
    else {
        return -1;
    };
    if kind == RuntimeMoveSourceKind::Field
        && !src_ptr.is_null()
        && crate::m13_abi::is_gnu_debug_numeric_check_enabled()
        && matches!(
            decode_field_spec(dst_spec).map(|s| s.desc.ty.category()),
            Ok(coblang_hir::DataCategory::Numeric | coblang_hir::DataCategory::NumericEdited)
        )
        && format_non_numeric_error(src_snap, src_spec, "prog.cob:1\t?").is_some()
    {
        return abort_on_incompatible_numeric_move(src_snap, src_spec, src_ptr.addr(), src_len);
    }
    if runtime_execute_move(kind, src_snap, src_spec, dst_slice, dst_spec).is_ok() {
        0
    } else {
        -1
    }
}

/// Clears the run-unit `DISPLAY` staging buffer before appending operands.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `DISPLAY` begin C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_disp_begin() {
    with_global_runtime(|rt| rt.display_staging_mut().clear());
}

/// Appends raw literal or alphanumeric slice bytes to the active `DISPLAY` staging buffer.
///
/// # Arguments
///
/// * `ptr` - Raw byte buffer.
/// * `len` - Byte length of `ptr`.
///
/// # Safety
///
/// When `len > 0`, `ptr` must reference `len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `DISPLAY` raw-bytes C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_disp_push_raw(ptr: *const u8, len: usize) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(bytes) = (unsafe { read_raw_slice(ptr, len, "coblang_rt_disp_push_raw", "ptr") }) else {
        return -1;
    };
    with_global_runtime(|rt| rt.display_staging_mut().push_raw(bytes));
    0
}

/// Formats a typed COBOL field and appends it to the active `DISPLAY` staging buffer.
///
/// # Arguments
///
/// * `ptr` - Stored field bytes.
/// * `len` - Byte length of `ptr`.
/// * `spec_ptr` - Serialized `RuntimeFieldSpec` bytes.
/// * `spec_len` - Byte length of `spec_ptr`.
///
/// # Safety
///
/// Non-zero-length `(ptr, len)` and `(spec_ptr, spec_len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `DISPLAY` typed-field C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_disp_push_field(
    ptr: *const u8,
    len: usize,
    spec_ptr: *const u8,
    spec_len: usize,
) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(bytes) = (unsafe { read_raw_slice(ptr, len, "coblang_rt_disp_push_field", "ptr") })
    else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(spec) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_disp_push_field", "spec_ptr") })
    else {
        return -1;
    };
    let ok = with_global_runtime(|rt| rt.display_staging_mut().push_field(bytes, spec).is_ok());
    if ok { 0 } else { -1 }
}

/// Appends uppercase `FUNCTION HEX-OF(...)` hex digits of `(ptr, len)` to the `DISPLAY` staging buffer.
///
/// # Arguments
///
/// * `ptr` - Raw byte buffer.
/// * `len` - Byte length of `ptr`.
///
/// # Safety
///
/// When `len > 0`, `ptr` must reference `len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `DISPLAY HEX-OF` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_disp_push_hex(ptr: *const u8, len: usize) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(bytes) = (unsafe { read_raw_slice(ptr, len, "coblang_rt_disp_push_hex", "ptr") }) else {
        return -1;
    };
    with_global_runtime(|rt| rt.display_staging_mut().push_hex_of(bytes));
    0
}

/// Returns the process-wide [`DisplayUponStreams`] mutex.
pub(super) fn display_upon_streams() -> &'static Mutex<DisplayUponStreams> {
    DISPLAY_UPON_STREAMS.get_or_init(|| Mutex::new(DisplayUponStreams::default()))
}

/// Closes any open `COB_DISPLAY_PRINT_PIPE` subprocess and resets `SYSPUNCH` run-unit tracking.
pub fn reset_display_upon_streams() {
    let mtx = display_upon_streams();
    let mut guard = mtx
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    #[cfg(not(target_family = "wasm"))]
    if let Some((_, mut child)) = guard.print_pipe.take() {
        drop(child.stdin.take());
        let _ignored = child.wait();
    }
    guard.opened_punch_path = None;
    guard.warned_invalid_punch = false;
}

/// Looks up `key` in `rt` environment overrides first, falling back to `std::env::var`.
///
/// # Arguments
///
/// * `key` - Environment variable name.
pub(super) fn lookup_display_upon_env(key: &str) -> Option<String> {
    with_global_runtime(|rt| rt.lookup_env(key))
        .or_else(|| crate::rt_pal::rt_env_var(key))
        .map(|v| String::from(v.trim()))
        .filter(|v| !v.is_empty())
}

/// Emits the once-per-run-unit `COB_DISPLAY_PUNCH_FILE is invalid` warning to `stderr_out`.
///
/// # Arguments
///
/// * `st` - Active [`DisplayUponStreams`] guard.
/// * `stderr_out` - Error output stream.
pub(super) fn warn_invalid_punch_once(st: &mut DisplayUponStreams, stderr_out: &mut dyn io::Write) {
    if !st.warned_invalid_punch {
        st.warned_invalid_punch = true;
        let prefix = crate::cob_lifecycle_abi::current_runtime_file_line()
            .map_or_else(String::new, |s| format!("{s}: "));
        let _ignored = writeln!(
            stderr_out,
            "libcob: {prefix}warning: COB_DISPLAY_PUNCH_FILE is invalid, output to SYSPUNCH skipped"
        );
        let _ignored = stderr_out.flush();
    }
}

/// Spawns or reuses the persistent `COB_DISPLAY_PRINT_PIPE` child process and writes `payload`.
///
/// # Arguments
///
/// * `pipe_cmd` - Shell command configured in `COB_DISPLAY_PRINT_PIPE`.
/// * `payload` - Formatted `DISPLAY` bytes to pipe into the child's `stdin`.
///
/// # Errors
///
/// Returns `io::Error` if spawning the pipe process or writing/flushing its `stdin` fails.
#[cfg(not(target_family = "wasm"))]
pub(super) fn write_to_print_pipe(pipe_cmd: String, payload: &[u8]) -> io::Result<()> {
    let mtx = display_upon_streams();
    let mut st = mtx
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let needs_spawn = st
        .print_pipe
        .as_ref()
        .is_none_or(|(prev_cmd, _)| *prev_cmd != pipe_cmd);
    let spawn_res = if needs_spawn {
        if let Some((_, mut old)) = st.print_pipe.take() {
            drop(old.stdin.take());
            let _ignored = old.wait();
        }
        #[cfg(windows)]
        let mut cmd = {
            let mut c = std::process::Command::new("cmd");
            let _ignored = c.arg("/C").arg(&pipe_cmd);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = std::process::Command::new("sh");
            let _ignored = c.arg("-c").arg(&pipe_cmd);
            c
        };
        cmd.stdin(std::process::Stdio::piped())
            .spawn()
            .map(|child| {
                st.print_pipe = Some((pipe_cmd, child));
            })
    } else {
        Ok(())
    };
    let out = spawn_res.and_then(|()| {
        st.print_pipe
            .as_mut()
            .and_then(|(_, c)| c.stdin.as_mut())
            .map_or(Ok(()), |stdin| {
                stdin.write_all(payload).and_then(|()| stdin.flush())
            })
    });
    drop(st);
    out
}

/// Routes `payload` to `COB_DISPLAY_PRINT_PIPE`, `COB_DISPLAY_PRINT_FILE`, or `stdout_out`.
///
/// # Arguments
///
/// * `payload` - Formatted `DISPLAY` bytes including any trailing newline.
/// * `stdout_out` - Fallback standard output writer.
///
/// # Errors
///
/// Returns `io::Error` if an underlying filesystem or I/O stream operation fails.
pub(super) fn flush_printer_payload(
    payload: &[u8],
    stdout_out: &mut dyn io::Write,
) -> io::Result<()> {
    #[cfg(target_family = "wasm")]
    if let Some(pipe_cmd) = lookup_display_upon_env("COB_DISPLAY_PRINT_PIPE")
        && let Some((rc, _)) =
            crate::wasm_host_abi::try_wasm_host_rpc_exec(&pipe_cmd, Some(payload), false)
    {
        return if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::other("COB_DISPLAY_PRINT_PIPE failed"))
        };
    }
    #[cfg(not(target_family = "wasm"))]
    if let Some(pipe_cmd) = lookup_display_upon_env("COB_DISPLAY_PRINT_PIPE") {
        return write_to_print_pipe(pipe_cmd, payload);
    }
    if let Some(file_path) = lookup_display_upon_env("COB_DISPLAY_PRINT_FILE") {
        return crate::rt_pal::rt_fs_append(std::path::Path::new(&file_path), payload);
    }
    stdout_out
        .write_all(payload)
        .and_then(|()| stdout_out.flush())
}

/// Routes `payload` to `COB_DISPLAY_PUNCH_FILE` (`SYSPUNCH` / `SYSPCH`), emitting a warning on failure.
///
/// # Arguments
///
/// * `payload` - Formatted `DISPLAY` bytes including any trailing newline.
/// * `stderr_out` - Error stream receiving the invalid `COB_DISPLAY_PUNCH_FILE` warning.
///
/// # Errors
///
/// Returns `io::Error` if an underlying filesystem or I/O stream operation fails.
pub(super) fn flush_syspunch_payload(
    payload: &[u8],
    stderr_out: &mut dyn io::Write,
) -> io::Result<()> {
    let mtx = display_upon_streams();
    let Some(file_path) = lookup_display_upon_env("COB_DISPLAY_PUNCH_FILE") else {
        let mut st = mtx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        warn_invalid_punch_once(&mut st, stderr_out);
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "COB_DISPLAY_PUNCH_FILE unset",
        ));
    };
    let already_opened = mtx
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .opened_punch_path
        .as_deref()
        == Some(file_path.as_str());
    let write_res = if already_opened {
        crate::rt_pal::rt_fs_append(std::path::Path::new(&file_path), payload)
    } else {
        crate::rt_pal::rt_fs_write(std::path::Path::new(&file_path), payload)
    };
    let mut st = mtx
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if write_res.is_err() {
        warn_invalid_punch_once(&mut st, stderr_out);
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "COB_DISPLAY_PUNCH_FILE invalid",
        ));
    }
    st.opened_punch_path = Some(file_path);
    drop(st);
    Ok(())
}

/// Flushes staged `DISPLAY` items to `stdout_out` (`0`), `stderr_out` (`1`), `PRINTER` (`2`), or `SYSPUNCH` (`3`).
///
/// Returns `0` on success or `-1` on I/O failure.
///
/// # Arguments
///
/// * `device` - `0` for `Stdout`, `1` for `Stderr`, `2` for `Printer`, `3` for `Syspunch`.
/// * `advancing` - `0` for `NoAdvancing`, non-zero for `AdvanceLine`.
/// * `stdout_out` - Standard output stream implementation.
/// * `stderr_out` - Standard error stream implementation.
pub fn flush_staged_display_to(
    device: i32,
    advancing: i32,
    stdout_out: &mut dyn io::Write,
    stderr_out: &mut dyn io::Write,
) -> i32 {
    let adv = LineAdvancing::from_abi_code(advancing);
    if crate::wasm_host_abi::is_wasm_fork_replay_io_suppressed() {
        let mut sink = io::sink();
        let _ignored = with_global_runtime(|rt| rt.display_staging_mut().flush_to(adv, &mut sink));
        return 0;
    }
    let res = match OutputDevice::from_abi_code(device) {
        OutputDevice::Stdout => {
            with_global_runtime(|rt| rt.display_staging_mut().flush_to(adv, stdout_out))
        }
        OutputDevice::Stderr => {
            with_global_runtime(|rt| rt.display_staging_mut().flush_to(adv, stderr_out))
        }
        OutputDevice::Printer => {
            let mut payload = Vec::new();
            let stage_res =
                with_global_runtime(|rt| rt.display_staging_mut().flush_to(adv, &mut payload));
            stage_res.and_then(|()| {
                flush_printer_payload(&payload, stdout_out).map_err(CoblangError::from)
            })
        }
        OutputDevice::Syspunch => {
            let mut payload = Vec::new();
            let stage_res =
                with_global_runtime(|rt| rt.display_staging_mut().flush_to(adv, &mut payload));
            stage_res.and_then(|()| {
                flush_syspunch_payload(&payload, stderr_out).map_err(CoblangError::from)
            })
        }
    };
    if res.is_ok() { 0 } else { -1 }
}

/// Flushes staged `DISPLAY` output to `stdout` (`device == 0`) or `stderr` (`device != 0`).
///
/// # Arguments
///
/// * `device` - `0` for `Stdout`, non-zero for `Stderr`.
/// * `advancing` - `0` for `NoAdvancing`, non-zero for `AdvanceLine`.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `DISPLAY` flush C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_disp_flush(device: i32, advancing: i32) -> i32 {
    let mut out = crate::cob_lifecycle_abi::HostStdoutWriter;
    let mut err = crate::cob_lifecycle_abi::HostStderrWriter;
    flush_staged_display_to(device, advancing, &mut out, &mut err)
}

/// Resets the run-unit 38/76-digit `DecimalEvalStack`.
#[expect(
    unsafe_code,
    reason = "Audited clean-room decimal-stack reset C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_dec_begin() {
    with_global_runtime(|rt| rt.decimal_stack_mut().begin());
}

/// Decodes a numeric COBOL field and pushes it onto the run-unit `DecimalEvalStack`.
///
/// # Arguments
///
/// * `ptr` - Stored field bytes.
/// * `len` - Byte length of `ptr`.
/// * `spec_ptr` - Serialized `RuntimeFieldSpec` bytes.
/// * `spec_len` - Byte length of `spec_ptr`.
///
/// # Safety
///
/// Non-zero-length `(ptr, len)` and `(spec_ptr, spec_len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room decimal field push C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_dec_push_field(
    ptr: *const u8,
    len: usize,
    spec_ptr: *const u8,
    spec_len: usize,
) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(bytes) = (unsafe { read_raw_slice(ptr, len, "coblang_rt_dec_push_field", "ptr") })
    else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(spec) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_dec_push_field", "spec_ptr") })
    else {
        return -1;
    };
    let ok = with_global_runtime(|rt| rt.decimal_stack_mut().push_field(bytes, spec).is_ok());
    if ok { 0 } else { -1 }
}

/// Parses an ASCII decimal literal and pushes it onto the run-unit `DecimalEvalStack`.
///
/// # Arguments
///
/// * `ptr` - ASCII decimal bytes (`[+|-]digits[.digits]`).
/// * `len` - Byte length of `ptr`.
///
/// # Safety
///
/// When `len > 0`, `ptr` must reference `len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room decimal ASCII constant push C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_dec_push_ascii(ptr: *const u8, len: usize) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(bytes) = (unsafe { read_raw_slice(ptr, len, "coblang_rt_dec_push_ascii", "ptr") })
    else {
        return -1;
    };
    let ok = with_global_runtime(|rt| rt.decimal_stack_mut().push_ascii(bytes).is_ok());
    if ok { 0 } else { -1 }
}

/// Negates the top value on the run-unit `DecimalEvalStack`.
#[expect(
    unsafe_code,
    reason = "Audited clean-room decimal unary-negate C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_dec_neg() {
    with_global_runtime(|rt| rt.decimal_stack_mut().negate_top());
}

/// Applies a binary arithmetic operator (`low byte`: `0=Add`, `1=Sub`, `2=Mul`, `3=Div`, `4=Pow`;
/// `byte 1`: `0=Default/Active`, `1=IsoStandard`, `2=IsoStandardBinary`, `3=IsoStandardDecimal`) on `DecimalEvalStack`.
///
/// # Arguments
///
/// * `op` - [`DecimalArithOp`] integer opcode (optionally OR'd with `(iso_mode << 8)`).
#[expect(
    unsafe_code,
    reason = "Audited clean-room decimal binary-op C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_dec_binop(op: i32) -> i32 {
    let dop = DecimalArithOp::from_abi_code(op & 0xFF);
    let mode_tag = (op >> 8) & 0xFF;
    let ok = with_global_runtime(|rt| {
        let st = rt.decimal_stack_mut();
        match mode_tag {
            1 => st
                .apply_binop_with_mode(dop, coblang_decimal::ArithmeticDialectMode::IsoStandard)
                .is_ok(),
            2 => st
                .apply_binop_with_mode(
                    dop,
                    coblang_decimal::ArithmeticDialectMode::IsoStandardBinary,
                )
                .is_ok(),
            3 => st
                .apply_binop_with_mode(
                    dop,
                    coblang_decimal::ArithmeticDialectMode::IsoStandardDecimal,
                )
                .is_ok(),
            _ => st.apply_binop(dop).is_ok(),
        }
    });
    if ok { 0 } else { -1 }
}

/// Peeks the top `FixedDecimal` and stores it into `(dst_ptr, dst_len)` with rounding and size-error policy.
///
/// Returns `0` on exact/truncated success, `1` on `SIZE ERROR`, or `-1` on pointer/codec failure.
///
/// # Arguments
///
/// * `dst_ptr` - Mutable destination field bytes.
/// * `dst_len` - Byte length of `dst_ptr`.
/// * `dst_spec_ptr` - Serialized destination `RuntimeFieldSpec`.
/// * `dst_spec_len` - Byte length of `dst_spec_ptr`.
/// * `rounding` - ISO 2023 `RoundingMode` code (`0..=7`).
/// * `flag_overflow` - Non-zero when `ON SIZE ERROR` / `NOT ON SIZE ERROR` is attached (leaves `dst` untouched on overflow).
/// * `neg_zero` - Non-zero to preserve existing `-0` (`'p'`) on unrounded zero store.
///
/// # Safety
///
/// Non-zero `(dst_ptr, dst_len)` must be exclusively writable and `(dst_spec_ptr, dst_spec_len)` readable.
#[expect(
    unsafe_code,
    reason = "Audited clean-room decimal target-store C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_dec_store(
    dst_ptr: *mut u8,
    dst_len: usize,
    dst_spec_ptr: *const u8,
    dst_spec_len: usize,
    rounding: i32,
    flag_overflow: i32,
    neg_zero: i32,
) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(spec) =
        (unsafe { read_raw_slice(dst_spec_ptr, dst_spec_len, "coblang_rt_dec_store", "spec") })
    else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(dst) = (unsafe { write_raw_slice(dst_ptr, dst_len, "coblang_rt_dec_store", "dst_ptr") })
    else {
        return -1;
    };
    let mode = rounding_from_abi_code(rounding);
    let nz = NegZeroPolicy::from_abi_code(neg_zero);
    let res = with_global_runtime(|rt| {
        let ec_size_enabled = {
            let ex = rt.exceptions();
            ex.is_enabled(coblang_rt_core::exceptions::ExceptionCode::EcSizeOverflow)
                || (mode == coblang_decimal::RoundingMode::Prohibited
                    && ex.is_enabled(coblang_rt_core::exceptions::ExceptionCode::EcSizeTruncation))
        };
        let ho = if flag_overflow != 0 || ec_size_enabled {
            HighOrderPolicy::FlagOverflow
        } else {
            HighOrderPolicy::ModuloTruncate
        };
        rt.decimal_stack_mut()
            .store_top_with_cause(dst, spec, mode, ho, nz)
    });
    match res {
        Ok((st, cause)) => {
            if let Some(ec) = coblang_rt_core::exceptions::ExceptionCode::from_size_error(st, cause)
            {
                crate::m13_abi::note_runtime_exception(ec, "", "", flag_overflow == 0);
            }
            i32::from(st.is_error())
        }
        Err(_) => -1,
    }
}

/// Maps a `coblang_decimal::SizeErrorStatus` to its corresponding ISO 2023 `EC-SIZE-*` code.
///
/// # Arguments
///
/// * `st` - Evaluated [`coblang_decimal::SizeErrorStatus`].
#[must_use]
pub const fn map_size_error_to_exception_code(
    st: coblang_decimal::SizeErrorStatus,
) -> Option<coblang_rt_core::exceptions::ExceptionCode> {
    use coblang_decimal::SizeErrorStatus;
    use coblang_rt_core::exceptions::ExceptionCode;
    match st {
        SizeErrorStatus::Exact => None,
        SizeErrorStatus::DivisionByZero => Some(ExceptionCode::EcSizeZeroDivide),
        SizeErrorStatus::InvalidExponent => Some(ExceptionCode::EcSizeExponentiation),
        SizeErrorStatus::Overflowed => Some(ExceptionCode::EcSizeOverflow),
    }
}

/// Pops `(dividend, divisor)` and executes `DIVIDE ... GIVING q [ROUNDED] REMAINDER r`.
///
/// Returns `0` on success, `1` on `SIZE ERROR`, or `-1` on pointer/codec failure.
///
/// # Arguments
///
/// * `q_ptr` - Quotient storage pointer (may alias `r_ptr` safely!).
/// * `q_len` - Byte length of `q_ptr`.
/// * `q_spec_ptr` - Serialized quotient `RuntimeFieldSpec`.
/// * `q_spec_len` - Byte length of `q_spec_ptr`.
/// * `q_rounding` - Quotient `RoundingMode` code (`0..=7`).
/// * `r_ptr` - Remainder storage pointer.
/// * `r_len` - Byte length of `r_ptr`.
/// * `r_spec_ptr` - Serialized remainder `RuntimeFieldSpec`.
/// * `r_spec_len` - Byte length of `r_spec_ptr`.
/// * `flag_overflow` - Non-zero when `ON SIZE ERROR` / `NOT ON SIZE ERROR` is attached.
///
/// # Safety
///
/// All non-zero-length pointer/length pairs must reference valid memory (`q_ptr` and `r_ptr` writable).
#[expect(
    unsafe_code,
    reason = "Audited clean-room `DIVIDE ... REMAINDER` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_dec_div_rem(
    q_ptr: *mut u8,
    q_len: usize,
    q_spec_ptr: *const u8,
    q_spec_len: usize,
    q_rounding: i32,
    r_ptr: *mut u8,
    r_len: usize,
    r_spec_ptr: *const u8,
    r_spec_len: usize,
    flag_overflow: i32,
) -> i32 {
    // Snapshot initial `q` and `r` bytes before mutating so even aliasing `q_ptr == r_ptr` is 100% sound.
    // SAFETY: Shared reads end immediately via `.to_vec()`.
    let Ok(q_init) =
        (unsafe { read_raw_slice(q_ptr.cast_const(), q_len, "coblang_rt_dec_div_rem", "q_ptr") })
            .map(<[u8]>::to_vec)
    else {
        return -1;
    };
    // SAFETY: Shared reads end immediately via `.to_vec()`.
    let Ok(r_init) =
        (unsafe { read_raw_slice(r_ptr.cast_const(), r_len, "coblang_rt_dec_div_rem", "r_ptr") })
            .map(<[u8]>::to_vec)
    else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(q_spec) = (unsafe {
        read_raw_slice(
            q_spec_ptr,
            q_spec_len,
            "coblang_rt_dec_div_rem",
            "q_spec_ptr",
        )
    }) else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(r_spec) = (unsafe {
        read_raw_slice(
            r_spec_ptr,
            r_spec_len,
            "coblang_rt_dec_div_rem",
            "r_spec_ptr",
        )
    }) else {
        return -1;
    };
    let ec_size_overflow_enabled = with_global_runtime(|rt| {
        rt.exceptions()
            .is_enabled(coblang_rt_core::exceptions::ExceptionCode::EcSizeOverflow)
    });
    let ho = if flag_overflow != 0 || ec_size_overflow_enabled {
        HighOrderPolicy::FlagOverflow
    } else {
        HighOrderPolicy::ModuloTruncate
    };
    let q_mode = rounding_from_abi_code(q_rounding);
    let computed = with_global_runtime(|rt| {
        rt.decimal_stack_mut()
            .divide_remainder((&q_init, q_spec, q_mode), (&r_init, r_spec), ho)
    });
    let Ok(outcome) = computed else {
        return -1;
    };
    if let Some(qb) = outcome.quotient_bytes
        && !qb.is_empty()
    {
        // SAFETY: `q_ptr` was validated non-null for `q_len == qb.len()` above; sequential copy avoids aliasing UB.
        unsafe {
            core::ptr::copy_nonoverlapping(qb.as_ptr(), q_ptr, qb.len());
        }
    }
    if let Some(rb) = outcome.remainder_bytes
        && !rb.is_empty()
    {
        // SAFETY: `r_ptr` was validated non-null for `r_len == rb.len()` above; sequential copy avoids aliasing UB.
        unsafe {
            core::ptr::copy_nonoverlapping(rb.as_ptr(), r_ptr, rb.len());
        }
    }
    if let Some(ec) = map_size_error_to_exception_code(outcome.status) {
        crate::m13_abi::note_runtime_exception(ec, "DIVIDE", "", flag_overflow == 0);
    }
    i32::from(outcome.status.is_error())
}
