//! Cohesive `open_close_abi` submodule for `fileio_abi`.

use super::assign_resolver::ensure_connector_registered;

use super::fh_registers_abi::is_status_success;

use super::seq_rel_ops_abi::{
    attach_key_suppression, build_assign_source_and_labels, convert_isam_segments, map_lock_mode,
    resolve_effective_io_override,
};

use super::sort_file_abi::read_extfh_filename;

use super::state_and_connectors::with_fileio_state_mut;

use super::{
    CallfhCallbackFn, CallfhStartParams, ConnectorEngine, ConnectorFhRegState,
    ConnectorReadOutputs, ConnectorReadParams, ConnectorRegistryKey, ConnectorWriteParams,
    IsamRuntimeAdapter, LineSeqEngineBuildSpec, ManagedConnector, RuntimeEnvLookup,
};

use crate::field_abi::read_raw_slice;

use coblang_common::{DigitCount, FileConnectorId, FileStatusCode, FileStatusKind, Result};

use coblang_fileio::{
    AccessMode, CloseDisposition, DecodedFcd, EnvLookup, ExtfhOp, FileLockRegistry,
    FileOptionality, IoFileFormatOverride, KdbComponent, KdbKeyEntry, LineSequentialConfig,
    LineSequentialEnvOptions, LineSequentialFileEngine, LineSequentialIoPolicy, LineSplitPolicy,
    OpenMode, RecordByteLen, RecordLayout, RelativeFileConfig, RelativeFileEngine,
    SequentialFileConfig, SequentialFileEngine, VaryingHeaderFormat, encode_kdb_block,
    make_status_code, parse_kdb_block,
};

use coblang_hir::{
    HirAltKeySuppression, HirDuplicateKeyPolicy, HirFileAccessMode, HirFileOptionality,
    HirFileOrganization, HirKeySegment, HirPrintAdvancingMode, HirRecordFormat,
};

use coblang_isam::{
    CollatingId, CollatingSequence, DuplicateKeyPolicy, DuplicateStatusPolicy,
    FileOptionality as IsamFileOptionality, IsamAccessMode, IsamFile, IsamSchema,
    KeyNumericOrdering, KeySpec, RecordBounds,
};

use coblang_rt_core::fileio_wire::{
    FileConnectorWireExt, FileConnectorWireSpec, FileDialectProfile, WireAssignKind,
    WireKeyCollationOverride,
};

use std::collections::BTreeMap;

use std::path::PathBuf;

/// Returns the heap-pinned `KDB` key-definition block pointer for `ADDRESS OF FH--KEYDEF OF <file>`.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - Connector `01` record buffer pointer (`FCD-RECORD-ADDRESS`).
///
/// # Safety
///
/// `spec_ptr` must point to `spec_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited C-ABI entrypoint for `$SET FCDREG` `ADDRESS OF FH--KEYDEF`."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_fh_keydef_ptr(
    spec_ptr: *const u8,
    spec_len: usize,
    rec_ptr: *mut u8,
) -> *mut u8 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) = (unsafe {
        read_raw_slice(
            spec_ptr,
            spec_len,
            "coblang_rt_file_fh_keydef_ptr",
            "spec_ptr",
        )
    }) else {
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
        state.keydef_block.as_mut_ptr()
    })
}

/// Allocates and initializes [`ConnectorFhRegState`] (`FCD3` + `KDB` + filename buffer) from `conn`.
///
/// # Arguments
///
/// * `conn` - Registered connector providing initial `ASSIGN`, organization, record bounds, and keys.
/// * `rec_addr` - Record area base address (`FCD-RECORD-ADDRESS`).
pub(super) fn build_initial_fh_reg_state(
    conn: &ManagedConnector,
    rec_addr: u64,
) -> ConnectorFhRegState {
    let init_name = match &conn.spec.assign {
        WireAssignKind::Literal(s)
        | WireAssignKind::EnvOrLiteral(s)
        | WireAssignKind::ExternalEnv(s) => s.clone(),
        WireAssignKind::DynamicBuffer
        | WireAssignKind::DisplayDevice
        | WireAssignKind::KeyboardDevice => conn.spec.file_name.clone(),
    };
    let pinned_filename: Box<[u8]> = init_name.into_bytes().into_boxed_slice();
    let name_len = u16::try_from(pinned_filename.len()).unwrap_or(u16::MAX);
    let name_addr = pinned_filename.as_ptr() as usize as u64;

    let mut kdb_entries = Vec::new();
    if conn.spec.organization == HirFileOrganization::Indexed {
        kdb_entries.push(KdbKeyEntry {
            allow_duplicates: false,
            suppress_char: None,
            is_numeric: !conn.ext.primary_apply_collation,
            components: conn
                .spec
                .primary_key_segments
                .iter()
                .map(|s| KdbComponent {
                    offset: s.offset,
                    length: s.length,
                })
                .collect(),
        });
        for (idx, ak) in conn.spec.alternate_keys.iter().enumerate() {
            let apply_col = conn
                .ext
                .alt_apply_collation
                .get(idx)
                .copied()
                .unwrap_or(true);
            let suppress_char = match &ak.suppression {
                None => None,
                Some(HirAltKeySuppression::WhenAllByte(b)) => Some(*b),
                Some(HirAltKeySuppression::WhenExactBytes(bs)) => bs.first().copied(),
            };
            kdb_entries.push(KdbKeyEntry {
                allow_duplicates: ak.duplicates == HirDuplicateKeyPolicy::WithDuplicates,
                suppress_char,
                is_numeric: !apply_col,
                components: ak
                    .segments
                    .iter()
                    .map(|s| KdbComponent {
                        offset: s.offset,
                        length: s.length,
                    })
                    .collect(),
            });
        }
    }
    let total_comps: usize = kdb_entries.iter().map(|k| k.components.len()).sum();
    let kdb_len = (14 + kdb_entries.len() * 16 + total_comps * 10).max(14);
    let mut kdb_vec = vec![0_u8; kdb_len];
    if !kdb_entries.is_empty() {
        let _ignored = encode_kdb_block(&kdb_entries, &mut kdb_vec);
    }
    let keydef_block = kdb_vec.into_boxed_slice();
    let kdb_addr = keydef_block.as_ptr() as usize as u64;

    let host_ptr_width = coblang_common::PointerByteWidth::default();
    let fcd3_len = coblang_fileio::active_target_fcd3_byte_len(host_ptr_width);
    let mut fcd_buf = Box::new([0_u8; coblang_fileio::FCD3_BYTE_LEN]);
    fcd_put_bytes(&mut fcd_buf, 0, b"00");
    let len_be = u16::try_from(fcd3_len).unwrap_or(216).to_be_bytes();
    fcd_put_bytes(&mut fcd_buf, 2, &len_be);
    let org_b = match conn.spec.organization {
        HirFileOrganization::LineSequential => 0,
        HirFileOrganization::Sequential => 1,
        HirFileOrganization::Indexed => 2,
        HirFileOrganization::Relative => 3,
    };
    let acc_b = match conn.spec.access_mode {
        HirFileAccessMode::Sequential => 0,
        HirFileAccessMode::Random => 4,
        HirFileAccessMode::Dynamic => 8,
    };
    let rec_fmt_b = u8::from(conn.spec.record_format == HirRecordFormat::Varying);
    fcd_put_bytes(&mut fcd_buf, 4, &[1, org_b, acc_b, 128, rec_fmt_b]);
    let mut opt_b = match conn.spec.optionality {
        HirFileOptionality::Required => 0x20,
        HirFileOptionality::Optional => 0x80,
    };
    if matches!(conn.spec.assign, WireAssignKind::ExternalEnv(_)) {
        opt_b |= coblang_fileio::FCD_OTHER_EXTERNAL_NAME;
    }
    fcd_put_bytes(&mut fcd_buf, 22, &[opt_b]);
    fcd_put_bytes(&mut fcd_buf, 54, &name_len.to_be_bytes());
    fcd_put_bytes(&mut fcd_buf, 92, &conn.spec.min_record_bytes.to_be_bytes());
    fcd_put_bytes(&mut fcd_buf, 96, &conn.spec.max_record_bytes.to_be_bytes());
    coblang_fileio::write_fcd3_pointer_slot(&mut *fcd_buf, 1, rec_addr, host_ptr_width);
    coblang_fileio::write_fcd3_pointer_slot(&mut *fcd_buf, 2, name_addr, host_ptr_width);
    coblang_fileio::write_fcd3_pointer_slot(&mut *fcd_buf, 4, kdb_addr, host_ptr_width);

    ConnectorFhRegState {
        fcd_buf,
        keydef_block,
        pinned_filename,
    }
}

