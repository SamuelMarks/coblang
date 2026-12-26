//! Cohesive `assign_resolver` submodule for `fileio_abi`.

use super::extfh_bridge::{
    decode_read_lock, emit_io_trace, is_connector_trace_enabled, maybe_trace_delete,
    maybe_trace_read, maybe_trace_rewrite, maybe_trace_start, maybe_trace_write,
};

use super::fh_registers_abi::{
    decode_close_disp, execute_advancing_on_lock_read, execute_delete_on_connector,
    execute_delete_physical, execute_rewrite_on_connector, execute_start_on_connector,
    execute_write_on_connector, finalize_post_io, is_status_success, release_rewrite_record_lock,
    run_with_lock_retry, store_status_if_present,
};

use super::indexed_ops_abi::{close_managed_connector, execute_read_on_connector};

use super::open_close_abi::{
    build_connector_engine, build_indexed_adapter_with_key_col, build_initial_fh_reg_state,
    dispatch_callfh_close, dispatch_callfh_delete, dispatch_callfh_delete_file,
    dispatch_callfh_read, dispatch_callfh_rewrite, dispatch_callfh_start, dispatch_callfh_unlock,
    dispatch_callfh_write, ensure_connector_fh_reg,
};

use super::state_and_connectors::{
    active_callfh_handler, mark_tx_connector_dirty, remember_connector_status_ptr,
    with_fileio_state_mut,
};

use super::{
    CachedConnectorEnv, CallfhStartParams, ConnectorEngine, ConnectorReadOutputs,
    ConnectorReadParams, ConnectorRegistryKey, ConnectorWriteOutputs, ConnectorWriteParams,
    INLINE_FLAG_HAS_ON, ManagedConnector, NEXT_PROCESS_CONNECTOR_ID, PostIoDispatchSpec,
    active_path_or_empty,
};

use crate::field_abi::read_raw_slice;

use coblang_common::{CoblangError, FileConnectorId, FileStatusCode, FileStatusKind, Result};

use coblang_fileio::{FileLockRegistry, IoTraceEvent, IoTraceKeyInfo, ReadLockPolicy};

use coblang_hir::{HirFileLockMode, HirFileOrganization};

use coblang_rt_core::fileio_wire::{
    POST_IO_FATAL_ABORT, decode_file_connector_spec_with_key_col, decode_wire_lock_batch_hint,
};

use std::cell::Cell;

use std::collections::BTreeMap;

use std::rc::Rc;

use std::sync::atomic::Ordering as AtomicOrdering;

/// Executes COBOL `CLOSE` on a file connector and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized `FileConnectorWireSpec` pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `disp_code` - `HirCloseDisposition` (`0=Standard`, `1=WithLock`, `2=WithNoRewind`, `3=ReelUnit`, `4=ReelUnitForRemoval`).
/// * `status_ptr` - Optional 2-byte `FILE STATUS` buffer pointer (or null).
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
///
/// # Safety
///
/// `spec_ptr` must point to `spec_len` readable bytes; non-null `status_ptr` must point to 2 writable bytes.
#[expect(unsafe_code, reason = "Audited C-ABI entrypoint for COBOL `CLOSE`.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_close(
    spec_ptr: *const u8,
    spec_len: usize,
    disp_code: i32,
    status_ptr: *mut u8,
    decl_mask: i32,
) -> i32 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_close", "spec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };
    let disp = decode_close_disp(disp_code);

    with_fileio_state_mut(|st| {
        st.clear_staging();
        let locks = st.locks.clone();
        let (key, prior_mode, status_code) = {
            let Ok((key, conn)) = ensure_connector_registered(
                &mut st.connectors,
                &mut st.next_id,
                &locks,
                spec_bytes,
            ) else {
                return POST_IO_FATAL_ABORT;
            };
            remember_connector_status_ptr(&conn.spec.file_name, status_ptr);
            let pm = conn.active_mode;
            let trace_on = is_connector_trace_enabled(conn);
            let code = if let Some(callfh) = active_callfh_handler() {
                let fh_reg = ensure_connector_fh_reg(&mut st.fh_regs, &key, conn, 0);
                // SAFETY: `fh_reg.fcd_buf` is a pinned 216-byte `FCD3` block.
                unsafe { dispatch_callfh_close(callfh, conn, fh_reg, disp, disp_code) }
            } else {
                close_managed_connector(conn, disp, &locks)
            };
            conn.last_code = code;
            if trace_on && (pm.is_some() || active_callfh_handler().is_none()) {
                emit_io_trace(&IoTraceEvent {
                    op_label: "CLOSE",
                    file_name: &conn.spec.file_name,
                    open_target: None,
                    status: code,
                    record: None,
                    key_info: IoTraceKeyInfo::None,
                });
            }
            (key, pm, code)
        };
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        finalize_post_io(
            st,
            &key,
            status_code,
            prior_mode,
            PostIoDispatchSpec::plain(status_ptr, decl_mask),
        )
    })
}

