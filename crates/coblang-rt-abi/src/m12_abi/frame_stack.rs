//! Cohesive `frame_stack` submodule for `m12_abi`.

use super::dispatch_math_dt_str::eval_core_numeric_intrinsic;
use super::locale_and_charset::{evaluate_bytes_frame, scan_cstr_bytes};
use super::{
    ARENA_RING_SLOTS, ActiveModuleEntry, ActiveSeriesCollector, BytesArgTag, CobUdfEntryFn,
    M12_EPOCH, M12EvalFrame, M12ProcessState, M12ThreadState, NationalCharsetMode, StagedM12Arg,
};
use crate::m12_abi::M12_TLS;
use crate::m13_abi::note_runtime_exception;
use crate::{read_raw_slice, resolve_dynamic_module};
use coblang_decimal::FixedDecimal;
use coblang_intrinsics::IntrinsicId;
use coblang_intrinsics::datetime::ClockSnapshot;
use coblang_intrinsics::meta_unicode::Uuid4Generator;
use coblang_intrinsics::stats::RandomGenerator;
use coblang_pic::DecimalPointKind;
use coblang_rt_core::exceptions::ExceptionCode;
use coblang_rt_core::field_ops::{RefModLengthArg, RuntimeBoundFailureMode, evaluate_refmod_bound};
use coblang_rt_core::with_global_runtime;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::{Mutex, MutexGuard, OnceLock};

impl BytesArgTag {
    /// Decodes a C-ABI `cat_code` integer into [`BytesArgTag`].
    ///
    /// # Arguments
    ///
    /// * `code` - Raw integer category code (`0..=3`, or `< 0` for `-max_chars` on `PIC U(n)`).
    #[must_use]
    pub(super) const fn from_abi(code: i32) -> Self {
        if code < 0 {
            return Self::Utf8FixedChars(code.unsigned_abs());
        }
        match code {
            1 => Self::NationalUtf16,
            2 => Self::Utf8,
            3 => Self::PointerSlot,
            _ => Self::Alphanumeric,
        }
    }
}

impl Default for M12ThreadState {
    /// Initializes an empty [`M12ThreadState`] with pre-allocated frame and arena capacity.
    fn default() -> Self {
        Self {
            epoch: M12_EPOCH.load(std::sync::atomic::Ordering::Acquire),
            frames: Vec::with_capacity(4),
            spare_frames: Vec::with_capacity(4),
            module_stack: Vec::with_capacity(4),
            arena_ring: Vec::with_capacity(ARENA_RING_SLOTS),
            arena_cursor: 0,
        }
    }
}

/// Executes `f` with exclusive access to the calling thread's [`M12ThreadState`].
///
/// # Arguments
///
/// * `f` - Closure mutating [`M12ThreadState`].
#[inline]
pub(super) fn with_m12_tls<R>(f: impl FnOnce(&mut M12ThreadState) -> R) -> R {
    M12_TLS.with_borrow_mut(|opt| {
        let cur_epoch = M12_EPOCH.load(std::sync::atomic::Ordering::Acquire);
        let tls = opt.get_or_insert_with(M12ThreadState::default);
        if tls.epoch != cur_epoch {
            tls.epoch = cur_epoch;
            tls.frames.clear();
            tls.module_stack.clear();
        }
        f(tls)
    })
}

impl Default for M12ProcessState {
    /// Initializes an empty [`M12ProcessState`] with seeded PRNG, `UUIDv4`, and compile timestamp.
    fn default() -> Self {
        Self {
            rng: RandomGenerator::new(),
            uuid_gen: Uuid4Generator::from_system_clock(),
            nested_root_map: BTreeMap::new(),
            udf_registry: BTreeMap::new(),
            compile_clock: ClockSnapshot::now_system_utc(),
        }
    }
}

/// Returns the singleton [`M12ProcessState`] mutex.
pub(super) fn global_m12_state() -> &'static Mutex<M12ProcessState> {
    /// Singleton M12 staging and module-stack mutex.
    static STATE: OnceLock<Mutex<M12ProcessState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(M12ProcessState::default()))
}

/// Locks [`global_m12_state`], recovering cleanly if poisoned.
pub(super) fn lock_m12() -> MutexGuard<'static, M12ProcessState> {
    global_m12_state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Resets transient M12 evaluation frames, PRNG seed, and module stack on `cob_tidy` (preserving static `udf_registry`).
pub fn reset_m12_state() {
    let next_epoch = M12_EPOCH
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
        .wrapping_add(1);
    with_m12_tls(|tls| {
        tls.epoch = next_epoch;
        tls.frames.clear();
        tls.module_stack.clear();
    });
    let mut st = lock_m12();
    st.rng = RandomGenerator::new();
}

