//! Cohesive `journal_and_ops` submodule for `relative`.

use super::{
    ActiveRelativeHandle, DecodedSlot, ReadLockRequest, RelativeFileEngine, RelativeFpi,
    RelativeReadOutcome, RelativeSession, RelativeSlotJournal, SLOT_EMPTY, SLOT_HEADER_LEN,
    SLOT_OCCUPIED, SlotOpError,
};
use crate::status::{
    CloseTransitionOutcome, ConnectorLifecycle, IoErrorContext, MutationPrecheckOutcome,
    PrecheckOutcome, PriorReadRecord, classify_storage_error,
};
use crate::storage::{
    FileLockRegistry, FilePresence, LockOutcome, RandomAccessStream, StorageOpenRequest,
    read_up_to_full,
};
use crate::types::{
    AccessMode, CloseDisposition, DeleteFileMissingPolicy, LockMode, OpenMode, ReadDirection,
    ReadLockPolicy, RecordLayout, RelativeSlotKey, StartRelation,
};
use coblang_common::{CoblangError, FileStatusCode, FileStatusKind};
use std::io::SeekFrom;
use std::path::Path;
use std::sync::{Arc, Mutex};

impl RelativeFileEngine {
    /// Executes `DELETE` in `SEQUENTIAL`, `RANDOM`, or `DYNAMIC` access mode.
    ///
    /// # Arguments
    ///
    /// * `raw_key` - Target 1-based `RELATIVE KEY` (used when `access_mode` is `Random` or `Dynamic`).
    pub fn delete_record(&mut self, raw_key: Option<u64>) -> FileStatusCode {
        let precheck = self.state.precheck_rewrite_or_delete();
        let stride = self.config.slot_stride();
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
        let Some(target_slot) = resolve_mutation_slot(access_mode, prior, raw_key) else {
            return self.state.record_status(FileStatusKind::RecordNotFound23);
        };
        if let LockOutcome::Denied(kind) =
            self.locks
                .check_not_locked_by_other(path, connector_id, target_slot)
        {
            return self.state.record_status(kind);
        }

        match delete_existing_slot(
            stream.as_mut(),
            stride,
            target_slot,
            self.undo_journal.as_ref(),
        ) {
            Ok(()) => {
                self.locks
                    .release_single_lock(path, connector_id, target_slot);
                if self.auto_locked_slot == Some(target_slot) {
                    self.auto_locked_slot = None;
                }
                self.state.commit_mutation(FileStatusKind::Success00)
            }
            Err(err) => self
                .state
                .record_status(err.into_status(IoErrorContext::GeneralIo)),
        }
    }

    /// Executes `CLOSE` with the given [`CloseDisposition`].
    ///
    /// # Arguments
    ///
    /// * `disposition` - Requested [`CloseDisposition`].
    pub fn close(&mut self, disposition: CloseDisposition) -> FileStatusCode {
        if disposition == CloseDisposition::ReelUnit {
            return match self.state.transition_close(disposition) {
                CloseTransitionOutcome::NotOpen(code)
                | CloseTransitionOutcome::RetainedReelOpen(code)
                | CloseTransitionOutcome::ClosedHandle(code) => code,
            };
        }

        let transition = self.state.transition_close(disposition);
        let Some(session) = self.session.take() else {
            return self.state.last_status_code();
        };
        let status = match transition {
            CloseTransitionOutcome::ClosedHandle(code)
            | CloseTransitionOutcome::NotOpen(code)
            | CloseTransitionOutcome::RetainedReelOpen(code) => code,
        };

        let flush_err = if let ActiveRelativeHandle::Stream(mut stream) = session.handle {
            stream.flush_bytes().err()
        } else {
            None
        };

        self.auto_locked_slot = None;
        self.locks
            .unregister_close(&session.path, self.config.connector_id);

        if let Some(err) = flush_err {
            let kind = classify_storage_error(&err, IoErrorContext::GeneralIo);
            return self.state.record_status(kind);
        }
        status
    }

    /// Flushes any buffered writes on the active stream (`COB_SYNC`).
    pub fn sync_flush(&mut self) -> FileStatusCode {
        if let Some(session) = self.session.as_mut()
            && let ActiveRelativeHandle::Stream(stream) = &mut session.handle
            && let Err(err) = stream.flush_bytes()
        {
            let kind = classify_storage_error(&err, IoErrorContext::GeneralIo);
            return self.state.record_status(kind);
        }
        FileStatusKind::Success00.code()
    }

