//! Cohesive `extfh_bridge` submodule for `fileio_abi`.

use super::fh_registers_abi::is_status_success;

use super::sort_file_abi::extract_extfh_key_from_record;

use super::state_and_connectors::with_fileio_state_mut;

use super::tx_and_wal::current_armed_io_site;

use super::{CBL_OC_COMMIT, CBL_OC_ROLLBACK, EXTFH, ManagedConnector, RuntimeEnvLookup};

use crate::cob_lifecycle_abi::HostStderrWriter;

use coblang_common::FileStatusCode;

use coblang_fileio::{
    AdvancingPhase, AdvancingSpec, EnvLookup, IoTraceEvent, IoTraceKeyInfo, MAX_VFILE_HEAPS,
    OpenMode, ReadLockPolicy, StartRelation, VFILE_HEAP_OUT_OF_BOUNDS, format_io_trace_entry,
};

use coblang_hir::{HirFileAccessMode, HirFileOrganization, HirPrintAdvancingMode};

use coblang_isam::{KeyIndexId, StartRelation as IsamStartRelation};

use std::io::Write as _;

use std::path::Path;

/// Maps `0..=4` to [`ReadLockPolicy`].
///
/// # Arguments
///
/// * `code` - ABI integer code.
pub(super) const fn decode_read_lock(code: i32) -> ReadLockPolicy {
    match code {
        1 => ReadLockPolicy::WithLock,
        2 => ReadLockPolicy::WithKeptLock,
        3 | 4 => ReadLockPolicy::WithNoLock,
        _ => ReadLockPolicy::DefaultLock,
    }
}

/// Maps `adv_kind` (`0..=4`), `adv_count`, and connector `print_mode` to [`AdvancingSpec`].
///
/// # Arguments
///
/// * `adv_kind` - ABI advancing code.
/// * `adv_count` - Line count.
/// * `print_mode` - Connector print framing mode.
pub(super) fn decode_advancing_spec(
    adv_kind: i32,
    adv_count: i64,
    print_mode: HirPrintAdvancingMode,
) -> AdvancingSpec {
    let lines = usize::try_from(adv_count.max(0)).unwrap_or(0);
    match adv_kind {
        1 => AdvancingSpec::Lines {
            phase: AdvancingPhase::Before,
            count: lines,
        },
        2 => AdvancingSpec::Lines {
            phase: AdvancingPhase::After,
            count: lines,
        },
        3 => AdvancingSpec::Page {
            phase: AdvancingPhase::Before,
        },
        4 => AdvancingSpec::Page {
            phase: AdvancingPhase::After,
        },
        _ => match print_mode {
            HirPrintAdvancingMode::RawBinary => AdvancingSpec::NoneRaw,
            HirPrintAdvancingMode::LineAdvancing => AdvancingSpec::DefaultSingleLine,
        },
    }
}

/// Maps `0..=4` to `coblang-fileio` [`StartRelation`].
///
/// # Arguments
///
/// * `code` - ABI relation code.
pub(super) const fn decode_rel_start_relation(code: i32) -> StartRelation {
    match code {
        1 => StartRelation::Greater,
        2 => StartRelation::GreaterOrEqual,
        3 => StartRelation::Less,
        4 => StartRelation::LessOrEqual,
        _ => StartRelation::Equal,
    }
}

/// Maps `0..=4` to `coblang-isam` [`IsamStartRelation`].
///
/// # Arguments
///
/// * `code` - ABI relation code.
pub(super) const fn decode_isam_start_relation(code: i32) -> IsamStartRelation {
    match code {
        1 => IsamStartRelation::Greater,
        2 => IsamStartRelation::GreaterOrEqual,
        3 => IsamStartRelation::Less,
        4 => IsamStartRelation::LessOrEqual,
        _ => IsamStartRelation::Equal,
    }
}

/// Resolves `0` -> `KeyIndexId::PRIMARY` and `1..` -> `KeyIndexId::alternate(k - 1)`.
///
/// # Arguments
///
/// * `key_idx` - 0-based key slot (`0 = primary`, `1.. = alternate`).
pub(super) fn resolve_isam_key_id(key_idx: u16) -> KeyIndexId {
    if key_idx == 0 {
        KeyIndexId::PRIMARY
    } else {
        KeyIndexId::alternate(key_idx - 1).unwrap_or(KeyIndexId::PRIMARY)
    }
}

