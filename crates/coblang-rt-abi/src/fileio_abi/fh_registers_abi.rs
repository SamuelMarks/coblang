//! Cohesive `fh_registers_abi` submodule for `fileio_abi`.

use super::extfh_bridge::{
    decode_advancing_spec, decode_isam_start_relation, decode_rel_start_relation,
    resolve_isam_key_id,
};

use super::indexed_ops_abi::{
    acquire_os_locks_for_path, execute_read_on_connector, finish_pipe_attachment,
    release_held_os_locks, sync_pipe_attachment,
};

use super::seq_rel_ops_abi::{resolve_connector_open_path, resolve_effective_io_override};

use super::state_and_connectors::has_cross_proc_lock_fs;

use super::tx_and_wal::flush_connector_buffers;

#[cfg(unix)]
use super::ScopedIgnoreSigpipe;

use super::{
    ConnectorEngine, ConnectorReadOutputs, ConnectorReadParams, ConnectorRegistryKey,
    ConnectorWriteOutputs, ConnectorWriteParams, FatalFileError, FileIoThreadState,
    INLINE_FLAG_HAS_NOT_ON, INLINE_FLAG_HAS_ON, IsamRuntimeAdapter, ManagedConnector,
    PipeAttachment, PostIoDispatchSpec, TxCheckpoint, WriteGateMode, active_path_or_empty,
};

use coblang_common::{FileStatusCode, FileStatusKind, RecordLockSlotOffset};

use coblang_fileio::{
    AdvancingSpec, CloseDisposition, DeclarativePresence, DeleteFileMissingPolicy,
    FileLockRegistry, InlineClausePresence, LockMode, OpenMode, PageOverflowOutcome,
    PostIoDispatch, ReadDirection, ReadLockPolicy, SequentialAdvancingMode, StartRelation,
    StatusClausePresence, VerbHandlerConfig, resolve_post_io_action, write_status_bytes,
};

use coblang_hir::{HirFileAccessMode, HirFileLockMode, HirFileOptionality};

use coblang_isam::{
    CollatingSequence, IsamAccessMode, KeyIndexId, KeySpec, StartRelation as IsamStartRelation,
};

use coblang_rt_core::{
    fileio_wire::{
        DECL_MASK_EXTEND, DECL_MASK_FILE, DECL_MASK_INPUT, DECL_MASK_IO, DECL_MASK_OUTPUT,
        FileDialectProfile, POST_IO_CONTINUE, POST_IO_FATAL_ABORT, POST_IO_FIRE_AT_END,
        POST_IO_FIRE_AT_EOP, POST_IO_FIRE_INVALID_KEY, POST_IO_FIRE_NOT_AT_END,
        POST_IO_FIRE_NOT_AT_EOP, POST_IO_FIRE_NOT_INVALID_KEY, POST_IO_INVOKE_DECL_EXTEND,
        POST_IO_INVOKE_DECL_FILE, POST_IO_INVOKE_DECL_INPUT, POST_IO_INVOKE_DECL_IO,
        POST_IO_INVOKE_DECL_OUTPUT,
    },
    with_global_runtime,
};

use std::collections::BTreeMap;

#[cfg(not(target_family = "wasm"))]
use std::io::Write as _;

use std::path::{Path, PathBuf};