    /// Removes `path` when closed (`DELETE FILE`), returning `"41"` if currently open or `"38"` if locked.
    ///
    /// # Arguments
    ///
    /// * `path` - Target filesystem path to delete.
    pub fn delete_file(&mut self, path: &Path) -> FileStatusCode {
        if let PrecheckOutcome::Rejected(kind) = self.state.precheck_open(OpenMode::Output) {
            return kind.code();
        }
        match self.backend.remove_path(path) {
            Ok(()) => self.state.record_status(FileStatusKind::Success00),
            Err(err) => {
                let kind = classify_storage_error(&err, IoErrorContext::Open);
                self.state.record_status(kind)
            }
        }
    }

    /// Deletes `path` when closed (`DELETE FILE`), honoring `policy` when `path` is missing.
    ///
    /// # Arguments
    ///
    /// * `path` - Target filesystem path.
    /// * `policy` - Missing-file status convention (`"05"` vs `[b'9', 13]`).
    pub fn delete_file_with_policy(
        &mut self,
        path: &Path,
        policy: DeleteFileMissingPolicy,
    ) -> [u8; 2] {
        if let PrecheckOutcome::Rejected(kind) = self.state.precheck_open(OpenMode::Output) {
            return *kind.code().as_bytes();
        }
        match self.backend.remove_path(path) {
            Ok(()) => *self
                .state
                .record_status(FileStatusKind::Success00)
                .as_bytes(),
            Err(CoblangError::Io(ref io_err)) if io_err.kind() == std::io::ErrorKind::NotFound => {
                let _ignored = self
                    .state
                    .record_status(FileStatusKind::SuccessOptionalFile05);
                policy.missing_status_bytes()
            }
            Err(err) => {
                let kind = classify_storage_error(&err, IoErrorContext::Open);
                *self.state.record_status(kind).as_bytes()
            }
        }
    }

    /// Checks `raw_key >= 1`, `key_digits`, and `max_slots` capacity constraints.
    ///
    /// # Arguments
    ///
    /// * `raw_key` - Candidate 1-based slot number.
    #[must_use]
    pub(super) fn validate_slot_within_bounds(&self, raw_key: u64) -> Option<RelativeSlotKey> {
        let key = RelativeSlotKey::try_new(raw_key).ok()?;
        if let Some(digits) = self.config.key_digits
            && !key.fits_digit_count(digits)
        {
            return None;
        }
        if let Some(limit) = self.config.max_slots
            && raw_key > limit
        {
            return None;
        }
        Some(key)
    }
}

/// Resolves target 1-based slot for `REWRITE` or `DELETE` (`None` when random/dynamic key is `None` or `0`).
///
/// # Arguments
///
/// * `access_mode` - Connector [`AccessMode`].
/// * `prior` - Validated prior-read record (guaranteed `Some` when `access_mode == Sequential`).
/// * `raw_key` - Caller-supplied key for `Random`/`Dynamic`.
#[must_use]
pub(super) fn resolve_mutation_slot(
    access_mode: AccessMode,
    prior: Option<PriorReadRecord>,
    raw_key: Option<u64>,
) -> Option<u64> {
    match access_mode {
        AccessMode::Sequential => prior.map(|p| p.position_key),
        AccessMode::Random | AccessMode::Dynamic => raw_key.filter(|&k| k >= 1),
    }
}

/// Maps validated relative `(mode, exists)` to `(StorageOpenRequest, FileStatusKind)`.
///
/// # Arguments
///
/// * `mode` - Validated [`OpenMode`].
/// * `exists` - Pre-checked [`FilePresence`].
#[must_use]
pub(super) const fn select_relative_open_request(
    mode: OpenMode,
    exists: FilePresence,
) -> (StorageOpenRequest, FileStatusKind) {
    match mode {
        OpenMode::Input => (StorageOpenRequest::ReadOnly, FileStatusKind::Success00),
        OpenMode::Output => (
            StorageOpenRequest::CreateTruncateReadWrite,
            FileStatusKind::Success00,
        ),
        OpenMode::Io | OpenMode::Extend => match exists {
            FilePresence::Present => (
                StorageOpenRequest::ReadWriteExisting,
                FileStatusKind::Success00,
            ),
            FilePresence::Absent => (
                StorageOpenRequest::ReadWriteCreate,
                FileStatusKind::SuccessOptionalFile05,
            ),
        },
    }
}

