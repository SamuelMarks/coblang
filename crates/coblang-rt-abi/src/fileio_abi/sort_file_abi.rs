//! Cohesive `sort_file_abi` submodule for `fileio_abi`.

use super::extfh_bridge::{
    emit_libcob_runtime_warning, thunk_cbl_close_vfile, thunk_cbl_gc_read_vfile64,
    thunk_cbl_gc_write_vfile64, thunk_cbl_oc_commit, thunk_cbl_oc_rollback, thunk_cbl_open_vfile,
    thunk_cbl_read_vfile, thunk_cbl_write_vfile, thunk_extfh, zero_arg_noop,
};
#[cfg(target_family = "wasm")]
use std::path::Path;
#[cfg(target_family = "wasm")]
use std::path::PathBuf;

use super::fh_registers_abi::{
    execute_delete_on_connector, execute_rewrite_on_connector, execute_start_on_connector,
    execute_write_on_connector, is_status_success,
};

use super::indexed_ops_abi::{close_managed_connector, execute_read_on_connector};

use super::open_close_abi::build_connector_engine;

use super::seq_rel_ops_abi::execute_open_on_connector;

use super::state_and_connectors::{
    mark_tx_connector_dirty, open_existing_page_io, with_extfh_state, with_extfh_state_mut,
};

use super::tx_and_wal::flush_connector_buffers;

use super::{
    CBL_OC_COMMIT, CBL_OC_ROLLBACK, CachedConnectorEnv, ConnectorEngine, ConnectorOpenRequest,
    ConnectorReadOutputs, ConnectorReadParams, ConnectorWriteOutputs, ConnectorWriteParams,
    EnvWithoutCobFilePath, ExtfhResolvedKeys, ManagedConnector, RuntimeEnvLookup,
    active_path_or_empty,
};

use coblang_common::{FileConnectorId, FileLockBatchHint, FileStatusKind};

use coblang_fileio::{
    AccessMode, AssignResolutionConfig, AssignSource, CloseDisposition, DecodedFcd, ExtfhOp,
    FileOptionality, FileOrganization, KdbComponent, KdbKeyEntry, LiteralEnvPolicy, OpenMode,
    ReadLockPolicy, ResolvedAssignTarget, StartRelation, encode_kdb_block, parse_kdb_block,
    resolve_assign_target, resolve_cob_file_path_with_probe,
};

use coblang_hir::{
    HirAltKeySuppression, HirDuplicateKeyPolicy, HirFileAccessMode, HirFileLockMode,
    HirFileOptionality, HirFileOrganization, HirKeySegment, HirPrintAdvancingMode, HirRecordFormat,
};

use coblang_isam::{DiskAccessPerm, DuplicateKeyPolicy, KeySpec, KeySuppression, Pager};

use coblang_rt_core::fileio_wire::{
    DynamicAssignStorageKind, FileConnectorWireExt, FileConnectorWireSpec, FileDialectProfile,
    WireAssignKind, WireConnectorIdentity,
};

use std::cell::Cell;

#[cfg(unix)]
use std::path::{Path, PathBuf};

/// Registers `CBL_OC_COMMIT`, `CBL_OC_ROLLBACK`, `EXTFH`, and `CBL_*_VFILE*` built-in symbols.
///
/// Populates [`coblang_dynload::register_in_binary_module`] so dynamic `CALL` resolution succeeds even when
/// static archive dead-stripping elides unreferenced C symbols.
pub fn register_fileio_builtin_symbols() {
    use coblang_dynload::{CobolThunkFn, ResolvedEntrySymbol, register_in_binary_module};
    let table: &[(&str, extern "C" fn() -> i32, CobolThunkFn)] = &[
        ("CBL_OC_COMMIT", CBL_OC_COMMIT, thunk_cbl_oc_commit),
        ("CBL_OC_ROLLBACK", CBL_OC_ROLLBACK, thunk_cbl_oc_rollback),
        ("EXTFH", zero_arg_noop, thunk_extfh),
        ("COB_EXTFH", zero_arg_noop, thunk_extfh),
        ("CBL_OPEN_VFILE", zero_arg_noop, thunk_cbl_open_vfile),
        ("CBL_WRITE_VFILE", zero_arg_noop, thunk_cbl_write_vfile),
        ("CBL_READ_VFILE", zero_arg_noop, thunk_cbl_read_vfile),
        ("CBL_CLOSE_VFILE", zero_arg_noop, thunk_cbl_close_vfile),
        (
            "CBL_GC_WRITE_VFILE64",
            zero_arg_noop,
            thunk_cbl_gc_write_vfile64,
        ),
        (
            "CBL_GC_READ_VFILE64",
            zero_arg_noop,
            thunk_cbl_gc_read_vfile64,
        ),
    ];
    for &(name, entry_fn, thunk) in table {
        register_in_binary_module(name, ResolvedEntrySymbol::from_thunk(entry_fn, thunk, None));
    }
}

/// Process-startup initializer invoked automatically via `__DATA,__mod_init_func` / `.init_array`.
#[cfg(not(target_family = "wasm"))]
pub(super) extern "C" fn init_fileio_builtin_symbols() {
    register_fileio_builtin_symbols();
}

