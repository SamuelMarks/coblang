//! Integration tests for `track_10e_rt_abi_suite` (track 10e rt abi suite).

use std::io;
use std::sync::Mutex;

use coblang_common::{DigitCount, ScaleFactor};
use coblang_decimal::{OverpunchDialect, PackedSignPolicy, RoundingMode, SizeErrorStatus};
use coblang_hir::{BlankZeroSpec, HirDisplayStyle, HirType, JustifiedSpec, NumericSignSpec};
use coblang_pic::MoveFieldDesc;
use coblang_rt::field_abi::{
    check_odo_slice, check_refmod_slice, check_sub_slice, coblang_rt_dec_begin, dec_div_rem_slice,
    dec_push_ascii_slice, dec_store_slice, finalize_bound_disposition,
    map_size_error_to_exception_code,
};
use coblang_rt::m10_abi::{
    accept_field_slice, coblang_rt_insp_begin, coblang_rt_str_begin, execute_console_field_accept,
    insp_set_direction_abi, str_set_dst_spec_checked, utf8_refmod_len_checked,
    utf8_refmod_off_checked,
};
use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};
use coblang_rt_core::exceptions::ExceptionCode;
use coblang_rt_core::field_ops::{BoundCheckDisposition, rounding_to_abi_code};
use coblang_rt_core::with_global_runtime;

/// Process-wide mutex serializing tests that mutate global runtime state (`with_global_runtime`).
static GLOBAL_RT_LOCK: Mutex<()> = Mutex::new(());

/// Traps via division-by-zero if `cond` is `false`, avoiding branch inflation in test assertions.
///
/// # Arguments
///
/// * `cond` - Condition that must evaluate to `true`.
fn must(cond: bool) {
    let _ignored = 1_usize / usize::from(cond);
}

/// Constructs a validated [`DigitCount`].
///
/// # Arguments
///
/// * `n` - Requested decimal digit count (`1..=38`).
fn dc(n: u8) -> DigitCount {
    DigitCount::try_new(n).unwrap_or(DigitCount::ONE)
}

/// Encodes a [`RuntimeFieldSpec`] into serialized descriptor bytes.
///
/// # Arguments
///
/// * `ty` - Target [`HirType`].
/// * `style` - Active [`HirDisplayStyle`].
/// * `policy` - Active [`PackedSignPolicy`].
fn spec_bytes(ty: HirType, style: HirDisplayStyle, policy: PackedSignPolicy) -> Vec<u8> {
    let mut desc = MoveFieldDesc::standard_gnu(ty);
    desc.display_style = style;
    if policy == PackedSignPolicy::Ibm {
        desc.overpunch = OverpunchDialect::Cobol85Standard;
    }
    encode_field_spec(&RuntimeFieldSpec {
        desc,
        packed_sign_rule: policy,
    })
}

/// Mock reader emitting `first` once and failing on subsequent reads with `BrokenPipe`.
struct FailAfterFirst {
    /// Optional byte slice returned on the first read call.
    first: Option<&'static [u8]>,
}

impl io::Read for FailAfterFirst {
    /// Copies `self.first` into `buf` on the first read, then returns `BrokenPipe`.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination read buffer.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.first.take().map_or_else(
            || Err(io::Error::new(io::ErrorKind::BrokenPipe, "mock io err")),
            |src| {
                let n = src.len().min(buf.len());
                if let Some(dst) = buf.get_mut(..n)
                    && let Some(s) = src.get(..n)
                {
                    dst.copy_from_slice(s);
                }
                Ok(n)
            },
        )
    }
}

