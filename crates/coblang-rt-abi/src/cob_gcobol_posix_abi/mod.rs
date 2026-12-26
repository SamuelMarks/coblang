//! Clean-room `libgcobol` (`__gg__*`) compatibility entrypoints and portable POSIX C-ABI shims
//! (`posix_errno`, `posix_exit`, `posix_open`, `posix_read`, `posix_write`, `posix_close`, `posix_stat`).

#[cfg(target_family = "wasm")]
/// Audited WebAssembly C runtime compatibility layer.
///
/// Provides `<stdio.h>` `--wrap=fopen` errno normalization (WASI), userspace `<signal.h>` (`signal`/`raise`),
/// static `<dlfcn.h>` compatibility, and cooperative single-threaded `<pthread.h>` shims (`0078`, `0101`, `0226`, `0227`).
pub mod wasi_c_compat {
    use core::ffi::{CStr, c_char, c_int, c_long, c_void};
    use std::collections::BTreeMap;
    #[cfg(target_os = "wasi")]
    use std::fs::OpenOptions;
    #[cfg(target_os = "wasi")]
    use std::io::ErrorKind;
    #[cfg(target_os = "wasi")]
    use std::os::fd::IntoRawFd as _;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

    /// Userspace WASI signal disposition table (`null = SIG_DFL`, `__SIG_IGN` pointer = `SIG_IGN`, else `extern "C" fn(c_int)` pointer).
    static WASI_SIGNAL_TABLE: [AtomicPtr<()>; 64] =
        [const { AtomicPtr::new(core::ptr::null_mut()) }; 64];

