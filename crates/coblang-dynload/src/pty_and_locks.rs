//! Cohesive `pty_and_locks` submodule for `src`.

use super::c_companion_thunk::{last_dlerror_message, resolve_and_load_module_impl};

#[cfg(unix)]
use crate::PTY_NONBLOCK_FLAG;

#[cfg(unix)]
use crate::PTY_OPEN_FLAGS;

#[cfg(unix)]
use crate::PTY_TIOCSWINSZ;

#[cfg(unix)]
use crate::RTLD_GLOBAL_OPEN_FLAGS;

#[cfg(unix)]
use crate::RTLD_OPEN_FLAGS;

#[cfg(windows)]
use super::dso_loader::{enumerate_process_hmodules, windows_visibility_tracker};

use super::{
    CobInitFn, CobTidyFn, CobcrunExecSpec, LoadedModuleHandle, ParsedSessionCli,
    ResolvedEntrySymbol, SiblingScanPolicy, SymbolVisibilityScope, candidate_library_filenames,
    dynload_current_dir, dynload_is_file, open_shared_object_with_scope,
};

#[cfg(windows)]
use super::{
    Kernel32ConPtyBackend, WIN32_LOAD_WITH_ALTERED_SEARCH_PATH, Win32ConPtyBackend,
    WinConPtySession, win32_dl,
};

#[cfg(unix)]
use super::{PosixPtyBackend, PtyBackend, RawPtyTermios, RawPtyWinsize};

#[cfg(unix)]
use crate::cfmakeraw;

#[cfg(unix)]
use crate::close;

#[cfg(unix)]
use crate::dlerror;

#[cfg(unix)]
use crate::dlopen;

#[cfg(unix)]
use crate::dlsym;

#[cfg(unix)]
use crate::fcntl;

#[cfg(unix)]
use crate::grantpt;

#[cfg(unix)]
use crate::ioctl;

#[cfg(unix)]
use crate::open;

#[cfg(unix)]
use crate::posix_openpt;

#[cfg(unix)]
use crate::ptsname;

#[cfg(unix)]
use crate::signal;

#[cfg(unix)]
use crate::tcgetattr;

#[cfg(unix)]
use crate::tcsetattr;

#[cfg(unix)]
use crate::unlockpt;

use coblang_common::{CoblangError, Result};

#[cfg(unix)]
use std::ffi::CString;

use std::ffi::{CStr, c_char, c_int, c_void};

use std::path::{Path, PathBuf};

use std::ptr::NonNull;

/// Opens `lib_path` with `scope`, tagging any [`CoblangError::DynamicModuleLoad`] with `diag_module_name`.
///
/// # Arguments
///
/// * `lib_path` - Path to `.dll`, `.dylib`, or `.so` shared library.
/// * `diag_module_name` - Module identifier attached to load error diagnostics.
/// * `scope` - Symbol visibility scope (`Local` vs `Global`).
///
/// # Errors
///
/// Returns [`CoblangError::DynamicModuleLoad`] if `lib_path` contains interior NUL bytes or opening fails.
pub(super) fn open_shared_object_named(
    lib_path: &Path,
    diag_module_name: &str,
    scope: SymbolVisibilityScope,
) -> Result<LoadedModuleHandle> {
    let path_str = lib_path.to_string_lossy().into_owned();
    #[cfg(unix)]
    {
        let c_path =
            CString::new(path_str.clone()).map_err(|_err| CoblangError::DynamicModuleLoad {
                module_name: String::from(diag_module_name),
                searched_paths: path_str.clone(),
                message: String::from("library path contains interior NUL byte"),
            })?;
        let flags = match scope {
            SymbolVisibilityScope::Local => RTLD_OPEN_FLAGS,
            SymbolVisibilityScope::Global => RTLD_GLOBAL_OPEN_FLAGS,
        };

        #[expect(
            unsafe_code,
            reason = "Audited `dlopen` with explicit visibility flags on validated NUL-terminated path."
        )]
        // SAFETY: `c_path` is a valid NUL-terminated path string.
        let raw_opt = unsafe {
            let _ignored = dlerror();
            NonNull::new(dlopen(c_path.as_ptr(), flags))
        };

        let Some(raw) = raw_opt else {
            return Err(CoblangError::DynamicModuleLoad {
                module_name: String::from(diag_module_name),
                searched_paths: path_str,
                message: last_dlerror_message(),
            });
        };
        Ok(LoadedModuleHandle {
            raw,
            owns_os_handle: true,
        })
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        if path_str.contains('\0') {
            return Err(CoblangError::DynamicModuleLoad {
                module_name: String::from(diag_module_name),
                searched_paths: path_str,
                message: String::from("library path contains interior NUL byte"),
            });
        }
        let mut wide: Vec<u16> = lib_path.as_os_str().encode_wide().collect();
        if lib_path.extension().is_none() {
            wide.push(u16::from(b'.'));
        }
        wide.push(0);
        let flags = if lib_path.is_absolute() {
            WIN32_LOAD_WITH_ALTERED_SEARCH_PATH
        } else {
            0
        };
        let pre_open = enumerate_process_hmodules();
        #[expect(
            unsafe_code,
            reason = "Audited `LoadLibraryExW` call on NUL-terminated UTF-16 path."
        )]
        // SAFETY: `wide` is a valid NUL-terminated UTF-16 string.
        let raw_opt = unsafe {
            NonNull::new(win32_dl::LoadLibraryExW(
                wide.as_ptr(),
                core::ptr::null_mut(),
                flags,
            ))
        };
        let Some(raw) = raw_opt else {
            return Err(CoblangError::DynamicModuleLoad {
                module_name: String::from(diag_module_name),
                searched_paths: path_str,
                message: last_dlerror_message(),
            });
        };
        let was_already_loaded = pre_open.contains(&raw);
        windows_visibility_tracker()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_open(raw.as_ptr().expose_provenance(), was_already_loaded, scope);
        Ok(LoadedModuleHandle {
            raw,
            owns_os_handle: true,
        })
    }
    #[cfg(target_family = "wasm")]
    {
        _ = scope;
        let message = if dynload_is_file(lib_path) {
            format!("entry symbol for `{diag_module_name}` not found in shared object")
        } else {
            last_dlerror_message()
        };
        Err(CoblangError::DynamicModuleLoad {
            module_name: String::from(diag_module_name),
            searched_paths: path_str,
            message,
        })
    }
}

