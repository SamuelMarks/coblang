//! `ORGANIZATION IS RELATIVE` file engine keyed by 1-based `RELATIVE KEY` with slot-occupancy
//! flags, `SEQUENTIAL` / `RANDOM` / `DYNAMIC` access modes, `START` (`=`, `>`, `>=`, `<`, `<=`),
//! `READ NEXT` / `READ PREVIOUS` / keyed `READ`, `WRITE`, `REWRITE`, `DELETE`, and record locking.

/// Submodule `journal_and_ops` of `relative`.
mod journal_and_ops;
/// Submodule `slot_engine` of `relative`.
mod slot_engine;

use crate::status::{ConnectorLifecycle, ConnectorStateMachine};
use crate::storage::{FileLockRegistry, RandomAccessStream, StorageBackend};
use crate::types::{
    AccessMode, FileOptionality, LockMode, ReadLockPolicy, RecordLayout, ReelMediumKind,
    RelativeSlotKey,
};
use coblang_common::{CoblangError, DigitCount, FileConnectorId, FileStatusCode, FileStatusKind};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Slot-header byte marking an unoccupied or deleted slot (`0x00`).
const SLOT_EMPTY: u8 = 0x00;

/// Slot-header byte marking a live occupied slot (`0x01`).
const SLOT_OCCUPIED: u8 = 0x01;

/// Fixed 5-byte per-slot prefix (`1` occupancy flag byte + `4`-byte big-endian payload length).
const SLOT_HEADER_LEN: usize = 5;

/// Configuration of a [`RelativeFileEngine`].
#[derive(Debug, Clone)]
pub struct RelativeFileConfig {
    /// Logical COBOL file connector name.
    pub file_name: String,
    /// Unique file connector identifier for multi-connector lock coordination.
    pub connector_id: FileConnectorId,
    /// `SELECT [OPTIONAL]` presence policy.
    pub optionality: FileOptionality,
    /// Declared `ACCESS MODE IS {SEQUENTIAL | RANDOM | DYNAMIC}`.
    pub access_mode: AccessMode,
    /// Fixed or variable (`RECORD IS VARYING ... DEPENDING ON`) record layout.
    pub record_layout: RecordLayout,
    /// Optional decimal digit capacity of `RELATIVE KEY` (governs `"14"` on `READ` & `"24"` on `WRITE`).
    pub key_digits: Option<DigitCount>,
    /// Optional hard maximum 1-based slot capacity (`"24"` `BoundaryViolation24` when exceeded).
    pub max_slots: Option<u64>,
    /// Physical medium kind (`NonReelDisk` vs `ReelTape`).
    pub medium: ReelMediumKind,
    /// File and record locking mode (`Automatic`, `Manual`, `Exclusive`).
    pub lock_mode: LockMode,
}

/// Outcome returned by sequential or random `READ` on [`RelativeFileEngine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelativeReadOutcome {
    /// Resulting two-character `FILE STATUS` (`"00"`, `"04"`, `"10"`, `"14"`, `"23"`, `"30"`, `"46"`, `"47"`, `"51"`).
    pub status: FileStatusCode,
    /// One-based `RELATIVE KEY` of the read record (`Some` on `"00"` / `"04"`).
    pub slot_key: Option<RelativeSlotKey>,
    /// Record payload bytes (`Some` on `"00"` / `"04"`).
    pub record: Option<Vec<u8>>,
    /// Active payload byte length (`DEPENDING ON` target value).
    pub actual_len: Option<usize>,
}

/// Outcome returned by sequential or keyed `WRITE` on [`RelativeFileEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelativeWriteOutcome {
    /// Resulting two-character `FILE STATUS` (`"00"`, `"22"`, `"24"`, `"30"`, `"44"`, `"48"`, `"51"`).
    pub status: FileStatusCode,
    /// Assigned or confirmed 1-based `RELATIVE KEY` (`Some` on `"00"`).
    pub slot_key: Option<RelativeSlotKey>,
}

/// ISO COBOL File Position Indicator (`FPI`) state for relative sequential traversal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RelativeFpi {
    /// Initial state after `OPEN INPUT` / `OPEN I-O`: `READ NEXT` scans `>= 1`; `READ PREVIOUS` hits `"10"`.
    BeforeFirst,
    /// Positioned directly at `slot` by `START`: immediate `READ NEXT` OR `READ PREVIOUS` reads `slot`.
    AtStartTarget(RelativeSlotKey),
    /// Positioned after reading or deleting `slot`: `READ NEXT` scans `> slot`; `READ PREVIOUS` scans `< slot`.
    AfterSlot(u64),
}

