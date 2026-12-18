//! Bounded-memory `SortSession` supporting in-memory sort, k-way external spill-file merge
//! when exceeding `COB_SORT_MEMORY`, pre-sorted `MERGE` streams, and `SORT-RETURN` early abort.

use core::cmp::Ordering;
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use coblang_common::{CoblangError, Result};

use crate::alphabet::AlphabetTable;
use crate::comparator::{
    CompositeKeyFastPrefix, FastPrefixValidity, PrimaryKeyFastPrefix, SortComparator,
};

/// Initial contiguous byte capacity (`64 KiB`) reserved when a [`RecordArena`] receives its first record.
const INITIAL_ARENA_CAPACITY_BYTES: usize = 64 * 1024;

/// Bounded growth increment (`256 KiB`) when expanding [`RecordArena::payload_bytes`] to avoid `2x` RSS overshoot.
const ARENA_PAYLOAD_STEP_BYTES: usize = 256 * 1024;

/// Initial entry capacity (`2,048` entries = `40 KiB`) reserved when a [`RecordArena`] receives its first record.
const INITIAL_ARENA_ENTRIES: usize = 2048;

/// Bounded growth increment (`8,192` entries = `160 KiB`) when expanding [`RecordArena::entries`].
const ARENA_ENTRIES_STEP: usize = 8192;

/// Bit `31` flag in [`ArenaRecordEntry::byte_len_and_valid`] indicating [`FastPrefixValidity::Valid`].
const ENTRY_PREFIX_VALID_BIT: u32 = 1 << 31;

/// Mask (`bits 0..31`) extracting `byte_len` (`<= 64 MiB`) from [`ArenaRecordEntry::byte_len_and_valid`].
const ENTRY_BYTE_LEN_MASK: u32 = !ENTRY_PREFIX_VALID_BIT;

/// Compact 20-byte L1-cache-resident index entry referencing one record inside [`RecordArena`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArenaRecordEntry {
    /// Upper 32 bits of big-endian packed primary key prefix (`!raw` when `Descending`).
    pub key_prefix_hi: u32,
    /// Lower 32 bits of big-endian packed primary key prefix (`!raw` when `Descending`).
    pub key_prefix_lo: u32,
    /// Zero-based starting byte offset inside `payload_bytes`.
    pub byte_offset: u32,
    /// Record length in bytes (`bits 0..31`) OR-ed with [`ENTRY_PREFIX_VALID_BIT`] in bit `31`.
    byte_len_and_valid: u32,
    /// Zero-based arrival ordinal preserving `WITH DUPLICATES IN ORDER` stability.
    pub seq_order: u32,
}

impl ArenaRecordEntry {
    /// Constructs a compact 20-byte [`ArenaRecordEntry`].
    ///
    /// # Arguments
    ///
    /// * `byte_offset` - Starting byte offset inside `payload_bytes`.
    /// * `byte_len` - Record payload byte length (`<= 64 MiB`).
    /// * `seq_order` - Arrival ordinal (`0..`).
    /// * `prefix_validity` - Whether `key_prefix_be` is valid for fast comparison.
    /// * `key_prefix_be` - Big-endian primary key prefix (`!raw` when `Descending`).
    #[must_use]
    pub const fn new(
        byte_offset: u32,
        byte_len: u32,
        seq_order: u32,
        prefix_validity: FastPrefixValidity,
        key_prefix_be: u64,
    ) -> Self {
        let valid_bit = match prefix_validity {
            FastPrefixValidity::Valid => ENTRY_PREFIX_VALID_BIT,
            FastPrefixValidity::Fallback => 0,
        };
        Self {
            key_prefix_hi: (key_prefix_be >> 32) as u32,
            key_prefix_lo: (key_prefix_be & 0xFFFF_FFFF) as u32,
            byte_offset,
            byte_len_and_valid: (byte_len & ENTRY_BYTE_LEN_MASK) | valid_bit,
            seq_order,
        }
    }

    /// Returns the unpacked record length in bytes.
    #[must_use]
    pub const fn byte_len(self) -> u32 {
        self.byte_len_and_valid & ENTRY_BYTE_LEN_MASK
    }

    /// Returns [`FastPrefixValidity::Valid`] when [`Self::key_prefix_be`] can short-circuit comparisons.
    #[must_use]
    pub const fn prefix_validity(self) -> FastPrefixValidity {
        if (self.byte_len_and_valid & ENTRY_PREFIX_VALID_BIT) != 0 {
            FastPrefixValidity::Valid
        } else {
            FastPrefixValidity::Fallback
        }
    }

    /// Reconstructs the 64-bit big-endian packed primary key prefix.
    #[must_use]
    pub const fn key_prefix_be(self) -> u64 {
        ((self.key_prefix_hi as u64) << 32) | (self.key_prefix_lo as u64)
    }
}

/// Contiguous byte-arena storing variable- or fixed-length `SORT` records without per-record `Vec<u8>` heap allocations.
#[derive(Debug, Default)]
pub struct RecordArena {
    /// Single contiguous backing slab holding concatenated record payloads.
    payload_bytes: Vec<u8>,
    /// Per-record offset, length, arrival sequence, and upper 64-bit key-prefix metadata entries.
    entries: Vec<ArenaRecordEntry>,
    /// Optional lower 64-bit composite key-prefix words indexed by `ArenaRecordEntry::seq_order`.
    secondary_prefixes: Vec<u64>,
    /// `true` when records were ingested via [`Self::push_record_composite`].
    used_composite_prefix: bool,
}