/// Executes `WRITE` against `conn`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `rec_slice` - Record payload to write.
/// * `params` - [`ConnectorWriteParams`] specifying advancing and `RELATIVE KEY` inputs.
/// * `outs` - [`ConnectorWriteOutputs`] receiving updated `RELATIVE KEY`, `LINAGE-COUNTER`, and `AT END-OF-PAGE`.
pub(super) fn execute_write_on_connector(
    conn: &mut ManagedConnector,
    rec_slice: &[u8],
    params: ConnectorWriteParams,
    outs: &mut ConnectorWriteOutputs<'_>,
) -> FileStatusCode {
    #[cfg(not(target_family = "wasm"))]
    if let Some(PipeAttachment::BidirectionalCommand { child, .. }) = &mut conn.pipe {
        let trimmed_end = rec_slice
            .iter()
            .rposition(|&b| b != b' ')
            .map_or(0, |i| i + 1);
        if let Some(sin) = child.stdin.as_mut() {
            #[cfg(unix)]
            let _sigpipe_guard = ScopedIgnoreSigpipe::enter();
            let line_bytes: Vec<u8> = rec_slice.iter().take(trimmed_end).copied().collect();
            let _ignored = sin.write_all(&line_bytes);
            let _ignored = sin.write_all(b"\n");
            let _ignored = sin.flush();
        }
        return FileStatusKind::Success00.code();
    }
    #[cfg(target_family = "wasm")]
    if let Some(PipeAttachment::WasmHostRpcPipe {
        is_bidi: true,
        stdin_buf,
        ..
    }) = &mut conn.pipe
    {
        let trimmed_end = rec_slice
            .iter()
            .rposition(|&b| b != b' ')
            .map_or(0, |i| i + 1);
        stdin_buf.extend(rec_slice.iter().take(trimmed_end).copied());
        stdin_buf.push(b'\n');
        return FileStatusKind::Success00.code();
    }
    let adv_spec = decode_advancing_spec(params.adv_kind, params.adv_count, conn.spec.print_mode);
    let status = match &mut conn.engine {
        ConnectorEngine::Sequential(seq) => {
            let seq_adv = if params.adv_kind == 0
                && seq.config_mut().linage.is_none()
                && seq.config_mut().advancing_mode != SequentialAdvancingMode::LineFeedPrinter
            {
                AdvancingSpec::NoneRaw
            } else {
                adv_spec
            };
            let res = seq.write_record(rec_slice, seq_adv);
            *outs.end_of_page = res.page_overflow == PageOverflowOutcome::EndOfPageReached;
            if let Some(lc) = res.linage_counter {
                *outs.linage_counter = i64::try_from(lc).unwrap_or(-1);
            }
            res.status
        }
        ConnectorEngine::LineSequential(ls) => {
            let ls_adv = if params.adv_kind == 0 {
                AdvancingSpec::DefaultSingleLine
            } else {
                adv_spec
            };
            ls.write_record(rec_slice, ls_adv)
        }
        ConnectorEngine::Relative(rel) => {
            if conn.spec.access_mode == HirFileAccessMode::Sequential {
                let res = rel.write_sequential(rec_slice);
                if let Some(sk) = res.slot_key {
                    *outs.rel_key = i64::try_from(sk.get()).unwrap_or(-1);
                }
                res.status
            } else {
                let raw_slot = u64::try_from(params.rel_key_in).unwrap_or(0);
                rel.write_keyed(raw_slot, rec_slice).status
            }
        }
        ConnectorEngine::Indexed(isam) => execute_isam_write(isam, rec_slice),
    };
    if is_status_success(status) {
        if conn.pipe.is_some() || conn.spec.sharing_mode.is_some() {
            flush_connector_buffers(&mut conn.engine);
        }
        if let Some(pipe) = &mut conn.pipe {
            sync_pipe_attachment(pipe);
        }
        maybe_sync_connector(conn);
    }
    status
}

/// Flushes buffered data to OS storage when `COB_SYNC` is enabled.
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
pub(super) fn maybe_sync_connector(conn: &mut ManagedConnector) {
    if !conn.env_flags().sync_on_write() {
        return;
    }
    flush_connector_buffers(&mut conn.engine);
}

/// Executes `WRITE` on an [`IsamRuntimeAdapter`].
///
/// # Arguments
///
/// * `isam` - Mutable ISAM adapter.
/// * `rec_slice` - Record payload.
pub(super) fn execute_isam_write(
    isam: &mut IsamRuntimeAdapter,
    rec_slice: &[u8],
) -> FileStatusCode {
    isam.file.write(rec_slice).map_or_else(
        |_| FileStatusKind::PermanentError30.code(),
        FileStatusKind::code,
    )
}

/// Executes `REWRITE` against `conn`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `rec_slice` - Replacement record payload.
/// * `rel_key_in` - 1-based `RELATIVE KEY`.
pub(super) fn execute_rewrite_on_connector(
    conn: &mut ManagedConnector,
    rec_slice: &[u8],
    rel_key_in: i64,
) -> FileStatusCode {
    let status = match &mut conn.engine {
        ConnectorEngine::Sequential(seq) => seq.rewrite_record(rec_slice),
        ConnectorEngine::LineSequential(ls) => ls.rewrite_record(rec_slice),
        ConnectorEngine::Relative(rel) => {
            let rk = (conn.spec.access_mode != HirFileAccessMode::Sequential)
                .then(|| u64::try_from(rel_key_in).unwrap_or(0));
            rel.rewrite_record(rk, rec_slice)
        }
        ConnectorEngine::Indexed(isam) => match isam.file.rewrite(rec_slice) {
            Ok(FileStatusKind::RecordNotFound23)
                if conn.ext.dialect == FileDialectProfile::MicroFocus
                    && conn.spec.lock_mode == HirFileLockMode::Manual =>
            {
                FileStatusKind::InvalidKeySequence21.code()
            }
            Ok(kind) => kind.code(),
            Err(_) => FileStatusKind::PermanentError30.code(),
        },
    };
    if is_status_success(status) {
        maybe_sync_connector(conn);
    }
    status
}

/// Executes `DELETE` against `conn`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `rec_slice` - Current `FD` record bytes.
/// * `rel_key_in` - 1-based `RELATIVE KEY`.
pub(super) fn execute_delete_on_connector(
    conn: &mut ManagedConnector,
    rec_slice: &[u8],
    rel_key_in: i64,
) -> FileStatusCode {
    let status = match &mut conn.engine {
        ConnectorEngine::Sequential(_) | ConnectorEngine::LineSequential(_) => {
            FileStatusKind::RewriteDeleteWrongOpenMode49.code()
        }
        ConnectorEngine::Relative(rel) => {
            let rk = (conn.spec.access_mode != HirFileAccessMode::Sequential)
                .then(|| u64::try_from(rel_key_in).unwrap_or(0));
            rel.delete_record(rk)
        }
        ConnectorEngine::Indexed(isam) => {
            let pk_spec = isam.schema.primary_key();
            let pk_bytes = build_full_isam_key(pk_spec, rec_slice, None, pk_spec.total_byte_len());
            let res = if isam.access_mode == IsamAccessMode::Sequential {
                isam.file.delete_sequential()
            } else {
                isam.file.delete_by_primary_key(&pk_bytes)
            };
            res.map_or_else(
                |_| FileStatusKind::PermanentError30.code(),
                FileStatusKind::code,
            )
        }
    };
    if is_status_success(status) {
        maybe_sync_connector(conn);
    }
    status
}

