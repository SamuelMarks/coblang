//! Cohesive `call_resolution_abi` submodule for `cob_lifecycle_abi`.

use super::module_frames::{
    is_physical_cancel_enabled, latch_cobol_returning_packet, native_s32_spec_bytes,
};

use super::runtime_context::{c_str_or_empty, read_last_signal_stmt_location};

use super::watch_and_gpi::register_module_symbol_wire;

use super::{
    ActiveModuleFrame, AnyNumericWriteback, CAbiRuntimeState, CallExceptionClause,
    CallerFramePushState, DecodedCallArgs, HostStderrWriter, META_BY_VALUE_COPY_PTR_BIT,
    META_EXPLICIT_ATTR_BIT, ScalarParamAttr, cob_call_params, cob_put_field_str,
    record_signal_stmt_location, run_registered_error_procs, run_registered_exit_procs_once,
    should_exit_on_unhandled_call_error, try_intercept_stop_run_or_fatal, with_c_abi_state,
};

use crate::cob_types::{
    COB_FLAG_BINARY_SWAP, COB_FLAG_HAVE_SIGN, COB_FLAG_JUSTIFIED, COB_FLAG_REAL_BINARY,
    COB_FLAG_SIGN_LEADING, COB_FLAG_SIGN_SEPARATE, COB_TYPE_ALPHANUMERIC, COB_TYPE_GROUP,
    COB_TYPE_NUMERIC_BINARY, COB_TYPE_NUMERIC_DISPLAY, COB_TYPE_NUMERIC_EDITED, CobField,
    CobFieldAttr, cob_attr_to_move_desc, is_numeric_cob_type,
};

use coblang_dynload::canonical_owner_for_target;

use coblang_pic::{decode_numeric_field, format_field_for_display};

use coblang_rt_core::exceptions::ExceptionCode;

use coblang_rt_core::with_global_runtime;

use std::ffi::{CStr, CString, c_char};

use std::io::Write;

use std::sync::atomic::Ordering;

/// Applies selector `-3` (`RETURNING` packet writeback) to caller destination storage.
///
/// # Arguments
///
/// * `payload` - 5-word `[dst_ptr, dst_len, dst_spec_ptr, dst_spec_len, callee_rc]` packet.
///
/// # Safety
///
/// Non-null `payload` must reference 5 readable `u64` words describing valid destination storage.
#[expect(
    unsafe_code,
    reason = "Audited `-3` `RETURNING` packet writeback into validated caller storage."
)]
pub(super) unsafe fn apply_returning_packet_writeback(payload: *mut u64) -> *mut u8 {
    use coblang_rt_core::field_ops::RuntimeMoveSourceKind;

    if payload.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: `-3` passes `[dst_ptr, dst_len, dst_spec_ptr, dst_spec_len, callee_rc]`.
    let &[
        dst_ptr_word,
        dst_len_word,
        dst_spec_ptr_word,
        dst_spec_len_word,
        raw_rc_word,
    ] = unsafe { &*payload.cast::<[u64; 5]>() };
    let dp = usize::try_from(dst_ptr_word).unwrap_or(0);
    let dl = usize::try_from(dst_len_word).unwrap_or(0);
    let dsp = usize::try_from(dst_spec_ptr_word).unwrap_or(0);
    let dsl = usize::try_from(dst_spec_len_word).unwrap_or(0);
    if dp == 0 || dl == 0 {
        return core::ptr::null_mut();
    }
    let (typed_ret, raw64) =
        with_c_abi_state(|st| (st.last_cobol_return.take(), st.last_raw_ret64));
    if let Some((src_bytes, src_spec)) = typed_ret {
        if dsl == 0 || src_spec.is_empty() {
            // SAFETY: `dp` holds `dl` writable bytes (`USAGE POINTER` / raw group).
            unsafe {
                let dst = core::slice::from_raw_parts_mut(dp as *mut u8, dl);
                dst.fill(0);
                for (d, &s) in dst.iter_mut().zip(src_bytes.iter()) {
                    *d = s;
                }
            }
        } else {
            // SAFETY: Validated `src_bytes`, `src_spec`, `dp[..dl]`, and `dsp[..dsl]`.
            let _ignored = unsafe {
                crate::field_abi::coblang_rt_move_desc(
                    RuntimeMoveSourceKind::Field.to_abi_code(),
                    src_bytes.as_ptr(),
                    src_bytes.len(),
                    src_spec.as_ptr(),
                    src_spec.len(),
                    dp as *mut u8,
                    dl,
                    dsp as *const u8,
                    dsl,
                )
            };
        }
    } else if dsl == 0 && matches!(dl, 4 | 8) {
        let ptr_val = if raw64 != 0 { raw64 } else { raw_rc_word };
        if dl == 4 {
            let [b0, b1, b2, b3, ..] = ptr_val.to_le_bytes();
            let ne4 = u32::from_le_bytes([b0, b1, b2, b3]).to_ne_bytes();
            // SAFETY: `dp` points to a 4-byte ILP32 `USAGE POINTER` / `PROGRAM-POINTER` slot.
            unsafe {
                core::ptr::copy_nonoverlapping(ne4.as_ptr(), dp as *mut u8, 4);
            }
        } else {
            let ne8 = ptr_val.to_ne_bytes();
            // SAFETY: `dp` points to an 8-byte `USAGE POINTER` / `PROGRAM-POINTER` slot.
            unsafe {
                core::ptr::copy_nonoverlapping(ne8.as_ptr(), dp as *mut u8, 8);
            }
        }
    } else if dsl > 0 && dsp != 0 {
        let [b0, b1, b2, b3, ..] = raw_rc_word.to_le_bytes();
        let rc_ne = i32::from_le_bytes([b0, b1, b2, b3]).to_ne_bytes();
        let s32_spec = native_s32_spec_bytes();
        // SAFETY: Validated 4-byte `rc_ne` source and `dp[..dl]` destination.
        let _ignored = unsafe {
            crate::field_abi::coblang_rt_move_desc(
                RuntimeMoveSourceKind::Field.to_abi_code(),
                rc_ne.as_ptr(),
                4,
                s32_spec.as_ptr(),
                s32_spec.len(),
                dp as *mut u8,
                dl,
                dsp as *const u8,
                dsl,
            )
        };
    }
    core::ptr::null_mut()
}

