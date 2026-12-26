//! Cohesive `keys_and_search` submodule for `btree`.

use super::{
    AnyBTreeNode, BTreeInternalNode, BTreeLeafNode, BoundInclusion, INTERNAL_PAYLOAD_CAPACITY,
    INTERNAL_UNDERFLOW_BYTES, LEAF_PAYLOAD_CAPACITY, LEAF_UNDERFLOW_BYTES, LeafDescent, LeafEntry,
    LeafValue, LocatedLeafEntry, MAX_INLINE_VALUE_BYTES, SeparatorKey,
};
use crate::page::{
    KeyIndexId, MAX_KEY_BYTES, PAGE_SIZE, PageId, PageKind, Pager, PayloadReader, SlotIndex,
    build_framed_page,
};
use coblang_common::{CoblangError, Result};
use std::cmp::Ordering;

impl LeafValue {
    /// Returns the serialized byte size of `self` inside a leaf page (`3 + len` or `13`).
    #[must_use]
    pub const fn encoded_byte_len(&self) -> usize {
        match self {
            Self::Inline(bytes) => 3 + bytes.len(),
            Self::Overflow { .. } => 13,
        }
    }
}

impl LeafEntry {
    /// Computes the exact serialized byte footprint of this entry inside a leaf page.
    #[must_use]
    pub const fn encoded_byte_len(&self) -> usize {
        10 + self.key.len() + self.value.encoded_byte_len()
    }
}

impl BTreeLeafNode {
    /// Computes the total serialized byte size of `self.entries`.
    #[must_use]
    pub fn payload_bytes(&self) -> usize {
        self.entries.iter().map(LeafEntry::encoded_byte_len).sum()
    }

    /// Encodes `self` into a CRC32-framed 4096-byte [`PageKind::BTreeLeaf`] buffer.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Identifier of this leaf page.
    #[must_use]
    pub fn encode_page(&self, page_id: PageId) -> [u8; PAGE_SIZE] {
        let mut out = Vec::with_capacity(18 + self.payload_bytes());
        out.extend_from_slice(&PageId::encode_optional(self.prev_leaf).to_le_bytes());
        out.extend_from_slice(&PageId::encode_optional(self.next_leaf).to_le_bytes());
        let count = u16::try_from(self.entries.len()).unwrap_or(0);
        out.extend_from_slice(&count.to_le_bytes());
        for entry in &self.entries {
            let key_len = u16::try_from(entry.key.len()).unwrap_or(0);
            out.extend_from_slice(&key_len.to_le_bytes());
            out.extend_from_slice(&entry.seq.to_le_bytes());
            out.extend_from_slice(&entry.key);
            match &entry.value {
                LeafValue::Inline(bytes) => {
                    out.push(0);
                    let val_len = u16::try_from(bytes.len()).unwrap_or(0);
                    out.extend_from_slice(&val_len.to_le_bytes());
                    out.extend_from_slice(bytes);
                }
                LeafValue::Overflow {
                    total_len,
                    first_page,
                } => {
                    out.push(1);
                    out.extend_from_slice(&total_len.to_le_bytes());
                    out.extend_from_slice(&first_page.as_u64().to_le_bytes());
                }
            }
        }
        build_framed_page(PageKind::BTreeLeaf, page_id, &out)
    }

    /// Decodes a payload-verified [`PageKind::BTreeLeaf`] buffer into [`BTreeLeafNode`].
    ///
    /// # Arguments
    ///
    /// * `raw_page` - Frame/CRC32-verified 4096-byte leaf page buffer.
    /// * `page_id` - Identifier of this leaf page.
    /// * `path` - File path label for corruption diagnostics.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamStorage`] if any entry length, value tag, overflow link, or sort
    /// invariant is corrupted.
    pub fn decode_body(raw_page: &[u8; PAGE_SIZE], page_id: PageId, path: &str) -> Result<Self> {
        let mut rdr = PayloadReader::new(raw_page, path, page_id);
        let prev_leaf = PageId::decode_optional(rdr.read_u64().unwrap_or(0));
        let next_leaf = PageId::decode_optional(rdr.read_u64().unwrap_or(0));
        let count = usize::from(rdr.read_u16().unwrap_or(0));
        let mut entries: Vec<LeafEntry> = Vec::with_capacity(count.min(512));
        for _ in 0..count {
            let key_len = usize::from(rdr.read_u16()?);
            if key_len == 0 || key_len > MAX_KEY_BYTES {
                return Err(CoblangError::IsamStorage {
                    path: std::path::PathBuf::from(path),
                    page_id: page_id.as_u64(),
                    message: format!("corrupted leaf key length {key_len}"),
                });
            }
            let seq = rdr.read_u64()?;
            let key = rdr.read_slice(key_len)?.to_vec();
            let value = match rdr.read_u8()? {
                0 => {
                    let val_len = usize::from(rdr.read_u16()?);
                    if val_len > MAX_INLINE_VALUE_BYTES {
                        return Err(CoblangError::IsamStorage {
                            path: std::path::PathBuf::from(path),
                            page_id: page_id.as_u64(),
                            message: format!("corrupted inline value length {val_len}"),
                        });
                    }
                    LeafValue::Inline(rdr.read_slice(val_len)?.to_vec())
                }
                1 => {
                    let total_len = rdr.read_u32()?;
                    let first_page = PageId::decode_optional(rdr.read_u64()?).ok_or_else(|| {
                        CoblangError::IsamStorage {
                            path: std::path::PathBuf::from(path),
                            page_id: page_id.as_u64(),
                            message: String::from("corrupted overflow value with null page 0"),
                        }
                    })?;
                    LeafValue::Overflow {
                        total_len,
                        first_page,
                    }
                }
                other => {
                    return Err(CoblangError::IsamStorage {
                        path: std::path::PathBuf::from(path),
                        page_id: page_id.as_u64(),
                        message: format!("unknown LeafValue tag {other}"),
                    });
                }
            };
            if let Some(prev) = entries.last()
                && cmp_key_seq(&prev.key, prev.seq, &key, seq).is_ge()
            {
                return Err(CoblangError::IsamStorage {
                    path: std::path::PathBuf::from(path),
                    page_id: page_id.as_u64(),
                    message: String::from("corrupted leaf entries out of strict ascending order"),
                });
            }
            entries.push(LeafEntry { key, seq, value });
        }
        Ok(Self {
            prev_leaf,
            next_leaf,
            entries,
        })
    }
}

