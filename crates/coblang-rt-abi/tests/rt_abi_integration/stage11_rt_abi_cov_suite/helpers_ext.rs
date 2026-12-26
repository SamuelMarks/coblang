//! Shared test helper functions `helpers_ext` for `stage11_rt_abi_cov_suite`.

use super::*;

/// Exercises `field_abi` safe slice wrappers, `EcSizeTruncation`/`EcSizeOverflow` store/div-rem paths,
/// `map_size_error_to_exception_code`, and `finalize_bound_disposition`.
///
/// # Errors
///
/// Returns an error if `DigitCount` construction fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_field_abi_decimal_and_size_errors() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::SizeErrorStatus;
    use coblang_hir::{BlankZeroSpec, NumericSignSpec};
    use coblang_rt::field_abi::{
        dec_div_rem_slice, dec_push_ascii_slice, dec_store_slice, finalize_bound_disposition,
        map_size_error_to_exception_code,
    };
    use coblang_rt::m13_abi::coblang_rt_m13_set_turn;
    use coblang_rt_core::exceptions::ExceptionCode;
    use coblang_rt_core::field_ops::BoundCheckDisposition;

    assert_eq!(
        map_size_error_to_exception_code(SizeErrorStatus::Exact),
        None
    );
    assert_eq!(
        map_size_error_to_exception_code(SizeErrorStatus::Overflowed),
        Some(ExceptionCode::EcSizeOverflow)
    );
    assert_eq!(
        map_size_error_to_exception_code(SizeErrorStatus::DivisionByZero),
        Some(ExceptionCode::EcSizeZeroDivide)
    );
    assert_eq!(
        map_size_error_to_exception_code(SizeErrorStatus::InvalidExponent),
        Some(ExceptionCode::EcSizeExponentiation)
    );
    assert_eq!(
        finalize_bound_disposition(BoundCheckDisposition::RecordedNonFatal(
            "EC-UNKNOWN-CUSTOM-BOUND"
        )),
        0
    );

    let zd2_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(2)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let mut dst2 = [b'0'; 2];
    let mut rem2 = [b'0'; 2];

    // `RoundingMode::Prohibited` (`4`) with `EcAll` disabled (`EcSizeTruncation` false) vs enabled (`EcSizeTruncation` true):
    let proh =
        coblang_rt_core::field_ops::rounding_to_abi_code(coblang_decimal::RoundingMode::Prohibited);
    assert_eq!(coblang_rt_m13_set_turn(0, 0), 0);
    coblang_rt::coblang_rt_dec_begin();
    assert_eq!(dec_push_ascii_slice(b"12.3"), 0);
    assert_eq!(dec_store_slice(&mut dst2, &zd2_spec, (proh, 0, 0)), 1);

    assert_eq!(
        coblang_rt_m13_set_turn(i32::from(ExceptionCode::EcSizeTruncation.to_abi_id()), 1),
        0
    );
    coblang_rt::coblang_rt_dec_begin();
    assert_eq!(dec_push_ascii_slice(b"12.3"), 0);
    assert_eq!(dec_store_slice(&mut dst2, &zd2_spec, (proh, 0, 0)), 1);

    // `dec_div_rem_slice` with `flag_overflow == 0` when `EcSizeOverflow` is disabled vs enabled:
    assert_eq!(coblang_rt_m13_set_turn(0, 0), 0);
    coblang_rt::coblang_rt_dec_begin();
    assert_eq!(dec_push_ascii_slice(b"25"), 0);
    assert_eq!(dec_push_ascii_slice(b"7"), 0);
    assert_eq!(
        dec_div_rem_slice((&mut dst2, &zd2_spec, 0), (&mut rem2, &zd2_spec), 0),
        0
    );

    assert_eq!(
        coblang_rt_m13_set_turn(i32::from(ExceptionCode::EcSizeOverflow.to_abi_id()), 1),
        0
    );
    coblang_rt::coblang_rt_dec_begin();
    assert_eq!(dec_push_ascii_slice(b"25"), 0);
    assert_eq!(dec_push_ascii_slice(b"7"), 0);
    assert_eq!(
        dec_div_rem_slice((&mut dst2, &zd2_spec, 0), (&mut rem2, &zd2_spec), 0),
        0
    );
    assert_eq!(coblang_rt_m13_set_turn(0, 0), 0);
    Ok(())
}