/// Ensures `fh_regs` contains a [`ConnectorFhRegState`] for `key`, updating `recPtr` when `rec_addr != 0`.
///
/// # Arguments
///
/// * `fh_regs` - Connector `FCD3` register map.
/// * `key` - Connector registry key.
/// * `conn` - Registered connector.
/// * `rec_addr` - Optional caller record buffer address (`0` to leave unchanged).
pub(super) fn ensure_connector_fh_reg<'a>(
    fh_regs: &'a mut BTreeMap<ConnectorRegistryKey, ConnectorFhRegState>,
    key: &ConnectorRegistryKey,
    conn: &ManagedConnector,
    rec_addr: u64,
) -> &'a mut ConnectorFhRegState {
    let state = fh_regs
        .entry(key.clone())
        .or_insert_with(|| build_initial_fh_reg_state(conn, rec_addr));
    if rec_addr != 0 {
        coblang_fileio::write_fcd3_pointer_slot(
            &mut *state.fcd_buf,
            1,
            rec_addr,
            coblang_common::PointerByteWidth::default(),
        );
    }
    state
}

/// Writes `src` into `fcd_buf[off..off + src.len()]`.
///
/// # Arguments
///
/// * `fcd_buf` - Mutable 216-byte `FCD3` buffer.
/// * `off` - Starting byte offset.
/// * `src` - Slice to copy.
pub(super) fn fcd_put_bytes(
    fcd_buf: &mut [u8; coblang_fileio::FCD3_BYTE_LEN],
    off: usize,
    src: &[u8],
) {
    for (dst, &b) in fcd_buf.iter_mut().skip(off).zip(src.iter()) {
        *dst = b;
    }
}

/// Reads a big-endian `u32` from `fcd_buf[off..off + 4]`.
///
/// # Arguments
///
/// * `fcd_buf` - 216-byte `FCD3` buffer.
/// * `off` - Starting byte offset.
pub(super) fn fcd_read_be_u32(fcd_buf: &[u8; coblang_fileio::FCD3_BYTE_LEN], off: usize) -> u32 {
    u32::from_be_bytes(core::array::from_fn(|i| {
        fcd_buf.get(off + i).copied().unwrap_or(0)
    }))
}

/// Reads a big-endian `u64` from `fcd_buf[off..off + 8]`.
///
/// # Arguments
///
/// * `fcd_buf` - 216-byte `FCD3` buffer.
/// * `off` - Starting byte offset.
pub(super) fn fcd_read_be_u64(fcd_buf: &[u8; coblang_fileio::FCD3_BYTE_LEN], off: usize) -> u64 {
    u64::from_be_bytes(core::array::from_fn(|i| {
        fcd_buf.get(off + i).copied().unwrap_or(0)
    }))
}

/// Reads the 2-byte status code from `fcd_buf[0..2]`.
///
/// # Arguments
///
/// * `fcd_buf` - `FCD3` buffer.
pub(super) fn fcd_read_status(fcd_buf: &[u8; coblang_fileio::FCD3_BYTE_LEN]) -> FileStatusCode {
    let [b0, b1, ..] = *fcd_buf;
    make_status_code([b0, b1])
}

