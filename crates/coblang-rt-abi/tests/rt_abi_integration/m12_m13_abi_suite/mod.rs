//! Modularized integration tests for `m12_m13_abi_suite`.

use crate::common_locks::GLOBAL_RT_ABI_LOCK as ABI_TEST_LOCK;
use coblang_decimal::FixedDecimal;
use coblang_intrinsics::IntrinsicId;
use coblang_rt::m12_abi::{
    CobUdfEntryFn, coblang_rt_m12_apply_refmod, coblang_rt_m12_begin, coblang_rt_m12_enter_module,
    coblang_rt_m12_eval_bytes, coblang_rt_m12_eval_to_dec, coblang_rt_m12_format_display_dec,
    coblang_rt_m12_invoke_udf, coblang_rt_m12_leave_module, coblang_rt_m12_pop_dec_arg,
    coblang_rt_m12_push_alg_probe, coblang_rt_m12_push_bytes_arg, coblang_rt_m12_push_keyword_arg,
    coblang_rt_m12_push_omitted_arg, coblang_rt_m12_register_udf, coblang_rt_m12_series_begin,
    coblang_rt_m12_series_end, coblang_rt_m12_set_context, reset_m12_state,
};
use coblang_rt::m13_abi::{
    coblang_rt_m13_check_fatal_unhandled, coblang_rt_m13_clear_last_exception,
    coblang_rt_m13_debug_prepare, coblang_rt_m13_debug_set_suppress, coblang_rt_m13_enter_decl,
    coblang_rt_m13_finish_decl, coblang_rt_m13_last_exception_off, coblang_rt_m13_match_ec,
    coblang_rt_m13_raise, coblang_rt_m13_rec_frame_begin, coblang_rt_m13_rec_frame_restore,
    coblang_rt_m13_rec_frame_save, coblang_rt_m13_set_resume, coblang_rt_m13_set_stmt_loc,
    coblang_rt_m13_set_turn, coblang_rt_m13_take_pending_ec, coblang_rt_m13_unhandled_ec,
    note_io_exception, note_runtime_exception, reset_m13_state,
};
use coblang_rt_core::exceptions::ExceptionCode;
use coblang_rt_core::with_global_runtime;
use std::ffi::c_void;
use std::ptr;

/// Shared helper slice `helpers_ext`.
mod helpers_ext;
use self::helpers_ext::*;

/// Sample compiled UDF callback writing `"UDF!"` into `ret_ptr`.
///
/// # Arguments
///
/// * `argc` - Argument count.
/// * `argv_ptrs` - Pointer to `argc` argument byte pointers.
/// * `argv_lens` - Pointer to `argc` argument byte lengths.
/// * `ret_ptr` - Return value byte buffer pointer.
/// * `ret_len` - Return value byte buffer length.
///
/// # Safety
///
/// When `argc > 0` and pointers are non-null, `argv_ptrs`/`argv_lens` must span `argc` entries and `ret_ptr` must span `ret_len` writable bytes.
#[expect(unsafe_code, reason = "Test UDF callback matching CobUdfEntryFn.")]
unsafe extern "C" fn sample_udf_cb(
    argc: i32,
    argv_ptrs: *const *mut u8,
    argv_lens: *const usize,
    ret_ptr: *mut u8,
    ret_len: usize,
) -> i32 {
    if argc > 0 && !argv_ptrs.is_null() && !argv_lens.is_null() && !ret_ptr.is_null() {
        // SAFETY: Test caller provides valid argument arrays and return buffer.
        unsafe {
            let p0 = *argv_ptrs;
            let l0 = (*argv_lens).min(ret_len);
            if !p0.is_null() && l0 > 0 {
                ptr::copy_nonoverlapping(p0, ret_ptr, l0);
            }
        }
    }
    42
}

/// Pushes a decimal string onto the runtime decimal stack and stages it as an M12 argument.
///
/// # Arguments
///
/// * `s` - Test `&str` s argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn stage_dec(s: &str) {
    let d = FixedDecimal::parse_str(s).unwrap_or(FixedDecimal::ZERO);
    with_global_runtime(|rt| rt.decimal_stack_mut().push_decimal(d));
    assert_eq!(coblang_rt_m12_pop_dec_arg(), 0);
}

/// Pops the top decimal result from the runtime decimal stack.
fn pop_dec() -> FixedDecimal {
    with_global_runtime(|rt| {
        rt.decimal_stack_mut()
            .pop_decimal()
            .unwrap_or(FixedDecimal::ZERO)
    })
}

/// Stages a byte slice with `cat` (`0`=Alpha, `1`=National, `2`=Utf8, `3`=`PointerSlot`).
///
/// # Arguments
///
/// * `b` - Test `&[u8]` b argument.
/// * `cat` - Test `i32` cat argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Helper wrapping coblang_rt_m12_push_bytes_arg.")]
fn stage_bytes(b: &[u8], cat: i32) {
    // SAFETY: `b` is a valid in-bounds slice for the duration of the FFI call.
    unsafe {
        assert_eq!(coblang_rt_m12_push_bytes_arg(b.as_ptr(), b.len(), cat), 0);
    }
}

/// Stages an uppercase modifier keyword.
#[expect(
    unsafe_code,
    reason = "Helper wrapping coblang_rt_m12_push_keyword_arg."
)]
/// Helper `stage_kw`.
///
/// # Arguments
///
/// * `kw` - Test `&str` kw argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn stage_kw(kw: &str) {
    // SAFETY: `kw` is a valid UTF-8 byte slice for the duration of the FFI call.
    unsafe {
        assert_eq!(coblang_rt_m12_push_keyword_arg(kw.as_ptr(), kw.len()), 0);
    }
}

