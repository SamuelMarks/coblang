//! Exhaustive unit and integration tests for Phase G2 `COBLWAL1` undo write-ahead journaling,
//! cross-process `tx_generation` cache invalidation, `WITH BULK-ADDITION` / WASI write coalescing,
//! and multi-connector / cross-process `ISAM` record locking (`"51"`).

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use coblang_common::{
    CleanPagePoolCapacity, FileConnectorId, FileStatusKind, Result, WalGeneration,
};
use coblang_fileio::{FileLockRegistry, LockMode, ReadLockPolicy};
use coblang_isam::{
    CleanPageCacheCapacity, CloseDisposition, CollatingSequence, DuplicateKeyPolicy,
    FileHeaderState, FileOptionality, InMemoryWalStorage, IsamAccessMode, IsamFile, IsamOpenMode,
    IsamSchema, KeyIndexId, KeySegmentSpec, KeySpec, MemoryDisk, OsWalStorage, PAGE_SIZE, PageId,
    PageIo as _, PageWritePolicy, RecordBounds, SharedCacheCoherency, WAL_FRAME_BYTES,
    WAL_HEADER_BYTES, WalAttachMode, WalHeader, WalJournal, WalStoragePort, WalUndoFrame,
};

/// Monotonic sequence number for isolated temporary test directories.
static WAL_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