/// Computes Micro Focus extended `[b'9', n]` status bytes on `OPEN` path errors (`9/009` bad directory, `9/021` `EISDIR`).
///
/// # Arguments
///
/// * `path` - Resolved physical path attempted by `OPEN`.
#[must_use]
pub(super) fn mf_open_extended_status(path: &Path) -> Option<[u8; 2]> {
    if path.as_os_str().is_empty() {
        return None;
    }
    if crate::rt_pal::rt_fs_is_dir(path) {
        Some([b'9', 21])
    } else if path
        .parent()
        .is_some_and(|par| !par.as_os_str().is_empty() && !crate::rt_pal::rt_fs_is_dir(par))
    {
        Some([b'9', 9])
    } else {
        None
    }
}

/// Executes physical `DELETE FILE` on `conn`, returning both raw 2-byte status (`'05'` or `[b'9', 13]`) and logical [`FileStatusCode`].
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `dyn_opt` - Optional dynamic `ASSIGN` bytes.
/// * `locks` - Intra-process [`FileLockRegistry`].
/// * `tx_checkpoints` - Active transactional checkpoints (rejects uncommitted dirty files with `"37"`).
pub(super) fn execute_delete_physical(
    conn: &mut ManagedConnector,
    dyn_opt: Option<&[u8]>,
    locks: &FileLockRegistry,
    tx_checkpoints: &BTreeMap<PathBuf, TxCheckpoint>,
) -> ([u8; 2], FileStatusCode) {
    if conn.active_mode.is_some() {
        let code = FileStatusKind::AlreadyOpen41.code();
        return (*code.as_bytes(), code);
    }
    if conn.closed_with_lock {
        let code = FileStatusKind::ClosedWithLock38.code();
        return (*code.as_bytes(), code);
    }
    let (path, pipe_opt) = match resolve_connector_open_path(conn, dyn_opt, OpenMode::Output) {
        Ok(pair) => pair,
        Err(code) => return (*code.as_bytes(), code),
    };
    if let Some(pipe) = pipe_opt {
        finish_pipe_attachment(pipe);
        let code = FileStatusKind::OpenPermissionDenied37.code();
        return (*code.as_bytes(), code);
    }
    if tx_checkpoints.get(&path).is_some_and(|cp| cp.dirty)
        && conn.spec.lock_mode == HirFileLockMode::Manual
        && conn.ext.dialect == FileDialectProfile::MicroFocus
    {
        let code = FileStatusKind::OpenPermissionDenied37.code();
        return (*code.as_bytes(), code);
    }
    if let coblang_fileio::LockOutcome::Denied(kind) =
        locks.register_open(&path, conn.lock_id, LockMode::Exclusive)
    {
        let code = kind.code();
        return (*code.as_bytes(), code);
    }
    locks.unregister_close(&path, conn.lock_id);

    let ov = resolve_effective_io_override(&conn.spec.file_name, Some(&path));
    let is_mf = ov
        .is_mf_format
        .unwrap_or(conn.ext.dialect == FileDialectProfile::MicroFocus);
    let missing_policy = if is_mf {
        DeleteFileMissingPolicy::MfExtended9_013
    } else {
        DeleteFileMissingPolicy::Status05
    };
    let target_exists = crate::rt_pal::rt_fs_exists(&path);
    if !target_exists {
        if !is_mf
            && conn.ext.dialect == FileDialectProfile::IsoStandard
            && conn.spec.optionality == HirFileOptionality::Required
        {
            let code = FileStatusKind::FileNotFound35.code();
            return (*code.as_bytes(), code);
        }
        return match missing_policy {
            DeleteFileMissingPolicy::Status05 => {
                let code = FileStatusKind::SuccessOptionalFile05.code();
                (*code.as_bytes(), code)
            }
            DeleteFileMissingPolicy::MfExtended9_013 => (
                missing_policy.missing_status_bytes(),
                FileStatusKind::FileNotFound35.code(),
            ),
        };
    }
    if has_cross_proc_lock_fs() && !crate::rt_pal::rt_fs_is_dir(&path) {
        let Ok(lf) = acquire_os_locks_for_path(&path, true, WriteGateMode::Bypass) else {
            let code = FileStatusKind::FileSharingConflict61.code();
            return (*code.as_bytes(), code);
        };
        release_held_os_locks(lf);
    }
    let code = if crate::rt_pal::rt_fs_remove_file(&path).is_ok() {
        FileStatusKind::Success00.code()
    } else {
        FileStatusKind::OpenPermissionDenied37.code()
    };
    (*code.as_bytes(), code)
}

