//! Cohesive `watch_and_gpi` submodule for `cob_lifecycle_abi`.

use super::cob_field_params::{emit_c_api_runtime_warning, inspect_active_param};

use super::{LiveSymbolEntry, coblang_rt_current_narg, current_m12_module_id, with_c_abi_state};

use crate::cob_field_decimal_abi::cob_move;

use crate::cob_types::{
    COB_FLAG_HAVE_SIGN, COB_FLAG_JUSTIFIED, COB_FLAG_REAL_BINARY, COB_FLAG_SIGN_LEADING,
    COB_TYPE_ALPHANUMERIC, COB_TYPE_GROUP, COB_TYPE_NUMERIC_BINARY, COB_TYPE_NUMERIC_COMP5,
    COB_TYPE_NUMERIC_EDITED, CobField, CobFieldAttr, cob_attr_to_move_desc, is_numeric_cob_type,
};

use crate::m11_abi::cob_malloc;

use coblang_common::DigitCount;

use coblang_decimal::{FixedDecimal, HighOrderPolicy, RoundingMode};

use coblang_pic::{decode_numeric_field, format_field_for_display, store_decimal_to_field};

use std::ffi::{CStr, CString, c_char, c_void};

/// Formats `scaled_val` into an existing `COB_TYPE_NUMERIC_EDITED` buffer `dst` in place,
/// preserving decimal-point alignment, zero suppression, and sign placement.
///
/// # Arguments
///
/// * `dst` - Mutable destination `COB_TYPE_NUMERIC_EDITED` bytes.
/// * `scaled_val` - Source [`FixedDecimal`] value.
/// * `attr` - [`CobFieldAttr`] carrying `digits`, `scale`, and sign flags.
pub(super) fn store_numeric_edited_in_place(
    dst: &mut [u8],
    scaled_val: &FixedDecimal,
    attr: CobFieldAttr,
) {
    let target_scale = attr.scale.clamp(0, 38);
    let rescaled = scaled_val
        .rescale(target_scale, RoundingMode::Truncation)
        .map_or(*scaled_val, |(d, _)| d);
    let raw_mant = rescaled.mantissa().to_i128().unwrap_or(0);
    let is_neg = raw_mant < 0;
    let abs_u = raw_mant.unsigned_abs();
    let frac_n = usize::try_from(target_scale).unwrap_or(0);
    let total_digits = usize::from(attr.digits).max(frac_n.saturating_add(1));
    let int_digits_n = total_digits.saturating_sub(frac_n).max(1);
    let mut digits_str = format!("{abs_u:0>total_digits$}");
    if digits_str.len() > total_digits {
        let drop_n = digits_str.len() - total_digits;
        digits_str = digits_str.split_off(drop_n);
    }
    let (int_part, frac_part) = digits_str.split_at(int_digits_n.min(digits_str.len()));

    let has_sign = (attr.flags & COB_FLAG_HAVE_SIGN) != 0;
    let sign_leading = (attr.flags & COB_FLAG_SIGN_LEADING) != 0;
    let sep_idx = dst.iter().position(|&b| b == b'.' || b == b',');
    let trail_sign = has_sign
        && !sign_leading
        && (matches!(dst.last(), Some(b'-' | b'+'))
            || dst.len() > total_digits.saturating_add(usize::from(sep_idx.is_some())));
    let lead_sign = has_sign
        && sign_leading
        && (matches!(dst.first(), Some(b'-' | b'+'))
            || dst.len() > total_digits.saturating_add(usize::from(sep_idx.is_some())));

    let work_start = usize::from(lead_sign);
    let work_end = dst.len().saturating_sub(usize::from(trail_sign));
    let int_end = sep_idx.unwrap_or(work_end).min(work_end);
    let slen = int_end.saturating_sub(work_start);
    let ib = int_part.as_bytes();
    let mut seen_nonzero = false;
    for (idx, slot) in dst.iter_mut().take(int_end).skip(work_start).enumerate() {
        let from_right = slen - 1 - idx;
        let dig = ib
            .len()
            .checked_sub(from_right.saturating_add(1))
            .and_then(|pos| ib.get(pos).copied())
            .unwrap_or(b'0');
        if dig != b'0' {
            seen_nonzero = true;
        }
        *slot = if seen_nonzero || idx + 1 == slen {
            dig
        } else {
            b' '
        };
    }
    if let Some(sp) = sep_idx {
        let fb = frac_part.as_bytes();
        for (idx, slot) in dst
            .iter_mut()
            .take(work_end)
            .skip(sp.saturating_add(1))
            .enumerate()
        {
            *slot = fb.get(idx).copied().unwrap_or(b'0');
        }
    }
    for first in dst.iter_mut().take(usize::from(lead_sign)) {
        *first = if is_neg {
            b'-'
        } else if *first == b'+' {
            b'+'
        } else {
            b' '
        };
    }
    for last in dst.iter_mut().rev().take(usize::from(trail_sign)) {
        *last = if is_neg {
            b'-'
        } else if *last == b'+' {
            b'+'
        } else {
            b' '
        };
    }
}

