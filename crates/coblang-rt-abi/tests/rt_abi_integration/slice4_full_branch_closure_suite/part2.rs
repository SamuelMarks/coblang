//! Split test slice `part2` for `slice4_full_branch_closure_suite`.

use super::*;

/// Covers closed-dirty ISAM WAL `ROLLBACK` (`I-O` and `EXTEND`), co-open sequential connectors, and contended `.wal.own`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fileio_disk_isam_closed_dirty_rollback_io_and_extend() -> Result<()> {
    let _g = lock_clean_suite();
    let dir = make_suite_dir()?;
    let isam_p = dir.join("tx.isam");
    let isam_w = build_file_wire(
        (702, 2),
        "TXIS",
        &isam_p,
        (HirFileOrganization::Indexed, HirFileAccessMode::Dynamic),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    open_ok(&isam_w, 1);
    write_ok(&isam_w, b"K001BASE", -1);
    close_ok(&isam_w);
    close_all_open_connectors();

    let other_p = dir.join("other.seq");
    fs::write(&other_p, b"OTHER123")?;
    let other_seq = build_file_wire(
        (702, 3),
        "OSEQ",
        &other_p,
        (
            HirFileOrganization::Sequential,
            HirFileAccessMode::Sequential,
        ),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    let same_seq = build_file_wire(
        (702, 4),
        "SSEQ",
        &isam_p,
        (
            HirFileOrganization::Sequential,
            HirFileAccessMode::Sequential,
        ),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    open_ok(&isam_w, 2);
    open_ok(&other_seq, 0);
    open_ok(&same_seq, 0);
    write_ok(&isam_w, b"K002TEMP", -1);
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    close_ok(&other_seq);
    close_ok(&same_seq);

    // Pipe connector `(702, 0)` (`c.pipe.is_some()`) and sibling Sequential `(702, 1)` named `"TXIS"`
    // exercise `c.pipe.is_none() == false` and non-`Indexed` `isam_reattach_after_rollback` during closed WAL rollback.
    let pipe_w = build_file_wire(
        (702, 0),
        "P702",
        Path::new("|cat >/dev/null"),
        (
            HirFileOrganization::Sequential,
            HirFileAccessMode::Sequential,
        ),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    let shadow_seq_w = build_file_wire(
        (702, 1),
        "TXIS",
        &other_p,
        (
            HirFileOrganization::Sequential,
            HirFileAccessMode::Sequential,
        ),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    open_ok(&pipe_w, 1);
    open_ok(&shadow_seq_w, 0);
    close_ok(&shadow_seq_w);

    write_ok(&isam_w, b"K003TEMP", -1);
    close_ok(&isam_w);
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    close_ok(&pipe_w);
    close_ok(&shadow_seq_w);

    let isam_ext_w = build_file_wire(
        (702, 5),
        "TXIE",
        &isam_p,
        (HirFileOrganization::Indexed, HirFileAccessMode::Sequential),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    open_ok(&isam_ext_w, 3);
    write_ok(&isam_ext_w, b"K009EXTD", -1);
    close_ok(&isam_ext_w);
    assert_eq!(CBL_OC_ROLLBACK(), 0);

    let tx_own = dir.join("tx.isam.wal.own");
    let held_tx_own = fio::acquire_flock_for_test(&tx_own, false);
    close_all_open_connectors();
    if let Some(f) = held_tx_own {
        fio::release_flock_for_test(f);
    }

    fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Covers `no_rollback` ISAM open/commit/rollback, batch hints (`MassUpdate`/`BulkAddition`), and `UNLOCK`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fileio_isam_no_rollback_batch_hints_and_unlock() -> Result<()> {
    let _g = lock_clean_suite();
    let dir = make_suite_dir()?;
    let mut st = [0_u8; 2];
    let isam_p = dir.join("b.isam");
    let mass_w = build_file_wire(
        (703, 1),
        "FNORB",
        &isam_p,
        (HirFileOrganization::Indexed, HirFileAccessMode::Dynamic),
        (
            HirFileLockMode::Default,
            None,
            FileLockBatchHint::MassUpdate,
        ),
    );
    open_ok(&mass_w, 1);
    write_ok(&mass_w, b"K001MASS", -1);
    close_all_open_connectors();

    set_suite_env("IO_FNORB", "no_rollback");
    open_ok(&mass_w, 2);
    assert_eq!(CBL_OC_COMMIT(), 0);
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    close_all_open_connectors();
    unset_suite_env("IO_FNORB");

    let bulk_w = build_file_wire(
        (703, 2),
        "FBULK",
        &isam_p,
        (HirFileOrganization::Indexed, HirFileAccessMode::Dynamic),
        (
            HirFileLockMode::Default,
            Some(HirFileSharingMode::AllOther),
            FileLockBatchHint::BulkAddition,
        ),
    );
    open_ok(&bulk_w, 2);
    assert_eq!(fio::file_unlock(Some(&bulk_w), Some(&mut st), 0), 0);
    close_all_open_connectors();

    let share_w = build_file_wire(
        (703, 3),
        "FSHAR",
        &isam_p,
        (HirFileOrganization::Indexed, HirFileAccessMode::Dynamic),
        (
            HirFileLockMode::Default,
            Some(HirFileSharingMode::AllOther),
            FileLockBatchHint::None,
        ),
    );
    open_ok(&share_w, 1);
    let _ignored = fs::remove_file(&isam_p);
    assert_eq!(CBL_OC_COMMIT(), 0);
    close_all_open_connectors();

    fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Covers Relative direct `I-O` baseline, Sequential `TruncateToByteLen` commit paths, and `EXTFH` `UNLOCK`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fileio_relative_seq_truncate_checkpoints_and_extfh_unlock() -> Result<()> {
    let _g = lock_clean_suite();
    let dir = make_suite_dir()?;
    let mut st = [0_u8; 2];

    let rel_p = dir.join("r.rel");
    let rel_w = build_file_wire(
        (703, 4),
        "FREL",
        &rel_p,
        (HirFileOrganization::Relative, HirFileAccessMode::Dynamic),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    open_ok(&rel_w, 1);
    write_ok(&rel_w, b"REL00001", 1);
    close_all_open_connectors();
    open_ok(&rel_w, 2);
    close_all_open_connectors();
    open_ok(&rel_w, 1);
    let _ignored = fs::remove_file(&rel_p);
    assert_eq!(CBL_OC_COMMIT(), 0);
    close_all_open_connectors();

    let seq_p = dir.join("s.seq");
    let seq_w = build_file_wire(
        (703, 5),
        "FSEQT",
        &seq_p,
        (
            HirFileOrganization::Sequential,
            HirFileAccessMode::Sequential,
        ),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    open_ok(&seq_w, 1);
    write_ok(&seq_w, b"SEQ00001", -1);
    assert_eq!(CBL_OC_COMMIT(), 0);
    write_ok(&seq_w, b"SEQ00002", -1);
    assert_eq!(CBL_OC_COMMIT(), 0);
    close_ok(&seq_w);
    set_suite_env("IO_FSEQT", "no_rollback");
    open_ok(&seq_w, 2);
    unset_suite_env("IO_FSEQT");
    assert_eq!(CBL_OC_COMMIT(), 0);
    close_all_open_connectors();

    open_ok(&seq_w, 3);
    let _ignored = fs::remove_file(&seq_p);
    assert_eq!(CBL_OC_COMMIT(), 0);
    close_all_open_connectors();

    coblang_rt_register_callfh(Some(EXTFH));
    open_ok(&seq_w, 1);
    assert_eq!(fio::file_unlock(Some(&seq_w), Some(&mut st), 0), 0);
    coblang_rt_register_callfh(None);
    close_all_open_connectors();

    fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Covers `Sequential` and `Relative` `ADVANCING ON LOCK` reads and `REWRITE ... WITH NO LOCK` variants.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fileio_seq_and_relative_advancing_lock_and_rewrite_no_lock() -> Result<()> {
    let _g = lock_clean_suite();
    let dir = make_suite_dir()?;
    let mut st = [0_u8; 2];
    let mut rec = [0_u8; 8];

    let seq_p = dir.join("adv.seq");
    let seq_w = build_file_wire(
        (704, 1),
        "ASEQ",
        &seq_p,
        (
            HirFileOrganization::Sequential,
            HirFileAccessMode::Sequential,
        ),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    let _ignored = fio::file_rewrite(Some(&seq_w), Some(b"FAIL0000"), -1, 0x4, Some(&mut st), 0);
    open_ok(&seq_w, 1);
    write_ok(&seq_w, b"SREC0001", -1);
    close_ok(&seq_w);
    open_ok(&seq_w, 2);
    assert_eq!(read_with(&seq_w, &mut rec, (0, -1), None, 5, &mut st), 0);
    assert_eq!(
        fio::file_rewrite(Some(&seq_w), Some(b"SREC0002"), -1, 0x4, Some(&mut st), 0),
        0
    );
    close_all_open_connectors();

    let rel_p = dir.join("adv.rel");
    let rel_a = build_file_wire(
        (704, 2),
        "ARELA",
        &rel_p,
        (HirFileOrganization::Relative, HirFileAccessMode::Dynamic),
        (
            HirFileLockMode::Automatic,
            Some(HirFileSharingMode::AllOther),
            FileLockBatchHint::None,
        ),
    );
    let rel_b = build_file_wire(
        (704, 3),
        "ARELB",
        &rel_p,
        (HirFileOrganization::Relative, HirFileAccessMode::Dynamic),
        (
            HirFileLockMode::Automatic,
            Some(HirFileSharingMode::AllOther),
            FileLockBatchHint::None,
        ),
    );
    open_ok(&rel_a, 1);
    write_ok(&rel_a, b"RSLOT001", 1);
    write_ok(&rel_a, b"RSLOT002", 2);
    close_ok(&rel_a);

    open_ok(&rel_a, 2);
    open_ok(&rel_b, 2);
    assert_eq!(read_with(&rel_b, &mut rec, (2, 1), None, 0, &mut st), 0);
    let _ignored = read_with(&rel_a, &mut rec, (2, 2), None, 5, &mut st);
    close_ok(&rel_a);
    open_ok(&rel_a, 2);
    assert_eq!(read_with(&rel_a, &mut rec, (0, -1), None, 5, &mut st), 0);
    assert_eq!(&rec, b"RSLOT002");
    let _ignored = read_with(&rel_a, &mut rec, (0, -1), None, 5, &mut st);
    let _ignored = read_with(&rel_a, &mut rec, (1, -1), None, 5, &mut st);
    assert_eq!(
        fio::file_rewrite(Some(&rel_b), Some(b"RSLOT01B"), 1, 0x4, Some(&mut st), 0),
        0
    );
    close_all_open_connectors();

    let rel_seq = build_file_wire(
        (704, 4),
        "ARELS",
        &rel_p,
        (HirFileOrganization::Relative, HirFileAccessMode::Sequential),
        (HirFileLockMode::Automatic, None, FileLockBatchHint::None),
    );
    open_ok(&rel_seq, 2);
    assert_eq!(read_with(&rel_seq, &mut rec, (0, -1), None, 0, &mut st), 0);
    assert_eq!(
        fio::file_rewrite(Some(&rel_seq), Some(b"RSLOT01C"), 0, 0x4, Some(&mut st), 0),
        0
    );
    assert_eq!(read_with(&rel_seq, &mut rec, (0, -1), None, 0, &mut st), 0);
    assert_eq!(
        fio::file_rewrite(Some(&rel_seq), Some(b"RSLOT02C"), -1, 0x4, Some(&mut st), 0),
        0
    );
    close_all_open_connectors();

    fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Covers Indexed `ADVANCING ON LOCK` (skip/EOF/`Previous`/corrupt page) and `REWRITE WITH NO LOCK`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fileio_indexed_advancing_on_lock_and_corrupt_leaf() -> Result<()> {
    let _g = lock_clean_suite();
    let dir = make_suite_dir()?;
    let mut st = [0_u8; 2];
    let mut rec = [0_u8; 8];

    let isam_p = dir.join("adv.isam");
    let ia = build_file_wire(
        (705, 1),
        "AISA",
        &isam_p,
        (HirFileOrganization::Indexed, HirFileAccessMode::Dynamic),
        (
            HirFileLockMode::Automatic,
            Some(HirFileSharingMode::AllOther),
            FileLockBatchHint::None,
        ),
    );
    let ib = build_file_wire(
        (705, 2),
        "AISB",
        &isam_p,
        (HirFileOrganization::Indexed, HirFileAccessMode::Dynamic),
        (
            HirFileLockMode::Automatic,
            Some(HirFileSharingMode::AllOther),
            FileLockBatchHint::None,
        ),
    );
    open_ok(&ia, 1);
    write_ok(&ia, b"K001AAAA", -1);
    write_ok(&ia, b"K002BBBB", -1);
    close_ok(&ia);

    open_ok(&ia, 2);
    open_ok(&ib, 2);
    assert_eq!(
        read_with(&ib, &mut rec, (2, -1), Some(b"K001"), 1, &mut st),
        0
    );
    assert_eq!(read_with(&ia, &mut rec, (0, -1), None, 5, &mut st), 0);
    assert_eq!(&rec, b"K002BBBB");
    let _ignored = read_with(&ia, &mut rec, (0, -1), None, 5, &mut st);
    let _ignored = read_with(&ia, &mut rec, (1, -1), None, 5, &mut st);
    assert_eq!(
        fio::file_rewrite(Some(&ib), Some(b"K001AAAB"), -1, 0x4, Some(&mut st), 0),
        0
    );
    close_all_open_connectors();

    open_ok(&ia, 0);
    OpenOptions::new()
        .write(true)
        .open(&isam_p)?
        .set_len(4096)?;
    let _ignored = read_with(&ia, &mut rec, (0, -1), None, 5, &mut st);
    assert_eq!(&st, b"30");
    close_all_open_connectors();

    fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Covers `run_with_lock_retry` (`Times`, `Seconds`, and `Forever`) for both timeout and mid-retry unlock.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fileio_indexed_lock_retry_timeout_and_mid_retry_grant() -> Result<()> {
    let _g = lock_clean_suite();
    let dir = make_suite_dir()?;
    let mut st = [0_u8; 2];
    let mut rec = [0_u8; 8];

    let isam_p = dir.join("retry.isam");
    let ia = build_file_wire(
        (706, 1),
        "RISA",
        &isam_p,
        (HirFileOrganization::Indexed, HirFileAccessMode::Dynamic),
        (
            HirFileLockMode::Automatic,
            Some(HirFileSharingMode::AllOther),
            FileLockBatchHint::None,
        ),
    );
    let ib = build_file_wire(
        (706, 2),
        "RISB",
        &isam_p,
        (HirFileOrganization::Indexed, HirFileAccessMode::Dynamic),
        (
            HirFileLockMode::Automatic,
            Some(HirFileSharingMode::AllOther),
            FileLockBatchHint::None,
        ),
    );
    open_ok(&ia, 1);
    write_ok(&ia, b"K001AAAA", -1);
    close_ok(&ia);

    open_ok(&ia, 2);
    open_ok(&ib, 2);
    assert_eq!(
        read_with(&ib, &mut rec, (2, -1), Some(b"K001"), 1, &mut st),
        0
    );

    set_suite_env("COBLANG_SLEEP_SCALE_MS", "1");
    for retry_spec in [
        HirFileRetrySpec::None,
        HirFileRetrySpec::Times(2),
        HirFileRetrySpec::Seconds(1),
        HirFileRetrySpec::Forever,
    ] {
        let lcode = 1 | retry_spec.encode_abi_bits();
        let _ignored = read_with(&ia, &mut rec, (2, -1), Some(b"K001"), lcode, &mut st);
        assert_eq!(&st, FileStatusKind::RecordLocked51.code().as_bytes());
    }
    assert_eq!(fio::file_unlock(Some(&ib), Some(&mut st), 0), 0);

    set_suite_env("COBLANG_SLEEP_SCALE_MS", "25");
    for retry_spec in [
        HirFileRetrySpec::Times(20),
        HirFileRetrySpec::Seconds(4),
        HirFileRetrySpec::Forever,
    ] {
        let ib_cl = ib.clone();
        let (tx_locked, rx_locked) = mpsc::channel::<()>();
        let unlocker = thread::spawn(move || {
            let mut w_st = [0_u8; 2];
            let mut w_rec = [0_u8; 8];
            open_ok(&ib_cl, 2);
            let _ignored = read_with(&ib_cl, &mut w_rec, (2, -1), Some(b"K001"), 1, &mut w_st);
            let _ignored = tx_locked.send(());
            thread::sleep(Duration::from_millis(8));
            let _ignored = fio::file_unlock(Some(&ib_cl), Some(&mut w_st), 0);
            close_ok(&ib_cl);
        });
        let _ignored = rx_locked.recv();
        let lcode = 1 | retry_spec.encode_abi_bits();
        let _ignored = read_with(&ia, &mut rec, (2, -1), Some(b"K001"), lcode, &mut st);
        let _ignored = unlocker.join();
        assert_eq!(&st, b"00");
        assert_eq!(fio::file_unlock(Some(&ia), Some(&mut st), 0), 0);
    }
    unset_suite_env("COBLANG_SLEEP_SCALE_MS");
    close_all_open_connectors();

    fs::remove_dir_all(&dir)?;
    Ok(())
}
