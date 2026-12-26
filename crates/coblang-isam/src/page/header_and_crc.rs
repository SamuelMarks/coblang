//! Cohesive `header_and_crc` submodule for `page`.

use super::{
    CRC32_TABLE, CollatingId, CollatingSequence, DuplicateKeyPolicy, FORMAT_VERSION,
    FRAME_HEADER_BYTES, IsamSchema, KeyIndexId, KeyNumericOrdering, KeySegmentSpec, KeySpec,
    KeySuppression, MAGIC_BYTES, MAX_ALTERNATE_KEYS, MAX_KEY_BYTES, MAX_KEY_SEGMENTS,
    MAX_RECORD_BYTES, NATIVE_WEIGHTS, PAGE_SIZE, PageId, PageKind, RecordBounds, SlotIndex,
};
use coblang_common::{CoblangError, Result};

/// Updates a running inverted IEEE CRC32 state over `bytes`.
///
/// # Arguments
///
/// * `state` - Running inverted CRC32 accumulator (initialize with `0xFFFF_FFFF`).
/// * `bytes` - Input byte slice to fold into `state`.
#[must_use]
pub fn crc32_update(mut state: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        let [low, _, _, _] = state.to_le_bytes();
        let idx = usize::from(low ^ byte);
        let entry = CRC32_TABLE.get(idx).copied().unwrap_or(0);
        state = (state >> 8) ^ entry;
    }
    state
}

/// Computes the standard IEEE 802.3 CRC32 checksum of `bytes`.
///
/// # Arguments
///
/// * `bytes` - Input byte slice to checksum.
#[must_use]
pub fn crc32_bytes(bytes: &[u8]) -> u32 {
    !crc32_update(0xFFFF_FFFF, bytes)
}

/// Computes the page-frame IEEE CRC32 checksum covering bytes `0..12` and `16..4096`.
///
/// Bytes `12..16` store the little-endian `crc32` field itself and are excluded.
///
/// # Arguments
///
/// * `raw_page` - Full 4096-byte page buffer.
#[must_use]
pub fn compute_page_crc32(raw_page: &[u8; PAGE_SIZE]) -> u32 {
    let head = raw_page.get(..12).unwrap_or(&[]);
    let tail = raw_page.get(16..).unwrap_or(&[]);
    let state = crc32_update(0xFFFF_FFFF, head);
    !crc32_update(state, tail)
}

impl PageId {
    /// Reserved page `0` storing the `COBLISAM` file header, freelist head, and schema metadata.
    pub const HEADER: Self = Self(0);

    /// Wraps a raw zero-based `u64` page number.
    ///
    /// # Arguments
    ///
    /// * `raw` - Zero-based 64-bit page number.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the underlying zero-based `u64` page number.
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// Returns `self + 1`, failing on `u64::MAX` page-counter exhaustion.
    ///
    /// # Arguments
    ///
    /// * `path` - File path label used in error diagnostics.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamStorage`] if incrementing `self` overflows `u64`.
    pub fn checked_next(self, path: &str) -> Result<Self> {
        self.0
            .checked_add(1)
            .map(Self)
            .ok_or_else(|| CoblangError::IsamStorage {
                path: std::path::PathBuf::from(path),
                page_id: self.0,
                message: String::from("page identifier u64 counter overflow"),
            })
    }

    /// Encodes an optional non-header [`PageId`] (`None` -> `0`, `Some(id)` -> `id.as_u64()`).
    ///
    /// # Arguments
    ///
    /// * `page` - Optional non-header page reference.
    #[must_use]
    pub const fn encode_optional(page: Option<Self>) -> u64 {
        match page {
            None => 0,
            Some(id) => id.0,
        }
    }

    /// Decodes a serialized optional non-header page link (`0` -> `None`, `n >= 1` -> `Some(PageId(n))`).
    ///
    /// # Arguments
    ///
    /// * `raw` - Serialized `u64` page link (`0` represents null).
    #[must_use]
    pub const fn decode_optional(raw: u64) -> Option<Self> {
        if raw == 0 { None } else { Some(Self(raw)) }
    }
}

