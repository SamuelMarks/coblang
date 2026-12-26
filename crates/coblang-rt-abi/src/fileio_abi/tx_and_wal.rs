//! Cohesive `tx_and_wal` submodule for `fileio_abi`.

use super::assign_resolver::ensure_connector_registered;

use crate::fileio_abi::TX_APPLY_SCOPE;

use super::extfh_bridge::maybe_trace_open;

use super::fh_registers_abi::{
    decode_open_mode, finalize_post_io, is_status_success, mf_open_extended_status,
    run_with_lock_retry, select_matching_declarative_rc, store_status_if_present,
};

use super::indexed_ops_abi::close_engine_only;

use super::open_close_abi::{
    dispatch_callfh_open, ensure_connector_fh_reg, sync_fh_reg_before_open,
};

use super::seq_rel_ops_abi::{execute_open_on_connector, resolve_effective_io_override};

use super::state_and_connectors::{
    acquire_wal_owner_lock, active_callfh_handler, bind_active_engine_tx_journal,
    commit_enrolled_ws_snapshots, is_apply_commit_file_allowed, open_existing_page_io,
    propagate_tx_file_status, remember_connector_status_ptr, rollback_enrolled_ws_snapshots,
    with_fileio_state, with_fileio_state_mut,
};

use super::{
    ConnectorEngine, ConnectorOpenRequest, ConnectorRegistryKey, DirtyRollbackEntry,
    EnrolledWsSnapshot, FatalFileError, ManagedConnector, PostIoDispatchSpec, RollbackAction,
    TxBaselineKind, TxCheckpoint, implicit_close_open_files_with_warning,
};

use crate::cob_lifecycle_abi::{HostStderrWriter, HostStdoutWriter};

use crate::field_abi::read_raw_slice;

use coblang_common::{FileStatusCode, FileStatusKind};

use coblang_fileio::{CloseDisposition, LinageParams, OpenMode, RelativeSlotJournal};

use coblang_hir::HirFileOrganization;

use coblang_isam::{
    DiskAccessPerm, InMemoryWalStorage, IsamOpenMode, OsWalStorage, Pager, WalAttachMode,
    WalJournal, WalStoragePort,
};

use coblang_rt_core::{
    fileio_wire::{
        FileDialectProfile, POST_IO_FATAL_ABORT, POST_IO_FIRE_AT_END, decode_file_connector_spec,
    },
    with_global_runtime,
};

use std::collections::BTreeMap;

use std::io::Write as _;

use std::path::{Path, PathBuf};

use std::sync::Arc;

/// Checkpoints a single [`TxCheckpoint`] entry during `COMMIT` without whole-file `fs::read` on WAL/Relative/append files.
///
/// # Arguments
///
/// * `path` - Physical file path.
/// * `cp` - Mutable [`TxCheckpoint`] to advance to the newly committed state.
/// * `org_hint` - Optional [`HirFileOrganization`] observed from active/registered connectors on `path`.
/// * `vfs_active` - Whether `MemoryVfs` mode is active.
pub(super) fn advance_checkpoint_on_commit(
    path: &Path,
    cp: &mut TxCheckpoint,
    org_hint: Option<(HirFileOrganization, Option<OpenMode>)>,
    vfs_active: bool,
) {
    let org = org_hint.map(|(o, _)| o);
    let mode = org_hint.and_then(|(_, m)| m);
    match &mut cp.baseline {
        TxBaselineKind::IsamWal { mem_wal, .. } => {
            if let Some(mw) = mem_wal {
                let _ignored = WalJournal::new(mw.clone()).commit_checkpoint();
            } else {
                let _ignored =
                    WalJournal::new(OsWalStorage::for_data_path(path)).commit_checkpoint();
            }
        }
        TxBaselineKind::RelativeSlotDelta(journal) => {
            journal
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .commit_checkpoint();
        }
        TxBaselineKind::TruncateToByteLen(len_slot) => {
            if mode == Some(OpenMode::Io) {
                cp.baseline = crate::rt_pal::rt_fs_read(path).ok().map_or(
                    TxBaselineKind::AbsentBeforeOpen,
                    TxBaselineKind::FullSnapshot,
                );
            } else if let Some(len) = crate::rt_pal::rt_fs_file_len(path) {
                *len_slot = len;
            }
        }
        TxBaselineKind::AbsentBeforeOpen | TxBaselineKind::FullSnapshot(_) => {
            let file_present = crate::rt_pal::rt_fs_is_file(path);
            if org == Some(HirFileOrganization::Indexed) && (vfs_active || file_present) {
                if !vfs_active {
                    let _ignored =
                        WalJournal::new(OsWalStorage::for_data_path(path)).commit_checkpoint();
                }
                cp.baseline = TxBaselineKind::IsamWal {
                    owner_lock: acquire_wal_owner_lock(path),
                    mem_wal: vfs_active
                        .then(|| InMemoryWalStorage::new(format!("{}.wal", path.display()))),
                };
            } else if !vfs_active && org == Some(HirFileOrganization::Relative) && file_present {
                cp.baseline = TxBaselineKind::RelativeSlotDelta(RelativeSlotJournal::shared());
            } else if matches!(
                org,
                Some(HirFileOrganization::Sequential | HirFileOrganization::LineSequential)
            ) && matches!(mode, Some(OpenMode::Extend | OpenMode::Output))
            {
                cp.baseline = crate::rt_pal::rt_fs_file_len(path).map_or(
                    TxBaselineKind::AbsentBeforeOpen,
                    TxBaselineKind::TruncateToByteLen,
                );
            } else {
                cp.baseline = crate::rt_pal::rt_fs_read(path).ok().map_or(
                    TxBaselineKind::AbsentBeforeOpen,
                    TxBaselineKind::FullSnapshot,
                );
            }
        }
    }
    cp.dirty = false;
    cp.dirty_file_name = None;
}

