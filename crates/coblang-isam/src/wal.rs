//! Page-level `COBLWAL1` undo write-ahead journal for `O(dirty_pages)`
//! `COMMIT`, `ROLLBACK`, and crash-safe recovery on `COBLISAM` indexed files (`Phase G2`).

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use coblang_common::{CoblangError, Result, WalGeneration};

use crate::page::{PAGE_SIZE, PageId, crc32_bytes, crc32_update};

/// Eight-byte magic signature at offset `0..8` of every `COBLWAL1` undo journal file.
pub const WAL_MAGIC_BYTES: [u8; 8] = *b"COBLWAL1";

/// Binary `COBLWAL1` format version (`1`).
pub const WAL_FORMAT_VERSION: u16 = 1;

/// Fixed byte width of the `COBLWAL1` journal file header (`64` bytes).
pub const WAL_HEADER_BYTES: usize = 64;

/// Fixed byte width of each logged undo page frame (`4 + 4 + 4096 = 4104` bytes).
pub const WAL_FRAME_BYTES: usize = 4 + 4 + PAGE_SIZE;

/// Decoded 64-byte `COBLWAL1` undo-journal header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalHeader {
    /// Whether an uncommitted transaction is currently active (`true` = active, `false` = checkpointed).
    pub is_active: bool,
    /// Committed [`WalGeneration`] prior to the active transaction.
    pub base_tx_generation: WalGeneration,
    /// Total 4096-byte page count of the `COBLISAM` data file when the transaction began.
    pub original_page_count: u64,
    /// Number of deduplicated `(page_id, crc32, before_image)` undo frames recorded in the journal.
    pub frame_count: u64,
}

impl WalHeader {
    /// Encodes `self` into a 64-byte IEEE-CRC32-protected `COBLWAL1` header block.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let active_byte: u8 = u8::from(self.is_active);
        let mut prefix = Vec::with_capacity(12);
        prefix.extend_from_slice(&WAL_MAGIC_BYTES);
        prefix.extend_from_slice(&WAL_FORMAT_VERSION.to_le_bytes());
        prefix.push(active_byte);
        prefix.push(0_u8);

        let mut suffix = Vec::with_capacity(48);
        suffix.extend_from_slice(&self.base_tx_generation.get().to_le_bytes());
        suffix.extend_from_slice(&self.original_page_count.to_le_bytes());
        suffix.extend_from_slice(&self.frame_count.to_le_bytes());
        suffix.extend_from_slice(&[0_u8; 24]);

        let crc_state = crc32_update(0xFFFF_FFFF, &prefix);
        let crc = !crc32_update(crc_state, &suffix);

        let mut out = Vec::with_capacity(WAL_HEADER_BYTES);
        out.extend_from_slice(&prefix);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&suffix);
        out
    }

    /// Decodes and CRC32-verifies a 64-byte `COBLWAL1` journal header from `bytes`.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Raw journal bytes (must be at least [`WAL_HEADER_BYTES`] long).
    /// * `wal_label` - Display path of the `.wal` file for error reporting.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] on truncation, bad magic/version, CRC mismatch, or zero generation.
    pub fn decode(bytes: &[u8], wal_label: &str) -> Result<Self> {
        if bytes.len() < WAL_HEADER_BYTES {
            return Err(wal_err(wal_label, 0, "truncated COBLWAL1 journal header"));
        }
        let magic = bytes.get(..8).unwrap_or(&[]);
        if magic != WAL_MAGIC_BYTES {
            return Err(wal_err(wal_label, 0, "invalid COBLWAL1 magic signature"));
        }
        let ver = read_le_u16(bytes, 8);
        if ver != WAL_FORMAT_VERSION {
            return Err(wal_err(wal_label, 0, "unsupported COBLWAL1 format version"));
        }
        let active_raw = bytes.get(10).copied().unwrap_or(2);
        if active_raw > 1 {
            return Err(wal_err(wal_label, 0, "invalid COBLWAL1 active flag byte"));
        }
        let stored_crc = read_le_u32(bytes, 12);
        let head = bytes.get(..12).unwrap_or(&[]);
        let tail = bytes.get(16..WAL_HEADER_BYTES).unwrap_or(&[]);
        let computed_crc = !crc32_update(crc32_update(0xFFFF_FFFF, head), tail);
        if stored_crc != computed_crc {
            return Err(wal_err(wal_label, 0, "COBLWAL1 header CRC32 mismatch"));
        }
        let raw_gen = read_le_u64(bytes, 16);
        let base_tx_generation = WalGeneration::try_new(raw_gen)
            .map_err(|_err| wal_err(wal_label, 0, "COBLWAL1 header has zero base_tx_generation"))?;
        Ok(Self {
            is_active: active_raw == 1,
            base_tx_generation,
            original_page_count: read_le_u64(bytes, 24),
            frame_count: read_le_u64(bytes, 32),
        })
    }
}