impl SeparatorKey {
    /// Serialized byte footprint inside an internal routing page (`18 + key.len()`).
    #[must_use]
    pub const fn encoded_byte_len(&self) -> usize {
        18 + self.key.len()
    }
}

impl BTreeInternalNode {
    /// Computes the serialized separator payload size (`sum(18 + key.len())`).
    #[must_use]
    pub fn payload_bytes(&self) -> usize {
        self.separators
            .iter()
            .map(SeparatorKey::encoded_byte_len)
            .sum()
    }

    /// Encodes `self` into a CRC32-framed 4096-byte [`PageKind::BTreeInternal`] buffer.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Identifier of this internal page.
    #[must_use]
    pub fn encode_page(&self, page_id: PageId) -> [u8; PAGE_SIZE] {
        let mut out = Vec::with_capacity(10 + self.payload_bytes());
        let count = u16::try_from(self.separators.len()).unwrap_or(0);
        out.extend_from_slice(&count.to_le_bytes());
        let first_child = self.children.first().copied().unwrap_or(PageId::HEADER);
        out.extend_from_slice(&first_child.as_u64().to_le_bytes());
        for (sep, right_child) in self.separators.iter().zip(self.children.iter().skip(1)) {
            let key_len = u16::try_from(sep.key.len()).unwrap_or(0);
            out.extend_from_slice(&key_len.to_le_bytes());
            out.extend_from_slice(&sep.seq.to_le_bytes());
            out.extend_from_slice(&right_child.as_u64().to_le_bytes());
            out.extend_from_slice(&sep.key);
        }
        build_framed_page(PageKind::BTreeInternal, page_id, &out)
    }

    /// Decodes a payload-verified [`PageKind::BTreeInternal`] buffer into [`BTreeInternalNode`].
    ///
    /// # Arguments
    ///
    /// * `raw_page` - Frame/CRC32-verified 4096-byte internal page buffer.
    /// * `page_id` - Identifier of this internal page.
    /// * `path` - File path label for corruption diagnostics.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::IsamStorage`] if separator count is zero, child links are zero,
    /// key lengths are invalid, or separators are unsorted.
    pub fn decode_body(raw_page: &[u8; PAGE_SIZE], page_id: PageId, path: &str) -> Result<Self> {
        let mut rdr = PayloadReader::new(raw_page, path, page_id);
        let count = usize::from(rdr.read_u16().unwrap_or(0));
        if count == 0 {
            return Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(path),
                page_id: page_id.as_u64(),
                message: String::from("corrupted internal B+Tree page with 0 separators"),
            });
        }
        let first_child =
            PageId::decode_optional(rdr.read_u64().unwrap_or(0)).ok_or_else(|| {
                CoblangError::IsamStorage {
                    path: std::path::PathBuf::from(path),
                    page_id: page_id.as_u64(),
                    message: String::from("corrupted internal B+Tree page with null first_child"),
                }
            })?;
        let mut children = Vec::with_capacity(count.min(512) + 1);
        let mut separators: Vec<SeparatorKey> = Vec::with_capacity(count.min(512));
        children.push(first_child);
        for _ in 0..count {
            let key_len = usize::from(rdr.read_u16()?);
            if key_len == 0 || key_len > MAX_KEY_BYTES {
                return Err(CoblangError::IsamStorage {
                    path: std::path::PathBuf::from(path),
                    page_id: page_id.as_u64(),
                    message: format!("corrupted internal separator key length {key_len}"),
                });
            }
            let seq = rdr.read_u64()?;
            let right_child = PageId::decode_optional(rdr.read_u64()?).ok_or_else(|| {
                CoblangError::IsamStorage {
                    path: std::path::PathBuf::from(path),
                    page_id: page_id.as_u64(),
                    message: String::from("corrupted internal B+Tree page with null right_child"),
                }
            })?;
            let key = rdr.read_slice(key_len)?.to_vec();
            if let Some(prev) = separators.last()
                && cmp_key_seq(&prev.key, prev.seq, &key, seq).is_ge()
            {
                return Err(CoblangError::IsamStorage {
                    path: std::path::PathBuf::from(path),
                    page_id: page_id.as_u64(),
                    message: String::from("corrupted internal separators out of ascending order"),
                });
            }
            separators.push(SeparatorKey { key, seq });
            children.push(right_child);
        }
        Ok(Self {
            children,
            separators,
        })
    }
}