impl RecordArena {
    /// Constructs an empty [`RecordArena`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            payload_bytes: Vec::new(),
            entries: Vec::new(),
            secondary_prefixes: Vec::new(),
            used_composite_prefix: false,
        }
    }

    /// Returns `true` when no records are currently stored in the arena.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the number of records stored in the arena.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns the total concatenated payload byte count currently stored in the arena.
    #[must_use]
    pub const fn payload_len(&self) -> usize {
        self.payload_bytes.len()
    }

    /// Clears all entries and payload bytes while retaining backing heap capacity for reuse.
    pub fn clear(&mut self) {
        self.payload_bytes.clear();
        self.entries.clear();
        self.secondary_prefixes.clear();
        self.used_composite_prefix = false;
    }

    /// Pre-reserves exact payload byte and entry capacities on an empty arena to avoid `Vec` growth reallocations.
    ///
    /// # Arguments
    ///
    /// * `payload_cap` - Target contiguous byte capacity.
    /// * `entry_cap` - Target [`ArenaRecordEntry`] slot capacity.
    pub fn reserve_exact(&mut self, payload_cap: usize, entry_cap: usize) {
        if payload_cap > self.payload_bytes.capacity() {
            self.payload_bytes
                .reserve_exact(payload_cap - self.payload_bytes.len());
        }
        if entry_cap > self.entries.capacity() {
            self.entries.reserve_exact(entry_cap - self.entries.len());
        }
    }

    /// Reserves bounded growth chunks on `payload_bytes` and `entries` prior to appending a `rec_len`-byte record.
    ///
    /// # Arguments
    ///
    /// * `rec_len` - Incoming record byte length.
    fn ensure_append_capacity(&mut self, rec_len: usize) {
        if self.payload_bytes.capacity() == 0 {
            self.payload_bytes
                .reserve_exact(INITIAL_ARENA_CAPACITY_BYTES.max(rec_len));
        } else if self.payload_bytes.len().saturating_add(rec_len) > self.payload_bytes.capacity() {
            self.payload_bytes
                .reserve_exact(ARENA_PAYLOAD_STEP_BYTES.max(rec_len));
        }
        if self.entries.capacity() == 0 {
            self.entries.reserve_exact(INITIAL_ARENA_ENTRIES);
        } else if self.entries.len() == self.entries.capacity() {
            self.entries.reserve_exact(ARENA_ENTRIES_STEP);
        }
    }

    /// Appends `record` into the contiguous `payload_bytes` slab and records its [`ArenaRecordEntry`] with precomputed `fast_prefix`.
    ///
    /// # Arguments
    ///
    /// * `record` - Validated `SD` record payload bytes.
    /// * `fast_prefix` - Precomputed [`PrimaryKeyFastPrefix`] extractor from [`SortComparator`].
    pub fn push_record(&mut self, record: &[u8], fast_prefix: PrimaryKeyFastPrefix) {
        self.ensure_append_capacity(record.len());
        self.used_composite_prefix = false;
        let byte_offset = u32::try_from(self.payload_bytes.len()).unwrap_or(u32::MAX);
        let byte_len = u32::try_from(record.len()).unwrap_or(ENTRY_BYTE_LEN_MASK);
        let seq_order = u32::try_from(self.entries.len()).unwrap_or(u32::MAX);
        let (prefix_validity, key_prefix_be) = fast_prefix.extract(record);
        self.payload_bytes.extend_from_slice(record);
        self.entries.push(ArenaRecordEntry::new(
            byte_offset,
            byte_len,
            seq_order,
            prefix_validity,
            key_prefix_be,
        ));
    }

    /// Appends `record` using the 128-bit [`CompositeKeyFastPrefix`] plan (populating `secondary_prefixes` when `uses_low_word()`).
    ///
    /// # Arguments
    ///
    /// * `record` - Validated `SD` record payload bytes.
    /// * `composite` - Precomputed 128-bit [`CompositeKeyFastPrefix`] extractor.
    /// * `alphabet` - Active [`AlphabetTable`].
    pub fn push_record_composite(
        &mut self,
        record: &[u8],
        composite: &CompositeKeyFastPrefix,
        alphabet: &AlphabetTable,
    ) {
        self.ensure_append_capacity(record.len());
        self.used_composite_prefix = true;
        let byte_offset = u32::try_from(self.payload_bytes.len()).unwrap_or(u32::MAX);
        let byte_len = u32::try_from(record.len()).unwrap_or(ENTRY_BYTE_LEN_MASK);
        let seq_order = u32::try_from(self.entries.len()).unwrap_or(u32::MAX);
        let (prefix_validity, hi_word, lo_word) = composite.extract(record, alphabet);
        if composite.uses_low_word() {
            if self.secondary_prefixes.capacity() == 0 {
                self.secondary_prefixes.reserve_exact(INITIAL_ARENA_ENTRIES);
            } else if self.secondary_prefixes.len() == self.secondary_prefixes.capacity() {
                self.secondary_prefixes.reserve_exact(ARENA_ENTRIES_STEP);
            }
            self.secondary_prefixes.push(lo_word);
        }
        self.payload_bytes.extend_from_slice(record);
        self.entries.push(ArenaRecordEntry::new(
            byte_offset,
            byte_len,
            seq_order,
            prefix_validity,
            hi_word,
        ));
    }

    /// Returns the borrowed record slice corresponding to `entry`.
    ///
    /// # Arguments
    ///
    /// * `entry` - [`ArenaRecordEntry`] indexing into `self`.
    #[must_use]
    pub fn record_slice(&self, entry: ArenaRecordEntry) -> &[u8] {
        let start = entry.byte_offset as usize;
        let end = start.saturating_add(entry.byte_len() as usize);
        self.payload_bytes.get(start..end).unwrap_or(&[])
    }

    /// Returns the borrowed record slice at `index` in `self.entries`, if in bounds.
    ///
    /// # Arguments
    ///
    /// * `index` - Entry ordinal in `0..self.len()`.
    #[must_use]
    pub fn get_record(&self, index: usize) -> Option<&[u8]> {
        self.entries.get(index).map(|&e| self.record_slice(e))
    }

    /// Sorts `self.entries` in place using `key_prefix_be` register comparisons before falling back to `comparator`.
    ///
    /// # Arguments
    ///
    /// * `comparator` - Multi-key [`SortComparator`].
    pub fn sort_entries(&mut self, comparator: &SortComparator) {
        self.sort_entries_with_order(comparator, comparator.duplicates_order());
    }

    /// Sorts `self.entries` in place overriding tie-breaking order with `order`.
    ///
    /// # Arguments
    ///
    /// * `comparator` - Multi-key [`SortComparator`].
    /// * `order` - Effective [`crate::comparator::DuplicatesOrder`] tie-breaker.
    fn sort_entries_with_order(
        &mut self,
        comparator: &SortComparator,
        order: crate::comparator::DuplicatesOrder,
    ) {
        let (exhaustive, skip_keys) = if self.used_composite_prefix {
            let cp = comparator.composite_fast_prefix();
            (cp.is_exhaustive(), cp.first_uncovered_key())
        } else {
            (comparator.primary_fast_prefix().is_exhaustive(), 0)
        };
        let low_words = if self.used_composite_prefix {
            self.secondary_prefixes.as_slice()
        } else {
            &[]
        };
        let in_order = order.is_in_order();
        let payload = self.payload_bytes.as_slice();
        self.entries.sort_unstable_by(|a, b| {
            compare_arena_entries(
                *a,
                *b,
                payload,
                low_words,
                comparator,
                (exhaustive, skip_keys, in_order),
            )
        });
    }
}

/// Resolves tie-breaking order on `key_ord` according to `in_order` (`WITH DUPLICATES IN ORDER`).
///
/// # Arguments
///
/// * `key_ord` - Evaluated key comparison result.
/// * `a_seq` - Arrival sequence of `a`.
/// * `b_seq` - Arrival sequence of `b`.
/// * `in_order` - `true` when `WITH DUPLICATES IN ORDER` is active.
fn tie_break_seq(key_ord: Ordering, a_seq: u32, b_seq: u32, in_order: bool) -> Ordering {
    if key_ord != Ordering::Equal {
        key_ord
    } else if in_order {
        a_seq.cmp(&b_seq)
    } else {
        Ordering::Equal
    }
}

/// Compares two [`ArenaRecordEntry`] items using 64/128-bit normalized prefix words before touching `payload`.
///
/// # Arguments
///
/// * `a` - Left record metadata entry.
/// * `b` - Right record metadata entry.
/// * `payload` - Backing `RecordArena` byte slab.
/// * `low_words` - Optional lower 64-bit composite prefix array indexed by `seq_order`.
/// * `comparator` - Multi-key [`SortComparator`].
/// * `flags` - `(exhaustive, skip_keys, in_order)` tuple.
fn compare_arena_entries(
    a: ArenaRecordEntry,
    b: ArenaRecordEntry,
    payload: &[u8],
    low_words: &[u64],
    comparator: &SortComparator,
    flags: (bool, usize, bool),
) -> Ordering {
    let (exhaustive, skip_keys, in_order) = flags;
    let start_key = if a.prefix_validity() == FastPrefixValidity::Valid
        && b.prefix_validity() == FastPrefixValidity::Valid
    {
        let ord = a.key_prefix_be().cmp(&b.key_prefix_be());
        if ord != Ordering::Equal {
            return ord;
        }
        if !low_words.is_empty() {
            let a_lo = low_words.get(a.seq_order as usize).copied().unwrap_or(0);
            let b_lo = low_words.get(b.seq_order as usize).copied().unwrap_or(0);
            let lo_ord = a_lo.cmp(&b_lo);
            if lo_ord != Ordering::Equal {
                return lo_ord;
            }
        }
        if exhaustive {
            return tie_break_seq(Ordering::Equal, a.seq_order, b.seq_order, in_order);
        }
        skip_keys
    } else {
        0_usize
    };
    let a_start = a.byte_offset as usize;
    let a_slice = payload
        .get(a_start..a_start.saturating_add(a.byte_len() as usize))
        .unwrap_or(&[]);
    let b_start = b.byte_offset as usize;
    let b_slice = payload
        .get(b_start..b_start.saturating_add(b.byte_len() as usize))
        .unwrap_or(&[]);
    let key_ord = comparator.compare_records_from(a_slice, b_slice, start_key);
    tie_break_seq(key_ord, a.seq_order, b.seq_order, in_order)
}

/// 8-byte magic header prefixing every temporary `coblang-sort` spill run file.
const SPILL_MAGIC: &[u8; 8] = b"COBSRUN1";