/// Decoded `(page_id, before_image)` undo frame inside a `COBLWAL1` journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalUndoFrame {
    /// Zero-based 32-bit `COBLISAM` page identifier.
    pub page_id: u32,
    /// Verified 4096-byte before-image of `page_id` prior to transaction mutation.
    pub before_image: Box<[u8; PAGE_SIZE]>,
}

impl WalUndoFrame {
    /// Serializes `self` into a 4104-byte `(page_id_le, frame_crc32_le, before_image)` frame.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut crc_in = Vec::with_capacity(4 + PAGE_SIZE);
        crc_in.extend_from_slice(&self.page_id.to_le_bytes());
        crc_in.extend_from_slice(self.before_image.as_slice());
        let crc = crc32_bytes(&crc_in);

        let mut out = Vec::with_capacity(WAL_FRAME_BYTES);
        out.extend_from_slice(&self.page_id.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(self.before_image.as_slice());
        out
    }

    /// Decodes and CRC32-verifies a single 4104-byte undo frame at 1-based `frame_index`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Exact 4104-byte frame slice.
    /// * `frame_index` - 1-based frame index for diagnostics.
    /// * `wal_label` - Display path of the `.wal` file.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] on truncation or frame CRC32 corruption.
    pub fn decode(raw: &[u8], frame_index: u64, wal_label: &str) -> Result<Self> {
        if raw.len() != WAL_FRAME_BYTES {
            return Err(wal_err(
                wal_label,
                frame_index,
                "truncated COBLWAL1 undo frame",
            ));
        }
        let page_id = read_le_u32(raw, 0);
        let stored_crc = read_le_u32(raw, 4);
        let img_slice = raw.get(8..WAL_FRAME_BYTES).unwrap_or(&[]);

        let mut crc_state = crc32_update(0xFFFF_FFFF, &page_id.to_le_bytes());
        crc_state = crc32_update(crc_state, img_slice);
        if !crc_state != stored_crc {
            return Err(wal_err(
                wal_label,
                frame_index,
                "COBLWAL1 undo frame CRC32 mismatch",
            ));
        }
        let mut page_box = Box::new([0_u8; PAGE_SIZE]);
        page_box.copy_from_slice(img_slice);
        Ok(Self {
            page_id,
            before_image: page_box,
        })
    }
}

/// Trait port abstracting byte-addressable `<datafile>.wal` persistence (OS filesystem vs `MemoryVfs`).
pub trait WalStoragePort: std::fmt::Debug + Send + Sync {
    /// Returns the human-readable journal path label for diagnostics.
    fn label(&self) -> &str;

    /// Returns `true` when the backing `.wal` journal currently exists and is non-empty.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] if querying metadata fails.
    fn exists(&self) -> Result<bool>;

    /// Reads the entire raw byte contents of the `.wal` journal.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] on underlying I/O failure.
    fn read_all(&self) -> Result<Vec<u8>>;

    /// Writes `bytes` at `offset` into the `.wal` journal, creating the journal if needed.
    ///
    /// # Arguments
    ///
    /// * `offset` - Zero-based byte offset in the `.wal` stream.
    /// * `bytes` - Slice to write.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] on underlying write/seek failure.
    fn write_at(&self, offset: u64, bytes: &[u8]) -> Result<()>;

    /// Flushes and durably syncs pending `.wal` journal writes.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] on sync failure.
    fn sync(&self) -> Result<()>;

    /// Removes or truncates the `.wal` journal upon clean checkpoint completion.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] on removal failure.
    fn clear(&self) -> Result<()>;
}

impl WalStoragePort for Box<dyn WalStoragePort> {
    /// Delegates `label` to the boxed [`WalStoragePort`].
    fn label(&self) -> &str {
        (**self).label()
    }