/// Executes COBOL `READ` (sequential `NEXT`/`PREVIOUS` or random by key) and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized `FileConnectorWireSpec` pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - Mutable `FD` record area pointer.
/// * `rec_max_len` - Byte size of `rec_ptr`.
/// * `read_kind` - `0 = SequentialNext`, `1 = SequentialPrevious`, `2 = Random`.
/// * `key_idx` - Key index (`0 = primary/relative`, `1.. = alternate`).
/// * `key_ptr` - Optional explicit key bytes pointer (or null to extract key from `rec_ptr`).
/// * `key_len` - Byte length of `key_ptr`.
/// * `rel_key_in` - Current 1-based `RELATIVE KEY` value (used for random relative `READ`).
/// * `lock_code` - `HirReadLockPolicy` (`0=Default`, `1=WithLock`, `2=WithKeptLock`, `3=WithNoLock`, `4=IgnoreLock`).
/// * `inline_flags` - Bitmask of [`INLINE_FLAG_HAS_ON`] and `INLINE_FLAG_HAS_NOT_ON`.
/// * `status_ptr` - Optional 2-byte `FILE STATUS` buffer pointer (or null).
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
///
/// # Safety
///
/// Non-null pointers must be valid for their corresponding byte lengths.
#[expect(unsafe_code, reason = "Audited C-ABI entrypoint for COBOL `READ`.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_read(
    spec_ptr: *const u8,
    spec_len: usize,
    rec_ptr: *mut u8,
    rec_max_len: usize,
    read_kind: i32,
    key_idx: i32,
    key_ptr: *const u8,
    key_len: usize,
    rel_key_in: i64,
    lock_code: i32,
    inline_flags: i32,
    status_ptr: *mut u8,
    decl_mask: i32,
) -> i32 {
    if rec_max_len > 0 && rec_ptr.is_null() {
        return POST_IO_FATAL_ABORT;
    }
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_read", "spec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };
    let explicit_key = if !key_ptr.is_null() && key_len > 0 {
        // SAFETY: Validated non-null `key_ptr` with `key_len > 0`.
        Some(unsafe { core::slice::from_raw_parts(key_ptr, key_len) }.to_vec())
    } else {
        None
    };
    let rec_buf = if rec_max_len > 0 {
        // SAFETY: Validated non-null `rec_ptr` for `rec_max_len` writable bytes above.
        unsafe { core::slice::from_raw_parts_mut(rec_ptr, rec_max_len) }
    } else {
        &mut []
    };

    let raw_lock = lock_code & 0xFF;
    let retry = coblang_hir::HirFileRetrySpec::decode_abi_bits(lock_code);
    with_fileio_state_mut(|st| {
        st.clear_staging();
        let locks = st.locks.clone();
        let mut staged_len = -1_i64;
        let mut staged_rel = -1_i64;
        let (key, cur_mode, status_code) = {
            let Ok((key, conn)) = ensure_connector_registered(
                &mut st.connectors,
                &mut st.next_id,
                &locks,
                spec_bytes,
            ) else {
                return POST_IO_FATAL_ABORT;
            };
            remember_connector_status_ptr(&conn.spec.file_name, status_ptr);
            let resolved_kidx = u16::try_from(key_idx.max(0)).unwrap_or(0);
            let code = if let Some(callfh) = active_callfh_handler() {
                let fh_reg = ensure_connector_fh_reg(
                    &mut st.fh_regs,
                    &key,
                    conn,
                    rec_buf.as_mut_ptr() as usize as u64,
                );
                // SAFETY: `fh_reg.fcd_buf` is a pinned `FCD3` block and `rec_buf` is valid for `rec_max_len` bytes.
                unsafe {
                    dispatch_callfh_read(
                        callfh,
                        conn,
                        fh_reg,
                        rec_buf,
                        ConnectorReadParams {
                            read_kind,
                            key_idx: resolved_kidx,
                            explicit_key: explicit_key.as_deref(),
                            rel_key_in,
                        },
                        &mut ConnectorReadOutputs {
                            rec_len: &mut staged_len,
                            rel_key: &mut staged_rel,
                        },
                    )
                }
            } else {
                dispatch_native_connector_read(
                    conn,
                    &locks,
                    rec_buf,
                    (read_kind, resolved_kidx, raw_lock, retry),
                    (explicit_key.as_deref(), rel_key_in),
                    (&mut staged_len, &mut staged_rel),
                )
            };
            conn.last_code = code;
            maybe_trace_read(
                conn,
                read_kind,
                resolved_kidx,
                explicit_key.as_deref(),
                rec_buf,
                (staged_len, rel_key_in, staged_rel),
                code,
            );
            (key, conn.active_mode, code)
        };
        st.last_rec_len = staged_len;
        st.last_rel_key = staged_rel;
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        let verb_flavor = if read_kind == 2 { 2 } else { 1 };
        finalize_post_io(
            st,
            &key,
            status_code,
            cur_mode,
            PostIoDispatchSpec::with_handlers(verb_flavor, inline_flags, status_ptr, decl_mask),
        )
    })
}

