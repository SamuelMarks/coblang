//! Clean-room C-ABI lifecycle, module-frame, subprogram resolution/invocation, signal regime,
//! stdio redirection, parameter/field C-API inspection, and `cob_alloc_base` entrypoints.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs::File;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use std::fs::OpenOptions;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicPtr, AtomicU8, AtomicU64, AtomicUsize, Ordering,
};
use std::sync::{Mutex, MutexGuard, OnceLock};

use coblang_common::DigitCount;
use coblang_decimal::{FixedDecimal, HighOrderPolicy, RoundingMode};
use coblang_dynload::{
    ResolvedTargetKind, SymbolVisibilityScope, apply_env_preloads, canonical_owner_for_target,
    is_entry_point_missing_error, lookup_registered_code_ptr, resolve_dynamic_module_external_only,
    resolve_dynamic_module_for_caller,
};
use coblang_intrinsics::IntrinsicId;
use coblang_pic::{
    InspectMatchKind, decode_numeric_field, format_field_for_display, store_decimal_to_field,
};
use coblang_rt_core::exceptions::{ExceptionCode, ExceptionSeverity};
use coblang_rt_core::with_global_runtime;

use crate::cob_field_decimal_abi::cob_move;
use crate::cob_types::{
    COB_FLAG_BINARY_SWAP, COB_FLAG_HAVE_SIGN, COB_FLAG_JUSTIFIED, COB_FLAG_REAL_BINARY,
    COB_FLAG_SIGN_LEADING, COB_FLAG_SIGN_SEPARATE, COB_TYPE_ALPHANUMERIC, COB_TYPE_GROUP,
    COB_TYPE_NUMERIC_BINARY, COB_TYPE_NUMERIC_COMP5, COB_TYPE_NUMERIC_DISPLAY,
    COB_TYPE_NUMERIC_EDITED, CobField, CobFieldAttr, CobModule, cob_attr_to_move_desc,
    is_numeric_cob_type,
};
use crate::m11_abi::cob_malloc;
use crate::{
    cob_init, cob_tidy, coblang_rt_enter_call, coblang_rt_leave_call, coblang_rt_prepare_stop_run,
};

/// `cob_set_runtime_option` selector rescanning `COB_*` environment variables.
pub const COB_SET_RUNTIME_RESCAN_ENV: i32 = 2;
/// `cob_set_runtime_option` selector redirecting runtime `stdin` to a C `FILE *`.
pub const COB_SET_RUNTIME_STDIN_FILE: i32 = 3;
/// `cob_set_runtime_option` selector redirecting runtime `stdout` to a C `FILE *`.
pub const COB_SET_RUNTIME_STDOUT_FILE: i32 = 4;
/// `cob_set_runtime_option` selector redirecting runtime `stderr` to a C `FILE *`.
pub const COB_SET_RUNTIME_STDERR_FILE: i32 = 5;

/// POSIX `SIGSEGV` signal number (`11`).
const POSIX_SIGSEGV: c_int = 11;
/// POSIX `SIGPIPE` signal number (`13`).
const POSIX_SIGPIPE: c_int = 13;

/// Bit `63` in `packed_meta` word indicating explicit COBOL parameter attribute encoding.
pub const META_EXPLICIT_ATTR_BIT: u64 = 1_u64 << 63;
/// Bit `57` in explicit `packed_meta` word indicating `BY VALUE` copy-buffer pointer.
pub const META_BY_VALUE_COPY_PTR_BIT: u64 = 1_u64 << 57;

/// Exported C-ABI `cob_call_params` global (`int32_t`-compatible atomic).
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_call_params` C-ABI global integer symbol."
)]
#[unsafe(no_mangle)]
pub static cob_call_params: AtomicI32 = AtomicI32::new(0);

/// Parameter count installed exclusively for an active companion-C callee (`-1` when none).
static UNCONSUMED_C_CALLEE_CP: AtomicI32 = AtomicI32::new(-1);

/// Async-signal-safe flag mirroring `CAbiRuntimeState::stop_run_exit_enabled`.
static SIGNAL_EXIT_ENABLED: AtomicBool = AtomicBool::new(true);
/// Async-signal-safe re-entrancy guard preventing recursive dump attempts if a nested signal fires.
static IN_FATAL_SIG_DUMP: AtomicBool = AtomicBool::new(false);
/// Async-signal-safe `sigjmp_buf` pointer when `cob_call_with_exception_check` is active.
static ACTIVE_JMP_ENV: AtomicPtr<c_void> = AtomicPtr::new(core::ptr::null_mut());
/// Async-signal-safe `siglongjmp` bridge callback pointer when `cob_call_with_exception_check` is active.
static ACTIVE_JMP_FN: AtomicPtr<()> = AtomicPtr::new(core::ptr::null_mut());
/// Async-signal-safe most recent signal number caught by [`cob_sig_handler`].
static LAST_CAUGHT_SIGNAL: AtomicI32 = AtomicI32::new(0);
/// Async-signal-safe byte length of [`LAST_SIGNAL_LOC_BYTES`].
static LAST_SIGNAL_LOC_LEN: AtomicUsize = AtomicUsize::new(0);
/// Async-signal-safe `<file>:<line>` location buffer read by [`cob_sig_handler`].
static LAST_SIGNAL_LOC_BYTES: [AtomicU8; 128] = [const { AtomicU8::new(0) }; 128];

/// Nesting depth of active WebAssembly `cob_call_with_exception_check` guards (`0` when inactive).
static WASM_EXCEPTION_CHECK_DEPTH: AtomicUsize = AtomicUsize::new(0);
/// Pending WebAssembly non-local exception-check jump status (`0` = none, `1` = `STOP RUN`, `2` = fatal error, `4` = signal).
static WASM_PENDING_JMP_CODE: AtomicI32 = AtomicI32::new(0);

/// Returns `true` when an active WebAssembly `cob_call_with_exception_check` frame has intercepted a non-local exit or signal.
#[must_use]
pub fn has_pending_wasm_exception_jump() -> bool {
    WASM_PENDING_JMP_CODE.load(Ordering::SeqCst) != 0
}

#[cfg(target_family = "wasm")]
use crate::cob_gcobol_posix_abi::wasi_c_compat::signal;

#[cfg(any(unix, windows))]
#[expect(
    unsafe_code,
    reason = "Audited POSIX `signal`, `dup`, `dup2`, `close`, `fileno`, `fflush`, `write`, and `_exit` declarations."
)]
unsafe extern "C" {
    /// Installs POSIX signal handler `func` for `sig`, returning the previous disposition.
    ///
    /// # Arguments
    ///
    /// * `sig` - POSIX signal number.
    /// * `func` - Handler function address (`0` for `SIG_DFL`, `1` for `SIG_IGN`).
    fn signal(sig: c_int, func: usize) -> usize;
    /// Duplicates open file descriptor `oldfd`.
    ///
    /// # Arguments
    ///
    /// * `oldfd` - Source POSIX/UCRT file descriptor.
    #[cfg_attr(windows, link_name = "_dup")]
    fn dup(oldfd: c_int) -> c_int;
    /// Duplicates `oldfd` onto target descriptor `newfd`.
    ///
    /// # Arguments
    ///
    /// * `oldfd` - Source POSIX/UCRT file descriptor.
    /// * `newfd` - Target POSIX/UCRT file descriptor.
    #[cfg_attr(windows, link_name = "_dup2")]
    fn dup2(oldfd: c_int, newfd: c_int) -> c_int;
    /// Closes open POSIX/UCRT file descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - File descriptor to close.
    #[cfg_attr(windows, link_name = "_close")]
    fn close(fd: c_int) -> c_int;
    /// Extracts the underlying file descriptor from `FILE *` `stream`.
    ///
    /// # Arguments
    ///
    /// * `stream` - Standard C `FILE *` pointer.
    #[cfg_attr(windows, link_name = "_fileno")]
    fn fileno(stream: *mut c_void) -> c_int;
    /// Flushes buffered C output on `stream` (or all streams when null).
    ///
    /// # Arguments
    ///
    /// * `stream` - Standard C `FILE *` pointer, or null.
    fn fflush(stream: *mut c_void) -> c_int;
    /// Writes `count` bytes from `buf` to file descriptor `fd` on Unix.
    ///
    /// # Arguments
    ///
    /// * `fd` - Target POSIX file descriptor.
    /// * `buf` - Source byte buffer pointer.
    /// * `count` - Number of bytes to write.
    #[cfg(unix)]
    fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    /// Writes `count` bytes from `buf` to file descriptor `fd` on Windows UCRT.
    ///
    /// # Arguments
    ///
    /// * `fd` - Target UCRT file descriptor.
    /// * `buf` - Source byte buffer pointer.
    /// * `count` - Number of bytes to write.
    #[cfg(windows)]
    fn _write(fd: c_int, buf: *const c_void, count: core::ffi::c_uint) -> c_int;
    /// Associates a UCRT descriptor with a raw Win32 OS `HANDLE`.
    ///
    /// # Arguments
    ///
    /// * `osfhandle` - Raw Win32 handle.
    /// * `flags` - UCRT open flags (`0`).
    #[cfg(windows)]
    fn _open_osfhandle(osfhandle: isize, flags: c_int) -> c_int;
    /// Terminates the calling process immediately without flushing C/Rust stdio buffers (async-signal-safe).
    ///
    /// # Arguments
    ///
    /// * `status` - Process exit status code.
    fn _exit(status: c_int) -> !;
    /// Flushes LLVM coverage counters before raw `_exit` when compiled under `cargo llvm-cov`.
    #[cfg(coverage)]
    fn __llvm_profile_write_file() -> c_int;
}

/// Non-local C jump bridge callback signature (`void (*)(void *env, int code)`).
type SiglongjmpBridgeFn = unsafe extern "C" fn(*mut c_void, c_int);

/// Pointer-free scalar copy of [`CobFieldAttr`] stored in [`ActiveModuleFrame`] so [`CAbiRuntimeState`] is `Send`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScalarParamAttr {
    /// Field storage type code (`COB_TYPE_*`).
    pub field_type: u8,
    /// Declared decimal digit count.
    pub digits: u8,
    /// Signed decimal scale factor.
    pub scale: i16,
    /// Bitwise sign/justified/blank-zero/endian flags (`COB_FLAG_*`).
    pub flags: u8,
}

impl Default for ScalarParamAttr {
    /// Creates a default unsigned alphanumeric [`ScalarParamAttr`].
    fn default() -> Self {
        Self {
            field_type: COB_TYPE_ALPHANUMERIC,
            digits: 0,
            scale: 0,
            flags: 0,
        }
    }
}

impl ScalarParamAttr {
    /// Captures the scalar metadata fields of `attr`.
    ///
    /// # Arguments
    ///
    /// * `attr` - Source [`CobFieldAttr`] descriptor.
    #[must_use]
    pub const fn from_cob_attr(attr: CobFieldAttr) -> Self {
        Self {
            field_type: attr.field_type,
            digits: attr.digits,
            scale: attr.scale,
            flags: attr.flags,
        }
    }

    /// Reconstructs a [`CobFieldAttr`] with a null `pic_ptr`.
    #[must_use]
    pub const fn to_cob_attr(self) -> CobFieldAttr {
        CobFieldAttr {
            field_type: self.field_type,
            digits: self.digits,
            scale: self.scale,
            flags: self.flags,
            pic_ptr: core::ptr::null(),
        }
    }
}

/// Active module call-frame metadata pushed by [`cob_module_enter`] or [`cob_call`].
#[derive(Debug, Clone, Default)]
pub struct ActiveModuleFrame {
    /// Raw address of caller's [`CobModule`] (`0` when synthesized by [`cob_call`]).
    pub module_ptr: usize,
    /// Logical COBOL `PROGRAM-ID` or subprogram name.
    pub module_name: String,
    /// Active source file path (`cob_set_location`).
    pub source_file: String,
    /// Active section name (`cob_set_location`).
    pub section: String,
    /// Active paragraph name (`cob_set_location`).
    pub paragraph: String,
    /// Active verb name (`cob_set_location`).
    pub statement: String,
    /// Active 1-based source line (`cob_set_location`).
    pub line: u32,
    /// Raw parameter pointers passed to this frame.
    pub param_ptrs: Vec<usize>,
    /// Declared or observed byte lengths of parameters passed to this frame.
    pub param_sizes: Vec<usize>,
    /// Optional per-parameter [`ScalarParamAttr`] descriptors for `cob_get_param_*` C-API reflection.
    pub param_attrs: Vec<ScalarParamAttr>,
    /// Per-parameter constant/passing kind (`0`=REF, `1`=LITERAL, `2`=BY VALUE, `3`=BY CONTENT).
    pub param_constants: Vec<u8>,
    /// Frame-owned buffers backing `BY VALUE` scalar arguments inspected through `cob_get_*_param`.
    pub owned_by_val_bufs: Vec<Box<[u8]>>,
    /// Per-parameter raw 64-bit scalar word for COBOL `BY VALUE` formal materialization (`None` for reference/copy).
    pub cobol_scalar_by_val: Vec<Option<u64>>,
    /// Saved `cob_call_params` value prior to entering this frame.
    pub prev_call_params: i32,
    /// Whether an extra synthetic caller frame was pushed beneath this frame.
    pub pushed_root_caller: bool,
    /// Saved `BY REFERENCE` `ANY NUMERIC` caller storage descriptors requiring exit writeback (`0152`).
    pub any_numeric_writebacks: Vec<AnyNumericWriteback>,
}

/// Saved caller buffer address and length for an `ANY NUMERIC` `BY REFERENCE` parameter (`0152`).
#[derive(Debug, Clone, Copy)]
pub struct AnyNumericWriteback {
    /// Zero-based formal parameter index.
    pub param_idx: usize,
    /// Original caller numeric storage address (`!= 0`).
    pub orig_ptr: usize,
    /// Original caller numeric storage byte length (`> 0`).
    pub orig_size: usize,
    /// Index of the coerced display buffer inside `ActiveModuleFrame::owned_by_val_bufs`.
    pub buf_idx: usize,
}

/// Staged `cob_string_*` C-ABI session state.
#[derive(Debug, Clone, Default)]
pub struct CobStringAbiSession {
    /// Destination `*mut CobField` address (`0` when inactive).
    pub dst_field_addr: usize,
    /// Optional `WITH POINTER` `*mut CobField` address (`0` when omitted).
    pub ptr_field_addr: usize,
    /// Current delimiter bytes (`None` = `DELIMITED BY SIZE`).
    pub active_delim: Option<Vec<u8>>,
    /// Staged `(source_bytes, optional_delimiter)` pieces.
    pub pieces: Vec<(Vec<u8>, Option<Vec<u8>>)>,
}

/// Staged `INTO` receiver slot for `cob_unstring_*`.
#[derive(Debug, Clone, Copy)]
pub struct StagedUnstringInto {
    /// Destination `*mut CobField` address.
    pub dst_addr: usize,
    /// Optional `DELIMITER IN` `*mut CobField` address (`0` when null).
    pub dlm_addr: usize,
    /// Optional `COUNT IN` `*mut CobField` address (`0` when null).
    pub cnt_addr: usize,
}

/// Staged `cob_unstring_*` C-ABI session state.
#[derive(Debug, Clone, Default)]
pub struct CobUnstringAbiSession {
    /// Normalized source bytes.
    pub src_bytes: Vec<u8>,
    /// Optional `WITH POINTER` `*mut CobField` address (`0` when null).
    pub ptr_field_addr: usize,
    /// Optional `TALLYING IN` `*mut CobField` address (`0` when null).
    pub tally_field_addr: usize,
    /// Staged `(pattern_bytes, is_all_repeated)` delimiters.
    pub delimiters: Vec<(Vec<u8>, bool)>,
    /// Staged `INTO` destination descriptors.
    pub into_slots: Vec<StagedUnstringInto>,
}

/// Staged clause inside [`CobInspectAbiSession`].
#[derive(Debug, Clone)]
pub enum StagedAbiInspectOp {
    /// `TALLYING` clause incrementing `counter_field_addr`.
    Tally {
        /// Target `*mut CobField` counter address.
        counter_field_addr: usize,
        /// Match mode (`Characters`, `All`, `Leading`, `First`, `Trailing`).
        kind: InspectMatchKind,
        /// Pattern bytes (empty for `Characters`).
        pattern: Vec<u8>,
        /// Optional `AFTER INITIAL` bound.
        after: Option<Vec<u8>>,
        /// Optional `BEFORE INITIAL` bound.
        before: Option<Vec<u8>>,
    },
    /// `REPLACING` clause mutating the `INSPECT` target in place.
    Replace {
        /// Match mode (`Characters`, `All`, `Leading`, `First`, `Trailing`).
        kind: InspectMatchKind,
        /// Pattern bytes (empty for `Characters`).
        pattern: Vec<u8>,
        /// Replacement bytes (`BY ...`).
        by: Vec<u8>,
        /// Optional `AFTER INITIAL` bound.
        after: Option<Vec<u8>>,
        /// Optional `BEFORE INITIAL` bound.
        before: Option<Vec<u8>>,
    },
    /// `CONVERTING` clause translating `from` -> `to`.
    Convert {
        /// Source alphabet bytes.
        from: Vec<u8>,
        /// Replacement alphabet bytes.
        to: Vec<u8>,
        /// Optional `AFTER INITIAL` bound.
        after: Option<Vec<u8>>,
        /// Optional `BEFORE INITIAL` bound.
        before: Option<Vec<u8>>,
    },
}

/// Staged `cob_inspect_*` C-ABI session state.
#[derive(Debug, Clone, Default)]
pub struct CobInspectAbiSession {
    /// Target `*mut CobField` address (`0` when inactive).
    pub target_field_addr: usize,
    /// Non-zero when initialized in `REPLACING` mode (`cob_inspect_init(_, 1)`).
    pub replacing_mode: bool,
    /// Pending `BEFORE INITIAL` bytes for the current sub-clause.
    pub pending_before: Option<Vec<u8>>,
    /// Pending `AFTER INITIAL` bytes for the current sub-clause.
    pub pending_after: Option<Vec<u8>>,
    /// Staged `TALLYING` / `REPLACING` / `CONVERTING` operations.
    pub ops: Vec<StagedAbiInspectOp>,
}

/// Open byte-stream file entry managed by `CBL_OPEN_FILE` / `CBL_CREATE_FILE`.
#[derive(Debug)]
pub enum OpenByteStreamFile {
    /// Underlying OS [`File`] handle.
    OsFile(File),
    /// Virtual or delegated host-FS byte-stream entry on freestanding WebAssembly / `MemoryVfs`.
    VfsFile {
        /// Normalized virtual or delegated file path.
        path: std::path::PathBuf,
        /// Whether write operations are permitted on this handle (`access_mode` `2` or `3`).
        writable: bool,
    },
    /// Portable POSIX pseudo-character device (`false` = `/dev/null` / `NUL`; `true` = `/dev/zero`).
    VirtualDevice {
        /// When `true` (`/dev/zero`), reads fill the buffer with `0x00` and return `0`;
        /// when `false` (`/dev/null` / `NUL`), reads return `10` (EOF).
        reads_zero_bytes: bool,
    },
}

/// Captured call-stack snapshot allocated by `CBL_GET_PROGRAM_INFO` function `0` (`flags & 1 != 0`).
#[derive(Debug, Clone, Default)]
pub struct GpiCallStackSnapshot {
    /// Caller program names from innermost caller outward toward root.
    pub callers: Vec<String>,
    /// Zero-based cursor incremented by `CBL_GET_PROGRAM_INFO` function `2`.
    pub cursor: usize,
}

/// Process-wide C-ABI frame, staging, signal, stdio-redirection, and reflection table.
#[derive(Debug)]
pub struct CAbiRuntimeState {
    /// Active [`CobModule`] / [`cob_call`] frame stack.
    pub module_stack: Vec<ActiveModuleFrame>,
    /// Most recent unresolved module name for [`cob_call_error`].
    pub last_unresolved_call: String,
    /// Controls whether [`cob_stop_run`] terminates the OS process (`true` in production).
    pub stop_run_exit_enabled: bool,
    /// Open `CBL_*_FILE` byte-stream handles keyed by non-zero 32-bit handle ID.
    pub byte_files: BTreeMap<u32, OpenByteStreamFile>,
    /// Next monotonic handle ID for `CBL_OPEN_FILE` / `CBL_CREATE_FILE`.
    pub next_file_handle: u32,
    /// Active `cob_string_*` staging state.
    pub string_session: CobStringAbiSession,
    /// Active `cob_unstring_*` staging state.
    pub unstring_session: CobUnstringAbiSession,
    /// Active `cob_inspect_*` staging state.
    pub inspect_session: CobInspectAbiSession,
    /// Negative lookup cache of `(target_name, caller_name, COB_LIBRARY_PATH)`.
    pub unresolved_cache: BTreeSet<(String, Option<String>, Option<String>)>,
    /// Internal lifecycle bitflags (`bit 0` = C host active, `bit 1` = preloads scanned, `bit 2` = exit procs running).
    pub lifecycle_bits: u8,
    /// Raw `argc` passed to `cob_init_c_abi` (`CBL_GC_HOSTED` `"argc"`).
    pub c_host_argc: i32,
    /// Raw `argv` pointer passed to `cob_init_c_abi` (`CBL_GC_HOSTED` `"argv"`).
    pub c_host_argv: usize,
    /// Last exit/return/signal code reported by [`cob_last_exit_code`].
    pub last_exit_code: i32,
    /// Last NUL-terminated error message buffer backing [`cob_last_runtime_error`].
    pub last_error_cstr: CString,
    /// Saved original file descriptors `[stdin, stdout, stderr]` (`-1` when not redirected).
    pub saved_stdio_fds: [c_int; 3],
    /// WASI redirected Rust [`File`] streams `[stdin, stdout, stderr]` for `COB_STD*_FILE`.
    #[cfg(target_os = "wasi")]
    pub wasm_stdio_rust_files: [Option<File>; 3],
    /// WASI redirected C `FILE *` pointers `[stdin, stdout, stderr]` for `cob_set_runtime_option`.
    #[cfg(target_family = "wasm")]
    pub wasm_stdio_c_files: [usize; 3],
    /// Freestanding WASI Preview 1 file descriptors `[stdin, stdout, stderr]` (`-1` when not redirected).
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    pub wasm_stdio_pal_fds: [i32; 3],
    /// Saved prior signal handlers `[(signum, old_handler)]` installed by runtime init.
    pub saved_sig_handlers: Vec<(c_int, usize)>,
    /// Registered `CBL_EXIT_PROC` `(function_addr, priority)` pairs (invoked LIFO on run-unit exit).
    pub exit_procs: Vec<(usize, u8)>,
    /// Currently executing `CBL_EXIT_PROC` `(function_addr, priority)` pair so self-queries (`op = 2`) succeed.
    pub active_exit_proc: Option<(usize, u8)>,
    /// Registered `CBL_ERROR_PROC` function addresses (invoked LIFO on unhandled fatal error).
    pub error_procs: Vec<usize>,
    /// Active `CBL_GET_PROGRAM_INFO` call-stack handles keyed by opaque handle ID.
    pub gpi_handles: BTreeMap<usize, GpiCallStackSnapshot>,
    /// Next monotonic handle ID for `CBL_GET_PROGRAM_INFO`.
    pub next_gpi_handle: usize,
    /// Pinned `(attr_box_addr, field_box_addr, const_kind)` descriptors materialized for `cob_get_param_field`.
    pub pinned_param_fields: Vec<(usize, usize, u8)>,
    /// Pinned C strings materialized for `cob_get_field_str_buffered`, `cob_getenv`, and `CBL_GC_HOSTED`.
    pub pinned_c_strings: Vec<CString>,
    /// Pinned `argv` pointer array (`Vec<usize>`) materialized on demand for `CBL_GC_HOSTED` `"argv"`.
    pub pinned_argv_ptrs: Vec<usize>,
    /// Registered watchpoints `(module_filter, expr_name, last_rendered_value)` for `cob_watch_*`.
    pub watchpoints: Vec<(String, String, String)>,
    /// Live module symbol tables keyed by uppercase `PROGRAM-ID` for `cob_get_field_value` / `cob_put_field_value`.
    pub registered_symbols: BTreeMap<String, Vec<LiveSymbolEntry>>,
    /// Most recently applied `[COB_STDIN_FILE, COB_STDOUT_FILE, COB_STDERR_FILE]` values.
    pub applied_stdio_env: [Option<String>; 3],
    /// Typed `(raw_bytes, serialized_field_spec)` payload captured from `PROCEDURE DIVISION RETURNING`.
    pub last_cobol_return: Option<(Vec<u8>, Vec<u8>)>,
    /// Full 64-bit C-ABI return register captured from the most recent `CALL`.
    pub last_raw_ret64: u64,
    /// Heap address of fallback `Box<CobModule>` returned by [`cob_current_module_ptr`] when synthesized.
    pub fallback_module_addr: usize,
    /// Most recent `libcob:` fatal diagnostic captured in-memory during `cob_call_with_exception_check`.
    pub wasm_teed_diag: Option<String>,
}

/// Live data-item descriptor registered at COBOL program entry for `cob_get_field_value` / `cob_put_field_value`.
#[derive(Debug, Clone)]
pub struct LiveSymbolEntry {
    /// Uppercase unqualified data-item name (`"TSTHOW"`, `"DATA-ADDRESS"`).
    pub name: String,
    /// Uppercase ancestor chain from immediate parent outward (`["TSTDEP3", "TSTREC"]`).
    pub ancestors: Vec<String>,
    /// Root storage kind (`0` = static address `base_addr`, `1` = `LINKAGE` pointer slot at `base_addr`, `2` = `EXTERNAL` slot at `base_addr`).
    pub root_kind: u8,
    /// Address of static storage root or 8-byte pointer slot.
    pub base_addr: usize,
    /// Static byte offset from root base to element `(1, 1, ...)`.
    pub byte_offset: usize,
    /// Elementary or group byte length (`0` when `anylen_addr != 0`).
    pub elem_len: usize,
    /// Optional address of 8-byte `i64` dynamic `ANY LENGTH` slot (`0` when fixed-size).
    pub anylen_addr: usize,
    /// Per-dimension `(max_count, stride_bytes)` `OCCURS` bounds from outermost to innermost.
    pub occurs: Vec<(usize, usize)>,
    /// Send-safe field attribute tuple `(COB_TYPE_*, digits, scale, COB_FLAG_*)`.
    pub attr_meta: (u8, u8, i16, u8),
}

impl Default for CAbiRuntimeState {
    /// Creates a fresh [`CAbiRuntimeState`] with process exit enabled and handle counters at `1`.
    fn default() -> Self {
        #[cfg(all(target_family = "wasm", target_os = "unknown"))]
        let stop_exit = crate::rt_pal::has_host_filesystem();
        #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
        let stop_exit = true;
        Self {
            module_stack: Vec::new(),
            last_unresolved_call: String::new(),
            stop_run_exit_enabled: stop_exit,
            byte_files: BTreeMap::new(),
            next_file_handle: 1,
            string_session: CobStringAbiSession::default(),
            unstring_session: CobUnstringAbiSession::default(),
            inspect_session: CobInspectAbiSession::default(),
            unresolved_cache: BTreeSet::new(),
            lifecycle_bits: 0,
            c_host_argc: 0,
            c_host_argv: 0,
            last_exit_code: 0,
            last_error_cstr: CString::default(),
            saved_stdio_fds: [-1; 3],
            #[cfg(target_os = "wasi")]
            wasm_stdio_rust_files: [None, None, None],
            #[cfg(target_family = "wasm")]
            wasm_stdio_c_files: [0; 3],
            #[cfg(all(target_family = "wasm", target_os = "unknown"))]
            wasm_stdio_pal_fds: [-1; 3],
            saved_sig_handlers: Vec::new(),
            exit_procs: Vec::new(),
            active_exit_proc: None,
            error_procs: Vec::new(),
            gpi_handles: BTreeMap::new(),
            next_gpi_handle: 1,
            pinned_param_fields: Vec::new(),
            pinned_c_strings: Vec::new(),
            pinned_argv_ptrs: Vec::new(),
            watchpoints: Vec::new(),
            registered_symbols: BTreeMap::new(),
            applied_stdio_env: [None, None, None],
            last_cobol_return: None,
            last_raw_ret64: 0,
            fallback_module_addr: Box::into_raw(Box::new(empty_cob_module())) as usize,
            wasm_teed_diag: None,
        }
    }
}

impl Drop for CAbiRuntimeState {
    /// Reclaims pinned `CobField` / `CobFieldAttr` boxes and the fallback `CobModule` box.
    fn drop(&mut self) {
        self.free_pinned_param_fields();
        if self.fallback_module_addr != 0 {
            #[expect(
                unsafe_code,
                reason = "Reclaims `Box<CobModule>` allocated in `CAbiRuntimeState::default`."
            )]
            // SAFETY: `fallback_module_addr` was allocated once via `Box::into_raw(Box::new(empty_cob_module()))`.
            unsafe {
                drop(Box::from_raw(self.fallback_module_addr as *mut CobModule));
            }
            self.fallback_module_addr = 0;
        }
    }
}

/// Constructs a zeroed default [`CobModule`] descriptor.
#[must_use]
const fn empty_cob_module() -> CobModule {
    CobModule {
        next: core::ptr::null_mut(),
        module_name: core::ptr::null(),
        module_formatted_date: core::ptr::null(),
        module_source: core::ptr::null(),
        module_entry: core::ptr::null(),
        cob_procedure_params: core::ptr::null(),
        module_num_params: 0,
        ebcdic_sign: 0,
        decimal_point: b'.',
        currency_symbol: b'$',
        numeric_separator: b',',
        flag_filename_mapping: 1,
        flag_binary_truncate: 1,
        flag_pretty_display: 1,
        flag_host_sign: 0,
    }
}

impl CAbiRuntimeState {
    /// Returns `true` when `cob_init_c_abi` initialized this run unit from a C host.
    #[must_use]
    pub const fn is_c_host_active(&self) -> bool {
        (self.lifecycle_bits & 1) != 0
    }

    /// Marks the current run unit as C-host initialized.
    pub const fn set_c_host_active(&mut self) {
        self.lifecycle_bits |= 1;
    }

    /// Marks `COB_PRE_LOAD` scanned, returning `true` if it was already marked.
    pub const fn mark_preloads_applied(&mut self) -> bool {
        let already = (self.lifecycle_bits & 2) != 0;
        self.lifecycle_bits |= 2;
        already
    }

    /// Returns `true` while `CBL_EXIT_PROC` callbacks are executing.
    #[must_use]
    pub const fn is_exit_procs_running(&self) -> bool {
        (self.lifecycle_bits & 4) != 0
    }

    /// Updates the `CBL_EXIT_PROC` re-entrancy guard flag.
    ///
    /// # Arguments
    ///
    /// * `active` - Whether exit procedures are currently executing.
    pub const fn set_exit_procs_running(&mut self, active: bool) {
        if active {
            self.lifecycle_bits |= 4;
        } else {
            self.lifecycle_bits &= !4;
        }
    }

    /// Reclaims all pinned `Box<CobField>` and `Box<CobFieldAttr>` descriptors from `pinned_param_fields`.
    fn free_pinned_param_fields(&mut self) {
        free_pinned_param_field_vec(&mut self.pinned_param_fields);
    }

    /// Resets transient C-ABI frame, staging, signal, and redirected stdio handles (`cob_init` / `cob_tidy`).
    pub fn reset(&mut self) {
        let _ignored = RUN_UNIT_EPOCH.fetch_add(1, Ordering::AcqRel);
        self.restore_redirected_stdio();
        self.restore_signal_handlers();
        self.module_stack.clear();
        self.last_unresolved_call.clear();
        self.byte_files.clear();
        self.next_file_handle = 1;
        self.string_session = CobStringAbiSession::default();
        self.unstring_session = CobUnstringAbiSession::default();
        self.inspect_session = CobInspectAbiSession::default();
        self.unresolved_cache.clear();
        self.lifecycle_bits = 0;
        self.exit_procs.clear();
        self.active_exit_proc = None;
        self.error_procs.clear();
        self.gpi_handles.clear();
        crate::cob_gcobol_posix_abi::set_posix_errno_override(None);
        self.next_gpi_handle = 1;
        self.free_pinned_param_fields();
        self.pinned_c_strings.clear();
        self.pinned_argv_ptrs.clear();
        self.last_cobol_return = None;
        self.last_raw_ret64 = 0;
        self.watchpoints.clear();
        self.applied_stdio_env = [None, None, None];
        crate::m11_abi::arm_x91_bad_char_fstat(0, -1, 0);
        LAST_SIGNAL_LOC_LEN.store(0, Ordering::SeqCst);
        cob_call_params.store(0, Ordering::SeqCst);
        SIGNAL_EXIT_ENABLED.store(self.stop_run_exit_enabled, Ordering::SeqCst);
        self.install_signal_regime_handlers(self.stop_run_exit_enabled);
        self.apply_argv_stderr_redirection_if_present();
        self.apply_env_stdio_redirections();
    }

    /// Redirects `stderr` (`fd 2`) when imported shell redirection tokens (`2><file>` or `2> <file>`)
    /// appear at the tail of process `argv`.
    pub fn apply_argv_stderr_redirection_if_present(&mut self) {
        let args: Vec<String> = crate::rt_pal::rt_args();
        self.apply_argv_stderr_redirection_from_args(&args);
    }

    /// Redirects `stderr` (`fd 2`) when imported shell redirection tokens (`2><file>` or `2> <file>`)
    /// appear at the tail of `args`.
    ///
    /// # Arguments
    ///
    /// * `args` - Command-line argument vector to inspect.
    pub fn apply_argv_stderr_redirection_from_args(&mut self, args: &[String]) {
        let last_arg = args.last().map_or("", String::as_str);
        let raw_target = last_arg.strip_prefix("2>").or_else(|| {
            (args.len() >= 3 && args.get(args.len() - 2).map(String::as_str) == Some("2>"))
                .then_some(last_arg)
        });
        if let Some(err_path) = raw_target.map(str::trim).filter(|s| !s.is_empty()) {
            #[cfg(all(target_family = "wasm", target_os = "unknown"))]
            if let Ok(fd) =
                crate::wasi_pal::wasi_open_path(std::path::Path::new(err_path), 1 | 8, 0)
            {
                self.redirect_std_fd_from_pal_fd(2, fd);
            }
            #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
            if let Ok(f) = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(err_path)
            {
                self.redirect_std_fd_from_file(2, f);
            }
        }
    }

    /// Redirects standard descriptor `target_fd` (`0..=2`) onto an opened freestanding WASI descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `target_fd` - Target standard descriptor (`0`, `1`, or `2`).
    /// * `fd` - Newly opened WASI file descriptor (`>= 3`).
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    fn redirect_std_fd_from_pal_fd(&mut self, target_fd: c_int, fd: i32) {
        let [p0, p1, p2] = &mut self.wasm_stdio_pal_fds;
        let slot = match target_fd {
            0 => p0,
            1 => p1,
            _ => p2,
        };
        if *slot >= 3 {
            crate::wasi_pal::wasi_close_fd(*slot);
        }
        *slot = fd;
        let [c0, c1, c2] = &mut self.wasm_stdio_c_files;
        let c_slot = match target_fd {
            0 => c0,
            1 => c1,
            _ => c2,
        };
        *c_slot = 0;
        self.redirect_std_fd(target_fd, target_fd);
    }

    /// Redirects standard descriptor `target_fd` (`0..=2`) onto owned [`File`] `f` across Unix, Windows UCRT, and WASI.
    ///
    /// # Arguments
    ///
    /// * `target_fd` - Target standard descriptor (`0`, `1`, or `2`).
    /// * `f` - Newly opened [`File`] whose descriptor should replace `target_fd`.
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    fn redirect_std_fd_from_file(&mut self, target_fd: c_int, f: File) {
        #[cfg(unix)]
        {
            self.redirect_std_fd(target_fd, f.as_raw_fd());
            drop(f);
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::IntoRawHandle as _;
            #[expect(
                unsafe_code,
                reason = "Transfers owned Win32 `HANDLE` to UCRT `_open_osfhandle`, duplicates onto `target_fd`, and closes temporary slot."
            )]
            // SAFETY: `f.into_raw_handle()` transfers exclusive ownership to `_open_osfhandle`, which is closed after `dup2`.
            crate::cob_gcobol_posix_abi::with_suppressed_ucrt_invalid_param(|| unsafe {
                let crt_fd = _open_osfhandle(f.into_raw_handle() as isize, 0);
                self.redirect_std_fd(target_fd, crt_fd);
                let _ignored = close(crt_fd);
            });
        }
        #[cfg(target_os = "wasi")]
        {
            let [r0, r1, r2] = &mut self.wasm_stdio_rust_files;
            let slot = match target_fd {
                0 => r0,
                1 => r1,
                _ => r2,
            };
            *slot = Some(f);
            let [c0, c1, c2] = &mut self.wasm_stdio_c_files;
            let c_slot = match target_fd {
                0 => c0,
                1 => c1,
                _ => c2,
            };
            *c_slot = 0;
            self.redirect_std_fd(target_fd, target_fd);
        }
    }

    /// Restores any `stdin`/`stdout`/`stderr` file descriptors redirected via `cob_set_runtime_option`
    /// or `COB_STD*_FILE`.
    pub fn restore_redirected_stdio(&mut self) {
        self.applied_stdio_env = [None, None, None];
        let _ignored = crate::rt_pal::rt_stdout().flush();
        let _ignored = crate::rt_pal::rt_stderr().flush();
        #[cfg(any(unix, windows))]
        #[expect(
            unsafe_code,
            reason = "Flushes C stdio and restores saved POSIX file descriptors `0..=2`."
        )]
        // SAFETY: `fflush(NULL)` flushes C streams; saved fds `>= 0` were created by `dup`.
        unsafe {
            let _ignored = fflush(core::ptr::null_mut());
            for (target_fd, saved_slot) in (0_i32..3).zip(self.saved_stdio_fds.iter_mut()) {
                if *saved_slot >= 0 {
                    let _ignored = dup2(*saved_slot, target_fd);
                    let _ignored = close(*saved_slot);
                    *saved_slot = -1;
                }
            }
        }
        #[cfg(target_family = "wasm")]
        {
            self.saved_stdio_fds = [-1; 3];
            #[cfg(target_os = "wasi")]
            {
                self.wasm_stdio_rust_files = [None, None, None];
            }
            self.wasm_stdio_c_files = [0; 3];
            #[cfg(target_os = "unknown")]
            for slot in &mut self.wasm_stdio_pal_fds {
                if *slot >= 3 {
                    crate::wasi_pal::wasi_close_fd(*slot);
                }
                *slot = -1;
            }
        }
    }

    /// Redirects standard descriptor `target_fd` (`0`, `1`, or `2`) to `src_fd`, saving the original fd once.
    ///
    /// # Arguments
    ///
    /// * `target_fd` - Target standard descriptor (`0`, `1`, or `2`).
    /// * `src_fd` - Open file descriptor to duplicate onto `target_fd`.
    pub fn redirect_std_fd(&mut self, target_fd: c_int, src_fd: c_int) {
        let Ok(slot_idx) = usize::try_from(target_fd) else {
            return;
        };
        let Some(saved_slot) = self.saved_stdio_fds.get_mut(slot_idx) else {
            return;
        };
        if src_fd < 0 {
            return;
        }
        let _ignored = crate::rt_pal::rt_stdout().flush();
        let _ignored = crate::rt_pal::rt_stderr().flush();
        #[cfg(any(unix, windows))]
        #[expect(
            unsafe_code,
            reason = "Saves original standard fd via `dup` and redirects via `dup2`."
        )]
        // SAFETY: `target_fd` is `0..=2` and `src_fd >= 0` is a valid open descriptor.
        unsafe {
            #[cfg(windows)]
            crate::cob_gcobol_posix_abi::with_suppressed_ucrt_invalid_param(|| {
                let _ignored = fflush(core::ptr::null_mut());
                if *saved_slot < 0 {
                    *saved_slot = dup(target_fd);
                }
                let _ignored = dup2(src_fd, target_fd);
            });
            #[cfg(unix)]
            {
                let _ignored = fflush(core::ptr::null_mut());
                if *saved_slot < 0 {
                    *saved_slot = dup(target_fd);
                }
                let _ignored = dup2(src_fd, target_fd);
            }
        }
        #[cfg(target_family = "wasm")]
        {
            if *saved_slot < 0 {
                *saved_slot = target_fd;
            }
        }
    }

    /// Applies `COB_STDIN_FILE`, `COB_STDOUT_FILE`, and `COB_STDERR_FILE` redirections when newly set or changed.
    pub fn apply_env_stdio_redirections(&mut self) {
        let lookup_var = |key: &str| -> Option<String> {
            with_global_runtime(|rt| rt.lookup_env(key)).or_else(|| crate::rt_pal::rt_env_var(key))
        };
        if let Some(in_raw) = lookup_var("COB_STDIN_FILE") {
            let trimmed = in_raw.trim().to_owned();
            let cur_in = {
                let [s0, ..] = &self.applied_stdio_env;
                s0.clone()
            };
            if !trimmed.is_empty() && cur_in.as_deref() != Some(trimmed.as_str()) {
                #[cfg(all(target_family = "wasm", target_os = "unknown"))]
                if let Ok(fd) =
                    crate::wasi_pal::wasi_open_path(std::path::Path::new(&trimmed), 0, 0)
                {
                    let [s0, ..] = &mut self.applied_stdio_env;
                    *s0 = Some(trimmed);
                    self.redirect_std_fd_from_pal_fd(0, fd);
                }
                #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
                if let Ok(f) = File::open(&trimmed) {
                    let [s0, ..] = &mut self.applied_stdio_env;
                    *s0 = Some(trimmed);
                    self.redirect_std_fd_from_file(0, f);
                }
            }
        }
        for (fd_no, is_err, env_key) in
            [(1, false, "COB_STDOUT_FILE"), (2, true, "COB_STDERR_FILE")]
        {
            if let Some(raw_spec) = lookup_var(env_key) {
                let spec = raw_spec.trim().to_owned();
                let cur_val = {
                    let [_, s1, s2] = &self.applied_stdio_env;
                    if is_err { s2.clone() } else { s1.clone() }
                };
                if spec.is_empty() || cur_val.as_deref() == Some(spec.as_str()) {
                    continue;
                }
                #[cfg(all(target_family = "wasm", target_os = "unknown"))]
                {
                    let open_res = spec.strip_prefix('+').map_or_else(
                        || crate::wasi_pal::wasi_open_path(std::path::Path::new(&spec), 1 | 8, 0),
                        |append_path| {
                            crate::wasi_pal::wasi_open_path(std::path::Path::new(append_path), 1, 1)
                        },
                    );
                    if let Ok(fd) = open_res {
                        let [_, s1, s2] = &mut self.applied_stdio_env;
                        if is_err {
                            *s2 = Some(spec);
                        } else {
                            *s1 = Some(spec);
                        }
                        self.redirect_std_fd_from_pal_fd(fd_no, fd);
                    }
                }
                #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
                {
                    let file_res = spec.strip_prefix('+').map_or_else(
                        || {
                            OpenOptions::new()
                                .create(true)
                                .write(true)
                                .truncate(true)
                                .open(&spec)
                        },
                        |append_path| {
                            OpenOptions::new()
                                .create(true)
                                .append(true)
                                .open(append_path)
                        },
                    );
                    if let Ok(f) = file_res {
                        let [_, s1, s2] = &mut self.applied_stdio_env;
                        if is_err {
                            *s2 = Some(spec);
                        } else {
                            *s1 = Some(spec);
                        }
                        self.redirect_std_fd_from_file(fd_no, f);
                    }
                }
            }
        }
    }

    /// Installs [`cob_sig_handler`] according to `COB_SIGNAL_REGIME` (`0` = unconditional, `1` = keep non-default, `2` = none).
    ///
    /// # Arguments
    ///
    /// * `include_sigsegv` - `true` to manage `SIGSEGV` (`cob_init_c_abi` or explicit `COB_SIGNAL_REGIME`).
    pub fn install_signal_regime_handlers(&mut self, include_sigsegv: bool) {
        let regime = crate::rt_pal::rt_env_var("COB_SIGNAL_REGIME");
        let mode = match regime.as_deref().map(str::trim) {
            Some("2") => return,
            Some("1") => 1_u8,
            _ => 0_u8,
        };
        let handler_addr = cob_sig_handler as *const () as usize;
        #[cfg(unix)]
        self.install_one_signal(POSIX_SIGPIPE, handler_addr, mode);
        if include_sigsegv || regime.is_some() {
            self.install_one_signal(POSIX_SIGSEGV, handler_addr, mode);
        }
    }

    /// Installs `handler_addr` for `signum`, respecting `SIG_DFL` (`0`) when `mode == 1`.
    ///
    /// # Arguments
    ///
    /// * `signum` - POSIX signal number (`SIGSEGV` or `SIGPIPE`).
    /// * `handler_addr` - Address of [`cob_sig_handler`].
    /// * `mode` - `COB_SIGNAL_REGIME` mode (`0` = overwrite, `1` = preserve custom handlers).
    pub fn install_one_signal(&mut self, signum: c_int, handler_addr: usize, mode: u8) {
        #[cfg(any(unix, windows))]
        #[expect(
            unsafe_code,
            reason = "Installs and inspects process signal handler via POSIX/UCRT `signal`."
        )]
        // SAFETY: `handler_addr` is the valid `extern "C" fn(c_int)` `cob_sig_handler`.
        unsafe {
            #[cfg(windows)]
            let prev = crate::cob_gcobol_posix_abi::with_suppressed_ucrt_invalid_param(|| {
                signal(signum, handler_addr)
            });
            #[cfg(unix)]
            let prev = signal(signum, handler_addr);
            // `SIG_ERR` is `usize::MAX` (`(void(*)(int))-1`).
            if prev == usize::MAX {
                return;
            }
            if mode == 1 && prev != 0 && prev != handler_addr {
                let _ignored = signal(signum, prev);
                return;
            }
            if prev != handler_addr {
                self.saved_sig_handlers.push((signum, prev));
            }
        }
        #[cfg(target_family = "wasm")]
        {
            let err_ptr =
                (crate::cob_gcobol_posix_abi::wasi_c_compat::__SIG_ERR as *const ()).cast_mut();
            let handler_ptr = core::ptr::with_exposed_provenance_mut::<()>(handler_addr);
            let prev = signal(signum, handler_ptr);
            if core::ptr::eq(prev, err_ptr) {
                return;
            }
            if mode == 1 && !prev.is_null() && !core::ptr::eq(prev, handler_ptr) {
                let _ignored = signal(signum, prev);
                return;
            }
            if !core::ptr::eq(prev, handler_ptr) {
                self.saved_sig_handlers
                    .push((signum, prev.expose_provenance()));
            }
        }
    }

    /// Restores all signal handlers previously replaced by [`Self::install_signal_regime_handlers`].
    pub fn restore_signal_handlers(&mut self) {
        #[cfg(any(unix, windows))]
        #[expect(
            unsafe_code,
            reason = "Restores prior signal handlers captured during `install_one_signal`."
        )]
        // SAFETY: Every `(sig, prev)` pair came from a prior `signal(sig, ...)` call.
        unsafe {
            for (sig, prev) in self.saved_sig_handlers.drain(..).rev() {
                let _ignored = signal(sig, prev);
            }
        }
        #[cfg(target_family = "wasm")]
        {
            for (sig, prev) in self.saved_sig_handlers.drain(..).rev() {
                let _ignored = signal(sig, core::ptr::with_exposed_provenance_mut::<()>(prev));
            }
        }
    }
}

/// Opaque non-null token exposed to C callers requesting `*cob_glob_ptr` in [`cob_module_enter`].
static GLOBAL_RUNTIME_TOKEN: u8 = 1;

/// Monotonic run-unit epoch incremented on [`CAbiRuntimeState::reset`] so foreign `pthread`/Win32 threads
/// lazily reset stale per-thread [`CAbiThreadState`] stacks without requiring explicit thread-exit callbacks.
static RUN_UNIT_EPOCH: AtomicU64 = AtomicU64::new(1);

/// Per-OS-thread C-ABI call-frame stack, staging sessions, and parameter reflection slots (`Phase G7`).
///
/// Auto-initializes lazily on any foreign C `pthread_create` / `_beginthreadex` thread once process-global
/// `cob_init` has run, preventing concurrent threads from trampling each other's `module_stack`.
#[derive(Debug)]
pub struct CAbiThreadState {
    /// Observed `RUN_UNIT_EPOCH` generation.
    pub epoch: u64,
    /// Thread-local [`CobModule`] / [`cob_call`] frame stack.
    pub module_stack: Vec<ActiveModuleFrame>,
    /// Thread-local most recent unresolved module name for [`cob_call_error`].
    pub last_unresolved_call: String,
    /// Thread-local `cob_string_*` staging state.
    pub string_session: CobStringAbiSession,
    /// Thread-local `cob_unstring_*` staging state.
    pub unstring_session: CobUnstringAbiSession,
    /// Thread-local `cob_inspect_*` staging state.
    pub inspect_session: CobInspectAbiSession,
    /// Thread-local pinned `(attr_box_addr, field_box_addr, const_kind)` descriptors for `cob_get_param_field`.
    pub pinned_param_fields: Vec<(usize, usize, u8)>,
    /// Thread-local typed `(raw_bytes, serialized_field_spec)` payload from `PROCEDURE DIVISION RETURNING`.
    pub last_cobol_return: Option<(Vec<u8>, Vec<u8>)>,
    /// Thread-local full 64-bit C-ABI return register captured from the most recent `CALL`.
    pub last_raw_ret64: u64,
    /// Thread-local heap address of fallback `Box<CobModule>` returned by [`cob_current_module_ptr`].
    pub fallback_module_addr: usize,
}

impl Default for CAbiThreadState {
    /// Allocates a fresh per-thread [`CAbiThreadState`] synced to the active `RUN_UNIT_EPOCH`.
    fn default() -> Self {
        Self {
            epoch: RUN_UNIT_EPOCH.load(Ordering::Acquire),
            module_stack: Vec::new(),
            last_unresolved_call: String::new(),
            string_session: CobStringAbiSession::default(),
            unstring_session: CobUnstringAbiSession::default(),
            inspect_session: CobInspectAbiSession::default(),
            pinned_param_fields: Vec::new(),
            last_cobol_return: None,
            last_raw_ret64: 0,
            fallback_module_addr: Box::into_raw(Box::new(empty_cob_module())) as usize,
        }
    }
}

impl CAbiThreadState {
    /// Reclaims all pinned `Box<CobField>` and `Box<CobFieldAttr>` descriptors owned by this thread.
    pub fn free_pinned_param_fields(&mut self) {
        free_pinned_param_field_vec(&mut self.pinned_param_fields);
    }

    /// Resets transient per-thread frames and staging state to `new_epoch`.
    ///
    /// # Arguments
    ///
    /// * `new_epoch` - Active `RUN_UNIT_EPOCH` value.
    pub fn reset_for_epoch(&mut self, new_epoch: u64) {
        self.epoch = new_epoch;
        self.module_stack.clear();
        self.last_unresolved_call.clear();
        self.string_session = CobStringAbiSession::default();
        self.unstring_session = CobUnstringAbiSession::default();
        self.inspect_session = CobInspectAbiSession::default();
        self.free_pinned_param_fields();
        self.last_cobol_return = None;
        self.last_raw_ret64 = 0;
    }

    /// Swaps per-thread frame/staging fields between `self` and process `rt` so `with_c_abi_state`
    /// transparently views and mutates the calling thread's isolated stack.
    ///
    /// # Arguments
    ///
    /// * `rt` - Locked [`CAbiRuntimeState`] guard.
    const fn swap_with_runtime(&mut self, rt: &mut CAbiRuntimeState) {
        core::mem::swap(&mut self.module_stack, &mut rt.module_stack);
        core::mem::swap(&mut self.last_unresolved_call, &mut rt.last_unresolved_call);
        core::mem::swap(&mut self.string_session, &mut rt.string_session);
        core::mem::swap(&mut self.unstring_session, &mut rt.unstring_session);
        core::mem::swap(&mut self.inspect_session, &mut rt.inspect_session);
        core::mem::swap(&mut self.pinned_param_fields, &mut rt.pinned_param_fields);
        core::mem::swap(&mut self.last_cobol_return, &mut rt.last_cobol_return);
        core::mem::swap(&mut self.last_raw_ret64, &mut rt.last_raw_ret64);
        core::mem::swap(&mut self.fallback_module_addr, &mut rt.fallback_module_addr);
    }
}

impl Drop for CAbiThreadState {
    /// Reclaims thread-pinned `CobField` / `CobFieldAttr` boxes and fallback `CobModule`.
    fn drop(&mut self) {
        self.free_pinned_param_fields();
        if self.fallback_module_addr != 0 {
            #[expect(
                unsafe_code,
                reason = "Reclaims thread-local `Box<CobModule>` allocated in `CAbiThreadState::default`."
            )]
            // SAFETY: `fallback_module_addr` was allocated via `Box::into_raw(Box::new(empty_cob_module()))`.
            unsafe {
                drop(Box::from_raw(self.fallback_module_addr as *mut CobModule));
            }
            self.fallback_module_addr = 0;
        }
    }
}

thread_local! {
    /// Lazy thread-local [`CAbiThreadState`] auto-initialized on foreign `pthread` / Win32 threads.
    static C_ABI_TLS: std::cell::RefCell<Option<CAbiThreadState>> =
        const { std::cell::RefCell::new(None) };
}

/// Synchronizes `slot` to the active `RUN_UNIT_EPOCH`, resetting stale per-thread state when needed.
///
/// # Arguments
///
/// * `slot` - Thread-local [`CAbiThreadState`] cell storage.
fn sync_thread_state_epoch(slot: &mut Option<CAbiThreadState>) -> &mut CAbiThreadState {
    let cur_epoch = RUN_UNIT_EPOCH.load(Ordering::Acquire);
    let tls = slot.get_or_insert_with(CAbiThreadState::default);
    if tls.epoch != cur_epoch {
        tls.reset_for_epoch(cur_epoch);
    }
    tls
}

/// Executes `op` against the calling OS thread's [`CAbiThreadState`], auto-initializing on foreign C threads.
///
/// # Arguments
///
/// * `op` - Closure mutating the calling thread's [`CAbiThreadState`].
pub fn with_c_abi_thread_state<R, F>(op: F) -> R
where
    F: FnOnce(&mut CAbiThreadState) -> R,
{
    C_ABI_TLS.with_borrow_mut(|slot| op(sync_thread_state_epoch(slot)))
}

/// Returns the calling OS thread's active `RUN_UNIT_EPOCH` via [`with_c_abi_thread_state`].
#[must_use]
pub fn current_c_abi_thread_epoch() -> u64 {
    with_c_abi_thread_state(|tls| tls.epoch)
}

/// Reclaims `(attr_addr, fld_addr, _)` heap boxes allocated by `cob_get_param_field`.
///
/// # Arguments
///
/// * `vec` - Vector of pinned `(attr_box_addr, field_box_addr, const_kind)` tuples.
fn free_pinned_param_field_vec(vec: &mut Vec<(usize, usize, u8)>) {
    for (attr_addr, fld_addr, _) in vec.drain(..) {
        #[expect(
            unsafe_code,
            reason = "Reclaims `Box<CobField>` and `Box<CobFieldAttr>` allocated in `cob_get_param_field`."
        )]
        // SAFETY: `fld_addr` and `attr_addr` were allocated via `Box::into_raw` in `cob_get_param_field`.
        unsafe {
            if fld_addr != 0 {
                drop(Box::from_raw(fld_addr as *mut CobField));
            }
            if attr_addr != 0 {
                drop(Box::from_raw(attr_addr as *mut CobFieldAttr));
            }
        }
    }
}

/// Returns a reference to the process-wide [`CAbiRuntimeState`] mutex.
#[must_use]
pub fn c_abi_runtime_state() -> &'static Mutex<CAbiRuntimeState> {
    /// Singleton C-ABI runtime state mutex.
    static STATE: OnceLock<Mutex<CAbiRuntimeState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(CAbiRuntimeState::default()))
}

/// Acquires [`c_abi_runtime_state`], recovering cleanly if poisoned.
fn lock_c_abi_state() -> MutexGuard<'static, CAbiRuntimeState> {
    c_abi_runtime_state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Executes `op` against [`c_abi_runtime_state`], recovering cleanly if poisoned.
///
/// # Arguments
///
/// * `op` - Closure mutating [`CAbiRuntimeState`].
pub fn with_c_abi_state<R, F>(op: F) -> R
where
    F: FnOnce(&mut CAbiRuntimeState) -> R,
{
    let mut guard = lock_c_abi_state();
    C_ABI_TLS.with_borrow_mut(|slot| {
        let tls = sync_thread_state_epoch(slot);
        tls.swap_with_runtime(&mut guard);
        let out = op(&mut guard);
        tls.swap_with_runtime(&mut guard);
        tls.epoch = RUN_UNIT_EPOCH.load(Ordering::Acquire);
        out
    })
}

/// Updates the lock-free async-signal-safe `<file>:<line>` buffer read by [`cob_sig_handler`].
///
/// # Arguments
///
/// * `loc` - Source location string (e.g. `"callee.cob:8"`).
pub fn record_signal_stmt_location(loc: &str) {
    crate::m11_abi::poll_armed_x91_bad_char_fstat();
    let trimmed = loc.trim();
    let bytes = trimmed.as_bytes();
    let copy_len = bytes.len().min(LAST_SIGNAL_LOC_BYTES.len());
    LAST_SIGNAL_LOC_LEN.store(0, Ordering::SeqCst);
    for (slot, &b) in LAST_SIGNAL_LOC_BYTES.iter().zip(bytes.iter()) {
        slot.store(b, Ordering::Relaxed);
    }
    LAST_SIGNAL_LOC_LEN.store(copy_len, Ordering::SeqCst);
}

/// Reads the most recently recorded `"<file>:<line>"` statement location if non-empty.
#[must_use]
fn read_last_signal_stmt_location() -> Option<String> {
    let n = LAST_SIGNAL_LOC_LEN
        .load(Ordering::SeqCst)
        .min(LAST_SIGNAL_LOC_BYTES.len());
    if n == 0 {
        return None;
    }
    let mut out = Vec::with_capacity(n);
    for slot in LAST_SIGNAL_LOC_BYTES.iter().take(n) {
        out.push(slot.load(Ordering::Relaxed));
    }
    String::from_utf8(out).ok().filter(|s| !s.is_empty())
}

/// Splits an encoded `"<caller>\t<file>:<line>[\t<proc>]"` string into `(caller, file, line, proc)`.
///
/// # Arguments
///
/// * `raw` - Raw caller C string decoded from generated code or C host.
#[must_use]
fn split_caller_and_loc(raw: &str) -> (String, String, u32, String) {
    let Some((caller_part, rest)) = raw.split_once('\t') else {
        return (raw.to_owned(), String::new(), 0, String::new());
    };
    let (loc_part, proc_part) = match rest.split_once('\t') {
        Some((lp, pp)) => (lp, pp.trim()),
        None => (rest, ""),
    };
    let loc_trim = loc_part.trim();
    if !loc_trim.is_empty() {
        record_signal_stmt_location(loc_trim);
    }
    let (file_s, line_u32) = match loc_trim.rsplit_once(':') {
        Some((f, l)) => (f.to_owned(), l.parse::<u32>().unwrap_or(0)),
        None => (String::new(), 0),
    };
    (
        caller_part.to_owned(),
        file_s,
        line_u32,
        proc_part.to_owned(),
    )
}

/// Converts a nullable C string pointer into an owned `String` (`""` when null).
///
/// # Arguments
///
/// * `ptr` - Nullable NUL-terminated C string pointer.
///
/// # Safety
///
/// When non-null, `ptr` must point to a valid NUL-terminated C string.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Audited nullable C-string helper for `CobModule` and `cob_*` entrypoints."
)]
unsafe fn c_str_or_empty(ptr: *const c_char) -> String {
    if ptr.is_null() {
        String::new()
    } else {
        // SAFETY: Caller guarantees non-null `ptr` is NUL-terminated.
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

/// Returns `true` when fatal unhandled `CALL` / `CANCEL` / `EXTERNAL` errors should exit the OS process.
#[must_use]
pub fn should_exit_on_unhandled_call_error() -> bool {
    let (exit_enabled, c_host) =
        with_c_abi_state(|st| (st.stop_run_exit_enabled, st.is_c_host_active()));
    if !exit_enabled {
        return false;
    }
    c_host || current_m12_module_id().is_some() || with_global_runtime(|rt| !rt.args().is_empty())
}

/// Lazily applies `COB_PRE_LOAD` once per initialized run unit.
pub fn ensure_env_preloads_loaded() {
    let already = with_c_abi_state(CAbiRuntimeState::mark_preloads_applied);
    if !already {
        let preload = crate::rt_pal::rt_env_var("COB_PRE_LOAD");
        let lib_path = crate::rt_pal::rt_env_var("COB_LIBRARY_PATH");
        if preload.is_some() {
            let _ignored = apply_env_preloads(
                preload.as_deref(),
                lib_path.as_deref(),
                SymbolVisibilityScope::Global,
            );
        }
    }
}

/// Returns the active [`CobModule`] pointer (`COB_MODULE_PTR`), or a valid fallback descriptor.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_current_module_ptr` C-ABI symbol."
)]
pub extern "C" fn cob_current_module_ptr() -> *mut CobModule {
    with_c_abi_state(|st| {
        let num_p = if let Some(top) = st.module_stack.last() {
            if top.module_ptr != 0 {
                return top.module_ptr as *mut CobModule;
            }
            i32::try_from(top.param_ptrs.len()).unwrap_or(0)
        } else {
            cob_call_params.load(Ordering::SeqCst)
        };
        let fb_ptr = st.fallback_module_addr as *mut CobModule;
        if !fb_ptr.is_null() {
            // SAFETY: `fallback_module_addr` points to a valid `Box<CobModule>` owned by `st`.
            unsafe {
                (*fb_ptr).module_num_params = num_p;
            }
        }
        fb_ptr
    })
}

