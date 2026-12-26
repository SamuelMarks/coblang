//! Shared test helper functions `helpers_ext` for `m12_m13_abi_suite`.

use super::*;

/// Exercises `SUBSTITUTE*`, `BASECONVERT`, `BOOLEAN-OF-INTEGER`, `BIT-*`, `HEX-*`, `CONVERT`, and `*COMPARE`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn check_m12_substitute_bit_hex_and_compare() {
    for id in [IntrinsicId::Substitute, IntrinsicId::SubstituteCase] {
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        stage_bytes(b"Hello World", 0);
        stage_bytes(b"world", 0);
        stage_bytes(b"COBOL", 0);
        let _ignored = eval_bytes_vec(0);
    }

    coblang_rt_m12_begin(i32::from(IntrinsicId::BaseConvert.to_abi_code()), 0);
    stage_bytes(b"255", 0);
    stage_dec("10");
    stage_dec("16");
    assert_eq!(eval_bytes_vec(0), b"FF");

    coblang_rt_m12_begin(i32::from(IntrinsicId::BaseConvert.to_abi_code()), 0);
    stage_bytes(b"255", 0);
    stage_dec("99");
    stage_dec("16");
    let _ignored = eval_bytes_vec(1);

    coblang_rt_m12_begin(i32::from(IntrinsicId::BooleanOfInteger.to_abi_code()), 0);
    stage_dec("5");
    stage_dec("4");
    assert_eq!(eval_bytes_vec(0), b"0101");

    coblang_rt_m12_begin(i32::from(IntrinsicId::BitOf.to_abi_code()), 0);
    stage_bytes(b"A", 0);
    assert_eq!(eval_bytes_vec(0), b"01000001");

    coblang_rt_m12_begin(i32::from(IntrinsicId::BitToChar.to_abi_code()), 0);
    stage_bytes(b"01000001", 0);
    assert_eq!(eval_bytes_vec(0), b"A");

    coblang_rt_m12_begin(i32::from(IntrinsicId::HexOf.to_abi_code()), 0);
    stage_bytes(b"AB", 0);
    assert_eq!(eval_bytes_vec(0), b"4142");

    coblang_rt_m12_begin(i32::from(IntrinsicId::HexToChar.to_abi_code()), 0);
    stage_bytes(b"4142", 0);
    assert_eq!(eval_bytes_vec(0), b"AB");

    coblang_rt_m12_begin(i32::from(IntrinsicId::Convert.to_abi_code()), 0);
    stage_bytes(b"AB", 0);
    stage_kw("ALPHANUMERIC");
    stage_kw("HEX");
    assert_eq!(eval_bytes_vec(0), b"4142");

    coblang_rt_m12_begin(i32::from(IntrinsicId::Convert.to_abi_code()), 0);
    stage_bytes(b"01000001", 0);
    stage_kw("BIT");
    stage_kw("ALPHANUMERIC");
    assert_eq!(eval_bytes_vec(0), b"A");

    coblang_rt_m12_begin(i32::from(IntrinsicId::Convert.to_abi_code()), 0);
    stage_bytes(b"abc", 0);
    stage_bytes(b"abc", 0);
    stage_bytes(b"XYZ", 0);
    assert_eq!(eval_bytes_vec(0), b"XYZ");

    for id in [IntrinsicId::StandardCompare, IntrinsicId::LocaleCompare] {
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        stage_bytes(b"a", 0);
        stage_bytes(b"b", 0);
        assert_eq!(eval_bytes_vec(0), b"<");
    }
    coblang_rt_m12_begin(i32::from(IntrinsicId::StandardCompare.to_abi_code()), 0);
    stage_bytes(b"a", 0);
    stage_bytes(b"a", 0);
    coblang_rt_m12_push_omitted_arg();
    stage_dec("1");
    assert_eq!(eval_bytes_vec(0), b"=");

    coblang_rt_m12_begin(i32::from(IntrinsicId::LocaleCompare.to_abi_code()), 0);
    stage_bytes(b"a", 0);
    stage_bytes(b"a", 0);
    stage_bytes(b"C", 0);
    assert_eq!(eval_bytes_vec(0), b"=");

    for id in [IntrinsicId::Max, IntrinsicId::Min] {
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        stage_bytes(b"x", 0);
        stage_bytes(b"z", 0);
        let _ignored = eval_bytes_vec(0);
    }
}