/// Builds a failed/empty [`RelativeReadOutcome`] with `status`.
///
/// # Arguments
///
/// * `status` - Two-byte [`FileStatusCode`].
#[must_use]
pub(super) const fn empty_read_outcome(status: FileStatusCode) -> RelativeReadOutcome {
    RelativeReadOutcome {
        status,
        slot_key: None,
        record: None,
        actual_len: None,
    }
}

/// Computes the total physical slot count (`file_len / stride`), failing with `"30"` if misaligned.
///
/// # Arguments
///
/// * `stream` - Open slot stream.
/// * `stride` - Fixed slot stride in bytes.
///
/// # Errors
///
/// Returns `Err(SlotOpError)` when validation, decoding, or execution fails.
pub(super) fn total_slot_count(
    stream: &mut dyn RandomAccessStream,
    stride: usize,
) -> Result<u64, SlotOpError> {
    let end = stream.seek_pos(SeekFrom::End(0))?;
    let stride_u64 = stride as u64;
    if end % stride_u64 != 0 {
        return Err(SlotOpError::Status(FileStatusKind::PermanentError30));
    }
    Ok(end / stride_u64)
}

/// Reads and validates slot `slot_num` (`1..=total_slots`) from `stream`.
///
/// # Arguments
///
/// * `stream` - Open slot stream.
/// * `stride` - Fixed slot stride in bytes.
/// * `slot_num` - One-based slot index.
///
/// # Errors
///
/// Returns `Err(SlotOpError)` when validation, decoding, or execution fails.
pub(super) fn read_slot(
    stream: &mut dyn RandomAccessStream,
    stride: usize,
    slot_num: u64,
) -> Result<DecodedSlot, SlotOpError> {
    let offset = (slot_num - 1).saturating_mul(stride as u64);
    stream.seek_pos(SeekFrom::Start(offset))?;
    let mut raw = vec![0_u8; stride];
    let _ignored = read_up_to_full(stream, &mut raw)?;
    let flag = raw.first().copied().unwrap_or(SLOT_EMPTY);
    match flag {
        SLOT_EMPTY => Ok(DecodedSlot::Empty),
        SLOT_OCCUPIED => {
            let len_bytes: [u8; 4] = [
                raw.get(1).copied().unwrap_or(0),
                raw.get(2).copied().unwrap_or(0),
                raw.get(3).copied().unwrap_or(0),
                raw.get(4).copied().unwrap_or(0),
            ];
            let stored_len = u32::from_be_bytes(len_bytes) as usize;
            let payload = raw.get(SLOT_HEADER_LEN..).unwrap_or(&[]).to_vec();
            Ok(DecodedSlot::Occupied {
                stored_len,
                raw_payload: payload,
            })
        }
        _ => Err(SlotOpError::Status(FileStatusKind::PermanentError30)),
    }
}

/// Reads an occupied slot `raw_key` or returns `Ok(None)` when `raw_key > total` or `Empty`.
///
/// # Arguments
///
/// * `stream` - Open slot stream.
/// * `stride` - Fixed slot stride.
/// * `raw_key` - One-based target slot (`>= 1`).
///
/// # Errors
///
/// Returns `Err(SlotOpError)` when validation, decoding, or execution fails.
pub(super) fn read_occupied_slot_or_not_found(
    stream: &mut dyn RandomAccessStream,
    stride: usize,
    raw_key: u64,
) -> Result<Option<(usize, Vec<u8>)>, SlotOpError> {
    let total = total_slot_count(stream, stride)?;
    if raw_key > total {
        return Ok(None);
    }
    match read_slot(stream, stride, raw_key)? {
        DecodedSlot::Empty => Ok(None),
        DecodedSlot::Occupied {
            stored_len,
            raw_payload,
        } => Ok(Some((stored_len, raw_payload))),
    }
}