impl SlotIndex {
    /// First slot (`0`) on a B+Tree page.
    pub const ZERO: Self = Self(0);

    /// Wraps a raw `u16` slot index.
    ///
    /// # Arguments
    ///
    /// * `raw` - Zero-based 16-bit slot index.
    #[must_use]
    pub const fn new(raw: u16) -> Self {
        Self(raw)
    }

    /// Converts a `usize` index into a validated [`SlotIndex`].
    ///
    /// # Arguments
    ///
    /// * `raw` - Zero-based `usize` slot index.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw > usize::from(u16::MAX)`.
    pub fn try_from_usize(raw: usize) -> Result<Self> {
        u16::try_from(raw)
            .map(Self)
            .map_err(|_err| CoblangError::InvalidDomainValue {
                domain_type: "SlotIndex",
                value: raw.to_string(),
                reason: String::from("slot index exceeds u16::MAX"),
            })
    }

    /// Returns the underlying `u16` slot index.
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        self.0
    }

    /// Widens this slot index to `usize`.
    #[must_use]
    pub fn as_usize(self) -> usize {
        usize::from(self.0)
    }
}

impl DuplicateKeyPolicy {
    /// Encodes `self` into its 1-byte header tag (`0 = Unique`, `1 = AllowedFifo`).
    #[must_use]
    pub const fn to_tag(self) -> u8 {
        match self {
            Self::Unique => 0,
            Self::AllowedFifo => 1,
        }
    }

    /// Decodes a 1-byte header tag into [`DuplicateKeyPolicy`].
    ///
    /// # Arguments
    ///
    /// * `tag` - Raw serialized policy byte.
    /// * `path` - File path label for corruption diagnostics.
    /// * `page_id` - Page identifier where `tag` was read.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamStorage`] if `tag` is neither `0` nor `1`.
    pub fn from_tag(tag: u8, path: &str, page_id: PageId) -> Result<Self> {
        match tag {
            0 => Ok(Self::Unique),
            1 => Ok(Self::AllowedFifo),
            other => Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(path),
                page_id: page_id.as_u64(),
                message: format!("invalid DuplicateKeyPolicy tag {other}"),
            }),
        }
    }
}

impl KeySegmentSpec {
    /// Validates and constructs a [`KeySegmentSpec`].
    ///
    /// # Arguments
    ///
    /// * `offset` - Zero-based byte offset inside the record.
    /// * `length` - Segment byte length (`>= 1`, without `u32` overflow in `offset + length`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `length == 0` or `offset + length` overflows `u32`.
    pub fn try_new(offset: u32, length: u32) -> Result<Self> {
        if length == 0 {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "KeySegmentSpec",
                value: format!("offset={offset}, length={length}"),
                reason: String::from("key segment length must be at least 1 byte"),
            });
        }
        if offset.checked_add(length).is_none() {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "KeySegmentSpec",
                value: format!("offset={offset}, length={length}"),
                reason: String::from("key segment offset + length overflows u32"),
            });
        }
        Ok(Self { offset, length })
    }

    /// Returns the zero-based starting byte offset within the record.
    #[must_use]
    pub const fn offset(self) -> u32 {
        self.offset
    }

    /// Returns the non-zero segment byte length.
    #[must_use]
    pub const fn length(self) -> u32 {
        self.length
    }

    /// Returns the exclusive ending byte offset (`offset + length`).
    #[must_use]
    pub const fn end_offset(self) -> u32 {
        self.offset + self.length
    }
}