/// Pins `bytes` in the ring arena and returns a stable `(ptr, len)` pair valid for at least [`ARENA_RING_SLOTS`] evaluations.
///
/// # Arguments
///
/// * `tls` - Calling thread's [`M12ThreadState`].
/// * `bytes` - Result byte vector (`empty` returns `(non-null dangling, 0)`).
pub(super) fn pin_arena_bytes(tls: &mut M12ThreadState, bytes: Vec<u8>) -> (*const u8, i64) {
    if bytes.is_empty() {
        return (std::ptr::NonNull::<u8>::dangling().as_ptr(), 0);
    }
    let len_i64 = i64::try_from(bytes.len()).unwrap_or(0);
    let ptr = bytes.as_ptr();
    if tls.arena_ring.len() < ARENA_RING_SLOTS {
        tls.arena_ring.push(bytes);
    } else {
        let idx = tls.arena_cursor % ARENA_RING_SLOTS;
        let _ignored = tls.arena_ring.get_mut(idx).map(|slot| *slot = bytes);
        tls.arena_cursor = tls.arena_cursor.wrapping_add(1);
    }
    (ptr, len_i64)
}

/// Decodes a raw `(ptr, len)` C slice as UTF-8 into `out` in-place, writing `default` if invalid/null.
///
/// # Arguments
///
/// * `ptr` - Raw byte pointer.
/// * `len` - Byte length.
/// * `default` - Fallback string when `(ptr, len)` is null or empty.
/// * `out` - Destination `String` buffer (cleared and populated in place).
///
/// # Safety
///
/// Non-zero `(ptr, len)` must reference readable bytes when non-null.
#[expect(unsafe_code, reason = "Internal helper wrapping read_raw_slice.")]
pub(super) unsafe fn decode_c_utf8_into(
    ptr: *const u8,
    len: usize,
    default: &str,
    out: &mut String,
) {
    out.clear();
    // SAFETY: Forwarded from caller preconditions.
    match unsafe { read_raw_slice(ptr, len, "m12_abi", "utf8") } {
        Ok(b) if !b.is_empty() => match core::str::from_utf8(b) {
            Ok(s) => out.push_str(s),
            Err(_) => out.push_str(&String::from_utf8_lossy(b)),
        },
        _ => out.push_str(default),
    }
}

/// Decodes a raw `(ptr, len)` C slice as UTF-8, returning `default` if invalid/null.
///
/// # Arguments
///
/// * `ptr` - Raw byte pointer.
/// * `len` - Byte length.
/// * `default` - Fallback string when `(ptr, len)` is null or empty.
///
/// # Safety
///
/// Non-zero `(ptr, len)` must reference readable bytes when non-null.
#[expect(unsafe_code, reason = "Internal helper wrapping decode_c_utf8_into.")]
pub(super) unsafe fn decode_c_utf8_or(ptr: *const u8, len: usize, default: &str) -> String {
    let mut out = String::new();
    // SAFETY: Forwarded from caller preconditions.
    unsafe { decode_c_utf8_into(ptr, len, default, &mut out) };
    out
}

/// Pushes `(module_id, source_file)` onto the active module reflection stack on unit entry.
///
/// # Arguments
///
/// * `mod_ptr` - UTF-8 `PROGRAM-ID` / `FUNCTION-ID` bytes.
/// * `mod_len` - Byte length of `mod_ptr`.
/// * `src_ptr` - UTF-8 source filename bytes.
/// * `src_len` - Byte length of `src_ptr`.
///
/// # Safety
///
/// Non-zero `(mod_ptr, mod_len)` and `(src_ptr, src_len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `MODULE-*` stack push C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m12_enter_module(
    mod_ptr: *const u8,
    mod_len: usize,
    src_ptr: *const u8,
    src_len: usize,
) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let mod_spec = unsafe { decode_c_utf8_or(mod_ptr, mod_len, "") };
    // SAFETY: Forwarded from caller preconditions.
    let src_s = unsafe { decode_c_utf8_or(src_ptr, src_len, "") };
    let mut parts = mod_spec.split('\t');
    let own_name = parts.next().unwrap_or("").to_owned();
    let root_name = {
        let mut st = lock_m12();
        let r = st
            .nested_root_map
            .get(&own_name)
            .cloned()
            .unwrap_or_else(|| own_name.clone());
        for child in parts {
            if !child.is_empty() {
                let _ignored = st
                    .nested_root_map
                    .entry(child.to_owned())
                    .or_insert_with(|| r.clone());
            }
        }
        r
    };
    with_m12_tls(|tls| {
        tls.module_stack.push(ActiveModuleEntry {
            module_id: own_name,
            root_module_id: root_name,
            source_file: src_s,
        });
    });
    0
}

