//! Thread-safe 4096-byte paged in-memory virtual file system (`VirtualFsBackend` & `MemoryVfs`)
//! for freestanding browser/edge WebAssembly (`wasm32-unknown-unknown`) and WASI `/tmp` fallback.

use std::collections::BTreeMap;
use std::io::{self, ErrorKind, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use coblang_common::{CoblangError, Result};

use crate::storage::{
    BackendWriteBuffering, FilePresence, RandomAccessStream, StorageBackend, StorageOpenRequest,
};

/// Fixed 4096-byte page size used by [`MemoryVfs`] (matching `COBLISAM` B+Tree pages).
pub const VFS_PAGE_BYTES: usize = 4096;

/// Strongly-typed virtual filesystem backend contract supporting host dataset staging,
/// random-access paged I/O, append, truncation, deletion, rename, and directory listing.
pub trait VirtualFsBackend: Send + Sync + std::fmt::Debug {
    /// Mounts or replaces `path` with an exact copy of `bytes`.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    /// * `bytes` - Raw file payload bytes.
    fn mount_file(&self, path: &Path, bytes: &[u8]);

    /// Reads the complete byte contents of `path`, or `None` if `path` does not exist.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn read_file(&self, path: &Path) -> Option<Vec<u8>>;

    /// Returns `true` when `path` exists in the virtual file store.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn file_exists(&self, path: &Path) -> bool;

    /// Returns the logical byte length of `path`, or `None` when absent.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn file_len(&self, path: &Path) -> Option<u64>;

    /// Reads up to `dst.len()` bytes starting at `offset` from `path`, returning bytes read (`0` at/past EOF).
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    /// * `offset` - Zero-based starting byte offset.
    /// * `dst` - Destination byte slice.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] (`ErrorKind::NotFound`) if `path` does not exist.
    fn read_at(&self, path: &Path, offset: u64, dst: &mut [u8]) -> Result<usize>;

    /// Writes `src` starting at `offset` into `path` (creating `path` and zero-extending sparse gaps as needed).
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    /// * `offset` - Zero-based starting byte offset.
    /// * `src` - Source byte slice.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if `offset + src.len()` overflows addressable storage.
    fn write_at(&self, path: &Path, offset: u64, src: &[u8]) -> Result<()>;

    /// Appends `src` to the end of `path` (creating `path` if absent) and returns the new byte length.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    /// * `src` - Bytes to append.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if the resulting file length overflows addressable storage.
    fn append_bytes(&self, path: &Path, src: &[u8]) -> Result<u64>;

    /// Sets the logical length of `path` to `new_len` (creating `path` if `new_len == 0` and absent,
    /// zero-extending when growing, or releasing trailing pages when shrinking).
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    /// * `new_len` - Desired byte length.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if `new_len` exceeds `usize::MAX`.
    fn truncate_file(&self, path: &Path, new_len: u64) -> Result<()>;

    /// Deletes `path` from the virtual store.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path to remove.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] (`ErrorKind::NotFound`) if `path` does not exist.
    fn unlink_file(&self, path: &Path) -> Result<()>;

    /// Atomically renames `from` to `to`, overwriting `to` if already present.
    ///
    /// # Arguments
    ///
    /// * `from` - Existing source virtual path.
    /// * `to` - Destination virtual path.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] (`ErrorKind::NotFound`) if `from` does not exist.
    fn rename_file(&self, from: &Path, to: &Path) -> Result<()>;

    /// Lists all virtual file paths residing under prefix directory `dir` in deterministic lexical order.
    ///
    /// # Arguments
    ///
    /// * `dir` - Virtual directory prefix (`""` or `"."` lists all relative paths).
    fn list_dir(&self, dir: &Path) -> Vec<PathBuf>;

    /// Clears all mounted and runtime-created virtual files.
    fn reset_all(&self);
}

/// Host-directory filesystem delegate installed on [`MemoryVfs`] when a freestanding WebAssembly
/// guest (`wasm32-unknown-unknown` / `wasm64-unknown-unknown`) runs with preopened host directories.
pub trait HostFsDelegate: VirtualFsBackend {
    /// Opens a random-access stream on the delegated host filesystem matching `request`.
    ///
    /// # Arguments
    ///
    /// * `path` - Target file path.
    /// * `request` - Low-level open disposition.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if opening the delegated stream fails.
    fn open_host_stream(
        &self,
        path: &Path,
        request: StorageOpenRequest,
    ) -> Result<Box<dyn RandomAccessStream>>;
}

/// Normalizes a virtual path by stripping redundant `.` components and resolving `..` lexically.
///
/// # Arguments
///
/// * `path` - Input virtual path.
#[must_use]
pub fn normalize_vfs_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                let _ignored = out.pop();
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                out.push(comp.as_os_str());
            }
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Paged 4096-byte file buffer stored inside [`MemoryVfs`].
#[derive(Debug, Clone)]
struct PagedVfsFile {
    /// Ordered 4096-byte physical page frames.
    pages: Vec<[u8; VFS_PAGE_BYTES]>,
    /// Logical byte length (`<= pages.len() * VFS_PAGE_BYTES`).
    logical_len: u64,
    /// Per-file byte ceiling (`MAX_VFS_FILE_BYTES` by default).
    max_file_bytes: u64,
}

