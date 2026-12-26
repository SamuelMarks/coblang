//! Cohesive `slot_engine` submodule for `relative`.

use super::journal_and_ops::{
    apply_read_locks, empty_read_outcome, find_start_slot, highest_occupied_slot,
    materialize_slot_payload, overwrite_existing_slot, read_occupied_slot_or_not_found,
    resolve_mutation_slot, scan_next_occupied, select_relative_open_request, write_new_keyed_slot,
    write_occupied_slot,
};
use super::{
    ActiveRelativeHandle, ReadLockRequest, RelativeFileConfig, RelativeFileEngine, RelativeFpi,
    RelativeReadOutcome, RelativeRollbackTarget, RelativeSession, RelativeSlotJournal,
    RelativeWriteOutcome, SLOT_HEADER_LEN, SlotOpError,
};
use crate::status::{
    ConnectorStateMachine, IoErrorContext, MutationPrecheckOutcome, PrecheckOutcome,
    PriorReadRecord, classify_storage_error,
};
use crate::storage::{FileLockRegistry, FilePresence, LockOutcome, OsFileSystem, StorageBackend};
use crate::types::{
    AccessMode, FileOptionality, FileOrganization, LockMode, OpenMode, ReadDirection,
    ReadLockPolicy, RecordLayout, ReelMediumKind, RelativeSlotKey, StartRelation,
};
use coblang_common::{CoblangError, FileConnectorId, FileStatusCode, FileStatusKind};
use std::fs::OpenOptions;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

impl RelativeFileConfig {
    /// Creates a standard disk-backed [`RelativeFileConfig`].
    ///
    /// # Arguments
    ///
    /// * `file_name` - Logical COBOL file connector name.
    /// * `connector_id` - Unique [`FileConnectorId`].
    /// * `access_mode` - Declared [`AccessMode`].
    /// * `record_layout` - Fixed or varying [`RecordLayout`].
    #[must_use]
    pub fn new(
        file_name: impl Into<String>,
        connector_id: FileConnectorId,
        access_mode: AccessMode,
        record_layout: RecordLayout,
    ) -> Self {
        Self {
            file_name: file_name.into(),
            connector_id,
            optionality: FileOptionality::Required,
            access_mode,
            record_layout,
            key_digits: None,
            max_slots: None,
            medium: ReelMediumKind::NonReelDisk,
            lock_mode: LockMode::Automatic,
        }
    }

    /// Returns the fixed byte stride of a single slot (`5 + record_layout.max_bytes()`).
    #[must_use]
    pub const fn slot_stride(&self) -> usize {
        SLOT_HEADER_LEN.saturating_add(self.record_layout.max_bytes())
    }
}

impl From<CoblangError> for SlotOpError {
    /// Wraps [`CoblangError`] into [`SlotOpError::Storage`].
    ///
    /// # Arguments
    ///
    /// * `err` - Source error.
    fn from(err: CoblangError) -> Self {
        Self::Storage(err)
    }
}

impl SlotOpError {
    /// Converts `self` into the canonical [`FileStatusKind`] under `context`.
    ///
    /// # Arguments
    ///
    /// * `context` - Statement I/O context.
    #[must_use]
    pub(super) fn into_status(self, context: IoErrorContext) -> FileStatusKind {
        match self {
            Self::Storage(err) => classify_storage_error(&err, context),
            Self::Status(kind) => kind,
        }
    }
}

impl RelativeRollbackTarget for std::fs::File {
    /// Seeks `self` to `SeekFrom::Start(offset)`.
    ///
    /// # Arguments
    ///
    /// * `offset` - Zero-based byte offset.
    fn seek_start(&mut self, offset: u64) -> coblang_common::Result<u64> {
        self.seek(SeekFrom::Start(offset)).map_err(CoblangError::Io)
    }

    /// Writes `bytes` via [`Write::write_all`].
    ///
    /// # Arguments
    ///
    /// * `bytes` - Pre-mutation slot image bytes.
    fn write_slot(&mut self, bytes: &[u8]) -> coblang_common::Result<()> {
        self.write_all(bytes).map_err(CoblangError::Io)
    }

