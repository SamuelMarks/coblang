//! Audited clean-room C-ABI entrypoints for Milestone M10 (`STRING`, `UNSTRING`, `INSPECT`, `TRANSFORM`, `ACCEPT`, and `DISPLAY UPON ENVIRONMENT-*`).

use std::io;

use coblang_rt_core::{
    accept_env::{AcceptFlowOutcome, AcceptTargetDest, EnvDisplayTarget, RuntimeAcceptSource},
    m10_staging::{
        InspectRegSlot, InspectWindowEdge, StagedInspectOperand, StagedStringDelim,
        StringFlowOutcome, UnstringMatchMode, decode_inspect_match_kind,
    },
    with_global_runtime,
};

use crate::field_abi::{read_raw_slice, write_raw_slice};

/// Flushes staged `DISPLAY` bytes into `ENVIRONMENT-NAME` (`0`), `ENVIRONMENT-VALUE` (`1`),
/// `ARGUMENT-NUMBER` (`2`), or `COMMAND-LINE` (`3`).
///
/// # Arguments
///
/// * `target_code` - [`EnvDisplayTarget`] ABI integer code (`0..=3`).
#[expect(
    unsafe_code,
    reason = "Audited M10 `DISPLAY UPON ENVIRONMENT-*` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_disp_flush_env(target_code: i32) -> i32 {
    let target = EnvDisplayTarget::from_abi_code(target_code);
    with_global_runtime(|rt| rt.flush_display_to_env_target(target));
    0
}

/// Executes an `ACCEPT` statement (`0` = `Succeeded`, `1` = `Exception`, `-1` = invalid pointer/spec).
///
/// # Arguments
///
/// * `src_code` - [`RuntimeAcceptSource`] ABI integer code (`0..=13`).
/// * `is_omitted` - Non-zero when target is `OMITTED`, `0` when target is an addressable field.
/// * `dst_ptr` - Mutable destination field pointer (ignored when `is_omitted != 0`).
/// * `dst_len` - Destination byte length.
/// * `spec_ptr` - Serialized [`coblang_rt_core::desc_codec::RuntimeFieldSpec`] pointer.
/// * `spec_len` - Serialized field spec byte length.
///
/// # Safety
///
/// When `is_omitted == 0`, `(dst_ptr, dst_len)` must reference `dst_len` writable bytes and
/// `(spec_ptr, spec_len)` must reference `spec_len` readable bytes.
#[expect(unsafe_code, reason = "Audited M10 `ACCEPT` C-ABI entrypoint.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_accept(
    src_code: i32,
    is_omitted: i32,
    dst_ptr: *mut u8,
    dst_len: usize,
    spec_ptr: *const u8,
    spec_len: usize,
) -> i32 {
    let source = RuntimeAcceptSource::from_abi_code(src_code);
    let stdin = io::stdin();
    let mut stdin_lock = stdin.lock();
    let mut stderr = io::stderr();
    let mut host_env = |k: &str| std::env::var(k).ok();
    if is_omitted != 0 {
        return with_global_runtime(|rt| {
            rt.execute_accept(
                source,
                AcceptTargetDest::Omitted,
                &mut stdin_lock,
                &mut stderr,
                &mut host_env,
            )
        })
        .map_or(-1, AcceptFlowOutcome::to_abi_code);
    }
    // SAFETY: Caller guarantees `(dst_ptr, dst_len)` and `(spec_ptr, spec_len)` when `is_omitted == 0`.
    let Ok(buf) = (unsafe { write_raw_slice(dst_ptr, dst_len, "coblang_rt_accept", "dst_ptr") })
    else {
        return -1;
    };
    // SAFETY: Caller guarantees `(spec_ptr, spec_len)` is readable.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_accept", "spec_ptr") })
    else {
        return -1;
    };
    if source == RuntimeAcceptSource::ConsoleLine {
        return execute_console_field_accept(
            buf,
            spec_bytes,
            &mut stdin_lock,
            &mut stderr,
            &mut host_env,
        );
    }
    with_global_runtime(|rt| {
        rt.execute_accept(
            source,
            AcceptTargetDest::Field { buf, spec_bytes },
            &mut stdin_lock,
            &mut stderr,
            &mut host_env,
        )
    })
    .map_or(-1, AcceptFlowOutcome::to_abi_code)
}

