//! Pluggable random-access storage abstraction (`OsFileSystem` & `InMemoryFileSystem` with
//! deterministic fault injection) and multi-connector file/record lock registry (`"51"` & `"61"`).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use coblang_common::{
    CoblangError, FileConnectorId, FileStatusKind, IoSlabCapacity, RecordLockSlotOffset, Result,
};

use crate::types::{LockMode, OpenMode, ReelMediumKind, WriteSlabPolicy};
pub use crate::vfs::{
    MemoryVfs, MemoryVfsStream, VFS_PAGE_BYTES, VirtualFsBackend, global_memory_vfs,
    normalize_vfs_path,
};

/// Physical file existence indicator returned by [`StorageBackend::path_exists`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FilePresence {
    /// Physical file exists at the given path.
    Present,
    /// Physical file does not exist at the given path.
    Absent,
}

/// Concrete low-level open operation requested from a [`StorageBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageOpenRequest {
    /// Open existing file read-only at offset 0.
    ReadOnly,
    /// Create or truncate file for writing at offset 0.
    CreateTruncateWrite,
    /// Create or truncate file for reading and writing at offset 0 (`RELATIVE` `OPEN OUTPUT`).
    CreateTruncateReadWrite,
    /// Open existing file for reading and writing without truncation at offset 0.
    ReadWriteExisting,
    /// Open or create file for reading and writing without truncation at offset 0.
    ReadWriteCreate,
    /// Open existing file positioned at EOF for appending.
    AppendExisting,
    /// Open or create file positioned at EOF for appending.
    AppendCreate,
}

/// Outcome of a file-sharing (`"61"`) or record-lock (`"51"`) request on [`FileLockRegistry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LockOutcome {
    /// Lock or sharing check succeeded.
    Granted,
    /// Contended with another connector; carries `"51"` or `"61"`.
    Denied(FileStatusKind),
}

/// Random-access byte stream supporting read, write, flush, and seek operations.
pub trait RandomAccessStream: std::fmt::Debug {
    /// Reads up to `buf.len()` bytes from the current cursor, returning `0` at EOF.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination byte slice.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] on underlying stream read failure.
    fn read_bytes(&mut self, buf: &mut [u8]) -> Result<usize>;

    /// Writes all bytes of `buf` at the current cursor.
    ///
    /// # Arguments
    ///
    /// * `buf` - Source byte slice to write completely.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] on underlying stream write failure.
    fn write_bytes(&mut self, buf: &[u8]) -> Result<()>;

    /// Flushes buffered writes to the underlying storage medium.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] on underlying stream flush failure.
    fn flush_bytes(&mut self) -> Result<()>;

    /// Repositions the stream cursor according to `pos` and returns the new 0-based byte offset.
    ///
    /// # Arguments
    ///
    /// * `pos` - Target [`SeekFrom`] specification.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] on underlying stream seek failure.
    fn seek_pos(&mut self, pos: SeekFrom) -> Result<u64>;
}

/// Indicates whether a [`StorageBackend`] benefits from user-space sequential write-slab batching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackendWriteBuffering {
    /// Batch sequential `OUTPUT`/`EXTEND` writes in a `64 KiB` slab to coalesce kernel `write()` syscalls.
    SlabBuffered,
    /// Forward every `write_record` directly to [`RandomAccessStream::write_bytes`] (virtual/fault-injection backends).
    DirectPerRecord,
}

/// Pluggable filesystem backend enabling both native OS files and deterministic fault-injected tests.
pub trait StorageBackend: std::fmt::Debug {
    /// Checks whether `path` currently exists in this storage backend.
    ///
    /// # Arguments
    ///
    /// * `path` - Target filesystem path.
    fn path_exists(&self, path: &Path) -> FilePresence;

    /// Returns this backend's default sequential write-slab buffering preference.
    fn default_write_buffering(&self) -> BackendWriteBuffering {
        BackendWriteBuffering::DirectPerRecord
    }

    /// Opens `path` using the requested [`StorageOpenRequest`] disposition.
    ///
    /// # Arguments
    ///
    /// * `path` - Target filesystem path.
    /// * `request` - Low-level open disposition.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] on underlying open failure.
    fn open_stream(
        &mut self,
        path: &Path,
        request: StorageOpenRequest,
    ) -> Result<Box<dyn RandomAccessStream>>;

    /// Deletes `path` from the storage backend (`DELETE FILE`).
    ///
    /// # Arguments
    ///
    /// * `path` - Target filesystem path to remove.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] on underlying removal failure.
    fn remove_path(&mut self, path: &Path) -> Result<()>;
}

impl RandomAccessStream for File {
    /// Reads bytes via [`Read::read`].
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination buffer.
    fn read_bytes(&mut self, buf: &mut [u8]) -> Result<usize> {
        Read::read(self, buf).map_err(CoblangError::Io)
    }

    /// Writes all bytes via [`Write::write_all`] and flushes stream buffers (`wasm32-wasip2` `OutputStream`).
    ///
    /// # Arguments
    ///
    /// * `buf` - Source buffer.
    fn write_bytes(&mut self, buf: &[u8]) -> Result<()> {
        Write::write_all(self, buf).map_err(CoblangError::Io)?;
        Write::flush(self).map_err(CoblangError::Io)
    }

    /// Flushes buffered data via [`Write::flush`].
    fn flush_bytes(&mut self) -> Result<()> {
        Write::flush(self).map_err(CoblangError::Io)
    }

