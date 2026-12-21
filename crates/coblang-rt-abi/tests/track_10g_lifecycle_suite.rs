//! Comprehensive integration test suite covering `cob_lifecycle_abi` (`libcob.h` C-ABI lifecycle,
//! signal/exception-check guards, module stack, parameter accessors, field helpers, symbolic
//! field/watchpoint APIs, and `CBL_GET_PROGRAM_INFO`).

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, MutexGuard, OnceLock};

use coblang_dynload::{
    ContainedVisibility, ResolvedEntrySymbol, register_containment_rule_global,
    register_entry_owner_global, register_in_binary_module,
};
use coblang_rt::cob_builtins_abi::{COB_X91_FILE_BRIDGE_MAGIC, CobX91FileBridge};
use coblang_rt::cob_lifecycle_abi::{
    CAbiRuntimeState, CBL_GET_PROGRAM_INFO, COB_SET_RUNTIME_RESCAN_ENV,
    COB_SET_RUNTIME_STDERR_FILE, COB_SET_RUNTIME_STDIN_FILE, COB_SET_RUNTIME_STDOUT_FILE,
    ScalarParamAttr, cob_alloc_base, cob_call, cob_call_c_host, cob_call_checked_inner,
    cob_call_entry_vec, cob_call_error, cob_call_error_to_writer, cob_call_params, cob_cancel,
    cob_check_version, cob_current_module_ptr, cob_enter_exception_check,
    cob_finish_exception_check, cob_func, cob_get_field_constant, cob_get_field_digits,
    cob_get_field_scale, cob_get_field_sign, cob_get_field_size, cob_get_field_str,
    cob_get_field_str_buffered, cob_get_field_type, cob_get_field_value, cob_get_grp_param,
    cob_get_name_line, cob_get_num_params, cob_get_param_constant, cob_get_param_digits,
    cob_get_param_field, cob_get_param_right, cob_get_param_scale, cob_get_param_sign,
    cob_get_param_size, cob_get_param_type, cob_get_picx_param, cob_get_s64_param, cob_getenv,
    cob_init_c_abi, cob_init_nomain, cob_last_exit_code, cob_last_runtime_error,
    cob_leave_exception_check, cob_module_enter, cob_module_leave, cob_put_field_str,
    cob_put_field_value, cob_put_grp_param, cob_put_picx_param, cob_put_s64_param, cob_resolve,
    cob_runtime_hint_msg, cob_set_location, cob_set_runtime_option, cob_sig_handler, cob_stop_run,
    cob_tidy_c_abi, cob_unsetenv, cob_watch_check, cob_watch_field_value, coblang_rt_call_invoke,
    coblang_rt_cancel_by_slice, coblang_rt_copy_cli_arg, coblang_rt_current_narg,
    coblang_rt_get_call_param, coblang_rt_pop_call_frame, coblang_rt_push_call_frame,
    coblang_rt_raw_copy, current_m12_caller_id, current_m12_module_id, current_runtime_file_line,
    ensure_env_preloads_loaded, is_program_currently_active, open_stderr_tee_pipe_with,
    record_signal_stmt_location, run_registered_error_procs, run_registered_exit_procs_once,
    should_exit_on_unhandled_call_error, start_exception_check_stderr_tee_with,
    try_intercept_stop_run_or_fatal, with_c_abi_state,
};
use coblang_rt::cob_types::{
    COB_FLAG_BINARY_SWAP, COB_FLAG_HAVE_SIGN, COB_FLAG_REAL_BINARY, COB_FLAG_SIGN_SEPARATE,
    COB_TYPE_ALPHANUMERIC, COB_TYPE_GROUP, COB_TYPE_NUMERIC_BINARY, COB_TYPE_NUMERIC_COMP5,
    COB_TYPE_NUMERIC_DISPLAY, COB_TYPE_NUMERIC_DOUBLE, COB_TYPE_NUMERIC_EDITED,
    COB_TYPE_NUMERIC_FLOAT, COB_TYPE_NUMERIC_PACKED, CobField, CobFieldAttr, CobFile, CobModule,
};
use coblang_rt::m11_abi::cob_free;
use coblang_rt_core::exceptions::{ExceptionCode, ExceptionRecord, ProfileNodeKind};
use coblang_rt_core::fileio_wire::{
    FileConnectorWireSpec, WireAssignKind, WireConnectorIdentity, encode_file_connector_spec,
};
use coblang_rt_core::with_global_runtime;

/// Serializes process-global runtime state across tests in this suite.
fn serial_lock() -> MutexGuard<'static, ()> {
    /// Process-wide test serialization mutex.
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[expect(
    unsafe_code,
    reason = "Standard C `fopen`/`fclose`/`signal` declarations for C-ABI lifecycle tests."
)]
// SAFETY: Standard C library signatures present in both POSIX `libc` and Windows UCRT.
unsafe extern "C" {
    /// Opens `path` with `mode` returning a C `FILE *`.
    ///
    /// # Arguments
    ///
    /// * `path` - File path C string.
    /// * `mode` - Open mode C string.
    fn fopen(path: *const c_char, mode: *const c_char) -> *mut c_void;
    /// Closes an open C `FILE *`.
    ///
    /// # Arguments
    ///
    /// * `stream` - Open `FILE *`.
    fn fclose(stream: *mut c_void) -> c_int;
    /// Installs C signal handler.
    ///
    /// # Arguments
    ///
    /// * `sig` - Signal number.
    /// * `handler` - Handler address.
    fn signal(sig: c_int, handler: usize) -> usize;
}

/// Bridge callback passed to `cob_enter_exception_check` recording `val` into `*env` across Unix and Windows.
///
/// # Arguments
///
/// * `env` - Pointer to a stack `c_int` / `usize` slot.
/// * `val` - Non-zero jump status (`1`, `2`, or `4`).
#[expect(
    unsafe_code,
    reason = "Writes jump code into stack slot passed via `cob_enter_exception_check`."
)]
extern "C" fn test_siglongjmp_bridge(env: *mut c_void, val: c_int) {
    if !env.is_null() {
        // SAFETY: `env` points to a valid aligned stack `c_int` or `usize` slot in the caller frame.
        unsafe {
            *env.cast::<c_int>() = val;
        }
    }
}

/// Compiles `c_src` into a dynamically loadable shared object `out_dso` (`cc -shared` on Unix, `cl.exe /LD` on MSVC).
///
/// # Arguments
///
/// * `c_src` - C source file path.
/// * `out_dso` - Output `.so`/`.dylib`/`.dll` path.
fn compile_test_c_shared(c_src: &std::path::Path, out_dso: &std::path::Path) -> bool {
    #[cfg(not(target_env = "msvc"))]
    {
        std::process::Command::new("cc")
            .args(["-shared", "-fPIC"])
            .arg(c_src)
            .arg("-o")
            .arg(out_dso)
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(target_env = "msvc")]
    {
        let work_dir = out_dso
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        std::process::Command::new("cl.exe")
            .current_dir(work_dir)
            .args(["/nologo", "/MD", "/LD"])
            .arg(c_src)
            .arg(format!("/Fe{}", out_dso.display()))
            .status()
            .is_ok_and(|s| s.success())
    }
}

/// Custom dummy signal handler for `COB_SIGNAL_REGIME=1` preservation test.
///
/// # Arguments
///
/// * `_sig` - Signal number.
const extern "C" fn custom_noop_sig_handler(_sig: c_int) {}

/// Zero-arg COBOL-style in-binary test target returning `77`.
const extern "C" fn target_ret77() -> i32 {
    77
}

/// Uniform COBOL dispatcher thunk returning `77`.
///
/// # Arguments
///
/// * `_argc` - Argument count.
/// * `_argv` - Argument word vector.
///
/// # Safety
///
/// Conforms to `CobolThunkFn`; ignores `_argv`.
#[expect(unsafe_code, reason = "Conforms to `CobolThunkFn` signature.")]
const unsafe extern "C" fn thunk_ret77(_argc: i32, _argv: *const u64) -> i64 {
    77
}

/// Error-proc target consuming the error (`RETURN-CODE == 0`).
const extern "C" fn err_proc_consume() -> i32 {
    0
}

/// Error-proc target declining the error (`rc == 5`).
const extern "C" fn err_proc_decline() -> i32 {
    5
}

/// Companion C function reading parameter metadata while active on `module_stack`.
extern "C" fn companion_c_inspector() -> i32 {
    let n = cob_get_num_params();
    let mut pname = [0 as c_char; 32];
    let mut pline = 0_i32;
    #[expect(
        unsafe_code,
        reason = "Queries `cob_get_name_line` inside active C callee."
    )]
    // SAFETY: `pname` has 32 writable bytes and `pline` is valid `i32`.
    unsafe {
        let _ignored = cob_get_name_line(pname.as_mut_ptr(), &raw mut pline);
    }
    n + pline
}

/// Packs an explicit-metadata `mw` word matching `lower_m11` / `push_explicit_meta_arg`.
/// Bitmask of endianness and `BY VALUE` copy-pointer flags in [`pack_explicit_meta`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExplicitMetaFlags(u64);

impl ExplicitMetaFlags {
    /// Native little-endian direct argument word.
    const NONE: Self = Self(0);
    /// Big-endian binary storage (`bit 56`).
    const BIG_ENDIAN: Self = Self(1_u64 << 56);
    /// `BY VALUE` temporary copy-buffer pointer (`bit 57`).
    const BY_VAL_COPY: Self = Self(1_u64 << 57);
}

/// Helper `pack_explicit_meta`.
///
/// # Arguments
///
/// * `sz` - Test `u32` sz argument.
/// * `ftype` - Test `u8` ftype argument.
/// * `digits` - Test `u8` digits argument.
/// * `scale` - Test `i8` scale argument.
/// * `const_kind` - Test `u8` const kind argument.
/// * `flags` - Endianness and `BY VALUE` copy-buffer [`ExplicitMetaFlags`].
/// * `attr_bits` - Test `u8` attr bits argument.
fn pack_explicit_meta(
    sz: u32,
    ftype: u8,
    digits: u8,
    scale: i8,
    const_kind: u8,
    flags: ExplicitMetaFlags,
    attr_bits: u8,
) -> u64 {
    let biased_scale = if scale == 0 {
        0_u64
    } else {
        u64::try_from(i16::from(scale) + 64).unwrap_or(0) & 0x7F
    };
    (1_u64 << 63)
        | (u64::from(sz))
        | (u64::from(ftype) << 32)
        | (u64::from(digits & 0x3F) << 40)
        | (biased_scale << 46)
        | (u64::from(const_kind & 0x07) << 53)
        | flags.0
        | (u64::from(attr_bits & 0x1F) << 58)
}

/// Spawns this test binary in an isolated single-threaded subprocess for process-exit / signal / `argv` tests.
///
/// # Arguments
///
/// * `mode` - Test `&str` mode argument.
/// * `extra_args` - Test `&[&str]` extra args argument.
/// * `cwd` - Test `Option<&std::path::Path>` cwd argument.
fn run_lifecycle_worker(mode: &str, extra_args: &[&str], cwd: Option<&std::path::Path>) -> i32 {
    let Ok(exe) = std::env::current_exe() else {
        return -1;
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.env("TRACK_10G_LIFECYCLE_WORKER", mode);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.arg("--test-threads=1");
    cmd.arg("--ignored");
    for a in extra_args {
        cmd.arg(a);
    }
    cmd.output()
        .ok()
        .and_then(|o| o.status.code())
        .unwrap_or(-1)
}

/// Executes the `"longjmp_checks"` isolated worker modes (`STOP RUN`, `EC-*`, and `SIGSEGV`).
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Executes C-ABI exception-check bridge interception tests."
)]
fn run_longjmp_checks_worker() {
    with_c_abi_state(|st| st.stop_run_exit_enabled = false);
    let mut captured: c_int = 0;
    // SAFETY: Stack `captured` valid across `try_intercept_stop_run_or_fatal`.
    unsafe {
        cob_enter_exception_check((&raw mut captured).cast(), Some(test_siglongjmp_bridge));
        try_intercept_stop_run_or_fatal(None);
        assert_eq!(cob_leave_exception_check(captured), 1);
    }
    for loc_str in ["", "MOD; PARA; 9"] {
        captured = 0;
        // SAFETY: Stack `captured` valid across `try_intercept_stop_run_or_fatal`.
        unsafe {
            cob_enter_exception_check((&raw mut captured).cast(), Some(test_siglongjmp_bridge));
            with_global_runtime(|rt| {
                rt.exceptions_mut().raise(ExceptionRecord {
                    code: ExceptionCode::EcProgramRecursiveCall,
                    statement: String::from("CALL"),
                    location: String::from(loc_str),
                    file_name: String::new(),
                });
            });
            let _ignored = std::io::Write::write_all(
                &mut std::io::stderr(),
                b"libcob: error: synthetic teed error\nlibcob: f.cob:4: error: synthetic loc error\nlibcob: \nplain line\n",
            );
            let _ignored = std::io::Write::flush(&mut std::io::stderr());
            try_intercept_stop_run_or_fatal(Some(1));
            assert_eq!(cob_leave_exception_check(captured), -1);
        }
    }
    // Also exercise `teed_diag == Some(...)` with `jmp_code != 2` (`jmp_code == 1`).
    captured = 0;
    // SAFETY: Stack `captured` valid across `try_intercept_stop_run_or_fatal`.
    unsafe {
        cob_enter_exception_check((&raw mut captured).cast(), Some(test_siglongjmp_bridge));
        let _ignored =
            std::io::Write::write_all(&mut std::io::stderr(), b"libcob: error: non_fatal_jmp\n");
        let _ignored = std::io::Write::flush(&mut std::io::stderr());
        try_intercept_stop_run_or_fatal(Some(0));
        assert_eq!(cob_leave_exception_check(captured), 1);
    }
    captured = 0;
    // SAFETY: Stack `captured` valid across `cob_sig_handler(11)`.
    unsafe {
        cob_enter_exception_check((&raw mut captured).cast(), Some(test_siglongjmp_bridge));
        cob_sig_handler(11);
        assert_eq!(cob_leave_exception_check(captured), -3);
    }
}

/// Worker test executed inside isolated single-threaded child processes.
#[test]
#[ignore = "invoked via --ignored in isolated single-threaded subprocess"]
#[expect(
    unsafe_code,
    reason = "Executes single-threaded exit, signal, and `setjmp`/`longjmp` tests."
)]
fn lifecycle_isolated_worker() {
    let _serial = serial_lock();
    let Ok(mode) = std::env::var("TRACK_10G_LIFECYCLE_WORKER") else {
        return;
    };
    match mode.as_str() {
        "argv_redir" => with_c_abi_state(|st| {
            st.apply_argv_stderr_redirection_if_present();
            st.restore_redirected_stdio();
        }),
        "check_ver_exit" => {
            with_c_abi_state(|st| st.stop_run_exit_enabled = true);
            // SAFETY: Valid C strings; exits with code 1.
            unsafe {
                let _ignored = cob_check_version(c"badprog.cob".as_ptr(), c"3.1.2".as_ptr(), 0);
            }
        }
        "sigpipe_exit" | "sigsegv_exit" => {
            with_c_abi_state(|st| {
                st.stop_run_exit_enabled = true;
                st.reset();
            });
            if mode == "sigpipe_exit" {
                record_signal_stmt_location("sig.cob:7");
                cob_sig_handler(13);
            } else {
                cob_sig_handler(11);
            }
        }
        "stop_run_exit" => {
            with_c_abi_state(|st| st.stop_run_exit_enabled = true);
            cob_stop_run(19);
        }
        "c_entry_uninit_exit" => run_c_entry_uninit_exit_worker(),
        "c_host_unres_exit" => {
            // SAFETY: Valid null argv init; exits with code 1 on missing module.
            unsafe {
                cob_init_c_abi(0, core::ptr::null());
                let _ignored = cob_call_c_host(c"NO_SUCH_MOD_10G".as_ptr(), 0, core::ptr::null());
            }
        }
        "copy_cli_chaining_exit" => {
            with_c_abi_state(|st| {
                st.stop_run_exit_enabled = true;
                st.set_c_host_active();
            });
            coblang_rt::coblang_rt_enter_call();
            // SAFETY: Exits with status 1 because `call_depth > 0`.
            unsafe {
                let _ignored = coblang_rt_copy_cli_arg(1, core::ptr::null_mut(), 0);
            }
        }
        "cancel_active_exit" => {
            with_c_abi_state(|st| {
                st.stop_run_exit_enabled = true;
                st.set_c_host_active();
            });
            register_in_binary_module("ACT_CANCEL_10G", ResolvedEntrySymbol::from_fn(target_ret77));
            // SAFETY: Push active frame then cancel active module -> exits with status 1.
            unsafe {
                let _ignored = coblang_rt_push_call_frame(
                    c"CALLER".as_ptr(),
                    c"ACT_CANCEL_10G".as_ptr(),
                    0,
                    core::ptr::null(),
                );
                coblang_rt_cancel_by_slice(b"ACT_CANCEL_10G".as_ptr(), 14);
            }
        }
        "unres_invoke_exit" | "chaining_invoke_exit" => {
            with_c_abi_state(|st| {
                st.stop_run_exit_enabled = true;
                st.set_c_host_active();
            });
            let (name, len) = if mode == "unres_invoke_exit" {
                (b"MISSING_10G".as_ptr(), 11)
            } else {
                register_in_binary_module(
                    "CHAIN_EXIT_10G",
                    ResolvedEntrySymbol::from_fn(target_ret77)
                        .with_program_flags(coblang_dynload::EntryProgramFlags::CHAINING),
                );
                (b"CHAIN_EXIT_10G".as_ptr(), 14)
            };
            // SAFETY: Valid caller C string and target byte slice; exits with status 1.
            unsafe {
                let _ignored = coblang_rt_call_invoke(
                    c"MAIN\tt.cob:3".as_ptr(),
                    name,
                    len,
                    0,
                    0,
                    core::ptr::null(),
                    core::ptr::null_mut(),
                );
            }
        }
        "longjmp_checks" => run_longjmp_checks_worker(),
        _ => {}
    }
}

/// Subprocess worker arm verifying uninitialized C-entry `exit(1)` when implicit init is disabled.
#[expect(
    unsafe_code,
    reason = "Invokes `coblang_rt_push_call_frame` with null C-entry sentinels."
)]
fn run_c_entry_uninit_exit_worker() {
    with_c_abi_state(|st| {
        st.reset();
        st.stop_run_exit_enabled = true;
    });
    coblang_rt::set_run_unit_initialized(false);
    coblang_rt::coblang_rt_set_implicit_init(0);
    // SAFETY: Null C-entry sentinel pointers trigger uninitialized run-unit exit(1).
    unsafe {
        let _ignored =
            coblang_rt_push_call_frame(core::ptr::null(), core::ptr::null(), 0, core::ptr::null());
    }
}

/// Exercises `cob_check_version`, `cob_init*`, `cob_tidy_c_abi`, `cob_getenv`/`unsetenv`, and exception checks.
#[expect(
    unsafe_code,
    reason = "Exercises `libcob.h` version, tidy, env, and exception-check FFI functions."
)]
/// Helper `run_lifecycle_version_tidy_env_and_exc_checks`.
///
/// # Arguments
///
/// * `tmp_dir` - Test `&std::path::Path` tmp dir argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn run_lifecycle_version_tidy_env_and_exc_checks(tmp_dir: &std::path::Path) {
    // SAFETY: Serialized under `serial_lock` with valid C string arguments.
    unsafe {
        assert_ne!(
            CStr::from_ptr(coblang_rt::cob_lifecycle_abi::libcob_version()).to_bytes(),
            b""
        );
        assert_eq!(
            cob_check_version(c"p.cob".as_ptr(), c"4.0.0".as_ptr(), 0),
            0
        );
        assert_eq!(cob_check_version(c"p.cob".as_ptr(), c"4.0".as_ptr(), 0), 0);
        assert_eq!(
            cob_check_version(core::ptr::null(), c"4.0.0.1".as_ptr(), 0),
            1
        );
        assert_eq!(cob_check_version(c"p.cob".as_ptr(), c"bad".as_ptr(), 1), 1);

        cob_init_nomain(0, core::ptr::null());
        std::env::set_var("COB_PRE_LOAD", "nonexistent_preload_10g");
        cob_init_c_abi(0, core::ptr::null());
        ensure_env_preloads_loaded();
        std::env::remove_var("COB_PRE_LOAD");

        let prof_base = tmp_dir.join("myprof");
        let prof_csv = tmp_dir.join("explicit.csv");
        std::env::remove_var("COB_IS_RUNNING_IN_TESTMODE");
        std::env::set_var("COB_PROF_ENABLE", "1");
        std::env::set_var("COB_PROF_FILE", prof_base.to_string_lossy().as_ref());
        with_c_abi_state(|st| st.stop_run_exit_enabled = false);
        assert_eq!(cob_tidy_c_abi(), 0);
        std::env::set_var("COB_PROF_FILE", prof_csv.to_string_lossy().as_ref());
        assert_eq!(cob_tidy_c_abi(), 0);
        std::env::set_var("COB_PROF_FILE", "   ");
        let prev_cwd = std::env::current_dir().ok();
        let _ignored = std::env::set_current_dir(tmp_dir);
        assert_eq!(cob_tidy_c_abi(), 0);
        std::env::set_var("COB_PROF_ENABLE", "OFF");
        assert_eq!(cob_tidy_c_abi(), 0);
        if let Some(d) = prev_cwd {
            let _ignored = std::env::set_current_dir(d);
        }
        std::env::remove_var("COB_PROF_ENABLE");
        std::env::remove_var("COB_PROF_FILE");

        assert!(cob_getenv(core::ptr::null()).is_null());
        assert!(cob_getenv(c"   ".as_ptr().cast()).is_null());
        std::env::remove_var("COB_UNIX_LF");
        assert!(!cob_getenv(c"COB_UNIX_LF".as_ptr().cast()).is_null());
        std::env::set_var("COB_10G_K", "V1");
        assert!(!cob_getenv(c"COB_10G_K".as_ptr().cast()).is_null());
        assert!(cob_getenv(c"COB_10G_MISSING_VAR".as_ptr().cast()).is_null());
        assert_eq!(cob_unsetenv(core::ptr::null()), -1);
        assert_eq!(cob_unsetenv(c"   ".as_ptr().cast()), -1);
        assert_eq!(cob_unsetenv(c"A=B".as_ptr().cast()), -1);
        assert_eq!(cob_unsetenv(c"COB_10G_K".as_ptr().cast()), 0);
        let _ignored = cob_last_exit_code();
        assert!(!cob_last_runtime_error().is_null());
        cob_runtime_hint_msg(core::ptr::null());
        cob_runtime_hint_msg(c"check hint".as_ptr());

        cob_enter_exception_check(core::ptr::null_mut(), None);
        assert_eq!(cob_finish_exception_check(0), 0);
        let mut dummy_jb = 0_usize;
        register_in_binary_module("CHK_OK_10G", ResolvedEntrySymbol::from_fn(target_ret77));
        cob_enter_exception_check((&raw mut dummy_jb).cast(), Some(test_siglongjmp_bridge));
        assert_eq!(
            cob_call_checked_inner(c"CHK_OK_10G".as_ptr(), 0, core::ptr::null()),
            0
        );
        assert_eq!(cob_finish_exception_check(0), 0);

        cob_enter_exception_check((&raw mut dummy_jb).cast(), Some(test_siglongjmp_bridge));
        assert_eq!(
            cob_call_checked_inner(c"NO_SUCH_CHK_10G".as_ptr(), 0, core::ptr::null()),
            -1
        );
        with_c_abi_state(|st| {
            st.stop_run_exit_enabled = false;
            st.reset();
        });
        coblang_rt::coblang_rt_enter_call();
        assert_eq!(cob_leave_exception_check(3), -2);
        cob_sig_handler(13);
        assert_eq!(cob_leave_exception_check(4), -3);
        try_intercept_stop_run_or_fatal(Some(0));
    }
}