/// Reads alphanumeric parameter `num` into `charbuf[..len]` (or allocates via [`cob_malloc`] when `charbuf` is null).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
/// * `charbuf` - Optional destination buffer, or null to allocate via `cob_malloc`.
/// * `len` - Byte capacity of `charbuf` when non-null.
///
/// # Safety
///
/// When non-null and `len > 0`, `charbuf` must point to `len` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_picx_param` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_picx_param(
    num: i32,
    charbuf: *mut c_void,
    len: usize,
) -> *mut c_char {
    let Some((ptr, sz, _, _)) = inspect_active_param(num) else {
        return core::ptr::null_mut();
    };
    if charbuf.is_null() {
        let probe = cob_malloc(sz.saturating_add(1)).cast::<u8>();
        if probe.is_null() {
            return core::ptr::null_mut();
        }
        let raw = if ptr == 0 || sz == 0 {
            &[][..]
        } else {
            // SAFETY: Validated non-null `ptr` and `sz > 0`.
            unsafe { core::slice::from_raw_parts(ptr as *const u8, sz) }
        };
        let trimmed_len = raw
            .iter()
            .rposition(|&b| b != b' ' && b != 0)
            .map_or(0, |idx| idx + 1);
        let trimmed = raw.get(..trimmed_len).unwrap_or(&[]);
        // SAFETY: `probe` has `sz + 1 >= trimmed.len() + 1` zero-initialized writable bytes.
        unsafe {
            if !trimmed.is_empty() {
                core::ptr::copy_nonoverlapping(trimmed.as_ptr(), probe, trimmed.len());
            }
            *probe.add(trimmed.len()) = 0;
        }
        return probe.cast::<c_char>();
    }
    let raw = if ptr == 0 || sz == 0 {
        &[][..]
    } else {
        // SAFETY: Validated non-null `ptr` and `sz > 0`.
        unsafe { core::slice::from_raw_parts(ptr as *const u8, sz) }
    };
    let trimmed_len = raw
        .iter()
        .rposition(|&b| b != b' ' && b != 0)
        .map_or(0, |idx| idx + 1);
    let trimmed = raw.get(..trimmed_len).unwrap_or(&[]);
    if len > 0 {
        let copy_n = trimmed.len().min(len.saturating_sub(1));
        // SAFETY: Caller guarantees `charbuf` has `len` writable bytes.
        unsafe {
            let dst = charbuf.cast::<u8>();
            if copy_n > 0 {
                core::ptr::copy_nonoverlapping(trimmed.as_ptr(), dst, copy_n);
            }
            *dst.add(copy_n) = 0;
        }
    }
    charbuf.cast::<c_char>()
}

/// Space-pads C string `str_ptr` into 1-based writable alphanumeric parameter `num` (`cob_put_picx_param`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
/// * `str_ptr` - NUL-terminated source C string.
///
/// # Safety
///
/// Non-null `str_ptr` must be NUL-terminated.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_put_picx_param` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_put_picx_param(num: i32, str_ptr: *const c_char) {
    if str_ptr.is_null() {
        return;
    }
    // SAFETY: Validated non-null `str_ptr`.
    let src = unsafe { CStr::from_ptr(str_ptr).to_bytes() };
    let nargs = coblang_rt_current_narg();
    let Some((data_addr, sz, attr, ck)) = inspect_active_param(num) else {
        emit_c_api_runtime_warning(&format!(
            "cob_put_picx_param: parameter {num} is not within range of {nargs}"
        ));
        return;
    };
    if (ck & 0x04) != 0 || ck == 1 {
        let preview = String::from_utf8_lossy(src);
        emit_c_api_runtime_warning(&format!(
            "cob_put_picx_param: attempt to over-write constant parameter {num} with '{preview}'"
        ));
        return;
    }
    if data_addr == 0 || sz == 0 {
        return;
    }
    // SAFETY: `ck == 0` (`BY REFERENCE`), non-null `data_addr`, and `sz > 0`.
    let dst = unsafe { core::slice::from_raw_parts_mut(data_addr as *mut u8, sz) };
    dst.fill(b' ');
    let copy_n = src.len().min(sz);
    if (attr.flags & COB_FLAG_JUSTIFIED) != 0 && src.len() < sz {
        let start = sz - copy_n;
        for (d, &s) in dst.iter_mut().skip(start).zip(src.iter()) {
            *d = s;
        }
    } else {
        for (d, &s) in dst.iter_mut().zip(src.iter()) {
            *d = s;
        }
    }
}