/// Executes `ACCEPT dst` from `ConsoleLine`, supporting ISO COBOL-85 80-column record continuation
/// into receiving items wider than 80 bytes and left-aligned character transfer into unsigned zoned fields.
///
/// # Arguments
///
/// * `buf` - Mutable destination field storage slice.
/// * `spec_bytes` - Serialized [`coblang_rt_core::desc_codec::RuntimeFieldSpec`] bytes.
/// * `stdin_in` - Buffered standard input stream.
/// * `stderr_out` - Standard error stream.
/// * `host_env` - Host environment lookup closure.
fn execute_console_field_accept(
    buf: &mut [u8],
    spec_bytes: &[u8],
    stdin_in: &mut dyn io::BufRead,
    stderr_out: &mut dyn io::Write,
    host_env: &mut dyn FnMut(&str) -> Option<String>,
) -> i32 {
    let Ok(spec) = coblang_rt_core::desc_codec::decode_field_spec(spec_bytes) else {
        return -1;
    };
    let mut raw_line = String::new();
    let Ok(first_n) = stdin_in.read_line(&mut raw_line) else {
        return -1;
    };
    if first_n == 0 {
        let mut empty_in = io::Cursor::new(Vec::<u8>::new());
        return with_global_runtime(|rt| {
            rt.execute_accept(
                RuntimeAcceptSource::ConsoleLine,
                AcceptTargetDest::Field { buf, spec_bytes },
                &mut empty_in,
                stderr_out,
                host_env,
            )
        })
        .map_or(-1, AcceptFlowOutcome::to_abi_code);
    }
    let first_clean = raw_line.trim_end_matches(['\r', '\n']);
    let mut last_clean_len = first_clean.len();
    let mut collected = Vec::from(first_clean.as_bytes());
    while buf.len() > 80 && collected.len() < buf.len() && last_clean_len == 80 {
        let mut next_line = String::new();
        let Ok(n) = stdin_in.read_line(&mut next_line) else {
            break;
        };
        if n == 0 {
            break;
        }
        let next_clean = next_line.trim_end_matches(['\r', '\n']);
        last_clean_len = next_clean.len();
        collected.extend_from_slice(next_clean.as_bytes());
    }
    if matches!(
        spec.desc.ty,
        coblang_hir::HirType::ZonedDecimal {
            sign: coblang_hir::NumericSignSpec::Unsigned,
            ..
        }
    ) && let Some(prefix) = collected.get(..buf.len())
        && !prefix.is_empty()
        && prefix.iter().all(u8::is_ascii_digit)
    {
        if spec.desc.overpunch == coblang_decimal::OverpunchDialect::EbcdicIbm {
            for (dst_b, &src_b) in buf.iter_mut().zip(prefix) {
                *dst_b = 0xF0 + (src_b - b'0');
            }
        } else {
            buf.copy_from_slice(prefix);
        }
        return AcceptFlowOutcome::Succeeded.to_abi_code();
    }
    collected.push(b'\n');
    let mut replay = io::Cursor::new(collected);
    with_global_runtime(|rt| {
        rt.execute_accept(
            RuntimeAcceptSource::ConsoleLine,
            AcceptTargetDest::Field { buf, spec_bytes },
            &mut replay,
            stderr_out,
            host_env,
        )
    })
    .map_or(-1, AcceptFlowOutcome::to_abi_code)
}

/// Resets `STRING` piece staging before pushing source pieces.
#[expect(unsafe_code, reason = "Audited M10 `STRING` begin C-ABI entrypoint.")]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_str_begin() {
    with_global_runtime(|rt| rt.m10_staging_mut().string_begin());
}