impl PagedVfsFile {
    /// Constructs an empty [`PagedVfsFile`] with an explicit byte ceiling.
    ///
    /// # Arguments
    ///
    /// * `max_file_bytes` - Maximum logical byte length permitted for this file.
    #[must_use]
    const fn with_max_file_bytes(max_file_bytes: u64) -> Self {
        Self {
            pages: Vec::new(),
            logical_len: 0,
            max_file_bytes,
        }
    }

    /// Resets the file to zero length and releases all allocated pages infallibly.
    fn clear(&mut self) {
        self.pages.clear();
        self.logical_len = 0;
    }

    /// Replaces the entire file contents with `bytes`.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Source payload bytes.
    fn set_bytes(&mut self, bytes: &[u8]) {
        self.pages.clear();
        let page_count = bytes.len().div_ceil(VFS_PAGE_BYTES);
        self.pages.reserve(page_count);
        for chunk in bytes.chunks(VFS_PAGE_BYTES) {
            let mut page = [0_u8; VFS_PAGE_BYTES];
            for (dst, &src) in page.iter_mut().zip(chunk.iter()) {
                *dst = src;
            }
            self.pages.push(page);
        }
        self.logical_len = bytes.len() as u64;
    }

    /// Materializes a contiguous `Vec<u8>` snapshot of `[0 .. logical_len)`.
    fn to_vec(&self) -> Vec<u8> {
        let total = usize::try_from(self.logical_len).unwrap_or(0);
        let mut out = Vec::with_capacity(total);
        let mut remaining = total;
        for page in &self.pages {
            let take = remaining.min(VFS_PAGE_BYTES);
            out.extend_from_slice(page.get(..take).unwrap_or(&[]));
            remaining = remaining.saturating_sub(take);
        }
        out
    }

    /// Reads up to `dst.len()` bytes starting at `offset`.
    ///
    /// # Arguments
    ///
    /// * `offset` - Zero-based byte offset.
    /// * `dst` - Destination buffer.
    fn read_at(&self, offset: u64, dst: &mut [u8]) -> usize {
        if offset >= self.logical_len || dst.is_empty() {
            return 0;
        }
        let avail = usize::try_from(self.logical_len - offset).unwrap_or(usize::MAX);
        let to_read = dst.len().min(avail);
        let mut cur = usize::try_from(offset).unwrap_or(0);
        let mut copied = 0_usize;
        while copied < to_read {
            let page_idx = cur / VFS_PAGE_BYTES;
            let page_off = cur % VFS_PAGE_BYTES;
            let chunk_len = (to_read - copied).min(VFS_PAGE_BYTES - page_off);
            let _ignored = self
                .pages
                .get(page_idx)
                .and_then(|p| p.get(page_off..page_off + chunk_len))
                .zip(dst.get_mut(copied..copied + chunk_len))
                .map(|(src_s, dst_s)| dst_s.copy_from_slice(src_s));
            cur += chunk_len;
            copied += chunk_len;
        }
        copied
    }