/// Exercises `LOCALE-*`, `USUBSTR`, `CURRENCY-SYMBOL`, `MODULE-*`, and `EXCEPTION-*` byte intrinsics.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Calls coblang_rt_m12_enter_module.")]
pub(super) fn check_m12_locale_module_and_exception_bytes() {
    for (id, inp) in [
        (IntrinsicId::LocaleDate, &b"20261120"[..]),
        (IntrinsicId::LocaleTime, &b"123045"[..]),
    ] {
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        stage_bytes(inp, 0);
        let _ignored = eval_bytes_vec(0);
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        stage_bytes(inp, 0);
        stage_bytes(b"C", 0);
        let _ignored = eval_bytes_vec(0);
    }
    coblang_rt_m12_begin(
        i32::from(IntrinsicId::LocaleTimeFromSeconds.to_abi_code()),
        0,
    );
    stage_dec("3661");
    let _ignored = eval_bytes_vec(0);
    coblang_rt_m12_begin(
        i32::from(IntrinsicId::LocaleTimeFromSeconds.to_abi_code()),
        0,
    );
    stage_dec("3661");
    stage_bytes(b"C", 0);
    let _ignored = eval_bytes_vec(0);

    coblang_rt_m12_begin(i32::from(IntrinsicId::Usubstr.to_abi_code()), 0);
    stage_bytes("A😀B".as_bytes(), 2);
    stage_dec("2");
    stage_dec("1");
    assert_eq!(eval_bytes_vec(0), "😀".as_bytes());

    coblang_rt_m12_begin(i32::from(IntrinsicId::CurrencySymbol.to_abi_code()), 0);
    assert_eq!(eval_bytes_vec(0), b"$");

    for id in [
        IntrinsicId::ModuleCallerId,
        IntrinsicId::ModuleDate,
        IntrinsicId::ModuleFormattedDate,
        IntrinsicId::ModuleId,
        IntrinsicId::ModulePath,
        IntrinsicId::ModuleSource,
        IntrinsicId::ModuleTime,
    ] {
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        let _ignored = eval_bytes_vec(0);
    }
    // SAFETY: Static byte literal pointers and lengths are valid.
    unsafe {
        coblang_rt_m12_enter_module(b"OUTER".as_ptr(), 5, b"outer.cob".as_ptr(), 9);
        coblang_rt_m12_enter_module(b"INNER".as_ptr(), 5, b"inner.cob".as_ptr(), 9);
    }
    coblang_rt_m12_begin(i32::from(IntrinsicId::ModuleCallerId.to_abi_code()), 0);
    assert_eq!(eval_bytes_vec(0), b"OUTER");
    coblang_rt_m12_begin(i32::from(IntrinsicId::ModuleId.to_abi_code()), 0);
    assert_eq!(eval_bytes_vec(0), b"INNER");
    coblang_rt_m12_leave_module();
    coblang_rt_m12_leave_module();

    coblang_rt_m13_last_exception_off();
    coblang_rt_m12_begin(i32::from(IntrinsicId::ExceptionStatus.to_abi_code()), 0);
    let _ignored = eval_bytes_vec(0);

    note_io_exception(*b"23", "IDX-F");
    note_runtime_exception(ExceptionCode::EcUserException, "RAISE", "M; P; 1", false);
    for id in [
        IntrinsicId::ExceptionFile,
        IntrinsicId::ExceptionFileN,
        IntrinsicId::ExceptionLocation,
        IntrinsicId::ExceptionLocationN,
        IntrinsicId::ExceptionStatement,
        IntrinsicId::ExceptionStatus,
    ] {
        coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
        let _ignored = eval_bytes_vec(0);
    }
}

