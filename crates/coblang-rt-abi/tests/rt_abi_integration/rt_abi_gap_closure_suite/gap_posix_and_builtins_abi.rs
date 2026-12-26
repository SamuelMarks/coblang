//! Split test slice `gap_posix_and_builtins_abi` for `rt_abi_gap_closure_suite`.

use super::*;

///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[cfg(windows)]
/// Isolated single-threaded child worker exercising exit/signal branches on Windows.
#[test]
#[ignore = "invoked via --ignored subprocess by run_in_forked_child on Windows"]
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI fatal exit/signal paths in child process."
)]
fn gap_windows_isolated_exit_worker() -> Result<()> {
    match std::env::var("GAP_WORKER_MODE").as_deref() {
        Ok("move_desc_exit") => {
            let z3 = make_zoned_spec(3);
            let _ignored = coblang_rt_m13_set_turn(-97, 1);
            with_c_abi_state(|st| st.stop_run_exit_enabled = true);
            let mut child_dst = *b"000";
            // SAFETY: Valid stack buffers in isolated child process.
            unsafe {
                let _ignored = coblang_rt_move_desc(
                    0,
                    b"ABC".as_ptr(),
                    3,
                    z3.as_ptr(),
                    z3.len(),
                    child_dst.as_mut_ptr(),
                    3,
                    z3.as_ptr(),
                    z3.len(),
                );
            }
        }
        Ok("sig_dump_false") => {
            with_c_abi_state(|st| {
                st.stop_run_exit_enabled = true;
                st.reset();
            });
            record_signal_stmt_location("sig_gap.cob:33");
            set_in_fatal_sig_dump_for_test(false);
            cob_sig_handler(11);
        }
        _ => {
            with_c_abi_state(|st| {
                st.stop_run_exit_enabled = true;
                st.reset();
            });
            set_in_fatal_sig_dump_for_test(true);
            cob_sig_handler(11);
        }
    }
    core::hint::black_box(Ok(()))
}

/// Exercises all `L:` Linkage and `BASED` owner/item message branches in `m11_abi::coblang_rt_check_based`.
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
    reason = "Tests `coblang_rt_check_based` null-pointer diagnostic branches with valid slice pointers."
)]
fn m11_check_based_linkage_and_based_owner_variants() -> Result<()> {
    let _g = acquire_clean_guard();
    let cases: &[(&[u8], &[u8])] = &[
        (b"L:LK-ROOT", b""),
        (b"L:LK-ROOT", b"LK-ROOT"),
        (b"L:LK-ROOT", b"LK-CHILD"),
        (b"BASED-ROOT", b""),
        (b"BASED-ROOT", b"BASED-ROOT"),
        (b"BASED-ROOT", b"BASED-CHILD"),
    ];
    for &(root, item) in cases {
        let loc = b"m11.cob:12";
        let item_ptr = if item.is_empty() {
            ptr::null()
        } else {
            item.as_ptr()
        };
        // SAFETY: All non-empty slices point to valid static byte literals.
        let rc = unsafe {
            coblang_rt_check_based(
                ptr::null(),
                loc.as_ptr(),
                loc.len(),
                root.as_ptr(),
                root.len(),
                item_ptr,
                item.len(),
            )
        };
        assert_eq!(rc, 1);
    }
    core::hint::black_box(Ok(()))
}