/// Evaluates the active M12 numeric frame and pops the resulting `FixedDecimal`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn eval_num_ok() -> FixedDecimal {
    let rc = coblang_rt_m12_eval_to_dec();
    assert!(rc == 0 || rc == 1);
    pop_dec()
}

/// Evaluates the active M12 byte frame and returns the copied `Vec<u8>`.
///
/// # Arguments
///
/// * `expected_rc` - Test `i32` expected rc argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Helper wrapping coblang_rt_m12_eval_bytes.")]
fn eval_bytes_vec(expected_rc: i32) -> Vec<u8> {
    // SAFETY: Output pointers reference local stack variables, and returned arena slice is copied immediately.
    unsafe {
        let mut p: *const u8 = ptr::null();
        let mut l: i64 = 0;
        let rc = coblang_rt_m12_eval_bytes(&raw mut p, &raw mut l);
        if expected_rc == 1 {
            assert_eq!(rc, 1);
        } else {
            assert!(rc == 0 || rc == 1);
        }
        let len = usize::try_from(l.max(0)).unwrap_or(0);
        if len == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(p, len).to_vec()
        }
    }
}

/// Exercises empty-stack guards on M12 C-ABI entrypoints.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Helper exercising M12 C-ABI guards.")]
fn check_m12_guards() {
    // SAFETY: All pointer/length pairs passed to M12 C-ABI functions are valid stack buffers or intentional null checks.
    unsafe {
        assert_eq!(coblang_rt_m12_eval_to_dec(), -1);
        let _ignored = pop_dec();
        let mut out_p: *const u8 = ptr::null();
        let mut out_l: i64 = 0;
        assert_eq!(
            coblang_rt_m12_eval_bytes(ptr::null_mut(), &raw mut out_l),
            -1
        );
        assert_eq!(
            coblang_rt_m12_eval_bytes(&raw mut out_p, ptr::null_mut()),
            -1
        );
        assert_eq!(
            coblang_rt_m12_eval_bytes(&raw mut out_p, &raw mut out_l),
            -1
        );
        assert_eq!(
            coblang_rt_m12_format_display_dec(0, 1, 0, 0, 0, 0, ptr::null_mut(), &raw mut out_l),
            -1
        );
        assert_eq!(
            coblang_rt_m12_format_display_dec(0, 1, 0, 0, 0, 0, &raw mut out_p, ptr::null_mut()),
            -1
        );
        assert_eq!(coblang_rt_m12_push_bytes_arg(ptr::null(), 4, 0), -1);
        assert_eq!(coblang_rt_m12_push_keyword_arg(ptr::null(), 4), -1);
        assert_eq!(coblang_rt_m12_push_bytes_arg(b"a".as_ptr(), 1, 0), 0);
        assert_eq!(coblang_rt_m12_push_keyword_arg(b"A".as_ptr(), 1), 0);
        assert_eq!(coblang_rt_m12_pop_dec_arg(), 0);
        assert_eq!(coblang_rt_m12_push_omitted_arg(), 0);
        assert_eq!(coblang_rt_m12_push_alg_probe(1, 0, 0), 0);
        assert_eq!(coblang_rt_m12_series_begin(1), 0);
        assert_eq!(coblang_rt_m12_series_end(), 0);
        assert_eq!(
            coblang_rt_m12_set_context(ptr::null(), 2, ptr::null(), 256, ptr::null(), 2),
            0
        );
        coblang_rt_m12_begin(i32::from(IntrinsicId::Abs.to_abi_code()), 0);
        assert_eq!(coblang_rt_m12_series_end(), 0);
        assert_eq!(
            coblang_rt_m12_set_context(ptr::null(), 2, ptr::null(), 0, ptr::null(), 2),
            0
        );
        assert_eq!(
            coblang_rt_m12_set_context(ptr::null(), 2, ptr::null(), 256, ptr::null(), 2),
            0
        );
        assert_eq!(eval_num_ok(), FixedDecimal::ZERO);
    }
    check_m12_udf_registration_and_call();
    check_m12_content_length_and_invalid_abi();
}

/// Exercises UDF registration and invocation C-ABI entrypoints.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Helper exercising M12 UDF registration and invocation."
)]
fn check_m12_udf_registration_and_call() {
    // SAFETY: All pointer/length pairs passed to UDF C-ABI functions are valid stack slices or intentional null checks.
    unsafe {
        let udf_name = b"my-udf";
        assert_eq!(
            coblang_rt_m12_register_udf(udf_name.as_ptr(), udf_name.len(), ptr::null()),
            -1
        );
        let fn_void = sample_udf_cb as CobUdfEntryFn as *const c_void;
        assert_eq!(coblang_rt_m12_register_udf(ptr::null(), 3, fn_void), -1);
        assert_eq!(
            coblang_rt_m12_register_udf(udf_name.as_ptr(), udf_name.len(), fn_void),
            0
        );
        assert_eq!(
            coblang_rt_m12_invoke_udf(
                ptr::null(),
                3,
                0,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                0
            ),
            -1
        );
        let missing = b"no-such-udf";
        assert_eq!(
            coblang_rt_m12_invoke_udf(
                missing.as_ptr(),
                missing.len(),
                0,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                0
            ),
            -1
        );
        let mut arg_buf = *b"HELLO";
        let mut ret_buf = [0_u8; 5];
        let argv_p = [arg_buf.as_mut_ptr()];
        let argv_l = [arg_buf.len()];
        assert_eq!(
            coblang_rt_m12_invoke_udf(
                udf_name.as_ptr(),
                udf_name.len(),
                1,
                argv_p.as_ptr(),
                argv_l.as_ptr(),
                ret_buf.as_mut_ptr(),
                ret_buf.len()
            ),
            42
        );
        assert_eq!(&ret_buf, b"HELLO");
    }
}

