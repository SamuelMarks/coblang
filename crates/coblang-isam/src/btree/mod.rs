//! Order-$B$ B+Tree index structures, doubly-linked leaf cursors, composite/split key routing,
//! FIFO duplicate alternate keys, generic `START`, and transactional COBOL `INDEXED` verbs (`M15`).

/// Submodule `cursors_and_locks` of `btree`.
mod cursors_and_locks;
/// Submodule `keys_and_search` of `btree`.
mod keys_and_search;
/// Submodule `mutations` of `btree`.
mod mutations;

use crate::page::{
    CleanPageCacheCapacity, DiskAccessPerm, DuplicateKeyPolicy, IsamSchema, KeyIndexId,
    MAX_ALTERNATE_KEYS, MemoryDisk, PAGE_PAYLOAD_BYTES, PageId, PageIo, PageWritePolicy, Pager,
    SharedCacheCoherency, SlotIndex,
};
use coblang_common::{FileConnectorId, RecordLockSlotOffset, Result};
use coblang_fileio::{FileLockRegistry, LockMode};
use std::path::PathBuf;

pub use self::keys_and_search::cmp_key_seq;

/// Maximum payload byte length stored inline inside a [`BTreeLeafNode`] entry (`768` bytes).
///
/// Payloads larger than `768` bytes spill into chained `PageKind::RecordPayload` pages.
pub const MAX_INLINE_VALUE_BYTES: usize = 768;

/// Maximum serialized separator byte budget inside a [`BTreeInternalNode`] (`4062` bytes).
pub const INTERNAL_PAYLOAD_CAPACITY: usize = PAGE_PAYLOAD_BYTES - 10;

/// Maximum serialized entry byte budget inside a [`BTreeLeafNode`] (`4054` bytes).
pub const LEAF_PAYLOAD_CAPACITY: usize = PAGE_PAYLOAD_BYTES - 18;

/// Byte occupancy threshold below which a non-root leaf triggers borrow or merge (`1350` bytes).
pub const LEAF_UNDERFLOW_BYTES: usize = 1350;

/// Byte occupancy threshold below which a non-root internal node triggers borrow or merge (`1350` bytes).
pub const INTERNAL_UNDERFLOW_BYTES: usize = 1350;

/// Relational operator for COBOL `START file KEY IS <relation> data-name`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartRelation {
    /// `KEY IS =` / `EQUAL TO` (exact full-key or generic prefix equality).
    Equal,
    /// `KEY IS >` / `GREATER THAN` (strictly greater full key or generic prefix).
    Greater,
    /// `KEY IS >=` / `NOT LESS THAN` / `GREATER THAN OR EQUAL TO`.
    GreaterOrEqual,
    /// `KEY IS <` / `LESS THAN` (COBOL 2002/2023 backward positioning at greatest key `< prefix`).
    Less,
    /// `KEY IS <=` / `NOT GREATER THAN` / `LESS THAN OR EQUAL TO` (greatest key `<= prefix`).
    LessOrEqual,
}

/// COBOL `ACCESS MODE` clause governing permissible statements on an [`IsamFile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IsamAccessMode {
    /// `ACCESS MODE IS SEQUENTIAL`.
    Sequential,
    /// `ACCESS MODE IS RANDOM`.
    Random,
    /// `ACCESS MODE IS DYNAMIC`.
    Dynamic,
}

/// COBOL `OPEN` mode for an `ORGANIZATION IS INDEXED` file connector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IsamOpenMode {
    /// `OPEN INPUT` (read-only).
    Input,
    /// `OPEN OUTPUT` (creates or truncates the indexed file).
    Output,
    /// `OPEN I-O` (bidirectional read/write/rewrite/delete).
    Io,
    /// `OPEN EXTEND` (sequential ascending primary-key append).
    Extend,
}

/// Presence of `SELECT OPTIONAL` on an indexed file connector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileOptionality {
    /// Mandatory file (`OPEN INPUT`/`I-O`/`EXTEND` on missing file returns `"35"`).
    Required,
    /// `SELECT OPTIONAL` (`OPEN INPUT` returns `"05"` at EOF; `OPEN I-O`/`EXTEND` creates with `"05"`).
    Optional,
}