/// Lexicographically compares composite B+Tree keys `(a_key, a_seq)` vs `(b_key, b_seq)`.
///
/// # Arguments
///
/// * `a_key` - Left collation-encoded key bytes.
/// * `a_seq` - Left FIFO tie-breaker sequence number.
/// * `b_key` - Right collation-encoded key bytes.
/// * `b_seq` - Right FIFO tie-breaker sequence number.
#[must_use]
pub fn cmp_key_seq(a_key: &[u8], a_seq: u64, b_key: &[u8], b_seq: u64) -> Ordering {
    a_key.cmp(b_key).then_with(|| a_seq.cmp(&b_seq))
}

/// Reads and decodes either a [`BTreeInternalNode`] or [`BTreeLeafNode`] at `page_id`.
///
/// # Arguments
///
/// * `pager` - Active [`Pager`].
/// * `page_id` - Target B+Tree node page identifier.
///
/// # Errors
///
/// Returns `CoblangError::IsamStorage` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
pub(super) fn read_btree_node(pager: &mut Pager, page_id: PageId) -> Result<AnyBTreeNode> {
    let (kind, raw) = pager.read_any_verified_page(page_id)?;
    let path_ref = pager.path_label();
    match kind {
        PageKind::BTreeInternal => {
            let node = BTreeInternalNode::decode_body(&raw, page_id, path_ref)?;
            Ok(AnyBTreeNode::Internal(node))
        }
        PageKind::BTreeLeaf => {
            let node = BTreeLeafNode::decode_body(&raw, page_id, path_ref)?;
            Ok(AnyBTreeNode::Leaf(node))
        }
        PageKind::FileHeader | PageKind::Free | PageKind::RecordPayload => {
            Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(path_ref),
                page_id: page_id.as_u64(),
                message: format!("expected B+Tree node page, found {kind:?}"),
            })
        }
    }
}

/// Reads and decodes a [`BTreeLeafNode`] at `page_id`.
///
/// # Arguments
///
/// * `pager` - Active [`Pager`].
/// * `page_id` - Target leaf [`PageId`].
///
/// # Errors
///
/// Returns `CoblangError` if `read_verified_page` or a downstream fallible operation fails.
pub(super) fn read_leaf_node(pager: &mut Pager, page_id: PageId) -> Result<BTreeLeafNode> {
    let raw = pager.read_verified_page(page_id, PageKind::BTreeLeaf)?;
    BTreeLeafNode::decode_body(&raw, page_id, pager.path_label())
}

/// Reads and decodes a [`BTreeInternalNode`] at `page_id`.
///
/// # Arguments
///
/// * `pager` - Active [`Pager`].
/// * `page_id` - Target internal [`PageId`].
///
/// # Errors
///
/// Returns `CoblangError` if `read_verified_page` or a downstream fallible operation fails.
pub(super) fn read_internal_node(pager: &mut Pager, page_id: PageId) -> Result<BTreeInternalNode> {
    let raw = pager.read_verified_page(page_id, PageKind::BTreeInternal)?;
    BTreeInternalNode::decode_body(&raw, page_id, pager.path_label())
}

/// Descends from `root_id` to the leaf covering `(target_key, target_seq)` in $O(\log N)$ page reads.
///
/// # Arguments
///
/// * `pager` - Active [`Pager`].
/// * `root_id` - Non-null root [`PageId`].
/// * `target_key` - Search key or prefix bytes.
/// * `target_seq` - Search FIFO sequence number.
///
/// # Errors
///
/// Returns `CoblangError::IsamStorage` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
pub(super) fn locate_leaf(
    pager: &mut Pager,
    root_id: PageId,
    target_key: &[u8],
    target_seq: u64,
) -> Result<LeafDescent> {
    let max_depth = pager.header().total_pages;
    let mut path = Vec::new();
    let mut cur_id = root_id;
    let mut depth = 0_u64;
    loop {
        depth += 1;
        if depth > max_depth {
            return Err(CoblangError::IsamStorage {
                path: std::path::PathBuf::from(pager.path_label()),
                page_id: cur_id.as_u64(),
                message: String::from("cycle detected in B+Tree internal routing pages"),
            });
        }
        match read_btree_node(pager, cur_id)? {
            AnyBTreeNode::Leaf(leaf) => {
                return Ok(LeafDescent {
                    path,
                    leaf_id: cur_id,
                    leaf,
                });
            }
            AnyBTreeNode::Internal(internal) => {
                let child_idx = internal.separators.partition_point(|sep| {
                    cmp_key_seq(&sep.key, sep.seq, target_key, target_seq).is_le()
                });
                let next_id = internal
                    .children
                    .get(child_idx)
                    .copied()
                    .unwrap_or(PageId::HEADER);
                path.push((cur_id, child_idx));
                cur_id = next_id;
            }
        }
    }
}