/// Active stream or virtual-absent handle inside [`RelativeSession`].
#[derive(Debug)]
enum ActiveRelativeHandle {
    /// Open random-access slot stream.
    Stream(Box<dyn RandomAccessStream>),
    /// Opened `INPUT` on a non-existent `SELECT OPTIONAL` file (`"05"`).
    OptionalAbsentInput,
}

/// Unified open-session state coupling `path` and `handle`.
#[derive(Debug)]
struct RelativeSession {
    /// Resolved physical path registered in [`FileLockRegistry`].
    path: PathBuf,
    /// Active stream or virtual-absent handle.
    handle: ActiveRelativeHandle,
}

/// Decoded contents of a single physical slot on disk.
#[derive(Debug)]
enum DecodedSlot {
    /// Slot byte 0 is `0x00` (unoccupied or deleted).
    Empty,
    /// Slot byte 0 is `0x01` with stored payload length and raw payload buffer.
    Occupied {
        /// Stored `u32` payload length from bytes `1..5`.
        stored_len: usize,
        /// Full `max_bytes` payload slice from bytes `5..stride`.
        raw_payload: Vec<u8>,
    },
}

/// Internal low-level slot error distinguishing raw [`CoblangError`] from protocol [`FileStatusKind`].
#[derive(Debug)]
enum SlotOpError {
    /// Underlying storage stream error.
    Storage(CoblangError),
    /// Direct status code (`"23"`, `"24"`, `"30"`).
    Status(FileStatusKind),
}

/// Slot-level delta undo log for `O(dirty_slots)` `COMMIT` and `ROLLBACK` on `ORGANIZATION IS RELATIVE` (`Phase G2`).
#[derive(Debug, Default)]
pub struct RelativeSlotJournal {
    /// Committed file byte length prior to the first mutation in the active transaction (`None` when clean).
    original_byte_len: Option<u64>,
    /// Fixed slot stride (`5 + max_bytes`) captured when the transaction became dirty.
    slot_stride: usize,
    /// Pre-mutation raw `slot_stride`-byte images keyed by 1-based slot index.
    slot_before_images: BTreeMap<u64, Vec<u8>>,
}

/// Low-level file target port used by [`RelativeSlotJournal::rollback_with_target`].
pub trait RelativeRollbackTarget {
    /// Positions the write cursor to `offset` bytes from the start of the file.
    ///
    /// # Arguments
    ///
    /// * `offset` - Zero-based byte offset.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if seeking fails.
    fn seek_start(&mut self, offset: u64) -> coblang_common::Result<u64>;

    /// Writes `bytes` at the current cursor position.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Pre-mutation slot image bytes.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if writing fails.
    fn write_slot(&mut self, bytes: &[u8]) -> coblang_common::Result<()>;

    /// Truncates or sets the file length to `len` bytes.
    ///
    /// # Arguments
    ///
    /// * `len` - Original committed byte length.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if truncating fails.
    fn truncate_len(&mut self, len: u64) -> coblang_common::Result<()>;
}

/// Pure-Rust `ORGANIZATION IS RELATIVE` slot-addressed file engine (`Milestone M14`).
#[derive(Debug)]
pub struct RelativeFileEngine {
    /// Connector configuration.
    config: RelativeFileConfig,
    /// Underlying storage backend.
    backend: Box<dyn StorageBackend>,
    /// Shared multi-connector lock coordinator.
    locks: FileLockRegistry,
    /// Connector protocol state machine.
    state: ConnectorStateMachine,
    /// Active open session (`None` iff closed).
    session: Option<RelativeSession>,
    /// Relative File Position Indicator (`FPI`).
    fpi: RelativeFpi,
    /// Next 1-based slot number assigned by sequential `WRITE` (`OPEN OUTPUT` / `OPEN EXTEND`).
    next_sequential_write_slot: u64,
    /// Single-record automatic lock held by this connector (`LockMode::Automatic`).
    auto_locked_slot: Option<u64>,
    /// Optional slot-level delta undo journal for `O(dirty_slots)` `COMMIT` / `ROLLBACK`.
    undo_journal: Option<Arc<Mutex<RelativeSlotJournal>>>,
}

/// Bundles parameters for `apply_read_locks`.
struct ReadLockRequest<'a> {
    /// Physical path of open file.
    path: &'a Path,
    /// Connector identifier.
    connector: FileConnectorId,
    /// Connector [`LockMode`].
    lock_mode: LockMode,
    /// Connector [`ConnectorLifecycle`].
    lifecycle: ConnectorLifecycle,
    /// Statement [`ReadLockPolicy`].
    policy: ReadLockPolicy,
    /// One-based slot being read.
    slot_num: u64,
}