/// Dispatches negative-selector internal operations on `coblang_rt_get_call_param`.
///
/// # Arguments
///
/// * `neg_code` - Negative operation selector (`-2`..=`-9`).
/// * `payload` - Operation-specific stack packet or C-string pointer.
///
/// # Safety
///
/// Caller guarantees `payload` matches the selector's stack packet or C-string layout.
#[expect(
    unsafe_code,
    reason = "Audited negative-selector `RETURNING` and location packets."
)]
pub(super) unsafe fn handle_special_call_param_op(neg_code: i64, payload: *mut u64) -> *mut u8 {
    match neg_code {
        // SAFETY: Forwarded from caller `-2` packet contract.
        -2 => unsafe { latch_cobol_returning_packet(payload) },
        // SAFETY: Forwarded from caller `-3` packet contract.
        -3 => unsafe { apply_returning_packet_writeback(payload) },
        -4 => {
            // SAFETY: `-4` passes a nullable NUL-terminated `"<file>:<line>"` C string.
            unsafe { record_special_stmt_location_op(payload) };
            core::ptr::null_mut()
        }
        -5 => {
            crate::m11_abi::poll_armed_x91_bad_char_fstat();
            with_c_abi_state(CAbiRuntimeState::apply_env_stdio_redirections);
            core::ptr::null_mut()
        }
        -6 => {
            if payload.is_null() {
                return core::ptr::null_mut();
            }
            // SAFETY: `-6` passes a 2-word `[param_idx, out_val_i64]` `u64` buffer in `payload`.
            let [idx_ref, out_ref] = unsafe { &mut *payload.cast::<[u64; 2]>() };
            let idx = usize::try_from(*idx_ref).unwrap_or(usize::MAX);
            let val_i64 = decode_active_param_as_i64(idx);
            *out_ref = val_i64.cast_unsigned();
            core::ptr::null_mut()
        }
        -7 => {
            if payload.is_null() {
                return core::ptr::null_mut();
            }
            // SAFETY: `-7` passes a 2-word `[param_idx, out_len]` `u64` buffer in `payload`.
            let [idx_ref, out_len_ref] = unsafe { &mut *payload.cast::<[u64; 2]>() };
            let idx = usize::try_from(*idx_ref).unwrap_or(usize::MAX);
            let (p_addr, p_len) = resolve_active_any_numeric_param(idx);
            *out_len_ref = p_len as u64;
            p_addr as *mut u8
        }
        -8 => {
            if !payload.is_null() {
                // SAFETY: `-8` passes `[wire_ptr, wire_len, addr_table_ptr, addr_count]` as `u64` words.
                let &[w_ptr_u64, w_len_u64, a_ptr_u64, a_cnt_u64] =
                    unsafe { &*payload.cast::<[u64; 4]>() };
                let w_ptr = usize::try_from(w_ptr_u64).unwrap_or(0);
                let w_len = usize::try_from(w_len_u64).unwrap_or(0);
                let a_ptr = usize::try_from(a_ptr_u64).unwrap_or(0);
                let a_cnt = usize::try_from(a_cnt_u64).unwrap_or(0);
                if w_ptr != 0 && w_len > 0 {
                    // SAFETY: Compiler-emitted static const wire descriptor + 64-bit address array.
                    unsafe {
                        register_module_symbol_wire(
                            w_ptr as *const u8,
                            w_len,
                            a_ptr as *const u64,
                            a_cnt,
                        );
                    }
                }
            }
            core::ptr::null_mut()
        }
        -9 => {
            let [b0, b1, b2, b3, ..] = payload.addr().to_le_bytes();
            let code32 = i32::from_le_bytes([b0, b1, b2, b3]);
            with_global_runtime(|rt| rt.set_return_code(code32));
            core::ptr::null_mut()
        }
        -10 => {
            if !payload.is_null() {
                let latched_len = with_c_abi_state(|st| {
                    st.last_cobol_return
                        .take()
                        .map(|(val_bytes, _)| val_bytes.len() as u64)
                });
                if let Some(len_u64) = latched_len {
                    // SAFETY: `-10` passes a 1-word `u64` output slot in `payload`.
                    unsafe { *payload = len_u64 };
                }
            }
            core::ptr::null_mut()
        }
        -11 => {
            if payload.is_null() {
                crate::m13_abi::stage_turn_file_scope(None);
            } else {
                // SAFETY: `-11` passes a NUL-terminated `\t`-separated file-name C string.
                let files_s = unsafe { c_str_or_empty(payload.cast::<c_char>()) };
                crate::m13_abi::stage_turn_file_scope(Some(&files_s));
            }
            core::ptr::null_mut()
        }
        _ => core::ptr::null_mut(),
    }
}

/// Records the `-4` special-call statement location (`"<file>:<line>"`) into signal and C-ABI module state.
///
/// # Arguments
///
/// * `payload` - Nullable pointer to a NUL-terminated `"<file>:<line>"` C string.
///
/// # Safety
///
/// When non-null, `payload` must point to a valid NUL-terminated C string.
#[expect(
    unsafe_code,
    reason = "Audited `-4` C-string statement location decoding."
)]
pub(super) unsafe fn record_special_stmt_location_op(payload: *mut u64) {
    if payload.is_null() {
        return;
    }
    // SAFETY: Caller guarantees non-null `payload` points to a NUL-terminated C string.
    let loc_s = unsafe { c_str_or_empty(payload.cast::<c_char>()) };
    if loc_s.is_empty() {
        return;
    }
    record_signal_stmt_location(&loc_s);
    if let Some((f_part, l_part)) = loc_s.rsplit_once(':')
        && let Ok(ln) = l_part.trim().parse::<u32>()
        && ln > 0
    {
        with_c_abi_state(|st| {
            if let Some(top) = st.module_stack.last_mut() {
                f_part.trim().clone_into(&mut top.source_file);
                top.line = ln;
            }
        });
    }
}