    /// Resizes `self` via [`std::fs::File::set_len`].
    ///
    /// # Arguments
    ///
    /// * `len` - Original committed byte length.
    fn truncate_len(&mut self, len: u64) -> coblang_common::Result<()> {
        self.set_len(len).map_err(CoblangError::Io)
    }
}

impl RelativeSlotJournal {
    /// Creates a new shared empty [`RelativeSlotJournal`].
    #[must_use]
    pub fn shared() -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self::default()))
    }

    /// Returns `true` when uncommitted slot mutations have been recorded since the last `COMMIT`/`ROLLBACK`.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.original_byte_len.is_some()
    }

    /// Returns the number of distinct pre-existing slots whose before-images are stored in this delta log.
    #[must_use]
    pub const fn logged_slot_count(&self) -> usize {
        self.slot_before_images.len()
    }

    /// Clears all logged slot deltas on `COMMIT` (`O(1)`).
    pub fn commit_checkpoint(&mut self) {
        self.original_byte_len = None;
        self.slot_stride = 0;
        self.slot_before_images.clear();
    }

    /// Replays all logged slot before-images onto `target` and truncates newly appended slots.
    ///
    /// # Arguments
    ///
    /// * `target` - Mutable [`RelativeRollbackTarget`] receiving restored slot images.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if seeking, writing, or truncating `target` fails.
    pub fn rollback_with_target(
        &mut self,
        target: &mut dyn RelativeRollbackTarget,
    ) -> coblang_common::Result<bool> {
        let Some(orig_len) = self.original_byte_len.take() else {
            return Ok(false);
        };
        let stride = self.slot_stride as u64;
        let images = std::mem::take(&mut self.slot_before_images);
        self.slot_stride = 0;
        for (slot_num, raw_bytes) in images.into_iter().rev() {
            let offset = slot_num.saturating_sub(1).saturating_mul(stride);
            let _ignored = target.seek_start(offset)?;
            target.write_slot(&raw_bytes)?;
        }
        target.truncate_len(orig_len)?;
        Ok(true)
    }

    /// Replays all logged slot before-images onto `path` and truncates newly appended slots (`O(dirty_slots)` `ROLLBACK`).
    ///
    /// # Arguments
    ///
    /// * `path` - Physical path of the `RELATIVE` file on disk.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if opening, seeking, writing, or truncating `path` fails.
    pub fn rollback_on_path(&mut self, path: &Path) -> coblang_common::Result<bool> {
        if !self.is_active() {
            return Ok(false);
        }
        let mut file = match OpenOptions::new().read(true).write(true).open(path) {
            Ok(f) => f,
            Err(err) => {
                self.commit_checkpoint();
                return Err(CoblangError::Io(err));
            }
        };
        self.rollback_with_target(&mut file)
    }
}

impl RelativeFileEngine {
    /// Constructs a [`RelativeFileEngine`] backed by the host [`OsFileSystem`].
    ///
    /// # Arguments
    ///
    /// * `config` - Connector configuration.
    #[must_use]
    pub fn new(config: RelativeFileConfig) -> Self {
        Self::with_backend(config, Box::new(OsFileSystem), FileLockRegistry::new())
    }

    /// Constructs a [`RelativeFileEngine`] with an explicit boxed [`StorageBackend`] and [`FileLockRegistry`].
    ///
    /// # Arguments
    ///
    /// * `config` - Connector configuration.
    /// * `backend` - Pluggable storage backend.
    /// * `locks` - Shared multi-connector lock registry.
    #[must_use]
    pub fn with_backend(
        config: RelativeFileConfig,
        backend: Box<dyn StorageBackend>,
        locks: FileLockRegistry,
    ) -> Self {
        let state = ConnectorStateMachine::new(
            FileOrganization::Relative,
            config.access_mode,
            config.medium,
        );
        Self {
            config,
            backend,
            locks,
            state,
            session: None,
            fpi: RelativeFpi::BeforeFirst,
            next_sequential_write_slot: 1,
            auto_locked_slot: None,
            undo_journal: None,
        }
    }

