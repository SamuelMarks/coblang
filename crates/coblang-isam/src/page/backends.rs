//! Cohesive `backends` submodule for `page`.

use super::{
    CollatingId, CollatingSequence, DiskAccessPerm, DiskPageIo, DuplicateKeyPolicy, FORMAT_VERSION,
    FRAME_HEADER_BYTES, FileHeaderState, IsamSchema, KeyIndexId, KeyNumericOrdering,
    KeySegmentSpec, KeySpec, KeySuppression, MAGIC_BYTES, MAX_ALTERNATE_KEYS, MAX_KEY_BYTES,
    MAX_KEY_SEGMENTS, MemoryDisk, MemoryPageIo, OVERFLOW_CHUNK_CAPACITY, PAGE_PAYLOAD_BYTES,
    PAGE_SIZE, PageId, PageIo, PageKind, PayloadReader, RecordBounds, build_framed_page,
    compute_page_crc32,
};
use coblang_common::{CoblangError, Result, WalGeneration};
use std::cell::RefCell;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::rc::Rc;

/// Verifies the 24-byte `COBLISAM` frame (`magic`, `version`, `page_id`, and `CRC32`) and returns its [`PageKind`].
///
/// # Arguments
///
/// * `raw` - Raw 4096-byte page buffer read from storage.
/// * `expected_id` - Expected [`PageId`].
/// * `path` - File path label for corruption diagnostics.
///
/// # Errors
///
/// Returns [`CoblangError::IsamStorage`] if magic, version, kind tag, `page_id`, or CRC32 is invalid.
pub fn verify_any_page_frame(
    raw: &[u8; PAGE_SIZE],
    expected_id: PageId,
    path: &str,
) -> Result<PageKind> {
    if raw.get(..8).unwrap_or(&[]) != MAGIC_BYTES {
        return Err(CoblangError::IsamStorage {
            path: std::path::PathBuf::from(path),
            page_id: expected_id.as_u64(),
            message: String::from("invalid COBLISAM page magic header"),
        });
    }
    let version = u16::from_le_bytes([
        raw.get(8).copied().unwrap_or(0),
        raw.get(9).copied().unwrap_or(0),
    ]);
    if version != FORMAT_VERSION {
        return Err(CoblangError::IsamStorage {
            path: std::path::PathBuf::from(path),
            page_id: expected_id.as_u64(),
            message: format!("unsupported COBLISAM format version {version}"),
        });
    }
    let kind = PageKind::from_tag(raw.get(10).copied().unwrap_or(0), path, expected_id)?;
    let stored_id = u64::from_le_bytes([
        raw.get(16).copied().unwrap_or(0),
        raw.get(17).copied().unwrap_or(0),
        raw.get(18).copied().unwrap_or(0),
        raw.get(19).copied().unwrap_or(0),
        raw.get(20).copied().unwrap_or(0),
        raw.get(21).copied().unwrap_or(0),
        raw.get(22).copied().unwrap_or(0),
        raw.get(23).copied().unwrap_or(0),
    ]);
    if stored_id != expected_id.as_u64() {
        return Err(CoblangError::IsamStorage {
            path: std::path::PathBuf::from(path),
            page_id: expected_id.as_u64(),
            message: format!("page_id mismatch: header stores {stored_id}"),
        });
    }
    let stored_crc = u32::from_le_bytes([
        raw.get(12).copied().unwrap_or(0),
        raw.get(13).copied().unwrap_or(0),
        raw.get(14).copied().unwrap_or(0),
        raw.get(15).copied().unwrap_or(0),
    ]);
    let computed_crc = compute_page_crc32(raw);
    if stored_crc != computed_crc {
        return Err(CoblangError::IsamStorage {
            path: std::path::PathBuf::from(path),
            page_id: expected_id.as_u64(),
            message: format!(
                "CRC32 checksum mismatch: stored 0x{stored_crc:08X}, computed 0x{computed_crc:08X}"
            ),
        });
    }
    Ok(kind)
}

/// Verifies the 24-byte `COBLISAM` frame (`magic`, `version`, `kind`, `page_id`, and `CRC32`).
///
/// # Arguments
///
/// * `raw` - Raw 4096-byte page buffer read from storage.
/// * `expected_kind` - Required [`PageKind`].
/// * `expected_id` - Expected [`PageId`].
/// * `path` - File path label for corruption diagnostics.
///
/// # Errors
///
/// Returns [`CoblangError::IsamStorage`] if magic, version, kind, `page_id`, or CRC32 mismatches.
pub fn verify_page_frame(
    raw: &[u8; PAGE_SIZE],
    expected_kind: PageKind,
    expected_id: PageId,
    path: &str,
) -> Result<()> {
    let kind = verify_any_page_frame(raw, expected_id, path)?;
    if kind != expected_kind {
        return Err(CoblangError::IsamStorage {
            path: std::path::PathBuf::from(path),
            page_id: expected_id.as_u64(),
            message: format!("expected page kind {expected_kind:?}, found {kind:?}"),
        });
    }
    Ok(())
}

