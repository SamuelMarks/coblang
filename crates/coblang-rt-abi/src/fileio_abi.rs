//! Audited clean-room C-ABI entrypoints for Milestones M14 (`SEQUENTIAL`, `LINE SEQUENTIAL`, `RELATIVE`)
//! and M15 (`INDEXED` ISAM), including `LINAGE`, `DELETE FILE`, OS `flock` sharing, shell pipes,
//! `SUPPRESS WHEN`, `FILE STATUS`, and post-I/O `DECLARATIVES` dispatch.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::os::fd::AsRawFd as _;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use coblang_common::{DigitCount, FileConnectorId, FileStatusCode, FileStatusKind, Result};
use coblang_fileio::{
    AccessMode, AdvancingPhase, AdvancingSpec, AssignResolutionConfig, AssignResolutionOrigin,
    AssignSource, CloseDisposition, DeclarativePresence, DeleteFileMissingPolicy, EnvLookup,
    FileLockRegistry, FileOptionality, InlineClausePresence, IoFileFormatOverride, LinageParams,
    LineSequentialConfig, LineSequentialEnvOptions, LineSequentialFileEngine,
    LineSequentialIoPolicy, LineSplitPolicy, LiteralEnvPolicy, LockMode, OpenMode,
    PageOverflowOutcome, PipeDirection, PostIoDispatch, ReadDirection, ReadLockPolicy,
    RecordByteLen, RecordLayout, RelativeFileConfig, RelativeFileEngine, RelativeSlotKey,
    ResolvedAssignTarget, SequentialFileConfig, SequentialFileEngine, StandardDevice,
    StartRelation, StatusClausePresence, VaryingHeaderFormat, VerbHandlerConfig, env_flag_disabled,
    env_flag_enabled, make_status_code, parse_io_file_override, resolve_assign_target,
    resolve_cob_file_path_with_probe, resolve_post_io_action, split_concatenated_paths,
    write_status_bytes,
};
use coblang_hir::{
    HirAltKeySuppression, HirDuplicateKeyPolicy, HirFileAccessMode, HirFileLockMode,
    HirFileOptionality, HirFileOrganization, HirFileSharingMode, HirKeySegment,
    HirPrintAdvancingMode, HirRecordFormat,
};
use coblang_isam::{
    CloseDisposition as IsamCloseDisposition, CollatingId, CollatingSequence, DuplicateKeyPolicy,
    FileOptionality as IsamFileOptionality, IsamAccessMode, IsamFile, IsamOpenMode, IsamSchema,
    KeyIndexId, KeySegmentSpec, KeySpec, KeySuppression, RecordBounds,
    StartRelation as IsamStartRelation,
};
use coblang_rt_core::{
    fileio_wire::{
        DECL_MASK_EXTEND, DECL_MASK_FILE, DECL_MASK_INPUT, DECL_MASK_IO, DECL_MASK_OUTPUT,
        DynamicAssignStorageKind, FileConnectorWireExt, FileConnectorWireSpec, FileDialectProfile,
        POST_IO_CONTINUE, POST_IO_FATAL_ABORT, POST_IO_FIRE_AT_END, POST_IO_FIRE_AT_EOP,
        POST_IO_FIRE_INVALID_KEY, POST_IO_FIRE_NOT_AT_END, POST_IO_FIRE_NOT_AT_EOP,
        POST_IO_FIRE_NOT_INVALID_KEY, POST_IO_INVOKE_DECL_EXTEND, POST_IO_INVOKE_DECL_FILE,
        POST_IO_INVOKE_DECL_INPUT, POST_IO_INVOKE_DECL_IO, POST_IO_INVOKE_DECL_OUTPUT,
        WireAssignKind, WireConnectorIdentity, decode_file_connector_spec,
        decode_file_connector_spec_with_ext,
    },
    with_global_runtime,
};

use crate::field_abi::read_raw_slice;

/// Bit `0` of `inline_flags`: statement has an inline `ON` (`AT END` / `INVALID KEY` / `AT EOP` / `ON EXCEPTION`) body.
pub const INLINE_FLAG_HAS_ON: i32 = 1 << 0;
/// Bit `1` of `inline_flags`: statement has an inline `NOT ON` body.
pub const INLINE_FLAG_HAS_NOT_ON: i32 = 1 << 1;

/// Monotonic nonce for temporary pipe staging files and synthetic connector handles.
static NEXT_PIPE_NONCE: AtomicU64 = AtomicU64::new(1);

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "Audited POSIX flock binding from system libc for cross-process file sharing (status 61)."
)]
unsafe extern "C" {
    /// Applies or removes an advisory lock on open file descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open POSIX file descriptor.
    /// * `operation` - `LOCK_SH`, `LOCK_EX`, `LOCK_UN`, optionally OR'd with `LOCK_NB`.
    fn flock(fd: core::ffi::c_int, operation: core::ffi::c_int) -> core::ffi::c_int;
}

/// POSIX `flock` shared lock constant (`1`).
const FLOCK_SH_NB: core::ffi::c_int = 1 | 4;
/// POSIX `flock` exclusive lock constant (`2 | 4`).
const FLOCK_EX_NB: core::ffi::c_int = 2 | 4;
/// POSIX `flock` unlock constant (`8`).
const FLOCK_UN: core::ffi::c_int = 8;

/// Environment lookup adapter consulting `coblang-rt-core` `SET ENVIRONMENT` overrides before `std::env`.
struct RuntimeEnvLookup;

impl EnvLookup for RuntimeEnvLookup {
    /// Looks up `key` against active `SET ENVIRONMENT` overrides before falling back to `std::env::var`.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable name.
    fn get_var(&self, key: &str) -> Option<String> {
        with_global_runtime(|rt| rt.lookup_env(key))
    }
}

/// Pending pipe or standard-stream attachment associated with a sequential connector.
#[derive(Debug)]
enum PipeAttachment {
    /// Input pipe materialized into `temp_path` (removed on `CLOSE`).
    InputTemp {
        /// Temporary file holding captured command stdout.
        temp_path: PathBuf,
    },
    /// Live output pipe streaming newly written bytes from `temp_path` into `child`'s stdin.
    OutputCommand {
        /// Temporary file holding written lines.
        temp_path: PathBuf,
        /// Live spawned subprocess (`sh -c command`).
        child: Child,
        /// Byte offset in `temp_path` already forwarded to `child.stdin`.
        forwarded_bytes: usize,
    },
    /// Live bidirectional pipe (`| cmd` with `OPEN I-O`) streaming writes to `child.stdin` and reading lines from `reader`.
    BidirectionalCommand {
        /// Temporary file holding written lines.
        temp_path: PathBuf,
        /// Live spawned subprocess (`sh -c command`).
        child: Child,
        /// Buffered reader over `child`'s stdout.
        reader: BufReader<ChildStdout>,
        /// Byte offset in `temp_path` already forwarded to `child.stdin`.
        forwarded_bytes: usize,
    },
    /// Standard stream (`DISPLAY`/`STDOUT`, `SYSERR`/`STDERR`, or `KEYBOARD`/`STDIN`).
    StandardStream {
        /// Temporary staging file formatted by `Sequential` / `LineSequential` engine.
        temp_path: PathBuf,
        /// Target standard stream (`DisplayStdout`, `SyserrStderr`, or `KeyboardStdin`).
        device: StandardDevice,
        /// Byte offset in `temp_path` already written to the standard stream.
        forwarded_bytes: usize,
    },
}

/// Underlying engine variant for a runtime file connector.
enum ConnectorEngine {
    /// `ORGANIZATION IS SEQUENTIAL`.
    Sequential(SequentialFileEngine),
    /// `ORGANIZATION IS LINE SEQUENTIAL`.
    LineSequential(LineSequentialFileEngine),
    /// `ORGANIZATION IS RELATIVE`.
    Relative(RelativeFileEngine),
    /// `ORGANIZATION IS INDEXED` (`coblang-isam` B+Tree).
    Indexed(Box<IsamRuntimeAdapter>),
}

/// Wrapper around [`IsamFile`] adding dynamic path re-binding and open-mode tracking.
struct IsamRuntimeAdapter {
    /// Parsed `IsamSchema` including per-key collation and sparse `SUPPRESS WHEN` rules.
    schema: IsamSchema,
    /// Declared [`IsamAccessMode`].
    access_mode: IsamAccessMode,
    /// Declared [`IsamFileOptionality`].
    optionality: IsamFileOptionality,
    /// Active [`IsamFile`] instance (bound to `bound_path`).
    file: IsamFile,
    /// Path bound to `self.file`.
    bound_path: PathBuf,
    /// Currently open [`OpenMode`] (`None` when closed).
    open_mode: Option<OpenMode>,
    /// Whether `CLOSE ... WITH LOCK` has permanently locked this connector (`"38"`).
    closed_with_lock: bool,
    /// Active Key of Reference (`0` = primary, `1..` = alternate).
    active_kor: u16,
    /// Last recorded [`FileStatusCode`].
    last_status: FileStatusCode,
}

/// Complete live runtime state of one COBOL file connector.
struct ManagedConnector {
    /// Monotonic connector handle used by [`FileLockRegistry`].
    lock_id: FileConnectorId,
    /// Decoded wire schema.
    spec: FileConnectorWireSpec,
    /// Extended dialect/key/dynamic-assign metadata.
    ext: FileConnectorWireExt,
    /// Concrete storage engine.
    engine: ConnectorEngine,
    /// Currently active [`OpenMode`] (`None` when closed).
    active_mode: Option<OpenMode>,
    /// Last resolved filesystem path (for `UNLOCK` / lock cleanup).
    active_path: Option<PathBuf>,
    /// Unquoted resolved `ASSIGN` filename for `implicit CLOSE` warnings.
    last_assign_label: String,
    /// Quoted `ASSIGN` display expression (`'path'` or `'var' => mapped`) for fatal error lines.
    last_assign_display: String,
    /// Optional pre-fatal `libcob` warning/error prefix line.
    pending_diag_note: Option<String>,
    /// Held advisory OS lock file handle (released on `CLOSE`).
    os_lock_file: Option<File>,
    /// Optional shell-pipe or standard-stream attachment.
    pipe: Option<PipeAttachment>,
    /// Whether `CLOSE ... WITH LOCK` has permanently locked this connector (`"38"`).
    closed_with_lock: bool,
    /// Most recent 2-byte [`FileStatusCode`] produced on this connector.
    last_code: FileStatusCode,
}

/// Detailed fatal file error payload captured for [`coblang_rt_file_fatal_abort`].
struct FatalFileError {
    /// Logical COBOL file connector name.
    file_name: String,
    /// 2-byte [`FileStatusCode`].
    code: FileStatusCode,
    /// Resolved or attempted `ASSIGN` target label (`""`, `"unset"`, or path).
    assign_label: String,
    /// Active COBOL verb (`"OPEN"`, `"READ"`, etc.) when runtime location tracking is enabled.
    verb_name: String,
    /// Optional extra diagnostic line emitted prior to the fatal file error line.
    extra_line: Option<String>,
}