    /// Delegates `exists` to the boxed [`WalStoragePort`].
    fn exists(&self) -> Result<bool> {
        (**self).exists()
    }

    /// Delegates `read_all` to the boxed [`WalStoragePort`].
    fn read_all(&self) -> Result<Vec<u8>> {
        (**self).read_all()
    }

    /// Delegates `write_at` to the boxed [`WalStoragePort`].
    ///
    /// # Arguments
    ///
    /// * `offset` - Zero-based byte offset in the `.wal` stream.
    /// * `bytes` - Slice to write.
    fn write_at(&self, offset: u64, bytes: &[u8]) -> Result<()> {
        (**self).write_at(offset, bytes)
    }

    /// Delegates `sync` to the boxed [`WalStoragePort`].
    fn sync(&self) -> Result<()> {
        (**self).sync()
    }

    /// Delegates `clear` to the boxed [`WalStoragePort`].
    fn clear(&self) -> Result<()> {
        (**self).clear()
    }
}

/// Trait port abstracting applying undo page images and file-length truncation to a `COBLISAM` file.
pub trait WalRollbackTarget {
    /// Restores `before_image` onto 4096-byte page `page_id` of the `COBLISAM` data file.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Zero-based [`PageId`] being restored.
    /// * `before_image` - Exact 4096-byte page image from before the transaction began.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamStorage`] or [`CoblangError::IsamWalJournal`] on write failure.
    fn restore_page(&mut self, page_id: PageId, before_image: &[u8; PAGE_SIZE]) -> Result<()>;

    /// Truncates the `COBLISAM` data file back to `page_count` 4096-byte pages and syncs.
    ///
    /// # Arguments
    ///
    /// * `page_count` - Original committed page count prior to the rolled-back transaction.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamStorage`] or [`CoblangError::IsamWalJournal`] on truncation failure.
    fn truncate_to_pages(&mut self, page_count: u64) -> Result<()>;
}

/// Thread-safe in-memory [`WalStoragePort`] for freestanding WebAssembly and fault-injection tests.
#[derive(Debug, Clone)]
pub struct InMemoryWalStorage {
    /// Diagnostic label for the virtual `.wal` stream.
    wal_label: String,
    /// Shared byte buffer (`None` when checkpointed/removed).
    buffer: Arc<Mutex<Option<Vec<u8>>>>,
}

impl InMemoryWalStorage {
    /// Creates an empty [`InMemoryWalStorage`] labeled `wal_label`.
    ///
    /// # Arguments
    ///
    /// * `wal_label` - Display path label (e.g. `"mem.isam.wal"`).
    #[must_use]
    pub fn new(wal_label: impl Into<String>) -> Self {
        Self {
            wal_label: wal_label.into(),
            buffer: Arc::new(Mutex::new(None)),
        }
    }

    /// Replaces the raw journal contents (useful for simulating crash or bit-rot corruption in unit tests).
    ///
    /// # Arguments
    ///
    /// * `raw` - Raw `.wal` bytes to install.
    pub fn set_raw_bytes(&self, raw: Vec<u8>) {
        let mut guard = self
            .buffer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(raw);
    }
}

impl WalStoragePort for InMemoryWalStorage {
    /// Returns the virtual `.wal` journal path label.
    fn label(&self) -> &str {
        &self.wal_label
    }

    /// Returns `true` when the in-memory journal holds at least one byte.
    ///
    /// # Errors
    ///
    /// Never fails for [`InMemoryWalStorage`].
    fn exists(&self) -> Result<bool> {
        let guard = self
            .buffer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(guard.as_ref().is_some_and(|b| !b.is_empty()))
    }

    /// Clones the full in-memory journal byte buffer.
    ///
    /// # Errors
    ///
    /// Never fails for [`InMemoryWalStorage`].
    fn read_all(&self) -> Result<Vec<u8>> {
        let guard = self
            .buffer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(guard.clone().unwrap_or_default())
    }