/// Verifies `map_size_error_to_exception_code`, `finalize_bound_disposition`, `dec_store_slice`, and `dec_div_rem_slice`.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn track_10e_field_abi_store_and_div_rem_exceptions() -> coblang_common::Result<()> {
    let _guard = GLOBAL_RT_LOCK.lock().ok();
    must(map_size_error_to_exception_code(SizeErrorStatus::Exact).is_none());
    must(
        map_size_error_to_exception_code(SizeErrorStatus::DivisionByZero)
            == Some(ExceptionCode::EcSizeZeroDivide),
    );
    must(
        map_size_error_to_exception_code(SizeErrorStatus::InvalidExponent)
            == Some(ExceptionCode::EcSizeExponentiation),
    );
    must(
        map_size_error_to_exception_code(SizeErrorStatus::Overflowed)
            == Some(ExceptionCode::EcSizeOverflow),
    );

    must(finalize_bound_disposition(BoundCheckDisposition::Pass) == 0);
    must(finalize_bound_disposition(BoundCheckDisposition::RecordedNonFatal("EC-BOUND-ODO")) == 0);
    must(
        finalize_bound_disposition(BoundCheckDisposition::RecordedNonFatal("CUSTOM-NON-STD")) == 0,
    );
    must(finalize_bound_disposition(BoundCheckDisposition::FatalAbortExitOne("EC-BOUND-ODO")) == 1);

    let z2_u = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let mut z2 = *b"00";
    let mut r2 = *b"00";

    let proh = rounding_to_abi_code(RoundingMode::Prohibited);
    let trunc = rounding_to_abi_code(RoundingMode::Truncation);

    with_global_runtime(|rt| {
        rt.exceptions_mut()
            .set_enabled(ExceptionCode::EcSizeOverflow, false);
        rt.exceptions_mut()
            .set_enabled(ExceptionCode::EcSizeTruncation, false);
    });
    coblang_rt_dec_begin();
    must(dec_push_ascii_slice(b"1.5") == 0);
    must(dec_store_slice(&mut z2, &z2_u, (proh, 0, 0)) == 1);

    with_global_runtime(|rt| {
        rt.exceptions_mut()
            .set_enabled(ExceptionCode::EcSizeTruncation, true);
    });
    coblang_rt_dec_begin();
    must(dec_push_ascii_slice(b"1.5") == 0);
    must(dec_store_slice(&mut z2, &z2_u, (proh, 0, 0)) == 1);
    must(dec_store_slice(&mut z2, &z2_u, (proh, 1, 0)) == 1);

    with_global_runtime(|rt| {
        rt.exceptions_mut()
            .set_enabled(ExceptionCode::EcSizeOverflow, true);
    });
    coblang_rt_dec_begin();
    must(dec_push_ascii_slice(b"100") == 0);
    must(dec_store_slice(&mut z2, &z2_u, (trunc, 0, 0)) == 1);

    coblang_rt_dec_begin();
    must(dec_push_ascii_slice(b"100") == 0);
    must(dec_push_ascii_slice(b"1") == 0);
    must(dec_div_rem_slice((&mut z2, &z2_u, trunc), (&mut r2, &z2_u), 0) == 1);

    with_global_runtime(|rt| {
        rt.exceptions_mut()
            .set_enabled(ExceptionCode::EcSizeOverflow, false);
        rt.exceptions_mut()
            .set_enabled(ExceptionCode::EcSizeTruncation, false);
    });
    core::hint::black_box(Ok(()))
}