/// Updates `fh_reg`'s filename buffer when `conn` uses dynamic `ASSIGN` and `dyn_opt` is present.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `fh_reg` - Connector `FCD3` state.
/// * `dyn_opt` - Optional dynamic `ASSIGN` bytes.
pub(super) fn refresh_callfh_filename(
    conn: &mut ManagedConnector,
    fh_reg: &mut ConnectorFhRegState,
    dyn_opt: Option<&[u8]>,
) {
    let _ignored = build_assign_source_and_labels(conn, dyn_opt);
    if conn.spec.assign == WireAssignKind::DynamicBuffer
        && let Some(dyn_bytes) = dyn_opt
    {
        fh_reg.pinned_filename = dyn_bytes.to_vec().into_boxed_slice();
        let name_len = u16::try_from(fh_reg.pinned_filename.len()).unwrap_or(u16::MAX);
        let name_addr = fh_reg.pinned_filename.as_ptr() as usize as u64;
        fcd_put_bytes(&mut fh_reg.fcd_buf, 54, &name_len.to_be_bytes());
        coblang_fileio::write_fcd3_pointer_slot(
            &mut *fh_reg.fcd_buf,
            2,
            name_addr,
            coblang_common::PointerByteWidth::default(),
        );
    }
}

/// Routes `OPEN` through a registered `-fcallfh` callback.
///
/// # Arguments
///
/// * `callfh` - Registered C-ABI `callfh` function.
/// * `conn` - Target connector.
/// * `fh_reg` - Connector `FCD3` state.
/// * `dyn_opt` - Optional dynamic `ASSIGN` bytes.
/// * `mode` - Requested [`OpenMode`].
/// * `opt_code` - `HirOpenOption` code.
///
/// # Safety
///
/// `fh_reg.fcd_buf` and its embedded pointers must be valid for the duration of `callfh`.
#[expect(
    unsafe_code,
    reason = "Invokes registered C-ABI `-fcallfh` callback on `OPEN`."
)]
pub(super) unsafe fn dispatch_callfh_open(
    callfh: CallfhCallbackFn,
    conn: &mut ManagedConnector,
    fh_reg: &mut ConnectorFhRegState,
    dyn_opt: Option<&[u8]>,
    mode: OpenMode,
    opt_code: i32,
) -> FileStatusCode {
    refresh_callfh_filename(conn, fh_reg, dyn_opt);
    let op_bytes = match (opt_code, mode) {
        (1, OpenMode::Input) => [0xFA, 0x04],
        (1, OpenMode::Output) => [0xFA, 0x05],
        (2, OpenMode::Input) => [0xFA, 0x08],
        _ => ExtfhOp::Open(mode).encode(),
    };
    fcd_put_bytes(&mut fh_reg.fcd_buf, 0, b"00");
    // SAFETY: `op_bytes` is 2 stack bytes and `fh_reg.fcd_buf` is a valid 216-byte `FCD3`.
    let _ignored = unsafe { callfh(op_bytes.as_ptr(), fh_reg.fcd_buf.as_mut_ptr()) };
    let is_open = fh_reg
        .fcd_buf
        .get(7)
        .copied()
        .is_some_and(|b| (b & coblang_fileio::FCD_OPEN_CLOSED) == 0);
    conn.active_mode = is_open.then_some(mode);
    fcd_read_status(&fh_reg.fcd_buf)
}

/// Routes `CLOSE` through a registered `-fcallfh` callback.
///
/// # Arguments
///
/// * `callfh` - Registered C-ABI `callfh` function.
/// * `conn` - Target connector.
/// * `fh_reg` - Connector `FCD3` state.
/// * `disp` - Decoded [`CloseDisposition`].
/// * `disp_code` - Raw close disposition code (`4` = `FOR REMOVAL`).
///
/// # Safety
///
/// `fh_reg.fcd_buf` must be a valid 216-byte `FCD3`.
#[expect(
    unsafe_code,
    reason = "Invokes registered C-ABI `-fcallfh` callback on `CLOSE`."
)]
pub(super) unsafe fn dispatch_callfh_close(
    callfh: CallfhCallbackFn,
    conn: &mut ManagedConnector,
    fh_reg: &mut ConnectorFhRegState,
    disp: CloseDisposition,
    disp_code: i32,
) -> FileStatusCode {
    let op_bytes = if disp_code == 4 {
        [0xFA, 0x85]
    } else {
        ExtfhOp::Close(disp).encode()
    };
    let was_closed = fh_reg
        .fcd_buf
        .get(7)
        .copied()
        .is_none_or(|b| (b & coblang_fileio::FCD_OPEN_CLOSED) != 0);
    fcd_put_bytes(
        &mut fh_reg.fcd_buf,
        0,
        if was_closed { b"42" } else { b"00" },
    );
    // SAFETY: `op_bytes` is 2 stack bytes and `fh_reg.fcd_buf` is a valid 216-byte `FCD3`.
    let _ignored = unsafe { callfh(op_bytes.as_ptr(), fh_reg.fcd_buf.as_mut_ptr()) };
    let now_closed = fh_reg
        .fcd_buf
        .get(7)
        .copied()
        .is_none_or(|b| (b & coblang_fileio::FCD_OPEN_CLOSED) != 0);
    if now_closed {
        conn.active_mode = None;
    }
    fcd_read_status(&fh_reg.fcd_buf)
}