/// Opens `lib_path` with `RTLD_NOW | RTLD_GLOBAL` so its exported symbols participate in
/// subsequent `resolve_in_current_process` queries (`COB_PRE_LOAD`, `-M <dso>`, `libcoblang_rt`).
///
/// # Arguments
///
/// * `lib_path` - Path to `.dylib` or `.so` shared library.
///
/// # Errors
///
/// Returns [`CoblangError::DynamicModuleLoad`] if `lib_path` contains interior NUL bytes or `dlopen` fails.
pub fn open_shared_object_global(lib_path: &Path) -> Result<LoadedModuleHandle> {
    open_shared_object_with_scope(lib_path, SymbolVisibilityScope::Global)
}

/// Expands `$PWD` / `${PWD}` and `$COB_MODULE_EXT` / `${COB_MODULE_EXT}` placeholders in a
/// `COB_PRE_LOAD` specification string.
///
/// # Arguments
///
/// * `raw_spec` - Trimmed preload specification token.
#[must_use]
pub(super) fn expand_preload_placeholders(raw_spec: &str) -> String {
    #[cfg(target_os = "macos")]
    let host_ext = "dylib";
    #[cfg(target_os = "windows")]
    let host_ext = "dll";
    #[cfg(target_family = "wasm")]
    let host_ext = "wasm";
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_family = "wasm")))]
    let host_ext = "so";

    let mut out = raw_spec
        .replace("${COB_MODULE_EXT}", host_ext)
        .replace("$COB_MODULE_EXT", host_ext);
    if out.contains("$PWD") || out.contains("${PWD}") {
        let cwd_buf = dynload_current_dir();
        let cwd_s = cwd_buf.to_string_lossy();
        out = out
            .replace("${PWD}", cwd_s.as_ref())
            .replace("$PWD", cwd_s.as_ref());
    }
    out
}

/// Preloads a shared object specified by `spec` (file path or bare stem) across `search_dirs`
/// with explicit [`SymbolVisibilityScope`].
///
/// # Arguments
///
/// * `spec` - Shared library path or stem (`./caller`, `libfoo.so`, `COBOL`).
/// * `search_dirs` - Ordered directory list to probe.
/// * `scope` - `RTLD_LOCAL` vs `RTLD_GLOBAL` visibility.
///
/// # Errors
///
/// Returns [`CoblangError::DynamicModuleLoad`] if no matching shared object can be opened.
pub fn preload_module_with_scope(
    spec: &str,
    search_dirs: &[PathBuf],
    scope: SymbolVisibilityScope,
) -> Result<LoadedModuleHandle> {
    let expanded = expand_preload_placeholders(spec.trim());
    let trimmed = expanded.as_str();
    let direct = Path::new(trimmed);
    if dynload_is_file(direct) {
        return open_shared_object_with_scope(direct, scope);
    }
    let (parent_opt, stem) = match direct.parent() {
        Some(p) if !p.as_os_str().is_empty() => {
            let st = direct
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(trimmed);
            (Some(p.to_path_buf()), st)
        }
        _ => (None, trimmed),
    };
    let filenames = candidate_library_filenames(stem);
    let mut dirs = Vec::new();
    if let Some(p) = parent_opt {
        if p.is_absolute() {
            dirs.push(p);
        } else {
            dirs.push(p.clone());
            for d in search_dirs {
                dirs.push(d.join(&p));
            }
        }
    } else {
        dirs.extend_from_slice(search_dirs);
    }
    let mut searched = Vec::new();
    for dir in &dirs {
        for fname in &filenames {
            let cand = dir.join(fname);
            searched.push(cand.display().to_string());
            if dynload_is_file(&cand) {
                return open_shared_object_with_scope(&cand, scope);
            }
        }
    }
    Err(CoblangError::DynamicModuleLoad {
        module_name: String::from(trimmed),
        searched_paths: searched.join(":"),
        message: String::from("preload shared object not found"),
    })
}

/// Preloads a shared object specified by `spec` (file path or bare stem) across `search_dirs`
/// with `RTLD_GLOBAL` visibility.
///
/// # Arguments
///
/// * `spec` - Shared library path or stem (`./caller`, `libfoo.so`, `COBOL`).
/// * `search_dirs` - Ordered directory list to probe.
///
/// # Errors
///
/// Returns [`CoblangError::DynamicModuleLoad`] if no matching shared object can be opened.
pub fn preload_module_by_name(spec: &str, search_dirs: &[PathBuf]) -> Result<LoadedModuleHandle> {
    preload_module_with_scope(spec, search_dirs, SymbolVisibilityScope::Global)
}

