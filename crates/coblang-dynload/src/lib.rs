//! Audited POSIX `dlopen`/`dlsym` and Win32 `LoadLibraryExW`/`GetProcAddress` dynamic COBOL module loader, PTY, and process-tree sandbox.

/// Pure-safe target linker directive planner for `coblang-dynload/build.rs`.
pub mod build_directives;

/// Audited cross-platform subprocess tree isolation (`process_group` on Unix,
///
/// Win32 `JobObject` on Windows).
pub mod process_sandbox;

/// Audited in-binary and shared-library dynamic `CALL` / `CANCEL` module registry.
pub mod registry;

pub use process_sandbox::{
    ETXTBSY_BACKOFF_MS, ETXTBSY_MAX_RETRIES, ProcessTreeGuard, configure_isolated_command,
    retry_spawn_on_executable_busy, send_group_sigkill_for_pid, spawn_command_retrying_busy,
};

pub use registry::{
    CancelOutcome, ContainedVisibility, DynamicModuleRegistry, apply_env_preloads,
    cancel_dynamic_module, canonical_owner_for_target, clear_dynamic_module_registry,
    global_module_registry, is_entry_point_missing_error, lookup_registered_code_ptr,
    register_containment_rule_global, register_entry_owner_global, register_in_binary_module,
    resolve_dynamic_module, resolve_dynamic_module_external_only,
    resolve_dynamic_module_for_caller, set_extra_module_search_dirs, with_module_registry,
    with_module_registry_read,
};

#[cfg(windows)]
/// Audited Win32 `kernel32` declarations for PE/COFF `.dll` loading and `ConPTY` headless consoles.
mod win32_dl {
    use core::ffi::{c_char, c_void};