/// Per-thread File I/O runtime table, staging registers, and declarative re-entrancy set.
struct FileIoThreadState {
    /// Shared intra-process lock registry.
    locks: FileLockRegistry,
    /// Next monotonic `FileConnectorId` assigned to newly registered connectors.
    next_id: u32,
    /// Registered connectors keyed by [`WireConnectorIdentity`].
    connectors: BTreeMap<String, ManagedConnector>,
    /// Active `(owner_unit, proc_start)` declarative frames preventing recursive self-invocation.
    active_declaratives: BTreeSet<(u32, u32)>,
    /// Staged actual record byte length from the last `READ` (`-1` when none).
    last_rec_len: i64,
    /// Staged 1-based `RELATIVE KEY` from the last sequential `READ`/`WRITE` (`-1` when none).
    last_rel_key: i64,
    /// Staged 1-based `LINAGE-COUNTER` from the last `OPEN`/`WRITE` (`-1` when none).
    last_linage_counter: i64,
    /// Last fatal file error context for [`coblang_rt_file_fatal_abort`].
    last_fatal: Option<FatalFileError>,
    /// Test-only flag suppressing `std::process::exit(1)` inside [`coblang_rt_file_fatal_abort`].
    suppress_exit_for_tests: bool,
}

impl FileIoThreadState {
    /// Creates an empty [`FileIoThreadState`].
    fn new() -> Self {
        Self {
            locks: FileLockRegistry::new(),
            next_id: 1,
            connectors: BTreeMap::new(),
            active_declaratives: BTreeSet::new(),
            last_rec_len: -1,
            last_rel_key: -1,
            last_linage_counter: -1,
            last_fatal: None,
            suppress_exit_for_tests: false,
        }
    }

    /// Clears per-statement output staging registers prior to an I/O verb.
    fn clear_staging(&mut self) {
        self.last_rec_len = -1;
        self.last_rel_key = -1;
        self.last_linage_counter = -1;
    }
}

thread_local! {
    /// Thread-local COBOL File I/O connector registry.
    static FILEIO_STATE: RefCell<Option<FileIoThreadState>> = const { RefCell::new(None) };
}

/// Executes `f` with shared access to [`FILEIO_STATE`].
///
/// # Arguments
///
/// * `f` - Closure inspecting [`FileIoThreadState`].
fn with_fileio_state<R>(f: impl FnOnce(&FileIoThreadState) -> R) -> R {
    FILEIO_STATE.with_borrow_mut(|opt| f(opt.get_or_insert_with(FileIoThreadState::new)))
}

/// Executes `f` with exclusive access to [`FILEIO_STATE`].
///
/// # Arguments
///
/// * `f` - Closure mutating [`FileIoThreadState`].
fn with_fileio_state_mut<R>(f: impl FnOnce(&mut FileIoThreadState) -> R) -> R {
    FILEIO_STATE.with_borrow_mut(|opt| f(opt.get_or_insert_with(FileIoThreadState::new)))
}

/// Flushes, closes, and clears all open file connectors on `STOP RUN` or `cob_tidy`.
pub fn close_all_open_connectors() {
    with_fileio_state_mut(|st| {
        for conn in st.connectors.values_mut() {
            if conn.active_mode.is_some() {
                let _ = close_managed_connector(conn, CloseDisposition::Normal, &st.locks);
            }
        }
        st.connectors.clear();
        st.active_declaratives.clear();
        st.clear_staging();
    });
}

/// Releases all active record locks across all open file connectors in [`FILEIO_STATE`].
fn release_all_active_connector_locks() {
    with_fileio_state_mut(|st| {
        let locks = st.locks.clone();
        for conn in st.connectors.values_mut() {
            if let Some(p) = &conn.active_path {
                locks.release_all_record_locks(p, conn.lock_id);
            }
            if let ConnectorEngine::Relative(rel) = &mut conn.engine {
                let _ = rel.unlock_records();
            }
        }
    });
}

/// Executes COBOL `COMMIT`, releasing all held record locks across open file connectors.
#[expect(
    unsafe_code,
    reason = "Exported clean-room `COMMIT` (`CBL_OC_COMMIT`) C-ABI runtime entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn CBL_OC_COMMIT() -> i32 {
    release_all_active_connector_locks();
    0
}

/// Executes COBOL `ROLLBACK`, releasing all held record locks across open file connectors.
#[expect(
    unsafe_code,
    reason = "Exported clean-room `ROLLBACK` (`CBL_OC_ROLLBACK`) C-ABI runtime entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn CBL_OC_ROLLBACK() -> i32 {
    release_all_active_connector_locks();
    0
}

/// Writes a single rendered `REPORT SECTION` line to open file connector `file_name`.
///
/// # Arguments
///
/// * `file_name` - COBOL `FD` connector name.
/// * `line_bytes` - Formatted report line bytes (including any `CODE` prefix, without trailing `\n`).
/// * `adv_kind` - Advancing mode (`2` = `AFTER n LINES`, `4` = `AFTER PAGE`).
/// * `adv_count` - Line advance count when `adv_kind == 2`.
pub(crate) fn write_report_line_to_open_file(
    file_name: &str,
    line_bytes: &[u8],
    adv_kind: u32,
    adv_count: i64,
) {
    with_fileio_state_mut(|st| {
        let Some(conn) = st
            .connectors
            .values_mut()
            .find(|c| c.active_mode.is_some() && c.spec.file_name.eq_ignore_ascii_case(file_name))
        else {
            return;
        };
        let mut payload = line_bytes.to_vec();
        match conn.spec.record_format {
            HirRecordFormat::Fixed => {
                let rec_len = conn.spec.max_record_bytes.max(1) as usize;
                payload.resize(rec_len, b' ');
            }
            HirRecordFormat::Varying => {
                let min_len = conn.spec.min_record_bytes as usize;
                let max_len = conn.spec.max_record_bytes.max(1) as usize;
                if payload.len() < min_len {
                    payload.resize(min_len, b' ');
                } else if payload.len() > max_len {
                    payload.truncate(max_len);
                }
            }
        }
        let eff_adv_kind = if matches!(conn.engine, ConnectorEngine::LineSequential(_))
            && adv_kind == 2
            && adv_count == 1
        {
            0
        } else {
            i32::try_from(adv_kind).unwrap_or(2)
        };
        let mut dummy_rel = -1_i64;
        let mut dummy_lc = -1_i64;
        let mut dummy_eop = false;
        let code = execute_write_on_connector(
            conn,
            &payload,
            eff_adv_kind,
            adv_count,
            0,
            &mut dummy_rel,
            &mut dummy_lc,
            &mut dummy_eop,
        );
        conn.last_code = code;
    });
}

/// Emits `libcob: <site>: warning: implicit CLOSE of <file> ('<assign>')` for all open connectors,
/// closes them, and returns `true` unless fatal process exit is suppressed for unit tests.
///
/// # Arguments
///
/// * `site_label` - Source `<file>:<line>` site string.
pub(crate) fn implicit_close_open_files_with_warning(site_label: &str) -> bool {
    with_fileio_state_mut(|st| {
        for conn in st.connectors.values_mut() {
            if conn.active_mode.is_some() {
                let assign_lbl = match &conn.spec.assign {
                    WireAssignKind::Literal(s)
                    | WireAssignKind::ExternalEnv(s)
                    | WireAssignKind::EnvOrLiteral(s) => s.as_str(),
                    WireAssignKind::DynamicBuffer => {
                        if !conn.last_assign_label.is_empty() {
                            conn.last_assign_label.as_str()
                        } else {
                            conn.spec.file_name.as_str()
                        }
                    }
                    WireAssignKind::DisplayDevice | WireAssignKind::KeyboardDevice => {
                        conn.spec.file_name.as_str()
                    }
                };
                let prefix = if site_label.is_empty() {
                    String::new()
                } else {
                    format!("{site_label}: ")
                };
                let _ = writeln!(
                    io::stderr(),
                    "libcob: {prefix}warning: implicit CLOSE of {} ('{assign_lbl}')",
                    conn.spec.file_name
                );
                let _ = close_managed_connector(conn, CloseDisposition::Normal, &st.locks);
            }
        }
        let _ = io::stderr().flush();
        st.connectors.clear();
        st.active_declaratives.clear();
        st.clear_staging();
        !st.suppress_exit_for_tests
    })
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
        let _ = st.active_declaratives.remove(&(owner_unit, proc_start));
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
        let f = st.last_fatal.take().unwrap_or(FatalFileError {
            file_name: fallback_name,
            code: FileStatusKind::PermanentError30.code(),
            assign_label: String::from("''"),
            verb_name: String::new(),
            extra_line: None,
        });
        (f, st.suppress_exit_for_tests)
    });
    let _ = io::stdout().flush();
    if let Some(extra) = &fatal.extra_line {
        let _ = writeln!(io::stderr(), "{extra}");
    }
    let site_opt = current_armed_io_site();
    let loc_prefix = site_opt
        .as_deref()
        .map_or_else(String::new, |s| format!("{s}: "));
    let verb_suffix = if site_opt.is_some() && !fatal.verb_name.is_empty() {
        format!(" on {}", fatal.verb_name)
    } else {
        String::new()
    };
    let desc = fatal_file_status_description(fatal.code);
    let _ = writeln!(
        io::stderr(),
        "libcob: {loc_prefix}error: {desc} (status = {}{}) for file {} ({}){verb_suffix}",
        char::from(fatal.code.as_bytes().first().copied().unwrap_or(b'3')),
        char::from(fatal.code.as_bytes().get(1).copied().unwrap_or(b'0')),
        fatal.file_name,
        fatal.assign_label,
    );
    let _ = implicit_close_open_files_with_warning(site_opt.as_deref().unwrap_or(""));
    let _ = io::stderr().flush();
    crate::coblang_rt_prepare_stop_run(1);
    if !suppress {
        std::process::exit(1);
    }
    1
}

/// Formats the active `"<file>:<line>"` from `rt.exceptions().exception_location()` when armed.
fn current_armed_io_site() -> Option<String> {
    let (m12_src, _) = crate::m12_abi::current_module_source_and_id();
    let src_trim = m12_src.trim();
    let last_loc = with_global_runtime(|rt| rt.exceptions().exception_location().to_owned());
    if !last_loc.is_empty()
        && let Some(line_part) = last_loc.rsplit(';').next()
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
fn fatal_file_status_description(code: FileStatusCode) -> &'static str {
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
        b"39" => "unknown file error",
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
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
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
        let Ok(key) = ensure_connector_registered(st, spec_bytes) else {
            return 0;
        };
        if let Some(conn) = st.connectors.get_mut(&key)
            && let ConnectorEngine::Sequential(seq) = &mut conn.engine
        {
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
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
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
    with_fileio_state_mut(|st| {
        st.clear_staging();
        let Ok(key) = ensure_connector_registered(st, spec_bytes) else {
            return POST_IO_FATAL_ABORT;
        };
        let locks = st.locks.clone();
        let mut out_lc: Option<i64> = None;
        let (fname, status_code) = {
            let Some(conn) = st.connectors.get_mut(&key) else {
                return POST_IO_FATAL_ABORT;
            };
            let code = execute_open_on_connector(
                conn,
                dyn_opt,
                mode,
                opt_code,
                (lin_body, lin_footing, lin_top, lin_bottom),
                &locks,
                &mut out_lc,
            );
            conn.last_code = code;
            (conn.spec.file_name.clone(), code)
        };
        if let Some(lc) = out_lc {
            st.last_linage_counter = lc;
        }
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        if opt_code == 7 && !is_status_success(status_code) {
            crate::m13_abi::note_io_exception(*status_code.as_bytes(), &fname);
            return select_matching_declarative_rc(decl_mask, Some(mode))
                .unwrap_or(POST_IO_FIRE_AT_END);
        }
        finalize_post_io(
            st,
            &key,
            status_code,
            Some(mode),
            0,
            0,
            !status_ptr.is_null(),
            decl_mask,
            false,
        )
    })
}

/// Executes COBOL `CLOSE` on a file connector and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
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
        let Ok(key) = ensure_connector_registered(st, spec_bytes) else {
            return POST_IO_FATAL_ABORT;
        };
        let locks = st.locks.clone();
        let (prior_mode, status_code) = {
            let Some(conn) = st.connectors.get_mut(&key) else {
                return POST_IO_FATAL_ABORT;
            };
            let pm = conn.active_mode;
            let code = close_managed_connector(conn, disp, &locks);
            conn.last_code = code;
            (pm, code)
        };
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        finalize_post_io(
            st,
            &key,
            status_code,
            prior_mode,
            0,
            0,
            !status_ptr.is_null(),
            decl_mask,
            false,
        )
    })
}