    /// Ensures `self.pages` has enough 4096-byte frames to cover `target_len` bytes.
    ///
    /// # Arguments
    ///
    /// * `target_len` - Required byte capacity.
    fn ensure_capacity_for(&mut self, target_len: usize) {
        let needed_pages = target_len.div_ceil(VFS_PAGE_BYTES);
        if self.pages.len() < needed_pages {
            self.pages.resize(needed_pages, [0_u8; VFS_PAGE_BYTES]);
        }
    }

    /// Writes `src` starting at `offset`, extending `logical_len` as needed.
    ///
    /// # Arguments
    ///
    /// * `offset` - Zero-based byte offset.
    /// * `src` - Source bytes.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
    fn write_at(&mut self, offset: u64, src: &[u8]) -> Result<()> {
        let (start, end) = validate_vfs_span(offset, src.len(), self.max_file_bytes)?;
        self.ensure_capacity_for(end);
        let mut cur = start;
        let mut written = 0_usize;
        while written < src.len() {
            let page_idx = cur / VFS_PAGE_BYTES;
            let page_off = cur % VFS_PAGE_BYTES;
            let chunk_len = (src.len() - written).min(VFS_PAGE_BYTES - page_off);
            let _ignored = self
                .pages
                .get_mut(page_idx)
                .and_then(|p| p.get_mut(page_off..page_off + chunk_len))
                .zip(src.get(written..written + chunk_len))
                .map(|(dst_s, src_s)| dst_s.copy_from_slice(src_s));
            cur += chunk_len;
            written += chunk_len;
        }
        let end_u64 = end as u64;
        if end_u64 > self.logical_len {
            self.logical_len = end_u64;
        }
        Ok(())
    }

    /// Truncates or zero-extends the file to `new_len` bytes.
    ///
    /// # Arguments
    ///
    /// * `new_len` - Target logical byte length.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `validate_vfs_span` or a downstream fallible operation fails.
    fn truncate(&mut self, new_len: u64) -> Result<()> {
        let (target, _) = validate_vfs_span(new_len, 0, self.max_file_bytes)?;
        let keep_pages = target.div_ceil(VFS_PAGE_BYTES);
        if target < usize::try_from(self.logical_len).unwrap_or(usize::MAX) {
            self.pages.truncate(keep_pages);
            let tail_off = target % VFS_PAGE_BYTES;
            if tail_off != 0 {
                let _ignored = self
                    .pages
                    .last_mut()
                    .and_then(|p| p.get_mut(tail_off..))
                    .map(|tail| tail.fill(0));
            }
        } else {
            self.ensure_capacity_for(target);
        }
        self.logical_len = new_len;
        Ok(())
    }
}

/// Maximum byte size of a single virtual file in [`MemoryVfs`] (`2 GiB - 1`, portable across 32-bit WASM and 64-bit hosts).
const MAX_VFS_FILE_BYTES: u64 = 0x7FFF_FFFF;

/// Validates that `[offset .. offset + add_len]` does not overflow `u64` or exceed `max_file_bytes`.
///
/// # Arguments
///
/// * `offset` - Starting byte offset.
/// * `add_len` - Byte count added to `offset`.
/// * `max_file_bytes` - Per-file byte ceiling.
///
/// # Errors
///
/// Returns [`CoblangError::Io`] (`ErrorKind::FileTooLarge`) if the span exceeds `max_file_bytes`.
fn validate_vfs_span(offset: u64, add_len: usize, max_file_bytes: u64) -> Result<(usize, usize)> {
    let end_u64 = offset
        .checked_add(add_len as u64)
        .filter(|&end| end <= max_file_bytes)
        .ok_or_else(|| {
            CoblangError::Io(io::Error::new(
                ErrorKind::FileTooLarge,
                "virtual file offset/length exceeds 2 GiB ceiling",
            ))
        })?;
    let start = usize::try_from(offset).unwrap_or(0);
    let end = usize::try_from(end_u64).unwrap_or(0);
    Ok((start, end))
}

