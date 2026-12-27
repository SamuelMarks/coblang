//! Cohesive `runtime_context` submodule for `cob_lifecycle_abi`.

#[cfg(windows)]
use super::_open_osfhandle;
#[cfg(unix)]
use super::POSIX_SIGPIPE;
use super::{
    CAbiRuntimeState, CAbiThreadState, CobInspectAbiSession, CobStringAbiSession,
    CobUnstringAbiSession, HostStderrWriter, LAST_SIGNAL_LOC_BYTES, LAST_SIGNAL_LOC_LEN,
    POSIX_SIGSEGV, RUN_UNIT_EPOCH, SIGNAL_EXIT_ENABLED, ScalarParamAttr, UNCONSUMED_C_CALLEE_CP,
    WASM_PENDING_JMP_CODE, cob_call_params, cob_sig_handler, current_m12_module_id,
};

use crate::cob_lifecycle_abi::C_ABI_TLS;

#[cfg(any(unix, windows))]
use crate::cob_lifecycle_abi::close;

#[cfg(any(unix, windows))]
use crate::cob_lifecycle_abi::dup;

#[cfg(any(unix, windows))]
use crate::cob_lifecycle_abi::dup2;

#[cfg(any(unix, windows))]
use crate::cob_lifecycle_abi::fflush;

#[cfg(any(unix, windows))]
use crate::cob_lifecycle_abi::signal;

#[cfg(target_family = "wasm")]
use crate::cob_gcobol_posix_abi::wasi_c_compat::signal;

use crate::cob_types::{COB_TYPE_ALPHANUMERIC, CobField, CobFieldAttr, CobModule};

use crate::cob_init;

use coblang_dynload::{SymbolVisibilityScope, apply_env_preloads};

use coblang_rt_core::with_global_runtime;

use std::collections::{BTreeMap, BTreeSet};

use std::ffi::{CStr, CString, c_char, c_int};

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use std::fs::{File, OpenOptions};

use std::io::Write;

#[cfg(unix)]
use std::os::fd::AsRawFd;

use std::sync::atomic::Ordering;

use std::sync::{Mutex, MutexGuard, OnceLock};

/// Returns `true` when an active WebAssembly `cob_call_with_exception_check` frame has intercepted a non-local exit or signal.
#[must_use]
pub fn has_pending_wasm_exception_jump() -> bool {
    WASM_PENDING_JMP_CODE.load(Ordering::SeqCst) != 0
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
pub(super) const fn empty_cob_module() -> CobModule {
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
    pub(super) fn free_pinned_param_fields(&mut self) {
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
    pub(super) fn redirect_std_fd_from_pal_fd(&mut self, target_fd: c_int, fd: i32) {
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
    pub(super) fn redirect_std_fd_from_file(&mut self, target_fd: c_int, f: File) {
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
    pub(super) const fn swap_with_runtime(&mut self, rt: &mut CAbiRuntimeState) {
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

/// Synchronizes `slot` to the active `RUN_UNIT_EPOCH`, resetting stale per-thread state when needed.
///
/// # Arguments
///
/// * `slot` - Thread-local [`CAbiThreadState`] cell storage.
pub(super) fn sync_thread_state_epoch(slot: &mut Option<CAbiThreadState>) -> &mut CAbiThreadState {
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
pub(super) fn free_pinned_param_field_vec(vec: &mut Vec<(usize, usize, u8)>) {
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
pub(super) fn lock_c_abi_state() -> MutexGuard<'static, CAbiRuntimeState> {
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
pub(super) fn read_last_signal_stmt_location() -> Option<String> {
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
pub(super) fn split_caller_and_loc(raw: &str) -> (String, String, u32, String) {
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
pub(super) unsafe fn c_str_or_empty(ptr: *const c_char) -> String {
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
    crate::cob_builtins_abi::ensure_all_runtime_builtins_registered();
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
pub(super) fn parse_packver_triple(raw: &str) -> Option<(i32, i32, i32)> {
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