/// Exercises `CONTENT-LENGTH` (`abi_code = -1`) and invalid `abi_code` numeric fallbacks.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn check_m12_content_length_and_invalid_abi() {
    coblang_rt_m12_begin(-1, 0);
    stage_bytes(&0_usize.to_ne_bytes(), 3);
    assert_eq!(eval_num_ok(), FixedDecimal::ZERO);

    let cstr = b"abcd\0ef";
    let cstr_addr = cstr.as_ptr().expose_provenance();
    coblang_rt_m12_begin(-1, 0);
    stage_bytes(&cstr_addr.to_ne_bytes(), 3);
    assert_eq!(eval_num_ok(), FixedDecimal::from_i64(4));

    coblang_rt_m12_begin(-1, 0);
    stage_bytes(cstr, 0);
    assert_eq!(eval_num_ok(), FixedDecimal::from_i64(4));

    coblang_rt_m12_begin(-1, 0);
    stage_kw("OTHER");
    assert_eq!(eval_num_ok(), FixedDecimal::ZERO);

    coblang_rt_m12_begin(9999, 0);
    assert_eq!(eval_num_ok(), FixedDecimal::ZERO);
    coblang_rt_m12_begin(i32::from(IntrinsicId::UpperCase.to_abi_code()), 0);
    assert_eq!(eval_num_ok(), FixedDecimal::ZERO);
}

/// Exercises math, algebraic probe, and statistical series numeric intrinsics.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn check_m12_math_alg_and_series_intrinsics() {
    for (id, a0) in [
        (IntrinsicId::Abs, "-5.25"),
        (IntrinsicId::Acos, "0.5"),
        (IntrinsicId::Asin, "0.5"),
        (IntrinsicId::Atan, "1.0"),
        (IntrinsicId::Cos, "0.5"),
        (IntrinsicId::Exp, "1.0"),
        (IntrinsicId::Exp10, "2.0"),
        (IntrinsicId::Factorial, "5"),
        (IntrinsicId::FractionPart, "-3.75"),
        (IntrinsicId::Integer, "-3.2"),
        (IntrinsicId::IntegerPart, "-3.75"),
        (IntrinsicId::Log, "2.5"),
        (IntrinsicId::Log10, "100"),
        (IntrinsicId::Sign, "-9"),
        (IntrinsicId::Sin, "0.5"),
        (IntrinsicId::Sqrt, "9"),
        (IntrinsicId::Tan, "0.5"),
    ] {
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        stage_dec(a0);
        let _ignored = eval_num_ok();
    }
    for id in [
        IntrinsicId::E,
        IntrinsicId::Pi,
        IntrinsicId::SecondsPastMidnight,
    ] {
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        let _ignored = eval_num_ok();
    }
    for id in [IntrinsicId::Mod, IntrinsicId::Rem, IntrinsicId::Annuity] {
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        stage_dec("11");
        stage_dec("4");
        let _ignored = eval_num_ok();
    }
    coblang_rt_m12_begin(i32::from(IntrinsicId::Sqrt.to_abi_code()), 0);
    stage_dec("-1");
    assert_eq!(coblang_rt_m12_eval_to_dec(), 1);
    assert_eq!(pop_dec(), FixedDecimal::ZERO);

    coblang_rt_m12_begin(i32::from(IntrinsicId::HighestAlgebraic.to_abi_code()), 0);
    assert_eq!(eval_num_ok(), FixedDecimal::ZERO);
    for id in [
        IntrinsicId::HighestAlgebraic,
        IntrinsicId::LowestAlgebraic,
        IntrinsicId::SmallestAlgebraic,
    ] {
        for &(digits, scale, signed) in &[
            (0, 11, 1),
            (0, 11, 0),
            (0, 12, 1),
            (0, 12, 0),
            (0, 14, 1),
            (0, 14, 0),
            (0, 18, 1),
            (0, 18, 0),
            (0, 1, 1),
            (0, 2, 1),
            (5, 2, 1),
            (5, 2, 0),
        ] {
            coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
            coblang_rt_m12_push_alg_probe(digits, scale, signed);
            let _ignored = eval_num_ok();
        }
    }
    check_m12_statistical_series_and_random();
}

/// Exercises `PRESENT-VALUE`, statistical series, alpha `ORD-MAX`/`ORD-MIN`, and `RANDOM`.
fn check_m12_statistical_series_and_random() {
    coblang_rt_m12_begin(i32::from(IntrinsicId::PresentValue.to_abi_code()), 0);
    stage_dec("0.05");
    coblang_rt_m12_series_begin(1);
    stage_dec("100");
    stage_dec("200");
    coblang_rt_m12_series_end();
    stage_dec("300");
    coblang_rt_m12_push_omitted_arg();
    let _ignored = eval_num_ok();

    for id in [
        IntrinsicId::Max,
        IntrinsicId::Min,
        IntrinsicId::OrdMax,
        IntrinsicId::OrdMin,
        IntrinsicId::Sum,
        IntrinsicId::Mean,
        IntrinsicId::Median,
        IntrinsicId::Midrange,
        IntrinsicId::Range,
        IntrinsicId::Variance,
        IntrinsicId::StandardDeviation,
    ] {
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        stage_dec("10");
        coblang_rt_m12_series_begin(1);
        stage_dec("30");
        stage_dec("20");
        coblang_rt_m12_series_end();
        let _ignored = eval_num_ok();
    }
    for id in [IntrinsicId::OrdMax, IntrinsicId::OrdMin] {
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        coblang_rt_m12_series_begin(0);
        stage_bytes(b"bb", 0);
        stage_bytes(b"aa", 0);
        coblang_rt_m12_series_end();
        stage_bytes(b"cc", 0);
        coblang_rt_m12_push_omitted_arg();
        let _ignored = eval_num_ok();
    }
    coblang_rt_m12_begin(i32::from(IntrinsicId::Random.to_abi_code()), 0);
    stage_dec("7");
    let _ignored = eval_num_ok();
    coblang_rt_m12_begin(i32::from(IntrinsicId::Random.to_abi_code()), 0);
    coblang_rt_m12_push_omitted_arg();
    let _ignored = eval_num_ok();
    coblang_rt_m12_begin(i32::from(IntrinsicId::Random.to_abi_code()), 0);
    let _ignored = eval_num_ok();
}