/// Sets the active `STRING` delimiter (`0` = `Size`, `1` = `Pattern`, `2` = `FigurativeByte`).
///
/// # Arguments
///
/// * `delim_kind` - Delimiter kind code (`0..=2`).
/// * `pat_ptr` - Pattern bytes pointer (`len == 0` allows null).
/// * `pat_len` - Pattern byte length.
/// * `spec_ptr` - Optional serialized field spec pointer (`spec_len == 0` allows null).
/// * `spec_len` - Serialized field spec byte length.
///
/// # Safety
///
/// Non-empty `(pat_ptr, pat_len)` and `(spec_ptr, spec_len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited M10 `STRING` delimiter C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_str_set_delim(
    delim_kind: i32,
    pat_ptr: *const u8,
    pat_len: usize,
    spec_ptr: *const u8,
    spec_len: usize,
) -> i32 {
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(pat) =
        (unsafe { read_raw_slice(pat_ptr, pat_len, "coblang_rt_str_set_delim", "pat_ptr") })
    else {
        return -1;
    };
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(spec) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_str_set_delim", "spec_ptr") })
    else {
        return -1;
    };
    let Ok(delim) = StagedStringDelim::from_raw(delim_kind, pat, Some(spec)) else {
        return -1;
    };
    with_global_runtime(|rt| rt.m10_staging_mut().string_set_delim(delim));
    0
}

/// Appends one source operand to the active `STRING` statement under the active delimiter.
///
/// # Arguments
///
/// * `src_ptr` - Source bytes pointer.
/// * `src_len` - Source byte length.
/// * `spec_ptr` - Optional serialized field spec pointer (`spec_len == 0` for literals).
/// * `spec_len` - Serialized field spec byte length.
///
/// # Safety
///
/// Non-empty `(src_ptr, src_len)` and `(spec_ptr, spec_len)` must reference readable bytes.
#[expect(unsafe_code, reason = "Audited M10 `STRING` source C-ABI entrypoint.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_str_push_src(
    src_ptr: *const u8,
    src_len: usize,
    spec_ptr: *const u8,
    spec_len: usize,
) -> i32 {
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(src) =
        (unsafe { read_raw_slice(src_ptr, src_len, "coblang_rt_str_push_src", "src_ptr") })
    else {
        return -1;
    };
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(spec) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_str_push_src", "spec_ptr") })
    else {
        return -1;
    };
    with_global_runtime(|rt| rt.m10_staging_mut().string_push_src(src, Some(spec)))
        .map_or(-1, |()| 0)
}

/// Executes the staged `STRING` into `(dst_ptr, dst_len)` starting at 1-based `initial_ptr`.
///
/// Returns `0` (`Completed`), `1` (`Overflowed`), or `-1` on invalid destination pointer.
///
/// # Arguments
///
/// * `dst_ptr` - Mutable `INTO` buffer pointer.
/// * `dst_len` - `INTO` byte length.
/// * `initial_ptr` - Initial 1-based `POINTER` value (`1` when omitted).
///
/// # Safety
///
/// When `dst_len > 0`, `dst_ptr` must reference `dst_len` writable bytes.
#[expect(unsafe_code, reason = "Audited M10 `STRING` execute C-ABI entrypoint.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_str_exec(
    dst_ptr: *mut u8,
    dst_len: usize,
    initial_ptr: i64,
) -> i32 {
    // SAFETY: Validated via `write_raw_slice`.
    let Ok(dst) = (unsafe { write_raw_slice(dst_ptr, dst_len, "coblang_rt_str_exec", "dst_ptr") })
    else {
        return -1;
    };
    let outcome = with_global_runtime(|rt| rt.m10_staging_mut().string_exec(dst, initial_ptr));
    match outcome {
        StringFlowOutcome::Completed => 0,
        StringFlowOutcome::Overflowed => 1,
    }
}

/// Reads the final 1-based `POINTER` value produced by the most recent `STRING` or `UNSTRING`.
#[expect(
    unsafe_code,
    reason = "Audited M10 `STRING`/`UNSTRING` pointer query C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_str_last_ptr() -> i64 {
    with_global_runtime(|rt| rt.m10_staging_mut().last_pointer())
}

/// Initializes an `UNSTRING` statement with `(src_ptr, src_len)` and 1-based `initial_ptr`.
///
/// # Arguments
///
/// * `src_ptr` - Source field bytes pointer.
/// * `src_len` - Source field byte length.
/// * `spec_ptr` - Optional serialized source field spec pointer.
/// * `spec_len` - Serialized source field spec byte length.
/// * `initial_ptr` - Initial 1-based `POINTER` value (`1` when omitted).
///
/// # Safety
///
/// Non-empty `(src_ptr, src_len)` and `(spec_ptr, spec_len)` must reference readable bytes.
#[expect(unsafe_code, reason = "Audited M10 `UNSTRING` begin C-ABI entrypoint.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_unstr_begin(
    src_ptr: *const u8,
    src_len: usize,
    spec_ptr: *const u8,
    spec_len: usize,
    initial_ptr: i64,
) -> i32 {
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(src) =
        (unsafe { read_raw_slice(src_ptr, src_len, "coblang_rt_unstr_begin", "src_ptr") })
    else {
        return -1;
    };
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(spec) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_unstr_begin", "spec_ptr") })
    else {
        return -1;
    };
    with_global_runtime(|rt| {
        rt.m10_staging_mut()
            .unstring_begin(src, Some(spec), initial_ptr)
    })
    .map_or(-1, |()| 0)
}