/// Exercises `coblang_rt_m12_apply_refmod` null pointers, National UTF-16 character slicing, and OOB exceptions.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Calls coblang_rt_m12_apply_refmod.")]
pub(super) fn check_m12_apply_refmod_branches() {
    let mut rm_p: *const u8 = ptr::null();
    let mut rm_l: i64 = 0;
    let loc = b"M;P;1";
    let nat = [0x00, b'A', 0x00, b'B', 0x00, b'C'];
    // SAFETY: Stack pointers and byte slices passed to `coblang_rt_m12_apply_refmod` are valid or intentional null tests.
    unsafe {
        assert_eq!(
            coblang_rt_m12_apply_refmod(
                b"abc".as_ptr(),
                3,
                0,
                1,
                1,
                1,
                0,
                0,
                loc.as_ptr(),
                loc.len(),
                ptr::null_mut(),
                &raw mut rm_l
            ),
            -1
        );
        assert_eq!(
            coblang_rt_m12_apply_refmod(
                b"abc".as_ptr(),
                3,
                0,
                1,
                1,
                1,
                0,
                0,
                loc.as_ptr(),
                loc.len(),
                &raw mut rm_p,
                ptr::null_mut()
            ),
            -1
        );
        assert_eq!(
            coblang_rt_m12_apply_refmod(
                b"abc".as_ptr(),
                3,
                0,
                1,
                0,
                1,
                0,
                0,
                loc.as_ptr(),
                loc.len(),
                &raw mut rm_p,
                &raw mut rm_l
            ),
            0
        );
        assert_eq!(rm_l, 0);
        assert_eq!(
            coblang_rt_m12_apply_refmod(
                nat.as_ptr(),
                6,
                1,
                2,
                -1,
                0,
                1,
                0,
                loc.as_ptr(),
                loc.len(),
                &raw mut rm_p,
                &raw mut rm_l
            ),
            0
        );
        assert_eq!(
            std::slice::from_raw_parts(rm_p, usize::try_from(rm_l).unwrap_or(0)),
            &[0x00, b'B', 0x00, b'C']
        );
        check_m12_apply_refmod_oob_and_empty(loc, &raw mut rm_p, &raw mut rm_l);
    }
}

/// Exercises `coblang_rt_m12_apply_refmod` OOB non-fatal, OOB fatal, `>>TURN`, and empty/null input branches.
///
/// # Arguments
///
/// * `loc` - Test `&[u8]` loc argument.
/// * `rm_p` - Test `*mut *const u8` rm p argument.
/// * `rm_l` - Test `*mut i64` rm l argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Calls coblang_rt_m12_apply_refmod.")]
pub(super) fn check_m12_apply_refmod_oob_and_empty(
    loc: &[u8],
    rm_p: *mut *const u8,
    rm_l: *mut i64,
) {
    // SAFETY: Caller passes valid `loc` slice and stack output pointers `rm_p` and `rm_l`.
    unsafe {
        assert_eq!(
            coblang_rt_m12_apply_refmod(
                b"abc".as_ptr(),
                3,
                0,
                0,
                1,
                1,
                1,
                0,
                ptr::null(),
                2,
                rm_p,
                rm_l
            ),
            0
        );
        assert_eq!(
            coblang_rt_m12_apply_refmod(
                b"abc".as_ptr(),
                3,
                0,
                0,
                1,
                1,
                1,
                1,
                loc.as_ptr(),
                loc.len(),
                rm_p,
                rm_l
            ),
            2
        );
        assert_eq!(
            coblang_rt_m13_set_turn(i32::from(ExceptionCode::EcBoundRefMod.to_abi_id()), 1),
            0
        );
        assert_eq!(
            coblang_rt_m12_apply_refmod(
                b"abc".as_ptr(),
                3,
                0,
                1,
                1,
                1,
                0,
                0,
                loc.as_ptr(),
                loc.len(),
                rm_p,
                rm_l
            ),
            0
        );
        assert_eq!(
            coblang_rt_m12_apply_refmod(
                b"".as_ptr(),
                0,
                0,
                1,
                0,
                1,
                0,
                0,
                loc.as_ptr(),
                loc.len(),
                rm_p,
                rm_l
            ),
            0
        );
        assert_eq!(
            coblang_rt_m12_apply_refmod(
                ptr::null(),
                4,
                0,
                1,
                2,
                1,
                0,
                0,
                loc.as_ptr(),
                loc.len(),
                rm_p,
                rm_l
            ),
            0
        );
    }
}

