//! Cohesive `watch_and_gpi_part2` submodule for `cob_lifecycle_abi`.

use super::runtime_context::c_str_or_empty;
#[cfg(target_family = "wasm")]
use std::sync::Mutex;
#[cfg(target_family = "wasm")]
use std::sync::OnceLock;

use super::watch_and_gpi::{resolve_live_symbol_target, resolve_target_symbol_module_name};

use super::{GpiCallStackSnapshot, cob_put_field_str, with_c_abi_state};

use crate::cob_types::{CobField, CobFieldAttr, cob_attr_to_move_desc, is_numeric_cob_type};

use coblang_dynload::ResolvedTargetKind;

use coblang_pic::decode_numeric_field;

use std::ffi::c_char;

#[cfg(unix)]
use std::sync::{Mutex, OnceLock};

/// Formats `(addr, len, attr)` into the printable representation expected by `cob_get_field_value`.
///
/// # Arguments
///
/// * `addr` - Resolved live storage byte address.
/// * `len` - Resolved byte length (`> 0`).
/// * `attr` - Effective [`CobFieldAttr`].
#[must_use]
pub(super) fn format_live_symbol_value(addr: usize, len: usize, attr: CobFieldAttr) -> String {
    #[expect(
        unsafe_code,
        reason = "Reads resolved live COBOL storage slice `addr[..len]`."
    )]
    // SAFETY: Caller resolved `addr[..len]` within registered COBOL storage.
    let bytes = unsafe { core::slice::from_raw_parts(addr as *const u8, len) };
    if !is_numeric_cob_type(attr.field_type) {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let move_desc = cob_attr_to_move_desc(len, attr);
    let Ok(parsed_dec) = decode_numeric_field(bytes, &move_desc) else {
        return String::from_utf8_lossy(bytes).into_owned();
    };
    let is_neg = parsed_dec.mantissa().is_negative();
    let mag_str = parsed_dec.mantissa().magnitude().to_string();
    let total_digits = usize::from(attr.digits).max(1);
    let padded = if mag_str.len() < total_digits {
        format!("{mag_str:0>total_digits$}")
    } else {
        mag_str
            .get(mag_str.len() - total_digits..)
            .unwrap_or(mag_str.as_str())
            .to_owned()
    };
    let body = if attr.scale > 0 {
        let sc = usize::try_from(attr.scale).unwrap_or(0).min(padded.len());
        let split_at = padded.len() - sc;
        let (int_p, frac_p) = padded.split_at(split_at);
        format!("{int_p}.{frac_p}")
    } else {
        padded
    };
    if is_neg { format!("-{body}") } else { body }
}

/// Copies `text` as a NUL-terminated string into `buf[..buflen]`.
///
/// # Arguments
///
/// * `buf` - Destination character buffer pointer.
/// * `buflen` - Byte capacity of `buf`.
/// * `text` - Source UTF-8 text to write.
///
/// # Safety
///
/// Non-null `buf` with `buflen > 0` must hold `buflen` writable bytes.
#[expect(
    unsafe_code,
    reason = "Writes bounded NUL-terminated C string into caller buffer."
)]
pub(super) unsafe fn write_c_buf_str(buf: *mut c_char, buflen: usize, text: &str) {
    if buf.is_null() || buflen == 0 {
        return;
    }
    let src = text.as_bytes();
    let copy_n = src.len().min(buflen.saturating_sub(1));
    // SAFETY: Caller guarantees `buf` holds `buflen` writable bytes.
    unsafe {
        let dst = buf.cast::<u8>();
        if copy_n > 0 {
            core::ptr::copy_nonoverlapping(src.as_ptr(), dst, copy_n);
        }
        *dst.add(copy_n) = 0;
    }
}