    /// Writes `bytes` at zero-based `offset` inside the in-memory journal buffer.
    ///
    /// # Arguments
    ///
    /// * `offset` - Zero-based byte offset in the `.wal` buffer.
    /// * `bytes` - Byte slice to write.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] if `offset + bytes.len()` overflows `isize::MAX`.
    fn write_at(&self, offset: u64, bytes: &[u8]) -> Result<()> {
        let max_off = u64::try_from(isize::MAX).unwrap_or(u64::MAX);
        let len_u64 = u64::try_from(bytes.len()).unwrap_or(0);
        let end_u64 = offset
            .checked_add(len_u64)
            .filter(|&e| e <= max_off)
            .ok_or_else(|| wal_err(&self.wal_label, 0, "WAL end offset overflow"))?;
        let start = usize::try_from(offset).unwrap_or(0);
        let end = usize::try_from(end_u64).unwrap_or(0);
        {
            let mut guard = self
                .buffer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let buf = guard.get_or_insert_with(Vec::new);
            if buf.len() < end {
                buf.resize(end, 0_u8);
            }
            for (i, &byte_val) in bytes.iter().enumerate() {
                let mut dummy = 0_u8;
                *buf.get_mut(start + i).unwrap_or(&mut dummy) = byte_val;
            }
            drop(guard);
        }
        Ok(())
    }

    /// No-op durability sync for in-memory storage.
    ///
    /// # Errors
    ///
    /// Never fails for [`InMemoryWalStorage`].
    fn sync(&self) -> Result<()> {
        Ok(())
    }

    /// Clears the in-memory journal buffer back to `None`.
    ///
    /// # Errors
    ///
    /// Never fails for [`InMemoryWalStorage`].
    fn clear(&self) -> Result<()> {
        let mut guard = self
            .buffer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
        drop(guard);
        Ok(())
    }
}

/// OS filesystem `<datafile>.wal` implementation of [`WalStoragePort`].
#[derive(Debug, Clone)]
pub struct OsWalStorage {
    /// Physical `.wal` file path (`<datafile>.wal`).
    wal_path: PathBuf,
    /// Cached display string for `wal_path`.
    wal_label: String,
}

impl OsWalStorage {
    /// Constructs an [`OsWalStorage`] sidecar path (`<data_path>.wal`) for `data_path`.
    ///
    /// # Arguments
    ///
    /// * `data_path` - Path to the `COBLISAM` data file.
    #[must_use]
    pub fn for_data_path(data_path: &Path) -> Self {
        let mut os = data_path.as_os_str().to_os_string();
        os.push(".wal");
        let wal_path = PathBuf::from(os);
        let wal_label = wal_path.to_string_lossy().into_owned();
        Self {
            wal_path,
            wal_label,
        }
    }

    /// Returns the sidecar `.wal` file path.
    #[must_use]
    pub fn wal_path(&self) -> &Path {
        &self.wal_path
    }

    /// Converts a unit `std::io::Result<()>` into a [`CoblangError::IsamWalJournal`] result.
    ///
    /// # Arguments
    ///
    /// * `res` - Underlying filesystem operation result.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
    fn map_io_unit(&self, res: std::io::Result<()>) -> Result<()> {
        match res {
            Ok(()) => Ok(()),
            Err(err) => Err(wal_err(&self.wal_label, 0, &err.to_string())),
        }
    }

    /// Opens or creates `self.wal_path` for read/write positioning.
    ///
    /// # Errors
    ///
    /// Returns `io::Error` if an underlying filesystem or I/O stream operation fails.
    fn open_rw_io(&self) -> std::io::Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.wal_path)
    }

    /// Seeks to `offset` and writes `bytes` to `self.wal_path` as a single `std::io::Result<()>`.
    ///
    /// # Arguments
    ///
    /// * `offset` - Zero-based byte offset.
    /// * `bytes` - Byte slice to write.
    ///
    /// # Errors
    ///
    /// Returns `io::Error` if an underlying filesystem or I/O stream operation fails.
    fn write_at_io(&self, offset: u64, bytes: &[u8]) -> std::io::Result<()> {
        let mut f = self.open_rw_io()?;
        let _ignored = f.seek(SeekFrom::Start(offset))?;
        f.write_all(bytes)
    }

    /// Opens `self.wal_path` and invokes `sync_data` as a single `std::io::Result<()>`.
    ///
    /// # Errors
    ///
    /// Returns `io::Error` if an underlying filesystem or I/O stream operation fails.
    fn sync_io(&self) -> std::io::Result<()> {
        let f = self.open_rw_io()?;
        f.sync_data()
    }
}

