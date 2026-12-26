//! Cohesive `decimal_cmp_and_bounds_abi` submodule for `field_abi`.

use super::{
    StderrExceptionDiagTee, coblang_rt_dec_div_rem, coblang_rt_dec_push_ascii,
    coblang_rt_dec_store, read_raw_slice, write_raw_slice,
};

use coblang_rt_core::{
    SwitchState,
    desc_codec::decode_data_category,
    field_ops::{
        AlphaCmpOperand, BoundCheckDisposition, ClassTestKind, RefModLengthArg, RelCmpOp,
        RuntimeBoundFailureMode, RuntimeMoveSourceKind, evaluate_odo_bound, evaluate_refmod_bound,
        evaluate_subscript_bound, format_non_numeric_error, runtime_check_class,
        runtime_check_custom_class, runtime_compare_alphanumeric, runtime_compare_alphanumeric_ex,
        runtime_sort_table,
    },
    with_global_runtime,
};

use std::io::{self, Write as _};

/// Pops `(lhs, rhs)` from the `DecimalEvalStack` and returns `1` if `lhs <rel> rhs`, `0` if false, or `-1` on underflow.
///
/// # Arguments
///
/// * `rel` - [`RelCmpOp`] integer code (`0..=5`).
#[expect(
    unsafe_code,
    reason = "Audited clean-room decimal relational-compare C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_dec_cmp(rel: i32) -> i32 {
    let rop = RelCmpOp::from_abi_code(rel);
    with_global_runtime(|rt| rt.decimal_stack_mut().compare_top_two(rop)).map_or(-1, i32::from)
}

/// Compares two non-numeric / group / figurative operands with ISO COBOL right-space padding.
///
/// Returns `1` when `lhs <rel> rhs` holds, `0` when false, or `-1` on null pointer.
///
/// # Arguments
///
/// * `lhs_kind` - Left [`RuntimeMoveSourceKind`] code.
/// * `lhs_ptr` - Left byte buffer.
/// * `lhs_len` - Left byte length.
/// * `rhs_kind` - Right [`RuntimeMoveSourceKind`] code.
/// * `rhs_ptr` - Right byte buffer.
/// * `rhs_len` - Right byte length.
/// * `rel` - [`RelCmpOp`] code (`0..=5`).
///
/// # Safety
///
/// Non-zero `(lhs_ptr, lhs_len)` and `(rhs_ptr, rhs_len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room alphanumeric comparison C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_cmp_alpha(
    lhs_kind: i32,
    lhs_ptr: *const u8,
    lhs_len: usize,
    rhs_kind: i32,
    rhs_ptr: *const u8,
    rhs_len: usize,
    rel: i32,
) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(lb) = (unsafe { read_raw_slice(lhs_ptr, lhs_len, "coblang_rt_cmp_alpha", "lhs_ptr") })
    else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(rb) = (unsafe { read_raw_slice(rhs_ptr, rhs_len, "coblang_rt_cmp_alpha", "rhs_ptr") })
    else {
        return -1;
    };
    let lk = RuntimeMoveSourceKind::from_abi_code(lhs_kind);
    let rk = RuntimeMoveSourceKind::from_abi_code(rhs_kind);
    i32::from(runtime_compare_alphanumeric(
        (lk, lb),
        (rk, rb),
        RelCmpOp::from_abi_code(rel),
    ))
}

/// Evaluates `IS NUMERIC` / `IS ALPHABETIC*` on `(ptr, len)` using `(spec_ptr, spec_len)`.
///
/// Returns `1` when true, `0` when false, or `-1` on invalid pointer/descriptor.
///
/// # Arguments
///
/// * `ptr` - Stored field bytes.
/// * `len` - Byte length of `ptr`.
/// * `spec_ptr` - Serialized `RuntimeFieldSpec`.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `class_code` - [`ClassTestKind`] code (`0..=3`).
///
/// # Safety
///
/// Non-zero `(ptr, len)` and `(spec_ptr, spec_len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `IS NUMERIC` / class-check C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_class_check(
    ptr: *const u8,
    len: usize,
    spec_ptr: *const u8,
    spec_len: usize,
    class_code: i32,
) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(bytes) = (unsafe { read_raw_slice(ptr, len, "coblang_rt_class_check", "ptr") }) else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(spec) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_class_check", "spec_ptr") })
    else {
        return -1;
    };
    runtime_check_class(bytes, spec, ClassTestKind::from_abi_code(class_code)).map_or(-1, i32::from)
}