    #[expect(
        unsafe_code,
        reason = "Audited `kernel32` declarations (`LoadLibraryExW`, `GetProcAddress`, `FreeLibrary`, `K32EnumProcessModules`, `CreatePseudoConsole`)."
    )]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        /// Loads a PE `.dll` file into the calling process address space.
        ///
        /// # Arguments
        ///
        /// * `lpLibFileName` - NUL-terminated UTF-16 module path.
        /// * `hFile` - Reserved (`null`).
        /// * `dwFlags` - `LOAD_LIBRARY_*` bitmask.
        pub(super) fn LoadLibraryExW(
            lpLibFileName: *const u16,
            hFile: *mut c_void,
            dwFlags: u32,
        ) -> *mut c_void;
        /// Obtains a reference-counted `HMODULE` for the main `.exe` (`null`) or module address.
        ///
        /// # Arguments
        ///
        /// * `dwFlags` - `GET_MODULE_HANDLE_EX_FLAG_*` bitmask.
        /// * `lpModuleName` - Module name or symbol address.
        /// * `phModule` - Output `HMODULE` slot.
        pub(super) fn GetModuleHandleExW(
            dwFlags: u32,
            lpModuleName: *const u16,
            phModule: *mut *mut c_void,
        ) -> i32;
        /// Resolves an exported symbol or ordinal inside `hModule`.
        ///
        /// # Arguments
        ///
        /// * `hModule` - Loaded `HMODULE` handle.
        /// * `lpProcName` - NUL-terminated ASCII export name.
        pub(super) fn GetProcAddress(
            hModule: *mut c_void,
            lpProcName: *const c_char,
        ) -> *mut c_void;
        /// Decrements the reference count on `hLibModule` and unmaps it when zero.
        ///
        /// # Arguments
        ///
        /// * `hLibModule` - Loaded `HMODULE` handle.
        pub(super) fn FreeLibrary(hLibModule: *mut c_void) -> i32;
        /// Returns the calling thread's last Win32 error code.
        pub(super) fn GetLastError() -> u32;
        /// Formats a Win32 error code into UTF-16 message characters.
        ///
        /// # Arguments
        ///
        /// * `dwFlags` - `FORMAT_MESSAGE_*` flags.
        /// * `lpSource` - Message table pointer (`null` for system).
        /// * `dwMessageId` - Win32 error code.
        /// * `dwLanguageId` - Language identifier (`0` for default).
        /// * `lpBuffer` - Destination UTF-16 buffer.
        /// * `nSize` - Capacity of `lpBuffer` in `u16` code units.
        /// * `Arguments` - Optional insert array (`null`).
        pub(super) fn FormatMessageW(
            dwFlags: u32,
            lpSource: *const c_void,
            dwMessageId: u32,
            dwLanguageId: u32,
            lpBuffer: *mut u16,
            nSize: u32,
            Arguments: *const c_void,
        ) -> u32;
        /// Returns the pseudo-handle for the current process (`-1`).
        pub(super) fn GetCurrentProcess() -> *mut c_void;
        /// Enumerates loaded `HMODULE` handles in `hProcess`.
        ///
        /// # Arguments
        ///
        /// * `hProcess` - Process handle (`GetCurrentProcess()`).
        /// * `lphModule` - Output array of `HMODULE` pointers.
        /// * `cb` - Byte capacity of `lphModule`.
        /// * `lpcbNeeded` - Output byte count required for all modules.
        pub(super) fn K32EnumProcessModules(
            hProcess: *mut c_void,
            lphModule: *mut *mut c_void,
            cb: u32,
            lpcbNeeded: *mut u32,
        ) -> i32;
        /// Creates an anonymous Win32 pipe pair.
        ///
        /// # Arguments
        ///
        /// * `hReadPipe` - Output read pipe handle slot.
        /// * `hWritePipe` - Output write pipe handle slot.
        /// * `lpPipeAttributes` - Optional `SECURITY_ATTRIBUTES` (`null`).
        /// * `nSize` - Suggested buffer size (`0` for system default).
        pub(super) fn CreatePipe(
            hReadPipe: *mut *mut c_void,
            hWritePipe: *mut *mut c_void,
            lpPipeAttributes: *const c_void,
            nSize: u32,
        ) -> i32;
        /// Allocates a Windows 10/11 `ConPTY` pseudo-console (`HPCON`).
        ///
        /// # Arguments
        ///
        /// * `size` - Packed `COORD` (`cols | (rows << 16)`).
        /// * `hInput` - Pseudo-console input pipe read handle.
        /// * `hOutput` - Pseudo-console output pipe write handle.
        /// * `dwFlags` - `PSEUDOCONSOLE_*` flags (`0`).
        /// * `phPC` - Output `HPCON` handle slot.
        pub(super) fn CreatePseudoConsole(
            size: u32,
            hInput: *mut c_void,
            hOutput: *mut c_void,
            dwFlags: u32,
            phPC: *mut *mut c_void,
        ) -> i32;
        /// Closes an open `HPCON` pseudo-console handle.
        ///
        /// # Arguments
        ///
        /// * `hPC` - Pseudo-console handle created by `CreatePseudoConsole`.
        pub(super) fn ClosePseudoConsole(hPC: *mut c_void);
        /// Queries queued byte count on an anonymous or named Win32 pipe without blocking (`PeekNamedPipe`).
        ///
        /// # Arguments
        ///
        /// * `hNamedPipe` - Pipe read handle.
        /// * `lpBuffer` - Optional peek buffer (`null`).
        /// * `nBufferSize` - Peek buffer capacity (`0`).
        /// * `lpBytesRead` - Optional bytes-peeked output (`null`).
        /// * `lpTotalBytesAvail` - Output total queued bytes available to read without blocking.
        /// * `lpBytesLeftThisMessage` - Optional message bytes output (`null`).
        pub(super) fn PeekNamedPipe(
            hNamedPipe: *mut c_void,
            lpBuffer: *mut c_void,
            nBufferSize: u32,
            lpBytesRead: *mut u32,
            lpTotalBytesAvail: *mut u32,
            lpBytesLeftThisMessage: *mut u32,
        ) -> i32;
    }
}

/// Submodule `c_companion_thunk` of `coblang-dynload`.
pub mod c_companion_thunk;

/// Submodule `dso_loader` of `coblang-dynload`.
pub mod dso_loader;

/// Submodule `pty_and_locks` of `coblang-dynload`.
pub mod pty_and_locks;

use std::collections::BTreeSet;

use std::ffi::{c_char, c_int, c_void};