/// Exercises calendar/date numeric intrinsics and sliding-window bounds.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn check_m12_date_numeric_intrinsics() {
    for (id, arg) in [
        (IntrinsicId::IntegerOfDate, "20261120"),
        (IntrinsicId::DateOfInteger, "155600"),
        (IntrinsicId::IntegerOfDay, "2026324"),
        (IntrinsicId::DayOfInteger, "155600"),
        (IntrinsicId::TestDateYyyymmdd, "20261120"),
        (IntrinsicId::TestDayYyyyddd, "2026324"),
    ] {
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        stage_dec(arg);
        let _ignored = eval_num_ok();
    }
    for (id, a0) in [
        (IntrinsicId::YearToYyyy, "26"),
        (IntrinsicId::DateToYyyymmdd, "261120"),
        (IntrinsicId::DayToYyyyddd, "26324"),
    ] {
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        stage_dec(a0);
        let _ignored = eval_num_ok();

        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        stage_dec(a0);
        stage_dec("50");
        stage_dec("2020");
        let _ignored = eval_num_ok();
    }
    coblang_rt_m12_begin(i32::from(IntrinsicId::YearToYyyy.to_abi_code()), 0);
    stage_dec("26");
    stage_dec("50");
    coblang_rt_m12_push_omitted_arg();
    let _ignored = eval_num_ok();

    for bad_yr in ["1200", "10000"] {
        coblang_rt_m12_begin(i32::from(IntrinsicId::YearToYyyy.to_abi_code()), 0);
        stage_dec("26");
        coblang_rt_m12_push_omitted_arg();
        stage_dec(bad_yr);
        assert_eq!(coblang_rt_m12_eval_to_dec(), 1);
        let _ignored = pop_dec();
    }

    coblang_rt_m12_begin(i32::from(IntrinsicId::IntegerOfDate.to_abi_code()), 0);
    stage_dec("999999999999999999999999999999");
    assert_eq!(coblang_rt_m12_eval_to_dec(), 1);
    let _ignored = pop_dec();

    coblang_rt_m12_begin(i32::from(IntrinsicId::CombinedDatetime.to_abi_code()), 0);
    stage_dec("1");
    stage_dec("43200");
    let _ignored = eval_num_ok();

    for (id, fmt, val) in [
        (
            IntrinsicId::IntegerOfFormattedDate,
            &b"YYYY-MM-DD"[..],
            &b"2026-11-20"[..],
        ),
        (
            IntrinsicId::SecondsFromFormattedTime,
            &b"hh:mm:ss"[..],
            &b"01:02:03"[..],
        ),
    ] {
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        stage_bytes(fmt, 0);
        stage_bytes(val, 0);
        let _ignored = eval_num_ok();
    }
    coblang_rt_m12_begin(
        i32::from(IntrinsicId::TestFormattedDatetime.to_abi_code()),
        0,
    );
    stage_bytes(b"YYYY-MM-DD", 0);
    stage_bytes(b"2026-11-20", 0);
    assert_eq!(eval_num_ok(), FixedDecimal::ZERO);
}

/// Exercises string/Unicode numeric intrinsics (`BYTE-LENGTH`, `LENGTH`, `ORD`, `FIND-STRING`, `NUMVAL*`, `U*`).
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Calls coblang_rt_m12_set_context.")]
fn check_m12_string_and_unicode_numeric_intrinsics() {
    coblang_rt_m12_begin(i32::from(IntrinsicId::ByteLength.to_abi_code()), 0);
    stage_bytes(b"hello", 0);
    assert_eq!(eval_num_ok(), FixedDecimal::from_i64(5));

    for (id, bytes, cat, kw) in [
        (IntrinsicId::Length, &b"hello"[..], 0, Some("PHYSICAL")),
        (IntrinsicId::Length, &b"hello"[..], 0, Some("LOGICAL")),
        (IntrinsicId::Length, &[0x00, b'A', 0x00, b'B'][..], 1, None),
        (IntrinsicId::Length, "éa".as_bytes(), 2, None),
        (IntrinsicId::Length, &[0xFF, 0xFE][..], 2, None),
        (IntrinsicId::LengthAn, &b"abc"[..], 0, None),
    ] {
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        stage_bytes(bytes, cat);
        if let Some(k) = kw {
            stage_kw(k);
        }
        let _ignored = eval_num_ok();
    }
    coblang_rt_m12_begin(i32::from(IntrinsicId::Length.to_abi_code()), 0);
    assert_eq!(eval_num_ok(), FixedDecimal::ZERO);

    coblang_rt_m12_begin(i32::from(IntrinsicId::StoredCharLength.to_abi_code()), 0);
    stage_bytes(b"hi  ", 0);
    assert_eq!(eval_num_ok(), FixedDecimal::from_i64(2));

    let mut custom_ranks = [0_u8; 256];
    for (i, slot) in custom_ranks.iter_mut().enumerate() {
        *slot = u8::try_from(255 - i).unwrap_or(0);
    }
    coblang_rt_m12_begin(i32::from(IntrinsicId::Ord.to_abi_code()), 0);
    // SAFETY: `custom_ranks` and literal byte slices remain valid for the duration of the FFI call.
    unsafe {
        coblang_rt_m12_set_context(
            b"".as_ptr(),
            0,
            custom_ranks.as_ptr(),
            256,
            b"L".as_ptr(),
            1,
        );
    }
    stage_bytes(b"A", 0);
    let _ignored = eval_num_ok();

    for extra in [&custom_ranks[..], &b"short"[..]] {
        coblang_rt_m12_begin(i32::from(IntrinsicId::Ord.to_abi_code()), 0);
        stage_bytes(b"A", 0);
        stage_bytes(extra, 0);
        let _ignored = eval_num_ok();
    }

    coblang_rt_m12_begin(i32::from(IntrinsicId::FindString.to_abi_code()), 0);
    stage_bytes(b"AbcAbc", 0);
    stage_bytes(b"abc", 0);
    stage_kw("LAST");
    stage_kw("ANYCASE");
    stage_kw("FIRST");
    stage_dec("1");
    coblang_rt_m12_push_omitted_arg();
    let _ignored = eval_num_ok();
    check_m12_numval_and_utf8_numeric();
}