/// Probes the smallest entry `>=` (`Inclusive`) or `>` (`Exclusive`) `(target_key, target_seq)`.
///
/// # Arguments
///
/// * `pager` - Active [`Pager`].
/// * `key_id` - Target B+Tree selector.
/// * `target_key` - Lower-bound key or prefix bytes.
/// * `target_seq` - Lower-bound sequence number.
/// * `inclusion` - [`BoundInclusion::Inclusive`] (`>=`) or [`BoundInclusion::Exclusive`] (`>`).
///
/// # Errors
///
/// Returns `CoblangError::IsamStorage` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
pub(super) fn seek_lower_bound(
    pager: &mut Pager,
    key_id: KeyIndexId,
    target_key: &[u8],
    target_seq: u64,
    inclusion: BoundInclusion,
) -> Result<Option<LocatedLeafEntry>> {
    let Some(root_id) = pager.header().tree_root(key_id) else {
        return Ok(None);
    };
    let LeafDescent { leaf_id, leaf, .. } = locate_leaf(pager, root_id, target_key, target_seq)?;
    let idx = leaf.entries.partition_point(|e| {
        let ord = cmp_key_seq(&e.key, e.seq, target_key, target_seq);
        match inclusion {
            BoundInclusion::Inclusive => ord.is_lt(),
            BoundInclusion::Exclusive => ord.is_le(),
        }
    });
    if let Some(entry) = leaf.entries.get(idx) {
        let slot = SlotIndex::new(u16::try_from(idx).unwrap_or(0));
        return Ok(Some(LocatedLeafEntry {
            leaf_id,
            slot,
            entry: entry.clone(),
        }));
    }
    let Some(next_id) = leaf.next_leaf else {
        return Ok(None);
    };
    let next_leaf = read_leaf_node(pager, next_id)?;
    let first = next_leaf
        .entries
        .first()
        .ok_or_else(|| CoblangError::IsamStorage {
            path: std::path::PathBuf::from(pager.path_label()),
            page_id: next_id.as_u64(),
            message: String::from("corrupted empty non-root leaf on next_leaf chain"),
        })?;
    Ok(Some(LocatedLeafEntry {
        leaf_id: next_id,
        slot: SlotIndex::ZERO,
        entry: first.clone(),
    }))
}

/// Probes the greatest entry `<=` (`Inclusive`) or `<` (`Exclusive`) `(target_key, target_seq)`.
///
/// # Arguments
///
/// * `pager` - Active [`Pager`].
/// * `key_id` - Target B+Tree selector.
/// * `target_key` - Upper-bound key or prefix bytes.
/// * `target_seq` - Upper-bound sequence number.
/// * `inclusion` - [`BoundInclusion::Inclusive`] (`<=`) or [`BoundInclusion::Exclusive`] (`<`).
///
/// # Errors
///
/// Returns `CoblangError::IsamStorage` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
pub(super) fn seek_upper_bound(
    pager: &mut Pager,
    key_id: KeyIndexId,
    target_key: &[u8],
    target_seq: u64,
    inclusion: BoundInclusion,
) -> Result<Option<LocatedLeafEntry>> {
    let Some(root_id) = pager.header().tree_root(key_id) else {
        return Ok(None);
    };
    let LeafDescent { leaf_id, leaf, .. } = locate_leaf(pager, root_id, target_key, target_seq)?;
    let idx = leaf.entries.partition_point(|e| {
        let ord = cmp_key_seq(&e.key, e.seq, target_key, target_seq);
        match inclusion {
            BoundInclusion::Inclusive => ord.is_le(),
            BoundInclusion::Exclusive => ord.is_lt(),
        }
    });
    if let Some(prev_idx) = idx.checked_sub(1) {
        let entry = leaf.entries.get(prev_idx).cloned().unwrap_or(LeafEntry {
            key: Vec::new(),
            seq: 0,
            value: LeafValue::Inline(Vec::new()),
        });
        let slot = SlotIndex::new(u16::try_from(prev_idx).unwrap_or(0));
        return Ok(Some(LocatedLeafEntry {
            leaf_id,
            slot,
            entry,
        }));
    }
    let Some(prev_id) = leaf.prev_leaf else {
        return Ok(None);
    };
    let prev_leaf = read_leaf_node(pager, prev_id)?;
    let last_idx =
        prev_leaf
            .entries
            .len()
            .checked_sub(1)
            .ok_or_else(|| CoblangError::IsamStorage {
                path: std::path::PathBuf::from(pager.path_label()),
                page_id: prev_id.as_u64(),
                message: String::from("corrupted empty non-root leaf on prev_leaf chain"),
            })?;
    let last = prev_leaf
        .entries
        .get(last_idx)
        .cloned()
        .unwrap_or(LeafEntry {
            key: Vec::new(),
            seq: 0,
            value: LeafValue::Inline(Vec::new()),
        });
    Ok(Some(LocatedLeafEntry {
        leaf_id: prev_id,
        slot: SlotIndex::new(u16::try_from(last_idx).unwrap_or(0)),
        entry: last,
    }))
}

/// Steps one entry forward in $O(1)$ using doubly-linked `next_leaf` pointers.
///
/// # Arguments
///
/// * `pager` - Active [`Pager`].
/// * `leaf_id` - Current leaf [`PageId`].
/// * `slot` - Current [`SlotIndex`] within `leaf_id`.
///
/// # Errors
///
/// Returns `CoblangError::IsamStorage` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
pub(super) fn step_leaf_next(
    pager: &mut Pager,
    leaf_id: PageId,
    slot: SlotIndex,
) -> Result<Option<LocatedLeafEntry>> {
    let leaf = read_leaf_node(pager, leaf_id)?;
    let next_idx = slot.as_usize() + 1;
    if let Some(entry) = leaf.entries.get(next_idx) {
        return Ok(Some(LocatedLeafEntry {
            leaf_id,
            slot: SlotIndex::new(u16::try_from(next_idx).unwrap_or(0)),
            entry: entry.clone(),
        }));
    }
    let Some(next_id) = leaf.next_leaf else {
        return Ok(None);
    };
    let next_leaf = read_leaf_node(pager, next_id)?;
    let first = next_leaf
        .entries
        .first()
        .ok_or_else(|| CoblangError::IsamStorage {
            path: std::path::PathBuf::from(pager.path_label()),
            page_id: next_id.as_u64(),
            message: String::from("corrupted empty leaf encountered during READ NEXT"),
        })?;
    Ok(Some(LocatedLeafEntry {
        leaf_id: next_id,
        slot: SlotIndex::ZERO,
        entry: first.clone(),
    }))
}