/// Decodes active 0-based parameter `param_idx` as a truncated signed 64-bit integer (`BY VALUE` formal).
///
/// # Arguments
///
/// * `param_idx` - Zero-based parameter index on top `module_stack` frame.
#[must_use]
pub(super) fn decode_active_param_as_i64(param_idx: usize) -> i64 {
    with_c_abi_state(|st| {
        let Some(f) = st.module_stack.last() else {
            return 0;
        };
        if let Some(Some(raw_scalar)) = f.cobol_scalar_by_val.get(param_idx).copied() {
            return raw_scalar.cast_signed();
        }
        let p = f.param_ptrs.get(param_idx).copied().unwrap_or(0);
        let s = f.param_sizes.get(param_idx).copied().unwrap_or(0);
        if s == 0 {
            return p.cast_signed() as i64;
        }
        if p == 0 {
            return 0;
        }
        let Some(sa) = f.param_attrs.get(param_idx).copied() else {
            return p.cast_signed() as i64;
        };
        if sa.field_type == crate::cob_types::COB_TYPE_NUMERIC_FLOAT && s >= 4 {
            #[expect(unsafe_code, reason = "Reads validated 4-byte `COMP-1` parameter.")]
            // SAFETY: Validated non-null `p` with `s >= 4` bytes.
            let b4 = unsafe { *(p as *const [u8; 4]) };
            return truncate_f64_to_i64(f64::from(f32::from_ne_bytes(b4)));
        }
        if sa.field_type == crate::cob_types::COB_TYPE_NUMERIC_DOUBLE && s >= 8 {
            #[expect(unsafe_code, reason = "Reads validated 8-byte `COMP-2` parameter.")]
            // SAFETY: Validated non-null `p` with `s >= 8` bytes.
            let b8 = unsafe { *(p as *const [u8; 8]) };
            return truncate_f64_to_i64(f64::from_ne_bytes(b8));
        }
        if is_numeric_cob_type(sa.field_type) {
            let ca = CobFieldAttr {
                field_type: sa.field_type,
                digits: sa.digits,
                scale: sa.scale,
                flags: sa.flags,
                pic_ptr: core::ptr::null(),
            };
            #[expect(
                unsafe_code,
                reason = "Reads validated numeric parameter slice `p[..s]`."
            )]
            // SAFETY: Validated non-null `p` with `s > 0` bytes.
            let raw_b = unsafe { core::slice::from_raw_parts(p as *const u8, s) };
            let desc = cob_attr_to_move_desc(s, ca);
            if let Ok(fd) = decode_numeric_field(raw_b, &desc) {
                let mut m = fd.mantissa().to_i128().unwrap_or(0);
                for _ in 0..fd.scale().max(0) {
                    m /= 10;
                }
                for _ in 0..(-fd.scale()).max(0) {
                    m = m.saturating_mul(10);
                }
                return i64::try_from(m.clamp(i128::from(i64::MIN), i128::from(i64::MAX)))
                    .unwrap_or(0);
            }
        }
        0
    })
}

/// Resolves active 0-based `ANY NUMERIC` formal parameter `param_idx` into `(display_ptr, byte_len)`.
///
/// # Arguments
///
/// * `param_idx` - Zero-based parameter index on top `module_stack` frame.
#[must_use]
pub(super) fn resolve_active_any_numeric_param(param_idx: usize) -> (usize, usize) {
    with_c_abi_state(|st| {
        let Some(f) = st.module_stack.last_mut() else {
            return (0, 0);
        };
        let p = f.param_ptrs.get(param_idx).copied().unwrap_or(0);
        let s = f.param_sizes.get(param_idx).copied().unwrap_or(0);
        if p == 0 {
            return (0, 0);
        }
        if s == 0 {
            #[expect(
                unsafe_code,
                reason = "Measures C caller NUL-terminated string for `ANY NUMERIC`."
            )]
            // SAFETY: C caller supplied NUL-terminated `char *` at `p`.
            let c_len = unsafe { CStr::from_ptr(p as *const c_char).to_bytes().len() };
            return (p, c_len);
        }
        let Some(sa) = f.param_attrs.get(param_idx).copied() else {
            return (p, s);
        };
        if sa.field_type == COB_TYPE_NUMERIC_DISPLAY
            || sa.field_type == COB_TYPE_NUMERIC_EDITED
            || sa.field_type == COB_TYPE_ALPHANUMERIC
            || sa.field_type == COB_TYPE_GROUP
        {
            return (p, s);
        }
        if let Some(wb) = f
            .any_numeric_writebacks
            .iter()
            .find(|wb| wb.param_idx == param_idx)
            && let Some(existing_buf) = f.owned_by_val_bufs.get(wb.buf_idx)
        {
            return (existing_buf.as_ptr() as usize, existing_buf.len());
        }
        #[expect(
            unsafe_code,
            reason = "Reads validated non-display numeric parameter `p[..s]`."
        )]
        // SAFETY: Validated non-null `p` with `s > 0` bytes.
        let raw_b = unsafe { core::slice::from_raw_parts(p as *const u8, s) };
        let rendered = if sa.field_type == crate::cob_types::COB_TYPE_NUMERIC_FLOAT && s >= 4 {
            let mut b4 = [0_u8; 4];
            b4.copy_from_slice(raw_b.get(..4).unwrap_or(&[0; 4]));
            format!("{}", f32::from_ne_bytes(b4)).into_bytes()
        } else if sa.field_type == crate::cob_types::COB_TYPE_NUMERIC_DOUBLE && s >= 8 {
            let mut b8 = [0_u8; 8];
            b8.copy_from_slice(raw_b.get(..8).unwrap_or(&[0; 8]));
            format!("{}", f64::from_ne_bytes(b8)).into_bytes()
        } else {
            let ca = CobFieldAttr {
                field_type: sa.field_type,
                digits: sa.digits,
                scale: sa.scale,
                flags: sa.flags,
                pic_ptr: core::ptr::null(),
            };
            let desc = cob_attr_to_move_desc(s, ca);
            format_field_for_display(raw_b, &desc).unwrap_or_else(|_| raw_b.to_vec())
        };
        let r_len = rendered.len();
        let boxed = rendered.into_boxed_slice();
        let r_ptr = boxed.as_ptr() as usize;
        let buf_idx = f.owned_by_val_bufs.len();
        f.owned_by_val_bufs.push(boxed);
        let _ignored = f
            .param_ptrs
            .get_mut(param_idx)
            .map(|p_slot| *p_slot = r_ptr);
        let _ignored = f
            .param_sizes
            .get_mut(param_idx)
            .map(|s_slot| *s_slot = r_len);
        if f.param_constants.get(param_idx).copied().unwrap_or(0) == 0 {
            f.any_numeric_writebacks.push(AnyNumericWriteback {
                param_idx,
                orig_ptr: p,
                orig_size: s,
                buf_idx,
            });
        }
        (r_ptr, r_len)
    })
}