/// Appends one delimiter pattern to the active `UNSTRING` statement.
///
/// # Arguments
///
/// * `is_all` - Non-zero for `DELIMITED BY ALL`, `0` for single delimiter match.
/// * `pat_ptr` - Delimiter pattern bytes pointer.
/// * `pat_len` - Delimiter pattern byte length.
/// * `spec_ptr` - Optional serialized field spec pointer.
/// * `spec_len` - Serialized field spec length.
///
/// # Safety
///
/// Non-empty `(pat_ptr, pat_len)` and `(spec_ptr, spec_len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited M10 `UNSTRING` delimiter C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_unstr_push_delim(
    is_all: i32,
    pat_ptr: *const u8,
    pat_len: usize,
    spec_ptr: *const u8,
    spec_len: usize,
) -> i32 {
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(pat) =
        (unsafe { read_raw_slice(pat_ptr, pat_len, "coblang_rt_unstr_push_delim", "pat_ptr") })
    else {
        return -1;
    };
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(spec) = (unsafe {
        read_raw_slice(
            spec_ptr,
            spec_len,
            "coblang_rt_unstr_push_delim",
            "spec_ptr",
        )
    }) else {
        return -1;
    };
    let mode = if is_all == 0 {
        UnstringMatchMode::Single
    } else {
        UnstringMatchMode::AllRepeated
    };
    with_global_runtime(|rt| {
        rt.m10_staging_mut()
            .unstring_push_delim(mode, pat, Some(spec))
    })
    .map_or(-1, |()| 0)
}

/// Stages serialized field spec metadata for the next `UNSTRING` `DELIMITER IN` slot.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`coblang_rt_core::desc_codec::RuntimeFieldSpec`] pointer.
/// * `spec_len` - Serialized field spec byte length.
///
/// # Safety
///
/// When `spec_len > 0`, `spec_ptr` must reference `spec_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited M10 `UNSTRING` `DELIMITER IN` spec C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_unstr_set_delim_spec(
    spec_ptr: *const u8,
    spec_len: usize,
) -> i32 {
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(spec) = (unsafe {
        read_raw_slice(
            spec_ptr,
            spec_len,
            "coblang_rt_unstr_set_delim_spec",
            "spec_ptr",
        )
    }) else {
        return -1;
    };
    with_global_runtime(|rt| rt.m10_staging_mut().unstring_set_delim_in_spec(spec));
    0
}

/// Advances the active `UNSTRING` into one `INTO` slot.
///
/// Returns `>= 0` (`COUNT IN` character count) when the slot was acted upon, `-1` when skipped
/// (source already exhausted / initial pointer overflow), or `-2` on pointer/descriptor error.
///
/// # Arguments
///
/// * `into_ptr` - Mutable `INTO` field pointer.
/// * `into_len` - `INTO` field byte length.
/// * `into_spec_ptr` - Serialized `INTO` field spec pointer.
/// * `into_spec_len` - Serialized `INTO` field spec byte length.
/// * `delim_ptr` - Optional mutable `DELIMITER IN` buffer pointer (null when omitted).
/// * `delim_len` - `DELIMITER IN` byte length.
///
/// # Safety
///
/// `(into_ptr, into_len)`, `(into_spec_ptr, into_spec_len)`, and non-null `(delim_ptr, delim_len)`
/// must reference valid memory regions.
#[expect(unsafe_code, reason = "Audited M10 `UNSTRING` step C-ABI entrypoint.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_unstr_step(
    into_ptr: *mut u8,
    into_len: usize,
    into_spec_ptr: *const u8,
    into_spec_len: usize,
    delim_ptr: *mut u8,
    delim_len: usize,
) -> i64 {
    // SAFETY: Validated via `write_raw_slice`.
    let Ok(into_buf) =
        (unsafe { write_raw_slice(into_ptr, into_len, "coblang_rt_unstr_step", "into_ptr") })
    else {
        return -2;
    };
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(into_spec) = (unsafe {
        read_raw_slice(
            into_spec_ptr,
            into_spec_len,
            "coblang_rt_unstr_step",
            "into_spec_ptr",
        )
    }) else {
        return -2;
    };
    let delim_opt = if delim_len == 0 && delim_ptr.is_null() {
        None
    } else {
        // SAFETY: Validated via `write_raw_slice` (`delim_len > 0 && delim_ptr.is_null()` -> `-2`).
        let Ok(dbuf) = (unsafe {
            write_raw_slice(delim_ptr, delim_len, "coblang_rt_unstr_step", "delim_ptr")
        }) else {
            return -2;
        };
        Some(dbuf)
    };
    match with_global_runtime(|rt| {
        rt.m10_staging_mut()
            .unstring_step_into(into_buf, into_spec, delim_opt)
    }) {
        Ok(Some(cnt)) => cnt,
        Ok(None) => -1,
        Err(_) => -2,
    }
}