/// Dispatches a non-EXTFH `READ` (including `ADVANCING ON LOCK` and `RETRY`) on `conn`.
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
/// * `locks` - Shared [`FileLockRegistry`].
/// * `rec_buf` - Destination record buffer.
/// * `mode_args` - Tuple `(read_kind, resolved_kidx, raw_lock, retry)`.
/// * `key_args` - Tuple `(explicit_key, rel_key_in)`.
/// * `staged_outs` - Mutable output pair `(staged_len, staged_rel)`.
pub(super) fn dispatch_native_connector_read(
    conn: &mut ManagedConnector,
    locks: &FileLockRegistry,
    rec_buf: &mut [u8],
    mode_args: (i32, u16, i32, coblang_hir::HirFileRetrySpec),
    key_args: (Option<&[u8]>, i64),
    staged_outs: (&mut i64, &mut i64),
) -> FileStatusCode {
    let (read_kind, resolved_kidx, raw_lock, retry) = mode_args;
    let (explicit_key, rel_key_in) = key_args;
    let (staged_len, staged_rel) = staged_outs;
    if raw_lock == 5 && read_kind != 2 {
        return execute_advancing_on_lock_read(
            conn, locks, rec_buf, read_kind, staged_len, staged_rel,
        );
    }
    let eff_lock = if raw_lock == 0
        && matches!(conn.engine, ConnectorEngine::Relative(_))
        && conn.spec.lock_mode != HirFileLockMode::Automatic
    {
        ReadLockPolicy::WithNoLock
    } else {
        decode_read_lock(raw_lock)
    };
    run_with_lock_retry(retry, || {
        execute_read_on_connector(
            conn,
            rec_buf,
            ConnectorReadParams {
                read_kind,
                key_idx: resolved_kidx,
                explicit_key,
                rel_key_in,
            },
            eff_lock,
            &mut ConnectorReadOutputs {
                rec_len: staged_len,
                rel_key: staged_rel,
            },
        )
    })
}