impl<'buf, 'path> PayloadReader<'buf, 'path> {
    /// Creates a new [`PayloadReader`] over the payload body of `raw_page`.
    ///
    /// # Arguments
    ///
    /// * `raw_page` - Verified 4096-byte page buffer.
    /// * `path` - File path label for error diagnostics.
    /// * `page_id` - Identifier of `raw_page`.
    #[must_use]
    pub(crate) fn new(raw_page: &'buf [u8; PAGE_SIZE], path: &'path str, page_id: PageId) -> Self {
        Self {
            buf: raw_page.get(FRAME_HEADER_BYTES..).unwrap_or(&[]),
            pos: 0,
            path,
            page_id,
        }
    }

    /// Reads an exact sub-slice of `len` bytes, advancing `self.pos`.
    ///
    /// # Arguments
    ///
    /// * `len` - Number of bytes to consume.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamStorage`] if fewer than `len` bytes remain in `self.buf`.
    pub(crate) fn read_slice(&mut self, len: usize) -> Result<&'buf [u8]> {
        let end = self.pos.saturating_add(len);
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| CoblangError::IsamStorage {
                path: std::path::PathBuf::from(self.path),
                page_id: self.page_id.as_u64(),
                message: format!(
                    "truncated page payload at offset {}: needed {len} bytes",
                    self.pos
                ),
            })?;
        self.pos = end;
        Ok(slice)
    }

    /// Reads a single `u8`.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `read_slice` or a downstream fallible operation fails.
    pub(crate) fn read_u8(&mut self) -> Result<u8> {
        let s = self.read_slice(1)?;
        Ok(s.first().copied().unwrap_or(0))
    }

    /// Reads a little-endian `u16`.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `read_slice` or a downstream fallible operation fails.
    pub(crate) fn read_u16(&mut self) -> Result<u16> {
        let s = self.read_slice(2)?;
        Ok(u16::from_le_bytes([
            s.first().copied().unwrap_or(0),
            s.get(1).copied().unwrap_or(0),
        ]))
    }

    /// Reads a little-endian `u32`.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `read_slice` or a downstream fallible operation fails.
    pub(crate) fn read_u32(&mut self) -> Result<u32> {
        let s = self.read_slice(4)?;
        Ok(u32::from_le_bytes([
            s.first().copied().unwrap_or(0),
            s.get(1).copied().unwrap_or(0),
            s.get(2).copied().unwrap_or(0),
            s.get(3).copied().unwrap_or(0),
        ]))
    }

    /// Reads a little-endian `u64`.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `read_slice` or a downstream fallible operation fails.
    pub(crate) fn read_u64(&mut self) -> Result<u64> {
        let s = self.read_slice(8)?;
        Ok(u64::from_le_bytes([
            s.first().copied().unwrap_or(0),
            s.get(1).copied().unwrap_or(0),
            s.get(2).copied().unwrap_or(0),
            s.get(3).copied().unwrap_or(0),
            s.get(4).copied().unwrap_or(0),
            s.get(5).copied().unwrap_or(0),
            s.get(6).copied().unwrap_or(0),
            s.get(7).copied().unwrap_or(0),
        ]))
    }
}

impl FileHeaderState {
    /// Creates an initial empty [`FileHeaderState`] (`total_pages = 1`, `next_dup_seq = 1`).
    ///
    /// # Arguments
    ///
    /// * `schema` - Validated [`IsamSchema`] for the newly created file.
    #[must_use]
    pub fn new_empty(schema: IsamSchema) -> Self {
        let alt_count = schema.alternate_keys().len();
        Self {
            total_pages: 1,
            free_head: None,
            record_count: 0,
            next_dup_seq: 1,
            primary_root: None,
            alternate_roots: vec![None; alt_count],
            schema,
            tx_generation: WalGeneration::INITIAL,
        }
    }