/// Returns the clean-room runtime compatibility version string (`"4.0.0"`).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `libcob_version` C-ABI symbol."
)]
pub const extern "C" fn libcob_version() -> *const c_char {
    c"4.0.0".as_ptr()
}

/// Parses `"major.minor[.patch]"` into `(major, minor, patch)`.
///
/// # Arguments
///
/// * `raw` - Dotted version string such as `"3.2"` or `"4.0.0"`.
#[must_use]
fn parse_packver_triple(raw: &str) -> Option<(i32, i32, i32)> {
    let mut parts = raw.trim().split('.');
    let maj = parts.next().unwrap_or("").trim().parse::<i32>().ok()?;
    let min = parts.next()?.trim().parse::<i32>().ok()?;
    let pat = match parts.next() {
        Some(p) => p.trim().parse::<i32>().ok()?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((maj, min, pat))
}

/// Verifies that compiled module `(prog, packver, patchlev)` is ABI-compatible with runtime `4.0.0`.
///
/// # Arguments
///
/// * `prog` - Nullable source/program name string.
/// * `packver` - Nullable `"major.minor[.patch]"` version string.
/// * `patchlev` - Required minimum patch level.
///
/// # Safety
///
/// Non-null `prog` and `packver` must point to NUL-terminated C strings.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_check_version` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_check_version(
    prog: *const c_char,
    packver: *const c_char,
    patchlev: i32,
) -> i32 {
    with_c_abi_state(CAbiRuntimeState::apply_argv_stderr_redirection_if_present);
    // SAFETY: Nullable C strings handled by `c_str_or_empty`.
    let prog_s = unsafe { c_str_or_empty(prog) };
    // SAFETY: Nullable C strings handled by `c_str_or_empty`.
    let ver_s = unsafe { c_str_or_empty(packver) };
    let compatible = parse_packver_triple(&ver_s)
        .is_some_and(|(maj, min, pat)| maj == 4 && min == 0 && pat <= 0 && patchlev <= 0);
    if compatible {
        return 0;
    }
    let msg = format!(
        "version mismatch ({}: {} patch {} vs runtime 4.0.0)",
        if prog_s.is_empty() {
            "<unknown>"
        } else {
            &prog_s
        },
        ver_s,
        patchlev
    );
    let _ignored = writeln!(HostStderrWriter, "libcob: error: {msg}");
    let _ignored = HostStderrWriter.flush();
    crate::field_abi::reset_display_upon_streams();
    let should_exit = with_c_abi_state(|st| {
        st.last_exit_code = 1;
        st.last_error_cstr = CString::new(msg).unwrap_or_default();
        st.stop_run_exit_enabled
    });
    if should_exit {
        crate::exit_process_flushing_coverage(1);
    }
    1
}

/// Initializes the COBOL runtime without transferring control to a generated `main` (`cob_init_nomain`).
///
/// # Arguments
///
/// * `arg_count` - Number of elements in `arg_values`.
/// * `arg_values` - Pointer to `arg_count` NUL-terminated C argument strings, or null.
///
/// # Safety
///
/// Must uphold the pointer validity contract of [`cob_init`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_init_nomain` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_init_nomain(arg_count: i32, arg_values: *const *const c_char) {
    // SAFETY: Forwarded directly to `cob_init` with identical preconditions.
    unsafe {
        cob_init(arg_count, arg_values);
    }
}

/// Initializes the COBOL runtime from a C host (`libcob.h` `cob_init` / `cob_init_nomain`),
/// recording raw `(argc, argv)` for `CBL_GC_HOSTED` and applying `COB_SIGNAL_REGIME`.
///
/// # Arguments
///
/// * `arg_count` - Number of elements in `arg_values`.
/// * `arg_values` - Pointer to `arg_count` C argument strings, or null.
///
/// # Safety
///
/// Must uphold the pointer validity contract of [`cob_init`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_init_c_abi` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_init_c_abi(arg_count: i32, arg_values: *const *mut c_char) {
    // SAFETY: `*const *mut c_char` has identical layout to `*const *const c_char`.
    unsafe {
        cob_init(arg_count, arg_values.cast::<*const c_char>());
    }
    cob_call_params.store(-1, Ordering::SeqCst);
    UNCONSUMED_C_CALLEE_CP.store(-1, Ordering::SeqCst);
    with_c_abi_state(|st| {
        st.set_c_host_active();
        st.c_host_argc = arg_count.max(0);
        st.c_host_argv = arg_values as usize;
        st.last_exit_code = 0;
        st.last_error_cstr = CString::default();
        st.install_signal_regime_handlers(true);
    });
    ensure_env_preloads_loaded();
}

/// Cleans up the COBOL runtime from a C host (`libcob.h` `cob_tidy`) and returns `0`.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_tidy_c_abi` C-ABI symbol."
)]
pub extern "C" fn cob_tidy_c_abi() -> i32 {
    crate::field_abi::reset_display_upon_streams();
    let had_m13_prof = with_global_runtime(|rt| rt.exceptions().profiler().can_emit_csv());
    crate::m13_abi::flush_prof_on_run_unit_exit();
    if !had_m13_prof
        && !crate::rt_pal::rt_env_is_set("COB_IS_RUNNING_IN_TESTMODE")
        && let Some(en) = crate::rt_pal::rt_env_var("COB_PROF_ENABLE")
        && !matches!(
            en.trim().to_ascii_uppercase().as_str(),
            "" | "0" | "N" | "NO" | "FALSE" | "OFF"
        )
    {
        let raw_file =
            crate::rt_pal::rt_env_var("COB_PROF_FILE").unwrap_or_else(|| String::from("prof.csv"));
        let trimmed = raw_file.trim();
        let out_path = if trimmed.is_empty() {
            String::from("prof.csv")
        } else if std::path::Path::new(trimmed)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("csv"))
        {
            trimmed.to_owned()
        } else {
            format!("{trimmed}.csv")
        };
        if crate::rt_pal::rt_fs_write(
            std::path::Path::new(&out_path),
            b"module,name,source,line,kind,calls,ticks\n",
        )
        .is_ok()
        {
            let _ignored = writeln!(HostStderrWriter, "File {out_path} generated");
            let _ignored = HostStderrWriter.flush();
        }
    }
    cob_tidy();
    0
}

/// Async-signal-safe runtime signal handler (`SIGPIPE` and `SIGSEGV`) exported as `cob_sig_handler`.
///
/// # Arguments
///
/// * `signum` - Delivered POSIX signal number.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported async-signal-safe `cob_sig_handler` using only atomics and POSIX `write` / `_exit`."
)]
pub extern "C" fn cob_sig_handler(signum: i32) {
    LAST_CAUGHT_SIGNAL.store(signum, Ordering::SeqCst);
    let mut buf = [0_u8; 256];
    let mut pos = 0_usize;
    let push_slice = |dst: &mut [u8; 256], cursor: &mut usize, src: &[u8]| {
        for (slot, &b) in dst.iter_mut().skip(*cursor).zip(src.iter()) {
            *slot = b;
            *cursor += 1;
        }
    };
    push_slice(&mut buf, &mut pos, &[10_u8]);
    let loc_len = LAST_SIGNAL_LOC_LEN
        .load(Ordering::SeqCst)
        .min(LAST_SIGNAL_LOC_BYTES.len());
    if loc_len > 0 {
        for (out, slot) in buf
            .iter_mut()
            .skip(pos)
            .zip(LAST_SIGNAL_LOC_BYTES.iter().take(loc_len))
        {
            *out = slot.load(Ordering::Relaxed);
            pos += 1;
        }
        push_slice(&mut buf, &mut pos, b": ");
    }
    let desc: &[u8] = if signum == POSIX_SIGPIPE {
        b"broken pipe (signal SIGPIPE)"
    } else {
        b"attempt to reference invalid memory address (signal SIGSEGV)"
    };
    push_slice(&mut buf, &mut pos, desc);
    push_slice(&mut buf, &mut pos, &[10_u8, 10_u8]);
    #[cfg(any(unix, windows))]
    // SAFETY: `buf[..pos]` is stack-resident and fd `2` is standard error.
    unsafe {
        #[cfg(unix)]
        let _ignored = write(2, buf.as_ptr().cast::<c_void>(), pos);
        #[cfg(windows)]
        let _ignored = _write(
            2,
            buf.as_ptr().cast::<c_void>(),
            core::ffi::c_uint::try_from(pos).unwrap_or(0),
        );
    }
    #[cfg(target_family = "wasm")]
    {
        let _ignored = HostStderrWriter.write_all(buf.get(..pos).unwrap_or(&buf));
    }

    let jmp_env = ACTIVE_JMP_ENV.swap(core::ptr::null_mut(), Ordering::SeqCst);
    let jmp_fn = ACTIVE_JMP_FN.load(Ordering::SeqCst);
    if signum != POSIX_SIGPIPE && !jmp_env.is_null() && !jmp_fn.is_null() {
        // SAFETY: `jmp_env` and `jmp_fn` were registered by an active `cob_call_with_exception_check` frame.
        unsafe {
            let bridge: SiglongjmpBridgeFn =
                core::mem::transmute::<*mut (), SiglongjmpBridgeFn>(jmp_fn);
            bridge(jmp_env, 4);
        }
        return;
    }
    if signum != POSIX_SIGPIPE && WASM_EXCEPTION_CHECK_DEPTH.load(Ordering::SeqCst) > 0 {
        WASM_PENDING_JMP_CODE.store(4, Ordering::SeqCst);
        return;
    }

    if SIGNAL_EXIT_ENABLED.load(Ordering::SeqCst) {
        let code = if signum == POSIX_SIGPIPE {
            0
        } else {
            let mut realign_anchor = SignalStackRealignAnchor([0_u8; 32]);
            emit_fatal_signal_dump_realigned(&mut realign_anchor, loc_len);
            signum
        };
        #[cfg(any(unix, windows))]
        // SAFETY: `_exit` terminates immediately with POSIX signal status (`11` for `SIGSEGV`, `0` for `SIGPIPE`);
        // under `cfg(coverage)`, flush instrumentation counters first so `_exit` records `.profraw` hits.
        unsafe {
            #[cfg(coverage)]
            {
                let _ignored = __llvm_profile_write_file();
            }
            _exit(code);
        }
        #[cfg(target_family = "wasm")]
        {
            crate::exit_process_flushing_coverage(code);
        }
    }
}

/// 32-byte-aligned stack anchor forcing LLVM `X86FrameLowering` to emit dynamic stack realignment
/// (`and $-32, %esp`) on 32-bit `i686` Linux signal trampolines before SSE2 dump formatting runs.
#[repr(align(32))]
struct SignalStackRealignAnchor([u8; 32]);

/// Runs fatal `SIGSEGV` file cleanup and `-fdump` generation after [`SignalStackRealignAnchor`]
/// has aligned the caller's signal frame to at least a 16-byte boundary.
///
/// # Arguments
///
/// * `anchor` - 32-byte-aligned caller stack slot anchoring frame realignment.
/// * `loc_len` - Active byte length of `LAST_SIGNAL_LOC_BYTES`.
#[inline(never)]
fn emit_fatal_signal_dump_realigned(anchor: &mut SignalStackRealignAnchor, loc_len: usize) {
    anchor.0[0] = 1;
    core::hint::black_box(&*anchor);
    if !IN_FATAL_SIG_DUMP.swap(true, Ordering::SeqCst) {
        let mut loc_vec = Vec::with_capacity(loc_len);
        for slot in LAST_SIGNAL_LOC_BYTES.iter().take(loc_len) {
            loc_vec.push(slot.load(Ordering::Relaxed));
        }
        let loc_s = String::from_utf8_lossy(&loc_vec);
        crate::fileio_abi::implicit_close_open_files_with_warning(&loc_s);
        crate::m13_abi::emit_runtime_abort_dump("signal SIGSEGV");
        let _ignored = HostStderrWriter.flush();
        IN_FATAL_SIG_DUMP.store(false, Ordering::SeqCst);
    }
}

/// Configures the async-signal-safe fatal-dump re-entrancy latch for isolated child-process tests.
///
/// # Arguments
///
/// * `in_dump` - `true` to simulate an already-in-progress fatal signal dump.
pub fn set_in_fatal_sig_dump_for_test(in_dump: bool) {
    IN_FATAL_SIG_DUMP.store(in_dump, Ordering::SeqCst);
}

/// Redirects runtime standard streams or rescans environment options (`cob_set_runtime_option`).
///
/// # Arguments
///
/// * `opt` - Option selector (`COB_SET_RUNTIME_*`).
/// * `value` - Option payload (e.g. `FILE *` for `STDIN_FILE`/`STDOUT_FILE`/`STDERR_FILE`).
///
/// # Safety
///
/// For `COB_SET_RUNTIME_STD*_FILE`, non-null `value` must be a valid open C `FILE *`.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_set_runtime_option` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_set_runtime_option(opt: i32, value: *mut c_void) {
    match opt {
        COB_SET_RUNTIME_RESCAN_ENV => {
            crate::fileio_abi::bump_fileio_env_epoch();
            with_c_abi_state(CAbiRuntimeState::apply_env_stdio_redirections);
        }
        COB_SET_RUNTIME_STDIN_FILE | COB_SET_RUNTIME_STDOUT_FILE | COB_SET_RUNTIME_STDERR_FILE => {
            if value.is_null() {
                return;
            }
            let target_fd = opt - COB_SET_RUNTIME_STDIN_FILE;
            #[cfg(any(unix, windows))]
            {
                // SAFETY: Caller guarantees non-null `value` is a valid C `FILE *`.
                let src_fd = unsafe {
                    let _ignored = fflush(value);
                    fileno(value)
                };
                with_c_abi_state(|st| st.redirect_std_fd(target_fd, src_fd));
            }
            #[cfg(target_family = "wasm")]
            {
                with_c_abi_state(|st| {
                    let [c0, c1, c2] = &mut st.wasm_stdio_c_files;
                    let c_slot = match target_fd {
                        0 => c0,
                        1 => c1,
                        _ => c2,
                    };
                    *c_slot = value as usize;
                    #[cfg(target_os = "wasi")]
                    {
                        let [r0, r1, r2] = &mut st.wasm_stdio_rust_files;
                        let r_slot = match target_fd {
                            0 => r0,
                            1 => r1,
                            _ => r2,
                        };
                        *r_slot = None;
                    }
                    #[cfg(target_os = "unknown")]
                    {
                        let [p0, p1, p2] = &mut st.wasm_stdio_pal_fds;
                        let p_slot = match target_fd {
                            0 => p0,
                            1 => p1,
                            _ => p2,
                        };
                        if *p_slot >= 3 {
                            crate::wasi_pal::wasi_close_fd(*p_slot);
                            *p_slot = -1;
                        }
                    }
                    st.redirect_std_fd(target_fd, target_fd);
                });
            }
        }
        _ => {}
    }
}