/// Routes `READ` through a registered `-fcallfh` callback.
///
/// # Arguments
///
/// * `callfh` - Registered C-ABI `callfh` function.
/// * `conn` - Target connector.
/// * `fh_reg` - Connector `FCD3` state.
/// * `rec_buf` - Destination `FD` record buffer.
/// * `params` - [`ConnectorReadParams`] specifying direction, key index, explicit key, and `RELATIVE KEY`.
/// * `outs` - [`ConnectorReadOutputs`] receiving actual record byte length and updated `RELATIVE KEY`.
///
/// # Safety
///
/// `fh_reg.fcd_buf` and `rec_buf` must remain valid across `callfh`.
#[expect(
    unsafe_code,
    reason = "Invokes registered C-ABI `-fcallfh` callback on `READ`."
)]
pub(super) unsafe fn dispatch_callfh_read(
    callfh: CallfhCallbackFn,
    conn: &ManagedConnector,
    fh_reg: &mut ConnectorFhRegState,
    rec_buf: &mut [u8],
    params: ConnectorReadParams<'_>,
    outs: &mut ConnectorReadOutputs<'_>,
) -> FileStatusCode {
    if params.read_kind == 2
        && let Some(ek) = params.explicit_key
        && let Some(seg) = (if params.key_idx == 0 {
            conn.spec.primary_key_segments.first()
        } else {
            conn.spec
                .alternate_keys
                .get(usize::from(params.key_idx - 1))
                .and_then(|ak| ak.segments.first())
        })
    {
        let start = usize::try_from(seg.offset).unwrap_or(0);
        let len = usize::try_from(seg.length).unwrap_or(0).min(ek.len());
        for (dst, &b) in rec_buf.iter_mut().skip(start).take(len).zip(ek.iter()) {
            *dst = b;
        }
    }
    let eff_klen = params
        .explicit_key
        .and_then(|k| u16::try_from(k.len()).ok())
        .unwrap_or(0);
    let rel_u64 = u64::try_from(params.rel_key_in.max(0)).unwrap_or(0);
    fcd_put_bytes(&mut fh_reg.fcd_buf, 0, b"00");
    fcd_put_bytes(&mut fh_reg.fcd_buf, 60, &params.key_idx.to_be_bytes());
    fcd_put_bytes(&mut fh_reg.fcd_buf, 66, &eff_klen.to_be_bytes());
    fcd_put_bytes(&mut fh_reg.fcd_buf, 136, &rel_u64.to_be_bytes());
    let op_bytes = match params.read_kind {
        0 => [0xFA, 0xF5],
        1 => [0xFA, 0xF9],
        _ => [0xFA, 0xF6],
    };
    // SAFETY: `op_bytes` and `fh_reg.fcd_buf` (referencing `rec_buf`) are valid for `callfh`.
    let _ignored = unsafe { callfh(op_bytes.as_ptr(), fh_reg.fcd_buf.as_mut_ptr()) };
    let code = fcd_read_status(&fh_reg.fcd_buf);
    if is_status_success(code) {
        *outs.rec_len = i64::from(fcd_read_be_u32(&fh_reg.fcd_buf, 88));
        if conn.spec.organization == HirFileOrganization::Relative && params.read_kind != 2 {
            *outs.rel_key = i64::try_from(fcd_read_be_u64(&fh_reg.fcd_buf, 136)).unwrap_or(-1);
        }
    }
    code
}

/// Routes `WRITE` through a registered `-fcallfh` callback.
///
/// # Arguments
///
/// * `callfh` - Registered C-ABI `callfh` function.
/// * `conn` - Target connector.
/// * `fh_reg` - Connector `FCD3` state.
/// * `rec_slice` - Record payload.
/// * `params` - [`ConnectorWriteParams`] specifying advancing and `RELATIVE KEY` inputs.
/// * `staged_rel` - Output updated `RELATIVE KEY`.
///
/// # Safety
///
/// `fh_reg.fcd_buf` and `rec_slice` must remain valid across `callfh`.
#[expect(
    unsafe_code,
    reason = "Invokes registered C-ABI `-fcallfh` callback on `WRITE`."
)]
pub(super) unsafe fn dispatch_callfh_write(
    callfh: CallfhCallbackFn,
    conn: &ManagedConnector,
    fh_reg: &mut ConnectorFhRegState,
    rec_slice: &[u8],
    params: ConnectorWriteParams,
    staged_rel: &mut i64,
) -> FileStatusCode {
    let cur_len = u32::try_from(rec_slice.len()).unwrap_or(0);
    let lc16 = u16::try_from(params.adv_count.max(0)).unwrap_or(0);
    let rel_u64 = u64::try_from(params.rel_key_in.max(0)).unwrap_or(0);
    fcd_put_bytes(&mut fh_reg.fcd_buf, 0, b"00");
    fcd_put_bytes(&mut fh_reg.fcd_buf, 62, &lc16.to_be_bytes());
    fcd_put_bytes(&mut fh_reg.fcd_buf, 88, &cur_len.to_be_bytes());
    fcd_put_bytes(&mut fh_reg.fcd_buf, 136, &rel_u64.to_be_bytes());
    let op_bytes = match params.adv_kind {
        1 => [0xFA, 0xE1],
        2 => [0xFA, 0xE2],
        3 => [0xFA, 0xE5],
        4 => [0xFA, 0xE6],
        _ => [0xFA, 0xF3],
    };
    // SAFETY: `op_bytes` and `fh_reg.fcd_buf` (referencing `rec_slice`) are valid for `callfh`.
    let _ignored = unsafe { callfh(op_bytes.as_ptr(), fh_reg.fcd_buf.as_mut_ptr()) };
    let code = fcd_read_status(&fh_reg.fcd_buf);
    if is_status_success(code)
        && conn.spec.organization == HirFileOrganization::Relative
        && conn.spec.access_mode == HirFileAccessMode::Sequential
    {
        *staged_rel = i64::try_from(fcd_read_be_u64(&fh_reg.fcd_buf, 136)).unwrap_or(-1);
    }
    code
}

/// Routes `REWRITE` through a registered `-fcallfh` callback.
///
/// # Arguments
///
/// * `callfh` - Registered C-ABI `callfh` function.
/// * `fh_reg` - Connector `FCD3` state.
/// * `rec_slice` - Replacement record payload.
/// * `rel_key_in` - 1-based `RELATIVE KEY`.
///
/// # Safety
///
/// `fh_reg.fcd_buf` and `rec_slice` must remain valid across `callfh`.
#[expect(
    unsafe_code,
    reason = "Invokes registered C-ABI `-fcallfh` callback on `REWRITE`."
)]
pub(super) unsafe fn dispatch_callfh_rewrite(
    callfh: CallfhCallbackFn,
    fh_reg: &mut ConnectorFhRegState,
    rec_slice: &[u8],
    rel_key_in: i64,
) -> FileStatusCode {
    let cur_len = u32::try_from(rec_slice.len()).unwrap_or(0);
    let rel_u64 = u64::try_from(rel_key_in.max(0)).unwrap_or(0);
    fcd_put_bytes(&mut fh_reg.fcd_buf, 0, b"00");
    fcd_put_bytes(&mut fh_reg.fcd_buf, 88, &cur_len.to_be_bytes());
    fcd_put_bytes(&mut fh_reg.fcd_buf, 136, &rel_u64.to_be_bytes());
    let op_bytes = [0xFA, 0xF4];
    // SAFETY: `op_bytes` and `fh_reg.fcd_buf` are valid for `callfh`.
    let _ignored = unsafe { callfh(op_bytes.as_ptr(), fh_reg.fcd_buf.as_mut_ptr()) };
    fcd_read_status(&fh_reg.fcd_buf)
}