/// Emits a GnuCOBOL-compatible `libcob: [<site>: ]warning: <msg>` runtime diagnostic to `stderr`.
///
/// # Arguments
///
/// * `msg` - Warning text following `warning: `.
pub(super) fn emit_libcob_runtime_warning(msg: &str) {
    let prefix = current_armed_io_site()
        .or_else(crate::cob_lifecycle_abi::current_runtime_file_line)
        .map_or_else(String::new, |s| format!("{s}: "));
    let _ignored = writeln!(HostStderrWriter, "libcob: {prefix}warning: {msg}");
    let _ignored = HostStderrWriter.flush();
}

/// Emits `libcob: [<site>: ]warning: heap out of bounds <heap_id>` when `heap_id` is outside `1..=512`.
///
/// # Arguments
///
/// * `heap_id` - Candidate 1-based virtual file heap ID.
pub(super) fn check_vfile_heap_bounds(heap_id: u32) -> bool {
    let max_id = u32::try_from(MAX_VFILE_HEAPS).unwrap_or(512);
    if heap_id == 0 || heap_id > max_id {
        emit_libcob_runtime_warning(&format!("heap out of bounds {heap_id}"));
        false
    } else {
        true
    }
}

/// Opens a virtual-memory heap file (`CBL_OPEN_VFILE`), writing the 1-based `u16` heap ID and 2-byte status.
///
/// # Arguments
///
/// * `heap_id_ptr` - Output pointer to a 2-byte native `u16` (`PIC 9(4) COMP-5`).
/// * `status_ptr` - Output pointer to a 2-byte `PIC X(2)` status buffer (`"00"` or `"99"`).
///
/// # Safety
///
/// `heap_id_ptr` (when non-null) must be writable for 2 bytes, and `status_ptr` (when non-null)
/// must be writable for 2 bytes.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` `CBL_OPEN_VFILE` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn CBL_OPEN_VFILE(heap_id_ptr: *mut u16, status_ptr: *mut u8) -> i32 {
    if heap_id_ptr.is_null() || status_ptr.is_null() {
        return -1;
    }
    let res = with_fileio_state_mut(|st| st.vfiles.open_vfile());
    // SAFETY: Caller guarantees `heap_id_ptr` and `status_ptr` are writable for 2 bytes each.
    unsafe {
        heap_id_ptr.write_unaligned(res.heap_id);
        std::ptr::copy_nonoverlapping(res.status_bytes.as_ptr(), status_ptr, 2);
    }
    res.return_code
}

/// Writes `length` bytes from `buf_ptr` at 64-bit `rel_addr` inside virtual heap `heap_id` (`CBL_GC_WRITE_VFILE64`).
///
/// # Arguments
///
/// * `heap_id` - 1-based virtual file heap identifier (`1..=512`).
/// * `rel_addr` - 0-based 64-bit byte offset within the virtual file.
/// * `length` - Number of bytes to write.
/// * `buf_ptr` - Source record buffer pointer.
///
/// # Safety
///
/// When `length > 0` and `!buf_ptr.is_null()`, `buf_ptr` must be readable for `length` bytes.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` `CBL_GC_WRITE_VFILE64` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn CBL_GC_WRITE_VFILE64(
    heap_id: u32,
    rel_addr: u64,
    length: u32,
    buf_ptr: *const u8,
) -> i32 {
    if !check_vfile_heap_bounds(heap_id) {
        return VFILE_HEAP_OUT_OF_BOUNDS;
    }
    let len = usize::try_from(length).unwrap_or(0);
    if len > 0 && buf_ptr.is_null() {
        return -1;
    }
    let slice: &[u8] = if len == 0 {
        &[]
    } else {
        // SAFETY: `len > 0` and `buf_ptr` was checked non-null; caller guarantees readability.
        unsafe { std::slice::from_raw_parts(buf_ptr, len) }
    };
    with_fileio_state_mut(|st| st.vfiles.write_vfile(heap_id, rel_addr, slice))
}

/// Writes `length` bytes from `buf_ptr` at 32-bit `rel_addr` inside virtual heap `heap_id` (`CBL_WRITE_VFILE`).
///
/// # Arguments
///
/// * `heap_id` - 1-based virtual file heap identifier (`1..=512`).
/// * `rel_addr` - 0-based 32-bit byte offset within the virtual file.
/// * `length` - Number of bytes to write.
/// * `buf_ptr` - Source record buffer pointer.
///
/// # Safety
///
/// When `length > 0` and `!buf_ptr.is_null()`, `buf_ptr` must be readable for `length` bytes.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` `CBL_WRITE_VFILE` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn CBL_WRITE_VFILE(
    heap_id: u32,
    rel_addr: u32,
    length: u32,
    buf_ptr: *const u8,
) -> i32 {
    // SAFETY: Forwards exact validated pointer/length contract to `CBL_GC_WRITE_VFILE64`.
    unsafe { CBL_GC_WRITE_VFILE64(heap_id, u64::from(rel_addr), length, buf_ptr) }
}