    /// Attaches or detaches a shared [`RelativeSlotJournal`] for `O(dirty_slots)` transactional `ROLLBACK`.
    ///
    /// # Arguments
    ///
    /// * `journal` - Optional shared [`RelativeSlotJournal`].
    pub fn set_undo_journal(&mut self, journal: Option<Arc<Mutex<RelativeSlotJournal>>>) {
        self.undo_journal = journal;
    }

    /// Returns the most recently recorded [`FileStatusCode`] on this connector.
    #[must_use]
    pub const fn last_status(&self) -> FileStatusCode {
        self.state.last_status_code()
    }

    /// Returns the 1-based slot positioned by the most recent `START` or `READ` (`None` before first).
    #[must_use]
    pub const fn positioned_slot(&self) -> Option<u64> {
        match self.fpi {
            RelativeFpi::BeforeFirst => None,
            RelativeFpi::AtStartTarget(k) => Some(k.get()),
            RelativeFpi::AfterSlot(s) => Some(s),
        }
    }

    /// Returns the count of record locks currently held by this connector.
    #[must_use]
    pub fn held_lock_count(&self) -> usize {
        self.session.as_ref().map_or(0, |sess| {
            self.locks
                .held_lock_count(&sess.path, self.config.connector_id)
        })
    }

    /// Releases all record locks currently held by this connector (`UNLOCK file`).
    pub fn unlock_records(&mut self) -> FileStatusCode {
        if let Some(sess) = self.session.as_ref() {
            self.locks
                .release_all_record_locks(&sess.path, self.config.connector_id);
        }
        self.auto_locked_slot = None;
        self.state.record_status(FileStatusKind::Success00)
    }

    /// Executes `OPEN {INPUT | OUTPUT | I-O | EXTEND}` on `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - Resolved filesystem path.
    /// * `mode` - Requested [`OpenMode`].
    pub fn open(&mut self, path: &Path, mode: OpenMode) -> FileStatusCode {
        if let PrecheckOutcome::Rejected(kind) = self.state.precheck_open(mode) {
            return kind.code();
        }
        if let LockOutcome::Denied(kind) =
            self.locks
                .register_open(path, self.config.connector_id, self.config.lock_mode)
        {
            return self.state.record_status(kind);
        }

        let exists = self.backend.path_exists(path);
        if mode == OpenMode::Input
            && exists == FilePresence::Absent
            && self.config.optionality == FileOptionality::Optional
        {
            self.session = Some(RelativeSession {
                path: PathBuf::from(path),
                handle: ActiveRelativeHandle::OptionalAbsentInput,
            });
            self.fpi = RelativeFpi::BeforeFirst;
            self.next_sequential_write_slot = 1;
            self.auto_locked_slot = None;
            return self
                .state
                .commit_open(mode, FileStatusKind::SuccessOptionalFile05);
        }
        if exists == FilePresence::Absent
            && self.config.optionality == FileOptionality::Required
            && mode != OpenMode::Output
        {
            self.locks.unregister_close(path, self.config.connector_id);
            return self.state.record_status(FileStatusKind::FileNotFound35);
        }

        let (req, success_kind) = select_relative_open_request(mode, exists);
        let io_ctx = if mode == OpenMode::Output || exists == FilePresence::Absent {
            IoErrorContext::OpenCreate
        } else {
            IoErrorContext::Open
        };
        let mut stream = match self.backend.open_stream(path, req) {
            Ok(s) => s,
            Err(err) => {
                self.locks.unregister_close(path, self.config.connector_id);
                let kind = classify_storage_error(&err, io_ctx);
                return self.state.record_status(kind);
            }
        };

        let stride = self.config.slot_stride();
        let highest = if mode == OpenMode::Output {
            0_u64
        } else {
            match highest_occupied_slot(stream.as_mut(), stride) {
                Ok(h) => h,
                Err(err) => {
                    self.locks.unregister_close(path, self.config.connector_id);
                    return self
                        .state
                        .record_status(err.into_status(IoErrorContext::Open));
                }
            }
        };

        self.session = Some(RelativeSession {
            path: PathBuf::from(path),
            handle: ActiveRelativeHandle::Stream(stream),
        });
        self.fpi = RelativeFpi::BeforeFirst;
        self.next_sequential_write_slot = highest.saturating_add(1);
        self.auto_locked_slot = None;
        self.state.commit_open(mode, success_kind)
    }