/// Finishes the active `UNSTRING`, returning `0` (`Completed`) or `1` (`Overflowed`).
#[expect(
    unsafe_code,
    reason = "Audited M10 `UNSTRING` finish C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_unstr_finish() -> i32 {
    match with_global_runtime(|rt| rt.m10_staging_mut().unstring_finish()) {
        StringFlowOutcome::Completed => 0,
        StringFlowOutcome::Overflowed => 1,
    }
}

/// Reads the `TALLYING` increment accumulated during the most recent `UNSTRING`.
#[expect(
    unsafe_code,
    reason = "Audited M10 `UNSTRING` tally delta query C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_unstr_tally_delta() -> i64 {
    with_global_runtime(|rt| rt.m10_staging_mut().last_unstring_tally_delta())
}

/// Resets `INSPECT` staging state for `counter_count` `TALLYING` counter slots.
///
/// # Arguments
///
/// * `counter_count` - Number of distinct `TALLYING` counters (`>= 0`).
#[expect(unsafe_code, reason = "Audited M10 `INSPECT` begin C-ABI entrypoint.")]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_insp_begin(counter_count: i64) {
    let n = usize::try_from(counter_count).unwrap_or(0);
    with_global_runtime(|rt| rt.m10_staging_mut().inspect_begin(n));
}

/// Clears staged `AFTER` / `BEFORE` window bounds on `INSPECT`.
#[expect(
    unsafe_code,
    reason = "Audited M10 `INSPECT` clear-window C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_insp_clear_win() {
    with_global_runtime(|rt| rt.m10_staging_mut().inspect_clear_window());
}

/// Stages an `AFTER INITIAL` (`is_before == 0`), `BEFORE INITIAL` (`is_before == 1`), or
/// `INSPECT` scan direction (`is_before == 2`, `op_kind` -> [`coblang_pic::InspectDirection`]).
///
/// # Arguments
///
/// * `is_before` - `0` for `AFTER`, `1` for `BEFORE`, `2` to set [`coblang_pic::InspectDirection`].
/// * `op_kind` - `1` for `FigurativeByte`, `2` for `FigurativeAll`, `0` for `Bytes` (or direction code when `is_before == 2`).
/// * `ptr` - Operand bytes pointer.
/// * `len` - Operand byte length.
/// * `spec_ptr` - Optional serialized field spec pointer.
/// * `spec_len` - Serialized field spec length.
///
/// # Safety
///
/// Non-empty `(ptr, len)` and `(spec_ptr, spec_len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited M10 `INSPECT` set-window C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_insp_set_win(
    is_before: i32,
    op_kind: i32,
    ptr: *const u8,
    len: usize,
    spec_ptr: *const u8,
    spec_len: usize,
) -> i32 {
    if is_before == 2 {
        let dir = coblang_pic::InspectDirection::from_abi_code(op_kind);
        with_global_runtime(|rt| rt.m10_staging_mut().inspect_set_direction(dir));
        return 0;
    }
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(raw) = (unsafe { read_raw_slice(ptr, len, "coblang_rt_insp_set_win", "ptr") }) else {
        return -1;
    };
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(spec) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_insp_set_win", "spec_ptr") })
    else {
        return -1;
    };
    let Ok(op) = StagedInspectOperand::from_raw(op_kind, raw, Some(spec)) else {
        return -1;
    };
    let edge = if is_before == 0 {
        InspectWindowEdge::After
    } else {
        InspectWindowEdge::Before
    };
    with_global_runtime(|rt| rt.m10_staging_mut().inspect_set_window(edge, op));
    0
}