/// Executes COBOL `WRITE` and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized `FileConnectorWireSpec` pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - Source `FD` record buffer pointer.
/// * `rec_len` - Active record byte length to write.
/// * `adv_kind` - `0=Default`, `1=BeforeLines`, `2=AfterLines`, `3=BeforePage`, `4=AfterPage`.
/// * `adv_count` - Line count when `adv_kind` is `1` or `2`.
/// * `rel_key_in` - Current 1-based `RELATIVE KEY` value (for random/dynamic relative `WRITE`).
/// * `handler_kind` - `0=None`, `1=EndOfPage`, `2=InvalidKey`.
/// * `inline_flags` - Bitmask of [`INLINE_FLAG_HAS_ON`] and `INLINE_FLAG_HAS_NOT_ON`.
/// * `status_ptr` - Optional 2-byte `FILE STATUS` buffer pointer (or null).
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
///
/// # Safety
///
/// Non-null pointers must be valid for their corresponding byte lengths.
#[expect(unsafe_code, reason = "Audited C-ABI entrypoint for COBOL `WRITE`.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_write(
    spec_ptr: *const u8,
    spec_len: usize,
    rec_ptr: *const u8,
    rec_len: usize,
    adv_kind: i32,
    adv_count: i64,
    rel_key_in: i64,
    handler_kind: i32,
    inline_flags: i32,
    status_ptr: *mut u8,
    decl_mask: i32,
) -> i32 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_write", "spec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };
    // SAFETY: Validated slice bounds.
    let Ok(rec_slice) =
        (unsafe { read_raw_slice(rec_ptr, rec_len, "coblang_rt_file_write", "rec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };

    with_fileio_state_mut(|st| {
        st.clear_staging();
        let mut staged_rel = -1_i64;
        let mut staged_lc = -1_i64;
        let mut reached_eop = false;
        let (key, cur_mode, status_code) = {
            let Ok((key, conn)) = ensure_connector_registered(
                &mut st.connectors,
                &mut st.next_id,
                &st.locks,
                spec_bytes,
            ) else {
                return POST_IO_FATAL_ABORT;
            };
            let code = if let Some(callfh) = active_callfh_handler() {
                let fh_reg = ensure_connector_fh_reg(
                    &mut st.fh_regs,
                    &key,
                    conn,
                    rec_slice.as_ptr() as usize as u64,
                );
                // SAFETY: `fh_reg.fcd_buf` is a pinned `FCD3` block and `rec_slice` is valid for `rec_len` bytes.
                unsafe {
                    dispatch_callfh_write(
                        callfh,
                        conn,
                        fh_reg,
                        rec_slice,
                        ConnectorWriteParams {
                            adv_kind,
                            adv_count,
                            rel_key_in,
                        },
                        &mut staged_rel,
                    )
                }
            } else {
                execute_write_on_connector(
                    conn,
                    rec_slice,
                    ConnectorWriteParams {
                        adv_kind,
                        adv_count,
                        rel_key_in,
                    },
                    &mut ConnectorWriteOutputs {
                        rel_key: &mut staged_rel,
                        linage_counter: &mut staged_lc,
                        end_of_page: &mut reached_eop,
                    },
                )
            };
            conn.last_code = code;
            maybe_trace_write(conn, rec_slice, rel_key_in, staged_rel, code);
            if is_status_success(code) {
                mark_tx_connector_dirty(&mut st.tx_checkpoints, conn);
            }
            (key, conn.active_mode, code)
        };
        st.last_rel_key = staged_rel;
        st.last_linage_counter = staged_lc;
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        let verb_flavor = match handler_kind {
            1 => 3,
            2 => 2,
            _ => 0,
        };
        finalize_post_io(
            st,
            &key,
            status_code,
            cur_mode,
            PostIoDispatchSpec {
                reached_eop,
                ..PostIoDispatchSpec::with_handlers(
                    verb_flavor,
                    inline_flags,
                    status_ptr,
                    decl_mask,
                )
            },
        )
    })
}

/// Executes COBOL `REWRITE` and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized `FileConnectorWireSpec` pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - Replacement `FD` record buffer pointer.
/// * `rec_len` - Active record byte length.
/// * `rel_key_in` - Current 1-based `RELATIVE KEY` value (for random/dynamic relative `REWRITE`).
/// * `inline_flags` - Bitmask of [`INLINE_FLAG_HAS_ON`] and `INLINE_FLAG_HAS_NOT_ON`.
/// * `status_ptr` - Optional 2-byte `FILE STATUS` buffer pointer (or null).
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
///
/// # Safety
///
/// Non-null pointers must be valid for their corresponding byte lengths.
#[expect(unsafe_code, reason = "Audited C-ABI entrypoint for COBOL `REWRITE`.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_rewrite(
    spec_ptr: *const u8,
    spec_len: usize,
    rec_ptr: *const u8,
    rec_len: usize,
    rel_key_in: i64,
    inline_flags: i32,
    status_ptr: *mut u8,
    decl_mask: i32,
) -> i32 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_rewrite", "spec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };
    // SAFETY: Validated slice bounds.
    let Ok(rec_slice) =
        (unsafe { read_raw_slice(rec_ptr, rec_len, "coblang_rt_file_rewrite", "rec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };

    let base_inl = inline_flags & 0x3;
    let rw_with_no_lock = (inline_flags & 0x4) != 0;
    let retry = coblang_hir::HirFileRetrySpec::decode_abi_bits(inline_flags);
    with_fileio_state_mut(|st| {
        st.clear_staging();
        let locks = st.locks.clone();
        let (key, cur_mode, status_code) = {
            let Ok((key, conn)) = ensure_connector_registered(
                &mut st.connectors,
                &mut st.next_id,
                &locks,
                spec_bytes,
            ) else {
                return POST_IO_FATAL_ABORT;
            };
            remember_connector_status_ptr(&conn.spec.file_name, status_ptr);
            let code = if let Some(callfh) = active_callfh_handler() {
                let fh_reg = ensure_connector_fh_reg(
                    &mut st.fh_regs,
                    &key,
                    conn,
                    rec_slice.as_ptr() as usize as u64,
                );
                // SAFETY: `fh_reg.fcd_buf` is a pinned `FCD3` block and `rec_slice` is valid.
                unsafe { dispatch_callfh_rewrite(callfh, fh_reg, rec_slice, rel_key_in) }
            } else {
                let c = run_with_lock_retry(retry, || {
                    execute_rewrite_on_connector(conn, rec_slice, rel_key_in)
                });
                if rw_with_no_lock && is_status_success(c) {
                    release_rewrite_record_lock(conn, &locks, rec_slice, rel_key_in);
                }
                c
            };
            conn.last_code = code;
            maybe_trace_rewrite(conn, rec_slice, rel_key_in, code);
            if is_status_success(code) {
                mark_tx_connector_dirty(&mut st.tx_checkpoints, conn);
            }
            (key, conn.active_mode, code)
        };
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        finalize_post_io(
            st,
            &key,
            status_code,
            cur_mode,
            PostIoDispatchSpec::with_handlers(2, base_inl, status_ptr, decl_mask),
        )
    })
}

/// Executes COBOL `DELETE file [RECORD]` and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized `FileConnectorWireSpec` pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - Current `FD` record buffer pointer (carries primary key for random ISAM `DELETE`).
/// * `rec_max_len` - Byte length of `rec_ptr`.
/// * `rel_key_in` - Current 1-based `RELATIVE KEY` value.
/// * `inline_flags` - Bitmask of [`INLINE_FLAG_HAS_ON`] and `INLINE_FLAG_HAS_NOT_ON`.
/// * `status_ptr` - Optional 2-byte `FILE STATUS` buffer pointer (or null).
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
///
/// # Safety
///
/// Non-null pointers must be valid for their corresponding byte lengths.
#[expect(unsafe_code, reason = "Audited C-ABI entrypoint for COBOL `DELETE`.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_delete(
    spec_ptr: *const u8,
    spec_len: usize,
    rec_ptr: *const u8,
    rec_max_len: usize,
    rel_key_in: i64,
    inline_flags: i32,
    status_ptr: *mut u8,
    decl_mask: i32,
) -> i32 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_delete", "spec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };
    // SAFETY: Validated slice bounds.
    let rec_slice =
        (unsafe { read_raw_slice(rec_ptr, rec_max_len, "coblang_rt_file_delete", "rec_ptr") })
            .unwrap_or(&[]);

    with_fileio_state_mut(|st| {
        st.clear_staging();
        let (key, cur_mode, status_code) = {
            let Ok((key, conn)) = ensure_connector_registered(
                &mut st.connectors,
                &mut st.next_id,
                &st.locks,
                spec_bytes,
            ) else {
                return POST_IO_FATAL_ABORT;
            };
            let code = if let Some(callfh) = active_callfh_handler() {
                let fh_reg = ensure_connector_fh_reg(
                    &mut st.fh_regs,
                    &key,
                    conn,
                    rec_slice.as_ptr() as usize as u64,
                );
                // SAFETY: `fh_reg.fcd_buf` is a pinned `FCD3` block and `rec_slice` is valid.
                unsafe { dispatch_callfh_delete(callfh, fh_reg, rec_slice, rel_key_in) }
            } else {
                execute_delete_on_connector(conn, rec_slice, rel_key_in)
            };
            conn.last_code = code;
            maybe_trace_delete(conn, rec_slice, rel_key_in, code);
            if is_status_success(code) {
                mark_tx_connector_dirty(&mut st.tx_checkpoints, conn);
            }
            (key, conn.active_mode, code)
        };
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        finalize_post_io(
            st,
            &key,
            status_code,
            cur_mode,
            PostIoDispatchSpec::with_handlers(2, inline_flags, status_ptr, decl_mask),
        )
    })
}