/// Steps one entry backward in $O(1)$ using doubly-linked `prev_leaf` pointers.
///
/// # Arguments
///
/// * `pager` - Active [`Pager`].
/// * `leaf_id` - Current leaf [`PageId`].
/// * `slot` - Current [`SlotIndex`] within `leaf_id`.
///
/// # Errors
///
/// Returns `CoblangError::IsamStorage` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
pub(super) fn step_leaf_prev(
    pager: &mut Pager,
    leaf_id: PageId,
    slot: SlotIndex,
) -> Result<Option<LocatedLeafEntry>> {
    let leaf = read_leaf_node(pager, leaf_id)?;
    if let Some(prev_idx) = slot.as_usize().checked_sub(1) {
        let entry = leaf.entries.get(prev_idx).cloned().unwrap_or(LeafEntry {
            key: Vec::new(),
            seq: 0,
            value: LeafValue::Inline(Vec::new()),
        });
        return Ok(Some(LocatedLeafEntry {
            leaf_id,
            slot: SlotIndex::new(u16::try_from(prev_idx).unwrap_or(0)),
            entry,
        }));
    }
    let Some(prev_id) = leaf.prev_leaf else {
        return Ok(None);
    };
    let prev_leaf = read_leaf_node(pager, prev_id)?;
    let last_idx =
        prev_leaf
            .entries
            .len()
            .checked_sub(1)
            .ok_or_else(|| CoblangError::IsamStorage {
                path: std::path::PathBuf::from(pager.path_label()),
                page_id: prev_id.as_u64(),
                message: String::from("corrupted empty leaf encountered during READ PREVIOUS"),
            })?;
    let last = prev_leaf
        .entries
        .get(last_idx)
        .cloned()
        .unwrap_or(LeafEntry {
            key: Vec::new(),
            seq: 0,
            value: LeafValue::Inline(Vec::new()),
        });
    Ok(Some(LocatedLeafEntry {
        leaf_id: prev_id,
        slot: SlotIndex::new(u16::try_from(last_idx).unwrap_or(0)),
        entry: last,
    }))
}

/// Materializes a [`LeafValue`] into owned bytes, resolving any overflow chain.
///
/// # Arguments
///
/// * `pager` - Active [`Pager`].
/// * `value` - Inline or overflow leaf value.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
pub(super) fn resolve_leaf_value(pager: &mut Pager, value: &LeafValue) -> Result<Vec<u8>> {
    match value {
        LeafValue::Inline(bytes) => Ok(bytes.clone()),
        LeafValue::Overflow {
            total_len,
            first_page,
        } => pager.read_overflow_chain(*first_page, *total_len),
    }
}

/// Packs `payload` into [`LeafValue::Inline`] or allocates an overflow [`PageKind::RecordPayload`] chain.
///
/// # Arguments
///
/// * `pager` - Active [`Pager`].
/// * `payload` - Serialized leaf value bytes.
///
/// # Errors
///
/// Returns `CoblangError` if `write_overflow_chain` or a downstream fallible operation fails.
pub(super) fn build_leaf_value(pager: &mut Pager, payload: Vec<u8>) -> Result<LeafValue> {
    if payload.len() <= MAX_INLINE_VALUE_BYTES {
        return Ok(LeafValue::Inline(payload));
    }
    let total_len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    let first_page = pager.write_overflow_chain(&payload)?;
    Ok(LeafValue::Overflow {
        total_len,
        first_page,
    })
}

/// Chooses the byte-balanced split index `k` in `1..entries.len()` minimizing `|left_bytes - right_bytes|`.
///
/// Because `MAX_KEY_BYTES + MAX_INLINE_VALUE_BYTES + 13 == 1293` and `total <= 4054 + 1293`, the
/// minimum-difference split point mathematically satisfies `max(left, right) <= 3320 <= 4054`.
///
/// # Arguments
///
/// * `entries` - Overflowing leaf entry vector (`>= 4` entries).
pub(super) fn choose_leaf_split_index(entries: &[LeafEntry]) -> usize {
    let total: usize = entries.iter().map(LeafEntry::encoded_byte_len).sum();
    let mut left_sum = 0_usize;
    let mut best_idx = 1_usize;
    let mut best_diff = usize::MAX;
    for (i, entry) in entries.iter().enumerate() {
        if i > 0 {
            let right_sum = total.saturating_sub(left_sum);
            let diff = left_sum.abs_diff(right_sum);
            if diff < best_diff {
                best_diff = diff;
                best_idx = i;
            }
        }
        left_sum = left_sum.saturating_add(entry.encoded_byte_len());
    }
    best_idx
}