/// Returns `true` on WebAssembly when `COB_PRE_LOAD` is active so unresolved symbols report entry-point missing.
#[cfg_attr(
    not(target_family = "wasm"),
    expect(
        clippy::missing_const_for_fn,
        reason = "Reads runtime `COB_PRE_LOAD` environment on WebAssembly targets."
    )
)]
#[must_use]
fn wasm_has_preload_override() -> bool {
    #[cfg(target_family = "wasm")]
    {
        with_global_runtime(|rt| rt.lookup_env("COB_PRE_LOAD"))
            .or_else(|| crate::rt_pal::rt_env_var("COB_PRE_LOAD"))
            .is_some_and(|v| !v.trim().is_empty())
    }
    #[cfg(not(target_family = "wasm"))]
    {
        false
    }
}

/// Returns `true` when `err` denotes an unresolved entry point inside an already-loaded/preloaded module.
///
/// # Arguments
///
/// * `err` - Dynamic resolution error.
#[must_use]
fn is_unresolved_entry_point_for_target(err: &coblang_common::CoblangError) -> bool {
    is_entry_point_missing_error(err) || wasm_has_preload_override()
}

#[cfg(target_os = "wasi")]
#[expect(
    unsafe_code,
    reason = "Audited `wasi-libc` `<stdio.h>` stream primitives for `cob_set_runtime_option` redirection."
)]
unsafe extern "C" {
    /// Writes `nmemb` items of `size` bytes from `ptr` to `stream`.
    ///
    /// # Arguments
    ///
    /// * `ptr` - Source byte buffer.
    /// * `size` - Element byte size (`1`).
    /// * `nmemb` - Number of elements to write.
    /// * `stream` - Open `wasi-libc` `FILE *`.
    fn fwrite(ptr: *const c_void, size: usize, nmemb: usize, stream: *mut c_void) -> usize;
    /// Flushes `stream` (`0` on success).
    ///
    /// # Arguments
    ///
    /// * `stream` - Open `wasi-libc` `FILE *`.
    fn fflush(stream: *mut c_void) -> c_int;
    /// Reads one unsigned byte (`0..=255`) or `EOF` (`-1`) from `stream`.
    ///
    /// # Arguments
    ///
    /// * `stream` - Open `wasi-libc` `FILE *`.
    fn fgetc(stream: *mut c_void) -> c_int;
}

/// Reads one line from a WebAssembly redirected `stdin` stream (`COB_STDIN_FILE` or `COB_SET_RUNTIME_STDIN_FILE`)
/// when active, or returns `None` when standard console input is not redirected.
#[cfg(target_family = "wasm")]
#[must_use]
pub fn try_read_wasi_redirected_stdin_line() -> Option<Vec<u8>> {
    #[cfg(target_os = "wasi")]
    use std::io::Read as _;
    with_c_abi_state(|st| {
        let [c_fp, _, _] = st.wasm_stdio_c_files;
        if c_fp != 0 {
            let mut out = Vec::new();
            #[cfg(target_os = "wasi")]
            loop {
                #[expect(
                    unsafe_code,
                    reason = "Reads bytes up to LF/EOF from caller-supplied `FILE *`."
                )]
                // SAFETY: `c_fp` is an open `FILE *` registered via `cob_set_runtime_option`.
                let ch = unsafe { fgetc(c_fp as *mut c_void) };
                if ch < 0 {
                    break;
                }
                let b = u8::try_from(ch & 0xFF).unwrap_or(0);
                out.push(b);
                if b == b'\n' {
                    break;
                }
            }
            #[cfg(target_os = "unknown")]
            {
                #[expect(
                    unsafe_code,
                    reason = "Reads bytes from caller-registered `FreestandingCFile *`."
                )]
                // SAFETY: `c_fp` is a `FreestandingCFile *` registered via `cob_set_runtime_option`.
                let fd = unsafe { (*(c_fp as *mut crate::wasi_pal::FreestandingCFile)).fd };
                let mut byte = [0_u8; 1];
                loop {
                    #[expect(
                        unsafe_code,
                        reason = "Reads 1 byte from freestanding C stream descriptor."
                    )]
                    // SAFETY: `byte` is a 1-byte stack buffer.
                    let n = unsafe {
                        crate::wasi_pal::coblang_rt_freestanding_read(fd, byte.as_mut_ptr(), 1)
                    };
                    if n != 1 {
                        break;
                    }
                    out.push(byte[0]);
                    if byte[0] == b'\n' {
                        break;
                    }
                }
            }
            return Some(out);
        }
        #[cfg(target_os = "unknown")]
        {
            let [pal_fd, _, _] = st.wasm_stdio_pal_fds;
            if pal_fd >= 3 {
                let mut out = Vec::new();
                let mut byte = [0_u8; 1];
                while crate::wasi_pal::wasi_fd_read(pal_fd, &mut byte).ok() == Some(1) {
                    out.push(byte[0]);
                    if byte[0] == b'\n' {
                        break;
                    }
                }
                return Some(out);
            }
        }
        #[cfg(target_os = "wasi")]
        if let [Some(file), _, _] = &mut st.wasm_stdio_rust_files {
            let mut out = Vec::new();
            let mut byte = [0_u8; 1];
            while file.read(&mut byte).ok() == Some(1) {
                out.push(byte[0]);
                if byte[0] == b'\n' {
                    break;
                }
            }
            return Some(out);
        }
        None
    })
}

/// Standard output writer routing through `rt_stdout()` and honoring
/// `cob_set_runtime_option` / `COB_STDOUT_FILE` on WebAssembly targets.
#[derive(Debug, Default, Clone, Copy)]
pub struct HostStdoutWriter;

impl Write for HostStdoutWriter {
    /// Writes `buf` to standard output (or active WASI redirected `stdout`).
    ///
    /// # Arguments
    ///
    /// * `buf` - Byte slice to write.
    ///
    /// # Errors
    ///
    /// Propagates underlying stream write errors.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        #[cfg(target_family = "wasm")]
        {
            let handled = with_c_abi_state(|st| {
                let [_, c_fp, _] = st.wasm_stdio_c_files;
                if c_fp != 0 {
                    #[cfg(target_os = "wasi")]
                    #[expect(
                        unsafe_code,
                        reason = "Writes `buf` to caller-registered `wasi-libc` `FILE *`."
                    )]
                    // SAFETY: `c_fp` is an open `FILE *` registered via `cob_set_runtime_option`.
                    unsafe {
                        let _ignored =
                            fwrite(buf.as_ptr().cast(), 1, buf.len(), c_fp as *mut c_void);
                        let _ignored = fflush(c_fp as *mut c_void);
                    }
                    #[cfg(target_os = "unknown")]
                    #[expect(
                        unsafe_code,
                        reason = "Writes `buf` to caller-registered `FreestandingCFile *`."
                    )]
                    // SAFETY: `c_fp` is an open `FreestandingCFile *` registered via `cob_set_runtime_option`.
                    unsafe {
                        let fd = (*(c_fp as *mut crate::wasi_pal::FreestandingCFile)).fd;
                        let _ignored = crate::wasi_pal::coblang_rt_freestanding_write(
                            fd,
                            buf.as_ptr(),
                            buf.len(),
                        );
                    }
                    return Some(Ok(buf.len()));
                }
                #[cfg(target_os = "unknown")]
                {
                    let [_, pal_fd, _] = st.wasm_stdio_pal_fds;
                    if pal_fd >= 3 {
                        return Some(
                            crate::wasi_pal::wasi_fd_write_all(pal_fd, buf).map(|()| buf.len()),
                        );
                    }
                }
                #[cfg(target_os = "wasi")]
                if let [_, Some(f), _] = &mut st.wasm_stdio_rust_files {
                    return Some(f.write(buf));
                }
                None
            });
            if let Some(res) = handled {
                return res;
            }
        }
        let res = crate::rt_pal::rt_stdout().write(buf);
        #[cfg(any(windows, target_family = "wasm"))]
        if let Err(err) = &res
            && (err.kind() == io::ErrorKind::BrokenPipe
                || matches!(err.raw_os_error(), Some(29 | 32 | 64 | 109 | 232)))
            && crate::rt_pal::rt_env_var("COB_SIGNAL_REGIME")
                .as_deref()
                .map(str::trim)
                != Some("2")
        {
            cob_sig_handler(POSIX_SIGPIPE);
        }
        res
    }

    /// Flushes standard output (or active WASI redirected `stdout`).
    ///
    /// # Errors
    ///
    /// Propagates underlying stream flush errors.
    fn flush(&mut self) -> io::Result<()> {
        #[cfg(target_family = "wasm")]
        {
            let handled = with_c_abi_state(|st| {
                let [_, c_fp, _] = st.wasm_stdio_c_files;
                if c_fp != 0 {
                    #[cfg(target_os = "wasi")]
                    #[expect(
                        unsafe_code,
                        reason = "Flushes caller-registered `wasi-libc` `FILE *`."
                    )]
                    // SAFETY: `c_fp` is an open `FILE *` registered via `cob_set_runtime_option`.
                    unsafe {
                        let _ignored = fflush(c_fp as *mut c_void);
                    }
                    return Some(Ok(()));
                }
                #[cfg(target_os = "unknown")]
                {
                    let [_, pal_fd, _] = st.wasm_stdio_pal_fds;
                    if pal_fd >= 3 {
                        let _ignored = crate::wasi_pal::wasi_fd_sync(pal_fd);
                        return Some(Ok(()));
                    }
                }
                #[cfg(target_os = "wasi")]
                if let [_, Some(f), _] = &mut st.wasm_stdio_rust_files {
                    return Some(f.flush());
                }
                None
            });
            if let Some(res) = handled {
                return res;
            }
        }
        let res = crate::rt_pal::rt_stdout().flush();
        #[cfg(windows)]
        if let Err(err) = &res
            && (err.kind() == io::ErrorKind::BrokenPipe
                || matches!(err.raw_os_error(), Some(29 | 32 | 64 | 109 | 232)))
            && crate::rt_pal::rt_env_var("COB_SIGNAL_REGIME")
                .as_deref()
                .map(str::trim)
                != Some("2")
        {
            cob_sig_handler(POSIX_SIGPIPE);
        }
        res
    }
}

/// Standard error writer routing through `rt_stderr()` and honoring
/// `cob_set_runtime_option` / `COB_STDERR_FILE` on WebAssembly targets.
#[derive(Debug, Default, Clone, Copy)]
pub struct HostStderrWriter;

impl Write for HostStderrWriter {
    /// Writes `buf` to standard error (or active WASI redirected `stderr`).
    ///
    /// # Arguments
    ///
    /// * `buf` - Byte slice to write.
    ///
    /// # Errors
    ///
    /// Propagates underlying stream write errors.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        #[cfg(target_family = "wasm")]
        {
            let handled = with_c_abi_state(|st| {
                let [_, _, c_fp] = st.wasm_stdio_c_files;
                if c_fp != 0 {
                    #[cfg(target_os = "wasi")]
                    #[expect(
                        unsafe_code,
                        reason = "Writes `buf` to caller-registered `wasi-libc` `FILE *`."
                    )]
                    // SAFETY: `c_fp` is an open `FILE *` registered via `cob_set_runtime_option`.
                    unsafe {
                        let _ignored =
                            fwrite(buf.as_ptr().cast(), 1, buf.len(), c_fp as *mut c_void);
                        let _ignored = fflush(c_fp as *mut c_void);
                    }
                    #[cfg(target_os = "unknown")]
                    #[expect(
                        unsafe_code,
                        reason = "Writes `buf` to caller-registered `FreestandingCFile *`."
                    )]
                    // SAFETY: `c_fp` is an open `FreestandingCFile *` registered via `cob_set_runtime_option`.
                    unsafe {
                        let fd = (*(c_fp as *mut crate::wasi_pal::FreestandingCFile)).fd;
                        let _ignored = crate::wasi_pal::coblang_rt_freestanding_write(
                            fd,
                            buf.as_ptr(),
                            buf.len(),
                        );
                    }
                    return Some(Ok(buf.len()));
                }
                #[cfg(target_os = "unknown")]
                {
                    let [_, _, pal_fd] = st.wasm_stdio_pal_fds;
                    if pal_fd >= 3 {
                        return Some(
                            crate::wasi_pal::wasi_fd_write_all(pal_fd, buf).map(|()| buf.len()),
                        );
                    }
                }
                #[cfg(target_os = "wasi")]
                if let [_, _, Some(f)] = &mut st.wasm_stdio_rust_files {
                    return Some(f.write(buf));
                }
                None
            });
            if let Some(res) = handled {
                return res;
            }
        }
        crate::rt_pal::rt_stderr().write(buf)
    }

    /// Flushes standard error (or active WASI redirected `stderr`).
    ///
    /// # Errors
    ///
    /// Propagates underlying stream flush errors.
    fn flush(&mut self) -> io::Result<()> {
        #[cfg(target_family = "wasm")]
        {
            let handled = with_c_abi_state(|st| {
                let [_, _, c_fp] = st.wasm_stdio_c_files;
                if c_fp != 0 {
                    #[cfg(target_os = "wasi")]
                    #[expect(
                        unsafe_code,
                        reason = "Flushes caller-registered `wasi-libc` `FILE *`."
                    )]
                    // SAFETY: `c_fp` is an open `FILE *` registered via `cob_set_runtime_option`.
                    unsafe {
                        let _ignored = fflush(c_fp as *mut c_void);
                    }
                    return Some(Ok(()));
                }
                #[cfg(target_os = "unknown")]
                {
                    let [_, _, pal_fd] = st.wasm_stdio_pal_fds;
                    if pal_fd >= 3 {
                        let _ignored = crate::wasi_pal::wasi_fd_sync(pal_fd);
                        return Some(Ok(()));
                    }
                }
                #[cfg(target_os = "wasi")]
                if let [_, _, Some(f)] = &mut st.wasm_stdio_rust_files {
                    return Some(f.flush());
                }
                None
            });
            if let Some(res) = handled {
                return res;
            }
        }
        crate::rt_pal::rt_stderr().flush()
    }
}

/// Queries environment variable `name` and returns a runtime-owned C string (or null when unset).
///
/// # Arguments
///
/// * `name` - NUL-terminated variable name (`const char *` or `const unsigned char *`).
///
/// # Safety
///
/// Non-null `name` must reference a NUL-terminated byte string.
#[unsafe(no_mangle)]
#[expect(unsafe_code, reason = "Exported clean-room `cob_getenv` C-ABI symbol.")]
pub unsafe extern "C" fn cob_getenv(name: *const c_void) -> *mut c_char {
    if name.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: Validated non-null `name`.
    let key = unsafe { c_str_or_empty(name.cast::<c_char>()) };
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return core::ptr::null_mut();
    }
    let val = if let Some(v) = with_global_runtime(|rt| rt.lookup_env(trimmed))
        .or_else(|| crate::rt_pal::rt_env_var(trimmed))
    {
        v
    } else if trimmed.eq_ignore_ascii_case("COB_UNIX_LF") {
        String::from("1")
    } else {
        return core::ptr::null_mut();
    };
    let Ok(cstr) = CString::new(val) else {
        return core::ptr::null_mut();
    };
    with_c_abi_state(|st| {
        st.pinned_c_strings.push(cstr);
        st.pinned_c_strings
            .last()
            .map_or(core::ptr::null_mut(), |s| s.as_ptr().cast_mut())
    })
}

/// Removes environment variable `name` (`cob_unsetenv`), returning `0` on success or `-1` on null/invalid input.
///
/// # Arguments
///
/// * `name` - NUL-terminated variable name.
///
/// # Safety
///
/// Non-null `name` must reference a NUL-terminated byte string.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_unsetenv` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_unsetenv(name: *const c_void) -> i32 {
    if name.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `name`.
    let key = unsafe { c_str_or_empty(name.cast::<c_char>()) };
    let trimmed = key.trim();
    if trimmed.is_empty() || trimmed.contains('=') {
        return -1;
    }
    crate::rt_pal::rt_unset_env(trimmed);
    crate::fileio_abi::bump_fileio_env_epoch();
    0
}

/// Returns the most recent exit/return/signal code captured by `cob_call_with_exception_check`.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_last_exit_code` C-ABI symbol."
)]
pub extern "C" fn cob_last_exit_code() -> i32 {
    with_c_abi_state(|st| st.last_exit_code)
}

/// Returns the most recent runtime error message NUL-terminated C string.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_last_runtime_error` C-ABI symbol."
)]
pub extern "C" fn cob_last_runtime_error() -> *const c_char {
    with_c_abi_state(|st| st.last_error_cstr.as_ptr())
}

/// Writes `"note: <msg>"` followed by a newline to standard error (`cob_runtime_hint` backend).
///
/// # Arguments
///
/// * `msg` - Nullable NUL-terminated message string.
///
/// # Safety
///
/// Non-null `msg` must point to a valid NUL-terminated C string.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_runtime_hint_msg` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_runtime_hint_msg(msg: *const c_char) {
    if msg.is_null() {
        return;
    }
    // SAFETY: Validated non-null `msg`.
    let text = unsafe { c_str_or_empty(msg) };
    let _ignored = writeln!(HostStderrWriter, "note: {text}");
    let _ignored = HostStderrWriter.flush();
}

/// Returns the singleton stderr-tee mutex used during `cob_call_with_exception_check`.
#[cfg(any(unix, windows))]
fn exception_check_tee_slot() -> &'static Mutex<(c_int, Option<std::thread::JoinHandle<String>>)> {
    /// Active stderr tee state (`(saved_stderr_fd, join_handle)`).
    static EXCEPTION_CHECK_TEE: OnceLock<Mutex<(c_int, Option<std::thread::JoinHandle<String>>)>> =
        OnceLock::new();
    EXCEPTION_CHECK_TEE.get_or_init(|| Mutex::new((-1, None)))
}

/// Redirects `target_fd` onto `pipe_fn()`'s write end, returning `(reader, saved_fd)` on success.
///
/// # Arguments
///
/// * `target_fd` - Standard descriptor to tee (`2` for stderr).
/// * `pipe_fn` - Pipe constructor (`std::io::pipe` in production).
#[must_use]
pub fn open_stderr_tee_pipe_with(
    target_fd: c_int,
    pipe_fn: fn() -> io::Result<(io::PipeReader, io::PipeWriter)>,
) -> Option<(io::PipeReader, c_int)> {
    let _ignored = HostStderrWriter.flush();
    #[cfg(any(unix, windows))]
    #[expect(
        unsafe_code,
        reason = "Duplicates `target_fd` and redirects via `dup2`."
    )]
    // SAFETY: `fflush(NULL)`, `dup`, `dup2`, and `close` operate on integer file descriptors.
    unsafe {
        let _ignored = fflush(core::ptr::null_mut());
        #[cfg(windows)]
        let saved =
            crate::cob_gcobol_posix_abi::with_suppressed_ucrt_invalid_param(|| dup(target_fd));
        #[cfg(unix)]
        let saved = dup(target_fd);
        if saved < 0 {
            return None;
        }
        let Ok((reader, writer)) = pipe_fn() else {
            let _ignored = close(saved);
            return None;
        };
        #[cfg(unix)]
        {
            let _ignored = dup2(writer.as_raw_fd(), target_fd);
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::IntoRawHandle as _;
            crate::cob_gcobol_posix_abi::with_suppressed_ucrt_invalid_param(|| {
                let w_fd = _open_osfhandle(writer.into_raw_handle() as isize, 0);
                let _ignored = dup2(w_fd, target_fd);
                let _ignored = close(w_fd);
            });
        }
        Some((reader, saved))
    }
    #[cfg(target_family = "wasm")]
    {
        _ = (target_fd, pipe_fn);
        None
    }
}

/// Installs a temporary stderr tee pipe using `pipe_fn` while `cob_call_with_exception_check` is active.
///
/// # Arguments
///
/// * `pipe_fn` - Pipe constructor (`std::io::pipe` in production).
pub fn start_exception_check_stderr_tee_with(
    pipe_fn: fn() -> io::Result<(io::PipeReader, io::PipeWriter)>,
) {
    let _ignored = stop_exception_check_stderr_tee();
    #[cfg(target_family = "wasm")]
    {
        _ = pipe_fn;
    }
    #[cfg(any(unix, windows))]
    {
        let Some((mut reader, saved_fd)) = open_stderr_tee_pipe_with(2, pipe_fn) else {
            return;
        };
        let handle = std::thread::spawn(move || {
            use std::io::Read as _;
            let mut captured = Vec::new();
            let mut chunk = [0_u8; 512];
            loop {
                let n = reader.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                let slice = chunk.get(..n).unwrap_or(&[]);
                captured.extend_from_slice(slice);
                #[expect(unsafe_code, reason = "Forwards teed stderr bytes to saved real fd 2.")]
                // SAFETY: `saved_fd` remains open until after `handle.join()` completes.
                unsafe {
                    #[cfg(unix)]
                    let _ignored = write(saved_fd, slice.as_ptr().cast::<c_void>(), slice.len());
                    #[cfg(windows)]
                    let _ignored = _write(
                        saved_fd,
                        slice.as_ptr().cast::<c_void>(),
                        core::ffi::c_uint::try_from(slice.len()).unwrap_or(0),
                    );
                }
            }
            let text = String::from_utf8_lossy(&captured);
            let mut last_diag = String::new();
            for line in text.lines() {
                if let Some(rest) = line.strip_prefix("libcob: ") {
                    let normalized = rest
                        .strip_prefix("error: ")
                        .map_or_else(|| rest.replacen(": error: ", ": ", 1), ToOwned::to_owned);
                    if !normalized.is_empty() {
                        last_diag = normalized;
                    }
                }
            }
            last_diag
        });
        let mut guard = exception_check_tee_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = (saved_fd, Some(handle));
    }
}

/// Installs a temporary stderr tee pipe while `cob_call_with_exception_check` is active.
fn start_exception_check_stderr_tee() {
    start_exception_check_stderr_tee_with(io::pipe);
}

/// Restores `fd 2` and joins the active stderr tee thread, returning any captured `libcob:` error line.
#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::missing_const_for_fn,
        reason = "Unix and Windows `dup2` + thread-join teardown prevents `const fn`."
    )
)]
fn stop_exception_check_stderr_tee() -> Option<String> {
    #[cfg(target_family = "wasm")]
    {
        None
    }
    #[cfg(any(unix, windows))]
    {
        let (saved_fd, handle_opt) = {
            let mut g = exception_check_tee_slot()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let s = g.0;
            g.0 = -1;
            (s, g.1.take())
        };
        if saved_fd >= 0 {
            let _ignored = HostStderrWriter.flush();
            #[expect(
                unsafe_code,
                reason = "Restores original fd 2, closing the tee pipe write end."
            )]
            // SAFETY: `saved_fd` was duplicated from fd 2 in `start_exception_check_stderr_tee`.
            unsafe {
                let _ignored = fflush(core::ptr::null_mut());
                let _ignored = dup2(saved_fd, 2);
            }
        }
        let joined = handle_opt
            .and_then(|h| h.join().ok())
            .filter(|s| !s.is_empty());
        if saved_fd >= 0 {
            #[expect(
                unsafe_code,
                reason = "Closes saved duplicate fd after tee thread finishes."
            )]
            // SAFETY: `saved_fd` is no longer used by the joined tee thread.
            unsafe {
                let _ignored = close(saved_fd);
            }
        }
        joined
    }
}

/// Records normalized `libcob:` fatal error lines in `wasm_teed_diag` when `cob_call_with_exception_check` is active.
///
/// # Arguments
///
/// * `text` - Raw `stderr` diagnostic text emitted by a runtime bound or numeric check.
pub fn record_exception_check_diag_text(text: &str) {
    if WASM_EXCEPTION_CHECK_DEPTH.load(Ordering::SeqCst) == 0
        && ACTIVE_JMP_ENV.load(Ordering::SeqCst).is_null()
    {
        return;
    }
    let mut last_diag = String::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("libcob: ") {
            let normalized = rest
                .strip_prefix("error: ")
                .map_or_else(|| rest.replacen(": error: ", ": ", 1), ToOwned::to_owned);
            if !normalized.is_empty() {
                last_diag = normalized;
            }
        }
    }
    if !last_diag.is_empty() {
        with_c_abi_state(|st| {
            st.wasm_teed_diag = Some(last_diag);
        });
    }
}

/// Arms `cob_call_with_exception_check` non-local jump state before invoking [`cob_call_checked_inner`].
///
/// # Arguments
///
/// * `jmp_env` - Caller `sigjmp_buf` buffer pointer.
/// * `jmp_fn` - Bridge callback invoking `siglongjmp`.
///
/// # Safety
///
/// `jmp_env` must remain valid until [`cob_finish_exception_check`] or [`cob_leave_exception_check`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_enter_exception_check` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_enter_exception_check(
    jmp_env: *mut c_void,
    jmp_fn: Option<SiglongjmpBridgeFn>,
) {
    LAST_CAUGHT_SIGNAL.store(0, Ordering::SeqCst);
    WASM_PENDING_JMP_CODE.store(0, Ordering::SeqCst);
    ACTIVE_JMP_ENV.store(jmp_env, Ordering::SeqCst);
    ACTIVE_JMP_FN.store(
        jmp_fn.map_or(core::ptr::null_mut(), |f| (f as *const ()).cast_mut()),
        Ordering::SeqCst,
    );
    with_c_abi_state(|st| {
        st.wasm_teed_diag = None;
    });
    with_global_runtime(|rt| rt.exceptions_mut().clear_last_exception());
    #[cfg(target_family = "wasm")]
    let use_polling_guard = true;
    #[cfg(not(target_family = "wasm"))]
    let use_polling_guard = crate::wasm_host_abi::is_memory_vfs_mode_active();
    if !jmp_env.is_null() && jmp_fn.is_some() {
        start_exception_check_stderr_tee();
    } else if use_polling_guard {
        let _ignored = WASM_EXCEPTION_CHECK_DEPTH.fetch_add(1, Ordering::SeqCst);
        start_exception_check_stderr_tee();
    }
}

/// Invokes `name` inside an active `cob_call_with_exception_check` guard.
///
/// # Arguments
///
/// * `name` - Target COBOL/C module name.
/// * `arg_count` - Number of arguments in `arg_ptrs`.
/// * `arg_ptrs` - Argument pointer array.
///
/// # Safety
///
/// Must uphold the pointer validity contract of [`cob_call`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_call_checked_inner` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_call_checked_inner(
    name: *const c_char,
    arg_count: i32,
    arg_ptrs: *const *mut c_void,
) -> i32 {
    // SAFETY: Nullable `name` handled by `c_str_or_empty`.
    let mod_name = unsafe { c_str_or_empty(name) };
    let trimmed = mod_name.trim().to_owned();
    ensure_env_preloads_loaded();
    let env_lib = crate::rt_pal::rt_env_var("COB_LIBRARY_PATH");
    if let Err(err) = resolve_dynamic_module_for_caller(&trimmed, None, env_lib.as_deref()) {
        let short_msg = if is_unresolved_entry_point_for_target(&err) {
            format!("entry point '{trimmed}' not found")
        } else {
            format!("module '{trimmed}' not found")
        };
        let _ignored = writeln!(HostStderrWriter, "libcob: error: {short_msg}");
        let _ignored = HostStderrWriter.flush();
        with_c_abi_state(|st| {
            st.last_unresolved_call = trimmed;
            st.last_exit_code = -1;
            st.last_error_cstr = CString::new(short_msg).unwrap_or_default();
        });
        ACTIVE_JMP_ENV.store(core::ptr::null_mut(), Ordering::SeqCst);
        if WASM_EXCEPTION_CHECK_DEPTH.load(Ordering::SeqCst) > 0 {
            let _ignored = WASM_EXCEPTION_CHECK_DEPTH.fetch_sub(1, Ordering::SeqCst);
        }
        let _ignored = stop_exception_check_stderr_tee();
        return -1;
    }
    // SAFETY: Forwarded from caller preconditions.
    let rc = unsafe { cob_call(name, arg_count, arg_ptrs) };
    if !has_pending_wasm_exception_jump() {
        with_c_abi_state(|st| {
            st.last_exit_code = rc;
        });
    }
    0
}

/// Disarms `cob_call_with_exception_check` on normal return (`call_rc == 0` or `-1`).
///
/// # Arguments
///
/// * `call_rc` - Status returned by [`cob_call_checked_inner`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_finish_exception_check` C-ABI symbol."
)]
pub extern "C" fn cob_finish_exception_check(call_rc: i32) -> i32 {
    if WASM_EXCEPTION_CHECK_DEPTH.load(Ordering::SeqCst) > 0 {
        let _ignored = WASM_EXCEPTION_CHECK_DEPTH.fetch_sub(1, Ordering::SeqCst);
    }
    let wasm_jmp = WASM_PENDING_JMP_CODE.swap(0, Ordering::SeqCst);
    if wasm_jmp != 0 {
        return cob_leave_exception_check(wasm_jmp);
    }
    ACTIVE_JMP_ENV.store(core::ptr::null_mut(), Ordering::SeqCst);
    ACTIVE_JMP_FN.store(core::ptr::null_mut(), Ordering::SeqCst);
    let _ignored = stop_exception_check_stderr_tee();
    call_rc
}

/// Finalizes non-local jump recovery for `cob_call_with_exception_check` (`1`=STOP RUN, `2`=fatal error, `4`=signal).
///
/// # Arguments
///
/// * `jmp_code` - Non-zero code passed to `siglongjmp`.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_leave_exception_check` C-ABI symbol."
)]
pub extern "C" fn cob_leave_exception_check(jmp_code: i32) -> i32 {
    ACTIVE_JMP_ENV.store(core::ptr::null_mut(), Ordering::SeqCst);
    ACTIVE_JMP_FN.store(core::ptr::null_mut(), Ordering::SeqCst);
    let teed_diag = stop_exception_check_stderr_tee();
    while with_global_runtime(|rt| rt.call_depth()) > 0 {
        coblang_rt_leave_call();
    }
    with_c_abi_state(|st| {
        st.module_stack.clear();
        let in_mem_diag = st.wasm_teed_diag.take();
        if let Some(d) = teed_diag.or(in_mem_diag)
            && jmp_code == 2
        {
            st.last_error_cstr = CString::new(d).unwrap_or_default();
        }
        match jmp_code {
            1 => 1,
            2 => -1,
            3 => -2,
            _ => {
                let sig = LAST_CAUGHT_SIGNAL.load(Ordering::SeqCst);
                st.last_exit_code = if sig != 0 { sig } else { POSIX_SIGSEGV };
                let desc = if sig == POSIX_SIGPIPE {
                    "broken pipe (signal SIGPIPE)"
                } else {
                    "attempt to reference invalid memory address (signal SIGSEGV)"
                };
                st.last_error_cstr = CString::new(desc).unwrap_or_default();
                -3
            }
        }
    })
}

/// Intercepts `STOP RUN` or fatal unhandled COBOL exceptions when `cob_call_with_exception_check` is active.
///
/// Called from `m11_abi::free_all_tracked_heap_blocks` during `coblang_rt_prepare_stop_run`.
///
/// # Arguments
///
/// * `explicit_status` - Optional explicit `STOP RUN` status overriding `RETURN-CODE`.
pub fn try_intercept_stop_run_or_fatal(explicit_status: Option<i32>) {
    let jmp_env = ACTIVE_JMP_ENV.swap(core::ptr::null_mut(), Ordering::SeqCst);
    let jmp_fn = ACTIVE_JMP_FN.load(Ordering::SeqCst);
    let wasm_guarded = WASM_EXCEPTION_CHECK_DEPTH.load(Ordering::SeqCst) > 0;
    if (jmp_env.is_null() || jmp_fn.is_null()) && !wasm_guarded {
        return;
    }
    if wasm_guarded && has_pending_wasm_exception_jump() {
        return;
    }
    let fatal_opt = with_global_runtime(|rt| {
        rt.exceptions()
            .last_record()
            .filter(|rec| rec.code.default_severity() == ExceptionSeverity::Fatal)
            .cloned()
    });
    let jmp_code = if let Some(rec) = fatal_opt {
        let msg = if rec.location.is_empty() {
            format!("unhandled fatal exception: {}", rec.code.cobol_name())
        } else {
            format!(
                "{}: unhandled fatal exception: {}",
                rec.location,
                rec.code.cobol_name()
            )
        };
        with_c_abi_state(|st| {
            st.last_exit_code = -1;
            st.last_error_cstr = CString::new(msg).unwrap_or_default();
        });
        2
    } else {
        let status = explicit_status.unwrap_or_else(|| with_global_runtime(|rt| rt.return_code()));
        with_c_abi_state(|st| {
            st.last_exit_code = status;
        });
        1
    };
    if wasm_guarded && (jmp_env.is_null() || jmp_fn.is_null()) {
        WASM_PENDING_JMP_CODE.store(jmp_code, Ordering::SeqCst);
        return;
    }
    #[expect(
        unsafe_code,
        reason = "Invokes registered `siglongjmp` bridge after releasing all Rust mutex guards."
    )]
    // SAFETY: All Rust mutexes are unlocked; `jmp_env` and `jmp_fn` belong to the active C caller frame.
    unsafe {
        let bridge: SiglongjmpBridgeFn =
            core::mem::transmute::<*mut (), SiglongjmpBridgeFn>(jmp_fn);
        bridge(jmp_env, jmp_code);
    }
}

#[cfg(windows)]
/// Audited Win32 Fiber bridge implementing SEH-free non-local exit recovery and UCRT
/// fiber-local (`__acrt_ptd` FLS) signal propagation for `cob_call_with_exception_check`.
mod win32_fiber_exception {
    use core::ffi::{c_char, c_int, c_void};
    use std::cell::Cell;

    /// Windows UCRT `SIGILL` signal number (`4`), stored per-fiber in `__acrt_ptd`.
    const WIN32_UCRT_SIGILL: c_int = 4;
    /// Windows UCRT `SIGFPE` signal number (`8`), stored per-fiber in `__acrt_ptd`.
    const WIN32_UCRT_SIGFPE: c_int = 8;

    /// Fiber starter callback signature (`LPFIBER_START_ROUTINE`).
    type FiberStartRoutine = unsafe extern "system" fn(*mut c_void);

    thread_local! {
        /// Active Win32 worker fiber address (`0` when the thread is not inside a worker fiber).
        static ACTIVE_WORKER_FIBER: Cell<usize> = const { Cell::new(0) };
    }