    /// Seeks via [`Seek::seek`] (invalidating cached `WASIp2` `InputStream`/`OutputStream` cursors).
    ///
    /// # Arguments
    ///
    /// * `pos` - Target seek position.
    fn seek_pos(&mut self, pos: SeekFrom) -> Result<u64> {
        #[cfg(all(target_os = "wasi", target_env = "p2"))]
        {
            let target = match pos {
                SeekFrom::Start(p) => p,
                SeekFrom::End(delta) => {
                    let end = self.metadata().map_err(CoblangError::Io)?.len();
                    let signed = i128::from(end).saturating_add(i128::from(delta)).max(0);
                    u64::try_from(signed).unwrap_or(u64::MAX)
                }
                SeekFrom::Current(delta) => {
                    let cur = Seek::stream_position(self).map_err(CoblangError::Io)?;
                    let signed = i128::from(cur).saturating_add(i128::from(delta)).max(0);
                    u64::try_from(signed).unwrap_or(u64::MAX)
                }
            };
            let _ignored = Seek::seek(self, SeekFrom::Start(target.saturating_add(1)))
                .map_err(CoblangError::Io)?;
            return Seek::seek(self, SeekFrom::Start(target)).map_err(CoblangError::Io);
        }
        #[cfg(not(all(target_os = "wasi", target_env = "p2")))]
        {
            Seek::seek(self, pos).map_err(CoblangError::Io)
        }
    }
}

/// Selects Win32 NTFS kernel cache flags (`FILE_FLAG_SEQUENTIAL_SCAN` vs `FILE_FLAG_RANDOM_ACCESS`) for `request`.
///
/// # Arguments
///
/// * `request` - Low-level [`StorageOpenRequest`] disposition.
#[must_use]
pub const fn ntfs_cache_flags_for_request(request: StorageOpenRequest) -> u32 {
    /// `FILE_FLAG_SEQUENTIAL_SCAN` (`0x0800_0000`).
    const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
    /// `FILE_FLAG_RANDOM_ACCESS` (`0x1000_0000`).
    const FILE_FLAG_RANDOM_ACCESS: u32 = 0x1000_0000;
    match request {
        StorageOpenRequest::ReadOnly
        | StorageOpenRequest::CreateTruncateWrite
        | StorageOpenRequest::AppendExisting
        | StorageOpenRequest::AppendCreate => FILE_FLAG_SEQUENTIAL_SCAN,
        StorageOpenRequest::CreateTruncateReadWrite
        | StorageOpenRequest::ReadWriteExisting
        | StorageOpenRequest::ReadWriteCreate => FILE_FLAG_RANDOM_ACCESS,
    }
}

/// Selects Win32 `dwShareMode` flags (`0` exclusive, `0x05` read+delete, `0x07` read+write+delete) for `sharing`.
///
/// # Arguments
///
/// * `sharing` - COBOL [`crate::types::LockSharingMode`] policy.
#[must_use]
pub const fn win32_share_mode_for_sharing(sharing: crate::types::LockSharingMode) -> u32 {
    match sharing {
        crate::types::LockSharingMode::NoOther => 0,
        crate::types::LockSharingMode::ReadOnly => 0x05,
        crate::types::LockSharingMode::AllOther => 0x07,
    }
}

/// Native POSIX / host OS filesystem backend backed by [`std::fs::File`].
#[derive(Debug, Clone, Copy, Default)]
pub struct OsFileSystem;

impl StorageBackend for OsFileSystem {
    /// Queries [`Path::exists`] on the host OS.
    ///
    /// # Arguments
    ///
    /// * `path` - Target filesystem path.
    fn path_exists(&self, path: &Path) -> FilePresence {
        if path.exists() {
            FilePresence::Present
        } else {
            FilePresence::Absent
        }
    }

    /// Enables `64 KiB` write-slab batching over host OS file descriptors.
    fn default_write_buffering(&self) -> BackendWriteBuffering {
        BackendWriteBuffering::SlabBuffered
    }

