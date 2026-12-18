//! `ORGANIZATION IS LINE SEQUENTIAL` file engine supporting `LF` and `CRLF` line framing,
//! trailing-space stripping, `COB_LS_FIXED` fixed-space preservation, and `COB_LS_NULLS`
//! NUL-prefix control-byte escaping (`Milestone M14`).

use std::io::SeekFrom;
use std::path::{Path, PathBuf};

use coblang_common::{
    CoblangError, FileConnectorId, FileStatusCode, FileStatusKind, IoSlabCapacity,
};

use crate::status::{
    CloseTransitionOutcome, ConnectorStateMachine, IoErrorContext, MutationPrecheckOutcome,
    PrecheckOutcome, PriorReadRecord, classify_storage_error,
};
use crate::storage::{
    FileLockRegistry, FilePresence, LockOutcome, OsFileSystem, RandomAccessStream, SlabWriteBuffer,
    StorageBackend, StorageOpenRequest, should_enable_write_slab,
};
use crate::types::{
    ASCII_CR, ASCII_FF, ASCII_LF, ASCII_NUL, AccessMode, AdvancingPhase, AdvancingSpec,
    CarriageControlTracker, CloseDisposition, ControlCharValidationPolicy, DeleteFileMissingPolicy,
    FileOptionality, FileOrganization, LineSequentialIoPolicy, LineSplitPolicy, LineTerminator,
    LockMode, NullEscapePolicy, OpenMode, RecordLayout, ReelMediumKind, TabHandlingPolicy,
    TrailingSpacePolicy, WriteSlabPolicy,
};

/// ASCII horizontal tab byte (`0x09`).
const ASCII_TAB: u8 = 0x09;

/// Configuration of a [`LineSequentialFileEngine`].
#[derive(Debug, Clone)]
pub struct LineSequentialConfig {
    /// Logical COBOL file connector name.
    pub file_name: String,
    /// Unique file connector identifier.
    pub connector_id: FileConnectorId,
    /// `SELECT [OPTIONAL]` presence policy.
    pub optionality: FileOptionality,
    /// Fixed or varying FD record bounds.
    pub record_layout: RecordLayout,
    /// Line delimiter emitted on `WRITE` (`Lf` or `CrLf`; `READ` accepts both).
    pub write_terminator: LineTerminator,
    /// Trailing-space handling (`StripTrailingSpaces` vs `PreserveFixedSpaces` for `COB_LS_FIXED`).
    pub trailing_spaces: TrailingSpacePolicy,
    /// Control-byte NUL escaping (`RawBytes` vs `NullPrefixControlBytes` for `COB_LS_NULLS`).
    pub null_escapes: NullEscapePolicy,
    /// `OPEN I-O` and `REWRITE` policy (`ForbidIo37` vs `AllowInPlaceRewrite`).
    pub io_policy: LineSequentialIoPolicy,
    /// Long-line splitting vs truncation policy (`COB_LS_SPLIT`).
    pub split_policy: LineSplitPolicy,
    /// 8-column tab compression/expansion policy (`COB_LS_INSTAB`).
    pub tab_policy: TabHandlingPolicy,
    /// Control-character validation policy (`COB_LS_VALIDATE`).
    pub control_validation: ControlCharValidationPolicy,
    /// Stateful `Micro Focus` `LINE ADVANCING` carriage-control framing flag.
    pub mf_line_advancing: bool,
    /// Physical medium kind (`NonReelDisk` vs `ReelTape`).
    pub medium: ReelMediumKind,
    /// File-sharing lock mode (`Automatic`, `Manual`, `Exclusive`).
    pub lock_mode: LockMode,
    /// Read and write slab capacity (`64 KiB` by default).
    pub slab_capacity: IoSlabCapacity,
    /// Write-slab batching policy (`BackendDefault` by default).
    pub write_slab_policy: WriteSlabPolicy,
}

impl LineSequentialConfig {
    /// Creates a standard `LF`-delimited [`LineSequentialConfig`] with trailing-space stripping and `64 KiB` slabs.
    ///
    /// # Arguments
    ///
    /// * `file_name` - Logical COBOL file connector name.
    /// * `connector_id` - Unique [`FileConnectorId`].
    /// * `record_layout` - Fixed or varying [`RecordLayout`].
    #[must_use]
    pub fn new(
        file_name: impl Into<String>,
        connector_id: FileConnectorId,
        record_layout: RecordLayout,
    ) -> Self {
        Self {
            file_name: file_name.into(),
            connector_id,
            optionality: FileOptionality::Required,
            record_layout,
            write_terminator: LineTerminator::Lf,
            trailing_spaces: TrailingSpacePolicy::StripTrailingSpaces,
            null_escapes: NullEscapePolicy::RawBytes,
            io_policy: LineSequentialIoPolicy::ForbidIo37,
            split_policy: LineSplitPolicy::TruncateWithStatus04,
            tab_policy: TabHandlingPolicy::PreserveLiteralBytes,
            control_validation: ControlCharValidationPolicy::AllowAllBytes,
            mf_line_advancing: false,
            medium: ReelMediumKind::NonReelDisk,
            lock_mode: LockMode::Automatic,
            slab_capacity: IoSlabCapacity::DEFAULT_64_KIB,
            write_slab_policy: WriteSlabPolicy::BackendDefault,
        }
    }

    /// Overrides the read and write [`IoSlabCapacity`] used on `OPEN`.
    ///
    /// # Arguments
    ///
    /// * `capacity` - Validated [`IoSlabCapacity`] (`64..=1_048_576` bytes).
    #[must_use]
    pub const fn with_slab_capacity(mut self, capacity: IoSlabCapacity) -> Self {
        self.slab_capacity = capacity;
        self
    }

    /// Overrides the [`WriteSlabPolicy`] governing `OUTPUT` and `EXTEND` write batching.
    ///
    /// # Arguments
    ///
    /// * `policy` - Desired [`WriteSlabPolicy`].
    #[must_use]
    pub const fn with_write_slab_policy(mut self, policy: WriteSlabPolicy) -> Self {
        self.write_slab_policy = policy;
        self
    }
}