    /// Sentinel no-op handler exported for `wasi-sdk` `<signal.h>` `SIG_IGN` (`#define SIG_IGN (&__SIG_IGN)`).
    ///
    /// # Arguments
    ///
    /// * `_sig` - Ignored POSIX signal number.
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported `wasi-libc` `__SIG_IGN` sentinel symbol."
    )]
    pub const extern "C" fn __SIG_IGN(_sig: c_int) {}

    /// Sentinel error handler exported for `wasi-sdk` `<signal.h>` `SIG_ERR` (`#define SIG_ERR (&__SIG_ERR)`).
    ///
    /// # Arguments
    ///
    /// * `_sig` - Ignored POSIX signal number.
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported `wasi-libc` `__SIG_ERR` sentinel symbol."
    )]
    pub const extern "C" fn __SIG_ERR(_sig: c_int) {}

    /// Installs userspace emulated signal handler `handler` for `sig`, returning the previous disposition (`SIG_ERR` on invalid `sig`).
    ///
    /// # Arguments
    ///
    /// * `sig` - POSIX signal number (`1..64`).
    /// * `handler` - Handler function address (`0` for `SIG_DFL`, `__SIG_IGN` for `SIG_IGN`).
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported clean-room WASI `signal` C-ABI symbol."
    )]
    pub extern "C" fn signal(sig: c_int, handler: *mut ()) -> *mut () {
        let wasi_err_ptr = (__SIG_ERR as *const ()).cast_mut();
        if !(1..64).contains(&sig)
            || core::ptr::eq(handler, wasi_err_ptr)
            || handler.addr() == usize::MAX
        {
            return wasi_err_ptr;
        }
        let idx = usize::try_from(sig).unwrap_or(0);
        WASI_SIGNAL_TABLE
            .get(idx)
            .map_or(wasi_err_ptr, |slot| slot.swap(handler, Ordering::SeqCst))
    }

    /// Delivers userspace emulated signal `sig` (`1..64`) to the active handler in `WASI_SIGNAL_TABLE`.
    ///
    /// # Arguments
    ///
    /// * `sig` - POSIX signal number (`11` for `SIGSEGV`, etc.).
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported clean-room WASI `raise` C-ABI symbol invoking registered `extern \"C\" fn(c_int)`."
    )]
    pub extern "C" fn raise(sig: c_int) -> c_int {
        if !(1..64).contains(&sig) {
            return -1;
        }
        let idx = usize::try_from(sig).unwrap_or(0);
        let disp = WASI_SIGNAL_TABLE
            .get(idx)
            .map_or(core::ptr::null_mut(), |slot| slot.load(Ordering::SeqCst));
        let ign_ptr = (__SIG_IGN as *const ()).cast_mut();
        if core::ptr::eq(disp, ign_ptr) {
            return 0;
        }
        if disp.is_null() {
            super::posix_exit(128_i32.saturating_add(sig));
            return 0;
        }
        // SAFETY: Non-sentinel `disp` was registered via `signal(sig, fn_ptr)` with signature `extern "C" fn(c_int)`.
        let handler: extern "C" fn(c_int) =
            unsafe { core::mem::transmute::<*mut (), extern "C" fn(c_int)>(disp) };
        handler(sig);
        0
    }

    #[cfg(target_os = "wasi")]
    #[expect(
        unsafe_code,
        reason = "Audited `wasi-libc` `fdopen` and `__errno_location` declarations for `--wrap=fopen`."
    )]
    unsafe extern "C" {
        /// Associates a C `FILE *` stream with open WASI file descriptor `fd`.
        ///
        /// # Arguments
        ///
        /// * `fd` - Open WASI file descriptor.
        /// * `mode` - NUL-terminated stdio mode string.
        fn fdopen(fd: c_int, mode: *const c_char) -> *mut c_void;
        /// Returns the calling thread's `wasi-libc` `errno` pointer.
        fn __errno_location() -> *mut c_int;
    }

    /// Linker-wrapped `fopen` opening via `std::fs::OpenOptions` + `fdopen` and normalizing WASI `ENOENT` to POSIX `2`.
    ///
    /// # Arguments
    ///
    /// * `pathname` - NUL-terminated file path.
    /// * `mode` - NUL-terminated open mode string.
    ///
    /// # Safety
    ///
    /// Non-null `pathname` and `mode` must reference valid NUL-terminated C strings.
    #[cfg(target_os = "wasi")]
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported `wasm-ld --wrap=fopen` shim normalizing WASI `ENOENT` (`44` -> `2`)."
    )]
    pub unsafe extern "C" fn __wrap_fopen(
        pathname: *const c_char,
        mode: *const c_char,
    ) -> *mut c_void {
        if pathname.is_null() || mode.is_null() {
            return core::ptr::null_mut();
        }
        // SAFETY: Validated non-null C string pointers from C caller.
        let path_str = unsafe { CStr::from_ptr(pathname) }.to_string_lossy();
        // SAFETY: Validated non-null C mode string pointer from C caller.
        let mode_str = unsafe { CStr::from_ptr(mode) }.to_string_lossy();
        let plus = mode_str.contains('+');
        let mut opts = OpenOptions::new();
        if mode_str.starts_with('w') {
            opts.write(true).create(true).truncate(true).read(plus);
        } else if mode_str.starts_with('a') {
            opts.append(true).create(true).read(plus);
        } else {
            opts.read(true).write(plus);
        }
        match opts.open(path_str.as_ref()) {
            Ok(file) => {
                let fd = file.into_raw_fd();
                // SAFETY: `fd` is a valid newly opened descriptor and `mode` is a valid C string.
                unsafe { fdopen(fd, mode) }
            }
            Err(err) => {
                let posix_err: c_int = if err.kind() == ErrorKind::NotFound {
                    2
                } else {
                    err.raw_os_error().unwrap_or(5)
                };
                // SAFETY: `__errno_location()` returns the valid thread-local `errno` slot in `wasi-libc`.
                unsafe {
                    *__errno_location() = posix_err;
                }
                crate::cob_builtins_abi::sync_hosted_errno_after_c_call();
                core::ptr::null_mut()
            }
        }
    }

    /// Non-null opaque handle token returned by static WASI [`dlopen`] / [`dlmopen`].
    static STATIC_DL_HANDLE_TOKEN: u8 = 1;

    /// Clean-room WASI `dlopen` returning a valid handle to the linked runtime symbol table.
    ///
    /// # Arguments
    ///
    /// * `_filename` - Requested shared library path (ignored in static WASI image).
    /// * `_flags` - `RTLD_*` mode bitmask.
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported clean-room WASI `dlopen` C-ABI symbol."
    )]
    pub extern "C" fn dlopen(_filename: *const c_char, _flags: c_int) -> *mut c_void {
        core::ptr::from_ref(&STATIC_DL_HANDLE_TOKEN)
            .cast_mut()
            .cast::<c_void>()
    }

    /// Clean-room WASI `dlmopen` returning an isolated-semantics handle to the linked runtime symbol table.
    ///
    /// # Arguments
    ///
    /// * `_lmid` - Link-map namespace identifier (`LM_ID_NEWLM`).
    /// * `filename` - Requested shared library path.
    /// * `flags` - `RTLD_*` mode bitmask.
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported clean-room WASI `dlmopen` C-ABI symbol."
    )]
    pub extern "C" fn dlmopen(_lmid: c_long, filename: *const c_char, flags: c_int) -> *mut c_void {
        dlopen(filename, flags)
    }

    /// Clean-room WASI `dlsym` resolving `libcob` entrypoints and registered COBOL/C symbols.
    ///
    /// # Arguments
    ///
    /// * `_handle` - Handle returned by [`dlopen`] / [`dlmopen`].
    /// * `symbol` - NUL-terminated symbol name to resolve.
    ///
    /// # Safety
    ///
    /// When non-null, `symbol` must reference a valid NUL-terminated C string.
    #[unsafe(no_mangle)]
    #[expect(unsafe_code, reason = "Exported clean-room WASI `dlsym` C-ABI symbol.")]
    pub unsafe extern "C" fn dlsym(_handle: *mut c_void, symbol: *const c_char) -> *mut c_void {
        if symbol.is_null() {
            return core::ptr::null_mut();
        }
        // SAFETY: Validated non-null `symbol` C string.
        let name = unsafe { CStr::from_ptr(symbol) }.to_string_lossy();
        match name.as_ref() {
            "cob_init" => crate::cob_lifecycle_abi::cob_init_c_abi as *const () as *mut c_void,
            "cob_init_nomain" => crate::cob_init_nomain as *const () as *mut c_void,
            "cob_resolve" => crate::cob_lifecycle_abi::cob_resolve as *const () as *mut c_void,
            "cob_tidy" => crate::cob_tidy as *const () as *mut c_void,
            "cob_stop_run" => crate::cob_lifecycle_abi::cob_stop_run as *const () as *mut c_void,
            "cob_call" => crate::cob_lifecycle_abi::cob_call as *const () as *mut c_void,
            other => std::ffi::CString::new(other).map_or(core::ptr::null_mut(), |cs| {
                // SAFETY: `cs` is a valid NUL-terminated CString.
                unsafe { crate::cob_lifecycle_abi::cob_resolve(cs.as_ptr()) }
            }),
        }
    }

    /// Clean-room WASI `dlclose` resetting static in-binary module Working-Storage so subsequent
    /// `dlmopen` sessions observe freshly initialized state (`0101`).
    ///
    /// # Arguments
    ///
    /// * `_handle` - Handle returned by [`dlopen`] / [`dlmopen`].
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported clean-room WASI `dlclose` C-ABI symbol."
    )]
    pub extern "C" fn dlclose(_handle: *mut c_void) -> c_int {
        crate::cob_lifecycle_abi::reset_all_static_tu_entries();
        coblang_dynload::clear_dynamic_module_registry();
        crate::cob_lifecycle_abi::restore_static_tu_entries();
        crate::cob_builtins_abi::ensure_all_runtime_builtins_registered();
        0
    }

    /// Clean-room WASI `dlerror` returning null (no pending dynamic linker error).
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported clean-room WASI `dlerror` C-ABI symbol."
    )]
    pub const extern "C" fn dlerror() -> *mut c_char {
        core::ptr::null_mut()
    }

    #[cfg(not(target_feature = "atomics"))]
    /// Completed cooperative thread return pointers keyed by synthetic `pthread_t` ID on single-threaded `wasm32-wasip1`.
    static COOP_PTHREAD_RESULTS: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());
    #[cfg(not(target_feature = "atomics"))]
    /// Active cooperative `pthread_self()` identifier on single-threaded `wasm32-wasip1`.
    static ACTIVE_COOP_PTHREAD_ID: AtomicUsize = AtomicUsize::new(1);
    #[cfg(not(target_feature = "atomics"))]
    /// Monotonic counter allocating synthetic `pthread_t` handles on single-threaded `wasm32-wasip1`.
    static NEXT_COOP_PTHREAD_ID: AtomicUsize = AtomicUsize::new(2);

    /// Cooperative single-threaded `pthread_self` shim for `wasm32-wasip1`.
    #[cfg(not(target_feature = "atomics"))]
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported clean-room single-threaded WASI `pthread_self` C-ABI shim."
    )]
    pub extern "C" fn pthread_self() -> usize {
        ACTIVE_COOP_PTHREAD_ID.load(Ordering::SeqCst)
    }

    /// Cooperative single-threaded `pthread_create` shim executing `start_routine(arg)` deterministically
    /// on `wasm32-wasip1` and recording its return pointer for [`pthread_join`].
    ///
    /// # Arguments
    ///
    /// * `thread_out` - Non-null output `pthread_t` (`usize`) pointer.
    /// * `_attr` - Optional `pthread_attr_t` pointer (ignored).
    /// * `start_routine` - Thread entry callback `void *(*)(void *)`.
    /// * `arg` - Opaque argument forwarded to `start_routine`.
    ///
    /// # Safety
    ///
    /// `thread_out` must be writable and `start_routine` must be a valid C function pointer.
    #[cfg(not(target_feature = "atomics"))]
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported clean-room single-threaded WASI `pthread_create` C-ABI shim."
    )]
    pub unsafe extern "C" fn pthread_create(
        thread_out: *mut usize,
        _attr: *const c_void,
        start_routine: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
        arg: *mut c_void,
    ) -> c_int {
        let (Some(func), false) = (start_routine, thread_out.is_null()) else {
            return 22;
        };
        let tid = NEXT_COOP_PTHREAD_ID.fetch_add(1, Ordering::SeqCst);
        let prev = ACTIVE_COOP_PTHREAD_ID.swap(tid, Ordering::SeqCst);
        // SAFETY: Caller guarantees `func` is a valid `void *(*)(void *)` C callback.
        let ret = unsafe { func(arg) };
        ACTIVE_COOP_PTHREAD_ID.store(prev, Ordering::SeqCst);
        let _ignored = COOP_PTHREAD_RESULTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(tid, ret as usize);
        // SAFETY: Validated non-null `thread_out`.
        unsafe {
            *thread_out = tid;
        }
        0
    }

    /// Cooperative single-threaded `pthread_join` shim retrieving the result stored by [`pthread_create`].
    ///
    /// # Arguments
    ///
    /// * `thread` - Synthetic `pthread_t` handle returned by [`pthread_create`].
    /// * `retval` - Optional output `void **` receiving the thread's return value.
    ///
    /// # Safety
    ///
    /// When non-null, `retval` must reference a writable `*mut c_void` slot.
    #[cfg(not(target_feature = "atomics"))]
    #[unsafe(no_mangle)]
    #[expect(
        unsafe_code,
        reason = "Exported clean-room single-threaded WASI `pthread_join` C-ABI shim."
    )]
    pub unsafe extern "C" fn pthread_join(thread: usize, retval: *mut *mut c_void) -> c_int {
        let res = COOP_PTHREAD_RESULTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&thread)
            .unwrap_or(0);
        if !retval.is_null() {
            // SAFETY: Validated non-null `retval`.
            unsafe {
                *retval = res as *mut c_void;
            }
        }
        0
    }
}