    /// Opens `path` using [`OpenOptions`] matching `request`.
    ///
    /// # Arguments
    ///
    /// * `path` - Target filesystem path.
    /// * `request` - Low-level open disposition.
    fn open_stream(
        &mut self,
        path: &Path,
        request: StorageOpenRequest,
    ) -> Result<Box<dyn RandomAccessStream>> {
        if path.is_dir() {
            return Err(CoblangError::Io(io::Error::from(ErrorKind::IsADirectory)));
        }
        let mut opts = OpenOptions::new();
        match request {
            StorageOpenRequest::ReadOnly => {
                opts.read(true);
            }
            StorageOpenRequest::CreateTruncateWrite => {
                opts.write(true).create(true).truncate(true);
            }
            StorageOpenRequest::CreateTruncateReadWrite => {
                opts.read(true).write(true).create(true).truncate(true);
            }
            StorageOpenRequest::ReadWriteExisting => {
                opts.read(true).write(true);
            }
            StorageOpenRequest::ReadWriteCreate => {
                opts.read(true).write(true).create(true).truncate(false);
            }
            StorageOpenRequest::AppendExisting => {
                opts.write(true).append(true);
            }
            StorageOpenRequest::AppendCreate => {
                opts.write(true).create(true).append(true);
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            opts.custom_flags(ntfs_cache_flags_for_request(request));
        }
        let file = opts.open(path).map_err(CoblangError::Io)?;
        Ok(Box::new(file))
    }

    /// Removes `path` via [`std::fs::remove_file`].
    ///
    /// # Arguments
    ///
    /// * `path` - Target filesystem path.
    fn remove_path(&mut self, path: &Path) -> Result<()> {
        std::fs::remove_file(path).map_err(CoblangError::Io)
    }
}

/// Scheduled fault-injection rule inside [`InMemoryFileSystem`].
#[derive(Debug, Clone, Copy)]
struct ScheduledFault {
    /// Remaining successful I/O operations before returning `error_kind`.
    ops_remaining: usize,
    /// [`ErrorKind`] injected once `ops_remaining` reaches `0`.
    error_kind: ErrorKind,
}

/// Shared mutable state inside [`InMemoryFileSystem`].
#[derive(Debug, Default)]
struct InMemoryState {
    /// File byte buffers keyed by path.
    files: BTreeMap<PathBuf, Rc<RefCell<Vec<u8>>>>,
    /// Paths marked read-only (simulating `ErrorKind::PermissionDenied` on write/remove).
    read_only_paths: BTreeSet<PathBuf>,
    /// Optional countdown fault injector triggered on open/read/write/flush/seek/remove.
    scheduled_fault: Option<ScheduledFault>,
}

impl InMemoryState {
    /// Steps the fault countdown, returning an injected [`CoblangError::Io`] when armed at `0`.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError::Io` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
    fn check_fault(&mut self) -> Result<()> {
        let Some(mut fault) = self.scheduled_fault else {
            return Ok(());
        };
        if fault.ops_remaining == 0 {
            self.scheduled_fault = None;
            Err(CoblangError::Io(io::Error::new(
                fault.error_kind,
                "injected storage fault",
            )))
        } else {
            fault.ops_remaining -= 1;
            self.scheduled_fault = Some(fault);
            Ok(())
        }
    }
}

/// Deterministic in-memory filesystem backend supporting multi-handle sharing and fault injection.
#[derive(Debug, Clone, Default)]
pub struct InMemoryFileSystem {
    /// Shared interior state across cloned handles (so two engines can share one virtual disk).
    state: Rc<RefCell<InMemoryState>>,
}

impl InMemoryFileSystem {
    /// Creates an empty [`InMemoryFileSystem`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Pre-populates `path` with `bytes`.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    /// * `bytes` - Initial file contents.
    pub fn seed_file(&self, path: &Path, bytes: &[u8]) {
        self.state
            .borrow_mut()
            .files
            .insert(PathBuf::from(path), Rc::new(RefCell::new(bytes.to_vec())));
    }

    /// Reads a snapshot of the current raw bytes stored at `path`, if present.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    #[must_use]
    pub fn snapshot(&self, path: &Path) -> Option<Vec<u8>> {
        self.state
            .borrow()
            .files
            .get(path)
            .map(|buf| buf.borrow().clone())
    }

    /// Marks `path` as read-only so write/create/truncate/append/remove attempts return `PermissionDenied`.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path to mark read-only.
    pub fn mark_read_only(&self, path: &Path) {
        self.state
            .borrow_mut()
            .read_only_paths
            .insert(PathBuf::from(path));
    }

    /// Arms a one-shot fault that will fail with `error_kind` after `ops_before_failure` operations.
    ///
    /// # Arguments
    ///
    /// * `ops_before_failure` - Count of operations allowed to succeed before failing (`0` fails next op).
    /// * `error_kind` - [`ErrorKind`] to inject.
    pub fn inject_fault_after(&self, ops_before_failure: usize, error_kind: ErrorKind) {
        self.state.borrow_mut().scheduled_fault = Some(ScheduledFault {
            ops_remaining: ops_before_failure,
            error_kind,
        });
    }
}

/// Stream modes tracked by [`InMemoryStream`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InMemoryWriteMode {
    /// Stream disallows writes.
    ReadOnly,
    /// Writes overwrite at current `cursor`.
    PositionedWrite,
    /// Writes always append at buffer end.
    AppendAtEnd,
}

/// Open stream handle into an [`InMemoryFileSystem`] buffer.
#[derive(Debug)]
pub struct InMemoryStream {
    /// Shared filesystem state for fault injection checks.
    fs_state: Rc<RefCell<InMemoryState>>,
    /// Shared byte buffer of the opened virtual file.
    buffer: Rc<RefCell<Vec<u8>>>,
    /// Current 0-based stream cursor.
    cursor: u64,
    /// Write mode (`ReadOnly`, `PositionedWrite`, `AppendAtEnd`).
    write_mode: InMemoryWriteMode,
}

impl RandomAccessStream for InMemoryStream {
    /// Reads bytes from the in-memory vector starting at `self.cursor`.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination slice.
    fn read_bytes(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.fs_state.borrow_mut().check_fault()?;
        let data = self.buffer.borrow();
        let start = usize::try_from(self.cursor).unwrap_or(data.len());
        let avail = data.get(start..).unwrap_or(&[]);
        let n = avail.len().min(buf.len());
        for (dst, &src) in buf.iter_mut().zip(avail.iter().take(n)) {
            *dst = src;
        }
        self.cursor = self.cursor.saturating_add(n as u64);
        Ok(n)
    }