/// Clears staged `INITIALIZE ... REPLACING` rules.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `INITIALIZE` begin C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_init_begin() {
    with_global_runtime(|rt| rt.init_staging_mut().clear());
}

/// Stages one `INITIALIZE ... REPLACING <cat> BY <src>` rule.
///
/// # Arguments
///
/// * `cat_code` - Encoded `DataCategory` (`0..=12`).
/// * `kind` - [`RuntimeMoveSourceKind`] code (`0..=9`).
/// * `ptr` - Source payload bytes.
/// * `len` - Byte length of `ptr`.
/// * `spec_ptr` - Serialized source `RuntimeFieldSpec` (`null` when `spec_len == 0`).
/// * `spec_len` - Byte length of `spec_ptr`.
///
/// # Safety
///
/// Non-zero `(ptr, len)` and `(spec_ptr, spec_len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `INITIALIZE REPLACING` staging C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_init_push_rep(
    cat_code: u8,
    kind: i32,
    ptr: *const u8,
    len: usize,
    spec_ptr: *const u8,
    spec_len: usize,
) -> i32 {
    let Ok(cat) = decode_data_category(cat_code) else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(payload) = (unsafe { read_raw_slice(ptr, len, "coblang_rt_init_push_rep", "ptr") })
        .map(<[u8]>::to_vec)
    else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(spec) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_init_push_rep", "spec_ptr") })
    else {
        return -1;
    };
    let sk = RuntimeMoveSourceKind::from_abi_code(kind);
    let ok = with_global_runtime(|rt| {
        rt.init_staging_mut()
            .push_replacement(cat, sk, payload, spec)
            .is_ok()
    });
    if ok { 0 } else { -1 }
}

/// Executes a serialized `INITIALIZE` plan over `(dst_ptr, dst_len)` and clears staged `REPLACING` rules.
///
/// # Arguments
///
/// * `dst_ptr` - Mutable target buffer.
/// * `dst_len` - Byte length of `dst_ptr`.
/// * `plan_ptr` - Serialized `DecodedInitPlan` bytes.
/// * `plan_len` - Byte length of `plan_ptr`.
///
/// # Safety
///
/// Non-zero `(dst_ptr, dst_len)` must be writable and `(plan_ptr, plan_len)` readable without aliasing.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `INITIALIZE` execution C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_init_exec(
    dst_ptr: *mut u8,
    dst_len: usize,
    plan_ptr: *const u8,
    plan_len: usize,
) -> i32 {
    // SAFETY: `plan_ptr` points to a read-only `StaticConst` descriptor separate from `dst_ptr`.
    let Ok(plan) =
        (unsafe { read_raw_slice(plan_ptr, plan_len, "coblang_rt_init_exec", "plan_ptr") })
    else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(dst) = (unsafe { write_raw_slice(dst_ptr, dst_len, "coblang_rt_init_exec", "dst_ptr") })
    else {
        return -1;
    };
    let ok = with_global_runtime(|rt| rt.init_staging_mut().execute_plan(dst, plan).is_ok());
    if ok { 0 } else { -1 }
}

