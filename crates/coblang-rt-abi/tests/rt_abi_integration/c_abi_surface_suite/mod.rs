//! Modularized integration tests for `c_abi_surface_suite`.

use coblang_common::Result;
use coblang_dynload::{ResolvedEntrySymbol, register_in_binary_module};
use coblang_rt::{
    __gg__add, __gg__call, __gg__compare, __gg__display, __gg__divide, __gg__move, __gg__multiply,
    __gg__subtract, ActiveModuleFrame, C_CALLEDBY, C_COPY, C_DELETE, C_FILEINFO, C_GETPID,
    C_JUSTIFY, C_MAKEDIR, C_NARG, C_PARAMSIZE, C_PRINTABLE, C_SLEEP, C_TOLOWER, C_TOUPPER, CBL_AND,
    CBL_CHANGE_DIR, CBL_CHECK_FILE_EXIST, CBL_CLOSE_FILE, CBL_COPY_FILE, CBL_CREATE_DIR,
    CBL_CREATE_FILE, CBL_DELETE_DIR, CBL_DELETE_FILE, CBL_EQ, CBL_FLUSH_FILE, CBL_GET_CURRENT_DIR,
    CBL_IMP, CBL_NIMP, CBL_NOR, CBL_NOT, CBL_OC_NANOSLEEP, CBL_OPEN_FILE, CBL_OR, CBL_READ_FILE,
    CBL_RENAME_FILE, CBL_TOLOWER, CBL_TOUPPER, CBL_WRITE_FILE, CBL_XOR, COB_DECIMAL_NAN,
    COB_FLAG_BINARY_SWAP, COB_FLAG_BLANK_ZERO, COB_FLAG_HAVE_SIGN, COB_FLAG_JUSTIFIED,
    COB_FLAG_REAL_BINARY, COB_FLAG_SIGN_LEADING, COB_FLAG_SIGN_SEPARATE, COB_POSIX_O_APPEND,
    COB_POSIX_O_CREAT, COB_POSIX_O_RDONLY, COB_POSIX_O_RDWR, COB_POSIX_O_TRUNC, COB_POSIX_O_WRONLY,
    COB_STORE_KEEP_ON_OVERFLOW, COB_STORE_ROUND, COB_STORE_TRUNC_ON_OVERFLOW,
    COB_TYPE_ALPHANUMERIC, COB_TYPE_ALPHANUMERIC_ALL, COB_TYPE_NUMERIC_BINARY,
    COB_TYPE_NUMERIC_DISPLAY, COB_TYPE_NUMERIC_DOUBLE, COB_TYPE_NUMERIC_FLOAT,
    COB_TYPE_NUMERIC_PACKED, CobDecimal, CobField, CobFieldAttr, CobFile, CobModule,
    CobPosixStatBuf, SYSTEM, c_abi_runtime_state, cob_accept, cob_accept_arg_number,
    cob_accept_arg_value, cob_accept_command_line, cob_accept_date, cob_accept_date_yyyymmdd,
    cob_accept_day, cob_accept_day_of_week, cob_accept_day_yyyyddd, cob_accept_environment,
    cob_accept_from_with_io, cob_accept_time, cob_add_int, cob_alloc_base, cob_call,
    cob_call_error, cob_call_error_to_writer, cob_cancel, cob_cmp, cob_cmp_int, cob_cmp_uint,
    cob_decimal_add, cob_decimal_clear, cob_decimal_cmp, cob_decimal_div, cob_decimal_get_field,
    cob_decimal_init, cob_decimal_mul, cob_decimal_pow, cob_decimal_set_field,
    cob_decimal_set_llint, cob_decimal_set_ullint, cob_decimal_sub, cob_display,
    cob_display_to_writers, cob_free, cob_func, cob_get_int, cob_init_nomain, cob_inspect_after,
    cob_inspect_all, cob_inspect_before, cob_inspect_characters, cob_inspect_converting,
    cob_inspect_finish, cob_inspect_first, cob_inspect_init, cob_inspect_leading,
    cob_inspect_start, cob_inspect_trailing, cob_module_enter, cob_module_leave, cob_move,
    cob_numeric_cmp, cob_real_get_sign, cob_real_put_sign, cob_resolve, cob_set_environment,
    cob_set_int, cob_set_location, cob_stop_run, cob_string_append, cob_string_delimited,
    cob_string_finish, cob_string_init, cob_sub_int, cob_tidy, cob_types, cob_unstring_delimited,
    cob_unstring_finish, cob_unstring_init, cob_unstring_into, cob_unstring_tallying,
    coblang_rt_call_invoke, coblang_rt_cancel_by_slice, coblang_rt_copy_cli_arg,
    coblang_rt_current_narg, coblang_rt_get_call_param, coblang_rt_pop_call_frame,
    coblang_rt_push_call_frame, coblang_rt_raw_copy, gg_display_to_writer, posix_close,
    posix_errno, posix_exit, posix_open, posix_read, posix_stat, posix_write, with_c_abi_state,
};
use coblang_rt_core::accept_env::RuntimeAcceptSource;
use coblang_rt_core::with_global_runtime;
#[cfg(unix)]
use std::ffi::c_int;
use std::ffi::{c_char, c_void};
use std::fs;
use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::MutexGuard;
use std::sync::atomic::{AtomicU64, Ordering};

/// Child test slice `c_abi_cbl_system_and_fs`.
mod c_abi_cbl_system_and_fs;
/// Child test slice `c_abi_endian_and_call_frames`.
mod c_abi_endian_and_call_frames;

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "POSIX `fork`/`waitpid` declarations for testing `cob_stop_run` and `posix_exit` child termination."
)]
unsafe extern "C" {
    /// Forks a child process so `std::process::exit(0)` flushes LLVM coverage counters cleanly.
    fn fork() -> c_int;
    /// Waits for child `pid` to exit.
    ///
    /// # Arguments
    ///
    /// * `pid` - Test `c_int` pid argument.
    /// * `status` - Test `*mut c_int` status argument.
    /// * `options` - Test `c_int` options argument.
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
}

/// Monotonic scratch directory counter.
static SCRATCH_ID: AtomicU64 = AtomicU64::new(0);