    /// Writes `buf` into the in-memory vector at `self.cursor` (or EOF in append mode).
    ///
    /// # Arguments
    ///
    /// * `buf` - Source slice.
    fn write_bytes(&mut self, buf: &[u8]) -> Result<()> {
        self.fs_state.borrow_mut().check_fault()?;
        match self.write_mode {
            InMemoryWriteMode::ReadOnly => Err(CoblangError::Io(io::Error::new(
                ErrorKind::PermissionDenied,
                "stream is read-only",
            ))),
            InMemoryWriteMode::AppendAtEnd => {
                let mut data = self.buffer.borrow_mut();
                data.extend_from_slice(buf);
                self.cursor = data.len() as u64;
                Ok(())
            }
            InMemoryWriteMode::PositionedWrite => {
                let mut data = self.buffer.borrow_mut();
                let start = usize::try_from(self.cursor).unwrap_or(usize::MAX);
                let end = start.checked_add(buf.len()).ok_or_else(|| {
                    CoblangError::Io(io::Error::new(ErrorKind::FileTooLarge, "length overflow"))
                })?;
                if data.len() < end {
                    data.resize(end, 0);
                }
                for (dst, &src) in data.iter_mut().skip(start).zip(buf.iter()) {
                    *dst = src;
                }
                self.cursor = end as u64;
                Ok(())
            }
        }
    }

    /// Checks fault injection on flush.
    fn flush_bytes(&mut self) -> Result<()> {
        self.fs_state.borrow_mut().check_fault()
    }

    /// Updates `self.cursor` according to `pos`.
    ///
    /// # Arguments
    ///
    /// * `pos` - Target seek position.
    fn seek_pos(&mut self, pos: SeekFrom) -> Result<u64> {
        self.fs_state.borrow_mut().check_fault()?;
        let len = self.buffer.borrow().len() as u64;
        let next = match pos {
            SeekFrom::Start(off) => Some(off),
            SeekFrom::End(delta) => len.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.cursor.checked_add_signed(delta),
        }
        .ok_or_else(|| {
            CoblangError::Io(io::Error::new(
                ErrorKind::InvalidInput,
                "negative or overflowing seek",
            ))
        })?;
        self.cursor = next;
        Ok(next)
    }
}

impl StorageBackend for InMemoryFileSystem {
    /// Checks whether `path` is present in the virtual file map.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn path_exists(&self, path: &Path) -> FilePresence {
        if self.state.borrow().files.contains_key(path) {
            FilePresence::Present
        } else {
            FilePresence::Absent
        }
    }

    /// Opens or creates an [`InMemoryStream`] matching `request`.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    /// * `request` - Low-level open disposition.
    fn open_stream(
        &mut self,
        path: &Path,
        request: StorageOpenRequest,
    ) -> Result<Box<dyn RandomAccessStream>> {
        let mut st = self.state.borrow_mut();
        st.check_fault()?;
        let needs_write = request != StorageOpenRequest::ReadOnly;
        if needs_write && st.read_only_paths.contains(path) {
            return Err(CoblangError::Io(io::Error::new(
                ErrorKind::PermissionDenied,
                "virtual path is marked read-only",
            )));
        }

        let (buffer, cursor, write_mode) = match request {
            StorageOpenRequest::ReadOnly => {
                let buf = st.files.get(path).cloned().ok_or_else(|| {
                    CoblangError::Io(io::Error::new(
                        ErrorKind::NotFound,
                        "virtual file not found",
                    ))
                })?;
                (buf, 0, InMemoryWriteMode::ReadOnly)
            }
            StorageOpenRequest::CreateTruncateWrite
            | StorageOpenRequest::CreateTruncateReadWrite => {
                let buf = st
                    .files
                    .entry(PathBuf::from(path))
                    .or_insert_with(|| Rc::new(RefCell::new(Vec::new())))
                    .clone();
                buf.borrow_mut().clear();
                (buf, 0, InMemoryWriteMode::PositionedWrite)
            }
            StorageOpenRequest::ReadWriteExisting => {
                let buf = st.files.get(path).cloned().ok_or_else(|| {
                    CoblangError::Io(io::Error::new(
                        ErrorKind::NotFound,
                        "virtual file not found",
                    ))
                })?;
                (buf, 0, InMemoryWriteMode::PositionedWrite)
            }
            StorageOpenRequest::ReadWriteCreate => {
                let buf = st
                    .files
                    .entry(PathBuf::from(path))
                    .or_insert_with(|| Rc::new(RefCell::new(Vec::new())))
                    .clone();
                (buf, 0, InMemoryWriteMode::PositionedWrite)
            }
            StorageOpenRequest::AppendExisting => {
                let buf = st.files.get(path).cloned().ok_or_else(|| {
                    CoblangError::Io(io::Error::new(
                        ErrorKind::NotFound,
                        "virtual file not found",
                    ))
                })?;
                let end = buf.borrow().len() as u64;
                (buf, end, InMemoryWriteMode::AppendAtEnd)
            }
            StorageOpenRequest::AppendCreate => {
                let buf = st
                    .files
                    .entry(PathBuf::from(path))
                    .or_insert_with(|| Rc::new(RefCell::new(Vec::new())))
                    .clone();
                let end = buf.borrow().len() as u64;
                (buf, end, InMemoryWriteMode::AppendAtEnd)
            }
        };

        drop(st);
        Ok(Box::new(InMemoryStream {
            fs_state: Rc::clone(&self.state),
            buffer,
            cursor,
            write_mode,
        }))
    }

    /// Removes `path` from the virtual file map.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn remove_path(&mut self, path: &Path) -> Result<()> {
        let mut st = self.state.borrow_mut();
        st.check_fault()?;
        if st.read_only_paths.contains(path) {
            return Err(CoblangError::Io(io::Error::new(
                ErrorKind::PermissionDenied,
                "virtual path is marked read-only",
            )));
        }
        st.files.remove(path).map(|_| ()).ok_or_else(|| {
            CoblangError::Io(io::Error::new(
                ErrorKind::NotFound,
                "virtual file not found",
            ))
        })
    }
}