/// Extended C-ABI alphanumeric / integer-vs-alphanumeric comparison supporting field descriptors and
/// optional 256-byte `SPECIAL-NAMES. ALPHABET` collating rank tables.
///
/// Returns `1` when `lhs <rel> rhs` holds, `0` when false, or `-1` on invalid pointer.
///
/// # Arguments
///
/// * `lhs_kind` - Left [`RuntimeMoveSourceKind`] code.
/// * `lhs_ptr` - Left byte buffer.
/// * `lhs_len` - Left byte length.
/// * `lhs_spec_ptr` - Left serialized `RuntimeFieldSpec` (`null` when `lhs_spec_len == 0`).
/// * `lhs_spec_len` - Left spec byte length.
/// * `rhs_kind` - Right [`RuntimeMoveSourceKind`] code.
/// * `rhs_ptr` - Right byte buffer.
/// * `rhs_len` - Right byte length.
/// * `rhs_spec_ptr` - Right serialized `RuntimeFieldSpec` (`null` when `rhs_spec_len == 0`).
/// * `rhs_spec_len` - Right spec byte length.
/// * `rel` - [`RelCmpOp`] code (`0..=5`).
/// * `coll_ptr` - Optional 256-byte collation rank table (`null` when `coll_len == 0`).
/// * `coll_len` - Byte length of `coll_ptr` (`0` or `256`).
///
/// # Safety
///
/// Every non-zero-length `(ptr, len)` pair must reference readable initialized bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room collated / integer-coercing alphanumeric comparison C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_cmp_alpha_ex(
    lhs_kind: i32,
    lhs_ptr: *const u8,
    lhs_len: usize,
    lhs_spec_ptr: *const u8,
    lhs_spec_len: usize,
    rhs_kind: i32,
    rhs_ptr: *const u8,
    rhs_len: usize,
    rhs_spec_ptr: *const u8,
    rhs_spec_len: usize,
    rel: i32,
    coll_ptr: *const u8,
    coll_len: usize,
) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(lb) =
        (unsafe { read_raw_slice(lhs_ptr, lhs_len, "coblang_rt_cmp_alpha_ex", "lhs_ptr") })
    else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(ls) = (unsafe {
        read_raw_slice(
            lhs_spec_ptr,
            lhs_spec_len,
            "coblang_rt_cmp_alpha_ex",
            "lhs_spec_ptr",
        )
    }) else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(rb) =
        (unsafe { read_raw_slice(rhs_ptr, rhs_len, "coblang_rt_cmp_alpha_ex", "rhs_ptr") })
    else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(rs) = (unsafe {
        read_raw_slice(
            rhs_spec_ptr,
            rhs_spec_len,
            "coblang_rt_cmp_alpha_ex",
            "rhs_spec_ptr",
        )
    }) else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(coll_raw) =
        (unsafe { read_raw_slice(coll_ptr, coll_len, "coblang_rt_cmp_alpha_ex", "coll_ptr") })
    else {
        return -1;
    };
    let ranks_arr = <[u8; 256]>::try_from(coll_raw).ok();
    let res = runtime_compare_alphanumeric_ex(
        &AlphaCmpOperand {
            kind: RuntimeMoveSourceKind::from_abi_code(lhs_kind),
            bytes: lb,
            spec_bytes: ls,
        },
        &AlphaCmpOperand {
            kind: RuntimeMoveSourceKind::from_abi_code(rhs_kind),
            bytes: rb,
            spec_bytes: rs,
        },
        RelCmpOp::from_abi_code(rel),
        ranks_arr.as_ref(),
    );
    i32::from(res)
}

/// Evaluates a custom `SPECIAL-NAMES. CLASS` 32-byte (`256`-bit) character bitmap over `(ptr, len)`.
///
/// Returns `1` when all bytes belong to the class, `0` when false, or `-1` on invalid pointer/length.
///
/// # Arguments
///
/// * `ptr` - Subject byte buffer.
/// * `len` - Subject byte length.
/// * `bitmap_ptr` - Non-null 32-byte (`256`-bit) class membership bitmap.
///
/// # Safety
///
/// `bitmap_ptr` must reference `32` readable bytes, and when `len > 0`, `ptr` must reference `len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room custom `CLASS` check C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_class_custom(
    ptr: *const u8,
    len: usize,
    bitmap_ptr: *const u8,
) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(bytes) = (unsafe { read_raw_slice(ptr, len, "coblang_rt_class_custom", "ptr") }) else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(bm_raw) =
        (unsafe { read_raw_slice(bitmap_ptr, 32, "coblang_rt_class_custom", "bitmap_ptr") })
    else {
        return -1;
    };
    let mut bm = [0_u8; 32];
    bm.copy_from_slice(bm_raw);
    i32::from(runtime_check_custom_class(bytes, &bm))
}

/// Reads the current status (`1` = `ON`, `0` = `OFF`) of external `SWITCH-<idx>` (`0..=36`).
///
/// # Arguments
///
/// * `idx` - Zero-based switch index (`0..=36`).
#[expect(
    unsafe_code,
    reason = "Audited clean-room `SWITCH` getter C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_get_switch(idx: u32) -> i32 {
    let idx_u8 = u8::try_from(idx).unwrap_or(255);
    with_global_runtime(|rt| rt.get_switch(idx_u8).to_abi_code())
}

/// Updates external `SWITCH-<idx>` (`0..=36`) to `ON` (`state != 0`) or `OFF` (`state == 0`).
///
/// # Arguments
///
/// * `idx` - Zero-based switch index (`0..=36`).
/// * `state` - `0` for `OFF`, non-zero for `ON`.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `SWITCH` setter C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_set_switch(idx: u32, state: i32) -> i32 {
    let idx_u8 = u8::try_from(idx).unwrap_or(255);
    with_global_runtime(|rt| rt.set_switch(idx_u8, SwitchState::from_abi_code(state)));
    0
}

