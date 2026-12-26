//! Clean-room C-ABI lifecycle, module-frame, subprogram resolution/invocation, signal regime,
//! stdio redirection, parameter/field C-API inspection, and `cob_alloc_base` entrypoints.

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

/// Submodule `call_resolution_abi` of `cob_lifecycle_abi`.
mod call_resolution_abi;

/// Submodule `cob_field_params` of `cob_lifecycle_abi`.
mod cob_field_params;

/// Submodule `module_frames` of `cob_lifecycle_abi`.
mod module_frames;

/// Submodule `runtime_context` of `cob_lifecycle_abi`.
mod runtime_context;

/// Submodule `signals_and_wasm_unwind` of `cob_lifecycle_abi`.
mod signals_and_wasm_unwind;

/// Submodule `watch_and_gpi` of `cob_lifecycle_abi`.
mod watch_and_gpi;

/// Submodule `watch_and_gpi_part2` of `cob_lifecycle_abi`.
mod watch_and_gpi_part2;

use coblang_dynload::lookup_registered_code_ptr;

use coblang_pic::InspectMatchKind;

use coblang_rt_core::with_global_runtime;

use std::collections::{BTreeMap, BTreeSet};

use std::ffi::{CString, c_char, c_int, c_void};

use std::fs::File;

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU8, AtomicU64, AtomicUsize};

pub use self::call_resolution_abi::{
    binary_by_val_uses_be_tail, coblang_rt_cancel_by_slice, coblang_rt_copy_cli_arg,
    coblang_rt_current_narg, coblang_rt_get_call_param, current_m12_caller_id,
    current_m12_module_id, current_runtime_file_line, effective_builtin_be_flag,
    is_program_currently_active,
};

use self::call_resolution_abi::handle_unresolved_call_invoke;

pub use self::cob_field_params::{
    cob_get_name_line, cob_get_num_params, cob_get_param_constant, cob_get_param_digits,
    cob_get_param_right, cob_get_param_scale, cob_get_param_sign, cob_get_param_size,
    cob_get_param_type, cob_get_s64_param, cob_put_s64_param, coblang_rt_call_invoke,
    coblang_rt_pop_call_frame, coblang_rt_push_call_frame, coblang_rt_raw_copy,
};

use self::cob_field_params::{
    decode_and_warn_call_target, push_or_update_caller_frame, resolve_dynamic_cached,
};

#[cfg(windows)]
pub use self::module_frames::cob_call_with_exception_check_win32;

pub use self::module_frames::{
    cob_alloc_base, cob_call, cob_call_c_host, cob_call_entry_vec, cob_call_error,
    cob_call_error_to_writer, cob_call_field, cob_cancel, cob_cancel_field, cob_func,
    cob_get_switch, cob_module_enter, cob_module_leave, cob_resolve, cob_set_location,
    cob_set_switch, cob_stop_run, run_registered_error_procs, run_registered_exit_procs_once,
    try_intercept_stop_run_or_fatal,
};

pub use self::runtime_context::{
    c_abi_runtime_state, cob_check_version, cob_current_module_ptr, cob_init_c_abi,
    cob_init_nomain, current_c_abi_thread_epoch, ensure_env_preloads_loaded,
    has_pending_wasm_exception_jump, libcob_version, record_signal_stmt_location,
    should_exit_on_unhandled_call_error, with_c_abi_state, with_c_abi_thread_state,
};

use self::runtime_context::{c_str_or_empty, split_caller_and_loc};

#[cfg(target_family = "wasm")]
pub use self::signals_and_wasm_unwind::try_read_wasi_redirected_stdin_line;

pub use self::signals_and_wasm_unwind::{
    cob_call_checked_inner, cob_enter_exception_check, cob_finish_exception_check, cob_getenv,
    cob_last_exit_code, cob_last_runtime_error, cob_leave_exception_check, cob_runtime_hint_msg,
    cob_set_runtime_option, cob_sig_handler, cob_tidy_c_abi, cob_unsetenv, inspect_stdout_io_error,
    open_stderr_tee_pipe_with, record_exception_check_diag_text, set_in_fatal_sig_dump_for_test,
    start_exception_check_stderr_tee_with,
};

pub use self::watch_and_gpi::{
    cob_get_field_constant, cob_get_field_digits, cob_get_field_scale, cob_get_field_sign,
    cob_get_field_size, cob_get_field_str, cob_get_field_str_buffered, cob_get_field_type,
    cob_get_grp_param, cob_get_param_field, cob_get_picx_param, cob_put_field_str,
    cob_put_grp_param, cob_put_picx_param, lookup_live_symbol_name_by_addr,
};

pub use self::watch_and_gpi_part2::{
    CBL_GET_PROGRAM_INFO, cob_get_field_value, cob_put_field_value, cob_watch_check,
    cob_watch_field_value, coblang_rt_register_static_entry, reset_all_static_tu_entries,
    restore_static_tu_entries,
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
    pub(super) fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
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

/// Pointer-free scalar copy of `CobFieldAttr` stored in [`ActiveModuleFrame`] so [`CAbiRuntimeState`] is `Send`.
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

/// Active module call-frame metadata pushed by [`cob_module_enter`] or [`cob_call`].
#[derive(Debug, Clone, Default)]
pub struct ActiveModuleFrame {
    /// Raw address of caller's `CobModule` (`0` when synthesized by [`cob_call`]).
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
    /// Active `CobModule` / [`cob_call`] frame stack.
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
    /// Thread-local `CobModule` / [`cob_call`] frame stack.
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

thread_local! {
    /// Lazy thread-local [`CAbiThreadState`] auto-initialized on foreign `pthread` / Win32 threads.
    static C_ABI_TLS: std::cell::RefCell<Option<CAbiThreadState>> =
        const { std::cell::RefCell::new(None) };
}

/// 32-byte-aligned stack anchor forcing LLVM `X86FrameLowering` to emit dynamic stack realignment
/// (`and $-32, %esp`) on 32-bit `i686` Linux signal trampolines before SSE2 dump formatting runs.
#[repr(align(32))]
struct SignalStackRealignAnchor([u8; 32]);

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

/// Standard output writer routing through `rt_stdout()` and honoring
/// `cob_set_runtime_option` / `COB_STDOUT_FILE` on WebAssembly targets.
#[derive(Debug, Default, Clone, Copy)]
pub struct HostStdoutWriter;

/// Standard error writer routing through `rt_stderr()` and honoring
/// `cob_set_runtime_option` / `COB_STDERR_FILE` on WebAssembly targets.
#[derive(Debug, Default, Clone, Copy)]
pub struct HostStderrWriter;

/// Decoded call-site argument bundle produced by `unpack_call_meta`.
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

/// Whether the caller of [`coblang_rt_call_invoke`] attached an inline `ON EXCEPTION` handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallExceptionClause {
    /// No inline `ON EXCEPTION` handler (`!has_on_exception`).
    Absent,
    /// Inline `ON EXCEPTION` handler is present.
    Present,
}

/// Records whether [`push_or_update_caller_frame`] pushed a temporary synthetic caller frame onto `module_stack`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallerFramePushState {
    /// Existing top-of-stack caller frame was updated in place (or caller name was empty).
    UpdatedExisting,
    /// A synthetic root caller frame was pushed and must be popped when the call completes.
    PushedSyntheticRoot,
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