/// Executes COBOL `READ` (sequential `NEXT`/`PREVIOUS` or random by key) and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - Mutable `FD` record area pointer.
/// * `rec_max_len` - Byte size of `rec_ptr`.
/// * `read_kind` - `0 = SequentialNext`, `1 = SequentialPrevious`, `2 = Random`.
/// * `key_idx` - Key index (`0 = primary/relative`, `1.. = alternate`).
/// * `key_ptr` - Optional explicit key bytes pointer (or null to extract key from `rec_ptr`).
/// * `key_len` - Byte length of `key_ptr`.
/// * `rel_key_in` - Current 1-based `RELATIVE KEY` value (used for random relative `READ`).
/// * `lock_code` - `HirReadLockPolicy` (`0=Default`, `1=WithLock`, `2=WithKeptLock`, `3=WithNoLock`, `4=IgnoreLock`).
/// * `inline_flags` - Bitmask of [`INLINE_FLAG_HAS_ON`] and [`INLINE_FLAG_HAS_NOT_ON`].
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

    with_fileio_state_mut(|st| {
        st.clear_staging();
        let Ok(key) = ensure_connector_registered(st, spec_bytes) else {
            return POST_IO_FATAL_ABORT;
        };
        let mut staged_len = -1_i64;
        let mut staged_rel = -1_i64;
        let (cur_mode, status_code) = {
            let Some(conn) = st.connectors.get_mut(&key) else {
                return POST_IO_FATAL_ABORT;
            };
            let code = execute_read_on_connector(
                conn,
                rec_buf,
                read_kind,
                u16::try_from(key_idx.max(0)).unwrap_or(0),
                explicit_key.as_deref(),
                rel_key_in,
                decode_read_lock(lock_code),
                &mut staged_len,
                &mut staged_rel,
            );
            conn.last_code = code;
            (conn.active_mode, code)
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
            verb_flavor,
            inline_flags,
            !status_ptr.is_null(),
            decl_mask,
            false,
        )
    })
}

/// Executes COBOL `WRITE` and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - Source `FD` record buffer pointer.
/// * `rec_len` - Active record byte length to write.
/// * `adv_kind` - `0=Default`, `1=BeforeLines`, `2=AfterLines`, `3=BeforePage`, `4=AfterPage`.
/// * `adv_count` - Line count when `adv_kind` is `1` or `2`.
/// * `rel_key_in` - Current 1-based `RELATIVE KEY` value (for random/dynamic relative `WRITE`).
/// * `handler_kind` - `0=None`, `1=EndOfPage`, `2=InvalidKey`.
/// * `inline_flags` - Bitmask of [`INLINE_FLAG_HAS_ON`] and [`INLINE_FLAG_HAS_NOT_ON`].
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
        let Ok(key) = ensure_connector_registered(st, spec_bytes) else {
            return POST_IO_FATAL_ABORT;
        };
        let mut staged_rel = -1_i64;
        let mut staged_lc = -1_i64;
        let mut reached_eop = false;
        let (cur_mode, status_code) = {
            let Some(conn) = st.connectors.get_mut(&key) else {
                return POST_IO_FATAL_ABORT;
            };
            let code = execute_write_on_connector(
                conn,
                rec_slice,
                adv_kind,
                adv_count,
                rel_key_in,
                &mut staged_rel,
                &mut staged_lc,
                &mut reached_eop,
            );
            conn.last_code = code;
            (conn.active_mode, code)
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
            verb_flavor,
            inline_flags,
            !status_ptr.is_null(),
            decl_mask,
            reached_eop,
        )
    })
}

/// Executes COBOL `REWRITE` and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - Replacement `FD` record buffer pointer.
/// * `rec_len` - Active record byte length.
/// * `rel_key_in` - Current 1-based `RELATIVE KEY` value (for random/dynamic relative `REWRITE`).
/// * `inline_flags` - Bitmask of [`INLINE_FLAG_HAS_ON`] and [`INLINE_FLAG_HAS_NOT_ON`].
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

    with_fileio_state_mut(|st| {
        st.clear_staging();
        let Ok(key) = ensure_connector_registered(st, spec_bytes) else {
            return POST_IO_FATAL_ABORT;
        };
        let (cur_mode, status_code) = {
            let Some(conn) = st.connectors.get_mut(&key) else {
                return POST_IO_FATAL_ABORT;
            };
            let code = execute_rewrite_on_connector(conn, rec_slice, rel_key_in);
            conn.last_code = code;
            (conn.active_mode, code)
        };
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        finalize_post_io(
            st,
            &key,
            status_code,
            cur_mode,
            2,
            inline_flags,
            !status_ptr.is_null(),
            decl_mask,
            false,
        )
    })
}

/// Executes COBOL `DELETE file [RECORD]` and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - Current `FD` record buffer pointer (carries primary key for random ISAM `DELETE`).
/// * `rec_max_len` - Byte length of `rec_ptr`.
/// * `rel_key_in` - Current 1-based `RELATIVE KEY` value.
/// * `inline_flags` - Bitmask of [`INLINE_FLAG_HAS_ON`] and [`INLINE_FLAG_HAS_NOT_ON`].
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
        let Ok(key) = ensure_connector_registered(st, spec_bytes) else {
            return POST_IO_FATAL_ABORT;
        };
        let (cur_mode, status_code) = {
            let Some(conn) = st.connectors.get_mut(&key) else {
                return POST_IO_FATAL_ABORT;
            };
            let code = execute_delete_on_connector(conn, rec_slice, rel_key_in);
            conn.last_code = code;
            (conn.active_mode, code)
        };
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        finalize_post_io(
            st,
            &key,
            status_code,
            cur_mode,
            2,
            inline_flags,
            !status_ptr.is_null(),
            decl_mask,
            false,
        )
    })
}

/// Executes ISO 2023 / `GnuCOBOL` `DELETE FILE file` physical deletion and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `dyn_path_ptr` - Optional dynamic `ASSIGN TO` variable bytes.
/// * `dyn_path_len` - Byte length of `dyn_path_ptr`.
/// * `inline_flags` - Bitmask of [`INLINE_FLAG_HAS_ON`] and [`INLINE_FLAG_HAS_NOT_ON`].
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
        let Ok(key) = ensure_connector_registered(st, spec_bytes) else {
            return POST_IO_FATAL_ABORT;
        };
        let locks = st.locks.clone();
        let (cur_mode, raw_status_bytes, status_code) = {
            let Some(conn) = st.connectors.get_mut(&key) else {
                return POST_IO_FATAL_ABORT;
            };
            let (raw_bytes, code) = execute_delete_physical(conn, dyn_opt, &locks);
            conn.last_code = code;
            (conn.active_mode, raw_bytes, code)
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
            verb_flavor,
            inline_flags,
            !status_ptr.is_null(),
            decl_mask,
            false,
        )
    })
}

/// Executes COBOL `START` (`FIRST`, `LAST`, or `KEY IS rel_op key`) and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - `FD` record buffer pointer (fallback key extraction source).
/// * `rec_max_len` - Byte length of `rec_ptr`.
/// * `start_kind` - `0=Equal`, `1=Greater`, `2=GreaterOrEqual`, `3=Less`, `4=LessOrEqual`, `5=First`, `6=Last`.
/// * `key_idx` - Key index (`0=primary/relative`, `1..=alternate`).
/// * `key_ptr` - Optional explicit key prefix pointer (or null).
/// * `key_len` - Byte length of `key_ptr` (partial key prefix length).
/// * `rel_key_in` - Current 1-based `RELATIVE KEY` value.
/// * `inline_flags` - Bitmask of [`INLINE_FLAG_HAS_ON`] and [`INLINE_FLAG_HAS_NOT_ON`].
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
        let Ok(key) = ensure_connector_registered(st, spec_bytes) else {
            return POST_IO_FATAL_ABORT;
        };
        let (cur_mode, status_code) = {
            let Some(conn) = st.connectors.get_mut(&key) else {
                return POST_IO_FATAL_ABORT;
            };
            let code = execute_start_on_connector(
                conn,
                rec_slice,
                start_kind,
                u16::try_from(key_idx.max(0)).unwrap_or(0),
                explicit_key,
                key_len,
                rel_key_in,
            );
            conn.last_code = code;
            (conn.active_mode, code)
        };
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        finalize_post_io(
            st,
            &key,
            status_code,
            cur_mode,
            2,
            inline_flags,
            !status_ptr.is_null(),
            decl_mask,
            false,
        )
    })
}

/// Executes COBOL `UNLOCK file` and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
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
        let Ok(key) = ensure_connector_registered(st, spec_bytes) else {
            return POST_IO_FATAL_ABORT;
        };
        let locks = st.locks.clone();
        let (cur_mode, status_code) = {
            let Some(conn) = st.connectors.get_mut(&key) else {
                return POST_IO_FATAL_ABORT;
            };
            let code = if conn.active_mode.is_none() {
                FileStatusKind::Success00.code()
            } else {
                if let Some(p) = &conn.active_path {
                    locks.release_all_record_locks(p, conn.lock_id);
                }
                match &mut conn.engine {
                    ConnectorEngine::Relative(rel) => rel.unlock_records(),
                    _ => FileStatusKind::Success00.code(),
                }
            };
            conn.last_code = code;
            (conn.active_mode, code)
        };
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        finalize_post_io(
            st,
            &key,
            status_code,
            cur_mode,
            0,
            0,
            !status_ptr.is_null(),
            decl_mask,
            false,
        )
    })
}

/// Lazily registers a [`ManagedConnector`] in `st` if not already present, returning its lookup key.
///
/// # Arguments
///
/// * `st` - Mutable thread file state.
/// * `spec_bytes` - Serialized [`FileConnectorWireSpec`].
fn ensure_connector_registered(st: &mut FileIoThreadState, spec_bytes: &[u8]) -> Result<String> {
    let (spec, ext) = decode_file_connector_spec_with_ext(spec_bytes)?;
    let key = match &spec.identity {
        WireConnectorIdentity::UnitOwned {
            owner_unit,
            owner_fc,
        } => format!("U:{owner_unit}:{owner_fc}"),
        WireConnectorIdentity::External(name) => format!("E:{name}"),
    };
    if !st.connectors.contains_key(&key) {
        let lock_id = FileConnectorId::new(st.next_id);
        st.next_id = st.next_id.saturating_add(1);
        let engine = build_connector_engine(&spec, &ext, lock_id, st.locks.clone())?;
        st.connectors.insert(
            key.clone(),
            ManagedConnector {
                lock_id,
                spec,
                ext,
                engine,
                active_mode: None,
                active_path: None,
                last_assign_label: String::new(),
                last_assign_display: String::from("''"),
                pending_diag_note: None,
                os_lock_file: None,
                pipe: None,
                closed_with_lock: false,
                last_code: FileStatusKind::Success00.code(),
            },
        );
    }
    Ok(key)
}