    /// Serializes `self` into a framed 4096-byte `PageId::HEADER` buffer.
    #[must_use]
    pub fn encode_page(&self) -> [u8; PAGE_SIZE] {
        let mut out = Vec::with_capacity(PAGE_PAYLOAD_BYTES);
        out.extend_from_slice(&self.total_pages.to_le_bytes());
        out.extend_from_slice(&PageId::encode_optional(self.free_head).to_le_bytes());
        out.extend_from_slice(&self.record_count.to_le_bytes());
        out.extend_from_slice(&self.next_dup_seq.to_le_bytes());
        out.extend_from_slice(&PageId::encode_optional(self.primary_root).to_le_bytes());
        out.extend_from_slice(&self.schema.record_bounds().min_bytes().to_le_bytes());
        out.extend_from_slice(&self.schema.record_bounds().max_bytes().to_le_bytes());
        out.extend_from_slice(&self.schema.collating().id().as_u16().to_le_bytes());
        out.extend_from_slice(self.schema.collating().weights());

        encode_key_spec(&mut out, self.schema.primary_key());
        let alt_len = u16::try_from(self.schema.alternate_keys().len()).unwrap_or(0);
        out.extend_from_slice(&alt_len.to_le_bytes());
        for (alt_spec, &root_opt) in self
            .schema
            .alternate_keys()
            .iter()
            .zip(self.alternate_roots.iter())
        {
            out.extend_from_slice(&PageId::encode_optional(root_opt).to_le_bytes());
            encode_key_spec(&mut out, alt_spec);
        }
        encode_key_extra(&mut out, self.schema.primary_key());
        for alt_spec in self.schema.alternate_keys() {
            encode_key_extra(&mut out, alt_spec);
        }
        out.extend_from_slice(&self.tx_generation.get().to_le_bytes());
        build_framed_page(PageKind::FileHeader, PageId::HEADER, &out)
    }

    /// Verifies and decodes a `PageId::HEADER` 4096-byte buffer into [`FileHeaderState`].
    ///
    /// # Arguments
    ///
    /// * `raw_page` - Raw 4096-byte page `0` buffer.
    /// * `path` - File path label for error diagnostics.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamStorage`] if the header frame, CRC32, page counts, or schema
    /// descriptors are corrupted.
    pub fn decode_page(raw_page: &[u8; PAGE_SIZE], path: &str) -> Result<Self> {
        verify_page_frame(raw_page, PageKind::FileHeader, PageId::HEADER, path)?;
        let mut rdr = PayloadReader::new(raw_page, path, PageId::HEADER);
        let total_pages = rdr.read_u64().unwrap_or(0);
        if total_pages == 0 {
            return Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(path),
                page_id: 0,
                message: String::from("corrupted header: total_pages cannot be 0"),
            });
        }
        let free_head = PageId::decode_optional(rdr.read_u64().unwrap_or(0));
        let record_count = rdr.read_u64().unwrap_or(0);
        let next_dup_seq = rdr.read_u64().unwrap_or(0);
        if next_dup_seq == 0 {
            return Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(path),
                page_id: 0,
                message: String::from("corrupted header: next_dup_seq cannot be 0"),
            });
        }
        let primary_root = PageId::decode_optional(rdr.read_u64().unwrap_or(0));
        let min_rec = rdr.read_u32().unwrap_or(0);
        let max_rec = rdr.read_u32().unwrap_or(0);
        let record_bounds =
            RecordBounds::varying(min_rec, max_rec).map_err(|err| CoblangError::IsamStorage {
                path: std::path::PathBuf::from(path),
                page_id: 0,
                message: format!("corrupted header record bounds: {err}"),
            })?;

        let collating_id = CollatingId::new(rdr.read_u16().unwrap_or(0));
        let weight_slice = rdr.read_slice(256).unwrap_or(&[]);
        let mut weights = [0_u8; 256];
        for (dst, &src) in weights.iter_mut().zip(weight_slice.iter()) {
            *dst = src;
        }
        let collating = CollatingSequence::custom(collating_id, weights);

        let mut primary_key = decode_key_spec(&mut rdr, path)?;
        let alt_count = usize::from(rdr.read_u16().unwrap_or(0));
        if alt_count > MAX_ALTERNATE_KEYS {
            return Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(path),
                page_id: 0,
                message: format!("corrupted header alternate key count {alt_count}"),
            });
        }
        let mut alternate_roots = Vec::with_capacity(alt_count);
        let mut alternate_keys = Vec::with_capacity(alt_count);
        for _ in 0..alt_count {
            let root = PageId::decode_optional(rdr.read_u64().unwrap_or(0));
            let spec = decode_key_spec(&mut rdr, path)?;
            alternate_roots.push(root);
            alternate_keys.push(spec);
        }
        primary_key = decode_key_extra(&mut rdr, primary_key, path)?;
        for alt_spec in &mut alternate_keys {
            *alt_spec = decode_key_extra(&mut rdr, alt_spec.clone(), path)?;
        }
        let schema = IsamSchema::try_new(record_bounds, primary_key, alternate_keys, collating)
            .map_err(|err| CoblangError::IsamStorage {
                path: std::path::PathBuf::from(path),
                page_id: 0,
                message: format!("corrupted header schema: {err}"),
            })?;
        let raw_tx_gen = rdr.read_u64()?;
        let tx_generation = WalGeneration::try_new(raw_tx_gen).unwrap_or(WalGeneration::INITIAL);
        Ok(Self {
            total_pages,
            free_head,
            record_count,
            next_dup_seq,
            primary_root,
            alternate_roots,
            schema,
            tx_generation,
        })
    }

    /// Allocates the next monotonic FIFO duplicate sequence number (`>= 1`).
    ///
    /// # Arguments
    ///
    /// * `path` - File path label for overflow diagnostics.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamStorage`] if `next_dup_seq` reaches `u64::MAX`.
    pub fn alloc_dup_seq(&mut self, path: &str) -> Result<u64> {
        let current = self.next_dup_seq;
        self.next_dup_seq = current
            .checked_add(1)
            .ok_or_else(|| CoblangError::IsamStorage {
                path: std::path::PathBuf::from(path),
                page_id: 0,
                message: String::from("duplicate sequence u64 counter overflow"),
            })?;
        Ok(current)
    }

    /// Reads the root [`PageId`] of `key_id`.
    ///
    /// # Arguments
    ///
    /// * `key_id` - Primary or alternate key selector.
    #[must_use]
    pub fn tree_root(&self, key_id: KeyIndexId) -> Option<PageId> {
        key_id.alternate_ordinal().map_or(self.primary_root, |ord| {
            self.alternate_roots.get(ord).copied().flatten()
        })
    }

    /// Updates the root [`PageId`] of `key_id`.
    ///
    /// # Arguments
    ///
    /// * `key_id` - Primary or alternate key selector.
    /// * `new_root` - Updated root page (`None` when the tree becomes empty).
    pub fn set_tree_root(&mut self, key_id: KeyIndexId, new_root: Option<PageId>) {
        match key_id.alternate_ordinal() {
            None => self.primary_root = new_root,
            Some(ord) => {
                if let Some(slot) = self.alternate_roots.get_mut(ord) {
                    *slot = new_root;
                }
            }
        }
    }
}