/// Default maximum number of spill files merged in a single k-way merge pass (`64`).
const DEFAULT_MAX_MERGE_FAN_IN: usize = 64;

/// Process-wide monotonic counter disambiguating temporary spill directories across sessions.
static NEXT_SESSION_NONCE: AtomicU64 = AtomicU64::new(1);

/// Validated non-zero memory budget in bytes (`COB_SORT_MEMORY`) before spilling sorted runs to disk.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SortMemoryLimit(
    /// Non-zero byte ceiling for buffered in-memory sort records.
    usize,
);

impl Default for SortMemoryLimit {
    /// Returns [`Self::DEFAULT`] (`128 MiB`).
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl SortMemoryLimit {
    /// Default `COB_SORT_MEMORY` ceiling (`128 MiB` = `134_217_728` bytes).
    pub const DEFAULT: Self = Self(128 * 1024 * 1024);

    /// Validates and constructs a [`SortMemoryLimit`] (`>= 1` byte).
    ///
    /// # Arguments
    ///
    /// * `bytes` - Maximum buffered record bytes before spilling (`0` is rejected).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if `bytes == 0`.
    pub fn try_new(bytes: usize) -> Result<Self> {
        if bytes == 0 {
            return Err(CoblangError::SortMerge {
                message: String::from("COB_SORT_MEMORY byte limit must be >= 1"),
            });
        }
        Ok(Self(bytes))
    }

    /// Returns the underlying byte budget.
    #[must_use]
    pub const fn as_bytes(self) -> usize {
        self.0
    }

    /// Parses a `COB_SORT_MEMORY` specification (`"65536"`, `"64K"`, `"128M"`, `"1G"`, optional `B`/`iB`).
    ///
    /// # Arguments
    ///
    /// * `raw` - Raw human-readable byte or unit-suffixed limit string.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if `raw` is malformed, zero, or overflows `usize`.
    pub fn parse_str(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let split_idx = trimmed
            .bytes()
            .position(|b| !b.is_ascii_digit())
            .unwrap_or(trimmed.len());
        let digits_part = trimmed.get(..split_idx).unwrap_or("");
        let unit_part = trimmed.get(split_idx..).unwrap_or("").trim();

        let base = digits_part
            .parse::<usize>()
            .map_err(|_err| CoblangError::SortMerge {
                message: format!("invalid COB_SORT_MEMORY numeric value `{trimmed}`"),
            })?;

        let multiplier: usize = match unit_part.to_ascii_uppercase().as_str() {
            "" | "B" => 1,
            "K" | "KB" | "KIB" => 1024,
            "M" | "MB" | "MIB" => 1024 * 1024,
            "G" | "GB" | "GIB" => 1024 * 1024 * 1024,
            unknown => {
                return Err(CoblangError::SortMerge {
                    message: format!("unsupported COB_SORT_MEMORY unit suffix `{unknown}`"),
                });
            }
        };

        let total = base
            .checked_mul(multiplier)
            .ok_or_else(|| CoblangError::SortMerge {
                message: format!("COB_SORT_MEMORY value `{trimmed}` overflows usize"),
            })?;
        Self::try_new(total)
    }

    /// Resolves an optional `COB_SORT_MEMORY` string value, returning [`Self::DEFAULT`] when `None`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Optional raw `COB_SORT_MEMORY` value.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if `raw` is `Some(...)` and fails [`Self::parse_str`].
    pub fn from_env_value(raw: Option<&str>) -> Result<Self> {
        raw.map_or(Ok(Self::DEFAULT), Self::parse_str)
    }

    /// Reads `COB_SORT_MEMORY` from the host process environment, defaulting to [`Self::DEFAULT`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if `COB_SORT_MEMORY` is set to an invalid value.
    pub fn from_env() -> Result<Self> {
        let val = coblang_common::host_env_var("COB_SORT_MEMORY");
        Self::from_env_value(val.as_deref())
    }
}

/// Validated `SD` record length range (`1 <= min_bytes <= max_bytes <= MAX_RECORD_BYTES`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RecordLengthBounds {
    /// Minimum legal record byte length (`>= 1`).
    min_bytes: usize,
    /// Maximum legal record byte length (`>= min_bytes`).
    max_bytes: usize,
}

impl RecordLengthBounds {
    /// Hard upper bound on a single `SD` sort/merge record (`64 MiB`).
    pub const MAX_RECORD_BYTES: usize = 64 * 1024 * 1024;

    /// Validates and constructs variable-length `SD` record bounds `min_bytes..=max_bytes`.
    ///
    /// # Arguments
    ///
    /// * `min_bytes` - Minimum record byte length (`>= 1`).
    /// * `max_bytes` - Maximum record byte length (`min_bytes..=MAX_RECORD_BYTES`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if `min_bytes == 0`, `min_bytes > max_bytes`,
    /// or `max_bytes > Self::MAX_RECORD_BYTES`.
    pub fn try_new(min_bytes: usize, max_bytes: usize) -> Result<Self> {
        if min_bytes == 0 || min_bytes > max_bytes || max_bytes > Self::MAX_RECORD_BYTES {
            return Err(CoblangError::SortMerge {
                message: format!(
                    "invalid SD record bounds {min_bytes}..={max_bytes} (expected 1..={})",
                    Self::MAX_RECORD_BYTES
                ),
            });
        }
        Ok(Self {
            min_bytes,
            max_bytes,
        })
    }

    /// Constructs fixed-length `SD` record bounds (`exact_bytes..=exact_bytes`).
    ///
    /// # Arguments
    ///
    /// * `exact_bytes` - Exact fixed record length in bytes.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if `exact_bytes == 0` or `exact_bytes > Self::MAX_RECORD_BYTES`.
    pub fn fixed(exact_bytes: usize) -> Result<Self> {
        Self::try_new(exact_bytes, exact_bytes)
    }

    /// Returns the minimum allowed record length in bytes.
    #[must_use]
    pub const fn min_bytes(self) -> usize {
        self.min_bytes
    }

    /// Returns the maximum allowed record length in bytes.
    #[must_use]
    pub const fn max_bytes(self) -> usize {
        self.max_bytes
    }

    /// Verifies that `record.len()` lies within `min_bytes..=max_bytes`.
    ///
    /// # Arguments
    ///
    /// * `record` - Candidate record payload.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if `record.len()` lies outside `self`.
    pub fn validate_record(self, record: &[u8]) -> Result<()> {
        let len = record.len();
        if len < self.min_bytes || len > self.max_bytes {
            return Err(CoblangError::SortMerge {
                message: format!(
                    "record length {len} outside SD bounds {}..={}",
                    self.min_bytes, self.max_bytes
                ),
            });
        }
        Ok(())
    }
}

/// Strongly-typed COBOL `SORT-RETURN` special register status (`0` success vs `16` early abort).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SortReturnStatus {
    /// Normal execution (`SORT-RETURN = 0`).
    #[default]
    Success0,
    /// Early-abort status (`MOVE 16 TO SORT-RETURN`).
    Failed16,
}

impl SortReturnStatus {
    /// Maps a COBOL `SORT-RETURN` integer (`0` -> `Success0`, non-zero -> `Failed16`).
    ///
    /// # Arguments
    ///
    /// * `code` - Raw `SORT-RETURN` register value.
    #[must_use]
    pub const fn from_code(code: i32) -> Self {
        if code == 0 {
            Self::Success0
        } else {
            Self::Failed16
        }
    }

    /// Returns the canonical `SORT-RETURN` integer (`0` or `16`).
    #[must_use]
    pub const fn as_code(self) -> i32 {
        match self {
            Self::Success0 => 0,
            Self::Failed16 => 16,
        }
    }

    /// Returns `true` when `self` is [`Self::Failed16`].
    #[must_use]
    pub const fn is_failed(self) -> bool {
        matches!(self, Self::Failed16)
    }
}