/// Pops the top `(module_id, source_file)` entry from the active module reflection stack on unit exit.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `MODULE-*` stack pop C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m12_leave_module() -> i32 {
    with_m12_tls(|tls| {
        let _ignored = tls.module_stack.pop();
    });
    0
}

/// Returns the active `(source_file, module_id)` from the top of `M12ThreadState::module_stack`.
#[must_use]
pub fn current_module_source_and_id() -> (String, String) {
    with_m12_tls(|tls| {
        tls.module_stack.last().map_or_else(
            || (String::new(), String::new()),
            |m| (m.source_file.clone(), m.module_id.clone()),
        )
    })
}

/// Returns the activating caller's `MODULE-ID` (`module_stack[len - 2]`), or an empty string at top level.
#[must_use]
pub fn current_module_caller_id() -> String {
    with_m12_tls(|tls| {
        tls.module_stack
            .len()
            .checked_sub(2)
            .and_then(|i| tls.module_stack.get(i))
            .map_or_else(String::new, |m| m.module_id.clone())
    })
}

/// Registers a compiled `FUNCTION-ID` User-Defined Function in the process-wide UDF registry.
///
/// # Arguments
///
/// * `name_ptr` - UTF-8 external function name bytes.
/// * `name_len` - Byte length of `name_ptr`.
/// * `fn_ptr` - Compiled [`CobUdfEntryFn`] address cast to `*const c_void`.
///
/// # Safety
///
/// `(name_ptr, name_len)` must be readable and `fn_ptr` must be a valid [`CobUdfEntryFn`] symbol.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `FUNCTION-ID` registration C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m12_register_udf(
    name_ptr: *const u8,
    name_len: usize,
    fn_ptr: *const c_void,
) -> i32 {
    if fn_ptr.is_null() {
        return -1;
    }
    // SAFETY: Forwarded from caller preconditions.
    let Ok(name_b) =
        (unsafe { read_raw_slice(name_ptr, name_len, "coblang_rt_m12_register_udf", "name") })
    else {
        return -1;
    };
    let key = String::from_utf8_lossy(name_b).to_ascii_uppercase();
    // SAFETY: `fn_ptr` is a compiled `@__cobol_udf_*` function matching `CobUdfEntryFn`.
    let entry: CobUdfEntryFn =
        unsafe { std::mem::transmute::<*const c_void, CobUdfEntryFn>(fn_ptr) };
    let _ignored = lock_m12().udf_registry.insert(key, entry);
    0
}

/// Invokes a registered or dynamically loaded `FUNCTION-ID` User-Defined Function by external name.
///
/// # Arguments
///
/// * `name_ptr` - UTF-8 external UDF name bytes.
/// * `name_len` - Byte length of `name_ptr`.
/// * `argc` - Argument count (`>= 0`).
/// * `argv_ptrs` - Array of `argc` argument data pointers (individual entries may be null for `OMITTED`).
/// * `argv_lens` - Array of `argc` argument byte lengths.
/// * `ret_ptr` - Mutable `RETURNING` buffer pointer.
/// * `ret_len` - Byte length of `ret_ptr`.
///
/// # Safety
///
/// Pointer/length buffers must be valid for the duration of the call.
#[expect(
    unsafe_code,
    reason = "Audited clean-room cross-unit `FUNCTION-ID` invocation C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m12_invoke_udf(
    name_ptr: *const u8,
    name_len: usize,
    argc: i32,
    argv_ptrs: *const *mut u8,
    argv_lens: *const usize,
    ret_ptr: *mut u8,
    ret_len: usize,
) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(name_b) =
        (unsafe { read_raw_slice(name_ptr, name_len, "coblang_rt_m12_invoke_udf", "name") })
    else {
        return -1;
    };
    let raw_name = String::from_utf8_lossy(name_b);
    let key = raw_name.to_ascii_uppercase();

    let mut found = { lock_m12().udf_registry.get(&key).copied() };
    if found.is_none() {
        crate::cob_builtins_abi::ensure_all_runtime_builtins_registered();
        let env_val = crate::rt_pal::rt_env_var("COB_LIBRARY_PATH");
        let _ignored = resolve_dynamic_module(&raw_name, env_val.as_deref());
        found = lock_m12().udf_registry.get(&key).copied();
    }
    let Some(func_fn) = found else {
        note_runtime_exception(ExceptionCode::EcProgramNotFound, "FUNCTION", "", true);
        return -1;
    };

    // SAFETY: Invokes compiled UDF with caller-supplied argument arrays and `RETURNING` buffer.
    unsafe { func_fn(argc, argv_ptrs, argv_lens, ret_ptr, ret_len) }
}