/// Appends a serialized [`KeySpec`] to `out`.
///
/// # Arguments
///
/// * `out` - Destination header payload byte buffer.
/// * `spec` - Key specification to encode.
pub(super) fn encode_key_spec(out: &mut Vec<u8>, spec: &KeySpec) {
    out.push(spec.duplicates().to_tag());
    let seg_count = u8::try_from(spec.segments().len()).unwrap_or(0);
    out.push(seg_count);
    for seg in spec.segments() {
        out.extend_from_slice(&seg.offset().to_le_bytes());
        out.extend_from_slice(&seg.length().to_le_bytes());
    }
}

/// Decodes a single [`KeySpec`] from `rdr`.
///
/// # Arguments
///
/// * `rdr` - Header payload reader.
/// * `path` - File path label for error diagnostics.
///
/// # Errors
///
/// Returns `CoblangError::IsamStorage` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
pub(super) fn decode_key_spec(rdr: &mut PayloadReader<'_, '_>, path: &str) -> Result<KeySpec> {
    let duplicates =
        DuplicateKeyPolicy::from_tag(rdr.read_u8().unwrap_or(0), path, PageId::HEADER)?;
    let seg_count = usize::from(rdr.read_u8().unwrap_or(0));
    let mut segments = Vec::with_capacity(seg_count.min(MAX_KEY_SEGMENTS + 1));
    for _ in 0..seg_count {
        let offset = rdr.read_u32()?;
        let length = rdr.read_u32()?;
        let seg =
            KeySegmentSpec::try_new(offset, length).map_err(|err| CoblangError::IsamStorage {
                path: std::path::PathBuf::from(path),
                page_id: 0,
                message: format!("corrupted key segment: {err}"),
            })?;
        segments.push(seg);
    }
    KeySpec::try_new(segments, duplicates).map_err(|err| CoblangError::IsamStorage {
        path: std::path::PathBuf::from(path),
        page_id: 0,
        message: format!("corrupted key spec: {err}"),
    })
}