    #[expect(
        unsafe_code,
        reason = "Audited `kernel32` Win32 Fiber FFI declarations (`ConvertThreadToFiber`, `ConvertFiberToThread`, `CreateFiber`, `SwitchToFiber`, `DeleteFiber`)."
    )]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        /// Converts the current OS thread into a fiber and returns its fiber context address.
        ///
        /// # Arguments
        ///
        /// * `lpParameter` - Optional user context pointer (`null`).
        pub(super) fn ConvertThreadToFiber(lpParameter: *mut c_void) -> *mut c_void;
        /// Converts the current fiber back into a normal OS thread.
        pub(super) fn ConvertFiberToThread() -> i32;
        /// Allocates a new Win32 fiber stack (`dwStackSize == 0` uses PE header default reserve) bound to `lpStartAddress`.
        ///
        /// # Arguments
        ///
        /// * `dwStackSize` - Initial stack commit size (`0` = executable default).
        /// * `lpStartAddress` - Fiber entry routine.
        /// * `lpParameter` - Opaque parameter passed to `lpStartAddress`.
        pub(super) fn CreateFiber(
            dwStackSize: usize,
            lpStartAddress: FiberStartRoutine,
            lpParameter: *mut c_void,
        ) -> *mut c_void;
        /// Cooperatively switches execution on the current OS thread to `lpFiber`.
        ///
        /// # Arguments
        ///
        /// * `lpFiber` - Target Win32 fiber handle.
        pub(super) fn SwitchToFiber(lpFiber: *mut c_void);
        /// Releases an inactive Win32 fiber stack allocated by [`CreateFiber`].
        ///
        /// # Arguments
        ///
        /// * `lpFiber` - Inactive Win32 fiber handle to free.
        pub(super) fn DeleteFiber(lpFiber: *mut c_void);
    }

    /// Returns the currently executing Win32 worker fiber address on this thread (`0` if top-level).
    pub(super) fn active_worker_fiber_addr() -> usize {
        ACTIVE_WORKER_FIBER.with(Cell::get)
    }

    /// Updates the currently executing Win32 worker fiber address on this thread.
    ///
    /// # Arguments
    ///
    /// * `addr` - Active worker fiber address (`0` when leaving the outermost worker fiber).
    pub(super) fn set_active_worker_fiber_addr(addr: usize) {
        ACTIVE_WORKER_FIBER.with(|slot| slot.set(addr));
    }

    /// Snapshots a single UCRT fiber-local (`__acrt_ptd` FLS) signal handler on the calling fiber without altering it.
    ///
    /// # Arguments
    ///
    /// * `signum` - UCRT fiber-local exception signal (`4` = `SIGILL`, `8` = `SIGFPE`, `11` = `SIGSEGV`).
    fn snapshot_one_ucrt_fiber_signal(signum: c_int) -> usize {
        crate::cob_gcobol_posix_abi::with_suppressed_ucrt_invalid_param(|| {
            #[expect(
                unsafe_code,
                reason = "Audited UCRT `signal` probe-and-restore on the calling fiber's `__acrt_ptd`."
            )]
            // SAFETY: Temporarily swapping to `SIG_DFL` (`0`) and restoring `prev` on the current fiber is single-thread atomic.
            unsafe {
                let prev = super::signal(signum, 0);
                let _ignored = super::signal(signum, prev);
                prev
            }
        })
    }

    /// Captures the calling thread/fiber's active UCRT fiber-local `(SIGILL, SIGFPE, SIGSEGV)` dispositions.
    ///
    /// Microsoft's Universal CRT (`ucrtbase.dll`) stores `_pxcptacttab` (`SIGILL`, `SIGFPE`, `SIGSEGV`)
    /// in Fiber-Local Storage (`FlsAlloc`), so a freshly created Win32 fiber starts with `SIG_DFL` (`0`)
    /// unless the caller's dispositions are explicitly propagated onto the worker fiber.
    pub(super) fn snapshot_caller_ucrt_fiber_signals() -> (usize, usize, usize) {
        (
            snapshot_one_ucrt_fiber_signal(WIN32_UCRT_SIGILL),
            snapshot_one_ucrt_fiber_signal(WIN32_UCRT_SIGFPE),
            snapshot_one_ucrt_fiber_signal(super::POSIX_SIGSEGV),
        )
    }

    /// Shared stack-allocated state passed between [`super::cob_call_with_exception_check_win32`] and its worker fiber.
    #[repr(C)]
    pub(super) struct WinExceptionFiberCtx {
        /// Caller fiber handle (`ConvertThreadToFiber` or outer active worker fiber).
        pub(super) caller_fiber: *mut c_void,
        /// Target COBOL/C module name C string.
        pub(super) name: *const c_char,
        /// Argument count forwarded to [`super::cob_call_checked_inner`].
        pub(super) argc: i32,
        /// Argument pointer vector forwarded to [`super::cob_call_checked_inner`].
        pub(super) argv: *const *mut c_void,
        /// Caller fiber's UCRT `SIGILL` (`4`) disposition propagated onto the worker fiber's FLS `__acrt_ptd`.
        pub(super) caller_sigill: usize,
        /// Caller fiber's UCRT `SIGFPE` (`8`) disposition propagated onto the worker fiber's FLS `__acrt_ptd`.
        pub(super) caller_sigfpe: usize,
        /// Caller fiber's UCRT `SIGSEGV` (`11`) disposition propagated onto the worker fiber's FLS `__acrt_ptd`.
        pub(super) caller_sigsegv: usize,
        /// Normal completion return code from [`super::cob_call_checked_inner`].
        pub(super) call_rc: i32,
        /// Non-local exit code (`1` = `STOP RUN`, `2` = fatal error, `4` = signal), or `0` on normal return.
        pub(super) jmp_code: c_int,
    }

    /// Worker fiber entrypoint propagating UCRT fiber-local signal handlers, executing
    /// [`super::cob_call_checked_inner`], and switching back to `caller_fiber`.
    ///
    /// # Arguments
    ///
    /// * `param` - Pointer to the caller's [`WinExceptionFiberCtx`].
    ///
    /// # Safety
    ///
    /// `param` must point to a live [`WinExceptionFiberCtx`] on `caller_fiber` with a valid `caller_fiber` Win32 fiber handle and [`super::cob_call_checked_inner`] arguments.
    #[expect(
        unsafe_code,
        reason = "Audited `LPFIBER_START_ROUTINE` callback propagating UCRT FLS signal dispositions, invoking `cob_call_checked_inner`, and returning via `SwitchToFiber`."
    )]
    pub(super) unsafe extern "system" fn fiber_entry(param: *mut c_void) {
        let ctx_ptr = param.cast::<WinExceptionFiberCtx>();
        // SAFETY: `ctx_ptr` points to the live stack-allocated `WinExceptionFiberCtx` on `caller_fiber`; raw field reads avoid `&mut` aliasing across non-local jumps.
        unsafe {
            crate::cob_gcobol_posix_abi::with_suppressed_ucrt_invalid_param(|| {
                let _ignored = super::signal(WIN32_UCRT_SIGILL, (*ctx_ptr).caller_sigill);
                let _ignored = super::signal(WIN32_UCRT_SIGFPE, (*ctx_ptr).caller_sigfpe);
                let _ignored = super::signal(super::POSIX_SIGSEGV, (*ctx_ptr).caller_sigsegv);
            });
            let rc =
                super::cob_call_checked_inner((*ctx_ptr).name, (*ctx_ptr).argc, (*ctx_ptr).argv);
            (*ctx_ptr).call_rc = rc;
            SwitchToFiber((*ctx_ptr).caller_fiber);
        }
    }

    /// Registered exception-recovery bridge storing `code` and switching directly back to `caller_fiber`
    /// without triggering `RtlUnwindEx` across nounwind Rust `extern "C"` frames.
    ///
    /// # Arguments
    ///
    /// * `env_ptr` - Pointer to the active [`WinExceptionFiberCtx`].
    /// * `code` - Non-zero jump status (`1` = `STOP RUN`, `2` = fatal exception, `4` = signal).
    ///
    /// # Safety
    ///
    /// `env_ptr` must point to the active [`WinExceptionFiberCtx`], and all runtime mutexes held on the worker fiber must be unlocked prior to switching back to `caller_fiber`.
    #[expect(
        unsafe_code,
        reason = "Audited non-unwinding fiber switch back to `caller_fiber` after all runtime mutexes are unlocked."
    )]
    pub(super) unsafe extern "C" fn fiber_jump_bridge(env_ptr: *mut c_void, code: c_int) {
        let ctx_ptr = env_ptr.cast::<WinExceptionFiberCtx>();
        // SAFETY: All runtime mutexes are unlocked prior to `bridge(...)`; stores `code` via raw pointer and switches directly back to `caller_fiber`.
        unsafe {
            (*ctx_ptr).jmp_code = code;
            SwitchToFiber((*ctx_ptr).caller_fiber);
        }
    }
}

/// Executes `cob_call_with_exception_check` on Windows using a same-thread Win32 fiber so
/// `STOP RUN`, fatal COBOL runtime errors, and `SIGSEGV` signal handlers return to the C host
/// without `RtlUnwindEx` unwinding across nounwind Rust `extern "C"` frames.
///
/// Propagates UCRT fiber-local (`__acrt_ptd` FLS) `SIGILL`, `SIGFPE`, and `SIGSEGV` signal
/// dispositions onto the worker fiber so `raise(SIGSEGV)` invokes C-host and `COB_SIGNAL_REGIME`
/// handlers rather than falling back to UCRT default `_exit(3)`.
///
/// # Arguments
///
/// * `name` - NUL-terminated target COBOL/C module name.
/// * `arg_count` - Number of arguments in `arg_ptrs`.
/// * `arg_ptrs` - Pointer to `arg_count` argument pointers.
///
/// # Safety
///
/// Must uphold the pointer validity contract of [`cob_call`].
#[cfg(windows)]
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported Windows `cob_call_with_exception_check_win32` C-ABI entrypoint."
)]
pub unsafe extern "C" fn cob_call_with_exception_check_win32(
    name: *const c_char,
    arg_count: i32,
    arg_ptrs: *const *mut c_void,
) -> i32 {
    let (caller_sigill, caller_sigfpe, caller_sigsegv) =
        win32_fiber_exception::snapshot_caller_ucrt_fiber_signals();
    let prev_worker_addr = win32_fiber_exception::active_worker_fiber_addr();
    let (caller_fiber, converted_thread) = if prev_worker_addr == 0 {
        // SAFETY: Current thread is not inside an active worker fiber; converts OS thread to fiber.
        (
            unsafe { win32_fiber_exception::ConvertThreadToFiber(core::ptr::null_mut()) },
            true,
        )
    } else {
        (prev_worker_addr as *mut c_void, false)
    };
    let prev_jmp_env = ACTIVE_JMP_ENV.load(Ordering::SeqCst);
    let prev_jmp_fn = ACTIVE_JMP_FN.load(Ordering::SeqCst);
    let mut ctx = win32_fiber_exception::WinExceptionFiberCtx {
        caller_fiber,
        name,
        argc: arg_count,
        argv: arg_ptrs,
        caller_sigill,
        caller_sigfpe,
        caller_sigsegv,
        call_rc: 0,
        jmp_code: 0,
    };
    // SAFETY: `ctx` lives on `caller_fiber`'s stack until `SwitchToFiber` returns and `worker` is deleted.
    unsafe {
        let ctx_ptr = (&raw mut ctx).cast::<c_void>();
        let worker =
            win32_fiber_exception::CreateFiber(0, win32_fiber_exception::fiber_entry, ctx_ptr);
        cob_enter_exception_check(ctx_ptr, Some(win32_fiber_exception::fiber_jump_bridge));
        win32_fiber_exception::set_active_worker_fiber_addr(worker as usize);
        win32_fiber_exception::SwitchToFiber(worker);
        win32_fiber_exception::set_active_worker_fiber_addr(prev_worker_addr);
        win32_fiber_exception::DeleteFiber(worker);
        if converted_thread {
            let _ignored = win32_fiber_exception::ConvertFiberToThread();
        }
    }
    let out_rc = if ctx.jmp_code != 0 {
        cob_leave_exception_check(ctx.jmp_code)
    } else {
        cob_finish_exception_check(ctx.call_rc)
    };
    ACTIVE_JMP_ENV.store(prev_jmp_env, Ordering::SeqCst);
    ACTIVE_JMP_FN.store(prev_jmp_fn, Ordering::SeqCst);
    out_rc
}

/// Runs all registered `CBL_EXIT_PROC` procedures in LIFO order once per run unit.
pub fn run_registered_exit_procs_once() {
    loop {
        let next_addr = with_c_abi_state(|st| {
            if st.is_exit_procs_running() {
                return None;
            }
            let (addr, prio) = st.exit_procs.pop()?;
            st.active_exit_proc = Some((addr, prio));
            st.set_exit_procs_running(true);
            Some(addr)
        });
        let Some(addr) = next_addr else {
            break;
        };
        invoke_zero_arg_code_ptr(addr);
        with_c_abi_state(|st| {
            st.active_exit_proc = None;
            st.set_exit_procs_running(false);
        });
    }
}

/// Invokes a registered `PROGRAM-POINTER` code address with zero arguments.
///
/// # Arguments
///
/// * `code_addr` - Non-zero procedure pointer address.
fn invoke_zero_arg_code_ptr(code_addr: usize) {
    if code_addr == 0 {
        return;
    }
    if let Some((entry, label)) = lookup_registered_code_ptr(code_addr) {
        with_c_abi_state(|st| {
            st.module_stack.push(ActiveModuleFrame {
                module_name: label,
                ..ActiveModuleFrame::default()
            });
        });
        coblang_rt_enter_call();
        #[expect(
            unsafe_code,
            reason = "Invokes zero-arg registered exit procedure `ResolvedEntrySymbol`."
        )]
        // SAFETY: Registered zero-arg exit procedure entrypoint.
        let _ignored = unsafe { entry.call_cobol_or_c(&[]) };
        coblang_rt_leave_call();
        with_c_abi_state(|st| {
            let _ignored = st.module_stack.pop();
        });
        return;
    }
    #[expect(
        unsafe_code,
        reason = "Invokes raw zero-arg `PROGRAM-POINTER` exit procedure."
    )]
    // SAFETY: `code_addr` was installed via `CBL_EXIT_PROC`.
    unsafe {
        if let Some(entry) = coblang_dynload::ResolvedEntrySymbol::from_raw_code_ptr(
            core::ptr::with_exposed_provenance(code_addr),
        ) {
            let _ignored = entry.call();
        }
    }
}

/// Dispatches registered `CBL_ERROR_PROC` handlers in LIFO order for `short_msg`, returning `true`
/// when a handler consumed the error (`RETURN-CODE == 0`, suppressing standard `libcob:` stderr output).
///
/// # Arguments
///
/// * `short_msg` - Diagnostic text passed as the NUL-terminated parameter to each error procedure.
#[must_use]
pub fn run_registered_error_procs(short_msg: &str) -> bool {
    let mut msg_buf = [0_u8; 1025];
    let bytes = short_msg.as_bytes();
    let n = bytes.len().min(1023);
    for (d, &s) in msg_buf.iter_mut().take(n).zip(bytes.iter()) {
        *d = s;
    }
    let msg_ptr = msg_buf.as_mut_ptr() as usize;

    loop {
        let next_addr = with_c_abi_state(|st| st.error_procs.pop());
        let Some(code_addr) = next_addr else {
            return false;
        };
        if code_addr == 0 {
            continue;
        }
        with_global_runtime(|rt| rt.set_return_code(0));
        if let Some((entry, label)) = lookup_registered_code_ptr(code_addr) {
            with_c_abi_state(|st| {
                st.module_stack.push(ActiveModuleFrame {
                    module_name: label,
                    param_ptrs: vec![msg_ptr],
                    param_sizes: vec![1023],
                    ..ActiveModuleFrame::default()
                });
            });
            coblang_rt_enter_call();
            #[expect(
                unsafe_code,
                reason = "Invokes 1-arg registered `CBL_ERROR_PROC` handler with 1023-byte message buffer."
            )]
            // SAFETY: `msg_ptr` points to stack-valid 1025-byte `msg_buf`.
            let res = unsafe { entry.call_cobol_or_c(&[msg_ptr]) };
            coblang_rt_leave_call();
            with_c_abi_state(|st| {
                let _ignored = st.module_stack.pop();
            });
            let rc = res.map_or(1, |v| {
                let [b0, b1, b2, b3, ..] = v.to_le_bytes();
                i32::from_le_bytes([b0, b1, b2, b3])
            });
            let effective_rc = if rc != 0 {
                rc
            } else {
                with_global_runtime(|rt| rt.return_code())
            };
            if effective_rc == 0 {
                return true;
            }
        }
    }
}

/// Tears down the COBOL run unit and terminates the process (`cob_stop_run`).
///
/// When `CAbiRuntimeState::stop_run_exit_enabled` is `false` (unit tests), performs full teardown
/// without calling `std::process::exit`.
///
/// # Arguments
///
/// * `status` - Process exit status (`RETURN-CODE`).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_stop_run` C-ABI symbol."
)]
pub extern "C" fn cob_stop_run(status: i32) {
    with_global_runtime(|rt| rt.set_return_code(status));
    try_intercept_stop_run_or_fatal(Some(status));
    if has_pending_wasm_exception_jump() {
        return;
    }
    let code = coblang_rt_prepare_stop_run(status);
    crate::field_abi::reset_display_upon_streams();
    let should_exit = with_c_abi_state(|st| {
        let flag = st.stop_run_exit_enabled;
        st.reset();
        st.last_exit_code = code;
        flag
    });
    if should_exit {
        crate::exit_process_flushing_coverage(code);
    }
}

/// Pushes a module frame and populates `*cob_glob_ptr` (`cob_module_enter`).
///
/// # Arguments
///
/// * `module` - Pointer to caller's `*mut CobModule` slot, or null.
/// * `cob_glob_ptr` - Out-pointer receiving non-null runtime global handle, or null.
/// * `num_params` - Number of procedure parameters passed to this entry.
///
/// # Safety
///
/// Non-null `module` and `cob_glob_ptr` pointers must point to valid writable pointer slots;
/// if `*module` is non-null, it must reference a valid [`CobModule`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_module_enter` C-ABI symbol with null guards."
)]
pub unsafe extern "C" fn cob_module_enter(
    module: *mut *mut CobModule,
    cob_glob_ptr: *mut *mut c_void,
    num_params: i32,
) {
    if !cob_glob_ptr.is_null() {
        // SAFETY: Validated non-null `cob_glob_ptr`.
        unsafe {
            *cob_glob_ptr = (&raw const GLOBAL_RUNTIME_TOKEN)
                .cast_mut()
                .cast::<c_void>();
        }
    }

    let mut mod_ptr_usize = 0_usize;
    let mut mod_name = String::new();
    let mut mod_src = String::new();
    let mut param_ptrs = Vec::new();
    let mut param_sizes = Vec::new();
    let mut param_attrs = Vec::new();

    if !module.is_null() {
        // SAFETY: Validated non-null `module`.
        let inner = unsafe { *module };
        if !inner.is_null() {
            mod_ptr_usize = inner as usize;
            // SAFETY: Caller guarantees non-null `*module` points to a valid `CobModule`.
            let mod_ref = unsafe { &*inner };
            // SAFETY: Nullable `CobModule` string pointers handled by `c_str_or_empty`.
            mod_name = unsafe { c_str_or_empty(mod_ref.module_name) };
            // SAFETY: Nullable `CobModule` string pointers handled by `c_str_or_empty`.
            mod_src = unsafe { c_str_or_empty(mod_ref.module_source) };
            if let Ok(n) = usize::try_from(num_params)
                && n > 0
                && !mod_ref.cob_procedure_params.is_null()
            {
                // SAFETY: Caller guarantees `cob_procedure_params` holds `n` `*mut CobField` slots.
                let fields =
                    unsafe { core::slice::from_raw_parts(mod_ref.cob_procedure_params, n) };
                for &fp in fields {
                    if fp.is_null() {
                        param_ptrs.push(0);
                        param_sizes.push(0);
                        param_attrs.push(ScalarParamAttr::default());
                    } else {
                        // SAFETY: Non-null `fp` references a `CobField`.
                        let fld = unsafe { &*fp };
                        param_ptrs.push(fld.data as usize);
                        param_sizes.push(fld.size);
                        let attr = if fld.attr.is_null() {
                            ScalarParamAttr::default()
                        } else {
                            // SAFETY: Non-null `fld.attr` references a `CobFieldAttr`.
                            ScalarParamAttr::from_cob_attr(unsafe { *fld.attr })
                        };
                        param_attrs.push(attr);
                    }
                }
            }
        }
    }

    let prev_cp = cob_call_params.swap(num_params.max(0), Ordering::SeqCst);
    with_c_abi_state(|st| {
        st.module_stack.push(ActiveModuleFrame {
            module_ptr: mod_ptr_usize,
            module_name: mod_name,
            source_file: mod_src,
            section: String::new(),
            paragraph: String::new(),
            statement: String::new(),
            line: 0,
            param_ptrs,
            param_sizes,
            param_attrs,
            param_constants: Vec::new(),
            owned_by_val_bufs: Vec::new(),
            cobol_scalar_by_val: Vec::new(),
            any_numeric_writebacks: Vec::new(),
            prev_call_params: prev_cp,
            pushed_root_caller: false,
        });
    });
    coblang_rt_enter_call();
}

/// Leaves the active COBOL module frame (`cob_module_leave`).
///
/// # Arguments
///
/// * `module` - Leaving [`CobModule`] pointer (unused/nullable for compatibility).
///
/// # Safety
///
/// Safe for both null and non-null `module` pointers.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_module_leave` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_module_leave(module: *mut CobModule) {
    _ = module;
    with_c_abi_state(|st| {
        if let Some(popped) = st.module_stack.pop() {
            cob_call_params.store(popped.prev_call_params, Ordering::SeqCst);
        }
    });
    coblang_rt_leave_call();
}

/// Records the current COBOL source location on the active module frame (`cob_set_location`).
///
/// # Arguments
///
/// * `sfile` - Nullable C string source file path.
/// * `sline` - 1-based source line number.
/// * `csect` - Nullable C string section name.
/// * `cpara` - Nullable C string paragraph name.
/// * `cstmt` - Nullable C string COBOL verb name.
///
/// # Safety
///
/// Each non-null C string argument must be NUL-terminated.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_set_location` C-ABI symbol with null guards."
)]
pub unsafe extern "C" fn cob_set_location(
    sfile: *const c_char,
    sline: u32,
    csect: *const c_char,
    cpara: *const c_char,
    cstmt: *const c_char,
) {
    // SAFETY: Nullable C string pointers handled by `c_str_or_empty`.
    let file = unsafe { c_str_or_empty(sfile) };
    // SAFETY: Nullable C string pointers handled by `c_str_or_empty`.
    let sect = unsafe { c_str_or_empty(csect) };
    // SAFETY: Nullable C string pointers handled by `c_str_or_empty`.
    let para = unsafe { c_str_or_empty(cpara) };
    // SAFETY: Nullable C string pointers handled by `c_str_or_empty`.
    let stmt = unsafe { c_str_or_empty(cstmt) };

    if !file.is_empty() && sline > 0 {
        record_signal_stmt_location(&format!("{file}:{sline}"));
    }

    with_c_abi_state(|st| {
        if let Some(top) = st.module_stack.last_mut() {
            top.source_file = file;
            top.line = sline;
            top.section = sect;
            top.paragraph = para;
            top.statement = stmt;
        }
    });
}

/// Resolves a COBOL or C module by name (`cob_resolve`), returning its callable code pointer or null.
///
/// # Arguments
///
/// * `name` - Nullable NUL-terminated module name.
///
/// # Safety
///
/// When non-null, `name` must point to a valid NUL-terminated C string.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_resolve` C-ABI symbol with null guard."
)]
pub unsafe extern "C" fn cob_resolve(name: *const c_char) -> *mut c_void {
    if name.is_null() {
        with_c_abi_state(|st| st.last_unresolved_call = String::from("<null>"));
        return core::ptr::null_mut();
    }
    ensure_env_preloads_loaded();
    crate::cob_builtins_abi::ensure_all_runtime_builtins_registered();
    // SAFETY: Validated non-null `name`.
    let mod_name = unsafe { c_str_or_empty(name) };
    let trimmed = mod_name.trim();
    let env_lib = crate::rt_pal::rt_env_var("COB_LIBRARY_PATH");
    resolve_dynamic_module_for_caller(trimmed, None, env_lib.as_deref()).map_or_else(
        |_| {
            with_c_abi_state(|st| trimmed.clone_into(&mut st.last_unresolved_call));
            core::ptr::null_mut()
        },
        |entry| entry.c_callable_fn_ptr().cast_mut().cast::<c_void>(),
    )
}

/// Writes the diagnostic for the last failed [`cob_resolve`] / [`cob_call`] to `err_stream` and returns `-1`.
///
/// # Arguments
///
/// * `err_stream` - Error output writer.
pub fn cob_call_error_to_writer<W: Write>(err_stream: &mut W) -> i32 {
    cob_call_error_to_dyn_writer(err_stream)
}

/// Non-generic implementation of [`cob_call_error_to_writer`].
///
/// # Arguments
///
/// * `err_stream` - Dynamic error output writer.
fn cob_call_error_to_dyn_writer(err_stream: &mut dyn Write) -> i32 {
    let missing = with_c_abi_state(|st| st.last_unresolved_call.clone());
    let label = if missing.is_empty() {
        "<unknown>"
    } else {
        missing.as_str()
    };
    let _ignored = writeln!(err_stream, "libcob: error: module '{label}' not found");
    let _ignored = err_stream.flush();
    with_global_runtime(|rt| {
        rt.exceptions_mut()
            .raise_code(ExceptionCode::EcProgramNotFound);
    });
    -1
}

/// Emits a clean-room unresolved-call error message to `stderr` and returns `-1` (`cob_call_error`).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_call_error` C-ABI symbol."
)]
pub extern "C" fn cob_call_error() -> i32 {
    let mut stderr = HostStderrWriter;
    cob_call_error_to_writer(&mut stderr)
}

/// Returns `true` when `COB_PHYSICAL_CANCEL` requests physical `dlclose` unloading on `CANCEL`.
#[must_use]
fn is_physical_cancel_enabled() -> bool {
    let raw = with_global_runtime(|rt| rt.lookup_env("COB_PHYSICAL_CANCEL"))
        .or_else(|| crate::rt_pal::rt_env_var("COB_PHYSICAL_CANCEL"));
    raw.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_uppercase().as_str(),
            "1" | "Y" | "YES" | "TRUE" | "ON"
        )
    })
}

/// Extracts a trimmed NUL-terminated C module name from `f` (`cob_call_field` / `cob_cancel_field`).
///
/// # Arguments
///
/// * `f` - Nullable [`CobField`] pointer holding the target module name.
///
/// # Safety
///
/// Non-null `f` with non-null `f.data` and `f.size > 0` must point to `f.size` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited null-guarded `CobField` module-name extraction for `cob_call_field` / `cob_cancel_field`."
)]
unsafe fn extract_field_module_cstr(f: *const CobField) -> Option<CString> {
    if f.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees non-null `f` points to a readable `CobField`.
    let fld = unsafe { &*f };
    if fld.data.is_null() || fld.size == 0 {
        return None;
    }
    // SAFETY: Caller guarantees `fld.data` has `fld.size` readable bytes.
    let bytes = unsafe { core::slice::from_raw_parts(fld.data, fld.size) };
    let trimmed = String::from_utf8_lossy(bytes).trim().to_owned();
    if trimmed.is_empty() {
        return None;
    }
    CString::new(trimmed).ok()
}

/// Resolves and invokes the module named by [`CobField`] `f` (`cob_call_field`).
///
/// # Arguments
///
/// * `f` - [`CobField`] containing the target subprogram name.
/// * `call_handle` - Optional cache handle pointer (accepted and ignored for clean-room ABI compatibility).
/// * `arg_count` - Number of argument pointers in `arg_ptrs`.
/// * `arg_ptrs` - Array of `arg_count` argument pointers.
///
/// # Safety
///
/// Must uphold the pointer validity contracts of `f` and [`cob_call`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_call_field` C-ABI symbol with null guards."
)]
pub unsafe extern "C" fn cob_call_field(
    f: *const CobField,
    call_handle: *const c_void,
    arg_count: i32,
    arg_ptrs: *const *mut c_void,
) -> i32 {
    _ = call_handle;
    // SAFETY: Validated inside `extract_field_module_cstr`.
    let Some(cname) = (unsafe { extract_field_module_cstr(f) }) else {
        return -1;
    };
    // SAFETY: `cname` is NUL-terminated; `arg_count`/`arg_ptrs` forwarded from caller.
    unsafe { cob_call(cname.as_ptr(), arg_count, arg_ptrs) }
}

/// Cancels the dynamically loaded or registered module named by [`CobField`] `f` (`cob_cancel_field`).
///
/// # Arguments
///
/// * `f` - [`CobField`] containing the target module name.
///
/// # Safety
///
/// Non-null `f` must reference a valid readable [`CobField`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_cancel_field` C-ABI symbol with null guards."
)]
pub unsafe extern "C" fn cob_cancel_field(f: *const CobField) {
    // SAFETY: Validated inside `extract_field_module_cstr`.
    if let Some(cname) = unsafe { extract_field_module_cstr(f) } {
        // SAFETY: `cname` is a valid NUL-terminated C string.
        unsafe {
            cob_cancel(cname.as_ptr());
        }
    }
}

/// Reads external runtime switch `index` (`0..=36`), returning `1` when `ON` and `0` when `OFF` (`cob_get_switch`).
///
/// # Arguments
///
/// * `index` - Zero-based switch index (`0..=36`).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_switch` C-ABI symbol."
)]
pub extern "C" fn cob_get_switch(index: i32) -> i32 {
    u32::try_from(index).map_or(0, |u| crate::field_abi::coblang_rt_get_switch(u))
}

/// Updates external runtime switch `index` (`0..=36`) to `status` (`0` = `OFF`, non-zero = `ON`) (`cob_set_switch`).
///
/// # Arguments
///
/// * `index` - Zero-based switch index (`0..=36`).
/// * `status` - Desired switch state (`0` or non-zero).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_set_switch` C-ABI symbol."
)]
pub extern "C" fn cob_set_switch(index: i32, status: i32) {
    if let Ok(idx_u32) = u32::try_from(index) {
        let _ignored = crate::field_abi::coblang_rt_set_switch(idx_u32, status);
    }
}

/// Cancels a dynamically loaded or registered module (`cob_cancel`).
///
/// # Arguments
///
/// * `name` - Nullable NUL-terminated module name.
///
/// # Safety
///
/// When non-null, `name` must point to a valid NUL-terminated C string.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_cancel` C-ABI symbol with null guard."
)]
pub unsafe extern "C" fn cob_cancel(name: *const c_char) {
    if name.is_null() {
        return;
    }
    // SAFETY: Validated non-null `name`.
    let mod_name = unsafe { c_str_or_empty(name) };
    with_c_abi_state(|st| st.unresolved_cache.clear());
    let phys = is_physical_cancel_enabled();
    let _ignored = coblang_dynload::with_module_registry(|reg| {
        reg.cancel_module_with_policy(mod_name.trim(), phys)
    });
}

/// Resolves and invokes subprogram `name` with `arg_count` pointer arguments (`cob_call`),
/// updating `RETURN-CODE` to the subprogram's return value.
///
/// # Arguments
///
/// * `name` - Nullable NUL-terminated target subprogram name.
/// * `arg_count` - Number of pointers in `arg_ptrs` (`<= 0` treated as zero).
/// * `arg_ptrs` - Array of `arg_count` raw argument pointers, or null when `arg_count <= 0`.
///
/// # Safety
///
/// Non-null `name` must be NUL-terminated; when `arg_count > 0`, non-null `arg_ptrs` must point
/// to `arg_count` pointer words matching the target subprogram's ABI.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_call` C-ABI symbol with null guards."
)]
pub unsafe extern "C" fn cob_call(
    name: *const c_char,
    arg_count: i32,
    arg_ptrs: *const *mut c_void,
) -> i32 {
    if name.is_null() {
        return -1;
    }
    ensure_env_preloads_loaded();
    crate::cob_builtins_abi::ensure_all_runtime_builtins_registered();
    // SAFETY: Validated non-null `name`.
    let mod_name = unsafe { c_str_or_empty(name) };
    let trimmed = mod_name.trim();
    let mut args_usize = Vec::new();
    let mut arg_sizes = Vec::new();
    if let Ok(n) = usize::try_from(arg_count)
        && n > 0
        && !arg_ptrs.is_null()
    {
        // SAFETY: Caller guarantees `arg_ptrs` holds `n` pointer slots.
        let slice = unsafe { core::slice::from_raw_parts(arg_ptrs, n) };
        args_usize.extend(slice.iter().map(|&p| p as usize));
        arg_sizes.resize(n, 0);
    }

    if let Some(builtin_rc) =
        crate::cob_builtins_abi::try_dispatch_builtin_c_abi(trimmed, &args_usize)
    {
        with_global_runtime(|rt| rt.set_return_code(builtin_rc));
        return builtin_rc;
    }

    let env_lib = crate::rt_pal::rt_env_var("COB_LIBRARY_PATH");
    let Ok(entry) = resolve_dynamic_module_for_caller(trimmed, None, env_lib.as_deref()) else {
        with_c_abi_state(|st| trimmed.clone_into(&mut st.last_unresolved_call));
        with_global_runtime(|rt| {
            rt.exceptions_mut()
                .raise_code(ExceptionCode::EcProgramNotFound);
        });
        return -1;
    };

    let n_i32 = i32::try_from(args_usize.len()).unwrap_or(0);
    let prev_cp = cob_call_params.swap(n_i32, Ordering::SeqCst);
    let prev_unconsumed = UNCONSUMED_C_CALLEE_CP.swap(
        if entry.target_kind() == ResolvedTargetKind::CompanionC {
            n_i32
        } else {
            -1
        },
        Ordering::SeqCst,
    );
    with_c_abi_state(|st| {
        st.last_cobol_return = None;
        st.last_raw_ret64 = 0;
        st.module_stack.push(ActiveModuleFrame {
            module_name: trimmed.to_owned(),
            param_ptrs: args_usize.clone(),
            param_sizes: arg_sizes,
            prev_call_params: prev_cp,
            ..ActiveModuleFrame::default()
        });
    });
    coblang_rt_enter_call();
    // SAFETY: Caller guarantees `args_usize` satisfies target subprogram's ABI.
    let call_res = unsafe { entry.call_cobol_or_c(&args_usize) };
    UNCONSUMED_C_CALLEE_CP.store(prev_unconsumed, Ordering::SeqCst);
    coblang_rt_leave_call();
    with_c_abi_state(|st| {
        if let Some(popped) = st.module_stack.pop() {
            cob_call_params.store(popped.prev_call_params, Ordering::SeqCst);
        }
    });

    let Ok(ret64) = call_res else {
        return -1;
    };
    with_c_abi_state(|st| {
        st.last_raw_ret64 = ret64.cast_unsigned();
    });
    let [b0, b1, b2, b3, ..] = ret64.to_le_bytes();
    let rc = i32::from_le_bytes([b0, b1, b2, b3]);
    with_global_runtime(|rt| rt.set_return_code(rc));
    rc
}

/// C-host `cob_call` entrypoint (`libcob.h`) terminating with exit code `1` on unresolved module
/// when outside `cob_call_with_exception_check`.
///
/// # Arguments
///
/// * `name` - Target subprogram name.
/// * `arg_count` - Number of arguments in `arg_ptrs`.
/// * `arg_ptrs` - Array of argument pointers.
///
/// # Safety
///
/// Must uphold the pointer validity contract of [`cob_call`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_call_c_host` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_call_c_host(
    name: *const c_char,
    arg_count: i32,
    arg_ptrs: *const *mut c_void,
) -> i32 {
    if name.is_null() {
        return -1;
    }
    ensure_env_preloads_loaded();
    crate::cob_builtins_abi::ensure_all_runtime_builtins_registered();
    // SAFETY: Validated non-null `name`.
    let mod_name = unsafe { c_str_or_empty(name) };
    let trimmed = mod_name.trim().to_owned();
    let env_lib = crate::rt_pal::rt_env_var("COB_LIBRARY_PATH");
    if crate::cob_builtins_abi::try_dispatch_builtin_c_abi(&trimmed, &[]).is_none()
        && let Err(err) = resolve_dynamic_module_for_caller(&trimmed, None, env_lib.as_deref())
    {
        let short_msg = if is_unresolved_entry_point_for_target(&err) {
            format!("entry point '{trimmed}' not found")
        } else {
            format!("module '{trimmed}' not found")
        };
        let suppressed = run_registered_error_procs(&short_msg);
        if !suppressed {
            let _ignored = writeln!(HostStderrWriter, "libcob: error: {short_msg}");
            let _ignored = HostStderrWriter.flush();
        }
        run_registered_exit_procs_once();
        crate::field_abi::reset_display_upon_streams();
        let should_exit = with_c_abi_state(|st| {
            st.last_unresolved_call = trimmed;
            st.last_exit_code = 1;
            st.last_error_cstr = CString::new(short_msg).unwrap_or_default();
            st.stop_run_exit_enabled
        });
        if should_exit {
            crate::exit_process_flushing_coverage(1);
        }
        return -1;
    }
    // SAFETY: Forwarded to `cob_call`.
    unsafe { cob_call(name, arg_count, arg_ptrs) }
}

/// Invokes a resolved function pointer `func` with explicit `arg_count` (`cob_call_entry` backend).
///
/// # Arguments
///
/// * `func` - Target code pointer (`cob_resolve`, C symbol, or `SET prog-ptr TO ENTRY`).
/// * `arg_count` - Number of arguments in `arg_words`.
/// * `arg_words` - Array of `arg_count` `usize` pointer/scalar argument words.
///
/// # Safety
///
/// Non-null `func` must point to a valid C-ABI or COBOL entrypoint; `arg_words` must hold `arg_count` words.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_call_entry_vec` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_call_entry_vec(
    func: *const c_void,
    arg_count: i32,
    arg_words: *const usize,
) -> i32 {
    if func.is_null() {
        return -1;
    }
    let mut words = Vec::new();
    if let Ok(n) = usize::try_from(arg_count)
        && n > 0
        && !arg_words.is_null()
    {
        // SAFETY: Caller guarantees `arg_words` holds `n` `usize` elements.
        words.extend_from_slice(unsafe { core::slice::from_raw_parts(arg_words, n) });
    }
    let code_addr = func.expose_provenance();
    let prev_cp = cob_call_params.swap(arg_count.max(0), Ordering::SeqCst);
    UNCONSUMED_C_CALLEE_CP.store(-1, Ordering::SeqCst);

    if let Some((entry, label)) = lookup_registered_code_ptr(code_addr)
        && (cfg!(target_family = "wasm") || entry.c_alias_addr() != Some(code_addr))
    {
        let sizes = vec![0; words.len()];
        with_c_abi_state(|st| {
            st.module_stack.push(ActiveModuleFrame {
                module_name: label,
                param_ptrs: words.clone(),
                param_sizes: sizes,
                prev_call_params: prev_cp,
                ..ActiveModuleFrame::default()
            });
        });
        coblang_rt_enter_call();
        // SAFETY: Validated registered entrypoint.
        let res = unsafe { entry.call_cobol_or_c(&words) };
        coblang_rt_leave_call();
        with_c_abi_state(|st| {
            let _ignored = st.module_stack.pop();
        });
        cob_call_params.store(prev_cp, Ordering::SeqCst);
        return res.map_or(-1, |v| {
            let [b0, b1, b2, b3, ..] = v.to_le_bytes();
            let rc = i32::from_le_bytes([b0, b1, b2, b3]);
            with_global_runtime(|rt| rt.set_return_code(rc));
            rc
        });
    }

    // Pad with trailing `0` words up to 6 so C-ABI COBOL wrappers with optional parameters receive NULLs.
    let mut padded = words;
    while padded.len() < 6 {
        padded.push(0);
    }
    // SAFETY: Non-null `func` is a C-ABI callable entrypoint (`callback` or `callee` wrapper).
    let res = unsafe {
        coblang_dynload::ResolvedEntrySymbol::from_raw_code_ptr(func.cast::<u8>())
            .map(|e| e.call_with_args(&padded))
    };
    cob_call_params.store(prev_cp, Ordering::SeqCst);
    match res {
        Some(Ok(ret64)) => {
            let [b0, b1, b2, b3, ..] = ret64.to_le_bytes();
            let rc = i32::from_le_bytes([b0, b1, b2, b3]);
            with_global_runtime(|rt| rt.set_return_code(rc));
            rc
        }
        _ => -1,
    }
}