impl WalStoragePort for OsWalStorage {
    /// Returns the filesystem `.wal` path string.
    fn label(&self) -> &str {
        &self.wal_label
    }

    /// Checks whether `self.wal_path` exists on disk and has positive length.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] on unexpected filesystem metadata errors.
    fn exists(&self) -> Result<bool> {
        match std::fs::metadata(&self.wal_path) {
            Ok(meta) => Ok(meta.len() > 0),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(wal_err(&self.wal_label, 0, &err.to_string())),
        }
    }

    /// Reads the entire contents of `self.wal_path` from disk.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] if opening or reading `self.wal_path` fails.
    fn read_all(&self) -> Result<Vec<u8>> {
        match std::fs::read(&self.wal_path) {
            Ok(bytes) => Ok(bytes),
            Err(err) => Err(wal_err(&self.wal_label, 0, &err.to_string())),
        }
    }

    /// Seeks to `offset` in `self.wal_path` and writes `bytes`.
    ///
    /// # Arguments
    ///
    /// * `offset` - Zero-based byte offset in `self.wal_path`.
    /// * `bytes` - Byte slice to persist.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] if opening, seeking, or writing fails.
    fn write_at(&self, offset: u64, bytes: &[u8]) -> Result<()> {
        self.map_io_unit(self.write_at_io(offset, bytes))
    }

    /// Calls `sync_data` on `self.wal_path` when it exists on disk.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] if opening or syncing fails.
    fn sync(&self) -> Result<()> {
        if !self.exists()? {
            return Ok(());
        }
        self.map_io_unit(self.sync_io())
    }

    /// Unlinks `self.wal_path` if present on disk.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] on permission or directory unlink errors.
    fn clear(&self) -> Result<()> {
        match std::fs::remove_file(&self.wal_path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(wal_err(&self.wal_label, 0, &err.to_string())),
        }
    }
}

/// Policy governing how [`WalJournal`] attaches to an existing `.wal` file on `OPEN`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WalAttachMode {
    /// Replay any active `.wal` undo frames left by an abnormal crash and clear the `.wal`.
    RecoverOrphanedCrash,
    /// Resume appending to an active `.wal` owned by the current live run-unit transaction.
    ResumeLiveTransaction,
}

/// Page-deduplicating `COBLWAL1` undo-journal coordinator (`O(dirty_pages)` `COMMIT` & `ROLLBACK`).
#[derive(Debug)]
pub struct WalJournal<S: WalStoragePort> {
    /// Underlying `.wal` storage port.
    storage: S,
    /// Active transaction header (`None` when no transaction is open).
    active_header: Option<WalHeader>,
    /// Set of [`PageId`]s whose pre-transaction before-image has already been journaled.
    logged_pages: BTreeSet<PageId>,
}

impl<S: WalStoragePort> WalJournal<S> {
    /// Creates a new idle [`WalJournal`] backed by `storage`.
    ///
    /// # Arguments
    ///
    /// * `storage` - Concrete [`WalStoragePort`] (`OsWalStorage` or `InMemoryWalStorage`).
    #[must_use]
    pub const fn new(storage: S) -> Self {
        Self {
            storage,
            active_header: None,
            logged_pages: BTreeSet::new(),
        }
    }

    /// Borrows the underlying [`WalStoragePort`].
    #[must_use]
    pub const fn storage(&self) -> &S {
        &self.storage
    }