/// Copies group parameter `num` into `buf[..len]` (or allocates via [`cob_malloc`] when `buf` is null).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
/// * `buf` - Optional destination buffer, or null.
/// * `len` - Byte capacity of `buf` when non-null.
///
/// # Safety
///
/// When non-null and `len > 0`, `buf` must point to `len` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_grp_param` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_grp_param(num: i32, buf: *mut c_void, len: usize) -> *mut c_void {
    let Some((ptr, sz, _, _)) = inspect_active_param(num) else {
        return core::ptr::null_mut();
    };
    if ptr == 0 {
        return core::ptr::null_mut();
    }
    if buf.is_null() {
        let out = cob_malloc(sz.saturating_add(1)).cast::<u8>();
        if out.is_null() {
            return core::ptr::null_mut();
        }
        // SAFETY: Validated non-null `ptr` with `sz` bytes; `cob_malloc` succeeded.
        let raw = unsafe { core::slice::from_raw_parts(ptr as *const u8, sz) };
        // SAFETY: `cob_malloc` returned `sz + 1` zero-initialized bytes.
        unsafe {
            if sz > 0 {
                core::ptr::copy_nonoverlapping(raw.as_ptr(), out, sz);
            }
            *out.add(sz) = 0;
        }
        return out.cast::<c_void>();
    }
    // SAFETY: Validated non-null `ptr` with `sz` bytes.
    let raw = unsafe { core::slice::from_raw_parts(ptr as *const u8, sz) };
    let copy_n = sz.min(len);
    if copy_n > 0 {
        // SAFETY: Caller guarantees `buf` holds `len` writable bytes.
        unsafe {
            core::ptr::copy_nonoverlapping(raw.as_ptr(), buf.cast::<u8>(), copy_n);
        }
    }
    buf
}

/// Copies `buf[..len]` into writable group parameter `num` (`cob_put_grp_param`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
/// * `buf` - Source byte buffer.
/// * `len` - Byte length of `buf`.
///
/// # Safety
///
/// When non-null and `len > 0`, `buf` must point to `len` readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_put_grp_param` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_put_grp_param(num: i32, buf: *const c_void, len: usize) {
    if buf.is_null() {
        return;
    }
    let Some((ptr, sz, _, ck)) = inspect_active_param(num) else {
        return;
    };
    if (ck & 0x04) != 0 || ck == 1 || ptr == 0 || sz == 0 {
        return;
    }
    // SAFETY: Validated non-null `buf` and writable `ptr[..sz]`.
    let src = unsafe { core::slice::from_raw_parts(buf.cast::<u8>(), len) };
    // SAFETY: `ck == 0` (`BY REFERENCE`), non-null `ptr`, and `sz > 0`.
    let dst = unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, sz) };
    dst.fill(b' ');
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d = s;
    }
}

/// Materializes and returns a `*mut CobField` descriptor for 1-based parameter `num` (`cob_get_param_field`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
/// * `caller_name` - Nullable C routine name for diagnostics.
///
/// # Safety
///
/// Safe for any `num`; non-null `caller_name` must be NUL-terminated.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_param_field` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_param_field(
    num: i32,
    caller_name: *const c_char,
) -> *mut CobField {
    _ = caller_name;
    let Some((ptr, sz, attr, ck)) = inspect_active_param(num) else {
        return core::ptr::null_mut();
    };
    let mut boxed_attr = Box::new(attr);
    if boxed_attr.field_type == COB_TYPE_NUMERIC_BINARY
        && (boxed_attr.flags & COB_FLAG_REAL_BINARY) != 0
    {
        boxed_attr.field_type = COB_TYPE_NUMERIC_COMP5;
    }
    let attr_raw = Box::into_raw(boxed_attr);
    let fld_raw = Box::into_raw(Box::new(CobField {
        size: sz,
        data: ptr as *mut u8,
        attr: attr_raw.cast_const(),
    }));
    with_c_abi_state(|st| {
        st.pinned_param_fields
            .push((attr_raw as usize, fld_raw as usize, ck));
    });
    fld_raw
}

/// Returns the `COB_TYPE_*` tag of `f`, or `-1` if null (`cob_get_field_type`).
///
/// # Arguments
///
/// * `f` - Candidate [`CobField`] pointer.
///
/// # Safety
///
/// Non-null `f` must point to a valid [`CobField`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_field_type` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_field_type(f: *const CobField) -> i32 {
    if f.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `f`.
    let fld = unsafe { &*f };
    if fld.attr.is_null() {
        i32::from(COB_TYPE_ALPHANUMERIC)
    } else {
        // SAFETY: Validated non-null `fld.attr`.
        i32::from(unsafe { (*fld.attr).field_type })
    }
}