/// Thread-safe 4096-byte paged in-memory virtual file system shared across cloned handles.
#[derive(Debug, Clone)]
pub struct MemoryVfs {
    /// Synchronized map of normalized virtual file paths to paged buffers.
    files: Arc<Mutex<ArcMap>>,
    /// Optional host-directory delegate shared across all cloned [`MemoryVfs`] handles.
    host_delegate: Arc<Mutex<Option<Arc<dyn HostFsDelegate>>>>,
    /// Per-file byte ceiling applied to newly created in-memory entries.
    max_file_bytes: u64,
}

impl Default for MemoryVfs {
    /// Creates an empty [`MemoryVfs`] bounded by `MAX_VFS_FILE_BYTES`.
    fn default() -> Self {
        Self::with_max_file_bytes(MAX_VFS_FILE_BYTES)
    }
}

impl PartialEq for MemoryVfs {
    /// Compares two [`MemoryVfs`] handles by shared backing store identity.
    ///
    /// # Arguments
    ///
    /// * `other` - Right-hand [`MemoryVfs`] handle to compare against `self`.
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.files, &other.files)
    }
}

impl Eq for MemoryVfs {}

/// Interior map wrapper inside [`MemoryVfs`].
type ArcMap = BTreeMap<PathBuf, Arc<Mutex<PagedVfsFile>>>;

impl MemoryVfs {
    /// Creates an empty [`MemoryVfs`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an empty [`MemoryVfs`] with a custom per-file byte ceiling.
    ///
    /// # Arguments
    ///
    /// * `max_file_bytes` - Maximum logical byte size permitted per in-memory virtual file.
    #[must_use]
    pub fn with_max_file_bytes(max_file_bytes: u64) -> Self {
        Self {
            files: Arc::new(Mutex::new(BTreeMap::new())),
            host_delegate: Arc::new(Mutex::new(None)),
            max_file_bytes: max_file_bytes.min(MAX_VFS_FILE_BYTES),
        }
    }

    /// Installs or clears an optional [`HostFsDelegate`] shared across all cloned handles of `self`.
    ///
    /// # Arguments
    ///
    /// * `delegate` - `Some(delegate)` to forward VFS and stream operations to a preopened host filesystem, or `None` for pure in-memory paging.
    pub fn install_host_delegate(&self, delegate: Option<Arc<dyn HostFsDelegate>>) {
        let mut guard = self
            .host_delegate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = delegate;
    }

    /// Returns a cloned handle to the installed [`HostFsDelegate`], if active.
    #[must_use]
    pub fn host_delegate(&self) -> Option<Arc<dyn HostFsDelegate>> {
        self.host_delegate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Locks the virtual directory map, recovering cleanly if poisoned.
    ///
    /// # Arguments
    ///
    /// * `f` - Closure executed with mutable access to the locked virtual file map.
    fn with_map<R>(&self, f: impl FnOnce(&mut ArcMap) -> R) -> R {
        let mut guard = self
            .files
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut guard)
    }

    /// Looks up the shared [`PagedVfsFile`] handle for `path`, if present.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn lookup_entry(&self, path: &Path) -> Option<Arc<Mutex<PagedVfsFile>>> {
        let key = normalize_vfs_path(path);
        self.with_map(|map| map.get(&key).cloned())
    }

    /// Rejects creating or opening `path` when any ancestor prefix of `path` is already mounted
    /// as a regular virtual file in pure in-memory [`MemoryVfs`].
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate virtual file path.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] (`ErrorKind::NotADirectory`) if any ancestor exists as a regular file.
    fn ensure_no_regular_file_ancestor(&self, path: &Path) -> Result<()> {
        let key = normalize_vfs_path(path);
        let mut anc = key.parent();
        let has_conflict = self.with_map(|map| {
            while let Some(p) = anc {
                if !p.as_os_str().is_empty() && p != Path::new("/") && map.contains_key(p) {
                    return true;
                }
                anc = p.parent();
            }
            false
        });
        if has_conflict {
            return Err(CoblangError::Io(io::Error::new(
                ErrorKind::NotADirectory,
                format!("ancestor of `{}` is a regular virtual file", path.display()),
            )));
        }
        Ok(())
    }

    /// Looks up or inserts a [`PagedVfsFile`] handle for `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn get_or_create_entry(&self, path: &Path) -> Arc<Mutex<PagedVfsFile>> {
        let key = normalize_vfs_path(path);
        let ceiling = self.max_file_bytes;
        self.with_map(|map| {
            map.entry(key)
                .or_insert_with(|| Arc::new(Mutex::new(PagedVfsFile::with_max_file_bytes(ceiling))))
                .clone()
        })
    }
}