/// Exercises `field_abi::coblang_rt_move_desc` fast-paths, `move_ibm` overlapping copies, and >64B heap snapshots.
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
    reason = "Tests `coblang_rt_move_desc` with valid stack buffers and null-with-zero-length slices."
)]
fn field_abi_move_desc_fastpaths_ibm_overlap_and_heap_snap() -> Result<()> {
    let _g = acquire_clean_guard();
    let a5 = make_alpha_spec(5);
    let a2 = make_alpha_spec(2);
    let z3 = make_zoned_spec(3);

    let mut dst5 = *b"ZZZZZ";
    // SAFETY: `src_ptr` is null with `src_len == 0`; `dst5` and specs are valid slices.
    let rc_zero = unsafe {
        coblang_rt_move_desc(
            1,
            ptr::null(),
            0,
            a5.as_ptr(),
            a5.len(),
            dst5.as_mut_ptr(),
            5,
            a5.as_ptr(),
            a5.len(),
        )
    };
    assert_eq!(rc_zero, 0);
    assert_eq!(&dst5, b"     ");

    let mut shared = *b"ABCDEFGH";
    // SAFETY: Non-overlapping and overlapping sub-slices within `shared` are valid for `coblang_rt_move_desc`.
    unsafe {
        // `move_ibm` with `d_addr <= s_addr` (`shared[0..2]` <- `shared[2..4]`):
        assert_eq!(
            coblang_rt_move_desc(
                0x100,
                shared.as_ptr().add(2),
                2,
                a2.as_ptr(),
                a2.len(),
                shared.as_mut_ptr(),
                2,
                a2.as_ptr(),
                a2.len(),
            ),
            0
        );
        // `move_ibm` with `d_addr >= s_addr + copy_n` (`shared[4..6]` <- `shared[0..2]`):
        assert_eq!(
            coblang_rt_move_desc(
                0x100,
                shared.as_ptr(),
                2,
                a2.as_ptr(),
                a2.len(),
                shared.as_mut_ptr().add(4),
                2,
                a2.as_ptr(),
                a2.len(),
            ),
            0
        );
        // `move_ibm` forward-overlapping with space pad (`shared[1..6]` <- `shared[0..3]`):
        shared = *b"XYZ12345";
        let a3 = make_alpha_spec(3);
        assert_eq!(
            coblang_rt_move_desc(
                0x100,
                shared.as_ptr(),
                3,
                a3.as_ptr(),
                a3.len(),
                shared.as_mut_ptr().add(1),
                5,
                a5.as_ptr(),
                a5.len(),
            ),
            0
        );
        assert_eq!(shared.get(1..6), Some(b"XXX  ".as_slice()));
        // `move_ibm` forward-overlapping without extra space pad (`dst_len == copy_n`):
        assert_eq!(
            coblang_rt_move_desc(
                0x100,
                shared.as_ptr(),
                3,
                a3.as_ptr(),
                a3.len(),
                shared.as_mut_ptr().add(1),
                3,
                a3.as_ptr(),
                a3.len(),
            ),
            0
        );
    }

    exercise_move_desc_heap_snapshot(&a5, &a2, &z3, &mut dst5);
    core::hint::black_box(Ok(()))
}

/// Exercises `-97` numeric `MOVE` checking (both non-exiting and forked exiting) and `coblang_rt_check_numeric`.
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
    reason = "Tests `coblang_rt_move_desc` and `coblang_rt_check_numeric` across valid and null-guard inputs."
)]
fn field_abi_gnu_debug_move_and_check_numeric_modes() -> Result<()> {
    let _g = acquire_clean_guard();
    assert_eq!(coblang_rt_m13_set_turn(-98, 1), 0);
    assert_eq!(coblang_rt_m13_set_turn(-98, 0), 0);
    assert_eq!(coblang_rt_m13_set_turn(-97, 1), 0);
    assert!(is_gnu_debug_numeric_check_enabled());

    let a3 = make_alpha_spec(3);
    let z3 = make_zoned_spec(3);
    let mut dst = *b"000";
    // SAFETY: Stack slices `b"ABC"`, `b"123"`, `dst`, `a3`, and `z3` have matching lengths.
    unsafe {
        // Non-numeric destination category (`Alphanumeric`) with `move_ibm` skipping fastpath:
        assert_eq!(
            coblang_rt_move_desc(
                0x100,
                b"ABC".as_ptr(),
                3,
                a3.as_ptr(),
                a3.len(),
                dst.as_mut_ptr(),
                3,
                a3.as_ptr(),
                a3.len(),
            ),
            0
        );
        // Valid numeric source (`format_non_numeric_error` returns `None`):
        assert_eq!(
            coblang_rt_move_desc(
                0,
                b"123".as_ptr(),
                3,
                z3.as_ptr(),
                z3.len(),
                dst.as_mut_ptr(),
                3,
                z3.as_ptr(),
                z3.len(),
            ),
            0
        );
        // Invalid numeric source (`stop_run_exit_enabled == false` returns `1`):
        assert_eq!(
            coblang_rt_move_desc(
                0,
                b"ABC".as_ptr(),
                3,
                z3.as_ptr(),
                z3.len(),
                dst.as_mut_ptr(),
                3,
                z3.as_ptr(),
                z3.len(),
            ),
            1
        );
    }

    // Forked child covering `stop_run_exit_enabled == true` -> `std::process::exit(1)`:
    let wst = run_in_forked_child("move_desc_exit", || {
        with_c_abi_state(|st| st.stop_run_exit_enabled = true);
        let mut child_dst = *b"000";
        // SAFETY: Valid stack buffers in child process.
        unsafe {
            let _ignored = coblang_rt_move_desc(
                0,
                b"ABC".as_ptr(),
                3,
                z3.as_ptr(),
                z3.len(),
                child_dst.as_mut_ptr(),
                3,
                z3.as_ptr(),
                z3.len(),
            );
        }
    });
    assert_ne!(wst, 0);
    assert_eq!(coblang_rt_m13_set_turn(-97, 0), 0);

    check_numeric_all_branches(&z3);
    core::hint::black_box(Ok(()))
}

