//! Unit and integration tests for `coblang-fileio` storage backends and `LINAGE` pagination.
//!
//! Covers `OsFileSystem`, `InMemoryFileSystem`, `FileLockRegistry`, and `LinagePaginationState`.

use std::collections::BTreeSet;
use std::io::{ErrorKind, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use coblang_common::{CoblangError, FileConnectorId, FileStatusKind, RecordLockSlotOffset, Result};
use coblang_fileio::{
    AccessMode, AdvancingPhase, AdvancingSpec, CloseDisposition, FileLockRegistry, FilePresence,
    InMemoryFileSystem, LinagePaginationState, LinageParams, LockMode, LockOutcome, OpenMode,
    OsFileSystem, OsRecordLockPort, PageOverflowOutcome, ReadLockPolicy, RecordByteLen,
    RecordLayout, RecordLockAttempt, RecordLockKind, RelativeFileConfig, RelativeFileEngine,
    RelativeSlotJournal, StorageBackend, StorageOpenRequest,
};

/// Monotonic sequence counter for isolated per-test OS temporary files.
static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Allocates a unique temporary file path under `std::env::temp_dir()`.
///
/// # Arguments
///
/// * `stem` - Descriptive test file stem.
fn unique_temp_path(stem: &str) -> PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    std::env::temp_dir().join(format!("coblang_fileio_{pid}_{seq}_{stem}.tmp"))
}

/// Exercises every [`StorageOpenRequest`] and [`RandomAccessStream`] operation on [`OsFileSystem`].
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn os_filesystem_all_open_modes_and_stream_ops() -> Result<()> {
    let mut os = OsFileSystem;
    let path = unique_temp_path("os_ops");
    let _ignored = std::fs::remove_file(&path);

    assert_eq!(os.path_exists(&path), FilePresence::Absent);
    assert!(os.open_stream(&path, StorageOpenRequest::ReadOnly).is_err());
    assert!(os.remove_path(&path).is_err());

    {
        let mut s = os.open_stream(&path, StorageOpenRequest::CreateTruncateWrite)?;
        s.write_bytes(b"ABCD")?;
        s.flush_bytes()?;
    }
    assert_eq!(os.path_exists(&path), FilePresence::Present);

    {
        let mut s = os.open_stream(&path, StorageOpenRequest::AppendExisting)?;
        s.write_bytes(b"EF")?;
        s.flush_bytes()?;
    }

    {
        let mut s = os.open_stream(&path, StorageOpenRequest::ReadWriteExisting)?;
        assert_eq!(s.seek_pos(SeekFrom::Start(2))?, 2);
        s.write_bytes(b"xy")?;
        s.flush_bytes()?;
    }

    {
        let mut s = os.open_stream(&path, StorageOpenRequest::ReadOnly)?;
        let mut buf = [0_u8; 6];
        let n = s.read_bytes(&mut buf)?;
        assert_eq!(n, 6);
        assert_eq!(&buf, b"ABxyEF");
    }

    os.remove_path(&path)?;
    assert_eq!(os.path_exists(&path), FilePresence::Absent);

    {
        let mut s = os.open_stream(&path, StorageOpenRequest::ReadWriteCreate)?;
        s.write_bytes(b"12")?;
        s.flush_bytes()?;
    }
    os.remove_path(&path)?;

    {
        let mut s = os.open_stream(&path, StorageOpenRequest::AppendCreate)?;
        s.write_bytes(b"34")?;
        s.flush_bytes()?;
    }
    os.remove_path(&path)?;
    Ok(())
}