/// Looks up a raw C symbol `sym_cstr` inside `handle`.
///
/// # Arguments
///
/// * `handle` - Open [`LoadedModuleHandle`].
/// * `sym_cstr` - NUL-terminated C symbol literal.
///
/// # Errors
///
/// Returns [`CoblangError::DynamicModuleLoad`] if `sym_cstr` is absent from `handle`.
pub(super) fn lookup_raw_symbol(
    handle: &LoadedModuleHandle,
    sym_cstr: &CStr,
) -> Result<NonNull<c_void>> {
    #[cfg(unix)]
    #[expect(
        unsafe_code,
        reason = "Audited `dlsym` lookup on open `LoadedModuleHandle` and `CStr`."
    )]
    // SAFETY: `handle.raw` is a valid open `dlopen` handle and `sym_cstr` is NUL-terminated.
    let raw_opt = unsafe {
        let _ignored = dlerror();
        NonNull::new(dlsym(handle.raw.as_ptr(), sym_cstr.as_ptr()))
    };
    #[cfg(windows)]
    #[expect(
        unsafe_code,
        reason = "Audited `GetProcAddress` lookup on open `LoadedModuleHandle` and `CStr`."
    )]
    // SAFETY: `handle.raw` is a valid open `HMODULE` and `sym_cstr` is NUL-terminated.
    let raw_opt = unsafe {
        NonNull::new(win32_dl::GetProcAddress(
            handle.raw.as_ptr(),
            sym_cstr.as_ptr(),
        ))
    };
    #[cfg(target_family = "wasm")]
    let raw_opt: Option<NonNull<c_void>> = {
        _ = handle;
        None
    };
    raw_opt.ok_or_else(|| CoblangError::DynamicModuleLoad {
        module_name: sym_cstr.to_string_lossy().into_owned(),
        searched_paths: String::new(),
        message: String::from("required runtime ABI symbol missing"),
    })
}

/// Converts `text` into a NUL-terminated byte buffer (stripping any embedded NUL bytes).
///
/// # Arguments
///
/// * `text` - Source argument text.
#[must_use]
pub(super) fn to_c_arg_buffer(text: &str) -> Vec<u8> {
    let mut buf: Vec<u8> = text.bytes().filter(|&b| b != 0).collect();
    buf.push(0);
    buf
}

#[cfg(unix)]
/// Acquires the process-wide mutex serializing in-process `cob_init`/`cob_tidy` signal changes
/// against concurrent child-pipe writes.
fn lock_unix_session_signals() -> std::sync::MutexGuard<'static, ()> {
    /// Process-wide mutex coordinating temporary POSIX `SIGPIPE`/`SIGSEGV` handler transitions.
    static UNIX_SESSION_SIGNAL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    UNIX_SESSION_SIGNAL_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(unix)]
/// RAII guard serializing an in-process `cob_init`/`cob_tidy` session and restoring the host
/// process's `SIGPIPE` (`13`) and `SIGSEGV` (`11`) dispositions before DSO handles are unloaded.
struct ScopedUnixSessionSignalRestore {
    /// Held process-wide session signal mutex guard.
    _lock: std::sync::MutexGuard<'static, ()>,
    /// Host `SIGPIPE` (`13`) disposition captured prior to `cob_init`.
    prev_sigpipe: usize,
    /// Host `SIGSEGV` (`11`) disposition captured prior to `cob_init`.
    prev_sigsegv: usize,
}

#[cfg(unix)]
impl ScopedUnixSessionSignalRestore {
    /// Locks `UNIX_SESSION_SIGNAL_LOCK` and snapshots the caller's `SIGPIPE` and `SIGSEGV` handlers.
    #[expect(
        unsafe_code,
        reason = "Audited POSIX `signal` probe-and-restore of `SIGPIPE` (`13`) and `SIGSEGV` (`11`) under `UNIX_SESSION_SIGNAL_LOCK`."
    )]
    fn enter() -> Self {
        let lock = lock_unix_session_signals();
        // SAFETY: Probes and immediately restores `SIGPIPE` (`13`) and `SIGSEGV` (`11`) while `lock` is held.
        let (prev_sigpipe, prev_sigsegv) = unsafe {
            let p_pipe = signal(13, 1);
            let _ignored_p = signal(13, p_pipe);
            let p_segv = signal(11, 0);
            let _ignored_s = signal(11, p_segv);
            (p_pipe, p_segv)
        };
        Self {
            _lock: lock,
            prev_sigpipe,
            prev_sigsegv,
        }
    }
}

#[cfg(unix)]
impl Drop for ScopedUnixSessionSignalRestore {
    /// Restores the host `SIGPIPE` (`13`) and `SIGSEGV` (`11`) dispositions captured in [`Self::enter`].
    #[expect(
        unsafe_code,
        reason = "Audited restoration of prior POSIX `SIGPIPE` and `SIGSEGV` dispositions before `_lock` drops."
    )]
    fn drop(&mut self) {
        // SAFETY: `self._lock` is still held during `drop`, and both values came from `signal` in `enter()`.
        unsafe {
            let _ignored_p = signal(13, self.prev_sigpipe);
            let _ignored_s = signal(11, self.prev_sigsegv);
        }
    }
}