/// Flushes open buffers, checkpoints `COBLWAL1` & `RelativeSlotJournal` logs (`O(dirty)`), and releases all active record locks.
pub(super) fn commit_all_active_connectors() -> i32 {
    commit_enrolled_ws_snapshots();
    let mut first_err_file: Option<String> = None;
    let mut touched_enrolled: Vec<String> = Vec::new();
    with_fileio_state_mut(|st| {
        let vfs_active = crate::wasm_host_abi::is_memory_vfs_mode_active();
        let locks = st.locks.clone();
        let mut path_orgs: BTreeMap<PathBuf, (HirFileOrganization, Option<OpenMode>)> =
            BTreeMap::new();
        for conn in st.connectors.values_mut() {
            if !is_apply_commit_file_allowed(&conn.spec.file_name) {
                continue;
            }
            conn.tx_marked_dirty.set(false);
            let flush_ok = flush_connector_buffers(&mut conn.engine);
            let wal_ok = if let ConnectorEngine::Indexed(isam) = &mut conn.engine {
                isam.file.commit_wal_transaction().is_ok()
            } else {
                true
            };
            if conn.active_mode.is_some() {
                if !flush_ok || !wal_ok {
                    conn.last_code = FileStatusCode::from_kind(FileStatusKind::PermanentError30);
                    if first_err_file.is_none() {
                        first_err_file = Some(conn.spec.file_name.clone());
                    }
                } else {
                    touched_enrolled.push(conn.spec.file_name.clone());
                }
            }
            if conn.pipe.is_none()
                && let Some(p) = &conn.active_path
            {
                locks.release_all_record_locks(p, conn.lock_id);
                path_orgs.insert(p.clone(), (conn.spec.organization, conn.active_mode));
                if resolve_effective_io_override(&conn.spec.file_name, Some(p)).with_rollback
                    != Some(false)
                {
                    st.tx_checkpoints
                        .entry(p.clone())
                        .or_insert_with(|| TxCheckpoint {
                            baseline: TxBaselineKind::AbsentBeforeOpen,
                            dirty: false,
                            dirty_file_name: None,
                            dirty_mode: OpenMode::Io,
                        });
                }
            }
            if let ConnectorEngine::Relative(rel) = &mut conn.engine {
                let _ignored = rel.unlock_records();
            }
        }
        for (p, cp) in &mut st.tx_checkpoints {
            let org_hint = path_orgs.get(p).copied();
            advance_checkpoint_on_commit(p, cp, org_hint, vfs_active);
        }
        for conn in st.connectors.values_mut() {
            if is_apply_commit_file_allowed(&conn.spec.file_name)
                && conn.pipe.is_none()
                && conn.active_mode != Some(OpenMode::Input)
                && let Some(p) = conn.active_path.as_deref()
                && let Some(cp) = st.tx_checkpoints.get(p)
            {
                bind_active_engine_tx_journal(&mut conn.engine, &cp.baseline, p);
            }
        }
    });
    for fname in touched_enrolled {
        propagate_tx_file_status(&fname, *b"00");
    }
    first_err_file.map_or(0, |bad_fname| {
        propagate_tx_file_status(&bad_fname, *b"30");
        30
    })
}

/// Replays `<path>.wal` (or `mem_wal` under `MemoryVfs`) directly onto a closed `COBLISAM` file in `O(dirty_pages)`.
///
/// # Arguments
///
/// * `path` - Physical path of the closed `COBLISAM` file.
/// * `mem_wal` - Optional in-memory WAL storage when freestanding `MemoryVfs` is active.
pub(super) fn replay_closed_isam_wal(path: &Path, mem_wal: Option<&InMemoryWalStorage>) -> bool {
    let Ok(io) = open_existing_page_io(path, DiskAccessPerm::ReadWrite) else {
        return false;
    };
    let Ok(mut pager) = Pager::open_existing(io) else {
        return false;
    };
    if let Some(mw) = mem_wal {
        let mut wal = WalJournal::new(mw.clone());
        wal.rollback(&mut pager).ok().flatten().is_some()
    } else {
        let mut wal = WalJournal::new(OsWalStorage::for_data_path(path));
        wal.rollback(&mut pager).ok().flatten().is_some()
    }
}