/// Scans `stream` for the highest 1-based occupied slot (`0` if empty).
///
/// # Arguments
///
/// * `stream` - Open slot stream.
/// * `stride` - Fixed slot stride in bytes.
///
/// # Errors
///
/// Returns `Err(SlotOpError)` when validation, decoding, or execution fails.
pub(super) fn highest_occupied_slot(
    stream: &mut dyn RandomAccessStream,
    stride: usize,
) -> Result<u64, SlotOpError> {
    let total = total_slot_count(stream, stride)?;
    let mut cur = total;
    while cur >= 1 {
        if let DecodedSlot::Occupied { .. } = read_slot(stream, stride, cur)? {
            return Ok(cur);
        }
        cur -= 1;
    }
    Ok(0)
}

/// Finds the ISO COBOL `START` target slot for `relation` and `raw_key`.
///
/// # Arguments
///
/// * `stream` - Open slot stream.
/// * `stride` - Fixed slot stride in bytes.
/// * `relation` - Relational operator.
/// * `raw_key` - Requested key.
///
/// # Errors
///
/// Returns `Err(SlotOpError)` when validation, decoding, or execution fails.
pub(super) fn find_start_slot(
    stream: &mut dyn RandomAccessStream,
    stride: usize,
    relation: StartRelation,
    raw_key: u64,
) -> Result<Option<RelativeSlotKey>, SlotOpError> {
    let total = total_slot_count(stream, stride)?;
    match relation {
        StartRelation::Equal => {
            if raw_key == 0 || raw_key > total {
                return Ok(None);
            }
            if let DecodedSlot::Occupied { .. } = read_slot(stream, stride, raw_key)? {
                Ok(RelativeSlotKey::try_new(raw_key).ok())
            } else {
                Ok(None)
            }
        }
        StartRelation::Greater | StartRelation::GreaterOrEqual => {
            let mut s = if relation == StartRelation::Greater {
                raw_key.saturating_add(1)
            } else {
                raw_key.max(1)
            };
            while s <= total {
                if let DecodedSlot::Occupied { .. } = read_slot(stream, stride, s)? {
                    return Ok(RelativeSlotKey::try_new(s).ok());
                }
                s += 1;
            }
            Ok(None)
        }
        StartRelation::Less | StartRelation::LessOrEqual => {
            let upper = if relation == StartRelation::Less {
                raw_key.saturating_sub(1)
            } else {
                raw_key
            };
            let mut s = upper.min(total);
            while s >= 1 {
                if let DecodedSlot::Occupied { .. } = read_slot(stream, stride, s)? {
                    return Ok(RelativeSlotKey::try_new(s).ok());
                }
                s -= 1;
            }
            Ok(None)
        }
    }
}

/// Scans forward (`Next`) or backward (`Previous`) from `fpi` for the next occupied slot.
///
/// # Arguments
///
/// * `stream` - Open slot stream.
/// * `stride` - Fixed slot stride in bytes.
/// * `fpi` - Current [`RelativeFpi`].
/// * `direction` - Traversal [`ReadDirection`].
///
/// # Errors
///
/// Returns `Err(SlotOpError)` when validation, decoding, or execution fails.
pub(super) fn scan_next_occupied(
    stream: &mut dyn RandomAccessStream,
    stride: usize,
    fpi: RelativeFpi,
    direction: ReadDirection,
) -> Result<Option<(RelativeSlotKey, usize, Vec<u8>)>, SlotOpError> {
    let total = total_slot_count(stream, stride)?;
    match (fpi, direction) {
        (RelativeFpi::BeforeFirst, ReadDirection::Previous) => Ok(None),
        (RelativeFpi::AtStartTarget(key), _) => {
            if let DecodedSlot::Occupied {
                stored_len,
                raw_payload,
            } = read_slot(stream, stride, key.get())?
            {
                return Ok(Some((key, stored_len, raw_payload)));
            }
            scan_after_slot(stream, stride, total, key.get(), direction)
        }
        (RelativeFpi::BeforeFirst, ReadDirection::Next) => {
            scan_after_slot(stream, stride, total, 0, direction)
        }
        (RelativeFpi::AfterSlot(cur), _) => scan_after_slot(stream, stride, total, cur, direction),
    }
}