impl KeySpec {
    /// Validates and constructs a [`KeySpec`] from one or more [`KeySegmentSpec`]s.
    ///
    /// # Arguments
    ///
    /// * `segments` - Non-empty ordered list of key byte segments (`1..=16`).
    /// * `duplicates` - Duplicate-key policy (`Unique` for primary keys).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `segments` is empty, exceeds
    /// [`MAX_KEY_SEGMENTS`], or has assembled byte length exceeding [`MAX_KEY_BYTES`].
    pub fn try_new(segments: Vec<KeySegmentSpec>, duplicates: DuplicateKeyPolicy) -> Result<Self> {
        if segments.is_empty() || segments.len() > MAX_KEY_SEGMENTS {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "KeySpec",
                value: format!("segments={}", segments.len()),
                reason: format!("segment count must be in 1..={MAX_KEY_SEGMENTS}"),
            });
        }
        let mut total_len = 0_usize;
        let mut max_end = 0_u32;
        for seg in &segments {
            let seg_len = usize::try_from(seg.length()).unwrap_or(MAX_KEY_BYTES + 1);
            total_len = total_len.saturating_add(seg_len);
            if seg.end_offset() > max_end {
                max_end = seg.end_offset();
            }
        }
        if total_len > MAX_KEY_BYTES {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "KeySpec",
                value: total_len.to_string(),
                reason: format!("assembled key length exceeds maximum of {MAX_KEY_BYTES} bytes"),
            });
        }
        Ok(Self {
            segments,
            duplicates,
            total_len,
            max_end,
            apply_collation: true,
            numeric_ordering: KeyNumericOrdering::RawBytes,
            collating_override: None,
            suppression: KeySuppression::None,
        })
    }

    /// Sets the algebraic [`KeyNumericOrdering`] used when `!self.apply_collation`.
    ///
    /// # Arguments
    ///
    /// * `ordering` - Binary integer key normalization mode.
    #[must_use]
    pub const fn with_numeric_ordering(mut self, ordering: KeyNumericOrdering) -> Self {
        self.numeric_ordering = ordering;
        self
    }

    /// Returns the [`KeyNumericOrdering`] configured on this key.
    #[must_use]
    pub const fn numeric_ordering(&self) -> KeyNumericOrdering {
        self.numeric_ordering
    }

    /// Sets whether the schema's [`CollatingSequence`] applies when encoding this key.
    ///
    /// # Arguments
    ///
    /// * `apply_collation` - `true` for alphanumeric/alphabetic/group keys, `false` for elementary numeric keys.
    #[must_use]
    pub const fn with_collation(mut self, apply_collation: bool) -> Self {
        self.apply_collation = apply_collation;
        self
    }

    /// Attaches a per-key [`CollatingSequence`] override (`COLLATING SEQUENCE OF key IS alphabet`).
    ///
    /// # Arguments
    ///
    /// * `collating` - Key-specific collating sequence.
    #[must_use]
    pub const fn with_collating_override(mut self, collating: CollatingSequence) -> Self {
        self.collating_override = Some(collating);
        self
    }

    /// Returns the optional per-key [`CollatingSequence`] override.
    #[must_use]
    pub const fn collating_override(&self) -> Option<&CollatingSequence> {
        self.collating_override.as_ref()
    }

    /// Sets the sparse alternate index [`KeySuppression`] rule on this [`KeySpec`].
    ///
    /// # Arguments
    ///
    /// * `suppression` - Sparse omission rule.
    #[must_use]
    pub fn with_suppression(mut self, suppression: KeySuppression) -> Self {
        self.suppression = suppression;
        self
    }

    /// Returns the sparse alternate index [`KeySuppression`] rule attached to this [`KeySpec`].
    #[must_use]
    pub const fn suppression(&self) -> &KeySuppression {
        &self.suppression
    }

    /// Returns whether `raw_key` is omitted from this alternate index under `self.suppression`.
    ///
    /// # Arguments
    ///
    /// * `raw_key` - Full extracted raw key bytes.
    #[must_use]
    pub fn is_suppressed(&self, raw_key: &[u8]) -> bool {
        match &self.suppression {
            KeySuppression::None => false,
            KeySuppression::WhenAllByte(b) => {
                !raw_key.is_empty() && raw_key.iter().all(|x| *x == *b)
            }
            KeySuppression::WhenExactPadded(pat) => {
                if pat.is_empty() || raw_key.is_empty() {
                    false
                } else {
                    let cmp_len = pat.len().min(raw_key.len());
                    raw_key.get(..cmp_len) == pat.get(..cmp_len)
                }
            }
        }
    }

    /// Returns whether the schema's [`CollatingSequence`] applies to this key.
    #[must_use]
    pub const fn applies_collation(&self) -> bool {
        self.apply_collation
    }

    /// Compares persisted key segments and duplicate policy independent of `apply_collation`.
    ///
    /// # Arguments
    ///
    /// * `other` - Persisted [`KeySpec`] decoded from a `COBLISAM` header.
    #[must_use]
    pub fn same_persisted_layout(&self, other: &Self) -> bool {
        self.segments == other.segments && self.duplicates == other.duplicates
    }

    /// Convenience constructor for a contiguous single-segment key.
    ///
    /// # Arguments
    ///
    /// * `offset` - Zero-based byte offset inside the record.
    /// * `length` - Non-zero key byte length (`1..=512`).
    /// * `duplicates` - Duplicate-key policy.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `(offset, length)` or key width is invalid.
    pub fn single(offset: u32, length: u32, duplicates: DuplicateKeyPolicy) -> Result<Self> {
        let seg = KeySegmentSpec::try_new(offset, length)?;
        Self::try_new(vec![seg], duplicates)
    }

    /// Returns the ordered slice of [`KeySegmentSpec`]s.
    #[must_use]
    pub fn segments(&self) -> &[KeySegmentSpec] {
        &self.segments
    }

    /// Returns the [`DuplicateKeyPolicy`] of this key.
    #[must_use]
    pub const fn duplicates(&self) -> DuplicateKeyPolicy {
        self.duplicates
    }

    /// Returns the assembled key width in bytes (`1..=MAX_KEY_BYTES`).
    #[must_use]
    pub const fn total_byte_len(&self) -> usize {
        self.total_len
    }

    /// Returns the minimum record byte length required to cover all segments of this key.
    #[must_use]
    pub const fn max_end_offset(&self) -> u32 {
        self.max_end
    }

    /// Assembles raw key bytes from `record`, validating that `record` covers every segment.
    ///
    /// # Arguments
    ///
    /// * `record` - Logical record byte slice.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `record.len() < self.max_end_offset()`.
    pub fn extract_from_record(&self, record: &[u8]) -> Result<Vec<u8>> {
        let required = usize::try_from(self.max_end).unwrap_or(usize::MAX);
        if record.len() < required {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "KeySpec",
                value: format!("record_len={}", record.len()),
                reason: format!("record shorter than key end offset {required}"),
            });
        }
        Ok(self.extract_within_validated_record(record))
    }

    /// Assembles raw key bytes from a pre-validated `record` (`record.len() >= max_end_offset()`).
    ///
    /// # Arguments
    ///
    /// * `record` - Pre-validated record byte slice.
    #[must_use]
    pub(crate) fn extract_within_validated_record(&self, record: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.total_len);
        for seg in &self.segments {
            let start = usize::try_from(seg.offset()).unwrap_or(0);
            let end = usize::try_from(seg.end_offset()).unwrap_or(0);
            out.extend_from_slice(record.get(start..end).unwrap_or(&[]));
        }
        out
    }
}