use std::path::{Path, PathBuf};

use std::ptr::NonNull;

pub use self::c_companion_thunk::{
    candidate_library_filenames, candidate_library_filenames_for_os, format_dlerror_ptr,
    load_module_from_file, lookup_static_tu_code_ptr, lookup_static_tu_entry,
    open_shared_object_with_scope, register_static_tu_entry, resolve_and_load_module,
    resolve_and_load_module_external_only, resolve_in_current_process,
    split_cobol_search_path_list,
};

#[cfg(test)]
#[cfg(windows)]
use self::c_companion_thunk::format_win32_error_slice;

#[cfg(test)]
use self::c_companion_thunk::is_macho_or_elf_file;

use self::dso_loader::active_dynload_fs_probe;

pub use self::dso_loader::{
    is_plausible_code_address, mangle_program_symbol, query_wasm_host_module_loader,
    register_dynload_fs_probe, register_wasm_host_module_loader,
};

#[cfg(unix)]
pub use self::pty_and_locks::open_raw_pty_pair;

pub use self::pty_and_locks::{
    encode_target_cobcrun_session_args, execute_cobcrun_session, open_shared_object_global,
    preload_module_by_name, preload_module_with_scope, run_target_cobcrun_session_cli,
};

#[cfg(not(target_family = "wasm"))]
pub use self::pty_and_locks::write_all_ignoring_sigpipe;

#[cfg(windows)]
pub use self::pty_and_locks::{open_conpty_session, win32_pipe_available_bytes};

#[cfg(test)]
use self::pty_and_locks::expand_preload_placeholders;

#[cfg(test)]
#[cfg(windows)]
use self::pty_and_locks::open_conpty_session_with_backend;

#[cfg(test)]
#[cfg(unix)]
use self::pty_and_locks::open_raw_pty_pair_with_backend;

/// Dynamic linker symbol visibility scope (`RTLD_LOCAL` vs `RTLD_GLOBAL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SymbolVisibilityScope {
    /// Keep symbols isolated to the opened handle (`COB_LOAD_GLOBAL=false`).
    Local,
    /// Export symbols into the global process namespace (`COB_LOAD_GLOBAL=true`).
    Global,
}

/// Pluggable filesystem probe callbacks used by `coblang-dynload` so freestanding WebAssembly
///
/// targets (`wasm32-unknown-unknown` & `wasm64-unknown-unknown`) where `std::fs` is stubbed can
/// inspect preopened host directories, `.wasm` magic headers, and `$PWD` via `rt_pal`.
#[derive(Debug, Clone, Copy)]
pub struct DynloadFsProbe {
    /// Returns `true` when `path` exists and refers to a regular file.
    pub is_file: fn(&Path) -> bool,
    /// Returns `true` when `path` exists and refers to a directory.
    pub is_dir: fn(&Path) -> bool,
    /// Lists direct child paths inside directory `dir`.
    pub read_dir: fn(&Path) -> Option<Vec<PathBuf>>,
    /// Reads the leading 4 magic bytes of regular file `path`.
    pub read_prefix4: fn(&Path) -> Option<[u8; 4]>,
    /// Returns the active working directory for `$PWD` expansion in `COB_PRE_LOAD`.
    pub current_dir: fn() -> PathBuf,
}

/// Queries [`DynloadFsProbe::is_file`] on `path`.
///
/// # Arguments
///
/// * `path` - Candidate filesystem path.
pub(crate) fn dynload_is_file(path: &Path) -> bool {
    (active_dynload_fs_probe().is_file)(path)
}

/// Queries [`DynloadFsProbe::is_dir`] on `path`.
///
/// # Arguments
///
/// * `path` - Candidate filesystem path.
pub(crate) fn dynload_is_dir(path: &Path) -> bool {
    (active_dynload_fs_probe().is_dir)(path)
}

/// Queries [`DynloadFsProbe::read_dir`] on `dir`.
///
/// # Arguments
///
/// * `dir` - Directory path to enumerate.
pub(crate) fn dynload_read_dir(dir: &Path) -> Option<Vec<PathBuf>> {
    (active_dynload_fs_probe().read_dir)(dir)
}