/// Restores a single dirty checkpoint entry, returning `Some(dirty_fname)` if an I/O failure occurred.
///
/// # Arguments
///
/// * `connectors` - Thread connector registry.
/// * `entry` - Dirty checkpoint entry to roll back.
pub(super) fn apply_single_dirty_rollback(
    connectors: &mut BTreeMap<ConnectorRegistryKey, ManagedConnector>,
    entry: DirtyRollbackEntry,
) -> Option<String> {
    let (path, action, dirty_fname, dirty_mode) = entry;
    let close_active_on_path = |conns: &mut BTreeMap<ConnectorRegistryKey, ManagedConnector>| {
        let mut open_keys: Vec<(ConnectorRegistryKey, OpenMode)> = Vec::new();
        for (k, conn) in conns {
            if let Some(m) = conn.active_mode
                && conn.pipe.is_none()
                && conn.active_path.as_deref() == Some(path.as_path())
            {
                let _ignored = close_engine_only(&mut conn.engine, CloseDisposition::Normal);
                open_keys.push((k.clone(), m));
            }
        }
        open_keys
    };
    let (open_keys, has_restored_file, io_ok) = match action {
        RollbackAction::ReplayIsamWal(mem_wal) => {
            let mut rolled_in_place = false;
            let mut ok = true;
            for conn in connectors.values_mut() {
                if conn.active_mode.is_some()
                    && conn.pipe.is_none()
                    && conn.active_path.as_deref() == Some(path.as_path())
                    && let ConnectorEngine::Indexed(isam) = &mut conn.engine
                {
                    ok &= isam.file.rollback_wal_transaction().is_ok();
                    rolled_in_place = true;
                }
            }
            if !rolled_in_place {
                let _ignored = replay_closed_isam_wal(&path, mem_wal.as_ref());
                if let Some((_, conn)) = connectors
                    .iter_mut()
                    .find(|(_, c)| c.pipe.is_none() && c.spec.file_name == dirty_fname)
                {
                    reopen_engine_after_rollback(&mut conn.engine, &path, dirty_mode);
                    isam_reattach_after_rollback(&mut conn.engine, &path, mem_wal);
                    conn.active_mode = Some(dirty_mode);
                    conn.active_path = Some(path);
                }
            }
            return (!ok).then_some(dirty_fname);
        }
        RollbackAction::RemoveNewFile => {
            let keys = close_active_on_path(connectors);
            let rm_ok = !crate::rt_pal::rt_fs_exists(&path)
                || crate::rt_pal::rt_fs_remove_file(&path).is_ok();
            if !crate::wasm_host_abi::is_memory_vfs_mode_active() {
                let _ignored = OsWalStorage::for_data_path(&path).clear();
            }
            (keys, false, rm_ok)
        }
        RollbackAction::ReplayRelativeDelta(journal) => {
            let keys = close_active_on_path(connectors);
            let rel_ok = journal
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .rollback_on_path(&path)
                .is_ok();
            (keys, crate::rt_pal::rt_fs_is_file(&path), rel_ok)
        }
        RollbackAction::TruncateToLen(len) => {
            let keys = close_active_on_path(connectors);
            let tr_ok = crate::rt_pal::rt_fs_set_len(&path, len).is_ok();
            (keys, true, tr_ok)
        }
        RollbackAction::RestoreBytes(bytes) => {
            let keys = close_active_on_path(connectors);
            let wr_ok = crate::rt_pal::rt_fs_write(&path, &bytes).is_ok();
            (keys, true, wr_ok)
        }
    };
    reopen_connectors_after_non_wal_rollback(
        connectors,
        &path,
        &open_keys,
        has_restored_file,
        &dirty_fname,
        dirty_mode,
    );
    (!io_ok).then_some(dirty_fname)
}

/// Re-attaches live `OsWalStorage` or `InMemoryWalStorage` when a closed `Indexed` connector is reopened by `ROLLBACK`.
///
/// # Arguments
///
/// * `engine` - Reopened [`ConnectorEngine`].
/// * `path` - Physical `COBLISAM` path.
/// * `mem_wal` - Optional in-memory WAL storage when freestanding `MemoryVfs` is active.
pub(super) fn isam_reattach_after_rollback(
    engine: &mut ConnectorEngine,
    path: &Path,
    mem_wal: Option<InMemoryWalStorage>,
) {
    if let ConnectorEngine::Indexed(isam) = engine {
        let port: Box<dyn WalStoragePort> = if let Some(mw) = mem_wal {
            Box::new(mw)
        } else {
            Box::new(OsWalStorage::for_data_path(path))
        };
        let _ignored = isam
            .file
            .attach_wal_with_mode(port, WalAttachMode::ResumeLiveTransaction);
    }
}

