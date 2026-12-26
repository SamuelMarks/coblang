//! Shared test helper functions `helpers_ext_1` for `track_10f_fileio_abi_suite`.

use super::*;

/// Exercises `COB_SEQ_CONCAT_NAME`, `<`/`>`/`|` shell pipes, and `TMPDIR`/`PATH` fault injection.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_concat_and_pipes(dir: &Path) {
    let mut st = [0_u8; 2];
    let p_a = dir.join("ca.txt");
    let p_b = dir.join("cb.txt");
    let _ignored = fs::write(&p_a, b"AAAA\n");
    let _ignored = fs::write(&p_b, b"BBBB\n");
    set_rt_env("COB_SEQ_CONCAT_NAME", "1");

    let cat_ok = format!("{}+{}", p_a.display(), p_b.display());
    let sp_cat = base_spec(
        (3, 0),
        "FCAT",
        HirFileOrganization::LineSequential,
        WireAssignKind::DynamicBuffer,
        4,
    );
    let mut sp_cat_opt = sp_cat.clone();
    sp_cat_opt.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 3,
        owner_fc: 1,
    };
    sp_cat_opt.optionality = HirFileOptionality::Optional;
    let w_cat = enc_default(&sp_cat);
    let w_cat_opt = enc_default(&sp_cat_opt);

    set_rt_env("DD_CATMAP", &cat_ok);
    let sp_cat_env = base_spec(
        (3, 2),
        "FCATE",
        HirFileOrganization::LineSequential,
        WireAssignKind::EnvOrLiteral(String::from("CATMAP")),
        4,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_cat_env)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_close(Some(&enc_default(&sp_cat_env)), 0, Some(&mut st), 0);
    unset_rt_env("DD_CATMAP");

    let miss_cat = format!("{}+{}", p_a.display(), dir.join("missing.txt").display());
    let _ignored = file_open(
        Some(&w_cat),
        Some(miss_cat.as_bytes()),
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"35");
    let _ignored = file_open(
        Some(&w_cat_opt),
        Some(miss_cat.as_bytes()),
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_close(Some(&w_cat_opt), 0, Some(&mut st), 0);

    let dir_cat = format!("{}+{}", p_a.display(), dir.display());
    let _ignored = file_open(
        Some(&w_cat),
        Some(dir_cat.as_bytes()),
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"30");

    let empty_sub = dir.join("empty_sub");
    let _ignored = fs::create_dir_all(&empty_sub);
    set_rt_env(
        "COB_FILE_PATH",
        &format!("{}:{}", empty_sub.display(), dir.display()),
    );
    let sp_cat_lit = base_spec(
        (3, 12),
        "FCATLIT",
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(String::from("ca.txt+cb.txt")),
        4,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_cat_lit)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_close(Some(&enc_default(&sp_cat_lit)), 0, Some(&mut st), 0);
    unset_rt_env("COB_FILE_PATH");
    unset_rt_env("COB_SEQ_CONCAT_NAME");

    exercise_shell_pipes(&w_cat);
    exercise_pipe_fault_injection(&w_cat, &cat_ok);
}

