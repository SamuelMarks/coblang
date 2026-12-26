//! Split test slice `track10f_dynamic_assign` for `track_10f_fileio_abi_suite`.

use super::*;

/// Exercises null/corrupt wire guards, staging registers, declarative re-entrancy, and status descriptions.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn abi_null_guards_staging_declaratives_and_status_descriptions() -> Result<()> {
    let _g = lock_clean();
    register_fileio_builtin_symbols();
    exercise_builtin_thunks();

    assert_eq!(coblang_rt_decl_enter(1, 10), 1);
    assert_eq!(coblang_rt_decl_enter(1, 10), 0);
    assert_eq!(coblang_rt_decl_leave(1, 10), 0);
    assert_eq!(coblang_rt_file_last_rec_len(), -1);
    assert_eq!(coblang_rt_file_last_rel_key(), -1);
    assert_eq!(coblang_rt_file_last_linage_counter(), -1);

    for raw in [
        *b"10", *b"14", *b"21", *b"22", *b"23", *b"24", *b"30", *b"31", *b"34", *b"35", *b"37",
        *b"38", *b"41", *b"42", *b"43", *b"44", *b"46", *b"47", *b"48", *b"49", *b"61", *b"91",
        *b"99",
    ] {
        let code = make_status_code(raw);
        assert_ne!(status_description(code), "");
    }

    let bad_wire = b"BAD!";
    let mut rec = [b'A'; 8];
    let mut st = [0_u8; 2];
    assert_eq!(file_set_linage(None, (0, 0, 0, 0)), 0);
    assert_eq!(file_set_linage(None, (10, 0, 0, 0)), 0);
    assert_eq!(file_set_linage(Some(bad_wire), (10, 0, 0, 0)), 0);

    for wire_opt in [None, Some(bad_wire.as_slice())] {
        assert_eq!(
            file_open(wire_opt, None, (0, 0), (0, 0, 0, 0), None, 0),
            POST_IO_FATAL_ABORT
        );
        assert_eq!(file_close(wire_opt, 0, None, 0), POST_IO_FATAL_ABORT);
        assert_eq!(
            file_read(
                wire_opt,
                Some(&mut rec),
                0,
                (0, 0, 0),
                None,
                (0, 0, 0),
                None
            ),
            POST_IO_FATAL_ABORT
        );
        assert_eq!(
            file_write(wire_opt, Some(&rec), (0, 0), (0, 0, 0), None, 0),
            POST_IO_FATAL_ABORT
        );
        assert_eq!(
            file_rewrite(wire_opt, Some(&rec), 0, 0, None, 0),
            POST_IO_FATAL_ABORT
        );
        assert_eq!(
            file_delete(wire_opt, Some(&rec), 0, 0, None, 0),
            POST_IO_FATAL_ABORT
        );
        assert_eq!(
            file_delete_physical(wire_opt, None, 0, None, 0),
            POST_IO_FATAL_ABORT
        );
        assert_eq!(
            file_start(wire_opt, Some(&rec), (0, 0, 0), None, 0, (0, 0), None),
            POST_IO_FATAL_ABORT
        );
        assert_eq!(file_unlock(wire_opt, None, 0), POST_IO_FATAL_ABORT);
    }
    assert_eq!(
        file_read(
            Some(bad_wire),
            None,
            4,
            (0, 0, 0),
            None,
            (0, 0, 0),
            Some(&mut st),
        ),
        POST_IO_FATAL_ABORT
    );
    assert_eq!(
        file_write(Some(bad_wire), None, (0, 0), (0, 0, 0), None, 0),
        POST_IO_FATAL_ABORT
    );
    assert_eq!(
        file_rewrite(Some(bad_wire), None, 0, 0, None, 0),
        POST_IO_FATAL_ABORT
    );

    exercise_invalid_seq_and_bounds_specs();
    exercise_invalid_key_specs();
    core::hint::black_box(Ok(()))
}