/// Instantiates the concrete [`ConnectorEngine`] for `spec` and `ext`.
///
/// # Arguments
///
/// * `spec` - Decoded connector wire spec.
/// * `ext` - Extended dialect, dynamic-`ASSIGN`, and collation metadata.
/// * `lock_id` - Assigned [`FileConnectorId`].
/// * `locks` - Shared [`FileLockRegistry`].
fn build_connector_engine(
    spec: &FileConnectorWireSpec,
    ext: &FileConnectorWireExt,
    lock_id: FileConnectorId,
    locks: FileLockRegistry,
) -> Result<ConnectorEngine> {
    let min_b = RecordByteLen::try_new(spec.min_record_bytes.max(1) as usize)?;
    let max_b =
        RecordByteLen::try_new(spec.max_record_bytes.max(spec.min_record_bytes).max(1) as usize)?;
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
    let io_ovr: IoFileFormatOverride = parse_io_file_override(&spec.file_name, &RuntimeEnvLookup);

    match spec.organization {
        HirFileOrganization::Sequential => {
            let mut cfg = SequentialFileConfig::new(&spec.file_name, lock_id, rec_layout);
            cfg.optionality = opt;
            cfg.lock_mode = lmode;
            Ok(ConnectorEngine::Sequential(
                SequentialFileEngine::with_backend(
                    cfg,
                    Box::new(coblang_fileio::OsFileSystem),
                    locks,
                ),
            ))
        }
        HirFileOrganization::LineSequential => Ok(ConnectorEngine::LineSequential(
            build_line_seq_engine(spec, ext, &io_ovr, lock_id, rec_layout, opt, lmode, locks),
        )),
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
            Ok(ConnectorEngine::Relative(RelativeFileEngine::with_backend(
                cfg,
                Box::new(coblang_fileio::OsFileSystem),
                locks,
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
/// * `io_ovr` - Parsed `IO_<name>` format override.
/// * `lock_id` - Assigned [`FileConnectorId`].
/// * `rec_layout` - Record layout.
/// * `opt` - File optionality.
/// * `lmode` - File lock mode.
/// * `locks` - Shared [`FileLockRegistry`].
#[expect(
    clippy::too_many_arguments,
    reason = "Bundles full LineSequential configuration inputs cleanly."
)]
fn build_line_seq_engine(
    spec: &FileConnectorWireSpec,
    ext: &FileConnectorWireExt,
    io_ovr: &IoFileFormatOverride,
    lock_id: FileConnectorId,
    rec_layout: RecordLayout,
    opt: FileOptionality,
    lmode: LockMode,
    locks: FileLockRegistry,
) -> LineSequentialFileEngine {
    let env_opts = LineSequentialEnvOptions::from_env(&RuntimeEnvLookup);
    let is_mf = io_ovr
        .is_mf_format
        .unwrap_or(ext.dialect == FileDialectProfile::MicroFocus);
    let mut cfg = LineSequentialConfig::new(&spec.file_name, lock_id, rec_layout);
    cfg.optionality = opt;
    cfg.trailing_spaces = env_opts.trailing_spaces;
    cfg.null_escapes = env_opts.null_escapes;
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
    cfg.lock_mode = lmode;
    LineSequentialFileEngine::with_backend(cfg, Box::new(coblang_fileio::OsFileSystem), locks)
}

/// Builds a boxed [`IsamRuntimeAdapter`] for an `ORGANIZATION IS INDEXED` connector.
///
/// # Arguments
///
/// * `spec` - Decoded connector wire spec.
/// * `ext` - Extended per-key collation metadata.
fn build_indexed_adapter(
    spec: &FileConnectorWireSpec,
    ext: &FileConnectorWireExt,
) -> Result<ConnectorEngine> {
    let bounds = match spec.record_format {
        HirRecordFormat::Fixed => RecordBounds::fixed(spec.max_record_bytes.max(1))?,
        HirRecordFormat::Varying => RecordBounds::varying(
            spec.min_record_bytes.max(1),
            spec.max_record_bytes.max(spec.min_record_bytes).max(1),
        )?,
    };
    let pk_segs = convert_isam_segments(&spec.primary_key_segments)?;
    let pk_spec = KeySpec::try_new(pk_segs, DuplicateKeyPolicy::Unique)?
        .with_collation(ext.primary_apply_collation);
    let mut alt_specs = Vec::with_capacity(spec.alternate_keys.len());
    for (idx, ak) in spec.alternate_keys.iter().enumerate() {
        let segs = convert_isam_segments(&ak.segments)?;
        let dup_pol = if ak.duplicates == HirDuplicateKeyPolicy::WithDuplicates {
            DuplicateKeyPolicy::AllowedFifo
        } else {
            DuplicateKeyPolicy::Unique
        };
        let apply_col = ext.alt_apply_collation.get(idx).copied().unwrap_or(true);
        let kspec = KeySpec::try_new(segs, dup_pol)?.with_collation(apply_col);
        let kspec = attach_key_suppression(kspec, &ak.suppression);
        alt_specs.push(kspec);
    }
    let collating = match spec.collating_ranks {
        Some(ranks) => CollatingSequence::custom(CollatingId::new(2), ranks),
        None => CollatingSequence::native(),
    };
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
    let placeholder_path = PathBuf::from(&spec.file_name);
    let file = IsamFile::new_disk(&placeholder_path, schema.clone(), isam_acc, isam_opt);
    Ok(ConnectorEngine::Indexed(Box::new(IsamRuntimeAdapter {
        schema,
        access_mode: isam_acc,
        optionality: isam_opt,
        file,
        bound_path: placeholder_path,
        open_mode: None,
        closed_with_lock: false,
        active_kor: 0,
        last_status: FileStatusKind::Success00.code(),
    })))
}

/// Attaches a sparse [`KeySuppression`] rule to `kspec` when `suppression` is present.
///
/// # Arguments
///
/// * `kspec` - Base [`KeySpec`].
/// * `suppression` - Optional HIR `SUPPRESS WHEN` specification.
fn attach_key_suppression(kspec: KeySpec, suppression: &Option<HirAltKeySuppression>) -> KeySpec {
    let full_len = kspec.total_byte_len();
    match suppression {
        None => kspec,
        Some(HirAltKeySuppression::WhenAllByte(b)) => {
            kspec.with_suppression(KeySuppression::WhenAllByte(*b))
        }
        Some(HirAltKeySuppression::WhenExactBytes(bs)) => {
            let mut padded = vec![b' '; full_len];
            for (d, &s) in padded.iter_mut().zip(bs.iter().take(full_len)) {
                *d = s;
            }
            kspec.with_suppression(KeySuppression::WhenExactPadded(padded))
        }
    }
}

/// Converts HIR key segments into validated [`KeySegmentSpec`]s.
///
/// # Arguments
///
/// * `segs` - HIR key segments.
fn convert_isam_segments(segs: &[HirKeySegment]) -> Result<Vec<KeySegmentSpec>> {
    if segs.is_empty() {
        return Ok(vec![KeySegmentSpec::try_new(0, 1)?]);
    }
    let mut out = Vec::with_capacity(segs.len());
    for s in segs {
        out.push(KeySegmentSpec::try_new(s.offset, s.length.max(1))?);
    }
    Ok(out)
}

/// Maps HIR lock and sharing modes to `coblang-fileio` [`LockMode`].
///
/// # Arguments
///
/// * `lock` - Declared `LOCK MODE`.
/// * `sharing` - Optional `SHARING WITH` mode.
const fn map_lock_mode(lock: HirFileLockMode, sharing: Option<HirFileSharingMode>) -> LockMode {
    if matches!(lock, HirFileLockMode::Exclusive)
        || matches!(sharing, Some(HirFileSharingMode::NoOther))
    {
        LockMode::Exclusive
    } else if matches!(lock, HirFileLockMode::Manual) {
        LockMode::Manual
    } else {
        LockMode::Automatic
    }
}

/// Executes `OPEN` against `conn`, handling path resolution, pipes, OS `flock`, and `LINAGE`.
///
/// # Arguments
///
/// * `conn` - Target managed connector.
/// * `dyn_opt` - Dynamic `ASSIGN` variable slice (`None` when pointer is `NULL`).
/// * `mode` - Requested [`OpenMode`].
/// * `opt_code` - `HirOpenOption` integer code.
/// * `lin_vals` - `(body, footing, top, bottom)` `LINAGE` values.
/// * `locks` - Shared [`FileLockRegistry`].
/// * `out_lc` - Output `LINAGE-COUNTER` value when `LINAGE` is active.
fn execute_open_on_connector(
    conn: &mut ManagedConnector,
    dyn_opt: Option<&[u8]>,
    mode: OpenMode,
    opt_code: i32,
    lin_vals: (i64, i64, i64, i64),
    locks: &FileLockRegistry,
    out_lc: &mut Option<i64>,
) -> FileStatusCode {
    if conn.active_mode.is_some() {
        return FileStatusKind::AlreadyOpen41.code();
    }
    if conn.closed_with_lock {
        return FileStatusKind::ClosedWithLock38.code();
    }
    let (mut resolved_path, pipe_opt) = match resolve_connector_open_path(conn, dyn_opt, mode) {
        Ok(pair) => pair,
        Err(code) => return code,
    };

    if matches!(
        conn.spec.organization,
        HirFileOrganization::LineSequential | HirFileOrganization::Sequential
    ) && let Ok(fresh) =
        build_connector_engine(&conn.spec, &conn.ext, conn.lock_id, locks.clone())
    {
        conn.engine = fresh;
    }

    if lin_vals.0 > 0
        && let ConnectorEngine::Sequential(seq) = &mut conn.engine
    {
        let body = usize::try_from(lin_vals.0).unwrap_or(1);
        let foot = (lin_vals.1 > 0).then(|| usize::try_from(lin_vals.1).unwrap_or(1));
        let top = usize::try_from(lin_vals.2.max(0)).unwrap_or(0);
        let bot = usize::try_from(lin_vals.3.max(0)).unwrap_or(0);
        let Ok(params) = LinageParams::try_new(body, foot, top, bot) else {
            return FileStatusKind::PermanentError30.code();
        };
        seq.set_next_linage_params(params);
    }

    let wants_exclusive = conn.spec.lock_mode == HirFileLockMode::Exclusive
        || conn.spec.sharing_mode == Some(HirFileSharingMode::NoOther)
        || matches!(opt_code, 3 | 5);
    let wants_shared_only =
        conn.spec.sharing_mode == Some(HirFileSharingMode::ReadOnly) || opt_code == 6;

    if wants_shared_only && mode != OpenMode::Input {
        return FileStatusKind::OpenPermissionDenied37.code();
    }

    let existed_before = pipe_opt.is_none() && resolved_path.exists();
    let pre_lock = if existed_before {
        match acquire_os_flock(&resolved_path, wants_exclusive) {
            Ok(f) => Some(f),
            Err(code) => return code,
        }
    } else {
        None
    };

    let code = match &mut conn.engine {
        ConnectorEngine::Sequential(seq) => seq.open(&resolved_path, mode),
        ConnectorEngine::LineSequential(ls) => ls.open(&resolved_path, mode),
        ConnectorEngine::Relative(rel) => rel.open(&resolved_path, mode),
        ConnectorEngine::Indexed(isam) => open_isam_adapter(
            isam,
            &mut resolved_path,
            mode,
            locks,
            conn.lock_id,
            wants_exclusive,
        ),
    };

    finalize_open_attempt(
        conn,
        code,
        mode,
        opt_code,
        existed_before,
        wants_exclusive,
        resolved_path,
        pipe_opt,
        pre_lock,
        out_lc,
    )
}

/// Finalizes connector state and OS advisory locks following an engine `open` attempt.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `code` - Raw engine status code.
/// * `mode` - Requested [`OpenMode`].
/// * `opt_code` - `HirOpenOption` integer code.
/// * `existed_before` - Whether `resolved_path` existed prior to `open`.
/// * `wants_exclusive` - Whether exclusive lock was requested.
/// * `resolved_path` - Resolved physical path.
/// * `pipe_opt` - Optional pipe/stream attachment.
/// * `pre_lock` - Pre-acquired OS advisory lock file.
/// * `out_lc` - Output `LINAGE-COUNTER`.
#[expect(
    clippy::too_many_arguments,
    reason = "Commits post-open state transitions atomically."
)]
fn finalize_open_attempt(
    conn: &mut ManagedConnector,
    mut code: FileStatusCode,
    mode: OpenMode,
    opt_code: i32,
    existed_before: bool,
    wants_exclusive: bool,
    resolved_path: PathBuf,
    pipe_opt: Option<PipeAttachment>,
    pre_lock: Option<File>,
    out_lc: &mut Option<i64>,
) -> FileStatusCode {
    if is_status_success(code) {
        if !existed_before
            && pipe_opt.is_none()
            && conn.spec.optionality == HirFileOptionality::Optional
            && matches!(mode, OpenMode::Input | OpenMode::Io | OpenMode::Extend)
            && code == FileStatusKind::Success00.code()
        {
            code = FileStatusKind::SuccessOptionalFile05.code();
        }
        if matches!(opt_code, 1 | 2) {
            code = FileStatusKind::SuccessNonReel07.code();
        }
        let held_lock = if pre_lock.is_some() {
            pre_lock
        } else if pipe_opt.is_none() && resolved_path.exists() {
            match acquire_os_flock(&resolved_path, wants_exclusive) {
                Ok(f) => Some(f),
                Err(conflict) => {
                    let _ = close_engine_only(&mut conn.engine, CloseDisposition::Normal);
                    return conflict;
                }
            }
        } else {
            None
        };
        conn.active_mode = Some(mode);
        conn.active_path = Some(resolved_path);
        conn.os_lock_file = held_lock;
        conn.pipe = pipe_opt;
        if let ConnectorEngine::Sequential(seq) = &conn.engine
            && let Some(lc) = seq.linage_counter()
        {
            *out_lc = i64::try_from(lc).ok();
        }
    } else if let Some(lf) = pre_lock {
        release_os_flock(lf);
    } else if let Some(pipe) = pipe_opt {
        finish_pipe_attachment(pipe);
    }
    code
}

/// Resolves a connector's `ASSIGN TO` path (and optional pipe / standard stream / concatenation) at `OPEN`.
///
/// # Arguments
///
/// * `conn` - Target connector (updates `last_assign_label` and `last_assign_display`).
/// * `dyn_opt` - Dynamic `ASSIGN` variable bytes (`None` when pointer is `NULL`).
/// * `mode` - Requested [`OpenMode`].
fn resolve_connector_open_path(
    conn: &mut ManagedConnector,
    dyn_opt: Option<&[u8]>,
    mode: OpenMode,
) -> core::result::Result<(PathBuf, Option<PipeAttachment>), FileStatusCode> {
    let assign_src = build_assign_source_and_labels(conn, dyn_opt)?;
    let mut cfg = AssignResolutionConfig::default();
    if env_flag_disabled(&RuntimeEnvLookup, "COB_FILE_MAPPING") {
        cfg.literal_env_policy = LiteralEnvPolicy::LiteralOnly;
    }

    let resolved = resolve_assign_target(&conn.spec.file_name, &assign_src, cfg, &RuntimeEnvLookup)
        .map_err(|_| make_status_code(*b"31"))?;

    if let AssignSource::ExternalName(ext_name) = &assign_src {
        let mapped_s = match &resolved.target {
            ResolvedAssignTarget::FilesystemPath(p) => p.to_string_lossy().into_owned(),
            ResolvedAssignTarget::StandardDevice(_) | ResolvedAssignTarget::Pipe { .. } => {
                ext_name.clone()
            }
        };
        let from_env = matches!(
            resolved.origin,
            AssignResolutionOrigin::DdUpperEnv
                | AssignResolutionOrigin::DdLowerEnv
                | AssignResolutionOrigin::DirectEnv
        );
        if from_env && mapped_s != *ext_name {
            conn.last_assign_display = format!("'{ext_name}' => {mapped_s}");
        } else {
            conn.last_assign_display = format!("'{ext_name}'");
        }
        conn.last_assign_label = mapped_s;
    }

    match resolved.target {
        ResolvedAssignTarget::FilesystemPath(p) => {
            let p_str = p.to_string_lossy().into_owned();
            if !matches!(assign_src, AssignSource::ExternalName(_)) {
                conn.last_assign_label.clone_from(&p_str);
                conn.last_assign_display = format!("'{p_str}'");
            }
            if mode == OpenMode::Input
                && matches!(
                    conn.spec.organization,
                    HirFileOrganization::Sequential | HirFileOrganization::LineSequential
                )
                && let Some(parts) = split_concatenated_paths(&p_str, &RuntimeEnvLookup)
            {
                return build_concatenated_input_temp(conn, &parts);
            }
            let prefer_existing = matches!(mode, OpenMode::Input | OpenMode::Io);
            let final_path =
                resolve_cob_file_path_with_probe(&p, &RuntimeEnvLookup, prefer_existing, |cand| {
                    cand.exists()
                });
            Ok((final_path, None))
        }
        ResolvedAssignTarget::StandardDevice(dev) => open_standard_stream_target(conn, dev, mode),
        ResolvedAssignTarget::Pipe { direction, command } => {
            open_pipe_command_target(conn, direction, &command, mode)
        }
    }
}

/// Validates dynamic/static `ASSIGN` inputs and populates initial `last_assign_label` / `last_assign_display`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `dyn_opt` - Dynamic `ASSIGN` variable bytes (`None` if pointer is `NULL`).
fn build_assign_source_and_labels(
    conn: &mut ManagedConnector,
    dyn_opt: Option<&[u8]>,
) -> core::result::Result<AssignSource, FileStatusCode> {
    match &conn.spec.assign {
        WireAssignKind::Literal(s) => {
            conn.last_assign_label.clone_from(s);
            conn.last_assign_display = format!("'{s}'");
            Ok(AssignSource::Literal(s.clone()))
        }
        WireAssignKind::ExternalEnv(s) | WireAssignKind::EnvOrLiteral(s) => {
            conn.last_assign_label.clone_from(s);
            conn.last_assign_display = format!("'{s}'");
            Ok(AssignSource::ExternalName(s.clone()))
        }
        WireAssignKind::DisplayDevice => {
            conn.last_assign_label = String::from("DISPLAY");
            conn.last_assign_display = String::from("'DISPLAY'");
            Ok(AssignSource::Device(StandardDevice::DisplayStdout))
        }
        WireAssignKind::KeyboardDevice => {
            conn.last_assign_label = String::from("KEYBOARD");
            conn.last_assign_display = String::from("'KEYBOARD'");
            Ok(AssignSource::Device(StandardDevice::KeyboardStdin))
        }
        WireAssignKind::DynamicBuffer => {
            if conn.ext.dyn_storage == DynamicAssignStorageKind::UnsetImplicit {
                let var = conn
                    .ext
                    .dyn_var_name
                    .clone()
                    .unwrap_or_else(|| conn.spec.file_name.clone());
                let sanitized: String = var
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '_' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                for cand in [
                    format!("DD_{sanitized}"),
                    format!("dd_{sanitized}"),
                    sanitized,
                    var.clone(),
                ] {
                    if let Some(val) = RuntimeEnvLookup.get_var(&cand) {
                        let trimmed = val.trim_matches(|c: char| c == ' ' || c == '\0');
                        if !trimmed.is_empty() {
                            conn.last_assign_label = String::from(trimmed);
                            conn.last_assign_display = if trimmed == var {
                                format!("'{var}'")
                            } else {
                                format!("'{var}' => {trimmed}")
                            };
                            return Ok(AssignSource::Literal(String::from(trimmed)));
                        }
                    }
                }
                conn.last_assign_label.clone_from(&var);
                conn.last_assign_display = format!("'{var}'");
                return Ok(AssignSource::Literal(var));
            }
            let Some(dyn_bytes) = dyn_opt else {
                conn.last_assign_label = String::from("field with NULL address");
                conn.last_assign_display = String::from("'field with NULL address'");
                return Err(make_status_code(*b"31"));
            };
            let nul_cut = dyn_bytes
                .iter()
                .position(|&b| b == 0)
                .and_then(|i| dyn_bytes.get(..i))
                .unwrap_or(dyn_bytes);
            if nul_cut.is_empty() {
                conn.last_assign_label.clear();
                conn.last_assign_display = String::from("''");
                return Err(make_status_code(*b"31"));
            }
            if nul_cut.iter().all(|&b| b == b' ') {
                conn.last_assign_label = String::from(" ");
                conn.last_assign_display = String::from("' '");
                return Err(make_status_code(*b"31"));
            }
            Ok(AssignSource::DynamicVariable(dyn_bytes.to_vec()))
        }
    }
}

/// Concatenates `parts` into a temporary staging file for `COB_SEQ_CONCAT_NAME` `OPEN INPUT`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `parts` - Component file path strings.
fn build_concatenated_input_temp(
    conn: &ManagedConnector,
    parts: &[String],
) -> core::result::Result<(PathBuf, Option<PipeAttachment>), FileStatusCode> {
    let mut combined = Vec::new();
    for part in parts {
        let resolved =
            resolve_cob_file_path_with_probe(Path::new(part), &RuntimeEnvLookup, true, |c| {
                c.exists()
            });
        match fs::read(&resolved) {
            Ok(bytes) => combined.extend_from_slice(&bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if conn.spec.optionality == HirFileOptionality::Required {
                    return Err(FileStatusKind::FileNotFound35.code());
                }
            }
            Err(_) => return Err(FileStatusKind::PermanentError30.code()),
        }
    }
    let tmp = make_temp_pipe_path("concat");
    fs::write(&tmp, &combined).map_err(|_| FileStatusKind::PermanentError30.code())?;
    Ok((
        tmp.clone(),
        Some(PipeAttachment::InputTemp { temp_path: tmp }),
    ))
}

/// Prepares a [`PipeAttachment::StandardStream`] for `STDOUT`, `STDERR`, or `STDIN`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `dev` - Resolved [`StandardDevice`].
/// * `mode` - Requested [`OpenMode`].
fn open_standard_stream_target(
    conn: &ManagedConnector,
    dev: StandardDevice,
    mode: OpenMode,
) -> core::result::Result<(PathBuf, Option<PipeAttachment>), FileStatusCode> {
    if !matches!(
        conn.spec.organization,
        HirFileOrganization::LineSequential | HirFileOrganization::Sequential
    ) {
        return Err(FileStatusKind::OpenPermissionDenied37.code());
    }
    match dev {
        StandardDevice::DisplayStdout | StandardDevice::SyserrStderr => {
            if !matches!(mode, OpenMode::Output | OpenMode::Extend) {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let tmp = make_temp_pipe_path("std");
            fs::write(&tmp, b"").map_err(|_| FileStatusKind::PermanentError30.code())?;
            Ok((
                tmp.clone(),
                Some(PipeAttachment::StandardStream {
                    temp_path: tmp,
                    device: dev,
                    forwarded_bytes: 0,
                }),
            ))
        }
        StandardDevice::KeyboardStdin => {
            if mode != OpenMode::Input {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let tmp = make_temp_pipe_path("stdin");
            fs::write(&tmp, b"").map_err(|_| FileStatusKind::PermanentError30.code())?;
            Ok((
                tmp.clone(),
                Some(PipeAttachment::StandardStream {
                    temp_path: tmp,
                    device: dev,
                    forwarded_bytes: 0,
                }),
            ))
        }
    }
}

/// Spawns or stages a `< cmd`, `> cmd`, or `| cmd` shell pipe for `OPEN`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `direction` - Parsed [`PipeDirection`].
/// * `command` - Shell command string.
/// * `mode` - Requested [`OpenMode`].
fn open_pipe_command_target(
    conn: &ManagedConnector,
    direction: PipeDirection,
    command: &str,
    mode: OpenMode,
) -> core::result::Result<(PathBuf, Option<PipeAttachment>), FileStatusCode> {
    if !matches!(
        conn.spec.organization,
        HirFileOrganization::LineSequential | HirFileOrganization::Sequential
    ) {
        return Err(FileStatusKind::OpenPermissionDenied37.code());
    }
    match direction {
        PipeDirection::ReadFromCommand => {
            if mode != OpenMode::Input {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let out = Command::new("sh")
                .args(["-c", command])
                .stderr(Stdio::null())
                .output()
                .map_err(|_| FileStatusKind::OpenPermissionDenied37.code())?;
            let tmp = make_temp_pipe_path("in");
            fs::write(&tmp, &out.stdout).map_err(|_| FileStatusKind::PermanentError30.code())?;
            Ok((
                tmp.clone(),
                Some(PipeAttachment::InputTemp { temp_path: tmp }),
            ))
        }
        PipeDirection::WriteToCommand => {
            if !matches!(mode, OpenMode::Output | OpenMode::Extend) {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let cmd = command.trim_start_matches('>').trim();
            if is_missing_local_command(cmd) {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let child = Command::new("sh")
                .args(["-c", cmd])
                .stdin(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|_| FileStatusKind::OpenPermissionDenied37.code())?;
            let tmp = make_temp_pipe_path("out");
            fs::write(&tmp, b"").map_err(|_| FileStatusKind::PermanentError30.code())?;
            Ok((
                tmp.clone(),
                Some(PipeAttachment::OutputCommand {
                    temp_path: tmp,
                    child,
                    forwarded_bytes: 0,
                }),
            ))
        }
        PipeDirection::BidirectionalCommand => {
            if mode == OpenMode::Input {
                let out = Command::new("sh")
                    .args(["-c", command])
                    .stderr(Stdio::null())
                    .output()
                    .map_err(|_| FileStatusKind::OpenPermissionDenied37.code())?;
                let tmp = make_temp_pipe_path("in");
                fs::write(&tmp, &out.stdout)
                    .map_err(|_| FileStatusKind::PermanentError30.code())?;
                return Ok((
                    tmp.clone(),
                    Some(PipeAttachment::InputTemp { temp_path: tmp }),
                ));
            }
            if mode == OpenMode::Io {
                let mut child = Command::new("sh")
                    .args(["-c", command])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .map_err(|_| FileStatusKind::OpenPermissionDenied37.code())?;
                let Some(cout) = child.stdout.take() else {
                    return Err(FileStatusKind::PermanentError30.code());
                };
                let tmp = make_temp_pipe_path("bidi");
                fs::write(&tmp, b"").map_err(|_| FileStatusKind::PermanentError30.code())?;
                return Ok((
                    tmp.clone(),
                    Some(PipeAttachment::BidirectionalCommand {
                        temp_path: tmp,
                        child,
                        reader: BufReader::new(cout),
                        forwarded_bytes: 0,
                    }),
                ));
            }
            if !matches!(mode, OpenMode::Output | OpenMode::Extend) {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            if is_missing_local_command(command) {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let child = Command::new("sh")
                .args(["-c", command])
                .stdin(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|_| FileStatusKind::OpenPermissionDenied37.code())?;
            let tmp = make_temp_pipe_path("out");
            fs::write(&tmp, b"").map_err(|_| FileStatusKind::PermanentError30.code())?;
            Ok((
                tmp.clone(),
                Some(PipeAttachment::OutputCommand {
                    temp_path: tmp,
                    child,
                    forwarded_bytes: 0,
                }),
            ))
        }
    }
}

/// Checks whether the leading program token in `cmd` specifies an explicit path that does not exist.
///
/// # Arguments
///
/// * `cmd` - Trimmed command string.
fn is_missing_local_command(cmd: &str) -> bool {
    let Some(first) = cmd.split_whitespace().next() else {
        return true;
    };
    first.contains('/') && !Path::new(first).exists()
}

/// Generates a unique temporary file path for shell-pipe staging.
///
/// # Arguments
///
/// * `tag` - Direction tag (`"in"`, `"out"`, `"bidi"`, `"std"`, or `"concat"`).
fn make_temp_pipe_path(tag: &str) -> PathBuf {
    let n = NEXT_PIPE_NONCE.fetch_add(1, AtomicOrdering::Relaxed);
    std::env::temp_dir().join(format!("coblang-pipe-{tag}-{}-{n}.tmp", std::process::id()))
}

/// Acquires a non-blocking POSIX advisory `flock` (`EX` or `SH`) on `path`, returning `"61"` on contention.
///
/// # Arguments
///
/// * `path` - Target filesystem path.
/// * `exclusive` - `true` for `LOCK_EX | LOCK_NB`, `false` for `LOCK_SH | LOCK_NB`.
#[expect(
    unsafe_code,
    reason = "Audited POSIX flock call on owned open File descriptor."
)]
fn acquire_os_flock(path: &Path, exclusive: bool) -> core::result::Result<File, FileStatusCode> {
    let Ok(f) = OpenOptions::new().read(true).open(path) else {
        return Err(FileStatusKind::OpenPermissionDenied37.code());
    };
    #[cfg(unix)]
    {
        let op = if exclusive { FLOCK_EX_NB } else { FLOCK_SH_NB };
        // SAFETY: `f.as_raw_fd()` is a valid open file descriptor owned by `f`.
        let rc = unsafe { flock(f.as_raw_fd(), op) };
        if rc != 0 {
            return Err(FileStatusKind::FileSharingConflict61.code());
        }
    }
    #[cfg(not(unix))]
    let _ = exclusive;
    Ok(f)
}

/// Releases an advisory POSIX `flock` and closes `file`.
///
/// # Arguments
///
/// * `file` - Held lock [`File`].
#[expect(
    unsafe_code,
    reason = "Audited POSIX flock unlock call on owned open File descriptor."
)]
fn release_os_flock(file: File) {
    #[cfg(unix)]
    {
        // SAFETY: `file.as_raw_fd()` is a valid open file descriptor.
        let _ = unsafe { flock(file.as_raw_fd(), FLOCK_UN) };
    }
    drop(file);
}

/// Opens an [`IsamRuntimeAdapter`], rebinding its target path if closed and registering intra-process locks.
///
/// # Arguments
///
/// * `isam` - Mutable ISAM adapter.
/// * `path` - Resolved target path.
/// * `mode` - Requested [`OpenMode`].
/// * `locks` - Intra-process [`FileLockRegistry`].
/// * `lock_id` - Connector handle.
/// * `exclusive` - Whether exclusive lock mode is active.
fn open_isam_adapter(
    isam: &mut IsamRuntimeAdapter,
    path: &mut PathBuf,
    mode: OpenMode,
    locks: &FileLockRegistry,
    lock_id: FileConnectorId,
    exclusive: bool,
) -> FileStatusCode {
    if !isam.file.is_open() && !isam.closed_with_lock {
        isam.bound_path.clone_from(path);
        isam.file = IsamFile::new_disk(
            &isam.bound_path,
            isam.schema.clone(),
            isam.access_mode,
            isam.optionality,
        );
    }
    isam.file
        .set_strict_keycheck(!env_flag_disabled(&RuntimeEnvLookup, "COB_KEYCHECK"));
    let reg_mode = if exclusive {
        LockMode::Exclusive
    } else {
        LockMode::Automatic
    };
    if let coblang_fileio::LockOutcome::Denied(kind) = locks.register_open(path, lock_id, reg_mode)
    {
        return kind.code();
    }

    let isam_mode = match mode {
        OpenMode::Input => IsamOpenMode::Input,
        OpenMode::Output => IsamOpenMode::Output,
        OpenMode::Io => IsamOpenMode::Io,
        OpenMode::Extend => IsamOpenMode::Extend,
    };
    match isam.file.open(isam_mode) {
        Ok(kind) => {
            let code = kind.code();
            if is_status_success(code) {
                isam.open_mode = Some(mode);
                isam.active_kor = 0;
            } else {
                locks.unregister_close(path, lock_id);
            }
            isam.last_status = code;
            code
        }
        Err(err) => {
            locks.unregister_close(path, lock_id);
            let kind = match err {
                coblang_common::CoblangError::Io(ref io_err)
                    if io_err.kind() == io::ErrorKind::NotFound =>
                {
                    FileStatusKind::FileNotFound35
                }
                coblang_common::CoblangError::Io(ref io_err)
                    if io_err.kind() == io::ErrorKind::PermissionDenied =>
                {
                    FileStatusKind::OpenPermissionDenied37
                }
                _ => FileStatusKind::PermanentError30,
            };
            let code = kind.code();
            isam.last_status = code;
            code
        }
    }
}

/// Closes `conn`, flushing output pipes and releasing OS and intra-process locks.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `disp` - Requested [`CloseDisposition`].
/// * `locks` - Shared [`FileLockRegistry`].
fn close_managed_connector(
    conn: &mut ManagedConnector,
    disp: CloseDisposition,
    locks: &FileLockRegistry,
) -> FileStatusCode {
    if conn.active_mode.is_none() {
        return FileStatusKind::NotOpenOnClose42.code();
    }
    let code = match &mut conn.engine {
        ConnectorEngine::Sequential(seq) => seq.close(disp),
        ConnectorEngine::LineSequential(ls) => ls.close(disp),
        ConnectorEngine::Relative(rel) => rel.close(disp),
        ConnectorEngine::Indexed(isam) => {
            if disp == CloseDisposition::ReelUnit {
                return FileStatusKind::SuccessNonReel07.code();
            }
            let isam_disp = if disp == CloseDisposition::WithLock {
                isam.closed_with_lock = true;
                IsamCloseDisposition::WithLock
            } else {
                IsamCloseDisposition::Normal
            };
            let kind = isam.file.close(isam_disp);
            isam.open_mode = None;
            if let Some(p) = &conn.active_path {
                locks.unregister_close(p, conn.lock_id);
            }
            if disp == CloseDisposition::NoRewind {
                FileStatusKind::SuccessNonReel07.code()
            } else {
                kind.code()
            }
        }
    };
    if disp != CloseDisposition::ReelUnit {
        if disp == CloseDisposition::WithLock && is_status_success(code) {
            conn.closed_with_lock = true;
        }
        conn.active_mode = None;
        conn.active_path = None;
        if let Some(lf) = conn.os_lock_file.take() {
            release_os_flock(lf);
        }
        if let Some(pipe) = conn.pipe.take() {
            finish_pipe_attachment(pipe);
        }
    }
    code
}

/// Closes only the underlying engine when rolling back a conflicting `OPEN`.
///
/// # Arguments
///
/// * `engine` - Engine to close.
/// * `disp` - Close disposition.
fn close_engine_only(engine: &mut ConnectorEngine, disp: CloseDisposition) -> FileStatusCode {
    match engine {
        ConnectorEngine::Sequential(s) => s.close(disp),
        ConnectorEngine::LineSequential(ls) => ls.close(disp),
        ConnectorEngine::Relative(r) => r.close(disp),
        ConnectorEngine::Indexed(i) => i.file.close(IsamCloseDisposition::Normal).code(),
    }
}

/// Streams any newly written bytes in `pipe`'s staging file to the live subprocess or standard stream.
///
/// # Arguments
///
/// * `pipe` - Active [`PipeAttachment`].
fn sync_pipe_attachment(pipe: &mut PipeAttachment) {
    match pipe {
        PipeAttachment::InputTemp { .. } => {}
        PipeAttachment::OutputCommand {
            temp_path,
            child,
            forwarded_bytes,
        }
        | PipeAttachment::BidirectionalCommand {
            temp_path,
            child,
            forwarded_bytes,
            ..
        } => {
            if let Ok(bytes) = fs::read(&*temp_path)
                && let Some(delta) = bytes.get(*forwarded_bytes..)
                && !delta.is_empty()
            {
                if let Some(sin) = child.stdin.as_mut() {
                    let _ = sin.write_all(delta);
                    let _ = sin.flush();
                }
                *forwarded_bytes = bytes.len();
            }
        }
        PipeAttachment::StandardStream {
            temp_path,
            device,
            forwarded_bytes,
        } => {
            if let Ok(bytes) = fs::read(&*temp_path)
                && let Some(delta) = bytes.get(*forwarded_bytes..)
                && !delta.is_empty()
            {
                match device {
                    StandardDevice::DisplayStdout => {
                        let _ = io::stdout().write_all(delta);
                        let _ = io::stdout().flush();
                    }
                    StandardDevice::SyserrStderr => {
                        let _ = io::stderr().write_all(delta);
                        let _ = io::stderr().flush();
                    }
                    StandardDevice::KeyboardStdin => {}
                }
                *forwarded_bytes = bytes.len();
            }
        }
    }
}

/// Flushes an output shell pipe (`> cmd`) or standard stream and removes temporary staging files.
///
/// # Arguments
///
/// * `pipe` - Completed [`PipeAttachment`].
fn finish_pipe_attachment(mut pipe: PipeAttachment) {
    sync_pipe_attachment(&mut pipe);
    match pipe {
        PipeAttachment::InputTemp { temp_path }
        | PipeAttachment::StandardStream { temp_path, .. } => {
            let _ = fs::remove_file(temp_path);
        }
        PipeAttachment::OutputCommand {
            temp_path,
            mut child,
            ..
        }
        | PipeAttachment::BidirectionalCommand {
            temp_path,
            mut child,
            ..
        } => {
            drop(child.stdin.take());
            let _ = child.wait();
            let _ = fs::remove_file(temp_path);
        }
    }
}

/// Executes `READ` against `conn`, populating `rec_buf` and staging `out_len` / `out_rel`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `rec_buf` - Destination `FD` record buffer.
/// * `read_kind` - `0 = Next`, `1 = Previous`, `2 = Random`.
/// * `key_idx` - Key index (`0 = primary`, `1.. = alternate`).
/// * `explicit_key` - Optional explicit `KEY IS` bytes.
/// * `rel_key_in` - Current 1-based `RELATIVE KEY`.
/// * `lock_pol` - Record lock policy.
/// * `out_len` - Output actual record length (`-1` if none).
/// * `out_rel` - Output 1-based `RELATIVE KEY` (`-1` if none).
#[expect(
    clippy::too_many_arguments,
    reason = "Unified READ dispatcher across all four COBOL file organizations."
)]
fn execute_read_on_connector(
    conn: &mut ManagedConnector,
    rec_buf: &mut [u8],
    read_kind: i32,
    key_idx: u16,
    explicit_key: Option<&[u8]>,
    rel_key_in: i64,
    lock_pol: ReadLockPolicy,
    out_len: &mut i64,
    out_rel: &mut i64,
) -> FileStatusCode {
    let pad = conn.spec.padding_byte;
    if let Some(pipe_code) = try_read_special_pipe(conn, rec_buf, pad, read_kind, out_len) {
        return pipe_code;
    }
    match &mut conn.engine {
        ConnectorEngine::Sequential(seq) => {
            if read_kind != 0 {
                return FileStatusKind::ReadWrongOpenMode47.code();
            }
            let res = seq.read_next();
            if let Some(bytes) = &res.record {
                copy_record_into_fd(rec_buf, bytes, pad);
                *out_len = i64::try_from(res.actual_len.unwrap_or(bytes.len())).unwrap_or(0);
            }
            res.status
        }
        ConnectorEngine::LineSequential(ls) => {
            if read_kind != 0 {
                return FileStatusKind::ReadWrongOpenMode47.code();
            }
            let res = ls.read_next();
            if let Some(bytes) = &res.record {
                copy_record_into_fd(rec_buf, bytes, pad);
                *out_len = i64::try_from(res.actual_len.unwrap_or(bytes.len())).unwrap_or(0);
            }
            res.status
        }
        ConnectorEngine::Relative(rel) => {
            let res = if read_kind == 2 {
                let raw_slot = u64::try_from(rel_key_in).unwrap_or(0);
                rel.read_random(raw_slot, lock_pol)
            } else {
                let dir = if read_kind == 1 {
                    ReadDirection::Previous
                } else {
                    ReadDirection::Next
                };
                rel.read_sequential(dir, lock_pol)
            };
            if let Some(bytes) = &res.record {
                copy_record_into_fd(rec_buf, bytes, pad);
                *out_len = i64::try_from(res.actual_len.unwrap_or(bytes.len())).unwrap_or(0);
            }
            if read_kind != 2
                && let Some(sk) = res.slot_key
            {
                *out_rel = i64::try_from(sk.get()).unwrap_or(-1);
            }
            res.status
        }
        ConnectorEngine::Indexed(isam) => execute_isam_read(
            isam,
            rec_buf,
            pad,
            read_kind,
            key_idx,
            explicit_key,
            out_len,
        ),
    }
}

/// Reads one line directly from `BidirectionalCommand` or `KeyboardStdin` when attached.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `rec_buf` - Destination `FD` record buffer.
/// * `pad` - Trailing pad byte.
/// * `read_kind` - `0 = Next`.
/// * `out_len` - Output actual record length.
fn try_read_special_pipe(
    conn: &mut ManagedConnector,
    rec_buf: &mut [u8],
    pad: u8,
    read_kind: i32,
    out_len: &mut i64,
) -> Option<FileStatusCode> {
    match &mut conn.pipe {
        Some(PipeAttachment::BidirectionalCommand { child, reader, .. }) => {
            if read_kind != 0 {
                return Some(FileStatusKind::ReadWrongOpenMode47.code());
            }
            drop(child.stdin.take());
            let mut raw = Vec::new();
            let Ok(n) = reader.read_until(b'\n', &mut raw) else {
                return Some(FileStatusKind::PermanentError30.code());
            };
            if n == 0 {
                return Some(FileStatusKind::AtEnd10.code());
            }
            let payload = strip_line_ending(&raw);
            copy_record_into_fd(rec_buf, payload, pad);
            *out_len = i64::try_from(payload.len().min(rec_buf.len())).unwrap_or(0);
            Some(FileStatusKind::Success00.code())
        }
        Some(PipeAttachment::StandardStream {
            device: StandardDevice::KeyboardStdin,
            ..
        }) => {
            if read_kind != 0 {
                return Some(FileStatusKind::ReadWrongOpenMode47.code());
            }
            let mut raw = Vec::new();
            let Ok(n) = io::stdin().lock().read_until(b'\n', &mut raw) else {
                return Some(FileStatusKind::PermanentError30.code());
            };
            if n == 0 {
                return Some(FileStatusKind::AtEnd10.code());
            }
            let payload = strip_line_ending(&raw);
            copy_record_into_fd(rec_buf, payload, pad);
            *out_len = i64::try_from(payload.len().min(rec_buf.len())).unwrap_or(0);
            Some(FileStatusKind::Success00.code())
        }
        _ => None,
    }
}

/// Strips a trailing `\r\n` or `\n` from `raw`.
///
/// # Arguments
///
/// * `raw` - Raw line bytes.
fn strip_line_ending(raw: &[u8]) -> &[u8] {
    let s = raw.strip_suffix(b"\n").unwrap_or(raw);
    s.strip_suffix(b"\r").unwrap_or(s)
}

/// Executes sequential or keyed `READ` on an [`IsamRuntimeAdapter`].
///
/// # Arguments
///
/// * `isam` - Mutable ISAM adapter.
/// * `rec_buf` - Destination `FD` record buffer.
/// * `pad` - Trailing pad byte.
/// * `read_kind` - `0 = Next`, `1 = Previous`, `2 = Random`.
/// * `key_idx` - Key index (`0 = primary`, `1.. = alternate`).
/// * `explicit_key` - Optional explicit `KEY IS` slice.
/// * `out_len` - Output actual record length.
fn execute_isam_read(
    isam: &mut IsamRuntimeAdapter,
    rec_buf: &mut [u8],
    pad: u8,
    read_kind: i32,
    key_idx: u16,
    explicit_key: Option<&[u8]>,
    out_len: &mut i64,
) -> FileStatusCode {
    if read_kind == 2 {
        let key_handle = resolve_isam_key_id(key_idx);
        let Ok(kspec) = isam.schema.key_spec(key_handle) else {
            return FileStatusKind::RecordNotFound23.code();
        };
        let full_len = kspec.total_byte_len();
        let raw_key = build_full_isam_key(kspec, rec_buf, explicit_key, full_len);
        match isam.file.read_by_key(key_handle, &raw_key) {
            Ok((kind, rec_opt)) => {
                if kind.code().is_success() {
                    isam.active_kor = key_idx;
                }
                if let Some(bytes) = &rec_opt {
                    copy_record_into_fd(rec_buf, bytes, pad);
                    *out_len = i64::try_from(bytes.len()).unwrap_or(0);
                }
                kind.code()
            }
            Err(_) => FileStatusKind::PermanentError30.code(),
        }
    } else {
        let step = if read_kind == 1 {
            isam.file.read_previous()
        } else {
            isam.file.read_next()
        };
        match step {
            Ok((kind, Some(bytes))) => {
                copy_record_into_fd(rec_buf, &bytes, pad);
                *out_len = i64::try_from(bytes.len()).unwrap_or(0);
                kind.code()
            }
            Ok((kind, None)) => kind.code(),
            Err(_) => FileStatusKind::PermanentError30.code(),
        }
    }
}

/// Executes `WRITE` against `conn`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `rec_slice` - Record payload to write.
/// * `adv_kind` - `0=Default`, `1=BeforeLines`, `2=AfterLines`, `3=BeforePage`, `4=AfterPage`.
/// * `adv_count` - Advancing line count.
/// * `rel_key_in` - 1-based `RELATIVE KEY`.
/// * `out_rel` - Output updated `RELATIVE KEY`.
/// * `out_lc` - Output updated `LINAGE-COUNTER`.
/// * `out_eop` - Output `AT END-OF-PAGE` flag.
#[expect(
    clippy::too_many_arguments,
    reason = "Unified WRITE dispatcher across all four COBOL file organizations."
)]
fn execute_write_on_connector(
    conn: &mut ManagedConnector,
    rec_slice: &[u8],
    adv_kind: i32,
    adv_count: i64,
    rel_key_in: i64,
    out_rel: &mut i64,
    out_lc: &mut i64,
    out_eop: &mut bool,
) -> FileStatusCode {
    if let Some(PipeAttachment::BidirectionalCommand { child, .. }) = &mut conn.pipe {
        let trimmed_end = rec_slice
            .iter()
            .rposition(|&b| b != b' ')
            .map_or(0, |i| i + 1);
        if let Some(sin) = child.stdin.as_mut() {
            if let Some(line_bytes) = rec_slice.get(..trimmed_end) {
                let _ = sin.write_all(line_bytes);
            }
            let _ = sin.write_all(b"\n");
            let _ = sin.flush();
        }
        return FileStatusKind::Success00.code();
    }
    let adv_spec = decode_advancing_spec(adv_kind, adv_count, conn.spec.print_mode);
    let status = match &mut conn.engine {
        ConnectorEngine::Sequential(seq) => {
            let res = seq.write_record(rec_slice, adv_spec);
            *out_eop = res.page_overflow == PageOverflowOutcome::EndOfPageReached;
            if let Some(lc) = res.linage_counter {
                *out_lc = i64::try_from(lc).unwrap_or(-1);
            }
            res.status
        }
        ConnectorEngine::LineSequential(ls) => {
            let ls_adv = if adv_kind == 0 {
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
                    *out_rel = i64::try_from(sk.get()).unwrap_or(-1);
                }
                res.status
            } else {
                let raw_slot = u64::try_from(rel_key_in).unwrap_or(0);
                rel.write_keyed(raw_slot, rec_slice).status
            }
        }
        ConnectorEngine::Indexed(isam) => execute_isam_write(isam, rec_slice),
    };
    if is_status_success(status) {
        if let Some(pipe) = &mut conn.pipe {
            sync_pipe_attachment(pipe);
        }
        maybe_sync_connector(&mut conn.engine);
    }
    status
}