/// Callable External File Handler (`EXTFH`) C-ABI entrypoint supporting `FCD2` (`100`/`124` bytes)
/// and `FCD3` (`216` bytes) control blocks across `LINE SEQUENTIAL`, `SEQUENTIAL`, `RELATIVE`,
/// and `INDEXED` organizations.
///
/// # Arguments
///
/// * `opcode_ptr` - Pointer to a 2-byte `[hi, lo]` operation code (`0xFAxx` or `0x0006`/`0x0007`).
/// * `fcd_ptr` - Pointer to a mutable `FCD2` or `FCD3` control block.
///
/// # Safety
///
/// When non-null, `opcode_ptr` must be readable for 2 bytes and `fcd_ptr` must be readable and
/// writable for the byte length of its declared FCD version (`>= 100` for `FCD2`, `>= 216` for `FCD3`),
/// with any non-null embedded `record_addr`, `filename_addr`, `key_def_addr`, and `col_seq_addr`
/// pointers valid for their declared byte spans.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` `EXTFH` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn EXTFH(opcode_ptr: *const u8, fcd_ptr: *mut u8) -> i32 {
    if opcode_ptr.is_null() || fcd_ptr.is_null() {
        return -1;
    }
    let op_bytes = {
        // SAFETY: `opcode_ptr` was checked non-null and points to 2 opcode bytes per EXTFH ABI.
        let s = unsafe { std::slice::from_raw_parts(opcode_ptr, 2) };
        [
            s.first().copied().unwrap_or(0),
            s.get(1).copied().unwrap_or(0),
        ]
    };
    let header_slice = {
        // SAFETY: `fcd_ptr` is non-null; leading 6 bytes hold status, length, and version.
        unsafe { std::slice::from_raw_parts(fcd_ptr, 6) }
    };
    let fcd_len = DecodedFcd::required_byte_len(header_slice).unwrap_or(216);
    // SAFETY: Caller guarantees `fcd_ptr` spans at least `fcd_len` bytes for its version.
    let fcd_raw = unsafe { std::slice::from_raw_parts_mut(fcd_ptr, fcd_len) };
    // SAFETY: `fcd_raw` spans `fcd_len` writable bytes and `op_bytes` is copied by value.
    unsafe { dispatch_raw_extfh_slice(op_bytes, fcd_raw) }
}

/// Decodes `fcd_raw` and `op_bytes`, executes the operation, and writes status/lengths back into `fcd_raw`.
///
/// # Arguments
///
/// * `op_bytes` - 2-byte `[hi, lo]` `EXTFH` operation code.
/// * `fcd_raw` - Mutable `FCD2`/`FCD3` byte slice.
///
/// # Safety
///
/// Any non-zero pointer addresses inside `fcd_raw` must be valid for their declared lengths.
#[expect(
    unsafe_code,
    reason = "Forwards decoded FCD containing caller pointer words to `dispatch_extfh_op`."
)]
pub(super) unsafe fn dispatch_raw_extfh_slice(op_bytes: [u8; 2], fcd_raw: &mut [u8]) -> i32 {
    let Ok(mut fcd) = DecodedFcd::decode(fcd_raw) else {
        return -1;
    };
    let Ok(op) = ExtfhOp::decode(op_bytes) else {
        fcd.status = *b"30";
        let _ignored = fcd.write_back(fcd_raw);
        return 0;
    };

    // SAFETY: Embedded pointers inside `fcd` are validated against declared lengths inside `dispatch_extfh_op`.
    unsafe { dispatch_extfh_op(op, &mut fcd) };
    let _ignored = fcd.write_back(fcd_raw);
    0
}

/// Dispatches a decoded [`ExtfhOp`] against `fcd`, updating `fcd`'s output fields in place.
///
/// # Arguments
///
/// * `op` - Decoded [`ExtfhOp`].
/// * `fcd` - Decoded [`DecodedFcd`] snapshot updated with status, lengths, keys, and handle.
///
/// # Safety
///
/// Non-zero pointer addresses inside `fcd` must be valid for their declared lengths.
#[expect(
    unsafe_code,
    reason = "Dereferences caller-supplied FCD filename, record, KDB, and collating pointers."
)]
pub(super) unsafe fn dispatch_extfh_op(op: ExtfhOp, fcd: &mut DecodedFcd) {
    match op {
        ExtfhOp::Commit => {
            let _ignored = CBL_OC_COMMIT();
            fcd.status = *b"00";
        }
        ExtfhOp::Rollback => {
            let _ignored = CBL_OC_ROLLBACK();
            fcd.status = *b"00";
        }
        ExtfhOp::GetInfo => {
            // SAFETY: Reads filename and writes KDB buffer according to `fcd` addresses/lengths.
            unsafe { extfh_query_file_info(fcd) };
        }
        ExtfhOp::DeleteFile => {
            // SAFETY: Reads `fcd.filename_addr` when non-zero.
            let Some(raw_name) = (unsafe { read_extfh_filename(fcd) }) else {
                emit_libcob_runtime_warning("ERROR: EXTFH called with no filename pointer");
                fcd.status = [b'9', 141];
                return;
            };
            let path = resolve_extfh_filesystem_path(&raw_name, true);
            fcd.status = if crate::rt_pal::rt_fs_exists(&path) {
                if crate::rt_pal::rt_fs_remove_file(&path).is_ok() {
                    *b"00"
                } else {
                    *b"30"
                }
            } else {
                *b"00"
            };
        }
        ExtfhOp::Open(mode) => {
            // SAFETY: Reads filename, KDB, and collating pointers from `fcd`.
            unsafe { extfh_open_session(mode, fcd) };
        }
        ExtfhOp::Close(disp) => {
            // SAFETY: Reads `fcd.filename_addr` when non-zero.
            unsafe { extfh_close_session(disp, fcd) };
        }
        ExtfhOp::Flush | ExtfhOp::Unlock => {
            with_extfh_state_mut(|st| {
                let locks = st.locks.clone();
                let Some(conn) = st.extfh_sessions.get_mut(&fcd.handle_addr) else {
                    fcd.status = *b"42";
                    return;
                };
                flush_connector_buffers(&mut conn.engine);
                if op == ExtfhOp::Unlock {
                    let p = active_path_or_empty(conn.active_path.as_deref());
                    locks.release_all_record_locks(p, conn.lock_id);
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
                fcd.status = *b"00";
            });
        }
        ExtfhOp::ReadNext | ExtfhOp::ReadPrevious | ExtfhOp::ReadRandom => {
            // SAFETY: Writes into `fcd.record_addr` up to `max_rec_len`.
            unsafe { extfh_read_session(op, fcd) };
        }
        ExtfhOp::Write => {
            // SAFETY: Reads from `fcd.record_addr` up to `write_len`.
            unsafe { extfh_write_session(fcd) };
        }
        ExtfhOp::Rewrite => {
            // SAFETY: Reads from `fcd.record_addr` up to `write_len`.
            unsafe { extfh_rewrite_session(fcd) };
        }
        ExtfhOp::Delete => {
            // SAFETY: Reads from `fcd.record_addr` when random delete requires primary key.
            unsafe { extfh_delete_session(fcd) };
        }
        ExtfhOp::Start(rel) => {
            // SAFETY: Reads key bytes from `fcd.record_addr`.
            unsafe { extfh_start_session(rel, fcd) };
        }
    }
}

/// Closes an active `EXTFH` session matching `fcd.handle_addr` or `fcd.filename_addr`.
///
/// # Arguments
///
/// * `disp` - Requested [`CloseDisposition`].
/// * `fcd` - Decoded mutable [`DecodedFcd`].
///
/// # Safety
///
/// `fcd.filename_addr` must be null/zero or point to `fcd.filename_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Reads `fcd.filename_addr` via `read_extfh_filename`."
)]
pub(super) unsafe fn extfh_close_session(disp: CloseDisposition, fcd: &mut DecodedFcd) {
    // SAFETY: Caller guarantees `fcd.filename_addr` validity.
    let raw_name = unsafe { read_extfh_filename(fcd) };
    with_extfh_state_mut(|st| {
        if fcd.open_mode.is_none() {
            fcd.status = *b"42";
            return;
        }
        let matched_handle = raw_name
            .as_deref()
            .filter(|n| !n.is_empty())
            .and_then(|name| {
                if st
                    .extfh_sessions
                    .get(&fcd.handle_addr)
                    .is_some_and(|c| c.spec.file_name == name)
                {
                    Some(fcd.handle_addr)
                } else {
                    st.extfh_sessions
                        .iter()
                        .find(|(_, c)| c.spec.file_name == name)
                        .map(|(&h, _)| h)
                }
            })
            .unwrap_or(fcd.handle_addr);
        let Some(mut conn) = st.extfh_sessions.remove(&matched_handle) else {
            fcd.status = *b"42";
            return;
        };
        let code = close_managed_connector(&mut conn, disp, &st.locks);
        fcd.status = *code.as_bytes();
        if matched_handle == fcd.handle_addr || !st.extfh_sessions.contains_key(&fcd.handle_addr) {
            fcd.open_mode = None;
            fcd.handle_addr = 0;
        }
    });
}