/// Inserts or replaces `(key, seq) -> raw_payload` inside `key_id`'s B+Tree, splitting nodes as needed.
///
/// # Arguments
///
/// * `pager` - Active transactional [`Pager`].
/// * `key_id` - Target B+Tree selector.
/// * `key` - Collation-encoded key bytes (`1..=512`).
/// * `seq` - `0` for `Unique` indices or monotonic FIFO sequence number.
/// * `raw_payload` - Value bytes to associate with `(key, seq)`.
/// * `epoch` - Mutable tree generation counter incremented on structural/entry mutation.
///
/// # Errors
///
/// Returns `CoblangError` if `build_leaf_value`, `alloc_page` or a downstream fallible operation fails.
pub(super) fn btree_upsert(
    pager: &mut Pager,
    key_id: KeyIndexId,
    key: Vec<u8>,
    seq: u64,
    raw_payload: Vec<u8>,
    epoch: &mut u64,
) -> Result<()> {
    *epoch = epoch.wrapping_add(1);
    let value = build_leaf_value(pager, raw_payload)?;
    let new_entry = LeafEntry { key, seq, value };

    let Some(root_id) = pager.header().tree_root(key_id) else {
        let leaf_id = pager.alloc_page()?;
        let root_leaf = BTreeLeafNode {
            prev_leaf: None,
            next_leaf: None,
            entries: vec![new_entry],
        };
        pager.stage_raw_page(leaf_id, root_leaf.encode_page(leaf_id));
        pager.header_mut().set_tree_root(key_id, Some(leaf_id));
        return Ok(());
    };

    let LeafDescent {
        path,
        leaf_id,
        mut leaf,
    } = locate_leaf(pager, root_id, &new_entry.key, new_entry.seq)?;
    match leaf
        .entries
        .binary_search_by(|e| cmp_key_seq(&e.key, e.seq, &new_entry.key, new_entry.seq))
    {
        Ok(existing_idx) => {
            if let Some(LeafValue::Overflow { first_page, .. }) =
                leaf.entries.get(existing_idx).map(|e| &e.value)
            {
                pager.free_overflow_chain(*first_page)?;
            }
            let _ignored = leaf
                .entries
                .get_mut(existing_idx)
                .map(|slot| *slot = new_entry);
        }
        Err(insert_idx) => {
            leaf.entries.insert(insert_idx, new_entry);
        }
    }

    if leaf.payload_bytes() <= LEAF_PAYLOAD_CAPACITY {
        pager.stage_raw_page(leaf_id, leaf.encode_page(leaf_id));
        return Ok(());
    }

    let split_idx = choose_leaf_split_index(&leaf.entries);
    let right_entries = leaf.entries.split_off(split_idx);
    let first_right = right_entries.first().cloned().unwrap_or(LeafEntry {
        key: Vec::new(),
        seq: 0,
        value: LeafValue::Inline(Vec::new()),
    });
    let promoted_sep = SeparatorKey {
        key: first_right.key,
        seq: first_right.seq,
    };

    let right_id = pager.alloc_page()?;
    let old_next = leaf.next_leaf;
    leaf.next_leaf = Some(right_id);
    let right_leaf = BTreeLeafNode {
        prev_leaf: Some(leaf_id),
        next_leaf: old_next,
        entries: right_entries,
    };
    if let Some(after_id) = old_next {
        let mut after_leaf = read_leaf_node(pager, after_id)?;
        after_leaf.prev_leaf = Some(right_id);
        pager.stage_raw_page(after_id, after_leaf.encode_page(after_id));
    }
    pager.stage_raw_page(leaf_id, leaf.encode_page(leaf_id));
    pager.stage_raw_page(right_id, right_leaf.encode_page(right_id));

    propagate_split_upward(pager, key_id, root_id, path, promoted_sep, right_id)
}

/// Inserts `(promoted_sep, right_id)` into internal ancestors along `path`, splitting up to a new root if needed.
///
/// # Arguments
///
/// * `pager` - Active transactional [`Pager`].
/// * `key_id` - Target B+Tree selector.
/// * `root_id` - Previous root [`PageId`].
/// * `path` - Ancestor `(internal_id, child_slot)` stack from root down to split leaf's parent.
/// * `promoted_sep` - Separator key promoted from the child split.
/// * `right_id` - Newly allocated right child [`PageId`].
///
/// # Errors
///
/// Returns `CoblangError` if `read_internal_node`, `alloc_page` or a downstream fallible operation fails.
pub(super) fn propagate_split_upward(
    pager: &mut Pager,
    key_id: KeyIndexId,
    root_id: PageId,
    path: Vec<(PageId, usize)>,
    mut promoted_sep: SeparatorKey,
    mut right_id: PageId,
) -> Result<()> {
    for (parent_id, child_idx) in path.into_iter().rev() {
        let mut parent = read_internal_node(pager, parent_id)?;
        parent.separators.insert(child_idx, promoted_sep);
        parent.children.insert(child_idx + 1, right_id);
        if parent.payload_bytes() <= INTERNAL_PAYLOAD_CAPACITY {
            pager.stage_raw_page(parent_id, parent.encode_page(parent_id));
            return Ok(());
        }
        let mid = parent.separators.len() / 2;
        let right_seps = parent.separators.split_off(mid + 1);
        let up_sep = parent.separators.pop().unwrap_or(SeparatorKey {
            key: Vec::new(),
            seq: 0,
        });
        let right_children = parent.children.split_off(mid + 1);
        let new_right_internal_id = pager.alloc_page()?;
        let right_internal = BTreeInternalNode {
            children: right_children,
            separators: right_seps,
        };
        pager.stage_raw_page(parent_id, parent.encode_page(parent_id));
        pager.stage_raw_page(
            new_right_internal_id,
            right_internal.encode_page(new_right_internal_id),
        );
        promoted_sep = up_sep;
        right_id = new_right_internal_id;
    }

    let new_root_id = pager.alloc_page()?;
    let new_root = BTreeInternalNode {
        children: vec![root_id, right_id],
        separators: vec![promoted_sep],
    };
    pager.stage_raw_page(new_root_id, new_root.encode_page(new_root_id));
    pager.header_mut().set_tree_root(key_id, Some(new_root_id));
    Ok(())
}