/// Outcome returned by [`LineSequentialFileEngine::read_next`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineReadOutcome {
    /// Resulting two-character `FILE STATUS` (`"00"`, `"04"`, `"10"`, `"30"`, `"46"`, `"47"`).
    pub status: FileStatusCode,
    /// Whether `COB_LS_SPLIT` split an oversized line with dialect status `"06"`.
    pub split_warning_06: bool,
    /// Space-padded (for `Fixed`) or active (for `Varying`) record bytes.
    pub record: Option<Vec<u8>>,
    /// Decoded logical character length clamped to `max_bytes` (`DEPENDING ON` target value).
    pub actual_len: Option<usize>,
}

/// Zero-allocation outcome returned by [`LineSequentialFileEngine::read_next_into`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineReadIntoOutcome {
    /// Resulting two-character `FILE STATUS` (`"00"`, `"04"`, `"06"`, `"09"`, `"10"`, `"30"`, `"46"`, `"47"`).
    pub status: FileStatusCode,
    /// Whether `COB_LS_SPLIT` split an oversized line with dialect status `"06"`.
    pub split_warning_06: bool,
    /// Decoded logical character length clamped to `max_bytes` (`None` on `AT END` or error).
    pub actual_len: Option<usize>,
}

/// Slab-backed buffered byte reader for `LINE SEQUENTIAL` streams tracking exact physical byte offsets.
#[derive(Debug)]
pub struct LineReadBuffer {
    /// Configured slab byte capacity allocated lazily on first [`Self::refill`].
    capacity: IoSlabCapacity,
    /// Contiguous read slab (`empty` until first read refill).
    slab: Box<[u8]>,
    /// Current read cursor within `slab[0..filled]`.
    cursor: usize,
    /// Number of valid bytes loaded into `slab`.
    filled: usize,
    /// Physical stream byte offset corresponding to `slab[0]`.
    buf_start_offset: u64,
}

impl LineReadBuffer {
    /// Constructs an empty [`LineReadBuffer`] of `capacity` bytes positioned at offset `0`.
    ///
    /// # Arguments
    ///
    /// * `capacity` - Validated [`IoSlabCapacity`] (`64..=1_048_576` bytes).
    #[must_use]
    pub fn new(capacity: IoSlabCapacity) -> Self {
        Self {
            capacity,
            slab: Box::default(),
            cursor: 0,
            filled: 0,
            buf_start_offset: 0,
        }
    }

    /// Returns the exact logical physical byte offset (`buf_start_offset + cursor`) in the underlying stream.
    #[must_use]
    pub const fn logical_offset(&self) -> u64 {
        self.buf_start_offset.saturating_add(self.cursor as u64)
    }

    /// Invalidates buffered bytes and anchors the logical cursor at `offset` following an explicit `SeekFrom`.
    ///
    /// # Arguments
    ///
    /// * `offset` - Repositioned physical byte offset in the stream.
    pub const fn reset_at_offset(&mut self, offset: u64) {
        self.cursor = 0;
        self.filled = 0;
        self.buf_start_offset = offset;
    }

    /// Refills `self.slab` from `stream`, advancing `buf_start_offset` by the previously buffered byte count.
    ///
    /// # Arguments
    ///
    /// * `stream` - Source [`RandomAccessStream`].
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `read_bytes` or a downstream fallible operation fails.
    fn refill(&mut self, stream: &mut dyn RandomAccessStream) -> coblang_common::Result<usize> {
        if self.slab.is_empty() {
            self.slab = vec![0_u8; self.capacity.get()].into_boxed_slice();
        }
        self.buf_start_offset = self.buf_start_offset.saturating_add(self.filled as u64);
        self.cursor = 0;
        self.filled = 0;
        let n = stream.read_bytes(&mut self.slab)?;
        self.filled = n;
        Ok(n)
    }

    /// Peeks the byte at `self.cursor`, refilling `self.slab` if exhausted (`Ok(None)` at physical EOF).
    ///
    /// # Arguments
    ///
    /// * `stream` - Source [`RandomAccessStream`].
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `refill` or a downstream fallible operation fails.
    fn peek_or_refill_byte(
        &mut self,
        stream: &mut dyn RandomAccessStream,
    ) -> coblang_common::Result<Option<u8>> {
        if self.cursor >= self.filled && self.refill(stream)? == 0 {
            return Ok(None);
        }
        Ok(self.slab.get(self.cursor).copied())
    }