/// Applies [`BoundCheckDisposition`] to run-unit state, returning `1` when caller must `@exit(1)` and `0` otherwise.
///
/// # Arguments
///
/// * `disp` - Evaluated [`BoundCheckDisposition`].
#[must_use]
pub fn finalize_bound_disposition(disp: BoundCheckDisposition) -> i32 {
    match disp {
        BoundCheckDisposition::Pass => 0,
        BoundCheckDisposition::RecordedNonFatal(ec) => {
            if let Ok(code) = coblang_rt_core::exceptions::ExceptionCode::from_cobol_name(ec) {
                crate::m13_abi::note_runtime_exception(code, "", "", true);
            } else {
                with_global_runtime(|rt| rt.record_exception(ec));
            }
            0
        }
        BoundCheckDisposition::FatalAbortExitOne(ec) => {
            with_global_runtime(|rt| {
                rt.record_exception(ec);
                rt.set_return_code(1);
            });
            crate::cob_tidy();
            1
        }
    }
}

impl StderrExceptionDiagTee {
    /// Creates an empty [`StderrExceptionDiagTee`].
    pub(super) const fn new() -> Self {
        Self {
            captured: Vec::new(),
        }
    }

    /// Commits any captured `libcob:` diagnostic lines to [`crate::cob_lifecycle_abi::record_exception_check_diag_text`].
    pub(super) fn finish(self) {
        if !self.captured.is_empty() {
            let text = String::from_utf8_lossy(&self.captured);
            crate::cob_lifecycle_abi::record_exception_check_diag_text(&text);
        }
    }
}

impl io::Write for StderrExceptionDiagTee {
    /// Writes `buf` to process `stderr` and appends a copy to `self.captured`.
    ///
    /// # Arguments
    ///
    /// * `buf` - Slice of diagnostic bytes to write.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        crate::cob_lifecycle_abi::HostStderrWriter
            .write(buf)
            .inspect(|&n| {
                self.captured.extend_from_slice(buf.get(..n).unwrap_or(buf));
            })
    }

    /// Flushes process `stderr`.
    fn flush(&mut self) -> io::Result<()> {
        crate::cob_lifecycle_abi::HostStderrWriter.flush()
    }
}

/// Converts a C-ABI `is_fatal` integer (`0` vs non-zero) to [`RuntimeBoundFailureMode`], flushing `stdout` on fatal checks.
///
/// # Arguments
///
/// * `is_fatal` - `0` for non-fatal `RecordOnly`, non-zero for `FatalAbort`.
pub(super) fn prepare_bound_mode(is_fatal: i32) -> RuntimeBoundFailureMode {
    if is_fatal == 0 {
        RuntimeBoundFailureMode::RecordOnly
    } else {
        let _ignored = crate::cob_lifecycle_abi::HostStdoutWriter.flush();
        RuntimeBoundFailureMode::FatalAbort
    }
}