/// Reads `length` bytes into `buf_ptr` from 64-bit `rel_addr` inside virtual heap `heap_id` (`CBL_GC_READ_VFILE64`).
///
/// # Arguments
///
/// * `heap_id` - 1-based virtual file heap identifier (`1..=512`).
/// * `rel_addr` - 0-based 64-bit byte offset within the virtual file.
/// * `length` - Number of bytes to read.
/// * `buf_ptr` - Destination record buffer pointer.
///
/// # Safety
///
/// When `length > 0` and `!buf_ptr.is_null()`, `buf_ptr` must be writable for `length` bytes.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` `CBL_GC_READ_VFILE64` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn CBL_GC_READ_VFILE64(
    heap_id: u32,
    rel_addr: u64,
    length: u32,
    buf_ptr: *mut u8,
) -> i32 {
    if !check_vfile_heap_bounds(heap_id) {
        return VFILE_HEAP_OUT_OF_BOUNDS;
    }
    let len = usize::try_from(length).unwrap_or(0);
    if len > 0 && buf_ptr.is_null() {
        return -1;
    }
    let mut empty = [];
    let slice: &mut [u8] = if len == 0 {
        &mut empty
    } else {
        // SAFETY: `len > 0` and `buf_ptr` was checked non-null; caller guarantees writability.
        unsafe { std::slice::from_raw_parts_mut(buf_ptr, len) }
    };
    with_fileio_state_mut(|st| st.vfiles.read_vfile(heap_id, rel_addr, slice))
}

/// Reads `length` bytes into `buf_ptr` from 32-bit `rel_addr` inside virtual heap `heap_id` (`CBL_READ_VFILE`).
///
/// # Arguments
///
/// * `heap_id` - 1-based virtual file heap identifier (`1..=512`).
/// * `rel_addr` - 0-based 32-bit byte offset within the virtual file.
/// * `length` - Number of bytes to read.
/// * `buf_ptr` - Destination record buffer pointer.
///
/// # Safety
///
/// When `length > 0` and `!buf_ptr.is_null()`, `buf_ptr` must be writable for `length` bytes.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` `CBL_READ_VFILE` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn CBL_READ_VFILE(
    heap_id: u32,
    rel_addr: u32,
    length: u32,
    buf_ptr: *mut u8,
) -> i32 {
    // SAFETY: Forwards exact validated pointer/length contract to `CBL_GC_READ_VFILE64`.
    unsafe { CBL_GC_READ_VFILE64(heap_id, u64::from(rel_addr), length, buf_ptr) }
}