impl KeyIndexId {
    /// Primary `RECORD KEY` index (`0`).
    pub const PRIMARY: Self = Self(0);

    /// Constructs the [`KeyIndexId`] for the `zero_based_ordinal`-th `ALTERNATE RECORD KEY`.
    ///
    /// # Arguments
    ///
    /// * `zero_based_ordinal` - Zero-based index into `IsamSchema::alternate_keys` (`0..16`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `zero_based_ordinal >= MAX_ALTERNATE_KEYS`.
    pub fn alternate(zero_based_ordinal: u16) -> Result<Self> {
        if usize::from(zero_based_ordinal) >= MAX_ALTERNATE_KEYS {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "KeyIndexId",
                value: zero_based_ordinal.to_string(),
                reason: format!("alternate key ordinal must be < {MAX_ALTERNATE_KEYS}"),
            });
        }
        Ok(Self(zero_based_ordinal + 1))
    }

    /// Constructs the [`KeyIndexId`] for a pre-validated ordinal in `0..MAX_ALTERNATE_KEYS`.
    ///
    /// # Arguments
    ///
    /// * `zero_based_ordinal` - Validated ordinal (`< MAX_ALTERNATE_KEYS`).
    #[must_use]
    pub(crate) const fn from_validated_ordinal(zero_based_ordinal: u16) -> Self {
        Self(zero_based_ordinal + 1)
    }

    /// Returns `true` when `self` selects the primary `RECORD KEY`.
    #[must_use]
    pub const fn is_primary(self) -> bool {
        self.0 == 0
    }

    /// Returns the raw `u16` index (`0` = primary, `1..=16` = alternate).
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        self.0
    }

    /// Returns `Some(zero_based_ordinal)` for an alternate key, or `None` for [`Self::PRIMARY`].
    #[must_use]
    pub fn alternate_ordinal(self) -> Option<usize> {
        if self.0 == 0 {
            None
        } else {
            Some(usize::from(self.0 - 1))
        }
    }
}