/// Stages a pattern/`FROM` (`slot == 0`) or `BY`/`TO` (`slot != 0`) `INSPECT` operand register.
///
/// # Arguments
///
/// * `slot` - `0` for pattern/`FROM`, non-zero for `BY`/`TO`.
/// * `op_kind` - `1` for `FigurativeByte`, `0` for `Bytes`.
/// * `ptr` - Operand bytes pointer.
/// * `len` - Operand byte length.
/// * `spec_ptr` - Optional serialized field spec pointer.
/// * `spec_len` - Serialized field spec byte length.
///
/// # Safety
///
/// Non-empty `(ptr, len)` and `(spec_ptr, spec_len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited M10 `INSPECT` set-operand C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_insp_set_op(
    slot: i32,
    op_kind: i32,
    ptr: *const u8,
    len: usize,
    spec_ptr: *const u8,
    spec_len: usize,
) -> i32 {
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(raw) = (unsafe { read_raw_slice(ptr, len, "coblang_rt_insp_set_op", "ptr") }) else {
        return -1;
    };
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(spec) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_insp_set_op", "spec_ptr") })
    else {
        return -1;
    };
    let Ok(op) = StagedInspectOperand::from_raw(op_kind, raw, Some(spec)) else {
        return -1;
    };
    let reg = if slot == 0 {
        InspectRegSlot::PatternOrFrom
    } else {
        InspectRegSlot::ByOrTo
    };
    with_global_runtime(|rt| rt.m10_staging_mut().inspect_set_operand(reg, op));
    0
}

/// Appends a `TALLYING` sub-clause using the currently staged registers.
///
/// # Arguments
///
/// * `counter_slot` - Zero-based counter slot index.
/// * `match_kind` - [`coblang_rt_core::m10_staging::InspectMatchKind`] integer code (`0..=4`).
#[expect(
    unsafe_code,
    reason = "Audited M10 `INSPECT` push-tally C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_insp_push_tally(counter_slot: i64, match_kind: i32) {
    let slot = usize::try_from(counter_slot).unwrap_or(0);
    let kind = decode_inspect_match_kind(match_kind);
    with_global_runtime(|rt| {
        rt.m10_staging_mut()
            .inspect_push_tally_from_regs(slot, kind);
    });
}

/// Appends a `REPLACING` sub-clause using the currently staged registers.
///
/// # Arguments
///
/// * `match_kind` - [`coblang_rt_core::m10_staging::InspectMatchKind`] integer code (`0..=4`).
#[expect(
    unsafe_code,
    reason = "Audited M10 `INSPECT` push-replace C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_insp_push_replace(match_kind: i32) {
    let kind = decode_inspect_match_kind(match_kind);
    with_global_runtime(|rt| {
        rt.m10_staging_mut().inspect_push_replace_from_regs(kind);
    });
}

/// Executes all staged `TALLYING` and `REPLACING` clauses on `(target_ptr, target_len)`.
///
/// # Arguments
///
/// * `target_ptr` - Mutable inspected field pointer.
/// * `target_len` - Inspected field byte length.
/// * `spec_ptr` - Optional serialized field spec pointer.
/// * `spec_len` - Serialized field spec byte length.
///
/// # Safety
///
/// `(target_ptr, target_len)` must reference writable bytes and `(spec_ptr, spec_len)` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited M10 `INSPECT` execute C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_insp_exec(
    target_ptr: *mut u8,
    target_len: usize,
    spec_ptr: *const u8,
    spec_len: usize,
) -> i32 {
    // SAFETY: Validated via `write_raw_slice`.
    let Ok(target) =
        (unsafe { write_raw_slice(target_ptr, target_len, "coblang_rt_insp_exec", "target_ptr") })
    else {
        return -1;
    };
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(spec) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_insp_exec", "spec_ptr") })
    else {
        return -1;
    };
    with_global_runtime(|rt| {
        rt.m10_staging_mut()
            .inspect_exec_tally_replace(target, Some(spec))
    })
    .map_or(-1, |()| 0)
}