/// Submodule `gg_compat_abi` of `cob_gcobol_posix_abi`.
mod gg_compat_abi;

/// Submodule `posix_shims_abi` of `cob_gcobol_posix_abi`.
mod posix_shims_abi;

use std::collections::BTreeMap;

#[cfg(any(unix, windows))]
use std::ffi::{c_char, c_int};

#[cfg(any(unix, windows, target_os = "wasi"))]
use std::ffi::c_void;

use std::fs::File;

use std::io::{self};

use std::path::PathBuf;

#[cfg(windows)]
use self::gg_compat_abi::noop_ucrt_invalid_param;

pub use self::gg_compat_abi::{
    __gg__add, __gg__call, __gg__compare, __gg__display, __gg__divide, __gg__move, __gg__multiply,
    __gg__subtract, gg_display_to_writer, posix_errno, posix_exit, posix_open, posix_read,
    virtual_posix_fd_table,
};

pub use self::posix_shims_abi::{
    decode_wait_status, hosted_errno_ptr, hosted_stdio_ptr, hosted_tz_globals, parse_posix_tz_spec,
    posix_close, posix_fork_flushed, posix_stat, posix_waitpid_status, posix_write,
    synthesize_windows_stat_mode, windows_filetime_to_unix_secs,
};

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "Audited POSIX `read`, `write`, and `close` declarations from system `libc`."
)]
unsafe extern "C" {
    /// Reads up to `nbyte` bytes from POSIX file descriptor `fd` into `buf`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open POSIX file descriptor.
    /// * `buf` - Destination buffer pointer.
    /// * `nbyte` - Maximum byte count to read.
    fn read(fd: c_int, buf: *mut c_void, nbyte: usize) -> isize;
    /// Writes up to `nbyte` bytes from `buf` to POSIX file descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open POSIX file descriptor.
    /// * `buf` - Source buffer pointer.
    /// * `nbyte` - Byte count to write.
    pub(super) fn write(fd: c_int, buf: *const c_void, nbyte: usize) -> isize;
    /// Closes POSIX file descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open POSIX file descriptor to release.
    fn close(fd: c_int) -> c_int;
}