/// Disposition supplied to `CLOSE` (`CLOSE file` vs `CLOSE file WITH LOCK`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloseDisposition {
    /// Normal `CLOSE` allowing subsequent `OPEN` in the same run unit.
    Normal,
    /// `CLOSE WITH LOCK` permanently locking the connector for the remainder of the run unit (`"38"`).
    WithLock,
}

/// Value representation inside a [`LeafEntry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeafValue {
    /// Payload stored inline inside the 4096-byte leaf page (`<= MAX_INLINE_VALUE_BYTES`).
    Inline(Vec<u8>),
    /// Payload stored across chained `PageKind::RecordPayload` pages.
    Overflow {
        /// Total unchunked byte length of the overflow payload.
        total_len: u32,
        /// Head [`PageId`] of the overflow chain.
        first_page: PageId,
    },
}

/// Single sorted `(key, seq) -> value` cell stored inside a [`BTreeLeafNode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeafEntry {
    /// Collation-encoded index key (`1..=MAX_KEY_BYTES`).
    pub key: Vec<u8>,
    /// `0` for `Unique` indices; monotonic `>= 1` FIFO sequence number for `AllowedFifo` indices.
    pub seq: u64,
    /// Associated inline or overflow payload.
    pub value: LeafValue,
}

/// Doubly-linked B+Tree leaf page (`PageKind::BTreeLeaf`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BTreeLeafNode {
    /// Optional predecessor leaf page in ascending key order.
    pub prev_leaf: Option<PageId>,
    /// Optional successor leaf page in ascending key order.
    pub next_leaf: Option<PageId>,
    /// Strictly ascending `(key, seq)` entries.
    pub entries: Vec<LeafEntry>,
}

/// Routing separator key `(key, seq)` inside a [`BTreeInternalNode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeparatorKey {
    /// Collation-encoded separator key bytes (`1..=MAX_KEY_BYTES`).
    pub key: Vec<u8>,
    /// FIFO tie-breaker sequence number (`0` for `Unique` trees).
    pub seq: u64,
}

/// Order-$B$ B+Tree internal routing page (`PageKind::BTreeInternal`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BTreeInternalNode {
    /// Child page pointers (`separators.len() + 1` elements).
    pub children: Vec<PageId>,
    /// Strictly ascending separator keys (`>= 1`).
    pub separators: Vec<SeparatorKey>,
}

/// Decoded B+Tree node returned during root-to-leaf descent.
enum AnyBTreeNode {
    /// Internal routing node.
    Internal(BTreeInternalNode),
    /// Doubly-linked leaf node.
    Leaf(BTreeLeafNode),
}

/// Epoch-validated physical `(leaf_id, slot)` hint enabling $O(1)$ bidirectional sequential reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LeafCursorHint {
    /// Tree mutation epoch when `leaf_id` and `slot` were recorded.
    epoch: u64,
    /// Physical leaf [`PageId`].
    leaf_id: PageId,
    /// Zero-based [`SlotIndex`] inside `leaf_id`.
    slot: SlotIndex,
}

/// Located leaf entry bundled with its `O(1)` physical cursor coordinates.
struct LocatedLeafEntry {
    /// Physical leaf [`PageId`].
    leaf_id: PageId,
    /// Zero-based [`SlotIndex`] inside `leaf_id`.
    slot: SlotIndex,
    /// Cloned [`LeafEntry`].
    entry: LeafEntry,
}

/// Inclusive vs exclusive bound selector for forward/backward B+Tree range probes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BoundInclusion {
    /// Include entries equal to `(target_key, target_seq)` (`>=` or `<=`).
    Inclusive,
    /// Strictly exclude `(target_key, target_seq)` (`>` or `<`).
    Exclusive,
}

/// Result of a root-to-leaf B+Tree search traversal.
struct LeafDescent {
    /// Ancestor `(internal_page_id, child_slot_index)` stack from root down to leaf parent.
    path: Vec<(PageId, usize)>,
    /// Located leaf [`PageId`].
    leaf_id: PageId,
    /// Decoded [`BTreeLeafNode`].
    leaf: BTreeLeafNode,
}

/// Abstract factory opening or creating [`PageIo`] handles across `OPEN` / `CLOSE` cycles.
pub trait PageIoFactory: std::fmt::Debug {
    /// Returns `true` if the backing physical or virtual file currently exists.
    fn exists(&self) -> bool;