/// Exercises `>>TURN`, `RAISE`, `take_pending_ec`, `match_ec`, `RESUME`, and `unhandled_ec` in `m13_abi.rs`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Exercises M13 exception C-ABI entrypoints.")]
pub(super) fn check_m13_turn_raise_resume_and_unhandled() {
    let loc = b"P1; S1; 10";
    let verb = b"DIVIDE";
    let zd_id = i32::from(ExceptionCode::EcSizeZeroDivide.to_abi_id());
    let user_ec = i32::from(ExceptionCode::EcUserException.to_abi_id());
    // SAFETY: All pointer/length pairs passed to M13 C-ABI functions are valid stack slices or intentional null tests.
    unsafe {
        assert_eq!(
            coblang_rt_m13_set_stmt_loc(ptr::null(), 2, ptr::null(), 2),
            0
        );
        coblang_rt_m13_last_exception_off();
        note_runtime_exception(ExceptionCode::EcSizeZeroDivide, "", "", false);
        note_runtime_exception(ExceptionCode::EcSizeZeroDivide, "", "", false);

        assert_eq!(
            coblang_rt_m13_set_stmt_loc(loc.as_ptr(), loc.len(), verb.as_ptr(), verb.len()),
            0
        );
        assert_eq!(coblang_rt_m13_set_turn(0, 2), 0);
        assert_eq!(coblang_rt_m13_set_turn(99999, 1), 0);
        assert_eq!(coblang_rt_m13_set_turn(zd_id, 2), 0);
        note_runtime_exception(ExceptionCode::EcSizeZeroDivide, "", "", true);
        note_runtime_exception(ExceptionCode::EcUserException, "MOVE", "P1; S1; 11", true);
        assert_eq!(
            coblang_rt_m13_take_pending_ec(loc.as_ptr(), loc.len(), verb.as_ptr(), verb.len()),
            zd_id
        );
        assert_eq!(
            coblang_rt_m13_take_pending_ec(ptr::null(), 2, ptr::null(), 2),
            0
        );

        note_io_exception(*b"00", "OK-FILE");
        note_io_exception(*b"35", "DISABLED-FILE");
        assert_eq!(coblang_rt_m13_set_turn(0, 1), 0);
        note_io_exception(*b"35", "MISS-FILE");
        let io_ec = coblang_rt_m13_take_pending_ec(ptr::null(), 2, ptr::null(), 2);
        assert!(io_ec > 0);
        assert_eq!(coblang_rt_m13_clear_last_exception(), 0);

        assert_eq!(
            coblang_rt_m13_raise(zd_id, ptr::null(), 2, verb.as_ptr(), verb.len()),
            -1
        );
        assert_eq!(
            coblang_rt_m13_raise(zd_id, loc.as_ptr(), loc.len(), ptr::null(), 2),
            -1
        );
        assert_eq!(
            coblang_rt_m13_raise(0, loc.as_ptr(), loc.len(), b"RAISE".as_ptr(), 5),
            0
        );
        assert_eq!(
            coblang_rt_m13_raise(user_ec, b"".as_ptr(), 0, b"".as_ptr(), 0),
            0
        );
        assert_eq!(
            coblang_rt_m13_take_pending_ec(loc.as_ptr(), loc.len(), b"RAISE".as_ptr(), 5),
            user_ec
        );
        assert_eq!(
            coblang_rt_m13_raise(0, loc.as_ptr(), loc.len(), b"RAISE".as_ptr(), 5),
            0
        );
        note_runtime_exception(ExceptionCode::EcSizeOverflow, "ADD", "P;S;1", false);
        assert_eq!(
            coblang_rt_m13_take_pending_ec(loc.as_ptr(), loc.len(), b"RAISE".as_ptr(), 5),
            user_ec
        );
    }
    check_m13_match_decl_and_fatal(zd_id, user_ec);
}

