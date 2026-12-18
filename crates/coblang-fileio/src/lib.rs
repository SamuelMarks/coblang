//! Pure-Rust COBOL `SEQUENTIAL`, `LINE SEQUENTIAL`, and `RELATIVE` file I/O engines,
//! `ASSIGN TO` path resolver, `LINAGE` pagination engine, and exhaustive 28-code `FILE STATUS`
//! transition state machine (`Milestone M14`).

/// `ASSIGN TO` path and environment resolver (`DD_<NAME>`, `dd_<name>`, `<NAME>`,
///
/// `COB_FILE_PATH`).
pub mod assign;
/// Clean-room `EXTFH` `FCD2`/`FCD3` codecs, KDB key-definition parser,
///
/// and `xfhfcd` copybooks.
pub mod extfh;
/// `LINAGE` logical page dimensions, `LINAGE-COUNTER`,
///
/// and `AT END-OF-PAGE` pagination state.
pub mod linage;
/// `ORGANIZATION IS LINE SEQUENTIAL` text-line file engine (`LF`/`CRLF`, `COB_LS_FIXED`,
///
/// `COB_LS_NULLS`).
pub mod line_sequential;
/// `ORGANIZATION IS RELATIVE` 1-based slot-addressed file engine (`SEQUENTIAL`/`RANDOM`/`DYNAMIC`,
///
/// `START`).
pub mod relative;
/// `ORGANIZATION IS SEQUENTIAL` binary fixed/varying file engine (`ADVANCING`, `REWRITE`,
///
/// `LINAGE`).
pub mod sequential;
/// Exhaustive 28-code `FileStatusCode` transition table, connector state machine,
///
/// and post-I/O dispatcher.
pub mod status;
/// Pluggable random-access storage traits (`OsFileSystem`,
///
/// `InMemoryFileSystem`) and `FileLockRegistry`.
pub mod storage;
/// Strongly-typed file organizations, access/open/close modes, record layouts,
///
/// and 1-based slot keys.
pub mod types;
/// Pure-Rust virtual-memory heap file engine (`CBL_OPEN_VFILE`, `CBL_WRITE_VFILE`, `CBL_READ_VFILE`,
///
/// `CBL_CLOSE_VFILE`).
pub mod vfile;
/// Thread-safe 4096-byte paged in-memory virtual file system (`VirtualFsBackend`,
///
/// `MemoryVfs`) for WebAssembly.
pub mod vfs;

pub use assign::{
    AdvancingDeclaration, AssignPrefixPolicy, AssignResolutionConfig, AssignResolutionOrigin,
    AssignSource, EnvLookup, IoFileFormatOverride, LineSequentialEnvOptions, LiteralEnvPolicy,
    MapEnv, PipeDirection, ProcessEnv, ResolvedAssign, ResolvedAssignTarget, StandardDevice,
    env_flag_disabled, env_flag_enabled, is_null_device_path, map_cobol_filename,
    parse_io_file_override, parse_io_file_override_str, resolve_assign_target,
    resolve_cob_file_path_with_probe, split_cob_file_path_entries, split_concatenated_paths,
};
pub use coblang_common::{FileConnectorId, FileStatusCode, FileStatusKind};
pub use extfh::{
    DecodedFcd, ExtfhOp, FCD_OPEN_CLOSED, FCD_OTHER_EXTERNAL_NAME, FCD_OTHER_OPTIONAL,
    FCD2_64_BYTE_LEN, FCD2_BYTE_LEN, FCD3_32_BYTE_LEN, FCD3_BYTE_LEN, FcdVersion, IoTraceEvent,
    IoTraceKeyInfo, KdbComponent, KdbKeyEntry, XFHFCD_CPY, XFHFCD3_CPY,
    active_target_fcd3_byte_len, encode_kdb_block, fcd3_pointer_slot_offset, format_io_trace_entry,
    parse_kdb_block, write_fcd3_pointer_slot,
};
pub use linage::{LinagePaginationState, LinageParams, LinageWriteResult};
pub use line_sequential::{
    LineReadBuffer, LineReadIntoOutcome, LineReadOutcome, LineSequentialConfig,
    LineSequentialFileEngine,
};
pub use relative::{
    RelativeFileConfig, RelativeFileEngine, RelativeReadOutcome, RelativeRollbackTarget,
    RelativeSlotJournal, RelativeWriteOutcome,
};
pub use sequential::{
    FixedAlignmentPolicy, SequentialFileConfig, SequentialFileEngine, SequentialReadOutcome,
    SequentialWriteOutcome,
};
pub use status::{
    CloseTransitionOutcome, ConnectorLifecycle, ConnectorStateMachine, DeclarativePresence,
    InlineClausePresence, IoErrorContext, IoExceptionClass, MutationPrecheckOutcome,
    PostIoDispatch, PrecheckOutcome, PriorReadRecord, SequentialCursorState, StatusCategory,
    StatusClausePresence, StatusDescriptor, VerbHandlerConfig, classify_io_error,
    classify_storage_error, make_status_code, map_cobol74_file_status, resolve_post_io_action,
    status_descriptor, write_status_bytes,
};
pub use storage::{
    BackendWriteBuffering, FileLockRegistry, FilePresence, InMemoryFileSystem,
    InMemoryRecordLockPort, InMemoryStream, LockOutcome, OsFileSystem, OsRecordLockPort,
    RandomAccessStream, RecordLockAttempt, RecordLockKind, SlabWriteBuffer, StorageBackend,
    StorageOpenRequest, ntfs_cache_flags_for_request, win32_share_mode_for_sharing,
};
pub use types::{
    ASCII_CR, ASCII_FF, ASCII_LF, ASCII_NUL, AccessMode, AdvancingPhase, AdvancingSpec,
    CloseDisposition, ControlCharValidationPolicy, DeleteFileMissingPolicy, FileOptionality,
    FileOrganization, LineSequentialIoPolicy, LineSplitPolicy, LineTerminator, LockMode,
    LockSharingMode, NullEscapePolicy, OpenMode, PageOverflowOutcome, ReadDirection,
    ReadLockPolicy, RecordByteLen, RecordLayout, ReelMediumKind, RelativeSlotKey,
    SequentialAdvancingMode, StartRelation, TabHandlingPolicy, TrailingSpacePolicy,
    VaryingHeaderFormat, WriteSlabPolicy,
};
pub use vfile::{
    MAX_VFILE_BYTES, MAX_VFILE_HEAPS, VFILE_HEAP_OUT_OF_BOUNDS, VFILE_MAX_HEAPS_EXCEEDED, VFILE_OK,
    VFILE_OUT_OF_DATA_RANGE, VfileOpenResult, VirtualFileRegistry,
};
pub use vfs::{
    HostFsDelegate, MemoryVfs, MemoryVfsStream, VFS_PAGE_BYTES, VirtualFsBackend,
    global_memory_vfs, normalize_vfs_path,
};