/// Begins a new re-entrant intrinsic evaluation frame.
///
/// # Arguments
///
/// * `abi_code` - Positive `IntrinsicId::to_abi_code()`, or negative `HirExtIntrinsic` code (`-1..-5`).
/// * `dec_is_comma` - Non-zero when `DECIMAL-POINT IS COMMA` is active.
#[expect(
    unsafe_code,
    reason = "Audited clean-room intrinsic frame prologue C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m12_begin(abi_code: i32, dec_is_comma: i32) -> i32 {
    let dec_point = if dec_is_comma != 0 {
        DecimalPointKind::Comma
    } else {
        DecimalPointKind::Period
    };
    with_m12_tls(|tls| {
        let mut frame = tls.spare_frames.pop().unwrap_or_else(|| M12EvalFrame {
            abi_code: 0,
            dec_point: DecimalPointKind::Period,
            currency_sign: String::with_capacity(4),
            collating_ranks: None,
            location: String::with_capacity(64),
            args: Vec::with_capacity(4),
            spare_bufs: Vec::with_capacity(4),
            open_series: None,
            iso2023_mode: false,
            nat_charset: NationalCharsetMode::Utf16,
            display_nat_le: false,
        });
        frame.abi_code = abi_code;
        frame.dec_point = dec_point;
        frame.currency_sign.clear();
        frame.currency_sign.push('$');
        frame.collating_ranks = None;
        frame.location.clear();
        frame.args.clear();
        frame.open_series = None;
        frame.iso2023_mode = false;
        frame.nat_charset = NationalCharsetMode::Utf16;
        frame.display_nat_le = false;
        tls.frames.push(frame);
    });
    0
}

/// Attaches unit formatting/collation/location context to the active intrinsic evaluation frame.
///
/// # Arguments
///
/// * `curr_ptr` - Active currency symbol bytes.
/// * `curr_len` - Byte length of `curr_ptr`.
/// * `coll_ptr` - Optional 256-byte `PROGRAM COLLATING SEQUENCE` rank table (`coll_len == 256`).
/// * `coll_len` - Byte length of `coll_ptr` (`0` when native ASCII).
/// * `loc_ptr` - Formatted ISO location `"<unit>; <proc>; <line>"`.
/// * `loc_len` - Byte length of `loc_ptr`.
///
/// # Safety
///
/// Non-zero pointer/length slices must reference readable memory.
#[expect(
    unsafe_code,
    reason = "Audited clean-room intrinsic context setter C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m12_set_context(
    curr_ptr: *const u8,
    curr_len: usize,
    coll_ptr: *const u8,
    coll_len: usize,
    loc_ptr: *const u8,
    loc_len: usize,
) -> i32 {
    let coll_opt = if coll_len == 256 && !coll_ptr.is_null() {
        let mut buf = [0_u8; 256];
        // SAFETY: Validated non-null `coll_ptr` and `coll_len == 256` above.
        buf.copy_from_slice(unsafe { core::slice::from_raw_parts(coll_ptr, 256) });
        Some(buf)
    } else {
        None
    };

    with_m12_tls(|tls| {
        if let Some(frame) = tls.frames.last_mut() {
            // SAFETY: Forwarded from caller preconditions.
            unsafe { decode_c_utf8_into(curr_ptr, curr_len, "$", &mut frame.currency_sign) };
            frame.collating_ranks = coll_opt;
            // SAFETY: Forwarded from caller preconditions.
            unsafe { decode_c_utf8_into(loc_ptr, loc_len, "", &mut frame.location) };
        } else {
            // Validate slices even when no active frame exists so invalid pointers are safely exercised.
            let mut scratch = String::new();
            // SAFETY: Forwarded from caller preconditions.
            unsafe {
                decode_c_utf8_into(curr_ptr, curr_len, "$", &mut scratch);
                decode_c_utf8_into(loc_ptr, loc_len, "", &mut scratch);
            }
        }
    });
    0
}

