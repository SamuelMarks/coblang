//! Cohesive `signals_and_wasm_unwind` submodule for `cob_lifecycle_abi`.

use super::runtime_context::c_str_or_empty;
#[cfg(target_os = "wasi")]
use crate::cob_lifecycle_abi::fgetc;
#[cfg(target_os = "wasi")]
use crate::cob_lifecycle_abi::fwrite;

#[cfg(any(unix, windows))]
use crate::cob_lifecycle_abi::_exit;

#[cfg(any(unix, windows))]
use crate::cob_lifecycle_abi::close;

#[cfg(any(unix, windows))]
use crate::cob_lifecycle_abi::dup;

#[cfg(any(unix, windows))]
use crate::cob_lifecycle_abi::dup2;

#[cfg(any(any(unix, windows), target_os = "wasi"))]
use crate::cob_lifecycle_abi::fflush;

#[cfg(any(unix, windows))]
use crate::cob_lifecycle_abi::fileno;

#[cfg(unix)]
use crate::cob_lifecycle_abi::write;

#[cfg(windows)]
use super::{_open_osfhandle, _write};

use super::{
    ACTIVE_JMP_ENV, ACTIVE_JMP_FN, CAbiRuntimeState, COB_SET_RUNTIME_RESCAN_ENV,
    COB_SET_RUNTIME_STDERR_FILE, COB_SET_RUNTIME_STDIN_FILE, COB_SET_RUNTIME_STDOUT_FILE,
    HostStderrWriter, HostStdoutWriter, IN_FATAL_SIG_DUMP, LAST_CAUGHT_SIGNAL,
    LAST_SIGNAL_LOC_BYTES, LAST_SIGNAL_LOC_LEN, POSIX_SIGPIPE, POSIX_SIGSEGV, SIGNAL_EXIT_ENABLED,
    SiglongjmpBridgeFn, SignalStackRealignAnchor, WASM_EXCEPTION_CHECK_DEPTH,
    WASM_PENDING_JMP_CODE, cob_call, ensure_env_preloads_loaded, has_pending_wasm_exception_jump,
    with_c_abi_state,
};

use crate::{cob_tidy, coblang_rt_leave_call};

use coblang_dynload::{is_entry_point_missing_error, resolve_dynamic_module_for_caller};

use coblang_rt_core::with_global_runtime;

use std::ffi::{CString, c_char, c_int, c_void};

use std::io::{self, Write};

#[cfg(unix)]
use std::os::fd::AsRawFd;

use std::sync::atomic::Ordering;

#[cfg(not(target_family = "wasm"))]
use std::sync::{Mutex, OnceLock};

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
                let _ignored = super::__llvm_profile_write_file();
            }
            _exit(code);
        }
        #[cfg(target_family = "wasm")]
        {
            crate::exit_process_flushing_coverage(code);
        }
    }
}

/// Runs fatal `SIGSEGV` file cleanup and `-fdump` generation after [`SignalStackRealignAnchor`]
/// has aligned the caller's signal frame to at least a 16-byte boundary.
///
/// # Arguments
///
/// * `anchor` - 32-byte-aligned caller stack slot anchoring frame realignment.
/// * `loc_len` - Active byte length of `LAST_SIGNAL_LOC_BYTES`.
#[inline(never)]
pub(super) fn emit_fatal_signal_dump_realigned(
    anchor: &mut SignalStackRealignAnchor,
    loc_len: usize,
) {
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
pub(super) fn wasm_has_preload_override() -> bool {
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
pub(super) fn is_unresolved_entry_point_for_target(err: &coblang_common::CoblangError) -> bool {
    is_entry_point_missing_error(err) || wasm_has_preload_override()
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

/// Dispatches synthetic `SIGPIPE` handling when `err` is `Some` broken-pipe [`io::Error`]
/// and `COB_SIGNAL_REGIME != 2`.
///
/// # Arguments
///
/// * `err` - Optional standard output write or flush [`io::Error`].
pub fn inspect_stdout_io_error(err: Option<&io::Error>) {
    let Some(e) = err else {
        return;
    };
    let is_pipe_err = e.kind() == io::ErrorKind::BrokenPipe
        || matches!(e.raw_os_error(), Some(29 | 32 | 64 | 109 | 232));
    if is_pipe_err
        && crate::rt_pal::rt_env_var("COB_SIGNAL_REGIME")
            .as_deref()
            .map(str::trim)
            != Some("2")
    {
        cob_sig_handler(POSIX_SIGPIPE);
    }
}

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
        inspect_stdout_io_error(res.as_ref().err());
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
        inspect_stdout_io_error(res.as_ref().err());
        res
    }
}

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
pub(super) fn exception_check_tee_slot()
-> &'static Mutex<(c_int, Option<std::thread::JoinHandle<String>>)> {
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
pub(super) fn start_exception_check_stderr_tee() {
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
pub(super) fn stop_exception_check_stderr_tee() -> Option<String> {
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
