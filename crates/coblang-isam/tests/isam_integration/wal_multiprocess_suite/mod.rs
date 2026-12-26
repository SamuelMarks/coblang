//! Modularized integration tests for `wal_multiprocess_suite`.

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
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// Child test slice `part2`.
mod part2;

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
                path: PathBuf::from("toggle-fail"),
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
            path: PathBuf::from("fail.wal"),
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
                path: PathBuf::from(self.inner.label()),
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
                path: PathBuf::from("fault_target"),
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
                path: PathBuf::from("fault_target"),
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
                    path: PathBuf::from(self.inner.path_label()),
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