impl VirtualFsBackend for MemoryVfs {
    /// Mounts or overwrites `path` with `bytes`.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    /// * `bytes` - File payload bytes.
    fn mount_file(&self, path: &Path, bytes: &[u8]) {
        if let Some(d) = self.host_delegate() {
            d.mount_file(path, bytes);
            return;
        }
        let entry = self.get_or_create_entry(path);
        let mut guard = entry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.set_bytes(bytes);
    }

    /// Returns a byte snapshot of `path`, or `None` when absent.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn read_file(&self, path: &Path) -> Option<Vec<u8>> {
        if let Some(d) = self.host_delegate() {
            return d.read_file(path);
        }
        let entry = self.lookup_entry(path)?;
        let guard = entry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(guard.to_vec())
    }

    /// Returns `true` if `path` exists in the virtual directory map.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn file_exists(&self, path: &Path) -> bool {
        if let Some(d) = self.host_delegate() {
            return d.file_exists(path);
        }
        let key = normalize_vfs_path(path);
        self.with_map(|map| map.contains_key(&key))
    }

    /// Returns the logical byte length of `path`, or `None` when absent.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn file_len(&self, path: &Path) -> Option<u64> {
        if let Some(d) = self.host_delegate() {
            return d.file_len(path);
        }
        let entry = self.lookup_entry(path)?;
        let guard = entry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(guard.logical_len)
    }

    /// Reads up to `dst.len()` bytes starting at `offset` from `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    /// * `offset` - Zero-based byte offset.
    /// * `dst` - Destination buffer.
    fn read_at(&self, path: &Path, offset: u64, dst: &mut [u8]) -> Result<usize> {
        if let Some(d) = self.host_delegate() {
            return d.read_at(path, offset, dst);
        }
        let entry = self.lookup_entry(path).ok_or_else(|| {
            CoblangError::Io(io::Error::new(
                ErrorKind::NotFound,
                format!("virtual file not found: `{}`", path.display()),
            ))
        })?;
        let guard = entry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(guard.read_at(offset, dst))
    }

    /// Writes `src` starting at `offset` into `path` (creating `path` if absent).
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    /// * `offset` - Zero-based byte offset.
    /// * `src` - Source bytes.
    fn write_at(&self, path: &Path, offset: u64, src: &[u8]) -> Result<()> {
        if let Some(d) = self.host_delegate() {
            return d.write_at(path, offset, src);
        }
        self.ensure_no_regular_file_ancestor(path)?;
        let entry = self.get_or_create_entry(path);
        let mut guard = entry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.write_at(offset, src)
    }

    /// Appends `src` to `path` (creating `path` if absent) and returns the updated file length.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    /// * `src` - Bytes to append.
    fn append_bytes(&self, path: &Path, src: &[u8]) -> Result<u64> {
        if let Some(d) = self.host_delegate() {
            return d.append_bytes(path, src);
        }
        self.ensure_no_regular_file_ancestor(path)?;
        let entry = self.get_or_create_entry(path);
        let mut guard = entry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let end = guard.logical_len;
        guard.write_at(end, src)?;
        Ok(guard.logical_len)
    }

    /// Truncates or zero-extends `path` to `new_len` bytes.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    /// * `new_len` - Desired logical byte length.
    fn truncate_file(&self, path: &Path, new_len: u64) -> Result<()> {
        if let Some(d) = self.host_delegate() {
            return d.truncate_file(path, new_len);
        }
        self.ensure_no_regular_file_ancestor(path)?;
        let entry = self.get_or_create_entry(path);
        let mut guard = entry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.truncate(new_len)
    }

    /// Removes `path` from the virtual store.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn unlink_file(&self, path: &Path) -> Result<()> {
        if let Some(d) = self.host_delegate() {
            return d.unlink_file(path);
        }
        let key = normalize_vfs_path(path);
        let removed = self.with_map(|map| map.remove(&key));
        if removed.is_some() {
            Ok(())
        } else {
            Err(CoblangError::Io(io::Error::new(
                ErrorKind::NotFound,
                format!("virtual file not found: `{}`", path.display()),
            )))
        }
    }

    /// Renames `from` to `to` atomically.
    ///
    /// # Arguments
    ///
    /// * `from` - Source virtual file path.
    /// * `to` - Destination virtual file path.
    fn rename_file(&self, from: &Path, to: &Path) -> Result<()> {
        if let Some(d) = self.host_delegate() {
            return d.rename_file(from, to);
        }
        let from_key = normalize_vfs_path(from);
        let to_key = normalize_vfs_path(to);
        self.with_map(|map| {
            let entry = map.remove(&from_key).ok_or_else(|| {
                CoblangError::Io(io::Error::new(
                    ErrorKind::NotFound,
                    format!("virtual file not found: `{}`", from.display()),
                ))
            })?;
            map.insert(to_key, entry);
            Ok(())
        })
    }

    /// Lists all virtual files under `dir` in sorted order.
    ///
    /// # Arguments
    ///
    /// * `dir` - Directory prefix (`""` or `"."` returns all relative entries).
    fn list_dir(&self, dir: &Path) -> Vec<PathBuf> {
        if let Some(d) = self.host_delegate() {
            return d.list_dir(dir);
        }
        let norm_dir = normalize_vfs_path(dir);
        let match_all_relative = norm_dir == Path::new(".");
        self.with_map(|map| {
            map.keys()
                .filter(|k| {
                    if match_all_relative {
                        !k.is_absolute()
                    } else {
                        k.starts_with(&norm_dir)
                    }
                })
                .cloned()
                .collect()
        })
    }

    /// Removes every entry from this [`MemoryVfs`].
    fn reset_all(&self) {
        if let Some(d) = self.host_delegate() {
            d.reset_all();
            return;
        }
        self.with_map(BTreeMap::clear);
    }
}