/// Lifecycle phase of a [`SortSession`] (`SORT` or `MERGE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SortSessionState {
    /// Accepting unsorted records via [`SortSession::release`] (`INPUT PROCEDURE` / `USING`).
    AcceptingInput,
    /// Accepting pre-sorted input streams for `MERGE` (`USING f1 f2 ...`).
    AcceptingMergeRuns,
    /// Yielding globally ordered records via [`SortSession::return_next`] (`OUTPUT PROCEDURE` / `GIVING`).
    ReturningOutput,
    /// All records have been returned (`AT END`) or session was closed normally.
    Completed,
    /// Session was terminated early via `SORT-RETURN = 16` ([`SortSession::abort`]).
    Aborted,
}

/// Backing medium selection for external `SORT` / `MERGE` temporary spill run files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpillStoragePolicy {
    /// Persist temporary spill runs strictly on the host OS filesystem (`std::fs`).
    OsDiskOnly,
    /// Persist temporary spill runs strictly inside the provided [`coblang_fileio::MemoryVfs`].
    MemoryVfs(coblang_fileio::MemoryVfs),
    /// Prefer the host/WASI OS filesystem, falling back automatically to [`coblang_fileio::MemoryVfs`]
    /// when `spill_dir` is unavailable (for example WASI guests without a preopened `/tmp`).
    OsDiskWithMemoryVfsFallback(coblang_fileio::MemoryVfs),
}

/// Runtime tuning and storage parameters for a [`SortSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortSessionConfig {
    /// Validated `SD` record length bounds.
    record_bounds: RecordLengthBounds,
    /// In-memory byte ceiling (`COB_SORT_MEMORY`) before spilling sorted runs.
    memory_limit: SortMemoryLimit,
    /// Parent directory under which temporary spill subdirectories are created when needed.
    spill_dir: PathBuf,
    /// Maximum number of spill files merged per k-way compaction pass (`>= 2`).
    max_merge_fan_in: usize,
    /// Spill medium policy (`OsDiskOnly`, `MemoryVfs`, or `OsDiskWithMemoryVfsFallback`).
    spill_policy: SpillStoragePolicy,
}

impl SortSessionConfig {
    /// Creates a [`SortSessionConfig`] with [`SortMemoryLimit::DEFAULT`], `std::env::temp_dir()`, and fan-in `64`.
    ///
    /// # Arguments
    ///
    /// * `record_bounds` - Validated `SD` record length bounds.
    #[must_use]
    pub fn new(record_bounds: RecordLengthBounds) -> Self {
        #[cfg(all(target_family = "wasm", target_os = "unknown"))]
        let default_policy =
            SpillStoragePolicy::MemoryVfs(coblang_fileio::global_memory_vfs().clone());
        #[cfg(target_os = "wasi")]
        let default_policy = SpillStoragePolicy::OsDiskWithMemoryVfsFallback(
            coblang_fileio::global_memory_vfs().clone(),
        );
        #[cfg(not(target_family = "wasm"))]
        let default_policy = SpillStoragePolicy::OsDiskOnly;

        Self {
            record_bounds,
            memory_limit: SortMemoryLimit::DEFAULT,
            spill_dir: coblang_common::temp_dir_or_wasi_fallback(),
            max_merge_fan_in: DEFAULT_MAX_MERGE_FAN_IN,
            spill_policy: default_policy,
        }
    }

    /// Overrides the `COB_SORT_MEMORY` limit.
    ///
    /// # Arguments
    ///
    /// * `limit` - Validated [`SortMemoryLimit`].
    #[must_use]
    pub const fn with_memory_limit(mut self, limit: SortMemoryLimit) -> Self {
        self.memory_limit = limit;
        self
    }

    /// Overrides the base directory used for temporary spill runs.
    ///
    /// # Arguments
    ///
    /// * `dir` - Parent directory path for external spill subdirectories.
    #[must_use]
    pub fn with_spill_dir(mut self, dir: PathBuf) -> Self {
        self.spill_dir = dir;
        self
    }

    /// Overrides the maximum k-way merge fan-in per compaction pass (`>= 2`).
    ///
    /// # Arguments
    ///
    /// * `fan_in` - Maximum simultaneous open spill run readers (`>= 2`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if `fan_in < 2`.
    pub fn with_max_merge_fan_in(mut self, fan_in: usize) -> Result<Self> {
        if fan_in < 2 {
            return Err(CoblangError::SortMerge {
                message: format!("max_merge_fan_in must be >= 2, found {fan_in}"),
            });
        }
        self.max_merge_fan_in = fan_in;
        Ok(self)
    }

    /// Returns the configured [`RecordLengthBounds`].
    #[must_use]
    pub const fn record_bounds(&self) -> RecordLengthBounds {
        self.record_bounds
    }

    /// Returns the configured [`SortMemoryLimit`].
    #[must_use]
    pub const fn memory_limit(&self) -> SortMemoryLimit {
        self.memory_limit
    }

    /// Returns the configured base spill directory path.
    #[must_use]
    pub fn spill_dir(&self) -> &Path {
        &self.spill_dir
    }

    /// Returns the maximum k-way merge fan-in per pass.
    #[must_use]
    pub const fn max_merge_fan_in(&self) -> usize {
        self.max_merge_fan_in
    }

    /// Configures this session to store all external spill runs inside `vfs`.
    ///
    /// # Arguments
    ///
    /// * `vfs` - Shared [`coblang_fileio::MemoryVfs`].
    #[must_use]
    pub fn with_memory_vfs(mut self, vfs: coblang_fileio::MemoryVfs) -> Self {
        self.spill_policy = SpillStoragePolicy::MemoryVfs(vfs);
        self
    }

    /// Configures this session to fall back automatically to `vfs` when `spill_dir` cannot be created on disk.
    ///
    /// # Arguments
    ///
    /// * `vfs` - Shared fallback [`coblang_fileio::MemoryVfs`].
    #[must_use]
    pub fn with_vfs_spill_fallback(mut self, vfs: coblang_fileio::MemoryVfs) -> Self {
        self.spill_policy = SpillStoragePolicy::OsDiskWithMemoryVfsFallback(vfs);
        self
    }

    /// Returns the configured [`SpillStoragePolicy`].
    #[must_use]
    pub const fn spill_policy(&self) -> &SpillStoragePolicy {
        &self.spill_policy
    }
}

/// Stateful COBOL `SORT` and `MERGE` execution session with external k-way spill-merge.
#[derive(Debug)]
pub struct SortSession {
    /// Multi-key comparator governing run sorting and k-way merge tie-breaking.
    comparator: SortComparator,
    /// Session memory, bounds, and temporary directory configuration.
    config: SortSessionConfig,
    /// Current lifecycle phase.
    state: SortSessionState,
    /// Current `SORT-RETURN` register value (`0` or `16`).
    sort_return: SortReturnStatus,
    /// Contiguous arena holding released records during `AcceptingInput` or pure in-memory `ReturningOutput`.
    in_memory_arena: RecordArena,
    /// Read index into `in_memory_arena` during pure in-memory `ReturningOutput`.
    in_memory_cursor: usize,
    /// Contiguous arena of the currently open `MERGE` input stream (`AcceptingMergeRuns`).
    active_merge_arena: Option<RecordArena>,
    /// Unique per-session directory created lazily on the first external spill.
    session_dir: PathBuf,
    /// Whether `session_dir` has been created on disk.
    dir_created: bool,
    /// Next monotonic spill file sequence number (`run-XXXXXX.spill`).
    next_run_id: u64,
    /// Total count of initial spill / merge run files written during input ingestion.
    total_spilled_runs: usize,
    /// Pending spill run file paths awaiting compaction / k-way merge.
    spill_files: Vec<PathBuf>,
    /// Active k-way external merge cursor during spilled `ReturningOutput`.
    merge_cursor: Option<KWayMergeCursor>,
    /// Active in-memory VFS when spilling to [`coblang_fileio::MemoryVfs`] (either directly or after fallback).
    active_vfs: Option<coblang_fileio::MemoryVfs>,
}