/// Returns the decimal digit count of `f`, or `-1` if null (`cob_get_field_digits`).
///
/// # Arguments
///
/// * `f` - Candidate [`CobField`] pointer.
///
/// # Safety
///
/// Non-null `f` must point to a valid [`CobField`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_field_digits` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_field_digits(f: *const CobField) -> i32 {
    if f.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `f`.
    let fld = unsafe { &*f };
    if fld.attr.is_null() {
        0
    } else {
        // SAFETY: Validated non-null `fld.attr`.
        i32::from(unsafe { (*fld.attr).digits })
    }
}

/// Returns the signed decimal scale of `f`, or `0` (`cob_get_field_scale`).
///
/// # Arguments
///
/// * `f` - Candidate [`CobField`] pointer.
///
/// # Safety
///
/// Non-null `f` must point to a valid [`CobField`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_field_scale` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_field_scale(f: *const CobField) -> i32 {
    if f.is_null() {
        return 0;
    }
    // SAFETY: Validated non-null `f`.
    let fld = unsafe { &*f };
    if fld.attr.is_null() {
        0
    } else {
        // SAFETY: Validated non-null `fld.attr`.
        i32::from(unsafe { (*fld.attr).scale })
    }
}

/// Returns the byte length of `f`, or `-1` if null (`cob_get_field_size`).
///
/// # Arguments
///
/// * `f` - Candidate [`CobField`] pointer.
///
/// # Safety
///
/// Non-null `f` must point to a valid [`CobField`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_field_size` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_field_size(f: *const CobField) -> i32 {
    if f.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `f`.
    i32::try_from(unsafe { (*f).size }).unwrap_or(0)
}

/// Returns `1` if `f` is signed, `0` if unsigned, or `-1` if null (`cob_get_field_sign`).
///
/// # Arguments
///
/// * `f` - Candidate [`CobField`] pointer.
///
/// # Safety
///
/// Non-null `f` must point to a valid [`CobField`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_field_sign` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_field_sign(f: *const CobField) -> i32 {
    if f.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `f`.
    let fld = unsafe { &*f };
    if fld.attr.is_null() {
        0
    } else {
        // SAFETY: Validated non-null `fld.attr`.
        i32::from(unsafe { ((*fld.attr).flags & COB_FLAG_HAVE_SIGN) != 0 })
    }
}

/// Checks whether a pinned [`CobField`] descriptor originated from a read-only literal.
///
/// # Arguments
///
/// * `f` - Candidate [`CobField`] pointer.
#[must_use]
pub(super) fn is_pinned_field_readonly_literal(f: *const CobField) -> bool {
    let addr = f as usize;
    with_c_abi_state(|st| {
        st.pinned_param_fields
            .iter()
            .find(|&&(_, fld_addr, _)| fld_addr == addr)
            .is_some_and(|&(_, _, ck)| (ck & 0x04) != 0 || ck == 1)
    })
}

/// Returns the constant/passing mode associated with `f` (`0` when writable) (`cob_get_field_constant`).
///
/// # Arguments
///
/// * `f` - Candidate [`CobField`] pointer.
///
/// # Safety
///
/// Non-null `f` must point to a valid [`CobField`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_field_constant` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_field_constant(f: *const CobField) -> i32 {
    if f.is_null() {
        return -1;
    }
    let addr = f as usize;
    with_c_abi_state(|st| {
        st.pinned_param_fields
            .iter()
            .find(|&&(_, fld_addr, _)| fld_addr == addr)
            .map_or(0, |&(_, _, ck)| i32::from(ck & 0x03))
    })
}

/// Formats `f` as a printable string into `buffer[..size]` (`cob_get_field_str`).
///
/// # Arguments
///
/// * `f` - Source [`CobField`] pointer.
/// * `buffer` - Destination C string buffer.
/// * `size` - Capacity of `buffer` in bytes (including trailing NUL).
///
/// # Safety
///
/// Non-null `f` must point to a valid [`CobField`]; non-null `buffer` with `size > 0` must hold `size` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_field_str` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_field_str(
    f: *const CobField,
    buffer: *mut c_char,
    size: usize,
) -> *const c_char {
    if f.is_null() || buffer.is_null() || size == 0 {
        return core::ptr::null();
    }
    // SAFETY: Validated non-null `f`.
    let rendered = unsafe { render_cob_field_string(&*f) };
    let bytes = rendered.as_bytes();
    let copy_n = bytes.len().min(size.saturating_sub(1));
    // SAFETY: Validated non-null `buffer` and `size > 0`.
    unsafe {
        let dst = buffer.cast::<u8>();
        if copy_n > 0 {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, copy_n);
        }
        *dst.add(copy_n) = 0;
    }
    buffer.cast_const()
}