/// Executes `START` (`FIRST`, `LAST`, or relational key positioning) on `conn`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `rec_slice` - `FD` record buffer.
/// * `start_kind` - `0..=4` relation, `5 = First`, `6 = Last`.
/// * `key_idx` - Key index (`0 = primary/relative`, `1.. = alternate`).
/// * `explicit_key` - Optional explicit key prefix bytes.
/// * `req_key_len` - Requested partial key byte length (`0` = full key).
/// * `rel_key_in` - 1-based `RELATIVE KEY`.
pub(super) fn execute_start_on_connector(
    conn: &mut ManagedConnector,
    rec_slice: &[u8],
    start_kind: i32,
    key_idx: u16,
    explicit_key: Option<&[u8]>,
    req_key_len: usize,
    rel_key_in: i64,
) -> FileStatusCode {
    match &mut conn.engine {
        ConnectorEngine::Sequential(_) | ConnectorEngine::LineSequential(_) => {
            FileStatusKind::ReadWrongOpenMode47.code()
        }
        ConnectorEngine::Relative(rel) => match start_kind {
            5 => rel.start(StartRelation::GreaterOrEqual, 1),
            6 => rel.start(StartRelation::LessOrEqual, u64::MAX / 4),
            _ => {
                let raw_slot = u64::try_from(rel_key_in).unwrap_or(0);
                rel.start(decode_rel_start_relation(start_kind), raw_slot)
            }
        },
        ConnectorEngine::Indexed(isam) => execute_isam_start(
            isam,
            rec_slice,
            start_kind,
            key_idx,
            explicit_key,
            req_key_len,
        ),
    }
}

/// Executes `START` on an [`IsamRuntimeAdapter`].
///
/// # Arguments
///
/// * `isam` - Mutable ISAM adapter.
/// * `rec_slice` - `FD` record buffer.
/// * `start_kind` - `0..=4` relation, `5 = First`, `6 = Last`.
/// * `key_idx` - Key index (`0 = primary`, `1.. = alternate`).
/// * `explicit_key` - Optional explicit key slice.
/// * `req_key_len` - Optional partial key prefix length.
pub(super) fn execute_isam_start(
    isam: &mut IsamRuntimeAdapter,
    rec_slice: &[u8],
    start_kind: i32,
    key_idx: u16,
    explicit_key: Option<&[u8]>,
    req_key_len: usize,
) -> FileStatusCode {
    if start_kind == 5 || start_kind == 6 {
        let use_col = isam.schema.primary_key().applies_collation();
        let extreme_byte = if use_col {
            find_collation_extreme_byte(isam.schema.collating(), start_kind == 6)
        } else if start_kind == 6 {
            u8::MAX
        } else {
            0
        };
        let rel = if start_kind == 5 {
            IsamStartRelation::GreaterOrEqual
        } else {
            IsamStartRelation::LessOrEqual
        };
        return match isam.file.start(KeyIndexId::PRIMARY, rel, &[extreme_byte]) {
            Ok(kind) => {
                if kind.code().is_success() {
                    isam.active_kor = 0;
                }
                kind.code()
            }
            Err(_) => FileStatusKind::PermanentError30.code(),
        };
    }

    let kid = resolve_isam_key_id(key_idx);
    let Ok(kspec) = isam.schema.key_spec(kid) else {
        return FileStatusKind::RecordNotFound23.code();
    };
    let full_len = kspec.total_byte_len();
    if req_key_len > full_len {
        return FileStatusKind::RecordNotFound23.code();
    }
    let eff_len = if req_key_len > 0 {
        req_key_len
    } else {
        explicit_key.map_or(full_len, |k| k.len().clamp(1, full_len))
    };
    let full_raw = build_full_isam_key(kspec, rec_slice, explicit_key, full_len);
    let prefix = full_raw.get(..eff_len).unwrap_or(&full_raw);
    let rel = decode_isam_start_relation(start_kind);

    match isam.file.start(kid, rel, prefix) {
        Ok(FileStatusKind::RecordNotFound23)
            if isam.is_gc_isam && rel == IsamStartRelation::Less =>
        {
            let use_col = kspec.applies_collation();
            let lo_byte = if use_col {
                find_collation_extreme_byte(isam.schema.collating(), false)
            } else {
                0
            };
            let st_kind = isam
                .file
                .start(kid, IsamStartRelation::GreaterOrEqual, &[lo_byte])
                .unwrap_or(FileStatusKind::PermanentError30);
            if st_kind.code().is_success() {
                isam.active_kor = key_idx;
            }
            st_kind.code()
        }
        Ok(st_kind) => {
            if st_kind.code().is_success() {
                isam.active_kor = key_idx;
            }
            st_kind.code()
        }
        Err(_) => FileStatusKind::PermanentError30.code(),
    }
}