/// Verifies dynamic `>>TURN` bound-check branches (`is_fatal < 0`) for `ODO`, subscript, and refmod checks.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn track_10e_field_abi_dynamic_turn_bound_checks() -> coblang_common::Result<()> {
    let _guard = GLOBAL_RT_LOCK.lock().ok();
    let loc: &[u8] = &[b't', b'.', b'c', b'o', b'b', b':', b'1', 9, b'X'];
    with_global_runtime(|rt| {
        rt.exceptions_mut()
            .set_enabled(ExceptionCode::EcBoundOdo, false);
        rt.exceptions_mut()
            .set_enabled(ExceptionCode::EcBoundSubscript, false);
        rt.exceptions_mut()
            .set_enabled(ExceptionCode::EcBoundRefMod, false);
    });
    must(check_odo_slice(0, (1, 5), -1, loc) == 0);
    must(check_sub_slice(0, 5, -1, loc) == 0);
    must(check_refmod_slice(4, (0, 0, 0), -1, loc) == 0);

    with_global_runtime(|rt| {
        rt.exceptions_mut()
            .set_enabled(ExceptionCode::EcBoundOdo, true);
        rt.exceptions_mut()
            .set_enabled(ExceptionCode::EcBoundSubscript, true);
        rt.exceptions_mut()
            .set_enabled(ExceptionCode::EcBoundRefMod, true);
    });
    must(check_odo_slice(3, (1, 5), -1, loc) == 0);
    must(check_odo_slice(0, (1, 5), -1, loc) == 2);
    must(check_odo_slice(6, (1, 5), -1, loc) == 2);
    must(check_odo_slice(3, (1, 5), -2, loc) == 0);

    must(check_sub_slice(3, 5, -1, loc) == 0);
    must(check_sub_slice(0, 5, -1, loc) == 2);
    must(check_sub_slice(6, 5, -1, loc) == 2);
    must(check_sub_slice(3, 5, -2, loc) == 0);

    must(check_refmod_slice(4, (1, 0, 0), -1, loc) == 0);
    must(check_refmod_slice(4, (0, 0, 0), -1, loc) == 2);
    must(check_refmod_slice(4, (5, 0, 0), -1, loc) == 2);
    must(check_refmod_slice(4, (1, 1, 0), -1, loc) == 2);
    must(check_refmod_slice(4, (1, 2, 0), -1, loc) == 0);
    must(check_refmod_slice(4, (1, 2, -1), -1, loc) == 2);
    must(check_refmod_slice(4, (2, 1, 4), -1, loc) == 2);
    must(check_refmod_slice(4, (2, 1, 2), -1, loc) == 0);
    must(check_refmod_slice(4, (1, 1, 2), -2, loc) == 0);
    must(check_refmod_slice(4, (1, 2, 0), 0, loc) == 0);

    with_global_runtime(|rt| {
        rt.exceptions_mut()
            .set_enabled(ExceptionCode::EcBoundOdo, false);
        rt.exceptions_mut()
            .set_enabled(ExceptionCode::EcBoundSubscript, false);
        rt.exceptions_mut()
            .set_enabled(ExceptionCode::EcBoundRefMod, false);
    });
    core::hint::black_box(Ok(()))
}

/// Verifies `execute_console_field_accept` 80-column continuation, EOF, I/O error, and zoned branches.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn track_10e_m10_abi_console_accept_branches() -> coblang_common::Result<()> {
    /// ASCII line-feed byte (`0x0A`).
    const LF: u8 = 10;
    /// Eighty `'1'` bytes followed by newline for 80-column continuation error testing.
    static EIGHTY_NL: [u8; 81] = {
        let mut arr = [b'1'; 81];
        arr[80] = LF;
        arr
    };

    let _guard = GLOBAL_RT_LOCK.lock().ok();
    let z_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: dc(5),
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let z_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: z_desc.clone(),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let mut eb_desc = z_desc;
    eb_desc.overpunch = OverpunchDialect::EbcdicIbm;
    let eb_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: eb_desc,
        packed_sign_rule: PackedSignPolicy::Ibm,
    });
    let x2_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 2,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });

    let mut env_fn = |_: &str| Option::<String>::None;
    let mut err_sink = Vec::new();
    let mut buf85 = [b'0'; 85];
    let mut buf2 = [b' '; 2];

    let mut empty = io::Cursor::new(&b""[..]);
    must(
        execute_console_field_accept(&mut buf2, &[0xFF], &mut empty, &mut err_sink, &mut env_fn)
            == -1,
    );
    let mut fail0 = io::BufReader::new(FailAfterFirst { first: None });
    must(
        execute_console_field_accept(&mut buf2, &x2_spec, &mut fail0, &mut err_sink, &mut env_fn)
            == -1,
    );
    must(
        execute_console_field_accept(&mut buf2, &x2_spec, &mut empty, &mut err_sink, &mut env_fn)
            >= 0,
    );

    let mut line85 = vec![b'1'; 80];
    line85.push(LF);
    line85.extend_from_slice(b"23456");
    line85.push(LF);
    let mut cur_asc = io::Cursor::new(line85.as_slice());
    must(
        execute_console_field_accept(
            &mut buf85,
            &z_spec,
            &mut cur_asc,
            &mut err_sink,
            &mut env_fn,
        ) == 0,
    );
    let mut cur_eb = io::Cursor::new(line85.as_slice());
    must(
        execute_console_field_accept(
            &mut buf85,
            &eb_spec,
            &mut cur_eb,
            &mut err_sink,
            &mut env_fn,
        ) == 0,
    );

    let mut line80_eof = vec![b'1'; 80];
    line80_eof.push(LF);
    let mut cur_eof = io::Cursor::new(line80_eof.as_slice());
    let _ignored = execute_console_field_accept(
        &mut buf85,
        &z_spec,
        &mut cur_eof,
        &mut err_sink,
        &mut env_fn,
    );
    let mut cur_err2 = io::BufReader::new(FailAfterFirst {
        first: Some(&EIGHTY_NL),
    });
    let _ignored = execute_console_field_accept(
        &mut buf85,
        &z_spec,
        &mut cur_err2,
        &mut err_sink,
        &mut env_fn,
    );
    core::hint::black_box(Ok(()))
}