/// Formats `f` into an internal runtime-owned NUL-terminated buffer (`cob_get_field_str_buffered`).
///
/// # Arguments
///
/// * `f` - Source [`CobField`] pointer.
///
/// # Safety
///
/// Non-null `f` must point to a valid [`CobField`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_field_str_buffered` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_field_str_buffered(f: *const CobField) -> *const c_char {
    if f.is_null() {
        return core::ptr::null();
    }
    // SAFETY: Validated non-null `f`.
    let rendered = unsafe { render_cob_field_string(&*f) };
    let clean: Vec<u8> = rendered
        .into_bytes()
        .into_iter()
        .filter(|&b| b != 0)
        .collect();
    let cstr = CString::new(clean).unwrap_or_default();
    with_c_abi_state(|st| {
        st.pinned_c_strings.push(cstr);
        st.pinned_c_strings
            .last()
            .map_or(core::ptr::null(), |s| s.as_ptr())
    })
}

/// Renders `fld` to a human-readable string (`cob_get_field_str*` helper).
///
/// # Arguments
///
/// * `fld` - Validated [`CobField`] reference.
///
/// # Safety
///
/// `fld.data` must be readable for `fld.size` bytes when `fld.size > 0`.
#[expect(
    unsafe_code,
    reason = "Formats validated `CobField` slice via `coblang-pic`."
)]
pub(super) unsafe fn render_cob_field_string(fld: &CobField) -> String {
    if fld.data.is_null() || fld.size == 0 {
        return String::new();
    }
    // SAFETY: Caller guarantees `fld.data[..fld.size]` is readable.
    let bytes = unsafe { core::slice::from_raw_parts(fld.data, fld.size) };
    let attr = if fld.attr.is_null() {
        CobFieldAttr::default_alphanumeric()
    } else {
        // SAFETY: Non-null `fld.attr`.
        unsafe { *fld.attr }
    };
    if attr.field_type == COB_TYPE_GROUP
        || attr.field_type == COB_TYPE_ALPHANUMERIC
        || attr.field_type == COB_TYPE_NUMERIC_EDITED
    {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let desc = cob_attr_to_move_desc(fld.size, attr);
    format_field_for_display(bytes, &desc).map_or_else(
        |_| String::from_utf8_lossy(bytes).trim().to_owned(),
        |v| String::from_utf8_lossy(&v).trim().to_owned(),
    )
}

/// Stores C string `str_ptr` into writable field `f` (`cob_put_field_str`).
///
/// # Arguments
///
/// * `f` - Destination [`CobField`] pointer.
/// * `str_ptr` - Source NUL-terminated C string pointer.
///
/// # Safety
///
/// Non-null `f` and `str_ptr` must be valid.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_put_field_str` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_put_field_str(f: *const CobField, str_ptr: *const c_char) -> i32 {
    if f.is_null() || str_ptr.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `str_ptr`.
    let src_bytes = unsafe { CStr::from_ptr(str_ptr).to_bytes() };
    if is_pinned_field_readonly_literal(f) {
        let preview = String::from_utf8_lossy(src_bytes);
        emit_c_api_runtime_warning(&format!(
            "cob_put_field_str: attempt to over-write constant field with '{preview}'"
        ));
        return -1;
    }
    // SAFETY: Validated non-null `f`.
    let fld = unsafe { &*f };
    if fld.data.is_null() || fld.size == 0 {
        return -1;
    }
    let attr = if fld.attr.is_null() {
        CobFieldAttr::default_alphanumeric()
    } else {
        // SAFETY: Non-null `fld.attr`.
        unsafe { *fld.attr }
    };
    if is_numeric_cob_type(attr.field_type) || attr.field_type == COB_TYPE_NUMERIC_EDITED {
        let s = String::from_utf8_lossy(src_bytes);
        let Ok(parsed_val) = FixedDecimal::parse_str(s.trim()) else {
            return -1;
        };
        // SAFETY: Writable `fld.data[..fld.size]`.
        let dst = unsafe { core::slice::from_raw_parts_mut(fld.data, fld.size) };
        if attr.field_type == COB_TYPE_NUMERIC_EDITED {
            store_numeric_edited_in_place(dst, &parsed_val, attr);
            return 0;
        }
        let field_desc = cob_attr_to_move_desc(fld.size, attr);
        let _ignored = store_decimal_to_field(
            &parsed_val,
            dst,
            &field_desc,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
        );
        return 0;
    }
    let src_attr = CobFieldAttr::default_alphanumeric();
    let mut buf_copy = src_bytes.to_vec();
    let src_fld = CobField {
        size: buf_copy.len(),
        data: buf_copy.as_mut_ptr(),
        attr: &raw const src_attr,
    };
    // SAFETY: `src_fld` and `f` are valid `CobField` descriptors.
    unsafe {
        cob_move(&raw const src_fld, f.cast_mut());
    }
    _ = DigitCount::ONE;
    0
}