/// Symbolic field lookup (`cob_get_field_value`), formatting live COBOL storage into `buf`.
///
/// # Arguments
///
/// * `mod_name` - Optional module name C string pointer (`NULL` = active caller module).
/// * `expr` - Symbolic COBOL field expression C string pointer.
/// * `buflen` - Byte capacity of `buf`.
/// * `buf` - Destination C string buffer.
///
/// # Safety
///
/// Non-null `buf` with `buflen > 0` must hold `buflen` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_field_value` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_field_value(
    mod_name: *const c_char,
    expr: *const c_char,
    buflen: usize,
    buf: *mut c_char,
) -> i32 {
    if expr.is_null() {
        // SAFETY: Forwarded from caller preconditions.
        unsafe { write_c_buf_str(buf, buflen, "") };
        return 1;
    }
    // SAFETY: Nullable `mod_name` and non-null `expr` handled via `c_str_or_empty`.
    let mod_s = unsafe { c_str_or_empty(mod_name) };
    // SAFETY: Validated non-null `expr`.
    let expr_s = unsafe { c_str_or_empty(expr) };
    let mod_key = resolve_target_symbol_module_name(&mod_s);
    if let Some((addr, len, attr)) = resolve_live_symbol_target(&mod_key, &expr_s) {
        let formatted = format_live_symbol_value(addr, len, attr);
        // SAFETY: Forwarded from caller preconditions.
        unsafe { write_c_buf_str(buf, buflen, &formatted) };
        return 0;
    }
    let undef_msg = format!("{} is undefined", expr_s.trim());
    // SAFETY: Forwarded from caller preconditions.
    unsafe { write_c_buf_str(buf, buflen, &undef_msg) };
    1
}

/// Symbolic field store (`cob_put_field_value`), storing `buf` into live COBOL storage.
///
/// # Arguments
///
/// * `mod_name` - Optional module name C string pointer (`NULL` = active caller module).
/// * `expr` - Symbolic COBOL field expression C string pointer.
/// * `buflen` - Byte capacity of `buf`.
/// * `buf` - Source NUL-terminated C string buffer.
///
/// # Safety
///
/// Safe for nullable C string pointers; non-null `buf` must be NUL-terminated.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_put_field_value` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_put_field_value(
    mod_name: *const c_char,
    expr: *const c_char,
    buflen: usize,
    buf: *const c_char,
) -> i32 {
    _ = buflen;
    if expr.is_null() || buf.is_null() {
        return 1;
    }
    // SAFETY: Nullable `mod_name` and non-null `expr` handled via `c_str_or_empty`.
    let mod_s = unsafe { c_str_or_empty(mod_name) };
    // SAFETY: Validated non-null `expr`.
    let expr_s = unsafe { c_str_or_empty(expr) };
    let mod_key = resolve_target_symbol_module_name(&mod_s);
    let Some((addr, len, attr)) = resolve_live_symbol_target(&mod_key, &expr_s) else {
        return 1;
    };
    let fld = CobField {
        size: len,
        data: addr as *mut u8,
        attr: &raw const attr,
    };
    // SAFETY: `fld` references resolved writable COBOL storage and `buf` is non-null C string.
    i32::from(unsafe { cob_put_field_str(&raw const fld, buf) } != 0)
}

/// Symbolic watchpoint registration (`cob_watch_field_value`).
///
/// # Arguments
///
/// * `mod_name` - Optional module name C string pointer.
/// * `expr` - Symbolic COBOL field expression C string pointer.
///
/// # Safety
///
/// Non-null `mod_name` and `expr` must be NUL-terminated.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_watch_field_value` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_watch_field_value(
    mod_name: *const c_char,
    expr: *const c_char,
) -> i32 {
    if expr.is_null() {
        return 1;
    }
    // SAFETY: Nullable `mod_name` and non-null `expr` handled via `c_str_or_empty`.
    let raw_m = unsafe { c_str_or_empty(mod_name) };
    // SAFETY: Validated non-null `expr`.
    let e = unsafe { c_str_or_empty(expr) };
    let mod_key = resolve_target_symbol_module_name(&raw_m);
    let display_mod = if raw_m.trim().is_empty() {
        mod_key.to_ascii_lowercase()
    } else {
        raw_m.trim().to_owned()
    };
    let init_val = resolve_live_symbol_target(&mod_key, &e)
        .map_or_else(String::new, |(a, l, at)| format_live_symbol_value(a, l, at));
    with_c_abi_state(|st| st.watchpoints.push((display_mod, e, init_val)));
    0
}