/// Validates an `OCCURS min TO max TIMES DEPENDING ON` object at runtime (`EC-BOUND-ODO`).
///
/// Returns `0` when valid or non-fatally recorded, `1` when fatal abort requires `@exit(1)`, or `-1` on invalid pointer.
///
/// # Arguments
///
/// * `odo_val` - Evaluated `DEPENDING ON` value.
/// * `min_val` - Declared minimum occurrence count.
/// * `max_val` - Declared maximum occurrence count.
/// * `is_fatal` - Non-zero when violation terminates the run unit with exit status `1`.
/// * `loc_ptr` - UTF-8 source location string bytes (or null if `loc_len == 0`).
/// * `loc_len` - Byte length of `loc_ptr`.
///
/// # Safety
///
/// When `loc_len > 0` and `!loc_ptr.is_null()`, `loc_ptr` must reference `loc_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `EC-BOUND-ODO` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_check_odo(
    odo_val: i64,
    min_val: i64,
    max_val: i64,
    is_fatal: i32,
    loc_ptr: *const u8,
    loc_len: usize,
) -> i32 {
    let eff_fatal = if is_fatal < 0 {
        let dyn_en = with_global_runtime(|rt| {
            rt.exceptions()
                .is_enabled(coblang_rt_core::exceptions::ExceptionCode::EcBoundOdo)
        });
        if !dyn_en {
            return 0;
        }
        if is_fatal == -1 {
            if odo_val < min_val || odo_val > max_val {
                crate::m13_abi::note_runtime_exception(
                    coblang_rt_core::exceptions::ExceptionCode::EcBoundOdo,
                    "",
                    "",
                    true,
                );
                return 2;
            }
            return 0;
        }
        1
    } else {
        is_fatal
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(loc_bytes) =
        (unsafe { read_raw_slice(loc_ptr, loc_len, "coblang_rt_check_odo", "loc_ptr") })
    else {
        return -1;
    };
    let site_text = String::from_utf8_lossy(loc_bytes);
    let mode = prepare_bound_mode(eff_fatal);
    let mut err_tee = StderrExceptionDiagTee::new();
    let disp = evaluate_odo_bound(odo_val, min_val, max_val, mode, &site_text, &mut err_tee);
    err_tee.finish();
    finalize_bound_disposition(disp)
}

/// Validates a 1-based table subscript or index occurrence against `1..=max_val` (`EC-BOUND-SUBSCRIPT`).
///
/// Returns `0` when valid or non-fatally recorded, `1` when fatal abort requires `@exit(1)`, or `-1` on invalid pointer.
///
/// # Arguments
///
/// * `idx_val` - Evaluated 1-based subscript value.
/// * `max_val` - Active upper occurrence bound.
/// * `is_fatal` - Non-zero when violation terminates the run unit with exit status `1`.
/// * `loc_ptr` - UTF-8 source location string bytes (or null if `loc_len == 0`).
/// * `loc_len` - Byte length of `loc_ptr`.
///
/// # Safety
///
/// When `loc_len > 0` and `!loc_ptr.is_null()`, `loc_ptr` must reference `loc_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `EC-BOUND-SUBSCRIPT` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_check_sub(
    idx_val: i64,
    max_val: i64,
    is_fatal: i32,
    loc_ptr: *const u8,
    loc_len: usize,
) -> i32 {
    let eff_fatal = if is_fatal < 0 {
        let dyn_en = with_global_runtime(|rt| {
            rt.exceptions()
                .is_enabled(coblang_rt_core::exceptions::ExceptionCode::EcBoundSubscript)
        });
        if !dyn_en {
            return 0;
        }
        if is_fatal == -1 {
            if idx_val < 1 || idx_val > max_val {
                crate::m13_abi::note_runtime_exception(
                    coblang_rt_core::exceptions::ExceptionCode::EcBoundSubscript,
                    "",
                    "",
                    true,
                );
                return 2;
            }
            return 0;
        }
        1
    } else {
        is_fatal
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(loc_bytes) =
        (unsafe { read_raw_slice(loc_ptr, loc_len, "coblang_rt_check_sub", "loc_ptr") })
    else {
        return -1;
    };
    let site_text = String::from_utf8_lossy(loc_bytes);
    let mode = prepare_bound_mode(eff_fatal);
    let mut err_tee = StderrExceptionDiagTee::new();
    let disp = evaluate_subscript_bound(idx_val, max_val, mode, &site_text, &mut err_tee);
    err_tee.finish();
    finalize_bound_disposition(disp)
}

/// Validates a 1-based `(offset : [length])` reference modification slice (`EC-BOUND-REF-MOD`).
///
/// Returns `0` when valid or non-fatally recorded, `1` when fatal abort requires `@exit(1)`, or `-1` on invalid pointer.
///
/// # Arguments
///
/// * `base_len` - Active item length in character units.
/// * `offset` - 1-based start offset.
/// * `has_len` - Non-zero when `length` was explicitly specified.
/// * `length` - Explicit length operand (ignored when `has_len == 0`).
/// * `is_fatal` - Non-zero when violation terminates the run unit with exit status `1`.
/// * `loc_ptr` - UTF-8 source location string bytes (or null if `loc_len == 0`).
/// * `loc_len` - Byte length of `loc_ptr`.
///
/// # Safety
///
/// When `loc_len > 0` and `!loc_ptr.is_null()`, `loc_ptr` must reference `loc_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `EC-BOUND-REF-MOD` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_check_refmod(
    base_len: i64,
    offset: i64,
    has_len: i32,
    length: i64,
    is_fatal: i32,
    loc_ptr: *const u8,
    loc_len: usize,
) -> i32 {
    let eff_fatal = if is_fatal < 0 {
        let dyn_en = with_global_runtime(|rt| {
            rt.exceptions()
                .is_enabled(coblang_rt_core::exceptions::ExceptionCode::EcBoundRefMod)
        });
        if !dyn_en {
            return 0;
        }
        if is_fatal == -1 {
            let min_len = i64::from(has_len == 1);
            let bad = offset < 1
                || offset > base_len
                || (has_len != 0
                    && (length < min_len
                        || (length > 0
                            && i128::from(offset) - 1 + i128::from(length)
                                > i128::from(base_len))));
            if bad {
                crate::m13_abi::note_runtime_exception(
                    coblang_rt_core::exceptions::ExceptionCode::EcBoundRefMod,
                    "",
                    "",
                    true,
                );
                return 2;
            }
            return 0;
        }
        1
    } else {
        is_fatal
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(loc_bytes) =
        (unsafe { read_raw_slice(loc_ptr, loc_len, "coblang_rt_check_refmod", "loc_ptr") })
    else {
        return -1;
    };
    let site_text = String::from_utf8_lossy(loc_bytes);
    let len_arg = match has_len {
        0 => RefModLengthArg::Omitted,
        2 => RefModLengthArg::ExplicitZeroAllowed(length),
        _ => RefModLengthArg::Explicit(length),
    };
    let mode = prepare_bound_mode(eff_fatal);
    let mut err_tee = StderrExceptionDiagTee::new();
    let disp = evaluate_refmod_bound(base_len, offset, len_arg, mode, &site_text, &mut err_tee);
    err_tee.finish();
    finalize_bound_disposition(disp)
}

/// Validates that a `NUMERIC DISPLAY` or `PACKED-DECIMAL` source field contains valid numeric data.
///
/// Checks `EC-DATA-INCOMPATIBLE` (`0030`), returning `0` when valid, `1` when fatal abort requires `@exit(1)`,
/// `2` when recorded non-fatally under `>>TURN`, or `-1` on invalid pointer.
///
/// # Arguments
///
/// * `ptr` - Raw source storage bytes.
/// * `len` - Byte length of `ptr`.
/// * `spec_ptr` - Serialized `RuntimeFieldSpec` bytes.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `is_fatal` - Check mode (`> 0` fatal, `0` record-only, `-1` dynamic `>>TURN` non-fatal, `-2` dynamic fatal).
/// * `loc_ptr` - UTF-8 `"<file>:<line>\t<field_name>"` bytes.
/// * `loc_len` - Byte length of `loc_ptr`.
///
/// # Safety
///
/// Non-zero `(ptr, len)`, `(spec_ptr, spec_len)`, and `(loc_ptr, loc_len)` pairs must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `EC-DATA-INCOMPATIBLE` numeric source check C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_check_numeric(
    ptr: *const u8,
    len: usize,
    spec_ptr: *const u8,
    spec_len: usize,
    is_fatal: i32,
    loc_ptr: *const u8,
    loc_len: usize,
) -> i32 {
    let eff_fatal = if is_fatal < 0 {
        let dyn_en = with_global_runtime(|rt| {
            rt.exceptions()
                .is_enabled(coblang_rt_core::exceptions::ExceptionCode::EcDataIncompatible)
        });
        if !dyn_en {
            return 0;
        }
        i32::from(is_fatal != -1)
    } else {
        is_fatal
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(bytes) = (unsafe { read_raw_slice(ptr, len, "coblang_rt_check_numeric", "ptr") }) else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_check_numeric", "spec_ptr") })
    else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(loc_bytes) =
        (unsafe { read_raw_slice(loc_ptr, loc_len, "coblang_rt_check_numeric", "loc_ptr") })
    else {
        return -1;
    };
    let site_text = String::from_utf8_lossy(loc_bytes);
    let Some(diag) = format_non_numeric_error(bytes, spec_bytes, &site_text) else {
        return 0;
    };
    if is_fatal == -1 {
        crate::m13_abi::note_runtime_exception(
            coblang_rt_core::exceptions::ExceptionCode::EcDataIncompatible,
            "",
            "",
            true,
        );
        return 2;
    }
    let mode = prepare_bound_mode(eff_fatal);
    if mode == RuntimeBoundFailureMode::RecordOnly {
        with_global_runtime(|rt| rt.record_exception("EC-DATA-INCOMPATIBLE"));
        return 0;
    }
    let _ignored = crate::cob_lifecycle_abi::HostStdoutWriter.flush();
    crate::cob_lifecycle_abi::record_exception_check_diag_text(&diag);
    let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(diag.as_bytes());
    let file_line = site_text
        .split_once('\t')
        .map_or_else(|| site_text.as_ref(), |(fl, _)| fl);
    crate::fileio_abi::implicit_close_open_files_with_warning(file_line);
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
    1
}

/// Executes an in-memory `SORT table` over `count` elements in `base_ptr[..buf_cap]`.
///
/// # Arguments
///
/// * `base_ptr` - Mutable pointer to element `1` of the target table.
/// * `buf_cap` - Allocated byte capacity of the table (`max_occurrences * stride`).
/// * `count` - Active occurrence count (`<= 0` treated as `0`).
/// * `plan_ptr` - Serialized [`coblang_rt_core::desc_codec::DecodedTableSortPlan`] bytes.
/// * `plan_len` - Byte length of `plan_ptr`.
///
/// # Safety
///
/// When `buf_cap > 0` and `!base_ptr.is_null()`, `base_ptr` must reference `buf_cap` mutable bytes.
/// When `plan_len > 0` and `!plan_ptr.is_null()`, `plan_ptr` must reference `plan_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room in-memory `SORT table` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_sort_table(
    base_ptr: *mut u8,
    buf_cap: usize,
    count: i64,
    plan_ptr: *const u8,
    plan_len: usize,
) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(buf) =
        (unsafe { write_raw_slice(base_ptr, buf_cap, "coblang_rt_sort_table", "base_ptr") })
    else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(plan_bytes) =
        (unsafe { read_raw_slice(plan_ptr, plan_len, "coblang_rt_sort_table", "plan_ptr") })
    else {
        return -1;
    };
    let active_count = usize::try_from(count).unwrap_or(0);
    match runtime_sort_table(buf, active_count, plan_bytes) {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

/// Safe slice wrapper around [`coblang_rt_dec_push_ascii`].
///
/// # Arguments
///
/// * `ascii` - Trim-tolerant ASCII decimal literal slice.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards validated shared slice `(as_ptr, len)` to `coblang_rt_dec_push_ascii`."
)]
pub fn dec_push_ascii_slice(ascii: &[u8]) -> i32 {
    // SAFETY: `ascii` is a valid shared slice of `ascii.len()` readable bytes.
    unsafe { coblang_rt_dec_push_ascii(ascii.as_ptr(), ascii.len()) }
}