/// Registers live data-item symbol metadata decoded from `wire_ptr[..wire_len]` and `addr_table[..addr_count]`.
///
/// # Arguments
///
/// * `wire_ptr` - UTF-8 newline-delimited wire table pointer.
/// * `wire_len` - Byte length of `wire_ptr`.
/// * `addr_table` - Live pointer array matching wire `addr_idx` / `anylen_idx` slots.
/// * `addr_count` - Number of `usize` entries in `addr_table`.
///
/// # Safety
///
/// `wire_ptr[..wire_len]` and non-null `addr_table[..addr_count]` must be readable.
#[expect(
    unsafe_code,
    reason = "Decodes compiler-emitted live symbol registration packet."
)]
pub(super) unsafe fn register_module_symbol_wire(
    wire_ptr: *const u8,
    wire_len: usize,
    addr_table: *const u64,
    addr_count: usize,
) {
    // SAFETY: Caller (`-8` selector) validated non-null `wire_ptr` and `wire_len > 0`.
    let decoded_wire =
        String::from_utf8_lossy(unsafe { core::slice::from_raw_parts(wire_ptr, wire_len) });
    let addrs: &[u64] = if addr_table.is_null() || addr_count == 0 {
        &[]
    } else {
        // SAFETY: Caller guarantees `addr_table[..addr_count]` is readable.
        unsafe { core::slice::from_raw_parts(addr_table, addr_count) }
    };
    let mut lines = decoded_wire.lines();
    let mod_header = lines.next().unwrap_or("");
    let mod_key = mod_header.trim().to_ascii_uppercase();
    if mod_key.is_empty() {
        return;
    }
    let mut entries = Vec::new();
    for line in lines {
        let cols: Vec<&str> = line.split('\t').collect();
        let &[
            c_name,
            c_anc,
            c_root,
            c_addr_idx,
            c_off,
            c_elem,
            c_anylen,
            c_occ,
            col_ftype,
            c_dg,
            c_sc,
            col_flags,
            ..,
        ] = cols.as_slice()
        else {
            continue;
        };
        let name = c_name.trim().to_ascii_uppercase();
        let ancestors: Vec<String> = c_anc
            .split(',')
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_uppercase)
            .collect();
        let root_kind = c_root.parse::<u8>().unwrap_or(0);
        let addr_idx = c_addr_idx.parse::<usize>().unwrap_or(usize::MAX);
        let base_addr = addrs
            .get(addr_idx)
            .copied()
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(0);
        let byte_offset = c_off.parse::<usize>().unwrap_or(0);
        let elem_len = c_elem.parse::<usize>().unwrap_or(0);
        let anylen_addr = c_anylen
            .parse::<isize>()
            .ok()
            .and_then(|i| usize::try_from(i).ok())
            .and_then(|u| addrs.get(u).copied())
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(0);
        let occurs: Vec<(usize, usize)> = c_occ
            .split(',')
            .filter(|s| !s.is_empty())
            .filter_map(|pair| {
                let (m_s, st_s) = pair.split_once(':')?;
                Some((m_s.parse().ok()?, st_s.parse().ok()?))
            })
            .collect();
        let field_type = col_ftype.parse::<u8>().unwrap_or(COB_TYPE_ALPHANUMERIC);
        let digits = c_dg.parse::<u8>().unwrap_or(0);
        let scale = c_sc.parse::<i16>().unwrap_or(0);
        let flags = col_flags.parse::<u8>().unwrap_or(0);
        entries.push(LiveSymbolEntry {
            name,
            ancestors,
            root_kind,
            base_addr,
            byte_offset,
            elem_len,
            anylen_addr,
            occurs,
            attr_meta: (field_type, digits, scale, flags),
        });
    }
    with_c_abi_state(|st| {
        st.registered_symbols.insert(mod_key, entries);
    });
}

/// Resolves the default COBOL module name for `cob_get_field_value` when `mod_name` is null/empty.
///
/// # Arguments
///
/// * `explicit_mod` - Caller-supplied module filter string (empty when `NULL`).
#[must_use]
pub(super) fn resolve_target_symbol_module_name(explicit_mod: &str) -> String {
    let trimmed = explicit_mod.trim();
    if !trimmed.is_empty() {
        return trimmed.to_ascii_uppercase();
    }
    with_c_abi_state(|st| {
        let iter = if st.module_stack.len() >= 2 {
            st.module_stack
                .get(..st.module_stack.len() - 1)
                .unwrap_or(&[])
        } else {
            st.module_stack.as_slice()
        };
        for f in iter.iter().rev() {
            let cand = f.module_name.trim().to_ascii_uppercase();
            if !cand.is_empty() && st.registered_symbols.contains_key(&cand) {
                return cand;
            }
        }
        current_m12_module_id().map_or_else(String::new, |m| m.trim().to_ascii_uppercase())
    })
}

