//! Shared test helper functions `helpers_ext_2` for `track_10f_fileio_abi_suite`.

use super::*;

/// Exercises missing parent directory (`"35"`), OS `0o000` permission errors, and external `flock` (`"61"`).
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_indexed_permissions_and_flock(dir: &Path) {
    let mut st = [0_u8; 2];
    let sp_nf = base_spec(
        (5, 6),
        "FNFD",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(dir.join("no_sub/f.idx").to_string_lossy().into_owned()),
        8,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_nf)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"35");

    let sp_miss_req = base_spec(
        (5, 11),
        "FMREQ",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(dir.join("missing_req.idx").to_string_lossy().into_owned()),
        8,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_miss_req)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"35");

    let p_excl = dir.join("excl_new.idx");
    let mut sp_ex1 = base_spec(
        (5, 12),
        "FEX1",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(p_excl.to_string_lossy().into_owned()),
        8,
    );
    sp_ex1.lock_mode = HirFileLockMode::Exclusive;
    let w_ex1 = enc_default(&sp_ex1);
    let _ignored = file_open(Some(&w_ex1), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    assert_eq!(&st, b"00");
    let _ignored = fs::remove_file(&p_excl);
    let mut sp_ex2 = sp_ex1;
    sp_ex2.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 5,
        owner_fc: 13,
    };
    let _ignored = file_open(
        Some(&enc_default(&sp_ex2)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"61");
    let _ignored = file_close(Some(&w_ex1), 0, Some(&mut st), 0);

    let ro_dir = dir.join("ro_isam_dir");
    let _ignored = fs::create_dir_all(&ro_dir);
    set_test_path_mode(&ro_dir, 0o500);
    let sp_ro_ix = base_spec(
        (5, 14),
        "FROIX",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(ro_dir.join("new.idx").to_string_lossy().into_owned()),
        8,
    );
    let w_ro_ix = enc_default(&sp_ro_ix);
    let _ignored = file_open(Some(&w_ro_ix), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_close(Some(&w_ro_ix), 0, Some(&mut st), 0);
    set_test_path_mode(&ro_dir, 0o700);
    exercise_os_perm_and_advisory_flock(dir);
}

/// Exercises OS `0o000` file permissions and external advisory `flock` contention (`"61"`).
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_os_perm_and_advisory_flock(dir: &Path) {
    let mut st = [0_u8; 2];
    let p_perm = dir.join("noperm.idx");
    let _ignored = fs::write(&p_perm, b"x");
    set_test_path_mode(&p_perm, 0o000);
    let sp_pm = base_spec(
        (5, 7),
        "FPRM",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(p_perm.to_string_lossy().into_owned()),
        8,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_pm)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_pm)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    let sp_seq_pm = base_spec(
        (5, 8),
        "FSPRM",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(p_perm.to_string_lossy().into_owned()),
        4,
    );
    #[cfg(not(windows))]
    {
        let _ignored = file_open(
            Some(&enc_default(&sp_seq_pm)),
            None,
            (0, 0),
            (0, 0, 0, 0),
            Some(&mut st),
            0,
        );
        assert_eq!(&st, b"37");
    }
    set_test_path_mode(&p_perm, 0o600);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        let excl_res = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&p_perm);
        assert!(excl_res.is_ok());
        let _ignored = file_open(
            Some(&enc_default(&sp_seq_pm)),
            None,
            (0, 0),
            (0, 0, 0, 0),
            Some(&mut st),
            0,
        );
        assert_eq!(&st, b"37");
        let _ignored = file_open(
            Some(&enc_default(&sp_pm)),
            None,
            (0, 0),
            (0, 0, 0, 0),
            Some(&mut st),
            0,
        );
        assert_eq!(&st, b"37");
        drop(excl_res);
    }

    let p_flk = dir.join("flock.dat");
    let _ignored = fs::write(&p_flk, b"1234");
    let sp_flk = base_spec(
        (5, 9),
        "FFLK",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(p_flk.to_string_lossy().into_owned()),
        4,
    );
    if let Some(held) = acquire_flock_for_test(&p_flk, true) {
        let _ignored = file_open(
            Some(&enc_default(&sp_flk)),
            None,
            (0, 3),
            (0, 0, 0, 0),
            Some(&mut st),
            0,
        );
        assert_eq!(&st, b"61");
        let _ignored = file_delete_physical(Some(&enc_default(&sp_flk)), None, 0, Some(&mut st), 0);
        assert_eq!(&st, b"61");
        release_flock_for_test(held);
    }
}