#[cfg(windows)]
/// UCRT `_invalid_parameter_handler` C-ABI callback signature (`<stdlib.h>`).
type UcrtInvalidParamHandler = unsafe extern "C" fn(*const u16, *const u16, *const u16, u32, usize);

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "Audited MSVC Universal CRT (`ucrtbase`) file-descriptor, `errno`, `stdio`, and timezone declarations."
)]
unsafe extern "C" {
    /// Installs a thread-local UCRT invalid-parameter callback, returning the previous callback.
    ///
    /// # Arguments
    ///
    /// * `pNew` - Replacement callback (`None` restores global behavior).
    fn _set_thread_local_invalid_parameter_handler(
        pNew: Option<UcrtInvalidParamHandler>,
    ) -> Option<UcrtInvalidParamHandler>;
    /// Reads up to `cnt` bytes from UCRT file descriptor `fd` into `buf`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open UCRT file descriptor.
    /// * `buf` - Destination buffer pointer.
    /// * `cnt` - Maximum byte count to read.
    fn _read(fd: c_int, buf: *mut c_void, cnt: core::ffi::c_uint) -> c_int;
    /// Writes up to `cnt` bytes from `buf` to UCRT file descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open UCRT file descriptor.
    /// * `buf` - Source buffer pointer.
    /// * `cnt` - Byte count to write.
    fn _write(fd: c_int, buf: *const c_void, cnt: core::ffi::c_uint) -> c_int;
    /// Closes UCRT file descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open UCRT file descriptor to release.
    fn _close(fd: c_int) -> c_int;
    /// Associates a UCRT C file descriptor with an existing Win32 OS `HANDLE`.
    ///
    /// # Arguments
    ///
    /// * `osfhandle` - Raw Win32 OS file handle.
    /// * `flags` - UCRT open flags (`0` for binary read/write).
    fn _open_osfhandle(osfhandle: isize, flags: c_int) -> c_int;
    /// Returns the calling thread's UCRT `errno` pointer.
    fn _errno() -> *mut c_int;
    /// Returns the UCRT `FILE *` pointer for stream index `ix` (`0=stdin`, `1=stdout`, `2=stderr`).
    ///
    /// # Arguments
    ///
    /// * `ix` - Standard stream index (`0..=2`).
    fn __acrt_iob_func(ix: core::ffi::c_uint) -> *mut c_void;
    /// Initializes UCRT timezone globals from `TZ` or Windows system timezone.
    fn _tzset();
    /// Returns pointer to the 2-element UCRT `_tzname` array.
    fn __tzname() -> *mut *mut c_char;
    /// Returns pointer to UCRT `_timezone` seconds west of UTC.
    fn __timezone() -> *mut core::ffi::c_long;
    /// Returns pointer to UCRT `_daylight` non-zero DST indicator.
    fn __daylight() -> *mut c_int;
    /// Flushes `stream` (or all open UCRT output streams when null).
    ///
    /// # Arguments
    ///
    /// * `stream` - Target `FILE *` pointer, or null for all streams.
    fn fflush(stream: *mut c_void) -> c_int;
}