/// Finds the raw byte (`0x00..=0xFF`) with minimum (`want_max == false`) or maximum (`want_max == true`) weight.
///
/// # Arguments
///
/// * `collating` - ISAM [`CollatingSequence`].
/// * `want_max` - `false` for lowest-collating byte, `true` for highest-collating byte.
pub(super) fn find_collation_extreme_byte(collating: &CollatingSequence, want_max: bool) -> u8 {
    let mut best_byte = 0_u8;
    let mut best_weight = collating.encode_key(&[0_u8]).first().copied().unwrap_or(0);
    for b in 1_u8..=u8::MAX {
        let w = collating.encode_key(&[b]).first().copied().unwrap_or(b);
        if (want_max && w > best_weight) || (!want_max && w < best_weight) {
            best_weight = w;
            best_byte = b;
        }
    }
    best_byte
}

/// Assembles a full-width raw key for `kspec` from `explicit_key` or `rec_buf` segments.
///
/// # Arguments
///
/// * `kspec` - ISAM [`KeySpec`].
/// * `rec_buf` - `FD` record buffer.
/// * `explicit_key` - Optional explicit `KEY IS` slice.
/// * `full_len` - Expected full key length.
pub(super) fn build_full_isam_key(
    kspec: &KeySpec,
    rec_buf: &[u8],
    explicit_key: Option<&[u8]>,
    full_len: usize,
) -> Vec<u8> {
    if let Some(ek) = explicit_key
        && kspec.segments().len() == 1
    {
        let mut out = vec![b' '; full_len];
        for (d, &s) in out.iter_mut().zip(ek.iter().take(full_len)) {
            *d = s;
        }
        return out;
    }
    extract_segments_from_record(kspec, rec_buf)
}

/// Extracts and concatenates all byte segments of `kspec` from `record` (space-padding if short).
///
/// # Arguments
///
/// * `kspec` - ISAM [`KeySpec`].
/// * `record` - Record bytes.
pub(super) fn extract_segments_from_record(kspec: &KeySpec, record: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(kspec.total_byte_len());
    for seg in kspec.segments() {
        let start = seg.offset() as usize;
        let len = seg.length() as usize;
        for idx in 0..len {
            let b = record
                .get(start.saturating_add(idx))
                .copied()
                .unwrap_or(b' ');
            out.push(b);
        }
    }
    out
}

/// Copies `src` into `dst`, padding any remaining trailing bytes of `dst` with `pad_byte`.
///
/// # Arguments
///
/// * `dst` - Mutable `FD` record buffer.
/// * `src` - Read record bytes.
/// * `pad_byte` - Pad byte (`b' '` by default).
pub(super) fn copy_record_into_fd(dst: &mut [u8], src: &[u8], pad_byte: u8) {
    let n = src.len().min(dst.len());
    let _ignored = dst
        .get_mut(..n)
        .zip(src.get(..n))
        .map(|(d, s)| d.copy_from_slice(s));
    let _ignored = dst.get_mut(n..).map(|tail| tail.fill(pad_byte));
}

/// Writes 2 ASCII status bytes into `status_ptr` when non-null.
///
/// # Arguments
///
/// * `status_ptr` - Optional 2-byte status destination pointer.
/// * `code` - [`FileStatusCode`] to store.
///
/// # Safety
///
/// When non-null, `status_ptr` must point to at least 2 writable bytes.
#[expect(
    unsafe_code,
    reason = "Audited 2-byte `FILE STATUS` store when non-null."
)]
pub(super) unsafe fn store_status_if_present(status_ptr: *mut u8, code: FileStatusCode) {
    if !status_ptr.is_null() {
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        let slot: &mut [u8; 2] = unsafe { &mut *status_ptr.cast::<[u8; 2]>() };
        write_status_bytes(code, slot);
    }
}

/// Captures a [`FatalFileError`] from `conn_key` into `st.last_fatal`.
///
/// # Arguments
///
/// * `st` - Thread file state.
/// * `conn_key` - Connector registry key.
/// * `code` - Fatal [`FileStatusCode`].
pub(super) fn record_fatal_error(
    st: &mut FileIoThreadState,
    conn_key: &ConnectorRegistryKey,
    code: FileStatusCode,
) {
    let verb_name = with_global_runtime(|rt| {
        let raw = rt.exceptions().exception_statement_31();
        String::from(String::from_utf8_lossy(&raw).trim())
    });
    let (file_name, assign_label, extra_line, has_source_location) =
        if let Some(conn) = st.connectors.get_mut(conn_key) {
            (
                conn.spec.file_name.clone(),
                conn.last_assign_display.clone(),
                conn.pending_diag_note.take(),
                conn.ext.has_source_location,
            )
        } else {
            (conn_key.to_diag_string(), String::from("''"), None, false)
        };
    st.last_fatal = Some(FatalFileError {
        file_name,
        code,
        assign_label,
        verb_name,
        extra_line,
        has_source_location,
    });
}

impl PostIoDispatchSpec {
    /// Constructs a plain (no inline `AT END` / `INVALID KEY` / `EOP`) [`PostIoDispatchSpec`].
    ///
    /// # Arguments
    ///
    /// * `status_ptr` - Optional `FILE STATUS` 2-byte target pointer.
    /// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
    #[must_use]
    pub(super) const fn plain(status_ptr: *mut u8, decl_mask: i32) -> Self {
        Self::with_handlers(0, 0, status_ptr, decl_mask)
    }