/// Converts an `FCD` 64-bit address word into a read-only `*const u8` via exposed provenance.
///
/// # Arguments
///
/// * `addr` - 64-bit pointer word decoded from an `FCD2`/`FCD3` block.
pub(super) fn fcd_const_ptr(addr: u64) -> *const u8 {
    core::ptr::with_exposed_provenance(usize::try_from(addr).unwrap_or(0))
}

/// Converts an `FCD` 64-bit address word into a mutable `*mut u8` via exposed provenance.
///
/// # Arguments
///
/// * `addr` - 64-bit pointer word decoded from an `FCD2`/`FCD3` block.
pub(super) fn fcd_mut_ptr(addr: u64) -> *mut u8 {
    core::ptr::with_exposed_provenance_mut(usize::try_from(addr).unwrap_or(0))
}

/// Reads and trims the filename string pointed to by `fcd.filename_addr` (`None` if pointer is `0`).
///
/// # Arguments
///
/// * `fcd` - Decoded [`DecodedFcd`].
///
/// # Safety
///
/// When `fcd.filename_addr != 0`, it must be readable for `fcd.filename_len` bytes (or up to 256 bytes if `0`).
#[expect(
    unsafe_code,
    reason = "Reads caller-supplied filename buffer from `fcd.filename_addr`."
)]
pub(super) unsafe fn read_extfh_filename(fcd: &DecodedFcd) -> Option<String> {
    if fcd.filename_addr == 0 {
        return None;
    }
    let ptr = fcd_const_ptr(fcd.filename_addr);
    let cap = if fcd.filename_len > 0 {
        usize::from(fcd.filename_len)
    } else {
        256
    };
    // SAFETY: Caller guarantees `ptr` is readable for `cap` bytes.
    let raw = unsafe { std::slice::from_raw_parts(ptr, cap) };
    let nul_cut = raw
        .iter()
        .position(|&b| b == 0)
        .and_then(|i| raw.get(..i))
        .unwrap_or(raw);
    let text = String::from_utf8_lossy(nul_cut);
    Some(String::from(text.trim()))
}

/// Resolves an `EXTFH` filename through `DD_<NAME>` / `COB_FILE_PATH` environment mapping.
///
/// # Arguments
///
/// * `raw_name` - Trimmed filename extracted from `fcd-filename-address`.
/// * `prefer_existing` - Whether `COB_FILE_PATH` probes existing files (`INPUT`/`I-O`/`GETINFO`).
pub(super) fn resolve_extfh_filesystem_path(raw_name: &str, prefer_existing: bool) -> PathBuf {
    let cfg = AssignResolutionConfig {
        prefix_policy: coblang_fileio::AssignPrefixPolicy::StripMainframePrefix,
        literal_env_policy: LiteralEnvPolicy::CheckEnvWhenBareName,
    };
    let src = AssignSource::ExternalName(String::from(raw_name));
    match resolve_assign_target("EXTFH", &src, cfg, &EnvWithoutCobFilePath) {
        Ok(res) => match res.target {
            ResolvedAssignTarget::FilesystemPath(p) => {
                resolve_cob_file_path_with_probe(&p, &RuntimeEnvLookup, prefer_existing, |c| {
                    crate::rt_pal::rt_fs_exists(c)
                })
            }
            ResolvedAssignTarget::Pipe { command, .. } => PathBuf::from(command),
            ResolvedAssignTarget::StandardDevice(_) => PathBuf::from(raw_name),
        },
        Err(_) => PathBuf::from(raw_name),
    }
}