/// Exercises `coblang_rt_m13_match_ec`, declarative `RESUME` modes, and fatal unhandled checks.
///
/// # Arguments
///
/// * `zd_id` - Test `i32` zd id argument.
/// * `user_ec` - Test `i32` user ec argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn check_m13_match_decl_and_fatal(zd_id: i32, user_ec: i32) {
    let cat_size = i32::from(ExceptionCode::EcSize.to_abi_id());
    assert_eq!(coblang_rt_m13_match_ec(-5, 0), 0);
    assert_eq!(coblang_rt_m13_match_ec(zd_id, 0), 1);
    assert_eq!(coblang_rt_m13_match_ec(zd_id, cat_size), 2);
    assert_eq!(coblang_rt_m13_match_ec(zd_id, zd_id), 3);
    assert_eq!(coblang_rt_m13_match_ec(zd_id, user_ec), 0);
    assert_eq!(coblang_rt_m13_match_ec(zd_id, 99999), 0);

    assert_eq!(coblang_rt_m13_set_resume(0, 0), -1);
    assert_eq!(coblang_rt_m13_enter_decl(), 1);
    assert_eq!(coblang_rt_m13_enter_decl(), 0);
    assert_eq!(coblang_rt_m13_set_resume(1, 4), 0);
    assert_eq!(coblang_rt_m13_finish_decl(user_ec), 5);

    assert_eq!(coblang_rt_m13_enter_decl(), 1);
    assert_eq!(coblang_rt_m13_set_resume(1, -1), 0);
    assert_eq!(coblang_rt_m13_set_resume(0, 0), 0);
    assert_eq!(coblang_rt_m13_finish_decl(user_ec), 0);

    assert_eq!(coblang_rt_m13_enter_decl(), 1);
    assert_eq!(coblang_rt_m13_finish_decl(user_ec), 0);

    assert_eq!(coblang_rt_m13_enter_decl(), 1);
    assert_eq!(coblang_rt_m13_finish_decl(zd_id), -1);

    assert_eq!(coblang_rt_m13_check_fatal_unhandled(-1, 0), 0);
    assert_eq!(coblang_rt_m13_unhandled_ec(user_ec), 0);
    assert_eq!(coblang_rt_m13_check_fatal_unhandled(user_ec, 1), 1);
    note_runtime_exception(ExceptionCode::EcSizeZeroDivide, "DIVIDE", "P;S;9", false);
    assert_eq!(coblang_rt_m13_unhandled_ec(zd_id), 1);
    coblang_rt_m13_last_exception_off();
    assert_eq!(coblang_rt_m13_unhandled_ec(zd_id), 1);
}

/// Exercises NIST `DB` `coblang_rt_m13_debug_prepare` env gates, invalid slices, and suppress modes `0..=5`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Exercises M13 debug C-ABI entrypoints.")]
pub(super) fn check_m13_debug_prepare_env_and_guards() {
    let mut dbg = [b' '; 132];
    let nm = b"P-SEC";
    let ft = b"FALL THROUGH";
    // SAFETY: Stack buffers and literal pointers passed to `coblang_rt_m13_debug_prepare` are valid or intentional null tests.
    unsafe {
        assert_eq!(
            coblang_rt_m13_debug_prepare(
                dbg.as_mut_ptr(),
                dbg.len(),
                10,
                nm.as_ptr(),
                nm.len(),
                0,
                0,
                0,
                0,
                ft.as_ptr(),
                ft.len()
            ),
            1
        );
        assert_eq!(coblang_rt_m13_finish_decl(0), 0);
        coblang_rt::coblang_rt_disp_push_raw(b"COB_SET_DEBUG".as_ptr(), 13);
        coblang_rt::m10_abi::coblang_rt_disp_flush_env(0);
        coblang_rt::coblang_rt_disp_push_raw(b"N".as_ptr(), 1);
        coblang_rt::m10_abi::coblang_rt_disp_flush_env(1);
        assert_eq!(
            coblang_rt_m13_debug_prepare(
                dbg.as_mut_ptr(),
                dbg.len(),
                10,
                nm.as_ptr(),
                nm.len(),
                0,
                0,
                0,
                0,
                ft.as_ptr(),
                ft.len()
            ),
            0
        );
        coblang_rt::coblang_rt_disp_push_raw(b"COB_SET_DEBUG".as_ptr(), 13);
        coblang_rt::m10_abi::coblang_rt_disp_flush_env(0);
        coblang_rt::coblang_rt_disp_push_raw(b"Y".as_ptr(), 1);
        coblang_rt::m10_abi::coblang_rt_disp_flush_env(1);
        assert_eq!(
            coblang_rt_m13_debug_prepare(
                dbg.as_mut_ptr(),
                dbg.len(),
                10,
                nm.as_ptr(),
                nm.len(),
                0,
                0,
                0,
                0,
                ptr::null(),
                2
            ),
            0
        );
        assert_eq!(
            coblang_rt_m13_debug_prepare(
                dbg.as_mut_ptr(),
                dbg.len(),
                0,
                ptr::null(),
                2,
                0,
                0,
                0,
                0,
                b"X".as_ptr(),
                1
            ),
            0
        );
        assert_eq!(
            coblang_rt_m13_debug_prepare(
                ptr::null_mut(),
                10,
                0,
                nm.as_ptr(),
                nm.len(),
                0,
                0,
                0,
                0,
                b"X".as_ptr(),
                1
            ),
            0
        );
    }
    check_m13_debug_modes_and_rec_frames();
}