    /// Constructs a [`PostIoDispatchSpec`] with explicit `verb_flavor` and `inline_flags`.
    ///
    /// # Arguments
    ///
    /// * `verb_flavor` - `0=plain`, `1=AT END`, `2=INVALID KEY`, `3=WRITE EOP`, `4=DELETE FILE ON EXCEPTION`.
    /// * `inline_flags` - Bitmask of `INLINE_FLAG_HAS_ON` and `INLINE_FLAG_HAS_NOT_ON`.
    /// * `status_ptr` - Optional `FILE STATUS` 2-byte target pointer.
    /// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
    #[must_use]
    pub(super) const fn with_handlers(
        verb_flavor: i32,
        inline_flags: i32,
        status_ptr: *mut u8,
        decl_mask: i32,
    ) -> Self {
        Self {
            verb_flavor,
            inline_flags,
            status_ptr,
            decl_mask,
            reached_eop: false,
        }
    }
}

/// Computes the final `POST_IO_*` return code for MLIR structured control-flow dispatch.
///
/// # Arguments
///
/// * `st` - Thread file state (records `last_fatal` on `POST_IO_FATAL_ABORT`).
/// * `conn_key` - Connector registry key.
/// * `code` - Completed [`FileStatusCode`].
/// * `effective_mode` - Active or attempted [`OpenMode`].
/// * `spec` - Bundled [`PostIoDispatchSpec`] handler and status metadata.
#[expect(
    unsafe_code,
    reason = "Updates non-null 2-byte `FILE STATUS` buffer when ANS X3.23-1974 (`Cobol74`) status mapping applies."
)]
pub(super) fn finalize_post_io(
    st: &mut FileIoThreadState,
    conn_key: &ConnectorRegistryKey,
    code: FileStatusCode,
    effective_mode: Option<OpenMode>,
    spec: PostIoDispatchSpec,
) -> i32 {
    let verb_flavor = spec.verb_flavor;
    let has_on = (spec.inline_flags & INLINE_FLAG_HAS_ON) != 0;
    let has_not_on = (spec.inline_flags & INLINE_FLAG_HAS_NOT_ON) != 0;
    let has_status_item = !spec.status_ptr.is_null();
    if has_status_item
        && st
            .connectors
            .get(conn_key)
            .is_some_and(|c| c.ext.dialect == FileDialectProfile::Cobol74)
    {
        let c74 = coblang_fileio::map_cobol74_file_status(code);
        // SAFETY: Caller already validated non-null `spec.status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(spec.status_ptr, c74) };
    }
    let decl_mask = spec.decl_mask;
    let reached_eop = spec.reached_eop;
    let non_zero_name = (*code.as_bytes() != *b"00").then(|| {
        let fname = st
            .connectors
            .get(conn_key)
            .map_or_else(|| conn_key.to_diag_string(), |c| c.spec.file_name.clone());
        crate::m13_abi::record_io_exception_status(*code.as_bytes(), &fname, !has_status_item);
        fname
    });
    let file_name_ref = non_zero_name.as_deref().unwrap_or("");

    if verb_flavor == 4 {
        return if code == FileStatusKind::Success00.code() {
            if has_not_on {
                POST_IO_FIRE_NOT_INVALID_KEY
            } else {
                POST_IO_CONTINUE
            }
        } else {
            POST_IO_FIRE_INVALID_KEY
        };
    }

    let matched_decl = select_matching_declarative_rc(decl_mask, effective_mode);
    let kind = status_code_to_kind(code);
    let handlers = VerbHandlerConfig {
        at_end_clause: if verb_flavor == 1 && has_on {
            InlineClausePresence::Present
        } else {
            InlineClausePresence::Absent
        },
        invalid_key_clause: if verb_flavor == 2 && has_on {
            InlineClausePresence::Present
        } else {
            InlineClausePresence::Absent
        },
        declarative: if matched_decl.is_some() {
            DeclarativePresence::MatchingUseProcedure
        } else {
            DeclarativePresence::None
        },
        file_status_item: if has_status_item {
            StatusClausePresence::Declared
        } else {
            StatusClausePresence::Undeclared
        },
    };

    match resolve_post_io_action(file_name_ref, kind, handlers) {
        Ok(PostIoDispatch::NormalCompletion) => match verb_flavor {
            1 if has_not_on => POST_IO_FIRE_NOT_AT_END,
            2 if has_not_on => POST_IO_FIRE_NOT_INVALID_KEY,
            3 if reached_eop && has_on => POST_IO_FIRE_AT_EOP,
            3 if !reached_eop && has_not_on => POST_IO_FIRE_NOT_AT_EOP,
            _ => POST_IO_CONTINUE,
        },
        Ok(PostIoDispatch::FireAtEnd) => POST_IO_FIRE_AT_END,
        Ok(PostIoDispatch::FireInvalidKey) => POST_IO_FIRE_INVALID_KEY,
        Ok(PostIoDispatch::InvokeDeclarative) => matched_decl.unwrap_or(POST_IO_CONTINUE),
        Ok(PostIoDispatch::AbsorbViaFileStatus) => POST_IO_CONTINUE,
        Err(_) => {
            record_fatal_error(st, conn_key, code);
            POST_IO_FATAL_ABORT
        }
    }
}