/// Exercises `lookup_live_symbol_name_by_addr`, `current_runtime_file_line`, `ANY NUMERIC` writebacks,
/// and `cob_sig_handler` re-entrancy/location paths in `cob_lifecycle_abi`.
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
    reason = "Registers symbol wire tables and invokes C-ABI entrypoints with valid stack storage."
)]
fn lifecycle_live_symbols_any_numeric_and_signal_paths() -> Result<()> {
    let _g = acquire_clean_guard();
    assert_eq!(lookup_live_symbol_name_by_addr(0, 4), None);
    assert_eq!(lookup_live_symbol_name_by_addr(0x1000, 0), None);
    // Root-frame `coblang_rt_get_call_param` with and without `want_c_strlen`:
    // SAFETY: Stack `u64` slots are valid writable out-parameters.
    unsafe {
        let mut root_sz_plain: u64 = 0;
        assert!(coblang_rt_get_call_param(0, &raw mut root_sz_plain).is_null());
        assert_eq!(root_sz_plain, 0);
        let mut root_sz_any: u64 = u64::MAX;
        assert!(!coblang_rt_get_call_param(0, &raw mut root_sz_any).is_null());
        assert_eq!(root_sz_any, 0);
    }

    let var_a = [b'1'; 4];
    let var_b = [b'2'; 4];
    let addrs = [var_a.as_ptr().addr() as u64, var_b.as_ptr().addr() as u64];
    let wire_b = concat!(
        "MOD_B\n",
        "FILLER\t\t0\t1\t0\t4\t-1\t\t16\t0\t0\t0\n",
        "WRONG_LEN\t\t0\t1\t0\t8\t-1\t\t16\t0\t0\t0\n",
        "UNMAPPED_BASE\t\t0\t99\t0\t4\t-1\t\t16\t0\t0\t0\n",
        "B_FIELD\t\t0\t1\t0\t4\t-1\t\t16\t0\t0\t0\n",
    );
    let wire_a = "MOD_A\nA_FIELD\t\t0\t0\t0\t4\t-1\t\t16\t0\t0\t0\n";
    let neg8 = (-8_i64).cast_unsigned();
    // SAFETY: `[wire_ptr, wire_len, addr_ptr, addr_cnt]` matches selector `-8`.
    unsafe {
        let mut pkt_b: [u64; 4] = [
            wire_b.as_ptr().addr() as u64,
            wire_b.len() as u64,
            addrs.as_ptr().addr() as u64,
            addrs.len() as u64,
        ];
        let _ignored = coblang_rt_get_call_param(neg8, pkt_b.as_mut_ptr());
        let mut pkt_a: [u64; 4] = [
            wire_a.as_ptr().addr() as u64,
            wire_a.len() as u64,
            addrs.as_ptr().addr() as u64,
            addrs.len() as u64,
        ];
        let _ignored = coblang_rt_get_call_param(neg8, pkt_a.as_mut_ptr());
    }

    reset_m12_state();
    assert_eq!(
        lookup_live_symbol_name_by_addr(var_b.as_ptr().addr(), 4).as_deref(),
        Some("B_FIELD")
    );
    assert_eq!(lookup_live_symbol_name_by_addr(0x1234, 4), None);

    // SAFETY: Static module/source byte literals are valid UTF-8 slices.
    unsafe {
        let _ignored = coblang_rt_m12_enter_module(b"UNREG".as_ptr(), 5, b"u.cob".as_ptr(), 5);
        assert_eq!(
            lookup_live_symbol_name_by_addr(var_b.as_ptr().addr(), 4).as_deref(),
            Some("B_FIELD")
        );
        let _ignored = coblang_rt_m12_leave_module();

        let _ignored = coblang_rt_m12_enter_module(b"MOD_A".as_ptr(), 5, b"a.cob".as_ptr(), 5);
        assert_eq!(
            lookup_live_symbol_name_by_addr(var_b.as_ptr().addr(), 4).as_deref(),
            Some("B_FIELD")
        );
        assert_eq!(
            lookup_live_symbol_name_by_addr(var_a.as_ptr().addr(), 4).as_deref(),
            Some("A_FIELD")
        );
        let _ignored = coblang_rt_m12_leave_module();

        // Armed M13 location fallback in `current_runtime_file_line`:
        let _ignored = coblang_rt_m13_set_stmt_loc(
            b"MOD_A; MAIN; 88\tarmed.cob".as_ptr(),
            25,
            b"MOVE".as_ptr(),
            4,
        );
    }
    assert_eq!(current_runtime_file_line().as_deref(), Some("armed.cob:88"));

    exercise_any_numeric_and_sig_handler();
    core::hint::black_box(Ok(()))
}