/// Scans strictly after `cur` (`Next`) or strictly before `cur` (`Previous`).
///
/// # Arguments
///
/// * `stream` - Open slot stream.
/// * `stride` - Fixed slot stride in bytes.
/// * `total` - Total physical slot count.
/// * `cur` - Current 1-based anchor slot (`0` when scanning from before slot 1).
/// * `direction` - Traversal [`ReadDirection`].
///
/// # Errors
///
/// Returns `Err(SlotOpError)` when validation, decoding, or execution fails.
pub(super) fn scan_after_slot(
    stream: &mut dyn RandomAccessStream,
    stride: usize,
    total: u64,
    cur: u64,
    direction: ReadDirection,
) -> Result<Option<(RelativeSlotKey, usize, Vec<u8>)>, SlotOpError> {
    match direction {
        ReadDirection::Next => {
            let mut s = cur.saturating_add(1);
            while s <= total {
                if let DecodedSlot::Occupied {
                    stored_len,
                    raw_payload,
                } = read_slot(stream, stride, s)?
                {
                    return Ok(RelativeSlotKey::try_new(s)
                        .ok()
                        .map(|k| (k, stored_len, raw_payload)));
                }
                s += 1;
            }
        }
        ReadDirection::Previous => {
            let mut s = cur.saturating_sub(1).min(total);
            while s >= 1 {
                if let DecodedSlot::Occupied {
                    stored_len,
                    raw_payload,
                } = read_slot(stream, stride, s)?
                {
                    return Ok(RelativeSlotKey::try_new(s)
                        .ok()
                        .map(|k| (k, stored_len, raw_payload)));
                }
                s -= 1;
            }
        }
    }
    Ok(None)
}

/// Applies record-lock checks (`"51"`) and updates automatic/manual/kept locks on `READ`.
///
/// # Arguments
///
/// * `locks` - Shared [`FileLockRegistry`].
/// * `req` - [`ReadLockRequest`] context.
/// * `auto_locked_slot` - Mutable tracker for automatic single-record lock release.
pub(super) fn apply_read_locks(
    locks: &FileLockRegistry,
    req: &ReadLockRequest<'_>,
    auto_locked_slot: &mut Option<u64>,
) -> LockOutcome {
    if req.policy == ReadLockPolicy::WithNoLock {
        if let Some(prev) = auto_locked_slot.take() {
            locks.release_single_lock(req.path, req.connector, prev);
        }
        return LockOutcome::Granted;
    }

    let in_io_mode = req.lifecycle == ConnectorLifecycle::Open(OpenMode::Io);
    let explicit_lock = matches!(
        req.policy,
        ReadLockPolicy::WithLock | ReadLockPolicy::WithKeptLock
    );
    let should_acquire = in_io_mode && (explicit_lock || req.lock_mode == LockMode::Automatic);

    let outcome = if should_acquire {
        locks.acquire_record_lock(req.path, req.connector, req.slot_num)
    } else {
        locks.check_not_locked_by_other(req.path, req.connector, req.slot_num)
    };
    if let LockOutcome::Denied(kind) = outcome {
        return LockOutcome::Denied(kind);
    }

    if req.policy != ReadLockPolicy::WithKeptLock
        && let Some(prev) = auto_locked_slot.take()
        && prev != req.slot_num
    {
        locks.release_single_lock(req.path, req.connector, prev);
    }

    if should_acquire && req.policy != ReadLockPolicy::WithKeptLock {
        *auto_locked_slot = Some(req.slot_num);
    }
    LockOutcome::Granted
}

/// Validates and slices/pads the payload read from an occupied slot (`"00"` vs `"04"`).
///
/// # Arguments
///
/// * `layout` - Connector [`RecordLayout`].
/// * `stored_len` - Stored `u32` payload length in slot header.
/// * `raw_payload` - Full `max_bytes` payload buffer from slot.
#[must_use]
pub(super) fn materialize_slot_payload(
    layout: RecordLayout,
    stored_len: usize,
    mut raw_payload: Vec<u8>,
) -> (Vec<u8>, usize, FileStatusKind) {
    let min_b = layout.min_bytes();
    let max_b = layout.max_bytes();
    let in_bounds = stored_len >= min_b && stored_len <= max_b;
    let status = if in_bounds {
        FileStatusKind::Success00
    } else {
        FileStatusKind::SuccessRecordLengthMismatch04
    };
    let clamped = stored_len.min(max_b);
    raw_payload.truncate(clamped);
    (raw_payload, clamped, status)
}