    /// Returns `true` when an uncommitted write transaction is currently active.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active_header.is_some()
    }

    /// Returns the number of distinct dirty pages journaled in the current transaction.
    #[must_use]
    pub const fn logged_page_count(&self) -> usize {
        self.logged_pages.len()
    }

    /// Returns `true` when `page_id`'s before-image has already been logged in the active transaction.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Queried [`PageId`].
    #[must_use]
    pub fn has_logged_page(&self, page_id: PageId) -> bool {
        self.logged_pages.contains(&page_id)
    }

    /// Returns `original_page_count` when a transaction is active, or `None` when idle.
    #[must_use]
    pub fn active_original_page_count(&self) -> Option<u64> {
        self.active_header.map(|h| h.original_page_count)
    }

    /// Begins a new undo-journal transaction if one is not already active.
    ///
    /// # Arguments
    ///
    /// * `base_tx_generation` - Committed [`WalGeneration`] before any mutation in this transaction.
    /// * `original_page_count` - Committed 4096-byte page count of the `COBLISAM` file.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] if writing or syncing the initial 64-byte header fails.
    pub fn begin_transaction(
        &mut self,
        base_tx_generation: WalGeneration,
        original_page_count: u64,
    ) -> Result<()> {
        begin_transaction_dyn(
            &self.storage,
            &mut self.active_header,
            &mut self.logged_pages,
            base_tx_generation,
            original_page_count,
        )
    }

    /// Logs `before_image` for `page_id` at most once per active transaction.
    ///
    /// Newly allocated pages (`page_id.as_u64() >= hdr.original_page_count`) do not require a
    /// 4096-byte undo frame because `ROLLBACK` truncates the file back to `original_page_count`.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Pre-existing [`PageId`] about to be dirtied.
    /// * `before_image` - Exact 4096-byte committed page image before mutation.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] if no transaction is active, `page_id` overflows `u32`,
    /// or writing/syncing the frame fails.
    pub fn record_before_image(
        &mut self,
        page_id: PageId,
        before_image: &[u8; PAGE_SIZE],
    ) -> Result<bool> {
        record_before_image_dyn(
            &self.storage,
            &mut self.active_header,
            &mut self.logged_pages,
            page_id,
            before_image,
        )
    }

    /// Checkpoints and removes the `.wal` journal after the `COBLISAM` data file has been synced (`COMMIT`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] if clearing the journal fails.
    pub fn commit_checkpoint(&mut self) -> Result<()> {
        self.active_header = None;
        self.logged_pages.clear();
        self.storage.clear()
    }

    /// Replays all logged undo frames in reverse order onto `target`, truncates newly appended pages,
    /// and clears the `.wal` journal (`ROLLBACK`).
    ///
    /// # Arguments
    ///
    /// * `target` - Destination [`WalRollbackTarget`] (`COBLISAM` file/pager).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] if journal verification or page restoration fails.
    pub fn rollback(&mut self, target: &mut dyn WalRollbackTarget) -> Result<Option<WalHeader>> {
        let recovered = replay_journal_if_active(&self.storage, target)?;
        self.active_header = None;
        self.logged_pages.clear();
        Ok(recovered)
    }

    /// Inspects `self.storage` on `OPEN` and automatically replays any uncheckpointed crash journal.
    ///
    /// # Arguments
    ///
    /// * `target` - Destination [`WalRollbackTarget`] (`COBLISAM` file/pager).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] if an existing `.wal` file is corrupt or cannot be applied.
    pub fn recover_on_open(
        &mut self,
        target: &mut dyn WalRollbackTarget,
    ) -> Result<Option<WalHeader>> {
        self.active_header = None;
        self.logged_pages.clear();
        replay_journal_if_active(&self.storage, target)
    }

    /// Resumes an already-active `.wal` transaction across a `CLOSE` + re-`OPEN` inside the same run-unit.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamWalJournal`] if an existing `.wal` file is corrupt or truncated.
    pub fn resume_if_active(&mut self) -> Result<bool> {
        resume_if_active_dyn(
            &self.storage,
            &mut self.active_header,
            &mut self.logged_pages,
        )
    }
}

/// Non-generic dynamic implementation of [`WalJournal::begin_transaction`].
///
/// # Arguments
///
/// * `storage` - Active `.wal` storage port.
/// * `active_header` - Mutable transaction header slot.
/// * `logged_pages` - Mutable deduplicated page-id set.
/// * `base_tx_generation` - Committed [`WalGeneration`] prior to this transaction.
/// * `original_page_count` - Committed 4096-byte page count.
///
/// # Errors
///
/// Returns [`CoblangError::IsamWalJournal`] if clearing, writing, or syncing `storage` fails.
fn begin_transaction_dyn(
    storage: &dyn WalStoragePort,
    active_header: &mut Option<WalHeader>,
    logged_pages: &mut BTreeSet<PageId>,
    base_tx_generation: WalGeneration,
    original_page_count: u64,
) -> Result<()> {
    if active_header.is_some() {
        return Ok(());
    }
    let hdr = WalHeader {
        is_active: true,
        base_tx_generation,
        original_page_count,
        frame_count: 0,
    };
    storage.clear()?;
    storage.write_at(0, &hdr.encode())?;
    storage.sync()?;
    *active_header = Some(hdr);
    logged_pages.clear();
    Ok(())
}