#[cfg(windows)]
/// Executes `op` with a thread-local no-op UCRT invalid-parameter handler installed and restored.
///
/// # Arguments
///
/// * `op` - Closure invoking UCRT file-descriptor operations (`_read`, `_write`, `_close`, `_dup`, `_isatty`).
pub(crate) fn with_suppressed_ucrt_invalid_param<R>(op: impl FnOnce() -> R) -> R {
    #[expect(
        unsafe_code,
        reason = "Audited UCRT `_set_thread_local_invalid_parameter_handler` guard."
    )]
    // SAFETY: Installs a stateless `extern "C"` callback on the current thread and restores `prev` immediately.
    unsafe {
        let prev = _set_thread_local_invalid_parameter_handler(Some(noop_ucrt_invalid_param));
        let out = op();
        let _ignored = _set_thread_local_invalid_parameter_handler(prev);
        out
    }
}

/// Portable `O_ACCMODE` mask (`0x0003`) for [`posix_open`].
pub const COB_POSIX_O_ACCMODE: i32 = 0x0003;

/// Portable `O_RDONLY` flag (`0x0000`) for [`posix_open`].
pub const COB_POSIX_O_RDONLY: i32 = 0x0000;

/// Portable `O_WRONLY` flag (`0x0001`) for [`posix_open`].
pub const COB_POSIX_O_WRONLY: i32 = 0x0001;