/// Queries [`DynloadFsProbe::read_prefix4`] on `path`.
///
/// # Arguments
///
/// * `path` - Candidate file path.
pub(crate) fn dynload_read_prefix4(path: &Path) -> Option<[u8; 4]> {
    (active_dynload_fs_probe().read_prefix4)(path)
}

/// Queries [`DynloadFsProbe::current_dir`].
pub(crate) fn dynload_current_dir() -> PathBuf {
    (active_dynload_fs_probe().current_dir)()
}

/// Tracks dynamic-module visibility (`RTLD_LOCAL` vs `RTLD_GLOBAL` parity) for loaded module base addresses.
///
/// On Windows, `K32EnumProcessModules` enumerates every `HMODULE` mapped into the process regardless of how
/// it was loaded. Tracking handles freshly loaded under [`SymbolVisibilityScope::Local`] prevents C-ABI alias
/// symbols (such as `A_B` inside `A@B.dll`) from colliding with unrelated `CALL "A-B"` / `CALL "A_B"` lookups
/// in [`resolve_in_current_process`], matching POSIX `RTLD_LOCAL` semantics.
#[derive(Debug, Default)]
pub struct ModuleVisibilityTracker {
    /// Module base addresses opened with [`SymbolVisibilityScope::Local`] that were not already resident.
    local_only: BTreeSet<usize>,
    /// Module base addresses explicitly opened or promoted with [`SymbolVisibilityScope::Global`].
    promoted_global: BTreeSet<usize>,
}

/// Distinguishes compiled COBOL program entrypoints from companion C functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResolvedTargetKind {
    /// Compiled COBOL `PROGRAM-ID` or `ENTRY` reading parameters from `ActiveModuleFrame`.
    CobolProgram,
    /// Companion C or unknown native function receiving registers/stack words directly.
    CompanionC,
}

#[cfg(target_os = "macos")]
/// `RTLD_NOW | RTLD_LOCAL` flags on macOS (`2 | 4`).
const RTLD_OPEN_FLAGS: c_int = 6;

#[cfg(target_os = "macos")]
/// `RTLD_NOW | RTLD_GLOBAL` flags on macOS (`2 | 8`).
const RTLD_GLOBAL_OPEN_FLAGS: c_int = 10;

#[cfg(all(unix, not(target_os = "macos")))]
/// `RTLD_NOW | RTLD_LOCAL` flags on Linux/ELF (`2 | 0`).
const RTLD_OPEN_FLAGS: c_int = 2;

#[cfg(all(unix, not(target_os = "macos")))]
/// `RTLD_NOW | RTLD_GLOBAL` flags on Linux/ELF (`2 | 256`).
const RTLD_GLOBAL_OPEN_FLAGS: c_int = 258;

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "POSIX dynamic linker C-ABI declarations (`dlopen`, `dlsym`, `dlclose`, `dlerror`)."
)]
unsafe extern "C" {
    /// Opens a dynamic shared object or returns a handle to the main program when `filename` is null.
    ///
    /// # Arguments
    ///
    /// * `filename` - NUL-terminated library path or null.
    /// * `flags` - `RTLD_*` mode flags.
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    /// Resolves a symbol address inside `handle`.
    ///
    /// # Arguments
    ///
    /// * `handle` - Open `dlopen` handle.
    /// * `symbol` - NUL-terminated symbol name.
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    /// Decrements reference count on `handle`.
    ///
    /// # Arguments
    ///
    /// * `handle` - Open `dlopen` handle to release.
    fn dlclose(handle: *mut c_void) -> c_int;
    /// Returns the most recent human-readable dynamic linker diagnostic string, or null.
    fn dlerror() -> *const c_char;
}

#[cfg(windows)]
/// Win32 `LOAD_WITH_ALTERED_SEARCH_PATH` (`0x0000_0008`).
const WIN32_LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x0000_0008;

#[cfg(windows)]
/// Win32 `GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS` (`0x0000_0004`).
const WIN32_GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;

#[cfg(windows)]
/// Win32 `FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS` (`0x1000 | 0x0200`).
const WIN32_FORMAT_MESSAGE_FLAGS: u32 = 0x0000_1200;