/// Reopens active or dirty-closed non-WAL connectors following `ROLLBACK` restoration.
///
/// # Arguments
///
/// * `connectors` - Thread connector registry.
/// * `path` - Restored file path.
/// * `open_keys` - Connectors that were actively open on `path` prior to rollback.
/// * `has_restored_file` - Whether `path` still exists after rollback.
/// * `dirty_fname` - Logical `file_name` of the connector that dirtied `path`.
/// * `dirty_mode` - [`OpenMode`] under which `path` was dirtied.
pub(super) fn reopen_connectors_after_non_wal_rollback(
    connectors: &mut BTreeMap<ConnectorRegistryKey, ManagedConnector>,
    path: &Path,
    open_keys: &[(ConnectorRegistryKey, OpenMode)],
    has_restored_file: bool,
    dirty_fname: &str,
    dirty_mode: OpenMode,
) {
    if open_keys.is_empty() {
        if has_restored_file
            && let Some((_, conn)) = connectors
                .iter_mut()
                .find(|(_, c)| c.pipe.is_none() && c.spec.file_name == dirty_fname)
        {
            reopen_engine_after_rollback(&mut conn.engine, path, dirty_mode);
            let reopened_m = if dirty_mode == OpenMode::Output {
                OpenMode::Extend
            } else {
                dirty_mode
            };
            conn.active_mode = Some(reopened_m);
            conn.active_path = Some(path.to_path_buf());
        }
    } else {
        for (k, m) in open_keys {
            let _ignored = connectors
                .get_mut(k)
                .map(|conn| reopen_engine_after_rollback(&mut conn.engine, path, *m));
        }
    }
}

/// Restores dirty transactional files via `COBLWAL1` (`O(dirty_pages)`), `RelativeSlotJournal` (`O(dirty_slots)`), `set_len`, or snapshot.
pub(super) fn rollback_all_active_connectors() -> i32 {
    rollback_enrolled_ws_snapshots();
    let mut first_err_file: Option<String> = None;
    let mut rolled_ok_files: Vec<String> = Vec::new();
    with_fileio_state_mut(|st| {
        for conn in st.connectors.values() {
            if is_apply_commit_file_allowed(&conn.spec.file_name) {
                conn.tx_marked_dirty.set(false);
            }
        }
        let dirty_paths: Vec<DirtyRollbackEntry> = st
            .tx_checkpoints
            .iter_mut()
            .filter(|(_, cp)| {
                cp.dirty
                    && cp
                        .dirty_file_name
                        .as_deref()
                        .is_none_or(is_apply_commit_file_allowed)
            })
            .map(|(p, cp)| {
                cp.dirty = false;
                let df = cp.dirty_file_name.take().unwrap_or_default();
                let action = match &cp.baseline {
                    TxBaselineKind::AbsentBeforeOpen => RollbackAction::RemoveNewFile,
                    TxBaselineKind::IsamWal { mem_wal, .. } => {
                        RollbackAction::ReplayIsamWal(mem_wal.clone())
                    }
                    TxBaselineKind::RelativeSlotDelta(j) => {
                        RollbackAction::ReplayRelativeDelta(Arc::clone(j))
                    }
                    TxBaselineKind::TruncateToByteLen(len) => RollbackAction::TruncateToLen(*len),
                    TxBaselineKind::FullSnapshot(bytes) => {
                        RollbackAction::RestoreBytes(bytes.clone())
                    }
                };
                (p.clone(), action, df, cp.dirty_mode)
            })
            .collect();

        for entry in dirty_paths {
            let fname_copy = entry.2.clone();
            if let Some(bad_f) = apply_single_dirty_rollback(&mut st.connectors, entry) {
                if first_err_file.is_none() {
                    first_err_file = Some(bad_f);
                }
            } else {
                rolled_ok_files.push(fname_copy);
            }
        }

        let locks = st.locks.clone();
        for conn in st.connectors.values_mut() {
            if !is_apply_commit_file_allowed(&conn.spec.file_name) {
                continue;
            }
            if let Some(p) = &conn.active_path {
                locks.release_all_record_locks(p, conn.lock_id);
                if conn.active_mode != Some(OpenMode::Input)
                    && conn.pipe.is_none()
                    && let Some(cp) = st.tx_checkpoints.get(p)
                {
                    bind_active_engine_tx_journal(&mut conn.engine, &cp.baseline, p);
                }
            }
            match &mut conn.engine {
                ConnectorEngine::Relative(rel) => {
                    let _ignored = rel.unlock_records();
                }
                ConnectorEngine::Indexed(isam) => {
                    isam.file.unlock_records();
                }
                ConnectorEngine::Sequential(_) | ConnectorEngine::LineSequential(_) => {}
            }
        }
    });
    for fname in rolled_ok_files {
        propagate_tx_file_status(&fname, *b"00");
    }
    first_err_file.map_or(0, |bad_fname| {
        propagate_tx_file_status(&bad_fname, *b"30");
        30
    })
}

/// Flushes buffered writes to the OS file descriptor for `engine`, returning `true` on clean flush.
///
/// # Arguments
///
/// * `engine` - Open connector engine.
pub(super) fn flush_connector_buffers(engine: &mut ConnectorEngine) -> bool {
    match engine {
        ConnectorEngine::Sequential(seq) => seq.sync_flush().is_success(),
        ConnectorEngine::LineSequential(ls) => ls.sync_flush().is_success(),
        ConnectorEngine::Relative(rel) => rel.sync_flush().is_success(),
        ConnectorEngine::Indexed(isam) => isam.file.sync_flush().is_ok(),
    }
}