/// Pops the top [`FixedDecimal`] from `rt.decimal_stack_mut()` and appends it to the active M12 frame (or open `ALL` series).
#[expect(
    unsafe_code,
    reason = "Audited clean-room numeric intrinsic argument push C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m12_pop_dec_arg() -> i32 {
    let val = with_global_runtime(|rt| {
        rt.decimal_stack_mut()
            .pop_decimal()
            .unwrap_or(FixedDecimal::ZERO)
    });
    with_m12_tls(|tls| {
        if let Some(frame) = tls.frames.last_mut() {
            if let Some(ActiveSeriesCollector::Numeric(vec)) = &mut frame.open_series {
                vec.push(val);
            } else {
                frame.args.push(StagedM12Arg::Decimal(val));
            }
        }
    });
    0
}

/// Appends a byte-slice (or 8-byte `USAGE POINTER` slot when `cat_code == 3`) argument to the active M12 frame.
/// Decodes a native pointer address (`4`-byte ILP32 or `8`-byte LP64/LLP64) from `raw`.
///
/// # Arguments
///
/// * `raw` - Raw pointer-slot bytes.
/// * `ptr_bytes` - Target pointer byte width (`4` or `8`).
#[must_use]
pub fn decode_pointer_slot_bytes(raw: &[u8], ptr_bytes: usize) -> usize {
    if ptr_bytes == 4 {
        raw.get(..4)
            .and_then(|b| <[u8; 4]>::try_from(b).ok())
            .map_or(0_usize, |arr| {
                usize::try_from(u32::from_ne_bytes(arr)).unwrap_or(0)
            })
    } else {
        raw.get(..8)
            .and_then(|b| <[u8; 8]>::try_from(b).ok())
            .map_or(0_usize, |arr| {
                usize::try_from(u64::from_ne_bytes(arr)).unwrap_or(0)
            })
    }
}

/// Pushes a byte-slice or pointer-slot argument onto the active M12 intrinsic evaluation frame.
///
/// # Arguments
///
/// * `ptr` - Source byte slice pointer (or pointer variable address when `cat_code == 3`).
/// * `len` - Byte length of `ptr`.
/// * `cat_code` - `0` = Alphanumeric, `1` = `NationalUtf16`, `2` = Utf8, `3` = `PointerSlot`.
///
/// # Safety
///
/// Non-zero `(ptr, len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room bytes/pointer intrinsic argument push C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m12_push_bytes_arg(
    ptr: *const u8,
    len: usize,
    cat_code: i32,
) -> i32 {
    let tag = BytesArgTag::from_abi(cat_code);
    // SAFETY: Forwarded from caller preconditions.
    let Ok(raw) = (unsafe { read_raw_slice(ptr, len, "coblang_rt_m12_push_bytes_arg", "ptr") })
    else {
        return -1;
    };
    with_m12_tls(|tls| {
        if let Some(frame) = tls.frames.last_mut() {
            if tag == BytesArgTag::PointerSlot {
                let addr = decode_pointer_slot_bytes(raw, size_of::<usize>());
                frame.args.push(StagedM12Arg::RawPointer(addr));
            } else if cat_code == 4 {
                let mut swapped = frame
                    .spare_bufs
                    .pop()
                    .unwrap_or_else(|| Vec::with_capacity(raw.len()));
                swapped.clear();
                swapped.reserve(raw.len());
                for pair in raw.as_chunks::<2>().0 {
                    swapped.push(pair[1]);
                    swapped.push(pair[0]);
                }
                if let Some(&rem) = raw.as_chunks::<2>().1.first() {
                    swapped.push(rem);
                }
                if let Some(ActiveSeriesCollector::Bytes(vec)) = &mut frame.open_series {
                    vec.push(swapped);
                } else {
                    frame
                        .args
                        .push(StagedM12Arg::Bytes(swapped, BytesArgTag::NationalUtf16));
                }
            } else if let Some(ActiveSeriesCollector::Bytes(vec)) = &mut frame.open_series {
                vec.push(raw.to_vec());
            } else {
                let mut buf = frame
                    .spare_bufs
                    .pop()
                    .unwrap_or_else(|| Vec::with_capacity(raw.len()));
                buf.clear();
                buf.extend_from_slice(raw);
                frame.args.push(StagedM12Arg::Bytes(buf, tag));
            }
        }
    });
    0
}