/// Writes modified `ANY NUMERIC` display buffers back into `BY REFERENCE` non-display caller fields (`0152`).
///
/// # Arguments
///
/// * `frame` - Exiting [`ActiveModuleFrame`].
pub(super) fn sync_any_numeric_writebacks(frame: &ActiveModuleFrame) {
    for wb in &frame.any_numeric_writebacks {
        let p = wb.orig_ptr;
        let s = wb.orig_size;
        let Some(sa) = frame.param_attrs.get(wb.param_idx).copied() else {
            continue;
        };
        let Some(buf) = frame.owned_by_val_bufs.get(wb.buf_idx) else {
            continue;
        };
        if p == 0 || s == 0 {
            continue;
        }
        let Ok(cstr) = CString::new(buf.as_ref()) else {
            continue;
        };
        let ca = sa.to_cob_attr();
        let fld = CobField {
            size: s,
            data: p as *mut u8,
            attr: &raw const ca,
        };
        #[expect(
            unsafe_code,
            reason = "Writes coerced `ANY NUMERIC` display text back into validated caller numeric storage."
        )]
        // SAFETY: `p[..s]` is caller-supplied writable `BY REFERENCE` storage and `cstr` is NUL-terminated.
        unsafe {
            let _ignored = cob_put_field_str(&raw const fld, cstr.as_ptr());
        }
    }
}

/// Returns the active frame's 0-based `USING` parameter pointer (or null when omitted) and
/// optionally writes its byte length to `*out_size`.
///
/// # Arguments
///
/// * `param_idx` - Zero-based formal parameter index (or negative control selector `-2`..=`-8`).
/// * `out_size` - Optional out-pointer receiving the caller-supplied byte size (or control packet).
///
/// # Safety
///
/// When non-null, `out_size` must point to writable storage for one `u64` (or valid control packet).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_get_call_param` C-ABI symbol with null guard."
)]
pub unsafe extern "C" fn coblang_rt_get_call_param(param_idx: u64, out_size: *mut u64) -> *mut u8 {
    /// Static 1-byte zero buffer backing unpassed root-program `ANY LENGTH` `USING` items (`ANY_LENGTH__7_`).
    static EMPTY_ANY_LEN_BYTE: u8 = 0;

    let signed_idx = param_idx.cast_signed();
    if signed_idx < 0 {
        // SAFETY: Forwarded negative control-selector preconditions.
        return unsafe { handle_special_call_param_op(signed_idx, out_size) };
    }
    let idx_usize = usize::try_from(param_idx).unwrap_or(usize::MAX);
    let want_c_strlen = if out_size.is_null() {
        false
    } else {
        // SAFETY: Validated non-null `out_size`.
        unsafe { *out_size == u64::MAX }
    };
    let (ptr_word, mut sz) = with_c_abi_state(|st| {
        st.module_stack.last_mut().map_or_else(
            || {
                let root_p = usize::from(want_c_strlen) * (&raw const EMPTY_ANY_LEN_BYTE).addr();
                (root_p, 0)
            },
            |f| {
                if let Some(Some(raw_scalar)) = f.cobol_scalar_by_val.get(idx_usize).copied() {
                    return (u64_to_target_usize(raw_scalar), 0);
                }
                let p = f.param_ptrs.get(idx_usize).copied().unwrap_or(0);
                let mut s = f.param_sizes.get(idx_usize).copied().unwrap_or(0);
                if want_c_strlen && p == 0 && s == 0 && idx_usize < f.param_ptrs.len() {
                    s = 1;
                    let _ignored = f.param_sizes.get_mut(idx_usize).map(|sz_mut| *sz_mut = 1);
                }
                (p, s)
            },
        )
    });
    if want_c_strlen && sz == 0 && ptr_word != 0 {
        // SAFETY: `want_c_strlen` sentinel marks an `ANY LENGTH` formal called directly from C (`char *`).
        sz = unsafe { CStr::from_ptr(ptr_word as *const c_char).to_bytes().len() };
    }
    if !out_size.is_null() {
        // SAFETY: Validated non-null `out_size`.
        unsafe {
            *out_size = sz as u64;
        }
    }
    ptr_word as *mut u8
}

/// Returns the active subprogram's parameter count (`NUMBER-OF-CALL-PARAMETERS`), or CLI `argc - 1` at root.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_current_narg` C-ABI symbol."
)]
pub extern "C" fn coblang_rt_current_narg() -> i32 {
    with_c_abi_state(|st| {
        st.module_stack.last().map_or_else(
            || {
                if st.is_c_host_active() {
                    cob_call_params.load(Ordering::SeqCst)
                } else {
                    with_global_runtime(|rt| {
                        i32::try_from(rt.args().len().saturating_sub(1)).unwrap_or(0)
                    })
                }
            },
            |top| i32::try_from(top.param_ptrs.len()).unwrap_or(0),
        )
    })
}