impl CollatingId {
    /// Identity unsigned byte ordering (`0x00..=0xFF`).
    pub const NATIVE: Self = Self(0);

    /// Canonical EBCDIC collating sequence identifier (`1`).
    pub const EBCDIC: Self = Self(1);

    /// Wraps a raw 16-bit collating sequence identifier.
    ///
    /// # Arguments
    ///
    /// * `raw` - Numeric collating sequence tag.
    #[must_use]
    pub const fn new(raw: u16) -> Self {
        Self(raw)
    }

    /// Returns the underlying `u16` identifier.
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        self.0
    }
}

impl CollatingSequence {
    /// Constructs the identity unsigned-byte `NATIVE` collating sequence.
    #[must_use]
    pub const fn native() -> Self {
        Self {
            id: CollatingId::NATIVE,
            weights: NATIVE_WEIGHTS,
        }
    }

    /// Constructs a custom or EBCDIC [`CollatingSequence`] from explicit ordinal `weights`.
    ///
    /// # Arguments
    ///
    /// * `id` - Collating sequence identifier.
    /// * `weights` - 256-entry byte-to-rank mapping table.
    #[must_use]
    pub const fn custom(id: CollatingId, weights: [u8; 256]) -> Self {
        Self { id, weights }
    }

    /// Returns the [`CollatingId`] of this sequence.
    #[must_use]
    pub const fn id(&self) -> CollatingId {
        self.id
    }

    /// Returns the 256-byte rank table.
    #[must_use]
    pub const fn weights(&self) -> &[u8; 256] {
        &self.weights
    }

    /// Projects `raw_key` through `self.weights` into an unsigned-lexicographical sort key.
    ///
    /// # Arguments
    ///
    /// * `raw_key` - Raw key or partial-key prefix bytes extracted from a COBOL field/record.
    #[must_use]
    pub fn encode_key(&self, raw_key: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(raw_key.len());
        for &b in raw_key {
            let weight = self.weights.get(usize::from(b)).copied().unwrap_or(b);
            out.push(weight);
        }
        out
    }
}

impl RecordBounds {
    /// Constructs fixed-length `RECORD CONTAINS byte_len CHARACTERS` bounds.
    ///
    /// # Arguments
    ///
    /// * `byte_len` - Exact fixed record size in bytes (`1..=MAX_RECORD_BYTES`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `byte_len == 0` or `byte_len > MAX_RECORD_BYTES`.
    pub fn fixed(byte_len: u32) -> Result<Self> {
        Self::varying(byte_len, byte_len)
    }