    /// Scans and decodes one `LF`-, `CRLF`-, or `CR`-delimited logical line into `out`, returning its raw payload length.
    ///
    /// # Arguments
    ///
    /// * `stream` - Source [`RandomAccessStream`].
    /// * `null_policy` - Active `COB_LS_NULLS` unescaping policy.
    /// * `out` - Reusable scratch buffer cleared and populated with decoded line bytes.
    ///
    /// # Errors
    ///
    /// Returns `Err(LineDecodeError)` when validation, decoding, or execution fails.
    fn read_logical_line_buffered(
        &mut self,
        stream: &mut dyn RandomAccessStream,
        null_policy: NullEscapePolicy,
        out: &mut Vec<u8>,
    ) -> Result<Option<usize>, LineDecodeError> {
        out.clear();
        let mut raw_payload_bytes = 0_usize;
        let mut saw_any_byte = false;

        loop {
            if self.cursor >= self.filled {
                let n = self.refill(stream).map_err(LineDecodeError::Storage)?;
                if n == 0 {
                    return Ok(saw_any_byte.then_some(raw_payload_bytes));
                }
            }
            saw_any_byte = true;
            let window = self.slab.get(self.cursor..self.filled).unwrap_or(&[]);
            let stop_pos = if null_policy == NullEscapePolicy::NullPrefixControlBytes {
                window
                    .iter()
                    .position(|&b| b == ASCII_LF || b == ASCII_CR || b == ASCII_NUL)
            } else {
                window.iter().position(|&b| b == ASCII_LF || b == ASCII_CR)
            };

            let Some(rel_idx) = stop_pos else {
                out.extend_from_slice(window);
                raw_payload_bytes += window.len();
                self.cursor = self.filled;
                continue;
            };

            if rel_idx > 0 {
                let prefix = window.get(..rel_idx).unwrap_or(&[]);
                out.extend_from_slice(prefix);
                raw_payload_bytes += rel_idx;
            }
            let special = window.get(rel_idx).copied().unwrap_or(ASCII_LF);
            self.cursor += rel_idx + 1;

            if special == ASCII_LF {
                return Ok(Some(raw_payload_bytes));
            }
            if special == ASCII_CR {
                let next_opt = self
                    .peek_or_refill_byte(stream)
                    .map_err(LineDecodeError::Storage)?;
                if next_opt == Some(ASCII_LF) {
                    self.cursor += 1;
                }
                return Ok(Some(raw_payload_bytes));
            }
            let esc_opt = self
                .peek_or_refill_byte(stream)
                .map_err(LineDecodeError::Storage)?;
            let Some(ctrl) = esc_opt else {
                return Err(LineDecodeError::TruncatedNullEscape);
            };
            self.cursor += 1;
            raw_payload_bytes += 2;
            out.push(ctrl);
        }
    }
}

/// Active physical or virtual-empty stream state inside [`LineSession`].
#[derive(Debug)]
enum ActiveLineHandle {
    /// Open slab-buffered byte reader/writer over [`RandomAccessStream`].
    Stream {
        /// Underlying random-access stream.
        stream: Box<dyn RandomAccessStream>,
        /// Slab-backed read buffer tracking exact physical byte offsets.
        read_buf: LineReadBuffer,
        /// Optional `64 KiB` write batching slab when opened in `OUTPUT` or `EXTEND`.
        write_buf: Option<SlabWriteBuffer>,
        /// Remaining unconsumed tail bytes from a prior `COB_LS_SPLIT` `READ`.
        pending_split_tail: Option<Vec<u8>>,
        /// Stateful `CR`/`LF`/`FF` carriage-control tracker for `LINE ADVANCING`.
        cc_tracker: CarriageControlTracker,
    },
    /// Opened `INPUT` on a non-existent `SELECT OPTIONAL` file (`"05"` -> `"10"` on first `READ`).
    OptionalAbsentInput,
}

/// Unified open-session state coupling `path` and `handle`.
#[derive(Debug)]
struct LineSession {
    /// Resolved physical path registered in [`FileLockRegistry`].
    path: PathBuf,
    /// Active stream or virtual-absent handle.
    handle: ActiveLineHandle,
}

/// Pure-Rust `ORGANIZATION IS LINE SEQUENTIAL` file engine (`Milestone M14`).
#[derive(Debug)]
pub struct LineSequentialFileEngine {
    /// Connector configuration.
    config: LineSequentialConfig,
    /// Underlying storage backend.
    backend: Box<dyn StorageBackend>,
    /// Shared file-lock registry.
    locks: FileLockRegistry,
    /// Connector protocol state machine.
    state: ConnectorStateMachine,
    /// Active open session (`None` iff closed).
    session: Option<LineSession>,
    /// Reusable line decode scratch buffer eliminating per-`READ` heap allocations in [`Self::read_next_into`].
    scratch_line: Vec<u8>,
}

impl LineSequentialFileEngine {
    /// Constructs a [`LineSequentialFileEngine`] backed by the host [`OsFileSystem`].
    ///
    /// # Arguments
    ///
    /// * `config` - Connector configuration.
    #[must_use]
    pub fn new(config: LineSequentialConfig) -> Self {
        Self::with_backend(config, Box::new(OsFileSystem), FileLockRegistry::new())
    }

    /// Constructs a [`LineSequentialFileEngine`] with an explicit boxed [`StorageBackend`] and [`FileLockRegistry`].
    ///
    /// # Arguments
    ///
    /// * `config` - Connector configuration.
    /// * `backend` - Pluggable storage backend.
    /// * `locks` - Shared multi-connector lock registry.
    #[must_use]
    pub fn with_backend(
        config: LineSequentialConfig,
        backend: Box<dyn StorageBackend>,
        locks: FileLockRegistry,
    ) -> Self {
        let state = ConnectorStateMachine::new(
            FileOrganization::LineSequential,
            AccessMode::Sequential,
            config.medium,
        );
        Self {
            config,
            backend,
            locks,
            state,
            session: None,
            scratch_line: Vec::with_capacity(256),
        }
    }

    /// Returns a mutable reference to this engine's [`LineSequentialConfig`] for pre-`OPEN` environment refreshes.
    pub const fn config_mut(&mut self) -> &mut LineSequentialConfig {
        &mut self.config
    }

    /// Returns the most recently recorded [`FileStatusCode`] on this connector.
    #[must_use]
    pub const fn last_status(&self) -> FileStatusCode {
        self.state.last_status_code()
    }

    /// Returns the current physical byte offset of the open underlying stream (`0` when closed or virtual-absent).
    #[must_use]
    pub fn current_stream_offset(&mut self) -> u64 {
        match &mut self.session {
            Some(LineSession {
                handle: ActiveLineHandle::Stream { stream, .. },
                ..
            }) => stream.seek_pos(SeekFrom::Current(0)).unwrap_or(0),
            _ => 0,
        }
    }

    /// Repositions the open underlying stream and read buffer to `offset` (`no-op` when closed).
    ///
    /// # Arguments
    ///
    /// * `offset` - Target physical byte offset from start of file.
    pub fn seek_stream_offset(&mut self, offset: u64) {
        if let Some(LineSession {
            handle: ActiveLineHandle::Stream {
                stream, read_buf, ..
            },
            ..
        }) = &mut self.session
        {
            let _ignored = stream.seek_pos(SeekFrom::Start(offset));
            read_buf.reset_at_offset(offset);
        }
    }