    /// Executes `START file KEY IS relation raw_key` (`=`, `>`, `>=`, `<`, `<=`).
    ///
    /// # Arguments
    ///
    /// * `relation` - Relational operator (`Equal`, `Greater`, `GreaterOrEqual`, `Less`, `LessOrEqual`).
    /// * `raw_key` - Requested 1-based target key (`0` permitted from COBOL program).
    pub fn start(&mut self, relation: StartRelation, raw_key: u64) -> FileStatusCode {
        let precheck = self.state.precheck_start();
        let Some(session) = self.session.as_mut() else {
            return self.state.last_status_code();
        };
        if let PrecheckOutcome::Rejected(kind) = precheck {
            return kind.code();
        }
        let stream = match &mut session.handle {
            ActiveRelativeHandle::OptionalAbsentInput => {
                return self
                    .state
                    .mark_unpositioned(FileStatusKind::RecordNotFound23);
            }
            ActiveRelativeHandle::Stream(s) => s.as_mut(),
        };

        let stride = self.config.slot_stride();
        match find_start_slot(stream, stride, relation, raw_key) {
            Ok(Some(matched_key)) => {
                self.fpi = RelativeFpi::AtStartTarget(matched_key);
                self.state.commit_start_positioned()
            }
            Ok(None) => self
                .state
                .mark_unpositioned(FileStatusKind::RecordNotFound23),
            Err(err) => self
                .state
                .record_status(err.into_status(IoErrorContext::GeneralIo)),
        }
    }

    /// Executes sequential `READ [NEXT | PREVIOUS]` with `lock_policy`.
    ///
    /// # Arguments
    ///
    /// * `direction` - [`ReadDirection::Next`] or [`ReadDirection::Previous`].
    /// * `lock_policy` - Per-statement [`ReadLockPolicy`].
    pub fn read_sequential(
        &mut self,
        direction: ReadDirection,
        lock_policy: ReadLockPolicy,
    ) -> RelativeReadOutcome {
        let precheck = self.state.precheck_sequential_read();
        let lifecycle = self.state.lifecycle();
        let stride = self.config.slot_stride();
        let layout = self.config.record_layout;
        let key_digits = self.config.key_digits;
        let lock_mode = self.config.lock_mode;
        let connector_id = self.config.connector_id;

        let Some(session) = self.session.as_mut() else {
            return empty_read_outcome(self.state.last_status_code());
        };
        if let PrecheckOutcome::Rejected(kind) = precheck {
            return empty_read_outcome(kind.code());
        }
        let stream = match &mut session.handle {
            ActiveRelativeHandle::OptionalAbsentInput => {
                return empty_read_outcome(self.state.latch_at_end(FileStatusKind::AtEnd10));
            }
            ActiveRelativeHandle::Stream(s) => s.as_mut(),
        };

        let candidate = match scan_next_occupied(stream, stride, self.fpi, direction) {
            Ok(Some(found)) => found,
            Ok(None) => {
                return empty_read_outcome(self.state.latch_at_end(FileStatusKind::AtEnd10));
            }
            Err(err) => {
                let kind = err.into_status(IoErrorContext::GeneralIo);
                return empty_read_outcome(self.state.record_status(kind));
            }
        };

        let (slot_key, init_len, init_payload) = candidate;
        if let Some(digits) = key_digits
            && !slot_key.fits_digit_count(digits)
        {
            return empty_read_outcome(
                self.state
                    .latch_at_end(FileStatusKind::RelativeKeyOverflow14),
            );
        }

        let slot_num = slot_key.get();
        let lock_req = ReadLockRequest {
            path: &session.path,
            connector: connector_id,
            lock_mode,
            lifecycle,
            policy: lock_policy,
            slot_num,
        };
        if let LockOutcome::Denied(kind) =
            apply_read_locks(&self.locks, &lock_req, &mut self.auto_locked_slot)
        {
            return empty_read_outcome(self.state.record_status(kind));
        }
        let (stored_len, raw_payload) = if lock_policy == ReadLockPolicy::WithNoLock {
            (init_len, init_payload)
        } else {
            read_occupied_slot_or_not_found(stream, stride, slot_num)
                .ok()
                .flatten()
                .unwrap_or((init_len, init_payload))
        };

        self.fpi = RelativeFpi::AfterSlot(slot_num);
        let (delivered, actual_len, status_kind) =
            materialize_slot_payload(layout, stored_len, raw_payload);
        let status = self.state.commit_read_success(
            PriorReadRecord {
                position_key: slot_num,
                payload_len: actual_len,
                framed_len: stride,
            },
            status_kind,
        );
        RelativeReadOutcome {
            status,
            slot_key: Some(slot_key),
            record: Some(delivered),
            actual_len: Some(actual_len),
        }
    }