/// Selects the matching `POST_IO_INVOKE_DECL_*` return code from `decl_mask` and `mode`.
///
/// # Arguments
///
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
/// * `mode` - Active or attempted [`OpenMode`].
pub(super) const fn select_matching_declarative_rc(
    decl_mask: i32,
    mode: Option<OpenMode>,
) -> Option<i32> {
    if (decl_mask & DECL_MASK_FILE) != 0 {
        return Some(POST_IO_INVOKE_DECL_FILE);
    }
    match mode {
        Some(OpenMode::Input) if (decl_mask & DECL_MASK_INPUT) != 0 => {
            Some(POST_IO_INVOKE_DECL_INPUT)
        }
        Some(OpenMode::Output) if (decl_mask & DECL_MASK_OUTPUT) != 0 => {
            Some(POST_IO_INVOKE_DECL_OUTPUT)
        }
        Some(OpenMode::Io) if (decl_mask & DECL_MASK_IO) != 0 => Some(POST_IO_INVOKE_DECL_IO),
        Some(OpenMode::Extend) if (decl_mask & DECL_MASK_EXTEND) != 0 => {
            Some(POST_IO_INVOKE_DECL_EXTEND)
        }
        _ => None,
    }
}

/// Returns `true` when `code` is in class `0x` (`'0'` leading status character).
///
/// # Arguments
///
/// * `code` - [`FileStatusCode`] to inspect.
pub(super) fn is_status_success(code: FileStatusCode) -> bool {
    code.as_bytes().first().copied() == Some(b'0')
}

/// Maps a 2-byte [`FileStatusCode`] back to its [`FileStatusKind`] variant.
///
/// # Arguments
///
/// * `code` - 2-byte [`FileStatusCode`].
pub(super) fn status_code_to_kind(code: FileStatusCode) -> FileStatusKind {
    FileStatusKind::ALL
        .iter()
        .copied()
        .find(|k| k.code() == code)
        .unwrap_or(FileStatusKind::PermanentError30)
}

/// Maps `0..=3` to [`OpenMode`].
///
/// # Arguments
///
/// * `code` - ABI integer code.
pub(super) const fn decode_open_mode(code: i32) -> OpenMode {
    match code {
        1 => OpenMode::Output,
        2 => OpenMode::Io,
        3 => OpenMode::Extend,
        _ => OpenMode::Input,
    }
}

/// Maps `0..=4` to [`CloseDisposition`].
///
/// # Arguments
///
/// * `code` - ABI integer code.
pub(super) const fn decode_close_disp(code: i32) -> CloseDisposition {
    match code {
        1 => CloseDisposition::WithLock,
        2 => CloseDisposition::NoRewind,
        3 | 4 => CloseDisposition::ReelUnit,
        _ => CloseDisposition::Normal,
    }
}

/// Polls `op` on `"51"` (`RecordLocked51`) or `"61"` (`FileSharingConflict61`) according to `retry`.
///
/// # Arguments
///
/// * `retry` - Decoded [`coblang_hir::HirFileRetrySpec`].
/// * `op` - File operation closure returning [`FileStatusCode`].
pub(super) fn run_with_lock_retry<F: FnMut() -> FileStatusCode>(
    retry: coblang_hir::HirFileRetrySpec,
    mut op: F,
) -> FileStatusCode {
    let mut code = op();
    let is_contended = |c: FileStatusCode| {
        c == FileStatusKind::FileSharingConflict61.code()
            || c == FileStatusKind::RecordLocked51.code()
    };
    if !is_contended(code) {
        return code;
    }
    let sec_unit = crate::cob_builtins_abi::cobol_sleep_second_duration();
    let poll_step_ms = u64::try_from((sec_unit.as_millis() / 12).clamp(2, 20)).unwrap_or(10);
    let poll_step = std::time::Duration::from_millis(poll_step_ms);
    let sec_unit_ms = u64::try_from(sec_unit.as_millis()).unwrap_or(1_000);
    match retry {
        coblang_hir::HirFileRetrySpec::None
        | coblang_hir::HirFileRetrySpec::Seconds(0)
        | coblang_hir::HirFileRetrySpec::Times(0) => code,
        coblang_hir::HirFileRetrySpec::Times(times) => {
            for _ in 0..times {
                crate::rt_pal::rt_sleep(poll_step);
                code = op();
                if !is_contended(code) {
                    break;
                }
            }
            code
        }
        coblang_hir::HirFileRetrySpec::Seconds(secs) => {
            let budget_ms = sec_unit_ms.saturating_mul(u64::from(secs));
            let deadline_ms = crate::rt_pal::rt_monotonic_ms().saturating_add(budget_ms);
            while is_contended(code) {
                let now_ms = crate::rt_pal::rt_monotonic_ms();
                if now_ms >= deadline_ms {
                    break;
                }
                let sleep_ms = poll_step_ms.min(deadline_ms.saturating_sub(now_ms));
                crate::rt_pal::rt_sleep_ms(sleep_ms);
                code = op();
            }
            code
        }
        coblang_hir::HirFileRetrySpec::Forever => {
            let safety_deadline_ms =
                crate::rt_pal::rt_monotonic_ms().saturating_add(sec_unit_ms.saturating_mul(30));
            while is_contended(code) && crate::rt_pal::rt_monotonic_ms() < safety_deadline_ms {
                crate::rt_pal::rt_sleep(poll_step);
                code = op();
            }
            code
        }
    }
}