/// Appends a canonical uppercase modifier keyword (`LEADING`, `TRAILING`, `SYSTEM-OFFSET`, etc.) to the active M12 frame.
///
/// # Arguments
///
/// * `ptr` - UTF-8 keyword bytes.
/// * `len` - Byte length of `ptr`.
///
/// # Safety
///
/// Non-zero `(ptr, len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room keyword intrinsic argument push C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m12_push_keyword_arg(ptr: *const u8, len: usize) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(raw) = (unsafe { read_raw_slice(ptr, len, "coblang_rt_m12_push_keyword_arg", "ptr") })
    else {
        return -1;
    };
    with_m12_tls(|tls| {
        if let Some(frame) = tls.frames.last_mut() {
            match raw {
                b"__ISO2023__" => frame.iso2023_mode = true,
                b"__NAT_EBCDIC__" => frame.nat_charset = NationalCharsetMode::Ibm1140Ebcdic,
                b"__DISPLAY_NAT_LE__" => frame.display_nat_le = true,
                b"__M12_FULL__" => {}
                _ => {
                    let kw = String::from_utf8_lossy(raw).to_ascii_uppercase();
                    frame.args.push(StagedM12Arg::Keyword(kw));
                }
            }
        }
    });
    0
}

/// Appends an `OMITTED` placeholder argument to the active M12 frame.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `OMITTED` intrinsic argument push C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m12_push_omitted_arg() -> i32 {
    with_m12_tls(|tls| {
        if let Some(frame) = tls.frames.last_mut() {
            frame.args.push(StagedM12Arg::Omitted);
        }
    });
    0
}

/// Appends a compile-time algebraic type probe (`HIGHEST-ALGEBRAIC`, `LOWEST-ALGEBRAIC`, `SMALLEST-ALGEBRAIC`).
///
/// # Arguments
///
/// * `digits` - Total decimal digits (`0` encodes IEEE binary float width in `scale`).
/// * `scale` - Decimal scale factor (or `1`/`2`/`3` for `COMP-1`/`COMP-2`/`FLOAT-EXTENDED`).
/// * `signed_flag` - Non-zero when signed.
#[expect(
    unsafe_code,
    reason = "Audited clean-room algebraic probe push C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m12_push_alg_probe(digits: i32, scale: i32, signed_flag: i32) -> i32 {
    with_m12_tls(|tls| {
        if let Some(frame) = tls.frames.last_mut() {
            frame.args.push(StagedM12Arg::AlgProbe {
                digits,
                scale,
                signed: signed_flag != 0,
            });
        }
    });
    0
}

/// Opens an `ALL` table-slice collector on the active M12 frame (`is_numeric != 0` for numeric tables).
///
/// # Arguments
///
/// * `is_numeric` - Non-zero for numeric table slices, `0` for alphanumeric/national table slices.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `ALL` table-slice begin C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m12_series_begin(is_numeric: i32) -> i32 {
    with_m12_tls(|tls| {
        if let Some(frame) = tls.frames.last_mut() {
            frame.open_series = Some(if is_numeric != 0 {
                ActiveSeriesCollector::Numeric(Vec::new())
            } else {
                ActiveSeriesCollector::Bytes(Vec::new())
            });
        }
    });
    0
}

/// Closes the active `ALL` table-slice collector and commits it as a single slice argument on the M12 frame.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `ALL` table-slice end C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m12_series_end() -> i32 {
    with_m12_tls(|tls| {
        if let Some(frame) = tls.frames.last_mut()
            && let Some(coll) = frame.open_series.take()
        {
            match coll {
                ActiveSeriesCollector::Numeric(v) => frame.args.push(StagedM12Arg::NumericSlice(v)),
                ActiveSeriesCollector::Bytes(v) => frame.args.push(StagedM12Arg::BytesSlice(v)),
            }
        }
    });
    0
}

/// Pops the active M12 frame, evaluates the numeric/integer intrinsic, and pushes the resulting
/// [`FixedDecimal`] onto `rt.decimal_stack_mut()` (recording `EC-ARGUMENT-FUNCTION` and pushing `0` on domain error).
#[expect(
    unsafe_code,
    reason = "Audited clean-room numeric intrinsic evaluation C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m12_eval_to_dec() -> i32 {
    let popped = with_m12_tls(|tls| tls.frames.pop());
    let Some(mut frame) = popped else {
        with_global_runtime(|rt| rt.decimal_stack_mut().push_decimal(FixedDecimal::ZERO));
        return -1;
    };
    let res = evaluate_numeric_frame(&frame);
    let rc = match res {
        Ok(dec) => {
            with_global_runtime(|rt| rt.decimal_stack_mut().push_decimal(dec));
            0
        }
        Err((ec, fallback)) => {
            note_runtime_exception(ec, "FUNCTION", &frame.location, true);
            with_global_runtime(|rt| rt.decimal_stack_mut().push_decimal(fallback));
            1
        }
    };
    recycle_frame_args(&mut frame);
    with_m12_tls(|tls| tls.spare_frames.push(frame));
    rc
}