impl Drop for SortSession {
    /// Removes any remaining temporary spill run files and session directory on drop.
    fn drop(&mut self) {
        self.cleanup_spill_artifacts();
    }
}

impl SortSession {
    /// Creates a new `SORT` session in [`SortSessionState::AcceptingInput`].
    ///
    /// # Arguments
    ///
    /// * `comparator` - Multi-key [`SortComparator`].
    /// * `config` - [`SortSessionConfig`] governing `COB_SORT_MEMORY` and `SD` record bounds.
    #[must_use]
    pub fn new_sort(comparator: SortComparator, config: SortSessionConfig) -> Self {
        Self::new_with_state(comparator, config, SortSessionState::AcceptingInput)
    }

    /// Creates a new `MERGE` session in [`SortSessionState::AcceptingMergeRuns`].
    ///
    /// # Arguments
    ///
    /// * `comparator` - Multi-key [`SortComparator`].
    /// * `config` - [`SortSessionConfig`] governing `SD` record bounds and spill storage.
    #[must_use]
    pub fn new_merge(comparator: SortComparator, config: SortSessionConfig) -> Self {
        Self::new_with_state(comparator, config, SortSessionState::AcceptingMergeRuns)
    }

    /// Shared constructor initializing per-session unique temporary spill directory path.
    ///
    /// # Arguments
    ///
    /// * `comparator` - Multi-key [`SortComparator`].
    /// * `config` - [`SortSessionConfig`].
    /// * `initial_state` - Initial [`SortSessionState`].
    fn new_with_state(
        comparator: SortComparator,
        config: SortSessionConfig,
        initial_state: SortSessionState,
    ) -> Self {
        let nonce = NEXT_SESSION_NONCE.fetch_add(1, AtomicOrdering::Relaxed);
        let session_dir = config.spill_dir.join(format!(
            "coblang-sort-{}-{nonce}",
            coblang_common::current_process_id_or_sandbox()
        ));
        let active_vfs = match &config.spill_policy {
            SpillStoragePolicy::MemoryVfs(vfs) => Some(vfs.clone()),
            SpillStoragePolicy::OsDiskOnly | SpillStoragePolicy::OsDiskWithMemoryVfsFallback(_) => {
                None
            }
        };
        Self {
            comparator,
            config,
            state: initial_state,
            sort_return: SortReturnStatus::Success0,
            in_memory_arena: RecordArena::new(),
            in_memory_cursor: 0,
            active_merge_arena: None,
            session_dir,
            dir_created: false,
            next_run_id: 0,
            total_spilled_runs: 0,
            spill_files: Vec::new(),
            merge_cursor: None,
            active_vfs,
        }
    }

    /// Returns the current [`SortSessionState`].
    #[must_use]
    pub const fn state(&self) -> SortSessionState {
        self.state
    }

    /// Returns the current [`SortReturnStatus`] (`0` or `16`).
    #[must_use]
    pub const fn sort_return(&self) -> SortReturnStatus {
        self.sort_return
    }

    /// Updates `SORT-RETURN`, aborting the session immediately if `status` is [`SortReturnStatus::Failed16`].
    ///
    /// # Arguments
    ///
    /// * `status` - Desired [`SortReturnStatus`].
    pub fn set_sort_return(&mut self, status: SortReturnStatus) {
        if status.is_failed() {
            self.abort();
        } else {
            self.sort_return = SortReturnStatus::Success0;
        }
    }

    /// Aborts the session (`SORT-RETURN = 16`), discarding buffered records and deleting all spill files.
    pub fn abort(&mut self) {
        self.sort_return = SortReturnStatus::Failed16;
        self.state = SortSessionState::Aborted;
        self.in_memory_arena = RecordArena::new();
        self.active_merge_arena = None;
        self.cleanup_spill_artifacts();
    }

    /// Closes the session cleanly, removing any remaining spill files and transitioning non-aborted sessions to [`SortSessionState::Completed`].
    pub fn close(&mut self) {
        self.in_memory_arena = RecordArena::new();
        self.active_merge_arena = None;
        self.cleanup_spill_artifacts();
        if self.state != SortSessionState::Aborted {
            self.state = SortSessionState::Completed;
        }
    }

    /// Returns a reference to the session's [`SortComparator`].
    #[must_use]
    pub const fn comparator(&self) -> &SortComparator {
        &self.comparator
    }

    /// Returns a reference to the session's [`SortSessionConfig`].
    #[must_use]
    pub const fn config(&self) -> &SortSessionConfig {
        &self.config
    }

    /// Returns the number of external spill / merge run files written during input ingestion.
    #[must_use]
    pub const fn spilled_run_count(&self) -> usize {
        self.total_spilled_runs
    }

    /// Returns the unique temporary directory path assigned to this session for spill files.
    #[must_use]
    pub fn session_spill_dir(&self) -> &Path {
        &self.session_dir
    }

    /// Returns the file path that will be used for the next allocated spill run (`run-XXXXXX.spill`).
    #[must_use]
    pub fn next_spill_file_path(&self) -> PathBuf {
        self.session_dir
            .join(format!("run-{:06}.spill", self.next_run_id))
    }

    /// Returns `true` when the session is in [`SortSessionState::AcceptingInput`] with zero records buffered yet.
    #[must_use]
    pub const fn can_reserve_input(&self) -> bool {
        matches!(self.state, SortSessionState::AcceptingInput) && self.in_memory_arena.is_empty()
    }

    /// Pre-reserves exact in-memory arena capacity (clamped to `COB_SORT_MEMORY`) from a known `USING` file size.
    ///
    /// # Arguments
    ///
    /// * `file_bytes` - Known physical input file byte length.
    pub fn reserve_for_input_bytes(&mut self, file_bytes: u64) {
        if !self.can_reserve_input() || file_bytes == 0 {
            return;
        }
        let ceiling = self.config.memory_limit.as_bytes().min(u32::MAX as usize);
        let est_payload = usize::try_from(file_bytes).unwrap_or(ceiling).min(ceiling);
        let avg_rec = self.config.record_bounds.min_bytes().max(1);
        let est_entries = (est_payload / avg_rec).saturating_add(16);
        self.in_memory_arena.reserve_exact(est_payload, est_entries);
    }

    /// Releases a single unsorted `SD` record into a `SORT` session (`RELEASE` verb).
    ///
    /// Automatically sorts and spills the current in-memory buffer to a temporary run file
    /// when adding `record` would exceed `COB_SORT_MEMORY`.
    ///
    /// # Arguments
    ///
    /// * `record` - Raw `SD` record bytes within configured [`RecordLengthBounds`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if the session is not in [`SortSessionState::AcceptingInput`]
    /// or `record.len()` violates `SD` bounds, or [`CoblangError::Io`] on spill file I/O failure.
    pub fn release(&mut self, record: &[u8]) -> Result<()> {
        if self.state != SortSessionState::AcceptingInput {
            return Err(CoblangError::SortMerge {
                message: format!("cannot RELEASE record in session state {:?}", self.state),
            });
        }
        self.config.record_bounds.validate_record(record)?;

        let byte_ceiling = self.config.memory_limit.as_bytes().min(u32::MAX as usize);
        if !self.in_memory_arena.is_empty()
            && self
                .in_memory_arena
                .payload_len()
                .saturating_add(record.len())
                > byte_ceiling
        {
            self.spill_in_memory_run()?;
        }

        self.in_memory_arena.push_record_composite(
            record,
            self.comparator.composite_fast_prefix(),
            self.comparator.alphabet(),
        );
        Ok(())
    }

    /// Starts a new pre-sorted input stream in a `MERGE` session (`USING file-i`).
    ///
    /// Flushes any previously open `MERGE` stream before starting the new stream.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if the session is not in [`SortSessionState::AcceptingMergeRuns`],
    /// or [`CoblangError::Io`] if flushing the previous run fails.
    pub fn begin_merge_run(&mut self) -> Result<()> {
        if self.state != SortSessionState::AcceptingMergeRuns {
            return Err(CoblangError::SortMerge {
                message: format!("cannot begin MERGE run in session state {:?}", self.state),
            });
        }
        self.finish_active_merge_run()?;
        self.active_merge_arena = Some(RecordArena::new());
        Ok(())
    }