/// Flushes buffered data to OS storage when `COB_SYNC` is enabled.
///
/// # Arguments
///
/// * `engine` - Active [`ConnectorEngine`].
fn maybe_sync_connector(engine: &mut ConnectorEngine) {
    let sync_raw = RuntimeEnvLookup.get_var("COB_SYNC");
    let sync_on = env_flag_enabled(&RuntimeEnvLookup, "COB_SYNC")
        || sync_raw
            .as_deref()
            .is_some_and(|v| matches!(v.trim(), "P" | "p" | "S" | "s"));
    if !sync_on {
        return;
    }
    match engine {
        ConnectorEngine::Sequential(seq) => {
            let _ = seq.sync_flush();
        }
        ConnectorEngine::LineSequential(ls) => {
            let _ = ls.sync_flush();
        }
        ConnectorEngine::Relative(rel) => {
            let _ = rel.sync_flush();
        }
        ConnectorEngine::Indexed(_) => {}
    }
}

/// Executes `WRITE` on an [`IsamRuntimeAdapter`].
///
/// # Arguments
///
/// * `isam` - Mutable ISAM adapter.
/// * `rec_slice` - Record payload.
fn execute_isam_write(isam: &mut IsamRuntimeAdapter, rec_slice: &[u8]) -> FileStatusCode {
    match isam.file.write(rec_slice) {
        Ok(kind) => kind.code(),
        Err(_) => FileStatusKind::PermanentError30.code(),
    }
}

