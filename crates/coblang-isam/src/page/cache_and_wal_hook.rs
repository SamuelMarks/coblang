//! Cohesive `cache_and_wal_hook` submodule for `page`.

use super::backends::decode_verified_free_page_link;
use super::{
    CachedCleanPage, CleanPageCacheCapacity, CleanPageLruCache, DiskAccessPerm, FileHeaderState,
    IsamSchema, OVERFLOW_CHUNK_CAPACITY, PAGE_SIZE, PageId, PageIo, PageKind, PageWritePolicy,
    Pager, SharedCacheCoherency, VfsPageIo, decode_overflow_page, encode_free_page,
    encode_overflow_page, verify_any_page_frame,
};
use crate::wal::{WalAttachMode, WalHeader, WalJournal, WalRollbackTarget, WalStoragePort};
use coblang_common::{CleanPagePoolCapacity, CoblangError, Result};
use std::collections::BTreeMap;
use std::path::Path;

impl VfsPageIo {
    /// Opens an existing `COBLISAM` virtual file in `vfs` with `writable` permissions.
    ///
    /// # Arguments
    ///
    /// * `vfs` - Shared [`coblang_fileio::MemoryVfs`].
    /// * `path` - Virtual file path.
    /// * `writable` - Read-only vs read-write permission selector.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] (`NotFound`) if `path` does not exist in `vfs`.
    pub fn open_existing(
        vfs: coblang_fileio::MemoryVfs,
        path: &Path,
        writable: DiskAccessPerm,
    ) -> Result<Self> {
        use coblang_fileio::VirtualFsBackend as _;

        if !vfs.file_exists(path) {
            return Err(CoblangError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("virtual ISAM file not found: `{}`", path.display()),
            )));
        }
        Ok(Self {
            vfs,
            path: path.to_path_buf(),
            path_label: path.display().to_string(),
            writable,
        })
    }

    /// Creates or truncates a `COBLISAM` virtual file in `vfs` to zero pages with read-write permissions.
    ///
    /// # Arguments
    ///
    /// * `vfs` - Shared [`coblang_fileio::MemoryVfs`].
    /// * `path` - Virtual file path.
    ///
    /// # Errors
    ///
    /// Propagates any [`CoblangError`] from [`coblang_fileio::VirtualFsBackend::truncate_file`].
    pub fn create_truncated(vfs: coblang_fileio::MemoryVfs, path: &Path) -> Result<Self> {
        use coblang_fileio::VirtualFsBackend as _;

        vfs.truncate_file(path, 0)?;
        Ok(Self {
            vfs,
            path: path.to_path_buf(),
            path_label: path.display().to_string(),
            writable: DiskAccessPerm::ReadWrite,
        })
    }

    /// Computes the byte offset `page_id * 4096` with overflow protection.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Target page identifier.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError::IsamStorage` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
    pub(super) fn byte_offset(&self, page_id: PageId) -> Result<u64> {
        page_id
            .as_u64()
            .checked_mul(PAGE_SIZE as u64)
            .ok_or_else(|| CoblangError::IsamStorage {
                path: std::path::PathBuf::from(self.path_label.clone()),
                page_id: page_id.as_u64(),
                message: String::from("VFS page byte offset overflows u64"),
            })
    }
}

impl PageIo for VfsPageIo {
    /// Returns the virtual path label.
    fn path_label(&self) -> &str {
        &self.path_label
    }

