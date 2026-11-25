//! Clean-room C-ABI lifecycle, module-frame, subprogram resolution/invocation, signal regime,
//! stdio redirection, parameter/field C-API inspection, and `cob_alloc_base` entrypoints.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use coblang_common::DigitCount;
use coblang_decimal::{FixedDecimal, HighOrderPolicy, RoundingMode};
use coblang_dynload::{
    ResolvedTargetKind, SymbolVisibilityScope, apply_env_preloads, cancel_dynamic_module,
    canonical_owner_for_target, is_entry_point_missing_error, lookup_registered_code_ptr,
    resolve_dynamic_module_external_only, resolve_dynamic_module_for_caller,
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
    COB_TYPE_NUMERIC_BINARY, COB_TYPE_NUMERIC_COMP5, COB_TYPE_NUMERIC_DISPLAY, CobField,
    CobFieldAttr, CobModule, cob_attr_to_move_desc, is_numeric_cob_type,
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

/// Async-signal-safe flag mirroring `CAbiRuntimeState::stop_run_exit_enabled`.
static SIGNAL_EXIT_ENABLED: AtomicBool = AtomicBool::new(true);
/// Async-signal-safe `sigjmp_buf` address when `cob_call_with_exception_check` is active.
static ACTIVE_JMP_ENV: AtomicUsize = AtomicUsize::new(0);
/// Async-signal-safe `siglongjmp` bridge callback address when `cob_call_with_exception_check` is active.
static ACTIVE_JMP_FN: AtomicUsize = AtomicUsize::new(0);
/// Async-signal-safe most recent signal number caught by [`cob_sig_handler`].
static LAST_CAUGHT_SIGNAL: AtomicI32 = AtomicI32::new(0);
/// Async-signal-safe byte length of [`LAST_SIGNAL_LOC_BYTES`].
static LAST_SIGNAL_LOC_LEN: AtomicUsize = AtomicUsize::new(0);
/// Async-signal-safe `<file>:<line>` location buffer read by [`cob_sig_handler`].
static LAST_SIGNAL_LOC_BYTES: [AtomicU8; 128] = [const { AtomicU8::new(0) }; 128];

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
    /// * `oldfd` - Source POSIX file descriptor.
    fn dup(oldfd: c_int) -> c_int;
    /// Duplicates `oldfd` onto target descriptor `newfd`.
    ///
    /// # Arguments
    ///
    /// * `oldfd` - Source POSIX file descriptor.
    /// * `newfd` - Target POSIX file descriptor.
    fn dup2(oldfd: c_int, newfd: c_int) -> c_int;
    /// Closes open POSIX file descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - File descriptor to close.
    fn close(fd: c_int) -> c_int;
    /// Extracts the underlying file descriptor from `FILE *` `stream`.
    ///
    /// # Arguments
    ///
    /// * `stream` - Standard C `FILE *` pointer.
    fn fileno(stream: *mut c_void) -> c_int;
    /// Flushes buffered C output on `stream` (or all streams when null).
    ///
    /// # Arguments
    ///
    /// * `stream` - Standard C `FILE *` pointer, or null.
    fn fflush(stream: *mut c_void) -> c_int;
    /// Writes `count` bytes from `buf` to file descriptor `fd` (async-signal-safe).
    ///
    /// # Arguments
    ///
    /// * `fd` - Target POSIX file descriptor.
    /// * `buf` - Source byte buffer pointer.
    /// * `count` - Number of bytes to write.
    fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    /// Terminates the process immediately with `status` (async-signal-safe).
    ///
    /// # Arguments
    ///
    /// * `status` - Process exit code.
    fn _exit(status: c_int) -> !;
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
    /// Per-parameter raw scalar word for COBOL `BY VALUE` formal materialization (`None` for reference/copy).
    pub cobol_scalar_by_val: Vec<Option<usize>>,
    /// Saved `cob_call_params` value prior to entering this frame.
    pub prev_call_params: i32,
    /// Whether an extra synthetic caller frame was pushed beneath this frame.
    pub pushed_root_caller: bool,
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
pub struct OpenByteStreamFile {
    /// Underlying OS [`File`] handle.
    pub file: File,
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
    /// Saved prior signal handlers `[(signum, old_handler)]` installed by runtime init.
    pub saved_sig_handlers: Vec<(c_int, usize)>,
    /// Registered `CBL_EXIT_PROC` `(function_addr, priority)` pairs (invoked LIFO on run-unit exit).
    pub exit_procs: Vec<(usize, u8)>,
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
    /// Typed `(raw_bytes, serialized_field_spec)` payload captured from `PROCEDURE DIVISION RETURNING`.
    pub last_cobol_return: Option<(Vec<u8>, Vec<u8>)>,
    /// Full 64-bit C-ABI return register captured from the most recent `CALL`.
    pub last_raw_ret64: u64,
    /// Heap address of fallback `Box<CobModule>` returned by [`cob_current_module_ptr`] when synthesized.
    pub fallback_module_addr: usize,
}

impl Default for CAbiRuntimeState {
    /// Creates a fresh [`CAbiRuntimeState`] with process exit enabled and handle counters at `1`.
    fn default() -> Self {
        Self {
            module_stack: Vec::new(),
            last_unresolved_call: String::new(),
            stop_run_exit_enabled: true,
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
            saved_sig_handlers: Vec::new(),
            exit_procs: Vec::new(),
            error_procs: Vec::new(),
            gpi_handles: BTreeMap::new(),
            next_gpi_handle: 1,
            pinned_param_fields: Vec::new(),
            pinned_c_strings: Vec::new(),
            pinned_argv_ptrs: Vec::new(),
            watchpoints: Vec::new(),
            last_cobol_return: None,
            last_raw_ret64: 0,
            fallback_module_addr: Box::into_raw(Box::new(empty_cob_module())) as usize,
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
        for (attr_addr, fld_addr, _) in self.pinned_param_fields.drain(..) {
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

    /// Resets transient C-ABI frame, staging, signal, and redirected stdio handles (`cob_init` / `cob_tidy`).
    pub fn reset(&mut self) {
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
        self.error_procs.clear();
        self.gpi_handles.clear();
        self.next_gpi_handle = 1;
        self.free_pinned_param_fields();
        self.pinned_c_strings.clear();
        self.pinned_argv_ptrs.clear();
        self.last_cobol_return = None;
        self.last_raw_ret64 = 0;
        self.watchpoints.clear();
        cob_call_params.store(0, Ordering::SeqCst);
        SIGNAL_EXIT_ENABLED.store(self.stop_run_exit_enabled, Ordering::SeqCst);
        self.install_signal_regime_handlers(false);
        self.apply_env_stdio_redirections();
    }

    /// Restores any `stdin`/`stdout`/`stderr` file descriptors redirected via `cob_set_runtime_option`
    /// or `COB_STD*_FILE`.
    pub fn restore_redirected_stdio(&mut self) {
        let _ = io::stdout().flush();
        let _ = io::stderr().flush();
        #[expect(
            unsafe_code,
            reason = "Flushes C stdio and restores saved POSIX file descriptors `0..=2`."
        )]
        // SAFETY: `fflush(NULL)` flushes C streams; saved fds `>= 0` were created by `dup`.
        unsafe {
            let _ = fflush(core::ptr::null_mut());
            for (target_fd, saved_slot) in (0_i32..3).zip(self.saved_stdio_fds.iter_mut()) {
                if *saved_slot >= 0 {
                    let _ = dup2(*saved_slot, target_fd);
                    let _ = close(*saved_slot);
                    *saved_slot = -1;
                }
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
        let _ = io::stdout().flush();
        let _ = io::stderr().flush();
        #[expect(
            unsafe_code,
            reason = "Saves original standard fd via `dup` and redirects via `dup2`."
        )]
        // SAFETY: `target_fd` is `0..=2` and `src_fd >= 0` is a valid open descriptor.
        unsafe {
            let _ = fflush(core::ptr::null_mut());
            if *saved_slot < 0 {
                *saved_slot = dup(target_fd);
            }
            let _ = dup2(src_fd, target_fd);
        }
    }

    /// Applies `COB_STDIN_FILE`, `COB_STDOUT_FILE`, and `COB_STDERR_FILE` redirections when set.
    pub fn apply_env_stdio_redirections(&mut self) {
        let lookup_var = |key: &str| -> Option<String> {
            with_global_runtime(|rt| rt.lookup_env(key)).or_else(|| std::env::var(key).ok())
        };
        if let Some(in_path) = lookup_var("COB_STDIN_FILE")
            && !in_path.trim().is_empty()
            && let Ok(f) = File::open(in_path.trim())
        {
            self.redirect_std_fd(0, f.as_raw_fd());
        }
        for (fd_no, env_key) in [(1, "COB_STDOUT_FILE"), (2, "COB_STDERR_FILE")] {
            if let Some(raw_spec) = lookup_var(env_key) {
                let spec = raw_spec.trim();
                if spec.is_empty() {
                    continue;
                }
                let file_res = if let Some(append_path) = spec.strip_prefix('+') {
                    OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(append_path)
                } else {
                    OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(true)
                        .open(spec)
                };
                if let Ok(f) = file_res {
                    self.redirect_std_fd(fd_no, f.as_raw_fd());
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
        let regime = std::env::var("COB_SIGNAL_REGIME").ok();
        let mode = match regime.as_deref().map(str::trim) {
            Some("2") => return,
            Some("1") => 1_u8,
            _ => 0_u8,
        };
        let handler_addr = cob_sig_handler as *const () as usize;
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
    fn install_one_signal(&mut self, signum: c_int, handler_addr: usize, mode: u8) {
        #[expect(
            unsafe_code,
            reason = "Installs and inspects process signal handler via POSIX `signal`."
        )]
        // SAFETY: `handler_addr` is the valid `extern "C" fn(c_int)` `cob_sig_handler`.
        unsafe {
            let prev = signal(signum, handler_addr);
            // `SIG_ERR` is `usize::MAX` (`(void(*)(int))-1`).
            if prev == usize::MAX {
                return;
            }
            if mode == 1 && prev != 0 && prev != handler_addr {
                let _ = signal(signum, prev);
                return;
            }
            if prev != handler_addr {
                self.saved_sig_handlers.push((signum, prev));
            }
        }
    }

    /// Restores all signal handlers previously replaced by [`Self::install_signal_regime_handlers`].
    pub fn restore_signal_handlers(&mut self) {
        #[expect(
            unsafe_code,
            reason = "Restores prior signal handlers captured during `install_one_signal`."
        )]
        // SAFETY: Every `(sig, prev)` pair came from a prior `signal(sig, ...)` call.
        unsafe {
            for (sig, prev) in self.saved_sig_handlers.drain(..).rev() {
                let _ = signal(sig, prev);
            }
        }
    }
}

/// Opaque non-null token exposed to C callers requesting `*cob_glob_ptr` in [`cob_module_enter`].
static GLOBAL_RUNTIME_TOKEN: u8 = 1;

/// Returns a reference to the process-wide [`CAbiRuntimeState`] mutex.
#[must_use]
pub fn c_abi_runtime_state() -> &'static Mutex<CAbiRuntimeState> {
    /// Singleton C-ABI runtime state mutex.
    static STATE: OnceLock<Mutex<CAbiRuntimeState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(CAbiRuntimeState::default()))
}