/// Queries the active `MODULE-ID` name from `m12_abi` (trimmed) if available.
#[must_use]
pub fn current_m12_module_id() -> Option<String> {
    let (_, mod_id) = crate::m12_abi::current_module_source_and_id();
    let trimmed = mod_id.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Queries the active `MODULE-CALLER-ID` name from `m12_abi` (trimmed) if available.
#[must_use]
pub fn current_m12_caller_id() -> Option<String> {
    let caller_id = crate::m12_abi::current_module_caller_id();
    let trimmed = caller_id.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Formats active `"<file>:<line>"` location from `module_stack` or `rt.exceptions()` when available.
#[must_use]
pub fn current_runtime_file_line() -> Option<String> {
    if let Some(stack_loc) = with_c_abi_state(|st| {
        st.module_stack.iter().rev().find_map(|f| {
            if !f.source_file.is_empty() && f.line > 0 {
                Some(format!("{}:{}", f.source_file, f.line))
            } else {
                None
            }
        })
    }) {
        return Some(stack_loc);
    }
    if let Some(armed_loc) = crate::m13_abi::current_armed_source_and_line() {
        return Some(armed_loc);
    }
    let (m12_src, _) = crate::m12_abi::current_module_source_and_id();
    let src_trim = m12_src.trim();
    let last_loc = with_global_runtime(|rt| rt.exceptions().exception_location().to_owned());
    let line_part = last_loc
        .rsplit_once(';')
        .map_or(last_loc.as_str(), |(_, r)| r);
    if !last_loc.is_empty()
        && let Ok(line_no) = line_part.trim().parse::<u32>()
        && line_no > 0
        && !src_trim.is_empty()
    {
        return Some(format!("{src_trim}:{line_no}"));
    }
    read_last_signal_stmt_location()
}

/// Copies 1-based CLI argument `idx1_based` into `buf[..cap]` (`PROCEDURE DIVISION CHAINING`).
///
/// Returns the copied byte count, `-1` when argument `idx1_based` was not supplied, or exits
/// with status `1` if a `CHAINING` program was invoked via `CALL`.
///
/// # Arguments
///
/// * `idx1_based` - One-based command-line argument index (`1 == argv[1]`).
/// * `buf` - Destination `WORKING-STORAGE` buffer.
/// * `cap` - Byte capacity of `buf`.
///
/// # Safety
///
/// When `cap > 0`, non-null `buf` must point to `cap` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_copy_cli_arg` C-ABI symbol with null guard."
)]
pub unsafe extern "C" fn coblang_rt_copy_cli_arg(
    idx1_based: usize,
    buf: *mut u8,
    cap: usize,
) -> i64 {
    let called_as_subprogram = with_global_runtime(|rt| rt.call_depth() > 0)
        || with_c_abi_state(|st| !st.module_stack.is_empty());
    if called_as_subprogram {
        let loc_opt = current_runtime_file_line();
        if let Some(loc) = loc_opt {
            let _ignored = writeln!(
                HostStderrWriter,
                "libcob: {loc}: error: CALL of program with CHAINING clause"
            );
        } else {
            let _ignored = writeln!(
                HostStderrWriter,
                "libcob: error: CALL of program with CHAINING clause"
            );
        }
        let _ignored = HostStderrWriter.flush();
        if should_exit_on_unhandled_call_error() {
            crate::exit_process_flushing_coverage(1);
        }
        return -1;
    }

    let Some(arg_str) = with_global_runtime(|rt| rt.args().get(idx1_based).cloned()) else {
        return -1;
    };
    let n = arg_str.len().min(cap);
    if cap > 0 && !buf.is_null() {
        // SAFETY: Validated non-null `buf` and `cap > 0`; fills trailing bytes with ASCII spaces.
        unsafe {
            core::slice::from_raw_parts_mut(buf, cap).fill(b' ');
            if n > 0 {
                core::ptr::copy_nonoverlapping(arg_str.as_ptr(), buf, n);
            }
        }
    }
    i64::try_from(n).unwrap_or(0)
}

/// Checks whether `target_name`'s canonical owner is active on the COBOL call stack (`EC-PROGRAM-CANCEL-ACTIVE`).
///
/// # Arguments
///
/// * `target_name` - Candidate program or `ENTRY` identifier being cancelled.
#[must_use]
pub fn is_program_currently_active(target_name: &str) -> bool {
    let target_owner = canonical_owner_for_target(target_name);
    if target_owner.is_empty() {
        return false;
    }
    if let Some(cur_mod) = current_m12_module_id()
        && canonical_owner_for_target(&cur_mod) == target_owner
    {
        return true;
    }
    if let Some(caller_mod) = current_m12_caller_id()
        && canonical_owner_for_target(&caller_mod) == target_owner
    {
        return true;
    }
    with_c_abi_state(|st| {
        st.module_stack.iter().any(|f| {
            !f.module_name.is_empty() && canonical_owner_for_target(&f.module_name) == target_owner
        })
    })
}

/// Emits a fatal unhandled runtime exception message and terminates (or raises when checking enabled).
///
/// # Arguments
///
/// * `ec` - Unhandled [`ExceptionCode`] condition.
pub(super) fn report_unhandled_fatal_ec(ec: ExceptionCode) {
    let enabled = with_global_runtime(|rt| {
        let on = rt.exceptions().is_enabled(ec);
        rt.exceptions_mut().raise_code(ec);
        on
    });
    if enabled {
        return;
    }
    let loc_opt = current_runtime_file_line();
    let ec_name = ec.cobol_name();
    if let Some(loc) = loc_opt {
        let _ignored = writeln!(
            HostStderrWriter,
            "libcob: {loc}: error: unhandled fatal exception code: {ec_name}"
        );
    } else {
        let _ignored = writeln!(
            HostStderrWriter,
            "libcob: error: unhandled fatal exception code: {ec_name}"
        );
    }
    let _ignored = HostStderrWriter.flush();
    try_intercept_stop_run_or_fatal(Some(1));
    run_registered_exit_procs_once();
    if should_exit_on_unhandled_call_error() {
        crate::exit_process_flushing_coverage(1);
    }
}