/// Exercises `check_odo_slice`, `check_sub_slice`, and `check_refmod_slice` across dynamic `>>TURN` modes.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_field_abi_dynamic_bounds() {
    use coblang_rt::field_abi::{check_odo_slice, check_refmod_slice, check_sub_slice};
    use coblang_rt::m13_abi::coblang_rt_m13_set_turn;

    let loc = b"t.cob:10\tITEM";
    // `EcAll` disabled (`!dyn_en` early return on `is_fatal < 0`, plus `has_len == 2` on `is_fatal == 0`):
    assert_eq!(coblang_rt_m13_set_turn(0, 0), 0);
    assert_eq!(check_odo_slice(0, (1, 5), -1, loc), 0);
    assert_eq!(check_sub_slice(0, 5, -1, loc), 0);
    assert_eq!(check_refmod_slice(4, (0, 0, 0), -1, loc), 0);
    assert_eq!(check_refmod_slice(4, (1, 2, 0), 0, loc), 0);

    // `EcAll` enabled (`is_fatal == -1` non-fatal return `2` vs `0`, and `is_fatal == -2` fallthrough):
    assert_eq!(coblang_rt_m13_set_turn(0, 1), 0);
    assert_eq!(check_odo_slice(3, (1, 5), -1, loc), 0);
    assert_eq!(check_odo_slice(0, (1, 5), -1, loc), 2);
    assert_eq!(check_odo_slice(6, (1, 5), -1, loc), 2);
    assert_eq!(check_odo_slice(3, (1, 5), -2, loc), 0);

    assert_eq!(check_sub_slice(2, 5, -1, loc), 0);
    assert_eq!(check_sub_slice(0, 5, -1, loc), 2);
    assert_eq!(check_sub_slice(6, 5, -1, loc), 2);
    assert_eq!(check_sub_slice(2, 5, -2, loc), 0);

    assert_eq!(check_refmod_slice(4, (1, 0, 0), -1, loc), 0);
    assert_eq!(check_refmod_slice(4, (0, 0, 0), -1, loc), 2);
    assert_eq!(check_refmod_slice(4, (5, 0, 0), -1, loc), 2);
    assert_eq!(check_refmod_slice(4, (1, 1, 0), -1, loc), 2);
    assert_eq!(check_refmod_slice(4, (1, 2, 0), -1, loc), 0);
    assert_eq!(check_refmod_slice(4, (1, 2, -1), -1, loc), 2);
    assert_eq!(check_refmod_slice(4, (3, 1, 3), -1, loc), 2);
    assert_eq!(check_refmod_slice(4, (2, 1, 2), -1, loc), 0);
    assert_eq!(check_refmod_slice(4, (1, 1, 2), -2, loc), 0);
    assert_eq!(coblang_rt_m13_set_turn(0, 0), 0);
}