/// Symbol mangling convention for COBOL `PROGRAM-ID`, uniform thunks, `CANCEL` hooks, and C companions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SymbolMangleStyle {
    /// Canonical collision-free COBOL entrypoint (`__coblang_prog_<ENCODED>`).
    CobolCanonical,
    /// Uniform `(argc: i32, argv: *const u64) -> i64` COBOL entry thunk (`__coblang_thunk_<ENCODED>`).
    CobolThunk,
    /// Zero-argument `CANCEL` state-reset hook (`__coblang_cancel_<ENCODED>`).
    CobolCancel,
    /// Unprefixed C identifier (`-` / `$` mapped to `_`) for companion C functions.
    RawC,
}

/// Uniform C-ABI thunk signature `(argc, argv_words) -> return_word` emitted for COBOL entrypoints.
///
/// Every argument slot in `argv_words` is an explicit 64-bit word (`u64`) on both 32-bit (`wasm32`)
/// and 64-bit (`x86_64`, `aarch64`, `wasm64`) targets so 64-bit `BY VALUE` scalars and pointers
/// share an unambiguous 8-byte stride.
pub type CobolThunkFn = unsafe extern "C" fn(i32, *const u64) -> i64;

/// Host-provided dynamic module resolver callback hook for WebAssembly or embedded hosts.
pub type WasmHostModuleLoaderFn = fn(&str) -> Option<ResolvedEntrySymbol>;

/// Zero-argument C-ABI hook resetting static `WORKING-STORAGE` and `ALTER` state upon `CANCEL`.
pub type CancelResetFn = extern "C" fn();

/// RAII handle owning an opened POSIX/Win32 shared object (`dlclose` / `FreeLibrary` on drop).
#[derive(Debug)]
pub struct LoadedModuleHandle {
    /// Non-null opaque `dlopen` / `HMODULE` handle (or dangling sentinel when `owns_os_handle == false`).
    raw: NonNull<c_void>,
    /// `true` when `raw` owns a live OS dynamic-library reference requiring `dlclose` / `FreeLibrary`.
    owns_os_handle: bool,
}

/// Direct C-ABI 0-arg companion function signature.
#[cfg(not(all(target_arch = "powerpc64", target_endian = "little")))]
type RawCFn0 = extern "C" fn() -> isize;

/// Direct C-ABI 1-arg companion function signature.
#[cfg(not(all(target_arch = "powerpc64", target_endian = "little")))]
type RawCFn1 = extern "C" fn(usize) -> isize;

/// Direct C-ABI 2-arg companion function signature.
#[cfg(not(all(target_arch = "powerpc64", target_endian = "little")))]
type RawCFn2 = extern "C" fn(usize, usize) -> isize;

/// Direct C-ABI 3-arg companion function signature.
#[cfg(not(all(target_arch = "powerpc64", target_endian = "little")))]
type RawCFn3 = extern "C" fn(usize, usize, usize) -> isize;

/// Direct C-ABI 4-arg companion function signature.
#[cfg(not(all(target_arch = "powerpc64", target_endian = "little")))]
type RawCFn4 = extern "C" fn(usize, usize, usize, usize) -> isize;

/// Direct C-ABI 5-arg companion function signature.
#[cfg(not(all(target_arch = "powerpc64", target_endian = "little")))]
type RawCFn5 = extern "C" fn(usize, usize, usize, usize, usize) -> isize;

/// Direct C-ABI 6-arg companion function signature.
#[cfg(not(all(target_arch = "powerpc64", target_endian = "little")))]
type RawCFn6 = extern "C" fn(usize, usize, usize, usize, usize, usize) -> isize;

/// Direct C-ABI 9-arg companion signature on `powerpc64le` (`ELFv2`) forcing allocation of the
/// 64-byte Parameter Save Area (`[r1 + 32 .. r1 + 96]`) required by variadic C callees.
#[cfg(all(target_arch = "powerpc64", target_endian = "little"))]
type RawCFnPpc64LeSaveArea =
    extern "C" fn(usize, usize, usize, usize, usize, usize, usize, usize, usize) -> isize;