/// Routes `DELETE` record through a registered `-fcallfh` callback.
///
/// # Arguments
///
/// * `callfh` - Registered C-ABI `callfh` function.
/// * `fh_reg` - Connector `FCD3` state.
/// * `rec_slice` - Current `FD` record buffer.
/// * `rel_key_in` - 1-based `RELATIVE KEY`.
///
/// # Safety
///
/// `fh_reg.fcd_buf` and `rec_slice` must remain valid across `callfh`.
#[expect(
    unsafe_code,
    reason = "Invokes registered C-ABI `-fcallfh` callback on `DELETE`."
)]
pub(super) unsafe fn dispatch_callfh_delete(
    callfh: CallfhCallbackFn,
    fh_reg: &mut ConnectorFhRegState,
    rec_slice: &[u8],
    rel_key_in: i64,
) -> FileStatusCode {
    let cur_len = u32::try_from(rec_slice.len()).unwrap_or(0);
    let rel_u64 = u64::try_from(rel_key_in.max(0)).unwrap_or(0);
    fcd_put_bytes(&mut fh_reg.fcd_buf, 0, b"00");
    fcd_put_bytes(&mut fh_reg.fcd_buf, 88, &cur_len.to_be_bytes());
    fcd_put_bytes(&mut fh_reg.fcd_buf, 136, &rel_u64.to_be_bytes());
    let op_bytes = [0xFA, 0xF7];
    // SAFETY: `op_bytes` and `fh_reg.fcd_buf` are valid for `callfh`.
    let _ignored = unsafe { callfh(op_bytes.as_ptr(), fh_reg.fcd_buf.as_mut_ptr()) };
    fcd_read_status(&fh_reg.fcd_buf)
}

/// Routes `DELETE FILE` through a registered `-fcallfh` callback.
///
/// # Arguments
///
/// * `callfh` - Registered C-ABI `callfh` function.
/// * `conn` - Target connector.
/// * `fh_reg` - Connector `FCD3` state.
/// * `dyn_opt` - Optional dynamic `ASSIGN` bytes.
///
/// # Safety
///
/// `fh_reg.fcd_buf` must remain valid across `callfh`.
#[expect(
    unsafe_code,
    reason = "Invokes registered C-ABI `-fcallfh` callback on `DELETE FILE`."
)]
pub(super) unsafe fn dispatch_callfh_delete_file(
    callfh: CallfhCallbackFn,
    conn: &mut ManagedConnector,
    fh_reg: &mut ConnectorFhRegState,
    dyn_opt: Option<&[u8]>,
) -> ([u8; 2], FileStatusCode) {
    refresh_callfh_filename(conn, fh_reg, dyn_opt);
    fcd_put_bytes(&mut fh_reg.fcd_buf, 0, b"00");
    let op_bytes = [0xFA, 0xF8];
    // SAFETY: `op_bytes` and `fh_reg.fcd_buf` are valid for `callfh`.
    let _ignored = unsafe { callfh(op_bytes.as_ptr(), fh_reg.fcd_buf.as_mut_ptr()) };
    let [b0, b1, ..] = *fh_reg.fcd_buf;
    let raw = [b0, b1];
    (raw, make_status_code(raw))
}

/// Routes `START` through a registered `-fcallfh` callback.
///
/// # Arguments
///
/// * `callfh` - Registered C-ABI `callfh` function.
/// * `conn` - Target connector.
/// * `fh_reg` - Connector `FCD3` state.
/// * `rec_slice` - `FD` record buffer.
/// * `params` - [`CallfhStartParams`] specifying comparison relation, key index, prefix, and `RELATIVE KEY`.
/// * `staged_rel` - Output positioned `RELATIVE KEY`.
///
/// # Safety
///
/// `fh_reg.fcd_buf`, `rec_slice`, and `params.explicit_key` must remain valid across `callfh`.
#[expect(
    unsafe_code,
    reason = "Invokes registered C-ABI `-fcallfh` callback on `START`."
)]
pub(super) unsafe fn dispatch_callfh_start(
    callfh: CallfhCallbackFn,
    conn: &ManagedConnector,
    fh_reg: &mut ConnectorFhRegState,
    rec_slice: &[u8],
    params: CallfhStartParams<'_>,
    staged_rel: &mut i64,
) -> FileStatusCode {
    let rec_copy: Option<Vec<u8>> = if let Some(ek) = params.explicit_key
        && let Some(seg) = (if params.key_idx == 0 {
            conn.spec.primary_key_segments.first()
        } else {
            conn.spec
                .alternate_keys
                .get(usize::from(params.key_idx - 1))
                .and_then(|ak| ak.segments.first())
        }) {
        let mut owned = rec_slice.to_vec();
        let start = usize::try_from(seg.offset).unwrap_or(0);
        let need = start.saturating_add(ek.len());
        if owned.len() < need {
            owned.resize(need, b' ');
        }
        for (dst, &b) in owned.iter_mut().skip(start).zip(ek.iter()) {
            *dst = b;
        }
        let temp_addr = owned.as_ptr() as usize as u64;
        coblang_fileio::write_fcd3_pointer_slot(
            &mut *fh_reg.fcd_buf,
            1,
            temp_addr,
            coblang_common::PointerByteWidth::default(),
        );
        Some(owned)
    } else {
        None
    };
    let eff_klen = u16::try_from(params.key_len).unwrap_or(0);
    let rel_u64 = u64::try_from(params.rel_key_in.max(0)).unwrap_or(0);
    fcd_put_bytes(&mut fh_reg.fcd_buf, 0, b"00");
    fcd_put_bytes(&mut fh_reg.fcd_buf, 60, &params.key_idx.to_be_bytes());
    fcd_put_bytes(&mut fh_reg.fcd_buf, 66, &eff_klen.to_be_bytes());
    fcd_put_bytes(&mut fh_reg.fcd_buf, 136, &rel_u64.to_be_bytes());
    let op_bytes = match params.start_kind {
        0 => [0xFA, 0xE9],
        1 => [0xFA, 0xEA],
        2 | 5 => [0xFA, 0xEB],
        3 => [0xFA, 0xFE],
        _ => [0xFA, 0xFF],
    };
    // SAFETY: `op_bytes` and `fh_reg.fcd_buf` (referencing `rec_slice` or `rec_copy`) are valid for `callfh`.
    let _ignored = unsafe { callfh(op_bytes.as_ptr(), fh_reg.fcd_buf.as_mut_ptr()) };
    if rec_copy.is_some() {
        let orig_addr = rec_slice.as_ptr() as usize as u64;
        coblang_fileio::write_fcd3_pointer_slot(
            &mut *fh_reg.fcd_buf,
            1,
            orig_addr,
            coblang_common::PointerByteWidth::default(),
        );
    }
    let code = fcd_read_status(&fh_reg.fcd_buf);
    if is_status_success(code) && conn.spec.organization == HirFileOrganization::Relative {
        *staged_rel = i64::try_from(fcd_read_be_u64(&fh_reg.fcd_buf, 136)).unwrap_or(-1);
    }
    code
}