/// Splits `expr` into `(head_qualifier_text, paren_groups)` (`"DATA-ADDRESS (SUB) (5:)"`).
///
/// # Arguments
///
/// * `expr` - Raw symbolic COBOL expression text.
#[must_use]
pub(super) fn split_symbolic_expr_groups(expr: &str) -> Option<(String, Vec<String>)> {
    let mut head = String::new();
    let mut groups = Vec::new();
    let mut depth = 0_usize;
    let mut cur_grp = String::new();
    for ch in expr.trim().chars() {
        if ch == '(' {
            if depth > 0 {
                return None;
            }
            depth = 1;
            cur_grp.clear();
        } else if ch == ')' {
            if depth != 1 {
                return None;
            }
            depth = 0;
            groups.push(cur_grp.trim().to_owned());
        } else if depth == 1 {
            cur_grp.push(ch);
        } else if groups.is_empty() {
            head.push(ch);
        } else if !ch.is_ascii_whitespace() {
            return None;
        }
    }
    if depth != 0 {
        return None;
    }
    Some((head.trim().to_owned(), groups))
}

/// Evaluates an unsubscripted numeric symbol or integer literal `token` in `entries` as a 1-based `usize` subscript.
///
/// # Arguments
///
/// * `token` - Subscript or refmod token (`"4"` or `"SUB"`).
/// * `entries` - Live symbol entries of the target module.
#[must_use]
pub(super) fn eval_symbol_subscript_token(
    token: &str,
    entries: &[LiveSymbolEntry],
) -> Option<usize> {
    let t = token.trim();
    if let Ok(lit) = t.parse::<usize>() {
        return (lit >= 1).then_some(lit);
    }
    let want = t.to_ascii_uppercase();
    let ent = entries
        .iter()
        .find(|e| e.name == want && e.occurs.is_empty())?;
    let root_ptr = resolve_live_symbol_root_addr(ent)?;
    let addr = root_ptr.saturating_add(ent.byte_offset);
    let sz = ent.elem_len;
    if sz == 0 {
        return None;
    }
    #[expect(
        unsafe_code,
        reason = "Reads validated live scalar subscript variable in COBOL storage."
    )]
    // SAFETY: `addr` points to registered COBOL storage of `sz` bytes.
    let raw = unsafe { core::slice::from_raw_parts(addr as *const u8, sz) };
    let (ft, dg, sc, fl) = ent.attr_meta;
    let ent_attr = CobFieldAttr {
        field_type: ft,
        digits: dg,
        scale: sc,
        flags: fl,
        pic_ptr: core::ptr::null(),
    };
    let move_desc = cob_attr_to_move_desc(sz, ent_attr);
    let parsed_dec = decode_numeric_field(raw, &move_desc).ok()?;
    let iv = parsed_dec.mantissa().to_i128().unwrap_or(0);
    usize::try_from(iv).ok().filter(|&v| v >= 1)
}

/// Resolves the live base pointer of `ent` (`static` vs `LINKAGE`/`EXTERNAL` pointer slot).
///
/// # Arguments
///
/// * `ent` - Registered [`LiveSymbolEntry`].
#[must_use]
pub(super) fn resolve_live_symbol_root_addr(ent: &LiveSymbolEntry) -> Option<usize> {
    if ent.base_addr == 0 {
        return None;
    }
    if ent.root_kind == 0 {
        Some(ent.base_addr)
    } else {
        let ptr_sz = size_of::<usize>();
        if !ent.base_addr.is_multiple_of(ptr_sz) {
            return None;
        }
        #[cfg(target_arch = "wasm32")]
        if ent.base_addr.saturating_add(ptr_sz)
            > core::arch::wasm32::memory_size(0).saturating_mul(65_536)
        {
            return None;
        }
        #[cfg(target_arch = "wasm64")]
        if ent.base_addr.saturating_add(ptr_sz)
            > core::arch::wasm64::memory_size(0).saturating_mul(65_536)
        {
            return None;
        }
        #[expect(
            unsafe_code,
            reason = "Dereferences aligned, bounds-checked `LINKAGE`/`EXTERNAL` pointer slot."
        )]
        // SAFETY: `ent.base_addr` points to an aligned compiler-emitted pointer global within linear memory.
        let p = unsafe { *(ent.base_addr as *const usize) };
        (p != 0).then_some(p)
    }
}