/// Exercises `coblang_rt_m13_debug_set_suppress` modes `0..=5` and recursive frame save/restore.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises M13 debug and recursive frame C-ABI entrypoints."
)]
pub(super) fn check_m13_debug_modes_and_rec_frames() {
    let mut dbg = [b' '; 132];
    let nm = b"P-SEC";
    let ft = b"FALL THROUGH";
    let pl = b"PERFORM LOOP";
    // SAFETY: Stack buffers and literal slices remain valid across each C-ABI call.
    unsafe {
        for mode in [0, 2, 3, 4, 5] {
            coblang_rt_m13_debug_set_suppress(mode);
            assert_eq!(
                coblang_rt_m13_debug_prepare(
                    dbg.as_mut_ptr(),
                    dbg.len(),
                    15,
                    nm.as_ptr(),
                    nm.len(),
                    3,
                    1,
                    2,
                    3,
                    ft.as_ptr(),
                    ft.len()
                ),
                1
            );
            assert_eq!(
                coblang_rt_m13_debug_prepare(
                    dbg.as_mut_ptr(),
                    dbg.len(),
                    15,
                    nm.as_ptr(),
                    nm.len(),
                    0,
                    0,
                    0,
                    0,
                    ft.as_ptr(),
                    ft.len()
                ),
                0
            );
            assert_eq!(coblang_rt_m13_finish_decl(0), 0);
        }
        assert_eq!(
            coblang_rt_m13_debug_prepare(
                dbg.as_mut_ptr(),
                dbg.len(),
                0,
                nm.as_ptr(),
                nm.len(),
                0,
                0,
                0,
                0,
                pl.as_ptr(),
                pl.len()
            ),
            1
        );
        assert_eq!(coblang_rt_m13_finish_decl(0), 0);
        assert_eq!(
            coblang_rt_m13_debug_prepare(
                dbg.as_mut_ptr(),
                dbg.len(),
                16,
                nm.as_ptr(),
                nm.len(),
                0,
                0,
                0,
                0,
                ft.as_ptr(),
                ft.len()
            ),
            0
        );

        assert_eq!(coblang_rt_m13_rec_frame_restore(), 0);
        assert_eq!(coblang_rt_m13_rec_frame_save(ptr::null_mut(), 4), 0);
        let mut cell = [7_u8, 8];
        assert_eq!(coblang_rt_m13_rec_frame_save(cell.as_mut_ptr(), 0), 0);
        assert_eq!(coblang_rt_m13_rec_frame_save(cell.as_mut_ptr(), 2), 0);
        assert_eq!(coblang_rt_m13_rec_frame_begin(), 0);
        assert_eq!(coblang_rt_m13_rec_frame_save(cell.as_mut_ptr(), 2), 0);
        cell = [0, 0];
        assert_eq!(coblang_rt_m13_rec_frame_restore(), 0);
        assert_eq!(cell, [7, 8]);
    }
}
