//! Bounded-memory `SortSession` supporting in-memory sort, k-way external spill-file merge
//! when exceeding `COB_SORT_MEMORY`, pre-sorted `MERGE` streams, and `SORT-RETURN` early abort.

/// Submodule `merge_tree` of `session`.
mod merge_tree;
/// Submodule `run_spiller` of `session`.
mod run_spiller;

use crate::comparator::SortComparator;
use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;

/// Initial contiguous byte capacity (`64 KiB`) reserved when a [`RecordArena`] receives its first record.
const INITIAL_ARENA_CAPACITY_BYTES: usize = 64 * 1024;

/// Bounded growth increment (`256 KiB`) when expanding [`RecordArena::payload_bytes`] to avoid `2x` RSS overshoot.
const ARENA_PAYLOAD_STEP_BYTES: usize = 256 * 1024;

/// Initial entry capacity (`2,048` entries = `40 KiB`) reserved when a [`RecordArena`] receives its first record.
const INITIAL_ARENA_ENTRIES: usize = 2048;

/// Bounded growth increment (`8,192` entries = `160 KiB`) when expanding [`RecordArena::entries`].
const ARENA_ENTRIES_STEP: usize = 8192;

/// Bit `31` flag in [`ArenaRecordEntry::byte_len_and_valid`] indicating `FastPrefixValidity::Valid`.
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

/// Validated `SD` record length range (`1 <= min_bytes <= max_bytes <= MAX_RECORD_BYTES`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RecordLengthBounds {
    /// Minimum legal record byte length (`>= 1`).
    min_bytes: usize,
    /// Maximum legal record byte length (`>= min_bytes`).
    max_bytes: usize,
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

/// Entry inside [`MergeHeap`] pairing a record with its source run index (`0..fan_in`).
#[derive(Debug)]
struct HeapNode {
    /// Current head record bytes of `run_index`.
    record: Vec<u8>,
    /// Zero-based run ordinal used for deterministic FIFO / `MERGE USING` tie-breaking.
    run_index: usize,
}

/// Zero-`Arc` binary min-heap ordering [`HeapNode`]s by `(comparator, run_index)`.
#[derive(Debug, Default)]
struct MergeHeap {
    /// Contiguous binary heap array (`nodes[0]` is minimum).
    nodes: Vec<HeapNode>,
}

/// Backing stream reader for an external `SORT` / `MERGE` spill run.
#[derive(Debug)]
enum SpillRunReader {
    /// OS filesystem buffered spill reader.
    Disk(BufReader<File>),
    /// In-memory VFS spill byte cursor.
    Memory(std::io::Cursor<Vec<u8>>),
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