/// Exercises [`InMemoryFileSystem`], [`InMemoryStream`], read-only paths, seeks, and fault injection.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn in_memory_filesystem_all_modes_seeks_and_faults() -> Result<()> {
    let mut fs = InMemoryFileSystem::new();
    let p = Path::new("/mem/a.dat");
    assert_eq!(fs.path_exists(p), FilePresence::Absent);
    assert_eq!(fs.snapshot(p), None);

    assert!(fs.open_stream(p, StorageOpenRequest::ReadOnly).is_err());
    assert!(
        fs.open_stream(p, StorageOpenRequest::ReadWriteExisting)
            .is_err()
    );
    assert!(
        fs.open_stream(p, StorageOpenRequest::AppendExisting)
            .is_err()
    );
    assert!(fs.remove_path(p).is_err());

    fs.seed_file(p, b"HELLO");
    assert_eq!(fs.path_exists(p), FilePresence::Present);
    assert_eq!(fs.snapshot(p), Some(b"HELLO".to_vec()));

    {
        let mut ro = fs.open_stream(p, StorageOpenRequest::ReadOnly)?;
        assert!(ro.write_bytes(b"X").is_err());
        assert_eq!(ro.seek_pos(SeekFrom::End(-2))?, 3);
        assert_eq!(ro.seek_pos(SeekFrom::Current(-1))?, 2);
        assert!(ro.seek_pos(SeekFrom::Current(-10)).is_err());
        let mut out = [0_u8; 3];
        assert_eq!(ro.read_bytes(&mut out)?, 3);
        assert_eq!(&out, b"LLO");
        assert_eq!(ro.seek_pos(SeekFrom::Start(100))?, 100);
        assert_eq!(ro.read_bytes(&mut out)?, 0);
    }

    {
        let mut rw = fs.open_stream(p, StorageOpenRequest::ReadWriteExisting)?;
        assert_eq!(rw.seek_pos(SeekFrom::Start(5))?, 5);
        rw.write_bytes(b"_WORLD")?;
        rw.flush_bytes()?;
        #[cfg(target_pointer_width = "64")]
        {
            let _ignored = rw.seek_pos(SeekFrom::Start(usize::MAX as u64))?;
            assert!(rw.write_bytes(b"AB").is_err());
        }
    }
    assert_eq!(fs.snapshot(p), Some(b"HELLO_WORLD".to_vec()));

    let p2 = Path::new("/mem/b.dat");
    {
        let mut ap = fs.open_stream(p2, StorageOpenRequest::AppendCreate)?;
        ap.write_bytes(b"ONE")?;
    }
    {
        let mut ap2 = fs.open_stream(p2, StorageOpenRequest::AppendExisting)?;
        ap2.write_bytes(b"TWO")?;
    }
    assert_eq!(fs.snapshot(p2), Some(b"ONETWO".to_vec()));

    let p3 = Path::new("/mem/c.dat");
    {
        let mut rwc = fs.open_stream(p3, StorageOpenRequest::ReadWriteCreate)?;
        rwc.write_bytes(b"NEW")?;
    }
    {
        let mut trunc = fs.open_stream(p3, StorageOpenRequest::CreateTruncateWrite)?;
        trunc.write_bytes(b"T")?;
    }
    assert_eq!(fs.snapshot(p3), Some(b"T".to_vec()));

    fs.mark_read_only(p3);
    assert!(
        fs.open_stream(p3, StorageOpenRequest::CreateTruncateWrite)
            .is_err()
    );
    assert!(fs.remove_path(p3).is_err());
    assert!(fs.open_stream(p3, StorageOpenRequest::ReadOnly).is_ok());

    fs.inject_fault_after(0, ErrorKind::TimedOut);
    assert!(fs.open_stream(p3, StorageOpenRequest::ReadOnly).is_err());

    fs.inject_fault_after(1, ErrorKind::StorageFull);
    assert!(fs.remove_path(p2).is_ok());
    assert!(fs.remove_path(p).is_err());

    fs.inject_fault_after(0, ErrorKind::TimedOut);
    assert!(fs.open_stream(p, StorageOpenRequest::ReadOnly).is_err());
    Ok(())
}