/// Allocates an isolated temporary directory for `COBLISAM` + `COBLWAL1` disk tests.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
fn make_wal_temp_dir() -> Result<PathBuf> {
    let seq = WAL_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-isam-wal-{}-{seq}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Builds a standard 16-byte fixed-record `IsamSchema` with a 4-byte primary key at offset `0`.
///
/// # Errors
///
/// Returns `CoblangError` if `fixed`, `try_new` or a downstream fallible operation fails.
fn sample_schema() -> Result<IsamSchema> {
    let bounds = RecordBounds::fixed(16)?;
    let seg = KeySegmentSpec::try_new(0, 4)?;
    let pk = KeySpec::try_new(vec![seg], DuplicateKeyPolicy::Unique)?;
    IsamSchema::try_new(bounds, pk, Vec::new(), CollatingSequence::native())
}

/// Verifies `WalHeader`, `WalUndoFrame`, `InMemoryWalStorage`, `OsWalStorage`, and `WalJournal` error & corruption branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wal_codec_and_storage_error_branches() -> Result<()> {
    assert!(WalHeader::decode(&[0_u8; 10], "short.wal").is_err());
    assert!(WalHeader::decode(&[b'X'; WAL_HEADER_BYTES], "magic.wal").is_err());

    let gen1 = WalGeneration::INITIAL;
    let valid_hdr = WalHeader {
        is_active: true,
        base_tx_generation: gen1,
        original_page_count: 3,
        frame_count: 1,
    };
    let encoded_hdr = valid_hdr.encode();
    assert_eq!(WalHeader::decode(&encoded_hdr, "ok.wal")?, valid_hdr);

    let mut bad_ver = encoded_hdr.clone();
    for b in bad_ver.iter_mut().skip(8).take(1) {
        *b = 99;
    }
    assert!(WalHeader::decode(&bad_ver, "ver.wal").is_err());

    let mut bad_active = encoded_hdr.clone();
    for b in bad_active.iter_mut().skip(10).take(1) {
        *b = 2;
    }
    assert!(WalHeader::decode(&bad_active, "act.wal").is_err());

    let mut bad_crc = encoded_hdr.clone();
    for b in bad_crc.iter_mut().skip(20).take(1) {
        *b ^= 0xFF;
    }
    assert!(WalHeader::decode(&bad_crc, "crc.wal").is_err());

    let frame = WalUndoFrame {
        page_id: 2,
        before_image: Box::new([0xAB; PAGE_SIZE]),
    };
    let enc_frame = frame.encode();
    assert_eq!(enc_frame.len(), WAL_FRAME_BYTES);
    assert_eq!(WalUndoFrame::decode(&enc_frame, 1, "ok.wal")?, frame);
    assert!(WalUndoFrame::decode(&[0_u8; 12], 1, "short_f.wal").is_err());
    let mut corrupted_frame = enc_frame;
    for b in corrupted_frame.iter_mut().skip(16).take(1) {
        *b ^= 0x55;
    }
    assert!(WalUndoFrame::decode(&corrupted_frame, 1, "fcrc.wal").is_err());

    let mem = InMemoryWalStorage::new("mem.wal");
    assert_eq!(mem.label(), "mem.wal");
    assert!(!mem.exists()?);
    assert!(mem.write_at(u64::MAX - 2, b"overflow").is_err());
    mem.sync()?;

    let mut j = WalJournal::new(mem.clone());
    assert!(!j.is_active());
    assert!(
        j.record_before_image(PageId::HEADER, &[0; PAGE_SIZE])
            .is_err()
    );
    j.begin_transaction(gen1, 2)?;
    j.begin_transaction(gen1, 2)?;
    assert!(j.is_active());
    assert_eq!(j.storage().label(), "mem.wal");
    assert!(j.record_before_image(PageId::new(1), &[1; PAGE_SIZE])?);
    assert!(!j.record_before_image(PageId::new(1), &[1; PAGE_SIZE])?);
    assert!(!j.record_before_image(PageId::new(5), &[1; PAGE_SIZE])?);
    assert_eq!(j.logged_page_count(), 1);
    j.commit_checkpoint()?;
    assert!(!j.is_active());
    assert!(!mem.exists()?);

    let inactive_hdr = WalHeader {
        is_active: false,
        base_tx_generation: gen1,
        original_page_count: 1,
        frame_count: 0,
    };
    mem.set_raw_bytes(inactive_hdr.encode());
    let disk = MemoryDisk::new("rb.isam");
    let mut f = IsamFile::new_memory(
        disk,
        sample_schema()?,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(f.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert!(
        f.attach_wal_to_active_session(Box::new(mem.clone()))?
            .is_none()
    );
    assert!(!mem.exists()?);

    mem.set_raw_bytes(encoded_hdr);
    let mut f2 = IsamFile::new_memory(
        MemoryDisk::new("rb2.isam"),
        sample_schema()?,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(f2.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert!(f2.attach_wal_to_active_session(Box::new(mem)).is_err());

    // Legacy v1 header backward compatibility (`raw_tx_gen == 0` -> `WalGeneration::INITIAL`).
    let hdr_raw = FileHeaderState::new_empty(sample_schema()?).encode_page();
    assert_eq!(hdr_raw.first().copied(), Some(b'C'));
    let dir = make_wal_temp_dir()?;
    let os_wal = OsWalStorage::for_data_path(&dir.join("data.isam"));
    assert!(os_wal.wal_path().ends_with("data.isam.wal"));
    os_wal.sync()?;
    os_wal.clear()?;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Verifies `OsWalStorage`-backed `COMMIT`, `ROLLBACK`, leaf-split page truncation, and crash-safe `OPEN` recovery.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn isam_wal_commit_rollback_and_crash_recovery_on_disk() -> Result<()> {
    let dir = make_wal_temp_dir()?;
    let data_path = dir.join("acct.isam");
    let schema = sample_schema()?;

    let mut f = IsamFile::new_disk(
        &data_path,
        schema.clone(),
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    f.set_clean_page_cache_capacity(CleanPageCacheCapacity::from_pool_capacity(
        CleanPagePoolCapacity::DEFAULT_COMPACT,
    ));
    assert_eq!(f.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert_eq!(f.write(b"K001INITIAL-0001")?, FileStatusKind::Success00);
    assert_eq!(f.write(b"K002INITIAL-0002")?, FileStatusKind::Success00);
    assert_eq!(f.close(CloseDisposition::Normal), FileStatusKind::Success00);

    // Transaction 1: mutate + split pages, then ROLLBACK in O(dirty_pages).
    let mut rw = IsamFile::new_disk(
        &data_path,
        schema.clone(),
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(rw.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    let _ignored =
        rw.attach_wal_to_active_session(Box::new(OsWalStorage::for_data_path(&data_path)))?;
    assert!(!rw.has_active_wal_transaction());

    assert_eq!(rw.rewrite(b"K001MODIFIED-999")?, FileStatusKind::Success00);
    assert_eq!(
        rw.delete_by_primary_key(b"K002")?,
        FileStatusKind::Success00
    );
    for idx in 3..=260_u32 {
        let rec = format!("K{idx:03}EXTRA-{idx:06}");
        assert_eq!(rw.write(rec.as_bytes())?, FileStatusKind::Success00);
    }
    assert!(rw.has_active_wal_transaction());
    assert!(rw.rollback_wal_transaction()?);
    assert!(!rw.has_active_wal_transaction());
    assert_eq!(rw.record_count(), Some(2));
    let (st1, r1) = rw.read_by_key(KeyIndexId::PRIMARY, b"K001")?;
    assert_eq!(st1, FileStatusKind::Success00);
    assert_eq!(r1.as_deref(), Some(b"K001INITIAL-0001".as_slice()));
    let (st3, _) = rw.read_by_key(KeyIndexId::PRIMARY, b"K003")?;
    assert_eq!(st3, FileStatusKind::RecordNotFound23);

    // Transaction 2: mutate and COMMIT.
    assert_eq!(rw.write(b"K003COMMITTED-03")?, FileStatusKind::Success00);
    rw.commit_wal_transaction()?;
    assert!(!OsWalStorage::for_data_path(&data_path).exists()?);

    // Transaction 3: simulate crash (drop open handle without COMMIT/ROLLBACK while .wal is active),
    // then verify automatic crash recovery on next OPEN!
    assert_eq!(rw.rewrite(b"K003CRASH-DIRTY!")?, FileStatusKind::Success00);
    assert!(OsWalStorage::for_data_path(&data_path).exists()?);
    drop(rw);

    let mut recovered_file = IsamFile::new_disk(
        &data_path,
        schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(
        recovered_file.open(IsamOpenMode::Io)?,
        FileStatusKind::Success00
    );
    let rec_hdr = recovered_file
        .attach_wal_to_active_session(Box::new(OsWalStorage::for_data_path(&data_path)))?;
    assert!(rec_hdr.is_some());
    let (st_rec, r_rec) = recovered_file.read_by_key(KeyIndexId::PRIMARY, b"K003")?;
    assert_eq!(st_rec, FileStatusKind::Success00);
    assert_eq!(r_rec.as_deref(), Some(b"K003COMMITTED-03".as_slice()));
    assert_eq!(
        recovered_file.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );

    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Verifies cross-handle `tx_generation` cache invalidation, `write_coalescing`, and `"51"` record locking.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn isam_cross_handle_tx_generation_coalescing_and_record_locks() -> Result<()> {
    let dir = make_wal_temp_dir()?;
    let data_path = dir.join("shared.isam");
    let schema = sample_schema()?;
    let locks = FileLockRegistry::new();

    // Seed initial database using write coalescing (`WITH BULK-ADDITION`).
    let mut seed = IsamFile::new_disk(
        &data_path,
        schema.clone(),
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    seed.set_write_policy(PageWritePolicy::CoalesceDirtyPages);
    assert_eq!(seed.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert_eq!(seed.write(b"A001VALUE-000001")?, FileStatusKind::Success00);
    assert_eq!(seed.write(b"A002VALUE-000002")?, FileStatusKind::Success00);
    seed.sync_flush()?;
    assert_eq!(
        seed.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );

    // Open two concurrent shared I-O handles (simulating two connectors / processes).
    let mut h1 = IsamFile::new_disk(
        &data_path,
        schema.clone(),
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    h1.set_shared_coherency(SharedCacheCoherency::CrossProcessGeneration);
    h1.bind_record_locks(
        locks.clone(),
        &data_path,
        FileConnectorId::new(1),
        LockMode::Manual,
    );
    assert_eq!(h1.open(IsamOpenMode::Io)?, FileStatusKind::Success00);

    let mut h2 = IsamFile::new_disk(
        &data_path,
        schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    h2.set_shared_coherency(SharedCacheCoherency::CrossProcessGeneration);
    h2.bind_record_locks(locks, &data_path, FileConnectorId::new(2), LockMode::Manual);
    assert_eq!(h2.open(IsamOpenMode::Io)?, FileStatusKind::Success00);

    // Warm h1's clean-page LRU cache on A001, then lock A001 with `WithLock`.
    let (s_warm, r_warm) =
        h1.read_by_key_with_lock(KeyIndexId::PRIMARY, b"A001", ReadLockPolicy::WithLock)?;
    assert_eq!(s_warm, FileStatusKind::Success00);
    assert_eq!(r_warm.as_deref(), Some(b"A001VALUE-000001".as_slice()));

    // h2 must observe `"51"` on `WithLock`, `DefaultLock`, `rewrite`, and `delete_by_primary_key`,
    // while `WithNoLock` bypasses `"51"`!
    let (s_lck, _) =
        h2.read_by_key_with_lock(KeyIndexId::PRIMARY, b"A001", ReadLockPolicy::WithLock)?;
    assert_eq!(s_lck, FileStatusKind::RecordLocked51);
    let (s_seq_lck, _) = h2.read_next_with_lock(ReadLockPolicy::DefaultLock)?;
    assert_eq!(s_seq_lck, FileStatusKind::RecordLocked51);
    assert_eq!(
        h2.rewrite(b"A001BLOCKED-0001")?,
        FileStatusKind::RecordLocked51
    );
    assert_eq!(
        h2.delete_by_primary_key(b"A001")?,
        FileStatusKind::RecordLocked51
    );
    let (s_nolck, r_nolck) =
        h2.read_by_key_with_lock(KeyIndexId::PRIMARY, b"A001", ReadLockPolicy::WithNoLock)?;
    assert_eq!(s_nolck, FileStatusKind::Success00);
    assert_eq!(r_nolck.as_deref(), Some(b"A001VALUE-000001".as_slice()));

    // h1 unlocks A001; h2 updates A001 on disk; h1's next read must invalidate its cached leaf via `tx_generation`!
    h1.unlock_records();
    assert_eq!(h2.rewrite(b"A001UPDATED-BY-2")?, FileStatusKind::Success00);
    let (s_fresh, r_fresh) =
        h1.read_by_key_with_lock(KeyIndexId::PRIMARY, b"A001", ReadLockPolicy::DefaultLock)?;
    assert_eq!(s_fresh, FileStatusKind::Success00);
    assert_eq!(r_fresh.as_deref(), Some(b"A001UPDATED-BY-2".as_slice()));

    assert_eq!(
        h1.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );
    assert_eq!(
        h2.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Verifies `WalJournal::resume_if_active` and `IsamFile::attach_wal_with_mode` across `CLOSE` + re-`OPEN` cycles.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wal_resume_live_transaction_across_reopen() -> Result<()> {
    let mem = InMemoryWalStorage::new("resume.wal");
    let mut idle_j = WalJournal::new(mem.clone());
    assert!(!idle_j.resume_if_active()?);

    // Inactive header (`is_active == false`) is cleared and returns `Ok(false)`.
    let inactive_hdr = WalHeader {
        is_active: false,
        base_tx_generation: WalGeneration::INITIAL,
        original_page_count: 2,
        frame_count: 0,
    };
    mem.set_raw_bytes(inactive_hdr.encode());
    assert!(!idle_j.resume_if_active()?);
    assert!(!mem.exists()?);

    mem.set_raw_bytes(inactive_hdr.encode());
    let boxed_inactive: Box<dyn WalStoragePort> = Box::new(mem.clone());
    let mut idle_boxed = WalJournal::new(boxed_inactive);
    assert!(!idle_boxed.resume_if_active()?);
    assert!(!mem.exists()?);

    // Closed `IsamFile` returns `Ok(None)` from `attach_wal_with_mode`.
    let disk = MemoryDisk::new("resume.isam");
    let schema = sample_schema()?;
    let mut file = IsamFile::new_memory(
        disk,
        schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(
        file.attach_wal_with_mode(Box::new(mem.clone()), WalAttachMode::ResumeLiveTransaction)?,
        None
    );

    assert_eq!(file.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert_eq!(file.write(b"K001INIT-0000001")?, FileStatusKind::Success00);
    assert_eq!(
        file.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );

    // Session 1: open I-O, attach WAL in `ResumeLiveTransaction` mode, mutate K001, close WITHOUT committing!
    assert_eq!(file.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    file.attach_wal_with_mode(Box::new(mem.clone()), WalAttachMode::ResumeLiveTransaction)?;
    assert_eq!(file.write(b"K002DIRTY-000002")?, FileStatusKind::Success00);
    assert!(file.has_active_wal_transaction());
    assert_eq!(
        file.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );
    assert!(mem.exists()?);

    // Session 2: re-open I-O with `ResumeLiveTransaction` — K002 is still visible, and subsequent `ROLLBACK` undoes K002 & K003!
    assert_eq!(file.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    file.attach_wal_with_mode(Box::new(mem), WalAttachMode::ResumeLiveTransaction)?;
    assert!(file.has_active_wal_transaction());
    let (s2, r2) = file.read_by_key(KeyIndexId::PRIMARY, b"K002")?;
    assert_eq!(s2, FileStatusKind::Success00);
    assert_eq!(r2.as_deref(), Some(b"K002DIRTY-000002".as_slice()));
    assert_eq!(file.write(b"K003DIRTY-000003")?, FileStatusKind::Success00);

    assert!(file.rollback_wal_transaction()?);
    assert_eq!(
        file.read_by_key(KeyIndexId::PRIMARY, b"K002")?.0,
        FileStatusKind::RecordNotFound23
    );
    assert_eq!(
        file.read_by_key(KeyIndexId::PRIMARY, b"K003")?.0,
        FileStatusKind::RecordNotFound23
    );
    assert_eq!(
        file.read_by_key(KeyIndexId::PRIMARY, b"K001")?.0,
        FileStatusKind::Success00
    );
    assert_eq!(
        file.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );
    Ok(())
}

/// Mock [`coblang_fileio::OsRecordLockPort`] simulating a cross-process lock race between probe and acquire.
#[derive(Debug, Default)]
struct RaceContendedLockPort {
    /// Number of `try_acquire_record_lock` calls observed so far.
    calls: AtomicU64,
}

impl coblang_fileio::OsRecordLockPort for RaceContendedLockPort {
    /// Grants the first probe and returns `Contended51` on the second call (`acquire_record_lock_slot`).
    ///
    /// # Arguments
    ///
    /// * `path` - Target file path.
    /// * `slot` - Target [`coblang_common::RecordLockSlotOffset`].
    /// * `kind` - Requested [`coblang_fileio::RecordLockKind`].
    fn try_acquire_record_lock(
        &self,
        path: &std::path::Path,
        slot: coblang_common::RecordLockSlotOffset,
        kind: coblang_fileio::RecordLockKind,
    ) -> Result<coblang_fileio::RecordLockAttempt> {
        _ = (path, slot, kind);
        let prev = self.calls.fetch_add(1, Ordering::Relaxed);
        if prev == 0 {
            Ok(coblang_fileio::RecordLockAttempt::Granted)
        } else {
            Ok(coblang_fileio::RecordLockAttempt::Contended51)
        }
    }

    /// No-op release for mock lock port.
    ///
    /// # Arguments
    ///
    /// * `path` - Target file path.
    /// * `slot` - Target [`coblang_common::RecordLockSlotOffset`].
    fn release_record_lock(
        &self,
        path: &std::path::Path,
        slot: coblang_common::RecordLockSlotOffset,
    ) -> Result<()> {
        _ = (path, slot);
        Ok(())
    }
}

/// Minimal [`coblang_isam::PageIo`] using default `truncate_pages` / `sync_data` and toggleable write failure.
#[derive(Debug)]
struct ToggleFailPageIo {
    /// Backing [`coblang_isam::MemoryPageIo`].
    inner: coblang_isam::MemoryPageIo,
    /// Shared flag causing `write_raw_page` to fail when `true`.
    fail_writes: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl coblang_isam::PageIo for ToggleFailPageIo {
    /// Returns the diagnostic path label.
    fn path_label(&self) -> &str {
        self.inner.path_label()
    }

    /// Returns the stored 4096-byte page count.
    fn page_count(&mut self) -> Result<u64> {
        self.inner.page_count()
    }

    /// Reads `page_id` into `buf`.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Zero-based [`PageId`].
    /// * `buf` - Destination 4096-byte buffer.
    fn read_raw_page(&mut self, page_id: PageId, buf: &mut [u8; PAGE_SIZE]) -> Result<()> {
        self.inner.read_raw_page(page_id, buf)
    }

    /// Writes `buf` to `page_id`, or fails when `fail_writes` is armed.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Zero-based [`PageId`].
    /// * `buf` - Source 4096-byte buffer.
    fn write_raw_page(&mut self, page_id: PageId, buf: &[u8; PAGE_SIZE]) -> Result<()> {
        if self.fail_writes.load(Ordering::Relaxed) {
            return Err(coblang_common::CoblangError::IsamStorage {
                path: String::from("toggle-fail"),
                page_id: page_id.as_u64(),
                message: String::from("injected write failure"),
            });
        }
        self.inner.write_raw_page(page_id, buf)
    }
}

/// Factory creating [`ToggleFailPageIo`] handles over a shared [`MemoryDisk`].
#[derive(Debug)]
struct ToggleFailFactory {
    /// Backing [`MemoryDisk`].
    disk: MemoryDisk,
    /// Shared write-failure flag.
    fail_writes: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl coblang_isam::PageIoFactory for ToggleFailFactory {
    /// Returns `true` when `self.disk` exists.
    fn exists(&self) -> bool {
        self.disk.exists()
    }

    /// Opens an existing [`ToggleFailPageIo`].
    ///
    /// # Arguments
    ///
    /// * `writable` - Access permission selector.
    fn open_existing(
        &self,
        writable: coblang_isam::DiskAccessPerm,
    ) -> Result<Box<dyn coblang_isam::PageIo>> {
        _ = writable;
        Ok(Box::new(ToggleFailPageIo {
            inner: self.disk.open_io()?,
            fail_writes: std::sync::Arc::clone(&self.fail_writes),
        }))
    }

    /// Creates a truncated [`ToggleFailPageIo`].
    fn create_truncated(&self) -> Result<Box<dyn coblang_isam::PageIo>> {
        self.disk.create_truncated();
        Ok(Box::new(ToggleFailPageIo {
            inner: self.disk.open_io()?,
            fail_writes: std::sync::Arc::clone(&self.fail_writes),
        }))
    }
}

/// [`WalStoragePort`] whose `write_at` always fails, exercising `Pager::commit_tx` WAL error rollback.
#[derive(Debug)]
struct FailingWalStorage {
    /// Diagnostic label string.
    label_text: String,
}

impl WalStoragePort for FailingWalStorage {
    /// Returns `self.label_text`.
    fn label(&self) -> &str {
        &self.label_text
    }

    /// Reports no existing `.wal` on open.
    fn exists(&self) -> Result<bool> {
        Ok(false)
    }

    /// Returns empty buffer.
    fn read_all(&self) -> Result<Vec<u8>> {
        Ok(Vec::new())
    }

    /// Always fails with [`coblang_common::CoblangError::IsamWalJournal`].
    ///
    /// # Arguments
    ///
    /// * `offset` - Byte offset.
    /// * `bytes` - Payload slice.
    fn write_at(&self, offset: u64, bytes: &[u8]) -> Result<()> {
        _ = (offset, bytes);
        Err(coblang_common::CoblangError::IsamWalJournal {
            path: String::from("fail.wal"),
            frame_index: 0,
            reason: String::from("injected WAL write error"),
        })
    }

    /// No-op sync.
    fn sync(&self) -> Result<()> {
        Ok(())
    }

    /// No-op clear.
    fn clear(&self) -> Result<()> {
        Ok(())
    }
}

/// Covers `btree.rs` `WithNoLock` auto-release, `WithKeptLock`, `Manual` `delete_sequential`,
/// active session setters, and idle/closed WAL transaction queries.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn isam_btree_lock_policies_and_active_session_setters() -> Result<()> {
    use std::path::Path;

    let disk = MemoryDisk::new("locks.isam");
    let schema = sample_schema()?;
    let mut f = IsamFile::new_memory(
        disk,
        schema,
        IsamAccessMode::Sequential,
        FileOptionality::Required,
    );
    assert!(!f.has_active_wal_transaction());
    assert!(!f.rollback_wal_transaction()?);
    f.sync_flush()?;
    f.commit_wal_transaction()?;

    assert_eq!(f.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert_eq!(f.write(b"K001REC-00000001")?, FileStatusKind::Success00);
    assert_eq!(f.write(b"K002REC-00000002")?, FileStatusKind::Success00);
    assert_eq!(f.write(b"K003REC-00000003")?, FileStatusKind::Success00);
    assert_eq!(f.close(CloseDisposition::Normal), FileStatusKind::Success00);

    let locks = FileLockRegistry::new();
    f.bind_record_locks(
        locks,
        Path::new("/mem/locks.isam"),
        FileConnectorId::new(10),
        LockMode::Automatic,
    );
    assert_eq!(f.open(IsamOpenMode::Input)?, FileStatusKind::Success00);
    assert_eq!(
        f.read_next_with_lock(ReadLockPolicy::DefaultLock)?.0,
        FileStatusKind::Success00
    );
    assert_eq!(f.close(CloseDisposition::Normal), FileStatusKind::Success00);

    assert_eq!(f.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    f.set_shared_coherency(SharedCacheCoherency::CrossProcessGeneration);
    f.set_write_policy(PageWritePolicy::WriteThrough);
    f.commit_wal_transaction()?;
    assert!(!f.rollback_wal_transaction()?);

    let mem_wal = InMemoryWalStorage::new("idle.wal");
    let _ignored = f.attach_wal_to_active_session(Box::new(mem_wal))?;
    assert!(!f.rollback_wal_transaction()?);
    f.commit_wal_transaction()?;

    assert_eq!(
        f.read_next_with_lock(ReadLockPolicy::DefaultLock)?.0,
        FileStatusKind::Success00
    );
    assert_eq!(
        f.read_next_with_lock(ReadLockPolicy::DefaultLock)?.0,
        FileStatusKind::Success00
    );
    assert_eq!(
        f.read_previous_with_lock(ReadLockPolicy::DefaultLock)?.0,
        FileStatusKind::Success00
    );
    assert_eq!(
        f.start(
            KeyIndexId::PRIMARY,
            coblang_isam::StartRelation::Equal,
            b"K001"
        )?,
        FileStatusKind::Success00
    );
    assert_eq!(
        f.read_next_with_lock(ReadLockPolicy::DefaultLock)?.0,
        FileStatusKind::Success00
    );
    assert_eq!(f.rewrite(b"K001MOD-00000001")?, FileStatusKind::Success00);
    assert_eq!(
        f.read_next_with_lock(ReadLockPolicy::DefaultLock)?.0,
        FileStatusKind::Success00
    );
    assert_eq!(f.delete_sequential()?, FileStatusKind::Success00);
    assert_eq!(
        f.read_next_with_lock(ReadLockPolicy::DefaultLock)?.0,
        FileStatusKind::Success00
    );
    assert_eq!(
        f.start(
            KeyIndexId::PRIMARY,
            coblang_isam::StartRelation::Equal,
            b"K001"
        )?,
        FileStatusKind::Success00
    );
    assert_eq!(
        f.read_next_with_lock(ReadLockPolicy::WithNoLock)?.0,
        FileStatusKind::Success00
    );
    assert_eq!(f.close(CloseDisposition::Normal), FileStatusKind::Success00);
    Ok(())
}

/// Covers `WithKeptLock` and `Manual` `delete_sequential` without a held automatic lock slot.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn isam_btree_manual_sequential_kept_lock_and_delete() -> Result<()> {
    use std::path::Path;

    let disk = MemoryDisk::new("manual_seq.isam");
    let schema = sample_schema()?;
    let mut seed = IsamFile::new_memory(
        disk.clone(),
        schema.clone(),
        IsamAccessMode::Sequential,
        FileOptionality::Required,
    );
    assert_eq!(seed.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert_eq!(seed.write(b"K001REC-00000001")?, FileStatusKind::Success00);
    assert_eq!(
        seed.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );

    let mut manual_seq = IsamFile::new_memory(
        disk,
        schema,
        IsamAccessMode::Sequential,
        FileOptionality::Required,
    );
    manual_seq.bind_record_locks(
        FileLockRegistry::new(),
        Path::new("/mem/manual_seq.isam"),
        FileConnectorId::new(11),
        LockMode::Manual,
    );
    assert_eq!(
        manual_seq.open(IsamOpenMode::Io)?,
        FileStatusKind::Success00
    );
    assert_eq!(
        manual_seq
            .read_next_with_lock(ReadLockPolicy::WithKeptLock)?
            .0,
        FileStatusKind::Success00
    );
    manual_seq.unlock_records();
    assert_eq!(
        manual_seq.start(
            KeyIndexId::PRIMARY,
            coblang_isam::StartRelation::Equal,
            b"K001"
        )?,
        FileStatusKind::Success00
    );
    assert_eq!(
        manual_seq
            .read_next_with_lock(ReadLockPolicy::WithNoLock)?
            .0,
        FileStatusKind::Success00
    );
    assert_eq!(manual_seq.delete_sequential()?, FileStatusKind::Success00);
    assert_eq!(
        manual_seq.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );
    Ok(())
}

/// Covers cross-process TOCTOU lock contention in `apply_isam_read_lock` and coalesced `close` flush error `"30"`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn isam_btree_race_lock_contention_and_close_flush_error() -> Result<()> {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let disk = MemoryDisk::new("race.isam");
    let schema = sample_schema()?;
    let mut seed = IsamFile::new_memory(
        disk.clone(),
        schema.clone(),
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(seed.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert_eq!(seed.write(b"K001REC-00000001")?, FileStatusKind::Success00);
    assert_eq!(
        seed.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );

    let race_locks = FileLockRegistry::with_os_port(Arc::new(RaceContendedLockPort::default()));
    let mut raced = IsamFile::new_memory(
        disk.clone(),
        schema.clone(),
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    raced.bind_record_locks(
        race_locks,
        Path::new("/mem/race.isam"),
        FileConnectorId::new(12),
        LockMode::Manual,
    );
    assert_eq!(raced.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    assert_eq!(
        raced
            .read_by_key_with_lock(KeyIndexId::PRIMARY, b"K001", ReadLockPolicy::WithLock)?
            .0,
        FileStatusKind::RecordLocked51
    );
    assert_eq!(
        raced.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );

    let mut manual_dyn = IsamFile::new_memory(
        disk,
        schema.clone(),
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    manual_dyn.bind_record_locks(
        FileLockRegistry::new(),
        Path::new("/mem/race.isam"),
        FileConnectorId::new(13),
        LockMode::Manual,
    );
    assert_eq!(
        manual_dyn.open(IsamOpenMode::Io)?,
        FileStatusKind::Success00
    );
    assert_eq!(
        manual_dyn.delete_by_primary_key(b"K001")?,
        FileStatusKind::Success00
    );
    assert_eq!(
        manual_dyn.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );

    let fail_flag = Arc::new(AtomicBool::new(false));
    let mut faulty = IsamFile::new_with_factory(
        Box::new(ToggleFailFactory {
            disk: MemoryDisk::new("faulty_close.isam"),
            fail_writes: Arc::clone(&fail_flag),
        }),
        schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    faulty.set_write_policy(PageWritePolicy::CoalesceDirtyPages);
    assert_eq!(
        faulty.open(IsamOpenMode::Output)?,
        FileStatusKind::Success00
    );
    assert_eq!(
        faulty.write(b"K009COALESCED-09")?,
        FileStatusKind::Success00
    );
    fail_flag.store(true, Ordering::Relaxed);
    assert_eq!(
        faulty.close(CloseDisposition::Normal),
        FileStatusKind::PermanentError30
    );
    Ok(())
}

/// Covers `PageIo` default trait methods, uncreated `MemoryPageIo::truncate_pages`, and `Pager`
/// coherency, coalesced-cache reads, uncached/deferred WAL before-images, and WAL write-error rollback.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pager_default_traits_coherency_and_wal_before_image_branches() -> Result<()> {
    use coblang_isam::{MemoryPageIo, PageIo, PageKind, Pager, build_framed_page};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let mut toggle_io = ToggleFailPageIo {
        inner: MemoryPageIo::new("trait_defaults.isam"),
        fail_writes: Arc::new(AtomicBool::new(false)),
    };
    toggle_io.truncate_pages(0)?;
    toggle_io.sync_data()?;

    let mut uncreated_io = MemoryPageIo::from_disk(MemoryDisk::uncreated("uncreated.isam"));
    assert!(uncreated_io.truncate_pages(0).is_err());

    let mem_io = MemoryPageIo::new("pager_cov.isam");
    let mut pager = Pager::create_new(Box::new(mem_io), sample_schema()?)?;
    pager.set_shared_coherency(SharedCacheCoherency::CrossProcessGeneration);

    let pid1 = pager.alloc_page()?;
    let leaf1 = build_framed_page(
        PageKind::BTreeLeaf,
        pid1,
        &[0_u8; coblang_isam::PAGE_PAYLOAD_BYTES],
    );
    pager.stage_raw_page(pid1, leaf1);
    assert!(!pager.refresh_if_generation_changed()?);

    pager.set_write_policy(PageWritePolicy::CoalesceDirtyPages);
    pager.commit_tx()?;
    assert!(!pager.refresh_if_generation_changed()?);

    let wal_mem = InMemoryWalStorage::new("pager.wal");
    assert!(pager.attach_wal(Box::new(wal_mem))?.is_none());

    let leaf2 = build_framed_page(
        PageKind::BTreeLeaf,
        pid1,
        &[1_u8; coblang_isam::PAGE_PAYLOAD_BYTES],
    );
    pager.begin_tx();
    pager.stage_raw_page(pid1, leaf2);
    pager.commit_tx()?;
    pager.commit_wal_transaction()?;

    let (kind, _) = pager.read_any_verified_page(pid1)?;
    assert_eq!(kind, PageKind::BTreeLeaf);

    pager.set_clean_page_cache_capacity(CleanPageCacheCapacity::DISABLED);
    pager.set_write_policy(PageWritePolicy::WriteThrough);
    let leaf3 = build_framed_page(
        PageKind::BTreeLeaf,
        pid1,
        &[2_u8; coblang_isam::PAGE_PAYLOAD_BYTES],
    );
    pager.begin_tx();
    pager.stage_raw_page(pid1, leaf3);
    pager.commit_tx()?;
    pager.commit_wal_transaction()?;

    let _ignored = pager.attach_wal(Box::new(FailingWalStorage {
        label_text: String::from("fail.wal"),
    }))?;
    let leaf4 = build_framed_page(
        PageKind::BTreeLeaf,
        pid1,
        &[3_u8; coblang_isam::PAGE_PAYLOAD_BYTES],
    );
    pager.begin_tx();
    pager.stage_raw_page(pid1, leaf4);
    assert!(pager.commit_tx().is_err());
    Ok(())
}

/// Covers `WalHeader` zero-generation error, `u32` `page_id` limit, `frame_count` overflow, and `OsWalStorage` errors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wal_zero_generation_frame_overflow_and_os_error_branches() -> Result<()> {
    use coblang_isam::crc32_update;

    let mut zero_gen = WalHeader {
        is_active: true,
        base_tx_generation: WalGeneration::INITIAL,
        original_page_count: 1,
        frame_count: 0,
    }
    .encode();
    for b in zero_gen.iter_mut().skip(16).take(8) {
        *b = 0;
    }
    let head = zero_gen.get(..12).unwrap_or(&[]);
    let tail = zero_gen.get(16..WAL_HEADER_BYTES).unwrap_or(&[]);
    let crc = !crc32_update(crc32_update(0xFFFF_FFFF, head), tail);
    for (dst, src) in zero_gen.iter_mut().skip(12).zip(crc.to_le_bytes()) {
        *dst = src;
    }
    assert!(WalHeader::decode(&zero_gen, "zero_gen.wal").is_err());

    let mut j_u32_mem = WalJournal::new(InMemoryWalStorage::new("u32_mem.wal"));
    j_u32_mem.begin_transaction(WalGeneration::INITIAL, u64::from(u32::MAX) + 5)?;
    assert!(
        j_u32_mem
            .record_before_image(PageId::new(u64::from(u32::MAX) + 1), &[0; PAGE_SIZE])
            .is_err()
    );

    let boxed_mem: Box<dyn WalStoragePort> = Box::new(InMemoryWalStorage::new("u32_limit.wal"));
    let mut j_box = WalJournal::new(boxed_mem);
    j_box.begin_transaction(WalGeneration::INITIAL, u64::from(u32::MAX) + 5)?;
    assert!(
        j_box
            .record_before_image(PageId::new(u64::from(u32::MAX) + 1), &[0; PAGE_SIZE])
            .is_err()
    );

    let overflow_hdr = WalHeader {
        is_active: true,
        base_tx_generation: WalGeneration::INITIAL,
        original_page_count: 1,
        frame_count: u64::MAX,
    };
    let mem_ovf = InMemoryWalStorage::new("ovf.wal");
    mem_ovf.set_raw_bytes(overflow_hdr.encode());
    let mut j_ovf = WalJournal::new(mem_ovf);
    assert!(j_ovf.resume_if_active().is_err());

    let dir = make_wal_temp_dir()?;
    let missing_wal = OsWalStorage::for_data_path(&dir.join("missing.isam"));
    assert!(missing_wal.read_all().is_err());

    let blocker = dir.join("blocker_file");
    std::fs::write(&blocker, b"not-a-dir")?;
    let enotdir_wal = OsWalStorage::for_data_path(&blocker.join("child.isam"));
    assert!(enotdir_wal.exists().is_err());
    assert!(enotdir_wal.write_at(0, b"x").is_err());
    assert!(enotdir_wal.sync().is_err());
    assert!(enotdir_wal.clear().is_err());

    let seek_wal = OsWalStorage::for_data_path(&dir.join("seek_ovf.isam"));
    assert!(seek_wal.write_at(u64::MAX, b"x").is_err());

    let ro_base = dir.join("ro_sync.isam");
    let ro_wal = OsWalStorage::for_data_path(&ro_base);
    ro_wal.write_at(0, b"seed")?;
    let ro_wal_file = dir.join("ro_sync.isam.wal");
    if let Ok(meta) = std::fs::metadata(&ro_wal_file) {
        let orig_perms = meta.permissions();
        let mut ro_perms = orig_perms.clone();
        ro_perms.set_readonly(true);
        std::fs::set_permissions(&ro_wal_file, ro_perms)?;
        let sync_res = ro_wal.sync();
        std::fs::set_permissions(&ro_wal_file, orig_perms)?;
        assert!(sync_res.is_err());
    }

    let mut disk_io = coblang_isam::DiskPageIo::create_truncated(&dir.join("trunc_err.isam"))?;
    assert!(coblang_isam::PageIo::truncate_pages(&mut disk_io, u64::MAX).is_err());
    assert!(
        coblang_isam::PageIo::truncate_pages(&mut disk_io, u64::MAX / (PAGE_SIZE as u64)).is_err()
    );
    drop(disk_io);
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Lock-free thread-safe fault-injection countdown (`0` = disabled, `n >= 1` = `Some(n - 1)`).
#[derive(Debug, Default)]
struct FaultCountdown(std::sync::atomic::AtomicUsize);

impl FaultCountdown {
    /// Arms (`Some(step)`) or disarms (`None`) the fault countdown.
    ///
    /// # Arguments
    ///
    /// * `val` - Optional zero-based call count remaining before injecting a fault.
    fn set(&self, val: Option<usize>) {
        self.0.store(val.map_or(0, |v| v + 1), Ordering::Relaxed);
    }

    /// Decrements the countdown if armed, returning `true` when the current call must fail.
    fn should_fail(&self) -> bool {
        let cur = self.0.load(Ordering::Relaxed);
        if cur == 0 {
            return false;
        }
        self.0.store(cur - 1, Ordering::Relaxed);
        cur == 1
    }
}

/// Step-counting [`WalStoragePort`] wrapper around [`InMemoryWalStorage`] for WAL fault injection.
#[derive(Debug)]
struct FaultyWalStorage {
    /// Backing in-memory `.wal` storage.
    inner: InMemoryWalStorage,
    /// Shared countdown (`Some(0)` fails current call; `Some(n)` decrements to `n - 1`).
    countdown: std::sync::Arc<FaultCountdown>,
}

impl FaultyWalStorage {
    /// Decrements `self.countdown` and injects an error when reaching `0`.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::IsamWalJournal`] when the countdown reaches `0`.
    fn tick(&self) -> Result<()> {
        if self.countdown.should_fail() {
            return Err(coblang_common::CoblangError::IsamWalJournal {
                path: String::from(self.inner.label()),
                frame_index: 0,
                reason: String::from("injected WAL storage fault"),
            });
        }
        Ok(())
    }
}

impl WalStoragePort for FaultyWalStorage {
    /// Returns the `.wal` label.
    fn label(&self) -> &str {
        self.inner.label()
    }

    /// Injects a fault or queries `self.inner.exists()`.
    fn exists(&self) -> Result<bool> {
        self.tick()?;
        self.inner.exists()
    }

    /// Injects a fault or reads all `.wal` bytes.
    fn read_all(&self) -> Result<Vec<u8>> {
        self.tick()?;
        self.inner.read_all()
    }

    /// Injects a fault or writes `bytes` at `offset`.
    ///
    /// # Arguments
    ///
    /// * `offset` - Byte offset.
    /// * `bytes` - Payload bytes.
    fn write_at(&self, offset: u64, bytes: &[u8]) -> Result<()> {
        self.tick()?;
        self.inner.write_at(offset, bytes)
    }

    /// Injects a fault or syncs `self.inner`.
    fn sync(&self) -> Result<()> {
        self.tick()?;
        self.inner.sync()
    }

    /// Injects a fault or clears `self.inner`.
    fn clear(&self) -> Result<()> {
        self.tick()?;
        self.inner.clear()
    }
}

/// Step-counting [`coblang_isam::WalRollbackTarget`] for `rollback` and `recover_on_open` fault tests.
struct FaultyWalTarget {
    /// Zero-based call ordinal at which to fail.
    fail_at: usize,
    /// Observed target call counter.
    step: usize,
}

impl coblang_isam::WalRollbackTarget for FaultyWalTarget {
    /// Injects a fault at `self.fail_at` during `restore_page`.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Target [`PageId`].
    /// * `_raw_page` - Before-image page bytes.
    fn restore_page(&mut self, page_id: PageId, _raw_page: &[u8; PAGE_SIZE]) -> Result<()> {
        let cur = self.step;
        self.step += 1;
        if cur == self.fail_at {
            return Err(coblang_common::CoblangError::IsamStorage {
                path: String::from("fault_target"),
                page_id: page_id.as_u64(),
                message: String::from("injected restore_page fault"),
            });
        }
        Ok(())
    }

    /// Injects a fault at `self.fail_at` during `truncate_to_pages`.
    ///
    /// # Arguments
    ///
    /// * `_page_count` - Original committed page count.
    fn truncate_to_pages(&mut self, _page_count: u64) -> Result<()> {
        let cur = self.step;
        self.step += 1;
        if cur == self.fail_at {
            return Err(coblang_common::CoblangError::IsamStorage {
                path: String::from("fault_target"),
                page_id: 0,
                message: String::from("injected truncate_to_pages fault"),
            });
        }
        Ok(())
    }
}

/// Step-counting [`coblang_isam::PageIo`] wrapper around [`coblang_isam::MemoryPageIo`].
#[derive(Debug)]
struct FaultyPageIo {
    /// Underlying in-memory page I/O handle.
    inner: coblang_isam::MemoryPageIo,
    /// Shared countdown (`Some(0)` fails current call; `Some(n)` decrements to `n - 1`).
    countdown: std::rc::Rc<std::cell::Cell<Option<usize>>>,
}

impl FaultyPageIo {
    /// Decrements `self.countdown` and injects an I/O fault when reaching `0`.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::IsamStorage`] when the countdown reaches `0`.
    fn tick(&self) -> Result<()> {
        if let Some(rem) = self.countdown.get() {
            if rem == 0 {
                self.countdown.set(None);
                return Err(coblang_common::CoblangError::IsamStorage {
                    path: String::from(self.inner.path_label()),
                    page_id: 0,
                    message: String::from("injected PageIo fault"),
                });
            }
            self.countdown.set(Some(rem - 1));
        }
        Ok(())
    }
}

impl coblang_isam::PageIo for FaultyPageIo {
    /// Returns the diagnostic path label.
    fn path_label(&self) -> &str {
        self.inner.path_label()
    }

    /// Injects a fault or queries `self.inner.page_count()`.
    fn page_count(&mut self) -> Result<u64> {
        self.tick()?;
        self.inner.page_count()
    }

    /// Injects a fault or reads `page_id`.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Target [`PageId`].
    /// * `buf` - Output 4096-byte buffer.
    fn read_raw_page(&mut self, page_id: PageId, buf: &mut [u8; PAGE_SIZE]) -> Result<()> {
        self.tick()?;
        self.inner.read_raw_page(page_id, buf)
    }

    /// Injects a fault or writes `page_id`.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Target [`PageId`].
    /// * `buf` - Input 4096-byte buffer.
    fn write_raw_page(&mut self, page_id: PageId, buf: &[u8; PAGE_SIZE]) -> Result<()> {
        self.tick()?;
        self.inner.write_raw_page(page_id, buf)
    }

    /// Injects a fault or truncates `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `page_count` - Target page count.
    fn truncate_pages(&mut self, page_count: u64) -> Result<()> {
        self.tick()?;
        self.inner.truncate_pages(page_count)
    }

    /// Injects a fault or syncs `self.inner`.
    fn sync_data(&mut self) -> Result<()> {
        self.tick()?;
        self.inner.sync_data()
    }
}

/// [`coblang_isam::PageIoFactory`] producing [`FaultyPageIo`] handles over a shared [`MemoryDisk`].
#[derive(Debug, Clone)]
struct FaultyMemoryIoFactory {
    /// Backing in-memory disk.
    disk: MemoryDisk,
    /// Shared fault countdown controller.
    countdown: std::rc::Rc<std::cell::Cell<Option<usize>>>,
}

impl coblang_isam::PageIoFactory for FaultyMemoryIoFactory {
    /// Checks whether `self.disk` exists.
    fn exists(&self) -> bool {
        self.disk.exists()
    }

    /// Opens an existing [`FaultyPageIo`] over `self.disk`.
    ///
    /// # Arguments
    ///
    /// * `_perm` - Access permission witness.
    fn open_existing(
        &self,
        _perm: coblang_isam::DiskAccessPerm,
    ) -> Result<Box<dyn coblang_isam::PageIo>> {
        Ok(Box::new(FaultyPageIo {
            inner: self.disk.open_io()?,
            countdown: self.countdown.clone(),
        }))
    }

    /// Creates a truncated [`FaultyPageIo`] over `self.disk`.
    fn create_truncated(&self) -> Result<Box<dyn coblang_isam::PageIo>> {
        self.disk.create_truncated();
        Ok(Box::new(FaultyPageIo {
            inner: coblang_isam::MemoryPageIo::from_disk(self.disk.clone()),
            countdown: self.countdown.clone(),
        }))
    }
}

/// Sweeps [`FaultyWalStorage`] and [`FaultyWalTarget`] across all `WalJournal` error propagation paths.
///
/// # Errors
///
/// Returns `CoblangError` if baseline journal setup fails.
///
/// # Panics
///
/// Panics if any expected fault fails to surface as `Err`.
#[test]
fn wal_journal_storage_and_target_fault_injection_sweep() -> Result<()> {
    use std::sync::Arc;

    let cd = Arc::new(FaultCountdown::default());
    for step in 0..3 {
        let mut j = WalJournal::new(FaultyWalStorage {
            inner: InMemoryWalStorage::new("b.wal"),
            countdown: cd.clone(),
        });
        cd.set(Some(step));
        assert!(j.begin_transaction(WalGeneration::INITIAL, 2).is_err());
    }

    for step in 0..3 {
        let mut j = WalJournal::new(FaultyWalStorage {
            inner: InMemoryWalStorage::new("r.wal"),
            countdown: cd.clone(),
        });
        j.begin_transaction(WalGeneration::INITIAL, 4)?;
        j.begin_transaction(WalGeneration::INITIAL, 4)?;
        cd.set(Some(step));
        assert!(
            j.record_before_image(PageId::new(1), &[7; PAGE_SIZE])
                .is_err()
        );
    }

    let seed = InMemoryWalStorage::new("seed.wal");
    let mut seed_j = WalJournal::new(seed.clone());
    seed_j.begin_transaction(WalGeneration::INITIAL, 3)?;
    assert!(seed_j.record_before_image(PageId::new(1), &[9; PAGE_SIZE])?);
    let valid_wal_bytes = seed.read_all()?;

    let inactive_bytes = WalHeader {
        is_active: false,
        base_tx_generation: WalGeneration::INITIAL,
        original_page_count: 2,
        frame_count: 0,
    }
    .encode();
    let mut bad_frame_bytes = valid_wal_bytes.clone();
    if let Some(last) = bad_frame_bytes.last_mut() {
        *last ^= 0xFF;
    }

    for (raw, fail_step) in [
        (valid_wal_bytes.clone(), Some(0)),
        (valid_wal_bytes.clone(), Some(1)),
        (vec![0_u8; WAL_HEADER_BYTES], None),
        (inactive_bytes.clone(), Some(2)),
        (bad_frame_bytes, None),
    ] {
        let mem = InMemoryWalStorage::new("res.wal");
        mem.set_raw_bytes(raw);
        let mut j = WalJournal::new(FaultyWalStorage {
            inner: mem,
            countdown: cd.clone(),
        });
        cd.set(fail_step);
        assert!(j.resume_if_active().is_err());
    }

    for (raw, wal_step, target_fail) in [
        (valid_wal_bytes.clone(), Some(0), 99),
        (valid_wal_bytes.clone(), Some(1), 99),
        (vec![0_u8; WAL_HEADER_BYTES], None, 99),
        (inactive_bytes, Some(2), 99),
        (valid_wal_bytes.clone(), None, 0),
        (valid_wal_bytes.clone(), None, 1),
        (valid_wal_bytes, Some(2), 99),
    ] {
        let mem = InMemoryWalStorage::new("rep.wal");
        mem.set_raw_bytes(raw);
        let mut j = WalJournal::new(FaultyWalStorage {
            inner: mem,
            countdown: cd.clone(),
        });
        let mut tgt = FaultyWalTarget {
            fail_at: target_fail,
            step: 0,
        };
        cd.set(wal_step);
        assert!(j.rollback(&mut tgt).is_err());
    }
    Ok(())
}

/// Exercises [`coblang_isam::Pager`] coherency, coalesced flush, freelist, and overflow error paths.
///
/// # Errors
///
/// Returns `CoblangError` if baseline pager creation fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pager_coherency_coalesced_and_overflow_fault_paths() -> Result<()> {
    use coblang_isam::{
        PageKind, Pager, build_framed_page, decode_free_page, decode_overflow_page,
    };
    use std::cell::Cell;
    use std::rc::Rc;

    assert!(decode_free_page(&[0; PAGE_SIZE], PageId::new(1), "t").is_err());
    assert!(decode_overflow_page(&[0; PAGE_SIZE], PageId::new(1), "t").is_err());

    let schema = sample_schema()?;
    let io_cd = Rc::new(Cell::new(None));
    let disk = MemoryDisk::new("p.isam");
    let mut pager = Pager::create_new(
        Box::new(FaultyPageIo {
            inner: coblang_isam::MemoryPageIo::from_disk(disk.clone()),
            countdown: io_cd.clone(),
        }),
        schema,
    )?;
    pager.set_clean_page_cache_capacity(CleanPageCacheCapacity::DISABLED);
    pager.set_shared_coherency(SharedCacheCoherency::CrossProcessGeneration);
    io_cd.set(Some(0));
    assert!(pager.refresh_if_generation_changed().is_err());
    let orig_hdr = pager.header().encode_page();
    disk.mutate_raw_page(PageId::HEADER, &mut |p| p.fill(0xEE))?;
    assert!(pager.refresh_if_generation_changed().is_err());
    disk.mutate_raw_page(PageId::HEADER, &mut |p| *p = orig_hdr)?;

    pager.set_write_policy(PageWritePolicy::CoalesceDirtyPages);
    pager.begin_tx();
    let p1 = pager.alloc_page()?;
    pager.stage_raw_page(p1, [0xCC; PAGE_SIZE]);
    assert!(pager.read_verified_page(p1, PageKind::Free).is_err());
    pager.commit_tx()?;
    assert!(pager.read_verified_page(p1, PageKind::Free).is_err());
    io_cd.set(Some(1));
    assert!(pager.sync_storage().is_err());
    pager.stage_raw_page(p1, coblang_isam::encode_free_page(p1, None));
    pager.commit_tx()?;
    pager.sync_storage()?;

    disk.mutate_raw_page(p1, &mut |p| p.fill(0xAA))?;
    assert!(pager.read_verified_page(p1, PageKind::Free).is_err());
    pager.header_mut().free_head = Some(p1);
    assert!(pager.write_overflow_chain(b"payload").is_err());
    pager.header_mut().free_head = None;

    let zero_ovf = build_framed_page(PageKind::RecordPayload, p1, &[0_u8; 10]);
    disk.mutate_raw_page(p1, &mut |p| *p = zero_ovf)?;
    assert!(pager.read_overflow_chain(p1, 5).is_err());
    assert!(pager.free_overflow_chain(p1).is_err());
    Ok(())
}

/// Exercises [`coblang_isam::Pager`] WAL attach, before-image logging, commit, and rollback fault paths.
///
/// # Errors
///
/// Returns `CoblangError` if baseline pager creation fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pager_wal_attach_commit_and_rollback_fault_paths() -> Result<()> {
    use coblang_isam::Pager;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    let schema = sample_schema()?;
    let io_cd = Rc::new(Cell::new(None));
    let wal_cd = Arc::new(FaultCountdown::default());
    let disk = MemoryDisk::new("pw.isam");
    let mut pager = Pager::create_new(
        Box::new(FaultyPageIo {
            inner: coblang_isam::MemoryPageIo::from_disk(disk.clone()),
            countdown: io_cd.clone(),
        }),
        schema,
    )?;
    pager.set_clean_page_cache_capacity(CleanPageCacheCapacity::DISABLED);
    pager.begin_tx();
    let p1 = pager.alloc_page()?;
    pager.stage_raw_page(p1, coblang_isam::encode_free_page(p1, None));
    pager.commit_tx()?;
    let orig_hdr = pager.header().encode_page();

    let bad_wal = InMemoryWalStorage::new("bad.wal");
    bad_wal.set_raw_bytes(vec![0_u8; WAL_HEADER_BYTES]);
    let resume_mode = WalAttachMode::ResumeLiveTransaction;
    assert!(
        pager
            .attach_wal_with_mode(Box::new(bad_wal), resume_mode)
            .is_err()
    );

    let seed_wal = InMemoryWalStorage::new("active.wal");
    let mut sj = WalJournal::new(seed_wal.clone());
    sj.begin_transaction(WalGeneration::INITIAL, 2)?;
    assert!(sj.record_before_image(PageId::HEADER, &orig_hdr)?);
    let active_bytes = seed_wal.read_all()?;
    seed_wal.set_raw_bytes(active_bytes.clone());
    io_cd.set(Some(2));
    assert!(pager.attach_wal(Box::new(seed_wal)).is_err());

    let corrupt_hdr_wal = InMemoryWalStorage::new("corrupt_hdr.wal");
    let mut cj = WalJournal::new(corrupt_hdr_wal.clone());
    cj.begin_transaction(WalGeneration::INITIAL, 2)?;
    assert!(cj.record_before_image(PageId::HEADER, &[0x99; PAGE_SIZE])?);
    assert!(pager.attach_wal(Box::new(corrupt_hdr_wal)).is_err());
    disk.mutate_raw_page(PageId::HEADER, &mut |p| *p = orig_hdr)?;

    for w_fail in [Some(3_usize), None] {
        let inner = InMemoryWalStorage::new("tx.wal");
        pager.set_write_policy(PageWritePolicy::WriteThrough);
        pager.attach_wal(Box::new(FaultyWalStorage {
            inner,
            countdown: wal_cd.clone(),
        }))?;
        pager.begin_tx();
        pager.stage_raw_page(p1, coblang_isam::encode_free_page(p1, None));
        if let Some(wf) = w_fail {
            wal_cd.set(Some(wf));
        } else {
            io_cd.set(Some(0));
        }
        assert!(pager.commit_tx().is_err());
    }

    let inner2 = InMemoryWalStorage::new("tx2.wal");
    pager.attach_wal(Box::new(FaultyWalStorage {
        inner: inner2,
        countdown: wal_cd.clone(),
    }))?;
    pager.begin_tx();
    let p2 = pager.alloc_page()?;
    pager.stage_raw_page(p2, coblang_isam::encode_free_page(p2, None));
    pager.commit_tx()?;
    pager.begin_tx();
    pager.stage_raw_page(p1, coblang_isam::encode_free_page(p1, None));
    wal_cd.set(Some(0));
    assert!(pager.commit_tx().is_err());

    pager.set_write_policy(PageWritePolicy::CoalesceDirtyPages);
    pager.begin_tx();
    pager.stage_raw_page(p1, coblang_isam::encode_free_page(p1, None));
    pager.commit_tx()?;
    io_cd.set(Some(0));
    assert!(pager.commit_wal_transaction().is_err());
    pager.sync_storage()?;
    io_cd.set(Some(0));
    assert!(pager.commit_wal_transaction().is_err());
    wal_cd.set(Some(0));
    assert!(pager.commit_wal_transaction().is_err());

    let rb_mem = InMemoryWalStorage::new("rb.wal");
    rb_mem.set_raw_bytes(active_bytes.clone());
    let rb_fw = FaultyWalStorage {
        inner: rb_mem.clone(),
        countdown: wal_cd.clone(),
    };
    pager.attach_wal_with_mode(Box::new(rb_fw), resume_mode)?;
    wal_cd.set(Some(0));
    assert!(pager.rollback_wal_transaction().is_err());
    rb_mem.set_raw_bytes(active_bytes);
    io_cd.set(Some(2));
    assert!(pager.rollback_wal_transaction().is_err());
    Ok(())
}

/// Exercises [`IsamFile`] WAL commit/rollback/sync fault propagation and `VerifyGenerationOnRead` refresh errors.
///
/// # Errors
///
/// Returns `CoblangError` if baseline ISAM setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn isam_file_wal_sync_and_generation_refresh_fault_paths() -> Result<()> {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    let schema = sample_schema()?;
    let io_cd = Rc::new(Cell::new(None));
    let wal_cd = Arc::new(FaultCountdown::default());
    let disk = MemoryDisk::uncreated("isam_flt.idx");
    let factory = FaultyMemoryIoFactory {
        disk,
        countdown: io_cd.clone(),
    };
    let mut f = IsamFile::new_with_factory(
        Box::new(factory.clone()),
        schema.clone(),
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(f.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert_eq!(f.write(b"K001PAYLOAD-0001")?, FileStatusKind::Success00);
    assert_eq!(f.close(CloseDisposition::Normal), FileStatusKind::Success00);

    assert_eq!(f.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    f.attach_wal_to_active_session(Box::new(FaultyWalStorage {
        inner: InMemoryWalStorage::new("if.wal"),
        countdown: wal_cd.clone(),
    }))?;
    io_cd.set(Some(0));
    assert!(f.sync_flush().is_err());
    wal_cd.set(Some(0));
    assert!(f.commit_wal_transaction().is_err());
    wal_cd.set(Some(0));
    assert!(f.rollback_wal_transaction().is_err());

    f.set_shared_coherency(SharedCacheCoherency::CrossProcessGeneration);
    io_cd.set(Some(0));
    assert!(
        f.start(
            KeyIndexId::PRIMARY,
            coblang_isam::StartRelation::Equal,
            b"K001"
        )
        .is_err()
    );
    io_cd.set(Some(0));
    assert!(f.read_next().is_err());
    io_cd.set(Some(0));
    assert!(f.read_by_key(KeyIndexId::PRIMARY, b"K001").is_err());
    io_cd.set(Some(0));
    assert!(f.write(b"K002PAYLOAD-0002").is_err());
    io_cd.set(Some(0));
    assert!(f.rewrite(b"K001PAYLOAD-9999").is_err());
    io_cd.set(Some(0));
    assert!(f.delete_by_primary_key(b"K001").is_err());
    assert_eq!(f.close(CloseDisposition::Normal), FileStatusKind::Success00);

    let mut seq_f = IsamFile::new_with_factory(
        Box::new(factory),
        schema,
        IsamAccessMode::Sequential,
        FileOptionality::Required,
    );
    seq_f.set_shared_coherency(SharedCacheCoherency::CrossProcessGeneration);
    assert_eq!(seq_f.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    io_cd.set(Some(0));
    assert!(seq_f.delete_sequential().is_err());
    Ok(())
}