/// Executes COBOL `CANCEL` on raw byte slice `name_ptr[..name_len]`.
///
/// # Arguments
///
/// * `name_ptr` - Target module name byte buffer.
/// * `name_len` - Byte length of `name_ptr`.
///
/// # Safety
///
/// When `name_len > 0`, non-null `name_ptr` must reference `name_len` readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_cancel_by_slice` C-ABI symbol with null guard."
)]
pub unsafe extern "C" fn coblang_rt_cancel_by_slice(name_ptr: *const u8, name_len: usize) {
    if name_len == 0 || name_ptr.is_null() {
        return;
    }
    // SAFETY: Validated non-null `name_ptr` and `name_len > 0`.
    let raw = unsafe { core::slice::from_raw_parts(name_ptr, name_len) };
    let nul_cut = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let head = raw.get(..nul_cut).unwrap_or(&[]);
    let trimmed = String::from_utf8_lossy(head).trim().to_owned();
    if trimmed.is_empty() {
        return;
    }
    if is_program_currently_active(&trimmed) {
        report_unhandled_fatal_ec(ExceptionCode::EcProgramCancelActive);
        return;
    }
    with_c_abi_state(|st| st.unresolved_cache.clear());
    let phys = is_physical_cancel_enabled();
    let _ignored =
        coblang_dynload::with_module_registry(|reg| reg.cancel_module_with_policy(&trimmed, phys));
}

/// Formats `signed_val` into `digits` zoned-decimal ASCII bytes (with trailing overpunch sign when `signed`).
///
/// # Arguments
///
/// * `signed_val` - Signed 64-bit integer value.
/// * `digits` - Declared decimal digit count (`>= 1`).
/// * `signed` - Whether `COB_FLAG_HAVE_SIGN` is set.
#[must_use]
pub(super) fn format_zoned_by_value_bytes(
    signed_val: i64,
    digits: usize,
    signed: bool,
) -> Box<[u8]> {
    let width = digits.max(1);
    let abs_s = format!("{:0>width$}", signed_val.unsigned_abs());
    let tail_start = abs_s.len().saturating_sub(width);
    let mut bytes = abs_s.as_bytes().get(tail_start..).unwrap_or(b"0").to_vec();
    if signed && signed_val < 0 {
        for last in bytes.iter_mut().rev().take(1) {
            *last |= 0x40;
        }
    }
    bytes.into_boxed_slice()
}

/// Decodes a `BY VALUE` numeric copy buffer `p[..sz]` into a 64-bit C scalar word.
///
/// # Arguments
///
/// * `p` - Validated non-null copy buffer address.
/// * `sz` - Copy buffer byte length (`> 0`).
/// * `attr` - Decoded [`ScalarParamAttr`] metadata.
#[must_use]
pub(super) fn decode_by_value_copy_c_word(p: usize, sz: usize, attr: ScalarParamAttr) -> u64 {
    let tmp_attr = CobFieldAttr {
        field_type: attr.field_type,
        digits: attr.digits,
        scale: attr.scale,
        flags: attr.flags,
        pic_ptr: core::ptr::null(),
    };
    #[expect(
        unsafe_code,
        reason = "Reads validated `BY VALUE` numeric copy buffer `p[..sz]`."
    )]
    // SAFETY: `p` points to compiler-materialized `sz`-byte `BY VALUE` copy buffer.
    let raw_b = unsafe { core::slice::from_raw_parts(p as *const u8, sz) };
    let desc = cob_attr_to_move_desc(sz, tmp_attr);
    decode_numeric_field(raw_b, &desc)
        .ok()
        .map_or(p as u64, |fd| {
            let mut m = fd.mantissa().to_i128().unwrap_or(0);
            for _ in 0..fd.scale().max(0) {
                m /= 10;
            }
            for _ in 0..(-fd.scale()).max(0) {
                m = m.saturating_mul(10);
            }
            i64::try_from(m.clamp(i128::from(i64::MIN), i128::from(i64::MAX)))
                .unwrap_or(0)
                .cast_unsigned()
        })
}

/// Returns `true` when a `BY VALUE` binary integer parameter (`sz <= 8`) must align to the low-order
/// `sz` bytes of `pw.to_be_bytes()` (`be != 0` or native big-endian target).
///
/// # Arguments
///
/// * `be` - Explicit `COB_FLAG_BINARY_SWAP` bit (`0` or `1`).
/// * `target_is_be` - `true` when compiled for a big-endian target architecture.
#[doc(hidden)]
#[must_use]
pub const fn binary_by_val_uses_be_tail(be: u8, target_is_be: bool) -> bool {
    be != 0 || target_is_be
}

/// Computes the effective big-endian binary flag for built-in subroutine dispatch (`be != 0`, or
/// native big-endian `COB_TYPE_NUMERIC_BINARY` on big-endian targets).
///
/// # Arguments
///
/// * `be` - Explicit `COB_FLAG_BINARY_SWAP` bit (`0` or `1`).
/// * `effective_type` - Resolved `COB_TYPE_*` field classification.
/// * `target_is_be` - `true` when compiled for a big-endian target architecture.
#[doc(hidden)]
#[must_use]
pub const fn effective_builtin_be_flag(be: u8, effective_type: u8, target_is_be: bool) -> u8 {
    if be != 0 || (target_is_be && effective_type == COB_TYPE_NUMERIC_BINARY) {
        1
    } else {
        0
    }
}