/// Exercises `Sequential` `LINAGE`, advancing modes, `write_report_line`, `COB_SYNC`, and `LockSharingMode`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn abi_sequential_linage_advancing_report_and_sync() -> Result<()> {
    let _g = lock_clean();
    let dir = make_test_dir("seq");
    let seq_path = dir.join("seq1.dat");
    let mut sp = base_spec(
        (1, 0),
        "FSEQ",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(seq_path.to_string_lossy().into_owned()),
        6,
    );
    sp.optionality = HirFileOptionality::Optional;
    sp.print_mode = HirPrintAdvancingMode::LineAdvancing;
    let wire = enc_default(&sp);
    let mut st = [0_u8; 2];

    assert_eq!(
        file_open(Some(&wire), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(&st, b"05");
    assert_eq!(
        file_open(Some(&wire), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(&st, b"41");
    assert_eq!(
        file_close(Some(&wire), 3, Some(&mut st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(
        file_close(Some(&wire), 0, Some(&mut st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(
        file_close(Some(&wire), 0, Some(&mut st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(&st, b"42");

    assert_eq!(
        file_open(Some(&wire), None, (1, 1), (4, 9, 0, 0), Some(&mut st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(&st, b"30");

    exercise_seq_linage_and_report_writes(&wire, &mut st);
    exercise_seq_varying_sharing_and_sync(&dir);
    exercise_seq_advancing_and_root_stem(&dir);
    core::hint::black_box(Ok(()))
}

/// Exercises `LineSequential`, `ASSIGN` variants, `UnsetImplicit`, concatenation, and standard streams.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn abi_line_sequential_assign_concat_and_streams() -> Result<()> {
    let _g = lock_clean();
    let dir = make_test_dir("ls");
    let ls_path = dir.join("ls.txt");
    let mut sp = base_spec(
        (2, 0),
        "FLS",
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(ls_path.to_string_lossy().into_owned()),
        8,
    );
    sp.print_mode = HirPrintAdvancingMode::LineAdvancing;
    let mf_ext = FileConnectorWireExt {
        dialect: FileDialectProfile::MicroFocus,
        primary_apply_collation: true,
        ..FileConnectorWireExt::default()
    };
    let mf_wire = encode_file_connector_spec_with_ext(&sp, &mf_ext);
    let mut st = [0_u8; 2];

    set_rt_env("COB_SYNC", "1");
    assert_eq!(file_set_linage(Some(&mf_wire), (5, 0, 0, 0)), 0);
    let _ignored = file_open(Some(&mf_wire), None, (1, 0), (5, 0, 0, 0), Some(&mut st), 0);
    write_report_line("FLS", b"RPT1", 2, 1);
    write_report_line("FLS", b"RPT2", 2, 2);
    write_report_line("FLS", b"RPT3", 4, 1);
    let _ignored = file_write(
        Some(&mf_wire),
        Some(b"LINEA   "),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_write(
        Some(&mf_wire),
        Some(b"LINEB   "),
        (2, 1),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&mf_wire), 0, Some(&mut st), 0);

    set_rt_env("COB_LS_SPLIT", "0");
    let _ignored = file_open(Some(&mf_wire), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let mut rbuf = [0_u8; 8];
    assert_eq!(
        file_read(
            Some(&mf_wire),
            Some(&mut rbuf),
            0,
            (1, 0, 0),
            None,
            (0, 0, 0),
            Some(&mut st)
        ),
        POST_IO_CONTINUE
    );
    assert_eq!(&st, b"47");
    let _ignored = file_read(
        Some(&mf_wire),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_rewrite(Some(&mf_wire), Some(b"RPTX    "), 0, 0, Some(&mut st), 0);
    let _ignored = file_close(Some(&mf_wire), 0, Some(&mut st), 0);
    unset_rt_env("COB_LS_SPLIT");

    set_rt_env("COB_LS_TRUNCATE", "1");
    let _ignored = file_open(Some(&mf_wire), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    while st != *b"10" {
        let _ignored = file_read(
            Some(&mf_wire),
            Some(&mut rbuf),
            0,
            (0, 0, 0),
            None,
            (0, 0, 0),
            Some(&mut st),
        );
    }
    assert_eq!(&st, b"10");
    let _ignored = file_close(Some(&mf_wire), 0, Some(&mut st), 0);
    unset_rt_env("COB_LS_TRUNCATE");
    unset_rt_env("COB_SYNC");

    exercise_assign_devices_and_dynamic(&dir);
    exercise_concat_and_pipes(&dir);
    core::hint::black_box(Ok(()))
}

/// Exercises `Relative` and `Indexed` verbs, collations, sparse keys, locks, and disk corruption.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn abi_relative_and_indexed_verbs_collation_locks_and_corruption() -> Result<()> {
    let _g = lock_clean();
    let dir = make_test_dir("rel_ix");
    exercise_relative_connector(&dir);
    exercise_indexed_connector(&dir);
    exercise_indexed_seq_and_corruption(&dir);
    exercise_indexed_permissions_and_flock(&dir);
    core::hint::black_box(Ok(()))
}

/// Exercises `DELETE FILE`, post-I/O `DECLARATIVES`, fatal abort (`fork`), `COMMIT`/`ROLLBACK`, and `COB_TRACE_IO`.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn abi_delete_physical_post_io_declaratives_fatal_tx_and_trace() -> Result<()> {
    let _g = lock_clean();
    let dir = make_test_dir("post_tx");
    exercise_delete_physical_dialects(&dir);
    exercise_post_io_declaratives_and_clauses(&dir);
    exercise_implicit_close_and_fatal(&dir);
    exercise_transactions_and_trace(&dir);
    core::hint::black_box(Ok(()))
}

///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[cfg(windows)]
/// Isolated child-process worker exercising `coblang_rt_file_fatal_abort` with `suppress = false` on Windows.
#[test]
#[ignore = "invoked via --ignored subprocess by run_forked_fatal_abort on Windows"]
fn isolated_windows_fatal_abort_worker() -> Result<()> {
    set_suppress_fatal_exit_for_tests(false);
    let _ignored = file_fatal_abort(None);
    core::hint::black_box(Ok(()))
}

/// Exercises `CBL_*_VFILE*` and `EXTFH` (`FCD2`/`FCD3`/`KDB`, `GetInfo`, `DeleteFile`, and all session ops).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn abi_vfile_and_extfh_fcd2_fcd3_complete_matrix() -> Result<()> {
    let _g = lock_clean();
    let dir = make_test_dir("extfh");

    let mut hid: u16 = 0;
    let mut vst = [0_u8; 2];
    assert_eq!(vfile_open(None, Some(&mut vst)), -1);
    assert_eq!(vfile_open(Some(&mut hid), None), -1);
    assert_eq!(vfile_open(Some(&mut hid), Some(&mut vst)), 0);
    assert_eq!(vfile_write(true, u32::from(hid), 0, None, 4), -1);
    assert_eq!(vfile_write(true, u32::from(hid), 0, None, 0), 0);
    assert_eq!(vfile_write(false, u32::from(hid), 0, Some(b"ABCD"), 0), 0);
    assert_eq!(vfile_write(true, u32::from(hid), 4, Some(b"EFGH"), 0), 0);
    enter_module_and_arm_io_site("VMOD", "vf.cob", "P;7", "CALL");
    assert_eq!(
        vfile_write(false, 0, 0, Some(b"A"), 0),
        VFILE_HEAP_OUT_OF_BOUNDS
    );
    assert_eq!(
        vfile_write(false, 999, 0, Some(b"A"), 0),
        VFILE_HEAP_OUT_OF_BOUNDS
    );
    leave_module_and_clear_io_site();

    let mut rbuf = [0_u8; 4];
    assert_eq!(vfile_read(true, u32::from(hid), 0, None, 4), -1);
    assert_eq!(vfile_read(true, u32::from(hid), 0, None, 0), 0);
    assert_eq!(vfile_read(false, u32::from(hid), 0, Some(&mut rbuf), 0), 0);
    assert_eq!(&rbuf, b"ABCD");
    assert_eq!(vfile_read(true, u32::from(hid), 4, Some(&mut rbuf), 0), 0);
    assert_eq!(&rbuf, b"EFGH");
    assert_eq!(
        vfile_read(false, 999, 0, Some(&mut rbuf), 0),
        VFILE_HEAP_OUT_OF_BOUNDS
    );
    assert_eq!(CBL_CLOSE_VFILE(u32::from(hid)), 0);
    assert_eq!(CBL_CLOSE_VFILE(999), VFILE_HEAP_OUT_OF_BOUNDS);

    exercise_extfh_guards_and_isam(&dir)?;
    exercise_extfh_edge_cases(&dir);
    exercise_extfh_fcd2_orgs(&dir);
    Ok(())
}

/// Verifies Windows `cmd.exe` pipe command normalization, `.exe` local-command probing, and ISAM regular-file ancestor status `"30"`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn windows_pipe_normalization_and_isam_file_ancestor_coverage() -> Result<()> {
    use coblang_rt::fileio_abi::{
        has_file_ancestor, is_missing_local_command_with_probe,
        normalize_windows_pipe_command_with_probe,
    };

    let _g = lock_clean();
    assert_eq!(
        normalize_windows_pipe_command_with_probe("  sh ./provider ./in", &|_| false),
        "sh ./provider ./in"
    );
    assert_eq!(
        normalize_windows_pipe_command_with_probe("./prog    HELLO", &|p| {
            p == Path::new(r".\prog")
        }),
        r".\prog    HELLO"
    );
    assert_eq!(
        normalize_windows_pipe_command_with_probe("./prog    HELLO", &|p| {
            p == Path::new(r".\prog.exe")
        }),
        r".\prog.exe    HELLO"
    );
    assert_eq!(
        normalize_windows_pipe_command_with_probe("./missing", &|_| false),
        r".\missing"
    );

    assert!(is_missing_local_command_with_probe("   ", &|_| true));
    assert!(!is_missing_local_command_with_probe("sh ./p", &|_| false));
    assert!(!is_missing_local_command_with_probe("./prog ECHO", &|p| {
        p == Path::new("./prog")
    }));
    assert!(!is_missing_local_command_with_probe("./prog ECHO", &|p| {
        p == Path::new("./prog.exe")
    }));
    assert!(is_missing_local_command_with_probe(
        "./missing ECHO",
        &|_| false
    ));

    let dir = std::env::temp_dir().join(format!("coblang-10f-fanc-{}", std::process::id()));
    let _ignored = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    let regular_parent = dir.join("nosubhere");
    let nested_isam = regular_parent.join("MYFILE0");
    assert!(!has_file_ancestor(&nested_isam));
    fs::write(&regular_parent, b"Test\n")?;
    assert!(has_file_ancestor(&nested_isam));

    let mut sp_ix = base_spec(
        (91, 0),
        "FILE0",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(nested_isam.to_string_lossy().into_owned()),
        10,
    );
    sp_ix.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 10,
    }];
    let mut st = [0_u8; 2];
    let _ignored = file_open(
        Some(&enc_default(&sp_ix)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        INLINE_FLAG_HAS_ON,
    );
    assert_eq!(&st, b"30");
    close_all_open_connectors();
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}
