//! Cohesive `c_dollar_and_x91_part2` submodule for `cob_builtins_abi`.

use super::c_dollar_and_x91::{inspect_open_fd_for_path, sync_pending_x91_instab_fix};

use crate::register_all_builtin_cbl_subroutines;

use super::{CobX91FileBridge, has_unescaped_ls_nulls_control_byte, try_dispatch_builtin_c_abi};

use coblang_rt_core::fileio_wire::WireAssignKind;

use coblang_rt_core::with_global_runtime;

use std::path::Path;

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

/// Ensures all built-in `CBL_*`, `C$*`, `SYSTEM`, `EXTFH`, `VFILE`, and static TU entries are
/// present in the active [`coblang_dynload`] in-binary registry (safe across `cob_tidy` cycles).
pub fn ensure_all_runtime_builtins_registered() {
    register_all_builtin_cbl_subroutines();
    crate::fileio_abi::register_fileio_builtin_symbols();
    crate::cob_lifecycle_abi::restore_static_tu_entries();
}

/// Process-startup initializer invoked automatically via `__DATA,__mod_init_func` / `.init_array` / `.CRT$XCU`.
#[cfg(not(target_family = "wasm"))]
pub(super) extern "C" fn init_builtin_cbl_subroutines() {
    ensure_all_runtime_builtins_registered();
}