/// Invokes a COBOL function/subprogram while preserving the caller's `RETURN-CODE` (`cob_func`).
///
/// # Arguments
///
/// * `name` - Nullable NUL-terminated function/module name.
/// * `arg_count` - Number of pointers in `arg_ptrs`.
/// * `arg_ptrs` - Array of `arg_count` argument pointers.
///
/// # Safety
///
/// Must uphold the pointer validity contract of [`cob_call`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_func` C-ABI symbol preserving `RETURN-CODE`."
)]
pub unsafe extern "C" fn cob_func(
    name: *const c_char,
    arg_count: i32,
    arg_ptrs: *const *mut c_void,
) -> i32 {
    let saved_rc = with_global_runtime(|rt| rt.return_code());
    // SAFETY: Forwarded directly to `cob_call` with identical preconditions.
    let rc = unsafe { cob_call(name, arg_count, arg_ptrs) };
    with_global_runtime(|rt| rt.set_return_code(saved_rc));
    rc
}

/// Allocates `size` zeroed bytes via [`cob_malloc`] and stores the pointer in `*baseptr` (`cob_alloc_base`).
///
/// # Arguments
///
/// * `size` - Requested byte size (`0` promoted to `1`).
/// * `baseptr` - Nullable out-pointer receiving the allocated block address.
///
/// # Safety
///
/// When non-null, `baseptr` must point to a valid writable `*mut c_void` slot.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_alloc_base` C-ABI symbol with null guard."
)]
pub unsafe extern "C" fn cob_alloc_base(size: usize, baseptr: *mut *mut c_void) -> *mut c_void {
    let allocated = cob_malloc(size.max(1));
    if !baseptr.is_null() {
        // SAFETY: Validated non-null `baseptr`.
        unsafe {
            *baseptr = allocated;
        }
    }
    allocated
}

/// Serialized `RuntimeFieldSpec` for a 4-byte native signed `BinaryInt` (`S9(9) COMP-5`).
#[must_use]
fn native_s32_spec_bytes() -> Vec<u8> {
    let attr = CobFieldAttr {
        field_type: COB_TYPE_NUMERIC_BINARY,
        digits: 9,
        scale: 0,
        flags: COB_FLAG_HAVE_SIGN | COB_FLAG_REAL_BINARY,
        pic_ptr: core::ptr::null(),
    };
    let desc = cob_attr_to_move_desc(4, attr);
    let spec = coblang_rt_core::desc_codec::RuntimeFieldSpec {
        desc,
        packed_sign_rule: coblang_decimal::PackedSignPolicy::Gnu,
    };
    coblang_rt_core::desc_codec::encode_field_spec(&spec)
}

/// Handles selector `-2`: latches a callee's `PROCEDURE DIVISION RETURNING` item into `last_cobol_return`.
///
/// # Arguments
///
/// * `payload` - Four-word `[val_ptr, val_len, spec_ptr, spec_len]` stack packet.
///
/// # Safety
///
/// Non-null `payload` must reference 4 `u64` words.
#[expect(unsafe_code, reason = "Reads validated 4-word `RETURNING` packet.")]
unsafe fn latch_cobol_returning_packet(payload: *mut u64) -> *mut u8 {
    use coblang_rt_core::field_ops::RuntimeMoveSourceKind;

    if payload.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: `-2` passes `[val_ptr, val_len, spec_ptr, spec_len]`.
    let &[val_ptr_word, val_len_word, spec_ptr_word, spec_len_word] =
        unsafe { &*payload.cast::<[u64; 4]>() };
    let vp = usize::try_from(val_ptr_word).unwrap_or(0);
    let vl = usize::try_from(val_len_word).unwrap_or(0);
    let sp = usize::try_from(spec_ptr_word).unwrap_or(0);
    let sl = usize::try_from(spec_len_word).unwrap_or(0);
    if vp == 0 {
        return core::ptr::null_mut();
    }
    let val_bytes = if vl == 0 {
        Vec::new()
    } else {
        // SAFETY: Validated non-null `vp` with `vl` readable bytes.
        unsafe { core::slice::from_raw_parts(vp as *const u8, vl) }.to_vec()
    };
    let spec_bytes = if sp == 0 || sl == 0 {
        Vec::new()
    } else {
        // SAFETY: Validated non-null `sp` with `sl` readable bytes.
        unsafe { core::slice::from_raw_parts(sp as *const u8, sl) }.to_vec()
    };
    let mut rc_i32 = 0_i32;
    if !spec_bytes.is_empty() && !val_bytes.is_empty() {
        let s32_spec = native_s32_spec_bytes();
        let mut i32_buf = [0_u8; 4];
        // SAFETY: Both source and 4-byte destination buffers are valid owned slices.
        let mv_rc = unsafe {
            crate::field_abi::coblang_rt_move_desc(
                RuntimeMoveSourceKind::Field.to_abi_code(),
                val_bytes.as_ptr(),
                val_bytes.len(),
                spec_bytes.as_ptr(),
                spec_bytes.len(),
                i32_buf.as_mut_ptr(),
                4,
                s32_spec.as_ptr(),
                s32_spec.len(),
            )
        };
        if mv_rc == 0 {
            rc_i32 = i32::from_ne_bytes(i32_buf);
        }
    }
    with_c_abi_state(|st| {
        st.last_cobol_return = Some((val_bytes, spec_bytes));
    });
    (rc_i32 as isize) as *mut u8
}

/// Applies selector `-3` (`RETURNING` packet writeback) to caller destination storage.
///
/// # Arguments
///
/// * `payload` - 5-word `[dst_ptr, dst_len, dst_spec_ptr, dst_spec_len, callee_rc]` packet.
///
/// # Safety
///
/// Non-null `payload` must reference 5 readable `u64` words describing valid destination storage.
#[expect(
    unsafe_code,
    reason = "Audited `-3` `RETURNING` packet writeback into validated caller storage."
)]
unsafe fn apply_returning_packet_writeback(payload: *mut u64) -> *mut u8 {
    use coblang_rt_core::field_ops::RuntimeMoveSourceKind;

    if payload.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: `-3` passes `[dst_ptr, dst_len, dst_spec_ptr, dst_spec_len, callee_rc]`.
    let &[
        dst_ptr_word,
        dst_len_word,
        dst_spec_ptr_word,
        dst_spec_len_word,
        raw_rc_word,
    ] = unsafe { &*payload.cast::<[u64; 5]>() };
    let dp = usize::try_from(dst_ptr_word).unwrap_or(0);
    let dl = usize::try_from(dst_len_word).unwrap_or(0);
    let dsp = usize::try_from(dst_spec_ptr_word).unwrap_or(0);
    let dsl = usize::try_from(dst_spec_len_word).unwrap_or(0);
    if dp == 0 || dl == 0 {
        return core::ptr::null_mut();
    }
    let (typed_ret, raw64) =
        with_c_abi_state(|st| (st.last_cobol_return.take(), st.last_raw_ret64));
    if let Some((src_bytes, src_spec)) = typed_ret {
        if dsl == 0 || src_spec.is_empty() {
            // SAFETY: `dp` holds `dl` writable bytes (`USAGE POINTER` / raw group).
            unsafe {
                let dst = core::slice::from_raw_parts_mut(dp as *mut u8, dl);
                dst.fill(0);
                for (d, &s) in dst.iter_mut().zip(src_bytes.iter()) {
                    *d = s;
                }
            }
        } else {
            // SAFETY: Validated `src_bytes`, `src_spec`, `dp[..dl]`, and `dsp[..dsl]`.
            let _ignored = unsafe {
                crate::field_abi::coblang_rt_move_desc(
                    RuntimeMoveSourceKind::Field.to_abi_code(),
                    src_bytes.as_ptr(),
                    src_bytes.len(),
                    src_spec.as_ptr(),
                    src_spec.len(),
                    dp as *mut u8,
                    dl,
                    dsp as *const u8,
                    dsl,
                )
            };
        }
    } else if dsl == 0 && matches!(dl, 4 | 8) {
        let ptr_val = if raw64 != 0 { raw64 } else { raw_rc_word };
        if dl == 4 {
            let [b0, b1, b2, b3, ..] = ptr_val.to_le_bytes();
            let ne4 = u32::from_le_bytes([b0, b1, b2, b3]).to_ne_bytes();
            // SAFETY: `dp` points to a 4-byte ILP32 `USAGE POINTER` / `PROGRAM-POINTER` slot.
            unsafe {
                core::ptr::copy_nonoverlapping(ne4.as_ptr(), dp as *mut u8, 4);
            }
        } else {
            let ne8 = ptr_val.to_ne_bytes();
            // SAFETY: `dp` points to an 8-byte `USAGE POINTER` / `PROGRAM-POINTER` slot.
            unsafe {
                core::ptr::copy_nonoverlapping(ne8.as_ptr(), dp as *mut u8, 8);
            }
        }
    } else if dsl > 0 && dsp != 0 {
        let [b0, b1, b2, b3, ..] = raw_rc_word.to_le_bytes();
        let rc_ne = i32::from_le_bytes([b0, b1, b2, b3]).to_ne_bytes();
        let s32_spec = native_s32_spec_bytes();
        // SAFETY: Validated 4-byte `rc_ne` source and `dp[..dl]` destination.
        let _ignored = unsafe {
            crate::field_abi::coblang_rt_move_desc(
                RuntimeMoveSourceKind::Field.to_abi_code(),
                rc_ne.as_ptr(),
                4,
                s32_spec.as_ptr(),
                s32_spec.len(),
                dp as *mut u8,
                dl,
                dsp as *const u8,
                dsl,
            )
        };
    }
    core::ptr::null_mut()
}

/// Dispatches negative-selector internal operations on `coblang_rt_get_call_param`.
///
/// # Arguments
///
/// * `neg_code` - Negative operation selector (`-2`..=`-9`).
/// * `payload` - Operation-specific stack packet or C-string pointer.
///
/// # Safety
///
/// Caller guarantees `payload` matches the selector's stack packet or C-string layout.
#[expect(
    unsafe_code,
    reason = "Audited negative-selector `RETURNING` and location packets."
)]
unsafe fn handle_special_call_param_op(neg_code: i64, payload: *mut u64) -> *mut u8 {
    match neg_code {
        // SAFETY: Forwarded from caller `-2` packet contract.
        -2 => unsafe { latch_cobol_returning_packet(payload) },
        // SAFETY: Forwarded from caller `-3` packet contract.
        -3 => unsafe { apply_returning_packet_writeback(payload) },
        -4 => {
            // SAFETY: `-4` passes a nullable NUL-terminated `"<file>:<line>"` C string.
            unsafe { record_special_stmt_location_op(payload) };
            core::ptr::null_mut()
        }
        -5 => {
            crate::m11_abi::poll_armed_x91_bad_char_fstat();
            with_c_abi_state(CAbiRuntimeState::apply_env_stdio_redirections);
            core::ptr::null_mut()
        }
        -6 => {
            if payload.is_null() {
                return core::ptr::null_mut();
            }
            // SAFETY: `-6` passes a 2-word `[param_idx, out_val_i64]` `u64` buffer in `payload`.
            let [idx_ref, out_ref] = unsafe { &mut *payload.cast::<[u64; 2]>() };
            let idx = usize::try_from(*idx_ref).unwrap_or(usize::MAX);
            let val_i64 = decode_active_param_as_i64(idx);
            *out_ref = val_i64.cast_unsigned();
            core::ptr::null_mut()
        }
        -7 => {
            if payload.is_null() {
                return core::ptr::null_mut();
            }
            // SAFETY: `-7` passes a 2-word `[param_idx, out_len]` `u64` buffer in `payload`.
            let [idx_ref, out_len_ref] = unsafe { &mut *payload.cast::<[u64; 2]>() };
            let idx = usize::try_from(*idx_ref).unwrap_or(usize::MAX);
            let (p_addr, p_len) = resolve_active_any_numeric_param(idx);
            *out_len_ref = p_len as u64;
            p_addr as *mut u8
        }
        -8 => {
            if !payload.is_null() {
                // SAFETY: `-8` passes `[wire_ptr, wire_len, addr_table_ptr, addr_count]` as `u64` words.
                let &[w_ptr_u64, w_len_u64, a_ptr_u64, a_cnt_u64] =
                    unsafe { &*payload.cast::<[u64; 4]>() };
                let w_ptr = usize::try_from(w_ptr_u64).unwrap_or(0);
                let w_len = usize::try_from(w_len_u64).unwrap_or(0);
                let a_ptr = usize::try_from(a_ptr_u64).unwrap_or(0);
                let a_cnt = usize::try_from(a_cnt_u64).unwrap_or(0);
                if w_ptr != 0 && w_len > 0 {
                    // SAFETY: Compiler-emitted static const wire descriptor + 64-bit address array.
                    unsafe {
                        register_module_symbol_wire(
                            w_ptr as *const u8,
                            w_len,
                            a_ptr as *const u64,
                            a_cnt,
                        );
                    }
                }
            }
            core::ptr::null_mut()
        }
        -9 => {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "32-bit `STOP RUN RETURNING` exit code passed in pointer word."
            )]
            let code32 = (payload as usize).cast_signed() as i32;
            with_global_runtime(|rt| rt.set_return_code(code32));
            core::ptr::null_mut()
        }
        -10 => {
            if !payload.is_null() {
                let latched_len = with_c_abi_state(|st| {
                    st.last_cobol_return
                        .take()
                        .map(|(val_bytes, _)| val_bytes.len() as u64)
                });
                if let Some(len_u64) = latched_len {
                    // SAFETY: `-10` passes a 1-word `u64` output slot in `payload`.
                    unsafe { *payload = len_u64 };
                }
            }
            core::ptr::null_mut()
        }
        -11 => {
            if payload.is_null() {
                crate::m13_abi::stage_turn_file_scope(None);
            } else {
                // SAFETY: `-11` passes a NUL-terminated `\t`-separated file-name C string.
                let files_s = unsafe { c_str_or_empty(payload.cast::<c_char>()) };
                crate::m13_abi::stage_turn_file_scope(Some(&files_s));
            }
            core::ptr::null_mut()
        }
        _ => core::ptr::null_mut(),
    }
}

/// Records the `-4` special-call statement location (`"<file>:<line>"`) into signal and C-ABI module state.
///
/// # Arguments
///
/// * `payload` - Nullable pointer to a NUL-terminated `"<file>:<line>"` C string.
///
/// # Safety
///
/// When non-null, `payload` must point to a valid NUL-terminated C string.
#[expect(
    unsafe_code,
    reason = "Audited `-4` C-string statement location decoding."
)]
unsafe fn record_special_stmt_location_op(payload: *mut u64) {
    if payload.is_null() {
        return;
    }
    // SAFETY: Caller guarantees non-null `payload` points to a NUL-terminated C string.
    let loc_s = unsafe { c_str_or_empty(payload.cast::<c_char>()) };
    if loc_s.is_empty() {
        return;
    }
    record_signal_stmt_location(&loc_s);
    if let Some((f_part, l_part)) = loc_s.rsplit_once(':')
        && let Ok(ln) = l_part.trim().parse::<u32>()
        && ln > 0
    {
        with_c_abi_state(|st| {
            if let Some(top) = st.module_stack.last_mut() {
                f_part.trim().clone_into(&mut top.source_file);
                top.line = ln;
            }
        });
    }
}

/// Decodes active 0-based parameter `param_idx` as a truncated signed 64-bit integer (`BY VALUE` formal).
///
/// # Arguments
///
/// * `param_idx` - Zero-based parameter index on top `module_stack` frame.
#[must_use]
fn decode_active_param_as_i64(param_idx: usize) -> i64 {
    with_c_abi_state(|st| {
        let Some(f) = st.module_stack.last() else {
            return 0;
        };
        if let Some(Some(raw_scalar)) = f.cobol_scalar_by_val.get(param_idx).copied() {
            return raw_scalar.cast_signed();
        }
        let p = f.param_ptrs.get(param_idx).copied().unwrap_or(0);
        let s = f.param_sizes.get(param_idx).copied().unwrap_or(0);
        if s == 0 {
            return p.cast_signed() as i64;
        }
        if p == 0 {
            return 0;
        }
        let Some(sa) = f.param_attrs.get(param_idx).copied() else {
            return p.cast_signed() as i64;
        };
        if sa.field_type == crate::cob_types::COB_TYPE_NUMERIC_FLOAT && s >= 4 {
            #[expect(unsafe_code, reason = "Reads validated 4-byte `COMP-1` parameter.")]
            // SAFETY: Validated non-null `p` with `s >= 4` bytes.
            let b4 = unsafe { *(p as *const [u8; 4]) };
            #[expect(
                clippy::cast_possible_truncation,
                reason = "Truncates finite `f32` toward zero into `i64`."
            )]
            return f32::from_ne_bytes(b4).trunc() as i64;
        }
        if sa.field_type == crate::cob_types::COB_TYPE_NUMERIC_DOUBLE && s >= 8 {
            #[expect(unsafe_code, reason = "Reads validated 8-byte `COMP-2` parameter.")]
            // SAFETY: Validated non-null `p` with `s >= 8` bytes.
            let b8 = unsafe { *(p as *const [u8; 8]) };
            #[expect(
                clippy::cast_possible_truncation,
                reason = "Truncates finite `f64` toward zero into `i64`."
            )]
            return f64::from_ne_bytes(b8).trunc() as i64;
        }
        if is_numeric_cob_type(sa.field_type) {
            let ca = CobFieldAttr {
                field_type: sa.field_type,
                digits: sa.digits,
                scale: sa.scale,
                flags: sa.flags,
                pic_ptr: core::ptr::null(),
            };
            #[expect(
                unsafe_code,
                reason = "Reads validated numeric parameter slice `p[..s]`."
            )]
            // SAFETY: Validated non-null `p` with `s > 0` bytes.
            let raw_b = unsafe { core::slice::from_raw_parts(p as *const u8, s) };
            let desc = cob_attr_to_move_desc(s, ca);
            if let Ok(fd) = decode_numeric_field(raw_b, &desc) {
                let mut m = fd.mantissa().to_i128().unwrap_or(0);
                for _ in 0..fd.scale().max(0) {
                    m /= 10;
                }
                for _ in 0..(-fd.scale()).max(0) {
                    m = m.saturating_mul(10);
                }
                return i64::try_from(m.clamp(i128::from(i64::MIN), i128::from(i64::MAX)))
                    .unwrap_or(0);
            }
        }
        0
    })
}

/// Resolves active 0-based `ANY NUMERIC` formal parameter `param_idx` into `(display_ptr, byte_len)`.
///
/// # Arguments
///
/// * `param_idx` - Zero-based parameter index on top `module_stack` frame.
#[must_use]
fn resolve_active_any_numeric_param(param_idx: usize) -> (usize, usize) {
    with_c_abi_state(|st| {
        let Some(f) = st.module_stack.last_mut() else {
            return (0, 0);
        };
        let p = f.param_ptrs.get(param_idx).copied().unwrap_or(0);
        let s = f.param_sizes.get(param_idx).copied().unwrap_or(0);
        if p == 0 {
            return (0, 0);
        }
        if s == 0 {
            #[expect(
                unsafe_code,
                reason = "Measures C caller NUL-terminated string for `ANY NUMERIC`."
            )]
            // SAFETY: C caller supplied NUL-terminated `char *` at `p`.
            let c_len = unsafe { CStr::from_ptr(p as *const c_char).to_bytes().len() };
            return (p, c_len);
        }
        let Some(sa) = f.param_attrs.get(param_idx).copied() else {
            return (p, s);
        };
        if sa.field_type == COB_TYPE_NUMERIC_DISPLAY
            || sa.field_type == COB_TYPE_NUMERIC_EDITED
            || sa.field_type == COB_TYPE_ALPHANUMERIC
            || sa.field_type == COB_TYPE_GROUP
        {
            return (p, s);
        }
        if let Some(wb) = f
            .any_numeric_writebacks
            .iter()
            .find(|wb| wb.param_idx == param_idx)
            && let Some(existing_buf) = f.owned_by_val_bufs.get(wb.buf_idx)
        {
            return (existing_buf.as_ptr() as usize, existing_buf.len());
        }
        #[expect(
            unsafe_code,
            reason = "Reads validated non-display numeric parameter `p[..s]`."
        )]
        // SAFETY: Validated non-null `p` with `s > 0` bytes.
        let raw_b = unsafe { core::slice::from_raw_parts(p as *const u8, s) };
        let rendered = if sa.field_type == crate::cob_types::COB_TYPE_NUMERIC_FLOAT && s >= 4 {
            let mut b4 = [0_u8; 4];
            b4.copy_from_slice(raw_b.get(..4).unwrap_or(&[0; 4]));
            format!("{}", f32::from_ne_bytes(b4)).into_bytes()
        } else if sa.field_type == crate::cob_types::COB_TYPE_NUMERIC_DOUBLE && s >= 8 {
            let mut b8 = [0_u8; 8];
            b8.copy_from_slice(raw_b.get(..8).unwrap_or(&[0; 8]));
            format!("{}", f64::from_ne_bytes(b8)).into_bytes()
        } else {
            let ca = CobFieldAttr {
                field_type: sa.field_type,
                digits: sa.digits,
                scale: sa.scale,
                flags: sa.flags,
                pic_ptr: core::ptr::null(),
            };
            let desc = cob_attr_to_move_desc(s, ca);
            format_field_for_display(raw_b, &desc).unwrap_or_else(|_| raw_b.to_vec())
        };
        let r_len = rendered.len();
        let boxed = rendered.into_boxed_slice();
        let r_ptr = boxed.as_ptr() as usize;
        let buf_idx = f.owned_by_val_bufs.len();
        f.owned_by_val_bufs.push(boxed);
        let _ignored = f
            .param_ptrs
            .get_mut(param_idx)
            .map(|p_slot| *p_slot = r_ptr);
        let _ignored = f
            .param_sizes
            .get_mut(param_idx)
            .map(|s_slot| *s_slot = r_len);
        if f.param_constants.get(param_idx).copied().unwrap_or(0) == 0 {
            f.any_numeric_writebacks.push(AnyNumericWriteback {
                param_idx,
                orig_ptr: p,
                orig_size: s,
                buf_idx,
            });
        }
        (r_ptr, r_len)
    })
}

/// Writes modified `ANY NUMERIC` display buffers back into `BY REFERENCE` non-display caller fields (`0152`).
///
/// # Arguments
///
/// * `frame` - Exiting [`ActiveModuleFrame`].
fn sync_any_numeric_writebacks(frame: &ActiveModuleFrame) {
    for wb in &frame.any_numeric_writebacks {
        let p = wb.orig_ptr;
        let s = wb.orig_size;
        let Some(sa) = frame.param_attrs.get(wb.param_idx).copied() else {
            continue;
        };
        let Some(buf) = frame.owned_by_val_bufs.get(wb.buf_idx) else {
            continue;
        };
        if p == 0 || s == 0 {
            continue;
        }
        let Ok(cstr) = CString::new(buf.as_ref()) else {
            continue;
        };
        let ca = sa.to_cob_attr();
        let fld = CobField {
            size: s,
            data: p as *mut u8,
            attr: &raw const ca,
        };
        #[expect(
            unsafe_code,
            reason = "Writes coerced `ANY NUMERIC` display text back into validated caller numeric storage."
        )]
        // SAFETY: `p[..s]` is caller-supplied writable `BY REFERENCE` storage and `cstr` is NUL-terminated.
        unsafe {
            let _ignored = cob_put_field_str(&raw const fld, cstr.as_ptr());
        }
    }
}

/// Returns the active frame's 0-based `USING` parameter pointer (or null when omitted) and
/// optionally writes its byte length to `*out_size`.
///
/// # Arguments
///
/// * `param_idx` - Zero-based formal parameter index (or negative control selector `-2`..=`-8`).
/// * `out_size` - Optional out-pointer receiving the caller-supplied byte size (or control packet).
///
/// # Safety
///
/// When non-null, `out_size` must point to writable storage for one `u64` (or valid control packet).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_get_call_param` C-ABI symbol with null guard."
)]
pub unsafe extern "C" fn coblang_rt_get_call_param(param_idx: u64, out_size: *mut u64) -> *mut u8 {
    /// Static 1-byte zero buffer backing unpassed root-program `ANY LENGTH` `USING` items (`ANY_LENGTH__7_`).
    static EMPTY_ANY_LEN_BYTE: u8 = 0;

    let signed_idx = param_idx.cast_signed();
    if signed_idx < 0 {
        // SAFETY: Forwarded negative control-selector preconditions.
        return unsafe { handle_special_call_param_op(signed_idx, out_size) };
    }
    let idx_usize = usize::try_from(param_idx).unwrap_or(usize::MAX);
    let want_c_strlen = if out_size.is_null() {
        false
    } else {
        // SAFETY: Validated non-null `out_size`.
        unsafe { *out_size == u64::MAX }
    };
    let (ptr_word, mut sz) = with_c_abi_state(|st| {
        st.module_stack.last_mut().map_or_else(
            || {
                let root_p = usize::from(want_c_strlen) * (&raw const EMPTY_ANY_LEN_BYTE).addr();
                (root_p, 0)
            },
            |f| {
                if let Some(Some(raw_scalar)) = f.cobol_scalar_by_val.get(idx_usize).copied() {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "Pointer slot projection uses target machine word width `usize`."
                    )]
                    return (raw_scalar as usize, 0);
                }
                let p = f.param_ptrs.get(idx_usize).copied().unwrap_or(0);
                let mut s = f.param_sizes.get(idx_usize).copied().unwrap_or(0);
                if want_c_strlen && p == 0 && s == 0 && idx_usize < f.param_ptrs.len() {
                    s = 1;
                    let _ignored = f.param_sizes.get_mut(idx_usize).map(|sz_mut| *sz_mut = 1);
                }
                (p, s)
            },
        )
    });
    if want_c_strlen && sz == 0 && ptr_word != 0 {
        // SAFETY: `want_c_strlen` sentinel marks an `ANY LENGTH` formal called directly from C (`char *`).
        sz = unsafe { CStr::from_ptr(ptr_word as *const c_char).to_bytes().len() };
    }
    if !out_size.is_null() {
        // SAFETY: Validated non-null `out_size`.
        unsafe {
            *out_size = sz as u64;
        }
    }
    ptr_word as *mut u8
}

/// Returns the active subprogram's parameter count (`NUMBER-OF-CALL-PARAMETERS`), or CLI `argc - 1` at root.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_current_narg` C-ABI symbol."
)]
pub extern "C" fn coblang_rt_current_narg() -> i32 {
    with_c_abi_state(|st| {
        st.module_stack.last().map_or_else(
            || {
                if st.is_c_host_active() {
                    cob_call_params.load(Ordering::SeqCst)
                } else {
                    with_global_runtime(|rt| {
                        i32::try_from(rt.args().len().saturating_sub(1)).unwrap_or(0)
                    })
                }
            },
            |top| i32::try_from(top.param_ptrs.len()).unwrap_or(0),
        )
    })
}

/// Evaluates zero-argument byte-returning intrinsic `id` via `m12_abi`.
///
/// # Arguments
///
/// * `id` - Zero-argument [`IntrinsicId`] (`ModuleId`, `ModuleCallerId`, or `ModuleSource`).
#[must_use]
fn eval_m12_zero_arg_trimmed(id: IntrinsicId) -> Option<String> {
    let _ignored = crate::m12_abi::coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
    let mut out_ptr: *const u8 = core::ptr::NonNull::<u8>::dangling().as_ptr();
    let mut out_len: i64 = 0;
    #[expect(
        unsafe_code,
        reason = "Evaluates zero-argument byte intrinsic into `m12_abi` arena slice."
    )]
    // SAFETY: `out_ptr` starts as a valid dangling pointer for `n == 0` and receives an arena slice when `out_len > 0`.
    unsafe {
        let _ignored =
            crate::m12_abi::coblang_rt_m12_eval_bytes(&raw mut out_ptr, &raw mut out_len);
        let n = usize::try_from(out_len).unwrap_or(0);
        let s = String::from_utf8_lossy(core::slice::from_raw_parts(out_ptr, n))
            .trim()
            .to_owned();
        (!s.is_empty()).then_some(s)
    }
}

/// Queries the active `MODULE-ID` name from `m12_abi` (trimmed) if available.
#[must_use]
pub fn current_m12_module_id() -> Option<String> {
    let (_, mod_id) = crate::m12_abi::current_module_source_and_id();
    let trimmed = mod_id.trim();
    if !trimmed.is_empty() {
        return Some(trimmed.to_owned());
    }
    eval_m12_zero_arg_trimmed(IntrinsicId::ModuleId)
}

/// Queries the active `MODULE-CALLER-ID` name from `m12_abi` (trimmed) if available.
#[must_use]
pub fn current_m12_caller_id() -> Option<String> {
    eval_m12_zero_arg_trimmed(IntrinsicId::ModuleCallerId)
}

/// Formats active `"<file>:<line>"` location from `module_stack` or `rt.exceptions()` when available.
#[must_use]
pub fn current_runtime_file_line() -> Option<String> {
    if let Some(stack_loc) = with_c_abi_state(|st| {
        st.module_stack.iter().rev().find_map(|f| {
            if !f.source_file.is_empty() && f.line > 0 {
                Some(format!("{}:{}", f.source_file, f.line))
            } else {
                None
            }
        })
    }) {
        return Some(stack_loc);
    }
    if let Some(armed_loc) = crate::m13_abi::current_armed_source_and_line() {
        return Some(armed_loc);
    }
    let (m12_src, _) = crate::m12_abi::current_module_source_and_id();
    let src_trim = m12_src.trim();
    let last_loc = with_global_runtime(|rt| rt.exceptions().exception_location().to_owned());
    let line_part = last_loc
        .rsplit_once(';')
        .map_or(last_loc.as_str(), |(_, r)| r);
    if !last_loc.is_empty()
        && let Ok(line_no) = line_part.trim().parse::<u32>()
        && line_no > 0
        && !src_trim.is_empty()
    {
        return Some(format!("{src_trim}:{line_no}"));
    }
    read_last_signal_stmt_location()
}

/// Copies 1-based CLI argument `idx1_based` into `buf[..cap]` (`PROCEDURE DIVISION CHAINING`).
///
/// Returns the copied byte count, `-1` when argument `idx1_based` was not supplied, or exits
/// with status `1` if a `CHAINING` program was invoked via `CALL`.
///
/// # Arguments
///
/// * `idx1_based` - One-based command-line argument index (`1 == argv[1]`).
/// * `buf` - Destination `WORKING-STORAGE` buffer.
/// * `cap` - Byte capacity of `buf`.
///
/// # Safety
///
/// When `cap > 0`, non-null `buf` must point to `cap` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_copy_cli_arg` C-ABI symbol with null guard."
)]
pub unsafe extern "C" fn coblang_rt_copy_cli_arg(
    idx1_based: usize,
    buf: *mut u8,
    cap: usize,
) -> i64 {
    let called_as_subprogram = with_global_runtime(|rt| rt.call_depth() > 0)
        || with_c_abi_state(|st| !st.module_stack.is_empty());
    if called_as_subprogram {
        let loc_opt = current_runtime_file_line();
        if let Some(loc) = loc_opt {
            let _ignored = writeln!(
                HostStderrWriter,
                "libcob: {loc}: error: CALL of program with CHAINING clause"
            );
        } else {
            let _ignored = writeln!(
                HostStderrWriter,
                "libcob: error: CALL of program with CHAINING clause"
            );
        }
        let _ignored = HostStderrWriter.flush();
        if should_exit_on_unhandled_call_error() {
            crate::exit_process_flushing_coverage(1);
        }
        return -1;
    }

    let Some(arg_str) = with_global_runtime(|rt| rt.args().get(idx1_based).cloned()) else {
        return -1;
    };
    let n = arg_str.len().min(cap);
    if cap > 0 && !buf.is_null() {
        // SAFETY: Validated non-null `buf` and `cap > 0`; fills trailing bytes with ASCII spaces.
        unsafe {
            core::slice::from_raw_parts_mut(buf, cap).fill(b' ');
            if n > 0 {
                core::ptr::copy_nonoverlapping(arg_str.as_ptr(), buf, n);
            }
        }
    }
    i64::try_from(n).unwrap_or(0)
}

/// Checks whether `target_name`'s canonical owner is active on the COBOL call stack (`EC-PROGRAM-CANCEL-ACTIVE`).
///
/// # Arguments
///
/// * `target_name` - Candidate program or `ENTRY` identifier being cancelled.
#[must_use]
pub fn is_program_currently_active(target_name: &str) -> bool {
    let target_owner = canonical_owner_for_target(target_name);
    if target_owner.is_empty() {
        return false;
    }
    if let Some(cur_mod) = current_m12_module_id()
        && canonical_owner_for_target(&cur_mod) == target_owner
    {
        return true;
    }
    if let Some(caller_mod) = current_m12_caller_id()
        && canonical_owner_for_target(&caller_mod) == target_owner
    {
        return true;
    }
    with_c_abi_state(|st| {
        st.module_stack.iter().any(|f| {
            !f.module_name.is_empty() && canonical_owner_for_target(&f.module_name) == target_owner
        })
    })
}

/// Emits a fatal unhandled runtime exception message and terminates (or raises when checking enabled).
///
/// # Arguments
///
/// * `ec` - Unhandled [`ExceptionCode`] condition.
fn report_unhandled_fatal_ec(ec: ExceptionCode) {
    let enabled = with_global_runtime(|rt| {
        let on = rt.exceptions().is_enabled(ec);
        rt.exceptions_mut().raise_code(ec);
        on
    });
    if enabled {
        return;
    }
    let loc_opt = current_runtime_file_line();
    let ec_name = ec.cobol_name();
    if let Some(loc) = loc_opt {
        let _ignored = writeln!(
            HostStderrWriter,
            "libcob: {loc}: error: unhandled fatal exception code: {ec_name}"
        );
    } else {
        let _ignored = writeln!(
            HostStderrWriter,
            "libcob: error: unhandled fatal exception code: {ec_name}"
        );
    }
    let _ignored = HostStderrWriter.flush();
    try_intercept_stop_run_or_fatal(Some(1));
    run_registered_exit_procs_once();
    if should_exit_on_unhandled_call_error() {
        crate::exit_process_flushing_coverage(1);
    }
}

/// Executes COBOL `CANCEL` on raw byte slice `name_ptr[..name_len]`.
///
/// # Arguments
///
/// * `name_ptr` - Target module name byte buffer.
/// * `name_len` - Byte length of `name_ptr`.
///
/// # Safety
///
/// When `name_len > 0`, non-null `name_ptr` must reference `name_len` readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_cancel_by_slice` C-ABI symbol with null guard."
)]
pub unsafe extern "C" fn coblang_rt_cancel_by_slice(name_ptr: *const u8, name_len: usize) {
    if name_len == 0 || name_ptr.is_null() {
        return;
    }
    // SAFETY: Validated non-null `name_ptr` and `name_len > 0`.
    let raw = unsafe { core::slice::from_raw_parts(name_ptr, name_len) };
    let nul_cut = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let head = raw.get(..nul_cut).unwrap_or(&[]);
    let trimmed = String::from_utf8_lossy(head).trim().to_owned();
    if trimmed.is_empty() {
        return;
    }
    if is_program_currently_active(&trimmed) {
        report_unhandled_fatal_ec(ExceptionCode::EcProgramCancelActive);
        return;
    }
    with_c_abi_state(|st| st.unresolved_cache.clear());
    let phys = is_physical_cancel_enabled();
    let _ignored =
        coblang_dynload::with_module_registry(|reg| reg.cancel_module_with_policy(&trimmed, phys));
}

/// Decoded call-site argument bundle produced by [`unpack_call_meta`].
struct DecodedCallArgs {
    /// Raw 64-bit argument words passed to companion C targets (scalar register or pointer).
    c_arg_words: Vec<u64>,
    /// Pointer words exposed to `cob_get_*_param` (`BY VALUE` backed by `owned_bufs`).
    frame_ptrs: Vec<usize>,
    /// Raw 64-bit scalar words for COBOL `BY VALUE` formal materialization (`None` for reference/copy).
    scalar_by_val: Vec<Option<u64>>,
    /// Byte lengths per argument.
    sizes: Vec<usize>,
    /// Legacy big-endian flag bytes for `cob_builtins_abi`.
    be_flags: Vec<u8>,
    /// Decoded [`ScalarParamAttr`] per argument.
    attrs: Vec<ScalarParamAttr>,
    /// Constant kind (`0`=REF, `1`=LITERAL, `2`=BY VALUE, `3`=BY CONTENT) per argument.
    constants: Vec<u8>,
    /// Frame-owned buffers backing `BY VALUE` scalar words.
    owned_bufs: Vec<Box<[u8]>>,
}

/// Formats `signed_val` into `digits` zoned-decimal ASCII bytes (with trailing overpunch sign when `signed`).
///
/// # Arguments
///
/// * `signed_val` - Signed 64-bit integer value.
/// * `digits` - Declared decimal digit count (`>= 1`).
/// * `signed` - Whether `COB_FLAG_HAVE_SIGN` is set.
#[must_use]
fn format_zoned_by_value_bytes(signed_val: i64, digits: usize, signed: bool) -> Box<[u8]> {
    let width = digits.max(1);
    let abs_s = format!("{:0>width$}", signed_val.unsigned_abs());
    let tail_start = abs_s.len().saturating_sub(width);
    let mut bytes = abs_s.as_bytes().get(tail_start..).unwrap_or(b"0").to_vec();
    if signed && signed_val < 0 {
        for last in bytes.iter_mut().rev().take(1) {
            *last |= 0x40;
        }
    }
    bytes.into_boxed_slice()
}