    /// Opens an existing backing store with `perm` access flags.
    ///
    /// # Arguments
    ///
    /// * `perm` - Read-only (`OPEN INPUT`) vs read-write (`OPEN I-O` / `EXTEND`) flag.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if opening the existing store fails.
    fn open_existing(&self, perm: DiskAccessPerm) -> Result<Box<dyn PageIo>>;

    /// Creates or truncates the backing store for `OPEN OUTPUT` (or `OPTIONAL` `I-O`/`EXTEND`).
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if creating or truncating the store fails.
    fn create_truncated(&self) -> Result<Box<dyn PageIo>>;
}

/// Filesystem [`PageIoFactory`] backed by an OS [`PathBuf`].
#[derive(Debug, Clone)]
pub struct DiskIoFactory {
    /// Target filesystem path.
    path: PathBuf,
}

/// In-memory [`PageIoFactory`] backed by a cloneable [`MemoryDisk`].
#[derive(Debug, Clone)]
pub struct MemoryIoFactory {
    /// Shared virtual file handle.
    disk: MemoryDisk,
}

/// [`PageIoFactory`] backed by a virtual file path inside [`coblang_fileio::MemoryVfs`].
#[derive(Debug, Clone)]
pub struct VfsIoFactory {
    /// Shared virtual file system store.
    vfs: coblang_fileio::MemoryVfs,
    /// Target virtual file path.
    path: PathBuf,
}

/// Logical state of the ISO COBOL File Position Indicator (FPI).
#[derive(Debug, Clone)]
enum FpiPosition {
    /// Positioned prior to the first logical record (`OPEN INPUT` / `OPEN I-O`).
    BeforeFirst,
    /// Positioned directly AT `(key, seq)` by a `START` statement.
    PositionedAt {
        /// Target collation-encoded key.
        key: Vec<u8>,
        /// Target FIFO sequence number.
        seq: u64,
        /// Physical leaf hint for $O(1)$ read.
        hint: LeafCursorHint,
    },
    /// Positioned immediately after reading `(key, seq)`.
    PositionedAfterRead {
        /// Last-read collation-encoded key.
        key: Vec<u8>,
        /// Last-read FIFO sequence number.
        seq: u64,
        /// Physical leaf hint for $O(1)$ next/previous step.
        hint: LeafCursorHint,
    },
    /// Reached `AT END` (`"10"`) or invalidated by an unsuccessful `START` / keyed `READ` (`"46"` on next seq read).
    ExhaustedOrInvalid,
}

/// Active paged session state inside an [`IsamFile`].
#[derive(Debug)]
struct ActiveSession {
    /// Open mode (`Input`, `Output`, `Io`, `Extend`).
    mode: IsamOpenMode,
    /// Verified 4096-byte page manager.
    pager: Pager,
    /// Per-tree mutation generation counters (`0` = primary, `1..=16` = alternate).
    epochs: [u64; MAX_ALTERNATE_KEYS + 1],
    /// Current COBOL Key of Reference (`KeyIndexId::PRIMARY` initially on `OPEN`).
    key_of_ref: KeyIndexId,
    /// Current COBOL File Position Indicator state.
    fpi: FpiPosition,
    /// Primary sort key of the most recently `READ` record (for `SEQUENTIAL` `REWRITE`/`DELETE` `"43"`/`"21"`).
    last_read_primary_key: Option<Vec<u8>>,
    /// Highest primary sort key written so far in `SEQUENTIAL` `OUTPUT`/`EXTEND` (`"21"` check).
    last_seq_written_primary_key: Option<Vec<u8>>,
}

/// Open session variant inside [`IsamFile`], making missing-optional `INPUT` states strongly typed.
#[derive(Debug)]
enum SessionState {
    /// `SELECT OPTIONAL` opened `INPUT` when the backing file did not exist (`"05"`).
    OptionalMissingInput {
        /// `true` once `AT END` (`"10"`) or failed `START`/`READ KEY` (`"23"`) has occurred.
        exhausted: bool,
    },
    /// Backed by an initialized or opened [`Pager`].
    Active(Box<ActiveSession>),
}