/// Temporarily redirects `STDIN_FILENO` (`0`) to a pipe containing `payload` across `f`.
///
/// # Arguments
///
/// * `payload` - Bytes written to the pipe before closing its write end.
/// * `f` - Closure executed while `fd 0` reads from the pipe.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[cfg_attr(
    unix,
    expect(
        unsafe_code,
        reason = "Uses POSIX `pipe`/`dup`/`dup2`/`write`/`close` under `S11_LOCK` so `accept_field_slice(0, ...)` never blocks on open `stdin`."
    )
)]
pub(super) fn with_piped_stdin<R>(payload: &[u8], f: impl FnOnce() -> R) -> R {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            /// Creates an anonymous POSIX pipe `[read_fd, write_fd]`.
            ///
            /// # Arguments
            ///
            /// * `fds` - Test `*mut i32` fds argument.
            fn pipe(fds: *mut i32) -> i32;
            /// Duplicates file descriptor `oldfd`.
            ///
            /// # Arguments
            ///
            /// * `oldfd` - Test `i32` oldfd argument.
            fn dup(oldfd: i32) -> i32;
            /// Duplicates `oldfd` onto `newfd`.
            ///
            /// # Arguments
            ///
            /// * `oldfd` - Test `i32` oldfd argument.
            /// * `newfd` - Test `i32` newfd argument.
            fn dup2(oldfd: i32, newfd: i32) -> i32;
            /// Writes `count` bytes from `buf` to `fd`.
            ///
            /// # Arguments
            ///
            /// * `fd` - Test `i32` fd argument.
            /// * `buf` - Test `*const c_void` buf argument.
            /// * `count` - Test `usize` count argument.
            fn write(fd: i32, buf: *const c_void, count: usize) -> isize;
            /// Closes file descriptor `fd`.
            ///
            /// # Arguments
            ///
            /// * `fd` - Test `i32` fd argument.
            fn close(fd: i32) -> i32;
        }
        let mut fds = [0_i32; 2];
        // SAFETY: `fds` is a valid 2-element `i32` array; `S11_LOCK` serializes all tests in this binary.
        unsafe {
            assert_eq!(pipe(fds.as_mut_ptr()), 0);
            let [rfd, wfd] = fds;
            let _ignored = write(wfd, payload.as_ptr().cast::<c_void>(), payload.len());
            let _ignored = close(wfd);
            let saved_in = dup(0);
            let _ignored = dup2(rfd, 0);
            let _ignored = close(rfd);
            let out = f();
            if saved_in >= 0 {
                let _ignored = dup2(saved_in, 0);
                let _ignored = close(saved_in);
            }
            out
        }
    }
    #[cfg(windows)]
    {
        let mut out_slot: Option<R> = None;
        test_support::with_stdin_bytes(payload, || {
            out_slot = Some(f());
        });
        out_slot.unwrap_or_else(|| std::process::abort())
    }
}

/// Exercises `m10_abi` `accept_field_slice` and `execute_console_field_accept` 80-column continuation arms.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_m10_console_80col_continuation() {
    use coblang_rt::m10_abi::{accept_field_slice, execute_console_field_accept};

    let make_alpha = |byte_len: u32| {
        encode_field_spec(&RuntimeFieldSpec {
            desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
                byte_len,
                justified: JustifiedSpec::Left,
            }),
            packed_sign_rule: PackedSignPolicy::Gnu,
        })
    };
    let alpha4 = make_alpha(4);
    let alpha100 = make_alpha(100);

    let mut dst4 = [b' '; 4];
    let rc0 = with_piped_stdin(b"OK\n", || accept_field_slice(0, &mut dst4, &alpha4));
    assert_eq!(rc0, 0);
    assert_eq!(&dst4, b"OK  ");
    assert_eq!(accept_field_slice(1, &mut dst4, &alpha4), 0);

    let run_acc = |dst: &mut [u8], spec: &[u8], inp: &mut dyn std::io::BufRead| -> i32 {
        let mut err_sink = Vec::new();
        let mut no_env = |_: &str| -> Option<String> { None };
        execute_console_field_accept(dst, spec, inp, &mut err_sink, &mut no_env)
    };
    assert_eq!(
        run_acc(&mut dst4, b"", &mut std::io::Cursor::new(b"X\n")),
        -1
    );
    let mut fail1 = ChunkThenFailBufRead::new(&[]);
    assert_eq!(run_acc(&mut dst4, &alpha4, &mut fail1), -1);
    let _ignored = run_acc(&mut dst4, &alpha4, &mut std::io::Cursor::new(b""));
    assert_eq!(
        run_acc(&mut dst4, &alpha4, &mut std::io::Cursor::new(b"HI\r\n")),
        0
    );
    assert_eq!(&dst4, b"HI  ");

    let mut dst100 = [b' '; 100];
    let mut full_in = [b'A'; 80].to_vec();
    full_in.push(b'\n');
    full_in.extend_from_slice(&[b'B'; 25]);
    full_in.push(b'\n');
    assert_eq!(
        run_acc(&mut dst100, &alpha100, &mut std::io::Cursor::new(full_in)),
        0
    );

    let mut short_cont = [b'C'; 80].to_vec();
    short_cont.extend_from_slice(b"\nTAIL\nEXTRA\n");
    assert_eq!(
        run_acc(
            &mut dst100,
            &alpha100,
            &mut std::io::Cursor::new(short_cont)
        ),
        0
    );

    let mut eof_cont = [b'D'; 80].to_vec();
    eof_cont.push(b'\n');
    assert_eq!(
        run_acc(&mut dst100, &alpha100, &mut std::io::Cursor::new(&eof_cont)),
        0
    );
    let mut fail2 = ChunkThenFailBufRead::new(&[&eof_cont]);
    assert_eq!(run_acc(&mut dst100, &alpha100, &mut fail2), 0);
}

