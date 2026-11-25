//! Pure-Rust virtual-memory heap file engine (`CBL_OPEN_VFILE`, `CBL_WRITE_VFILE`,
//! `CBL_READ_VFILE`, `CBL_CLOSE_VFILE`, `CBL_GC_WRITE_VFILE64`, `CBL_GC_READ_VFILE64`).

/// Maximum simultaneously allocatable virtual file heaps (`1..=512`).
pub const MAX_VFILE_HEAPS: usize = 512;

/// Hard per-heap capacity ceiling (`256 MiB`) preventing runaway allocations on bogus offsets.
pub const MAX_VFILE_BYTES: u64 = 256 * 1024 * 1024;

/// `RETURN-CODE` on successful `CBL_*_VFILE*` completion (`0`).
pub const VFILE_OK: i32 = 0;

/// `RETURN-CODE` when all [`MAX_VFILE_HEAPS`] slots are already open (`41`).
pub const VFILE_MAX_HEAPS_EXCEEDED: i32 = 41;

/// `RETURN-CODE` when `CBL_READ_VFILE` / `CBL_GC_READ_VFILE64` reads past written data (`44`).
pub const VFILE_OUT_OF_DATA_RANGE: i32 = 44;

/// `RETURN-CODE` when `heap_id` is outside `1..=512`, unopened on I/O, or exceeds capacity (`45`).
pub const VFILE_HEAP_OUT_OF_BOUNDS: i32 = 45;

/// Outcome of [`VirtualFileRegistry::open_vfile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VfileOpenResult {
    /// Assigned 1-based heap identifier (`1..=512`, or `0` on failure).
    pub heap_id: u16,
    /// Two-byte ASCII status stored into caller's `HEAP-STATUS` (`*b"00"` or `*b"41"`).
    pub status_bytes: [u8; 2],
    /// Signed 32-bit `RETURN-CODE` (`0` or `41`).
    pub return_code: i32,
}

/// Pure-Rust table of up to [`MAX_VFILE_HEAPS`] virtual-memory byte-addressable files.
#[derive(Debug, Clone)]
pub struct VirtualFileRegistry {
    /// Fixed 512-slot table indexed by `(heap_id - 1)`.
    slots: Vec<Option<Vec<u8>>>,
}