/// Exercises `NUMVAL*`, `INTEGER-OF-BOOLEAN`, and UTF-8 `U*` numeric intrinsics.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn check_m12_numval_and_utf8_numeric() {
    coblang_rt_m12_begin(i32::from(IntrinsicId::TestNumval.to_abi_code()), 1);
    stage_bytes(b"12,34", 0);
    assert_eq!(eval_num_ok(), FixedDecimal::ZERO);

    coblang_rt_m12_begin(i32::from(IntrinsicId::Numval.to_abi_code()), 1);
    stage_bytes(b"12,34", 0);
    let _ignored = eval_num_ok();

    coblang_rt_m12_begin(i32::from(IntrinsicId::TestNumvalC.to_abi_code()), 0);
    stage_bytes(b"eur 12.34", 0);
    stage_bytes(b" EUR ", 0);
    stage_kw("ANYCASE");
    stage_kw("OTHER");
    assert_eq!(eval_num_ok(), FixedDecimal::ZERO);

    coblang_rt_m12_begin(i32::from(IntrinsicId::NumvalC.to_abi_code()), 0);
    stage_bytes(b" 12.34", 0);
    stage_bytes(b"   ", 0);
    coblang_rt_m12_push_omitted_arg();
    stage_dec("0");
    let _ignored = eval_num_ok();

    coblang_rt_m12_begin(i32::from(IntrinsicId::TestNumvalF.to_abi_code()), 0);
    stage_bytes(b"1.5E+2", 0);
    assert_eq!(eval_num_ok(), FixedDecimal::ZERO);

    coblang_rt_m12_begin(i32::from(IntrinsicId::NumvalF.to_abi_code()), 0);
    stage_bytes(b"1.5E+2", 0);
    let _ignored = eval_num_ok();

    coblang_rt_m12_begin(i32::from(IntrinsicId::IntegerOfBoolean.to_abi_code()), 0);
    stage_bytes(b"101", 0);
    assert_eq!(eval_num_ok(), FixedDecimal::from_i64(5));

    for id in [
        IntrinsicId::Ulength,
        IntrinsicId::Usupplementary,
        IntrinsicId::Uvalid,
    ] {
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        stage_bytes("A😀".as_bytes(), 2);
        let _ignored = eval_num_ok();
    }
    coblang_rt_m12_begin(i32::from(IntrinsicId::Ulength.to_abi_code()), 0);
    stage_bytes(&[0x00, b'A'], 1);
    let _ignored = eval_num_ok();
    coblang_rt_m12_begin(i32::from(IntrinsicId::Ulength.to_abi_code()), 0);
    assert_eq!(eval_num_ok(), FixedDecimal::ZERO);

    for id in [IntrinsicId::Upos, IntrinsicId::Uwidth] {
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        stage_bytes("A😀".as_bytes(), 2);
        stage_dec("1");
        let _ignored = eval_num_ok();

        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        stage_bytes(b"A", 2);
        stage_dec("-1");
        assert_eq!(coblang_rt_m12_eval_to_dec(), 1);
        let _ignored = pop_dec();
    }
}