/// Closes virtual heap `heap_id` (`CBL_CLOSE_VFILE`), freeing its backing buffer.
///
/// # Arguments
///
/// * `heap_id` - 1-based virtual file heap identifier (`1..=512`).
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` `CBL_CLOSE_VFILE` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn CBL_CLOSE_VFILE(heap_id: u32) -> i32 {
    if !check_vfile_heap_bounds(heap_id) {
        return VFILE_HEAP_OUT_OF_BOUNDS;
    }
    with_fileio_state_mut(|st| st.vfiles.close_vfile(heap_id))
}

/// Returns `true` when `COB_TRACE_IO` or per-file `IO_<NAME>=trace` is active for `conn`.
///
/// # Arguments
///
/// * `conn` - Active or opening [`ManagedConnector`].
pub(super) fn is_connector_trace_enabled(conn: &ManagedConnector) -> bool {
    conn.env_flags().trace_io()
}

/// Appends formatted `COB_TRACE_IO` text to `COB_TRACE_FILE` (or `stderr` when unset).
///
/// # Arguments
///
/// * `ev` - Structured [`IoTraceEvent`] to format and emit.
pub(super) fn emit_io_trace(ev: &IoTraceEvent<'_>) {
    let text = format_io_trace_entry(ev);
    if let Some(trace_path) = RuntimeEnvLookup
        .get_var("COB_TRACE_FILE")
        .map(|s| String::from(s.trim()))
        .filter(|s| !s.is_empty())
        && crate::rt_pal::rt_fs_append(Path::new(&trace_path), text.as_bytes()).is_ok()
    {
        return;
    }
    let _ignored = HostStderrWriter.write_all(text.as_bytes());
    let _ignored = HostStderrWriter.flush();
}

/// Returns whether key `key_idx` (`0 = primary`, `1.. = alternate`) uses alphanumeric collation.
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
/// * `key_idx` - 0-based key slot.
pub(super) fn key_applies_collation(conn: &ManagedConnector, key_idx: u16) -> bool {
    if key_idx == 0 {
        conn.ext.primary_apply_collation
    } else {
        conn.ext
            .alt_apply_collation
            .get(usize::from(key_idx - 1))
            .copied()
            .unwrap_or(true)
    }
}

/// Emits a `COB_TRACE_IO` `OPEN` line when tracing is active on `conn`.
///
/// # Arguments
///
/// * `conn` - Connector that just processed `OPEN`.
/// * `mode` - Requested [`OpenMode`].
/// * `code` - Resulting [`FileStatusCode`].
pub(super) fn maybe_trace_open(conn: &ManagedConnector, mode: OpenMode, code: FileStatusCode) {
    if !is_connector_trace_enabled(conn) {
        return;
    }
    let op_label = match mode {
        OpenMode::Input => "OPEN INPUT",
        OpenMode::Output => "OPEN OUTPUT",
        OpenMode::Io => "OPEN I_O",
        OpenMode::Extend => "OPEN EXTEND",
    };
    emit_io_trace(&IoTraceEvent {
        op_label,
        file_name: &conn.spec.file_name,
        open_target: Some(conn.last_assign_label.as_str()),
        status: code,
        record: None,
        key_info: IoTraceKeyInfo::None,
    });
}

/// Emits a `COB_TRACE_IO` `READ` line (with record and key/slot details) when tracing is active.
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
/// * `read_kind` - `0 = Next`, `1 = Previous`, `2 = Random`.
/// * `key_idx` - 0-based key index.
/// * `explicit_key` - Optional explicit key slice.
/// * `rec_buf` - Destination record buffer.
/// * `rel_info` - `(staged_len, rel_key_in, staged_rel)` tuple.
/// * `code` - Resulting [`FileStatusCode`].
pub(super) fn maybe_trace_read(
    conn: &ManagedConnector,
    read_kind: i32,
    key_idx: u16,
    explicit_key: Option<&[u8]>,
    rec_buf: &[u8],
    rel_info: (i64, i64, i64),
    code: FileStatusCode,
) {
    if !is_connector_trace_enabled(conn) {
        return;
    }
    let (staged_len, rel_key_in, staged_rel) = rel_info;
    let op_label = if read_kind == 2 {
        "READ"
    } else {
        "READ Sequential"
    };
    let record = if is_status_success(code) {
        let len = usize::try_from(staged_len)
            .unwrap_or(rec_buf.len())
            .min(rec_buf.len());
        rec_buf.get(..len)
    } else {
        None
    };
    let extracted_key;
    let key_info = match conn.spec.organization {
        HirFileOrganization::Relative if read_kind == 2 || is_status_success(code) => {
            let slot_val = if staged_rel > 0 {
                staged_rel
            } else {
                rel_key_in.max(0)
            };
            IoTraceKeyInfo::RelativeSlot {
                slot: u64::try_from(slot_val).unwrap_or(0),
                digits: conn.spec.relative_key_digits,
            }
        }
        HirFileOrganization::Indexed if read_kind == 2 => {
            extracted_key = explicit_key
                .map(<[u8]>::to_vec)
                .or_else(|| extract_extfh_key_from_record(conn, key_idx, 0, rec_buf))
                .unwrap_or_default();
            IoTraceKeyInfo::IndexedKey {
                raw: &extracted_key,
                is_numeric: !key_applies_collation(conn, key_idx),
            }
        }
        _ => IoTraceKeyInfo::None,
    };
    emit_io_trace(&IoTraceEvent {
        op_label,
        file_name: &conn.spec.file_name,
        open_target: None,
        status: code,
        record,
        key_info,
    });
}

/// Emits a `COB_TRACE_IO` `WRITE` line when tracing is active on `conn`.
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
/// * `rec_slice` - Written record payload.
/// * `rel_key_in` - Input `RELATIVE KEY` value.
/// * `staged_rel` - Output `RELATIVE KEY` value.
/// * `code` - Resulting [`FileStatusCode`].
pub(super) fn maybe_trace_write(
    conn: &ManagedConnector,
    rec_slice: &[u8],
    rel_key_in: i64,
    staged_rel: i64,
    code: FileStatusCode,
) {
    if !is_connector_trace_enabled(conn) {
        return;
    }
    let key_info = if conn.spec.organization == HirFileOrganization::Relative {
        let slot_val = if staged_rel > 0 {
            staged_rel
        } else {
            rel_key_in.max(0)
        };
        IoTraceKeyInfo::RelativeSlot {
            slot: u64::try_from(slot_val).unwrap_or(0),
            digits: conn.spec.relative_key_digits,
        }
    } else {
        IoTraceKeyInfo::None
    };
    emit_io_trace(&IoTraceEvent {
        op_label: "WRITE",
        file_name: &conn.spec.file_name,
        open_target: None,
        status: code,
        record: Some(rec_slice),
        key_info,
    });
}

/// Emits a `COB_TRACE_IO` `REWRITE` line when tracing is active on `conn`.
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
/// * `rec_slice` - Replacement record payload.
/// * `rel_key_in` - Input `RELATIVE KEY` value.
/// * `code` - Resulting [`FileStatusCode`].
pub(super) fn maybe_trace_rewrite(
    conn: &ManagedConnector,
    rec_slice: &[u8],
    rel_key_in: i64,
    code: FileStatusCode,
) {
    if !is_connector_trace_enabled(conn) {
        return;
    }
    let key_info = if conn.spec.organization == HirFileOrganization::Relative
        && conn.spec.access_mode != HirFileAccessMode::Sequential
    {
        IoTraceKeyInfo::RelativeSlot {
            slot: u64::try_from(rel_key_in.max(0)).unwrap_or(0),
            digits: conn.spec.relative_key_digits,
        }
    } else {
        IoTraceKeyInfo::None
    };
    emit_io_trace(&IoTraceEvent {
        op_label: "REWRITE",
        file_name: &conn.spec.file_name,
        open_target: None,
        status: code,
        record: Some(rec_slice),
        key_info,
    });
}

/// Emits a `COB_TRACE_IO` `DELETE` line when tracing is active on `conn`.
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
/// * `rec_slice` - Current `FD` record buffer.
/// * `rel_key_in` - Input `RELATIVE KEY` value.
/// * `code` - Resulting [`FileStatusCode`].
pub(super) fn maybe_trace_delete(
    conn: &ManagedConnector,
    rec_slice: &[u8],
    rel_key_in: i64,
    code: FileStatusCode,
) {
    if !is_connector_trace_enabled(conn) {
        return;
    }
    let extracted_key;
    let key_info = if conn.spec.organization == HirFileOrganization::Relative
        && conn.spec.access_mode != HirFileAccessMode::Sequential
    {
        IoTraceKeyInfo::RelativeSlot {
            slot: u64::try_from(rel_key_in.max(0)).unwrap_or(0),
            digits: conn.spec.relative_key_digits,
        }
    } else if conn.spec.organization == HirFileOrganization::Indexed
        && conn.spec.access_mode != HirFileAccessMode::Sequential
    {
        extracted_key = extract_extfh_key_from_record(conn, 0, 0, rec_slice).unwrap_or_default();
        IoTraceKeyInfo::IndexedKey {
            raw: &extracted_key,
            is_numeric: !key_applies_collation(conn, 0),
        }
    } else {
        IoTraceKeyInfo::None
    };
    emit_io_trace(&IoTraceEvent {
        op_label: "DELETE",
        file_name: &conn.spec.file_name,
        open_target: None,
        status: code,
        record: None,
        key_info,
    });
}

/// Emits a `COB_TRACE_IO` `START` line when tracing is active on `conn`.
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
/// * `key_idx` - 0-based key index.
/// * `explicit_key` - Optional explicit key prefix.
/// * `key_len` - Explicit key byte length (`0` when full key).
/// * `rec_slice` - Current `FD` record buffer.
/// * `rel_key_in` - Input `RELATIVE KEY` value.
/// * `code` - Resulting [`FileStatusCode`].
pub(super) fn maybe_trace_start(
    conn: &ManagedConnector,
    key_idx: u16,
    explicit_key: Option<&[u8]>,
    key_len: usize,
    rec_slice: &[u8],
    rel_key_in: i64,
    code: FileStatusCode,
) {
    if !is_connector_trace_enabled(conn) {
        return;
    }
    let extracted_key;
    let key_info = match conn.spec.organization {
        HirFileOrganization::Relative => IoTraceKeyInfo::RelativeSlot {
            slot: u64::try_from(rel_key_in.max(0)).unwrap_or(0),
            digits: conn.spec.relative_key_digits,
        },
        HirFileOrganization::Indexed => {
            extracted_key = explicit_key
                .map(<[u8]>::to_vec)
                .or_else(|| {
                    extract_extfh_key_from_record(
                        conn,
                        key_idx,
                        u16::try_from(key_len).unwrap_or(0),
                        rec_slice,
                    )
                })
                .unwrap_or_default();
            IoTraceKeyInfo::IndexedKey {
                raw: &extracted_key,
                is_numeric: !key_applies_collation(conn, key_idx),
            }
        }
        _ => IoTraceKeyInfo::None,
    };
    emit_io_trace(&IoTraceEvent {
        op_label: "START",
        file_name: &conn.spec.file_name,
        open_target: None,
        status: code,
        record: None,
        key_info,
    });
}

/// Reads argument `idx` from a `(argc, argv)` dynamic `CALL` thunk frame, returning `0` when absent.
///
/// # Arguments
///
/// * `param_count` - Argument count.
/// * `param_words` - Unpacked `u64` argument word buffer.
/// * `idx` - 0-based argument slot.
///
/// # Safety
///
/// When `param_words` is non-null and `param_count > 0`, `param_words` must be readable for `param_count` `u64` words.
#[expect(
    unsafe_code,
    reason = "Reads bounds-checked `u64` argument word from `CobolThunkFn` frame."
)]
pub(super) unsafe fn thunk_arg_word(param_count: i32, param_words: *const u64, idx: usize) -> u64 {
    let count = usize::try_from(param_count).unwrap_or(0);
    if param_words.is_null() || idx >= count {
        0
    } else {
        // SAFETY: `idx < count` and caller guarantees `param_words` spans `count` words.
        unsafe { *param_words.add(idx) }
    }
}

/// Converts a 64-bit thunk word into a target-width `usize` address (`0` on out-of-range overflow).
///
/// # Arguments
///
/// * `word` - 64-bit `CobolThunkFn` argument word.
#[must_use]
pub(super) fn thunk_word_to_addr(word: u64) -> usize {
    usize::try_from(word).unwrap_or(0)
}

/// Zero-arg fallback C function pointer for [`coblang_dynload::ResolvedEntrySymbol::from_thunk`].
pub(super) const extern "C" fn zero_arg_noop() -> i32 {
    0
}

/// Dynamic `CALL "CBL_OC_COMMIT"` thunk.
///
/// # Arguments
///
/// * `_param_count` - Unused parameter count.
/// * `_param_words` - Unused parameter array.
///
/// # Safety
///
/// Conforms to `CobolThunkFn`; ignores `_param_words`.
#[expect(unsafe_code, reason = "Conforms to `CobolThunkFn` signature.")]
pub(super) unsafe extern "C" fn thunk_cbl_oc_commit(
    _param_count: i32,
    _param_words: *const u64,
) -> i64 {
    i64::from(CBL_OC_COMMIT())
}

/// Dynamic `CALL "CBL_OC_ROLLBACK"` thunk.
///
/// # Arguments
///
/// * `_param_count` - Unused parameter count.
/// * `_param_words` - Unused parameter array.
///
/// # Safety
///
/// Conforms to `CobolThunkFn`; ignores `_param_words`.
#[expect(unsafe_code, reason = "Conforms to `CobolThunkFn` signature.")]
pub(super) unsafe extern "C" fn thunk_cbl_oc_rollback(
    _param_count: i32,
    _param_words: *const u64,
) -> i64 {
    i64::from(CBL_OC_ROLLBACK())
}

/// Dynamic `CALL "EXTFH"` thunk forwarding `(opcode_ptr, fcd_ptr)` to [`EXTFH`].
///
/// # Arguments
///
/// * `param_count` - Argument count.
/// * `param_words` - Argument pointer words.
///
/// # Safety
///
/// When `param_count > 0` and `!param_words.is_null()`, `param_words` must reference `param_count`
/// `u64` words carrying valid `EXTFH` `(opcode_ptr, fcd_ptr)` addresses.
#[expect(
    unsafe_code,
    reason = "Forwards dynamic `CALL \"EXTFH\"` pointers to `EXTFH`."
)]
pub(super) unsafe extern "C" fn thunk_extfh(param_count: i32, param_words: *const u64) -> i64 {
    // SAFETY: `param_words` is unpacked by `coblang_rt_call_invoke` from caller `USING` descriptors.
    unsafe {
        let op_ptr = core::ptr::with_exposed_provenance::<u8>(thunk_word_to_addr(thunk_arg_word(
            param_count,
            param_words,
            0,
        )));
        let fcd_ptr = core::ptr::with_exposed_provenance_mut::<u8>(thunk_word_to_addr(
            thunk_arg_word(param_count, param_words, 1),
        ));
        i64::from(EXTFH(op_ptr, fcd_ptr))
    }
}