/// Decodes a `BY VALUE` numeric copy buffer `p[..sz]` into a 64-bit C scalar word.
///
/// # Arguments
///
/// * `p` - Validated non-null copy buffer address.
/// * `sz` - Copy buffer byte length (`> 0`).
/// * `attr` - Decoded [`ScalarParamAttr`] metadata.
#[must_use]
fn decode_by_value_copy_c_word(p: usize, sz: usize, attr: ScalarParamAttr) -> u64 {
    let tmp_attr = CobFieldAttr {
        field_type: attr.field_type,
        digits: attr.digits,
        scale: attr.scale,
        flags: attr.flags,
        pic_ptr: core::ptr::null(),
    };
    #[expect(
        unsafe_code,
        reason = "Reads validated `BY VALUE` numeric copy buffer `p[..sz]`."
    )]
    // SAFETY: `p` points to compiler-materialized `sz`-byte `BY VALUE` copy buffer.
    let raw_b = unsafe { core::slice::from_raw_parts(p as *const u8, sz) };
    let desc = cob_attr_to_move_desc(sz, tmp_attr);
    decode_numeric_field(raw_b, &desc)
        .ok()
        .map_or(p as u64, |fd| {
            let mut m = fd.mantissa().to_i128().unwrap_or(0);
            for _ in 0..fd.scale().max(0) {
                m /= 10;
            }
            for _ in 0..(-fd.scale()).max(0) {
                m = m.saturating_mul(10);
            }
            i64::try_from(m.clamp(i128::from(i64::MIN), i128::from(i64::MAX)))
                .unwrap_or(0)
                .cast_unsigned()
        })
}

/// Returns `true` when a `BY VALUE` binary integer parameter (`sz <= 8`) must align to the low-order
/// `sz` bytes of `pw.to_be_bytes()` (`be != 0` or native big-endian target).
///
/// # Arguments
///
/// * `be` - Explicit `COB_FLAG_BINARY_SWAP` bit (`0` or `1`).
/// * `target_is_be` - `true` when compiled for a big-endian target architecture.
#[doc(hidden)]
#[must_use]
pub const fn binary_by_val_uses_be_tail(be: u8, target_is_be: bool) -> bool {
    be != 0 || target_is_be
}

/// Computes the effective big-endian binary flag for built-in subroutine dispatch (`be != 0`, or
/// native big-endian `COB_TYPE_NUMERIC_BINARY` on big-endian targets).
///
/// # Arguments
///
/// * `be` - Explicit `COB_FLAG_BINARY_SWAP` bit (`0` or `1`).
/// * `effective_type` - Resolved `COB_TYPE_*` field classification.
/// * `target_is_be` - `true` when compiled for a big-endian target architecture.
#[doc(hidden)]
#[must_use]
pub const fn effective_builtin_be_flag(be: u8, effective_type: u8, target_is_be: bool) -> u8 {
    if be != 0 || (target_is_be && effective_type == COB_TYPE_NUMERIC_BINARY) {
        1
    } else {
        0
    }
}

/// Decodes a single explicit-attribute `(pw, mw)` parameter word pair for [`unpack_call_meta`].
///
/// # Arguments
///
/// * `pw` - Raw pointer or `BY VALUE` scalar word.
/// * `mw` - Packed attribute metadata word with `META_EXPLICIT_ATTR_BIT` set.
/// * `out` - Accumulator [`DecodedCallArgs`] receiving the decoded parameter entry.
fn push_explicit_meta_arg(pw: u64, mw: u64, out: &mut DecodedCallArgs) {
    let p = usize::try_from(pw).unwrap_or(0);
    let mut sz = usize::try_from(mw & 0xFFFF_FFFF).unwrap_or(0);
    let ftype = u8::try_from((mw >> 32) & 0xFF).unwrap_or(0);
    let digits = u8::try_from((mw >> 40) & 0x3F).unwrap_or(0);
    let biased_scale = u8::try_from((mw >> 46) & 0x7F).unwrap_or(0);
    let scale = if biased_scale == 0 {
        0_i16
    } else {
        i16::from(biased_scale) - 64
    };
    let const_kind = u8::try_from((mw >> 53) & 0x07).unwrap_or(0);
    let be = u8::try_from((mw >> 56) & 1).unwrap_or(0);
    let by_val_copy_ptr = (mw & META_BY_VALUE_COPY_PTR_BIT) != 0;
    let mut attr_flags = 0_u8;
    if be != 0 {
        attr_flags |= COB_FLAG_BINARY_SWAP;
    }
    if ((mw >> 58) & 1) != 0 {
        attr_flags |= COB_FLAG_HAVE_SIGN;
    }
    if ((mw >> 59) & 1) != 0 {
        attr_flags |= COB_FLAG_SIGN_SEPARATE;
    }
    if ((mw >> 60) & 1) != 0 {
        attr_flags |= COB_FLAG_SIGN_LEADING;
    }
    if ((mw >> 61) & 1) != 0 {
        attr_flags |= COB_FLAG_JUSTIFIED;
    }
    if ((mw >> 62) & 1) != 0 {
        attr_flags |= COB_FLAG_REAL_BINARY;
    }
    let effective_type = if ftype == 0 {
        COB_TYPE_ALPHANUMERIC
    } else {
        ftype
    };
    let attr = ScalarParamAttr {
        field_type: effective_type,
        digits,
        scale,
        flags: attr_flags,
    };
    let mode_kind = const_kind & 0x03;
    if mode_kind == 2 && !by_val_copy_ptr {
        let boxed = if effective_type == COB_TYPE_NUMERIC_DISPLAY {
            let w = usize::from(digits).max(1);
            sz = w;
            format_zoned_by_value_bytes(pw.cast_signed(), w, (attr_flags & COB_FLAG_HAVE_SIGN) != 0)
        } else {
            let buf_len = sz.max(8);
            let mut b = vec![0_u8; buf_len].into_boxed_slice();
            let ne_bytes = pw.to_ne_bytes();
            if effective_type == COB_TYPE_NUMERIC_BINARY
                && binary_by_val_uses_be_tail(be, cfg!(target_endian = "big"))
                && sz > 0
                && sz <= 8
            {
                let be_full = pw.to_be_bytes();
                let start = 8_usize.saturating_sub(sz);
                for (d, &s) in b.iter_mut().zip(be_full.get(start..).unwrap_or(&[]).iter()) {
                    *d = s;
                }
            } else {
                for (d, &s) in b.iter_mut().zip(ne_bytes.iter()) {
                    *d = s;
                }
            }
            b
        };
        let buf_ptr = boxed.as_ptr() as usize;
        out.owned_bufs.push(boxed);
        out.c_arg_words.push(pw);
        out.frame_ptrs.push(buf_ptr);
        out.scalar_by_val.push(Some(pw));
    } else {
        let c_word = if mode_kind == 2 && p != 0 && sz > 0 && is_numeric_cob_type(effective_type) {
            decode_by_value_copy_c_word(p, sz, attr)
        } else {
            pw
        };
        out.c_arg_words.push(c_word);
        out.frame_ptrs.push(p);
        out.scalar_by_val.push(None);
    }
    out.sizes.push(sz);
    out.be_flags.push(effective_builtin_be_flag(
        be,
        effective_type,
        cfg!(target_endian = "big"),
    ));
    out.attrs.push(attr);
    out.constants.push(const_kind);
}

/// Unpacks [`DecodedCallArgs`] from `packed_meta` (`2 * argc` `u64` words).
///
/// # Arguments
///
/// * `argc` - Number of call arguments.
/// * `packed_meta` - Pointer to `2 * argc` `u64` `(arg_word, attr_word)` pairs.
///
/// # Safety
///
/// When `argc > 0` and `packed_meta` is non-null, `packed_meta` must reference `2 * argc` readable `u64`s.
#[expect(
    unsafe_code,
    reason = "Reads validated `2 * argc` `u64` words from caller stack buffer."
)]
unsafe fn unpack_call_meta(argc: usize, packed_meta: *const u64) -> DecodedCallArgs {
    let mut out = DecodedCallArgs {
        c_arg_words: Vec::with_capacity(argc),
        frame_ptrs: Vec::with_capacity(argc),
        scalar_by_val: Vec::with_capacity(argc),
        sizes: Vec::with_capacity(argc),
        be_flags: Vec::with_capacity(argc),
        attrs: Vec::with_capacity(argc),
        constants: Vec::with_capacity(argc),
        owned_bufs: Vec::new(),
    };
    if argc == 0 || packed_meta.is_null() {
        return out;
    }
    let total = argc.saturating_mul(2);
    // SAFETY: Validated non-null `packed_meta` with `2 * argc` `u64` words.
    let words = unsafe { core::slice::from_raw_parts(packed_meta, total) };

    for &[pw, mw] in words.as_chunks::<2>().0 {
        if (mw & META_EXPLICIT_ATTR_BIT) != 0 {
            push_explicit_meta_arg(pw, mw, &mut out);
        } else {
            let p = usize::try_from(pw).unwrap_or(0);
            let raw_flag = u8::try_from((mw >> 56) & 0xFF).unwrap_or(0);
            let raw_sz = usize::try_from(mw & 0x00FF_FFFF_FFFF_FFFF).unwrap_or(0);
            let sz = if (raw_flag & 4) != 0 {
                0
            } else if (raw_flag & 2) != 0 && p != 0 {
                // SAFETY: Non-null C-caller `char *` pointer for `ANY LENGTH` / `ANY NUMERIC`.
                unsafe { CStr::from_ptr(p as *const c_char).to_bytes().len() }
            } else {
                raw_sz
            };
            let be = raw_flag & 1;
            out.c_arg_words.push(pw);
            out.frame_ptrs.push(p);
            out.scalar_by_val.push(None);
            out.sizes.push(sz);
            out.be_flags.push(be);
            out.attrs.push(ScalarParamAttr {
                field_type: if be == 0 {
                    COB_TYPE_ALPHANUMERIC
                } else {
                    COB_TYPE_NUMERIC_BINARY
                },
                digits: 0,
                scale: 0,
                flags: if be == 0 { 0 } else { COB_FLAG_BINARY_SWAP },
            });
            out.constants.push(0);
        }
    }
    out
}

/// Whether the caller of [`coblang_rt_call_invoke`] attached an inline `ON EXCEPTION` handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallExceptionClause {
    /// No inline `ON EXCEPTION` handler (`!has_on_exception`).
    Absent,
    /// Inline `ON EXCEPTION` handler is present.
    Present,
}

impl CallExceptionClause {
    /// Classifies `flags & 1 != 0` into [`CallExceptionClause`].
    ///
    /// # Arguments
    ///
    /// * `has_clause` - `true` when `ON EXCEPTION` is present.
    #[must_use]
    const fn from_bool(has_clause: bool) -> Self {
        if has_clause {
            Self::Present
        } else {
            Self::Absent
        }
    }

    /// Returns `true` when [`Self::Present`].
    #[must_use]
    const fn is_present(self) -> bool {
        matches!(self, Self::Present)
    }
}

/// Records whether [`push_or_update_caller_frame`] pushed a temporary synthetic caller frame onto `module_stack`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallerFramePushState {
    /// Existing top-of-stack caller frame was updated in place (or caller name was empty).
    UpdatedExisting,
    /// A synthetic root caller frame was pushed and must be popped when the call completes.
    PushedSyntheticRoot,
}

impl CallerFramePushState {
    /// Pops the synthetic caller frame from `module_stack` when [`Self::PushedSyntheticRoot`].
    fn pop_if_pushed(self) {
        if matches!(self, Self::PushedSyntheticRoot) {
            with_c_abi_state(|st| {
                let _ignored = st.module_stack.pop();
            });
        }
    }
}

/// Handles an unresolved `CALL` target in [`coblang_rt_call_invoke`], raising `EC-PROGRAM-NOT-FOUND`
/// and exiting when unhandled in an initialized run unit.
///
/// # Arguments
///
/// * `missing` - Unresolved target name.
/// * `is_entry_missing` - `true` when a DSO existed without the requested `ENTRY` symbol.
/// * `on_exception` - Whether caller supplied `ON EXCEPTION`.
/// * `caller_push` - Whether a synthetic caller frame was pushed onto `module_stack`.
/// * `call_site` - `(caller_name, site_file, site_line, site_proc)` call-site metadata.
fn handle_unresolved_call_invoke(
    missing: &str,
    is_entry_missing: bool,
    on_exception: CallExceptionClause,
    caller_push: CallerFramePushState,
    call_site: (&str, &str, u32, &str),
) -> i32 {
    let (caller_name, site_file, site_line, site_proc) = call_site;
    with_c_abi_state(|st| missing.clone_into(&mut st.last_unresolved_call));
    caller_push.pop_if_pushed();
    crate::m13_abi::note_runtime_exception(ExceptionCode::EcProgramNotFound, "", "", false);
    let mod_label = if caller_name.is_empty() {
        current_m12_module_id().unwrap_or_default()
    } else {
        caller_name.to_owned()
    };
    let ec_enabled = with_global_runtime(|rt| {
        let on = rt.exceptions().is_enabled(ExceptionCode::EcProgramNotFound);
        if !mod_label.is_empty() {
            let (stmt_s, loc_s) = if site_line > 0 && !site_file.is_empty() {
                (
                    String::from("CALL"),
                    format!("{mod_label}; {site_proc}; {site_line}"),
                )
            } else {
                (String::new(), format!("{mod_label}; ; 0"))
            };
            rt.exceptions_mut()
                .raise(coblang_rt_core::exceptions::ExceptionRecord {
                    code: ExceptionCode::EcProgramNotFound,
                    statement: stmt_s,
                    location: loc_s,
                    file_name: String::new(),
                });
        }
        on
    });
    if !on_exception.is_present() && !ec_enabled {
        let loc_opt = if site_line > 0 && !site_file.is_empty() {
            Some(format!("{site_file}:{site_line}"))
        } else {
            current_runtime_file_line()
        };
        let base_msg = if is_entry_missing {
            format!("entry point '{missing}' not found")
        } else {
            format!("module '{missing}' not found")
        };
        let short_for_proc = loc_opt
            .as_ref()
            .map_or_else(|| base_msg.clone(), |loc| format!("{loc}: {base_msg}"));
        let suppressed = run_registered_error_procs(&short_for_proc);
        if !suppressed {
            if let Some(loc) = loc_opt {
                let _ignored = writeln!(HostStderrWriter, "libcob: {loc}: error: {base_msg}");
            } else {
                let _ignored = writeln!(HostStderrWriter, "libcob: error: {base_msg}");
            }
            let _ignored = HostStderrWriter.flush();
            crate::m13_abi::emit_runtime_abort_dump(&base_msg);
        }
        try_intercept_stop_run_or_fatal(Some(1));
        run_registered_exit_procs_once();
        if should_exit_on_unhandled_call_error() {
            crate::exit_process_flushing_coverage(1);
        }
    }
    -1
}

/// Reports an invalid `CALL` to a `PROCEDURE DIVISION CHAINING` program and returns `-1` (or exits).
///
/// # Arguments
///
/// * `caller_push` - Whether a synthetic caller frame was pushed onto `module_stack`.
fn handle_chaining_call_invoke(caller_push: CallerFramePushState) -> i32 {
    caller_push.pop_if_pushed();
    if let Some(loc) = current_runtime_file_line() {
        let _ignored = writeln!(
            HostStderrWriter,
            "libcob: {loc}: error: CALL of program with CHAINING clause"
        );
    } else {
        let _ignored = writeln!(
            HostStderrWriter,
            "libcob: error: CALL of program with CHAINING clause"
        );
    }
    let _ignored = HostStderrWriter.flush();
    if should_exit_on_unhandled_call_error() {
        crate::exit_process_flushing_coverage(1);
    }
    -1
}

/// Unified Milestone M11 `CALL` runtime dispatcher supporting static COBOL subprograms, dynamic
/// identifier/literal modules, `PROGRAM-POINTER` targets, companion C functions, and `CBL_*`/`C$*` built-ins.
///
/// # Arguments
///
/// * `caller_cstr` - Nullable NUL-terminated caller `PROGRAM-ID` string.
/// * `target_ptr` - Target name byte buffer (when `target_len_or_mode >= 0`) or raw code pointer (`-1`/`-2`).
/// * `target_len_or_mode` - `>= 0` name byte length, `-1` `PROGRAM-POINTER`, or `-2` static code pointer.
/// * `flags` - Bit `0`: caller has `ON EXCEPTION`; Bit `1`: preserve caller `RETURN-CODE` (`RETURNING OMITTED`).
/// * `argc` - Number of `CALL USING` arguments.
/// * `packed_meta` - Pointer to `2 * argc` `u64` words `[ptr_0, meta_0, ...]`, or null when `argc == 0`.
/// * `out_rc` - Optional out-pointer receiving the callee `i32` return value.
///
/// # Safety
///
/// Non-null pointers must uphold the lifetimes and ABI contracts of the invoked callee and `packed_meta`.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_call_invoke` C-ABI entrypoint with full null guards."
)]
pub unsafe extern "C" fn coblang_rt_call_invoke(
    caller_cstr: *const c_char,
    target_ptr: *const u8,
    target_len_or_mode: i64,
    flags: i32,
    argc: usize,
    packed_meta: *const u64,
    out_rc: *mut i32,
) -> i32 {
    ensure_env_preloads_loaded();
    crate::cob_builtins_abi::ensure_all_runtime_builtins_registered();
    let on_exception = CallExceptionClause::from_bool((flags & 1) != 0);
    let preserve_rc = (flags & 2) != 0;
    let external_only = (flags & 4) != 0;
    let saved_rc = with_global_runtime(|rt| rt.return_code());
    // SAFETY: Nullable `caller_cstr` handled by `c_str_or_empty`.
    let raw_caller = unsafe { c_str_or_empty(caller_cstr) };
    let (caller_name, site_file, site_line, site_proc) = split_caller_and_loc(&raw_caller);
    if site_line == 0
        && let Some(loc) = current_runtime_file_line()
    {
        record_signal_stmt_location(&loc);
    }
    // SAFETY: Caller guarantees `packed_meta` has `2 * argc` `u64` words when non-null.
    let decoded = unsafe { unpack_call_meta(argc, packed_meta) };
    let root_cli_narg = with_global_runtime(|rt| rt.args().len().saturating_sub(1));
    let caller_push =
        push_or_update_caller_frame(&caller_name, &site_file, site_line, root_cli_narg);

    let resolved: Result<(coblang_dynload::ResolvedEntrySymbol, String), (String, bool)> =
        if let Ok(name_len) = usize::try_from(target_len_or_mode) {
            let target_name = decode_and_warn_call_target(target_ptr, name_len);
            if let Some(v_rc) = crate::fileio_abi::try_dispatch_vfile_from_call_invoke(
                &target_name,
                &decoded.c_arg_words,
            ) {
                finalize_call_invoke(v_rc, saved_rc, preserve_rc, caller_push, out_rc);
                return 0;
            }
            #[expect(
                clippy::cast_possible_truncation,
                reason = "Built-in `CBL_*` subroutines operate on pointer/machine-word `usize` values."
            )]
            let builtin_words: Vec<usize> =
                decoded.c_arg_words.iter().map(|&w| w as usize).collect();
            // SAFETY: `decoded` slices match caller-supplied argument descriptors and passing modes.
            if let Some(b_rc) = unsafe {
                crate::cob_builtins_abi::dispatch_builtin_from_call_invoke(
                    &target_name,
                    &builtin_words,
                    &decoded.frame_ptrs,
                    &decoded.sizes,
                    &decoded.be_flags,
                    &decoded.constants,
                )
            } {
                finalize_call_invoke(b_rc, saved_rc, preserve_rc, caller_push, out_rc);
                return 0;
            }
            let caller_opt = (!caller_name.is_empty()).then_some(caller_name.as_str());
            resolve_dynamic_cached(target_name, caller_opt, external_only)
        } else if target_ptr.is_null() {
            Err((String::new(), false))
        } else if let Some(pair) = lookup_registered_code_ptr(target_ptr.expose_provenance()) {
            Ok(pair)
        } else {
            // SAFETY: Mode `-1`/`-2` supplies a candidate C-ABI code pointer.
            unsafe { coblang_dynload::ResolvedEntrySymbol::from_raw_code_ptr(target_ptr) }
                .map(|e| (e, String::from("PTR")))
                .ok_or_else(|| (String::new(), false))
        };

    let (entry, invoked_label) = match resolved {
        Ok(pair) => pair,
        Err((missing, is_entry_missing)) => {
            return handle_unresolved_call_invoke(
                &missing,
                is_entry_missing,
                on_exception,
                caller_push,
                (&caller_name, &site_file, site_line, &site_proc),
            );
        }
    };
    if entry.has_chaining() {
        return handle_chaining_call_invoke(caller_push);
    }
    if entry.is_nonrec_initial() && is_program_currently_active(&invoked_label) {
        return reject_recursive_initial_call(on_exception, caller_push);
    }

    // SAFETY: Validated `entry` and `decoded` parameter buffers matching target C/COBOL ABI.
    unsafe { execute_resolved_call_frame(&entry, invoked_label, decoded) }.map_or_else(
        |_| {
            caller_push.pop_if_pushed();
            with_global_runtime(|rt| {
                rt.exceptions_mut()
                    .raise_code(ExceptionCode::EcProgramNotFound);
            });
            -1
        },
        |rc| {
            finalize_call_invoke(rc, saved_rc, preserve_rc, caller_push, out_rc);
            0
        },
    )
}

/// Resolves an ISO/IEC 1989:2023 `CALL ... ASYNC` target synchronously on the launching thread,
/// raising `EC-PROGRAM-NOT-FOUND` and returning null if resolution fails.
///
/// # Arguments
///
/// * `caller_cstr` - Nullable NUL-terminated caller `PROGRAM-ID` string.
/// * `target_ptr` - Target name byte buffer (when `target_len_or_mode >= 0`) or raw code pointer (`-1`/`-2`).
/// * `target_len_or_mode` - `>= 0` name byte length, `-1` `PROGRAM-POINTER`, or `-2` static code pointer.
/// * `flags` - Bit `0`: caller has `ON EXCEPTION`; Bit `2`: external-only resolution.
///
/// # Safety
///
/// Non-null `caller_cstr` must be NUL-terminated; when `target_len_or_mode >= 0`, `target_ptr` must span `target_len_or_mode` readable bytes.
#[expect(
    unsafe_code,
    reason = "Validates and resolves `CALL ... ASYNC` callee pointers before worker-thread launch."
)]
pub(crate) unsafe fn probe_async_call_target(
    caller_cstr: *const c_char,
    target_ptr: *const u8,
    target_len_or_mode: i64,
    flags: i32,
) -> *const u8 {
    ensure_env_preloads_loaded();
    crate::cob_builtins_abi::ensure_all_runtime_builtins_registered();
    let on_exception = CallExceptionClause::from_bool((flags & 1) != 0);
    let external_only = (flags & 4) != 0;
    // SAFETY: Nullable `caller_cstr` handled by `c_str_or_empty`.
    let raw_caller = unsafe { c_str_or_empty(caller_cstr) };
    let (caller_name, site_file, site_line, site_proc) = split_caller_and_loc(&raw_caller);
    let root_cli_narg = with_global_runtime(|rt| rt.args().len().saturating_sub(1));
    let caller_push =
        push_or_update_caller_frame(&caller_name, &site_file, site_line, root_cli_narg);

    let resolved: Result<(coblang_dynload::ResolvedEntrySymbol, String), (String, bool)> =
        usize::try_from(target_len_or_mode).map_or_else(
            |_| {
                if target_ptr.is_null() {
                    Err((String::new(), false))
                } else if let Some(pair) =
                    lookup_registered_code_ptr(target_ptr.expose_provenance())
                {
                    Ok(pair)
                } else {
                    // SAFETY: Mode `-1`/`-2` supplies a candidate C-ABI code pointer.
                    unsafe { coblang_dynload::ResolvedEntrySymbol::from_raw_code_ptr(target_ptr) }
                        .map(|e| (e, String::from("PTR")))
                        .ok_or_else(|| (String::new(), false))
                }
            },
            |name_len| {
                let target_name = decode_and_warn_call_target(target_ptr, name_len);
                let caller_opt = (!caller_name.is_empty()).then_some(caller_name.as_str());
                resolve_dynamic_cached(target_name, caller_opt, external_only)
            },
        );

    match resolved {
        Ok((entry, _)) => {
            caller_push.pop_if_pushed();
            entry.as_fn_ptr()
        }
        Err((missing, is_entry_missing)) => {
            let _ignored = handle_unresolved_call_invoke(
                &missing,
                is_entry_missing,
                on_exception,
                caller_push,
                (&caller_name, &site_file, site_line, &site_proc),
            );
            core::ptr::null()
        }
    }
}

/// Pushes a synthetic root caller frame or updates the active frame's call-site location.
///
/// # Arguments
///
/// * `caller_name` - Caller `PROGRAM-ID` (`""` when unknown).
/// * `site_file` - Call-site source filename.
/// * `site_line` - Call-site 1-based line (`0` when unavailable).
/// * `root_cli_narg` - Root CLI parameter count.
fn push_or_update_caller_frame(
    caller_name: &str,
    site_file: &str,
    site_line: u32,
    root_cli_narg: usize,
) -> CallerFramePushState {
    with_c_abi_state(|st| {
        st.last_cobol_return = None;
        st.last_raw_ret64 = 0;
        if st.module_stack.is_empty() && !caller_name.is_empty() {
            let synth_n = if st.is_c_host_active() {
                usize::try_from(cob_call_params.load(Ordering::SeqCst).max(0)).unwrap_or(0)
            } else {
                root_cli_narg
            };
            st.module_stack.push(ActiveModuleFrame {
                module_name: caller_name.to_owned(),
                source_file: site_file.to_owned(),
                line: site_line,
                param_ptrs: vec![0; synth_n],
                param_sizes: vec![0; synth_n],
                ..ActiveModuleFrame::default()
            });
            CallerFramePushState::PushedSyntheticRoot
        } else {
            if let Some(top) = st.module_stack.last_mut()
                && site_line > 0
            {
                site_file.clone_into(&mut top.source_file);
                top.line = site_line;
            }
            CallerFramePushState::UpdatedExisting
        }
    })
}

/// Raises or reports `EC-PROGRAM-RECURSIVE-CALL` when a non-recursive `INITIAL` program is active.
///
/// # Arguments
///
/// * `on_exception` - Whether caller supplied `ON EXCEPTION`.
/// * `caller_push` - Whether a synthetic caller frame was pushed onto `module_stack`.
fn reject_recursive_initial_call(
    on_exception: CallExceptionClause,
    caller_push: CallerFramePushState,
) -> i32 {
    caller_push.pop_if_pushed();
    if on_exception.is_present() {
        with_global_runtime(|rt| {
            rt.exceptions_mut()
                .raise_code(ExceptionCode::EcProgramRecursiveCall);
        });
        return -1;
    }
    report_unhandled_fatal_ec(ExceptionCode::EcProgramRecursiveCall);
    -1
}

/// Decodes dynamic `CALL` target bytes `target_ptr[..name_len]`, emitting `GnuCOBOL`'s runtime
/// leading-space omission warning (`0166`) when leading spaces precede a non-empty name.
///
/// # Arguments
///
/// * `target_ptr` - Target identifier byte buffer pointer.
/// * `name_len` - Byte length of `target_ptr`.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Reads validated `target_ptr[..name_len]` slice."
)]
fn decode_and_warn_call_target(target_ptr: *const u8, name_len: usize) -> String {
    if name_len == 0 || target_ptr.is_null() {
        return String::new();
    }
    // SAFETY: Caller validated `name_len > 0` and non-null `target_ptr`.
    let raw = unsafe { core::slice::from_raw_parts(target_ptr, name_len) };
    let nul_cut = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let head = raw.get(..nul_cut).unwrap_or(&[]);
    if head == [0x91] {
        return String::from("__COBLANG_X91__");
    }
    let lossy = String::from_utf8_lossy(head);
    let rtrimmed = lossy.trim_end_matches(' ');
    let trimmed = rtrimmed.trim_start_matches(' ');
    if !trimmed.is_empty()
        && rtrimmed.starts_with(' ')
        && !crate::rt_pal::rt_env_is_set("COB_DISABLE_WARNINGS")
    {
        if let Some(loc) = current_runtime_file_line() {
            let _ignored = writeln!(
                HostStderrWriter,
                "libcob: {loc}: warning: '{rtrimmed}' literal includes leading spaces which are omitted"
            );
        } else {
            let _ignored = writeln!(
                HostStderrWriter,
                "libcob: warning: '{rtrimmed}' literal includes leading spaces which are omitted"
            );
        }
        let _ignored = HostStderrWriter.flush();
    }
    trimmed.to_owned()
}

/// Expands 64-bit numeric `BY VALUE SIZE 8` companion-C scalar arguments into `(lo32, hi32)` 32-bit
/// machine-word pairs on native `ILP32` targets (`cdecl` on `i686`, even-aligned `AAPCS` on `arm`).
///
/// # Arguments
///
/// * `words` - Unpacked 64-bit `c_arg_words`.
/// * `sizes` - Per-parameter byte widths.
/// * `constants` - Per-parameter `const_kind` flags (`(kind & 0x03) == 2` designates `BY VALUE`).
/// * `attrs` - Per-parameter [`ScalarParamAttr`] descriptors.
#[cfg(all(target_pointer_width = "32", not(target_family = "wasm")))]
fn expand_ilp32_companion_c_words(
    words: &[u64],
    sizes: &[usize],
    constants: &[u8],
    attrs: &[ScalarParamAttr],
) -> Vec<u64> {
    let mut out = Vec::with_capacity(words.len().saturating_mul(2));
    for (idx, &w) in words.iter().enumerate() {
        let is_val8 = (constants.get(idx).copied().unwrap_or(0) & 0x03) == 2
            && sizes.get(idx).copied().unwrap_or(0) == 8
            && attrs
                .get(idx)
                .is_some_and(|a| is_numeric_cob_type(a.field_type));
        if is_val8 {
            #[cfg(target_arch = "arm")]
            if out.len() % 2 == 1 {
                out.push(0);
            }
            #[cfg(target_endian = "little")]
            {
                out.push(w & 0xFFFF_FFFF);
                out.push(w >> 32);
            }
            #[cfg(target_endian = "big")]
            {
                out.push(w >> 32);
                out.push(w & 0xFFFF_FFFF);
            }
        } else {
            out.push(w);
        }
    }
    out
}

/// Pushes an [`ActiveModuleFrame`], invokes `entry`, pops the frame, and returns the 32-bit return code.
///
/// # Arguments
///
/// * `entry` - Resolved COBOL or C entrypoint.
/// * `invoked_label` - Invoked module / `ENTRY` identifier.
/// * `decoded` - Unpacked call arguments and frame-owned buffers.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::DynamicModuleLoad`] if a companion C call exceeds supported arity.
///
/// # Safety
///
/// Caller guarantees `decoded.c_arg_words` satisfy `entry`'s ABI contract.
#[expect(
    unsafe_code,
    reason = "Dispatches validated `ResolvedEntrySymbol` with active frame."
)]
unsafe fn execute_resolved_call_frame(
    entry: &coblang_dynload::ResolvedEntrySymbol,
    invoked_label: String,
    decoded: DecodedCallArgs,
) -> coblang_common::Result<i32> {
    let n_i32 = i32::try_from(decoded.frame_ptrs.len()).unwrap_or(0);
    let prev_cp = cob_call_params.swap(n_i32, Ordering::SeqCst);
    let is_c_companion = entry.target_kind() == ResolvedTargetKind::CompanionC;
    #[cfg(all(target_pointer_width = "32", not(target_family = "wasm")))]
    let c_words = if is_c_companion {
        expand_ilp32_companion_c_words(
            &decoded.c_arg_words,
            &decoded.sizes,
            &decoded.constants,
            &decoded.attrs,
        )
    } else {
        decoded.c_arg_words
    };
    #[cfg(not(all(target_pointer_width = "32", not(target_family = "wasm"))))]
    let c_words = decoded.c_arg_words;
    let prev_unconsumed =
        UNCONSUMED_C_CALLEE_CP.swap(if is_c_companion { n_i32 } else { -1 }, Ordering::SeqCst);
    with_c_abi_state(|st| {
        st.module_stack.push(ActiveModuleFrame {
            module_name: invoked_label,
            param_ptrs: decoded.frame_ptrs,
            param_sizes: decoded.sizes,
            param_attrs: decoded.attrs,
            param_constants: decoded.constants,
            owned_by_val_bufs: decoded.owned_bufs,
            cobol_scalar_by_val: decoded.scalar_by_val,
            prev_call_params: prev_cp,
            ..ActiveModuleFrame::default()
        });
    });
    coblang_rt_enter_call();
    // SAFETY: Forwarded from caller preconditions.
    let call_res = unsafe {
        if is_c_companion {
            crate::cob_builtins_abi::sync_hosted_errno_before_c_call();
            let res = entry.call_with_u64_args(&c_words);
            crate::cob_builtins_abi::sync_hosted_errno_after_c_call();
            res
        } else {
            entry.call_cobol_or_c_u64(&c_words)
        }
    };
    UNCONSUMED_C_CALLEE_CP.store(prev_unconsumed, Ordering::SeqCst);
    coblang_rt_leave_call();
    with_c_abi_state(|st| {
        if let Some(popped) = st.module_stack.pop() {
            cob_call_params.store(popped.prev_call_params, Ordering::SeqCst);
            sync_any_numeric_writebacks(&popped);
            sync_cob_file_bridge_assigns(&popped.param_ptrs, &popped.param_sizes);
        }
    });
    let ret64 = call_res?;
    with_c_abi_state(|st| {
        st.last_raw_ret64 = ret64.cast_unsigned();
    });
    let [b0, b1, b2, b3, ..] = ret64.to_le_bytes();
    Ok(i32::from_le_bytes([b0, b1, b2, b3]))
}

/// Synchronizes any `CobFile::assign` changes made by a C callee on `120`-byte `CobFile + CobX91FileBridge`
/// descriptors back into dynamic `ASSIGN` storage or the run-unit environment (`0030_call_using_file_name`).
///
/// # Arguments
///
/// * `param_ptrs` - Frame parameter pointer words.
/// * `param_sizes` - Frame parameter byte sizes.
#[expect(
    unsafe_code,
    reason = "Audited post-call synchronization of compiler-materialized `CobFile + CobX91FileBridge`."
)]
fn sync_cob_file_bridge_assigns(param_ptrs: &[usize], param_sizes: &[usize]) {
    use coblang_rt_core::accept_env::EnvDisplayTarget;
    use coblang_rt_core::fileio_wire::{WireAssignKind, decode_file_connector_spec};

    let cf_sz = size_of::<crate::cob_types::CobFile>();
    let combined_sz = cf_sz.saturating_add(size_of::<crate::cob_builtins_abi::CobX91FileBridge>());
    for (&p, &sz) in param_ptrs.iter().zip(param_sizes.iter()) {
        if p == 0 || sz < combined_sz {
            continue;
        }
        // SAFETY: `sz >= combined_sz` compiler-emitted `CobFile` + `CobX91FileBridge` trailer.
        let (cob_file, bridge) = unsafe {
            let base = p as *const c_void;
            let tr = base
                .byte_add(cf_sz)
                .cast::<crate::cob_builtins_abi::CobX91FileBridge>();
            if core::ptr::read_unaligned(tr.cast::<u64>())
                != crate::cob_builtins_abi::COB_X91_FILE_BRIDGE_MAGIC
            {
                continue;
            }
            (
                core::ptr::read_unaligned(base.cast::<crate::cob_types::CobFile>()),
                core::ptr::read_unaligned(tr),
            )
        };
        if cob_file.assign.is_null() {
            continue;
        }
        // SAFETY: Non-null `cob_file.assign` points to an initialized `CobField`.
        let assign_fld = unsafe { core::ptr::read_unaligned(cob_file.assign) };
        if assign_fld.data.is_null() || assign_fld.size == 0 {
            continue;
        }
        // SAFETY: Non-null `assign_fld.data` holds `assign_fld.size` readable bytes.
        let assign_bytes =
            unsafe { core::slice::from_raw_parts(assign_fld.data.cast_const(), assign_fld.size) };
        let nul_end = assign_bytes
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(assign_bytes.len());
        let trimmed = String::from_utf8_lossy(assign_bytes.get(..nul_end).unwrap_or(&[]))
            .trim_end_matches(' ')
            .to_owned();
        if !bridge.dyn_ptr.is_null() && bridge.dyn_len > 0 {
            // SAFETY: Non-null `bridge.dyn_ptr` points to `bridge.dyn_len` writable bytes.
            let dst = unsafe {
                core::slice::from_raw_parts_mut(bridge.dyn_ptr.cast_mut(), bridge.dyn_len)
            };
            dst.fill(b' ');
            for (d, &s) in dst.iter_mut().zip(trimmed.as_bytes().iter()) {
                *d = s;
            }
        } else if !trimmed.is_empty() && !bridge.spec_ptr.is_null() && bridge.spec_len > 0 {
            // SAFETY: `bridge.spec_ptr[..bridge.spec_len]` is a compiler-emitted `FileConnectorWireSpec`.
            let spec_slice =
                unsafe { core::slice::from_raw_parts(bridge.spec_ptr, bridge.spec_len) };
            if let Ok(ws) = decode_file_connector_spec(spec_slice) {
                let env_key_opt = match ws.assign {
                    WireAssignKind::ExternalEnv(k) | WireAssignKind::EnvOrLiteral(k) => Some(k),
                    WireAssignKind::Literal(_)
                    | WireAssignKind::DynamicBuffer
                    | WireAssignKind::DisplayDevice
                    | WireAssignKind::KeyboardDevice => None,
                };
                if let Some(env_key) = env_key_opt {
                    with_global_runtime(|rt| {
                        rt.display_staging_mut().clear();
                        rt.display_staging_mut().push_raw(env_key.as_bytes());
                        rt.flush_display_to_env_target(EnvDisplayTarget::EnvironmentName);
                        rt.display_staging_mut().push_raw(trimmed.as_bytes());
                        rt.flush_display_to_env_target(EnvDisplayTarget::EnvironmentValue);
                    });
                }
            }
        }
    }
}