/// Exercises `coblang_rt_m12_format_display_dec` modes and 256-slot arena ring wraparound.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Calls coblang_rt_m12_format_display_dec.")]
fn check_m12_format_display_dec_and_ring_wrap() {
    let mut out_p: *const u8 = ptr::null();
    let mut out_l: i64 = 0;
    let abs_code = i32::from(IntrinsicId::Abs.to_abi_code());
    let bl_code = i32::from(IntrinsicId::ByteLength.to_abi_code());
    let mean_code = i32::from(IntrinsicId::Mean.to_abi_code());
    let mid_code = i32::from(IntrinsicId::Midrange.to_abi_code());
    let pv_code = i32::from(IntrinsicId::PresentValue.to_abi_code());
    let sin_code = i32::from(IntrinsicId::Sin.to_abi_code());

    // SAFETY: `out_p` and `out_l` point to local stack variables, and arena slices are read before next call.
    unsafe {
        for &(mode, abi, digits, scale, signed, comma, val_s, expected) in &[
            (0, 1, 0, 0, 0, 0, "12.50", &b"12.50"[..]),
            (1, -1, 0, 0, 0, 0, "7", &b"0000000007"[..]),
            (1, bl_code, 0, 0, 0, 0, "12", &b"0000000012"[..]),
            (
                1,
                bl_code,
                0,
                0,
                0,
                0,
                "999999999999999999999999999999",
                &b"999999999999999999999999999999"[..],
            ),
            (1, abs_code, 0, 0, 0, 0, "25", &b"25"[..]),
            (1, abs_code, 4, -1, 0, 0, "25", &b"25"[..]),
            (1, abs_code, 4, 0, 0, 0, "25", &b"0025"[..]),
            (1, bl_code, 0, 0, 0, 0, "-1", &b"-1"[..]),
            (1, abs_code, 4, 0, 1, 0, "25", &b"+0025"[..]),
            (1, abs_code, 4, 2, 0, 1, "-3.5", &b"-03,50"[..]),
            (1, mean_code, 0, 0, 1, 0, "-4.200", &b"-00000004.2"[..]),
            (1, mid_code, 0, 0, 1, 0, "-4.200", &b"-000000004.2"[..]),
            (1, pv_code, 0, 0, 0, 0, "12.00", &b"00012"[..]),
            (1, sin_code, 0, 0, 1, 0, "5.000", &b"5"[..]),
            (1, sin_code, 0, 0, 1, 0, "9", &b"9"[..]),
        ] {
            let d = FixedDecimal::parse_str(val_s).unwrap_or(FixedDecimal::ZERO);
            with_global_runtime(|rt| rt.decimal_stack_mut().push_decimal(d));
            assert_eq!(
                coblang_rt_m12_format_display_dec(
                    mode,
                    abi,
                    digits,
                    scale,
                    signed,
                    comma,
                    &raw mut out_p,
                    &raw mut out_l
                ),
                0
            );
            let got = std::slice::from_raw_parts(out_p, usize::try_from(out_l).unwrap_or(0));
            assert_eq!(got, expected);
        }
        for _ in 0..265 {
            with_global_runtime(|rt| {
                rt.decimal_stack_mut()
                    .push_decimal(FixedDecimal::from_i64(1));
            });
            assert_eq!(
                coblang_rt_m12_format_display_dec(0, 1, 0, 0, 0, 0, &raw mut out_p, &raw mut out_l),
                0
            );
        }
    }
}

/// Exercises extension codes, `CONTENT-OF`, `CHAR*`, `DISPLAY-OF`, and `NATIONAL-OF`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Calls coblang_rt_m12_set_context.")]
fn check_m12_content_of_and_char_transcode() {
    for &(code, comma, exp) in &[
        (-2, 0, b'.'),
        (-4, 1, b','),
        (-3, 1, b'.'),
        (-5, 0, b','),
        (9999, 0, b' '),
        (i32::from(IntrinsicId::Abs.to_abi_code()), 0, b' '),
    ] {
        coblang_rt_m12_begin(code, comma);
        assert_eq!(eval_bytes_vec(0), vec![exp]);
    }

    coblang_rt_m12_begin(i32::from(IntrinsicId::ContentOf.to_abi_code()), 0);
    stage_bytes(&0_usize.to_ne_bytes(), 3);
    assert_eq!(eval_bytes_vec(1), b"");

    coblang_rt_m12_begin(i32::from(IntrinsicId::ContentOf.to_abi_code()), 0);
    stage_kw("BAD");
    assert_eq!(eval_bytes_vec(1), b"");

    let cbuf = b"hello\0world";
    let caddr = cbuf.as_ptr().expose_provenance();
    coblang_rt_m12_begin(i32::from(IntrinsicId::ContentOf.to_abi_code()), 0);
    stage_bytes(&caddr.to_ne_bytes(), 3);
    assert_eq!(eval_bytes_vec(0), b"hello");

    coblang_rt_m12_begin(i32::from(IntrinsicId::ContentOf.to_abi_code()), 0);
    stage_bytes(&caddr.to_ne_bytes(), 3);
    stage_dec("3");
    assert_eq!(eval_bytes_vec(0), b"hel");

    for bad_len in ["0", "-2"] {
        coblang_rt_m12_begin(i32::from(IntrinsicId::ContentOf.to_abi_code()), 0);
        stage_bytes(&caddr.to_ne_bytes(), 3);
        stage_dec(bad_len);
        assert_eq!(eval_bytes_vec(1), b"");
    }

    coblang_rt_m12_begin(i32::from(IntrinsicId::ContentOf.to_abi_code()), 0);
    stage_bytes(cbuf, 0);
    coblang_rt_m12_push_omitted_arg();
    assert_eq!(eval_bytes_vec(0), b"hello");

    coblang_rt_m12_begin(i32::from(IntrinsicId::ContentOf.to_abi_code()), 0);
    stage_bytes(b"abcdef", 0);
    stage_dec("4");
    assert_eq!(eval_bytes_vec(0), b"abcd");

    let ranks = [0_u8; 256];
    coblang_rt_m12_begin(i32::from(IntrinsicId::Char.to_abi_code()), 0);
    // SAFETY: `ranks` and static byte slices remain valid for the duration of the FFI call.
    unsafe {
        coblang_rt_m12_set_context(b"$".as_ptr(), 1, ranks.as_ptr(), 256, b"L".as_ptr(), 1);
    }
    stage_dec("66");
    let _ignored = eval_bytes_vec(0);

    for extra in [&ranks[..], &b"x"[..]] {
        coblang_rt_m12_begin(i32::from(IntrinsicId::Char.to_abi_code()), 0);
        stage_dec("66");
        stage_bytes(extra, 0);
        let _ignored = eval_bytes_vec(0);
    }

    coblang_rt_m12_begin(i32::from(IntrinsicId::CharNational.to_abi_code()), 0);
    stage_dec("66");
    assert_eq!(eval_bytes_vec(0), vec![0x00, b'A']);
    check_m12_display_of_and_national_of();
}