/// Requested advisory byte-range record lock mode passed to [`OsRecordLockPort`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecordLockKind {
    /// Non-exclusive shared reader probe (`F_RDLCK` / shared `LockFileEx`).
    Shared,
    /// Exclusive writer/updater record lock (`F_WRLCK` / `LOCKFILE_EXCLUSIVE_LOCK`).
    Exclusive,
}

/// Non-blocking outcome returned by [`OsRecordLockPort::try_acquire_record_lock`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecordLockAttempt {
    /// OS byte-range lock at the requested [`RecordLockSlotOffset`] was acquired.
    Granted,
    /// Another OS process currently holds a conflicting byte-range lock (`FILE STATUS "51"`).
    Contended51,
}

/// `#![forbid(unsafe_code)]` port abstracting cross-process OS byte-range record locks (`Phase G2`).
pub trait OsRecordLockPort: std::fmt::Debug + Send + Sync {
    /// Attempts to acquire a non-blocking 1-byte lock at `slot` for `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - Physical file path whose record slot is being locked.
    /// * `slot` - Validated 62-bit high-offset [`RecordLockSlotOffset`].
    /// * `kind` - Shared vs exclusive [`RecordLockKind`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::OsRecordLock`] on underlying OS lock-table or descriptor errors.
    fn try_acquire_record_lock(
        &self,
        path: &Path,
        slot: RecordLockSlotOffset,
        kind: RecordLockKind,
    ) -> Result<RecordLockAttempt>;

    /// Releases a previously acquired 1-byte lock at `slot` for `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - Physical file path whose record slot is being unlocked.
    /// * `slot` - Validated [`RecordLockSlotOffset`] to unlock.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::OsRecordLock`] if the OS unlock syscall fails.
    fn release_record_lock(&self, path: &Path, slot: RecordLockSlotOffset) -> Result<()>;

    /// Releases every slot in `slots` held on `path` when closing or unlocking a connector.
    ///
    /// # Arguments
    ///
    /// * `path` - Physical file path being unlocked or closed.
    /// * `slots` - Slice of held [`RecordLockSlotOffset`]s to release.
    ///
    /// # Errors
    ///
    /// Returns the first [`CoblangError::OsRecordLock`] encountered while releasing `slots`.
    fn release_all_for_connector(&self, path: &Path, slots: &[RecordLockSlotOffset]) -> Result<()> {
        let mut first_err = None;
        for &slot in slots {
            if let Err(err) = self.release_record_lock(path, slot)
                && first_err.is_none()
            {
                first_err = Some(err);
            }
        }
        first_err.map_or(Ok(()), Err)
    }
}

/// Pure-Rust no-op [`OsRecordLockPort`] for freestanding `MemoryVfs` and intra-process unit tests.
#[derive(Debug, Clone, Copy, Default)]
pub struct InMemoryRecordLockPort;

impl OsRecordLockPort for InMemoryRecordLockPort {
    /// Always grants the OS-layer lock because intra-process contention is tracked by [`FileLockRegistry`].
    ///
    /// # Arguments
    ///
    /// * `_path` - Virtual or physical path (unused in memory mode).
    /// * `_slot` - Validated record lock slot (unused in memory mode).
    /// * `_kind` - Requested lock kind (unused in memory mode).
    fn try_acquire_record_lock(
        &self,
        _path: &Path,
        _slot: RecordLockSlotOffset,
        _kind: RecordLockKind,
    ) -> Result<RecordLockAttempt> {
        Ok(RecordLockAttempt::Granted)
    }

    /// No-op OS unlock for in-memory record locking.
    ///
    /// # Arguments
    ///
    /// * `_path` - Virtual or physical path (unused in memory mode).
    /// * `_slot` - Validated record lock slot (unused in memory mode).
    fn release_record_lock(&self, _path: &Path, _slot: RecordLockSlotOffset) -> Result<()> {
        Ok(())
    }
}

/// Active open-file and record-lock state for a single physical path inside [`FileLockRegistry`].
#[derive(Debug, Default)]
struct PathLockEntry {
    /// Active `(connector_id, lock_mode)` pairs currently holding this path open.
    open_connectors: BTreeMap<FileConnectorId, LockMode>,
    /// Record locks mapped from [`RecordLockSlotOffset`] to owning `FileConnectorId`.
    record_locks: BTreeMap<RecordLockSlotOffset, FileConnectorId>,
}

/// Thread-safe (`Send + Sync`) multi-connector file-sharing (`"61"`) and record-locking (`"51"`) coordinator.
#[derive(Debug, Clone)]
pub struct FileLockRegistry {
    /// Process-shared lock table keyed by resolved physical [`PathBuf`].
    entries: Arc<Mutex<BTreeMap<PathBuf, PathLockEntry>>>,
    /// Cross-process OS byte-range record-lock adapter (`InMemoryRecordLockPort` by default).
    os_port: Arc<dyn OsRecordLockPort>,
}

