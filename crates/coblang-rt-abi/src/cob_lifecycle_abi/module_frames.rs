//! Cohesive `module_frames` submodule for `cob_lifecycle_abi`.

use super::runtime_context::c_str_or_empty;

use super::signals_and_wasm_unwind::is_unresolved_entry_point_for_target;

use super::{
    ACTIVE_JMP_ENV, ACTIVE_JMP_FN, ActiveModuleFrame, GLOBAL_RUNTIME_TOKEN, HostStderrWriter,
    ScalarParamAttr, SiglongjmpBridgeFn, UNCONSUMED_C_CALLEE_CP, WASM_EXCEPTION_CHECK_DEPTH,
    WASM_PENDING_JMP_CODE, cob_call_params, ensure_env_preloads_loaded,
    has_pending_wasm_exception_jump, record_signal_stmt_location, with_c_abi_state,
};

#[cfg(windows)]
use super::{
    cob_enter_exception_check, cob_finish_exception_check, cob_leave_exception_check,
    win32_fiber_exception,
};

use crate::cob_types::{
    COB_FLAG_HAVE_SIGN, COB_FLAG_REAL_BINARY, COB_TYPE_NUMERIC_BINARY, CobField, CobFieldAttr,
    CobModule, cob_attr_to_move_desc,
};

use crate::m11_abi::cob_malloc;

use crate::{coblang_rt_enter_call, coblang_rt_leave_call, coblang_rt_prepare_stop_run};

use coblang_dynload::{
    ResolvedTargetKind, lookup_registered_code_ptr, resolve_dynamic_module_for_caller,
};

use coblang_rt_core::exceptions::{ExceptionCode, ExceptionSeverity};

use coblang_rt_core::with_global_runtime;

use std::ffi::{CString, c_char, c_void};

use std::io::Write;

use std::sync::atomic::Ordering;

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

/// Executes `cob_call_with_exception_check` on Windows using a same-thread Win32 fiber.
///
/// Ensures `STOP RUN`, fatal COBOL runtime errors, and `SIGSEGV` signal handlers return to the C
/// host without `RtlUnwindEx` unwinding across nounwind Rust `extern "C"` frames.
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
pub(super) fn invoke_zero_arg_code_ptr(code_addr: usize) {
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
pub(super) fn cob_call_error_to_dyn_writer(err_stream: &mut dyn Write) -> i32 {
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
pub(super) fn is_physical_cancel_enabled() -> bool {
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
pub(super) unsafe fn extract_field_module_cstr(f: *const CobField) -> Option<CString> {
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
    u32::try_from(index).map_or(0, crate::field_abi::coblang_rt_get_switch)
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
pub(super) fn native_s32_spec_bytes() -> Vec<u8> {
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
pub(super) unsafe fn latch_cobol_returning_packet(payload: *mut u64) -> *mut u8 {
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