/// Write disposition for an open [`MemoryVfsStream`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VfsStreamMode {
    /// Read-only stream (`OPEN INPUT`).
    ReadOnly,
    /// Positioned read/write stream (`OPEN OUTPUT` / `OPEN I-O`).
    PositionedWrite,
    /// Append-at-EOF stream (`OPEN EXTEND`).
    AppendAtEnd,
}

/// Random-access byte stream backed by a shared `PagedVfsFile` inside [`MemoryVfs`].
#[derive(Debug)]
pub struct MemoryVfsStream {
    /// Shared paged file entry.
    file: Arc<Mutex<PagedVfsFile>>,
    /// Current 0-based byte cursor.
    cursor: u64,
    /// Stream write permission and positioning mode.
    mode: VfsStreamMode,
}

impl RandomAccessStream for MemoryVfsStream {
    /// Reads up to `buf.len()` bytes from the current cursor.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination buffer.
    fn read_bytes(&mut self, buf: &mut [u8]) -> Result<usize> {
        let n = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .read_at(self.cursor, buf);
        self.cursor = self.cursor.saturating_add(n as u64);
        Ok(n)
    }

    /// Writes all bytes of `buf` according to `self.mode`.
    ///
    /// # Arguments
    ///
    /// * `buf` - Source byte slice.
    fn write_bytes(&mut self, buf: &[u8]) -> Result<()> {
        match self.mode {
            VfsStreamMode::ReadOnly => Err(CoblangError::Io(io::Error::new(
                ErrorKind::PermissionDenied,
                "virtual stream opened read-only",
            ))),
            VfsStreamMode::AppendAtEnd => {
                let mut guard = self
                    .file
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let end = guard.logical_len;
                guard.write_at(end, buf)?;
                self.cursor = guard.logical_len;
                drop(guard);
                Ok(())
            }
            VfsStreamMode::PositionedWrite => {
                let mut guard = self
                    .file
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.write_at(self.cursor, buf)?;
                drop(guard);
                self.cursor = self.cursor.saturating_add(buf.len() as u64);
                Ok(())
            }
        }
    }