/// Recycles `StagedM12Arg::Bytes` buffers into `frame.spare_bufs` and clears `frame.args`.
///
/// # Arguments
///
/// * `frame` - Completed [`M12EvalFrame`] being returned to `spare_frames`.
pub(super) fn recycle_frame_args(frame: &mut M12EvalFrame) {
    for arg in frame.args.drain(..) {
        if let StagedM12Arg::Bytes(mut b, _) = arg
            && b.capacity() <= 4096
            && frame.spare_bufs.len() < 8
        {
            b.clear();
            frame.spare_bufs.push(b);
        }
    }
}

/// Pops the active M12 frame, evaluates the alphanumeric/national intrinsic, pins its result in the
/// ring arena, and writes `(*out_ptr, *out_len)`.
///
/// # Arguments
///
/// * `out_ptr` - Output slot receiving `*const u8`.
/// * `out_len` - Output slot receiving byte length (`i64`).
///
/// # Safety
///
/// `out_ptr` and `out_len` must be non-null writable stack pointers.
#[expect(
    unsafe_code,
    reason = "Audited clean-room alphanumeric/national intrinsic evaluation C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m12_eval_bytes(
    out_ptr: *mut *const u8,
    out_len: *mut i64,
) -> i32 {
    if out_ptr.is_null() || out_len.is_null() {
        return -1;
    }
    let popped = with_m12_tls(|tls| tls.frames.pop());
    let Some(mut frame) = popped else {
        // SAFETY: Validated non-null `out_ptr` and `out_len` above.
        unsafe {
            *out_ptr = std::ptr::NonNull::<u8>::dangling().as_ptr();
            *out_len = 0;
        }
        return -1;
    };
    let disp_le = frame.display_nat_le;
    let (mut bytes, status) = match evaluate_bytes_frame(&frame) {
        Ok(b) => (b, 0),
        Err((ec, fallback)) => {
            note_runtime_exception(ec, "FUNCTION", &frame.location, true);
            (fallback, 1)
        }
    };
    if disp_le {
        for pair in bytes.as_chunks_mut::<2>().0 {
            pair.swap(0, 1);
        }
    }
    recycle_frame_args(&mut frame);
    let (p, l) = with_m12_tls(|tls| {
        tls.spare_frames.push(frame);
        pin_arena_bytes(tls, bytes)
    });
    // SAFETY: Validated non-null `out_ptr` and `out_len` above.
    unsafe {
        *out_ptr = p;
        *out_len = l;
    }
    status
}