    /// Appends one record from the currently active `USING` file into a `MERGE` session.
    ///
    /// # Arguments
    ///
    /// * `record` - Next record from the current pre-sorted `MERGE` input file.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if not in [`SortSessionState::AcceptingMergeRuns`],
    /// [`Self::begin_merge_run`] was not called, or `record.len()` violates `SD` bounds.
    pub fn push_merge_record(&mut self, record: &[u8]) -> Result<()> {
        if self.state != SortSessionState::AcceptingMergeRuns {
            return Err(CoblangError::SortMerge {
                message: format!("cannot push MERGE record in session state {:?}", self.state),
            });
        }
        self.config.record_bounds.validate_record(record)?;
        let fast_prefix = self.comparator.primary_fast_prefix();
        let Some(arena) = &mut self.active_merge_arena else {
            return Err(CoblangError::SortMerge {
                message: String::from("push_merge_record called before begin_merge_run"),
            });
        };
        arena.push_record(record, fast_prefix);
        Ok(())
    }

    /// Convenience helper registering a complete pre-sorted `MERGE` input run (`records`).
    ///
    /// # Arguments
    ///
    /// * `records` - Ordered slice of records belonging to one `USING` input file.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] on state/length violation or [`CoblangError::Io`] on spill failure.
    pub fn add_merge_run(&mut self, records: &[Vec<u8>]) -> Result<()> {
        self.begin_merge_run()?;
        for rec in records {
            self.push_merge_record(rec)?;
        }
        self.finish_active_merge_run()
    }

    /// Completes input ingestion, sorting remaining in-memory data or opening the k-way external
    /// merge cursor, and transitions to [`SortSessionState::ReturningOutput`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if not in an input state or if spill-file headers are corrupt,
    /// or [`CoblangError::Io`] if flushing/opening spill runs fails.
    pub fn finish_input(&mut self) -> Result<()> {
        match self.state {
            SortSessionState::AcceptingInput => {
                if self.spill_files.is_empty() {
                    self.sort_in_memory_buffer();
                    self.in_memory_cursor = 0;
                } else {
                    self.spill_in_memory_run()?;
                    self.open_final_merge_cursor()?;
                }
                self.state = SortSessionState::ReturningOutput;
                Ok(())
            }
            SortSessionState::AcceptingMergeRuns => {
                self.finish_active_merge_run()?;
                if !self.spill_files.is_empty() {
                    self.open_final_merge_cursor()?;
                }
                self.state = SortSessionState::ReturningOutput;
                Ok(())
            }
            SortSessionState::ReturningOutput
            | SortSessionState::Completed
            | SortSessionState::Aborted => Err(CoblangError::SortMerge {
                message: format!("cannot finish_input in session state {:?}", self.state),
            }),
        }
    }

    /// Invokes `visitor` on a borrowed slice of the next globally sorted/merged record without allocating a `Vec<u8>` on in-memory runs.
    ///
    /// # Arguments
    ///
    /// * `visitor` - Closure inspecting or copying the next returned record slice.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if called before [`Self::finish_input`], after [`Self::abort`],
    /// or on corrupted spill frames, or [`CoblangError::Io`] on spill read failure.
    pub fn return_next_with<R>(&mut self, visitor: impl FnOnce(&[u8]) -> R) -> Result<Option<R>> {
        match self.state {
            SortSessionState::ReturningOutput => {
                if let Some(cursor) = &mut self.merge_cursor {
                    if let Some(rec) = cursor.next_record(&self.comparator)? {
                        return Ok(Some(visitor(&rec)));
                    }
                    self.cleanup_spill_artifacts();
                    self.state = SortSessionState::Completed;
                    Ok(None)
                } else if let Some(rec) = self.in_memory_arena.get_record(self.in_memory_cursor) {
                    let out = visitor(rec);
                    self.in_memory_cursor += 1;
                    Ok(Some(out))
                } else {
                    self.in_memory_arena = RecordArena::new();
                    self.state = SortSessionState::Completed;
                    Ok(None)
                }
            }
            SortSessionState::Completed => Ok(None),
            SortSessionState::AcceptingInput
            | SortSessionState::AcceptingMergeRuns
            | SortSessionState::Aborted => Err(CoblangError::SortMerge {
                message: format!("cannot RETURN record in session state {:?}", self.state),
            }),
        }
    }

    /// Returns the next globally sorted/merged record (`RETURN` verb), or `Ok(None)` at `AT END`.
    ///
    /// Automatically deletes temporary spill files and transitions to [`SortSessionState::Completed`]
    /// once the final record has been consumed.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if called before [`Self::finish_input`], after [`Self::abort`],
    /// or on corrupted spill frames, or [`CoblangError::Io`] on spill read failure.
    pub fn return_next(&mut self) -> Result<Option<Vec<u8>>> {
        self.return_next_with(<[u8]>::to_vec)
    }

    /// Drains all remaining sorted/merged records from [`SortSessionState::ReturningOutput`] into a vector.
    ///
    /// # Errors
    ///
    /// Propagates any state, framing, or I/O error from [`Self::return_next`].
    pub fn collect_remaining(&mut self) -> Result<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        while let Some(rec) = self.return_next()? {
            out.push(rec);
        }
        Ok(out)
    }

    /// Sorts `self.in_memory_arena` using `key_prefix_be` fast-path and `seq_order` tie-breaking.
    fn sort_in_memory_buffer(&mut self) {
        self.in_memory_arena.sort_entries(&self.comparator);
    }

    /// Sorts `self.in_memory_arena` and writes its ordered slices out to a new numbered spill file.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `ensure_session_dir` or a downstream fallible operation fails.
    fn spill_in_memory_run(&mut self) -> Result<()> {
        self.sort_in_memory_buffer();
        self.ensure_session_dir()?;
        let path = self.allocate_spill_path();
        write_arena_run_file(&path, &self.in_memory_arena, self.active_vfs.as_ref())?;
        self.in_memory_arena.clear();
        self.spill_files.push(path);
        self.total_spilled_runs += 1;
        Ok(())
    }

    /// Flushes `self.active_merge_arena` (if open) to a numbered spill file.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `ensure_session_dir` or a downstream fallible operation fails.
    fn finish_active_merge_run(&mut self) -> Result<()> {
        if let Some(mut arena) = self.active_merge_arena.take() {
            arena.sort_entries_with_order(
                &self.comparator,
                crate::comparator::DuplicatesOrder::InOrder,
            );
            self.ensure_session_dir()?;
            let path = self.allocate_spill_path();
            write_arena_run_file(&path, &arena, self.active_vfs.as_ref())?;
            self.spill_files.push(path);
            self.total_spilled_runs += 1;
        }
        Ok(())
    }

    /// Lazily creates `self.session_dir` on disk (or activates [`coblang_fileio::MemoryVfs`] fallback) before the first spill file write.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError::Io` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
    fn ensure_session_dir(&mut self) -> Result<()> {
        if self.active_vfs.is_some() {
            self.dir_created = true;
            return Ok(());
        }
        if !self.dir_created {
            match fs::create_dir_all(&self.session_dir) {
                Ok(()) => {
                    self.dir_created = true;
                }
                Err(err) => {
                    if let SpillStoragePolicy::OsDiskWithMemoryVfsFallback(vfs) =
                        &self.config.spill_policy
                    {
                        self.active_vfs = Some(vfs.clone());
                        self.dir_created = true;
                    } else {
                        return Err(CoblangError::Io(err));
                    }
                }
            }
        }
        Ok(())
    }

    /// Allocates the next sequential spill file path inside `self.session_dir`.
    fn allocate_spill_path(&mut self) -> PathBuf {
        let path = self.next_spill_file_path();
        self.next_run_id += 1;
        path
    }

    /// Compacts `self.spill_files` down to `<= max_merge_fan_in` runs and opens `self.merge_cursor`.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
    fn open_final_merge_cursor(&mut self) -> Result<()> {
        while self.spill_files.len() > self.config.max_merge_fan_in {
            let fan_in = self.config.max_merge_fan_in;
            let old_files = core::mem::take(&mut self.spill_files);
            let mut compacted = Vec::new();
            for chunk in old_files.chunks(fan_in) {
                if let [single_path] = chunk {
                    compacted.push(single_path.clone());
                } else {
                    let merged_path = self.allocate_spill_path();
                    merge_chunk_to_file(
                        chunk.to_vec(),
                        &merged_path,
                        self.config.record_bounds,
                        &self.comparator,
                        self.active_vfs.as_ref(),
                    )?;
                    compacted.push(merged_path);
                }
            }
            self.spill_files = compacted;
        }

        let final_paths = core::mem::take(&mut self.spill_files);
        let cursor = KWayMergeCursor::open(
            final_paths,
            self.config.record_bounds,
            &self.comparator,
            self.active_vfs.clone(),
        )?;
        self.merge_cursor = Some(cursor);
        Ok(())
    }

    /// Closes open readers, deletes all spill files, and removes `self.session_dir` if created.
    fn cleanup_spill_artifacts(&mut self) {
        if let Some(mut cursor) = self.merge_cursor.take() {
            cursor.remove_backing_files();
        }
        if let Some(vfs) = &self.active_vfs {
            use coblang_fileio::VirtualFsBackend as _;
            for path in self.spill_files.drain(..) {
                let _ignored = vfs.unlink_file(&path);
            }
            self.dir_created = false;
        } else {
            for path in self.spill_files.drain(..) {
                let _ignored = fs::remove_file(path);
            }
            if self.dir_created {
                let _ignored = fs::remove_dir_all(&self.session_dir);
                self.dir_created = false;
            }
        }
    }
}