/// Executes ISO 2023 / `GnuCOBOL` `DELETE FILE file` physical deletion and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized `FileConnectorWireSpec` pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `dyn_path_ptr` - Optional dynamic `ASSIGN TO` variable bytes.
/// * `dyn_path_len` - Byte length of `dyn_path_ptr`.
/// * `inline_flags` - Bitmask of [`INLINE_FLAG_HAS_ON`] and `INLINE_FLAG_HAS_NOT_ON`.
/// * `status_ptr` - Optional 2-byte `FILE STATUS` buffer pointer (or null).
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
///
/// # Safety
///
/// Non-null pointers must be valid for their corresponding byte lengths.
#[expect(
    unsafe_code,
    reason = "Audited C-ABI entrypoint for COBOL `DELETE FILE`."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_delete_physical(
    spec_ptr: *const u8,
    spec_len: usize,
    dyn_path_ptr: *const u8,
    dyn_path_len: usize,
    inline_flags: i32,
    status_ptr: *mut u8,
    decl_mask: i32,
) -> i32 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) = (unsafe {
        read_raw_slice(
            spec_ptr,
            spec_len,
            "coblang_rt_file_delete_physical",
            "spec_ptr",
        )
    }) else {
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

    with_fileio_state_mut(|st| {
        st.clear_staging();
        let locks = st.locks.clone();
        let (key, cur_mode, raw_status_bytes, status_code) = {
            let Ok((key, conn)) = ensure_connector_registered(
                &mut st.connectors,
                &mut st.next_id,
                &locks,
                spec_bytes,
            ) else {
                return POST_IO_FATAL_ABORT;
            };
            remember_connector_status_ptr(&conn.spec.file_name, status_ptr);
            let (raw_bytes, code) = if let Some(callfh) = active_callfh_handler() {
                let fh_reg = ensure_connector_fh_reg(&mut st.fh_regs, &key, conn, 0);
                // SAFETY: `fh_reg.fcd_buf` is a pinned `FCD3` block and `dyn_opt` spans valid caller bytes.
                unsafe { dispatch_callfh_delete_file(callfh, conn, fh_reg, dyn_opt) }
            } else {
                execute_delete_physical(conn, dyn_opt, &locks, &st.tx_checkpoints)
            };
            conn.last_code = code;
            (key, conn.active_mode, raw_bytes, code)
        };
        if !status_ptr.is_null() {
            // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
            let slot: &mut [u8; 2] = unsafe { &mut *status_ptr.cast::<[u8; 2]>() };
            *slot = raw_status_bytes;
        }
        let verb_flavor = if (inline_flags & INLINE_FLAG_HAS_ON) != 0 {
            4
        } else {
            2
        };
        finalize_post_io(
            st,
            &key,
            status_code,
            cur_mode,
            PostIoDispatchSpec::with_handlers(verb_flavor, inline_flags, status_ptr, decl_mask),
        )
    })
}