    /// Executes keyed random `READ` at 1-based `raw_key` (`ACCESS MODE IS RANDOM` or `DYNAMIC`).
    ///
    /// # Arguments
    ///
    /// * `raw_key` - One-based `RELATIVE KEY` value (`0` or unoccupied returns `"23"`).
    /// * `lock_policy` - Per-statement [`ReadLockPolicy`].
    pub fn read_random(
        &mut self,
        raw_key: u64,
        lock_policy: ReadLockPolicy,
    ) -> RelativeReadOutcome {
        let precheck = self.state.precheck_random_read();
        let lifecycle = self.state.lifecycle();
        let stride = self.config.slot_stride();
        let layout = self.config.record_layout;
        let lock_mode = self.config.lock_mode;
        let connector_id = self.config.connector_id;

        let Some(session) = self.session.as_mut() else {
            return empty_read_outcome(self.state.last_status_code());
        };
        if let PrecheckOutcome::Rejected(kind) = precheck {
            return empty_read_outcome(kind.code());
        }
        let Ok(slot_key) = RelativeSlotKey::try_new(raw_key) else {
            return empty_read_outcome(
                self.state
                    .mark_unpositioned(FileStatusKind::RecordNotFound23),
            );
        };
        let stream = match &mut session.handle {
            ActiveRelativeHandle::OptionalAbsentInput => {
                return empty_read_outcome(
                    self.state
                        .mark_unpositioned(FileStatusKind::RecordNotFound23),
                );
            }
            ActiveRelativeHandle::Stream(s) => s.as_mut(),
        };

        let initial_pair = match read_occupied_slot_or_not_found(stream, stride, raw_key) {
            Ok(Some(pair)) => pair,
            Ok(None) => {
                return empty_read_outcome(
                    self.state
                        .mark_unpositioned(FileStatusKind::RecordNotFound23),
                );
            }
            Err(err) => {
                let kind = err.into_status(IoErrorContext::GeneralIo);
                return empty_read_outcome(self.state.record_status(kind));
            }
        };

        let lock_req = ReadLockRequest {
            path: &session.path,
            connector: connector_id,
            lock_mode,
            lifecycle,
            policy: lock_policy,
            slot_num: raw_key,
        };
        if let LockOutcome::Denied(kind) =
            apply_read_locks(&self.locks, &lock_req, &mut self.auto_locked_slot)
        {
            return empty_read_outcome(self.state.record_status(kind));
        }
        let (stored_len, raw_payload) = if lock_policy == ReadLockPolicy::WithNoLock {
            initial_pair
        } else {
            read_occupied_slot_or_not_found(stream, stride, raw_key)
                .ok()
                .flatten()
                .unwrap_or(initial_pair)
        };

        self.fpi = RelativeFpi::AfterSlot(raw_key);
        let (delivered, actual_len, status_kind) =
            materialize_slot_payload(layout, stored_len, raw_payload);
        let status = self.state.commit_read_success(
            PriorReadRecord {
                position_key: raw_key,
                payload_len: actual_len,
                framed_len: stride,
            },
            status_kind,
        );
        RelativeReadOutcome {
            status,
            slot_key: Some(slot_key),
            record: Some(delivered),
            actual_len: Some(actual_len),
        }
    }