impl Default for FileLockRegistry {
    /// Creates an empty [`FileLockRegistry`] backed by [`InMemoryRecordLockPort`].
    fn default() -> Self {
        Self::with_os_port(Arc::new(InMemoryRecordLockPort))
    }
}

impl FileLockRegistry {
    /// Creates a new empty [`FileLockRegistry`] backed by [`InMemoryRecordLockPort`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a new [`FileLockRegistry`] delegating cross-process byte-range record locks to `os_port`.
    ///
    /// # Arguments
    ///
    /// * `os_port` - Concrete [`OsRecordLockPort`] (`OsByteRangeLockAdapter`, `InMemoryRecordLockPort`, or mock).
    #[must_use]
    pub fn with_os_port(os_port: Arc<dyn OsRecordLockPort>) -> Self {
        Self {
            entries: Arc::new(Mutex::new(BTreeMap::new())),
            os_port,
        }
    }

    /// Returns `true` when at least one connector in this process currently holds `path` open.
    ///
    /// # Arguments
    ///
    /// * `path` - Physical file path to query.
    #[must_use]
    pub fn has_open_connectors(&self, path: &Path) -> bool {
        let map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.get(path).is_some_and(|e| !e.open_connectors.is_empty())
    }

    /// Acquires file-open registration for `(path, connector, mode)` or denies with `"61"`.
    ///
    /// # Arguments
    ///
    /// * `path` - Physical file path being opened.
    /// * `connector` - Unique [`FileConnectorId`] opening the file.
    /// * `mode` - Connector [`LockMode`] (`Automatic`, `Manual`, or `Exclusive`).
    #[must_use]
    pub fn register_open(
        &self,
        path: &Path,
        connector: FileConnectorId,
        mode: LockMode,
    ) -> LockOutcome {
        let has_conflict = {
            let mut map = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = map.entry(PathBuf::from(path)).or_default();
            let conflict = entry
                .open_connectors
                .iter()
                .any(|(&other_id, &other_mode)| {
                    other_id != connector
                        && (mode == LockMode::Exclusive || other_mode == LockMode::Exclusive)
                });
            if !conflict {
                let _ignored = entry.open_connectors.insert(connector, mode);
            }
            drop(map);
            conflict
        };
        if has_conflict {
            LockOutcome::Denied(FileStatusKind::FileSharingConflict61)
        } else {
            LockOutcome::Granted
        }
    }

    /// Releases all record locks AND the file-open registration held by `connector` on `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - Physical file path being closed.
    /// * `connector` - Closing [`FileConnectorId`].
    pub fn unregister_close(&self, path: &Path, connector: FileConnectorId) {
        let released_slots = {
            let mut map = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut slots = Vec::new();
            let should_remove = if let Some(entry) = map.get_mut(path) {
                entry.open_connectors.remove(&connector);
                entry.record_locks.retain(|&slot, &mut owner| {
                    if owner == connector {
                        slots.push(slot);
                        false
                    } else {
                        true
                    }
                });
                entry.open_connectors.is_empty() && entry.record_locks.is_empty()
            } else {
                false
            };
            if should_remove {
                map.remove(path);
            }
            slots
        };
        if !released_slots.is_empty() {
            let _ignored = self
                .os_port
                .release_all_for_connector(path, &released_slots);
        }
    }

    /// Checks whether `slot` on `path` is locked by another intra-process connector or OS process (`"51"`).
    ///
    /// # Arguments
    ///
    /// * `path` - Physical file path.
    /// * `connector` - Requesting [`FileConnectorId`].
    /// * `slot` - Validated [`RecordLockSlotOffset`].
    #[must_use]
    pub fn check_slot_not_locked_by_other(
        &self,
        path: &Path,
        connector: FileConnectorId,
        slot: RecordLockSlotOffset,
    ) -> LockOutcome {
        {
            let map = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = map.get(path)
                && let Some(&owner) = entry.record_locks.get(&slot)
            {
                return if owner == connector {
                    LockOutcome::Granted
                } else {
                    LockOutcome::Denied(FileStatusKind::RecordLocked51)
                };
            }
        }
        match self
            .os_port
            .try_acquire_record_lock(path, slot, RecordLockKind::Shared)
        {
            Ok(RecordLockAttempt::Granted) => {
                let _ignored = self.os_port.release_record_lock(path, slot);
                LockOutcome::Granted
            }
            Ok(RecordLockAttempt::Contended51) => {
                LockOutcome::Denied(FileStatusKind::RecordLocked51)
            }
            Err(_) => LockOutcome::Denied(FileStatusKind::PermanentError30),
        }
    }

    /// Checks whether 1-based relative `record_key` on `path` is locked by another connector or OS process (`"51"`).
    ///
    /// # Arguments
    ///
    /// * `path` - Physical file path.
    /// * `connector` - Requesting [`FileConnectorId`].
    /// * `record_key` - One-based slot or record key.
    #[must_use]
    pub fn check_not_locked_by_other(
        &self,
        path: &Path,
        connector: FileConnectorId,
        record_key: u64,
    ) -> LockOutcome {
        self.check_slot_not_locked_by_other(
            path,
            connector,
            RecordLockSlotOffset::from_relative_slot(record_key),
        )
    }