/// Records the pre-mutation `stride`-byte image of `slot_num` into `journal` at most once per transaction.
///
/// # Arguments
///
/// * `stream` - Open slot stream.
/// * `stride` - Fixed slot stride in bytes.
/// * `slot_num` - One-based slot index about to be modified.
/// * `journal` - Optional shared [`RelativeSlotJournal`].
///
/// # Errors
///
/// Returns `Err(SlotOpError)` when validation, decoding, or execution fails.
pub(super) fn record_slot_before_image_if_needed(
    stream: &mut dyn RandomAccessStream,
    stride: usize,
    slot_num: u64,
    journal: Option<&Arc<Mutex<RelativeSlotJournal>>>,
) -> Result<(), SlotOpError> {
    let Some(j_arc) = journal else {
        return Ok(());
    };
    let mut guard = j_arc
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let orig_len = if let Some(len) = guard.original_byte_len {
        len
    } else {
        let len = stream.seek_pos(SeekFrom::End(0))?;
        guard.original_byte_len = Some(len);
        guard.slot_stride = stride;
        len
    };
    let offset = slot_num.saturating_sub(1).saturating_mul(stride as u64);
    if offset < orig_len && !guard.slot_before_images.contains_key(&slot_num) {
        stream.seek_pos(SeekFrom::Start(offset))?;
        let mut buf = vec![0_u8; stride];
        let got = read_up_to_full(stream, &mut buf)?;
        buf.truncate(got);
        guard.slot_before_images.insert(slot_num, buf);
        drop(guard);
    }
    Ok(())
}

/// Verifies `raw_key` is unoccupied (else `"22"`) and writes `record` at `raw_key`.
///
/// # Arguments
///
/// * `stream` - Open slot stream.
/// * `stride` - Fixed slot stride in bytes.
/// * `max_bytes` - Maximum record payload capacity.
/// * `raw_key` - Target 1-based slot.
/// * `record` - Record payload bytes.
/// * `journal` - Optional shared [`RelativeSlotJournal`].
///
/// # Errors
///
/// Returns `Err(SlotOpError)` when validation, decoding, or execution fails.
pub(super) fn write_new_keyed_slot(
    stream: &mut dyn RandomAccessStream,
    stride: usize,
    max_bytes: usize,
    raw_key: u64,
    record: &[u8],
    journal: Option<&Arc<Mutex<RelativeSlotJournal>>>,
) -> Result<(), SlotOpError> {
    let total = total_slot_count(stream, stride)?;
    if raw_key <= total
        && let DecodedSlot::Occupied { .. } = read_slot(stream, stride, raw_key)?
    {
        return Err(SlotOpError::Status(FileStatusKind::DuplicateKey22));
    }
    write_occupied_slot(stream, stride, max_bytes, raw_key, record, journal)
}

/// Verifies `target_slot` is occupied (else `"23"`) and overwrites it with `record`.
///
/// # Arguments
///
/// * `stream` - Open slot stream.
/// * `stride` - Fixed slot stride in bytes.
/// * `max_bytes` - Maximum record payload capacity.
/// * `target_slot` - Target 1-based slot.
/// * `record` - Replacement record payload bytes.
/// * `journal` - Optional shared [`RelativeSlotJournal`].
///
/// # Errors
///
/// Returns `Err(SlotOpError)` when validation, decoding, or execution fails.
pub(super) fn overwrite_existing_slot(
    stream: &mut dyn RandomAccessStream,
    stride: usize,
    max_bytes: usize,
    target_slot: u64,
    record: &[u8],
    journal: Option<&Arc<Mutex<RelativeSlotJournal>>>,
) -> Result<(), SlotOpError> {
    if read_occupied_slot_or_not_found(stream, stride, target_slot)?.is_none() {
        return Err(SlotOpError::Status(FileStatusKind::RecordNotFound23));
    }
    write_occupied_slot(stream, stride, max_bytes, target_slot, record, journal)
}