/// Applies 1-based COBOL reference modification `(off_1based : [len_opt])` to a function result byte slice.
///
/// # Arguments
///
/// * `in_ptr` - Input result pointer.
/// * `in_len` - Input byte length (`>= 0`).
/// * `is_national` - Non-zero when `in_ptr` is UTF-16BE (`2` bytes per character position).
/// * `off_1based` - 1-based character offset.
/// * `len_opt` - Explicit character length (`>= 0`), or `< 0` when length was omitted.
/// * `has_explicit_len` - Non-zero when `len` was explicitly written in `(off:len)`.
/// * `check_enabled` - Non-zero when `EC-BOUND-REF-MOD` checking is active.
/// * `is_fatal` - Non-zero when CLI `-debug` / `-fec=` fatal abort is active without declaratives.
/// * `loc_ptr` - UTF-8 source location string.
/// * `loc_len` - Byte length of `loc_ptr`.
/// * `out_ptr` - Output sliced pointer.
/// * `out_len` - Output sliced byte length.
///
/// # Safety
///
/// Input slice and output slots must reference valid memory.
#[expect(
    unsafe_code,
    reason = "Audited clean-room function reference-modification C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m12_apply_refmod(
    in_ptr: *const u8,
    in_len: i64,
    is_national: i32,
    off_1based: i64,
    len_opt: i64,
    has_explicit_len: i32,
    check_enabled: i32,
    is_fatal: i32,
    loc_ptr: *const u8,
    loc_len: usize,
    out_ptr: *mut *const u8,
    out_len: *mut i64,
) -> i32 {
    if out_ptr.is_null() || out_len.is_null() {
        return -1;
    }
    let unit = if is_national != 0 { 2_i64 } else { 1_i64 };
    let total_chars = (in_len.max(0)) / unit;
    let eff_len = if has_explicit_len != 0 {
        len_opt
    } else {
        total_chars.saturating_sub(off_1based).saturating_add(1)
    };

    if check_enabled != 0
        || with_global_runtime(|rt| rt.exceptions().is_enabled(ExceptionCode::EcBoundRefMod))
    {
        // SAFETY: Forwarded from caller preconditions.
        let loc_s = unsafe { decode_c_utf8_or(loc_ptr, loc_len, "") };
        let mode = if is_fatal != 0 {
            RuntimeBoundFailureMode::FatalAbort
        } else {
            RuntimeBoundFailureMode::RecordOnly
        };
        let len_arg = if has_explicit_len != 0 {
            RefModLengthArg::Explicit(len_opt)
        } else {
            RefModLengthArg::Omitted
        };
        let mut stderr_w = crate::cob_lifecycle_abi::HostStderrWriter;
        let disp = evaluate_refmod_bound(
            total_chars,
            off_1based,
            len_arg,
            mode,
            &loc_s,
            &mut stderr_w,
        );
        match disp {
            coblang_rt_core::field_ops::BoundCheckDisposition::Pass => {}
            coblang_rt_core::field_ops::BoundCheckDisposition::RecordedNonFatal(_) => {
                note_runtime_exception(ExceptionCode::EcBoundRefMod, "FUNCTION", &loc_s, true);
            }
            coblang_rt_core::field_ops::BoundCheckDisposition::FatalAbortExitOne(_) => {
                note_runtime_exception(ExceptionCode::EcBoundRefMod, "FUNCTION", &loc_s, true);
                with_global_runtime(|rt| rt.set_return_code(1));
                crate::cob_tidy();
                return 2;
            }
        }
    }

    let clamped_off = off_1based.clamp(1, total_chars.max(1)) - 1;
    let max_rem = (total_chars - clamped_off).max(0);
    let clamped_chars = eff_len.clamp(0, max_rem);
    let byte_off = usize::try_from(clamped_off * unit).unwrap_or(0);
    let byte_cnt = usize::try_from(clamped_chars * unit).unwrap_or(0);
    let total_b = usize::try_from(in_len.max(0)).unwrap_or(0);

    // SAFETY: Forwarded from caller preconditions.
    let sliced = if total_b == 0 || byte_cnt == 0 {
        Vec::new()
    } else if let Ok(full) =
        unsafe { read_raw_slice(in_ptr, total_b, "coblang_rt_m12_apply_refmod", "in") }
    {
        full.iter().skip(byte_off).take(byte_cnt).copied().collect()
    } else {
        Vec::new()
    };

    let (p, l) = with_m12_tls(|tls| pin_arena_bytes(tls, sliced));
    // SAFETY: Validated non-null `out_ptr` and `out_len` above.
    unsafe {
        *out_ptr = p;
        *out_len = l;
    }
    0
}

/// Evaluates a numeric/integer [`M12EvalFrame`] into `FixedDecimal` (or `Err((ExceptionCode, default_fallback))`).
///
/// # Arguments
///
/// * `frame` - Completed [`M12EvalFrame`].
///
/// # Errors
///
/// Returns `Err((ExceptionCode, default_fallback))` if the intrinsic code is unknown or raises an argument exception.
pub(super) fn evaluate_numeric_frame(
    frame: &M12EvalFrame,
) -> Result<FixedDecimal, (ExceptionCode, FixedDecimal)> {
    if frame.abi_code == -1 {
        // `FUNCTION CONTENT-LENGTH(ptr)` (`0` when NULL!).
        let len = match frame.args.first() {
            Some(StagedM12Arg::RawPointer(0) | StagedM12Arg::Omitted) | None => 0_usize,
            Some(StagedM12Arg::RawPointer(addr)) => scan_cstr_bytes(*addr, None).len(),
            Some(StagedM12Arg::Bytes(b, _)) => b.iter().position(|&c| c == 0).unwrap_or(b.len()),
            _ => 0,
        };
        return Ok(FixedDecimal::from_i64(i64::try_from(len).unwrap_or(0)));
    }

    let Some(id) = u16::try_from(frame.abi_code)
        .ok()
        .and_then(|c| IntrinsicId::from_abi_code(c).ok())
    else {
        return Ok(FixedDecimal::ZERO);
    };

    eval_core_numeric_intrinsic(id, frame).map_err(|_err| {
        let fallback = if matches!(id, IntrinsicId::Numval | IntrinsicId::NumvalC) {
            let raw = match frame.args.first() {
                Some(StagedM12Arg::Bytes(b, _)) => b.as_slice(),
                _ => &[],
            };
            coblang_intrinsics::strings::str_numval_salvage(raw, frame.dec_point)
        } else if id == IntrinsicId::Sqrt && frame.iso2023_mode {
            FixedDecimal::from_i64(-1)
        } else {
            FixedDecimal::ZERO
        };
        (ExceptionCode::EcArgumentFunction, fallback)
    })
}