/// Symbolic watchpoint evaluation hook (`cob_watch_check`).
///
/// # Arguments
///
/// * `mod_out` - Optional output buffer receiving matched module name.
/// * `fld_out` - Optional output buffer receiving matched expression name.
///
/// # Safety
///
/// Non-null `mod_out` and `fld_out` must point to writable character buffers.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_watch_check` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_watch_check(mod_out: *mut c_char, fld_out: *mut c_char) -> i32 {
    if !mod_out.is_null() {
        // SAFETY: Caller guarantees non-null `mod_out` has at least 1 writable byte.
        unsafe {
            *mod_out = 0;
        }
    }
    if !fld_out.is_null() {
        // SAFETY: Caller guarantees non-null `fld_out` has at least 1 writable byte.
        unsafe {
            *fld_out = 0;
        }
    }
    let snapshot = with_c_abi_state(|st| st.watchpoints.clone());
    for (idx, (disp_mod, expr_s, prev_val)) in snapshot.into_iter().enumerate() {
        let mod_key = disp_mod.to_ascii_uppercase();
        let Some((addr, len, attr)) = resolve_live_symbol_target(&mod_key, &expr_s) else {
            continue;
        };
        let cur_val = format_live_symbol_value(addr, len, attr);
        if cur_val != prev_val {
            with_c_abi_state(|st| {
                for wp in st.watchpoints.iter_mut().skip(idx).take(1) {
                    wp.2.clone_from(&cur_val);
                }
            });
            // SAFETY: Caller supplies >= 32-byte `mod_out` and >= 128-byte `fld_out` buffers when non-null.
            unsafe {
                write_c_buf_str(mod_out, 32, &disp_mod);
                write_c_buf_str(fld_out, 128, &expr_s);
            }
            return 1;
        }
    }
    0
}

/// Snapshots the active COBOL module stack from innermost frame (`index 0`) outward toward root.
#[must_use]
pub(super) fn snapshot_m12_and_c_abi_call_chain() -> Vec<String> {
    let mut popped: Vec<(String, String)> = Vec::new();
    loop {
        let (src, mod_id) = crate::m12_abi::current_module_source_and_id();
        if mod_id.is_empty() && src.is_empty() {
            break;
        }
        popped.push((src, mod_id));
        let _ignored = crate::m12_abi::coblang_rt_m12_leave_module();
    }
    for (src, mod_id) in popped.iter().rev() {
        #[expect(
            unsafe_code,
            reason = "Restores temporarily inspected `m12_abi` module stack entries."
        )]
        // SAFETY: `mod_id` and `src` are valid Rust `String` byte slices.
        unsafe {
            let _ignored = crate::m12_abi::coblang_rt_m12_enter_module(
                mod_id.as_ptr(),
                mod_id.len(),
                src.as_ptr(),
                src.len(),
            );
        }
    }
    let mut chain: Vec<String> = popped
        .into_iter()
        .map(|(_, m)| m.trim().to_owned())
        .filter(|m| !m.is_empty())
        .collect();
    if chain.is_empty() {
        with_c_abi_state(|st| {
            for f in st.module_stack.iter().rev() {
                let t = f.module_name.trim();
                if !t.is_empty() && t != "CBL_GET_PROGRAM_INFO" {
                    chain.push(t.to_owned());
                }
            }
        });
    }
    chain
}

/// Writes `name` into `name_buf[..*name_len_ptr]` according to `CBL_GET_PROGRAM_INFO` `flags`,
/// updating `*name_len_ptr` to `name.len()`.
///
/// # Arguments
///
/// * `name` - Program name string to copy.
/// * `flags` - `cblte-gpi-flags` bitmask (`bit 2` = NUL-pad remainder, otherwise space-pad).
/// * `name_buf` - Destination character buffer.
/// * `name_len_ptr` - In/out `u32` buffer capacity / actual length.
///
/// # Safety
///
/// Non-null `name_len_ptr` must point to a `u32`, and when `*name_len_ptr > 0`, non-null `name_buf`
/// must point to `*name_len_ptr` writable bytes.
#[expect(
    unsafe_code,
    reason = "Writes bounded program-name bytes for `CBL_GET_PROGRAM_INFO`."
)]
pub(super) unsafe fn write_gpi_program_name(
    name: &str,
    flags: u32,
    name_buf: *mut u8,
    name_len_ptr: *mut u32,
) {
    if name_len_ptr.is_null() {
        return;
    }
    // SAFETY: Validated non-null `name_len_ptr`.
    let cap = unsafe { core::ptr::read_unaligned(name_len_ptr) } as usize;
    let src = name.as_bytes();
    if !name_buf.is_null() && cap > 0 {
        let fill = if (flags & 4) != 0 { 0_u8 } else { b' ' };
        // SAFETY: Validated non-null `name_buf` and `cap > 0`.
        let dst = unsafe { core::slice::from_raw_parts_mut(name_buf, cap) };
        dst.fill(fill);
        for (d, &s) in dst.iter_mut().zip(src.iter()) {
            *d = s;
        }
    }
    // SAFETY: Validated non-null `name_len_ptr`.
    unsafe {
        core::ptr::write_unaligned(name_len_ptr, u32::try_from(src.len()).unwrap_or(0));
    }
}