/// Exercises `< cmd`, `> cmd`, and `| cmd` shell pipes across `INPUT`, `OUTPUT`, and `I-O`.
///
/// # Arguments
///
/// * `w_dyn` - Dynamic `LineSequential` wire spec.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_shell_pipes(w_dyn: &[u8]) {
    let mut st = [0_u8; 2];
    let mut rbuf = [0_u8; 4];

    let sp_rel_p = base_spec(
        (3, 3),
        "FRLP",
        HirFileOrganization::Relative,
        WireAssignKind::Literal(String::from("< echo hi")),
        4,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_rel_p)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"37");

    let _ignored = file_open(
        Some(w_dyn),
        Some(b"< echo HI"),
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"37");
    #[cfg(windows)]
    let in_pipe_cmd: &[u8] = b"< echo P1";
    #[cfg(not(windows))]
    let in_pipe_cmd: &[u8] = b"< printf 'P1\\n'";
    let _ignored = file_open(
        Some(w_dyn),
        Some(in_pipe_cmd),
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_read(
        Some(w_dyn),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_close(Some(w_dyn), 0, Some(&mut st), 0);

    #[cfg(windows)]
    let out_pipe_cmd: &[u8] = b"> more >NUL";
    #[cfg(not(windows))]
    let out_pipe_cmd: &[u8] = b"> cat >/dev/null";
    let _ignored = file_open(
        Some(w_dyn),
        Some(out_pipe_cmd),
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"37");
    let _ignored = file_open(
        Some(w_dyn),
        Some(b"> /nonexistent_coblang_dir/cmd"),
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"37");
    let _ignored = file_open(
        Some(w_dyn),
        Some(b">>>   "),
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"37");
    let _ignored = file_open(
        Some(w_dyn),
        Some(out_pipe_cmd),
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_write(
        Some(w_dyn),
        Some(b"PIPE"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(w_dyn), 0, Some(&mut st), 0);
    exercise_bidirectional_shell_pipes(w_dyn);
}

/// Exercises `| cmd` bidirectional shell pipes across `INPUT`, `OUTPUT`, and `I-O`.
///
/// # Arguments
///
/// * `w_dyn` - Test `&[u8]` w dyn argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_bidirectional_shell_pipes(w_dyn: &[u8]) {
    let mut st = [0_u8; 2];
    let mut rbuf = [0_u8; 4];
    let _ignored = file_open(
        Some(w_dyn),
        Some(b"| echo BIDI"),
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_close(Some(w_dyn), 0, Some(&mut st), 0);

    #[cfg(windows)]
    let bidi_out_cmd: &[u8] = b"| more >NUL";
    #[cfg(not(windows))]
    let bidi_out_cmd: &[u8] = b"| cat >/dev/null";
    let _ignored = file_open(
        Some(w_dyn),
        Some(bidi_out_cmd),
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_close(Some(w_dyn), 0, Some(&mut st), 0);

    #[cfg(windows)]
    let bidi_io_cmd: &[u8] = b"| findstr .";
    #[cfg(not(windows))]
    let bidi_io_cmd: &[u8] = b"| cat";
    let _ignored = file_open(
        Some(w_dyn),
        Some(bidi_io_cmd),
        (2, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_write(
        Some(w_dyn),
        Some(b"BD\r "),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_read(
        Some(w_dyn),
        Some(&mut rbuf),
        0,
        (1, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    assert_eq!(&st, b"47");
    let _ignored = file_read(
        Some(w_dyn),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    assert_eq!(&st, b"00");
    let _ignored = file_read(
        Some(w_dyn),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    assert_eq!(&st, b"10");
    let _ignored = file_write(
        Some(w_dyn),
        Some(b"AFTER"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(w_dyn), 0, Some(&mut st), 0);
}

/// Exercises `TMPDIR` and `PATH` fault-injection error branches for pipe/stream staging.
///
/// # Arguments
///
/// * `w_dyn` - Dynamic `LineSequential` wire spec.
/// * `cat_ok` - Existing `a+b` concatenated path string.
pub(super) fn exercise_pipe_fault_injection(w_dyn: &[u8], cat_ok: &str) {
    let bad_tmp = "/nonexistent_coblang_tmpdir_xyz";
    with_os_env_override("__COBLANG_TEST_UNSET_ENV", "1", &mut || {});
    with_os_env_override("TMPDIR", bad_tmp, &mut || {
        with_os_env_override("TMP", bad_tmp, &mut || {
            with_os_env_override("TEMP", bad_tmp, &mut || {
                let mut s = [0_u8; 2];
                let _ignored = file_open(
                    Some(w_dyn),
                    Some(b"< exit 0"),
                    (0, 0),
                    (0, 0, 0, 0),
                    Some(&mut s),
                    0,
                );
                let _ignored = file_open(
                    Some(w_dyn),
                    Some(b"> exit 0"),
                    (1, 0),
                    (0, 0, 0, 0),
                    Some(&mut s),
                    0,
                );
                let _ignored = file_open(
                    Some(w_dyn),
                    Some(b"| exit 0"),
                    (0, 0),
                    (0, 0, 0, 0),
                    Some(&mut s),
                    0,
                );
                let _ignored = file_open(
                    Some(w_dyn),
                    Some(b"| exit 0"),
                    (2, 0),
                    (0, 0, 0, 0),
                    Some(&mut s),
                    0,
                );
                let sp_d = base_spec(
                    (3, 8),
                    "FD1",
                    HirFileOrganization::LineSequential,
                    WireAssignKind::DisplayDevice,
                    4,
                );
                let _ignored = file_open(
                    Some(&enc_default(&sp_d)),
                    None,
                    (1, 0),
                    (0, 0, 0, 0),
                    Some(&mut s),
                    0,
                );
                let sp_k = base_spec(
                    (3, 9),
                    "FK1",
                    HirFileOrganization::LineSequential,
                    WireAssignKind::KeyboardDevice,
                    4,
                );
                let _ignored = file_open(
                    Some(&enc_default(&sp_k)),
                    None,
                    (0, 0),
                    (0, 0, 0, 0),
                    Some(&mut s),
                    0,
                );
                set_rt_env("COB_SEQ_CONCAT_NAME", "1");
                let _ignored = file_open(
                    Some(w_dyn),
                    Some(cat_ok.as_bytes()),
                    (0, 0),
                    (0, 0, 0, 0),
                    Some(&mut s),
                    0,
                );
                unset_rt_env("COB_SEQ_CONCAT_NAME");
            });
        });
    });
    exercise_pipe_empty_path_faults(w_dyn);
}

/// Exercises `Relative` sequential, random, and dynamic operations across all `START` and lock modes.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_relative_connector(dir: &Path) {
    let rpath = dir.join("rel.dat");
    let mut sp_seq = base_spec(
        (4, 0),
        "FREL_S",
        HirFileOrganization::Relative,
        WireAssignKind::Literal(rpath.to_string_lossy().into_owned()),
        4,
    );
    sp_seq.relative_key_digits = 4;
    let w_seq = enc_default(&sp_seq);
    let mut st = [0_u8; 2];

    set_rt_env("COB_SYNC", "1");
    let _ignored = file_open(Some(&w_seq), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_seq),
        Some(b"R001"),
        (0, 0),
        (0, 2, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(coblang_rt_file_last_rel_key(), 1);
    let _ignored = file_write(
        Some(&w_seq),
        Some(b"R002"),
        (0, 0),
        (0, 2, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&w_seq), 0, Some(&mut st), 0);

    let _ignored = file_open(Some(&w_seq), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let mut rbuf = [0_u8; 4];
    let _ignored = file_read(
        Some(&w_seq),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_rewrite(Some(&w_seq), Some(b"R01U"), 0, 0, Some(&mut st), 0);
    let _ignored = file_delete(Some(&w_seq), Some(&rbuf), 0, 0, Some(&mut st), 0);
    let _ignored = file_close(Some(&w_seq), 0, Some(&mut st), 0);

    let _ignored = file_open(Some(&w_seq), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_seq),
        Some(b"FAIL"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"48");
    for _ in 0..3 {
        let _ignored = file_read(
            Some(&w_seq),
            Some(&mut rbuf),
            0,
            (0, 0, 0),
            None,
            (0, 0, 0),
            Some(&mut st),
        );
    }
    assert_eq!(&st, b"10");
    let _ignored = file_read(
        Some(&w_seq),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    assert_eq!(&st, b"46");
    let _ignored = file_close(Some(&w_seq), 0, Some(&mut st), 0);
    exercise_relative_dynamic_and_random(sp_seq);
    unset_rt_env("COB_SYNC");
}

/// Exercises `Dynamic` and `Random` `Relative` connector `START`, `READ`, `REWRITE`, and `DELETE` paths.
///
/// # Arguments
///
/// * `sp_seq` - Test `FileConnectorWireSpec` sp seq argument.
pub(super) fn exercise_relative_dynamic_and_random(sp_seq: FileConnectorWireSpec) {
    let mut st = [0_u8; 2];
    let mut rbuf = [0_u8; 4];
    let mut sp_dyn = sp_seq;
    sp_dyn.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 4,
        owner_fc: 1,
    };
    sp_dyn.access_mode = HirFileAccessMode::Dynamic;
    let w_dyn = enc_default(&sp_dyn);
    let _ignored = file_open(Some(&w_dyn), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_dyn),
        Some(b"R003"),
        (0, 0),
        (3, 2, 0),
        Some(&mut st),
        0,
    );
    for sk in 0..=6 {
        let _ignored = file_start(
            Some(&w_dyn),
            Some(&rbuf),
            (sk, 0, 2),
            None,
            0,
            (0, 0),
            Some(&mut st),
        );
    }
    for lk in 0..=4 {
        let _ignored = file_read(
            Some(&w_dyn),
            Some(&mut rbuf),
            0,
            (2, 0, 2),
            None,
            (lk, 0, 0),
            Some(&mut st),
        );
    }
    let _ignored = file_read(
        Some(&w_dyn),
        Some(&mut rbuf),
        0,
        (1, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_rewrite(Some(&w_dyn), Some(b"R02U"), 2, 0, Some(&mut st), 0);
    let _ignored = file_unlock(Some(&w_dyn), Some(&mut st), 0);
    let _ignored = file_delete(Some(&w_dyn), Some(&rbuf), 3, 0, Some(&mut st), 0);
    let _ignored = file_close(Some(&w_dyn), 0, Some(&mut st), 0);

    let mut sp_rnd = sp_dyn;
    sp_rnd.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 4,
        owner_fc: 2,
    };
    sp_rnd.access_mode = HirFileAccessMode::Random;
    let _ignored = file_open(
        Some(&enc_default(&sp_rnd)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&enc_default(&sp_rnd)), 0, Some(&mut st), 0);
}

/// Exercises `Indexed` sequential/random/dynamic verbs, custom collation, and sparse `SUPPRESS WHEN`.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_indexed_connector(dir: &Path) {
    let ipath = dir.join("isam1.idx");
    let mut ranks = [0_u8; 256];
    for (i, slot) in ranks.iter_mut().enumerate() {
        *slot = u8::try_from(255 - i).unwrap_or(0);
    }
    let mut sp = base_spec(
        (5, 0),
        "FIX",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(ipath.to_string_lossy().into_owned()),
        12,
    );
    sp.access_mode = HirFileAccessMode::Dynamic;
    sp.collating_ranks = Some(ranks);
    sp.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 4,
    }];
    sp.alternate_keys = vec![
        WireAltKey {
            segments: vec![HirKeySegment {
                offset: 4,
                length: 4,
            }],
            duplicates: HirDuplicateKeyPolicy::WithDuplicates,
            suppression: Some(HirAltKeySuppression::WhenAllByte(b' ')),
        },
        WireAltKey {
            segments: vec![
                HirKeySegment {
                    offset: 8,
                    length: 2,
                },
                HirKeySegment {
                    offset: 10,
                    length: 2,
                },
            ],
            duplicates: HirDuplicateKeyPolicy::Unique,
            suppression: Some(HirAltKeySuppression::WhenExactBytes(b"XXXX".to_vec())),
        },
    ];
    let iso_ext = FileConnectorWireExt {
        dialect: FileDialectProfile::IsoStandard,
        primary_apply_collation: true,
        alt_apply_collation: vec![false, true],
        ..FileConnectorWireExt::default()
    };
    let w_ix = encode_file_connector_spec_with_ext(&sp, &iso_ext);
    let mut st = [0_u8; 2];

    set_rt_env("IX_OPTIONS", "keycheck=0");
    set_rt_env("COB_SYNC", "1");
    let _ignored = file_open(Some(&w_ix), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_ix),
        Some(b"K001A001XXXX"),
        (0, 0),
        (0, 2, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_write(
        Some(&w_ix),
        Some(b"K002    B002"),
        (0, 0),
        (0, 2, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&w_ix), 3, Some(&mut st), 0);
    assert_eq!(&st, b"07");
    let _ignored = file_close(Some(&w_ix), 2, Some(&mut st), 0);
    assert_eq!(&st, b"07");

    exercise_indexed_reads_starts_and_updates(&w_ix);
    unset_rt_env("IX_OPTIONS");
    unset_rt_env("COB_SYNC");
    exercise_indexed_keyspec_and_empty_start(dir);
}

/// Exercises `Indexed` random/sequential `READ`, `START`, `REWRITE`, and `DELETE` on an openable wire spec.
///
/// # Arguments
///
/// * `w_ix` - Encoded `Indexed` connector wire spec.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_indexed_reads_starts_and_updates(w_ix: &[u8]) {
    let mut st = [0_u8; 2];
    let _ignored = file_open(Some(w_ix), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let mut rbuf = *b"K001        ";
    let _ignored = file_read(
        Some(w_ix),
        Some(&mut rbuf),
        0,
        (2, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_read(
        Some(w_ix),
        Some(&mut rbuf),
        0,
        (2, 0, 0),
        Some(b""),
        (0, 0, 0),
        Some(&mut st),
    );
    assert_eq!(
        file_read(
            Some(w_ix),
            Some(&mut rbuf),
            0,
            (2, 0, 0),
            Some(b"K002"),
            (0, INLINE_FLAG_HAS_ON | INLINE_FLAG_HAS_NOT_ON, 0),
            Some(&mut st),
        ),
        POST_IO_FIRE_NOT_INVALID_KEY
    );
    assert_eq!(
        file_read(
            Some(w_ix),
            Some(&mut rbuf),
            0,
            (2, 0, 0),
            Some(b"NOPE"),
            (0, INLINE_FLAG_HAS_ON | INLINE_FLAG_HAS_NOT_ON, 0),
            Some(&mut st),
        ),
        POST_IO_FIRE_INVALID_KEY
    );
    let _ignored = file_read(
        Some(w_ix),
        Some(&mut rbuf),
        0,
        (2, 99, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_read(
        Some(w_ix),
        Some(&mut rbuf),
        0,
        (2, 10, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    assert_eq!(&st, b"23");
    let _ignored = file_read(
        Some(w_ix),
        Some(&mut rbuf),
        0,
        (2, 2, 0),
        Some(b"B002"),
        (0, 0, 0),
        Some(&mut st),
    );
    exercise_indexed_starts_and_mutations(w_ix, &mut rbuf, &mut st);
}

/// Exercises `Indexed` `START` relations, `READ NEXT`/`PREVIOUS`, `REWRITE`, and `DELETE`.
///
/// # Arguments
///
/// * `w_ix` - Test `&[u8]` w ix argument.
/// * `rbuf` - Test `&mut [u8; 12]` rbuf argument.
/// * `st` - Test `&mut [u8; 2]` st argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_indexed_starts_and_mutations(
    w_ix: &[u8],
    rbuf: &mut [u8; 12],
    st: &mut [u8; 2],
) {
    for sk in 0..=6 {
        let _ignored = file_start(
            Some(w_ix),
            Some(rbuf),
            (sk, 0, 0),
            None,
            0,
            (0, 0),
            Some(st),
        );
    }
    let _ignored = file_start(
        Some(w_ix),
        Some(rbuf),
        (0, 0, 0),
        Some(b""),
        0,
        (0, 0),
        Some(st),
    );
    let _ignored = file_start(
        Some(w_ix),
        Some(rbuf),
        (1, 0, 0),
        Some(b"\x00\x00\x00\x00"),
        4,
        (0, 0),
        Some(st),
    );
    assert_eq!(st, b"23");
    let _ignored = file_start(
        Some(w_ix),
        Some(rbuf),
        (2, 0, 0),
        Some(b"K0"),
        2,
        (0, 0),
        Some(st),
    );
    let _ignored = file_start(
        Some(w_ix),
        Some(rbuf),
        (0, 10, 0),
        None,
        0,
        (0, 0),
        Some(st),
    );
    assert_eq!(st, b"23");
    let _ignored = file_start(
        Some(w_ix),
        Some(rbuf),
        (0, 0, 0),
        Some(&[b'K'; 99]),
        99,
        (0, 0),
        Some(st),
    );
    assert_eq!(st, b"23");
    let _ignored = file_read(
        Some(w_ix),
        Some(rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(st),
    );
    let _ignored = file_read(
        Some(w_ix),
        Some(rbuf),
        0,
        (1, 0, 0),
        None,
        (0, 0, 0),
        Some(st),
    );
    rbuf.copy_from_slice(b"K002    B02U");
    let _ignored = file_rewrite(Some(w_ix), Some(rbuf), 0, 0, Some(st), 0);
    let _ignored = file_delete(Some(w_ix), Some(rbuf), 0, 0, Some(st), 0);
    let _ignored = file_close(Some(w_ix), 0, Some(st), 0);
}

/// Exercises `KeySpec::try_new` >16-segment error arms, empty `START FIRST`, ascending collation `START LAST`, and directory ISAM `OPEN`.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_indexed_keyspec_and_empty_start(dir: &Path) {
    let mut st = [0_u8; 2];
    let mut sp_bad_pk = base_spec(
        (5, 30),
        "FBADPK",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(dir.join("badpk.idx").to_string_lossy().into_owned()),
        32,
    );
    sp_bad_pk.primary_key_segments = vec![
        HirKeySegment {
            offset: 0,
            length: 1,
        };
        20
    ];
    assert_eq!(
        file_open(
            Some(&enc_default(&sp_bad_pk)),
            None,
            (1, 0),
            (0, 0, 0, 0),
            Some(&mut st),
            0
        ),
        POST_IO_FATAL_ABORT
    );

    let mut sp_bad_alt = base_spec(
        (5, 31),
        "FBADAK",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(dir.join("badak.idx").to_string_lossy().into_owned()),
        32,
    );
    sp_bad_alt.alternate_keys = vec![WireAltKey {
        segments: vec![
            HirKeySegment {
                offset: 0,
                length: 1,
            };
            20
        ],
        duplicates: HirDuplicateKeyPolicy::Unique,
        suppression: None,
    }];
    assert_eq!(
        file_open(
            Some(&enc_default(&sp_bad_alt)),
            None,
            (1, 0),
            (0, 0, 0, 0),
            Some(&mut st),
            0,
        ),
        POST_IO_FATAL_ABORT
    );
    exercise_indexed_empty_start_and_dir_open(dir, &mut st);
}

/// Exercises empty `START FIRST`/`LAST` under ascending collation and directory ISAM `OPEN` error `"30"`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `st` - Test `&mut [u8; 2]` st argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_indexed_empty_start_and_dir_open(dir: &Path, st: &mut [u8; 2]) {
    let mut asc_ranks = [0_u8; 256];
    for (i, slot) in asc_ranks.iter_mut().enumerate() {
        *slot = u8::try_from(i).unwrap_or(0);
    }
    let mut sp_emp = base_spec(
        (5, 32),
        "FEMPIX",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(dir.join("emp_ix.idx").to_string_lossy().into_owned()),
        8,
    );
    sp_emp.collating_ranks = Some(asc_ranks);
    let w_emp = enc_default(&sp_emp);
    let _ignored = file_open(Some(&w_emp), None, (1, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_close(Some(&w_emp), 0, Some(st), 0);
    let _ignored = file_open(Some(&w_emp), None, (0, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_start(
        Some(&w_emp),
        Some(b"        "),
        (5, 0, 0),
        None,
        0,
        (0, 0),
        Some(st),
    );
    assert_eq!(st, b"23");
    let _ignored = file_start(
        Some(&w_emp),
        Some(b"        "),
        (6, 0, 0),
        None,
        0,
        (0, 0),
        Some(st),
    );
    assert_eq!(st, b"23");
    let _ignored = file_close(Some(&w_emp), 0, Some(st), 0);

    let sp_dir_ix = base_spec(
        (5, 33),
        "FDIRIX",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(dir.to_string_lossy().into_owned()),
        8,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_dir_ix)),
        None,
        (1, 4),
        (0, 0, 0, 0),
        Some(st),
        0,
    );
    assert_eq!(st, b"30");
}

/// Exercises `Indexed` sequential delete, uncollated `START FIRST`/`LAST`, and on-disk corruption errors.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_indexed_seq_and_corruption(dir: &Path) {
    let mut st = [0_u8; 2];
    let ipath = dir.join("isam_seq.idx");
    let mut sp = base_spec(
        (5, 2),
        "FIXS",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(ipath.to_string_lossy().into_owned()),
        8,
    );
    sp.optionality = HirFileOptionality::Optional;
    let uncol_ext = FileConnectorWireExt {
        primary_apply_collation: false,
        ..FileConnectorWireExt::default()
    };
    let w_seq = encode_file_connector_spec_with_ext(&sp, &uncol_ext);

    let _ignored = file_open(Some(&w_seq), None, (3, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_seq),
        Some(b"1KEYDATA"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&w_seq), 0, Some(&mut st), 0);

    let _ignored = file_open(Some(&w_seq), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let mut sp_dup = sp.clone();
    sp_dup.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 5,
        owner_fc: 3,
    };
    sp_dup.lock_mode = HirFileLockMode::Exclusive;
    let _ignored = file_open(
        Some(&enc_default(&sp_dup)),
        None,
        (2, 3),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"61");

    let mut rbuf = [0_u8; 8];
    let _ignored = file_start(
        Some(&w_seq),
        Some(&rbuf),
        (5, 0, 0),
        None,
        0,
        (0, 0),
        Some(&mut st),
    );
    let _ignored = file_start(
        Some(&w_seq),
        Some(&rbuf),
        (6, 0, 0),
        None,
        0,
        (0, 0),
        Some(&mut st),
    );
    let _ignored = file_read(
        Some(&w_seq),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_delete(Some(&w_seq), Some(&rbuf), 0, 0, Some(&mut st), 0);
    let _ignored = file_start(
        Some(&w_seq),
        Some(&rbuf),
        (5, 0, 0),
        None,
        0,
        (0, 0),
        Some(&mut st),
    );
    let _ignored = file_close(Some(&w_seq), 0, Some(&mut st), 0);
    exercise_indexed_disk_corruption(dir, &ipath, sp);
}

/// Exercises on-disk ISAM corruption errors across `READ`, `WRITE`, `REWRITE`, `DELETE`, `START`, and `OPEN`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `ipath` - Test `&Path` ipath argument.
/// * `sp_dyn` - Test `FileConnectorWireSpec` sp dyn argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_indexed_disk_corruption(
    dir: &Path,
    ipath: &Path,
    mut sp_dyn: FileConnectorWireSpec,
) {
    let mut st = [0_u8; 2];
    let mut rbuf = [0_u8; 8];
    sp_dyn.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 5,
        owner_fc: 4,
    };
    sp_dyn.access_mode = HirFileAccessMode::Dynamic;
    let w_dyn = enc_default(&sp_dyn);
    let _ignored = file_open(Some(&w_dyn), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_dyn),
        Some(b"2KEYDATA"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = fs::write(ipath, b"CORRUPT");
    let _ignored = file_read(
        Some(&w_dyn),
        Some(&mut rbuf),
        0,
        (2, 0, 0),
        Some(b"2"),
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_read(
        Some(&w_dyn),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_write(
        Some(&w_dyn),
        Some(b"3KEYDATA"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_rewrite(Some(&w_dyn), Some(b"2KEYUPD!"), 0, 0, Some(&mut st), 0);
    let _ignored = file_delete(Some(&w_dyn), Some(b"2KEYUPD!"), 0, 0, Some(&mut st), 0);
    let _ignored = file_start(
        Some(&w_dyn),
        Some(&rbuf),
        (5, 0, 0),
        None,
        0,
        (0, 0),
        Some(&mut st),
    );
    let _ignored = file_start(
        Some(&w_dyn),
        Some(&rbuf),
        (0, 0, 0),
        Some(b"2"),
        1,
        (0, 0),
        Some(&mut st),
    );
    let _ignored = file_close(Some(&w_dyn), 1, Some(&mut st), 0);
    let _ignored = file_open(Some(&w_dyn), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);

    let mut sp_cor = base_spec(
        (5, 5),
        "FCOR",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(ipath.to_string_lossy().into_owned()),
        8,
    );
    sp_cor.access_mode = HirFileAccessMode::Random;
    let _ignored = file_open(
        Some(&enc_default(&sp_cor)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"30");
    let sp_dir_ix = base_spec(
        (5, 15),
        "FDIRIX",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(dir.to_string_lossy().into_owned()),
        8,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_dir_ix)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"30");
}