/// Entry inside [`MergeHeap`] pairing a record with its source run index (`0..fan_in`).
#[derive(Debug)]
struct HeapNode {
    /// Current head record bytes of `run_index`.
    record: Vec<u8>,
    /// Zero-based run ordinal used for deterministic FIFO / `MERGE USING` tie-breaking.
    run_index: usize,
}

/// Returns `true` when `lhs` should emerge before `rhs` during k-way merge.
///
/// # Arguments
///
/// * `lhs` - Candidate smaller node.
/// * `rhs` - Candidate larger node.
/// * `comparator` - Active [`SortComparator`].
fn heap_node_less(lhs: &HeapNode, rhs: &HeapNode, comparator: &SortComparator) -> bool {
    match comparator.compare_records(&lhs.record, &rhs.record) {
        Ordering::Less => true,
        Ordering::Greater => false,
        Ordering::Equal => lhs.run_index < rhs.run_index,
    }
}

/// Zero-`Arc` binary min-heap ordering [`HeapNode`]s by `(comparator, run_index)`.
#[derive(Debug, Default)]
struct MergeHeap {
    /// Contiguous binary heap array (`nodes[0]` is minimum).
    nodes: Vec<HeapNode>,
}

impl MergeHeap {
    /// Inserts `node` into the min-heap and restores heap order.
    ///
    /// # Arguments
    ///
    /// * `node` - [`HeapNode`] to insert.
    /// * `comparator` - Active [`SortComparator`].
    fn push(&mut self, node: HeapNode, comparator: &SortComparator) {
        let mut idx = self.nodes.len();
        self.nodes.push(node);
        while idx > 0 {
            let parent = (idx - 1) / 2;
            let should_swap = self
                .nodes
                .get(idx)
                .zip(self.nodes.get(parent))
                .is_some_and(|(cur, par)| heap_node_less(cur, par, comparator));
            if should_swap {
                self.nodes.swap(idx, parent);
                idx = parent;
            } else {
                break;
            }
        }
    }

    /// Removes and returns the minimum [`HeapNode`], or `None` when empty.
    ///
    /// # Arguments
    ///
    /// * `comparator` - Active [`SortComparator`].
    fn pop_min(&mut self, comparator: &SortComparator) -> Option<HeapNode> {
        if self.nodes.is_empty() {
            return None;
        }
        let min_node = self.nodes.swap_remove(0);
        let len = self.nodes.len();
        let mut idx = 0;
        loop {
            let left = idx * 2 + 1;
            if left >= len {
                break;
            }
            let right = left + 1;
            let right_smaller = right < len
                && self
                    .nodes
                    .get(right)
                    .zip(self.nodes.get(left))
                    .is_some_and(|(r_node, l_node)| heap_node_less(r_node, l_node, comparator));
            let smallest_child = if right_smaller { right } else { left };
            let child_smaller = self
                .nodes
                .get(smallest_child)
                .zip(self.nodes.get(idx))
                .is_some_and(|(c_node, p_node)| heap_node_less(c_node, p_node, comparator));
            if child_smaller {
                self.nodes.swap(idx, smallest_child);
                idx = smallest_child;
            } else {
                break;
            }
        }
        Some(min_node)
    }
}

/// Backing stream reader for an external `SORT` / `MERGE` spill run.
#[derive(Debug)]
enum SpillRunReader {
    /// OS filesystem buffered spill reader.
    Disk(BufReader<File>),
    /// In-memory VFS spill byte cursor.
    Memory(std::io::Cursor<Vec<u8>>),
}

impl Read for SpillRunReader {
    /// Reads bytes from the active OS file or in-memory VFS cursor into `buf`.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination byte buffer receiving spill-run bytes.
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Disk(r) => r.read(buf),
            Self::Memory(c) => c.read(buf),
        }
    }
}

/// Streaming k-way merge cursor over open temporary spill run files.
#[derive(Debug)]
struct KWayMergeCursor {
    /// Buffered readers for each run in `0..paths.len()`.
    readers: Vec<SpillRunReader>,
    /// Backing spill file paths to delete once exhausted or aborted.
    paths: Vec<PathBuf>,
    /// Validated `SD` record bounds enforced on every read frame.
    bounds: RecordLengthBounds,
    /// Min-heap of current head records across active runs.
    heap: MergeHeap,
    /// Optional in-memory VFS backing store when spilling to virtual memory.
    active_vfs: Option<coblang_fileio::MemoryVfs>,
}

impl KWayMergeCursor {
    /// Opens `paths`, validates headers, and primes the min-heap with each non-empty run's first record.
    ///
    /// # Arguments
    ///
    /// * `paths` - Ordered spill run file paths.
    /// * `bounds` - Validated `SD` record length bounds.
    /// * `comparator` - Active [`SortComparator`].
    /// * `active_vfs` - Optional [`coblang_fileio::MemoryVfs`] backing store.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `read_run_record` or a downstream fallible operation fails.
    fn open(
        paths: Vec<PathBuf>,
        bounds: RecordLengthBounds,
        comparator: &SortComparator,
        active_vfs: Option<coblang_fileio::MemoryVfs>,
    ) -> Result<Self> {
        let mut readers = Vec::with_capacity(paths.len());
        let mut heap = MergeHeap::default();

        for (run_index, path) in paths.iter().enumerate() {
            let mut reader = open_spill_run(path, active_vfs.as_ref())?;
            if let Some(first_record) = read_run_record(&mut reader, bounds)? {
                heap.push(
                    HeapNode {
                        record: first_record,
                        run_index,
                    },
                    comparator,
                );
            }
            readers.push(reader);
        }

        Ok(Self {
            readers,
            paths,
            bounds,
            heap,
            active_vfs,
        })
    }

    /// Pops the next globally smallest record and replenishes the heap from its source run.
    ///
    /// # Arguments
    ///
    /// * `comparator` - Active [`SortComparator`].
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `read_next_from_slot` or a downstream fallible operation fails.
    fn next_record(&mut self, comparator: &SortComparator) -> Result<Option<Vec<u8>>> {
        let Some(min_node) = self.heap.pop_min(comparator) else {
            return Ok(None);
        };
        if let Some(next_rec) =
            read_next_from_slot(&mut self.readers, min_node.run_index, self.bounds)?
        {
            self.heap.push(
                HeapNode {
                    record: next_rec,
                    run_index: min_node.run_index,
                },
                comparator,
            );
        }
        Ok(Some(min_node.record))
    }