/// Reads the `TALLYING` increment accumulated for `counter_slot` during `coblang_rt_insp_exec`.
///
/// # Arguments
///
/// * `counter_slot` - Zero-based counter slot index.
#[expect(
    unsafe_code,
    reason = "Audited M10 `INSPECT` tally delta query C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_insp_get_delta(counter_slot: i64) -> i64 {
    let slot = usize::try_from(counter_slot).unwrap_or(0);
    with_global_runtime(|rt| rt.m10_staging_mut().inspect_tally_delta(slot))
}

/// Executes `INSPECT ... CONVERTING ...` or `TRANSFORM` on `(target_ptr, target_len)` using staged registers.
///
/// # Arguments
///
/// * `target_ptr` - Mutable inspected field pointer.
/// * `target_len` - Inspected field byte length.
/// * `spec_ptr` - Optional serialized field spec pointer.
/// * `spec_len` - Serialized field spec byte length.
///
/// # Safety
///
/// `(target_ptr, target_len)` must reference writable bytes and `(spec_ptr, spec_len)` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited M10 `INSPECT CONVERTING` / `TRANSFORM` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_insp_convert(
    target_ptr: *mut u8,
    target_len: usize,
    spec_ptr: *const u8,
    spec_len: usize,
) -> i32 {
    // SAFETY: Validated via `write_raw_slice`.
    let Ok(target) = (unsafe {
        write_raw_slice(
            target_ptr,
            target_len,
            "coblang_rt_insp_convert",
            "target_ptr",
        )
    }) else {
        return -1;
    };
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(spec) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_insp_convert", "spec_ptr") })
    else {
        return -1;
    };
    with_global_runtime(|rt| {
        rt.m10_staging_mut()
            .inspect_exec_converting_from_regs(target, Some(spec))
    })
    .map_or(-1, |()| 0)
}

/// Stages the `INTO` destination field spec for `STRING` (`NATIONAL` / `UTF-8` character-unit mode).
///
/// # Arguments
///
/// * `spec_ptr` - Serialized `RuntimeFieldSpec` pointer (`spec_len == 0` allows null).
/// * `spec_len` - Serialized `RuntimeFieldSpec` byte length.
///
/// # Safety
///
/// Non-empty `(spec_ptr, spec_len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited M17 `STRING` destination spec C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_str_set_dst_spec(spec_ptr: *const u8, spec_len: usize) -> i32 {
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(spec) = (unsafe {
        read_raw_slice(
            spec_ptr,
            spec_len,
            "coblang_rt_str_set_dst_spec",
            "spec_ptr",
        )
    }) else {
        return -1;
    };
    with_global_runtime(|rt| rt.m10_staging_mut().string_set_dst_spec(Some(spec)))
        .map_or(-1, |()| 0)
}

/// Computes the 0-based byte offset of 1-based UTF-8 character position `one_based_char` in `(ptr, len)`.
///
/// # Arguments
///
/// * `ptr` - UTF-8 field byte pointer (`len == 0` allows null).
/// * `len` - Field byte length.
/// * `one_based_char` - 1-based character index.
///
/// # Safety
///
/// Non-empty `(ptr, len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited M17 UTF-8 refmod byte-offset C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_utf8_refmod_off(
    ptr: *const u8,
    len: usize,
    one_based_char: i64,
) -> i64 {
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(bytes) = (unsafe { read_raw_slice(ptr, len, "coblang_rt_utf8_refmod_off", "ptr") })
    else {
        return 0;
    };
    coblang_rt_core::field_ops::utf8_refmod_byte_offset(bytes, one_based_char)
}

/// Computes the UTF-8 slice byte length for `char_count` scalars starting at `byte_off` in `(ptr, len)`.
///
/// # Arguments
///
/// * `ptr` - UTF-8 field byte pointer (`len == 0` allows null).
/// * `len` - Field byte length.
/// * `byte_off` - 0-based starting byte offset.
/// * `char_count` - Requested scalar count (`< 0` selects rest of field).
///
/// # Safety
///
/// Non-empty `(ptr, len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited M17 UTF-8 refmod byte-length C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_utf8_refmod_len(
    ptr: *const u8,
    len: usize,
    byte_off: i64,
    char_count: i64,
) -> i64 {
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(bytes) = (unsafe { read_raw_slice(ptr, len, "coblang_rt_utf8_refmod_len", "ptr") })
    else {
        return 0;
    };
    coblang_rt_core::field_ops::utf8_refmod_byte_length(bytes, byte_off, char_count)
}

