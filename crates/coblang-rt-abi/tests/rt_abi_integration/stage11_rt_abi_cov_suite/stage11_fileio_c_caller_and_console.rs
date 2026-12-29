//! Split test slice `stage11_fileio_c_caller_and_console` for `stage11_rt_abi_cov_suite`.

use super::*;

/// Covers `CBL_OPEN_FILE`, `CBL_CREATE_FILE`, `CBL_DELETE_FILE` non-`NotFound` vs `hint > 0` branches and `POSIX-STAT` existing `Makefile`.
///
/// # Errors
///
/// Returns an error if scratch directory setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Invokes exported `CBL_*` and `try_dispatch_builtin_with_meta` with valid buffers."
)]
fn cob_builtins_cbl_file_hint_errors_and_posix_stat_makefile() -> Result<()> {
    let _g = acquire_clean_guard();
    let dir = make_scratch_dir("builtins")?;
    let mut dir_c = dir.to_string_lossy().into_owned().into_bytes();
    dir_c.push(0);
    let missing_file = dir.join("no_such_dir").join("missing.dat");
    let missing_bytes = missing_file.to_string_lossy().into_owned().into_bytes();

    let mut handle = [0_u8; 4];
    let mode_rw: u8 = 2;
    // Non-NotFound (`IsADirectory`) with `hint == 0`:
    // SAFETY: Valid NUL-terminated `dir_c`, 1-byte `mode_rw`, and 4-byte `handle`.
    unsafe {
        assert_eq!(
            CBL_OPEN_FILE(
                dir_c.as_ptr(),
                &raw const mode_rw,
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr()
            ),
            35
        );
        assert_eq!(
            CBL_CREATE_FILE(
                dir_c.as_ptr(),
                &raw const mode_rw,
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr()
            ),
            30
        );
        assert_eq!(CBL_DELETE_FILE(dir_c.as_ptr()), -1);
    }

    // `NotFound` with `hint > 0` on active module frame:
    with_c_abi_state(|st| {
        st.module_stack.push(ActiveModuleFrame {
            param_ptrs: vec![missing_bytes.as_ptr() as usize],
            param_sizes: vec![missing_bytes.len()],
            ..ActiveModuleFrame::default()
        });
    });
    // SAFETY: `missing_bytes` has length matching `param_sizes[0]`.
    unsafe {
        assert_eq!(
            CBL_OPEN_FILE(
                missing_bytes.as_ptr(),
                &raw const mode_rw,
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr()
            ),
            0x0d39
        );
        assert_eq!(
            CBL_CREATE_FILE(
                missing_bytes.as_ptr(),
                &raw const mode_rw,
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr()
            ),
            35
        );
        assert_eq!(CBL_DELETE_FILE(missing_bytes.as_ptr()), 0x0d39);
    }
    with_c_abi_state(|st| {
        st.module_stack.clear();
    });

    exercise_posix_stat_makefile(&dir)?;
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Covers cached `ANY NUMERIC` resolution (`-7` control op) and defensive `sync_any_numeric_writebacks` guards.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_get_call_param(-7)` and `cob_call` writeback cleanup with valid stack slots."
)]
fn cob_lifecycle_any_numeric_cache_and_writeback_guards() -> Result<()> {
    let _g = acquire_clean_guard();
    let mut caller_num: i32 = 1234;
    with_c_abi_state(|st| {
        st.module_stack.push(ActiveModuleFrame {
            param_ptrs: vec![(&raw mut caller_num) as usize],
            param_sizes: vec![4],
            param_attrs: vec![ScalarParamAttr {
                field_type: COB_TYPE_NUMERIC_BINARY,
                digits: 9,
                scale: 0,
                flags: 0,
            }],
            param_constants: vec![0],
            ..ActiveModuleFrame::default()
        });
    });

    let neg7 = (-7_i64).cast_unsigned();
    let mut pkt = [0_u64, 0_u64];
    // SAFETY: `pkt` is a valid `[u64; 2]` control packet for `-7`.
    let p1 = unsafe { coblang_rt_get_call_param(neg7, pkt.as_mut_ptr()) };
    let mut pkt2 = [0_u64, 0_u64];
    // SAFETY: `pkt2` is a valid `[u64; 2]` control packet for `-7`.
    let p2 = unsafe { coblang_rt_get_call_param(neg7, pkt2.as_mut_ptr()) };
    assert_eq!(p1, p2);
    assert!(!p1.is_null());

    with_c_abi_state(|st| {
        if let Some(f) = st.module_stack.last_mut() {
            f.param_ptrs = vec![(&raw mut caller_num) as usize];
            f.param_sizes = vec![4];
            f.owned_by_val_bufs.clear();
            f.any_numeric_writebacks = vec![AnyNumericWriteback {
                param_idx: 0,
                orig_ptr: (&raw mut caller_num) as usize,
                orig_size: 4,
                buf_idx: 77,
            }];
        }
    });
    let mut pkt3 = [0_u64, 0_u64];
    // SAFETY: `pkt3` is a valid `[u64; 2]` control packet for `-7`.
    let p3 = unsafe { coblang_rt_get_call_param(neg7, pkt3.as_mut_ptr()) };
    assert!(!p3.is_null());
    with_c_abi_state(|st| {
        st.module_stack.clear();
    });

    register_in_binary_module(
        "S11_ANYNUM_WB",
        ResolvedEntrySymbol::from_fn(s11_any_numeric_callee),
    );
    let mut argv: [*mut c_void; 1] = [(&raw mut caller_num).cast::<c_void>()];
    // SAFETY: `"S11_ANYNUM_WB\0"` is registered and `argv` references `caller_num`.
    let rc = unsafe { cob_call(c"S11_ANYNUM_WB".as_ptr(), 1, argv.as_mut_ptr()) };
    assert_eq!(rc, 0);
    core::hint::black_box(Ok(()))
}

/// Covers `m12_abi` National UTF-16BE (`cat_code == 4`) inside `ActiveSeriesCollector::Bytes` and `MAX` over `BytesSlice`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Passes valid stack UTF-16BE slices and output pointers to `coblang_rt_m12_*`."
)]
fn m12_national_bytes_series_and_alpha_slice_max() -> Result<()> {
    let _g = acquire_clean_guard();
    let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::Max.to_abi_code()), 0);
    let _ignored = coblang_rt_m12_series_begin(0);
    let nat_a = [0x00_u8, b'A'];
    let nat_c = [0x00_u8, b'C'];
    let mut out_ptr: *const u8 = ptr::NonNull::<u8>::dangling().as_ptr();
    let mut out_len: i64 = 0;
    // SAFETY: `nat_a`, `nat_c`, `out_ptr`, and `out_len` are valid stack buffers.
    unsafe {
        let _ignored = coblang_rt_m12_push_bytes_arg(nat_a.as_ptr(), nat_a.len(), 4);
        let _ignored = coblang_rt_m12_push_bytes_arg(nat_c.as_ptr(), nat_c.len(), 4);
        let _ignored = coblang_rt_m12_series_end();
        assert_eq!(
            coblang_rt_m12_eval_bytes(&raw mut out_ptr, &raw mut out_len),
            0
        );
        let out = core::slice::from_raw_parts(out_ptr, usize::try_from(out_len).unwrap_or(0));
        assert_eq!(out, &[b'C', 0x00]);
    }
    core::hint::black_box(Ok(()))
}

/// Covers all `s3 == 3` and `prev_para` module-leave guard branches in `m13_abi::handle_m13_prof_control_op`.
///
/// # Errors
///
/// Returns an error if scratch directory creation fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m13_prof_module_leave_guards_and_prev_para_combinations() -> Result<()> {
    let _g = acquire_clean_guard();
    let dir = make_scratch_dir("m13prof")?;
    let csv_path = dir.join("prof_out.csv");
    set_env_overrides(&[
        ("COB_PROF_ENABLE", "1"),
        ("COB_PROF_FILE", &csv_path.to_string_lossy()),
    ]);

    assert_eq!(m13_prof_op(0x104, 10, "M1\tm1.cob", "\t\t", 1, 0, 3), 0);

    let _ignored = m13_prof_op(0x103, 12, "M1\tm1.cob", "\t\tSUB", 12, 4, 0);
    assert_eq!(m13_prof_op(0x104, 15, "M1\tm1.cob", "\t\t", 1, 0, 3), 0);
    assert_eq!(m13_prof_op(0x104, 16, "M2\tm2.cob", "\t\t", 1, 0, 3), 0);
    let _ignored = m13_prof_op(0x104, 17, "M1\tm1.cob", "\t\tSUB", 12, 4, 0);

    let _ignored = m13_prof_op(0x103, 1, "M1\tm1.cob", "\t\t", 1, 0, 0);
    let _ignored = m13_prof_op(0x103, 20, "M1\tm1.cob", "\tP1\t", 20, 3, 0);
    let _ignored = m13_prof_op(0x103, 40, "M1\tm1.cob", "\tP2\t", 40, 3, 0);
    let _ignored = m13_prof_op(0x104, 50, "M1\tm1.cob", "\tP2\t", 40, 3, 0);
    assert_eq!(m13_prof_op(0x104, 50, "M1\tm1.cob", "\t\t", 1, 0, 3), 0);

    let _ignored = m13_prof_op(0x103, 40, "M1\tm1.cob", "\tP2\t", 40, 3, 0);
    let _ignored = m13_prof_op(0x104, 51, "M1\tm1.cob", "\tP2\t", 40, 3, 0);
    let _ignored = m13_prof_op(0x104, 51, "OTHER\tm2.cob", "\t\t", 1, 0, 1);

    let _ignored = m13_prof_op(0x103, 1, "M1\tm1.cob", "\t\t", 1, 0, 0);
    let _ignored = m13_prof_op(0x103, 40, "M1\tm1.cob", "\tP2\t", 40, 3, 0);
    let _ignored = m13_prof_op(0x104, 52, "M1\tm1.cob", "\tP2\t", 40, 3, 0);
    let _ignored = m13_prof_op(0x104, 99, "M1\tm1.cob", "\t\t", 1, 0, 1);

    let _ignored = m13_prof_op(0x103, 1, "OTHER\tm2.cob", "\t\t", 1, 0, 0);
    let _ignored = m13_prof_op(0x103, 58, "M1\tm1.cob", "\tP3\t", 58, 3, 0);
    let _ignored = m13_prof_op(0x104, 60, "M1\tm1.cob", "\tP3\t", 58, 3, 0);
    let _ignored = m13_prof_op(0x104, 60, "M1\tm1.cob", "\t\t", 1, 0, 1);

    let _ignored = m13_prof_op(0x105, 70, "M1\tm1.cob", "\t\t", 0, 0, 0);
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Covers `fileio_abi` rollback edge cases, armed M13 I/O site, dual-connector open, MF bare path status, and internal pipe fallback.
///
/// # Errors
///
/// Returns an error if scratch file operations fail.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Invokes exported `coblang_rt_file_*` and `CBL_OC_ROLLBACK` C-ABI functions with valid slices."
)]
fn fileio_rollback_armed_site_dual_open_and_mf_bare_path() -> Result<()> {
    let _g = acquire_clean_guard();
    test_support::exercise_internal_fallbacks("");
    let dir = make_scratch_dir("fileio1")?;

    let new_p = dir.join("rb_new.txt");
    let spec_new = build_seq_spec(
        10,
        "RBNEW",
        WireAssignKind::Literal(new_p.to_string_lossy().into_owned()),
        FileDialectProfile::MicroFocus,
        HirFileLockMode::Manual,
    );
    let mut st2 = [b'0'; 2];
    let rec8 = *b"REC00001";
    // SAFETY: Valid spec, record, and 2-byte status pointers.
    unsafe {
        let _ignored = coblang_rt_file_open(
            spec_new.as_ptr(),
            spec_new.len(),
            ptr::null(),
            0,
            1,
            0,
            0,
            0,
            0,
            0,
            st2.as_mut_ptr(),
            0,
        );
        let _ignored = fs::remove_file(&new_p);
        let _ignored = CBL_OC_COMMIT();
        let _ignored = coblang_rt_file_write(
            spec_new.as_ptr(),
            spec_new.len(),
            rec8.as_ptr(),
            rec8.len(),
            0,
            0,
            0,
            0,
            0,
            st2.as_mut_ptr(),
            0,
        );
        let _ignored =
            coblang_rt_file_close(spec_new.as_ptr(), spec_new.len(), 0, st2.as_mut_ptr(), 0);
    }
    assert_eq!(CBL_OC_ROLLBACK(), 0);

    exercise_rollback_pipe_reopen(&dir, &rec8, &mut st2)?;
    exercise_fileio_armed_site_and_dual_open(&dir, &mut st2)?;
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Covers `FH--FCD` / `FH--KEYDEF` pre-open sync fallbacks, binary key collations, non-MF indexed `REWRITE` `"23"`, and `EXTFH` close handle mismatch.
///
/// # Errors
///
/// Returns an error if scratch directory setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests exported `coblang_rt_file_fh_*` and `EXTFH` C-ABI functions with pinned FCD3/KDB buffers."
)]
fn fileio_fh_reg_sync_binary_key_orders_gnu_rewrite23_and_extfh_close() -> Result<()> {
    let _g = acquire_clean_guard();
    let dir = make_scratch_dir("fileio2")?;
    let mut rec = [b' '; 16];
    let mut st2 = [b'0'; 2];

    let idx_p = dir.join("gnu_idx.dat");
    let spec_bin = build_indexed_spec(20, "GNUIDX", &idx_p, FileDialectProfile::GnuStandard, true);
    // SAFETY: Valid spec, record, and 2-byte status pointers.
    unsafe {
        let _ignored = coblang_rt_file_open(
            spec_bin.as_ptr(),
            spec_bin.len(),
            ptr::null(),
            0,
            1,
            0,
            0,
            0,
            0,
            0,
            st2.as_mut_ptr(),
            0,
        );
        let _ignored =
            coblang_rt_file_close(spec_bin.as_ptr(), spec_bin.len(), 0, st2.as_mut_ptr(), 0);
        let _ignored = coblang_rt_file_open(
            spec_bin.as_ptr(),
            spec_bin.len(),
            ptr::null(),
            0,
            2,
            0,
            0,
            0,
            0,
            0,
            st2.as_mut_ptr(),
            0,
        );
        rec.copy_from_slice(b"NOPE00010002    ");
        let _ignored = coblang_rt_file_rewrite(
            spec_bin.as_ptr(),
            spec_bin.len(),
            rec.as_ptr(),
            rec.len(),
            0,
            0,
            st2.as_mut_ptr(),
            0,
        );
        assert_eq!(&st2, b"23");
        let _ignored =
            coblang_rt_file_close(spec_bin.as_ptr(), spec_bin.len(), 0, st2.as_mut_ptr(), 0);
    }

    exercise_fh_reg_malformed_and_oob_kdb(&dir, &mut rec, &mut st2);
    exercise_extfh_close_handle_mismatch(&dir, &mut rec);
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Closes the remaining branches in `field_abi::coblang_rt_move_desc` (equal-length non-empty ASCII alpha fast path)
///
/// and `m13_abi` (non-numeric statement line, file dump with `COB_STACKTRACE=0`, and `0x106` trace toggle without `COB_SET_TRACE`).
///
/// # Errors
///
/// Returns an error if scratch directory creation fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Passes valid stack slices to `coblang_rt_move_desc` and `coblang_rt_m13_set_stmt_loc`."
)]
fn field_abi_and_m13_remaining_branch_closure() -> Result<()> {
    let _g = acquire_clean_guard();
    let dir = make_scratch_dir("m13rem")?;
    let alpha4 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let src = *b"ABCD";
    let mut dst = [0_u8; 4];
    // SAFETY: `src`, `dst`, and `alpha4` are valid non-overlapping stack slices.
    unsafe {
        assert_eq!(
            coblang_rt_move_desc(
                1,
                src.as_ptr(),
                src.len(),
                ptr::null(),
                0,
                dst.as_mut_ptr(),
                dst.len(),
                alpha4.as_ptr(),
                alpha4.len(),
            ),
            0
        );
    }
    assert_eq!(&dst, b"ABCD");

    let bad_loc = b"M;P;NOTANUM\tsrc.cob";
    // SAFETY: Valid UTF-8 slices passed to `coblang_rt_m13_set_stmt_loc`.
    unsafe {
        let _ignored =
            coblang_rt_m13_set_stmt_loc(bad_loc.as_ptr(), bad_loc.len(), b"MOVE".as_ptr(), 4);
    }
    assert_eq!(current_armed_source_and_line(), None);

    assert_eq!(
        m13_prof_op(0x109, 1, "DMPMOD\ts11.cob", "DMPMOD\tJan 01", 1, 0, 0),
        0
    );
    let dump_file = dir.join("abort_no_st.dump");
    set_env_overrides(&[
        ("COB_DUMP_FILE", &dump_file.to_string_lossy()),
        ("COB_STACKTRACE", "0"),
    ]);
    assert_eq!(
        m13_prof_op(0x109, 1, "M\ts11.cob", "M\tJan 25 2002 12:00:00", 1, 0, 0),
        0
    );
    emit_runtime_abort_dump("s11-file-dump-no-stacktrace");
    assert_eq!(m13_prof_op(0x10C, 1, "M\ts11.cob", "", 0, 0, 0), 0);
    assert!(dump_file.exists());
    assert!(dump_file.exists());
    assert_eq!(m13_prof_op(0x10C, 1, "DMPMOD\ts11.cob", "", 0, 0, 0), 0);

    set_env_overrides(&[]);
    assert_eq!(m13_prof_op(0x106, 1, "m.cob\tM", "", 2, 0, 0), 0);
    let _ignored = fs::remove_dir_all(&dir);
    exercise_companion_c_unconsumed_call_params();
    exercise_m13_rich_dump_frame_and_fd_blocks(&dir)?;
    Ok(())
}

/// Covers remaining `field_abi` and `m10_abi` safe slice wrappers, dynamic bound modes, and 80-col `ACCEPT`.
///
/// # Errors
///
/// Returns an error if field descriptor setup fails.
#[test]
fn field_and_m10_abi_slice_and_console_accept_closure() -> Result<()> {
    let _g = acquire_clean_guard();
    exercise_field_abi_decimal_and_size_errors()?;
    exercise_field_abi_dynamic_bounds();
    exercise_m10_console_80col_continuation();
    exercise_m10_console_zoned_and_wrappers()
}

/// Covers `coblang_rt_edit_i128_fast` positive/negative `i128` formatting and null/malformed pointer guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests exported C-ABI `coblang_rt_edit_i128_fast` with valid and null pointers."
)]
fn phase5_edit_i128_fast_abi_surface_and_guards() -> Result<()> {
    use coblang_common::{CoblangError, DigitCount, ScaleFactor};
    use coblang_hir::{BlankZeroSpec, PicEditOp, Signedness};
    use coblang_pic::{FastNumericEditTemplate, NumericEditConfig};
    use coblang_rt::coblang_rt_edit_i128_fast;

    let ops = [
        PicEditOp::FloatingCurrency('$'),
        PicEditOp::FloatingCurrency('$'),
        PicEditOp::DigitSlot,
        PicEditOp::InsertDecimalPoint,
        PicEditOp::DigitSlot,
        PicEditOp::DigitSlot,
        PicEditOp::FixedCreditCr,
    ];
    let cfg = NumericEditConfig::standard(
        DigitCount::try_new(4)?,
        ScaleFactor::try_new(2)?,
        Signedness::Signed,
        BlankZeroSpec::RetainZero,
    );
    let wire = FastNumericEditTemplate::try_compile(&ops, cfg)
        .ok_or_else(|| CoblangError::PictureCodec {
            picture: String::from("tpl"),
            message: String::from("tpl"),
        })?
        .encode_wire();
    let mut dst = [0_u8; 8];
    let neg_v: i128 = -1234;
    let lo = u64::try_from(neg_v.cast_unsigned() & u128::from(u64::MAX)).unwrap_or(0);
    let hi = i64::from_ne_bytes(
        u64::try_from(neg_v.cast_unsigned() >> 64)
            .unwrap_or(0)
            .to_ne_bytes(),
    );
    // SAFETY: `dst` and `wire` are valid non-overlapping buffers, and null pointers test the explicit guard branches.
    unsafe {
        assert_eq!(
            coblang_rt_edit_i128_fast(
                lo,
                hi,
                0,
                dst.as_mut_ptr(),
                dst.len(),
                wire.as_ptr(),
                wire.len()
            ),
            0
        );
        assert_eq!(&dst, b"$12.34CR");
        assert_eq!(
            coblang_rt_edit_i128_fast(0, 0, 0, dst.as_mut_ptr(), dst.len(), ptr::null(), 4),
            -1
        );
        assert_eq!(
            coblang_rt_edit_i128_fast(0, 0, 0, ptr::null_mut(), 8, wire.as_ptr(), wire.len()),
            -1
        );
        let bad = [99_u8; 4];
        assert_eq!(
            coblang_rt_edit_i128_fast(
                0,
                0,
                0,
                dst.as_mut_ptr(),
                dst.len(),
                bad.as_ptr(),
                bad.len()
            ),
            -1
        );
    }
    Ok(())
}

/// Covers Phase 6 `coblang_rt_unstring_byte_fast` and `unstring_byte_fast_checked` outcomes and null guards.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises valid and null-pointer arguments on `coblang_rt_unstring_byte_fast`."
)]
fn phase6_unstring_byte_fast_abi_surface_and_guards() -> Result<()> {
    use coblang_rt::coblang_rt_unstring_byte_fast;
    use coblang_rt::m10_abi::unstring_byte_fast_checked;

    let mut d1 = [b'?'; 8];
    let mut d2 = [b'?'; 8];
    let mut d3 = [b'?'; 8];
    let flags_single = u32::from(b'|') | (0x20_u32 << 8);
    let flags_all = flags_single | 0x1_0000;

    {
        let mut slots: [&mut [u8]; 3] = [&mut d1, &mut d2, &mut d3];
        assert_eq!(
            unstring_byte_fast_checked(Some(b"ONE|TWO|THREE"), flags_single, &mut slots),
            0
        );
        assert_eq!(
            unstring_byte_fast_checked(None, flags_single, &mut slots),
            -1
        );
    }
    assert_eq!(&d1, b"ONE     ");
    assert_eq!(&d2, b"TWO     ");
    assert_eq!(&d3, b"THREE   ");

    {
        let mut slots: [&mut [u8]; 2] = [&mut d1, &mut d2];
        assert_eq!(
            unstring_byte_fast_checked(Some(b"A|||B|EXTRA"), flags_all, &mut slots),
            1
        );
    }
    assert_eq!(&d1, b"A       ");
    assert_eq!(&d2, b"B       ");

    // Direct C-ABI null/zero-count/null-slot guards.
    let src = b"X|Y";
    let mut zero_slot = [0_u8; 0];
    let bad_ptrs: [*mut u8; 2] = [zero_slot.as_mut_ptr(), ptr::null_mut()];
    let lens_zero_ok: [u64; 2] = [0, 0];
    let lens_null_bad: [u64; 2] = [0, 4];
    // SAFETY: Validated pointer/length combinations testing `dst_count == 0`, null `dst_ptrs`/`dst_lens`, zero-len slot, and null non-zero slot.
    unsafe {
        assert_eq!(
            coblang_rt_unstring_byte_fast(
                src.as_ptr(),
                src.len(),
                flags_single,
                ptr::null(),
                ptr::null(),
                0
            ),
            1
        );
        assert_eq!(
            coblang_rt_unstring_byte_fast(
                src.as_ptr(),
                src.len(),
                flags_single,
                ptr::null(),
                lens_zero_ok.as_ptr(),
                2
            ),
            -1
        );
        assert_eq!(
            coblang_rt_unstring_byte_fast(
                src.as_ptr(),
                src.len(),
                flags_single,
                bad_ptrs.as_ptr(),
                ptr::null(),
                2
            ),
            -1
        );
        assert_eq!(
            coblang_rt_unstring_byte_fast(
                src.as_ptr(),
                src.len(),
                flags_single,
                bad_ptrs.as_ptr(),
                lens_zero_ok.as_ptr(),
                2
            ),
            0
        );
        assert_eq!(
            coblang_rt_unstring_byte_fast(
                src.as_ptr(),
                src.len(),
                flags_single,
                bad_ptrs.as_ptr(),
                lens_null_bad.as_ptr(),
                2
            ),
            -1
        );
    }
    core::hint::black_box(Ok(()))
}

/// Covers `DISPLAY ... UPON PRINTER` (`stdout`, `COB_DISPLAY_PRINT_FILE`, and `COB_DISPLAY_PRINT_PIPE`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn display_upon_printer_abi_coverage() -> Result<()> {
    let _g = acquire_clean_guard();
    let tmp = make_scratch_dir("upon-prt")?;

    coblang_rt::field_abi::reset_display_upon_streams();
    set_env_overrides(&[]);
    coblang_rt::field_abi::coblang_rt_disp_begin();
    with_global_runtime(|rt| rt.display_staging_mut().push_raw(b"PRN-STDOUT"));
    let mut out_buf = Vec::new();
    let mut err_buf = Vec::new();
    assert_eq!(
        coblang_rt::field_abi::flush_staged_display_to(2, 1, &mut out_buf, &mut err_buf),
        0
    );
    assert_eq!(out_buf, b"PRN-STDOUT\n");

    let prt_file = tmp.join("prt.log");
    set_env_overrides(&[("COB_DISPLAY_PRINT_FILE", &prt_file.to_string_lossy())]);
    coblang_rt::field_abi::coblang_rt_disp_begin();
    with_global_runtime(|rt| rt.display_staging_mut().push_raw(b"PRN-FILE"));
    assert_eq!(
        coblang_rt::field_abi::flush_staged_display_to(2, 1, &mut out_buf, &mut err_buf),
        0
    );
    assert_eq!(fs::read(&prt_file)?, b"PRN-FILE\n");

    let pipe_out1 = tmp.join("pipe1.log");
    let pipe_out2 = tmp.join("pipe2.log");
    #[cfg(windows)]
    let cmd1 = format!(r#"findstr "^" > "{}""#, pipe_out1.display());
    #[cfg(not(windows))]
    let cmd1 = format!("cat > \"{}\"", pipe_out1.display());
    #[cfg(windows)]
    let cmd2 = format!(r#"findstr "^" > "{}""#, pipe_out2.display());
    #[cfg(not(windows))]
    let cmd2 = format!("cat > \"{}\"", pipe_out2.display());
    for (cmd, msg) in [
        (&cmd1, &b"P1A"[..]),
        (&cmd1, &b"P1B"[..]),
        (&cmd2, &b"P2A"[..]),
    ] {
        set_env_overrides(&[("COB_DISPLAY_PRINT_PIPE", cmd)]);
        coblang_rt::field_abi::coblang_rt_disp_begin();
        with_global_runtime(|rt| rt.display_staging_mut().push_raw(msg));
        assert_eq!(
            coblang_rt::field_abi::flush_staged_display_to(2, 1, &mut out_buf, &mut err_buf),
            0
        );
    }
    coblang_rt::field_abi::reset_display_upon_streams();
    assert_eq!(
        String::from_utf8_lossy(&fs::read(&pipe_out1)?).replace("\r\n", "\n"),
        "P1A\nP1B\n"
    );
    assert_eq!(
        String::from_utf8_lossy(&fs::read(&pipe_out2)?).replace("\r\n", "\n"),
        "P2A\n"
    );
    set_env_overrides(&[]);
    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}

/// Covers `DISPLAY ... UPON SYSPUNCH` (`COB_DISPLAY_PUNCH_FILE` unset/invalid/truncate/append) and `validate_and_write_display` device routing.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[expect(
    unsafe_code,
    reason = "Exercises `validate_and_write_display` with valid stack descriptor slices."
)]
#[test]
fn display_upon_syspunch_and_validate_write_display_abi_coverage() -> Result<()> {
    let _g = acquire_clean_guard();
    let tmp = make_scratch_dir("upon-punch")?;
    let mut out_buf = Vec::new();
    let mut err_buf = Vec::new();
    coblang_rt::field_abi::reset_display_upon_streams();

    set_env_overrides(&[]);
    coblang_rt::field_abi::coblang_rt_disp_begin();
    with_global_runtime(|rt| rt.display_staging_mut().push_raw(b"SKIP1"));
    assert_eq!(
        coblang_rt::field_abi::flush_staged_display_to(3, 1, &mut out_buf, &mut err_buf),
        -1
    );
    let first_err_len = err_buf.len();
    assert!(first_err_len > 0);
    coblang_rt::field_abi::coblang_rt_disp_begin();
    with_global_runtime(|rt| rt.display_staging_mut().push_raw(b"SKIP2"));
    assert_eq!(
        coblang_rt::field_abi::flush_staged_display_to(3, 1, &mut out_buf, &mut err_buf),
        -1
    );
    assert_eq!(err_buf.len(), first_err_len);

    coblang_rt::field_abi::reset_display_upon_streams();
    let loc_bytes = b"PROG;;42\tpunch.cob";
    let verb_bytes = b"DISPLAY";
    // SAFETY: `loc_bytes` and `verb_bytes` point to valid readable static byte slices.
    unsafe {
        let _ignored = coblang_rt_m13_set_stmt_loc(
            loc_bytes.as_ptr(),
            loc_bytes.len(),
            verb_bytes.as_ptr(),
            verb_bytes.len(),
        );
    }
    set_env_overrides(&[("COB_DISPLAY_PUNCH_FILE", &tmp.to_string_lossy())]);
    coblang_rt::field_abi::coblang_rt_disp_begin();
    with_global_runtime(|rt| rt.display_staging_mut().push_raw(b"BAD-DIR"));
    assert_eq!(
        coblang_rt::field_abi::flush_staged_display_to(3, 1, &mut out_buf, &mut err_buf),
        -1
    );
    assert!(String::from_utf8_lossy(&err_buf).contains("punch.cob:42: warning:"));
    // SAFETY: zero-length slices clear armed statement location without reading pointers.
    unsafe {
        let _ignored = coblang_rt_m13_set_stmt_loc(ptr::null(), 0, ptr::null(), 0);
    }

    let punch_file = tmp.join("punch.out");
    fs::write(&punch_file, b"OLD-STALE")?;
    for msg in [&b"LINE1"[..], &b"LINE2"[..]] {
        set_env_overrides(&[("COB_DISPLAY_PUNCH_FILE", &punch_file.to_string_lossy())]);
        coblang_rt::field_abi::coblang_rt_disp_begin();
        with_global_runtime(|rt| rt.display_staging_mut().push_raw(msg));
        assert_eq!(
            coblang_rt::field_abi::flush_staged_display_to(3, 1, &mut out_buf, &mut err_buf),
            0
        );
    }
    assert_eq!(fs::read(&punch_file)?, b"LINE1\nLINE2\n");

    let item = b"V";
    let ptrs = [item.as_ptr()];
    let lens = [1_usize];
    let kinds = [0_u8];
    let scales = [0_i16];
    for dev in [2, 3] {
        // SAFETY: `ptrs`, `lens`, `kinds`, and `scales` each span 1 valid element.
        unsafe {
            coblang_rt::validate_and_write_display(
                dev,
                1,
                (
                    ptrs.as_ptr(),
                    lens.as_ptr(),
                    kinds.as_ptr(),
                    scales.as_ptr(),
                    1,
                ),
                &mut out_buf,
                &mut err_buf,
            )?;
        }
    }
    set_env_overrides(&[]);
    coblang_rt::field_abi::reset_display_upon_streams();
    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}