    /// Closes all open file handles and removes backing spill files from disk or VFS.
    fn remove_backing_files(&mut self) {
        self.readers.clear();
        if let Some(vfs) = &self.active_vfs {
            use coblang_fileio::VirtualFsBackend as _;
            for path in self.paths.drain(..) {
                let _ignored = vfs.unlink_file(&path);
            }
        } else {
            for path in self.paths.drain(..) {
                let _ignored = fs::remove_file(path);
            }
        }
    }
}

/// Reads the next framed record from `readers[run_index]`.
///
/// # Arguments
///
/// * `readers` - Slice of active run readers.
/// * `run_index` - Target run slot index.
/// * `bounds` - Validated `SD` record length bounds.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
fn read_next_from_slot(
    readers: &mut [SpillRunReader],
    run_index: usize,
    bounds: RecordLengthBounds,
) -> Result<Option<Vec<u8>>> {
    readers
        .get_mut(run_index)
        .map_or(Ok(None), |reader| read_run_record(reader, bounds))
}

/// Writes `buf` to a transient external `SORT` spill file at `path` (or into `active_vfs` when present).
///
/// # Arguments
///
/// * `path` - Spill run file path.
/// * `buf` - Framed spill byte buffer.
/// * `active_vfs` - Optional [`coblang_fileio::MemoryVfs`] store.
///
/// # Errors
///
/// Returns `CoblangError::from` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn write_spill_run_bytes(
    path: &Path,
    buf: &[u8],
    active_vfs: Option<&coblang_fileio::MemoryVfs>,
) -> Result<()> {
    if let Some(vfs) = active_vfs {
        use coblang_fileio::VirtualFsBackend as _;
        vfs.mount_file(path, buf);
        return Ok(());
    }
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        /// `FILE_FLAG_SEQUENTIAL_SCAN | FILE_FLAG_TEMPORARY` (`0x0800_0100`).
        const NTFS_SPILL_FLAGS: u32 = 0x0800_0100;
        opts.custom_flags(NTFS_SPILL_FLAGS);
    }
    let mut file = opts.open(path)?;
    file.write_all(buf).map_err(CoblangError::from)
}

/// Encodes `arena`'s sorted records with `SPILL_MAGIC` header, length-prefixed frames, and `0_u32` EOF sentinel,
/// writing the buffer to `path`.
///
/// # Arguments
///
/// * `path` - Destination spill file path.
/// * `arena` - Sorted [`RecordArena`] to persist.
/// * `active_vfs` - Optional [`coblang_fileio::MemoryVfs`] store.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
fn write_arena_run_file(
    path: &Path,
    arena: &RecordArena,
    active_vfs: Option<&coblang_fileio::MemoryVfs>,
) -> Result<()> {
    let total_payload = arena.payload_len().saturating_add(arena.len() * 4);
    let mut buf = Vec::with_capacity(SPILL_MAGIC.len() + total_payload + 4);
    buf.extend_from_slice(SPILL_MAGIC);
    for &entry in &arena.entries {
        append_framed_record(&mut buf, arena.record_slice(entry));
    }
    buf.extend_from_slice(&0_u32.to_le_bytes());
    write_spill_run_bytes(path, &buf, active_vfs)
}

/// Appends one `u32` little-endian length prefix + record bytes onto `buf`.
///
/// # Arguments
///
/// * `buf` - Destination byte buffer.
/// * `record` - Validated record bytes (`1..=64 MiB`).
fn append_framed_record(buf: &mut Vec<u8>, record: &[u8]) {
    let len_u32 = u32::try_from(record.len()).unwrap_or(u32::MAX);
    buf.extend_from_slice(&len_u32.to_le_bytes());
    buf.extend_from_slice(record);
}

/// Merges `chunk_paths` via [`KWayMergeCursor`] into a single compacted spill file at `dest_path`,
/// removing the consumed `chunk_paths`.
///
/// # Arguments
///
/// * `chunk_paths` - Input spill run paths for this compaction batch.
/// * `dest_path` - Output compacted spill run path.
/// * `bounds` - Validated `SD` record bounds.
/// * `comparator` - Active [`SortComparator`].
/// * `active_vfs` - Optional [`coblang_fileio::MemoryVfs`] store.
///
/// # Errors
///
/// Returns `CoblangError` if `next_record` or a downstream fallible operation fails.
fn merge_chunk_to_file(
    chunk_paths: Vec<PathBuf>,
    dest_path: &Path,
    bounds: RecordLengthBounds,
    comparator: &SortComparator,
    active_vfs: Option<&coblang_fileio::MemoryVfs>,
) -> Result<()> {
    let mut cursor = KWayMergeCursor::open(chunk_paths, bounds, comparator, active_vfs.cloned())?;
    let mut out_bytes = Vec::from(SPILL_MAGIC);
    while let Some(rec) = cursor.next_record(comparator)? {
        append_framed_record(&mut out_bytes, &rec);
    }
    out_bytes.extend_from_slice(&0_u32.to_le_bytes());
    cursor.remove_backing_files();
    write_spill_run_bytes(dest_path, &out_bytes, active_vfs)
}

/// Opens a spill run file (from disk or `active_vfs`) and verifies its 8-byte `SPILL_MAGIC` header.
///
/// # Arguments
///
/// * `path` - Spill run file path.
/// * `active_vfs` - Optional [`coblang_fileio::MemoryVfs`] store.
///
/// # Errors
///
/// Returns `CoblangError::Io`, `CoblangError::SortMerge` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn open_spill_run(
    path: &Path,
    active_vfs: Option<&coblang_fileio::MemoryVfs>,
) -> Result<SpillRunReader> {
    let mut reader = if let Some(vfs) = active_vfs {
        use coblang_fileio::VirtualFsBackend as _;
        let bytes = vfs.read_file(path).ok_or_else(|| {
            CoblangError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("virtual spill run not found: `{}`", path.display()),
            ))
        })?;
        SpillRunReader::Memory(std::io::Cursor::new(bytes))
    } else {
        let mut opts = fs::OpenOptions::new();
        opts.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            /// `FILE_FLAG_SEQUENTIAL_SCAN` (`0x0800_0000`) for k-way sequential spill merge.
            const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
            opts.custom_flags(FILE_FLAG_SEQUENTIAL_SCAN);
        }
        let file = opts.open(path)?;
        SpillRunReader::Disk(BufReader::new(file))
    };
    let mut magic = [0_u8; 8];
    reader.read_exact(&mut magic)?;
    if &magic != SPILL_MAGIC {
        return Err(CoblangError::SortMerge {
            message: format!("invalid spill run header magic in `{}`", path.display()),
        });
    }
    Ok(reader)
}

/// Reads one length-prefixed record frame from `reader`, returning `Ok(None)` at the `0_u32` EOF sentinel.
///
/// # Arguments
///
/// * `reader` - Open spill run stream positioned at a frame boundary.
/// * `bounds` - Validated `SD` record length bounds.
///
/// # Errors
///
/// Returns `CoblangError::SortMerge` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn read_run_record(reader: &mut dyn Read, bounds: RecordLengthBounds) -> Result<Option<Vec<u8>>> {
    let mut len_bytes = [0_u8; 4];
    reader.read_exact(&mut len_bytes)?;
    let raw_len = u32::from_le_bytes(len_bytes);
    if raw_len == 0 {
        return Ok(None);
    }
    let rec_len = usize::try_from(raw_len).unwrap_or(usize::MAX);
    if rec_len < bounds.min_bytes() || rec_len > bounds.max_bytes() {
        return Err(CoblangError::SortMerge {
            message: format!(
                "corrupt spill record length {rec_len} outside {}..={}",
                bounds.min_bytes(),
                bounds.max_bytes()
            ),
        });
    }
    let mut payload = vec![0_u8; rec_len];
    reader.read_exact(&mut payload)?;
    Ok(Some(payload))
}