    /// Constructs variable-length `RECORD IS VARYING FROM min_bytes TO max_bytes` bounds.
    ///
    /// # Arguments
    ///
    /// * `min_bytes` - Minimum valid record byte length (`>= 1`).
    /// * `max_bytes` - Maximum valid record byte length (`min_bytes..=MAX_RECORD_BYTES`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `min_bytes == 0`, `min_bytes > max_bytes`,
    /// or `max_bytes > MAX_RECORD_BYTES`.
    pub fn varying(min_bytes: u32, max_bytes: u32) -> Result<Self> {
        if min_bytes == 0 || min_bytes > max_bytes || max_bytes > MAX_RECORD_BYTES {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "RecordBounds",
                value: format!("{min_bytes}..={max_bytes}"),
                reason: format!(
                    "record bounds must satisfy 1 <= min_bytes <= max_bytes <= {MAX_RECORD_BYTES}"
                ),
            });
        }
        Ok(Self {
            min_bytes,
            max_bytes,
        })
    }

    /// Returns the minimum valid record length in bytes.
    #[must_use]
    pub const fn min_bytes(self) -> u32 {
        self.min_bytes
    }

    /// Returns the maximum valid record length in bytes.
    #[must_use]
    pub const fn max_bytes(self) -> u32 {
        self.max_bytes
    }

    /// Returns `true` when `byte_len` falls within `min_bytes..=max_bytes`.
    ///
    /// # Arguments
    ///
    /// * `byte_len` - Candidate record slice length in bytes.
    #[must_use]
    pub fn contains_len(self, byte_len: usize) -> bool {
        let min = usize::try_from(self.min_bytes).unwrap_or(usize::MAX);
        let max = usize::try_from(self.max_bytes).unwrap_or(0);
        byte_len >= min && byte_len <= max
    }
}