/// Executes COBOL `START` (`FIRST`, `LAST`, or `KEY IS rel_op key`) and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized `FileConnectorWireSpec` pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - `FD` record buffer pointer (fallback key extraction source).
/// * `rec_max_len` - Byte length of `rec_ptr`.
/// * `start_kind` - `0=Equal`, `1=Greater`, `2=GreaterOrEqual`, `3=Less`, `4=LessOrEqual`, `5=First`, `6=Last`.
/// * `key_idx` - Key index (`0=primary/relative`, `1..=alternate`).
/// * `key_ptr` - Optional explicit key prefix pointer (or null).
/// * `key_len` - Byte length of `key_ptr` (partial key prefix length).
/// * `rel_key_in` - Current 1-based `RELATIVE KEY` value.
/// * `inline_flags` - Bitmask of [`INLINE_FLAG_HAS_ON`] and `INLINE_FLAG_HAS_NOT_ON`.
/// * `status_ptr` - Optional 2-byte `FILE STATUS` buffer pointer (or null).
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
///
/// # Safety
///
/// Non-null pointers must be valid for their corresponding byte lengths.
#[expect(unsafe_code, reason = "Audited C-ABI entrypoint for COBOL `START`.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_start(
    spec_ptr: *const u8,
    spec_len: usize,
    rec_ptr: *const u8,
    rec_max_len: usize,
    start_kind: i32,
    key_idx: i32,
    key_ptr: *const u8,
    key_len: usize,
    rel_key_in: i64,
    inline_flags: i32,
    status_ptr: *mut u8,
    decl_mask: i32,
) -> i32 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_start", "spec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };
    // SAFETY: Validated slice bounds.
    let rec_slice =
        (unsafe { read_raw_slice(rec_ptr, rec_max_len, "coblang_rt_file_start", "rec_ptr") })
            .unwrap_or(&[]);
    let explicit_key = if !key_ptr.is_null() && key_len > 0 {
        // SAFETY: Validated non-null `key_ptr`.
        Some(unsafe { core::slice::from_raw_parts(key_ptr, key_len) })
    } else {
        None
    };

    with_fileio_state_mut(|st| {
        st.clear_staging();
        let mut staged_rel = -1_i64;
        let (key, cur_mode, status_code) = {
            let Ok((key, conn)) = ensure_connector_registered(
                &mut st.connectors,
                &mut st.next_id,
                &st.locks,
                spec_bytes,
            ) else {
                return POST_IO_FATAL_ABORT;
            };
            let resolved_kidx = u16::try_from(key_idx.max(0)).unwrap_or(0);
            let code = if let Some(callfh) = active_callfh_handler() {
                let fh_reg = ensure_connector_fh_reg(
                    &mut st.fh_regs,
                    &key,
                    conn,
                    rec_slice.as_ptr() as usize as u64,
                );
                // SAFETY: `fh_reg.fcd_buf` is a pinned `FCD3` block and `rec_slice` / `explicit_key` are valid.
                unsafe {
                    dispatch_callfh_start(
                        callfh,
                        conn,
                        fh_reg,
                        rec_slice,
                        CallfhStartParams {
                            start_kind,
                            key_idx: resolved_kidx,
                            explicit_key,
                            key_len,
                            rel_key_in,
                        },
                        &mut staged_rel,
                    )
                }
            } else {
                let c = execute_start_on_connector(
                    conn,
                    rec_slice,
                    start_kind,
                    resolved_kidx,
                    explicit_key,
                    key_len,
                    rel_key_in,
                );
                if is_status_success(c)
                    && let ConnectorEngine::Relative(rel) = &conn.engine
                {
                    let pos_slot = rel.positioned_slot().unwrap_or(0);
                    staged_rel = i64::try_from(pos_slot).unwrap_or(-1);
                }
                c
            };
            conn.last_code = code;
            maybe_trace_start(
                conn,
                resolved_kidx,
                explicit_key,
                key_len,
                rec_slice,
                rel_key_in,
                code,
            );
            (key, conn.active_mode, code)
        };
        st.last_rel_key = staged_rel;
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        finalize_post_io(
            st,
            &key,
            status_code,
            cur_mode,
            PostIoDispatchSpec::with_handlers(2, inline_flags, status_ptr, decl_mask),
        )
    })
}