/// Safe slice wrapper around [`coblang_rt_dec_store`].
///
/// # Arguments
///
/// * `dst` - Mutable destination field byte slice.
/// * `dst_spec` - Serialized [`coblang_rt_core::desc_codec::RuntimeFieldSpec`] slice.
/// * `opts` - Tuple `(rounding, flag_overflow, neg_zero)` ABI mode codes.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards validated slices to `coblang_rt_dec_store`."
)]
pub fn dec_store_slice(dst: &mut [u8], dst_spec: &[u8], opts: (i32, i32, i32)) -> i32 {
    let (rounding, flag_overflow, neg_zero) = opts;
    // SAFETY: `dst` is writable for `dst.len()` bytes and `dst_spec` is readable for `dst_spec.len()` bytes.
    unsafe {
        coblang_rt_dec_store(
            dst.as_mut_ptr(),
            dst.len(),
            dst_spec.as_ptr(),
            dst_spec.len(),
            rounding,
            flag_overflow,
            neg_zero,
        )
    }
}

/// Safe slice wrapper around [`coblang_rt_dec_div_rem`].
///
/// # Arguments
///
/// * `quotient` - Tuple `(q_buf, q_spec, q_rounding)` for the quotient target.
/// * `remainder` - Tuple `(r_buf, r_spec)` for the remainder target.
/// * `flag_overflow` - `0` for `ModuloTruncate` (unless `EC-SIZE-OVERFLOW` enabled), non-zero for `FlagOverflow`.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards validated distinct mutable/shared slices to `coblang_rt_dec_div_rem`."
)]
pub fn dec_div_rem_slice(
    quotient: (&mut [u8], &[u8], i32),
    remainder: (&mut [u8], &[u8]),
    flag_overflow: i32,
) -> i32 {
    let (q_buf, q_spec, q_rounding) = quotient;
    let (r_buf, r_spec) = remainder;
    // SAFETY: `q_buf`, `r_buf`, `q_spec`, and `r_spec` are valid slices of their respective lengths.
    unsafe {
        coblang_rt_dec_div_rem(
            q_buf.as_mut_ptr(),
            q_buf.len(),
            q_spec.as_ptr(),
            q_spec.len(),
            q_rounding,
            r_buf.as_mut_ptr(),
            r_buf.len(),
            r_spec.as_ptr(),
            r_spec.len(),
            flag_overflow,
        )
    }
}