    /// Computes the number of 4096-byte pages stored at `self.path` in [`coblang_fileio::MemoryVfs`].
    fn page_count(&mut self) -> Result<u64> {
        use coblang_fileio::VirtualFsBackend as _;

        let byte_len = self.vfs.file_len(&self.path).ok_or_else(|| {
            CoblangError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("virtual ISAM file missing: `{}`", self.path_label),
            ))
        })?;
        if byte_len % (PAGE_SIZE as u64) != 0 {
            return Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(self.path_label.clone()),
                page_id: byte_len / (PAGE_SIZE as u64),
                message: format!(
                    "VFS file byte length {byte_len} is not a multiple of {PAGE_SIZE}"
                ),
            });
        }
        Ok(byte_len / (PAGE_SIZE as u64))
    }

    /// Reads an exact 4096-byte page at `page_id` from [`coblang_fileio::MemoryVfs`].
    ///
    /// # Arguments
    ///
    /// * `page_id` - Zero-based target page identifier.
    /// * `buf` - Destination 4096-byte buffer.
    fn read_raw_page(&mut self, page_id: PageId, buf: &mut [u8; PAGE_SIZE]) -> Result<()> {
        use coblang_fileio::VirtualFsBackend as _;

        let offset = self.byte_offset(page_id)?;
        let n = self.vfs.read_at(&self.path, offset, buf)?;
        if n != PAGE_SIZE {
            return Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(self.path_label.clone()),
                page_id: page_id.as_u64(),
                message: format!("short VFS page read ({n} of {PAGE_SIZE} bytes)"),
            });
        }
        Ok(())
    }

    /// Writes an exact 4096-byte page `buf` at `page_id` into [`coblang_fileio::MemoryVfs`].
    ///
    /// # Arguments
    ///
    /// * `page_id` - Zero-based target page identifier.
    /// * `buf` - Source 4096-byte buffer.
    fn write_raw_page(&mut self, page_id: PageId, buf: &[u8; PAGE_SIZE]) -> Result<()> {
        use coblang_fileio::VirtualFsBackend as _;

        if self.writable == DiskAccessPerm::ReadOnly {
            return Err(CoblangError::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "VFS ISAM handle opened read-only",
            )));
        }
        let offset = self.byte_offset(page_id)?;
        self.vfs.write_at(&self.path, offset, buf)
    }

    /// Truncates the virtual file in [`coblang_fileio::MemoryVfs`] to `page_count * 4096` bytes.
    ///
    /// # Arguments
    ///
    /// * `page_count` - Retained 4096-byte page count.
    fn truncate_pages(&mut self, page_count: u64) -> Result<()> {
        use coblang_fileio::VirtualFsBackend as _;

        let bytes = self.byte_offset(PageId::new(page_count))?;
        self.vfs.truncate_file(&self.path, bytes)
    }
}

impl CleanPageCacheCapacity {
    /// Disables userspace clean-page caching (`0` retained pages).
    pub const DISABLED: Self = Self(0);

    /// Compact adaptive pool capacity (`64` 4 KiB pages = `256 KiB`) trimming Peak RSS on normal opens.
    pub const COMPACT: Self = Self(CleanPagePoolCapacity::DEFAULT_COMPACT.get());

    /// Default bounded buffer pool capacity (`256` 4 KiB pages = `1 MiB`).
    pub const DEFAULT: Self = Self(256);

    /// Converts a validated [`CleanPagePoolCapacity`] into [`CleanPageCacheCapacity`].
    ///
    /// # Arguments
    ///
    /// * `pool` - Validated [`CleanPagePoolCapacity`].
    #[must_use]
    pub const fn from_pool_capacity(pool: CleanPagePoolCapacity) -> Self {
        Self(pool.get())
    }

    /// Constructs a [`CleanPageCacheCapacity`] retaining up to `max_pages` verified 4 KiB B+Tree pages.
    ///
    /// # Arguments
    ///
    /// * `max_pages` - Maximum retained clean B+Tree pages (`0` disables caching).
    #[must_use]
    pub const fn new(max_pages: usize) -> Self {
        Self(max_pages)
    }

    /// Returns the maximum number of retained clean B+Tree pages.
    #[must_use]
    pub const fn max_pages(self) -> usize {
        self.0
    }
}

impl CleanPageLruCache {
    /// Constructs an empty [`CleanPageLruCache`] bounded by `capacity`.
    ///
    /// # Arguments
    ///
    /// * `capacity` - Maximum retained clean B+Tree pages.
    #[must_use]
    pub const fn new(capacity: CleanPageCacheCapacity) -> Self {
        Self {
            capacity,
            clock: 0,
            entries: BTreeMap::new(),
            order: BTreeMap::new(),
        }
    }

    /// Returns the configured [`CleanPageCacheCapacity`].
    #[must_use]
    pub const fn capacity(&self) -> CleanPageCacheCapacity {
        self.capacity
    }

    /// Returns the number of clean B+Tree pages currently resident in cache.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no clean B+Tree pages are currently cached.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Reconfigures `self` with `capacity`, clearing any previously cached pages.
    ///
    /// # Arguments
    ///
    /// * `capacity` - New [`CleanPageCacheCapacity`].
    pub fn reset_with_capacity(&mut self, capacity: CleanPageCacheCapacity) {
        self.capacity = capacity;
        self.clear();
    }