/// Exercises `COB_STDIN_FILE`, `COB_STDOUT_FILE`, `COB_STDERR_FILE`, and `cob_set_runtime_option` stdio redirection.
#[expect(
    unsafe_code,
    reason = "Exercises `cob_set_runtime_option` and `fopen`/`fclose` stdio redirection."
)]
/// Helper `run_lifecycle_stdio_redirection_checks`.
///
/// # Arguments
///
/// * `tmp_dir` - Test `&std::path::Path` tmp dir argument.
fn run_lifecycle_stdio_redirection_checks(tmp_dir: &std::path::Path) {
    let in_f = tmp_dir.join("stdin.txt");
    let out_f = tmp_dir.join("stdout.txt");
    let err_f = tmp_dir.join("stderr.txt");
    let _ignored = fs::write(&in_f, b"hello\n");
    // SAFETY: Serialized under `serial_lock`.
    unsafe {
        std::env::set_var("COB_STDIN_FILE", in_f.to_string_lossy().as_ref());
        std::env::set_var("COB_STDOUT_FILE", out_f.to_string_lossy().as_ref());
        std::env::set_var("COB_STDERR_FILE", format!("+{}", err_f.to_string_lossy()));
        cob_set_runtime_option(COB_SET_RUNTIME_RESCAN_ENV, core::ptr::null_mut());
        cob_set_runtime_option(COB_SET_RUNTIME_RESCAN_ENV, core::ptr::null_mut());
        std::env::set_var("COB_STDIN_FILE", "   ");
        std::env::set_var("COB_STDOUT_FILE", "   ");
        cob_set_runtime_option(COB_SET_RUNTIME_RESCAN_ENV, core::ptr::null_mut());
        std::env::remove_var("COB_STDIN_FILE");
        std::env::remove_var("COB_STDOUT_FILE");
        std::env::remove_var("COB_STDERR_FILE");

        cob_set_runtime_option(COB_SET_RUNTIME_STDOUT_FILE, core::ptr::null_mut());
        cob_set_runtime_option(999, core::ptr::null_mut());
        let c_path = CString::new(out_f.to_string_lossy().into_owned()).unwrap_or_default();
        for (opt, mode) in [
            (COB_SET_RUNTIME_STDOUT_FILE, c"w"),
            (COB_SET_RUNTIME_STDIN_FILE, c"r"),
            (COB_SET_RUNTIME_STDERR_FILE, c"w"),
        ] {
            let fp = fopen(c_path.as_ptr(), mode.as_ptr());
            if !fp.is_null() {
                cob_set_runtime_option(opt, fp);
                let _ignored = fclose(fp);
            }
        }
        with_c_abi_state(CAbiRuntimeState::restore_redirected_stdio);
    }
}

/// Covers Group 1 & 2: `ScalarParamAttr`, `CAbiRuntimeState::Drop`, stdio/env/signal regimes,
/// `cob_check_version`, `cob_init*`, `cob_tidy_c_abi` (`COB_PROF_ENABLE`), `cob_getenv`/`unsetenv`, and exception-check APIs.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `libcob.h` lifecycle and signal regime FFI functions."
)]
fn lifecycle_init_tidy_stdio_signals_and_env_coverage() {
    let _serial = serial_lock();
    let tmp_dir = std::env::temp_dir().join("coblang_10g_lc_dir");
    let _ignored = fs::create_dir_all(&tmp_dir);

    assert_eq!(
        run_lifecycle_worker(
            "argv_redir",
            &["lifecycle_isolated_worker", "--skip", "2>redir_inline.err"],
            Some(&tmp_dir),
        ),
        0
    );
    assert_eq!(
        run_lifecycle_worker(
            "argv_redir",
            &["--skip", "2>", "lifecycle_isolated_worker"],
            Some(&tmp_dir),
        ),
        0
    );
    for (mode, exp) in [
        ("check_ver_exit", 1),
        ("sigpipe_exit", 0),
        ("sigsegv_exit", 11),
        ("stop_run_exit", 19),
        ("c_host_unres_exit", 1),
        ("longjmp_checks", 0),
    ] {
        assert_eq!(
            run_lifecycle_worker(mode, &["--exact", "lifecycle_isolated_worker"], None),
            exp
        );
    }

    {
        let mut local_st = CAbiRuntimeState::default();
        let b_attr = Box::into_raw(Box::new(CobFieldAttr::default_alphanumeric())) as usize;
        let b_fld = Box::into_raw(Box::new(CobField {
            size: 0,
            data: core::ptr::null_mut(),
            attr: core::ptr::null(),
        })) as usize;
        local_st.pinned_param_fields.push((b_attr, b_fld, 0));
        local_st.pinned_param_fields.push((0, 0, 0));
        local_st.redirect_std_fd(-1, 1);
        local_st.redirect_std_fd(9, 1);
        local_st.redirect_std_fd(1, -1);
    }
    let mut zero_fb = CAbiRuntimeState::default();
    if zero_fb.fallback_module_addr != 0 {
        // SAFETY: Reclaims owned `Box<CobModule>` before zeroing `fallback_module_addr`.
        unsafe {
            drop(Box::from_raw(
                zero_fb.fallback_module_addr as *mut CobModule,
            ));
        }
        zero_fb.fallback_module_addr = 0;
    }
    drop(zero_fb);

    // SAFETY: Serialized under `serial_lock`.
    unsafe {
        let prev_segv = signal(11, custom_noop_sig_handler as *const () as usize);
        std::env::set_var("COB_SIGNAL_REGIME", "1");
        with_c_abi_state(|st| {
            st.install_signal_regime_handlers(true);
            st.restore_signal_handlers();
        });
        std::env::set_var("COB_SIGNAL_REGIME", "2");
        with_c_abi_state(|st| st.install_signal_regime_handlers(false));
        std::env::set_var("COB_SIGNAL_REGIME", "0");
        with_c_abi_state(|st| {
            st.install_signal_regime_handlers(true);
            st.install_signal_regime_handlers(true);
            st.restore_signal_handlers();
        });
        std::env::remove_var("COB_SIGNAL_REGIME");
        let _ignored = signal(11, prev_segv);
        custom_noop_sig_handler(0);

        with_c_abi_state(|st| {
            st.stop_run_exit_enabled = false;
            st.reset();
        });
        record_signal_stmt_location("");
        cob_sig_handler(13);
        record_signal_stmt_location("x.cob:3");
        cob_sig_handler(11);
    }
    run_lifecycle_stdio_redirection_checks(&tmp_dir);
    run_lifecycle_version_tidy_env_and_exc_checks(&tmp_dir);
    let _ignored = fs::remove_dir_all(&tmp_dir);
}

/// Exercises `run_registered_exit_procs_once` and `run_registered_error_procs`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn run_exit_and_error_proc_registry_checks() {
    register_in_binary_module(
        "EXIT_COB_10G",
        ResolvedEntrySymbol::from_thunk(target_ret77, thunk_ret77, None),
    );
    register_in_binary_module(
        "ERR_CONSUME_10G",
        ResolvedEntrySymbol::from_thunk(err_proc_consume, thunk_ret77, None),
    );
    register_in_binary_module(
        "ERR_DECLINE_10G",
        ResolvedEntrySymbol::from_fn(err_proc_decline),
    );
    let exit_reg_addr = coblang_dynload::resolve_dynamic_module("EXIT_COB_10G", None)
        .map_or(0, |e| e.c_callable_fn_ptr().expose_provenance());
    let exit_raw_addr = (custom_noop_sig_handler as *const ()).expose_provenance();
    with_c_abi_state(|st| {
        st.set_exit_procs_running(true);
        st.exit_procs.push((exit_reg_addr, 10));
    });
    run_registered_exit_procs_once();
    with_c_abi_state(|st| {
        st.set_exit_procs_running(false);
        st.exit_procs.push((0, 10));
        st.exit_procs.push((exit_raw_addr, 10));
        st.exit_procs.push((exit_reg_addr, 10));
    });
    run_registered_exit_procs_once();

    let err_ok_addr = coblang_dynload::resolve_dynamic_module("ERR_CONSUME_10G", None)
        .map_or(0, |e| e.c_callable_fn_ptr().expose_provenance());
    let err_no_addr = coblang_dynload::resolve_dynamic_module("ERR_DECLINE_10G", None)
        .map_or(0, |e| e.c_callable_fn_ptr().expose_provenance());
    register_in_binary_module(
        "ERR_CONSUME_ZERO_10G",
        ResolvedEntrySymbol::from_fn(err_proc_consume),
    );
    let err_zero_addr = coblang_dynload::resolve_dynamic_module("ERR_CONSUME_ZERO_10G", None)
        .map_or(0, |e| e.c_callable_fn_ptr().expose_provenance());
    with_c_abi_state(|st| {
        st.error_procs.push(err_zero_addr);
        st.error_procs.push(err_ok_addr);
        st.error_procs.push(err_no_addr);
        st.error_procs.push(0);
    });
    assert!(run_registered_error_procs("sample error"));
    with_c_abi_state(|st| {
        st.error_procs.clear();
        st.error_procs.push(err_no_addr);
        st.error_procs.push(0);
    });
    assert!(!run_registered_error_procs("unhandled"));
}

/// Exercises `cob_resolve`, `cob_cancel`, `cob_call*`, `cob_func`, and `cob_alloc_base`/`cob_free` C-ABI entrypoints.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `cob_resolve`, `cob_call*`, `cob_func`, and `cob_alloc_base`."
)]
fn run_resolve_call_func_and_alloc_surface_checks() {
    // SAFETY: Caller holds `serial_lock` and passes valid C strings and stack pointers.
    unsafe {
        let mut err_vec = Vec::new();
        with_c_abi_state(|st| st.last_unresolved_call.clear());
        assert_eq!(cob_call_error_to_writer(&mut err_vec), -1);
        assert!(cob_resolve(core::ptr::null()).is_null());
        assert_eq!(cob_call_error(), -1);
        assert!(cob_resolve(c"NO_SUCH_RESOLVE_10G".as_ptr()).is_null());
        assert!(!cob_resolve(c"EXIT_COB_10G".as_ptr()).is_null());
        cob_cancel(core::ptr::null());
        cob_cancel(c"EXIT_COB_10G".as_ptr());
        register_in_binary_module(
            "EXIT_COB_10G",
            ResolvedEntrySymbol::from_thunk(target_ret77, thunk_ret77, None),
        );

        assert_eq!(cob_call(core::ptr::null(), 0, core::ptr::null()), -1);
        assert_eq!(cob_call(c"C$NARG".as_ptr(), 0, core::ptr::null()), -1);
        assert_eq!(
            cob_call(c"NO_SUCH_CALL_10G".as_ptr(), 0, core::ptr::null()),
            -1
        );
        let mut dummy_arg = 0_u8;
        let arg_ptrs = [(&raw mut dummy_arg).cast::<c_void>()];
        assert_eq!(cob_call(c"EXIT_COB_10G".as_ptr(), 1, arg_ptrs.as_ptr()), 77);
        assert_eq!(cob_call_c_host(core::ptr::null(), 0, core::ptr::null()), -1);
        assert_eq!(
            cob_call_c_host(c"NO_SUCH_HOST_10G".as_ptr(), 0, core::ptr::null()),
            -1
        );
        assert_eq!(
            cob_call_c_host(c"EXIT_COB_10G".as_ptr(), 0, core::ptr::null()),
            77
        );
        assert_eq!(
            cob_call_entry_vec(core::ptr::null(), 0, core::ptr::null()),
            -1
        );
        let entry_words = [(&raw mut dummy_arg) as usize];
        let reg_fn_ptr = cob_resolve(c"EXIT_COB_10G".as_ptr());
        assert_eq!(cob_call_entry_vec(reg_fn_ptr, 1, entry_words.as_ptr()), 77);
        assert_eq!(
            cob_call_entry_vec((target_ret77 as *const ()).cast(), 0, core::ptr::null()),
            77
        );

        with_global_runtime(|rt| rt.set_return_code(12));
        assert_eq!(cob_func(c"EXIT_COB_10G".as_ptr(), 0, core::ptr::null()), 77);
        assert_eq!(with_global_runtime(|rt| rt.return_code()), 12);

        let mut base_out: *mut c_void = core::ptr::null_mut();
        let alloc1 = cob_alloc_base(0, core::ptr::null_mut());
        let alloc2 = cob_alloc_base(16, &raw mut base_out);
        assert_eq!(alloc2, base_out);
        cob_free(alloc1);
        cob_free(alloc2);
    }
}

/// Exercises `cob_module_enter`/`leave`, `cob_set_location`, `cob_resolve`, `cob_call*`, `cob_func`, and `cob_alloc_base`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `cob_module_enter`, `cob_call*`, and `cob_alloc_base`."
)]
fn run_module_enter_and_c_call_surface_checks() {
    // SAFETY: Valid stack `CobModule`, `CobField`, and `cob_glob_ptr`.
    unsafe {
        assert!(!cob_current_module_ptr().is_null());
        cob_module_enter(core::ptr::null_mut(), core::ptr::null_mut(), 0);
        assert!(!cob_current_module_ptr().is_null());
        cob_module_leave(core::ptr::null_mut());

        let mut f_data = *b"1234";
        let f_attr = CobFieldAttr {
            field_type: COB_TYPE_NUMERIC_DISPLAY,
            digits: 4,
            scale: 0,
            flags: COB_FLAG_HAVE_SIGN,
            pic_ptr: core::ptr::null(),
        };
        let mut fld1 = CobField {
            size: 4,
            data: f_data.as_mut_ptr(),
            attr: &raw const f_attr,
        };
        let mut fld_null_attr = CobField {
            size: 4,
            data: f_data.as_mut_ptr(),
            attr: core::ptr::null(),
        };
        let params_arr: [*mut CobField; 3] =
            [&raw mut fld1, &raw mut fld_null_attr, core::ptr::null_mut()];
        let mut cmod = CobModule {
            next: core::ptr::null_mut(),
            module_name: c"MOD10G".as_ptr(),
            module_formatted_date: core::ptr::null(),
            module_source: c"mod10g.cob".as_ptr(),
            module_entry: core::ptr::null(),
            cob_procedure_params: params_arr.as_ptr(),
            module_num_params: 3,
            ebcdic_sign: 0,
            decimal_point: b'.',
            currency_symbol: b'$',
            numeric_separator: b',',
            flag_filename_mapping: 1,
            flag_binary_truncate: 1,
            flag_pretty_display: 1,
            flag_host_sign: 0,
        };
        let mut cmod_ptr: *mut CobModule = &raw mut cmod;
        let mut glob_ptr: *mut c_void = core::ptr::null_mut();
        let mut null_mod_ptr: *mut CobModule = core::ptr::null_mut();
        cob_module_enter(&raw mut null_mod_ptr, &raw mut glob_ptr, 0);
        cob_module_leave(core::ptr::null_mut());

        cob_module_enter(&raw mut cmod_ptr, &raw mut glob_ptr, 3);
        assert!(!glob_ptr.is_null());
        assert_eq!(cob_current_module_ptr(), cmod_ptr);
        cob_set_location(
            c"mod10g.cob".as_ptr(),
            42,
            c"MAIN-SEC".as_ptr(),
            c"MAIN-PARA".as_ptr(),
            c"CALL".as_ptr(),
        );
        cob_set_location(
            core::ptr::null(),
            0,
            core::ptr::null(),
            core::ptr::null(),
            core::ptr::null(),
        );
        cob_module_leave(cmod_ptr);
    }
    run_resolve_call_func_and_alloc_surface_checks();
}

/// Exercises `coblang_rt_get_call_param` negative selectors `-2`..=`-9` and `-6`/`-7` numeric decoding.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_get_call_param` negative selector word packets."
)]
fn run_negative_call_param_selectors_checks() {
    // SAFETY: Stack packets follow each selector's exact word-array contract.
    unsafe {
        assert!(coblang_rt_get_call_param(0, core::ptr::null_mut()).is_null());
        assert!(
            coblang_rt_get_call_param((-2_i64).cast_unsigned(), core::ptr::null_mut()).is_null()
        );
        let mut z4 = [0_u64; 4];
        assert!(coblang_rt_get_call_param((-2_i64).cast_unsigned(), z4.as_mut_ptr()).is_null());
        let ret_val4 = 55_i32.to_ne_bytes();
        let mut latch_raw = [ret_val4.as_ptr() as u64, 4, 0, 0];
        let _ignored = coblang_rt_get_call_param((-2_i64).cast_unsigned(), latch_raw.as_mut_ptr());
        assert!(
            coblang_rt_get_call_param((-3_i64).cast_unsigned(), core::ptr::null_mut()).is_null()
        );
        let mut z5 = [0_u64; 5];
        assert!(coblang_rt_get_call_param((-3_i64).cast_unsigned(), z5.as_mut_ptr()).is_null());
        let mut out_raw = [0_u8; 8];
        let mut wb_raw = [out_raw.as_mut_ptr() as u64, 8, 0, 0, 0];
        let _ignored = coblang_rt_get_call_param((-3_i64).cast_unsigned(), wb_raw.as_mut_ptr());

        let s32_spec = {
            let desc = coblang_rt::cob_types::cob_attr_to_move_desc(
                4,
                CobFieldAttr {
                    field_type: COB_TYPE_NUMERIC_BINARY,
                    digits: 9,
                    scale: 0,
                    flags: COB_FLAG_HAVE_SIGN | COB_FLAG_REAL_BINARY,
                    pic_ptr: core::ptr::null(),
                },
            );
            coblang_rt_core::desc_codec::encode_field_spec(
                &coblang_rt_core::desc_codec::RuntimeFieldSpec {
                    desc,
                    packed_sign_rule: coblang_decimal::PackedSignPolicy::Gnu,
                },
            )
        };
        let mut latch_typed = [
            ret_val4.as_ptr() as u64,
            4,
            s32_spec.as_ptr() as u64,
            s32_spec.len() as u64,
        ];
        let _ignored =
            coblang_rt_get_call_param((-2_i64).cast_unsigned(), latch_typed.as_mut_ptr());
        let mut dst_s32 = [0_u8; 4];
        let mut wb_typed = [
            dst_s32.as_mut_ptr() as u64,
            4,
            s32_spec.as_ptr() as u64,
            s32_spec.len() as u64,
            0,
        ];
        let _ignored = coblang_rt_get_call_param((-3_i64).cast_unsigned(), wb_typed.as_mut_ptr());
        assert_eq!(i32::from_ne_bytes(dst_s32), 55);

        let mut ptr_slot = [0_u8; 8];
        let mut wb_ptr = [ptr_slot.as_mut_ptr() as u64, 8, 0, 0, 0x1234];
        let _ignored = coblang_rt_get_call_param((-3_i64).cast_unsigned(), wb_ptr.as_mut_ptr());
        with_c_abi_state(|st| st.last_raw_ret64 = 0x5678);
        let _ignored = coblang_rt_get_call_param((-3_i64).cast_unsigned(), wb_ptr.as_mut_ptr());
        let mut wb_rc_s32 = [
            dst_s32.as_mut_ptr() as u64,
            4,
            s32_spec.as_ptr() as u64,
            s32_spec.len() as u64,
            99,
        ];
        let _ignored = coblang_rt_get_call_param((-3_i64).cast_unsigned(), wb_rc_s32.as_mut_ptr());
        assert_eq!(i32::from_ne_bytes(dst_s32), 99);

        let empty_loc_ptr =
            core::ptr::with_exposed_provenance_mut::<u64>(c"".as_ptr().expose_provenance());
        let _ignored = coblang_rt_get_call_param((-4_i64).cast_unsigned(), core::ptr::null_mut());
        let _ignored = coblang_rt_get_call_param((-4_i64).cast_unsigned(), empty_loc_ptr);
        let _ignored = coblang_rt_get_call_param((-5_i64).cast_unsigned(), core::ptr::null_mut());
        let _ignored = coblang_rt_get_call_param((-6_i64).cast_unsigned(), core::ptr::null_mut());
        let _ignored = coblang_rt_get_call_param((-7_i64).cast_unsigned(), core::ptr::null_mut());
        let _ignored = coblang_rt_get_call_param(
            (-9_i64).cast_unsigned(),
            core::ptr::without_provenance_mut(33),
        );
        let _ignored = coblang_rt_get_call_param((-99_i64).cast_unsigned(), core::ptr::null_mut());
    }
    run_active_frame_any_numeric_selectors();
}