/// Restores caller stack frame and stores callee return code into `*out_rc` and `RETURN-CODE`.
///
/// # Arguments
///
/// * `rc` - Raw integer status returned by the callee.
/// * `saved_rc` - Caller's `RETURN-CODE` prior to invocation.
/// * `preserve_rc` - When `true`, restores `saved_rc` into `RETURN-CODE` (`CALL ... RETURNING` / UDF).
/// * `caller_push` - Whether a synthetic caller frame was pushed onto `module_stack`.
/// * `out_rc` - Optional output pointer receiving `rc`.
#[expect(
    unsafe_code,
    reason = "Audited write to validated optional `out_rc` pointer."
)]
fn finalize_call_invoke(
    rc: i32,
    saved_rc: i32,
    preserve_rc: bool,
    caller_push: CallerFramePushState,
    out_rc: *mut i32,
) {
    caller_push.pop_if_pushed();
    if !out_rc.is_null() {
        // SAFETY: Validated non-null `out_rc`.
        unsafe {
            *out_rc = rc;
        }
    }
    with_global_runtime(|rt| {
        rt.set_return_code(if preserve_rc { saved_rc } else { rc });
    });
}

/// Resolves `target_name` via [`resolve_dynamic_module_for_caller`] (or external-only DSO lookup)
/// with negative lookup caching.
///
/// # Arguments
///
/// * `target_name` - Trimmed dynamic call target identifier.
/// * `caller_opt` - Optional enclosing caller `PROGRAM-ID` for nested visibility checks.
/// * `external_only` - When `true`, skips in-binary symbols (`0033` / `0034`).
///
/// # Errors
///
/// Returns `Err((target_name, is_entry_point_missing))` if `target_name` cannot be resolved.
fn resolve_dynamic_cached(
    target_name: String,
    caller_opt: Option<&str>,
    external_only: bool,
) -> Result<(coblang_dynload::ResolvedEntrySymbol, String), (String, bool)> {
    let env_lib = crate::rt_pal::rt_env_var("COB_LIBRARY_PATH");
    if external_only {
        return resolve_dynamic_module_external_only(&target_name, env_lib.as_deref())
            .map(|e| (e, target_name.clone()))
            .map_err(|err| (target_name, is_unresolved_entry_point_for_target(&err)));
    }
    let cache_key = (
        target_name.clone(),
        caller_opt.map(str::to_owned),
        env_lib.clone(),
    );
    let known_missing = with_c_abi_state(|st| st.unresolved_cache.contains(&cache_key));
    if known_missing {
        return Err((target_name, false));
    }
    resolve_dynamic_module_for_caller(&target_name, caller_opt, env_lib.as_deref())
        .map(|e| {
            if target_name.contains(['/', '\\']) {
                with_c_abi_state(|st| st.unresolved_cache.clear());
            }
            (e, target_name.clone())
        })
        .map_err(|err| {
            let entry_missing = is_unresolved_entry_point_for_target(&err);
            if !entry_missing {
                with_c_abi_state(|st| {
                    let _ignored = st.unresolved_cache.insert(cache_key);
                });
            }
            (target_name, entry_missing)
        })
}

/// Pushes an [`ActiveModuleFrame`] prior to a static in-module COBOL `CALL` or C-ABI alias entry,
/// returning the caller's prior `RETURN-CODE`.
///
/// # Arguments
///
/// * `caller_cstr` - Nullable NUL-terminated caller `PROGRAM-ID` (`NULL` when entered via C-ABI alias).
/// * `target_cstr` - Nullable NUL-terminated target `PROGRAM-ID`.
/// * `argc` - Number of arguments.
/// * `packed_meta` - Interleaved `[ptr_word, meta_word, ...]` table (`2 * argc` `u64`s), or null.
///
/// # Safety
///
/// Non-null C strings must be NUL-terminated; non-null `packed_meta` must hold `2 * argc` `u64`s.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_push_call_frame` C-ABI symbol with null guards."
)]
pub unsafe extern "C" fn coblang_rt_push_call_frame(
    caller_cstr: *const c_char,
    target_cstr: *const c_char,
    argc: usize,
    packed_meta: *const u64,
) -> i32 {
    let saved_rc = with_global_runtime(|rt| rt.return_code());
    // SAFETY: Nullable C strings handled by `c_str_or_empty`.
    let raw_caller = unsafe { c_str_or_empty(caller_cstr) };
    let (caller_name, site_file, site_line, _) = split_caller_and_loc(&raw_caller);
    // SAFETY: Nullable C strings handled by `c_str_or_empty`.
    let target_name = unsafe { c_str_or_empty(target_cstr) };
    // SAFETY: Caller guarantees `2 * argc` `u64`s when `packed_meta` is non-null.
    let mut decoded = unsafe { unpack_call_meta(argc, packed_meta) };

    // When entered from a C caller (`caller_cstr.is_null()`) with explicit `cob_call_params >= 0`,
    // honor the explicit count so trailing `OPTIONAL` parameters observe `IS OMITTED`.
    if caller_cstr.is_null() {
        if target_cstr.is_null() {
            verify_or_implicitly_init_for_c_entry();
        }
        let explicit_cp = cob_call_params.load(Ordering::SeqCst);
        let stale_c_cp = UNCONSUMED_C_CALLEE_CP.swap(-1, Ordering::SeqCst);
        if explicit_cp != stale_c_cp
            && let Ok(explicit_n) = usize::try_from(explicit_cp)
            && explicit_n < decoded.frame_ptrs.len()
        {
            decoded.frame_ptrs.truncate(explicit_n);
            decoded.scalar_by_val.truncate(explicit_n);
            decoded.sizes.truncate(explicit_n);
            decoded.attrs.truncate(explicit_n);
            decoded.constants.truncate(explicit_n);
        }
    }

    let eff_n = i32::try_from(decoded.frame_ptrs.len()).unwrap_or(0);
    let prev_cp = cob_call_params.swap(eff_n, Ordering::SeqCst);
    let root_cli_narg = with_global_runtime(|rt| rt.args().len().saturating_sub(1));
    with_c_abi_state(|st| {
        st.last_cobol_return = None;
        st.last_raw_ret64 = 0;
        let pushed_root = if st.module_stack.is_empty() && !caller_name.is_empty() {
            st.module_stack.push(ActiveModuleFrame {
                module_name: caller_name,
                source_file: site_file,
                line: site_line,
                param_ptrs: vec![0; root_cli_narg],
                param_sizes: vec![0; root_cli_narg],
                ..ActiveModuleFrame::default()
            });
            true
        } else {
            if let Some(top) = st.module_stack.last_mut()
                && site_line > 0
            {
                top.source_file = site_file;
                top.line = site_line;
            }
            false
        };
        st.module_stack.push(ActiveModuleFrame {
            module_name: target_name,
            param_ptrs: decoded.frame_ptrs,
            param_sizes: decoded.sizes,
            param_attrs: decoded.attrs,
            param_constants: decoded.constants,
            owned_by_val_bufs: decoded.owned_bufs,
            cobol_scalar_by_val: decoded.scalar_by_val,
            prev_call_params: prev_cp,
            pushed_root_caller: pushed_root,
            ..ActiveModuleFrame::default()
        });
    });
    saved_rc
}

/// Enforces `cob_init` (or runs implicit initialization under `-fimplicit-init`) when a C caller
/// invokes a COBOL entrypoint wrapper directly (`0118_call_in_from_c_with_init_missing_implicit`).
fn verify_or_implicitly_init_for_c_entry() {
    if crate::is_run_unit_initialized() {
        return;
    }
    if crate::is_implicit_init_enabled() {
        #[expect(
            unsafe_code,
            reason = "Performs `-fimplicit-init` zero-arg `cob_init_c_abi(0, null)` initialization."
        )]
        // SAFETY: Passing `(0, null)` is explicitly supported by `cob_init_c_abi`.
        unsafe {
            cob_init_c_abi(0, core::ptr::null());
        }
        return;
    }
    let should_abort =
        with_c_abi_state(|st| st.stop_run_exit_enabled && st.module_stack.is_empty());
    if should_abort {
        let _ignored = writeln!(
            HostStderrWriter,
            "libcob: error: cob_init() has not been called"
        );
        let _ignored = HostStderrWriter.flush();
        crate::exit_process_flushing_coverage(1);
    }
}

/// Pops the active static `CALL` frame and returns the callee's `RETURN-CODE` (restoring `saved_rc`
/// when `preserve_rc != 0`).
///
/// # Arguments
///
/// * `saved_rc` - Caller's saved `RETURN-CODE` from [`coblang_rt_push_call_frame`].
/// * `preserve_rc` - Non-zero when `RETURNING OMITTED` preserves `saved_rc`.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_pop_call_frame` C-ABI symbol."
)]
pub extern "C" fn coblang_rt_pop_call_frame(saved_rc: i32, preserve_rc: i32) -> i32 {
    let callee_rc = with_global_runtime(|rt| rt.return_code());
    let mut popped_frame = None;
    with_c_abi_state(|st| {
        if let Some(popped) = st.module_stack.pop() {
            cob_call_params.store(popped.prev_call_params, Ordering::SeqCst);
            if popped.pushed_root_caller {
                let _ignored = st.module_stack.pop();
            }
            popped_frame = Some(popped);
        }
    });
    if let Some(popped) = popped_frame.as_ref() {
        sync_any_numeric_writebacks(popped);
    }
    if preserve_rc != 0 {
        with_global_runtime(|rt| rt.set_return_code(saved_rc));
    }
    callee_rc
}

/// Copies `len` raw bytes from `src` to non-overlapping `dst` (`BY CONTENT` stack staging).
///
/// # Arguments
///
/// * `dst` - Destination byte buffer.
/// * `src` - Source byte buffer.
/// * `len` - Byte count to copy.
///
/// # Safety
///
/// When `len > 0` and both pointers are non-null, `src[..len]` and `dst[..len]` must be valid and non-overlapping.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_raw_copy` C-ABI symbol with null guards."
)]
pub unsafe extern "C" fn coblang_rt_raw_copy(dst: *mut u8, src: *const u8, len: usize) {
    if len == 0 || dst.is_null() || src.is_null() {
        return;
    }
    let signed_len = len.cast_signed();
    if signed_len < 0 {
        let fill_n = signed_len.unsigned_abs();
        // SAFETY: Validated non-null `dst` (`fill_n` bytes) and `src` (`1` fill byte).
        unsafe {
            let fill_byte = *src;
            core::slice::from_raw_parts_mut(dst, fill_n).fill(fill_byte);
        }
        return;
    }
    // SAFETY: Validated non-null `dst`/`src` and caller guarantees `len` addressable bytes.
    unsafe {
        core::ptr::copy(src, dst, len);
    }
}

/// Looks up 1-based parameter `(ptr, size, attr, const_kind)` from the active frame.
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[must_use]
fn inspect_active_param(num: i32) -> Option<(usize, usize, CobFieldAttr, u8)> {
    let idx = usize::try_from(num).ok().and_then(|n| n.checked_sub(1))?;
    with_c_abi_state(|st| {
        let top = st.module_stack.last()?;
        let ptr = *top.param_ptrs.get(idx)?;
        let sz = top.param_sizes.get(idx).copied().unwrap_or(0);
        let attr = top.param_attrs.get(idx).copied().map_or_else(
            CobFieldAttr::default_alphanumeric,
            ScalarParamAttr::to_cob_attr,
        );
        let ck = top.param_constants.get(idx).copied().unwrap_or(0);
        Some((ptr, sz, attr, ck))
    })
}

/// Returns the number of parameters passed to the active C/COBOL routine (`cob_get_num_params`).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_num_params` C-ABI symbol."
)]
pub extern "C" fn cob_get_num_params() -> i32 {
    coblang_rt_current_narg()
}

/// Writes the active caller program name into `prog_out` (if non-null) and source line into `*line_out`,
/// returning the 1-based source line number (`cob_get_name_line`).
///
/// # Arguments
///
/// * `prog_out` - Optional C buffer (`>= 32` bytes) receiving caller `PROGRAM-ID`.
/// * `line_out` - Optional out-pointer receiving 1-based source line.
///
/// # Safety
///
/// Non-null `prog_out` must reference writable character storage; non-null `line_out` must point to an `i32`.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_name_line` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_name_line(prog_out: *mut c_char, line_out: *mut i32) -> i32 {
    let mut prog_name = String::new();
    let mut line_no = 0_i32;
    with_c_abi_state(|st| {
        // When invoked inside a C callee pushed onto `module_stack`, inspect the caller frame first.
        let iter = if st.module_stack.len() >= 2 {
            st.module_stack
                .get(..st.module_stack.len() - 1)
                .unwrap_or(&[])
        } else {
            st.module_stack.as_slice()
        };
        for f in iter.iter().rev() {
            if prog_name.is_empty() && !f.module_name.is_empty() {
                prog_name.clone_from(&f.module_name);
            }
            if f.line > 0 {
                line_no = i32::try_from(f.line).unwrap_or(0);
                break;
            }
        }
    });
    if prog_name.is_empty()
        && let Some(m12_id) = current_m12_module_id()
    {
        prog_name = m12_id;
    }
    if line_no == 0 {
        let last_loc = with_global_runtime(|rt| rt.exceptions().exception_location().to_owned());
        if !last_loc.is_empty() {
            let mut parts = last_loc.split(';');
            let p0 = parts.next().unwrap_or("");
            if prog_name.is_empty() {
                p0.trim().clone_into(&mut prog_name);
            }
            if let Some(p2) = parts.nth(1) {
                line_no = p2.trim().parse::<i32>().unwrap_or(0);
            }
        }
    }
    if !prog_out.is_null() {
        let bytes = prog_name.as_bytes();
        let copy_n = bytes.len().min(31);
        // SAFETY: Caller guarantees non-null `prog_out` buffer.
        unsafe {
            if copy_n > 0 {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), prog_out.cast::<u8>(), copy_n);
            }
            *prog_out.add(copy_n) = 0;
        }
    }
    if !line_out.is_null() {
        // SAFETY: Validated non-null `line_out`.
        unsafe {
            *line_out = line_no;
        }
    }
    line_no
}

/// Returns the `COB_TYPE_*` code of 1-based parameter `num`, or `-1` if out of range (`cob_get_param_type`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_param_type` C-ABI symbol."
)]
pub extern "C" fn cob_get_param_type(num: i32) -> i32 {
    inspect_active_param(num).map_or(-1, |(_, _, attr, _)| {
        if attr.field_type == COB_TYPE_NUMERIC_BINARY && (attr.flags & COB_FLAG_REAL_BINARY) != 0 {
            i32::from(COB_TYPE_NUMERIC_COMP5)
        } else {
            i32::from(attr.field_type)
        }
    })
}

/// Returns the decimal digit count of 1-based parameter `num`, or `-1` (`cob_get_param_digits`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_param_digits` C-ABI symbol."
)]
pub extern "C" fn cob_get_param_digits(num: i32) -> i32 {
    inspect_active_param(num).map_or(-1, |(_, _, attr, _)| i32::from(attr.digits))
}

/// Returns the decimal scale of 1-based parameter `num`, or `0` (`cob_get_param_scale`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_param_scale` C-ABI symbol."
)]
pub extern "C" fn cob_get_param_scale(num: i32) -> i32 {
    inspect_active_param(num).map_or(0, |(_, _, attr, _)| i32::from(attr.scale))
}

/// Returns the byte length of 1-based parameter `num`, or `-1` (`cob_get_param_size`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_param_size` C-ABI symbol."
)]
pub extern "C" fn cob_get_param_size(num: i32) -> i32 {
    inspect_active_param(num).map_or(-1, |(_, sz, _, _)| i32::try_from(sz).unwrap_or(0))
}

/// Returns `1` if 1-based parameter `num` is signed, `0` if unsigned, or `-1` (`cob_get_param_sign`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_param_sign` C-ABI symbol."
)]
pub extern "C" fn cob_get_param_sign(num: i32) -> i32 {
    inspect_active_param(num).map_or(-1, |(_, _, attr, _)| {
        i32::from((attr.flags & COB_FLAG_HAVE_SIGN) != 0)
    })
}

/// Returns the constant/passing mode (`0`=REF, `1`=LITERAL, `2`=BY VALUE, `3`=BY CONTENT) of parameter `num`.
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_param_constant` C-ABI symbol."
)]
pub extern "C" fn cob_get_param_constant(num: i32) -> i32 {
    inspect_active_param(num).map_or(-1, |(_, _, _, ck)| i32::from(ck & 0x03))
}

/// Returns `1` if 1-based parameter `num` is `JUSTIFIED RIGHT`, `0` otherwise (`cob_get_param_right`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_param_right` C-ABI symbol."
)]
pub extern "C" fn cob_get_param_right(num: i32) -> i32 {
    inspect_active_param(num).map_or(-1, |(_, _, attr, _)| {
        i32::from((attr.flags & COB_FLAG_JUSTIFIED) != 0)
    })
}

/// Decodes the unscaled 64-bit integer value of 1-based numeric parameter `num` (`cob_get_s64_param`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_s64_param` C-ABI symbol."
)]
pub extern "C" fn cob_get_s64_param(num: i32) -> i64 {
    let Some((ptr, sz, attr, _)) = inspect_active_param(num) else {
        return 0;
    };
    if ptr == 0 || sz == 0 {
        return 0;
    }
    // SAFETY: `ptr` points to caller parameter storage of `sz` bytes.
    let bytes = unsafe { core::slice::from_raw_parts(ptr as *const u8, sz) };
    let field_desc = cob_attr_to_move_desc(sz, attr);
    let Ok(decoded_val) = decode_numeric_field(bytes, &field_desc) else {
        return 0;
    };
    let v128 = decoded_val.mantissa().to_i128().unwrap_or(0);
    i64::try_from(v128.clamp(i128::from(i64::MIN), i128::from(i64::MAX))).unwrap_or(0)
}

/// Emits a `libcob:` runtime warning line prefixed with active `<file>:<line>` when warnings are enabled.
///
/// # Arguments
///
/// * `body` - Warning message body following `warning: `.
fn emit_c_api_runtime_warning(body: &str) {
    if crate::rt_pal::rt_env_is_set("COB_DISABLE_WARNINGS") {
        return;
    }
    if let Some(loc) = current_runtime_file_line() {
        let _ignored = writeln!(HostStderrWriter, "libcob: {loc}: warning: {body}");
    } else {
        let _ignored = writeln!(HostStderrWriter, "libcob: warning: {body}");
    }
    let _ignored = HostStderrWriter.flush();
}

/// Stores unscaled 64-bit integer `val` into 1-based writable numeric parameter `num` (`cob_put_s64_param`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
/// * `val` - Unscaled signed 64-bit integer to store.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_put_s64_param` C-ABI symbol."
)]
pub extern "C" fn cob_put_s64_param(num: i32, val: i64) -> i32 {
    let nargs = coblang_rt_current_narg();
    let Some((ptr, sz, attr, ck)) = inspect_active_param(num) else {
        emit_c_api_runtime_warning(&format!(
            "cob_put_s64_param: parameter {num} is not within range of {nargs}"
        ));
        return -1;
    };
    let is_const_literal = (ck & 0x04) != 0 || ck == 1;
    if is_const_literal {
        emit_c_api_runtime_warning(&format!(
            "cob_put_s64_param: attempt to over-write constant parameter {num} with '{val}'"
        ));
        return -1;
    }
    if ptr == 0
        || sz == 0
        || !(is_numeric_cob_type(attr.field_type) || attr.field_type == COB_TYPE_NUMERIC_EDITED)
    {
        return -1;
    }
    let scale = coblang_common::ScaleFactor::try_new(attr.scale.clamp(-38, 38))
        .unwrap_or(coblang_common::ScaleFactor::ZERO);
    let scaled_val = FixedDecimal::from_i128_scaled(i128::from(val), scale);
    // SAFETY: Non-literal `ptr` (`BY REFERENCE` or temporary `BY CONTENT`/`BY VALUE` copy) with `sz > 0`.
    let dst = unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, sz) };
    if attr.field_type == COB_TYPE_NUMERIC_EDITED {
        store_numeric_edited_in_place(dst, &scaled_val, attr);
        return 0;
    }
    let field_desc = cob_attr_to_move_desc(sz, attr);
    let _ignored = store_decimal_to_field(
        &scaled_val,
        dst,
        &field_desc,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    );
    0
}

/// Formats `scaled_val` into an existing `COB_TYPE_NUMERIC_EDITED` buffer `dst` in place,
/// preserving decimal-point alignment, zero suppression, and sign placement.
///
/// # Arguments
///
/// * `dst` - Mutable destination `COB_TYPE_NUMERIC_EDITED` bytes.
/// * `scaled_val` - Source [`FixedDecimal`] value.
/// * `attr` - [`CobFieldAttr`] carrying `digits`, `scale`, and sign flags.
fn store_numeric_edited_in_place(dst: &mut [u8], scaled_val: &FixedDecimal, attr: CobFieldAttr) {
    let target_scale = attr.scale.clamp(0, 38);
    let rescaled = scaled_val
        .rescale(target_scale, RoundingMode::Truncation)
        .map_or(*scaled_val, |(d, _)| d);
    let raw_mant = rescaled.mantissa().to_i128().unwrap_or(0);
    let is_neg = raw_mant < 0;
    let abs_u = raw_mant.unsigned_abs();
    let frac_n = usize::try_from(target_scale).unwrap_or(0);
    let total_digits = usize::from(attr.digits).max(frac_n.saturating_add(1));
    let int_digits_n = total_digits.saturating_sub(frac_n).max(1);
    let mut digits_str = format!("{abs_u:0>total_digits$}");
    if digits_str.len() > total_digits {
        let drop_n = digits_str.len() - total_digits;
        digits_str = digits_str.split_off(drop_n);
    }
    let (int_part, frac_part) = digits_str.split_at(int_digits_n.min(digits_str.len()));

    let has_sign = (attr.flags & COB_FLAG_HAVE_SIGN) != 0;
    let sign_leading = (attr.flags & COB_FLAG_SIGN_LEADING) != 0;
    let sep_idx = dst.iter().position(|&b| b == b'.' || b == b',');
    let trail_sign = has_sign
        && !sign_leading
        && (matches!(dst.last(), Some(b'-' | b'+'))
            || dst.len() > total_digits.saturating_add(usize::from(sep_idx.is_some())));
    let lead_sign = has_sign
        && sign_leading
        && (matches!(dst.first(), Some(b'-' | b'+'))
            || dst.len() > total_digits.saturating_add(usize::from(sep_idx.is_some())));

    let work_start = usize::from(lead_sign);
    let work_end = dst.len().saturating_sub(usize::from(trail_sign));
    let int_end = sep_idx.unwrap_or(work_end).min(work_end);
    let slen = int_end.saturating_sub(work_start);
    let ib = int_part.as_bytes();
    let mut seen_nonzero = false;
    for (idx, slot) in dst.iter_mut().take(int_end).skip(work_start).enumerate() {
        let from_right = slen - 1 - idx;
        let dig = ib
            .len()
            .checked_sub(from_right.saturating_add(1))
            .and_then(|pos| ib.get(pos).copied())
            .unwrap_or(b'0');
        if dig != b'0' {
            seen_nonzero = true;
        }
        *slot = if seen_nonzero || idx + 1 == slen {
            dig
        } else {
            b' '
        };
    }
    if let Some(sp) = sep_idx {
        let fb = frac_part.as_bytes();
        for (idx, slot) in dst
            .iter_mut()
            .take(work_end)
            .skip(sp.saturating_add(1))
            .enumerate()
        {
            *slot = fb.get(idx).copied().unwrap_or(b'0');
        }
    }
    for first in dst.iter_mut().take(usize::from(lead_sign)) {
        *first = if is_neg {
            b'-'
        } else if *first == b'+' {
            b'+'
        } else {
            b' '
        };
    }
    for last in dst.iter_mut().rev().take(usize::from(trail_sign)) {
        *last = if is_neg {
            b'-'
        } else if *last == b'+' {
            b'+'
        } else {
            b' '
        };
    }
}

/// Reads alphanumeric parameter `num` into `charbuf[..len]` (or allocates via [`cob_malloc`] when `charbuf` is null).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
/// * `charbuf` - Optional destination buffer, or null to allocate via `cob_malloc`.
/// * `len` - Byte capacity of `charbuf` when non-null.
///
/// # Safety
///
/// When non-null and `len > 0`, `charbuf` must point to `len` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_picx_param` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_picx_param(
    num: i32,
    charbuf: *mut c_void,
    len: usize,
) -> *mut c_char {
    let Some((ptr, sz, _, _)) = inspect_active_param(num) else {
        return core::ptr::null_mut();
    };
    if charbuf.is_null() {
        let probe = cob_malloc(sz.saturating_add(1)).cast::<u8>();
        if probe.is_null() {
            return core::ptr::null_mut();
        }
        let raw = if ptr == 0 || sz == 0 {
            &[][..]
        } else {
            // SAFETY: Validated non-null `ptr` and `sz > 0`.
            unsafe { core::slice::from_raw_parts(ptr as *const u8, sz) }
        };
        let trimmed_len = raw
            .iter()
            .rposition(|&b| b != b' ' && b != 0)
            .map_or(0, |idx| idx + 1);
        let trimmed = raw.get(..trimmed_len).unwrap_or(&[]);
        // SAFETY: `probe` has `sz + 1 >= trimmed.len() + 1` zero-initialized writable bytes.
        unsafe {
            if !trimmed.is_empty() {
                core::ptr::copy_nonoverlapping(trimmed.as_ptr(), probe, trimmed.len());
            }
            *probe.add(trimmed.len()) = 0;
        }
        return probe.cast::<c_char>();
    }
    let raw = if ptr == 0 || sz == 0 {
        &[][..]
    } else {
        // SAFETY: Validated non-null `ptr` and `sz > 0`.
        unsafe { core::slice::from_raw_parts(ptr as *const u8, sz) }
    };
    let trimmed_len = raw
        .iter()
        .rposition(|&b| b != b' ' && b != 0)
        .map_or(0, |idx| idx + 1);
    let trimmed = raw.get(..trimmed_len).unwrap_or(&[]);
    if len > 0 {
        let copy_n = trimmed.len().min(len.saturating_sub(1));
        // SAFETY: Caller guarantees `charbuf` has `len` writable bytes.
        unsafe {
            let dst = charbuf.cast::<u8>();
            if copy_n > 0 {
                core::ptr::copy_nonoverlapping(trimmed.as_ptr(), dst, copy_n);
            }
            *dst.add(copy_n) = 0;
        }
    }
    charbuf.cast::<c_char>()
}

/// Space-pads C string `str_ptr` into 1-based writable alphanumeric parameter `num` (`cob_put_picx_param`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
/// * `str_ptr` - NUL-terminated source C string.
///
/// # Safety
///
/// Non-null `str_ptr` must be NUL-terminated.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_put_picx_param` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_put_picx_param(num: i32, str_ptr: *const c_char) {
    if str_ptr.is_null() {
        return;
    }
    // SAFETY: Validated non-null `str_ptr`.
    let src = unsafe { CStr::from_ptr(str_ptr).to_bytes() };
    let nargs = coblang_rt_current_narg();
    let Some((data_addr, sz, attr, ck)) = inspect_active_param(num) else {
        emit_c_api_runtime_warning(&format!(
            "cob_put_picx_param: parameter {num} is not within range of {nargs}"
        ));
        return;
    };
    if (ck & 0x04) != 0 || ck == 1 {
        let preview = String::from_utf8_lossy(src);
        emit_c_api_runtime_warning(&format!(
            "cob_put_picx_param: attempt to over-write constant parameter {num} with '{preview}'"
        ));
        return;
    }
    if data_addr == 0 || sz == 0 {
        return;
    }
    // SAFETY: `ck == 0` (`BY REFERENCE`), non-null `data_addr`, and `sz > 0`.
    let dst = unsafe { core::slice::from_raw_parts_mut(data_addr as *mut u8, sz) };
    dst.fill(b' ');
    let copy_n = src.len().min(sz);
    if (attr.flags & COB_FLAG_JUSTIFIED) != 0 && src.len() < sz {
        let start = sz - copy_n;
        for (d, &s) in dst.iter_mut().skip(start).zip(src.iter()) {
            *d = s;
        }
    } else {
        for (d, &s) in dst.iter_mut().zip(src.iter()) {
            *d = s;
        }
    }
}

/// Copies group parameter `num` into `buf[..len]` (or allocates via [`cob_malloc`] when `buf` is null).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
/// * `buf` - Optional destination buffer, or null.
/// * `len` - Byte capacity of `buf` when non-null.
///
/// # Safety
///
/// When non-null and `len > 0`, `buf` must point to `len` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_grp_param` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_grp_param(num: i32, buf: *mut c_void, len: usize) -> *mut c_void {
    let Some((ptr, sz, _, _)) = inspect_active_param(num) else {
        return core::ptr::null_mut();
    };
    if ptr == 0 {
        return core::ptr::null_mut();
    }
    if buf.is_null() {
        let out = cob_malloc(sz.saturating_add(1)).cast::<u8>();
        if out.is_null() {
            return core::ptr::null_mut();
        }
        // SAFETY: Validated non-null `ptr` with `sz` bytes; `cob_malloc` succeeded.
        let raw = unsafe { core::slice::from_raw_parts(ptr as *const u8, sz) };
        // SAFETY: `cob_malloc` returned `sz + 1` zero-initialized bytes.
        unsafe {
            if sz > 0 {
                core::ptr::copy_nonoverlapping(raw.as_ptr(), out, sz);
            }
            *out.add(sz) = 0;
        }
        return out.cast::<c_void>();
    }
    // SAFETY: Validated non-null `ptr` with `sz` bytes.
    let raw = unsafe { core::slice::from_raw_parts(ptr as *const u8, sz) };
    let copy_n = sz.min(len);
    if copy_n > 0 {
        // SAFETY: Caller guarantees `buf` holds `len` writable bytes.
        unsafe {
            core::ptr::copy_nonoverlapping(raw.as_ptr(), buf.cast::<u8>(), copy_n);
        }
    }
    buf
}

/// Copies `buf[..len]` into writable group parameter `num` (`cob_put_grp_param`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
/// * `buf` - Source byte buffer.
/// * `len` - Byte length of `buf`.
///
/// # Safety
///
/// When non-null and `len > 0`, `buf` must point to `len` readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_put_grp_param` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_put_grp_param(num: i32, buf: *const c_void, len: usize) {
    if buf.is_null() {
        return;
    }
    let Some((ptr, sz, _, ck)) = inspect_active_param(num) else {
        return;
    };
    if (ck & 0x04) != 0 || ck == 1 || ptr == 0 || sz == 0 {
        return;
    }
    // SAFETY: Validated non-null `buf` and writable `ptr[..sz]`.
    let src = unsafe { core::slice::from_raw_parts(buf.cast::<u8>(), len) };
    // SAFETY: `ck == 0` (`BY REFERENCE`), non-null `ptr`, and `sz > 0`.
    let dst = unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, sz) };
    dst.fill(b' ');
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d = s;
    }
}

/// Materializes and returns a `*mut CobField` descriptor for 1-based parameter `num` (`cob_get_param_field`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
/// * `caller_name` - Nullable C routine name for diagnostics.
///
/// # Safety
///
/// Safe for any `num`; non-null `caller_name` must be NUL-terminated.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_param_field` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_param_field(
    num: i32,
    caller_name: *const c_char,
) -> *mut CobField {
    _ = caller_name;
    let Some((ptr, sz, attr, ck)) = inspect_active_param(num) else {
        return core::ptr::null_mut();
    };
    let mut boxed_attr = Box::new(attr);
    if boxed_attr.field_type == COB_TYPE_NUMERIC_BINARY
        && (boxed_attr.flags & COB_FLAG_REAL_BINARY) != 0
    {
        boxed_attr.field_type = COB_TYPE_NUMERIC_COMP5;
    }
    let attr_raw = Box::into_raw(boxed_attr);
    let fld_raw = Box::into_raw(Box::new(CobField {
        size: sz,
        data: ptr as *mut u8,
        attr: attr_raw.cast_const(),
    }));
    with_c_abi_state(|st| {
        st.pinned_param_fields
            .push((attr_raw as usize, fld_raw as usize, ck));
    });
    fld_raw
}

/// Returns the `COB_TYPE_*` tag of `f`, or `-1` if null (`cob_get_field_type`).
///
/// # Arguments
///
/// * `f` - Candidate [`CobField`] pointer.
///
/// # Safety
///
/// Non-null `f` must point to a valid [`CobField`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_field_type` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_field_type(f: *const CobField) -> i32 {
    if f.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `f`.
    let fld = unsafe { &*f };
    if fld.attr.is_null() {
        i32::from(COB_TYPE_ALPHANUMERIC)
    } else {
        // SAFETY: Validated non-null `fld.attr`.
        i32::from(unsafe { (*fld.attr).field_type })
    }
}

/// Returns the decimal digit count of `f`, or `-1` if null (`cob_get_field_digits`).
///
/// # Arguments
///
/// * `f` - Candidate [`CobField`] pointer.
///
/// # Safety
///
/// Non-null `f` must point to a valid [`CobField`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_field_digits` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_field_digits(f: *const CobField) -> i32 {
    if f.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `f`.
    let fld = unsafe { &*f };
    if fld.attr.is_null() {
        0
    } else {
        // SAFETY: Validated non-null `fld.attr`.
        i32::from(unsafe { (*fld.attr).digits })
    }
}

/// Returns the signed decimal scale of `f`, or `0` (`cob_get_field_scale`).
///
/// # Arguments
///
/// * `f` - Candidate [`CobField`] pointer.
///
/// # Safety
///
/// Non-null `f` must point to a valid [`CobField`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_field_scale` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_field_scale(f: *const CobField) -> i32 {
    if f.is_null() {
        return 0;
    }
    // SAFETY: Validated non-null `f`.
    let fld = unsafe { &*f };
    if fld.attr.is_null() {
        0
    } else {
        // SAFETY: Validated non-null `fld.attr`.
        i32::from(unsafe { (*fld.attr).scale })
    }
}

/// Returns the byte length of `f`, or `-1` if null (`cob_get_field_size`).
///
/// # Arguments
///
/// * `f` - Candidate [`CobField`] pointer.
///
/// # Safety
///
/// Non-null `f` must point to a valid [`CobField`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_field_size` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_field_size(f: *const CobField) -> i32 {
    if f.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `f`.
    i32::try_from(unsafe { (*f).size }).unwrap_or(0)
}

/// Returns `1` if `f` is signed, `0` if unsigned, or `-1` if null (`cob_get_field_sign`).
///
/// # Arguments
///
/// * `f` - Candidate [`CobField`] pointer.
///
/// # Safety
///
/// Non-null `f` must point to a valid [`CobField`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_field_sign` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_field_sign(f: *const CobField) -> i32 {
    if f.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `f`.
    let fld = unsafe { &*f };
    if fld.attr.is_null() {
        0
    } else {
        // SAFETY: Validated non-null `fld.attr`.
        i32::from(unsafe { ((*fld.attr).flags & COB_FLAG_HAVE_SIGN) != 0 })
    }
}

/// Checks whether a pinned [`CobField`] descriptor originated from a read-only literal.
///
/// # Arguments
///
/// * `f` - Candidate [`CobField`] pointer.
#[must_use]
fn is_pinned_field_readonly_literal(f: *const CobField) -> bool {
    let addr = f as usize;
    with_c_abi_state(|st| {
        st.pinned_param_fields
            .iter()
            .find(|&&(_, fld_addr, _)| fld_addr == addr)
            .is_some_and(|&(_, _, ck)| (ck & 0x04) != 0 || ck == 1)
    })
}

/// Returns the constant/passing mode associated with `f` (`0` when writable) (`cob_get_field_constant`).
///
/// # Arguments
///
/// * `f` - Candidate [`CobField`] pointer.
///
/// # Safety
///
/// Non-null `f` must point to a valid [`CobField`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_field_constant` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_field_constant(f: *const CobField) -> i32 {
    if f.is_null() {
        return -1;
    }
    let addr = f as usize;
    with_c_abi_state(|st| {
        st.pinned_param_fields
            .iter()
            .find(|&&(_, fld_addr, _)| fld_addr == addr)
            .map_or(0, |&(_, _, ck)| i32::from(ck & 0x03))
    })
}

/// Formats `f` as a printable string into `buffer[..size]` (`cob_get_field_str`).
///
/// # Arguments
///
/// * `f` - Source [`CobField`] pointer.
/// * `buffer` - Destination C string buffer.
/// * `size` - Capacity of `buffer` in bytes (including trailing NUL).
///
/// # Safety
///
/// Non-null `f` must point to a valid [`CobField`]; non-null `buffer` with `size > 0` must hold `size` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_field_str` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_field_str(
    f: *const CobField,
    buffer: *mut c_char,
    size: usize,
) -> *const c_char {
    if f.is_null() || buffer.is_null() || size == 0 {
        return core::ptr::null();
    }
    // SAFETY: Validated non-null `f`.
    let rendered = unsafe { render_cob_field_string(&*f) };
    let bytes = rendered.as_bytes();
    let copy_n = bytes.len().min(size.saturating_sub(1));
    // SAFETY: Validated non-null `buffer` and `size > 0`.
    unsafe {
        let dst = buffer.cast::<u8>();
        if copy_n > 0 {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, copy_n);
        }
        *dst.add(copy_n) = 0;
    }
    buffer.cast_const()
}

/// Formats `f` into an internal runtime-owned NUL-terminated buffer (`cob_get_field_str_buffered`).
///
/// # Arguments
///
/// * `f` - Source [`CobField`] pointer.
///
/// # Safety
///
/// Non-null `f` must point to a valid [`CobField`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_field_str_buffered` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_field_str_buffered(f: *const CobField) -> *const c_char {
    if f.is_null() {
        return core::ptr::null();
    }
    // SAFETY: Validated non-null `f`.
    let rendered = unsafe { render_cob_field_string(&*f) };
    let clean: Vec<u8> = rendered
        .into_bytes()
        .into_iter()
        .filter(|&b| b != 0)
        .collect();
    let cstr = CString::new(clean).unwrap_or_default();
    with_c_abi_state(|st| {
        st.pinned_c_strings.push(cstr);
        st.pinned_c_strings
            .last()
            .map_or(core::ptr::null(), |s| s.as_ptr())
    })
}