/// Appends trailing collation and sparse-suppression metadata for `spec` to `out`.
///
/// # Arguments
///
/// * `out` - Destination header payload byte buffer.
/// * `spec` - Key specification whose extended attributes are serialized.
pub(super) fn encode_key_extra(out: &mut Vec<u8>, spec: &KeySpec) {
    let apply_tag = if spec.applies_collation() {
        1_u8
    } else {
        match spec.numeric_ordering() {
            KeyNumericOrdering::RawBytes => 0,
            KeyNumericOrdering::UnsignedLittleEndian => 2,
            KeyNumericOrdering::SignedLittleEndian => 3,
            KeyNumericOrdering::SignedBigEndian => 4,
        }
    };
    out.push(apply_tag);
    match spec.suppression() {
        KeySuppression::None => out.push(0),
        KeySuppression::WhenAllByte(b) => {
            out.push(1);
            out.push(*b);
        }
        KeySuppression::WhenExactPadded(pat) => {
            out.push(2);
            let capped = pat.get(..pat.len().min(64)).unwrap_or(pat);
            let len16 = u16::try_from(capped.len()).unwrap_or(0);
            out.extend_from_slice(&len16.to_le_bytes());
            out.extend_from_slice(capped);
        }
    }
}

/// Decodes trailing collation and sparse-suppression metadata from `rdr` onto `spec`.
///
/// # Arguments
///
/// * `rdr` - Header payload reader.
/// * `spec` - Base [`KeySpec`] decoded by [`decode_key_spec`].
/// * `path` - File path label for corruption diagnostics.
///
/// # Errors
///
/// Returns `CoblangError::IsamStorage` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
pub(super) fn decode_key_extra(
    rdr: &mut PayloadReader<'_, '_>,
    spec: KeySpec,
    path: &str,
) -> Result<KeySpec> {
    let apply_tag = rdr.read_u8()?;
    let (apply_col, num_ord) = match apply_tag {
        0 => (false, KeyNumericOrdering::RawBytes),
        1 => (true, KeyNumericOrdering::RawBytes),
        2 => (false, KeyNumericOrdering::UnsignedLittleEndian),
        3 => (false, KeyNumericOrdering::SignedLittleEndian),
        4 => (false, KeyNumericOrdering::SignedBigEndian),
        other => {
            return Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(path),
                page_id: 0,
                message: format!("corrupted key collation flag {other}"),
            });
        }
    };
    let sup_tag = rdr.read_u8()?;
    let suppression = match sup_tag {
        0 => KeySuppression::None,
        1 => KeySuppression::WhenAllByte(rdr.read_u8()?),
        2 => {
            let n = usize::from(rdr.read_u16()?);
            if n > MAX_KEY_BYTES {
                return Err(CoblangError::IsamStorage {
                    path: std::path::PathBuf::from(path),
                    page_id: 0,
                    message: format!("corrupted key suppression pattern length {n}"),
                });
            }
            KeySuppression::WhenExactPadded(rdr.read_slice(n)?.to_vec())
        }
        other => {
            return Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(path),
                page_id: 0,
                message: format!("corrupted key suppression tag {other}"),
            });
        }
    };
    Ok(spec
        .with_collation(apply_col)
        .with_numeric_ordering(num_ord)
        .with_suppression(suppression))
}

/// Encodes a reclaimed [`PageKind::Free`] page pointing to `next_free`.
///
/// # Arguments
///
/// * `page_id` - Identifier of the freed page.
/// * `next_free` - Previous freelist head (`None` at tail).
#[must_use]
pub fn encode_free_page(page_id: PageId, next_free: Option<PageId>) -> [u8; PAGE_SIZE] {
    let payload = PageId::encode_optional(next_free).to_le_bytes();
    build_framed_page(PageKind::Free, page_id, &payload)
}

/// Extracts the `next_free` [`PageId`] link from an already frame-verified [`PageKind::Free`] buffer.
///
/// # Arguments
///
/// * `raw_page` - Verified 4096-byte free page buffer.
#[must_use]
pub(super) fn decode_verified_free_page_link(raw_page: &[u8; PAGE_SIZE]) -> Option<PageId> {
    let mut rdr = PayloadReader::new(raw_page, "", PageId::HEADER);
    PageId::decode_optional(rdr.read_u64().unwrap_or(0))
}

/// Verifies a [`PageKind::Free`] page and returns its `next_free` link.
///
/// # Arguments
///
/// * `raw_page` - Raw 4096-byte page buffer.
/// * `page_id` - Expected identifier of the free page.
/// * `path` - File path label for error diagnostics.
///
/// # Errors
///
/// Returns [`CoblangError::IsamStorage`] if the page frame or CRC32 is invalid.
pub fn decode_free_page(
    raw_page: &[u8; PAGE_SIZE],
    page_id: PageId,
    path: &str,
) -> Result<Option<PageId>> {
    verify_page_frame(raw_page, PageKind::Free, page_id, path)?;
    Ok(decode_verified_free_page_link(raw_page))
}