    /// No-op flush for in-memory paged storage.
    fn flush_bytes(&mut self) -> Result<()> {
        Ok(())
    }

    /// Repositions `self.cursor` according to `pos`.
    ///
    /// # Arguments
    ///
    /// * `pos` - Target [`SeekFrom`] specification.
    fn seek_pos(&mut self, pos: SeekFrom) -> Result<u64> {
        let len = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .logical_len;
        let next = match pos {
            SeekFrom::Start(off) => Some(off),
            SeekFrom::End(delta) => len.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.cursor.checked_add_signed(delta),
        }
        .ok_or_else(|| {
            CoblangError::Io(io::Error::new(
                ErrorKind::InvalidInput,
                "negative or overflowing virtual stream seek",
            ))
        })?;
        self.cursor = next;
        Ok(next)
    }
}

impl StorageBackend for MemoryVfs {
    /// Queries whether `path` exists in [`MemoryVfs`].
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn path_exists(&self, path: &Path) -> FilePresence {
        if self.file_exists(path) {
            FilePresence::Present
        } else {
            FilePresence::Absent
        }
    }

    /// Selects 64 KiB slab write batching when backed by a host delegate, or direct per-record writes in memory.
    fn default_write_buffering(&self) -> BackendWriteBuffering {
        if self.host_delegate().is_some() {
            BackendWriteBuffering::SlabBuffered
        } else {
            BackendWriteBuffering::DirectPerRecord
        }
    }

    /// Opens a [`MemoryVfsStream`] (or delegated host stream) for `path` matching `request`.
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
        if let Some(d) = self.host_delegate() {
            return d.open_host_stream(path, request);
        }
        self.ensure_no_regular_file_ancestor(path)?;
        let not_found = || {
            CoblangError::Io(io::Error::new(
                ErrorKind::NotFound,
                format!("virtual file not found: `{}`", path.display()),
            ))
        };
        let (file, cursor, mode) = match request {
            StorageOpenRequest::ReadOnly => {
                let entry = self.lookup_entry(path).ok_or_else(not_found)?;
                (entry, 0, VfsStreamMode::ReadOnly)
            }
            StorageOpenRequest::CreateTruncateWrite
            | StorageOpenRequest::CreateTruncateReadWrite => {
                let entry = self.get_or_create_entry(path);
                entry
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clear();
                (entry, 0, VfsStreamMode::PositionedWrite)
            }
            StorageOpenRequest::ReadWriteExisting => {
                let entry = self.lookup_entry(path).ok_or_else(not_found)?;
                (entry, 0, VfsStreamMode::PositionedWrite)
            }
            StorageOpenRequest::ReadWriteCreate => {
                let entry = self.get_or_create_entry(path);
                (entry, 0, VfsStreamMode::PositionedWrite)
            }
            StorageOpenRequest::AppendExisting => {
                let entry = self.lookup_entry(path).ok_or_else(not_found)?;
                let end = entry
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .logical_len;
                (entry, end, VfsStreamMode::AppendAtEnd)
            }
            StorageOpenRequest::AppendCreate => {
                let entry = self.get_or_create_entry(path);
                let end = entry
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .logical_len;
                (entry, end, VfsStreamMode::AppendAtEnd)
            }
        };
        Ok(Box::new(MemoryVfsStream { file, cursor, mode }))
    }

    /// Removes `path` from [`MemoryVfs`].
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn remove_path(&mut self, path: &Path) -> Result<()> {
        self.unlink_file(path)
    }
}

/// Returns the process-wide singleton [`MemoryVfs`] used by freestanding WebAssembly guests
/// and WASI scratch `/tmp` fallbacks.
#[must_use]
pub fn global_memory_vfs() -> &'static MemoryVfs {
    /// Lazily initialized global in-memory virtual file system.
    static GLOBAL_VFS: OnceLock<MemoryVfs> = OnceLock::new();
    GLOBAL_VFS.get_or_init(MemoryVfs::new)
}