    /// Attempts to acquire an exclusive lock on `slot` for `connector`, propagating [`CoblangError::OsRecordLock`].
    ///
    /// # Arguments
    ///
    /// * `path` - Physical file path.
    /// * `connector` - Requesting [`FileConnectorId`].
    /// * `slot` - Validated [`RecordLockSlotOffset`].
    /// * `kind` - Requested [`RecordLockKind`].
    ///
    /// # Errors
    ///
    /// Propagates any [`CoblangError::OsRecordLock`] returned by [`OsRecordLockPort`].
    pub fn try_acquire_record_lock_slot(
        &self,
        path: &Path,
        connector: FileConnectorId,
        slot: RecordLockSlotOffset,
        kind: RecordLockKind,
    ) -> Result<LockOutcome> {
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = map.get(path)
            && let Some(&owner) = entry.record_locks.get(&slot)
        {
            return Ok(if owner == connector {
                LockOutcome::Granted
            } else {
                LockOutcome::Denied(FileStatusKind::RecordLocked51)
            });
        }
        match self.os_port.try_acquire_record_lock(path, slot, kind)? {
            RecordLockAttempt::Granted => {
                {
                    let entry = map.entry(PathBuf::from(path)).or_default();
                    let _ignored = entry.record_locks.insert(slot, connector);
                }
                drop(map);
                Ok(LockOutcome::Granted)
            }
            RecordLockAttempt::Contended51 => {
                drop(map);
                Ok(LockOutcome::Denied(FileStatusKind::RecordLocked51))
            }
        }
    }

    /// Acquires an exclusive record lock on `slot` for `connector`, mapping OS errors to `"30"`.
    ///
    /// # Arguments
    ///
    /// * `path` - Physical file path.
    /// * `connector` - Requesting [`FileConnectorId`].
    /// * `slot` - Validated [`RecordLockSlotOffset`].
    #[must_use]
    pub fn acquire_record_lock_slot(
        &self,
        path: &Path,
        connector: FileConnectorId,
        slot: RecordLockSlotOffset,
    ) -> LockOutcome {
        self.try_acquire_record_lock_slot(path, connector, slot, RecordLockKind::Exclusive)
            .unwrap_or(LockOutcome::Denied(FileStatusKind::PermanentError30))
    }

    /// Acquires a record lock on 1-based relative `record_key` for `connector`, denying with `"51"` on contention.
    ///
    /// # Arguments
    ///
    /// * `path` - Physical file path.
    /// * `connector` - Requesting [`FileConnectorId`].
    /// * `record_key` - One-based slot or record key.
    #[must_use]
    pub fn acquire_record_lock(
        &self,
        path: &Path,
        connector: FileConnectorId,
        record_key: u64,
    ) -> LockOutcome {
        self.acquire_record_lock_slot(
            path,
            connector,
            RecordLockSlotOffset::from_relative_slot(record_key),
        )
    }

    /// Releases a single record lock on `slot` if currently owned by `connector`.
    ///
    /// # Arguments
    ///
    /// * `path` - Physical file path.
    /// * `connector` - Owning [`FileConnectorId`].
    /// * `slot` - Validated [`RecordLockSlotOffset`] to unlock.
    pub fn release_single_lock_slot(
        &self,
        path: &Path,
        connector: FileConnectorId,
        slot: RecordLockSlotOffset,
    ) {
        let removed = {
            let mut map = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = map.get_mut(path)
                && entry.record_locks.get(&slot) == Some(&connector)
            {
                entry.record_locks.remove(&slot);
                true
            } else {
                false
            }
        };
        if removed {
            let _ignored = self.os_port.release_record_lock(path, slot);
        }
    }

    /// Releases a single record lock on 1-based relative `record_key` if currently owned by `connector`.
    ///
    /// # Arguments
    ///
    /// * `path` - Physical file path.
    /// * `connector` - Owning [`FileConnectorId`].
    /// * `record_key` - One-based slot or record key to unlock.
    pub fn release_single_lock(&self, path: &Path, connector: FileConnectorId, record_key: u64) {
        self.release_single_lock_slot(
            path,
            connector,
            RecordLockSlotOffset::from_relative_slot(record_key),
        );
    }

    /// Releases all record locks currently held by `connector` on `path` (`UNLOCK file`).
    ///
    /// # Arguments
    ///
    /// * `path` - Physical file path.
    /// * `connector` - Owning [`FileConnectorId`].
    pub fn release_all_record_locks(&self, path: &Path, connector: FileConnectorId) {
        let released_slots = {
            let mut map = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut slots = Vec::new();
            if let Some(entry) = map.get_mut(path) {
                entry.record_locks.retain(|&slot, &mut owner| {
                    if owner == connector {
                        slots.push(slot);
                        false
                    } else {
                        true
                    }
                });
            }
            drop(map);
            slots
        };
        if !released_slots.is_empty() {
            let _ignored = self
                .os_port
                .release_all_for_connector(path, &released_slots);
        }
    }

    /// Returns the count of record locks currently held by `connector` on `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - Physical file path.
    /// * `connector` - Queried [`FileConnectorId`].
    #[must_use]
    pub fn held_lock_count(&self, path: &Path, connector: FileConnectorId) -> usize {
        let map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.get(path).map_or(0, |entry| {
            entry
                .record_locks
                .values()
                .filter(|&&owner| owner == connector)
                .count()
        })
    }
}