/// Exercises all remaining lines and branches in `m12_abi` and `m13_abi`.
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
    reason = "Exercises M12 and M13 C-ABI functions with valid stack buffers."
)]
fn m12_and_m13_remaining_coverage_gaps() -> Result<()> {
    let _g = acquire_clean_guard();
    let bad_utf8: [u8; 2] = [0xFF, 0xFE];
    let mut ranks = [0_u8; 256];
    for (idx, slot) in ranks.iter_mut().enumerate() {
        *slot = u8::try_from(255_usize.saturating_sub(idx)).unwrap_or(0);
    }

    // SAFETY: Stack buffers match all pointer/length pairs passed to `m12_abi`.
    unsafe {
        // Invalid UTF-8 in `decode_c_utf8_into`:
        assert_eq!(
            coblang_rt_m12_enter_module(bad_utf8.as_ptr(), 2, bad_utf8.as_ptr(), 2),
            0
        );
        assert_eq!(coblang_rt_m12_leave_module(), 0);

        // `cat_code == 4` inside open `Bytes` series (including odd trailing byte):
        let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::Max.to_abi_code()), 0);
        let _ignored = coblang_rt_m12_series_begin(1);
        assert_eq!(coblang_rt_m12_push_bytes_arg(b"ABC".as_ptr(), 3, 4), 0);
        let _ignored = coblang_rt_m12_series_end();
        let mut out_p: *const u8 = ptr::null();
        let mut out_l: i64 = 0;
        let _ignored = coblang_rt_m12_eval_bytes(&raw mut out_p, &raw mut out_l);

        // `recycle_frame_args`: >4096-byte buffer AND >8 small buffers:
        let big5k = vec![b'A'; 5000];
        let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::Max.to_abi_code()), 0);
        assert_eq!(
            coblang_rt_m12_push_bytes_arg(big5k.as_ptr(), big5k.len(), 0),
            0
        );
        let _ignored = coblang_rt_m12_eval_bytes(&raw mut out_p, &raw mut out_l);

        let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::Max.to_abi_code()), 0);
        for _ in 0..10 {
            assert_eq!(coblang_rt_m12_push_bytes_arg(b"XY".as_ptr(), 2, 0), 0);
        }
        let _ignored = coblang_rt_m12_eval_bytes(&raw mut out_p, &raw mut out_l);

        // `decimal_to_i64` with non-zero scale (`20260101.5`):
        let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::IntegerOfDate.to_abi_code()), 0);
        if let Ok(d) = coblang_decimal::FixedDecimal::parse_str("20260101.5") {
            with_global_runtime(|rt| rt.decimal_stack_mut().push_decimal(d));
        }
        let _ignored = coblang_rt_m12_pop_dec_arg();
        let _ignored = coblang_rt_m12_eval_to_dec();
        with_global_runtime(|rt| {
            let _ignored = rt.decimal_stack_mut().pop_decimal();
        });

        // Custom collation on `Ord` (multi-byte), `Char` (out-of-range + valid), `StandardCompare`, `OrdMax`/`OrdMin`:
        exercise_m12_custom_collation(&ranks, &raw mut out_p, &raw mut out_l);
    }

    exercise_m13_probe_dump_prof_and_trace();
    core::hint::black_box(Ok(()))
}