/// Exercises all file-sharing (`"61"`) and record-locking (`"51"`) paths in [`FileLockRegistry`].
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn file_lock_registry_sharing_and_record_locks() -> Result<()> {
    let reg = FileLockRegistry::new();
    let p = Path::new("/locks/rel.dat");
    let c1 = FileConnectorId::new(1);
    let c2 = FileConnectorId::new(2);

    assert_eq!(reg.held_lock_count(p, c1), 0);
    assert_eq!(
        reg.check_not_locked_by_other(p, c1, 1),
        LockOutcome::Granted
    );
    assert_eq!(
        reg.check_not_locked_by_other(p, c1, 1),
        LockOutcome::Granted
    );
    reg.unregister_close(p, c1);
    reg.release_single_lock(p, c1, 1);
    reg.release_all_record_locks(p, c1);

    assert_eq!(
        reg.register_open(p, c1, LockMode::Automatic),
        LockOutcome::Granted
    );
    assert_eq!(
        reg.register_open(p, c1, LockMode::Exclusive),
        LockOutcome::Granted
    );
    assert_eq!(
        reg.register_open(p, c2, LockMode::Automatic),
        LockOutcome::Denied(FileStatusKind::FileSharingConflict61)
    );
    reg.unregister_close(p, c1);

    assert_eq!(
        reg.register_open(p, c1, LockMode::Manual),
        LockOutcome::Granted
    );
    assert_eq!(
        reg.register_open(p, c2, LockMode::Exclusive),
        LockOutcome::Denied(FileStatusKind::FileSharingConflict61)
    );
    assert_eq!(
        reg.register_open(p, c2, LockMode::Manual),
        LockOutcome::Granted
    );

    assert_eq!(reg.acquire_record_lock(p, c1, 7), LockOutcome::Granted);
    assert_eq!(reg.acquire_record_lock(p, c1, 7), LockOutcome::Granted);
    assert_eq!(reg.held_lock_count(p, c1), 1);
    assert_eq!(
        reg.check_not_locked_by_other(p, c1, 7),
        LockOutcome::Granted
    );
    assert_eq!(
        reg.check_not_locked_by_other(p, c2, 7),
        LockOutcome::Denied(FileStatusKind::RecordLocked51)
    );
    assert_eq!(
        reg.acquire_record_lock(p, c2, 7),
        LockOutcome::Denied(FileStatusKind::RecordLocked51)
    );

    reg.release_single_lock(p, c2, 7);
    assert_eq!(reg.held_lock_count(p, c1), 1);
    reg.release_single_lock(p, c1, 7);
    assert_eq!(reg.held_lock_count(p, c1), 0);

    assert_eq!(reg.acquire_record_lock(p, c1, 3), LockOutcome::Granted);
    assert_eq!(reg.acquire_record_lock(p, c2, 4), LockOutcome::Granted);
    reg.release_all_record_locks(p, c1);
    assert_eq!(reg.held_lock_count(p, c1), 0);
    assert_eq!(reg.held_lock_count(p, c2), 1);

    reg.unregister_close(p, c1);
    reg.unregister_close(p, c2);
    assert_eq!(reg.held_lock_count(p, c2), 0);
    core::hint::black_box(Ok(()))
}

/// Exercises [`LinageParams`] validation and [`LinagePaginationState`] `BEFORE`/`AFTER` & `EOP` rules.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn linage_pagination_before_after_footing_overflow_and_dynamic_relatch() -> Result<()> {
    assert!(LinageParams::try_new(0, None, 0, 0).is_err());
    assert!(LinageParams::try_new(10, Some(0), 0, 0).is_err());
    assert!(LinageParams::try_new(10, Some(11), 0, 0).is_err());

    let p_no_foot = LinageParams::try_new(4, None, 2, 1)?;
    assert_eq!(p_no_foot.body_lines(), 4);
    assert_eq!(p_no_foot.footing_at(), None);
    assert_eq!(p_no_foot.lines_at_top(), 2);
    assert_eq!(p_no_foot.lines_at_bottom(), 1);
    assert_eq!(p_no_foot.total_page_lines(), 7);
    assert!(!p_no_foot.is_in_footing(4));

    let p_with_foot = LinageParams::try_new(5, Some(4), 1, 2)?;
    assert!(p_with_foot.is_in_footing(4));
    assert!(!p_with_foot.is_in_footing(3));

    let (mut st, top) = LinagePaginationState::open_page(p_with_foot);
    assert_eq!(top, vec![0x0A]);
    assert_eq!(st.linage_counter(), 1);
    assert_eq!(st.active_params(), p_with_foot);
    assert_eq!(st.finish_on_close(), Vec::<u8>::new());

    let r0 = st.write_record(
        b"H0",
        AdvancingSpec::Lines {
            phase: AdvancingPhase::After,
            count: 0,
        },
    );
    assert_eq!(r0.linage_counter, 1);
    assert_eq!(r0.framed_bytes, b"H0");
    assert_eq!(r0.page_overflow, PageOverflowOutcome::WithinPage);

    let r0_overprint = st.write_record(
        b"H1",
        AdvancingSpec::Lines {
            phase: AdvancingPhase::After,
            count: 0,
        },
    );
    assert_eq!(r0_overprint.framed_bytes, vec![0x0D, b'H', b'1']);

    let r_def = st.write_record(b"L2", AdvancingSpec::DefaultSingleLine);
    assert_eq!(r_def.linage_counter, 2);
    assert_eq!(r_def.page_overflow, PageOverflowOutcome::WithinPage);

    let r_foot = st.write_record(
        b"L4",
        AdvancingSpec::Lines {
            phase: AdvancingPhase::After,
            count: 2,
        },
    );
    assert_eq!(r_foot.linage_counter, 4);
    assert_eq!(r_foot.page_overflow, PageOverflowOutcome::EndOfPageReached);

    st.set_next_page_params(p_no_foot);
    assert_eq!(st.active_params(), p_with_foot);

    let r_ovf = st.write_record(
        b"P2L1",
        AdvancingSpec::Lines {
            phase: AdvancingPhase::After,
            count: 2,
        },
    );
    assert_eq!(r_ovf.linage_counter, 1);
    assert_eq!(r_ovf.page_overflow, PageOverflowOutcome::EndOfPageReached);
    assert_eq!(st.active_params(), p_no_foot);

    verify_linage_before_and_page_variants()?;
    Ok(())
}