/// Clean-room `CBL_GET_PROGRAM_INFO` runtime routine (`functions 0, 1, 2, and 3`).
///
/// # Arguments
///
/// * `func` - Operation selector (`0` = current program / init stack handle, `2` = next caller, `1`/`3` = free handle).
/// * `param_block` - Pointer to `28`-byte `cblt-prog-info-params` block.
/// * `name_buf` - Optional destination buffer receiving program name.
/// * `name_len_ptr` - Optional in/out `u32` buffer capacity / actual program-name length.
///
/// # Safety
///
/// Non-null `param_block` must point to at least `24` writable bytes (`size`, `flags`, `handle`, `prog_id`).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_GET_PROGRAM_INFO` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_GET_PROGRAM_INFO(
    func: u32,
    param_block: *mut u8,
    name_buf: *mut u8,
    name_len_ptr: *mut u32,
) -> i32 {
    if param_block.is_null() {
        return 255;
    }
    // SAFETY: `cblt-prog-info-params` has `flags: u32` at offset `4` and `handle: usize` at offset `8`.
    let (flags, handle_in) = unsafe {
        let fl = core::ptr::read_unaligned(param_block.add(4).cast::<u32>());
        let hd = core::ptr::read_unaligned(param_block.add(8).cast::<usize>());
        (fl, hd)
    };
    match func {
        0 => {
            let chain = snapshot_m12_and_c_abi_call_chain();
            let cur_name = chain.first().cloned().unwrap_or_default();
            if (flags & 1) != 0 {
                let callers: Vec<String> = chain.into_iter().skip(1).collect();
                let new_handle = with_c_abi_state(|st| {
                    let hid = st.next_gpi_handle;
                    st.next_gpi_handle = st.next_gpi_handle.saturating_add(1).max(1);
                    st.gpi_handles
                        .insert(hid, GpiCallStackSnapshot { callers, cursor: 0 });
                    hid
                });
                // SAFETY: Offset `8..16` inside `param_block` is `cblte-gpi-handle`.
                unsafe {
                    core::ptr::write_unaligned(param_block.add(8).cast::<usize>(), new_handle);
                }
            }
            if (flags & 2) != 0 {
                // SAFETY: Forwarded from caller preconditions.
                unsafe {
                    write_gpi_program_name(&cur_name, flags, name_buf, name_len_ptr);
                }
            }
            0
        }
        2 => {
            let next_opt = with_c_abi_state(|st| {
                let snap = st.gpi_handles.get_mut(&handle_in)?;
                let item = snap.callers.get(snap.cursor)?.clone();
                snap.cursor += 1;
                Some(item)
            });
            let Some(caller_name) = next_opt else {
                return 500;
            };
            if (flags & 2) != 0 {
                // SAFETY: Forwarded from caller preconditions.
                unsafe {
                    write_gpi_program_name(&caller_name, flags, name_buf, name_len_ptr);
                }
            }
            0
        }
        1 | 3 => {
            let _ignored = with_c_abi_state(|st| st.gpi_handles.remove(&handle_in));
            // SAFETY: Offset `8..16` inside `param_block` is `cblte-gpi-handle`.
            unsafe {
                core::ptr::write_unaligned(param_block.add(8).cast::<usize>(), 0);
            }
            0
        }
        _ => 255,
    }
}

/// Returns the retained list of static translation-unit COBOL entrypoints registered via `@llvm.global_ctors`.
pub(super) fn static_tu_entries_slot()
-> &'static Mutex<Vec<(String, coblang_dynload::ResolvedEntrySymbol)>> {
    /// Persistent static TU module descriptors re-applied after `cob_tidy` registry clears.
    static STATIC_TU_ENTRIES: OnceLock<Mutex<Vec<(String, coblang_dynload::ResolvedEntrySymbol)>>> =
        OnceLock::new();
    STATIC_TU_ENTRIES.get_or_init(|| Mutex::new(Vec::new()))
}