    /// Executes `OPEN {INPUT | OUTPUT | I-O | EXTEND}` honoring `config.io_policy`.
    ///
    /// # Arguments
    ///
    /// * `path` - Resolved filesystem path.
    /// * `mode` - Requested [`OpenMode`].
    pub fn open(&mut self, path: &Path, mode: OpenMode) -> FileStatusCode {
        if let PrecheckOutcome::Rejected(kind) = self
            .state
            .precheck_open_with_ls_io(mode, self.config.io_policy)
        {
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
            self.session = Some(LineSession {
                path: PathBuf::from(path),
                handle: ActiveLineHandle::OptionalAbsentInput,
            });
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

        let (req, success_kind) = select_line_open_request(mode, exists);
        let io_ctx = if mode == OpenMode::Output || exists == FilePresence::Absent {
            IoErrorContext::OpenCreate
        } else {
            IoErrorContext::Open
        };
        match self.backend.open_stream(path, req) {
            Ok(stream) => {
                let write_buf = should_enable_write_slab(
                    mode,
                    self.config.medium,
                    self.config.lock_mode,
                    self.config.write_slab_policy,
                    self.backend.default_write_buffering(),
                )
                .then(|| SlabWriteBuffer::new(self.config.slab_capacity));
                self.session = Some(LineSession {
                    path: PathBuf::from(path),
                    handle: ActiveLineHandle::Stream {
                        stream,
                        read_buf: LineReadBuffer::new(self.config.slab_capacity),
                        write_buf,
                        pending_split_tail: None,
                        cc_tracker: CarriageControlTracker::new(),
                    },
                });
                self.state.commit_open(mode, success_kind)
            }
            Err(err) => {
                self.locks.unregister_close(path, self.config.connector_id);
                let kind = classify_storage_error(&err, io_ctx);
                self.state.record_status(kind)
            }
        }
    }

    /// Updates dynamic runtime `LINE SEQUENTIAL` options (`COB_LS_FIXED`, `COB_LS_NULLS`, `COB_LS_SPLIT`, `COB_LS_INSTAB`).
    ///
    /// # Arguments
    ///
    /// * `trailing_spaces` - Trailing space policy.
    /// * `null_escapes` - Control-byte NUL escape policy.
    /// * `split_policy` - Long-line splitting policy.
    /// * `tab_policy` - 8-column tab handling policy.
    pub const fn set_runtime_policies(
        &mut self,
        trailing_spaces: TrailingSpacePolicy,
        null_escapes: NullEscapePolicy,
        split_policy: LineSplitPolicy,
        tab_policy: TabHandlingPolicy,
    ) {
        self.config.trailing_spaces = trailing_spaces;
        self.config.null_escapes = null_escapes;
        self.config.split_policy = split_policy;
        self.config.tab_policy = tab_policy;
    }

    /// Updates the dynamic `COB_LS_VALIDATE` control-character validation policy.
    ///
    /// # Arguments
    ///
    /// * `validation` - Control-character validation policy.
    pub const fn set_control_validation(&mut self, validation: ControlCharValidationPolicy) {
        self.config.control_validation = validation;
    }

    /// Reads the next `LF`- or `CRLF`-delimited logical record, honoring `COB_LS_NULLS`, `COB_LS_SPLIT`, `COB_LS_INSTAB`, and `COB_LS_VALIDATE`.
    pub fn read_next(&mut self) -> LineReadOutcome {
        match self.decode_and_commit_next_line() {
            Err(status) => empty_line_read(status),
            Ok((status, copy_len, split_warning_06)) => {
                let rec = match self.config.record_layout {
                    RecordLayout::Fixed {
                        record_len,
                        padding_byte,
                    } => {
                        let mut buf = vec![padding_byte; record_len.get()];
                        let _ignored = buf
                            .get_mut(..copy_len)
                            .zip(self.scratch_line.get(..copy_len))
                            .map(|(dst, src)| dst.copy_from_slice(src));
                        buf
                    }
                    RecordLayout::Varying {
                        min_len, max_len, ..
                    } => {
                        let target_min = min_len.get().min(max_len.get());
                        let out_len = copy_len.max(target_min);
                        let mut buf = vec![b' '; out_len];
                        let _ignored = buf
                            .get_mut(..copy_len)
                            .zip(self.scratch_line.get(..copy_len))
                            .map(|(dst, src)| dst.copy_from_slice(src));
                        buf
                    }
                };
                LineReadOutcome {
                    status,
                    split_warning_06,
                    record: Some(rec),
                    actual_len: Some(copy_len),
                }
            }
        }
    }

    /// Reads the next logical record directly into `caller_buf` without allocating a per-record `Vec<u8>`.
    ///
    /// On `"00"`/`"04"`/`"06"`/`"09"` completion, copies up to `actual_len` bytes into `caller_buf` and pads
    /// any remaining bytes of `caller_buf` with the layout's pad byte; on `AT END` or error, leaves `caller_buf` untouched.
    ///
    /// # Arguments
    ///
    /// * `caller_buf` - Mutable `FD` record buffer receiving the space-padded record.
    pub fn read_next_into(&mut self, caller_buf: &mut [u8]) -> LineReadIntoOutcome {
        match self.decode_and_commit_next_line() {
            Err(status) => LineReadIntoOutcome {
                status,
                split_warning_06: false,
                actual_len: None,
            },
            Ok((status, copy_len, split_warning_06)) => {
                let pad = match self.config.record_layout {
                    RecordLayout::Fixed { padding_byte, .. } => padding_byte,
                    RecordLayout::Varying { .. } => b' ',
                };
                let n = copy_len.min(caller_buf.len());
                let _ignored = caller_buf
                    .get_mut(..n)
                    .zip(self.scratch_line.get(..n))
                    .map(|(dst, src)| dst.copy_from_slice(src));
                let _ignored = caller_buf.get_mut(n..).map(|tail| tail.fill(pad));
                LineReadIntoOutcome {
                    status,
                    split_warning_06,
                    actual_len: Some(copy_len),
                }
            }
        }
    }

    /// Decodes the next logical line into `self.scratch_line` and commits state-machine status transitions.
    ///
    /// # Errors
    ///
    /// Returns `Err(usize, bool), FileStatusCode)` when validation, decoding, or execution fails.
    fn decode_and_commit_next_line(
        &mut self,
    ) -> Result<(FileStatusCode, usize, bool), FileStatusCode> {
        let precheck = self.state.precheck_sequential_read();
        let Some(session) = self.session.as_mut() else {
            return Err(self.state.last_status_code());
        };
        if let PrecheckOutcome::Rejected(kind) = precheck {
            return Err(kind.code());
        }

        let (stream, read_buf, pending_split_tail) = match &mut session.handle {
            ActiveLineHandle::OptionalAbsentInput => {
                return Err(self.state.latch_at_end(FileStatusKind::AtEnd10));
            }
            ActiveLineHandle::Stream {
                stream,
                read_buf,
                pending_split_tail,
                ..
            } => (stream, read_buf, pending_split_tail),
        };

        let effective_validation = if self.config.null_escapes == NullEscapePolicy::RawBytes {
            self.config.control_validation
        } else {
            ControlCharValidationPolicy::AllowAllBytes
        };

        let (raw_start, raw_payload_len) = if let Some(tail) = pending_split_tail.take() {
            self.scratch_line = tail;
            (u64::MAX, 0)
        } else {
            let start = read_buf.logical_offset();
            match read_buf.read_logical_line_buffered(
                stream.as_mut(),
                self.config.null_escapes,
                &mut self.scratch_line,
            ) {
                Ok(None) => {
                    return Err(self.state.latch_at_end(FileStatusKind::AtEnd10));
                }
                Ok(Some(plen)) => {
                    expand_tabs_8col_in_place(&mut self.scratch_line, self.config.tab_policy);
                    (start, plen)
                }
                Err(LineDecodeError::TruncatedNullEscape) => {
                    return Err(self.state.record_status(FileStatusKind::PermanentError30));
                }
                Err(LineDecodeError::Storage(err)) => {
                    let kind = classify_storage_error(&err, IoErrorContext::GeneralIo);
                    return Err(self.state.record_status(kind));
                }
            }
        };

        Ok(commit_decoded_line_status(
            self.config.record_layout,
            (self.config.split_policy, effective_validation),
            &mut self.state,
            (raw_start, raw_payload_len),
            &mut self.scratch_line,
            pending_split_tail,
        ))
    }

    /// Writes a logical record formatted with trailing-space policy, `COB_LS_INSTAB`, `COB_LS_NULLS`, `COB_LS_VALIDATE`, and `advancing`.
    ///
    /// # Arguments
    ///
    /// * `record` - Record payload slice.
    /// * `advancing` - Line/page carriage control (`DefaultSingleLine` emits `write_terminator`).
    pub fn write_record(&mut self, record: &[u8], advancing: AdvancingSpec) -> FileStatusCode {
        let precheck = self.state.precheck_write();
        let Some(LineSession {
            handle:
                ActiveLineHandle::Stream {
                    stream,
                    write_buf,
                    cc_tracker,
                    ..
                },
            ..
        }) = self.session.as_mut()
        else {
            return self.state.last_status_code();
        };
        if let PrecheckOutcome::Rejected(kind) = precheck {
            return kind.code();
        }
        let max_len = self.config.record_layout.max_bytes();
        if self.config.io_policy == LineSequentialIoPolicy::ForbidIo37
            && !self.config.record_layout.accepts_write_len(record.len())
        {
            return self
                .state
                .record_status(FileStatusKind::RewriteLengthMismatch44);
        }
        let clamped = record.get(..record.len().min(max_len)).unwrap_or(record);
        if self.config.null_escapes == NullEscapePolicy::RawBytes
            && self.config.control_validation
                == ControlCharValidationPolicy::ValidateControlBytes09And71
        {
            let checked = match self.config.trailing_spaces {
                TrailingSpacePolicy::StripTrailingSpaces => strip_trailing_ascii_spaces(clamped),
                TrailingSpacePolicy::PreserveFixedSpaces => clamped,
            };
            if contains_disallowed_control_byte(checked) {
                return self.state.record_ascii_status(*b"71");
            }
        }

        let io_res = if !self.config.mf_line_advancing
            && self.config.tab_policy == TabHandlingPolicy::PreserveLiteralBytes
            && self.config.null_escapes == NullEscapePolicy::RawBytes
            && matches!(
                advancing,
                AdvancingSpec::DefaultSingleLine | AdvancingSpec::NoneRaw
            ) {
            encode_simple_line_into(
                clamped,
                self.config.trailing_spaces,
                advancing,
                self.config.write_terminator,
                stream.as_mut(),
                write_buf.as_mut(),
            )
        } else {
            let encoded = encode_line_payload(
                clamped,
                self.config.trailing_spaces,
                self.config.tab_policy,
                self.config.null_escapes,
            );
            let framed = if self.config.mf_line_advancing {
                cc_tracker.frame_record(&encoded, advancing)
            } else {
                frame_line_write(&encoded, advancing, self.config.write_terminator)
            };
            match write_buf.as_mut() {
                Some(wb) => wb.write_two_slices(stream.as_mut(), &framed, &[]),
                None => stream.write_bytes(&framed),
            }
        };

        match io_res {
            Ok(()) => self.state.record_status(FileStatusKind::Success00),
            Err(err) => {
                let kind = classify_storage_error(&err, IoErrorContext::SequentialWrite);
                self.state.record_status(kind)
            }
        }
    }

    /// Executes in-place `REWRITE` on an `OPEN I-O` `LINE SEQUENTIAL` file (when `AllowInPlaceRewrite` is active).
    ///
    /// # Arguments
    ///
    /// * `record` - Replacement record payload slice.
    pub fn rewrite_record(&mut self, record: &[u8]) -> FileStatusCode {
        if self.config.io_policy == LineSequentialIoPolicy::ForbidIo37 {
            return self.rewrite_unsupported();
        }
        let precheck = self.state.precheck_rewrite_or_delete();
        let Some(LineSession {
            handle: ActiveLineHandle::Stream {
                stream, read_buf, ..
            },
            ..
        }) = self.session.as_mut()
        else {
            return self.state.last_status_code();
        };
        let prior = match precheck {
            MutationPrecheckOutcome::Rejected(kind) => return kind.code(),
            MutationPrecheckOutcome::Allowed(opt) => opt.unwrap_or(PriorReadRecord {
                position_key: 0,
                payload_len: 0,
                framed_len: 0,
            }),
        };
        if prior.position_key == u64::MAX {
            return self
                .state
                .record_status(FileStatusKind::RewriteLengthMismatch44);
        }
        let max_len = self.config.record_layout.max_bytes();
        let clamped = record.get(..record.len().min(max_len)).unwrap_or(record);
        let mut encoded = encode_line_payload(
            clamped,
            self.config.trailing_spaces,
            self.config.tab_policy,
            self.config.null_escapes,
        );
        if encoded.len() > prior.framed_len {
            return self
                .state
                .record_status(FileStatusKind::RewriteLengthMismatch44);
        }
        encoded.resize(prior.framed_len, b' ');
        let saved_pos = read_buf.logical_offset();
        read_buf.reset_at_offset(saved_pos);
        if let Err(err) = stream
            .seek_pos(SeekFrom::Start(prior.position_key))
            .and_then(|_| stream.write_bytes(&encoded))
            .and_then(|()| stream.seek_pos(SeekFrom::Start(saved_pos)))
        {
            let kind = classify_storage_error(&err, IoErrorContext::GeneralIo);
            return self.state.record_status(kind);
        }
        self.state.commit_mutation(FileStatusKind::Success00)
    }

    /// Rejects `REWRITE` on `LINE SEQUENTIAL` with `"49"` when `ForbidIo37` is active.
    pub const fn rewrite_unsupported(&mut self) -> FileStatusCode {
        self.state
            .record_status(FileStatusKind::RewriteDeleteWrongOpenMode49)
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

        let flush_err = if let ActiveLineHandle::Stream {
            mut stream,
            mut write_buf,
            ..
        } = session.handle
        {
            let slab_res = write_buf
                .as_mut()
                .map_or(Ok(()), |wb| wb.flush_to(stream.as_mut()));
            slab_res.and_then(|()| stream.flush_bytes()).err()
        } else {
            None
        };

        self.locks
            .unregister_close(&session.path, self.config.connector_id);

        if let Some(err) = flush_err {
            let kind = classify_storage_error(&err, IoErrorContext::GeneralIo);
            return self.state.record_status(kind);
        }
        status
    }

    /// Flushes buffered writes to the underlying storage handle (`COB_SYNC`).
    pub fn sync_flush(&mut self) -> FileStatusCode {
        if let Some(LineSession {
            handle: ActiveLineHandle::Stream {
                stream, write_buf, ..
            },
            ..
        }) = self.session.as_mut()
        {
            let slab_res = write_buf
                .as_mut()
                .map_or(Ok(()), |wb| wb.flush_to(stream.as_mut()));
            if let Err(err) = slab_res.and_then(|()| stream.flush_bytes()) {
                let kind = classify_storage_error(&err, IoErrorContext::GeneralIo);
                return self.state.record_status(kind);
            }
        }
        FileStatusKind::Success00.code()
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
}

/// Checks whether `slice` contains any ASCII control byte `< 0x20` other than `0x09` (`TAB`).
///
/// # Arguments
///
/// * `slice` - Candidate payload slice.
#[must_use]
fn contains_disallowed_control_byte(slice: &[u8]) -> bool {
    slice.iter().any(|&b| b < b' ' && b != ASCII_TAB)
}

/// Constructs an empty [`LineReadOutcome`] with `status`.
///
/// # Arguments
///
/// * `status` - Two-byte [`FileStatusCode`].
#[must_use]
const fn empty_line_read(status: FileStatusCode) -> LineReadOutcome {
    LineReadOutcome {
        status,
        split_warning_06: false,
        record: None,
        actual_len: None,
    }
}

/// Maps validated `LINE SEQUENTIAL` `(mode, exists)` to `(StorageOpenRequest, FileStatusKind)`.
///
/// # Arguments
///
/// * `mode` - Validated [`OpenMode`] (`Input`, `Output`, `Io`, or `Extend`).
/// * `exists` - Pre-checked [`FilePresence`].
#[must_use]
const fn select_line_open_request(
    mode: OpenMode,
    exists: FilePresence,
) -> (StorageOpenRequest, FileStatusKind) {
    match mode {
        OpenMode::Input => (StorageOpenRequest::ReadOnly, FileStatusKind::Success00),
        OpenMode::Io => match exists {
            FilePresence::Present => (
                StorageOpenRequest::ReadWriteExisting,
                FileStatusKind::Success00,
            ),
            FilePresence::Absent => (
                StorageOpenRequest::ReadWriteCreate,
                FileStatusKind::SuccessOptionalFile05,
            ),
        },
        OpenMode::Extend => match exists {
            FilePresence::Present => (
                StorageOpenRequest::AppendExisting,
                FileStatusKind::Success00,
            ),
            FilePresence::Absent => (
                StorageOpenRequest::AppendCreate,
                FileStatusKind::SuccessOptionalFile05,
            ),
        },
        OpenMode::Output => (
            StorageOpenRequest::CreateTruncateWrite,
            FileStatusKind::Success00,
        ),
    }
}

/// Internal error produced while scanning a `LINE SEQUENTIAL` record.
#[derive(Debug)]
enum LineDecodeError {
    /// Underlying storage error.
    Storage(CoblangError),
    /// Lone `0x00` escape prefix encountered immediately before physical EOF (`COB_LS_NULLS`).
    TruncatedNullEscape,
}

/// Applies `split_policy`, `COB_LS_VALIDATE`, and [`ConnectorStateMachine::commit_read_success`] to `scratch_line`.
///
/// # Arguments
///
/// * `layout` - Connector [`RecordLayout`].
/// * `policies` - `(split_policy, control_validation)` pair.
/// * `state` - Connector state machine.
/// * `raw_span` - `(raw_start_offset, raw_payload_byte_len)` of the physical line.
/// * `scratch_line` - Mutable decoded line bytes (truncated or split in place).
/// * `pending_split_tail` - Output slot receiving overflow bytes when `COB_LS_SPLIT` splits a line.
fn commit_decoded_line_status(
    layout: RecordLayout,
    policies: (LineSplitPolicy, ControlCharValidationPolicy),
    state: &mut ConnectorStateMachine,
    raw_span: (u64, usize),
    scratch_line: &mut Vec<u8>,
    pending_split_tail: &mut Option<Vec<u8>>,
) -> (FileStatusCode, usize, bool) {
    let (split_policy, effective_validation) = policies;
    let (raw_start, raw_payload_len) = raw_span;
    let max_cap = layout.max_bytes();
    let raw_len = scratch_line.len();
    let (status_kind, split_warning_06) = if raw_len > max_cap {
        match split_policy {
            LineSplitPolicy::TruncateWithStatus04 => {
                scratch_line.truncate(max_cap);
                (FileStatusKind::SuccessRecordLengthMismatch04, false)
            }
            LineSplitPolicy::SplitWithStatus06 => {
                let tail = scratch_line.split_off(max_cap);
                *pending_split_tail = Some(tail);
                (FileStatusKind::Success00, true)
            }
            LineSplitPolicy::SplitWithStatus00 => {
                let tail = scratch_line.split_off(max_cap);
                *pending_split_tail = Some(tail);
                (FileStatusKind::Success00, false)
            }
        }
    } else {
        (FileStatusKind::Success00, false)
    };

    let copy_len = raw_len.min(max_cap);
    let bad_ctrl_09 = effective_validation
        == ControlCharValidationPolicy::ValidateControlBytes09And71
        && contains_disallowed_control_byte(scratch_line.get(..copy_len).unwrap_or(scratch_line));
    let pos_key = if pending_split_tail.is_some() {
        u64::MAX
    } else {
        raw_start
    };
    let recorded_payload_len = match layout {
        RecordLayout::Fixed { record_len, .. } => record_len.get(),
        RecordLayout::Varying { .. } => copy_len,
    };
    let base_status = state.commit_read_success(
        PriorReadRecord {
            position_key: pos_key,
            payload_len: recorded_payload_len,
            framed_len: raw_payload_len,
        },
        status_kind,
    );
    let final_status = if split_warning_06 {
        state.record_ascii_status(*b"06")
    } else if bad_ctrl_09 {
        state.record_ascii_status(*b"09")
    } else {
        base_status
    };
    (final_status, copy_len, split_warning_06)
}

/// Expands `0x09` tabs to spaces aligned to 8-column boundaries in place when `InsertAndExpandTabs` is active.
///
/// # Arguments
///
/// * `line` - Mutable decoded line buffer.
/// * `policy` - Active [`TabHandlingPolicy`].
fn expand_tabs_8col_in_place(line: &mut Vec<u8>, policy: TabHandlingPolicy) {
    if policy == TabHandlingPolicy::PreserveLiteralBytes || !line.contains(&ASCII_TAB) {
        return;
    }
    let mut out = Vec::with_capacity(line.len() + 8);
    for &b in line.iter() {
        if b == ASCII_TAB {
            let spaces = 8 - (out.len() % 8);
            out.extend(core::iter::repeat_n(b' ', spaces));
        } else {
            out.push(b);
        }
    }
    *line = out;
}

/// Writes a simple unescaped `LINE SEQUENTIAL` record (`DefaultSingleLine` or `NoneRaw`) directly into `write_buf` (when active) without heap allocation.
///
/// # Arguments
///
/// * `clamped` - Record bytes clamped to `max_bytes`.
/// * `trailing_spaces` - Trailing-space policy.
/// * `advancing` - [`AdvancingSpec::DefaultSingleLine`] or [`AdvancingSpec::NoneRaw`].
/// * `terminator` - Configured [`LineTerminator`].
/// * `stream` - Destination [`RandomAccessStream`].
/// * `write_buf` - Optional [`SlabWriteBuffer`].
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
fn encode_simple_line_into(
    clamped: &[u8],
    trailing_spaces: TrailingSpacePolicy,
    advancing: AdvancingSpec,
    terminator: LineTerminator,
    stream: &mut dyn RandomAccessStream,
    write_buf: Option<&mut SlabWriteBuffer>,
) -> coblang_common::Result<()> {
    let payload = match trailing_spaces {
        TrailingSpacePolicy::PreserveFixedSpaces => clamped,
        TrailingSpacePolicy::StripTrailingSpaces => strip_trailing_ascii_spaces(clamped),
    };
    let suffix: &[u8] = if advancing == AdvancingSpec::DefaultSingleLine {
        terminator.as_bytes()
    } else {
        &[]
    };
    if let Some(wb) = write_buf {
        wb.write_two_slices(stream, payload, suffix)
    } else if suffix.is_empty() {
        stream.write_bytes(payload)
    } else {
        let mut out = Vec::with_capacity(payload.len() + suffix.len());
        out.extend_from_slice(payload);
        out.extend_from_slice(suffix);
        stream.write_bytes(&out)
    }
}

/// Encodes a logical `LINE SEQUENTIAL` payload with trailing-space stripping, `COB_LS_INSTAB`, and `COB_LS_NULLS`.
///
/// # Arguments
///
/// * `record` - Clamped record bytes.
/// * `trailing_spaces` - Trailing-space policy.
/// * `tab_policy` - 8-column tab compression policy.
/// * `null_escapes` - Control-byte NUL escape policy.
#[must_use]
fn encode_line_payload(
    record: &[u8],
    trailing_spaces: TrailingSpacePolicy,
    tab_policy: TabHandlingPolicy,
    null_escapes: NullEscapePolicy,
) -> Vec<u8> {
    let trimmed = match trailing_spaces {
        TrailingSpacePolicy::PreserveFixedSpaces => record,
        TrailingSpacePolicy::StripTrailingSpaces => strip_trailing_ascii_spaces(record),
    };
    let tabbed = compress_spaces_to_tabs_8col(trimmed, tab_policy);
    encode_null_escapes(&tabbed, null_escapes)
}

/// Compresses runs of `>= 2` spaces reaching 8-column stops into `0x09` tabs (`COB_LS_INSTAB`).
///
/// # Arguments
///
/// * `record` - Space-processed record slice.
/// * `policy` - Active [`TabHandlingPolicy`].
#[must_use]
fn compress_spaces_to_tabs_8col(record: &[u8], policy: TabHandlingPolicy) -> Vec<u8> {
    if policy == TabHandlingPolicy::PreserveLiteralBytes {
        return record.to_vec();
    }
    let mut out = Vec::with_capacity(record.len());
    let mut pending_spaces = 0_usize;
    for (idx, &raw_b) in record.iter().enumerate() {
        let b = if raw_b == ASCII_TAB { b' ' } else { raw_b };
        let col_after = idx + 1;
        if b == b' ' {
            pending_spaces += 1;
            if col_after % 8 == 0 {
                if pending_spaces >= 2 {
                    out.push(ASCII_TAB);
                } else {
                    out.push(b' ');
                }
                pending_spaces = 0;
            }
        } else {
            if pending_spaces > 0 {
                out.extend(core::iter::repeat_n(b' ', pending_spaces));
                pending_spaces = 0;
            }
            out.push(b);
        }
    }
    if pending_spaces > 0 {
        out.extend(core::iter::repeat_n(b' ', pending_spaces));
    }
    out
}

/// Strips trailing `0x20` space bytes from `record`.
///
/// # Arguments
///
/// * `record` - Raw record byte slice.
#[must_use]
fn strip_trailing_ascii_spaces(record: &[u8]) -> &[u8] {
    let keep_len = record
        .iter()
        .rposition(|&b| b != b' ')
        .map_or(0, |idx| idx + 1);
    record.get(..keep_len).unwrap_or(&[])
}

/// Applies `COB_LS_NULLS` control-byte prefixing (`b < 0x20` -> `[0x00, b]`) when enabled.
///
/// # Arguments
///
/// * `record` - Space-processed record slice.
/// * `policy` - Control-byte escaping policy.
#[must_use]
fn encode_null_escapes(record: &[u8], policy: NullEscapePolicy) -> Vec<u8> {
    match policy {
        NullEscapePolicy::RawBytes => record.to_vec(),
        NullEscapePolicy::NullPrefixControlBytes => {
            let mut out = Vec::with_capacity(record.len());
            for &b in record {
                if b < b' ' {
                    out.push(ASCII_NUL);
                }
                out.push(b);
            }
            out
        }
    }
}

/// Frames `escaped_payload` with `advancing` and `terminator`.
///
/// # Arguments
///
/// * `escaped_payload` - Escaped line payload bytes.
/// * `advancing` - Requested [`AdvancingSpec`].
/// * `terminator` - Configured [`LineTerminator`] (`Lf` or `CrLf`).
#[must_use]
fn frame_line_write(
    escaped_payload: &[u8],
    advancing: AdvancingSpec,
    terminator: LineTerminator,
) -> Vec<u8> {
    let term_bytes = terminator.as_bytes();
    match advancing {
        AdvancingSpec::NoneRaw => escaped_payload.to_vec(),
        AdvancingSpec::DefaultSingleLine => {
            let mut out = Vec::with_capacity(escaped_payload.len() + term_bytes.len());
            out.extend_from_slice(escaped_payload);
            out.extend_from_slice(term_bytes);
            out
        }
        AdvancingSpec::Lines {
            phase: AdvancingPhase::Before,
            count,
        } => {
            let mut out = Vec::new();
            out.extend_from_slice(escaped_payload);
            append_line_terminators(&mut out, count, term_bytes);
            out
        }
        AdvancingSpec::Lines {
            phase: AdvancingPhase::After,
            count,
        } => {
            let mut out = Vec::new();
            append_line_terminators(&mut out, count, term_bytes);
            out.extend_from_slice(escaped_payload);
            out
        }
        AdvancingSpec::Page {
            phase: AdvancingPhase::Before,
        } => {
            let mut out = Vec::with_capacity(escaped_payload.len() + 1);
            out.extend_from_slice(escaped_payload);
            out.push(ASCII_FF);
            out
        }
        AdvancingSpec::Page {
            phase: AdvancingPhase::After,
        } => {
            let mut out = Vec::with_capacity(escaped_payload.len() + 1);
            out.push(ASCII_FF);
            out.extend_from_slice(escaped_payload);
            out
        }
    }
}

/// Appends `count` repetitions of `term_bytes`, or a single `CR` (`0x0D`) when `count == 0`.
///
/// # Arguments
///
/// * `out` - Destination buffer.
/// * `count` - Line count.
/// * `term_bytes` - Configured line terminator bytes.
fn append_line_terminators(out: &mut Vec<u8>, count: usize, term_bytes: &[u8]) {
    if count == 0 {
        out.push(ASCII_CR);
    } else {
        for _ in 0..count {
            out.extend_from_slice(term_bytes);
        }
    }
}