/// Handles `0x0006` (`ExtfhOp::GetInfo` / `OP-QUERY-FILE`) by inspecting an existing ISAM header.
///
/// # Arguments
///
/// * `fcd` - Decoded [`DecodedFcd`] populated with record lengths, organization, and KDB keys.
///
/// # Safety
///
/// `fcd.filename_addr` and `fcd.key_def_addr` (when non-zero) must point to valid caller buffers.
#[expect(
    unsafe_code,
    reason = "Populates caller KDB buffer at `fcd.key_def_addr`."
)]
pub(super) unsafe fn extfh_query_file_info(fcd: &mut DecodedFcd) {
    // SAFETY: Validated non-zero filename pointer read.
    let Some(raw_name) = (unsafe { read_extfh_filename(fcd) }) else {
        emit_libcob_runtime_warning("ERROR: EXTFH called with no filename pointer");
        fcd.status = [b'9', 141];
        return;
    };
    let path = resolve_extfh_filesystem_path(&raw_name, true);
    if !crate::rt_pal::rt_fs_exists(&path) {
        fcd.status = *b"35";
        return;
    }
    let Ok(io) = open_existing_page_io(&path, DiskAccessPerm::ReadOnly) else {
        fcd.status = *b"30";
        return;
    };
    let Ok(pager) = Pager::open_existing(io) else {
        fcd.status = *b"30";
        return;
    };
    let schema = pager.header().schema.clone();
    fcd.organization = FileOrganization::Indexed;
    fcd.min_rec_len = schema.record_bounds().min_bytes();
    fcd.max_rec_len = schema.record_bounds().max_bytes();
    if fcd.key_def_addr != 0 {
        let kdb_ptr = fcd_mut_ptr(fcd.key_def_addr);
        // SAFETY: Leading 2 bytes of KDB hold `KDB-LEN` in big-endian `COMP-X`.
        let hdr = unsafe { std::slice::from_raw_parts(kdb_ptr, 2) };
        let declared_len = usize::from(u16::from_be_bytes([
            hdr.first().copied().unwrap_or(0),
            hdr.get(1).copied().unwrap_or(0),
        ]));
        let mut entries = Vec::with_capacity(1 + schema.alternate_keys().len());
        entries.push(isam_key_to_kdb(schema.primary_key(), false));
        for alt in schema.alternate_keys() {
            entries.push(isam_key_to_kdb(alt, true));
        }
        let needed: usize = 14
            + entries.len() * 16
            + entries
                .iter()
                .map(|e| e.components.len() * 10)
                .sum::<usize>();
        let cap = declared_len.max(needed);
        // SAFETY: Caller allocated KDB block of `cap` bytes at `kdb_ptr`.
        let kdb_slice = unsafe { std::slice::from_raw_parts_mut(kdb_ptr, cap) };
        let _ignored = encode_kdb_block(&entries, kdb_slice);
    }
    fcd.status = *b"00";
}

/// Converts a persisted [`KeySpec`] into a [`KdbKeyEntry`] for `OP-QUERY-FILE` (`0x0006`).
///
/// # Arguments
///
/// * `ks` - Persisted ISAM [`KeySpec`].
/// * `is_alt` - `true` for alternate keys (`allow_duplicates` propagated).
pub(super) fn isam_key_to_kdb(ks: &KeySpec, is_alt: bool) -> KdbKeyEntry {
    let suppress_char = match ks.suppression() {
        KeySuppression::None => None,
        KeySuppression::WhenAllByte(ch) => Some(*ch),
        KeySuppression::WhenExactPadded(b) => b.first().copied(),
    };
    KdbKeyEntry {
        allow_duplicates: is_alt && ks.duplicates() == DuplicateKeyPolicy::AllowedFifo,
        suppress_char,
        is_numeric: !ks.applies_collation(),
        components: ks
            .segments()
            .iter()
            .map(|seg| KdbComponent {
                offset: seg.offset(),
                length: seg.length(),
            })
            .collect(),
    }
}

/// Reads an on-disk `COBLISAM` header at `resolved_path` to populate missing key and record metadata.
///
/// # Arguments
///
/// * `resolved_path` - Existing ISAM file path on disk.
/// * `min_rec` - Mutable minimum record length updated when `0`.
/// * `max_rec` - Mutable maximum record length updated when `0`.
pub(super) fn load_extfh_keys_from_existing_isam(
    resolved_path: &Path,
    min_rec: &mut u32,
    max_rec: &mut u32,
) -> Option<ExtfhResolvedKeys> {
    if !crate::rt_pal::rt_fs_exists(resolved_path) {
        return None;
    }
    let io = open_existing_page_io(resolved_path, DiskAccessPerm::ReadOnly).ok()?;
    let pager = Pager::open_existing(io).ok()?;
    let schema = pager.header().schema.clone();
    if *max_rec == 0 {
        *max_rec = schema.record_bounds().max_bytes();
    }
    if *min_rec == 0 {
        *min_rec = schema.record_bounds().min_bytes();
    }
    let primary_apply_col = schema.primary_key().applies_collation();
    let primary_segs = schema
        .primary_key()
        .segments()
        .iter()
        .map(|s| HirKeySegment {
            offset: s.offset(),
            length: s.length(),
        })
        .collect();
    let mut alt_keys = Vec::new();
    let mut alt_apply_col = Vec::new();
    for ak in schema.alternate_keys() {
        alt_apply_col.push(ak.applies_collation());
        alt_keys.push(coblang_rt_core::fileio_wire::WireAltKey {
            segments: ak
                .segments()
                .iter()
                .map(|s| HirKeySegment {
                    offset: s.offset(),
                    length: s.length(),
                })
                .collect(),
            duplicates: if ak.duplicates() == DuplicateKeyPolicy::AllowedFifo {
                HirDuplicateKeyPolicy::WithDuplicates
            } else {
                HirDuplicateKeyPolicy::Unique
            },
            suppression: match ak.suppression() {
                KeySuppression::None => None,
                KeySuppression::WhenAllByte(ch) => Some(HirAltKeySuppression::WhenAllByte(*ch)),
                KeySuppression::WhenExactPadded(b) => {
                    Some(HirAltKeySuppression::WhenExactBytes(b.clone()))
                }
            },
        });
    }
    Some((primary_segs, alt_keys, primary_apply_col, alt_apply_col))
}