/// Exercises active-frame `-6`/`-7` numeric decoding and `want_c_strlen` on `coblang_rt_get_call_param`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises active-frame `-6`/`-7` and C-strlen parameter resolution."
)]
fn run_active_frame_any_numeric_selectors() {
    let f32_b = 12.75_f32.to_ne_bytes();
    let f64_b = (-45.5_f64).to_ne_bytes();
    let zd_pos = *b"123";
    let zd_neg_sc = *b"12";
    let c_num_str = c"98765";
    let meta = [
        42_u64,
        pack_explicit_meta(
            4,
            COB_TYPE_NUMERIC_BINARY,
            9,
            0,
            2,
            ExplicitMetaFlags::NONE,
            1,
        ),
        f32_b.as_ptr() as u64,
        pack_explicit_meta(
            4,
            COB_TYPE_NUMERIC_FLOAT,
            0,
            0,
            0,
            ExplicitMetaFlags::NONE,
            1,
        ),
        f64_b.as_ptr() as u64,
        pack_explicit_meta(
            8,
            COB_TYPE_NUMERIC_DOUBLE,
            0,
            0,
            0,
            ExplicitMetaFlags::NONE,
            1,
        ),
        zd_pos.as_ptr() as u64,
        pack_explicit_meta(
            3,
            COB_TYPE_NUMERIC_DISPLAY,
            3,
            1,
            0,
            ExplicitMetaFlags::NONE,
            0,
        ),
        zd_neg_sc.as_ptr() as u64,
        pack_explicit_meta(
            2,
            COB_TYPE_NUMERIC_DISPLAY,
            2,
            -1,
            0,
            ExplicitMetaFlags::NONE,
            0,
        ),
        c_num_str.as_ptr() as u64,
        4_u64 << 56,
        0_u64,
        4_u64,
        f32_b.as_ptr() as u64,
        pack_explicit_meta(
            4,
            COB_TYPE_NUMERIC_BINARY,
            9,
            0,
            0,
            ExplicitMetaFlags::NONE,
            5,
        ),
    ];
    // SAFETY: Stack buffers outlive `coblang_rt_push_call_frame`..`coblang_rt_pop_call_frame`.
    unsafe {
        let saved = coblang_rt_push_call_frame(
            c"MAIN\tsrc.cob:20".as_ptr(),
            c"CALLEE".as_ptr(),
            8,
            meta.as_ptr(),
        );
        let callee_loc_ptr = core::ptr::with_exposed_provenance_mut::<u64>(
            c"callee.cob:25".as_ptr().expose_provenance(),
        );
        let _ignored = coblang_rt_get_call_param((-4_i64).cast_unsigned(), callee_loc_ptr);
        for idx in 0..9_u64 {
            let mut s6 = [idx, 0];
            let _ignored = coblang_rt_get_call_param((-6_i64).cast_unsigned(), s6.as_mut_ptr());
            let mut s7 = [idx, 0];
            let _ignored = coblang_rt_get_call_param((-7_i64).cast_unsigned(), s7.as_mut_ptr());
        }
        let mut out_sz = 0_u64;
        let _ignored = coblang_rt_get_call_param(0, &raw mut out_sz);
        out_sz = u64::MAX;
        let _ignored = coblang_rt_get_call_param(5, &raw mut out_sz);
        assert_eq!(out_sz, 5);
        let _ignored = coblang_rt_pop_call_frame(saved, 1);
    }
}

/// Covers Group 3: `cob_module_enter`/`leave`, `cob_set_location`, `cob_resolve`, `cob_call*`,
///
/// `cob_func`, `cob_alloc_base`, `run_registered_exit_procs_once`, `run_registered_error_procs`,
/// and `coblang_rt_get_call_param` (`-2`..=`-9`, `decode_active_param_as_i64`, `resolve_active_any_numeric_param`).
fn lifecycle_module_frames_calls_and_special_selectors_coverage() {
    let _serial = serial_lock();
    with_c_abi_state(|st| {
        st.reset();
        st.stop_run_exit_enabled = false;
    });
    run_exit_and_error_proc_registry_checks();
    run_module_enter_and_c_call_surface_checks();
    run_negative_call_param_selectors_checks();
}

/// Exercises `coblang_rt_current_narg`, `m12` stack queries, `coblang_rt_cancel_by_slice`, `coblang_rt_copy_cli_arg`, and `coblang_rt_raw_copy`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `m12_abi`, `coblang_rt_cancel_by_slice`, `coblang_rt_copy_cli_arg`, and `coblang_rt_raw_copy`."
)]
fn run_narg_m12_cancel_cli_and_raw_copy_checks() {
    with_c_abi_state(|st| {
        st.reset();
        st.stop_run_exit_enabled = false;
    });
    with_global_runtime(|rt| rt.initialize(vec![String::from("prog0"), String::from("ARG1")]));
    assert_eq!(coblang_rt_current_narg(), 1);
    with_c_abi_state(CAbiRuntimeState::set_c_host_active);
    cob_call_params.store(4, Ordering::SeqCst);
    assert_eq!(coblang_rt_current_narg(), 4);
    with_c_abi_state(CAbiRuntimeState::reset);
    with_c_abi_state(|st| st.stop_run_exit_enabled = false);
    with_global_runtime(|rt| rt.initialize(vec![String::from("prog0"), String::from("ARG1")]));

    // SAFETY: Valid UTF-8 byte slices and stack buffers.
    unsafe {
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_enter_module(
            b"OUTER10G".as_ptr(),
            8,
            b"outer.cob".as_ptr(),
            9,
        );
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_enter_module(
            b"INNER10G".as_ptr(),
            8,
            b"inner.cob".as_ptr(),
            9,
        );
        assert_eq!(current_m12_module_id().as_deref(), Some("INNER10G"));
        assert_eq!(current_m12_caller_id().as_deref(), Some("OUTER10G"));
        with_global_runtime(|rt| {
            rt.exceptions_mut().raise(ExceptionRecord {
                code: ExceptionCode::EcProgramNotFound,
                statement: String::from("CALL"),
                location: String::from("INNER10G; PARA; 77"),
                file_name: String::new(),
            });
        });
        assert_eq!(current_runtime_file_line().as_deref(), Some("inner.cob:77"));

        coblang_rt_cancel_by_slice(core::ptr::null(), 0);
        coblang_rt_cancel_by_slice(c"   ".as_ptr().cast(), 4);
        coblang_rt_cancel_by_slice(b"INNER10G".as_ptr(), 8);
        coblang_rt_cancel_by_slice(b"OUTER10G".as_ptr(), 8);
        let _ignored = coblang_rt::m13_abi::coblang_rt_m13_set_turn(
            i32::from(ExceptionCode::EcProgramCancelActive.to_abi_id()),
            1,
        );
        coblang_rt_cancel_by_slice(b"INNER10G".as_ptr(), 8);
        let _ignored = coblang_rt::m13_abi::coblang_rt_m13_set_turn(
            i32::from(ExceptionCode::EcProgramCancelActive.to_abi_id()),
            0,
        );
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_leave_module();
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_leave_module();

        let mut cli_buf = [0_u8; 8];
        assert_eq!(coblang_rt_copy_cli_arg(1, cli_buf.as_mut_ptr(), 8), 4);
        assert_eq!(&cli_buf, b"ARG1    ");
        assert_eq!(coblang_rt_copy_cli_arg(9, cli_buf.as_mut_ptr(), 8), -1);
        let sv = coblang_rt_push_call_frame(c"M".as_ptr(), c"S".as_ptr(), 0, core::ptr::null());
        assert_eq!(coblang_rt_copy_cli_arg(1, cli_buf.as_mut_ptr(), 8), -1);
        let _ignored = coblang_rt_pop_call_frame(sv, 0);

        let mut rdst = [0_u8; 4];
        let fill_b = b'Z';
        coblang_rt_raw_copy(core::ptr::null_mut(), &raw const fill_b, 4);
        coblang_rt_raw_copy(
            rdst.as_mut_ptr(),
            &raw const fill_b,
            (-4_isize).cast_unsigned(),
        );
        assert_eq!(&rdst, b"ZZZZ");
        coblang_rt_raw_copy(rdst.as_mut_ptr(), b"XYZW".as_ptr(), 4);
        assert_eq!(&rdst, b"XYZW");
    }
}

/// Encodes a `LINE SEQUENTIAL` `FileConnectorWireSpec` for `track_10g_lifecycle_suite`.
///
/// # Arguments
///
/// * `owner_unit` - Test `u32` owner unit argument.
/// * `name` - Test `&str` name argument.
/// * `assign` - Test `WireAssignKind` assign argument.
fn make_lifecycle_ls_wire_spec(owner_unit: u32, name: &str, assign: WireAssignKind) -> Vec<u8> {
    encode_file_connector_spec(&FileConnectorWireSpec {
        identity: WireConnectorIdentity::UnitOwned {
            owner_unit,
            owner_fc: 1,
        },
        file_name: String::from(name),
        organization: coblang_hir::HirFileOrganization::LineSequential,
        access_mode: coblang_hir::HirFileAccessMode::Sequential,
        optionality: coblang_hir::HirFileOptionality::Required,
        assign,
        record_format: coblang_hir::HirRecordFormat::Fixed,
        min_record_bytes: 10,
        max_record_bytes: 10,
        relative_key_digits: 0,
        lock_mode: coblang_hir::HirFileLockMode::Automatic,
        sharing_mode: None,
        padding_byte: b' ',
        print_mode: coblang_hir::HirPrintAdvancingMode::RawBinary,
        collating_ranks: None,
        primary_key_segments: Vec::new(),
        alternate_keys: Vec::new(),
    })
}

/// Writes an adjacent `(CobFile, CobX91FileBridge)` struct pair into `buf`.
///
/// # Arguments
///
/// * `buf` - Destination stack byte array of size `size_of::<CobFile>() + size_of::<CobX91FileBridge>()`.
/// * `cf` - [`CobFile`] header value.
/// * `br` - [`CobX91FileBridge`] trailer value.
#[expect(
    unsafe_code,
    reason = "Packs `CobFile` and `CobX91FileBridge` into an unaligned byte buffer for FFI bridge tests."
)]
const fn write_cob_file_x91_bridge_pair(
    buf: &mut [u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()],
    cf: CobFile,
    br: CobX91FileBridge,
) {
    // SAFETY: `buf` has exact size `size_of::<CobFile>() + size_of::<CobX91FileBridge>()` and `write_unaligned` has no alignment requirement.
    unsafe {
        core::ptr::write_unaligned(buf.as_mut_ptr().cast::<CobFile>(), cf);
        core::ptr::write_unaligned(
            buf.as_mut_ptr()
                .add(size_of::<CobFile>())
                .cast::<CobX91FileBridge>(),
            br,
        );
    }
}

/// Invokes `EXIT_COB_10G` and `COMP_C_10G` with packed `BY VALUE`, C-string, and `CobFile` bridge metadata words.
///
/// # Arguments
///
/// * `bridge_dyn` - Packed `CobFile + CobX91FileBridge` buffer backed by a dynamic `ASSIGN` slice.
/// * `bridge_env` - Packed `CobFile + CobX91FileBridge` buffer backed by an environment `ASSIGN` wire spec.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Invokes `coblang_rt_call_invoke` with valid stack metadata words."
)]
fn invoke_by_value_and_bridge_meta_calls(bridge_dyn: &[u8], bridge_env: &[u8]) {
    let by_val_copy_src = *b"123";
    let c_str_arg = c"hello_c";
    let invoke_meta = [
        (-42_i64).cast_unsigned(),
        pack_explicit_meta(
            3,
            COB_TYPE_NUMERIC_DISPLAY,
            3,
            0,
            2,
            ExplicitMetaFlags::NONE,
            0x1F,
        ),
        7_u64,
        pack_explicit_meta(
            4,
            COB_TYPE_NUMERIC_BINARY,
            9,
            0,
            2,
            ExplicitMetaFlags::BIG_ENDIAN,
            1,
        ),
        by_val_copy_src.as_ptr() as u64,
        pack_explicit_meta(
            3,
            COB_TYPE_NUMERIC_DISPLAY,
            3,
            1,
            2,
            ExplicitMetaFlags::BY_VAL_COPY,
            0,
        ),
        by_val_copy_src.as_ptr() as u64,
        pack_explicit_meta(
            3,
            COB_TYPE_NUMERIC_DISPLAY,
            3,
            -1,
            2,
            ExplicitMetaFlags::BY_VAL_COPY,
            0,
        ),
        c_str_arg.as_ptr() as u64,
        (2_u64 << 56) | 7,
        c_str_arg.as_ptr() as u64,
        (1_u64 << 56) | 4,
        bridge_dyn.as_ptr() as u64,
        bridge_dyn.len() as u64,
        bridge_env.as_ptr() as u64,
        bridge_env.len() as u64,
    ];
    let mut out_rc = 0_i32;
    // SAFETY: `invoke_meta`, `bridge_dyn`, `bridge_env`, and `out_rc` live on the stack for the duration of these calls.
    unsafe {
        assert_eq!(
            coblang_rt_call_invoke(
                c"CALLER\ta.cob:15\tPARA-A".as_ptr(),
                b" EXIT_COB_10G".as_ptr(),
                13,
                2,
                8,
                invoke_meta.as_ptr(),
                &raw mut out_rc
            ),
            0
        );
        assert_eq!(
            coblang_rt_call_invoke(
                c"CALLER\ta.cob:16\tPARA-A".as_ptr(),
                b"COMP_C_10G".as_ptr(),
                10,
                0,
                2,
                invoke_meta.as_ptr(),
                &raw mut out_rc
            ),
            0
        );
        assert_eq!(
            coblang_rt_call_invoke(
                c"CALLER\ta.cob:17".as_ptr(),
                b"COMP_C_10G".as_ptr(),
                10,
                1,
                8,
                invoke_meta.as_ptr(),
                &raw mut out_rc
            ),
            -1
        );
    }
}

/// Exercises `coblang_rt_call_invoke` `BY VALUE` marshaling, companion C calls, and `CobFile + CobX91FileBridge` sync.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn run_call_invoke_by_value_and_bridge_sync_checks() {
    let mut dyn_assign_buf = *b"OLD_NAME        ";
    let mut assign_str = *b"new_assigned.dat\0";
    let assign_attr = CobFieldAttr::default_alphanumeric();
    let mut assign_fld = CobField {
        size: assign_str.len(),
        data: assign_str.as_mut_ptr(),
        attr: &raw const assign_attr,
    };
    let env_wire = make_lifecycle_ls_wire_spec(
        77,
        "FENV",
        WireAssignKind::EnvOrLiteral(String::from("COB_10G_BRIDGE_ENV")),
    );
    let cf_bridge_val = CobFile {
        select_name: core::ptr::null(),
        file_status: core::ptr::null_mut(),
        assign: &raw mut assign_fld,
        record: core::ptr::null_mut(),
        variable_record: core::ptr::null_mut(),
        record_min: 10,
        record_max: 10,
        fd: -1,
        organization: 1,
        access_mode: 1,
        lock_mode: 0,
        open_mode: 0,
        flag_optional: 0,
    };
    let mut bridge_dyn = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
    let mut bridge_env = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
    write_cob_file_x91_bridge_pair(
        &mut bridge_dyn,
        cf_bridge_val,
        CobX91FileBridge {
            magic: COB_X91_FILE_BRIDGE_MAGIC,
            is_line_sequential: 1,
            spec_ptr: core::ptr::null(),
            spec_len: 0,
            dyn_ptr: dyn_assign_buf.as_mut_ptr(),
            dyn_len: dyn_assign_buf.len(),
            status_ptr: core::ptr::null_mut(),
        },
    );
    write_cob_file_x91_bridge_pair(
        &mut bridge_env,
        cf_bridge_val,
        CobX91FileBridge {
            magic: COB_X91_FILE_BRIDGE_MAGIC,
            is_line_sequential: 1,
            spec_ptr: env_wire.as_ptr(),
            spec_len: env_wire.len(),
            dyn_ptr: core::ptr::null(),
            dyn_len: 0,
            status_ptr: core::ptr::null_mut(),
        },
    );
    invoke_by_value_and_bridge_meta_calls(&bridge_dyn, &bridge_env);
    assert_eq!(&dyn_assign_buf, b"new_assigned.dat");
    assert_eq!(
        with_global_runtime(|rt| rt.lookup_env("COB_10G_BRIDGE_ENV")).as_deref(),
        Some("new_assigned.dat")
    );
}

/// Exercises `coblang_rt_call_invoke` `X'91'`, function-pointer (`target_len < 0`), and `CHAINING` rejection paths.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_call_invoke` pointer and chaining modes."
)]
fn run_call_invoke_ptr_and_chaining_checks() {
    // SAFETY: Validated stack buffers and registered function pointers.
    unsafe {
        let mut r91 = 0_u8;
        let f99 = 99_u8;
        let x91_meta = [
            (&raw mut r91) as u64,
            1_u64,
            (&raw const f99) as u64,
            1_u64,
            0_u64,
            0_u64,
        ];
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                [0x91_u8].as_ptr(),
                1,
                0,
                3,
                x91_meta.as_ptr(),
                core::ptr::null_mut()
            ),
            0
        );
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                core::ptr::null(),
                -1,
                1,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        let reg_ptr = cob_resolve(c"EXIT_COB_10G".as_ptr()).cast::<u8>();
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                reg_ptr,
                -1,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            0
        );
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                (target_ret77 as *const ()).cast::<u8>(),
                -2,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            0
        );
        assert_eq!(
            coblang_rt_call_invoke(
                c"M\tt.cob:2".as_ptr(),
                b"CHAIN_NONEXIT_10G".as_ptr(),
                17,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
    }
}

