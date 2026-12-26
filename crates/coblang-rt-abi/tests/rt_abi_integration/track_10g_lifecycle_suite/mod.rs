//! Modularized integration tests for `track_10g_lifecycle_suite`.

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
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs;
use std::sync::MutexGuard;
use std::sync::atomic::Ordering;

/// Shared helper slice `helpers_ext_1`.
mod helpers_ext_1;
use self::helpers_ext_1::*;
/// Shared helper slice `helpers_ext_2`.
mod helpers_ext_2;
use self::helpers_ext_2::*;
/// Shared helper slice `helpers_ext_3`.
mod helpers_ext_3;
use self::helpers_ext_3::*;
/// Child test slice `lifecycle_call_and_chaining`.
mod lifecycle_call_and_chaining;

/// Serializes process-global runtime state across tests in this suite.
fn serial_lock() -> MutexGuard<'static, ()> {
    crate::common_locks::lock_rt_abi_process()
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
            run_lifecycle_worker(mode, &["lifecycle_isolated_worker"], None),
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

/// Unregistered raw `extern "C"` function never added to `coblang-dynload` registry.
const extern "C" fn unregistered_raw_fn() -> i32 {
    41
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