/// Serializes stateful global-runtime C-ABI tests inside this binary.
fn serial_guard() -> MutexGuard<'static, ()> {
    crate::common_locks::lock_rt_abi_process()
}

/// Creates a unique temporary directory for file/directory C-ABI tests.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
fn make_temp_dir() -> Result<PathBuf> {
    let seq = SCRATCH_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-cabi-{}-{seq}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Builds a [`CobFieldAttr`] helper value.
///
/// # Arguments
///
/// * `field_type` - Test `u8` field type argument.
/// * `digits` - Test `u8` digits argument.
/// * `scale` - Test `i16` scale argument.
/// * `flags` - Test `u8` flags argument.
const fn make_attr(field_type: u8, digits: u8, scale: i16, flags: u8) -> CobFieldAttr {
    CobFieldAttr {
        field_type,
        digits,
        scale,
        flags,
        pic_ptr: core::ptr::null(),
    }
}

/// Sample in-binary 0-arg C-ABI subprogram returning `77`.
const extern "C" fn sample_subprog() -> i32 {
    77
}

///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[cfg(windows)]
/// Isolated child worker covering `cob_stop_run(0)` and `posix_exit(0)` termination on Windows.
#[test]
#[ignore = "invoked via --ignored subprocess on Windows"]
fn cabi_windows_exit_worker() -> Result<()> {
    with_c_abi_state(|st| st.stop_run_exit_enabled = true);
    if std::env::var("CABI_EXIT_KIND").as_deref() == Ok("posix") {
        posix_exit(0);
    } else {
        cob_stop_run(0);
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `cob_types` descriptors, `CobDecimal` NaN/scale bounds, `CobFile`, and `validate_cob_field_*` branches.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cob_types_and_field_validation_branches() -> Result<()> {
    let mut dec = CobDecimal::default();
    assert!(!dec.is_nan());
    dec.set_nan();
    assert!(dec.is_nan());
    assert!(dec.to_fixed_decimal().is_err());
    dec.clear_zero();
    dec.scale = i32::from(i16::MAX) + 10;
    assert!(dec.to_fixed_decimal().is_err());

    let attr_variants = [
        make_attr(COB_TYPE_NUMERIC_DISPLAY, 0, 0, 0),
        make_attr(COB_TYPE_NUMERIC_DISPLAY, 4, 2, COB_FLAG_HAVE_SIGN),
        make_attr(
            COB_TYPE_NUMERIC_DISPLAY,
            4,
            0,
            COB_FLAG_HAVE_SIGN | COB_FLAG_SIGN_LEADING,
        ),
        make_attr(
            COB_TYPE_NUMERIC_DISPLAY,
            4,
            0,
            COB_FLAG_HAVE_SIGN | COB_FLAG_SIGN_SEPARATE,
        ),
        make_attr(
            COB_TYPE_NUMERIC_DISPLAY,
            4,
            0,
            COB_FLAG_HAVE_SIGN
                | COB_FLAG_SIGN_LEADING
                | COB_FLAG_SIGN_SEPARATE
                | COB_FLAG_BLANK_ZERO,
        ),
        make_attr(COB_TYPE_NUMERIC_BINARY, 9, 0, COB_FLAG_BINARY_SWAP),
        make_attr(COB_TYPE_NUMERIC_BINARY, 9, 0, COB_FLAG_REAL_BINARY),
        make_attr(COB_TYPE_NUMERIC_PACKED, 5, 1, COB_FLAG_HAVE_SIGN),
        make_attr(COB_TYPE_NUMERIC_FLOAT, 8, 0, 0),
        make_attr(COB_TYPE_NUMERIC_DOUBLE, 16, 0, 0),
        make_attr(COB_TYPE_ALPHANUMERIC, 0, 0, COB_FLAG_JUSTIFIED),
    ];
    for a in attr_variants {
        let _ignored = cob_types::cob_attr_to_move_desc(4, a);
    }

    let mut assign_buf = *b"input.dat";
    let mut assign_f = CobField {
        size: assign_buf.len(),
        data: assign_buf.as_mut_ptr(),
        attr: core::ptr::null(),
    };
    let file_desc = CobFile {
        select_name: core::ptr::null(),
        file_status: core::ptr::null_mut(),
        assign: &raw mut assign_f,
        record: core::ptr::null_mut(),
        variable_record: core::ptr::null_mut(),
        record_min: 1,
        record_max: 80,
        fd: -1,
        organization: 0,
        access_mode: 1,
        lock_mode: 0,
        open_mode: 0,
        flag_optional: 0,
    };
    assert_eq!(file_desc.fd, -1);

    #[expect(
        unsafe_code,
        reason = "Testing `validate_cob_field_read/write` error and empty-size paths."
    )]
    // SAFETY: Exercising null, zero-size, null-data, and valid `CobField` pointers.
    unsafe {
        assert!(cob_types::validate_cob_field_read(core::ptr::null(), "t", "f").is_err());
        assert!(cob_types::validate_cob_field_write(core::ptr::null_mut(), "t", "f").is_err());
        let mut zero_f = CobField {
            size: 0,
            data: core::ptr::null_mut(),
            attr: core::ptr::null(),
        };
        assert!(cob_types::validate_cob_field_read(&raw const zero_f, "t", "f").is_ok());
        assert!(cob_types::validate_cob_field_write(&raw mut zero_f, "t", "f").is_ok());
        let mut bad_f = CobField {
            size: 3,
            data: core::ptr::null_mut(),
            attr: core::ptr::null(),
        };
        assert!(cob_types::validate_cob_field_read(&raw const bad_f, "t", "f").is_err());
        assert!(cob_types::validate_cob_field_write(&raw mut bad_f, "t", "f").is_err());
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `cob_init_nomain`, `cob_stop_run`, `cob_module_enter`/`leave`, and `cob_set_location`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cob_lifecycle_and_module_frames_abi() -> Result<()> {
    let _g = serial_guard();
    #[expect(
        unsafe_code,
        reason = "Testing lifecycle and module-frame C-ABI entrypoints."
    )]
    // SAFETY: All test pointers and C strings are valid for the duration of each call.
    unsafe {
        let arg0 = c"host_bin";
        let arg1 = c"alpha";
        let raw_args = [arg0.as_ptr(), arg1.as_ptr()];
        cob_init_nomain(2, raw_args.as_ptr());

        with_c_abi_state(|st| st.stop_run_exit_enabled = false);
        cob_stop_run(5);
        posix_exit(3);
        with_c_abi_state(|st| st.stop_run_exit_enabled = true);

        #[cfg(unix)]
        {
            let pid1 = fork();
            if pid1 == 0 {
                cob_stop_run(0);
            } else if pid1 > 0 {
                let mut st = 0;
                let _ignored = waitpid(pid1, &raw mut st, 0);
            }
            let pid2 = fork();
            if pid2 == 0 {
                posix_exit(0);
            } else if pid2 > 0 {
                let mut st = 0;
                let _ignored = waitpid(pid2, &raw mut st, 0);
            }
        }
        #[cfg(windows)]
        if let Ok(exe) = std::env::current_exe() {
            for kind in ["stop_run", "posix"] {
                let st = std::process::Command::new(&exe)
                    .env("CABI_EXIT_KIND", kind)
                    .args([
                        "--test-threads=1",
                        "--ignored",
                        "cabi_windows_exit_worker",
                        "--nocapture",
                    ])
                    .status();
                assert!(st.is_ok_and(|s| s.success()));
            }
        }

        cob_set_location(
            core::ptr::null(),
            1,
            core::ptr::null(),
            core::ptr::null(),
            core::ptr::null(),
        );
        cob_module_enter(core::ptr::null_mut(), core::ptr::null_mut(), 0);
        cob_module_leave(core::ptr::null_mut());
        let mut null_mod: *mut CobModule = core::ptr::null_mut();
        let mut glob_ptr: *mut c_void = core::ptr::null_mut();
        cob_module_enter(&raw mut null_mod, &raw mut glob_ptr, 0);
        assert!(!glob_ptr.is_null());
        cob_module_leave(core::ptr::null_mut());

        let mut pbuf = *b"ABCD";
        let mut pfield = CobField {
            size: 4,
            data: pbuf.as_mut_ptr(),
            attr: core::ptr::null(),
        };
        let params: [*mut CobField; 2] = [&raw mut pfield, core::ptr::null_mut()];
        let mut m1 = CobModule {
            next: core::ptr::null_mut(),
            module_name: c"CALLER_MOD".as_ptr(),
            module_formatted_date: core::ptr::null(),
            module_source: c"caller.cob".as_ptr(),
            module_entry: core::ptr::null(),
            cob_procedure_params: params.as_ptr(),
            module_num_params: 2,
            ebcdic_sign: 0,
            decimal_point: b'.',
            currency_symbol: b'$',
            numeric_separator: b',',
            flag_filename_mapping: 0,
            flag_binary_truncate: 1,
            flag_pretty_display: 1,
            flag_host_sign: 0,
        };
        let mut m1_ptr: *mut CobModule = &raw mut m1;
        cob_module_enter(&raw mut m1_ptr, core::ptr::null_mut(), 2);
        cob_set_location(
            c"caller.cob".as_ptr(),
            42,
            c"MAIN-SEC".as_ptr(),
            c"P1".as_ptr(),
            c"CALL".as_ptr(),
        );
        cob_module_leave(m1_ptr);
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `cob_resolve`, `cob_call_error`, `cob_cancel`, `cob_call`, `cob_func`, and `cob_alloc_base`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cob_subprogram_and_alloc_base_abi() -> Result<()> {
    let _g = serial_guard();
    #[expect(unsafe_code, reason = "Testing subprogram and heap C-ABI entrypoints.")]
    // SAFETY: All test pointers and C strings are valid for the duration of each call.
    unsafe {
        let mut err_buf = Vec::new();
        assert_eq!(cob_call_error_to_writer(&mut err_buf), -1);
        assert!(cob_resolve(c"NO_SUCH_MOD_999".as_ptr()).is_null());
        assert_eq!(cob_call_error(), -1);

        register_in_binary_module("SAMPLE_SUB", ResolvedEntrySymbol::from_fn(sample_subprog));
        assert!(!cob_resolve(c"SAMPLE_SUB".as_ptr()).is_null());
        with_global_runtime(|rt| rt.set_return_code(12));
        assert_eq!(cob_func(c"SAMPLE_SUB".as_ptr(), 0, core::ptr::null()), 77);
        assert_eq!(with_global_runtime(|rt| rt.return_code()), 12);
        assert_eq!(cob_call(c"SAMPLE_SUB".as_ptr(), 0, core::ptr::null()), 77);
        let seven_args = [core::ptr::null_mut::<c_void>(); 7];
        assert_eq!(cob_call(c"SAMPLE_SUB".as_ptr(), 7, seven_args.as_ptr()), -1);
        assert_eq!(
            cob_call(c"NO_SUCH_MOD_999".as_ptr(), 0, core::ptr::null()),
            -1
        );
        cob_cancel(c"SAMPLE_SUB".as_ptr());

        let mut base_slot: *mut c_void = core::ptr::null_mut();
        let b1 = cob_alloc_base(0, &raw mut base_slot);
        assert_eq!(b1, base_slot);
        cob_free(b1);
        let b2 = cob_alloc_base(16, core::ptr::null_mut());
        cob_free(b2);

        let _ignored = catch_unwind(AssertUnwindSafe(|| {
            let _guard = c_abi_runtime_state().lock();
            std::panic::resume_unwind(Box::new("poison c_abi_state"));
        }));
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `cob_move`, `cob_cmp`, `cob_numeric_cmp`, `cob_cmp_int`, `cob_cmp_uint`,
/// `cob_get_int`, and `cob_set_int`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cob_move_compare_and_int_abi() -> Result<()> {
    let _g = serial_guard();
    let num_attr = make_attr(COB_TYPE_NUMERIC_DISPLAY, 4, 0, COB_FLAG_HAVE_SIGN);
    let all_attr = make_attr(COB_TYPE_ALPHANUMERIC_ALL, 0, 0, 0);
    let mut n1_b = *b"0042";
    let mut n2_b = *b"0010";
    let mut a1_b = *b"ABC ";
    let mut a2_b = *b"XYZ ";
    let mut all_b = *b"*-";
    let mut n1 = CobField {
        size: 4,
        data: n1_b.as_mut_ptr(),
        attr: &raw const num_attr,
    };
    let mut n2 = CobField {
        size: 4,
        data: n2_b.as_mut_ptr(),
        attr: &raw const num_attr,
    };
    let mut a1 = CobField {
        size: 4,
        data: a1_b.as_mut_ptr(),
        attr: core::ptr::null(),
    };
    let a2 = CobField {
        size: 4,
        data: a2_b.as_mut_ptr(),
        attr: core::ptr::null(),
    };
    let all_f = CobField {
        size: 2,
        data: all_b.as_mut_ptr(),
        attr: &raw const all_attr,
    };

    #[expect(
        unsafe_code,
        reason = "Testing `cob_move`, `cob_cmp*`, and `cob_get/set_int`."
    )]
    // SAFETY: All `CobField` structs reference stack buffers alive for this test.
    unsafe {
        cob_move(core::ptr::null(), &raw mut a1);
        cob_move(&raw const a1, core::ptr::null_mut());
        cob_move(&raw const all_f, &raw mut a1);
        assert_eq!(&a1_b, b"*-*-");
        cob_move(&raw const n1, &raw mut n2);
        assert_eq!(&n2_b, b"0042");

        assert_eq!(cob_cmp(core::ptr::null(), &raw const a1), 0);
        assert_eq!(cob_cmp(&raw const a1, core::ptr::null()), 0);
        assert_eq!(cob_cmp(&raw const a1, &raw const a2), -1);
        assert_eq!(cob_cmp(&raw const a2, &raw const a1), 1);
        assert_eq!(cob_cmp(&raw const a1, &raw const a1), 0);
        assert_eq!(cob_cmp(&raw const n1, &raw const n2), 0);

        assert_eq!(cob_numeric_cmp(core::ptr::null(), &raw const n1), 0);
        assert_eq!(cob_numeric_cmp(&raw const n1, core::ptr::null()), 0);
        assert_eq!(cob_cmp_int(core::ptr::null(), 5), 0);
        assert_eq!(cob_cmp_int(&raw const n1, 42), 0);
        assert_eq!(cob_cmp_int(&raw const n1, 50), -1);
        assert_eq!(cob_cmp_uint(core::ptr::null(), 5), 0);
        assert_eq!(cob_cmp_uint(&raw const n1, 10), 1);

        assert_eq!(cob_get_int(core::ptr::null()), 0);
        assert_eq!(cob_get_int(&raw const n1), 42);
        cob_set_int(core::ptr::null_mut(), 9);
        cob_set_int(&raw mut n1, -15);
        assert_eq!(cob_get_int(&raw const n1), -15);
        cob_set_int(&raw mut a1, 7);
        assert_eq!(cob_get_int(&raw const a1), 7);
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `cob_real_get_sign` and `cob_real_put_sign` across unsigned, separate, and overpunch modes.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cob_real_sign_extraction_and_restoration_abi() -> Result<()> {
    let _g = serial_guard();
    let num_attr = make_attr(COB_TYPE_NUMERIC_DISPLAY, 4, 0, COB_FLAG_HAVE_SIGN);
    let mut a1_b = *b"ABC ";
    let mut a1 = CobField {
        size: 4,
        data: a1_b.as_mut_ptr(),
        attr: core::ptr::null(),
    };

    #[expect(
        unsafe_code,
        reason = "Testing `cob_real_get_sign` and `cob_real_put_sign`."
    )]
    // SAFETY: All `CobField` structs reference stack buffers alive for this test.
    unsafe {
        assert_eq!(cob_real_get_sign(core::ptr::null_mut()), 0);
        cob_real_put_sign(core::ptr::null_mut(), -1);
        assert_eq!(cob_real_get_sign(&raw mut a1), 0);
        cob_real_put_sign(&raw mut a1, -1);

        let sep_lead = make_attr(
            COB_TYPE_NUMERIC_DISPLAY,
            3,
            0,
            COB_FLAG_HAVE_SIGN | COB_FLAG_SIGN_SEPARATE | COB_FLAG_SIGN_LEADING,
        );
        let mut sl_b = *b"-123";
        let mut sl_f = CobField {
            size: 4,
            data: sl_b.as_mut_ptr(),
            attr: &raw const sep_lead,
        };
        assert_eq!(cob_real_get_sign(&raw mut sl_f), -1);
        cob_real_put_sign(&raw mut sl_f, 1);
        assert_eq!(sl_b.first(), Some(&b'+'));
        assert_eq!(cob_real_get_sign(&raw mut sl_f), 1);
        cob_real_put_sign(&raw mut sl_f, -1);
        assert_eq!(sl_b.first(), Some(&b'-'));

        let emb_lead = make_attr(
            COB_TYPE_NUMERIC_DISPLAY,
            3,
            0,
            COB_FLAG_HAVE_SIGN | COB_FLAG_SIGN_LEADING,
        );
        let mut empty_f = CobField {
            size: 0,
            data: core::ptr::null_mut(),
            attr: &raw const emb_lead,
        };
        assert_eq!(cob_real_get_sign(&raw mut empty_f), 0);
        cob_real_put_sign(&raw mut empty_f, -1);

        for (init_ch, expected_sign) in [
            (b'p', -1),
            (b'}', -1),
            (b'K', -1),
            (b'{', 1),
            (b'B', 1),
            (b'5', 1),
        ] {
            let mut ob = [b'1', b'2', init_ch];
            let mut of = CobField {
                size: 3,
                data: ob.as_mut_ptr(),
                attr: &raw const num_attr,
            };
            assert_eq!(cob_real_get_sign(&raw mut of), expected_sign);
        }
        let mut eb = *b"123";
        let mut ef = CobField {
            size: 3,
            data: eb.as_mut_ptr(),
            attr: &raw const emb_lead,
        };
        cob_real_put_sign(&raw mut ef, -1);
        assert_eq!(eb.first(), Some(&b'q'));
        cob_real_put_sign(&raw mut ef, 1);
        assert_eq!(eb.first(), Some(&b'1'));
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `cob_decimal_*`, `cob_add_int`, and `cob_sub_int` across valid, rounded, overflow, and NaN cases.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cob_decimal_engine_and_overflow_branches() -> Result<()> {
    let _g = serial_guard();
    let d2_attr = make_attr(COB_TYPE_NUMERIC_DISPLAY, 2, 0, COB_FLAG_HAVE_SIGN);
    let mut small_b = *b"12";
    let mut small_f = CobField {
        size: 2,
        data: small_b.as_mut_ptr(),
        attr: &raw const d2_attr,
    };
    let mut alnum_b = *b"    ";
    let mut alnum_f = CobField {
        size: 4,
        data: alnum_b.as_mut_ptr(),
        attr: core::ptr::null(),
    };
    let mut bad_txt = *b"NOT#";
    let bad_f = CobField {
        size: 4,
        data: bad_txt.as_mut_ptr(),
        attr: core::ptr::null(),
    };

    let mut d1 = CobDecimal::default();
    let mut d2 = CobDecimal::default();
    #[expect(
        unsafe_code,
        reason = "Testing `cob_decimal_*` C-ABI engine and null/NaN guards."
    )]
    // SAFETY: Stack `CobDecimal` and `CobField` instances remain valid throughout.
    unsafe {
        cob_decimal_init(core::ptr::null_mut());
        cob_decimal_clear(&raw mut d1);
        cob_decimal_set_llint(core::ptr::null_mut(), 10);
        cob_decimal_set_ullint(core::ptr::null_mut(), 10);
        cob_decimal_set_ullint(&raw mut d1, 0);
        cob_decimal_set_ullint(&raw mut d1, 25);
        cob_decimal_set_llint(&raw mut d2, -5);

        cob_decimal_add(core::ptr::null_mut(), &raw const d2);
        cob_decimal_add(&raw mut d1, &raw const d2);
        assert_eq!(cob_decimal_cmp(&raw const d1, &raw const d2), 1);
        assert_eq!(cob_decimal_cmp(core::ptr::null(), &raw const d2), 0);

        cob_decimal_sub(&raw mut d1, &raw const d2);
        cob_decimal_mul(&raw mut d1, &raw const d2);
        cob_decimal_div(&raw mut d1, &raw const d2);
        cob_decimal_set_llint(&raw mut d2, 2);
        cob_decimal_pow(&raw mut d1, &raw const d2);

        assert_eq!(
            cob_decimal_get_field(core::ptr::null(), &raw mut small_f, 0),
            1
        );
        assert_eq!(
            cob_decimal_get_field(&raw const d1, core::ptr::null_mut(), 0),
            1
        );
        assert_eq!(cob_decimal_get_field(&raw const d1, &raw mut alnum_f, 0), 0);

        // Overflow keep vs modulo-truncate vs explicit trunc flag + rounding.
        cob_decimal_set_llint(&raw mut d1, 199);
        assert_eq!(
            cob_decimal_get_field(&raw const d1, &raw mut small_f, COB_STORE_KEEP_ON_OVERFLOW),
            1
        );
        assert_eq!(&small_b, b"12");
        assert_eq!(
            cob_decimal_get_field(&raw const d1, &raw mut small_f, COB_STORE_ROUND),
            1
        );
        assert_eq!(
            cob_decimal_get_field(&raw const d1, &raw mut small_f, COB_STORE_TRUNC_ON_OVERFLOW),
            0
        );

        // NaN propagation on invalid field and division by zero.
        cob_decimal_set_field(core::ptr::null_mut(), &raw const small_f);
        cob_decimal_set_field(&raw mut d1, &raw const bad_f);
        assert_eq!(d1.scale, COB_DECIMAL_NAN);
        assert_eq!(cob_decimal_get_field(&raw const d1, &raw mut small_f, 0), 1);
        assert_eq!(cob_decimal_cmp(&raw const d1, &raw const d2), 0);
        cob_decimal_add(&raw mut d1, &raw const d2);
        cob_decimal_set_llint(&raw mut d1, 10);
        cob_decimal_set_llint(&raw mut d2, 0);
        cob_decimal_div(&raw mut d1, &raw const d2);
        assert!(d1.is_nan());

        cob_set_int(&raw mut small_f, 10);
        assert_eq!(cob_add_int(&raw mut small_f, 5, 0), 0);
        assert_eq!(cob_sub_int(&raw mut small_f, 3, 0), 0);
        assert_eq!(cob_get_int(&raw const small_f), 12);
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `cob_display`, `cob_accept*`, and `cob_set_environment`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cob_display_accept_and_environment_abi() -> Result<()> {
    let _g = serial_guard();
    let mut buf = *b"HELLO   ";
    let mut f = CobField {
        size: buf.len(),
        data: buf.as_mut_ptr(),
        attr: core::ptr::null(),
    };
    let ptrs = [&raw const f, core::ptr::null()];
    let mut out_v = Vec::new();
    let mut err_v = Vec::new();

    #[expect(
        unsafe_code,
        reason = "Testing `cob_display`, `cob_accept*`, and `cob_set_environment`."
    )]
    // SAFETY: All `CobField` and C string arguments are valid stack values.
    unsafe {
        let a0 = c"prog";
        let a1 = c"arg_one";
        let argv = [a0.as_ptr(), a1.as_ptr()];
        cob_init_nomain(2, argv.as_ptr());

        cob_display_to_writers(0, 1, &ptrs, &mut out_v, &mut err_v);
        cob_display_to_writers(1, 0, &ptrs, &mut out_v, &mut err_v);
        assert_eq!(out_v, b"HELLO   \n");
        assert_eq!(err_v, b"HELLO   ");
        cob_display(0, 0, 0, core::ptr::null());
        cob_display(0, 0, 1, ptrs.as_ptr());

        cob_accept_from_with_io(
            RuntimeAcceptSource::ConsoleLine,
            core::ptr::null_mut(),
            &mut Cursor::new(b"LINE\n"),
            &mut err_v,
        );
        cob_accept_from_with_io(
            RuntimeAcceptSource::ConsoleLine,
            &raw mut f,
            &mut Cursor::new(b"WORLD\n"),
            &mut err_v,
        );
        assert_eq!(&buf, b"WORLD   ");

        cob_accept_date(&raw mut f);
        cob_accept_date_yyyymmdd(&raw mut f);
        cob_accept_day(&raw mut f);
        cob_accept_day_yyyyddd(&raw mut f);
        cob_accept_day_of_week(&raw mut f);
        cob_accept_time(&raw mut f);
        cob_accept_arg_number(&raw mut f);
        cob_accept_arg_value(&raw mut f);
        cob_accept_command_line(&raw mut f);
        cob_accept(core::ptr::null_mut());

        let mut key_bytes = *b"COB_TEST_ENV_KEY";
        let mut val_bytes = *b"VAL42   ";
        let env_k = CobField {
            size: key_bytes.len(),
            data: key_bytes.as_mut_ptr(),
            attr: core::ptr::null(),
        };
        let env_v = CobField {
            size: val_bytes.len(),
            data: val_bytes.as_mut_ptr(),
            attr: core::ptr::null(),
        };
        cob_set_environment(core::ptr::null(), &raw const env_v);
        cob_set_environment(&raw const env_k, core::ptr::null());
        cob_set_environment(&raw const env_k, &raw const env_v);

        cob_accept_environment(core::ptr::null_mut());
        let mut query_b = *b"COB_TEST_ENV_KEY";
        let mut query_f = CobField {
            size: query_b.len(),
            data: query_b.as_mut_ptr(),
            attr: core::ptr::null(),
        };
        cob_accept_environment(&raw mut query_f);
        assert!(query_b.starts_with(b"VAL42"));
        let mut blank_b = *b"        ";
        let mut blank_f = CobField {
            size: blank_b.len(),
            data: blank_b.as_mut_ptr(),
            attr: core::ptr::null(),
        };
        cob_accept_environment(&raw mut blank_f);
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `cob_string_*` staging, pointer updates, and overflow paths.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cob_string_abi_branches() -> Result<()> {
    let _g = serial_guard();
    let num_attr = make_attr(COB_TYPE_NUMERIC_DISPLAY, 2, 0, 0);
    let mut dst_b = *b"        ";
    let mut ptr_b = *b"01";
    let mut s1_b = *b"AB,CD";
    let mut dlm_b = *b",";
    let mut dst_f = CobField {
        size: 8,
        data: dst_b.as_mut_ptr(),
        attr: core::ptr::null(),
    };
    let mut ptr_f = CobField {
        size: 2,
        data: ptr_b.as_mut_ptr(),
        attr: &raw const num_attr,
    };
    let s1_f = CobField {
        size: 5,
        data: s1_b.as_mut_ptr(),
        attr: core::ptr::null(),
    };
    let dlm_f = CobField {
        size: 1,
        data: dlm_b.as_mut_ptr(),
        attr: core::ptr::null(),
    };

    #[expect(unsafe_code, reason = "Testing `cob_string_*` C-ABI sequences.")]
    // SAFETY: All `CobField` pointers remain valid throughout each `init..finish` sequence.
    unsafe {
        cob_string_finish();
        cob_string_init(&raw mut dst_f, &raw mut ptr_f);
        cob_string_delimited(&raw const dlm_f);
        cob_string_append(core::ptr::null());
        cob_string_append(&raw const s1_f);
        cob_string_delimited(core::ptr::null());
        cob_string_append(&raw const s1_f);
        cob_string_finish();
        assert!(dst_b.starts_with(b"ABAB,CD"));

        cob_set_int(&raw mut ptr_f, 99);
        cob_string_init(&raw mut dst_f, &raw mut ptr_f);
        cob_string_append(&raw const s1_f);
        cob_string_finish();
        cob_string_init(&raw mut dst_f, core::ptr::null_mut());
        cob_string_finish();
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `cob_unstring_*` staging, pointer/tally updates, normal completion, and overflow paths.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cob_unstring_abi_branches() -> Result<()> {
    let _g = serial_guard();
    let num_attr = make_attr(COB_TYPE_NUMERIC_DISPLAY, 2, 0, 0);
    let mut ptr_b = *b"01";
    let mut dlm_b = *b",";
    let mut ptr_f = CobField {
        size: 2,
        data: ptr_b.as_mut_ptr(),
        attr: &raw const num_attr,
    };
    let dlm_f = CobField {
        size: 1,
        data: dlm_b.as_mut_ptr(),
        attr: core::ptr::null(),
    };

    #[expect(unsafe_code, reason = "Testing `cob_unstring_*` C-ABI sequences.")]
    // SAFETY: All `CobField` pointers remain valid throughout each `init..finish` sequence.
    unsafe {
        cob_unstring_finish();
        let mut u_src_b = *b"ONE,,TWO;THREE";
        let u_src = CobField {
            size: u_src_b.len(),
            data: u_src_b.as_mut_ptr(),
            attr: core::ptr::null(),
        };
        let mut semi_b = *b";";
        let semi_f = CobField {
            size: 1,
            data: semi_b.as_mut_ptr(),
            attr: core::ptr::null(),
        };
        let mut o1_b = *b"    ";
        let mut o2_b = *b"    ";
        let mut d_out_b = *b" ";
        let mut c_out_b = *b"00";
        let mut tally_b = *b"00";
        let mut o1 = CobField {
            size: 4,
            data: o1_b.as_mut_ptr(),
            attr: core::ptr::null(),
        };
        let mut o2 = CobField {
            size: 4,
            data: o2_b.as_mut_ptr(),
            attr: core::ptr::null(),
        };
        let mut d_out = CobField {
            size: 1,
            data: d_out_b.as_mut_ptr(),
            attr: core::ptr::null(),
        };
        let mut c_out = CobField {
            size: 2,
            data: c_out_b.as_mut_ptr(),
            attr: &raw const num_attr,
        };
        let mut tally = CobField {
            size: 2,
            data: tally_b.as_mut_ptr(),
            attr: &raw const num_attr,
        };

        cob_set_int(&raw mut ptr_f, 1);
        cob_unstring_init(&raw const u_src, &raw mut ptr_f, 2);
        cob_unstring_delimited(core::ptr::null(), 0);
        cob_unstring_delimited(&raw const dlm_f, 1);
        cob_unstring_delimited(&raw const semi_f, 0);
        cob_unstring_into(
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        cob_unstring_into(&raw mut o1, &raw mut d_out, &raw mut c_out);
        cob_unstring_into(&raw mut o2, core::ptr::null_mut(), core::ptr::null_mut());
        cob_unstring_tallying(&raw mut tally);
        cob_unstring_finish();
        assert_eq!(&o1_b, b"ONE ");
        assert_eq!(&o2_b, b"TWO ");
        assert_eq!(cob_get_int(&raw const tally), 2);

        let mut exact_src_b = *b"OK";
        let exact_src = CobField {
            size: 2,
            data: exact_src_b.as_mut_ptr(),
            attr: core::ptr::null(),
        };
        cob_unstring_init(&raw const exact_src, core::ptr::null_mut(), 0);
        cob_unstring_into(&raw mut o1, core::ptr::null_mut(), core::ptr::null_mut());
        cob_unstring_finish();
        assert_eq!(&o1_b, b"OK  ");
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `cob_inspect_*` across `TALLYING`, `REPLACING`, and `CONVERTING` modes with `BEFORE`/`AFTER`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cob_inspect_tally_replace_and_convert_abi() -> Result<()> {
    let _g = serial_guard();
    let num_attr = make_attr(COB_TYPE_NUMERIC_DISPLAY, 2, 0, 0);
    let mut target_b = *b"AABBAACC";
    let mut cnt_b = *b"00";
    let mut alpha_pat_b = *b"A";
    let mut omega_pat_b = *b"C";
    let mut by_x_b = *b"X";
    let mut target_f = CobField {
        size: 8,
        data: target_b.as_mut_ptr(),
        attr: core::ptr::null(),
    };
    let mut cnt_f = CobField {
        size: 2,
        data: cnt_b.as_mut_ptr(),
        attr: &raw const num_attr,
    };
    let mut pat_a = CobField {
        size: 1,
        data: alpha_pat_b.as_mut_ptr(),
        attr: core::ptr::null(),
    };
    let pat_c = CobField {
        size: 1,
        data: omega_pat_b.as_mut_ptr(),
        attr: core::ptr::null(),
    };
    let mut by_x = CobField {
        size: 1,
        data: by_x_b.as_mut_ptr(),
        attr: core::ptr::null(),
    };

    #[expect(unsafe_code, reason = "Testing `cob_inspect_*` C-ABI sequences.")]
    // SAFETY: All `CobField` descriptors point to stack buffers alive for this test.
    unsafe {
        cob_inspect_finish();
        // TALLYING mode
        cob_inspect_init(&raw mut target_f, 0);
        cob_inspect_start();
        cob_inspect_before(&raw const pat_c);
        cob_inspect_after(&raw const pat_a);
        cob_inspect_characters(core::ptr::null_mut());
        cob_inspect_characters(&raw mut cnt_f);
        cob_inspect_all(core::ptr::null_mut(), &raw const pat_a);
        cob_inspect_all(&raw mut cnt_f, &raw const pat_a);
        cob_inspect_leading(&raw mut cnt_f, &raw const pat_a);
        cob_inspect_first(&raw mut cnt_f, &raw const pat_a);
        cob_inspect_trailing(&raw mut cnt_f, &raw const pat_c);
        cob_inspect_finish();
        assert!(cob_get_int(&raw const cnt_f) > 0);

        // REPLACING + CONVERTING mode
        cob_inspect_init(&raw mut target_f, 1);
        cob_inspect_start();
        cob_inspect_first(&raw mut by_x, &raw const pat_a);
        cob_inspect_all(&raw mut by_x, &raw const pat_c);
        cob_inspect_leading(&raw mut by_x, &raw const pat_a);
        cob_inspect_trailing(&raw mut by_x, &raw const pat_a);
        cob_inspect_converting(core::ptr::null(), &raw const by_x);
        cob_inspect_converting(&raw mut pat_a, &raw const by_x);
        cob_inspect_characters(&raw mut by_x);
        cob_inspect_finish();
        assert_eq!(&target_b, b"XXXXXXXX");
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `SYSTEM`, `CBL_AND`/`OR`/`XOR`/`EQ`/`IMP`/`NIMP`/`NOT`, `CBL_TOUPPER`/`TOLOWER`,
/// `C_TOUPPER`/`TOLOWER`, and `C_JUSTIFY`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cbl_bitwise_case_justify_and_system_abi() -> Result<()> {
    let _g = serial_guard();
    #[expect(
        unsafe_code,
        reason = "Testing `SYSTEM`, bitwise, case, and justify C-ABI routines."
    )]
    // SAFETY: All test slices and C strings are valid stack buffers.
    unsafe {
        assert_eq!(SYSTEM(core::ptr::null()), -1);
        assert_eq!(SYSTEM(c"   ".as_ptr().cast::<u8>()), -1);
        assert_eq!(SYSTEM(c"exit 0".as_ptr().cast::<u8>()), 0);
        let cmd_argv: [*mut c_void; 1] = [c"exit 0".as_ptr().cast_mut().cast::<c_void>()];
        assert_eq!(cob_call(c"SYSTEM".as_ptr(), 1, cmd_argv.as_ptr()), 0);
        {
            use coblang_rt::cob_builtins_abi::{SystemExecMode, prepare_native_system_command};
            use coblang_rt_core::accept_env::EnvDisplayTarget;

            assert_eq!(
                prepare_native_system_command("./prog  PARENT &", true, &|p| {
                    p == std::path::Path::new(".\\prog.exe")
                }),
                (
                    String::from(".\\prog.exe  PARENT"),
                    SystemExecMode::Background
                )
            );
            assert_eq!(
                prepare_native_system_command("exit 0 && exit 0", false, &|_| false),
                (String::from("exit 0 && exit 0"), SystemExecMode::Foreground)
            );
            assert_eq!(
                prepare_native_system_command("echo trailing &&", false, &|_| false),
                (String::from("echo trailing &&"), SystemExecMode::Foreground)
            );
            with_global_runtime(|rt| {
                rt.display_staging_mut().push_raw(b"COBLANG_SYS_BG_VAR");
                rt.flush_display_to_env_target(EnvDisplayTarget::EnvironmentName);
                rt.display_staging_mut().push_raw(b"1");
                rt.flush_display_to_env_target(EnvDisplayTarget::EnvironmentValue);
            });
            assert_eq!(SYSTEM(c"exit 0 &".as_ptr().cast::<u8>()), 0);
            cob_tidy();

            with_global_runtime(|rt| {
                rt.display_staging_mut().push_raw(b"BAD\0ENV");
                rt.flush_display_to_env_target(EnvDisplayTarget::EnvironmentName);
                rt.display_staging_mut().push_raw(b"1");
                rt.flush_display_to_env_target(EnvDisplayTarget::EnvironmentValue);
            });
            assert_eq!(SYSTEM(c"exit 0 &".as_ptr().cast::<u8>()), 1);
            cob_tidy();
        }

        let src = [0x0F_u8, 0xAA_u8];
        let mut dst = [0xF0_u8, 0x55_u8];
        assert_eq!(CBL_AND(src.as_ptr(), dst.as_mut_ptr(), 0), 0);
        assert_eq!(CBL_AND(core::ptr::null(), dst.as_mut_ptr(), 2), -1);
        assert_eq!(CBL_AND(src.as_ptr(), dst.as_mut_ptr(), 2), 0);
        assert_eq!(CBL_OR(src.as_ptr(), dst.as_mut_ptr(), 2), 0);
        assert_eq!(CBL_XOR(src.as_ptr(), dst.as_mut_ptr(), 2), 0);
        assert_eq!(CBL_EQ(src.as_ptr(), dst.as_mut_ptr(), 2), 0);
        assert_eq!(CBL_IMP(src.as_ptr(), dst.as_mut_ptr(), 2), 0);
        assert_eq!(CBL_NIMP(src.as_ptr(), dst.as_mut_ptr(), 2), 0);
        assert_eq!(CBL_NOT(dst.as_mut_ptr(), 0), 0);
        assert_eq!(CBL_NOT(core::ptr::null_mut(), 2), -1);
        assert_eq!(CBL_NOT(dst.as_mut_ptr(), 2), 0);

        let mut text = *b"AbCd";
        assert_eq!(CBL_TOUPPER(text.as_mut_ptr(), 0), 0);
        assert_eq!(CBL_TOUPPER(core::ptr::null_mut(), 2), -1);
        assert_eq!(C_TOUPPER(text.as_mut_ptr(), 4), 0);
        assert_eq!(&text, b"ABCD");
        assert_eq!(CBL_TOLOWER(text.as_mut_ptr(), 0), 0);
        assert_eq!(CBL_TOLOWER(core::ptr::null_mut(), 2), -1);
        assert_eq!(C_TOLOWER(text.as_mut_ptr(), 4), 0);
        assert_eq!(&text, b"abcd");

        assert_eq!(C_JUSTIFY(core::ptr::null_mut(), core::ptr::null()), -1);
        let mut empty_c = [0_u8];
        assert_eq!(C_JUSTIFY(empty_c.as_mut_ptr(), core::ptr::null()), 0);
        let mut spaces_c = *b"    \0";
        assert_eq!(C_JUSTIFY(spaces_c.as_mut_ptr(), core::ptr::null()), 0);
        let mut jbuf = *b" HI \0";
        assert_eq!(C_JUSTIFY(jbuf.as_mut_ptr(), core::ptr::null()), 0);
        assert!(jbuf.starts_with(b"  HI"));
        let mode_l = b'L';
        let mode_c = b'C';
        assert_eq!(C_JUSTIFY(jbuf.as_mut_ptr(), &raw const mode_l), 0);
        assert!(jbuf.starts_with(b"HI  "));
        assert_eq!(C_JUSTIFY(jbuf.as_mut_ptr(), &raw const mode_c), 0);
        assert!(jbuf.starts_with(b" HI "));

        with_c_abi_state(|st| {
            st.module_stack.push(ActiveModuleFrame {
                param_sizes: vec![4],
                ..ActiveModuleFrame::default()
            });
        });
        let mut fbuf = *b"XY  ";
        assert_eq!(C_JUSTIFY(fbuf.as_mut_ptr(), core::ptr::null()), 0);
        assert_eq!(&fbuf, b"  XY");
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Verifies [`coblang_rt::AbiReadSlice`] and [`coblang_rt::AbiWriteSlice`] boundary validation across empty, non-null, and null pointers.
///
/// # Errors
///
/// Returns `CoblangError` if valid slice construction unexpectedly fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn abi_read_and_write_slice_guards_validate_null_and_empty_boundaries() -> Result<()> {
    use coblang_common::CoblangError;
    use coblang_rt::{AbiReadSlice, AbiWriteSlice};

    #[expect(
        unsafe_code,
        reason = "Exercises `AbiReadSlice::from_raw` and `AbiWriteSlice::from_raw` across valid and null pointers."
    )]
    // SAFETY: Non-zero lengths use live stack array pointers; null pointers test `len == 0` and error rejection.
    unsafe {
        let empty_read = AbiReadSlice::from_raw(core::ptr::null(), 0, "test_sym", "src")?;
        assert_eq!(empty_read.as_slice(), b"");

        let sample = *b"COBOL";
        let valid_read = AbiReadSlice::from_raw(sample.as_ptr(), sample.len(), "test_sym", "src")?;
        assert_eq!(valid_read.as_slice(), b"COBOL");

        let null_read_err = AbiReadSlice::from_raw(core::ptr::null(), 3, "test_sym", "src");
        assert!(matches!(
            null_read_err,
            Err(CoblangError::AbiNullOrInvalidPointer {
                symbol: "test_sym",
                param_name: "src",
            })
        ));

        let empty_write = AbiWriteSlice::from_raw(core::ptr::null_mut(), 0, "test_sym", "dst")?;
        assert_eq!(empty_write.into_mut_slice(), b"");

        let mut out = [0_u8; 4];
        let valid_write = AbiWriteSlice::from_raw(out.as_mut_ptr(), out.len(), "test_sym", "dst")?;
        valid_write.into_mut_slice().copy_from_slice(b"1989");
        assert_eq!(&out, b"1989");

        let null_write_err = AbiWriteSlice::from_raw(core::ptr::null_mut(), 4, "test_sym", "dst");
        assert!(matches!(
            null_write_err,
            Err(CoblangError::AbiNullOrInvalidPointer {
                symbol: "test_sym",
                param_name: "dst",
            })
        ));
    }
    Ok(())
}