/// Resolves primary and alternate key specifications from `fcd.key_def_addr` or existing ISAM header.
///
/// # Arguments
///
/// * `fcd` - Decoded [`DecodedFcd`].
/// * `resolved_path` - Resolved physical path on disk.
/// * `min_rec` - Mutable minimum record length updated from header when `0`.
/// * `max_rec` - Mutable maximum record length updated from header when `0`.
///
/// # Safety
///
/// When `fcd.key_def_addr != 0`, it must point to a valid caller KDB buffer.
#[expect(
    unsafe_code,
    reason = "Reads caller-supplied KDB block at `fcd.key_def_addr` during EXTFH OPEN."
)]
pub(super) unsafe fn resolve_extfh_indexed_keys(
    fcd: &DecodedFcd,
    resolved_path: &Path,
    min_rec: &mut u32,
    max_rec: &mut u32,
) -> ExtfhResolvedKeys {
    let mut primary_segs = Vec::new();
    let mut alt_keys = Vec::new();
    let mut primary_apply_col = true;
    let mut alt_apply_col = Vec::new();

    if fcd.key_def_addr != 0 {
        let kdb_ptr = fcd_const_ptr(fcd.key_def_addr);
        // SAFETY: Read KDB header (14 bytes) first to compute exact KDB span.
        let hdr = unsafe { std::slice::from_raw_parts(kdb_ptr, 14) };
        let declared_len = usize::from(u16::from_be_bytes([
            hdr.first().copied().unwrap_or(0),
            hdr.get(1).copied().unwrap_or(0),
        ]));
        let nkeys = usize::from(u16::from_be_bytes([
            hdr.get(6).copied().unwrap_or(0),
            hdr.get(7).copied().unwrap_or(0),
        ]));
        let span = declared_len.max(14 + nkeys * 64).min(8192);
        // SAFETY: Caller supplies KDB block at `kdb_ptr`.
        let kdb_bytes = unsafe { std::slice::from_raw_parts(kdb_ptr, span) };
        if let Ok(kdb_entries) = parse_kdb_block(kdb_bytes) {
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
                    primary_apply_col = !ke.is_numeric;
                    primary_segs = segs;
                } else {
                    alt_apply_col.push(!ke.is_numeric);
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
        }
    }
    if primary_segs.is_empty()
        && let Some(loaded) = load_extfh_keys_from_existing_isam(resolved_path, min_rec, max_rec)
    {
        return loaded;
    }
    if primary_segs.is_empty() {
        let key_len = u32::from(fcd.effective_key_len).max(1);
        primary_segs.push(HirKeySegment {
            offset: 0,
            length: key_len,
        });
    }
    (primary_segs, alt_keys, primary_apply_col, alt_apply_col)
}

/// Builds `(FileConnectorWireSpec, FileConnectorWireExt)` for an `EXTFH` `OPEN` request.
///
/// # Arguments
///
/// * `fcd` - Decoded [`DecodedFcd`].
/// * `raw_name` - Trimmed logical/physical filename.
/// * `bounds` - `(rec_fmt, min_rec, max_rec)`.
/// * `collating_ranks` - Optional 256-byte collating rank table.
/// * `keys` - Resolved [`ExtfhResolvedKeys`].
pub(super) fn build_extfh_wire_specs(
    fcd: &DecodedFcd,
    raw_name: String,
    bounds: (HirRecordFormat, u32, u32),
    collating_ranks: Option<&[u8; 256]>,
    keys: ExtfhResolvedKeys,
) -> (FileConnectorWireSpec, FileConnectorWireExt) {
    let (rec_fmt, min_rec, max_rec) = bounds;
    let (primary_segs, alt_keys, primary_apply_col, alt_apply_col) = keys;
    let wire_spec = FileConnectorWireSpec {
        identity: WireConnectorIdentity::External(format!("EXTFH:{raw_name}")),
        file_name: raw_name.clone(),
        organization: match fcd.organization {
            FileOrganization::Sequential => HirFileOrganization::Sequential,
            FileOrganization::LineSequential => HirFileOrganization::LineSequential,
            FileOrganization::Relative => HirFileOrganization::Relative,
            FileOrganization::Indexed => HirFileOrganization::Indexed,
        },
        access_mode: match fcd.organization {
            FileOrganization::Sequential | FileOrganization::LineSequential => {
                HirFileAccessMode::Sequential
            }
            FileOrganization::Relative | FileOrganization::Indexed => match fcd.access_mode {
                AccessMode::Sequential => HirFileAccessMode::Sequential,
                AccessMode::Random => HirFileAccessMode::Random,
                AccessMode::Dynamic => HirFileAccessMode::Dynamic,
            },
        },
        optionality: match fcd.optionality {
            FileOptionality::Required => HirFileOptionality::Required,
            FileOptionality::Optional => HirFileOptionality::Optional,
        },
        assign: WireAssignKind::EnvOrLiteral(raw_name),
        record_format: rec_fmt,
        min_record_bytes: min_rec,
        max_record_bytes: max_rec,
        relative_key_digits: 9,
        lock_mode: HirFileLockMode::Manual,
        sharing_mode: None,
        padding_byte: b' ',
        print_mode: HirPrintAdvancingMode::RawBinary,
        collating_ranks: collating_ranks.copied(),
        primary_key_segments: primary_segs,
        alternate_keys: alt_keys,
    };
    let wire_ext = FileConnectorWireExt {
        dialect: FileDialectProfile::GnuStandard,
        dyn_storage: DynamicAssignStorageKind::None,
        dyn_var_name: None,
        primary_apply_collation: primary_apply_col,
        alt_apply_collation: alt_apply_col,
        has_source_location: false,
    };
    (wire_spec, wire_ext)
}