/// Exercises `coblang_rt_call_invoke` recursive non-recursive `INITIAL`, negative-cache, and containment-violation paths.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_call_invoke` recursive initial, cache, and containment guards."
)]
fn run_call_invoke_recursive_init_and_cache_checks() {
    // SAFETY: Validated C strings and balanced push/pop call frames.
    unsafe {
        let sv_init = coblang_rt_push_call_frame(
            c"M".as_ptr(),
            c"INIT_NONREC_10G".as_ptr(),
            0,
            core::ptr::null(),
        );
        assert_eq!(
            coblang_rt_call_invoke(
                c"INIT_NONREC_10G\ti.cob:4".as_ptr(),
                b"ALT_INIT_10G".as_ptr(),
                12,
                1,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        let _ignored = coblang_rt::m13_abi::coblang_rt_m13_set_turn(
            i32::from(ExceptionCode::EcProgramRecursiveCall.to_abi_id()),
            1,
        );
        assert_eq!(
            coblang_rt_call_invoke(
                c"INIT_NONREC_10G".as_ptr(),
                b"INIT_NONREC_10G".as_ptr(),
                15,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        let _ignored = coblang_rt::m13_abi::coblang_rt_m13_set_turn(
            i32::from(ExceptionCode::EcProgramRecursiveCall.to_abi_id()),
            0,
        );
        let _ignored = coblang_rt_pop_call_frame(sv_init, 0);

        for _ in 0..2 {
            assert_eq!(
                coblang_rt_call_invoke(
                    c"M".as_ptr(),
                    b"CACHE_MISS_10G".as_ptr(),
                    14,
                    0,
                    0,
                    core::ptr::null(),
                    core::ptr::null_mut()
                ),
                -1
            );
        }
        assert_eq!(
            coblang_rt_call_invoke(
                c"M".as_ptr(),
                b"EXIT_COB_10G".as_ptr(),
                12,
                5,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
    }
}

/// Covers Group 4: `coblang_rt_current_narg`, `m12` IDs, `coblang_rt_copy_cli_arg`,
/// `coblang_rt_cancel_by_slice`, `coblang_rt_call_invoke` (all modes/flags/bridges), and `coblang_rt_raw_copy`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn lifecycle_call_invoke_cancel_chaining_and_bridge_coverage() {
    let _serial = serial_lock();
    for mode in [
        "copy_cli_chaining_exit",
        "cancel_active_exit",
        "unres_invoke_exit",
        "chaining_invoke_exit",
    ] {
        assert_eq!(
            run_lifecycle_worker(mode, &["--exact", "lifecycle_isolated_worker"], None),
            1
        );
    }
    run_narg_m12_cancel_cli_and_raw_copy_checks();

    register_in_binary_module(
        "EXIT_COB_10G",
        ResolvedEntrySymbol::from_thunk(target_ret77, thunk_ret77, None),
    );
    register_in_binary_module(
        "COMP_C_10G",
        ResolvedEntrySymbol::from_fn(companion_c_inspector),
    );
    register_in_binary_module(
        "INIT_NONREC_10G",
        ResolvedEntrySymbol::from_thunk(target_ret77, thunk_ret77, None)
            .with_program_flags(coblang_dynload::EntryProgramFlags::NONREC_INITIAL),
    );
    register_in_binary_module(
        "CHAIN_NONEXIT_10G",
        ResolvedEntrySymbol::from_fn(target_ret77)
            .with_program_flags(coblang_dynload::EntryProgramFlags::CHAINING),
    );
    register_entry_owner_global("ALT_INIT_10G", "INIT_NONREC_10G");
    register_containment_rule_global(
        "PRIV_CHILD_10G",
        Some("PARENT_10G"),
        ContainedVisibility::Private,
    );
    register_in_binary_module("PRIV_CHILD_10G", ResolvedEntrySymbol::from_fn(target_ret77));

    run_call_invoke_by_value_and_bridge_sync_checks();
    run_call_invoke_ptr_and_chaining_checks();
    run_call_invoke_recursive_init_and_cache_checks();
}

/// Exercises all `cob_get/put_*_param` and `cob_get/put_field_*` C-ABI parameter/field accessors.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `libcob.h` parameter and `cob_field` accessor FFI functions."
)]
fn run_param_and_field_accessor_checks() {
    assert_eq!(cob_get_param_type(1), -1);
    assert_eq!(cob_get_param_digits(1), -1);
    assert_eq!(cob_get_param_scale(1), 0);
    assert_eq!(cob_get_param_size(1), -1);
    assert_eq!(cob_get_param_sign(1), -1);
    assert_eq!(cob_get_param_constant(1), -1);
    assert_eq!(cob_get_param_right(1), -1);
    assert_eq!(cob_get_s64_param(1), 0);
    assert_eq!(cob_put_s64_param(1, 10), -1);

    let mut bin4 = 123_i32.to_ne_bytes();
    let mut ed_trail = *b" 012.34-";
    let mut ed_lead = *b"+012.34";
    let mut picx_just = *b"      ";
    let mut grp_buf = *b"GRPVAL";
    let lit_ro = *b"999";
    let meta = [
        bin4.as_mut_ptr() as u64,
        pack_explicit_meta(
            4,
            COB_TYPE_NUMERIC_BINARY,
            9,
            0,
            0,
            ExplicitMetaFlags::NONE,
            0x11,
        ),
        ed_trail.as_mut_ptr() as u64,
        pack_explicit_meta(
            8,
            COB_TYPE_NUMERIC_EDITED,
            5,
            2,
            0,
            ExplicitMetaFlags::NONE,
            0x01,
        ),
        ed_lead.as_mut_ptr() as u64,
        pack_explicit_meta(
            7,
            COB_TYPE_NUMERIC_EDITED,
            5,
            2,
            0,
            ExplicitMetaFlags::NONE,
            0x05,
        ),
        picx_just.as_mut_ptr() as u64,
        pack_explicit_meta(
            6,
            COB_TYPE_ALPHANUMERIC,
            0,
            0,
            0,
            ExplicitMetaFlags::NONE,
            0x08,
        ),
        grp_buf.as_mut_ptr() as u64,
        pack_explicit_meta(6, COB_TYPE_GROUP, 0, 0, 0, ExplicitMetaFlags::NONE, 0),
        lit_ro.as_ptr() as u64,
        pack_explicit_meta(
            3,
            COB_TYPE_NUMERIC_DISPLAY,
            3,
            0,
            5,
            ExplicitMetaFlags::NONE,
            0,
        ),
        0_u64,
        0_u64,
    ];
    cob_call_params.store(6, Ordering::SeqCst);

    // SAFETY: Stack buffers outlive `coblang_rt_push_call_frame`..`coblang_rt_pop_call_frame`.
    unsafe {
        let sv = coblang_rt_push_call_frame(core::ptr::null(), c"CSUB".as_ptr(), 7, meta.as_ptr());
        assert_eq!(cob_get_num_params(), 6);
        assert_eq!(cob_get_param_type(1), i32::from(COB_TYPE_NUMERIC_COMP5));
        assert_eq!(cob_get_param_type(4), i32::from(COB_TYPE_ALPHANUMERIC));
        assert_eq!(cob_get_param_digits(1), 9);
        assert_eq!(cob_get_param_scale(2), 2);
        assert_eq!(cob_get_param_size(4), 6);
        assert_eq!(cob_get_param_sign(1), 1);
        assert_eq!(cob_get_param_constant(6), 1);
        assert_eq!(cob_get_param_right(4), 1);
        assert_eq!(cob_get_s64_param(1), 123);
        assert_eq!(cob_put_s64_param(1, -456), 0);
        assert_eq!(cob_get_s64_param(1), -456);
        for (idx, val) in [(2, -123_456), (2, 7), (3, 42), (3, -42)] {
            assert_eq!(cob_put_s64_param(idx, val), 0);
        }
        assert_eq!(cob_put_s64_param(4, 1), -1);
        assert_eq!(cob_put_s64_param(6, 1), -1);

        run_picx_and_grp_param_checks(&picx_just, &grp_buf);

        run_pinned_cob_field_accessor_checks(bin4.as_mut_ptr());
        let _ignored = coblang_rt_pop_call_frame(sv, 0);
    }
}

/// Exercises `cob_get_picx_param`, `cob_put_picx_param`, `cob_get_grp_param`, and `cob_put_grp_param`.
///
/// # Arguments
///
/// * `picx_just` - Parameter 4 (`PIC X(6) JUSTIFIED`) backing storage.
/// * `grp_buf` - Parameter 5 (`01` group `6` bytes) backing storage.
///
/// # Safety
///
/// Must be called within the active 6-parameter `CSUB` frame created by `run_param_and_field_accessor_checks`.
///
/// # Panics
///
/// Panics if any FFI accessor assertion fails.
#[expect(
    unsafe_code,
    reason = "Exercises `libcob.h` `PIC X` and group parameter FFI accessors."
)]
unsafe fn run_picx_and_grp_param_checks(picx_just: &[u8; 6], grp_buf: &[u8; 6]) {
    // SAFETY: Caller pushed the 6-parameter `CSUB` frame referencing `picx_just` and `grp_buf`.
    unsafe {
        assert!(cob_get_picx_param(99, core::ptr::null_mut(), 0).is_null());
        cob_put_picx_param(4, core::ptr::null());
        cob_put_picx_param(99, c"HI".as_ptr());
        cob_put_picx_param(6, c"CONST".as_ptr());
        cob_put_picx_param(4, c"AB".as_ptr());
        assert_eq!(picx_just, b"    AB");
        cob_put_picx_param(5, c"LEFT".as_ptr());
        assert_eq!(grp_buf, b"LEFT  ");
        let heap_px = cob_get_picx_param(5, core::ptr::null_mut(), 0);
        assert!(!heap_px.is_null());
        cob_free(heap_px.cast());
        let mut stack_px = [0_u8; 8];
        let _ignored = cob_get_picx_param(5, stack_px.as_mut_ptr().cast(), 8);

        assert!(cob_get_grp_param(99, core::ptr::null_mut(), 0).is_null());
        cob_put_grp_param(5, core::ptr::null(), 0);
        cob_put_grp_param(99, b"X".as_ptr().cast(), 1);
        cob_put_grp_param(6, b"X".as_ptr().cast(), 1);
        cob_put_grp_param(5, b"XY".as_ptr().cast(), 2);
        assert_eq!(grp_buf, b"XY    ");
        let heap_grp = cob_get_grp_param(5, core::ptr::null_mut(), 0);
        assert!(!heap_grp.is_null());
        cob_free(heap_grp);
        let mut stack_grp = [0_u8; 6];
        let _ignored = cob_get_grp_param(5, stack_grp.as_mut_ptr().cast(), 6);
    }
}

/// Exercises `cob_get_param_field`, `cob_get_field_*`, and `cob_put_field_str` inside an active frame.
#[expect(
    unsafe_code,
    reason = "Exercises `cob_get_param_field` and `cob_get/put_field_*`."
)]
/// Helper `run_pinned_cob_field_accessor_checks`.
///
/// # Arguments
///
/// * `bin4_ptr` - Test `*mut u8` bin4 ptr argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn run_pinned_cob_field_accessor_checks(bin4_ptr: *mut u8) {
    // SAFETY: Called while `CSUB` frame with 6 parameters is active.
    unsafe {
        assert!(cob_get_param_field(99, core::ptr::null()).is_null());
        let pf1 = cob_get_param_field(1, c"CSUB".as_ptr());
        let pf2 = cob_get_param_field(2, core::ptr::null());
        let pf5 = cob_get_param_field(5, core::ptr::null());
        let pf6 = cob_get_param_field(6, core::ptr::null());
        assert_eq!(cob_get_field_type(core::ptr::null()), -1);
        assert_eq!(cob_get_field_type(pf1), i32::from(COB_TYPE_NUMERIC_COMP5));
        assert_eq!(cob_get_field_digits(core::ptr::null()), -1);
        assert_eq!(cob_get_field_digits(pf1), 9);
        assert_eq!(cob_get_field_scale(core::ptr::null()), 0);
        assert_eq!(cob_get_field_scale(pf2), 2);
        assert_eq!(cob_get_field_size(core::ptr::null()), -1);
        assert_eq!(cob_get_field_size(pf5), 6);
        assert_eq!(cob_get_field_sign(core::ptr::null()), -1);
        assert_eq!(cob_get_field_sign(pf1), 1);
        assert_eq!(cob_get_field_constant(core::ptr::null()), -1);
        assert_eq!(cob_get_field_constant(pf6), 1);

        let no_attr_fld = CobField {
            size: 4,
            data: bin4_ptr,
            attr: core::ptr::null(),
        };
        assert_eq!(
            cob_get_field_type(&raw const no_attr_fld),
            i32::from(COB_TYPE_ALPHANUMERIC)
        );
        assert_eq!(cob_get_field_digits(&raw const no_attr_fld), 0);
        assert_eq!(cob_get_field_scale(&raw const no_attr_fld), 0);
        assert_eq!(cob_get_field_sign(&raw const no_attr_fld), 0);
        assert_eq!(cob_get_field_constant(&raw const no_attr_fld), 0);

        let mut fstr_buf = [0 as c_char; 32];
        assert!(cob_get_field_str(core::ptr::null(), fstr_buf.as_mut_ptr(), 32).is_null());
        assert!(!cob_get_field_str(pf1, fstr_buf.as_mut_ptr(), 32).is_null());
        assert!(!cob_get_field_str(pf5, fstr_buf.as_mut_ptr(), 32).is_null());
        assert!(cob_get_field_str_buffered(core::ptr::null()).is_null());
        assert!(!cob_get_field_str_buffered(pf1).is_null());

        assert_eq!(cob_put_field_str(core::ptr::null(), c"1".as_ptr()), -1);
        assert_eq!(cob_put_field_str(pf6, c"1".as_ptr()), -1);
        assert_eq!(cob_put_field_str(pf1, c"not_a_num".as_ptr()), -1);
        assert_eq!(cob_put_field_str(pf1, c"789".as_ptr()), 0);
        assert_eq!(cob_put_field_str(pf2, c"-12.34".as_ptr()), 0);
        assert_eq!(cob_put_field_str(pf5, c"HELLO".as_ptr()), 0);
        assert_eq!(
            cob_put_field_str(&raw const no_attr_fld, c"ABCD".as_ptr()),
            0
        );
    }
}

/// Exercises invalid `cob_get_field_value` syntax, `cob_put_field_value`, and `cob_watch_*` on active `SYMMOD10G` symbols.
///
/// # Arguments
///
/// * `vbuf` - Scratch 64-byte output C-string buffer.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `cob_get_field_value`, `cob_put_field_value`, and `cob_watch_*` FFI functions."
)]
fn verify_symbol_wire_errors_put_and_watchpoints(vbuf: &mut [c_char; 64]) {
    // SAFETY: Caller keeps `SYMMOD10G` backing stack storage live and `vbuf`/`wmod`/`wfld` are valid stack buffers.
    unsafe {
        for bad_expr in [
            c"NO_SUCH",
            c"ELEM ((1))",
            c"ELEM )1(",
            c"ELEM (1",
            c"ELEM (1) EXTRA",
            c"ELEM BADKW GRP1",
            c"ELEM OF NOANC (1)",
            c"ELEM",
            c"ELEM (9)",
            c"ELEM (1) (1:1) (2:1)",
            c"ELEM (1:1) (1)",
            c"ELEM (1) (9:)",
        ] {
            assert_eq!(
                cob_get_field_value(core::ptr::null(), bad_expr.as_ptr(), 64, vbuf.as_mut_ptr()),
                1
            );
        }

        assert_eq!(
            cob_put_field_value(core::ptr::null(), core::ptr::null(), 0, c"X".as_ptr()),
            1
        );
        assert_eq!(
            cob_put_field_value(core::ptr::null(), c"NO_SUCH".as_ptr(), 0, c"X".as_ptr()),
            1
        );
        assert_eq!(
            cob_put_field_value(core::ptr::null(), c"SNUM".as_ptr(), 0, c"56.78".as_ptr()),
            0
        );
        assert_eq!(
            cob_watch_field_value(core::ptr::null(), core::ptr::null()),
            1
        );
        assert_eq!(
            cob_watch_field_value(core::ptr::null(), c"SNUM".as_ptr()),
            0
        );
        assert_eq!(
            cob_watch_field_value(c"SYMMOD10G".as_ptr(), c"NO_SUCH".as_ptr()),
            0
        );
        let mut wmod = [0 as c_char; 32];
        let mut wfld = [0 as c_char; 128];
        assert_eq!(cob_watch_check(wmod.as_mut_ptr(), wfld.as_mut_ptr()), 0);
        assert_eq!(
            cob_put_field_value(core::ptr::null(), c"SNUM".as_ptr(), 0, c"-01.25".as_ptr()),
            0
        );
        assert_eq!(cob_watch_check(wmod.as_mut_ptr(), wfld.as_mut_ptr()), 1);
    }
}

/// Exercises live symbol wire (`-8`), `cob_get/put_field_value`, and `cob_watch_*` watchpoint APIs.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `-8` symbol wire, `cob_get/put_field_value`, and `cob_watch_*`."
)]
fn run_symbol_wire_and_watchpoint_checks() {
    let mut ws_area = [b' '; 32];
    if let Some(s) = ws_area.get_mut(..12) {
        s.copy_from_slice(b"AABBCCDDEEFF");
    }
    if let Some(s) = ws_area.get_mut(12..14) {
        s.copy_from_slice(b"02");
    }
    if let Some(s) = ws_area.get_mut(14..18) {
        s.copy_from_slice(b"123M");
    }
    let mut lnk_target = *b"LINKDATA";
    let lnk_slot: usize = lnk_target.as_mut_ptr() as usize;
    let anylen_val: u64 = 6;
    let addr_table = [
        ws_area.as_mut_ptr() as u64,
        (&raw const lnk_slot) as u64,
        (&raw const anylen_val) as u64,
    ];
    let wire_text = concat!(
        "SYMMOD10G\n",
        "BAD_SHORT_LINE\n",
        "ELEM\tGRP1,ROOT\t0\t0\t0\t4\t-1\t3:4\t33\t0\t0\t0\n",
        "SUB\t\t0\t0\t12\t2\t-1\t\t16\t2\t0\t0\n",
        "SNUM\t\t0\t0\t14\t4\t-1\t\t16\t4\t2\t1\n",
        "LNKFLD\t\t1\t1\t0\t8\t2\t\t33\t0\t0\t0\n",
    );
    let mut reg_pkt = [
        wire_text.as_ptr() as u64,
        wire_text.len() as u64,
        addr_table.as_ptr() as u64,
        addr_table.len() as u64,
    ];
    // SAFETY: Validated `reg_pkt`, output character buffers, and watchpoint buffers.
    unsafe {
        let _ignored = coblang_rt_get_call_param((-8_i64).cast_unsigned(), reg_pkt.as_mut_ptr());
        let sv_sym = coblang_rt_push_call_frame(
            c"SYMMOD10G\tsym.cob:8".as_ptr(),
            c"CSUB".as_ptr(),
            0,
            core::ptr::null(),
        );
        let mut vbuf = [0 as c_char; 64];
        assert_eq!(
            cob_get_field_value(core::ptr::null(), core::ptr::null(), 64, vbuf.as_mut_ptr()),
            1
        );
        assert_eq!(
            cob_get_field_value(
                core::ptr::null(),
                c"ELEM OF GRP1 (SUB) (2:2)".as_ptr(),
                64,
                vbuf.as_mut_ptr()
            ),
            0
        );
        assert_eq!(CStr::from_ptr(vbuf.as_ptr()).to_bytes(), b"CD");
        assert_eq!(
            cob_get_field_value(
                c"SYMMOD10G".as_ptr(),
                c"ELEM IN ROOT (1) (2:)".as_ptr(),
                64,
                vbuf.as_mut_ptr()
            ),
            0
        );
        assert_eq!(CStr::from_ptr(vbuf.as_ptr()).to_bytes(), b"ABB");
        assert_eq!(
            cob_get_field_value(core::ptr::null(), c"SNUM".as_ptr(), 64, vbuf.as_mut_ptr()),
            0
        );
        assert_eq!(CStr::from_ptr(vbuf.as_ptr()).to_bytes(), b"-12.34");
        assert_eq!(
            cob_get_field_value(core::ptr::null(), c"LNKFLD".as_ptr(), 64, vbuf.as_mut_ptr()),
            0
        );
        assert_eq!(CStr::from_ptr(vbuf.as_ptr()).to_bytes(), b"LINKDA");
        verify_symbol_wire_errors_put_and_watchpoints(&mut vbuf);
        let _ignored = coblang_rt_pop_call_frame(sv_sym, 0);
    }
}

/// Exercises `CBL_GET_PROGRAM_INFO` functions `0..=3` across call frames, M12 stack entries, and `COB_DISABLE_WARNINGS`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `CBL_GET_PROGRAM_INFO` and warning suppression."
)]
fn run_cbl_get_program_info_and_warn_checks() {
    // SAFETY: `pblk` is 28 writable bytes; `nbuf` and `nlen` are valid stack buffers.
    unsafe {
        assert_eq!(
            CBL_GET_PROGRAM_INFO(
                0,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut()
            ),
            255
        );
        let sv1 = coblang_rt_push_call_frame(
            c"ROOT_GPI".as_ptr(),
            c"MID_GPI".as_ptr(),
            0,
            core::ptr::null(),
        );
        let sv2 = coblang_rt_push_call_frame(
            c"MID_GPI".as_ptr(),
            c"LEAF_GPI".as_ptr(),
            0,
            core::ptr::null(),
        );
        let mut pblk = [0_u8; 28];
        core::ptr::write_unaligned(pblk.as_mut_ptr().add(4).cast::<u32>(), 3);
        let mut nbuf = [0_u8; 12];
        let mut nlen = 12_u32;
        assert_eq!(
            CBL_GET_PROGRAM_INFO(0, pblk.as_mut_ptr(), nbuf.as_mut_ptr(), &raw mut nlen),
            0
        );
        assert_eq!(nlen, 8);
        assert_eq!(&nbuf, b"LEAF_GPI    ");

        core::ptr::write_unaligned(pblk.as_mut_ptr().add(4).cast::<u32>(), 7);
        nlen = 12;
        assert_eq!(
            CBL_GET_PROGRAM_INFO(2, pblk.as_mut_ptr(), nbuf.as_mut_ptr(), &raw mut nlen),
            0
        );
        assert_eq!(&nbuf, b"MID_GPI\0\0\0\0\0");
        nlen = 12;
        assert_eq!(
            CBL_GET_PROGRAM_INFO(2, pblk.as_mut_ptr(), nbuf.as_mut_ptr(), &raw mut nlen),
            0
        );
        assert_eq!(
            CBL_GET_PROGRAM_INFO(2, pblk.as_mut_ptr(), nbuf.as_mut_ptr(), &raw mut nlen),
            500
        );
        assert_eq!(
            CBL_GET_PROGRAM_INFO(
                0,
                pblk.as_mut_ptr(),
                nbuf.as_mut_ptr(),
                core::ptr::null_mut()
            ),
            0
        );
        for (func, exp) in [(1, 0), (3, 0), (99, 255)] {
            assert_eq!(
                CBL_GET_PROGRAM_INFO(
                    func,
                    pblk.as_mut_ptr(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut()
                ),
                exp
            );
        }
        let _ignored = coblang_rt_pop_call_frame(sv2, 0);
        let _ignored = coblang_rt_pop_call_frame(sv1, 0);

        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_enter_module(
            b"M12A".as_ptr(),
            4,
            b"a.cob".as_ptr(),
            5,
        );
        let mut pblk2 = [0_u8; 28];
        core::ptr::write_unaligned(pblk2.as_mut_ptr().add(4).cast::<u32>(), 2);
        let mut nbuf2 = [0_u8; 8];
        let mut nlen2 = 8_u32;
        assert_eq!(
            CBL_GET_PROGRAM_INFO(0, pblk2.as_mut_ptr(), nbuf2.as_mut_ptr(), &raw mut nlen2),
            0
        );
        assert_eq!(&nbuf2, b"M12A    ");
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_leave_module();

        std::env::set_var("COB_DISABLE_WARNINGS", "1");
        assert_eq!(cob_put_s64_param(99, 0), -1);
        std::env::remove_var("COB_DISABLE_WARNINGS");
    }
}

/// Covers Group 5 & 6: all `cob_get/put_*_param`, `cob_get/put_field_*`, `store_numeric_edited_in_place`,
/// `register_module_symbol_wire` (`-8`), `cob_get/put_field_value`, `cob_watch_*`, and `CBL_GET_PROGRAM_INFO`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn lifecycle_param_field_accessors_symbols_watch_and_gpi_coverage() {
    let _serial = serial_lock();
    with_c_abi_state(|st| {
        st.reset();
        st.stop_run_exit_enabled = false;
    });
    run_param_and_field_accessor_checks();
    run_symbol_wire_and_watchpoint_checks();
    run_cbl_get_program_info_and_warn_checks();
    _ = (
        COB_FLAG_BINARY_SWAP,
        COB_FLAG_SIGN_SEPARATE,
        COB_TYPE_NUMERIC_PACKED,
    );
}

/// Failing pipe factory for `open_stderr_tee_pipe_with` error-branch coverage.
///
/// # Errors
///
/// Returns `io::Error` if an underlying filesystem or I/O stream operation fails.
fn failing_pipe_factory() -> std::io::Result<(std::io::PipeReader, std::io::PipeWriter)> {
    Err(std::io::Error::other("synthetic pipe failure"))
}

/// Unregistered raw `extern "C"` function never added to `coblang-dynload` registry.
const extern "C" fn unregistered_raw_fn() -> i32 {
    41
}

/// Compiles and probes shared-library `EXT10G` (matching entrypoint) and `NOEP10G` (missing entrypoint) in `tmp_dir`.
///
/// # Arguments
///
/// * `tmp_dir` - Scratch directory for temporary C sources and shared libraries.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `COB_LIBRARY_PATH` dynamic loading and missing-entrypoint checks."
)]
fn run_edge_compiled_dylib_call_checks(tmp_dir: &std::path::Path) {
    let c_src = tmp_dir.join("ext10g.c");
    let noep_src = tmp_dir.join("noep10g.c");
    let ext_so = tmp_dir.join(if cfg!(windows) {
        "EXT10G.dll"
    } else if cfg!(target_os = "macos") {
        "EXT10G.dylib"
    } else {
        "EXT10G.so"
    });
    let noep_so = tmp_dir.join(if cfg!(windows) {
        "NOEP10G.dll"
    } else if cfg!(target_os = "macos") {
        "NOEP10G.dylib"
    } else {
        "NOEP10G.so"
    });
    let _ignored = fs::write(
        &c_src,
        b"#ifdef _WIN32\n__declspec(dllexport)\n#endif\nint EXT10G(void) { return 31; }\n",
    );
    let _ignored = fs::write(
        &noep_src,
        b"#ifdef _WIN32\n__declspec(dllexport)\n#endif\nint OTHER_ONLY(void) { return 0; }\n",
    );
    let cc1 = compile_test_c_shared(&c_src, &ext_so);
    let cc2 = compile_test_c_shared(&noep_src, &noep_so);
    if cc1 && cc2 {
        let mut dummy_jb = 0_usize;
        // SAFETY: Serialized under `serial_lock`.
        unsafe {
            std::env::set_var("COB_LIBRARY_PATH", tmp_dir.to_string_lossy().as_ref());
            assert_eq!(
                coblang_rt_call_invoke(
                    c"M".as_ptr(),
                    b"EXT10G".as_ptr(),
                    6,
                    4,
                    0,
                    core::ptr::null(),
                    core::ptr::null_mut()
                ),
                0
            );
            cob_enter_exception_check((&raw mut dummy_jb).cast(), Some(test_siglongjmp_bridge));
            assert_eq!(
                cob_call_checked_inner(c"NOEP10G".as_ptr(), 0, core::ptr::null()),
                -1
            );
            let _ignored = cob_finish_exception_check(0);
            assert_eq!(
                cob_call_c_host(c"NOEP10G".as_ptr(), 0, core::ptr::null()),
                -1
            );
            assert_eq!(
                coblang_rt_call_invoke(
                    c"M".as_ptr(),
                    b"NOEP10G".as_ptr(),
                    7,
                    0,
                    0,
                    core::ptr::null(),
                    core::ptr::null_mut()
                ),
                -1
            );
            std::env::remove_var("COB_LIBRARY_PATH");
        }
    }
}