/// Executes sequential `READ NEXT/PREVIOUS ... ADVANCING ON LOCK`, skipping records locked by other connectors/processes.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `locks` - Shared [`FileLockRegistry`].
/// * `rec_buf` - Destination `FD` record buffer.
/// * `read_kind` - `0 = Next`, `1 = Previous`.
/// * `out_len` - Output actual record byte length.
/// * `out_rel` - Output 1-based `RELATIVE KEY`.
pub(super) fn execute_advancing_on_lock_read(
    conn: &mut ManagedConnector,
    locks: &FileLockRegistry,
    rec_buf: &mut [u8],
    read_kind: i32,
    out_len: &mut i64,
    out_rel: &mut i64,
) -> FileStatusCode {
    let pad = conn.spec.padding_byte;
    let active_path = conn.active_path.clone();
    match &mut conn.engine {
        ConnectorEngine::Relative(rel) => {
            let dir = if read_kind == 1 {
                ReadDirection::Previous
            } else {
                ReadDirection::Next
            };
            let p = active_path_or_empty(active_path.as_deref());
            loop {
                let res = rel.read_sequential(dir, ReadLockPolicy::WithNoLock);
                if let Some(sk) = res.slot_key
                    && matches!(
                        locks.check_not_locked_by_other(p, conn.lock_id, sk.get()),
                        coblang_fileio::LockOutcome::Denied(_)
                    )
                {
                    continue;
                }
                if let Some(bytes) = &res.record {
                    copy_record_into_fd(rec_buf, bytes, pad);
                    *out_len = i64::try_from(res.actual_len.unwrap_or(bytes.len())).unwrap_or(0);
                }
                if let Some(sk) = res.slot_key {
                    *out_rel = i64::try_from(sk.get()).unwrap_or(-1);
                }
                return res.status;
            }
        }
        ConnectorEngine::Indexed(isam) => {
            let p = active_path_or_empty(active_path.as_deref());
            loop {
                let step = if read_kind == 1 {
                    isam.file
                        .read_previous_with_lock(ReadLockPolicy::WithNoLock)
                } else {
                    isam.file.read_next_with_lock(ReadLockPolicy::WithNoLock)
                };
                match step {
                    Ok((kind, Some(bytes))) => {
                        let pk_spec = isam.schema.primary_key();
                        let pk_raw =
                            build_full_isam_key(pk_spec, &bytes, None, pk_spec.total_byte_len());
                        let slot = RecordLockSlotOffset::from_key_bytes(&pk_raw);
                        if matches!(
                            locks.check_slot_not_locked_by_other(p, conn.lock_id, slot),
                            coblang_fileio::LockOutcome::Denied(_)
                        ) {
                            continue;
                        }
                        copy_record_into_fd(rec_buf, &bytes, pad);
                        *out_len = i64::try_from(bytes.len()).unwrap_or(0);
                        return kind.code();
                    }
                    Ok((kind, None)) => return kind.code(),
                    Err(_) => return FileStatusKind::PermanentError30.code(),
                }
            }
        }
        _ => execute_read_on_connector(
            conn,
            rec_buf,
            ConnectorReadParams {
                read_kind,
                key_idx: 0,
                explicit_key: None,
                rel_key_in: -1,
            },
            ReadLockPolicy::WithNoLock,
            &mut ConnectorReadOutputs {
                rec_len: out_len,
                rel_key: out_rel,
            },
        ),
    }
}

/// Releases any held single-record lock on the record rewritten by `REWRITE ... WITH NO LOCK`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `locks` - Shared [`FileLockRegistry`].
/// * `rec_slice` - Rewritten record bytes.
/// * `rel_key_in` - 1-based `RELATIVE KEY`.
pub(super) fn release_rewrite_record_lock(
    conn: &ManagedConnector,
    locks: &FileLockRegistry,
    rec_slice: &[u8],
    rel_key_in: i64,
) {
    let path = active_path_or_empty(conn.active_path.as_deref());
    match &conn.engine {
        ConnectorEngine::Relative(_) => {
            if let Ok(slot_num) = u64::try_from(rel_key_in)
                && slot_num > 0
            {
                locks.release_single_lock(path, conn.lock_id, slot_num);
            }
        }
        ConnectorEngine::Indexed(isam) => {
            let pk_spec = isam.schema.primary_key();
            let pk_raw = build_full_isam_key(pk_spec, rec_slice, None, pk_spec.total_byte_len());
            let slot = RecordLockSlotOffset::from_key_bytes(&pk_raw);
            locks.release_single_lock_slot(path, conn.lock_id, slot);
        }
        _ => {}
    }
}