/// Routes `UNLOCK` through a registered `-fcallfh` callback.
///
/// # Arguments
///
/// * `callfh` - Registered C-ABI `callfh` function.
/// * `fh_reg` - Connector `FCD3` state.
///
/// # Safety
///
/// `fh_reg.fcd_buf` must remain valid across `callfh`.
#[expect(
    unsafe_code,
    reason = "Invokes registered C-ABI `-fcallfh` callback on `UNLOCK`."
)]
pub(super) unsafe fn dispatch_callfh_unlock(
    callfh: CallfhCallbackFn,
    fh_reg: &mut ConnectorFhRegState,
) -> FileStatusCode {
    fcd_put_bytes(&mut fh_reg.fcd_buf, 0, b"00");
    let op_bytes = [0xFA, 0x0E];
    // SAFETY: `op_bytes` and `fh_reg.fcd_buf` are valid for `callfh`.
    let _ignored = unsafe { callfh(op_bytes.as_ptr(), fh_reg.fcd_buf.as_mut_ptr()) };
    fcd_read_status(&fh_reg.fcd_buf)
}

/// Synchronizes caller mutations in `FH--FCD` (`FCD-FILENAME-ADDRESS` / `FCD-NAME-LENGTH`) and
/// `FH--KEYDEF` (`KEY-FLAGS` / `KEY-SPARSE` / segments) onto `conn` immediately prior to `OPEN`.
///
/// # Arguments
///
/// * `conn` - Target connector being opened.
/// * `fh_reg` - Live `FH--FCD` / `FH--KEYDEF` buffers.
///
/// # Safety
///
/// Non-zero `FCD-FILENAME-ADDRESS` must point to at least `FCD-NAME-LENGTH` readable bytes.
#[expect(
    unsafe_code,
    reason = "Reads caller-updated `FCD-FILENAME-ADDRESS` buffer before `OPEN`."
)]
pub(super) unsafe fn sync_fh_reg_before_open(
    conn: &mut ManagedConnector,
    fh_reg: &ConnectorFhRegState,
) {
    if conn.active_mode.is_some() {
        return;
    }
    if let Some(new_name) = DecodedFcd::decode(fh_reg.fcd_buf.as_slice())
        .ok()
        .and_then(|fcd| {
            // SAFETY: Validated non-zero caller filename buffer pointer.
            unsafe { read_extfh_filename(&fcd) }
        })
    {
        conn.spec.assign = WireAssignKind::Literal(new_name);
    }
    if conn.spec.organization == HirFileOrganization::Indexed
        && let Ok(kdb_entries) = parse_kdb_block(&fh_reg.keydef_block)
        && !kdb_entries.is_empty()
    {
        let mut alt_keys = Vec::new();
        let mut alt_apply = Vec::new();
        for (idx, ke) in kdb_entries.into_iter().enumerate() {
            let segs: Vec<HirKeySegment> = ke
                .components
                .into_iter()
                .map(|c| HirKeySegment {
                    offset: c.offset,
                    length: c.length,
                })
                .collect();
            if idx == 0 {
                conn.spec.primary_key_segments = segs;
                conn.ext.primary_apply_collation = !ke.is_numeric;
            } else {
                alt_apply.push(!ke.is_numeric);
                alt_keys.push(coblang_rt_core::fileio_wire::WireAltKey {
                    segments: segs,
                    duplicates: if ke.allow_duplicates {
                        HirDuplicateKeyPolicy::WithDuplicates
                    } else {
                        HirDuplicateKeyPolicy::Unique
                    },
                    suppression: ke.suppress_char.map(HirAltKeySuppression::WhenAllByte),
                });
            }
        }
        conn.spec.alternate_keys = alt_keys;
        conn.ext.alt_apply_collation = alt_apply;
        if let Ok(rebuilt) = build_indexed_adapter(&conn.spec, &conn.ext) {
            conn.engine = rebuilt;
        }
    }
}

