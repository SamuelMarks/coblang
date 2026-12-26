//! Split test slice `fileio_sort_teardown_and_guards` for `fileio_sort_abi_suite`.

use super::*;

/// Covers null/invalid wire pointers across all `coblang_rt_file_*` entrypoints, devices, sharing modes, lock contention (`"61"`), and `"02"` duplicates.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn fileio_abi_bad_pointers_devices_locks_and_duplicates() -> Result<()> {
    let (dir, _guard) = fresh_dir("edge")?;
    let mut st = *b"00";
    let mut buf = [0_u8; 8];
    check_fileio_null_and_malformed_specs();
    check_fileio_sharing_and_lock_contention(&dir);

    let p_dup = dir.join("dup02.idx");
    let mut dup_spec = base_spec(
        9,
        3,
        HirFileOrganization::Indexed,
        p_dup.to_str().unwrap_or("dup02.idx"),
    );
    dup_spec.identity = WireConnectorIdentity::External(String::from("EXT-DUP02"));
    dup_spec.lock_mode = HirFileLockMode::Manual;
    dup_spec.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 4,
    }];
    dup_spec.alternate_keys = vec![WireAltKey {
        segments: vec![HirKeySegment {
            offset: 4,
            length: 4,
        }],
        duplicates: HirDuplicateKeyPolicy::WithDuplicates,
        suppression: Some(HirAltKeySuppression::WhenAllByte(b'*')),
    }];
    let dsb = encode_file_connector_spec(&dup_spec);
    check_fileio_dup02_writes(&dsb);

    // SAFETY: Valid local slices/buffers.
    unsafe {
        let _ignored = coblang_rt_file_open(
            dsb.as_ptr(),
            dsb.len(),
            ptr::null(),
            0,
            2,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_read(
            dsb.as_ptr(),
            dsb.len(),
            buf.as_mut_ptr(),
            8,
            0,
            0,
            ptr::null(),
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_delete(
            dsb.as_ptr(),
            dsb.len(),
            buf.as_ptr(),
            8,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"00");
        let _ignored = coblang_rt_file_close(dsb.as_ptr(), dsb.len(), 0, st.as_mut_ptr(), 0);
    }

    close_all_open_connectors();
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises worker-thread `FILEIO_STATE` thread-local initialization and destructor teardown.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn fileio_thread_local_teardown_runs_cleanly() -> Result<()> {
    let _guard = lock_abi_test();
    let handle = std::thread::spawn(|| {
        close_all_open_connectors();
    });
    assert!(handle.join().is_ok());
    core::hint::black_box(Ok(()))
}

/// Exercises `opt_code == 7` (`SortUsing`) on `coblang_rt_file_open` for a missing input file.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn sort_using_missing_file_open_coverage() -> Result<()> {
    let _guard = lock_abi_test();
    let missing_spec = base_spec(
        777,
        1,
        HirFileOrganization::Sequential,
        "/nonexistent/coblang_sort_using_missing.dat",
    );
    let ms_bytes = encode_file_connector_spec(&missing_spec);
    // SAFETY: `ms_bytes` is a valid serialized `FileConnectorWireSpec` buffer.
    unsafe {
        let rc_no_decl = coblang_rt_file_open(
            ms_bytes.as_ptr(),
            ms_bytes.len(),
            ptr::null(),
            0,
            0,
            7,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            0,
        );
        assert_ne!(rc_no_decl, POST_IO_FATAL_ABORT);
        let rc_decl = coblang_rt_file_open(
            ms_bytes.as_ptr(),
            ms_bytes.len(),
            ptr::null(),
            0,
            0,
            7,
            1,
            0,
            0,
            0,
            ptr::null_mut(),
            0,
        );
        assert_ne!(rc_decl, POST_IO_FATAL_ABORT);
    }
    close_all_open_connectors();
    core::hint::black_box(Ok(()))
}

/// Exercises `-fcallfh` routing across `RELATIVE` (`Sequential` & `Dynamic`), `SEQUENTIAL` advancing `WRITE`s,
/// and custom [`custom_keep_open_callfh`] callback registration.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn callfh_extfh_and_custom_callback_all_verbs_coverage() -> Result<()> {
    use coblang_rt::fileio_abi::test_support::set_callfh_to_extfh;

    let (dir, _guard) = fresh_dir("callfh-all")?;
    set_rt_env_fio("COB_TRACE_IO", "1");
    set_rt_env_fio("COB_TRACE_FILE", &dir.join("trace.log").to_string_lossy());
    set_callfh_to_extfh(true);
    exercise_callfh_indexed_verbs(&dir);

    let seq_path = dir.join("cfh_seq.dat");
    let mut seq_spec = base_spec(
        802,
        1,
        HirFileOrganization::Sequential,
        &seq_path.to_string_lossy(),
    );
    seq_spec.assign = WireAssignKind::ExternalEnv(String::from("CFHSEQ"));
    set_rt_env_fio("DD_CFHSEQ", &seq_path.to_string_lossy());
    let ssb = encode_file_connector_spec(&seq_spec);
    let mut st = *b"00";

    // SAFETY: `ssb` and `st` remain valid throughout.
    unsafe {
        // Sequential advancing `WRITE`s (`adv_kind` 0..=4) + failed write when closed.
        let _ignored = coblang_rt_file_write(
            ssb.as_ptr(),
            ssb.len(),
            b"CLOSEDWR".as_ptr(),
            8,
            0,
            0,
            0,
            1,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_open(
            ssb.as_ptr(),
            ssb.len(),
            ptr::null(),
            0,
            1,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        for adv in 0..=4 {
            let _ignored = coblang_rt_file_write(
                ssb.as_ptr(),
                ssb.len(),
                b"ADVLINE1".as_ptr(),
                8,
                adv,
                1,
                0,
                1,
                0,
                st.as_mut_ptr(),
                0,
            );
        }
        let _ignored = coblang_rt_file_close(ssb.as_ptr(), ssb.len(), 0, st.as_mut_ptr(), 1);
    }

    exercise_callfh_relative_and_custom_cb(&dir);
    set_rt_env_fio("COB_TRACE_IO", "0");
    close_all_open_connectors();
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Covers Phase 7 `coblang_rt_sort_pump_using_connector`, `coblang_rt_sort_drain_giving_connector`,
/// `peek_wire_registry_key` malformed inputs, and `coblang_rt_m13_set_stmt_loc` fast-path states.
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
    reason = "Direct C-ABI test harness calls for Phase 7 bulk sort/fileio entrypoints."
)]
fn phase7_bulk_sort_io_registry_and_stmt_loc_abi_coverage() -> Result<()> {
    let (dir, _g) = fresh_dir("phase7-bulk")?;
    reset_all_sort_sessions();
    close_all_open_connectors();
    set_suppress_fatal_exit_for_tests(true);
    coblang_rt::m13_abi::reset_m13_state();

    // 1. coblang_rt_m13_set_stmt_loc: unarmed empty -> armed -> loc_len==0 && stmt_len>0 -> armed empty clear!
    // SAFETY: Null pointers with zero lengths and valid static byte slices satisfy preconditions.
    unsafe {
        assert_eq!(
            coblang_rt::coblang_rt_m13_set_stmt_loc(ptr::null(), 0, ptr::null(), 0),
            0
        );
        let loc_bytes = b"MAIN; P1; 12\tprog.cob";
        assert_eq!(
            coblang_rt::coblang_rt_m13_set_stmt_loc(
                loc_bytes.as_ptr(),
                loc_bytes.len(),
                b"READ".as_ptr(),
                4
            ),
            0
        );
        assert_eq!(
            coblang_rt::coblang_rt_m13_set_stmt_loc(ptr::null(), 0, b"WRITE".as_ptr(), 5),
            0
        );
        assert_eq!(
            coblang_rt::coblang_rt_m13_set_stmt_loc(ptr::null(), 0, ptr::null(), 0),
            0
        );
    }

    // 2. Malformed wire specs for `peek_wire_registry_key` + `UnitOwned::to_diag_string` + `mark_tx_connector_dirty`.
    exercise_phase7_wire_keys_and_tx_dirty(&dir);

    // 3. Bulk pump & drain pointer guards, empty stack, `sort_return_val != 0`, and full lifecycle matrix.
    exercise_phase7_bulk_pump_and_drain_guards(&dir);
    exercise_phase7_bulk_pump_and_drain_lifecycles(&dir)?;

    set_suppress_fatal_exit_for_tests(false);
    reset_all_sort_sessions();
    close_all_open_connectors();
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies parameterized `linux_fcntl_setlk_cmd` for both 32-bit `ILP32` (`F_SETLK64 = 13`) and 64-bit `LP64` (`F_SETLK = 6`).
///
/// # Panics
///
/// Panics if `linux_fcntl_setlk_cmd` does not return the expected `fcntl` command integer.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn linux_fcntl_setlk_cmd_covers_32bit_and_64bit() -> Result<()> {
    assert_eq!(
        coblang_rt::fileio_abi::linux_fcntl_setlk_cmd(coblang_common::PointerByteWidth::Bytes4),
        13
    );
    assert_eq!(
        coblang_rt::fileio_abi::linux_fcntl_setlk_cmd(coblang_common::PointerByteWidth::Bytes8),
        6
    );
    core::hint::black_box(Ok(()))
}