/// Executes `REWRITE` against `conn`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `rec_slice` - Replacement record payload.
/// * `rel_key_in` - 1-based `RELATIVE KEY`.
fn execute_rewrite_on_connector(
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
            Ok(kind) => kind.code(),
            Err(_) => FileStatusKind::PermanentError30.code(),
        },
    };
    if is_status_success(status) {
        maybe_sync_connector(&mut conn.engine);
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
fn execute_delete_on_connector(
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
            match res {
                Ok(kind) => kind.code(),
                Err(_) => FileStatusKind::PermanentError30.code(),
            }
        }
    };
    if is_status_success(status) {
        maybe_sync_connector(&mut conn.engine);
    }
    status
}

/// Executes physical `DELETE FILE` on `conn`, returning both raw 2-byte status (`'05'` or `[b'9', 13]`) and logical [`FileStatusCode`].
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `dyn_opt` - Optional dynamic `ASSIGN` bytes.
/// * `locks` - Intra-process [`FileLockRegistry`].
fn execute_delete_physical(
    conn: &mut ManagedConnector,
    dyn_opt: Option<&[u8]>,
    locks: &FileLockRegistry,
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
    if let coblang_fileio::LockOutcome::Denied(kind) =
        locks.register_open(&path, conn.lock_id, LockMode::Exclusive)
    {
        let code = kind.code();
        return (*code.as_bytes(), code);
    }
    locks.unregister_close(&path, conn.lock_id);

    let missing_policy = if conn.ext.dialect == FileDialectProfile::MicroFocus {
        DeleteFileMissingPolicy::MfExtended9_013
    } else {
        DeleteFileMissingPolicy::Status05
    };
    if !path.exists() {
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
    let Ok(lf) = acquire_os_flock(&path, true) else {
        let code = FileStatusKind::FileSharingConflict61.code();
        return (*code.as_bytes(), code);
    };
    release_os_flock(lf);
    match fs::remove_file(&path) {
        Ok(()) => {
            let code = FileStatusKind::Success00.code();
            (*code.as_bytes(), code)
        }
        Err(_) => {
            let code = FileStatusKind::OpenPermissionDenied37.code();
            (*code.as_bytes(), code)
        }
    }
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
fn execute_start_on_connector(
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
            5 => {
                let Ok(first_slot) = RelativeSlotKey::try_new(1) else {
                    return FileStatusKind::RecordNotFound23.code();
                };
                rel.start(StartRelation::GreaterOrEqual, first_slot.get())
            }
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
fn execute_isam_start(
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
fn find_collation_extreme_byte(collating: &CollatingSequence, want_max: bool) -> u8 {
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
fn build_full_isam_key(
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
fn extract_segments_from_record(kspec: &KeySpec, record: &[u8]) -> Vec<u8> {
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
fn copy_record_into_fd(dst: &mut [u8], src: &[u8], pad_byte: u8) {
    let n = src.len().min(dst.len());
    for (d, &s) in dst.iter_mut().zip(src.iter().take(n)) {
        *d = s;
    }
    if let Some(tail) = dst.get_mut(n..) {
        tail.fill(pad_byte);
    }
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
unsafe fn store_status_if_present(status_ptr: *mut u8, code: FileStatusCode) {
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
fn record_fatal_error(st: &mut FileIoThreadState, conn_key: &str, code: FileStatusCode) {
    let verb_name = with_global_runtime(|rt| {
        let raw = rt.exceptions().exception_statement_31();
        String::from(String::from_utf8_lossy(&raw).trim())
    });
    let (file_name, assign_label, extra_line) = if let Some(conn) = st.connectors.get_mut(conn_key)
    {
        (
            conn.spec.file_name.clone(),
            conn.last_assign_display.clone(),
            conn.pending_diag_note.take(),
        )
    } else {
        (String::from(conn_key), String::from("''"), None)
    };
    st.last_fatal = Some(FatalFileError {
        file_name,
        code,
        assign_label,
        verb_name,
        extra_line,
    });
}

/// Computes the final `POST_IO_*` return code for MLIR structured control-flow dispatch.
///
/// # Arguments
///
/// * `st` - Thread file state (records `last_fatal` on `POST_IO_FATAL_ABORT`).
/// * `conn_key` - Connector registry key.
/// * `code` - Completed [`FileStatusCode`].
/// * `effective_mode` - Active or attempted [`OpenMode`].
/// * `verb_flavor` - `0=plain`, `1=AT END`, `2=INVALID KEY`, `3=WRITE EOP`, `4=DELETE FILE ON EXCEPTION`.
/// * `inline_flags` - Bitmask of `INLINE_FLAG_HAS_ON` and `INLINE_FLAG_HAS_NOT_ON`.
/// * `has_status_item` - Whether `FILE STATUS` was declared on the connector.
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
/// * `reached_eop` - Whether `WRITE` reached `LINAGE` `END-OF-PAGE`.
#[expect(
    clippy::too_many_arguments,
    reason = "Complete post-I/O decision inputs across inline clauses, DECLARATIVES, and FILE STATUS."
)]
fn finalize_post_io(
    st: &mut FileIoThreadState,
    conn_key: &str,
    code: FileStatusCode,
    effective_mode: Option<OpenMode>,
    verb_flavor: i32,
    inline_flags: i32,
    has_status_item: bool,
    decl_mask: i32,
    reached_eop: bool,
) -> i32 {
    let has_on = (inline_flags & INLINE_FLAG_HAS_ON) != 0;
    let has_not_on = (inline_flags & INLINE_FLAG_HAS_NOT_ON) != 0;
    let file_name = st
        .connectors
        .get(conn_key)
        .map_or_else(|| String::from(conn_key), |c| c.spec.file_name.clone());
    if *code.as_bytes() != *b"00" && !has_status_item {
        crate::m13_abi::note_io_exception(*code.as_bytes(), &file_name);
    }

    if verb_flavor == 4 {
        return if code == FileStatusKind::Success00.code() {
            if has_not_on {
                POST_IO_FIRE_NOT_INVALID_KEY
            } else {
                POST_IO_CONTINUE
            }
        } else if has_on {
            POST_IO_FIRE_INVALID_KEY
        } else if is_status_success(code) {
            POST_IO_CONTINUE
        } else if let Some(decl_rc) = select_matching_declarative_rc(decl_mask, effective_mode) {
            decl_rc
        } else if has_status_item {
            POST_IO_CONTINUE
        } else {
            record_fatal_error(st, conn_key, code);
            POST_IO_FATAL_ABORT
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

    match resolve_post_io_action(&file_name, kind, handlers) {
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
const fn select_matching_declarative_rc(decl_mask: i32, mode: Option<OpenMode>) -> Option<i32> {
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
fn is_status_success(code: FileStatusCode) -> bool {
    code.as_bytes().first().copied() == Some(b'0')
}

/// Maps a 2-byte [`FileStatusCode`] back to its [`FileStatusKind`] variant.
///
/// # Arguments
///
/// * `code` - 2-byte [`FileStatusCode`].
fn status_code_to_kind(code: FileStatusCode) -> FileStatusKind {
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
const fn decode_open_mode(code: i32) -> OpenMode {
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
const fn decode_close_disp(code: i32) -> CloseDisposition {
    match code {
        1 => CloseDisposition::WithLock,
        2 => CloseDisposition::NoRewind,
        3 | 4 => CloseDisposition::ReelUnit,
        _ => CloseDisposition::Normal,
    }
}

/// Maps `0..=4` to [`ReadLockPolicy`].
///
/// # Arguments
///
/// * `code` - ABI integer code.
const fn decode_read_lock(code: i32) -> ReadLockPolicy {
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
fn decode_advancing_spec(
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
const fn decode_rel_start_relation(code: i32) -> StartRelation {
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
const fn decode_isam_start_relation(code: i32) -> IsamStartRelation {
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
fn resolve_isam_key_id(key_idx: u16) -> KeyIndexId {
    if key_idx == 0 {
        KeyIndexId::PRIMARY
    } else {
        KeyIndexId::alternate(key_idx - 1).unwrap_or(KeyIndexId::PRIMARY)
    }
}