/// Exercises `DELETE FILE` across `GnuCOBOL`, Micro Focus, and ISO dialects, plus directory/pipe/dynamic paths.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_delete_physical_dialects(dir: &Path) {
    let mut st = [0_u8; 2];
    let p_del = dir.join("del1.dat");
    let _ignored = fs::write(&p_del, b"ABCD");
    let sp = base_spec(
        (6, 0),
        "FDEL",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(p_del.to_string_lossy().into_owned()),
        4,
    );
    let w_gnu = enc_default(&sp);

    let _ignored = file_open(Some(&w_gnu), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_delete_physical(Some(&w_gnu), None, 0, Some(&mut st), 0);
    assert_eq!(&st, b"41");

    let mut sp2 = sp.clone();
    sp2.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 6,
        owner_fc: 1,
    };
    let _ignored = file_delete_physical(Some(&enc_default(&sp2)), None, 0, Some(&mut st), 0);
    let _ignored = file_close(Some(&w_gnu), 0, Some(&mut st), 0);

    assert_eq!(
        file_delete_physical(
            Some(&w_gnu),
            None,
            INLINE_FLAG_HAS_ON | INLINE_FLAG_HAS_NOT_ON,
            Some(&mut st),
            0,
        ),
        POST_IO_FIRE_NOT_INVALID_KEY
    );
    let _ignored = fs::write(&p_del, b"ABCD");
    assert_eq!(
        file_delete_physical(Some(&w_gnu), None, INLINE_FLAG_HAS_ON, Some(&mut st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(
        file_delete_physical(Some(&w_gnu), None, INLINE_FLAG_HAS_ON, Some(&mut st), 0),
        POST_IO_FIRE_INVALID_KEY
    );
    assert_eq!(
        file_delete_physical(Some(&w_gnu), None, 0, None, 0),
        POST_IO_CONTINUE
    );

    let mut sp_mf = sp;
    sp_mf.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 6,
        owner_fc: 2,
    };
    let w_mf = encode_file_connector_spec_with_ext(
        &sp_mf,
        &FileConnectorWireExt {
            dialect: FileDialectProfile::MicroFocus,
            ..FileConnectorWireExt::default()
        },
    );
    assert_eq!(
        file_delete_physical(Some(&w_mf), None, 0, Some(&mut st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(st, [b'9', 13]);

    let sp_dir = base_spec(
        (6, 4),
        "FDIR",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(dir.to_string_lossy().into_owned()),
        4,
    );
    let _ignored = file_delete_physical(Some(&enc_default(&sp_dir)), None, 0, Some(&mut st), 0);
    assert_eq!(&st, b"37");

    let sp_pipe = base_spec(
        (6, 5),
        "FDPIPE",
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(String::from("< echo x")),
        4,
    );
    let _ignored = file_delete_physical(Some(&enc_default(&sp_pipe)), None, 0, Some(&mut st), 0);
    assert_eq!(&st, b"37");
    let sp_out_cmd = base_spec(
        (6, 7),
        "FDWPIPE",
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(String::from("> true")),
        4,
    );
    let _ignored = file_delete_physical(Some(&enc_default(&sp_out_cmd)), None, 0, Some(&mut st), 0);
    assert_eq!(&st, b"37");

    let sp_dyn = base_spec(
        (6, 6),
        "FDDYN",
        HirFileOrganization::LineSequential,
        WireAssignKind::DynamicBuffer,
        4,
    );
    let w_dd = enc_default(&sp_dyn);
    let _ignored = file_delete_physical(Some(&w_dd), None, 0, Some(&mut st), 0);
    let _ignored = file_delete_physical(Some(&w_dd), Some(b""), 0, Some(&mut st), 0);
    let _ignored = file_delete_physical(Some(&w_dd), Some(b"nope.txt"), 0, Some(&mut st), 0);
}

/// Exercises `ISO` `DELETE FILE`, `SORT USING` (`opt_code = 7`), all 5 `DECL_MASK_*` arms, and `AT END`.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_post_io_declaratives_and_clauses(dir: &Path) {
    let mut st = [0_u8; 2];
    let sp_iso = base_spec(
        (6, 3),
        "FISO",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(dir.join("iso_miss.dat").to_string_lossy().into_owned()),
        4,
    );
    let w_iso = encode_file_connector_spec_with_ext(
        &sp_iso,
        &FileConnectorWireExt {
            dialect: FileDialectProfile::IsoStandard,
            ..FileConnectorWireExt::default()
        },
    );
    assert_eq!(
        file_delete_physical(Some(&w_iso), None, 0, None, DECL_MASK_FILE),
        POST_IO_INVOKE_DECL_FILE
    );
    assert_eq!(
        file_delete_physical(Some(&w_iso), None, 0, Some(&mut st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(
        file_delete_physical(Some(&w_iso), None, 0, None, 0),
        POST_IO_FATAL_ABORT
    );

    let mut sp_iso_opt = sp_iso;
    sp_iso_opt.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 6,
        owner_fc: 21,
    };
    sp_iso_opt.optionality = HirFileOptionality::Optional;
    let w_iso_opt = encode_file_connector_spec_with_ext(
        &sp_iso_opt,
        &FileConnectorWireExt {
            dialect: FileDialectProfile::IsoStandard,
            ..FileConnectorWireExt::default()
        },
    );
    let _ignored = file_delete_physical(Some(&w_iso_opt), None, 0, Some(&mut st), 0);
    assert_eq!(&st, b"05");

    assert_eq!(
        file_open(Some(&w_iso), None, (0, 7), (0, 0, 0, 0), None, 0),
        POST_IO_FIRE_AT_END
    );
    assert_eq!(
        file_open(
            Some(&w_iso),
            None,
            (0, 7),
            (0, 0, 0, 0),
            None,
            DECL_MASK_INPUT
        ),
        POST_IO_INVOKE_DECL_INPUT
    );
    for (mcode, dmask, expected) in [
        (0, DECL_MASK_INPUT, POST_IO_INVOKE_DECL_INPUT),
        (1, DECL_MASK_OUTPUT, POST_IO_INVOKE_DECL_OUTPUT),
        (2, DECL_MASK_IO, POST_IO_INVOKE_DECL_IO),
        (3, DECL_MASK_EXTEND, POST_IO_INVOKE_DECL_EXTEND),
    ] {
        let sp_m = base_spec(
            (6, 10 + u32::try_from(mcode).unwrap_or(0)),
            "FM",
            HirFileOrganization::Sequential,
            WireAssignKind::Literal(dir.join("no_dir/x.dat").to_string_lossy().into_owned()),
            4,
        );
        assert_eq!(
            file_open(
                Some(&enc_default(&sp_m)),
                None,
                (mcode, 0),
                (0, 0, 0, 0),
                None,
                dmask,
            ),
            expected
        );
    }
    exercise_post_io_at_end_and_lock_delete(dir);
}

/// Exercises `SORT USING` (`opt_code = 7`), `AT END` / `NOT AT END`, and `CLOSE WITH LOCK` before `DELETE FILE`.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_post_io_at_end_and_lock_delete(dir: &Path) {
    let mut st = [0_u8; 2];
    let p_at = dir.join("atend.dat");
    let _ignored = fs::write(&p_at, b"1234");
    let sp_at = base_spec(
        (6, 20),
        "FAT",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(p_at.to_string_lossy().into_owned()),
        4,
    );
    let w_at = enc_default(&sp_at);
    let _ignored = file_open(Some(&w_at), None, (0, 7), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_close(Some(&w_at), 0, Some(&mut st), 0);
    let _ignored = file_open(Some(&w_at), None, (0, 0), (0, 0, 0, 0), None, 0);
    let mut rbuf = [0_u8; 4];
    assert_eq!(
        file_read(
            Some(&w_at),
            Some(&mut rbuf),
            0,
            (0, 0, 0),
            None,
            (0, INLINE_FLAG_HAS_NOT_ON, 0),
            None,
        ),
        POST_IO_FIRE_NOT_AT_END
    );
    assert_eq!(
        file_read(
            Some(&w_at),
            Some(&mut rbuf),
            0,
            (0, 0, 0),
            None,
            (0, INLINE_FLAG_HAS_ON, 0),
            None,
        ),
        POST_IO_FIRE_AT_END
    );
    let _ignored = file_close(Some(&w_at), 1, Some(&mut st), 0);
    let _ignored = file_delete_physical(Some(&w_at), None, 0, Some(&mut st), 0);
    assert_eq!(&st, b"38");
}

/// Exercises `implicit_close_warning`, `file_fatal_abort` (armed/unarmed), and `run_forked_fatal_abort`.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_implicit_close_and_fatal(dir: &Path) {
    let mut st = [0_u8; 2];
    let sp_lit = base_spec(
        (0, 0),
        "FLIT",
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(dir.join("imp_lit.txt").to_string_lossy().into_owned()),
        4,
    );
    let w_lit = encode_file_connector_spec_with_ext(
        &sp_lit,
        &FileConnectorWireExt {
            has_source_location: true,
            primary_apply_collation: true,
            ..FileConnectorWireExt::default()
        },
    );
    let _ignored = file_open(Some(&w_lit), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);

    let sp_dyn = base_spec(
        (0, 1),
        "FDYN_IMP",
        HirFileOrganization::LineSequential,
        WireAssignKind::DynamicBuffer,
        4,
    );
    let p_d = dir.join("imp_dyn.txt");
    let _ignored = file_open(
        Some(&enc_default(&sp_dyn)),
        Some(p_d.to_string_lossy().as_bytes()),
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    let sp_disp = base_spec(
        (0, 2),
        "FDSP_IMP",
        HirFileOrganization::LineSequential,
        WireAssignKind::DisplayDevice,
        4,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_disp)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert!(!implicit_close_warning("prog.cob:12"));
    let _ignored = file_open(
        Some(&enc_default(&sp_dyn)),
        Some(b":CE:"),
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert!(!implicit_close_warning(""));

    let _ignored = file_open(Some(&w_lit), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_close(Some(&w_lit), 0, Some(&mut st), 0);
    enter_module_and_arm_io_site("MOD1", "prog.cob", "MAIN;42", "OPEN");
    exercise_internal_fallbacks("U:0:0");
    assert_eq!(file_fatal_abort(Some(&w_lit)), 1);
    leave_module_and_clear_io_site();

    let _ignored = file_close(Some(&w_lit), 0, Some(&mut st), 0);
    exercise_internal_fallbacks("U:0:0");
    enter_module_and_arm_io_site("MOD1", "prog.cob", "MAIN;42", "");
    assert_eq!(file_fatal_abort(None), 1);
    leave_module_and_clear_io_site();

    for (src, loc) in [
        ("prog.cob", "MAIN;0"),
        ("prog.cob", "MAIN;bad"),
        ("", "MAIN;10"),
    ] {
        let _ignored = file_close(Some(&w_lit), 0, Some(&mut st), 0);
        exercise_internal_fallbacks("U:0:0");
        enter_module_and_arm_io_site("MOD1", src, loc, "READ");
        assert_eq!(file_fatal_abort(None), 1);
        leave_module_and_clear_io_site();
    }
    exercise_internal_fallbacks("");
    assert_eq!(file_fatal_abort(None), 1);
    assert_eq!(file_fatal_abort(None), 1);
    assert_ne!(run_forked_fatal_abort(&w_lit), 0);
    set_suppress_fatal_exit_for_tests(true);
}

/// Exercises `COMMIT`/`ROLLBACK` across all 4 organizations and `COB_TRACE_IO` across all verbs.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_transactions_and_trace(dir: &Path) {
    let mut st = [0_u8; 2];
    for (idx, org) in [
        HirFileOrganization::Sequential,
        HirFileOrganization::LineSequential,
        HirFileOrganization::Relative,
        HirFileOrganization::Indexed,
    ]
    .into_iter()
    .enumerate()
    {
        let p = dir.join(format!("tx_{idx}.dat"));
        let mut sp = base_spec(
            (7, u32::try_from(idx).unwrap_or(0)),
            &format!("FTX{idx}"),
            org,
            WireAssignKind::Literal(p.to_string_lossy().into_owned()),
            8,
        );
        if org != HirFileOrganization::Sequential && org != HirFileOrganization::LineSequential {
            sp.access_mode = HirFileAccessMode::Dynamic;
        }
        if org == HirFileOrganization::Indexed {
            sp.primary_key_segments = vec![HirKeySegment {
                offset: 0,
                length: 4,
            }];
        }
        let w = enc_default(&sp);

        let _ignored = file_open(Some(&w), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
        let _ignored = file_write(
            Some(&w),
            Some(b"K001INIT"),
            (0, 0),
            (1, 0, 0),
            Some(&mut st),
            0,
        );
        assert_eq!(CBL_OC_ROLLBACK(), 0);
        let _ignored = file_close(Some(&w), 0, Some(&mut st), 0);

        let _ignored = file_open(Some(&w), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
        let _ignored = file_write(
            Some(&w),
            Some(b"K001BASE"),
            (0, 0),
            (1, 0, 0),
            Some(&mut st),
            0,
        );
        assert_eq!(CBL_OC_COMMIT(), 0);
        let _ignored = file_open(Some(&w), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
        let _ignored = file_close(Some(&w), 0, Some(&mut st), 0);

        let _ignored = file_open(Some(&w), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
        let _ignored = file_write(
            Some(&w),
            Some(b"K002TEMP"),
            (0, 0),
            (2, 0, 0),
            Some(&mut st),
            0,
        );
        assert_eq!(CBL_OC_ROLLBACK(), 0);
        let _ignored = file_close(Some(&w), 0, Some(&mut st), 0);
    }

    let p_norb = dir.join("norb.dat");
    set_rt_env("IO_FNORB", "no_rollback");
    let sp_nr = base_spec(
        (7, 9),
        "FNORB",
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(p_norb.to_string_lossy().into_owned()),
        4,
    );
    let w_nr = enc_default(&sp_nr);
    let _ignored = file_open(Some(&w_nr), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_nr),
        Some(b"KEEP"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(CBL_OC_COMMIT(), 0);
    unset_rt_env("IO_FNORB");
    let _ignored = file_write(
        Some(&w_nr),
        Some(b"NOCP"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    close_all_open_connectors();

    exercise_tx_rollback_open_modes(dir);
    exercise_io_tracing(dir);
}

/// Exercises `COMMIT` on `Input`/unlinked baselines and `ROLLBACK` across `Extend`, `Input`, and pipes.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_tx_rollback_open_modes(dir: &Path) {
    let mut st = [0_u8; 2];
    let sp_disp = base_spec(
        (7, 30),
        "FTX_DISP",
        HirFileOrganization::LineSequential,
        WireAssignKind::DisplayDevice,
        4,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_disp)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );

    let p_unlink = dir.join("tx_unlink.txt");
    let _ignored = fs::write(&p_unlink, b"SEED\n");
    let mut sp_in = base_spec(
        (7, 31),
        "FTX_IN",
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(p_unlink.to_string_lossy().into_owned()),
        4,
    );
    sp_in.sharing_mode = Some(HirFileSharingMode::AllOther);
    let _ignored = file_open(
        Some(&enc_default(&sp_in)),
        None,
        (0, 4),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = fs::remove_file(&p_unlink);
    assert_eq!(CBL_OC_COMMIT(), 0);
    let _ignored = file_close(Some(&enc_default(&sp_in)), 0, Some(&mut st), 0);
    let mut sp_ext_u = sp_in;
    sp_ext_u.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 7,
        owner_fc: 32,
    };
    sp_ext_u.optionality = HirFileOptionality::Optional;
    let w_ext_u = enc_default(&sp_ext_u);
    let _ignored = file_open(Some(&w_ext_u), None, (3, 4), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_ext_u),
        Some(b"NEW1"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    let _ignored = file_close(Some(&w_ext_u), 0, Some(&mut st), 0);

    let p_seq = dir.join("tx_ext_seq.dat");
    let mut sp_seq = base_spec(
        (7, 33),
        "FTX_ESEQ",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(p_seq.to_string_lossy().into_owned()),
        4,
    );
    sp_seq.optionality = HirFileOptionality::Optional;
    let w_seq = enc_default(&sp_seq);
    let _ignored = file_open(Some(&w_seq), None, (3, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_seq),
        Some(b"SEQ1"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    let _ignored = file_close(Some(&w_seq), 0, Some(&mut st), 0);
    exercise_tx_rollback_indexed(dir, &mut st);
}

/// Exercises `COMMIT` and `ROLLBACK` across `Output`, `Extend`, and `Input` `Indexed` open modes.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `st` - Test `&mut [u8; 2]` st argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_tx_rollback_indexed(dir: &Path, st: &mut [u8; 2]) {
    let p_ix = dir.join("tx_ext_ix.idx");
    let mut spec_isam = base_spec(
        (7, 34),
        "FTX_EIX",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(p_ix.to_string_lossy().into_owned()),
        8,
    );
    spec_isam.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 4,
    }];
    let wire_isam = enc_default(&spec_isam);
    let _ignored = file_open(Some(&wire_isam), None, (1, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_write(
        Some(&wire_isam),
        Some(b"1000BASE"),
        (0, 0),
        (0, 0, 0),
        Some(st),
        0,
    );
    assert_eq!(CBL_OC_COMMIT(), 0);
    let _ignored = file_close(Some(&wire_isam), 0, Some(st), 0);

    let _ignored = file_open(Some(&wire_isam), None, (3, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_write(
        Some(&wire_isam),
        Some(b"2000TEMP"),
        (0, 0),
        (0, 0, 0),
        Some(st),
        0,
    );
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    let _ignored = file_close(Some(&wire_isam), 0, Some(st), 0);

    let _ignored = file_open(Some(&wire_isam), None, (1, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_write(
        Some(&wire_isam),
        Some(b"3000TEMP"),
        (0, 0),
        (0, 0, 0),
        Some(st),
        0,
    );
    let _ignored = file_close(Some(&wire_isam), 0, Some(st), 0);
    let _ignored = file_open(Some(&wire_isam), None, (0, 0), (0, 0, 0, 0), Some(st), 0);
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    close_all_open_connectors();
}

/// Exercises `COB_TRACE_IO` (both `stderr` and `COB_TRACE_FILE`) across `Sequential`, `Relative`, and `Indexed`.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_io_tracing(dir: &Path) {
    let mut st = [0_u8; 2];
    let trace_f = dir.join("io_trace.log");
    set_rt_env("COB_TRACE_IO", "1");
    set_rt_env("COB_TRACE_FILE", &dir.to_string_lossy());
    let sp_bad_tr = base_spec(
        (7, 19),
        "FTRBAD",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(dir.join("tr_bad.dat").to_string_lossy().into_owned()),
        4,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_bad_tr)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&enc_default(&sp_bad_tr)), 0, Some(&mut st), 0);
    set_rt_env("COB_TRACE_FILE", &trace_f.to_string_lossy());

    let p_s = dir.join("tr_seq.dat");
    let sp_s = base_spec(
        (7, 20),
        "FTRS",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(p_s.to_string_lossy().into_owned()),
        4,
    );
    let w_s = enc_default(&sp_s);
    let _ignored = file_open(Some(&w_s), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_s),
        Some(b"ABCD"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&w_s), 0, Some(&mut st), 0);
    let _ignored = file_open(Some(&w_s), None, (3, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_close(Some(&w_s), 0, Some(&mut st), 0);
    let _ignored = file_open(Some(&w_s), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let mut rbuf = [0_u8; 4];
    let _ignored = file_read(
        Some(&w_s),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_rewrite(Some(&w_s), Some(b"EFGH"), 0, 0, Some(&mut st), 0);
    let _ignored = file_delete(Some(&w_s), Some(&rbuf), 0, 0, Some(&mut st), 0);
    let _ignored = file_start(
        Some(&w_s),
        Some(&rbuf),
        (0, 0, 0),
        None,
        0,
        (0, 0),
        Some(&mut st),
    );
    let _ignored = file_read(
        Some(&w_s),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_close(Some(&w_s), 0, Some(&mut st), 0);
    let _ignored = file_open(Some(&w_s), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_close(Some(&w_s), 0, Some(&mut st), 0);

    unset_rt_env("COB_TRACE_FILE");
    exercise_io_tracing_rel_and_ix(dir, rbuf);
    unset_rt_env("COB_TRACE_IO");

    let mut logged = String::new();
    if let Ok(mut f) = fs::File::open(&trace_f) {
        let _ignored = f.read_to_string(&mut logged);
    }
    assert!(logged.contains("FTRS"));
}

/// Exercises `COB_TRACE_IO` over `Relative` (`Record#`) and `Indexed` (`Key`) verbs.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
/// * `seed_rec` - 4-byte seed record buffer.
pub(super) fn exercise_io_tracing_rel_and_ix(dir: &Path, seed_rec: [u8; 4]) {
    let mut st = [0_u8; 2];
    let mut rbuf = seed_rec;
    let mut sp_r = base_spec(
        (7, 21),
        "FTRR",
        HirFileOrganization::Relative,
        WireAssignKind::Literal(dir.join("tr_rel.dat").to_string_lossy().into_owned()),
        4,
    );
    sp_r.access_mode = HirFileAccessMode::Dynamic;
    sp_r.relative_key_digits = 3;
    let w_r = enc_default(&sp_r);
    let _ignored = file_open(Some(&w_r), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_r),
        Some(b"R001"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&w_r), 0, Some(&mut st), 0);
    let _ignored = file_open(Some(&w_r), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_r),
        Some(b"R002"),
        (0, 0),
        (2, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_start(
        Some(&w_r),
        Some(&rbuf),
        (2, 0, 1),
        None,
        0,
        (0, 0),
        Some(&mut st),
    );
    let _ignored = file_read(
        Some(&w_r),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_read(
        Some(&w_r),
        Some(&mut rbuf),
        0,
        (2, 0, 2),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_rewrite(Some(&w_r), Some(b"R02U"), 2, 0, Some(&mut st), 0);
    let _ignored = file_delete(Some(&w_r), Some(&rbuf), 2, 0, Some(&mut st), 0);
    let _ignored = file_close(Some(&w_r), 0, Some(&mut st), 0);
    exercise_io_tracing_dynamic_ix(dir, &mut st);
    exercise_io_tracing_seq_rel_and_ix(dir, &mut rbuf, &mut st);
}

/// Exercises `COB_TRACE_IO` over `Dynamic` `Indexed` `READ`, `START`, and `DELETE` verbs.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `st` - Test `&mut [u8; 2]` st argument.
pub(super) fn exercise_io_tracing_dynamic_ix(dir: &Path, st: &mut [u8; 2]) {
    let mut sp_i = base_spec(
        (7, 22),
        "FTRI",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(dir.join("tr_ix.idx").to_string_lossy().into_owned()),
        8,
    );
    sp_i.access_mode = HirFileAccessMode::Dynamic;
    sp_i.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 4,
    }];
    sp_i.alternate_keys = vec![WireAltKey {
        segments: vec![HirKeySegment {
            offset: 4,
            length: 4,
        }],
        duplicates: HirDuplicateKeyPolicy::WithDuplicates,
        suppression: None,
    }];
    let w_i = enc_default(&sp_i);
    let _ignored = file_open(Some(&w_i), None, (1, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_write(
        Some(&w_i),
        Some(b"K001A001"),
        (0, 0),
        (0, 0, 0),
        Some(st),
        0,
    );
    let _ignored = file_close(Some(&w_i), 0, Some(st), 0);
    let _ignored = file_open(Some(&w_i), None, (2, 0), (0, 0, 0, 0), Some(st), 0);
    let mut ibuf = *b"K001A001";
    let _ignored = file_read(
        Some(&w_i),
        Some(&mut ibuf),
        0,
        (2, 0, 0),
        None,
        (0, 0, 0),
        Some(st),
    );
    let _ignored = file_read(
        Some(&w_i),
        Some(&mut ibuf),
        0,
        (2, 1, 0),
        Some(b"A001"),
        (0, 0, 0),
        Some(st),
    );
    let _ignored = file_start(
        Some(&w_i),
        Some(&ibuf),
        (0, 0, 0),
        None,
        0,
        (0, 0),
        Some(st),
    );
    let _ignored = file_read(
        Some(&w_i),
        Some(&mut ibuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(st),
    );
    let _ignored = file_start(
        Some(&w_i),
        Some(&ibuf),
        (0, 1, 0),
        Some(b"A0"),
        2,
        (0, 0),
        Some(st),
    );
    let _ignored = file_delete(Some(&w_i), Some(&ibuf), 0, 0, Some(st), 0);
    let _ignored = file_close(Some(&w_i), 0, Some(st), 0);
}

/// Exercises `COB_TRACE_IO` over `Sequential`-access `Relative` and `Indexed` connectors.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `rbuf` - Test `&mut [u8; 4]` rbuf argument.
/// * `st` - Test `&mut [u8; 2]` st argument.
pub(super) fn exercise_io_tracing_seq_rel_and_ix(dir: &Path, rbuf: &mut [u8; 4], st: &mut [u8; 2]) {
    let mut ibuf = *b"K001DATA";
    let sp_rs = base_spec(
        (7, 23),
        "FTRRS",
        HirFileOrganization::Relative,
        WireAssignKind::Literal(dir.join("tr_rels.dat").to_string_lossy().into_owned()),
        4,
    );
    let w_rs = enc_default(&sp_rs);
    let _ignored = file_open(Some(&w_rs), None, (1, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_write(Some(&w_rs), Some(b"RS01"), (0, 0), (0, 0, 0), Some(st), 0);
    let _ignored = file_close(Some(&w_rs), 0, Some(st), 0);
    let _ignored = file_open(Some(&w_rs), None, (2, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_read(
        Some(&w_rs),
        Some(rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(st),
    );
    let _ignored = file_rewrite(Some(&w_rs), Some(b"RS1U"), 0, 0, Some(st), 0);
    let _ignored = file_delete(Some(&w_rs), Some(rbuf), 0, 0, Some(st), 0);
    let _ignored = file_read(
        Some(&w_rs),
        Some(rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(st),
    );
    let _ignored = file_close(Some(&w_rs), 0, Some(st), 0);

    let spec_seq_idx = base_spec(
        (7, 24),
        "FTRIS",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(dir.join("tr_ixs.idx").to_string_lossy().into_owned()),
        8,
    );
    let wire_seq_idx = enc_default(&spec_seq_idx);
    let _ignored = file_open(Some(&wire_seq_idx), None, (1, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_write(
        Some(&wire_seq_idx),
        Some(b"K001DATA"),
        (0, 0),
        (0, 0, 0),
        Some(st),
        0,
    );
    let _ignored = file_close(Some(&wire_seq_idx), 0, Some(st), 0);
    let _ignored = file_open(Some(&wire_seq_idx), None, (2, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_read(
        Some(&wire_seq_idx),
        Some(&mut ibuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(st),
    );
    let _ignored = file_delete(Some(&wire_seq_idx), Some(&ibuf), 0, 0, Some(st), 0);
    let _ignored = file_close(Some(&wire_seq_idx), 0, Some(st), 0);
}