/// Typed COBOL or C module entrypoint resolved from an in-binary registration, shared object, or main binary.
#[derive(Debug, Clone, Copy)]
pub struct ResolvedEntrySymbol {
    /// Underlying C-ABI zero-argument function pointer returning `i32`.
    func: extern "C" fn() -> i32,
    /// Optional arity-generic COBOL dispatcher thunk (`__coblang_thunk_<ENCODED>`).
    thunk: Option<CobolThunkFn>,
    /// Optional `CANCEL` state-reset hook (`__coblang_cancel_<ENCODED>`).
    cancel_hook: Option<CancelResetFn>,
    /// Optional C-ABI wrapper address (`@<raw_c_alias>`) for direct C function-pointer calls.
    c_alias_ptr: Option<usize>,
    /// Whether `func` is a compiled COBOL entrypoint or a companion C function.
    kind: ResolvedTargetKind,
    /// `true` when the target is a non-recursive `IS INITIAL` COBOL program (`EC-PROGRAM-RECURSIVE-CALL`).
    is_nonrec_initial: bool,
    /// `true` when the target declares `PROCEDURE DIVISION CHAINING` (cannot be invoked via `CALL`).
    has_chaining: bool,
}

/// Bitmask of program-level ABI metadata flags (`IS INITIAL` non-recursive and `CHAINING`) on a [`ResolvedEntrySymbol`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EntryProgramFlags(u8);

/// Policy controlling whether module resolution falls back to scanning sibling `.so`/`.dylib`
/// files in `search_dirs` for primary COBOL programs or C companion routines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SiblingScanPolicy {
    /// Scan sibling shared objects when no filename match exists (`CALL` resolution).
    Enabled,
    /// Match only explicit paths or DSO filenames matching the requested stem (`cobcrun`).
    Disabled,
}

/// Specification for a `cobcrun` dynamic module execution session.
#[derive(Debug, Clone)]
pub struct CobcrunExecSpec<'a> {
    /// Directory containing `libcoblang_rt.{dylib,so}`.
    pub runtime_lib_dir: &'a Path,
    /// Optional module names/paths to preload (`COB_PRE_LOAD`, `-c` `pre_load`, `-M <dso>`).
    pub preloads: &'a [String],
    /// Module search directories (`-M <dir>`, `COB_LIBRARY_PATH`, `.`).
    pub search_dirs: &'a [PathBuf],
    /// Requested program or DSO target.
    pub target: &'a str,
    /// Trailing CLI arguments passed to the COBOL program (or `[entry, args...]` when `target` is a DSO path).
    pub args: &'a [String],
}

/// Audited C-ABI function type for `cob_init`.
type CobInitFn = extern "C" fn(c_int, *const *const c_char);

/// Audited C-ABI function type for `cob_tidy`.
type CobTidyFn = extern "C" fn();

/// Decoded positional argument envelope for [`run_target_cobcrun_session_cli`].
struct ParsedSessionCli<'a> {
    /// Directory containing `libcoblang_rt.{dylib,so}`.
    rt_dir: &'a str,
    /// User-facing module/program name rendered in missing-module diagnostics.
    display_target: &'a str,
    /// Path-resolved module or program target passed to [`execute_cobcrun_session`].
    exec_target: &'a str,
    /// Preload module stems or paths.
    preloads: &'a [String],
    /// Raw module search directory strings.
    raw_search_dirs: &'a [String],
    /// Trailing COBOL guest arguments.
    trailing_args: &'a [String],
}

#[cfg(target_os = "macos")]
/// `O_RDWR | O_NOCTTY` flags on macOS (`0x0002 | 0x20000`).
const PTY_OPEN_FLAGS: c_int = 0x0002_0002;

#[cfg(all(unix, not(target_os = "macos")))]
/// `O_RDWR | O_NOCTTY` flags on Linux (`0x0002 | 0x0100`).
const PTY_OPEN_FLAGS: c_int = 0x0102;

#[cfg(target_os = "macos")]
/// `O_NONBLOCK` flag on macOS (`0x0004`).
const PTY_NONBLOCK_FLAG: c_int = 0x0004;