/// Exercises `BEFORE ADVANCING` (`0`, `n`, overflow, `PAGE`) and `AFTER ADVANCING PAGE` (`FOOTING AT 1`).
///
/// # Errors
///
/// Returns `CoblangError` if `try_new` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_linage_before_and_page_variants() -> Result<()> {
    let p_foot1 = LinageParams::try_new(3, Some(1), 0, 0)?;
    let (mut st, _) = LinagePaginationState::open_page(p_foot1);

    let ap = st.write_record(
        b"A",
        AdvancingSpec::Page {
            phase: AdvancingPhase::After,
        },
    );
    assert_eq!(ap.linage_counter, 1);
    assert_eq!(ap.page_overflow, PageOverflowOutcome::EndOfPageReached);

    let b_after_print = st.write_record(
        b"B",
        AdvancingSpec::Lines {
            phase: AdvancingPhase::Before,
            count: 0,
        },
    );
    assert_eq!(b_after_print.framed_bytes, vec![0x0D, b'B', 0x0D]);
    assert_eq!(b_after_print.linage_counter, 1);
    assert_eq!(
        b_after_print.page_overflow,
        PageOverflowOutcome::EndOfPageReached
    );

    let bp_foot = st.write_record(
        b"C",
        AdvancingSpec::Page {
            phase: AdvancingPhase::Before,
        },
    );
    assert_eq!(bp_foot.linage_counter, 1);
    assert_eq!(bp_foot.page_overflow, PageOverflowOutcome::EndOfPageReached);

    let p_plain = LinageParams::try_new(3, None, 0, 0)?;
    let (mut st2, _) = LinagePaginationState::open_page(p_plain);
    let b1 = st2.write_record(
        b"L1",
        AdvancingSpec::Lines {
            phase: AdvancingPhase::Before,
            count: 1,
        },
    );
    assert_eq!(b1.linage_counter, 2);
    assert_eq!(b1.page_overflow, PageOverflowOutcome::WithinPage);

    let b_ovf = st2.write_record(
        b"L2",
        AdvancingSpec::Lines {
            phase: AdvancingPhase::Before,
            count: 5,
        },
    );
    assert_eq!(b_ovf.linage_counter, 1);
    assert_eq!(b_ovf.page_overflow, PageOverflowOutcome::EndOfPageReached);

    let ap_plain = st2.write_record(
        b"P",
        AdvancingSpec::Page {
            phase: AdvancingPhase::After,
        },
    );
    assert_eq!(ap_plain.page_overflow, PageOverflowOutcome::WithinPage);

    let bp_after_text = st2.write_record(
        b"Q",
        AdvancingSpec::Page {
            phase: AdvancingPhase::Before,
        },
    );
    assert_eq!(bp_after_text.page_overflow, PageOverflowOutcome::WithinPage);

    let _ignored = st2.write_record(b"END", AdvancingSpec::NoneRaw);
    assert_eq!(st2.finish_on_close(), vec![0x0A]);
    Ok(())
}