/// Reopens `engine` on `path` in non-truncating mode matching `mode` after `ROLLBACK` restores disk bytes.
///
/// # Arguments
///
/// * `engine` - Engine closed prior to restoring `path`.
/// * `path` - Restored physical path.
/// * `mode` - Logical [`OpenMode`] active before `ROLLBACK`.
pub(super) fn reopen_engine_after_rollback(
    engine: &mut ConnectorEngine,
    path: &Path,
    mode: OpenMode,
) {
    match engine {
        ConnectorEngine::Indexed(isam) => {
            let isam_mode = match mode {
                OpenMode::Input => IsamOpenMode::Input,
                OpenMode::Output => IsamOpenMode::Output,
                OpenMode::Io => IsamOpenMode::Io,
                OpenMode::Extend => IsamOpenMode::Extend,
            };
            let _ignored = isam.file.reopen_after_rollback(isam_mode);
            isam.active_kor = 0;
        }
        ConnectorEngine::Sequential(seq) => {
            let reopen_m = if mode == OpenMode::Output {
                OpenMode::Extend
            } else {
                mode
            };
            let _ignored = seq.open(path, reopen_m);
        }
        ConnectorEngine::LineSequential(ls) => {
            let reopen_m = if mode == OpenMode::Output {
                OpenMode::Extend
            } else {
                mode
            };
            let _ignored = ls.open(path, reopen_m);
        }
        ConnectorEngine::Relative(rel) => {
            let reopen_m = if mode == OpenMode::Output {
                OpenMode::Io
            } else {
                mode
            };
            let _ignored = rel.open(path, reopen_m);
        }
    }
}

/// Executes COBOL `COMMIT`, flushing transactional snapshots and releasing all held record locks.
#[expect(
    unsafe_code,
    reason = "Exported clean-room `COMMIT` (`CBL_OC_COMMIT`) C-ABI runtime entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn CBL_OC_COMMIT() -> i32 {
    commit_all_active_connectors()
}

/// Executes COBOL `ROLLBACK`, restoring uncommitted transactional writes and releasing all held record locks.
#[expect(
    unsafe_code,
    reason = "Exported clean-room `ROLLBACK` (`CBL_OC_ROLLBACK`) C-ABI runtime entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn CBL_OC_ROLLBACK() -> i32 {
    rollback_all_active_connectors()
}

/// Activates strict ISO/IEC 1989:2023 `APPLY COMMIT` transactional scoping for the active run unit.
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_tx_begin_apply_scope` C-ABI runtime entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_tx_begin_apply_scope() {
    TX_APPLY_SCOPE.with_borrow_mut(|sc| {
        sc.active = true;
    });
}

/// Enrolls a file connector (and optional 2-byte `FILE STATUS` buffer) into the active `APPLY COMMIT` scope.
///
/// # Arguments
///
/// * `name_ptr` - Logical `FD` connector name bytes.
/// * `name_len` - Byte length of `name_ptr`.
/// * `status_ptr` - Optional 2-byte Working-Storage `FILE STATUS` pointer (or null).
///
/// # Safety
///
/// Non-empty `(name_ptr, name_len)` must reference readable bytes; non-null `status_ptr` must reference 2 writable bytes.
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_tx_enroll_file` C-ABI runtime entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_tx_enroll_file(
    name_ptr: *const u8,
    name_len: usize,
    status_ptr: *mut u8,
) {
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(bytes) =
        (unsafe { read_raw_slice(name_ptr, name_len, "coblang_rt_tx_enroll_file", "name_ptr") })
    else {
        return;
    };
    let upper = String::from_utf8_lossy(bytes).trim().to_ascii_uppercase();
    if upper.is_empty() {
        return;
    }
    TX_APPLY_SCOPE.with_borrow_mut(|sc| {
        sc.active = true;
        let _ignored = sc.enrolled_files.insert(upper.clone());
        if !status_ptr.is_null() {
            let _ignored = sc.status_ptrs.insert(upper, status_ptr.expose_provenance());
        }
    });
}