/// Safe slice wrapper around [`coblang_rt_check_odo`].
///
/// # Arguments
///
/// * `odo_val` - Evaluated `DEPENDING ON` value.
/// * `bounds` - Inclusive `(min_val, max_val)` declared bounds.
/// * `is_fatal` - Bound check mode (`0`, `> 0`, `-1`, or `-2`).
/// * `loc` - UTF-8 `"file:line\titem_name"` location payload.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards validated `loc` slice to `coblang_rt_check_odo`."
)]
pub fn check_odo_slice(odo_val: i64, bounds: (i64, i64), is_fatal: i32, loc: &[u8]) -> i32 {
    let (min_val, max_val) = bounds;
    // SAFETY: `loc` is a valid readable slice of `loc.len()` bytes.
    unsafe { coblang_rt_check_odo(odo_val, min_val, max_val, is_fatal, loc.as_ptr(), loc.len()) }
}

/// Safe slice wrapper around [`coblang_rt_check_sub`].
///
/// # Arguments
///
/// * `idx_val` - Evaluated 1-based subscript index.
/// * `max_val` - Effective upper bound.
/// * `is_fatal` - Bound check mode (`0`, `> 0`, `-1`, or `-2`).
/// * `loc` - UTF-8 `"file:line\titem_name"` location payload.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards validated `loc` slice to `coblang_rt_check_sub`."
)]
pub fn check_sub_slice(idx_val: i64, max_val: i64, is_fatal: i32, loc: &[u8]) -> i32 {
    // SAFETY: `loc` is a valid readable slice of `loc.len()` bytes.
    unsafe { coblang_rt_check_sub(idx_val, max_val, is_fatal, loc.as_ptr(), loc.len()) }
}