/// Deterministic fault-injecting [`OsRecordLockPort`] simulating cross-process contention and OS errors.
#[derive(Debug, Default)]
struct MockRecordLockPort {
    /// Set of slots currently held by an external OS process (`"51"` contention).
    external_locks: Mutex<BTreeSet<RecordLockSlotOffset>>,
    /// When `true`, `try_acquire_record_lock` fails with [`CoblangError::OsRecordLock`].
    fail_acquire: AtomicBool,
    /// When `true`, `release_record_lock` fails with [`CoblangError::OsRecordLock`].
    fail_release: AtomicBool,
}

impl OsRecordLockPort for MockRecordLockPort {
    /// Simulates cross-process byte-range lock acquisition or error injection.
    ///
    /// # Arguments
    ///
    /// * `path` - Target file path.
    /// * `slot` - Requested byte-range slot.
    /// * `_kind` - Shared vs exclusive lock mode.
    fn try_acquire_record_lock(
        &self,
        path: &Path,
        slot: RecordLockSlotOffset,
        _kind: RecordLockKind,
    ) -> Result<RecordLockAttempt> {
        if self.fail_acquire.load(Ordering::Relaxed) {
            return Err(CoblangError::OsRecordLock {
                path: path.to_path_buf(),
                offset: slot.get(),
                reason: String::from("injected acquire fault"),
            });
        }
        let ext = self
            .external_locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if ext.contains(&slot) {
            Ok(RecordLockAttempt::Contended51)
        } else {
            Ok(RecordLockAttempt::Granted)
        }
    }

    /// Simulates cross-process byte-range unlock or error injection.
    ///
    /// # Arguments
    ///
    /// * `path` - Target file path.
    /// * `slot` - Slot to unlock.
    fn release_record_lock(&self, path: &Path, slot: RecordLockSlotOffset) -> Result<()> {
        if self.fail_release.load(Ordering::Relaxed) {
            return Err(CoblangError::OsRecordLock {
                path: path.to_path_buf(),
                offset: slot.get(),
                reason: String::from("injected release fault"),
            });
        }
        Ok(())
    }
}

/// Exercises `OsRecordLockPort`, cross-process `"51"` contention, and `CoblangError::OsRecordLock` fault branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn mock_os_record_lock_port_contention_and_fault_injection() -> Result<()> {
    let mock = Arc::new(MockRecordLockPort::default());
    let reg = FileLockRegistry::with_os_port(Arc::clone(&mock) as Arc<dyn OsRecordLockPort>);
    let p = Path::new("/locks/isam_cross_proc.dat");
    let c1 = FileConnectorId::new(10);
    let c2 = FileConnectorId::new(20);
    let s1 = RecordLockSlotOffset::from_key_bytes(b"CUST-0001");
    let s2 = RecordLockSlotOffset::from_key_bytes(b"CUST-0002");

    mock.external_locks
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(s1);
    assert_eq!(
        reg.check_slot_not_locked_by_other(p, c1, s1),
        LockOutcome::Denied(FileStatusKind::RecordLocked51)
    );
    assert_eq!(
        reg.try_acquire_record_lock_slot(p, c1, s1, RecordLockKind::Exclusive)?,
        LockOutcome::Denied(FileStatusKind::RecordLocked51)
    );
    mock.external_locks
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();

    assert_eq!(
        reg.try_acquire_record_lock_slot(p, c1, s1, RecordLockKind::Shared)?,
        LockOutcome::Granted
    );
    assert_eq!(
        reg.try_acquire_record_lock_slot(p, c1, s1, RecordLockKind::Exclusive)?,
        LockOutcome::Granted
    );
    assert_eq!(
        reg.try_acquire_record_lock_slot(p, c2, s1, RecordLockKind::Exclusive)?,
        LockOutcome::Denied(FileStatusKind::RecordLocked51)
    );
    assert_eq!(
        reg.acquire_record_lock_slot(p, c1, s2),
        LockOutcome::Granted
    );

    mock.fail_acquire.store(true, Ordering::Relaxed);
    let s3 = RecordLockSlotOffset::from_key_bytes(b"CUST-0003");
    assert_eq!(
        reg.check_slot_not_locked_by_other(p, c1, s3),
        LockOutcome::Denied(FileStatusKind::PermanentError30)
    );
    assert!(
        reg.try_acquire_record_lock_slot(p, c1, s3, RecordLockKind::Exclusive)
            .is_err()
    );
    assert_eq!(
        reg.acquire_record_lock_slot(p, c1, s3),
        LockOutcome::Denied(FileStatusKind::PermanentError30)
    );
    mock.fail_acquire.store(false, Ordering::Relaxed);

    mock.fail_release.store(true, Ordering::Relaxed);
    assert!(mock.release_all_for_connector(p, &[s1, s2]).is_err());
    reg.release_single_lock_slot(p, c1, s1);
    reg.release_all_record_locks(p, c1);
    mock.fail_release.store(false, Ordering::Relaxed);
    assert!(mock.release_all_for_connector(p, &[s1]).is_ok());
    Ok(())
}