/// Exercises `DISPLAY-OF` and `NATIONAL-OF` byte intrinsics.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn check_m12_display_of_and_national_of() {
    coblang_rt_m12_begin(i32::from(IntrinsicId::DisplayOf.to_abi_code()), 0);
    stage_bytes(&[0x00, b'H', 0x00, b'I'], 1);
    assert_eq!(eval_bytes_vec(0), b"HI");

    coblang_rt_m12_begin(i32::from(IntrinsicId::DisplayOf.to_abi_code()), 0);
    stage_bytes(&[0x26, 0x03], 1);
    stage_bytes(b"!", 0);
    assert_eq!(eval_bytes_vec(0), b"!");

    coblang_rt_m12_begin(i32::from(IntrinsicId::DisplayOf.to_abi_code()), 0);
    stage_bytes(&[0x00, b'X'], 1);
    stage_bytes(b"", 0);
    assert_eq!(eval_bytes_vec(0), b"X");

    coblang_rt_m12_begin(i32::from(IntrinsicId::DisplayOf.to_abi_code()), 0);
    stage_bytes(&[0x00, b'X'], 1);
    coblang_rt_m12_push_omitted_arg();
    assert_eq!(eval_bytes_vec(0), b"X");

    coblang_rt_m12_begin(i32::from(IntrinsicId::NationalOf.to_abi_code()), 0);
    stage_bytes(b"HI", 0);
    assert_eq!(eval_bytes_vec(0), vec![0x00, b'H', 0x00, b'I']);

    coblang_rt_m12_begin(i32::from(IntrinsicId::NationalOf.to_abi_code()), 0);
    stage_bytes(b"A", 0);
    stage_bytes(b"?", 0);
    assert_eq!(eval_bytes_vec(0), vec![0x00, b'A']);

    coblang_rt_m12_begin(i32::from(IntrinsicId::NationalOf.to_abi_code()), 0);
    stage_bytes(b"A", 0);
    stage_bytes(&[0x00, b'?'], 1);
    assert_eq!(eval_bytes_vec(0), vec![0x00, b'A']);

    coblang_rt_m12_begin(i32::from(IntrinsicId::NationalOf.to_abi_code()), 0);
    stage_bytes(b"A", 0);
    coblang_rt_m12_push_omitted_arg();
    assert_eq!(eval_bytes_vec(0), vec![0x00, b'A']);
}

/// Exercises `CONCATENATE`, `REVERSE`, case conversion, `TRIM`, `SUBSTITUTE*`, and bit/hex/base conversions.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn check_m12_string_transform_and_convert_bytes() {
    coblang_rt_m12_begin(i32::from(IntrinsicId::Concatenate.to_abi_code()), 0);
    stage_bytes(b"ab", 0);
    coblang_rt_m12_push_omitted_arg();
    stage_bytes(b"cd", 0);
    assert_eq!(eval_bytes_vec(0), b"abcd");

    coblang_rt_m12_begin(i32::from(IntrinsicId::Reverse.to_abi_code()), 0);
    stage_bytes(b"abc", 0);
    assert_eq!(eval_bytes_vec(0), b"cba");

    coblang_rt_m12_begin(i32::from(IntrinsicId::Reverse.to_abi_code()), 0);
    stage_bytes(&[0x00, b'A', 0x00, b'B'], 1);
    assert_eq!(eval_bytes_vec(0), vec![0x00, b'B', 0x00, b'A']);

    coblang_rt_m12_begin(i32::from(IntrinsicId::UpperCase.to_abi_code()), 0);
    stage_bytes(b"aBc", 0);
    assert_eq!(eval_bytes_vec(0), b"ABC");

    coblang_rt_m12_begin(i32::from(IntrinsicId::LowerCase.to_abi_code()), 0);
    assert_eq!(eval_bytes_vec(0), b"");

    coblang_rt_m12_begin(i32::from(IntrinsicId::LowerCase.to_abi_code()), 0);
    stage_bytes(b"AbC", 0);
    assert_eq!(eval_bytes_vec(0), b"abc");

    for kw in ["LEADING", "TRAILING", "BOTH"] {
        coblang_rt_m12_begin(i32::from(IntrinsicId::Trim.to_abi_code()), 0);
        stage_bytes(b"**hi**", 0);
        stage_kw(kw);
        stage_bytes(b"*", 0);
        let _ignored = eval_bytes_vec(0);

        coblang_rt_m12_begin(i32::from(IntrinsicId::Trim.to_abi_code()), 0);
        stage_bytes(&[0x00, b'*', 0x00, b'A', 0x00, b'*'], 1);
        stage_kw(kw);
        stage_bytes(&[0x00, b'*'], 1);
        let _ignored = eval_bytes_vec(0);
    }
    coblang_rt_m12_begin(i32::from(IntrinsicId::Trim.to_abi_code()), 0);
    stage_bytes(&[0x00, b' ', 0x00, b'A'], 1);
    stage_bytes(b"?", 1);
    assert_eq!(eval_bytes_vec(0), vec![0x00, b'A']);

    coblang_rt_m12_begin(i32::from(IntrinsicId::Trim.to_abi_code()), 0);
    stage_bytes(b" hi ", 0);
    stage_bytes(b"", 0);
    assert_eq!(eval_bytes_vec(0), b"hi");

    coblang_rt_m12_begin(i32::from(IntrinsicId::Trim.to_abi_code()), 0);
    stage_bytes(b" hi ", 0);
    coblang_rt_m12_push_omitted_arg();
    assert_eq!(eval_bytes_vec(0), b"hi");

    coblang_rt_m12_begin(i32::from(IntrinsicId::Trim.to_abi_code()), 0);
    stage_bytes(b"hi", 0);
    stage_bytes(b"xy", 0);
    assert_eq!(eval_bytes_vec(1), b"");
    check_m12_substitute_bit_hex_and_compare();
}