/// Dynamic `CALL "CBL_OPEN_VFILE"` thunk.
///
/// # Arguments
///
/// * `param_count` - Argument count.
/// * `param_words` - Argument pointer words.
///
/// # Safety
///
/// `param_words` must reference `param_count` `u64` words compatible with [`CBL_OPEN_VFILE`].
#[expect(
    unsafe_code,
    reason = "Forwards dynamic `CALL \"CBL_OPEN_VFILE\"` pointers."
)]
pub(super) unsafe extern "C" fn thunk_cbl_open_vfile(
    param_count: i32,
    param_words: *const u64,
) -> i64 {
    // SAFETY: `param_words` holds caller `BY REFERENCE` pointers.
    unsafe {
        let hid_ptr = core::ptr::with_exposed_provenance_mut::<u16>(thunk_word_to_addr(
            thunk_arg_word(param_count, param_words, 0),
        ));
        let st_ptr = core::ptr::with_exposed_provenance_mut::<u8>(thunk_word_to_addr(
            thunk_arg_word(param_count, param_words, 1),
        ));
        i64::from(CBL_OPEN_VFILE(hid_ptr, st_ptr))
    }
}

/// Extracts the low 32-bit unsigned scalar from a 64-bit dynamic-call argument word.
///
/// # Arguments
///
/// * `word` - 64-bit dynamic-call argument word.
#[must_use]
const fn low_u32_word(word: u64) -> u32 {
    let [b0, b1, b2, b3, ..] = word.to_le_bytes();
    u32::from_le_bytes([b0, b1, b2, b3])
}