/// Executes COBOL `UNLOCK file` and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized `FileConnectorWireSpec` pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `status_ptr` - Optional 2-byte `FILE STATUS` buffer pointer (or null).
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
///
/// # Safety
///
/// `spec_ptr` must point to `spec_len` readable bytes; non-null `status_ptr` must point to 2 writable bytes.
#[expect(unsafe_code, reason = "Audited C-ABI entrypoint for COBOL `UNLOCK`.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_unlock(
    spec_ptr: *const u8,
    spec_len: usize,
    status_ptr: *mut u8,
    decl_mask: i32,
) -> i32 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_unlock", "spec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };

    with_fileio_state_mut(|st| {
        st.clear_staging();
        let locks = st.locks.clone();
        let (key, cur_mode, status_code) = {
            let Ok((key, conn)) = ensure_connector_registered(
                &mut st.connectors,
                &mut st.next_id,
                &locks,
                spec_bytes,
            ) else {
                return POST_IO_FATAL_ABORT;
            };
            remember_connector_status_ptr(&conn.spec.file_name, status_ptr);
            let code = if let Some(callfh) = active_callfh_handler() {
                let fh_reg = ensure_connector_fh_reg(&mut st.fh_regs, &key, conn, 0);
                // SAFETY: `fh_reg.fcd_buf` is a pinned `FCD3` block.
                unsafe { dispatch_callfh_unlock(callfh, fh_reg) }
            } else if conn.active_mode.is_none() {
                FileStatusKind::Success00.code()
            } else {
                let p = active_path_or_empty(conn.active_path.as_deref());
                locks.release_all_record_locks(p, conn.lock_id);
                match &mut conn.engine {
                    ConnectorEngine::Relative(rel) => rel.unlock_records(),
                    ConnectorEngine::Indexed(isam) => {
                        isam.file.unlock_records();
                        FileStatusKind::Success00.code()
                    }
                    _ => FileStatusKind::Success00.code(),
                }
            };
            conn.last_code = code;
            (key, conn.active_mode, code)
        };
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        finalize_post_io(
            st,
            &key,
            status_code,
            cur_mode,
            PostIoDispatchSpec::plain(status_ptr, decl_mask),
        )
    })
}

/// Parses the [`ConnectorRegistryKey`] header (`"CBFC"` + identity tag) from `spec_bytes` without decoding the full wire spec.
///
/// # Arguments
///
/// * `spec_bytes` - Raw `FileConnectorWireSpec` byte slice.
///
/// # Errors
///
/// Returns `CoblangError::InvalidDomainValue` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
pub(super) fn peek_wire_registry_key(spec_bytes: &[u8]) -> Result<ConnectorRegistryKey> {
    if spec_bytes.get(..4) != Some(b"CBFC") {
        return Err(CoblangError::InvalidDomainValue {
            domain_type: "FileConnectorWireSpec",
            value: spec_bytes.len().to_string(),
            reason: String::from("missing CBFC wire header"),
        });
    }
    let invalid = || CoblangError::InvalidDomainValue {
        domain_type: "FileConnectorWireSpec",
        value: spec_bytes.len().to_string(),
        reason: String::from("truncated or invalid connector identity header"),
    };
    match spec_bytes.get(4).copied().ok_or_else(invalid)? {
        0 => {
            let u_bytes: [u8; 4] = spec_bytes
                .get(5..9)
                .and_then(|s| s.try_into().ok())
                .ok_or_else(invalid)?;
            let f_bytes: [u8; 4] = spec_bytes
                .get(9..13)
                .and_then(|s| s.try_into().ok())
                .ok_or_else(invalid)?;
            Ok(ConnectorRegistryKey::UnitOwned {
                owner_unit: u32::from_le_bytes(u_bytes),
                owner_fc: u32::from_le_bytes(f_bytes),
            })
        }
        1 => {
            let len_bytes: [u8; 2] = spec_bytes
                .get(5..7)
                .and_then(|s| s.try_into().ok())
                .ok_or_else(invalid)?;
            let nlen = usize::from(u16::from_le_bytes(len_bytes));
            let end = 7 + nlen;
            let raw_name = spec_bytes.get(7..end).ok_or_else(invalid)?;
            let name_str = core::str::from_utf8(raw_name).map_err(|_err| invalid())?;
            Ok(ConnectorRegistryKey::Named(Rc::from(format!(
                "E:{name_str}"
            ))))
        }
        _ => Err(invalid()),
    }
}