/// Exercises `RelativeSlotJournal` slot-level delta undo logging, commit checkpointing, and `O(dirty_slots)` rollback.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn relative_slot_journal_delta_commit_and_rollback() -> Result<()> {
    let path = unique_temp_path("rel_slot_journal");
    let rec_len = RecordByteLen::try_new(8)?;
    let cfg = RelativeFileConfig::new(
        "REL-FILE",
        FileConnectorId::new(77),
        AccessMode::Dynamic,
        RecordLayout::Fixed {
            record_len: rec_len,
            padding_byte: b' ',
        },
    );
    let mut eng = RelativeFileEngine::new(cfg);

    // Seed 2 committed records.
    assert_eq!(
        eng.open(&path, OpenMode::Output),
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        eng.write_keyed(1, b"SLOT0001").status,
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        eng.write_keyed(2, b"SLOT0002").status,
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        eng.close(CloseDisposition::Normal),
        FileStatusKind::Success00.code()
    );

    let journal = RelativeSlotJournal::shared();
    assert!(
        !journal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .rollback_on_path(&path)?
    );

    // Open I-O with `RelativeSlotJournal`, overwrite slot 1 twice, delete slot 2, and append slot 4.
    eng.set_undo_journal(Some(Arc::clone(&journal)));
    assert_eq!(
        eng.open(&path, OpenMode::Io),
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        eng.rewrite_record(Some(1), b"MUT1-A  "),
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        eng.rewrite_record(Some(1), b"MUT1-B  "),
        FileStatusKind::Success00.code()
    );
    assert_eq!(eng.delete_record(Some(2)), FileStatusKind::Success00.code());
    assert_eq!(
        eng.write_keyed(4, b"APPEND04").status,
        FileStatusKind::Success00.code()
    );
    {
        let g = journal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(g.is_active());
        assert_eq!(g.logged_slot_count(), 2);
    }
    assert_eq!(
        eng.close(CloseDisposition::Normal),
        FileStatusKind::Success00.code()
    );

    // Roll back on disk: slots 1 & 2 restored, newly appended slot 4 truncated!
    assert!(
        journal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .rollback_on_path(&path)?
    );
    eng.set_undo_journal(None);
    assert_eq!(
        eng.open(&path, OpenMode::Input),
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        eng.read_random(1, ReadLockPolicy::DefaultLock)
            .record
            .as_deref(),
        Some(b"SLOT0001".as_slice())
    );
    assert_eq!(
        eng.read_random(2, ReadLockPolicy::DefaultLock)
            .record
            .as_deref(),
        Some(b"SLOT0002".as_slice())
    );
    assert_eq!(
        eng.read_random(4, ReadLockPolicy::DefaultLock).status,
        FileStatusKind::RecordNotFound23.code()
    );
    assert_eq!(
        eng.close(CloseDisposition::Normal),
        FileStatusKind::Success00.code()
    );
    let _ignored = std::fs::remove_file(&path);
    Ok(())
}

/// Exercises `RelativeSlotJournal::commit_checkpoint` clearing active delta undo state.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn relative_slot_journal_commit_checkpoint() -> Result<()> {
    let path = unique_temp_path("rel_slot_commit");
    let rec_len = RecordByteLen::try_new(8)?;
    let cfg = RelativeFileConfig::new(
        "REL-FILE",
        FileConnectorId::new(78),
        AccessMode::Dynamic,
        RecordLayout::Fixed {
            record_len: rec_len,
            padding_byte: b' ',
        },
    );
    let mut eng = RelativeFileEngine::new(cfg);
    assert_eq!(
        eng.open(&path, OpenMode::Output),
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        eng.write_keyed(1, b"SLOT0001").status,
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        eng.close(CloseDisposition::Normal),
        FileStatusKind::Success00.code()
    );

    let journal = RelativeSlotJournal::shared();
    eng.set_undo_journal(Some(Arc::clone(&journal)));
    assert_eq!(
        eng.open(&path, OpenMode::Io),
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        eng.rewrite_record(Some(1), b"COMMIT01"),
        FileStatusKind::Success00.code()
    );
    {
        let mut g = journal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(g.is_active());
        g.commit_checkpoint();
        assert!(!g.is_active());
        assert_eq!(g.logged_slot_count(), 0);
    }
    assert_eq!(
        eng.close(CloseDisposition::Normal),
        FileStatusKind::Success00.code()
    );
    let _ignored = std::fs::remove_file(&path);
    Ok(())
}