/// Portable `O_RDWR` flag (`0x0002`) for [`posix_open`].
pub const COB_POSIX_O_RDWR: i32 = 0x0002;

/// Portable `O_CREAT` flag (`0x0200` on macOS, `0x0040` on Linux).
#[cfg(target_os = "macos")]
pub const COB_POSIX_O_CREAT: i32 = 0x0200;

/// Portable `O_CREAT` flag (`0x0040` on Linux/ELF).
#[cfg(not(target_os = "macos"))]
pub const COB_POSIX_O_CREAT: i32 = 0x0040;

/// Portable `O_TRUNC` flag (`0x0400` on macOS, `0x0200` on Linux).
#[cfg(target_os = "macos")]
pub const COB_POSIX_O_TRUNC: i32 = 0x0400;

/// Portable `O_TRUNC` flag (`0x0200` on Linux/ELF).
#[cfg(not(target_os = "macos"))]
pub const COB_POSIX_O_TRUNC: i32 = 0x0200;

/// Portable `O_APPEND` flag (`0x0008` on macOS, `0x0400` on Linux).
#[cfg(target_os = "macos")]
pub const COB_POSIX_O_APPEND: i32 = 0x0008;

/// Portable `O_APPEND` flag (`0x0400` on Linux/ELF).
#[cfg(not(target_os = "macos"))]
pub const COB_POSIX_O_APPEND: i32 = 0x0400;