/// Lazily registers a [`ManagedConnector`] in `connectors` if not already present, returning its key and mutable reference.
///
/// # Arguments
///
/// * `connectors` - Thread connector registry map.
/// * `next_id` - Mutable monotonic `FileConnectorId` counter.
/// * `locks` - Shared intra-process [`FileLockRegistry`].
/// * `spec_bytes` - Serialized `FileConnectorWireSpec`.
///
/// # Errors
///
/// Returns `Err(&'a mut ManagedConnector))` when validation, decoding, or execution fails.
pub(super) fn ensure_connector_registered<'a>(
    connectors: &'a mut BTreeMap<ConnectorRegistryKey, ManagedConnector>,
    next_id: &mut u32,
    locks: &FileLockRegistry,
    spec_bytes: &[u8],
) -> Result<(ConnectorRegistryKey, &'a mut ManagedConnector)> {
    let key = peek_wire_registry_key(spec_bytes)?;
    let conn = match connectors.entry(key.clone()) {
        std::collections::btree_map::Entry::Occupied(o) => o.into_mut(),
        std::collections::btree_map::Entry::Vacant(v) => {
            let (spec, ext, pk_ovr, alt_ovrs) =
                decode_file_connector_spec_with_key_col(spec_bytes)?;
            let batch_hint = decode_wire_lock_batch_hint(spec_bytes);
            let proc_id = NEXT_PROCESS_CONNECTOR_ID.fetch_add(1, AtomicOrdering::Relaxed);
            *next_id = next_id.saturating_add(1);
            let lock_id = FileConnectorId::new(proc_id);
            let engine = if spec.organization == HirFileOrganization::Indexed {
                build_indexed_adapter_with_key_col(&spec, &ext, &pk_ovr, &alt_ovrs)?
            } else {
                build_connector_engine(&spec, &ext, lock_id, locks.clone())?
            };
            v.insert(ManagedConnector {
                lock_id,
                spec,
                ext,
                engine,
                active_mode: None,
                active_path: None,
                last_assign_label: String::new(),
                last_assign_display: String::from("''"),
                pending_diag_note: None,
                os_locks: None,
                pipe: None,
                closed_with_lock: false,
                last_code: FileStatusKind::Success00.code(),
                env_cache: Cell::new(CachedConnectorEnv::default()),
                tx_marked_dirty: Cell::new(false),
                batch_hint,
            })
        }
    };
    Ok((key, conn))
}

/// Returns the heap-pinned 216-byte `FCD3` register pointer for `ADDRESS OF FH--FCD OF <file>`.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized `FileConnectorWireSpec` pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - Connector `01` record buffer pointer (`FCD-RECORD-ADDRESS`).
///
/// # Safety
///
/// `spec_ptr` must point to `spec_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited C-ABI entrypoint for `$SET FCDREG` `ADDRESS OF FH--FCD`."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_fh_fcd_ptr(
    spec_ptr: *const u8,
    spec_len: usize,
    rec_ptr: *mut u8,
) -> *mut u8 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_fh_fcd_ptr", "spec_ptr") })
    else {
        return core::ptr::null_mut();
    };
    with_fileio_state_mut(|st| {
        let locks = st.locks.clone();
        let Ok((key, conn)) =
            ensure_connector_registered(&mut st.connectors, &mut st.next_id, &locks, spec_bytes)
        else {
            return core::ptr::null_mut();
        };
        let state = st
            .fh_regs
            .entry(key)
            .or_insert_with(|| build_initial_fh_reg_state(conn, rec_ptr as usize as u64));
        state.fcd_buf.as_mut_ptr()
    })
}