/// Renders `fld` to a human-readable string (`cob_get_field_str*` helper).
///
/// # Arguments
///
/// * `fld` - Validated [`CobField`] reference.
///
/// # Safety
///
/// `fld.data` must be readable for `fld.size` bytes when `fld.size > 0`.
#[expect(
    unsafe_code,
    reason = "Formats validated `CobField` slice via `coblang-pic`."
)]
unsafe fn render_cob_field_string(fld: &CobField) -> String {
    if fld.data.is_null() || fld.size == 0 {
        return String::new();
    }
    // SAFETY: Caller guarantees `fld.data[..fld.size]` is readable.
    let bytes = unsafe { core::slice::from_raw_parts(fld.data, fld.size) };
    let attr = if fld.attr.is_null() {
        CobFieldAttr::default_alphanumeric()
    } else {
        // SAFETY: Non-null `fld.attr`.
        unsafe { *fld.attr }
    };
    if attr.field_type == COB_TYPE_GROUP
        || attr.field_type == COB_TYPE_ALPHANUMERIC
        || attr.field_type == COB_TYPE_NUMERIC_EDITED
    {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let desc = cob_attr_to_move_desc(fld.size, attr);
    format_field_for_display(bytes, &desc).map_or_else(
        |_| String::from_utf8_lossy(bytes).trim().to_owned(),
        |v| String::from_utf8_lossy(&v).trim().to_owned(),
    )
}

/// Stores C string `str_ptr` into writable field `f` (`cob_put_field_str`).
///
/// # Arguments
///
/// * `f` - Destination [`CobField`] pointer.
/// * `str_ptr` - Source NUL-terminated C string pointer.
///
/// # Safety
///
/// Non-null `f` and `str_ptr` must be valid.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_put_field_str` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_put_field_str(f: *const CobField, str_ptr: *const c_char) -> i32 {
    if f.is_null() || str_ptr.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `str_ptr`.
    let src_bytes = unsafe { CStr::from_ptr(str_ptr).to_bytes() };
    if is_pinned_field_readonly_literal(f) {
        let preview = String::from_utf8_lossy(src_bytes);
        emit_c_api_runtime_warning(&format!(
            "cob_put_field_str: attempt to over-write constant field with '{preview}'"
        ));
        return -1;
    }
    // SAFETY: Validated non-null `f`.
    let fld = unsafe { &*f };
    if fld.data.is_null() || fld.size == 0 {
        return -1;
    }
    let attr = if fld.attr.is_null() {
        CobFieldAttr::default_alphanumeric()
    } else {
        // SAFETY: Non-null `fld.attr`.
        unsafe { *fld.attr }
    };
    if is_numeric_cob_type(attr.field_type) || attr.field_type == COB_TYPE_NUMERIC_EDITED {
        let s = String::from_utf8_lossy(src_bytes);
        let Ok(parsed_val) = FixedDecimal::parse_str(s.trim()) else {
            return -1;
        };
        // SAFETY: Writable `fld.data[..fld.size]`.
        let dst = unsafe { core::slice::from_raw_parts_mut(fld.data, fld.size) };
        if attr.field_type == COB_TYPE_NUMERIC_EDITED {
            store_numeric_edited_in_place(dst, &parsed_val, attr);
            return 0;
        }
        let field_desc = cob_attr_to_move_desc(fld.size, attr);
        let _ignored = store_decimal_to_field(
            &parsed_val,
            dst,
            &field_desc,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
        );
        return 0;
    }
    let src_attr = CobFieldAttr::default_alphanumeric();
    let mut buf_copy = src_bytes.to_vec();
    let src_fld = CobField {
        size: buf_copy.len(),
        data: buf_copy.as_mut_ptr(),
        attr: &raw const src_attr,
    };
    // SAFETY: `src_fld` and `f` are valid `CobField` descriptors.
    unsafe {
        cob_move(&raw const src_fld, f.cast_mut());
    }
    _ = DigitCount::ONE;
    0
}

/// Registers live data-item symbol metadata decoded from `wire_ptr[..wire_len]` and `addr_table[..addr_count]`.
///
/// # Arguments
///
/// * `wire_ptr` - UTF-8 newline-delimited wire table pointer.
/// * `wire_len` - Byte length of `wire_ptr`.
/// * `addr_table` - Live pointer array matching wire `addr_idx` / `anylen_idx` slots.
/// * `addr_count` - Number of `usize` entries in `addr_table`.
///
/// # Safety
///
/// `wire_ptr[..wire_len]` and non-null `addr_table[..addr_count]` must be readable.
#[expect(
    unsafe_code,
    reason = "Decodes compiler-emitted live symbol registration packet."
)]
unsafe fn register_module_symbol_wire(
    wire_ptr: *const u8,
    wire_len: usize,
    addr_table: *const u64,
    addr_count: usize,
) {
    // SAFETY: Caller (`-8` selector) validated non-null `wire_ptr` and `wire_len > 0`.
    let decoded_wire =
        String::from_utf8_lossy(unsafe { core::slice::from_raw_parts(wire_ptr, wire_len) });
    let addrs: &[u64] = if addr_table.is_null() || addr_count == 0 {
        &[]
    } else {
        // SAFETY: Caller guarantees `addr_table[..addr_count]` is readable.
        unsafe { core::slice::from_raw_parts(addr_table, addr_count) }
    };
    let mut lines = decoded_wire.lines();
    let mod_header = lines.next().unwrap_or("");
    let mod_key = mod_header.trim().to_ascii_uppercase();
    if mod_key.is_empty() {
        return;
    }
    let mut entries = Vec::new();
    for line in lines {
        let cols: Vec<&str> = line.split('\t').collect();
        let &[
            c_name,
            c_anc,
            c_root,
            c_addr_idx,
            c_off,
            c_elem,
            c_anylen,
            c_occ,
            col_ftype,
            c_dg,
            c_sc,
            col_flags,
            ..,
        ] = cols.as_slice()
        else {
            continue;
        };
        let name = c_name.trim().to_ascii_uppercase();
        let ancestors: Vec<String> = c_anc
            .split(',')
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_uppercase)
            .collect();
        let root_kind = c_root.parse::<u8>().unwrap_or(0);
        let addr_idx = c_addr_idx.parse::<usize>().unwrap_or(usize::MAX);
        let base_addr = addrs
            .get(addr_idx)
            .copied()
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(0);
        let byte_offset = c_off.parse::<usize>().unwrap_or(0);
        let elem_len = c_elem.parse::<usize>().unwrap_or(0);
        let anylen_addr = c_anylen
            .parse::<isize>()
            .ok()
            .and_then(|i| usize::try_from(i).ok())
            .and_then(|u| addrs.get(u).copied())
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(0);
        let occurs: Vec<(usize, usize)> = c_occ
            .split(',')
            .filter(|s| !s.is_empty())
            .filter_map(|pair| {
                let (m_s, st_s) = pair.split_once(':')?;
                Some((m_s.parse().ok()?, st_s.parse().ok()?))
            })
            .collect();
        let field_type = col_ftype.parse::<u8>().unwrap_or(COB_TYPE_ALPHANUMERIC);
        let digits = c_dg.parse::<u8>().unwrap_or(0);
        let scale = c_sc.parse::<i16>().unwrap_or(0);
        let flags = col_flags.parse::<u8>().unwrap_or(0);
        entries.push(LiveSymbolEntry {
            name,
            ancestors,
            root_kind,
            base_addr,
            byte_offset,
            elem_len,
            anylen_addr,
            occurs,
            attr_meta: (field_type, digits, scale, flags),
        });
    }
    with_c_abi_state(|st| {
        st.registered_symbols.insert(mod_key, entries);
    });
}

/// Resolves the default COBOL module name for `cob_get_field_value` when `mod_name` is null/empty.
///
/// # Arguments
///
/// * `explicit_mod` - Caller-supplied module filter string (empty when `NULL`).
#[must_use]
fn resolve_target_symbol_module_name(explicit_mod: &str) -> String {
    let trimmed = explicit_mod.trim();
    if !trimmed.is_empty() {
        return trimmed.to_ascii_uppercase();
    }
    with_c_abi_state(|st| {
        let iter = if st.module_stack.len() >= 2 {
            st.module_stack
                .get(..st.module_stack.len() - 1)
                .unwrap_or(&[])
        } else {
            st.module_stack.as_slice()
        };
        for f in iter.iter().rev() {
            let cand = f.module_name.trim().to_ascii_uppercase();
            if !cand.is_empty() && st.registered_symbols.contains_key(&cand) {
                return cand;
            }
        }
        current_m12_module_id().map_or_else(String::new, |m| m.trim().to_ascii_uppercase())
    })
}

/// Splits `expr` into `(head_qualifier_text, paren_groups)` (`"DATA-ADDRESS (SUB) (5:)"`).
///
/// # Arguments
///
/// * `expr` - Raw symbolic COBOL expression text.
#[must_use]
fn split_symbolic_expr_groups(expr: &str) -> Option<(String, Vec<String>)> {
    let mut head = String::new();
    let mut groups = Vec::new();
    let mut depth = 0_usize;
    let mut cur_grp = String::new();
    for ch in expr.trim().chars() {
        if ch == '(' {
            if depth > 0 {
                return None;
            }
            depth = 1;
            cur_grp.clear();
        } else if ch == ')' {
            if depth != 1 {
                return None;
            }
            depth = 0;
            groups.push(cur_grp.trim().to_owned());
        } else if depth == 1 {
            cur_grp.push(ch);
        } else if groups.is_empty() {
            head.push(ch);
        } else if !ch.is_ascii_whitespace() {
            return None;
        }
    }
    if depth != 0 {
        return None;
    }
    Some((head.trim().to_owned(), groups))
}

/// Evaluates an unsubscripted numeric symbol or integer literal `token` in `entries` as a 1-based `usize` subscript.
///
/// # Arguments
///
/// * `token` - Subscript or refmod token (`"4"` or `"SUB"`).
/// * `entries` - Live symbol entries of the target module.
#[must_use]
fn eval_symbol_subscript_token(token: &str, entries: &[LiveSymbolEntry]) -> Option<usize> {
    let t = token.trim();
    if let Ok(lit) = t.parse::<usize>() {
        return (lit >= 1).then_some(lit);
    }
    let want = t.to_ascii_uppercase();
    let ent = entries
        .iter()
        .find(|e| e.name == want && e.occurs.is_empty())?;
    let root_ptr = resolve_live_symbol_root_addr(ent)?;
    let addr = root_ptr.saturating_add(ent.byte_offset);
    let sz = ent.elem_len;
    if sz == 0 {
        return None;
    }
    #[expect(
        unsafe_code,
        reason = "Reads validated live scalar subscript variable in COBOL storage."
    )]
    // SAFETY: `addr` points to registered COBOL storage of `sz` bytes.
    let raw = unsafe { core::slice::from_raw_parts(addr as *const u8, sz) };
    let (ft, dg, sc, fl) = ent.attr_meta;
    let ent_attr = CobFieldAttr {
        field_type: ft,
        digits: dg,
        scale: sc,
        flags: fl,
        pic_ptr: core::ptr::null(),
    };
    let move_desc = cob_attr_to_move_desc(sz, ent_attr);
    let parsed_dec = decode_numeric_field(raw, &move_desc).ok()?;
    let iv = parsed_dec.mantissa().to_i128().unwrap_or(0);
    usize::try_from(iv).ok().filter(|&v| v >= 1)
}

/// Resolves the live base pointer of `ent` (`static` vs `LINKAGE`/`EXTERNAL` pointer slot).
///
/// # Arguments
///
/// * `ent` - Registered [`LiveSymbolEntry`].
#[must_use]
fn resolve_live_symbol_root_addr(ent: &LiveSymbolEntry) -> Option<usize> {
    if ent.base_addr == 0 {
        return None;
    }
    if ent.root_kind == 0 {
        Some(ent.base_addr)
    } else {
        let ptr_sz = size_of::<usize>();
        if !ent.base_addr.is_multiple_of(ptr_sz) {
            return None;
        }
        #[cfg(target_arch = "wasm32")]
        if ent.base_addr.saturating_add(ptr_sz)
            > core::arch::wasm32::memory_size(0).saturating_mul(65_536)
        {
            return None;
        }
        #[cfg(target_arch = "wasm64")]
        if ent.base_addr.saturating_add(ptr_sz)
            > core::arch::wasm64::memory_size(0).saturating_mul(65_536)
        {
            return None;
        }
        #[expect(
            unsafe_code,
            reason = "Dereferences aligned, bounds-checked `LINKAGE`/`EXTERNAL` pointer slot."
        )]
        // SAFETY: `ent.base_addr` points to an aligned compiler-emitted pointer global within linear memory.
        let p = unsafe { *(ent.base_addr as *const usize) };
        (p != 0).then_some(p)
    }
}

/// Reverse-resolves `(addr, len)` in `registered_symbols` to the elementary field's COBOL name (`0030`).
///
/// # Arguments
///
/// * `addr` - Live byte address of the field.
/// * `len` - Byte length of the field.
#[must_use]
pub fn lookup_live_symbol_name_by_addr(addr: usize, len: usize) -> Option<String> {
    if addr == 0 || len == 0 {
        return None;
    }
    let active_mod = current_m12_module_id().map(|s| s.to_ascii_uppercase());
    with_c_abi_state(|st| {
        let search_entries = |entries: &[LiveSymbolEntry]| -> Option<String> {
            entries
                .iter()
                .rfind(|e| {
                    e.name != "FILLER"
                        && e.elem_len == len
                        && resolve_live_symbol_root_addr(e)
                            .is_some_and(|r| r.saturating_add(e.byte_offset) == addr)
                })
                .map(|e| e.name.clone())
        };
        if let Some(mk) = active_mod.as_deref()
            && let Some(entries) = st.registered_symbols.get(mk)
            && let Some(found) = search_entries(entries)
        {
            return Some(found);
        }
        st.registered_symbols
            .values()
            .find_map(|entries| search_entries(entries))
    })
}

/// Resolves `raw_expr` in `mod_key` to `(live_data_addr, byte_len, effective_attr)`.
///
/// # Arguments
///
/// * `mod_key` - Uppercase target `PROGRAM-ID`.
/// * `raw_expr` - Symbolic COBOL expression string.
#[must_use]
fn resolve_live_symbol_target(
    mod_key: &str,
    raw_expr: &str,
) -> Option<(usize, usize, CobFieldAttr)> {
    let (head, groups) = split_symbolic_expr_groups(raw_expr)?;
    let tokens: Vec<&str> = head.split_whitespace().collect();
    let first_name = (*tokens.first()?).to_ascii_uppercase();
    let mut quals = Vec::new();
    let mut idx = 1_usize;
    while let Some(&kw) = tokens.get(idx) {
        if kw.eq_ignore_ascii_case("OF") || kw.eq_ignore_ascii_case("IN") {
            let q = tokens.get(idx + 1)?;
            quals.push(q.to_ascii_uppercase());
            idx += 2;
        } else {
            return None;
        }
    }
    with_c_abi_state(|st| {
        let entries = st.registered_symbols.get(mod_key)?;
        let ent = entries.iter().find(|e| {
            if e.name != first_name {
                return false;
            }
            let mut anc_iter = e.ancestors.iter();
            for q in &quals {
                if !anc_iter.any(|a| a == q) {
                    return false;
                }
            }
            true
        })?;
        let mut sub_group: Option<&str> = None;
        let mut refmod_group: Option<&str> = None;
        for g in &groups {
            if g.contains(':') {
                if refmod_group.is_some() {
                    return None;
                }
                refmod_group = Some(g.as_str());
            } else {
                if sub_group.is_some() || refmod_group.is_some() {
                    return None;
                }
                sub_group = Some(g.as_str());
            }
        }
        let mut addr = resolve_live_symbol_root_addr(ent)?.saturating_add(ent.byte_offset);
        if let Some(sg) = sub_group {
            let sub_tokens: Vec<&str> = sg
                .split(|c: char| c == ',' || c.is_ascii_whitespace())
                .filter(|s| !s.is_empty())
                .collect();
            if sub_tokens.len() != ent.occurs.len() {
                return None;
            }
            for (s_tok, &(max_c, stride)) in sub_tokens.iter().zip(ent.occurs.iter()) {
                let ord_idx = eval_symbol_subscript_token(s_tok, entries)?;
                if ord_idx > max_c {
                    return None;
                }
                addr = addr.saturating_add((ord_idx - 1).saturating_mul(stride));
            }
        } else if !ent.occurs.is_empty() {
            return None;
        }
        let mut len = if ent.anylen_addr != 0 {
            #[expect(
                unsafe_code,
                reason = "Reads registered 8-byte `ANY LENGTH` size slot."
            )]
            // SAFETY: `ent.anylen_addr` points to compiler-emitted 8-byte `i64` length global.
            unsafe {
                usize::try_from(*(ent.anylen_addr as *const u64)).unwrap_or(0)
            }
        } else {
            ent.elem_len
        };
        let (ft, dg, sc, fl) = ent.attr_meta;
        let attr = if let Some(rg) = refmod_group {
            let (off_s, len_s) = rg.split_once(':').unwrap_or(("", ""));
            let off1 = eval_symbol_subscript_token(off_s, entries)?;
            let off0 = off1 - 1;
            addr = addr.saturating_add(off0);
            len = if len_s.trim().is_empty() {
                if off0 >= len {
                    return None;
                }
                len - off0
            } else {
                eval_symbol_subscript_token(len_s, entries)?
            };
            CobFieldAttr::default_alphanumeric()
        } else {
            CobFieldAttr {
                field_type: ft,
                digits: dg,
                scale: sc,
                flags: fl,
                pic_ptr: core::ptr::null(),
            }
        };
        (len > 0).then_some((addr, len, attr))
    })
}

/// Formats `(addr, len, attr)` into the printable representation expected by `cob_get_field_value`.
///
/// # Arguments
///
/// * `addr` - Resolved live storage byte address.
/// * `len` - Resolved byte length (`> 0`).
/// * `attr` - Effective [`CobFieldAttr`].
#[must_use]
fn format_live_symbol_value(addr: usize, len: usize, attr: CobFieldAttr) -> String {
    #[expect(
        unsafe_code,
        reason = "Reads resolved live COBOL storage slice `addr[..len]`."
    )]
    // SAFETY: Caller resolved `addr[..len]` within registered COBOL storage.
    let bytes = unsafe { core::slice::from_raw_parts(addr as *const u8, len) };
    if !is_numeric_cob_type(attr.field_type) {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let move_desc = cob_attr_to_move_desc(len, attr);
    let Ok(parsed_dec) = decode_numeric_field(bytes, &move_desc) else {
        return String::from_utf8_lossy(bytes).into_owned();
    };
    let is_neg = parsed_dec.mantissa().is_negative();
    let mag_str = parsed_dec.mantissa().magnitude().to_string();
    let total_digits = usize::from(attr.digits).max(1);
    let padded = if mag_str.len() < total_digits {
        format!("{mag_str:0>total_digits$}")
    } else {
        mag_str
            .get(mag_str.len() - total_digits..)
            .unwrap_or(mag_str.as_str())
            .to_owned()
    };
    let body = if attr.scale > 0 {
        let sc = usize::try_from(attr.scale).unwrap_or(0).min(padded.len());
        let split_at = padded.len() - sc;
        let (int_p, frac_p) = padded.split_at(split_at);
        format!("{int_p}.{frac_p}")
    } else {
        padded
    };
    if is_neg { format!("-{body}") } else { body }
}

/// Copies `text` as a NUL-terminated string into `buf[..buflen]`.
///
/// # Arguments
///
/// * `buf` - Destination character buffer pointer.
/// * `buflen` - Byte capacity of `buf`.
/// * `text` - Source UTF-8 text to write.
///
/// # Safety
///
/// Non-null `buf` with `buflen > 0` must hold `buflen` writable bytes.
#[expect(
    unsafe_code,
    reason = "Writes bounded NUL-terminated C string into caller buffer."
)]
unsafe fn write_c_buf_str(buf: *mut c_char, buflen: usize, text: &str) {
    if buf.is_null() || buflen == 0 {
        return;
    }
    let src = text.as_bytes();
    let copy_n = src.len().min(buflen.saturating_sub(1));
    // SAFETY: Caller guarantees `buf` holds `buflen` writable bytes.
    unsafe {
        let dst = buf.cast::<u8>();
        if copy_n > 0 {
            core::ptr::copy_nonoverlapping(src.as_ptr(), dst, copy_n);
        }
        *dst.add(copy_n) = 0;
    }
}

/// Symbolic field lookup (`cob_get_field_value`), formatting live COBOL storage into `buf`.
///
/// # Arguments
///
/// * `mod_name` - Optional module name C string pointer (`NULL` = active caller module).
/// * `expr` - Symbolic COBOL field expression C string pointer.
/// * `buflen` - Byte capacity of `buf`.
/// * `buf` - Destination C string buffer.
///
/// # Safety
///
/// Non-null `buf` with `buflen > 0` must hold `buflen` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_field_value` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_field_value(
    mod_name: *const c_char,
    expr: *const c_char,
    buflen: usize,
    buf: *mut c_char,
) -> i32 {
    if expr.is_null() {
        // SAFETY: Forwarded from caller preconditions.
        unsafe { write_c_buf_str(buf, buflen, "") };
        return 1;
    }
    // SAFETY: Nullable `mod_name` and non-null `expr` handled via `c_str_or_empty`.
    let mod_s = unsafe { c_str_or_empty(mod_name) };
    // SAFETY: Validated non-null `expr`.
    let expr_s = unsafe { c_str_or_empty(expr) };
    let mod_key = resolve_target_symbol_module_name(&mod_s);
    if let Some((addr, len, attr)) = resolve_live_symbol_target(&mod_key, &expr_s) {
        let formatted = format_live_symbol_value(addr, len, attr);
        // SAFETY: Forwarded from caller preconditions.
        unsafe { write_c_buf_str(buf, buflen, &formatted) };
        return 0;
    }
    let undef_msg = format!("{} is undefined", expr_s.trim());
    // SAFETY: Forwarded from caller preconditions.
    unsafe { write_c_buf_str(buf, buflen, &undef_msg) };
    1
}

/// Symbolic field store (`cob_put_field_value`), storing `buf` into live COBOL storage.
///
/// # Arguments
///
/// * `mod_name` - Optional module name C string pointer (`NULL` = active caller module).
/// * `expr` - Symbolic COBOL field expression C string pointer.
/// * `buflen` - Byte capacity of `buf`.
/// * `buf` - Source NUL-terminated C string buffer.
///
/// # Safety
///
/// Safe for nullable C string pointers; non-null `buf` must be NUL-terminated.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_put_field_value` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_put_field_value(
    mod_name: *const c_char,
    expr: *const c_char,
    buflen: usize,
    buf: *const c_char,
) -> i32 {
    _ = buflen;
    if expr.is_null() || buf.is_null() {
        return 1;
    }
    // SAFETY: Nullable `mod_name` and non-null `expr` handled via `c_str_or_empty`.
    let mod_s = unsafe { c_str_or_empty(mod_name) };
    // SAFETY: Validated non-null `expr`.
    let expr_s = unsafe { c_str_or_empty(expr) };
    let mod_key = resolve_target_symbol_module_name(&mod_s);
    let Some((addr, len, attr)) = resolve_live_symbol_target(&mod_key, &expr_s) else {
        return 1;
    };
    let fld = CobField {
        size: len,
        data: addr as *mut u8,
        attr: &raw const attr,
    };
    // SAFETY: `fld` references resolved writable COBOL storage and `buf` is non-null C string.
    i32::from(unsafe { cob_put_field_str(&raw const fld, buf) } != 0)
}

/// Symbolic watchpoint registration (`cob_watch_field_value`).
///
/// # Arguments
///
/// * `mod_name` - Optional module name C string pointer.
/// * `expr` - Symbolic COBOL field expression C string pointer.
///
/// # Safety
///
/// Non-null `mod_name` and `expr` must be NUL-terminated.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_watch_field_value` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_watch_field_value(
    mod_name: *const c_char,
    expr: *const c_char,
) -> i32 {
    if expr.is_null() {
        return 1;
    }
    // SAFETY: Nullable `mod_name` and non-null `expr` handled via `c_str_or_empty`.
    let raw_m = unsafe { c_str_or_empty(mod_name) };
    // SAFETY: Validated non-null `expr`.
    let e = unsafe { c_str_or_empty(expr) };
    let mod_key = resolve_target_symbol_module_name(&raw_m);
    let display_mod = if raw_m.trim().is_empty() {
        mod_key.to_ascii_lowercase()
    } else {
        raw_m.trim().to_owned()
    };
    let init_val = resolve_live_symbol_target(&mod_key, &e)
        .map_or_else(String::new, |(a, l, at)| format_live_symbol_value(a, l, at));
    with_c_abi_state(|st| st.watchpoints.push((display_mod, e, init_val)));
    0
}

/// Symbolic watchpoint evaluation hook (`cob_watch_check`).
///
/// # Arguments
///
/// * `mod_out` - Optional output buffer receiving matched module name.
/// * `fld_out` - Optional output buffer receiving matched expression name.
///
/// # Safety
///
/// Non-null `mod_out` and `fld_out` must point to writable character buffers.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_watch_check` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_watch_check(mod_out: *mut c_char, fld_out: *mut c_char) -> i32 {
    if !mod_out.is_null() {
        // SAFETY: Caller guarantees non-null `mod_out` has at least 1 writable byte.
        unsafe {
            *mod_out = 0;
        }
    }
    if !fld_out.is_null() {
        // SAFETY: Caller guarantees non-null `fld_out` has at least 1 writable byte.
        unsafe {
            *fld_out = 0;
        }
    }
    let snapshot = with_c_abi_state(|st| st.watchpoints.clone());
    for (idx, (disp_mod, expr_s, prev_val)) in snapshot.into_iter().enumerate() {
        let mod_key = disp_mod.to_ascii_uppercase();
        let Some((addr, len, attr)) = resolve_live_symbol_target(&mod_key, &expr_s) else {
            continue;
        };
        let cur_val = format_live_symbol_value(addr, len, attr);
        if cur_val != prev_val {
            with_c_abi_state(|st| {
                for wp in st.watchpoints.iter_mut().skip(idx).take(1) {
                    wp.2.clone_from(&cur_val);
                }
            });
            // SAFETY: Caller supplies >= 32-byte `mod_out` and >= 128-byte `fld_out` buffers when non-null.
            unsafe {
                write_c_buf_str(mod_out, 32, &disp_mod);
                write_c_buf_str(fld_out, 128, &expr_s);
            }
            return 1;
        }
    }
    0
}

/// Snapshots the active COBOL module stack from innermost frame (`index 0`) outward toward root.
#[must_use]
fn snapshot_m12_and_c_abi_call_chain() -> Vec<String> {
    let mut popped: Vec<(String, String)> = Vec::new();
    loop {
        let (src, mod_id) = crate::m12_abi::current_module_source_and_id();
        if mod_id.is_empty() && src.is_empty() {
            break;
        }
        popped.push((src, mod_id));
        let _ignored = crate::m12_abi::coblang_rt_m12_leave_module();
    }
    for (src, mod_id) in popped.iter().rev() {
        #[expect(
            unsafe_code,
            reason = "Restores temporarily inspected `m12_abi` module stack entries."
        )]
        // SAFETY: `mod_id` and `src` are valid Rust `String` byte slices.
        unsafe {
            let _ignored = crate::m12_abi::coblang_rt_m12_enter_module(
                mod_id.as_ptr(),
                mod_id.len(),
                src.as_ptr(),
                src.len(),
            );
        }
    }
    let mut chain: Vec<String> = popped
        .into_iter()
        .map(|(_, m)| m.trim().to_owned())
        .filter(|m| !m.is_empty())
        .collect();
    if chain.is_empty() {
        with_c_abi_state(|st| {
            for f in st.module_stack.iter().rev() {
                let t = f.module_name.trim();
                if !t.is_empty() && t != "CBL_GET_PROGRAM_INFO" {
                    chain.push(t.to_owned());
                }
            }
        });
    }
    chain
}

/// Writes `name` into `name_buf[..*name_len_ptr]` according to `CBL_GET_PROGRAM_INFO` `flags`,
/// updating `*name_len_ptr` to `name.len()`.
///
/// # Arguments
///
/// * `name` - Program name string to copy.
/// * `flags` - `cblte-gpi-flags` bitmask (`bit 2` = NUL-pad remainder, otherwise space-pad).
/// * `name_buf` - Destination character buffer.
/// * `name_len_ptr` - In/out `u32` buffer capacity / actual length.
///
/// # Safety
///
/// Non-null `name_len_ptr` must point to a `u32`, and when `*name_len_ptr > 0`, non-null `name_buf`
/// must point to `*name_len_ptr` writable bytes.
#[expect(
    unsafe_code,
    reason = "Writes bounded program-name bytes for `CBL_GET_PROGRAM_INFO`."
)]
unsafe fn write_gpi_program_name(
    name: &str,
    flags: u32,
    name_buf: *mut u8,
    name_len_ptr: *mut u32,
) {
    if name_len_ptr.is_null() {
        return;
    }
    // SAFETY: Validated non-null `name_len_ptr`.
    let cap = unsafe { core::ptr::read_unaligned(name_len_ptr) } as usize;
    let src = name.as_bytes();
    if !name_buf.is_null() && cap > 0 {
        let fill = if (flags & 4) != 0 { 0_u8 } else { b' ' };
        // SAFETY: Validated non-null `name_buf` and `cap > 0`.
        let dst = unsafe { core::slice::from_raw_parts_mut(name_buf, cap) };
        dst.fill(fill);
        for (d, &s) in dst.iter_mut().zip(src.iter()) {
            *d = s;
        }
    }
    // SAFETY: Validated non-null `name_len_ptr`.
    unsafe {
        core::ptr::write_unaligned(name_len_ptr, u32::try_from(src.len()).unwrap_or(0));
    }
}

/// Clean-room `CBL_GET_PROGRAM_INFO` runtime routine (`functions 0, 1, 2, and 3`).
///
/// # Arguments
///
/// * `func` - Operation selector (`0` = current program / init stack handle, `2` = next caller, `1`/`3` = free handle).
/// * `param_block` - Pointer to `28`-byte `cblt-prog-info-params` block.
/// * `name_buf` - Optional destination buffer receiving program name.
/// * `name_len_ptr` - Optional in/out `u32` buffer capacity / actual program-name length.
///
/// # Safety
///
/// Non-null `param_block` must point to at least `24` writable bytes (`size`, `flags`, `handle`, `prog_id`).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_GET_PROGRAM_INFO` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_GET_PROGRAM_INFO(
    func: u32,
    param_block: *mut u8,
    name_buf: *mut u8,
    name_len_ptr: *mut u32,
) -> i32 {
    if param_block.is_null() {
        return 255;
    }
    // SAFETY: `cblt-prog-info-params` has `flags: u32` at offset `4` and `handle: usize` at offset `8`.
    let (flags, handle_in) = unsafe {
        let fl = core::ptr::read_unaligned(param_block.add(4).cast::<u32>());
        let hd = core::ptr::read_unaligned(param_block.add(8).cast::<usize>());
        (fl, hd)
    };
    match func {
        0 => {
            let chain = snapshot_m12_and_c_abi_call_chain();
            let cur_name = chain.first().cloned().unwrap_or_default();
            if (flags & 1) != 0 {
                let callers: Vec<String> = chain.into_iter().skip(1).collect();
                let new_handle = with_c_abi_state(|st| {
                    let hid = st.next_gpi_handle;
                    st.next_gpi_handle = st.next_gpi_handle.saturating_add(1).max(1);
                    st.gpi_handles
                        .insert(hid, GpiCallStackSnapshot { callers, cursor: 0 });
                    hid
                });
                // SAFETY: Offset `8..16` inside `param_block` is `cblte-gpi-handle`.
                unsafe {
                    core::ptr::write_unaligned(param_block.add(8).cast::<usize>(), new_handle);
                }
            }
            if (flags & 2) != 0 {
                // SAFETY: Forwarded from caller preconditions.
                unsafe {
                    write_gpi_program_name(&cur_name, flags, name_buf, name_len_ptr);
                }
            }
            0
        }
        2 => {
            let next_opt = with_c_abi_state(|st| {
                let snap = st.gpi_handles.get_mut(&handle_in)?;
                let item = snap.callers.get(snap.cursor)?.clone();
                snap.cursor += 1;
                Some(item)
            });
            let Some(caller_name) = next_opt else {
                return 500;
            };
            if (flags & 2) != 0 {
                // SAFETY: Forwarded from caller preconditions.
                unsafe {
                    write_gpi_program_name(&caller_name, flags, name_buf, name_len_ptr);
                }
            }
            0
        }
        1 | 3 => {
            let _ignored = with_c_abi_state(|st| st.gpi_handles.remove(&handle_in));
            // SAFETY: Offset `8..16` inside `param_block` is `cblte-gpi-handle`.
            unsafe {
                core::ptr::write_unaligned(param_block.add(8).cast::<usize>(), 0);
            }
            0
        }
        _ => 255,
    }
}

/// Returns the retained list of static translation-unit COBOL entrypoints registered via `@llvm.global_ctors`.
fn static_tu_entries_slot() -> &'static Mutex<Vec<(String, coblang_dynload::ResolvedEntrySymbol)>> {
    /// Persistent static TU module descriptors re-applied after `cob_tidy` registry clears.
    static STATIC_TU_ENTRIES: OnceLock<Mutex<Vec<(String, coblang_dynload::ResolvedEntrySymbol)>>> =
        OnceLock::new();
    STATIC_TU_ENTRIES.get_or_init(|| Mutex::new(Vec::new()))
}

/// Re-applies all static translation-unit COBOL entrypoints into [`coblang_dynload::register_static_tu_entry`].
pub fn restore_static_tu_entries() {
    let guard = static_tu_entries_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for (name, sym) in guard.iter() {
        coblang_dynload::register_static_tu_entry(name, *sym);
    }
}

/// Invokes the `CANCEL` working-storage reset hook on every statically registered COBOL translation unit (`cob_tidy` / `dlmopen`).
pub fn reset_all_static_tu_entries() {
    let entries: Vec<coblang_dynload::ResolvedEntrySymbol> = static_tu_entries_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .map(|(_, sym)| *sym)
        .collect();
    for sym in entries {
        let _ignored = sym.reset_state();
    }
}

/// Registers a statically compiled COBOL `PROGRAM-ID` or `ENTRY` point in the current-process static TU table.
///
/// Invoked automatically by compiler-synthesized `@__coblang_register_tu` constructors in `@llvm.global_ctors`
/// so dynamic `CALL WS-PROG` resolves in-binary COBOL subprograms in `O(1)` on WebAssembly and static executables.
/// An optional `"\t<flags>"` suffix on `name_ptr` encodes bit `1` (`is_nonrec_initial`) and bit `2` (`has_chaining`).
///
/// # Arguments
///
/// * `name_ptr` - UTF-8 / ASCII program or entry name pointer (with optional `"\t<flags>"` metadata suffix).
/// * `name_len` - Byte length of `name_ptr`.
/// * `entry_fn` - Zero-argument COBOL procedure entrypoint (`extern "C" fn() -> i32`).
/// * `thunk_fn` - Optional uniform `CobolThunkFn` (`extern "C" fn(i32, *const u64) -> i64`).
/// * `cancel_fn` - Optional `CANCEL` state-reset hook (`extern "C" fn()`).
///
/// # Safety
///
/// When `name_len > 0` and `name_ptr` is non-null, `name_ptr` must reference `name_len` readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_register_static_entry` C-ABI constructor helper."
)]
pub unsafe extern "C" fn coblang_rt_register_static_entry(
    name_ptr: *const u8,
    name_len: usize,
    entry_fn: Option<extern "C" fn() -> i32>,
    thunk_fn: Option<coblang_dynload::CobolThunkFn>,
    cancel_fn: Option<extern "C" fn()>,
) {
    if name_ptr.is_null() || name_len == 0 {
        return;
    }
    let Some(ef) = entry_fn else {
        return;
    };
    // SAFETY: Caller guarantees `name_ptr` has `name_len` readable bytes.
    let raw_name = unsafe { core::slice::from_raw_parts(name_ptr, name_len) };
    let full = String::from_utf8_lossy(raw_name);
    let (raw_logical, flags_bits) = match full.split_once('\t') {
        Some((l, f)) => (l.trim(), f.trim().parse::<u8>().unwrap_or(0)),
        None => (full.trim(), 0),
    };
    if raw_logical.is_empty() {
        return;
    }
    let name = raw_logical.to_owned();
    let base_sym = if (flags_bits & 16) != 0 {
        let alias_addr = thunk_fn.map(|tf| (tf as *const ()).expose_provenance());
        coblang_dynload::ResolvedEntrySymbol::from_cobol_in_binary(ef, alias_addr, cancel_fn)
    } else {
        thunk_fn.map_or_else(
            || coblang_dynload::ResolvedEntrySymbol::from_cobol_in_binary(ef, None, cancel_fn),
            |tf| coblang_dynload::ResolvedEntrySymbol::from_thunk(ef, tf, cancel_fn),
        )
    };
    let mut sym = base_sym.with_program_flags(coblang_dynload::EntryProgramFlags::from_abi_bits(
        flags_bits,
    ));
    if (flags_bits & 4) != 0 {
        sym = sym.with_target_kind(ResolvedTargetKind::CompanionC);
    }
    if (flags_bits & 8) != 0 && coblang_dynload::lookup_static_tu_entry(&name).is_some() {
        return;
    }
    coblang_dynload::register_static_tu_entry(&name, sym);
    let mut guard = static_tu_entries_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, existing)) = guard.iter_mut().find(|(k, _)| k == &name) {
        *existing = sym;
    } else {
        guard.push((name, sym));
    }
}