/// Decodes a single explicit-attribute `(pw, mw)` parameter word pair for [`unpack_call_meta`].
///
/// # Arguments
///
/// * `pw` - Raw pointer or `BY VALUE` scalar word.
/// * `mw` - Packed attribute metadata word with `META_EXPLICIT_ATTR_BIT` set.
/// * `out` - Accumulator [`DecodedCallArgs`] receiving the decoded parameter entry.
pub(super) fn push_explicit_meta_arg(pw: u64, mw: u64, out: &mut DecodedCallArgs) {
    let p = usize::try_from(pw).unwrap_or(0);
    let mut sz = usize::try_from(mw & 0xFFFF_FFFF).unwrap_or(0);
    let ftype = u8::try_from((mw >> 32) & 0xFF).unwrap_or(0);
    let digits = u8::try_from((mw >> 40) & 0x3F).unwrap_or(0);
    let biased_scale = u8::try_from((mw >> 46) & 0x7F).unwrap_or(0);
    let scale = if biased_scale == 0 {
        0_i16
    } else {
        i16::from(biased_scale) - 64
    };
    let const_kind = u8::try_from((mw >> 53) & 0x07).unwrap_or(0);
    let be = u8::try_from((mw >> 56) & 1).unwrap_or(0);
    let by_val_copy_ptr = (mw & META_BY_VALUE_COPY_PTR_BIT) != 0;
    let mut attr_flags = 0_u8;
    if be != 0 {
        attr_flags |= COB_FLAG_BINARY_SWAP;
    }
    if ((mw >> 58) & 1) != 0 {
        attr_flags |= COB_FLAG_HAVE_SIGN;
    }
    if ((mw >> 59) & 1) != 0 {
        attr_flags |= COB_FLAG_SIGN_SEPARATE;
    }
    if ((mw >> 60) & 1) != 0 {
        attr_flags |= COB_FLAG_SIGN_LEADING;
    }
    if ((mw >> 61) & 1) != 0 {
        attr_flags |= COB_FLAG_JUSTIFIED;
    }
    if ((mw >> 62) & 1) != 0 {
        attr_flags |= COB_FLAG_REAL_BINARY;
    }
    let effective_type = if ftype == 0 {
        COB_TYPE_ALPHANUMERIC
    } else {
        ftype
    };
    let attr = ScalarParamAttr {
        field_type: effective_type,
        digits,
        scale,
        flags: attr_flags,
    };
    let mode_kind = const_kind & 0x03;
    if mode_kind == 2 && !by_val_copy_ptr {
        let boxed = if effective_type == COB_TYPE_NUMERIC_DISPLAY {
            let w = usize::from(digits).max(1);
            sz = w;
            format_zoned_by_value_bytes(pw.cast_signed(), w, (attr_flags & COB_FLAG_HAVE_SIGN) != 0)
        } else {
            let buf_len = sz.max(8);
            let mut b = vec![0_u8; buf_len].into_boxed_slice();
            let ne_bytes = pw.to_ne_bytes();
            if effective_type == COB_TYPE_NUMERIC_BINARY
                && binary_by_val_uses_be_tail(be, cfg!(target_endian = "big"))
                && sz > 0
                && sz <= 8
            {
                let be_full = pw.to_be_bytes();
                let start = 8_usize.saturating_sub(sz);
                for (d, &s) in b.iter_mut().zip(be_full.get(start..).unwrap_or(&[]).iter()) {
                    *d = s;
                }
            } else {
                for (d, &s) in b.iter_mut().zip(ne_bytes.iter()) {
                    *d = s;
                }
            }
            b
        };
        let buf_ptr = boxed.as_ptr() as usize;
        out.owned_bufs.push(boxed);
        out.c_arg_words.push(pw);
        out.frame_ptrs.push(buf_ptr);
        out.scalar_by_val.push(Some(pw));
    } else {
        let c_word = if mode_kind == 2 && p != 0 && sz > 0 && is_numeric_cob_type(effective_type) {
            decode_by_value_copy_c_word(p, sz, attr)
        } else {
            pw
        };
        out.c_arg_words.push(c_word);
        out.frame_ptrs.push(p);
        out.scalar_by_val.push(None);
    }
    out.sizes.push(sz);
    out.be_flags.push(effective_builtin_be_flag(
        be,
        effective_type,
        cfg!(target_endian = "big"),
    ));
    out.attrs.push(attr);
    out.constants.push(const_kind);
}

/// Unpacks [`DecodedCallArgs`] from `packed_meta` (`2 * argc` `u64` words).
///
/// # Arguments
///
/// * `argc` - Number of call arguments.
/// * `packed_meta` - Pointer to `2 * argc` `u64` `(arg_word, attr_word)` pairs.
///
/// # Safety
///
/// When `argc > 0` and `packed_meta` is non-null, `packed_meta` must reference `2 * argc` readable `u64`s.
#[expect(
    unsafe_code,
    reason = "Reads validated `2 * argc` `u64` words from caller stack buffer."
)]
pub(super) unsafe fn unpack_call_meta(argc: usize, packed_meta: *const u64) -> DecodedCallArgs {
    let mut out = DecodedCallArgs {
        c_arg_words: Vec::with_capacity(argc),
        frame_ptrs: Vec::with_capacity(argc),
        scalar_by_val: Vec::with_capacity(argc),
        sizes: Vec::with_capacity(argc),
        be_flags: Vec::with_capacity(argc),
        attrs: Vec::with_capacity(argc),
        constants: Vec::with_capacity(argc),
        owned_bufs: Vec::new(),
    };
    if argc == 0 || packed_meta.is_null() {
        return out;
    }
    let total = argc.saturating_mul(2);
    // SAFETY: Validated non-null `packed_meta` with `2 * argc` `u64` words.
    let words = unsafe { core::slice::from_raw_parts(packed_meta, total) };

    for &[pw, mw] in words.as_chunks::<2>().0 {
        if (mw & META_EXPLICIT_ATTR_BIT) != 0 {
            push_explicit_meta_arg(pw, mw, &mut out);
        } else {
            let p = usize::try_from(pw).unwrap_or(0);
            let raw_flag = u8::try_from((mw >> 56) & 0xFF).unwrap_or(0);
            let raw_sz = usize::try_from(mw & 0x00FF_FFFF_FFFF_FFFF).unwrap_or(0);
            let sz = if (raw_flag & 4) != 0 {
                0
            } else if (raw_flag & 2) != 0 && p != 0 {
                // SAFETY: Non-null C-caller `char *` pointer for `ANY LENGTH` / `ANY NUMERIC`.
                unsafe { CStr::from_ptr(p as *const c_char).to_bytes().len() }
            } else {
                raw_sz
            };
            let be = raw_flag & 1;
            out.c_arg_words.push(pw);
            out.frame_ptrs.push(p);
            out.scalar_by_val.push(None);
            out.sizes.push(sz);
            out.be_flags.push(be);
            out.attrs.push(ScalarParamAttr {
                field_type: if be == 0 {
                    COB_TYPE_ALPHANUMERIC
                } else {
                    COB_TYPE_NUMERIC_BINARY
                },
                digits: 0,
                scale: 0,
                flags: if be == 0 { 0 } else { COB_FLAG_BINARY_SWAP },
            });
            out.constants.push(0);
        }
    }
    out
}