/// Portable 13-field `#[repr(C)]` POSIX `stat` buffer matching `statbuf.cpy` (`104` bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CobPosixStatBuf {
    /// Device ID containing the file.
    pub st_dev: u64,
    /// Inode number.
    pub st_ino: u64,
    /// File type and permission mode bits.
    pub st_mode: u64,
    /// Hard-link count.
    pub st_nlink: u64,
    /// Owner user ID.
    pub st_uid: u64,
    /// Owner group ID.
    pub st_gid: u64,
    /// Device ID (if special file).
    pub st_rdev: u64,
    /// File size in bytes.
    pub st_size: i64,
    /// Preferred filesystem I/O block size.
    pub st_blksize: i64,
    /// Number of 512B blocks allocated.
    pub st_blocks: i64,
    /// Last access timestamp (seconds since Unix epoch).
    pub st_atime: i64,
    /// Last modification timestamp (seconds since Unix epoch).
    pub st_mtime: i64,
    /// Last status-change timestamp (seconds since Unix epoch).
    pub st_ctime: i64,
}

thread_local! {
    /// Explicit thread-local POSIX `errno` override set via `FUNCTION POSIX-ERRNO(msg, new-errno)`.
    static OVERRIDDEN_POSIX_ERRNO: std::cell::Cell<Option<i32>> = const { std::cell::Cell::new(None) };
}

/// Sets or clears the thread-local POSIX `errno` override (`Some(code)` or `None`).
///
/// # Arguments
///
/// * `val` - Explicit `errno` override, or `None` to fall back to OS `errno`.
pub(crate) fn set_posix_errno_override(val: Option<i32>) {
    OVERRIDDEN_POSIX_ERRNO.with(|slot| slot.set(val));
}

/// Returns the active POSIX `errno` (preferring an explicit `POSIX-ERRNO` override over OS `errno`).
#[must_use]
pub(crate) fn current_posix_errno() -> i32 {
    OVERRIDDEN_POSIX_ERRNO
        .with(std::cell::Cell::get)
        .unwrap_or_else(|| io::Error::last_os_error().raw_os_error().unwrap_or(0))
}

/// Backing stream for a virtual POSIX file descriptor on WebAssembly targets.
#[derive(Debug)]
enum VirtualPosixEntry {
    /// OS / WASI [`File`] handle.
    OsFile(File),
    /// Virtual file cursor inside [`coblang_fileio::MemoryVfs`].
    Vfs {
        /// Target virtual file path.
        path: PathBuf,
        /// Current byte cursor.
        cursor: u64,
        /// Whether reads are allowed.
        readable: bool,
        /// Whether writes are allowed.
        writable: bool,
        /// Whether writes always append at EOF.
        append: bool,
    },
}