/// Exercises `CBL_OC_DUMP`, `POSIX-*` UDF/builtin dispatchers, `epoch_secs_to_tm_i32s`,
/// `CBL_*_FILE` big-endian/warning branches, and `CBL_EXIT_PROC` active self-query.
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
    reason = "Exercises `cob_builtins_abi` C-ABI and `try_dispatch_builtin_with_meta` entrypoints."
)]
fn builtins_oc_dump_posix_prototypes_and_cbl_file_branches() -> Result<()> {
    let _g = acquire_clean_guard();
    let dir = make_scratch_dir("builtins")?;

    // 1. `CBL_OC_DUMP` direct and dispatched:
    let dump_bytes: [u8; 20] = *b"Hello World!\x00\x7f\x01 ABC ";
    // SAFETY: Valid slice and null/zero-len cases for `CBL_OC_DUMP`.
    unsafe {
        assert_eq!(cob_builtins_abi::CBL_OC_DUMP(ptr::null(), 8), 0);
        assert_eq!(cob_builtins_abi::CBL_OC_DUMP(dump_bytes.as_ptr(), 0), 0);
        assert_eq!(
            cob_builtins_abi::CBL_OC_DUMP(dump_bytes.as_ptr(), dump_bytes.len()),
            0
        );
        init_runtime_with_env_overrides(&[], &[("OC_DUMP_SPC", "N")]);
        assert_eq!(
            cob_builtins_abi::try_dispatch_builtin_with_meta(
                "CBL_OC_DUMP",
                &[dump_bytes.as_ptr().addr(), 4],
                &[20, 0],
                &[0, 0],
            ),
            Some(0)
        );
        assert_eq!(
            cob_builtins_abi::try_dispatch_builtin_with_meta(
                "CBL_OC_DUMP",
                &[dump_bytes.as_ptr().addr(), 0],
                &[20, 0],
                &[0, 0],
            ),
            Some(0)
        );
    }

    exercise_posix_udf_and_errno_builtins(&dir)?;
    exercise_cbl_file_warnings_and_big_endian(&dir);
    exercise_builtin_file_dispatch_and_exit_proc(&dir)?;
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `CBL_OC_ROLLBACK`, `FH--FCD` / `FH--KEYDEF` sync, `WireKeyCollationOverride`,
/// `COB_SEQ_CONCAT_NAME`, `MicroFocus` extended status/lock rules, `GcIsam` `START <`, and `EXTFH` close.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn fileio_rollback_fcdreg_mf_gc_isam_and_extfh_gaps() -> Result<()> {
    let _g = acquire_clean_guard();
    let dir = make_scratch_dir("fileio")?;

    exercise_fileio_rollback_closed_and_multi(&dir);
    exercise_fileio_fcd_keydef_overrides(&dir);
    exercise_fileio_collation_overrides(&dir);
    exercise_fileio_concat_optional_and_cob_file_path(&dir)?;
    exercise_fileio_mf_and_gc_isam_branches(&dir);
    exercise_fileio_extfh_close_mismatch_and_stdin(&dir);

    close_all_open_connectors();
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}