    /// Executes sequential `WRITE` (`ACCESS MODE IS SEQUENTIAL`, `OPEN OUTPUT` / `EXTEND`),
    /// auto-assigning the next 1-based `RELATIVE KEY`.
    ///
    /// # Arguments
    ///
    /// * `record` - Record payload bytes.
    pub fn write_sequential(&mut self, record: &[u8]) -> RelativeWriteOutcome {
        if self.config.access_mode != AccessMode::Sequential {
            return RelativeWriteOutcome {
                status: self
                    .state
                    .record_status(FileStatusKind::WriteWrongOpenMode48),
                slot_key: None,
            };
        }
        let precheck = self.state.precheck_write();
        let stride = self.config.slot_stride();
        let max_bytes = self.config.record_layout.max_bytes();
        let accepts_len = self.config.record_layout.accepts_write_len(record.len());
        let target_raw = self.next_sequential_write_slot;
        let valid_slot = self.validate_slot_within_bounds(target_raw);

        let Some(RelativeSession {
            handle: ActiveRelativeHandle::Stream(stream),
            ..
        }) = self.session.as_mut()
        else {
            return RelativeWriteOutcome {
                status: self.state.last_status_code(),
                slot_key: None,
            };
        };
        if let PrecheckOutcome::Rejected(kind) = precheck {
            return RelativeWriteOutcome {
                status: kind.code(),
                slot_key: None,
            };
        }
        if !accepts_len {
            return RelativeWriteOutcome {
                status: self
                    .state
                    .record_status(FileStatusKind::RewriteLengthMismatch44),
                slot_key: None,
            };
        }
        let Some(slot_key) = valid_slot else {
            return RelativeWriteOutcome {
                status: self
                    .state
                    .record_status(FileStatusKind::BoundaryViolation24),
                slot_key: None,
            };
        };

        match write_occupied_slot(
            stream.as_mut(),
            stride,
            max_bytes,
            target_raw,
            record,
            self.undo_journal.as_ref(),
        ) {
            Ok(()) => {
                self.next_sequential_write_slot = target_raw.saturating_add(1);
                RelativeWriteOutcome {
                    status: self.state.record_status(FileStatusKind::Success00),
                    slot_key: Some(slot_key),
                }
            }
            Err(err) => RelativeWriteOutcome {
                status: self
                    .state
                    .record_status(err.into_status(IoErrorContext::KeyedWrite)),
                slot_key: None,
            },
        }
    }