#[cfg(not(target_family = "wasm"))]
/// Writes and flushes `bytes` into `writer` with `SIGPIPE` (`13`) masked to `SIG_IGN` (`1`) on Unix.
///
/// Coordinates with [`execute_cobcrun_session`] via `UNIX_SESSION_SIGNAL_LOCK` on Unix so writing to
/// an already-exited child `stdin` pipe always returns `BrokenPipe` cleanly without raising `SIGPIPE`.
///
/// # Arguments
///
/// * `writer` - Destination stream (such as a child process `stdin` pipe).
/// * `bytes` - Payload bytes to write before flushing `writer`.
pub fn write_all_ignoring_sigpipe(writer: &mut dyn std::io::Write, bytes: &[u8]) {
    #[cfg(unix)]
    let _sig_lock = lock_unix_session_signals();
    #[cfg(unix)]
    #[expect(
        unsafe_code,
        reason = "Temporarily masks POSIX `SIGPIPE` (`13`) to `SIG_IGN` (`1`) under `UNIX_SESSION_SIGNAL_LOCK`."
    )]
    // SAFETY: `13` is POSIX `SIGPIPE` and `1` is `SIG_IGN`; restored below while `_sig_lock` is held.
    let prev_pipe = unsafe { signal(13, 1) };
    let _ignored_w = writer.write_all(bytes);
    let _ignored_f = writer.flush();
    #[cfg(unix)]
    #[expect(
        unsafe_code,
        reason = "Restores prior POSIX `SIGPIPE` (`13`) disposition under `UNIX_SESSION_SIGNAL_LOCK`."
    )]
    // SAFETY: `prev_pipe` was returned by `signal(13, 1)` above while `_sig_lock` is held.
    unsafe {
        let _ignored_r = signal(13, prev_pipe);
    }
}

/// Loads `libcoblang_rt`, preloads any requested shared objects, resolves and executes `spec.target`
/// (`cob_init` -> `entry.call()` -> `cob_tidy`), and returns `(exit_status_u8, failed_preloads)`.
///
/// # Arguments
///
/// * `spec` - [`CobcrunExecSpec`] describing the runtime directory, preloads, search dirs, target, and args.
///
/// # Errors
///
/// Returns [`CoblangError::DynamicModuleLoad`] if `libcoblang_rt` or the target module cannot be resolved.
pub fn execute_cobcrun_session(spec: &CobcrunExecSpec<'_>) -> Result<(u8, Vec<String>)> {
    let rt_handle = preload_module_by_name("coblang_rt", &[spec.runtime_lib_dir.to_path_buf()])?;
    let init_sym = rt_handle.lookup_raw_c_symbol(c"cob_init")?;
    let tidy_sym = rt_handle.lookup_raw_c_symbol(c"cob_tidy")?;

    #[expect(
        unsafe_code,
        reason = "Audited function-pointer cast of `cob_init` and `cob_tidy` from `libcoblang_rt`."
    )]
    // SAFETY: `cob_init` and `cob_tidy` in `libcoblang_rt` have exact signatures `(c_int, *const *const c_char)` and `()`.
    let (cob_init_fn, cob_tidy_fn): (CobInitFn, CobTidyFn) = unsafe {
        (
            core::mem::transmute::<*mut c_void, CobInitFn>(init_sym.as_ptr()),
            core::mem::transmute::<*mut c_void, CobTidyFn>(tidy_sym.as_ptr()),
        )
    };

    let mut kept_handles = vec![rt_handle];
    let mut failed_preloads = Vec::new();
    for preload in spec.preloads {
        match preload_module_by_name(preload, spec.search_dirs) {
            Ok(h) => kept_handles.push(h),
            Err(_) => failed_preloads.push(preload.clone()),
        }
    }

    let (entry, eff_name, eff_args) = resolve_cobcrun_target(spec, &mut kept_handles)?;
    let mut c_bufs = Vec::with_capacity(eff_args.len().saturating_add(1));
    c_bufs.push(to_c_arg_buffer(&eff_name));
    for arg in eff_args {
        c_bufs.push(to_c_arg_buffer(arg));
    }
    let c_ptrs: Vec<*const c_char> = c_bufs.iter().map(|b| b.as_ptr().cast::<c_char>()).collect();
    let argc = c_int::try_from(c_ptrs.len()).unwrap_or(c_int::MAX);

    let rc = {
        #[cfg(unix)]
        let _signal_guard = ScopedUnixSessionSignalRestore::enter();
        cob_init_fn(argc, c_ptrs.as_ptr());
        let call_rc = entry.call();
        cob_tidy_fn();
        call_rc
    };
    drop(kept_handles);
    let [exit_byte, _, _, _] = rc.to_le_bytes();
    Ok((exit_byte, failed_preloads))
}