impl IsamSchema {
    /// Validates and constructs an [`IsamSchema`].
    ///
    /// # Arguments
    ///
    /// * `record_bounds` - Minimum/maximum record size bounds.
    /// * `primary_key` - Primary `RECORD KEY` (must specify [`DuplicateKeyPolicy::Unique`]).
    /// * `alternate_keys` - Secondary `ALTERNATE RECORD KEY` specifications (`<= 16`).
    /// * `collating` - Active [`CollatingSequence`] for key comparisons.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `primary_key` allows duplicates,
    /// `alternate_keys.len() > MAX_ALTERNATE_KEYS`, or any key segment extends past
    /// `record_bounds.min_bytes()`.
    pub fn try_new(
        record_bounds: RecordBounds,
        primary_key: KeySpec,
        alternate_keys: Vec<KeySpec>,
        collating: CollatingSequence,
    ) -> Result<Self> {
        if primary_key.duplicates() != DuplicateKeyPolicy::Unique {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "IsamSchema",
                value: String::from("primary_key.duplicates=AllowedFifo"),
                reason: String::from("primary RECORD KEY must use DuplicateKeyPolicy::Unique"),
            });
        }
        if alternate_keys.len() > MAX_ALTERNATE_KEYS {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "IsamSchema",
                value: alternate_keys.len().to_string(),
                reason: format!("alternate key count exceeds maximum of {MAX_ALTERNATE_KEYS}"),
            });
        }
        let min_rec = record_bounds.min_bytes();
        if primary_key.max_end_offset() > min_rec {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "IsamSchema",
                value: primary_key.max_end_offset().to_string(),
                reason: format!("primary key end offset exceeds minimum record length {min_rec}"),
            });
        }
        for (idx, alt) in alternate_keys.iter().enumerate() {
            if alt.max_end_offset() > min_rec {
                return Err(CoblangError::InvalidDomainValue {
                    domain_type: "IsamSchema",
                    value: format!("alt[{idx}].end={}", alt.max_end_offset()),
                    reason: format!(
                        "alternate key end offset exceeds minimum record length {min_rec}"
                    ),
                });
            }
        }
        Ok(Self {
            record_bounds,
            primary_key,
            alternate_keys,
            collating,
        })
    }

    /// Returns the [`RecordBounds`] of this file schema.
    #[must_use]
    pub const fn record_bounds(&self) -> RecordBounds {
        self.record_bounds
    }

    /// Returns the primary [`KeySpec`].
    #[must_use]
    pub const fn primary_key(&self) -> &KeySpec {
        &self.primary_key
    }

    /// Returns the slice of alternate [`KeySpec`]s.
    #[must_use]
    pub fn alternate_keys(&self) -> &[KeySpec] {
        &self.alternate_keys
    }

    /// Returns the [`CollatingSequence`] of this schema.
    #[must_use]
    pub const fn collating(&self) -> &CollatingSequence {
        &self.collating
    }

    /// Resolves a [`KeyIndexId`] (`PRIMARY` or `alternate(i)`) to its [`KeySpec`].
    ///
    /// # Arguments
    ///
    /// * `key_id` - Target key index handle.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `key_id` names a non-existent alternate key.
    pub fn key_spec(&self, key_id: KeyIndexId) -> Result<&KeySpec> {
        key_id
            .alternate_ordinal()
            .map_or(Ok(&self.primary_key), |ord| {
                self.alternate_keys
                    .get(ord)
                    .ok_or_else(|| CoblangError::InvalidDomainValue {
                        domain_type: "KeyIndexId",
                        value: key_id.as_u16().to_string(),
                        reason: format!(
                            "alternate key ordinal {ord} out of range (count {})",
                            self.alternate_keys.len()
                        ),
                    })
            })
    }

    /// Encodes `raw_key` according to `key_spec.applies_collation()`, `key_spec.collating_override()`, and `self.collating`.
    ///
    /// # Arguments
    ///
    /// * `key_spec` - Target [`KeySpec`].
    /// * `raw_key` - Raw full key or prefix bytes.
    #[must_use]
    pub fn encode_key_for_spec(&self, key_spec: &KeySpec, raw_key: &[u8]) -> Vec<u8> {
        if !key_spec.applies_collation() {
            match key_spec.numeric_ordering() {
                KeyNumericOrdering::RawBytes => raw_key.to_vec(),
                KeyNumericOrdering::UnsignedLittleEndian => raw_key.iter().rev().copied().collect(),
                KeyNumericOrdering::SignedLittleEndian => {
                    let mut v: Vec<u8> = raw_key.iter().rev().copied().collect();
                    if let Some(msb) = v.first_mut() {
                        *msb ^= 0x80;
                    }
                    v
                }
                KeyNumericOrdering::SignedBigEndian => {
                    let mut v = raw_key.to_vec();
                    if let Some(msb) = v.first_mut() {
                        *msb ^= 0x80;
                    }
                    v
                }
            }
        } else if let Some(override_col) = key_spec.collating_override() {
            override_col.encode_key(raw_key)
        } else {
            self.collating.encode_key(raw_key)
        }
    }

    /// Checks ISO COBOL `OPEN` attribute compatibility (`"39"` check) against `other`.
    ///
    /// # Arguments
    ///
    /// * `other` - Persisted [`IsamSchema`] decoded from `PageId::HEADER`.
    #[must_use]
    pub fn is_compatible_with(&self, other: &Self) -> bool {
        self.record_bounds == other.record_bounds
            && self.primary_key.same_persisted_layout(&other.primary_key)
            && self.alternate_keys.len() == other.alternate_keys.len()
            && self
                .alternate_keys
                .iter()
                .zip(other.alternate_keys.iter())
                .all(|(a, b)| a.same_persisted_layout(b))
            && self.collating.id() == other.collating.id()
    }

    /// Checks relaxed `keycheck=off` compatibility against `physical`, returning the merged
    /// effective [`IsamSchema`] (inheriting declared collation/suppression attributes onto
    /// matched physical keys) and the declared-to-physical alternate [`KeyIndexId`] mapping.
    ///
    /// # Arguments
    ///
    /// * `physical` - Persisted [`IsamSchema`] decoded from `PageId::HEADER`.
    #[must_use]
    pub fn merged_effective_schema(&self, physical: &Self) -> Option<(Self, Vec<KeyIndexId>)> {
        if !self
            .primary_key
            .same_persisted_layout(&physical.primary_key)
        {
            return None;
        }
        let mut merged = physical.clone();
        merged.collating = self.collating.clone();
        merged.primary_key.apply_collation = self.primary_key.apply_collation;
        merged
            .primary_key
            .collating_override
            .clone_from(&self.primary_key.collating_override);
        merged
            .primary_key
            .suppression
            .clone_from(&self.primary_key.suppression);

        let mut remap = Vec::with_capacity(self.alternate_keys.len());
        let mut used = [false; MAX_ALTERNATE_KEYS];
        for decl_alt in &self.alternate_keys {
            let mut matched_ord = None;
            for (phys_ord, phys_alt) in physical.alternate_keys.iter().enumerate() {
                if !used.get(phys_ord).copied().unwrap_or(true)
                    && decl_alt.same_persisted_layout(phys_alt)
                {
                    matched_ord = Some(phys_ord);
                    break;
                }
            }
            let phys_ord = matched_ord?;
            for slot in used.iter_mut().skip(phys_ord).take(1) {
                *slot = true;
            }
            for target_alt in merged.alternate_keys.iter_mut().skip(phys_ord).take(1) {
                target_alt.apply_collation = decl_alt.apply_collation;
                target_alt
                    .collating_override
                    .clone_from(&decl_alt.collating_override);
                target_alt.suppression.clone_from(&decl_alt.suppression);
            }
            let ord_u16 = u16::try_from(phys_ord).unwrap_or(0);
            remap.push(KeyIndexId::from_validated_ordinal(ord_u16));
        }
        Some((merged, remap))
    }

    /// Checks read-only `OPEN INPUT` attribute compatibility against `other`, allowing a subset
    /// of `other`'s alternate keys when `keycheck=off` is active.
    ///
    /// # Arguments
    ///
    /// * `other` - Persisted [`IsamSchema`] decoded from `PageId::HEADER`.
    #[must_use]
    pub fn is_compatible_for_input(&self, other: &Self) -> bool {
        self.collating.id() == other.collating.id() && self.merged_effective_schema(other).is_some()
    }
}