/// Exercises formatted date/time, locale date/time, `USUBSTR`, `CURRENCY-SYMBOL`, `UUID4`, and `MODULE-*`/`EXCEPTION-*`.
fn check_m12_datetime_locale_and_reflection_bytes() {
    for bad_arg in ["999999999999999999999999999999", "1"] {
        coblang_rt_m12_begin(i32::from(IntrinsicId::FormattedDate.to_abi_code()), 0);
        stage_bytes(b"BAD-FMT", 0);
        stage_dec(bad_arg);
        let _ignored = eval_bytes_vec(1);
    }
    for id in [
        IntrinsicId::CurrentDate,
        IntrinsicId::WhenCompiled,
        IntrinsicId::Uuid4,
    ] {
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        let _ignored = eval_bytes_vec(0);
    }
    coblang_rt_m12_begin(
        i32::from(IntrinsicId::FormattedCurrentDate.to_abi_code()),
        0,
    );
    stage_bytes(b"YYYY-MM-DDThh:mm:ss+hh:mm", 0);
    let _ignored = eval_bytes_vec(0);

    coblang_rt_m12_begin(i32::from(IntrinsicId::FormattedDate.to_abi_code()), 0);
    stage_bytes(b"YYYY-MM-DD", 0);
    stage_dec("155600");
    let _ignored = eval_bytes_vec(0);

    for &(fmt, kw) in &[
        (&b"hh:mm:ssZ"[..], None),
        (&b"hh:mm:ss+hhmm"[..], Some("OTHER")),
        (&b"hh:mm:ss+hh:mm"[..], Some("SYSTEM-OFFSET")),
    ] {
        coblang_rt_m12_begin(i32::from(IntrinsicId::FormattedTime.to_abi_code()), 0);
        stage_bytes(fmt, 0);
        stage_dec("3600");
        if let Some(k) = kw {
            stage_kw(k);
        }
        let _ignored = eval_bytes_vec(0);
    }
    coblang_rt_m12_begin(i32::from(IntrinsicId::FormattedTime.to_abi_code()), 0);
    stage_bytes(b"hh:mm:ssZ", 0);
    stage_dec("3600");
    stage_dec("0");
    coblang_rt_m12_push_omitted_arg();
    let _ignored = eval_bytes_vec(0);

    for fmt in [
        &b"YYYY-MM-DDThh:mm:ss+hhmm"[..],
        &b"YYYY-MM-DDThh:mm:ss+hh:mm"[..],
        &b"YYYY-MM-DDThh:mm:ssZ"[..],
    ] {
        coblang_rt_m12_begin(i32::from(IntrinsicId::FormattedDatetime.to_abi_code()), 0);
        stage_bytes(fmt, 0);
        stage_dec("1");
        stage_dec("3600");
        let _ignored = eval_bytes_vec(0);
    }
    coblang_rt_m12_begin(i32::from(IntrinsicId::FormattedDatetime.to_abi_code()), 0);
    stage_bytes(b"YYYY-MM-DDThh:mm:ssZ", 0);
    stage_dec("1");
    stage_dec("3600");
    stage_dec("0");
    let _ignored = eval_bytes_vec(0);

    coblang_rt_m12_begin(i32::from(IntrinsicId::FormattedDatetime.to_abi_code()), 0);
    stage_bytes(b"YYYY-MM-DDThh:mm:ss+hh:mm", 0);
    stage_dec("1");
    stage_dec("3600");
    stage_dec("999999999999999999999");
    let _ignored = eval_bytes_vec(1);

    check_m12_locale_module_and_exception_bytes();
}

/// Exercises all numeric/integer intrinsics, `ALL` series, algebraic probes, `CONTENT-LENGTH`,
/// UDF registration/invocation, arena ring wrap, and `format_display_dec` modes in `m12_abi.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m12_abi_all_numeric_intrinsics_udf_and_display_formatting() -> coblang_common::Result<()> {
    let _guard = ABI_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_m12_state();
    reset_m13_state();
    check_m12_guards();
    check_m12_math_alg_and_series_intrinsics();
    check_m12_date_numeric_intrinsics();
    check_m12_string_and_unicode_numeric_intrinsics();
    check_m12_format_display_dec_and_ring_wrap();
    core::hint::black_box(Ok(()))
}

/// Exercises all alphanumeric/national/datetime/reflection intrinsics and reference modification in `m12_abi.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m12_abi_all_bytes_intrinsics_and_refmod_branches() -> coblang_common::Result<()> {
    let _guard = ABI_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_m12_state();
    reset_m13_state();
    check_m12_content_of_and_char_transcode();
    check_m12_string_transform_and_convert_bytes();
    check_m12_datetime_locale_and_reflection_bytes();
    check_m12_apply_refmod_branches();
    core::hint::black_box(Ok(()))
}

/// Exercises every function and branch in `coblang_rt::m13_abi` (`>>TURN`, `RAISE`, `RESUME`,
/// specificity matching, fatal unhandled checks, NIST `DB` modes `0..=5`, and recursive frames).
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m13_abi_complete_exception_debug_and_recursive_frame_coverage() -> coblang_common::Result<()> {
    let _guard = ABI_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_m13_state();
    check_m13_turn_raise_resume_and_unhandled();
    check_m13_debug_prepare_env_and_guards();
    core::hint::black_box(Ok(()))
}