/// Reverse-resolves `(addr, len)` in `registered_symbols` to the elementary field's COBOL name (`0030`).
///
/// # Arguments
///
/// * `addr` - Live byte address of the field.
/// * `len` - Byte length of the field.
#[must_use]
pub fn lookup_live_symbol_name_by_addr(addr: usize, len: usize) -> Option<String> {
    if addr == 0 || len == 0 {
        return None;
    }
    let active_mod = current_m12_module_id().map(|s| s.to_ascii_uppercase());
    with_c_abi_state(|st| {
        let search_entries = |entries: &[LiveSymbolEntry]| -> Option<String> {
            entries
                .iter()
                .rfind(|e| {
                    e.name != "FILLER"
                        && e.elem_len == len
                        && resolve_live_symbol_root_addr(e)
                            .is_some_and(|r| r.saturating_add(e.byte_offset) == addr)
                })
                .map(|e| e.name.clone())
        };
        if let Some(mk) = active_mod.as_deref()
            && let Some(entries) = st.registered_symbols.get(mk)
            && let Some(found) = search_entries(entries)
        {
            return Some(found);
        }
        st.registered_symbols
            .values()
            .find_map(|entries| search_entries(entries))
    })
}

/// Resolves `raw_expr` in `mod_key` to `(live_data_addr, byte_len, effective_attr)`.
///
/// # Arguments
///
/// * `mod_key` - Uppercase target `PROGRAM-ID`.
/// * `raw_expr` - Symbolic COBOL expression string.
#[must_use]
pub(super) fn resolve_live_symbol_target(
    mod_key: &str,
    raw_expr: &str,
) -> Option<(usize, usize, CobFieldAttr)> {
    let (head, groups) = split_symbolic_expr_groups(raw_expr)?;
    let tokens: Vec<&str> = head.split_whitespace().collect();
    let first_name = (*tokens.first()?).to_ascii_uppercase();
    let mut quals = Vec::new();
    let mut idx = 1_usize;
    while let Some(&kw) = tokens.get(idx) {
        if kw.eq_ignore_ascii_case("OF") || kw.eq_ignore_ascii_case("IN") {
            let q = tokens.get(idx + 1)?;
            quals.push(q.to_ascii_uppercase());
            idx += 2;
        } else {
            return None;
        }
    }
    with_c_abi_state(|st| {
        let entries = st.registered_symbols.get(mod_key)?;
        let ent = entries.iter().find(|e| {
            if e.name != first_name {
                return false;
            }
            let mut anc_iter = e.ancestors.iter();
            for q in &quals {
                if !anc_iter.any(|a| a == q) {
                    return false;
                }
            }
            true
        })?;
        let mut sub_group: Option<&str> = None;
        let mut refmod_group: Option<&str> = None;
        for g in &groups {
            if g.contains(':') {
                if refmod_group.is_some() {
                    return None;
                }
                refmod_group = Some(g.as_str());
            } else {
                if sub_group.is_some() || refmod_group.is_some() {
                    return None;
                }
                sub_group = Some(g.as_str());
            }
        }
        let mut addr = resolve_live_symbol_root_addr(ent)?.saturating_add(ent.byte_offset);
        if let Some(sg) = sub_group {
            let sub_tokens: Vec<&str> = sg
                .split(|c: char| c == ',' || c.is_ascii_whitespace())
                .filter(|s| !s.is_empty())
                .collect();
            if sub_tokens.len() != ent.occurs.len() {
                return None;
            }
            for (s_tok, &(max_c, stride)) in sub_tokens.iter().zip(ent.occurs.iter()) {
                let ord_idx = eval_symbol_subscript_token(s_tok, entries)?;
                if ord_idx > max_c {
                    return None;
                }
                addr = addr.saturating_add((ord_idx - 1).saturating_mul(stride));
            }
        } else if !ent.occurs.is_empty() {
            return None;
        }
        let mut len = if ent.anylen_addr != 0 {
            #[expect(
                unsafe_code,
                reason = "Reads registered 8-byte `ANY LENGTH` size slot."
            )]
            // SAFETY: `ent.anylen_addr` points to compiler-emitted 8-byte `i64` length global.
            unsafe {
                usize::try_from(*(ent.anylen_addr as *const u64)).unwrap_or(0)
            }
        } else {
            ent.elem_len
        };
        let (ft, dg, sc, fl) = ent.attr_meta;
        let attr = if let Some(rg) = refmod_group {
            let (off_s, len_s) = rg.split_once(':').unwrap_or(("", ""));
            let off1 = eval_symbol_subscript_token(off_s, entries)?;
            let off0 = off1 - 1;
            addr = addr.saturating_add(off0);
            len = if len_s.trim().is_empty() {
                if off0 >= len {
                    return None;
                }
                len - off0
            } else {
                eval_symbol_subscript_token(len_s, entries)?
            };
            CobFieldAttr::default_alphanumeric()
        } else {
            CobFieldAttr {
                field_type: ft,
                digits: dg,
                scale: sc,
                flags: fl,
                pic_ptr: core::ptr::null(),
            }
        };
        (len > 0).then_some((addr, len, attr))
    })
}