/// Exercises unregistered raw code pointers, `< 4096` guards, `COB_PROF_ENABLE` default path, and `.dylib` missing-entry errors.
///
/// # Arguments
///
/// * `tmp_dir` - Test `&std::path::Path` tmp dir argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises unregistered/dangling code pointer guards and dynamic `.dylib` probes."
)]
fn run_edge_raw_fn_prof_and_dylib_checks(tmp_dir: &std::path::Path) {
    let ca0 = CobFieldAttr::default_alphanumeric();
    let spa = ScalarParamAttr::from_cob_attr(ca0);
    assert_eq!(spa.to_cob_attr().field_type, COB_TYPE_ALPHANUMERIC);
    assert!(open_stderr_tee_pipe_with(-1, std::io::pipe).is_none());
    assert!(open_stderr_tee_pipe_with(2, failing_pipe_factory).is_none());
    start_exception_check_stderr_tee_with(failing_pipe_factory);
    record_signal_stmt_location(&"x".repeat(260));
    cob_sig_handler(13);
    assert_eq!(cob_leave_exception_check(99), -3);
    with_c_abi_state(CAbiRuntimeState::reset);

    // SAFETY: `unregistered_raw_fn` is a valid C-ABI fn; dangling pointers (`< 4096`) are rejected before dereferencing.
    unsafe {
        assert_eq!(
            cob_call_entry_vec(
                (unregistered_raw_fn as *const ()).cast(),
                0,
                core::ptr::null()
            ),
            41
        );
        let seven_words = [0_usize; 7];
        assert_eq!(
            cob_call_entry_vec(
                (unregistered_raw_fn as *const ()).cast(),
                7,
                seven_words.as_ptr()
            ),
            -1
        );
        assert_eq!(
            cob_call_entry_vec(std::ptr::dangling::<c_void>(), 0, core::ptr::null()),
            -1
        );
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                (unregistered_raw_fn as *const ()).cast::<u8>(),
                -1,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            0
        );
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                std::ptr::dangling::<u8>(),
                -1,
                1,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        with_c_abi_state(|st| {
            st.exit_procs.push((100, 10));
            st.error_procs
                .push((unregistered_raw_fn as *const ()).expose_provenance());
        });
        run_registered_exit_procs_once();
        assert!(!run_registered_error_procs("unreg"));

        std::env::remove_var("COB_IS_RUNNING_IN_TESTMODE");
        std::env::remove_var("COB_PROF_FILE");
        std::env::set_var("COB_PROF_ENABLE", "YES");
        let prev_cwd = std::env::current_dir().ok();
        let _ignored = std::env::set_current_dir(tmp_dir);
        assert_eq!(cob_tidy_c_abi(), 0);
        if let Some(d) = prev_cwd {
            let _ignored = std::env::set_current_dir(d);
        }
        std::env::remove_var("COB_PROF_ENABLE");

        with_global_runtime(|rt| {
            rt.display_staging_mut().clear();
            rt.display_staging_mut().push_raw(b"COB_NUL_VAL_10G");
            rt.flush_display_to_env_target(
                coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentName,
            );
            rt.display_staging_mut().push_raw(b"A\0B");
            rt.flush_display_to_env_target(
                coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentValue,
            );
        });
        assert!(cob_getenv(c"COB_NUL_VAL_10G".as_ptr().cast()).is_null());
    }
    run_edge_compiled_dylib_call_checks(tmp_dir);
}

/// Exercises malformed BCD/frame edge branches, recursive `INITIAL` with `m12`, and `CobFile` bridge skip guards.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises malformed BCD/frame edge branches and `CobFile` bridge skip guards."
)]
fn run_edge_bcd_recursive_and_bridge_skip_checks() {
    let bad_bcd = [0xFF_u8, 0xFF];
    // SAFETY: Valid stack buffers.
    unsafe {
        let mut s6 = [0_u64, 0];
        let mut s7 = [0_u64, 0];
        let _ignored = coblang_rt_get_call_param((-6_i64).cast_unsigned(), s6.as_mut_ptr());
        let _ignored = coblang_rt_get_call_param((-7_i64).cast_unsigned(), s7.as_mut_ptr());

        let meta_bcd = [
            bad_bcd.as_ptr() as u64,
            pack_explicit_meta(
                2,
                COB_TYPE_NUMERIC_PACKED,
                3,
                0,
                0,
                ExplicitMetaFlags::NONE,
                1,
            ),
            bad_bcd.as_ptr() as u64,
            pack_explicit_meta(2, 0, 0, 0, 0, ExplicitMetaFlags::NONE, 0),
        ];
        let sv_bcd = coblang_rt_push_call_frame(
            c"CALLER\tno_colon_loc".as_ptr(),
            c"CALLEE".as_ptr(),
            2,
            meta_bcd.as_ptr(),
        );
        let _ignored = coblang_rt_get_call_param((-6_i64).cast_unsigned(), s6.as_mut_ptr());
        let _ignored = coblang_rt_get_call_param((-7_i64).cast_unsigned(), s7.as_mut_ptr());
        let _ignored = coblang_rt_pop_call_frame(sv_bcd, 0);

        with_c_abi_state(|st| {
            st.module_stack
                .push(coblang_rt::cob_lifecycle_abi::ActiveModuleFrame {
                    module_name: String::from("RAWF"),
                    param_ptrs: vec![1, 0],
                    param_sizes: vec![usize::MAX - 8, 0],
                    ..Default::default()
                });
        });
        let _ignored = coblang_rt_get_call_param((-6_i64).cast_unsigned(), s6.as_mut_ptr());
        let _ignored = coblang_rt_get_call_param((-7_i64).cast_unsigned(), s7.as_mut_ptr());
        assert!(cob_get_picx_param(1, core::ptr::null_mut(), 0).is_null());
        assert!(cob_get_grp_param(1, core::ptr::null_mut(), 0).is_null());
        assert!(cob_get_grp_param(2, core::ptr::null_mut(), 0).is_null());
        assert!(!cob_get_picx_param(2, core::ptr::null_mut(), 0).is_null());
        assert_eq!(cob_get_s64_param(2), 0);
        with_c_abi_state(|st| {
            let _ignored = st.module_stack.pop();
        });
    }

    register_in_binary_module(
        "INIT_NONREC_10G",
        ResolvedEntrySymbol::from_thunk(target_ret77, thunk_ret77, None)
            .with_program_flags(coblang_dynload::EntryProgramFlags::NONREC_INITIAL),
    );
    register_in_binary_module(
        "CHAIN_NO_LOC_10G",
        ResolvedEntrySymbol::from_fn(target_ret77)
            .with_program_flags(coblang_dynload::EntryProgramFlags::CHAINING),
    );
    // SAFETY: Valid UTF-8 slices and C strings.
    unsafe {
        with_global_runtime(|rt| rt.exceptions_mut().clear_last_exception());
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                b" CHAIN_NO_LOC_10G".as_ptr(),
                17,
                2,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_enter_module(
            b"INIT_NONREC_10G".as_ptr(),
            15,
            b"init.cob".as_ptr(),
            8,
        );
        assert_eq!(
            coblang_rt_call_invoke(
                c"INIT_NONREC_10G\tinit.cob:3".as_ptr(),
                b"INIT_NONREC_10G".as_ptr(),
                15,
                1,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_leave_module();
    }
    run_edge_cobfile_bridge_skips();
}

/// Exercises `CobFile + CobX91FileBridge` edge skips (bad magic, null `assign`, null `assign.data`, `DisplayDevice`).
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `CobFile + CobX91FileBridge` stack descriptor edge skips."
)]
fn run_edge_cobfile_bridge_skips() {
    let disp_wire = make_lifecycle_ls_wire_spec(76, "FDISP", WireAssignKind::DisplayDevice);
    let mut assign_txt = *b"dev.txt\0";
    let def_a = CobFieldAttr::default_alphanumeric();
    let mut null_d_fld = CobField {
        size: 0,
        data: core::ptr::null_mut(),
        attr: &raw const def_a,
    };
    let mut ok_a_fld = CobField {
        size: assign_txt.len(),
        data: assign_txt.as_mut_ptr(),
        attr: &raw const def_a,
    };
    let mut br_bad_magic = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
    let mut br_null_asg = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
    let mut br_null_dat = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
    let mut br_disp = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
    let base_cf = CobFile {
        select_name: core::ptr::null(),
        file_status: core::ptr::null_mut(),
        assign: core::ptr::null_mut(),
        record: core::ptr::null_mut(),
        variable_record: core::ptr::null_mut(),
        record_min: 10,
        record_max: 10,
        fd: -1,
        organization: 1,
        access_mode: 1,
        lock_mode: 0,
        open_mode: 0,
        flag_optional: 0,
    };
    let ok_tr = CobX91FileBridge {
        magic: COB_X91_FILE_BRIDGE_MAGIC,
        is_line_sequential: 1,
        spec_ptr: disp_wire.as_ptr(),
        spec_len: disp_wire.len(),
        dyn_ptr: core::ptr::null(),
        dyn_len: 0,
        status_ptr: core::ptr::null_mut(),
    };
    write_cob_file_x91_bridge_pair(&mut br_null_asg, base_cf, ok_tr);
    write_cob_file_x91_bridge_pair(
        &mut br_null_dat,
        CobFile {
            assign: &raw mut null_d_fld,
            ..base_cf
        },
        ok_tr,
    );
    write_cob_file_x91_bridge_pair(
        &mut br_disp,
        CobFile {
            assign: &raw mut ok_a_fld,
            ..base_cf
        },
        ok_tr,
    );
    let b_len = br_disp.len() as u64;
    let br_meta = [
        br_bad_magic.as_mut_ptr() as u64,
        b_len,
        br_null_asg.as_ptr() as u64,
        b_len,
        br_null_dat.as_ptr() as u64,
        b_len,
        br_disp.as_ptr() as u64,
        b_len,
    ];
    register_in_binary_module(
        "EXIT_COB_10G",
        ResolvedEntrySymbol::from_thunk(target_ret77, thunk_ret77, None),
    );
    // SAFETY: Stack buffers of exact `CobFile + CobX91FileBridge` size.
    unsafe {
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                b"EXIT_COB_10G".as_ptr(),
                12,
                0,
                4,
                br_meta.as_ptr(),
                core::ptr::null_mut()
            ),
            0
        );
    }
}

/// Exercises `cob_get_field_str_buffered`, `cob_put_field_str`, watchpoint guards, `CBL_GET_PROGRAM_INFO` flags, and empty `-8` headers.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `cob_get_field_str_buffered`, `cob_put_field_str`, watchpoints, and `CBL_GET_PROGRAM_INFO`."
)]
fn run_remaining_field_str_watch_and_gpi_edge_checks() {
    let mut vbuf = [0 as c_char; 32];
    // SAFETY: Valid stack buffers.
    unsafe {
        let empty_fld = CobField {
            size: 0,
            data: core::ptr::null_mut(),
            attr: core::ptr::null(),
        };
        assert!(!cob_get_field_str_buffered(&raw const empty_fld).is_null());
        assert_eq!(cob_put_field_str(&raw const empty_fld, c"X".as_ptr()), -1);
        let mut bad_bcd_mut = [0xFF_u8, 0xFF];
        let bcd_attr = CobFieldAttr {
            field_type: COB_TYPE_NUMERIC_PACKED,
            digits: 3,
            scale: 0,
            flags: COB_FLAG_HAVE_SIGN,
            pic_ptr: core::ptr::null(),
        };
        let bad_bcd_fld = CobField {
            size: 2,
            data: bad_bcd_mut.as_mut_ptr(),
            attr: &raw const bcd_attr,
        };
        assert!(!cob_get_field_str_buffered(&raw const bad_bcd_fld).is_null());
        let mut small_u8 = [0_u8; 1];
        let u1_attr = CobFieldAttr {
            field_type: COB_TYPE_NUMERIC_DISPLAY,
            digits: 1,
            scale: 0,
            flags: 0,
            pic_ptr: core::ptr::null(),
        };
        let u1_fld = CobField {
            size: 1,
            data: small_u8.as_mut_ptr(),
            attr: &raw const u1_attr,
        };
        let _ignored = cob_put_field_str(
            &raw const u1_fld,
            c"99999999999999999999999999999999999999999".as_ptr(),
        );

        assert_eq!(
            cob_watch_field_value(c"UNDEF_MOD_10G".as_ptr(), c"X".as_ptr()),
            0
        );
        assert_eq!(
            cob_watch_check(core::ptr::null_mut(), core::ptr::null_mut()),
            0
        );

        let mut pblk = [0_u8; 28];
        assert_eq!(
            CBL_GET_PROGRAM_INFO(
                0,
                pblk.as_mut_ptr(),
                core::ptr::null_mut(),
                core::ptr::null_mut()
            ),
            0
        );
        let sv_gpi =
            coblang_rt_push_call_frame(c"G1".as_ptr(), c"G2".as_ptr(), 0, core::ptr::null());
        core::ptr::write_unaligned(pblk.as_mut_ptr().add(4).cast::<u32>(), 1);
        assert_eq!(
            CBL_GET_PROGRAM_INFO(
                0,
                pblk.as_mut_ptr(),
                core::ptr::null_mut(),
                core::ptr::null_mut()
            ),
            0
        );
        core::ptr::write_unaligned(pblk.as_mut_ptr().add(4).cast::<u32>(), 0);
        assert_eq!(
            CBL_GET_PROGRAM_INFO(
                2,
                pblk.as_mut_ptr(),
                core::ptr::null_mut(),
                core::ptr::null_mut()
            ),
            0
        );
        let _ignored = coblang_rt_pop_call_frame(sv_gpi, 0);

        assert_eq!(
            cob_get_field_value(core::ptr::null(), c"X".as_ptr(), 32, vbuf.as_mut_ptr()),
            1
        );
        cob_get_field_value(core::ptr::null(), c"X".as_ptr(), 0, core::ptr::null_mut());
        let mut empty_hdr = ["\n".as_ptr() as u64, 1, 0, 0];
        let _ignored = coblang_rt_get_call_param((-8_i64).cast_unsigned(), empty_hdr.as_mut_ptr());
    }
}

/// Covers remaining closures, error branches, and boundary cases in `cob_lifecycle_abi.rs`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `cob_get_name_line`, `cob_get_field_str_buffered`, watchpoints, and `CBL_GET_PROGRAM_INFO` flags."
)]
fn lifecycle_remaining_edge_branches_coverage() {
    let _serial = serial_lock();
    with_c_abi_state(|st| {
        st.stop_run_exit_enabled = false;
        st.reset();
    });
    let tmp_dir = std::env::temp_dir().join("coblang_10g_lc_edge");
    let _ignored = fs::create_dir_all(&tmp_dir);
    run_edge_raw_fn_prof_and_dylib_checks(&tmp_dir);
    run_edge_bcd_recursive_and_bridge_skip_checks();

    // SAFETY: Valid stack buffers.
    unsafe {
        with_c_abi_state(|st| st.module_stack.clear());
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_enter_module(
            b"SYMMOD10G".as_ptr(),
            9,
            b"s.cob".as_ptr(),
            5,
        );
        with_global_runtime(|rt| rt.exceptions_mut().clear_last_exception());
        let mut p_out = [0 as c_char; 32];
        let mut l_out = 0_i32;
        assert_eq!(cob_get_name_line(p_out.as_mut_ptr(), &raw mut l_out), 0);
        let mut vbuf = [0 as c_char; 32];
        let _ignored = cob_get_field_value(
            core::ptr::null(),
            c"NO_SUCH".as_ptr(),
            32,
            vbuf.as_mut_ptr(),
        );
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_leave_module();

        with_global_runtime(|rt| {
            rt.exceptions_mut().raise(ExceptionRecord {
                code: ExceptionCode::EcProgramNotFound,
                statement: String::from("CALL"),
                location: String::from("EXC_PROG; PARA; 91"),
                file_name: String::new(),
            });
        });
        assert_eq!(cob_get_name_line(p_out.as_mut_ptr(), &raw mut l_out), 91);
        assert_eq!(
            cob_get_name_line(core::ptr::null_mut(), core::ptr::null_mut()),
            91
        );
    }
    run_remaining_field_str_watch_and_gpi_edge_checks();
    run_strict_100_branch_closure_part1(&tmp_dir);
    run_strict_100_branch_closure_part2();
    run_strict_100_branch_closure_part3();
    let _ignored = fs::remove_dir_all(&tmp_dir);
}

/// Callee helper that pops `module_stack` during execution to exercise empty-stack post-call guards.
extern "C" fn callee_pops_module_stack() -> i32 {
    #[expect(
        unsafe_code,
        reason = "Calls `cob_module_leave(null)` to empty `module_stack`."
    )]
    // SAFETY: Null `module` is explicitly supported by `cob_module_leave`.
    unsafe {
        cob_module_leave(core::ptr::null_mut());
    }
    13
}

/// Exercises argv stderr redirection, `cob_tidy_c_abi` profiler outputs, exception-check edges, and `cob_call_error_to_writer`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI profiler tidy, exception-check guards, and call-error writers."
)]
fn run_strict_100_prof_tidy_and_call_error_edges() {
    // SAFETY: Serialized under `serial_lock` with valid C strings and stack pointers.
    unsafe {
        with_c_abi_state(|st| {
            st.apply_argv_stderr_redirection_from_args(&[String::from("p"), String::from("2>/")]);
            let tmp_argv_err = std::env::temp_dir().join("coblang_10g_argv_err.log");
            st.apply_argv_stderr_redirection_from_args(&[
                String::from("p"),
                String::from("2>"),
                tmp_argv_err.to_string_lossy().into_owned(),
            ]);
            st.restore_redirected_stdio();
            let _ignored = fs::remove_file(&tmp_argv_err);
        });
        cob_set_location(
            c"f.cob".as_ptr(),
            0,
            core::ptr::null(),
            core::ptr::null(),
            core::ptr::null(),
        );

        let tmp_prof_csv = std::env::temp_dir().join("coblang_10g_edge_prof.csv");
        std::env::set_var("COB_PROF_FILE", &tmp_prof_csv);
        std::env::remove_var("COB_PROF_ENABLE");
        with_global_runtime(|rt| {
            let prof = rt.exceptions_mut().profiler_mut();
            let fid = prof.register_frame("M", "P", "s.cob", 1, ProfileNodeKind::Paragraph);
            prof.record_hit(fid);
        });
        assert_eq!(cob_tidy_c_abi(), 0);
        let _ignored = fs::remove_file(&tmp_prof_csv);
        with_c_abi_state(|st| st.stop_run_exit_enabled = false);
        std::env::set_var("COB_IS_RUNNING_IN_TESTMODE", "1");
        assert_eq!(cob_tidy_c_abi(), 0);
        std::env::remove_var("COB_IS_RUNNING_IN_TESTMODE");
        std::env::remove_var("COB_PROF_ENABLE");
        assert_eq!(cob_tidy_c_abi(), 0);
        std::env::set_var("COB_PROF_ENABLE", "1");
        let missing_prof_csv = std::env::temp_dir()
            .join("coblang_10g_nonexistent_prof_dir")
            .join("unwritable_prof.csv");
        std::env::set_var("COB_PROF_FILE", &missing_prof_csv);
        assert_eq!(cob_tidy_c_abi(), 0);
        std::env::remove_var("COB_PROF_ENABLE");
        std::env::remove_var("COB_PROF_FILE");

        let mut dummy_env = 0_usize;
        cob_enter_exception_check((&raw mut dummy_env).cast(), None);
        try_intercept_stop_run_or_fatal(Some(0));
        cob_enter_exception_check((&raw mut dummy_env).cast(), None);
        cob_sig_handler(11);
        cob_enter_exception_check(core::ptr::null_mut(), None);
        assert_eq!(cob_leave_exception_check(4), -3);

        with_c_abi_state(|st| st.module_stack.clear());
        cob_module_leave(core::ptr::null_mut());
        register_in_binary_module(
            "POP_STACK_10G",
            ResolvedEntrySymbol::from_fn(callee_pops_module_stack),
        );
        assert_eq!(
            cob_call(c"POP_STACK_10G".as_ptr(), 0, core::ptr::null()),
            13
        );
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                b"POP_STACK_10G".as_ptr(),
                13,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            0
        );

        with_c_abi_state(|st| st.last_unresolved_call.clear());
        assert_eq!(cob_call_error(), -1);
        let mut wbuf = Vec::new();
        assert_eq!(cob_call_error_to_writer(&mut wbuf), -1);
        with_c_abi_state(|st| st.last_unresolved_call = String::from("SOME_MISS"));
        assert_eq!(cob_call_error(), -1);
        assert_eq!(cob_call_error_to_writer(&mut wbuf), -1);
    }
}

/// Exercises stdio redirection errors, signal regime arms, version/prof/exit predicates, and exception-check edges.
///
/// # Arguments
///
/// * `tmp_dir` - Scratch directory for temporary files.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI signal, stdio, version, profiler, and exception-check edge branches."
)]
fn run_strict_100_branch_closure_part1(tmp_dir: &std::path::Path) {
    _ = tmp_dir;
    assert_eq!(run_lifecycle_worker("argv_redir", &["2>"], None), 0);
    assert_eq!(run_lifecycle_worker("argv_redir", &["2>/"], None), 0);
    run_longjmp_checks_worker();

    // SAFETY: Serialized under `serial_lock` with valid C strings and stack pointers.
    unsafe {
        // Stdio env open failure branches (`File::open` Err on missing stdin, `OpenOptions::open` Err on `/`).
        std::env::set_var("COB_STDIN_FILE", "/nonexistent_10g_stdin_path_xyz");
        std::env::set_var("COB_STDOUT_FILE", "/");
        with_c_abi_state(CAbiRuntimeState::apply_env_stdio_redirections);
        std::env::remove_var("COB_STDIN_FILE");
        std::env::remove_var("COB_STDOUT_FILE");

        // Signal regime: `include_sigsegv == false && regime.is_some()`, `SIG_ERR`, and `mode == 1` arms.
        std::env::set_var("COB_SIGNAL_REGIME", "0");
        with_c_abi_state(|st| {
            st.stop_run_exit_enabled = false;
            st.reset();
            st.install_one_signal(-1, 0, 0);
        });
        std::env::set_var("COB_SIGNAL_REGIME", "1");
        let prev_dfl = signal(11, 0);
        with_c_abi_state(|st| {
            st.install_signal_regime_handlers(false);
            st.install_one_signal(11, cob_sig_handler as *const () as usize, 1);
            st.restore_signal_handlers();
        });
        let _ignored = signal(11, prev_dfl);
        std::env::remove_var("COB_SIGNAL_REGIME");

        // `should_exit_on_unhandled_call_error` short-circuit arms.
        with_c_abi_state(|st| {
            st.reset();
            st.stop_run_exit_enabled = true;
        });
        with_global_runtime(|rt| rt.initialize(Vec::new()));
        assert!(!should_exit_on_unhandled_call_error());
        with_global_runtime(|rt| rt.initialize(vec![String::from("p")]));
        assert!(should_exit_on_unhandled_call_error());
        with_global_runtime(|rt| rt.initialize(Vec::new()));
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_enter_module(
            b"EXM".as_ptr(),
            3,
            b"e.cob".as_ptr(),
            5,
        );
        assert!(should_exit_on_unhandled_call_error());
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_leave_module();
        with_c_abi_state(|st| {
            st.set_c_host_active();
        });
        assert!(should_exit_on_unhandled_call_error());
        with_c_abi_state(|st| {
            st.stop_run_exit_enabled = false;
            st.reset();
        });

        // `cob_current_module_ptr` null fallback guard (`saved` and restored).
        let saved_fb = with_c_abi_state(|st| {
            let prev = st.fallback_module_addr;
            st.fallback_module_addr = 0;
            prev
        });
        assert!(cob_current_module_ptr().is_null());
        with_c_abi_state(|st| st.fallback_module_addr = saved_fb);

        // `cob_check_version` `pat <= 0` False (`4.0.1`), `patchlev <= 0` False (`patchlev = 1`), `min == 0` False (`4.1.0`), and malformed packver strings.
        assert_eq!(
            cob_check_version(c"p.cob".as_ptr(), c"4.0.1".as_ptr(), 0),
            1
        );
        assert_eq!(
            cob_check_version(c"p.cob".as_ptr(), c"4.0.0".as_ptr(), 1),
            1
        );
        assert_eq!(
            cob_check_version(c"p.cob".as_ptr(), c"4.1.0".as_ptr(), 0),
            1
        );
        assert_eq!(cob_check_version(c"p.cob".as_ptr(), c"4".as_ptr(), 0), 1);
        assert_eq!(cob_check_version(c"p.cob".as_ptr(), c"4.x".as_ptr(), 0), 1);
        assert_eq!(
            cob_check_version(c"p.cob".as_ptr(), c"4.0.x".as_ptr(), 0),
            1
        );
    }
    run_strict_100_prof_tidy_and_call_error_edges();
}