/// Encodes a [`PageKind::RecordPayload`] overflow chunk page.
///
/// # Arguments
///
/// * `page_id` - Identifier of the payload page.
/// * `next_page` - Optional next overflow page in the chain.
/// * `chunk` - Slice of `1..=OVERFLOW_CHUNK_CAPACITY` payload bytes.
#[must_use]
pub fn encode_overflow_page(
    page_id: PageId,
    next_page: Option<PageId>,
    chunk: &[u8],
) -> [u8; PAGE_SIZE] {
    let mut payload = Vec::with_capacity(10 + chunk.len());
    payload.extend_from_slice(&PageId::encode_optional(next_page).to_le_bytes());
    let chunk_len = u16::try_from(chunk.len()).unwrap_or(0);
    payload.extend_from_slice(&chunk_len.to_le_bytes());
    payload.extend_from_slice(chunk);
    build_framed_page(PageKind::RecordPayload, page_id, &payload)
}

/// Decodes a verified [`PageKind::RecordPayload`] page into `(next_page, chunk_bytes)`.
///
/// # Arguments
///
/// * `raw_page` - Raw 4096-byte page buffer.
/// * `page_id` - Expected identifier of the overflow page.
/// * `path` - File path label for error diagnostics.
///
/// # Errors
///
/// Returns [`CoblangError::IsamStorage`] if the frame, CRC32, or `chunk_len` is invalid.
pub fn decode_overflow_page<'a>(
    raw_page: &'a [u8; PAGE_SIZE],
    page_id: PageId,
    path: &str,
) -> Result<(Option<PageId>, &'a [u8])> {
    verify_page_frame(raw_page, PageKind::RecordPayload, page_id, path)?;
    let mut rdr = PayloadReader::new(raw_page, path, page_id);
    let next_page = PageId::decode_optional(rdr.read_u64().unwrap_or(0));
    let chunk_len = usize::from(rdr.read_u16().unwrap_or(0));
    if chunk_len == 0 || chunk_len > OVERFLOW_CHUNK_CAPACITY {
        return Err(CoblangError::IsamStorage {
            path: std::path::PathBuf::from(path),
            page_id: page_id.as_u64(),
            message: format!("invalid overflow chunk length {chunk_len}"),
        });
    }
    let chunk = rdr.read_slice(chunk_len).unwrap_or(&[]);
    Ok((next_page, chunk))
}

impl DiskPageIo {
    /// Opens an existing `COBLISAM` file on disk for reading (and writing when `writable` is set).
    ///
    /// # Arguments
    ///
    /// * `path` - Filesystem path to open.
    /// * `writable` - [`DiskAccessPerm`] controlling read-only vs read-write file descriptor flags.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if opening `path` fails.
    pub fn open_existing(path: &Path, writable: DiskAccessPerm) -> Result<Self> {
        let mut opts = OpenOptions::new();
        opts.read(true);
        if writable == DiskAccessPerm::ReadWrite {
            opts.write(true);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            /// `FILE_FLAG_RANDOM_ACCESS` (`0x1000_0000`) for B+Tree page I/O.
            const FILE_FLAG_RANDOM_ACCESS: u32 = 0x1000_0000;
            opts.custom_flags(FILE_FLAG_RANDOM_ACCESS);
        }
        let file = opts.open(path)?;
        Ok(Self {
            path_label: path.display().to_string(),
            file,
        })
    }

    /// Creates or truncates a `COBLISAM` file on disk with read-write permissions.
    ///
    /// # Arguments
    ///
    /// * `path` - Filesystem path to create or truncate.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if creating or truncating `path` fails.
    pub fn create_truncated(path: &Path) -> Result<Self> {
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true).truncate(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            /// `FILE_FLAG_RANDOM_ACCESS` (`0x1000_0000`) for B+Tree page I/O.
            const FILE_FLAG_RANDOM_ACCESS: u32 = 0x1000_0000;
            opts.custom_flags(FILE_FLAG_RANDOM_ACCESS);
        }
        let file = opts.open(path)?;
        Ok(Self {
            path_label: path.display().to_string(),
            file,
        })
    }

    /// Wraps an already-opened [`File`] with an explicit diagnostic `path_label`.
    ///
    /// # Arguments
    ///
    /// * `path_label` - Diagnostic path string.
    /// * `file` - Open OS file handle.
    #[must_use]
    pub const fn from_file(path_label: String, file: File) -> Self {
        Self { path_label, file }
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
                message: String::from("page byte offset overflows u64"),
            })
    }
}