/// Dynamic `CALL "CBL_WRITE_VFILE"` thunk.
///
/// # Arguments
///
/// * `param_count` - Argument count.
/// * `param_words` - Argument words (`heap_id`, `rel_addr`, `length`, `buf_ptr`).
///
/// # Safety
///
/// `param_words` must reference `param_count` `u64` words compatible with [`CBL_WRITE_VFILE`].
#[expect(
    unsafe_code,
    reason = "Forwards dynamic `CALL \"CBL_WRITE_VFILE\"` arguments."
)]
pub(super) unsafe extern "C" fn thunk_cbl_write_vfile(
    param_count: i32,
    param_words: *const u64,
) -> i64 {
    // SAFETY: `param_words` holds `BY VALUE` scalars and `BY REFERENCE` buffer pointer.
    unsafe {
        let hid = low_u32_word(thunk_arg_word(param_count, param_words, 0));
        let rel = low_u32_word(thunk_arg_word(param_count, param_words, 1));
        let len = low_u32_word(thunk_arg_word(param_count, param_words, 2));
        let buf = core::ptr::with_exposed_provenance::<u8>(thunk_word_to_addr(thunk_arg_word(
            param_count,
            param_words,
            3,
        )));
        i64::from(CBL_WRITE_VFILE(hid, rel, len, buf))
    }
}