    /// Evicts every cached clean page while preserving `self.capacity`.
    pub fn clear(&mut self) {
        self.clock = 0;
        self.entries.clear();
        self.order.clear();
    }

    /// Looks up `page_id`, promoting it to most-recently-used on hit.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Target B+Tree [`PageId`].
    #[must_use]
    pub fn get(&mut self, page_id: PageId) -> Option<(PageKind, &[u8; PAGE_SIZE])> {
        let entry = self.entries.get_mut(&page_id)?;
        self.clock = self.clock.wrapping_add(1);
        let _ignored = self.order.remove(&entry.last_tick);
        entry.last_tick = self.clock;
        let _ignored = self.order.insert(self.clock, page_id);
        Some((entry.kind, &entry.raw))
    }

    /// Evicts `page_id` from the cache if present.
    ///
    /// # Arguments
    ///
    /// * `page_id` - [`PageId`] to invalidate.
    pub fn invalidate(&mut self, page_id: PageId) {
        if let Some(removed) = self.entries.remove(&page_id) {
            let _ignored = self.order.remove(&removed.last_tick);
        }
    }

    /// Inserts or updates a verified 4 KiB B+Tree node page, evicting the least-recently-used entry if full.
    ///
    /// Non-B+Tree pages (`Free`, `RecordPayload`, `FileHeader`) invalidate any existing entry for `page_id`.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Target [`PageId`].
    /// * `kind` - Frame-verified [`PageKind`].
    /// * `raw` - Verified 4096-byte page frame.
    pub fn put(&mut self, page_id: PageId, kind: PageKind, raw: [u8; PAGE_SIZE]) {
        if !matches!(kind, PageKind::BTreeInternal | PageKind::BTreeLeaf) {
            self.invalidate(page_id);
            return;
        }
        let cap = self.capacity.max_pages();
        if cap == 0 {
            return;
        }
        self.clock = self.clock.wrapping_add(1);
        if let Some(existing) = self.entries.get_mut(&page_id) {
            let _ignored = self.order.remove(&existing.last_tick);
            existing.kind = kind;
            *existing.raw = raw;
            existing.last_tick = self.clock;
            let _ignored = self.order.insert(self.clock, page_id);
            return;
        }
        if self.entries.len() >= cap {
            let _ignored = self
                .order
                .pop_first()
                .and_then(|(_, victim_pid)| self.entries.remove(&victim_pid));
        }
        let _ignored = self.entries.insert(
            page_id,
            CachedCleanPage {
                kind,
                raw: Box::new(raw),
                last_tick: self.clock,
            },
        );
        let _ignored = self.order.insert(self.clock, page_id);
    }
}

impl WalRollbackTarget for Pager {
    /// Restores `before_image` onto `page_id` in `self.io` and invalidates `self.clean_cache`.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Zero-based [`PageId`] being restored.
    /// * `before_image` - Exact 4096-byte page image from before the rolled-back transaction.
    fn restore_page(&mut self, page_id: PageId, before_image: &[u8; PAGE_SIZE]) -> Result<()> {
        self.clean_cache.invalidate(page_id);
        self.io.write_raw_page(page_id, before_image)
    }

    /// Truncates `self.io` back to `page_count` 4096-byte pages.
    ///
    /// # Arguments
    ///
    /// * `page_count` - Committed page count prior to the rolled-back transaction.
    fn truncate_to_pages(&mut self, page_count: u64) -> Result<()> {
        self.io.truncate_pages(page_count)
    }
}

impl Pager {
    /// Initializes a brand-new `COBLISAM` file on `io` and flushes `PageId::HEADER`.
    ///
    /// # Arguments
    ///
    /// * `io` - Empty/truncated block storage backend.
    /// * `schema` - Validated [`IsamSchema`] written to page `0`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if writing `PageId::HEADER` to `io` fails.
    pub fn create_new(mut io: Box<dyn PageIo>, schema: IsamSchema) -> Result<Self> {
        let header = FileHeaderState::new_empty(schema);
        let raw_hdr = header.encode_page();
        io.write_raw_page(PageId::HEADER, &raw_hdr)?;
        Ok(Self {
            io,
            header,
            saved_header: None,
            staged_pages: BTreeMap::new(),
            clean_cache: CleanPageLruCache::new(CleanPageCacheCapacity::DEFAULT),
            shared_coherency: SharedCacheCoherency::LocalConnectorOnly,
            write_policy: PageWritePolicy::WriteThrough,
            deferred_dirty: BTreeMap::new(),
            deferred_header_dirty: false,
            wal: None,
        })
    }