/// Opens a new `EXTFH` session for `mode` and registers its opaque handle in `extfh_sessions`.
///
/// # Arguments
///
/// * `mode` - Requested [`OpenMode`].
/// * `fcd` - Decoded [`DecodedFcd`].
///
/// # Safety
///
/// Non-zero pointers in `fcd` (`filename_addr`, `key_def_addr`, `col_seq_addr`) must be valid.
#[expect(
    unsafe_code,
    reason = "Reads caller-supplied filename, KDB, and collating buffers during EXTFH OPEN."
)]
pub(super) unsafe fn extfh_open_session(mode: OpenMode, fcd: &mut DecodedFcd) {
    if fcd.open_mode.is_some()
        && fcd.handle_addr != 0
        && with_extfh_state(|st| st.extfh_sessions.contains_key(&fcd.handle_addr))
    {
        fcd.status = *b"41";
        return;
    }
    // SAFETY: Validated non-zero filename pointer read.
    let Some(raw_name) = (unsafe { read_extfh_filename(fcd) }) else {
        emit_libcob_runtime_warning("ERROR: EXTFH called with no filename pointer");
        fcd.status = [b'9', 141];
        return;
    };
    if raw_name.is_empty() {
        fcd.status = *b"31";
        return;
    }

    let prefer_existing = matches!(mode, OpenMode::Input | OpenMode::Io);
    let resolved_path = resolve_extfh_filesystem_path(&raw_name, prefer_existing);
    let mut max_rec = if fcd.max_rec_len == 0 {
        fcd.current_rec_len
    } else {
        fcd.max_rec_len
    };
    let mut min_rec = fcd.min_rec_len;
    let keys = if fcd.organization == FileOrganization::Indexed {
        // SAFETY: Caller guarantees non-zero `fcd.key_def_addr` points to a valid KDB buffer.
        unsafe { resolve_extfh_indexed_keys(fcd, &resolved_path, &mut min_rec, &mut max_rec) }
    } else {
        (Vec::new(), Vec::new(), true, Vec::new())
    };

    max_rec = max_rec.max(1);
    let rec_fmt = if fcd.is_fixed {
        min_rec = max_rec;
        HirRecordFormat::Fixed
    } else {
        if min_rec == 0 || min_rec > max_rec {
            min_rec = 1;
        }
        HirRecordFormat::Varying
    };
    let collating_ranks = (fcd.col_seq_addr != 0).then(|| {
        let cptr = fcd_const_ptr(fcd.col_seq_addr);
        // SAFETY: Non-zero `col_seq_addr` points to a 256-byte collating rank table.
        let s = unsafe { std::slice::from_raw_parts(cptr, 256) };
        let mut arr = [0_u8; 256];
        arr.copy_from_slice(s);
        arr
    });
    let (wire_spec, wire_ext) = build_extfh_wire_specs(
        fcd,
        raw_name,
        (rec_fmt, min_rec, max_rec),
        collating_ranks.as_ref(),
        keys,
    );
    finish_extfh_open_session(mode, fcd, wire_spec, wire_ext, min_rec, max_rec);
}

/// Allocates, opens, and registers an `EXTFH` [`ManagedConnector`] inside `extfh_sessions`.
///
/// # Arguments
///
/// * `mode` - Requested [`OpenMode`].
/// * `fcd` - Decoded [`DecodedFcd`] updated in place.
/// * `wire_spec` - Synthesized [`FileConnectorWireSpec`].
/// * `wire_ext` - Synthesized [`FileConnectorWireExt`].
/// * `min_rec` - Effective minimum record byte length.
/// * `max_rec` - Effective maximum record byte length.
pub(super) fn finish_extfh_open_session(
    mode: OpenMode,
    fcd: &mut DecodedFcd,
    wire_spec: FileConnectorWireSpec,
    wire_ext: FileConnectorWireExt,
    min_rec: u32,
    max_rec: u32,
) {
    with_extfh_state_mut(|st| {
        let cid = FileConnectorId::new(st.next_id);
        st.next_id = st.next_id.saturating_add(1);
        let Ok(engine) = build_connector_engine(&wire_spec, &wire_ext, cid, st.locks.clone())
        else {
            fcd.status = *b"30";
            return;
        };
        let mut conn = ManagedConnector {
            lock_id: cid,
            spec: wire_spec,
            ext: wire_ext,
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
            batch_hint: FileLockBatchHint::None,
        };
        let mut dummy_lc = None;
        let code = execute_open_on_connector(
            &mut conn,
            ConnectorOpenRequest {
                dyn_opt: None,
                mode,
                opt_code: 0,
                lin_vals: (0, 0, 0, 0),
            },
            &st.locks,
            &mut st.tx_checkpoints,
            &mut dummy_lc,
        );
        fcd.status = *code.as_bytes();
        if is_status_success(code) {
            let handle = st.next_extfh_handle;
            st.next_extfh_handle = st.next_extfh_handle.saturating_add(1);
            fcd.open_mode = Some(mode);
            fcd.handle_addr = handle;
            fcd.max_rec_len = max_rec;
            if fcd.is_fixed {
                fcd.min_rec_len = min_rec;
                fcd.current_rec_len = max_rec;
            }
            st.extfh_sessions.insert(handle, conn);
        }
    });
}

