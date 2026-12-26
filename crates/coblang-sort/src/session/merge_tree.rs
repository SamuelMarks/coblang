//! Cohesive `merge_tree` submodule for `session`.

use super::{
    ARENA_ENTRIES_STEP, ARENA_PAYLOAD_STEP_BYTES, ArenaRecordEntry, DEFAULT_MAX_MERGE_FAN_IN,
    ENTRY_BYTE_LEN_MASK, ENTRY_PREFIX_VALID_BIT, INITIAL_ARENA_CAPACITY_BYTES,
    INITIAL_ARENA_ENTRIES, NEXT_SESSION_NONCE, RecordArena, RecordLengthBounds, SortMemoryLimit,
    SortReturnStatus, SortSession, SortSessionConfig, SortSessionState, SpillStoragePolicy,
};
use crate::alphabet::AlphabetTable;
use crate::comparator::{
    CompositeKeyFastPrefix, FastPrefixValidity, PrimaryKeyFastPrefix, SortComparator,
};
use coblang_common::{CoblangError, Result};
use core::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering as AtomicOrdering;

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
    pub(super) fn ensure_append_capacity(&mut self, rec_len: usize) {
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
    pub(super) fn sort_entries_with_order(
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
pub(super) fn tie_break_seq(key_ord: Ordering, a_seq: u32, b_seq: u32, in_order: bool) -> Ordering {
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
pub(super) fn compare_arena_entries(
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
    pub(super) fn new_with_state(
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
}