/// Exercises selectors `-6`, `-7`, and `coblang_rt_get_call_param` `want_c_strlen` (`u64::MAX`) edge arms.
///
/// # Safety
///
/// Caller must hold `serial_lock` so `module_stack` mutations are serialized.
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_get_call_param` `-6`, `-7`, and C-strlen length query arms."
)]
unsafe fn run_strict_100_selectors_67_edges() {
    let sample = *b"12345678";
    let p_addr = sample.as_ptr() as usize;
    with_c_abi_state(|st| {
        st.module_stack
            .push(coblang_rt::cob_lifecycle_abi::ActiveModuleFrame {
                module_name: String::from("DEC67"),
                param_ptrs: vec![p_addr, p_addr, p_addr, p_addr, p_addr, 0],
                param_sizes: vec![2, 4, 4, 4, 4, 0],
                param_attrs: vec![
                    ScalarParamAttr {
                        field_type: COB_TYPE_NUMERIC_FLOAT,
                        digits: 0,
                        scale: 0,
                        flags: 0,
                    },
                    ScalarParamAttr {
                        field_type: COB_TYPE_NUMERIC_DOUBLE,
                        digits: 0,
                        scale: 0,
                        flags: 0,
                    },
                    ScalarParamAttr {
                        field_type: COB_TYPE_ALPHANUMERIC,
                        digits: 0,
                        scale: 0,
                        flags: 0,
                    },
                    ScalarParamAttr {
                        field_type: COB_TYPE_NUMERIC_EDITED,
                        digits: 4,
                        scale: 0,
                        flags: 0,
                    },
                    ScalarParamAttr {
                        field_type: COB_TYPE_GROUP,
                        digits: 0,
                        scale: 0,
                        flags: 0,
                    },
                    ScalarParamAttr::default(),
                ],
                ..Default::default()
            });
    });
    // SAFETY: `sample` remains live on the stack until `st.module_stack.pop()` below.
    unsafe {
        for idx in 0..5_u64 {
            let mut s6 = [idx, 0];
            let mut s7 = [idx, 0];
            let _ignored = coblang_rt_get_call_param((-6_i64).cast_unsigned(), s6.as_mut_ptr());
            let _ignored = coblang_rt_get_call_param((-7_i64).cast_unsigned(), s7.as_mut_ptr());
        }
        let mut out_sz = u64::MAX;
        let _ignored = coblang_rt_get_call_param(0, &raw mut out_sz);
        out_sz = u64::MAX;
        let _ignored = coblang_rt_get_call_param(5, &raw mut out_sz);
    }
    with_c_abi_state(|st| {
        let _ignored = st.module_stack.pop();
    });
}

/// Exercises `current_m12_caller_id`, `current_runtime_file_line`, `coblang_rt_copy_cli_arg`, and `is_program_currently_active` edge arms.
///
/// # Safety
///
/// Caller must hold `serial_lock` so global runtime and module-stack mutations are serialized.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises M12 module stack, CLI arg copying, and active-program cancellation edges."
)]
unsafe fn run_strict_100_m12_caller_and_cli_edges() {
    assert!(current_m12_caller_id().is_none());
    assert!(!is_program_currently_active("   "));
    with_c_abi_state(|st| {
        st.reset();
        st.module_stack
            .push(coblang_rt::cob_lifecycle_abi::ActiveModuleFrame {
                module_name: String::new(),
                source_file: String::from("only_file.cob"),
                line: 0,
                ..Default::default()
            });
    });
    // SAFETY: Static byte slices and valid stack buffer `cli_b`.
    unsafe {
        let _ignored =
            coblang_rt::m12_abi::coblang_rt_m12_enter_module(b"M12P".as_ptr(), 4, b"".as_ptr(), 0);
        with_global_runtime(|rt| {
            rt.exceptions_mut().raise(ExceptionRecord {
                code: ExceptionCode::EcProgramNotFound,
                statement: String::from("CALL"),
                location: String::from("M12P; PARA; 12"),
                file_name: String::new(),
            });
        });
        assert!(current_runtime_file_line().is_none());
        with_global_runtime(|rt| {
            rt.exceptions_mut().raise(ExceptionRecord {
                code: ExceptionCode::EcProgramNotFound,
                statement: String::from("CALL"),
                location: String::from("M12P; PARA; not_num"),
                file_name: String::new(),
            });
        });
        assert!(current_runtime_file_line().is_none());
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_enter_module(
            b"M12C".as_ptr(),
            4,
            b"c.cob".as_ptr(),
            5,
        );
        assert!(!is_program_currently_active("UNRELATED_TARGET_10G"));
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_leave_module();
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_leave_module();
        with_c_abi_state(|st| st.module_stack.clear());

        with_global_runtime(|rt| rt.initialize(vec![String::from("prog"), String::new()]));
        let mut cli_b = [0_u8; 4];
        assert_eq!(coblang_rt_copy_cli_arg(1, cli_b.as_mut_ptr(), 4), 0);
        with_c_abi_state(|st| {
            st.module_stack
                .push(coblang_rt::cob_lifecycle_abi::ActiveModuleFrame {
                    module_name: String::from("ACT_EC_10G"),
                    source_file: String::from("ec_loc.cob"),
                    line: 9,
                    ..Default::default()
                });
        });
        assert_eq!(coblang_rt_copy_cli_arg(1, cli_b.as_mut_ptr(), 4), -1);
        coblang_rt_cancel_by_slice(b"ACT_EC_10G".as_ptr(), 10);
        assert_eq!(cob_put_s64_param(99, 0), -1);
        assert_eq!(cob_get_param_type(-1), -1);
        with_c_abi_state(|st| st.module_stack.clear());
    }
}

/// Exercises `cob_call_c_host`, `cob_call_entry_vec`, selectors `-2`..`-8`, `current_runtime_file_line`, and call metadata/invoke edges.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI call dispatch, special negative selectors, and `CobFile` bridge sync edges."
)]
fn run_strict_100_branch_closure_part2() {
    let alias_addr = (unregistered_raw_fn as *const ()).expose_provenance();
    register_in_binary_module(
        "ALIAS_COB_10G",
        ResolvedEntrySymbol::from_cobol_in_binary(target_ret77, Some(alias_addr), None),
    );
    // SAFETY: Valid stack buffers and registered function pointers.
    unsafe {
        // `cob_call_c_host` builtin hit + suppressed error-proc hit.
        assert!(cob_call_c_host(c"C$GETPID".as_ptr(), 0, core::ptr::null()) >= 0);
        register_in_binary_module(
            "ERR_CONSUME_10G",
            ResolvedEntrySymbol::from_fn(err_proc_consume),
        );
        with_c_abi_state(|st| {
            st.error_procs
                .push((err_proc_consume as *const ()).expose_provenance());
        });
        assert_eq!(
            cob_call_c_host(c"NO_SUCH_HOST_10G".as_ptr(), 0, core::ptr::null()),
            -1
        );

        // `cob_call_entry_vec` negative `arg_count`, null `arg_words` with `n > 0`, and `c_alias_addr == Some(code_addr)`.
        let fn_p = (target_ret77 as *const ()).cast::<c_void>();
        assert_eq!(cob_call_entry_vec(fn_p, -1, core::ptr::null()), 77);
        assert_eq!(cob_call_entry_vec(fn_p, 2, core::ptr::null()), 77);
        assert_eq!(
            cob_call_entry_vec(
                core::ptr::with_exposed_provenance::<c_void>(alias_addr),
                0,
                core::ptr::null()
            ),
            41
        );

        // Selector `-2` (`latch_cobol_returning_packet`) & `-3` (`apply_returning_packet_writeback`) edge arms.
        let mut v4 = 7_i32.to_ne_bytes();
        let bad_spec = [0xFF_u8, 0xFF];
        let mut latch_empty_value = [v4.as_mut_ptr() as u64, 0, 0, 0];
        let _ignored =
            coblang_rt_get_call_param((-2_i64).cast_unsigned(), latch_empty_value.as_mut_ptr());
        let mut latch_empty_spec = [v4.as_mut_ptr() as u64, 4, bad_spec.as_ptr() as u64, 0];
        let _ignored =
            coblang_rt_get_call_param((-2_i64).cast_unsigned(), latch_empty_spec.as_mut_ptr());
        let mut p2_bad = [v4.as_mut_ptr() as u64, 4, bad_spec.as_ptr() as u64, 2];
        let _ignored = coblang_rt_get_call_param((-2_i64).cast_unsigned(), p2_bad.as_mut_ptr());

        let mut dst8 = [0_u8; 8];
        let mut wb_dlen_zero = [dst8.as_mut_ptr() as u64, 0, 0, 0, 0];
        let _ignored =
            coblang_rt_get_call_param((-3_i64).cast_unsigned(), wb_dlen_zero.as_mut_ptr());
        with_c_abi_state(|st| st.last_cobol_return = Some((vec![1, 2], Vec::new())));
        let mut p3_nospec = [dst8.as_mut_ptr() as u64, 8, bad_spec.as_ptr() as u64, 2, 0];
        let _ignored = coblang_rt_get_call_param((-3_i64).cast_unsigned(), p3_nospec.as_mut_ptr());
        with_c_abi_state(|st| {
            st.last_cobol_return = None;
            st.last_raw_ret64 = 0;
        });
        let mut p3_ptr_rc = [dst8.as_mut_ptr() as u64, 8, 0, 0, 55];
        let _ignored = coblang_rt_get_call_param((-3_i64).cast_unsigned(), p3_ptr_rc.as_mut_ptr());
        let mut p3_fall1 = [dst8.as_mut_ptr() as u64, 4, 0, 0, 55];
        let _ignored = coblang_rt_get_call_param((-3_i64).cast_unsigned(), p3_fall1.as_mut_ptr());
        let mut p3_fall2 = [dst8.as_mut_ptr() as u64, 4, 0, 4, 55];
        let _ignored = coblang_rt_get_call_param((-3_i64).cast_unsigned(), p3_fall2.as_mut_ptr());

        // Selector `-4` & `-8` edge arms.
        let sv_loc = coblang_rt_push_call_frame(
            c"CALLER\t   ".as_ptr(),
            c"CALLEE".as_ptr(),
            0,
            core::ptr::null(),
        );
        for s in [
            c"nocolon".as_ptr(),
            c"f.cob:abc".as_ptr(),
            c"f.cob:0".as_ptr(),
        ] {
            let _ignored = coblang_rt_get_call_param((-4_i64).cast_unsigned(), s.cast_mut().cast());
        }
        let _ignored = coblang_rt_pop_call_frame(sv_loc, 0);
        let _ignored = coblang_rt_get_call_param((-8_i64).cast_unsigned(), core::ptr::null_mut());
        let mut wire_ptr_zero = [0_u64, 4, 0, 0];
        let _ignored =
            coblang_rt_get_call_param((-8_i64).cast_unsigned(), wire_ptr_zero.as_mut_ptr());
        let mut wire_len_zero = [1_u64, 0, 0, 0];
        let _ignored =
            coblang_rt_get_call_param((-8_i64).cast_unsigned(), wire_len_zero.as_mut_ptr());
        let mut dummy_addr = 0_u64;
        let mut p8_ac0 = [
            "MODONLY\n".as_ptr() as u64,
            8,
            (&raw mut dummy_addr) as u64,
            0,
        ];
        let _ignored = coblang_rt_get_call_param((-8_i64).cast_unsigned(), p8_ac0.as_mut_ptr());

        run_strict_100_selectors_67_edges();
        run_strict_100_m12_caller_and_cli_edges();
        run_meta_invoke_and_bridge_edge_arms();
    }
}

/// Builds the 20-word `BY VALUE` and legacy-flag metadata edge array for `unpack_call_meta` tests.
///
/// # Arguments
///
/// * `val_ptr` - Address of a 4-byte numeric/alphanumeric buffer for `BY_VAL_COPY` probes.
fn build_unpack_call_meta_edge_words(val_ptr: u64) -> [u64; 20] {
    [
        5_u64,
        pack_explicit_meta(
            2,
            COB_TYPE_NUMERIC_DISPLAY,
            2,
            0,
            2,
            ExplicitMetaFlags::NONE,
            0x00,
        ),
        5_u64,
        pack_explicit_meta(
            2,
            COB_TYPE_NUMERIC_DISPLAY,
            2,
            0,
            2,
            ExplicitMetaFlags::NONE,
            0x01,
        ),
        5_u64,
        pack_explicit_meta(
            4,
            COB_TYPE_NUMERIC_BINARY,
            9,
            0,
            2,
            ExplicitMetaFlags::NONE,
            0x01,
        ),
        5_u64,
        pack_explicit_meta(
            0,
            COB_TYPE_NUMERIC_BINARY,
            9,
            0,
            2,
            ExplicitMetaFlags::BIG_ENDIAN,
            0x01,
        ),
        5_u64,
        pack_explicit_meta(
            16,
            COB_TYPE_NUMERIC_BINARY,
            9,
            0,
            2,
            ExplicitMetaFlags::BIG_ENDIAN,
            0x01,
        ),
        5_u64,
        pack_explicit_meta(
            4,
            COB_TYPE_NUMERIC_FLOAT,
            0,
            0,
            2,
            ExplicitMetaFlags::NONE,
            0x01,
        ),
        0_u64,
        pack_explicit_meta(
            4,
            COB_TYPE_NUMERIC_DISPLAY,
            4,
            0,
            2,
            ExplicitMetaFlags::BY_VAL_COPY,
            0,
        ),
        val_ptr,
        pack_explicit_meta(
            0,
            COB_TYPE_NUMERIC_DISPLAY,
            4,
            0,
            2,
            ExplicitMetaFlags::BY_VAL_COPY,
            0,
        ),
        val_ptr,
        pack_explicit_meta(
            4,
            COB_TYPE_ALPHANUMERIC,
            0,
            0,
            2,
            ExplicitMetaFlags::BY_VAL_COPY,
            0,
        ),
        0_u64,
        2_u64 << 56,
    ]
}

/// Exercises `handle_unresolved_call_invoke`, `decode_and_warn_call_target`, and `handle_chaining_call_invoke` edge arms.
///
/// # Safety
///
/// Caller must hold [`TEST_LOCK`] so global runtime and error-proc state mutations are serialized.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_call_invoke` unresolved, warning-suppression, and chaining edge arms."
)]
unsafe fn run_unresolved_and_chaining_invoke_edge_arms() {
    // SAFETY: Caller holds `TEST_LOCK` and all C/byte slices are static literals.
    unsafe {
        with_c_abi_state(CAbiRuntimeState::reset);
        with_global_runtime(|rt| rt.exceptions_mut().clear_last_exception());
        assert_eq!(
            coblang_rt_call_invoke(
                c"M\t:12".as_ptr(),
                b"MISS_COLON_10G".as_ptr(),
                14,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        let _ignored = coblang_rt::m13_abi::coblang_rt_m13_set_turn(
            i32::from(ExceptionCode::EcProgramNotFound.to_abi_id()),
            1,
        );
        assert_eq!(
            coblang_rt_call_invoke(
                c"M".as_ptr(),
                b"MISS_EC_10G".as_ptr(),
                11,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        let _ignored = coblang_rt::m13_abi::coblang_rt_m13_set_turn(
            i32::from(ExceptionCode::EcProgramNotFound.to_abi_id()),
            0,
        );
        with_c_abi_state(|st| {
            st.error_procs
                .push((err_proc_consume as *const ()).expose_provenance());
        });
        assert_eq!(
            coblang_rt_call_invoke(
                c"M".as_ptr(),
                b"MISS_SUPP_10G".as_ptr(),
                13,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                b"   ".as_ptr(),
                3,
                1,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        std::env::set_var("COB_DISABLE_WARNINGS", "1");
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                b" EXIT_COB_10G".as_ptr(),
                13,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            0
        );
        std::env::remove_var("COB_DISABLE_WARNINGS");
        with_c_abi_state(CAbiRuntimeState::reset);
        with_global_runtime(|rt| rt.exceptions_mut().clear_last_exception());
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                b" CHAIN_NO_LOC_10G".as_ptr(),
                17,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
    }
}

/// Constructs a minimal line-sequential [`CobFile`] descriptor pointing at `assign_ptr`.
///
/// # Arguments
///
/// * `assign_ptr` - Mutable pointer to the `ASSIGN` [`CobField`] (or null).
const fn make_test_ls_cob_file(assign_ptr: *mut CobField) -> CobFile {
    CobFile {
        select_name: core::ptr::null(),
        file_status: core::ptr::null_mut(),
        assign: assign_ptr,
        record: core::ptr::null_mut(),
        variable_record: core::ptr::null_mut(),
        record_min: 4,
        record_max: 4,
        fd: -1,
        organization: 1,
        access_mode: 1,
        lock_mode: 0,
        open_mode: 0,
        flag_optional: 0,
    }
}

/// Exercises `sync_cob_file_bridge_assigns` size-zero, blank-assign, null-spec, and malformed-wire guard arms.
///
/// # Safety
///
/// Caller must hold [`TEST_LOCK`] so global runtime and module registry state are serialized.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `sync_cob_file_bridge_assigns` across stack-allocated `CobFile + CobX91FileBridge` buffers."
)]
unsafe fn run_cob_file_bridge_assign_guard_edge_arms() {
    let mut txt_ok = *b"ok.dat";
    let mut txt_sp = *b"   ";
    let bad_wire = [0xFF_u8, 0xFF];
    let def_a = CobFieldAttr::default_alphanumeric();
    let mut sz0_fld = CobField {
        size: 0,
        data: txt_ok.as_mut_ptr(),
        attr: &raw const def_a,
    };
    let mut ok_fld = CobField {
        size: txt_ok.len(),
        data: txt_ok.as_mut_ptr(),
        attr: &raw const def_a,
    };
    let mut sp_fld = CobField {
        size: txt_sp.len(),
        data: txt_sp.as_mut_ptr(),
        attr: &raw const def_a,
    };
    let base_cf = make_test_ls_cob_file(&raw mut ok_fld);
    let empty_tr = CobX91FileBridge {
        magic: COB_X91_FILE_BRIDGE_MAGIC,
        is_line_sequential: 1,
        spec_ptr: core::ptr::null(),
        spec_len: 0,
        dyn_ptr: core::ptr::null(),
        dyn_len: 0,
        status_ptr: core::ptr::null_mut(),
    };
    let cases = [
        (make_test_ls_cob_file(&raw mut sz0_fld), empty_tr),
        (
            make_test_ls_cob_file(&raw mut sp_fld),
            CobX91FileBridge {
                spec_ptr: bad_wire.as_ptr(),
                spec_len: 2,
                dyn_ptr: txt_ok.as_ptr(),
                ..empty_tr
            },
        ),
        (
            base_cf,
            CobX91FileBridge {
                spec_len: 2,
                ..empty_tr
            },
        ),
        (
            base_cf,
            CobX91FileBridge {
                spec_ptr: bad_wire.as_ptr(),
                ..empty_tr
            },
        ),
        (
            base_cf,
            CobX91FileBridge {
                spec_ptr: bad_wire.as_ptr(),
                spec_len: 2,
                ..empty_tr
            },
        ),
    ];
    for (cf, tr) in cases {
        let mut buf = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
        write_cob_file_x91_bridge_pair(&mut buf, cf, tr);
        let m = [buf.as_mut_ptr() as u64, buf.len() as u64];
        // SAFETY: `buf` and `m` are valid stack buffers for the duration of `coblang_rt_call_invoke`.
        unsafe {
            assert_eq!(
                coblang_rt_call_invoke(
                    core::ptr::null(),
                    b"EXIT_COB_10G".as_ptr(),
                    12,
                    0,
                    1,
                    m.as_ptr(),
                    core::ptr::null_mut()
                ),
                0
            );
        }
    }
}

/// Helper covering `unpack_call_meta` arms, `handle_unresolved_call_invoke`, `decode_and_warn_call_target`, and `CobFile` bridge edges.
///
/// # Safety
///
/// Caller must hold [`TEST_LOCK`] so global runtime and module registry mutations are serialized.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `unpack_call_meta`, `coblang_rt_call_invoke`, and `CobFile` bridge sync edge arms."
)]
unsafe fn run_meta_invoke_and_bridge_edge_arms() {
    let val_b = *b"1234";
    let meta_edges = build_unpack_call_meta_edge_words(val_b.as_ptr() as u64);
    // SAFETY: Caller guarantees valid stack buffers.
    unsafe {
        cob_call_params.store(-1, Ordering::SeqCst);
        let sv0 =
            coblang_rt_push_call_frame(core::ptr::null(), c"T0".as_ptr(), 10, meta_edges.as_ptr());
        let sv1 = coblang_rt_push_call_frame(
            c"T0\ta.cob:77".as_ptr(),
            c"T1".as_ptr(),
            0,
            core::ptr::null(),
        );
        let _ignored = coblang_rt_pop_call_frame(sv1, 0);
        let _ignored = coblang_rt_pop_call_frame(sv0, 0);

        register_in_binary_module(
            "FRESH_INIT_10G",
            ResolvedEntrySymbol::from_cobol_in_binary(target_ret77, None, None)
                .with_program_flags(coblang_dynload::EntryProgramFlags::NONREC_INITIAL),
        );
        with_c_abi_state(CAbiRuntimeState::reset);
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                b"FRESH_INIT_10G".as_ptr(),
                14,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            0
        );

        run_unresolved_and_chaining_invoke_edge_arms();
        run_cob_file_bridge_assign_guard_edge_arms();
    }
}