/// Executes `READ` (`Next`, `Previous`, or `Random`) on an open `EXTFH` session.
///
/// # Arguments
///
/// * `op` - Read [`ExtfhOp`] variant.
/// * `fcd` - Decoded [`DecodedFcd`].
///
/// # Safety
///
/// `fcd.record_addr` (when non-zero) must be writable for `max_rec_len` bytes.
#[expect(
    unsafe_code,
    reason = "Populates caller record buffer at `fcd.record_addr` during EXTFH READ."
)]
pub(super) unsafe fn extfh_read_session(op: ExtfhOp, fcd: &mut DecodedFcd) {
    with_extfh_state_mut(|st| {
        let Some(conn) = st.extfh_sessions.get_mut(&fcd.handle_addr) else {
            fcd.status = *b"47";
            return;
        };
        let cap =
            usize::try_from(fcd.max_rec_len.max(conn.spec.max_record_bytes).max(1)).unwrap_or(1);
        if fcd.record_addr == 0 {
            fcd.status = *b"30";
            return;
        }
        let rec_ptr = fcd_mut_ptr(fcd.record_addr);
        // SAFETY: Caller guarantees `rec_ptr` spans at least `cap` bytes.
        let rec_slice = unsafe { std::slice::from_raw_parts_mut(rec_ptr, cap) };
        let read_kind = match op {
            ExtfhOp::ReadNext => 0,
            ExtfhOp::ReadPrevious => 1,
            _ => 2,
        };
        let mut staged_len = -1_i64;
        let mut staged_rel = -1_i64;
        let rel_in = i64::try_from(fcd.relative_key).unwrap_or(0);
        let key_slice_vec = if read_kind == 2 && fcd.effective_key_len > 0 {
            extract_extfh_key_from_record(conn, fcd.key_id, fcd.effective_key_len, rec_slice)
        } else {
            None
        };
        let code = execute_read_on_connector(
            conn,
            rec_slice,
            ConnectorReadParams {
                read_kind,
                key_idx: fcd.key_id,
                explicit_key: key_slice_vec.as_deref(),
                rel_key_in: rel_in,
            },
            ReadLockPolicy::DefaultLock,
            &mut ConnectorReadOutputs {
                rec_len: &mut staged_len,
                rel_key: &mut staged_rel,
            },
        );
        fcd.status = *code.as_bytes();
        if is_status_success(code) {
            fcd.current_rec_len = u32::try_from(staged_len).unwrap_or(fcd.current_rec_len);
            if let Ok(rk) = u64::try_from(staged_rel) {
                fcd.relative_key = rk;
            }
        }
    });
}

/// Executes `WRITE` on an open `EXTFH` session.
///
/// # Arguments
///
/// * `fcd` - Decoded [`DecodedFcd`].
///
/// # Safety
///
/// `fcd.record_addr` (when non-zero) must be readable for the record write length.
#[expect(
    unsafe_code,
    reason = "Reads caller record buffer at `fcd.record_addr` during EXTFH WRITE."
)]
pub(super) unsafe fn extfh_write_session(fcd: &mut DecodedFcd) {
    with_extfh_state_mut(|st| {
        let Some(conn) = st.extfh_sessions.get_mut(&fcd.handle_addr) else {
            fcd.status = *b"48";
            return;
        };
        if fcd.record_addr == 0 {
            fcd.status = *b"30";
            return;
        }
        let write_len = compute_extfh_write_len(conn, fcd);
        let rec_ptr = fcd_const_ptr(fcd.record_addr);
        // SAFETY: Caller guarantees `rec_ptr` is readable for `write_len` bytes.
        let rec_slice = unsafe { std::slice::from_raw_parts(rec_ptr, write_len) };
        let rel_in = i64::try_from(fcd.relative_key).unwrap_or(0);
        let mut staged_rel = -1_i64;
        let mut staged_lc = -1_i64;
        let mut dummy_eop = false;
        let code = execute_write_on_connector(
            conn,
            rec_slice,
            ConnectorWriteParams {
                adv_kind: 0,
                adv_count: i64::from(fcd.line_count),
                rel_key_in: rel_in,
            },
            &mut ConnectorWriteOutputs {
                rel_key: &mut staged_rel,
                linage_counter: &mut staged_lc,
                end_of_page: &mut dummy_eop,
            },
        );
        fcd.status = *code.as_bytes();
        if is_status_success(code) {
            mark_tx_connector_dirty(&mut st.tx_checkpoints, conn);
            if let Ok(rk) = u64::try_from(staged_rel) {
                fcd.relative_key = rk;
            }
        }
    });
}

/// Executes `REWRITE` on an open `EXTFH` session.
///
/// # Arguments
///
/// * `fcd` - Decoded [`DecodedFcd`].
///
/// # Safety
///
/// `fcd.record_addr` (when non-zero) must be readable for the record write length.
#[expect(
    unsafe_code,
    reason = "Reads caller record buffer at `fcd.record_addr` during EXTFH REWRITE."
)]
pub(super) unsafe fn extfh_rewrite_session(fcd: &mut DecodedFcd) {
    with_extfh_state_mut(|st| {
        let Some(conn) = st.extfh_sessions.get_mut(&fcd.handle_addr) else {
            fcd.status = *b"49";
            return;
        };
        if fcd.record_addr == 0 {
            fcd.status = *b"30";
            return;
        }
        let write_len = compute_extfh_write_len(conn, fcd);
        let rec_ptr = fcd_const_ptr(fcd.record_addr);
        // SAFETY: Caller guarantees `rec_ptr` is readable for `write_len` bytes.
        let rec_slice = unsafe { std::slice::from_raw_parts(rec_ptr, write_len) };
        let rel_in = i64::try_from(fcd.relative_key).unwrap_or(0);
        let code = execute_rewrite_on_connector(conn, rec_slice, rel_in);
        fcd.status = *code.as_bytes();
        if is_status_success(code) {
            mark_tx_connector_dirty(&mut st.tx_checkpoints, conn);
        }
    });
}