/// Mock [`coblang_fileio::RandomAccessStream`] reporting a near-`u64::MAX` length aligned to 10-byte slots.
#[derive(Debug)]
struct NearMaxSlotStream;

impl coblang_fileio::RandomAccessStream for NearMaxSlotStream {
    /// Reports an occupied slot header (`0x01`) so `highest_occupied_slot` finishes in one probe.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination byte slice.
    fn read_bytes(&mut self, buf: &mut [u8]) -> Result<usize> {
        buf.fill(0);
        if let Some(first) = buf.first_mut() {
            *first = 1;
        }
        Ok(buf.len())
    }

    /// Discards written bytes.
    ///
    /// # Arguments
    ///
    /// * `buf` - Source byte slice.
    fn write_bytes(&mut self, buf: &[u8]) -> Result<()> {
        _ = buf;
        Ok(())
    }

    /// No-op flush.
    fn flush_bytes(&mut self) -> Result<()> {
        Ok(())
    }

    /// Reports `(u64::MAX / 10) * 10` on `SeekFrom::End(0)` and `0` otherwise.
    ///
    /// # Arguments
    ///
    /// * `pos` - Requested [`SeekFrom`] target.
    fn seek_pos(&mut self, pos: SeekFrom) -> Result<u64> {
        match pos {
            SeekFrom::End(_) => Ok((u64::MAX / 10) * 10),
            SeekFrom::Start(off) => Ok(off),
            SeekFrom::Current(_) => Ok(0),
        }
    }
}

/// Mock [`StorageBackend`] returning [`NearMaxSlotStream`] handles.
#[derive(Debug)]
struct NearMaxSlotBackend;

impl StorageBackend for NearMaxSlotBackend {
    /// Reports the target file as present.
    ///
    /// # Arguments
    ///
    /// * `path` - Queried file path.
    fn path_exists(&self, path: &Path) -> FilePresence {
        _ = path;
        FilePresence::Present
    }

    /// Opens a [`NearMaxSlotStream`].
    ///
    /// # Arguments
    ///
    /// * `path` - Target path.
    /// * `request` - Open request flags.
    fn open_stream(
        &mut self,
        path: &Path,
        request: StorageOpenRequest,
    ) -> Result<Box<dyn coblang_fileio::RandomAccessStream>> {
        _ = (path, request);
        Ok(Box::new(NearMaxSlotStream))
    }

    /// No-op remove.
    ///
    /// # Arguments
    ///
    /// * `path` - Target path.
    fn remove_path(&mut self, path: &Path) -> Result<()> {
        _ = path;
        Ok(())
    }
}

/// Exercises the `checked_mul` `u64` overflow guard inside `record_slot_before_image_if_needed`
/// when `RelativeSlotJournal` is active near `u64::MAX` byte length.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn relative_slot_journal_near_u64_max_offset_overflow_guard() -> Result<()> {
    let rec_len = RecordByteLen::try_new(5)?;
    let cfg = RelativeFileConfig::new(
        "REL-MAX",
        FileConnectorId::new(79),
        AccessMode::Random,
        RecordLayout::Fixed {
            record_len: rec_len,
            padding_byte: b' ',
        },
    );
    let mut eng = RelativeFileEngine::with_backend(
        cfg,
        Box::new(NearMaxSlotBackend),
        FileLockRegistry::new(),
    );
    let journal = RelativeSlotJournal::shared();
    eng.set_undo_journal(Some(journal));
    assert_eq!(
        eng.open(Path::new("/near_max.rel"), OpenMode::Io),
        FileStatusKind::Success00.code()
    );
    let overflow_slot = (u64::MAX / 10) + 2;
    let out = eng.write_keyed(overflow_slot, b"HELLO");
    assert_eq!(out.status, FileStatusKind::BoundaryViolation24.code());
    assert_eq!(
        eng.close(CloseDisposition::Normal),
        FileStatusKind::Success00.code()
    );
    Ok(())
}