#[cfg(test)]
mod m10e_tests {
    use core::ptr;

    use coblang_decimal::PackedSignPolicy;
    use coblang_hir::HirType;
    use coblang_pic::MoveFieldDesc;
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};

    use super::{
        coblang_rt_insp_begin, coblang_rt_insp_clear_win, coblang_rt_insp_convert,
        coblang_rt_insp_exec, coblang_rt_insp_get_delta, coblang_rt_insp_push_replace,
        coblang_rt_insp_push_tally, coblang_rt_insp_set_op, coblang_rt_insp_set_win,
        coblang_rt_str_begin, coblang_rt_str_set_dst_spec, coblang_rt_utf8_refmod_len,
        coblang_rt_utf8_refmod_off,
    };

    /// Verifies `INSPECT BACKWARD` C-ABI staging (`is_before == 2`), `str_set_dst_spec`, and UTF-8 refmod helpers.
    #[test]
    #[expect(
        unsafe_code,
        reason = "Unit test invoking audited M10 C-ABI functions."
    )]
    fn inspect_backward_abi_and_utf8_refmod_entrypoints() {
        coblang_rt_insp_begin(1);
        coblang_rt_insp_clear_win();
        let pat = b"AB";
        let by = b"XY";
        let mut target = *b"ABXAB";
        // SAFETY: Valid slices and null zero-length specs.
        unsafe {
            assert_eq!(
                coblang_rt_insp_set_win(2, 1, ptr::null(), 0, ptr::null(), 0),
                0
            );
            assert_eq!(
                coblang_rt_insp_set_op(0, 0, pat.as_ptr(), pat.len(), ptr::null(), 0),
                0
            );
            assert_eq!(
                coblang_rt_insp_set_op(1, 0, by.as_ptr(), by.len(), ptr::null(), 0),
                0
            );
            coblang_rt_insp_push_tally(0, 2);
            coblang_rt_insp_push_replace(2);
            assert_eq!(
                coblang_rt_insp_exec(target.as_mut_ptr(), target.len(), ptr::null(), 0),
                0
            );
            assert_eq!(coblang_rt_insp_get_delta(0), 1);
            assert_eq!(&target, b"ABXXY");

            assert_eq!(
                coblang_rt_insp_set_win(2, 1, ptr::null(), 0, ptr::null(), 0),
                0
            );
            assert_eq!(
                coblang_rt_insp_set_op(0, 0, b"XY".as_ptr(), 2, ptr::null(), 0),
                0
            );
            assert_eq!(
                coblang_rt_insp_set_op(1, 0, b"xy".as_ptr(), 2, ptr::null(), 0),
                0
            );
            assert_eq!(
                coblang_rt_insp_convert(target.as_mut_ptr(), target.len(), ptr::null(), 0),
                0
            );
            assert_eq!(&target, b"ABXxy");

            coblang_rt_str_begin();
            let u8_spec = encode_field_spec(&RuntimeFieldSpec {
                desc: MoveFieldDesc::standard_gnu(HirType::Utf8 { byte_len: 4 }),
                packed_sign_rule: PackedSignPolicy::Gnu,
            });
            assert_eq!(
                coblang_rt_str_set_dst_spec(u8_spec.as_ptr(), u8_spec.len()),
                0
            );
            assert_eq!(coblang_rt_str_set_dst_spec(ptr::null(), 1), -1);

            let utf8_s = "aé中".as_bytes();
            assert_eq!(
                coblang_rt_utf8_refmod_off(utf8_s.as_ptr(), utf8_s.len(), 2),
                1
            );
            assert_eq!(coblang_rt_utf8_refmod_off(ptr::null(), 1, 1), 0);
            assert_eq!(
                coblang_rt_utf8_refmod_len(utf8_s.as_ptr(), utf8_s.len(), 1, 2),
                5
            );
            assert_eq!(coblang_rt_utf8_refmod_len(ptr::null(), 1, 0, 1), 0);
        }
    }
}