/// Removes `(target_key, target_seq)` from `key_id`'s B+Tree, rebalancing and reclaiming freed pages.
///
/// Returns `Ok(Some(resolved_payload_bytes))` when found and removed, or `Ok(None)` when absent.
///
/// # Arguments
///
/// * `pager` - Active transactional [`Pager`].
/// * `key_id` - Target B+Tree selector.
/// * `target_key` - Exact collation-encoded key bytes.
/// * `target_seq` - Exact FIFO sequence number (`0` for `Unique` indices).
/// * `epoch` - Mutable tree generation counter incremented when removed.
///
/// # Errors
///
/// Returns `CoblangError` if `locate_leaf`, `resolve_leaf_value` or a downstream fallible operation fails.
pub(super) fn btree_remove(
    pager: &mut Pager,
    key_id: KeyIndexId,
    target_key: &[u8],
    target_seq: u64,
    epoch: &mut u64,
) -> Result<Option<Vec<u8>>> {
    let Some(root_id) = pager.header().tree_root(key_id) else {
        return Ok(None);
    };
    let LeafDescent {
        mut path,
        leaf_id,
        mut leaf,
    } = locate_leaf(pager, root_id, target_key, target_seq)?;
    let Ok(found_idx) = leaf
        .entries
        .binary_search_by(|e| cmp_key_seq(&e.key, e.seq, target_key, target_seq))
    else {
        return Ok(None);
    };
    *epoch = epoch.wrapping_add(1);
    let removed = leaf.entries.remove(found_idx);
    let removed_bytes = resolve_leaf_value(pager, &removed.value)?;
    if let LeafValue::Overflow { first_page, .. } = removed.value {
        pager.free_overflow_chain(first_page)?;
    }

    let Some((parent_id, child_idx)) = path.pop() else {
        if leaf.entries.is_empty() {
            pager.free_page(leaf_id);
            pager.header_mut().set_tree_root(key_id, None);
        } else {
            pager.stage_raw_page(leaf_id, leaf.encode_page(leaf_id));
        }
        return Ok(Some(removed_bytes));
    };

    if leaf.payload_bytes() >= LEAF_UNDERFLOW_BYTES {
        pager.stage_raw_page(leaf_id, leaf.encode_page(leaf_id));
        return Ok(Some(removed_bytes));
    }

    rebalance_leaf_underflow(pager, key_id, path, (parent_id, child_idx), (leaf_id, leaf))?;
    Ok(Some(removed_bytes))
}

/// Merges or borrows entries from an adjacent leaf sibling when `leaf` drops below [`LEAF_UNDERFLOW_BYTES`].
///
/// # Arguments
///
/// * `pager` - Active transactional [`Pager`].
/// * `key_id` - Target B+Tree selector.
/// * `path` - Ancestor `(page_id, child_idx)` stack above `parent_slot`.
/// * `parent_slot` - `(parent_id, child_idx)` pointing to `leaf_pair`.
/// * `leaf_pair` - `(leaf_id, leaf)` of the underfull leaf node.
///
/// # Errors
///
/// Returns `CoblangError` if `read_internal_node`, `read_leaf_node` or a downstream fallible operation fails.
pub(super) fn rebalance_leaf_underflow(
    pager: &mut Pager,
    key_id: KeyIndexId,
    path: Vec<(PageId, usize)>,
    parent_slot: (PageId, usize),
    leaf_pair: (PageId, BTreeLeafNode),
) -> Result<()> {
    let (parent_id, child_idx) = parent_slot;
    let (leaf_id, leaf) = leaf_pair;
    let mut parent = read_internal_node(pager, parent_id)?;
    let (sep_idx, left_id, mut left_leaf, right_id, mut right_leaf) = if child_idx > 0 {
        let sib_id = parent
            .children
            .get(child_idx - 1)
            .copied()
            .unwrap_or(PageId::HEADER);
        let sib = read_leaf_node(pager, sib_id)?;
        (child_idx - 1, sib_id, sib, leaf_id, leaf)
    } else {
        let sib_id = parent.children.get(1).copied().unwrap_or(PageId::HEADER);
        let sib = read_leaf_node(pager, sib_id)?;
        (0, leaf_id, leaf, sib_id, sib)
    };

    if left_leaf.payload_bytes() + right_leaf.payload_bytes() <= LEAF_PAYLOAD_CAPACITY {
        left_leaf.entries.append(&mut right_leaf.entries);
        left_leaf.next_leaf = right_leaf.next_leaf;
        if let Some(after_id) = right_leaf.next_leaf {
            let mut after = read_leaf_node(pager, after_id)?;
            after.prev_leaf = Some(left_id);
            pager.stage_raw_page(after_id, after.encode_page(after_id));
        }
        pager.stage_raw_page(left_id, left_leaf.encode_page(left_id));
        pager.free_page(right_id);
        parent.separators.remove(sep_idx);
        parent.children.remove(sep_idx + 1);
        rebalance_internal_upward(pager, key_id, path, parent_id, parent)?;
    } else if child_idx > 0 {
        let borrowed = left_leaf.entries.remove(left_leaf.entries.len() - 1);
        let new_sep = SeparatorKey {
            key: borrowed.key.clone(),
            seq: borrowed.seq,
        };
        right_leaf.entries.insert(0, borrowed);
        let _ignored = parent.separators.get_mut(sep_idx).map(|s| *s = new_sep);
        pager.stage_raw_page(left_id, left_leaf.encode_page(left_id));
        pager.stage_raw_page(right_id, right_leaf.encode_page(right_id));
        pager.stage_raw_page(parent_id, parent.encode_page(parent_id));
    } else {
        let borrowed = right_leaf.entries.remove(0);
        left_leaf.entries.push(borrowed);
        for first_right in right_leaf.entries.iter().take(1) {
            let new_sep = SeparatorKey {
                key: first_right.key.clone(),
                seq: first_right.seq,
            };
            let _ignored = parent.separators.get_mut(sep_idx).map(|s| *s = new_sep);
        }
        pager.stage_raw_page(left_id, left_leaf.encode_page(left_id));
        pager.stage_raw_page(right_id, right_leaf.encode_page(right_id));
        pager.stage_raw_page(parent_id, parent.encode_page(parent_id));
    }

    Ok(())
}