/// Non-generic dynamic implementation of [`WalJournal::record_before_image`].
///
/// # Arguments
///
/// * `storage` - Active `.wal` storage port.
/// * `active_header` - Mutable transaction header slot.
/// * `logged_pages` - Mutable deduplicated page-id set.
/// * `page_id` - Pre-existing [`PageId`] about to be dirtied.
/// * `before_image` - Exact 4096-byte committed page image before mutation.
///
/// # Errors
///
/// Returns [`CoblangError::IsamWalJournal`] if inactive, `page_id` exceeds `u32`, or I/O fails.
fn record_before_image_dyn(
    storage: &dyn WalStoragePort,
    active_header: &mut Option<WalHeader>,
    logged_pages: &mut BTreeSet<PageId>,
    page_id: PageId,
    before_image: &[u8; PAGE_SIZE],
) -> Result<bool> {
    let Some(mut hdr) = *active_header else {
        return Err(wal_err(
            storage.label(),
            0,
            "cannot record WAL before-image without an active transaction",
        ));
    };
    if page_id.as_u64() >= hdr.original_page_count || !logged_pages.insert(page_id) {
        return Ok(false);
    }
    let Ok(pid_u32) = u32::try_from(page_id.as_u64()) else {
        return Err(wal_err(
            storage.label(),
            hdr.frame_count + 1,
            "page_id exceeds u32 WAL frame limit",
        ));
    };
    let frame = WalUndoFrame {
        page_id: pid_u32,
        before_image: Box::new(*before_image),
    };
    let frame_offset = (WAL_HEADER_BYTES as u64)
        .saturating_add(hdr.frame_count.saturating_mul(WAL_FRAME_BYTES as u64));
    storage.write_at(frame_offset, &frame.encode())?;
    hdr.frame_count = hdr.frame_count.saturating_add(1);
    storage.write_at(0, &hdr.encode())?;
    storage.sync()?;
    *active_header = Some(hdr);
    Ok(true)
}

/// Non-generic dynamic implementation of [`WalJournal::resume_if_active`].
///
/// # Arguments
///
/// * `storage` - Active `.wal` storage port.
/// * `active_header` - Mutable transaction header slot.
/// * `logged_pages` - Mutable deduplicated page-id set.
///
/// # Errors
///
/// Returns [`CoblangError::IsamWalJournal`] if an existing `.wal` file is corrupt or truncated.
fn resume_if_active_dyn(
    storage: &dyn WalStoragePort,
    active_header: &mut Option<WalHeader>,
    logged_pages: &mut BTreeSet<PageId>,
) -> Result<bool> {
    *active_header = None;
    logged_pages.clear();
    if !storage.exists()? {
        return Ok(false);
    }
    let raw = storage.read_all()?;
    let hdr = WalHeader::decode(&raw, storage.label())?;
    if !hdr.is_active {
        storage.clear()?;
        return Ok(false);
    }
    let frames = decode_verified_frames(&raw, &hdr, storage.label())?;
    for frame in &frames {
        logged_pages.insert(PageId::new(u64::from(frame.page_id)));
    }
    *active_header = Some(hdr);
    Ok(true)
}