/// Verifies `target_slot` is occupied (else `"23"`) and clears it to `SLOT_EMPTY`.
///
/// # Arguments
///
/// * `stream` - Open slot stream.
/// * `stride` - Fixed slot stride in bytes.
/// * `target_slot` - Target 1-based slot.
/// * `journal` - Optional shared [`RelativeSlotJournal`].
///
/// # Errors
///
/// Returns `Err(SlotOpError)` when validation, decoding, or execution fails.
pub(super) fn delete_existing_slot(
    stream: &mut dyn RandomAccessStream,
    stride: usize,
    target_slot: u64,
    journal: Option<&Arc<Mutex<RelativeSlotJournal>>>,
) -> Result<(), SlotOpError> {
    if read_occupied_slot_or_not_found(stream, stride, target_slot)?.is_none() {
        return Err(SlotOpError::Status(FileStatusKind::RecordNotFound23));
    }
    clear_slot(stream, stride, target_slot, journal)
}

/// Writes an occupied slot at 1-based `slot_num`, zero-filling any sparse intermediate empty slots.
///
/// # Arguments
///
/// * `stream` - Open slot stream.
/// * `stride` - Fixed slot stride in bytes.
/// * `max_bytes` - Maximum record payload capacity.
/// * `slot_num` - One-based slot index (`>= 1`).
/// * `record` - Validated record payload bytes (`<= max_bytes`).
/// * `journal` - Optional shared [`RelativeSlotJournal`].
///
/// # Errors
///
/// Returns `Err(SlotOpError)` when validation, decoding, or execution fails.
pub(super) fn write_occupied_slot(
    stream: &mut dyn RandomAccessStream,
    stride: usize,
    max_bytes: usize,
    slot_num: u64,
    record: &[u8],
    journal: Option<&Arc<Mutex<RelativeSlotJournal>>>,
) -> Result<(), SlotOpError> {
    let off_opt = (slot_num - 1).checked_mul(stride as u64);
    let offset = off_opt.ok_or(SlotOpError::Status(FileStatusKind::BoundaryViolation24))?;
    record_slot_before_image_if_needed(stream, stride, slot_num, journal)?;
    let total = total_slot_count(stream, stride)?;
    if slot_num > total + 1 {
        let end_off = total.saturating_mul(stride as u64);
        stream.seek_pos(SeekFrom::Start(end_off))?;
        let empty_slot = vec![SLOT_EMPTY; stride];
        let gap_count = slot_num - total - 1;
        for _ in 0..gap_count {
            stream.write_bytes(&empty_slot)?;
        }
    }

    stream.seek_pos(SeekFrom::Start(offset))?;

    let copy_len = record.len().min(max_bytes);
    let len_u32 = u32::try_from(copy_len).unwrap_or(u32::MAX);
    let mut slot_buf = Vec::with_capacity(stride);
    slot_buf.push(SLOT_OCCUPIED);
    slot_buf.extend_from_slice(&len_u32.to_be_bytes());
    slot_buf.extend_from_slice(record.get(..copy_len).unwrap_or(record));
    slot_buf.resize(stride, 0_u8);

    stream.write_bytes(&slot_buf)?;
    Ok(())
}

/// Marks 1-based `slot_num` as `SLOT_EMPTY` (`0x00` + zeroed bytes).
///
/// # Arguments
///
/// * `stream` - Open slot stream.
/// * `stride` - Fixed slot stride in bytes.
/// * `slot_num` - One-based slot index (`>= 1`).
/// * `journal` - Optional shared [`RelativeSlotJournal`].
///
/// # Errors
///
/// Returns `Err(SlotOpError)` when validation, decoding, or execution fails.
pub(super) fn clear_slot(
    stream: &mut dyn RandomAccessStream,
    stride: usize,
    slot_num: u64,
    journal: Option<&Arc<Mutex<RelativeSlotJournal>>>,
) -> Result<(), SlotOpError> {
    record_slot_before_image_if_needed(stream, stride, slot_num, journal)?;
    let offset = (slot_num - 1).saturating_mul(stride as u64);
    stream.seek_pos(SeekFrom::Start(offset))?;
    let empty_buf = vec![SLOT_EMPTY; stride];
    stream.write_bytes(&empty_buf)?;
    Ok(())
}