    /// Executes keyed `WRITE` at 1-based `raw_key` (`ACCESS MODE IS RANDOM` or `DYNAMIC`).
    ///
    /// # Arguments
    ///
    /// * `raw_key` - Target 1-based `RELATIVE KEY`.
    /// * `record` - Record payload bytes.
    pub fn write_keyed(&mut self, raw_key: u64, record: &[u8]) -> RelativeWriteOutcome {
        if self.config.access_mode == AccessMode::Sequential {
            return RelativeWriteOutcome {
                status: self
                    .state
                    .record_status(FileStatusKind::WriteWrongOpenMode48),
                slot_key: None,
            };
        }
        let precheck = self.state.precheck_write();
        let stride = self.config.slot_stride();
        let max_bytes = self.config.record_layout.max_bytes();
        let accepts_len = self.config.record_layout.accepts_write_len(record.len());
        let valid_slot = self.validate_slot_within_bounds(raw_key);
        let connector_id = self.config.connector_id;

        let Some(RelativeSession {
            path,
            handle: ActiveRelativeHandle::Stream(stream),
        }) = self.session.as_mut()
        else {
            return RelativeWriteOutcome {
                status: self.state.last_status_code(),
                slot_key: None,
            };
        };
        if let PrecheckOutcome::Rejected(kind) = precheck {
            return RelativeWriteOutcome {
                status: kind.code(),
                slot_key: None,
            };
        }
        if !accepts_len {
            return RelativeWriteOutcome {
                status: self
                    .state
                    .record_status(FileStatusKind::RewriteLengthMismatch44),
                slot_key: None,
            };
        }
        let Some(slot_key) = valid_slot else {
            return RelativeWriteOutcome {
                status: self
                    .state
                    .record_status(FileStatusKind::BoundaryViolation24),
                slot_key: None,
            };
        };
        if let LockOutcome::Denied(kind) =
            self.locks
                .check_not_locked_by_other(path, connector_id, raw_key)
        {
            return RelativeWriteOutcome {
                status: self.state.record_status(kind),
                slot_key: None,
            };
        }

        match write_new_keyed_slot(
            stream.as_mut(),
            stride,
            max_bytes,
            raw_key,
            record,
            self.undo_journal.as_ref(),
        ) {
            Ok(()) => RelativeWriteOutcome {
                status: self.state.record_status(FileStatusKind::Success00),
                slot_key: Some(slot_key),
            },
            Err(err) => RelativeWriteOutcome {
                status: self
                    .state
                    .record_status(err.into_status(IoErrorContext::KeyedWrite)),
                slot_key: None,
            },
        }
    }

    /// Executes `REWRITE` in `SEQUENTIAL`, `RANDOM`, or `DYNAMIC` access mode.
    ///
    /// # Arguments
    ///
    /// * `raw_key` - Target 1-based `RELATIVE KEY` (used when `access_mode` is `Random` or `Dynamic`).
    /// * `record` - Replacement record payload bytes.
    pub fn rewrite_record(&mut self, raw_key: Option<u64>, record: &[u8]) -> FileStatusCode {
        let precheck = self.state.precheck_rewrite_or_delete();
        let stride = self.config.slot_stride();
        let max_bytes = self.config.record_layout.max_bytes();
        let accepts_len = self.config.record_layout.accepts_write_len(record.len());
        let access_mode = self.config.access_mode;
        let connector_id = self.config.connector_id;

        let Some(RelativeSession {
            path,
            handle: ActiveRelativeHandle::Stream(stream),
        }) = self.session.as_mut()
        else {
            return self.state.last_status_code();
        };
        let prior = match precheck {
            MutationPrecheckOutcome::Allowed(p) => p,
            MutationPrecheckOutcome::Rejected(kind) => return kind.code(),
        };
        if !accepts_len {
            return self
                .state
                .record_status(FileStatusKind::RewriteLengthMismatch44);
        }
        let Some(target_slot) = resolve_mutation_slot(access_mode, prior, raw_key) else {
            return self.state.record_status(FileStatusKind::RecordNotFound23);
        };
        if let LockOutcome::Denied(kind) =
            self.locks
                .check_not_locked_by_other(path, connector_id, target_slot)
        {
            return self.state.record_status(kind);
        }

        match overwrite_existing_slot(
            stream.as_mut(),
            stride,
            max_bytes,
            target_slot,
            record,
            self.undo_journal.as_ref(),
        ) {
            Ok(()) => {
                if self.auto_locked_slot == Some(target_slot) {
                    self.locks
                        .release_single_lock(path, connector_id, target_slot);
                    self.auto_locked_slot = None;
                }
                self.state.commit_mutation(FileStatusKind::Success00)
            }
            Err(err) => self
                .state
                .record_status(err.into_status(IoErrorContext::GeneralIo)),
        }
    }
}