/// Decodes and CRC32-verifies all `hdr.frame_count` undo frames from `raw`.
///
/// # Arguments
///
/// * `raw` - Complete `.wal` byte buffer.
/// * `hdr` - Verified [`WalHeader`].
/// * `wal_label` - Display path of the `.wal` file.
///
/// # Errors
///
/// Returns [`CoblangError::IsamWalJournal`] if `raw` is truncated or any frame fails CRC32 verification.
fn decode_verified_frames(
    raw: &[u8],
    hdr: &WalHeader,
    wal_label: &str,
) -> Result<Vec<WalUndoFrame>> {
    let max_off = u64::try_from(isize::MAX).unwrap_or(u64::MAX);
    let expected_u64 = hdr
        .frame_count
        .checked_mul(WAL_FRAME_BYTES as u64)
        .and_then(|n| n.checked_add(WAL_HEADER_BYTES as u64))
        .filter(|&n| n <= max_off)
        .ok_or_else(|| wal_err(wal_label, 0, "COBLWAL1 frame_count size overflow"))?;
    let expected_bytes = usize::try_from(expected_u64).unwrap_or(0);
    if raw.len() < expected_bytes {
        return Err(wal_err(
            wal_label,
            hdr.frame_count,
            "COBLWAL1 file shorter than declared frame_count",
        ));
    }
    let frames_slice = raw.get(WAL_HEADER_BYTES..expected_bytes).unwrap_or(&[]);
    let mut frames = Vec::with_capacity(usize::try_from(hdr.frame_count).unwrap_or(0));
    for (idx, chunk) in frames_slice
        .as_chunks::<WAL_FRAME_BYTES>()
        .0
        .iter()
        .enumerate()
    {
        let frame_no = u64::try_from(idx + 1).unwrap_or(1);
        frames.push(WalUndoFrame::decode(chunk, frame_no, wal_label)?);
    }
    Ok(frames)
}

/// Reads `storage`, replays undo frames in reverse if `is_active`, truncates `target`, and clears `storage`.
///
/// # Arguments
///
/// * `storage` - Source [`WalStoragePort`].
/// * `target` - Destination [`WalRollbackTarget`].
///
/// # Errors
///
/// Returns [`CoblangError::IsamWalJournal`] on corrupt headers, truncated frame payloads, or write failures.
fn replay_journal_if_active(
    storage: &dyn WalStoragePort,
    target: &mut dyn WalRollbackTarget,
) -> Result<Option<WalHeader>> {
    if !storage.exists()? {
        return Ok(None);
    }
    let raw = storage.read_all()?;
    let hdr = WalHeader::decode(&raw, storage.label())?;
    if !hdr.is_active {
        storage.clear()?;
        return Ok(None);
    }
    let frames = decode_verified_frames(&raw, &hdr, storage.label())?;
    for frame in frames.iter().rev() {
        target.restore_page(PageId::new(u64::from(frame.page_id)), &frame.before_image)?;
    }
    target.truncate_to_pages(hdr.original_page_count)?;
    storage.clear()?;
    Ok(Some(hdr))
}

/// Builds a [`CoblangError::IsamWalJournal`] error value.
///
/// # Arguments
///
/// * `path` - `.wal` file path or virtual label.
/// * `frame_index` - 0 for header, 1-based for undo frames.
/// * `reason` - Failure explanation.
#[must_use]
fn wal_err(path: &str, frame_index: u64, reason: &str) -> CoblangError {
    CoblangError::IsamWalJournal {
        path: PathBuf::from(path),
        frame_index,
        reason: String::from(reason),
    }
}

/// Reads a little-endian `u16` at `offset` from `buf` without direct indexing.
///
/// # Arguments
///
/// * `buf` - Source byte slice.
/// * `offset` - Zero-based starting byte offset.
#[must_use]
fn read_le_u16(buf: &[u8], offset: usize) -> u16 {
    let b0 = buf.get(offset).copied().unwrap_or(0);
    let b1 = buf.get(offset + 1).copied().unwrap_or(0);
    u16::from_le_bytes([b0, b1])
}

/// Reads a little-endian `u32` at `offset` from `buf` without direct indexing.
///
/// # Arguments
///
/// * `buf` - Source byte slice.
/// * `offset` - Zero-based starting byte offset.
#[must_use]
fn read_le_u32(buf: &[u8], offset: usize) -> u32 {
    let b0 = buf.get(offset).copied().unwrap_or(0);
    let b1 = buf.get(offset + 1).copied().unwrap_or(0);
    let b2 = buf.get(offset + 2).copied().unwrap_or(0);
    let b3 = buf.get(offset + 3).copied().unwrap_or(0);
    u32::from_le_bytes([b0, b1, b2, b3])
}

/// Reads a little-endian `u64` at `offset` from `buf` without direct indexing.
///
/// # Arguments
///
/// * `buf` - Source byte slice.
/// * `offset` - Zero-based starting byte offset.
#[must_use]
fn read_le_u64(buf: &[u8], offset: usize) -> u64 {
    let lo = u64::from(read_le_u32(buf, offset));
    let hi = u64::from(read_le_u32(buf, offset + 4));
    lo | (hi << 32)
}