/// Mock [`OsRecordLockPort`] simulating a concurrent writer updating slot 1 immediately before
/// releasing the record lock, plus optional contention (`Contended51`) on `acquire_record_lock`.
#[derive(Debug)]
struct ConcurrentRewriteLockPort {
    /// Physical temporary relative file path updated when the lock is acquired.
    target_path: PathBuf,
    /// When `true`, denies lock acquisition with [`RecordLockAttempt::Contended51`].
    deny_next: AtomicBool,
}

impl OsRecordLockPort for ConcurrentRewriteLockPort {
    /// Simulates either cross-process contention (`"51"`) or a concurrent slot-1 `REWRITE` just
    /// prior to granting the lock.
    ///
    /// # Arguments
    ///
    /// * `_path` - Target file path.
    /// * `_slot` - Byte-range record lock slot.
    /// * `_kind` - Shared or exclusive lock mode.
    fn try_acquire_record_lock(
        &self,
        _path: &Path,
        _slot: RecordLockSlotOffset,
        _kind: RecordLockKind,
    ) -> Result<RecordLockAttempt> {
        if self.deny_next.load(Ordering::SeqCst) {
            return Ok(RecordLockAttempt::Contended51);
        }
        let mut os_fs = OsFileSystem;
        let mut stream =
            os_fs.open_stream(&self.target_path, StorageOpenRequest::ReadWriteExisting)?;
        let _ignored = stream.seek_pos(SeekFrom::Start(5))?;
        stream.write_bytes(b"000CX")?;
        stream.flush_bytes()?;
        Ok(RecordLockAttempt::Granted)
    }

    /// Releases a previously granted mock record lock.
    ///
    /// # Arguments
    ///
    /// * `_path` - Target file path.
    /// * `_slot` - Byte-range record lock slot.
    fn release_record_lock(&self, _path: &Path, _slot: RecordLockSlotOffset) -> Result<()> {
        Ok(())
    }
}

/// Verifies that `RelativeFileEngine::read_random` with `WithLock` propagates `"51"` when atomic
/// `acquire_record_lock` contends and refreshes slot payload bytes after acquiring the lock.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn relative_read_with_lock_atomic_contention_and_post_lock_payload_refresh() -> Result<()> {
    let vpath = unique_temp_path("rel_toctou");
    let _ignored = std::fs::remove_file(&vpath);
    let rec_len = RecordByteLen::try_new(5)?;
    let port = Arc::new(ConcurrentRewriteLockPort {
        target_path: vpath.clone(),
        deny_next: AtomicBool::new(false),
    });
    let locks = FileLockRegistry::with_os_port(port.clone());

    let mut cfg = RelativeFileConfig::new(
        "REL-LOCK-TOCTOU",
        FileConnectorId::new(88),
        AccessMode::Random,
        RecordLayout::Fixed {
            record_len: rec_len,
            padding_byte: b' ',
        },
    );
    cfg.lock_mode = LockMode::Manual;
    let mut eng = RelativeFileEngine::with_backend(cfg, Box::new(OsFileSystem), locks);
    assert_eq!(eng.open(&vpath, OpenMode::Output).as_str(), "00");
    assert_eq!(eng.write_keyed(1, b"000XX").status.as_str(), "00");
    assert_eq!(eng.close(CloseDisposition::Normal).as_str(), "00");

    assert_eq!(eng.open(&vpath, OpenMode::Io).as_str(), "00");
    port.deny_next.store(true, Ordering::SeqCst);
    assert_eq!(
        eng.read_random(1, ReadLockPolicy::WithLock).status.as_str(),
        "51"
    );

    port.deny_next.store(false, Ordering::SeqCst);
    let refreshed = eng.read_random(1, ReadLockPolicy::WithLock);
    assert_eq!(refreshed.status.as_str(), "00");
    assert_eq!(refreshed.record.as_deref(), Some(b"000CX".as_slice()));
    assert_eq!(eng.close(CloseDisposition::Normal).as_str(), "00");
    let _ignored = std::fs::remove_file(&vpath);
    Ok(())
}