/// Safe slice wrapper around [`coblang_rt_check_refmod`].
///
/// # Arguments
///
/// * `base_len` - Effective character/byte length of the reference-modified item.
/// * `refmod` - Tuple `(offset, has_len, length)`.
/// * `is_fatal` - Bound check mode (`0`, `> 0`, `-1`, or `-2`).
/// * `loc` - UTF-8 `"file:line\titem_name"` location payload.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards validated `loc` slice to `coblang_rt_check_refmod`."
)]
pub fn check_refmod_slice(
    base_len: i64,
    refmod: (i64, i32, i64),
    is_fatal: i32,
    loc: &[u8],
) -> i32 {
    let (offset, has_len, length) = refmod;
    // SAFETY: `loc` is a valid readable slice of `loc.len()` bytes.
    unsafe {
        coblang_rt_check_refmod(
            base_len,
            offset,
            has_len,
            length,
            is_fatal,
            loc.as_ptr(),
            loc.len(),
        )
    }
}

/// Formats an unpacked signed `i128` (`(val_hi << 64) | val_lo`) directly into `(dst_ptr, dst_len)`.
///
/// Uses a precompiled `FastNumericEditTemplate` wire slice (`(template_ptr, template_len)`) with zero heap allocations.
///
/// Returns `0` on success or `-1` on null/invalid pointer or malformed template wire bytes.
///
/// # Arguments
///
/// * `val_lo` - Low 64 bits of the two's-complement signed `i128` source mantissa.
/// * `val_hi` - High signed 64 bits of the two's-complement signed `i128` source mantissa.
/// * `scale_diff` - `i32::from(dst_scale) - i32::from(src_scale)`.
/// * `dst_ptr` - Non-null mutable destination storage pointer (`dst_len >= 1`).
/// * `dst_len` - Byte length of `dst_ptr`.
/// * `template_ptr` - Non-null static wire template pointer.
/// * `template_len` - Byte length of `template_ptr`.
///
/// # Safety
///
/// When `dst_len > 0` and `!dst_ptr.is_null()`, `dst_ptr` must exclusively reference `dst_len` writable bytes.
/// When `template_len > 0` and `!template_ptr.is_null()`, `template_ptr` must reference `template_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited zero-allocation numeric-edited `MOVE` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_edit_i128_fast(
    val_lo: u64,
    val_hi: i64,
    scale_diff: i32,
    dst_ptr: *mut u8,
    dst_len: usize,
    template_ptr: *const u8,
    template_len: usize,
) -> i32 {
    // SAFETY: Forwarded from caller preconditions (`template_ptr` is an immutable static constant).
    let Ok(wire) = (unsafe {
        read_raw_slice(
            template_ptr,
            template_len,
            "coblang_rt_edit_i128_fast",
            "template_ptr",
        )
    }) else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions (`dst_ptr` is exclusively borrowed after source evaluation).
    let Ok(dst) =
        (unsafe { write_raw_slice(dst_ptr, dst_len, "coblang_rt_edit_i128_fast", "dst_ptr") })
    else {
        return -1;
    };
    let hi_bits = u128::from(val_hi.cast_unsigned()) << 64;
    let raw_signed = (hi_bits | u128::from(val_lo)).cast_signed();
    if coblang_pic::format_i128_fast_wire(raw_signed, scale_diff, wire, dst).is_ok() {
        0
    } else {
        -1
    }
}