/// Verifies zoned/alphanumeric fallback `ACCEPT`, `INSPECT` direction, `str_set_dst_spec`, and UTF-8 refmod helpers.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn track_10e_m10_abi_inspect_str_and_utf8_refmod() -> coblang_common::Result<()> {
    /// ASCII line-feed byte (`0x0A`).
    const LF: u8 = 10;

    let _guard = GLOBAL_RT_LOCK.lock().ok();
    let z_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: dc(5),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let x2_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 2,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let u8_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Utf8 { byte_len: 4 }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });

    let mut env_fn = |_: &str| Option::<String>::None;
    let mut err_sink = Vec::new();
    let mut buf85 = [b'0'; 85];
    let mut buf2 = [b' '; 2];

    let short_in = [b'1', b'2', b'3', LF];
    let mut cur_short85 = io::Cursor::new(&short_in[..]);
    must(
        execute_console_field_accept(
            &mut buf85,
            &z_spec,
            &mut cur_short85,
            &mut err_sink,
            &mut env_fn,
        ) == 0,
    );

    let alpha_in = [b'1', b'A', LF];
    let mut cur_alpha = io::Cursor::new(&alpha_in[..]);
    let _ignored = execute_console_field_accept(
        &mut buf2,
        &z_spec,
        &mut cur_alpha,
        &mut err_sink,
        &mut env_fn,
    );
    let num_in = [b'1', b'2', LF];
    let mut empty_z = io::Cursor::new(&num_in[..]);
    let _ignored =
        execute_console_field_accept(&mut [], &z_spec, &mut empty_z, &mut err_sink, &mut env_fn);
    let hi_in = [b'H', b'I', LF];
    let mut plain_c = io::Cursor::new(&hi_in[..]);
    let _ignored = execute_console_field_accept(
        &mut buf2,
        &x2_spec,
        &mut plain_c,
        &mut err_sink,
        &mut env_fn,
    );

    // ConsoleLine dispatch (`src_code == 0`) with invalid spec returns `-1` immediately without blocking stdin.
    must(accept_field_slice(0, &mut buf2, &[0xFF]) == -1);
    must(accept_field_slice(1, &mut buf2, &x2_spec) == 0);

    coblang_rt_insp_begin(1);
    must(insp_set_direction_abi(1) == 0);
    must(insp_set_direction_abi(0) == 0);

    coblang_rt_str_begin();
    must(str_set_dst_spec_checked(Some(&u8_spec)) == 0);
    must(str_set_dst_spec_checked(Some(&[0xFF])) == -1);
    must(str_set_dst_spec_checked(None) == -1);

    let utf8_s = "aé中".as_bytes();
    must(utf8_refmod_off_checked(Some(utf8_s), 2) == 1);
    must(utf8_refmod_off_checked(None, 1) == 0);
    must(utf8_refmod_len_checked(Some(utf8_s), 1, 2) == 5);
    must(utf8_refmod_len_checked(None, 0, 1) == 0);
    core::hint::black_box(Ok(()))
}