/// Reads repeatedly from `stream` until `buf` is filled or physical EOF (`0` bytes) is reached.
///
/// # Arguments
///
/// * `stream` - Source [`RandomAccessStream`].
/// * `buf` - Destination slice to fill.
///
/// # Errors
///
/// Propagates any [`CoblangError::Io`] from [`RandomAccessStream::read_bytes`].
pub(crate) fn read_up_to_full(
    stream: &mut dyn RandomAccessStream,
    buf: &mut [u8],
) -> Result<usize> {
    let mut total = 0_usize;
    while total < buf.len() {
        let tail = buf.get_mut(total..).unwrap_or(&mut []);
        let n = stream.read_bytes(tail)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n);
    }
    Ok(total)
}

/// Contiguous user-space write batching buffer for `OUTPUT` and `EXTEND` sequential file streams.
#[derive(Debug)]
pub struct SlabWriteBuffer {
    /// Pre-allocated contiguous write slab sized via [`IoSlabCapacity`].
    slab: Box<[u8]>,
    /// Count of buffered pending bytes in `slab[0..filled]`.
    filled: usize,
}

impl SlabWriteBuffer {
    /// Allocates an empty [`SlabWriteBuffer`] of `capacity` bytes.
    ///
    /// # Arguments
    ///
    /// * `capacity` - Validated [`IoSlabCapacity`] (`64..=1_048_576` bytes).
    #[must_use]
    pub fn new(capacity: IoSlabCapacity) -> Self {
        Self {
            slab: vec![0_u8; capacity.get()].into_boxed_slice(),
            filled: 0,
        }
    }

    /// Returns the number of unflushed bytes currently staged in this slab.
    #[must_use]
    pub const fn pending_len(&self) -> usize {
        self.filled
    }

    /// Returns the total byte capacity of this slab.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.slab.len()
    }

    /// Writes any buffered bytes in `slab[0..filled]` to `stream` and resets `filled` to `0`.
    ///
    /// # Arguments
    ///
    /// * `stream` - Destination [`RandomAccessStream`].
    ///
    /// # Errors
    ///
    /// Propagates any [`CoblangError::Io`] from [`RandomAccessStream::write_bytes`].
    pub fn flush_to(&mut self, stream: &mut dyn RandomAccessStream) -> Result<()> {
        if self.filled == 0 {
            return Ok(());
        }
        let n = self.filled;
        self.filled = 0;
        let pending = self.slab.get(..n).unwrap_or(&[]);
        stream.write_bytes(pending)
    }

    /// Appends `first` followed by `second` into the write slab, flushing to `stream` first if needed.
    ///
    /// Records whose combined length exceeds `self.capacity()` bypass the slab after flushing
    /// any previously staged bytes so each oversized record issues a single `write_bytes` call.
    ///
    /// # Arguments
    ///
    /// * `stream` - Destination [`RandomAccessStream`].
    /// * `first` - Leading payload byte slice.
    /// * `second` - Trailing framing/delimiter byte slice (`""` when already framed).
    ///
    /// # Errors
    ///
    /// Propagates any [`CoblangError::Io`] from [`Self::flush_to`] or [`RandomAccessStream::write_bytes`].
    pub fn write_two_slices(
        &mut self,
        stream: &mut dyn RandomAccessStream,
        first: &[u8],
        second: &[u8],
    ) -> Result<()> {
        let total = first.len().saturating_add(second.len());
        if total > self.slab.len().saturating_sub(self.filled) && self.filled > 0 {
            self.flush_to(stream)?;
        }
        if total <= self.slab.len() {
            let mid = self.filled + first.len();
            let _ignored = self
                .slab
                .get_mut(self.filled..mid)
                .map(|dst_a| dst_a.copy_from_slice(first));
            let _ignored = self
                .slab
                .get_mut(mid..mid + second.len())
                .map(|dst_b| dst_b.copy_from_slice(second));
            self.filled = mid + second.len();
            Ok(())
        } else {
            let mut combined = Vec::with_capacity(total);
            combined.extend_from_slice(first);
            combined.extend_from_slice(second);
            stream.write_bytes(&combined)
        }
    }
}

/// Evaluates whether user-space [`SlabWriteBuffer`] batching should be enabled for an open stream.
///
/// # Arguments
///
/// * `mode` - Opened [`OpenMode`].
/// * `medium` - Physical [`ReelMediumKind`].
/// * `lock_mode` - Connector [`LockMode`].
/// * `policy` - Configured [`WriteSlabPolicy`].
/// * `backend_pref` - Default [`BackendWriteBuffering`] of the active [`StorageBackend`].
#[must_use]
pub(crate) const fn should_enable_write_slab(
    mode: OpenMode,
    medium: ReelMediumKind,
    lock_mode: LockMode,
    policy: WriteSlabPolicy,
    backend_pref: BackendWriteBuffering,
) -> bool {
    if !matches!(mode, OpenMode::Output | OpenMode::Extend) {
        return false;
    }
    if !matches!(medium, ReelMediumKind::NonReelDisk) || matches!(lock_mode, LockMode::Manual) {
        return false;
    }
    match policy {
        WriteSlabPolicy::BackendDefault => {
            matches!(backend_pref, BackendWriteBuffering::SlabBuffered)
        }
        WriteSlabPolicy::ForceSlabBuffered => true,
        WriteSlabPolicy::Unbuffered => false,
    }
}