impl PageKind {
    /// Encodes `self` into its 1-byte header tag (`1..=5`).
    #[must_use]
    pub const fn to_tag(self) -> u8 {
        match self {
            Self::FileHeader => 1,
            Self::Free => 2,
            Self::BTreeInternal => 3,
            Self::BTreeLeaf => 4,
            Self::RecordPayload => 5,
        }
    }

    /// Decodes a 1-byte header tag into [`PageKind`].
    ///
    /// # Arguments
    ///
    /// * `tag` - Raw page kind tag byte at offset `10`.
    /// * `path` - File path label for error reporting.
    /// * `page_id` - Page identifier being decoded.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamStorage`] if `tag` is outside `1..=5`.
    pub fn from_tag(tag: u8, path: &str, page_id: PageId) -> Result<Self> {
        match tag {
            1 => Ok(Self::FileHeader),
            2 => Ok(Self::Free),
            3 => Ok(Self::BTreeInternal),
            4 => Ok(Self::BTreeLeaf),
            5 => Ok(Self::RecordPayload),
            other => Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(path),
                page_id: page_id.as_u64(),
                message: format!("unknown page kind tag {other}"),
            }),
        }
    }
}

/// Builds a complete 4096-byte page from `payload` (`<= 4072` bytes) and stamps its CRC32 frame.
///
/// # Arguments
///
/// * `kind` - [`PageKind`] tag for byte `10`.
/// * `page_id` - Expected [`PageId`] stamped at bytes `16..24`.
/// * `payload` - Serialized body bytes copied starting at byte `24`.
#[must_use]
pub fn build_framed_page(kind: PageKind, page_id: PageId, payload: &[u8]) -> [u8; PAGE_SIZE] {
    let mut raw = [0_u8; PAGE_SIZE];
    for (dst, &src) in raw.iter_mut().zip(MAGIC_BYTES.iter()) {
        *dst = src;
    }
    for (dst, &src) in raw
        .iter_mut()
        .skip(8)
        .zip(FORMAT_VERSION.to_le_bytes().iter())
    {
        *dst = src;
    }
    raw[10] = kind.to_tag();
    for (dst, &src) in raw
        .iter_mut()
        .skip(16)
        .zip(page_id.as_u64().to_le_bytes().iter())
    {
        *dst = src;
    }
    for (dst, &src) in raw.iter_mut().skip(FRAME_HEADER_BYTES).zip(payload.iter()) {
        *dst = src;
    }
    let crc = compute_page_crc32(&raw);
    for (dst, &src) in raw.iter_mut().skip(12).zip(crc.to_le_bytes().iter()) {
        *dst = src;
    }
    raw
}