/// Iteratively rebalances internal ancestors after a child merge removes a separator from `node`.
///
/// # Arguments
///
/// * `pager` - Active transactional [`Pager`].
/// * `key_id` - Target B+Tree selector.
/// * `path` - Remaining `(ancestor_id, child_idx)` stack above `node_id`.
/// * `node_id` - Identifier of `node`.
/// * `node` - Modified [`BTreeInternalNode`].
///
/// # Errors
///
/// Returns `CoblangError` if `read_internal_node` or a downstream fallible operation fails.
pub(super) fn rebalance_internal_upward(
    pager: &mut Pager,
    key_id: KeyIndexId,
    mut path: Vec<(PageId, usize)>,
    mut node_id: PageId,
    mut node: BTreeInternalNode,
) -> Result<()> {
    loop {
        let Some((grand_id, child_idx)) = path.pop() else {
            if node.separators.is_empty() {
                let sole_child = node.children.first().copied().unwrap_or(PageId::HEADER);
                pager.free_page(node_id);
                pager.header_mut().set_tree_root(key_id, Some(sole_child));
            } else {
                pager.stage_raw_page(node_id, node.encode_page(node_id));
            }
            return Ok(());
        };

        if node.payload_bytes() >= INTERNAL_UNDERFLOW_BYTES {
            pager.stage_raw_page(node_id, node.encode_page(node_id));
            return Ok(());
        }

        let mut grand = read_internal_node(pager, grand_id)?;
        let (sep_idx, left_id, mut left_int, right_id, mut right_int) = if child_idx > 0 {
            let sib_id = grand
                .children
                .get(child_idx - 1)
                .copied()
                .unwrap_or(PageId::HEADER);
            let sib = read_internal_node(pager, sib_id)?;
            (child_idx - 1, sib_id, sib, node_id, node)
        } else {
            let sib_id = grand.children.get(1).copied().unwrap_or(PageId::HEADER);
            let sib = read_internal_node(pager, sib_id)?;
            (0, node_id, node, sib_id, sib)
        };

        let pivot = grand
            .separators
            .get(sep_idx)
            .cloned()
            .unwrap_or(SeparatorKey {
                key: Vec::new(),
                seq: 0,
            });
        let merged_bytes =
            left_int.payload_bytes() + pivot.encoded_byte_len() + right_int.payload_bytes();

        if merged_bytes <= INTERNAL_PAYLOAD_CAPACITY {
            left_int.separators.push(pivot);
            left_int.separators.append(&mut right_int.separators);
            left_int.children.append(&mut right_int.children);
            pager.stage_raw_page(left_id, left_int.encode_page(left_id));
            pager.free_page(right_id);
            grand.separators.remove(sep_idx);
            grand.children.remove(sep_idx + 1);
            node_id = grand_id;
            node = grand;
        } else {
            let up_sep = if child_idx > 0 {
                let promoted = left_int.separators.pop().unwrap_or(SeparatorKey {
                    key: Vec::new(),
                    seq: 0,
                });
                let moved_child = left_int.children.pop().unwrap_or(PageId::HEADER);
                right_int.separators.insert(0, pivot);
                right_int.children.insert(0, moved_child);
                promoted
            } else {
                let promoted = right_int.separators.remove(0);
                let moved_child = right_int.children.remove(0);
                left_int.separators.push(pivot);
                left_int.children.push(moved_child);
                promoted
            };
            let _ignored = grand.separators.get_mut(sep_idx).map(|s| *s = up_sep);
            pager.stage_raw_page(left_id, left_int.encode_page(left_id));
            pager.stage_raw_page(right_id, right_int.encode_page(right_id));
            pager.stage_raw_page(grand_id, grand.encode_page(grand_id));
            return Ok(());
        }
    }
}