/// Pure-Rust virtual POSIX file-descriptor table (`fd >= 1000`) used on WebAssembly targets.
#[derive(Debug)]
pub struct VirtualPosixFdTable {
    /// Monotonically increasing virtual descriptor counter (`>= 1000`).
    next_fd: i32,
    /// Open virtual descriptors.
    entries: BTreeMap<i32, VirtualPosixEntry>,
}

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "Audited POSIX C-runtime `errno`, `stdio`, `tzset`, `fork`, and `waitpid` declarations."
)]
unsafe extern "C" {
    /// Returns the macOS thread-local `errno` pointer.
    #[cfg(target_os = "macos")]
    fn __error() -> *mut c_int;
    /// Returns the Linux/BSD thread-local `errno` pointer.
    #[cfg(not(target_os = "macos"))]
    pub(super) fn __errno_location() -> *mut c_int;

    /// macOS libc standard input `FILE *` pointer.
    #[cfg(target_os = "macos")]
    pub(super) static mut __stdinp: *mut c_void;
    /// macOS libc standard output `FILE *` pointer.
    #[cfg(target_os = "macos")]
    pub(super) static mut __stdoutp: *mut c_void;
    /// macOS libc standard error `FILE *` pointer.
    #[cfg(target_os = "macos")]
    pub(super) static mut __stderrp: *mut c_void;

    /// POSIX libc standard input `FILE *` pointer.
    #[cfg(not(target_os = "macos"))]
    pub(super) static mut stdin: *mut c_void;
    /// POSIX libc standard output `FILE *` pointer.
    #[cfg(not(target_os = "macos"))]
    pub(super) static mut stdout: *mut c_void;
    /// POSIX libc standard error `FILE *` pointer.
    #[cfg(not(target_os = "macos"))]
    pub(super) static mut stderr: *mut c_void;

    /// POSIX `tzname` standard/DST timezone abbreviation pointers.
    static mut tzname: [*mut c_char; 2];
    /// POSIX `timezone` seconds west of UTC.
    static mut timezone: isize;
    /// POSIX `daylight` non-zero DST indicator.
    static mut daylight: c_int;

    /// Initializes `tzname`, `timezone`, and `daylight` from `TZ`.
    fn tzset();
    /// Flushes `stream` (or all open output streams when null).
    ///
    /// # Arguments
    ///
    /// * `stream` - Target `FILE *` pointer, or null for all streams.
    fn fflush(stream: *mut c_void) -> c_int;
    /// Creates a child process by duplicating the calling process.
    fn fork() -> c_int;
    /// Waits for state change in child process `pid`.
    ///
    /// # Arguments
    ///
    /// * `pid` - Target child PID (`-1` for any child).
    /// * `stat_loc` - Output wait-status word pointer.
    /// * `options` - `WNOHANG` / `WUNTRACED` flags (`0` for blocking wait).
    fn waitpid(pid: c_int, stat_loc: *mut c_int, options: c_int) -> c_int;
}

#[cfg(target_os = "wasi")]
#[expect(
    unsafe_code,
    reason = "Audited `wasi-libc` C-runtime `errno` and `stdio` declarations."
)]
unsafe extern "C" {
    /// Returns the `wasi-libc` thread-local `errno` pointer.
    pub(super) fn __errno_location() -> *mut i32;
    /// `wasi-libc` standard input `FILE *` pointer.
    pub(super) static mut stdin: *mut c_void;
    /// `wasi-libc` standard output `FILE *` pointer.
    pub(super) static mut stdout: *mut c_void;
    /// `wasi-libc` standard error `FILE *` pointer.
    pub(super) static mut stderr: *mut c_void;
}

#[cfg(all(
    target_family = "wasm",
    not(target_os = "wasi"),
    not(target_os = "unknown")
))]
thread_local! {
    /// Thread-local virtual `errno` slot used on non-WASI/non-unknown WebAssembly targets.
    static WASM_THREAD_ERRNO: core::cell::UnsafeCell<i32> = const { core::cell::UnsafeCell::new(0) };
}

/// Selector for standard C `<stdio.h>` `FILE *` streams (`CBL_GC_HOSTED`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostedStdioKind {
    /// Standard input (`stdin`).
    Stdin,
    /// Standard output (`stdout`).
    Stdout,
    /// Standard error (`stderr`).
    Stderr,
}