#[cfg(all(unix, not(target_os = "macos")))]
/// `O_NONBLOCK` flag on Linux (`0x0800`).
const PTY_NONBLOCK_FLAG: c_int = 0x0800;

#[cfg(target_os = "macos")]
/// `TIOCSWINSZ` ioctl request number on macOS.
const PTY_TIOCSWINSZ: std::ffi::c_ulong = 0x8008_7467;

#[cfg(all(unix, not(target_os = "macos")))]
/// `TIOCSWINSZ` ioctl request number on Linux.
const PTY_TIOCSWINSZ: std::ffi::c_ulong = 0x5414;

#[cfg(unix)]
/// POSIX `struct winsize` passed to `ioctl(TIOCSWINSZ)`.
#[repr(C)]
struct RawPtyWinsize {
    /// Terminal row count.
    row: u16,
    /// Terminal column count.
    col: u16,
    /// Horizontal pixel width (`0`).
    xpixel: u16,
    /// Vertical pixel height (`0`).
    ypixel: u16,
}

#[cfg(unix)]
/// Opaque aligned buffer large enough to hold `struct termios` on macOS and Linux.
#[repr(C, align(8))]
struct RawPtyTermios([u8; 128]);

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "POSIX pseudo-terminal C-ABI declarations (`posix_openpt`, `grantpt`, `unlockpt`, `ptsname`, `open`, `close`, `ioctl`, `fcntl`, `tcgetattr`, `cfmakeraw`, `tcsetattr`)."
)]
unsafe extern "C" {
    /// Allocates a new POSIX pseudo-terminal master descriptor.
    ///
    /// # Arguments
    ///
    /// * `flags` - `O_RDWR | O_NOCTTY`.
    fn posix_openpt(flags: c_int) -> c_int;
    /// Grants ownership and permissions for the slave PTY corresponding to `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Master PTY descriptor.
    fn grantpt(fd: c_int) -> c_int;
    /// Unlocks the slave PTY corresponding to `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Master PTY descriptor.
    fn unlockpt(fd: c_int) -> c_int;
    /// Returns a pointer to the slave PTY device path for `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Master PTY descriptor.
    fn ptsname(fd: c_int) -> *const c_char;
    /// Opens a filesystem path with POSIX `O_*` flags.
    ///
    /// # Arguments
    ///
    /// * `path` - NUL-terminated path string.
    /// * `oflag` - File status and access mode flags.
    fn open(path: *const c_char, oflag: c_int, ...) -> c_int;
    /// Closes an open POSIX file descriptor.
    ///
    /// # Arguments
    ///
    /// * `fd` - File descriptor to close.
    fn close(fd: c_int) -> c_int;
    /// Performs a terminal control request (`TIOCSWINSZ`).
    ///
    /// # Arguments
    ///
    /// * `fd` - Terminal file descriptor.
    /// * `request` - `TIOC*` request code.
    fn ioctl(fd: c_int, request: std::ffi::c_ulong, ...) -> c_int;
    /// Manipulates file descriptor flags (`F_GETFL`, `F_SETFL`).
    ///
    /// # Arguments
    ///
    /// * `fd` - Open file descriptor.
    /// * `cmd` - `F_*` command selector.
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    /// Reads terminal attributes from `fd` into `termios_p`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Terminal file descriptor.
    /// * `termios_p` - Output `termios` buffer pointer.
    fn tcgetattr(fd: c_int, termios_p: *mut RawPtyTermios) -> c_int;
    /// Configures `termios_p` for raw non-canonical, non-echo byte pass-through.
    ///
    /// # Arguments
    ///
    /// * `termios_p` - Mutable `termios` buffer pointer.
    fn cfmakeraw(termios_p: *mut RawPtyTermios);
    /// Applies terminal attributes in `termios_p` to `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Terminal file descriptor.
    /// * `optional_actions` - `TCSANOW` (`0`).
    /// * `termios_p` - Input `termios` buffer pointer.
    fn tcsetattr(fd: c_int, optional_actions: c_int, termios_p: *const RawPtyTermios) -> c_int;
    /// Installs a POSIX signal disposition for `sig`, returning the previous handler word.
    ///
    /// # Arguments
    ///
    /// * `sig` - POSIX signal number (`11` = `SIGSEGV`, `13` = `SIGPIPE`).
    /// * `handler` - Handler function address or `SIG_DFL` (`0`) / `SIG_IGN` (`1`).
    fn signal(sig: c_int, handler: usize) -> usize;
}