/// Dynamic `CALL "CBL_READ_VFILE"` thunk.
///
/// # Arguments
///
/// * `param_count` - Argument count.
/// * `param_words` - Argument words (`heap_id`, `rel_addr`, `length`, `buf_ptr`).
///
/// # Safety
///
/// `param_words` must reference `param_count` `u64` words compatible with [`CBL_READ_VFILE`].
#[expect(
    unsafe_code,
    reason = "Forwards dynamic `CALL \"CBL_READ_VFILE\"` arguments."
)]
pub(super) unsafe extern "C" fn thunk_cbl_read_vfile(
    param_count: i32,
    param_words: *const u64,
) -> i64 {
    // SAFETY: `param_words` holds `BY VALUE` scalars and `BY REFERENCE` buffer pointer.
    unsafe {
        let hid = low_u32_word(thunk_arg_word(param_count, param_words, 0));
        let rel = low_u32_word(thunk_arg_word(param_count, param_words, 1));
        let len = low_u32_word(thunk_arg_word(param_count, param_words, 2));
        let buf = core::ptr::with_exposed_provenance_mut::<u8>(thunk_word_to_addr(thunk_arg_word(
            param_count,
            param_words,
            3,
        )));
        i64::from(CBL_READ_VFILE(hid, rel, len, buf))
    }
}

/// Dynamic `CALL "CBL_CLOSE_VFILE"` thunk.
///
/// # Arguments
///
/// * `param_count` - Argument count.
/// * `param_words` - Argument words (`heap_id`).
///
/// # Safety
///
/// `param_words` must reference `param_count` `u64` words compatible with [`CBL_CLOSE_VFILE`].
#[expect(
    unsafe_code,
    reason = "Reads `heap_id` word for `CALL \"CBL_CLOSE_VFILE\"`."
)]
pub(super) unsafe extern "C" fn thunk_cbl_close_vfile(
    param_count: i32,
    param_words: *const u64,
) -> i64 {
    // SAFETY: `param_words` holds `BY VALUE` scalar `heap_id`.
    let word = unsafe { thunk_arg_word(param_count, param_words, 0) };
    let hid = low_u32_word(word);
    i64::from(CBL_CLOSE_VFILE(hid))
}