/// Serializes `spec` and `display_target` into the count-delimited CLI vector consumed by [`run_target_cobcrun_session_cli`].
///
/// # Arguments
///
/// * `spec` - [`CobcrunExecSpec`] describing the runtime directory, preloads, search dirs, target, and trailing args.
/// * `display_target` - Original target string rendered in `"libcob: error: module '<name>' not found"`.
#[must_use]
pub fn encode_target_cobcrun_session_args(
    spec: &CobcrunExecSpec<'_>,
    display_target: &str,
) -> Vec<String> {
    let mut out =
        Vec::with_capacity(5 + spec.preloads.len() + spec.search_dirs.len() + spec.args.len());
    out.push(spec.runtime_lib_dir.display().to_string());
    out.push(String::from(display_target));
    out.push(String::from(spec.target));
    out.push(spec.preloads.len().to_string());
    out.extend(spec.preloads.iter().cloned());
    out.push(spec.search_dirs.len().to_string());
    out.extend(spec.search_dirs.iter().map(|d| d.display().to_string()));
    out.extend(spec.args.iter().cloned());
    out
}

/// Parses count-delimited positional arguments encoded by [`encode_target_cobcrun_session_args`].
///
/// # Arguments
///
/// * `args` - Raw command-line arguments excluding `argv[0]`.
#[must_use]
pub(super) fn parse_session_cli_args(args: &[String]) -> Option<ParsedSessionCli<'_>> {
    let ([rt_dir, display_target, exec_target, preload_cnt_str], after_hdr) =
        args.split_first_chunk::<4>()?;
    let num_preloads = preload_cnt_str.parse::<usize>().ok()?;
    let (preloads, after_pre) = after_hdr.split_at_checked(num_preloads)?;
    let (search_dir_cnt_str, after_search_cnt) = after_pre.split_first()?;
    let num_search = search_dir_cnt_str.parse::<usize>().ok()?;
    let (raw_search_dirs, trailing_args) = after_search_cnt.split_at_checked(num_search)?;
    Some(ParsedSessionCli {
        rt_dir,
        display_target,
        exec_target,
        preloads,
        raw_search_dirs,
        trailing_args,
    })
}

/// Executes a serialized [`CobcrunExecSpec`] inside a target-ISA guest helper process, writing
/// standard `libcob` preload warnings and missing-module diagnostics to `stderr`.
///
/// # Arguments
///
/// * `args` - Count-delimited CLI arguments produced by [`encode_target_cobcrun_session_args`].
/// * `stderr` - Error stream receiving `libcob` preload warnings or load errors.
#[must_use]
pub fn run_target_cobcrun_session_cli(args: &[String], stderr: &mut dyn std::io::Write) -> u8 {
    let Some(parsed) = parse_session_cli_args(args) else {
        let _ignored = writeln!(
            stderr,
            "libcob: error: invalid target_cobcrun_session arguments"
        );
        return 1;
    };
    let search_dirs: Vec<PathBuf> = parsed.raw_search_dirs.iter().map(PathBuf::from).collect();
    let spec = CobcrunExecSpec {
        runtime_lib_dir: Path::new(parsed.rt_dir),
        preloads: parsed.preloads,
        search_dirs: &search_dirs,
        target: parsed.exec_target,
        args: parsed.trailing_args,
    };
    if let Ok((code, failed_preloads)) = execute_cobcrun_session(&spec) {
        for fp in failed_preloads {
            let _ignored = writeln!(stderr, "libcob: warning: preloading of '{fp}' failed");
        }
        code
    } else {
        for fp in parsed.preloads {
            if preload_module_by_name(fp, &search_dirs).is_err() {
                let _ignored = writeln!(stderr, "libcob: warning: preloading of '{fp}' failed");
            }
        }
        let _ignored = writeln!(
            stderr,
            "libcob: error: module '{}' not found",
            parsed.display_target
        );
        1
    }
}

/// Resolves `(ResolvedEntrySymbol, effective_argv0, remaining_args)` for `spec`, supporting both
/// standard `cobcrun PROG args...` and DSO-prefixed `cobcrun ./dso entry args...`.
///
/// # Arguments
///
/// * `spec` - [`CobcrunExecSpec`].
/// * `kept_handles` - Open module handles kept alive through `cob_tidy`.
///
/// # Errors
///
/// Returns [`CoblangError::DynamicModuleLoad`] if `spec.target` cannot be resolved.
pub(super) fn resolve_cobcrun_target<'a>(
    spec: &'a CobcrunExecSpec<'a>,
    kept_handles: &mut Vec<LoadedModuleHandle>,
) -> Result<(ResolvedEntrySymbol, String, &'a [String])> {
    if spec.target.contains(['/', '\\'])
        && let Some((first_arg, rest_args)) = spec.args.split_first()
        && let Ok(dso_handle) = preload_module_by_name(spec.target, spec.search_dirs)
    {
        if let Some(alt_entry) = dso_handle.lookup_entry(first_arg) {
            kept_handles.push(dso_handle);
            return Ok((alt_entry, first_arg.clone(), rest_args));
        }
        let stem = Path::new(spec.target)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(spec.target);
        if let Some(stem_entry) = dso_handle.lookup_entry(stem) {
            kept_handles.push(dso_handle);
            return Ok((stem_entry, String::from(stem), spec.args));
        }
    }

    let (mod_handle, entry) = resolve_and_load_module_impl(
        spec.target,
        spec.search_dirs,
        true,
        SiblingScanPolicy::Disabled,
    )?;
    kept_handles.push(mod_handle);
    Ok((entry, String::from(spec.target), spec.args))
}

#[cfg(unix)]
impl PtyBackend for PosixPtyBackend {
    /// Invokes `posix_openpt(O_RDWR | O_NOCTTY)`.
    fn openpt(&self) -> c_int {
        #[expect(unsafe_code, reason = "Audited `posix_openpt` with integer flags.")]
        // SAFETY: `posix_openpt` takes integer flags and returns a new fd or `-1`.
        unsafe {
            posix_openpt(PTY_OPEN_FLAGS)
        }
    }

