//! Milestones M14 (`SEQUENTIAL`, `LINE SEQUENTIAL`, `RELATIVE`) and M15 (`INDEXED` ISAM)
//! HIR-to-`cobol` MLIR lowering, `LINAGE`/`RELATIVE KEY`/`DEPENDING ON` register sync,
//! and post-I/O `DECLARATIVES` dispatch.

#![forbid(unsafe_code)]

/// Submodule `connector_handles` of `lower_m14`.
pub mod connector_handles;
/// Submodule `file_verbs` of `lower_m14`.
pub mod file_verbs;
/// Submodule `sort_merge_ops` of `lower_m14`.
pub mod sort_merge_ops;

use coblang_common::{FileConnectorId, SourceSpan};
use coblang_hir::{
    HirCloseDisposition, HirFileDeclSet, HirFileRetrySpec, HirOpenMode, HirOpenOption, HirStmt,
};
use melior::ir::Value;

pub(crate) use self::connector_handles::{
    emit_single_file_close, emit_single_file_open, lower_file_close, lower_file_delete,
    lower_file_delete_physical, lower_file_open, lower_file_read, lower_file_rewrite,
    lower_file_write,
};
pub(crate) use self::file_verbs::{
    emit_connector_handles, emit_file_fh_reg_ptr, emit_post_io_dispatch, eval_active_write_len,
    lower_file_start, lower_file_unlock, simple_item_place, sync_connector_registers,
};
#[cfg(test)]
use self::sort_merge_ops::encode_read_lock;
pub(crate) use self::sort_merge_ops::{
    emit_dynamic_assign_slice, emit_eq_i32, emit_null_ptr, encode_decl_mask, eval_rel_key_i64,
    prog_has_runtime_location_tracking,
};

/// Bit `0` of `inline_flags` (`INLINE_FLAG_HAS_ON` in `fileio_abi`).
pub(crate) const ABI_INLINE_HAS_ON: i32 = 1 << 0;

/// Bit `1` of `inline_flags` (`INLINE_FLAG_HAS_NOT_ON` in `fileio_abi`).
pub(crate) const ABI_INLINE_HAS_NOT_ON: i32 = 1 << 1;

/// Sync flag bit `0`: copy `coblang_rt_file_last_rec_len()` into `fc.depending_on_item`.
const SYNC_REC_LEN: u8 = 1 << 0;

/// Sync flag bit `1`: copy `coblang_rt_file_last_rel_key()` into `fc.relative_key_item`.
const SYNC_REL_KEY: u8 = 1 << 1;

/// Sync flag bit `2`: copy `coblang_rt_file_last_linage_counter()` into `linage.counter_item`.
const SYNC_LINAGE: u8 = 1 << 2;

/// Resolved SSA handles `(spec_ptr, spec_len, rec_ptr, rec_max_len, status_ptr)` for a connector.
pub(crate) struct ConnectorSsaHandles<'ctx, 'b> {
    /// Read-only `FileConnectorWireSpec` pointer.
    pub(crate) spec_ptr: Value<'ctx, 'b>,
    /// Byte length of `spec_ptr`.
    pub(crate) spec_len: Value<'ctx, 'b>,
    /// Mutable `FD` / `SD` record area base pointer.
    pub(crate) rec_ptr: Value<'ctx, 'b>,
    /// Maximum record byte size (`i64`).
    pub(crate) rec_max_len: Value<'ctx, 'b>,
    /// Optional 2-byte `FILE STATUS` pointer (null when undeclared).
    pub(crate) status_ptr: Value<'ctx, 'b>,
}

/// Descriptor for a single connector `OPEN` operation and post-I/O dispatch.
pub(crate) struct SingleFileOpenReq<'a> {
    /// Target `FileConnectorId`.
    pub(crate) fc_id: FileConnectorId,
    /// Requested `HirOpenMode`.
    pub(crate) mode: HirOpenMode,
    /// Entry `HirOpenOption`.
    pub(crate) option: HirOpenOption,
    /// Retry specification (`HirFileRetrySpec::None` when unspecified).
    pub(crate) retry: HirFileRetrySpec,
    /// Candidate `DECLARATIVES` bindings.
    pub(crate) decls: &'a HirFileDeclSet,
    /// Enclosing statement `SourceSpan`.
    pub(crate) span: SourceSpan,
}

/// Descriptor for a single connector `CLOSE` operation and post-I/O dispatch.
pub(crate) struct SingleFileCloseReq<'a> {
    /// Target `FileConnectorId`.
    pub(crate) fc_id: FileConnectorId,
    /// Close disposition.
    pub(crate) disp: HirCloseDisposition,
    /// Candidate `DECLARATIVES` bindings.
    pub(crate) decls: &'a HirFileDeclSet,
    /// Enclosing statement `SourceSpan`.
    pub(crate) span: SourceSpan,
}

/// Inline statement branches and candidate `DECLARATIVES` for post-I/O control-flow dispatch.
pub(crate) struct PostIoHandlers<'a> {
    /// Post-`READ INTO` move statements executed on non-error completion.
    pub(crate) into_moves: &'a [HirStmt],
    /// Inline `AT END` / `INVALID KEY` / `AT END-OF-PAGE` statements.
    pub(crate) on_stmts: &'a [HirStmt],
    /// Inline `NOT AT END` / `NOT INVALID KEY` / `NOT AT END-OF-PAGE` statements.
    pub(crate) not_on_stmts: &'a [HirStmt],
    /// Candidate 5-slot `HirFileDeclSet` declaratives.
    pub(crate) decls: &'a HirFileDeclSet,
}

/// Resolved `(read_kind, key_idx, key_ptr, key_len)` operands for `RtDispatchTarget::FileRead`.
struct ReadModeOperands<'ctx, 'b> {
    /// ABI read kind (`0` = `NEXT`, `1` = `PREVIOUS`, `2` = random).
    read_kind: i32,
    /// Key index (`0` = primary key, `>= 1` = alternate key).
    key_idx: i32,
    /// Key buffer pointer (`null` for sequential or implicit key).
    key_ptr: Value<'ctx, 'b>,
    /// Key byte length (`0` for sequential or implicit key).
    key_len: Value<'ctx, 'b>,
}

/// Unit tests for `lower_m14`.
#[cfg(test)]
mod tests;