/// Dynamic `CALL "CBL_GC_WRITE_VFILE64"` thunk.
///
/// # Arguments
///
/// * `param_count` - Argument count.
/// * `param_words` - Argument words (`heap_id`, `rel_addr`, `length`, `buf_ptr`).
///
/// # Safety
///
/// `param_words` must reference `param_count` `u64` words compatible with [`CBL_GC_WRITE_VFILE64`].
#[expect(
    unsafe_code,
    reason = "Forwards dynamic `CALL \"CBL_GC_WRITE_VFILE64\"` arguments."
)]
pub(super) unsafe extern "C" fn thunk_cbl_gc_write_vfile64(
    param_count: i32,
    param_words: *const u64,
) -> i64 {
    // SAFETY: `param_words` holds `BY VALUE` scalars and `BY REFERENCE` buffer pointer.
    unsafe {
        let hid = low_u32_word(thunk_arg_word(param_count, param_words, 0));
        let rel = thunk_arg_word(param_count, param_words, 1);
        let len = low_u32_word(thunk_arg_word(param_count, param_words, 2));
        let buf = core::ptr::with_exposed_provenance::<u8>(thunk_word_to_addr(thunk_arg_word(
            param_count,
            param_words,
            3,
        )));
        i64::from(CBL_GC_WRITE_VFILE64(hid, rel, len, buf))
    }
}

/// Dynamic `CALL "CBL_GC_READ_VFILE64"` thunk.
///
/// # Arguments
///
/// * `param_count` - Argument count.
/// * `param_words` - Argument words (`heap_id`, `rel_addr`, `length`, `buf_ptr`).
///
/// # Safety
///
/// `param_words` must reference `param_count` `u64` words compatible with [`CBL_GC_READ_VFILE64`].
#[expect(
    unsafe_code,
    reason = "Forwards dynamic `CALL \"CBL_GC_READ_VFILE64\"` arguments."
)]
pub(super) unsafe extern "C" fn thunk_cbl_gc_read_vfile64(
    param_count: i32,
    param_words: *const u64,
) -> i64 {
    // SAFETY: `param_words` holds `BY VALUE` scalars and `BY REFERENCE` buffer pointer.
    unsafe {
        let hid = low_u32_word(thunk_arg_word(param_count, param_words, 0));
        let rel = thunk_arg_word(param_count, param_words, 1);
        let len = low_u32_word(thunk_arg_word(param_count, param_words, 2));
        let buf = core::ptr::with_exposed_provenance_mut::<u8>(thunk_word_to_addr(thunk_arg_word(
            param_count,
            param_words,
            3,
        )));
        i64::from(CBL_GC_READ_VFILE64(hid, rel, len, buf))
    }
}

/// Fast-path zero-allocation dispatcher for `CBL_*_VFILE*` virtual-memory heap file built-ins
/// invoked from `coblang_rt_call_invoke`, preserving 64-bit `u64` offsets on 32-bit targets.
///
/// # Arguments
///
/// * `name` - Trimmed COBOL `CALL` target identifier.
/// * `c_arg_words` - Unpacked `u64` scalar/pointer call words.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards unpacked `coblang_rt_call_invoke` `u64` slice to VFILE `CobolThunkFn` entrypoints."
)]
pub fn try_dispatch_vfile_from_call_invoke(name: &str, c_arg_words: &[u64]) -> Option<i32> {
    let argc = i32::try_from(c_arg_words.len()).unwrap_or(0);
    let words_ptr = c_arg_words.as_ptr();
    // SAFETY: `words_ptr` spans `argc` words unpacked from caller `USING` descriptors.
    let rc64 = unsafe {
        if name.eq_ignore_ascii_case("CBL_WRITE_VFILE") {
            thunk_cbl_write_vfile(argc, words_ptr)
        } else if name.eq_ignore_ascii_case("CBL_READ_VFILE") {
            thunk_cbl_read_vfile(argc, words_ptr)
        } else if name.eq_ignore_ascii_case("CBL_GC_WRITE_VFILE64") {
            thunk_cbl_gc_write_vfile64(argc, words_ptr)
        } else if name.eq_ignore_ascii_case("CBL_GC_READ_VFILE64") {
            thunk_cbl_gc_read_vfile64(argc, words_ptr)
        } else if name.eq_ignore_ascii_case("CBL_OPEN_VFILE") {
            thunk_cbl_open_vfile(argc, words_ptr)
        } else if name.eq_ignore_ascii_case("CBL_CLOSE_VFILE") {
            thunk_cbl_close_vfile(argc, words_ptr)
        } else {
            return None;
        }
    };
    let [b0, b1, b2, b3, ..] = rc64.to_le_bytes();
    Some(i32::from_le_bytes([b0, b1, b2, b3]))
}