impl CallExceptionClause {
    /// Classifies `flags & 1 != 0` into [`CallExceptionClause`].
    ///
    /// # Arguments
    ///
    /// * `has_clause` - `true` when `ON EXCEPTION` is present.
    #[must_use]
    pub(super) const fn from_bool(has_clause: bool) -> Self {
        if has_clause {
            Self::Present
        } else {
            Self::Absent
        }
    }

    /// Returns `true` when [`Self::Present`].
    #[must_use]
    pub(super) const fn is_present(self) -> bool {
        matches!(self, Self::Present)
    }
}

impl CallerFramePushState {
    /// Pops the synthetic caller frame from `module_stack` when [`Self::PushedSyntheticRoot`].
    pub(super) fn pop_if_pushed(self) {
        if matches!(self, Self::PushedSyntheticRoot) {
            with_c_abi_state(|st| {
                let _ignored = st.module_stack.pop();
            });
        }
    }
}

/// Handles an unresolved `CALL` target in `coblang_rt_call_invoke`, raising `EC-PROGRAM-NOT-FOUND`
/// and exiting when unhandled in an initialized run unit.
///
/// # Arguments
///
/// * `missing` - Unresolved target name.
/// * `is_entry_missing` - `true` when a DSO existed without the requested `ENTRY` symbol.
/// * `on_exception` - Whether caller supplied `ON EXCEPTION`.
/// * `caller_push` - Whether a synthetic caller frame was pushed onto `module_stack`.
/// * `call_site` - `(caller_name, site_file, site_line, site_proc)` call-site metadata.
pub(super) fn handle_unresolved_call_invoke(
    missing: &str,
    is_entry_missing: bool,
    on_exception: CallExceptionClause,
    caller_push: CallerFramePushState,
    call_site: (&str, &str, u32, &str),
) -> i32 {
    let (caller_name, site_file, site_line, site_proc) = call_site;
    with_c_abi_state(|st| missing.clone_into(&mut st.last_unresolved_call));
    caller_push.pop_if_pushed();
    crate::m13_abi::note_runtime_exception(ExceptionCode::EcProgramNotFound, "", "", false);
    let mod_label = if caller_name.is_empty() {
        current_m12_module_id().unwrap_or_default()
    } else {
        caller_name.to_owned()
    };
    let ec_enabled = with_global_runtime(|rt| {
        let on = rt.exceptions().is_enabled(ExceptionCode::EcProgramNotFound);
        if !mod_label.is_empty() {
            let (stmt_s, loc_s) = if site_line > 0 && !site_file.is_empty() {
                (
                    String::from("CALL"),
                    format!("{mod_label}; {site_proc}; {site_line}"),
                )
            } else {
                (String::new(), format!("{mod_label}; ; 0"))
            };
            rt.exceptions_mut()
                .raise(coblang_rt_core::exceptions::ExceptionRecord {
                    code: ExceptionCode::EcProgramNotFound,
                    statement: stmt_s,
                    location: loc_s,
                    file_name: String::new(),
                });
        }
        on
    });
    if !on_exception.is_present() && !ec_enabled {
        let loc_opt = if site_line > 0 && !site_file.is_empty() {
            Some(format!("{site_file}:{site_line}"))
        } else {
            current_runtime_file_line()
        };
        let base_msg = if is_entry_missing {
            format!("entry point '{missing}' not found")
        } else {
            format!("module '{missing}' not found")
        };
        let short_for_proc = loc_opt
            .as_ref()
            .map_or_else(|| base_msg.clone(), |loc| format!("{loc}: {base_msg}"));
        let suppressed = run_registered_error_procs(&short_for_proc);
        if !suppressed {
            if let Some(loc) = loc_opt {
                let _ignored = writeln!(HostStderrWriter, "libcob: {loc}: error: {base_msg}");
            } else {
                let _ignored = writeln!(HostStderrWriter, "libcob: error: {base_msg}");
            }
            let _ignored = HostStderrWriter.flush();
            crate::m13_abi::emit_runtime_abort_dump(&base_msg);
        }
        try_intercept_stop_run_or_fatal(Some(1));
        run_registered_exit_procs_once();
        if should_exit_on_unhandled_call_error() {
            crate::exit_process_flushing_coverage(1);
        }
    }
    -1
}

/// Projects the target machine-word low bytes (`usize`) from a 64-bit ABI register word.
///
/// # Arguments
///
/// * `word` - 64-bit ABI register word.
#[must_use]
pub(super) fn u64_to_target_usize(word: u64) -> usize {
    let mask = u64::try_from(usize::MAX).unwrap_or(u64::MAX);
    usize::try_from(word & mask).unwrap_or(0)
}

/// Truncates a floating-point parameter toward zero into a signed 64-bit integer (`0` for `NaN`).
///
/// # Arguments
///
/// * `val` - Source `f64` floating-point value.
#[must_use]
fn truncate_f64_to_i64(val: f64) -> i64 {
    coblang_decimal::FixedDecimal::from_f64(val, 0, coblang_decimal::RoundingMode::Truncation)
        .map_or(0, |(fd, _)| {
            i64::try_from(
                fd.mantissa()
                    .to_i128_saturating()
                    .clamp(i128::from(i64::MIN), i128::from(i64::MAX)),
            )
            .unwrap_or(0)
        })
}