/// Planned per-alternate-key mutation computed during `REWRITE` validation.
struct AltRewritePlan {
    /// Target alternate B+Tree selector.
    alt_id: KeyIndexId,
    /// Uniqueness vs FIFO-duplicate policy.
    policy: DuplicateKeyPolicy,
    /// Previous collation-encoded alternate key.
    old_sort_key: Vec<u8>,
    /// Previous FIFO sequence number in `alt_id` (`u64::MAX` when previously suppressed).
    old_seq: u64,
    /// Replacement collation-encoded alternate key.
    new_sort_key: Vec<u8>,
    /// Whether the old alternate B+Tree entry must be removed.
    remove_old: bool,
    /// Whether the new alternate B+Tree entry must be inserted.
    insert_new: bool,
}

/// Direction of a sequential `READ` operation.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SeqReadDir {
    /// Forward `READ` / `READ NEXT`.
    Next,
    /// Backward `READ PREVIOUS`.
    Previous,
}

/// Dialect policy governing when File Status `"02"` (`SuccessDuplicateKey02`) is reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DuplicateStatusPolicy {
    /// ISO COBOL-85/2023: report `"02"` on `WRITE`, `REWRITE`, sequential `READ`, and random `READ` when duplicates exist.
    #[default]
    Iso85,
    /// `GnuCOBOL` BDB/VBISAM: report `"00"` on random `READ` and on `REWRITE` when duplicate alternate keys are unchanged.
    GnuBdb,
}

/// Record-lock coordination state bound to an [`IsamFile`] connector.
#[derive(Debug, Clone)]
struct IsamLockBinding {
    /// Shared intra-process & OS byte-range lock coordinator.
    locks: FileLockRegistry,
    /// Physical or virtual path registered in `locks`.
    path: PathBuf,
    /// Connector identifier owning locks in `locks`.
    connector: FileConnectorId,
    /// Active connector [`LockMode`] (`Automatic`, `Manual`, or `Exclusive`).
    lock_mode: LockMode,
    /// Most recent automatically acquired single-record lock slot (`None` under `WITH KEPT LOCK`).
    auto_locked_slot: Option<RecordLockSlotOffset>,
}

/// Stateful pure-Rust COBOL `ORGANIZATION IS INDEXED` (`ISAM`) file connector (`Milestone M15`).
#[derive(Debug)]
pub struct IsamFile {
    /// Storage factory creating/reopening `PageIo` handles.
    factory: Box<dyn PageIoFactory>,
    /// Original declared `FD` / `SELECT` schema metadata.
    declared_schema: IsamSchema,
    /// Effective active [`IsamSchema`] (may include undeclared physical alternate keys when `!strict_keycheck`).
    schema: IsamSchema,
    /// Optional mapping from declared alternate ordinal (`0..N`) to physical [`KeyIndexId`] under `!strict_keycheck`.
    key_id_remap: Option<Vec<KeyIndexId>>,
    /// Configured `ACCESS MODE` (`Sequential`, `Random`, or `Dynamic`).
    access_mode: IsamAccessMode,
    /// `SELECT` vs `SELECT OPTIONAL` behavior.
    optionality: FileOptionality,
    /// Whether `OPEN` requires all physical alternate keys to be declared (`COB_KEYCHECK`).
    strict_keycheck: bool,
    /// Dialect duplicate-key `"02"` reporting policy (`Iso85` vs `GnuBdb`).
    duplicate_status_policy: DuplicateStatusPolicy,
    /// Configured clean-page LRU buffer pool capacity applied on `OPEN`.
    clean_page_cache_capacity: CleanPageCacheCapacity,
    /// Cross-process `tx_generation` cache-coherency policy applied on `OPEN`.
    shared_coherency: SharedCacheCoherency,
    /// Dirty-page flush policy (`WriteThrough` vs `CoalesceDirtyPages`) applied on `OPEN`.
    write_policy: PageWritePolicy,
    /// Optional record-lock registry binding for `"51"` record locking across connectors and OS processes.
    lock_binding: Option<IsamLockBinding>,
    /// Set to `true` after `CLOSE WITH LOCK`, causing subsequent `OPEN` to return `"38"`.
    closed_with_lock: bool,
    /// Active open session (`None` when closed).
    session: Option<SessionState>,
}

/// Outcome of resolving `sess.fpi` during a sequential `READ NEXT` / `READ PREVIOUS`.
enum SeqLocateOutcome {
    /// FPI was already at `AT END` or invalidated (`"46"`).
    Exhausted46,
    /// Traversal reached end/beginning of index (`"10"`).
    AtEnd10,
    /// Located target entry (`"00"` or `"02"`).
    Found(LocatedLeafEntry),
}