    /// Invokes `grantpt(master_fd)`.
    ///
    /// # Arguments
    ///
    /// * `master_fd` - Open master PTY file descriptor.
    fn grant(&self, master_fd: c_int) -> c_int {
        #[expect(unsafe_code, reason = "Audited `grantpt` on owned master fd.")]
        // SAFETY: `master_fd` is an integer file descriptor.
        unsafe {
            grantpt(master_fd)
        }
    }

    /// Invokes `unlockpt(master_fd)`.
    ///
    /// # Arguments
    ///
    /// * `master_fd` - Open master PTY file descriptor.
    fn unlock(&self, master_fd: c_int) -> c_int {
        #[expect(unsafe_code, reason = "Audited `unlockpt` on owned master fd.")]
        // SAFETY: `master_fd` is an integer file descriptor.
        unsafe {
            unlockpt(master_fd)
        }
    }

    /// Invokes `ptsname(master_fd)` while serialized under `PTY_OPEN_LOCK`.
    ///
    /// # Arguments
    ///
    /// * `master_fd` - Open master PTY file descriptor.
    fn slave_name(&self, master_fd: c_int) -> *const c_char {
        #[expect(unsafe_code, reason = "Audited `ptsname` under `PTY_OPEN_LOCK`.")]
        // SAFETY: Serialized by `PTY_OPEN_LOCK` in `open_raw_pty_pair_with_backend`.
        unsafe {
            ptsname(master_fd)
        }
    }

    /// Invokes `open(path, O_RDWR | O_NOCTTY)`.
    ///
    /// # Arguments
    ///
    /// * `path` - NUL-terminated slave device path pointer.
    fn open_slave(&self, path: *const c_char) -> c_int {
        #[expect(
            unsafe_code,
            reason = "Audited `open` on NUL-terminated `ptsname` path."
        )]
        // SAFETY: Caller guarantees non-null NUL-terminated `path`.
        unsafe {
            open(path, PTY_OPEN_FLAGS)
        }
    }

    /// Invokes `close(fd)`.
    ///
    /// # Arguments
    ///
    /// * `fd` - File descriptor to close.
    fn close_fd(&self, fd: c_int) {
        #[expect(unsafe_code, reason = "Audited `close` on unowned setup fd.")]
        // SAFETY: Closing raw fd on setup failure (or invalid `-1` no-op in tests).
        unsafe {
            let _ignored = close(fd);
        }
    }

    /// Applies `TIOCSWINSZ` and raw `termios` settings to `slave_fd`.
    ///
    /// # Arguments
    ///
    /// * `slave_fd` - Open slave PTY file descriptor.
    /// * `ws` - Target terminal dimensions.
    fn configure_slave_raw(&self, slave_fd: c_int, ws: &RawPtyWinsize) {
        let mut term = RawPtyTermios([0_u8; 128]);
        #[expect(
            unsafe_code,
            reason = "Audited `ioctl`/`tcgetattr`/`cfmakeraw`/`tcsetattr`."
        )]
        // SAFETY: `ws` and `term` are valid aligned stack structs.
        unsafe {
            let _ignored = fcntl(slave_fd, 2, 1);
            let _ignored = ioctl(slave_fd, PTY_TIOCSWINSZ, core::ptr::from_ref(ws));
            if tcgetattr(slave_fd, &raw mut term) == 0 {
                cfmakeraw(&raw mut term);
                let _ignored = tcsetattr(slave_fd, 0, &raw const term);
            }
        }
    }

    /// Sets `FD_CLOEXEC` and `O_NONBLOCK` on `master_fd` via `fcntl`.
    ///
    /// # Arguments
    ///
    /// * `master_fd` - Open master PTY file descriptor.
    fn set_master_nonblocking(&self, master_fd: c_int) {
        #[expect(unsafe_code, reason = "Audited `fcntl` nonblocking flag update.")]
        // SAFETY: `fcntl` operates on integer file descriptor and flags.
        unsafe {
            let _ignored = fcntl(master_fd, 2, 1);
            let flags = fcntl(master_fd, 3);
            if flags >= 0 {
                let _ignored = fcntl(master_fd, 4, flags | PTY_NONBLOCK_FLAG);
            }
        }
    }
}