/// Enrolls a level-`01`/`77` Working-Storage data item into `APPLY COMMIT` transactional snapshotting.
///
/// # Arguments
///
/// * `data_ptr` - Live Working-Storage byte pointer.
/// * `byte_len` - Storage byte length of the Working-Storage item.
///
/// # Safety
///
/// When `byte_len > 0` and `data_ptr` is non-null, `(data_ptr, byte_len)` must remain readable and writable for the run unit.
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_tx_enroll_ws` C-ABI runtime entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_tx_enroll_ws(data_ptr: *mut u8, byte_len: usize) {
    if data_ptr.is_null() || byte_len == 0 {
        return;
    }
    let addr = data_ptr.expose_provenance();
    // SAFETY: Caller guarantees `(data_ptr, byte_len)` spans a live Working-Storage item.
    let initial = unsafe { core::slice::from_raw_parts(data_ptr.cast_const(), byte_len) }.to_vec();
    TX_APPLY_SCOPE.with_borrow_mut(|sc| {
        sc.active = true;
        if let Some(existing) = sc.enrolled_ws.iter_mut().find(|e| e.ptr == addr) {
            existing.len = byte_len;
            existing.committed = initial;
        } else {
            sc.enrolled_ws.push(EnrolledWsSnapshot {
                ptr: addr,
                len: byte_len,
                committed: initial,
            });
        }
    });
}

/// Returns the actual record byte length staged by the most recent `READ` (`-1` if none).
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI staging getter."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_file_last_rec_len() -> i64 {
    with_fileio_state(|st| st.last_rec_len)
}

/// Returns the 1-based `RELATIVE KEY` staged by the most recent `RELATIVE` `READ`/`WRITE` (`-1` if none).
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI staging getter."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_file_last_rel_key() -> i64 {
    with_fileio_state(|st| st.last_rel_key)
}

/// Returns the 1-based `LINAGE-COUNTER` staged by the most recent `OPEN`/`WRITE` (`-1` if none).
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI staging getter."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_file_last_linage_counter() -> i64 {
    with_fileio_state(|st| st.last_linage_counter)
}

/// Marks declarative `(owner_unit, proc_start)` active; returns `1` if entered or `0` if already active.
///
/// # Arguments
///
/// * `owner_unit` - Defining unit ID of the declarative section.
/// * `proc_start` - Entry `ProcedureId` of the declarative section.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI declarative guard."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_decl_enter(owner_unit: u32, proc_start: u32) -> i32 {
    with_fileio_state_mut(|st| i32::from(st.active_declaratives.insert((owner_unit, proc_start))))
}

/// Releases the active re-entrancy guard for declarative `(owner_unit, proc_start)`.
///
/// # Arguments
///
/// * `owner_unit` - Defining unit ID of the declarative section.
/// * `proc_start` - Entry `ProcedureId` of the declarative section.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI declarative guard."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_decl_leave(owner_unit: u32, proc_start: u32) -> i32 {
    with_fileio_state_mut(|st| {
        let _ignored = st.active_declaratives.remove(&(owner_unit, proc_start));
        0
    })
}

/// Configures whether [`coblang_rt_file_fatal_abort`] returns `1` instead of exiting the process (for unit tests).
///
/// # Arguments
///
/// * `suppress` - `true` to return `1` in-process during unit tests; `false` for normal process exit.
pub fn set_suppress_fatal_exit_for_tests(suppress: bool) {
    with_fileio_state_mut(|st| st.suppress_exit_for_tests = suppress);
}

/// Prints a clean fatal unhandled file I/O diagnostic to `stderr` and terminates the run unit (`1`).
///
/// # Arguments
///
/// * `spec_ptr` - Connector wire spec pointer (used as fallback label if `last_fatal` is empty).
/// * `spec_len` - Byte length of `spec_ptr`.
///
/// # Safety
///
/// When `spec_len > 0` and `!spec_ptr.is_null()`, `spec_ptr` must point to `spec_len` readable bytes.
#[expect(unsafe_code, reason = "Audited C-ABI fatal file I/O reporter.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_fatal_abort(spec_ptr: *const u8, spec_len: usize) -> i32 {
    let fallback_name = {
        // SAFETY: Caller guarantees `spec_ptr` is valid for `spec_len` bytes when non-null.
        unsafe {
            read_raw_slice(
                spec_ptr,
                spec_len,
                "coblang_rt_file_fatal_abort",
                "spec_ptr",
            )
        }
    }
    .ok()
    .and_then(|b| decode_file_connector_spec(b).ok())
    .map_or_else(|| String::from("FILE"), |s| s.file_name);

    let (fatal, suppress) = with_fileio_state_mut(|st| {
        let f = st.last_fatal.take().unwrap_or_else(|| FatalFileError {
            file_name: fallback_name,
            code: FileStatusKind::PermanentError30.code(),
            assign_label: String::from("''"),
            verb_name: String::new(),
            extra_line: None,
            has_source_location: false,
        });
        (f, st.suppress_exit_for_tests)
    });
    let _ignored = HostStdoutWriter.flush();
    if let Some(extra) = &fatal.extra_line {
        let _ignored = writeln!(HostStderrWriter, "{extra}");
    }
    let site_opt = if fatal.has_source_location {
        current_armed_io_site()
    } else {
        None
    };
    let loc_prefix = site_opt
        .as_deref()
        .map_or_else(String::new, |s| format!("{s}: "));
    let verb_suffix = if site_opt.is_some() && !fatal.verb_name.is_empty() {
        format!(" on {}", fatal.verb_name)
    } else {
        String::new()
    };
    let desc = fatal_file_status_description(fatal.code);
    let _ignored = writeln!(
        HostStderrWriter,
        "libcob: {loc_prefix}error: {desc} (status = {}{}) for file {} ({}){verb_suffix}",
        char::from(fatal.code.as_bytes().first().copied().unwrap_or(b'3')),
        char::from(fatal.code.as_bytes().get(1).copied().unwrap_or(b'0')),
        fatal.file_name,
        fatal.assign_label,
    );
    let _ignored = implicit_close_open_files_with_warning(site_opt.as_deref().unwrap_or(""));
    let _ignored = HostStderrWriter.flush();
    crate::coblang_rt_prepare_stop_run(1);
    if !suppress {
        crate::exit_process_flushing_coverage(1);
    }
    1
}

/// Formats the active `"<file>:<line>"` from `m13_abi` or `rt.exceptions().exception_location()` when armed.
pub(super) fn current_armed_io_site() -> Option<String> {
    if let Some(armed) = crate::m13_abi::current_armed_source_and_line() {
        return Some(armed);
    }
    let (m12_src, _) = crate::m12_abi::current_module_source_and_id();
    let src_trim = m12_src.trim();
    let last_loc = with_global_runtime(|rt| rt.exceptions().exception_location().to_owned());
    let line_part = last_loc.rsplit(';').next().unwrap_or("");
    if !last_loc.is_empty()
        && let Ok(line_no) = line_part.trim().parse::<u32>()
        && line_no > 0
        && !src_trim.is_empty()
    {
        return Some(format!("{src_trim}:{line_no}"));
    }
    None
}

/// Maps a 2-byte [`FileStatusCode`] to its standard `GnuCOBOL` runtime error description.
///
/// # Arguments
///
/// * `code` - 2-byte [`FileStatusCode`].
pub(super) const fn fatal_file_status_description(code: FileStatusCode) -> &'static str {
    match code.as_bytes() {
        b"10" => "end of file",
        b"14" => "relative key out of bounds",
        b"21" => "key out of sequence",
        b"22" => "attempt to write duplicate key",
        b"23" => "record key does not exist",
        b"24" => "key boundary violation",
        b"30" => "permanent file error",
        b"31" => "inconsistent file name",
        b"34" => "boundary violation",
        b"35" => "file does not exist",
        b"37" => "permission denied",
        b"38" => "file is closed with lock",
        b"41" => "file already open",
        b"42" => "file not open",
        b"43" => "read must be executed first",
        b"44" => "record overflow",
        b"46" => "failed to read",
        b"47" => "read/start not allowed",
        b"48" => "write not allowed",
        b"49" => "delete/rewrite not allowed",
        b"61" => "file sharing conflict",
        b"91" => "runtime subsystem unavailable",
        _ => "unknown file error",
    }
}

/// Updates dynamic `LINAGE` parameters on a sequential connector prior to `WRITE` (`SQ208M`).
///
/// # Arguments
///
/// * `spec_ptr` - Serialized `FileConnectorWireSpec` pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `lin_body` - `LINAGE` body line count (`> 0`).
/// * `lin_footing` - `LINAGE` footing line (`<= 0` when omitted).
/// * `lin_top` - `LINAGE` top margin (`>= 0`).
/// * `lin_bottom` - `LINAGE` bottom margin (`>= 0`).
///
/// # Safety
///
/// When `spec_len > 0` and `!spec_ptr.is_null()`, `spec_ptr` must point to `spec_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited C-ABI entrypoint updating dynamic `LINAGE` parameters."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_set_linage(
    spec_ptr: *const u8,
    spec_len: usize,
    lin_body: i64,
    lin_footing: i64,
    lin_top: i64,
    lin_bottom: i64,
) -> i32 {
    if lin_body <= 0 {
        return 0;
    }
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_set_linage", "spec_ptr") })
    else {
        return 0;
    };
    with_fileio_state_mut(|st| {
        let Ok((_key, conn)) =
            ensure_connector_registered(&mut st.connectors, &mut st.next_id, &st.locks, spec_bytes)
        else {
            return 0;
        };
        if let ConnectorEngine::Sequential(seq) = &mut conn.engine {
            let body = usize::try_from(lin_body).unwrap_or(1);
            let foot = (lin_footing > 0).then(|| usize::try_from(lin_footing).unwrap_or(1));
            let top = usize::try_from(lin_top.max(0)).unwrap_or(0);
            let bot = usize::try_from(lin_bottom.max(0)).unwrap_or(0);
            if let Ok(params) = LinageParams::try_new(body, foot, top, bot) {
                seq.set_next_linage_params(params);
            }
        }
        0
    })
}