#[cfg(unix)]
/// Internal POSIX pseudo-terminal backend abstraction enabling deterministic branch testing.
trait PtyBackend {
    /// Allocates a new POSIX pseudo-terminal master file descriptor (`< 0` on error).
    fn openpt(&self) -> c_int;
    /// Grants slave PTY ownership and permissions (`0` on success).
    ///
    /// # Arguments
    ///
    /// * `master_fd` - Open master PTY file descriptor.
    fn grant(&self, master_fd: c_int) -> c_int;
    /// Unlocks the slave PTY corresponding to `master_fd` (`0` on success).
    ///
    /// # Arguments
    ///
    /// * `master_fd` - Open master PTY file descriptor.
    fn unlock(&self, master_fd: c_int) -> c_int;
    /// Returns a NUL-terminated slave device path pointer for `master_fd` (or null on failure).
    ///
    /// # Arguments
    ///
    /// * `master_fd` - Open master PTY file descriptor.
    fn slave_name(&self, master_fd: c_int) -> *const c_char;
    /// Opens the slave PTY device path (`< 0` on error).
    ///
    /// # Arguments
    ///
    /// * `path` - NUL-terminated slave device path pointer.
    fn open_slave(&self, path: *const c_char) -> c_int;
    /// Closes `fd` during setup failure cleanup.
    ///
    /// # Arguments
    ///
    /// * `fd` - File descriptor to close.
    fn close_fd(&self, fd: c_int);
    /// Configures window dimensions and raw termios mode on `slave_fd`.
    ///
    /// # Arguments
    ///
    /// * `slave_fd` - Open slave PTY file descriptor.
    /// * `ws` - Requested terminal geometry.
    fn configure_slave_raw(&self, slave_fd: c_int, ws: &RawPtyWinsize);
    /// Enables `O_NONBLOCK` on `master_fd`.
    ///
    /// # Arguments
    ///
    /// * `master_fd` - Open master PTY file descriptor.
    fn set_master_nonblocking(&self, master_fd: c_int);
}

#[cfg(unix)]
/// Production [`PtyBackend`] backed by libc POSIX PTY functions.
struct PosixPtyBackend;

#[cfg(windows)]
/// RAII Windows 10/11 `ConPTY` (`HPCON`) session owning master write/read pipes and child stdio pipes.
#[derive(Debug)]
pub struct WinConPtySession {
    /// Non-zero `HPCON` pseudo-console handle (`ClosePseudoConsole` on drop).
    hpcon: core::num::NonZeroUsize,
    /// Host pipe writing keystrokes into the pseudo-console.
    pub host_input: std::fs::File,
    /// Host pipe reading VT100 output rendered by the pseudo-console.
    pub host_output: std::fs::File,
    /// Child `stdin` pipe handle passed to `Stdio::from`.
    pub child_stdin: std::os::windows::io::OwnedHandle,
    /// Child `stdout`/`stderr` pipe handle passed to `Stdio::from`.
    pub child_stdout: std::os::windows::io::OwnedHandle,
}

#[cfg(windows)]
/// Internal Windows `ConPTY` syscall provider enabling deterministic failure-branch testing.
trait Win32ConPtyBackend {
    /// Allocates an anonymous Win32 `(ok_flag, read_raw, write_raw)` pipe pair.
    fn create_pipe_raw(&self) -> (c_int, *mut c_void, *mut c_void);
    /// Allocates a Windows 10/11 `HPCON` pseudo-console (`(hresult, hpcon_addr)`).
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
    ) -> (i32, usize);
}

#[cfg(windows)]
/// Production [`Win32ConPtyBackend`] backed by `kernel32!CreatePipe` and `CreatePseudoConsole`.
struct Kernel32ConPtyBackend;

/// Unit tests for `src`.
#[cfg(test)]
mod pty_tests;