/// Core implementation of [`open_raw_pty_pair`] parameterized over [`PtyBackend`].
///
/// # Arguments
///
/// * `rows` - Terminal row height.
/// * `cols` - Terminal column width.
/// * `test_id` - Test identifier attached to [`CoblangError::RunnerExecution`] on failure.
/// * `backend` - POSIX PTY syscall provider.
///
/// # Errors
///
/// Returns [`CoblangError::RunnerExecution`] if dimensions are zero or PTY allocation/setup fails.
#[cfg(unix)]
pub(super) fn open_raw_pty_pair_with_backend(
    rows: u16,
    cols: u16,
    test_id: &str,
    backend: &dyn PtyBackend,
) -> Result<(c_int, c_int)> {
    use std::sync::Mutex;

    /// Serializes `ptsname()` calls across worker threads (`ptsname` uses a static buffer in libc).
    static PTY_OPEN_LOCK: Mutex<()> = Mutex::new(());

    if rows == 0 || cols == 0 {
        return Err(CoblangError::RunnerExecution {
            test_id: String::from(test_id),
            message: String::from("invalid zero PTY dimensions"),
        });
    }
    let _pty_guard = PTY_OPEN_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let master_raw = backend.openpt();
    if master_raw < 0 {
        return Err(CoblangError::RunnerExecution {
            test_id: String::from(test_id),
            message: String::from("posix_openpt failed"),
        });
    }
    if backend.grant(master_raw) != 0 || backend.unlock(master_raw) != 0 {
        backend.close_fd(master_raw);
        return Err(CoblangError::RunnerExecution {
            test_id: String::from(test_id),
            message: String::from("grantpt/unlockpt failed"),
        });
    }
    let slave_name_ptr = backend.slave_name(master_raw);
    if slave_name_ptr.is_null() {
        backend.close_fd(master_raw);
        return Err(CoblangError::RunnerExecution {
            test_id: String::from(test_id),
            message: String::from("ptsname returned null"),
        });
    }
    let slave_raw = backend.open_slave(slave_name_ptr);
    if slave_raw < 0 {
        backend.close_fd(master_raw);
        return Err(CoblangError::RunnerExecution {
            test_id: String::from(test_id),
            message: String::from("failed to open slave PTY"),
        });
    }

    let ws = RawPtyWinsize {
        row: rows.max(1),
        col: cols.max(1),
        xpixel: 0,
        ypixel: 0,
    };
    backend.configure_slave_raw(slave_raw, &ws);
    backend.set_master_nonblocking(master_raw);
    Ok((master_raw, slave_raw))
}

/// Allocates a raw-mode POSIX pseudo-terminal pair `(nonblocking_master_file, slave_fd)` sized to
/// `(rows, cols)` for headless `Capability::CursesPty` test execution.
///
/// # Arguments
///
/// * `rows` - Terminal row height (e.g. `25`).
/// * `cols` - Terminal column width (e.g. `80`).
/// * `test_id` - Test identifier attached to [`CoblangError::RunnerExecution`] on failure.
///
/// # Errors
///
/// Returns [`CoblangError::RunnerExecution`] if POSIX PTY allocation fails.
#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "Audited POSIX PTY setup wrapping raw file descriptors into `OwnedFd` immediately."
)]
pub fn open_raw_pty_pair(
    rows: u16,
    cols: u16,
    test_id: &str,
) -> Result<(std::fs::File, std::os::fd::OwnedFd)> {
    use std::os::fd::{FromRawFd, OwnedFd};

    let (master_raw, slave_raw) =
        open_raw_pty_pair_with_backend(rows, cols, test_id, &PosixPtyBackend)?;
    // SAFETY: Both `master_raw` and `slave_raw` are valid, uniquely owned file descriptors.
    let master_fd = unsafe { OwnedFd::from_raw_fd(master_raw) };
    // SAFETY: Same as above for `slave_raw`.
    let slave_fd = unsafe { OwnedFd::from_raw_fd(slave_raw) };
    Ok((std::fs::File::from(master_fd), slave_fd))
}

#[cfg(windows)]
impl Drop for WinConPtySession {
    /// Closes the owned `HPCON` pseudo-console handle via `ClosePseudoConsole`.
    fn drop(&mut self) {
        #[expect(
            unsafe_code,
            reason = "Audited RAII `ClosePseudoConsole` release of non-zero `HPCON`."
        )]
        // SAFETY: `self.hpcon` was created by `CreatePseudoConsole` and is closed once in `Drop`.
        unsafe {
            win32_dl::ClosePseudoConsole(self.hpcon.get() as *mut c_void);
        }
    }
}

#[cfg(windows)]
impl Win32ConPtyBackend for Kernel32ConPtyBackend {
    /// Calls `CreatePipe` and returns `(ok_flag, read_raw, write_raw)` without internal branches.
    fn create_pipe_raw(&self) -> (c_int, *mut c_void, *mut c_void) {
        #[expect(unsafe_code, reason = "Audited `CreatePipe` raw handle allocation.")]
        // SAFETY: `r` and `w` are stack-allocated output slots populated when `CreatePipe != 0`.
        unsafe {
            let (mut r, mut w) = (core::ptr::null_mut(), core::ptr::null_mut());
            let ok = win32_dl::CreatePipe(&raw mut r, &raw mut w, core::ptr::null(), 0);
            (ok, r, w)
        }
    }

    /// Calls `CreatePseudoConsole(coord, pty_in, pty_out, 0, &mut hpcon)`.
    ///
    /// # Arguments
    ///
    /// * `coord` - Packed `(cols | (rows << 16))` console size.
    /// * `pty_in` - Borrowed input read handle.
    /// * `pty_out` - Borrowed output write handle.
    fn create_pseudo_console(
        &self,
        coord: u32,
        pty_in: *mut c_void,
        pty_out: *mut c_void,
    ) -> (i32, usize) {
        #[expect(unsafe_code, reason = "Audited `CreatePseudoConsole` call.")]
        // SAFETY: `pty_in` and `pty_out` are open Win32 pipe handles; `hpcon` is stack-allocated.
        unsafe {
            let mut hpcon: *mut c_void = core::ptr::null_mut();
            let hr = win32_dl::CreatePseudoConsole(coord, pty_in, pty_out, 0, &raw mut hpcon);
            (hr, hpcon.expose_provenance())
        }
    }
}