/// Re-applies all static translation-unit COBOL entrypoints into [`coblang_dynload::register_static_tu_entry`].
pub fn restore_static_tu_entries() {
    let guard = static_tu_entries_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for (name, sym) in guard.iter() {
        coblang_dynload::register_static_tu_entry(name, *sym);
    }
}

/// Invokes the `CANCEL` working-storage reset hook on every statically registered COBOL translation unit (`cob_tidy` / `dlmopen`).
pub fn reset_all_static_tu_entries() {
    let entries: Vec<coblang_dynload::ResolvedEntrySymbol> = static_tu_entries_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .map(|(_, sym)| *sym)
        .collect();
    for sym in entries {
        let _ignored = sym.reset_state();
    }
}

/// Registers a statically compiled COBOL `PROGRAM-ID` or `ENTRY` point in the current-process static TU table.
///
/// Invoked automatically by compiler-synthesized `@__coblang_register_tu` constructors in `@llvm.global_ctors`
/// so dynamic `CALL WS-PROG` resolves in-binary COBOL subprograms in `O(1)` on WebAssembly and static executables.
/// An optional `"\t<flags>"` suffix on `name_ptr` encodes bit `1` (`is_nonrec_initial`) and bit `2` (`has_chaining`).
///
/// # Arguments
///
/// * `name_ptr` - UTF-8 / ASCII program or entry name pointer (with optional `"\t<flags>"` metadata suffix).
/// * `name_len` - Byte length of `name_ptr`.
/// * `entry_fn` - Zero-argument COBOL procedure entrypoint (`extern "C" fn() -> i32`).
/// * `thunk_fn` - Optional uniform `CobolThunkFn` (`extern "C" fn(i32, *const u64) -> i64`).
/// * `cancel_fn` - Optional `CANCEL` state-reset hook (`extern "C" fn()`).
///
/// # Safety
///
/// When `name_len > 0` and `name_ptr` is non-null, `name_ptr` must reference `name_len` readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_register_static_entry` C-ABI constructor helper."
)]
pub unsafe extern "C" fn coblang_rt_register_static_entry(
    name_ptr: *const u8,
    name_len: usize,
    entry_fn: Option<extern "C" fn() -> i32>,
    thunk_fn: Option<coblang_dynload::CobolThunkFn>,
    cancel_fn: Option<extern "C" fn()>,
) {
    if name_ptr.is_null() || name_len == 0 {
        return;
    }
    let Some(ef) = entry_fn else {
        return;
    };
    // SAFETY: Caller guarantees `name_ptr` has `name_len` readable bytes.
    let raw_name = unsafe { core::slice::from_raw_parts(name_ptr, name_len) };
    let full = String::from_utf8_lossy(raw_name);
    let (raw_logical, flags_bits) = match full.split_once('\t') {
        Some((l, f)) => (l.trim(), f.trim().parse::<u8>().unwrap_or(0)),
        None => (full.trim(), 0),
    };
    if raw_logical.is_empty() {
        return;
    }
    let name = raw_logical.to_owned();
    let base_sym = if (flags_bits & 16) != 0 {
        let alias_addr = thunk_fn.map(|tf| (tf as *const ()).expose_provenance());
        coblang_dynload::ResolvedEntrySymbol::from_cobol_in_binary(ef, alias_addr, cancel_fn)
    } else {
        thunk_fn.map_or_else(
            || coblang_dynload::ResolvedEntrySymbol::from_cobol_in_binary(ef, None, cancel_fn),
            |tf| coblang_dynload::ResolvedEntrySymbol::from_thunk(ef, tf, cancel_fn),
        )
    };
    let mut sym = base_sym.with_program_flags(coblang_dynload::EntryProgramFlags::from_abi_bits(
        flags_bits,
    ));
    if (flags_bits & 4) != 0 {
        sym = sym.with_target_kind(ResolvedTargetKind::CompanionC);
    }
    if (flags_bits & 8) != 0 && coblang_dynload::lookup_static_tu_entry(&name).is_some() {
        return;
    }
    coblang_dynload::register_static_tu_entry(&name, sym);
    let mut guard = static_tu_entries_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, existing)) = guard.iter_mut().find(|(k, _)| k == &name) {
        *existing = sym;
    } else {
        guard.push((name, sym));
    }
}