/// Builds the 10-element [`ScalarParamAttr`] table used by [`run_param_accessor_edge_arms`].
fn build_param_accessor_edge_attrs() -> Vec<ScalarParamAttr> {
    vec![
        ScalarParamAttr {
            field_type: COB_TYPE_NUMERIC_BINARY,
            digits: 9,
            scale: 0,
            flags: 0,
        },
        ScalarParamAttr {
            field_type: COB_TYPE_NUMERIC_BINARY,
            digits: 9,
            scale: 0,
            flags: 0,
        },
        ScalarParamAttr {
            field_type: COB_TYPE_NUMERIC_PACKED,
            digits: 3,
            scale: 0,
            flags: COB_FLAG_HAVE_SIGN,
        },
        ScalarParamAttr {
            field_type: COB_TYPE_NUMERIC_FLOAT,
            digits: 0,
            scale: 0,
            flags: COB_FLAG_HAVE_SIGN,
        },
        ScalarParamAttr {
            field_type: COB_TYPE_NUMERIC_EDITED,
            digits: 4,
            scale: 0,
            flags: COB_FLAG_HAVE_SIGN | 0x04,
        },
        ScalarParamAttr {
            field_type: COB_TYPE_NUMERIC_EDITED,
            digits: 5,
            scale: 2,
            flags: COB_FLAG_HAVE_SIGN,
        },
        ScalarParamAttr {
            field_type: COB_TYPE_NUMERIC_EDITED,
            digits: 4,
            scale: 0,
            flags: 0,
        },
        ScalarParamAttr {
            field_type: COB_TYPE_ALPHANUMERIC,
            digits: 0,
            scale: 0,
            flags: 0,
        },
        ScalarParamAttr {
            field_type: COB_TYPE_ALPHANUMERIC,
            digits: 0,
            scale: 0,
            flags: 0x10,
        },
        ScalarParamAttr {
            field_type: COB_TYPE_GROUP,
            digits: 0,
            scale: 0,
            flags: 0,
        },
    ]
}

/// Exercises `cob_get/put_s64_param`, `cob_get/put_picx_param`, and `cob_get/put_grp_param` edge arms.
///
/// # Safety
///
/// Caller must hold [`TEST_LOCK`] so `module_stack` mutations are serialized.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `libcob.h` parameter accessors against stack-backed `ActiveModuleFrame` slots."
)]
unsafe fn run_param_accessor_edge_arms() {
    let mut bad_bcd = [0xFF_u8, 0xFF];
    let mut tiny_f = [0_u8; 1];
    let mut ed_nosep = *b" 0123";
    let mut ed_plus = *b"012.34+";
    let mut ed_uns = *b"0123";
    let mut sp_only = *b"    ";
    let mut just4 = *b"    ";
    let p_valid = sp_only.as_mut_ptr() as usize;
    with_c_abi_state(|st| {
        st.module_stack
            .push(coblang_rt::cob_lifecycle_abi::ActiveModuleFrame {
                module_name: String::from("P_EDGES"),
                param_ptrs: vec![
                    p_valid,
                    0,
                    bad_bcd.as_mut_ptr() as usize,
                    tiny_f.as_mut_ptr() as usize,
                    ed_nosep.as_mut_ptr() as usize,
                    ed_plus.as_mut_ptr() as usize,
                    ed_uns.as_mut_ptr() as usize,
                    sp_only.as_mut_ptr() as usize,
                    just4.as_mut_ptr() as usize,
                    p_valid,
                ],
                param_sizes: vec![0, 4, 2, 1, 5, 7, 4, 4, 4, 4],
                param_attrs: build_param_accessor_edge_attrs(),
                param_constants: vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
                ..Default::default()
            });
    });
    // SAFETY: Stack parameter buffers remain live until `st.module_stack.pop()` below.
    unsafe {
        assert_eq!(cob_get_param_type(1), i32::from(COB_TYPE_NUMERIC_BINARY));
        assert!(!cob_get_param_field(1, core::ptr::null()).is_null());
        assert_eq!(cob_get_s64_param(1), 0);
        assert_eq!(cob_get_s64_param(3), 0);
        assert_eq!(cob_put_s64_param(1, 5), -1);
        assert_eq!(cob_put_s64_param(2, 5), -1);
        assert_eq!(cob_put_s64_param(4, 5), 0);
        assert_eq!(cob_put_s64_param(5, 12), 0);
        assert_eq!(cob_put_s64_param(6, 12), 0);
        assert_eq!(cob_put_s64_param(7, 12), 0);

        let p_alloc = cob_get_picx_param(1, core::ptr::null_mut(), 0);
        if !p_alloc.is_null() {
            cob_free(p_alloc.cast());
        }
        let mut cbuf = [0_u8; 8];
        let _ignored = cob_get_picx_param(1, cbuf.as_mut_ptr().cast(), 8);
        let _ignored = cob_get_picx_param(2, cbuf.as_mut_ptr().cast(), 8);
        let _ignored = cob_get_picx_param(8, cbuf.as_mut_ptr().cast(), 0);
        let _ignored = cob_get_picx_param(8, cbuf.as_mut_ptr().cast(), 8);

        cob_put_picx_param(10, c"X".as_ptr());
        cob_put_picx_param(2, c"X".as_ptr());
        cob_put_picx_param(1, c"X".as_ptr());
        cob_put_picx_param(9, c"ABCD".as_ptr());

        let g_alloc = cob_get_grp_param(1, core::ptr::null_mut(), 0);
        if !g_alloc.is_null() {
            cob_free(g_alloc);
        }
        let _ignored = cob_get_grp_param(1, cbuf.as_mut_ptr().cast(), 8);
        cob_put_grp_param(10, cbuf.as_ptr().cast(), 2);
        cob_put_grp_param(2, cbuf.as_ptr().cast(), 2);
        cob_put_grp_param(1, cbuf.as_ptr().cast(), 2);
    }
    with_c_abi_state(|st| {
        let _ignored = st.module_stack.pop();
    });
}

/// Exercises remaining `cob_get/put_*_param`, `cob_get/put_field_*`, symbol-wire resolution, and `CBL_GET_PROGRAM_INFO` arms.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `libcob.h` parameter/field accessors, symbol-wire queries, and `CBL_GET_PROGRAM_INFO`."
)]
fn run_strict_100_branch_closure_part3() {
    // SAFETY: Valid stack buffers and controlled `ActiveModuleFrame` entries.
    unsafe {
        // `cob_get_name_line` stack iteration & `last_loc` fallback arms + no-loc runtime warning.
        with_c_abi_state(|st| {
            st.reset();
            st.module_stack
                .push(coblang_rt::cob_lifecycle_abi::ActiveModuleFrame {
                    module_name: String::from("OUTER_N"),
                    line: 14,
                    ..Default::default()
                });
            st.module_stack
                .push(coblang_rt::cob_lifecycle_abi::ActiveModuleFrame {
                    module_name: String::from("MID_N"),
                    line: 0,
                    ..Default::default()
                });
            st.module_stack
                .push(coblang_rt::cob_lifecycle_abi::ActiveModuleFrame {
                    module_name: String::new(),
                    line: 0,
                    ..Default::default()
                });
            st.module_stack
                .push(coblang_rt::cob_lifecycle_abi::ActiveModuleFrame {
                    module_name: String::from("C_TOP"),
                    line: 0,
                    ..Default::default()
                });
        });
        let mut p_out = [0 as c_char; 32];
        let mut l_out = 0_i32;
        assert_eq!(cob_get_name_line(p_out.as_mut_ptr(), &raw mut l_out), 14);
        with_c_abi_state(|st| {
            st.module_stack.clear();
            st.module_stack
                .push(coblang_rt::cob_lifecycle_abi::ActiveModuleFrame {
                    module_name: String::from("KNOWN_P"),
                    line: 0,
                    ..Default::default()
                });
        });
        with_global_runtime(|rt| {
            rt.exceptions_mut().raise(ExceptionRecord {
                code: ExceptionCode::EcProgramNotFound,
                statement: String::new(),
                location: String::from("ONLY_ONE_SEG"),
                file_name: String::new(),
            });
        });
        assert_eq!(cob_get_name_line(p_out.as_mut_ptr(), &raw mut l_out), 0);
        with_c_abi_state(|st| st.module_stack.clear());
        with_global_runtime(|rt| rt.exceptions_mut().clear_last_exception());
        assert_eq!(cob_get_name_line(p_out.as_mut_ptr(), &raw mut l_out), 0);
        assert_eq!(cob_put_s64_param(99, 0), -1);

        run_param_accessor_edge_arms();
        run_field_symbol_and_gpi_edge_arms();
    }
}

/// Exercises `cob_get_field_str` and `cob_put_field_str` null, zero-size, group, edited, and scale-38 edge arms.
///
/// # Safety
///
/// Caller must hold [`TEST_LOCK`].
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `cob_get_field_str` and `cob_put_field_str` with valid stack `CobField` descriptors."
)]
unsafe fn run_cob_field_str_accessor_edge_arms() {
    let mut raw4 = *b"ABCD";
    let mut empty_b = *b"    ";
    let mut scale38_b = *b"0000";
    let grp_a = CobFieldAttr {
        field_type: COB_TYPE_GROUP,
        digits: 0,
        scale: 0,
        flags: 0,
        pic_ptr: core::ptr::null(),
    };
    let ed_a = CobFieldAttr {
        field_type: COB_TYPE_NUMERIC_EDITED,
        digits: 4,
        scale: 0,
        flags: 0,
        pic_ptr: core::ptr::null(),
    };
    let sc38_a = CobFieldAttr {
        field_type: COB_TYPE_NUMERIC_DISPLAY,
        digits: 4,
        scale: 38,
        flags: 0,
        pic_ptr: core::ptr::null(),
    };

    let f_null_data = CobField {
        size: 4,
        data: core::ptr::null_mut(),
        attr: core::ptr::null(),
    };
    let f_null_attr = CobField {
        size: 4,
        data: raw4.as_mut_ptr(),
        attr: core::ptr::null(),
    };
    let f_grp = CobField {
        size: 4,
        data: raw4.as_mut_ptr(),
        attr: &raw const grp_a,
    };
    let f_ed = CobField {
        size: 4,
        data: raw4.as_mut_ptr(),
        attr: &raw const ed_a,
    };
    let f_sz0 = CobField {
        size: 0,
        data: empty_b.as_mut_ptr(),
        attr: &raw const grp_a,
    };
    let f_sc38 = CobField {
        size: 4,
        data: scale38_b.as_mut_ptr(),
        attr: &raw const sc38_a,
    };

    let mut sbuf = [0 as c_char; 8];
    // SAFETY: Valid stack `CobField` descriptors and buffers.
    unsafe {
        assert!(cob_get_field_str(&raw const f_null_attr, core::ptr::null_mut(), 4).is_null());
        assert!(cob_get_field_str(&raw const f_null_attr, sbuf.as_mut_ptr(), 0).is_null());
        assert!(!cob_get_field_str(&raw const f_null_data, sbuf.as_mut_ptr(), 8).is_null());
        assert!(!cob_get_field_str(&raw const f_null_attr, sbuf.as_mut_ptr(), 8).is_null());
        assert!(!cob_get_field_str(&raw const f_grp, sbuf.as_mut_ptr(), 8).is_null());
        assert!(!cob_get_field_str(&raw const f_ed, sbuf.as_mut_ptr(), 8).is_null());
        assert!(!cob_get_field_str(&raw const f_sz0, sbuf.as_mut_ptr(), 8).is_null());
        assert_eq!(
            cob_put_field_str(&raw const f_null_attr, core::ptr::null()),
            -1
        );
        assert_eq!(cob_put_field_str(&raw const f_sz0, c"X".as_ptr()), -1);
        assert_eq!(
            cob_put_field_str(
                &raw const f_sc38,
                c"99999999999999999999999999999999999999999999999999".as_ptr()
            ),
            0
        );
    }
}

/// Builds the synthetic `SYMEDGE` [`coblang_rt::cob_lifecycle_abi::LiveSymbolEntry`] list backed by caller stack addresses.
///
/// # Arguments
///
/// * `int_addr` - Stack address of a 4-byte numeric-display buffer.
/// * `arr_addr` - Stack address of an 8-byte 2x2 alphanumeric array buffer.
/// * `bcd_addr` - Stack address of a 2-byte malformed BCD buffer.
fn build_symedge_live_entries(
    int_addr: usize,
    arr_addr: usize,
    bcd_addr: usize,
) -> Vec<coblang_rt::cob_lifecycle_abi::LiveSymbolEntry> {
    vec![
        coblang_rt::cob_lifecycle_abi::LiveSymbolEntry {
            name: String::from("ZEROBASE"),
            ancestors: Vec::new(),
            root_kind: 0,
            base_addr: 0,
            byte_offset: 0,
            elem_len: 4,
            anylen_addr: 0,
            occurs: Vec::new(),
            attr_meta: (COB_TYPE_ALPHANUMERIC, 0, 0, 0),
        },
        coblang_rt::cob_lifecycle_abi::LiveSymbolEntry {
            name: String::from("ZEROSUB"),
            ancestors: Vec::new(),
            root_kind: 0,
            base_addr: int_addr,
            byte_offset: 0,
            elem_len: 0,
            anylen_addr: 0,
            occurs: Vec::new(),
            attr_meta: (COB_TYPE_NUMERIC_DISPLAY, 4, 0, 0),
        },
        coblang_rt::cob_lifecycle_abi::LiveSymbolEntry {
            name: String::from("ARR2D"),
            ancestors: Vec::new(),
            root_kind: 0,
            base_addr: arr_addr,
            byte_offset: 0,
            elem_len: 2,
            anylen_addr: 0,
            occurs: vec![(2, 4), (2, 2)],
            attr_meta: (COB_TYPE_ALPHANUMERIC, 0, 0, 0),
        },
        coblang_rt::cob_lifecycle_abi::LiveSymbolEntry {
            name: String::from("BADBCD"),
            ancestors: Vec::new(),
            root_kind: 0,
            base_addr: bcd_addr,
            byte_offset: 0,
            elem_len: 2,
            anylen_addr: 0,
            occurs: Vec::new(),
            attr_meta: (COB_TYPE_NUMERIC_PACKED, 3, 0, COB_FLAG_HAVE_SIGN),
        },
        coblang_rt::cob_lifecycle_abi::LiveSymbolEntry {
            name: String::from("INT42"),
            ancestors: Vec::new(),
            root_kind: 0,
            base_addr: int_addr,
            byte_offset: 0,
            elem_len: 4,
            anylen_addr: 0,
            occurs: Vec::new(),
            attr_meta: (COB_TYPE_NUMERIC_DISPLAY, 4, 0, 0),
        },
    ]
}

/// Exercises `SYMEDGE` live symbol-table subscript, refmod, malformed-BCD, and malformed `-8` occurs wire arms.
///
/// # Safety
///
/// Caller must hold [`TEST_LOCK`] so `registered_symbols` and `module_stack` mutations are serialized.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `cob_get_field_value` and `cob_put_field_value` against stack-backed `SYMEDGE` entries."
)]
unsafe fn run_live_symbol_table_query_edge_arms() {
    let mut arr2d = *b"AABBCCDD";
    let mut bad_bcd = [0xFF_u8, 0xFF];
    let mut int_disp = *b"0042";
    with_c_abi_state(|st| {
        st.registered_symbols.insert(
            String::from("SYMEDGE"),
            build_symedge_live_entries(
                int_disp.as_mut_ptr() as usize,
                arr2d.as_mut_ptr() as usize,
                bad_bcd.as_mut_ptr() as usize,
            ),
        );
        st.module_stack.clear();
        for m in ["SYMEDGE", "NOT_IN_SYMS", "", "TOP_CALL"] {
            st.module_stack
                .push(coblang_rt::cob_lifecycle_abi::ActiveModuleFrame {
                    module_name: String::from(m),
                    ..Default::default()
                });
        }
    });
    let mut vbuf = [0 as c_char; 32];
    // SAFETY: `arr2d`, `bad_bcd`, and `int_disp` remain live on this stack frame until `SYMEDGE` is removed below.
    unsafe {
        assert_eq!(
            cob_get_field_value(core::ptr::null(), c"INT42".as_ptr(), 32, vbuf.as_mut_ptr()),
            0
        );
        assert_eq!(
            cob_get_field_value(
                c"SYMEDGE".as_ptr(),
                c"BADBCD".as_ptr(),
                32,
                vbuf.as_mut_ptr()
            ),
            0
        );
        assert_eq!(
            cob_get_field_value(
                c"SYMEDGE".as_ptr(),
                c"ARR2D(1, 2)".as_ptr(),
                32,
                vbuf.as_mut_ptr()
            ),
            0
        );
        for bad_q in [
            c"ZEROBASE".as_ptr(),
            c"ARR2D(ZEROSUB, 1)".as_ptr(),
            c"ARR2D(UNKNOWN_SUB, 1)".as_ptr(),
            c"ARR2D(ZEROBASE, 1)".as_ptr(),
            c"ARR2D(BADBCD, 1)".as_ptr(),
            c"   (1)".as_ptr(),
            c"INT42 OF".as_ptr(),
            c"INT42(0:2)".as_ptr(),
            c"INT42(1:0)".as_ptr(),
            c"ARR2D(1)".as_ptr(),
            c"ARR2D(1)(1)".as_ptr(),
            c"INT42(1:2)(1)".as_ptr(),
        ] {
            assert_eq!(
                cob_get_field_value(c"SYMEDGE".as_ptr(), bad_q, 32, vbuf.as_mut_ptr()),
                1
            );
        }
        let bad_wire_occ = concat!(
            "WIREBAD\n",
            "B1\t\t0\t0\t0\t4\t-1\tbadocc,x:2,2:x\t33\t0\t0\t0\n",
        );
        let w_addrs = [int_disp.as_mut_ptr() as u64];
        let mut p8_bad_occ = [
            bad_wire_occ.as_ptr() as u64,
            bad_wire_occ.len() as u64,
            w_addrs.as_ptr() as u64,
            1,
        ];
        let _ignored = coblang_rt_get_call_param((-8_i64).cast_unsigned(), p8_bad_occ.as_mut_ptr());
        cob_get_field_value(c"SYMEDGE".as_ptr(), c"INT42".as_ptr(), 0, vbuf.as_mut_ptr());
        assert_eq!(
            cob_put_field_value(c"SYMEDGE".as_ptr(), c"INT42".as_ptr(), 0, core::ptr::null()),
            1
        );
    }
    with_c_abi_state(|st| {
        st.registered_symbols.remove("SYMEDGE");
        st.registered_symbols.remove("WIREBAD");
        st.module_stack.clear();
    });
}

/// Helper covering `CobField` string accessors, live symbol-table edge cases, and `CBL_GET_PROGRAM_INFO` arms.
///
/// # Safety
///
/// Caller must hold [`TEST_LOCK`] so global runtime state mutations are serialized.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `CobField` string accessors, live symbol-table edge cases, and `CBL_GET_PROGRAM_INFO`."
)]
unsafe fn run_field_symbol_and_gpi_edge_arms() {
    // SAFETY: Caller holds `TEST_LOCK`.
    unsafe {
        run_cob_field_str_accessor_edge_arms();
        run_live_symbol_table_query_edge_arms();

        with_c_abi_state(|st| {
            st.module_stack.clear();
            for m in ["REAL_CALLER", "", "CBL_GET_PROGRAM_INFO"] {
                st.module_stack
                    .push(coblang_rt::cob_lifecycle_abi::ActiveModuleFrame {
                        module_name: String::from(m),
                        ..Default::default()
                    });
            }
        });
        let _ignored =
            coblang_rt::m12_abi::coblang_rt_m12_enter_module(b"".as_ptr(), 0, b"s.cob".as_ptr(), 5);
        let mut pblk = [0_u8; 28];
        core::ptr::write_unaligned(pblk.as_mut_ptr().add(4).cast::<u32>(), 2);
        let mut nlen = 8_u32;
        let mut nbuf = [0_u8; 8];
        assert_eq!(
            CBL_GET_PROGRAM_INFO(0, pblk.as_mut_ptr(), core::ptr::null_mut(), &raw mut nlen),
            0
        );
        nlen = 0;
        assert_eq!(
            CBL_GET_PROGRAM_INFO(0, pblk.as_mut_ptr(), nbuf.as_mut_ptr(), &raw mut nlen),
            0
        );
        core::ptr::write_unaligned(pblk.as_mut_ptr().add(8).cast::<u64>(), 999_999);
        assert_eq!(
            CBL_GET_PROGRAM_INFO(2, pblk.as_mut_ptr(), nbuf.as_mut_ptr(), &raw mut nlen),
            500
        );
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_leave_module();
        with_c_abi_state(|st| st.module_stack.clear());
    }
}

/// Sets a runtime environment variable via `DISPLAY UPON ENVIRONMENT-NAME`/`ENVIRONMENT-VALUE`.
///
/// # Arguments
///
/// * `key` - Environment variable name.
/// * `val` - Environment variable value.
#[expect(unsafe_code, reason = "Stages UTF-8 slices into display env ABI.")]
fn set_rt_env_10g(key: &str, val: &str) {
    // SAFETY: `key` and `val` are valid UTF-8 byte slices.
    unsafe {
        let _ignored = coblang_rt::coblang_rt_disp_push_raw(key.as_ptr(), key.len());
        let _ignored = coblang_rt::m10_abi::coblang_rt_disp_flush_env(0);
        let _ignored = coblang_rt::coblang_rt_disp_push_raw(val.as_ptr(), val.len());
        let _ignored = coblang_rt::m10_abi::coblang_rt_disp_flush_env(1);
    }
}

/// Exercises C-entry `verify_or_implicitly_init_for_c_entry` branches, `COB_PHYSICAL_CANCEL`,
/// directory-loaded `CALL`/`CANCEL` (`cancel_module_with_policy`), and `cob_tidy` profiler flush.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Tests C-ABI push/pop call frames, dynamic CALL/CANCEL, and profiler tidy flush."
)]
fn verify_c_entry_init_cancel_policy_and_prof_tidy() {
    assert_eq!(run_lifecycle_worker("c_entry_uninit_exit", &[], None), 1);

    let _serial = serial_lock();
    let dir = std::env::temp_dir().join(format!("coblang_10g_cpol_{}", std::process::id()));
    let sub_dir = dir.join("sub");
    let _ignored = fs::create_dir_all(&sub_dir);

    // 1. C-entry init states: already initialized, implicit-init, and non-exiting uninitialized (empty vs non-empty stack).
    // SAFETY: Null C-entry sentinel pointers and valid stack frame cleanup.
    unsafe {
        coblang_rt::set_run_unit_initialized(true);
        assert!(coblang_rt::is_run_unit_initialized());
        let sv0 =
            coblang_rt_push_call_frame(core::ptr::null(), core::ptr::null(), 0, core::ptr::null());
        let _ignored = coblang_rt_pop_call_frame(sv0, 0);

        coblang_rt::set_run_unit_initialized(false);
        coblang_rt::coblang_rt_set_implicit_init(1);
        assert!(coblang_rt::is_implicit_init_enabled());
        let sv1 =
            coblang_rt_push_call_frame(core::ptr::null(), core::ptr::null(), 0, core::ptr::null());
        assert!(coblang_rt::is_run_unit_initialized());
        let _ignored = coblang_rt_pop_call_frame(sv1, 0);
        coblang_rt::coblang_rt_set_implicit_init(0);
        assert!(!coblang_rt::is_implicit_init_enabled());

        coblang_rt::set_run_unit_initialized(false);
        with_c_abi_state(|st| {
            st.reset();
            st.stop_run_exit_enabled = false;
        });
        let sv2 =
            coblang_rt_push_call_frame(core::ptr::null(), core::ptr::null(), 0, core::ptr::null());
        with_c_abi_state(|st| st.stop_run_exit_enabled = true);
        let sv3 =
            coblang_rt_push_call_frame(core::ptr::null(), core::ptr::null(), 0, core::ptr::null());
        let _ignored = coblang_rt_pop_call_frame(sv3, 0);
        let _ignored = coblang_rt_pop_call_frame(sv2, 0);
        with_c_abi_state(|st| st.stop_run_exit_enabled = false);
    }

    verify_cancel_policy_and_dir_call(&dir, &sub_dir);
    verify_prof_flush_on_run_unit_exit(&dir);
    let _ignored = fs::remove_dir_all(&dir);
}