impl PageIo for DiskPageIo {
    /// Returns the filesystem path label of this open file.
    fn path_label(&self) -> &str {
        &self.path_label
    }

    /// Computes the number of 4096-byte pages from the OS file end offset.
    fn page_count(&mut self) -> Result<u64> {
        let byte_len = self.file.seek(SeekFrom::End(0))?;
        if byte_len % (PAGE_SIZE as u64) != 0 {
            return Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(self.path_label.clone()),
                page_id: byte_len / (PAGE_SIZE as u64),
                message: format!("file byte length {byte_len} is not a multiple of {PAGE_SIZE}"),
            });
        }
        Ok(byte_len / (PAGE_SIZE as u64))
    }

    /// Seeks to `page_id * 4096` and reads an exact 4096-byte page into `buf`.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Zero-based target page identifier.
    /// * `buf` - Destination 4096-byte buffer.
    fn read_raw_page(&mut self, page_id: PageId, buf: &mut [u8; PAGE_SIZE]) -> Result<()> {
        let offset = self.byte_offset(page_id)?;
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read_exact(buf)?;
        Ok(())
    }

    /// Seeks to `page_id * 4096` and writes `buf` to disk.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Zero-based target page identifier.
    /// * `buf` - Source 4096-byte buffer.
    fn write_raw_page(&mut self, page_id: PageId, buf: &[u8; PAGE_SIZE]) -> Result<()> {
        let offset = self.byte_offset(page_id)?;
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.write_all(buf)?;
        Ok(())
    }

    /// Truncates `self.file` to `page_count * 4096` bytes and syncs.
    ///
    /// # Arguments
    ///
    /// * `page_count` - Target 4096-byte page count.
    fn truncate_pages(&mut self, page_count: u64) -> Result<()> {
        let bytes = self.byte_offset(PageId::new(page_count))?;
        self.file.set_len(bytes)?;
        self.file.sync_data().map_err(CoblangError::Io)
    }

    /// Calls `File::sync_data` on `self.file`.
    fn sync_data(&mut self) -> Result<()> {
        self.file.sync_data().map_err(CoblangError::Io)
    }
}

impl MemoryDisk {
    /// Creates an uncreated (`!exists()`) virtual file with `label`.
    ///
    /// # Arguments
    ///
    /// * `label` - Virtual path label used in error diagnostics.
    #[must_use]
    pub fn uncreated(label: &str) -> Self {
        Self {
            label: String::from(label),
            image: Rc::new(RefCell::new(None)),
        }
    }

    /// Creates an existing empty (`0`-page) virtual file with `label`.
    ///
    /// # Arguments
    ///
    /// * `label` - Virtual path label used in error diagnostics.
    #[must_use]
    pub fn new(label: &str) -> Self {
        Self {
            label: String::from(label),
            image: Rc::new(RefCell::new(Some(Vec::new()))),
        }
    }

    /// Returns `true` if the virtual file has been created.
    #[must_use]
    pub fn exists(&self) -> bool {
        self.image.borrow().is_some()
    }

    /// Truncates or creates the virtual file image to zero pages.
    pub fn create_truncated(&self) {
        *self.image.borrow_mut() = Some(Vec::new());
    }

    /// Returns the number of pages currently stored (`0` when uncreated).
    #[must_use]
    pub fn page_len(&self) -> usize {
        self.image.borrow().as_ref().map_or(0, Vec::len)
    }

    /// Mutates a raw 4096-byte page in place (used by corruption tests).
    ///
    /// # Arguments
    ///
    /// * `page_id` - Target zero-based page identifier.
    /// * `mutate` - Callback receiving `&mut [u8; PAGE_SIZE]`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamStorage`] if the virtual file is uncreated or `page_id` is out of range.
    pub fn mutate_raw_page(
        &self,
        page_id: PageId,
        mutate: &mut dyn FnMut(&mut [u8; PAGE_SIZE]),
    ) -> Result<()> {
        let mut guard = self.image.borrow_mut();
        let idx = usize::try_from(page_id.as_u64()).unwrap_or(usize::MAX);
        let page = guard
            .as_mut()
            .and_then(|pages| pages.get_mut(idx))
            .ok_or_else(|| CoblangError::IsamStorage {
                path: std::path::PathBuf::from(self.label.clone()),
                page_id: page_id.as_u64(),
                message: String::from("cannot mutate missing in-memory page"),
            })?;
        mutate(page);
        Ok(())
    }