#[cfg(windows)]
/// Wraps a raw `(ok_flag, read_raw, write_raw)` result from [`Win32ConPtyBackend::create_pipe_raw`]
/// into owned `(read_handle, write_handle)` guards.
///
/// # Arguments
///
/// * `raw` - Tuple `(ok_flag, read_raw, write_raw)` returned by `create_pipe_raw`.
#[expect(
    unsafe_code,
    reason = "Audited `OwnedHandle::from_raw_handle` wrapping of `CreatePipe` output handles."
)]
pub(super) fn wrap_pipe_pair(
    raw: (c_int, *mut c_void, *mut c_void),
) -> Option<(
    std::os::windows::io::OwnedHandle,
    std::os::windows::io::OwnedHandle,
)> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    let (ok, r, w) = raw;
    if ok == 0 {
        None
    } else {
        // SAFETY: `ok != 0` guarantees `r` and `w` are freshly created Win32 pipe handles.
        unsafe {
            Some((
                OwnedHandle::from_raw_handle(r),
                OwnedHandle::from_raw_handle(w),
            ))
        }
    }
}

#[cfg(windows)]
/// Core implementation of [`open_conpty_session`] parameterized over [`Win32ConPtyBackend`].
///
/// # Arguments
///
/// * `rows` - Terminal row height (`>= 1`).
/// * `cols` - Terminal column width (`>= 1`).
/// * `test_id` - Test identifier attached to [`CoblangError::RunnerExecution`] on failure.
/// * `backend` - Win32 `CreatePipe` / `CreatePseudoConsole` syscall provider.
///
/// # Errors
///
/// Returns [`CoblangError::RunnerExecution`] if dimensions are zero or pipe/`ConPTY` creation fails.
pub(super) fn open_conpty_session_with_backend(
    rows: u16,
    cols: u16,
    test_id: &str,
    backend: &dyn Win32ConPtyBackend,
) -> Result<WinConPtySession> {
    use std::os::windows::io::AsRawHandle as _;

    if rows == 0 || cols == 0 {
        return Err(CoblangError::RunnerExecution {
            test_id: String::from(test_id),
            message: String::from("invalid zero ConPTY dimensions"),
        });
    }
    let coord: u32 = u32::from(cols) | (u32::from(rows) << 16);
    let Some((pty_in_guard, host_in_guard)) = wrap_pipe_pair(backend.create_pipe_raw()) else {
        return Err(CoblangError::RunnerExecution {
            test_id: String::from(test_id),
            message: String::from("CreatePipe(input) failed"),
        });
    };
    let Some((host_out_guard, pty_out_guard)) = wrap_pipe_pair(backend.create_pipe_raw()) else {
        return Err(CoblangError::RunnerExecution {
            test_id: String::from(test_id),
            message: String::from("CreatePipe(output) failed"),
        });
    };
    let (hr, hpcon_addr) = backend.create_pseudo_console(
        coord,
        pty_in_guard.as_raw_handle(),
        pty_out_guard.as_raw_handle(),
    );
    let Some(hpcon) = core::num::NonZeroUsize::new(hpcon_addr).filter(|_| hr == 0) else {
        return Err(CoblangError::RunnerExecution {
            test_id: String::from(test_id),
            message: format!("CreatePseudoConsole failed (HRESULT 0x{hr:08X})"),
        });
    };
    Ok(WinConPtySession {
        hpcon,
        host_input: std::fs::File::from(host_in_guard),
        host_output: std::fs::File::from(host_out_guard),
        child_stdin: pty_in_guard,
        child_stdout: pty_out_guard,
    })
}

#[cfg(windows)]
/// Allocates a Windows 10/11 `ConPTY` session (`CreatePseudoConsole`) sized to `(rows, cols)`.
///
/// # Arguments
///
/// * `rows` - Terminal row height (`>= 1`).
/// * `cols` - Terminal column width (`>= 1`).
/// * `test_id` - Test identifier attached to [`CoblangError::RunnerExecution`] on failure.
///
/// # Errors
///
/// Returns [`CoblangError::RunnerExecution`] if dimensions are zero or pipe/`ConPTY` creation fails.
pub fn open_conpty_session(rows: u16, cols: u16, test_id: &str) -> Result<WinConPtySession> {
    open_conpty_session_with_backend(rows, cols, test_id, &Kernel32ConPtyBackend)
}

#[cfg(windows)]
/// Returns the number of queued bytes readable from `pipe` without blocking (`PeekNamedPipe`).
///
/// # Arguments
///
/// * `pipe` - Open Win32 read pipe [`std::fs::File`] (`ConPTY` `host_output`).
#[must_use]
pub fn win32_pipe_available_bytes(pipe: &std::fs::File) -> usize {
    use std::os::windows::io::AsRawHandle as _;

    let mut avail: u32 = 0;
    #[expect(
        unsafe_code,
        reason = "Audited `PeekNamedPipe` query on borrowed `File` handle with null buffer."
    )]
    // SAFETY: `pipe` owns a valid Win32 handle; `avail` is stack-allocated and all optional pointers are null.
    let ok = unsafe {
        win32_dl::PeekNamedPipe(
            pipe.as_raw_handle(),
            core::ptr::null_mut(),
            0,
            core::ptr::null_mut(),
            &raw mut avail,
            core::ptr::null_mut(),
        )
    };
    if ok == 0 { 0 } else { avail as usize }
}