impl Default for VirtualFileRegistry {
    /// Constructs an empty [`VirtualFileRegistry`] with [`MAX_VFILE_HEAPS`] closed slots.
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualFileRegistry {
    /// Constructs an empty [`VirtualFileRegistry`] with [`MAX_VFILE_HEAPS`] closed slots.
    #[must_use]
    pub fn new() -> Self {
        Self {
            slots: vec![None; MAX_VFILE_HEAPS],
        }
    }

    /// Resets and releases all open virtual file buffers (`cob_tidy` / test reset).
    pub fn clear_all(&mut self) {
        self.slots.fill(None);
    }

    /// Allocates the lowest available 1-based virtual file slot (`CBL_OPEN_VFILE`).
    #[must_use]
    pub fn open_vfile(&mut self) -> VfileOpenResult {
        for (idx, slot) in self.slots.iter_mut().enumerate() {
            if slot.is_none() {
                *slot = Some(Vec::new());
                let id_u16 = u16::try_from(idx.saturating_add(1)).unwrap_or(0);
                return VfileOpenResult {
                    heap_id: id_u16,
                    status_bytes: *b"00",
                    return_code: VFILE_OK,
                };
            }
        }
        VfileOpenResult {
            heap_id: 0,
            status_bytes: *b"41",
            return_code: VFILE_MAX_HEAPS_EXCEEDED,
        }
    }

    /// Writes `data` at byte offset `rel_addr` inside `heap_id` (`CBL_WRITE_VFILE` / `CBL_GC_WRITE_VFILE64`).
    ///
    /// # Arguments
    ///
    /// * `heap_id` - 1-based heap identifier (`1..=512`).
    /// * `rel_addr` - 0-based byte offset within the virtual file.
    /// * `data` - Source payload bytes to store.
    pub fn write_vfile(&mut self, heap_id: u32, rel_addr: u64, data: &[u8]) -> i32 {
        let Some(slot_idx) = valid_slot_index(heap_id) else {
            return VFILE_HEAP_OUT_OF_BOUNDS;
        };
        let Some(Some(buf)) = self.slots.get_mut(slot_idx) else {
            return VFILE_HEAP_OUT_OF_BOUNDS;
        };
        let data_u64 = u64::try_from(data.len()).unwrap_or(u64::MAX);
        let Some(end_u64) = rel_addr.checked_add(data_u64) else {
            return VFILE_HEAP_OUT_OF_BOUNDS;
        };
        if end_u64 > MAX_VFILE_BYTES {
            return VFILE_HEAP_OUT_OF_BOUNDS;
        }
        let Some(start) = usize::try_from(rel_addr).ok() else {
            return VFILE_HEAP_OUT_OF_BOUNDS;
        };
        let Some(end) = usize::try_from(end_u64).ok() else {
            return VFILE_HEAP_OUT_OF_BOUNDS;
        };
        if end > buf.len() {
            buf.resize(end, 0);
        }
        if let Some(dest) = buf.get_mut(start..end) {
            dest.copy_from_slice(data);
        }
        VFILE_OK
    }

    /// Reads `out.len()` bytes at offset `rel_addr` from `heap_id` (`CBL_READ_VFILE` / `CBL_GC_READ_VFILE64`).
    ///
    /// # Arguments
    ///
    /// * `heap_id` - 1-based heap identifier (`1..=512`).
    /// * `rel_addr` - 0-based byte offset within the virtual file.
    /// * `out` - Destination buffer to populate.
    pub fn read_vfile(&self, heap_id: u32, rel_addr: u64, out: &mut [u8]) -> i32 {
        let Some(slot_idx) = valid_slot_index(heap_id) else {
            return VFILE_HEAP_OUT_OF_BOUNDS;
        };
        let Some(Some(buf)) = self.slots.get(slot_idx) else {
            return VFILE_HEAP_OUT_OF_BOUNDS;
        };
        let len_u64 = u64::try_from(out.len()).unwrap_or(u64::MAX);
        let Some(end_u64) = rel_addr.checked_add(len_u64) else {
            return VFILE_OUT_OF_DATA_RANGE;
        };
        let Some(start) = usize::try_from(rel_addr).ok() else {
            return VFILE_OUT_OF_DATA_RANGE;
        };
        let Some(end) = usize::try_from(end_u64).ok() else {
            return VFILE_OUT_OF_DATA_RANGE;
        };
        let Some(src) = buf.get(start..end) else {
            return VFILE_OUT_OF_DATA_RANGE;
        };
        out.copy_from_slice(src);
        VFILE_OK
    }

    /// Closes slot `heap_id` (`1..=512`), returning `0` even if already closed and `45` if out of bounds.
    ///
    /// # Arguments
    ///
    /// * `heap_id` - 1-based heap identifier.
    pub fn close_vfile(&mut self, heap_id: u32) -> i32 {
        let Some(slot_idx) = valid_slot_index(heap_id) else {
            return VFILE_HEAP_OUT_OF_BOUNDS;
        };
        if let Some(slot) = self.slots.get_mut(slot_idx) {
            *slot = None;
        }
        VFILE_OK
    }
}

/// Converts a 1-based `heap_id` (`1..=512`) into a 0-based slot index.
///
/// # Arguments
///
/// * `heap_id` - 1-based heap identifier.
#[must_use]
fn valid_slot_index(heap_id: u32) -> Option<usize> {
    if heap_id == 0 || heap_id > u32::try_from(MAX_VFILE_HEAPS).unwrap_or(512) {
        None
    } else {
        usize::try_from(heap_id - 1).ok()
    }
}