/// Executes `DELETE` record on an open `EXTFH` session.
///
/// # Arguments
///
/// * `fcd` - Decoded [`DecodedFcd`].
///
/// # Safety
///
/// `fcd.record_addr` (when non-zero) must be readable for `max_rec_len` bytes.
#[expect(
    unsafe_code,
    reason = "Reads primary key from `fcd.record_addr` during random EXTFH DELETE."
)]
pub(super) unsafe fn extfh_delete_session(fcd: &mut DecodedFcd) {
    with_extfh_state_mut(|st| {
        let Some(conn) = st.extfh_sessions.get_mut(&fcd.handle_addr) else {
            fcd.status = *b"49";
            return;
        };
        let cap =
            usize::try_from(fcd.max_rec_len.max(conn.spec.max_record_bytes).max(1)).unwrap_or(1);
        let rec_opt: Option<&[u8]> = if fcd.record_addr == 0 {
            None
        } else {
            let rec_ptr = fcd_const_ptr(fcd.record_addr);
            // SAFETY: Caller guarantees `rec_ptr` spans at least `cap` bytes.
            Some(unsafe { std::slice::from_raw_parts(rec_ptr, cap) })
        };
        let rel_in = i64::try_from(fcd.relative_key).unwrap_or(0);
        let code = execute_delete_on_connector(conn, rec_opt.unwrap_or(&[]), rel_in);
        fcd.status = *code.as_bytes();
        if is_status_success(code) {
            mark_tx_connector_dirty(&mut st.tx_checkpoints, conn);
        }
    });
}

/// Executes `START` on an open `EXTFH` session.
///
/// # Arguments
///
/// * `rel` - Relational operator (`=`, `>`, `>=`, `<`, `<=`).
/// * `fcd` - Decoded [`DecodedFcd`].
///
/// # Safety
///
/// `fcd.record_addr` (when non-zero) must be readable for `max_rec_len` bytes.
#[expect(
    unsafe_code,
    reason = "Reads key bytes from `fcd.record_addr` during EXTFH START."
)]
pub(super) unsafe fn extfh_start_session(rel: StartRelation, fcd: &mut DecodedFcd) {
    with_extfh_state_mut(|st| {
        let Some(conn) = st.extfh_sessions.get_mut(&fcd.handle_addr) else {
            fcd.status = *b"47";
            return;
        };
        let cap =
            usize::try_from(fcd.max_rec_len.max(conn.spec.max_record_bytes).max(1)).unwrap_or(1);
        let rec_slice: &[u8] = if fcd.record_addr == 0 {
            &[]
        } else {
            let rec_ptr = fcd_const_ptr(fcd.record_addr);
            // SAFETY: Caller guarantees `rec_ptr` spans at least `cap` bytes.
            unsafe { std::slice::from_raw_parts(rec_ptr, cap) }
        };
        let rel_code = match rel {
            StartRelation::Equal => 0,
            StartRelation::Greater => 1,
            StartRelation::GreaterOrEqual => 2,
            StartRelation::Less => 3,
            StartRelation::LessOrEqual => 4,
        };
        let key_vec =
            extract_extfh_key_from_record(conn, fcd.key_id, fcd.effective_key_len, rec_slice);
        let req_len = if fcd.effective_key_len > 0 {
            key_vec
                .as_ref()
                .map_or_else(|| usize::from(fcd.effective_key_len), Vec::len)
        } else {
            0
        };
        let rel_in = i64::try_from(fcd.relative_key).unwrap_or(0);
        let code = execute_start_on_connector(
            conn,
            rec_slice,
            rel_code,
            fcd.key_id,
            key_vec.as_deref(),
            req_len,
            rel_in,
        );
        fcd.status = *code.as_bytes();
    });
}

/// Computes the byte length to write/rewrite for an `EXTFH` operation.
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
/// * `fcd` - Decoded [`DecodedFcd`].
pub(super) fn compute_extfh_write_len(conn: &ManagedConnector, fcd: &DecodedFcd) -> usize {
    let len32 = if fcd.is_fixed && conn.spec.record_format == HirRecordFormat::Fixed {
        fcd.max_rec_len.max(conn.spec.max_record_bytes)
    } else if fcd.current_rec_len > 0 {
        fcd.current_rec_len
    } else {
        fcd.max_rec_len.max(conn.spec.max_record_bytes)
    };
    usize::try_from(len32.max(1)).unwrap_or(1)
}

/// Concatenates the key segments for `key_id` out of `rec_slice` (truncating to `eff_len` when `> 0`).
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
/// * `key_id` - Key index (`0 = primary`, `1.. = alternate`).
/// * `eff_len` - Partial key byte length (`0` = full key).
/// * `rec_slice` - Caller record buffer.
pub(super) fn extract_extfh_key_from_record(
    conn: &ManagedConnector,
    key_id: u16,
    eff_len: u16,
    rec_slice: &[u8],
) -> Option<Vec<u8>> {
    let segs: &[HirKeySegment] = if key_id == 0 {
        &conn.spec.primary_key_segments
    } else {
        conn.spec
            .alternate_keys
            .get(usize::from(key_id - 1))
            .map_or(&[], |ak| ak.segments.as_slice())
    };
    if segs.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for seg in segs {
        let start = usize::try_from(seg.offset).unwrap_or(0);
        let end = start.saturating_add(usize::try_from(seg.length).unwrap_or(0));
        if let Some(part) = rec_slice.get(start..end) {
            out.extend_from_slice(part);
        }
    }
    if eff_len > 0 {
        out.truncate(usize::from(eff_len));
    }
    Some(out)
}