    /// Opens a [`MemoryPageIo`] view over this existing virtual file.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamStorage`] if the virtual file has not been created yet.
    pub fn open_io(&self) -> Result<MemoryPageIo> {
        if !self.exists() {
            return Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(self.label.clone()),
                page_id: 0,
                message: String::from("in-memory ISAM file does not exist"),
            });
        }
        Ok(MemoryPageIo { disk: self.clone() })
    }
}

impl MemoryPageIo {
    /// Creates a fresh created [`MemoryPageIo`] with `label`.
    ///
    /// # Arguments
    ///
    /// * `label` - Diagnostic label for the in-memory store.
    #[must_use]
    pub fn new(label: &str) -> Self {
        let disk = MemoryDisk::new(label);
        Self { disk }
    }

    /// Wraps an existing [`MemoryDisk`] handle directly.
    ///
    /// # Arguments
    ///
    /// * `disk` - Shared virtual file handle.
    #[must_use]
    pub const fn from_disk(disk: MemoryDisk) -> Self {
        Self { disk }
    }

    /// Returns a cloneable handle to the underlying [`MemoryDisk`].
    #[must_use]
    pub fn disk(&self) -> MemoryDisk {
        self.disk.clone()
    }
}

impl PageIo for MemoryPageIo {
    /// Returns the virtual path label of the underlying [`MemoryDisk`].
    fn path_label(&self) -> &str {
        &self.disk.label
    }

    /// Returns the number of 4096-byte pages currently stored in memory.
    fn page_count(&mut self) -> Result<u64> {
        let guard = self.disk.image.borrow();
        let pages = guard.as_ref().ok_or_else(|| CoblangError::IsamStorage {
            path: std::path::PathBuf::from(self.disk.label.clone()),
            page_id: 0,
            message: String::from("in-memory ISAM file is uncreated"),
        })?;
        Ok(pages.len() as u64)
    }

    /// Copies the 4096-byte page at `page_id` into `buf`.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Zero-based target page identifier.
    /// * `buf` - Destination 4096-byte buffer.
    fn read_raw_page(&mut self, page_id: PageId, buf: &mut [u8; PAGE_SIZE]) -> Result<()> {
        let guard = self.disk.image.borrow();
        let idx = usize::try_from(page_id.as_u64()).unwrap_or(usize::MAX);
        let src = guard
            .as_ref()
            .and_then(|pages| pages.get(idx))
            .ok_or_else(|| CoblangError::IsamStorage {
                path: std::path::PathBuf::from(self.disk.label.clone()),
                page_id: page_id.as_u64(),
                message: String::from("read past end of in-memory ISAM file"),
            })?;
        *buf = *src;
        Ok(())
    }

    /// Writes `buf` into `page_id` (overwriting an existing page or appending at `pages.len()`).
    ///
    /// # Arguments
    ///
    /// * `page_id` - Zero-based target page identifier.
    /// * `buf` - Source 4096-byte buffer.
    fn write_raw_page(&mut self, page_id: PageId, buf: &[u8; PAGE_SIZE]) -> Result<()> {
        let mut guard = self.disk.image.borrow_mut();
        let pages = guard.as_mut().ok_or_else(|| CoblangError::IsamStorage {
            path: std::path::PathBuf::from(self.disk.label.clone()),
            page_id: page_id.as_u64(),
            message: String::from("write to uncreated in-memory ISAM file"),
        })?;
        let idx = usize::try_from(page_id.as_u64())
            .ok()
            .filter(|&i| i <= pages.len())
            .ok_or_else(|| CoblangError::IsamStorage {
                path: std::path::PathBuf::from(self.disk.label.clone()),
                page_id: page_id.as_u64(),
                message: String::from("non-contiguous page write in MemoryPageIo"),
            })?;
        if let Some(slot) = pages.get_mut(idx) {
            *slot = *buf;
        } else {
            pages.push(*buf);
        }
        Ok(())
    }

    /// Truncates the in-memory page vector to `page_count` pages.
    ///
    /// # Arguments
    ///
    /// * `page_count` - Retained 4096-byte page count.
    fn truncate_pages(&mut self, page_count: u64) -> Result<()> {
        let mut guard = self.disk.image.borrow_mut();
        let pages = guard.as_mut().ok_or_else(|| CoblangError::IsamStorage {
            path: std::path::PathBuf::from(self.disk.label.clone()),
            page_id: page_count,
            message: String::from("truncate on uncreated in-memory ISAM file"),
        })?;
        pages.truncate(usize::try_from(page_count).unwrap_or(usize::MAX));
        Ok(())
    }
}