    /// Opens an existing `COBLISAM` file on `io`, verifying page alignment and `PageId::HEADER` CRC32.
    ///
    /// # Arguments
    ///
    /// * `io` - Existing block storage backend.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if the file is empty, misaligned, truncated, or fails header CRC32/schema checks.
    pub fn open_existing(mut io: Box<dyn PageIo>) -> Result<Self> {
        let physical_pages = io.page_count()?;
        if physical_pages == 0 {
            return Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(io.path_label()),
                page_id: 0,
                message: String::from("ISAM file contains 0 pages"),
            });
        }
        let mut raw_hdr = [0_u8; PAGE_SIZE];
        io.read_raw_page(PageId::HEADER, &mut raw_hdr)?;
        let header = FileHeaderState::decode_page(&raw_hdr, io.path_label())?;
        if header.total_pages > physical_pages {
            return Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(io.path_label()),
                page_id: 0,
                message: format!(
                    "truncated ISAM file: header expects {} pages, found {physical_pages}",
                    header.total_pages
                ),
            });
        }
        Ok(Self {
            io,
            header,
            saved_header: None,
            staged_pages: BTreeMap::new(),
            clean_cache: CleanPageLruCache::new(CleanPageCacheCapacity::DEFAULT),
            shared_coherency: SharedCacheCoherency::LocalConnectorOnly,
            write_policy: PageWritePolicy::WriteThrough,
            deferred_dirty: BTreeMap::new(),
            deferred_header_dirty: false,
            wal: None,
        })
    }

    /// Configures cross-process `tx_generation` header probing on shared opens.
    ///
    /// # Arguments
    ///
    /// * `policy` - [`SharedCacheCoherency`] mode for this pager.
    pub const fn set_shared_coherency(&mut self, policy: SharedCacheCoherency) {
        self.shared_coherency = policy;
    }

    /// Configures dirty-page write-back coalescing (`WITH BULK-ADDITION` & WASI batching).
    ///
    /// # Arguments
    ///
    /// * `policy` - [`PageWritePolicy`] mode for this pager.
    pub const fn set_write_policy(&mut self, policy: PageWritePolicy) {
        self.write_policy = policy;
    }

    /// Probes disk `PageId::HEADER` when `shared_coherency` is [`SharedCacheCoherency::CrossProcessGeneration`],
    /// invalidating `clean_cache` and returning `Ok(true)` if another OS process committed a newer `tx_generation`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if reading or decoding `PageId::HEADER` fails.
    pub fn refresh_if_generation_changed(&mut self) -> Result<bool> {
        if self.shared_coherency == SharedCacheCoherency::LocalConnectorOnly
            || !self.staged_pages.is_empty()
            || self.deferred_header_dirty
        {
            return Ok(false);
        }
        let mut raw_hdr = [0_u8; PAGE_SIZE];
        self.io.read_raw_page(PageId::HEADER, &mut raw_hdr)?;
        let disk_hdr = FileHeaderState::decode_page(&raw_hdr, self.io.path_label())?;
        if disk_hdr.tx_generation != self.header.tx_generation {
            self.header = disk_hdr;
            self.clean_cache.clear();
            return Ok(true);
        }
        Ok(false)
    }

    /// Flushes any coalesced dirty pages (`WITH BULK-ADDITION` / WASI) and `PageId::HEADER` to `self.io`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if writing any buffered page fails.
    pub fn flush_coalesced(&mut self) -> Result<()> {
        if !self.deferred_header_dirty {
            return Ok(());
        }
        for (&pid, raw) in &self.deferred_dirty {
            self.io.write_raw_page(pid, raw)?;
        }
        let raw_hdr = self.header.encode_page();
        self.io.write_raw_page(PageId::HEADER, &raw_hdr)?;
        self.deferred_dirty.clear();
        self.deferred_header_dirty = false;
        Ok(())
    }

    /// Flushes coalesced pages and calls `PageIo::sync_data`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if flushing or syncing fails.
    pub fn sync_storage(&mut self) -> Result<()> {
        self.flush_coalesced()?;
        self.io.sync_data()
    }

    /// Attaches a `COBLWAL1` undo journal `storage` to this pager, performing automatic crash recovery
    /// if an uncheckpointed transaction was left on `storage`.
    ///
    /// # Arguments
    ///
    /// * `storage` - Boxed [`WalStoragePort`] (`OsWalStorage` or `InMemoryWalStorage`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if crash recovery encounters a corrupted journal or page I/O failure.
    pub fn attach_wal(&mut self, storage: Box<dyn WalStoragePort>) -> Result<Option<WalHeader>> {
        self.attach_wal_with_mode(storage, WalAttachMode::RecoverOrphanedCrash)
    }

    /// Attaches or resumes a `COBLWAL1` undo journal `storage` on this pager under `mode`.
    ///
    /// # Arguments
    ///
    /// * `storage` - Boxed [`WalStoragePort`] (`OsWalStorage` or `InMemoryWalStorage`).
    /// * `mode` - Whether to replay an orphaned crash journal or resume a live run-unit transaction.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if crash recovery or frame verification fails.
    pub fn attach_wal_with_mode(
        &mut self,
        storage: Box<dyn WalStoragePort>,
        mode: WalAttachMode,
    ) -> Result<Option<WalHeader>> {
        let mut journal = WalJournal::new(storage);
        let recovered = match mode {
            WalAttachMode::RecoverOrphanedCrash => {
                let rec = journal.recover_on_open(self)?;
                if rec.is_some() {
                    self.reload_header_from_io()?;
                }
                rec
            }
            WalAttachMode::ResumeLiveTransaction => {
                let _ignored = journal.resume_if_active()?;
                None
            }
        };
        self.wal = Some(journal);
        Ok(recovered)
    }

    /// Returns `true` when an attached `WalJournal` currently holds uncommitted mutations.
    #[must_use]
    pub fn has_active_wal_transaction(&self) -> bool {
        self.wal.as_ref().is_some_and(WalJournal::is_active)
    }

    /// Commits and checkpoints the active `COBLWAL1` undo journal (`O(dirty_pages)` `COMMIT`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if flushing coalesced pages, syncing storage, or clearing the `.wal` fails.
    pub fn commit_wal_transaction(&mut self) -> Result<()> {
        self.flush_coalesced()?;
        self.io.sync_data()?;
        if let Some(wal) = self.wal.as_mut() {
            wal.commit_checkpoint()?;
        }
        Ok(())
    }

    /// Replays undo frames from the attached `COBLWAL1` journal in reverse order, truncates newly allocated
    /// pages, and reloads `PageId::HEADER` (`O(dirty_pages)` `ROLLBACK`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if journal replay or header reload fails.
    pub fn rollback_wal_transaction(&mut self) -> Result<bool> {
        self.rollback_tx();
        self.deferred_dirty.clear();
        self.deferred_header_dirty = false;
        let Some(mut wal) = self.wal.take() else {
            return Ok(false);
        };
        let replay_res = wal.rollback(self);
        self.wal = Some(wal);
        if replay_res?.is_some() {
            self.reload_header_from_io()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Reloads `PageId::HEADER` from `self.io` and clears `self.clean_cache` following WAL replay.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `read_raw_page` or a downstream fallible operation fails.
    pub(super) fn reload_header_from_io(&mut self) -> Result<()> {
        let mut raw_hdr = [0_u8; PAGE_SIZE];
        self.io.read_raw_page(PageId::HEADER, &mut raw_hdr)?;
        self.header = FileHeaderState::decode_page(&raw_hdr, self.io.path_label())?;
        self.clean_cache.clear();
        Ok(())
    }

    /// Logs committed 4096-byte before-images into `self.wal` prior to applying `pending` mutations.
    ///
    /// # Arguments
    ///
    /// * `base_hdr` - Pre-mutation [`FileHeaderState`].
    /// * `pending` - Staged `(PageId, raw_page)` pairs being committed.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
    pub(super) fn record_wal_before_commit(
        &mut self,
        base_hdr: &FileHeaderState,
        pending: &[(PageId, [u8; PAGE_SIZE])],
    ) -> Result<()> {
        let Some(mut wal) = self.wal.take() else {
            return Ok(());
        };
        let res = self.record_wal_before_commit_with(&mut wal, base_hdr, pending);
        self.wal = Some(wal);
        res
    }

    /// Logs before-images for `pending` into `wal` while `self.wal` is temporarily detached.
    ///
    /// # Arguments
    ///
    /// * `wal` - Active [`WalJournal`] detached from `self.wal`.
    /// * `base_hdr` - Pre-mutation [`FileHeaderState`].
    /// * `pending` - Staged `(PageId, raw_page)` pairs being committed.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `begin_transaction`, `read_raw_page` or a downstream fallible operation fails.
    pub(super) fn record_wal_before_commit_with(
        &mut self,
        wal: &mut WalJournal<Box<dyn WalStoragePort>>,
        base_hdr: &FileHeaderState,
        pending: &[(PageId, [u8; PAGE_SIZE])],
    ) -> Result<()> {
        if !wal.is_active() {
            wal.begin_transaction(base_hdr.tx_generation, base_hdr.total_pages)?;
            let _ignored = wal.record_before_image(PageId::HEADER, &base_hdr.encode_page())?;
        }
        let orig_pages = wal
            .active_original_page_count()
            .unwrap_or(base_hdr.total_pages);
        let mut needed = Vec::new();
        for &(pid, _) in pending {
            if pid.as_u64() < orig_pages && !wal.has_logged_page(pid) {
                needed.push(pid);
            }
        }
        for pid in needed {
            let mut before = [0_u8; PAGE_SIZE];
            if let Some(&def) = self.deferred_dirty.get(&pid) {
                before = def;
            } else if let Some((_, cached)) = self.clean_cache.get(pid) {
                before = *cached;
            } else {
                self.io.read_raw_page(pid, &mut before)?;
            }
            let _ignored = wal.record_before_image(pid, &before)?;
        }
        Ok(())
    }

    /// Reconfigures the bounded [`CleanPageLruCache`] capacity on this pager.
    ///
    /// # Arguments
    ///
    /// * `capacity` - Target [`CleanPageCacheCapacity`].
    pub fn set_clean_page_cache_capacity(&mut self, capacity: CleanPageCacheCapacity) {
        self.clean_cache.reset_with_capacity(capacity);
    }

    /// Returns an immutable reference to the active [`CleanPageLruCache`].
    #[must_use]
    pub const fn clean_page_cache(&self) -> &CleanPageLruCache {
        &self.clean_cache
    }

    /// Returns the storage path label for error reporting.
    #[must_use]
    pub fn path_label(&self) -> &str {
        self.io.path_label()
    }

    /// Returns an immutable reference to the active [`FileHeaderState`].
    #[must_use]
    pub const fn header(&self) -> &FileHeaderState {
        &self.header
    }

    /// Returns a mutable reference to the active [`FileHeaderState`].
    pub const fn header_mut(&mut self) -> &mut FileHeaderState {
        &mut self.header
    }

    /// Captures a rollback checkpoint prior to a mutating verb (`WRITE`, `REWRITE`, `DELETE`).
    pub fn begin_tx(&mut self) {
        self.saved_header = Some(self.header.clone());
        self.staged_pages.clear();
    }

    /// Discards all staged page mutations and restores `self.header` to the pre-verb checkpoint.
    pub fn rollback_tx(&mut self) {
        if let Some(prev) = self.saved_header.take() {
            self.header = prev;
        }
        self.staged_pages.clear();
    }

    /// Flushes all staged pages in ascending `PageId` order followed by `PageId::HEADER`, updating
    /// or invalidating committed entries in `self.clean_cache`.
    ///
    /// If an I/O write error occurs, `self.header` is rolled back to `saved_header` without mutating `clean_cache`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if writing any staged page or `PageId::HEADER` fails.
    pub fn commit_tx(&mut self) -> Result<()> {
        let base_hdr = self
            .saved_header
            .clone()
            .unwrap_or_else(|| self.header.clone());
        self.header.tx_generation = self
            .header
            .tx_generation
            .next_checked()
            .unwrap_or(self.header.tx_generation);
        let pending: Vec<(PageId, [u8; PAGE_SIZE])> = self
            .staged_pages
            .iter()
            .map(|(&pid, &raw)| (pid, raw))
            .collect();
        if let Err(err) = self.record_wal_before_commit(&base_hdr, &pending) {
            self.rollback_tx();
            return Err(err);
        }
        if self.write_policy == PageWritePolicy::CoalesceDirtyPages {
            for &(pid, raw) in &pending {
                self.deferred_dirty.insert(pid, raw);
            }
            self.deferred_header_dirty = true;
        } else {
            for (pid, raw) in &pending {
                if let Err(err) = self.io.write_raw_page(*pid, raw) {
                    self.rollback_tx();
                    return Err(err);
                }
            }
            let raw_hdr = self.header.encode_page();
            if let Err(err) = self.io.write_raw_page(PageId::HEADER, &raw_hdr) {
                self.rollback_tx();
                return Err(err);
            }
        }
        for (pid, raw) in &pending {
            let tag = raw.get(10).copied().unwrap_or(0);
            match tag {
                3 => self.clean_cache.put(*pid, PageKind::BTreeInternal, *raw),
                4 => self.clean_cache.put(*pid, PageKind::BTreeLeaf, *raw),
                _ => self.clean_cache.invalidate(*pid),
            }
        }
        self.saved_header = None;
        self.staged_pages.clear();
        Ok(())
    }

    /// Reads and frame/CRC32-verifies `page_id` (consulting `staged_pages`, `deferred_dirty`, then `clean_cache`), returning its [`PageKind`] and raw 4096-byte buffer.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Target page identifier.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if `page_id >= total_pages`, I/O fails, or frame/CRC32 verification fails.
    pub fn read_any_verified_page(
        &mut self,
        page_id: PageId,
    ) -> Result<(PageKind, [u8; PAGE_SIZE])> {
        if page_id.as_u64() >= self.header.total_pages {
            return Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(self.io.path_label()),
                page_id: page_id.as_u64(),
                message: format!(
                    "page_id {} out of allocated range (total_pages={})",
                    page_id.as_u64(),
                    self.header.total_pages
                ),
            });
        }
        if let Some(&staged) = self.staged_pages.get(&page_id) {
            let kind = verify_any_page_frame(&staged, page_id, self.io.path_label())?;
            return Ok((kind, staged));
        }
        if let Some(&def) = self.deferred_dirty.get(&page_id) {
            let kind = verify_any_page_frame(&def, page_id, self.io.path_label())?;
            return Ok((kind, def));
        }
        if let Some((kind, cached_raw)) = self.clean_cache.get(page_id) {
            if self.write_policy != PageWritePolicy::CoalesceDirtyPages {
                let _ignored = self.io.page_count()?;
            }
            return Ok((kind, *cached_raw));
        }
        let mut buf = [0_u8; PAGE_SIZE];
        self.io.read_raw_page(page_id, &mut buf)?;
        let kind = verify_any_page_frame(&buf, page_id, self.io.path_label())?;
        self.clean_cache.put(page_id, kind, buf);
        Ok((kind, buf))
    }

    /// Reads and frame/CRC32-verifies `page_id` against `expected_kind` (consulting `staged_pages` first).
    ///
    /// # Arguments
    ///
    /// * `page_id` - Target non-header or header page identifier.
    /// * `expected_kind` - Required [`PageKind`] of `page_id`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if `page_id >= total_pages`, I/O fails, or frame/CRC32/kind verification fails.
    pub fn read_verified_page(
        &mut self,
        page_id: PageId,
        expected_kind: PageKind,
    ) -> Result<[u8; PAGE_SIZE]> {
        let (kind, raw) = self.read_any_verified_page(page_id)?;
        if kind != expected_kind {
            return Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(self.io.path_label()),
                page_id: page_id.as_u64(),
                message: format!("expected page kind {expected_kind:?}, found {kind:?}"),
            });
        }
        Ok(raw)
    }

    /// Stages a framed 4096-byte page in memory for atomic write at `commit_tx`.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Destination non-header page identifier.
    /// * `raw_page` - Complete CRC32-stamped 4096-byte page buffer.
    pub fn stage_raw_page(&mut self, page_id: PageId, raw_page: [u8; PAGE_SIZE]) {
        self.staged_pages.insert(page_id, raw_page);
    }

    /// Allocates a [`PageId`], reusing `header.free_head` if available or extending `total_pages`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if reading a reclaimed freelist page fails or `total_pages` overflows `u64`.
    pub fn alloc_page(&mut self) -> Result<PageId> {
        if let Some(free_id) = self.header.free_head {
            let raw = self.read_verified_page(free_id, PageKind::Free)?;
            let next_free = decode_verified_free_page_link(&raw);
            self.header.free_head = next_free;
            return Ok(free_id);
        }
        let fresh = PageId::new(self.header.total_pages);
        let next_total = fresh.checked_next(self.io.path_label())?;
        self.header.total_pages = next_total.as_u64();
        Ok(fresh)
    }

    /// Pushes `page_id` onto the LIFO freelist (`PageKind::Free`) inside the active transaction.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Non-header [`PageId`] being reclaimed.
    pub fn free_page(&mut self, page_id: PageId) {
        let prev_head = self.header.free_head;
        let raw = encode_free_page(page_id, prev_head);
        self.staged_pages.insert(page_id, raw);
        self.header.free_head = Some(page_id);
    }

    /// Stores a large byte slice across one or more chained [`PageKind::RecordPayload`] pages.
    ///
    /// # Arguments
    ///
    /// * `payload` - Non-empty byte slice to store across overflow pages.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if `payload` is empty or allocating any page fails.
    pub fn write_overflow_chain(&mut self, payload: &[u8]) -> Result<PageId> {
        if payload.is_empty() {
            return Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(self.io.path_label()),
                page_id: 0,
                message: String::from("overflow payload must not be empty"),
            });
        }
        let chunks: Vec<&[u8]> = payload.chunks(OVERFLOW_CHUNK_CAPACITY).collect();
        let mut page_ids = Vec::with_capacity(chunks.len());
        for _ in 0..chunks.len() {
            page_ids.push(self.alloc_page()?);
        }
        for (idx, (&pid, &chunk)) in page_ids.iter().zip(chunks.iter()).enumerate() {
            let next_id = page_ids.get(idx + 1).copied();
            let raw = encode_overflow_page(pid, next_id, chunk);
            self.stage_raw_page(pid, raw);
        }
        Ok(page_ids.first().copied().unwrap_or(PageId::HEADER))
    }

    /// Reassembles `expected_len` bytes from a [`PageKind::RecordPayload`] chain starting at `first_page`.
    ///
    /// # Arguments
    ///
    /// * `first_page` - Head [`PageId`] of the overflow chain.
    /// * `expected_len` - Exact expected reassembled byte count.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamStorage`] on I/O failure, checksum corruption, chain cycle, or length mismatch.
    pub fn read_overflow_chain(
        &mut self,
        first_page: PageId,
        expected_len: u32,
    ) -> Result<Vec<u8>> {
        let target_len = usize::try_from(expected_len).unwrap_or(usize::MAX);
        let max_hops = self.header.total_pages;
        let mut out = Vec::with_capacity(target_len.min(65_536));
        let mut cur = Some(first_page);
        let mut hops = 0_u64;
        while let Some(pid) = cur {
            hops += 1;
            if hops > max_hops {
                return Err(CoblangError::IsamStorage {
                    path: std::path::PathBuf::from(self.io.path_label()),
                    page_id: pid.as_u64(),
                    message: String::from("cycle detected in RecordPayload overflow chain"),
                });
            }
            let raw = self.read_verified_page(pid, PageKind::RecordPayload)?;
            let (next_page, chunk) = decode_overflow_page(&raw, pid, self.io.path_label())?;
            out.extend_from_slice(chunk);
            cur = next_page;
        }
        if out.len() != target_len {
            return Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(self.io.path_label()),
                page_id: first_page.as_u64(),
                message: format!(
                    "overflow chain length mismatch: expected {target_len} bytes, got {}",
                    out.len()
                ),
            });
        }
        Ok(out)
    }

    /// Reclaims every [`PageKind::RecordPayload`] page in the chain starting at `first_page`.
    ///
    /// # Arguments
    ///
    /// * `first_page` - Head [`PageId`] of the overflow chain to free.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamStorage`] if any overflow page is unreadable/corrupted or forms a cycle.
    pub fn free_overflow_chain(&mut self, first_page: PageId) -> Result<()> {
        let max_hops = self.header.total_pages;
        let mut to_free = Vec::new();
        let mut cur = Some(first_page);
        let mut hops = 0_u64;
        while let Some(pid) = cur {
            hops += 1;
            if hops > max_hops {
                return Err(CoblangError::IsamStorage {
                    path: std::path::PathBuf::from(self.io.path_label()),
                    page_id: pid.as_u64(),
                    message: String::from("cycle detected while freeing overflow chain"),
                });
            }
            let raw = self.read_verified_page(pid, PageKind::RecordPayload)?;
            let (next_page, _) = decode_overflow_page(&raw, pid, self.io.path_label())?;
            to_free.push(pid);
            cur = next_page;
        }
        for pid in to_free {
            self.free_page(pid);
        }
        Ok(())
    }
}