/// Executes COBOL `OPEN` on a file connector and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized `FileConnectorWireSpec` pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `dyn_path_ptr` - Dynamic `ASSIGN TO` variable bytes (ignored unless `WireAssignKind::DynamicBuffer`).
/// * `dyn_path_len` - Byte length of `dyn_path_ptr`.
/// * `mode_code` - `OpenMode` (`0=Input`, `1=Output`, `2=Io`, `3=Extend`).
/// * `opt_code` - `HirOpenOption` (`0=Standard`, `1=NoRewind`, `2=Reversed`, `3=WithLock`, `4=ShareAll`, `5=ShareNo`, `6=ShareRead`).
/// * `lin_body` - `LINAGE` body lines (`<= 0` when no `LINAGE`).
/// * `lin_footing` - `LINAGE` footing (`<= 0` when omitted).
/// * `lin_top` - `LINAGE` top margin (`>= 0`).
/// * `lin_bottom` - `LINAGE` bottom margin (`>= 0`).
/// * `status_ptr` - Optional 2-byte `FILE STATUS` buffer pointer (or null).
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
///
/// # Safety
///
/// Slice pointers must be valid for their given lengths; non-null `status_ptr` must point to 2 writable bytes.
#[expect(unsafe_code, reason = "Audited C-ABI entrypoint for COBOL `OPEN`.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_open(
    spec_ptr: *const u8,
    spec_len: usize,
    dyn_path_ptr: *const u8,
    dyn_path_len: usize,
    mode_code: i32,
    opt_code: i32,
    lin_body: i64,
    lin_footing: i64,
    lin_top: i64,
    lin_bottom: i64,
    status_ptr: *mut u8,
    decl_mask: i32,
) -> i32 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_open", "spec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };
    let dyn_opt = if dyn_path_ptr.is_null() {
        None
    } else if dyn_path_len == 0 {
        Some(&[][..])
    } else {
        // SAFETY: Validated non-null `dyn_path_ptr` with `dyn_path_len > 0`.
        Some(unsafe { core::slice::from_raw_parts(dyn_path_ptr, dyn_path_len) })
    };

    let mode = decode_open_mode(mode_code);
    let base_opt = opt_code & 0xFF;
    let retry = coblang_hir::HirFileRetrySpec::decode_abi_bits(opt_code);
    with_fileio_state_mut(|st| {
        st.clear_staging();
        let locks = st.locks.clone();
        let mut out_lc: Option<i64> = None;
        let (key, raw_mf_status, status_code) = {
            let Ok((key, conn)) = ensure_connector_registered(
                &mut st.connectors,
                &mut st.next_id,
                &locks,
                spec_bytes,
            ) else {
                return POST_IO_FATAL_ABORT;
            };
            remember_connector_status_ptr(&conn.spec.file_name, status_ptr);
            if let Some(callfh) = active_callfh_handler() {
                let fh_reg = ensure_connector_fh_reg(&mut st.fh_regs, &key, conn, 0);
                // SAFETY: `fh_reg.fcd_buf` is a pinned 216-byte `FCD3` block and `dyn_opt` spans valid caller bytes.
                let code =
                    unsafe { dispatch_callfh_open(callfh, conn, fh_reg, dyn_opt, mode, base_opt) };
                conn.tx_marked_dirty.set(false);
                conn.last_code = code;
                maybe_trace_open(conn, mode, code);
                (key, None, code)
            } else {
                if let Some(fh_reg) = st.fh_regs.get(&key) {
                    // SAFETY: `fh_reg` holds valid `FCD3` and `KDB` buffers; any modified `FCD-FILENAME-ADDRESS` was set by COBOL `SET ... TO ADDRESS OF ...`.
                    unsafe { sync_fh_reg_before_open(conn, fh_reg) };
                }
                let code = run_with_lock_retry(retry, || {
                    execute_open_on_connector(
                        conn,
                        ConnectorOpenRequest {
                            dyn_opt,
                            mode,
                            opt_code: base_opt,
                            lin_vals: (lin_body, lin_footing, lin_top, lin_bottom),
                        },
                        &locks,
                        &mut st.tx_checkpoints,
                        &mut out_lc,
                    )
                });
                conn.tx_marked_dirty.set(false);
                conn.last_code = code;
                maybe_trace_open(conn, mode, code);
                let raw_mf = if conn.ext.dialect == FileDialectProfile::MicroFocus
                    && !is_status_success(code)
                    && conn.pipe.is_none()
                {
                    mf_open_extended_status(Path::new(&conn.last_assign_label))
                } else {
                    None
                };
                (key, raw_mf, code)
            }
        };
        if let Some(lc) = out_lc {
            st.last_linage_counter = lc;
        }
        if let Some(raw_bytes) = raw_mf_status {
            if !status_ptr.is_null() {
                // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
                let slot: &mut [u8; 2] = unsafe { &mut *status_ptr.cast::<[u8; 2]>() };
                *slot = raw_bytes;
            }
        } else {
            // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
            unsafe { store_status_if_present(status_ptr, status_code) };
        }
        if base_opt == 7 && !is_status_success(status_code) {
            let fname = st
                .connectors
                .get(&key)
                .map_or("", |c| c.spec.file_name.as_str());
            crate::m13_abi::note_io_exception(*status_code.as_bytes(), fname);
            return select_matching_declarative_rc(decl_mask, Some(mode))
                .unwrap_or(POST_IO_FIRE_AT_END);
        }
        finalize_post_io(
            st,
            &key,
            status_code,
            Some(mode),
            PostIoDispatchSpec::plain(status_ptr, decl_mask),
        )
    })
}