/// Instantiates the concrete [`ConnectorEngine`] for `spec` and `ext`.
///
/// # Arguments
///
/// * `spec` - Decoded connector wire spec.
/// * `ext` - Extended dialect, dynamic-`ASSIGN`, and collation metadata.
/// * `lock_id` - Assigned [`FileConnectorId`].
/// * `locks` - Shared [`FileLockRegistry`].
///
/// # Errors
///
/// Returns `CoblangError` if `try_new` or a downstream fallible operation fails.
pub(super) fn build_connector_engine(
    spec: &FileConnectorWireSpec,
    ext: &FileConnectorWireExt,
    lock_id: FileConnectorId,
    locks: FileLockRegistry,
) -> Result<ConnectorEngine> {
    let min_b = RecordByteLen::try_new(spec.min_record_bytes as usize)?;
    let max_b = RecordByteLen::try_new(spec.max_record_bytes as usize)?;
    let rec_layout = match spec.record_format {
        HirRecordFormat::Fixed => RecordLayout::Fixed {
            record_len: max_b,
            padding_byte: spec.padding_byte,
        },
        HirRecordFormat::Varying => RecordLayout::Varying {
            min_len: min_b,
            max_len: max_b,
            header_format: VaryingHeaderFormat::FourByteBigEndian,
        },
    };
    let opt = match spec.optionality {
        HirFileOptionality::Required => FileOptionality::Required,
        HirFileOptionality::Optional => FileOptionality::Optional,
    };
    let lmode = map_lock_mode(spec.lock_mode, spec.sharing_mode);
    let io_ovr: IoFileFormatOverride = resolve_effective_io_override(&spec.file_name, None);

    match spec.organization {
        HirFileOrganization::Sequential => {
            let mut cfg = SequentialFileConfig::new(&spec.file_name, lock_id, rec_layout);
            cfg.optionality = opt;
            cfg.lock_mode = lmode;
            if io_ovr.is_mf_format.is_some() || io_ovr.is_advancing_type.is_some() {
                cfg.advancing_mode = io_ovr.resolve_advancing_mode(
                    ext.dialect == FileDialectProfile::MicroFocus,
                    coblang_fileio::AdvancingDeclaration::Unspecified,
                );
            }
            let backend: Box<dyn coblang_fileio::StorageBackend> =
                if crate::wasm_host_abi::is_memory_vfs_mode_active() {
                    Box::new(coblang_fileio::global_memory_vfs().clone())
                } else {
                    Box::new(coblang_fileio::OsFileSystem)
                };
            Ok(ConnectorEngine::Sequential(
                SequentialFileEngine::with_backend(cfg, backend, locks),
            ))
        }
        HirFileOrganization::LineSequential => {
            Ok(ConnectorEngine::LineSequential(build_line_seq_engine(
                spec,
                ext,
                &LineSeqEngineBuildSpec {
                    io_ovr,
                    lock_id,
                    rec_layout,
                    opt,
                    lmode,
                },
                locks,
            )))
        }
        HirFileOrganization::Relative => {
            let acc = match spec.access_mode {
                HirFileAccessMode::Sequential => AccessMode::Sequential,
                HirFileAccessMode::Random => AccessMode::Random,
                HirFileAccessMode::Dynamic => AccessMode::Dynamic,
            };
            let mut cfg = RelativeFileConfig::new(&spec.file_name, lock_id, acc, rec_layout);
            cfg.optionality = opt;
            cfg.lock_mode = lmode;
            if spec.relative_key_digits > 0 {
                cfg.key_digits = DigitCount::try_new(spec.relative_key_digits).ok();
            }
            let backend: Box<dyn coblang_fileio::StorageBackend> =
                if crate::wasm_host_abi::is_memory_vfs_mode_active() {
                    Box::new(coblang_fileio::global_memory_vfs().clone())
                } else {
                    Box::new(coblang_fileio::OsFileSystem)
                };
            Ok(ConnectorEngine::Relative(RelativeFileEngine::with_backend(
                cfg, backend, locks,
            )))
        }
        HirFileOrganization::Indexed => build_indexed_adapter(spec, ext),
    }
}

/// Constructs a configured [`LineSequentialFileEngine`] honoring environment options and dialect profile.
///
/// # Arguments
///
/// * `spec` - Decoded connector wire spec.
/// * `ext` - Extended dialect metadata.
/// * `build` - [`LineSeqEngineBuildSpec`] containing format override, connector ID, layout, optionality, and lock mode.
/// * `locks` - Shared [`FileLockRegistry`].
pub(super) fn build_line_seq_engine(
    spec: &FileConnectorWireSpec,
    ext: &FileConnectorWireExt,
    build: &LineSeqEngineBuildSpec,
    locks: FileLockRegistry,
) -> LineSequentialFileEngine {
    let env_opts = LineSequentialEnvOptions::from_env(&RuntimeEnvLookup);
    let is_mf = build
        .io_ovr
        .is_mf_format
        .unwrap_or(ext.dialect == FileDialectProfile::MicroFocus);
    let mut cfg = LineSequentialConfig::new(&spec.file_name, build.lock_id, build.rec_layout);
    cfg.optionality = build.opt;
    cfg.trailing_spaces = env_opts.trailing_spaces;
    cfg.null_escapes = if RuntimeEnvLookup.get_var("COB_LS_NULLS").is_some() {
        env_opts.null_escapes
    } else if is_mf {
        coblang_fileio::NullEscapePolicy::NullPrefixControlBytes
    } else {
        env_opts.null_escapes
    };
    cfg.io_policy = LineSequentialIoPolicy::AllowInPlaceRewrite;
    cfg.split_policy = if RuntimeEnvLookup.get_var("COB_LS_SPLIT").is_some()
        || RuntimeEnvLookup.get_var("COB_LS_TRUNCATE").is_some()
    {
        env_opts.split_policy
    } else if is_mf {
        LineSplitPolicy::SplitWithStatus00
    } else {
        env_opts.split_policy
    };
    cfg.tab_policy = env_opts.tab_policy;
    cfg.control_validation = env_opts.control_validation;
    cfg.mf_line_advancing = is_mf && spec.print_mode == HirPrintAdvancingMode::LineAdvancing;
    cfg.lock_mode = build.lmode;
    let backend: Box<dyn coblang_fileio::StorageBackend> =
        if crate::wasm_host_abi::is_memory_vfs_mode_active() {
            Box::new(coblang_fileio::global_memory_vfs().clone())
        } else {
            Box::new(coblang_fileio::OsFileSystem)
        };
    LineSequentialFileEngine::with_backend(cfg, backend, locks)
}

/// Builds a boxed [`IsamRuntimeAdapter`] for an `ORGANIZATION IS INDEXED` connector.
///
/// # Arguments
///
/// * `spec` - Decoded connector wire spec.
/// * `ext` - Extended per-key collation metadata.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
pub(super) fn build_indexed_adapter(
    spec: &FileConnectorWireSpec,
    ext: &FileConnectorWireExt,
) -> Result<ConnectorEngine> {
    build_indexed_adapter_with_key_col(spec, ext, &WireKeyCollationOverride::InheritFile, &[])
}