/// Exercises `m10_abi` unsigned zoned decimal console `ACCEPT` arms and safe slice/null-probe wrappers.
///
/// # Errors
///
/// Returns an error if `DigitCount` construction fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_m10_console_zoned_and_wrappers() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::OverpunchDialect;
    use coblang_hir::{BlankZeroSpec, NumericSignSpec};
    use coblang_rt::m10_abi::{
        execute_console_field_accept, insp_set_direction_abi, str_set_dst_spec_checked,
        utf8_refmod_len_checked, utf8_refmod_off_checked,
    };

    let alpha4 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let zd4_ty = HirType::ZonedDecimal {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let zd4_ascii = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(zd4_ty.clone()),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let mut ebcdic_desc = MoveFieldDesc::standard_gnu(zd4_ty);
    ebcdic_desc.overpunch = OverpunchDialect::EbcdicIbm;
    let zd4_ebcdic = encode_field_spec(&RuntimeFieldSpec {
        desc: ebcdic_desc,
        packed_sign_rule: PackedSignPolicy::Gnu,
    });

    let mut dst4 = [b' '; 4];
    let mut err_sink = Vec::new();
    let mut no_env = |_: &str| -> Option<String> { None };
    assert_eq!(
        execute_console_field_accept(
            &mut dst4,
            &zd4_ascii,
            &mut std::io::Cursor::new(b"1234\n"),
            &mut err_sink,
            &mut no_env
        ),
        0
    );
    assert_eq!(&dst4, b"1234");
    assert_eq!(
        execute_console_field_accept(
            &mut dst4,
            &zd4_ebcdic,
            &mut std::io::Cursor::new(b"1234\n"),
            &mut err_sink,
            &mut no_env
        ),
        0
    );
    assert_eq!(dst4, [0xF1, 0xF2, 0xF3, 0xF4]);
    let _ignored = execute_console_field_accept(
        &mut dst4,
        &zd4_ascii,
        &mut std::io::Cursor::new(b"12\n"),
        &mut err_sink,
        &mut no_env,
    );
    let _ignored = execute_console_field_accept(
        &mut dst4,
        &zd4_ascii,
        &mut std::io::Cursor::new(b"12AB\n"),
        &mut err_sink,
        &mut no_env,
    );
    let _ignored = execute_console_field_accept(
        &mut [],
        &zd4_ascii,
        &mut std::io::Cursor::new(b"12\n"),
        &mut err_sink,
        &mut no_env,
    );

    assert_eq!(insp_set_direction_abi(0), 0);
    assert_eq!(insp_set_direction_abi(1), 0);
    coblang_rt::coblang_rt_str_begin();
    assert_eq!(str_set_dst_spec_checked(None), -1);
    assert_eq!(str_set_dst_spec_checked(Some(b"bad")), -1);
    assert_eq!(str_set_dst_spec_checked(Some(&alpha4)), 0);
    assert_eq!(utf8_refmod_off_checked(None, 1), 0);
    assert_eq!(utf8_refmod_off_checked(Some("héllo".as_bytes()), 2), 1);
    assert_eq!(utf8_refmod_len_checked(None, 0, 1), 0);
    assert_eq!(utf8_refmod_len_checked(Some("héllo".as_bytes()), 1, 2), 3);
    Ok(())
}