/// Acquires [`c_abi_runtime_state`], recovering cleanly if poisoned.
fn lock_c_abi_state() -> MutexGuard<'static, CAbiRuntimeState> {
    match c_abi_runtime_state().lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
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
    op(&mut guard)
}

/// Updates the lock-free async-signal-safe `<file>:<line>` buffer read by [`cob_sig_handler`].
///
/// # Arguments
///
/// * `loc` - Source location string (e.g. `"callee.cob:8"`).
pub fn record_signal_stmt_location(loc: &str) {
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
pub(crate) fn should_exit_on_unhandled_call_error() -> bool {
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
        let preload = std::env::var("COB_PRE_LOAD").ok();
        let lib_path = std::env::var("COB_LIBRARY_PATH").ok();
        if preload.is_some() {
            let _ = apply_env_preloads(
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
pub extern "C" fn libcob_version() -> *const c_char {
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
    let maj = parts.next()?.trim().parse::<i32>().ok()?;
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
    let _ = writeln!(io::stderr(), "libcob: error: {msg}");
    let _ = io::stderr().flush();
    let should_exit = with_c_abi_state(|st| {
        st.last_exit_code = 1;
        st.last_error_cstr = CString::new(msg).unwrap_or_default();
        st.stop_run_exit_enabled
    });
    if should_exit {
        std::process::exit(1);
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
    let had_m13_prof = with_global_runtime(|rt| rt.exceptions().profiler().can_emit_csv());
    #[expect(
        unsafe_code,
        reason = "Flushes `-fprof` CSV before `cob_tidy` resets `m13_abi` state."
    )]
    // SAFETY: `"prof"` is a static 4-byte UTF-8 slice.
    unsafe {
        let _ = crate::m13_abi::coblang_rt_m13_prof_flush(b"prof".as_ptr(), 4);
    }
    if !had_m13_prof
        && std::env::var_os("COB_IS_RUNNING_IN_TESTMODE").is_none()
        && let Ok(en) = std::env::var("COB_PROF_ENABLE")
        && !matches!(
            en.trim().to_ascii_uppercase().as_str(),
            "" | "0" | "N" | "NO" | "FALSE" | "OFF"
        )
    {
        let raw_file = std::env::var("COB_PROF_FILE").unwrap_or_else(|_| String::from("prof.csv"));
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
        if std::fs::write(&out_path, "module,name,source,line,kind,calls,ticks\n").is_ok() {
            let _ = writeln!(io::stderr(), "File {out_path} generated");
            let _ = io::stderr().flush();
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
        for &b in src {
            if let Some(slot) = dst.get_mut(*cursor) {
                *slot = b;
                *cursor += 1;
            }
        }
    };
    push_slice(&mut buf, &mut pos, &[10_u8]);
    let loc_len = LAST_SIGNAL_LOC_LEN
        .load(Ordering::SeqCst)
        .min(LAST_SIGNAL_LOC_BYTES.len());
    if loc_len > 0 {
        for slot in LAST_SIGNAL_LOC_BYTES.iter().take(loc_len) {
            let b = slot.load(Ordering::Relaxed);
            if let Some(out) = buf.get_mut(pos) {
                *out = b;
                pos += 1;
            }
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
    // SAFETY: `buf[..pos]` is stack-resident and fd `2` is standard error.
    unsafe {
        let _ = write(2, buf.as_ptr().cast::<c_void>(), pos);
    }

    let jmp_env = ACTIVE_JMP_ENV.swap(0, Ordering::SeqCst);
    let jmp_fn = ACTIVE_JMP_FN.load(Ordering::SeqCst);
    if signum != POSIX_SIGPIPE && jmp_env != 0 && jmp_fn != 0 {
        // SAFETY: `jmp_env` and `jmp_fn` were registered by an active `cob_call_with_exception_check` frame.
        unsafe {
            let bridge: SiglongjmpBridgeFn = core::mem::transmute(jmp_fn);
            bridge(jmp_env as *mut c_void, 4);
        }
        return;
    }

    if SIGNAL_EXIT_ENABLED.load(Ordering::SeqCst) {
        let code = if signum == POSIX_SIGPIPE {
            0
        } else {
            128_i32.saturating_add(signum)
        };
        // SAFETY: `_exit` is async-signal-safe.
        unsafe {
            _exit(code);
        }
    }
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
            with_c_abi_state(CAbiRuntimeState::apply_env_stdio_redirections);
        }
        COB_SET_RUNTIME_STDIN_FILE | COB_SET_RUNTIME_STDOUT_FILE | COB_SET_RUNTIME_STDERR_FILE => {
            if value.is_null() {
                return;
            }
            let target_fd = opt - COB_SET_RUNTIME_STDIN_FILE;
            // SAFETY: Caller guarantees non-null `value` is a valid C `FILE *`.
            let src_fd = unsafe {
                let _ = fflush(value);
                fileno(value)
            };
            with_c_abi_state(|st| st.redirect_std_fd(target_fd, src_fd));
        }
        _ => {}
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
    let val = if let Ok(v) = std::env::var(trimmed) {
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
    // SAFETY: Single-threaded COBOL run-unit environment mutation requested via C-ABI `cob_unsetenv`.
    unsafe {
        std::env::remove_var(trimmed);
    }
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
    let _ = writeln!(io::stderr(), "note: {text}");
    let _ = io::stderr().flush();
}

/// Arms `sigjmp_buf` protection before [`cob_call_checked_inner`] (`cob_call_with_exception_check`).
///
/// # Arguments
///
/// * `jmp_env` - Pointer to caller stack `sigjmp_buf`.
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
    ACTIVE_JMP_ENV.store(jmp_env as usize, Ordering::SeqCst);
    ACTIVE_JMP_FN.store(jmp_fn.map_or(0, |f| f as usize), Ordering::SeqCst);
    with_global_runtime(|rt| rt.exceptions_mut().clear_last_exception());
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
    let env_lib = std::env::var("COB_LIBRARY_PATH").ok();
    if let Err(err) = resolve_dynamic_module_for_caller(&trimmed, None, env_lib.as_deref()) {
        let short_msg = if is_entry_point_missing_error(&err) {
            format!("entry point '{trimmed}' not found")
        } else {
            format!("module '{trimmed}' not found")
        };
        let _ = writeln!(io::stderr(), "libcob: error: {short_msg}");
        let _ = io::stderr().flush();
        with_c_abi_state(|st| {
            st.last_unresolved_call = trimmed;
            st.last_exit_code = -1;
            st.last_error_cstr = CString::new(short_msg).unwrap_or_default();
        });
        ACTIVE_JMP_ENV.store(0, Ordering::SeqCst);
        return -1;
    }
    // SAFETY: Forwarded from caller preconditions.
    let rc = unsafe { cob_call(name, arg_count, arg_ptrs) };
    with_c_abi_state(|st| {
        st.last_exit_code = rc;
    });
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
    ACTIVE_JMP_ENV.store(0, Ordering::SeqCst);
    ACTIVE_JMP_FN.store(0, Ordering::SeqCst);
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
    ACTIVE_JMP_ENV.store(0, Ordering::SeqCst);
    ACTIVE_JMP_FN.store(0, Ordering::SeqCst);
    while with_global_runtime(|rt| rt.call_depth()) > 0 {
        coblang_rt_leave_call();
    }
    with_c_abi_state(|st| {
        st.module_stack.clear();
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
    let jmp_env = ACTIVE_JMP_ENV.swap(0, Ordering::SeqCst);
    let jmp_fn = ACTIVE_JMP_FN.load(Ordering::SeqCst);
    if jmp_env == 0 || jmp_fn == 0 {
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
    #[expect(
        unsafe_code,
        reason = "Invokes registered `siglongjmp` bridge after releasing all Rust mutex guards."
    )]
    // SAFETY: All Rust mutexes are unlocked; `jmp_env` and `jmp_fn` belong to the active C caller frame.
    unsafe {
        let bridge: SiglongjmpBridgeFn = core::mem::transmute(jmp_fn);
        bridge(jmp_env as *mut c_void, jmp_code);
    }
}

/// Runs all registered `CBL_EXIT_PROC` procedures in LIFO order once per run unit.
pub fn run_registered_exit_procs_once() {
    loop {
        let next_addr = with_c_abi_state(|st| {
            if st.is_exit_procs_running() {
                return None;
            }
            let (addr, _) = st.exit_procs.pop()?;
            st.set_exit_procs_running(true);
            Some(addr)
        });
        let Some(addr) = next_addr else {
            break;
        };
        invoke_zero_arg_code_ptr(addr);
        with_c_abi_state(|st| {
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
        let _ = unsafe { entry.call_cobol_or_c(&[]) };
        coblang_rt_leave_call();
        with_c_abi_state(|st| {
            let _ = st.module_stack.pop();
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
            let _ = entry.call();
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
    let mut msg_buf = [b' '; 1025];
    let bytes = short_msg.as_bytes();
    let n = bytes.len().min(1023);
    if let Some(head) = msg_buf.get_mut(..n) {
        head.copy_from_slice(bytes.get(..n).unwrap_or(&[]));
    }
    if let Some(nul) = msg_buf.get_mut(n) {
        *nul = 0;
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
                let _ = st.module_stack.pop();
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
    let code = coblang_rt_prepare_stop_run(status);
    let should_exit = with_c_abi_state(|st| {
        let flag = st.stop_run_exit_enabled;
        st.reset();
        flag
    });
    if should_exit {
        std::process::exit(code);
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
    let _ = module;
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
    // SAFETY: Validated non-null `name`.
    let mod_name = unsafe { c_str_or_empty(name) };
    let trimmed = mod_name.trim();
    let env_lib = std::env::var("COB_LIBRARY_PATH").ok();
    if let Ok(entry) = resolve_dynamic_module_for_caller(trimmed, None, env_lib.as_deref()) {
        entry.c_callable_fn_ptr().cast_mut().cast::<c_void>()
    } else {
        with_c_abi_state(|st| trimmed.clone_into(&mut st.last_unresolved_call));
        core::ptr::null_mut()
    }
}

/// Writes the diagnostic for the last failed [`cob_resolve`] / [`cob_call`] to `err_stream` and returns `-1`.
///
/// # Arguments
///
/// * `err_stream` - Error output writer.
pub fn cob_call_error_to_writer<W: Write>(err_stream: &mut W) -> i32 {
    let missing = with_c_abi_state(|st| st.last_unresolved_call.clone());
    let label = if missing.is_empty() {
        "<unknown>"
    } else {
        missing.as_str()
    };
    let _ = writeln!(err_stream, "libcob: error: module '{label}' not found");
    let _ = err_stream.flush();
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
    let mut stderr = io::stderr();
    cob_call_error_to_writer(&mut stderr)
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
    let _ = cancel_dynamic_module(mod_name.trim());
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

    let env_lib = std::env::var("COB_LIBRARY_PATH").ok();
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
    // SAFETY: Validated non-null `name`.
    let mod_name = unsafe { c_str_or_empty(name) };
    let trimmed = mod_name.trim().to_owned();
    let env_lib = std::env::var("COB_LIBRARY_PATH").ok();
    if crate::cob_builtins_abi::try_dispatch_builtin_c_abi(&trimmed, &[]).is_none()
        && let Err(err) = resolve_dynamic_module_for_caller(&trimmed, None, env_lib.as_deref())
    {
        let short_msg = if is_entry_point_missing_error(&err) {
            format!("entry point '{trimmed}' not found")
        } else {
            format!("module '{trimmed}' not found")
        };
        let suppressed = run_registered_error_procs(&short_msg);
        if !suppressed {
            let _ = writeln!(io::stderr(), "libcob: error: {short_msg}");
            let _ = io::stderr().flush();
        }
        run_registered_exit_procs_once();
        let should_exit = with_c_abi_state(|st| {
            st.last_unresolved_call = trimmed;
            st.last_exit_code = 1;
            st.last_error_cstr = CString::new(short_msg).unwrap_or_default();
            st.stop_run_exit_enabled
        });
        if should_exit {
            std::process::exit(1);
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

    if let Some((entry, label)) = lookup_registered_code_ptr(code_addr)
        && entry.c_alias_addr() != Some(code_addr)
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
            let _ = st.module_stack.pop();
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
/// Non-null `payload` must reference 4 `usize` words.
#[expect(unsafe_code, reason = "Reads validated 4-word `RETURNING` packet.")]
unsafe fn latch_cobol_returning_packet(payload: *mut usize) -> *mut u8 {
    use coblang_rt_core::field_ops::RuntimeMoveSourceKind;

    if payload.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: `-2` passes `[val_ptr, val_len, spec_ptr, spec_len]`.
    let pkt = unsafe { core::slice::from_raw_parts(payload, 4) };
    let &[vp, vl, sp, sl] = pkt else {
        return core::ptr::null_mut();
    };
    if vp == 0 || vl == 0 {
        return core::ptr::null_mut();
    }
    // SAFETY: Validated non-null `vp` with `vl` readable bytes.
    let val_bytes = unsafe { core::slice::from_raw_parts(vp as *const u8, vl) }.to_vec();
    let spec_bytes = if sp == 0 || sl == 0 {
        Vec::new()
    } else {
        // SAFETY: Validated non-null `sp` with `sl` readable bytes.
        unsafe { core::slice::from_raw_parts(sp as *const u8, sl) }.to_vec()
    };
    let mut rc_i32 = 0_i32;
    if !spec_bytes.is_empty() {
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

/// Handles negative control selectors on [`coblang_rt_get_call_param`] (`-2` save `RETURNING`,
/// `-3` apply `RETURNING`, `-4` record `<file>:<line>`).
///
/// # Arguments
///
/// * `neg_code` - Negative selector (`-2`, `-3`, or `-4`).
/// * `payload` - Selector-specific packet or C-string pointer.
///
/// # Safety
///
/// Caller guarantees `payload` matches the selector's stack packet or C-string layout.
#[expect(
    unsafe_code,
    reason = "Audited negative-selector `RETURNING` and location packets."
)]
unsafe fn handle_special_call_param_op(neg_code: isize, payload: *mut usize) -> *mut u8 {
    use coblang_rt_core::field_ops::RuntimeMoveSourceKind;

    match neg_code {
        // SAFETY: Forwarded from caller `-2` packet contract.
        -2 => unsafe { latch_cobol_returning_packet(payload) },
        -3 => {
            if payload.is_null() {
                return core::ptr::null_mut();
            }
            // SAFETY: `-3` passes `[dst_ptr, dst_len, dst_spec_ptr, dst_spec_len, callee_rc]`.
            let pkt = unsafe { core::slice::from_raw_parts(payload, 5) };
            let &[dp, dl, dsp, dsl, raw_rc_word] = pkt else {
                return core::ptr::null_mut();
            };
            if dp == 0 || dl == 0 {
                return core::ptr::null_mut();
            }
            let (typed_ret, raw64) =
                with_c_abi_state(|st| (st.last_cobol_return.take(), st.last_raw_ret64));
            if let Some((src_bytes, src_spec)) = typed_ret {
                if dsl == 0 || src_spec.is_empty() {
                    let copy_n = dl.min(src_bytes.len());
                    // SAFETY: `dp` holds `dl` writable bytes (`USAGE POINTER` / raw group).
                    unsafe {
                        let dst = core::slice::from_raw_parts_mut(dp as *mut u8, dl);
                        dst.fill(0);
                        if let (Some(d), Some(s)) = (dst.get_mut(..copy_n), src_bytes.get(..copy_n))
                        {
                            d.copy_from_slice(s);
                        }
                    }
                } else {
                    // SAFETY: Validated `src_bytes`, `src_spec`, `dp[..dl]`, and `dsp[..dsl]`.
                    let _ = unsafe {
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
            } else if dsl == 0 && dl == size_of::<usize>() {
                let ptr_val = if raw64 != 0 {
                    raw64
                } else {
                    raw_rc_word as u64
                };
                let ne = ptr_val.to_ne_bytes();
                // SAFETY: `dp` points to an 8-byte `USAGE POINTER` / `PROGRAM-POINTER` slot.
                unsafe {
                    core::ptr::copy_nonoverlapping(ne.as_ptr(), dp as *mut u8, 8);
                }
            } else if dsl > 0 && dsp != 0 {
                let [b0, b1, b2, b3, ..] = (raw_rc_word as u64).to_le_bytes();
                let rc_ne = i32::from_le_bytes([b0, b1, b2, b3]).to_ne_bytes();
                let s32_spec = native_s32_spec_bytes();
                // SAFETY: Validated 4-byte `rc_ne` source and `dp[..dl]` destination.
                let _ = unsafe {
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
        -4 => {
            if !payload.is_null() {
                // SAFETY: `-4` passes a NUL-terminated `"<file>:<line>"` C string.
                let loc_s = unsafe { c_str_or_empty(payload.cast::<c_char>()) };
                if !loc_s.is_empty() {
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
            }
            core::ptr::null_mut()
        }
        _ => core::ptr::null_mut(),
    }
}

/// Returns the active frame's 0-based `USING` parameter pointer (or null when omitted) and
/// optionally writes its byte length to `*out_size`.
///
/// # Arguments
///
/// * `param_idx` - Zero-based formal parameter index (or negative control selector `-2`..=`-4`).
/// * `out_size` - Optional out-pointer receiving the caller-supplied byte size (or control packet).
///
/// # Safety
///
/// When non-null, `out_size` must point to writable storage for one `usize` (or valid control packet).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_get_call_param` C-ABI symbol with null guard."
)]
pub unsafe extern "C" fn coblang_rt_get_call_param(
    param_idx: usize,
    out_size: *mut usize,
) -> *mut u8 {
    let signed_idx = param_idx.cast_signed();
    if signed_idx < 0 {
        // SAFETY: Forwarded negative control-selector preconditions.
        return unsafe { handle_special_call_param_op(signed_idx, out_size) };
    }
    let (ptr_word, sz) = with_c_abi_state(|st| {
        st.module_stack.last().map_or((0, 0), |f| {
            if let Some(Some(raw_scalar)) = f.cobol_scalar_by_val.get(param_idx).copied() {
                return (raw_scalar, 0);
            }
            let p = f.param_ptrs.get(param_idx).copied().unwrap_or(0);
            let s = f.param_sizes.get(param_idx).copied().unwrap_or(0);
            (p, s)
        })
    });
    if !out_size.is_null() {
        // SAFETY: Validated non-null `out_size`.
        unsafe {
            *out_size = sz;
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
        if let Some(top) = st.module_stack.last() {
            i32::try_from(top.param_ptrs.len()).unwrap_or(0)
        } else if st.is_c_host_active() {
            cob_call_params.load(Ordering::SeqCst)
        } else {
            with_global_runtime(|rt| i32::try_from(rt.args().len().saturating_sub(1)).unwrap_or(0))
        }
    })
}

/// Evaluates zero-argument byte-returning intrinsic `id` via `m12_abi`.
///
/// # Arguments
///
/// * `id` - Zero-argument [`IntrinsicId`] (`ModuleId`, `ModuleCallerId`, or `ModuleSource`).
#[must_use]
fn eval_m12_zero_arg_trimmed(id: IntrinsicId) -> Option<String> {
    let _ = crate::m12_abi::coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
    let mut out_ptr: *const u8 = core::ptr::null();
    let mut out_len: i64 = 0;
    #[expect(
        unsafe_code,
        reason = "Evaluates zero-argument byte intrinsic into `m12_abi` arena slice."
    )]
    // SAFETY: `out_ptr` and `out_len` are valid stack out-pointers following `coblang_rt_m12_begin`.
    unsafe {
        let rc = crate::m12_abi::coblang_rt_m12_eval_bytes(&raw mut out_ptr, &raw mut out_len);
        let n = usize::try_from(out_len).unwrap_or(0);
        if rc == 0 && !out_ptr.is_null() && n > 0 {
            let s = String::from_utf8_lossy(core::slice::from_raw_parts(out_ptr, n))
                .trim()
                .to_owned();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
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
    read_last_signal_stmt_location()
}

/// Copies 1-based CLI argument `idx1_based` into `buf[..cap]` (`PROCEDURE DIVISION CHAINING`),
/// returning the copied byte count, `-1` when argument `idx1_based` was not supplied, or exiting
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
            let _ = writeln!(
                io::stderr(),
                "libcob: {loc}: error: CALL of program with CHAINING clause"
            );
        } else {
            let _ = writeln!(
                io::stderr(),
                "libcob: error: CALL of program with CHAINING clause"
            );
        }
        let _ = io::stderr().flush();
        if should_exit_on_unhandled_call_error() {
            std::process::exit(1);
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
fn is_program_currently_active(target_name: &str) -> bool {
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
        let _ = writeln!(
            io::stderr(),
            "libcob: {loc}: error: unhandled fatal exception code: {ec_name}"
        );
    } else {
        let _ = writeln!(
            io::stderr(),
            "libcob: error: unhandled fatal exception code: {ec_name}"
        );
    }
    let _ = io::stderr().flush();
    try_intercept_stop_run_or_fatal(Some(1));
    run_registered_exit_procs_once();
    if should_exit_on_unhandled_call_error() {
        std::process::exit(1);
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
    let _ = cancel_dynamic_module(&trimmed);
}

/// Decoded call-site argument bundle produced by [`unpack_call_meta`].
struct DecodedCallArgs {
    /// Raw argument words passed to companion C targets (scalar register or pointer).
    c_arg_words: Vec<usize>,
    /// Pointer words exposed to `cob_get_*_param` (`BY VALUE` backed by `owned_bufs`).
    frame_ptrs: Vec<usize>,
    /// Raw scalar words for COBOL `BY VALUE` formal materialization (`None` for reference/copy).
    scalar_by_val: Vec<Option<usize>>,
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
    if signed
        && signed_val < 0
        && let Some(last) = bytes.last_mut()
    {
        *last |= 0x40;
    }
    bytes.into_boxed_slice()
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
    if const_kind == 2 && !by_val_copy_ptr {
        let boxed = if effective_type == COB_TYPE_NUMERIC_DISPLAY {
            let w = usize::from(digits).max(1);
            sz = w;
            format_zoned_by_value_bytes(pw.cast_signed(), w, (attr_flags & COB_FLAG_HAVE_SIGN) != 0)
        } else {
            let buf_len = sz.max(8);
            let mut b = vec![0_u8; buf_len].into_boxed_slice();
            let ne_bytes = pw.to_ne_bytes();
            if effective_type == COB_TYPE_NUMERIC_BINARY && be != 0 && sz > 0 && sz <= 8 {
                let be_full = pw.to_be_bytes();
                let start = 8_usize.saturating_sub(sz);
                if let (Some(dst_s), Some(src_s)) = (b.get_mut(..sz), be_full.get(start..)) {
                    dst_s.copy_from_slice(src_s);
                }
            } else {
                let copy_n = buf_len.min(8);
                if let (Some(dst_s), Some(src_s)) = (b.get_mut(..copy_n), ne_bytes.get(..copy_n)) {
                    dst_s.copy_from_slice(src_s);
                }
            }
            b
        };
        let buf_ptr = boxed.as_ptr() as usize;
        out.owned_bufs.push(boxed);
        out.c_arg_words.push(p);
        out.frame_ptrs.push(buf_ptr);
        out.scalar_by_val.push(Some(p));
    } else {
        out.c_arg_words.push(p);
        out.frame_ptrs.push(p);
        out.scalar_by_val.push(None);
    }
    out.sizes.push(sz);
    out.be_flags.push(be);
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
            out.c_arg_words.push(p);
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

/// Handles an unresolved `CALL` target in [`coblang_rt_call_invoke`], raising `EC-PROGRAM-NOT-FOUND`
/// and exiting when unhandled in an initialized run unit.
///
/// # Arguments
///
/// * `missing` - Unresolved target name.
/// * `is_entry_missing` - `true` when a DSO existed without the requested `ENTRY` symbol.
/// * `has_on_exception` - Whether caller supplied `ON EXCEPTION`.
/// * `pushed_caller` - Whether a synthetic caller frame was pushed onto `module_stack`.
/// * `call_site` - `(caller_name, site_file, site_line, site_proc)` call-site metadata.
fn handle_unresolved_call_invoke(
    missing: &str,
    is_entry_missing: bool,
    has_on_exception: bool,
    pushed_caller: bool,
    call_site: (&str, &str, u32, &str),
) -> i32 {
    let (caller_name, site_file, site_line, site_proc) = call_site;
    with_c_abi_state(|st| missing.clone_into(&mut st.last_unresolved_call));
    if pushed_caller {
        with_c_abi_state(|st| {
            let _ = st.module_stack.pop();
        });
    }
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
    if !has_on_exception && !ec_enabled {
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
        let short_for_proc = if let Some(loc) = &loc_opt {
            format!("{loc}: {base_msg}")
        } else {
            base_msg.clone()
        };
        let suppressed = run_registered_error_procs(&short_for_proc);
        if !suppressed {
            if let Some(loc) = loc_opt {
                let _ = writeln!(io::stderr(), "libcob: {loc}: error: {base_msg}");
            } else {
                let _ = writeln!(io::stderr(), "libcob: error: {base_msg}");
            }
            let _ = io::stderr().flush();
        }
        try_intercept_stop_run_or_fatal(Some(1));
        run_registered_exit_procs_once();
        if should_exit_on_unhandled_call_error() {
            std::process::exit(1);
        }
    }
    -1
}

/// Reports an invalid `CALL` to a `PROCEDURE DIVISION CHAINING` program and returns `-1` (or exits).
///
/// # Arguments
///
/// * `pushed_caller` - Whether a synthetic caller frame was pushed onto `module_stack`.
fn handle_chaining_call_invoke(pushed_caller: bool) -> i32 {
    if pushed_caller {
        with_c_abi_state(|st| {
            let _ = st.module_stack.pop();
        });
    }
    if let Some(loc) = current_runtime_file_line() {
        let _ = writeln!(
            io::stderr(),
            "libcob: {loc}: error: CALL of program with CHAINING clause"
        );
    } else {
        let _ = writeln!(
            io::stderr(),
            "libcob: error: CALL of program with CHAINING clause"
        );
    }
    let _ = io::stderr().flush();
    if should_exit_on_unhandled_call_error() {
        std::process::exit(1);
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
    let has_on_exception = (flags & 1) != 0;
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
    let pushed_caller =
        push_or_update_caller_frame(&caller_name, &site_file, site_line, root_cli_narg);

    let resolved: Result<(coblang_dynload::ResolvedEntrySymbol, String), (String, bool)> =
        if let Ok(name_len) = usize::try_from(target_len_or_mode) {
            let target_name = decode_and_warn_call_target(target_ptr, name_len);
            // SAFETY: `decoded` slices match caller-supplied argument descriptors and passing modes.
            if let Some(b_rc) = unsafe {
                crate::cob_builtins_abi::dispatch_builtin_from_call_invoke(
                    &target_name,
                    &decoded.c_arg_words,
                    &decoded.frame_ptrs,
                    &decoded.sizes,
                    &decoded.be_flags,
                    &decoded.constants,
                )
            } {
                finalize_call_invoke(b_rc, saved_rc, preserve_rc, pushed_caller, out_rc);
                return 0;
            }
            let caller_opt = (!caller_name.is_empty()).then_some(caller_name.as_str());
            resolve_dynamic_cached(target_name, caller_opt, external_only)
        } else if target_ptr.is_null() {
            Err((String::from("NULL"), false))
        } else if let Some(pair) = lookup_registered_code_ptr(target_ptr.expose_provenance()) {
            Ok(pair)
        } else {
            // SAFETY: Mode `-1`/`-2` supplies a candidate C-ABI code pointer.
            unsafe { coblang_dynload::ResolvedEntrySymbol::from_raw_code_ptr(target_ptr) }
                .map(|e| (e, String::from("PTR")))
                .ok_or_else(|| (String::from("NULL"), false))
        };

    let (entry, invoked_label) = match resolved {
        Ok(pair) => pair,
        Err((missing, is_entry_missing)) => {
            return handle_unresolved_call_invoke(
                &missing,
                is_entry_missing,
                has_on_exception,
                pushed_caller,
                (&caller_name, &site_file, site_line, &site_proc),
            );
        }
    };
    if entry.has_chaining() {
        return handle_chaining_call_invoke(pushed_caller);
    }
    if entry.is_nonrec_initial() && is_program_currently_active(&invoked_label) {
        return reject_recursive_initial_call(has_on_exception, pushed_caller);
    }

    // SAFETY: Validated `entry` and `decoded` parameter buffers matching target C/COBOL ABI.
    if let Ok(rc) = unsafe { execute_resolved_call_frame(&entry, invoked_label, decoded) } {
        finalize_call_invoke(rc, saved_rc, preserve_rc, pushed_caller, out_rc);
        0
    } else {
        if pushed_caller {
            with_c_abi_state(|st| {
                let _ = st.module_stack.pop();
            });
        }
        with_global_runtime(|rt| {
            rt.exceptions_mut()
                .raise_code(ExceptionCode::EcProgramNotFound);
        });
        -1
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
) -> bool {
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
            true
        } else {
            if let Some(top) = st.module_stack.last_mut()
                && site_line > 0
            {
                site_file.clone_into(&mut top.source_file);
                top.line = site_line;
            }
            false
        }
    })
}

/// Raises or reports `EC-PROGRAM-RECURSIVE-CALL` when a non-recursive `INITIAL` program is active.
///
/// # Arguments
///
/// * `has_on_exception` - Whether caller supplied `ON EXCEPTION`.
/// * `pushed_caller` - Whether a synthetic caller frame was pushed onto `module_stack`.
fn reject_recursive_initial_call(has_on_exception: bool, pushed_caller: bool) -> i32 {
    if pushed_caller {
        with_c_abi_state(|st| {
            let _ = st.module_stack.pop();
        });
    }
    if has_on_exception {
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
    let lossy = String::from_utf8_lossy(raw.get(..nul_cut).unwrap_or(&[]));
    let rtrimmed = lossy.trim_end_matches(' ');
    let trimmed = rtrimmed.trim_start_matches(' ');
    if !trimmed.is_empty()
        && rtrimmed.starts_with(' ')
        && std::env::var_os("COB_DISABLE_WARNINGS").is_none()
    {
        if let Some(loc) = current_runtime_file_line() {
            let _ = writeln!(
                io::stderr(),
                "libcob: {loc}: warning: '{rtrimmed}' literal includes leading spaces which are omitted"
            );
        } else {
            let _ = writeln!(
                io::stderr(),
                "libcob: warning: '{rtrimmed}' literal includes leading spaces which are omitted"
            );
        }
        let _ = io::stderr().flush();
    }
    trimmed.to_owned()
}

/// Pushes an [`ActiveModuleFrame`], invokes `entry`, pops the frame, and returns the 32-bit return code.
///
/// # Arguments
///
/// * `entry` - Resolved COBOL or C entrypoint.
/// * `invoked_label` - Invoked module / `ENTRY` identifier.
/// * `decoded` - Unpacked call arguments and frame-owned buffers.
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
    let c_words = decoded.c_arg_words;
    let is_c_companion = entry.target_kind() == ResolvedTargetKind::CompanionC;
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
            entry.call_with_args(&c_words)
        } else {
            entry.call_cobol_or_c(&c_words)
        }
    };
    coblang_rt_leave_call();
    with_c_abi_state(|st| {
        if let Some(popped) = st.module_stack.pop() {
            cob_call_params.store(popped.prev_call_params, Ordering::SeqCst);
        }
    });
    let ret64 = call_res?;
    with_c_abi_state(|st| {
        st.last_raw_ret64 = ret64.cast_unsigned();
    });
    let [b0, b1, b2, b3, ..] = ret64.to_le_bytes();
    Ok(i32::from_le_bytes([b0, b1, b2, b3]))
}

/// Restores caller stack frame and stores callee return code into `*out_rc` and `RETURN-CODE`.
///
/// # Arguments
///
/// * `rc` - Raw integer status returned by the callee.
/// * `saved_rc` - Caller's `RETURN-CODE` prior to invocation.
/// * `preserve_rc` - When `true`, restores `saved_rc` into `RETURN-CODE` (`CALL ... RETURNING` / UDF).
/// * `pushed_caller` - Whether a synthetic caller frame was pushed onto `module_stack`.
/// * `out_rc` - Optional output pointer receiving `rc`.
#[expect(
    unsafe_code,
    reason = "Audited write to validated optional `out_rc` pointer."
)]
fn finalize_call_invoke(
    rc: i32,
    saved_rc: i32,
    preserve_rc: bool,
    pushed_caller: bool,
    out_rc: *mut i32,
) {
    if pushed_caller {
        with_c_abi_state(|st| {
            let _ = st.module_stack.pop();
        });
    }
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
fn resolve_dynamic_cached(
    target_name: String,
    caller_opt: Option<&str>,
    external_only: bool,
) -> Result<(coblang_dynload::ResolvedEntrySymbol, String), (String, bool)> {
    let env_lib = std::env::var("COB_LIBRARY_PATH").ok();
    if external_only {
        return resolve_dynamic_module_external_only(&target_name, env_lib.as_deref())
            .map(|e| (e, target_name.clone()))
            .map_err(|err| (target_name, is_entry_point_missing_error(&err)));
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
        .map(|e| (e, target_name.clone()))
        .map_err(|err| {
            let entry_missing = is_entry_point_missing_error(&err);
            if !entry_missing {
                with_c_abi_state(|st| {
                    let _ = st.unresolved_cache.insert(cache_key);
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
        let explicit_cp = cob_call_params.load(Ordering::SeqCst);
        if let Ok(explicit_n) = usize::try_from(explicit_cp)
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
    with_c_abi_state(|st| {
        if let Some(popped) = st.module_stack.pop() {
            cob_call_params.store(popped.prev_call_params, Ordering::SeqCst);
            if popped.pushed_root_caller {
                let _ = st.module_stack.pop();
            }
        }
    });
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
    // SAFETY: Validated non-null `dst`/`src` and caller guarantees `len` non-overlapping bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(src, dst, len);
    }
}

/// Looks up 1-based parameter `(ptr, size, attr, const_kind)` from the active frame.
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[must_use]
fn inspect_active_param(num: i32) -> Option<(usize, usize, CobFieldAttr, u8)> {
    let idx = usize::try_from(num.checked_sub(1)?).ok()?;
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
            if let Some(p0) = parts.next()
                && prog_name.is_empty()
            {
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
    inspect_active_param(num).map_or(-1, |(_, _, _, ck)| i32::from(ck))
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
    if std::env::var_os("COB_DISABLE_WARNINGS").is_some() {
        return;
    }
    if let Some(loc) = current_runtime_file_line() {
        let _ = writeln!(io::stderr(), "libcob: {loc}: warning: {body}");
    } else {
        let _ = writeln!(io::stderr(), "libcob: warning: {body}");
    }
    let _ = io::stderr().flush();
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
    let is_const_literal = ck == 1 || (ck == 2 && attr.field_type == COB_TYPE_NUMERIC_DISPLAY);
    if is_const_literal {
        emit_c_api_runtime_warning(&format!(
            "cob_put_s64_param: attempt to over-write constant parameter {num} with '{val}'"
        ));
        return -1;
    }
    if ptr == 0 || sz == 0 || !is_numeric_cob_type(attr.field_type) {
        return -1;
    }
    let field_desc = cob_attr_to_move_desc(sz, attr);
    let scale = coblang_common::ScaleFactor::try_new(attr.scale.clamp(-38, 38))
        .unwrap_or(coblang_common::ScaleFactor::ZERO);
    let scaled_val = FixedDecimal::from_i128_scaled(i128::from(val), scale);
    // SAFETY: Non-literal `ptr` (`BY REFERENCE` or temporary `BY CONTENT`/`BY VALUE` copy) with `sz > 0`.
    let dst = unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, sz) };
    if store_decimal_to_field(
        &scaled_val,
        dst,
        &field_desc,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )
    .is_ok()
    {
        0
    } else {
        -1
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
    if charbuf.is_null() {
        let out = cob_malloc(trimmed.len().saturating_add(1)).cast::<u8>();
        if out.is_null() {
            return core::ptr::null_mut();
        }
        // SAFETY: `cob_malloc` returned `trimmed.len() + 1` zero-initialized bytes.
        unsafe {
            if !trimmed.is_empty() {
                core::ptr::copy_nonoverlapping(trimmed.as_ptr(), out, trimmed.len());
            }
            *out.add(trimmed.len()) = 0;
        }
        return out.cast::<c_char>();
    }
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
    if ck == 1 {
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
        if let (Some(d), Some(s)) = (dst.get_mut(start..), src.get(..copy_n)) {
            d.copy_from_slice(s);
        }
    } else if let (Some(d), Some(s)) = (dst.get_mut(..copy_n), src.get(..copy_n)) {
        d.copy_from_slice(s);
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
    // SAFETY: Validated non-null `ptr` with `sz` bytes.
    let raw = unsafe { core::slice::from_raw_parts(ptr as *const u8, sz) };
    if buf.is_null() {
        let out = cob_malloc(sz.saturating_add(1)).cast::<u8>();
        if out.is_null() {
            return core::ptr::null_mut();
        }
        // SAFETY: `cob_malloc` returned `sz + 1` zero-initialized bytes.
        unsafe {
            if sz > 0 {
                core::ptr::copy_nonoverlapping(raw.as_ptr(), out, sz);
            }
            *out.add(sz) = 0;
        }
        return out.cast::<c_void>();
    }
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
    if ck != 0 || ptr == 0 || sz == 0 {
        return;
    }
    // SAFETY: Validated non-null `buf` and writable `ptr[..sz]`.
    let src = unsafe { core::slice::from_raw_parts(buf.cast::<u8>(), len) };
    // SAFETY: `ck == 0` (`BY REFERENCE`), non-null `ptr`, and `sz > 0`.
    let dst = unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, sz) };
    dst.fill(b' ');
    let copy_n = src.len().min(sz);
    if let (Some(d), Some(s)) = (dst.get_mut(..copy_n), src.get(..copy_n)) {
        d.copy_from_slice(s);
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
    let _ = caller_name;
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
            .map_or(0, |&(_, _, ck)| i32::from(ck))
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
    if attr.field_type == COB_TYPE_GROUP || attr.field_type == COB_TYPE_ALPHANUMERIC {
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
    // SAFETY: Validated non-null `f`.
    if unsafe { cob_get_field_constant(f) } != 0 {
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
    if is_numeric_cob_type(attr.field_type) {
        let s = String::from_utf8_lossy(src_bytes);
        let Ok(parsed_val) = FixedDecimal::parse_str(s.trim()) else {
            return -1;
        };
        let field_desc = cob_attr_to_move_desc(fld.size, attr);
        // SAFETY: Writable `fld.data[..fld.size]`.
        let dst = unsafe { core::slice::from_raw_parts_mut(fld.data, fld.size) };
        return if store_decimal_to_field(
            &parsed_val,
            dst,
            &field_desc,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
        )
        .is_ok()
        {
            0
        } else {
            -1
        };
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
    let _ = DigitCount::ONE;
    0
}

/// Symbolic field lookup stub (`cob_get_field_value`), returning `1` when DWARF/symbol table is absent.
///
/// # Arguments
///
/// * `mod_name` - Optional module name C string pointer.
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
    let _ = (mod_name, expr);
    if !buf.is_null() && buflen > 0 {
        // SAFETY: Validated non-null `buf` and `buflen > 0`.
        unsafe {
            *buf = 0;
        }
    }
    1
}

/// Symbolic field store stub (`cob_put_field_value`), returning `1` when symbolic table is absent.
///
/// # Arguments
///
/// * `mod_name` - Optional module name C string pointer.
/// * `expr` - Symbolic COBOL field expression C string pointer.
/// * `buflen` - Byte length of `buf`.
/// * `buf` - Source C string buffer.
///
/// # Safety
///
/// Safe for nullable C string pointers.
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
    let _ = (mod_name, expr, buflen, buf);
    1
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
    let m = unsafe { c_str_or_empty(mod_name) };
    // SAFETY: Validated non-null `expr`.
    let e = unsafe { c_str_or_empty(expr) };
    with_c_abi_state(|st| st.watchpoints.push((m, e, String::new())));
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
        let _ = crate::m12_abi::coblang_rt_m12_leave_module();
    }
    for (src, mod_id) in popped.iter().rev() {
        #[expect(
            unsafe_code,
            reason = "Restores temporarily inspected `m12_abi` module stack entries."
        )]
        // SAFETY: `mod_id` and `src` are valid Rust `String` byte slices.
        unsafe {
            let _ = crate::m12_abi::coblang_rt_m12_enter_module(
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
        let copy_n = src.len().min(cap);
        let fill = if (flags & 4) != 0 { 0_u8 } else { b' ' };
        // SAFETY: Validated non-null `name_buf` and `cap > 0`.
        let dst = unsafe { core::slice::from_raw_parts_mut(name_buf, cap) };
        if let (Some(d_head), Some(s_head)) = (dst.get_mut(..copy_n), src.get(..copy_n)) {
            d_head.copy_from_slice(s_head);
        }
        if let Some(tail) = dst.get_mut(copy_n..) {
            tail.fill(fill);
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
            let _ = with_c_abi_state(|st| st.gpi_handles.remove(&handle_in));
            // SAFETY: Offset `8..16` inside `param_block` is `cblte-gpi-handle`.
            unsafe {
                core::ptr::write_unaligned(param_block.add(8).cast::<usize>(), 0);
            }
            0
        }
        _ => 255,
    }
}