/// Applies an optional [`WireKeyCollationOverride`] onto `kspec`.
///
/// # Arguments
///
/// * `kspec` - Base [`KeySpec`].
/// * `apply_col` - Whether collation applies to this key.
/// * `ovr` - Per-key [`WireKeyCollationOverride`].
pub(super) const fn apply_wire_key_col_override(
    kspec: KeySpec,
    apply_col: bool,
    ovr: &WireKeyCollationOverride,
) -> KeySpec {
    match ovr {
        WireKeyCollationOverride::BinaryUnsignedLe => {
            kspec.with_numeric_ordering(KeyNumericOrdering::UnsignedLittleEndian)
        }
        WireKeyCollationOverride::BinarySignedLe => {
            kspec.with_numeric_ordering(KeyNumericOrdering::SignedLittleEndian)
        }
        WireKeyCollationOverride::BinarySignedBe => {
            kspec.with_numeric_ordering(KeyNumericOrdering::SignedBigEndian)
        }
        WireKeyCollationOverride::NativeAscii if apply_col => {
            kspec.with_collating_override(CollatingSequence::native())
        }
        WireKeyCollationOverride::CustomRanks(ranks) if apply_col => {
            kspec.with_collating_override(CollatingSequence::custom(CollatingId::new(3), **ranks))
        }
        WireKeyCollationOverride::InheritFile
        | WireKeyCollationOverride::NativeAscii
        | WireKeyCollationOverride::CustomRanks(_) => kspec,
    }
}

/// Builds a boxed [`IsamRuntimeAdapter`] with optional per-key [`WireKeyCollationOverride`]s.
///
/// # Arguments
///
/// * `spec` - Decoded connector wire spec.
/// * `ext` - Extended per-key collation metadata.
/// * `pk_ovr` - Primary key collation override.
/// * `alt_ovrs` - Per-alternate-key collation overrides.
///
/// # Errors
///
/// Returns `CoblangError` if `fixed`, `varying` or a downstream fallible operation fails.
pub(super) fn build_indexed_adapter_with_key_col(
    spec: &FileConnectorWireSpec,
    ext: &FileConnectorWireExt,
    pk_ovr: &WireKeyCollationOverride,
    alt_ovrs: &[WireKeyCollationOverride],
) -> Result<ConnectorEngine> {
    let bounds = match spec.record_format {
        HirRecordFormat::Fixed => RecordBounds::fixed(spec.max_record_bytes)?,
        HirRecordFormat::Varying => {
            RecordBounds::varying(spec.min_record_bytes, spec.max_record_bytes)?
        }
    };
    let pk_segs = convert_isam_segments(&spec.primary_key_segments)?;
    let pk_spec = apply_wire_key_col_override(
        KeySpec::try_new(pk_segs, DuplicateKeyPolicy::Unique)?
            .with_collation(ext.primary_apply_collation),
        ext.primary_apply_collation,
        pk_ovr,
    );
    let mut alt_specs = Vec::with_capacity(spec.alternate_keys.len());
    for (idx, ak) in spec.alternate_keys.iter().enumerate() {
        let segs = convert_isam_segments(&ak.segments)?;
        let dup_pol = if ak.duplicates == HirDuplicateKeyPolicy::WithDuplicates {
            DuplicateKeyPolicy::AllowedFifo
        } else {
            DuplicateKeyPolicy::Unique
        };
        let apply_col = ext.alt_apply_collation.get(idx).copied().unwrap_or(true);
        let kspec = apply_wire_key_col_override(
            KeySpec::try_new(segs, dup_pol)?.with_collation(apply_col),
            apply_col,
            alt_ovrs
                .get(idx)
                .unwrap_or(&WireKeyCollationOverride::InheritFile),
        );
        let kspec = attach_key_suppression(kspec, ak.suppression.as_ref());
        alt_specs.push(kspec);
    }
    let collating = spec
        .collating_ranks
        .map_or_else(CollatingSequence::native, |ranks| {
            CollatingSequence::custom(CollatingId::new(2), ranks)
        });
    let schema = IsamSchema::try_new(bounds, pk_spec, alt_specs, collating)?;
    let isam_acc = match spec.access_mode {
        HirFileAccessMode::Sequential => IsamAccessMode::Sequential,
        HirFileAccessMode::Random => IsamAccessMode::Random,
        HirFileAccessMode::Dynamic => IsamAccessMode::Dynamic,
    };
    let isam_opt = match spec.optionality {
        HirFileOptionality::Required => IsamFileOptionality::Required,
        HirFileOptionality::Optional => IsamFileOptionality::Optional,
    };
    let dup_policy = if matches!(
        ext.dialect,
        FileDialectProfile::GnuStandard | FileDialectProfile::GcIsam
    ) {
        DuplicateStatusPolicy::GnuBdb
    } else {
        DuplicateStatusPolicy::Iso85
    };
    let placeholder_path = PathBuf::from(&spec.file_name);
    let mut file = if crate::wasm_host_abi::is_memory_vfs_mode_active() {
        IsamFile::new_vfs(
            coblang_fileio::global_memory_vfs().clone(),
            &placeholder_path,
            schema.clone(),
            isam_acc,
            isam_opt,
        )
    } else {
        IsamFile::new_disk(&placeholder_path, schema.clone(), isam_acc, isam_opt)
    };
    file.set_duplicate_status_policy(dup_policy);
    Ok(ConnectorEngine::Indexed(Box::new(IsamRuntimeAdapter {
        file_name: spec.file_name.clone(),
        schema,
        access_mode: isam_acc,
        optionality: isam_opt,
        dup_policy,
        is_gc_isam: ext.dialect == FileDialectProfile::GcIsam,
        file,
        bound_path: placeholder_path,
        open_mode: None,
        closed_with_lock: false,
        active_kor: 0,
        last_status: FileStatusKind::Success00.code(),
    })))
}