/// Exercises `DynamicModuleRegistry::cancel_module_with_policy`, `COB_PHYSICAL_CANCEL`, and directory `CALL` cache clearing.
///
/// # Arguments
///
/// * `dir` - Temporary scratch root directory.
/// * `sub_dir` - Nested module subdirectory (`dir/sub`).
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Tests C-ABI `coblang_rt_call_invoke` and `cob_cancel` with directory DSOs."
)]
fn verify_cancel_policy_and_dir_call(dir: &std::path::Path, sub_dir: &std::path::Path) {
    use coblang_dynload::{CancelOutcome, DynamicModuleRegistry};

    let c1 = dir.join("subpol.c");
    let so1 = sub_dir.join(if cfg!(windows) {
        "subpol.dll"
    } else {
        "subpol.so"
    });
    let _ignored = fs::write(
        &c1,
        "#ifdef _WIN32\n#define T_EXP __declspec(dllexport)\n#else\n#define T_EXP\n#endif\n\
         T_EXP int __coblang_prog_SUBPOL(void) { return 42; }\n\
         T_EXP void __coblang_cancel_SUBPOL(void) {}\n",
    );
    let _ignored = compile_test_c_shared(&c1, &so1);

    let c2 = dir.join("conly.c");
    let so2 = sub_dir.join(if cfg!(windows) {
        "conly.dll"
    } else {
        "conly.so"
    });
    let _ignored = fs::write(
        &c2,
        "#ifdef _WIN32\n__declspec(dllexport)\n#endif\nint conly(void) { return 7; }\n",
    );
    let _ignored = compile_test_c_shared(&c2, &so2);

    let mut reg = DynamicModuleRegistry::new();
    assert_eq!(
        reg.cancel_module_with_policy("  ", false),
        CancelOutcome::NotActive
    );
    reg.register_entry_owner("ALT_POL", "OWNER_POL");
    assert_eq!(
        reg.cancel_module_with_policy("ALT_POL", false),
        CancelOutcome::NotActive
    );
    reg.register_in_binary("INBIN_POL", ResolvedEntrySymbol::from_fn(target_ret77));
    assert_eq!(
        reg.cancel_module_with_policy("INBIN_POL", false),
        CancelOutcome::ResetInBinary
    );

    let sub_pol_rel = sub_dir.join("subpol").to_string_lossy().into_owned();
    let conly_rel = sub_dir.join("conly").to_string_lossy().into_owned();
    let _ignored = reg.resolve_module(&sub_pol_rel, None);
    let _ignored = reg.resolve_module(&conly_rel, None);
    assert_eq!(
        reg.cancel_module_with_policy("NO_SUCH_POL", false),
        CancelOutcome::NotActive
    );
    assert_eq!(
        reg.cancel_module_with_policy("SUBPOL", false),
        CancelOutcome::ResetInBinary
    );
    assert_eq!(
        reg.cancel_module_with_policy(&conly_rel, false),
        CancelOutcome::ResetInBinary
    );
    assert_eq!(
        reg.cancel_module_with_policy("SUBPOL", true),
        CancelOutcome::UnloadedDynamic
    );
    assert_eq!(
        reg.cancel_module_with_policy(&conly_rel, true),
        CancelOutcome::UnloadedDynamic
    );

    // Exercise `unresolved_cache.clear()` on path-qualified `CALL` and `COB_PHYSICAL_CANCEL` (`N` vs `Y`).
    let mut rc_out = 0_i32;
    let sub_pol_len_i64 = i64::try_from(sub_pol_rel.len()).unwrap_or(0);
    // SAFETY: Valid caller C string, target byte slices, and `rc_out` stack pointer.
    unsafe {
        let _ignored = coblang_rt_call_invoke(
            c"M\tp.cob:1".as_ptr(),
            b"SUBPOL".as_ptr(),
            6,
            1,
            0,
            core::ptr::null(),
            &raw mut rc_out,
        );
        let _ignored = coblang_rt_call_invoke(
            c"M\tp.cob:2".as_ptr(),
            sub_pol_rel.as_ptr(),
            sub_pol_len_i64,
            1,
            0,
            core::ptr::null(),
            &raw mut rc_out,
        );
        set_rt_env_10g("COB_PHYSICAL_CANCEL", "N");
        cob_cancel(c"SUBPOL".as_ptr());
        set_rt_env_10g("COB_PHYSICAL_CANCEL", "Y");
        cob_cancel(c"SUBPOL".as_ptr());
        set_rt_env_10g("COB_PHYSICAL_CANCEL", "");
        coblang_rt::cob_tidy();
    }
}

/// Exercises `m13_abi::flush_prof_on_run_unit_exit` and `0x104` deferred flushing while `is_run_unit_initialized()`.
///
/// # Arguments
///
/// * `dir` - Temporary scratch directory for CSV output files.
#[expect(
    unsafe_code,
    reason = "Calls `cob_init` and `coblang_rt_m13_debug_prepare` with valid stack slices."
)]
fn verify_prof_flush_on_run_unit_exit(dir: &std::path::Path) {
    use coblang_rt_core::exceptions::{ProfileFrameSpec, ProfileNodeKind, RuntimeProfiler};

    let csv1 = dir.join("tidy1.csv").to_string_lossy().into_owned();
    let csv2 = dir.join("tidy2.csv").to_string_lossy().into_owned();
    let csv3 = dir.join("tidy3.csv").to_string_lossy().into_owned();

    // SAFETY: Null `argv` and stack byte slices satisfy `cob_init` and `coblang_rt_m13_debug_prepare`.
    unsafe {
        // Case A: empty `prof_default_stem` and `prof_default_src`.
        coblang_rt::cob_init(0, core::ptr::null());
        set_rt_env_10g("COB_PROF_ENABLE", "1");
        set_rt_env_10g("COB_PROF_FILE", &csv1);
        with_global_runtime(|rt| {
            let p = rt.exceptions_mut().profiler_mut();
            *p = RuntimeProfiler::new();
            let fid = p.register_full_frame(ProfileFrameSpec {
                module_id: "M",
                section_name: "",
                paragraph_name: "",
                entry_name: "",
                source_file: "m.cob",
                line: 1,
                kind: ProfileNodeKind::Module,
            });
            let _ignored = p.enter_frame_tick(fid, "m.cob", 1);
        });
        coblang_rt::cob_tidy();

        // Case B: non-empty `prof_default_stem` + empty `prof_default_src` (`"MSTEM\t"`), plus `0x104` while initialized.
        coblang_rt::cob_init(0, core::ptr::null());
        set_rt_env_10g("COB_PROF_ENABLE", "1");
        set_rt_env_10g("COB_PROF_FILE", &csv2);
        let _ignored = coblang_rt::coblang_rt_m13_debug_prepare(
            core::ptr::null_mut(),
            0,
            1,
            b"MSTEM\t".as_ptr(),
            6,
            0x103,
            1,
            0,
            0,
            b"\t\t".as_ptr(),
            2,
        );
        let _ignored = coblang_rt::coblang_rt_m13_debug_prepare(
            core::ptr::null_mut(),
            0,
            2,
            b"MSTEM\t".as_ptr(),
            6,
            0x104,
            1,
            0,
            1,
            b"\t\t".as_ptr(),
            2,
        );
        coblang_rt::cob_tidy();

        // Case C: non-empty `prof_default_stem` and non-empty `prof_default_src`.
        coblang_rt::cob_init(0, core::ptr::null());
        set_rt_env_10g("COB_PROF_ENABLE", "1");
        set_rt_env_10g("COB_PROF_FILE", &csv3);
        let _ignored = coblang_rt::coblang_rt_m13_debug_prepare(
            core::ptr::null_mut(),
            0,
            1,
            b"MSTEM\tmsrc.cob".as_ptr(),
            14,
            0x103,
            1,
            0,
            0,
            b"\t\t".as_ptr(),
            2,
        );
        let _ignored = coblang_rt::coblang_rt_prepare_stop_run(0);
        coblang_rt::cob_tidy();
    }
}

#[cfg(windows)]
/// Tracks whether [`win32_custom_sigsegv_wrapper`] intercepted a real UCRT `raise(SIGSEGV)` inside a worker fiber.
static WIN32_CUSTOM_SIG_HIT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(windows)]
/// Custom C-host `SIGSEGV` wrapper mimicking `GnuCOBOL` `0227` (`COB_SIGNAL_REGIME` `1`/`2`) before delegating to [`cob_sig_handler`].
///
/// # Arguments
///
/// * `signum` - Delivered UCRT signal number (`11` for `SIGSEGV`).
extern "C" fn win32_custom_sigsegv_wrapper(signum: c_int) {
    WIN32_CUSTOM_SIG_HIT.store(true, Ordering::SeqCst);
    cob_sig_handler(signum);
}

#[cfg(windows)]
/// In-binary test callee invoking `cob_stop_run(7)` inside `cob_call_with_exception_check_win32`.
extern "C" fn win32_fiber_stop_run_callee() -> i32 {
    cob_stop_run(7);
    0
}

#[cfg(windows)]
/// In-binary test callee invoking `cob_sig_handler(11)` (`SIGSEGV`) inside `cob_call_with_exception_check_win32`.
extern "C" fn win32_fiber_sigsegv_callee() -> i32 {
    cob_sig_handler(11);
    0
}

#[cfg(windows)]
/// In-binary test callee invoking UCRT `raise(11)` (`SIGSEGV`) inside `cob_call_with_exception_check_win32`
/// to verify fiber-local `__acrt_ptd` (`FlsAlloc`) signal propagation onto the worker fiber.
#[expect(
    unsafe_code,
    reason = "Calls UCRT `raise(11)` inside a Win32 worker fiber to test FLS `SIGSEGV` propagation."
)]
extern "C" fn win32_fiber_raise_sigsegv_callee() -> i32 {
    unsafe extern "C" {
        /// Delivers signal `sig` to the calling thread/fiber in UCRT.
        ///
        /// # Arguments
        ///
        /// * `sig` - Signal number (`11` for `SIGSEGV`).
        fn raise(sig: c_int) -> c_int;
    }
    // SAFETY: `raise(11)` dispatches through the worker fiber's UCRT `__acrt_ptd` `SIGSEGV` handler.
    let _ignored = unsafe { raise(11) };
    0
}

#[cfg(windows)]
/// In-binary test callee invoking a nested `cob_call_with_exception_check_win32` from inside an active worker fiber.
#[expect(
    unsafe_code,
    reason = "Exercises nested `cob_call_with_exception_check_win32` re-entrancy while already running on a worker fiber."
)]
extern "C" fn win32_fiber_nested_callee() -> i32 {
    // SAFETY: NUL-terminated literal and null 0-arg vector satisfy `cob_call_with_exception_check_win32`.
    unsafe {
        coblang_rt::cob_call_with_exception_check_win32(
            c"WIN_FIBER_OK_10G".as_ptr(),
            0,
            core::ptr::null(),
        )
    }
}

#[cfg(windows)]
/// Exercises `cob_call_with_exception_check_win32` across normal return, missing module, `STOP RUN`,
/// direct `cob_sig_handler`, UCRT `raise(SIGSEGV)` FLS propagation (`0226` & `0227`), and nested fiber calls.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[expect(
    unsafe_code,
    reason = "Exercises `cob_call_with_exception_check_win32` and UCRT `signal` FFI on Windows."
)]
fn verify_win32_fiber_exception_check_coverage() {
    let _serial = serial_lock();
    with_c_abi_state(CAbiRuntimeState::reset);
    register_in_binary_module(
        "WIN_FIBER_OK_10G",
        ResolvedEntrySymbol::from_fn(target_ret77),
    );
    register_in_binary_module(
        "WIN_FIBER_STOP_10G",
        ResolvedEntrySymbol::from_fn(win32_fiber_stop_run_callee),
    );
    register_in_binary_module(
        "WIN_FIBER_SIG_10G",
        ResolvedEntrySymbol::from_fn(win32_fiber_sigsegv_callee),
    );
    register_in_binary_module(
        "WIN_FIBER_RAISE_SIG_10G",
        ResolvedEntrySymbol::from_fn(win32_fiber_raise_sigsegv_callee),
    );
    register_in_binary_module(
        "WIN_FIBER_NESTED_10G",
        ResolvedEntrySymbol::from_fn(win32_fiber_nested_callee),
    );
    // SAFETY: NUL-terminated C literals, valid `extern "C"` signal handlers, and null 0-arg vectors.
    unsafe {
        assert_eq!(
            coblang_rt::cob_call_with_exception_check_win32(
                c"WIN_FIBER_OK_10G".as_ptr(),
                0,
                core::ptr::null(),
            ),
            0
        );
        assert_eq!(
            coblang_rt::cob_call_with_exception_check_win32(
                c"WIN_FIBER_NESTED_10G".as_ptr(),
                0,
                core::ptr::null(),
            ),
            0
        );
        assert_eq!(
            coblang_rt::cob_call_with_exception_check_win32(
                c"WIN_FIBER_MISSING_10G".as_ptr(),
                0,
                core::ptr::null(),
            ),
            -1
        );
        assert_eq!(
            coblang_rt::cob_call_with_exception_check_win32(
                c"WIN_FIBER_STOP_10G".as_ptr(),
                0,
                core::ptr::null(),
            ),
            1
        );
        assert_eq!(
            coblang_rt::cob_call_with_exception_check_win32(
                c"WIN_FIBER_SIG_10G".as_ptr(),
                0,
                core::ptr::null(),
            ),
            -3
        );

        // Verify UCRT FLS `SIGSEGV` propagation for runtime handler (`0226`) and C-host custom handler (`0227`).
        let prev_sig = signal(11, cob_sig_handler as *const () as usize);
        assert_eq!(
            coblang_rt::cob_call_with_exception_check_win32(
                c"WIN_FIBER_RAISE_SIG_10G".as_ptr(),
                0,
                core::ptr::null(),
            ),
            -3
        );
        WIN32_CUSTOM_SIG_HIT.store(false, Ordering::SeqCst);
        let _ignored = signal(11, win32_custom_sigsegv_wrapper as *const () as usize);
        assert_eq!(
            coblang_rt::cob_call_with_exception_check_win32(
                c"WIN_FIBER_RAISE_SIG_10G".as_ptr(),
                0,
                core::ptr::null(),
            ),
            -3
        );
        assert!(WIN32_CUSTOM_SIG_HIT.load(Ordering::SeqCst));
        let _ignored = signal(11, prev_sig);
    }
}

/// Exercises Phase G7 multi-threaded `CAbiThreadState`, expanded `<libcob.h>` C-ABI symbols
///
/// (`cob_get_llint`, `cob_set_llint`, `cob_call_field`, `cob_cancel_field`, `cob_get_switch`,
/// `cob_set_switch`), `thunk_builtin_cob_getenv`, `HostStdoutWriter`/`HostStderrWriter`, and
/// `parse_posix_tz_spec`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises exported `<libcob.h>` C-ABI functions with stack `CobField` descriptors."
)]
fn verify_phase_g7_threads_libcob_surface_and_posix_tz() {
    use coblang_rt::cob_builtins_abi::thunk_builtin_cob_getenv;
    use coblang_rt::cob_gcobol_posix_abi::parse_posix_tz_spec;
    use coblang_rt::cob_lifecycle_abi::{HostStderrWriter, HostStdoutWriter};
    use coblang_rt::{
        cob_call_field, cob_cancel_field, cob_get_llint, cob_get_switch, cob_set_llint,
        cob_set_switch,
    };
    use std::io::Write as _;

    assert_eq!(
        parse_posix_tz_spec(""),
        (String::from("UTC"), String::from("UTC"), 0, 0)
    );
    assert_eq!(
        parse_posix_tz_spec(":+5"),
        (String::from("UTC"), String::from("UTC"), 0, 0)
    );
    assert_eq!(
        parse_posix_tz_spec("EST5EDT"),
        (String::from("EST"), String::from("EDT"), 18_000, 1)
    );
    assert_eq!(
        parse_posix_tz_spec("CET-1:30:15"),
        (String::from("CET"), String::from("CET"), -5_415, 0)
    );
    assert_eq!(
        parse_posix_tz_spec("<+05>+5<+06>"),
        (String::from("+05"), String::from("+06"), 18_000, 1)
    );
    assert_eq!(
        parse_posix_tz_spec("<UTC"),
        (String::from("UTC"), String::from("UTC"), 0, 0)
    );

    let _ignored = (HostStdoutWriter.write(b""), HostStdoutWriter.flush());
    let _ignored = (HostStderrWriter.write(b""), HostStderrWriter.flush());

    let env_name_word = c"PATH".as_ptr() as usize as u64;
    // SAFETY: Null pointer tests empty-frame guard; `env_name_word` holds a live NUL-terminated C string pointer.
    unsafe {
        assert_eq!(thunk_builtin_cob_getenv(0, core::ptr::null()), 0);
        let _ignored = thunk_builtin_cob_getenv(1, &raw const env_name_word);
    }

    cob_set_switch(-1, 1);
    assert_eq!(cob_get_switch(-1), 0);
    cob_set_switch(3, 1);
    assert_eq!(cob_get_switch(3), 1);
    cob_set_switch(3, 0);
    assert_eq!(cob_get_switch(3), 0);

    let num_attr = CobFieldAttr {
        field_type: COB_TYPE_NUMERIC_DISPLAY,
        digits: 12,
        scale: 0,
        flags: COB_FLAG_HAVE_SIGN,
        pic_ptr: core::ptr::null(),
    };
    let mut num_buf = [b'0'; 12];
    let mut num_fld = CobField {
        size: num_buf.len(),
        data: num_buf.as_mut_ptr(),
        attr: &raw const num_attr,
    };
    let alnum_attr = CobFieldAttr::default_alphanumeric();
    let mut alpha_buf = [b' '; 16];
    let mut alpha_fld = CobField {
        size: alpha_buf.len(),
        data: alpha_buf.as_mut_ptr(),
        attr: &raw const alnum_attr,
    };

    // SAFETY: Stack `CobField`s and null guards exercised cleanly.
    unsafe {
        assert_eq!(cob_get_llint(core::ptr::null()), 0);
        cob_set_llint(core::ptr::null_mut(), 42);
        cob_set_llint(&raw mut num_fld, 987_654_321_012);
        assert_eq!(cob_get_llint(&raw const num_fld), 987_654_321_012);
        cob_set_llint(&raw mut alpha_fld, 12345);
        assert!(alpha_buf.starts_with(b"12345"));

        assert_eq!(
            cob_call_field(core::ptr::null(), core::ptr::null(), 0, core::ptr::null()),
            -1
        );
        cob_cancel_field(core::ptr::null());

        let mut mod_bytes = *b"C$NARG  ";
        let mod_fld = CobField {
            size: mod_bytes.len(),
            data: mod_bytes.as_mut_ptr(),
            attr: &raw const alnum_attr,
        };
        let mut narg_out = 0_i32;
        let mut arg_p = (&raw mut narg_out).cast::<c_void>();
        assert_eq!(
            cob_call_field(&raw const mod_fld, core::ptr::null(), 1, &raw mut arg_p),
            0
        );
        cob_cancel_field(&raw const mod_fld);

        cob_init_c_abi(0, core::ptr::null());
    }

    let worker = std::thread::spawn(|| {
        // Foreign thread spawned outside `cob_init` exercises lazy `CAbiThreadState` auto-init.
        assert!(!cob_current_module_ptr().is_null());
        assert_eq!(cob_get_switch(3), 0);
    });
    assert!(worker.join().is_ok());
}

/// Exercises all broken-pipe and `COB_SIGNAL_REGIME` branches of [`coblang_rt::cob_lifecycle_abi::inspect_stdout_io_error`].
#[expect(
    unsafe_code,
    reason = "Temporarily toggles `COB_SIGNAL_REGIME` on the single-threaded lifecycle test runner."
)]
fn verify_inspect_stdout_io_error_branches() {
    use coblang_rt::cob_lifecycle_abi::inspect_stdout_io_error;

    with_c_abi_state(|st| {
        st.stop_run_exit_enabled = false;
        st.reset();
    });
    inspect_stdout_io_error(None);
    inspect_stdout_io_error(Some(&std::io::Error::other("non-pipe")));
    inspect_stdout_io_error(Some(&std::io::Error::from(std::io::ErrorKind::BrokenPipe)));
    inspect_stdout_io_error(Some(&std::io::Error::from_raw_os_error(109)));
    // SAFETY: Serialized on the single-threaded `track_10g_lifecycle_all_scenarios` test runner.
    unsafe {
        std::env::set_var("COB_SIGNAL_REGIME", "2");
    }
    inspect_stdout_io_error(Some(&std::io::Error::from_raw_os_error(109)));
    // SAFETY: Serialized on the single-threaded `track_10g_lifecycle_all_scenarios` test runner.
    unsafe {
        std::env::remove_var("COB_SIGNAL_REGIME");
    }
}

/// Runs all Track 10G `cob_lifecycle_abi` scenario groups sequentially on a single thread.
#[test]
fn track_10g_lifecycle_all_scenarios() {
    lifecycle_init_tidy_stdio_signals_and_env_coverage();
    lifecycle_module_frames_calls_and_special_selectors_coverage();
    lifecycle_call_invoke_cancel_chaining_and_bridge_coverage();
    lifecycle_param_field_accessors_symbols_watch_and_gpi_coverage();
    lifecycle_remaining_edge_branches_coverage();
    verify_c_entry_init_cancel_policy_and_prof_tidy();
    verify_phase_g7_threads_libcob_surface_and_posix_tz();
    verify_inspect_stdout_io_error_branches();
    #[cfg(windows)]
    verify_win32_fiber_exception_check_coverage();
}
